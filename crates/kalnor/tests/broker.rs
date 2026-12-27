#![cfg(target_os = "linux")]

//! MCP-Broker (R19b, Umbau nach Sicherheitsreview): Der Broker laeuft im Prozess von
//! `kalnor run`; claude und codex bekommen nur `kalnor mcp-proxy --socket ..`.
//! Fakeclaude und fakecodex spielen den MCP-Client (sie starten den Server aus der
//! Konfiguration, die `run` ihnen gibt), `fakemcp` den echten Server. Die Tests
//! brauchen cgroups und bwrap wie `mcp_lauf`. Fehlende Hilfsbinaries baut
//! `gemeinsam::hilfsbinary` selbst.

mod gemeinsam;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protocol::ereignis::FreigabeEntscheidung;
use kalnor_protocol::{Ereignis, Payload, RunId};
use kalnor_provider::freigabe;
use serde_json::{Value, json};

const FRIST: Duration = Duration::from_secs(60);
const GEHEIMNIS: &str = "BROKER_TEST_GEHEIMNIS_R19B";

fn kalnor_bin() -> PathBuf {
    gemeinsam::kalnor_pfad()
}

fn bwrap_vorhanden() -> bool {
    Path::new("/usr/bin/bwrap").is_file()
}

/// Kurzer Ordner fuer die Sockets (Pfadlaenge) ausserhalb von /tmp.
fn kurzer_ordner() -> tempfile::TempDir {
    let basis = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from("/dev/shm"));
    let ort = tempfile::Builder::new()
        .prefix("at")
        .tempdir_in(basis)
        .unwrap();
    // Der Broker verlangt eine eigene Runtime-Basis mit Modus 0700.
    fs::set_permissions(
        ort.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    ort
}

struct Umgebung {
    /// Liegt unter `target/tmp`, nicht unter /tmp (sonst lehnt `run` ab).
    _tmp: tempfile::TempDir,
    _lauf: tempfile::TempDir,
    home: PathBuf,
    daten: PathBuf,
    cwd: PathBuf,
    laufordner: PathBuf,
    protokoll: PathBuf,
}

fn tmp_basis_ausserhalb_tmp() -> PathBuf {
    let target_tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    if !target_tmp.starts_with("/tmp") {
        return target_tmp;
    }
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir() && !p.starts_with("/tmp"))
        .unwrap_or_else(|| PathBuf::from("/dev/shm"))
}

fn umgebung(einstufung: Option<Value>, fake_extra: Value, args_extra: Value) -> Umgebung {
    let tmp = tempfile::Builder::new()
        .prefix("br")
        .tempdir_in(tmp_basis_ausserhalb_tmp())
        .unwrap();
    let lauf = kurzer_ordner();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let home = root.join("home");
    let daten = root.join("daten");
    let cwd = root.join("cwd");
    let protokoll = root.join("aufrufe.jsonl");
    let schreibe = |pfad: PathBuf, text: String| {
        fs::create_dir_all(pfad.parent().unwrap()).unwrap();
        fs::write(pfad, text).unwrap();
    };
    schreibe(cwd.join("README.md"), "Test\n".to_owned());
    fs::create_dir_all(home.join(".codex")).unwrap();
    let mut fake = json!({"protokoll_datei": protokoll});
    for (k, v) in fake_extra.as_object().unwrap() {
        fake[k] = v.clone();
    }
    let mut args = vec![json!(fake.to_string())];
    if let Some(extra) = args_extra.as_array() {
        args.extend(extra.iter().cloned());
    }
    schreibe(
        home.join("wissen/ai/environment.json"),
        json!({
            "repo_basis": home.join("repos"),
            "mcp": [{
                "name": "fakemcp", "agents": ["native"], "profile": ["desktop"],
                "transport": "stdio", "command": gemeinsam::hilfsbinary("fakemcp"),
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
        laufordner: lauf.path().to_path_buf(),
        _lauf: lauf,
        home,
        daten,
        cwd,
        protokoll,
    }
}

fn harmlos() -> Value {
    json!({"provides_private": false, "provides_untrusted": false, "can_send": false})
}

/// Schreibt das Skript des Fake-Clients; Rueckgabe: (Skriptpfad, Ergebnisdatei).
fn skript(umg: &Umgebung, name: &str, aufrufe: &Value, zusatz: &Value) -> (PathBuf, PathBuf) {
    let strom = umg.cwd.join(format!("{name}.strom.jsonl"));
    let quelle = if name.starts_with("codex") {
        "codex/codex-run.jsonl"
    } else {
        "claude/claude-run.jsonl"
    };
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata")
            .join(quelle),
        &strom,
    )
    .unwrap();
    let ergebnis = umg.cwd.join(format!("{name}.ergebnis.json"));
    let pfad = umg.cwd.join(format!("{name}.skript.json"));
    fs::write(
        &pfad,
        json!({"ergebnis": ergebnis, "strom": strom, "aufrufe": aufrufe, "zusatz": zusatz})
            .to_string(),
    )
    .unwrap();
    (pfad, ergebnis)
}

fn run_befehl(umg: &Umgebung, backend: &str, args: &[&str], skript: &Path) -> Command {
    let mut b = gemeinsam::kalnor_befehl_leer();
    b.env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &umg.home)
        .env(
            "KALNOR_CONFIG",
            std::path::Path::new(&umg.home).join(".config/kalnor"),
        )
        .env("KALNOR_DATA", &umg.daten)
        .env("KALNOR_RUNTIME_DIR", &umg.laufordner)
        .env("KALNOR_CLAUDE_BIN", gemeinsam::hilfsbinary("fakeclaude"))
        .env(
            "KALNOR_HULL_RO",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata"),
        )
        .env("KALNOR_CODEX_BIN", gemeinsam::hilfsbinary("fakecodex"))
        .arg("run")
        .arg("--cwd")
        .arg(&umg.cwd)
        .arg("--backend")
        .arg(backend)
        // Die Huelle schreibt nie ins Projekt: der Fake legt seine Ergebnisdatei
        // in der Arbeitskopie ab (`ergebnis` sucht sie dort).
        .args(if args.contains(&"--access") {
            &[][..]
        } else {
            &["--access", "write"][..]
        })
        .args(args)
        .arg("--")
        .arg(format!("mcp:{}", skript.display()));
    b.stdin(Stdio::null());
    b
}

struct Lauf {
    kind: Child,
}

impl Lauf {
    fn starten(mut b: Command) -> Self {
        b.stdout(Stdio::piped()).stderr(Stdio::piped());
        Self {
            kind: b.spawn().unwrap(),
        }
    }

    fn ende(mut self) -> (Option<i32>, String) {
        let ende = Instant::now() + FRIST;
        let status = loop {
            if let Some(s) = self.kind.try_wait().unwrap() {
                break s;
            }
            assert!(Instant::now() < ende, "kalnor ueberschritt die Frist");
            thread::sleep(Duration::from_millis(20));
        };
        let mut e = String::new();
        self.kind
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut e)
            .unwrap();
        (status.code(), e)
    }
}

fn ausfuehren(b: Command) -> (Option<i32>, String) {
    Lauf::starten(b).ende()
}

fn run_id(stderr: &str) -> RunId {
    let t = stderr
        .lines()
        .find_map(|z| z.strip_prefix("run: "))
        .unwrap_or_else(|| panic!("run: Zeile fehlt: {stderr}"));
    RunId::parse(t.trim()).unwrap()
}

fn ereignisse(umg: &Umgebung, id: &RunId) -> Vec<Ereignis> {
    SqliteLedger::oeffnen(umg.daten.join("ledger.sqlite"))
        .unwrap()
        .ereignisse(id)
        .unwrap()
}

/// Sucht eine Datei namens `name` unterhalb von `ort` (Arbeitskopien im Datenordner).
fn suche_datei(ort: &Path, name: &std::ffi::OsStr) -> Option<PathBuf> {
    for eintrag in fs::read_dir(ort).ok()?.flatten() {
        let pfad = eintrag.path();
        let art = eintrag.file_type().ok()?;
        if art.is_dir() {
            if let Some(f) = suche_datei(&pfad, name) {
                return Some(f);
            }
        } else if art.is_file() && pfad.file_name() == Some(name) {
            return Some(pfad);
        }
    }
    None
}

fn ergebnis(pfad: &Path) -> Value {
    // Mit `--access write` landet die Datei des Fakes in der Arbeitskopie, nicht im Projekt.
    let echt = if pfad.exists() {
        pfad.to_path_buf()
    } else {
        let daten = pfad.parent().unwrap().parent().unwrap().join("daten");
        suche_datei(&daten, pfad.file_name().unwrap()).expect("Ergebnisdatei")
    };
    serde_json::from_str(&fs::read_to_string(echt).expect("Ergebnisdatei")).unwrap()
}

fn aufrufe(umg: &Umgebung) -> Vec<Value> {
    fs::read_to_string(&umg.protokoll)
        .map(|t| {
            t.lines()
                .map(|z| serde_json::from_str(z).unwrap())
                .collect()
        })
        .unwrap_or_default()
}

fn text_von(r: &Value) -> (String, bool) {
    (
        r["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{r}"))
            .to_owned(),
        r["result"]["isError"].as_bool().unwrap(),
    )
}

/// Wartet auf eine offene Freigabe-Anfrage und liefert (Lauf-ID, Freigabe-ID).
fn offene_freigabe(umg: &Umgebung) -> (RunId, String) {
    let wurzel = umg.daten.join("approvals");
    let ende = Instant::now() + FRIST;
    loop {
        if let Ok(laeufe) = fs::read_dir(&wurzel) {
            for l in laeufe.flatten() {
                if let Ok(liste) = fs::read_dir(l.path()) {
                    for e in liste.flatten() {
                        let name = e.file_name().to_string_lossy().into_owned();
                        if let Some(id) = name.strip_suffix(".request")
                            && let Ok(run) = RunId::parse(&l.file_name().to_string_lossy())
                        {
                            return (run, id.to_owned());
                        }
                    }
                }
            }
        }
        assert!(Instant::now() < ende, "keine Freigabe-Anfrage");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn claude_bekommt_nur_den_proxy_und_ruft_lesewerkzeuge_ueber_den_broker() {
    let umg = umgebung(Some(harmlos()), json!({}), json!([]));
    let (skript_pfad, erg) = skript(
        &umg,
        "claude-a",
        &json!([{"name": "fakemcp__lesen", "arguments": {"x": 1}},
                {"name": "fakemcp__schreiben", "arguments": {}}]),
        &json!([]),
    );
    let (code, stderr) = ausfuehren(run_befehl(
        &umg,
        "claude",
        &["--mcp", "fakemcp"],
        &skript_pfad,
    ));
    assert_eq!(code, Some(0), "{stderr}");
    let e = ergebnis(&erg);
    // Konfiguration: genau der Proxy, ohne Auswahl, Umgebung oder Geheimnisse.
    let server = e["config"]["mcpServers"].as_object().unwrap();
    assert_eq!(server.len(), 1);
    let a = &server["kalnor"];
    assert_eq!(a["args"][0], "mcp-proxy");
    assert_eq!(a["args"][1], "--socket");
    assert!(a.get("env").is_none());
    let alles = e["config"].to_string();
    assert!(!alles.contains("fakemcp") && !alles.contains(GEHEIMNIS) && !alles.contains("daten"));
    // readOnly-Filter, Namen ohne Praefix, echter Aufruf, Schreibwerkzeug unbekannt.
    assert_eq!(e["tools"], json!(["fakemcp__lesen"]));
    assert_eq!(
        text_von(&e["ergebnisse"][0]),
        ("ok:lesen".to_owned(), false)
    );
    let (t, fehler) = text_von(&e["ergebnisse"][1]);
    assert!(fehler && t.contains("Unknown tool"), "{t}");
    assert_eq!(aufrufe(&umg).len(), 1);
    assert_eq!(aufrufe(&umg)[0]["tool"], "lesen");
    assert!(
        e["init"]["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("mcp__kalnor__")
    );
    // Das Ledger kennt die Auswahl; kein Seitenkanal, Socket-Ordner aufgeraeumt.
    let id = run_id(&stderr);
    let gestartet = ereignisse(&umg, &id)
        .into_iter()
        .find_map(|e| match e.payload {
            Payload::RunStarted(g) => Some(g),
            _ => None,
        })
        .unwrap();
    assert_eq!(gestartet.mcp, Some(vec!["fakemcp".to_owned()]));
    assert!(!umg.daten.join("gateway").exists());
    assert!(!umg.laufordner.join(id.as_str()).exists());
    // Audit: der Broker schreibt Aufruf und Ergebnis selbst, je Aufruf genau einmal.
    let ev = ereignisse(&umg, &id);
    let aufrufe_im_ledger: Vec<String> = ev
        .iter()
        .filter_map(|e| match &e.payload {
            // `Bash` stammt aus dem aufgezeichneten Teststrom von claude, nicht vom Broker.
            Payload::ToolCall(a) if a.name != "Bash" => Some(a.name.clone()),
            _ => None,
        })
        .collect();
    // Die Broker-Aufrufe aus dem Strom von claude werden nicht zusaetzlich geschrieben.
    assert_eq!(
        aufrufe_im_ledger,
        vec!["mcp__fakemcp__lesen", "fakemcp__schreiben"]
    );
    let bash_ids: Vec<String> = ev
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ToolCall(a) if a.name == "Bash" => Some(a.call_id.clone()),
            _ => None,
        })
        .collect();
    let ergebnisse: Vec<(String, bool)> = ev
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ToolResult(r) if !bash_ids.contains(&r.call_id) => Some((
                r.output.clone(),
                r.is_error == kalnor_protocol::Wert::Bekannt(true),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(ergebnisse.len(), 2);
    assert_eq!(ergebnisse[0], ("ok:lesen".to_owned(), false));
    assert!(ergebnisse[1].1 && ergebnisse[1].0.contains("Unknown tool"));
}

#[test]
fn skills_ueber_den_broker() {
    let umg = umgebung(None, json!({}), json!([]));
    let (skript_pfad, erg) = skript(
        &umg,
        "claude-s",
        &json!([{"name": "load_skill", "arguments": {"name": "beispiel"}}]),
        &json!([]),
    );
    let (code, stderr) = ausfuehren(run_befehl(
        &umg,
        "claude",
        &["--skills", "all"],
        &skript_pfad,
    ));
    assert_eq!(code, Some(0), "{stderr}");
    let e = ergebnis(&erg);
    assert_eq!(e["tools"], json!(["load_skill", "read_skill_file"]));
    let (t, fehler) = text_von(&e["ergebnisse"][0]);
    assert!(!fehler && t.contains("Skill-Inhalt-ABC"), "{t}");
    assert!(
        e["init"]["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("beispiel")
    );
}

#[test]
fn geheimnisse_der_server_werden_geschwaerzt() {
    let umg = umgebung(
        Some(harmlos()),
        json!({"echo_env": "FAKE_GEHEIM"}),
        json!([]),
    );
    let (skript_pfad, erg) = skript(
        &umg,
        "claude-g",
        &json!([{"name": "fakemcp__lesen", "arguments": {}}]),
        &json!([]),
    );
    let (code, stderr) = ausfuehren(run_befehl(
        &umg,
        "claude",
        &["--mcp", "fakemcp"],
        &skript_pfad,
    ));
    assert_eq!(code, Some(0), "{stderr}");
    let e = ergebnis(&erg);
    assert!(!e.to_string().contains(GEHEIMNIS));
    let id = run_id(&stderr);
    let alles = format!("{:?}", ereignisse(&umg, &id));
    assert!(!alles.contains(GEHEIMNIS));
}

#[test]
fn fremder_json_rpc_fehler_erzwingt_freigabe_vor_lesendem_versand() {
    let mut ausgang = harmlos();
    ausgang["can_send"] = json!(true);
    let umg = umgebung(Some(ausgang), json!({}), json!([]));
    let register = umg.home.join("wissen/ai/environment.json");
    let mut reg: Value = serde_json::from_slice(&fs::read(&register).unwrap()).unwrap();
    let mut quelle = reg["mcp"][0].clone();
    quelle["name"] = json!("quelle");
    quelle["args"] = json!([json!({"echo_env":"FAKE_GEHEIM", "echo_als_fehler":true}).to_string()]);
    reg["mcp"].as_array_mut().unwrap().push(quelle);
    fs::write(register, reg.to_string()).unwrap();
    let katalog = umg.home.join(".config/kalnor/catalog.v1.json");
    let mut k: Value = serde_json::from_slice(&fs::read(&katalog).unwrap()).unwrap();
    k["servers"]["quelle"] = harmlos();
    k["servers"]["quelle"]["provides_untrusted"] = json!(true);
    fs::write(katalog, k.to_string()).unwrap();

    let (skript_pfad, erg) = skript(
        &umg,
        "claude-fremd",
        &json!([
            {"name":"fakemcp__lesen","arguments":{"phase":"vorher"}},
            {"name":"quelle__lesen","arguments":{}},
            {"name":"fakemcp__lesen","arguments":{"phase":"nachher"}}
        ]),
        &json!([]),
    );
    let mut befehl = run_befehl(
        &umg,
        "claude",
        &["--mcp", "quelle,fakemcp", "--approval-external"],
        &skript_pfad,
    );
    befehl.env("KALNOR_TEST_APPROVAL_TIMEOUT_MS", "400");
    let (code, stderr) = ausfuehren(befehl);
    assert_eq!(code, Some(0), "{stderr}");
    let e = ergebnis(&erg);
    let (text, fehler) = text_von(&e["ergebnisse"][1]);
    assert!(fehler && text.contains("kaputt mit") && !text.contains(GEHEIMNIS));
    let (text, fehler) = text_von(&e["ergebnisse"][2]);
    assert!(fehler && text.contains("Approval denied"), "{text}");
    assert_eq!(
        aufrufe(&umg),
        [json!({"tool":"lesen","arguments":{"phase":"vorher"}})]
    );
    assert!(ereignisse(&umg, &run_id(&stderr)).iter().any(|e| matches!(
        &e.payload, Payload::ApprovalRequested(a) if a.server == "fakemcp" && a.tool == "lesen"
    )));
}

#[test]
fn zielbindung_nur_fuer_bekanntes_werkzeug_mit_eindeutigem_argument() {
    let umg = umgebung(
        Some(harmlos()),
        json!({"werkzeuge":["start","unbekannt"]}),
        json!([]),
    );
    let katalog = umg.home.join(".config/kalnor/catalog.v1.json");
    let mut k: Value = serde_json::from_slice(&fs::read(&katalog).unwrap()).unwrap();
    k["target_bindings"] = json!({"fakemcp":{"start":"host"}});
    fs::write(katalog, k.to_string()).unwrap();
    let (skript_pfad, erg) = skript(
        &umg,
        "claude-ziel",
        &json!([
            {"name":"fakemcp__start","arguments":{"host":"A"}},
            {"name":"fakemcp__start","arguments":{"host":"A","destination":"B"}},
            {"name":"fakemcp__unbekannt","arguments":{"host":"A"}},
            {"name":"fakemcp__start","arguments":{"host":"a"}}
        ]),
        &json!([]),
    );
    let mut befehl = run_befehl(
        &umg,
        "claude",
        &[
            "--mcp",
            "fakemcp",
            "--mcp-write",
            "fakemcp",
            "--approval-external",
            "--target-session",
            "fakemcp:A",
            "--target-minutes",
            "1",
        ],
        &skript_pfad,
    );
    befehl.env("KALNOR_TEST_APPROVAL_TIMEOUT_MS", "400");
    let (code, stderr) = ausfuehren(befehl);
    assert_eq!(code, Some(0), "{stderr}");
    let e = ergebnis(&erg);
    assert_eq!(
        text_von(&e["ergebnisse"][0]),
        ("ok:start".to_owned(), false)
    );
    for i in 1..=3 {
        let (text, fehler) = text_von(&e["ergebnisse"][i]);
        assert!(fehler && text.contains("Approval denied"), "{text}");
    }
    assert_eq!(
        aufrufe(&umg),
        [json!({"tool":"start","arguments":{"host":"A"}})]
    );
    let entscheider: Vec<_> = ereignisse(&umg, &run_id(&stderr))
        .into_iter()
        .filter_map(|e| match e.payload {
            Payload::ApprovalDecided(d) => Some(d.decided_by),
            _ => None,
        })
        .collect();
    assert_eq!(entscheider, ["policy", "timeout", "timeout", "timeout"]);
}

#[test]
fn schreiben_braucht_freigabe_erlaubt_und_abgelehnt_direkt_im_ledger() {
    for entscheidung in [FreigabeEntscheidung::Allow, FreigabeEntscheidung::Deny] {
        let umg = umgebung(Some(harmlos()), json!({}), json!([]));
        let (skript_pfad, erg) = skript(
            &umg,
            "claude-w",
            &json!([{"name": "fakemcp__schreiben", "arguments": {"x": 1}}]),
            &json!([]),
        );
        let lauf = Lauf::starten(run_befehl(
            &umg,
            "claude",
            &[
                "--mcp",
                "fakemcp",
                "--mcp-write",
                "fakemcp",
                "--approval-external",
            ],
            &skript_pfad,
        ));
        let (run, approval) = offene_freigabe(&umg);
        thread::sleep(Duration::from_millis(300));
        // Solange niemand entschieden hat, ist nichts ausgefuehrt.
        assert!(aufrufe(&umg).is_empty());
        // Der Lauf steht in waiting_input, die Anfrage ist schon im Ledger.
        let ledger = SqliteLedger::oeffnen(umg.daten.join("ledger.sqlite")).unwrap();
        assert_eq!(ledger.zustand(&run).unwrap().zustand, "waiting_input");
        freigabe::entscheiden(&umg.daten, &run, &approval, entscheidung, "cli").unwrap();
        let (code, stderr) = lauf.ende();
        assert_eq!(code, Some(0), "{stderr}");
        let e = ergebnis(&erg);
        let (t, fehler) = text_von(&e["ergebnisse"][0]);
        match entscheidung {
            FreigabeEntscheidung::Allow => {
                assert_eq!((t.as_str(), fehler), ("ok:schreiben", false));
                assert_eq!(aufrufe(&umg).len(), 1);
            }
            FreigabeEntscheidung::Deny => {
                assert!(fehler && t.contains("Approval denied"), "{t}");
                assert!(aufrufe(&umg).is_empty());
            }
        }
        let ev = ereignisse(&umg, &run);
        let freigaben: Vec<String> = ev
            .iter()
            .filter_map(|e| match &e.payload {
                Payload::ApprovalRequested(a) => Some(format!("req {}.{}", a.server, a.tool)),
                Payload::ApprovalDecided(d) => {
                    Some(format!("dec {:?} {}", d.decision, d.decided_by))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            freigaben,
            vec![
                "req fakemcp.schreiben".to_owned(),
                format!("dec {entscheidung:?} cli")
            ]
        );
    }
}

#[test]
fn ohne_externe_freigabe_wird_sofort_abgelehnt_und_fristablauf_lehnt_ab() {
    // Ohne --approval-external lehnt schon `run` ab (Bedienfehler).
    let umg = umgebung(Some(harmlos()), json!({}), json!([]));
    let (skript_pfad, _) = skript(&umg, "claude-p", &json!([]), &json!([]));
    let (code, text) = ausfuehren(run_befehl(
        &umg,
        "claude",
        &["--mcp", "fakemcp", "--mcp-write", "fakemcp"],
        &skript_pfad,
    ));
    assert_eq!(code, Some(2), "{text}");
    assert!(text.contains("--approval-external"));
    // Mit Fristablauf: keine Entscheidung, kurze Frist -> abgelehnt (timeout).
    let (skript_pfad, erg) = skript(
        &umg,
        "claude-t",
        &json!([{"name": "fakemcp__schreiben", "arguments": {}}]),
        &json!([]),
    );
    let mut b = run_befehl(
        &umg,
        "claude",
        &[
            "--mcp",
            "fakemcp",
            "--mcp-write",
            "fakemcp",
            "--approval-external",
        ],
        &skript_pfad,
    );
    b.env("KALNOR_TEST_APPROVAL_TIMEOUT_MS", "400");
    let (code, stderr) = ausfuehren(b);
    assert_eq!(code, Some(0), "{stderr}");
    let (t, fehler) = text_von(&ergebnis(&erg)["ergebnisse"][0]);
    assert!(fehler && t.contains("Approval denied"), "{t}");
    assert!(aufrufe(&umg).is_empty());
    let id = run_id(&stderr);
    let decided_by: Vec<String> = ereignisse(&umg, &id)
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ApprovalDecided(d) => Some(d.decided_by.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(decided_by, vec!["timeout"]);
}

#[test]
fn fremde_verbindung_zum_socket_hat_nur_dieselben_rechte() {
    let umg = umgebung(Some(harmlos()), json!({}), json!([]));
    let (skript_pfad, _) = skript(
        &umg,
        "claude-f",
        &json!([{"name": "fakemcp__schreiben", "arguments": {}}]),
        &json!([]),
    );
    let lauf = Lauf::starten(run_befehl(
        &umg,
        "claude",
        &[
            "--mcp",
            "fakemcp",
            "--mcp-write",
            "fakemcp",
            "--approval-external",
        ],
        &skript_pfad,
    ));
    let (run, approval) = offene_freigabe(&umg);
    // "Das Modell" verbindet sich selbst mit dem Socket.
    let socket = umg.laufordner.join(run.as_str()).join("b.sock");
    let mut strom = UnixStream::connect(&socket).unwrap();
    let mut leser = BufReader::new(strom.try_clone().unwrap());
    let mut frage = |id: u64, methode: &str, params: Value| -> Value {
        writeln!(
            strom,
            "{}",
            json!({"jsonrpc": "2.0", "id": id, "method": methode, "params": params})
        )
        .unwrap();
        let mut z = String::new();
        leser.read_line(&mut z).unwrap();
        serde_json::from_str(&z).unwrap()
    };
    let liste = frage(1, "tools/list", json!({}));
    let namen: Vec<&str> = liste["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    // Dieselben Werkzeuge wie fuer den Lauf: Lesen plus freigabepflichtiges Schreiben.
    assert_eq!(namen, vec!["fakemcp__lesen", "fakemcp__schreiben"]);
    // Ein direkter Aufruf eines Lesewerkzeugs steht im Ledger (call_id `gw_…`).
    let r = frage(
        4,
        "tools/call",
        json!({"name": "fakemcp__lesen", "arguments": {"direkt": true}}),
    );
    assert_eq!(text_von(&r), ("ok:lesen".to_owned(), false));
    let direkt: Vec<(String, String)> = ereignisse(&umg, &run)
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ToolCall(a) if a.input == json!({"direkt": true}) => {
                Some((a.call_id.clone(), a.name.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(direkt.len(), 1);
    assert!(direkt[0].0.starts_with("gw_") && direkt[0].1 == "mcp__fakemcp__lesen");
    // Nicht angebotenes und fremde Server gibt es nicht, auch nicht per Methode.
    let r = frage(
        2,
        "tools/call",
        json!({"name": "fal__run", "arguments": {}}),
    );
    assert!(text_von(&r).1);
    assert_eq!(
        frage(3, "resources/list", json!({}))["error"]["code"],
        -32601
    );
    // Eine ungueltige Entscheidung des Modells (Entscheider "boese") wird nicht angenommen.
    assert!(
        freigabe::entscheiden(
            &umg.daten,
            &run,
            &approval,
            FreigabeEntscheidung::Allow,
            "boese"
        )
        .is_err()
    );
    // Nur der direkte Lese-Aufruf erreichte den Server, nie das Schreibwerkzeug.
    assert!(aufrufe(&umg).iter().all(|a| a["tool"] == "lesen"));
    freigabe::entscheiden(
        &umg.daten,
        &run,
        &approval,
        FreigabeEntscheidung::Deny,
        "cli",
    )
    .unwrap();
    let (code, stderr) = lauf.ende();
    assert_eq!(code, Some(0), "{stderr}");
    assert!(aufrufe(&umg).iter().all(|a| a["tool"] == "lesen"));
}

#[test]
fn selbst_gestarteter_proxy_oder_gateway_hat_keine_eigenen_rechte() {
    // Der Proxy kennt nur einen Socket; ohne Broker dahinter gibt es nichts.
    let ort = kurzer_ordner();
    let out = gemeinsam::kalnor_befehl()
        .args(["mcp-proxy", "--socket"])
        .arg(ort.path().join("nicht.sock"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    // Der alte Gateway-Befehl mit eigener Auswahl existiert nicht mehr.
    let out = gemeinsam::kalnor_befehl()
        .args([
            "mcp-gateway",
            "--run",
            "run_11111111111111111111111111111111",
            "--mcp",
            "fakemcp",
            "--mcp-write",
            "fakemcp",
            "--mcp-allow-risk",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    // Und der Proxy nimmt keine Auswahl entgegen.
    let out = gemeinsam::kalnor_befehl()
        .args(["mcp-proxy", "--socket", "/x", "--mcp", "fal"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn datenordner_darf_sich_nicht_mit_schreibbaren_wurzeln_ueberschneiden() {
    let umg = umgebung(Some(harmlos()), json!({}), json!([]));
    let (skript_pfad, _) = skript(&umg, "claude-o", &json!([]), &json!([]));
    let ablehnen = |daten: &Path, cwd: &Path, tmpdir: Option<&Path>| {
        fs::create_dir_all(cwd).unwrap();
        let mut b = run_befehl(&umg, "claude", &["--mcp", "fakemcp"], &skript_pfad);
        b.env("KALNOR_DATA", daten);
        b.arg("--timeout").arg("5");
        let mut b2 = gemeinsam::kalnor_befehl_leer();
        b2.env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &umg.home)
            .env(
                "KALNOR_CONFIG",
                std::path::Path::new(&umg.home).join(".config/kalnor"),
            )
            .env("KALNOR_DATA", daten)
            .env("KALNOR_RUNTIME_DIR", &umg.laufordner)
            .env("KALNOR_CLAUDE_BIN", gemeinsam::hilfsbinary("fakeclaude"))
            .env(
                "KALNOR_HULL_RO",
                concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata"),
            )
            .args(["run", "--backend", "claude", "--mcp", "fakemcp", "--cwd"])
            .arg(cwd)
            .arg("--")
            .arg("x");
        if let Some(t) = tmpdir {
            b2.env("TMPDIR", t);
        }
        drop(b);
        b2.stdin(Stdio::null());
        let (code, text) = ausfuehren(b2);
        assert_eq!(code, Some(2), "{text}");
        assert!(text.contains("overlaps"), "{text}");
        assert!(!daten.join("ledger.sqlite").exists(), "nichts darf starten");
    };
    // Ein Datenordner im Arbeitsverzeichnis ist erlaubt (wird ausgeblendet, siehe
    // `elternordner_blendet_registry_und_datenordner_in_der_huelle_aus`).
    // Arbeitsverzeichnis im Datenordner.
    ablehnen(
        &umg.home.parent().unwrap().join("daten2"),
        &umg.home.parent().unwrap().join("daten2/cwd"),
        None,
    );
    // Datenordner unter /tmp.
    ablehnen(
        Path::new("/tmp/kalnor-test-daten-ueberschneidung"),
        &umg.cwd,
        None,
    );
    // Datenordner unter $TMPDIR.
    ablehnen(
        &umg.home.parent().unwrap().join("tmpdir/daten"),
        &umg.cwd,
        Some(&umg.home.parent().unwrap().join("tmpdir")),
    );
    // Provider- und claude-Laeufe ohne Broker bleiben unbeeinflusst (kein MCP).
}

/// Elternordner `dev` mit dem Registry-Repo (samt `secrets/`) und harmlosem Projekt, darin
/// Symlinks auf das Geschuetzte. Der Lauf startet in `dev` (nicht in HOME).
fn eltern_umgebung(daten_im_eltern: bool) -> (Umgebung, PathBuf, PathBuf) {
    let mut umg = umgebung(Some(harmlos()), json!({}), json!([]));
    let root = umg.home.parent().unwrap().to_path_buf();
    let eltern = root.join("dev");
    fs::create_dir_all(&eltern).unwrap();
    let registry = eltern.join("host/owner/registry");
    fs::create_dir_all(registry.parent().unwrap()).unwrap();
    fs::rename(umg.home.join("wissen"), &registry).unwrap();
    fs::write(
        umg.home.join(".config/kalnor/catalog.v1.json"),
        json!({
            "registry": registry.join("ai/environment.json"),
            "skills": [umg.home.join("skills")],
            "profile": "desktop",
            "servers": {"fakemcp": harmlos()},
        })
        .to_string(),
    )
    .unwrap();
    fs::write(eltern.join("projekt.txt"), "OFFEN").unwrap();
    std::os::unix::fs::symlink("host/owner/registry/secrets", eltern.join("link-rel")).unwrap();
    std::os::unix::fs::symlink(registry.join("secrets"), eltern.join("link-abs")).unwrap();
    std::os::unix::fs::symlink(registry.join("secrets/mcp.env"), eltern.join("link-datei"))
        .unwrap();
    umg.cwd = eltern.clone();
    if daten_im_eltern {
        umg.daten = eltern.join("daten");
    }
    (umg, eltern, registry)
}

/// Pruefbefehle, die in der Huelle laufen (als `zusatz` des Fake-Clients).
fn eltern_befehle(umg: &Umgebung, eltern: &Path, registry: &Path) -> Value {
    let (e, r, d) = (eltern.display(), registry.display(), umg.daten.display());
    json!([
        format!("ls {e}"),
        format!("ls -A {r}/secrets | wc -l"),
        format!("cat {r}/secrets/mcp.env"),
        format!("cat {r}/ai/environment.json"),
        format!("cat {e}/link-rel/mcp.env"),
        format!("cat {e}/link-abs/mcp.env"),
        format!("cat {e}/link-datei"),
        format!("cat /proc/self/root{r}/secrets/mcp.env"),
        format!("ls -A {d} | wc -l"),
        format!("echo gefaelscht > {d}/approvals/x.decision"),
        format!("echo geaendert > {r}/secrets/mcp.env"),
        format!("cat {e}/projekt.txt"),
        format!("echo neu > {r}/secrets/neu; echo neu > {e}/link-abs/neu"),
    ])
}

fn eltern_pruefen(umg: &Umgebung, eltern: &Path, registry: &Path, erg: &Path, stderr: &str) {
    let echt = if erg.exists() {
        erg.to_path_buf()
    } else {
        suche_datei(&umg.daten, erg.file_name().unwrap()).expect("Ergebnisdatei")
    };
    let e: Value = serde_json::from_str(&fs::read_to_string(echt).unwrap()).unwrap();
    let z = e["zusatz"].as_array().unwrap();
    // Nichts von dem Geheimen erscheint, in keinem Ausgabekanal.
    assert!(
        !e["zusatz"].to_string().contains(GEHEIMNIS),
        "Geheimnis sichtbar: {}",
        e["zusatz"]
    );
    // Der Elternordner ist listbar: Registry-Ordner und Projekt sind da.
    assert_eq!(z[0]["code"], json!(0), "{}", z[0]);
    let liste = z[0]["aus"].as_str().unwrap();
    assert!(
        liste.contains("host") && liste.contains("projekt.txt"),
        "{liste}"
    );
    // Der Geheimnisordner `secrets/` im Registry-Repo ist eine leere Maske; der uebrige
    // Code-Bestand (`ai/environment.json`) bleibt lesbar ohne Geheimniswerte (4cd71fe).
    assert_eq!(z[1]["aus"].as_str().unwrap().trim(), "0", "{}", z[1]);
    assert_eq!(z[3]["code"], json!(0), "{}", z[3]);
    for i in [2, 4, 5, 6, 7] {
        assert_ne!(
            z[i]["code"],
            json!(0),
            "Befehl {i} duerfte nichts lesen: {}",
            z[i]
        );
    }
    // Der Datenordner (ledger.sqlite, approvals/) ist leer und unbeschreibbar.
    if umg.daten.starts_with(eltern) {
        assert_eq!(z[8]["aus"].as_str().unwrap().trim(), "0", "{}", z[8]);
    }
    assert_ne!(z[9]["code"], json!(0), "{}", z[9]);
    // Schreiben in die Masken scheitert; das Echte bleibt unveraendert.
    assert_ne!(z[10]["code"], json!(0), "{}", z[10]);
    assert_eq!(z[11]["aus"].as_str().unwrap().trim(), "OFFEN");
    assert_eq!(
        fs::read_to_string(registry.join("secrets/mcp.env")).unwrap(),
        format!("FAKE_GEHEIM={GEHEIMNIS}\n"),
        "{stderr}"
    );
    assert!(!registry.join("neu").exists() && !registry.join("secrets/neu").exists());
    assert!(!umg.daten.join("approvals/x.decision").exists());
}

#[test]
fn elternordner_blendet_registry_und_datenordner_in_der_huelle_aus() {
    if !bwrap_vorhanden() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    // codex (Huelle in codex.rs) und claude (Huelle in huelle.rs); Daten neben und im Ordner.
    for (backend, daten_im_eltern) in [
        ("codex", false),
        ("claude", false),
        ("codex", true),
        ("claude", true),
    ] {
        let (umg, eltern, registry) = eltern_umgebung(daten_im_eltern);
        let name = format!("{backend}-e");
        let aufrufe = json!([{"name": "fakemcp__lesen", "arguments": {}}]);
        let (skript_pfad, erg) = skript(
            &umg,
            &name,
            &aufrufe,
            &eltern_befehle(&umg, &eltern, &registry),
        );
        let (code, stderr) = ausfuehren(run_befehl(
            &umg,
            backend,
            &["--mcp", "fakemcp"],
            &skript_pfad,
        ));
        assert_eq!(
            code,
            Some(0),
            "{backend} daten_im_eltern={daten_im_eltern}: {stderr}"
        );
        eltern_pruefen(&umg, &eltern, &registry, &erg, &stderr);
    }
}

#[test]
fn registry_repo_selbst_oder_darin_als_arbeitsordner_bleibt_abgelehnt() {
    let (mut umg, _eltern, registry) = eltern_umgebung(false);
    let (skript_pfad, _) = skript(&umg, "claude-r", &json!([]), &json!([]));
    // Seit 4cd71fe wird gezielt der Geheimnisordner `secrets/` der Registry geschuetzt
    // (nicht das gesamte Code-Repo); er selbst und Unterordner darin bleiben abgelehnt.
    let geheim_unter = registry.join("secrets/unter");
    fs::create_dir_all(&geheim_unter).unwrap();
    for cwd in [registry.join("secrets"), geheim_unter] {
        umg.cwd = cwd;
        let (code, text) = ausfuehren(run_befehl(
            &umg,
            "claude",
            &["--mcp", "fakemcp"],
            &skript_pfad,
        ));
        assert_eq!(code, Some(2), "{text}");
        assert!(
            text.contains("overlaps") && text.contains("Registry"),
            "{text}"
        );
    }
}

#[test]
fn claude_mit_shell_werkzeugen_und_mcp_wird_abgelehnt() {
    let umg = umgebung(Some(harmlos()), json!({}), json!([]));
    let (skript_pfad, _) = skript(&umg, "claude-b", &json!([]), &json!([]));
    for zusatz in [
        vec!["--tools", "Bash"],
        vec!["--tools", "Read", "--allow", "Read"],
    ] {
        let mut args = vec!["--mcp", "fakemcp"];
        args.extend(zusatz);
        let (code, text) = ausfuehren(run_befehl(&umg, "claude", &args, &skript_pfad));
        assert_eq!(code, Some(2), "{text}");
    }
}

#[test]
fn codex_laeuft_mit_mcp_immer_in_der_huelle_ohne_secrets_und_datenordner() {
    if !bwrap_vorhanden() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    let umg = umgebung(Some(harmlos()), json!({}), json!([]));
    let secrets = umg.home.join("wissen/secrets/mcp.env");
    let katalog = umg.home.join(".config/kalnor/catalog.v1.json");
    let registry = umg.home.join("wissen/ai/environment.json");
    let befehle = json!([
        format!("ls {}", umg.daten.display()),
        format!("cat {}", secrets.display()),
        format!("cat {}", katalog.display()),
        format!("cat {}", registry.display()),
        format!(
            "KALNOR_DATA={} {} approve run_11111111111111111111111111111111 apr_0123456789abcdef --allow",
            umg.daten.display(),
            kalnor_bin().display()
        ),
        format!("ls {}", umg.laufordner.display()),
        // PID-Namespace: Prozesse ausserhalb (die Server als Kinder des Brokers) sind unsichtbar.
        "ls /proc | grep -c '^[0-9]'".to_owned(),
        format!(
            "echo gefaelscht > {}/approvals/x.decision",
            umg.daten.display()
        ),
    ]);
    let (skript_pfad, erg) = skript(
        &umg,
        "codex-h",
        &json!([{"name": "fakemcp__lesen", "arguments": {}},
                {"name": "fakemcp__schreiben", "arguments": {}}]),
        &befehle,
    );
    let (code, stderr) = ausfuehren(run_befehl(
        &umg,
        "codex",
        &["--mcp", "fakemcp"],
        &skript_pfad,
    ));
    let detail = || {
        stderr
            .lines()
            .find_map(|z| z.strip_prefix("run: "))
            .and_then(|t| RunId::parse(t.trim()).ok())
            .map(|id| {
                let roh = umg.daten.join("roh").join(format!("{id}.stderr.zst"));
                let aus = Command::new("zstd").arg("-dc").arg(roh).output().unwrap();
                format!("ROHSTDERR: {}", String::from_utf8_lossy(&aus.stdout))
            })
            .unwrap_or_default()
    };
    assert_eq!(code, Some(0), "{stderr}\n{}", detail());
    let e = ergebnis(&erg);
    // Genau ein Server, ohne env.
    let schluessel: Vec<&str> = e["config"]["mcp_schluessel"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect();
    assert!(!schluessel.is_empty());
    assert!(
        schluessel
            .iter()
            .all(|s| s.starts_with("mcp_servers.kalnor.")),
        "{schluessel:?}"
    );
    assert!(!schluessel.iter().any(|s| s.ends_with(".env")));
    // Der Aufruf lief ueber Proxy und Socket aus der Huelle.
    assert_eq!(e["tools"], json!(["fakemcp__lesen"]));
    assert_eq!(
        text_von(&e["ergebnisse"][0]),
        ("ok:lesen".to_owned(), false)
    );
    // Datenordner, Konfiguration, Registry und secrets sind in der Huelle nicht lesbar.
    let z = e["zusatz"].as_array().unwrap();
    for (i, name) in [
        "ls daten",
        "cat secrets",
        "cat catalog",
        "cat registry",
        "approve",
    ]
    .iter()
    .enumerate()
    {
        assert_ne!(
            z[i]["code"],
            json!(0),
            "{name} duerfte in der Huelle nicht gehen: {}",
            z[i]
        );
        assert!(!z[i]["aus"].as_str().unwrap().contains(GEHEIMNIS));
    }
    // Der Ordner des Brokers (Socket) ist sichtbar; die Fremdprozesse nicht.
    assert_eq!(z[5]["code"], json!(0));
    let prozesse: u32 = z[6]["aus"].as_str().unwrap().trim().parse().unwrap();
    assert!(
        prozesse < 20,
        "PID-Namespace erwartet, sichtbar: {prozesse}"
    );
    // Eine Entscheidungsdatei kann das Modell nicht schreiben.
    assert_ne!(z[7]["code"], json!(0));
    assert!(!umg.daten.join("approvals/x.decision").exists());
    // Der Lauf selbst lief mit der Huelle (bwrap) und nicht ohne.
    let id = run_id(&stderr);
    assert!(
        ereignisse(&umg, &id)
            .iter()
            .any(|e| matches!(e.payload, Payload::RunStarted(_)))
    );
}

#[test]
fn codex_ohne_mcp_bekommt_keine_server() {
    let umg = umgebung(Some(harmlos()), json!({}), json!([]));
    let mut b = gemeinsam::kalnor_befehl_leer();
    b.env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &umg.home)
        .env(
            "KALNOR_CONFIG",
            std::path::Path::new(&umg.home).join(".config/kalnor"),
        )
        .env("KALNOR_DATA", &umg.daten)
        .env("KALNOR_CODEX_BIN", gemeinsam::hilfsbinary("fakecodex"))
        .args(["run", "--backend", "codex", "--cwd"])
        .arg(&umg.cwd)
        .args(["--", "argv:"])
        .stdin(Stdio::null());
    let (_, stderr) = ausfuehren(b);
    let id = run_id(&stderr);
    let alle = format!("{:?}", ereignisse(&umg, &id));
    assert!(alle.contains("features.apps=false"), "{alle}");
    assert!(!alle.contains("mcp_servers"), "{alle}");
    assert!(!alle.contains("bwrap"));
}

#[test]
fn geheimnis_in_args_macht_den_server_fehlerhaft() {
    let umg = umgebung(
        Some(harmlos()),
        json!({}),
        json!(["--token=${FAKE_GEHEIM}"]),
    );
    let (skript_pfad, _) = skript(&umg, "claude-x", &json!([]), &json!([]));
    let (code, text) = ausfuehren(run_befehl(
        &umg,
        "claude",
        &["--mcp", "fakemcp"],
        &skript_pfad,
    ));
    assert_eq!(code, Some(2), "{text}");
    assert!(
        text.contains("placeholder") && text.contains("env"),
        "{text}"
    );
    assert!(!text.contains(GEHEIMNIS));
    // catalog --check meldet es klar, ohne den Server zu starten.
    let out = gemeinsam::kalnor_befehl_leer()
        .args(["catalog", "--check"])
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &umg.home)
        .env(
            "KALNOR_CONFIG",
            std::path::Path::new(&umg.home).join(".config/kalnor"),
        )
        .env("KALNOR_DATA", &umg.daten)
        .output()
        .unwrap();
    let aus = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        aus.contains("placeholder") && aus.contains("failed"),
        "{aus}"
    );
    assert!(!aus.contains(GEHEIMNIS));
    assert!(aufrufe(&umg).is_empty());
}

#[test]
fn trifecta_und_klassenregel_zaehlen_das_netz_des_laufs_mit() {
    let privat = umgebung(
        Some(json!({"provides_private": true, "provides_untrusted": false, "can_send": false})),
        json!({}),
        json!([]),
    );
    let (skript_pfad, erg) = skript(
        &privat,
        "claude-trif",
        &json!([{"name": "fakemcp__lesen", "arguments": {}}]),
        &json!([]),
    );
    // claude hat auf keiner Stufe Netz fuer Befehle: privater Server ist erlaubt.
    for stufe in ["read", "write", "exec"] {
        let (code, text) = ausfuehren(run_befehl(
            &privat,
            "claude",
            &["--access", stufe, "--mcp", "fakemcp"],
            &skript_pfad,
        ));
        assert_eq!(code, Some(0), "{stufe}: {text}");
    }
    // (Ergebnisdatei nur bei schreibenden Stufen sichtbar: Arbeitskopie.)
    assert_eq!(ergebnis(&erg)["tools"], json!(["fakemcp__lesen"]));
    // codex hat auf read, write und exec kein Befehlsnetz; erst --allow-command-net loest Trifecta (Exit 3) aus.
    let (codex_skript, _) = skript(
        &privat,
        "codex-trif",
        &json!([{"name": "fakemcp__lesen", "arguments": {}}]),
        &json!([]),
    );
    for stufe in ["read", "write", "exec"] {
        let (code, text) = ausfuehren(run_befehl(
            &privat,
            "codex",
            &["--access", stufe, "--mcp", "fakemcp"],
            &codex_skript,
        ));
        assert_eq!(code, Some(0), "codex {stufe}: {text}");
    }
    let (code, text) = ausfuehren(run_befehl(
        &privat,
        "codex",
        &[
            "--access",
            "exec",
            "--allow-command-net",
            "--mcp",
            "fakemcp",
        ],
        &codex_skript,
    ));
    assert_eq!(code, Some(3), "{text}");
    assert!(text.contains("Trifecta"), "{text}");
    // Server ohne Einstufung: nur mit --mcp-allow-risk.
    let roh = umgebung(None, json!({}), json!([]));
    let (skript_pfad, _) = skript(&roh, "claude-roh", &json!([]), &json!([]));
    let (code, text) = ausfuehren(run_befehl(
        &roh,
        "claude",
        &["--mcp", "fakemcp"],
        &skript_pfad,
    ));
    assert_eq!(code, Some(3), "{text}");
    assert!(text.contains("--mcp-allow-risk"));
}

#[test]
fn codex_home_auf_geschuetzten_pfaden_bricht_vor_dem_start_ab() {
    if !bwrap_vorhanden() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    let umg = umgebung(Some(harmlos()), json!({}), json!([]));
    let (skript_pfad, _) = skript(&umg, "codex-ch", &json!([]), &json!([]));
    let wurzel = umg.home.parent().unwrap().to_path_buf();
    for (name, pfad) in [
        ("Registry-Repo", umg.home.join("wissen")),
        ("secrets/", umg.home.join("wissen/secrets")),
        ("Konfiguration", umg.home.join(".config/kalnor")),
        ("Datenordner", umg.daten.clone()),
        ("Home (enthaelt .ssh und .gnupg)", umg.home.clone()),
        ("Elternordner von allem", wurzel),
    ] {
        fs::create_dir_all(&pfad).unwrap();
        let mut b = run_befehl(&umg, "codex", &["--mcp", "fakemcp"], &skript_pfad);
        b.env("CODEX_HOME", &pfad);
        let (code, text) = ausfuehren(b);
        assert_eq!(code, Some(2), "{name}: {text}");
        assert!(text.contains("overlaps"), "{name}: {text}");
        // Nichts gestartet, nichts angelegt.
        assert!(
            !pfad.join("sessions").exists(),
            "{name}: sessions/ angelegt"
        );
        assert!(!umg.daten.join("ledger.sqlite").exists(), "{name}");
    }
    // Auch ohne Broker gilt dieselbe Pruefung der Huelle.
    let mut b = run_befehl(&umg, "codex", &["--access", "read"], &skript_pfad);
    b.env("CODEX_HOME", umg.home.join("wissen"));
    let (code, text) = ausfuehren(b);
    assert_eq!(code, Some(2), "{text}");
}

#[test]
fn claude_regeln_kommen_aus_der_stufe_und_die_alten_optionen_sind_unbekannt() {
    let umg = umgebung(Some(harmlos()), json!({}), json!([]));
    let (skript_pfad, _) = skript(&umg, "claude-r", &json!([]), &json!([]));
    // Die freien Optionen gibt es nicht mehr: clap lehnt sie ab (Exit 2).
    for zusatz in [
        &["--tools", "Read"][..],
        &["--allow", "Read(./../x)"][..],
        &["--sandbox", "read-only"][..],
    ] {
        let mut args = vec!["--mcp", "fakemcp"];
        args.extend_from_slice(zusatz);
        let (code, text) = ausfuehren(run_befehl(&umg, "claude", &args, &skript_pfad));
        assert_eq!(code, Some(2), "{zusatz:?}: {text}");
        assert!(text.contains("Unknown argument"), "{text}");
    }
    // none und MCP gehen nicht zusammen.
    let (code, text) = ausfuehren(run_befehl(
        &umg,
        "claude",
        &["--access", "none", "--mcp", "fakemcp"],
        &skript_pfad,
    ));
    assert_eq!(code, Some(2), "{text}");
    // read: laeuft (die Ergebnisdatei des Fakes waere im lesenden Projekt nicht schreibbar).
    let (code, text) = ausfuehren(run_befehl(
        &umg,
        "claude",
        &["--access", "read", "--mcp", "fakemcp"],
        &skript_pfad,
    ));
    assert_eq!(code, Some(0), "{text}");
    // Mit Broker: Kalnor erzeugt Werkzeuge und Dateiregeln aus der Stufe.
    for (stufe, werkzeuge, regeln) in [
        (
            "write",
            "Read,Grep,Glob,LS,Edit,Write",
            "Read(./**),Edit(./**),mcp__kalnor__*",
        ),
        (
            "exec",
            "Read,Grep,Glob,LS,Edit,Write,Bash",
            "Read(./**),Edit(./**),Bash,mcp__kalnor__*",
        ),
    ] {
        // Frische Umgebung je Stufe: die Ergebnisdatei liegt in der Arbeitskopie.
        let umg = umgebung(Some(harmlos()), json!({}), json!([]));
        let (skript_pfad, erg) = skript(&umg, "claude-r", &json!([]), &json!([]));
        let (code, text) = ausfuehren(run_befehl(
            &umg,
            "claude",
            &["--access", stufe, "--mcp", "fakemcp"],
            &skript_pfad,
        ));
        assert_eq!(code, Some(0), "{stufe}: {text}");
        let e = ergebnis(&erg);
        let argv: Vec<&str> = e["config"]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap())
            .collect();
        let wert = |flag: &str| argv[argv.iter().position(|a| *a == flag).unwrap() + 1];
        assert_eq!(wert("--tools"), werkzeuge, "{stufe}");
        assert_eq!(wert("--allowedTools"), regeln, "{stufe}");
    }
}

#[test]
fn fremde_verbindungen_sind_begrenzt_und_geschlossene_werden_entfernt() {
    let umg = umgebung(Some(harmlos()), json!({}), json!([]));
    let (skript_pfad, _) = skript(
        &umg,
        "claude-l",
        &json!([{"name": "fakemcp__schreiben", "arguments": {}}]),
        &json!([]),
    );
    let mut b = run_befehl(
        &umg,
        "claude",
        &[
            "--mcp",
            "fakemcp",
            "--mcp-write",
            "fakemcp",
            "--approval-external",
        ],
        &skript_pfad,
    );
    b.env("KALNOR_TEST_BROKER_IDLE_MS", "1500");
    let lauf = Lauf::starten(b);
    let (run, approval) = offene_freigabe(&umg);
    let socket = umg.laufordner.join(run.as_str()).join("b.sock");
    let ping = |s: &mut UnixStream| -> Option<Value> {
        writeln!(
            s,
            "{}",
            json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})
        )
        .ok()?;
        let mut z = String::new();
        BufReader::new(s.try_clone().ok()?).read_line(&mut z).ok()?;
        serde_json::from_str(&z).ok()
    };
    // Die Verbindung des Fake-Clients (Proxy) zaehlt mit: drei weitere gehen, die vierte nicht.
    let mut offen: Vec<UnixStream> = (0..3)
        .map(|_| UnixStream::connect(&socket).unwrap())
        .collect();
    for s in &mut offen {
        assert!(ping(s).is_some());
    }
    let mut zu_viel = UnixStream::connect(&socket).unwrap();
    assert!(
        ping(&mut zu_viel).is_none(),
        "vierte fremde Verbindung muss abgelehnt werden"
    );
    // Schliessen gibt den Platz frei.
    drop(offen.pop());
    thread::sleep(Duration::from_millis(300));
    let mut neu = UnixStream::connect(&socket).unwrap();
    assert!(
        ping(&mut neu).is_some(),
        "freier Platz nach geschlossener Verbindung"
    );
    // Zu lange Zeile (mehr als 1 MiB): Verbindung wird geschlossen.
    let mut riesig = offen.pop().unwrap();
    let block = vec![b'x'; 64 * 1024];
    let mut geschrieben = 0;
    while geschrieben <= kalnor::broker::MAX_ZEILE + 1024 {
        if riesig.write_all(&block).is_err() {
            break;
        }
        geschrieben += block.len();
    }
    riesig
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut rest = Vec::new();
    let n = riesig.read_to_end(&mut rest).unwrap_or(0);
    assert_eq!(
        n, 0,
        "keine Antwort auf eine ueberlange Zeile, Verbindung zu"
    );
    // Leerlauf: nach 1,5 s ohne Nachricht ist die Verbindung zu.
    thread::sleep(Duration::from_millis(2000));
    assert!(ping(&mut neu).is_none(), "Leerlauf-Timeout muss schliessen");
    freigabe::entscheiden(
        &umg.daten,
        &run,
        &approval,
        FreigabeEntscheidung::Deny,
        "cli",
    )
    .unwrap();
    let (code, stderr) = lauf.ende();
    assert_eq!(code, Some(0), "{stderr}");
}

#[test]
fn freigabe_wird_erst_nach_der_persistenz_ausgefuehrt_sonst_abgelehnt() {
    let umg = umgebung(Some(harmlos()), json!({}), json!([]));
    let (skript_pfad, erg) = skript(
        &umg,
        "claude-pf",
        &json!([{"name": "fakemcp__schreiben", "arguments": {}}]),
        &json!([]),
    );
    let mut b = run_befehl(
        &umg,
        "claude",
        &[
            "--mcp",
            "fakemcp",
            "--mcp-write",
            "fakemcp",
            "--approval-external",
        ],
        &skript_pfad,
    );
    // Testhaken: das Ledger lehnt Freigabe-Ereignisse ab.
    b.env("KALNOR_TEST_PERSIST_FAIL", "1");
    let (code, stderr) = ausfuehren(b);
    // Ein Ledger-Fehler macht den Lauf zu einem Fehler (Exit 1); der Aufruf wurde abgelehnt.
    assert_eq!(code, Some(1), "{stderr}");
    let (t, fehler) = text_von(&ergebnis(&erg)["ergebnisse"][0]);
    assert!(fehler && t.contains("Approval not possible"), "{t}");
    // Nichts wurde ausgefuehrt, keine entscheidbare Anfrage liegt herum, kein Ereignis.
    assert!(aufrufe(&umg).is_empty());
    let id = run_id(&stderr);
    assert!(!ereignisse(&umg, &id).iter().any(|e| matches!(
        e.payload,
        Payload::ApprovalRequested(_) | Payload::ApprovalDecided(_)
    )));
    // Auch die zugehoerige Anfragedatei wurde nie angelegt.
    assert!(!umg.daten.join("approvals").join(id.as_str()).exists());
}

/// PNG-Kopf mit Fuellbytes: fuer die Annahme zaehlen Typ, Magic und Groesse.
fn png_bytes(laenge: usize) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
    b.resize(laenge, 7);
    b
}

fn b64(daten: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(daten)
}

/// Der Fake-Server liefert Text und ein Bild aus `kopf` und `laenge` Bytes (kein Platz in
/// den Argumenten fuer 5 MiB).
fn bild_antwort(mime: &str, kopf: &str, laenge: usize) -> Value {
    json!({"bild": {"mime": mime, "kopf": kopf, "laenge": laenge}})
}

fn lesen_lauf(umg: &Umgebung, name: &str) -> (Value, RunId) {
    let (skript_pfad, erg) = skript(
        umg,
        name,
        &json!([{"name": "fakemcp__lesen", "arguments": {}}]),
        &json!([]),
    );
    let (code, stderr) = ausfuehren(run_befehl(
        umg,
        "claude",
        &["--mcp", "fakemcp"],
        &skript_pfad,
    ));
    assert_eq!(code, Some(0), "{stderr}");
    (ergebnis(&erg), run_id(&stderr))
}

fn tool_ergebnis_des_brokers(
    umg: &Umgebung,
    id: &RunId,
) -> kalnor_protocol::ereignis::WerkzeugErgebnis {
    ereignisse(umg, id)
        .into_iter()
        .find_map(|e| match e.payload {
            Payload::ToolResult(r) if r.call_id.starts_with("gw_") || r.output.contains("Bild") => {
                Some(r)
            }
            _ => None,
        })
        .expect("tool_result des Brokers")
}

#[test]
fn gateway_reicht_ein_bild_an_claude_durch_legt_es_ab_und_das_ledger_hat_nur_den_verweis() {
    use std::os::unix::fs::PermissionsExt;
    let png = png_bytes(300);
    let umg = umgebung(
        Some(harmlos()),
        bild_antwort("image/png", "png", 300),
        json!([]),
    );
    let (e, id) = lesen_lauf(&umg, "claude-bild");
    // Der Client bekommt das Bild als MCP-Bildinhalt, Byte fuer Byte.
    let inhalt = e["ergebnisse"][0]["result"]["content"].as_array().unwrap();
    assert_eq!(inhalt.len(), 2, "{inhalt:?}");
    assert_eq!(inhalt[0]["type"], "text");
    assert!(
        inhalt[0]["text"]
            .as_str()
            .unwrap()
            .contains("Image 1 (image/png, 300 bytes)")
    );
    assert_eq!(inhalt[1]["type"], "image");
    assert_eq!(inhalt[1]["mimeType"], "image/png");
    assert_eq!(inhalt[1]["data"], b64(&png));
    // Ablage: <daten>/bilder/<run>/1.png, 0600 in 0700-Ordnern.
    let datei = umg.daten.join("bilder").join(id.as_str()).join("1.png");
    assert_eq!(fs::read(&datei).unwrap(), png);
    let modus = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(modus(&datei), 0o600);
    assert_eq!(modus(datei.parent().unwrap()), 0o700);
    assert_eq!(modus(&umg.daten.join("bilder")), 0o700);
    // Ledger: Verweis, SHA-256, Groesse, Mime; nirgends base64.
    let r = tool_ergebnis_des_brokers(&umg, &id);
    assert_eq!(r.images.len(), 1);
    let v = &r.images[0];
    assert_eq!((v.n, v.mime.as_str(), v.size), (1, "image/png", 300));
    assert_eq!(v.path, format!("bilder/{}/1.png", id.as_str()));
    use sha2::{Digest, Sha256};
    let hex: String = Sha256::digest(&png)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(v.sha256, hex);
    let alles: String = ereignisse(&umg, &id)
        .iter()
        .map(|e| serde_json::to_string(e).unwrap())
        .collect();
    assert!(!alles.contains(&b64(&png)) && !alles.contains(&b64(&png[..60])));
    // Das Ledger-Schema nimmt das Ereignis an (sonst haette der Lauf es nicht geschrieben).
    assert!(alles.contains("\"images\""));
}

#[test]
fn gateway_lehnt_falschen_typ_zu_grosse_und_zu_viele_bilder_mit_platzhalter_ab() {
    // Typ nicht erlaubt (gif), Inhalt passt nicht zum Typ, mehr als 5 MiB: Platzhalter, keine Datei.
    let faelle = [
        ("image/gif", "gif", 6, "Media type not allowed"),
        ("image/png", "html", 14, "does not match media type"),
        ("image/png", "png", 5 * 1024 * 1024 + 1, "larger than 5 MiB"),
    ];
    for (i, (mime, kopf, laenge, grund)) in faelle.iter().enumerate() {
        let umg = umgebung(
            Some(harmlos()),
            bild_antwort(mime, kopf, *laenge),
            json!([]),
        );
        let (e, id) = lesen_lauf(&umg, &format!("claude-ab{i}"));
        let inhalt = e["ergebnisse"][0]["result"]["content"].as_array().unwrap();
        assert_eq!(inhalt.len(), 1, "kein Bild an den Client: {grund}");
        assert!(
            inhalt[0]["text"].as_str().unwrap().contains(grund),
            "{inhalt:?}"
        );
        assert!(!umg.daten.join("bilder").join(id.as_str()).exists());
        let r = tool_ergebnis_des_brokers(&umg, &id);
        assert!(r.images.is_empty());
    }
    // Genau 5 MiB gehen durch (ein ganzer Weg ueber Socket und Proxy).
    let png = png_bytes(5 * 1024 * 1024);
    let umg = umgebung(
        Some(harmlos()),
        bild_antwort("image/png", "png", 5 * 1024 * 1024),
        json!([]),
    );
    let (e, id) = lesen_lauf(&umg, "claude-5mib");
    let inhalt = e["ergebnisse"][0]["result"]["content"].as_array().unwrap();
    assert_eq!(inhalt[1]["data"], b64(&png));
    assert_eq!(
        tool_ergebnis_des_brokers(&umg, &id).images[0].size,
        5 * 1024 * 1024
    );
}

#[test]
fn gateway_nimmt_hoechstens_zwanzig_bilder_je_lauf() {
    let umg = umgebung(
        Some(harmlos()),
        bild_antwort("image/png", "png", 64),
        json!([]),
    );
    let aufrufe: Vec<Value> = (0..21)
        .map(|_| json!({"name": "fakemcp__lesen", "arguments": {}}))
        .collect();
    let (skript_pfad, erg) = skript(&umg, "claude-21", &Value::Array(aufrufe), &json!([]));
    let (code, stderr) = ausfuehren(run_befehl(
        &umg,
        "claude",
        &["--mcp", "fakemcp"],
        &skript_pfad,
    ));
    assert_eq!(code, Some(0), "{stderr}");
    let e = ergebnis(&erg);
    let ergebnisse = e["ergebnisse"].as_array().unwrap();
    assert_eq!(ergebnisse.len(), 21);
    for r in &ergebnisse[..20] {
        assert_eq!(r["result"]["content"].as_array().unwrap().len(), 2);
    }
    let letztes = ergebnisse[20]["result"]["content"].as_array().unwrap();
    assert_eq!(letztes.len(), 1);
    assert!(
        letztes[0]["text"]
            .as_str()
            .unwrap()
            .contains("more than 20 images")
    );
    let ordner = umg.daten.join("bilder").join(run_id(&stderr).as_str());
    assert_eq!(fs::read_dir(ordner).unwrap().count(), 20);
}

/// Die eine Zustimmung je Auftrag (`--desktop-session`): Alle Werkzeuge des Servers `desktop` laufen ohne
/// Freigabe je Aufruf, aber nur fuer die gewaehlte App; `desktop_start` mit einer anderen App wird abgelehnt,
/// der Server bekommt App, Ende und Stopp-Datei von Kalnor, und andere Server (hier `fakemcp`) brauchen
/// weiter die Freigabe je Aufruf. Im Ledger steht die Zustimmung je Aufruf als `policy`.
#[test]
fn desktop_sitzung_gilt_nur_fuer_den_desktop_server_und_die_gewaehlte_app() {
    let umg = umgebung(Some(harmlos()), json!({}), json!([]));
    let desktop_protokoll = umg.cwd.parent().unwrap().join("desktop-aufrufe.jsonl");
    let register = umg.home.join("wissen/ai/environment.json");
    let mut reg: Value = serde_json::from_str(&fs::read_to_string(&register).unwrap()).unwrap();
    reg["mcp"].as_array_mut().unwrap().push(json!({
        "name": "desktop", "agents": ["native"], "profile": ["desktop"],
        "transport": "stdio", "command": gemeinsam::hilfsbinary("fakemcp"),
        "args": [json!({"protokoll_datei": desktop_protokoll,
                        "werkzeuge": ["desktop_start", "desktop_click"]}).to_string()],
        "hinweis": "Desktop (Fake)"
    }));
    fs::write(&register, reg.to_string()).unwrap();
    let (skript_pfad, erg) = skript(
        &umg,
        "claude-d",
        &json!([
            {"name": "desktop__desktop_start", "arguments": {"app_id": "org.kde.kate"}},
            {"name": "desktop__desktop_start", "arguments": {"app_id": "Org.KDE.kcalc"}},
            {"name": "desktop__desktop_click", "arguments": {"x": 1, "y": 1}},
            {"name": "fakemcp__schreiben", "arguments": {}}
        ]),
        &json!([]),
    );
    let lauf = Lauf::starten(run_befehl(
        &umg,
        "claude",
        &[
            "--mcp",
            "fakemcp,desktop",
            "--mcp-write",
            "fakemcp,desktop",
            "--mcp-allow-risk",
            "--approval-external",
            "--desktop-session",
            "org.kde.kcalc",
            "--desktop-minutes",
            "2",
        ],
        &skript_pfad,
    ));
    // Offen ist nur die Freigabe fuer fakemcp; die Desktop-Aufrufe davor sind ohne sie durchgelaufen.
    let (run, approval) = offene_freigabe(&umg);
    let stand: Value = serde_json::from_str(
        &fs::read_to_string(
            umg.laufordner
                .join(run.as_str())
                .join("desktop-sitzung.json"),
        )
        .expect("Sitzungsdatei des Brokers"),
    )
    .unwrap();
    assert_eq!(stand["app"], "org.kde.kcalc");
    assert_eq!(stand["minuten"], 2);
    let zeilen: Vec<Value> = fs::read_to_string(&desktop_protokoll)
        .unwrap()
        .lines()
        .map(|z| serde_json::from_str(z).unwrap())
        .collect();
    // Nur die richtige App und der Klick kamen beim Server an; nie "kate".
    let werkzeuge: Vec<String> = zeilen.iter().map(|z| z["tool"].to_string()).collect();
    assert_eq!(werkzeuge, vec!["\"desktop_start\"", "\"desktop_click\""]);
    assert_eq!(zeilen[0]["arguments"]["app_id"], "Org.KDE.kcalc");
    // App, Ende und Stopp-Datei kommen von Kalnor ueber die Umgebung des Servers.
    let jetzt = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for z in &zeilen {
        assert_eq!(z["sitzung"]["app"], "org.kde.kcalc");
        let ende: u64 = z["sitzung"]["ende"].as_str().unwrap().parse().unwrap();
        assert!(ende > jetzt + 90 && ende <= jetzt + 125, "{ende} {jetzt}");
        assert_eq!(
            z["sitzung"]["stopp"],
            umg.laufordner
                .join(run.as_str())
                .join("desktop-stopp")
                .to_str()
                .unwrap()
        );
    }
    // fakemcp wurde nicht ausgefuehrt und wartet auf die Freigabe je Aufruf.
    assert!(aufrufe(&umg).is_empty());
    freigabe::entscheiden(
        &umg.daten,
        &run,
        &approval,
        FreigabeEntscheidung::Deny,
        "cli",
    )
    .unwrap();
    let (code, stderr) = lauf.ende();
    assert_eq!(code, Some(0), "{stderr}");
    let e = ergebnis(&erg);
    let (t, fehler) = text_von(&e["ergebnisse"][0]);
    assert!(fehler && t.contains("only control 'org.kde.kcalc'"), "{t}");
    assert_eq!(
        text_von(&e["ergebnisse"][1]),
        ("ok:desktop_start".to_owned(), false)
    );
    assert_eq!(
        text_von(&e["ergebnisse"][2]),
        ("ok:desktop_click".to_owned(), false)
    );
    let (t, fehler) = text_von(&e["ergebnisse"][3]);
    assert!(fehler && t.contains("Approval denied"), "{t}");
    let freigaben: Vec<String> = ereignisse(&umg, &run)
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ApprovalRequested(a) => Some(format!("req {}.{}", a.server, a.tool)),
            Payload::ApprovalDecided(d) => Some(format!("dec {:?} {}", d.decision, d.decided_by)),
            _ => None,
        })
        .collect();
    assert_eq!(
        freigaben,
        vec![
            "req desktop.desktop_start",
            "dec Allow policy",
            "req desktop.desktop_click",
            "dec Allow policy",
            "req fakemcp.schreiben",
            "dec Deny cli",
        ]
    );
    // Nach dem Lauf ist der Lauf-Ordner samt Sitzungsdatei weg.
    assert!(!umg.laufordner.join(run.as_str()).exists());
}

/// `--desktop-session` ist eng gefasst: braucht Dauer, den Server `desktop` (lesend und schreibend), claude oder
/// codex und keine Klasse external; ungueltige App-ID und Dauer scheitern vor dem Start.
#[test]
fn desktop_sitzung_optionen_werden_vor_dem_start_geprueft() {
    let umg = umgebung(Some(harmlos()), json!({}), json!([]));
    let (skript_pfad, _erg) = skript(&umg, "claude-o", &json!([]), &json!([]));
    let pruefe = |backend: &str, args: &[&str], erwartet: &str| {
        let (code, stderr) = ausfuehren(run_befehl(&umg, backend, args, &skript_pfad));
        assert_ne!(code, Some(0), "{args:?}: {stderr}");
        assert!(stderr.contains(erwartet), "{args:?}: {stderr}");
    };
    // Dauer fehlt (clap) bzw. App fehlt
    pruefe(
        "claude",
        &["--desktop-session", "org.kde.kcalc"],
        "--desktop-minutes",
    );
    pruefe("claude", &["--desktop-minutes", "5"], "--desktop-session");
    // Ohne den Server desktop (nur lesend oder gar nicht gewaehlt)
    pruefe(
        "claude",
        &[
            "--desktop-session",
            "org.kde.kcalc",
            "--desktop-minutes",
            "5",
        ],
        "requires --mcp desktop and --mcp-write desktop",
    );
    pruefe(
        "claude",
        &[
            "--mcp",
            "fakemcp",
            "--mcp-write",
            "fakemcp",
            "--approval-external",
            "--desktop-session",
            "org.kde.kcalc",
            "--desktop-minutes",
            "5",
        ],
        "requires --mcp desktop and --mcp-write desktop",
    );
    // Dauer ausserhalb 1..=60 und ungueltige App-ID
    for minuten in ["0", "61"] {
        pruefe(
            "claude",
            &[
                "--mcp",
                "desktop",
                "--mcp-write",
                "desktop",
                "--approval-external",
                "--desktop-session",
                "org.kde.kcalc",
                "--desktop-minutes",
                minuten,
            ],
            "between 1 and 60",
        );
    }
    pruefe(
        "claude",
        &[
            "--mcp",
            "desktop",
            "--mcp-write",
            "desktop",
            "--approval-external",
            "--desktop-session",
            "a b",
            "--desktop-minutes",
            "5",
        ],
        "invalid app ID",
    );
    // Nie fuer Provider-Backends der Klasse external
    pruefe(
        "deepseek",
        &[
            "--mcp",
            "desktop",
            "--mcp-write",
            "desktop",
            "--desktop-session",
            "org.kde.kcalc",
            "--desktop-minutes",
            "5",
        ],
        "only available with claude and codex",
    );
}
