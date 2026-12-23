//! Oeffentliche Datentypen des Supervisors.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kalnor_protocol::RunId;

/// Standard-Wurzel des cgroup-v2-Dateisystems.
pub const CGROUP_WURZEL_STANDARD: &str = "/sys/fs/cgroup";

/// Standardwert fuer die maximale Laenge einer Ausgabezeile.
pub const MAX_ZEILENLAENGE_STANDARD: usize = 1024 * 1024;

/// Herkunft einer Ausgabezeile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kanal {
    /// Standardausgabe.
    Stdout,
    /// Standardfehlerausgabe.
    Stderr,
}

impl fmt::Display for Kanal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kanal::Stdout => f.write_str("stdout"),
            Kanal::Stderr => f.write_str("stderr"),
        }
    }
}

/// Eine gelesene Zeile ohne Zeilenumbruch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zeile {
    /// Kanal, von dem die Zeile stammt.
    pub kanal: Kanal,
    /// Zeileninhalt ohne abschliessenden Zeilenumbruch.
    pub inhalt: Vec<u8>,
    /// `true`, wenn dieser Teil die Zeile abschliesst. Zerlegte Zeilen
    /// liefern fuer alle Teile ausser dem letzten `false`.
    pub zeile_endet: bool,
}

/// Ziel, an das der Supervisor gelesene Zeilen liefert.
pub trait ZeilenZiel {
    /// Nimmt eine Zeile entgegen. Blockiert die Rueckgabe, entsteht Gegendruck.
    fn zeile(&mut self, zeile: Zeile);
}

impl<Z: ZeilenZiel> ZeilenZiel for Arc<Mutex<Z>> {
    fn zeile(&mut self, zeile: Zeile) {
        if let Ok(mut wert) = self.lock() {
            wert.zeile(zeile);
        }
    }
}

/// Abbruch-Handle, das der Aufrufer eines Laufs ausloesen kann.
///
/// Die Bibliothek installiert selbst keine prozessweiten Signal-Handler; der
/// Aufrufer (CLI oder Daemon) uebersetzt Signale in dieses Handle.
#[derive(Debug, Clone)]
pub struct Abbruch {
    flag: Arc<AtomicBool>,
    hart: Arc<AtomicBool>,
    frist: Option<Instant>,
}

impl Abbruch {
    /// Baut ein neues, nicht gesetztes Handle.
    pub fn neu() -> Abbruch {
        Abbruch {
            flag: Arc::new(AtomicBool::new(false)),
            hart: Arc::new(AtomicBool::new(false)),
            frist: None,
        }
    }

    /// Begrenzt das kooperative Warten einer Erweiterung, ohne das gemeinsame
    /// Abbruch-Flag zu setzen. Eine bereits geltende Frist kann nur sinken.
    #[must_use]
    pub fn mit_frist(&self, ende: Instant) -> Self {
        Self {
            frist: Some(self.frist.map_or(ende, |t| t.min(ende))),
            ..self.clone()
        }
    }

    /// Loest den Abbruch aus.
    pub fn ausloesen(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }

    /// Loest einen harten Abbruch aus: kein SIGTERM-Vorlauf, direkt
    /// `cgroup.kill` ueber den Supervisor.
    pub fn ausloesen_hart(&self) {
        self.flag.store(true, Ordering::Relaxed);
        self.hart.store(true, Ordering::Relaxed);
    }

    /// Gibt an, ob der Abbruch ausgeloest oder die lokale Frist erreicht wurde.
    pub fn ist_gesetzt(&self) -> bool {
        self.flag.load(Ordering::Relaxed) || self.frist.is_some_and(|t| Instant::now() >= t)
    }

    /// Gibt an, ob der harte Abbruch verlangt wurde.
    pub fn ist_hart(&self) -> bool {
        self.hart.load(Ordering::Relaxed)
    }

    /// Das Abbruch-Flag selbst, fuer Aufrufer, die ein `&AtomicBool` erwarten
    /// (z. B. wartende Sperren und Startfristen). Enthaelt keine lokale Frist.
    pub fn als_flag(&self) -> &AtomicBool {
        &self.flag
    }
}

impl Default for Abbruch {
    fn default() -> Self {
        Abbruch::neu()
    }
}

/// Wie ein Kind beendet wurde.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Beendigung {
    /// Regulaerer Exit mit Code.
    ExitCode(i32),
    /// Beendet durch Signal mit Nummer.
    Signal(i32),
}

impl fmt::Display for Beendigung {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Beendigung::ExitCode(code) => write!(f, "Exitcode {code}"),
            Beendigung::Signal(signal) => write!(f, "Signal {signal}"),
        }
    }
}

/// Grund fuer das Ende eines Laufs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Grund {
    /// Das Kind hat sich selbst beendet.
    Beendet,
    /// Die Laufzeit wurde ueberschritten.
    Timeout,
    /// Das Abbruch-Handle wurde ausgeloest.
    Abgebrochen,
    /// Ein Laufzeitfehler, etwa ein Lesefehler auf der Ausgabe.
    Fehler(String),
}

impl fmt::Display for Grund {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Grund::Beendet => f.write_str("beendet"),
            Grund::Timeout => f.write_str("timeout"),
            Grund::Abgebrochen => f.write_str("abgebrochen"),
            Grund::Fehler(text) => write!(f, "fehler: {text}"),
        }
    }
}

/// Ein Prozess, der nach Ablauf der Fristen noch lebt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ueberlebender {
    /// Prozess-ID.
    pub pid: u32,
    /// Startzeit aus `/proc`, zur eindeutigen Identifikation.
    pub startzeit: u64,
    /// `true`, wenn es sich um die Kindwurzel handelt.
    pub ist_wurzel: bool,
}

/// Ein Prozess, der beim Ende der Kindwurzel noch in der Lauf-cgroup war.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestProzess {
    /// Prozess-ID.
    pub pid: u32,
    /// Kommandoname aus `/proc/<pid>/comm`.
    pub comm: String,
}

/// Ergebnis eines ueberwachten Laufs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Abschlussergebnis {
    /// Exitcode oder Signal der Kindwurzel, falls einsammelbar.
    pub beendigung: Option<Beendigung>,
    /// Grund fuer das Ende.
    pub grund: Grund,
    /// `true`, wenn stdout und stderr vollstaendig gelesen wurden.
    pub ausgabe_vollstaendig: bool,
    /// Detail, wenn die Ausgabe nicht vollstaendig ist.
    pub ausgabe_detail: Option<String>,
    /// Dauer in Millisekunden.
    pub dauer_ms: u128,
    /// Prozesse, die nach den Fristen noch lebten.
    pub ueberlebende: Vec<Ueberlebender>,
    /// `true`, wenn das Ziel die Zustellung blockiert hat.
    pub ziel_blockiert: bool,
    /// Fehler beim Aufraeumen der Lauf-cgroup, falls einer auftrat.
    pub aufraeum_fehler: Option<String>,
    /// `true`, wenn die Lauf-cgroup bestaetigt entfernt wurde.
    pub cgroup_entfernt: bool,
    /// Prozesse, die beim Ende der Kindwurzel noch in der Lauf-cgroup waren.
    pub rest_nach_wurzel: Vec<RestProzess>,
    /// Dauer von Wurzelende bis zum Leerlaufen der Lauf-cgroup in Millisekunden.
    pub nachlauf_ms: u128,
    /// `true`, wenn `cgroup.kill` noetig war.
    pub cgroup_kill: bool,
}

/// Gemeinsamer Streaming-Kanal fuer fortlaufende stdin-Nachrichten (`stream-json`).
pub type StdinKanal = std::sync::Arc<std::sync::Mutex<Option<std::sync::mpsc::Receiver<Vec<u8>>>>>;

/// Konfiguration eines Laufs.
#[derive(Debug, Clone)]
pub struct SupervisorKonfiguration {
    /// Auszufuehrendes Programm.
    pub programm: PathBuf,
    /// Trampolin-Binary, das das Kind in die cgroup eintraegt.
    pub trampolin: PathBuf,
    /// Wurzel des cgroup-v2-Dateisystems; muss absolut sein.
    pub cgroup_wurzel: PathBuf,
    /// Eindeutige Lauf-ID; bildet den Namen der Lauf-cgroup.
    pub run_id: RunId,
    /// Argumente fuer das Programm.
    pub argumente: Vec<OsString>,
    /// Arbeitsverzeichnis des Kinds.
    pub arbeitsverzeichnis: PathBuf,
    /// Erlaubte Umgebungsvariablen, die vom Supervisor uebernommen werden.
    pub env_erlaubt: BTreeSet<String>,
    /// Zusaetzlich gesetzte Umgebungsvariablen.
    pub env_explizit: BTreeMap<String, String>,
    /// Zeitlimit fuer den Lauf.
    pub timeout: Option<Duration>,
    /// Frist fuer den Beitritt des Kinds in die Lauf-cgroup.
    pub beitritt_frist: Duration,
    /// Frist nach SIGTERM bis zum `cgroup.kill`.
    pub term_frist: Duration,
    /// Frist nach `cgroup.kill` bis zur Meldung Ueberlebender.
    pub kill_frist: Duration,
    /// Nachlauf, um offene Ausgabepfeifen nach Prozessende zu leeren.
    pub ausgabe_nachlauf_frist: Duration,
    /// Maximale Laenge einer einzelnen Ausgabezeile; `0` ist ungueltig.
    pub max_zeilenlaenge: usize,
    /// Pfad der PID-Datei, falls gewuenscht.
    pub pid_datei: Option<PathBuf>,
    /// Verzeichnis des Rohstroms, falls gewuenscht.
    pub rohstrom_verzeichnis: Option<PathBuf>,
    /// Optionale Daten fuer stdin des Kindes (werden geschrieben und mit EOF geschlossen).
    pub stdin_daten: Option<Vec<u8>>,
    /// Optionaler Streaming-Kanal fuer fortlaufende stdin-Nachrichten (z.B. agy stream-json).
    pub stdin_kanal: Option<StdinKanal>,
    /// Testhaken (nur mit `debug_assertions` wirksam): Ordner fuer den Halt
    /// nach beobachtetem Wurzelende, siehe `testhaken_nach_wurzelende`.
    #[doc(hidden)]
    pub testhaken_nach_wurzelende: Option<PathBuf>,
}

impl SupervisorKonfiguration {
    /// Baut eine Konfiguration mit sicheren Standardwerten.
    pub fn neu(programm: PathBuf, trampolin: PathBuf, run_id: RunId) -> Self {
        SupervisorKonfiguration {
            programm,
            trampolin,
            cgroup_wurzel: PathBuf::from(CGROUP_WURZEL_STANDARD),
            run_id,
            argumente: Vec::new(),
            arbeitsverzeichnis: PathBuf::from("."),
            env_erlaubt: BTreeSet::new(),
            env_explizit: BTreeMap::new(),
            timeout: None,
            beitritt_frist: Duration::from_secs(5),
            term_frist: Duration::from_secs(5),
            kill_frist: Duration::from_secs(5),
            ausgabe_nachlauf_frist: Duration::from_secs(2),
            max_zeilenlaenge: MAX_ZEILENLAENGE_STANDARD,
            pid_datei: None,
            rohstrom_verzeichnis: None,
            stdin_daten: None,
            stdin_kanal: None,
            testhaken_nach_wurzelende: None,
        }
    }
}

/// Dreiwertige Lebendpruefung eines Supervisors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leben {
    /// Der Prozess existiert nicht mehr oder ist ein Zombie.
    Tot,
    /// Der Prozess lebt mit passender Startzeit.
    Lebt,
    /// Der Zustand liess sich nicht sicher bestimmen.
    Unbekannt,
}

impl fmt::Display for Leben {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Leben::Tot => f.write_str("tot"),
            Leben::Lebt => f.write_str("lebt"),
            Leben::Unbekannt => f.write_str("unbekannt"),
        }
    }
}

/// Ergebnis eines Signals an eine ueber die Startzeit identifizierte PID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorSignal {
    /// Das Signal wurde ueber genau den zuvor geoeffneten pidfd gesendet.
    Gesendet,
    /// Der Prozess existiert nicht mehr oder die Startzeit weicht ab; es
    /// wurde nichts signalisiert.
    Tot,
}

/// Aktion einer Waisen-Recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryAktion {
    /// Der Waisenbaum wurde vollstaendig beendet.
    Beendet,
    /// Der Supervisor ist tot und die Lauf-cgroup ist bereits verschwunden.
    CgroupVerschwunden,
    /// Es gab nichts zu tun.
    NichtsZuTun,
    /// Es blieben Prozesse am Leben.
    Ueberlebende {
        /// Zahl der noch lebenden Restprozesse.
        anzahl: usize,
    },
    /// Die Lauf-cgroup liess sich nicht entfernen; es bleibt ein Rest zurueck.
    Rest,
    /// Der Supervisor lebt noch.
    SupervisorLebt,
    /// Der Zustand des Supervisors ist unbekannt.
    Unbekannt,
}

impl fmt::Display for RecoveryAktion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecoveryAktion::Beendet => f.write_str("beendet"),
            RecoveryAktion::CgroupVerschwunden => f.write_str("cgroup verschwunden"),
            RecoveryAktion::NichtsZuTun => f.write_str("nichts zu tun"),
            RecoveryAktion::Ueberlebende { anzahl } => write!(f, "ueberlebende: {anzahl}"),
            RecoveryAktion::Rest => f.write_str("rest"),
            RecoveryAktion::SupervisorLebt => f.write_str("supervisor_lebt"),
            RecoveryAktion::Unbekannt => f.write_str("unbekannt"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lokale_frist_bleibt_lokal_und_laesst_sich_nicht_verlaengern() {
        let abbruch = Abbruch::neu();
        let spaeter = Instant::now() + Duration::from_secs(60);
        let lokal = abbruch.mit_frist(Instant::now());
        assert!(lokal.mit_frist(spaeter).ist_gesetzt());
        assert!(!abbruch.ist_gesetzt());
        let wartend = abbruch.mit_frist(spaeter);
        assert!(!wartend.ist_gesetzt());
        abbruch.ausloesen();
        assert!(wartend.ist_gesetzt());
    }
}
