//! Ende-zu-Ende-Tests mit Fake-codex ueber den echten Supervisor.
//!
//! Diese Tests laufen ausserhalb der Codex-Sandbox (Kindprozesse, cgroups);
//! in der Sandbox werden sie nur kompiliert (`cargo test --no-run`).

#![cfg(target_os = "linux")]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protokoll::ereignis::LaufEndStatus;
use kalnor_protokoll::wert::Wert;
use kalnor_protokoll::{Ereignis, Payload, RunId};
use kalnor_runner::{
    Abbruch, CodexFehler, CodexHuelle, CodexLaufSpez, CodexProfil, CodexSandbox, codex_lauf,
};
use serde_json::{Value, json};

fn fakecodex() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fakecodex"))
}

fn cgroup_wurzel() -> PathBuf {
    std::env::var_os("KALNOR_TEST_CGROUP_WURZEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/sys/fs/cgroup"))
}

fn stream_pfad(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdaten/codex")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

fn profil() -> CodexProfil {
    CodexProfil {
        model: None,
        sandbox: CodexSandbox::ReadOnly,
        resume: None,
        gateway: None,
        befehle_netz: false,
        ohne_shell: false,
        lese_pfade: Vec::new(),
        gesperrte_pfade: vec![PathBuf::from("/h/.codex/auth.json")],
        effort: None,
        service_tier: None,
        bild_pfade: Vec::new(),
    }
}

fn basis_spez(prompt: String) -> CodexLaufSpez {
    let mut spez = CodexLaufSpez::neu(
        RunId::neu().expect("RunId"),
        fakecodex(),
        fakecodex(),
        prompt,
        profil(),
    );
    spez.cgroup_wurzel = cgroup_wurzel();
    spez.arbeitsverzeichnis = std::env::temp_dir();
    spez.timeout = Some(Duration::from_secs(30));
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

fn endstatus(ereignisse: &[Ereignis]) -> LaufEndStatus {
    ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunFinished(beendet) => Some(beendet.status),
            _ => None,
        })
        .expect("kein run_finished-Ereignis")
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

/// Argumente, die der Fake-codex ausgegeben hat (`argv:`-Prompt), aus den
/// `unknown`-Ereignissen des Laufs.
fn gesehene_argumente(ereignisse: &[Ereignis]) -> Vec<String> {
    ereignisse
        .iter()
        .filter_map(|ereignis| match &ereignis.payload {
            Payload::Unknown(unbekannt) if unbekannt.reason == "type:fake.argv" => {
                let wert: Value = serde_json::from_str(&unbekannt.raw_line).ok()?;
                wert.get("arg").and_then(Value::as_str).map(str::to_owned)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn kompletter_lauf_landet_vollstaendig_im_ledger() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let spez = basis_spez(stream_pfad("codex-run.jsonl"));
    let run_id = spez.run_id.clone();

    let ergebnis = codex_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");

    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "succeeded");
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    assert_eq!(ergebnis.beendet.exit_code, Some(0));
    let ereignisse = speicher.ereignisse(&run_id).unwrap();
    assert!(matches!(
        &ereignisse[0].payload,
        Payload::RunStarted(gestartet)
            if gestartet.backend == "codex"
                && gestartet.session_id
                    == Wert::Bekannt("01a1ca53-39c9-7810-b242-f6d77e96b851".to_owned())
    ));
    assert!(
        ereignisse
            .iter()
            .any(|e| matches!(&e.payload, Payload::ToolCall(_)))
    );
    assert!(
        ereignisse
            .iter()
            .any(|e| matches!(&e.payload, Payload::ToolResult(_)))
    );
    assert_eq!(endstatus(&ereignisse), LaufEndStatus::Completed);
    let liste = nutzungen(&ereignisse);
    assert_eq!(liste.len(), 1);
    assert_eq!(liste[0].output_tokens, Wert::Bekannt(68));
    assert!(ereignisse.iter().all(|e| e.actor_id == "codex-runner"));
    speicher.pruefe_lauf(&run_id).expect("Kette intakt");
}

/// Synthetischer App-Server, mit dem JSONL-Emitter von Codex 0.175.0
/// aufgezeichnet. Der erste Spawn ist beendet, während der Kindthread arbeitet.
#[test]
fn kollaboration_bleibt_vom_codex_strom_bis_zum_ledger_erhalten() {
    use kalnor_protokoll::ereignis::Unbekannt;
    use kalnor_runner::codex::kollaboration_aus_altbestand;

    let (_verzeichnis, speicher) = neuer_speicher();
    let spez = basis_spez(stream_pfad("codex-kollaboration.jsonl"));
    codex_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");
    let ereignisse = speicher.ereignisse(&spez.run_id).unwrap();
    speicher.pruefe_lauf(&spez.run_id).expect("Kette intakt");
    let werkzeuge: Vec<_> = ereignisse
        .iter()
        .filter_map(|e| match &e.payload {
            p @ (Payload::ToolCall(_) | Payload::ToolResult(_)) => Some(p),
            _ => None,
        })
        .collect();
    // Start + Ergebnis für spawn und wait. Auch das einzeln gemeldete
    // letzte wait-Ergebnis muss einen eindeutig zugeordneten Aufruf haben.
    assert_eq!(werkzeuge.len(), 6);
    let kind = "00000000-0000-4000-8000-000000000003";
    for (paar, (id, name, stand)) in werkzeuge.as_chunks::<2>().0.iter().zip([
        ("item_0", "spawn_agent", "running"),
        ("item_5", "wait", "completed"),
        ("item_16", "wait", "not_found"),
    ]) {
        let [Payload::ToolCall(aufruf), Payload::ToolResult(ergebnis)] = paar else {
            panic!("Aufruf und Ergebnis erwartet");
        };
        assert_eq!(aufruf.call_id, id);
        assert_eq!(aufruf.name, name);
        assert_eq!(ergebnis.call_id, id);
        let ausgabe: Value = serde_json::from_str(&ergebnis.output).unwrap();
        assert_eq!(ausgabe["type"], "collab_tool_call");
        assert_eq!(ausgabe["receiver_thread_ids"], json!([kind]));
        assert_eq!(ausgabe["status"], "completed");
        assert_eq!(ausgabe["agents_states"][kind]["status"], stand);
        assert_eq!(ergebnis.is_error, Wert::Bekannt(false));
    }
    let raw = std::fs::read_to_string(stream_pfad("codex-kollaboration.jsonl")).unwrap();
    let original = raw
        .lines()
        .filter_map(|zeile| {
            let json: Value = serde_json::from_str(zeile).unwrap();
            if json["item"]["type"] != "collab_tool_call" {
                return None;
            }
            let typ = json["type"].as_str().unwrap();
            let alt = Unbekannt {
                backend: "codex".into(),
                reason: format!("{typ}:collab_tool_call"),
                raw_line: zeile.into(),
            };
            Some(kollaboration_aus_altbestand(&alt).expect("Altbestand"))
        })
        .collect::<Vec<_>>();
    // Ein altes Unknown bleibt exakt ein Ereignis mit seiner ursprünglichen Sequenz.
    assert_eq!(
        original.iter().collect::<Vec<_>>(),
        [
            werkzeuge[0],
            werkzeuge[1],
            werkzeuge[2],
            werkzeuge[3],
            werkzeuge[5]
        ]
    );
}

#[test]
fn resume_nutzt_den_uebergebenen_stand_fuer_deltas() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let mut spez = basis_spez(stream_pfad("codex-resume.jsonl"));
    spez.profil.resume = Some("01a1ca53-39c9-7810-b242-f6d77e96b851".to_owned());
    spez.usage_basis = Some(json!({
        "input_tokens": 50640,
        "cached_input_tokens": 37376,
        "cache_write_input_tokens": 0,
        "output_tokens": 68,
        "reasoning_output_tokens": 0
    }));
    let run_id = spez.run_id.clone();

    codex_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");

    let ereignisse = speicher.ereignisse(&run_id).unwrap();
    let liste = nutzungen(&ereignisse);
    assert_eq!(liste.len(), 1);
    assert_eq!(liste[0].output_tokens, Wert::Bekannt(10));
    assert_eq!(liste[0].cache_read_tokens, Wert::Bekannt(25_216));
    assert_eq!(liste[0].input_tokens, Wert::Bekannt(5_663));
}

#[test]
fn resume_ohne_stand_ergibt_unbekannte_deltas() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let mut spez = basis_spez(stream_pfad("codex-resume.jsonl"));
    spez.profil.resume = Some("01a1ca53-39c9-7810-b242-f6d77e96b851".to_owned());
    let run_id = spez.run_id.clone();

    codex_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");

    let ereignisse = speicher.ereignisse(&run_id).unwrap();
    let liste = nutzungen(&ereignisse);
    assert_eq!(liste[0].output_tokens, Wert::Unbekannt);
    assert_eq!(liste[0].input_tokens, Wert::Unbekannt);
}

#[test]
fn exit_null_ohne_turn_completed_ist_no_result() {
    let (verzeichnis, speicher) = neuer_speicher();
    let datei = verzeichnis.path().join("nur-start.jsonl");
    std::fs::write(
        &datei,
        "{\"type\":\"thread.started\",\"thread_id\":\"t1\"}\n{\"type\":\"turn.started\"}\n",
    )
    .unwrap();
    let spez = basis_spez(datei.to_string_lossy().into_owned());
    let run_id = spez.run_id.clone();

    let ergebnis = codex_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");

    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "failed");
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    match &ergebnis.beendet.detail {
        Wert::Bekannt(text) => assert!(text.starts_with("no_result"), "detail: {text}"),
        Wert::Unbekannt => panic!("detail fehlt"),
    }
}

#[test]
fn exit_ungleich_null_ist_error() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let spez = basis_spez(format!("exit:3:{}", stream_pfad("codex-run.jsonl")));
    let run_id = spez.run_id.clone();

    let ergebnis = codex_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");

    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "failed");
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert_eq!(ergebnis.beendet.exit_code, Some(3));
}

#[test]
fn argumente_kommen_in_vertragsreihenfolge_beim_kind_an() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let mut spez = basis_spez("argv:".to_owned());
    spez.profil.model = Some("gpt-5.1-codex".to_owned());
    spez.arbeitsverzeichnis = PathBuf::from("/tmp");
    let run_id = spez.run_id.clone();

    codex_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");

    let ereignisse = speicher.ereignisse(&run_id).unwrap();
    assert_eq!(
        gesehene_argumente(&ereignisse),
        vec![
            "exec",
            "--json",
            "--ignore-user-config",
            "--skip-git-repo-check",
            "-C",
            "/tmp",
            "-c",
            "features.apps=false",
            "-c",
            "features.plugins=false",
            "-c",
            "web_search=\"disabled\"",
            "-c",
            "default_permissions=\"kalnor\"",
            "-c",
            "permissions.kalnor.filesystem={\":minimal\"=\"read\",\":project_roots\"={\".\"=\"read\"},\"/h/.codex/auth.json\"=\"none\"}",
            "-c",
            "permissions.kalnor.network.enabled=false",
            "-m",
            "gpt-5.1-codex",
            "argv:"
        ]
    );
}

fn huelle_args(spez: &CodexLaufSpez, vorne: &[&str], trenner: bool) -> Vec<OsString> {
    let codex_argumente =
        kalnor_runner::codex_args(&spez.profil, &spez.prompt, &spez.arbeitsverzeichnis)
            .expect("Argumente");
    let mut args: Vec<OsString> = vorne.iter().map(OsString::from).collect();
    if trenner {
        args.push(OsString::from("--"));
    }
    args.push(spez.programm.clone().into_os_string());
    args.extend(codex_argumente);
    args
}

#[test]
fn huelle_wird_vor_den_codex_aufruf_gesetzt() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let mut spez = basis_spez("argv:".to_owned());
    spez.arbeitsverzeichnis = PathBuf::from("/tmp");
    // Echtes bwrap ohne Einschraenkung: nur der Aufrufweg wird geprueft.
    let args = huelle_args(&spez, &["--dev-bind", "/", "/", "--unshare-pid"], true);
    spez.huelle = Some(CodexHuelle {
        programm: PathBuf::from("/usr/bin/bwrap"),
        argumente: args,
    });
    let run_id = spez.run_id.clone();

    codex_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");

    let gesehen = gesehene_argumente(&speicher.ereignisse(&run_id).unwrap());
    assert_eq!(gesehen[0], "exec");
    assert_eq!(gesehen[1], "--json");
}

#[test]
fn abweichende_huelle_wird_vor_dem_start_abgelehnt() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let basis = basis_spez("argv:".to_owned());
    let faelle: Vec<CodexHuelle> = vec![
        // Falsche Argumente.
        CodexHuelle {
            programm: PathBuf::from("/usr/bin/bwrap"),
            argumente: vec![OsString::from("--ganz-anderes")],
        },
        // Falsches Huellenprogramm.
        CodexHuelle {
            programm: fakecodex(),
            argumente: huelle_args(&basis, &["--die-with-parent"], true),
        },
        // Kein `--` direkt vor dem Programm.
        CodexHuelle {
            programm: PathBuf::from("/usr/bin/bwrap"),
            argumente: huelle_args(&basis, &["--die-with-parent"], false),
        },
    ];
    for huelle in faelle {
        let mut spez = basis_spez("argv:".to_owned());
        spez.huelle = Some(huelle);
        let run_id = spez.run_id.clone();
        let fehler = codex_lauf(&speicher, &spez, &Abbruch::neu()).expect_err("Fehler");
        assert!(matches!(fehler, CodexFehler::HuelleUnpassend));
        assert!(speicher.zustand(&run_id).is_err(), "kein Lauf angelegt");
    }
}

#[test]
fn relatives_arbeitsverzeichnis_wird_vor_dem_start_abgelehnt() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let mut spez = basis_spez("argv:".to_owned());
    spez.arbeitsverzeichnis = PathBuf::from("relativ");
    let run_id = spez.run_id.clone();

    let fehler = codex_lauf(&speicher, &spez, &Abbruch::neu()).expect_err("Fehler");

    assert!(matches!(
        fehler,
        CodexFehler::ArbeitsverzeichnisNichtAbsolut(_)
    ));
    assert!(speicher.zustand(&run_id).is_err());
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

    let ergebnis = codex_lauf(&speicher, &spez, &abbruch).expect("Lauf");
    abbruch_thread.join().expect("Abbruch-Thread");

    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "cancelled");
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Killed);
    speicher.pruefe_lauf(&run_id).expect("Kette intakt");
}

#[test]
fn timeout_ergibt_timeout() {
    let (_verzeichnis, speicher) = neuer_speicher();
    let mut spez = basis_spez("haengt".to_owned());
    spez.timeout = Some(Duration::from_millis(500));
    let run_id = spez.run_id.clone();

    let ergebnis = codex_lauf(&speicher, &spez, &Abbruch::neu()).expect("Lauf");

    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "failed");
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Timeout);
}
