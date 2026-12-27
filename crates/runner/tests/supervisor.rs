//! Integrationstests mit echten Kindprozessen.
//!
//! Diese Tests laufen ausserhalb der Codex-Sandbox; in der Sandbox werden sie
//! nur kompiliert (`cargo test --no-run`).

#![cfg(target_os = "linux")]

use std::ffi::OsString;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use kalnor_runner::{
    Abbruch, Beendigung, CgroupFehler, Grund, Kanal, LaufCgroup, PidDatei, RecoveryAktion, RunId,
    Supervisor, SupervisorFehler, SupervisorKonfiguration, Zeile, ZeilenZiel,
};
use rustix::process::Signal;

fn testkind() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_testkind"))
}

fn cgroup_wurzel() -> PathBuf {
    std::env::var_os("KALNOR_TEST_CGROUP_WURZEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/sys/fs/cgroup"))
}

static RUN_ZAEHLER: AtomicU64 = AtomicU64::new(0);

fn neue_run_id() -> RunId {
    let _ = RUN_ZAEHLER.fetch_add(1, Ordering::Relaxed);
    RunId::neu().expect("RunId erzeugen")
}

fn grundkonfiguration(argumente: Vec<OsString>) -> SupervisorKonfiguration {
    let mut konfiguration = SupervisorKonfiguration::neu(testkind(), testkind(), neue_run_id());
    konfiguration.cgroup_wurzel = cgroup_wurzel();
    konfiguration.argumente = argumente;
    konfiguration.beitritt_frist = Duration::from_secs(5);
    konfiguration.timeout = Some(Duration::from_secs(30));
    konfiguration.term_frist = Duration::from_millis(300);
    konfiguration.kill_frist = Duration::from_millis(300);
    konfiguration.ausgabe_nachlauf_frist = Duration::from_millis(500);
    konfiguration
}

struct SammelZiel {
    zeilen: Vec<Zeile>,
}

impl SammelZiel {
    fn neu() -> SammelZiel {
        SammelZiel { zeilen: Vec::new() }
    }

    fn zeilen(&self) -> Vec<Zeile> {
        self.zeilen.clone()
    }
}

impl ZeilenZiel for SammelZiel {
    fn zeile(&mut self, zeile: Zeile) {
        self.zeilen.push(zeile);
    }
}

struct ZaehlZiel {
    erwartet: u64,
    anzahl: u64,
    bytes: u64,
    ende: Option<u64>,
}

impl ZaehlZiel {
    fn neu() -> ZaehlZiel {
        ZaehlZiel {
            erwartet: 0,
            anzahl: 0,
            bytes: 0,
            ende: None,
        }
    }
}

impl ZeilenZiel for ZaehlZiel {
    fn zeile(&mut self, zeile: Zeile) {
        let text = String::from_utf8_lossy(&zeile.inhalt);
        if let Some(rest) = text.strip_prefix("ENDE ") {
            self.ende = rest.trim().parse().ok();
            return;
        }
        let nummer: u64 = text
            .split(' ')
            .next()
            .unwrap_or("")
            .parse()
            .expect("Zeilennummer");
        assert_eq!(nummer, self.erwartet, "Zeile ausser Reihenfolge");
        self.erwartet += 1;
        self.anzahl += 1;
        self.bytes += zeile.inhalt.len() as u64 + 1;
    }
}

struct BlockierZiel;

impl ZeilenZiel for BlockierZiel {
    fn zeile(&mut self, _zeile: Zeile) {
        thread::sleep(Duration::from_secs(5));
    }
}

fn lese_rss_kib() -> u64 {
    let text = fs::read_to_string("/proc/self/status").unwrap_or_default();
    for zeile in text.lines() {
        if let Some(wert) = zeile.strip_prefix("VmRSS:") {
            return wert
                .trim()
                .trim_end_matches("kB")
                .trim()
                .parse()
                .unwrap_or(0);
        }
    }
    0
}

fn prozess_lebt(pid: u32) -> bool {
    kalnor_runner::ProzessStat::lesen(pid)
        .map(|stat| stat.zustand != b'Z')
        .unwrap_or(false)
}

fn warte_auf_prozess(prozess: &mut Child, frist: Duration, name: &str) -> ExitStatus {
    let ende = Instant::now() + frist;
    loop {
        if let Some(status) = prozess.try_wait().expect("Status pruefen") {
            return status;
        }
        if Instant::now() >= ende {
            let _ = prozess.kill();
            let kill_ende = Instant::now() + Duration::from_secs(5);
            while prozess.try_wait().ok().flatten().is_none() {
                if Instant::now() >= kill_ende {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            panic!("{name} wurde nicht rechtzeitig beendet");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn warte_auf_thread<T>(
    handle: thread::JoinHandle<T>,
    abbruch: &Abbruch,
    frist: Duration,
    meldung: &str,
) -> T {
    let ende = Instant::now() + frist;
    loop {
        if handle.is_finished() {
            return handle.join().expect("Supervisor-Thread panikte");
        }
        if Instant::now() >= ende {
            abbruch.ausloesen();
            let nachlauf = Instant::now() + Duration::from_secs(5);
            loop {
                if handle.is_finished() {
                    return handle.join().expect("Supervisor-Thread panikte");
                }
                if Instant::now() >= nachlauf {
                    panic!("{meldung}");
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn warte_auf_pid_datei_mit_abbruch(pfad: &Path, abbruch: &Abbruch) -> PidDatei {
    let ende = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(daten) = PidDatei::lesen(pfad)
            && daten.kind_pid != 0
        {
            return daten;
        }
        if Instant::now() >= ende {
            abbruch.ausloesen();
            panic!("PID-Datei mit Kind-PID erschien nicht");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn warte_auf_pid_datei_mit_prozess(pfad: &Path, prozess: &mut Child) -> PidDatei {
    let ende = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(daten) = PidDatei::lesen(pfad)
            && daten.kind_pid != 0
        {
            return daten;
        }
        if Instant::now() >= ende {
            let _ = prozess.kill();
            let _ = prozess.wait();
            panic!("PID-Datei mit Kind-PID erschien nicht");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn warte_auf_enkel_datei_mit_abbruch(pfad: &Path, abbruch: &Abbruch) {
    let ende = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = fs::read_to_string(pfad)
            && !text.is_empty()
        {
            return;
        }
        if Instant::now() >= ende {
            abbruch.ausloesen();
            panic!("Enkel-Datei erschien nicht");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn warte_auf_enkel_datei_mit_prozess(pfad: &Path, prozess: &mut Child) {
    let ende = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = fs::read_to_string(pfad)
            && !text.is_empty()
        {
            return;
        }
        if Instant::now() >= ende {
            let _ = prozess.kill();
            let _ = prozess.wait();
            panic!("Enkel-Datei erschien nicht");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn warte_bis_tot(pid: u32, frist: Duration) {
    let ende = Instant::now() + frist;
    while prozess_lebt(pid) {
        if Instant::now() >= ende {
            let status = Command::new("kill")
                .arg("-KILL")
                .arg(pid.to_string())
                .status()
                .expect("kill starten");
            assert!(status.success(), "kill -KILL {pid} fehlgeschlagen");
            panic!("Prozess {pid} wurde nicht rechtzeitig beendet");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn enkel_pids(pfad: &Path) -> Vec<u32> {
    fs::read_to_string(pfad)
        .unwrap_or_default()
        .lines()
        .filter_map(|zeile| zeile.strip_prefix("ENKEL "))
        .filter_map(|rest| rest.parse::<u32>().ok())
        .collect()
}

fn sende_signal(pid: u32, signal: &str) {
    let status = Command::new("kill")
        .arg(format!("-{signal}"))
        .arg(pid.to_string())
        .status()
        .expect("kill starten");
    assert!(status.success(), "kill -{signal} {pid} fehlgeschlagen");
}

fn roh_dekomprimieren(pfad: &Path) -> Vec<u8> {
    let komprimiert = fs::read(pfad).expect("Rohstrom lesen");
    zstd::decode_all(&komprimiert[..]).expect("Rohstrom dekomprimieren")
}

#[test]
fn ausgabe_200_mib_ohne_verlust_und_geordnet() {
    const ZIEL: u64 = 200 * 1024 * 1024;
    let mut konfiguration = grundkonfiguration(vec![
        OsString::from("schreibe"),
        OsString::from(ZIEL.to_string()),
    ]);
    konfiguration.timeout = Some(Duration::from_secs(120));
    let supervisor = Supervisor::neu(konfiguration);
    let ziel = Arc::new(Mutex::new(ZaehlZiel::neu()));
    let ziel_lauf = Arc::clone(&ziel);
    let abbruch = Abbruch::neu();
    let abbruch_lauf = abbruch.clone();
    let handle = thread::spawn(move || supervisor.laufen(ziel_lauf, &abbruch_lauf));
    let mut max_rss = 0u64;
    let ende = Instant::now() + Duration::from_secs(180);
    while !handle.is_finished() {
        max_rss = max_rss.max(lese_rss_kib());
        if Instant::now() >= ende {
            abbruch.ausloesen();
        }
        thread::sleep(Duration::from_millis(20));
    }
    let ergebnis = warte_auf_thread(
        handle,
        &abbruch,
        Duration::from_secs(10),
        "Supervisor endete nicht nach Abbruch",
    )
    .expect("Lauf");
    let ziel = ziel.lock().expect("Ziel sperren");
    assert_eq!(ergebnis.grund, Grund::Beendet);
    assert!(ergebnis.ausgabe_vollstaendig);
    assert_eq!(ziel.ende, Some(ziel.anzahl));
    assert!(ziel.bytes >= ZIEL);
    println!("RSS_MAX_KIB {max_rss}");
    assert!(
        max_rss < 128 * 1024,
        "Supervisor-RSS zu gross: {max_rss} KiB"
    );
}

/// Ziel, das bei der ersten Zeile wartet, bis die Kindwurzel tot ist, und dann
/// noch `fenster` lang blockiert. So ist der Kanal voll, waehrend die
/// Laufschleife das Ende festschreibt; erst danach wird zugestellt.
struct SpaetesZiel {
    pid_datei: PathBuf,
    fenster: Duration,
    gewartet: bool,
    nummern: Vec<u64>,
    ende: Option<u64>,
}

impl SpaetesZiel {
    fn neu(pid_datei: PathBuf, fenster: Duration) -> SpaetesZiel {
        SpaetesZiel {
            pid_datei,
            fenster,
            gewartet: false,
            nummern: Vec::new(),
            ende: None,
        }
    }
}

impl ZeilenZiel for SpaetesZiel {
    fn zeile(&mut self, zeile: Zeile) {
        if !self.gewartet {
            self.gewartet = true;
            let ende = Instant::now() + Duration::from_secs(30);
            let kind_pid = loop {
                if let Ok(daten) = PidDatei::lesen(&self.pid_datei)
                    && daten.kind_pid != 0
                {
                    break daten.kind_pid;
                }
                assert!(Instant::now() < ende, "PID-Datei ohne Kind-PID");
                thread::sleep(Duration::from_millis(5));
            };
            while prozess_lebt(kind_pid) && Instant::now() < ende {
                thread::sleep(Duration::from_millis(5));
            }
            thread::sleep(self.fenster);
        }
        let text = String::from_utf8_lossy(&zeile.inhalt);
        if let Some(rest) = text.strip_prefix("ENDE ") {
            self.ende = rest.trim().parse().ok();
            return;
        }
        let nummer = text
            .split(' ')
            .next()
            .unwrap_or("")
            .parse()
            .expect("Zeilennummer");
        self.nummern.push(nummer);
    }
}

/// Regression: Die Pumpen verwarfen Zeilen bei vollem Kanal, sobald ein
/// Beendigungsgrund feststand, und stellten danach weiter zu. Unter Last
/// (langsames Ziel) entstand so eine Luecke mitten im Strom, waehrend
/// `ausgabe_vollstaendig` true blieb. Das Ziel blockiert hier, bis die Wurzel
/// tot ist und die Laufschleife das Ende sicher gesehen hat (Fenster von zehn
/// Poll-Intervallen); alle Zeilen muessen trotzdem lueckenlos ankommen.
fn spaetes_ziel_erhaelt_alles(modus: &str, timeout: Option<Duration>, grund: Grund) {
    const ZEILEN: u64 = 200;
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let pid_datei = verzeichnis.path().join("lauf.pid");
    let mut konfiguration = grundkonfiguration(vec![
        OsString::from(modus),
        OsString::from((ZEILEN * 80).to_string()),
    ]);
    konfiguration.pid_datei = Some(pid_datei.clone());
    konfiguration.timeout = timeout;
    konfiguration.ausgabe_nachlauf_frist = Duration::from_secs(10);
    let ziel = Arc::new(Mutex::new(SpaetesZiel::neu(
        pid_datei,
        Duration::from_millis(200),
    )));
    let ergebnis = Supervisor::neu(konfiguration)
        .laufen(Arc::clone(&ziel), &Abbruch::neu())
        .expect("Lauf");
    let ziel = ziel.lock().expect("Ziel sperren");
    let erwartet: Vec<u64> = (0..ZEILEN).collect();
    assert_eq!(ziel.nummern, erwartet, "Zeilen verloren oder vertauscht");
    assert_eq!(ziel.ende, Some(ZEILEN));
    assert_eq!(ergebnis.grund, grund);
    assert!(
        ergebnis.ausgabe_vollstaendig,
        "{:?}",
        ergebnis.ausgabe_detail
    );
}

#[test]
fn spaetes_ziel_nach_wurzelende_verliert_keine_zeile() {
    spaetes_ziel_erhaelt_alles("schreibe", None, Grund::Beendet);
}

#[test]
fn spaetes_ziel_nach_timeout_verliert_keine_zeile() {
    spaetes_ziel_erhaelt_alles(
        "schreibe_dann_haengt",
        Some(Duration::from_millis(300)),
        Grund::Timeout,
    );
}

#[test]
fn timeout_raeumt_cgroup_mit_enkel() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let pid_datei = verzeichnis.path().join("lauf.pid");
    let enkel_datei = verzeichnis.path().join("enkel.pids");
    let mut konfiguration = grundkonfiguration(vec![
        OsString::from("enkel_setsid"),
        enkel_datei.as_os_str().to_owned(),
    ]);
    konfiguration.timeout = Some(Duration::from_millis(400));
    konfiguration.pid_datei = Some(pid_datei.clone());
    let ziel = Arc::new(Mutex::new(SammelZiel::neu()));
    let ergebnis = Supervisor::neu(konfiguration)
        .laufen(Arc::clone(&ziel), &Abbruch::neu())
        .expect("Lauf");
    assert_eq!(ergebnis.grund, Grund::Timeout);
    assert!(ergebnis.ueberlebende.is_empty());

    let daten = PidDatei::lesen(&pid_datei).expect("PID-Datei");
    assert!(!daten.cgroup_pfad.exists(), "cgroup blieb bestehen");
    assert!(!prozess_lebt(daten.kind_pid));
    let enkel = enkel_pids(&enkel_datei);
    assert!(!enkel.is_empty(), "keine Enkel-PIDs geschrieben");
    for pid in enkel {
        assert!(!prozess_lebt(pid), "Enkel {pid} lebt noch");
    }
}

#[test]
fn wurzelende_mit_enkel_meldet_rest_und_cgroup_kill() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let enkel_datei = verzeichnis.path().join("enkel.pids");
    let mut konfiguration = grundkonfiguration(vec![
        OsString::from("enkel_ignoriert_term"),
        enkel_datei.as_os_str().to_owned(),
    ]);
    konfiguration.term_frist = Duration::from_millis(500);
    konfiguration.kill_frist = Duration::from_millis(300);
    let kill_frist_ms = konfiguration.kill_frist.as_millis();
    let ergebnis = Supervisor::neu(konfiguration)
        .laufen(Arc::new(Mutex::new(SammelZiel::neu())), &Abbruch::neu())
        .expect("Lauf");

    assert_eq!(ergebnis.grund, Grund::Beendet);
    let enkel = enkel_pids(&enkel_datei);
    assert_eq!(enkel.len(), 1, "genau einen Enkel erwartet: {enkel:?}");
    let enkel_pid = enkel[0];
    let rest = ergebnis
        .rest_nach_wurzel
        .iter()
        .find(|wert| wert.pid == enkel_pid)
        .unwrap_or_else(|| panic!("Enkel fehlt im Rest: {:?}", ergebnis.rest_nach_wurzel));
    assert!(!rest.comm.is_empty(), "Enkel ohne Kommandoname im Rest");
    assert!(ergebnis.cgroup_kill, "cgroup_kill blieb false");
    assert!(
        ergebnis.nachlauf_ms >= kill_frist_ms,
        "nachlauf_ms zu klein: {}",
        ergebnis.nachlauf_ms
    );
    assert!(!prozess_lebt(enkel_pid), "Enkel lebt noch");
}

/// Regression: Der Restbestand wird erfasst, bevor `Beendet` sichtbar wird. Der
/// Testhaken haelt die Schleife nach dem Wurzelende an, bis ein Abbruch eintrifft
/// und der Waechter zwei Runden gedreht hat; dessen SIGTERM beendet den Enkel.
/// Der Enkel muss trotzdem im Rest stehen und der Grund `Beendet` bleiben.
#[test]
fn rest_nach_wurzel_bleibt_bei_spaetem_abbruch_erhalten() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let enkel_datei = verzeichnis.path().join("enkel.pids");
    let mut konfiguration = grundkonfiguration(vec![
        OsString::from("enkel_dann_exit"),
        enkel_datei.as_os_str().to_owned(),
    ]);
    konfiguration.testhaken_nach_wurzelende = Some(verzeichnis.path().to_path_buf());
    let abbruch = Abbruch::neu();
    let erreicht = verzeichnis.path().join("nach_wurzelende.reached");
    let ausloeser = thread::spawn({
        let abbruch = abbruch.clone();
        move || {
            let ende = Instant::now() + Duration::from_secs(30);
            while !erreicht.exists() && Instant::now() < ende {
                thread::sleep(Duration::from_millis(10));
            }
            abbruch.ausloesen();
        }
    });
    let ergebnis = Supervisor::neu(konfiguration)
        .laufen(Arc::new(Mutex::new(SammelZiel::neu())), &abbruch)
        .expect("Lauf");
    ausloeser.join().expect("Ausloeser");

    assert_eq!(ergebnis.grund, Grund::Beendet);
    let enkel = enkel_pids(&enkel_datei);
    assert_eq!(enkel.len(), 1, "genau einen Enkel erwartet: {enkel:?}");
    assert!(
        ergebnis
            .rest_nach_wurzel
            .iter()
            .any(|wert| wert.pid == enkel[0]),
        "Enkel fehlt im Rest: {:?}",
        ergebnis.rest_nach_wurzel
    );
    assert!(!prozess_lebt(enkel[0]), "Enkel lebt noch");
}

/// Regression: Der Hauptthread endet zuerst (Zombie in /proc), ein zweiter
/// Thread beendet den Prozess erst spaeter. Der Exit-Code muss trotzdem
/// eingesammelt werden (Selbsttest 1a meldete sonst `error` ohne exit_code).
#[test]
fn hauptthread_endet_vor_prozess_exit_code_bleibt_erhalten() {
    let python = PathBuf::from("/usr/bin/python3");
    if !python.exists() {
        eprintln!("python3 fehlt, Test uebersprungen");
        return;
    }
    let skript = "import ctypes,threading,os,time\n\
def t():\n    time.sleep(0.3); os._exit(7)\n\
threading.Thread(target=t).start()\n\
ctypes.CDLL(None).pthread_exit(None)\n";
    let mut konfiguration = grundkonfiguration(vec![
        OsString::from("-I"),
        OsString::from("-c"),
        OsString::from(skript),
    ]);
    konfiguration.programm = python;
    konfiguration.ausgabe_nachlauf_frist = Duration::from_secs(2);
    let ergebnis = Supervisor::neu(konfiguration)
        .laufen(Arc::new(Mutex::new(SammelZiel::neu())), &Abbruch::neu())
        .expect("Lauf");

    assert_eq!(ergebnis.grund, Grund::Beendet);
    assert_eq!(ergebnis.beendigung, Some(Beendigung::ExitCode(7)));
}

#[test]
fn wurzelende_ohne_enkel_meldet_leeren_rest_und_kein_cgroup_kill() {
    let mut konfiguration = grundkonfiguration(vec![OsString::from("exit"), OsString::from("0")]);
    konfiguration.term_frist = Duration::from_millis(100);
    konfiguration.kill_frist = Duration::from_millis(100);
    let ergebnis = Supervisor::neu(konfiguration)
        .laufen(Arc::new(Mutex::new(SammelZiel::neu())), &Abbruch::neu())
        .expect("Lauf");

    assert_eq!(ergebnis.grund, Grund::Beendet);
    assert!(
        ergebnis.rest_nach_wurzel.is_empty(),
        "unerwarteter Rest: {:?}",
        ergebnis.rest_nach_wurzel
    );
    assert!(!ergebnis.cgroup_kill, "cgroup_kill blieb true");
    assert!(
        ergebnis.nachlauf_ms < 500,
        "nachlauf_ms zu gross: {}",
        ergebnis.nachlauf_ms
    );
}

/// Abbruch eines Laufs, dessen Prozess auf SIGTERM endet: fertig lange vor der
/// `term_frist`, ohne cgroup.kill.
#[test]
fn abbruch_endet_vor_term_frist_wenn_cgroup_leer() {
    let pid_datei = tempfile::tempdir().expect("Tempverzeichnis");
    let pid_pfad = pid_datei.path().join("lauf.pid");
    let mut konfiguration = grundkonfiguration(vec![OsString::from("haengt")]);
    konfiguration.term_frist = Duration::from_secs(5);
    konfiguration.pid_datei = Some(pid_pfad.clone());
    let supervisor = Supervisor::neu(konfiguration);
    let abbruch = Abbruch::neu();
    let abbruch_lauf = abbruch.clone();
    let handle = thread::spawn(move || {
        supervisor.laufen(Arc::new(Mutex::new(SammelZiel::neu())), &abbruch_lauf)
    });
    let _ = warte_auf_pid_datei_mit_abbruch(&pid_pfad, &abbruch);
    let beginn = Instant::now();
    abbruch.ausloesen();
    let ergebnis =
        warte_auf_thread(handle, &abbruch, Duration::from_secs(10), "Lauf haengt").expect("Lauf");
    let dauer = beginn.elapsed();

    assert_eq!(ergebnis.grund, Grund::Abgebrochen);
    assert!(!ergebnis.cgroup_kill, "cgroup_kill trotz TERM-Ende");
    assert!(dauer < Duration::from_secs(2), "Abbruch dauerte {dauer:?}");
}

/// Endet das Kind auf SIGTERM mit eigenem Exitcode, traegt das Ergebnis diesen
/// Code (nicht SIGKILL), auch wenn `populated 0` vor dem Exit-Status erscheint.
#[test]
fn abbruch_mit_term_handler_liefert_eigenen_exitcode() {
    for _ in 0..15 {
        let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
        let bereit = verzeichnis.path().join("bereit");
        let pid_pfad = verzeichnis.path().join("lauf.pid");
        let mut konfiguration = grundkonfiguration(vec![
            OsString::from("term_exit_42"),
            bereit.as_os_str().to_owned(),
        ]);
        konfiguration.term_frist = Duration::from_secs(5);
        konfiguration.pid_datei = Some(pid_pfad.clone());
        let supervisor = Supervisor::neu(konfiguration);
        let abbruch = Abbruch::neu();
        let abbruch_lauf = abbruch.clone();
        let handle = thread::spawn(move || {
            supervisor.laufen(Arc::new(Mutex::new(SammelZiel::neu())), &abbruch_lauf)
        });
        let _ = warte_auf_pid_datei_mit_abbruch(&pid_pfad, &abbruch);
        let ende = Instant::now() + Duration::from_secs(10);
        while !bereit.exists() {
            assert!(Instant::now() < ende, "Kind wurde nicht bereit");
            thread::sleep(Duration::from_millis(5));
        }
        abbruch.ausloesen();
        let ergebnis = warte_auf_thread(handle, &abbruch, Duration::from_secs(10), "Lauf haengt")
            .expect("Lauf");
        assert_eq!(ergebnis.grund, Grund::Abgebrochen);
        assert_eq!(ergebnis.beendigung, Some(Beendigung::ExitCode(42)));
    }
}

/// Ein TERM-ignorierender Prozess wird weiterhin erst nach der `term_frist`
/// per cgroup.kill beendet.
#[test]
fn abbruch_killt_term_ignorierenden_prozess_erst_nach_frist() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let bereit = verzeichnis.path().join("bereit");
    let pid_pfad = verzeichnis.path().join("lauf.pid");
    let mut konfiguration = grundkonfiguration(vec![
        OsString::from("haengt_ignoriert_term"),
        bereit.as_os_str().to_owned(),
    ]);
    konfiguration.term_frist = Duration::from_millis(1500);
    konfiguration.pid_datei = Some(pid_pfad.clone());
    let supervisor = Supervisor::neu(konfiguration);
    let abbruch = Abbruch::neu();
    let abbruch_lauf = abbruch.clone();
    let handle = thread::spawn(move || {
        supervisor.laufen(Arc::new(Mutex::new(SammelZiel::neu())), &abbruch_lauf)
    });
    let _ = warte_auf_pid_datei_mit_abbruch(&pid_pfad, &abbruch);
    let ende = Instant::now() + Duration::from_secs(10);
    while !bereit.exists() {
        assert!(Instant::now() < ende, "Kind wurde nicht bereit");
        thread::sleep(Duration::from_millis(10));
    }
    let beginn = Instant::now();
    abbruch.ausloesen();
    let ergebnis =
        warte_auf_thread(handle, &abbruch, Duration::from_secs(10), "Lauf haengt").expect("Lauf");
    let dauer = beginn.elapsed();

    assert_eq!(ergebnis.grund, Grund::Abgebrochen);
    assert!(ergebnis.cgroup_kill, "cgroup_kill blieb false");
    assert!(
        dauer >= Duration::from_millis(1400),
        "zu frueh gekillt: {dauer:?}"
    );
}

#[test]
fn abbruch_handle_waehrend_lauf_beendet_baum() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let pid_datei = verzeichnis.path().join("lauf.pid");
    let enkel_datei = verzeichnis.path().join("enkel.pids");
    let mut konfiguration = grundkonfiguration(vec![
        OsString::from("enkel_setsid"),
        enkel_datei.as_os_str().to_owned(),
    ]);
    konfiguration.pid_datei = Some(pid_datei.clone());
    let supervisor = Supervisor::neu(konfiguration);
    let abbruch = Abbruch::neu();
    let abbruch_lauf = abbruch.clone();
    let handle = thread::spawn(move || {
        supervisor.laufen(Arc::new(Mutex::new(SammelZiel::neu())), &abbruch_lauf)
    });

    let daten = warte_auf_pid_datei_mit_abbruch(&pid_datei, &abbruch);
    warte_auf_enkel_datei_mit_abbruch(&enkel_datei, &abbruch);
    abbruch.ausloesen();
    let ergebnis = warte_auf_thread(
        handle,
        &abbruch,
        Duration::from_secs(10),
        "Supervisor reagierte nicht auf das Abbruch-Handle",
    )
    .expect("Lauf");

    assert_eq!(ergebnis.grund, Grund::Abgebrochen);
    assert!(!daten.cgroup_pfad.exists(), "cgroup blieb bestehen");
    assert!(!prozess_lebt(daten.kind_pid));
    let enkel = enkel_pids(&enkel_datei);
    assert!(!enkel.is_empty(), "keine Enkel-PIDs geschrieben");
    for pid in enkel {
        assert!(!prozess_lebt(pid), "Enkel {pid} lebt noch");
    }
}

#[test]
fn kill_neun_des_supervisors_recovery_beendet_waisen() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let pid_datei = verzeichnis.path().join("lauf.pid");
    let enkel_datei = verzeichnis.path().join("enkel.pids");
    let mut supervisor_prozess = Command::new(testkind())
        .arg("supervisor")
        .arg(&pid_datei)
        .arg(cgroup_wurzel())
        .arg("enkel_setsid")
        .arg(&enkel_datei)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("Supervisor starten");
    let daten = warte_auf_pid_datei_mit_prozess(&pid_datei, &mut supervisor_prozess);
    warte_auf_enkel_datei_mit_prozess(&enkel_datei, &mut supervisor_prozess);
    supervisor_prozess.kill().expect("SIGKILL an Supervisor");
    warte_auf_prozess(
        &mut supervisor_prozess,
        Duration::from_secs(10),
        "SIGKILL-Supervisor",
    );

    let aktion = kalnor_runner::recover(&pid_datei).expect("Recovery");
    assert_eq!(aktion, RecoveryAktion::Beendet);
    assert!(!daten.cgroup_pfad.exists(), "cgroup blieb bestehen");
    assert!(!prozess_lebt(daten.kind_pid));
    let enkel = enkel_pids(&enkel_datei);
    assert!(!enkel.is_empty(), "keine Enkel-PIDs geschrieben");
    for pid in enkel {
        assert!(!prozess_lebt(pid), "Enkel {pid} lebt noch");
    }
    let zweite = kalnor_runner::recover(&pid_datei).expect("zweite Recovery");
    assert_eq!(zweite, RecoveryAktion::CgroupVerschwunden);
}

#[test]
fn zwei_parallele_laeufe_stoeren_sich_nicht() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let pid_a = verzeichnis.path().join("a.pid");
    let pid_b = verzeichnis.path().join("b.pid");
    let mut lauf_a = Command::new(testkind())
        .arg("supervisor")
        .arg(&pid_a)
        .arg(cgroup_wurzel())
        .arg("haengt")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("Lauf A starten");
    let mut lauf_b = Command::new(testkind())
        .arg("supervisor")
        .arg(&pid_b)
        .arg(cgroup_wurzel())
        .arg("haengt")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("Lauf B starten");
    let daten_a = warte_auf_pid_datei_mit_prozess(&pid_a, &mut lauf_a);
    let daten_b = warte_auf_pid_datei_mit_prozess(&pid_b, &mut lauf_b);
    assert_ne!(daten_a.kind_pid, 0);
    assert_ne!(daten_b.kind_pid, 0);

    sende_signal(daten_a.supervisor_pid, "KILL");
    warte_auf_prozess(&mut lauf_a, Duration::from_secs(10), "Lauf A");
    assert_eq!(
        kalnor_runner::recover(&pid_a).expect("Recovery A"),
        RecoveryAktion::Beendet
    );
    assert!(!daten_a.cgroup_pfad.exists(), "cgroup A blieb bestehen");
    assert!(!prozess_lebt(daten_a.kind_pid));
    assert!(prozess_lebt(daten_b.supervisor_pid));
    assert!(daten_b.cgroup_pfad.exists(), "cgroup B verschwand");
    assert!(prozess_lebt(daten_b.kind_pid));

    sende_signal(daten_b.supervisor_pid, "KILL");
    warte_auf_prozess(&mut lauf_b, Duration::from_secs(10), "Lauf B");
    assert_eq!(
        kalnor_runner::recover(&pid_b).expect("Recovery B"),
        RecoveryAktion::Beendet
    );
}

#[test]
fn fremde_pid_wird_nie_signalisiert() {
    let mut fremder = Command::new(testkind())
        .arg("haengt")
        .spawn()
        .expect("Fremdprozess");
    let cgroup = LaufCgroup::vorbereiten(&neue_run_id(), &cgroup_wurzel()).expect("Lauf-cgroup");
    let signalisiert = kalnor_runner::prozess::signalisiere_cgroup_mitglied(
        fremder.id(),
        cgroup.anzeige_pfad(),
        Signal::KILL,
    )
    .expect("Signalpruefung");
    assert!(!signalisiert, "fremde PID wurde signalisiert");
    assert!(prozess_lebt(fremder.id()));

    let _ = cgroup.kill();
    let _ = cgroup.warte_auf_leer(Duration::from_secs(1));
    let _ = cgroup.entfernen();
    fremder.kill().expect("Fremdprozess beenden");
    warte_auf_prozess(&mut fremder, Duration::from_secs(10), "Fremdprozess");
}

#[test]
fn blockierendes_ziel_verzoegert_timeout_nicht() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let pid_datei = verzeichnis.path().join("lauf.pid");
    let mut konfiguration = grundkonfiguration(vec![OsString::from("zeile_dann_haengt")]);
    konfiguration.timeout = Some(Duration::from_millis(200));
    konfiguration.term_frist = Duration::from_millis(100);
    konfiguration.kill_frist = Duration::from_millis(100);
    konfiguration.pid_datei = Some(pid_datei.clone());
    let supervisor = Supervisor::neu(konfiguration);
    let abbruch = Abbruch::neu();
    let abbruch_lauf = abbruch.clone();
    let handle = thread::spawn(move || supervisor.laufen(BlockierZiel, &abbruch_lauf));
    let daten = warte_auf_pid_datei_mit_abbruch(&pid_datei, &abbruch);
    warte_bis_tot(daten.kind_pid, Duration::from_secs(2));
    let ergebnis = warte_auf_thread(
        handle,
        &abbruch,
        Duration::from_secs(2),
        "Supervisor endete nicht nach Timeout",
    )
    .expect("Lauf");
    assert_eq!(ergebnis.grund, Grund::Timeout);
    assert!(ergebnis.ziel_blockiert);
    assert!(!daten.cgroup_pfad.exists(), "cgroup blieb bestehen");
}

#[test]
fn lange_zeile_wird_in_teile_zerlegt() {
    let mut konfiguration = grundkonfiguration(vec![
        OsString::from("schreibe_lange_zeile"),
        OsString::from("100"),
    ]);
    konfiguration.max_zeilenlaenge = 32;
    let ziel = Arc::new(Mutex::new(SammelZiel::neu()));
    let ergebnis = Supervisor::neu(konfiguration)
        .laufen(Arc::clone(&ziel), &Abbruch::neu())
        .expect("Lauf");
    assert_eq!(ergebnis.grund, Grund::Beendet);
    let zeilen = ziel.lock().expect("Ziel sperren").zeilen();
    let teile: Vec<&Zeile> = zeilen
        .iter()
        .filter(|zeile| zeile.kanal == Kanal::Stdout)
        .collect();
    assert!(teile.len() > 1, "Zeile wurde nicht zerlegt");
    assert!(
        teile
            .iter()
            .take(teile.len() - 1)
            .all(|zeile| !zeile.zeile_endet),
        "alle Teile ausser dem letzten muessen als Fortsetzung markiert sein"
    );
    assert!(teile.last().is_some_and(|zeile| zeile.zeile_endet));
    assert!(teile.iter().all(|zeile| zeile.inhalt.len() <= 32));
    let gesamt: usize = teile.iter().map(|zeile| zeile.inhalt.len()).sum();
    assert_eq!(gesamt, 100);
}

#[test]
fn zeile_exakt_max_wird_nicht_geteilt() {
    let mut konfiguration = grundkonfiguration(vec![
        OsString::from("schreibe_lange_zeile"),
        OsString::from("32"),
    ]);
    konfiguration.max_zeilenlaenge = 32;
    let ziel = Arc::new(Mutex::new(SammelZiel::neu()));
    let ergebnis = Supervisor::neu(konfiguration)
        .laufen(Arc::clone(&ziel), &Abbruch::neu())
        .expect("Lauf");
    assert_eq!(ergebnis.grund, Grund::Beendet);
    let zeilen = ziel.lock().expect("Ziel sperren").zeilen();
    let teile: Vec<&Zeile> = zeilen
        .iter()
        .filter(|zeile| zeile.kanal == Kanal::Stdout)
        .collect();
    assert_eq!(teile.len(), 1);
    assert!(teile[0].zeile_endet);
    assert_eq!(teile[0].inhalt.len(), 32);
}

#[test]
fn sehr_kurzlebiges_kind_200_mal_ohne_fehlalarm() {
    for _ in 0..200 {
        let konfiguration = grundkonfiguration(vec![OsString::from("kurz_ohne_newline")]);
        let ergebnis = Supervisor::neu(konfiguration)
            .laufen(Arc::new(Mutex::new(SammelZiel::neu())), &Abbruch::neu())
            .expect("kurzlebiges Kind meldete fälschlich einen Beitrittsfehler");
        assert_eq!(ergebnis.grund, Grund::Beendet);
        assert!(ergebnis.ausgabe_vollstaendig);
    }
}

#[test]
fn env_nicht_erlaubte_variablen_kommen_nicht_an() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let ausgabe = verzeichnis.path().join("env.txt");
    let mut supervisor_prozess = Command::new(testkind())
        .arg("supervisor_env")
        .arg(&ausgabe)
        .arg(cgroup_wurzel())
        .arg("env")
        .env("KALNOR_TEST_DROP", "1")
        .env("KALNOR_TEST_ALLOWED", "7")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("Supervisor starten");
    let status = warte_auf_prozess(
        &mut supervisor_prozess,
        Duration::from_secs(10),
        "Supervisor env",
    );
    assert!(status.success());
    let text = fs::read_to_string(&ausgabe).expect("Umgebung lesen");
    assert!(text.lines().any(|zeile| zeile == "KALNOR_TEST_SET=1"));
    assert!(text.lines().any(|zeile| zeile == "KALNOR_TEST_ALLOWED=7"));
    assert!(
        !text
            .lines()
            .any(|zeile| zeile.starts_with("KALNOR_TEST_DROP="))
    );
}

#[test]
fn rohstrom_ist_bytegenau_getrennt_nach_kanaelen() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let rohstrom_verzeichnis = verzeichnis.path().join("roh");
    let mut konfiguration = grundkonfiguration(vec![OsString::from("rohstrom_test")]);
    konfiguration.rohstrom_verzeichnis = Some(rohstrom_verzeichnis.clone());
    let run_id = konfiguration.run_id.clone();
    let ziel = Arc::new(Mutex::new(SammelZiel::neu()));
    let ergebnis = Supervisor::neu(konfiguration)
        .laufen(Arc::clone(&ziel), &Abbruch::neu())
        .expect("Lauf");
    assert_eq!(ergebnis.grund, Grund::Beendet);
    assert!(ergebnis.ausgabe_vollstaendig);

    let stdout = roh_dekomprimieren(&rohstrom_verzeichnis.join(format!("{run_id}.stdout.zst")));
    let stderr = roh_dekomprimieren(&rohstrom_verzeichnis.join(format!("{run_id}.stderr.zst")));
    assert_eq!(stdout, b"zeile1\nletzte_ohne_newline".to_vec());
    let mut erwartet_stderr = vec![b'b'; 300];
    erwartet_stderr.push(b'\n');
    assert_eq!(stderr, erwartet_stderr);
}

#[test]
fn rohstrom_aufraeumen_laesst_fremde_dateien_stehen() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let eigener = verzeichnis
        .path()
        .join("run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.stdout.zst");
    let fremd_muster = verzeichnis
        .path()
        .join("run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.jsonl.zst");
    let fremd_name = verzeichnis.path().join("run_wichtig.stdout.zst");
    let fremde_text = verzeichnis.path().join("fremd.txt");
    let alter = SystemTime::UNIX_EPOCH;
    for pfad in [&eigener, &fremd_muster, &fremd_name, &fremde_text] {
        File::create(pfad)
            .and_then(|datei| datei.set_modified(alter))
            .expect("Datei anlegen");
    }

    let geloescht =
        kalnor_runner::rohstrom_aufraeumen(verzeichnis.path(), Duration::from_secs(3600))
            .expect("Aufraeumen");
    assert_eq!(geloescht, 1);
    assert!(!eigener.exists(), "eigene Rohstromdatei blieb");
    assert!(
        fremd_muster.exists(),
        "fremde Datei mit altem Muster wurde geloescht"
    );
    assert!(
        fremd_name.exists(),
        "fremde Datei mit ungueltiger Lauf-ID wurde geloescht"
    );
    assert!(fremde_text.exists(), "fremde Textdatei wurde geloescht");
}

#[test]
fn fehlende_cgroup_voraussetzung_ergibt_eigenen_fehler() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let mut konfiguration = grundkonfiguration(vec![OsString::from("exit"), OsString::from("0")]);
    konfiguration.cgroup_wurzel = verzeichnis.path().to_path_buf();
    let ergebnis = Supervisor::neu(konfiguration)
        .laufen(Arc::new(Mutex::new(SammelZiel::neu())), &Abbruch::neu());
    match ergebnis {
        Err(SupervisorFehler::Cgroup(CgroupFehler::KeinCgroup2Dateisystem)) => {}
        _ => panic!("erwarteter cgroup-Fehler fehlt: {ergebnis:?}"),
    }
}

#[test]
fn relative_cgroup_wurzel_wird_abgelehnt() {
    let mut konfiguration = grundkonfiguration(vec![OsString::from("exit"), OsString::from("0")]);
    konfiguration.cgroup_wurzel = PathBuf::from("relative/cgroup");
    let ergebnis = Supervisor::neu(konfiguration)
        .laufen(Arc::new(Mutex::new(SammelZiel::neu())), &Abbruch::neu());
    match ergebnis {
        Err(SupervisorFehler::Cgroup(CgroupFehler::WurzelNichtAbsolut)) => {}
        _ => panic!("erwarteter Fehler WurzelNichtAbsolut fehlt: {ergebnis:?}"),
    }
}

#[test]
fn max_zeilenlaenge_null_wird_abgelehnt() {
    let mut konfiguration = grundkonfiguration(vec![OsString::from("exit"), OsString::from("0")]);
    konfiguration.max_zeilenlaenge = 0;
    let ergebnis = Supervisor::neu(konfiguration)
        .laufen(Arc::new(Mutex::new(SammelZiel::neu())), &Abbruch::neu());
    match ergebnis {
        Err(SupervisorFehler::Konfiguration(_)) => {}
        _ => panic!("erwarteter Konfigurationsfehler fehlt: {ergebnis:?}"),
    }
}

fn toter_supervisor() -> (u32, u64) {
    let mut kind = Command::new(testkind())
        .arg("exit")
        .arg("0")
        .spawn()
        .expect("toten Supervisor starten");
    let pid = kind.id();
    let startzeit = kalnor_runner::ProzessStat::lesen(pid)
        .expect("Startzeit lesen")
        .startzeit;
    warte_auf_prozess(&mut kind, Duration::from_secs(10), "toter Supervisor");
    (pid, startzeit)
}

#[test]
fn recover_supervisor_lebt_laesst_alles_stehen() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let pid_datei = verzeichnis.path().join("lauf.pid");
    let eigene_pid = std::process::id();
    let eigene_startzeit = kalnor_runner::ProzessStat::lesen(eigene_pid)
        .expect("Startzeit lesen")
        .startzeit;
    PidDatei::schreiben(
        &pid_datei,
        PidDatei {
            cgroup_pfad: PathBuf::from(
                "/sys/fs/cgroup/kein/kalnor/run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            ),
            supervisor_pid: eigene_pid,
            supervisor_startzeit: eigene_startzeit,
            kind_pid: 0,
            kind_startzeit: 0,
        },
    )
    .expect("PID-Datei schreiben");
    let aktion = kalnor_runner::recover(&pid_datei).expect("Recovery");
    assert_eq!(aktion, RecoveryAktion::SupervisorLebt);
    assert!(pid_datei.exists(), "PID-Datei verschwand");
}

#[test]
fn recover_kind_pid_null_behandelt_wie_jeden_fall() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let pid_datei = verzeichnis.path().join("lauf.pid");
    let (supervisor_pid, supervisor_startzeit) = toter_supervisor();
    let cgroup = LaufCgroup::vorbereiten(&neue_run_id(), &cgroup_wurzel()).expect("Lauf-cgroup");
    let cgroup_pfad = cgroup.pfad().to_path_buf();
    PidDatei::schreiben(
        &pid_datei,
        PidDatei {
            cgroup_pfad: cgroup_pfad.clone(),
            supervisor_pid,
            supervisor_startzeit,
            kind_pid: 0,
            kind_startzeit: 0,
        },
    )
    .expect("PID-Datei schreiben");
    let aktion = kalnor_runner::recover(&pid_datei).expect("Recovery");
    assert_eq!(aktion, RecoveryAktion::Beendet);
    assert!(!cgroup_pfad.exists(), "cgroup blieb bestehen");
    assert!(
        pid_datei.exists(),
        "PID-Datei darf erst nach dem Ledger-Schritt verschwinden"
    );
}

#[test]
fn recover_cgroup_schon_weg_meldet_verschwunden() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let pid_datei = verzeichnis.path().join("lauf.pid");
    let (supervisor_pid, supervisor_startzeit) = toter_supervisor();
    PidDatei::schreiben(
        &pid_datei,
        PidDatei {
            cgroup_pfad: PathBuf::from(
                "/sys/fs/cgroup/kein/kalnor/run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            ),
            supervisor_pid,
            supervisor_startzeit,
            kind_pid: 42,
            kind_startzeit: 7,
        },
    )
    .expect("PID-Datei schreiben");
    let aktion = kalnor_runner::recover(&pid_datei).expect("Recovery");
    assert_eq!(aktion, RecoveryAktion::CgroupVerschwunden);
    assert!(
        pid_datei.exists(),
        "PID-Datei darf der Runner nicht loeschen"
    );
}

#[test]
fn beitrittsfehler_ergibt_startfehler_ohne_reste() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let trampolin = verzeichnis.path().join("trampolin.sh");
    fs::write(&trampolin, "#!/bin/sh\nexit 64\n").expect("Trampolin schreiben");
    let mut permissions = fs::metadata(&trampolin).expect("Metadaten").permissions();
    use std::os::unix::fs::PermissionsExt;
    permissions.set_mode(0o755);
    fs::set_permissions(&trampolin, permissions).expect("Trampolin ausfuehrbar machen");

    let pid_datei = verzeichnis.path().join("lauf.pid");
    let mut konfiguration = grundkonfiguration(vec![OsString::from("exit"), OsString::from("0")]);
    konfiguration.trampolin = trampolin;
    konfiguration.pid_datei = Some(pid_datei.clone());
    let ergebnis = Supervisor::neu(konfiguration)
        .laufen(Arc::new(Mutex::new(SammelZiel::neu())), &Abbruch::neu());
    match ergebnis {
        Err(SupervisorFehler::KindBeitritt(_)) => {}
        _ => panic!("erwarteter Beitrittsfehler fehlt: {ergebnis:?}"),
    }
    let daten = PidDatei::lesen(&pid_datei).expect("PID-Datei");
    assert_eq!(daten.kind_pid, 0);
    assert!(!daten.cgroup_pfad.exists(), "cgroup blieb bestehen");
}

/// Trampolin, das der cgroup beitritt, den Beitritt in `$BEIGETRETEN` meldet und dann
/// ohne Handschlag haengt; liefert die Konfiguration und den Pfad der Meldung.
fn haengt_vor_dem_handschlag(verzeichnis: &Path) -> (SupervisorKonfiguration, PathBuf, PathBuf) {
    let beigetreten = verzeichnis.join("beigetreten");
    let trampolin = verzeichnis.join("trampolin.sh");
    fs::write(
        &trampolin,
        "#!/bin/sh\necho $$ > \"$2/cgroup.procs\" || exit 64\necho ja > \"$BEIGETRETEN\"\nexec sleep 30\n",
    )
    .expect("Trampolin schreiben");
    let mut permissions = fs::metadata(&trampolin).expect("Metadaten").permissions();
    use std::os::unix::fs::PermissionsExt;
    permissions.set_mode(0o755);
    fs::set_permissions(&trampolin, permissions).expect("Trampolin ausfuehrbar machen");

    let pid_pfad = verzeichnis.join("lauf.pid");
    let mut konfiguration = grundkonfiguration(vec![OsString::from("haengt")]);
    konfiguration.trampolin = trampolin;
    konfiguration.pid_datei = Some(pid_pfad.clone());
    konfiguration.env_explizit.insert(
        "BEIGETRETEN".to_owned(),
        beigetreten.to_string_lossy().into_owned(),
    );
    konfiguration
        .env_explizit
        .insert("PATH".to_owned(), std::env::var("PATH").unwrap_or_default());
    (konfiguration, beigetreten, pid_pfad)
}

/// Trifft das SIGTERM eines Abbruchs das Kind nach dem cgroup-Beitritt, aber vor
/// dem Handschlag, endet der Lauf als Abbruch und nicht als Beitrittsfehler.
/// Das Trampolin haelt zwischen Beitritt und Handschlag an, bis der Abbruch kommt.
#[test]
fn abbruch_vor_dem_handschlag_bleibt_abbruch() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let (mut konfiguration, beigetreten, pid_pfad) = haengt_vor_dem_handschlag(verzeichnis.path());
    konfiguration.term_frist = Duration::from_secs(5);
    let supervisor = Supervisor::neu(konfiguration);
    let abbruch = Abbruch::neu();
    let abbruch_lauf = abbruch.clone();
    let handle = thread::spawn(move || {
        supervisor.laufen(Arc::new(Mutex::new(SammelZiel::neu())), &abbruch_lauf)
    });
    let ende = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(&beigetreten).is_ok_and(|text| !text.is_empty()) {
        if Instant::now() >= ende {
            abbruch.ausloesen();
            panic!("Trampolin trat der cgroup nicht bei");
        }
        thread::sleep(Duration::from_millis(10));
    }
    abbruch.ausloesen();
    let ergebnis = warte_auf_thread(handle, &abbruch, Duration::from_secs(10), "Lauf haengt");

    let ergebnis = match ergebnis {
        Ok(ergebnis) => ergebnis,
        Err(fehler) => panic!("Abbruch vor dem Handschlag endete als Fehler: {fehler:?}"),
    };
    assert_eq!(ergebnis.grund, Grund::Abgebrochen);
    assert_eq!(ergebnis.beendigung, Some(Beendigung::Signal(15)));
    assert!(ergebnis.cgroup_entfernt, "cgroup nicht entfernt");
    assert!(ergebnis.ueberlebende.is_empty(), "Ueberlebende");
    let daten = PidDatei::lesen(&pid_pfad).expect("PID-Datei");
    assert!(!daten.cgroup_pfad.exists(), "cgroup blieb bestehen");
}

/// Wie beim Abbruch: Laeuft das Zeitlimit ab, waehrend das Kind zwischen Beitritt und
/// Handschlag haengt, endet der Lauf als Zeitlimit und nicht als Beitrittsfehler. Die
/// Beitrittsfrist ist laenger als das Zeitlimit, damit nur das Zeitlimit greifen kann.
#[test]
fn zeitlimit_vor_dem_handschlag_bleibt_zeitlimit() {
    let verzeichnis = tempfile::tempdir().expect("Tempverzeichnis");
    let (mut konfiguration, beigetreten, pid_pfad) = haengt_vor_dem_handschlag(verzeichnis.path());
    konfiguration.timeout = Some(Duration::from_secs(2));
    konfiguration.beitritt_frist = Duration::from_secs(30);
    konfiguration.term_frist = Duration::from_secs(5);
    let supervisor = Supervisor::neu(konfiguration);
    let abbruch = Abbruch::neu();
    let abbruch_lauf = abbruch.clone();
    let handle = thread::spawn(move || {
        supervisor.laufen(Arc::new(Mutex::new(SammelZiel::neu())), &abbruch_lauf)
    });
    let ergebnis = warte_auf_thread(handle, &abbruch, Duration::from_secs(20), "Lauf haengt");

    let ergebnis = match ergebnis {
        Ok(ergebnis) => ergebnis,
        Err(fehler) => panic!("Zeitlimit vor dem Handschlag endete als Fehler: {fehler:?}"),
    };
    assert!(
        fs::read_to_string(&beigetreten).is_ok_and(|text| !text.is_empty()),
        "Trampolin trat der cgroup nicht bei"
    );
    assert_eq!(ergebnis.grund, Grund::Timeout);
    assert!(ergebnis.cgroup_entfernt, "cgroup nicht entfernt");
    assert!(ergebnis.ueberlebende.is_empty(), "Ueberlebende");
    let daten = PidDatei::lesen(&pid_pfad).expect("PID-Datei");
    assert!(!daten.cgroup_pfad.exists(), "cgroup blieb bestehen");
}
