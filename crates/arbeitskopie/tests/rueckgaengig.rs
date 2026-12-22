#![cfg(target_os = "linux")]

//! Tests fuer Rueckgaengig von Verwerfen und Uebernehmen (P1d).

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

use kalnor_arbeitskopie::{Arbeitskopie, ArbeitskopieFehler, Art};
use rustix::fs::{CWD, FileType, Mode, mknodat};

const SESSION: &str = "sess_0123456789abcdef0123456789abcdef";

fn schreibe(pfad: &Path, inhalt: &str) {
    if let Some(eltern) = pfad.parent() {
        fs::create_dir_all(eltern).unwrap();
    }
    fs::write(pfad, inhalt).unwrap();
}

fn whiteout(pfad: &Path) {
    mknodat(
        CWD,
        pfad,
        FileType::CharacterDevice,
        Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
}

struct Umfeld {
    _tmp: tempfile::TempDir,
    basis: std::path::PathBuf,
    ak: Arbeitskopie,
}

fn umfeld() -> Umfeld {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    schreibe(&basis.join("alt.txt"), "alt\n");
    schreibe(&basis.join("weg.txt"), "weg\n");
    schreibe(&basis.join("skript.sh"), "echo 1\n");
    fs::set_permissions(basis.join("skript.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    Umfeld {
        _tmp: tmp,
        basis,
        ak,
    }
}

/// Aenderungen: alt.txt geaendert, neu.txt und tief/neu/x.txt neu, weg.txt geloescht.
fn aenderungen_anlegen(u: &Umfeld) {
    schreibe(&u.ak.oben().join("alt.txt"), "ALT\nzweite\n");
    schreibe(&u.ak.oben().join("neu.txt"), "neu\n");
    schreibe(&u.ak.oben().join("tief/neu/x.txt"), "x\n");
    whiteout(&u.ak.oben().join("weg.txt"));
}

fn anzahl_offen(u: &Umfeld) -> usize {
    let z = u.ak.aenderungen().unwrap().zusammenfassung;
    z.neu + z.geaendert + z.geloescht
}

#[test]
fn verwerfen_rueckgaengig_holt_alles_zurueck() {
    let u = umfeld();
    aenderungen_anlegen(&u);
    let vorher = u.ak.aenderungen().unwrap();
    assert_eq!(vorher.eintraege.len(), 4);

    let n = u.ak.verwerfen().unwrap();
    assert_eq!(n, 4);
    assert_eq!(anzahl_offen(&u), 0);
    assert!(u.ak.verworfenes_ist_gesichert());
    // Der echte Ordner blieb unberuehrt.
    assert_eq!(
        fs::read_to_string(u.basis.join("alt.txt")).unwrap(),
        "alt\n"
    );

    assert_eq!(u.ak.verwerfen_rueckgaengig().unwrap(), 4);
    let nachher = u.ak.aenderungen().unwrap();
    assert_eq!(nachher.eintraege, vorher.eintraege);
    assert_eq!(
        fs::read_to_string(u.ak.oben().join("alt.txt")).unwrap(),
        "ALT\nzweite\n"
    );
    assert!(!u.ak.verworfenes_ist_gesichert());
    assert_eq!(
        fs::metadata(u.ak.oben()).unwrap().permissions().mode() & 0o777,
        0o700
    );
    // Zweites Rueckgaengig: nichts mehr da.
    assert!(matches!(
        u.ak.verwerfen_rueckgaengig(),
        Err(ArbeitskopieFehler::KeinRueckgaengig(_))
    ));
}

#[test]
fn verwerfen_rueckgaengig_verweigert_bei_neuen_aenderungen_und_behaelt_alles() {
    let u = umfeld();
    aenderungen_anlegen(&u);
    u.ak.verwerfen().unwrap();
    schreibe(&u.ak.oben().join("spaeter.txt"), "neu\n");

    assert!(matches!(
        u.ak.verwerfen_rueckgaengig(),
        Err(ArbeitskopieFehler::KeinRueckgaengig(_))
    ));
    // Nichts ueberschrieben: die neue Datei liegt noch da, die verworfene Schicht auch.
    assert_eq!(
        fs::read_to_string(u.ak.oben().join("spaeter.txt")).unwrap(),
        "neu\n"
    );
    assert!(u.ak.verworfenes_ist_gesichert());
    assert!(u.ak.wurzel().join("verworfen/oben/alt.txt").is_file());
}

#[test]
fn naechstes_verwerfen_ersetzt_die_aufbewahrung() {
    let u = umfeld();
    schreibe(&u.ak.oben().join("eins.txt"), "1\n");
    u.ak.verwerfen().unwrap();
    schreibe(&u.ak.oben().join("zwei.txt"), "2\n");
    u.ak.verwerfen().unwrap();
    assert_eq!(u.ak.verwerfen_rueckgaengig().unwrap(), 1);
    assert!(u.ak.oben().join("zwei.txt").is_file());
    assert!(!u.ak.oben().join("eins.txt").exists());
}

#[test]
fn uebernehmen_rueckgaengig_stellt_vorzustand_wieder_her() {
    let mut u = umfeld();
    aenderungen_anlegen(&u);
    let vorher = u.ak.aenderungen().unwrap();
    let mtime_alt = fs::metadata(u.basis.join("alt.txt")).unwrap().mtime();

    let bericht = u.ak.uebernehmen(false).unwrap();
    assert!(
        bericht.rueckgaengig_moeglich,
        "{:?}",
        bericht.rueckgaengig_grund
    );
    assert_eq!(
        fs::read_to_string(u.basis.join("alt.txt")).unwrap(),
        "ALT\nzweite\n"
    );
    assert!(!u.basis.join("weg.txt").exists());
    assert!(u.basis.join("tief/neu/x.txt").is_file());
    assert_eq!(anzahl_offen(&u), 0);
    assert!(u.ak.uebernahme_ist_gesichert());

    let r = u.ak.uebernahme_rueckgaengig().unwrap();
    assert_eq!((r.neu, r.geaendert, r.geloescht), (2, 1, 1));
    // Echter Ordner wie vorher, einschliesslich Rechte, mtime und ohne Rest-Ordner.
    assert_eq!(
        fs::read_to_string(u.basis.join("alt.txt")).unwrap(),
        "alt\n"
    );
    assert_eq!(
        fs::read_to_string(u.basis.join("weg.txt")).unwrap(),
        "weg\n"
    );
    assert!(!u.basis.join("neu.txt").exists());
    assert!(!u.basis.join("tief").exists());
    assert_eq!(
        fs::metadata(u.basis.join("alt.txt")).unwrap().mtime(),
        mtime_alt
    );
    assert_eq!(
        fs::metadata(u.basis.join("skript.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    // Die Aenderungen sind wieder offen, unveraendert und ohne Konflikt.
    let nachher = u.ak.aenderungen().unwrap();
    assert_eq!(nachher.eintraege.len(), vorher.eintraege.len());
    for (a, b) in nachher.eintraege.iter().zip(&vorher.eintraege) {
        assert_eq!((&a.pfad, a.art, a.groesse), (&b.pfad, b.art, b.groesse));
        assert!(!a.konflikt, "Konflikt bei {}", a.pfad);
    }
    assert!(!u.ak.uebernahme_ist_gesichert());
    // Danach laesst sich erneut ohne --force uebernehmen.
    u.ak.uebernehmen(false).unwrap();
    assert_eq!(
        fs::read_to_string(u.basis.join("alt.txt")).unwrap(),
        "ALT\nzweite\n"
    );
}

#[test]
fn uebernehmen_rueckgaengig_bei_veraenderter_datei_verweigert_und_aendert_nichts() {
    let mut u = umfeld();
    aenderungen_anlegen(&u);
    u.ak.uebernehmen(false).unwrap();
    // Der Mensch bearbeitet eine uebernommene Datei weiter.
    fs::write(u.basis.join("alt.txt"), "ALT\nvon Hand\n").unwrap();

    match u.ak.uebernahme_rueckgaengig() {
        Err(ArbeitskopieFehler::RueckgaengigKonflikte(pfade)) => {
            assert_eq!(pfade, vec!["alt.txt".to_owned()]);
        }
        andere => panic!("erwartet RueckgaengigKonflikte: {andere:?}"),
    }
    // Nichts angeruehrt: weder die Handarbeit noch die anderen Dateien.
    assert_eq!(
        fs::read_to_string(u.basis.join("alt.txt")).unwrap(),
        "ALT\nvon Hand\n"
    );
    assert!(u.basis.join("neu.txt").is_file());
    assert!(!u.basis.join("weg.txt").exists());
    assert_eq!(anzahl_offen(&u), 0);
    // Die Aufbewahrung bleibt fuer einen spaeteren Versuch.
    assert!(u.ak.uebernahme_ist_gesichert());
}

#[test]
fn uebernehmen_rueckgaengig_bei_neu_angelegtem_ersatz_einer_geloeschten_datei_verweigert() {
    let mut u = umfeld();
    aenderungen_anlegen(&u);
    u.ak.uebernehmen(false).unwrap();
    // weg.txt wurde uebernommen geloescht; jetzt legt jemand sie neu an.
    fs::write(u.basis.join("weg.txt"), "neu von Hand\n").unwrap();
    assert!(matches!(
        u.ak.uebernahme_rueckgaengig(),
        Err(ArbeitskopieFehler::RueckgaengigKonflikte(p)) if p == vec!["weg.txt".to_owned()]
    ));
    assert_eq!(
        fs::read_to_string(u.basis.join("weg.txt")).unwrap(),
        "neu von Hand\n"
    );
}

#[test]
fn uebernehmen_rueckgaengig_bei_neuen_aenderungen_in_der_arbeitskopie_verweigert() {
    let mut u = umfeld();
    aenderungen_anlegen(&u);
    u.ak.uebernehmen(false).unwrap();
    schreibe(&u.ak.oben().join("naechste.txt"), "n\n");
    assert!(matches!(
        u.ak.uebernahme_rueckgaengig(),
        Err(ArbeitskopieFehler::KeinRueckgaengig(_))
    ));
    assert!(u.basis.join("neu.txt").is_file());
    assert_eq!(
        fs::read_to_string(u.ak.oben().join("naechste.txt")).unwrap(),
        "n\n"
    );
}

#[test]
fn beschaedigte_zweite_sicherung_laesst_beide_baeume_unveraendert() {
    for defekt in ["", "xxxx", "viel zu lang"] {
        let mut u = umfeld();
        schreibe(&u.ak.oben().join("alt.txt"), "neu 1");
        schreibe(&u.ak.oben().join("weg.txt"), "neu 2");
        assert!(u.ak.uebernehmen(false).unwrap().rueckgaengig_moeglich);
        let sicherung = u.ak.wurzel().join("rueckgaengig/vorher/1");
        assert_eq!(fs::read_to_string(&sicherung).unwrap(), "weg\n");
        schreibe(&sicherung, defekt);
        let vor = u.ak.aenderungen().unwrap();
        assert!(u.ak.uebernahme_rueckgaengig().is_err());
        assert_eq!(
            fs::read_to_string(u.basis.join("alt.txt")).unwrap(),
            "neu 1"
        );
        assert_eq!(
            fs::read_to_string(u.basis.join("weg.txt")).unwrap(),
            "neu 2"
        );
        assert_eq!(fs::read_dir(u.ak.oben()).unwrap().count(), 0);
        assert_eq!(u.ak.aenderungen().unwrap(), vor);
        // Die Aufbewahrung muss weiterhin verwendbar sein.
        schreibe(&sicherung, "weg\n");
        assert_eq!(u.ak.uebernahme_rueckgaengig().unwrap().files, 2);
        assert_eq!(
            fs::read_to_string(u.basis.join("alt.txt")).unwrap(),
            "alt\n"
        );
        assert_eq!(
            fs::read_to_string(u.basis.join("weg.txt")).unwrap(),
            "weg\n"
        );
    }
}

#[test]
fn uebernehmen_von_ordnerloeschung_ist_nicht_rueckgaengig_machbar_und_meldet_grund() {
    let mut u = umfeld();
    schreibe(&u.basis.join("ordner/a.txt"), "a\n");
    whiteout(&u.ak.oben().join("ordner"));
    // Der Ordner entstand nach der Arbeitskopie: als Konflikt gemeldet, bewusst ueberschrieben.
    let bericht = u.ak.uebernehmen(true).unwrap();
    assert!(!bericht.rueckgaengig_moeglich);
    assert!(bericht.rueckgaengig_grund.unwrap().contains("Ordner"));
    assert!(!u.basis.join("ordner").exists());
    assert!(matches!(
        u.ak.uebernahme_rueckgaengig(),
        Err(ArbeitskopieFehler::KeinRueckgaengig(_))
    ));
}

#[test]
fn neue_uebernahme_ersetzt_die_alte_aufbewahrung() {
    let mut u = umfeld();
    schreibe(&u.ak.oben().join("a.txt"), "a\n");
    u.ak.uebernehmen(false).unwrap();
    schreibe(&u.ak.oben().join("b.txt"), "b\n");
    u.ak.uebernehmen(false).unwrap();
    let r = u.ak.uebernahme_rueckgaengig().unwrap();
    assert_eq!(r.neu, 1);
    assert!(u.basis.join("a.txt").is_file());
    assert!(!u.basis.join("b.txt").exists());
}

#[test]
fn art_wird_im_bericht_geliefert() {
    let mut u = umfeld();
    aenderungen_anlegen(&u);
    let b = u.ak.uebernehmen(false).unwrap();
    assert_eq!(
        b.eintraege
            .iter()
            .filter(|e| e.art == Art::Geloescht)
            .count(),
        1
    );
}

#[test]
fn diff_zaehler_zaehlt_plus_und_minus() {
    let u = umfeld();
    aenderungen_anlegen(&u);
    let z = u.ak.diff_zaehler(100).unwrap();
    assert_eq!(z["alt.txt"], (2, 1));
    assert_eq!(z["neu.txt"], (1, 0));
    assert_eq!(z["weg.txt"], (0, 1));
}
