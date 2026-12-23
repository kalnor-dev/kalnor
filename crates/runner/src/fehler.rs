//! Fehlertypen der Schicht `runner`.

use std::fmt;

/// Fehler beim Lesen oder Parsen von `/proc/<pid>/stat`.
#[derive(Debug)]
pub enum StatFehler {
    /// Die Datei liess sich nicht lesen.
    Io(std::io::Error),
    /// Der Inhalt hatte ein unerwartetes Format.
    Ungueltig,
}

impl fmt::Display for StatFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StatFehler::Io(fehler) => write!(f, "Prozessstatus lesen: {fehler}"),
            StatFehler::Ungueltig => write!(f, "Prozessstatus hat ein ungueltiges Format"),
        }
    }
}

impl std::error::Error for StatFehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StatFehler::Io(fehler) => Some(fehler),
            StatFehler::Ungueltig => None,
        }
    }
}

impl From<std::io::Error> for StatFehler {
    fn from(fehler: std::io::Error) -> Self {
        StatFehler::Io(fehler)
    }
}

/// Fehler bei pidfd- und Signaloperationen.
#[derive(Debug)]
pub enum ProzessFehler {
    /// Ein Systemaufruf ist fehlgeschlagen.
    Io(std::io::Error),
    /// Der Prozessstatus liess sich nicht ermitteln.
    Stat(StatFehler),
    /// Eine Prozess-ID ist ungueltig.
    UngueltigePid,
}

impl fmt::Display for ProzessFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProzessFehler::Io(fehler) => write!(f, "Prozessoperation: {fehler}"),
            ProzessFehler::Stat(fehler) => write!(f, "Prozessstatus: {fehler}"),
            ProzessFehler::UngueltigePid => write!(f, "Ungueltige Prozess-ID"),
        }
    }
}

impl std::error::Error for ProzessFehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ProzessFehler::Io(fehler) => Some(fehler),
            ProzessFehler::Stat(fehler) => Some(fehler),
            ProzessFehler::UngueltigePid => None,
        }
    }
}

impl From<std::io::Error> for ProzessFehler {
    fn from(fehler: std::io::Error) -> Self {
        ProzessFehler::Io(fehler)
    }
}

impl From<StatFehler> for ProzessFehler {
    fn from(fehler: StatFehler) -> Self {
        ProzessFehler::Stat(fehler)
    }
}

/// Fehler beim Vorbereiten oder Bedienen einer Lauf-cgroup.
#[derive(Debug)]
pub enum CgroupFehler {
    /// Ein Dateizugriff ist fehlgeschlagen.
    Io(std::io::Error),
    /// Die eigene cgroup liess sich nicht aus `/proc/self/cgroup` lesen.
    EigeneCgroupFehlt,
    /// Das Wurzelverzeichnis ist kein cgroup-v2-Dateisystem.
    KeinCgroup2Dateisystem,
    /// Die Wurzel der cgroup ist nicht absolut.
    WurzelNichtAbsolut,
    /// Die Datei `cgroup.kill` fehlt.
    CgroupKillFehlt,
    /// Die Lauf-cgroup ist nicht beschreibbar.
    NichtBeschreibbar,
    /// Ein cgroup-Inhalt hatte ein unerwartetes Format.
    UngueltigerInhalt(String),
}

impl fmt::Display for CgroupFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CgroupFehler::Io(fehler) => write!(f, "cgroup: {fehler}"),
            CgroupFehler::EigeneCgroupFehlt => {
                write!(
                    f,
                    "cgroup: eigene cgroup aus /proc/self/cgroup nicht lesbar"
                )
            }
            CgroupFehler::KeinCgroup2Dateisystem => {
                write!(f, "cgroup: Wurzel ist kein cgroup-v2-Dateisystem")
            }
            CgroupFehler::WurzelNichtAbsolut => {
                write!(f, "cgroup: Wurzel muss absolut sein")
            }
            CgroupFehler::CgroupKillFehlt => {
                write!(f, "cgroup: cgroup.kill ist nicht vorhanden")
            }
            CgroupFehler::NichtBeschreibbar => {
                write!(f, "cgroup: Lauf-cgroup ist nicht beschreibbar")
            }
            CgroupFehler::UngueltigerInhalt(text) => write!(f, "cgroup ungueltig: {text}"),
        }
    }
}

impl std::error::Error for CgroupFehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CgroupFehler::Io(fehler) => Some(fehler),
            _ => None,
        }
    }
}

impl From<std::io::Error> for CgroupFehler {
    fn from(fehler: std::io::Error) -> Self {
        CgroupFehler::Io(fehler)
    }
}

/// Fehler beim Schreiben oder Lesen einer PID-Datei.
#[derive(Debug)]
pub enum PidDateiFehler {
    /// Ein Dateizugriff ist fehlgeschlagen.
    Io(std::io::Error),
    /// Der Inhalt ist ungueltig.
    Ungueltig(String),
}

impl fmt::Display for PidDateiFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PidDateiFehler::Io(fehler) => write!(f, "PID-Datei: {fehler}"),
            PidDateiFehler::Ungueltig(text) => write!(f, "PID-Datei ungueltig: {text}"),
        }
    }
}

impl std::error::Error for PidDateiFehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PidDateiFehler::Io(fehler) => Some(fehler),
            PidDateiFehler::Ungueltig(_) => None,
        }
    }
}

impl From<std::io::Error> for PidDateiFehler {
    fn from(fehler: std::io::Error) -> Self {
        PidDateiFehler::Io(fehler)
    }
}

/// Fehler beim Schreiben oder Aufraeumen des Rohstroms.
#[derive(Debug)]
pub enum RohstromFehler {
    /// Ein Dateizugriff ist fehlgeschlagen.
    Io(std::io::Error),
}

impl fmt::Display for RohstromFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RohstromFehler::Io(fehler) => write!(f, "Rohstrom: {fehler}"),
        }
    }
}

impl std::error::Error for RohstromFehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        let RohstromFehler::Io(fehler) = self;
        Some(fehler)
    }
}

impl From<std::io::Error> for RohstromFehler {
    fn from(fehler: std::io::Error) -> Self {
        RohstromFehler::Io(fehler)
    }
}

/// Fehler beim Starten oder Ueberwachen eines Laufs.
#[derive(Debug)]
pub enum SupervisorFehler {
    /// Die Konfiguration ist ungueltig.
    Konfiguration(String),
    /// Die Lauf-cgroup liess sich nicht vorbereiten oder bedienen.
    Cgroup(CgroupFehler),
    /// Das Kind liess sich nicht starten.
    KindStart(std::io::Error),
    /// Das Kind war vor der vollstaendigen Einrichtung verschwunden.
    KindVerschwunden,
    /// Der Beitritt zur Lauf-cgroup ist fehlgeschlagen.
    KindBeitritt(String),
    /// Der Prozessstatus liess sich nicht ermitteln.
    Stat(StatFehler),
    /// Eine Prozessoperation ist fehlgeschlagen.
    Prozess(ProzessFehler),
    /// Die PID-Datei liess sich nicht schreiben.
    PidDatei(PidDateiFehler),
    /// Der Rohstrom liess sich nicht oeffnen.
    Rohstrom(RohstromFehler),
}

impl fmt::Display for SupervisorFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SupervisorFehler::Konfiguration(text) => write!(f, "Konfiguration: {text}"),
            SupervisorFehler::Cgroup(fehler) => write!(f, "Lauf-cgroup: {fehler}"),
            SupervisorFehler::KindStart(fehler) => write!(f, "Kind starten: {fehler}"),
            SupervisorFehler::KindVerschwunden => write!(f, "Kind ist bereits verschwunden"),
            SupervisorFehler::KindBeitritt(text) => write!(f, "Kind-Beitritt: {text}"),
            SupervisorFehler::Stat(fehler) => write!(f, "Prozessstatus: {fehler}"),
            SupervisorFehler::Prozess(fehler) => write!(f, "Prozessoperation: {fehler}"),
            SupervisorFehler::PidDatei(fehler) => write!(f, "PID-Datei schreiben: {fehler}"),
            SupervisorFehler::Rohstrom(fehler) => write!(f, "Rohstrom oeffnen: {fehler}"),
        }
    }
}

impl std::error::Error for SupervisorFehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SupervisorFehler::Cgroup(fehler) => Some(fehler),
            SupervisorFehler::KindStart(fehler) => Some(fehler),
            SupervisorFehler::Stat(fehler) => Some(fehler),
            SupervisorFehler::Prozess(fehler) => Some(fehler),
            SupervisorFehler::PidDatei(fehler) => Some(fehler),
            SupervisorFehler::Rohstrom(fehler) => Some(fehler),
            SupervisorFehler::Konfiguration(_)
            | SupervisorFehler::KindVerschwunden
            | SupervisorFehler::KindBeitritt(_) => None,
        }
    }
}

impl From<CgroupFehler> for SupervisorFehler {
    fn from(fehler: CgroupFehler) -> Self {
        SupervisorFehler::Cgroup(fehler)
    }
}

impl From<StatFehler> for SupervisorFehler {
    fn from(fehler: StatFehler) -> Self {
        SupervisorFehler::Stat(fehler)
    }
}

impl From<ProzessFehler> for SupervisorFehler {
    fn from(fehler: ProzessFehler) -> Self {
        SupervisorFehler::Prozess(fehler)
    }
}

impl From<PidDateiFehler> for SupervisorFehler {
    fn from(fehler: PidDateiFehler) -> Self {
        SupervisorFehler::PidDatei(fehler)
    }
}

impl From<RohstromFehler> for SupervisorFehler {
    fn from(fehler: RohstromFehler) -> Self {
        SupervisorFehler::Rohstrom(fehler)
    }
}

/// Fehler bei der Waisen-Recovery.
#[derive(Debug)]
pub enum RecoveryFehler {
    /// Die PID-Datei liess sich nicht lesen oder parsen.
    PidDatei(PidDateiFehler),
    /// Eine cgroup-Operation ist fehlgeschlagen.
    Cgroup(CgroupFehler),
}

impl fmt::Display for RecoveryFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecoveryFehler::PidDatei(fehler) => write!(f, "PID-Datei: {fehler}"),
            RecoveryFehler::Cgroup(fehler) => write!(f, "Lauf-cgroup: {fehler}"),
        }
    }
}

impl std::error::Error for RecoveryFehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RecoveryFehler::PidDatei(fehler) => Some(fehler),
            RecoveryFehler::Cgroup(fehler) => Some(fehler),
        }
    }
}

impl From<PidDateiFehler> for RecoveryFehler {
    fn from(fehler: PidDateiFehler) -> Self {
        RecoveryFehler::PidDatei(fehler)
    }
}

impl From<CgroupFehler> for RecoveryFehler {
    fn from(fehler: CgroupFehler) -> Self {
        RecoveryFehler::Cgroup(fehler)
    }
}
