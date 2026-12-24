#![cfg(target_os = "linux")]

//! Tests des Pruef-Executors: echte bwrap-Sandbox, Trampolin und Lauf-cgroup.
//! Ohne bwrap oder cgroup-Delegation werden sie uebersprungen (wie die
//! Sandbox-Tests des Werkzeug-Kinds).

mod gemeinsam;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kalnor::kette::pruefung::{
    PruefFehler, PruefGrenzen, PruefUmgebung, Pruefung, pruefung_ausfuehren_in,
};
use kalnor_protocol::RunId;
use kalnor_runner::{Abbruch, LaufCgroup};
use kalnor_workcopy::Arbeitskopie;
use sha2::{Digest, Sha256};

const KETTE: &str = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const WC: &str = "wc_0123456789abcdef0123456789abcdef";

fn programm() -> PathBuf {
    gemeinsam::kalnor_pfad()
}

struct Welt {
    _wurzel: tempfile::TempDir,
    daten: PathBuf,
    basis: PathBuf,
    cache: PathBuf,
    ak: Arbeitskopie,
}

/// Baut die Umgebung oder meldet, dass sie auf dieser Maschine fehlt.
fn welt() -> Option<Welt> {
    if !Path::new("/usr/bin/bwrap").is_file() {
        eprintln!("/usr/bin/bwrap fehlt, Test uebersprungen");
        return None;
    }
    let probe = RunId::neu().unwrap();
    match LaufCgroup::vorbereiten(&probe, Path::new("/sys/fs/cgroup")) {
        Ok(cgroup) => {
            let _ = cgroup.aufraeumen(Duration::from_secs(2), true);
        }
        Err(fehler) => {
            eprintln!("cgroup nicht nutzbar ({fehler}), Test uebersprungen");
            return None;
        }
    }
    let wurzel = tempfile::tempdir().unwrap();
    let daten = wurzel.path().join("daten");
    let basis = wurzel.path().join("projekt");
    let cache = wurzel.path().join("cache");
    fs::create_dir_all(&daten).unwrap();
    fs::create_dir_all(basis.join("src")).unwrap();
    fs::write(basis.join("src/alt.rs"), "alt\n").unwrap();
    let ak = Arbeitskopie::anlegen(&daten, WC, &basis).unwrap();
    fs::create_dir_all(ak.oben().join("src")).unwrap();
    fs::write(ak.oben().join("src/neu.rs"), "neu im Overlay\n").unwrap();
    Some(Welt {
        _wurzel: wurzel,
        daten,
        basis,
        cache,
        ak,
    })
}

impl Welt {
    fn umgebung<'a>(&'a self, bin: &'a Path, grenzen: PruefGrenzen) -> PruefUmgebung<'a> {
        PruefUmgebung {
            programm: bin,
            cgroup_wurzel: Path::new("/sys/fs/cgroup"),
            kette_id: KETTE,
            arbeitskopie: &self.ak,
            daten: &self.daten,
            grenzen,
            abbruch: None,
            pid_verzeichnis: None,
        }
    }
}

fn pruefung(argv: &[&str]) -> Pruefung {
    Pruefung {
        label: "T".to_owned(),
        argv: argv.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn text(ergebnis: &kalnor::kette::pruefung::PruefErgebnis) -> String {
    String::from_utf8_lossy(&ergebnis.ausschnitt).into_owned()
}

#[test]
fn gruen_rot_und_ausgabe_hash() {
    let Some(w) = welt() else { return };
    let bin = programm();
    let u = w.umgebung(&bin, PruefGrenzen::default());
    let ok = pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["echo", "hallo"]), None).unwrap();
    assert!(ok.gruen(), "{ok:?}");
    assert_eq!(ok.exit_code, Some(0));
    assert_eq!(text(&ok), "hallo\n");
    assert_eq!(ok.output_sha256, sha(b"hallo\n"));
    assert!(!ok.truncated && !ok.timed_out);
    let rot = pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["false"]), None).unwrap();
    assert!(!rot.gruen());
    assert_eq!(rot.exit_code, Some(1));
}

#[test]
fn startfehler_sind_infrastruktur_und_keine_rote_pruefung() {
    let Some(w) = welt() else { return };
    let bin = programm();
    let u = w.umgebung(&bin, PruefGrenzen::default());
    // Programm fehlt (mit und ohne Pfad): der Befehl lief nie.
    for argv in [&["/gibt/es/nicht"][..], &["gibt-es-nicht-xyz", "--x"][..]] {
        match pruefung_ausfuehren_in(&u, &w.cache, &pruefung(argv), None) {
            Err(PruefFehler::Infrastruktur(t)) => {
                assert!(
                    t.contains("Cannot start check") && t.contains("nicht gefunden"),
                    "{t}"
                );
            }
            anderes => panic!("{argv:?}: {anderes:?}"),
        }
    }
    // Exit 126/127 nach dem Start gilt bewusst als nicht startbar (tiefere Ebene fehlt),
    // jeder andere Exit ist eine rote Pruefung.
    for code in ["126", "127"] {
        match pruefung_ausfuehren_in(
            &u,
            &w.cache,
            &pruefung(&["sh", "-c", &format!("exit {code}")]),
            None,
        ) {
            Err(PruefFehler::Infrastruktur(t)) => assert!(t.contains(code), "{t}"),
            anderes => panic!("{code}: {anderes:?}"),
        }
    }
    let rot =
        pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["sh", "-c", "exit 3"]), None).unwrap();
    assert_eq!(rot.exit_code, Some(3));
    assert!(!rot.gruen());
    // Builtins, Funktionen und Skripte mit fehlendem Shebang-Interpreter starten nie.
    match pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["eval", "true"]), None) {
        Err(PruefFehler::Infrastruktur(t)) => assert!(t.contains("Cannot start check"), "{t}"),
        anderes => panic!("eval: {anderes:?}"),
    }
    use std::os::unix::fs::PermissionsExt;
    fs::write(
        w.ak.oben().join("kaputt.sh"),
        "#!/gibt/es/nicht/interp\necho x\n",
    )
    .unwrap();
    fs::set_permissions(
        w.ak.oben().join("kaputt.sh"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    match pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["./kaputt.sh"]), None) {
        Err(PruefFehler::Infrastruktur(t)) => {
            assert!(t.contains("126") || t.contains("127"), "{t}")
        }
        anderes => panic!("kaputt.sh: {anderes:?}"),
    }
    // Die Sandbox selbst scheitert (obere Schicht verschwunden): bwrap startet den Wrapper nie.
    fs::remove_dir_all(w.ak.oben()).unwrap();
    match pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["true"]), None) {
        Err(PruefFehler::Infrastruktur(t)) => assert!(t.contains("did not start"), "{t}"),
        anderes => panic!("{anderes:?}"),
    }
}

#[test]
fn ausgabe_ueber_ein_mib_wird_gekuerzt_aber_ganz_gehasht() {
    let Some(w) = welt() else { return };
    let bin = programm();
    let u = w.umgebung(&bin, PruefGrenzen::default());
    let datei = w._wurzel.path().join("ergebnis.out");
    let r = pruefung_ausfuehren_in(
        &u,
        &w.cache,
        &pruefung(&["head", "-c", "3000000", "/dev/zero"]),
        Some(&datei),
    )
    .unwrap();
    assert!(r.gruen());
    assert!(r.truncated);
    assert_eq!(r.ausgabe_bytes, 3_000_000);
    assert!(r.ausschnitt.len() <= 1024 * 1024);
    assert_eq!(r.output_sha256, sha(&vec![0_u8; 3_000_000]));
    assert_eq!(fs::read(&datei).unwrap(), r.ausschnitt);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        fs::metadata(&datei).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn zeitlimit_beendet_den_befehl_samt_enkeln_und_meldet_timeout() {
    let Some(w) = welt() else { return };
    let bin = programm();
    let grenzen = PruefGrenzen {
        zeit: Duration::from_secs(1),
        ..PruefGrenzen::default()
    };
    let u = w.umgebung(&bin, grenzen);
    let start = Instant::now();
    let r = pruefung_ausfuehren_in(
        &u,
        &w.cache,
        &pruefung(&["sh", "-c", "sleep 60 & sleep 60"]),
        None,
    )
    .unwrap();
    assert!(r.timed_out, "{r:?}");
    assert_eq!((r.exit_code, r.signal.clone()), (None, None));
    assert!(!r.gruen());
    assert!(start.elapsed() < Duration::from_secs(20));
}

#[test]
fn abbruch_beendet_die_pruefung() {
    let Some(w) = welt() else { return };
    let bin = programm();
    let abbruch = Abbruch::neu();
    let mut u = w.umgebung(&bin, PruefGrenzen::default());
    u.abbruch = Some(&abbruch);
    let hebel = abbruch.clone();
    let faden = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        hebel.ausloesen();
    });
    let start = Instant::now();
    let r = pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["sleep", "60"]), None);
    faden.join().unwrap();
    assert_eq!(r.unwrap_err(), PruefFehler::Abgebrochen);
    assert!(start.elapsed() < Duration::from_secs(20));
}

#[test]
fn overlay_ist_nur_lesend_und_zeigt_den_kandidaten() {
    let Some(w) = welt() else { return };
    let bin = programm();
    let u = w.umgebung(&bin, PruefGrenzen::default());
    // Der Kandidat (Overlay) ist sichtbar, die Basis darunter auch.
    let neu = pruefung_ausfuehren_in(
        &u,
        &w.cache,
        &pruefung(&["cat", "src/neu.rs", "src/alt.rs"]),
        None,
    )
    .unwrap();
    assert!(neu.gruen(), "{}", text(&neu));
    assert_eq!(text(&neu), "neu im Overlay\nalt\n");
    // Schreiben in den Arbeitsordner scheitert; weder oben noch Basis aendern sich.
    let schreiben = pruefung_ausfuehren_in(
        &u,
        &w.cache,
        &pruefung(&["sh", "-c", "echo x > src/boese.rs; echo x > boese2.txt"]),
        None,
    )
    .unwrap();
    assert!(!schreiben.gruen(), "{}", text(&schreiben));
    assert!(!w.ak.oben().join("src/boese.rs").exists());
    assert!(!w.basis.join("boese2.txt").exists());
    assert!(!w.basis.join("src/boese.rs").exists());
}

#[test]
fn build_verzeichnis_ist_beschreibbar_und_umgebung_zeigt_darauf() {
    let Some(w) = welt() else { return };
    let bin = programm();
    let u = w.umgebung(&bin, PruefGrenzen::default());
    let r = pruefung_ausfuehren_in(
        &u,
        &w.cache,
        &pruefung(&[
            "sh",
            "-c",
            "echo $CARGO_TARGET_DIR; echo $TMPDIR; touch \"$CARGO_TARGET_DIR/x\" \"$TMPDIR/y\" \
             && test -f \"$CARGO_TARGET_DIR/x\" && test -f \"$TMPDIR/y\"",
        ]),
        None,
    )
    .unwrap();
    assert!(r.gruen(), "{}", text(&r));
    // Das Verzeichnis liegt frisch unter <cache>/<kette>/<zufall> und ist danach entfernt.
    let cache = fs::canonicalize(&w.cache).unwrap();
    let zeilen: Vec<String> = text(&r).lines().map(str::to_owned).collect();
    let praefix = format!("{}/{KETTE}/", cache.display());
    assert!(
        zeilen[0].starts_with(&praefix) && zeilen[0].ends_with("/target"),
        "{zeilen:?}"
    );
    assert!(
        zeilen[1].starts_with(&praefix) && zeilen[1].ends_with("/tmp"),
        "{zeilen:?}"
    );
    let build = Path::new(&zeilen[0]).parent().unwrap().to_path_buf();
    assert!(!build.exists(), "Build-Verzeichnis bleibt nicht liegen");
    // Jeder Aufruf bekommt ein eigenes, leeres Verzeichnis.
    let r2 = pruefung_ausfuehren_in(
        &u,
        &w.cache,
        &pruefung(&["sh", "-c", "echo $TMPDIR; ls -A $TMPDIR | wc -l"]),
        None,
    )
    .unwrap();
    let z2 = text(&r2);
    assert!(z2.ends_with("\n0\n"), "{z2}");
    assert_ne!(z2.lines().next().unwrap(), zeilen[1]);
}

#[test]
fn kein_netz_keine_zugangsdaten_keine_datenablage() {
    let Some(w) = welt() else { return };
    let bin = programm();
    fs::write(w.daten.join("marker"), "geheim").unwrap();
    let u = w.umgebung(&bin, PruefGrenzen::default());
    let skript = format!(
        "n=$(grep -c : /proc/net/dev); echo NETZ=$n; \
         for p in .ssh .gnupg .claude .claude.json .config/kalnor .local/state/kalnor; do \
           test -e \"$HOME/$p\" && echo SICHTBAR=$p; done; \
           test -e {}/marker && echo DATEN=sichtbar; \
           env | grep -E 'KEY|TOKEN|SECRET|KALNOR' ; true",
        w.daten.display()
    );
    let r = pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["sh", "-c", &skript]), None).unwrap();
    let t = text(&r);
    assert!(r.gruen(), "{t}");
    // Nur das Loopback-Geraet (eine Zeile mit Doppelpunkt, falls es ueberhaupt hochkommt).
    let netz: usize = t
        .lines()
        .find_map(|z| z.strip_prefix("NETZ="))
        .and_then(|n| n.parse().ok())
        .unwrap();
    assert!(netz <= 1, "mehr als lo im Netz-Namensraum: {t}");
    assert!(!t.contains("SICHTBAR="), "{t}");
    assert!(!t.contains("DATEN="), "{t}");
    assert!(
        !t.contains("KALNOR") && !t.contains("KEY") && !t.contains("TOKEN"),
        "{t}"
    );
}

#[test]
fn lauf_cgroup_ist_danach_weg_und_grenzen_werden_gemeldet() {
    let Some(w) = welt() else { return };
    let bin = programm();
    let u = w.umgebung(&bin, PruefGrenzen::default());
    let r = pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["true"]), None).unwrap();
    assert!(r.gruen());
    // Mindestens der Prozess-Rlimit wirkt (prlimit), der Rest haengt an der cgroup-Delegation.
    assert!(
        r.grenzen.prozesse_rlimit || r.grenzen.prozesse_cgroup,
        "keine Prozessgrenze wirksam: {:?}",
        r.grenzen
    );
}

#[test]
fn infrastrukturfehler_sind_keine_rote_pruefung() {
    let Some(w) = welt() else { return };
    let bin = programm();
    // Trampolin nicht startbar.
    let kaputt = PathBuf::from("/gibt/es/nicht/kalnor");
    let u = w.umgebung(&kaputt, PruefGrenzen::default());
    match pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["true"]), None) {
        Err(PruefFehler::Infrastruktur(t)) => assert!(t.contains("Cannot start check"), "{t}"),
        anderes => panic!("{anderes:?}"),
    }
    // Wurzel der Build-Verzeichnisse im Datenordner, unter $HOME ausserhalb des Cache,
    // relativ oder mit ungueltiger Ketten-ID: abgelehnt, nichts wird angelegt.
    let u = w.umgebung(&bin, PruefGrenzen::default());
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    for (wurzel, teil) in [
        (w.daten.join("b"), "overlaps"),
        (
            home.join(".codex").join("b"),
            "Build directories are only allowed under",
        ),
        (home.clone(), "Build directories are only allowed under"),
        (PathBuf::from("relativ/b"), "not absolute"),
    ] {
        match pruefung_ausfuehren_in(&u, &wurzel, &pruefung(&["true"]), None) {
            Err(PruefFehler::Infrastruktur(t)) => assert!(t.contains(teil), "{wurzel:?}: {t}"),
            anderes => panic!("{wurzel:?}: {anderes:?}"),
        }
    }
    assert!(!home.join(".codex").join("b").exists());
    let mut u = w.umgebung(&bin, PruefGrenzen::default());
    u.kette_id = "../x";
    assert!(matches!(
        pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["true"]), None),
        Err(PruefFehler::Infrastruktur(_))
    ));
    // Ungueltiges argv.
    let u = w.umgebung(&bin, PruefGrenzen::default());
    assert!(matches!(
        pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&[]), None),
        Err(PruefFehler::Infrastruktur(_))
    ));
}

#[test]
fn marken_sind_fuer_pruefcode_nicht_ueber_das_build_verzeichnis_erreichbar() {
    let Some(w) = welt() else { return };
    let bin = programm();
    let u = w.umgebung(&bin, PruefGrenzen::default());
    // Weder `..` von CARGO_TARGET_DIR/TMPDIR noch ein Pfad unter HOME fuehrt zum ctl-Verzeichnis.
    let r = pruefung_ausfuehren_in(
        &u,
        &w.cache,
        &pruefung(&[
            "sh",
            "-c",
            "test ! -e \"$CARGO_TARGET_DIR/../ctl\" && test ! -e \"$TMPDIR/../ctl\" \
             && test ! -e \"$CARGO_TARGET_DIR/../../started\"",
        ]),
        None,
    )
    .unwrap();
    assert!(r.gruen(), "{}", text(&r));
}

#[test]
fn gefaelschte_marken_blockieren_den_host_nicht_und_erzeugen_nie_gruen() {
    let Some(w) = welt() else { return };
    let bin = programm();
    let u = w.umgebung(&bin, PruefGrenzen::default());
    let start = Instant::now();
    // FIFO und Symlink auf /dev/zero anstelle der Marken.
    for skript in [
        "rm -f /kalnor-ctl/fail /kalnor-ctl/started; mkfifo /kalnor-ctl/fail",
        "rm -f /kalnor-ctl/started; ln -s /dev/zero /kalnor-ctl/started",
        "rm -f /kalnor-ctl/fail; ln -s /dev/zero /kalnor-ctl/fail",
    ] {
        match pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["sh", "-c", skript]), None) {
            Err(PruefFehler::Infrastruktur(_)) => {}
            anderes => panic!("{skript}: {anderes:?}"),
        }
    }
    assert!(start.elapsed() < Duration::from_secs(60), "Host blockierte");
    // Eine geloeschte Startmarke macht aus Rot einen Infrastrukturfehler, nie Gruen.
    assert!(matches!(
        pruefung_ausfuehren_in(
            &u,
            &w.cache,
            &pruefung(&["sh", "-c", "rm -f /kalnor-ctl/started; exit 1"]),
            None
        ),
        Err(PruefFehler::Infrastruktur(_))
    ));
    // Eine gefaelschte fail-Marke bei Exit 0 ebenfalls: kein Gruen.
    assert!(matches!(
        pruefung_ausfuehren_in(
            &u,
            &w.cache,
            &pruefung(&["sh", "-c", "echo gefaelscht > /kalnor-ctl/fail"]),
            None
        ),
        Err(PruefFehler::Infrastruktur(_))
    ));
    // Gruen bleibt allein der Exit 0 der Huelle: ein Exit 1 mit allen Marken ist rot.
    let rot =
        pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["sh", "-c", "exit 1"]), None).unwrap();
    assert!(!rot.gruen());
}

/// Pruefcode entzieht ctl- und Build-Verzeichnis die Rechte: der Host raeumt
/// trotzdem vollstaendig auf (oder meldet einen Infrastrukturfehler), nie bleibt
/// still etwas liegen.
#[test]
fn entzogene_rechte_verhindern_das_aufraeumen_nicht() {
    let Some(w) = welt() else { return };
    let bin = programm();
    let u = w.umgebung(&bin, PruefGrenzen::default());
    fn eintraege(wurzel: &std::path::Path) -> usize {
        let Ok(liste) = std::fs::read_dir(wurzel) else {
            return 0;
        };
        liste
            .flatten()
            .map(|e| {
                let p = e.path();
                1 + if p.is_dir() && !p.is_symlink() {
                    eintraege(&p)
                } else {
                    0
                }
            })
            .sum()
    }
    // Ein erster Lauf legt das Kettenverzeichnis an; danach zaehlen wir.
    pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["true"]), None).unwrap();
    let vorher = eintraege(&w.cache);
    let skript = "mkdir -p \"$TMPDIR/x\" && touch \"$TMPDIR/x/f\" && chmod 500 \"$TMPDIR/x\" \"$TMPDIR\" /kalnor-ctl; exit 0";
    match pruefung_ausfuehren_in(&u, &w.cache, &pruefung(&["sh", "-c", skript]), None) {
        Ok(ergebnis) => assert!(ergebnis.gruen()),
        Err(PruefFehler::Infrastruktur(_)) => {}
        anderes => panic!("{anderes:?}"),
    }
    assert_eq!(eintraege(&w.cache), vorher, "Reste im Build-Bereich");
}
