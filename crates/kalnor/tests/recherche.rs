#![cfg(target_os = "linux")]

//! Recherche-Modus (`run --research-browser`): Gespraeche ohne Projekt (Zugriff none) bekommen
//! genau den Server `playwrightIsolated` mit fester Werkzeugliste, ohne Freigabe je Schritt.
//! Fakeclaude spielt den MCP-Client, `fakemcp` den Browser-Server (mit Schreibwerkzeugen ohne
//! readOnlyHint). Die Tests brauchen cgroups und bwrap wie `broker`.

mod gemeinsam;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protocol::{Payload, RunId};
use serde_json::{Value, json};

const SERVER: &str = "playwrightIsolated";
const ALLE: [&str; 14] = [
    "browser_navigate",
    "browser_navigate_back",
    "browser_snapshot",
    "browser_take_screenshot",
    "browser_wait_for",
    "browser_tabs",
    "browser_close",
    "browser_click",
    "browser_type",
    "browser_fill_form",
    "browser_press_key",
    "browser_evaluate",
    "browser_run_code_unsafe",
    "browser_file_upload",
];

struct Umgebung {
    _tmp: tempfile::TempDir,
    _lauf: tempfile::TempDir,
    home: PathBuf,
    daten: PathBuf,
    cwd: PathBuf,
    laufordner: PathBuf,
    protokoll: PathBuf,
}

fn umgebung(einstufung: Option<Value>) -> Umgebung {
    let tmp = tempfile::Builder::new()
        .prefix("re")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let basis = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from("/dev/shm"));
    let lauf = tempfile::Builder::new()
        .prefix("at")
        .tempdir_in(basis)
        .unwrap();
    fs::set_permissions(
        lauf.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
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
    let fake = json!({"protokoll_datei": protokoll, "werkzeuge": ALLE});
    schreibe(
        home.join("wissen/ai/environment.json"),
        json!({
            "repo_basis": home.join("repos"),
            "mcp": [{
                "name": SERVER, "agents": ["native"], "profile": ["desktop"],
                "transport": "stdio", "command": gemeinsam::hilfsbinary("fakemcp"),
                "args": [fake.to_string()],
                "hinweis": "Eigener Browser"
            }]
        })
        .to_string(),
    );
    let mut katalog = json!({
        "registry": home.join("wissen/ai/environment.json"),
        "profile": "desktop"
    });
    if let Some(e) = einstufung {
        katalog["servers"] = json!({SERVER: e});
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

impl Umgebung {
    /// Bei Zugriff none liegt kein Projekt in der Huelle: Skript und Strom des Fakes stehen in
    /// einem eigenen Ordner, den `KALNOR_HULL_RO` lesend einblendet.
    fn skripte(&self) -> PathBuf {
        self.daten.parent().unwrap().join("skripte")
    }
}

fn browser() -> Value {
    json!({"provides_private": false, "provides_untrusted": true, "can_send": true})
}

fn skript(umg: &Umgebung, aufrufe: &Value) -> PathBuf {
    fs::create_dir_all(umg.skripte()).unwrap();
    let strom = umg.skripte().join("a.strom.jsonl");
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdaten/claude/claude-run.jsonl"),
        &strom,
    )
    .unwrap();
    // Keine Ergebnisdatei: bei Zugriff none ist die Arbeitskopie nicht schreibbar; geprueft
    // wird ueber das Ledger und das Protokoll des Servers.
    let pfad = umg.skripte().join("a.skript.json");
    fs::write(
        &pfad,
        json!({"strom": strom, "aufrufe": aufrufe, "zusatz": []}).to_string(),
    )
    .unwrap();
    pfad
}

fn befehl(umg: &Umgebung, backend: &str, args: &[&str], skript: &Path) -> Command {
    let mut b = gemeinsam::kalnor_befehl_leer();
    b.env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &umg.home)
        .env("KALNOR_CONFIG", umg.home.join(".config/kalnor"))
        .env("KALNOR_DATA", &umg.daten)
        .env("KALNOR_RUNTIME_DIR", &umg.laufordner)
        .env("KALNOR_CLAUDE_BIN", gemeinsam::hilfsbinary("fakeclaude"))
        .env(
            "KALNOR_HULL_RO",
            format!(
                "{}:{}",
                concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdaten"),
                umg.skripte().display()
            ),
        )
        .env("KALNOR_CODEX_BIN", gemeinsam::hilfsbinary("fakecodex"))
        .arg("run")
        .arg("--cwd")
        .arg(&umg.cwd)
        .arg("--backend")
        .arg(backend)
        .args(args)
        .arg("--")
        .arg(format!("mcp:{}", skript.display()));
    b.stdin(Stdio::null()).stdout(Stdio::null());
    b
}

fn ausfuehren(mut b: Command) -> (Option<i32>, String) {
    b.stderr(Stdio::piped());
    let mut kind = b.spawn().unwrap();
    let ende = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(s) = kind.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < ende, "Frist");
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut e = String::new();
    kind.stderr.take().unwrap().read_to_string(&mut e).unwrap();
    (status.code(), e)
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

fn bereit() -> bool {
    Path::new("/usr/bin/bwrap").is_file()
}

#[test]
fn recherche_bietet_nur_die_feste_liste_und_lehnt_alles_andere_hart_ab() {
    if !bereit() {
        return;
    }
    let umg = umgebung(Some(browser()));
    let p = |n: &str| format!("{SERVER}__{n}");
    let sk = skript(
        &umg,
        &json!([
            {"name": p("browser_navigate"), "arguments": {"url": "https://1.1.1.1/x?q=1"}},
            {"name": p("browser_click"), "arguments": {"ref": "e1"}},
            {"name": p("browser_type"), "arguments": {"text": "x"}},
            {"name": p("browser_evaluate"), "arguments": {"function": "()=>1"}},
            {"name": p("browser_navigate"), "arguments": {"url": "file:///etc/passwd"}},
            {"name": p("browser_navigate"), "arguments": {"url": "http://127.0.0.1:8080/"}},
            {"name": p("browser_take_screenshot"), "arguments": {"filename": "x.png"}},
            {"name": p("browser_take_screenshot"), "arguments": {"type": "png"}},
            {"name": p("browser_tabs"), "arguments": {"action": "new"}},
            {"name": p("browser_tabs"), "arguments": {"action": "list"}}
        ]),
    );
    // Ohne --approval-external: es darf keine Freigabe geben (alles laeuft ohne Freigabe oder wird abgelehnt).
    let (code, stderr) = ausfuehren(befehl(
        &umg,
        "claude",
        &["--access", "none", "--research-browser"],
        &sk,
    ));
    assert_eq!(code, Some(0), "{stderr}");
    let id = RunId::parse(
        stderr
            .lines()
            .find_map(|z| z.strip_prefix("run: "))
            .unwrap()
            .trim(),
    )
    .unwrap();
    let ev = SqliteLedger::oeffnen(umg.daten.join("ledger.sqlite"))
        .unwrap()
        .ereignisse(&id)
        .unwrap();
    // Ergebnisse der Broker-Aufrufe in Reihenfolge (die Bash-Zeilen stammen aus dem Teststrom).
    let bash_ids: Vec<String> = ev
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ToolCall(a) if a.name == "Bash" => Some(a.call_id.clone()),
            _ => None,
        })
        .collect();
    let r: Vec<(String, bool)> = ev
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ToolResult(x) if !bash_ids.contains(&x.call_id) => Some((
                x.output.clone(),
                x.is_error == kalnor_protocol::Wert::Bekannt(true),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(r.len(), 10, "{r:?}");
    assert_eq!(r[0], ("ok:browser_navigate".to_owned(), false));
    // click, type, evaluate: nicht angeboten, nie beim Server.
    for x in &r[1..=3] {
        assert!(x.1 && x.0.contains("Unknown tool"), "{x:?}");
    }
    // file:// und Loopback: hart abgelehnt, nie beim Server.
    for x in &r[4..=5] {
        assert!(x.1 && x.0.contains("Research mode"), "{x:?}");
    }
    // Bildschirmfoto mit filename abgelehnt, ohne erlaubt; tabs new abgelehnt, list erlaubt.
    assert!(r[6].1 && r[6].0.contains("filename"));
    assert_eq!(r[7], ("ok:browser_take_screenshot".to_owned(), false));
    assert!(r[8].1 && r[8].0.contains("list and select"));
    assert_eq!(r[9], ("ok:browser_tabs".to_owned(), false));
    let beim_server: Vec<String> = aufrufe(&umg)
        .iter()
        .map(|a| a["tool"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        beim_server,
        [
            "browser_navigate",
            "browser_take_screenshot",
            "browser_tabs"
        ]
    );
    // Ledger: Auswahl genau der Server, keine Freigabe.
    let gestartet = ev
        .iter()
        .find_map(|e| match &e.payload {
            Payload::RunStarted(g) => Some(g.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(gestartet.mcp, Some(vec![SERVER.to_owned()]));
    assert_eq!(gestartet.mcp_write, Some(vec![]));
    assert!(
        !ev.iter()
            .any(|e| matches!(e.payload, Payload::ApprovalRequested(_)))
    );
}

#[test]
fn recherche_gilt_nur_mit_none_claude_codex_und_ohne_andere_werkzeuge() {
    if !bereit() {
        return;
    }
    let umg = umgebung(Some(browser()));
    let sk = skript(&umg, &json!([]));
    let pruefe = |backend: &str, args: &[&str], enthaelt: &str| {
        let (code, stderr) = ausfuehren(befehl(&umg, backend, args, &sk));
        assert_eq!(code, Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains(enthaelt), "{args:?}: {stderr}");
    };
    // Stufe: nur none.
    pruefe(
        "claude",
        &["--access", "read", "--research-browser"],
        "only valid with --access none",
    );
    pruefe(
        "claude",
        &["--research-browser"],
        "only valid with --access none",
    );
    // Keine Mischung mit MCP/Skills/Schreiben/Risiko.
    for extra in [
        &["--mcp", "x"][..],
        &["--mcp-write", "x"],
        &["--mcp-allow-risk"],
        &["--skills", "all"],
    ] {
        let mut a = vec!["--access", "none", "--research-browser"];
        a.extend(extra);
        pruefe("claude", &a, "cannot be combined");
    }
    // Nur claude und codex (Gateway).
    pruefe(
        "deepseek",
        &["--access", "none", "--research-browser"],
        "only available with claude and codex",
    );
    // Ohne Recherche bleibt none ohne Server abgelehnt.
    pruefe(
        "claude",
        &["--access", "none", "--mcp", SERVER],
        "disables tools",
    );
}

#[test]
fn recherche_braucht_einen_eingestuften_server_ohne_private_daten() {
    if !bereit() {
        return;
    }
    for (einstufung, grund) in [
        (None, "ohne Einstufung"),
        (
            Some(json!({"provides_private": true, "provides_untrusted": false, "can_send": false})),
            "keine privaten",
        ),
    ] {
        let umg = umgebung(einstufung);
        let sk = skript(&umg, &json!([]));
        let (code, stderr) = ausfuehren(befehl(
            &umg,
            "claude",
            &["--access", "none", "--research-browser"],
            &sk,
        ));
        assert_ne!(code, Some(0), "{grund}: {stderr}");
        assert!(
            stderr.contains("Classify") || stderr.contains("private"),
            "{grund}: {stderr}"
        );
        assert!(aufrufe(&umg).is_empty());
    }
}
