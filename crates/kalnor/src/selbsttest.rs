//! Selbsttest-Befehl fuer die Abnahme von Phase 1a.
//!
//! Der Befehl laeuft die Pruefpunkte der Abnahme mit einem eigenen,
//! frischen Datenordner ab, ohne die normalen Daten anzufassen. Schritt A
//! prueft einen kurzen Live- oder Fake-Lauf, Schritt B den Waisenfall
//! (SIGKILL, recover, resolve). Alle Wartezeiten haben eine Frist. Mit
//! `--backend codex` laufen dieselben Schritte und Pruefpunkte mit codex.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protocol::ereignis::{LaufEndStatus, Payload};
use kalnor_protocol::{Ereignis, RunId, Wert};
use kalnor_runner::{PidDatei, ProzessStat};
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::anbieter::Anbieter;
use crate::backend::Backend;
use crate::cli::SelbsttestArgs;
use crate::fehler::Fehler;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const GIT_HASH: Option<&str> = option_env!("KALNOR_GIT_HASH");
const TESTHAKEN_ENV: &str = "KALNOR_SELFTEST_ERROR";

const SCHRITT_A_FRIST_LIVE: Duration = Duration::from_secs(600);
const SCHRITT_A_FRIST_FAKE: Duration = Duration::from_secs(120);
const SCHRITT_B_START_FRIST: Duration = Duration::from_secs(120);
const SCHRITT_C_FRIST_LIVE: Duration = Duration::from_secs(600);
const SCHRITT_C_FRIST_FAKE: Duration = Duration::from_secs(120);
const RECOVER_FRIST: Duration = Duration::from_secs(180);
const RESOLVE_FRIST: Duration = Duration::from_secs(60);
const REPORT_FRIST: Duration = Duration::from_secs(60);
const POLL_INTERVALL: Duration = Duration::from_millis(50);

/// Fake-Claude-Strom fuer Schritt A: system init, Read-tool_call,
/// tool_result, assistant_text und ein erfolgreiches result.
const STROM_SCHRITT_A: &str = r#"{"type":"system","subtype":"init","cwd":"arbeitsverzeichnis","session_id":"selbsttest-a","model":"claude-haiku-5-5"}
{"type":"assistant","message":{"model":"claude-haiku-5-5","id":"msg_selbsttest_a","type":"message","role":"assistant","content":[{"type":"tool_use","id":"toolu_selbsttest_a","name":"Read","input":{"file_path":"README.md"}}]},"session_id":"selbsttest-a"}
{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_selbsttest_a","content":"Selbsttest README","is_error":false}]},"session_id":"selbsttest-a"}
{"type":"assistant","message":{"model":"claude-haiku-5-5","id":"msg_selbsttest_a","type":"message","role":"assistant","content":[{"type":"text","text":"Die Datei enthaelt den Selbsttest-Inhalt."}],"usage":{"input_tokens":10,"cache_creation_input_tokens":2,"cache_read_input_tokens":3,"output_tokens":4}},"session_id":"selbsttest-a"}
{"type":"result","subtype":"success","is_error":false,"result":"Die Datei enthaelt den Selbsttest-Inhalt.","session_id":"selbsttest-a","total_cost_usd":0.001,"usage":{"input_tokens":10,"cache_creation_input_tokens":2,"cache_read_input_tokens":3,"output_tokens":4}}
"#;

/// Fake-Codex-Strom fuer Schritt A: thread.started, Ankuendigung, ein
/// command_execution mit Ergebnis, Antwort und turn.completed mit Usage.
const STROM_SCHRITT_A_CODEX: &str = r#"{"type":"thread.started","thread_id":"selbsttest-a"}
{"type":"turn.started"}
{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"Ich lese die README.md."}}
{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"/usr/bin/bash -lc 'cat README.md'","aggregated_output":"","exit_code":null,"status":"in_progress"}}
{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"/usr/bin/bash -lc 'cat README.md'","aggregated_output":"Selbsttest README\n","exit_code":0,"status":"completed"}}
{"type":"item.completed","item":{"id":"item_2","type":"agent_message","text":"Die Datei enthaelt den Selbsttest-Inhalt."}}
{"type":"turn.completed","usage":{"input_tokens":100,"cached_input_tokens":60,"cache_write_input_tokens":0,"output_tokens":12,"reasoning_output_tokens":0}}
"#;

/// Ein einzelner Pruefpunkt mit Ergebnis und Erklaerung.
struct Pruefpunkt {
    name: String,
    ok: bool,
    erklaerung: String,
}

impl Pruefpunkt {
    fn bestanden(name: impl Into<String>, erklaerung: impl Into<String>) -> Pruefpunkt {
        Pruefpunkt {
            name: name.into(),
            ok: true,
            erklaerung: erklaerung.into(),
        }
    }

    fn fehlgeschlagen(name: impl Into<String>, erklaerung: impl Into<String>) -> Pruefpunkt {
        Pruefpunkt {
            name: name.into(),
            ok: false,
            erklaerung: erklaerung.into(),
        }
    }

    fn zeile(&self) -> String {
        let marke = if self.ok { "✓" } else { "✗" };
        format!("{marke} {}: {}", self.name, self.erklaerung)
    }
}

/// Gesammeltes Ergebnis fuer Ausgabe und Markdown-Protokoll.
struct Protokoll {
    backend: Backend,
    modus: &'static str,
    punkte: Vec<Pruefpunkt>,
    lauf_ids: Vec<(String, String)>,
    diagnose: Option<String>,
}

impl Protokoll {
    fn neu(backend: Backend, ohne_live: bool) -> Protokoll {
        Protokoll {
            backend,
            modus: if ohne_live { "ohne-live" } else { "live" },
            punkte: Vec::new(),
            lauf_ids: Vec::new(),
            diagnose: None,
        }
    }

    fn fehlgeschlagen(&self) -> usize {
        self.punkte.iter().filter(|punkt| !punkt.ok).count()
    }

    fn schreiben(&self, pfad: &Path) -> Result<(), Fehler> {
        let mut inhalt = String::new();
        match self.backend {
            Backend::Claude => inhalt.push_str("# Selbsttest Abnahme 1a\n\n"),
            Backend::Codex | Backend::Agy | Backend::Anbieter(_) | Backend::Lokal => {
                inhalt.push_str(&format!("# Selbsttest {}\n\n", self.backend.name()));
            }
        }
        inhalt.push_str(&format!("- Zeitpunkt: {}\n", crate::konfig::jetzt_ts()));
        inhalt.push_str(&format!("- Version: {VERSION}\n"));
        inhalt.push_str(&format!("- Commit: {}\n", GIT_HASH.unwrap_or("unbekannt")));
        inhalt.push_str(&format!("- Backend: {}\n", self.backend.name()));
        inhalt.push_str(&format!("- Modus: {}\n\n", self.modus));
        if let Some(diagnose) = &self.diagnose {
            inhalt.push_str("## Diagnose\n\n");
            inhalt.push_str(&format!("{diagnose}\n\n"));
        }
        inhalt.push_str("## Checks\n\n");
        for punkt in &self.punkte {
            inhalt.push_str(&format!("- {}\n", punkt.zeile()));
        }
        inhalt.push_str("\n## Run IDs\n\n");
        for (schritt, id) in &self.lauf_ids {
            inhalt.push_str(&format!("- {schritt}: {id}\n"));
        }
        inhalt.push_str("\n## Gesamt\n\n");
        inhalt.push_str(&gesamtzeile(self.backend, self.fehlgeschlagen()));
        inhalt.push('\n');
        fs::write(pfad, inhalt)?;
        Ok(())
    }
}

/// Kontext fuer die untergeordneten kalnor-Aufrufe.
struct Kontext {
    exe: PathBuf,
    backend: Backend,
    ohne_live: bool,
    fake: Option<PathBuf>,
}

impl Kontext {
    fn neu(backend: Backend, ohne_live: bool) -> Result<Kontext, Fehler> {
        let exe = std::env::current_exe()?;
        let fake = ohne_live.then(|| fake_ermitteln(&exe, backend)).flatten();
        if ohne_live && fake.is_none() {
            let name = fake_name(backend);
            return Err(Fehler::Bedienung(format!(
                "selftest: --offline requires placeholder {name}, which only exists in \
                 dev builds (cargo build in repo, then target/debug/kalnor). \
                 For verification run `kalnor selftest` without flags."
            )));
        }
        Ok(Kontext {
            exe,
            backend,
            ohne_live,
            fake,
        })
    }

    fn befehl(&self, daten: &Path) -> Command {
        let mut befehl = Command::new(&self.exe);
        befehl.env("KALNOR_DATA", daten);
        match self.backend {
            Backend::Claude => setze_fake(&mut befehl, "KALNOR_CLAUDE_BIN", self.fake.as_deref()),
            Backend::Codex => setze_fake(&mut befehl, "KALNOR_CODEX_BIN", self.fake.as_deref()),
            Backend::Agy => setze_fake(&mut befehl, "KALNOR_AGY_BIN", self.fake.as_deref()),
            Backend::Anbieter(_) | Backend::Lokal => {}
        }
        befehl
    }

    /// Fuegt die Backend-Argumente eines `run` an: Backend, Rechte, Klasse.
    fn run_argumente(&self, befehl: &mut Command, arbeit: &Path, schritt: Schritt) {
        befehl.arg("run").arg("--cwd").arg(arbeit);
        match (self.backend, schritt) {
            (Backend::Claude, Schritt::A) => {
                befehl
                    .arg("--access")
                    .arg("read")
                    .arg("--class")
                    .arg("subscription")
                    .arg("--model")
                    .arg("claude-haiku-5-5");
            }
            (Backend::Claude, Schritt::B) => {
                befehl
                    .arg("--access")
                    .arg("exec")
                    .arg("--class")
                    .arg("subscription");
            }
            (Backend::Codex | Backend::Agy, _) => {
                befehl
                    .arg("--backend")
                    .arg(self.backend.name())
                    .arg("--access")
                    .arg("read")
                    .arg("--class")
                    .arg("subscription");
            }
            (Backend::Claude, Schritt::C) => {}
            (Backend::Anbieter(_), Schritt::A) => {
                befehl
                    .arg("--backend")
                    .arg(self.backend.name())
                    .arg("--class")
                    .arg("external");
            }
            (Backend::Anbieter(_), Schritt::B) => {
                befehl
                    .arg("--backend")
                    .arg(self.backend.name())
                    .arg("--class")
                    .arg("external")
                    .arg("--timeout")
                    .arg("120");
            }
            (Backend::Anbieter(_), Schritt::C) => {
                befehl
                    .arg("--backend")
                    .arg(self.backend.name())
                    .arg("--class")
                    .arg("external")
                    .arg("--access")
                    .arg("write")
                    .arg("--timeout")
                    .arg("120");
            }
            (Backend::Lokal, Schritt::A) => {
                befehl
                    .arg("--backend")
                    .arg("local")
                    .arg("--class")
                    .arg("local");
            }
            (Backend::Lokal, Schritt::B) => {
                befehl
                    .arg("--backend")
                    .arg("local")
                    .arg("--class")
                    .arg("local")
                    .arg("--timeout")
                    .arg("120");
            }
            (Backend::Lokal, Schritt::C) => {
                befehl
                    .arg("--backend")
                    .arg("local")
                    .arg("--class")
                    .arg("local")
                    .arg("--access")
                    .arg("write")
                    .arg("--timeout")
                    .arg("120");
            }
        }
    }
}

/// Setzt oder entfernt die Umgebungsvariable eines Fake-Binarys.
fn setze_fake(befehl: &mut Command, variable: &str, fake: Option<&Path>) {
    match fake {
        Some(pfad) => {
            befehl.env(variable, pfad);
        }
        None => {
            befehl.env_remove(variable);
        }
    }
}

/// Laufender Fake-Anbieter; beendet sich beim Aufraeumen selbst.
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

/// Startet den Fake-Anbieter mit einem Skript und wartet auf den Port.
fn fakeanbieter_starten(
    kontext: &Kontext,
    skript: &Path,
    anfragen: &Path,
) -> Result<FakeAnbieter, Fehler> {
    let fake = kontext
        .fake
        .as_ref()
        .ok_or_else(|| Fehler::Bedienung("fake provider missing".to_owned()))?;
    let port_datei = skript.with_extension("port");
    let mut kind = Command::new(fake)
        .arg(skript)
        .arg(anfragen)
        .arg(&port_datei)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let port = warte_auf_port(&port_datei, &mut kind)?;
    Ok(FakeAnbieter { kind, port })
}

/// Wartet mit Frist auf die Portdatei des Fake-Anbieters.
fn warte_auf_port(pfad: &Path, kind: &mut Child) -> Result<u16, Fehler> {
    let ende = Instant::now() + SCHRITT_B_START_FRIST;
    loop {
        if let Ok(text) = fs::read_to_string(pfad)
            && let Ok(port) = text.trim().parse::<u16>()
        {
            return Ok(port);
        }
        if kind.try_wait()?.is_some() {
            let mut stderr = String::new();
            if let Some(mut ausgabe) = kind.stderr.take() {
                let _ = ausgabe.read_to_string(&mut stderr);
            }
            return Err(Fehler::Bedienung(format!(
                "fake provider exited too early: {stderr}"
            )));
        }
        if Instant::now() >= ende {
            let _ = kind.kill();
            let _ = kind.wait();
            return Err(Fehler::Bedienung(
                "fakeanbieter lieferte keinen Port".to_owned(),
            ));
        }
        std::thread::sleep(POLL_INTERVALL);
    }
}

/// Schreibt das Fake-Skript eines Provider-Selbsttests und startet den Server.
fn provider_fake_starten(
    kontext: &Kontext,
    arbeit: &Path,
    schritt: Schritt,
) -> Result<FakeAnbieter, Fehler> {
    let name = match schritt {
        Schritt::A => "schritt-a",
        Schritt::B => "schritt-b",
        Schritt::C => "schritt-c",
    };
    let skript = arbeit.join(format!("{name}-anbieter.jsonl"));
    let anfragen = arbeit.join(format!("{name}-anfragen.jsonl"));
    fs::write(&skript, provider_fake_skript(kontext.backend, schritt))?;
    fakeanbieter_starten(kontext, &skript, &anfragen)
}

/// Modell des Fake-Anbieters, damit der Bericht bepreist werden kann.
fn provider_fake_model(backend: Backend) -> &'static str {
    match backend {
        Backend::Anbieter(_) => backend
            .eintrag()
            .and_then(Anbieter::standard_modell)
            .unwrap_or("unknown"),
        Backend::Lokal => "qwen3:8b",
        Backend::Claude | Backend::Codex | Backend::Agy => "unknown",
    }
}

/// Usage-Objekt, das DeepSeek- und Kimi-Zaehler vollstaendig fuellt.
fn provider_fake_usage() -> Value {
    json!({
        "prompt_tokens": 10,
        "prompt_cache_hit_tokens": 5,
        "prompt_cache_miss_tokens": 5,
        "completion_tokens": 10,
        "completion_tokens_details": {"reasoning_tokens": 3},
        "prompt_tokens_details": {"cached_tokens": 5, "cache_write_tokens": 0}
    })
}

/// Usage-Objekt im Ollama-Format ohne Reasoning- und Cache-Write-Zaehler.
fn provider_fake_usage_lokal() -> Value {
    json!({
        "prompt_tokens": 10,
        "prompt_tokens_details": {"cached_tokens": 0},
        "completion_tokens": 10,
        "total_tokens": 20
    })
}

/// True, wenn das Backend die Messages API spricht (`anthropic_messages`).
fn ist_anthropic(backend: Backend) -> bool {
    backend
        .eintrag()
        .is_some_and(|a| a.protocol == crate::anbieter::Protokoll::AnthropicMessages)
}

/// Usage-Objekt passend zum Backend.
fn provider_fake_usage_fuer(backend: Backend) -> Value {
    match backend {
        Backend::Lokal => provider_fake_usage_lokal(),
        _ if ist_anthropic(backend) => json!({
            "input_tokens": 5,
            "cache_read_input_tokens": 5,
            "cache_creation_input_tokens": 0,
            "output_tokens": 10
        }),
        _ => provider_fake_usage(),
    }
}

/// Eindeutige Antwort-ID je Fake-Antwort (der Bericht zaehlt Requests nach der ID).
fn anthropic_id() -> String {
    static ZAEHLER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    format!(
        "msg_selbsttest_{}",
        ZAEHLER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

/// Antwortkoerper der Messages API mit einem Werkzeugaufruf.
fn anthropic_antwort_tool(
    modell: &str,
    id: &str,
    name: &str,
    argumente: &Value,
    usage: &Value,
) -> Value {
    json!({
        "id": anthropic_id(), "type": "message", "role": "assistant", "model": modell,
        "content": [{"type": "tool_use", "id": id, "name": name, "input": argumente}],
        "stop_reason": "tool_use", "stop_sequence": null, "usage": usage
    })
}

/// Antwortkoerper der Messages API mit einem Schlusstext.
fn anthropic_antwort_text(modell: &str, text: &str, usage: &Value) -> Value {
    json!({
        "id": anthropic_id(), "type": "message", "role": "assistant", "model": modell,
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn", "stop_sequence": null, "usage": usage
    })
}

/// Antwortkoerper mit einem Werkzeugaufruf.
fn provider_antwort_tool(
    modell: &str,
    id: &str,
    name: &str,
    argumente: &Value,
    usage: &Value,
) -> Value {
    json!({
        "id": "resp",
        "model": modell,
        "choices": [{"message": {
            "role": "assistant",
            "content": null,
            "tool_calls": [{
                "id": id,
                "type": "function",
                "function": {
                    "name": name,
                    "arguments": serde_json::to_string(argumente).unwrap_or_default()
                }
            }]
        }}],
        "usage": usage
    })
}

/// Antwortkoerper mit einem Schlusstext ohne Werkzeugaufruf.
fn provider_antwort_text(modell: &str, text: &str, usage: &Value) -> Value {
    json!({
        "id": "resp",
        "model": modell,
        "choices": [{"message": {"role": "assistant", "content": text}}],
        "usage": usage
    })
}

/// Baut das JSONL-Skript des Fake-Anbieters fuer einen Selbsttest-Schritt.
fn provider_fake_skript(backend: Backend, schritt: Schritt) -> String {
    let modell = provider_fake_model(backend);
    let usage = provider_fake_usage_fuer(backend);
    let anthropic = ist_anthropic(backend);
    let tool = |id: &str, name: &str, argumente: &Value| {
        if anthropic {
            anthropic_antwort_tool(modell, id, name, argumente, &usage)
        } else {
            provider_antwort_tool(modell, id, name, argumente, &usage)
        }
    };
    let mut zeilen = Vec::new();
    match schritt {
        Schritt::C => {
            zeilen.push(
                json!({
                    "status": 200,
                    "body": tool(
                        "call_schreiben",
                        "write_file",
                        &json!({"path": "neu/selbsttest.txt", "content": "selbsttest inhalt"}),
                    )
                })
                .to_string(),
            );
        }
        Schritt::A | Schritt::B => {
            let runden = if matches!(schritt, Schritt::A) { 1 } else { 3 };
            for index in 0..runden {
                zeilen.push(
                    json!({
                        "status": 200,
                        "body": tool(
                            &format!("call_{index}"),
                            "read_file",
                            &json!({"path": "README.md"}),
                        )
                    })
                    .to_string(),
                );
            }
        }
    }
    zeilen.push(
        json!({
            "status": 200,
            "body": if anthropic {
                anthropic_antwort_text(modell, "fertig", &usage)
            } else {
                provider_antwort_text(modell, "fertig", &usage)
            }
        })
        .to_string(),
    );
    let mut text = zeilen.join("\n");
    text.push('\n');
    text
}

/// Schluessel-Variable eines Provider-Backends.
fn provider_schluessel_variable(backend: Backend) -> &'static str {
    match backend {
        Backend::Anbieter(_) => backend
            .eintrag()
            .and_then(Anbieter::schluessel_variable)
            .unwrap_or_default(),
        Backend::Lokal | Backend::Claude | Backend::Codex | Backend::Agy => "",
    }
}

/// Setzt Schluessel und Basis-URL eines Fake-Provider-Laufs.
fn provider_fake_env(befehl: &mut Command, backend: Backend, base_url: &str) {
    if backend == Backend::Lokal {
        befehl.env("KALNOR_LOCAL_BASE_URL", base_url);
        return;
    }
    befehl.env("KALNOR_PROVIDER_BASE_URL", base_url);
    befehl.env(
        provider_schluessel_variable(backend),
        "selbsttest-fake-schluessel",
    );
}

/// Schritt des Selbsttests, fuer die Argumente des `run`.
#[derive(Clone, Copy)]
enum Schritt {
    A,
    B,
    C,
}

/// Ergebnis eines abgeschlossenen Unterbefehls.
struct LaufAusgang {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

/// Gelesener Zustand eines Laufs fuer die Pruefpunkte.
struct LaufDaten {
    zustand: String,
    ereignisse: Vec<Ereignis>,
    detail: Option<String>,
    kette_ok: bool,
}

/// Fuehrt `kalnor selbsttest` aus und liefert den Exitcode.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn das Backend unbekannt oder nicht selbsttestfähig ist,
/// der Kontext nicht erstellt oder das Arbeitsverzeichnis nicht angelegt werden kann.
pub fn selbsttest(args: SelbsttestArgs) -> Result<i32, Fehler> {
    let ohne_live = args.ohne_live;
    let backend = Backend::parsen(args.backend.as_deref())?;
    // Der Selbsttest lenkt Anbieter ueber `KALNOR_PROVIDER_BASE_URL` auf den Fake um; fuer
    // Eintraege aus der eigenen Datei gilt die Ueberschreibung nicht (K-C). Ohne diese Sperre
    // ginge der Fake-Schluessel an den echten Host.
    if backend.herkunft() == Some(crate::anbieter::Herkunft::Konfig) {
        return Err(Fehler::Bedienung(format!(
            "selftest: custom provider {} from providers.v1.json has no self-test; \
             it would hit the real host (use an embedded provider or run)",
            backend.name()
        )));
    }
    let kontext = Kontext::neu(backend, ohne_live)?;
    let wurzel = crate::konfig::daten_verzeichnis()?;
    let daten = wurzel.join(format!("selbsttest-{}", kompakter_zeitstempel()));
    fs::create_dir_all(&daten)?;
    verzeichnis_rechte(&daten);

    let protokoll_pfad = match &args.protokoll {
        Some(pfad) => pfad.clone(),
        None => daten.join("protokoll.md"),
    };

    let arbeit = arbeit_verzeichnis_anlegen()?;

    let mut protokoll = Protokoll::neu(backend, ohne_live);
    schritt_a(&daten, &arbeit, &kontext, &mut protokoll);
    schritt_b(&daten, &arbeit, &kontext, &mut protokoll);
    if kontext.backend.ist_provider() {
        schritt_c(&daten, &arbeit, &kontext, &mut protokoll);
    }

    if testhaken_gesetzt() {
        protokoll.punkte.push(Pruefpunkt::fehlgeschlagen(
            "Testhaken",
            format!("intentionally failed because {TESTHAKEN_ENV} is set"),
        ));
    }

    aufraeumen(&arbeit, backend);
    protokoll.schreiben(&protokoll_pfad)?;

    for punkt in &protokoll.punkte {
        // Erklaerungen und Diagnose enthalten Laufdetails (Fremdtext): einzeilig filtern.
        println!("{}", crate::terminal::terminal_sicher_zeile(&punkt.zeile()));
    }
    if let Some(diagnose) = &protokoll.diagnose {
        println!(
            "  Diagnose run_finished.detail: {}",
            crate::terminal::terminal_sicher_zeile(diagnose)
        );
    }
    let fehlgeschlagen = protokoll.fehlgeschlagen();
    println!("{}", gesamtzeile(backend, fehlgeschlagen));
    // Der Pfad kommt aus `--log` oder dem Datenordner (Dateinamen sind Fremdtext).
    println!(
        "Protokoll: {}",
        crate::terminal::terminal_sicher_zeile(&protokoll_pfad.display().to_string())
    );

    Ok(if fehlgeschlagen == 0 { 0 } else { 1 })
}

fn pruefe_schritt_a_ereignisse(
    daten: &Path,
    kontext: &Kontext,
    run_id: &RunId,
    lauf: &LaufDaten,
    protokoll: &mut Protokoll,
) {
    let status_ok = lauf.zustand == "succeeded";
    protokoll.punkte.push(if status_ok {
        Pruefpunkt::bestanden(
            "Step A: state succeeded",
            format!("Final state is {}", lauf.zustand),
        )
    } else {
        Pruefpunkt::fehlgeschlagen(
            "Step A: state succeeded",
            format!("Final state is {}", lauf.zustand),
        )
    });

    protokoll.punkte.push(if lauf.kette_ok {
        Pruefpunkt::bestanden("Step A: chain intact", "Hash chain verified")
    } else {
        Pruefpunkt::fehlgeschlagen("Step A: chain intact", "Hash chain is invalid")
    });

    let reihenfolge = routing_vor_start(&lauf.ereignisse);
    protokoll.punkte.push(if reihenfolge {
        Pruefpunkt::bestanden(
            "Step A: event order",
            "routing_decision precedes run_started",
        )
    } else {
        Pruefpunkt::fehlgeschlagen(
            "Step A: event order",
            "routing_decision does not precede run_started",
        )
    });

    let werkzeuge = hat_werkzeugpaar(&lauf.ereignisse);
    protokoll.punkte.push(if werkzeuge {
        Pruefpunkt::bestanden(
            "Step A: tool round",
            "at least one tool_call and tool_result present",
        )
    } else {
        Pruefpunkt::fehlgeschlagen("Step A: tool round", "tool_call or tool_result missing")
    });

    let nutzung = hat_nutzung(&lauf.ereignisse);
    protokoll.punkte.push(if nutzung {
        Pruefpunkt::bestanden("Step A: usage", "at least one usage event present")
    } else {
        Pruefpunkt::fehlgeschlagen("Step A: usage", "no usage event present")
    });

    let genau_ein_ende = run_finished_anzahl(&lauf.ereignisse, None) == 1;
    protokoll.punkte.push(if genau_ein_ende {
        Pruefpunkt::bestanden(
            "Step A: exactly one run_finished",
            "exactly one run_finished event present",
        )
    } else {
        Pruefpunkt::fehlgeschlagen(
            "Step A: exactly one run_finished",
            "not exactly one run_finished event present",
        )
    });

    let report_ok = report_konsistent(daten, kontext, run_id, &lauf.ereignisse);
    protokoll.punkte.push(if report_ok {
        Pruefpunkt::bestanden("Step A: report consistent", "Report matches events")
    } else {
        Pruefpunkt::fehlgeschlagen("Step A: report consistent", "Report diverges from events")
    });

    let cgroup_ok = cgroup_weg(run_id);
    protokoll.punkte.push(if cgroup_ok {
        Pruefpunkt::bestanden("Step A: no leftovers", "Run cgroup was removed")
    } else {
        Pruefpunkt::fehlgeschlagen(
            "Step A: no leftovers",
            "Run cgroup still present or indeterminate",
        )
    });
}

/// Schritt A: kurzer Lauf mit Werkzeug Read, danach Pruefung der Ereignisse.
fn schritt_a(daten: &Path, arbeit: &Path, kontext: &Kontext, protokoll: &mut Protokoll) {
    let prompt = schritt_a_prompt(arbeit, kontext);
    let frist = if kontext.ohne_live {
        SCHRITT_A_FRIST_FAKE
    } else {
        SCHRITT_A_FRIST_LIVE
    };

    let fake_anbieter = if kontext.ohne_live && kontext.backend.ist_provider() {
        match provider_fake_starten(kontext, arbeit, Schritt::A) {
            Ok(server) => Some(server),
            Err(fehler) => {
                protokoll.punkte.push(Pruefpunkt::fehlgeschlagen(
                    "Step A",
                    format!("Fake provider not started: {fehler}"),
                ));
                return;
            }
        }
    } else {
        None
    };

    let mut befehl = kontext.befehl(daten);
    kontext.run_argumente(&mut befehl, arbeit, Schritt::A);
    if let Some(server) = &fake_anbieter {
        provider_fake_env(&mut befehl, kontext.backend, &server.base_url());
    }
    befehl.arg("--").arg(&prompt);

    let ausgang = match ausfuehren(befehl, frist) {
        Ok(ausgang) => ausgang,
        Err(fehler) => {
            protokoll.punkte.push(Pruefpunkt::fehlgeschlagen(
                "Step A",
                format!("could not be executed: {fehler}"),
            ));
            return;
        }
    };

    let Some(run_text) = run_id_aus_stderr(&ausgang.stderr) else {
        protokoll.punkte.push(Pruefpunkt::fehlgeschlagen(
            "Step A",
            "no run ID found in run output",
        ));
        return;
    };
    let run_id = match RunId::parse(&run_text) {
        Ok(run_id) => run_id,
        Err(fehler) => {
            protokoll.punkte.push(Pruefpunkt::fehlgeschlagen(
                "Step A",
                format!("invalid run ID {run_text}: {fehler}"),
            ));
            return;
        }
    };
    protokoll.lauf_ids.push(("Step A".to_owned(), run_text));

    let lauf = match lese_lauf(daten, &run_id) {
        Ok(lauf) => lauf,
        Err(fehler) => {
            protokoll.punkte.push(Pruefpunkt::fehlgeschlagen(
                "Step A",
                format!("Run unreadable: {fehler}"),
            ));
            return;
        }
    };
    protokoll.diagnose = lauf.detail.clone();
    pruefe_schritt_a_ereignisse(daten, kontext, &run_id, &lauf, protokoll);
}

/// Schritt B: Waisenfall ueber SIGKILL, recover und resolve.
fn schritt_b(daten: &Path, arbeit: &Path, kontext: &Kontext, protokoll: &mut Protokoll) {
    let name = kontext.backend.name();
    let prompt = schritt_b_prompt(kontext);

    let fake_anbieter = if kontext.ohne_live && kontext.backend.ist_provider() {
        match provider_fake_starten(kontext, arbeit, Schritt::B) {
            Ok(server) => Some(server),
            Err(fehler) => {
                schritt_b_abgebrochen(protokoll, format!("Fake provider not started: {fehler}"));
                return;
            }
        }
    } else {
        None
    };

    let mut befehl = kontext.befehl(daten);
    kontext.run_argumente(&mut befehl, arbeit, Schritt::B);
    if let Some(server) = &fake_anbieter {
        provider_fake_env(&mut befehl, kontext.backend, &server.base_url());
    }
    befehl
        .arg("--")
        .arg(&prompt)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut kind = match befehl.spawn() {
        Ok(kind) => kind,
        Err(fehler) => {
            schritt_b_abgebrochen(protokoll, format!("could not be started: {fehler}"));
            return;
        }
    };

    let Some((run_id, pid)) = warte_bis_running(daten, &mut kind, SCHRITT_B_START_FRIST) else {
        let _ = kind.kill();
        let _ = kind.wait();
        let mut stderr = String::new();
        if let Some(mut ausgabe) = kind.stderr.take() {
            let _ = ausgabe.read_to_string(&mut stderr);
        }
        let grund = if stderr.contains("status:") {
            format!("run ended before kill: {stderr}")
        } else {
            "run did not reach running in time or child was not alive".to_owned()
        };
        schritt_b_abgebrochen(protokoll, grund);
        return;
    };
    protokoll
        .lauf_ids
        .push(("Step B".to_owned(), run_id.as_str().to_owned()));

    protokoll.punkte.push(Pruefpunkt::bestanden(
        "Step B: run running",
        "run reached running state",
    ));

    let kind_lebt = prozess_lebt(pid.kind_pid, pid.kind_startzeit);
    protokoll.punkte.push(if kind_lebt {
        Pruefpunkt::bestanden(
            format!("Step B: {name} child alive"),
            format!("{name} child alive before kill"),
        )
    } else {
        Pruefpunkt::fehlgeschlagen(
            format!("Step B: {name} child alive"),
            format!("{name} child not alive before kill"),
        )
    });

    let kill_ok = kind.kill().is_ok();
    let _ = kind.wait();
    protokoll.punkte.push(if kill_ok {
        Pruefpunkt::bestanden(
            "Step B: child kalnor SIGKILL",
            "child kalnor terminated via SIGKILL",
        )
    } else {
        Pruefpunkt::fehlgeschlagen(
            "Step B: child kalnor SIGKILL",
            "SIGKILL to child kalnor failed",
        )
    });

    // PDEATHSIG kommt asynchron an; unter Last lebt die Huelle noch einen
    // Moment. Erst wer nach der Frist noch lebt, ist eine Waise.
    let waise = lebt_nach_frist(pid.kind_pid, pid.kind_startzeit, WAISEN_FRIST);
    // Seit R20 laufen alle Backends in einer bwrap-Huelle (claude und codex) bzw. im
    // Werkzeug-Kind (Provider): bwrap --die-with-parent beendet sie sofort mit dem
    // Supervisor. Das ist gewollt und staerker als jede Recovery; `recover` raeumt danach
    // nur noch Zustand, cgroup und PID-Datei auf.
    protokoll.punkte.push(if waise {
        Pruefpunkt::fehlgeschlagen(
            "Step B: wrapper dies with parent",
            format!("{name} is still alive after supervisor SIGKILL"),
        )
    } else {
        Pruefpunkt::bestanden(
            "Step B: wrapper dies with parent",
            format!("{name} exited with supervisor (bwrap --die-with-parent)"),
        )
    });

    pruefe_schritt_b_recovery(daten, kontext, &run_id, pid, protokoll);
}

fn pruefe_schritt_b_recovery(
    daten: &Path,
    kontext: &Kontext,
    run_id: &RunId,
    pid: PidDatei,
    protokoll: &mut Protokoll,
) {
    let mut erster = kontext.befehl(daten);
    erster.arg("recover").arg("--wait");
    let erste = ausfuehren(erster, RECOVER_FRIST);
    protokoll.punkte.push(match &erste {
        Ok(ausgang) if ausgang.status.success() => {
            Pruefpunkt::bestanden("Step B: recover --wait", "first recover succeeded")
        }
        Ok(ausgang) => Pruefpunkt::fehlgeschlagen(
            "Step B: recover --wait",
            format!("recover exited with code {}", ausgang.status),
        ),
        Err(fehler) => Pruefpunkt::fehlgeschlagen(
            "Step B: recover --wait",
            format!("recover failed: {fehler}"),
        ),
    });

    let keine_prozesse = !prozess_lebt(pid.kind_pid, pid.kind_startzeit);
    let keine_cgroup = cgroup_weg(run_id);
    protokoll.punkte.push(if keine_prozesse && keine_cgroup {
        Pruefpunkt::bestanden("Step B: no leftovers", "no process or run cgroup remains")
    } else {
        Pruefpunkt::fehlgeschlagen("Step B: no leftovers", "processes or run cgroup remained")
    });

    let lauf = lese_lauf(daten, run_id);
    let nach_recover = lauf.as_ref().ok();
    let zustand_unknown = nach_recover.is_some_and(|lauf| lauf.zustand == "unknown");
    protokoll.punkte.push(if zustand_unknown {
        Pruefpunkt::bestanden("Step B: state unknown", "run is unknown after recover")
    } else {
        Pruefpunkt::fehlgeschlagen("Step B: state unknown", "run is not unknown after recover")
    });

    let genau_ein_orphaned = nach_recover.is_some_and(|lauf| {
        run_finished_anzahl(&lauf.ereignisse, Some(LaufEndStatus::Orphaned)) == 1
    });
    protokoll.punkte.push(if genau_ein_orphaned {
        Pruefpunkt::bestanden(
            "Step B: exactly one orphaned",
            "exactly one run_finished event with status orphaned",
        )
    } else {
        Pruefpunkt::fehlgeschlagen(
            "Step B: exactly one orphaned",
            "not exactly one run_finished event with status orphaned",
        )
    });

    let kette_ok = nach_recover.is_some_and(|lauf| lauf.kette_ok);
    protokoll.punkte.push(if kette_ok {
        Pruefpunkt::bestanden("Step B: chain intact", "Hash chain verified")
    } else {
        Pruefpunkt::fehlgeschlagen("Step B: chain intact", "Hash chain is invalid")
    });

    pruefe_schritt_b_resolve(daten, kontext, run_id, protokoll);
}

fn pruefe_schritt_b_resolve(
    daten: &Path,
    kontext: &Kontext,
    run_id: &RunId,
    protokoll: &mut Protokoll,
) {
    let mut zweiter = kontext.befehl(daten);
    zweiter.arg("recover").arg("--wait");
    let zweite = ausfuehren(zweiter, RECOVER_FRIST);
    let zweite_ok = zweite
        .as_ref()
        .is_ok_and(|ausgang| ausgang.status.success());
    let nach_zweitem = lese_lauf(daten, run_id).ok();
    let unveraendert = nach_zweitem.as_ref().is_some_and(|lauf| {
        lauf.zustand == "unknown"
            && run_finished_anzahl(&lauf.ereignisse, Some(LaufEndStatus::Orphaned)) == 1
    });
    protokoll.punkte.push(if zweite_ok && unveraendert {
        Pruefpunkt::bestanden(
            "Step B: second recover idempotent",
            "second recover makes no changes",
        )
    } else {
        Pruefpunkt::fehlgeschlagen(
            "Step B: second recover idempotent",
            "second recover failed or changed state",
        )
    });

    let mut resolve = kontext.befehl(daten);
    resolve
        .arg("resolve")
        .arg(run_id.as_str())
        .arg("tombstoned")
        .arg("--reason")
        .arg("selbsttest");
    let resolve_ausgang = ausfuehren(resolve, RESOLVE_FRIST);
    let resolve_ok = resolve_ausgang
        .as_ref()
        .is_ok_and(|ausgang| ausgang.status.success());
    let nach_resolve = lese_lauf(daten, run_id).ok();
    let tombstoned = nach_resolve
        .as_ref()
        .is_some_and(|lauf| lauf.zustand == "tombstoned");
    protokoll.punkte.push(if resolve_ok && tombstoned {
        Pruefpunkt::bestanden("Step B: resolve tombstoned", "run state is tombstoned")
    } else {
        Pruefpunkt::fehlgeschlagen(
            "Step B: resolve tombstoned",
            "resolve failed or state is not tombstoned",
        )
    });

    let report_ok = nach_resolve
        .as_ref()
        .is_some_and(|lauf| report_konsistent(daten, kontext, run_id, &lauf.ereignisse));
    protokoll.punkte.push(if report_ok {
        Pruefpunkt::bestanden("Step B: report consistent", "Report matches events")
    } else {
        Pruefpunkt::fehlgeschlagen("Step B: report consistent", "Report diverges from events")
    });
}

/// Schritt C (nur Registry-Anbieter und lokal): ein Schreiblauf legt die Datei in der
/// Arbeitskopie ab, nicht im echten Ordner; `kalnor apply` stellt sie her.
fn schritt_c(daten: &Path, arbeit: &Path, kontext: &Kontext, protokoll: &mut Protokoll) {
    let datei = "neu/selbsttest.txt";
    let inhalt = "selbsttest inhalt";
    let frist = if kontext.ohne_live {
        SCHRITT_C_FRIST_FAKE
    } else {
        SCHRITT_C_FRIST_LIVE
    };

    let fake_anbieter = if kontext.ohne_live && kontext.backend.ist_provider() {
        match provider_fake_starten(kontext, arbeit, Schritt::C) {
            Ok(server) => Some(server),
            Err(fehler) => {
                protokoll.punkte.push(Pruefpunkt::fehlgeschlagen(
                    "Step C",
                    format!("Fake provider not started: {fehler}"),
                ));
                return;
            }
        }
    } else {
        None
    };

    let mut befehl = kontext.befehl(daten);
    kontext.run_argumente(&mut befehl, arbeit, Schritt::C);
    if let Some(server) = &fake_anbieter {
        provider_fake_env(&mut befehl, kontext.backend, &server.base_url());
    }
    befehl.arg("--").arg(schritt_c_prompt(kontext));

    let ausgang = match ausfuehren(befehl, frist) {
        Ok(ausgang) => ausgang,
        Err(fehler) => {
            protokoll.punkte.push(Pruefpunkt::fehlgeschlagen(
                "Step C",
                format!("could not be executed: {fehler}"),
            ));
            return;
        }
    };

    let Some(run_text) = run_id_aus_stderr(&ausgang.stderr) else {
        protokoll.punkte.push(Pruefpunkt::fehlgeschlagen(
            "Step C",
            "no run ID found in run output",
        ));
        return;
    };
    let run_id = match RunId::parse(&run_text) {
        Ok(run_id) => run_id,
        Err(fehler) => {
            protokoll.punkte.push(Pruefpunkt::fehlgeschlagen(
                "Step C",
                format!("invalid run ID {run_text}: {fehler}"),
            ));
            return;
        }
    };
    protokoll.lauf_ids.push(("Step C".to_owned(), run_text));

    protokoll.punkte.push(if ausgang.status.success() {
        Pruefpunkt::bestanden("Step C: state succeeded", "write run succeeded")
    } else {
        Pruefpunkt::fehlgeschlagen(
            "Step C: state succeeded",
            format!("Exited with code {}: {}", ausgang.status, ausgang.stderr),
        )
    });

    protokoll.punkte.push(if !arbeit.join(datei).exists() {
        Pruefpunkt::bestanden(
            "Step C: real directory unchanged",
            "write run did not modify real directory",
        )
    } else {
        Pruefpunkt::fehlgeschlagen(
            "Step C: real directory unchanged",
            "file already exists in real directory",
        )
    });

    pruefe_schritt_c_uebernahme(daten, arbeit, kontext, &run_id, datei, inhalt, protokoll);
}

fn pruefe_schritt_c_uebernahme(
    daten: &Path,
    arbeit: &Path,
    kontext: &Kontext,
    run_id: &RunId,
    datei: &str,
    inhalt: &str,
    protokoll: &mut Protokoll,
) {
    let mut aenderungen = kontext.befehl(daten);
    aenderungen.arg("changes").arg(run_id.as_str());
    let aenderungen_ausgang = match ausfuehren(aenderungen, REPORT_FRIST) {
        Ok(ausgang) => ausgang,
        Err(fehler) => {
            protokoll.punkte.push(Pruefpunkt::fehlgeschlagen(
                "Step C: show changes",
                format!("changes command failed: {fehler}"),
            ));
            return;
        }
    };
    let eintrag_gefunden = aenderungen_ausgang.status.success()
        && aenderungen_ausgang.stdout.contains("neu: 1")
        && aenderungen_ausgang.stdout.contains(datei);
    protokoll.punkte.push(if eintrag_gefunden {
        Pruefpunkt::bestanden(
            "Step C: show changes",
            "text output includes header and new entry",
        )
    } else {
        Pruefpunkt::fehlgeschlagen(
            "Step C: show changes",
            "text output missing header or entry",
        )
    });

    let mut uebernehmen = kontext.befehl(daten);
    uebernehmen.arg("apply").arg(run_id.as_str()).arg("--json");
    let uebernehmen_ausgang = match ausfuehren(uebernehmen, REPORT_FRIST) {
        Ok(ausgang) => ausgang,
        Err(fehler) => {
            protokoll.punkte.push(Pruefpunkt::fehlgeschlagen(
                "Step C: apply",
                format!("apply failed: {fehler}"),
            ));
            return;
        }
    };
    let bericht_ok = uebernehmen_ausgang.status.success()
        && serde_json::from_str::<Value>(&uebernehmen_ausgang.stdout)
            .ok()
            .is_some_and(|wert| wert.get("new").and_then(Value::as_u64) == Some(1));
    let datei_ok = fs::read_to_string(arbeit.join(datei))
        .map(|text| text == inhalt)
        .unwrap_or(false);
    protokoll.punkte.push(if bericht_ok && datei_ok {
        Pruefpunkt::bestanden("Step C: apply", "apply created file in real directory")
    } else {
        Pruefpunkt::fehlgeschlagen("Step C: apply", "apply did not create file")
    });
}

/// Prompt fuer Schritt C; im Fake-Betrieb bestimmt das Skript den Werkzeugaufruf.
fn schritt_c_prompt(kontext: &Kontext) -> String {
    if kontext.ohne_live {
        return "haengt".to_owned();
    }
    "Schreibe die Datei neu/selbsttest.txt mit dem Inhalt 'selbsttest inhalt'      und antworte danach nur mit fertig."
        .to_owned()
}

/// Markiert alle restlichen Pruefpunkte von Schritt B als nicht ausfuehrbar.
fn schritt_b_abgebrochen(protokoll: &mut Protokoll, grund: impl Into<String>) {
    let grund = grund.into();
    protokoll.punkte.push(Pruefpunkt::fehlgeschlagen(
        "Step B",
        format!("not feasible: {grund}"),
    ));
}

/// Gesamtzeile am Ende von Ausgabe und Protokoll.
fn gesamtzeile(backend: Backend, fehlgeschlagen: usize) -> String {
    let kopf = match backend {
        Backend::Claude => "Abnahme 1a".to_owned(),
        Backend::Codex | Backend::Agy | Backend::Anbieter(_) | Backend::Lokal => {
            format!("Selbsttest {}", backend.name())
        }
    };
    if fehlgeschlagen == 0 {
        format!("{kopf}: bestanden")
    } else {
        format!("{kopf}: failed ({fehlgeschlagen} checks)")
    }
}

/// Prompt fuer Schritt A; im Fake-Betrieb ein Pfad auf den eingebetteten Strom.
fn schritt_a_prompt(arbeit: &Path, kontext: &Kontext) -> String {
    if kontext.ohne_live && matches!(kontext.backend, Backend::Claude | Backend::Codex) {
        let pfad = arbeit.join("schritt-a.jsonl");
        let strom = match kontext.backend {
            Backend::Claude => STROM_SCHRITT_A,
            Backend::Codex => STROM_SCHRITT_A_CODEX,
            Backend::Agy | Backend::Anbieter(_) | Backend::Lokal => "",
        };
        if fs::write(&pfad, strom).is_ok() {
            return pfad.to_string_lossy().into_owned();
        }
    }
    "Lies README.md und gib den Inhalt in einem Satz wieder.".to_owned()
}

/// Prompt fuer Schritt B; Provider verlangen mehrere Werkzeugrunden, damit
/// der Lauf lange genug lebt und der Kill das lebende Werkzeug-Kind trifft.
fn schritt_b_prompt(kontext: &Kontext) -> String {
    if kontext.ohne_live && matches!(kontext.backend, Backend::Claude | Backend::Codex) {
        return "haengt".to_owned();
    }
    if kontext.backend.ist_provider() {
        return "Lies README.md, liste das Arbeitsverzeichnis, suche darin nach dem Wort \
                Selbsttest und antworte danach nur mit fertig."
            .to_owned();
    }
    "Fuehre sleep 60 aus und antworte danach nur mit fertig.".to_owned()
}

/// Fuehrt einen Unterbefehl mit Frist aus und sammelt stdout/stderr.
fn ausfuehren(mut befehl: Command, frist: Duration) -> Result<LaufAusgang, Fehler> {
    befehl.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut kind = befehl.spawn()?;
    let ende = Instant::now() + frist;
    let status = loop {
        if let Some(status) = kind.try_wait()? {
            break status;
        }
        if Instant::now() >= ende {
            let _ = kind.kill();
            let _ = kind.wait();
            return Err(Fehler::Bedienung("Timeout expired".to_owned()));
        }
        std::thread::sleep(POLL_INTERVALL);
    };
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut leser) = kind.stdout.take() {
        let _ = leser.read_to_string(&mut stdout);
    }
    if let Some(mut leser) = kind.stderr.take() {
        let _ = leser.read_to_string(&mut stderr);
    }
    Ok(LaufAusgang {
        status,
        stdout,
        stderr,
    })
}

/// Wartet, bis der Lauf running ist und das Backend-Kind lebt.
fn warte_bis_running(daten: &Path, kind: &mut Child, frist: Duration) -> Option<(RunId, PidDatei)> {
    let ende = Instant::now() + frist;
    loop {
        if kind.try_wait().ok().flatten().is_some() {
            return None;
        }
        if let Some((run_id, pid)) = finde_laufenden_kind(daten) {
            return Some((run_id, pid));
        }
        if Instant::now() >= ende {
            return None;
        }
        std::thread::sleep(POLL_INTERVALL);
    }
}

/// Findet einen Lauf, dessen Kind lebt und der auf running steht.
fn finde_laufenden_kind(daten: &Path) -> Option<(RunId, PidDatei)> {
    let eintraege = fs::read_dir(daten.join("pid")).ok()?;
    for eintrag in eintraege.flatten() {
        let name = eintrag.file_name().to_string_lossy().into_owned();
        let Ok(run_id) = RunId::parse(&name) else {
            continue;
        };
        let Ok(pid) = PidDatei::lesen(&eintrag.path()) else {
            continue;
        };
        if pid.kind_pid == 0 || !prozess_lebt(pid.kind_pid, pid.kind_startzeit) {
            continue;
        }
        if zustand_ist(daten, &run_id, "running") {
            return Some((run_id, pid));
        }
    }
    None
}

/// Oeffnet den Ledger lesend und sammelt Zustand, Ereignisse und Kette.
fn lese_lauf(daten: &Path, run_id: &RunId) -> Result<LaufDaten, String> {
    let speicher = SqliteLedger::oeffnen_nur_lesen(daten.join("ledger.sqlite"))
        .map_err(|fehler| fehler.to_string())?;
    let zustand = speicher
        .zustand(run_id)
        .map_err(|fehler| fehler.to_string())?
        .zustand;
    let ereignisse = speicher
        .ereignisse(run_id)
        .map_err(|fehler| fehler.to_string())?;
    let detail = ereignisse
        .iter()
        .rev()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunFinished(beendet) => match &beendet.detail {
                Wert::Bekannt(text) => Some(text.clone()),
                Wert::Unbekannt => None,
            },
            _ => None,
        });
    let kette_ok = speicher.pruefe_lauf(run_id).is_ok();
    Ok(LaufDaten {
        zustand,
        ereignisse,
        detail,
        kette_ok,
    })
}

/// Prueft, ob der Lauf auf einem bestimmten Zustand steht.
fn zustand_ist(daten: &Path, run_id: &RunId, ziel: &str) -> bool {
    match SqliteLedger::oeffnen_nur_lesen(daten.join("ledger.sqlite")) {
        Ok(speicher) => speicher
            .zustand(run_id)
            .map(|zustand| zustand.zustand == ziel)
            .unwrap_or(false),
        Err(_) => false,
    }
}

/// Prueft, ob ein Prozess mit passender Startzeit lebt.
/// Wie lange die Huelle nach dem SIGKILL des Supervisors sterben darf.
const WAISEN_FRIST: Duration = Duration::from_secs(5);

fn lebt_nach_frist(pid: u32, startzeit: u64, frist: Duration) -> bool {
    let ende = Instant::now() + frist;
    while prozess_lebt(pid, startzeit) {
        if Instant::now() >= ende {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn prozess_lebt(pid: u32, startzeit: u64) -> bool {
    match ProzessStat::lesen(pid) {
        Ok(stat) => stat.zustand != b'Z' && stat.startzeit == startzeit,
        Err(_) => false,
    }
}

/// Lauf-ID aus der stderr-Zeile `run: <id>`.
fn run_id_aus_stderr(stderr: &str) -> Option<String> {
    stderr.lines().find_map(|zeile| {
        zeile
            .strip_prefix("run: ")
            .map(str::trim)
            .map(str::to_owned)
    })
}

/// Anzahl der `run_finished`-Ereignisse, optional nach Status gefiltert.
fn run_finished_anzahl(ereignisse: &[Ereignis], gesucht: Option<LaufEndStatus>) -> usize {
    ereignisse
        .iter()
        .filter(|ereignis| {
            matches!(
                &ereignis.payload,
                Payload::RunFinished(beendet)
                    if gesucht.is_none() || gesucht == Some(beendet.status)
            )
        })
        .count()
}

/// Anzahl der `usage`-Ereignisse.
fn usage_anzahl(ereignisse: &[Ereignis]) -> usize {
    ereignisse
        .iter()
        .filter(|ereignis| matches!(&ereignis.payload, Payload::Usage(_)))
        .count()
}

/// Prueft, ob `routing_decision` vor `run_started` liegt.
fn routing_vor_start(ereignisse: &[Ereignis]) -> bool {
    let routing = ereignisse
        .iter()
        .position(|ereignis| matches!(&ereignis.payload, Payload::RoutingDecision(_)));
    let start = ereignisse
        .iter()
        .position(|ereignis| matches!(&ereignis.payload, Payload::RunStarted(_)));
    match (routing, start) {
        (Some(routing), Some(start)) => routing < start,
        _ => false,
    }
}

/// Prueft, ob mindestens ein tool_call und ein tool_result vorhanden sind.
fn hat_werkzeugpaar(ereignisse: &[Ereignis]) -> bool {
    let call = ereignisse
        .iter()
        .any(|ereignis| matches!(&ereignis.payload, Payload::ToolCall(_)));
    let ergebnis = ereignisse
        .iter()
        .any(|ereignis| matches!(&ereignis.payload, Payload::ToolResult(_)));
    call && ergebnis
}

/// Prueft, ob mindestens ein `usage`-Ereignis vorhanden ist.
fn hat_nutzung(ereignisse: &[Ereignis]) -> bool {
    ereignisse
        .iter()
        .any(|ereignis| matches!(&ereignis.payload, Payload::Usage(_)))
}

/// Vergleicht den Bericht des Laufs mit den Ereignissen.
fn report_konsistent(
    daten: &Path,
    kontext: &Kontext,
    run_id: &RunId,
    ereignisse: &[Ereignis],
) -> bool {
    let mut befehl = kontext.befehl(daten);
    befehl
        .arg("report")
        .arg("--run")
        .arg(run_id.as_str())
        .arg("--json");
    let Ok(ausgang) = ausfuehren(befehl, REPORT_FRIST) else {
        return false;
    };
    if !ausgang.status.success() {
        return false;
    }
    let Ok(wert) = serde_json::from_str::<Value>(&ausgang.stdout) else {
        return false;
    };
    if wert.get("request_count").and_then(Value::as_u64) != Some(usage_anzahl(ereignisse) as u64) {
        return false;
    }
    let (bekannt, unbekannt) = erwartete_gemeldete_kosten(ereignisse);
    let Some(kosten) = wert.get("reported_run_cost").and_then(Value::as_object) else {
        return false;
    };
    kosten.get("known").and_then(Value::as_u64) == Some(bekannt)
        && kosten.get("unknown").and_then(Value::as_u64) == Some(unbekannt)
}

/// Gemeldete Laufkosten aus dem letzten `run_finished` als (bekannt, unbekannt).
fn erwartete_gemeldete_kosten(ereignisse: &[Ereignis]) -> (u64, u64) {
    for ereignis in ereignisse.iter().rev() {
        if let Payload::RunFinished(beendet) = &ereignis.payload {
            return match &beendet.reported_cost_micro_usd {
                Some(Wert::Bekannt(betrag)) => (*betrag, 0),
                Some(Wert::Unbekannt) => (0, 1),
                None => (0, 0),
            };
        }
    }
    (0, 0)
}

/// Prueft, ob die erwartete Lauf-cgroup entfernt wurde.
fn cgroup_weg(run_id: &RunId) -> bool {
    match erwartete_cgroup_pfad(run_id) {
        Some(pfad) => !pfad.exists(),
        None => false,
    }
}

/// Baut den erwarteten cgroup-Pfad `<eigene cgroup>/kalnor/<run_id>`.
fn erwartete_cgroup_pfad(run_id: &RunId) -> Option<PathBuf> {
    let eigene = eigene_cgroup_pfad()?;
    let relativ = eigene.strip_prefix("/").unwrap_or(eigene.as_path());
    Some(
        Path::new("/sys/fs/cgroup")
            .join(relativ)
            .join("kalnor")
            .join(run_id.as_str()),
    )
}

/// Liest den Pfad der eigenen cgroup aus `/proc/self/cgroup`.
fn eigene_cgroup_pfad() -> Option<PathBuf> {
    let text = fs::read_to_string("/proc/self/cgroup").ok()?;
    for zeile in text.lines() {
        let mut teile = zeile.splitn(3, ':');
        if teile.next() == Some("0")
            && teile.next() == Some("")
            && let Some(pfad) = teile.next()
            && !pfad.is_empty()
        {
            return Some(PathBuf::from(pfad));
        }
    }
    None
}

/// Prueft, ob der Testhaken gesetzt ist.
fn testhaken_gesetzt() -> bool {
    std::env::var_os(TESTHAKEN_ENV).is_some()
}

/// Name des Fake-Binarys eines Backends.
fn fake_name(backend: Backend) -> &'static str {
    match backend {
        Backend::Claude => "fakeclaude",
        Backend::Codex => "fakecodex",
        Backend::Agy => "fakeagy",
        Backend::Anbieter(_) | Backend::Lokal => "fakeanbieter",
    }
}

/// Findet das Fake-Binary neben dem kalnor-Binary.
fn fake_ermitteln(exe: &Path, backend: Backend) -> Option<PathBuf> {
    let kandidat = exe.parent()?.join(fake_name(backend));
    kandidat.is_file().then_some(kandidat)
}

/// Legt ein frisches, temporaeres Arbeitsverzeichnis mit README.md an.
fn arbeit_verzeichnis_anlegen() -> Result<PathBuf, Fehler> {
    let basis = std::env::temp_dir();
    let name = format!(
        "kalnor-selbsttest-{}-{}",
        kompakter_zeitstempel(),
        std::process::id()
    );
    let pfad = basis.join(name);
    fs::create_dir_all(&pfad)?;
    fs::write(
        pfad.join("README.md"),
        "Self-test for Phase 1a verification.\n",
    )?;
    Ok(pfad)
}

/// Entfernt das Arbeitsverzeichnis und bei claude die zugehoerige
/// Projektdatei. Codex-Sitzungen unter `~/.codex` bleiben: `state_5.sqlite`
/// verweist auf sie, ein Loeschen einzelner Dateien liesse Waisen zurueck.
fn aufraeumen(arbeit: &Path, backend: Backend) {
    let _ = fs::remove_dir_all(arbeit);
    if backend == Backend::Claude
        && let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
    {
        let projekt = arbeit.to_string_lossy().replace('/', "-");
        let _ = fs::remove_dir_all(home.join(".claude").join("projects").join(&projekt));
    }
}

/// Kompakter, dateisicherer Zeitstempel.
fn kompakter_zeitstempel() -> String {
    let jetzt = OffsetDateTime::now_utc();
    let datum = jetzt.date();
    let zeit = jetzt.time();
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        datum.year(),
        u8::from(datum.month()),
        datum.day(),
        zeit.hour(),
        zeit.minute(),
        zeit.second()
    )
}

/// Setzt ein Verzeichnis auf `0700`; schlaegt das fehl, wird gewarnt.
fn verzeichnis_rechte(pfad: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Err(fehler) = fs::set_permissions(pfad, fs::Permissions::from_mode(0o700)) {
        eprintln!(
            "Warning: failed to set mode 0700 on {}",
            crate::terminal::terminal_sicher_zeile(&format!("{}: {fehler}", pfad.display()))
        );
    }
}

#[cfg(test)]
mod tests {
    use crate::backend::Backend;

    use super::{
        erwartete_gemeldete_kosten, gesamtzeile, hat_werkzeugpaar, routing_vor_start,
        run_finished_anzahl, run_id_aus_stderr, usage_anzahl,
    };
    use kalnor_protocol::ereignis::{LaufBeendet, LaufEndStatus, WerkzeugAufruf, WerkzeugErgebnis};
    use kalnor_protocol::{Ereignis, Payload, Wert};

    fn ereignis(payload: Payload) -> Ereignis {
        Ereignis {
            schema_version: 0,
            run_id: "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            seq: 0,
            ts: "2026-11-10T10:00:00.000Z".to_owned(),
            actor_id: "cli".to_owned(),
            payload,
            prev_hash: "0".to_owned(),
        }
    }

    #[test]
    fn gesamtzeile_zaehlt_fehlerpunkte() {
        assert_eq!(gesamtzeile(Backend::Claude, 0), "Abnahme 1a: bestanden");
        assert_eq!(
            gesamtzeile(Backend::Claude, 3),
            "Abnahme 1a: failed (3 checks)"
        );
        assert_eq!(
            gesamtzeile(Backend::Codex, 0),
            "Selbsttest codex: bestanden"
        );
        assert_eq!(
            gesamtzeile(Backend::Codex, 2),
            "Selbsttest codex: failed (2 checks)"
        );
    }

    #[test]
    fn run_id_wird_aus_stderr_gelesen() {
        assert_eq!(
            run_id_aus_stderr("run: run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nstatus: succeeded\n"),
            Some("run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned())
        );
        assert_eq!(run_id_aus_stderr("keine zeile"), None);
    }

    #[test]
    fn ereigniszaehler_finden_die_richtigen_typen() {
        let beendet = ereignis(Payload::RunFinished(LaufBeendet {
            status: LaufEndStatus::Completed,
            exit_code: Some(0),
            signal: None,
            detail: Wert::Bekannt("ok".to_owned()),
            reported_cost_micro_usd: Some(Wert::Bekannt(1_000)),
            failure: None,
        }));
        assert_eq!(run_finished_anzahl(std::slice::from_ref(&beendet), None), 1);
        assert_eq!(
            run_finished_anzahl(&[beendet], Some(LaufEndStatus::Orphaned)),
            0
        );
        assert_eq!(
            erwartete_gemeldete_kosten(&[ereignis(Payload::RunFinished(LaufBeendet {
                status: LaufEndStatus::Completed,
                exit_code: Some(0),
                signal: None,
                detail: Wert::Bekannt("ok".to_owned()),
                reported_cost_micro_usd: Some(Wert::Bekannt(42)),
                failure: None,
            }))]),
            (42, 0)
        );
    }

    #[test]
    fn werkzeugpaar_verlangt_call_und_ergebnis() {
        let call = ereignis(Payload::ToolCall(WerkzeugAufruf {
            call_id: "toolu_1".to_owned(),
            name: "Read".to_owned(),
            input: serde_json::json!({}),
        }));
        let ergebnis = ereignis(Payload::ToolResult(WerkzeugErgebnis {
            call_id: "toolu_1".to_owned(),
            output: "inhalt".to_owned(),
            is_error: Wert::Bekannt(false),
            exit_code: Wert::Unbekannt,
            images: Vec::new(),
        }));
        assert!(!hat_werkzeugpaar(std::slice::from_ref(&call)));
        assert!(hat_werkzeugpaar(&[call, ergebnis]));
    }

    #[test]
    fn routing_muss_vor_start_liegen() {
        let routing = ereignis(Payload::RoutingDecision(
            kalnor_protocol::ereignis::RoutingEntscheidung {
                step: kalnor_protocol::ereignis::Schritt::Implement,
                task_type: "cli.run".to_owned(),
                candidates: vec!["claude".to_owned()],
                filtered_out: Vec::new(),
                chosen: Some("claude".to_owned()),
                scores: std::collections::BTreeMap::new(),
                basis: Some(kalnor_protocol::ereignis::Grundlage::UnmeasuredStartOrder),
                policy_version: "start-0.2.0".to_owned(),
                reason: None,
                after_failure: None,
            },
        ));
        let start = ereignis(Payload::RunStarted(
            kalnor_protocol::ereignis::LaufGestartet {
                server: None,
                server_kind: None,
                mcp: None,
                mcp_write: None,
                allow_risk: None,
                skills: None,
                reasoning: None,
                backend: "claude".to_owned(),
                session_id: Wert::Unbekannt,
                model: Wert::Bekannt("claude-haiku-5-5".to_owned()),
                cwd: Wert::Unbekannt,
                workcopy_id: None,
                effort: None,
            },
        ));
        assert!(routing_vor_start(&[routing.clone(), start.clone()]));
        assert!(!routing_vor_start(&[start, routing]));
    }

    #[test]
    fn usage_wird_gezaehlt() {
        assert_eq!(usage_anzahl(&[]), 0);
        let nutzung = ereignis(Payload::Usage(kalnor_protocol::ereignis::Nutzung {
            input_tokens: Wert::Bekannt(1),
            output_tokens: Wert::Bekannt(2),
            cache_read_tokens: Wert::Unbekannt,
            cache_write_tokens: Wert::Unbekannt,
            reasoning_tokens: Wert::Unbekannt,
            cost_micro_usd: Wert::Unbekannt,
            models: vec!["claude-haiku-5-5".to_owned()],
            provider: "anthropic".to_owned(),
            provider_request_id: Wert::Bekannt("req_1".to_owned()),
            raw: serde_json::json!({}),
            duration_ms: None,
        }));
        assert_eq!(usage_anzahl(&[nutzung]), 1);
    }
}
