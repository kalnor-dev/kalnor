#![cfg(windows)]

mod gemeinsam;

use std::fs;

#[test]
fn arbeitskopie_befehle_scheitern_ohne_dateiaenderung() {
    let test = tempfile::tempdir().unwrap();
    let basis = test.path().join("basis");
    let daten = test.path().join("daten");
    fs::create_dir(&basis).unwrap();
    let datei = test.path().join("bestand.txt");
    fs::write(&datei, b"unveraendert").unwrap();

    for args in [
        &["changes", "run_test"][..],
        &["apply", "run_test", "--undo"][..],
        &["discard", "run_test", "--undo"][..],
        &["changes", r"..\bestand.txt", "--json"][..],
        &["apply", r"..\bestand.txt", "--force-conflicts"][..],
        &["discard", r"..\bestand.txt"][..],
    ] {
        let ausgabe = gemeinsam::kalnor_befehl()
            .current_dir(&basis)
            .env("KALNOR_DATA", &daten)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(ausgabe.status.code(), Some(2), "{args:?}");
        assert!(ausgabe.stdout.is_empty(), "{args:?}");
        let fehler = String::from_utf8(ausgabe.stderr).unwrap();
        assert!(fehler.contains("Arbeitskopien"), "{args:?}: {fehler}");
        assert!(fehler.contains("Linux-Build"), "{args:?}: {fehler}");
        assert_eq!(fs::read(&datei).unwrap(), b"unveraendert");
        assert!(fs::read_dir(&basis).unwrap().next().is_none());
        assert!(!daten.exists());
    }
}
