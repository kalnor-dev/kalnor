#![cfg(target_os = "linux")]

//! Ketten-Supervisor am echten `kalnor`-Binary mit Fake-Anbieter (kein echter
//! Modellaufruf): Ablauf, Uebergaenge, Pfadregel, Pruefungen, Review, Budget,
//! Abbruch, Supervisor-Kill mit Recovery, Freigabe-Missbrauch, Ereignisfolge.
//!
//! Alle Rollen laufen ueber `deepseek` gegen den Fake-Anbieter (`fakeanbieter`):
//! Planer, Umsetzer und Reviewer bekommen nacheinander die Antworten des Skripts
//! (die Kette ist streng sequenziell). Pruefbefehle laufen in der echten
//! Pruef-Sandbox (bwrap, cgroup v2); wo sie fehlt, werden die Tests uebersprungen.

mod gemeinsam;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protocol::ereignis::{KettenAusgang, KettenSchritt, KettenUrteil, LaufEndStatus};
use kalnor_protocol::{Ereignis, Payload, RunId};
use serde_json::{Value, json};

const BWRAP: &str = "/usr/bin/bwrap";
const FRIST: Duration = Duration::from_secs(180);

/// Meldet, ob die Umgebung (bwrap, cgroup-Delegation) Ketten tragen kann.
fn umgebung_ok() -> bool {
    if !Path::new(BWRAP).is_file() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return false;
    }
    let probe = RunId::neu().unwrap();
    match kalnor_runner::LaufCgroup::vorbereiten(&probe, Path::new("/sys/fs/cgroup")) {
        Ok(cgroup) => {
            let _ = cgroup.aufraeumen(Duration::from_secs(2), true);
            true
        }
        Err(fehler) => {
            eprintln!("cgroup nicht nutzbar ({fehler}), Test uebersprungen");
            false
        }
    }
}

struct Welt {
    _wurzel: tempfile::TempDir,
    daten: PathBuf,
    cwd: PathBuf,
    cache: PathBuf,
    pause: PathBuf,
}

fn welt() -> Welt {
    let wurzel = tempfile::tempdir().unwrap();
    let daten = wurzel.path().join("daten");
    let cwd = wurzel.path().join("projekt");
    let cache = wurzel.path().join("cache");
    let pause = wurzel.path().join("pause");
    for ordner in [&daten, &cwd.join("src"), &cache, &pause] {
        fs::create_dir_all(ordner).unwrap();
    }
    // Der Datenordner ist wie bei einer echten Installation nur fuer den Besitzer
    // (sonst meldet die Rechte-Reparatur beim Start eine Hinweiszeile).
    fs::set_permissions(
        &daten,
        <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
    )
    .unwrap();
    fs::write(cwd.join("README.md"), "readme\n").unwrap();
    fs::write(cwd.join("src/alt.rs"), "fn alt() {}\n").unwrap();
    Welt {
        cwd: fs::canonicalize(&cwd).unwrap(),
        daten,
        cache,
        pause,
        _wurzel: wurzel,
    }
}

struct FakeAnbieter {
    kind: Child,
    port: u16,
    anfragen: PathBuf,
}

impl Drop for FakeAnbieter {
    fn drop(&mut self) {
        let _ = self.kind.kill();
        let _ = self.kind.wait();
    }
}

fn fake(skript: &[Value], ordner: &Path) -> FakeAnbieter {
    let datei = ordner.join("skript.jsonl");
    let text: String = skript.iter().map(|z| format!("{z}\n")).collect();
    fs::write(&datei, text).unwrap();
    let port_datei = ordner.join("skript.port");
    let anfragen = ordner.join("anfragen.jsonl");
    let pfad = gemeinsam::hilfsbinary("fakeanbieter");
    #[allow(clippy::zombie_processes)]
    let kind = Command::new(pfad)
        .arg(&datei)
        .arg(&anfragen)
        .arg(&port_datei)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let ende = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(t) = fs::read_to_string(&port_datei)
            && let Ok(port) = t.trim().parse()
        {
            return FakeAnbieter {
                kind,
                port,
                anfragen,
            };
        }
        assert!(Instant::now() < ende, "fakeanbieter ohne Port");
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ---------- Skript-Bausteine ----------

fn modell_antwort(inhalt: Value, modell: &str) -> Value {
    // Eindeutige Anfrage-IDs: sonst entdoppelt der Bericht die Requests der Schritte.
    static ZAEHLER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nr = ZAEHLER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    json!({"status": 200, "body": {
        "id": format!("resp-{nr}"), "model": modell,
        "choices": [{"message": inhalt}],
        "usage": {"prompt_tokens": 10, "prompt_cache_hit_tokens": 0,
                  "prompt_cache_miss_tokens": 10, "completion_tokens": 5,
                  "completion_tokens_details": {"reasoning_tokens": 0}}
    }})
}

/// Eine Antwort mit grossem Verbrauch (viele Eingabetokens): macht den Request teuer.
fn teure_antwort(inhalt: Value) -> Value {
    let mut a = modell_antwort(inhalt, "deepseek-flash");
    a["body"]["usage"]["prompt_tokens"] = json!(1_000_000);
    a["body"]["usage"]["prompt_cache_miss_tokens"] = json!(1_000_000);
    a
}

fn text_antwort(text: &str) -> Value {
    modell_antwort(
        json!({"role": "assistant", "content": text}),
        "deepseek-flash",
    )
}

fn text_antwort_mit_verzoegerung(text: &str, ms: u64) -> Value {
    let mut a = text_antwort(text);
    a["delay_ms"] = json!(ms);
    a
}

/// Ein Plan mit einem Ticket und einem Kriterium; `pfade` sind die erlaubten Schreibpfade.
fn plan(pfade: &[&str]) -> Value {
    json!({
        "schema_version": 0, "titel": "Testplan", "ziel": "Datei anlegen", "annahmen": [],
        "tickets": [{
            "id": "T1", "titel": "Datei", "ziel": "Die Datei anlegen",
            "kriterien": ["src/neu.rs existiert"], "prioritaet": 1, "abhaengig_von": [],
            "source_ref": null,
            "evidence_requirements": [{"kind": "source", "source_paths": ["src/neu.rs"]}],
            "execution": {"kind": "code_change", "write_paths": pfade, "existing_work_item_id": null}
        }]
    })
}

fn plan_antwort(pfade: &[&str]) -> Value {
    text_antwort(&format!("Hier der Plan:\n```json\n{}\n```", plan(pfade)))
}

/// Antwort des Umsetzers: ein write_file-Aufruf, danach der Abschlusstext.
fn schreiben(pfad: &str, inhalt: &str) -> Vec<Value> {
    vec![
        modell_antwort(
            json!({"role": "assistant", "content": null, "tool_calls": [{
                "id": "c1", "type": "function",
                "function": {"name": "write_file",
                             "arguments": json!({"path": pfad, "content": inhalt}).to_string()}
            }]}),
            "deepseek-flash",
        ),
        text_antwort("fertig"),
    ]
}

fn review(abdeckung: bool, urteil: &str, befunde: Value) -> Value {
    text_antwort(
        &json!({
            "plan_covers_request": abdeckung,
            "criteria": [{"ticket_id": "T1", "index": 0, "verdict": urteil, "reason": "geprueft"}],
            "findings": befunde
        })
        .to_string(),
    )
}

fn review_gut() -> Value {
    review(true, "satisfied", json!([]))
}

fn review_befund() -> Value {
    review(
        true,
        "unsatisfied",
        json!([{"severity": "high", "path": "src/neu.rs", "line": null,
                "message": "fehlt etwas", "repair_goal": "ergaenzen"}]),
    )
}

// ---------- Aufruf ----------

fn chain_befehl(w: &Welt, server: &FakeAnbieter, zusatz: &[&str], auftrag: &str) -> Command {
    let mut b = gemeinsam::kalnor_befehl();
    b.env("KALNOR_DATA", &w.daten)
        .env("XDG_CACHE_HOME", &w.cache)
        .env(
            "KALNOR_PROVIDER_BASE_URL",
            format!("http://127.0.0.1:{}", server.port),
        )
        .env("DEEPSEEK_API_KEY", "testschluessel-kette")
        .arg("chain")
        .arg("run")
        .arg("--cwd")
        .arg(&w.cwd)
        .arg("--class")
        .arg("external")
        .args(["--plan", "deepseek:deepseek-flash"])
        .args(["--implement", "deepseek:deepseek-flash"])
        .args(["--review", "deepseek:deepseek-pro"])
        .args(route_fest(zusatz))
        .args(zusatz)
        .arg("--")
        .arg(auftrag);
    b
}

/// Seit R23 P5 ist `auto` der Standard von `--route`. Tests des R21-Verhaltens (feste Rollen
/// aus Pins und `chains.v1.json`, keine Kontingentabfrage) setzen ausdruecklich `--route
/// fixed`, sofern `zusatz` nicht selbst eine Route nennt.
fn route_fest(zusatz: &[&str]) -> &'static [&'static str] {
    if zusatz.contains(&"--route") {
        &[]
    } else {
        &["--route", "fixed"]
    }
}

fn ausfuehren(mut befehl: Command) -> Output {
    befehl.stdout(Stdio::piped()).stderr(Stdio::piped());
    befehl.stdin(Stdio::null());
    let kind = befehl.spawn().unwrap();
    warte_ausgabe(kind)
}

/// Beide Pipes waehrend des Laufs leeren, auch wenn eine davon bereits
/// mehr Daten als die Kernel-Pipe aufnehmen kann enthaelt.
fn warte_ausgabe(mut kind: Child) -> Output {
    fn lesen(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut daten = Vec::new();
            pipe.read_to_end(&mut daten).unwrap();
            daten
        })
    }
    let stdout = lesen(kind.stdout.take().unwrap());
    let stderr = lesen(kind.stderr.take().unwrap());
    let ende = Instant::now() + FRIST;
    let status = loop {
        if let Some(s) = kind.try_wait().unwrap() {
            break s;
        }
        if Instant::now() >= ende {
            let _ = kind.kill();
            let _ = kind.wait();
            panic!("kalnor ueberschritt die Frist");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Output {
        status,
        stdout: stdout.join().unwrap(),
        stderr: stderr.join().unwrap(),
    }
}

#[test]
fn grosse_ausgabe_auf_beiden_pipes_blockiert_nicht() {
    use std::io::Write;
    const N: usize = 256 * 1024;
    if std::env::var_os("KALNOR_TEST_PIPE_KIND").is_some() {
        std::io::stdout().write_all(&vec![0xfe; N]).unwrap();
        std::io::stderr().write_all(&vec![0xff; N]).unwrap();
        return;
    }
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "grosse_ausgabe_auf_beiden_pipes_blockiert_nicht",
        "--nocapture",
    ])
    .env("KALNOR_TEST_PIPE_KIND", "1");
    let aus = ausfuehren(cmd);
    assert!(aus.status.success());
    assert_eq!(aus.stdout.iter().filter(|&&b| b == 0xfe).count(), N);
    assert_eq!(aus.stderr.iter().filter(|&&b| b == 0xff).count(), N);
}

fn text(o: &Output) -> String {
    format!(
        "exit: {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn cli(w: &Welt, args: &[&str]) -> Output {
    let mut b = gemeinsam::kalnor_befehl();
    b.env("KALNOR_DATA", &w.daten)
        .env("XDG_CACHE_HOME", &w.cache)
        .args(args);
    ausfuehren(b)
}

fn ledger(w: &Welt) -> SqliteLedger {
    SqliteLedger::oeffnen(w.daten.join("ledger.sqlite")).unwrap()
}

fn ereignisse(w: &Welt, run: &str) -> Vec<Ereignis> {
    ledger(w).ereignisse(&RunId::parse(run).unwrap()).unwrap()
}

/// Lauf-ID aus der Zeile `run: <id>` der Ausgabe.
fn run_id(o: &Output) -> String {
    for quelle in [&o.stdout, &o.stderr] {
        for zeile in String::from_utf8_lossy(quelle).lines() {
            if let Some(id) = zeile.strip_prefix("run: ") {
                return id.trim().to_owned();
            }
        }
    }
    panic!("keine run-Zeile\n{}", text(o));
}

fn typen(e: &[Ereignis]) -> Vec<String> {
    e.iter()
        .map(|x| {
            serde_json::to_value(x.payload.typ())
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

/// Schritte als `(Schritt, Versuch, Ausgang)` in der Reihenfolge der `chain_step_finished`.
fn schritte(e: &[Ereignis]) -> Vec<(KettenSchritt, u64, KettenAusgang)> {
    e.iter()
        .filter_map(|x| match &x.payload {
            Payload::ChainStepFinished(s) => Some((s.step, s.attempt, s.outcome)),
            _ => None,
        })
        .collect()
}

fn ende_status(e: &[Ereignis]) -> (LaufEndStatus, String) {
    e.iter()
        .rev()
        .find_map(|x| match &x.payload {
            Payload::RunFinished(b) => {
                Some((b.status, b.detail.bekannt().cloned().unwrap_or_default()))
            }
            _ => None,
        })
        .expect("run_finished fehlt")
}

fn bereit(e: &[Ereignis]) -> Option<(KettenUrteil, Option<String>, u64)> {
    e.iter().find_map(|x| match &x.payload {
        Payload::ChainReady(r) => Some((r.verdict, r.note.clone(), r.repairs)),
        _ => None,
    })
}

fn reservierung_frei(w: &Welt) -> bool {
    kalnor::kette::reservierung::lesen_fuer(&w.daten, &w.cwd)
        .unwrap()
        .is_none()
}

/// Keine Pruef-, Schritt- oder Ketten-Reste: PID-Dateien weg.
fn keine_pid_reste(w: &Welt) -> bool {
    fs::read_dir(w.daten.join("pid")).map_or(true, |mut d| d.next().is_none())
}

fn json_aus(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|f| panic!("{f}\n{}", text(o)))
}

// ---------- Tests ----------

#[test]
fn gruene_kette_vom_plan_bis_zur_uebernahme() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let mut skript = vec![plan_antwort(&["src"])];
    skript.extend(schreiben("src/neu.rs", "fn neu() {}\n"));
    skript.push(review_gut());
    let server = fake(&skript, &w._wurzel.path().join("pause"));
    let o = ausfuehren(chain_befehl(
        &w,
        &server,
        &["--check-json", r#"["test","-f","src/neu.rs"]"#],
        "Lege src/neu.rs an.",
    ));
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let kette = run_id(&o);
    let e = ereignisse(&w, &kette);
    let ausgabe = String::from_utf8_lossy(&o.stdout);
    assert!(ausgabe.contains("verdict: pass"), "{ausgabe}");
    // Ereignisfolge: Start, Plan, Umsetzen, Pruefen, Review, Ready, Ende.
    assert_eq!(
        typen(&e),
        [
            "task_submitted",
            "run_started",
            "chain_started",
            "chain_step_started",
            "chain_step_finished",
            "chain_plan_accepted",
            "chain_step_started",
            "chain_step_finished",
            "chain_step_started",
            "check_result",
            "chain_step_finished",
            "chain_step_started",
            "chain_step_finished",
            "review_recorded",
            "chain_ready",
            "run_finished",
        ]
    );
    assert_eq!(
        schritte(&e),
        [
            (KettenSchritt::Plan, 1, KettenAusgang::Ok),
            (KettenSchritt::Implement, 1, KettenAusgang::Ok),
            (KettenSchritt::Check, 1, KettenAusgang::Ok),
            (KettenSchritt::Review, 1, KettenAusgang::Ok),
        ]
    );
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
    assert_eq!(bereit(&e).unwrap().0, KettenUrteil::Pass);
    assert_eq!(ende_status(&e).0, LaufEndStatus::Completed);
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
    // Der Kandidat steht in der Arbeitskopie, nicht im echten Ordner.
    assert!(!w.cwd.join("src/neu.rs").exists());
    // Aenderungen und Uebernehmen ueber die Ketten-run_id.
    let ae = cli(&w, &["changes", &kette, "--json"]);
    assert_eq!(ae.status.code(), Some(0), "{}", text(&ae));
    assert!(String::from_utf8_lossy(&ae.stdout).contains("src/neu.rs"));
    let ue = cli(&w, &["apply", &kette]);
    assert_eq!(ue.status.code(), Some(0), "{}", text(&ue));
    assert_eq!(
        fs::read_to_string(w.cwd.join("src/neu.rs")).unwrap(),
        "fn neu() {}\n"
    );
    // Bericht summiert die Schrittlaeufe (Plan, Umsetzen, Review).
    let b = cli(&w, &["report", "--run", &kette, "--json"]);
    assert_eq!(b.status.code(), Some(0), "{}", text(&b));
    let bericht = json_aus(&b);
    assert_eq!(
        bericht["run_count"]
            .as_u64()
            .or(bericht["anzahl_laeufe"].as_u64()),
        Some(4),
        "{bericht}"
    );
    assert_eq!(
        bericht["request_count"]
            .as_u64()
            .or(bericht["anzahl_requests"].as_u64()),
        Some(4),
        "{bericht}"
    );
    // Status der Kette.
    let s = cli(&w, &["chain", "status", &kette, "--json"]);
    let status = json_aus(&s);
    assert_eq!(status["verdict"], "pass");
    assert_eq!(status["steps"].as_array().unwrap().len(), 4);
    assert_eq!(status["plan"]["document"]["tickets"][0]["id"], "T1");
    assert_eq!(
        status["reviews"][0]["criteria"][0]["criterion"],
        "src/neu.rs existiert"
    );
    let liste = cli(&w, &["chain", "status", "--json"]);
    assert_eq!(json_aus(&liste)["chains"][0]["run_id"], kette.as_str());
    // Kosten wie im Rest der App: zwei Nachkommastellen, kein „0.000000 USD“.
    let t = cli(&w, &["chain", "status", &kette]);
    let t = String::from_utf8_lossy(&t.stdout).into_owned();
    let kosten = t
        .lines()
        .find(|z| z.starts_with("Kosten: "))
        .unwrap_or_else(|| panic!("keine Kostenzeile\n{t}"));
    assert!(kosten.ends_with(" $"), "{kosten}");
    assert!(!t.contains("USD") && !t.contains("0.000000"), "{t}");
    assert_eq!(status["steps"][0]["cost"]["billing"], "api");
}

// ---------- Hilfen fuer Pausen, Kill und Anfragen ----------

/// Startet die Kette mit Pausenhaken an `stellen` und gibt das laufende Kind zurueck.
fn chain_pausiert(
    w: &Welt,
    server: &FakeAnbieter,
    stellen: &str,
    zusatz: &[&str],
    auftrag: &str,
) -> Child {
    let mut b = chain_befehl(w, server, zusatz, auftrag);
    b.env("KALNOR_CHAIN_TEST_PAUSE", stellen)
        .env("KALNOR_CHAIN_TEST_PAUSE_DIR", &w.pause)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    b.spawn().unwrap()
}

fn warte_auf(w: &Welt, stelle: &str) {
    let datei = w.pause.join(format!("{stelle}.reached"));
    let ende = Instant::now() + Duration::from_secs(60);
    while !datei.exists() {
        assert!(Instant::now() < ende, "Pausenstelle {stelle} nie erreicht");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn weiter(w: &Welt, stelle: &str) {
    fs::write(w.pause.join(format!("{stelle}.go")), "1").unwrap();
}

/// Alle Anfragen, die der Fake-Anbieter bekam, als JSON-Zeilen.
fn anfragen(server: &FakeAnbieter) -> Vec<Value> {
    fs::read_to_string(&server.anfragen)
        .unwrap_or_default()
        .lines()
        .filter_map(|z| serde_json::from_str(z).ok())
        .collect()
}

fn anfrage_text(a: &Value) -> String {
    a.to_string()
}

fn workcopy_id(e: &[Ereignis]) -> String {
    e.iter()
        .find_map(|x| match &x.payload {
            Payload::ChainStarted(k) => Some(k.workcopy_id.clone()),
            _ => None,
        })
        .unwrap()
}

fn terminal(zustand: &str) -> bool {
    kalnor_protocol::lebenszyklus::Lebenszyklus::eingebettet()
        .is_ok_and(|t| t.terminal.iter().any(|z| z.as_str() == zustand))
}

fn lebt(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .map(|t| !t.contains(") Z "))
        .unwrap_or(false)
}

/// Einfacher Lauf bis zum Ende; gibt Ausgabe, Kette und Ereignisse zurueck.
fn lauf(
    w: &Welt,
    skript: &[Value],
    zusatz: &[&str],
) -> (Output, String, Vec<Ereignis>, FakeAnbieter) {
    let server = fake(skript, &w.pause);
    let o = ausfuehren(chain_befehl(w, &server, zusatz, "Lege src/neu.rs an."));
    let kette = run_id(&o);
    let e = ereignisse(w, &kette);
    (o, kette, e, server)
}

fn skript_plan_impl() -> Vec<Value> {
    let mut s = vec![plan_antwort(&["src"])];
    s.extend(schreiben("src/neu.rs", "fn neu() {}\n"));
    s
}

fn mit(mut s: Vec<Value>, mehr: Vec<Value>) -> Vec<Value> {
    s.extend(mehr);
    s
}

// ---------- Planen ----------

#[test]
fn geheimnisartiger_plantext_erreicht_den_umsetzer_roh_und_steht_im_ledger_geschwaerzt() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let plan_roh = plan(&["src"])
        .to_string()
        .replace("Die Datei anlegen", "Starte DB_PASSWORD=testpass123 pytest");
    assert!(plan_roh.contains("DB_PASSWORD=testpass123"));
    let skript = mit(
        vec![text_antwort(&format!("Plan:\n```json\n{plan_roh}\n```"))],
        mit(schreiben("src/neu.rs", "x\n"), vec![review_gut()]),
    );
    let (o, kette, e, server) = lauf(&w, &skript, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(bereit(&e).unwrap().0, KettenUrteil::PassUnchecked);
    // Der Umsetzer bekommt das Ticket unveraendert.
    let a = anfragen(&server);
    assert!(
        anfrage_text(&a[1]).contains("DB_PASSWORD=testpass123 pytest"),
        "{}",
        a[1]
    );
    // Die Ablage ist geschwaerzt.
    let gefiltert = ledger(&w)
        .ereignisse_gefiltert(&RunId::parse(&kette).unwrap())
        .unwrap();
    let ablage = serde_json::to_string(&gefiltert).unwrap();
    assert!(!ablage.contains("testpass123"), "{ablage}");
    assert!(ablage.contains("[geschwärzt:zuweisung]"));
}

#[test]
fn ungueltiger_plan_bekommt_genau_einen_zweiten_versuch() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // 1. Antwort ohne JSON, 2. Antwort ein Plan mit Host-Regelverstoss (.git), 3. gueltig? Nein:
    // nur ein weiterer Versuch. Hier: ungueltig, dann gueltig.
    let skript = mit(
        vec![text_antwort("Ich plane gleich."), plan_antwort(&["src"])],
        mit(schreiben("src/neu.rs", "x\n"), vec![review_gut()]),
    );
    let (o, kette, e, server) = lauf(&w, &skript, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(
        schritte(&e)[..2],
        [
            (KettenSchritt::Plan, 1, KettenAusgang::InvalidOutput),
            (KettenSchritt::Plan, 2, KettenAusgang::Ok)
        ]
    );
    assert_eq!(bereit(&e).unwrap().0, KettenUrteil::PassUnchecked);
    // Der zweite Planer-Lauf bekommt Auftrag und Fehlermeldung als Daten.
    let a = anfragen(&server);
    assert!(anfrage_text(&a[1]).contains("BEGIN VALIDATION"), "{}", a[1]);
    assert!(anfrage_text(&a[1]).contains("Lege src/neu.rs an."));
    // Jeder Schritt ist ein frischer Lauf mit parent_run_id = Kette.
    let kind_ids: Vec<String> = e
        .iter()
        .filter_map(|x| match &x.payload {
            Payload::ChainStepStarted(s) => s.step_run_id.clone(),
            _ => None,
        })
        .collect();
    for id in &kind_ids {
        let ev = ereignisse(&w, id);
        let eltern = ev.iter().find_map(|x| match &x.payload {
            Payload::TaskSubmitted(t) => Some(t.parent_run_id.clone()),
            _ => None,
        });
        assert_eq!(eltern, Some(Some(kette.clone())));
    }
}

#[test]
fn zweimal_ungueltiger_plan_endet_mit_plan_abgelehnt_und_error() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Host-Regeln: write_path `.git`, Zyklus, Evidenzart external.
    let mut kaputt = plan(&[".git/config"]);
    kaputt["tickets"][0]["evidence_requirements"][0]["kind"] = json!("external");
    let skript = vec![
        text_antwort(&kaputt.to_string()),
        text_antwort("{\"schema_version\":0}"),
    ];
    let (o, _kette, e, _server) = lauf(&w, &skript, &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert_eq!(
        schritte(&e),
        [
            (KettenSchritt::Plan, 1, KettenAusgang::InvalidOutput),
            (KettenSchritt::Plan, 2, KettenAusgang::InvalidOutput)
        ]
    );
    assert!(
        e.iter()
            .any(|x| matches!(x.payload, Payload::ChainPlanRejected(_)))
    );
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Error);
    assert!(detail.contains("Plan rejected"), "{detail}");
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
    assert!(!w.cwd.join("src/neu.rs").exists());
}

// ---------- Umsetzen: Pfadregel ----------

#[test]
fn pfadverstoss_des_umsetzers_stoppt_vor_pruefung_und_review() {
    if !umgebung_ok() {
        return;
    }
    // Ausserhalb der Plan-Pfade, und die Pruefdefinition des Projekts selbst.
    for (pfad, inhalt) in [
        ("README.md", "geaendert\n"),
        (".kalnor/checks.json", "{\"version\":1,\"checks\":[]}\n"),
    ] {
        let w = welt();
        fs::create_dir_all(w.cwd.join(".kalnor")).unwrap();
        fs::write(
            w.cwd.join(".kalnor/checks.json"),
            r#"{"version":1,"checks":[{"label":"Datei","argv":["test","-f","src/alt.rs"]}]}"#,
        )
        .unwrap();
        let skript = mit(vec![plan_antwort(&["src"])], schreiben(pfad, inhalt));
        let (o, kette, e, _s) = lauf(&w, &skript, &[]);
        assert_eq!(o.status.code(), Some(1), "{pfad}: {}", text(&o));
        assert_eq!(
            schritte(&e),
            [
                (KettenSchritt::Plan, 1, KettenAusgang::Ok),
                (KettenSchritt::Implement, 1, KettenAusgang::PathViolation)
            ],
            "{pfad}"
        );
        let (status, detail) = ende_status(&e);
        assert_eq!(status, LaufEndStatus::Error, "{pfad}");
        assert!(detail.contains("path_violation"), "{detail}");
        // Weder Pruefung noch Review; die Pruefdefinition des Projekts ist unberuehrt.
        assert!(
            !typen(&e)
                .iter()
                .any(|t| t == "check_result" || t == "review_recorded")
        );
        assert!(bereit(&e).is_none());
        assert!(
            fs::read_to_string(w.cwd.join(".kalnor/checks.json"))
                .unwrap()
                .contains("src/alt.rs")
        );
        assert!(reservierung_frei(&w) && keine_pid_reste(&w));
        // Der Kandidat bleibt zum Ansehen, wird aber nie als bereit gemeldet.
        let ae = cli(&w, &["changes", &kette, "--json"]);
        assert_eq!(ae.status.code(), Some(0), "{}", text(&ae));
    }
}

// ---------- Pruefen und Review ----------

#[test]
fn rote_pruefung_gewinnt_gegen_modell_pass_und_loest_eine_reparatur_aus() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Deterministisches Pre-Review-Gate: Check 1 ist rot (neu2.rs fehlt) -> direkt CheckFix
    // beim Implementer ohne Reviewer-LLM -> Check 2 gruen -> erst dann unabhaengiger Reviewer.
    let skript = mit(
        skript_plan_impl(),
        mit(
            schreiben("src/neu2.rs", "fn zwei() {}\n"),
            vec![review_gut()],
        ),
    );
    let (o, kette, e, server) = lauf(
        &w,
        &skript,
        &["--check-json", r#"["test","-f","src/neu2.rs"]"#],
    );
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(
        schritte(&e),
        [
            (KettenSchritt::Plan, 1, KettenAusgang::Ok),
            (KettenSchritt::Implement, 1, KettenAusgang::Ok),
            (KettenSchritt::Check, 1, KettenAusgang::CheckFailed),
            (KettenSchritt::Repair, 1, KettenAusgang::Ok),
            (KettenSchritt::Check, 2, KettenAusgang::Ok),
            (KettenSchritt::Review, 1, KettenAusgang::Ok),
        ]
    );
    let (verdict, _, reparaturen) = bereit(&e).unwrap();
    assert_eq!((verdict, reparaturen), (KettenUrteil::Pass, 1));
    let reviews: Vec<&Value> = e
        .iter()
        .filter_map(|x| match &x.payload {
            Payload::ReviewRecorded(r) => Some(&r.review),
            _ => None,
        })
        .collect();
    assert_eq!(reviews.len(), 1, "Reviewer-LLM nur auf gruenem Build");
    assert_eq!(reviews[0]["verdict"], "pass");
    assert_eq!(reviews[0]["round"], 1);
    // CheckFix bekommt den roten Check als abgegrenzte Daten.
    let a = anfragen(&server);
    assert!(a.iter().any(|x| {
        let t = anfrage_text(x);
        t.contains("PRE-REVIEW CHECK-FIX round")
            && t.contains("is RED")
            && t.contains("BEGIN CHECK_FAILURES")
    }));
    // Genau ein Reviewer-Aufruf, erst nach gruenem Check, mit Originalauftrag.
    let reviewer: Vec<_> = a
        .iter()
        .filter(|x| anfrage_text(x).contains("independent REVIEWER"))
        .collect();
    assert_eq!(reviewer.len(), 1);
    assert!(anfrage_text(reviewer[0]).contains("Lege src/neu.rs an."));
    let ue = cli(&w, &["apply", &kette]);
    assert_eq!(ue.status.code(), Some(0), "{}", text(&ue));
    assert!(w.cwd.join("src/neu2.rs").exists());
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
}

#[test]
fn rote_pruefung_bleibt_nach_der_reparatur_changes_remaining() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Auch nach max_check_fixes (=2) Versuchen fehlt neu2.rs: klares Scheitern
    // (changes_remaining) ohne unnoetigen Reviewer-LLM-Aufruf.
    let skript = mit(
        skript_plan_impl(),
        mit(
            schreiben("src/andere.rs", "x\n"),
            schreiben("src/andere2.rs", "y\n"),
        ),
    );
    let (o, _k, e, server) = lauf(
        &w,
        &skript,
        &["--check-json", r#"["test","-f","src/neu2.rs"]"#],
    );
    // Status completed, aber das Urteil ist nicht pass: Exit 1.
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (verdict, note, reparaturen) = bereit(&e).unwrap();
    assert_eq!((verdict, reparaturen), (KettenUrteil::ChangesRemaining, 2));
    assert!(note.unwrap().contains("CheckFix"));
    assert_eq!(ende_status(&e).0, LaufEndStatus::Completed);
    assert_eq!(
        schritte(&e)
            .iter()
            .filter(|s| s.0 == KettenSchritt::Repair)
            .count(),
        2
    );
    assert!(
        !schritte(&e).iter().any(|s| s.0 == KettenSchritt::Review),
        "kein Reviewer-LLM bei dauerhaft rotem Check"
    );
    assert!(
        !anfragen(&server)
            .iter()
            .any(|x| anfrage_text(x).contains("independent REVIEWER")),
        "Reviewer darf bei rotem Pre-Review-Gate nicht aufgerufen werden"
    );
}

#[test]
fn ohne_reparatur_und_mit_unerfuelltem_kriterium_bleiben_maengel() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let skript = mit(
        skript_plan_impl(),
        vec![review(
            true,
            "unsatisfied",
            json!([{"severity": "high", "path": "src/neu.rs", "line": null,
                    "message": "fehlt etwas", "repair_goal": "ergaenzen"}]),
        )],
    );
    let (o, kette, e, _s) = lauf(&w, &skript, &["--max-repairs", "0"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (verdict, note, _) = bereit(&e).unwrap();
    assert_eq!(verdict, KettenUrteil::ChangesRemaining);
    assert!(note.unwrap().contains("--max-repairs 0"));
    assert!(!schritte(&e).iter().any(|s| s.0 == KettenSchritt::Repair));
    // Anzeige: Urteil, Kriterium und Befund.
    let s = cli(&w, &["chain", "status", &kette]);
    let t = String::from_utf8_lossy(&s.stdout).into_owned();
    for stueck in [
        "changes_remaining",
        "T1[0] unsatisfied",
        "fehlt etwas",
        "Plan: Testplan",
    ] {
        assert!(t.contains(stueck), "{stueck} fehlt in\n{t}");
    }
}

#[test]
fn plan_deckt_auftrag_nicht_ab_gibt_keine_reparatur() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Alles erfuellt, aber plan_covers_request false: Planmangel, keine Reparatur
    // (obwohl eine erlaubt waere), Ende ready(changes_remaining).
    let skript = mit(
        skript_plan_impl(),
        vec![review(false, "satisfied", json!([]))],
    );
    let (o, _k, e, _s) = lauf(&w, &skript, &["--max-repairs", "1"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (verdict, note, reparaturen) = bereit(&e).unwrap();
    assert_eq!((verdict, reparaturen), (KettenUrteil::ChangesRemaining, 0));
    assert!(note.unwrap().contains("Plan does not cover the task"));
    assert!(!schritte(&e).iter().any(|s| s.0 == KettenSchritt::Repair));
    assert_eq!(ende_status(&e).0, LaufEndStatus::Completed);
}

#[test]
fn ungueltiges_review_zweimal_endet_unreviewed() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let fremd = text_antwort(
        &json!({"plan_covers_request": true, "findings": [], "criteria": [
            {"ticket_id": "T9", "index": 0, "verdict": "satisfied", "reason": "x"}]})
        .to_string(),
    );
    let doppelt = text_antwort(
        &json!({"plan_covers_request": true, "findings": [], "criteria": [
            {"ticket_id": "T1", "index": 0, "verdict": "satisfied", "reason": "x"},
            {"ticket_id": "T1", "index": 0, "verdict": "satisfied", "reason": "y"}]})
        .to_string(),
    );
    let skript = mit(skript_plan_impl(), vec![fremd, doppelt]);
    let (o, kette, e, server) = lauf(&w, &skript, &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert_eq!(
        schritte(&e)[3..],
        [
            (KettenSchritt::Review, 1, KettenAusgang::InvalidOutput),
            (KettenSchritt::Review, 2, KettenAusgang::InvalidOutput)
        ]
    );
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Error);
    assert!(detail.contains("unreviewed"), "{detail}");
    assert!(bereit(&e).is_none());
    // Der zweite Reviewer bekommt die Fehlermeldung (fehlendes und fremdes Kriterium).
    let a = anfragen(&server);
    let zweiter = anfrage_text(a.last().unwrap());
    assert!(
        zweiter.contains("BEGIN VALIDATION") && zweiter.contains("T9[0]"),
        "{zweiter}"
    );
    let s = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
    assert_eq!(s["verdict"], "unreviewed");
    assert!(reservierung_frei(&w));
}

/// Der Text aller Nachrichten einer Anfrage an den Fake-Anbieter (der Prompt).
fn prompt_von(a: &Value) -> String {
    let body = match a["body"].as_str() {
        Some(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        None => a["body"].clone(),
    };
    body["messages"]
        .as_array()
        .map(|m| {
            m.iter()
                .filter_map(|x| x["content"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// Prompts der Reviewer-Schrittlaeufe in der Reihenfolge der Anfragen.
fn reviewer_prompts(server: &FakeAnbieter) -> Vec<String> {
    anfragen(server)
        .iter()
        .map(prompt_von)
        .filter(|p| p.contains("independent REVIEWER"))
        .collect()
}

/// Inhalt zwischen `<<<BEGIN DIFF ...>>>` und `<<<END DIFF ...>>>` eines Prompts.
fn diff_block_von(prompt: &str) -> String {
    let (_, rest) = prompt
        .split_once("<<<BEGIN DIFF ")
        .expect("DIFF-Block fehlt");
    let (kopf_rest, _) = rest.split_once("<<<END DIFF ").expect("DIFF-Ende fehlt");
    kopf_rest.split_once(">>>\n").unwrap().1.to_owned()
}

const README_ALT: &str = "# Titel\n\nKontakt: kontakt@example.org\n";

#[test]
fn reviewer_bekommt_den_diff_mit_entfernten_zeilen_und_in_jeder_runde_den_passenden() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    fs::write(w.cwd.join("README.md"), README_ALT).unwrap();
    // Runde 1: der Umsetzer aendert die Ueberschrift und entfernt dabei den Kontaktabschnitt;
    // der Reviewer erkennt die Regression im Diff und loest die Reparatur aus. Die Reparatur
    // stellt den Kontakt wieder her und haengt eine Zeile an.
    let repariert = format!("{README_ALT}Neue Zeile\n");
    let skript = mit(
        vec![plan_antwort(&["README.md"])],
        mit(
            schreiben("README.md", "# Neuer Titel\n"),
            mit(
                vec![review(
                    true,
                    "unsatisfied",
                    json!([{"severity": "high", "path": "README.md", "line": null,
                            "message": "Kontakt entfernt", "repair_goal": "Kontakt wiederherstellen"}]),
                )],
                mit(schreiben("README.md", &repariert), vec![review_gut()]),
            ),
        ),
    );
    let (o, _kette, e, server) = lauf(&w, &skript, &["--check-json", r#"["true"]"#]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let (verdict, _, reparaturen) = bereit(&e).unwrap();
    assert_eq!((verdict, reparaturen), (KettenUrteil::Pass, 1));
    let prompts = reviewer_prompts(&server);
    assert_eq!(prompts.len(), 2, "ein Reviewer je Runde");
    // Runde 1: entfernte Zeile und neue Ueberschrift stehen im DIFF-Block.
    let d1 = diff_block_von(&prompts[0]);
    assert!(d1.starts_with("=== \"README.md\" (changed)\n"), "{d1}");
    assert!(d1.contains("\n-Kontakt: kontakt@example.org\n"), "{d1}");
    assert!(
        d1.contains("\n-# Titel\n") && d1.contains("\n+# Neuer Titel"),
        "{d1}"
    );
    // Der Reviewer-Text erklaert den Block; der Pfad steht auch in PATHS.
    assert!(prompts[0].contains("The DIFF block, created by the host"));
    assert!(prompts[0].contains("BEGIN PATHS"));
    // Runde 2: der Diff gehoert zum reparierten Kandidaten, nicht zum ersten.
    let d2 = diff_block_von(&prompts[1]);
    assert!(d2.contains("\n+Neue Zeile"), "{d2}");
    assert!(!d2.contains("\n-"), "nichts mehr entfernt: {d2}");
    assert!(!d2.contains("Neuer Titel"), "{d2}");
    // Reparatur- und Planer-Prompt bekommen keinen Diff (Nicht-Ziel).
    for a in anfragen(&server) {
        let p = prompt_von(&a);
        if p.contains("IMPLEMENTER") || p.contains("PLANNER") {
            assert!(!p.contains("BEGIN DIFF"), "Diff im Nicht-Reviewer-Prompt");
        }
    }
}

/// Antwort des Umsetzers (Zugriff exec): ein Shell-Befehl, danach der Abschlusstext.
fn befehl_ausfuehren(befehl: &str) -> Vec<Value> {
    vec![
        modell_antwort(
            json!({"role": "assistant", "content": null, "tool_calls": [{
                "id": "c1", "type": "function",
                "function": {"name": "execute_command",
                             "arguments": json!({"command": befehl, "timeout_s": 30}).to_string()}
            }]}),
            "deepseek-flash",
        ),
        text_antwort("fertig"),
    ]
}

#[test]
fn reviewer_bekommt_bei_geloeschtem_ordner_die_dateien_mit_inhalt() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    fs::create_dir_all(w.cwd.join("docs/sub")).unwrap();
    fs::write(
        w.cwd.join("docs/a.md"),
        "Kontakt: a@example.org\nzweite Zeile\n",
    )
    .unwrap();
    fs::write(w.cwd.join("docs/sub/b.md"), "Impressum\n").unwrap();
    fs::write(w.cwd.join("docs/bild.bin"), [0xff, 0xfe, 0x00, 0x01]).unwrap();
    // Der Umsetzer loescht den ganzen Ordner docs; die Overlay-Schicht haelt ihn als
    // Whiteout, der Kandidatenstand fuehrt die Dateien darin nicht einzeln.
    let skript = mit(
        vec![plan_antwort(&["docs"])],
        mit(befehl_ausfuehren("rm -r docs"), vec![review_gut()]),
    );
    let (o, _kette, e, server) = lauf(&w, &skript, &["--access", "exec"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(bereit(&e).is_some(), "{}", text(&o));
    // Die Basis bleibt bis zur Uebernahme unberuehrt.
    assert!(w.cwd.join("docs/a.md").is_file());
    let prompts = reviewer_prompts(&server);
    assert_eq!(prompts.len(), 1);
    let d = diff_block_von(&prompts[0]);
    assert!(
        d.contains(
            "=== \"docs/a.md\" (deleted)\n@@ -1,2 +1,0 @@\n-Kontakt: a@example.org\n-zweite Zeile"
        ),
        "{d}"
    );
    assert!(
        d.contains("=== \"docs/sub/b.md\" (deleted)\n@@ -1,1 +1,0 @@\n-Impressum"),
        "{d}"
    );
    assert!(
        d.contains(
            "=== \"docs/bild.bin\" (deleted)\n[note: binary or non-UTF-8 content, not shown]"
        ),
        "{d}"
    );
    // Alle Dateien sind sichtbar. Der redundante Ordner-Vermerk entfaellt.
    assert_eq!(
        d.lines().filter(|z| z.starts_with("=== ")).count(),
        3,
        "{d}"
    );
    assert!(!d.contains("=== \"docs\" (deleted)"), "{d}");
    // Nur Host-Vermerke beginnen mit `[`.
    for z in d.lines() {
        assert!(
            z.starts_with("=== ") || z.starts_with("@@ ") || z.starts_with([' ', '-', '+', '[']),
            "freie Zeile: {z:?}"
        );
    }
    assert!(
        prompts[0].len() <= kalnor::kette::prompts::REVIEWER_PROMPT_MAX,
        "{} Bytes",
        prompts[0].len()
    );
}

#[test]
fn ordner_mit_ignoriertem_inhalt_stoppt_vor_dem_review() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let datei = w.cwd.join("docs/node_modules/pkg/index.js");
    fs::create_dir_all(datei.parent().unwrap()).unwrap();
    fs::write(&datei, "geheimer-modulinhalt\n").unwrap();
    fs::write(w.cwd.join("docs/a.md"), "bleibt").unwrap();
    let skript = mit(
        vec![plan_antwort(&["docs"])],
        mit(befehl_ausfuehren("rm -r docs"), vec![review_gut()]),
    );
    let (o, _kette, e, server) = lauf(&w, &skript, &["--access", "exec"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("path_violation"), "{}", text(&o));
    assert!(bereit(&e).is_none());
    assert!(reviewer_prompts(&server).is_empty());
    assert!(
        !anfragen(&server)
            .iter()
            .any(|a| a.to_string().contains("geheimer-modulinhalt"))
    );
    assert_eq!(fs::read(&datei).unwrap(), b"geheimer-modulinhalt\n");
    assert_eq!(fs::read(w.cwd.join("docs/a.md")).unwrap(), b"bleibt");
}

#[test]
fn zweiter_review_versuch_bekommt_denselben_diff() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    fs::write(w.cwd.join("README.md"), README_ALT).unwrap();
    let skript = mit(
        vec![plan_antwort(&["README.md"])],
        mit(
            schreiben("README.md", "# Neuer Titel\n"),
            vec![text_antwort("kein JSON"), review_gut()],
        ),
    );
    let (o, _kette, _e, server) = lauf(&w, &skript, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let prompts = reviewer_prompts(&server);
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1].contains("BEGIN VALIDATION"));
    let (d1, d2) = (diff_block_von(&prompts[0]), diff_block_von(&prompts[1]));
    assert!(d1.contains("\n-Kontakt: kontakt@example.org\n"), "{d1}");
    assert_eq!(d1, d2);
}

#[test]
fn pruefung_ohne_startbaren_befehl_ist_ein_infrastrukturfehler() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let (o, _k, e, _s) = lauf(
        &w,
        &skript_plan_impl(),
        &["--check-json", r#"["/nonexistent/programm"]"#],
    );
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert_eq!(
        schritte(&e).last(),
        Some(&(KettenSchritt::Check, 1, KettenAusgang::Error))
    );
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Error);
    assert!(detail.contains("Check infrastructure error"), "{detail}");
    assert!(!typen(&e).iter().any(|t| t == "review_recorded"));
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

#[test]
fn ignorierte_eintraege_werden_vor_dem_pruefen_entfernt_und_gemeldet() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let mut s = vec![plan_antwort(&["src", "node_modules"])];
    s.extend(schreiben("node_modules/x.js", "x\n"));
    s.extend(schreiben("src/neu.rs", "fn n() {}\n"));
    // Zwei Schreibaufrufe nacheinander: der Umsetzer-Lauf besteht aus drei Antworten.
    let skript = {
        let plan = s.remove(0);
        let mut v = vec![plan];
        v.push(s[0].clone()); // tool call node_modules
        v.push(s[2].clone()); // tool call src/neu.rs
        v.push(text_antwort("fertig"));
        v.push(review_gut());
        v
    };
    let (o, _k, e, _s) = lauf(
        &w,
        &skript,
        &["--check-json", r#"["test","-f","src/neu.rs"]"#],
    );
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let entfernt = e
        .iter()
        .find_map(|x| match &x.payload {
            Payload::ChainStepFinished(f) if f.step == KettenSchritt::Check => {
                f.ignored_removed.clone()
            }
            _ => None,
        })
        .expect("ignored_removed fehlt");
    assert!(
        entfernt.iter().any(|p| p.starts_with("node_modules")),
        "{entfernt:?}"
    );
    // Der Kandidat enthaelt nur noch src/neu.rs.
    let (_, _, _) = bereit(&e).unwrap();
    let paths: Vec<String> = e
        .iter()
        .find_map(|x| match &x.payload {
            Payload::ChainReady(r) => Some(r.changed_paths.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(paths, ["src/neu.rs"]);
}

// ---------- Stand und Basis ----------

#[test]
fn basisaenderung_an_nicht_geaenderter_datei_beendet_die_kette_mit_base_changed() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let skript = mit(skript_plan_impl(), vec![review_gut()]);
    let server = fake(&skript, &w.pause);
    let kind = chain_pausiert(&w, &server, "review.done", &[], "Lege src/neu.rs an.");
    warte_auf(&w, "review.done");
    // README.md gehoert nicht zum Kandidaten, aendert aber den Basis-Baum-Hash.
    fs::write(w.cwd.join("README.md"), "von aussen geaendert\n").unwrap();
    weiter(&w, "review.done");
    let o = warte_ausgabe(kind);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let e = ereignisse(&w, &run_id(&o));
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Error);
    assert!(detail.contains("base_changed"), "{detail}");
    assert!(bereit(&e).is_none());
    assert!(reservierung_frei(&w));
}

#[test]
fn standaenderung_nach_dem_review_oder_vor_ready_beendet_die_kette() {
    if !umgebung_ok() {
        return;
    }
    for stelle in ["review.done", "ready.before"] {
        let w = welt();
        let skript = mit(skript_plan_impl(), vec![review_gut()]);
        let server = fake(&skript, &w.pause);
        let kind = chain_pausiert(&w, &server, stelle, &[], "Lege src/neu.rs an.");
        warte_auf(&w, stelle);
        // Der Kandidat wird hinter dem Ruecken der Kette veraendert.
        let kette = {
            let l = ledger(&w);
            l.lauf_ids()
                .unwrap()
                .into_iter()
                .map(|id| l.ereignisse(&id).unwrap())
                .find(|e| {
                    e.iter()
                        .any(|x| matches!(x.payload, Payload::ChainStarted(_)))
                })
                .unwrap()
        };
        let wc = workcopy_id(&kette);
        let ziel = w.daten.join("worktrees").join(&wc).join("oben/src/neu.rs");
        fs::write(&ziel, "fn heimlich() {}\n").unwrap();
        weiter(&w, stelle);
        let o = warte_ausgabe(kind);
        assert_eq!(o.status.code(), Some(1), "{stelle}: {}", text(&o));
        let e = ereignisse(&w, &run_id(&o));
        let (status, detail) = ende_status(&e);
        assert_eq!(status, LaufEndStatus::Error, "{stelle}");
        assert!(detail.contains("candidate_mismatch"), "{stelle}: {detail}");
        assert!(bereit(&e).is_none(), "{stelle}");
    }
}

// ---------- Budget und Grenzen ----------

#[test]
fn budget_ueberschreitung_beendet_die_kette_mit_timeout_budget() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // 1 Mikro-USD: schon der Planer-Lauf kostet mehr.
    let (o, _k, e, _s) = lauf(&w, &skript_plan_impl(), &["--budget-usd", "0.000001"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Timeout);
    assert!(detail.starts_with("budget:"), "{detail}");
    assert!(bereit(&e).is_none());
    assert!(!schritte(&e).iter().any(|s| s.0 == KettenSchritt::Implement));
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

#[test]
fn unbekannte_kosten_bei_gesetztem_budget_sind_ein_stopp() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Das bediente Modell hat keinen Preis: die Kosten sind unbekannt.
    let unbekannt = modell_antwort(
        json!({"role": "assistant", "content": plan(&["src"]).to_string()}),
        "deepseek-ohne-preis",
    );
    let skript = mit(vec![unbekannt], schreiben("src/neu.rs", "x\n"));
    let (o, _k, e, _s) = lauf(&w, &skript, &["--budget-usd", "5"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Timeout);
    assert!(detail.starts_with("unknown_cost:"), "{detail}");
    // Ohne Budget laeuft dieselbe Kette weiter (Kosten unbekannt ist dann kein Stopp).
    let w2 = welt();
    let unbekannt = modell_antwort(
        json!({"role": "assistant", "content": plan(&["src"]).to_string()}),
        "deepseek-ohne-preis",
    );
    let skript = mit(
        mit(vec![unbekannt], schreiben("src/neu.rs", "x\n")),
        vec![review_gut()],
    );
    let (o2, _k2, e2, _s2) = lauf(&w2, &skript, &[]);
    assert_eq!(o2.status.code(), Some(0), "{}", text(&o2));
    assert_eq!(bereit(&e2).unwrap().0, KettenUrteil::PassUnchecked);
}

#[test]
fn max_steps_endet_vor_dem_noetigen_schritt() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Plan (1) und Umsetzen (2) sind erlaubt, das Review (3) nicht mehr.
    let (o, _k, e, _s) = lauf(&w, &skript_plan_impl(), &["--max-steps", "2"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Timeout);
    assert!(detail.starts_with("max_steps:"), "{detail}");
    assert!(!typen(&e).iter().any(|t| t == "review_recorded"));
    assert!(reservierung_frei(&w));
}

#[test]
fn kettenzeit_erschoepft_beendet_den_schritt_und_die_kette_mit_timeout() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let skript = vec![text_antwort_mit_verzoegerung("zu spaet", 30_000)];
    let begonnen = Instant::now();
    let (o, _k, e, _s) = lauf(&w, &skript, &["--timeout", "2"]);
    assert!(begonnen.elapsed() < Duration::from_secs(25));
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Timeout);
    assert!(detail.starts_with("chain_time:"), "{detail}");
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

// ---------- Abbruch ----------

#[test]
fn abbruch_waehrend_eines_schritts_hinterlaesst_keine_reste() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Die Antwort des Planers dauert 60 s: der Schritt laeuft, wenn abgebrochen wird.
    let skript = vec![text_antwort_mit_verzoegerung("zu spaet", 60_000)];
    let server = fake(&skript, &w.pause);
    let kind = chain_pausiert(&w, &server, "plan.after_start", &[], "Lege src/neu.rs an.");
    warte_auf(&w, "plan.after_start");
    weiter(&w, "plan.after_start");
    // Kette ermitteln.
    let kette = {
        let l = ledger(&w);
        let ende = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(id) = l.lauf_ids().unwrap().into_iter().find(|id| {
                l.ereignisse(id)
                    .unwrap()
                    .iter()
                    .any(|x| matches!(x.payload, Payload::ChainStepStarted(_)))
            }) {
                break id.as_str().to_owned();
            }
            assert!(Instant::now() < ende, "keine Kette");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    // Der Schrittlauf muss laufen, wenn abgebrochen wird. `chain_step_started` steht vor dem
    // Start des Kindes; ohne dieses Warten kam der Abbruch bei langsamem Start (Last) vor
    // `run_started` des Kindes, der Schrittlauf hatte dann keinen Ledger-Eintrag
    // (`LaufFehlt` beim Lesen seines Zustands unten). Dieser Fall ist erlaubt und hat seinen
    // eigenen Test (`abbruch_vor_der_schrittfreigabe_des_kindes_endet_als_abbruch`).
    {
        let l = ledger(&w);
        let schritt = ereignisse(&w, &kette)
            .iter()
            .find_map(|x| match &x.payload {
                Payload::ChainStepStarted(s) => s.step_run_id.clone(),
                _ => None,
            })
            .unwrap();
        let schritt = RunId::parse(&schritt).unwrap();
        let ende = Instant::now() + Duration::from_secs(60);
        while !l.ereignisse(&schritt).is_ok_and(|ev| {
            ev.iter()
                .any(|x| matches!(x.payload, Payload::RunStarted(_)))
        }) {
            assert!(Instant::now() < ende, "der Schrittlauf meldete sich nie an");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let c = cli(&w, &["chain", "cancel", &kette]);
    assert_eq!(c.status.code(), Some(0), "{}", text(&c));
    let o = warte_ausgabe(kind);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let e = ereignisse(&w, &kette);
    let (status, _) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Killed);
    assert_eq!(
        schritte(&e),
        [(KettenSchritt::Plan, 1, KettenAusgang::Cancelled)]
    );
    assert!(bereit(&e).is_none());
    // Keine Reste: Reservierung frei, keine PID-Dateien, der Schrittlauf ist beendet.
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
    let schritt = e
        .iter()
        .find_map(|x| match &x.payload {
            Payload::ChainStepStarted(s) => s.step_run_id.clone(),
            _ => None,
        })
        .unwrap();
    let zustand = ledger(&w)
        .zustand(&RunId::parse(&schritt).unwrap())
        .unwrap()
        .zustand;
    assert!(terminal(&zustand) || zustand == "unknown", "{zustand}");
    assert!(
        w.daten
            .join("chains")
            .join(&kette)
            .join("cancel_requested")
            .exists()
    );
    // Cancel auf eine beendete Kette ist harmlos.
    let nochmal = cli(&w, &["chain", "cancel", &kette]);
    assert_eq!(nochmal.status.code(), Some(0), "{}", text(&nochmal));
    assert!(String::from_utf8_lossy(&nochmal.stdout).contains("already finished"));
}

/// Rennen beim Kettenabbruch: `chain cancel` kommt, waehrend das Schritt-Kind seine
/// Schrittfreigabe noch nicht eingeloest hat. Das Kind verweigert die Freigabe wegen des
/// Abbruchs und ist beendet, bevor der Supervisor das Warten beginnt: das ist ein
/// Abbruch (Kette Killed, Schritt Cancelled), kein Fehler. Beide Seiten stehen an
/// Pausenhaken (nur Debug-Builds), die Reihenfolge ist also fest.
#[test]
fn abbruch_vor_der_schrittfreigabe_des_kindes_endet_als_abbruch() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let skript = vec![text_antwort_mit_verzoegerung("zu spaet", 60_000)];
    let server = fake(&skript, &w.pause);
    let mut b = chain_befehl(&w, &server, &[], "Lege src/neu.rs an.");
    b.env("KALNOR_CHAIN_TEST_PAUSE", "plan.after_start")
        .env("KALNOR_CHAIN_TEST_PAUSE_DIR", &w.pause)
        .env("KALNOR_CHAIN_TEST_CHILD_PAUSE_DIR", &w.pause)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let kind = b.spawn().unwrap();
    // Supervisor: Kind gestartet; Kind: steht vor `freigabe_einloesen`.
    warte_auf(&w, "plan.after_start");
    warte_auf(&w, "kind.before_grant");
    let kind_pid = fs::read_to_string(w.pause.join("kind.before_grant.reached"))
        .unwrap()
        .trim()
        .to_owned();
    let kette = {
        let l = ledger(&w);
        let id = l
            .lauf_ids()
            .unwrap()
            .into_iter()
            .find(|id| {
                l.ereignisse(id)
                    .unwrap()
                    .iter()
                    .any(|x| matches!(x.payload, Payload::ChainStepStarted(_)))
            })
            .expect("keine Kette");
        id.as_str().to_owned()
    };
    // `chain cancel` wartet auf das Kettenende: im Hintergrund starten, nur die Marke abwarten.
    let mut cancel = gemeinsam::kalnor_befehl();
    cancel
        .env("KALNOR_DATA", &w.daten)
        .env("XDG_CACHE_HOME", &w.cache)
        .args(["chain", "cancel", &kette])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let cancel = cancel.spawn().unwrap();
    let marke = w.daten.join("chains").join(&kette).join("cancel_requested");
    let frist = Instant::now() + Duration::from_secs(20);
    while !marke.exists() {
        assert!(Instant::now() < frist, "keine Abbruchmarke");
        std::thread::sleep(Duration::from_millis(10));
    }
    // Das Kind laeuft weiter, verweigert die Freigabe und endet (Zombie oder weg).
    weiter(&w, "kind.before_grant");
    let ende = Instant::now() + Duration::from_secs(30);
    loop {
        let beendet = match fs::read_to_string(format!("/proc/{kind_pid}/stat")) {
            Ok(stat) => stat
                .rsplit(')')
                .next()
                .is_some_and(|rest| rest.trim_start().starts_with('Z')),
            Err(_) => true,
        };
        if beendet {
            break;
        }
        assert!(Instant::now() < ende, "Kind endete nie");
        std::thread::sleep(Duration::from_millis(10));
    }
    // Erst jetzt darf der Supervisor warten: er sieht ein beendetes Kind.
    weiter(&w, "plan.after_start");
    let o = warte_ausgabe(kind);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let e = ereignisse(&w, &kette);
    let (status, _) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Killed, "{}", text(&o));
    assert_eq!(
        schritte(&e),
        [(KettenSchritt::Plan, 1, KettenAusgang::Cancelled)]
    );
    assert!(bereit(&e).is_none());
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
    let c = warte_ausgabe(cancel);
    assert_eq!(c.status.code(), Some(0), "{}", text(&c));
}

// ---------- Sperren und Freigabe ----------

#[test]
fn waehrend_der_kette_lehnen_apply_discard_schreiblauf_und_zweite_kette_ab() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let skript = vec![text_antwort_mit_verzoegerung("zu spaet", 60_000)];
    let server = fake(&skript, &w.pause);
    let kind = chain_pausiert(&w, &server, "plan.after_start", &[], "Lege src/neu.rs an.");
    warte_auf(&w, "plan.after_start");
    // Eine lebende Kette: Reservierung mit lebendem Owner.
    let r = kalnor::kette::reservierung::lesen_fuer(&w.daten, &w.cwd)
        .unwrap()
        .expect("Reservierung fehlt");
    assert_eq!(r.owner_lebt(), kalnor::kette::dateien::OwnerLeben::Lebt);
    // Irgendeine Lauf-ID fuer apply/discard: die der Kette.
    let kette = r.chain_run_id.clone();
    for befehl in ["apply", "discard"] {
        let o = cli(&w, &[befehl, &kette]);
        assert_eq!(o.status.code(), Some(5), "{befehl}: {}", text(&o));
        assert!(text(&o).contains(&kette), "{}", text(&o));
    }
    // Zweite Kette auf denselben Ordner.
    let zweite = ausfuehren(chain_befehl(&w, &server, &[], "noch eine"));
    assert_eq!(zweite.status.code(), Some(5), "{}", text(&zweite));
    assert!(text(&zweite).contains("reserved"), "{}", text(&zweite));
    // Ein gewoehnlicher Schreiblauf auf den Ordner.
    let mut b = gemeinsam::kalnor_befehl();
    b.env("KALNOR_DATA", &w.daten)
        .env("DEEPSEEK_API_KEY", "x")
        .env(
            "KALNOR_PROVIDER_BASE_URL",
            format!("http://127.0.0.1:{}", server.port),
        )
        .args([
            "run",
            "--backend",
            "deepseek",
            "--class",
            "external",
            "--access",
            "write",
        ])
        .arg("--cwd")
        .arg(&w.cwd)
        .args(["--", "schreibe etwas"]);
    let lauf = ausfuehren(b);
    assert_ne!(lauf.status.code(), Some(0), "{}", text(&lauf));
    assert!(text(&lauf).contains("reserved"), "{}", text(&lauf));
    // Der Supervisor laeuft weiter (Pausenhaken); die Kette endet auf Abbruch.
    weiter(&w, "plan.after_start");
    let c = cli(&w, &["chain", "cancel", &kette]);
    assert_eq!(c.status.code(), Some(0), "{}", text(&c));
    let _ = warte_ausgabe(kind);
    assert!(reservierung_frei(&w));
}

#[test]
fn fremder_schrittlauf_mit_falscher_nonce_kommt_nicht_an_die_arbeitskopie() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let skript = skript_plan_impl();
    let server = fake(&skript, &w.pause);
    let kind = chain_pausiert(
        &w,
        &server,
        "implement.before_start",
        &[],
        "Lege src/neu.rs an.",
    );
    warte_auf(&w, "implement.before_start");
    // Die Freigabe des Umsetzers liegt bereit, aber noch niemand hat sie eingeloest.
    let kette = kalnor::kette::reservierung::lesen_fuer(&w.daten, &w.cwd)
        .unwrap()
        .unwrap()
        .chain_run_id;
    let steps = w.daten.join("chains").join(&kette).join("steps");
    let grant = fs::read_dir(&steps)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .find(|n| n.ends_with(".grant"))
        .expect("keine Freigabe");
    let schritt = grant.trim_end_matches(".grant").to_owned();
    // Fremder Lauf mit den richtigen IDs, aber falscher Nonce und Schreibzugriff.
    let falsch = "0".repeat(64);
    let mut b = gemeinsam::kalnor_befehl();
    b.env("KALNOR_DATA", &w.daten)
        .env("DEEPSEEK_API_KEY", "x")
        .env(
            "KALNOR_PROVIDER_BASE_URL",
            format!("http://127.0.0.1:{}", server.port),
        )
        .args([
            "run",
            "--backend",
            "deepseek",
            "--class",
            "external",
            "--access",
            "write",
        ])
        .args(["--skills", "none", "--step-grant-fd", "0", "--prompt-stdin"])
        .arg("--cwd")
        .arg(&w.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut fremd = b.spawn().unwrap();
    {
        use std::io::Write;
        let mut si = fremd.stdin.take().unwrap();
        writeln!(si, "grant {kette} {schritt} {falsch}").unwrap();
        writeln!(si, "Schreibe heimlich").unwrap();
    }
    let fremd = warte_ausgabe(fremd);
    assert_ne!(fremd.status.code(), Some(0), "{}", text(&fremd));
    assert!(text(&fremd).contains("nonce"), "{}", text(&fremd));
    // Ohne jede Freigabe: keine Zeile, kein Lauf.
    let mut b = gemeinsam::kalnor_befehl();
    b.env("KALNOR_DATA", &w.daten)
        .args([
            "run",
            "--backend",
            "deepseek",
            "--class",
            "external",
            "--access",
            "write",
        ])
        .args(["--skills", "none", "--step-grant-fd", "0", "--prompt-stdin"])
        .arg("--cwd")
        .arg(&w.cwd);
    let ohne = {
        b.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        warte_ausgabe(b.spawn().unwrap())
    };
    assert_ne!(ohne.status.code(), Some(0), "{}", text(&ohne));
    // Die Kette laeuft weiter: ihre Freigabe ist verbraucht, der echte Schritt scheitert.
    weiter(&w, "implement.before_start");
    let o = warte_ausgabe(kind);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let e = ereignisse(&w, &kette);
    assert_eq!(ende_status(&e).0, LaufEndStatus::Error);
    assert!(bereit(&e).is_none());
    // Nichts wurde in die Arbeitskopie geschrieben; der fremde Lauf legte keine an.
    assert!(!w.cwd.join("src/neu.rs").exists());
    let wc = workcopy_id(&e);
    let oben = w.daten.join("worktrees").join(&wc).join("oben");
    assert!(!oben.join("src/neu.rs").exists());
    assert!(
        ledger(&w)
            .ereignisse(&RunId::parse(&schritt).unwrap())
            .map_or(true, |ev| {
                !ev.iter()
                    .any(|x| matches!(x.payload, Payload::RunStarted(_)))
            }),
        "der fremde Lauf darf die vorgegebene Lauf-ID nicht bekommen"
    );
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

// ---------- Supervisor-Kill und Recovery ----------

/// Beendet den Supervisor an `stelle` hart und prueft das Verhalten bis zur Recovery.
fn kill_und_recover(stelle: &str, skript: &[Value], ziel_apply_nach_recover: bool) {
    let w = welt();
    let server = fake(skript, &w.pause);
    let mut kind = chain_pausiert(
        &w,
        &server,
        stelle,
        &["--check-json", r#"["test","-f","src/neu.rs"]"#],
        "Lege src/neu.rs an.",
    );
    warte_auf(&w, stelle);
    let kette = kalnor::kette::reservierung::lesen_fuer(&w.daten, &w.cwd)
        .unwrap()
        .expect("Reservierung fehlt")
        .chain_run_id;
    // Ein vom Supervisor gestartetes Kind lebt (falls es eines gibt).
    let kinder: Vec<(u32, u64)> = fs::read_dir(w.daten.join("chains").join(&kette).join("steps"))
        .map(|d| {
            d.flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".child"))
                .filter_map(|e| {
                    let t = fs::read_to_string(e.path()).ok()?;
                    let mut p = t.split_whitespace();
                    Some((p.next()?.parse().ok()?, p.next()?.parse().ok()?))
                })
                .collect()
        })
        .unwrap_or_default();
    // Nach dem Kindstart: erst warten, bis das Kind die Freigabe eingeloest und sich im
    // Ledger angemeldet hat (PID-Datei). Ein Kill in den ersten Millisekunden nach dem
    // Start laesst das Kind an der Owner-Pruefung scheitern; auch das ist erlaubt,
    // beweist aber keinen Ueberlebenden.
    if stelle.ends_with("after_start") {
        let ende = Instant::now() + Duration::from_secs(30);
        while fs::read_dir(w.daten.join("pid")).map_or(true, |mut d| d.next().is_none()) {
            assert!(Instant::now() < ende, "{stelle}: Kind meldete sich nie an");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    // Harter Kill des Supervisors (SIGKILL): keine Aufraeumarbeit mehr.
    kind.kill().unwrap();
    let _ = kind.wait();
    if stelle.ends_with("after_start") {
        assert!(
            !kinder.is_empty(),
            "{stelle}: kein Kindprozess festgehalten"
        );
        assert!(
            kinder.iter().any(|(pid, _)| lebt(*pid)),
            "{stelle}: das Kind sollte noch leben"
        );
    }
    // Zwischen Kill und recover: apply, discard und zweite Kette werden abgelehnt.
    for befehl in ["apply", "discard"] {
        let o = cli(&w, &[befehl, &kette]);
        assert_eq!(o.status.code(), Some(5), "{stelle} {befehl}: {}", text(&o));
        assert!(text(&o).contains("recover"), "{stelle}: {}", text(&o));
    }
    let zweite = ausfuehren(chain_befehl(&w, &server, &[], "zweite Kette"));
    assert_eq!(zweite.status.code(), Some(5), "{stelle}: {}", text(&zweite));
    assert!(
        text(&zweite).contains("recover"),
        "{stelle}: {}",
        text(&zweite)
    );
    assert!(
        !reservierung_frei(&w),
        "{stelle}: Reservierung muss stehen bleiben"
    );
    // Recovery: beendet Ueberlebende, setzt orphaned, gibt frei.
    let r = cli(&w, &["recover"]);
    assert_eq!(r.status.code(), Some(0), "{stelle}: {}", text(&r));
    assert!(text(&r).contains(&kette), "{stelle}: {}", text(&r));
    assert!(reservierung_frei(&w), "{stelle}: Reservierung nach recover");
    assert!(keine_pid_reste(&w), "{stelle}: PID-Dateien");
    for (pid, _) in &kinder {
        assert!(!lebt(*pid), "{stelle}: Kind {pid} lebt noch");
    }
    let e = ereignisse(&w, &kette);
    let (status, _) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Orphaned, "{stelle}");
    assert_eq!(
        ledger(&w)
            .zustand(&RunId::parse(&kette).unwrap())
            .unwrap()
            .zustand,
        "unknown"
    );
    // Offene Schrittlaeufe sind nicht mehr offen.
    for x in &e {
        if let Payload::ChainStepStarted(s) = &x.payload
            && let Some(id) = &s.step_run_id
        {
            // Ein Schrittlauf, der nie gestartet wurde, hat keinen Ledger-Eintrag.
            if let Ok(z) = ledger(&w).zustand(&RunId::parse(id).unwrap()) {
                assert!(
                    terminal(&z.zustand) || z.zustand == "unknown",
                    "{stelle}: Schrittlauf {id} im Zustand {}",
                    z.zustand
                );
            }
        }
    }
    if stelle == "ready.after" {
        // Das Urteil bleibt sichtbar, obwohl die Kette orphaned ist.
        assert!(bereit(&e).is_some());
        let s = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
        assert_eq!(s["verdict"], "pass");
        assert_eq!(s["status"], "orphaned");
    }
    // Wiederholbar: der zweite Aufruf findet nichts mehr zu tun.
    let nochmal = cli(&w, &["recover"]);
    assert_eq!(
        nochmal.status.code(),
        Some(0),
        "{stelle}: {}",
        text(&nochmal)
    );
    assert!(
        !text(&nochmal).contains(&kette),
        "{stelle}: {}",
        text(&nochmal)
    );
    // Danach sind apply und eine neue Kette nicht mehr durch die Reservierung blockiert.
    let ue = cli(&w, &["apply", &kette]);
    if ziel_apply_nach_recover {
        assert_eq!(ue.status.code(), Some(0), "{stelle}: {}", text(&ue));
        assert!(w.cwd.join("src/neu.rs").exists());
    } else {
        assert_ne!(ue.status.code(), Some(5), "{stelle}: {}", text(&ue));
    }
}

fn verzoegert(mut s: Vec<Value>, index: usize, ms: u64) -> Vec<Value> {
    s[index]["delay_ms"] = json!(ms);
    s
}

#[test]
fn supervisor_kill_vor_dem_kindstart_dann_recover() {
    if !umgebung_ok() {
        return;
    }
    kill_und_recover("implement.before_start", &skript_plan_impl(), false);
}

#[test]
fn supervisor_kill_nach_dem_kindstart_beendet_den_ueberlebenden_schrittlauf() {
    if !umgebung_ok() {
        return;
    }
    // Die erste Antwort des Umsetzers (Index 1) dauert lange: das Kind lebt beim Kill.
    kill_und_recover(
        "implement.after_start",
        &verzoegert(skript_plan_impl(), 1, 60_000),
        false,
    );
}

#[test]
fn supervisor_kill_nach_kindende_vor_chain_step_finished_dann_recover() {
    if !umgebung_ok() {
        return;
    }
    kill_und_recover("implement.after_end", &skript_plan_impl(), true);
}

#[test]
fn supervisor_kill_nach_chain_ready_vor_run_finished_dann_recover() {
    if !umgebung_ok() {
        return;
    }
    let skript = mit(skript_plan_impl(), vec![review_gut()]);
    kill_und_recover("ready.after", &skript, true);
}

// ---------- Schnittstellen ----------

#[test]
fn chain_befehle_haben_die_spec_optionen() {
    use clap::CommandFactory;
    let cli = kalnor::cli::Cli::command();
    let chain = cli.find_subcommand("chain").expect("chain");
    for name in ["run", "status", "cancel"] {
        assert!(chain.find_subcommand(name).is_some(), "{name}");
    }
    let run = chain.find_subcommand("run").unwrap();
    for lang in [
        "cwd",
        "class",
        "plan",
        "implement",
        "review",
        "plan-effort",
        "implement-effort",
        "review-effort",
        "access",
        "check-json",
        "max-repairs",
        "budget-usd",
        "max-steps",
        "timeout",
        "prompt-stdin",
    ] {
        assert!(
            run.get_arguments().any(|a| a.get_long() == Some(lang)),
            "--{lang}"
        );
    }
    use clap::Parser;
    use kalnor::cli::{Befehl, Cli};
    let gut = Cli::try_parse_from([
        "kalnor",
        "chain",
        "run",
        "--cwd",
        "/tmp",
        "--check-json",
        "[\"a\"]",
        "--check-json",
        "[\"b\"]",
        "--max-repairs",
        "0",
        "--",
        "Auftrag",
        "mit",
        "Worten",
    ])
    .unwrap();
    match gut.befehl {
        Befehl::Chain(c) => match c.befehl {
            kalnor::cli::ChainBefehl::Run(r) => {
                assert_eq!(r.check_json.len(), 2);
                assert_eq!(r.max_repairs, Some(0));
                assert_eq!(r.prompt, ["Auftrag", "mit", "Worten"]);
            }
            _ => panic!("kein run"),
        },
        _ => panic!("kein chain"),
    }
    for schlecht in [
        vec!["--max-repairs", "2"],
        vec!["--access", "read"],
        vec!["--class", "geheim"],
        vec!["--plan-effort", "extreme"],
    ] {
        let mut a = vec!["kalnor", "chain", "run", "--cwd", "/tmp"];
        a.extend(schlecht);
        a.extend(["--", "x"]);
        assert!(Cli::try_parse_from(a).is_err());
    }
}

#[test]
fn paritaet_chain_funktionen_stehen_in_funktionen_md_mit_web_zugang() {
    let vertrag = include_str!("../../../docs/funktionen.md");
    for (kennung, cli) in [
        ("chain.run", "kalnor chain run"),
        ("chain.status", "kalnor chain status"),
        ("chain.cancel", "kalnor chain cancel"),
    ] {
        let zeile = vertrag
            .lines()
            .find(|z| z.contains(&format!("`{kennung}`")))
            .unwrap_or_else(|| panic!("{kennung} fehlt in funktionen.md"));
        assert!(zeile.contains(cli), "CLI fehlt: {kennung}");
        // R21c: der Web-Teil ist vorhanden (die Routen prueft tests/web.rs).
        assert!(zeile.contains("/api/chains"), "Web-Route fehlt: {kennung}");
        assert!(
            !zeile.contains("geplant"),
            "noch als geplant markiert: {kennung}"
        );
    }
}

// ---------- Startfehler ----------

#[test]
fn startfehler_haben_exit_2_und_hinterlassen_weder_reservierung_noch_lauf() {
    let w = welt();
    let basis = |extra: &[&str]| -> Output {
        let mut b = gemeinsam::kalnor_befehl();
        b.env("KALNOR_DATA", &w.daten)
            .env("XDG_CACHE_HOME", &w.cache)
            .args(["chain", "run", "--cwd"])
            .arg(&w.cwd)
            .args(["--route", "fixed"])
            .args(extra);
        ausfuehren(b)
    };
    let faelle: [(&[&str], &str); 8] = [
        // Unbekanntes Backend beim Umsetzer.
        (
            &[
                "--implement",
                "unbekannt:gpt-x",
                "--access",
                "exec",
                "--",
                "A",
            ],
            "unbekanntes Backend",
        ),
        // Klasse local: alle Rollen sind Pflichtangabe.
        (&["--class", "local", "--", "A"], "requires"),
        // Reviewer nicht unabhaengig vom Umsetzer.
        (
            &[
                "--class",
                "external",
                "--implement",
                "deepseek:a",
                "--review",
                "deepseek:a",
                "--plan",
                "deepseek:p",
                "--",
                "A",
            ],
            "not independent",
        ),
        // Effort, den das Backend nicht kennt.
        (
            &[
                "--class",
                "external",
                "--plan",
                "deepseek:p",
                "--implement",
                "deepseek:a",
                "--review",
                "deepseek:b",
                "--plan-effort",
                "high",
                "--",
                "A",
            ],
            "Effort",
        ),
        (
            &[
                "--class",
                "external",
                "--plan",
                "deepseek:p",
                "--implement",
                "deepseek:a",
                "--review",
                "deepseek:b",
                "--check-json",
                "kein json",
                "--",
                "A",
            ],
            "check-json",
        ),
        (
            &[
                "--class",
                "external",
                "--plan",
                "deepseek:p",
                "--implement",
                "deepseek:a",
                "--review",
                "deepseek:b",
                "--budget-usd",
                "abc",
                "--",
                "A",
            ],
            "budget",
        ),
        (
            &[
                "--class",
                "external",
                "--plan",
                "deepseek:p",
                "--implement",
                "deepseek:a",
                "--review",
                "deepseek:b",
                "--max-steps",
                "0",
                "--",
                "A",
            ],
            "max-steps",
        ),
        // Leerer Auftrag.
        (
            &[
                "--class",
                "external",
                "--plan",
                "deepseek:p",
                "--implement",
                "deepseek:a",
                "--review",
                "deepseek:b",
            ],
            "Auftrag",
        ),
    ];
    for (args, hinweis) in faelle {
        let o = basis(args);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {}", text(&o));
        assert!(
            text(&o).contains(hinweis),
            "{args:?}: Hinweis {hinweis:?} fehlt in {}",
            text(&o)
        );
    }
    assert!(reservierung_frei(&w));
    let ids = ledger(&w).lauf_ids().unwrap();
    assert!(
        ids.is_empty(),
        "Startfehler duerfen keinen Lauf anlegen: {ids:?}"
    );
    // Keine Reste im Ketten-Ordner (ausser dem Sperrordner der Reservierung).
    let reste: Vec<_> = fs::read_dir(w.daten.join("chains"))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n != "locks")
                .collect()
        })
        .unwrap_or_default();
    assert!(reste.is_empty(), "{reste:?}");
}

#[test]
fn chain_status_listet_ketten_und_lehnt_fremde_laeufe_ab() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let skript = mit(skript_plan_impl(), vec![review_gut()]);
    let (o, kette, _e, _s) = lauf(&w, &skript, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let liste = cli(&w, &["chain", "status"]);
    assert!(
        String::from_utf8_lossy(&liste.stdout).contains(&kette),
        "{}",
        text(&liste)
    );
    // Ein Schrittlauf ist keine Kette.
    let e = ereignisse(&w, &kette);
    let schritt = e
        .iter()
        .find_map(|x| match &x.payload {
            Payload::ChainStepStarted(s) => s.step_run_id.clone(),
            _ => None,
        })
        .unwrap();
    let fremd = cli(&w, &["chain", "status", &schritt]);
    assert_eq!(fremd.status.code(), Some(2), "{}", text(&fremd));
    let fremd = cli(&w, &["chain", "cancel", &schritt]);
    assert_eq!(fremd.status.code(), Some(2), "{}", text(&fremd));
    // Die Kette erscheint auch in der allgemeinen Laufliste und in `events`.
    let status = cli(&w, &["status"]);
    assert!(String::from_utf8_lossy(&status.stdout).contains(&kette));
    let ev = cli(&w, &["events", &kette]);
    assert_eq!(ev.status.code(), Some(0), "{}", text(&ev));
    assert!(String::from_utf8_lossy(&ev.stdout).contains("chain_ready"));
}

#[test]
fn budget_wird_waehrend_des_schritts_beobachtet_und_bricht_den_schritt_ab() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Der Umsetzer macht eine teure erste Anfrage (Tool-Aufruf), die zweite dauert 60 s:
    // die Beobachtung sieht die Kosten im Ledger und bricht den Schritt ab.
    let teuer = teure_antwort(
        json!({"role": "assistant", "content": null, "tool_calls": [{
            "id": "c1", "type": "function",
            "function": {"name": "write_file",
                         "arguments": json!({"path": "src/neu.rs", "content": "x\n"}).to_string()}
        }]}),
    );
    let skript = vec![
        plan_antwort(&["src"]),
        teuer,
        text_antwort_mit_verzoegerung("zu spaet", 60_000),
    ];
    let begonnen = Instant::now();
    let (o, _k, e, _s) = lauf(&w, &skript, &["--budget-usd", "0.01"]);
    assert!(
        begonnen.elapsed() < Duration::from_secs(40),
        "der Schritt lief weiter"
    );
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Timeout);
    assert!(detail.starts_with("budget:"), "{detail}");
    assert!(detail.contains("overshoot"), "{detail}");
    assert_eq!(
        schritte(&e).last(),
        Some(&(KettenSchritt::Implement, 1, KettenAusgang::Timeout))
    );
    assert!(bereit(&e).is_none());
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

// ---------- Review-Befunde (Security) ----------

fn reservierte_kette(w: &Welt) -> String {
    kalnor::kette::reservierung::lesen_fuer(&w.daten, &w.cwd)
        .unwrap()
        .expect("Reservierung fehlt")
        .chain_run_id
}

fn tool_aufruf(pfad: &str) -> Value {
    json!({"role": "assistant", "content": null, "tool_calls": [{
        "id": "c1", "type": "function",
        "function": {"name": "write_file",
                     "arguments": json!({"path": pfad, "content": "x\n"}).to_string()}
    }]})
}

/// Befund 1: Aufraeumen braucht einen positiven Nachweis. Eine Lauf-cgroup mit Mitgliedern
/// wird auch ohne PID-Datei beendet und entfernt; sonst bleibt die Reservierung.
#[test]
fn cgroup_nachweis_beendet_mitglieder_auch_ohne_pid_datei() {
    if !umgebung_ok() {
        return;
    }
    let run = RunId::neu().unwrap();
    let cgroup = kalnor_runner::LaufCgroup::vorbereiten(&run, Path::new("/sys/fs/cgroup")).unwrap();
    let mut rest = Command::new("sleep").arg("60").spawn().unwrap();
    cgroup.eintragen(rest.id()).unwrap();
    assert!(cgroup.hat_mitglieder());
    kalnor::kette::schritt::cgroup_bestaetigen(cgroup.pfad()).expect("Nachweis");
    let _ = rest.wait();
    assert!(!cgroup.pfad().exists(), "cgroup muss weg sein");
    // Eine nie angelegte cgroup ist bestaetigt, ein nicht entfernbarer Pfad ist es nicht.
    kalnor::kette::schritt::cgroup_bestaetigen(cgroup.pfad()).unwrap();
}

/// Befund 2: die finalen Kosten des letzten (Review-)Schritts zaehlen vor `chain_ready`.
#[test]
fn teures_oder_unbekanntes_letztes_review_verhindert_chain_ready() {
    if !umgebung_ok() {
        return;
    }
    let review_json = json!({
        "plan_covers_request": true, "findings": [],
        "criteria": [{"ticket_id": "T1", "index": 0, "verdict": "satisfied", "reason": "x"}]
    })
    .to_string();
    // a) teuer: das Review kostet mehr als das Budget.
    let w = welt();
    let skript = mit(
        skript_plan_impl(),
        vec![teure_antwort(
            json!({"role": "assistant", "content": review_json}),
        )],
    );
    let (o, _k, e, _s) = lauf(&w, &skript, &["--budget-usd", "0.05"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Timeout);
    assert!(detail.starts_with("budget:"), "{detail}");
    assert!(
        bereit(&e).is_none(),
        "kein chain_ready bei ueberschrittenem Budget"
    );
    assert!(!typen(&e).iter().any(|t| t == "review_recorded"));
    // b) unbekannt: das Review-Modell hat keinen Preis.
    let w = welt();
    let skript = mit(
        skript_plan_impl(),
        vec![modell_antwort(
            json!({"role": "assistant", "content": review_json}),
            "deepseek-ohne-preis",
        )],
    );
    let (o, _k, e, _s) = lauf(&w, &skript, &["--budget-usd", "5"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Timeout);
    assert!(detail.starts_with("unknown_cost:"), "{detail}");
    assert!(bereit(&e).is_none());
}

/// Befund 3: Budget-Gate zwischen den Requests, nicht erst beim Polling.
#[test]
fn kosten_gate_verweigert_den_naechsten_request_des_schritts() {
    if !umgebung_ok() {
        return;
    }
    // a) Restbudget erreicht: die zweite Anfrage des Umsetzers wird nie gesendet.
    let w = welt();
    let skript = vec![
        plan_antwort(&["src"]),
        teure_antwort(tool_aufruf("src/neu.rs")),
        text_antwort("fertig"),
    ];
    let (o, _k, e, server) = lauf(&w, &skript, &["--budget-usd", "0.01"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert_eq!(anfragen(&server).len(), 2, "kein Request nach dem Gate");
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Timeout);
    assert!(detail.starts_with("budget:"), "{detail}");
    let schritt = e
        .iter()
        .filter_map(|x| match &x.payload {
            Payload::ChainStepStarted(s) => s.step_run_id.clone(),
            _ => None,
        })
        .nth(1)
        .unwrap();
    let (st, d) = ende_status(&ereignisse(&w, &schritt));
    assert_eq!(st, LaufEndStatus::Timeout);
    assert!(d.starts_with("budget:"), "Gate-Status des Kindlaufs: {d}");
    // b) Unbekannte Kosten nach der ersten Anfrage: ebenfalls kein weiterer Request.
    let w = welt();
    let skript = vec![
        plan_antwort(&["src"]),
        modell_antwort(tool_aufruf("src/neu.rs"), "deepseek-ohne-preis"),
        text_antwort("fertig"),
    ];
    let (o, _k, e, server) = lauf(&w, &skript, &["--budget-usd", "5"]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert_eq!(anfragen(&server).len(), 2);
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Timeout);
    assert!(detail.starts_with("unknown_cost:"), "{detail}");
}

/// Befund 4: Kill vor `run_started`: die Reservierung ist ohne Ledger auffindbar.
#[test]
fn supervisor_kill_vor_run_started_laesst_die_reservierung_nicht_fuer_immer_stehen() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let server = fake(&[], &w.pause);
    let mut kind = chain_pausiert(&w, &server, "start.before_ledger", &[], "Auftrag");
    warte_auf(&w, "start.before_ledger");
    let kette = reservierte_kette(&w);
    kind.kill().unwrap();
    let _ = kind.wait();
    assert!(
        ledger(&w).lauf_ids().unwrap().is_empty(),
        "noch kein Ledger-Lauf"
    );
    let zweite = ausfuehren(chain_befehl(&w, &server, &[], "zweite"));
    assert_eq!(zweite.status.code(), Some(5), "{}", text(&zweite));
    let r = cli(&w, &["recover"]);
    assert_eq!(r.status.code(), Some(0), "{}", text(&r));
    assert!(
        reservierung_frei(&w),
        "Reservierung nach recover: {}",
        text(&r)
    );
    assert!(
        !w.daten.join("chains").join(&kette).exists(),
        "Ketten-Ordner erst nach der Freigabe weg"
    );
    // Danach laeuft wieder eine Kette.
    let skript = mit(skript_plan_impl(), vec![review_gut()]);
    let zweit = w._wurzel.path().join("zweit");
    fs::create_dir_all(&zweit).unwrap();
    let neu = fake(&skript, &zweit);
    let o = ausfuehren(chain_befehl(&w, &neu, &[], "Lege src/neu.rs an."));
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
}

/// Befund 5: Abbruch und Kettenfrist zaehlen bis unmittelbar vor `chain_ready` und `run_finished`.
#[test]
fn abbruch_und_frist_vor_ready_und_vor_run_finished_geben_killed_bzw_timeout() {
    if !umgebung_ok() {
        return;
    }
    let skript = || mit(skript_plan_impl(), vec![review_gut()]);
    // Abbruchmarke vor chain_ready und nach chain_ready.
    for (stelle, ready_erwartet) in [
        ("ready.before", false),
        ("ready.checked", false), // nach beiden Hash-Pruefungen
        ("ready.after", true),
        ("finish.before", true), // nach Aufraeumpruefung und Waechter-Join
    ] {
        let w = welt();
        let server = fake(&skript(), &w.pause);
        let kind = chain_pausiert(&w, &server, stelle, &[], "Lege src/neu.rs an.");
        warte_auf(&w, stelle);
        let kette = reservierte_kette(&w);
        kalnor::kette::dateien::abbruch_anfordern(&w.daten, &kette).unwrap();
        weiter(&w, stelle);
        let o = warte_ausgabe(kind);
        assert_eq!(o.status.code(), Some(1), "{stelle}: {}", text(&o));
        let e = ereignisse(&w, &kette);
        assert_eq!(ende_status(&e).0, LaufEndStatus::Killed, "{stelle}");
        assert_eq!(bereit(&e).is_some(), ready_erwartet, "{stelle}");
        assert!(reservierung_frei(&w), "{stelle}");
    }
    // Kettenfrist nach chain_ready, vor run_finished.
    let w = welt();
    let server = fake(&skript(), &w.pause);
    let kind = chain_pausiert(
        &w,
        &server,
        "ready.after",
        &["--timeout", "4"],
        "Lege src/neu.rs an.",
    );
    warte_auf(&w, "ready.after");
    std::thread::sleep(Duration::from_secs(5));
    weiter(&w, "ready.after");
    let o = warte_ausgabe(kind);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let e = ereignisse(&w, &run_id(&o));
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Timeout);
    assert!(detail.starts_with("chain_time:"), "{detail}");
}

/// Befund 7: Kettenbericht ueber das Backend `chain`, auch ohne Kindlauf.
#[test]
fn bericht_einer_kette_ohne_kindlauf_hat_das_zeitraum_format() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let server = fake(&[], &w.pause);
    let kind = chain_pausiert(&w, &server, "chain.started", &[], "Auftrag");
    warte_auf(&w, "chain.started");
    let kette = reservierte_kette(&w);
    kalnor::kette::dateien::abbruch_anfordern(&w.daten, &kette).unwrap();
    weiter(&w, "chain.started");
    let o = warte_ausgabe(kind);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let e = ereignisse(&w, &kette);
    assert!(schritte(&e).is_empty(), "kein Schritt, also kein Kindlauf");
    let b = json_aus(&cli(&w, &["report", "--run", &kette, "--json"]));
    assert_eq!(b["run_count"], 1, "{b}");
    assert!(
        b.get("run_id").is_none(),
        "Einzellauf-Format fuer eine Kette: {b}"
    );
}

/// Zusatz: der Testhaken wirkt nur mit debug_assertions.
#[test]
fn pausenhaken_ist_nur_in_debug_builds_aktiv() {
    // Der Haken prueft `cfg!(debug_assertions)`; die Integrationstests laufen gegen das
    // Debug-Binary. Fuer das Release-Binary siehe den Release-Nachweis im Bericht.
    let quelle = include_str!("../src/kette/supervisor/mod.rs");
    assert!(
        quelle.contains("if !cfg!(debug_assertions) {\n        return;\n    }"),
        "pause() muss im Release-Build sofort zurueckkehren"
    );
}

/// Befund 1 (Rest): fehlen `.child` und PID-Datei, gilt ein Schritt nicht als aufgeraeumt;
/// `recover` weist die Lauf-cgroup ueber die cgroup-Basis der Kette nach.
#[test]
fn recover_ohne_child_und_pid_datei_verlangt_den_nachweis_ueber_die_cgroup_basis() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let skript = verzoegert(skript_plan_impl(), 1, 60_000);
    let server = fake(&skript, &w.pause);
    let mut kind = chain_pausiert(
        &w,
        &server,
        "implement.after_start",
        &[],
        "Lege src/neu.rs an.",
    );
    warte_auf(&w, "implement.after_start");
    let kette = reservierte_kette(&w);
    let ende = Instant::now() + Duration::from_secs(30);
    while fs::read_dir(w.daten.join("pid")).map_or(true, |mut d| d.next().is_none()) {
        assert!(Instant::now() < ende, "Kind meldete sich nie an");
        std::thread::sleep(Duration::from_millis(20));
    }
    let steps = w.daten.join("chains").join(&kette).join("steps");
    let child = fs::read_dir(&steps)
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().ends_with(".child"))
        .expect(".child fehlt")
        .path();
    let schritt = child.file_stem().unwrap().to_string_lossy().into_owned();
    let pid: u32 = fs::read_to_string(&child)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let pid_datei = w.daten.join("pid").join(&schritt);
    let cgroup = kalnor_runner::PidDatei::lesen(&pid_datei)
        .unwrap()
        .cgroup_pfad;
    // Supervisor und Kind sterben hart; die Lauf-cgroup des Schritts bleibt zurueck.
    kind.kill().unwrap();
    let _ = kind.wait();
    let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
    let ende = Instant::now() + Duration::from_secs(10);
    while lebt(pid) {
        assert!(Instant::now() < ende, "Kind starb nicht");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        cgroup.exists(),
        "die Lauf-cgroup muss zurueckgeblieben sein"
    );
    // Sabotage: weder .child noch PID-Datei, und zuerst auch keine cgroup-Basis.
    fs::remove_file(&child).unwrap();
    fs::remove_file(&pid_datei).unwrap();
    let basis_datei = w.daten.join("chains").join(&kette).join("cgroup-base");
    let basis = fs::read_to_string(&basis_datei).unwrap();
    fs::remove_file(&basis_datei).unwrap();
    let r = cli(&w, &["recover"]);
    assert_eq!(
        r.status.code(),
        Some(1),
        "ohne Nachweis darf recover nichts freigeben: {}",
        text(&r)
    );
    assert!(text(&r).contains("No evidence"), "{}", text(&r));
    assert!(!reservierung_frei(&w), "Reservierung muss bleiben");
    // Mit der cgroup-Basis ist der Nachweis moeglich: die cgroup wird entfernt.
    fs::write(&basis_datei, basis).unwrap();
    let r = cli(&w, &["recover"]);
    assert_eq!(r.status.code(), Some(0), "{}", text(&r));
    assert!(
        !cgroup.exists(),
        "recover muss die zurueckgebliebene cgroup entfernen"
    );
    assert!(reservierung_frei(&w), "{}", text(&r));
}

/// Befund 1 (Rest): ein Schreibfehler in den Schrittdateien bricht den Schritt vor dem
/// Start ab (nichts wird ignoriert), es entsteht kein Kindlauf.
#[test]
fn schreibfehler_der_schrittdateien_bricht_den_schritt_vor_dem_start_ab() {
    if !umgebung_ok() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let w = welt();
    let skript = skript_plan_impl();
    let server = fake(&skript, &w.pause);
    let kind = chain_pausiert(
        &w,
        &server,
        "implement.before_start",
        &[],
        "Lege src/neu.rs an.",
    );
    warte_auf(&w, "implement.before_start");
    let kette = reservierte_kette(&w);
    let steps = w.daten.join("chains").join(&kette).join("steps");
    fs::set_permissions(&steps, fs::Permissions::from_mode(0o500)).unwrap();
    weiter(&w, "implement.before_start");
    let o = warte_ausgabe(kind);
    fs::set_permissions(&steps, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let e = ereignisse(&w, &kette);
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Error);
    assert!(detail.contains("Permission denied"), "{detail}");
    assert_eq!(
        schritte(&e).last(),
        Some(&(KettenSchritt::Implement, 1, KettenAusgang::Error))
    );
    // Es lief kein Kind: ausser der Kette und dem Planer-Lauf gibt es keinen weiteren Lauf.
    assert_eq!(ledger(&w).lauf_ids().unwrap().len(), 2);
    assert!(
        reservierung_frei(&w),
        "nichts gestartet, also nichts zurueckgeblieben"
    );
}

// ---------- Router (R23 P4: --route auto|fixed) ----------

/// Testpolitik nur mit API-Backends des Fake-Anbieters: Stufe 1 deepseek-flash
/// (Planer, Umsetzer), Stufe 2 kimi-k3.1-pro (Umsetzer, Reviewer) und
/// deepseek-v4-pro (Reviewer). `aendern` passt die Leitern an.
fn testpolitik(aendern: impl FnOnce(&mut Value)) -> Value {
    let pfad = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/router.v1.json");
    let mut p: Value = serde_json::from_str(&fs::read_to_string(pfad).unwrap()).unwrap();
    let e = |tier: u8, backend: &str, model: &str, rank: u32| {
        json!({"tier": tier, "backend": backend, "model": model, "effort": null,
               "auto": true, "rank": rank})
    };
    let plan = json!({"start_tier": 1, "entries": [e(1, "deepseek", "deepseek-flash", 1)]});
    let umsetzer = json!({"start_tier": 1, "entries": [
        e(1, "deepseek", "deepseek-flash", 1), e(2, "kimi", "kimi-k3.1-pro", 2)]});
    let reviewer = json!({"start_tier": 2, "entries": [
        e(2, "kimi", "kimi-k3.1-pro", 1), e(2, "deepseek", "deepseek-v4-pro", 2)]});
    p["tiers"] = json!([{"tier": 1, "name": "light"}, {"tier": 2, "name": "standard"}]);
    p["ladders"] = json!({
        "plan": {"small": plan.clone(), "large": plan},
        "implement": {"routine": umsetzer.clone(), "hard": umsetzer},
        "review": {"routine": reviewer.clone(), "hard": reviewer},
    });
    aendern(&mut p);
    p
}

/// `chain run` mit eigenem Konfigurationsordner (optional mit Router-Politik), Klasse
/// `external` und dem Kontingent-Testhaken (keine Netzabfrage, kein codex app-server).
/// `zusatz` enthaelt `--route auto` oder `--route fixed`; ohne Angabe gilt hier `--route fixed`
/// (der Standard der CLI ist seit P5 `auto`, siehe `router_befehl_mit_standard`).
fn router_befehl(
    w: &Welt,
    basis_url: &str,
    politik: Option<&Value>,
    kontingente: &str,
    zusatz: &[&str],
) -> Command {
    let mut alle: Vec<&str> = route_fest(zusatz).to_vec();
    alle.extend_from_slice(zusatz);
    router_befehl_mit_standard(w, basis_url, politik, kontingente, &alle)
}

/// Wie `router_befehl`, aber genau mit den Argumenten aus `zusatz`: ohne `--route` gilt der
/// Standard der CLI.
fn router_befehl_mit_standard(
    w: &Welt,
    basis_url: &str,
    politik: Option<&Value>,
    kontingente: &str,
    zusatz: &[&str],
) -> Command {
    let konfig = w._wurzel.path().join("konfig");
    fs::create_dir_all(&konfig).unwrap();
    if let Some(p) = politik {
        fs::write(konfig.join("router.v1.json"), p.to_string()).unwrap();
    }
    let mut b = gemeinsam::kalnor_befehl();
    b.env("KALNOR_DATA", &w.daten)
        .env("XDG_CACHE_HOME", &w.cache)
        .env("KALNOR_CONFIG", &konfig)
        .env("KALNOR_PROVIDER_BASE_URL", basis_url)
        // Lokale Schritte gehen an den Fake-Anbieter, nie an einen echten lokalen Server.
        .env("KALNOR_LOCAL_BASE_URL", format!("{basis_url}/v1"))
        .env("DEEPSEEK_API_KEY", "testschluessel-kette")
        .env("KIMI_API_KEY", "testschluessel-kette")
        .env("KALNOR_CHAIN_TEST_QUOTA", kontingente)
        .args(["chain", "run", "--cwd"])
        .arg(&w.cwd)
        .args(zusatz)
        .arg("--")
        .arg("Lege src/neu.rs an.");
    b
}

fn url(server: &FakeAnbieter) -> String {
    format!("http://127.0.0.1:{}", server.port)
}

/// Antwort des Fake-Anbieters im Namen von `modell` (mit `prompt_tokens_details`, das
/// kimi fuer bekannte Zaehler braucht).
fn als(mut a: Value, modell: &str) -> Value {
    a["body"]["model"] = json!(modell);
    a["body"]["usage"]["prompt_tokens_details"] = json!({});
    a
}

fn alle_als(v: Vec<Value>, modell: &str) -> Vec<Value> {
    v.into_iter().map(|a| als(a, modell)).collect()
}

/// Antwort mit genau `tokens` neuen Eingabetokens und keiner Ausgabe: bei kimi-k3.1-pro
/// (ein Fenster, 2 USD je 1 Mio.) kostet sie genau `2 * tokens` Mikro-USD.
fn mit_tokens(mut a: Value, tokens: u64) -> Value {
    a["body"]["usage"] = json!({"prompt_tokens": tokens, "prompt_tokens_details": {},
        "completion_tokens": 0, "completion_tokens_details": {"reasoning_tokens": 0}});
    a
}

const FLASH: &str = "deepseek-flash";
const KIMI: &str = "kimi-k3.1-pro";
const PRO: &str = "deepseek-v4-pro";
const OHNE_KONTINGENT: &str = "{}";
const CHECK_NEU2: [&str; 2] = ["--check-json", r#"["test","-f","src/neu2.rs"]"#];
const CHECK_GRUEN: [&str; 2] = ["--check-json", r#"["true"]"#];

/// `routing_decision` des Ketten-Stroms als `(Schritt, chosen, basis)`.
fn routing(e: &[Ereignis]) -> Vec<(String, String, Option<String>)> {
    e.iter()
        .filter_map(|x| match &x.payload {
            Payload::RoutingDecision(r) => Some((
                serde_json::to_value(r.step)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned(),
                r.chosen.clone().unwrap_or_default(),
                r.basis.map(|b| {
                    serde_json::to_value(b)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_owned()
                }),
            )),
            _ => None,
        })
        .collect()
}

/// Jedes Ereignis besteht den Vertrag; jedes `routing_decision` steht unmittelbar vor
/// einem `chain_step_started` desselben Schritts mit passender `role_spec`.
fn router_strom_pruefen(e: &[Ereignis]) {
    for x in e {
        let wert = serde_json::to_value(x).unwrap();
        kalnor_protocol::vertrag::pruefe_vertrag("event", &wert)
            .unwrap_or_else(|f| panic!("{f}: {wert}"));
    }
    for (i, x) in e.iter().enumerate() {
        let Payload::RoutingDecision(r) = &x.payload else {
            continue;
        };
        let Some(Payload::ChainStepStarted(s)) = e.get(i + 1).map(|n| &n.payload) else {
            panic!("routing_decision ohne folgendes chain_step_started");
        };
        assert_eq!(
            serde_json::to_value(r.step).unwrap(),
            serde_json::to_value(s.step).unwrap()
        );
        let spec = s.role_spec.as_ref().expect("role_spec im Modus auto");
        let id = match &spec.model {
            Some(m) => format!("{}:{m}", spec.backend),
            None => spec.backend.clone(),
        };
        assert_eq!(r.chosen.as_deref(), Some(id.as_str()));
    }
    // Schrittlaeufe tragen role_spec auch beim Ende, der Pruefschritt nie.
    for x in e {
        match &x.payload {
            Payload::ChainStepStarted(s) => {
                assert_eq!(s.role_spec.is_some(), s.step != KettenSchritt::Check);
            }
            Payload::ChainStepFinished(s) => {
                assert_eq!(s.role_spec.is_some(), s.step != KettenSchritt::Check);
            }
            _ => {}
        }
    }
}

#[test]
fn router_eskaliert_nach_rotem_gate_um_eine_stufe_und_besteht_dann() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Runde 1: Umsetzer flash (Stufe 1), Review meldet Befund; Reparatur eskaliert auf kimi
    // (Stufe 2), Review Runde 2 waehlt gegen den neuen Umsetzer deepseek-v4-pro.
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    skript.push(als(review_befund(), KIMI));
    skript.extend(alle_als(schreiben("src/neu2.rs", "fn zwei() {}\n"), KIMI));
    skript.push(als(review_gut(), PRO));
    let server = fake(&skript, &w.pause);
    let politik = testpolitik(|_| {});
    let mut zusatz = vec!["--class", "external", "--route", "auto"];
    zusatz.extend(CHECK_GRUEN);
    let o = ausfuehren(router_befehl(
        &w,
        &url(&server),
        Some(&politik),
        OHNE_KONTINGENT,
        &zusatz,
    ));
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let kette = run_id(&o);
    let e = ereignisse(&w, &kette);
    assert_eq!(
        routing(&e),
        [
            (
                "plan".into(),
                "deepseek:deepseek-flash".into(),
                Some("unmeasured_start_order".into())
            ),
            (
                "implement".into(),
                "deepseek:deepseek-flash".into(),
                Some("unmeasured_start_order".into())
            ),
            (
                "review".into(),
                "kimi:kimi-k3.1-pro".into(),
                Some("unmeasured_start_order".into())
            ),
            (
                "repair".into(),
                "kimi:kimi-k3.1-pro".into(),
                Some("unmeasured_start_order".into())
            ),
            (
                "review".into(),
                "deepseek:deepseek-v4-pro".into(),
                Some("unmeasured_start_order".into())
            ),
        ]
    );
    router_strom_pruefen(&e);
    let (verdict, note, reparaturen) = bereit(&e).unwrap();
    assert_eq!((verdict, reparaturen), (KettenUrteil::Pass, 1));
    assert_eq!(note, None);
    // chain_started traegt die Router-Grundlage; roles ist die Startbesetzung.
    let start = e
        .iter()
        .find_map(|x| match &x.payload {
            Payload::ChainStarted(k) => Some(k.clone()),
            _ => None,
        })
        .unwrap();
    let router = start.router.expect("router im Modus auto");
    assert_eq!(router.policy_source, "override");
    assert_eq!(router.repo_files, 2);
    assert_eq!(router.quota_source, "snapshot");
    assert_eq!(start.roles.implement.model.as_deref(), Some(FLASH));
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
    // Status und Bericht zeigen die tatsaechlichen Rollen je Schritt.
    let status = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
    let modelle: Vec<String> = status["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            format!(
                "{}:{}",
                s["step"].as_str().unwrap(),
                s["model"].as_str().unwrap_or("-")
            )
        })
        .collect();
    assert_eq!(
        modelle,
        [
            "plan:deepseek-flash",
            "implement:deepseek-flash",
            "check:-",
            "review:kimi-k3.1-pro",
            "repair:kimi-k3.1-pro",
            "check:-",
            "review:deepseek-v4-pro",
        ]
    );
    assert_eq!(status["router"]["policy_source"], "override");
    let b = json_aus(&cli(
        &w,
        &["chain", "report", &kette, "--by", "model", "--json"],
    ));
    let k = &b["chains"][0];
    let summe: u64 = k["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["cost_micro_usd"].as_u64())
        .sum();
    assert_eq!(k["cost"]["micro_usd"].as_u64(), Some(summe), "{k}");
    assert!(summe > 0);
    let gruppen: Vec<(String, u64)> = b["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["key"].as_str().unwrap().to_owned(),
                g["n_steps"].as_u64().unwrap_or(0),
            )
        })
        .collect();
    assert_eq!(
        gruppen,
        [
            ("deepseek:deepseek-flash".to_owned(), 2),
            ("deepseek:deepseek-v4-pro".to_owned(), 1),
            ("kimi:kimi-k3.1-pro".to_owned(), 2),
        ],
        "{b}"
    );
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

#[test]
fn blockierte_eskalation_repariert_nach_o1_auf_gleicher_stufe_oder_endet_bei_freischaltung() {
    if !umgebung_ok() {
        return;
    }
    // Fall 1: Die Review-Leiter kennt nur kimi. Die Eskalation auf kimi (Stufe 2) haette
    // keinen Reviewer anderen Backends (no_reviewer): Reparatur mit demselben Umsetzer.
    let w = welt();
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    skript.push(als(review_befund(), KIMI));
    skript.extend(alle_als(schreiben("src/neu2.rs", "fn zwei() {}\n"), FLASH));
    skript.push(als(review_gut(), KIMI));
    let server = fake(&skript, &w.pause);
    let politik = testpolitik(|p| {
        for klasse in ["routine", "hard"] {
            p["ladders"]["review"][klasse]["entries"]
                .as_array_mut()
                .unwrap()
                .truncate(1);
        }
    });
    let mut zusatz = vec!["--class", "external", "--route", "auto"];
    zusatz.extend(CHECK_GRUEN);
    let o = ausfuehren(router_befehl(
        &w,
        &url(&server),
        Some(&politik),
        OHNE_KONTINGENT,
        &zusatz,
    ));
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let e = ereignisse(&w, &run_id(&o));
    router_strom_pruefen(&e);
    let gewaehlt: Vec<String> = routing(&e).into_iter().map(|r| r.1).collect();
    assert_eq!(
        gewaehlt,
        [
            "deepseek:deepseek-flash",
            "deepseek:deepseek-flash",
            "kimi:kimi-k3.1-pro",
            "deepseek:deepseek-flash",
            "kimi:kimi-k3.1-pro",
        ]
    );
    let (verdict, note, reparaturen) = bereit(&e).unwrap();
    assert_eq!((verdict, reparaturen), (KettenUrteil::Pass, 1));
    assert_eq!(note.as_deref(), Some("escalation_blocked(no_reviewer)"));
    assert!(text(&o).contains("escalation_blocked(no_reviewer)"));

    // Fall 2: kimi ist im Umsetzer nicht automatisch waehlbar und `--allow-escalation`
    // gibt es erst in P5 (needs_allow_escalation): keine Reparatur, changes_remaining.
    let w = welt();
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    skript.push(als(review_befund(), KIMI));
    let server = fake(&skript, &w.pause);
    let politik = testpolitik(|p| {
        for klasse in ["routine", "hard"] {
            p["ladders"]["implement"][klasse]["entries"][1]["auto"] = json!(false);
        }
    });
    let o = ausfuehren(router_befehl(
        &w,
        &url(&server),
        Some(&politik),
        OHNE_KONTINGENT,
        &zusatz,
    ));
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let e = ereignisse(&w, &run_id(&o));
    router_strom_pruefen(&e);
    let (verdict, note, reparaturen) = bereit(&e).unwrap();
    assert_eq!((verdict, reparaturen), (KettenUrteil::ChangesRemaining, 0));
    assert_eq!(
        note.as_deref(),
        Some("escalation_blocked(needs_allow_escalation)")
    );
    assert!(!schritte(&e).iter().any(|s| s.0 == KettenSchritt::Repair));
    // Blockierte Entscheidungen stehen nicht als routing_decision im Strom.
    assert!(!routing(&e).iter().any(|r| r.0 == "repair"));
    assert_eq!(ende_status(&e).0, LaufEndStatus::Completed);
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

#[test]
fn blockierte_eskalation_bleibt_im_detail_wenn_die_kette_ohne_chain_ready_endet() {
    if !umgebung_ok() {
        return;
    }
    // Wie Fall 1 oben (no_reviewer), aber --max-steps 3 laesst nach plan, implement und
    // review keine Reparatur mehr zu: die Kette endet ohne chain_ready, das Detail von
    // run_finished nennt die blockierte Eskalation.
    let w = welt();
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    skript.push(als(review_befund(), KIMI));
    let server = fake(&skript, &w.pause);
    let politik = testpolitik(|p| {
        for klasse in ["routine", "hard"] {
            p["ladders"]["review"][klasse]["entries"]
                .as_array_mut()
                .unwrap()
                .truncate(1);
        }
    });
    let mut zusatz = vec!["--class", "external", "--route", "auto", "--max-steps", "3"];
    zusatz.extend(CHECK_GRUEN);
    let o = ausfuehren(router_befehl(
        &w,
        &url(&server),
        Some(&politik),
        OHNE_KONTINGENT,
        &zusatz,
    ));
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let e = ereignisse(&w, &run_id(&o));
    router_strom_pruefen(&e);
    assert!(bereit(&e).is_none());
    let (st, detail) = ende_status(&e);
    assert_eq!(st, LaufEndStatus::Timeout);
    assert!(
        detail.starts_with("max_steps:") && detail.ends_with("; escalation_blocked(no_reviewer)"),
        "{detail}"
    );
    assert!(!schritte(&e).iter().any(|s| s.0 == KettenSchritt::Repair));
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

#[test]
fn gepinnte_rolle_bleibt_im_modus_auto_auch_bei_der_reparatur() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    skript.push(als(review_gut(), KIMI));
    skript.extend(alle_als(schreiben("src/neu2.rs", "fn zwei() {}\n"), FLASH));
    skript.push(als(review_gut(), KIMI));
    let server = fake(&skript, &w.pause);
    let politik = testpolitik(|_| {});
    let mut zusatz = vec![
        "--class",
        "external",
        "--route",
        "auto",
        "--implement",
        "deepseek:deepseek-flash",
    ];
    zusatz.extend(CHECK_NEU2);
    let o = ausfuehren(router_befehl(
        &w,
        &url(&server),
        Some(&politik),
        OHNE_KONTINGENT,
        &zusatz,
    ));
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let e = ereignisse(&w, &run_id(&o));
    router_strom_pruefen(&e);
    let r = routing(&e);
    // Umsetzer und Reparatur: der Pin (basis null), keine Eskalation; Reviewer geroutet.
    assert_eq!(
        r[1],
        ("implement".into(), "deepseek:deepseek-flash".into(), None)
    );
    assert_eq!(
        r[3],
        ("repair".into(), "deepseek:deepseek-flash".into(), None)
    );
    assert_eq!(r[4].1, "kimi:kimi-k3.1-pro");
    assert_eq!(bereit(&e).unwrap().1, None);
}

/// Pins fuer die Budgettests: Planer und Reviewer lokal (kosten 0 USD wie ein Abo),
/// Umsetzer kimi (API, ein Preisfenster: die Kosten sind exakt planbar).
const BUDGET_PINS: [&str; 6] = [
    "--plan",
    "local:planer",
    "--implement",
    "kimi:kimi-k3.1-pro",
    "--review",
    "local:pruefer",
];

/// Plan (lokal), Umsetzer kimi mit zwei Anfragen zu je `tokens` Eingabetokens.
fn budget_skript(tokens: [u64; 2]) -> Vec<Value> {
    let mut skript = vec![als(plan_antwort(&["src"]), "planer")];
    let umsetzer = schreiben("src/neu.rs", "fn neu() {}\n");
    for (a, t) in umsetzer.into_iter().zip(tokens) {
        skript.push(mit_tokens(als(a, KIMI), t));
    }
    skript
}

#[test]
fn budget_genau_verbraucht_auto_startet_das_kostenfreie_review_fixed_endet_mit_budget() {
    if !umgebung_ok() {
        return;
    }
    // Der API-Umsetzer kostet genau 2 x 200.000 = 400.000 Mikro-USD = das Budget. Die
    // statische Schaetzung des Routers fuer kimi-k3.1-pro als Umsetzer ist ebenfalls
    // 400.000; der Start besteht also das Router-Gate.
    for (auto, exit) in [(false, 1), (true, 0)] {
        let w = welt();
        let mut skript = budget_skript([100_000, 100_000]);
        skript.push(als(review_gut(), "pruefer"));
        let server = fake(&skript, &w.pause);
        let mut zusatz = vec!["--class", "external", "--budget-usd", "0.4"];
        zusatz.extend(BUDGET_PINS);
        if auto {
            zusatz.extend(["--route", "auto"]);
        }
        let o = ausfuehren(router_befehl(
            &w,
            &url(&server),
            None,
            OHNE_KONTINGENT,
            &zusatz,
        ));
        assert_eq!(o.status.code(), Some(exit), "auto={auto}: {}", text(&o));
        let kette = run_id(&o);
        let e = ereignisse(&w, &kette);
        let status = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
        assert_eq!(status["cost"]["known_micro_usd"], 400_000, "{status}");
        if auto {
            router_strom_pruefen(&e);
            assert_eq!(bereit(&e).unwrap().0, KettenUrteil::PassUnchecked);
            assert_eq!(
                schritte(&e).last(),
                Some(&(KettenSchritt::Review, 1, KettenAusgang::Ok))
            );
        } else {
            let (st, detail) = ende_status(&e);
            assert_eq!(st, LaufEndStatus::Timeout);
            assert!(detail.starts_with("budget:"), "{detail}");
            assert!(!schritte(&e).iter().any(|s| s.0 == KettenSchritt::Review));
            assert!(routing(&e).is_empty());
        }
        assert!(reservierung_frei(&w) && keine_pid_reste(&w));
    }
}

/// Ein Claude-Reviewer ohne echten Modellaufruf: `KALNOR_CLAUDE_BIN` zeigt auf ein
/// Skript, das unabhaengig vom Prompt einen Claude-Strom mit Usage und einem guten
/// Review ausgibt (Modell claude-opus-5-5, Listenpreis in prices.v3.json). Der Strom
/// steht im Skript selbst: die Huelle hat ein eigenes /tmp.
fn abo_reviewer(w: &Welt) -> PathBuf {
    let review = review_gut()["body"]["choices"][0]["message"]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    let usage = json!({"input_tokens": 1000, "cache_read_input_tokens": 0,
        "cache_creation_input_tokens": 0, "output_tokens": 100,
        "output_tokens_details": {"thinking_tokens": 0}});
    let strom = [
        json!({"type": "system", "subtype": "init", "session_id": "sess-abo",
            "model": "claude-opus-5-5", "cwd": "/tmp"}),
        json!({"type": "stream_event", "session_id": "sess-abo", "api_message_id": "msg_abo_1",
            "event": {"type": "message_start", "message": {"model": "claude-opus-5-5",
                "id": "msg_abo_1", "usage": usage}}}),
        // message_delta schliesst die Nachricht: erst dann sind die Ausgabetokens bekannt.
        json!({"type": "stream_event", "session_id": "sess-abo", "api_message_id": "msg_abo_1",
            "event": {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                "usage": usage}}),
        json!({"type": "assistant", "session_id": "sess-abo", "message": {
            "model": "claude-opus-5-5", "id": "msg_abo_1", "type": "message",
            "role": "assistant", "content": [{"type": "text", "text": review}],
            "usage": usage}}),
        json!({"type": "result", "subtype": "success", "is_error": false,
            "session_id": "sess-abo", "result": review, "usage": usage}),
    ];
    let zeilen: String = strom.iter().map(|z| format!("{z}\n")).collect();
    let skript = w._wurzel.path().join("fakeclaude-abo.sh");
    fs::write(
        &skript,
        format!("#!/bin/sh\ncat <<'STROM'\n{zeilen}STROM\n"),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&skript, fs::Permissions::from_mode(0o755)).unwrap();
    skript
}

#[test]
fn budget_genau_verbraucht_auto_startet_das_abo_review_fixed_endet_mit_budget() {
    if !umgebung_ok() {
        return;
    }
    // Router-Spec "Budget-Gate" (Pflichttest P4): der API-Umsetzer verbraucht das
    // USD-Budget genau (400.000 Mikro-USD). Im Modus auto startet danach das Abo-Review
    // (0 USD, positiver Gegenwert), im Modus fixed endet die Kette vor dem Review mit
    // `budget` wie bisher.
    for (auto, exit) in [(false, 1), (true, 0)] {
        let w = welt();
        let server = fake(&budget_skript([100_000, 100_000]), &w.pause);
        let mut zusatz = vec![
            "--class",
            "external",
            "--budget-usd",
            "0.4",
            "--plan",
            "local:planer",
            "--implement",
            "kimi:kimi-k3.1-pro",
            "--review",
            "claude:claude-opus-5-5",
        ];
        if auto {
            zusatz.extend(["--route", "auto"]);
        }
        let mut befehl = router_befehl(&w, &url(&server), None, OHNE_KONTINGENT, &zusatz);
        befehl.env("KALNOR_CLAUDE_BIN", abo_reviewer(&w));
        let o = ausfuehren(befehl);
        assert_eq!(o.status.code(), Some(exit), "auto={auto}: {}", text(&o));
        let kette = run_id(&o);
        let e = ereignisse(&w, &kette);
        let status = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
        // Das Abo-Review zaehlt keine echten USD: die Summe bleibt beim Umsetzer.
        assert_eq!(status["cost"]["known_micro_usd"], 400_000, "{status}");
        if auto {
            router_strom_pruefen(&e);
            assert_eq!(bereit(&e).unwrap().0, KettenUrteil::PassUnchecked);
            assert_eq!(
                schritte(&e).last(),
                Some(&(KettenSchritt::Review, 1, KettenAusgang::Ok))
            );
            let review = status["steps"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["step"] == "review")
                .unwrap_or_else(|| panic!("{status}"));
            assert_eq!(review["backend"], "claude", "{review}");
            assert_eq!(review["cost"]["known_micro_usd"], 0, "{review}");
            assert_eq!(review["cost"]["billing"], "subscription", "{review}");
            // Der Gegenwert (Listenpreis des Abo-Laufs) ist bekannt und positiv.
            let step_run = RunId::parse(review["step_run_id"].as_str().unwrap()).unwrap();
            let preise = kalnor_ledger::preise::laden(
                &fs::read_to_string(
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/prices.v3.json"),
                )
                .unwrap(),
            )
            .unwrap();
            let kosten =
                kalnor::kette::schritt::laufkosten(&ereignisse(&w, step_run.as_str()), &preise);
            assert_eq!((kosten.bekannt, kosten.unbekannt), (0, false), "{kosten:?}");
            assert!(kosten.equiv > 0 && !kosten.equiv_unbekannt, "{kosten:?}");
        } else {
            let (st, detail) = ende_status(&e);
            assert_eq!(st, LaufEndStatus::Timeout);
            assert!(detail.starts_with("budget:"), "{detail}");
            assert!(!schritte(&e).iter().any(|s| s.0 == KettenSchritt::Review));
        }
        assert!(reservierung_frei(&w) && keine_pid_reste(&w));
    }
}

#[test]
fn router_budget_gate_vor_dem_schritt_und_beobachtung_im_schritt_im_modus_auto() {
    if !umgebung_ok() {
        return;
    }
    // Vor dem Schritt: Umsetzer kimi kostet 410.000, der Reviewer deepseek-v4-pro schaetzt
    // 68.640 (statisch, teuerstes Fenster) bei Budget 470.000. Beim Start passte es
    // (400.000 + 68.640), nach dem Umsetzer nicht mehr: die Kette endet vor dem Review mit
    // `budget`. (v4-pro hat Stufe 2: als fester Reviewer eines Umsetzers ohne bekannte Stufe
    // besteht es die Startstufe 2 der Review-Leiter `routine`, A13.)
    let w = welt();
    let server = fake(&budget_skript([100_000, 105_000]), &w.pause);
    let o = ausfuehren(router_befehl(
        &w,
        &url(&server),
        None,
        OHNE_KONTINGENT,
        &[
            "--class",
            "external",
            "--route",
            "auto",
            "--budget-usd",
            "0.47",
            "--plan",
            "local:planer",
            "--implement",
            "kimi:kimi-k3.1-pro",
            "--review",
            "deepseek:deepseek-v4-pro",
        ],
    ));
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let e = ereignisse(&w, &run_id(&o));
    router_strom_pruefen(&e);
    let (st, detail) = ende_status(&e);
    assert_eq!(st, LaufEndStatus::Timeout);
    assert!(
        detail.starts_with("budget:") && detail.contains("over_budget_usd"),
        "{detail}"
    );
    assert!(!schritte(&e).iter().any(|s| s.0 == KettenSchritt::Review));
    assert!(!routing(&e).iter().any(|r| r.0 == "review"));

    // Im Schritt: die erste Anfrage des Umsetzers kostet 2.000.000 > Budget 400.000, die
    // zweite dauert 60 s. Die Beobachtung bricht den Schritt ab (wie im Modus fixed).
    let w = welt();
    let teuer = mit_tokens(
        als(
            json!({"status": 200, "body": {"id": "teuer", "choices": [{"message":
                {"role": "assistant", "content": null, "tool_calls": [{
                    "id": "c1", "type": "function", "function": {"name": "write_file",
                    "arguments": json!({"path": "src/neu.rs", "content": "x\n"}).to_string()}}]}}]}}),
            KIMI,
        ),
        1_000_000,
    );
    let skript = vec![
        als(plan_antwort(&["src"]), "planer"),
        teuer,
        als(text_antwort_mit_verzoegerung("zu spaet", 60_000), KIMI),
    ];
    let server = fake(&skript, &w.pause);
    let mut zusatz = vec![
        "--class",
        "external",
        "--route",
        "auto",
        "--budget-usd",
        "0.4",
    ];
    zusatz.extend(BUDGET_PINS);
    let begonnen = Instant::now();
    let o = ausfuehren(router_befehl(
        &w,
        &url(&server),
        None,
        OHNE_KONTINGENT,
        &zusatz,
    ));
    assert!(
        begonnen.elapsed() < Duration::from_secs(40),
        "der Schritt lief weiter"
    );
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let e = ereignisse(&w, &run_id(&o));
    let (st, detail) = ende_status(&e);
    assert_eq!(st, LaufEndStatus::Timeout);
    assert!(detail.starts_with("budget:"), "{detail}");
    assert_eq!(
        schritte(&e).last(),
        Some(&(KettenSchritt::Implement, 1, KettenAusgang::Timeout))
    );
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

#[test]
fn router_startfehler_nennen_grund_und_auswege_und_hinterlassen_nichts() {
    let w = welt();
    // Kein Schrittlauf startet: die Basis-URL zeigt ins Leere.
    let start = |politik: Option<&Value>, kontingente: &str, zusatz: &[&str]| {
        let mut alle = vec!["--route", "auto"];
        alle.extend(zusatz);
        ausfuehren(router_befehl(
            &w,
            "http://127.0.0.1:9",
            politik,
            kontingente,
            &alle,
        ))
    };
    // O4: codex erschoepft in subscription (Startpolitik): kein Umsetzer hat einen Reviewer.
    let o = start(
        None,
        r#"{"codex":"exhausted"}"#,
        &["--class", "subscription"],
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let t = text(&o);
    for teil in [
        "erschöpfter Kontingente",
        "--route fixed",
        "--plan, --implement",
        "--class external",
        "no_candidate",
    ] {
        assert!(t.contains(teil), "{teil:?} fehlt: {t}");
    }
    // Klasse local: die Leitern kennen kein lokales Modell, keine Rolle ist gepinnt; der
    // Grund ist kein Kontingent, also keine Auswege-Meldung.
    let o = start(None, OHNE_KONTINGENT, &["--class", "local"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let t = text(&o);
    assert!(t.contains("cannot assign role plan"), "{t}");
    assert!(
        t.contains("--plan BACKEND:MODEL") && t.contains("--route fixed"),
        "{t}"
    );
    assert!(!t.contains("Kontingent"), "{t}");
    // O10: Opus als fester Umsetzer hat in subscription in keiner Arbeitsklasse einen
    // Reviewer anderen Backends ab Stufe 3 (no_reviewer): Startfehler mit dem Grund.
    let o = start(
        None,
        OHNE_KONTINGENT,
        &[
            "--class",
            "subscription",
            "--implement",
            "claude:claude-opus-5-5",
        ],
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let t = text(&o);
    assert!(t.contains("Fixed role --implement"), "{t}");
    assert!(
        t.contains("routine: implement no_reviewer") && t.contains("hard: implement no_reviewer"),
        "{t}"
    );
    // Im Modus auto lehnt die Startpruefung feste Pins ab, deren Klasse nicht reicht
    // (codex auf --access exec ist dagegen seit der Vereinheitlichung zulaessig).
    let o = start(
        None,
        OHNE_KONTINGENT,
        &[
            "--class",
            "subscription",
            "--implement",
            "deepseek:deepseek-v4-pro",
        ],
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("subscription"), "{}", text(&o));
    // Ein ungueltiger Router-Override ist ein Startfehler mit Dateinamen.
    let o = start(
        Some(&json!({"version": 2})),
        OHNE_KONTINGENT,
        &["--class", "external"],
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("router.v1.json"), "{}", text(&o));
    // Nichts bleibt zurueck: keine Reservierung, kein Lauf, kein Ketten-Ordner.
    assert!(reservierung_frei(&w));
    let ids = ledger(&w).lauf_ids().unwrap();
    assert!(
        ids.is_empty(),
        "Startfehler duerfen keinen Lauf anlegen: {ids:?}"
    );
    let reste: Vec<_> = fs::read_dir(w.daten.join("chains"))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n != "locks")
                .collect()
        })
        .unwrap_or_default();
    assert!(reste.is_empty(), "{reste:?}");
}

/// Ersetzt `run_<32 hex>` und `wc_<32 hex>` durch Platzhalter.
fn ids_ersetzen(s: &str) -> String {
    let mut aus = String::new();
    let mut i = 0;
    'zeichen: while i < s.len() {
        for (praefix, platzhalter) in [("run_", "<run>"), ("wc_", "<wc>")] {
            let ende = i + praefix.len() + 32;
            if s[i..].starts_with(praefix)
                && s.get(i + praefix.len()..ende)
                    .is_some_and(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                aus.push_str(platzhalter);
                i = ende;
                continue 'zeichen;
            }
        }
        let c = s[i..].chars().next().unwrap();
        aus.push(c);
        i += c.len_utf8();
    }
    aus
}

/// Ersetzt die Werte, die je Lauf zwangslaeufig anders sind: Lauf- und
/// Arbeitskopie-IDs, den Pfad der Testwelt, Zeitstempel, Akteur, Hash-Kette,
/// Hashes ueber Lauf-IDs (Freigabe, vorheriges Review) und Pruefdauern. Alles andere
/// bleibt.
fn normalisieren(wert: &mut Value, welt: &str) {
    match wert {
        Value::String(s) => *s = ids_ersetzen(&s.replace(welt, "<welt>")),
        Value::Array(a) => a.iter_mut().for_each(|x| normalisieren(x, welt)),
        Value::Object(o) => {
            for (k, v) in o.iter_mut() {
                match k.as_str() {
                    "ts" | "actor_id" | "prev_hash" | "grant_sha256" | "prev_review_sha256"
                        if !v.is_null() =>
                    {
                        *v = json!("<var>");
                    }
                    "duration_ms" => *v = json!(0),
                    _ => normalisieren(v, welt),
                }
            }
        }
        _ => {}
    }
}

/// Abbild eines Kettenlaufs fuer den Vergleich mit dem R21-Stand: Exitcode,
/// stdout, stderr (Fortschritt) und der volle Ketten-Strom, normalisiert.
fn lauf_abbild(w: &Welt, o: &Output, e: &[Ereignis]) -> Value {
    let zeilen = |b: &[u8]| -> Vec<String> {
        String::from_utf8_lossy(b)
            .lines()
            .map(str::to_owned)
            .collect()
    };
    let mut abbild = json!({
        "exit": o.status.code(),
        "stdout": zeilen(&o.stdout),
        "stderr": zeilen(&o.stderr),
        "events": e.iter().map(|x| serde_json::to_value(x).unwrap()).collect::<Vec<_>>(),
    });
    let welt = w.cwd.parent().unwrap().to_string_lossy().into_owned();
    normalisieren(&mut abbild, &welt);
    abbild
}

#[test]
fn route_fixed_ist_bit_gleich_zum_r21_stand() {
    if !umgebung_ok() {
        return;
    }
    // `--route fixed` bleibt ohne Router-Ereignisse (`router` null, 0 `routing_decision`),
    // nutzt aber im `full`-Profil das deterministische Pre-Review-Gate (roter Check -> CheckFix
    // ohne unnoetigen Reviewer-Lauf -> erst bei gruenem Check Review).
    let skript = mit(
        skript_plan_impl(),
        mit(
            schreiben("src/neu2.rs", "fn zwei() {}\n"),
            vec![review_gut()],
        ),
    );
    let w = welt();
    let args = vec![
        "--check-json",
        r#"["test","-f","src/neu2.rs"]"#,
        "--route",
        "fixed",
    ];
    let (o, kette, e, _s) = lauf(&w, &skript, &args);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let abbild_1 = lauf_abbild(&w, &o, &e);
    assert_eq!(
        schritte(&e),
        [
            (KettenSchritt::Plan, 1, KettenAusgang::Ok),
            (KettenSchritt::Implement, 1, KettenAusgang::Ok),
            (KettenSchritt::Check, 1, KettenAusgang::CheckFailed),
            (KettenSchritt::Repair, 1, KettenAusgang::Ok),
            (KettenSchritt::Check, 2, KettenAusgang::Ok),
            (KettenSchritt::Review, 1, KettenAusgang::Ok),
        ]
    );
    assert!(
        routing(&e).is_empty(),
        "fixed darf keine routing_decision schreiben"
    );
    let status = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
    assert!(status["router"].is_null());

    // Zweiter Lauf mit identischem Skript liefert bit-gleiches normalisiertes Abbild.
    let w2 = welt();
    let (o2, _k2, e2, _s2) = lauf(&w2, &skript, &args);
    assert_eq!(o2.status.code(), Some(0), "{}", text(&o2));
    assert_eq!(abbild_1, lauf_abbild(&w2, &o2, &e2));
}

#[test]
fn supervisor_kill_nach_routing_decision_vor_dem_schrittstart_dann_recover() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    let server = fake(&skript, &w.pause);
    let politik = testpolitik(|_| {});
    let mut b = router_befehl(
        &w,
        &url(&server),
        Some(&politik),
        OHNE_KONTINGENT,
        &["--class", "external", "--route", "auto"],
    );
    b.env("KALNOR_CHAIN_TEST_PAUSE", "implement.routed")
        .env("KALNOR_CHAIN_TEST_PAUSE_DIR", &w.pause)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let mut kind = b.spawn().unwrap();
    warte_auf(&w, "implement.routed");
    let kette = reservierte_kette(&w);
    // Kritisches Fenster: routing_decision steht, chain_step_started noch nicht.
    let e = ereignisse(&w, &kette);
    assert_eq!(
        typen(&e).last().map(String::as_str),
        Some("routing_decision")
    );
    kind.kill().unwrap();
    let _ = kind.wait();
    assert!(!reservierung_frei(&w));
    let r = cli(&w, &["recover"]);
    assert_eq!(r.status.code(), Some(0), "{}", text(&r));
    assert!(text(&r).contains(&kette), "{}", text(&r));
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
    let e = ereignisse(&w, &kette);
    assert_eq!(ende_status(&e).0, LaufEndStatus::Orphaned);
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
    for x in &e {
        let wert = serde_json::to_value(x).unwrap();
        kalnor_protocol::vertrag::pruefe_vertrag("event", &wert)
            .unwrap_or_else(|f| panic!("{f}: {wert}"));
    }
    // Status und Bericht lesen die Kette mit dem verwaisten Router-Ereignis.
    let s = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
    assert_eq!(s["status"], "orphaned");
    assert_eq!(s["steps"].as_array().unwrap().len(), 1, "{s}");
    let b = cli(&w, &["chain", "report", &kette, "--json"]);
    assert_eq!(b.status.code(), Some(0), "{}", text(&b));
}

#[test]
fn chain_run_kennt_route_auto_und_fixed_mit_standard_auto() {
    use clap::Parser;
    use kalnor::cli::{Befehl, ChainBefehl, Cli};
    let route = |zusatz: &[&str]| {
        let mut a = vec!["kalnor", "chain", "run", "--cwd", "/tmp"];
        a.extend(zusatz);
        a.extend(["--", "x"]);
        Cli::try_parse_from(a).map(|c| match c.befehl {
            Befehl::Chain(c) => match c.befehl {
                ChainBefehl::Run(r) => r.route,
                _ => panic!("kein run"),
            },
            _ => panic!("kein chain"),
        })
    };
    // Ohne Angabe bleibt das Feld leer; der Standard (auto) gilt in `chain run`.
    assert_eq!(route(&[]).unwrap(), None);
    assert_eq!(
        route(&["--route", "auto"]).unwrap().as_deref(),
        Some("auto")
    );
    assert_eq!(
        route(&["--route", "fixed"]).unwrap().as_deref(),
        Some("fixed")
    );
    assert!(route(&["--route", "router"]).is_err());
    assert_eq!(
        kalnor::kette::supervisor::Route::default(),
        kalnor::kette::supervisor::Route::Auto
    );
    // Paritaet: CLI-Option und Web-Feld stehen in funktionen.md.
    let vertrag = include_str!("../../../docs/funktionen.md");
    let zeile = vertrag.lines().find(|z| z.contains("`chain.run`")).unwrap();
    assert!(zeile.contains("[--route auto\\|fixed]"), "{zeile}");
    assert!(zeile.contains("`route`"), "{zeile}");
    // P5: die Router-Flags und ihre Web-Felder.
    for stueck in [
        "[--max-tier NAME\\|N]",
        "[--allow-escalation MODELL[,MODELL]…]",
        "[--budget-equiv-usd X]",
        "`max_tier`",
        "`allow_escalation`",
        "`budget_equiv_usd`",
    ] {
        assert!(zeile.contains(stueck), "{stueck}: {zeile}");
    }
}

#[test]
fn paritaet_chain_route_flags_stehen_in_funktionen_md_und_im_web() {
    use clap::CommandFactory;
    let cli = kalnor::cli::Cli::command();
    let route = cli
        .find_subcommand("chain")
        .and_then(|c| c.find_subcommand("route"))
        .expect("chain route");
    let vertrag = include_str!("../../../docs/funktionen.md");
    let zeile = vertrag
        .lines()
        .find(|z| z.contains("`chain.route`"))
        .expect("chain.route");
    let web = include_str!("../src/web/ketten.rs");
    let parameter = web
        .split("const ROUTE_PARAMETER: [&str; ")
        .nth(1)
        .and_then(|t| t.split("];").next())
        .expect("ROUTE_PARAMETER");
    let mut geprueft = 0;
    for arg in route.get_arguments() {
        let Some(lang) = arg.get_long() else { continue };
        if ["explain", "json", "help"].contains(&lang) {
            continue;
        }
        // `--cwd`, `--class`, `--plan-effort` ... stehen im Vertrag; im Web mit Unterstrich
        // (`plan_effort`) und heissen bei Kuerzeln wie `--access` genauso.
        assert!(
            zeile.contains(&format!("--{lang}")),
            "--{lang} fehlt im Vertrag"
        );
        let name = lang.replace('-', "_");
        assert!(
            zeile.contains(&format!("{name}=")),
            "Web-Parameter {name} fehlt im Vertrag"
        );
        assert!(
            parameter.contains(&format!("\"{name}\"")),
            "Web-Parameter {name} fehlt in ROUTE_PARAMETER"
        );
        geprueft += 1;
    }
    assert!(geprueft >= 13, "zu wenige Flags geprueft: {geprueft}");
    // Umgekehrt: jeder Web-Parameter ist ein Flag.
    for eintrag in parameter.split('"').skip(1).step_by(2) {
        let lang = eintrag.replace('_', "-");
        assert!(
            route
                .get_arguments()
                .any(|a| a.get_long() == Some(lang.as_str())),
            "Web-Parameter {eintrag} ohne CLI-Flag"
        );
    }
}

// ---------- Router (R23 P5: Standard auto, Flags) ----------

/// Skript der Eskalation: Umsetzer flash, Review kimi, rote Pruefung, Reparatur kimi
/// (Stufe 2), Review Runde 2 deepseek-v4-pro.
fn skript_eskalation() -> Vec<Value> {
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    skript.push(als(review_befund(), KIMI));
    skript.extend(alle_als(schreiben("src/neu2.rs", "fn zwei() {}\n"), KIMI));
    skript.push(als(review_gut(), PRO));
    skript
}

#[test]
fn ohne_route_nutzt_ein_lauf_den_router_und_fragt_keine_kontingente_ab() {
    if !umgebung_ok() {
        return;
    }
    // Kein `--route`: Standard ist auto. Der Kontingent-Testhaken ersetzt die Netzabfrage.
    let w = welt();
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    skript.push(als(review_gut(), KIMI));
    let server = fake(&skript, &w.pause);
    let politik = testpolitik(|_| {});
    let o = ausfuehren(router_befehl_mit_standard(
        &w,
        &url(&server),
        Some(&politik),
        OHNE_KONTINGENT,
        &["--class", "external"],
    ));
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let kette = run_id(&o);
    let e = ereignisse(&w, &kette);
    router_strom_pruefen(&e);
    assert_eq!(routing(&e).len(), 3, "{:?}", routing(&e));
    let status = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
    assert_eq!(status["router"]["policy_source"], "override");
    assert_eq!(status["router"]["quota_source"], "snapshot");
    // Ohne die Pins aus `chains.v1.json`: die Rollen kommen vom Router (kimi als Reviewer).
    assert_eq!(status["steps"][3]["model"], KIMI);
}

#[test]
fn allow_escalation_schaltet_ein_nicht_automatisches_modell_fuer_die_reparatur_frei() {
    if !umgebung_ok() {
        return;
    }
    // kimi ist im Umsetzer nicht automatisch waehlbar (`auto: false`); ohne Freigabe endet die
    // Kette mit `needs_allow_escalation` (siehe Test oben), mit `--allow-escalation` repariert
    // kimi. Dazu `--budget-equiv-usd`: der Wert steht in `chain_started.router`.
    let w = welt();
    let server = fake(&skript_eskalation(), &w.pause);
    let politik = testpolitik(|p| {
        for klasse in ["routine", "hard"] {
            p["ladders"]["implement"][klasse]["entries"][1]["auto"] = json!(false);
        }
    });
    let mut zusatz = vec![
        "--class",
        "external",
        "--route",
        "auto",
        "--allow-escalation",
        "kimi-k3.1-pro",
        "--budget-equiv-usd",
        "50",
        "--max-tier",
        "standard",
    ];
    zusatz.extend(CHECK_GRUEN);
    let o = ausfuehren(router_befehl(
        &w,
        &url(&server),
        Some(&politik),
        OHNE_KONTINGENT,
        &zusatz,
    ));
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let kette = run_id(&o);
    let e = ereignisse(&w, &kette);
    router_strom_pruefen(&e);
    let gewaehlt: Vec<String> = routing(&e).into_iter().map(|r| r.1).collect();
    assert_eq!(gewaehlt[3], "kimi:kimi-k3.1-pro", "{gewaehlt:?}");
    let (verdict, note, reparaturen) = bereit(&e).unwrap();
    assert_eq!((verdict, reparaturen, note), (KettenUrteil::Pass, 1, None));
    let router = e
        .iter()
        .find_map(|x| match &x.payload {
            Payload::ChainStarted(k) => k.router.clone(),
            _ => None,
        })
        .unwrap();
    assert_eq!(router.budget_equiv_micro_usd, Some(50_000_000));
    // Die Schrittleiste: die Reparatur ist eskaliert (Rolle, Grund, Ausloeser).
    let status = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
    let reparatur = status["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["step"] == "repair")
        .unwrap();
    assert_eq!(
        reparatur["escalation"],
        json!({"state": "escalated", "from": "deepseek:deepseek-flash",
               "to": "kimi:kimi-k3.1-pro", "reason": "quality_gate", "trigger": "review_findings"})
    );
    assert!(status["escalation_blocked"].is_null());
    let t = text(&cli(&w, &["chain", "status", &kette]));
    assert!(
        t.contains("escalated from deepseek:deepseek-flash") && t.contains("Befunde des Reviews"),
        "{t}"
    );
    // Gegenprobe: dieselbe Kette ohne Eskalation traegt keine Kennzeichnung (plan, implement).
    assert!(
        status["steps"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["step"] != "repair")
            .all(|s| s.get("escalation").is_none()),
        "{status}"
    );
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

#[test]
fn blockierte_eskalation_steht_im_status_als_blockiert() {
    if !umgebung_ok() {
        return;
    }
    // Wie Fall 1 von O1 (no_reviewer): der Umsetzer repariert auf gleicher Stufe, die Kette
    // meldet `escalation_blocked(no_reviewer)`; der Reparaturschritt ist nicht eskaliert.
    let w = welt();
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    skript.push(als(review_befund(), KIMI));
    skript.extend(alle_als(schreiben("src/neu2.rs", "fn zwei() {}\n"), FLASH));
    skript.push(als(review_gut(), KIMI));
    let server = fake(&skript, &w.pause);
    let politik = testpolitik(|p| {
        for klasse in ["routine", "hard"] {
            p["ladders"]["review"][klasse]["entries"]
                .as_array_mut()
                .unwrap()
                .truncate(1);
        }
    });
    let mut zusatz = vec!["--class", "external", "--route", "auto"];
    zusatz.extend(CHECK_GRUEN);
    let o = ausfuehren(router_befehl(
        &w,
        &url(&server),
        Some(&politik),
        OHNE_KONTINGENT,
        &zusatz,
    ));
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let kette = run_id(&o);
    let status = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
    assert_eq!(status["escalation_blocked"], "no_reviewer");
    let reparatur = status["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["step"] == "repair")
        .unwrap();
    assert_eq!(
        reparatur["escalation"],
        json!({"state": "blocked", "reason": "no_reviewer"})
    );
    let t = text(&cli(&w, &["chain", "status", &kette]));
    assert!(t.contains("Eskalation blockiert: no_reviewer"), "{t}");
}

#[test]
fn max_tier_light_laesst_keinen_reviewer_ab_stufe_2_zu_und_ist_ein_startfehler() {
    let w = welt();
    let politik = testpolitik(|_| {});
    // Alle Reviewer der Testpolitik stehen auf Stufe 2: `--max-tier light` sperrt sie.
    let o = ausfuehren(router_befehl(
        &w,
        "http://127.0.0.1:9",
        Some(&politik),
        OHNE_KONTINGENT,
        &[
            "--class",
            "external",
            "--route",
            "auto",
            "--max-tier",
            "light",
        ],
    ));
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let t = text(&o);
    assert!(
        t.contains("--max-tier cap (tier 1) also applies to the reviewer"),
        "{t}"
    );
    assert!(reservierung_frei(&w));
    assert!(ledger(&w).lauf_ids().unwrap().is_empty());
}

#[test]
fn max_tier_ohne_ursache_haengt_den_obergrenzen_zusatz_nicht_an() {
    let w = welt();
    let politik = testpolitik(|_| {});
    // Klasse local: der Router findet dort keinen Kandidaten, unabhaengig von der Obergrenze
    // (standard ist die hoechste Stufe der Testpolitik). Der Zusatz "erhoehe sie" waere falsch.
    let o = ausfuehren(router_befehl(
        &w,
        "http://127.0.0.1:9",
        Some(&politik),
        OHNE_KONTINGENT,
        &[
            "--class",
            "local",
            "--route",
            "auto",
            "--max-tier",
            "standard",
        ],
    ));
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let t = text(&o);
    assert!(t.contains("cannot assign"), "{t}");
    assert!(!t.contains("Obergrenze"), "{t}");
    assert!(reservierung_frei(&w));
    assert!(ledger(&w).lauf_ids().unwrap().is_empty());
}

#[test]
fn router_flags_sind_nur_mit_auto_zulaessig_und_werden_geprueft() {
    let w = welt();
    let politik = testpolitik(|_| {});
    let start = |zusatz: &[&str]| {
        ausfuehren(router_befehl_mit_standard(
            &w,
            "http://127.0.0.1:9",
            Some(&politik),
            OHNE_KONTINGENT,
            &[&["--class", "external"][..], zusatz].concat(),
        ))
    };
    let faelle: [(&[&str], &str); 11] = [
        // Mit fixed: Bedienfehler mit Hinweis.
        (
            &["--route", "fixed", "--max-tier", "light"],
            "--max-tier is only valid with --route auto",
        ),
        (
            &["--route", "fixed", "--allow-escalation", "kimi-k3.1-pro"],
            "--allow-escalation is only valid with --route auto",
        ),
        (
            &["--route", "fixed", "--budget-equiv-usd", "1"],
            "--budget-equiv-usd is only valid with --route auto",
        ),
        // Ungueltige Werte (Standard auto).
        (&["--max-tier", "gibts-nicht"], "Unknown tier"),
        (&["--max-tier", "9"], "Unknown tier"),
        (
            &["--allow-escalation", "gibts-nicht"],
            "not in any policy ladder",
        ),
        (
            &["--allow-escalation", "kimi:deepseek-flash"],
            "not in any policy ladder",
        ),
        (&["--allow-escalation", "kimi-k3.1-pro@high"], "no '@'"),
        (&["--allow-escalation", "kimi-k3.1-pro,,x"], "empty value"),
        (&["--budget-equiv-usd", "abc"], "--budget-equiv-usd"),
        (
            &["--budget-equiv-usd", "1.1234567"],
            "höchstens 6 Nachkommastellen",
        ),
    ];
    for (zusatz, hinweis) in faelle {
        let o = start(&[zusatz, &["--", "A"]].concat());
        assert_eq!(o.status.code(), Some(2), "{zusatz:?}: {}", text(&o));
        assert!(text(&o).contains(hinweis), "{zusatz:?}: {}", text(&o));
    }
    assert!(reservierung_frei(&w));
    assert!(ledger(&w).lauf_ids().unwrap().is_empty());
}

#[test]
fn mehrdeutiges_modell_in_allow_escalation_ist_ein_bedienfehler() {
    let w = welt();
    // Dasselbe Modell unter zwei Backends (gleiche Stufe): bloss ist mehrdeutig, mit
    // BACKEND:MODELL eindeutig.
    let politik = testpolitik(|p| {
        let mut zweites = p["ladders"]["implement"]["routine"]["entries"][1].clone();
        zweites["backend"] = json!("deepseek");
        zweites["rank"] = json!(99);
        p["ladders"]["implement"]["routine"]["entries"]
            .as_array_mut()
            .unwrap()
            .push(zweites);
    });
    let o = ausfuehren(router_befehl_mit_standard(
        &w,
        "http://127.0.0.1:9",
        Some(&politik),
        OHNE_KONTINGENT,
        &["--class", "external", "--allow-escalation", KIMI, "--", "A"],
    ));
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("ambiguous"), "{}", text(&o));
    assert!(ledger(&w).lauf_ids().unwrap().is_empty());
}

#[test]
fn chain_run_parst_die_router_flags_und_nennt_sie_im_hilfetext() {
    use clap::{CommandFactory, Parser};
    use kalnor::cli::{Befehl, ChainBefehl, Cli};
    let lauf = |zusatz: &[&str]| {
        let mut a = vec!["kalnor", "chain", "run", "--cwd", "/tmp"];
        a.extend(zusatz);
        a.extend(["--", "x"]);
        Cli::try_parse_from(a).map(|c| match c.befehl {
            Befehl::Chain(c) => match c.befehl {
                ChainBefehl::Run(r) => r,
                _ => panic!("kein run"),
            },
            _ => panic!("kein chain"),
        })
    };
    let r = lauf(&[
        "--max-tier",
        "standard",
        "--allow-escalation",
        "a,b",
        "--allow-escalation",
        "c",
        "--budget-equiv-usd",
        "2.5",
    ])
    .unwrap();
    assert_eq!(r.max_tier.as_deref(), Some("standard"));
    assert_eq!(r.allow_escalation, ["a", "b", "c"]);
    assert_eq!(r.budget_equiv_usd.as_deref(), Some("2.5"));
    let r = lauf(&[]).unwrap();
    assert!(r.max_tier.is_none() && r.allow_escalation.is_empty() && r.budget_equiv_usd.is_none());
    for fehlt_wert in [
        ["--max-tier"],
        ["--allow-escalation"],
        ["--budget-equiv-usd"],
    ] {
        assert!(lauf(&fehlt_wert).is_err(), "{fehlt_wert:?}");
    }
    // Hilfetext: die Flags und der neue Standard stehen drin, `chain route` kennt sie auch.
    let mut cmd = Cli::command();
    let chain = cmd.find_subcommand_mut("chain").unwrap();
    let hilfe = |name: &str, chain: &mut clap::Command| {
        chain
            .find_subcommand_mut(name)
            .unwrap()
            .render_help()
            .to_string()
    };
    let run = hilfe("run", chain);
    for teil in [
        "--max-tier <TIER>",
        "--allow-escalation <MODEL>",
        "--budget-equiv-usd <USD>",
        "auto (default, router per step",
        "with --route auto",
    ] {
        assert!(run.contains(teil), "{teil}: {run}");
    }
    let route = hilfe("route", chain);
    for teil in [
        "--max-tier <TIER>",
        "--allow-escalation <MODEL>",
        "--budget-usd <USD>",
        "--budget-equiv-usd <USD>",
        "--plan <ROLE>",
        "--implement <ROLE>",
        "--review <ROLE>",
        "--plan-effort <LEVEL>",
        "--implement-effort <LEVEL>",
        "--review-effort <LEVEL>",
        "--access <ACCESS>",
    ] {
        assert!(route.contains(teil), "{teil}: {route}");
    }
}

// ---------- Ausfallpfad (P8): Ausweichen, Warten, Arbeitskopie-Regel ----------

/// Leitern fuer den Ausfallpfad: Planer und Umsetzer haben je zwei Eintraege auf derselben
/// Stufe (deepseek, kimi), der Reviewer kimi, deepseek-v4-pro und das Abo `claude`.
/// `failover` stammt aus der eingebetteten Politik (F13).
fn ausweich_politik(aendern: impl FnOnce(&mut Value)) -> Value {
    testpolitik(|p| {
        let e = |backend: &str, model: &str, rank: u32| {
            json!({"tier": 1, "backend": backend, "model": model, "effort": null,
                   "auto": true, "rank": rank})
        };
        let zwei = json!({"start_tier": 1, "entries": [
            e("deepseek", FLASH, 1), e("kimi", KIMI, 2)]});
        let pruefer = json!({"start_tier": 1, "entries": [
            e("kimi", KIMI, 1), e("deepseek", PRO, 2), e("claude", "claude-opus-5-5", 3)]});
        p["tiers"] = json!([{"tier": 1, "name": "light"}]);
        p["ladders"] = json!({
            "plan": {"small": zwei.clone(), "large": zwei.clone()},
            "implement": {"routine": zwei.clone(), "hard": zwei},
            "review": {"routine": pruefer.clone(), "hard": pruefer},
        });
        aendern(p);
    })
}

/// Antwortskript einer Kette ohne Ausfall: Plan, Umsetzer schreibt `src/neu.rs`, Review.
fn skript_ausweichen(umsetzer: &str, reviewer: &str) -> Vec<Value> {
    let mut s = vec![als(plan_antwort(&["src"]), FLASH)];
    s.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), umsetzer));
    s.push(als(review_gut(), reviewer));
    s
}

/// `chain run --route auto` mit der Politik und den Testhaken (`env`).
fn ausweich_befehl(
    w: &Welt,
    server: &FakeAnbieter,
    politik: &Value,
    zusatz: &[&str],
    env: &[(&str, &str)],
) -> Command {
    let mut alle = vec!["--class", "external", "--route", "auto"];
    alle.extend_from_slice(zusatz);
    let mut b = router_befehl(w, &url(server), Some(politik), OHNE_KONTINGENT, &alle);
    for (k, v) in env {
        b.env(k, v);
    }
    b
}

fn ausfall_lauf(
    w: &Welt,
    skript: &[Value],
    politik: &Value,
    zusatz: &[&str],
    env: &[(&str, &str)],
) -> (Output, String, Vec<Ereignis>, FakeAnbieter) {
    let server = fake(skript, &w.pause);
    let o = ausfuehren(ausweich_befehl(w, &server, politik, zusatz, env));
    let kette = run_id(&o);
    let e = ereignisse(w, &kette);
    (o, kette, e, server)
}

/// Anlass und Ausfall jeder `routing_decision` als `(Schritt, chosen, reason, after_failure)`.
type Anlass4 = (String, String, String, Option<(String, String)>);

fn anlaesse(e: &[Ereignis]) -> Vec<Anlass4> {
    e.iter()
        .filter_map(|x| match &x.payload {
            Payload::RoutingDecision(r) => Some((
                serde_json::to_value(r.step)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned(),
                r.chosen.clone().unwrap_or_default(),
                r.reason.map_or("-", |a| a.name()).to_owned(),
                r.after_failure
                    .as_ref()
                    .map(|f| (f.step_run_id.clone(), f.class.name().to_owned())),
            )),
            _ => None,
        })
        .collect()
}

fn hat(e: &[Ereignis], typ: &str) -> usize {
    typen(e).iter().filter(|t| *t == typ).count()
}

/// Fehlerklasse je `chain_step_finished` in der Reihenfolge der Schritte.
fn klassen(e: &[Ereignis]) -> Vec<Option<&'static str>> {
    e.iter()
        .filter_map(|x| match &x.payload {
            Payload::ChainStepFinished(s) => Some(s.failure_class.map(|k| k.name())),
            _ => None,
        })
        .collect()
}

fn schritt_lauf_id(e: &[Ereignis], nr: usize) -> String {
    e.iter()
        .filter_map(|x| match &x.payload {
            Payload::ChainStepStarted(s) => s.step_run_id.clone(),
            _ => None,
        })
        .nth(nr)
        .unwrap()
}

#[test]
fn overloaded_weicht_auf_den_ersatz_derselben_stufe_aus_und_die_kette_gelingt() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Schrittlauf 2 (Umsetzer deepseek-flash) scheitert mit `overloaded`, obwohl er
    // geschrieben hat: die Arbeitskopie wird verworfen, kimi uebernimmt (gleiche Stufe).
    // Der Reviewer ist danach deepseek-v4-pro: die Sperre von deepseek gilt nur bis zum
    // Ende des Umsetzer-Schritts.
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), KIMI));
    skript.push(als(review_gut(), PRO));
    let (o, kette, e, _s) = ausfall_lauf(
        &w,
        &skript,
        &ausweich_politik(|_| {}),
        &[],
        &[(
            "KALNOR_CHAIN_TEST_FAILURE",
            r#"[{"try":2,"class":"overloaded"}]"#,
        )],
    );
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    router_strom_pruefen(&e);
    let fehler_lauf = schritt_lauf_id(&e, 1);
    let a = anlaesse(&e);
    assert_eq!(
        a.iter()
            .map(|x| (x.0.as_str(), x.1.as_str(), x.2.as_str()))
            .collect::<Vec<_>>(),
        [
            ("plan", "deepseek:deepseek-flash", "initial"),
            ("implement", "deepseek:deepseek-flash", "initial"),
            ("implement", "kimi:kimi-k3.1-pro", "sidestep"),
            ("review", "deepseek:deepseek-v4-pro", "initial"),
        ]
    );
    assert_eq!(
        a[2].3,
        Some((fehler_lauf.clone(), "overloaded".to_owned())),
        "after_failure nennt den gescheiterten Schrittlauf"
    );
    assert!(a.iter().enumerate().all(|(i, x)| (i == 2) == x.3.is_some()));
    // Reihenfolge: Ende des gescheiterten Laufs (mit Klasse), Reset, Entscheidung, Start.
    let t = typen(&e);
    let i = t.iter().position(|x| x == "chain_step_reset").unwrap();
    assert_eq!(
        t[i - 1..=i + 2],
        [
            "chain_step_finished",
            "chain_step_reset",
            "routing_decision",
            "chain_step_started"
        ]
    );
    let reset = e
        .iter()
        .find_map(|x| match &x.payload {
            Payload::ChainStepReset(r) => Some((r.step, r.attempt, r.files)),
            _ => None,
        })
        .unwrap();
    assert_eq!(reset, (KettenSchritt::Implement, 1, 1));
    assert_eq!(hat(&e, "chain_wait"), 0);
    assert_eq!(
        klassen(&e),
        [None, Some("overloaded"), None, None, None],
        "{:?}",
        schritte(&e)
    );
    assert_eq!(
        schritte(&e)[1..3],
        [
            (KettenSchritt::Implement, 1, KettenAusgang::Error),
            (KettenSchritt::Implement, 1, KettenAusgang::Ok)
        ]
    );
    assert_eq!(bereit(&e).unwrap().0, KettenUrteil::PassUnchecked);
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
    // Status und Text: Klasse, Ausweichen, verworfene Arbeitskopie.
    let s = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
    let st = s["steps"].as_array().unwrap();
    assert_eq!(st[1]["failure_class"], "overloaded");
    assert_eq!(st[1]["reset_files"], 1);
    assert_eq!(st[2]["after_failure"]["reason"], "sidestep");
    assert_eq!(st[2]["after_failure"]["step_run_id"], json!(fehler_lauf));
    assert_eq!(s["waiting"], Value::Null);
    let txt = text(&cli(&w, &["chain", "status", &kette]));
    assert!(txt.contains("(Ausfall: overloaded)"), "{txt}");
    assert!(txt.contains("(fallback after overloaded)"), "{txt}");
    assert!(txt.contains("workcopy discarded: 1 file(s)"), "{txt}");
    // Der Bericht zaehlt jeden Versuch: flash (Plan und gescheiterter Umsetzer), kimi, v4-pro.
    let b = json_aus(&cli(
        &w,
        &["chain", "report", &kette, "--by", "model", "--json"],
    ));
    let gruppen: Vec<(String, u64)> = b["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["key"].as_str().unwrap().to_owned(),
                g["n_steps"].as_u64().unwrap_or(0),
            )
        })
        .collect();
    assert_eq!(
        gruppen,
        [
            ("deepseek:deepseek-flash".to_owned(), 2),
            ("deepseek:deepseek-v4-pro".to_owned(), 1),
            ("kimi:kimi-k3.1-pro".to_owned(), 1),
        ],
        "{b}"
    );
    // Die Arbeitskopie traegt nur das Ergebnis des Ersatzes.
    let a = cli(&w, &["apply", &kette]);
    assert_eq!(a.status.code(), Some(0), "{}", text(&a));
    assert_eq!(
        fs::read_to_string(w.cwd.join("src/neu.rs")).unwrap(),
        "fn neu() {}\n"
    );
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

#[test]
fn rate_limited_wartet_und_wiederholt_denselben_eintrag() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Der erste Planlauf bekommt 429 mit Retry-After 31 s (ueber der Grenze der Ebene 1:
    // sofortiges Ende mit der Klasse). Der Supervisor wartet (verkuerzt per Testhaken) und
    // startet denselben Eintrag noch einmal (`repeat`).
    let mut skript = vec![
        json!({"status": 429, "retry_after": 31, "body": {"error": {"message": "slow down"}}}),
    ];
    skript.extend(skript_ausweichen(FLASH, KIMI));
    let (o, kette, e, _s) = ausfall_lauf(
        &w,
        &skript,
        &ausweich_politik(|_| {}),
        &[],
        &[("KALNOR_CHAIN_TEST_WAIT_MS", "30")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    router_strom_pruefen(&e);
    let a = anlaesse(&e);
    let fehler_lauf = schritt_lauf_id(&e, 0);
    assert_eq!(
        a.iter().map(|x| x.2.as_str()).collect::<Vec<_>>(),
        ["initial", "repeat", "initial", "initial"]
    );
    assert_eq!(a[0].1, a[1].1, "derselbe Eintrag");
    assert_eq!(a[1].3, Some((fehler_lauf, "rate_limited".to_owned())));
    let t = typen(&e);
    let i = t.iter().position(|x| x == "chain_wait").unwrap();
    assert_eq!(
        t[i - 1..=i + 2],
        [
            "chain_step_finished",
            "chain_wait",
            "routing_decision",
            "chain_step_started"
        ]
    );
    let Payload::ChainWait(wait) = &e[i].payload else {
        unreachable!()
    };
    assert_eq!(
        (
            wait.step,
            wait.attempt,
            wait.backend.as_str(),
            wait.class.name()
        ),
        (KettenSchritt::Plan, 1, "deepseek", "rate_limited")
    );
    assert!(
        kalnor::konfig::parse_ts(&wait.until).is_ok(),
        "{}",
        wait.until
    );
    assert_eq!(hat(&e, "chain_step_reset"), 0, "Planer schreibt nicht");
    assert_eq!(klassen(&e)[0], Some("rate_limited"));
    assert_eq!(
        schritte(&e)[0..2],
        [
            (KettenSchritt::Plan, 1, KettenAusgang::Error),
            (KettenSchritt::Plan, 1, KettenAusgang::Ok)
        ]
    );
    assert!(bereit(&e).is_some());
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

#[test]
fn quota_window_weicht_aus_und_sperrt_das_backend_bis_zum_reset() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Schrittlauf 3 (Review durch kimi) meldet ein Tagesfenster mit weit entferntem Reset
    // (Jahr 2100): kein Warten. Der Ersatz ist das Abo `claude` (deepseek-v4-pro faellt als
    // Backend des Umsetzers heraus, kimi ist gesperrt).
    let skript = skript_ausweichen(FLASH, KIMI);
    let mut befehl_env = vec![(
        "KALNOR_CHAIN_TEST_FAILURE",
        r#"[{"try":3,"class":"quota_window","resets_at":4102444800}]"#,
    )];
    let server = fake(&skript, &w.pause);
    let mut b = ausweich_befehl(&w, &server, &ausweich_politik(|_| {}), &[], &befehl_env);
    b.env("KALNOR_CLAUDE_BIN", abo_reviewer(&w));
    befehl_env.clear();
    let o = ausfuehren(b);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let kette = run_id(&o);
    let e = ereignisse(&w, &kette);
    router_strom_pruefen(&e);
    let a = anlaesse(&e);
    assert_eq!(a.len(), 4, "{a:?}");
    assert_eq!(
        (a[3].0.as_str(), a[3].1.as_str(), a[3].2.as_str()),
        ("review", "claude:claude-opus-5-5", "sidestep")
    );
    assert_eq!(
        a[3].3,
        Some((schritt_lauf_id(&e, 2), "quota_window".to_owned()))
    );
    assert_eq!(hat(&e, "chain_wait"), 0);
    assert_eq!(hat(&e, "chain_step_reset"), 0, "Review schreibt nicht");
    assert_eq!(klassen(&e)[3], Some("quota_window"), "{:?}", schritte(&e));
    // Der Review zaehlt als Versuch 1 des Reviews, der Ersatz ebenso.
    assert_eq!(
        schritte(&e)[3..],
        [
            (KettenSchritt::Review, 1, KettenAusgang::Error),
            (KettenSchritt::Review, 1, KettenAusgang::Ok)
        ]
    );
    assert!(bereit(&e).is_some());
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
}

#[test]
fn quota_window_wartet_bis_zum_reset_wenn_kein_ersatz_bleibt() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Der Planer hat nur einen Eintrag: Ausweichen ist blockiert, der Reset liegt in
    // Reichweite (3 s, Aufschlag 1 s; die Schlafzeit ist per Testhaken verkuerzt): warten,
    // dann derselbe Eintrag. Die beim Versuch zu ausweichen eingetragene Sperre entfaellt,
    // sonst waere der Eintrag `backend_blocked`.
    let reset = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3;
    let hook = format!(r#"[{{"try":1,"class":"quota_window","resets_at":{reset}}}]"#);
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(skript_ausweichen(FLASH, KIMI));
    let politik = ausweich_politik(|p| {
        let nur_flash = json!({"start_tier": 1, "entries": [
            {"tier": 1, "backend": "deepseek", "model": FLASH, "effort": null,
             "auto": true, "rank": 1}]});
        p["ladders"]["plan"] = json!({"small": nur_flash.clone(), "large": nur_flash});
    });
    let (o, kette, e, _s) = ausfall_lauf(
        &w,
        &skript,
        &politik,
        &[],
        &[
            ("KALNOR_CHAIN_TEST_FAILURE", &hook),
            ("KALNOR_CHAIN_TEST_WAIT_MS", "30"),
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    router_strom_pruefen(&e);
    let a = anlaesse(&e);
    assert_eq!(
        a.iter().map(|x| x.2.as_str()).collect::<Vec<_>>(),
        ["initial", "repeat", "initial", "initial"]
    );
    assert_eq!(a[1].3.as_ref().map(|f| f.1.as_str()), Some("quota_window"));
    assert_eq!(hat(&e, "chain_wait"), 1);
    assert!(!a.iter().any(|x| x.2 == "sidestep"));
    assert!(bereit(&e).is_some());
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
}

#[test]
fn auth_beendet_die_kette_ohne_ausweichen() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // 401 im ersten Planlauf. kimi stuende als Ersatz bereit, die Regel `auth` ist `fail`.
    let skript = vec![json!({"status": 401, "body": {"error": {"message": "bad key"}}})];
    let (o, kette, e, _s) = ausfall_lauf(&w, &skript, &ausweich_politik(|_| {}), &[], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert_eq!(
        schritte(&e),
        [(KettenSchritt::Plan, 1, KettenAusgang::Error)]
    );
    assert_eq!(klassen(&e), [Some("auth")]);
    assert_eq!(anlaesse(&e).len(), 1);
    for t in ["chain_wait", "chain_step_reset"] {
        assert_eq!(hat(&e, t), 0, "{t}");
    }
    let (status, _) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Error);
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

#[test]
fn context_length_weicht_nur_auf_groesseren_kontext_aus_sonst_ende() {
    if !umgebung_ok() {
        return;
    }
    let hook = r#"[{"try":1,"class":"context_length"}]"#;
    // Fall 1: deepseek-flash (1.000.000 Token) scheitert, kimi hat mehr (1.048.576).
    let w = welt();
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    // Der Ersatzplan kommt von kimi: dieselbe Antwort, anderes Modell.
    skript.extend(skript_ausweichen(FLASH, KIMI));
    skript[1] = als(plan_antwort(&["src"]), KIMI);
    let (o, kette, e, _s) = ausfall_lauf(
        &w,
        &skript,
        &ausweich_politik(|_| {}),
        &[],
        &[("KALNOR_CHAIN_TEST_FAILURE", hook)],
    );
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    router_strom_pruefen(&e);
    let a = anlaesse(&e);
    assert_eq!(
        (a[1].0.as_str(), a[1].1.as_str(), a[1].2.as_str()),
        ("plan", "kimi:kimi-k3.1-pro", "sidestep")
    );
    assert_eq!(
        a[1].3.as_ref().map(|f| f.1.as_str()),
        Some("context_length")
    );
    // Die Sperre trifft nur das Paar und nur diesen Schritt: der Umsetzer ist wieder flash.
    assert_eq!(a[2].1, "deepseek:deepseek-flash");
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
    // Fall 2: kimi scheitert zuerst, es gibt keinen Eintrag mit groesserem Kontext.
    let w = welt();
    let politik = ausweich_politik(|p| {
        let e = |backend: &str, model: &str, rank: u32| {
            json!({"tier": 1, "backend": backend, "model": model, "effort": null,
                   "auto": true, "rank": rank})
        };
        let kimi_zuerst = json!({"start_tier": 1, "entries": [
            e("kimi", KIMI, 1), e("deepseek", FLASH, 2)]});
        p["ladders"]["plan"] = json!({"small": kimi_zuerst.clone(), "large": kimi_zuerst});
    });
    let skript = vec![als(plan_antwort(&["src"]), KIMI)];
    let (o, kette, e, _s) = ausfall_lauf(
        &w,
        &skript,
        &politik,
        &[],
        &[("KALNOR_CHAIN_TEST_FAILURE", hook)],
    );
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Error);
    assert!(detail.contains("context_too_small"), "{detail}");
    assert_eq!(
        schritte(&e),
        [(KettenSchritt::Plan, 1, KettenAusgang::Error)]
    );
    assert_eq!(klassen(&e), [Some("context_length")]);
    assert_eq!(anlaesse(&e).len(), 1);
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
}

#[test]
fn reparatur_mit_aenderungen_beendet_die_kette_statt_neu_zu_starten() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Review meldet Befund -> Reparatur (Schrittlauf 4). Sie schreibt neu2.rs und
    // scheitert dann mit `overloaded`: ein Neustart haette halbfertige Arbeit eines
    // gescheiterten Modells als Grundlage (F10), die Kette endet.
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    skript.push(als(review_befund(), KIMI));
    skript.extend(alle_als(schreiben("src/neu2.rs", "fn zwei() {}\n"), FLASH));
    let mut zusatz = vec![];
    zusatz.extend(CHECK_GRUEN);
    let (o, kette, e, _s) = ausfall_lauf(
        &w,
        &skript,
        &ausweich_politik(|_| {}),
        &zusatz,
        &[(
            "KALNOR_CHAIN_TEST_FAILURE",
            r#"[{"try":4,"class":"overloaded"}]"#,
        )],
    );
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Error);
    assert!(detail.contains("no restart"), "{detail}");
    assert_eq!(
        schritte(&e).last(),
        Some(&(KettenSchritt::Repair, 1, KettenAusgang::Error))
    );
    assert_eq!(klassen(&e).last(), Some(&Some("overloaded")));
    assert_eq!(hat(&e, "chain_step_reset"), 0);
    assert!(!anlaesse(&e).iter().any(|x| x.2 == "sidestep"));
    assert!(bereit(&e).is_none());
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

#[test]
fn max_sidesteps_begrenzt_die_versuche_des_ausfallpfads() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let politik = ausweich_politik(|p| p["failover"]["max_sidesteps"] = json!(1));
    // Umsetzer flash scheitert (Ausweichen auf kimi), kimi scheitert ebenfalls: Ende.
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), KIMI));
    let (o, kette, e, _s) = ausfall_lauf(
        &w,
        &skript,
        &politik,
        &[],
        &[(
            "KALNOR_CHAIN_TEST_FAILURE",
            r#"[{"try":2,"class":"overloaded"},{"try":3,"class":"overloaded"}]"#,
        )],
    );
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Error);
    assert!(detail.contains("max_sidesteps"), "{detail}");
    assert_eq!(anlaesse(&e).iter().filter(|x| x.2 == "sidestep").count(), 1);
    assert_eq!(klassen(&e)[1..], [Some("overloaded"), Some("overloaded")]);
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

#[test]
fn reviewer_weicht_nur_auf_einen_unabhaengigen_eintrag_aus() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Umsetzer deepseek-flash, Reviewer kimi scheitert (`overloaded`). deepseek-v4-pro waere
    // der naechste Eintrag, hat aber dieselbe Familie wie der Umsetzer; ohne `claude` in der
    // Leiter bleibt kein unabhaengiger Ersatz: die Kette endet mit dem Grund.
    let politik = ausweich_politik(|p| {
        let e = |backend: &str, model: &str, rank: u32| {
            json!({"tier": 1, "backend": backend, "model": model, "effort": null,
                   "auto": true, "rank": rank})
        };
        let pruefer = json!({"start_tier": 1, "entries": [
            e("kimi", KIMI, 1), e("deepseek", PRO, 2)]});
        p["ladders"]["review"] = json!({"routine": pruefer.clone(), "hard": pruefer});
    });
    let skript = skript_ausweichen(FLASH, KIMI);
    let (o, kette, e, _s) = ausfall_lauf(
        &w,
        &skript,
        &politik,
        &[],
        &[(
            "KALNOR_CHAIN_TEST_FAILURE",
            r#"[{"try":3,"class":"overloaded"}]"#,
        )],
    );
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (_, detail) = ende_status(&e);
    assert!(detail.contains("same_backend_as_builder"), "{detail}");
    assert!(!anlaesse(&e).iter().any(|x| x.2 == "sidestep"));
    // Weicht der Umsetzer aus (deepseek -> kimi), gilt die Machbarkeit des Reviews: kimi
    // scheidet als Reviewer aus (derselbe Backend), deepseek ist gesperrt. Ohne `claude` in
    // der Leiter bleibt kein Reviewer, die Kette endet mit `no_reviewer`.
    let w2 = welt();
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    let (o, kette2, e2, _s2) = ausfall_lauf(
        &w2,
        &skript,
        &politik,
        &[],
        &[(
            "KALNOR_CHAIN_TEST_FAILURE",
            r#"[{"try":2,"class":"overloaded"}]"#,
        )],
    );
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (_, detail) = ende_status(&e2);
    assert!(detail.contains("no_reviewer"), "{detail}");
    assert!(!anlaesse(&e2).iter().any(|x| x.2 == "sidestep"));
    let _ = kette;
    ledger(&w2)
        .pruefe_lauf(&RunId::parse(&kette2).unwrap())
        .unwrap();
}

#[test]
fn route_fixed_kennt_keinen_ausfallpfad_und_schreibt_keine_klasse() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Modus fixed: derselbe Ausfall beendet die Kette wie im R21-Stand, ohne Klasse im
    // Ereignis, ohne Warten, ohne neue Ereignistypen.
    let skript = skript_plan_impl();
    let server = fake(&skript, &w.pause);
    let mut b = chain_befehl(&w, &server, &[], "Lege src/neu.rs an.");
    b.env(
        "KALNOR_CHAIN_TEST_FAILURE",
        r#"[{"try":1,"class":"overloaded"}]"#,
    );
    let o = ausfuehren(b);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let e = ereignisse(&w, &run_id(&o));
    assert_eq!(
        schritte(&e),
        [(KettenSchritt::Plan, 1, KettenAusgang::Error)]
    );
    assert_eq!(klassen(&e), [None]);
    for t in ["chain_wait", "chain_step_reset", "routing_decision"] {
        assert_eq!(hat(&e, t), 0, "{t}");
    }
}

/// Wartet, bis die Kette `chain_wait` geschrieben hat (Ereignis, keine Zeit), und gibt ihre ID.
fn warte_auf_chain_wait(w: &Welt) -> String {
    let l = ledger(w);
    let ende = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(id) = l.lauf_ids().unwrap().into_iter().find(|id| {
            l.ereignisse(id)
                .unwrap()
                .iter()
                .any(|x| matches!(x.payload, Payload::ChainWait(_)))
        }) {
            return id.as_str().to_owned();
        }
        assert!(Instant::now() < ende, "kein chain_wait");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn skript_429_dann_kette() -> Vec<Value> {
    let mut skript = vec![
        json!({"status": 429, "retry_after": 31, "body": {"error": {"message": "slow down"}}}),
    ];
    skript.extend(skript_ausweichen(FLASH, KIMI));
    skript
}

#[test]
fn abbruch_waehrend_des_wartens_wirkt_sofort_und_endet_als_abbruch() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // Keine Testverkuerzung: der Supervisor wartet 31 s. Der Abbruch muss ihn davor wecken.
    let server = fake(&skript_429_dann_kette(), &w.pause);
    let mut b = ausweich_befehl(&w, &server, &ausweich_politik(|_| {}), &[], &[]);
    b.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let kind = b.spawn().unwrap();
    let kette = warte_auf_chain_wait(&w);
    let start = Instant::now();
    let c = cli(&w, &["chain", "cancel", &kette]);
    assert_eq!(c.status.code(), Some(0), "{}", text(&c));
    let o = warte_ausgabe(kind);
    assert!(
        start.elapsed() < Duration::from_secs(20),
        "der Abbruch wartete die Wartezeit ab: {:?}",
        start.elapsed()
    );
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let e = ereignisse(&w, &kette);
    let (status, _) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Killed);
    // Kein zweiter Planlauf: das Ende des gescheiterten Laufs bleibt der letzte Schritt.
    assert_eq!(
        schritte(&e),
        [(KettenSchritt::Plan, 1, KettenAusgang::Error)]
    );
    assert!(bereit(&e).is_none());
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

#[test]
fn absturz_waehrend_des_wartens_dann_recover_raeumt_sauber_auf() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let server = fake(&skript_429_dann_kette(), &w.pause);
    let mut b = ausweich_befehl(
        &w,
        &server,
        &ausweich_politik(|_| {}),
        &[],
        &[
            ("KALNOR_CHAIN_TEST_PAUSE", "plan.waiting"),
            ("KALNOR_CHAIN_TEST_PAUSE_DIR", w.pause.to_str().unwrap()),
        ],
    );
    b.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let mut kind = b.spawn().unwrap();
    warte_auf(&w, "plan.waiting");
    let kette = kalnor::kette::reservierung::lesen_fuer(&w.daten, &w.cwd)
        .unwrap()
        .expect("Reservierung fehlt")
        .chain_run_id;
    // Waehrend des Wartens zeigt der Status es an (JSON und Text).
    let s = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
    assert_eq!(s["waiting"]["step"], "plan", "{s}");
    assert_eq!(s["waiting"]["class"], "rate_limited");
    assert_eq!(s["waiting"]["backend"], "deepseek");
    assert!(
        text(&cli(&w, &["chain", "status", &kette])).contains("Waiting until"),
        "Statustext"
    );
    // Harter Kill, dann Recovery: die Kette wird nicht fortgesetzt.
    kind.kill().unwrap();
    let _ = kind.wait();
    assert!(
        !reservierung_frei(&w),
        "die Reservierung bleibt bis recover"
    );
    // Nach dem Tod des Supervisors wartet niemand mehr: kein „Wartet bis“, dafuer der Hinweis
    // auf `kalnor recover` (JSON und Text).
    let s = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
    assert_eq!(s["waiting"], Value::Null, "{s}");
    assert_eq!(s["supervisor_gone"], true, "{s}");
    let txt = text(&cli(&w, &["chain", "status", &kette]));
    assert!(!txt.contains("Waiting until"), "{txt}");
    assert!(txt.contains("kalnor recover"), "{txt}");
    let r = cli(&w, &["recover"]);
    assert_eq!(r.status.code(), Some(0), "{}", text(&r));
    assert!(text(&r).contains(&kette), "{}", text(&r));
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
    let e = ereignisse(&w, &kette);
    assert_eq!(ende_status(&e).0, LaufEndStatus::Orphaned);
    assert_eq!(hat(&e, "chain_wait"), 1);
    assert_eq!(
        schritte(&e),
        [(KettenSchritt::Plan, 1, KettenAusgang::Error)],
        "nicht fortgesetzt"
    );
    let s = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
    assert_eq!(s["waiting"], Value::Null, "{s}");
    assert_eq!(
        s["supervisor_gone"],
        Value::Null,
        "nach recover kein Hinweis: {s}"
    );
    assert_eq!(s["status"], "orphaned");
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
    // Danach ist der Ordner frei fuer eine neue Kette.
    let nochmal = cli(&w, &["recover"]);
    assert_eq!(nochmal.status.code(), Some(0), "{}", text(&nochmal));
    assert!(!text(&nochmal).contains(&kette), "{}", text(&nochmal));
}

// ---------- Ausfallpfad: Review-Nachbesserungen ----------

/// Skript einer Kette, deren Umsetzer zweimal scheitert (Schrittlauf 2 und 3) und im
/// Schrittlauf 4 gelingt: flash, dann kimi (Ausweichen), dann kimi noch einmal (Warten).
fn skript_zweiter_ausfall() -> Vec<Value> {
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), KIMI));
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), KIMI));
    skript.push(als(review_gut(), PRO));
    skript
}

#[test]
fn warten_nach_einem_ausweichen_behaelt_den_logischen_versuch_des_schritts() {
    if !umgebung_ok() {
        return;
    }
    // M1: Der Umsetzer weicht aus (`sidestep`, fuer den Router Versuch 2), scheitert dort mit
    // `rate_limited` und wartet; die Wiederholung ist wieder Versuch 1 des Schritts. Mit dem
    // Versuch 2 lehnte der Router sie ab (implement hat nur Versuch 1).
    let reset = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3;
    let quota = format!(
        r#"[{{"try":2,"class":"overloaded"}},{{"try":3,"class":"quota_window","resets_at":{reset}}}]"#
    );
    for (name, hook, klasse) in [
        (
            "rate_limited",
            r#"[{"try":2,"class":"overloaded"},{"try":3,"class":"rate_limited","retry_after_ms":10}]"#
                .to_owned(),
            "rate_limited",
        ),
        // Das zweite Ausweichen ist blockiert (flash gesperrt, kimi ist `vorher`): warten.
        ("quota_window", quota, "quota_window"),
    ] {
        let w = welt();
        let (o, kette, e, _s) = ausfall_lauf(
            &w,
            &skript_zweiter_ausfall(),
            &ausweich_politik(|_| {}),
            &[],
            &[
                ("KALNOR_CHAIN_TEST_FAILURE", &hook),
                ("KALNOR_CHAIN_TEST_WAIT_MS", "30"),
            ],
        );
        assert_eq!(o.status.code(), Some(0), "{name}: {}", text(&o));
        router_strom_pruefen(&e);
        let a = anlaesse(&e);
        assert_eq!(
            a.iter()
                .map(|x| (x.0.as_str(), x.1.as_str(), x.2.as_str()))
                .collect::<Vec<_>>(),
            [
                ("plan", "deepseek:deepseek-flash", "initial"),
                ("implement", "deepseek:deepseek-flash", "initial"),
                ("implement", "kimi:kimi-k3.1-pro", "sidestep"),
                ("implement", "kimi:kimi-k3.1-pro", "repeat"),
                ("review", "deepseek:deepseek-v4-pro", "initial"),
            ],
            "{name}"
        );
        assert_eq!(a[3].3.as_ref().map(|f| f.1.as_str()), Some(klasse), "{name}");
        assert_eq!(hat(&e, "chain_wait"), 1, "{name}");
        assert_eq!(hat(&e, "chain_step_reset"), 2, "{name}");
        assert!(bereit(&e).is_some(), "{name}");
        ledger(&w)
            .pruefe_lauf(&RunId::parse(&kette).unwrap())
            .unwrap();
    }
}

#[test]
fn grenzen_gelten_vor_dem_warten_max_steps_endet_ohne_chain_wait() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // N2: Der erste Planlauf scheitert mit `rate_limited`; `--max-steps 1` laesst keinen
    // weiteren Schrittlauf zu. Die Kette endet sofort mit `max_steps`, ohne zu warten und ohne
    // die Reservierung dafuer zu halten.
    let skript = vec![als(plan_antwort(&["src"]), FLASH)];
    let (o, kette, e, _s) = ausfall_lauf(
        &w,
        &skript,
        &ausweich_politik(|_| {}),
        &["--max-steps", "1"],
        &[(
            "KALNOR_CHAIN_TEST_FAILURE",
            r#"[{"try":1,"class":"rate_limited","retry_after_ms":10}]"#,
        )],
    );
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let (status, detail) = ende_status(&e);
    assert_eq!(status, LaufEndStatus::Timeout);
    assert!(detail.starts_with("max_steps"), "{detail}");
    assert_eq!(hat(&e, "chain_wait"), 0);
    assert_eq!(hat(&e, "chain_step_reset"), 0);
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}

#[test]
fn kurze_kettenzeit_wartet_nicht_sondern_weicht_aus() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // N6: `--timeout 330`: nach 120 s Wartezeit blieben knapp 210 s, weniger als die
    // Mindest-Restzeit (5 Minuten). Statt zu warten weicht die Kette sofort auf kimi aus.
    let mut skript = vec![
        als(plan_antwort(&["src"]), FLASH),
        als(plan_antwort(&["src"]), KIMI),
    ];
    // Die DeepSeek-Sperre gilt auch fuer die Umsetzung und das Review. Nach der
    // Umsetzung durch Kimi bleibt nur der simulierte Claude-Reviewer unabhaengig.
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), KIMI));
    let reviewer = abo_reviewer(&w);
    let (o, kette, e, _s) = ausfall_lauf(
        &w,
        &skript,
        &ausweich_politik(|_| {}),
        &["--timeout", "330"],
        &[
            (
                "KALNOR_CHAIN_TEST_FAILURE",
                r#"[{"try":1,"class":"rate_limited","retry_after_ms":120000}]"#,
            ),
            ("KALNOR_CLAUDE_BIN", reviewer.to_str().unwrap()),
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    router_strom_pruefen(&e);
    assert_eq!(hat(&e, "chain_wait"), 0);
    let a = anlaesse(&e);
    assert_eq!(
        a.iter()
            .map(|x| (x.0.as_str(), x.1.as_str(), x.2.as_str()))
            .collect::<Vec<_>>(),
        [
            ("plan", "deepseek:deepseek-flash", "initial"),
            ("plan", "kimi:kimi-k3.1-pro", "sidestep"),
            ("implement", "kimi:kimi-k3.1-pro", "initial"),
            ("review", "claude:claude-opus-5-5", "initial"),
        ]
    );
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
}

#[test]
fn ausweichen_vom_abo_auf_echtes_geld_braucht_ein_budget_und_ist_sichtbar() {
    if !umgebung_ok() {
        return;
    }
    // N3: Der Planer claude (Abo) scheitert mit `overloaded`; der einzige Ersatz auf der
    // Stufe ist deepseek-flash (api_metered).
    let politik = ausweich_politik(|p| {
        let e = |backend: &str, model: &str, rank: u32| {
            json!({"tier": 1, "backend": backend, "model": model, "effort": null,
                   "auto": true, "rank": rank})
        };
        let plan = json!({"start_tier": 1, "entries": [
            e("claude", "claude-opus-5-5", 1), e("deepseek", FLASH, 2)]});
        p["ladders"]["plan"] = json!({"small": plan.clone(), "large": plan});
    });
    let hook = r#"[{"try":1,"class":"overloaded"}]"#;
    let mut skript = vec![als(plan_antwort(&["src"]), FLASH)];
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), FLASH));
    skript.push(als(review_gut(), KIMI));
    // Ohne Budget: gesperrt, die Kette endet mit dem Grund.
    let w = welt();
    let server = fake(&skript, &w.pause);
    let mut b = ausweich_befehl(
        &w,
        &server,
        &politik,
        &[],
        &[("KALNOR_CHAIN_TEST_FAILURE", hook)],
    );
    b.env("KALNOR_CLAUDE_BIN", abo_reviewer(&w));
    let o = ausfuehren(b);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let e = ereignisse(&w, &run_id(&o));
    let (_, detail) = ende_status(&e);
    assert!(detail.contains("sidestep_requires_budget"), "{detail}");
    assert!(!anlaesse(&e).iter().any(|x| x.2 == "sidestep"));
    // Mit Budget: erlaubt, in der Fortschrittszeile und im Status als Wechsel der Kostenart.
    let w = welt();
    let server = fake(&skript, &w.pause);
    let mut b = ausweich_befehl(
        &w,
        &server,
        &politik,
        &["--budget-usd", "5"],
        &[("KALNOR_CHAIN_TEST_FAILURE", hook)],
    );
    b.env("KALNOR_CLAUDE_BIN", abo_reviewer(&w));
    let o = ausfuehren(b);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(
        text(&o).contains("fell back to deepseek:deepseek-flash"),
        "{}",
        text(&o)
    );
    let kette = run_id(&o);
    let s = json_aus(&cli(&w, &["chain", "status", &kette, "--json"]));
    let ausgewichen = s["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["after_failure"]["reason"] == "sidestep")
        .unwrap_or_else(|| panic!("{s}"));
    assert_eq!(
        ausgewichen["after_failure"]["cost_change"],
        json!({"from": "subscription", "to": "api"})
    );
    let txt = text(&cli(&w, &["chain", "status", &kette]));
    assert!(
        txt.contains("cost kind changed: subscription to API, real money"),
        "{txt}"
    );
}

#[test]
fn ignorierte_reste_eines_gescheiterten_umsetzers_werden_verworfen() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    // N4: Der Umsetzer hinterlaesst nur einen ignorierten Eintrag (node_modules). Die
    // Eintraege des Kandidaten sind unveraendert, der Rest zaehlt trotzdem als Aenderung:
    // die Arbeitskopie wird verworfen und das Ereignis nennt die Datei.
    let mut skript = vec![als(plan_antwort(&["src", "node_modules"]), FLASH)];
    skript.extend(alle_als(schreiben("node_modules/x.js", "x\n"), FLASH));
    skript.extend(alle_als(schreiben("src/neu.rs", "fn neu() {}\n"), KIMI));
    skript.push(als(review_gut(), PRO));
    let (o, kette, e, _s) = ausfall_lauf(
        &w,
        &skript,
        &ausweich_politik(|_| {}),
        &[],
        &[(
            "KALNOR_CHAIN_TEST_FAILURE",
            r#"[{"try":2,"class":"overloaded"}]"#,
        )],
    );
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let reset = e
        .iter()
        .find_map(|x| match &x.payload {
            Payload::ChainStepReset(r) => Some(r.files),
            _ => None,
        })
        .expect("chain_step_reset fehlt");
    assert!(reset >= 1, "{reset}");
    ledger(&w)
        .pruefe_lauf(&RunId::parse(&kette).unwrap())
        .unwrap();
}

/// Belegt die Ursache des frueheren Fehlers von `abbruch_waehrend_eines_schritts_...` unter
/// Last: `chain_step_started` steht vor dem Start des Kindes, und der Schrittlauf hat erst mit
/// `run_started` des Kindes einen Ledger-Eintrag. Dazwischen (bei langsamem Start unter Last
/// beliebig lang) liefert `zustand` `LaufFehlt`. Der Pausenhaken haelt die Kette genau dort an.
#[test]
fn schrittlauf_hat_zwischen_chain_step_started_und_kindstart_keinen_ledger_eintrag() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let server = fake(&[text_antwort("unnoetig")], &w.pause);
    let kind = chain_pausiert(&w, &server, "plan.before_start", &[], "Lege src/neu.rs an.");
    warte_auf(&w, "plan.before_start");
    let kette = kalnor::kette::reservierung::lesen_fuer(&w.daten, &w.cwd)
        .unwrap()
        .expect("Reservierung fehlt")
        .chain_run_id;
    let schritt = ereignisse(&w, &kette)
        .iter()
        .find_map(|x| match &x.payload {
            Payload::ChainStepStarted(s) => s.step_run_id.clone(),
            _ => None,
        })
        .expect("chain_step_started fehlt");
    let fehler = ledger(&w)
        .zustand(&RunId::parse(&schritt).unwrap())
        .expect_err("der Schrittlauf ist noch nicht gestartet");
    assert!(
        matches!(fehler, kalnor_ledger::ZustandsFehler::LaufFehlt { .. }),
        "{fehler}"
    );
    // Abbruch in diesem Fenster: die Kette endet als Abbruch, ohne Reste.
    // `chain cancel` schreibt die Marke und wartet dann auf das Ende der Kette: im Hintergrund
    // starten, auf die Marke warten (Ereignis), dann den Supervisor freigeben.
    let mut cancel = gemeinsam::kalnor_befehl();
    cancel
        .env("KALNOR_DATA", &w.daten)
        .env("XDG_CACHE_HOME", &w.cache)
        .args(["chain", "cancel", &kette])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let cancel = cancel.spawn().unwrap();
    let marke = w.daten.join("chains").join(&kette).join("cancel_requested");
    let ende = Instant::now() + Duration::from_secs(30);
    while !marke.exists() {
        assert!(Instant::now() < ende, "keine Abbruchmarke");
        std::thread::sleep(Duration::from_millis(20));
    }
    weiter(&w, "plan.before_start");
    let c = warte_ausgabe(cancel);
    assert_eq!(c.status.code(), Some(0), "{}", text(&c));
    let o = warte_ausgabe(kind);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert_eq!(
        ende_status(&ereignisse(&w, &kette)).0,
        LaufEndStatus::Killed
    );
    assert!(reservierung_frei(&w) && keine_pid_reste(&w));
}
