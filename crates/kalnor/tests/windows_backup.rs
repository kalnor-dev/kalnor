#![cfg(windows)]

mod gemeinsam;

use std::fs;

use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[test]
fn backup_verify_ist_lesend_und_erstellen_scheitert_geschlossen() {
    let test = tempfile::tempdir().unwrap();
    let tag = test.path().join("2026-11-26");
    fs::create_dir(&tag).unwrap();
    let datei = tag.join("extern-usage.sqlite");
    Connection::open(&datei)
        .unwrap()
        .execute_batch("CREATE TABLE archive_rows (x); INSERT INTO archive_rows VALUES (1);")
        .unwrap();
    let original = fs::read(&datei).unwrap();
    let hash: String = Sha256::digest(&original)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let sums = format!("{hash}  extern-usage.sqlite\n");
    fs::write(tag.join("SHA256SUMS"), &sums).unwrap();
    let manifest = json!({
        "schema_version": 1,
        "created_utc": "2026-11-26T00:00:00Z",
        "state_dir": "synthetisch",
        "databases": [{
            "name": "extern-usage.sqlite", "size": original.len(),
            "sha256": hash, "integrity": "ok", "tables": {}
        }]
    })
    .to_string();
    fs::write(tag.join("manifest.json"), &manifest).unwrap();

    let verify = gemeinsam::kalnor_befehl()
        .args(["backup", "--verify", "--json", "--backup-dir"])
        .arg(&tag)
        .output()
        .unwrap();
    assert!(verify.status.success(), "{:?}", verify.stderr);
    let bericht: Value = serde_json::from_slice(&verify.stdout).unwrap();
    assert_eq!(bericht["databases"]["extern-usage.sqlite"]["sha256"], hash);

    let zustand = test.path().join("nicht-vorhanden");
    let erstellen = gemeinsam::kalnor_befehl()
        .args(["backup", "--json", "--backup-root"])
        .arg(test.path())
        .arg("--state-dir")
        .arg(&zustand)
        .output()
        .unwrap();
    assert_eq!(erstellen.status.code(), Some(1));
    let bericht: Value = serde_json::from_slice(&erstellen.stderr).unwrap();
    assert_eq!(bericht["ok"], false);
    assert!(bericht["error"].as_str().unwrap().contains("--verify"));
    assert!(erstellen.stdout.is_empty());
    assert!(!zustand.exists());
    assert_eq!(fs::read(&datei).unwrap(), original);
    assert_eq!(fs::read_to_string(tag.join("SHA256SUMS")).unwrap(), sums);
    assert_eq!(
        fs::read_to_string(tag.join("manifest.json")).unwrap(),
        manifest
    );
    assert_eq!(fs::read_dir(tag).unwrap().count(), 3);
}
