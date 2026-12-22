//! Integrationstests fuer die Harness-Haertungen:
//! - Sauberes Beenden ohne Panic bei geschlossener Pipe (`EPIPE`)
//! - Laden von Anbieter-Schluesseln aus `secrets/keys.env` inkl. Symlink-Ablehnung
//! - Verbindlicher Vertraulichkeits-Floor aus `confidentiality.json` und `sources.json` (Exit 3)
//! - Router-Politik mit `default_backend`, `agy`-Preisen und `codex` auf `--access exec`

mod gemeinsam;

use std::fs;
use std::io::Read as _;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

struct Umfeld {
    _tmp: tempfile::TempDir,
    daten: PathBuf,
    konfig: PathBuf,
    home: PathBuf,
}

impl Umfeld {
    fn neu() -> Self {
        let tmp = tempfile::tempdir().expect("Tempdir");
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).expect("Home");
        let konfig = tmp.path().join("konfig");
        fs::create_dir_all(&konfig).expect("Konfig");
        fs::set_permissions(&konfig, fs::Permissions::from_mode(0o700)).expect("chmod");
        Self {
            daten: tmp.path().join("daten"),
            konfig,
            home,
            _tmp: tmp,
        }
    }

    fn befehl(&self) -> Command {
        let mut c = gemeinsam::kalnor_befehl();
        c.env("KALNOR_DATA", &self.daten)
            .env("KALNOR_CONFIG", &self.konfig)
            .env("HOME", &self.home);
        c
    }
}

#[test]
fn broken_pipe_beendet_wissen_search_und_status_ohne_panic() {
    let u = Umfeld::neu();
    let wissen = u._tmp.path().join("wissen");
    fs::create_dir_all(wissen.join("public/notizen")).expect("Ordner");
    for i in 0..80 {
        fs::write(
            wissen.join(format!("public/notizen/notiz_{i:02}.md")),
            format!(
                "---\ntitle: Testnotiz {i}\ntype: wissen\nstatus: active\ncreated: 2026-12-01\nupdated: 2026-12-01\n---\nGemeinsamesSuchwort Zeile {i} {}\n",
                "x".repeat(200)
            ),
        )
        .expect("Notiz schreiben");
    }
    fs::write(
        u.konfig.join("sources.json"),
        serde_json::to_string(&json!({
            "version": 1,
            "sources": {
                "public": { "root": wissen, "read": true, "write": false }
            }
        }))
        .expect("JSON"),
    )
    .expect("sources.json");

    let mut kind = u
        .befehl()
        .args(["wissen", "search", "GemeinsamesSuchwort", "--limit", "80"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("kalnor wissen search starten");

    // Nur wenige Bytes lesen und Leseseite sofort schliessen -> EPIPE im Kindprozess.
    if let Some(mut out) = kind.stdout.take() {
        let mut buf = [0u8; 32];
        let _ = out.read(&mut buf);
    }
    let mut stderr = String::new();
    if let Some(mut err) = kind.stderr.take() {
        let _ = err.read_to_string(&mut stderr);
    }
    let status = kind.wait().expect("warten");
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
}

#[test]
fn keys_env_wird_geladen_und_symlink_abgelehnt() {
    let u = Umfeld::neu();
    let secrets = u.konfig.join("secrets");
    fs::create_dir_all(&secrets).expect("secrets");
    fs::set_permissions(&secrets, fs::Permissions::from_mode(0o700)).expect("chmod");

    let schluessel = "sk-synthetisch-test-1234567890abcdef";
    let keys_pfad = secrets.join("keys.env");
    fs::write(&keys_pfad, format!("DEEPSEEK_API_KEY=\"{schluessel}\"\n")).expect("keys.env");
    fs::set_permissions(&keys_pfad, fs::Permissions::from_mode(0o600)).expect("chmod");

    let aus = u
        .befehl()
        .args(["provider", "list", "--json"])
        .output()
        .expect("provider list");
    assert_eq!(aus.status.code(), Some(0));
    let text = String::from_utf8(aus.stdout).expect("UTF-8");
    assert!(
        !text.contains(schluessel),
        "Klartext-Schluessel darf nie erscheinen"
    );
    let json: Value = serde_json::from_str(&text).expect("JSON");
    let ds = json["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|p| p["id"] == "deepseek")
        .expect("deepseek");
    assert_eq!(ds["key"]["set"], json!(true), "{ds}");

    // Symlink an Stelle von keys.env muss abgelehnt werden.
    fs::remove_file(&keys_pfad).expect("remove");
    let fremd = u._tmp.path().join("fremd.env");
    fs::write(&fremd, format!("DEEPSEEK_API_KEY={schluessel}\n")).expect("fremd");
    symlink(&fremd, &keys_pfad).expect("symlink");

    let aus_sym = u
        .befehl()
        .args(["provider", "list", "--json"])
        .output()
        .expect("provider list symlink");
    assert_eq!(aus_sym.status.code(), Some(0));
    let json_sym: Value = serde_json::from_slice(&aus_sym.stdout).expect("JSON");
    let ds_sym = json_sym["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|p| p["id"] == "deepseek")
        .expect("deepseek");
    assert_eq!(ds_sym["key"]["set"], json!(false), "{ds_sym}");
}

#[test]
fn vertraulichkeits_floor_blockiert_herabstufung_in_run_und_chain() {
    let u = Umfeld::neu();
    let geheim_repo = u._tmp.path().join("geheim-projekt");
    let wissen_repo = u._tmp.path().join("wissen-checkout");
    fs::create_dir_all(geheim_repo.join("unterordner")).expect("geheim-projekt");
    fs::create_dir_all(wissen_repo.join("private/notizen")).expect("wissen private");
    fs::create_dir_all(wissen_repo.join("public/notizen")).expect("wissen public");

    fs::write(
        u.konfig.join("confidentiality.json"),
        r#"{"default_class":"subscription","projects":{"geheim-projekt":"subscription"}}"#,
    )
    .expect("confidentiality.json");
    fs::write(
        u.konfig.join("sources.json"),
        serde_json::to_string(&json!({
            "version": 1,
            "legacy": true,
            "sources": {
                "private": { "root": wissen_repo, "read": true, "write": true },
                "public": { "root": wissen_repo, "read": true, "write": true }
            }
        }))
        .expect("JSON"),
    )
    .expect("sources.json");

    // 1. Provider-Backend mit --class external im geschuetzten Unterordner -> Exit 3!
    let r1 = u
        .befehl()
        .args([
            "run",
            "--backend",
            "deepseek",
            "--class",
            "external",
            "--cwd",
        ])
        .arg(geheim_repo.join("unterordner"))
        .args(["--", "Testauftrag"])
        .output()
        .expect("run deepseek");
    assert_eq!(
        r1.status.code(),
        Some(3),
        "stderr: {}",
        String::from_utf8_lossy(&r1.stderr)
    );

    // 2. Provider-Backend im Wissens-Checkout (`sources.json` mit `private`) -> Exit 3!
    let r2 = u
        .befehl()
        .args([
            "run",
            "--backend",
            "deepseek",
            "--class",
            "external",
            "--cwd",
        ])
        .arg(&wissen_repo)
        .args(["--", "Testauftrag"])
        .output()
        .expect("run wissen");
    assert_eq!(
        r2.status.code(),
        Some(3),
        "stderr: {}",
        String::from_utf8_lossy(&r2.stderr)
    );

    // 3. `chain run --class external` auf geschuetztem Projekt -> Exit 3!
    let r3 = u
        .befehl()
        .args(["chain", "run", "--class", "external", "--cwd"])
        .arg(&geheim_repo)
        .args(["--", "Testkette"])
        .output()
        .expect("chain run");
    assert_eq!(
        r3.status.code(),
        Some(3),
        "stderr: {}",
        String::from_utf8_lossy(&r3.stderr)
    );

    // 4. `chain route --explain --class external` auf geschuetztem Projekt -> Exit 3!
    let r4 = u
        .befehl()
        .args([
            "chain",
            "route",
            "--explain",
            "--class",
            "external",
            "--cwd",
        ])
        .arg(&geheim_repo)
        .output()
        .expect("chain route");
    assert_eq!(
        r4.status.code(),
        Some(3),
        "stderr: {}",
        String::from_utf8_lossy(&r4.stderr)
    );
}

#[test]
fn router_akzeptiert_default_backend_agy_und_codex_exec() {
    let u = Umfeld::neu();
    let basis_router: Value =
        serde_json::from_str(include_str!("../../../config/router.v1.json")).expect("router.v1");
    let mut angepasst = basis_router;
    angepasst["default_backend"] = json!("codex");
    angepasst["ladders"]["implement"]["routine"]["entries"]
        .as_array_mut()
        .expect("entries")
        .push(json!({
            "tier": 2,
            "backend": "agy",
            "model": "gemini-4-argon-medium",
            "effort": "medium",
            "auto": true,
            "rank": 6,
            "source": "Test agy in Leiter"
        }));
    fs::write(
        u.konfig.join("router.v1.json"),
        serde_json::to_string_pretty(&angepasst).expect("JSON"),
    )
    .expect("router.v1.json");

    let check = u
        .befehl()
        .args(["provider", "check", "--json"])
        .output()
        .expect("provider check");
    assert_eq!(
        check.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&check.stderr)
    );
    let check_json: Value = serde_json::from_slice(&check.stdout).expect("JSON");
    assert_eq!(check_json["ok"], json!(true), "{check_json}");

    let route = u
        .befehl()
        .args(["chain", "route", "--explain", "--access", "exec", "--json"])
        .output()
        .expect("chain route exec");
    assert_eq!(route.status.code(), Some(0));
    let route_text = String::from_utf8(route.stdout).expect("UTF-8");
    // Weder codex noch agy duerfen an `codex_exec` oder fehlenden Preisen scheitern.
    assert!(!route_text.contains("\"codex_exec\""), "{route_text}");
    assert!(
        route_text.contains("\"gemini-4-argon-medium\""),
        "{route_text}"
    );
}
