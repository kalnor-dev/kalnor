//! Ende-zu-Ende-Tests fuer den bidirectional stream-json `agy`-Pfad.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protocol::ereignis::LaufEndStatus;
use kalnor_protocol::{Payload, RunId};
use kalnor_runner::{
    Abbruch, AgyLaufSpez, AgyProfil, AgyStufe, agy_lauf, agy_settings_json,
    agy_stream_eingabe_zeile,
};

fn fake_trampolin() -> PathBuf {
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

#[test]
fn agy_stream_input_fuehrt_mehrere_runden_ueber_stdin_kanal_aus() {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let speicher = Arc::new(
        SqliteLedger::oeffnen(verzeichnis.path().join("ledger.sqlite")).expect("Ledger oeffnen"),
    );
    let settings = verzeichnis.path().join("agy-settings.json");
    fs::write(&settings, agy_settings_json(AgyStufe::Kein, false, true)).expect("settings");

    let skript_pfad = verzeichnis.path().join("fake-agy.sh");
    let args_log = verzeichnis.path().join("args.log");
    let stdin_log = verzeichnis.path().join("stdin.log");
    let skript = format!(
        "#!/bin/sh\n\
         printf '%s\\n' \"$*\" > \"{}\"\n\
         printf '%s\\n' '{{\"event\":\"init\",\"conversation_id\":\"conv-e2e\",\"init\":{{\"cwd\":\"/repo\",\"tools\":[\"view_file\"]}}}}'\n\
         turn=0\n\
         while IFS= read -r line; do\n\
           case \"$line\" in\n\
             *'\"event\":\"user\"'*'\"message\":'*) ;;\n\
             *) printf '%s\\n' '{{\"event\":\"result\",\"result\":{{\"status\":\"ERROR\",\"error\":\"stream input message is missing the \\\"event\\\" field\"}}}}'; exit 1 ;;\n\
           esac\n\
           printf '%s\\n' \"$line\" >> \"{}\"\n\
           turn=$((turn + 1))\n\
           printf '{{\"event\":\"step_update\",\"step_update\":{{\"conversation_id\":\"conv-e2e\",\"step_index\":%d,\"state\":\"DONE\",\"step_type\":\"agent_response\",\"text_delta\":\"Antwort %d\"}}}}\\n' \"$turn\" \"$turn\"\n\
         done\n\
         printf '%s\\n' '{{\"event\":\"result\",\"result\":{{\"conversation_id\":\"conv-e2e\",\"status\":\"SUCCESS\",\"response\":\"Antwort 2\",\"num_turns\":2}}}}'\n",
        args_log.display(),
        stdin_log.display()
    );
    fs::write(&skript_pfad, skript).expect("skript");
    fs::set_permissions(&skript_pfad, fs::Permissions::from_mode(0o755)).expect("chmod");

    let run_id = neue_run_id();
    let profil = AgyProfil {
        stufe: AgyStufe::Kein,
        model: Some("gemini-pro-orchestrator-neon".to_owned()),
        effort: None,
        agent: None,
        conversation: None,
        settings_pfad: settings,
        sandbox: true,
        stream_input: true,
        gateway: None,
        lese_ordner: Vec::new(),
    };

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let mut spez = AgyLaufSpez::neu(
        run_id.clone(),
        skript_pfad,
        fake_trampolin(),
        "- fuehrendes Minus".to_owned(),
        profil,
    );
    spez.cgroup_wurzel = cgroup_wurzel();
    spez.timeout = Some(Duration::from_secs(15));
    spez.beitritt_frist = Duration::from_secs(5);
    spez.term_frist = Duration::from_millis(300);
    spez.kill_frist = Duration::from_millis(300);
    spez.ausgabe_nachlauf_frist = Duration::from_millis(500);
    spez.stdin_daten = Some(agy_stream_eingabe_zeile("- fuehrendes Minus").expect("turn 1"));
    spez.stdin_kanal = Some(Arc::new(Mutex::new(Some(rx))));

    let speicher_thread = Arc::clone(&speicher);
    let run_id_thread = run_id.clone();
    let treiber = thread::spawn(move || {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if let Ok(ereignisse) = speicher_thread.ereignisse(&run_id_thread) {
                let hat_antwort_1 = ereignisse.iter().any(|e| {
                    matches!(&e.payload, Payload::AssistantText(t) if t.text.contains("Antwort 1"))
                });
                if hat_antwort_1 {
                    let msg2 = agy_stream_eingabe_zeile("zweite Nachricht").expect("turn 2");
                    tx.send(msg2).expect("turn 2 senden");
                    break;
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
        // Sobald Antwort 2 im Ledger steht, Kanal schliessen (EOF).
        let start2 = Instant::now();
        while start2.elapsed() < Duration::from_secs(10) {
            if let Ok(ereignisse) = speicher_thread.ereignisse(&run_id_thread) {
                let hat_antwort_2 = ereignisse.iter().any(|e| {
                    matches!(&e.payload, Payload::AssistantText(t) if t.text.contains("Antwort 2"))
                });
                if hat_antwort_2 {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
        drop(tx);
    });

    let ergebnis = agy_lauf(&speicher, &spez, &Abbruch::neu()).expect("agy_lauf");
    treiber.join().expect("treiber thread");

    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "succeeded");

    let args_inhalt = fs::read_to_string(&args_log).expect("args.log");
    assert!(
        args_inhalt.contains("--input-format stream-json"),
        "{args_inhalt}"
    );
    let stdin_inhalt = fs::read_to_string(&stdin_log).expect("stdin.log");
    assert!(
        stdin_inhalt.contains("- fuehrendes Minus"),
        "{stdin_inhalt}"
    );
    assert!(stdin_inhalt.contains("zweite Nachricht"), "{stdin_inhalt}");

    let texte: Vec<String> = speicher
        .ereignisse(&run_id)
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.payload {
            Payload::AssistantText(t) => Some(t.text),
            _ => None,
        })
        .collect();
    assert!(texte.iter().any(|t| t == "Antwort 1"), "{texte:?}");
    assert!(texte.iter().any(|t| t == "Antwort 2"), "{texte:?}");
}
