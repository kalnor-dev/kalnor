//! CLI-Integrationstests fuer `kalnor apply --file ... --hunk ...`.

mod gemeinsam;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use kalnor_arbeitskopie::Arbeitskopie;
use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protokoll::ereignis::{LaufGestartet, NeuesEreignis};
use kalnor_protokoll::{Payload, RunId, Wert};
use serde_json::Value;

const SESSION: &str = "sess_1234567890abcdef1234567890abcdef";
const RUN_ID: &str = "run_1234567890abcdef1234567890abcdef";

fn zwanzig_zeilen(zeile2: &str, zeile19: &str) -> String {
    let mut zeilen: Vec<String> = (1..=20).map(|i| format!("zeile-{i}")).collect();
    zeilen[1] = zeile2.to_owned();
    zeilen[18] = zeile19.to_owned();
    format!("{}\n", zeilen.join("\n"))
}

struct CliUmfeld {
    _tmp: tempfile::TempDir,
    daten: PathBuf,
    cwd: PathBuf,
    ak: Arbeitskopie,
}

fn neues_cli_umfeld() -> CliUmfeld {
    let tmp = tempfile::tempdir().expect("tempdir");
    let daten = tmp.path().join("daten");
    let cwd = tmp.path().join("projekt");
    fs::create_dir_all(&daten).expect("daten");
    fs::create_dir_all(&cwd).expect("cwd");
    fs::write(cwd.join("a.txt"), "alt-a\n").expect("a.txt");
    fs::write(cwd.join("b.txt"), "alt-b\n").expect("b.txt");
    fs::write(cwd.join("multi.txt"), zwanzig_zeilen("zeile-2", "zeile-19")).expect("multi.txt");
    fs::write(cwd.join("bin.dat"), [0x00_u8, 0xff, 0xfe, 0x01]).expect("bin.dat");

    let ak = Arbeitskopie::anlegen(&daten, SESSION, &cwd).expect("ak anlegen");
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("ledger");
    let run_id = RunId::parse(RUN_ID).expect("run_id");
    ledger.anlegen(&run_id).expect("anlegen");
    let lease = ledger
        .lease_uebernehmen(&run_id, "test", 60_000)
        .expect("lease");
    let mut revision = 0;
    for ziel in ["starting", "running", "succeeded"] {
        revision = ledger
            .uebergang(&run_id, ziel, revision, lease.epoche, "test")
            .expect("uebergang");
    }
    ledger
        .anhaengen(
            &run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-12-08T10:00:01Z".to_owned(),
                actor_id: "test".to_owned(),
                payload: Payload::RunStarted(LaufGestartet {
                    backend: "claude".to_owned(),
                    session_id: Wert::Bekannt(SESSION.to_owned()),
                    workcopy_id: None,
                    model: Wert::Bekannt("sonnet".to_owned()),
                    effort: None,
                    cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                    server: None,
                    server_kind: None,
                    mcp: None,
                    mcp_write: None,
                    allow_risk: None,
                    skills: None,
                    reasoning: None,
                }),
            },
        )
        .expect("run_started");

    CliUmfeld {
        _tmp: tmp,
        daten,
        cwd,
        ak,
    }
}

fn fuehre_aus(daten: &Path, args: &[&str]) -> std::process::Output {
    gemeinsam::kalnor_befehl()
        .env("KALNOR_DATA", daten)
        .args(args)
        .output()
        .expect("kalnor ausfuehren")
}

#[test]
fn cli_apply_pro_datei_pro_hunk_undo_und_ledger_partial_flag() {
    let u = neues_cli_umfeld();
    fs::write(u.ak.oben().join("a.txt"), "neu-a\n").expect("oben a");
    fs::write(
        u.ak.oben().join("multi.txt"),
        zwanzig_zeilen("NEU-2", "NEU-19"),
    )
    .expect("oben multi");
    fs::write(u.ak.oben().join("bin.dat"), [0x00_u8, 0xff, 0xaa, 0xbb]).expect("oben bin");

    // 1. Diff ueber CLI pruefen: Hunks tragen 0-basierte Indizes.
    let diff_out = fuehre_aus(&u.daten, &["changes", RUN_ID, "--diff", "multi.txt"]);
    assert_eq!(diff_out.status.code(), Some(0));
    let diff_json: Value = serde_json::from_slice(&diff_out.stdout).expect("diff json");
    assert_eq!(diff_json["hunks"][0]["index"], 0);
    assert_eq!(diff_json["hunks"][1]["index"], 1);

    // 2. Einzeldatei-Apply: nur a.txt uebernehmen.
    let out1 = fuehre_aus(&u.daten, &["apply", RUN_ID, "--json", "--file", "a.txt"]);
    assert_eq!(
        out1.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let b1: Value = serde_json::from_slice(&out1.stdout).expect("b1");
    assert_eq!(b1["changed"], 1);
    assert_eq!(b1["partial"], true);
    assert_eq!(b1["remaining"], 2);
    assert_eq!(fs::read_to_string(u.cwd.join("a.txt")).unwrap(), "neu-a\n");
    assert_eq!(
        fs::read_to_string(u.cwd.join("multi.txt")).unwrap(),
        zwanzig_zeilen("zeile-2", "zeile-19")
    );

    // 3. Einzel-Hunk-Apply: nur Hunk 0 von multi.txt.
    let out2 = fuehre_aus(
        &u.daten,
        &["apply", RUN_ID, "--json", "--hunk", "multi.txt:0"],
    );
    assert_eq!(
        out2.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let b2: Value = serde_json::from_slice(&out2.stdout).expect("b2");
    assert_eq!(b2["changed"], 1);
    assert_eq!(b2["partial"], true);
    assert_eq!(b2["remaining"], 2);
    assert_eq!(b2["undo_available"], true);
    assert_eq!(
        fs::read_to_string(u.cwd.join("multi.txt")).unwrap(),
        zwanzig_zeilen("NEU-2", "zeile-19")
    );

    // 4. Undo des Hunk-Apply stellt multi.txt wieder her und laesst a.txt unangetastet.
    let undo_out = fuehre_aus(&u.daten, &["apply", RUN_ID, "--json", "--undo"]);
    assert_eq!(undo_out.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(u.cwd.join("multi.txt")).unwrap(),
        zwanzig_zeilen("zeile-2", "zeile-19")
    );
    assert_eq!(fs::read_to_string(u.cwd.join("a.txt")).unwrap(), "neu-a\n");

    // 5. Fehlerfaelle: Path-Traversal, unbekannter Hunk-Index, Binaerdatei-Hunk -> Exit 2.
    for bad_args in [
        vec!["apply", RUN_ID, "--json", "--file", "../etc/passwd"],
        vec!["apply", RUN_ID, "--json", "--hunk", "multi.txt:99"],
        vec!["apply", RUN_ID, "--json", "--hunk", "bin.dat:0"],
        vec!["apply", RUN_ID, "--json", "--hunk", "multi.txt:abc"],
        vec!["apply", RUN_ID, "--json", "--hunk", "ohne_doppelpunkt"],
    ] {
        let out = fuehre_aus(&u.daten, &bad_args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "args={bad_args:?}, stdout={}, stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let j: Value = serde_json::from_slice(&out.stdout).expect("error json");
        assert_eq!(j["error"], "invalid_selection");
    }

    // 6. Komplettes Apply ohne Filter (abwaertskompatibel) uebernimmt Rest -> partial: false.
    let out_rest = fuehre_aus(&u.daten, &["apply", RUN_ID, "--json"]);
    assert_eq!(out_rest.status.code(), Some(0));
    let b_rest: Value = serde_json::from_slice(&out_rest.stdout).expect("b_rest");
    assert_eq!(b_rest["partial"], false);
    assert_eq!(b_rest["remaining"], 0);

    // 7. Ledger-Pruefung: erste zwei Events haben partial=Some(true), letztes partial=None.
    let ledger = SqliteLedger::oeffnen(u.daten.join("ledger.sqlite")).expect("ledger");
    let run_id = RunId::parse(RUN_ID).expect("run_id");
    let applied_flags: Vec<Option<bool>> = ledger
        .ereignisse(&run_id)
        .expect("ereignisse")
        .into_iter()
        .filter_map(|e| match e.payload {
            Payload::ChangesApplied(a) => Some(a.partial),
            _ => None,
        })
        .collect();
    assert_eq!(applied_flags, vec![Some(true), Some(true), None]);
}

#[test]
fn cli_apply_konflikt_exit_4_bei_hunk_auswahl() {
    let u = neues_cli_umfeld();
    fs::write(
        u.ak.oben().join("multi.txt"),
        zwanzig_zeilen("NEU-2", "NEU-19"),
    )
    .expect("oben multi");
    std::thread::sleep(Duration::from_millis(20));
    fs::write(
        u.cwd.join("multi.txt"),
        zwanzig_zeilen("MENSCH-2", "zeile-19"),
    )
    .expect("basis konflikt");

    let out = fuehre_aus(
        &u.daten,
        &["apply", RUN_ID, "--json", "--hunk", "multi.txt:0"],
    );
    assert_eq!(out.status.code(), Some(4));
    let j: Value = serde_json::from_slice(&out.stdout).expect("conflict json");
    assert_eq!(j["conflicts"], serde_json::json!(["multi.txt"]));
}
