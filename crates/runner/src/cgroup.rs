//! cgroup-v2-Verwaltung fuer einen einzelnen Lauf.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use crate::fehler::CgroupFehler;
use crate::typen::CGROUP_WURZEL_STANDARD;
use kalnor_protocol::RunId;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};

const WARTE_INTERVALL: Duration = Duration::from_millis(20);

/// Sentinel-Pfad fuer den Prozessgruppen-Rueckfall, wenn keine beschreibbare cgroup v2
/// delegiert ist (z. B. SSH/TTY ohne systemd-User-Delegation, WSL2 oder Docker).
pub const PROZESSGRUPPE_PFAD: &str = "-";

/// Umgebungsvariable, die bei Wert `"1"` den Rueckfall auf Prozessgruppen verbietet und
/// zwingend eine beschreibbare cgroup v2 verlangt.
pub const CGROUP_PFLICHT_ENV: &str = "KALNOR_CGROUP_PFLICHT";

/// Ergebnis des gemeinsamen Aufraeumpfads einer Lauf-cgroup.
#[derive(Debug)]
pub struct Aufraeumung {
    /// `true`, wenn die Lauf-cgroup bestaetigt entfernt ist.
    pub entfernt: bool,
    /// Prozess-IDs, die nach Ablauf der Frist noch Mitglied sind.
    pub ueberlebende: Vec<u32>,
    /// Erster aufgetretener Fehler, falls einer auftrat.
    pub fehler: Option<CgroupFehler>,
}

/// Eine vorbereitete Lauf-cgroup.
#[derive(Debug, Clone)]
pub struct LaufCgroup {
    /// Absoluter Pfad im cgroup-Dateisystem.
    pub(crate) pfad: PathBuf,
    /// Pfad, wie er in `/proc/<pid>/cgroup` erscheint.
    pub(crate) anzeige_pfad: PathBuf,
}

impl LaufCgroup {
    /// Prueft die Vorbedingungen und legt die Lauf-cgroup an.
    ///
    /// # Errors
    ///
    /// Liefert `CgroupFehler::WurzelNichtAbsolut`, `CgroupFehler::KeinCgroup2Dateisystem`,
    /// `CgroupFehler::CgroupKillFehlt`, `CgroupFehler::NichtBeschreibbar` oder
    /// `CgroupFehler::Io`, wenn die cgroup-Umgebung oder das Anlegen fehlschlaegt.
    pub fn vorbereiten(run_id: &RunId, wurzel: &Path) -> Result<LaufCgroup, CgroupFehler> {
        if !wurzel.is_absolute() {
            return Err(CgroupFehler::WurzelNichtAbsolut);
        }
        if !wurzel.join("cgroup.procs").is_file() {
            return Err(CgroupFehler::KeinCgroup2Dateisystem);
        }
        let eigene = eigene_cgroup_pfad()?;
        let relativ = eigene.strip_prefix("/").unwrap_or(eigene.as_path());
        let anzeige_pfad = eigene.join("kalnor").join(run_id.as_str());
        let kalnor_pfad = wurzel.join(relativ).join("kalnor");
        let lauf_pfad = kalnor_pfad.join(run_id.as_str());
        fs::create_dir_all(&kalnor_pfad)?;
        fs::create_dir(&lauf_pfad)?;

        let kill_datei = lauf_pfad.join("cgroup.kill");
        if !kill_datei.is_file() {
            let _ = fs::remove_dir(&lauf_pfad);
            return Err(CgroupFehler::CgroupKillFehlt);
        }
        if let Err(fehler) = OpenOptions::new().write(true).open(&kill_datei) {
            let _ = fs::remove_dir(&lauf_pfad);
            return Err(match fehler.kind() {
                std::io::ErrorKind::NotFound => CgroupFehler::CgroupKillFehlt,
                _ => CgroupFehler::NichtBeschreibbar,
            });
        }
        Ok(LaufCgroup {
            pfad: lauf_pfad,
            anzeige_pfad,
        })
    }

    /// Ob `KALNOR_CGROUP_PFLICHT=1` gesetzt ist und damit kein Rueckfall auf
    /// Prozessgruppen-Isolation stattfinden darf.
    #[must_use]
    pub fn cgroup_pflicht_aktiv() -> bool {
        std::env::var_os(CGROUP_PFLICHT_ENV).is_some_and(|wert| wert == "1")
    }

    /// Erzeugt ein Handle fuer den Prozessgruppen-Rueckfall (`process_group(0)` +
    /// `PR_SET_PDEATHSIG(SIGKILL)` + `killpg`).
    #[must_use]
    pub fn prozessgruppe() -> LaufCgroup {
        LaufCgroup {
            pfad: PathBuf::from(PROZESSGRUPPE_PFAD),
            anzeige_pfad: PathBuf::new(),
        }
    }

    /// `true`, wenn dieser Lauf im Prozessgruppen-Rueckfall statt in einer eigenen
    /// cgroup v2 laeuft.
    #[must_use]
    pub fn ist_prozessgruppe(&self) -> bool {
        self.pfad == Path::new(PROZESSGRUPPE_PFAD)
    }

    /// Versucht [`LaufCgroup::vorbereiten`] und faellt bei fehlender oder nicht
    /// beschreibbarer cgroup-v2-Delegation sauber auf [`LaufCgroup::prozessgruppe`]
    /// zurueck, sofern nicht `KALNOR_CGROUP_PFLICHT=1` gesetzt ist.
    ///
    /// # Errors
    ///
    /// Liefert `CgroupFehler`, wenn `wurzel` nicht absolut ist, `KALNOR_CGROUP_PFLICHT=1`
    /// gesetzt ist oder ein nicht rueckfallfaehiger Fehler auftritt.
    pub fn vorbereiten_mit_rueckfall(
        run_id: &RunId,
        wurzel: &Path,
    ) -> Result<LaufCgroup, CgroupFehler> {
        match Self::vorbereiten(run_id, wurzel) {
            Ok(cgroup) => Ok(cgroup),
            Err(fehler) if darf_auf_prozessgruppe_zurueckfallen(wurzel, &fehler) => {
                Ok(Self::prozessgruppe())
            }
            Err(fehler) => Err(fehler),
        }
    }

    /// Der Pfad, unter dem ein Lauf dieses Prozesses (oder eines Kindes, das in
    /// dessen cgroup startet) seine Lauf-cgroup anlegt: `<wurzel>/<eigene cgroup>/kalnor/<run>`.
    /// Legt nichts an; dient dem Nachweis, dass eine Lauf-cgroup weg ist, auch ohne PID-Datei.
    ///
    /// # Errors
    ///
    /// Liefert `CgroupFehler`, wenn die eigene cgroup aus `/proc/self/cgroup`
    /// nicht bestimmt werden kann und `KALNOR_CGROUP_PFLICHT=1` aktiv ist.
    pub fn erwarteter_pfad(run_id: &RunId, wurzel: &Path) -> Result<PathBuf, CgroupFehler> {
        match eigene_cgroup_pfad() {
            Ok(eigene) => {
                let relativ = eigene.strip_prefix("/").unwrap_or(eigene.as_path());
                Ok(wurzel.join(relativ).join("kalnor").join(run_id.as_str()))
            }
            Err(_) if !Self::cgroup_pflicht_aktiv() => {
                Ok(wurzel.join("kalnor").join(run_id.as_str()))
            }
            Err(fehler) => Err(fehler),
        }
    }

    /// Baut eine Lauf-cgroup aus einem bereits bekannten Pfad, ohne Vorbedingungen.
    pub fn aus_pfad(pfad: PathBuf) -> LaufCgroup {
        LaufCgroup {
            pfad,
            anzeige_pfad: PathBuf::new(),
        }
    }

    /// Liefert den absoluten Dateisystempfad.
    pub fn pfad(&self) -> &Path {
        &self.pfad
    }

    /// Liefert den Anzeigepfad aus `/proc/<pid>/cgroup`.
    pub fn anzeige_pfad(&self) -> &Path {
        &self.anzeige_pfad
    }

    /// Traegt eine PID in die Lauf-cgroup ein.
    ///
    /// # Errors
    ///
    /// Liefert `CgroupFehler::Io`, wenn `cgroup.procs` nicht beschrieben werden kann.
    pub fn eintragen(&self, pid: u32) -> Result<(), CgroupFehler> {
        if self.ist_prozessgruppe() {
            return Ok(());
        }
        let inhalt = format!("{pid}\n");
        fs::write(self.pfad.join("cgroup.procs"), inhalt.as_bytes())?;
        Ok(())
    }

    /// Liest die aktuell eingetragenen Prozess-IDs.
    ///
    /// # Errors
    ///
    /// Liefert `CgroupFehler::Io`, wenn `cgroup.procs` nicht gelesen werden kann.
    pub fn mitglieder(&self) -> Result<Vec<u32>, CgroupFehler> {
        if self.ist_prozessgruppe() {
            return Ok(Vec::new());
        }
        let text = fs::read_to_string(self.pfad.join("cgroup.procs"))?;
        Ok(text
            .lines()
            .filter_map(|zeile| zeile.trim().parse::<u32>().ok())
            .collect())
    }

    /// Sendet `cgroup.kill` und beendet damit alle Mitglieder.
    ///
    /// # Errors
    ///
    /// Liefert `CgroupFehler::Io`, wenn `cgroup.kill` nicht beschrieben werden kann.
    pub fn kill(&self) -> Result<(), CgroupFehler> {
        if self.ist_prozessgruppe() {
            return Ok(());
        }
        fs::write(self.pfad.join("cgroup.kill"), b"1")?;
        Ok(())
    }

    /// Liest den Wert `populated` aus `cgroup.events`.
    ///
    /// # Errors
    ///
    /// Liefert `CgroupFehler::Io`, wenn `cgroup.events` nicht lesbar ist, oder
    /// `CgroupFehler::UngueltigerInhalt`, wenn der `populated`-Eintrag fehlt oder
    /// nicht als `u8` parsbar ist.
    pub fn populated(&self) -> Result<u8, CgroupFehler> {
        if self.ist_prozessgruppe() {
            return Ok(0);
        }
        let text = fs::read_to_string(self.pfad.join("cgroup.events"))?;
        for zeile in text.lines() {
            if let Some(wert) = zeile.strip_prefix("populated ") {
                return wert
                    .parse::<u8>()
                    .map_err(|_| CgroupFehler::UngueltigerInhalt(zeile.to_owned()));
            }
        }
        Err(CgroupFehler::UngueltigerInhalt(
            "cgroup.events missing populated".to_owned(),
        ))
    }

    /// `true`, wenn mindestens ein Prozess Mitglied der Lauf-cgroup ist.
    pub fn hat_mitglieder(&self) -> bool {
        !self.ist_prozessgruppe() && matches!(self.populated(), Ok(populated) if populated != 0)
    }

    /// Wartet, bis `populated` auf `0` steht oder die Frist abgelaufen ist.
    ///
    /// # Errors
    ///
    /// Liefert `CgroupFehler`, wenn `cgroup.events` waehrend des Wartens nicht
    /// lesbar oder ungueltig ist.
    pub fn warte_auf_leer(&self, frist: Duration) -> Result<bool, CgroupFehler> {
        if self.ist_prozessgruppe() {
            return Ok(true);
        }
        let ende = Instant::now() + frist;
        loop {
            if self.populated()? == 0 {
                return Ok(true);
            }
            if Instant::now() >= ende {
                return Ok(false);
            }
            thread::sleep(WARTE_INTERVALL);
        }
    }

    /// Entfernt die Lauf-cgroup, sofern sie existiert.
    ///
    /// # Errors
    ///
    /// Liefert `CgroupFehler::Io`, wenn `remove_dir` aus einem anderen Grund als
    /// `NotFound` fehlschlaegt.
    pub fn entfernen(&self) -> Result<(), CgroupFehler> {
        if self.ist_prozessgruppe() {
            return Ok(());
        }
        match fs::remove_dir(&self.pfad) {
            Ok(()) => Ok(()),
            Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(fehler) => Err(CgroupFehler::Io(fehler)),
        }
    }

    /// Prueft, ob das Verzeichnis der Lauf-cgroup noch existiert.
    pub fn existiert(&self) -> bool {
        !self.ist_prozessgruppe() && self.pfad.is_dir()
    }

    /// Sendet ein Signal an eine Prozessgruppe (`killpg`), ignoriert `ESRCH`.
    ///
    /// # Errors
    ///
    /// Liefert `CgroupFehler::Io`, wenn `killpg` mit einem anderen Fehler als `ESRCH`
    /// fehlschlaegt.
    pub fn prozessgruppe_signalisieren(pgid: u32, signal: Signal) -> Result<bool, CgroupFehler> {
        let Some(pid) = i32::try_from(pgid).ok().and_then(Pid::from_raw) else {
            return Ok(false);
        };
        match kill_process_group(pid, signal) {
            Ok(()) => Ok(true),
            Err(Errno::SRCH) => Ok(false),
            Err(fehler) => Err(CgroupFehler::Io(std::io::Error::from(fehler))),
        }
    }

    /// Sendet `SIGKILL` an eine Prozessgruppe (`killpg`).
    ///
    /// # Errors
    ///
    /// Liefert `CgroupFehler::Io`, wenn `killpg` mit einem anderen Fehler als `ESRCH`
    /// fehlschlaegt.
    pub fn prozessgruppe_kill(pgid: u32) -> Result<bool, CgroupFehler> {
        Self::prozessgruppe_signalisieren(pgid, Signal::KILL)
    }

    /// Liefert alle noch lebenden (nicht-Zombie) Prozesse der Prozessgruppe `pgid`.
    #[must_use]
    pub fn prozessgruppe_mitglieder(pgid: u32) -> Vec<u32> {
        let Some(ziel_pgid) = i32::try_from(pgid).ok().and_then(Pid::from_raw) else {
            return Vec::new();
        };
        if matches!(test_kill_process_group(ziel_pgid), Err(Errno::SRCH)) {
            return Vec::new();
        }
        let Ok(eintraege) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        let mut mitglieder = Vec::new();
        for eintrag in eintraege.flatten() {
            let Some(pid) = eintrag
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            if let Some((zustand, prozess_pgid)) = stat_zustand_und_pgrp(pid)
                && prozess_pgid == pgid
                && zustand != b'Z'
            {
                mitglieder.push(pid);
            }
        }
        mitglieder
    }

    /// `true`, wenn mindestens ein nicht-Zombie-Prozess in der Prozessgruppe `pgid` lebt.
    #[must_use]
    pub fn prozessgruppe_hat_mitglieder(pgid: u32) -> bool {
        !Self::prozessgruppe_mitglieder(pgid).is_empty()
    }

    /// Wartet bis zu `frist`, dass alle nicht-Zombie-Mitglieder von `pgid` beendet sind.
    #[must_use]
    pub fn prozessgruppe_warte_auf_leer(pgid: u32, frist: Duration) -> bool {
        let ende = Instant::now() + frist;
        loop {
            if !Self::prozessgruppe_hat_mitglieder(pgid) {
                return true;
            }
            if Instant::now() >= ende {
                return false;
            }
            thread::sleep(WARTE_INTERVALL);
        }
    }

    /// Beendet eine Prozessgruppe per `SIGKILL` und wartet auf ihr Leerlaufen.
    #[must_use]
    pub fn prozessgruppe_aufraeumen(pgid: u32, frist: Duration, kill: bool) -> Aufraeumung {
        if pgid == 0 {
            return Aufraeumung {
                entfernt: true,
                ueberlebende: Vec::new(),
                fehler: None,
            };
        }
        let mut fehler = None;
        if kill && let Err(kill_err) = Self::prozessgruppe_kill(pgid) {
            fehler = Some(kill_err);
        }
        let leer = Self::prozessgruppe_warte_auf_leer(pgid, frist);
        let ueberlebende = if leer {
            Vec::new()
        } else {
            Self::prozessgruppe_mitglieder(pgid)
        };
        Aufraeumung {
            entfernt: ueberlebende.is_empty(),
            ueberlebende,
            fehler,
        }
    }

    /// Gemeinsamer, gepruefter Aufraeumpfad.
    ///
    /// Fuehrt `cgroup.kill` aus (sofern nicht schon geschehen), wartet mit
    /// Frist auf `populated 0` und entfernt anschliessend per `rmdir`. Fehler
    /// werden gesammelt und zurueckgegeben, nie verschluckt.
    pub fn aufraeumen(&self, frist: Duration, kill: bool) -> Aufraeumung {
        if !self.existiert() {
            return Aufraeumung {
                entfernt: true,
                ueberlebende: Vec::new(),
                fehler: None,
            };
        }

        let mut fehler: Option<CgroupFehler> = None;
        if kill {
            let ende = Instant::now() + frist;
            loop {
                match self.kill() {
                    Ok(()) => break,
                    Err(kill_fehler) => {
                        if Instant::now() >= ende {
                            fehler = Some(kill_fehler);
                            break;
                        }
                        thread::sleep(WARTE_INTERVALL);
                    }
                }
            }
        }

        match self.warte_auf_leer(frist) {
            Ok(_) => {}
            Err(warte_fehler) => {
                if fehler.is_none() {
                    fehler = Some(warte_fehler);
                }
            }
        }

        match self.entfernen() {
            Ok(()) => {}
            Err(entfernen_fehler) => {
                if fehler.is_none() {
                    fehler = Some(entfernen_fehler);
                }
            }
        }

        let entfernt = !self.existiert();
        let mut ueberlebende = Vec::new();
        if !entfernt {
            match self.mitglieder() {
                Ok(mitglieder) => ueberlebende = mitglieder,
                Err(mitglieder_fehler) => {
                    if fehler.is_none() {
                        fehler = Some(mitglieder_fehler);
                    }
                }
            }
        }

        Aufraeumung {
            entfernt,
            ueberlebende,
            fehler,
        }
    }
}

fn darf_auf_prozessgruppe_zurueckfallen(wurzel: &Path, fehler: &CgroupFehler) -> bool {
    darf_zurueckfallen_mit_pflicht(wurzel, fehler, LaufCgroup::cgroup_pflicht_aktiv())
}

fn stat_zustand_und_pgrp(pid: u32) -> Option<(u8, u32)> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let klammer_zu = text.rfind(')')?;
    let mut felder = text.get(klammer_zu + 1..)?.split_whitespace();
    let zustand = *felder.next()?.as_bytes().first()?;
    let _eltern_pid = felder.next()?;
    let pgrp = felder.next()?.parse::<u32>().ok()?;
    Some((zustand, pgrp))
}

fn darf_zurueckfallen_mit_pflicht(
    wurzel: &Path,
    fehler: &CgroupFehler,
    cgroup_pflicht: bool,
) -> bool {
    if cgroup_pflicht {
        return false;
    }
    match fehler {
        CgroupFehler::WurzelNichtAbsolut | CgroupFehler::UngueltigerInhalt(_) => false,
        CgroupFehler::KeinCgroup2Dateisystem => wurzel == Path::new(CGROUP_WURZEL_STANDARD),
        CgroupFehler::EigeneCgroupFehlt
        | CgroupFehler::CgroupKillFehlt
        | CgroupFehler::NichtBeschreibbar => true,
        CgroupFehler::Io(io_err) => ist_unbeschreibbarer_cgroup_io(io_err),
    }
}

fn ist_unbeschreibbarer_cgroup_io(fehler: &std::io::Error) -> bool {
    matches!(
        fehler.kind(),
        std::io::ErrorKind::PermissionDenied
            | std::io::ErrorKind::NotFound
            | std::io::ErrorKind::ReadOnlyFilesystem
    ) || matches!(
        fehler.raw_os_error(),
        Some(code)
            if code == Errno::ACCESS.raw_os_error()
                || code == Errno::PERM.raw_os_error()
                || code == Errno::ROFS.raw_os_error()
    )
}

fn eigene_cgroup_pfad() -> Result<PathBuf, CgroupFehler> {
    let text = fs::read_to_string("/proc/self/cgroup")?;
    for zeile in text.lines() {
        let mut teile = zeile.splitn(3, ':');
        let hierarchie = teile.next();
        let controller = teile.next();
        let pfad = teile.next();
        if hierarchie == Some("0")
            && controller == Some("")
            && let Some(pfad) = pfad
        {
            return Ok(PathBuf::from(pfad));
        }
    }
    Err(CgroupFehler::EigeneCgroupFehlt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prozessgruppe_rueckfall_bei_unbeschreibbarer_cgroup2_wurzel() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let procs = tmp.path().join("cgroup.procs");
        fs::write(&procs, "").unwrap();
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o555)).unwrap();

        let id = RunId::neu().unwrap();
        let strikt = LaufCgroup::vorbereiten(&id, tmp.path());
        assert!(strikt.is_err());

        if !LaufCgroup::cgroup_pflicht_aktiv() {
            let fallback = LaufCgroup::vorbereiten_mit_rueckfall(&id, tmp.path()).unwrap();
            assert!(fallback.ist_prozessgruppe());
            assert!(!fallback.existiert());
            assert!(!fallback.hat_mitglieder());
            assert_eq!(fallback.mitglieder().unwrap(), Vec::<u32>::new());
            assert!(fallback.warte_auf_leer(Duration::from_millis(10)).unwrap());
        }

        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();

        // Mit KALNOR_CGROUP_PFLICHT=1 ist jeder Rueckfall gesperrt.
        assert!(!darf_zurueckfallen_mit_pflicht(
            Path::new(CGROUP_WURZEL_STANDARD),
            &CgroupFehler::NichtBeschreibbar,
            true,
        ));
        assert!(!darf_zurueckfallen_mit_pflicht(
            Path::new(CGROUP_WURZEL_STANDARD),
            &CgroupFehler::KeinCgroup2Dateisystem,
            true,
        ));
        assert!(darf_zurueckfallen_mit_pflicht(
            Path::new(CGROUP_WURZEL_STANDARD),
            &CgroupFehler::KeinCgroup2Dateisystem,
            false,
        ));
    }
}
