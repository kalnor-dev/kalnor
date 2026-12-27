#![cfg(target_os = "linux")]

//! Integrationstests des Protokolls `anthropic_messages` (Eintrag `anthropic-api`):
//! echtes Binary gegen `fakeanbieter` auf Loopback, nie gegen api.anthropic.com. Die Bodies im
//! Skript folgen der Anthropic Messages API.
//!
//! Diese Tests brauchen bwrap (Werkzeug-Kind); ohne bwrap werden sie uebersprungen, mit
//! `KALNOR_BWRAP_PFLICHT=1` schlaegt das Fehlen fehl.

mod gemeinsam;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use kalnor_ledger::SqliteLedger;
use kalnor_protocol::ereignis::{LaufEndStatus, Payload};
use kalnor_protocol::{Ereignis, FehlerKlasse, RunId, Wert};
use serde_json::{Value, json};

const FRIST: Duration = Duration::from_secs(60);
const BWRAP: &str = "/usr/bin/bwrap";
const SCHLUESSEL_VARIABLE: &str = "KALNOR_ANTHROPIC_API_KEY";

/// True, wenn der Test laufen kann; sonst Hinweis (oder Fehler mit `KALNOR_BWRAP_PFLICHT=1`).
fn bwrap_da() -> bool {
    if Path::new(BWRAP).is_file() {
        return true;
    }
    assert!(
        std::env::var_os("KALNOR_BWRAP_PFLICHT").is_none(),
        "{BWRAP} fehlt, KALNOR_BWRAP_PFLICHT ist gesetzt"
    );
    eprintln!("UEBERSPRUNGEN: {BWRAP} fehlt");
    false
}

fn neues_verzeichnis() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let daten = verzeichnis.path().join("daten");
    let cwd = verzeichnis.path().join("cwd");
    fs::create_dir_all(&cwd).expect("cwd anlegen");
    fs::write(cwd.join("README.md"), "Selbsttest README\n").expect("README");
    (verzeichnis, daten, cwd)
}

struct Fake {
    kind: Child,
    port: u16,
}

impl Fake {
    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = self.kind.kill();
        let _ = self.kind.wait();
    }
}

fn fake_starten(skript: &[Value], cwd: &Path) -> (Fake, PathBuf) {
    let pfad = cwd.join("skript.jsonl");
    let anfragen = cwd.join("anfragen.jsonl");
    let port_datei = cwd.join("skript.port");
    let text: String = skript.iter().map(|z| format!("{z}\n")).collect();
    fs::write(&pfad, text).expect("Skript schreiben");
    let mut kind = Command::new(gemeinsam::hilfsbinary("fakeanbieter"))
        .arg(&pfad)
        .arg(&anfragen)
        .arg(&port_datei)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("fakeanbieter starten");
    let ende = Instant::now() + Duration::from_secs(10);
    let port = loop {
        if let Ok(text) = fs::read_to_string(&port_datei)
            && let Ok(port) = text.trim().parse::<u16>()
        {
            break port;
        }
        assert!(kind.try_wait().expect("try_wait").is_none(), "Fake endete");
        assert!(Instant::now() < ende, "Fake lieferte keinen Port");
        thread::sleep(Duration::from_millis(20));
    };
    (Fake { kind, port }, anfragen)
}

#[allow(clippy::too_many_arguments)]
fn befehl(
    daten: &Path,
    cwd: &Path,
    backend: &str,
    variable: &str,
    base_url: &str,
    schluessel: &str,
    zusatz: &[&str],
    prompt: &str,
) -> Command {
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .env("KALNOR_DATA", daten)
        .env("KALNOR_PROVIDER_BASE_URL", base_url)
        .env(variable, schluessel)
        .arg("run")
        .arg("--cwd")
        .arg(cwd)
        .arg("--backend")
        .arg(backend)
        .arg("--class")
        .arg("external")
        .args(zusatz)
        .arg("--")
        .arg(prompt)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    befehl
}

fn ausfuehren(mut befehl: Command) -> Output {
    let mut kind = befehl.spawn().expect("kalnor starten");
    let ende = Instant::now() + FRIST;
    let status = loop {
        if let Some(status) = kind.try_wait().expect("try_wait") {
            break status;
        }
        assert!(Instant::now() < ende, "kalnor ueberschritt die Frist");
        thread::sleep(Duration::from_millis(20));
    };
    let (mut stdout, mut stderr) = (String::new(), String::new());
    if let Some(mut a) = kind.stdout.take() {
        let _ = a.read_to_string(&mut stdout);
    }
    if let Some(mut a) = kind.stderr.take() {
        let _ = a.read_to_string(&mut stderr);
    }
    Output {
        status,
        stdout: stdout.into_bytes(),
        stderr: stderr.into_bytes(),
    }
}

fn lauf(
    daten: &Path,
    cwd: &Path,
    base_url: &str,
    schluessel: &str,
    zusatz: &[&str],
    prompt: &str,
) -> Output {
    ausfuehren(befehl(
        daten,
        cwd,
        "anthropic-api",
        SCHLUESSEL_VARIABLE,
        base_url,
        schluessel,
        zusatz,
        prompt,
    ))
}

fn run_id(stderr: &str) -> RunId {
    let text = stderr
        .lines()
        .find_map(|zeile| zeile.strip_prefix("run: "))
        .expect("run: Zeile fehlt");
    RunId::parse(text.trim()).expect("RunId")
}

fn ereignisse(daten: &Path, id: &RunId) -> Vec<Ereignis> {
    SqliteLedger::oeffnen(daten.join("ledger.sqlite"))
        .expect("Ledger")
        .ereignisse_gefiltert(id)
        .expect("Ereignisse")
}

fn ereignisse_text(ereignisse: &[Ereignis]) -> String {
    ereignisse
        .iter()
        .map(|e| serde_json::to_string(e).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
}

fn rohstrom(daten: &Path, id: &RunId) -> String {
    let datei = fs::File::open(daten.join("roh").join(format!("{id}.provider.zst"))).expect("Roh");
    String::from_utf8_lossy(&zstd::decode_all(datei).expect("zstd")).into_owned()
}

fn anfragen_lesen(pfad: &Path) -> Vec<Value> {
    fs::read_to_string(pfad)
        .expect("Anfragen")
        .lines()
        .map(|z| serde_json::from_str(z).expect("JSON"))
        .collect()
}

fn run_finished(ereignisse: &[Ereignis]) -> &kalnor_protocol::ereignis::LaufBeendet {
    ereignisse
        .iter()
        .find_map(|e| match &e.payload {
            Payload::RunFinished(b) => Some(b),
            _ => None,
        })
        .expect("run_finished")
}

fn nutzungen(ereignisse: &[Ereignis]) -> Vec<&kalnor_protocol::ereignis::Nutzung> {
    ereignisse
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::Usage(n) => Some(n),
            _ => None,
        })
        .collect()
}

fn report(daten: &Path, id: &RunId) -> Value {
    let ausgang = gemeinsam::kalnor_befehl()
        .env("KALNOR_DATA", daten)
        .args(["report", "--run", id.as_str(), "--json"])
        .output()
        .expect("report");
    assert!(ausgang.status.success(), "report scheiterte");
    serde_json::from_slice(&ausgang.stdout).expect("report JSON")
}

fn nachricht(modell: &str, inhalt: Value, stop: &str, usage: Value) -> Value {
    // Je Aufruf eine andere ID: der Bericht zaehlt Requests nach `{provider, provider_request_id}`.
    static ZAEHLER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let nr = ZAEHLER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    json!({"status": 200, "body": {
        "id": format!("msg_01Fake{nr}"), "type": "message", "role": "assistant", "model": modell,
        "content": inhalt, "stop_reason": stop, "stop_sequence": null, "usage": usage}})
}

fn text(t: &str) -> Value {
    json!({"type": "text", "text": t})
}

fn fehler(status: u16, typ: &str, meldung: &str) -> Value {
    json!({"status": status, "body": {
        "type": "error", "error": {"type": typ, "message": meldung},
        "request_id": "req_011Fake"}})
}

#[test]
fn werkzeugrunde_mit_thinking_cache_usage_und_preis() {
    if !bwrap_da() {
        return;
    }
    let (_v, daten, cwd) = neues_verzeichnis();
    let schluessel = format!("sk-ant-testschluessel-geheim-{}", std::process::id());
    let usage1 = json!({"input_tokens": 100, "output_tokens": 300,
        "cache_read_input_tokens": 2000, "cache_creation_input_tokens": 500,
        "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 500}});
    let usage2 = json!({"input_tokens": 50, "output_tokens": 20,
        "cache_read_input_tokens": 2500, "cache_creation_input_tokens": 0});
    let (fake, anfragen_pfad) = fake_starten(
        &[
            nachricht(
                "claude-sonnet-5-5",
                json!([
                    {"type": "thinking", "thinking": "", "signature": "SIG-ABC"},
                    text("Ich lese die Datei."),
                    {"type": "tool_use", "id": "toolu_01A", "name": "read_file",
                     "input": {"path": "README.md"}}
                ]),
                "tool_use",
                usage1,
            ),
            nachricht(
                "claude-sonnet-5-5",
                json!([text("fertig")]),
                "end_turn",
                usage2,
            ),
        ],
        &cwd,
    );
    let ausgang = lauf(
        &daten,
        &cwd,
        &fake.base_url(),
        &schluessel,
        &["--effort", "high"],
        "Lies README.md und antworte knapp.",
    );
    drop(fake);
    let stdout = String::from_utf8_lossy(&ausgang.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    assert!(stdout.contains("fertig"), "stdout: {stdout}");

    let id = run_id(&stderr);
    let ev = ereignisse(&daten, &id);
    assert_eq!(run_finished(&ev).status, LaufEndStatus::Completed);
    let gestartet = ev
        .iter()
        .find_map(|e| match &e.payload {
            Payload::RunStarted(g) => Some(g),
            _ => None,
        })
        .expect("run_started");
    assert_eq!(gestartet.backend, "anthropic-api");
    assert_eq!(
        gestartet.model,
        Wert::Bekannt("claude-sonnet-5-5".to_owned())
    );

    // Mit gesetzter Schluesselvariable ist `anthropic-api` Kandidat (ohne sie nicht).
    let Payload::RoutingDecision(routing) = &ev[0].payload else {
        panic!("routing_decision muss das erste Ereignis sein");
    };
    assert_eq!(routing.chosen.as_deref(), Some("anthropic-api"));
    assert!(routing.candidates.iter().any(|c| c == "anthropic-api"));

    // Usage inkl. Cache-Felder im Ledger (je Request).
    let n = nutzungen(&ev);
    assert_eq!(n.len(), 2);
    assert_eq!(n[0].provider, "anthropic-api");
    assert_eq!(n[0].input_tokens, Wert::Bekannt(100));
    assert_eq!(n[0].cache_read_tokens, Wert::Bekannt(2000));
    assert_eq!(n[0].cache_write_tokens, Wert::Bekannt(500));
    assert_eq!(n[0].output_tokens, Wert::Bekannt(300));
    assert!(matches!(&n[0].provider_request_id, Wert::Bekannt(id) if id.starts_with("msg_01Fake")));

    // Preis nach prices.v3.json (anthropic/claude-sonnet-5-5, Cache-Write 1h):
    // Request 1: 100*2 + 2000*0.1 + 500*4 + 300*10 = 5400 micro-USD;
    // Request 2: 50*2 + 2500*0.1 + 0 + 20*10 = 550 micro-USD.
    let bericht = report(&daten, &id);
    assert_eq!(bericht["request_count"], json!(2));
    assert_eq!(bericht["cost"]["computed"]["unknown"], json!(0));
    assert_eq!(bericht["cost"]["computed"]["known"], json!(5950));

    // Anfragen: Pfad, Header, Form.
    let anfragen = anfragen_lesen(&anfragen_pfad);
    assert_eq!(anfragen.len(), 2);
    for a in &anfragen {
        assert_eq!(a["methode"], "POST");
        assert_eq!(a["path"], "/v1/messages");
        let kopf = a["headers"].as_object().expect("headers");
        let wert = |name: &str| {
            kopf.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str().unwrap_or_default().to_owned())
        };
        assert_eq!(wert("x-api-key").as_deref(), Some("<weggelassen>"));
        assert_eq!(wert("anthropic-version").as_deref(), Some("2026-10-21"));
        assert_eq!(wert("authorization"), None);
    }
    let erste = &anfragen[0]["body"];
    assert_eq!(erste["model"], "claude-sonnet-5-5");
    assert!(erste["max_tokens"].as_u64().unwrap() > 0);
    // `dialect.stream` ist fuer anthropic-api an; der Fake antwortet mit JSON (Server ohne SSE).
    assert_eq!(erste["stream"], true);
    assert!(erste.get("temperature").is_none());
    assert!(erste.get("thinking").is_none());
    assert_eq!(erste["output_config"], json!({"effort": "high"}));
    assert_eq!(erste["tool_choice"], json!({"type": "auto"}));
    assert!(erste["system"][0]["text"].as_str().unwrap().len() > 10);
    assert_eq!(
        erste["system"][0]["cache_control"],
        json!({"type": "ephemeral", "ttl": "1h"})
    );
    let werkzeuge: Vec<&str> = erste["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|w| w["name"].as_str())
        .collect();
    assert!(werkzeuge.contains(&"read_file"), "{werkzeuge:?}");
    assert!(erste["tools"][0]["input_schema"]["type"] == "object");
    assert_eq!(erste["messages"][0]["role"], "user");

    // Rundlauf: Thinking-Block mit Signatur unveraendert zurueck, tool_result mit tool_use_id.
    let zweite = &anfragen[1]["body"]["messages"];
    assert_eq!(zweite[1]["role"], "assistant");
    assert_eq!(
        zweite[1]["content"][0],
        json!({"type": "thinking", "thinking": "", "signature": "SIG-ABC"})
    );
    assert_eq!(zweite[1]["content"][2]["type"], "tool_use");
    assert_eq!(zweite[1]["content"][2]["id"], "toolu_01A");
    assert_eq!(zweite[2]["role"], "user");
    assert_eq!(zweite[2]["content"][0]["type"], "tool_result");
    assert_eq!(zweite[2]["content"][0]["tool_use_id"], "toolu_01A");
    assert!(
        zweite[2]["content"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Selbsttest README")
    );
    assert_eq!(
        zweite[2]["content"][0]["cache_control"],
        json!({"type": "ephemeral", "ttl": "5m"}),
        "wandernder Haltepunkt: 5 Minuten, nur der System-Praefix hat 1h"
    );
    // is_error: ein erfolgreiches Werkzeug setzt kein is_error.
    assert!(zweite[2]["content"][0].get("is_error").is_none());

    // Schluessel nirgends: Ledger, Rohstrom, Ausgaben, aufgezeichnete Anfragen.
    let anfragen_text = serde_json::to_string(&anfragen).unwrap();
    for ort in [
        ereignisse_text(&ev),
        rohstrom(&daten, &id),
        stdout,
        stderr,
        anfragen_text,
    ] {
        assert!(!ort.contains(&schluessel), "Schluessel aufgetaucht");
    }
}

#[test]
fn haiku_fenster_ueber_100k_prompt_wird_beim_preis_gewaehlt() {
    if !bwrap_da() {
        return;
    }
    let (_v, daten, cwd) = neues_verzeichnis();
    // Promptlaenge = input + Cache gelesen + Cache geschrieben = 110000 > 100000.
    let (fake, _) = fake_starten(
        &[nachricht(
            "claude-haiku-5-5",
            json!([text("ok")]),
            "end_turn",
            json!({"input_tokens": 90_000, "cache_read_input_tokens": 20_000,
                   "cache_creation_input_tokens": 0, "output_tokens": 1000}),
        )],
        &cwd,
    );
    let ausgang = lauf(
        &daten,
        &cwd,
        &fake.base_url(),
        "sk-ant-haiku-test",
        &["--model", "claude-haiku-5-5"],
        "Antworte knapp.",
    );
    drop(fake);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let bericht = report(&daten, &run_id(&stderr));
    // over_100k: 90000*0.5 + 20000*0.05 + 1000*2.5 = 45000 + 1000 + 2500 micro-USD.
    assert_eq!(
        bericht["cost"]["computed"]["unknown"],
        json!(0),
        "{bericht}"
    );
    assert_eq!(bericht["cost"]["computed"]["known"], json!(48500));
}

#[test]
fn fehlertypen_ergeben_die_klassen_aus_tabelle_4_2() {
    if !bwrap_da() {
        return;
    }
    let faelle: Vec<(&str, Value, FehlerKlasse, Option<&str>, usize)> = vec![
        (
            "402 billing_error",
            fehler(402, "billing_error", "Your credit balance is too low"),
            FehlerKlasse::Billing,
            Some("guthaben"),
            1,
        ),
        (
            "401 authentication_error",
            fehler(401, "authentication_error", "invalid x-api-key"),
            FehlerKlasse::Auth,
            None,
            1,
        ),
        (
            "403 permission_error",
            fehler(403, "permission_error", "no access"),
            FehlerKlasse::Auth,
            None,
            1,
        ),
        (
            "413 request_too_large",
            fehler(413, "request_too_large", "too large"),
            FehlerKlasse::InvalidRequest,
            None,
            1,
        ),
        (
            "400 credit balance",
            fehler(
                400,
                "invalid_request_error",
                "Your credit balance is too low to access the Anthropic API.",
            ),
            FehlerKlasse::Billing,
            None,
            1,
        ),
        (
            "N9 OpenAI-foermige 2xx-Antwort",
            json!({"status": 200, "body": {"id": "x", "model": "m",
                "choices": [{"message": {"role": "assistant", "content": "x"}}]}}),
            FehlerKlasse::Other,
            None,
            1,
        ),
        (
            "model_context_window_exceeded",
            nachricht(
                "claude-sonnet-5-5",
                json!([text("halb")]),
                "model_context_window_exceeded",
                json!({"input_tokens": 5, "output_tokens": 2}),
            ),
            FehlerKlasse::ContextLength,
            None,
            1,
        ),
        (
            "max_tokens ohne Werkzeugaufruf ist kein Erfolg",
            nachricht(
                "claude-sonnet-5-5",
                json!([text("halb")]),
                "max_tokens",
                json!({"input_tokens": 5, "output_tokens": 2}),
            ),
            FehlerKlasse::Other,
            Some("output_truncated"),
            1,
        ),
        (
            "400 Kontext",
            fehler(
                400,
                "invalid_request_error",
                "prompt is too long: 211606 tokens > 200000 maximum",
            ),
            FehlerKlasse::ContextLength,
            None,
            1,
        ),
        (
            "400 sonst",
            fehler(
                400,
                "invalid_request_error",
                "messages: text must be non-empty",
            ),
            FehlerKlasse::InvalidRequest,
            None,
            1,
        ),
        (
            "429 mit langem Retry-After endet sofort",
            json!({"status": 429, "retry_after": 3600, "body": {
                "type": "error", "error": {"type": "rate_limit_error", "message": "slow down"}}}),
            FehlerKlasse::RateLimited,
            None,
            1,
        ),
        (
            "refusal ist policy (kein Fallback)",
            nachricht(
                "claude-sonnet-5-5",
                json!([]),
                "refusal",
                json!({"input_tokens": 5, "output_tokens": 0}),
            ),
            FehlerKlasse::Policy,
            None,
            1,
        ),
    ];
    for (name, eintrag, klasse, detail, anzahl) in faelle {
        let (_v, daten, cwd) = neues_verzeichnis();
        let (fake, anfragen_pfad) = fake_starten(&[eintrag], &cwd);
        let ausgang = lauf(
            &daten,
            &cwd,
            &fake.base_url(),
            "sk-ant-fehler-test",
            &[],
            "Antworte knapp.",
        );
        drop(fake);
        let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
        assert_eq!(ausgang.status.code(), Some(1), "{name}: {stderr}");
        let ev = ereignisse(&daten, &run_id(&stderr));
        let beendet = run_finished(&ev);
        assert_eq!(beendet.status, LaufEndStatus::Error, "{name}");
        let ursache = beendet
            .failure
            .as_ref()
            .unwrap_or_else(|| panic!("{name}: failure"));
        assert_eq!(ursache.class, klasse, "{name}");
        assert_eq!(ursache.provider, "anthropic-api", "{name}");
        if let Some(detail) = detail {
            assert_eq!(beendet.detail, Wert::Bekannt(detail.to_owned()), "{name}");
        }
        assert_eq!(
            anfragen_lesen(&anfragen_pfad).len(),
            anzahl,
            "{name}: Anfragen"
        );
        if klasse == FehlerKlasse::RateLimited {
            assert_eq!(ursache.retry_after_ms, Wert::Bekannt(3_600_000), "{name}");
        }
    }
}

#[test]
fn ueberlast_529_wird_wiederholt_und_endet_dann_mit_erfolg() {
    if !bwrap_da() {
        return;
    }
    let (_v, daten, cwd) = neues_verzeichnis();
    let (fake, anfragen_pfad) = fake_starten(
        &[
            fehler(529, "overloaded_error", "Overloaded"),
            nachricht(
                "claude-sonnet-5-5",
                json!([text("fertig")]),
                "end_turn",
                json!({"input_tokens": 5, "output_tokens": 2}),
            ),
        ],
        &cwd,
    );
    let ausgang = lauf(
        &daten,
        &cwd,
        &fake.base_url(),
        "sk-ant-529",
        &[],
        "Antworte knapp.",
    );
    drop(fake);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    assert_eq!(anfragen_lesen(&anfragen_pfad).len(), 2);
}

#[test]
fn ungultiges_modell_flag_und_falscher_effort_sind_bedienfehler() {
    let (_v, daten, cwd) = neues_verzeichnis();
    for zusatz in [vec!["--model=-ungueltig"], vec!["--effort", "ultra"]] {
        let ausgang = lauf(
            &daten,
            &cwd,
            "http://127.0.0.1:9",
            "sk-ant-x",
            &zusatz,
            "Antworte knapp.",
        );
        assert_eq!(ausgang.status.code(), Some(2), "{zusatz:?}");
    }
}

#[test]
fn ohne_schluesselvariable_startet_kein_lauf() {
    let (v, daten, cwd) = neues_verzeichnis();
    let konfig = v.path().join("konfig");
    fs::create_dir_all(&konfig).expect("konfig");
    let mut befehl = gemeinsam::kalnor_befehl();
    let ausgang = befehl
        .env("KALNOR_DATA", &daten)
        .env("KALNOR_CONFIG", &konfig)
        .env_remove(SCHLUESSEL_VARIABLE)
        .env_remove("ANTHROPIC_API_KEY")
        .args([
            "run",
            "--backend",
            "anthropic-api",
            "--class",
            "external",
            "--cwd",
        ])
        .arg(&cwd)
        .args(["--", "Hallo"])
        .output()
        .expect("kalnor");
    assert_ne!(ausgang.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&ausgang.stderr);
    assert!(stderr.contains(SCHLUESSEL_VARIABLE), "{stderr}");
}

#[test]
fn anthropic_api_akzeptiert_anthropic_api_key_aus_keys_env_und_datierte_modelle() {
    if !bwrap_da() {
        return;
    }
    let (v, daten, cwd) = neues_verzeichnis();
    let konfig = v.path().join("konfig");
    let secrets = konfig.join("secrets");
    fs::create_dir_all(&secrets).expect("secrets");
    let schluessel = "sk-ant-webui-keys-env-test-998877";
    fs::write(
        secrets.join("keys.env"),
        format!("ANTHROPIC_API_KEY={schluessel}\n"),
    )
    .expect("keys.env");

    let (fake, anfragen_pfad) = fake_starten(
        &[nachricht(
            "claude-sonnet-4-5-20250929",
            json!([text("datiert-ok")]),
            "end_turn",
            json!({"input_tokens": 12, "output_tokens": 4}),
        )],
        &cwd,
    );
    let mut cmd = gemeinsam::kalnor_befehl();
    cmd.env("KALNOR_DATA", &daten)
        .env("KALNOR_CONFIG", &konfig)
        .env("KALNOR_PROVIDER_BASE_URL", fake.base_url())
        .env_remove(SCHLUESSEL_VARIABLE)
        .env_remove("ANTHROPIC_API_KEY")
        .args([
            "run",
            "--cwd",
            cwd.to_str().unwrap(),
            "--backend",
            "anthropic-api",
            "--model",
            "claude-sonnet-4-5-20250929",
            "--class",
            "external",
            "--",
            "Antworte knapp.",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let ausgang = ausfuehren(cmd);
    drop(fake);
    let stdout = String::from_utf8_lossy(&ausgang.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    assert!(stdout.contains("datiert-ok"), "{stdout}");
    let anfragen = anfragen_lesen(&anfragen_pfad);
    assert_eq!(anfragen[0]["body"]["model"], "claude-sonnet-4-5-20250929");
    assert!(!stderr.contains(schluessel));
}

#[test]
fn schluessel_erreicht_das_werkzeug_kind_nicht() {
    if !bwrap_da() {
        return;
    }
    let (_v, daten, cwd) = neues_verzeichnis();
    let schluessel = format!("sk-ant-kind-test-geheim-{}", std::process::id());
    let (fake, anfragen_pfad) = fake_starten(
        &[
            nachricht(
                "claude-sonnet-5-5",
                json!([{"type": "tool_use", "id": "toolu_env", "name": "execute_command",
                        "input": {"command": "env; echo ENDE", "timeout_s": 10}}]),
                "tool_use",
                json!({"input_tokens": 5, "output_tokens": 2}),
            ),
            nachricht(
                "claude-sonnet-5-5",
                json!([text("fertig")]),
                "end_turn",
                json!({"input_tokens": 5, "output_tokens": 2}),
            ),
        ],
        &cwd,
    );
    let ausgang = lauf(
        &daten,
        &cwd,
        &fake.base_url(),
        &schluessel,
        &["--access", "exec"],
        "Zeige die Umgebung.",
    );
    drop(fake);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let anfragen = anfragen_lesen(&anfragen_pfad);
    assert_eq!(anfragen.len(), 2);
    let ergebnis = anfragen[1]["body"]["messages"][2]["content"][0]["content"]
        .as_str()
        .expect("tool_result");
    assert!(ergebnis.contains("ENDE"), "Befehl lief nicht: {ergebnis}");
    assert!(!ergebnis.contains(&schluessel), "Schluessel im Kind");
    assert!(!ergebnis.contains(SCHLUESSEL_VARIABLE), "Variable im Kind");
}

/// M1 (Anthropic): ein abgeschnittener Werkzeugaufruf wird nicht ausgefuehrt, der Block bleibt,
/// das Modell bekommt `tool_result` mit `is_error`, die Runde geht weiter.
#[test]
fn abgeschnittener_werkzeugaufruf_bekommt_fehlerergebnis_und_die_runde_geht_weiter() {
    if !bwrap_da() {
        return;
    }
    let (_v, daten, cwd) = neues_verzeichnis();
    let (fake, anfragen_pfad) = fake_starten(
        &[
            nachricht(
                "claude-sonnet-5-5",
                json!([
                    {"type": "thinking", "thinking": "", "signature": "SIG-T"},
                    {"type": "tool_use", "id": "toolu_cut", "name": "write_file",
                     "input": {"path": "a.txt"}}
                ]),
                "max_tokens",
                json!({"input_tokens": 5, "output_tokens": 16384}),
            ),
            nachricht(
                "claude-sonnet-5-5",
                json!([text("fertig")]),
                "end_turn",
                json!({"input_tokens": 5, "output_tokens": 2}),
            ),
        ],
        &cwd,
    );
    let ausgang = lauf(
        &daten,
        &cwd,
        &fake.base_url(),
        "sk-ant-m1",
        &["--access", "write"],
        "Schreibe a.txt.",
    );
    drop(fake);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    assert!(!cwd.join("a.txt").exists(), "abgeschnittener Aufruf lief");
    let anfragen = anfragen_lesen(&anfragen_pfad);
    assert_eq!(anfragen.len(), 2);
    let m = &anfragen[1]["body"]["messages"];
    assert_eq!(m[1]["content"][0]["signature"], "SIG-T");
    assert_eq!(m[1]["content"][1]["id"], "toolu_cut");
    assert_eq!(m[2]["content"][0]["tool_use_id"], "toolu_cut");
    assert_eq!(m[2]["content"][0]["is_error"], true);
    assert!(
        m[2]["content"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Output truncated")
    );
    let ev = ereignisse(&daten, &run_id(&stderr));
    let ergebnisse: Vec<_> = ev
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ToolResult(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(ergebnisse.len(), 1);
    assert_eq!(ergebnisse[0].is_error, Wert::Bekannt(true));
}

/// M1 (openai_chat): `finish_reason: length` mit angefangenem Werkzeugaufruf (kaputte Argumente)
/// wird nicht ausgefuehrt; als Schlussantwort ist `length` ein Fehler `output_truncated`.
#[test]
fn openai_length_wird_wie_bei_anthropic_behandelt() {
    if !bwrap_da() {
        return;
    }
    let antwort = |id: &str, message: Value, finish: &str| {
        json!({"status": 200, "body": {"id": id, "model": "deepseek-flash",
            "choices": [{"message": message, "finish_reason": finish}],
            "usage": {"prompt_tokens": 10, "prompt_cache_hit_tokens": 0,
                      "prompt_cache_miss_tokens": 10, "completion_tokens": 5}}})
    };
    // (a) Werkzeugaufruf abgeschnitten, dann fertig.
    let (_v, daten, cwd) = neues_verzeichnis();
    let (fake, anfragen_pfad) = fake_starten(
        &[
            antwort(
                "r1",
                json!({"role": "assistant", "content": null, "tool_calls": [
                    {"id": "call_cut", "type": "function",
                     "function": {"name": "write_file", "arguments": "{\"path\": \"a.t"}}]}),
                "length",
            ),
            antwort(
                "r2",
                json!({"role": "assistant", "content": "fertig"}),
                "stop",
            ),
        ],
        &cwd,
    );
    let ausgang = ausfuehren(befehl(
        &daten,
        &cwd,
        "deepseek",
        "DEEPSEEK_API_KEY",
        &fake.base_url(),
        "testschluessel-length",
        &["--access", "write"],
        "Schreibe a.txt.",
    ));
    drop(fake);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    assert!(!cwd.join("a.txt").exists());
    let anfragen = anfragen_lesen(&anfragen_pfad);
    let nachrichten = anfragen[1]["body"]["messages"].as_array().unwrap();
    let assistent = nachrichten
        .iter()
        .find(|m| m["role"] == "assistant")
        .unwrap();
    // Kaputte Argumente gehen nicht zurueck.
    assert_eq!(assistent["tool_calls"][0]["function"]["arguments"], "{}");
    let werkzeug = nachrichten.iter().find(|m| m["role"] == "tool").unwrap();
    assert!(
        werkzeug["content"]
            .as_str()
            .unwrap()
            .contains("Output truncated")
    );
    assert!(
        werkzeug.get("is_error").is_none(),
        "openai_chat bleibt unveraendert"
    );

    // (b) Schlussantwort abgeschnitten: Fehler, nicht completed.
    let (_v, daten, cwd) = neues_verzeichnis();
    let (fake, _) = fake_starten(
        &[antwort(
            "r3",
            json!({"role": "assistant", "content": "halber Sat"}),
            "length",
        )],
        &cwd,
    );
    let ausgang = ausfuehren(befehl(
        &daten,
        &cwd,
        "deepseek",
        "DEEPSEEK_API_KEY",
        &fake.base_url(),
        "testschluessel-length",
        &[],
        "Antworte.",
    ));
    drop(fake);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(1), "stderr: {stderr}");
    let ev = ereignisse(&daten, &run_id(&stderr));
    let beendet = run_finished(&ev);
    assert_eq!(beendet.status, LaufEndStatus::Error);
    assert_eq!(beendet.detail, Wert::Bekannt("output_truncated".to_owned()));
    let ursache = beendet.failure.as_ref().expect("failure");
    assert_eq!(ursache.class, FehlerKlasse::Other);
    assert_eq!(ursache.code, Wert::Bekannt("output_truncated".to_owned()));
}

/// M2: auch mit Strom (`--stream=on`, SSE der Messages API) ist ein haengender Request
/// abbrechbar (`kalnor kill`) und endet am Zeitlimit des Laufs (`--timeout`, N1).
#[test]
fn stream_on_macht_den_lauf_nicht_unabbrechbar_und_timeout_greift() {
    if !bwrap_da() {
        return;
    }
    let haengt = |cwd: &Path| {
        fake_starten(
            &[json!({"status": 200, "delay_ms": 30_000, "body": {
                "id": "msg_x", "type": "message", "role": "assistant", "model": "claude-sonnet-5-5",
                "content": [{"type": "text", "text": "zu spaet"}], "stop_reason": "end_turn",
                "usage": {"input_tokens": 1, "output_tokens": 1}}})],
            cwd,
        )
    };
    // Abbruch.
    let (_v, daten, cwd) = neues_verzeichnis();
    let (fake, anfragen_pfad) = haengt(&cwd);
    let mut kind = befehl(
        &daten,
        &cwd,
        "anthropic-api",
        SCHLUESSEL_VARIABLE,
        &fake.base_url(),
        "sk-ant-m2",
        &["--stream=on"],
        "Antworte spaeter.",
    )
    .env("KALNOR_STREAM", "1")
    .spawn()
    .expect("kalnor starten");
    let ende = Instant::now() + Duration::from_secs(10);
    while fs::metadata(&anfragen_pfad).map_or(0, |m| m.len()) == 0 {
        assert!(Instant::now() < ende, "keine Anfrage");
        thread::sleep(Duration::from_millis(20));
    }
    // Die Anfrage ist raus; die Run-ID steht in der ersten `run:`-Zeile von stderr.
    let mut leser = std::io::BufReader::new(kind.stderr.take().expect("stderr"));
    let id = loop {
        let mut zeile = String::new();
        assert!(
            std::io::BufRead::read_line(&mut leser, &mut zeile).expect("stderr") > 0,
            "keine run:-Zeile"
        );
        if let Some(rest) = zeile.trim().strip_prefix("run: ") {
            break RunId::parse(rest.trim()).expect("RunId");
        }
    };
    let start = Instant::now();
    let kill = gemeinsam::kalnor_befehl()
        .env("KALNOR_DATA", &daten)
        .arg("kill")
        .arg(id.as_str())
        .output()
        .expect("kill");
    assert!(
        kill.status.success(),
        "{}",
        String::from_utf8_lossy(&kill.stderr)
    );
    let status = kind.wait().expect("warten");
    assert!(start.elapsed() < Duration::from_secs(5), "Abbruch dauerte");
    assert_eq!(status.code(), Some(1));
    drop(fake);

    // Zeitlimit.
    let (_v, daten, cwd) = neues_verzeichnis();
    let (fake, _) = haengt(&cwd);
    let start = Instant::now();
    let ausgang = lauf(
        &daten,
        &cwd,
        &fake.base_url(),
        "sk-ant-n1",
        &["--stream=on", "--timeout", "2"],
        "Antworte spaeter.",
    );
    drop(fake);
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "Zeitlimit griff nicht"
    );
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    let ev = ereignisse(&daten, &run_id(&stderr));
    assert_eq!(run_finished(&ev).status, LaufEndStatus::Timeout, "{stderr}");
}

/// N1: Eine abgerissene Antwort nach dem Senden ist moeglicherweise berechnet: das Ledger
/// bekommt ein `usage` mit unbekannten Zaehlern, die Anfrage wird wiederholt.
#[test]
fn abgerissene_antwort_bucht_unbekanntes_usage_und_wird_wiederholt() {
    if !bwrap_da() {
        return;
    }
    let (_v, daten, cwd) = neues_verzeichnis();
    let (fake, anfragen_pfad) = fake_starten(
        &[
            json!({"status": 200, "body_abbruch": true, "body": {"type": "message"}}),
            nachricht(
                "claude-sonnet-5-5",
                json!([text("fertig")]),
                "end_turn",
                json!({"input_tokens": 5, "output_tokens": 2}),
            ),
        ],
        &cwd,
    );
    // Die Regel gilt fuer Anfragen ohne Strom (abgerissene fertige Antwort).
    let ausgang = lauf(
        &daten,
        &cwd,
        &fake.base_url(),
        "sk-ant-n1b",
        &["--stream=off"],
        "Antworte.",
    );
    drop(fake);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    assert_eq!(anfragen_lesen(&anfragen_pfad).len(), 2);
    let ev = ereignisse(&daten, &run_id(&stderr));
    let n = nutzungen(&ev);
    assert_eq!(n.len(), 2);
    assert_eq!(n[0].input_tokens, Wert::Unbekannt);
    assert_eq!(n[0].cost_micro_usd, Wert::Unbekannt);
    assert_eq!(n[1].input_tokens, Wert::Bekannt(5));
}

/// N2: weicht das gemeldete Modell vom angefragten ab, gilt das teurere der beiden.
#[test]
fn abweichendes_modell_wird_zum_teureren_preis_gerechnet() {
    if !bwrap_da() {
        return;
    }
    let (_v, daten, cwd) = neues_verzeichnis();
    // Angefragt: sonnet 5.5 (2 / 10 USD), gemeldet: opus 5.5 (4 / 20 USD).
    let (fake, _) = fake_starten(
        &[nachricht(
            "claude-opus-5-5",
            json!([text("ok")]),
            "end_turn",
            json!({"input_tokens": 1000, "output_tokens": 100,
                   "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}),
        )],
        &cwd,
    );
    let ausgang = lauf(
        &daten,
        &cwd,
        &fake.base_url(),
        "sk-ant-n2",
        &[],
        "Antworte.",
    );
    drop(fake);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let bericht = report(&daten, &run_id(&stderr));
    // opus: 1000*4 + 100*20 = 6000 micro-USD (sonnet waeren 3000).
    assert_eq!(
        bericht["cost"]["computed"]["known"],
        json!(6000),
        "{bericht}"
    );
    // Umgekehrt (gemeldet billiger als angefragt): angefragtes Modell zaehlt.
    let (_v, daten, cwd) = neues_verzeichnis();
    let (fake, _) = fake_starten(
        &[nachricht(
            "claude-haiku-5-5",
            json!([text("ok")]),
            "end_turn",
            json!({"input_tokens": 1000, "output_tokens": 100,
                   "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}),
        )],
        &cwd,
    );
    let ausgang = lauf(
        &daten,
        &cwd,
        &fake.base_url(),
        "sk-ant-n2",
        &[],
        "Antworte.",
    );
    drop(fake);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    let bericht = report(&daten, &run_id(&stderr));
    assert_eq!(
        bericht["cost"]["computed"]["known"],
        json!(3000),
        "{bericht}"
    );
}

/// N4: `refusal` mit Kategorie aus `stop_details`: Klasse `policy`, Code `refusal`, Kategorie
/// im Text nur aus `[a-z0-9_-]`.
#[test]
fn refusal_traegt_die_kategorie_ohne_freitext() {
    if !bwrap_da() {
        return;
    }
    for (kategorie, erwartet) in [
        ("cyber", "refusal:cyber"),
        ("Freitext mit Leerzeichen", "refusal"),
    ] {
        let (_v, daten, cwd) = neues_verzeichnis();
        let mut eintrag = nachricht(
            "claude-sonnet-5-5",
            json!([]),
            "refusal",
            json!({"input_tokens": 5, "output_tokens": 0}),
        );
        eintrag["body"]["stop_details"] = json!({"category": kategorie});
        let (fake, _) = fake_starten(&[eintrag], &cwd);
        let ausgang = lauf(
            &daten,
            &cwd,
            &fake.base_url(),
            "sk-ant-n4",
            &[],
            "Antworte.",
        );
        drop(fake);
        let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
        assert_eq!(ausgang.status.code(), Some(1), "stderr: {stderr}");
        let ev = ereignisse(&daten, &run_id(&stderr));
        let beendet = run_finished(&ev);
        let ursache = beendet.failure.as_ref().expect("failure");
        assert_eq!(ursache.class, FehlerKlasse::Policy);
        assert_eq!(ursache.code, Wert::Bekannt(erwartet.to_owned()));
        assert_eq!(
            beendet.detail,
            Wert::Bekannt(format!("http:200:{erwartet}"))
        );
        assert!(stderr.contains(erwartet), "{stderr}");
        assert!(!stderr.contains("Freitext mit"), "{stderr}");
    }
}

/// N3: ein fehlgeschlagenes Werkzeug (hier: Datei fehlt) geht als `tool_result` mit
/// `is_error: true` an die API, ueber das interne Feld und nicht ueber einen Textpraefix.
#[test]
fn werkzeugfehler_setzt_is_error_ueber_das_interne_feld() {
    if !bwrap_da() {
        return;
    }
    let (_v, daten, cwd) = neues_verzeichnis();
    let (fake, anfragen_pfad) = fake_starten(
        &[
            nachricht(
                "claude-sonnet-5-5",
                json!([{"type": "tool_use", "id": "toolu_f", "name": "read_file",
                        "input": {"path": "gibtsnicht.txt"}}]),
                "tool_use",
                json!({"input_tokens": 5, "output_tokens": 2}),
            ),
            nachricht(
                "claude-sonnet-5-5",
                json!([text("fertig")]),
                "end_turn",
                json!({"input_tokens": 5, "output_tokens": 2}),
            ),
        ],
        &cwd,
    );
    let ausgang = lauf(&daten, &cwd, &fake.base_url(), "sk-ant-n3", &[], "Lies.");
    drop(fake);
    assert_eq!(ausgang.status.code(), Some(0));
    let anfragen = anfragen_lesen(&anfragen_pfad);
    let ergebnis = &anfragen[1]["body"]["messages"][2]["content"][0];
    assert_eq!(ergebnis["is_error"], true, "{ergebnis}");
}

/// SSE der Messages API: Thinking (mit Signatur), Text-Deltas und ein fragmentierter
/// `tool_use` werden zur selben Antwort wie ohne Strom; die zweite Anfrage gibt den
/// Thinking-Block mit Signatur unveraendert zurueck.
#[test]
fn sse_strom_mit_thinking_text_und_werkzeug() {
    if !bwrap_da() {
        return;
    }
    let (_v, daten, cwd) = neues_verzeichnis();
    let ev = |e: Value| {
        Value::String(format!(
            "event: {}\ndata: {e}",
            e["type"].as_str().unwrap_or("x")
        ))
    };
    let (fake, anfragen_pfad) = fake_starten(
        &[
            json!({"status": 200, "ohne_done": true, "stream": [
                ev(json!({"type":"message_start","message":{"id":"msg_s1","type":"message","role":"assistant",
                    "model":"claude-sonnet-5-5","content":[],"usage":{"input_tokens":100,"output_tokens":1}}})),
                ev(json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}})),
                ev(json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"ueberlegen"}})),
                ev(json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"SIG1"}})),
                ev(json!({"type":"content_block_stop","index":0})),
                ev(json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}})),
                ev(json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Ich lese "}})),
                ev(json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"README."}})),
                ev(json!({"type":"content_block_stop","index":1})),
                ev(json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_s1","name":"read_file","input":{}}})),
                ev(json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}})),
                ev(json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"\"README.md\"}"}})),
                ev(json!({"type":"content_block_stop","index":2})),
                ev(json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}})),
                ev(json!({"type":"message_stop"}))
            ]}),
            json!({"status": 200, "ohne_done": true, "stream": [
                ev(json!({"type":"message_start","message":{"id":"msg_s2","type":"message","role":"assistant",
                    "model":"claude-sonnet-5-5","content":[],"usage":{"input_tokens":150,"output_tokens":1}}})),
                ev(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})),
                ev(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Fertig."}})),
                ev(json!({"type":"content_block_stop","index":0})),
                ev(json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}})),
                ev(json!({"type":"message_stop"}))
            ]}),
        ],
        &cwd,
    );
    let ausgang = lauf(
        &daten,
        &cwd,
        &fake.base_url(),
        "sk-ant-sse",
        &["--stream=on"],
        "Lies die README.",
    );
    drop(fake);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let ev = ereignisse(&daten, &run_id(&stderr));
    let texte: Vec<String> = ev
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::AssistantText(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        texte,
        vec!["Ich lese README.".to_owned(), "Fertig.".to_owned()]
    );
    assert!(ev.iter().any(|e| matches!(&e.payload, Payload::ToolCall(a)
        if a.name == "read_file" && a.input == json!({"path": "README.md"}))));
    let n = nutzungen(&ev);
    assert_eq!(n.len(), 2);
    assert_eq!(n[0].output_tokens, Wert::Bekannt(20));
    let anfragen = anfragen_lesen(&anfragen_pfad);
    assert_eq!(anfragen.len(), 2);
    assert_eq!(anfragen[0]["body"]["stream"], true);
    assert_eq!(anfragen[0]["body"]["max_tokens"], json!(64_000));
    let zurueck = &anfragen[1]["body"]["messages"][1]["content"][0];
    assert_eq!(zurueck["type"], "thinking");
    assert_eq!(zurueck["signature"], "SIG1");
}
