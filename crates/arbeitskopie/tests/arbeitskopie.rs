#![cfg(target_os = "linux")]

//! Pflicht-Tests fuer die Arbeitskopie (Host-Seite, ohne Mount).

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use kalnor_arbeitskopie::{
    Arbeitskopie, ArbeitskopieFehler, Art, DiffErgebnis, LeseErgebnis, Typ, anwenden, diff,
    session_id_gueltig,
};
use rustix::fs::{CWD, FileType, Mode, XattrFlags, mkfifoat, mknodat, setxattr};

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

fn opaque_mark(pfad: &Path) {
    fs::create_dir_all(pfad).unwrap();
    setxattr(pfad, "user.overlay.opaque", b"y", XattrFlags::empty()).unwrap();
}

fn fifo(pfad: &Path) {
    if let Some(eltern) = pfad.parent() {
        fs::create_dir_all(eltern).unwrap();
    }
    mkfifoat(CWD, pfad, Mode::from_raw_mode(0o600)).unwrap();
}

fn setze_mtime_zukunft(pfad: &Path) {
    let datei = fs::File::options().write(true).open(pfad).unwrap();
    let zeit = fs::FileTimes::new().set_modified(SystemTime::now() + Duration::from_secs(10));
    datei.set_times(zeit).unwrap();
}

fn eintrag(ak: &Arbeitskopie, pfad: &str) -> kalnor_arbeitskopie::Eintrag {
    ak.aenderungen()
        .unwrap()
        .eintraege
        .into_iter()
        .find(|eintrag| eintrag.pfad == pfad)
        .unwrap()
}

fn git_verfuegbar() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok()
}

#[derive(Debug, PartialEq, Eq)]
enum BaumArt {
    Datei,
    Ordner,
    Symlink,
}

#[derive(Debug, PartialEq, Eq)]
struct Baum {
    inhalt: Vec<u8>,
    ausfuehrbar: bool,
    ziel: Option<PathBuf>,
}

type BaumKarte = BTreeMap<PathBuf, (BaumArt, Baum)>;

fn baum(wurzel: &Path) -> BaumKarte {
    let mut karte = BTreeMap::new();
    if wurzel.exists() {
        baum_rek(wurzel, wurzel, &mut karte);
    }
    karte
}

fn baum_rek(ordner: &Path, wurzel: &Path, karte: &mut BaumKarte) {
    for eintrag in fs::read_dir(ordner).unwrap() {
        let eintrag = eintrag.unwrap();
        let meta = fs::symlink_metadata(eintrag.path()).unwrap();
        let relativ = eintrag.path().strip_prefix(wurzel).unwrap().to_path_buf();
        if meta.file_type().is_symlink() {
            karte.insert(
                relativ,
                (
                    BaumArt::Symlink,
                    Baum {
                        inhalt: Vec::new(),
                        ausfuehrbar: false,
                        ziel: Some(fs::read_link(eintrag.path()).unwrap()),
                    },
                ),
            );
        } else if meta.is_dir() {
            karte.insert(
                relativ,
                (
                    BaumArt::Ordner,
                    Baum {
                        inhalt: Vec::new(),
                        ausfuehrbar: false,
                        ziel: None,
                    },
                ),
            );
            baum_rek(&eintrag.path(), wurzel, karte);
        } else if meta.is_file() {
            karte.insert(
                relativ,
                (
                    BaumArt::Datei,
                    Baum {
                        inhalt: fs::read(eintrag.path()).unwrap(),
                        ausfuehrbar: meta.mode() & 0o111 != 0,
                        ziel: None,
                    },
                ),
            );
        }
    }
}

#[test]
fn anlegen_legt_layout_und_rechte_an() {
    let tmp = tempfile::tempdir().unwrap();
    let daten = tmp.path().join("daten");
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    let ak = Arbeitskopie::anlegen(&daten, SESSION, &basis).unwrap();
    assert_eq!(ak.session_id(), SESSION);
    assert_eq!(ak.basis(), fs::canonicalize(&basis).unwrap());

    let wurzel = daten.join("worktrees").join(SESSION);
    assert!(wurzel.join("oben").is_dir());
    assert!(wurzel.join("arbeit").is_dir());
    assert!(wurzel.join("sperre").is_file());
    assert!(wurzel.join("meta.json").is_file());
    for pfad in [&wurzel, &wurzel.join("oben"), &wurzel.join("arbeit")] {
        assert_eq!(
            fs::metadata(pfad).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    for pfad in [wurzel.join("sperre"), wurzel.join("meta.json")] {
        assert_eq!(
            fs::metadata(&pfad).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let meta: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(wurzel.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["version"], 1);
    assert_eq!(meta["session_id"], SESSION);
}

#[test]
fn session_id_strikt_validiert() {
    assert!(session_id_gueltig(SESSION));
    let schlechte: Vec<String> = vec![
        String::new(),
        "sess_".to_owned(),
        "sess_abc".to_owned(),
        format!("sess_{}", "g".repeat(32)),
        format!("sess_{}", "G".repeat(32)),
        format!("sess_{}", "a".repeat(31)),
        format!("sess_{}", "a".repeat(33)),
        "../etc".to_owned(),
        "sess_0123456789abcdef0123456789abcdef/..".to_owned(),
    ];
    for wert in schlechte {
        assert!(
            !session_id_gueltig(&wert),
            "haette abgelehnt werden muessen: {wert}"
        );
    }
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    assert!(matches!(
        Arbeitskopie::anlegen(tmp.path(), "sess_x", &basis),
        Err(ArbeitskopieFehler::Bedienung(_))
    ));
}

#[test]
fn oeffnen_prueft_basis() {
    let tmp = tempfile::tempdir().unwrap();
    let basis_a = tmp.path().join("basis-a");
    let basis_b = tmp.path().join("basis-b");
    fs::create_dir_all(&basis_a).unwrap();
    fs::create_dir_all(&basis_b).unwrap();
    Arbeitskopie::anlegen(tmp.path(), SESSION, &basis_a).unwrap();

    assert!(Arbeitskopie::oeffnen(tmp.path(), SESSION, &basis_a).is_ok());
    assert!(matches!(
        Arbeitskopie::oeffnen(tmp.path(), SESSION, &basis_b),
        Err(ArbeitskopieFehler::BasisWeichtAb { .. })
    ));
    assert!(matches!(
        Arbeitskopie::oeffnen(tmp.path(), "sess_x", &basis_a),
        Err(ArbeitskopieFehler::Bedienung(_))
    ));
}

#[test]
fn anlegen_zweimal_fehlschlaegt() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    assert!(matches!(
        Arbeitskopie::anlegen(tmp.path(), SESSION, &basis),
        Err(ArbeitskopieFehler::ExistiertBereits(_))
    ));
}

#[test]
fn sperre_ist_exklusiv_und_wird_freigegeben() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    let ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    let wache = ak.sperren().unwrap();
    assert!(matches!(ak.sperren(), Err(ArbeitskopieFehler::Gesperrt)));
    drop(wache);
    assert!(ak.sperren().is_ok());
}

#[test]
fn aenderungen_deckt_die_tabelle_ab() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(basis.join("ordner")).unwrap();
    schreibe(&basis.join("bestehend.txt"), "alt");
    schreibe(&basis.join("ausfuehr.sh"), "inhalt");
    schreibe(&basis.join("gleich.txt"), "gleich");
    schreibe(&basis.join("geloescht.txt"), "weg");
    schreibe(&basis.join("ordner/bleibt.txt"), "bleibt");
    schreibe(&basis.join("ordner/weg2.txt"), "weg2");
    symlink("bestehend.txt", basis.join("symlink_alt")).unwrap();
    symlink("gleich.txt", basis.join("symlink_gleich")).unwrap();

    let ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    schreibe(&ak.oben().join("neu.txt"), "neu");
    schreibe(&ak.oben().join("bestehend.txt"), "neu");
    schreibe(&ak.oben().join("ausfuehr.sh"), "inhalt");
    fs::set_permissions(
        ak.oben().join("ausfuehr.sh"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    schreibe(&ak.oben().join("gleich.txt"), "gleich");
    whiteout(&ak.oben().join("geloescht.txt"));
    symlink("neu.txt", ak.oben().join("symlink_alt")).unwrap();
    symlink("gleich.txt", ak.oben().join("symlink_neu")).unwrap();
    symlink("gleich.txt", ak.oben().join("symlink_gleich")).unwrap();
    fifo(&ak.oben().join("rohr"));
    opaque_mark(&ak.oben().join("ordner"));
    schreibe(&ak.oben().join("ordner/bleibt.txt"), "bleibt neu");

    let aenderungen = ak.aenderungen().unwrap();
    let pfade: Vec<String> = aenderungen
        .eintraege
        .iter()
        .map(|eintrag| eintrag.pfad.clone())
        .collect();
    let sortiert = {
        let mut kopie = pfade.clone();
        kopie.sort();
        kopie
    };
    assert_eq!(pfade, sortiert, "Eintraege muessen sortiert sein");

    let eintrag = |pfad: &str| eintrag(&ak, pfad);
    assert_eq!(eintrag("neu.txt").art, Art::Neu);
    assert_eq!(eintrag("neu.txt").typ, Typ::Datei);
    assert!(!eintrag("neu.txt").gesperrt);

    assert_eq!(eintrag("bestehend.txt").art, Art::Geaendert);
    assert_eq!(eintrag("ausfuehr.sh").art, Art::Geaendert);

    assert!(aenderungen.eintraege.iter().all(|e| e.pfad != "gleich.txt"));

    let geloescht = eintrag("geloescht.txt");
    assert_eq!(geloescht.art, Art::Geloescht);
    let weg2 = eintrag("ordner/weg2.txt");
    assert_eq!(weg2.art, Art::Geloescht);

    assert_eq!(eintrag("symlink_alt").art, Art::Geaendert);
    assert_eq!(eintrag("symlink_alt").typ, Typ::Symlink);
    assert_eq!(eintrag("symlink_neu").art, Art::Neu);
    assert_eq!(eintrag("symlink_neu").typ, Typ::Symlink);
    assert!(
        aenderungen
            .eintraege
            .iter()
            .all(|e| e.pfad != "symlink_gleich")
    );

    let rohr = eintrag("rohr");
    assert!(rohr.gesperrt);
    assert_eq!(rohr.typ, Typ::Sonderdatei);
}

#[test]
fn git_ignorierte_pfade_werden_markiert() {
    if !git_verfuegbar() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    let init = std::process::Command::new("git")
        .arg("-C")
        .arg(&basis)
        .arg("init")
        .output();
    if init.is_err() {
        return;
    }
    schreibe(
        &basis.join(".gitignore"),
        "ignoriert.txt\nzielverzeichnis/\n",
    );
    let ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    schreibe(&ak.oben().join("normal.txt"), "x");
    schreibe(&ak.oben().join("ignoriert.txt"), "x");
    schreibe(&ak.oben().join("zielverzeichnis/datei.txt"), "x");

    assert!(!eintrag(&ak, "normal.txt").ignoriert);
    assert!(eintrag(&ak, "ignoriert.txt").ignoriert);
    assert!(eintrag(&ak, "zielverzeichnis/datei.txt").ignoriert);
}

#[test]
fn ohne_git_gilt_die_feste_cache_liste() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    schreibe(&basis.join("Cargo.toml"), "[package]");
    let ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();

    schreibe(&ak.oben().join("node_modules/pkg/index.js"), "x");
    schreibe(&ak.oben().join("__pycache__/mod.pyc"), "x");
    schreibe(&ak.oben().join(".pytest_cache/v/cache"), "x");
    schreibe(&ak.oben().join(".mypy_cache/3.12/x.json"), "x");
    schreibe(&ak.oben().join(".venv/bin/python"), "x");
    schreibe(&ak.oben().join("ohne/target/debug/x"), "x");
    schreibe(&ak.oben().join("target/debug/x"), "x");
    schreibe(&ak.oben().join("projekt/Cargo.toml"), "[package]");
    schreibe(&ak.oben().join("projekt/target/debug/y"), "y");
    schreibe(&ak.oben().join("normal.txt"), "x");

    assert!(eintrag(&ak, "node_modules/pkg/index.js").ignoriert);
    assert!(eintrag(&ak, "__pycache__/mod.pyc").ignoriert);
    assert!(eintrag(&ak, ".pytest_cache/v/cache").ignoriert);
    assert!(eintrag(&ak, ".mypy_cache/3.12/x.json").ignoriert);
    assert!(eintrag(&ak, ".venv/bin/python").ignoriert);
    assert!(!eintrag(&ak, "ohne/target/debug/x").ignoriert);
    assert!(eintrag(&ak, "target/debug/x").ignoriert);
    assert!(eintrag(&ak, "projekt/target/debug/y").ignoriert);
    assert!(!eintrag(&ak, "normal.txt").ignoriert);
}

#[test]
fn konflikt_nach_mtime() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    let ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    schreibe(&basis.join("datei.txt"), "alt");
    setze_mtime_zukunft(&basis.join("datei.txt"));
    schreibe(&ak.oben().join("datei.txt"), "neu");
    assert!(eintrag(&ak, "datei.txt").konflikt);
}

#[test]
fn uebernehmen_stellt_den_baum_her() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    let erwartet = tmp.path().join("erwartet");
    fs::create_dir_all(basis.join("ordner")).unwrap();
    schreibe(&basis.join("behalten.txt"), "bleibt");
    schreibe(&basis.join("aendern.txt"), "alt");
    schreibe(&basis.join("loeschen.txt"), "weg");
    schreibe(&basis.join("ordner/inner.txt"), "inner");
    schreibe(&basis.join("ordner/weg.txt"), "weg2");

    let mut ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    schreibe(&ak.oben().join("neu.txt"), "neu");
    schreibe(&ak.oben().join("neu_x.sh"), "#!/bin/sh\n");
    fs::set_permissions(
        ak.oben().join("neu_x.sh"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    schreibe(&ak.oben().join("aendern.txt"), "neu");
    whiteout(&ak.oben().join("loeschen.txt"));
    opaque_mark(&ak.oben().join("ordner"));
    schreibe(&ak.oben().join("ordner/inner.txt"), "inner neu");
    symlink("neu.txt", ak.oben().join("link")).unwrap();

    ak.uebernehmen(false).unwrap();

    fs::create_dir_all(erwartet.join("ordner")).unwrap();
    schreibe(&erwartet.join("behalten.txt"), "bleibt");
    schreibe(&erwartet.join("aendern.txt"), "neu");
    schreibe(&erwartet.join("neu.txt"), "neu");
    schreibe(&erwartet.join("neu_x.sh"), "#!/bin/sh\n");
    fs::set_permissions(erwartet.join("neu_x.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    schreibe(&erwartet.join("ordner/inner.txt"), "inner neu");
    // Der Symlink "link" wird nie uebernommen (gesperrt).

    assert_eq!(baum(&basis), baum(&erwartet));
}

#[test]
fn konflikt_bricht_ohne_aenderung_ab() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    let mut ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    schreibe(&basis.join("datei.txt"), "alt");
    setze_mtime_zukunft(&basis.join("datei.txt"));
    schreibe(&ak.oben().join("datei.txt"), "neu");

    let vorher = baum(&basis);
    assert!(matches!(
        ak.uebernehmen(false),
        Err(ArbeitskopieFehler::Konflikte(_))
    ));
    assert_eq!(baum(&basis), vorher, "Abbruch darf nichts veraendern");

    ak.uebernehmen(true).unwrap();
    assert_eq!(fs::read_to_string(basis.join("datei.txt")).unwrap(), "neu");
}

#[test]
fn teilweises_uebernehmen_entfernt_opaque_marke() {
    if !git_verfuegbar() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(basis.join("ordner")).unwrap();
    let init = std::process::Command::new("git")
        .arg("-C")
        .arg(&basis)
        .arg("init")
        .output();
    if init.is_err() {
        return;
    }
    schreibe(&basis.join(".gitignore"), "ignoriert/\n");
    schreibe(&basis.join("ordner/bleibt.txt"), "alt");
    schreibe(&basis.join("ordner/weg.txt"), "weg");

    let mut ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    opaque_mark(&ak.oben().join("ordner"));
    schreibe(&ak.oben().join("ordner/bleibt.txt"), "neu");
    schreibe(&ak.oben().join("ordner/ignoriert/cache.txt"), "cache");

    ak.uebernehmen(false).unwrap();

    assert_eq!(
        fs::read_to_string(basis.join("ordner/bleibt.txt")).unwrap(),
        "neu"
    );
    assert!(!basis.join("ordner/weg.txt").exists());
    assert!(
        !basis.join("ordner/ignoriert").exists(),
        "ignorierte bleiben in der Arbeitskopie"
    );

    let mut puffer = [0_u8; 8];
    assert!(
        rustix::fs::getxattr(ak.oben().join("ordner"), "user.overlay.opaque", &mut puffer).is_err(),
        "opaque-Marke muss entfernt sein"
    );

    assert_eq!(
        ak.lies_datei(Path::new("ordner/ignoriert/cache.txt"), 1024)
            .unwrap(),
        LeseErgebnis::Gefunden(b"cache".to_vec())
    );
    assert_eq!(
        ak.lies_datei(Path::new("ordner/weg.txt"), 1024).unwrap(),
        LeseErgebnis::NichtGefunden
    );
    assert_eq!(
        ak.lies_datei(Path::new("ordner/bleibt.txt"), 1024).unwrap(),
        LeseErgebnis::Gefunden(b"neu".to_vec())
    );
}

#[test]
fn uebernehmen_folgt_keinem_symlink_im_echten_baum() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    let aussen = tmp.path().join("aussen");
    fs::create_dir_all(&basis).unwrap();
    fs::create_dir_all(&aussen).unwrap();
    schreibe(&aussen.join("sentinel.txt"), "unangetastet");
    symlink(&aussen, basis.join("link")).unwrap();
    symlink(&aussen, basis.join("link2")).unwrap();

    let mut ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    // Datei an der Stelle des Symlinks und Datei unter dem Symlink.
    schreibe(&ak.oben().join("link"), "böser Inhalt");
    schreibe(&ak.oben().join("link2/neu.txt"), "böse");
    schreibe(&ak.oben().join("normal.txt"), "ok");

    let link = eintrag(&ak, "link");
    assert!(link.gesperrt, "Symlink im echten Baum sperrt: {link:?}");
    assert!(eintrag(&ak, "link2/neu.txt").gesperrt);

    let bericht = ak.uebernehmen(false).unwrap();
    assert_eq!(bericht.neu, 1);
    assert_eq!(bericht.gesperrt_uebersprungen, 3);
    assert_eq!(
        fs::read_to_string(aussen.join("sentinel.txt")).unwrap(),
        "unangetastet"
    );
    assert!(!aussen.join("neu.txt").exists());
    assert!(
        fs::symlink_metadata(basis.join("link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_to_string(basis.join("normal.txt")).unwrap(), "ok");
}

#[test]
fn verwerfen_leert_oben_und_arbeit() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    schreibe(&basis.join("weg.txt"), "weg");
    let ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();

    schreibe(&ak.oben().join("neu.txt"), "neu");
    schreibe(&ak.oben().join("ordner/datei.txt"), "x");
    whiteout(&ak.oben().join("weg.txt"));
    let arbeit_work = ak.arbeit().join("work");
    fs::create_dir_all(arbeit_work.join("unter")).unwrap();
    schreibe(&arbeit_work.join("unter/datei"), "x");
    fs::set_permissions(&arbeit_work, fs::Permissions::from_mode(0o000)).unwrap();

    let anzahl = ak.verwerfen().unwrap();
    assert_eq!(anzahl, 3);

    for ordner in [ak.oben(), ak.arbeit()] {
        assert!(ordner.is_dir());
        assert_eq!(fs::read_dir(ordner).unwrap().count(), 0);
        assert_eq!(
            fs::metadata(ordner).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    assert_eq!(ak.aenderungen().unwrap().eintraege.len(), 0);
}

#[test]
fn lies_datei_beachtet_schichten_whiteouts_und_opaque() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    let aussen = tmp.path().join("aussen");
    fs::create_dir_all(basis.join("unter")).unwrap();
    fs::create_dir_all(basis.join("opak")).unwrap();
    fs::create_dir_all(&aussen).unwrap();
    schreibe(&aussen.join("geheim.txt"), "geheim");

    schreibe(&basis.join("index.html"), "basis-index");
    schreibe(&basis.join("seite.html"), "basis-seite");
    schreibe(&basis.join("weg.html"), "weg");
    schreibe(&basis.join("unter/dir.html"), "dir");
    schreibe(&basis.join("opak/a.html"), "a");
    schreibe(&basis.join("opak/b.html"), "b");
    symlink("seite.html", basis.join("link_in")).unwrap();
    symlink("unter", basis.join("link_dir")).unwrap();
    symlink(&aussen, basis.join("link_aussen")).unwrap();

    let ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    schreibe(&ak.oben().join("index.html"), "oben-index");
    schreibe(&ak.oben().join("neu.html"), "neu");
    whiteout(&ak.oben().join("weg.html"));
    opaque_mark(&ak.oben().join("opak"));
    schreibe(&ak.oben().join("opak/a.html"), "a-neu");

    assert_eq!(
        ak.lies_datei(Path::new("index.html"), 1024).unwrap(),
        LeseErgebnis::Gefunden(b"oben-index".to_vec())
    );
    assert_eq!(
        ak.lies_datei(Path::new("seite.html"), 1024).unwrap(),
        LeseErgebnis::Gefunden(b"basis-seite".to_vec())
    );
    assert_eq!(
        ak.lies_datei(Path::new("weg.html"), 1024).unwrap(),
        LeseErgebnis::NichtGefunden
    );
    assert_eq!(
        ak.lies_datei(Path::new("opak/a.html"), 1024).unwrap(),
        LeseErgebnis::Gefunden(b"a-neu".to_vec())
    );
    assert_eq!(
        ak.lies_datei(Path::new("opak/b.html"), 1024).unwrap(),
        LeseErgebnis::NichtGefunden
    );
    // Symlinks werden nie verfolgt, auch nicht nach innen.
    assert_eq!(
        ak.lies_datei(Path::new("link_in"), 1024).unwrap(),
        LeseErgebnis::NichtGefunden
    );
    assert_eq!(
        ak.lies_datei(Path::new("link_dir/dir.html"), 1024).unwrap(),
        LeseErgebnis::NichtGefunden
    );
    assert_eq!(
        ak.lies_datei(Path::new("link_aussen"), 1024).unwrap(),
        LeseErgebnis::NichtGefunden
    );
    assert!(matches!(
        ak.lies_datei(Path::new("../../etc/passwd"), 1024),
        Err(ArbeitskopieFehler::Bedienung(_))
    ));
    assert!(matches!(
        ak.lies_datei(Path::new("/etc/passwd"), 1024),
        Err(ArbeitskopieFehler::Bedienung(_))
    ));
    assert!(matches!(
        ak.lies_datei(Path::new("a\0b"), 1024),
        Err(ArbeitskopieFehler::Bedienung(_))
    ));
}

#[test]
fn liste_html_index_zuerst_und_ohne_versteckte() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(basis.join("unter")).unwrap();
    fs::create_dir_all(basis.join("docs")).unwrap();
    fs::create_dir_all(basis.join("node_modules/pkg")).unwrap();
    fs::create_dir_all(basis.join("target/doc")).unwrap();
    fs::create_dir_all(basis.join("tests")).unwrap();
    schreibe(&basis.join("z.html"), "z");
    schreibe(&basis.join("index.html"), "index");
    schreibe(&basis.join("unter/a.htm"), "a");
    schreibe(&basis.join("docs/demo.html"), "demo");
    schreibe(&basis.join("node_modules/pkg/a.html"), "nm");
    schreibe(&basis.join("target/doc/index.html"), "doc");
    schreibe(&basis.join("tests/fixture.html"), "fix");
    schreibe(&basis.join(".versteckt.html"), "v");
    fs::create_dir_all(basis.join(".versteckt")).unwrap();
    schreibe(&basis.join(".versteckt/x.html"), "x");

    let ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    let liste = ak.liste_html(3, 50).unwrap();
    assert_eq!(liste[0], "index.html");
    assert_eq!(
        liste,
        vec!["index.html", "docs/demo.html", "unter/a.htm", "z.html"]
    );
}

#[test]
fn lies_datei_begrenzt_auf_max_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    schreibe(&basis.join("klein.txt"), "abc");
    schreibe(&basis.join("gross.txt"), &"x".repeat(4096));

    let ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    assert_eq!(
        ak.lies_datei(Path::new("klein.txt"), 4).unwrap(),
        LeseErgebnis::Gefunden(b"abc".to_vec())
    );
    assert_eq!(
        ak.lies_datei(Path::new("gross.txt"), 100).unwrap(),
        LeseErgebnis::ZuGross
    );
}

#[test]
fn datei_diff_wendet_hunks_an() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    schreibe(&basis.join("datei.txt"), "alt\nzeile\n");
    schreibe(&basis.join("weg.txt"), "weg\n");

    let ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    schreibe(&ak.oben().join("datei.txt"), "alt\nneu\n");
    whiteout(&ak.oben().join("weg.txt"));

    let datei_diff = ak.datei_diff(Path::new("datei.txt")).unwrap();
    assert_eq!(datei_diff.art, Art::Geaendert);
    assert_eq!(
        anwenden("alt\nzeile\n", &datei_diff.hunks, true),
        "alt\nneu\n"
    );

    let weg_diff = ak.datei_diff(Path::new("weg.txt")).unwrap();
    assert_eq!(weg_diff.art, Art::Geloescht);
    assert_eq!(anwenden("weg\n", &weg_diff.hunks, false), "");

    match diff(b"alt\nzeile\n", b"alt\nneu\n") {
        DiffErgebnis::Hunks(hunks) => {
            assert_eq!(anwenden("alt\nzeile\n", &hunks, true), "alt\nneu\n")
        }
        _ => panic!("erwartet Hunks"),
    }
}

#[test]
fn rechte_und_stand_schuetzen_die_betrachtete_liste() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir(&basis).unwrap();
    schreibe(&basis.join("datei"), "gleich\n");
    fs::set_permissions(basis.join("datei"), fs::Permissions::from_mode(0o644)).unwrap();
    let mut ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    schreibe(&ak.oben().join("datei"), "gleich\n");
    fs::set_permissions(ak.oben().join("datei"), fs::Permissions::from_mode(0o600)).unwrap();
    let gesehen = ak.aenderungen().unwrap();
    let rechte = gesehen.eintraege[0].rechte.as_ref().unwrap();
    assert_eq!(gesehen.eintraege[0].art, Art::Geaendert);
    assert_eq!(rechte.alt.as_deref(), Some("644"));
    assert_eq!(rechte.neu, "600");
    assert_eq!(
        ak.datei_diff(Path::new("datei")).unwrap().rechte.as_ref(),
        Some(rechte)
    );
    assert_eq!(gesehen.stand.len(), 64);
    fs::set_permissions(ak.oben().join("datei"), fs::Permissions::from_mode(0o640)).unwrap();
    assert_eq!(
        ak.uebernehmen_mit_stand(true, &gesehen.stand),
        Err(ArbeitskopieFehler::StandAbweichend)
    );
    assert_eq!(
        fs::metadata(basis.join("datei")).unwrap().mode() & 0o777,
        0o644
    );
    assert!(ak.oben().join("datei").exists());
    let aktuell = ak.aenderungen().unwrap();
    assert_ne!(gesehen.stand, aktuell.stand);
    ak.uebernehmen_mit_stand(true, &aktuell.stand).unwrap();
    assert_eq!(
        fs::metadata(basis.join("datei")).unwrap().mode() & 0o777,
        0o640
    );
}

#[test]
fn neue_rechte_nur_fuer_ausfuehrbare_dateien_und_hash_sortiert() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir(&basis).unwrap();
    let ak = Arbeitskopie::anlegen(tmp.path(), SESSION, &basis).unwrap();
    schreibe(&ak.oben().join("a"), "a");
    schreibe(&ak.oben().join("b"), "b");
    fs::set_permissions(ak.oben().join("a"), fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(ak.oben().join("b"), fs::Permissions::from_mode(0o755)).unwrap();
    let liste = ak.aenderungen().unwrap();
    assert_eq!(liste.eintraege[0].rechte, None);
    let rechte = liste.eintraege[1].rechte.as_ref().unwrap();
    assert_eq!(rechte.alt, None);
    assert_eq!(rechte.neu, "755");
    let mut umgekehrt = liste.eintraege.clone();
    umgekehrt.reverse();
    // Die Reihenfolge der Eintraege geht nicht in den Hash ein; der
    // gelieferte Stand ist bei unveraendertem `oben` stabil.
    assert_eq!(
        kalnor_arbeitskopie::stand_hash(&umgekehrt).unwrap(),
        kalnor_arbeitskopie::stand_hash(&liste.eintraege).unwrap()
    );
    assert_eq!(ak.aenderungen().unwrap().stand, liste.stand);
}

#[test]
fn session_id_akzeptiert_uuid_von_claude_und_codex() {
    assert!(session_id_gueltig("01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7b"));
    assert!(session_id_gueltig("fbbe411f-a5bc-4c75-8b27-145ed5946bba"));
    for schlecht in [
        "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7",
        "01A1D1CE-dfc3-7eb0-bbcb-3247cc07bc7b",
        "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7b/..",
        "../a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7b",
        "01a1d1cedfc37eb0bbcb3247cc07bc7b",
        "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7g",
    ] {
        assert!(!session_id_gueltig(schlecht), "{schlecht}");
    }
}

#[test]
fn umbenennen_verschiebt_die_arbeitskopie_und_behaelt_sperre_und_inhalt() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    let vorlaeufig = format!("sess_{}", "a".repeat(32));
    let echt = "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7b";
    let mut ak = Arbeitskopie::anlegen(tmp.path(), &vorlaeufig, &basis).unwrap();
    let _wache = ak.sperren().unwrap();
    fs::write(ak.oben().join("neu.txt"), "x").unwrap();
    ak.umbenennen(echt).unwrap();
    assert_eq!(ak.session_id(), echt);
    assert!(!tmp.path().join("worktrees").join(&vorlaeufig).exists());
    assert!(ak.oben().join("neu.txt").exists());
    // Unter dem neuen Namen oeffnen geht, unter dem alten nicht; meta.json nennt die neue ID.
    let offen = Arbeitskopie::oeffnen(tmp.path(), echt, &basis).unwrap();
    assert_eq!(offen.session_id(), echt);
    assert!(matches!(
        Arbeitskopie::oeffnen(tmp.path(), &vorlaeufig, &basis),
        Err(ArbeitskopieFehler::Fehlt(_))
    ));
    // Die Sperre gilt weiter (zweite Sperre scheitert), ungueltige Namen werden abgelehnt.
    assert!(matches!(offen.sperren(), Err(ArbeitskopieFehler::Gesperrt)));
    assert!(ak.umbenennen("../x").is_err());
    // Ein belegter Zielname wird nicht ueberschrieben.
    let andere = format!("sess_{}", "b".repeat(32));
    let mut zweite = Arbeitskopie::anlegen(tmp.path(), &andere, &basis).unwrap();
    assert!(matches!(
        zweite.umbenennen(echt),
        Err(ArbeitskopieFehler::ExistiertBereits(_))
    ));
}

#[test]
fn leser_teilen_die_sperre_schreiber_apply_und_discard_sind_exklusiv() {
    let tmp = tempfile::tempdir().unwrap();
    let basis = tmp.path().join("basis");
    fs::create_dir_all(&basis).unwrap();
    let session = "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7b";
    let ak = Arbeitskopie::anlegen(tmp.path(), session, &basis).unwrap();
    // Zwei Leser zugleich.
    let leser1 = ak.sperren_gemeinsam().unwrap();
    let leser2 = ak.sperren_gemeinsam().unwrap();
    // Solange Leser laufen: kein Schreiber, kein apply, kein discard (alle nutzen sperren()).
    assert!(matches!(ak.sperren(), Err(ArbeitskopieFehler::Gesperrt)));
    drop(leser1);
    assert!(matches!(ak.sperren(), Err(ArbeitskopieFehler::Gesperrt)));
    drop(leser2);
    // Ein Schreiber schliesst Leser aus.
    let schreiber = ak.sperren().unwrap();
    assert!(matches!(
        ak.sperren_gemeinsam(),
        Err(ArbeitskopieFehler::Gesperrt)
    ));
    drop(schreiber);
    assert!(ak.sperren_gemeinsam().is_ok());
}
