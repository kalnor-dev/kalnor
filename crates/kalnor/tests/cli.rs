#![cfg(target_os = "linux")]

//! Integrationstests fuer das kalnor-Binary mit Fake-claude.
//!
//! Diese Tests laufen ausserhalb der Codex-Sandbox (Kindprozesse, cgroups);
//! in der Sandbox werden sie nur kompiliert (`cargo test --no-run`).

mod gemeinsam;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protocol::ereignis::{LaufBeendet, LaufEndStatus};
use kalnor_protocol::{Ereignis, Payload, RunId};
use kalnor_runner::{PidDatei, ProzessStat, pruefe_abo_policy};
use rustix::process::{Pid, Signal, kill_process};

const FRIST: Duration = Duration::from_secs(30);

fn fakeclaude_bin() -> PathBuf {
    gemeinsam::hilfsbinary("fakeclaude")
}

fn stream_pfad(name: &str) -> String {
    std::fs::canonicalize(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdaten/claude")
            .join(name),
    )
    .expect("Testdaten")
    .to_string_lossy()
    .into_owned()
}

fn neues_verzeichnis() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let daten = verzeichnis.path().join("daten");
    let cwd = verzeichnis.path().join("cwd");
    fs::create_dir_all(&cwd).expect("cwd anlegen");
    (verzeichnis, daten, cwd)
}

fn kalnor_befehl(daten: &Path) -> Command {
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .env("KALNOR_DATA", daten)
        .env("KALNOR_CLAUDE_BIN", fakeclaude_bin())
        .env(
            "KALNOR_HULL_RO",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdaten"),
        );
    befehl
}

fn fahre_run(daten: &Path, cwd: &Path, prompt: &str) -> std::process::Output {
    kalnor_befehl(daten)
        .arg("run")
        .arg("--cwd")
        .arg(cwd)
        .arg("--")
        .arg(prompt)
        .output()
        .expect("kalnor run starten")
}

fn starte_run(daten: &Path, cwd: &Path, prompt: &str, env: &[(&str, &str)]) -> Child {
    let mut befehl = kalnor_befehl(daten);
    befehl
        .arg("run")
        .arg("--cwd")
        .arg(cwd)
        .arg("--")
        .arg(prompt)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, wert) in env {
        befehl.env(name, wert);
    }
    befehl.spawn().expect("kalnor run starten")
}

fn run_id_aus_stderr(stderr: &str) -> String {
    stderr
        .lines()
        .find_map(|zeile| zeile.strip_prefix("run: "))
        .map(str::trim)
        .map(str::to_owned)
        .expect("run: Zeile fehlt in stderr")
}

fn ledger(daten: &Path) -> SqliteLedger {
    SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("Ledger oeffnen")
}

fn prozess_lebt(pid: u32, startzeit: u64) -> bool {
    match ProzessStat::lesen(pid) {
        Ok(stat) => stat.zustand != b'Z' && stat.startzeit == startzeit,
        Err(_) => false,
    }
}

struct LaufInfo {
    run_id: String,
    pid: PidDatei,
}

fn warte_auf_lauf(daten: &Path, frist: Duration) -> LaufInfo {
    let ende = Instant::now() + frist;
    let pid_dir = daten.join("pid");
    loop {
        if let Ok(eintraege) = fs::read_dir(&pid_dir) {
            for eintrag in eintraege.flatten() {
                let name = eintrag.file_name().to_string_lossy().into_owned();
                if name.starts_with("run_") {
                    let pfad = pid_dir.join(&name);
                    if let Ok(pid) = PidDatei::lesen(&pfad)
                        && pid.kind_pid != 0
                    {
                        return LaufInfo { run_id: name, pid };
                    }
                }
            }
        }
        assert!(Instant::now() < ende, "Lauf erschien nicht rechtzeitig");
        thread::sleep(Duration::from_millis(50));
    }
}

fn warte_und_stderr(mut kind: Child, frist: Duration) -> (ExitStatus, String) {
    let ende = Instant::now() + frist;
    let status = loop {
        if let Some(status) = kind.try_wait().expect("try_wait") {
            break status;
        }
        assert!(
            Instant::now() < ende,
            "Kindprozess endete nicht rechtzeitig"
        );
        thread::sleep(Duration::from_millis(20));
    };
    let mut stderr = String::new();
    if let Some(mut ausgabe) = kind.stderr.take() {
        let _ = ausgabe.read_to_string(&mut stderr);
    }
    (status, stderr)
}

fn run_finished_status(ereignisse: &[Ereignis]) -> LaufEndStatus {
    ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunFinished(beendet) => Some(beendet.status),
            _ => None,
        })
        .expect("run_finished fehlt")
}

fn anzahl_run_finished_status(ereignisse: &[Ereignis], gesucht: LaufEndStatus) -> usize {
    ereignisse
        .iter()
        .filter(|ereignis| {
            matches!(
                &ereignis.payload,
                Payload::RunFinished(LaufBeendet { status, .. }) if *status == gesucht
            )
        })
        .count()
}

fn assert_event_reihenfolge(ereignisse: &[Ereignis]) {
    assert!(matches!(
        ereignisse.first().map(|e| &e.payload),
        Some(Payload::RoutingDecision(_))
    ));
    assert!(matches!(
        ereignisse.get(1).map(|e| &e.payload),
        Some(Payload::TaskSubmitted(_))
    ));
    assert!(matches!(
        ereignisse.get(2).map(|e| &e.payload),
        Some(Payload::RunStarted(_))
    ));
    assert!(
        ereignisse
            .iter()
            .any(|ereignis| matches!(&ereignis.payload, Payload::Usage(_)))
    );
    assert!(matches!(
        ereignisse.last().map(|e| &e.payload),
        Some(Payload::RunFinished(_))
    ));
    let usage_index = ereignisse
        .iter()
        .position(|ereignis| matches!(&ereignis.payload, Payload::Usage(_)))
        .expect("usage fehlt");
    assert!(
        usage_index + 1 < ereignisse.len(),
        "usage muss vor run_finished liegen"
    );
}

#[test]
fn run_ende_zu_ende_mit_fake() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let prompt = stream_pfad("claude-partial.jsonl");
    let ausgang = fahre_run(&daten, &cwd, &prompt);
    assert!(
        ausgang.status.success(),
        "run Exitcode {}, stderr: {}",
        ausgang.status,
        String::from_utf8_lossy(&ausgang.stderr)
    );
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    let stdout = String::from_utf8_lossy(&ausgang.stdout).into_owned();
    let run_id = run_id_aus_stderr(&stderr);
    assert!(stderr.contains("status: succeeded"), "stderr: {stderr}");
    assert_eq!(stdout.trim(), "bereit");

    let speicher = ledger(&daten);
    let run_id = RunId::parse(&run_id).expect("RunId parsen");
    assert_eq!(
        speicher.zustand(&run_id).expect("Zustand").zustand,
        "succeeded"
    );
    let ereignisse = speicher.ereignisse(&run_id).expect("Ereignisse");
    assert_event_reihenfolge(&ereignisse);

    let bericht = kalnor_befehl(&daten)
        .arg("report")
        .arg("--run")
        .arg(run_id.as_str())
        .arg("--json")
        .output()
        .expect("report");
    assert!(
        bericht.status.success(),
        "report Exitcode {}",
        bericht.status
    );
    let bericht: serde_json::Value = serde_json::from_slice(&bericht.stdout).expect("report JSON");
    assert_eq!(bericht["request_count"], 1);
    assert_eq!(bericht["tokens"]["input_uncached"]["known"], 2);
    assert_eq!(bericht["tokens"]["cache_read"]["known"], 649);
    assert_eq!(bericht["tokens"]["cache_write"]["known"], 3012);
    assert_eq!(bericht["tokens"]["output"]["known"], 5);
    assert_eq!(bericht["tokens"]["reasoning"]["known"], 0);
    assert_eq!(bericht["reported_run_cost"]["known"], 612);
    assert_eq!(bericht["reported_run_cost"]["unknown"], 0);
}

#[test]
fn task_submitted_steht_nach_routing_und_traegt_den_prompt_woertlich() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let prompt = "Erste Zeile\nzweite \"Zeile\" \u{00e4}\u{00f6}\u{00fc} \u{1f600}";
    let ausgang = fahre_run(&daten, &cwd, prompt);
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    let run_id = run_id_aus_stderr(&stderr);

    let speicher = ledger(&daten);
    let run_id = RunId::parse(&run_id).expect("RunId parsen");
    let ereignisse = speicher.ereignisse(&run_id).expect("Ereignisse");
    assert!(matches!(
        &ereignisse[0].payload,
        Payload::RoutingDecision(_)
    ));
    let prompt_im_ledger = match &ereignisse[1].payload {
        Payload::TaskSubmitted(aufgabe) => &aufgabe.prompt,
        andere => panic!("zweites Ereignis muss task_submitted sein, nicht {andere:?}"),
    };
    assert_eq!(prompt_im_ledger, &prompt);
}

#[test]
fn kill_waehrend_lauf_beendet_cancelled_ohne_reste() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let kind = starte_run(&daten, &cwd, "haengt", &[]);
    let lauf = warte_auf_lauf(&daten, FRIST);
    let cgroup = lauf.pid.cgroup_pfad.clone();
    let kind_pid = lauf.pid.kind_pid;
    let kind_startzeit = lauf.pid.kind_startzeit;

    let kill = kalnor_befehl(&daten)
        .arg("kill")
        .arg(&lauf.run_id)
        .output()
        .expect("kill");
    assert!(
        kill.status.success(),
        "kill stderr: {}",
        String::from_utf8_lossy(&kill.stderr)
    );

    let (status, stderr) = warte_und_stderr(kind, Duration::from_secs(30));
    assert_eq!(status.code(), Some(1));
    let run_id = RunId::parse(&lauf.run_id).expect("RunId");
    if !stderr.contains("status: cancelled") {
        let ereignisse = ledger(&daten).ereignisse(&run_id).unwrap_or_default();
        panic!("stderr: {stderr}\nEreignisse: {ereignisse:#?}");
    }

    assert!(!cgroup.exists(), "cgroup blieb bestehen");
    assert!(
        !prozess_lebt(kind_pid, kind_startzeit),
        "Kindprozess lebt noch"
    );
    let speicher = ledger(&daten);
    assert_eq!(
        speicher.zustand(&run_id).expect("Zustand").zustand,
        "cancelled"
    );
}

/// Regression: Der Abbruch faellt genau zwischen das Lesen des Beendigungsgrunds
/// und die Pruefung der Kindwurzel (Testhaken haelt die Laufschleife dort an, bis
/// der Waechter den Abbruch gesetzt und die Wurzel per SIGTERM beendet hat).
/// Frueher wurde das als `crashed` und damit `failed` gewertet.
#[test]
fn kill_im_fenster_vor_wurzelpruefung_bleibt_cancelled() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let kind = starte_run(
        &daten,
        &cwd,
        "haengt",
        &[("KALNOR_TEST_SUPERVISOR_ABBRUCH_FENSTER", "1")],
    );
    let lauf = warte_auf_lauf(&daten, FRIST);

    let kill = kalnor_befehl(&daten)
        .arg("kill")
        .arg(&lauf.run_id)
        .output()
        .expect("kill");
    assert!(
        kill.status.success(),
        "kill stderr: {}",
        String::from_utf8_lossy(&kill.stderr)
    );

    let (status, stderr) = warte_und_stderr(kind, Duration::from_secs(60));
    assert_eq!(status.code(), Some(1));
    let run_id = RunId::parse(&lauf.run_id).expect("RunId");
    let ereignisse = ledger(&daten).ereignisse(&run_id).expect("Ereignisse");
    assert!(
        stderr.contains("status: cancelled"),
        "stderr: {stderr}\nEreignisse: {ereignisse:#?}"
    );
    assert_eq!(run_finished_status(&ereignisse), LaufEndStatus::Killed);
}

/// Gegenstueck: Das Kind endet von selbst mit Fehler, der Abbruch trifft erst ein,
/// nachdem die Laufschleife das Wurzelende beobachtet hat (Testhaken haelt sie bis
/// dahin an). Der Lauf bleibt `failed`, ein spaeter Kill macht ihn nicht `cancelled`.
#[test]
fn kill_nach_wurzelende_bleibt_failed() {
    let (verzeichnis, daten, cwd) = neues_verzeichnis();
    let haken = verzeichnis.path().to_string_lossy().into_owned();
    let kind = starte_run(
        &daten,
        &cwd,
        "exit:3",
        &[("KALNOR_TEST_SUPERVISOR_NACH_WURZELENDE", haken.as_str())],
    );
    let lauf = warte_auf_lauf(&daten, FRIST);
    let erreicht = verzeichnis.path().join("nach_wurzelende.reached");
    let ende = Instant::now() + FRIST;
    while !erreicht.exists() {
        assert!(
            Instant::now() < ende,
            "Testhaken nach Wurzelende nicht erreicht"
        );
        thread::sleep(Duration::from_millis(20));
    }

    let kill = kalnor_befehl(&daten)
        .arg("kill")
        .arg(&lauf.run_id)
        .output()
        .expect("kill");
    assert!(
        kill.status.success(),
        "kill stderr: {}",
        String::from_utf8_lossy(&kill.stderr)
    );

    let (status, stderr) = warte_und_stderr(kind, Duration::from_secs(60));
    assert_eq!(status.code(), Some(1));
    let run_id = RunId::parse(&lauf.run_id).expect("RunId");
    let ereignisse = ledger(&daten).ereignisse(&run_id).expect("Ereignisse");
    assert!(
        stderr.contains("status: failed"),
        "stderr: {stderr}\nEreignisse: {ereignisse:#?}"
    );
    assert_eq!(run_finished_status(&ereignisse), LaufEndStatus::Error);
}

#[test]
fn kill9_dann_recover_und_resolve() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let mut kind = starte_run(&daten, &cwd, "haengt", &[]);
    let lauf = warte_auf_lauf(&daten, FRIST);
    let kind_pid = lauf.pid.kind_pid;
    let kind_startzeit = lauf.pid.kind_startzeit;
    let run_id = RunId::parse(&lauf.run_id).expect("RunId");

    kind.kill().expect("SIGKILL an kalnor");
    let (status, _stderr) = warte_und_stderr(kind, Duration::from_secs(30));
    assert!(!status.success());

    // Die Huelle (bwrap --die-with-parent) endet mit kalnor; ob der Fake noch lebt, ist offen.
    // `recover` raeumt in beiden Faellen auf.
    let erste = kalnor_befehl(&daten)
        .arg("recover")
        .arg("--wait")
        .output()
        .expect("recover");
    assert!(
        erste.status.success(),
        "recover stderr: {}",
        String::from_utf8_lossy(&erste.stderr)
    );

    let speicher = ledger(&daten);
    assert_eq!(
        speicher.zustand(&run_id).expect("Zustand").zustand,
        "unknown"
    );
    let ereignisse = speicher.ereignisse(&run_id).expect("Ereignisse");
    assert_eq!(
        anzahl_run_finished_status(&ereignisse, LaufEndStatus::Orphaned),
        1
    );
    assert!(
        !prozess_lebt(kind_pid, kind_startzeit),
        "Fake lebt nach recover noch"
    );

    let zweite = kalnor_befehl(&daten)
        .arg("recover")
        .arg("--wait")
        .output()
        .expect("recover 2");
    assert!(zweite.status.success());
    assert_eq!(
        speicher.zustand(&run_id).expect("Zustand").zustand,
        "unknown"
    );
    let ereignisse_zwei = speicher.ereignisse(&run_id).expect("Ereignisse 2");
    assert_eq!(
        anzahl_run_finished_status(&ereignisse_zwei, LaufEndStatus::Orphaned),
        1
    );

    let resolve = kalnor_befehl(&daten)
        .arg("resolve")
        .arg(&lauf.run_id)
        .arg("tombstoned")
        .arg("--reason")
        .arg("test")
        .output()
        .expect("resolve");
    assert!(
        resolve.status.success(),
        "resolve stderr: {}",
        String::from_utf8_lossy(&resolve.stderr)
    );
    assert_eq!(
        speicher.zustand(&run_id).expect("Zustand").zustand,
        "tombstoned"
    );
}

#[test]
fn recover_bei_verschwundener_cgroup_setzt_orphaned() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let mut kind = starte_run(&daten, &cwd, "haengt", &[]);
    let lauf = warte_auf_lauf(&daten, FRIST);
    let run_id = RunId::parse(&lauf.run_id).expect("RunId");
    let kind_pid = lauf.pid.kind_pid;
    let cgroup = lauf.pid.cgroup_pfad.clone();

    kill_process(
        Pid::from_raw(kind_pid as i32).expect("Kind-PID"),
        Signal::KILL,
    )
    .expect("Kind beenden");
    kind.kill().expect("SIGKILL an kalnor");
    let (status, _stderr) = warte_und_stderr(kind, Duration::from_secs(30));
    assert!(!status.success());

    // Alles in der Lauf-cgroup beenden (auch den Inhalt der bwrap-Huelle,
    // der sonst erst ueber PDEATHSIG asynchron stirbt), dann entfernen.
    let _ = std::fs::write(cgroup.join("cgroup.kill"), "1");
    let frist = Instant::now() + Duration::from_secs(30);
    loop {
        let _ = std::fs::remove_dir(&cgroup);
        if !cgroup.exists() {
            break;
        }
        assert!(Instant::now() < frist, "cgroup blieb unentfernbar");
        thread::sleep(Duration::from_millis(50));
    }

    let erste = kalnor_befehl(&daten)
        .arg("recover")
        .output()
        .expect("recover");
    assert!(
        erste.status.success(),
        "recover stderr: {}",
        String::from_utf8_lossy(&erste.stderr)
    );

    let speicher = ledger(&daten);
    assert_eq!(
        speicher.zustand(&run_id).expect("Zustand").zustand,
        "unknown"
    );
    let ereignisse = speicher.ereignisse(&run_id).expect("Ereignisse");
    assert_eq!(
        anzahl_run_finished_status(&ereignisse, LaufEndStatus::Orphaned),
        1
    );
    assert!(
        !daten.join("pid").join(run_id.as_str()).exists(),
        "PID-Datei blieb nach dem Ledger-Schritt bestehen"
    );
}

#[test]
fn kill9_mitten_im_lauf_sichert_ereignisse_und_recover() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let prompt = format!("langsam:300:{}", stream_pfad("claude-partial.jsonl"));
    let mut kind = starte_run(&daten, &cwd, &prompt, &[]);
    let lauf = warte_auf_lauf(&daten, FRIST);
    let run_id = RunId::parse(&lauf.run_id).expect("RunId");

    let speicher = ledger(&daten);
    let frist = Instant::now() + Duration::from_secs(10);
    let mut gesehen_started = false;
    let mut gesehen_usage = false;
    while Instant::now() < frist {
        let ereignisse = speicher.ereignisse(&run_id).unwrap_or_default();
        gesehen_started |= ereignisse
            .iter()
            .any(|ereignis| matches!(&ereignis.payload, Payload::RunStarted(_)));
        gesehen_usage |= ereignisse
            .iter()
            .any(|ereignis| matches!(&ereignis.payload, Payload::Usage(_)));
        if gesehen_started && gesehen_usage {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        gesehen_started,
        "run_started wurde nicht waehrend des Laufs sichtbar"
    );
    assert!(
        gesehen_usage,
        "erste Ereignisse wurden nicht waehrend des Laufs sichtbar"
    );

    kind.kill().expect("SIGKILL an kalnor");
    let (status, _stderr) = warte_und_stderr(kind, Duration::from_secs(30));
    assert!(!status.success());

    let erste = kalnor_befehl(&daten)
        .arg("recover")
        .arg("--wait")
        .output()
        .expect("recover");
    assert!(
        erste.status.success(),
        "recover stderr: {}",
        String::from_utf8_lossy(&erste.stderr)
    );

    let speicher = ledger(&daten);
    assert_eq!(
        speicher.zustand(&run_id).expect("Zustand").zustand,
        "unknown"
    );
    let ereignisse = speicher.ereignisse(&run_id).expect("Ereignisse");
    assert_eq!(
        anzahl_run_finished_status(&ereignisse, LaufEndStatus::Orphaned),
        1
    );
    assert!(
        ereignisse
            .iter()
            .any(|ereignis| matches!(&ereignis.payload, Payload::RunStarted(_))),
        "gemappte Ereignisse fehlen nach kill -9"
    );
    assert!(
        ereignisse
            .iter()
            .any(|ereignis| matches!(&ereignis.payload, Payload::Usage(_))),
        "gemappte usage-Ereignisse fehlen nach kill -9"
    );
    speicher.pruefe_lauf(&run_id).expect("Kette intakt");
}

#[test]
fn timeout_ergibt_failed_mit_grund_timeout() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let ausgang = kalnor_befehl(&daten)
        .arg("run")
        .arg("--cwd")
        .arg(&cwd)
        .arg("--timeout")
        .arg("2")
        .arg("--")
        .arg("haengt")
        .output()
        .expect("run");
    assert_eq!(ausgang.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert!(stderr.contains("status: failed"), "stderr: {stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let speicher = ledger(&daten);
    let run_id = RunId::parse(&run_id).expect("RunId");
    assert_eq!(
        speicher.zustand(&run_id).expect("Zustand").zustand,
        "failed"
    );
    let ereignisse = speicher.ereignisse(&run_id).expect("Ereignisse");
    assert_eq!(run_finished_status(&ereignisse), LaufEndStatus::Timeout);
}

#[test]
fn policy_haelt_anthropic_api_key_fern_und_verbietet_flags() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let prompt = "env:ANTHROPIC_API_KEY,CLAUDECODE,CLAUDE_CODE_DISABLE_AUTO_MEMORY";

    let ausgang = {
        let mut befehl = kalnor_befehl(&daten);
        befehl
            .arg("run")
            .arg("--cwd")
            .arg(&cwd)
            .arg("--")
            .arg(prompt)
            .env("ANTHROPIC_API_KEY", "geheim")
            .env("CLAUDECODE", "1");
        befehl.output().expect("run")
    };
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert!(
        !stderr.contains("AboPolicy"),
        "Policy meldete falschen Verstoss: {stderr}"
    );
    let run_id = run_id_aus_stderr(&stderr);
    let run_id = RunId::parse(&run_id).expect("RunId");
    let speicher = ledger(&daten);
    let ereignisse = speicher.ereignisse(&run_id).expect("Ereignisse");
    let rohzeilen: Vec<String> = ereignisse
        .iter()
        .filter_map(|ereignis| match &ereignis.payload {
            Payload::Unknown(unbekannt) => Some(unbekannt.raw_line.clone()),
            _ => None,
        })
        .collect();
    assert!(
        rohzeilen
            .iter()
            .any(|zeile| zeile == "ANTHROPIC_API_KEY=<unset>"),
        "Kind sieht ANTHROPIC_API_KEY: {rohzeilen:?}"
    );
    assert!(
        rohzeilen.iter().any(|zeile| zeile == "CLAUDECODE=<unset>"),
        "Kind sieht CLAUDECODE: {rohzeilen:?}"
    );
    assert!(
        rohzeilen
            .iter()
            .any(|zeile| zeile == "CLAUDE_CODE_DISABLE_AUTO_MEMORY=1"),
        "Kind sieht CLAUDE_CODE_DISABLE_AUTO_MEMORY nicht: {rohzeilen:?}"
    );

    let umgebung = BTreeMap::from([("CLAUDE_CODE_DISABLE_AUTO_MEMORY".to_owned(), "1".to_owned())]);
    let verstoesse = pruefe_abo_policy(
        &[OsString::from("--dangerously-skip-permissions")],
        &umgebung,
    );
    assert!(
        verstoesse
            .iter()
            .any(|verstoss| verstoss == "dangerously_skip_permissions"),
        "Policy uebersah das verbotene Flag: {verstoesse:?}"
    );
}

/// Fehlermeldungen auf stderr geben Fremdtext (hier das Argument) nie roh aus:
/// weder ueber den Clap-Pfad noch ueber den Fehlerpfad.
#[test]
fn fehlermeldungen_enthalten_keine_steuerzeichen() {
    let (_verzeichnis, daten, _cwd) = neues_verzeichnis();
    let boese = "x\u{1b}]52;c;ZXZpbA==\u{7}\u{9b}31m\u{202e}y\u{1b}[2J";
    for argumente in [
        vec![boese.to_owned()],
        vec!["status".to_owned(), boese.to_owned()],
    ] {
        let ausgang = kalnor_befehl(&daten).args(&argumente).output().unwrap();
        assert!(!ausgang.status.success(), "{argumente:?}");
        let stderr = String::from_utf8(ausgang.stderr).unwrap();
        assert!(!stderr.trim().is_empty(), "{argumente:?}");
        assert!(
            !stderr
                .chars()
                .any(|c| c != '\n' && (c.is_control() || c == '\u{202e}')),
            "{argumente:?}: {stderr:?}"
        );
    }
}

#[test]
fn selbsttest_ohne_live_besteht_und_schreibt_protokoll() {
    let (_verzeichnis, daten, _cwd) = neues_verzeichnis();
    let ausgang = kalnor_befehl(&daten)
        .arg("selftest")
        .arg("--offline")
        .output()
        .expect("selftest");
    let stdout = String::from_utf8_lossy(&ausgang.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&ausgang.stderr).into_owned();
    assert!(
        ausgang.status.success(),
        "selbsttest Exitcode {}, stderr: {stderr}",
        ausgang.status
    );
    assert!(
        stdout.contains("Abnahme 1a: bestanden"),
        "Gesamtzeile fehlt oder lautet nicht bestanden: {stdout}"
    );
    assert!(
        stdout.contains("Protokoll:"),
        "Protokoll-Pfad fehlt in der Ausgabe: {stdout}"
    );

    let protokoll_zeile = stdout
        .lines()
        .find(|zeile| zeile.starts_with("Protokoll:"))
        .expect("Protokoll-Zeile");
    let pfad = protokoll_zeile
        .strip_prefix("Protokoll:")
        .map(str::trim)
        .expect("Protokoll-Pfad");
    let inhalt = fs::read_to_string(pfad).expect("Protokoll lesen");
    assert!(inhalt.contains("# Selbsttest Abnahme 1a"));
    assert!(inhalt.contains("Abnahme 1a: bestanden"));
    assert!(inhalt.contains("Schritt A"));
    assert!(inhalt.contains("Schritt B"));
}

/// Der Protokollpfad (`--log`) ist Fremdtext: kein Steuerzeichen, keine vorgetaeuschte Zeile.
#[test]
fn selbsttest_filtert_den_protokollpfad() {
    let (verzeichnis, daten, _cwd) = neues_verzeichnis();
    let datei = verzeichnis
        .path()
        .join("p\u{1b}[2J\u{1b}]52;c;ZXZpbA==\u{7}\u{202e}.md\nProtokoll: erfunden.md");
    let ausgang = kalnor_befehl(&daten)
        .args(["selftest", "--offline", "--log"])
        .arg(&datei)
        .output()
        .expect("selftest");
    assert!(ausgang.status.success(), "{:?}", ausgang.stderr);
    let stdout = String::from_utf8_lossy(&ausgang.stdout).into_owned();
    assert!(
        !stdout
            .chars()
            .any(|c| c != '\n' && (c.is_control() || c == '\u{202e}')),
        "{stdout:?}"
    );
    let zeilen: Vec<&str> = stdout
        .lines()
        .filter(|z| z.starts_with("Protokoll:"))
        .collect();
    assert_eq!(zeilen.len(), 1, "vorgetaeuschte Zeile: {stdout:?}");
    assert!(
        zeilen[0].contains("\\nProtokoll: erfunden.md"),
        "{stdout:?}"
    );
}

#[test]
fn selbsttest_testhaken_scheitert_mit_exit_1() {
    let (_verzeichnis, daten, _cwd) = neues_verzeichnis();
    let ausgang = {
        let mut befehl = kalnor_befehl(&daten);
        befehl
            .arg("selftest")
            .arg("--offline")
            .env("KALNOR_SELFTEST_ERROR", "1");
        befehl.output().expect("selftest")
    };
    let stdout = String::from_utf8_lossy(&ausgang.stdout).into_owned();
    assert_eq!(
        ausgang.status.code(),
        Some(1),
        "Testhaken muss Exit 1 ergeben, stdout: {stdout}"
    );
    assert!(
        stdout.contains("nicht bestanden"),
        "Gesamtzeile muss 'nicht bestanden' enthalten: {stdout}"
    );
}

#[test]
fn run_schliesst_ab_auch_wenn_stdout_und_stderr_geschlossen_werden() {
    // Szenario: Der Eltern-Prozess (z. B. kalnor web) endet waehrend des
    // Laufs und schliesst seine Pipes. Der Lauf darf nicht an einer
    // Statusausgabe panicken, sondern muss regulaer im Ledger abschliessen.
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let prompt = format!("langsam:30:{}", stream_pfad("claude-partial.jsonl"));
    let mut kind = starte_run(&daten, &cwd, &prompt, &[]);
    let stderr = kind.stderr.take().expect("stderr");
    let mut leser = std::io::BufReader::new(stderr);
    // Vorangehende Hinweise (z. B. zur Vertraulichkeit) ueberspringen.
    let run_id = loop {
        let mut zeile = String::new();
        let gelesen = std::io::BufRead::read_line(&mut leser, &mut zeile).expect("Zeile");
        assert!(gelesen > 0, "keine run:-Zeile in stderr");
        if let Some(id) = zeile.trim().strip_prefix("run: ") {
            break id.to_owned();
        }
    };
    // Beide Leser schliessen, bevor der Lauf endet.
    drop(leser);
    drop(kind.stdout.take());

    let ende = Instant::now() + FRIST;
    let status = loop {
        if let Some(status) = kind.try_wait().expect("try_wait") {
            break status;
        }
        assert!(Instant::now() < ende, "kalnor run endete nicht");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        status.code().is_some(),
        "kalnor run endete per Signal statt mit Exitcode: {status}"
    );
    assert_ne!(
        status.code(),
        Some(101),
        "kalnor run ist in eine Panik gelaufen"
    );

    let speicher = ledger(&daten);
    let run_id = RunId::parse(&run_id).expect("RunId");
    speicher.pruefe_lauf(&run_id).expect("Kette intakt");
    assert_eq!(
        speicher.zustand(&run_id).expect("Zustand").zustand,
        "succeeded"
    );
}

#[test]
fn read_und_none_lehnen_schreibende_mcp_werkzeuge_ab() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    for backend in ["claude", "codex", "deepseek"] {
        for stufe in ["none", "read"] {
            let ausgang = kalnor_befehl(&daten)
                .args(["run", "--backend", backend, "--access", stufe])
                .args([
                    "--mcp",
                    "x",
                    "--mcp-write",
                    "x",
                    "--approval-external",
                    "--cwd",
                ])
                .arg(&cwd)
                .args(["--", "hallo"])
                .output()
                .expect("run");
            assert_eq!(ausgang.status.code(), Some(2), "{backend} {stufe}");
            let text = String::from_utf8_lossy(&ausgang.stderr);
            assert!(
                text.contains("Schreibobergrenze") || text.contains("keine Werkzeuge"),
                "{backend} {stufe}: {text}"
            );
        }
    }
    // Nichts angelegt: kein Lauf im Ledger.
    assert!(!daten.join("worktrees").exists());
}

// ---------- Verbrauchsarchiv ----------

type ArchivZeile<'a> = (&'a str, &'a str, &'a str, [u64; 4], u64);

fn archiv_datei(maschine: &str, host: &str, zeilen: &[ArchivZeile]) -> String {
    let zeilen: Vec<String> = zeilen
        .iter()
        .map(|(ts, agent, modell, w, n)| {
            format!(
                r#"["{ts}","{agent}","/home/GEHEIM-PFAD","{modell}","GEHEIMER-BRANCH","",0,{},{},{},{},0,{n},1]"#,
                w[0], w[1], w[2], w[3]
            )
        })
        .collect();
    format!(
        r#"{{"format_version":2,"maschine":"{maschine}","host":"{host}","profil":"p","erzeugt":"2026-11-12T00:00:00Z","granularitaet":"minute","hinweis":"",
        "spalten":["ts","agent","project","model","branch","effort","sidechain","input","output","cache_read","cache_write","cache_write_1h","messages","duration_minutes"],
        "zeilen":[{}]}}"#,
        zeilen.join(",")
    )
}

fn usage_befehl(daten: &Path, home: &Path) -> Command {
    let mut befehl = kalnor_befehl(daten);
    befehl
        .env("HOME", home)
        .env(
            "KALNOR_CONFIG",
            std::path::Path::new(home).join(".config/kalnor"),
        )
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME");
    befehl
}

#[test]
fn usage_import_archive_report_und_forget() {
    let (tmp, daten, _cwd) = neues_verzeichnis();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).expect("home");
    let datei = tmp.path().join("a.json");
    // input, output, cache_read, cache_write
    let inhalt = archiv_datei(
        "host-win",
        "fremder-rechner",
        &[
            (
                "2026-10-01T10:00",
                "claude",
                "claude-opus-5",
                [10, 5, 100, 20],
                2,
            ),
            ("2026-10-02T10:00", "codex", "gpt-5.4", [7, 3, 70, 0], 4),
            ("2026-10-02T11:00", "kimi", "k3", [2, 1, 9, 0], 1),
        ],
    );
    fs::write(&datei, &inhalt).expect("Archivdatei");

    let aus = usage_befehl(&daten, &home)
        .args(["usage", "import"])
        .arg(&datei)
        .output()
        .expect("usage import");
    assert!(aus.status.success(), "{aus:?}");
    let text = String::from_utf8_lossy(&aus.stdout).into_owned();
    assert!(text.contains("Maschine: host-win"), "{text}");
    assert!(
        text.contains("Zeitraum: 01.10.2026 bis 02.10.2026"),
        "{text}"
    );
    assert!(text.contains("claude: 2 Anfragen"), "{text}");
    // erneuter Import zaehlt nicht doppelt
    let aus = usage_befehl(&daten, &home)
        .args(["usage", "import", "--json"])
        .arg(&datei)
        .output()
        .expect("usage import");
    assert!(aus.status.success());
    let wert: serde_json::Value = serde_json::from_slice(&aus.stdout).expect("JSON");
    assert_eq!(wert["rows"], 3);
    assert_eq!(wert["agents"]["codex"]["requests"], 4);

    let aus = usage_befehl(&daten, &home)
        .args(["usage", "archive", "--json"])
        .output()
        .expect("usage archive");
    let wert: serde_json::Value = serde_json::from_slice(&aus.stdout).expect("JSON");
    assert_eq!(wert["machines"].as_array().expect("Liste").len(), 1);
    assert_eq!(wert["machines"][0]["machine"], "host-win");
    assert_eq!(wert["machines"][0]["from"], "2026-10-01");

    let aus = usage_befehl(&daten, &home)
        .args([
            "report", "--period", "all", "--origin", "external", "--json",
        ])
        .output()
        .expect("report");
    assert!(aus.status.success(), "{aus:?}");
    let bericht: serde_json::Value = serde_json::from_slice(&aus.stdout).expect("JSON");
    assert_eq!(bericht["total"]["request_count"], 7);
    let zeilen = bericht["by_model"].as_array().expect("by_model");
    let kimi = zeilen
        .iter()
        .find(|z| z["backend"] == "kimi")
        .expect("kimi");
    assert_eq!(kimi["source"], "archive");
    assert_eq!(kimi["machine"], "host-win");
    assert_eq!(kimi["origin"], "external");
    let text = usage_befehl(&daten, &home)
        .args(["report", "--period", "all", "--origin", "external"])
        .output()
        .expect("report");
    let text = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(
        text.contains("claude-opus-5 / claude (Archiv host-win)"),
        "{text}"
    );
    // nur Kalnor: keine Archivzeilen
    let aus = usage_befehl(&daten, &home)
        .args(["report", "--period", "all", "--origin", "kalnor", "--json"])
        .output()
        .expect("report");
    let bericht: serde_json::Value = serde_json::from_slice(&aus.stdout).expect("JSON");
    assert_eq!(bericht["total"]["request_count"], 0);

    // Keine Pfade oder Branches im Index
    for eintrag in fs::read_dir(&daten).expect("daten").flatten() {
        let roh = fs::read(eintrag.path()).unwrap_or_default();
        for muster in [&b"GEHEIM-PFAD"[..], b"GEHEIMER-BRANCH"] {
            assert!(!roh.windows(muster.len()).any(|f| f == muster));
        }
    }

    // forget braucht --yes
    let aus = usage_befehl(&daten, &home)
        .args(["usage", "forget", "host-win"])
        .output()
        .expect("forget");
    assert_eq!(aus.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&aus.stderr).contains("--yes"));
    let aus = usage_befehl(&daten, &home)
        .args(["usage", "forget", "host-win", "--yes"])
        .output()
        .expect("forget");
    assert!(aus.status.success(), "{aus:?}");
    let aus = usage_befehl(&daten, &home)
        .args(["usage", "forget", "host-win", "--yes"])
        .output()
        .expect("forget");
    assert_eq!(aus.status.code(), Some(2));
}

#[test]
fn report_by_system_month_und_alias_by_model() {
    let (tmp, daten, _cwd) = neues_verzeichnis();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).expect("home");
    let datei = tmp.path().join("m.json");
    // input, output, cache_read, cache_write
    let inhalt = archiv_datei(
        "host-win",
        "fremder-rechner",
        &[
            (
                "2026-09-30T23:30",
                "claude",
                "claude-opus-5",
                [10, 5, 100, 20],
                2,
            ),
            (
                "2026-10-01T00:30",
                "claude",
                "claude-opus-5",
                [1, 1, 1, 1],
                1,
            ),
            ("2026-10-01T10:00", "kimi", "k3", [2, 1, 9, 0], 4),
        ],
    );
    fs::write(&datei, &inhalt).expect("Archivdatei");
    let aus = usage_befehl(&daten, &home)
        .args(["usage", "import"])
        .arg(&datei)
        .output()
        .expect("usage import");
    assert!(aus.status.success(), "{aus:?}");

    let json = |args: &[&str]| -> serde_json::Value {
        let aus = usage_befehl(&daten, &home)
            .arg("report")
            .args(args)
            .arg("--json")
            .output()
            .expect("report");
        assert!(aus.status.success(), "{aus:?}");
        serde_json::from_slice(&aus.stdout).expect("JSON")
    };
    let bericht = json(&["--period", "all", "--by", "month"]);
    let monate = bericht["by_month"].as_array().expect("by_month");
    let finde = |m: &str, b: &str| {
        monate
            .iter()
            .find(|z| z["month"] == m && z["backend"] == b)
            .unwrap_or_else(|| panic!("{m} {b}"))
    };
    // Monatsgrenze in UTC: 23:30 gehoert zu September, 00:30 zu Oktober
    assert_eq!(finde("2026-09", "claude")["request_count"], 2);
    assert_eq!(finde("2026-10", "claude")["request_count"], 1);
    assert_eq!(finde("2026-10", "kimi")["request_count"], 4);
    assert_eq!(
        finde("2026-09", "claude")["tokens"]["cache_read"]["known"],
        100
    );
    let abdeckung = bericht["coverage"].as_array().expect("coverage");
    assert!(abdeckung.iter().any(|a| {
        a["source"] == "archive"
            && a["machine"] == "host-win"
            && a["from"] == "2026-09-30"
            && a["to"] == "2026-10-01"
    }));
    assert_eq!(bericht["by_backend"]["claude"]["request_count"], 3);

    let text = |args: &[&str]| -> String {
        let aus = usage_befehl(&daten, &home)
            .arg("report")
            .args(args)
            .output()
            .expect("report");
        assert!(aus.status.success(), "{aus:?}");
        String::from_utf8_lossy(&aus.stdout).into_owned()
    };
    let monat = text(&["--period", "all", "--by", "month"]);
    assert!(
        monat.contains("Monat") && monat.contains("2026-09") && monat.contains("2026-10"),
        "{monat}"
    );
    assert!(
        monat.contains("Daten seit: Archiv host-win: 30.09.2026 bis 01.10.2026"),
        "{monat}"
    );
    let system = text(&["--period", "all", "--by", "system"]);
    assert!(system.starts_with("System"), "{system}");
    assert!(
        system.contains("claude") && system.contains("kimi"),
        "{system}"
    );
    // --by-model bleibt Alias und entspricht --by model und dem Standard
    let alt = text(&["--period", "all", "--by-model"]);
    assert_eq!(alt, text(&["--period", "all", "--by", "model"]));
    assert_eq!(alt, text(&["--period", "all"]));
    assert!(alt.contains("Model / Backend"), "{alt}");
    // beide zusammen sind ein Bedienfehler
    let aus = usage_befehl(&daten, &home)
        .args(["report", "--by-model", "--by", "system"])
        .output()
        .expect("report");
    assert_eq!(aus.status.code(), Some(2));
}

#[test]
fn usage_import_meldet_validierungsfehler_deutsch() {
    let (tmp, daten, _cwd) = neues_verzeichnis();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).expect("home");
    let datei = tmp.path().join("kaputt.json");
    fs::write(
        &datei,
        archiv_datei(
            "Tower Win",
            "h",
            &[("2026-10-01T10:00", "claude", "m", [1, 1, 1, 1], 1)],
        ),
    )
    .expect("Datei");
    let aus = usage_befehl(&daten, &home)
        .args(["usage", "import"])
        .arg(&datei)
        .output()
        .expect("import");
    assert_eq!(aus.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&aus.stderr).contains("maschine must consist of"));
    let aus = usage_befehl(&daten, &home)
        .args(["usage", "import", "/nicht/vorhanden.json"])
        .output()
        .expect("import");
    assert_eq!(aus.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&aus.stderr).contains("Cannot read"));
}

#[test]
fn lockere_ordnerrechte_werden_beim_start_repariert() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().expect("Tempdir");
    let daten = temp.path().join("daten");
    let konfig = temp.path().join("konfig");
    fs::create_dir_all(&daten).expect("daten");
    fs::create_dir_all(&konfig).expect("konfig");
    fs::write(daten.join("ledger.sqlite"), "{}").expect("alt");
    fs::write(konfig.join("x.json"), "{}").expect("x");
    for pfad in [&daten, &konfig] {
        fs::set_permissions(pfad, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    fs::set_permissions(
        daten.join("ledger.sqlite"),
        fs::Permissions::from_mode(0o644),
    )
    .expect("chmod");
    let lauf = |daten: &Path, konfig: &Path| {
        gemeinsam::kalnor_befehl()
            .env("KALNOR_DATA", daten)
            .env("KALNOR_CONFIG", konfig)
            .arg("status")
            .output()
            .expect("kalnor starten")
    };
    let aus = lauf(&daten, &konfig);
    let stderr = String::from_utf8_lossy(&aus.stderr).into_owned();
    assert_eq!(stderr.matches("Rechte von").count(), 2, "{stderr}");
    let modus = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o7777;
    assert_eq!(modus(&daten), 0o700);
    assert_eq!(modus(&konfig), 0o700);
    assert_eq!(modus(&daten.join("ledger.sqlite")), 0o600);
    // Hinweis nur einmal.
    let stderr = String::from_utf8_lossy(&lauf(&daten, &konfig).stderr).into_owned();
    assert!(!stderr.contains("Rechte von"), "{stderr}");
}
#[test]
fn fremde_symlinks_in_daten_und_konfigpfaden_werden_abgelehnt() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    if rustix::process::getuid().is_root() {
        return;
    }
    let temp = tempfile::tempdir().expect("Tempdir");
    // Ein nicht unser Baum (z. B. /etc) als Daten- bzw. Konfigpfad: kein
    // Anlegen, kein Chmod, sondern Abbruch mit exit 2 und klarer Meldung.
    for (name, pfad) in [
        ("daten", temp.path().join("daten")),
        ("konfig", temp.path().join("konfig")),
    ] {
        fs::create_dir_all(&pfad).expect("daten");
        symlink("/etc", pfad.join("fremd")).expect("symlink");
        // Nur ein der zwei Pfade wird als Attribut gesetzt; der andere bleibt
        // Standard und zeigt auf das echte, sichere HOME-Verzeichnis.
        let mut befehl = gemeinsam::kalnor_befehl();
        if name == "daten" {
            befehl.env("KALNOR_DATA", &pfad);
        } else {
            befehl.env("KALNOR_CONFIG", &pfad);
        }
        let aus = befehl.arg("status").output().expect("kalnor starten");
        assert_eq!(
            aus.status.code(),
            Some(if name == "daten" { 1 } else { 0 }),
            "{name}: {:?}",
            String::from_utf8_lossy(&aus.stderr)
        );
        let stderr = String::from_utf8_lossy(&aus.stderr).into_owned();
        assert!(!stderr.contains("gehört nicht"), "{name}: {stderr}");
        assert_eq!(
            fs::metadata("/etc").expect("meta").permissions().mode() & 0o7777,
            0o755
        );
    }
}

#[test]
fn fremder_symlink_im_datenpfad_wird_nicht_repariert() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    if rustix::process::getuid().is_root() {
        return;
    }
    let temp = tempfile::tempdir().expect("Tempdir");
    let daten = temp.path().join("daten");
    fs::create_dir_all(&daten).expect("daten");
    symlink("/etc", daten.join("fremd")).expect("symlink");
    let aus = gemeinsam::kalnor_befehl()
        .env("KALNOR_DATA", &daten)
        .arg("status")
        .output()
        .expect("kalnor starten");
    assert_eq!(
        aus.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&aus.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&aus.stderr).contains("gehört nicht"),
        "{}",
        String::from_utf8_lossy(&aus.stderr)
    );
    // Der fremde Baum bleibt unangetastet.
    assert_eq!(
        fs::metadata("/etc").expect("meta").permissions().mode() & 0o7777,
        0o755
    );
}

#[test]
fn fremder_datenordner_bricht_mit_exit_2_ab() {
    if rustix::process::getuid().is_root() {
        return;
    }
    let temp = tempfile::tempdir().expect("Tempdir");
    let aus = gemeinsam::kalnor_befehl()
        .env("KALNOR_DATA", "/proc/1")
        .env("KALNOR_CONFIG", temp.path().join("konfig"))
        .arg("status")
        .output()
        .expect("kalnor starten");
    assert_eq!(aus.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&aus.stderr).contains("gehört nicht"));
}

/// Die feste Werteliste von `--backend` kommt aus der Registry: lauffaehige Anbieter
/// (`openai_chat` und `anthropic_messages`) passieren den Parser, Unbekanntes lehnt er ab.
#[test]
fn backend_werteliste_kommt_aus_der_registry() {
    for (name, gueltig) in [
        ("kimi", true),
        ("anthropic-api", true),
        ("gibtsnicht", false),
    ] {
        let ausgang = gemeinsam::kalnor_befehl()
            .args(["run", "--cwd", "/nonexistent/kalnor-kein-ordner"])
            .args(["--backend", name])
            .output()
            .expect("kalnor starten");
        let text = String::from_utf8_lossy(&ausgang.stderr);
        assert_eq!(text.contains("Invalid value"), !gueltig, "{name}: {text}");
    }
}
