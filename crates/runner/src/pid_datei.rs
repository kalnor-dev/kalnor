//! Atomare PID-Datei und Lebendpruefung eines Supervisors.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::fehler::{PidDateiFehler, StatFehler};
use crate::prozess::ProzessStat;
use crate::typen::Leben;

static ZAEHLER: AtomicU64 = AtomicU64::new(0);

/// Inhalt einer PID-Datei.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PidDatei {
    /// Absoluter Pfad der Lauf-cgroup.
    pub cgroup_pfad: PathBuf,
    /// PID des Supervisors.
    pub supervisor_pid: u32,
    /// Startzeit des Supervisors.
    pub supervisor_startzeit: u64,
    /// PID der Kindwurzel; `0`, wenn noch nicht gestartet.
    pub kind_pid: u32,
    /// Startzeit der Kindwurzel; `0`, wenn noch nicht gestartet.
    pub kind_startzeit: u64,
}

impl PidDatei {
    /// Schreibt die PID-Datei atomar: Tempodatei, fsync, rename, Verzeichnis-fsync.
    ///
    /// # Errors
    ///
    /// Liefert `PidDateiFehler::Ungueltig`, wenn `pfad` keinen Dateinamen hat,
    /// oder `PidDateiFehler::Io` bei Schreib-, Sync- oder Rename-Fehlern.
    pub fn schreiben(pfad: &Path, daten: PidDatei) -> Result<(), PidDateiFehler> {
        let verzeichnis = match pfad.parent() {
            Some(verzeichnis) if !verzeichnis.as_os_str().is_empty() => verzeichnis,
            _ => Path::new("."),
        };
        let dateiname = pfad
            .file_name()
            .ok_or_else(|| PidDateiFehler::Ungueltig("Path has no file name".to_owned()))?;
        let zaehler = ZAEHLER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(
            ".{}.tmp.{}.{}",
            dateiname.to_string_lossy(),
            std::process::id(),
            zaehler
        );
        let tmp_pfad = verzeichnis.join(tmp_name);
        let inhalt = format!(
            "v2\n{}\n{} {}\n{} {}\n",
            daten.cgroup_pfad.display(),
            daten.supervisor_pid,
            daten.supervisor_startzeit,
            daten.kind_pid,
            daten.kind_startzeit
        );
        let ergebnis = (|| {
            let mut datei = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_pfad)?;
            datei.write_all(inhalt.as_bytes())?;
            datei.sync_all()
        })();
        if ergebnis.is_err() {
            let _ = fs::remove_file(&tmp_pfad);
        }
        ergebnis?;
        fs::rename(&tmp_pfad, pfad)?;
        File::open(verzeichnis)?.sync_all()?;
        Ok(())
    }

    /// Liest und validiert eine PID-Datei.
    ///
    /// # Errors
    ///
    /// Liefert `PidDateiFehler::Io`, wenn die Datei nicht lesbar ist, oder
    /// `PidDateiFehler::Ungueltig`, wenn Format oder Werte ungueltig sind.
    pub fn lesen(pfad: &Path) -> Result<PidDatei, PidDateiFehler> {
        let text = fs::read_to_string(pfad)?;
        Self::parse(&text)
    }

    fn parse(text: &str) -> Result<PidDatei, PidDateiFehler> {
        let mut zeilen = text.lines();
        if zeilen.next() != Some("v2") {
            return Err(PidDateiFehler::Ungueltig(
                "Version line is missing or invalid".to_owned(),
            ));
        }
        let cgroup_pfad = zeilen
            .next()
            .ok_or_else(|| PidDateiFehler::Ungueltig("cgroup path is missing".to_owned()))?;
        if cgroup_pfad.is_empty() {
            return Err(PidDateiFehler::Ungueltig("cgroup path is empty".to_owned()));
        }
        let (supervisor_pid, supervisor_startzeit) = parse_paar(zeilen.next())?;
        let (kind_pid, kind_startzeit) = parse_paar(zeilen.next())?;
        if zeilen.next().is_some() {
            return Err(PidDateiFehler::Ungueltig("Too many lines".to_owned()));
        }
        if supervisor_pid == 0 || supervisor_startzeit == 0 {
            return Err(PidDateiFehler::Ungueltig(
                "Supervisor value 0 is not allowed".to_owned(),
            ));
        }
        if (kind_pid == 0) != (kind_startzeit == 0) {
            return Err(PidDateiFehler::Ungueltig(
                "Child PID and child start time must both be 0".to_owned(),
            ));
        }
        Ok(PidDatei {
            cgroup_pfad: PathBuf::from(cgroup_pfad),
            supervisor_pid,
            supervisor_startzeit,
            kind_pid,
            kind_startzeit,
        })
    }
}

fn parse_paar(text: Option<&str>) -> Result<(u32, u64), PidDateiFehler> {
    let text = text.ok_or_else(|| PidDateiFehler::Ungueltig("Line is missing".to_owned()))?;
    let mut felder = text.split_whitespace();
    let pid = felder
        .next()
        .ok_or_else(|| PidDateiFehler::Ungueltig("PID is missing".to_owned()))?
        .parse::<u32>()
        .map_err(|_| PidDateiFehler::Ungueltig("PID is not a number".to_owned()))?;
    let startzeit = felder
        .next()
        .ok_or_else(|| PidDateiFehler::Ungueltig("Start time is missing".to_owned()))?
        .parse::<u64>()
        .map_err(|_| PidDateiFehler::Ungueltig("Start time is not a number".to_owned()))?;
    if felder.next().is_some() {
        return Err(PidDateiFehler::Ungueltig("Too many values".to_owned()));
    }
    Ok((pid, startzeit))
}

/// Prueft dreiwertig, ob ein Supervisor noch lebt.
///
/// Nur ENOENT/ESRCH, ein Zombie oder eine abweichende Startzeit gelten als
/// tot. Alle anderen Fehler bleiben unbekannt.
pub fn supervisor_lebt(pid: u32, erwartete_startzeit: u64) -> Leben {
    match ProzessStat::lesen(pid) {
        Ok(stat) if stat.zustand == b'Z' => Leben::Tot,
        Ok(stat) if stat.startzeit != erwartete_startzeit => Leben::Tot,
        Ok(_) => Leben::Lebt,
        Err(StatFehler::Io(fehler)) if fehler.kind() == std::io::ErrorKind::NotFound => Leben::Tot,
        Err(_) => Leben::Unbekannt,
    }
}

#[cfg(test)]
mod tests {
    use super::PidDatei;
    use crate::fehler::PidDateiFehler;
    use std::path::PathBuf;

    fn daten() -> PidDatei {
        PidDatei {
            cgroup_pfad: PathBuf::from("/sys/fs/cgroup/user/kalnor/run_x"),
            supervisor_pid: 12,
            supervisor_startzeit: 34,
            kind_pid: 56,
            kind_startzeit: 78,
        }
    }

    #[test]
    fn parse_rundlauf() {
        let text = format!(
            "v2\n{}\n{} {}\n{} {}\n",
            daten().cgroup_pfad.display(),
            daten().supervisor_pid,
            daten().supervisor_startzeit,
            daten().kind_pid,
            daten().kind_startzeit
        );
        assert_eq!(PidDatei::lesen_str(&text).unwrap(), daten());
    }

    #[test]
    fn parse_erlaubt_kind_als_null() {
        let text = format!("v2\n{}\n12 34\n0 0\n", daten().cgroup_pfad.display());
        let gelesen = PidDatei::lesen_str(&text).unwrap();
        assert_eq!(gelesen.kind_pid, 0);
        assert_eq!(gelesen.kind_startzeit, 0);
    }

    #[test]
    fn parse_lehnt_muell_ab() {
        assert!(matches!(
            PidDatei::lesen_str("kaputt\n"),
            Err(PidDateiFehler::Ungueltig(_))
        ));
        assert!(matches!(
            PidDatei::lesen_str("v2\npfad\n1 2\n3 x\n"),
            Err(PidDateiFehler::Ungueltig(_))
        ));
    }

    impl PidDatei {
        fn lesen_str(text: &str) -> Result<PidDatei, PidDateiFehler> {
            PidDatei::parse(text)
        }
    }
}
