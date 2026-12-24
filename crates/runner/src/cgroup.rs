//! cgroup-v2-Verwaltung fuer einen einzelnen Lauf.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use crate::fehler::CgroupFehler;
use kalnor_protocol::RunId;

const WARTE_INTERVALL: Duration = Duration::from_millis(20);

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

    /// Der Pfad, unter dem ein Lauf dieses Prozesses (oder eines Kindes, das in
    /// dessen cgroup startet) seine Lauf-cgroup anlegt: `<wurzel>/<eigene cgroup>/kalnor/<run>`.
    /// Legt nichts an; dient dem Nachweis, dass eine Lauf-cgroup weg ist, auch ohne PID-Datei.
    ///
    /// # Errors
    ///
    /// Liefert `CgroupFehler`, wenn die eigene cgroup aus `/proc/self/cgroup`
    /// nicht bestimmt werden kann.
    pub fn erwarteter_pfad(run_id: &RunId, wurzel: &Path) -> Result<PathBuf, CgroupFehler> {
        let eigene = eigene_cgroup_pfad()?;
        let relativ = eigene.strip_prefix("/").unwrap_or(eigene.as_path());
        Ok(wurzel.join(relativ).join("kalnor").join(run_id.as_str()))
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
        matches!(self.populated(), Ok(populated) if populated != 0)
    }

    /// Wartet, bis `populated` auf `0` steht oder die Frist abgelaufen ist.
    ///
    /// # Errors
    ///
    /// Liefert `CgroupFehler`, wenn `cgroup.events` waehrend des Wartens nicht
    /// lesbar oder ungueltig ist.
    pub fn warte_auf_leer(&self, frist: Duration) -> Result<bool, CgroupFehler> {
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
        match fs::remove_dir(&self.pfad) {
            Ok(()) => Ok(()),
            Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(fehler) => Err(CgroupFehler::Io(fehler)),
        }
    }

    /// Prueft, ob das Verzeichnis der Lauf-cgroup noch existiert.
    pub fn existiert(&self) -> bool {
        self.pfad.is_dir()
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
