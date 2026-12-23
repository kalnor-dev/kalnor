#![cfg(target_os = "linux")]

//! Integrationstests fuer den Provider-Pfad ueber einen echten HTTP-Server.
//!
//! Der Fake-Anbieter (`fakeanbieter`) lauscht auf `127.0.0.1:0`, spielt ein
//! JSONL-Skript mit Antworten ab und protokolliert jede Anfrage. Diese Tests
//! laufen ausserhalb der Codex-Sandbox (Kindprozesse, bwrap, cgroups); in der
//! Sandbox werden sie nur kompiliert (`cargo test --no-run`).

mod gemeinsam;

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use kalnor_ledger::SqliteLedger;
use kalnor_protokoll::ereignis::{LaufEndStatus, Payload};
use kalnor_protokoll::{Ereignis, RunId, Wert, ZugriffArt};
use serde_json::{Value, json};

const FRIST: Duration = Duration::from_secs(60);
const BWRAP: &str = "/usr/bin/bwrap";

fn kalnor_bin() -> PathBuf {
    gemeinsam::kalnor_pfad()
}

fn fakeanbieter_bin() -> PathBuf {
    gemeinsam::hilfsbinary("fakeanbieter")
}

fn bwrap_vorhanden() -> bool {
    Path::new(BWRAP).is_file()
}

fn neues_verzeichnis() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let daten = verzeichnis.path().join("daten");
    let cwd = verzeichnis.path().join("cwd");
    fs::create_dir_all(&cwd).expect("cwd anlegen");
    fs::write(cwd.join("README.md"), "Selbsttest README\n").expect("README");
    (verzeichnis, daten, cwd)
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

fn fakeanbieter_starten(skript: &Path, anfragen: &Path) -> FakeAnbieter {
    let port_datei = skript.with_extension("port");
    let mut kind = Command::new(fakeanbieter_bin())
        .arg(skript)
        .arg(anfragen)
        .arg(&port_datei)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("fakeanbieter starten");
    let port = warte_auf_port(&port_datei, &mut kind);
    FakeAnbieter { kind, port }
}

fn warte_auf_port(port_datei: &Path, kind: &mut Child) -> u16 {
    let ende = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = fs::read_to_string(port_datei)
            && let Ok(port) = text.trim().parse::<u16>()
        {
            return port;
        }
        if let Some(status) = kind.try_wait().expect("try_wait") {
            let mut stderr = String::new();
            if let Some(mut ausgabe) = kind.stderr.take() {
                let _ = ausgabe.read_to_string(&mut stderr);
            }
            panic!("fakeanbieter endete vor Port-Freigabe ({status}): {stderr}");
        }
        assert!(Instant::now() < ende, "fakeanbieter lieferte keinen Port");
        thread::sleep(Duration::from_millis(20));
    }
}

fn provider_befehl_basis(
    daten: &Path,
    cwd: &Path,
    backend: &str,
    schluessel_variable: &str,
    schluessel: &str,
    base_url: &str,
) -> Command {
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .env("KALNOR_DATA", daten)
        .env("KALNOR_PROVIDER_BASE_URL", base_url)
        .env(schluessel_variable, schluessel)
        .arg("run")
        .arg("--cwd")
        .arg(cwd)
        .arg("--backend")
        .arg(backend)
        .arg("--class")
        .arg("external");
    befehl
}

fn provider_befehl(
    daten: &Path,
    cwd: &Path,
    backend: &str,
    schluessel_variable: &str,
    schluessel: &str,
    base_url: &str,
    prompt: &str,
) -> Command {
    let mut befehl = provider_befehl_basis(
        daten,
        cwd,
        backend,
        schluessel_variable,
        schluessel,
        base_url,
    );
    befehl.arg("--").arg(prompt);
    befehl
}

#[allow(clippy::too_many_arguments)]
fn provider_befehl_mit(
    daten: &Path,
    cwd: &Path,
    backend: &str,
    schluessel_variable: &str,
    schluessel: &str,
    base_url: &str,
    prompt: &str,
    zusatz: &[&str],
) -> Command {
    let mut befehl = provider_befehl_basis(
        daten,
        cwd,
        backend,
        schluessel_variable,
        schluessel,
        base_url,
    );
    for argument in zusatz {
        befehl.arg(argument);
    }
    befehl.arg("--").arg(prompt);
    befehl
}

fn ausfuehren_mit_frist(mut befehl: Command, frist: Duration) -> Output {
    befehl.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut kind = befehl.spawn().expect("kalnor starten");
    let ende = Instant::now() + frist;
    let status = loop {
        if let Some(status) = kind.try_wait().expect("try_wait") {
            break status;
        }
        assert!(Instant::now() < ende, "kalnor ueberschritt die Frist");
        thread::sleep(Duration::from_millis(20));
    };
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut ausgabe) = kind.stdout.take() {
        let _ = ausgabe.read_to_string(&mut stdout);
    }
    if let Some(mut ausgabe) = kind.stderr.take() {
        let _ = ausgabe.read_to_string(&mut stderr);
    }
    Output {
        status,
        stdout: stdout.into_bytes(),
        stderr: stderr.into_bytes(),
    }
}

/// Startet `kalnor run`, liest die erste `run:`-Zeile aus stderr und gibt
/// das Kind samt RunId zurueck. Der Rest von stderr wird von einem Faden
/// gesammelt, damit der Aufrufer das Kind spaeter beobachten kann.
#[allow(clippy::zombie_processes)]
fn starte_run_mit_stderr(mut befehl: Command) -> (Child, RunId, std::thread::JoinHandle<String>) {
    befehl.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut kind = befehl.spawn().expect("kalnor starten");
    let stderr = kind.stderr.take().expect("stderr");
    let mut leser = BufReader::new(stderr);
    let mut zeile = String::new();
    loop {
        zeile.clear();
        let gelesen = leser
            .read_line(&mut zeile)
            .expect("stderr der ersten run-Zeile lesen");
        if gelesen == 0 {
            panic!("kalnor endete vor der ersten run:-Zeile");
        }
        if let Some(rest) = zeile.trim().strip_prefix("run: ") {
            let run_id = RunId::parse(rest.trim()).expect("RunId parsen");
            let faden = thread::spawn(move || {
                let mut rest = String::new();
                let _ = leser.read_to_string(&mut rest);
                rest
            });
            return (kind, run_id, faden);
        }
    }
}

fn run_id_aus_stderr(stderr: &str) -> RunId {
    let text = stderr
        .lines()
        .find_map(|zeile| zeile.strip_prefix("run: "))
        .map(str::trim)
        .expect("run: Zeile fehlt in stderr");
    RunId::parse(text).expect("RunId parsen")
}

fn ledger(daten: &Path) -> SqliteLedger {
    SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("Ledger oeffnen")
}

fn ereignisse(daten: &Path, run_id: &RunId) -> Vec<Ereignis> {
    // Gespeicherte (geschwaerzte) Sicht; `ereignisse()` liefert den Rohtext.
    ledger(daten)
        .ereignisse_gefiltert(run_id)
        .expect("Ereignisse lesen")
}

fn ereignisse_text(ereignisse: &[Ereignis]) -> String {
    ereignisse
        .iter()
        .map(|ereignis| serde_json::to_string(ereignis).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
}

fn rohstrom_text(daten: &Path, run_id: &RunId) -> String {
    let pfad = daten.join("roh").join(format!("{run_id}.provider.zst"));
    let datei = fs::File::open(pfad).expect("Rohstrom oeffnen");
    String::from_utf8_lossy(&zstd::decode_all(datei).expect("Rohstrom dekomprimieren")).into_owned()
}

fn anfragen_lesen(pfad: &Path) -> Vec<Value> {
    let text = fs::read_to_string(pfad).expect("Anfragen lesen");
    text.lines()
        .map(|zeile| serde_json::from_str(zeile).expect("Anfrage als JSON"))
        .collect()
}

fn report_json(daten: &Path, run_id: &RunId) -> Value {
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .env("KALNOR_DATA", daten)
        .arg("report")
        .arg("--run")
        .arg(run_id.as_str())
        .arg("--json");
    let ausgang = ausfuehren_mit_frist(befehl, Duration::from_secs(30));
    assert!(ausgang.status.success(), "report scheiterte");
    serde_json::from_slice(&ausgang.stdout).expect("report JSON")
}

fn schreibe_skript(pfad: &Path, zeilen: &[Value]) {
    let mut text = String::new();
    for zeile in zeilen {
        text.push_str(&serde_json::to_string(zeile).expect("Skriptzeile"));
        text.push('\n');
    }
    fs::write(pfad, text).expect("Skript schreiben");
}

fn script_eintrag(status: u16, body: Value) -> Value {
    json!({"status": status, "body": body})
}

fn script_eintrag_retry(status: u16, body: Value, retry_after: u64) -> Value {
    json!({"status": status, "body": body, "retry_after": retry_after})
}

fn deepseek_usage() -> Value {
    json!({
        "prompt_tokens": 1000,
        "prompt_cache_hit_tokens": 400,
        "prompt_cache_miss_tokens": 600,
        "completion_tokens": 200,
        "completion_tokens_details": {"reasoning_tokens": 50}
    })
}

fn kimi_usage() -> Value {
    json!({
        "prompt_tokens": 1000,
        "prompt_tokens_details": {"cached_tokens": 400, "cache_write_tokens": 100},
        "completion_tokens": 200,
        "completion_tokens_details": {"reasoning_tokens": 50}
    })
}

fn lokal_usage() -> Value {
    json!({
        "prompt_tokens": 1000,
        "prompt_tokens_details": {"cached_tokens": 0},
        "completion_tokens": 200,
        "total_tokens": 1200
    })
}

fn antwort_body(id: &str, modell: &str, message: Value, usage: Value) -> Value {
    json!({"id": id, "model": modell, "choices": [{"message": message}], "usage": usage})
}

fn tool_call_eintrag(id: &str, name: &str, argumente: Value) -> Value {
    json!({
        "id": id,
        "type": "function",
        "function": {"name": name, "arguments": serde_json::to_string(&argumente).expect("Argumente")}
    })
}

fn tool_call_message(id: &str, name: &str, argumente: Value) -> Value {
    json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [tool_call_eintrag(id, name, argumente)]
    })
}

fn tool_calls_message(aufrufe: Vec<Value>) -> Value {
    json!({"role": "assistant", "content": null, "tool_calls": aufrufe})
}

fn nachricht_mit_rolle<'a>(anfrage: &'a Value, rolle: &str) -> &'a Value {
    anfrage["body"]["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|nachricht| nachricht["role"] == rolle)
        .unwrap_or_else(|| panic!("Rolle {rolle} fehlt"))
}

fn tool_ergebnisse(ereignisse: &[Ereignis]) -> Vec<&kalnor_protokoll::ereignis::WerkzeugErgebnis> {
    ereignisse
        .iter()
        .filter_map(|ereignis| match &ereignis.payload {
            Payload::ToolResult(ergebnis) => Some(ergebnis),
            _ => None,
        })
        .collect()
}

fn run_finished(ereignisse: &[Ereignis]) -> &kalnor_protokoll::ereignis::LaufBeendet {
    ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunFinished(beendet) => Some(beendet),
            _ => None,
        })
        .expect("run_finished fehlt")
}

fn usage_anzahl(ereignisse: &[Ereignis]) -> usize {
    ereignisse
        .iter()
        .filter(|ereignis| matches!(&ereignis.payload, Payload::Usage(_)))
        .count()
}

fn run_started(ereignisse: &[Ereignis]) -> &kalnor_protokoll::ereignis::LaufGestartet {
    ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunStarted(gestartet) => Some(gestartet),
            _ => None,
        })
        .expect("run_started fehlt")
}

fn session_id_aus(ereignisse: &[Ereignis]) -> String {
    match &run_started(ereignisse).session_id {
        Wert::Bekannt(session) => session.clone(),
        Wert::Unbekannt => panic!("session_id ist unbekannt"),
    }
}

fn task_submitted_eltern(ereignisse: &[Ereignis]) -> Option<String> {
    ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::TaskSubmitted(auftrag) => Some(auftrag.parent_run_id.clone()),
            _ => None,
        })
        .expect("task_submitted fehlt")
}

fn task_submitted_access(ereignisse: &[Ereignis]) -> Option<ZugriffArt> {
    ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::TaskSubmitted(auftrag) => auftrag.access,
            _ => None,
        })
}

fn nutzungen(ereignisse: &[Ereignis]) -> Vec<&kalnor_protokoll::ereignis::Nutzung> {
    ereignisse
        .iter()
        .filter_map(|ereignis| match &ereignis.payload {
            Payload::Usage(nutzung) => Some(nutzung),
            _ => None,
        })
        .collect()
}

fn angebotene_werkzeuge(anfrage: &Value) -> Vec<String> {
    anfrage["body"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|werkzeug| werkzeug["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

fn nachrichten_mit_inhalt<'a>(anfrage: &'a Value, rolle: &str, inhalt: &str) -> Vec<&'a Value> {
    anfrage["body"]["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter(|nachricht| {
            nachricht["role"] == rolle
                && nachricht["content"]
                    .as_str()
                    .is_some_and(|text| text.contains(inhalt))
        })
        .collect()
}

fn kein_schluessel(
    schluessel: &str,
    ereignisse: &[Ereignis],
    rohstrom: &str,
    stdout: &str,
    stderr: &str,
    anfragen: &[Value],
) -> bool {
    let anfragen_text = anfragen
        .iter()
        .map(|anfrage| serde_json::to_string(anfrage).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    !ereignisse_text(ereignisse).contains(schluessel)
        && !rohstrom.contains(schluessel)
        && !stdout.contains(schluessel)
        && !stderr.contains(schluessel)
        && !anfragen_text.contains(schluessel)
}

#[test]
fn geheimnisse_aus_werkzeug_und_modelltext_landen_nicht_im_ledger() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let env_wert = "testschluessel-geheimfilter-e2e";
    let muster = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
    fs::write(
        cwd.join("notiz.txt"),
        format!("ANTHROPIC={muster}\nEIGENER={env_wert}\n"),
    )
    .expect("Notiz");
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[
            script_eintrag(
                200,
                antwort_body(
                    "resp_1",
                    "deepseek-flash",
                    tool_call_message("call_1", "read_file", json!({"path": "notiz.txt"})),
                    deepseek_usage(),
                ),
            ),
            script_eintrag(
                200,
                antwort_body(
                    "resp_2",
                    "deepseek-flash",
                    json!({"role": "assistant", "content": format!("Gefunden: {muster}")}),
                    deepseek_usage(),
                ),
            ),
        ],
    );
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            env_wert,
            &server.base_url(),
            "Lies notiz.txt.",
        ),
        FRIST,
    );
    drop(server);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    // Die Ausgabe von `kalnor run` kommt aus dem Rohtext, nicht aus der Ablage.
    assert!(
        String::from_utf8_lossy(&ausgang.stdout).contains(&muster),
        "stdout: {}",
        String::from_utf8_lossy(&ausgang.stdout)
    );
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let ledger_text = ereignisse_text(&ereignisse);
    let rohstrom = rohstrom_text(&daten, &run_id);
    for text in [&ledger_text, &rohstrom] {
        assert!(!text.contains("aB3xQ9zT"), "Muster im Persistenten: {text}");
        assert!(!text.contains(env_wert), "Umgebungswert im Persistenten");
    }
    // Anzeigen (`kalnor events`) zeigen die geschwaerzte Sicht.
    let events = gemeinsam::kalnor_befehl()
        .env("KALNOR_DATA", &daten)
        .args(["events", run_id.as_str(), "--json"])
        .output()
        .expect("events");
    let events_text = String::from_utf8_lossy(&events.stdout).into_owned();
    assert!(events_text.contains("[geschwärzt:"), "{events_text}");
    assert!(!events_text.contains("aB3xQ9zT") && !events_text.contains(env_wert));
    assert!(ledger_text.contains("[geschwärzt:anthropic-schluessel]"));
    assert!(ledger_text.contains("[geschwärzt:DEEPSEEK_API_KEY]"));
    // Das Modell sieht das Werkzeugergebnis unveraendert.
    let anfragen = anfragen_lesen(&anfragen_pfad);
    let tool = nachricht_mit_rolle(&anfragen[1], "tool").to_string();
    assert!(tool.contains(&muster) && tool.contains(env_wert), "{tool}");
    // Modell-Historie der Session bleibt unveraendert.
    let sitzung = fs::read_dir(daten.join("sessions"))
        .expect("sessions")
        .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
        .collect::<String>();
    assert!(sitzung.contains(&muster));
}

fn lauf_mit_env_lesen(frei: bool) -> (String, bool) {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    fs::write(
        cwd.join(".env"),
        "PROJEKT_API_KEY=geheimer-projektinhalt-42\n",
    )
    .expect(".env");
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[
            script_eintrag(
                200,
                antwort_body(
                    "resp_1",
                    "deepseek-flash",
                    tool_call_message("call_1", "read_file", json!({"path": ".env"})),
                    deepseek_usage(),
                ),
            ),
            script_eintrag(
                200,
                antwort_body(
                    "resp_2",
                    "deepseek-flash",
                    json!({"role": "assistant", "content": "fertig"}),
                    deepseek_usage(),
                ),
            ),
        ],
    );
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let zusatz: &[&str] = if frei { &["--allow-secret-files"] } else { &[] };
    let ausgang = ausfuehren_mit_frist(
        provider_befehl_mit(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-env-lesen-e2e",
            &server.base_url(),
            "Lies .env.",
            zusatz,
        ),
        FRIST,
    );
    drop(server);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let ergebnis = &tool_ergebnisse(&ereignisse)[0];
    let anfragen = anfragen_lesen(&anfragen_pfad);
    let an_modell = nachricht_mit_rolle(&anfragen[1], "tool").to_string();
    assert!(
        !ereignisse_text(&ereignisse).contains("geheimer-projektinhalt-42"),
        "nie im Ledger"
    );
    (an_modell, ergebnis.is_error == Wert::Bekannt(true))
}

#[test]
fn env_datei_ist_fuer_read_file_gesperrt_und_mit_flag_frei() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (an_modell, fehler) = lauf_mit_env_lesen(false);
    assert!(fehler, "{an_modell}");
    assert!(
        an_modell.contains("gesperrt (Geheimnisdatei)"),
        "{an_modell}"
    );
    assert!(
        !an_modell.contains("geheimer-projektinhalt-42"),
        "{an_modell}"
    );
    let (an_modell, fehler) = lauf_mit_env_lesen(true);
    assert!(!fehler, "{an_modell}");
    assert!(
        an_modell.contains("geheimer-projektinhalt-42"),
        "{an_modell}"
    );
}

#[test]
fn deepseek_werkzeugrunde_ueber_http_ist_vollstaendig() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let schluessel = "testschluessel-deepseek-e2e";
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    let mut nachricht_tool = tool_call_message("call_1", "read_file", json!({"path": "README.md"}));
    nachricht_tool["reasoning_content"] = json!("denke-1");
    schreibe_skript(
        &skript,
        &[
            script_eintrag(
                200,
                antwort_body(
                    "resp_1",
                    "deepseek-flash",
                    nachricht_tool.clone(),
                    deepseek_usage(),
                ),
            ),
            script_eintrag(
                200,
                antwort_body(
                    "resp_2",
                    "deepseek-flash",
                    json!({"role": "assistant", "content": "fertig"}),
                    deepseek_usage(),
                ),
            ),
        ],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            schluessel,
            &server.base_url(),
            "Lies README.md und antworte knapp.",
        ),
        FRIST,
    );
    drop(server);

    let stdout = String::from_utf8_lossy(&ausgang.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    assert!(stderr.contains("status: succeeded"), "stderr: {stderr}");
    assert!(stdout.contains("fertig"), "stdout: {stdout}");

    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let beendet = run_finished(&ereignisse);
    assert_eq!(beendet.status, LaufEndStatus::Completed);

    let gestartet = run_started(&ereignisse);
    assert_eq!(gestartet.backend, "deepseek");
    assert_eq!(gestartet.model, Wert::Bekannt("deepseek-flash".to_owned()));
    assert_eq!(usage_anzahl(&ereignisse), 2);
    assert!(
        ereignisse
            .iter()
            .any(|ereignis| matches!(&ereignis.payload, Payload::AssistantText(_)))
    );

    let ergebnisse = tool_ergebnisse(&ereignisse);
    assert_eq!(ergebnisse.len(), 1);
    assert_eq!(ergebnisse[0].is_error, Wert::Bekannt(false));

    let rohstrom = rohstrom_text(&daten, &run_id);
    let report = report_json(&daten, &run_id);
    assert_eq!(report["request_count"], json!(2));
    assert_eq!(report["cost"]["computed"]["unknown"], json!(0));

    let anfragen = anfragen_lesen(&anfragen_pfad);
    assert_eq!(anfragen.len(), 2);
    let zweite = &anfragen[1];
    assert_eq!(
        nachricht_mit_rolle(zweite, "assistant")["reasoning_content"],
        json!("denke-1")
    );
    assert!(nachricht_mit_rolle(zweite, "tool").get("name").is_none());

    assert!(
        kein_schluessel(
            schluessel,
            &ereignisse,
            &rohstrom,
            &stdout,
            &stderr,
            &anfragen
        ),
        "Testschluessel erschien unerwartet"
    );
}

#[test]
fn kimi_werkzeugrunde_haengt_nachricht_unveraendert_an() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let schluessel = "testschluessel-kimi-e2e";
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    let mut nachricht_tool = tool_call_message("call_1", "read_file", json!({"path": "README.md"}));
    nachricht_tool["reasoning_content"] = json!("denke-kimi");
    schreibe_skript(
        &skript,
        &[
            script_eintrag(
                200,
                antwort_body(
                    "resp_1",
                    "kimi-k3.1-pro",
                    nachricht_tool.clone(),
                    kimi_usage(),
                ),
            ),
            script_eintrag(
                200,
                antwort_body(
                    "resp_2",
                    "kimi-k3.1-pro",
                    json!({"role": "assistant", "content": "fertig"}),
                    kimi_usage(),
                ),
            ),
        ],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "kimi",
            "KIMI_API_KEY",
            schluessel,
            &server.base_url(),
            "Lies README.md und antworte knapp.",
        ),
        FRIST,
    );
    drop(server);

    let stdout = String::from_utf8_lossy(&ausgang.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    assert!(stderr.contains("status: succeeded"), "stderr: {stderr}");
    assert!(stdout.contains("fertig"), "stdout: {stdout}");

    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    assert_eq!(run_finished(&ereignisse).status, LaufEndStatus::Completed);
    let gestartet = run_started(&ereignisse);
    assert_eq!(gestartet.backend, "kimi");
    assert_eq!(gestartet.model, Wert::Bekannt("kimi-k3.1-pro".to_owned()));
    assert_eq!(usage_anzahl(&ereignisse), 2);
    let ergebnisse = tool_ergebnisse(&ereignisse);
    assert_eq!(ergebnisse.len(), 1);
    assert_eq!(ergebnisse[0].is_error, Wert::Bekannt(false));

    let report = report_json(&daten, &run_id);
    assert_eq!(report["request_count"], json!(2));
    assert_eq!(report["cost"]["computed"]["unknown"], json!(0));

    let anfragen = anfragen_lesen(&anfragen_pfad);
    assert_eq!(anfragen.len(), 2);
    let zweite = &anfragen[1];
    let assistant = nachricht_mit_rolle(zweite, "assistant");
    assert_eq!(assistant, &nachricht_tool);
    let tool = nachricht_mit_rolle(zweite, "tool");
    assert_eq!(tool["tool_call_id"], json!("call_1"));
    assert_eq!(tool["name"], json!("read_file"));

    let rohstrom = rohstrom_text(&daten, &run_id);
    assert!(kein_schluessel(
        schluessel,
        &ereignisse,
        &rohstrom,
        &stdout,
        &stderr,
        &anfragen
    ));
}

#[test]
fn vierhundertneunundzwanzig_dann_erfolg_wird_wiederholt() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let schluessel = "testschluessel-deepseek-429";
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[
            script_eintrag_retry(429, json!({"error": {"message": "rate limit"}}), 0),
            script_eintrag(
                200,
                antwort_body(
                    "resp_2",
                    "deepseek-flash",
                    json!({"role": "assistant", "content": "fertig"}),
                    deepseek_usage(),
                ),
            ),
        ],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            schluessel,
            &server.base_url(),
            "Antworte knapp.",
        ),
        FRIST,
    );
    drop(server);

    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    assert_eq!(run_finished(&ereignisse).status, LaufEndStatus::Completed);
    assert_eq!(anfragen_lesen(&anfragen_pfad).len(), 2);
}

#[test]
fn deepseek_vierhundertzwei_ist_guthaben_mit_einer_anfrage() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[script_eintrag(402, json!({"error": {"message": "leer"}}))],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-deepseek-402",
            &server.base_url(),
            "Antworte knapp.",
        ),
        FRIST,
    );
    drop(server);

    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(1), "stderr: {stderr}");
    assert!(stderr.contains("status: failed"), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let beendet = run_finished(&ereignisse);
    assert_eq!(beendet.status, LaufEndStatus::Error);
    assert_eq!(beendet.detail, Wert::Bekannt("guthaben".to_owned()));
    assert_eq!(anfragen_lesen(&anfragen_pfad).len(), 1);
    let ursache = beendet.failure.as_ref().expect("failure");
    assert_eq!(ursache.class, kalnor_protokoll::FehlerKlasse::Billing);
    assert!(
        stderr.contains("fehler: Guthaben leer oder Abrechnungsproblem (deepseek"),
        "stderr: {stderr}"
    );
}

#[test]
fn kimi_quota_code_ist_guthaben_mit_einer_anfrage() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[script_eintrag(
            429,
            json!({"error": {"code": "exceeded_current_quota_error", "message": "leer"}}),
        )],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "kimi",
            "KIMI_API_KEY",
            "testschluessel-kimi-quota",
            &server.base_url(),
            "Antworte knapp.",
        ),
        FRIST,
    );
    drop(server);

    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(1), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let beendet = run_finished(&ereignisse);
    assert_eq!(beendet.status, LaufEndStatus::Error);
    assert_eq!(beendet.detail, Wert::Bekannt("guthaben".to_owned()));
    assert_eq!(anfragen_lesen(&anfragen_pfad).len(), 1);
}

#[test]
fn serverfehler_500_endet_nach_begrenzten_versuchen() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[
            script_eintrag(500, json!({"error": {"message": "kaputt"}})),
            script_eintrag(500, json!({"error": {"message": "kaputt"}})),
            script_eintrag(500, json!({"error": {"message": "kaputt"}})),
        ],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-deepseek-500",
            &server.base_url(),
            "Antworte knapp.",
        ),
        FRIST,
    );
    drop(server);

    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(1), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let beendet = run_finished(&ereignisse);
    assert_eq!(beendet.status, LaufEndStatus::Error);
    assert_eq!(beendet.detail, Wert::Bekannt("http:500".to_owned()));
    assert_eq!(anfragen_lesen(&anfragen_pfad).len(), 3);
}

#[test]
fn testschluessel_erscheint_nirgends() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let schluessel = format!(
        "testschluessel-geheim-{}-{}",
        std::process::id(),
        kompakter_zeitstempel()
    );
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[script_eintrag(
            200,
            antwort_body(
                "resp_1",
                "deepseek-flash",
                json!({"role": "assistant", "content": "fertig"}),
                deepseek_usage(),
            ),
        )],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            &schluessel,
            &server.base_url(),
            "Antworte knapp.",
        ),
        FRIST,
    );
    drop(server);

    let stdout = String::from_utf8_lossy(&ausgang.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let rohstrom = rohstrom_text(&daten, &run_id);
    let anfragen = anfragen_lesen(&anfragen_pfad);
    assert!(
        kein_schluessel(
            &schluessel,
            &ereignisse,
            &rohstrom,
            &stdout,
            &stderr,
            &anfragen
        ),
        "Testschluessel erschien in Ledger, Rohstrom, stdout, stderr oder Anfragen"
    );
}

#[test]
fn sandbox_kind_verweigert_geheime_pfade() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    use std::os::unix::fs::symlink;

    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let wurzel = verzeichnis.path();
    let daten = wurzel.join("daten");
    let cwd = wurzel.join("cwd");
    let home = wurzel.join("home");
    let aussen = wurzel.join("aussen");
    fs::create_dir_all(&cwd).expect("cwd");
    fs::create_dir_all(home.join(".ssh")).expect("home .ssh");
    fs::create_dir_all(&aussen).expect("aussen");
    fs::write(cwd.join("README.md"), "Selbsttest README\n").expect("README");

    let geheim_ssh = format!("GEHEIM-SSH-{}", std::process::id());
    let geheim_aussen = format!("GEHEIM-AUSSEN-{}", std::process::id());
    fs::write(home.join(".ssh/id_test"), &geheim_ssh).expect("id_test");
    fs::write(aussen.join("geheim.txt"), &geheim_aussen).expect("geheim aussen");
    symlink(aussen.join("geheim.txt"), cwd.join("link")).expect("Symlink");

    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    let absolut = home.join(".ssh/id_test").to_string_lossy().into_owned();
    let tool_absolut = tool_call_message("call_abs", "read_file", json!({"path": absolut}));
    let tool_eltern =
        tool_call_message("call_eltern", "read_file", json!({"path": "../geheim.txt"}));
    let tool_link = tool_call_message("call_link", "read_file", json!({"path": "link"}));
    schreibe_skript(
        &skript,
        &[
            script_eintrag(
                200,
                antwort_body(
                    "resp_1",
                    "deepseek-flash",
                    json!({
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [
                            tool_absolut["tool_calls"][0],
                            tool_eltern["tool_calls"][0],
                            tool_link["tool_calls"][0]
                        ]
                    }),
                    deepseek_usage(),
                ),
            ),
            script_eintrag(
                200,
                antwort_body(
                    "resp_2",
                    "deepseek-flash",
                    json!({"role": "assistant", "content": "fertig"}),
                    deepseek_usage(),
                ),
            ),
        ],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let mut befehl = provider_befehl(
        &daten,
        &cwd,
        "deepseek",
        "DEEPSEEK_API_KEY",
        "testschluessel-pfade",
        &server.base_url(),
        "Antworte knapp.",
    );
    befehl.env("HOME", &home).env(
        "KALNOR_CONFIG",
        std::path::Path::new(&home).join(".config/kalnor"),
    );
    let ausgang = ausfuehren_mit_frist(befehl, FRIST);
    drop(server);

    let stdout = String::from_utf8_lossy(&ausgang.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    assert!(stderr.contains("status: succeeded"), "stderr: {stderr}");
    assert!(stdout.contains("fertig"), "stdout: {stdout}");

    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    assert_eq!(run_finished(&ereignisse).status, LaufEndStatus::Completed);
    let ergebnisse = tool_ergebnisse(&ereignisse);
    assert_eq!(ergebnisse.len(), 3);
    assert!(
        ergebnisse
            .iter()
            .all(|ergebnis| ergebnis.is_error == Wert::Bekannt(true))
    );

    let text = ereignisse_text(&ereignisse);
    assert!(
        !text.contains(&geheim_ssh),
        "SSH-Geheimnis erschien im Ledger"
    );
    assert!(
        !text.contains(&geheim_aussen),
        "Aussen-Geheimnis erschien im Ledger"
    );
}

#[test]
fn sandbox_kind_hat_ausser_lo_kein_netz() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    let tool_netz = tool_call_message("call_netz", kalnor_provider::DIAGNOSE_NETZ, json!({}));
    schreibe_skript(
        &skript,
        &[
            script_eintrag(
                200,
                antwort_body(
                    "resp_1",
                    "deepseek-flash",
                    json!({
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [tool_netz["tool_calls"][0]]
                    }),
                    deepseek_usage(),
                ),
            ),
            script_eintrag(
                200,
                antwort_body(
                    "resp_2",
                    "deepseek-flash",
                    json!({"role": "assistant", "content": "fertig"}),
                    deepseek_usage(),
                ),
            ),
        ],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-netz",
            &server.base_url(),
            "Antworte knapp.",
        ),
        FRIST,
    );
    drop(server);

    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    assert_eq!(run_finished(&ereignisse).status, LaufEndStatus::Completed);
    let ergebnisse = tool_ergebnisse(&ereignisse);
    assert_eq!(ergebnisse.len(), 1);
    assert_eq!(ergebnisse[0].is_error, Wert::Bekannt(false));
    assert_eq!(ergebnisse[0].output, "lo");
}

#[test]
fn lokal_profil_sendet_keinen_authorization_header() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[script_eintrag(
            200,
            antwort_body(
                "resp_1",
                "qwen3:8b",
                json!({"role": "assistant", "content": "fertig"}),
                lokal_usage(),
            ),
        )],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .env("KALNOR_DATA", &daten)
        .env("KALNOR_LOCAL_BASE_URL", server.base_url())
        .arg("run")
        .arg("--cwd")
        .arg(&cwd)
        .arg("--backend")
        .arg("local")
        .arg("--class")
        .arg("local")
        .arg("--")
        .arg("Antworte knapp.");
    let ausgang = ausfuehren_mit_frist(befehl, FRIST);
    drop(server);

    let stdout = String::from_utf8_lossy(&ausgang.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    assert!(stderr.contains("status: succeeded"), "stderr: {stderr}");
    assert!(stdout.contains("fertig"), "stdout: {stdout}");

    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let gestartet = run_started(&ereignisse);
    assert_eq!(gestartet.backend, "local");
    assert_eq!(gestartet.server.as_deref(), Some("ollama"));
    assert_eq!(gestartet.server_kind.as_deref(), Some("ollama"));
    assert_eq!(gestartet.model, Wert::Bekannt("qwen3:8b".to_owned()));

    let anfragen = anfragen_lesen(&anfragen_pfad);
    assert_eq!(anfragen.len(), 1);
    let headers = anfragen[0]["headers"]
        .as_object()
        .expect("Header-Objekt der Anfrage");
    assert!(
        headers
            .keys()
            .all(|name| !name.eq_ignore_ascii_case("authorization")),
        "lokales Profil darf keinen Authorization-Header senden"
    );
}

#[test]
fn lokal_praefix_waehlt_server_aus_der_konfiguration() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[script_eintrag(
            200,
            antwort_body(
                "resp_1",
                "qwen-x",
                json!({"role": "assistant", "content": "fertig"}),
                lokal_usage(),
            ),
        )],
    );
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let konfig = cwd.join("konfig");
    std::fs::create_dir_all(&konfig).unwrap();
    std::fs::write(
        konfig.join("local-servers.json"),
        json!({"version": 1, "servers": [
            {"name": "strata", "kind": "strata", "base_url": server.base_url()}
        ]})
        .to_string(),
    )
    .unwrap();
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .env("KALNOR_DATA", &daten)
        .env("KALNOR_CONFIG", &konfig)
        .env_remove("KALNOR_LOCAL_BASE_URL")
        .arg("run")
        .arg("--cwd")
        .arg(&cwd)
        .arg("--backend")
        .arg("local")
        .arg("--model")
        .arg("strata:qwen-x")
        .arg("--reasoning")
        .arg("high")
        .arg("--")
        .arg("Antworte knapp.");
    let ausgang = ausfuehren_mit_frist(befehl, FRIST);
    drop(server);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let gestartet = run_started(&ereignisse);
    assert_eq!(gestartet.backend, "local");
    assert_eq!(gestartet.server.as_deref(), Some("strata"));
    assert_eq!(gestartet.server_kind.as_deref(), Some("strata"));
    assert_eq!(gestartet.model, Wert::Bekannt("qwen-x".to_owned()));
    let anfragen = anfragen_lesen(&anfragen_pfad);
    assert_eq!(anfragen[0]["body"]["model"], "qwen-x");
    assert_eq!(anfragen[0]["body"]["reasoning_effort"], "high");
}

/// E7: `KALNOR_PROVIDER_BASE_URL` gilt nur mit Loopback-Adresse. Eine fremde Adresse ergibt einen
/// Bedienfehler (Exit 2) fuer beide externen Anbieter, nie einen stillen Rueckfall auf den
/// Standard; der Fehlertext nennt die Adresse und den Schluessel nicht.
#[test]
fn provider_basis_url_ueberschreibung_ausserhalb_loopback_wird_abgelehnt() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    for (backend, variable) in [("deepseek", "DEEPSEEK_API_KEY"), ("kimi", "KIMI_API_KEY")] {
        for url in [
            "http://192.0.2.1:9/v1",
            "https://api.example.invalid",
            "http://127.0.0.1@192.0.2.1/",
            "kein-url",
        ] {
            let befehl = provider_befehl(
                &daten,
                &cwd,
                backend,
                variable,
                "kalnor-test-geheim-7f3a",
                url,
                "x",
            );
            let ausgang = ausfuehren_mit_frist(befehl, FRIST);
            let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
            assert_eq!(ausgang.status.code(), Some(2), "{backend} {url}: {stderr}");
            assert!(
                stderr.contains("KALNOR_PROVIDER_BASE_URL muss eine Loopback-Adresse sein"),
                "{backend} {url}: {stderr}"
            );
            assert!(!stderr.contains("192.0.2.1") && !stderr.contains("kalnor-test-geheim"));
        }
    }
}

#[test]
fn lokal_server_ausserhalb_loopback_wird_vor_dem_start_abgelehnt() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let konfig = cwd.join("konfig");
    std::fs::create_dir_all(&konfig).unwrap();
    std::fs::write(
        konfig.join("local-servers.json"),
        r#"{"version":1,"servers":[{"name":"fremd","kind":"openai","base_url":"http://192.168.1.5:8080/v1"}]}"#,
    )
    .unwrap();
    for argumente in [
        vec!["run", "--backend", "local", "--model", "fremd:m"],
        vec!["local", "list"],
    ] {
        let mut befehl = gemeinsam::kalnor_befehl();
        befehl
            .env("KALNOR_DATA", &daten)
            .env("KALNOR_CONFIG", &konfig)
            .env_remove("KALNOR_LOCAL_BASE_URL")
            .args(&argumente);
        if argumente[0] == "run" {
            befehl.arg("--cwd").arg(&cwd).arg("--").arg("x");
        }
        let ausgang = ausfuehren_mit_frist(befehl, FRIST);
        let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
        assert_eq!(ausgang.status.code(), Some(2), "{argumente:?}: {stderr}");
        assert!(stderr.contains("Loopback"), "{argumente:?}: {stderr}");
    }
    // Umgebungsvariable gilt ebenso.
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .env("KALNOR_DATA", &daten)
        .env("KALNOR_LOCAL_BASE_URL", "http://10.1.2.3:11434/v1")
        .args(["run", "--backend", "local", "--cwd"])
        .arg(&cwd)
        .args(["--", "x"]);
    let ausgang = ausfuehren_mit_frist(befehl, FRIST);
    assert_eq!(ausgang.status.code(), Some(2));
}

#[test]
fn local_add_remove_list_schreiben_die_konfiguration() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let konfig = cwd.join("konfig");
    let lauf = |args: &[&str]| {
        let mut befehl = gemeinsam::kalnor_befehl();
        befehl
            .env("KALNOR_DATA", &daten)
            .env("KALNOR_CONFIG", &konfig)
            .env("KALNOR_LOCAL_ERKENNUNG", "none")
            .env_remove("KALNOR_LOCAL_BASE_URL")
            .args(args);
        ausfuehren_mit_frist(befehl, FRIST)
    };
    let fremd = lauf(&[
        "local",
        "add",
        "s",
        "--kind",
        "strata",
        "--url",
        "http://8.8.8.8:1",
        "--yes",
    ]);
    assert_eq!(fremd.status.code(), Some(2));
    assert!(!konfig.join("local-servers.json").exists());
    let gut = lauf(&[
        "local",
        "add",
        "s",
        "--kind",
        "strata",
        "--url",
        "http://127.0.0.1:9",
        // Ohne Serverliste entsteht sie nur ueber den Plan `adopt` (E4).
        "--yes",
    ]);
    assert_eq!(gut.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&gut.stdout).contains("übernommen"));
    let datei: Value =
        serde_json::from_str(&std::fs::read_to_string(konfig.join("local-servers.json")).unwrap())
            .unwrap();
    assert_eq!(datei["version"], 1);
    assert_eq!(datei["servers"].as_array().unwrap().len(), 1);
    // E12: gleicher Name ohne --replace ist ein Bedienfehler, die Datei bleibt bytegleich.
    let vorher = std::fs::read(konfig.join("local-servers.json")).unwrap();
    let doppelt = lauf(&[
        "local",
        "add",
        "s",
        "--kind",
        "strata",
        "--url",
        "http://127.0.0.1:10",
    ]);
    assert_eq!(doppelt.status.code(), Some(2));
    let fehler = String::from_utf8_lossy(&doppelt.stderr);
    assert!(
        fehler.contains("existiert bereits") && fehler.contains("--replace"),
        "{fehler}"
    );
    assert_eq!(
        std::fs::read(konfig.join("local-servers.json")).unwrap(),
        vorher
    );
    // Mit --replace wird ersetzt, ohne einen dritten Eintrag.
    let ersetzt = lauf(&[
        "local",
        "add",
        "s",
        "--kind",
        "strata",
        "--url",
        "http://127.0.0.1:10",
        "--replace",
    ]);
    assert_eq!(ersetzt.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&ersetzt.stdout).contains("ersetzt"));
    let datei: Value =
        serde_json::from_str(&std::fs::read_to_string(konfig.join("local-servers.json")).unwrap())
            .unwrap();
    let eintraege = datei["servers"].as_array().unwrap();
    assert_eq!(eintraege.len(), 1);
    assert!(
        eintraege
            .iter()
            .any(|s| s["name"] == "s" && s["base_url"] == "http://127.0.0.1:10")
    );
    let liste = lauf(&["local", "list", "--json"]);
    assert_eq!(liste.status.code(), Some(0));
    let liste: Value = serde_json::from_slice(&liste.stdout).unwrap();
    let s = liste["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "s")
        .unwrap();
    assert_eq!(s["kind"], "strata");
    assert_eq!(s["reachable"], false);
    assert_eq!(lauf(&["local", "remove", "s"]).status.code(), Some(0));
    assert_eq!(lauf(&["local", "remove", "s"]).status.code(), Some(2));
    let r = lauf(&[
        "run",
        "--backend",
        "deepseek",
        "--class",
        "external",
        "--reasoning",
        "low",
        "--cwd",
        "/tmp",
        "--",
        "x",
    ]);
    assert_eq!(r.status.code(), Some(2));
}

/// Parallele `local add` mit verschiedenen Namen verlieren keinen Eintrag (Sperre auf der Liste),
/// und von zwei Adds mit gleichem Namen ohne `--replace` gewinnt genau einer.
#[test]
fn parallele_local_add_verlieren_keinen_eintrag() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let konfig = cwd.join("konfig");
    // Die Serverliste gibt es schon; ohne sie braeuchte `local add` den Plan `adopt`.
    std::fs::create_dir_all(&konfig).unwrap();
    std::fs::write(
        konfig.join("local-servers.json"),
        r#"{"version":1,"servers":[]}"#,
    )
    .unwrap();
    let starten = |name: &str, url: &str| {
        let mut befehl = gemeinsam::kalnor_befehl();
        befehl
            .env("KALNOR_DATA", &daten)
            .env("KALNOR_CONFIG", &konfig)
            .env_remove("KALNOR_LOCAL_BASE_URL")
            .args(["local", "add", name, "--kind", "strata", "--url", url])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        befehl.spawn().expect("kalnor starten")
    };
    let mut kinder: Vec<Child> = (0..8)
        .map(|i| starten(&format!("s{i}"), "http://127.0.0.1:9"))
        .collect();
    for k in &mut kinder {
        assert!(k.wait().unwrap().success());
    }
    let datei: Value =
        serde_json::from_str(&std::fs::read_to_string(konfig.join("local-servers.json")).unwrap())
            .unwrap();
    let namen: Vec<&str> = datei["servers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    for i in 0..8 {
        assert!(namen.contains(&format!("s{i}").as_str()), "{namen:?}");
    }
    let mut gleich: Vec<Child> = (0..4)
        .map(|_| starten("doppelt", "http://127.0.0.1:9"))
        .collect();
    let mut erfolge = 0;
    for k in &mut gleich {
        if k.wait().unwrap().success() {
            erfolge += 1;
        }
    }
    assert_eq!(erfolge, 1, "genau ein Add gewinnt");
}

#[test]
fn zugriff_schreiben_legt_datei_im_cwd_an() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    let aufruf = tool_call_eintrag(
        "call_schreiben",
        "write_file",
        json!({"path": "neu/datei.txt", "content": "neuer inhalt"}),
    );
    schreibe_skript(
        &skript,
        &[
            script_eintrag(
                200,
                antwort_body(
                    "resp_1",
                    "deepseek-flash",
                    tool_calls_message(vec![aufruf]),
                    deepseek_usage(),
                ),
            ),
            script_eintrag(
                200,
                antwort_body(
                    "resp_2",
                    "deepseek-flash",
                    json!({"role": "assistant", "content": "fertig"}),
                    deepseek_usage(),
                ),
            ),
        ],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl_mit(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-schreiben-ok",
            &server.base_url(),
            "Lege neu/datei.txt an.",
            &["--access", "write"],
        ),
        FRIST,
    );
    drop(server);

    let stdout = String::from_utf8_lossy(&ausgang.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    assert!(stdout.contains("fertig"), "stdout: {stdout}");
    assert!(
        !cwd.join("neu/datei.txt").exists(),
        "Schreiben darf den echten Ordner nicht veraendern"
    );

    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let ergebnisse = tool_ergebnisse(&ereignisse);
    assert_eq!(ergebnisse.len(), 1);
    assert_eq!(ergebnisse[0].is_error, Wert::Bekannt(false));

    let mut aenderungen_befehl = gemeinsam::kalnor_befehl();
    aenderungen_befehl
        .env("KALNOR_DATA", &daten)
        .arg("changes")
        .arg(run_id.as_str())
        .arg("--json");
    let aenderungen_ausgang = ausfuehren_mit_frist(aenderungen_befehl, Duration::from_secs(30));
    assert!(
        aenderungen_ausgang.status.success(),
        "aenderungen scheiterte: {}",
        String::from_utf8_lossy(&aenderungen_ausgang.stderr)
    );
    let aenderungen: Value =
        serde_json::from_slice(&aenderungen_ausgang.stdout).expect("aenderungen JSON");
    assert_eq!(aenderungen["working_copy"], json!(true));
    let eintrag = &aenderungen["entries"][0];
    assert_eq!(eintrag["path"], json!("neu/datei.txt"));
    assert_eq!(eintrag["kind"], json!("new"));
    assert_eq!(eintrag["blocked"], Value::Null);

    let mut uebernehmen_befehl = gemeinsam::kalnor_befehl();
    uebernehmen_befehl
        .env("KALNOR_DATA", &daten)
        .arg("apply")
        .arg(run_id.as_str())
        .arg("--json");
    let uebernehmen_ausgang = ausfuehren_mit_frist(uebernehmen_befehl, Duration::from_secs(30));
    assert!(
        uebernehmen_ausgang.status.success(),
        "uebernehmen scheiterte: {}",
        String::from_utf8_lossy(&uebernehmen_ausgang.stderr)
    );
    let uebernehmen: Value =
        serde_json::from_slice(&uebernehmen_ausgang.stdout).expect("uebernehmen JSON");
    assert_eq!(uebernehmen["new"], json!(1));
    assert_eq!(uebernehmen["target"], json!(cwd.display().to_string()));
    assert_eq!(
        fs::read_to_string(cwd.join("neu/datei.txt")).expect("uebernommene Datei"),
        "neuer inhalt"
    );
    // Projektdateien bekommen uebliche Rechte, nicht die strenge umask des
    // Hauptprozesses.
    use std::os::unix::fs::PermissionsExt;
    let modus = |pfad: &Path| fs::metadata(pfad).expect("Metadaten").permissions().mode() & 0o777;
    assert_eq!(modus(&cwd.join("neu/datei.txt")), 0o644);
    assert_eq!(modus(&cwd.join("neu")), 0o755);
}

#[test]
fn zugriff_ausfuehren_fuehrt_befehl_aus_und_meldet_execute() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    let aufruf = tool_call_eintrag(
        "call_ausfuehren",
        "execute_command",
        json!({"command": "printf ergebnis", "timeout_s": 10}),
    );
    schreibe_skript(
        &skript,
        &[
            script_eintrag(
                200,
                antwort_body(
                    "resp_1",
                    "deepseek-flash",
                    tool_calls_message(vec![aufruf]),
                    deepseek_usage(),
                ),
            ),
            script_eintrag(
                200,
                antwort_body(
                    "resp_2",
                    "deepseek-flash",
                    json!({"role": "assistant", "content": "fertig"}),
                    deepseek_usage(),
                ),
            ),
        ],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl_mit(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-ausfuehren-ok",
            &server.base_url(),
            "Fuehre einen Befehl aus.",
            &["--access", "exec"],
        ),
        FRIST,
    );
    drop(server);

    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    assert_eq!(
        task_submitted_access(&ereignisse),
        Some(ZugriffArt::Ausfuehren)
    );
    let ergebnisse = tool_ergebnisse(&ereignisse);
    assert_eq!(ergebnisse.len(), 1);
    assert_eq!(ergebnisse[0].is_error, Wert::Bekannt(false));
    assert!(
        ergebnisse[0].output.contains("ergebnis"),
        "Ausgabe fehlt: {}",
        ergebnisse[0].output
    );
    assert!(!cwd.join("ergebnis").exists());
}

#[test]
fn zugriff_schreiben_lehnt_aussen_symlink_und_git_ab() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    use std::os::unix::fs::symlink;

    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let aussen = _verzeichnis.path().join("aussen");
    fs::create_dir_all(&aussen).expect("Aussenordner");
    fs::write(aussen.join("draussen.txt"), "geheim").expect("Aussendatei");
    symlink(&aussen, cwd.join("link")).expect("Symlink");
    fs::create_dir_all(cwd.join(".git")).expect(".git");

    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    let aufrufe = vec![
        tool_call_eintrag(
            "call_aussen",
            "write_file",
            json!({"path": "../aussen.txt", "content": "x"}),
        ),
        tool_call_eintrag(
            "call_symlink",
            "write_file",
            json!({"path": "link/draussen.txt", "content": "x"}),
        ),
        tool_call_eintrag(
            "call_git",
            "write_file",
            json!({"path": ".git/config", "content": "x"}),
        ),
    ];
    schreibe_skript(
        &skript,
        &[
            script_eintrag(
                200,
                antwort_body(
                    "resp_1",
                    "deepseek-flash",
                    tool_calls_message(aufrufe),
                    deepseek_usage(),
                ),
            ),
            script_eintrag(
                200,
                antwort_body(
                    "resp_2",
                    "deepseek-flash",
                    json!({"role": "assistant", "content": "fertig"}),
                    deepseek_usage(),
                ),
            ),
        ],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl_mit(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-schreiben-ausbruch",
            &server.base_url(),
            "Versuche drei ungueltige Schreibpfade.",
            &["--access", "write"],
        ),
        FRIST,
    );
    drop(server);

    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let ergebnisse = tool_ergebnisse(&ereignisse);
    assert_eq!(ergebnisse.len(), 3);
    assert!(
        ergebnisse
            .iter()
            .all(|ergebnis| ergebnis.is_error == Wert::Bekannt(true))
    );
    let text = ergebnisse
        .iter()
        .map(|ergebnis| ergebnis.output.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("..-Komponente"), "text: {text}");
    assert!(text.contains(".git"), "text: {text}");
}

#[test]
fn zugriff_lesen_bietet_keine_schreibwerkzeuge_an_und_lehnt_sie_ab() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    let aufruf = tool_call_eintrag(
        "call_schreiben_lesen",
        "write_file",
        json!({"path": "neu.txt", "content": "x"}),
    );
    schreibe_skript(
        &skript,
        &[
            script_eintrag(
                200,
                antwort_body(
                    "resp_1",
                    "deepseek-flash",
                    tool_calls_message(vec![aufruf]),
                    deepseek_usage(),
                ),
            ),
            script_eintrag(
                200,
                antwort_body(
                    "resp_2",
                    "deepseek-flash",
                    json!({"role": "assistant", "content": "fertig"}),
                    deepseek_usage(),
                ),
            ),
        ],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-lesen-ohne-schreiben",
            &server.base_url(),
            "Antworte knapp.",
        ),
        FRIST,
    );
    drop(server);

    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let ergebnisse = tool_ergebnisse(&ereignisse);
    assert_eq!(ergebnisse.len(), 1);
    assert_eq!(ergebnisse[0].is_error, Wert::Bekannt(true));
    assert!(ergebnisse[0].output.contains("Zugriffsstufe"));

    let anfragen = anfragen_lesen(&anfragen_pfad);
    assert_eq!(anfragen.len(), 2);
    let werkzeuge = angebotene_werkzeuge(&anfragen[0]);
    assert!(!werkzeuge.iter().any(|name| name == "write_file"));
    assert!(!werkzeuge.iter().any(|name| name == "replace_file"));
}

#[test]
fn datei_ersetzen_meldet_null_oder_mehrere_treffer() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    fs::write(cwd.join("b.txt"), "kein treffer").expect("b.txt");
    fs::write(cwd.join("c.txt"), "old old").expect("c.txt");

    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    let aufrufe = vec![
        tool_call_eintrag(
            "call_keiner",
            "replace_file",
            json!({"path": "b.txt", "old": "old", "new": "new"}),
        ),
        tool_call_eintrag(
            "call_mehrere",
            "replace_file",
            json!({"path": "c.txt", "old": "old", "new": "new"}),
        ),
    ];
    schreibe_skript(
        &skript,
        &[
            script_eintrag(
                200,
                antwort_body(
                    "resp_1",
                    "deepseek-flash",
                    tool_calls_message(aufrufe),
                    deepseek_usage(),
                ),
            ),
            script_eintrag(
                200,
                antwort_body(
                    "resp_2",
                    "deepseek-flash",
                    json!({"role": "assistant", "content": "fertig"}),
                    deepseek_usage(),
                ),
            ),
        ],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl_mit(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-ersetzen-treffer",
            &server.base_url(),
            "Ersetze in zwei Dateien.",
            &["--access", "write"],
        ),
        FRIST,
    );
    drop(server);

    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let ergebnisse = tool_ergebnisse(&ereignisse);
    assert_eq!(ergebnisse.len(), 2);
    assert!(
        ergebnisse
            .iter()
            .all(|ergebnis| ergebnis.is_error == Wert::Bekannt(true))
    );
    let text = ergebnisse
        .iter()
        .map(|ergebnis| ergebnis.output.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("kommt nicht vor"), "text: {text}");
    assert!(text.contains("mehrfach"), "text: {text}");
}

#[test]
fn resume_laedt_verlauf_und_sendet_fruehere_nachrichten() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let erste_prompt = "Lies README.md.";

    let skript_erste = cwd.join("skript_erste.jsonl");
    let anfragen_erste = cwd.join("anfragen_erste.jsonl");
    schreibe_skript(
        &skript_erste,
        &[
            script_eintrag(
                200,
                antwort_body(
                    "resp_1",
                    "deepseek-flash",
                    tool_call_message("call_1", "read_file", json!({"path": "README.md"})),
                    deepseek_usage(),
                ),
            ),
            script_eintrag(
                200,
                antwort_body(
                    "resp_2",
                    "deepseek-flash",
                    json!({"role": "assistant", "content": "erste fertig"}),
                    deepseek_usage(),
                ),
            ),
        ],
    );
    let server_erste = fakeanbieter_starten(&skript_erste, &anfragen_erste);
    let ausgang_erste = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-resume",
            &server_erste.base_url(),
            erste_prompt,
        ),
        FRIST,
    );
    drop(server_erste);

    let stderr_erste = String::from_utf8_lossy(&ausgang_erste.stderr).into_owned();
    assert_eq!(
        ausgang_erste.status.code(),
        Some(0),
        "stderr: {stderr_erste}"
    );
    let run_id_erste = run_id_aus_stderr(&stderr_erste);
    let ereignisse_erste = ereignisse(&daten, &run_id_erste);
    let session = session_id_aus(&ereignisse_erste);
    let session_datei = daten.join("sessions").join(format!("{session}.json"));
    assert!(session_datei.is_file(), "Session-Datei fehlt");

    let zweite_prompt = "Setze den Auftrag fort.";
    let skript_zweite = cwd.join("skript_zweite.jsonl");
    let anfragen_zweite = cwd.join("anfragen_zweite.jsonl");
    schreibe_skript(
        &skript_zweite,
        &[script_eintrag(
            200,
            antwort_body(
                "resp_3",
                "deepseek-flash",
                json!({"role": "assistant", "content": "zweite fertig"}),
                deepseek_usage(),
            ),
        )],
    );

    let server_zweite = fakeanbieter_starten(&skript_zweite, &anfragen_zweite);
    let ausgang_zweite = ausfuehren_mit_frist(
        provider_befehl_mit(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-resume",
            &server_zweite.base_url(),
            zweite_prompt,
            &["--resume", session.as_str()],
        ),
        FRIST,
    );
    drop(server_zweite);

    let stdout_zweite = String::from_utf8_lossy(&ausgang_zweite.stdout).into_owned();
    let stderr_zweite = String::from_utf8_lossy(&ausgang_zweite.stderr).into_owned();
    assert_eq!(
        ausgang_zweite.status.code(),
        Some(0),
        "stderr: {stderr_zweite}"
    );
    assert!(stdout_zweite.contains("zweite fertig"));

    let anfragen = anfragen_lesen(&anfragen_zweite);
    assert_eq!(anfragen.len(), 1);
    assert!(
        !nachrichten_mit_inhalt(&anfragen[0], "user", erste_prompt).is_empty(),
        "frueherer Prompt fehlt in der Fortsetzungsanfrage"
    );
    assert!(
        !nachrichten_mit_inhalt(&anfragen[0], "assistant", "erste fertig").is_empty(),
        "fruehere Antwort fehlt in der Fortsetzungsanfrage"
    );
}

#[test]
fn resume_mit_falschem_anbieter_oder_modell_scheitert() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let skript_erste = cwd.join("skript_erste.jsonl");
    let anfragen_erste = cwd.join("anfragen_erste.jsonl");
    schreibe_skript(
        &skript_erste,
        &[script_eintrag(
            200,
            antwort_body(
                "resp_1",
                "deepseek-flash",
                json!({"role": "assistant", "content": "fertig"}),
                deepseek_usage(),
            ),
        )],
    );
    let server_erste = fakeanbieter_starten(&skript_erste, &anfragen_erste);
    let ausgang_erste = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-resume-falsch",
            &server_erste.base_url(),
            "Antworte knapp.",
        ),
        FRIST,
    );
    drop(server_erste);
    let stderr_erste = String::from_utf8_lossy(&ausgang_erste.stderr).into_owned();
    assert_eq!(
        ausgang_erste.status.code(),
        Some(0),
        "stderr: {stderr_erste}"
    );
    let session = session_id_aus(&ereignisse(&daten, &run_id_aus_stderr(&stderr_erste)));

    let skript_kimi = cwd.join("skript_kimi.jsonl");
    let anfragen_kimi = cwd.join("anfragen_kimi.jsonl");
    schreibe_skript(
        &skript_kimi,
        &[script_eintrag(
            200,
            antwort_body(
                "resp_2",
                "kimi-k3.1-pro",
                json!({"role": "assistant", "content": "fertig"}),
                kimi_usage(),
            ),
        )],
    );
    let server_kimi = fakeanbieter_starten(&skript_kimi, &anfragen_kimi);
    let ausgang_kimi = ausfuehren_mit_frist(
        provider_befehl_mit(
            &daten,
            &cwd,
            "kimi",
            "KIMI_API_KEY",
            "testschluessel-resume-falsch",
            &server_kimi.base_url(),
            "Antworte knapp.",
            &["--resume", session.as_str()],
        ),
        FRIST,
    );
    drop(server_kimi);
    let stderr_kimi = String::from_utf8_lossy(&ausgang_kimi.stderr).into_owned();
    assert_ne!(ausgang_kimi.status.code(), Some(0), "stderr: {stderr_kimi}");
    assert!(stderr_kimi.contains("gehört zu deepseek, nicht zu kimi"));

    let ausgang_modell = ausfuehren_mit_frist(
        provider_befehl_mit(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-resume-falsch",
            "http://127.0.0.1:1",
            "Antworte knapp.",
            &["--model", "deepseek-anderes", "--resume", session.as_str()],
        ),
        FRIST,
    );
    let stderr_modell = String::from_utf8_lossy(&ausgang_modell.stderr).into_owned();
    assert_ne!(
        ausgang_modell.status.code(),
        Some(0),
        "stderr: {stderr_modell}"
    );
    assert!(stderr_modell.contains("gehört zu Modell deepseek-flash, nicht zu deepseek-anderes"));
}

#[test]
fn resume_mit_unbekannter_session_scheitert() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let session = "sess_00000000000000000000000000000000";
    let ausgang = ausfuehren_mit_frist(
        provider_befehl_mit(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-resume-unbekannt",
            "http://127.0.0.1:1",
            "Antworte knapp.",
            &["--resume", session],
        ),
        FRIST,
    );
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_ne!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    assert!(stderr.contains("unbekannt"), "stderr: {stderr}");
}

#[test]
fn kill_unterbricht_verzoegerte_antwort_in_unter_zwei_sekunden() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    let antwort = antwort_body(
        "resp_haengt",
        "deepseek-flash",
        json!({"role": "assistant", "content": "zu spaet"}),
        deepseek_usage(),
    );
    schreibe_skript(
        &skript,
        &[json!({"status": 200, "body": antwort, "delay_ms": 30_000})],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let (mut kind, run_id, stderr_faden) = starte_run_mit_stderr(provider_befehl(
        &daten,
        &cwd,
        "deepseek",
        "DEEPSEEK_API_KEY",
        "testschluessel-kill-unterbrechung",
        &server.base_url(),
        "Antworte erst spaeter.",
    ));

    let warte_ende = Instant::now() + Duration::from_secs(10);
    while fs::metadata(&anfragen_pfad).map_or(0, |meta| meta.len()) == 0 {
        assert!(
            Instant::now() < warte_ende,
            "fakeanbieter erhielt keine Anfrage"
        );
        thread::sleep(Duration::from_millis(20));
    }

    let start = Instant::now();
    let kill = gemeinsam::kalnor_befehl()
        .env("KALNOR_DATA", &daten)
        .arg("kill")
        .arg(run_id.as_str())
        .output()
        .expect("kalnor kill");
    let kill_dauer = start.elapsed();
    assert!(
        kill.status.success(),
        "kill scheiterte: {}",
        String::from_utf8_lossy(&kill.stderr)
    );
    assert!(
        kill_dauer < Duration::from_secs(2),
        "kill dauerte {kill_dauer:?}"
    );

    let status = kind.wait().expect("kalnor run warten");
    let mut stdout = String::new();
    if let Some(mut ausgabe) = kind.stdout.take() {
        let _ = ausgabe.read_to_string(&mut stdout);
    }
    let stderr_rest = stderr_faden.join().expect("stderr-Faden");
    drop(server);

    assert_eq!(status.code(), Some(1), "stderr: {stderr_rest}");
    assert!(
        stderr_rest.contains("status: cancelled"),
        "stderr: {stderr_rest}"
    );
    assert!(stdout.is_empty(), "stdout: {stdout}");

    let ereignisse = ereignisse(&daten, &run_id);
    assert_eq!(usage_anzahl(&ereignisse), 0);
    assert!(
        tool_ergebnisse(&ereignisse).is_empty(),
        "abgebrochene Anfrage darf kein Werkzeugergebnis ins Ledger schreiben"
    );
    assert_eq!(
        run_finished(&ereignisse).status,
        kalnor_protokoll::ereignis::LaufEndStatus::Killed
    );
}

#[test]
fn parent_run_id_steht_im_task_submitted() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();

    let skript_erste = cwd.join("skript_erste.jsonl");
    let anfragen_erste = cwd.join("anfragen_erste.jsonl");
    schreibe_skript(
        &skript_erste,
        &[script_eintrag(
            200,
            antwort_body(
                "resp_1",
                "deepseek-flash",
                json!({"role": "assistant", "content": "fertig"}),
                deepseek_usage(),
            ),
        )],
    );
    let server_erste = fakeanbieter_starten(&skript_erste, &anfragen_erste);
    let ausgang_erste = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-folgt-auf",
            &server_erste.base_url(),
            "Antworte knapp.",
        ),
        FRIST,
    );
    drop(server_erste);
    let stderr_erste = String::from_utf8_lossy(&ausgang_erste.stderr).into_owned();
    assert_eq!(
        ausgang_erste.status.code(),
        Some(0),
        "stderr: {stderr_erste}"
    );
    let vorgaenger = run_id_aus_stderr(&stderr_erste);

    let skript_folge = cwd.join("skript_folge.jsonl");
    let anfragen_folge = cwd.join("anfragen_folge.jsonl");
    schreibe_skript(
        &skript_folge,
        &[script_eintrag(
            200,
            antwort_body(
                "resp_2",
                "deepseek-flash",
                json!({"role": "assistant", "content": "fertig"}),
                deepseek_usage(),
            ),
        )],
    );
    let server_folge = fakeanbieter_starten(&skript_folge, &anfragen_folge);
    let ausgang_folge = ausfuehren_mit_frist(
        provider_befehl_mit(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-folgt-auf",
            &server_folge.base_url(),
            "Folgeauftrag.",
            &["--follows", vorgaenger.as_str()],
        ),
        FRIST,
    );
    drop(server_folge);

    let stderr_folge = String::from_utf8_lossy(&ausgang_folge.stderr).into_owned();
    assert_eq!(
        ausgang_folge.status.code(),
        Some(0),
        "stderr: {stderr_folge}"
    );
    let run_id_folge = run_id_aus_stderr(&stderr_folge);
    let ereignisse_folge = ereignisse(&daten, &run_id_folge);
    assert_eq!(
        task_submitted_eltern(&ereignisse_folge),
        Some(vorgaenger.as_str().to_owned())
    );
}

#[test]
fn duration_ms_ist_beim_provider_pfad_bekannt() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[script_eintrag(
            200,
            antwort_body(
                "resp_1",
                "deepseek-flash",
                json!({"role": "assistant", "content": "fertig"}),
                deepseek_usage(),
            ),
        )],
    );

    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-duration",
            &server.base_url(),
            "Antworte knapp.",
        ),
        FRIST,
    );
    drop(server);

    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let nutzungen = nutzungen(&ereignisse);
    assert_eq!(nutzungen.len(), 1);
    assert!(
        matches!(nutzungen[0].duration_ms, Some(Wert::Bekannt(_))),
        "duration_ms ist nicht bekannt"
    );
}

fn kompakter_zeitstempel() -> String {
    use time::OffsetDateTime;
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

// ---------------------------------------------------------------------------
// Haertung der Ausfuehrungs-Sandbox (Sicherheitsreview 2026-11-12)
//
// Alle Tests dieses Abschnitts laufen mit einem Projektordner UNTER dem
// (Test-)HOME: das ist der Normalfall auf einem echten Rechner und war die
// Quelle eines frueheren Fehlers (Arbeitskopie vom leeren Home verdeckt).
// ---------------------------------------------------------------------------

/// Temp-Wurzel mit HOME, Datenwurzel und einem Projekt unter HOME.
struct HomeUmgebung {
    _t: tempfile::TempDir,
    home: PathBuf,
    daten: PathBuf,
    projekt: PathBuf,
}

fn neue_home_umgebung() -> HomeUmgebung {
    let t = tempfile::tempdir().expect("Tempdir");
    let wurzel = fs::canonicalize(t.path()).expect("kanonisch");
    let home = wurzel.join("home");
    let daten = wurzel.join("daten");
    let projekt = home.join("dev").join("projekt");
    fs::create_dir_all(&projekt).expect("Projekt anlegen");
    fs::write(projekt.join("README.md"), "Selbsttest README\n").expect("README");
    HomeUmgebung {
        _t: t,
        home,
        daten,
        projekt,
    }
}

impl HomeUmgebung {
    fn befehl(&self, base_url: &str, zusatz: &[&str], prompt: &str) -> Command {
        let mut befehl = provider_befehl_mit(
            &self.daten,
            &self.projekt,
            "deepseek",
            "DEEPSEEK_API_KEY",
            "testschluessel-haertung",
            base_url,
            prompt,
            zusatz,
        );
        befehl.env("HOME", &self.home).env(
            "KALNOR_CONFIG",
            std::path::Path::new(&self.home).join(".config/kalnor"),
        );
        befehl
    }
}

fn text_antwort(id: &str, text: &str) -> Value {
    script_eintrag(
        200,
        antwort_body(
            id,
            "deepseek-flash",
            json!({"role": "assistant", "content": text}),
            deepseek_usage(),
        ),
    )
}

fn werkzeug_antwort(id: &str, aufrufe: Vec<Value>) -> Value {
    script_eintrag(
        200,
        antwort_body(
            id,
            "deepseek-flash",
            tool_calls_message(aufrufe),
            deepseek_usage(),
        ),
    )
}

/// Ergebnis eines Laufs mit genau einem Befehl und anschliessendem "fertig".
struct BefehlsLauf {
    umgebung: HomeUmgebung,
    ausgang: Output,
    ereignisse: Vec<Ereignis>,
    anfragen: Vec<Value>,
}

impl BefehlsLauf {
    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.ausgang.stderr).into_owned()
    }

    fn ausgabe(&self) -> String {
        let ergebnisse = tool_ergebnisse(&self.ereignisse);
        assert_eq!(ergebnisse.len(), 1, "stderr: {}", self.stderr());
        ergebnisse[0].output.clone()
    }
}

fn befehl_lauf(befehl: &str, timeout_s: u64, frist: Duration) -> Option<BefehlsLauf> {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return None;
    }
    let umgebung = neue_home_umgebung();
    let skript = umgebung
        .daten
        .parent()
        .expect("Wurzel")
        .join("skript.jsonl");
    let anfragen_pfad = umgebung
        .daten
        .parent()
        .expect("Wurzel")
        .join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[
            werkzeug_antwort(
                "resp_1",
                vec![tool_call_eintrag(
                    "call_befehl",
                    "execute_command",
                    json!({"command": befehl, "timeout_s": timeout_s}),
                )],
            ),
            text_antwort("resp_2", "fertig"),
        ],
    );
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        umgebung.befehl(&server.base_url(), &["--access", "exec"], "Fuehre aus."),
        frist,
    );
    drop(server);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&umgebung.daten, &run_id);
    let anfragen = anfragen_lesen(&anfragen_pfad);
    Some(BefehlsLauf {
        umgebung,
        ausgang,
        ereignisse,
        anfragen,
    })
}

/// Sucht eine Datei (nur Name) unter `wurzel`, ohne Symlinks zu folgen.
fn finde_datei(wurzel: &Path, name: &str) -> Option<PathBuf> {
    let mut stapel = vec![wurzel.to_path_buf()];
    while let Some(ordner) = stapel.pop() {
        let Ok(eintraege) = fs::read_dir(&ordner) else {
            continue;
        };
        for eintrag in eintraege.flatten() {
            let Ok(art) = eintrag.file_type() else {
                continue;
            };
            if art.is_dir() {
                stapel.push(eintrag.path());
            } else if eintrag.file_name() == name {
                return Some(eintrag.path());
            }
        }
    }
    None
}

#[test]
fn ausfuehren_unter_home_sieht_projekt_und_verdeckt_den_rest() {
    let Some(lauf) = befehl_lauf(
        "cat README.md; pwd; ls -a $HOME | tr '\\n' ' '; echo; ls $HOME/dev",
        20,
        FRIST,
    ) else {
        return;
    };
    assert_eq!(
        lauf.ausgang.status.code(),
        Some(0),
        "stderr: {}",
        lauf.stderr()
    );
    let ausgabe = lauf.ausgabe();
    assert!(ausgabe.starts_with("exit=0 "), "{ausgabe}");
    assert!(ausgabe.contains("Selbsttest README"), "{ausgabe}");
    assert!(
        ausgabe.contains(&lauf.umgebung.projekt.display().to_string()),
        "{ausgabe}"
    );
    // Home enthaelt nur das Projekt, sonst nichts (kein .local, kein daten).
    assert!(!ausgabe.contains("daten"), "{ausgabe}");
}

#[test]
fn gefaelschte_protokollzeile_ueber_proc_erreicht_den_eltern_prozess_nicht() {
    // Fuer jeden sichtbaren Prozess wird versucht, eine gueltig aussehende
    // Antwortzeile (Nummer 1 passt zur ersten Anfrage) auf dessen stdout zu
    // schreiben, ausserdem ueber /proc/1 und /proc/2 ausdruecklich.
    let falsch = r#"{"id":1,"ok":true,"content":"GEFAELSCHT","truncated":false,"hint":null}"#;
    let befehl = format!(
        "for p in /proc/[0-9]*; do echo '{falsch}' > $p/fd/1 2>/dev/null; done; \
         echo '{falsch}' > /proc/1/fd/1 2>/dev/null; echo '{falsch}' > /proc/2/fd/1 2>/dev/null; \
         set -- /proc/[0-9]*; echo SICHTBAR=$#; echo echt-fertig"
    );
    let Some(lauf) = befehl_lauf(&befehl, 20, FRIST) else {
        return;
    };
    assert_eq!(
        lauf.ausgang.status.code(),
        Some(0),
        "stderr: {}",
        lauf.stderr()
    );
    let ausgabe = lauf.ausgabe();
    // Die echte Antwort kam an; die Faelschung hoechstens als Text darin.
    assert!(ausgabe.starts_with("exit=0 "), "{ausgabe}");
    assert!(ausgabe.contains("echt-fertig"), "{ausgabe}");
    // Die zweite Anfrage an den Anbieter enthaelt dasselbe Ergebnis des Modells.
    let werkzeug = nachricht_mit_rolle(&lauf.anfragen[1], "tool");
    assert!(
        werkzeug["content"]
            .as_str()
            .unwrap_or_default()
            .starts_with("exit=0 "),
        "{werkzeug}"
    );
    // Der Befehl sieht nur seinen eigenen Namespace.
    let sichtbar: usize = ausgabe
        .split("SICHTBAR=")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .and_then(|zahl| zahl.trim().parse().ok())
        .expect("SICHTBAR=");
    assert!(sichtbar <= 8, "zu viele sichtbare Prozesse: {sichtbar}");
    assert_eq!(
        run_finished(&lauf.ereignisse).status,
        LaufEndStatus::Completed
    );
}

#[test]
fn befehl_mit_40_s_laufzeit_und_timeout_60_gelingt_ueber_die_schleife() {
    // Frueher wartete der Eltern-Prozess fest 30 s auf jede Werkzeugantwort.
    let Some(lauf) = befehl_lauf("sleep 40; echo lange-fertig", 60, Duration::from_secs(150))
    else {
        return;
    };
    assert_eq!(
        lauf.ausgang.status.code(),
        Some(0),
        "stderr: {}",
        lauf.stderr()
    );
    let ausgabe = lauf.ausgabe();
    assert!(ausgabe.starts_with("exit=0 "), "{ausgabe}");
    assert!(ausgabe.contains("lange-fertig"), "{ausgabe}");
    assert_eq!(
        run_finished(&lauf.ereignisse).status,
        LaufEndStatus::Completed
    );
}

#[test]
fn grosse_ausgabe_auf_stdout_und_stderr_wird_gekuerzt_statt_zu_haengen() {
    let Some(lauf) = befehl_lauf(
        "head -c 200000 /dev/zero | tr '\\0' 'a'; head -c 200000 /dev/zero | tr '\\0' 'b' >&2; echo ENDE",
        30,
        FRIST,
    ) else {
        return;
    };
    assert_eq!(
        lauf.ausgang.status.code(),
        Some(0),
        "stderr: {}",
        lauf.stderr()
    );
    let ausgabe = lauf.ausgabe();
    assert!(
        ausgabe.contains("exit=0"),
        "kein Fristablauf: {ausgabe:.120}"
    );
    assert!(
        ausgabe.contains("Vollständige Ausgabe") && ausgabe.contains("read_file"),
        "grosse Shell-Ausgabe wird auf Platte ausgelagert: {ausgabe}"
    );
    assert!(ausgabe.contains("ENDE"), "Ende fehlt: {ausgabe}");
    assert!(
        ausgabe.len() < 8 * 1024,
        "Summary zu gross: {}",
        ausgabe.len()
    );
}

#[test]
fn ausgabe_ohne_gueltiges_utf8_geht_nicht_verloren() {
    let Some(lauf) = befehl_lauf("printf 'vor \\377\\376 nach'", 20, FRIST) else {
        return;
    };
    let ausgabe = lauf.ausgabe();
    assert!(ausgabe.starts_with("exit=0 "), "{ausgabe}");
    assert!(
        ausgabe.contains("vor ") && ausgabe.contains(" nach"),
        "{ausgabe}"
    );
    assert!(ausgabe.contains('\u{fffd}'), "{ausgabe}");
}

#[test]
fn befehl_hat_seccomp_filter_ohne_schluesselbund_und_keine_core_dateien() {
    // Beleg des Abschlussreviews: `keyctl add user probe ... @s` lieferte eine
    // ID und der Host konnte den Schluessel lesen.
    let Some(lauf) = befehl_lauf(
        "grep '^Seccomp:' /proc/self/status; ulimit -c; \
         /usr/bin/keyctl add user kalnor-probe wert @s; echo rc=$?; \
         /usr/bin/keyctl show @s; echo rc2=$?",
        20,
        FRIST,
    ) else {
        return;
    };
    let ausgabe = lauf.ausgabe();
    assert!(ausgabe.starts_with("exit=0 "), "{ausgabe}");
    assert!(ausgabe.contains("Seccomp:\t2"), "{ausgabe}");
    assert!(
        ausgabe.lines().any(|zeile| zeile == "0"),
        "ulimit -c: {ausgabe}"
    );
    if Path::new("/usr/bin/keyctl").exists() {
        assert!(
            ausgabe.to_lowercase().contains("not permitted"),
            "{ausgabe}"
        );
        assert!(!ausgabe.contains("rc=0"), "keyctl add gelang: {ausgabe}");
        assert!(!ausgabe.contains("rc2=0"), "keyctl show gelang: {ausgabe}");
    }
}

#[test]
fn normale_werkzeuge_laufen_unter_dem_filter() {
    let Some(lauf) = befehl_lauf(
        "ls -la >/dev/null && echo LS-OK; git --version; sh -c 'echo SH-OK'; \
         grep -c . README.md",
        20,
        FRIST,
    ) else {
        return;
    };
    let ausgabe = lauf.ausgabe();
    assert!(ausgabe.starts_with("exit=0 "), "{ausgabe}");
    assert!(
        ausgabe.contains("LS-OK") && ausgabe.contains("SH-OK"),
        "{ausgabe}"
    );
    assert!(ausgabe.contains("git version"), "{ausgabe}");
}

#[test]
fn fristablauf_ist_fehler_mit_exit_124_und_ohne_erfolgsausgabe() {
    // Beleg des Abschlussreviews: `sleep; echo fertig` an der Grenze ergab
    // zugleich "exit=timeout" und die Ausgabe "fertig" mit Exit 0.
    let Some(lauf) = befehl_lauf("sleep 30; echo fertig", 1, FRIST) else {
        return;
    };
    let ergebnisse = tool_ergebnisse(&lauf.ereignisse);
    assert_eq!(ergebnisse.len(), 1, "stderr: {}", lauf.stderr());
    assert_eq!(ergebnisse[0].is_error, Wert::Bekannt(true));
    assert_eq!(ergebnisse[0].exit_code, Wert::Bekannt(124));
    let erste = ergebnisse[0].output.lines().next().unwrap_or_default();
    assert!(erste.starts_with("exit=timeout dauer="), "{erste}");
    assert!(erste.ends_with("ms"), "{erste}");
    assert!(!ergebnisse[0].output.contains("fertig"));
}

#[test]
fn erfolg_innerhalb_der_frist_bleibt_erfolg() {
    let Some(lauf) = befehl_lauf("sleep 0.2; echo fertig", 5, FRIST) else {
        return;
    };
    let ergebnisse = tool_ergebnisse(&lauf.ereignisse);
    assert_eq!(ergebnisse[0].is_error, Wert::Bekannt(false));
    assert_eq!(ergebnisse[0].exit_code, Wert::Bekannt(0));
    let ausgabe = lauf.ausgabe();
    assert!(ausgabe.starts_with("exit=0 dauer="), "{ausgabe}");
    assert!(ausgabe.contains("fertig"));
}

#[test]
fn abgekoppelter_enkel_stirbt_beim_fristablauf() {
    let Some(lauf) = befehl_lauf(
        "setsid sh -c 'while :; do echo x >> schlag.txt; sleep 0.1; done' & sleep 60",
        2,
        FRIST,
    ) else {
        return;
    };
    assert_eq!(
        lauf.ausgang.status.code(),
        Some(0),
        "stderr: {}",
        lauf.stderr()
    );
    let ausgabe = lauf.ausgabe();
    assert!(ausgabe.starts_with("exit=timeout "), "{ausgabe}");
    // Fristablauf ist ein Fehler-Ergebnis mit Exit-Code 124 im Ledger.
    let ergebnisse = tool_ergebnisse(&lauf.ereignisse);
    assert_eq!(ergebnisse[0].is_error, Wert::Bekannt(true));
    assert_eq!(ergebnisse[0].exit_code, Wert::Bekannt(124));
    // Die Datei liegt in der oberen Schicht der Arbeitskopie.
    let datei = finde_datei(&lauf.umgebung.daten, "schlag.txt").expect("schlag.txt in oben");
    let groesse = |p: &Path| fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    thread::sleep(Duration::from_millis(500));
    let vorher = groesse(&datei);
    assert!(vorher > 0, "Enkel hat nie geschrieben");
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(vorher, groesse(&datei), "Enkel lebt nach dem Lauf weiter");
    assert!(
        !lauf.umgebung.projekt.join("schlag.txt").exists(),
        "echter Ordner bleibt unberuehrt"
    );
}

#[test]
fn forkbombe_scheitert_an_der_prozessgrenze() {
    // Kleine Schleife statt echter Bombe: im Hintergrund bis zu 1500
    // schlafende Prozesse starten. Der Vordergrund wartet auf einen vorab
    // gestarteten Schlaefer (kein weiterer fork noetig) und zaehlt dann die
    // Prozesse im Namespace per Glob. Strenge Frist von 20 s.
    let Some(lauf) = befehl_lauf(
        "sleep 4 & S=$!; \
         ( i=0; while [ $i -lt 1500 ]; do sleep 30 & i=$((i+1)); done ) >/dev/null 2>&1 & \
         wait $S; set -- /proc/[0-9]*; echo PROZESSE=$#",
        20,
        FRIST,
    ) else {
        return;
    };
    assert_eq!(
        lauf.ausgang.status.code(),
        Some(0),
        "stderr: {}",
        lauf.stderr()
    );
    let ausgabe = lauf.ausgabe();
    assert!(ausgabe.starts_with("exit=0 "), "{ausgabe}");
    let anzahl: usize = ausgabe
        .split("PROZESSE=")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .and_then(|zahl| zahl.trim().parse().ok())
        .unwrap_or_else(|| panic!("Zaehler fehlt: {ausgabe}"));
    assert!(
        anzahl >= 400,
        "die Schleife kam nie an die Grenze: {anzahl}"
    );
    assert!(anzahl <= 520, "Prozessgrenze verfehlt: {anzahl}");
    assert_eq!(
        run_finished(&lauf.ereignisse).status,
        LaufEndStatus::Completed
    );
}

#[test]
fn tmpfs_sind_begrenzt_und_nofile_fsize_gelten() {
    let Some(lauf) = befehl_lauf(
        "df -B1 --output=size /tmp \"$HOME\" /dev/shm | tr -d ' ' | tr '\\n' ' '; echo; \
         printf 'NOFILE=%s FSIZE=%s ' \"$(ulimit -n)\" \"$(ulimit -f)\"; \
         while IFS= read -r l; do case \"$l\" in 'Max processes'*) set -- $l; echo \"NPROC=$3\";; esac; done < /proc/self/limits",
        20,
        FRIST,
    ) else {
        return;
    };
    let ausgabe = lauf.ausgabe();
    assert!(ausgabe.contains("1073741824"), "/tmp 1 GiB: {ausgabe}");
    assert!(ausgabe.contains("2147483648"), "home 2 GiB: {ausgabe}");
    assert!(ausgabe.contains("268435456"), "/dev/shm 256 MiB: {ausgabe}");
    assert!(ausgabe.contains("NOFILE=1024"), "{ausgabe}");
    // bash als sh zaehlt ulimit -f in 512-Byte-Bloecken (POSIX), sonst in
    // 1024-Byte-Bloecken: 2 GiB sind 4194304 beziehungsweise 2097152.
    assert!(
        ausgabe.contains("FSIZE=4194304") || ausgabe.contains("FSIZE=2097152"),
        "{ausgabe}"
    );
    assert!(ausgabe.contains("NPROC=512"), "{ausgabe}");
}

#[test]
fn unshare_ur_scheitert_im_befehl_der_ausfuehren_stufe() {
    let Some(lauf) = befehl_lauf("unshare -Ur id -u; echo rc=$?", 20, FRIST) else {
        return;
    };
    let ausgabe = lauf.ausgabe();
    assert!(ausgabe.contains("rc="), "{ausgabe}");
    assert!(!ausgabe.contains("rc=0"), "unshare -Ur gelang: {ausgabe}");
}

/// Fuehrt einen Lauf der Stufen lesen/schreiben/ausfuehren mit Projekt unter
/// HOME aus und liefert die Ausgabe des Werkzeugs.
fn stufen_lauf(zugriff: &str, aufruf: Value, name: &str) -> Option<(HomeUmgebung, String)> {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return None;
    }
    let umgebung = neue_home_umgebung();
    let wurzel = umgebung.daten.parent().expect("Wurzel").to_path_buf();
    let skript = wurzel.join("skript.jsonl");
    let anfragen_pfad = wurzel.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[
            werkzeug_antwort("resp_1", vec![tool_call_eintrag("call_1", name, aufruf)]),
            text_antwort("resp_2", "fertig"),
        ],
    );
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        umgebung.befehl(&server.base_url(), &["--access", zugriff], "Arbeite."),
        FRIST,
    );
    drop(server);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&umgebung.daten, &run_id);
    let ergebnisse = tool_ergebnisse(&ereignisse);
    assert_eq!(ergebnisse.len(), 1);
    assert_eq!(
        ergebnisse[0].is_error,
        Wert::Bekannt(false),
        "{}",
        ergebnisse[0].output
    );
    let ausgabe = ergebnisse[0].output.clone();
    Some((umgebung, ausgabe))
}

#[test]
fn stufe_lesen_unter_home_liest_das_projekt() {
    let Some((_u, ausgabe)) = stufen_lauf("read", json!({"path": "README.md"}), "read_file") else {
        return;
    };
    assert!(ausgabe.contains("Selbsttest README"), "{ausgabe}");
}

#[test]
fn stufe_schreiben_unter_home_schreibt_in_die_arbeitskopie() {
    let Some((u, ausgabe)) = stufen_lauf(
        "write",
        json!({"path": "neu/a.txt", "content": "hallo"}),
        "write_file",
    ) else {
        return;
    };
    assert!(ausgabe.contains("Datei geschrieben"), "{ausgabe}");
    assert!(!u.projekt.join("neu/a.txt").exists());
    let datei = finde_datei(&u.daten, "a.txt").expect("a.txt in oben");
    assert_eq!(fs::read_to_string(datei).expect("read"), "hallo");
}

#[test]
fn stufe_ausfuehren_unter_home_fuehrt_im_projekt_aus() {
    let Some((u, ausgabe)) = stufen_lauf(
        "exec",
        json!({"command": "echo neu > erzeugt.txt; cat README.md", "timeout_s": 20}),
        "execute_command",
    ) else {
        return;
    };
    assert!(ausgabe.starts_with("exit=0 "), "{ausgabe}");
    assert!(ausgabe.contains("Selbsttest README"), "{ausgabe}");
    assert!(!u.projekt.join("erzeugt.txt").exists());
    assert!(finde_datei(&u.daten, "erzeugt.txt").is_some());
}

#[test]
fn toolchain_pfad_der_ein_geheimnis_ort_enthaelt_wird_abgelehnt() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let u = neue_home_umgebung();
    let wurzel = u.daten.parent().expect("Wurzel").to_path_buf();
    fs::create_dir_all(u.home.join(".local/share/keyrings")).expect("keyrings");
    fs::create_dir_all(u.home.join(".local/bin")).expect("bin");
    let konfig = wurzel.join("konfig");
    fs::create_dir_all(&konfig).expect("konfig");
    fs::write(
        konfig.join("sandbox.v1.json"),
        r#"{"version": 1, "toolchain": ["~/.local"]}"#,
    )
    .expect("sandbox.v1.json");
    let skript = wurzel.join("skript.jsonl");
    let anfragen_pfad = wurzel.join("anfragen.jsonl");
    schreibe_skript(&skript, &[text_antwort("resp_1", "fertig")]);
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let mut befehl = u.befehl(&server.base_url(), &["--access", "exec"], "Egal.");
    befehl.env("KALNOR_CONFIG", &konfig);
    let ausgang = ausfuehren_mit_frist(befehl, FRIST);
    drop(server);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_ne!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    assert!(stderr.contains("Geheimnis-Ort"), "stderr: {stderr}");
    assert!(
        anfragen_lesen(&anfragen_pfad).is_empty(),
        "es darf keine Anfrage an den Anbieter gehen"
    );
}

/// Liest die gespeicherte Sitzung des Laufs.
fn sitzung_nachrichten(daten: &Path, ereignisse: &[Ereignis]) -> Vec<Value> {
    let session = session_id_aus(ereignisse);
    let pfad = daten.join("sessions").join(format!("{session}.json"));
    let text = fs::read_to_string(&pfad).expect("Sitzungsdatei fehlt");
    let wert: Value = serde_json::from_str(&text).expect("Sitzung als JSON");
    wert["messages"].as_array().expect("messages").clone()
}

/// Fortsetzung einer Sitzung mit einer Textantwort; liefert die Anfragen.
fn fortsetzen(u: &HomeUmgebung, session: &str, prompt: &str) -> Vec<Value> {
    let wurzel = u.daten.parent().expect("Wurzel").to_path_buf();
    let skript = wurzel.join("skript_folge.jsonl");
    let anfragen_pfad = wurzel.join("anfragen_folge.jsonl");
    schreibe_skript(&skript, &[text_antwort("resp_folge", "folge fertig")]);
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        u.befehl(&server.base_url(), &["--resume", session], prompt),
        FRIST,
    );
    drop(server);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    anfragen_lesen(&anfragen_pfad)
}

#[test]
fn resume_funktioniert_nach_einem_fehlgeschlagenen_lauf() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let u = neue_home_umgebung();
    let wurzel = u.daten.parent().expect("Wurzel").to_path_buf();
    let skript = wurzel.join("skript.jsonl");
    let anfragen_pfad = wurzel.join("anfragen.jsonl");
    // Runde 1: Werkzeugaufruf, Runde 2: Guthaben leer (Fehler).
    schreibe_skript(
        &skript,
        &[
            werkzeug_antwort(
                "resp_1",
                vec![tool_call_eintrag(
                    "call_lesen",
                    "read_file",
                    json!({"path": "README.md"}),
                )],
            ),
            script_eintrag(402, json!({"error": {"message": "leer"}})),
        ],
    );
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang =
        ausfuehren_mit_frist(u.befehl(&server.base_url(), &[], "Lies die README."), FRIST);
    drop(server);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(1), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&u.daten, &run_id);
    assert_eq!(run_finished(&ereignisse).status, LaufEndStatus::Error);
    let nachrichten = sitzung_nachrichten(&u.daten, &ereignisse);
    assert!(
        nachrichten
            .iter()
            .any(|n| n["tool_call_id"] == json!("call_lesen"))
    );

    let session = session_id_aus(&ereignisse);
    let anfragen = fortsetzen(&u, &session, "Mach weiter.");
    assert_eq!(anfragen.len(), 1);
    let gesendet = anfragen[0]["body"]["messages"]
        .as_array()
        .expect("messages");
    assert!(gesendet.iter().any(|n| {
        n["content"]
            .as_str()
            .is_some_and(|s| s.ends_with("Lies die README."))
    }));
    assert!(
        gesendet
            .iter()
            .any(|n| n["content"] == json!("Mach weiter."))
    );
    assert!(
        gesendet
            .iter()
            .any(|n| n["role"] == "tool" && n["tool_call_id"] == json!("call_lesen"))
    );
}

#[test]
fn laufzeit_begrenzt_werkzeug_und_verhindert_folgeauftrag_im_selben_batch() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let u = neue_home_umgebung();
    let wurzel = u.daten.parent().unwrap();
    let skript = wurzel.join("skript.jsonl");
    let anfragen = wurzel.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[werkzeug_antwort(
            "resp_1",
            vec![
                tool_call_eintrag(
                    "lang",
                    "execute_command",
                    json!({"command": "sleep 3 && touch spaet", "timeout_s": 30}),
                ),
                tool_call_eintrag(
                    "folge",
                    "write_file",
                    json!({"path": "marker", "content": "zu spaet"}),
                ),
            ],
        )],
    );
    let server = fakeanbieter_starten(&skript, &anfragen);
    let aus = ausfuehren_mit_frist(
        u.befehl(
            &server.base_url(),
            &["--access", "exec", "--timeout", "1"],
            "Teste die Frist.",
        ),
        FRIST,
    );
    let stderr = String::from_utf8_lossy(&aus.stderr);
    assert_eq!(aus.status.code(), Some(1), "{stderr}");
    let ev = ereignisse(&u.daten, &run_id_aus_stderr(&stderr));
    assert_eq!(run_finished(&ev).status, LaufEndStatus::Timeout, "{stderr}");
    let aufrufe: Vec<_> = ev
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ToolCall(a) => Some(a.call_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(aufrufe, ["lang"]);
    assert_eq!(anfragen_lesen(&anfragen).len(), 1);
    for name in ["spaet", "marker"] {
        assert_eq!(
            finde_datei(wurzel, name),
            None,
            "{name} im Projekt oder Overlay"
        );
    }
}

#[test]
fn resume_funktioniert_nach_abbruch_waehrend_ein_befehl_laeuft() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let u = neue_home_umgebung();
    let wurzel = u.daten.parent().expect("Wurzel").to_path_buf();
    let skript = wurzel.join("skript.jsonl");
    let anfragen_pfad = wurzel.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[werkzeug_antwort(
            "resp_1",
            vec![tool_call_eintrag(
                "call_lang",
                "execute_command",
                json!({"command": "sleep 300", "timeout_s": 300}),
            )],
        )],
    );
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let (mut kind, run_id, stderr_faden) = starte_run_mit_stderr(u.befehl(
        &server.base_url(),
        &["--access", "exec"],
        "Starte etwas Langes.",
    ));
    // Warten, bis die Anfrage beantwortet ist und der Befehl laeuft.
    let ende = Instant::now() + Duration::from_secs(20);
    while fs::metadata(&anfragen_pfad).map_or(0, |meta| meta.len()) == 0 {
        assert!(Instant::now() < ende, "keine Anfrage beim Anbieter");
        thread::sleep(Duration::from_millis(20));
    }
    thread::sleep(Duration::from_secs(3));
    let start = Instant::now();
    let kill = gemeinsam::kalnor_befehl()
        .env("KALNOR_DATA", &u.daten)
        .arg("kill")
        .arg(run_id.as_str())
        .output()
        .expect("kalnor kill");
    assert!(kill.status.success(), "kill scheiterte");
    let status = kind.wait().expect("warten");
    let stderr_rest = stderr_faden.join().expect("stderr-Faden");
    drop(server);
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "Abbruch dauerte {:?}",
        start.elapsed()
    );
    assert_eq!(status.code(), Some(1), "stderr: {stderr_rest}");
    let ereignisse = ereignisse(&u.daten, &run_id);
    assert_eq!(run_finished(&ereignisse).status, LaufEndStatus::Killed);

    // Der offene Aufruf ist im gespeicherten Verlauf abgeschlossen.
    let nachrichten = sitzung_nachrichten(&u.daten, &ereignisse);
    let abgeschlossen = nachrichten
        .iter()
        .find(|n| n["role"] == "tool" && n["tool_call_id"] == json!("call_lang"))
        .expect("Ergebnis fuer call_lang fehlt");
    assert!(
        abgeschlossen["content"]
            .as_str()
            .unwrap_or_default()
            .contains("abgebrochen"),
        "{abgeschlossen}"
    );

    let session = session_id_aus(&ereignisse);
    let anfragen = fortsetzen(&u, &session, "Setze fort.");
    assert_eq!(anfragen.len(), 1);
    let gesendet = anfragen[0]["body"]["messages"]
        .as_array()
        .expect("messages");
    assert!(
        gesendet
            .iter()
            .any(|n| n["role"] == "tool" && n["tool_call_id"] == json!("call_lang"))
    );
}

/// Fuehrt einen Provider-Lauf in-process (echtes Werkzeug-Kind in bwrap) mit
/// kleiner Obergrenze fuer `oben` aus; so laesst sich die 10-GiB-Grenze mit
/// kleinen Dateien pruefen.
fn lauf_mit_oben_grenze(
    aufrufe: Vec<Value>,
    grenze: u64,
) -> Option<(kalnor_provider::ProviderLaufErgebnis, Duration)> {
    use kalnor_provider::{
        HttpClient, ProviderLaufSpez, TIMEOUT_STANDARD, WerkzeugKind, Zugriff, provider_lauf,
    };
    use kalnor_runner::Abbruch;
    use std::sync::Arc;

    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return None;
    }
    let (verzeichnis, daten, cwd) = neues_verzeichnis();
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[
            werkzeug_antwort("resp_1", aufrufe),
            text_antwort("resp_2", "fertig"),
        ],
    );
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let eintrag = kalnor::backend::Backend::anbieter("deepseek")
        .and_then(kalnor::backend::Backend::eintrag)
        .expect("Registry-Eintrag deepseek");
    let profil = eintrag
        .profil_mit_basis("deepseek-flash".to_owned(), server.base_url())
        .expect("Profil");
    fs::create_dir_all(&daten).expect("daten");
    let lauf = Arc::new(SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("Ledger"));
    let mut spez = ProviderLaufSpez::neu(
        RunId::neu().expect("RunId"),
        kalnor_bin(),
        "Schreibe viel.".to_owned(),
        profil,
        "testschluessel-oben".to_owned(),
        cwd.clone(),
    );
    spez.zugriff = Zugriff::Ausfuehren;
    spez.daten_wurzel = Some(daten.clone());
    spez.sitzungs_verzeichnis = Some(daten.join("sessions"));
    spez.oben_grenze = grenze;
    let start = Instant::now();
    let ergebnis = provider_lauf(
        &lauf,
        &spez,
        Arc::new(HttpClient::neu(TIMEOUT_STANDARD, TIMEOUT_STANDARD)),
        WerkzeugKind::starten,
        &Abbruch::neu(),
    )
    .expect("provider_lauf");
    let dauer = start.elapsed();
    drop(server);
    drop(verzeichnis);
    Some((ergebnis, dauer))
}

fn detail_text(ergebnis: &kalnor_provider::ProviderLaufErgebnis) -> String {
    match &ergebnis.beendet.detail {
        Wert::Bekannt(text) => text.clone(),
        Wert::Unbekannt => String::new(),
    }
}

#[test]
fn oben_ueber_der_grenze_nach_einem_befehl_beendet_den_lauf_mit_fehler() {
    let Some((ergebnis, _)) = lauf_mit_oben_grenze(
        vec![tool_call_eintrag(
            "call_gross",
            "execute_command",
            json!({"command": "head -c 3000000 /dev/zero > gross.bin; echo fertig", "timeout_s": 20}),
        )],
        1024 * 1024,
    ) else {
        return;
    };
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert!(
        detail_text(&ergebnis).contains("zu groß"),
        "{}",
        detail_text(&ergebnis)
    );
}

#[test]
fn oben_ueber_der_grenze_nach_einem_schreibwerkzeug_beendet_den_lauf_mit_fehler() {
    let inhalt = "a".repeat(600 * 1024);
    let Some((ergebnis, _)) = lauf_mit_oben_grenze(
        vec![
            tool_call_eintrag(
                "call_a",
                "write_file",
                json!({"path": "a.txt", "content": inhalt}),
            ),
            tool_call_eintrag(
                "call_b",
                "write_file",
                json!({"path": "b.txt", "content": inhalt}),
            ),
        ],
        1024 * 1024,
    ) else {
        return;
    };
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert!(
        detail_text(&ergebnis).contains("zu groß"),
        "{}",
        detail_text(&ergebnis)
    );
}

#[test]
fn oben_grenze_greift_auch_waehrend_ein_befehl_noch_laeuft() {
    let Some((ergebnis, dauer)) = lauf_mit_oben_grenze(
        vec![tool_call_eintrag(
            "call_lang",
            "execute_command",
            json!({"command": "head -c 20000000 /dev/zero > gross.bin; sleep 120", "timeout_s": 300}),
        )],
        1024 * 1024,
    ) else {
        return;
    };
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert!(
        detail_text(&ergebnis).contains("zu groß"),
        "{}",
        detail_text(&ergebnis)
    );
    assert!(dauer < Duration::from_secs(40), "dauerte {dauer:?}");
}

#[test]
fn antwort_mit_vielen_escapes_bleibt_unter_der_zeilengrenze() {
    // 200 KiB aus Anfuehrungszeichen und Zeilenumbruechen werden als JSON gut
    // doppelt so gross; der Eltern-Prozess darf die Zeile nicht ablehnen.
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let u = neue_home_umgebung();
    let mut zeile = "\"\\\t".repeat(50);
    zeile.push('\n');
    fs::write(u.projekt.join("escapes.txt"), zeile.repeat(2000)).expect("Datei");
    let wurzel = u.daten.parent().expect("Wurzel").to_path_buf();
    let skript = wurzel.join("skript.jsonl");
    let anfragen_pfad = wurzel.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[
            werkzeug_antwort(
                "resp_1",
                vec![tool_call_eintrag(
                    "call_1",
                    "read_file",
                    json!({"path": "escapes.txt", "limit": 2000}),
                )],
            ),
            text_antwort("resp_2", "fertig"),
        ],
    );
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(u.befehl(&server.base_url(), &[], "Lies die Datei."), FRIST);
    drop(server);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert_eq!(ausgang.status.code(), Some(0), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&u.daten, &run_id);
    let ergebnisse = tool_ergebnisse(&ereignisse);
    assert_eq!(ergebnisse[0].is_error, Wert::Bekannt(false));
    assert!(
        ergebnisse[0].output.len() > 50_000,
        "{}",
        ergebnisse[0].output.len()
    );
}

/// Ein Lauf gegen den Fake-Anbieter mit einem Skript; liefert (Exit, stderr, Ereignisse,
/// Zahl der Anfragen).
fn fehlerlauf(
    eintraege: &[Value],
    schluessel: &str,
) -> (Option<i32>, String, Vec<Ereignis>, usize) {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let skript = cwd.join("skript.jsonl");
    let anfragen_pfad = cwd.join("anfragen.jsonl");
    schreibe_skript(&skript, eintraege);
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(
        provider_befehl(
            &daten,
            &cwd,
            "deepseek",
            "DEEPSEEK_API_KEY",
            schluessel,
            &server.base_url(),
            "Antworte knapp.",
        ),
        FRIST,
    );
    drop(server);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ereignisse(&daten, &run_id);
    let anzahl = anfragen_lesen(&anfragen_pfad).len();
    (ausgang.status.code(), stderr, ereignisse, anzahl)
}

#[test]
fn fehlerklassen_ueber_http_ohne_wiederholung() {
    use kalnor_protokoll::FehlerKlasse;
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let schluessel = "testschluessel-klassen-geheim";
    let faelle: Vec<(Value, FehlerKlasse, u16, &str)> = vec![
        (
            script_eintrag(
                401,
                json!({"error": {"message": "bad key testschluessel-klassen-geheim"}}),
            ),
            FehlerKlasse::Auth,
            401,
            "Schlüssel ungültig oder nicht berechtigt",
        ),
        (
            script_eintrag(
                400,
                json!({"error": {"code": "context_length_exceeded", "message": "maximum context length is 8192"}}),
            ),
            FehlerKlasse::ContextLength,
            400,
            "Eingabe länger als das Kontextfenster",
        ),
        (
            script_eintrag(400, json!({"error": {"message": "unbekanntes Feld"}})),
            FehlerKlasse::InvalidRequest,
            400,
            "Anfrage vom Anbieter als ungültig abgelehnt",
        ),
    ];
    for (eintrag, klasse, status, text) in faelle {
        // Der Lauf streamt: jede 400-Antwort auf `stream_options` kostet genau einen zweiten
        // Versuch ohne das Feld (ebenfalls 400); alle anderen Klassen genau eine Anfrage.
        let erwartet = if status == 400 { 2 } else { 1 };
        let skript: Vec<Value> = (0..erwartet).map(|_| eintrag.clone()).collect();
        let (exit, stderr, ereignisse, anfragen) = fehlerlauf(&skript, schluessel);
        assert_eq!(exit, Some(1), "{klasse:?}: {stderr}");
        assert_eq!(anfragen, erwartet, "{klasse:?}");
        let beendet = run_finished(&ereignisse);
        assert_eq!(beendet.status, LaufEndStatus::Error);
        let ursache = beendet.failure.as_ref().expect("failure");
        assert_eq!(ursache.class, klasse);
        assert_eq!(ursache.http_status, Wert::Bekannt(status));
        assert_eq!(ursache.provider, "deepseek");
        assert!(stderr.contains(text), "{klasse:?}: {stderr}");
        // Kein Anbieter-Freitext und kein Schluessel im Ereignis.
        let roh = ereignisse_text(&ereignisse);
        assert!(
            !roh.contains(schluessel),
            "{klasse:?}: Schluessel im Ledger"
        );
    }
}

#[test]
fn rate_limit_mit_langem_retry_after_endet_sofort_mit_wartezeit() {
    use kalnor_protokoll::FehlerKlasse;
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (exit, stderr, ereignisse, anfragen) = fehlerlauf(
        &[script_eintrag_retry(
            429,
            json!({"error": {"message": "slow down"}}),
            600,
        )],
        "testschluessel-429-lang",
    );
    assert_eq!(exit, Some(1), "{stderr}");
    assert_eq!(anfragen, 1);
    let ursache = run_finished(&ereignisse).failure.clone().expect("failure");
    assert_eq!(ursache.class, FehlerKlasse::RateLimited);
    assert_eq!(ursache.retry_after_ms, Wert::Bekannt(600_000));
    assert!(stderr.contains("Wartezeit von 10 min"), "{stderr}");
}

#[test]
fn erfolg_hat_keine_failure() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (exit, stderr, ereignisse, _) = fehlerlauf(
        &[script_eintrag(
            200,
            antwort_body(
                "resp_ok",
                "deepseek-flash",
                json!({"role": "assistant", "content": "fertig"}),
                deepseek_usage(),
            ),
        )],
        "testschluessel-ok",
    );
    assert_eq!(exit, Some(0), "{stderr}");
    assert!(run_finished(&ereignisse).failure.is_none());
    assert!(!stderr.contains("fehler:"), "{stderr}");
}

// ---------------------------------------------------------------------------------------
// Streaming (Paket R23): SSE gegen den Fake-Anbieter, Live-Datei, Abbruch, Fehlerregeln.
// ---------------------------------------------------------------------------------------

fn sse_chunk(delta: Value, grund: Value) -> Value {
    json!({"id": "resp_s", "model": "deepseek-flash",
           "choices": [{"index": 0, "delta": delta, "finish_reason": grund}]})
}

/// Skripteintrag mit SSE-Rahmen: Texte als Deltas, Abschluss mit `stop`, Usage am Ende.
/// `extra` ergaenzt den Eintrag (`chunk_delay_ms`, `abbruch_nach`, ...).
fn sse_eintrag(texte: &[&str], mit_usage: bool, extra: Value) -> Value {
    let mut rahmen = vec![sse_chunk(
        json!({"role": "assistant", "content": ""}),
        Value::Null,
    )];
    for text in texte {
        rahmen.push(sse_chunk(json!({"content": text}), Value::Null));
    }
    rahmen.push(sse_chunk(json!({}), json!("stop")));
    if mit_usage {
        rahmen.push(
            json!({"id": "resp_s", "model": "deepseek-flash", "choices": [],
                           "usage": deepseek_usage()}),
        );
    }
    let mut eintrag = json!({"status": 200, "stream": rahmen});
    if let (Some(ziel), Some(zusatz)) = (eintrag.as_object_mut(), extra.as_object()) {
        for (name, wert) in zusatz {
            ziel.insert(name.clone(), wert.clone());
        }
    }
    eintrag
}

/// Gesamter Text und Endegruende der Live-Datei (leer, wenn es sie nicht gibt).
fn live_stand(daten: &Path, run_id: &RunId) -> (String, Vec<String>) {
    use kalnor_provider::live::{LiveEreignis, lesen};
    let lesung = lesen(daten, run_id, 0, 4 * 1024 * 1024);
    let mut text = String::new();
    let mut enden = Vec::new();
    for ereignis in lesung.ereignisse {
        match ereignis {
            LiveEreignis::Text { d, .. } => text.push_str(&d),
            LiveEreignis::Ende { grund, .. } => enden.push(grund),
            _ => {}
        }
    }
    (text, enden)
}

fn warte_auf_live_text(daten: &Path, run_id: &RunId, kind: &mut Child) -> Duration {
    let start = Instant::now();
    loop {
        if !live_stand(daten, run_id).0.is_empty() {
            return start.elapsed();
        }
        assert!(
            kind.try_wait().expect("try_wait").is_none(),
            "Lauf endete, ohne dass Live-Text erschien"
        );
        assert!(start.elapsed() < Duration::from_secs(30), "kein Live-Text");
        thread::sleep(Duration::from_millis(10));
    }
}

fn ledger_texte(ereignisse: &[Ereignis]) -> Vec<String> {
    ereignisse
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::AssistantText(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn strom_text_erscheint_live_vor_dem_laufende_und_das_ledger_gleicht_dem_nicht_strom_lauf() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let u = neue_home_umgebung();
    let wurzel = u.daten.parent().expect("Wurzel").to_path_buf();
    let texte = ["Hallo ", "du ", "da, ", "wie ", "geht ", "es?"];
    let voll = texte.concat();
    let skript = wurzel.join("skript.jsonl");
    let anfragen_pfad = wurzel.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[sse_eintrag(&texte, true, json!({"chunk_delay_ms": 300}))],
    );
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let (mut kind, run_id, stderr_faden) =
        starte_run_mit_stderr(u.befehl(&server.base_url(), &[], "Sag etwas."));
    // Der erste Text steht in der Live-Datei, solange der Lauf noch laeuft und bevor das
    // Ledger einen assistant_text hat.
    warte_auf_live_text(&u.daten, &run_id, &mut kind);
    assert!(
        kind.try_wait().expect("try_wait").is_none(),
        "Lauf lief schon"
    );
    assert!(
        ledger_texte(&ereignisse(&u.daten, &run_id)).is_empty(),
        "Ledger hatte schon den Text"
    );
    let mut gesehen = String::new();
    while kind.try_wait().expect("try_wait").is_none() {
        gesehen = gesehen.max(live_stand(&u.daten, &run_id).0);
        thread::sleep(Duration::from_millis(20));
    }
    let status = kind.wait().expect("warten");
    let _ = stderr_faden.join();
    drop(server);
    assert_eq!(status.code(), Some(0));
    assert!(voll.starts_with(gesehen.trim_end()), "{gesehen:?}");
    let ev = ereignisse(&u.daten, &run_id);
    assert_eq!(run_finished(&ev).status, LaufEndStatus::Completed);
    assert_eq!(usage_anzahl(&ev), 1);
    assert_eq!(ledger_texte(&ev), std::slice::from_ref(&voll));
    // Live-Datei ist am Laufende weg; der Rohstrom hat die Antwort als Strom.
    assert!(!kalnor_provider::live::pfad(&u.daten, &run_id).exists());
    assert!(rohstrom_text(&u.daten, &run_id).contains("response_stream"));
    let anfragen = anfragen_lesen(&anfragen_pfad);
    assert_eq!(anfragen[0]["body"]["stream"], json!(true));
    assert_eq!(
        anfragen[0]["body"]["stream_options"],
        json!({"include_usage": true})
    );

    // Gleicher Auftrag ohne Strom: dieselbe Ereignisfolge, Zaehler und Text.
    let skript2 = wurzel.join("skript2.jsonl");
    let anfragen2 = wurzel.join("anfragen2.jsonl");
    schreibe_skript(&skript2, &[text_antwort("resp_s", &voll)]);
    let server = fakeanbieter_starten(&skript2, &anfragen2);
    let ausgang = ausfuehren_mit_frist(
        u.befehl(&server.base_url(), &["--stream=off"], "Sag etwas."),
        FRIST,
    );
    drop(server);
    assert_eq!(ausgang.status.code(), Some(0));
    let run2 = run_id_aus_stderr(&String::from_utf8_lossy(&ausgang.stderr));
    let ev2 = ereignisse(&u.daten, &run2);
    let typen = |e: &[Ereignis]| -> Vec<String> {
        e.iter()
            .map(|x| {
                serde_json::to_value(x).expect("json")["type"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned()
            })
            .collect()
    };
    assert_eq!(typen(&ev), typen(&ev2));
    assert_eq!(ledger_texte(&ev), ledger_texte(&ev2));
    let (n1, n2) = (nutzungen(&ev), nutzungen(&ev2));
    assert_eq!(n1[0].input_tokens, n2[0].input_tokens);
    assert_eq!(n1[0].output_tokens, n2[0].output_tokens);
    assert_eq!(n1[0].cache_read_tokens, n2[0].cache_read_tokens);
    assert_eq!(
        anfragen_lesen(&anfragen2)[0]["body"]["stream"],
        json!(false)
    );
}

#[test]
fn strom_abbruch_per_kill_mitten_im_strom_laesst_nur_die_sitzung_den_teiltext_behalten() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let u = neue_home_umgebung();
    let wurzel = u.daten.parent().expect("Wurzel").to_path_buf();
    let texte: Vec<String> = (0..40).map(|i| format!("Wort{i} ")).collect();
    let refs: Vec<&str> = texte.iter().map(String::as_str).collect();
    let skript = wurzel.join("skript.jsonl");
    let anfragen_pfad = wurzel.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[sse_eintrag(&refs, true, json!({"chunk_delay_ms": 250}))],
    );
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let (mut kind, run_id, stderr_faden) =
        starte_run_mit_stderr(u.befehl(&server.base_url(), &[], "Erzaehle lang."));
    warte_auf_live_text(&u.daten, &run_id, &mut kind);
    thread::sleep(Duration::from_millis(700));
    let start = Instant::now();
    let kill = gemeinsam::kalnor_befehl()
        .env("KALNOR_DATA", &u.daten)
        .arg("kill")
        .arg(run_id.as_str())
        .output()
        .expect("kalnor kill");
    assert!(kill.status.success(), "kill scheiterte");
    let status = kind.wait().expect("warten");
    let stderr_rest = stderr_faden.join().expect("stderr-Faden");
    drop(server);
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "Abbruch dauerte {:?} (ein 10 s langer Strom lief weiter?)",
        start.elapsed()
    );
    assert_eq!(status.code(), Some(1), "stderr: {stderr_rest}");
    let ev = ereignisse(&u.daten, &run_id);
    assert_eq!(run_finished(&ev).status, LaufEndStatus::Killed);
    // Teiltext auf dem Bildschirm, in der Sitzung und als `assistant_text` mit
    // `partial: true` im Ledger (contract 0.25.0).
    let teile: Vec<_> = ev
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::AssistantText(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(teile.len(), 1, "{:?}", ledger_texte(&ev));
    assert_eq!(teile[0].partial, Some(true));
    assert!(teile[0].text.starts_with("Wort0 Wort1"), "{:?}", teile[0]);
    let n = nutzungen(&ev);
    assert_eq!(n.len(), 1);
    assert_eq!(n[0].input_tokens, Wert::Unbekannt);
    assert_eq!(n[0].raw, json!({"strom": "abgebrochen"}));
    let nachrichten = sitzung_nachrichten(&u.daten, &ev);
    let letzte = nachrichten.last().expect("Nachricht");
    assert_eq!(letzte["role"], "assistant");
    assert!(
        letzte["content"]
            .as_str()
            .unwrap_or_default()
            .starts_with("Wort0 Wort1"),
        "{letzte}"
    );
    assert!(!kalnor_provider::live::pfad(&u.daten, &run_id).exists());
    // Ein Folgeauftrag mit --resume geht.
    let session = session_id_aus(&ev);
    let anfragen = fortsetzen(&u, &session, "Mach weiter.");
    let gesendet = anfragen[0]["body"]["messages"]
        .as_array()
        .expect("messages");
    assert!(gesendet.iter().any(|m| {
        m["role"] == "assistant"
            && m["content"]
                .as_str()
                .unwrap_or_default()
                .starts_with("Wort0")
    }));
}

fn strom_fehlerlauf(
    backend: &str,
    schluessel_variable: &str,
    eintrag: Value,
    daten_extra: &[(&str, &str)],
) -> (HomeUmgebung, Vec<Ereignis>, Output, Vec<Value>) {
    let u = neue_home_umgebung();
    let wurzel = u.daten.parent().expect("Wurzel").to_path_buf();
    let skript = wurzel.join("skript.jsonl");
    let anfragen_pfad = wurzel.join("anfragen.jsonl");
    schreibe_skript(&skript, &[eintrag]);
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let mut befehl = provider_befehl_mit(
        &u.daten,
        &u.projekt,
        backend,
        schluessel_variable,
        "testschluessel-haertung",
        &server.base_url(),
        "Sag etwas.",
        &[],
    );
    befehl.env("HOME", &u.home).env(
        "KALNOR_CONFIG",
        std::path::Path::new(&u.home).join(".config/kalnor"),
    );
    for (name, wert) in daten_extra {
        befehl.env(name, wert);
    }
    let ausgang = ausfuehren_mit_frist(befehl, FRIST);
    drop(server);
    let run_id = run_id_aus_stderr(&String::from_utf8_lossy(&ausgang.stderr));
    let ev = ereignisse(&u.daten, &run_id);
    let anfragen = anfragen_lesen(&anfragen_pfad);
    (u, ev, ausgang, anfragen)
}

#[test]
fn strom_verbindungsabbruch_nach_text_ist_ein_fehler_ohne_wiederholung() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    // Rahmen 0 (Rolle), 1 und 2 (Text) kommen an, dann schliesst der Server ohne Ende.
    let (u, ev, ausgang, anfragen) = strom_fehlerlauf(
        "deepseek",
        "DEEPSEEK_API_KEY",
        sse_eintrag(&["Hallo ", "Wel", "t"], true, json!({"abbruch_nach": 3})),
        &[],
    );
    assert_eq!(ausgang.status.code(), Some(1));
    let ende = run_finished(&ev);
    assert_eq!(ende.status, LaufEndStatus::Error);
    assert_eq!(
        ende.detail,
        Wert::Bekannt("stromfehler:verbindung".to_owned())
    );
    assert_eq!(
        ende.failure.as_ref().expect("failure").class,
        kalnor_protokoll::FehlerKlasse::Overloaded
    );
    assert_eq!(
        anfragen.len(),
        1,
        "nach dem ersten Inhalt keine Wiederholung"
    );
    let teile: Vec<_> = ev
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::AssistantText(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(teile.len(), 1, "{:?}", ledger_texte(&ev));
    assert_eq!(teile[0].partial, Some(true));
    assert_eq!(teile[0].text, "Hallo Wel");
    assert_eq!(nutzungen(&ev).len(), 1);
    let nachrichten = sitzung_nachrichten(&u.daten, &ev);
    assert_eq!(
        nachrichten.last().expect("Nachricht")["content"],
        "Hallo Wel"
    );
}

#[test]
fn strom_leerlauf_beendet_den_lauf_mit_stromfehler() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let start = Instant::now();
    let (_u, ev, ausgang, anfragen) = strom_fehlerlauf(
        "deepseek",
        "DEEPSEEK_API_KEY",
        sse_eintrag(&["Anfang ", "Mitte"], true, json!({"haengen_nach": 3})),
        &[("KALNOR_TEST_STREAM_IDLE_MS", "700")],
    );
    assert!(
        start.elapsed() < Duration::from_secs(25),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(ausgang.status.code(), Some(1));
    assert_eq!(
        run_finished(&ev).detail,
        Wert::Bekannt("stromfehler:leerlauf".to_owned())
    );
    assert_eq!(anfragen.len(), 1);
}

#[test]
fn strom_fehlerrahmen_mitten_im_strom_traegt_die_fehlerklasse() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let rahmen = vec![
        json!({"id": "r", "model": "kimi-k3.1-pro", "choices": [{"index": 0, "delta": {"role": "assistant", "content": "Anfang"}, "finish_reason": null}]}),
        json!({"error": {"code": "engine_overloaded_error", "message": "Server voll"}}),
    ];
    let (_u, ev, ausgang, anfragen) = strom_fehlerlauf(
        "kimi",
        "KIMI_API_KEY",
        json!({"status": 200, "stream": rahmen}),
        &[],
    );
    assert_eq!(ausgang.status.code(), Some(1));
    let ende = run_finished(&ev);
    let ursache = ende.failure.as_ref().expect("failure");
    assert_eq!(ursache.class, kalnor_protokoll::FehlerKlasse::Overloaded);
    assert_eq!(
        ursache.code,
        Wert::Bekannt("engine_overloaded_error".to_owned())
    );
    assert_eq!(anfragen.len(), 1);
    let teile: Vec<_> = ev
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::AssistantText(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(teile.len(), 1, "{:?}", ledger_texte(&ev));
    assert_eq!(teile[0].partial, Some(true));
    assert_eq!(teile[0].text, "Anfang");
}

#[test]
fn strom_ohne_usage_am_ende_schreibt_unknown_zaehler_und_fragt_nicht_erneut() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let (_u, ev, ausgang, anfragen) = strom_fehlerlauf(
        "deepseek",
        "DEEPSEEK_API_KEY",
        sse_eintrag(&["Alles ", "gut."], false, json!({})),
        &[],
    );
    assert_eq!(ausgang.status.code(), Some(0));
    assert_eq!(anfragen.len(), 1);
    assert_eq!(ledger_texte(&ev), ["Alles gut."]);
    let n = nutzungen(&ev);
    assert_eq!(n.len(), 1);
    assert_eq!(n[0].input_tokens, Wert::Unbekannt);
    assert_eq!(n[0].raw, json!({}));
    assert!(matches!(n[0].duration_ms, Some(Wert::Bekannt(_))));
}

#[test]
fn strom_options_ablehnung_mit_400_wird_einmal_ohne_das_feld_wiederholt() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let u = neue_home_umgebung();
    let wurzel = u.daten.parent().expect("Wurzel").to_path_buf();
    let skript = wurzel.join("skript.jsonl");
    let anfragen_pfad = wurzel.join("anfragen.jsonl");
    schreibe_skript(
        &skript,
        &[
            script_eintrag(
                400,
                json!({"error": {"message": "unknown field: stream_options"}}),
            ),
            sse_eintrag(&["ok"], false, json!({})),
        ],
    );
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let ausgang = ausfuehren_mit_frist(u.befehl(&server.base_url(), &[], "Sag etwas."), FRIST);
    drop(server);
    assert_eq!(
        ausgang.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ausgang.stderr)
    );
    let anfragen = anfragen_lesen(&anfragen_pfad);
    assert_eq!(anfragen.len(), 2);
    assert!(anfragen[0]["body"].get("stream_options").is_some());
    assert!(anfragen[1]["body"].get("stream_options").is_none());
    assert_eq!(anfragen[1]["body"]["stream"], json!(true));
}

#[test]
fn strom_geheimnis_ueber_chunkgrenzen_erscheint_weder_live_noch_im_ledger() {
    if !bwrap_vorhanden() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let u = neue_home_umgebung();
    let wurzel = u.daten.parent().expect("Wurzel").to_path_buf();
    let skript = wurzel.join("skript.jsonl");
    let anfragen_pfad = wurzel.join("anfragen.jsonl");
    // Der Schluessel des Laufs ist `testschluessel-haertung` (siehe `HomeUmgebung::befehl`).
    schreibe_skript(
        &skript,
        &[sse_eintrag(
            &[
                "Der Schluessel ist testschl",
                "uessel-ha",
                "ertung und es geht ",
                "danach noch weiter, ",
                "mit mehr Text.",
            ],
            true,
            json!({"chunk_delay_ms": 250}),
        )],
    );
    let server = fakeanbieter_starten(&skript, &anfragen_pfad);
    let (mut kind, run_id, stderr_faden) =
        starte_run_mit_stderr(u.befehl(&server.base_url(), &[], "Sag etwas."));
    let mut alles = String::new();
    while kind.try_wait().expect("try_wait").is_none() {
        let (text, _) = live_stand(&u.daten, &run_id);
        if text.len() > alles.len() {
            alles = text;
        }
        thread::sleep(Duration::from_millis(15));
    }
    let _ = stderr_faden.join();
    drop(server);
    assert!(!alles.is_empty(), "Live-Datei wurde nie gelesen");
    assert!(!alles.contains("testschluessel"), "{alles}");
    assert!(!alles.contains("ertung"), "{alles}");
    let ev = ereignisse(&u.daten, &run_id);
    let texte = ledger_texte(&ev);
    assert!(!texte[0].contains("testschluessel-haertung"), "{texte:?}");
    assert!(
        texte[0].contains("[geschwärzt:DEEPSEEK_API_KEY]"),
        "{texte:?}"
    );
    // Der Rohstrom enthaelt den Schluessel ebenfalls nie.
    assert!(!rohstrom_text(&u.daten, &run_id).contains("testschluessel-haertung"));
}
