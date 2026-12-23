//! Prozess-Bausteine fuer Fremdprogramme, die Kalnor nur fuer eine Abfrage startet (genutzt
//! vom Sondenlaeufer `einstellungen::sonde`): [`befehl`] baut den Befehl mit leerer
//! Umgebung, neutralem Verzeichnis und eigener Prozessgruppe, [`Gruppe`] beendet bei Frist oder
//! Verwerfen die ganze Gruppe samt Nachkommen (TERM, nach kurzer Gnadenfrist KILL). Nachkommen,
//! die die Gruppe verlassen (`setsid`, `setpgid`), erfasst eine Marke in der Umgebung: alle
//! Prozesse, die sie tragen, bekommen ebenfalls KILL (siehe [`Gruppe::beenden`]). Dazu kommen
//! die nicht blockierenden Leser. Die Huelle (bwrap mit PID-Namespace) legt der Sondenlaeufer
//! darueber.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Read};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::{
    Pid, PidfdFlags, Signal, WaitIdOptions, kill_process_group, pidfd_open, pidfd_send_signal,
    waitid,
};

/// Zeit zwischen TERM und KILL an die Prozessgruppe.
const GNADENFRIST: Duration = Duration::from_millis(300);
/// Wartezeit auf noch offene Ausgabekanaele, nachdem der gestartete Prozess selbst beendet ist.
pub(crate) const NACHLAUF: Duration = Duration::from_millis(250);
/// Hoechste Wartezeit je `poll`-Aufruf.
const POLL_SCHRITT: Duration = Duration::from_millis(50);
/// Name der Umgebungsvariable, die jeden Hilfsprozess samt Nachkommen kennzeichnet.
pub(crate) const MARKE_NAME: &str = "KALNOR_HILFSPROZESS";
/// Hoechste Zahl von Durchgaengen beim Beenden markierter Prozesse (ein Durchgang findet
/// auch Nachkommen, die waehrend des vorigen entstanden sind).
const MARKE_DURCHGAENGE: usize = 5;
/// So viel von `/proc/<pid>/environ` wird nach der Marke durchsucht.
const MARKE_ENVIRON_GRENZE: u64 = 1024 * 1024;

/// Umgebung fuer `codex app-server`: dieselbe Erlaubtliste wie beim echten Codex-Lauf
/// (`HOME` und `CODEX_HOME` fuer die Anmeldung, `PATH`, Sprache), kein `OPENAI_*`, kein
/// `CODEX_API_KEY`, nichts von DeepSeek, Kimi oder Kalnor.
#[must_use]
pub fn umgebung_codex() -> BTreeMap<String, String> {
    kalnor_runner::codex_kind_env()
}

/// Baut den Befehl: leere Umgebung plus `umgebung`, neutrales Arbeitsverzeichnis `/`, eigene
/// Prozessgruppe, stdin leer. Ausgabekanaele setzt der Aufrufer.
///
/// Ein relatives Programm mit Verzeichnisanteil (`./bin/codex`) wird vorher gegen das
/// Arbeitsverzeichnis des Aufrufers aufgeloest (ohne Symlinks): das neutrale Verzeichnis
/// `/` darf es nicht ins Leere zeigen lassen. Ein blosser Name (`codex`) bleibt eine
/// Suche ueber `PATH`.
pub fn befehl(programm: &Path, argumente: &[&str], umgebung: &BTreeMap<String, String>) -> Command {
    let mut befehl = Command::new(programm_absolut(programm));
    befehl
        .args(argumente)
        .env_clear()
        .envs(umgebung)
        .current_dir("/")
        .process_group(0)
        .stdin(Stdio::null());
    befehl
}

fn programm_absolut(programm: &Path) -> PathBuf {
    if programm.is_relative()
        && programm.components().count() > 1
        && let Ok(absolut) = std::path::absolute(programm)
    {
        return absolut;
    }
    programm.to_path_buf()
}

/// Ein gestarteter Hilfsprozess samt Prozessgruppe. Beim Verwerfen endet die ganze Gruppe.
pub struct Gruppe {
    kind: Child,
    beendet: bool,
    marke: String,
}

impl Gruppe {
    /// Startet `befehl` (siehe [`befehl`]) mit einer eindeutigen Marke in der Umgebung.
    ///
    /// # Errors
    ///
    /// Gibt I/O-Fehler zurück, wenn der Hilfsprozess nicht gestartet werden kann.
    pub fn starten(befehl: &mut Command) -> std::io::Result<Self> {
        static ZAEHLER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let marke = format!(
            "{}-{nanos}-{}",
            std::process::id(),
            ZAEHLER.fetch_add(1, Ordering::Relaxed)
        );
        befehl.env(MARKE_NAME, &marke);
        Ok(Self {
            kind: befehl.spawn()?,
            beendet: false,
            marke,
        })
    }

    /// Gibt einen veränderlichen Zugriff auf den gestarteten Kindprozess zurück.
    pub fn kind(&mut self) -> &mut Child {
        &mut self.kind
    }

    /// Hat der gestartete Prozess selbst geendet? Sammelt ihn dabei nicht ein: solange er
    /// nicht eingesammelt ist, bleibt seine PID (und damit die Gruppen-ID) belegt.
    pub(crate) fn ist_beendet(&self) -> bool {
        let pid = Pid::from_child(&self.kind);
        match waitid(
            rustix::process::WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) {
            Ok(status) => status.is_some(),
            // Nicht (mehr) unser Kind: nichts zu warten.
            Err(_) => true,
        }
    }

    /// Beendet die ganze Prozessgruppe: TERM, nach der Gnadenfrist KILL, dann einsammeln.
    ///
    /// Signale gehen nur an eine Gruppe, deren Anfuehrer noch nicht eingesammelt ist (auch
    /// als Zombie haelt er PID und Gruppen-ID belegt): nie an eine gespeicherte, schon
    /// eingesammelte PID. `Gruppe` sammelt deshalb erst nach dem KILL ein. Danach bekommt
    /// jeder Prozess KILL, der die Marke dieser Gruppe in seiner Umgebung traegt: so fallen
    /// auch Nachkommen, die mit `setsid` oder `setpgid` aus der Gruppe ausgetreten sind
    /// (sie erben die Umgebung). Grenze: ein Programm, das seine Umgebung absichtlich
    /// leert, entkommt; das saubere Mittel dagegen waere eine cgroup (die Laeufe mit Huelle
    /// nutzen sie). Mehrfacher Aufruf ist harmlos.
    pub fn beenden(&mut self) {
        if self.beendet {
            return;
        }
        self.beendet = true;
        let gruppe = Pid::from_child(&self.kind);
        let _ = kill_process_group(gruppe, Signal::TERM);
        let ende = Instant::now() + GNADENFRIST;
        while Instant::now() < ende && !self.ist_beendet() {
            std::thread::sleep(Duration::from_millis(10));
        }
        // Nachkommen, die TERM ignorieren oder den Anfuehrer ueberleben, fallen hier.
        let _ = kill_process_group(gruppe, Signal::KILL);
        // Der gestartete Prozess kann die Gruppe verlassen haben (`setpgid`, `setsid`): dann
        // trifft das Gruppen-KILL ihn nicht, und `wait` wuerde ewig blockieren. Er ist noch
        // nicht eingesammelt, seine PID also nicht neu vergeben: KILL direkt an ihn.
        let _ = self.kind.kill();
        let _ = self.kind.wait();
        marke_beenden(&self.marke);
    }
}

/// Liest, ob `/proc/<pid>/environ` die Zeile `muster` (`NAME=Wert`) enthaelt.
fn hat_marke(pid: u32, muster: &[u8]) -> bool {
    let Ok(datei) = std::fs::File::open(format!("/proc/{pid}/environ")) else {
        return false;
    };
    let mut bytes = Vec::new();
    if datei
        .take(MARKE_ENVIRON_GRENZE)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return false;
    }
    bytes.split(|b| *b == 0).any(|eintrag| eintrag == muster)
}

/// Schickt KILL an jeden Prozess dieses Benutzers, dessen Umgebung die Marke traegt.
/// Signalisiert wird ueber einen pidfd, der vor der zweiten Pruefung geoeffnet wird: endet der
/// Prozess dazwischen und die PID wird neu vergeben, trifft das Signal nie den Neuen.
fn marke_beenden(marke: &str) {
    let muster = format!("{MARKE_NAME}={marke}").into_bytes();
    let eigene = std::process::id();
    for _ in 0..MARKE_DURCHGAENGE {
        let Ok(proc) = std::fs::read_dir("/proc") else {
            return;
        };
        let mut getroffen = false;
        for eintrag in proc.flatten() {
            let Some(pid) = eintrag
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
                .filter(|pid| *pid != eigene)
            else {
                continue;
            };
            if !hat_marke(pid, &muster) {
                continue;
            }
            let Some(pid_wert) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
                continue;
            };
            let Ok(pidfd) = pidfd_open(pid_wert, PidfdFlags::empty()) else {
                continue;
            };
            if hat_marke(pid, &muster) && pidfd_send_signal(&pidfd, Signal::KILL).is_ok() {
                getroffen = true;
            }
        }
        if !getroffen {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Drop for Gruppe {
    fn drop(&mut self) {
        self.beenden();
    }
}

/// Stellt einen Lesekanal auf nicht blockierend um.
///
/// # Errors
///
/// Gibt I/O-Fehler zurück, wenn `ioctl(FIONBIO)` auf dem Kanal fehlschlägt.
pub fn nicht_blockierend(kanal: &impl AsFd) -> std::io::Result<()> {
    rustix::io::ioctl_fionbio(kanal, true).map_err(std::io::Error::from)
}

/// Wartet bis `ende`, hoechstens `POLL_SCHRITT`, bis einer der Kanaele lesbar (oder
/// geschlossen) ist.
pub fn warte_lesbar(kanaele: &[BorrowedFd<'_>], ende: Instant) {
    let rest = ende
        .saturating_duration_since(Instant::now())
        .min(POLL_SCHRITT);
    let zeit = Timespec {
        tv_sec: 0,
        tv_nsec: i64::from(rest.subsec_nanos()),
    };
    let mut felder: Vec<PollFd<'_>> = kanaele
        .iter()
        .map(|k| PollFd::from_borrowed_fd(*k, PollFlags::IN))
        .collect();
    let _ = poll(&mut felder, Some(&zeit));
}

/// Ergebnis eines nicht blockierenden Leseversuchs.
pub enum Gelesen {
    /// Es kamen Bytes an.
    Daten,
    /// Gerade nichts da.
    Nichts,
    /// Der Kanal ist geschlossen (oder nicht lesbar).
    Ende,
}

/// Haengt, was ein nicht blockierender Kanal gerade hergibt, an `puffer`.
pub fn lies_stueck(kanal: &mut impl Read, puffer: &mut Vec<u8>) -> Gelesen {
    let mut stueck = [0u8; 16384];
    loop {
        return match kanal.read(&mut stueck) {
            Ok(0) => Gelesen::Ende,
            Ok(n) => {
                puffer.extend_from_slice(&stueck[..n]);
                Gelesen::Daten
            }
            Err(f) if f.kind() == ErrorKind::WouldBlock => Gelesen::Nichts,
            Err(f) if f.kind() == ErrorKind::Interrupted => continue,
            Err(_) => Gelesen::Ende,
        };
    }
}

/// Hilfen fuer Tests mit Nachkommen (auch von `kontingente_codex`).
#[cfg(test)]
pub(crate) mod testhilfen {
    use super::*;

    /// Tests, die Skripte schreiben und starten, laufen nacheinander: ein `fork` in einem
    /// anderen Test-Thread, waehrend die Skriptdatei noch zum Schreiben offen ist, ergibt sonst
    /// sporadisch `ETXTBSY` beim Start.
    pub fn serie() -> std::sync::MutexGuard<'static, ()> {
        static SERIE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        SERIE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Lebt der Prozess noch (ein Zombie zaehlt als beendet)?
    pub fn lebt(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| stat.rsplit(')').next().map(|r| r.trim_start().to_owned()))
            .is_some_and(|rest| !rest.starts_with('Z'))
    }

    pub fn warte_bis_tot(pid: u32) -> bool {
        let ende = Instant::now() + Duration::from_secs(5);
        while Instant::now() < ende {
            if !lebt(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    /// Anzahl der Prozesse, deren Kommandozeile `muster` enthaelt (Sicht des Hosts).
    pub fn prozesse_mit(muster: &str) -> usize {
        std::fs::read_dir("/proc")
            .map(|d| {
                d.flatten()
                    .filter(|e| {
                        std::fs::read(e.path().join("cmdline")).is_ok_and(|b| {
                            String::from_utf8_lossy(&b)
                                .replace('\0', " ")
                                .contains(muster)
                        })
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    /// Wartet bis zu 5 s, bis kein Prozess mit `muster` in der Kommandozeile mehr lebt.
    pub fn warte_bis_tot_cmdline(muster: &str) -> bool {
        let ende = Instant::now() + Duration::from_secs(5);
        while Instant::now() < ende {
            if prozesse_mit(muster) == 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    /// Wartet, bis das Skript die PID seines Nachkommen in `pfad` geschrieben hat.
    pub fn pid_lesen(pfad: &Path) -> u32 {
        let ende = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(pid) = std::fs::read_to_string(pfad)
                .ok()
                .and_then(|t| t.trim().parse().ok())
            {
                return pid;
            }
            assert!(Instant::now() < ende, "Nachkomme meldet keine PID");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
