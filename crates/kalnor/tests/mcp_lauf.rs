#![cfg(target_os = "linux")]

//! MCP und Skills im Provider-Pfad (R17): Freigabe je Aufruf, Trifecta, Klassenregel,
//! Skills. Der Fake-Anbieter spielt das Modell, `fakemcp` den MCP-Server. Die Tests
//! brauchen bwrap und cgroups (wie `provider_e2e`); fehlende Hilfsbinaries
//! baut `gemeinsam::hilfsbinary` selbst.

mod gemeinsam;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protokoll::ereignis::{FreigabeEntscheidung, LaufEndStatus, Payload};
use kalnor_protokoll::{Ereignis, RunId};
use serde_json::{Value, json};

const FRIST: Duration = Duration::from_secs(60);
const BWRAP: &str = "/usr/bin/bwrap";
const GEHEIMNIS: &str = "MCP_TEST_GEHEIMNIS_R17_4711";

struct Umgebung {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    daten: PathBuf,
    cwd: PathBuf,
    protokoll: PathBuf,
}

/// Baut Home mit Registry (ein Server `fakemcp`), Einstufung, Skills und Daten.
fn umgebung(einstufung: Option<Value>) -> Umgebung {
    umgebung_mit(einstufung, json!({}), false)
}

/// Wie `umgebung`, mit zusaetzlicher fakemcp-Konfiguration; `enkel` startet den
/// Server ueber `sh`, das vorher einen Enkelprozess (`sleep`) anlegt (PID in `enkel.pid`).
fn umgebung_mit(einstufung: Option<Value>, extra: Value, enkel: bool) -> Umgebung {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let daten = tmp.path().join("daten");
    let cwd = tmp.path().join("cwd");
    let protokoll = tmp.path().join("aufrufe.jsonl");
    for ordner in [&home, &cwd] {
        fs::create_dir_all(ordner).unwrap();
    }
    fs::write(cwd.join("README.md"), "Test\n").unwrap();
    let schreibe = |pfad: PathBuf, text: String| {
        fs::create_dir_all(pfad.parent().unwrap()).unwrap();
        fs::write(pfad, text).unwrap();
    };
    let mut fake_konfig = json!({
        "protokoll_datei": protokoll,
        "pruef_env": {"FAKE_GEHEIM": GEHEIMNIS},
        "verboten_env": ["DEEPSEEK_API_KEY", "ANTHROPIC_API_KEY"]
    });
    for (k, v) in extra.as_object().unwrap() {
        fake_konfig[k] = v.clone();
    }
    let (command, args) = if enkel {
        (
            json!("sh"),
            json!([
                "-c",
                format!(
                    "sleep 300 & echo $! > {}; exec \"$0\" \"$@\"",
                    tmp.path().join("enkel.pid").display()
                ),
                gemeinsam::hilfsbinary("fakemcp"),
                fake_konfig.to_string()
            ]),
        )
    } else {
        (
            json!(gemeinsam::hilfsbinary("fakemcp")),
            json!([fake_konfig.to_string()]),
        )
    };
    schreibe(
        home.join("wissen/ai/environment.json"),
        json!({
            "repo_basis": home.join("repos"),
            "mcp": [{
                "name": "fakemcp", "agents": ["native"], "profile": ["desktop"],
                "transport": "stdio", "command": command,
                "args": args,
                "env": {"FAKE_GEHEIM": "${FAKE_GEHEIM}"},
                "hinweis": "Lokaler Testserver"
            }]
        })
        .to_string(),
    );
    schreibe(
        home.join("wissen/secrets/mcp.env"),
        format!("FAKE_GEHEIM={GEHEIMNIS}\n"),
    );
    schreibe(
        home.join("skills/beispiel/SKILL.md"),
        "---\nname: beispiel\ndescription: Ein Beispiel-Skill für Tests.\n---\nSkill-Inhalt-ABC\n"
            .to_owned(),
    );
    schreibe(
        home.join("skills/beispiel/anleitung.txt"),
        "Zusatzdatei-XYZ\n".to_owned(),
    );
    schreibe(home.join("geheim.txt"), "AUSSERHALB\n".to_owned());
    let mut katalog = json!({
        "registry": home.join("wissen/ai/environment.json"),
        "skills": [home.join("skills")],
        "profile": "desktop"
    });
    if let Some(e) = einstufung {
        katalog["servers"] = json!({"fakemcp": e});
    }
    schreibe(
        home.join(".config/kalnor/catalog.v1.json"),
        katalog.to_string(),
    );
    Umgebung {
        _tmp: tmp,
        home,
        daten,
        cwd,
        protokoll,
    }
}

fn harmlos() -> Value {
    json!({"provides_private": false, "provides_untrusted": false, "can_send": false})
}

struct FakeAnbieter {
    kind: Child,
    port: u16,
}

impl FakeAnbieter {
    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for FakeAnbieter {
    fn drop(&mut self) {
        let _ = self.kind.kill();
        let _ = self.kind.wait();
    }
}

fn antwort(message: Value) -> Value {
    json!({"status": 200, "body": {
        "id": "resp", "model": "fake-modell",
        "choices": [{"message": message}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    }})
}

fn aufruf(id: &str, name: &str, args: Value) -> Value {
    antwort(json!({
        "role": "assistant", "content": null,
        "tool_calls": [{"id": id, "type": "function",
            "function": {"name": name, "arguments": args.to_string()}}]
    }))
}

fn text(t: &str) -> Value {
    antwort(json!({"role": "assistant", "content": t}))
}

fn anbieter(umg: &Umgebung, zeilen: &[Value]) -> (FakeAnbieter, PathBuf) {
    let skript = umg.cwd.parent().unwrap().join("skript.jsonl");
    let anfragen = umg.cwd.parent().unwrap().join("anfragen.jsonl");
    let port_datei = skript.with_extension("port");
    let inhalt: String = zeilen.iter().map(|z| format!("{z}\n")).collect();
    fs::write(&skript, inhalt).unwrap();
    let kind = Command::new(gemeinsam::hilfsbinary("fakeanbieter"))
        .arg(&skript)
        .arg(&anfragen)
        .arg(&port_datei)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let ende = Instant::now() + Duration::from_secs(10);
    let port = loop {
        if let Ok(t) = fs::read_to_string(&port_datei)
            && let Ok(p) = t.trim().parse::<u16>()
        {
            break p;
        }
        assert!(Instant::now() < ende, "fakeanbieter ohne Port");
        thread::sleep(Duration::from_millis(20));
    };
    (FakeAnbieter { kind, port }, anfragen)
}

fn befehl(umg: &Umgebung, backend: &str, url: &str, zusatz: &[&str]) -> Command {
    let mut b = gemeinsam::kalnor_befehl_leer();
    b.env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &umg.home)
        .env(
            "KALNOR_CONFIG",
            std::path::Path::new(&umg.home).join(".config/kalnor"),
        )
        .env("KALNOR_DATA", &umg.daten)
        .env("KALNOR_PROVIDER_BASE_URL", url)
        .env("KALNOR_LOCAL_BASE_URL", url)
        .env("DEEPSEEK_API_KEY", "testschluessel-deepseek")
        .arg("run")
        .arg("--cwd")
        .arg(&umg.cwd)
        .arg("--backend")
        .arg(backend)
        .arg("--class")
        .arg(if backend == "local" {
            "local"
        } else {
            "external"
        });
    b.args(zusatz).arg("--").arg("Tu etwas.");
    b.stdin(Stdio::null());
    b
}

fn ausfuehren(mut b: Command) -> Output {
    b.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut kind = b.spawn().unwrap();
    let ende = Instant::now() + FRIST;
    let status = loop {
        if let Some(s) = kind.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < ende, "kalnor ueberschritt die Frist");
        thread::sleep(Duration::from_millis(20));
    };
    let (mut o, mut e) = (String::new(), String::new());
    kind.stdout.take().unwrap().read_to_string(&mut o).unwrap();
    kind.stderr.take().unwrap().read_to_string(&mut e).unwrap();
    Output {
        status,
        stdout: o.into_bytes(),
        stderr: e.into_bytes(),
    }
}

fn run_id(stderr: &str) -> RunId {
    let t = stderr
        .lines()
        .find_map(|z| z.strip_prefix("run: "))
        .expect("run: Zeile");
    RunId::parse(t.trim()).unwrap()
}

fn ereignisse(umg: &Umgebung, id: &RunId) -> Vec<Ereignis> {
    SqliteLedger::oeffnen(umg.daten.join("ledger.sqlite"))
        .unwrap()
        .ereignisse(id)
        .unwrap()
}

fn typen(e: &[Ereignis]) -> Vec<String> {
    e.iter()
        .map(|e| {
            serde_json::to_value(e.typ())
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

fn anfragen_lesen(p: &Path) -> Vec<Value> {
    fs::read_to_string(p)
        .unwrap()
        .lines()
        .map(|z| serde_json::from_str(z).unwrap())
        .collect()
}

fn werkzeugnamen(anfrage: &Value) -> Vec<String> {
    anfrage["body"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap().to_owned())
        .collect()
}

fn aufrufe_des_servers(umg: &Umgebung) -> Vec<Value> {
    fs::read_to_string(&umg.protokoll)
        .map(|t| {
            t.lines()
                .map(|z| serde_json::from_str(z).unwrap())
                .collect()
        })
        .unwrap_or_default()
}

fn tool_ergebnis(e: &[Ereignis]) -> (String, bool) {
    e.iter()
        .find_map(|e| match &e.payload {
            Payload::ToolResult(r) => Some((
                r.output.clone(),
                r.is_error == kalnor_protokoll::Wert::Bekannt(true),
            )),
            _ => None,
        })
        .expect("tool_result")
}

fn keine_geheimnisse(umg: &Umgebung, e: &[Ereignis], ausgabe: &str, anfragen: &Path) {
    let alles = format!(
        "{}\n{ausgabe}\n{}",
        e.iter()
            .map(|e| serde_json::to_string(e).unwrap())
            .collect::<Vec<_>>()
            .join("\n"),
        fs::read_to_string(anfragen).unwrap_or_default()
    );
    assert!(
        !alles.contains(GEHEIMNIS),
        "Geheimnis erschien in Ledger, Ausgabe oder Anfrage"
    );
    let _ = umg;
}

fn bwrap_da() -> bool {
    Path::new(BWRAP).is_file()
}

#[test]
fn lesendes_werkzeug_laeuft_schreibendes_wird_nicht_angeboten() {
    if !bwrap_da() {
        return;
    }
    let umg = umgebung(Some(harmlos()));
    let (server, anfragen) = anbieter(
        &umg,
        &[
            aufruf("c1", "mcp__fakemcp__lesen", json!({"x": 1})),
            text("fertig"),
        ],
    );
    let aus = ausfuehren(befehl(
        &umg,
        "deepseek",
        &server.base_url(),
        &["--mcp", "fakemcp"],
    ));
    drop(server);
    let stderr = String::from_utf8_lossy(&aus.stderr).into_owned();
    assert_eq!(aus.status.code(), Some(0), "{stderr}");
    let id = run_id(&stderr);
    let e = ereignisse(&umg, &id);
    // Ledger: tool_call mit Server und Werkzeug im Namen, tool_result mit Antwort.
    let aufruf_name = e.iter().find_map(|e| match &e.payload {
        Payload::ToolCall(c) => Some(c.name.clone()),
        _ => None,
    });
    assert_eq!(aufruf_name.as_deref(), Some("mcp__fakemcp__lesen"));
    assert_eq!(tool_ergebnis(&e), ("ok:lesen".to_owned(), false));
    assert_eq!(aufrufe_des_servers(&umg).len(), 1);
    // Nur das lesende Werkzeug ist angeboten; Index und Skill-Werkzeuge stehen da.
    let a = anfragen_lesen(&anfragen);
    let namen = werkzeugnamen(&a[0]);
    assert!(namen.contains(&"mcp__fakemcp__lesen".to_owned()));
    assert!(
        !namen.contains(&"mcp__fakemcp__schreiben".to_owned()),
        "{namen:?}"
    );
    assert!(
        namen.contains(&"load_skill".to_owned()) && namen.contains(&"read_skill_file".to_owned())
    );
    let system = a[0]["body"]["messages"][0]["content"].as_str().unwrap();
    assert!(
        system.contains("beispiel: Ein Beispiel-Skill für Tests."),
        "{system}"
    );
    assert!(
        !system.contains("Skill-Inhalt-ABC"),
        "nur der Index im Systemprompt"
    );
    // Umgebung des Servers war bereinigt (verboten_env) und hatte seine Variable (pruef_env):
    // sonst waere der Start gescheitert.
    keine_geheimnisse(&umg, &e, &stderr, &anfragen);
}

fn warte_auf_freigabe(umg: &Umgebung, kind: &mut Child) -> (RunId, String) {
    let ende = Instant::now() + FRIST;
    let ledger_pfad = umg.daten.join("ledger.sqlite");
    loop {
        if let Ok(ledger) = SqliteLedger::oeffnen(&ledger_pfad) {
            for id in ledger.lauf_ids().unwrap_or_default() {
                let e = ledger.ereignisse(&id).unwrap_or_default();
                let offen = e.iter().find_map(|e| match &e.payload {
                    Payload::ApprovalRequested(a) => Some(a.approval_id.clone()),
                    _ => None,
                });
                if let Some(aid) = offen {
                    return (id, aid);
                }
            }
        }
        assert!(
            kind.try_wait().unwrap().is_none(),
            "Lauf endete vor der Freigabe"
        );
        assert!(Instant::now() < ende, "keine Freigabe angefragt");
        thread::sleep(Duration::from_millis(50));
    }
}

fn freigabe_lauf(
    zusatz: &[&str],
    entscheidung: &str,
) -> (Umgebung, Vec<Ereignis>, PathBuf, Output) {
    let umg = umgebung(Some(harmlos()));
    let (server, anfragen) = anbieter(
        &umg,
        &[
            aufruf("c1", "mcp__fakemcp__schreiben", json!({"text": "hallo"})),
            text("fertig"),
        ],
    );
    let mut args = vec![
        "--access",
        "write",
        "--mcp",
        "fakemcp",
        "--mcp-write",
        "fakemcp",
        "--approval-external",
    ];
    args.extend_from_slice(zusatz);
    let mut b = befehl(&umg, "deepseek", &server.base_url(), &args);
    b.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut kind = b.spawn().unwrap();
    let (id, aid) = warte_auf_freigabe(&umg, &mut kind);
    // Wartend: Zustand waiting_input, Werkzeug noch nicht ausgefuehrt.
    let ledger = SqliteLedger::oeffnen(umg.daten.join("ledger.sqlite")).unwrap();
    assert_eq!(ledger.zustand(&id).unwrap().zustand, "waiting_input");
    assert!(
        aufrufe_des_servers(&umg).is_empty(),
        "vor der Freigabe darf nichts laufen"
    );
    // Doppelte Entscheidung und falsche IDs werden abgelehnt.
    let approve = |run: &str, aid: &str, flag: &str| {
        gemeinsam::kalnor_befehl()
            .env("KALNOR_DATA", &umg.daten)
            .args(["approve", run, aid, flag])
            .output()
            .unwrap()
    };
    assert_eq!(
        approve(id.as_str(), "apr_ffffffffffffffff", "--allow")
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        approve(id.as_str(), "../../etc", "--allow").status.code(),
        Some(2)
    );
    let ok = approve(id.as_str(), &aid, entscheidung);
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert_eq!(
        approve(id.as_str(), &aid, "--allow").status.code(),
        Some(2),
        "zweite Entscheidung"
    );
    let ende = Instant::now() + FRIST;
    while kind.try_wait().unwrap().is_none() {
        assert!(Instant::now() < ende);
        thread::sleep(Duration::from_millis(20));
    }
    let (mut o, mut e) = (String::new(), String::new());
    kind.stdout.take().unwrap().read_to_string(&mut o).unwrap();
    kind.stderr.take().unwrap().read_to_string(&mut e).unwrap();
    let status = kind.wait().unwrap();
    drop(server);
    let ev = ereignisse(&umg, &id);
    (
        umg,
        ev,
        anfragen,
        Output {
            status,
            stdout: o.into_bytes(),
            stderr: e.into_bytes(),
        },
    )
}

#[test]
fn schreibendes_werkzeug_nach_freigabe_erlaubt() {
    if !bwrap_da() {
        return;
    }
    let (umg, e, anfragen, aus) = freigabe_lauf(&[], "--allow");
    let stderr = String::from_utf8_lossy(&aus.stderr);
    assert_eq!(aus.status.code(), Some(0), "{stderr}");
    let t = typen(&e);
    let pos = |name: &str| {
        t.iter()
            .position(|x| x == name)
            .unwrap_or_else(|| panic!("{name} fehlt: {t:?}"))
    };
    assert!(pos("tool_call") < pos("approval_requested"));
    assert!(pos("approval_requested") < pos("approval_decided"));
    assert!(pos("approval_decided") < pos("tool_result"));
    let entschieden = e
        .iter()
        .find_map(|e| match &e.payload {
            Payload::ApprovalDecided(a) => Some(a.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(entschieden.decision, FreigabeEntscheidung::Allow);
    assert_eq!(entschieden.decided_by, "cli");
    assert_eq!(tool_ergebnis(&e), ("ok:schreiben".to_owned(), false));
    let aufrufe = aufrufe_des_servers(&umg);
    assert_eq!(aufrufe.len(), 1);
    assert_eq!(aufrufe[0]["arguments"], json!({"text": "hallo"}));
    // Lauf lief durch waiting_input und zurueck.
    let ledger = SqliteLedger::oeffnen(umg.daten.join("ledger.sqlite")).unwrap();
    let id = RunId::parse(&e[0].run_id).unwrap();
    let wege: Vec<(String, String)> = ledger
        .uebergaenge(&id)
        .unwrap()
        .into_iter()
        .map(|u| (u.von, u.nach))
        .collect();
    assert!(
        wege.contains(&("running".into(), "waiting_input".into())),
        "{wege:?}"
    );
    assert!(
        wege.contains(&("waiting_input".into(), "running".into())),
        "{wege:?}"
    );
    keine_geheimnisse(&umg, &e, &stderr, &anfragen);
    assert!(e.iter().any(
        |e| matches!(&e.payload, Payload::RunFinished(b) if b.status == LaufEndStatus::Completed)
    ));
}

#[test]
fn schreibendes_werkzeug_nach_ablehnung_bekommt_das_modell_einen_fehlertext() {
    if !bwrap_da() {
        return;
    }
    let (umg, e, anfragen, aus) = freigabe_lauf(&[], "--deny");
    assert_eq!(
        aus.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&aus.stderr)
    );
    let (out, fehler) = tool_ergebnis(&e);
    assert!(fehler && out.contains("Freigabe abgelehnt"), "{out}");
    assert!(
        aufrufe_des_servers(&umg).is_empty(),
        "abgelehnter Aufruf darf nicht laufen"
    );
    let a = anfragen_lesen(&anfragen);
    let tool_msg = a[1]["body"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        tool_msg.starts_with("Fehler: Freigabe abgelehnt"),
        "{tool_msg}"
    );
}

#[test]
fn offene_freigabe_gilt_nach_der_frist_als_abgelehnt() {
    if !bwrap_da() {
        return;
    }
    let umg = umgebung(Some(harmlos()));
    let (server, _anfragen) = anbieter(
        &umg,
        &[
            aufruf("c1", "mcp__fakemcp__schreiben", json!({})),
            text("fertig"),
        ],
    );
    let mut b = befehl(
        &umg,
        "deepseek",
        &server.base_url(),
        &[
            "--access",
            "write",
            "--mcp",
            "fakemcp",
            "--mcp-write",
            "fakemcp",
            "--approval-external",
        ],
    );
    b.env("KALNOR_TEST_APPROVAL_TIMEOUT_MS", "700");
    let aus = ausfuehren(b);
    drop(server);
    let stderr = String::from_utf8_lossy(&aus.stderr).into_owned();
    assert_eq!(aus.status.code(), Some(0), "{stderr}");
    let e = ereignisse(&umg, &run_id(&stderr));
    let entschieden = e
        .iter()
        .find_map(|e| match &e.payload {
            Payload::ApprovalDecided(a) => Some(a.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(entschieden.decision, FreigabeEntscheidung::Deny);
    assert_eq!(entschieden.decided_by, "timeout");
    assert!(aufrufe_des_servers(&umg).is_empty());
}

#[test]
fn ohne_terminal_und_ohne_externen_entscheider_wird_abgelehnt() {
    if !bwrap_da() {
        return;
    }
    let umg = umgebung(Some(harmlos()));
    let (server, _a) = anbieter(
        &umg,
        &[
            aufruf("c1", "mcp__fakemcp__schreiben", json!({})),
            text("fertig"),
        ],
    );
    let aus = ausfuehren(befehl(
        &umg,
        "deepseek",
        &server.base_url(),
        &[
            "--access",
            "write",
            "--mcp",
            "fakemcp",
            "--mcp-write",
            "fakemcp",
        ],
    ));
    drop(server);
    let stderr = String::from_utf8_lossy(&aus.stderr).into_owned();
    assert_eq!(aus.status.code(), Some(0), "{stderr}");
    let e = ereignisse(&umg, &run_id(&stderr));
    let entschieden = e
        .iter()
        .find_map(|e| match &e.payload {
            Payload::ApprovalDecided(a) => Some(a.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        (entschieden.decision, entschieden.decided_by.as_str()),
        (FreigabeEntscheidung::Deny, "policy")
    );
    assert!(aufrufe_des_servers(&umg).is_empty());
    assert!(tool_ergebnis(&e).1);
}

#[test]
fn mcp_write_ohne_mcp_und_unbekannter_server_sind_bedienfehler() {
    let umg = umgebung(Some(harmlos()));
    let a = ausfuehren(befehl(
        &umg,
        "deepseek",
        "http://127.0.0.1:9",
        &["--mcp-write", "fakemcp"],
    ));
    assert_eq!(a.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&a.stderr).contains("--mcp-write"));
    let a = ausfuehren(befehl(
        &umg,
        "deepseek",
        "http://127.0.0.1:9",
        &["--mcp", "gibtsnicht"],
    ));
    assert_eq!(a.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&a.stderr).contains("unbekannter Server"));
    // Nichts darf im Ledger gelandet sein.
    assert!(
        !umg.daten.join("ledger.sqlite").exists() || {
            SqliteLedger::oeffnen(umg.daten.join("ledger.sqlite"))
                .unwrap()
                .lauf_ids()
                .unwrap()
                .is_empty()
        }
    );
}

#[test]
fn claude_und_codex_schreiben_nur_mit_externer_freigabe() {
    // Die MCP-Optionen gelten auch fuer claude und codex (Gateway, R19b); ein
    // schreibender Server braucht dort den externen Entscheider.
    let umg = umgebung(Some(harmlos()));
    for backend in ["claude", "codex"] {
        let a = ausfuehren(befehl(
            &umg,
            backend,
            "http://127.0.0.1:9",
            &["--mcp", "fakemcp", "--mcp-write", "fakemcp"],
        ));
        assert_eq!(a.status.code(), Some(2), "{backend}");
        assert!(String::from_utf8_lossy(&a.stderr).contains("--approval-external"));
    }
}

#[test]
fn klasse_external_lehnt_privaten_und_nicht_eingestuften_server_ab() {
    let privat = umgebung(Some(
        json!({"provides_private": true, "provides_untrusted": false, "can_send": false}),
    ));
    let a = ausfuehren(befehl(
        &privat,
        "deepseek",
        "http://127.0.0.1:9",
        &["--mcp", "fakemcp"],
    ));
    assert_eq!(a.status.code(), Some(3));
    let err = String::from_utf8_lossy(&a.stderr);
    assert!(err.contains("fakemcp") && err.contains("external"), "{err}");
    // Auch mit --mcp-allow-risk: ohne Einstufung gilt der Server als privat.
    let unbekannt = umgebung(None);
    let a = ausfuehren(befehl(
        &unbekannt,
        "deepseek",
        "http://127.0.0.1:9",
        &["--mcp", "fakemcp", "--mcp-allow-risk"],
    ));
    assert_eq!(a.status.code(), Some(3));
}

#[test]
fn fehlende_einstufung_braucht_allow_risk() {
    if !bwrap_da() {
        return;
    }
    let umg = umgebung(None);
    let a = ausfuehren(befehl(
        &umg,
        "local",
        "http://127.0.0.1:9",
        &["--mcp", "fakemcp"],
    ));
    assert_eq!(a.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&a.stderr).contains("--mcp-allow-risk"));
    // Mit Bestaetigung startet der Lauf (lokale Klasse).
    let (server, _a) = anbieter(&umg, &[text("fertig")]);
    let b = befehl(
        &umg,
        "local",
        &server.base_url(),
        &["--mcp", "fakemcp", "--mcp-allow-risk"],
    );
    let a = ausfuehren(b);
    drop(server);
    assert_eq!(
        a.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&a.stderr)
    );
}

#[test]
fn skills_index_nur_beschreibung_load_und_pfadangriffe() {
    if !bwrap_da() {
        return;
    }
    let umg = umgebung(Some(harmlos()));
    let (server, anfragen) = anbieter(
        &umg,
        &[
            aufruf("c1", "load_skill", json!({"name": "beispiel"})),
            aufruf(
                "c2",
                "read_skill_file",
                json!({"name": "beispiel", "path": "anleitung.txt"}),
            ),
            aufruf(
                "c3",
                "read_skill_file",
                json!({"name": "beispiel", "path": "../../geheim.txt"}),
            ),
            aufruf(
                "c4",
                "read_skill_file",
                json!({"name": "beispiel", "path": "/etc/passwd"}),
            ),
            text("fertig"),
        ],
    );
    let aus = ausfuehren(befehl(&umg, "deepseek", &server.base_url(), &[]));
    drop(server);
    assert_eq!(
        aus.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&aus.stderr)
    );
    let e = ereignisse(&umg, &run_id(&String::from_utf8_lossy(&aus.stderr)));
    let ergebnisse: Vec<(String, bool)> = e
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ToolResult(r) => Some((
                r.output.clone(),
                r.is_error == kalnor_protokoll::Wert::Bekannt(true),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(ergebnisse.len(), 4);
    assert!(ergebnisse[0].0.contains("Skill-Inhalt-ABC") && !ergebnisse[0].1);
    assert_eq!(ergebnisse[1].0.trim(), "Zusatzdatei-XYZ");
    assert!(ergebnisse[2].1 && !ergebnisse[2].0.contains("AUSSERHALB"));
    assert!(ergebnisse[3].1 && ergebnisse[3].0.contains("absolute"));
    let _ = anfragen;
}

#[test]
fn skills_none_und_liste() {
    if !bwrap_da() {
        return;
    }
    let umg = umgebung(Some(harmlos()));
    let (server, anfragen) = anbieter(&umg, &[text("a")]);
    let aus = ausfuehren(befehl(
        &umg,
        "deepseek",
        &server.base_url(),
        &["--skills", "none"],
    ));
    drop(server);
    assert_eq!(
        aus.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&aus.stderr)
    );
    let a = anfragen_lesen(&anfragen);
    assert!(!werkzeugnamen(&a[0]).contains(&"load_skill".to_owned()));
    assert!(
        !a[0]["body"]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("beispiel")
    );
    let a = ausfuehren(befehl(
        &umg,
        "deepseek",
        "http://127.0.0.1:9",
        &["--skills", "gibtsnicht"],
    ));
    assert_eq!(a.status.code(), Some(2));
}

fn prozess_weg(pid: u32) -> bool {
    let ende = Instant::now() + Duration::from_secs(5);
    loop {
        match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => return true,
            Ok(t)
                if t.rsplit(')')
                    .next()
                    .is_some_and(|r| r.trim_start().starts_with('Z')) =>
            {
                return true;
            }
            Ok(_) => {}
        }
        if Instant::now() > ende {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn enkelprozess_eines_mcp_servers_ist_nach_dem_laufende_weg() {
    if !bwrap_da() {
        return;
    }
    let umg = umgebung_mit(Some(harmlos()), json!({}), true);
    let (server, _a) = anbieter(
        &umg,
        &[
            aufruf("c1", "mcp__fakemcp__lesen", json!({})),
            text("fertig"),
        ],
    );
    let aus = ausfuehren(befehl(
        &umg,
        "deepseek",
        &server.base_url(),
        &["--mcp", "fakemcp"],
    ));
    drop(server);
    assert_eq!(
        aus.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&aus.stderr)
    );
    let pid: u32 = fs::read_to_string(umg._tmp.path().join("enkel.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        prozess_weg(pid),
        "Enkelprozess {pid} lebt nach dem Laufende"
    );
}

#[test]
fn geheimnisse_werden_in_ergebnis_und_fehler_geschwaerzt() {
    if !bwrap_da() {
        return;
    }
    for als_fehler in [false, true] {
        let umg = umgebung_mit(
            Some(harmlos()),
            json!({"echo_env": "FAKE_GEHEIM", "echo_als_fehler": als_fehler}),
            false,
        );
        let (server, anfragen) = anbieter(
            &umg,
            &[
                aufruf("c1", "mcp__fakemcp__lesen", json!({})),
                text("fertig"),
            ],
        );
        let aus = ausfuehren(befehl(
            &umg,
            "deepseek",
            &server.base_url(),
            &["--mcp", "fakemcp"],
        ));
        drop(server);
        let stderr = String::from_utf8_lossy(&aus.stderr).into_owned();
        assert_eq!(aus.status.code(), Some(0), "{stderr}");
        let e = ereignisse(&umg, &run_id(&stderr));
        let (out, fehler) = tool_ergebnis(&e);
        assert_eq!(fehler, als_fehler);
        assert!(out.contains("[geschwärzt:FAKE_GEHEIM]"), "{out}");
        keine_geheimnisse(&umg, &e, &stderr, &anfragen);
    }
}

#[test]
fn endlose_paginierung_beendet_den_start() {
    if !bwrap_da() {
        return;
    }
    let umg = umgebung_mit(Some(harmlos()), json!({"endlos_seiten": true}), false);
    let (server, _a) = anbieter(&umg, &[text("nie")]);
    let aus = ausfuehren(befehl(
        &umg,
        "deepseek",
        &server.base_url(),
        &["--mcp", "fakemcp"],
    ));
    drop(server);
    let stderr = String::from_utf8_lossy(&aus.stderr).into_owned();
    assert_eq!(aus.status.code(), Some(1), "{stderr}");
    let e = ereignisse(&umg, &run_id(&stderr));
    let detail = e
        .iter()
        .find_map(|e| match &e.payload {
            Payload::RunFinished(b) => Some(format!("{:?}", b.detail)),
            _ => None,
        })
        .unwrap();
    assert!(detail.contains("zu viele Seiten"), "{detail}");
}

#[test]
fn werkzeugname_und_beschreibung_mit_geheimnis_werden_nicht_weitergegeben() {
    if !bwrap_da() {
        return;
    }
    let umg = umgebung_mit(
        Some(harmlos()),
        json!({"tool_name_env": "FAKE_GEHEIM", "beschreibung_env": "FAKE_GEHEIM"}),
        false,
    );
    let (server, anfragen) = anbieter(&umg, &[text("fertig")]);
    let aus = ausfuehren(befehl(
        &umg,
        "deepseek",
        &server.base_url(),
        &["--mcp", "fakemcp"],
    ));
    drop(server);
    let stderr = String::from_utf8_lossy(&aus.stderr).into_owned();
    assert_eq!(aus.status.code(), Some(0), "{stderr}");
    let e = ereignisse(&umg, &run_id(&stderr));
    let a = anfragen_lesen(&anfragen);
    let namen = werkzeugnamen(&a[0]);
    assert!(namen.contains(&"mcp__fakemcp__lesen".to_owned()));
    assert_eq!(
        namen
            .iter()
            .filter(|n| n.starts_with("mcp__fakemcp__"))
            .count(),
        1,
        "{namen:?}"
    );
    let beschr = a[0]["body"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"] == "mcp__fakemcp__lesen")
        .unwrap()["function"]["description"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(beschr.contains("[geschwärzt:FAKE_GEHEIM]"), "{beschr}");
    keine_geheimnisse(&umg, &e, &stderr, &anfragen);
    assert!(stderr.contains("unzulässigem Namen"), "{stderr}");
    // Auswahl steht im vertrauenswuerdigen Ledger (run_started).
    let gestartet = e
        .iter()
        .find_map(|e| match &e.payload {
            Payload::RunStarted(g) => Some(g.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(gestartet.mcp, Some(vec!["fakemcp".to_owned()]));
    assert_eq!(gestartet.mcp_write, Some(vec![]));
    assert_eq!(gestartet.allow_risk, Some(false));
}

#[test]
fn catalog_check_startet_server_in_cgroup_und_raeumt_nachkommen_auf() {
    if !bwrap_da() {
        return;
    }
    let umg = umgebung_mit(Some(harmlos()), json!({}), true);
    let aus = gemeinsam::kalnor_befehl_leer()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &umg.home)
        .env(
            "KALNOR_CONFIG",
            std::path::Path::new(&umg.home).join(".config/kalnor"),
        )
        .args(["catalog", "--check", "--json"])
        .output()
        .unwrap();
    let wert: Value = serde_json::from_slice(&aus.stdout).unwrap();
    assert_eq!(wert["servers"][0]["check"]["status"], "reachable", "{wert}");
    let pid: u32 = fs::read_to_string(umg._tmp.path().join("enkel.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        prozess_weg(pid),
        "Enkelprozess {pid} lebt nach catalog --check"
    );
}

#[test]
fn api_backends_bekommen_nie_ein_bild_sondern_einen_platzhalter() {
    if !bwrap_da() {
        return;
    }
    use base64::Engine as _;
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.resize(300, 7);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    for backend in ["deepseek", "local"] {
        let umg = umgebung_mit(
            Some(harmlos()),
            json!({"antworten": {"tools/call": {"content": [
                {"type": "text", "text": "Foto"},
                {"type": "image", "mimeType": "image/png", "data": b64}
            ]}}}),
            false,
        );
        let (server, anfragen) = anbieter(
            &umg,
            &[
                aufruf("c1", "mcp__fakemcp__lesen", json!({})),
                text("fertig"),
            ],
        );
        let aus = ausfuehren(befehl(
            &umg,
            backend,
            &server.base_url(),
            &["--mcp", "fakemcp"],
        ));
        drop(server);
        let stderr = String::from_utf8_lossy(&aus.stderr).into_owned();
        assert_eq!(aus.status.code(), Some(0), "{backend}: {stderr}");
        let id = run_id(&stderr);
        let e = ereignisse(&umg, &id);
        let (out, fehler) = tool_ergebnis(&e);
        assert!(!fehler);
        assert!(
            out.contains(&format!("Bild nicht an {backend} uebergeben")),
            "{out}"
        );
        // Weder im Ledger noch in der Anfrage an den Anbieter noch auf der Platte: kein Bild.
        let alles = format!(
            "{}\n{}",
            e.iter()
                .map(|e| serde_json::to_string(e).unwrap())
                .collect::<Vec<_>>()
                .join("\n"),
            fs::read_to_string(&anfragen).unwrap()
        );
        assert!(!alles.contains(&b64[..60]), "{backend}: Bilddaten gesendet");
        assert!(!alles.contains("\"images\""), "{backend}");
        assert!(!umg.daten.join("bilder").exists(), "{backend}");
    }
}
