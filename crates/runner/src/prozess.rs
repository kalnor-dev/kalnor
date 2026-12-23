//! Prozessbeobachtung ueber `/proc` und Signale ueber pidfd.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};

use crate::fehler::{ProzessFehler, StatFehler};
use crate::typen::SupervisorSignal;

/// Geparster Inhalt von `/proc/<pid>/stat`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProzessStat {
    /// Prozess-ID.
    pub pid: u32,
    /// Kommandoname inklusive Leerzeichen und Klammern.
    pub comm: String,
    /// Zustand als einzelnes ASCII-Zeichen.
    pub zustand: u8,
    /// PID des Elternprozesses.
    pub eltern_pid: u32,
    /// Startzeit in Systemticks.
    pub startzeit: u64,
}

impl ProzessStat {
    /// Liest und parst den Status eines Prozesses.
    ///
    /// # Errors
    ///
    /// Liefert `StatFehler::Io`, wenn `/proc/<pid>/stat` nicht lesbar ist, oder
    /// `StatFehler::Ungueltig`, wenn der Inhalt nicht dem erwarteten Format entspricht.
    pub fn lesen(pid: u32) -> Result<ProzessStat, StatFehler> {
        let text = fs::read_to_string(format!("/proc/{pid}/stat"))?;
        Self::parse(&text)
    }

    /// Parst den Inhalt einer `/proc/<pid>/stat`-Datei.
    ///
    /// Der Kommandoname darf Leerzeichen und Klammern enthalten; massgeblich
    /// ist die letzte schliessende Klammer.
    ///
    /// # Errors
    ///
    /// Liefert `StatFehler::Ungueltig`, wenn Pflichtfelder fehlen oder Zahlen
    /// nicht parsbar sind.
    pub fn parse(text: &str) -> Result<ProzessStat, StatFehler> {
        let klammer_auf = text.find('(').ok_or(StatFehler::Ungueltig)?;
        let klammer_zu = text.rfind(')').ok_or(StatFehler::Ungueltig)?;
        if klammer_auf >= klammer_zu {
            return Err(StatFehler::Ungueltig);
        }
        let pid = text[..klammer_auf]
            .trim()
            .parse::<u32>()
            .map_err(|_| StatFehler::Ungueltig)?;
        let comm = text[klammer_auf + 1..klammer_zu].to_owned();
        let mut felder = text[klammer_zu + 1..].split_whitespace();
        let zustand = *felder
            .next()
            .ok_or(StatFehler::Ungueltig)?
            .as_bytes()
            .first()
            .ok_or(StatFehler::Ungueltig)?;
        let eltern_pid = felder
            .next()
            .ok_or(StatFehler::Ungueltig)?
            .parse::<u32>()
            .map_err(|_| StatFehler::Ungueltig)?;
        for _ in 0..17 {
            felder.next().ok_or(StatFehler::Ungueltig)?;
        }
        let startzeit = felder
            .next()
            .ok_or(StatFehler::Ungueltig)?
            .parse::<u64>()
            .map_err(|_| StatFehler::Ungueltig)?;
        Ok(ProzessStat {
            pid,
            comm,
            zustand,
            eltern_pid,
            startzeit,
        })
    }
}

/// Liest den Kommandonamen aus `/proc/<pid>/comm`.
pub(crate) fn kommando_name(pid: u32) -> Option<String> {
    fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|text| text.trim_end().to_owned())
}

/// Signalisiert eine PID ueber einen pidfd, ohne cgroup-Pruefung.
///
/// Liefert `Ok(false)`, wenn der Prozess bereits verschwunden ist.
///
/// # Errors
///
/// Liefert `ProzessFehler::UngueltigePid` fuer ungueltige PIDs oder
/// `ProzessFehler::Io` bei Fehlern von `pidfd_open` bzw. `pidfd_send_signal`.
pub fn signalisiere_pid(pid: u32, signal: Signal) -> Result<bool, ProzessFehler> {
    let pid_wert = Pid::from_raw(pid as i32).ok_or(ProzessFehler::UngueltigePid)?;
    let pidfd = match pidfd_open(pid_wert, PidfdFlags::empty()) {
        Ok(fd) => fd,
        Err(fehler) if fehler == Errno::NOENT || fehler == Errno::SRCH => return Ok(false),
        Err(fehler) => return Err(ProzessFehler::Io(std::io::Error::from(fehler))),
    };
    match pidfd_send_signal(&pidfd, signal) {
        Ok(()) => Ok(true),
        Err(fehler) if fehler == Errno::NOENT || fehler == Errno::SRCH => Ok(false),
        Err(fehler) => Err(ProzessFehler::Io(std::io::Error::from(fehler))),
    }
}

/// Signalisiert eine PID nur, wenn ihre Startzeit exakt der erwarteten
/// entspricht.
///
/// Zuerst wird der pidfd geoeffnet, danach wird `/proc/<pid>/stat` gegen die
/// erwartete Startzeit geprueft und abschliessend ueber genau diesen pidfd
/// signalisiert.
///
/// # Errors
///
/// Liefert `ProzessFehler::UngueltigePid`, `ProzessFehler::Stat` oder
/// `ProzessFehler::Io`, wenn PID, Startzeitpruefung oder pidfd-Signalisierung
/// fehlschlagen. Eine zwischenzeitlich wiederverwendete PID wird nie
/// signalisiert.
///
/// # Errors
///
/// Liefert `ProzessFehler::UngueltigePid`, `ProzessFehler::Stat` oder
/// `ProzessFehler::Io`, wenn PID, Startzeitpruefung oder pidfd-Signalisierung
/// fehlschlagen.
pub fn signalisiere_supervisor(
    pid: u32,
    erwartete_startzeit: u64,
    signal: Signal,
) -> Result<SupervisorSignal, ProzessFehler> {
    let pid_wert = Pid::from_raw(pid as i32).ok_or(ProzessFehler::UngueltigePid)?;
    let pidfd = match pidfd_open(pid_wert, PidfdFlags::empty()) {
        Ok(fd) => fd,
        Err(fehler) if fehler == Errno::NOENT || fehler == Errno::SRCH => {
            return Ok(SupervisorSignal::Tot);
        }
        Err(fehler) => return Err(ProzessFehler::Io(std::io::Error::from(fehler))),
    };
    match ProzessStat::lesen(pid) {
        Ok(stat) if stat.startzeit != erwartete_startzeit => return Ok(SupervisorSignal::Tot),
        Ok(_) => {}
        Err(StatFehler::Io(fehler)) if fehler.kind() == ErrorKind::NotFound => {
            return Ok(SupervisorSignal::Tot);
        }
        Err(fehler) => return Err(ProzessFehler::Stat(fehler)),
    }
    match pidfd_send_signal(&pidfd, signal) {
        Ok(()) => Ok(SupervisorSignal::Gesendet),
        Err(fehler) if fehler == Errno::NOENT || fehler == Errno::SRCH => Ok(SupervisorSignal::Tot),
        Err(fehler) => Err(ProzessFehler::Io(std::io::Error::from(fehler))),
    }
}

/// Signalisiert eine PID nur, wenn sie noch in der Lauf-cgroup ist.
///
/// Zuerst wird der pidfd geoeffnet, danach wird `/proc/<pid>/cgroup` auf die
/// Lauf-cgroup geprueft. Eine fremde PID wird nie signalisiert.
///
/// # Errors
///
/// Liefert `ProzessFehler::UngueltigePid` oder `ProzessFehler::Io`, wenn die
/// PID ungueltig ist oder cgroup-Pruefung bzw. pidfd-Signalisierung fehlschlagen.
pub fn signalisiere_cgroup_mitglied(
    pid: u32,
    anzeige_pfad: &Path,
    signal: Signal,
) -> Result<bool, ProzessFehler> {
    let pid_wert = Pid::from_raw(pid as i32).ok_or(ProzessFehler::UngueltigePid)?;
    let pidfd = match pidfd_open(pid_wert, PidfdFlags::empty()) {
        Ok(fd) => fd,
        Err(fehler) if fehler == Errno::NOENT || fehler == Errno::SRCH => return Ok(false),
        Err(fehler) => return Err(ProzessFehler::Io(std::io::Error::from(fehler))),
    };
    if !gehoert_zu_cgroup(pid, anzeige_pfad)? {
        return Ok(false);
    }
    match pidfd_send_signal(&pidfd, signal) {
        Ok(()) => Ok(true),
        Err(fehler) if fehler == Errno::NOENT || fehler == Errno::SRCH => Ok(false),
        Err(fehler) => Err(ProzessFehler::Io(std::io::Error::from(fehler))),
    }
}

fn gehoert_zu_cgroup(pid: u32, anzeige_pfad: &Path) -> Result<bool, ProzessFehler> {
    let text = match fs::read_to_string(format!("/proc/{pid}/cgroup")) {
        Ok(text) => text,
        Err(fehler) if fehler.kind() == ErrorKind::NotFound => return Ok(false),
        Err(fehler) => return Err(ProzessFehler::Io(fehler)),
    };
    Ok(text
        .lines()
        .filter_map(|zeile| zeile.strip_prefix("0::"))
        .any(|pfad| Path::new(pfad) == anzeige_pfad))
}

#[cfg(test)]
mod tests {
    use super::ProzessStat;

    fn stat_text(pid: u32, comm: &str, zustand: &str, eltern_pid: u32, startzeit: u64) -> String {
        let mut felder = vec![
            pid.to_string(),
            format!("({comm})"),
            zustand.to_owned(),
            eltern_pid.to_string(),
        ];
        for _ in 0..17 {
            felder.push("0".to_owned());
        }
        felder.push(startzeit.to_string());
        felder.join(" ")
    }

    #[test]
    fn parst_comm_mit_klammern_und_leerzeichen() {
        let stat =
            ProzessStat::parse(&stat_text(123, "komm mit ) klammer", "S", 42, 987654)).unwrap();
        assert_eq!(stat.pid, 123);
        assert_eq!(stat.comm, "komm mit ) klammer");
        assert_eq!(stat.zustand, b'S');
        assert_eq!(stat.eltern_pid, 42);
        assert_eq!(stat.startzeit, 987654);
    }

    #[test]
    fn parst_gewöhnlichen_stat() {
        let stat = ProzessStat::parse(&stat_text(1, "init", "S", 0, 12345)).unwrap();
        assert_eq!(stat.comm, "init");
        assert_eq!(stat.startzeit, 12345);
    }
}
