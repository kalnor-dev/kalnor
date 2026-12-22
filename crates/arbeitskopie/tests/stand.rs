#![cfg(target_os = "linux")]

//! Tests der Stand-Identitaet (Basis-Baum-Hash, Kandidaten-Hash, ignorierte Eintraege).

use std::fs;
use std::path::Path;
use std::process::Command;

use kalnor_arbeitskopie::{
    Arbeitskopie, ArbeitskopieFehler, arbeitskopie_id_gueltig, basis_baum, basis_baum_sha256,
    basis_zaehlen, session_id_gueltig, workcopy_id_gueltig, workcopy_id_neu,
};

const WC: &str = "wc_0123456789abcdef0123456789abcdef";

fn schreibe(pfad: &Path, inhalt: &str) {
    if let Some(eltern) = pfad.parent() {
        fs::create_dir_all(eltern).unwrap();
    }
    fs::write(pfad, inhalt).unwrap();
}

fn git(ordner: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(ordner)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

struct Umgebung {
    _wurzel: tempfile::TempDir,
    daten: std::path::PathBuf,
    basis: std::path::PathBuf,
}

fn umgebung() -> Umgebung {
    let wurzel = tempfile::tempdir().unwrap();
    let daten = wurzel.path().join("daten");
    let basis = wurzel.path().join("projekt");
    fs::create_dir_all(&daten).unwrap();
    fs::create_dir_all(&basis).unwrap();
    schreibe(&basis.join("a.txt"), "eins\n");
    schreibe(&basis.join("src/b.rs"), "fn b() {}\n");
    Umgebung {
        _wurzel: wurzel,
        daten,
        basis,
    }
}

#[test]
fn workcopy_id_ist_neben_session_gueltig() {
    assert!(workcopy_id_gueltig(WC));
    assert!(arbeitskopie_id_gueltig(WC));
    assert!(!session_id_gueltig(WC), "wc_ ist nie eine Session-ID");
    for falsch in [
        "wc_",
        "wc_0123",
        "wc_0123456789ABCDEF0123456789abcdef",
        "wc_0123456789abcdef0123456789abcdeg",
        "sess_0123456789abcdef0123456789abcdef_",
        "../wc_0123456789abcdef0123456789abcdef",
    ] {
        assert!(!workcopy_id_gueltig(falsch), "{falsch}");
    }
    let neu = workcopy_id_neu().unwrap();
    assert!(workcopy_id_gueltig(&neu), "{neu}");
    assert_ne!(neu, workcopy_id_neu().unwrap());
}

#[test]
fn ketten_arbeitskopie_wird_angelegt_geoeffnet_aber_nie_umbenannt() {
    let u = umgebung();
    let mut ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    assert_eq!(ak.session_id(), WC);
    assert!(
        ak.umbenennen("sess_0123456789abcdef0123456789abcdef")
            .is_err()
    );
    drop(ak);
    let ak = Arbeitskopie::oeffnen(&u.daten, WC, &u.basis).unwrap();
    assert!(ak.wurzel().ends_with(WC));
    // Umgekehrt: eine Session-Arbeitskopie wird nicht auf wc_ umbenannt.
    let mut sess =
        Arbeitskopie::anlegen(&u.daten, "sess_11111111111111111111111111111111", &u.basis).unwrap();
    assert!(sess.umbenennen(WC).is_err());
    assert!(matches!(
        Arbeitskopie::anlegen(&u.daten, "wc_zz", &u.basis),
        Err(ArbeitskopieFehler::Bedienung(_))
    ));
}

#[test]
fn basis_hash_ist_stabil_und_reagiert_auf_jede_aenderung() {
    let u = umgebung();
    let h1 = basis_baum_sha256(&u.basis).unwrap();
    assert_eq!(h1.len(), 64);
    assert_eq!(h1, basis_baum_sha256(&u.basis).unwrap());
    // Inhalt einer nicht geaenderten Datei der Arbeitskopie: Basisaenderung.
    schreibe(&u.basis.join("a.txt"), "zwei\n");
    let h2 = basis_baum_sha256(&u.basis).unwrap();
    assert_ne!(h1, h2);
    // Neue Datei, Rechte und Loeschen veraendern den Hash ebenfalls.
    schreibe(&u.basis.join("neu.txt"), "x");
    let h3 = basis_baum_sha256(&u.basis).unwrap();
    assert_ne!(h2, h3);
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(u.basis.join("neu.txt"), fs::Permissions::from_mode(0o755)).unwrap();
    let h4 = basis_baum_sha256(&u.basis).unwrap();
    assert_ne!(h3, h4);
    fs::remove_file(u.basis.join("neu.txt")).unwrap();
    assert_ne!(h4, basis_baum_sha256(&u.basis).unwrap());
}

#[test]
fn basis_hash_ignoriert_git_und_bekannte_cache_ordner_ohne_git() {
    let u = umgebung();
    let h1 = basis_baum_sha256(&u.basis).unwrap();
    schreibe(&u.basis.join("node_modules/x/index.js"), "x");
    schreibe(&u.basis.join("__pycache__/m.pyc"), "x");
    assert_eq!(h1, basis_baum_sha256(&u.basis).unwrap());
    // target zaehlt nur neben einer Cargo.toml.
    schreibe(&u.basis.join("target/x"), "x");
    let mit_target = basis_baum_sha256(&u.basis).unwrap();
    assert_ne!(h1, mit_target);
    schreibe(&u.basis.join("Cargo.toml"), "[package]\n");
    let ohne = {
        fs::remove_file(u.basis.join("Cargo.toml")).unwrap();
        fs::remove_dir_all(u.basis.join("target")).unwrap();
        schreibe(&u.basis.join("Cargo.toml"), "[package]\n");
        basis_baum_sha256(&u.basis).unwrap()
    };
    schreibe(&u.basis.join("target/y"), "y");
    assert_eq!(ohne, basis_baum_sha256(&u.basis).unwrap());
}

#[test]
fn basis_hash_nutzt_die_git_ignorierregeln() {
    let u = umgebung();
    git(&u.basis, &["init", "-q"]);
    schreibe(&u.basis.join(".gitignore"), "*.log\nbuild/\n");
    let h1 = basis_baum_sha256(&u.basis).unwrap();
    schreibe(&u.basis.join("x.log"), "x");
    schreibe(&u.basis.join("src/y.log"), "x");
    schreibe(&u.basis.join("build/o.bin"), "x");
    assert_eq!(
        h1,
        basis_baum_sha256(&u.basis).unwrap(),
        "ignoriert zaehlt nicht"
    );
    schreibe(&u.basis.join("z.txt"), "x");
    assert_ne!(h1, basis_baum_sha256(&u.basis).unwrap());
}

#[test]
fn basis_hash_lehnt_zu_viele_dateien_nicht_zu_frueh_ab() {
    // Nur die Grenzkonstanten pruefen: die echte Grenze wuerde 200.000 Dateien brauchen.
    assert_eq!(kalnor_arbeitskopie::MAX_BASIS_DATEIEN, 200_000);
    assert_eq!(kalnor_arbeitskopie::MAX_BASIS_BYTES, 2 * 1024 * 1024 * 1024);
}

#[test]
fn kandidaten_hash_haengt_an_basis_und_aenderungsliste() {
    let u = umgebung();
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    let basis_hash = basis_baum_sha256(&u.basis).unwrap();
    let leer = ak.kandidat_stand().unwrap();
    assert!(leer.entries.is_empty());
    let h_leer = leer.sha256(&basis_hash);
    schreibe(&ak.oben().join("src/neu.rs"), "fn n() {}\n");
    schreibe(&ak.oben().join("a.txt"), "geaendert\n");
    let stand = ak.kandidat_stand().unwrap();
    let pfade: Vec<&str> = stand.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(pfade, ["a.txt", "src/neu.rs"]);
    assert!(stand.entries.iter().all(|e| e.sha256.is_some()));
    let h1 = stand.sha256(&basis_hash);
    assert_ne!(h1, h_leer);
    assert_eq!(h1, ak.kandidat_stand().unwrap().sha256(&basis_hash));
    // Gleiche Groesse, anderer Inhalt: anderer Hash.
    schreibe(&ak.oben().join("src/neu.rs"), "fn x() {}\n");
    assert_ne!(h1, ak.kandidat_stand().unwrap().sha256(&basis_hash));
    // Gleiche Liste, andere Basis: anderer Hash.
    assert_ne!(h1, stand.sha256(&"0".repeat(64)));
}

#[test]
fn ignorierte_eintraege_werden_entfernt_und_gelistet() {
    let u = umgebung();
    git(&u.basis, &["init", "-q"]);
    schreibe(&u.basis.join(".gitignore"), "*.log\n");
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    schreibe(&ak.oben().join("run.log"), "x");
    schreibe(&ak.oben().join("src/inner.log"), "x");
    schreibe(&ak.oben().join("src/ok.rs"), "x");
    let wache = ak.sperren().unwrap();
    let stand = ak.kandidat_stand().unwrap();
    assert_eq!(stand.ignored, ["run.log", "src/inner.log"]);
    let entfernt = ak.ignorierte_entfernen(&wache).unwrap();
    assert_eq!(entfernt, ["run.log", "src/inner.log"]);
    assert!(!ak.oben().join("run.log").exists());
    assert!(ak.oben().join("src/ok.rs").exists());
    let danach = ak.kandidat_stand().unwrap();
    assert!(danach.ignored.is_empty());
    assert_eq!(danach.entries.len(), 1);
}

#[test]
fn unterschied_pfade_zeigt_nur_das_neue_inklusive_ordnerloeschung_mit_nachfahren() {
    let u = umgebung();
    schreibe(&u.basis.join("lib/x/a.rs"), "a");
    schreibe(&u.basis.join("lib/x/deep/b.rs"), "b");
    schreibe(&u.basis.join("lib/y.rs"), "y");
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    // Schritt 1: eine neue Datei.
    schreibe(&ak.oben().join("src/neu.rs"), "n");
    let vor1 = ak.kandidat_stand().unwrap();
    assert!(ak.unterschied_pfade(&vor1).unwrap().is_empty());
    // Schritt 2: noch eine Aenderung; nur sie zaehlt.
    schreibe(&ak.oben().join("docs/x.md"), "d");
    assert_eq!(ak.unterschied_pfade(&vor1).unwrap(), ["docs/x.md"]);
    // Schritt 3: Ordner lib/x loeschen (Opak-Marke und Whiteouts wie bei overlayfs).
    let vor3 = ak.kandidat_stand().unwrap();
    use rustix::fs::{CWD, FileType, Mode, mknodat};
    fs::create_dir_all(ak.oben().join("lib")).unwrap();
    mknodat(
        CWD,
        ak.oben().join("lib/x"),
        FileType::CharacterDevice,
        Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
    let betroffen = ak.unterschied_pfade(&vor3).unwrap();
    assert_eq!(betroffen, ["lib/x", "lib/x/a.rs", "lib/x/deep/b.rs"]);
}

#[test]
fn basis_hash_kodiert_rohe_namensbytes_kollisionsfrei() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let a = umgebung();
    let b = umgebung();
    // Roher Name `a\xff` (kein UTF-8) und der gueltige Name `a<U+FFFD>ff` haben denselben
    // verlustbehafteten Text; die Hashes muessen trotzdem verschieden sein.
    fs::write(a.basis.join(OsStr::from_bytes(b"a\xff")), "x").unwrap();
    fs::write(b.basis.join("a\u{fffd}ff"), "x").unwrap();
    assert_ne!(
        basis_baum_sha256(&a.basis).unwrap(),
        basis_baum_sha256(&b.basis).unwrap()
    );
}

#[test]
fn lesefehler_beim_inhaltshash_bricht_die_ermittlung_ab() {
    use std::os::unix::fs::PermissionsExt;
    let u = umgebung();
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    schreibe(&ak.oben().join("src/geheim.rs"), "x");
    fs::set_permissions(
        ak.oben().join("src/geheim.rs"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    if fs::read(ak.oben().join("src/geheim.rs")).is_ok() {
        eprintln!("Prozess liest trotz Modus 000 (root), Test uebersprungen");
        return;
    }
    assert!(ak.kandidat_stand().is_err());
}

fn tafel(pfad: &Path) {
    use rustix::fs::{CWD, FileType, Mode, mknodat};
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

#[test]
fn basis_dateien_listet_die_dateien_sortiert_ohne_git_und_ohne_symlinks_zu_folgen() {
    use kalnor_arbeitskopie::Typ;
    let u = umgebung();
    schreibe(&u.basis.join("lib/b.rs"), "b");
    schreibe(&u.basis.join("lib/a.rs"), "a");
    schreibe(&u.basis.join("lib/deep/c.rs"), "c");
    schreibe(&u.basis.join("lib/.git/config"), "geheim");
    schreibe(&u.basis.join("lib/deep/.git"), "gitfile");
    std::os::unix::fs::symlink("/etc", u.basis.join("lib/link")).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", u.basis.join("lib/deep/datei-link")).unwrap();
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    let l = ak.basis_dateien(Path::new("lib"), 100).unwrap();
    assert_eq!((l.weitere, l.ignoriert), (0, 0));
    let pfade: Vec<(&str, Typ)> = l.dateien.iter().map(|d| (d.pfad.as_str(), d.typ)).collect();
    assert_eq!(
        pfade,
        [
            ("lib/a.rs", Typ::Datei),
            ("lib/b.rs", Typ::Datei),
            ("lib/deep/c.rs", Typ::Datei),
            ("lib/deep/datei-link", Typ::Symlink),
            ("lib/link", Typ::Symlink),
        ]
    );
    assert!(l.dateien.iter().all(|d| d.utf8));
    // Der Ordner-Symlink wird nicht betreten: kein Inhalt aus /etc.
    assert!(
        ak.basis_dateien(Path::new("lib/link"), 100)
            .unwrap()
            .dateien
            .is_empty()
    );
    // Dieselbe Menge wie die Dateizahl des geloeschten Ordners.
    tafel(&ak.oben().join("lib"));
    let stand = ak.kandidat_stand().unwrap();
    assert_eq!(stand.entries[0].files, Some(l.dateien.len() as u64));
}

#[test]
fn basis_dateien_haelt_die_obergrenze_und_meldet_unvollstaendigkeit() {
    let u = umgebung();
    for i in 0..5 {
        schreibe(&u.basis.join(format!("viel/d{i}.txt")), "x");
    }
    schreibe(&u.basis.join("viel/z/e.txt"), "x");
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    let genau = ak.basis_dateien(Path::new("viel"), 6).unwrap();
    assert!(genau.weitere == 0 && genau.dateien.len() == 6);
    let knapp = ak.basis_dateien(Path::new("viel"), 3).unwrap();
    assert_eq!(knapp.weitere, 3);
    let namen: Vec<&str> = knapp.dateien.iter().map(|d| d.pfad.as_str()).collect();
    assert_eq!(namen, ["viel/d0.txt", "viel/d1.txt", "viel/d2.txt"]);
    let null = ak.basis_dateien(Path::new("viel"), 0).unwrap();
    assert!(null.dateien.is_empty() && null.weitere == 6);
    // Wiederholbar und deterministisch.
    assert_eq!(knapp, ak.basis_dateien(Path::new("viel"), 3).unwrap());
}

#[test]
fn basis_dateien_nimmt_ignoriertes_nicht_auf_und_zaehlt_es_ohne_git() {
    let u = umgebung();
    // Ohne Git gilt die feste Cache-Liste; "node_modules" sortiert vor "package.json".
    schreibe(&u.basis.join("web/node_modules/pkg/index.js"), "geheim1");
    schreibe(&u.basis.join("web/node_modules/pkg/lib/x.js"), "geheim2");
    schreibe(&u.basis.join("web/package.json"), "{}");
    schreibe(&u.basis.join("web/src/app.ts"), "app");
    schreibe(&u.basis.join("web/src/__pycache__/m.pyc"), "cache");
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    let l = ak.basis_dateien(Path::new("web"), 2).unwrap();
    let namen: Vec<&str> = l.dateien.iter().map(|d| d.pfad.as_str()).collect();
    assert_eq!(namen, ["web/package.json", "web/src/app.ts"]);
    assert_eq!((l.weitere, l.ignoriert), (0, 3));
    // Die Summe ist die Dateizahl im Kandidatenstand.
    tafel(&ak.oben().join("web"));
    let stand = ak.kandidat_stand().unwrap();
    assert_eq!(stand.entries[0].files, Some(5));
    // Mit knapper Obergrenze zaehlt "weitere" nur nicht Ignoriertes.
    let knapp = ak.basis_dateien(Path::new("web"), 1).unwrap();
    assert_eq!(
        (knapp.dateien.len(), knapp.weitere, knapp.ignoriert),
        (1, 1, 3)
    );
}

#[test]
fn basis_dateien_wendet_gitignore_an_und_liest_keine_ignorierten_dateien() {
    let u = umgebung();
    git(&u.basis, &["init", "-q"]);
    schreibe(&u.basis.join(".gitignore"), "node_modules/\n*.env\n");
    schreibe(&u.basis.join("web/node_modules/p/i.js"), "geheim1");
    schreibe(&u.basis.join("web/config/local.env"), "TOKEN=geheim2");
    schreibe(&u.basis.join("web/config/app.toml"), "ok");
    schreibe(&u.basis.join("web/package.json"), "{}");
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    let l = ak.basis_dateien(Path::new("web"), 10).unwrap();
    let namen: Vec<&str> = l.dateien.iter().map(|d| d.pfad.as_str()).collect();
    assert_eq!(namen, ["web/config/app.toml", "web/package.json"]);
    assert_eq!((l.weitere, l.ignoriert), (0, 2));
    // Dieselbe Menge, die der Basis-Baum-Hash abdeckt: die ignorierte Datei aendern
    // veraendert den Hash nicht, also darf sie auch nie im Diff stehen.
    let hash = basis_baum_sha256(&u.basis).unwrap();
    schreibe(&u.basis.join("web/config/local.env"), "TOKEN=anders");
    assert_eq!(hash, basis_baum_sha256(&u.basis).unwrap());
}

#[test]
fn basis_dateien_lehnt_git_und_ungueltige_pfade_ab_und_kennt_fehlende_ordner() {
    let u = umgebung();
    schreibe(&u.basis.join("x/.git/HEAD"), "ref");
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    for pfad in ["x/.git", ".git", "../a", "/etc", ""] {
        assert!(ak.basis_dateien(Path::new(pfad), 10).is_err(), "{pfad}");
    }
    assert!(
        ak.basis_dateien(Path::new("fehlt"), 10)
            .unwrap()
            .dateien
            .is_empty()
    );
    // Eine Datei ist kein Ordner: leer statt Fehler.
    assert!(
        ak.basis_dateien(Path::new("a.txt"), 10)
            .unwrap()
            .dateien
            .is_empty()
    );
    assert!(
        ak.basis_dateien(Path::new("x"), 10)
            .unwrap()
            .dateien
            .is_empty()
    );
}

#[test]
fn basis_dateien_meldet_namen_ohne_utf8_als_solche() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let u = umgebung();
    fs::create_dir_all(u.basis.join("o")).unwrap();
    fs::write(u.basis.join("o").join(OsStr::from_bytes(b"a\xff")), "x").unwrap();
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    let l = ak.basis_dateien(Path::new("o"), 10).unwrap();
    assert_eq!(l.dateien.len(), 1);
    assert!(!l.dateien[0].utf8);
}

#[test]
fn basis_datei_diff_zeigt_den_inhalt_als_minuszeilen_und_erkennt_binaer_und_gross() {
    use kalnor_arbeitskopie::{Art, ZeilenArt};
    let u = umgebung();
    schreibe(&u.basis.join("d/text.txt"), "eins\nzwei\n");
    schreibe(&u.basis.join("d/leer.txt"), "");
    fs::write(u.basis.join("d/bild.bin"), [0xff, 0xfe, 0x00]).unwrap();
    fs::write(
        u.basis.join("d/gross.txt"),
        vec![b'a'; kalnor_arbeitskopie::DIFF_MAX_BYTES + 1],
    )
    .unwrap();
    std::os::unix::fs::symlink("text.txt", u.basis.join("d/link")).unwrap();
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    let d = ak.basis_datei_diff(Path::new("d/text.txt")).unwrap();
    assert_eq!(
        (d.art, d.binaer, d.zu_gross),
        (Art::Geloescht, false, false)
    );
    assert!(d.rechte.is_none());
    let zeilen: Vec<(ZeilenArt, &str)> = d.hunks[0]
        .zeilen
        .iter()
        .map(|z| (z.art, z.text.as_str()))
        .collect();
    assert_eq!(
        zeilen,
        [(ZeilenArt::Entfernt, "eins"), (ZeilenArt::Entfernt, "zwei")]
    );
    assert!(
        ak.basis_datei_diff(Path::new("d/leer.txt"))
            .unwrap()
            .hunks
            .is_empty()
    );
    assert!(ak.basis_datei_diff(Path::new("d/bild.bin")).unwrap().binaer);
    assert!(
        ak.basis_datei_diff(Path::new("d/gross.txt"))
            .unwrap()
            .zu_gross
    );
    // Symlink, Ordner, fehlende Datei und .git sind Fehler, nie ein Diff.
    for pfad in ["d/link", "d", "d/fehlt.txt", "d/.git/config"] {
        assert!(ak.basis_datei_diff(Path::new(pfad)).is_err(), "{pfad}");
    }
}

#[test]
fn basis_datei_diff_liest_die_basis_auch_wenn_oben_eine_andere_fassung_hat() {
    let u = umgebung();
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    schreibe(&ak.oben().join("a.txt"), "neu\n");
    let d = ak.basis_datei_diff(Path::new("a.txt")).unwrap();
    let texte: Vec<&str> = d.hunks[0].zeilen.iter().map(|z| z.text.as_str()).collect();
    assert_eq!(texte, ["eins"]);
    tafel(&ak.oben().join("zwei.txt"));
    assert!(ak.basis_datei_diff(Path::new("zwei.txt")).is_err());
}

fn opak(pfad: &Path) {
    use rustix::fs::{XattrFlags, setxattr};
    fs::create_dir_all(pfad).unwrap();
    setxattr(pfad, "user.overlay.opaque", b"y", XattrFlags::empty()).unwrap();
}

/// Ignoriertes steht nie in der Aufzaehlung und wird nie gelesen; es zaehlt nur.
fn kein_inhalt(ak: &Arbeitskopie, ordner: &str, ignoriert: usize) {
    let l = ak.basis_dateien(Path::new(ordner), 100).unwrap();
    assert!(l.dateien.is_empty(), "{ordner}: {:?}", l.dateien);
    assert_eq!((l.weitere, l.ignoriert), (0, ignoriert), "{ordner}");
}

#[test]
fn opaker_elternordner_ohne_manifest_haelt_target_ignoriert_ohne_git() {
    let u = umgebung();
    schreibe(&u.basis.join("rust/Cargo.toml"), "[package]\n");
    schreibe(&u.basis.join("rust/target/cache.txt"), "geheim");
    let hash = basis_baum_sha256(&u.basis).unwrap();
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    // rust wird ohne Manifest als opaker Ordner neu angelegt.
    opak(&ak.oben().join("rust"));
    schreibe(&ak.oben().join("rust/lib.rs"), "fn main() {}\n");
    let stand = ak.kandidat_stand().unwrap();
    // Der Basis-Hash schliesst rust/target aus, also ist auch die Loeschung ignoriert.
    assert!(
        stand.entries.iter().all(|e| e.path != "rust/target"),
        "{:?}",
        stand.entries
    );
    assert!(stand.ignored.contains(&"rust/target".to_owned()));
    // Die Aufzaehlung beginnt in einem ignorierten Ordner: nichts lesen, nur zaehlen.
    kein_inhalt(&ak, "rust/target", 1);
    assert!(
        ak.basis_datei_diff(Path::new("rust/target/cache.txt"))
            .is_err()
    );
    assert_eq!(hash, basis_baum_sha256(&u.basis).unwrap());
}

#[test]
fn opaker_elternordner_mit_gitignore_liest_target_nicht() {
    let u = umgebung();
    git(&u.basis, &["init", "-q"]);
    schreibe(&u.basis.join(".gitignore"), "target/\n");
    schreibe(&u.basis.join("rust/Cargo.toml"), "[package]\n");
    schreibe(&u.basis.join("rust/target/cache.txt"), "geheim");
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    opak(&ak.oben().join("rust"));
    schreibe(&ak.oben().join("rust/lib.rs"), "fn main() {}\n");
    let stand = ak.kandidat_stand().unwrap();
    assert!(
        stand.entries.iter().all(|e| e.path != "rust/target"),
        "{:?}",
        stand.entries
    );
    kein_inhalt(&ak, "rust/target", 1);
    assert!(
        ak.basis_datei_diff(Path::new("rust/target/cache.txt"))
            .is_err()
    );
}

#[test]
fn ignorierter_vorfahr_ueber_zwei_ebenen_wird_nie_gelesen_ohne_git() {
    let u = umgebung();
    schreibe(&u.basis.join("w/node_modules/pkg/lib/x.js"), "geheim1");
    schreibe(&u.basis.join("w/node_modules/pkg/y.js"), "geheim2");
    schreibe(&u.basis.join("w/ok.txt"), "ok");
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    kein_inhalt(&ak, "w/node_modules", 2);
    kein_inhalt(&ak, "w/node_modules/pkg", 2);
    kein_inhalt(&ak, "w/node_modules/pkg/lib", 1);
    assert!(
        ak.basis_datei_diff(Path::new("w/node_modules/pkg/lib/x.js"))
            .is_err()
    );
    // Daneben bleibt Nicht-Ignoriertes les- und aufzaehlbar.
    assert_eq!(
        ak.basis_dateien(Path::new("w"), 10).unwrap().dateien.len(),
        1
    );
    assert!(ak.basis_datei_diff(Path::new("w/ok.txt")).is_ok());
}

#[test]
fn ignorierter_vorfahr_ueber_zwei_ebenen_wird_nie_gelesen_mit_git() {
    let u = umgebung();
    git(&u.basis, &["init", "-q"]);
    schreibe(&u.basis.join(".gitignore"), "cache/\n");
    schreibe(&u.basis.join("a/cache/tief/x.txt"), "geheim1");
    schreibe(&u.basis.join("a/cache/y.txt"), "geheim2");
    schreibe(&u.basis.join("a/ok.txt"), "ok");
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    kein_inhalt(&ak, "a/cache", 2);
    kein_inhalt(&ak, "a/cache/tief", 1);
    assert!(
        ak.basis_datei_diff(Path::new("a/cache/tief/x.txt"))
            .is_err()
    );
    assert_eq!(
        ak.basis_dateien(Path::new("a"), 10).unwrap().dateien.len(),
        1
    );
    assert!(ak.basis_datei_diff(Path::new("a/ok.txt")).is_ok());
}

/// `datei_diff` liest die alte Seite nie aus einem Teilbaum, den der Basis-Hash ausschliesst:
/// auch nicht, wenn die Datei im Kandidatenstand nicht (mehr) ignoriert ist.
fn diff_ohne_basisinhalt(ak: &Arbeitskopie, pfad: &str) {
    let fehler = ak.datei_diff(Path::new(pfad)).unwrap_err().to_string();
    assert!(fehler.contains("ignoriert"), "{pfad}: {fehler}");
    assert!(!fehler.contains("geheim"), "{pfad}: {fehler}");
}

#[test]
fn datei_diff_liest_ueberschriebene_cache_datei_unter_opakem_elternordner_nicht() {
    let u = umgebung();
    schreibe(&u.basis.join("rust/Cargo.toml"), "[package]\n");
    schreibe(&u.basis.join("rust/target/cache.txt"), "geheim\n");
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    opak(&ak.oben().join("rust"));
    schreibe(&ak.oben().join("rust/target/cache.txt"), "neu\n");
    // Nach der Kandidatenregel ist die Datei nicht ignoriert (kein Manifest mehr in rust).
    let stand = ak.kandidat_stand().unwrap();
    assert!(
        stand
            .entries
            .iter()
            .any(|e| e.path == "rust/target/cache.txt"),
        "{:?}",
        stand.entries
    );
    diff_ohne_basisinhalt(&ak, "rust/target/cache.txt");
    // Auch der Freigabe-Hash darf den ausgeblendeten Basisinhalt nicht verraten.
    let vorher = ak.aenderungen().unwrap().stand;
    schreibe(&u.basis.join("rust/target/cache.txt"), "anders\n");
    assert_eq!(ak.aenderungen().unwrap().stand, vorher);
    // Das nicht ignorierte Gegenstueck derselben Art bleibt lesbar.
    assert!(ak.datei_diff(Path::new("rust/Cargo.toml")).is_ok());
}

#[test]
fn datei_diff_liest_ignorierten_vorfahren_ueber_zwei_ebenen_nicht_ohne_git() {
    let u = umgebung();
    schreibe(&u.basis.join("w/node_modules/pkg/lib/x.js"), "geheim\n");
    schreibe(&u.basis.join("w/ok.txt"), "alt\n");
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    schreibe(&ak.oben().join("w/node_modules/pkg/lib/x.js"), "neu\n");
    schreibe(&ak.oben().join("w/ok.txt"), "neu\n");
    diff_ohne_basisinhalt(&ak, "w/node_modules/pkg/lib/x.js");
    assert!(
        !ak.datei_diff(Path::new("w/ok.txt"))
            .unwrap()
            .hunks
            .is_empty()
    );
}

#[test]
fn datei_diff_liest_ignorierten_vorfahren_ueber_zwei_ebenen_nicht_mit_git() {
    let u = umgebung();
    git(&u.basis, &["init", "-q"]);
    schreibe(&u.basis.join(".gitignore"), "cache/\n");
    schreibe(&u.basis.join("a/cache/tief/x.txt"), "geheim\n");
    schreibe(&u.basis.join("a/ok.txt"), "alt\n");
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    schreibe(&ak.oben().join("a/cache/tief/x.txt"), "neu\n");
    schreibe(&ak.oben().join("a/ok.txt"), "neu\n");
    diff_ohne_basisinhalt(&ak, "a/cache/tief/x.txt");
    assert!(
        !ak.datei_diff(Path::new("a/ok.txt"))
            .unwrap()
            .hunks
            .is_empty()
    );
}

#[test]
fn datei_diff_einer_neuen_datei_unter_ignoriertem_ordner_zeigt_nur_den_kandidaten() {
    let u = umgebung();
    schreibe(&u.basis.join("w/node_modules/alt.js"), "geheim\n");
    let ak = Arbeitskopie::anlegen(&u.daten, WC, &u.basis).unwrap();
    schreibe(&ak.oben().join("w/node_modules/neu.js"), "neu\n");
    // Neu: es gibt keine Basisseite, die zu lesen waere.
    let d = ak.datei_diff(Path::new("w/node_modules/neu.js")).unwrap();
    assert_eq!(d.hunks.len(), 1);
}

/// Fester Probeordner fuer den Golden-Wert: Inhalte, Rechte, Symlink, Sonderfall
/// Unterordner und ein ignorierter Cache-Ordner. Rechte werden ausdruecklich gesetzt,
/// damit der Hash nicht an der umask haengt.
fn probeordner_fuer_golden() -> Umgebung {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let u = umgebung();
    let setze = |pfad: &str, modus: u32| {
        fs::set_permissions(u.basis.join(pfad), fs::Permissions::from_mode(modus)).unwrap();
    };
    schreibe(&u.basis.join("tool.sh"), "#!/bin/sh\necho hallo\n");
    schreibe(&u.basis.join("docs/leer.txt"), "");
    schreibe(&u.basis.join("node_modules/x/index.js"), "ignoriert");
    symlink("a.txt", u.basis.join("link")).unwrap();
    setze("a.txt", 0o644);
    setze("src/b.rs", 0o600);
    setze("tool.sh", 0o755);
    setze("docs/leer.txt", 0o644);
    setze("src", 0o755);
    setze("docs", 0o750);
    u
}

/// Der erwartete Wert wurde mit dem Stand vor der Einfuehrung von `basis_baum` und
/// `basis_zaehlen` ermittelt. `base_tree_sha256` der Ketten haengt daran: bleibt der
/// Wert nicht byte-gleich, passt keine bestehende Stand-Identitaet mehr.
const GOLDEN_BASIS_BAUM_SHA256: &str =
    "367cb6ca10964a9f394e66e3e728fb02189ea1eeeec59bb0c4aaf42022f1b055";

#[test]
fn basis_baum_sha256_bleibt_byte_gleich_zum_stand_vor_dem_umbau() {
    let u = probeordner_fuer_golden();
    assert_eq!(
        basis_baum_sha256(&u.basis).unwrap(),
        GOLDEN_BASIS_BAUM_SHA256
    );
}

const GOLDEN_BASIS_BAUM_SHA256_GIT: &str =
    "cb0f000897ab9c01212d04037dc985d244a5a6187a19618a43eb28ae0fd7adbb";

#[test]
fn basis_baum_sha256_bleibt_mit_git_ignorierregeln_byte_gleich() {
    let u = probeordner_fuer_golden();
    git(&u.basis, &["init", "-q"]);
    schreibe(&u.basis.join(".gitignore"), "*.log\nbuild/\n");
    fs::set_permissions(
        u.basis.join(".gitignore"),
        std::os::unix::fs::PermissionsExt::from_mode(0o644),
    )
    .unwrap();
    schreibe(&u.basis.join("run.log"), "ignoriert");
    schreibe(&u.basis.join("build/o.bin"), "ignoriert");
    assert_eq!(
        basis_baum_sha256(&u.basis).unwrap(),
        GOLDEN_BASIS_BAUM_SHA256_GIT
    );
}

#[test]
fn basis_baum_liefert_den_hash_und_die_zaehler_desselben_laufs() {
    let u = probeordner_fuer_golden();
    let baum = basis_baum(&u.basis).unwrap();
    assert_eq!(baum.sha256, GOLDEN_BASIS_BAUM_SHA256);
    // a.txt (5), src/b.rs (10), tool.sh (21), docs/leer.txt (0) und der Symlink `link`;
    // Ordner und das ignorierte node_modules zaehlen nicht, der Symlink hat keine Bytes.
    assert_eq!(baum.dateien, 5);
    assert_eq!(baum.bytes, 5 + 10 + 21);
}

#[test]
fn basis_zaehlen_liefert_dieselben_zaehler_wie_basis_baum() {
    let u = probeordner_fuer_golden();
    let baum = basis_baum(&u.basis).unwrap();
    let zahlen = basis_zaehlen(&u.basis).unwrap();
    assert_eq!((zahlen.dateien, zahlen.bytes), (baum.dateien, baum.bytes));
    // Ignoriertes zaehlt ohne Git (feste Liste) und mit Git (Ignorierregeln) nicht mit.
    git(&u.basis, &["init", "-q"]);
    schreibe(&u.basis.join(".gitignore"), "*.log\nbuild/\n");
    schreibe(&u.basis.join("run.log"), "ignoriert");
    schreibe(&u.basis.join("build/o.bin"), "ignoriert");
    let baum = basis_baum(&u.basis).unwrap();
    let zahlen = basis_zaehlen(&u.basis).unwrap();
    assert_eq!((zahlen.dateien, zahlen.bytes), (baum.dateien, baum.bytes));
    // Mit Git gilt nur noch .gitignore: `.gitignore` und `node_modules/x/index.js` kommen hinzu.
    assert_eq!(zahlen.dateien, 7);
    // Ein leerer Ordner hat null Eintraege.
    let leer = tempfile::tempdir().unwrap();
    let zahlen = basis_zaehlen(leer.path()).unwrap();
    assert_eq!((zahlen.dateien, zahlen.bytes), (0, 0));
}

#[test]
fn basis_zaehlen_liest_keine_inhalte() {
    use std::os::unix::fs::PermissionsExt;
    let u = umgebung();
    let geheim = u.basis.join("geheim.txt");
    schreibe(&geheim, "unlesbar");
    fs::set_permissions(&geheim, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&geheim).is_ok() {
        // Als root bleibt die Datei lesbar: der Test waere ohne Aussage.
        return;
    }
    let zahlen = basis_zaehlen(&u.basis).unwrap();
    assert_eq!(zahlen.dateien, 3);
    assert_eq!(zahlen.bytes, 5 + 10 + 8);
    assert!(basis_baum(&u.basis).is_err());
    assert!(basis_baum_sha256(&u.basis).is_err());
}

#[test]
fn basis_zaehlen_hat_dieselben_grenzen_wie_basis_baum() {
    // Sparse-Dateien kosten keinen Platz: eine Datei ueber 2 GiB reisst die Gesamtgrenze,
    // eine ueber 1 GiB die Dateigrenze. Beides scheitert vor dem Lesen von Inhalten.
    let u = umgebung();
    let gross = fs::File::create(u.basis.join("gross.bin")).unwrap();
    gross
        .set_len(kalnor_arbeitskopie::MAX_BASIS_BYTES + 1)
        .unwrap();
    assert!(matches!(
        basis_zaehlen(&u.basis),
        Err(ArbeitskopieFehler::Grenze(_))
    ));
    assert!(matches!(
        basis_baum(&u.basis),
        Err(ArbeitskopieFehler::Grenze(_))
    ));
    gross.set_len((1 << 30) + 1).unwrap();
    assert!(matches!(
        basis_zaehlen(&u.basis),
        Err(ArbeitskopieFehler::Grenze(_))
    ));
}
