//! Integrationstests fuer selektives Uebernehmen (Partial Apply: pro Datei und pro Hunk).

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::Duration;

use kalnor_arbeitskopie::{
    Arbeitskopie, ArbeitskopieFehler, Art, DiffZeile, Hunk, UebernahmeAuswahl, ZeilenArt,
    anwenden_geprueft,
};
use rustix::fs::{CWD, FileType, Mode, XattrFlags, mknodat, setxattr};

const SESSION: &str = "sess_fedcba9876543210fedcba9876543210";

struct Umfeld {
    _tmp: tempfile::TempDir,
    basis: PathBuf,
    ak: Arbeitskopie,
}

fn schreibe(pfad: &Path, inhalt: &[u8]) {
    if let Some(eltern) = pfad.parent() {
        fs::create_dir_all(eltern).unwrap();
    }
    fs::write(pfad, inhalt).unwrap();
}

fn whiteout(pfad: &Path) {
    if let Some(eltern) = pfad.parent() {
        fs::create_dir_all(eltern).unwrap();
    }
    mknodat(
        CWD,
        pfad,
        FileType::CharacterDevice,
        Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
}

fn opaque_markieren(ordner: &Path) {
    fs::create_dir_all(ordner).unwrap();
    setxattr(ordner, "user.overlay.opaque", b"y", XattrFlags::empty()).unwrap();
}

fn zwanzig_zeilen(zeile2: &str, zeile19: &str) -> String {
    let mut zeilen: Vec<String> = (1..=20).map(|i| format!("zeile-{i}")).collect();
    zeilen[1] = zeile2.to_owned();
    zeilen[18] = zeile19.to_owned();
    format!("{}\n", zeilen.join("\n"))
}

fn neues_umfeld() -> Umfeld {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    schreibe(&basis.join("a.txt"), b"alt-a\n");
    schreibe(&basis.join("b.txt"), b"alt-b\n");
    schreibe(&basis.join("weg.txt"), b"weg\n");
    schreibe(
        &basis.join("multi.txt"),
        zwanzig_zeilen("zeile-2", "zeile-19").as_bytes(),
    );
    schreibe(&basis.join("bin.dat"), &[0x00, 0xff, 0xfe, 0x01, 0x02]);
    let ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    Umfeld {
        _tmp: tmp,
        basis,
        ak,
    }
}

#[test]
fn einzeldatei_apply_laesst_rest_offen_und_schuetzt_andere_dateien() {
    let mut u = neues_umfeld();
    schreibe(&u.ak.oben().join("a.txt"), b"neu-a\n");
    schreibe(&u.ak.oben().join("neu.txt"), b"frisch\n");
    whiteout(&u.ak.oben().join("weg.txt"));

    let auswahl = UebernahmeAuswahl {
        dateien: vec!["a.txt".to_owned()],
        hunks: BTreeMap::new(),
    };
    let bericht = u.ak.uebernehmen_auswahl(false, None, &auswahl).unwrap();
    assert_eq!(
        (bericht.neu, bericht.geaendert, bericht.geloescht),
        (0, 1, 0)
    );
    assert!(bericht.teilweise);
    assert_eq!(bericht.verbleibend, 2);
    assert!(bericht.rueckgaengig_moeglich);

    // Nur a.txt im echten Ordner geaendert; neu.txt und weg.txt unveraendert.
    assert_eq!(
        fs::read_to_string(u.basis.join("a.txt")).unwrap(),
        "neu-a\n"
    );
    assert!(!u.basis.join("neu.txt").exists());
    assert!(u.basis.join("weg.txt").exists());

    // Verbleibender Diff enthaelt genau neu.txt und weg.txt, ohne Konflikt.
    let rest = u.ak.aenderungen().unwrap();
    let pfade: Vec<&str> = rest.eintraege.iter().map(|e| e.pfad.as_str()).collect();
    assert_eq!(pfade, vec!["neu.txt", "weg.txt"]);
    assert!(rest.eintraege.iter().all(|e| !e.konflikt));

    // Restliche Dateien uebernehmen -> Lauf ist komplett uebernommen.
    let rest_auswahl = UebernahmeAuswahl {
        dateien: vec!["neu.txt".to_owned(), "weg.txt".to_owned()],
        hunks: BTreeMap::new(),
    };
    let bericht2 =
        u.ak.uebernehmen_auswahl(false, None, &rest_auswahl)
            .unwrap();
    assert_eq!(
        (bericht2.neu, bericht2.geaendert, bericht2.geloescht),
        (1, 0, 1)
    );
    assert!(!bericht2.teilweise);
    assert_eq!(bericht2.verbleibend, 0);
    assert_eq!(
        fs::read_to_string(u.basis.join("neu.txt")).unwrap(),
        "frisch\n"
    );
    assert!(!u.basis.join("weg.txt").exists());
    assert!(u.ak.aenderungen().unwrap().eintraege.is_empty());
}

#[test]
fn verschobene_hunk_indizes_verwerfen_alte_freigabe_auch_mit_force() {
    let mut u = neues_umfeld();
    let pfad = Path::new("mehr.txt");
    let text = |eins: &str, zwanzig: &str, vierzig: &str| {
        let mut zeilen: Vec<_> = (1..=50).map(|i| format!("Zeile {i}")).collect();
        zeilen[0] = eins.into();
        zeilen[19] = zwanzig.into();
        zeilen[39] = vierzig.into();
        zeilen.join("\n")
    };
    let oben = text("alt", "neu", "neu");
    schreibe(&u.ak.oben().join(pfad), oben.as_bytes());
    schreibe(&u.basis.join(pfad), text("alt", "alt", "alt").as_bytes());
    let stand = u.ak.aenderungen().unwrap().stand;
    assert_eq!(u.ak.datei_diff(pfad).unwrap().hunks.len(), 2);
    let weiter = text("neu", "alt", "alt");
    schreibe(&u.basis.join(pfad), weiter.as_bytes());
    assert_eq!(u.ak.datei_diff(pfad).unwrap().hunks.len(), 3);
    let auswahl = |idx| UebernahmeAuswahl {
        dateien: Vec::new(),
        hunks: BTreeMap::from([("mehr.txt".to_owned(), vec![idx])]),
    };
    assert_eq!(
        u.ak.uebernehmen_auswahl(true, Some(&stand), &auswahl(0)),
        Err(ArbeitskopieFehler::StandAbweichend)
    );
    assert_eq!(fs::read_to_string(u.basis.join(pfad)).unwrap(), weiter);
    assert_eq!(fs::read_to_string(u.ak.oben().join(pfad)).unwrap(), oben);
    let aktuell = u.ak.aenderungen().unwrap().stand;
    u.ak.uebernehmen_auswahl(true, Some(&aktuell), &auswahl(1))
        .unwrap();
    assert_eq!(
        fs::read_to_string(u.basis.join(pfad)).unwrap(),
        text("neu", "neu", "alt")
    );
}

#[test]
fn einzel_hunk_apply_bei_mehreren_hunks_rest_diff_und_abschluss() {
    let mut u = neues_umfeld();
    let neu_inhalt = zwanzig_zeilen("NEU-2", "NEU-19");
    schreibe(&u.ak.oben().join("multi.txt"), neu_inhalt.as_bytes());

    let diff_vorher = u.ak.datei_diff(Path::new("multi.txt")).unwrap();
    assert_eq!(diff_vorher.hunks.len(), 2);
    assert_eq!(diff_vorher.hunks[0].index, 0);
    assert_eq!(diff_vorher.hunks[1].index, 1);

    let stat = u.ak.diff_statistik(100).unwrap();
    assert_eq!(stat["multi.txt"].hunks, 2);

    // Nur Hunk 0 uebernehmen.
    let auswahl0 = UebernahmeAuswahl {
        dateien: Vec::new(),
        hunks: BTreeMap::from([("multi.txt".to_owned(), vec![0])]),
    };
    let b0 = u.ak.uebernehmen_auswahl(false, None, &auswahl0).unwrap();
    assert_eq!((b0.neu, b0.geaendert, b0.geloescht), (0, 1, 0));
    assert!(b0.teilweise);
    assert_eq!(b0.verbleibend, 1);
    assert!(b0.rueckgaengig_moeglich);

    assert_eq!(
        fs::read_to_string(u.basis.join("multi.txt")).unwrap(),
        zwanzig_zeilen("NEU-2", "zeile-19")
    );

    // Rest-Diff zeigt genau den zweiten Hunk (jetzt als Index 0), ohne Konflikt.
    let rest = u.ak.aenderungen().unwrap();
    assert_eq!(rest.eintraege.len(), 1);
    assert_eq!(rest.eintraege[0].pfad, "multi.txt");
    assert!(!rest.eintraege[0].konflikt);

    let diff_rest = u.ak.datei_diff(Path::new("multi.txt")).unwrap();
    assert_eq!(diff_rest.hunks.len(), 1);
    assert_eq!(diff_rest.hunks[0].index, 0);
    assert!(
        diff_rest.hunks[0]
            .zeilen
            .iter()
            .any(|z| z.art == ZeilenArt::Hinzugefuegt && z.text == "NEU-19")
    );
    assert!(!diff_rest.hunks[0].zeilen.iter().any(|z| z.text == "NEU-2"));

    // Zweiten (verbleibenden) Hunk uebernehmen -> Datei stimmt mit oben ueberein und oben wird geleert.
    let auswahl1 = UebernahmeAuswahl {
        dateien: Vec::new(),
        hunks: BTreeMap::from([("multi.txt".to_owned(), vec![0])]),
    };
    let b1 = u.ak.uebernehmen_auswahl(false, None, &auswahl1).unwrap();
    assert!(!b1.teilweise);
    assert_eq!(b1.verbleibend, 0);
    assert_eq!(
        fs::read_to_string(u.basis.join("multi.txt")).unwrap(),
        neu_inhalt
    );
    assert!(!u.ak.oben().join("multi.txt").exists());
    assert!(u.ak.aenderungen().unwrap().eintraege.is_empty());
}

#[test]
fn partial_file_und_hunk_undo_stellt_vorzustand_wieder_her() {
    let mut u = neues_umfeld();
    let multi_neu = zwanzig_zeilen("NEU-2", "NEU-19");
    schreibe(&u.ak.oben().join("a.txt"), b"neu-a\n");
    schreibe(&u.ak.oben().join("multi.txt"), multi_neu.as_bytes());

    // 1. Teil-Datei-Uebernahme von a.txt (multi.txt bleibt offen) -> Undo.
    let auswahl_a = UebernahmeAuswahl {
        dateien: vec!["a.txt".to_owned()],
        hunks: BTreeMap::new(),
    };
    let ba = u.ak.uebernehmen_auswahl(false, None, &auswahl_a).unwrap();
    assert!(ba.teilweise);
    assert!(ba.rueckgaengig_moeglich);
    assert_eq!(
        fs::read_to_string(u.basis.join("a.txt")).unwrap(),
        "neu-a\n"
    );

    let undo_a = u.ak.uebernahme_rueckgaengig().unwrap();
    assert_eq!(undo_a.geaendert, 1);
    assert_eq!(
        fs::read_to_string(u.basis.join("a.txt")).unwrap(),
        "alt-a\n"
    );
    assert_eq!(
        fs::read_to_string(u.ak.oben().join("a.txt")).unwrap(),
        "neu-a\n"
    );
    let offen = u.ak.aenderungen().unwrap();
    assert_eq!(offen.eintraege.len(), 2);
    assert!(offen.eintraege.iter().all(|e| !e.konflikt));

    // 2. Teil-Hunk-Uebernahme von multi.txt Hunk 1 -> Undo stellt beide Hunks wieder her.
    let auswahl_h1 = UebernahmeAuswahl {
        dateien: Vec::new(),
        hunks: BTreeMap::from([("multi.txt".to_owned(), vec![1])]),
    };
    let bh = u.ak.uebernehmen_auswahl(false, None, &auswahl_h1).unwrap();
    assert!(bh.teilweise);
    assert!(bh.rueckgaengig_moeglich);
    assert_eq!(
        fs::read_to_string(u.basis.join("multi.txt")).unwrap(),
        zwanzig_zeilen("zeile-2", "NEU-19")
    );

    let undo_h = u.ak.uebernahme_rueckgaengig().unwrap();
    assert_eq!(undo_h.geaendert, 1);
    assert_eq!(
        fs::read_to_string(u.basis.join("multi.txt")).unwrap(),
        zwanzig_zeilen("zeile-2", "zeile-19")
    );
    let diff_wieder = u.ak.datei_diff(Path::new("multi.txt")).unwrap();
    assert_eq!(diff_wieder.hunks.len(), 2);
    assert!(
        u.ak.aenderungen()
            .unwrap()
            .eintraege
            .iter()
            .all(|e| !e.konflikt)
    );

    // 3. Nach manueller Bearbeitung in basis verweigert Undo mit RueckgaengigKonflikte.
    u.ak.uebernehmen_auswahl(false, None, &auswahl_h1).unwrap();
    fs::write(u.basis.join("multi.txt"), "manuell editiert\n").unwrap();
    assert!(matches!(
        u.ak.uebernahme_rueckgaengig(),
        Err(ArbeitskopieFehler::RueckgaengigKonflikte(p)) if p == vec!["multi.txt".to_owned()]
    ));
    assert_eq!(
        fs::read_to_string(u.basis.join("multi.txt")).unwrap(),
        "manuell editiert\n"
    );
}

#[test]
fn partial_undo_verweigert_bei_neuer_datei_in_oben() {
    let mut u = neues_umfeld();
    schreibe(&u.ak.oben().join("a.txt"), b"neu-a\n");
    schreibe(&u.ak.oben().join("b.txt"), b"neu-b\n");
    let auswahl = UebernahmeAuswahl {
        dateien: vec!["a.txt".to_owned()],
        hunks: BTreeMap::new(),
    };
    u.ak.uebernehmen_auswahl(false, None, &auswahl).unwrap();
    // Neuer Lauf schreibt weitere Datei in `oben`.
    schreibe(&u.ak.oben().join("spaeter.txt"), b"x\n");
    assert!(matches!(
        u.ak.uebernahme_rueckgaengig(),
        Err(ArbeitskopieFehler::KeinRueckgaengig(_))
    ));
    assert_eq!(
        fs::read_to_string(u.basis.join("a.txt")).unwrap(),
        "neu-a\n"
    );
}

#[test]
fn konflikt_ablehnung_und_unbeteiligter_konflikt_bleibt_erhalten() {
    let mut u = neues_umfeld();
    schreibe(&u.ak.oben().join("a.txt"), b"neu-a\n");
    schreibe(
        &u.ak.oben().join("multi.txt"),
        zwanzig_zeilen("NEU-2", "NEU-19").as_bytes(),
    );

    // Externe Bearbeitung an multi.txt nach Anlage der Arbeitskopie.
    std::thread::sleep(Duration::from_millis(20));
    schreibe(
        &u.basis.join("multi.txt"),
        zwanzig_zeilen("MENSCH-2", "zeile-19").as_bytes(),
    );

    // Hunk-Apply auf multi.txt scheitert am Konflikt ohne force_conflicts.
    let auswahl_konflikt = UebernahmeAuswahl {
        dateien: Vec::new(),
        hunks: BTreeMap::from([("multi.txt".to_owned(), vec![0])]),
    };
    assert!(matches!(
        u.ak.uebernehmen_auswahl(false, None, &auswahl_konflikt),
        Err(ArbeitskopieFehler::Konflikte(p)) if p == vec!["multi.txt".to_owned()]
    ));
    assert_eq!(
        fs::read_to_string(u.basis.join("multi.txt")).unwrap(),
        zwanzig_zeilen("MENSCH-2", "zeile-19")
    );

    // Unbeteiligte Datei a.txt laesst sich trotzdem sauber uebernehmen.
    let auswahl_a = UebernahmeAuswahl {
        dateien: vec!["a.txt".to_owned()],
        hunks: BTreeMap::new(),
    };
    let ba = u.ak.uebernehmen_auswahl(false, None, &auswahl_a).unwrap();
    assert!(ba.teilweise);
    assert_eq!(
        fs::read_to_string(u.basis.join("a.txt")).unwrap(),
        "neu-a\n"
    );

    // Kritisch: Konflikt auf multi.txt darf durch die Teiluebernahme von a.txt NICHT verschwinden!
    let rest = u.ak.aenderungen().unwrap();
    let multi = rest
        .eintraege
        .iter()
        .find(|e| e.pfad == "multi.txt")
        .unwrap();
    assert!(
        multi.konflikt,
        "Konflikt auf unbeteiligter Datei muss bleiben"
    );
}

#[test]
fn path_traversal_und_ungueltige_auswahl_werden_abgelehnt() {
    let mut u = neues_umfeld();
    schreibe(&u.ak.oben().join("a.txt"), b"neu-a\n");
    symlink("/etc/passwd", u.ak.oben().join("link.txt")).unwrap();

    // Leere Auswahl
    assert!(matches!(
        u.ak.uebernehmen_auswahl(false, None, &UebernahmeAuswahl::default()),
        Err(ArbeitskopieFehler::Bedienung(_))
    ));

    // Path-Traversal, absolute Pfade, NUL, .git, unbekannte Pfade, gesperrter Symlink
    for boese in [
        "../etc/passwd",
        "/etc/passwd",
        "sub/../../etc/passwd",
        "a//b.txt",
        "./a.txt",
        "a.txt/",
        "a\0.txt",
        ".git/config",
        "nicht-im-diff.txt",
        "link.txt",
    ] {
        let auswahl_datei = UebernahmeAuswahl {
            dateien: vec![boese.to_owned()],
            hunks: BTreeMap::new(),
        };
        assert!(
            matches!(
                u.ak.uebernehmen_auswahl(false, None, &auswahl_datei),
                Err(ArbeitskopieFehler::Bedienung(_))
            ),
            "Datei-Pfad haette abgelehnt werden muessen: {boese:?}"
        );
        let auswahl_hunk = UebernahmeAuswahl {
            dateien: Vec::new(),
            hunks: BTreeMap::from([(boese.to_owned(), vec![0])]),
        };
        assert!(
            matches!(
                u.ak.uebernehmen_auswahl(false, None, &auswahl_hunk),
                Err(ArbeitskopieFehler::Bedienung(_))
            ),
            "Hunk-Pfad haette abgelehnt werden muessen: {boese:?}"
        );
    }

    // Doppelangabe (Datei + Hunk fuer denselben Pfad) und leere Hunk-Liste
    let doppelt = UebernahmeAuswahl {
        dateien: vec!["a.txt".to_owned()],
        hunks: BTreeMap::from([("a.txt".to_owned(), vec![0])]),
    };
    assert!(matches!(
        u.ak.uebernehmen_auswahl(false, None, &doppelt),
        Err(ArbeitskopieFehler::Bedienung(_))
    ));
    let leer_hunks = UebernahmeAuswahl {
        dateien: Vec::new(),
        hunks: BTreeMap::from([("a.txt".to_owned(), Vec::new())]),
    };
    assert!(matches!(
        u.ak.uebernehmen_auswahl(false, None, &leer_hunks),
        Err(ArbeitskopieFehler::Bedienung(_))
    ));

    // Basis wurde bei keinem der Fehlversuche veraendert.
    assert_eq!(
        fs::read_to_string(u.basis.join("a.txt")).unwrap(),
        "alt-a\n"
    );
}

#[test]
fn unbekannter_hunk_index_binaer_neu_und_geloescht_hunk_abgelehnt() {
    let mut u = neues_umfeld();
    schreibe(
        &u.ak.oben().join("multi.txt"),
        zwanzig_zeilen("NEU-2", "NEU-19").as_bytes(),
    );
    schreibe(&u.ak.oben().join("bin.dat"), &[0x00, 0xff, 0xaa, 0xbb]);
    schreibe(&u.ak.oben().join("neu.txt"), b"neu\n");
    whiteout(&u.ak.oben().join("weg.txt"));

    // Unbekannter Hunk-Index (vorhanden: 0..2)
    let unbekannt = UebernahmeAuswahl {
        dateien: Vec::new(),
        hunks: BTreeMap::from([("multi.txt".to_owned(), vec![2])]),
    };
    let err =
        u.ak.uebernehmen_auswahl(false, None, &unbekannt)
            .unwrap_err();
    assert!(
        matches!(&err, ArbeitskopieFehler::Bedienung(m) if m.contains("unbekannter Hunk-Index")),
        "{err:?}"
    );

    // Binaerdatei als Hunk abgelehnt, als ganze Datei erlaubt
    let binaer_hunk = UebernahmeAuswahl {
        dateien: Vec::new(),
        hunks: BTreeMap::from([("bin.dat".to_owned(), vec![0])]),
    };
    let err_bin =
        u.ak.uebernehmen_auswahl(false, None, &binaer_hunk)
            .unwrap_err();
    assert!(
        matches!(&err_bin, ArbeitskopieFehler::Bedienung(m) if m.contains("Binärdateien")),
        "{err_bin:?}"
    );
    let binaer_datei = UebernahmeAuswahl {
        dateien: vec!["bin.dat".to_owned()],
        hunks: BTreeMap::new(),
    };
    u.ak.uebernehmen_auswahl(false, None, &binaer_datei)
        .unwrap();
    assert_eq!(
        fs::read(u.basis.join("bin.dat")).unwrap(),
        vec![0x00, 0xff, 0xaa, 0xbb]
    );

    // Neue Datei als Hunk abgelehnt
    let neu_hunk = UebernahmeAuswahl {
        dateien: Vec::new(),
        hunks: BTreeMap::from([("neu.txt".to_owned(), vec![0])]),
    };
    let err_neu =
        u.ak.uebernehmen_auswahl(false, None, &neu_hunk)
            .unwrap_err();
    assert!(
        matches!(&err_neu, ArbeitskopieFehler::Bedienung(m) if m.contains("neue Dateien")),
        "{err_neu:?}"
    );

    // Geloeschte Datei als Hunk abgelehnt
    let weg_hunk = UebernahmeAuswahl {
        dateien: Vec::new(),
        hunks: BTreeMap::from([("weg.txt".to_owned(), vec![0])]),
    };
    let err_weg =
        u.ak.uebernehmen_auswahl(false, None, &weg_hunk)
            .unwrap_err();
    assert!(
        matches!(&err_weg, ArbeitskopieFehler::Bedienung(m) if m.contains("gelöschte Dateien")),
        "{err_weg:?}"
    );
}

#[test]
fn anwenden_geprueft_lehnt_kontext_abweichung_und_ueberlappung_ab() {
    let hunk = Hunk {
        index: 0,
        alt_start: 1,
        neu_start: 1,
        zeilen: vec![
            DiffZeile {
                art: ZeilenArt::Kontext,
                text: "a".to_owned(),
            },
            DiffZeile {
                art: ZeilenArt::Entfernt,
                text: "b".to_owned(),
            },
            DiffZeile {
                art: ZeilenArt::Hinzugefuegt,
                text: "X".to_owned(),
            },
            DiffZeile {
                art: ZeilenArt::Kontext,
                text: "c".to_owned(),
            },
        ],
    };
    assert_eq!(
        anwenden_geprueft("a\nb\nc\n", std::slice::from_ref(&hunk), true).unwrap(),
        "a\nX\nc\n"
    );
    // Abweichender Kontext wird streng abgelehnt.
    assert!(anwenden_geprueft("a\nANDERS\nc\n", std::slice::from_ref(&hunk), true).is_err());
    // Zu kurze Datei wird abgelehnt.
    assert!(anwenden_geprueft("a\nb\n", std::slice::from_ref(&hunk), true).is_err());
    // Ueberlappende Hunks werden abgelehnt.
    assert!(anwenden_geprueft("a\nb\nc\n", &[hunk.clone(), hunk], true).is_err());
    // Ungueltige Startzeile 0 wird abgelehnt.
    let null_hunk = Hunk {
        index: 0,
        alt_start: 0,
        neu_start: 1,
        zeilen: Vec::new(),
    };
    assert!(anwenden_geprueft("a\n", &[null_hunk], true).is_err());
}

#[test]
fn partial_apply_im_opaken_ordner_behaelt_rest_loeschungen_und_undo() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    schreibe(&basis.join("opak/alt1.txt"), b"1\n");
    schreibe(&basis.join("opak/alt2.txt"), b"2\n");
    let mut ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    opaque_markieren(&ak.oben().join("opak"));
    schreibe(&ak.oben().join("opak/neu.txt"), b"neu\n");

    // Nur opak/neu.txt uebernehmen; alt1.txt und alt2.txt bleiben als geloescht offen.
    let auswahl = UebernahmeAuswahl {
        dateien: vec!["opak/neu.txt".to_owned()],
        hunks: BTreeMap::new(),
    };
    let b = ak.uebernehmen_auswahl(false, None, &auswahl).unwrap();
    assert!(b.teilweise);
    assert_eq!(b.verbleibend, 2);
    assert_eq!(
        fs::read_to_string(basis.join("opak/neu.txt")).unwrap(),
        "neu\n"
    );

    let rest = ak.aenderungen().unwrap();
    let rest_pfade: Vec<(&str, Art)> = rest
        .eintraege
        .iter()
        .map(|e| (e.pfad.as_str(), e.art))
        .collect();
    assert_eq!(
        rest_pfade,
        vec![
            ("opak/alt1.txt", Art::Geloescht),
            ("opak/alt2.txt", Art::Geloescht),
        ]
    );

    // Undo macht opak/neu.txt rueckgaengig und stellt alle 3 Eintraege wieder her.
    ak.uebernahme_rueckgaengig().unwrap();
    assert!(!basis.join("opak/neu.txt").exists());
    let wieder = ak.aenderungen().unwrap();
    assert_eq!(wieder.eintraege.len(), 3);
}

#[test]
fn hunk_apply_erhaelt_rechte_aenderung_offen_wenn_rechte_abweichen() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    schreibe(&basis.join("a.txt"), b"alt-a\n");
    fs::set_permissions(basis.join("a.txt"), fs::Permissions::from_mode(0o644)).unwrap();
    let mut ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    schreibe(&ak.oben().join("a.txt"), b"neu-a\n");
    fs::set_permissions(ak.oben().join("a.txt"), fs::Permissions::from_mode(0o755)).unwrap();

    // Hunk 0 anwenden: Inhalt wird uebernommen, Rechte bleiben 0644 -> Rechteaenderung bleibt offen.
    let auswahl = UebernahmeAuswahl {
        dateien: Vec::new(),
        hunks: BTreeMap::from([("a.txt".to_owned(), vec![0])]),
    };
    let b = ak.uebernehmen_auswahl(false, None, &auswahl).unwrap();
    assert!(b.teilweise);
    assert_eq!(b.verbleibend, 1);
    assert_eq!(fs::read_to_string(basis.join("a.txt")).unwrap(), "neu-a\n");
    assert_eq!(
        fs::metadata(basis.join("a.txt"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o644
    );

    // Vollstaendige Dateiuebernahme uebernimmt dann auch die 0755-Rechte.
    let voll = UebernahmeAuswahl {
        dateien: vec!["a.txt".to_owned()],
        hunks: BTreeMap::new(),
    };
    let b2 = ak.uebernehmen_auswahl(false, None, &voll).unwrap();
    assert!(!b2.teilweise);
    assert_eq!(
        fs::metadata(basis.join("a.txt"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
}
