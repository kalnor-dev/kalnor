#![cfg(target_os = "linux")]

//! Regressionstests der Haertung (Sicherheitsreview vom 2026-11-12).
//!
//! Jeder Test baut den Angriffsbaum des Reviews nach und prueft, dass nichts
//! ausserhalb von `basis` gelesen, veraendert oder geloescht wird.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant, SystemTime};

use kalnor_arbeitskopie::{
    Arbeitskopie, ArbeitskopieFehler, Art, DiffErgebnis, LeseErgebnis, Typ, anwenden, diff,
    ordner_lies_datei, ordner_liste_html,
};
use rustix::fs::{
    CWD, FileType, Mode, OFlags, RenameFlags, XattrFlags, mkdirat, mknodat, open, openat,
    renameat_with, setxattr,
};

const SESSION: &str = "sess_0123456789abcdef0123456789abcdef";

fn schreibe(pfad: &Path, inhalt: &str) {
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

fn opaque(pfad: &Path) {
    fs::create_dir_all(pfad).unwrap();
    setxattr(pfad, "user.overlay.opaque", b"y", XattrFlags::empty()).unwrap();
}

fn git_verfuegbar() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok()
}

fn git_init(ordner: &Path) {
    let status = std::process::Command::new("git")
        .arg("init")
        .arg("-q")
        .arg(ordner)
        .status()
        .unwrap();
    assert!(status.success());
}

/// Alle Pfade samt Art und Inhalt (Dateien) unterhalb von `wurzel`.
fn baum(wurzel: &Path) -> BTreeMap<PathBuf, String> {
    let mut karte = BTreeMap::new();
    baum_rek(wurzel, wurzel, &mut karte);
    karte
}

fn baum_rek(ordner: &Path, wurzel: &Path, karte: &mut BTreeMap<PathBuf, String>) {
    for eintrag in fs::read_dir(ordner).unwrap() {
        let eintrag = eintrag.unwrap();
        let meta = fs::symlink_metadata(eintrag.path()).unwrap();
        let relativ = eintrag.path().strip_prefix(wurzel).unwrap().to_path_buf();
        if meta.file_type().is_symlink() {
            karte.insert(
                relativ,
                format!("link:{:?}", fs::read_link(eintrag.path()).unwrap()),
            );
        } else if meta.is_dir() {
            karte.insert(relativ, "ordner".to_owned());
            baum_rek(&eintrag.path(), wurzel, karte);
        } else {
            karte.insert(
                relativ,
                format!(
                    "datei:{}",
                    fs::read_to_string(eintrag.path()).unwrap_or_default()
                ),
            );
        }
    }
}

struct Umgebung {
    _tmp: tempfile::TempDir,
    wurzel: PathBuf,
    basis: PathBuf,
    aussen: PathBuf,
}

/// Wurzel mit `basis` (echter Ordner) und `aussen/.ssh/id_rsa` (Geheimnis).
fn umgebung() -> Umgebung {
    let tmp = tempfile::tempdir().unwrap();
    let wurzel = tmp.path().to_path_buf();
    let basis = wurzel.join("basis");
    let aussen = wurzel.join("home");
    fs::create_dir_all(&basis).unwrap();
    schreibe(&aussen.join(".ssh/id_rsa"), "GEHEIM");
    Umgebung {
        _tmp: tmp,
        wurzel,
        basis,
        aussen,
    }
}

fn anlegen(umgebung: &Umgebung) -> Arbeitskopie {
    Arbeitskopie::anlegen(&umgebung.wurzel.join("daten"), SESSION, &umgebung.basis).unwrap()
}

fn eintrag(ak: &Arbeitskopie, pfad: &str) -> kalnor_arbeitskopie::Eintrag {
    ak.aenderungen()
        .unwrap()
        .eintraege
        .into_iter()
        .find(|eintrag| eintrag.pfad == pfad)
        .unwrap_or_else(|| panic!("kein Eintrag fuer {pfad}"))
}

// ---------------------------------------------------------------- Befund 1

#[test]
fn uebernehmen_lehnt_symlink_mit_punktpunkt_ueber_neuen_symlink_ab() {
    let u = umgebung();
    let mut ak = anlegen(&u);
    // Angriffsbaum: p/q/b -> ../.. und a -> p/q/b/../..
    fs::create_dir_all(ak.oben().join("p/q")).unwrap();
    symlink("../..", ak.oben().join("p/q/b")).unwrap();
    symlink("p/q/b/../..", ak.oben().join("a")).unwrap();

    let aenderungen = ak.aenderungen().unwrap();
    assert!(
        aenderungen
            .eintraege
            .iter()
            .all(|e| e.gesperrt && e.typ == Typ::Symlink),
        "Symlinks sind immer gesperrt: {:?}",
        aenderungen.eintraege
    );
    assert_eq!(
        eintrag(&ak, "a").gesperrt_grund.as_deref(),
        Some("Symlinks werden nicht übernommen")
    );

    let bericht = ak.uebernehmen(false).unwrap();
    assert_eq!(bericht.neu, 0);
    assert_eq!(bericht.gesperrt_uebersprungen, 2);
    assert!(fs::symlink_metadata(u.basis.join("a")).is_err());
    assert!(fs::symlink_metadata(u.basis.join("p")).is_err());

    // Zweiter Schritt des Angriffs: Diff und Loeschmarke durch "a".
    fs::remove_dir_all(ak.oben()).unwrap();
    fs::create_dir_all(ak.oben()).unwrap();
    schreibe(&ak.oben().join("a/.ssh/id_rsa"), "x");
    assert!(ak.datei_diff(Path::new("a/.ssh/id_rsa")).is_ok_and(|d| {
        d.hunks
            .iter()
            .flat_map(|h| &h.zeilen)
            .all(|z| !z.text.contains("GEHEIM"))
    }));
    fs::remove_file(ak.oben().join("a/.ssh/id_rsa")).unwrap();
    whiteout(&ak.oben().join("a/.ssh/id_rsa"));
    ak.uebernehmen(false).unwrap();
    assert_eq!(
        fs::read_to_string(u.aussen.join(".ssh/id_rsa")).unwrap(),
        "GEHEIM"
    );
}

#[test]
fn symlinks_werden_nie_uebernommen_auch_nicht_nach_innen() {
    let u = umgebung();
    schreibe(&u.basis.join("ziel.txt"), "z");
    let mut ak = anlegen(&u);
    symlink("ziel.txt", ak.oben().join("innen")).unwrap();
    symlink("/etc/passwd", ak.oben().join("absolut")).unwrap();
    let innen = eintrag(&ak, "innen");
    assert!(innen.gesperrt);
    assert_eq!(innen.typ, Typ::Symlink);
    ak.uebernehmen(false).unwrap();
    assert!(fs::symlink_metadata(u.basis.join("innen")).is_err());
    assert!(fs::symlink_metadata(u.basis.join("absolut")).is_err());
}

// ---------------------------------------------------------------- Befund 2

#[test]
fn loeschung_unter_symlink_in_basis_bleibt_aussen_folgenlos() {
    // (a) Loeschmarke unter einem Symlink im echten Baum.
    let u = umgebung();
    symlink(&u.aussen, u.basis.join("a")).unwrap();
    let mut ak = anlegen(&u);
    whiteout(&ak.oben().join("a/.ssh/id_rsa"));
    let e = eintrag(&ak, "a/.ssh/id_rsa");
    assert!(e.gesperrt, "Loeschmarke unter Symlink ist gesperrt: {e:?}");
    ak.uebernehmen(false).unwrap();
    assert!(u.aussen.join(".ssh/id_rsa").exists());
    assert!(
        fs::symlink_metadata(u.basis.join("a"))
            .unwrap()
            .is_symlink()
    );
}

#[test]
fn opaker_ordner_ueber_symlink_in_basis_loescht_nichts_aussen() {
    // (b) rm x; mkdir x mit x -> ~/.ssh im echten Baum.
    let u = umgebung();
    symlink(u.aussen.join(".ssh"), u.basis.join("x")).unwrap();
    let mut ak = anlegen(&u);
    opaque(&ak.oben().join("x"));
    schreibe(&ak.oben().join("x/neu.txt"), "n");

    let aenderungen = ak.aenderungen().unwrap();
    assert!(
        aenderungen.eintraege.iter().all(|e| e.gesperrt),
        "alles unter dem Symlink ist gesperrt: {:?}",
        aenderungen.eintraege
    );
    assert!(
        aenderungen
            .eintraege
            .iter()
            .all(|e| e.art != Art::Geloescht || e.gesperrt)
    );
    let bericht = ak.uebernehmen(false).unwrap();
    assert_eq!(bericht.geloescht, 0);
    assert_eq!(bericht.neu, 0);
    assert!(u.aussen.join(".ssh/id_rsa").exists());
    assert!(!u.aussen.join(".ssh/neu.txt").exists());
}

// ---------------------------------------------------------------- Befund 3

fn wettlauf(
    lesen: impl Fn() -> Option<Vec<u8>> + Send + 'static,
    oben: PathBuf,
    aussen: PathBuf,
) -> (u64, bool) {
    let mut harmlos = 0_u64;
    fs::create_dir_all(oben.join("echt")).unwrap();
    fs::write(oben.join("echt/id_rsa"), "harmlos").unwrap();
    symlink(aussen.join(".ssh"), oben.join("boese")).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = Arc::clone(&stop);
    let umschalter = std::thread::spawn(move || {
        let tausche = |von: &str, nach: &str| {
            let _ = renameat_with(
                CWD,
                oben.join(von),
                CWD,
                oben.join(nach),
                RenameFlags::empty(),
            );
        };
        while !stop2.load(Ordering::Relaxed) {
            tausche("echt", "a");
            tausche("a", "echt");
            tausche("boese", "a");
            tausche("a", "boese");
        }
    });
    let ende = Instant::now() + Duration::from_secs(2);
    let mut versuche = 0_u64;
    let mut geheim = false;
    while Instant::now() < ende {
        versuche += 1;
        match lesen().as_deref() {
            Some(b"GEHEIM") => {
                geheim = true;
                break;
            }
            Some(b"harmlos") => harmlos += 1,
            _ => {}
        }
    }
    stop.store(true, Ordering::Relaxed);
    umschalter.join().unwrap();
    assert!(harmlos > 0, "Test prueft nichts: nie harmlos gelesen");
    (versuche, geheim)
}

#[test]
fn lies_datei_wettlauf_ordner_gegen_symlink() {
    let u = umgebung();
    let ak = Arc::new(anlegen(&u));
    let ak2 = Arc::clone(&ak);
    let (versuche, geheim) = wettlauf(
        move || match ak2.lies_datei(Path::new("a/id_rsa"), 100) {
            Ok(LeseErgebnis::Gefunden(inhalt)) => Some(inhalt),
            _ => None,
        },
        ak.oben().to_path_buf(),
        u.aussen.clone(),
    );
    assert!(!geheim, "Inhalt von ausserhalb gelesen");
    assert!(versuche > 100, "zu wenige Versuche: {versuche}");
}

#[test]
fn ordner_lies_datei_wettlauf_ordner_gegen_symlink() {
    let u = umgebung();
    let wurzel = u.wurzel.join("projekt");
    fs::create_dir_all(&wurzel).unwrap();
    let wurzel2 = wurzel.clone();
    let (versuche, geheim) = wettlauf(
        move || match ordner_lies_datei(&wurzel2, Path::new("a/id_rsa"), 100) {
            Ok(LeseErgebnis::Gefunden(inhalt)) => Some(inhalt),
            _ => None,
        },
        wurzel,
        u.aussen.clone(),
    );
    assert!(!geheim, "Inhalt von ausserhalb gelesen");
    assert!(versuche > 100, "zu wenige Versuche: {versuche}");
}

// ---------------------------------------------------------------- Befund 4

#[test]
fn datei_diff_viele_zeilen_bleibt_unter_speichergrenze() {
    let u = umgebung();
    let ak = anlegen(&u);
    // 200 000 Leerzeilen (200 KB, unter 256 KiB).
    fs::write(ak.oben().join("n.txt"), "\n".repeat(200_000)).unwrap();
    let start = Instant::now();
    let d = ak.datei_diff(Path::new("n.txt")).unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
    assert!(!d.zu_gross && !d.binaer);
    assert_eq!(anwenden("", &d.hunks, true), "\n".repeat(200_000));

    // Grosse, vollstaendig verschiedene Seiten: Rueckfall auf Ersetzung.
    let alt = "\n".repeat(100_000);
    let neu = "x\n".repeat(100_000);
    let start = Instant::now();
    match diff(alt.as_bytes(), neu.as_bytes()) {
        DiffErgebnis::Hunks(hunks) => assert_eq!(anwenden(&alt, &hunks, true), neu),
        _ => panic!("erwartet Hunks"),
    }
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
}

// ---------------------------------------------------------------- Befund 5

#[test]
fn aenderungen_mit_sparse_riesendatei() {
    let u = umgebung();
    schreibe(&u.basis.join("README"), "r");
    let mut ak = anlegen(&u);
    let datei = fs::File::create(ak.oben().join("README")).unwrap();
    if datei.set_len(1 << 36).is_err() {
        return; // Dateisystem ohne grosse Sparse-Dateien
    }
    drop(datei);
    let start = Instant::now();
    let e = eintrag(&ak, "README");
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(e.gesperrt, "Dateien ueber 1 GiB sind gesperrt");
    assert_eq!(e.groesse, 1 << 36);
    let d = ak.datei_diff(Path::new("README")).unwrap();
    assert!(d.zu_gross);
    let bericht = ak.uebernehmen(false).unwrap();
    assert_eq!(bericht.geaendert, 0);
    assert_eq!(fs::read_to_string(u.basis.join("README")).unwrap(), "r");
}

// ---------------------------------------------------------------- Befund 6

#[test]
fn whiteout_auf_ordner_mit_verschachteltem_git_ist_gesperrt() {
    let u = umgebung();
    fs::create_dir_all(u.basis.join("sub/.git")).unwrap();
    schreibe(&u.basis.join("sub/.git/HEAD"), "ref");
    schreibe(&u.basis.join("sub/code.txt"), "c");
    schreibe(&u.basis.join("sub2/.git/HEAD"), "ref");
    schreibe(&u.basis.join("frei/a.txt"), "a");
    schreibe(&u.basis.join("frei/tief/b.txt"), "b");
    let mut ak = anlegen(&u);
    whiteout(&ak.oben().join("sub"));
    opaque(&ak.oben().join("sub2"));
    whiteout(&ak.oben().join("frei"));

    let sub = eintrag(&ak, "sub");
    assert_eq!(sub.art, Art::Geloescht);
    assert_eq!(sub.typ, Typ::Ordner);
    assert!(sub.gesperrt, "verschachteltes .git sperrt: {sub:?}");
    assert!(eintrag(&ak, "sub2/.git").gesperrt);
    let frei = eintrag(&ak, "frei");
    assert_eq!(frei.typ, Typ::Ordner);
    assert_eq!(frei.dateien, Some(2));
    assert!(!frei.gesperrt);

    ak.uebernehmen(false).unwrap();
    assert!(u.basis.join("sub/.git/HEAD").exists());
    assert!(u.basis.join("sub2/.git/HEAD").exists());
    assert!(!u.basis.join("frei").exists());
}

#[test]
fn ordnerersatz_und_whiteout_schuetzen_ignorierte_nachfahren() {
    for mit_git in [true, false] {
        for ersetzen in [true, false] {
            let u = umgebung();
            let geschuetzt = if mit_git {
                git_init(&u.basis);
                schreibe(&u.basis.join(".gitignore"), "lokal.db\n");
                "projekt/tief/lokal.db"
            } else {
                schreibe(&u.basis.join("projekt/tief/Cargo.toml"), "[workspace]\n");
                "projekt/tief/target/lokal.db"
            };
            schreibe(&u.basis.join(geschuetzt), "lokale Daten");
            schreibe(&u.basis.join("projekt/code.rs"), "alter Code");
            let vorher = baum(&u.basis.join("projekt"));
            let mut ak = anlegen(&u);
            if ersetzen {
                schreibe(&ak.oben().join("projekt"), "Ersatz");
            } else {
                whiteout(&ak.oben().join("projekt"));
            }
            // Ein aehnlicher Praefix darf nicht mitgesperrt werden.
            schreibe(&ak.oben().join("projekt2"), "frei");
            let e = eintrag(&ak, "projekt");
            assert!(e.gesperrt && !e.ignoriert, "{e:?}");
            assert!(e.gesperrt_grund.unwrap().contains("ignoriert"));
            let bericht = ak.uebernehmen(true).unwrap();
            assert_eq!(bericht.gesperrt_uebersprungen, 1);
            assert_eq!(bericht.neu, 1);
            assert_eq!(baum(&u.basis.join("projekt")), vorher);
            assert_eq!(
                fs::read_to_string(u.basis.join("projekt2")).unwrap(),
                "frei"
            );
            assert!(eintrag(&ak, "projekt").gesperrt);
        }
    }
}

#[test]
fn opaker_ordner_und_ersatz_schuetzen_gesperrte_nachfahren() {
    let u = umgebung();
    schreibe(&u.basis.join("d/ersatz/code"), "intakt");
    schreibe(&u.basis.join("d/weg/code"), "intakt");
    symlink(&u.aussen, u.basis.join("d/ersatz/link")).unwrap();
    fs::write(
        u.basis.join("d/weg").join(OsStr::from_bytes(b"\xff")),
        "lokal",
    )
    .unwrap();
    let vorher = baum(&u.basis);
    let mut ak = anlegen(&u);
    opaque(&ak.oben().join("d"));
    schreibe(&ak.oben().join("d/ersatz"), "Ersatz");
    assert!(eintrag(&ak, "d/ersatz").gesperrt);
    assert!(eintrag(&ak, "d/weg").gesperrt);
    assert_eq!(ak.uebernehmen(true).unwrap().gesperrt_uebersprungen, 2);
    assert_eq!(baum(&u.basis), vorher);
}

#[test]
fn geloeschter_ordner_konflikt_ueber_juengste_aenderung_der_nachfahren() {
    let u = umgebung();
    schreibe(&u.basis.join("d/tief/x.txt"), "alt");
    let mut ak = anlegen(&u);
    whiteout(&ak.oben().join("d"));
    assert!(!eintrag(&ak, "d").konflikt);

    // Der Mensch aendert parallel eine Datei tief im Ordner.
    std::thread::sleep(Duration::from_millis(20));
    schreibe(&u.basis.join("d/tief/x.txt"), "mensch");
    let e = eintrag(&ak, "d");
    assert!(e.konflikt, "Nachfahre jung geaendert: {e:?}");
    assert!(matches!(
        ak.uebernehmen(false),
        Err(ArbeitskopieFehler::Konflikte(_))
    ));
    assert!(u.basis.join("d/tief/x.txt").exists());
}

// ---------------------------------------------------------------- Befund 7

#[test]
fn uebernehmen_verweigert_bei_abgeschnitten() {
    let u = umgebung();
    let mut ak = anlegen(&u);
    for i in 0..5001 {
        schreibe(&ak.oben().join(format!("aaa/f{i:05}.txt")), "x");
    }
    schreibe(&ak.oben().join("src/boese.rs"), "unsichtbar");
    let a = ak.aenderungen().unwrap();
    assert!(a.abgeschnitten);
    assert_eq!(a.eintraege.len(), 5000);
    assert_eq!(a.gesamt, 5002);
    assert_eq!(a.zusammenfassung.neu, 5002, "Zusammenfassung zaehlt alle");
    assert!(matches!(
        ak.uebernehmen(false),
        Err(ArbeitskopieFehler::Abgeschnitten { .. })
    ));
    assert!(fs::read_dir(&u.basis).unwrap().next().is_none());
}

// ---------------------------------------------------------------- Befund 8

#[test]
fn liste_html_symlink_zyklus_terminiert_schnell() {
    let u = umgebung();
    let ak = anlegen(&u);
    for i in 0..6 {
        symlink(".", ak.oben().join(format!("l{i}"))).unwrap();
    }
    schreibe(&ak.oben().join("index.html"), "x");
    let start = Instant::now();
    let liste = ak.liste_html(8, 10).unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(liste, vec!["index.html"]);
}

// ---------------------------------------------------------------- Befund 9

#[test]
fn datei_ersetzt_ordner_und_umgekehrt() {
    let u = umgebung();
    schreibe(&u.basis.join("f"), "datei");
    schreibe(&u.basis.join("g"), "g");
    schreibe(&u.basis.join("d/x"), "x");
    schreibe(&u.basis.join("d/y/z"), "z");
    let mut ak = anlegen(&u);
    // Ordner ersetzt Datei (opak) ...
    opaque(&ak.oben().join("f"));
    schreibe(&ak.oben().join("f/kind"), "k");
    // ... Datei ersetzt Ordner ...
    schreibe(&ak.oben().join("d"), "jetzt datei");
    // ... und eine Loeschung daneben.
    whiteout(&ak.oben().join("g"));

    let d = eintrag(&ak, "d");
    assert_eq!(d.typ, Typ::Datei);
    assert_eq!(d.dateien, Some(2));
    let f = eintrag(&ak, "f");
    assert_eq!(f.art, Art::Geloescht);
    assert_eq!(f.typ, Typ::Datei);

    let bericht = ak.uebernehmen(false).unwrap();
    assert_eq!(bericht.gesperrt_uebersprungen, 0);
    assert!(u.basis.join("f").is_dir());
    assert_eq!(fs::read_to_string(u.basis.join("f/kind")).unwrap(), "k");
    assert_eq!(
        fs::read_to_string(u.basis.join("d")).unwrap(),
        "jetzt datei"
    );
    assert!(!u.basis.join("g").exists());
    // Danach ist nichts mehr offen.
    assert!(ak.aenderungen().unwrap().eintraege.is_empty());
}

// --------------------------------------------------------------- Befund 10

#[test]
fn opaker_ordner_ohne_basis_gegenstueck() {
    let u = umgebung();
    schreibe(&u.basis.join("datei"), "d");
    let mut ak = anlegen(&u);
    opaque(&ak.oben().join("neu"));
    schreibe(&ak.oben().join("neu/a.html"), "a");
    opaque(&ak.oben().join("datei"));
    schreibe(&ak.oben().join("datei/b.html"), "b");

    assert_eq!(eintrag(&ak, "neu/a.html").art, Art::Neu);
    assert!(
        ak.liste_html(3, 10)
            .unwrap()
            .contains(&"neu/a.html".to_owned())
    );
    assert_eq!(
        ak.datei_diff(Path::new("neu/a.html")).unwrap().art,
        Art::Neu
    );
    ak.uebernehmen(false).unwrap();
    assert_eq!(fs::read_to_string(u.basis.join("neu/a.html")).unwrap(), "a");
    assert_eq!(
        fs::read_to_string(u.basis.join("datei/b.html")).unwrap(),
        "b"
    );
}

// --------------------------------------------------------------- Befund 11

#[test]
fn verwerfen_bei_tiefe_ueber_path_max() {
    let u = umgebung();
    let ak = anlegen(&u);
    // 5000 Ebenen "aaa" (>> PATH_MAX) ueber eine Deskriptor-Kette anlegen.
    let mut aktuell = open(ak.oben(), OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty()).unwrap();
    for _ in 0..5000 {
        mkdirat(&aktuell, "aaa", Mode::from_raw_mode(0o755)).unwrap();
        aktuell = openat(
            &aktuell,
            "aaa",
            OFlags::RDONLY | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .unwrap();
    }
    rustix::fs::fchmod(&aktuell, Mode::from_raw_mode(0o000)).unwrap();
    drop(aktuell);
    // Auch tief unter arbeit/work (Modus 000) ist kein Hindernis.
    let work = ak.arbeit().join("work");
    fs::create_dir_all(work.join("unter")).unwrap();
    fs::set_permissions(&work, fs::Permissions::from_mode(0o000)).unwrap();

    assert!(matches!(
        ak.aenderungen(),
        Err(ArbeitskopieFehler::Grenze(_))
    ));
    let start = Instant::now();
    ak.verwerfen().unwrap();
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(fs::read_dir(ak.oben()).unwrap().count(), 0);
    assert_eq!(fs::read_dir(ak.arbeit()).unwrap().count(), 0);
    assert_eq!(ak.aenderungen().unwrap().eintraege.len(), 0);
}

// --------------------------------------------------------------- Befund 12

#[test]
fn git_check_ignore_mit_6000_pfaden_und_pathspec_magie() {
    if !git_verfuegbar() {
        return;
    }
    let u = umgebung();
    git_init(&u.basis);
    schreibe(&u.basis.join(".gitignore"), "node_modules/\ntarget/\n");
    let ak = anlegen(&u);
    let nm = ak.oben().join("node_modules");
    fs::create_dir_all(&nm).unwrap();
    for i in 0..6000 {
        fs::write(nm.join(format!("datei-mit-langem-namen-{i:06}.js")), "").unwrap();
    }
    schreibe(&ak.oben().join("target/a"), "a");
    schreibe(&ak.oben().join(":(icase)x"), "a");
    schreibe(&ak.oben().join(":!y"), "a");
    schreibe(&ak.oben().join("normal.txt"), "n");

    let start = Instant::now();
    let a = ak.aenderungen().unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(8),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(a.zusammenfassung.ignoriert, 6001);
    assert!(
        !a.abgeschnitten,
        "ignorierte zaehlen nicht gegen die Grenze"
    );
    assert_eq!(a.eintraege.len(), 5000);
    for pfad in ["normal.txt", ":(icase)x", ":!y"] {
        assert!(
            a.eintraege.iter().any(|e| e.pfad == pfad && !e.ignoriert),
            "{pfad} muss sichtbar und nicht ignoriert sein"
        );
    }
    assert!(
        a.eintraege
            .iter()
            .filter(|e| e.pfad.starts_with("target/") || e.pfad.starts_with("node_modules/"))
            .all(|e| e.ignoriert)
    );
}

#[test]
fn uebernehmen_mit_vielen_ignorierten_ist_moeglich() {
    if !git_verfuegbar() {
        return;
    }
    let u = umgebung();
    git_init(&u.basis);
    schreibe(&u.basis.join(".gitignore"), "target/\n");
    let mut ak = anlegen(&u);
    for i in 0..5200 {
        schreibe(&ak.oben().join(format!("target/o{i}")), "");
    }
    schreibe(&ak.oben().join("src.rs"), "fn main() {}");
    ak.uebernehmen(false).unwrap();
    assert!(u.basis.join("src.rs").exists());
    assert!(!u.basis.join("target").exists());
}

#[test]
fn git_pruefung_ist_fail_closed_im_arbeitsbaum() {
    if !git_verfuegbar() {
        return;
    }
    let u = umgebung();
    git_init(&u.basis);
    let mut ak = anlegen(&u);
    schreibe(&ak.oben().join("a.txt"), "a");
    assert!(ak.aenderungen().is_ok());
    // Kaputtes Repository: Git scheitert, obwohl `.git` vorhanden ist.
    fs::write(u.basis.join(".git/HEAD"), "kaputt").unwrap();
    assert!(matches!(
        ak.aenderungen(),
        Err(ArbeitskopieFehler::GitPruefung(_))
    ));
    assert!(matches!(
        ak.uebernehmen(false),
        Err(ArbeitskopieFehler::GitPruefung(_))
    ));
    assert!(!u.basis.join("a.txt").exists());
}

// --------------------------------------------------------------- Befund 13

#[test]
fn aenderungen_ueber_besuchsgrenze_ist_fehler() {
    let u = umgebung();
    let ak = anlegen(&u);
    let ordner = ak.oben().join("viele");
    fs::create_dir_all(&ordner).unwrap();
    for i in 0..200_001 {
        if fs::File::create(ordner.join(i.to_string())).is_err() {
            return; // Dateisystem ohne genug Inodes
        }
    }
    assert!(matches!(
        ak.aenderungen(),
        Err(ArbeitskopieFehler::Grenze(_))
    ));
}

#[test]
fn aenderungen_ueber_tiefengrenze_ist_fehler() {
    let u = umgebung();
    let ak = anlegen(&u);
    let tief = "a/".repeat(70);
    schreibe(&ak.oben().join(&tief).join("f.txt"), "x");
    assert!(matches!(
        ak.aenderungen(),
        Err(ArbeitskopieFehler::Grenze(_))
    ));
}

// --------------------------------------------------------------- Befund 14

#[test]
fn konflikt_trotz_erhaltener_mtime() {
    let u = umgebung();
    schreibe(&u.basis.join("datei.txt"), "alt");
    let alte_mtime = fs::metadata(u.basis.join("datei.txt"))
        .unwrap()
        .modified()
        .unwrap();
    let ak = anlegen(&u);
    std::thread::sleep(Duration::from_millis(20));
    // `cp -p`-artig: Inhalt aendern, mtime zuruecksetzen (ctime laesst sich nicht setzen).
    fs::write(u.basis.join("datei.txt"), "mensch").unwrap();
    let datei = fs::File::options()
        .write(true)
        .open(u.basis.join("datei.txt"))
        .unwrap();
    datei
        .set_times(fs::FileTimes::new().set_modified(alte_mtime))
        .unwrap();
    schreibe(&ak.oben().join("datei.txt"), "modell");
    assert!(eintrag(&ak, "datei.txt").konflikt);
}

#[test]
fn konflikt_ueber_hash_der_letzten_uebernahme() {
    let u = umgebung();
    schreibe(&u.basis.join("a.txt"), "alt");
    let mut ak = anlegen(&u);
    schreibe(&ak.oben().join("a.txt"), "neu");
    ak.uebernehmen(false).unwrap();

    let meta: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(
            u.wurzel
                .join("daten/worktrees")
                .join(SESSION)
                .join("meta.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(meta["files"]["a.txt"]["size"], 3);
    assert_eq!(meta["files"]["a.txt"]["sha256"].as_str().unwrap().len(), 64);

    // Zeitregel stumm schalten (Referenz weit in der Zukunft): nur der Hash zaehlt.
    let zukunft = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as i64
        + 3_600_000_000_000;
    let meta_pfad = u
        .wurzel
        .join("daten/worktrees")
        .join(SESSION)
        .join("meta.json");
    let mut json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&meta_pfad).unwrap()).unwrap();
    json["last_applied"] = serde_json::json!(zukunft);
    fs::write(&meta_pfad, serde_json::to_string(&json).unwrap()).unwrap();
    let ak = Arbeitskopie::oeffnen(&u.wurzel.join("daten"), SESSION, &u.basis).unwrap();

    schreibe(&ak.oben().join("a.txt"), "neu2");
    assert!(!eintrag(&ak, "a.txt").konflikt, "Stand wie uebernommen");
    // Der Mensch aendert die Datei bei gleicher Groesse.
    fs::write(u.basis.join("a.txt"), "xyz").unwrap();
    assert!(eintrag(&ak, "a.txt").konflikt, "Hash weicht ab");
}

// -------------------------------------------------------------- Niedrig

#[test]
fn lies_datei_liefert_weder_git_noch_punktdateien() {
    let u = umgebung();
    schreibe(&u.basis.join(".git/config"), "[core]");
    schreibe(&u.basis.join(".env"), "S=1");
    schreibe(&u.basis.join("ok/.versteckt/x.txt"), "x");
    schreibe(&u.basis.join("ok/a.txt"), "a");
    let ak = anlegen(&u);
    schreibe(&ak.oben().join(".git/config"), "[oben]");
    for pfad in [
        ".git/config",
        ".env",
        "ok/.versteckt/x.txt",
        "./.git/config",
    ] {
        assert_eq!(
            ak.lies_datei(Path::new(pfad), 1024).unwrap(),
            LeseErgebnis::NichtGefunden,
            "{pfad}"
        );
    }
    assert_eq!(
        ak.lies_datei(Path::new("ok/a.txt"), 1024).unwrap(),
        LeseErgebnis::Gefunden(b"a".to_vec())
    );
}

#[test]
fn symlink_ziele_in_git_werden_nicht_uebernommen() {
    let u = umgebung();
    let mut ak = anlegen(&u);
    fs::create_dir_all(ak.oben().join(".git")).unwrap();
    symlink("../datei", ak.oben().join(".git/link")).unwrap();
    schreibe(&ak.oben().join(".git/hooks/pre-commit"), "#!/bin/sh");
    assert!(eintrag(&ak, ".git/link").gesperrt);
    assert!(eintrag(&ak, ".git/hooks/pre-commit").gesperrt);
    ak.uebernehmen(false).unwrap();
    assert!(!u.basis.join(".git").exists());
}

#[test]
fn anlegen_parallel_nur_einer_gewinnt() {
    let u = umgebung();
    let daten = u.wurzel.join("daten");
    let barriere = Arc::new(Barrier::new(8));
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let (daten, basis, barriere) = (daten.clone(), u.basis.clone(), Arc::clone(&barriere));
            std::thread::spawn(move || {
                barriere.wait();
                Arbeitskopie::anlegen(&daten, SESSION, &basis).map(|_| ())
            })
        })
        .collect();
    let ergebnisse: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(ergebnisse.iter().filter(|e| e.is_ok()).count(), 1);
    assert!(
        ergebnisse
            .iter()
            .all(|e| matches!(e, Ok(()) | Err(ArbeitskopieFehler::ExistiertBereits(_))))
    );
}

// ------------------------------------------------- Namen und Abbruchsicherheit

#[test]
fn nicht_utf8_dateiname() {
    let u = umgebung();
    let roh = OsStr::from_bytes(b"\xff\xfe.txt");
    fs::create_dir_all(u.basis.join("opak")).unwrap();
    fs::write(u.basis.join("opak").join(roh), "basis").unwrap();
    let mut ak = anlegen(&u);
    fs::write(ak.oben().join(roh), "boese").unwrap();
    schreibe(&ak.oben().join("ok.txt"), "ok");
    opaque(&ak.oben().join("opak"));

    let a = ak.aenderungen().unwrap();
    let ungueltig: Vec<_> = a
        .eintraege
        .iter()
        .filter(|e| e.gesperrt_grund.as_deref() == Some("Name ist kein gültiges UTF-8"))
        .collect();
    assert_eq!(
        ungueltig.len(),
        2,
        "Datei oben und Loeschung in opak: {a:?}"
    );
    let bericht = ak.uebernehmen(false).unwrap();
    assert_eq!(bericht.neu, 1);
    assert!(!u.basis.join(roh).exists());
    assert!(u.basis.join("opak").join(roh).exists(), "nicht geloescht");
    assert_eq!(fs::read_to_string(u.basis.join("ok.txt")).unwrap(), "ok");
}

#[test]
fn fehler_mitten_im_uebernehmen_aendert_basis_nicht() {
    let u = umgebung();
    schreibe(&u.basis.join("weg.txt"), "weg");
    schreibe(&u.basis.join("alt.txt"), "alt");
    let mut ak = anlegen(&u);
    whiteout(&ak.oben().join("weg.txt"));
    schreibe(&ak.oben().join("alt.txt"), "neu");
    schreibe(&ak.oben().join("unlesbar.txt"), "x");
    fs::set_permissions(
        ak.oben().join("unlesbar.txt"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();

    let vorher = baum(&u.basis);
    assert!(matches!(
        ak.uebernehmen(false),
        Err(ArbeitskopieFehler::Io(_))
    ));
    assert_eq!(
        baum(&u.basis),
        vorher,
        "vor der ersten Aenderung abgebrochen"
    );

    fs::set_permissions(
        ak.oben().join("unlesbar.txt"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    ak.uebernehmen(false).unwrap();
    assert!(!u.basis.join("weg.txt").exists());
    assert_eq!(fs::read_to_string(u.basis.join("alt.txt")).unwrap(), "neu");
}

#[test]
fn uebernehmen_zweimal_ist_idempotent_und_sicht_stimmt() {
    let u = umgebung();
    schreibe(&u.basis.join("a.txt"), "a");
    let mut ak = anlegen(&u);
    schreibe(&ak.oben().join("a.txt"), "b");
    schreibe(&ak.oben().join("ordner/neu.txt"), "n");
    ak.uebernehmen(false).unwrap();
    let zweites = ak.uebernehmen(false).unwrap();
    assert_eq!(zweites.neu + zweites.geaendert + zweites.geloescht, 0);
    assert_eq!(
        ak.lies_datei(Path::new("ordner/neu.txt"), 10).unwrap(),
        LeseErgebnis::Gefunden(b"n".to_vec())
    );
    assert_eq!(
        fs::metadata(u.basis.join("a.txt")).unwrap().mode() & 0o7000,
        0
    );
}

// ------------------------------------------------ Ordner ohne Arbeitskopie

#[test]
fn ordner_lies_datei_regeln() {
    let u = umgebung();
    let w = u.wurzel.join("projekt");
    schreibe(&w.join("index.html"), "<html>");
    schreibe(&w.join("sub/seite.html"), "s");
    schreibe(&w.join(".git/config"), "[core]");
    schreibe(&w.join(".env"), "S=1");
    schreibe(&w.join("sub/.versteckt/x"), "x");
    schreibe(&w.join("gross.bin"), &"x".repeat(4096));
    symlink(u.aussen.join(".ssh"), w.join("boese_ordner")).unwrap();
    symlink(u.aussen.join(".ssh/id_rsa"), w.join("boese_datei")).unwrap();
    symlink("index.html", w.join("innen")).unwrap();
    symlink("sub", w.join("innen_ordner")).unwrap();
    symlink("../home/.ssh", w.join("sub/hoch")).unwrap();

    assert_eq!(
        ordner_lies_datei(&w, Path::new("sub/seite.html"), 100).unwrap(),
        LeseErgebnis::Gefunden(b"s".to_vec())
    );
    for pfad in [
        "boese_ordner/id_rsa",
        "boese_datei",
        "innen",
        "innen_ordner/seite.html",
        "sub/hoch/id_rsa",
        ".git/config",
        ".env",
        "sub/.versteckt/x",
        "nicht/da",
        "sub",
    ] {
        assert_eq!(
            ordner_lies_datei(&w, Path::new(pfad), 100).unwrap(),
            LeseErgebnis::NichtGefunden,
            "{pfad}"
        );
    }
    assert_eq!(
        ordner_lies_datei(&w, Path::new("gross.bin"), 100).unwrap(),
        LeseErgebnis::ZuGross
    );
    for pfad in [
        "../home/.ssh/id_rsa",
        "sub/../../home/.ssh/id_rsa",
        "/etc/passwd",
        "a\0b",
        "",
    ] {
        assert!(
            matches!(
                ordner_lies_datei(&w, Path::new(pfad), 100),
                Err(ArbeitskopieFehler::Bedienung(_))
            ),
            "{pfad:?}"
        );
    }
}

#[test]
fn ordner_liste_html_zyklus_und_regeln() {
    let u = umgebung();
    let w = u.wurzel.join("projekt");
    schreibe(&w.join("index.html"), "i");
    schreibe(&w.join("z.html"), "z");
    schreibe(&w.join("sub/a.htm"), "a");
    schreibe(&w.join(".git/x.html"), "g");
    schreibe(&w.join(".versteckt.html"), "v");
    schreibe(&u.aussen.join("aussen.html"), "aussen");
    for i in 0..6 {
        symlink(".", w.join(format!("l{i}"))).unwrap();
    }
    symlink(&u.aussen, w.join("nach_aussen")).unwrap();
    symlink("index.html", w.join("link.html")).unwrap();

    let start = Instant::now();
    let liste = ordner_liste_html(&w, 8, 50).unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(liste, vec!["index.html", "sub/a.htm", "z.html"]);
    assert_eq!(ordner_liste_html(&w, 8, 2).unwrap().len(), 2);
    assert_eq!(
        ordner_liste_html(&w, 0, 50).unwrap(),
        vec!["index.html", "z.html"]
    );
}

#[test]
fn ordner_liste_html_besuchsgrenze_bricht_ab() {
    let u = umgebung();
    let w = u.wurzel.join("projekt");
    fs::create_dir_all(&w).unwrap();
    for i in 0..30 {
        let ordner = w.join(format!("d{i}"));
        fs::create_dir_all(&ordner).unwrap();
        for j in 0..1000 {
            if fs::File::create(ordner.join(format!("f{j}.txt"))).is_err() {
                return;
            }
        }
    }
    schreibe(&w.join("index.html"), "i");
    let start = Instant::now();
    let liste = ordner_liste_html(&w, 3, 50).unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    assert!(liste.len() <= 50);
}

#[test]
fn geloeschte_basis_whiteout_unter_geloeschtem_ordner_und_leerer_arbeitsbaum() {
    // Kleiner Rundlauf: Ordner loeschen, Dateien neu anlegen, uebernehmen.
    let u = umgebung();
    schreibe(&u.basis.join("alt/a.txt"), "a");
    schreibe(&u.basis.join("alt/tief/b.txt"), "b");
    let mut ak = anlegen(&u);
    whiteout(&ak.oben().join("alt"));
    let bericht = ak.uebernehmen(false).unwrap();
    assert_eq!(bericht.geloescht, 1);
    assert!(!u.basis.join("alt").exists());
    assert_eq!(fs::read_dir(ak.oben()).unwrap().count(), 0);
}

// ------------------------------------------------ Abschlussreview, Auflagen 3-5

#[test]
fn inhaltstausch_bei_gleicher_groesse_aendert_den_stand_und_uebernehmen_verweigert() {
    let u = umgebung();
    let mut ak = anlegen(&u);
    schreibe(&ak.oben().join("code.txt"), "harmlos");
    let gesehen = ak.aenderungen().unwrap();
    // Zweiter Aufruf ohne Aenderung: derselbe Stand.
    assert_eq!(ak.aenderungen().unwrap().stand, gesehen.stand);

    // Der Inhalt wird bei gleicher Groesse getauscht (und die mtime
    // zurueckgesetzt); der Eintrag selbst bleibt gleich.
    std::thread::sleep(Duration::from_millis(30));
    let pfad = ak.oben().join("code.txt");
    let alt = fs::metadata(&pfad).unwrap().modified().unwrap();
    fs::write(&pfad, "boeseee").unwrap();
    fs::File::options()
        .write(true)
        .open(&pfad)
        .unwrap()
        .set_modified(alt)
        .unwrap();
    let danach = ak.aenderungen().unwrap();
    assert_eq!(danach.eintraege, gesehen.eintraege, "Eintrag bleibt gleich");
    assert_ne!(danach.stand, gesehen.stand, "Stand muss den Tausch zeigen");

    assert_eq!(
        ak.uebernehmen_mit_stand(false, &gesehen.stand),
        Err(ArbeitskopieFehler::StandAbweichend)
    );
    assert!(!u.basis.join("code.txt").exists(), "nichts uebernommen");
    // Mit dem aktuellen Stand geht es.
    ak.uebernehmen_mit_stand(false, &danach.stand).unwrap();
    assert_eq!(
        fs::read_to_string(u.basis.join("code.txt")).unwrap(),
        "boeseee"
    );
}

#[test]
fn stand_enthaelt_gesperrt_ignoriert_und_dateien() {
    let u = umgebung();
    schreibe(&u.basis.join("ordner/a.txt"), "a");
    let ak = anlegen(&u);
    let leer = ak.aenderungen().unwrap().stand;
    // Ein Symlink ist gesperrt, node_modules ist ignoriert, der Ordner hat Dateien.
    symlink("/etc", ak.oben().join("link")).unwrap();
    let mit_link = ak.aenderungen().unwrap();
    assert_ne!(mit_link.stand, leer);
    schreibe(&ak.oben().join("node_modules/x.js"), "x");
    let mit_ignoriertem = ak.aenderungen().unwrap();
    assert_ne!(mit_ignoriertem.stand, mit_link.stand);
    whiteout(&ak.oben().join("ordner"));
    let mit_loeschung = ak.aenderungen().unwrap();
    assert_ne!(mit_loeschung.stand, mit_ignoriertem.stand);
    schreibe(&u.basis.join("ordner/b.txt"), "b");
    assert_ne!(
        ak.aenderungen().unwrap().stand,
        mit_loeschung.stand,
        "geaenderte Dateizahl eines geloeschten Ordners"
    );
}

#[test]
fn ordner_groesse_summiert_und_folgt_keinem_symlink() {
    let aussen = tempfile::tempdir().unwrap();
    fs::write(aussen.path().join("riesig"), vec![0_u8; 50_000]).unwrap();
    let t = tempfile::tempdir().unwrap();
    schreibe(&t.path().join("x"), &"a".repeat(100));
    schreibe(&t.path().join("a/b/y"), &"b".repeat(50));
    symlink(aussen.path(), t.path().join("ordner_link")).unwrap();
    symlink(aussen.path().join("riesig"), t.path().join("datei_link")).unwrap();
    let summe = kalnor_arbeitskopie::ordner_groesse(t.path(), 100).unwrap();
    // 150 Bytes Inhalt plus die Laenge der beiden Link-Ziele, nie die 50000.
    assert!(
        (150..1000).contains(&summe),
        "Link-Ziele wurden mitgezaehlt: {summe}"
    );
    // Fehlender Ordner zaehlt als leer; Symlink als Wurzel ist ein Fehler.
    assert_eq!(
        kalnor_arbeitskopie::ordner_groesse(&t.path().join("nicht-da"), 10),
        Ok(0)
    );
    assert!(kalnor_arbeitskopie::ordner_groesse(&t.path().join("ordner_link"), 10).is_err());
}

#[test]
fn ordner_groesse_besuchsgrenze_und_ordner_ohne_rechte() {
    let t = tempfile::tempdir().unwrap();
    for i in 0..5 {
        schreibe(&t.path().join(format!("f{i}")), "");
    }
    assert!(matches!(
        kalnor_arbeitskopie::ordner_groesse(t.path(), 4),
        Err(ArbeitskopieFehler::Grenze(_))
    ));
    assert_eq!(kalnor_arbeitskopie::ordner_groesse(t.path(), 5), Ok(0));
    // Ein Ordner mit Modus 000 versteckt nichts.
    let u = tempfile::tempdir().unwrap();
    schreibe(&u.path().join("zu/gross"), &"x".repeat(777));
    fs::set_permissions(u.path().join("zu"), fs::Permissions::from_mode(0o000)).unwrap();
    let summe = kalnor_arbeitskopie::ordner_groesse(u.path(), 10);
    fs::set_permissions(u.path().join("zu"), fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(summe, Ok(777));
}

#[test]
fn ordner_groesse_tiefer_baum_ohne_pfadgrenze() {
    // Deutlich tiefer als PATH_MAX: der Durchlauf ist iterativ und relativ.
    let t = tempfile::tempdir().unwrap();
    let mut fd = open(t.path(), OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty()).unwrap();
    for _ in 0..1500 {
        mkdirat(&fd, "d", Mode::from_raw_mode(0o755)).unwrap();
        fd = openat(&fd, "d", OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty()).unwrap();
    }
    let datei = openat(
        &fd,
        "datei",
        OFlags::WRONLY | OFlags::CREATE,
        Mode::from_raw_mode(0o644),
    )
    .unwrap();
    rustix::io::write(&datei, &[1_u8; 42]).unwrap();
    assert_eq!(
        kalnor_arbeitskopie::ordner_groesse(t.path(), 10_000),
        Ok(42)
    );
    // Aufraeumen ueber die Bibliothek ist nicht noetig: tempdir loescht per
    // Pfad und scheitert an der Tiefe, daher hier absichtlich per Deskriptor.
    drop(fd);
    drop(datei);
    let _ = std::process::Command::new("rm")
        .arg("-rf")
        .arg(t.path().join("d"))
        .status();
}

#[test]
fn aenderungen_scheitern_nicht_an_ordner_ohne_rechte() {
    let u = umgebung();
    schreibe(&u.basis.join("behalten.txt"), "b");
    let mut ak = anlegen(&u);
    schreibe(&ak.oben().join("zu/innen.txt"), "innen");
    schreibe(&ak.oben().join("zu/tief/noch.txt"), "tief");
    schreibe(&ak.oben().join("normal.txt"), "normal");
    fs::set_permissions(ak.oben().join("zu/tief"), fs::Permissions::from_mode(0o000)).unwrap();
    fs::set_permissions(ak.oben().join("zu"), fs::Permissions::from_mode(0o000)).unwrap();

    let a = ak.aenderungen().expect("Ermitteln darf nicht scheitern");
    let pfade: Vec<&str> = a.eintraege.iter().map(|e| e.pfad.as_str()).collect();
    assert!(pfade.contains(&"zu/innen.txt"), "{pfade:?}");
    assert!(pfade.contains(&"zu/tief/noch.txt"), "{pfade:?}");
    assert!(pfade.contains(&"normal.txt"), "{pfade:?}");

    let bericht = ak.uebernehmen(false).unwrap();
    assert_eq!(bericht.neu, 3);
    assert_eq!(
        fs::read_to_string(u.basis.join("zu/tief/noch.txt")).unwrap(),
        "tief"
    );

    // Auch Verwerfen geht mit solchen Ordnern.
    schreibe(&ak.oben().join("v/x.txt"), "x");
    fs::set_permissions(ak.oben().join("v"), fs::Permissions::from_mode(0o000)).unwrap();
    ak.aenderungen().unwrap();
    fs::set_permissions(ak.oben().join("v"), fs::Permissions::from_mode(0o000)).unwrap();
    ak.verwerfen().unwrap();
    assert_eq!(fs::read_dir(ak.oben()).unwrap().count(), 0);
}
