#![cfg(target_os = "linux")]

//! R18 mit Fake-Anbieter und isoliertem HOME; keine echten Zugangsdaten.
mod gemeinsam;

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protokoll::ereignis::{Ratenlimit, RatenlimitStatus};
use kalnor_protokoll::{NeuesEreignis, Payload, RunId, Wert};
use serde_json::{Value, json};

const KEY: &str = "r18-fake-key-do-not-persist";

struct Kind(Child);
impl Drop for Kind {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn fake(root: &Path, antworten: &[Value]) -> (Kind, String, PathBuf) {
    let skript = root.join("antworten.jsonl");
    let log = root.join("anfragen.jsonl");
    let port = root.join("port");
    fs::write(
        &skript,
        antworten
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let binary = gemeinsam::hilfsbinary("fakeanbieter");
    let mut kind = Kind(
        Command::new(binary)
            .args([&skript, &log, &port])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let frist = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(port) = fs::read_to_string(&port) {
            return (kind, format!("http://127.0.0.1:{}", port.trim()), log);
        }
        assert!(
            kind.0.try_wait().unwrap().is_none(),
            "Fake-Anbieter abgebrochen"
        );
        assert!(Instant::now() < frist, "Fake-Anbieter ohne Port");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn befehl(root: &Path, base: &str, lokal: &str) -> Command {
    let mut command = gemeinsam::kalnor_befehl();
    command
        .env("HOME", root.join("home"))
        .env("CODEX_HOME", root.join("home/.codex"))
        .env("KALNOR_CODEX_BIN", root.join("kein-codex"))
        .env("KALNOR_DATA", root.join("data"))
        .env("KALNOR_CONFIG", root.join("config"))
        .env("KALNOR_PROVIDER_BASE_URL", base)
        .env("KALNOR_LOCAL_BASE_URL", lokal)
        .env("DEEPSEEK_API_KEY", KEY)
        .env("KIMI_API_KEY", KEY)
        .env_remove("FAL_AI")
        .env_remove("BLENDERMCP_TRIPO_API_KEY");
    command
}

fn antworten(balance: &str) -> Vec<Value> {
    vec![
        json!({"path":"/user/balance", "body":{"is_available":true,"balance_infos":[{"currency":"USD","total_balance":balance,"granted_balance":"0.00","topped_up_balance":balance}]}}),
        json!({"path":"/users/me/balance", "body":{"data":{"available_balance":0,"voucher_balance":0,"cash_balance":0}}}),
    ]
}

fn backend<'a>(snapshot: &'a Value, name: &str) -> &'a Value {
    snapshot["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == name)
        .unwrap()
}

fn service<'a>(snapshot: &'a Value, name: &str) -> &'a Value {
    snapshot["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == name)
        .unwrap()
}

#[test]
fn cli_misst_balance_sessions_ledger_ohne_geheimnisse() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let sessions = root.join("home/.codex/sessions/2026/11");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        root.join("home/.codex/auth.json"),
        "DARF_NICHT_GELESEN_WERDEN",
    )
    .unwrap();
    let now = time::OffsetDateTime::now_utc();
    let reset = now.unix_timestamp() as u64 + 3600;
    let ts = now
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let session = sessions.join("rollout-1.jsonl");
    fs::write(&session, format!("{}\n{}\n", json!({"timestamp":ts,"payload":{"rate_limits":{"primary":{"used_percent":81,"window_minutes":300,"resets_at":reset},"secondary":{"used_percent":20,"window_minutes":10080,"resets_at":reset},"secret":KEY},"prompt":"PRIVATE_PROMPT_SENTINEL"}}), json!({"payload":{"message":"PRIVATE_MESSAGE_SENTINEL"}}))).unwrap();
    fs::write(
        sessions.join("rollout-2.jsonl"),
        "{\"prompt\":\"PRIVATE_PROMPT_SENTINEL\"}\n",
    )
    .unwrap();
    fs::create_dir(root.join("data")).unwrap();
    let ledger = SqliteLedger::oeffnen(root.join("data/ledger.sqlite")).unwrap();
    let run = RunId::neu().unwrap();
    ledger
        .anhaengen(
            &run,
            &NeuesEreignis {
                schema_version: 0,
                ts: ts.clone(),
                actor_id: "test".into(),
                payload: Payload::RateLimit(Ratenlimit {
                    status: RatenlimitStatus::Rejected,
                    window: Wert::Bekannt("5h".into()),
                    utilization: Wert::Bekannt(1000),
                    resets_at: Wert::Bekannt(reset),
                }),
            },
        )
        .unwrap();
    drop(ledger);
    let mut antworten = antworten("0.50");
    antworten.push(json!({"path":"/api/ps","body":{"models":[{"name":"qwen-test"}]}}));
    let (_fake, base, log) = fake(root, &antworten);
    let output = befehl(root, &base, &format!("{base}/v1"))
        .args(["quota", "--json", "--refresh"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let snapshot: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(backend(&snapshot, "deepseek")["status"], "low");
    assert_eq!(
        backend(&snapshot, "deepseek")["values"]["balances"][0]["total_balance"],
        500_000
    );
    assert_eq!(backend(&snapshot, "kimi")["status"], "empty");
    assert_eq!(backend(&snapshot, "codex")["status"], "low");
    assert_eq!(backend(&snapshot, "claude")["status"], "exhausted");
    assert_eq!(
        backend(&snapshot, "local")["values"]["models"][0],
        "ollama:qwen-test"
    );
    assert_eq!(
        backend(&snapshot, "local")["values"]["servers"][0]["name"],
        "ollama"
    );
    assert_eq!(
        backend(&snapshot, "local")["values"]["servers"][0]["reachable"],
        true
    );
    let ledger = SqliteLedger::oeffnen_nur_lesen(root.join("data/ledger.sqlite")).unwrap();
    assert!(
        ledger.alle_zustaende().unwrap().is_empty(),
        "Messungen sind keine Aufträge"
    );
    let events = ledger
        .lauf_ids()
        .unwrap()
        .iter()
        .flat_map(|id| ledger.ereignisse(id).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.payload, Payload::QuotaObserved(_)))
            .count(),
        6
    );
    for text in [
        text,
        serde_json::to_string(&events).unwrap(),
        fs::read_to_string(log).unwrap(),
    ] {
        for secret in [
            KEY,
            "PRIVATE_PROMPT_SENTINEL",
            "PRIVATE_MESSAGE_SENTINEL",
            "DARF_NICHT_GELESEN_WERDEN",
        ] {
            assert!(!text.contains(secret), "Vertrauliche Daten ausgegeben");
        }
    }
}

/// `codex app-server` fuer die Kontingentabfrage laeuft als Sonde (bwrap-Huelle, Profil
/// `authenticated`): er sieht nur die Erlaubtliste des Codex-Laufs, keinen Schluessel eines
/// anderen Anbieters, nichts von Kalnor, laeuft im leeren Arbeitsverzeichnis der Huelle und
/// sieht weder Home-Inhalt noch den Datenordner. Der Fake meldet seine Sicht im `planType`
/// zurueck (die Huelle ist schreibgeschuetzt; Dateien gehen nicht nach aussen).
#[test]
fn codex_app_server_sieht_keine_fremden_schluessel() {
    use std::os::unix::fs::PermissionsExt;
    if !Path::new("/usr/bin/bwrap").exists() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("home/.codex")).unwrap();
    fs::write(root.join("home/.codex/config.toml"), "GEHEIM").unwrap();
    fs::write(root.join("home/privat.txt"), "GEHEIM").unwrap();
    fs::create_dir(root.join("data")).unwrap();
    // Eigener Ordner: der Ordner des Programms kommt lesend in die Huelle und darf den
    // Datenordner nicht enthalten.
    fs::create_dir(root.join("bin")).unwrap();
    let skript = root.join("bin/codex-fake");
    fs::write(
        &skript,
        r#"#!/bin/sh
[ "$1" = app-server ] || exit 3
while read zeile; do
  case "$zeile" in
    *'"initialize"'*) echo '{"id":1,"result":{}}' ;;
    *'account/rateLimits/read'*)
      namen=$(env | cut -d= -f1 | tr '
' +)
      lecks=$(env | grep -c kalnor-test-geheim-7f3a)
      home=$(ls -A "$HOME" | tr '
' +)
      cfg=$(cat "$HOME/.codex/config.toml" 2>/dev/null | wc -c)
      printf '{"id":2,"result":{"rateLimits":{"limitId":"codex","planType":"V=%s LECKS=%s HOME=%s CFG=%s PWD=%s","primary":{"usedPercent":7,"windowDurationMins":300,"resetsAt":1900000000}}}}
' "$namen" "$lecks" "$home" "$cfg" "$(pwd)" ;;
  esac
done
"#,
    )
    .unwrap();
    fs::set_permissions(&skript, fs::Permissions::from_mode(0o755)).unwrap();
    let (_fake, base, _log) = fake(root, &antworten("5.00"));
    let ausgang = befehl(root, &base, &format!("{base}/v1"))
        .env("KALNOR_CODEX_BIN", &skript)
        .env("ANTHROPIC_API_KEY", "kalnor-test-geheim-7f3a")
        .env("OPENAI_API_KEY", "kalnor-test-geheim-7f3a")
        .env("CODEX_API_KEY", "kalnor-test-geheim-7f3a")
        .env("KALNOR_GEHEIM_TEST", "kalnor-test-geheim-7f3a")
        .args(["quota", "--json", "--refresh"])
        .output()
        .unwrap();
    assert!(
        ausgang.status.success(),
        "{}",
        String::from_utf8_lossy(&ausgang.stderr)
    );
    let snapshot: Value = serde_json::from_slice(&ausgang.stdout).unwrap();
    // Die Abfrage ueber den Fake lief wirklich (nicht die Rueckfallquelle).
    let codex = backend(&snapshot, "codex");
    assert_eq!(codex["source"], "codex_app_server", "{codex}");
    let sicht = codex["values"]["plan_type"].as_str().unwrap();
    assert!(
        sicht.contains("LECKS=0"),
        "Schluesselwert erreicht codex: {sicht}"
    );
    let namen = sicht
        .split("V=")
        .nth(1)
        .and_then(|r| r.split_whitespace().next())
        .unwrap();
    let namen: Vec<&str> = namen.split('+').collect();
    for verboten in [
        "DEEPSEEK_API_KEY",
        "KIMI_API_KEY",
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "KALNOR_GEHEIM_TEST",
        "KALNOR_DATA",
        "KALNOR_CONFIG",
        "KALNOR_PROVIDER_BASE_URL",
    ] {
        assert!(!namen.contains(&verboten), "{verboten} erreicht codex");
    }
    // Was die Anmeldung braucht, bleibt.
    for noetig in ["HOME", "CODEX_HOME", "PATH"] {
        assert!(namen.contains(&noetig), "{noetig} fehlt: {sicht}");
    }
    // Home: nur der Ordner `.codex` fuer die `auth.json` (hier nicht vorhanden), nie Inhalt.
    assert!(!sicht.contains("privat.txt"), "{sicht}");
    assert!(sicht.contains("CFG=0"), "config.toml sichtbar: {sicht}");
    assert!(sicht.contains("PWD=/tmp/kalnor-sonde"), "{sicht}");
}

/// E7: Mit einer Ueberschreibung `KALNOR_PROVIDER_BASE_URL` ausserhalb Loopback fragt `quota` die
/// Guthaben nicht ab (der Schluessel geht nie an die fremde Adresse): beide Backends melden den
/// festen Grund, schnell und ohne Netzzugriff.
#[test]
fn quota_fragt_bei_fremder_basis_url_ueberschreibung_nicht_ab() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("home")).unwrap();
    let start = Instant::now();
    let ausgang = befehl(root, "http://192.0.2.1:9/v1", "http://127.0.0.1:9/v1")
        .args(["quota", "--json", "--refresh"])
        .output()
        .unwrap();
    assert!(ausgang.status.success());
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    let snapshot: Value = serde_json::from_slice(&ausgang.stdout).unwrap();
    for name in ["deepseek", "kimi"] {
        let b = backend(&snapshot, name);
        assert_eq!(b["status"], "unknown", "{b}");
        assert_eq!(
            b["error"], "Basis-URL-Überschreibung ist keine Loopback-Adresse",
            "{b}"
        );
    }
    let roh = String::from_utf8_lossy(&ausgang.stdout);
    assert!(!roh.contains("192.0.2.1") && !roh.contains(KEY));
}

fn request(agent: &ureq::Agent, port: &str, cookie: &str, route: &str) -> Value {
    let mut antwort = agent
        .get(&format!("http://127.0.0.1:{port}{route}"))
        .header("Host", &format!("kalnor.localhost:{port}"))
        .header("Cookie", cookie)
        .call()
        .unwrap();
    assert_eq!(antwort.status().as_u16(), 200, "{route}");
    serde_json::from_str(&antwort.body_mut().read_to_string().unwrap()).unwrap()
}

#[test]
fn web_cache_refresh_backend_sperre_und_report_routen() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("home")).unwrap();
    let mut antworten = antworten("0.00");
    antworten.extend(crate::antworten("2.00"));
    let (_fake, base, log) = fake(root, &antworten);
    let mut kind = Kind(
        befehl(root, &base, "http://127.0.0.1:9/v1")
            .args(["web", "serve", "--port", "0", "--preview-port", "0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let stdout = kind.0.stdout.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(BufReader::new(stdout).lines().next().unwrap().unwrap());
    });
    let login = receiver.recv_timeout(Duration::from_secs(15)).unwrap();
    let (port, route) = login
        .strip_prefix("http://kalnor.localhost:")
        .unwrap()
        .split_once('/')
        .unwrap();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let response = agent
        .get(&format!("http://127.0.0.1:{port}/{route}"))
        .header("Host", &format!("kalnor.localhost:{port}"))
        .call()
        .unwrap();
    let cookie = response
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let first = request(&agent, port, cookie, "/api/quotas");
    let cached = request(&agent, port, cookie, "/api/quotas");
    assert_eq!(first["observed_at"], cached["observed_at"]);
    assert_eq!(
        fs::read_to_string(&log).unwrap().lines().count(),
        2,
        "Cache darf nicht erneut abfragen"
    );
    let backends = request(&agent, port, cookie, "/api/backends");
    let deepseek = backends
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == "deepseek")
        .unwrap();
    assert_eq!(deepseek["startable"], false);
    assert!(deepseek["reason"].as_str().unwrap().contains("leer"));
    let refreshed = request(&agent, port, cookie, "/api/quotas?refresh=1");
    assert_eq!(backend(&refreshed, "deepseek")["status"], "ok");
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 4);
    for period in ["today", "week", "month", "all"] {
        let report = request(
            &agent,
            port,
            cookie,
            &format!("/api/report?group=model&period={period}"),
        );
        assert_eq!(
            report["by_model"],
            json!([]),
            "Messungen sind kein Verbrauch"
        );
        assert_eq!(report["total"]["run_count"], 0);
    }
}

// ---- Verwaltete llama.cpp-Server und Speicherfehler (Fix fix/quota-mit-verwaltetem-server) ----

/// Wie `befehl`, aber ohne `KALNOR_LOCAL_BASE_URL`: die Serverliste (local-servers.json im
/// Temp-Ordner) gilt, mehr wird nicht erkannt.
fn befehl_verwaltet(root: &Path) -> Command {
    let mut command = befehl(root, "http://127.0.0.1:9", "");
    command.env_remove("KALNOR_LOCAL_BASE_URL");
    command
}

/// Traegt einen verwalteten Server ein (ohne Start, nur die Konfiguration); `quota` darf ihn
/// nie starten.
fn verwalteten_server_eintragen(root: &Path) {
    let ausgabe = befehl_verwaltet(root)
        .args(["local", "add", "llama", "--model", "ollama:fake:1", "--yes"])
        .output()
        .unwrap();
    assert!(
        ausgabe.status.success(),
        "{}",
        String::from_utf8_lossy(&ausgabe.stderr)
    );
}

/// Lehnt jedes weitere `quota_observed` im Ledger ab (der Speicherfehler fuer die Tests); der
/// Grund `test-sperre` erscheint in der Fehlermeldung.
fn quota_schreiben_sperren(root: &Path) {
    let verbindung = rusqlite::Connection::open(root.join("data/ledger.sqlite")).unwrap();
    verbindung
        .execute_batch(
            "CREATE TRIGGER test_sperre BEFORE INSERT ON ereignis \
             WHEN NEW.kanonisch LIKE '%\"type\":\"quota_observed\"%' \
             BEGIN SELECT RAISE(ABORT, 'test-sperre'); END;",
        )
        .unwrap();
}

fn server_eintrag<'a>(snapshot: &'a Value, name: &str) -> &'a Value {
    backend(snapshot, "local")["values"]["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == name)
        .unwrap()
}

#[test]
fn cli_quota_laeuft_mit_verwaltetem_server_und_speichert() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("home")).unwrap();
    verwalteten_server_eintragen(root);
    let ausgabe = befehl_verwaltet(root)
        .args(["quota", "--json", "--refresh"])
        .output()
        .unwrap();
    assert!(
        ausgabe.status.success(),
        "{}",
        String::from_utf8_lossy(&ausgabe.stderr)
    );
    assert!(ausgabe.stderr.is_empty(), "kein Hinweis erwartet");
    let snapshot: Value = serde_json::from_slice(&ausgabe.stdout).unwrap();
    assert!(snapshot.get("hinweise").is_none(), "{snapshot}");
    assert_eq!(
        server_eintrag(&snapshot, "llama")["managed_state"],
        "gestoppt"
    );
    // Die Beobachtung steht (mit managed_state) im Ledger.
    let ledger = SqliteLedger::oeffnen_nur_lesen(root.join("data/ledger.sqlite")).unwrap();
    let gespeichert = ledger.lauf_ids().unwrap().iter().any(|id| {
        ledger.ereignisse(id).unwrap().iter().any(|e| {
            matches!(&e.payload, Payload::QuotaObserved(q)
                if q.backend == "local"
                    && q.values["servers"].to_string().contains("managed_state"))
        })
    });
    assert!(gespeichert, "local-Beobachtung mit managed_state fehlt");
}

#[test]
fn cli_speicherfehler_leert_die_anzeige_nicht_und_meldet_den_grund() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("home")).unwrap();
    verwalteten_server_eintragen(root);
    let erste = befehl_verwaltet(root)
        .args(["quota", "--json", "--refresh"])
        .output()
        .unwrap();
    assert!(erste.status.success());
    quota_schreiben_sperren(root);

    let json = befehl_verwaltet(root)
        .args(["quota", "--json", "--refresh"])
        .output()
        .unwrap();
    assert!(json.status.success(), "Anzeige trotz Speicherfehler");
    let snapshot: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert!(snapshot["backends"].as_array().unwrap().len() >= 5);
    assert_eq!(
        server_eintrag(&snapshot, "llama")["managed_state"],
        "gestoppt"
    );
    let hinweise = snapshot["hinweise"].as_array().expect("Feld hinweise");
    assert!(!hinweise.is_empty());
    assert!(hinweise.iter().all(|h| {
        let h = h.as_str().unwrap();
        h.contains("nicht gespeichert") && h.contains("test-sperre")
    }));
    let fehler = String::from_utf8_lossy(&json.stderr);
    assert!(
        fehler.contains("Hinweis:") && fehler.contains("test-sperre"),
        "{fehler}"
    );
    assert!(!fehler.contains(KEY) && !snapshot.to_string().contains(KEY));

    // Textausgabe: Zeilen aller Backends auf stdout, Hinweis auf stderr, Exit 0.
    let text = befehl_verwaltet(root)
        .args(["quota", "--refresh"])
        .output()
        .unwrap();
    assert!(text.status.success());
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(
        stdout.contains("local") && stdout.contains("codex"),
        "{stdout}"
    );
    assert!(String::from_utf8_lossy(&text.stderr).contains("test-sperre"));
}

#[test]
fn web_quotas_mit_verwaltetem_server_und_bei_speicherfehler() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("home")).unwrap();
    verwalteten_server_eintragen(root);
    let mut kind = Kind(
        befehl_verwaltet(root)
            .args(["web", "serve", "--port", "0", "--preview-port", "0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let stdout = kind.0.stdout.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(BufReader::new(stdout).lines().next().unwrap().unwrap());
    });
    let login = receiver.recv_timeout(Duration::from_secs(15)).unwrap();
    let (port, route) = login
        .strip_prefix("http://kalnor.localhost:")
        .unwrap()
        .split_once('/')
        .unwrap();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let antwort = agent
        .get(&format!("http://127.0.0.1:{port}/{route}"))
        .header("Host", &format!("kalnor.localhost:{port}"))
        .call()
        .unwrap();
    let cookie = antwort
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let normal = request(&agent, port, &cookie, "/api/quotas?refresh=1");
    assert_eq!(
        server_eintrag(&normal, "llama")["managed_state"],
        "gestoppt"
    );
    assert!(normal.get("hinweise").is_none(), "{normal}");

    quota_schreiben_sperren(root);
    let gesperrt = request(&agent, port, &cookie, "/api/quotas?refresh=1");
    assert!(gesperrt["backends"].as_array().unwrap().len() >= 5);
    assert_eq!(
        server_eintrag(&gesperrt, "llama")["managed_state"],
        "gestoppt"
    );
    let hinweise = gesperrt["hinweise"].as_array().expect("Feld hinweise");
    assert!(
        hinweise
            .iter()
            .all(|h| h.as_str().unwrap().contains("test-sperre"))
    );
    assert!(!hinweise.is_empty());
}

#[test]
fn cli_mcp_dienste_fal_und_tripo3d_mit_schema_und_textausgabe() {
    const FAL_KEY: &str = "fal-integration-secret-key";
    const TRIPO_KEY: &str = "tripo-integration-secret-key";

    // Lauf 1: fal OK (USD), tripo3d Credits OK (10000) -> JSON + Ledger-Schema + Textausgabe
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("home")).unwrap();
    let mut alle = antworten("5.00");
    alle.push(json!({"path":"/v1/account/billing?expand=credits","body":{"credits":{"current_balance":4.25,"currency":"USD"}}}));
    alle.push(
        json!({"path":"/v3/account/balance","body":{"code":0,"data":{"balance":10000,"frozen":0}}}),
    );
    // Zweite Runde fuer Textausgabe: fal low, tripo3d low
    alle.extend(antworten("5.00"));
    alle.push(json!({"path":"/v1/account/billing?expand=credits","body":{"credits":{"current_balance":"0.50","currency":"USD"}}}));
    alle.push(
        json!({"path":"/v3/account/balance","body":{"code":0,"data":{"balance":50,"frozen":0}}}),
    );
    // Dritte Runde: fal 403, tripo3d USD
    alle.extend(antworten("5.00"));
    alle.push(json!({"path":"/v1/account/billing?expand=credits","status":403,"body":{"error":"forbidden"}}));
    alle.push(json!({"path":"/v3/account/balance","body":{"code":0,"data":{"balance":0,"frozen":0,"currency":"USD"}}}));
    // Vierte Runde: fal empty, tripo3d code != 0
    alle.extend(antworten("5.00"));
    alle.push(json!({"path":"/v1/account/billing?expand=credits","body":{"credits":{"current_balance":0,"currency":"USD"}}}));
    alle.push(json!({"path":"/v3/account/balance","body":{"code":2000,"message":"auth error"}}));

    let (_fake, base, log) = fake(root, &alle);

    // 1) JSON + Ledger
    let out1 = befehl(root, &base, "http://127.0.0.1:9/v1")
        .env("FAL_AI", FAL_KEY)
        .env("BLENDERMCP_TRIPO_API_KEY", TRIPO_KEY)
        .args(["quota", "--json", "--refresh"])
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "{}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(
        out1.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let snap1: Value = serde_json::from_slice(&out1.stdout).unwrap();
    assert_eq!(service(&snap1, "fal")["status"], "ok", "{snap1}");
    assert_eq!(
        service(&snap1, "fal")["values"]["available_balance"],
        4_250_000
    );
    assert_eq!(service(&snap1, "fal")["values"]["currency"], "USD");
    assert_eq!(service(&snap1, "tripo3d")["status"], "ok");
    assert_eq!(
        service(&snap1, "tripo3d")["values"]["credits"]["balance"],
        "10000"
    );

    let ledger = SqliteLedger::oeffnen_nur_lesen(root.join("data/ledger.sqlite")).unwrap();
    let events: Vec<_> = ledger
        .lauf_ids()
        .unwrap()
        .iter()
        .flat_map(|id| ledger.ereignisse(id).unwrap())
        .collect();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.payload, Payload::QuotaObserved(_)))
            .count(),
        8
    );

    // 2) Textausgabe mit MCP-Dienste + formatierten Credits
    let out2 = befehl(root, &base, "http://127.0.0.1:9/v1")
        .env("FAL_AI", FAL_KEY)
        .env("BLENDERMCP_TRIPO_API_KEY", TRIPO_KEY)
        .args(["quota", "--refresh"])
        .output()
        .unwrap();
    assert!(out2.status.success());
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(stdout2.contains("MCP-Dienste"), "{stdout2}");
    assert!(
        stdout2.contains("fal") && stdout2.contains("knapp") && stdout2.contains("0,50 USD"),
        "{stdout2}"
    );
    assert!(
        stdout2.contains("tripo3d") && stdout2.contains("50 Credits"),
        "{stdout2}"
    );

    // 3) fal 403 + tripo3d USD empty
    let out3 = befehl(root, &base, "http://127.0.0.1:9/v1")
        .env("FAL_AI", FAL_KEY)
        .env("BLENDERMCP_TRIPO_API_KEY", TRIPO_KEY)
        .args(["quota", "--json", "--refresh"])
        .output()
        .unwrap();
    assert!(out3.status.success());
    let snap3: Value = serde_json::from_slice(&out3.stdout).unwrap();
    assert_eq!(service(&snap3, "fal")["status"], "unknown");
    assert!(
        service(&snap3, "fal")["error"]
            .as_str()
            .unwrap()
            .contains("/v1/account/billing"),
        "{snap3}"
    );
    assert_eq!(service(&snap3, "tripo3d")["status"], "empty");
    assert_eq!(service(&snap3, "tripo3d")["values"]["available_balance"], 0);

    // 4) fal empty + tripo3d API error code != 0
    let out4 = befehl(root, &base, "http://127.0.0.1:9/v1")
        .env("FAL_AI", FAL_KEY)
        .env("BLENDERMCP_TRIPO_API_KEY", TRIPO_KEY)
        .args(["quota", "--json", "--refresh"])
        .output()
        .unwrap();
    assert!(out4.status.success());
    let snap4: Value = serde_json::from_slice(&out4.stdout).unwrap();
    assert_eq!(service(&snap4, "fal")["status"], "empty");
    assert_eq!(service(&snap4, "tripo3d")["status"], "unknown");
    assert!(
        service(&snap4, "tripo3d")["error"]
            .as_str()
            .unwrap()
            .contains("2000"),
        "{snap4}"
    );

    // Schluessel darf nirgends erscheinen
    for text in [
        String::from_utf8_lossy(&out1.stdout).into_owned(),
        stdout2.into_owned(),
        String::from_utf8_lossy(&out3.stdout).into_owned(),
        String::from_utf8_lossy(&out4.stdout).into_owned(),
        serde_json::to_string(&events).unwrap(),
        fs::read_to_string(log).unwrap(),
    ] {
        assert!(!text.contains(FAL_KEY), "FAL_AI geleakt");
        assert!(!text.contains(TRIPO_KEY), "TRIPO_API_KEY geleakt");
    }
}

#[test]
fn mcp_dienste_fragen_bei_fremder_basis_url_nicht_ab() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("home")).unwrap();
    let start = Instant::now();
    let ausgang = befehl(root, "http://192.0.2.1:9/v1", "http://127.0.0.1:9/v1")
        .env("FAL_AI", "fal-non-loopback-sentinel")
        .env("BLENDERMCP_TRIPO_API_KEY", "tripo-non-loopback-sentinel")
        .args(["quota", "--json", "--refresh"])
        .output()
        .unwrap();
    assert!(ausgang.status.success());
    assert!(start.elapsed() < Duration::from_secs(5));
    let snapshot: Value = serde_json::from_slice(&ausgang.stdout).unwrap();
    for name in ["fal", "tripo3d"] {
        let s = service(&snapshot, name);
        assert_eq!(s["status"], "unknown", "{s}");
        assert_eq!(
            s["error"], "Basis-URL-Überschreibung ist keine Loopback-Adresse",
            "{s}"
        );
    }
    let roh = String::from_utf8_lossy(&ausgang.stdout);
    assert!(
        !roh.contains("192.0.2.1")
            && !roh.contains("fal-non-loopback-sentinel")
            && !roh.contains("tripo-non-loopback-sentinel")
    );
}
