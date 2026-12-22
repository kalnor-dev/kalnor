//! Tests mit Kindprozessen. Jedes Testbinary ruft sich selbst ueber die
//! Umgebungsvariable `KALNOR_LEDGER_KIND` auf; der Elternprozess verifiziert
//! danach die Invarianten.

#![cfg(not(windows))]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protokoll::ereignis::AssistentText;
use kalnor_protokoll::{NeuesEreignis, Payload, RunId};

const KIND: &str = "KALNOR_LEDGER_KIND";
const DB: &str = "KALNOR_LEDGER_DB";
const RUN: &str = "KALNOR_LEDGER_RUN";
const EVENTS: &str = "KALNOR_LEDGER_EVENTS";
const MARKER: &str = "KALNOR_LEDGER_MARKER";
const OWNER: &str = "KALNOR_LEDGER_OWNER";
const GATE: &str = "KALNOR_LEDGER_GATE";
const BERICHT: &str = "KALNOR_LEDGER_BERICHT";
const GEWONNEN: &str = "KALNOR_LEDGER_GEWONNEN";
const FREIGABE: &str = "KALNOR_LEDGER_FREIGABE";

fn ist_kind() -> bool {
    std::env::var_os(KIND).is_some()
}

fn ereignis_text() -> NeuesEreignis {
    NeuesEreignis {
        schema_version: 0,
        ts: "2026-11-08T10:00:01.000Z".to_owned(),
        actor_id: "runner".to_owned(),
        payload: Payload::AssistantText(AssistentText {
            text: "x".to_owned(),
            partial: None,
        }),
    }
}

fn warte_auf_datei(pfad: &Path) {
    while !pfad.exists() {
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn kind_ausfuehren() {
    let Some(kind) = std::env::var(KIND).ok() else {
        return;
    };
    let run = RunId::parse(&std::env::var(RUN).unwrap()).unwrap();
    match kind.as_str() {
        "anhaengen" => {
            let pfad = std::env::var(DB).unwrap();
            let anzahl: u64 = std::env::var(EVENTS).unwrap().parse().unwrap();
            warte_auf_datei(&PathBuf::from(std::env::var(GATE).unwrap()));
            let speicher = SqliteLedger::oeffnen(pfad).unwrap();
            for _ in 0..anzahl {
                speicher.anhaengen(&run, &ereignis_text()).unwrap();
            }
            std::process::exit(0);
        }
        "anhaengen_schleife" => {
            let pfad = std::env::var(DB).unwrap();
            let marker = std::env::var(MARKER).unwrap();
            warte_auf_datei(&PathBuf::from(std::env::var(GATE).unwrap()));
            let speicher = SqliteLedger::oeffnen(pfad).unwrap();
            let mut erstes = true;
            loop {
                speicher.anhaengen(&run, &ereignis_text()).unwrap();
                if erstes {
                    std::fs::write(&marker, b"bereit").unwrap();
                    erstes = false;
                }
            }
        }
        "lease" => {
            let pfad = std::env::var(DB).unwrap();
            let owner = std::env::var(OWNER).unwrap();
            let bericht = std::env::var(BERICHT).unwrap();
            let gewonnen = std::env::var(GEWONNEN).unwrap();
            let freigabe = std::env::var(FREIGABE).unwrap();
            warte_auf_datei(&PathBuf::from(std::env::var(GATE).unwrap()));
            let speicher = SqliteLedger::oeffnen(pfad).unwrap();
            match speicher.lease_nehmen(&run, &owner, 60_000) {
                Ok(_) => {
                    std::fs::write(&bericht, b"versucht").unwrap();
                    std::fs::write(&gewonnen, b"gewonnen").unwrap();
                    warte_auf_datei(&PathBuf::from(freigabe));
                    std::process::exit(0);
                }
                Err(_) => {
                    std::fs::write(&bericht, b"versucht").unwrap();
                    std::process::exit(1);
                }
            }
        }
        _ => std::process::exit(2),
    }
}

fn pfad_und_run(verzeichnis: &tempfile::TempDir) -> (PathBuf, RunId) {
    (
        verzeichnis.path().join("ledger.sqlite"),
        RunId::parse("run_00000000000000000000000000000000").unwrap(),
    )
}

#[test]
fn kind_arbeit() {
    kind_ausfuehren();
}

#[test]
fn mehrere_prozesse_haengen_gleichzeitig_an() {
    if ist_kind() {
        return;
    }
    let verzeichnis = tempfile::tempdir().unwrap();
    let (pfad, run) = pfad_und_run(&verzeichnis);
    let gate = verzeichnis.path().join("gate");
    let exe = std::env::current_exe().unwrap();
    let kinder = 4_u64;
    let je = 50_u64;
    let mut prozesse = Vec::new();
    for _ in 0..kinder {
        let mut befehl = Command::new(&exe);
        befehl
            .env(KIND, "anhaengen")
            .env(DB, &pfad)
            .env(RUN, run.as_str())
            .env(EVENTS, je.to_string())
            .env(GATE, &gate)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        prozesse.push(befehl.spawn().unwrap());
    }
    std::fs::write(&gate, b"los").unwrap();
    for mut prozess in prozesse {
        let status = prozess.wait().unwrap();
        assert!(status.success());
    }
    let speicher = SqliteLedger::oeffnen(&pfad).unwrap();
    speicher.pruefe_lauf(&run).unwrap();
    let kopf = speicher.kopf(&run).unwrap().unwrap();
    assert_eq!(kopf.anzahl, kinder * je);
    assert_eq!(kopf.letzte_seq, kinder * je - 1);
}

#[test]
fn absturz_mitten_im_schreiben() {
    if ist_kind() {
        return;
    }
    let verzeichnis = tempfile::tempdir().unwrap();
    let (pfad, run) = pfad_und_run(&verzeichnis);
    let exe = std::env::current_exe().unwrap();
    for runde in 0..20_u64 {
        let gate = verzeichnis.path().join(format!("gate-{runde}"));
        let marker = verzeichnis.path().join(format!("bereit-{runde}"));
        let mut kind = Command::new(&exe)
            .env(KIND, "anhaengen_schleife")
            .env(DB, &pfad)
            .env(RUN, run.as_str())
            .env(MARKER, &marker)
            .env(GATE, &gate)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::fs::write(&gate, b"los").unwrap();
        let mut gesehen = false;
        for _ in 0..1000 {
            if marker.exists() {
                gesehen = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(gesehen, "Kind hat den Marker nicht gesetzt");
        std::thread::sleep(Duration::from_millis(1 + (runde * 7) % 23));
        kind.kill().unwrap();
        _ = kind.wait().unwrap();
        let speicher = SqliteLedger::oeffnen(&pfad).unwrap();
        speicher.pruefe_lauf(&run).unwrap();
        let kopf = speicher.kopf(&run).unwrap().unwrap();
        assert_eq!(kopf.anzahl, speicher.ereignisse(&run).unwrap().len() as u64);
    }
}

#[test]
fn lease_wettlauf_zwischen_prozessen() {
    if ist_kind() {
        return;
    }
    let verzeichnis = tempfile::tempdir().unwrap();
    let (pfad, run) = pfad_und_run(&verzeichnis);
    {
        let speicher = SqliteLedger::oeffnen(&pfad).unwrap();
        speicher.anlegen(&run).unwrap();
    }
    let gate = verzeichnis.path().join("gate");
    let gewonnen = verzeichnis.path().join("gewonnen");
    let freigabe = verzeichnis.path().join("freigabe");
    let exe = std::env::current_exe().unwrap();
    let kinder = 5;
    let mut prozesse = Vec::new();
    for i in 0..kinder {
        let bericht = verzeichnis.path().join(format!("bericht-{i}"));
        let mut befehl = Command::new(&exe);
        befehl
            .env(KIND, "lease")
            .env(DB, &pfad)
            .env(RUN, run.as_str())
            .env(OWNER, format!("owner-{i}"))
            .env(GATE, &gate)
            .env(BERICHT, &bericht)
            .env(GEWONNEN, &gewonnen)
            .env(FREIGABE, &freigabe)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        prozesse.push(befehl.spawn().unwrap());
    }
    std::fs::write(&gate, b"los").unwrap();
    for i in 0..kinder {
        let bericht = verzeichnis.path().join(format!("bericht-{i}"));
        let mut gesehen = false;
        for _ in 0..1000 {
            if bericht.exists() {
                gesehen = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(gesehen, "Kind {i} hat seinen Versuch nicht gemeldet");
    }
    std::fs::write(&freigabe, b"los").unwrap();
    let mut erfolg = 0;
    for mut prozess in prozesse {
        if prozess.wait().unwrap().success() {
            erfolg += 1;
        }
    }
    assert_eq!(erfolg, 1);
}

#[test]
#[ignore]
fn messung_100000_ereignisse() {
    if ist_kind() {
        return;
    }
    let ziel = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("kalnor-ledger-messung.sqlite");
    let _ = std::fs::remove_file(&ziel);
    let speicher = SqliteLedger::oeffnen(&ziel).unwrap();
    let run = RunId::parse("run_00000000000000000000000000000000").unwrap();
    let anzahl = 100_000_u64;
    let start = std::time::Instant::now();
    for _ in 0..anzahl {
        speicher.anhaengen(&run, &ereignis_text()).unwrap();
    }
    let dauer = start.elapsed();
    eprintln!(
        "Messung (Anhaengen): {} Ereignisse in {dauer:?} ({:.0} Ereignisse/s), Datei {} (Datentraeger, nicht tmpfs)",
        anzahl,
        anzahl as f64 / dauer.as_secs_f64(),
        ziel.display()
    );
    let start = std::time::Instant::now();
    speicher.pruefe_lauf(&run).unwrap();
    let pruef_dauer = start.elapsed();
    eprintln!(
        "Messung (Lesen und Pruefen): {} Ereignisse in {pruef_dauer:?}",
        anzahl
    );
    let _ = std::fs::remove_file(&ziel);
}
