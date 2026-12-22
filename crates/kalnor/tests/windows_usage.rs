#![cfg(windows)]

mod gemeinsam;

use std::fs;
use std::path::Path;
use std::process::Output;

use serde_json::{Value, json};

fn aufruf(root: &Path, befehl: &str, argumente: &[&str], pfad: Option<&Path>) -> Output {
    let mut cmd = gemeinsam::kalnor_befehl();
    cmd.env("USERPROFILE", root.join("profil"))
        .env("KALNOR_DATA", root.join("daten"))
        .env("KALNOR_CONFIG", root.join("konfig"))
        .current_dir(root)
        .args(["usage", befehl]);
    if let Some(pfad) = pfad {
        cmd.arg(pfad);
    }
    cmd.args(argumente).output().unwrap()
}

fn archiv() -> Value {
    json!({
        "format_version": 2,
        "maschine": "test-host",
        "host": "Test-Host",
        "spalten": ["ts","agent","project","model","branch","effort","sidechain",
            "input","output","cache_read","cache_write","cache_write_1h","messages","duration_minutes"],
        "zeilen": [
            ["2026-11-26T09:00","codex","PARTIAL-PRIVATE","Modell-a","PRIVATE-BRANCH","test",0,1,1,0,0,0,1,1],
            ["2026-11-26T09:15","codex","PARTIAL-PRIVATE","Modell-a","PRIVATE-BRANCH","test",0,2,1,0,0,0,1,1],
            ["2026-11-27T10:00","claude","PARTIAL-PRIVATE","Modell-b","PRIVATE-BRANCH","test",0,1,1,0,0,0,1,1]
        ]
    })
}

#[test]
fn check_meldet_nur_archiv_metadaten_und_erzeugt_keinen_index() {
    let test = tempfile::tempdir().unwrap();
    let pfad = test.path().join("archiv.json");
    let bytes = serde_json::to_vec(&archiv()).unwrap();
    fs::write(&pfad, &bytes).unwrap();

    let out = aufruf(test.path(), "check", &["--json"], Some(&pfad));
    assert!(out.status.success(), "{:?}", out.stderr);
    let bericht: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        bericht,
        json!({
            "ok": true, "scope": "archive_file", "live_comparison_performed": false,
            "source_rows": 3, "aggregate_rows": 2,
            "from": "2026-11-26", "to": "2026-11-27"
        })
    );

    for (befehl, args, datei) in [
        ("import", &["--json"][..], Some(pfad.as_path())),
        ("archive", &["--json"][..], None),
        ("forget", &["test-host", "--yes"][..], None),
    ] {
        let out = aufruf(test.path(), befehl, args, datei);
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("Verbrauchsindex"));
    }
    assert_eq!(fs::read(pfad).unwrap(), bytes);
    assert_eq!(fs::read_dir(test.path()).unwrap().count(), 1);
}

#[test]
fn check_lehnt_unsichere_datei_und_modellgrenze_ab() {
    let test = tempfile::tempdir().unwrap();
    let pfad = test.path().join("archiv.json");

    let mut daten = archiv();
    for n in [199, 200, 201] {
        daten["zeilen"][0][3] = json!("ö".repeat(n));
        fs::write(&pfad, daten.to_string()).unwrap();
        let out = aufruf(test.path(), "check", &["--json"], Some(&pfad));
        assert_eq!(out.status.success(), n <= 200);
    }

    fs::write(&pfad, archiv().to_string()).unwrap();
    let hardlink = test.path().join("alias.json");
    fs::hard_link(&pfad, &hardlink).unwrap();
    let out = aufruf(test.path(), "check", &[], Some(&pfad));
    assert!(!out.status.success());
    fs::remove_file(&hardlink).unwrap();

    let schreiber = fs::OpenOptions::new().write(true).open(&pfad).unwrap();
    assert!(
        !aufruf(test.path(), "check", &[], Some(&pfad))
            .status
            .success()
    );
    drop(schreiber);

    let parent = test.path().join("quelle");
    fs::create_dir(&parent).unwrap();
    fs::rename(&pfad, parent.join("archiv.json")).unwrap();
    let umleitung = test.path().join("umleitung");
    junction::create(&parent, &umleitung).unwrap();
    assert!(
        !aufruf(
            test.path(),
            "check",
            &[],
            Some(&umleitung.join("archiv.json"))
        )
        .status
        .success()
    );
    junction::delete(&umleitung).unwrap();
    assert!(!test.path().join("daten").exists());
}

#[test]
fn check_begrenzt_dateigroesse_vor_der_auswertung() {
    use std::io::{Seek, Write};
    let test = tempfile::tempdir().unwrap();
    let pfad = test.path().join("archiv.json");
    let bytes = serde_json::to_vec(&archiv()).unwrap();
    let max = kalnor::verbrauch_archiv::MAX_BYTES;
    let puffer = [b' '; 65_536];

    let mut datei = fs::File::create(&pfad).unwrap();
    datei.write_all(&bytes).unwrap();
    let mut verbleibend = (max - 1 - bytes.len() as u64) as usize;
    while verbleibend > 0 {
        let n = verbleibend.min(puffer.len());
        datei.write_all(&puffer[..n]).unwrap();
        verbleibend -= n;
    }
    drop(datei);

    for n in [max - 1, max, max + 1] {
        let mut datei = fs::OpenOptions::new().append(true).open(&pfad).unwrap();
        assert!(datei.seek(std::io::SeekFrom::End(0)).unwrap() <= n);
        if datei.metadata().unwrap().len() < n {
            datei.write_all(b" ").unwrap();
        }
        drop(datei);
        let out = aufruf(test.path(), "check", &["--json"], Some(&pfad));
        assert_eq!(out.status.success(), n <= max);
        if n > max {
            assert!(String::from_utf8_lossy(&out.stderr).contains("64 MiB"));
            assert!(out.stdout.is_empty());
        }
        assert_eq!(fs::metadata(&pfad).unwrap().len(), n);
    }
    assert!(!test.path().join("daten").exists());
}
