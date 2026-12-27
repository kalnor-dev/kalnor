//! Ende-zu-Ende-Tests mit Fake-claude ueber den echten Supervisor.
//!
//! Diese Tests laufen ausserhalb der Codex-Sandbox (Kindprozesse, cgroups);
//! in der Sandbox werden sie nur kompiliert (`cargo test --no-run`).

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protocol::ereignis::{LaufEndStatus, LaufGestartet};
use kalnor_protocol::wert::Wert;
use kalnor_protocol::{Payload, RunId};
use kalnor_runner::{Abbruch, ClaudeLaufSpez, ClaudeProfil, claude_lauf};

fn fakeclaude() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fakeclaude"))
}

fn cgroup_wurzel() -> PathBuf {
    std::env::var_os("KALNOR_TEST_CGROUP_WURZEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/sys/fs/cgroup"))
}

static RUN_ZAEHLER: AtomicU64 = AtomicU64::new(0);

fn neue_run_id() -> RunId {
    let _ = RUN_ZAEHLER.fetch_add(1, Ordering::Relaxed);
    RunId::neu().expect("RunId erzeugen")
}

fn stream_pfad(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/claude")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

fn profil() -> ClaudeProfil {
    ClaudeProfil {
        model: "claude-haiku-5-5".to_owned(),
        tools: vec!["Bash".to_owned()],
        erlaubte_regeln: vec!["Bash(git status)".to_owned()],
        resume: None,
        gateway: None,
        befehle_sandbox: false,
        effort: None,
        mit_bildern: false,
        fast_mode: false,
        fallback_model: None,
        max_budget_usd: None,
        lese_ordner: Vec::new(),
    }
}

fn basis_spez(prompt: String) -> ClaudeLaufSpez {
    let mut spez = ClaudeLaufSpez::neu(neue_run_id(), fakeclaude(), fakeclaude(), prompt, profil());
    spez.cgroup_wurzel = cgroup_wurzel();
    spez.timeout = Some(Duration::from_secs(30));
    spez.beitritt_frist = Duration::from_secs(5);
    spez.term_frist = Duration::from_millis(300);
    spez.kill_frist = Duration::from_millis(300);
    spez.ausgabe_nachlauf_frist = Duration::from_millis(500);
    spez
}

fn neuer_speicher() -> (tempfile::TempDir, Arc<SqliteLedger>) {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let speicher = Arc::new(
        SqliteLedger::oeffnen(verzeichnis.path().join("ledger.sqlite")).expect("Ledger oeffnen"),
    );
    (verzeichnis, speicher)
}

fn run_finished_status(ereignisse: &[kalnor_protocol::Ereignis]) -> LaufEndStatus {
    for ereignis in ereignisse {
        if let Payload::RunFinished(beendet) = &ereignis.payload {
            return beendet.status;
        }
    }
    panic!("kein run_finished-Ereignis");
}

#[test]
fn kompletter_lauf_landet_vollstaendig_im_ledger() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = neue_run_id();
    let mut spez = basis_spez(stream_pfad("claude-run.jsonl"));
    spez.run_id = run_id.clone();

    let ergebnis = claude_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");

    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "succeeded");
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    assert_eq!(
        ergebnis.beendet.reported_cost_micro_usd,
        Some(Wert::Bekannt(9256))
    );
    let ereignisse = speicher.ereignisse(&run_id).unwrap();
    assert!(ereignisse.iter().any(|ereignis| matches!(
        &ereignis.payload,
        Payload::RunStarted(LaufGestartet { backend, .. }) if backend == "claude"
    )));
    assert_eq!(run_finished_status(&ereignisse), LaufEndStatus::Completed);
    speicher.pruefe_lauf(&run_id).expect("Kette intakt");
}

#[test]
fn partial_lauf_nutzt_message_delta_als_endwert() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = neue_run_id();
    let mut spez = basis_spez(stream_pfad("claude-partial.jsonl"));
    spez.run_id = run_id.clone();

    let ergebnis = claude_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");

    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "succeeded");
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    assert_eq!(
        ergebnis.beendet.reported_cost_micro_usd,
        Some(Wert::Bekannt(612))
    );
    match &ergebnis.beendet.detail {
        Wert::Bekannt(text) => assert!(
            text.starts_with(
                "completed; redundant_lines:6; system_status_lines:1; result_lines:1; nachlauf_ms:"
            ),
            "unerwartetes detail: {text}"
        ),
        _ => panic!("detail fehlt"),
    }

    let ereignisse = speicher.ereignisse(&run_id).unwrap();
    assert_eq!(run_finished_status(&ereignisse), LaufEndStatus::Completed);

    let nutzungen: Vec<_> = ereignisse
        .iter()
        .filter_map(|ereignis| match &ereignis.payload {
            Payload::Usage(nutzung) => Some(nutzung),
            _ => None,
        })
        .collect();
    assert_eq!(nutzungen.len(), 1, "genau ein usage je message.id");
    assert_eq!(nutzungen[0].output_tokens, Wert::Bekannt(5));
    assert_eq!(nutzungen[0].reasoning_tokens, Wert::Bekannt(0));
    speicher.pruefe_lauf(&run_id).expect("Kette intakt");
}

#[test]
fn rate_limit_ergibt_rate_limited() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let spez = basis_spez(stream_pfad("claude-ratelimit.jsonl"));
    let run_id = spez.run_id.clone();

    let ergebnis = claude_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");

    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "failed");
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::RateLimited);
    assert_eq!(
        run_finished_status(&speicher.ereignisse(&run_id).unwrap()),
        LaufEndStatus::RateLimited
    );
    speicher.pruefe_lauf(&run_id).expect("Kette intakt");
}

#[test]
fn abbruch_ergibt_killed() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let mut spez = basis_spez("haengt".to_owned());
    spez.timeout = None;
    let run_id = spez.run_id.clone();

    let abbruch = Abbruch::neu();
    let abbruch_thread = {
        let abbruch = abbruch.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            abbruch.ausloesen();
        })
    };

    let ergebnis = claude_lauf(&speicher, &spez, &abbruch).expect("Lauf");
    abbruch_thread.join().expect("Abbruch-Thread");

    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "cancelled");
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Killed);
    assert_eq!(
        run_finished_status(&speicher.ereignisse(&run_id).unwrap()),
        LaufEndStatus::Killed
    );
    speicher.pruefe_lauf(&run_id).expect("Kette intakt");
}

#[test]
fn timeout_ergibt_timeout() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let mut spez = basis_spez("haengt".to_owned());
    spez.timeout = Some(Duration::from_millis(500));
    let run_id = spez.run_id.clone();

    let ergebnis = claude_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");

    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "failed");
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Timeout);
    assert_eq!(
        run_finished_status(&speicher.ereignisse(&run_id).unwrap()),
        LaufEndStatus::Timeout
    );
    speicher.pruefe_lauf(&run_id).expect("Kette intakt");
}

#[test]
fn stderr_zeilen_beeinflussen_den_abschluss_nicht() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = neue_run_id();

    let stderr_datei = _verzeichnis.path().join("stderr.jsonl");
    std::fs::write(
        &stderr_datei,
        "{\"type\":\"result\",\"is_error\":true,\"total_cost_usd\":99.0,\"subtype\":\"error\"}\n",
    )
    .expect("stderr-Datei");

    let prompt = format!(
        "beide:{}|{}",
        stream_pfad("claude-partial.jsonl"),
        stderr_datei.to_string_lossy()
    );
    let mut spez = basis_spez(prompt);
    spez.run_id = run_id.clone();

    let ergebnis = claude_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");

    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    assert_eq!(
        ergebnis.beendet.reported_cost_micro_usd,
        Some(Wert::Bekannt(612))
    );
    let detail_text = match &ergebnis.beendet.detail {
        Wert::Bekannt(text) => text.clone(),
        _ => panic!("detail fehlt"),
    };
    assert!(
        detail_text.contains("stderr_lines:"),
        "stderr-Zeilen nicht gezaehlt: {detail_text}"
    );

    let ereignisse = speicher.ereignisse(&run_id).unwrap();
    assert!(ereignisse.iter().all(|ereignis| !matches!(
        &ereignis.payload,
        Payload::Unknown(unbekannt) if unbekannt.reason.contains("type:result")
    )));
    speicher.pruefe_lauf(&run_id).expect("Kette intakt");
}

#[test]
fn lease_wird_waehrend_des_laufs_erneuert() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = neue_run_id();

    // Kleine Lease (150 ms), Lauf dauert durch Verzoegerung deutlich laenger.
    let mut spez = basis_spez(format!(
        "langsam:150:{}",
        stream_pfad("claude-partial.jsonl")
    ));
    spez.run_id = run_id.clone();
    spez.lease_ms = 150;
    spez.timeout = Some(Duration::from_secs(30));

    let ergebnis = claude_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");

    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "succeeded");
    assert_eq!(
        run_finished_status(&speicher.ereignisse(&run_id).unwrap()),
        LaufEndStatus::Completed
    );
    speicher.pruefe_lauf(&run_id).expect("Kette intakt");
}

#[test]
fn ereignisse_werden_waehrend_des_laufs_sichtbar() {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let pfad = verzeichnis.path().join("ledger.sqlite");
    let speicher = Arc::new(SqliteLedger::oeffnen(&pfad).expect("Ledger oeffnen"));
    let run_id = neue_run_id();

    let mut spez = basis_spez(format!(
        "langsam:400:{}",
        stream_pfad("claude-partial.jsonl")
    ));
    spez.run_id = run_id.clone();
    spez.timeout = Some(Duration::from_secs(30));

    let lauf_speicher = Arc::clone(&speicher);
    let lauf_spez = spez.clone();
    let handle = thread::spawn(move || {
        claude_lauf(&lauf_speicher, &lauf_spez, &Abbruch::neu()).expect("Lauf")
    });

    let leser = SqliteLedger::oeffnen(&pfad).expect("Zweiter Leser");
    let frist = Instant::now() + Duration::from_secs(10);
    let mut gesehen_started = false;
    let mut gesehen_usage = false;
    while Instant::now() < frist {
        let ereignisse = leser.ereignisse(&run_id).unwrap_or_default();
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
        "run_started nicht waehrend des Laufs im Ledger sichtbar"
    );
    assert!(
        gesehen_usage,
        "erste Ereignisse nicht waehrend des Laufs im Ledger sichtbar"
    );

    let ergebnis = handle.join().expect("Lauf-Thread");
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    leser.pruefe_lauf(&run_id).expect("Kette intakt");
}

#[test]
fn abschluss_folgt_dem_laufende_ohne_erneuerer_verzoegerung() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = neue_run_id();
    let mut spez = basis_spez(stream_pfad("claude-partial.jsonl"));
    spez.run_id = run_id.clone();
    // Grosses Intervall: die alte Schlafschleife haette bis zu 20 s gehaengt.
    spez.lease_ms = 60_000;
    spez.timeout = Some(Duration::from_secs(30));

    let start = Instant::now();
    let ergebnis = claude_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");
    let dauer = start.elapsed();

    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    assert!(
        dauer < Duration::from_secs(2),
        "Abschluss folgte dem Laufende zu spaet: {dauer:?}"
    );
    assert_eq!(
        run_finished_status(&speicher.ereignisse(&run_id).unwrap()),
        LaufEndStatus::Completed
    );
}

#[test]
fn lease_verlust_bricht_lauf_ab() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = neue_run_id();
    let mut spez = basis_spez("haengt".to_owned());
    spez.run_id = run_id.clone();
    spez.lease_ms = 150;
    spez.timeout = None;

    let stoerer_speicher = Arc::clone(&speicher);
    let stoerer_run_id = run_id.clone();
    let stoerer = thread::spawn(move || {
        loop {
            if stoerer_speicher
                .zustand(&stoerer_run_id)
                .is_ok_and(|zustand| zustand.zustand == "running")
            {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let uebernommen = stoerer_speicher
            .lease_brechen(&stoerer_run_id, "claude-runner", "stoerer", 60_000)
            .expect("Lease brechen");
        stoerer_speicher
            .lease_abgeben(&stoerer_run_id, "stoerer", uebernommen.epoche)
            .expect("Lease abgeben");
    });

    let ergebnis = claude_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");
    stoerer.join().expect("Stoerer-Thread");

    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert_eq!(
        ergebnis.beendet.detail,
        Wert::Bekannt("lease_verloren".to_owned())
    );
    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "failed");
    speicher.pruefe_lauf(&run_id).expect("Kette intakt");
}

#[test]
fn broker_freigaben_werden_ins_ledger_uebernommen() {
    use kalnor_protocol::ereignis::{FreigabeAngefragt, FreigabeEntscheidung, FreigabeEntschieden};
    use kalnor_runner::SeitenEreignis;
    use std::sync::Mutex;
    use std::sync::mpsc;

    let (_verzeichnis, speicher) = neuer_speicher();
    let run_id = neue_run_id();
    let mut spez = basis_spez(format!("langsam:250:{}", stream_pfad("claude-run.jsonl")));
    spez.run_id = run_id.clone();
    let (sender, empfaenger) = mpsc::channel();
    spez.freigaben = Some(Arc::new(Mutex::new(empfaenger)));
    let angefragt = FreigabeAngefragt {
        approval_id: "apr_0123456789abcdef".to_owned(),
        call_id: "toolu_1".to_owned(),
        server: "gridcraft".to_owned(),
        tool: "new_workbook".to_owned(),
        input: serde_json::json!({}),
    };
    let entschieden = FreigabeEntschieden {
        approval_id: angefragt.approval_id.clone(),
        decision: FreigabeEntscheidung::Allow,
        decided_by: "cli".to_owned(),
    };
    let fremd = FreigabeEntschieden {
        approval_id: "apr_ffffffffffffffff".to_owned(),
        decision: FreigabeEntscheidung::Allow,
        decided_by: "cli".to_owned(),
    };
    let schreiber = thread::spawn(move || {
        thread::sleep(Duration::from_millis(900));
        // Eine Entscheidung ohne offene Anfrage zaehlt nicht.
        let senden = |e: SeitenEreignis| {
            let (quittung, antwort) = mpsc::channel();
            sender
                .send(kalnor_runner::SeitenAnfrage {
                    ereignis: e,
                    quittung,
                })
                .unwrap();
            antwort.recv_timeout(Duration::from_secs(10)).unwrap()
        };
        // Eine Entscheidung ohne offene Anfrage wird nicht quittiert (Fehler).
        assert!(senden(SeitenEreignis::Entschieden(fremd)).is_err());
        // Anfrage und Entscheidung werden erst nach dem Schreiben ins Ledger quittiert.
        assert!(senden(SeitenEreignis::Angefragt(angefragt)).is_ok());
        thread::sleep(Duration::from_millis(600));
        assert!(senden(SeitenEreignis::Entschieden(entschieden)).is_ok());
        sender
    });

    claude_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");
    let _sender = schreiber.join().unwrap();

    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "succeeded");
    let ereignisse = speicher.ereignisse(&run_id).unwrap();
    let freigaben: Vec<&str> = ereignisse
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ApprovalRequested(a) => Some(a.tool.as_str()),
            Payload::ApprovalDecided(d) => Some(d.decided_by.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(freigaben, vec!["new_workbook", "cli"]);
    let uebergaenge: Vec<String> = speicher
        .uebergaenge(&run_id)
        .unwrap()
        .iter()
        .map(|u| u.nach.clone())
        .collect();
    let i = uebergaenge
        .iter()
        .position(|z| z == "waiting_input")
        .expect("waiting_input");
    assert_eq!(uebergaenge[i + 1], "running");
    speicher.pruefe_lauf(&run_id).expect("Kette intakt");
}
