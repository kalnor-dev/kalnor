#![cfg(target_os = "linux")]

//! E2E-Integrationstests fuer `kalnor run --backend agy` mit Fake-`agy` (`KALNOR_AGY_BIN`):
//! prueft `bwrap`-Huelle, isolierten D-Bus-Secret-Service-Proxy (`/tmp/agy-bus`),
//! ephemere `--settings` & `$HOME/.gemini/config/mcp_config.json` (`--ro-bind`),
//! Ausblenden von Host-`~/.gemini`, `~/.ssh`, `~/.gnupg` und `KALNOR_DATA`,
//! Overlay-Arbeitskopie (`write`), `agy-sessions` sowie MCP-Gateway (`fakemcp`).

mod gemeinsam;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use kalnor::geheimnis_proxy::{GeheimnisEintrag, GeheimnisProxy};
use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protokoll::ereignis::LaufEndStatus;
use kalnor_protokoll::{Payload, RunId, Wert};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

const BWRAP: &str = "/usr/bin/bwrap";
const DBUS_DAEMON: &str = "/usr/bin/dbus-daemon";
const GDBUS: &str = "/usr/bin/gdbus";
const PYTHON3: &str = "/usr/bin/python3";
const SYNTH_TOKEN: &str = "synthetischer-agy-e2e-token-0001";
const GEHEIMNIS: &str = "MCP_TEST_GEHEIMNIS_AGY_4711";
const CONV_ID: &str = "0195a1b2-3c4d-7e8f-9a0b-1c2d3e4f5a6b";

fn kurzer_ordner() -> tempfile::TempDir {
    let basis = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from("/dev/shm"));
    let ort = tempfile::Builder::new()
        .prefix("ag")
        .tempdir_in(basis)
        .expect("kurzer Temp-Ordner");
    fs::set_permissions(ort.path(), fs::Permissions::from_mode(0o700)).unwrap();
    ort
}

fn hat_werkzeuge() -> bool {
    [BWRAP, DBUS_DAEMON, GDBUS, PYTHON3]
        .iter()
        .all(|p| Path::new(p).is_file())
}

fn run_id_aus_stderr(stderr: &str) -> RunId {
    let text = stderr
        .lines()
        .find_map(|z| z.strip_prefix("run: "))
        .map(str::trim)
        .expect("run: Zeile in stderr");
    RunId::parse(text).expect("RunId parsen")
}

#[test]
#[cfg(target_os = "linux")]
fn run_agy_e2e_mit_bwrap_proxy_store_settings_mcp_config_und_overlay() {
    if !hat_werkzeuge() {
        eprintln!("bwrap/dbus-daemon/gdbus/python3 fehlt, E2E-Test uebersprungen");
        return;
    }

    let tmp = tempfile::Builder::new()
        .prefix("agy-e2e")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let rt_dir = kurzer_ordner();
    let host_bus_dir = kurzer_ordner();

    let home = root.join("home");
    let daten = root.join("daten");
    let cwd = root.join("cwd");
    let bin_dir = root.join("bin");
    for d in [&home, &daten, &cwd] {
        fs::create_dir_all(d).unwrap();
    }
    fs::create_dir_all(home.join(".ssh")).unwrap();
    fs::create_dir_all(home.join(".gnupg")).unwrap();
    fs::create_dir_all(home.join(".gemini/antigravity-cli/conversations")).unwrap();
    fs::create_dir_all(home.join(".gemini/config")).unwrap();
    fs::write(home.join(".ssh/id_test"), "GEHEIM-SSH").unwrap();
    fs::write(home.join(".gnupg/key"), "GEHEIM-GPG").unwrap();
    fs::write(
        home.join(".gemini/antigravity-cli/settings.json"),
        "GEHEIM-GLOBAL-SETTINGS",
    )
    .unwrap();
    fs::write(
        home.join(".gemini/antigravity-cli/conversations/echt.json"),
        "GEHEIM-ECHTE-KONVERSATION",
    )
    .unwrap();
    fs::write(
        home.join(".gemini/config/mcp_config.json"),
        "GEHEIM-GLOBAL-MCP",
    )
    .unwrap();
    fs::write(cwd.join("README.md"), "Projektinhalt\n").unwrap();

    let host_proxy = GeheimnisProxy::starten_mit_store_in(
        host_bus_dir.path(),
        vec![GeheimnisEintrag::fuer_agy(SYNTH_TOKEN.as_bytes().to_vec())],
    )
    .expect("synthetischer Host-Secret-Proxy");

    let fake_agy = fake_agy_schreiben(&bin_dir, &daten, true);

    let ausgang = gemeinsam::kalnor_befehl_leer()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &home)
        .env("KALNOR_DATA", &daten)
        .env("KALNOR_RUNTIME_DIR", rt_dir.path())
        .env("KALNOR_AGY_BIN", &fake_agy)
        .env("DBUS_SESSION_BUS_ADDRESS", host_proxy.bus_adresse())
        .args([
            "run",
            "--backend",
            "agy",
            "--cwd",
            cwd.to_str().unwrap(),
            "--access",
            "write",
            "--model",
            "gemini-4-neon-high",
            "--effort",
            "medium",
            "--",
            "Erstelle neu.txt",
        ])
        .output()
        .expect("kalnor run starten");

    let stdout = String::from_utf8_lossy(&ausgang.stdout);
    let stderr = String::from_utf8_lossy(&ausgang.stderr);
    if !ausgang.status.success() {
        let id = run_id_aus_stderr(&stderr);
        let ev = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).map(|l| l.ereignisse(&id));
        let raw_stderr = fs::read_to_string(
            daten.join("raw").join(format!("{}.stderr", id.as_str())),
        )
        .or_else(|_| fs::read_to_string(daten.join("raw").join(id.as_str()).join("stderr")));
        panic!("stdout: {stdout}\nstderr: {stderr}\nevents: {ev:?}\nraw_stderr: {raw_stderr:?}");
    }
    assert!(stderr.contains("status: succeeded"), "stderr: {stderr}");
    assert_eq!(stdout.trim(), "Antwort aus Fake-Agy.");

    // 1. Echtes Projekt bleibt unveraendert; Aenderung liegt in der Overlay-Arbeitskopie.
    assert!(!cwd.join("neu.txt").exists());
    let run_id = run_id_aus_stderr(&stderr);
    let aenderungen_aus = gemeinsam::kalnor_befehl()
        .env("KALNOR_DATA", &daten)
        .args(["changes", run_id.as_str(), "--json"])
        .output()
        .expect("kalnor changes");
    assert!(
        aenderungen_aus.status.success(),
        "changes stdout: {}\nchanges stderr: {}",
        String::from_utf8_lossy(&aenderungen_aus.stdout),
        String::from_utf8_lossy(&aenderungen_aus.stderr)
    );
    let aenderungen_json: Value = serde_json::from_slice(&aenderungen_aus.stdout).unwrap();
    let eintraege = aenderungen_json["entries"].as_array().unwrap();
    assert!(
        eintraege.iter().any(|e| e["path"] == "neu.txt"),
        "{aenderungen_json}"
    );

    // 2. Sitzungsablage liegt isoliert unter KALNOR_DATA/agy-sessions/<sha256>.
    let cwd_kanon = fs::canonicalize(&cwd).unwrap();
    let schluessel: String = Sha256::digest(cwd_kanon.as_os_str().as_encoded_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let sitzung_datei = daten
        .join("agy-sessions")
        .join(&schluessel)
        .join(format!("{CONV_ID}.json"));
    assert!(
        sitzung_datei.is_file(),
        "Sitzungsdatei fehlt: {}",
        sitzung_datei.display()
    );
    assert!(
        !home
            .join(format!(
                ".gemini/antigravity-cli/conversations/{CONV_ID}.json"
            ))
            .exists()
    );

    // 3. Ephemerer Runtime-Ordner und Proxy-Socket wurden per Drop aufgeraeumt.
    let rest: Vec<_> = fs::read_dir(rt_dir.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(
        rest.is_empty(),
        "Runtime-Ordner nicht aufgeraeumt: {rest:?}"
    );

    // 4. Ledger enthaelt RunStarted, AssistantText, Usage (google) und RunEnded (Completed).
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    let ereignisse = ledger.ereignisse(&run_id).unwrap();
    let gestartet = ereignisse
        .iter()
        .find_map(|e| match &e.payload {
            Payload::RunStarted(rs) => Some(rs),
            _ => None,
        })
        .expect("RunStarted fehlt");
    assert_eq!(gestartet.backend, "agy");
    assert_eq!(gestartet.session_id, Wert::Bekannt(CONV_ID.to_owned()));
    assert_eq!(
        gestartet.model,
        Wert::Bekannt("gemini-4-neon-high".to_owned())
    );
    assert_eq!(gestartet.effort.as_deref(), Some("medium"));

    let usage = ereignisse
        .iter()
        .find_map(|e| match &e.payload {
            Payload::Usage(u) => Some(u),
            _ => None,
        })
        .expect("Usage fehlt");
    assert_eq!(usage.provider, "google");
    assert_eq!(usage.input_tokens, Wert::Bekannt(42));
    assert_eq!(usage.output_tokens, Wert::Bekannt(9));

    let beendet = ereignisse
        .iter()
        .find_map(|e| match &e.payload {
            Payload::RunFinished(re) => Some(re),
            _ => None,
        })
        .expect("RunFinished fehlt");
    assert_eq!(beendet.status, LaufEndStatus::Completed);
}

#[test]
#[cfg(target_os = "linux")]
fn run_agy_mit_gateway_schreibt_kalnor_proxy_in_mcp_config_ohne_geheimnisse() {
    if !hat_werkzeuge() {
        eprintln!("bwrap/dbus-daemon/gdbus/python3 fehlt, E2E-Test uebersprungen");
        return;
    }

    let tmp = tempfile::Builder::new()
        .prefix("agy-gw")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let rt_dir = kurzer_ordner();
    let home = root.join("home");
    let daten = root.join("daten");
    let cwd = root.join("cwd");
    let bin_dir = root.join("bin");
    let protokoll = root.join("aufrufe.jsonl");
    for d in [&home, &daten, &cwd] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(cwd.join("README.md"), "Test\n").unwrap();

    let fake_cfg = json!({"protokoll_datei": protokoll}).to_string();
    fs::create_dir_all(home.join("wissen/ai")).unwrap();
    fs::write(
        home.join("wissen/ai/environment.json"),
        json!({
            "repo_basis": home.join("repos"),
            "mcp": [{
                "name": "fakemcp",
                "agents": ["native"],
                "profile": ["desktop"],
                "transport": "stdio",
                "command": gemeinsam::hilfsbinary("fakemcp"),
                "args": [fake_cfg],
                "env": {"FAKE_GEHEIM": "${FAKE_GEHEIM}"},
                "hinweis": "Lokaler Testserver"
            }]
        })
        .to_string(),
    )
    .unwrap();
    fs::create_dir_all(home.join("wissen/secrets")).unwrap();
    fs::write(
        home.join("wissen/secrets/mcp.env"),
        format!("FAKE_GEHEIM={GEHEIMNIS}\n"),
    )
    .unwrap();
    fs::create_dir_all(home.join(".config/kalnor")).unwrap();
    fs::write(
        home.join(".config/kalnor/catalog.v1.json"),
        json!({
            "registry": home.join("wissen/ai/environment.json"),
            "skills": [],
            "profile": "desktop",
            "servers": {
                "fakemcp": {"provides_private": false, "provides_untrusted": false, "can_send": false}
            }
        })
        .to_string(),
    )
    .unwrap();

    let fake_agy = fake_agy_schreiben(&bin_dir, &daten, false);

    let ausgang = gemeinsam::kalnor_befehl_leer()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &home)
        .env("KALNOR_CONFIG", home.join(".config/kalnor"))
        .env("KALNOR_DATA", &daten)
        .env("KALNOR_RUNTIME_DIR", rt_dir.path())
        .env("KALNOR_AGY_BIN", &fake_agy)
        .args([
            "run",
            "--backend",
            "agy",
            "--cwd",
            cwd.to_str().unwrap(),
            "--access",
            "read",
            "--mcp",
            "fakemcp",
            "--",
            "Pruefe Gateway",
        ])
        .output()
        .expect("kalnor run mit gateway");

    let stdout = String::from_utf8_lossy(&ausgang.stdout);
    let stderr = String::from_utf8_lossy(&ausgang.stderr);
    if !ausgang.status.success() {
        let id = run_id_aus_stderr(&stderr);
        let ev = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).map(|l| l.ereignisse(&id));
        let raw_stderr = fs::read_to_string(
            daten.join("raw").join(format!("{}.stderr", id.as_str())),
        )
        .or_else(|_| fs::read_to_string(daten.join("raw").join(id.as_str()).join("stderr")));
        panic!("stdout: {stdout}\nstderr: {stderr}\nevents: {ev:?}\nraw_stderr: {raw_stderr:?}");
    }

    let cwd_kanon = fs::canonicalize(&cwd).unwrap();
    let schluessel: String = Sha256::digest(cwd_kanon.as_os_str().as_encoded_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let sitzung_datei = daten
        .join("agy-sessions")
        .join(&schluessel)
        .join(format!("{CONV_ID}.json"));
    let protokoll_inhalt: Value =
        serde_json::from_str(&fs::read_to_string(sitzung_datei).unwrap()).unwrap();
    let mcp = &protokoll_inhalt["mcp_gesehen"];
    assert_eq!(mcp["mcpServers"]["kalnor"]["disabled"], false);
    assert!(mcp["mcpServers"]["kalnor"].get("env").is_none());
    let mcp_text = mcp.to_string();
    assert!(!mcp_text.contains(GEHEIMNIS));
    assert!(!mcp_text.contains("fakemcp"));
    let allow = protokoll_inhalt["settings_gesehen"]["permissions"]["allow"]
        .as_array()
        .unwrap();
    assert!(allow.iter().any(|v| v == "call_mcp_tool"));
    let deny = protokoll_inhalt["settings_gesehen"]["permissions"]["deny"]
        .as_array()
        .unwrap();
    assert!(deny.iter().any(|v| v == "write_to_file"));
}

fn fake_agy_schreiben(ordner: &Path, daten: &Path, expect_token: bool) -> PathBuf {
    fs::create_dir_all(ordner).unwrap();
    fs::set_permissions(ordner, fs::Permissions::from_mode(0o700)).unwrap();
    let skript = ordner.join("agy");
    let erwartete_token_sha = Sha256::digest(SYNTH_TOKEN.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let daten_ledger = daten.join("ledger.sqlite");
    let code = format!(
        r#"#!/usr/bin/python3
import hashlib, json, os, re, subprocess, sys, traceback

try:
    args = sys.argv[1:]
    def flag_val(name):
        for i, a in enumerate(args):
            if a == name and i + 1 < len(args):
                return args[i + 1]
        return None

    assert flag_val("--output-format") == "stream-json", f"output-format fehlt: {{args}}"
    mode = flag_val("--mode")
    assert mode in (None, "accept-edits"), f"mode ungueltig: {{mode}}"
    settings_pfad = flag_val("--settings")
    assert settings_pfad and os.path.isabs(settings_pfad), f"settings fehlt: {{args}}"

    with open(settings_pfad, "r", encoding="utf-8") as f:
        settings = json.load(f)
    assert settings.get("enableTerminalSandbox") is True, settings
    try:
        with open(settings_pfad, "a", encoding="utf-8"):
            raise AssertionError("settings.json darf nicht schreibbar sein")
    except OSError:
        pass

    home = os.environ["HOME"]
    mcp_pfad = os.path.join(home, ".gemini", "config", "mcp_config.json")
    with open(mcp_pfad, "r", encoding="utf-8") as f:
        mcp = json.load(f)
    assert "mcpServers" in mcp, mcp
    try:
        with open(mcp_pfad, "a", encoding="utf-8"):
            raise AssertionError("mcp_config.json darf nicht schreibbar sein")
    except OSError:
        pass

    for p in [
        os.path.join(home, ".ssh", "id_test"),
        os.path.join(home, ".gnupg", "key"),
        os.path.join(home, ".gemini", "antigravity-cli", "settings.json"),
        os.path.join(home, ".gemini", "antigravity-cli", "conversations", "echt.json"),
        {daten_ledger_repr},
    ]:
        assert not os.path.exists(p), f"Verbotener Pfad sichtbar: {{p}}"

    assert os.environ.get("DBUS_SESSION_BUS_ADDRESS") == "unix:path=/tmp/agy-bus"
    assert os.path.exists("/tmp/agy-bus")
    try:
        with open("/tmp/agy-bus", "w", encoding="utf-8"):
            raise AssertionError("/tmp/agy-bus darf nicht schreibbar sein")
    except OSError:
        pass

    search_out = subprocess.check_output(
        ["/usr/bin/gdbus", "call", "--session", "--dest", "org.freedesktop.secrets",
         "--object-path", "/org/freedesktop/secrets",
         "--method", "org.freedesktop.Secret.Service.SearchItems",
         "{{'service': 'gemini', 'username': 'antigravity'}}"],
        text=True,
    )
    m = re.search(r"objectpath '([^']+)'", search_out)
    if {expect_token}:
        assert m, f"SearchItems fand kein Item: {{search_out}}"
    else:
        assert not m, f"Unerwartetes Item ohne Host-Bus: {{search_out}}"
    if m:
        item_path = m.group(1)
        sess_out = subprocess.check_output(
            ["/usr/bin/gdbus", "call", "--session", "--dest", "org.freedesktop.secrets",
             "--object-path", "/org/freedesktop/secrets",
             "--method", "org.freedesktop.Secret.Service.OpenSession",
             "plain", "<''>"],
            text=True,
        )
        sm = re.search(r"objectpath '([^']+)'", sess_out)
        assert sm, f"OpenSession fehlgeschlagen: {{sess_out}}"
        def gdbus_bytes(ausgabe):
            roh = bytes(int(h, 16) for h in re.findall(r"0x([0-9a-fA-F]{{2}})", ausgabe))
            if roh:
                return roh
            for bm in re.finditer(r"b'([^']*)'", ausgabe):
                if bm.group(1):
                    return bm.group(1).encode("utf-8")
            return b""

        sec_out = subprocess.check_output(
            ["/usr/bin/gdbus", "call", "--session", "--dest", "org.freedesktop.secrets",
             "--object-path", "/org/freedesktop/secrets",
             "--method", "org.freedesktop.Secret.Service.GetSecrets",
             f"['{{item_path}}']", sm.group(1)],
            text=True,
        )
        assert hashlib.sha256(gdbus_bytes(sec_out)).hexdigest() == {token_sha_repr}, "GetSecrets Token stimmt nicht"

        item_out = subprocess.check_output(
            ["/usr/bin/gdbus", "call", "--session", "--dest", "org.freedesktop.secrets",
             "--object-path", item_path,
             "--method", "org.freedesktop.Secret.Item.GetSecret",
             sm.group(1)],
            text=True,
        )
        assert hashlib.sha256(gdbus_bytes(item_out)).hexdigest() == {token_sha_repr}, "Item.GetSecret Token stimmt nicht"

    if mode == "accept-edits":
        with open("neu.txt", "w", encoding="utf-8") as f:
            f.write("aus-overlay\n")
    conv_dir = os.path.join(home, ".gemini", "antigravity-cli", "conversations")
    os.makedirs(conv_dir, exist_ok=True)
    with open(os.path.join(conv_dir, "{CONV_ID}.json"), "w", encoding="utf-8") as f:
        json.dump({{"settings_gesehen": settings, "mcp_gesehen": mcp}}, f)

    print(json.dumps({{
        "event": "init",
        "conversation_id": "{CONV_ID}",
        "init": {{"cwd": os.getcwd(), "tools": settings["permissions"]["allow"]}}
    }}), flush=True)
    print(json.dumps({{
        "event": "step_update",
        "step_update": {{
            "conversation_id": "{CONV_ID}",
            "step_index": 1,
            "state": "DONE",
            "step_type": "agent_response",
            "text_delta": "Antwort aus Fake-Agy.",
            "duration_seconds": 0.25,
            "usage": {{"input_tokens": 42, "output_tokens": 9, "thinking_tokens": 2, "cache_read_tokens": 5}}
        }}
    }}), flush=True)
    print(json.dumps({{
        "event": "result",
        "result": {{
            "conversation_id": "{CONV_ID}",
            "status": "SUCCESS",
            "response": "Antwort aus Fake-Agy.",
            "duration_seconds": 0.3,
            "num_turns": 1
        }}
    }}), flush=True)
except Exception as exc:
    print(json.dumps({{
        "event": "step_update",
        "step_update": {{
            "conversation_id": "{CONV_ID}",
            "step_index": 0,
            "state": "DONE",
            "step_type": "agent_response",
            "text_delta": traceback.format_exc(),
        }}
    }}), flush=True)
    sys.exit(1)
"#,
        daten_ledger_repr = serde_json::to_string(&daten_ledger.to_string_lossy()).unwrap(),
        token_sha_repr = serde_json::to_string(&erwartete_token_sha).unwrap(),
        expect_token = if expect_token { "True" } else { "False" },
        CONV_ID = CONV_ID,
    );
    fs::write(&skript, code).unwrap();
    fs::set_permissions(&skript, fs::Permissions::from_mode(0o755)).unwrap();
    skript
}
