//! Fehler der Speicherschicht.

use std::fmt;

use kalnor_protokoll::kette::KettenFehler;

/// Fehler des Ereignis-Speichers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventStoreFehler {
    /// SQLite meldete einen Fehler.
    Sqlite(String),
    /// Der vollstaendige Umschlag verletzt den Ereignis-Vertrag.
    UngueltigesEreignis(String),
    /// Zum Lauf existieren keine Ereignisse.
    LaufFehlt { run_id: String },
    /// Ereignisse existieren, aber der zugehoerige Kopf fehlt.
    KopfFehlt { run_id: String },
    /// Die Kette ist ungueltig (Manipulation oder Umordnung).
    Kette(KettenFehler),
    /// Die Ereignisse gehoeren nicht zum angefragten Lauf.
    FremdeRunId { erwartet: String, ist: String },
    /// Der gespeicherte Text ist nicht die kanonische Form.
    NichtKanonisch {
        seq: u64,
        erwartet: String,
        ist: String,
    },
    /// Die Kette wurde am Ende abgeschnitten.
    Abschneiden { erwartet: u64, ist: u64 },
    /// Der Kopf-Hash passt nicht zum letzten Ereignis.
    KopfHashStimmtNicht { erwartet: String, ist: String },
    /// JSON liess sich nicht (de)serialisieren.
    Serialisierung(String),
    /// Interner Fehler.
    Intern(String),
}

impl fmt::Display for EventStoreFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EventStoreFehler::Sqlite(text) => write!(f, "SQLite: {text}"),
            EventStoreFehler::UngueltigesEreignis(text) => {
                write!(f, "ungueltiges Ereignis: {text}")
            }
            EventStoreFehler::LaufFehlt { run_id } => write!(f, "Lauf fehlt: {run_id}"),
            EventStoreFehler::KopfFehlt { run_id } => write!(f, "Kopf fehlt: {run_id}"),
            EventStoreFehler::Kette(fehler) => write!(f, "Kette ungueltig: {fehler}"),
            EventStoreFehler::FremdeRunId { erwartet, ist } => {
                write!(f, "fremde Lauf-ID: erwartet {erwartet}, ist {ist}")
            }
            EventStoreFehler::NichtKanonisch { seq, erwartet, ist } => write!(
                f,
                "seq {seq}: gespeicherter Text ist nicht kanonisch (erwartet {erwartet}, ist {ist})"
            ),
            EventStoreFehler::Abschneiden { erwartet, ist } => {
                write!(
                    f,
                    "Kette am Ende abgeschnitten: erwartet {erwartet}, ist {ist}"
                )
            }
            EventStoreFehler::KopfHashStimmtNicht { erwartet, ist } => {
                write!(f, "Kopf-Hash stimmt nicht: erwartet {erwartet}, ist {ist}")
            }
            EventStoreFehler::Serialisierung(text) => write!(f, "Serialisierung: {text}"),
            EventStoreFehler::Intern(text) => write!(f, "interner Fehler: {text}"),
        }
    }
}

impl std::error::Error for EventStoreFehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            EventStoreFehler::Kette(fehler) => Some(fehler),
            _ => None,
        }
    }
}

impl From<serde_json::Error> for EventStoreFehler {
    fn from(fehler: serde_json::Error) -> Self {
        EventStoreFehler::Serialisierung(fehler.to_string())
    }
}

/// Fehler des Zustands-Speichers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZustandsFehler {
    /// SQLite meldete einen Fehler.
    Sqlite(String),
    /// Der Lauf wurde noch nicht angelegt.
    LaufFehlt { run_id: String },
    /// Der Lauf existiert bereits.
    Existiert { run_id: String },
    /// Der Lauf ist beendet; Schreiben ist verboten.
    Beendet { run_id: String },
    /// Der Lease wird von jemand anderem gehalten oder ist abgelaufen.
    LeaseBelegt { run_id: String },
    /// Die erwartete Epoche stimmt nicht mit der aktuellen ueberein.
    VeralteteEpoche { erwartet: u64, ist: u64 },
    /// Die erwartete Revision stimmt nicht mit der aktuellen ueberein.
    Revisionskonflikt { erwartet: u64, ist: u64 },
    /// Der Uebergang ist laut Lebenszyklus-Tabelle verboten.
    VerbotenerUebergang { von: String, nach: String },
    /// Der Zielzustand ist unbekannt.
    ZustandUnbekannt(String),
    /// Die Lebenszyklus-Tabelle liess sich nicht laden.
    Lebenszyklus(String),
    /// Interner Fehler.
    Intern(String),
}

impl fmt::Display for ZustandsFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ZustandsFehler::Sqlite(text) => write!(f, "SQLite: {text}"),
            ZustandsFehler::LaufFehlt { run_id } => write!(f, "Lauf fehlt: {run_id}"),
            ZustandsFehler::Existiert { run_id } => write!(f, "Lauf existiert: {run_id}"),
            ZustandsFehler::Beendet { run_id } => write!(f, "Lauf beendet: {run_id}"),
            ZustandsFehler::LeaseBelegt { run_id } => write!(f, "Lease belegt: {run_id}"),
            ZustandsFehler::VeralteteEpoche { erwartet, ist } => {
                write!(f, "veraltete Epoche: erwartet {erwartet}, ist {ist}")
            }
            ZustandsFehler::Revisionskonflikt { erwartet, ist } => {
                write!(f, "Revisionskonflikt: erwartet {erwartet}, ist {ist}")
            }
            ZustandsFehler::VerbotenerUebergang { von, nach } => {
                write!(f, "verbotener Uebergang: {von} -> {nach}")
            }
            ZustandsFehler::ZustandUnbekannt(zustand) => {
                write!(f, "unbekannter Zustand: {zustand}")
            }
            ZustandsFehler::Lebenszyklus(text) => write!(f, "Lebenszyklus: {text}"),
            ZustandsFehler::Intern(text) => write!(f, "interner Fehler: {text}"),
        }
    }
}

impl std::error::Error for ZustandsFehler {}

/// Fehler der kombinierten Lauf-Speicher-Operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaufFehler {
    /// Fehler beim Anhaengen des Ereignisses.
    Event(EventStoreFehler),
    /// Fehler beim Zustands-Uebergang.
    Zustand(ZustandsFehler),
}

impl fmt::Display for LaufFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaufFehler::Event(fehler) => write!(f, "Ereignis-Speicher: {fehler}"),
            LaufFehler::Zustand(fehler) => write!(f, "Zustands-Speicher: {fehler}"),
        }
    }
}

impl std::error::Error for LaufFehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LaufFehler::Event(fehler) => Some(fehler),
            LaufFehler::Zustand(fehler) => Some(fehler),
        }
    }
}

impl From<EventStoreFehler> for LaufFehler {
    fn from(fehler: EventStoreFehler) -> Self {
        LaufFehler::Event(fehler)
    }
}

impl From<ZustandsFehler> for LaufFehler {
    fn from(fehler: ZustandsFehler) -> Self {
        LaufFehler::Zustand(fehler)
    }
}

impl From<rusqlite::Error> for LaufFehler {
    fn from(fehler: rusqlite::Error) -> Self {
        LaufFehler::Zustand(ZustandsFehler::from(fehler))
    }
}

/// Fehler beim Oeffnen oder Einrichten der Datenbank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerFehler {
    /// Die Datenbank liess sich nicht oeffnen.
    Oeffnen(String),
    /// Die Datenbank existiert nicht.
    Fehlt { pfad: String },
    /// Die Datenbank hat eine neuere Schema-Version.
    ZuNeueDatenbank { version: i64, unterstuetzt: i64 },
    /// Das Schema liess sich nicht einrichten.
    Einrichten(String),
}

impl fmt::Display for LedgerFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LedgerFehler::Oeffnen(text) => write!(f, "Datenbank oeffnen: {text}"),
            LedgerFehler::Fehlt { pfad } => write!(f, "Datenbank fehlt: {pfad}"),
            LedgerFehler::ZuNeueDatenbank {
                version,
                unterstuetzt,
            } => write!(
                f,
                "Datenbank zu neu: Version {version}, unterstuetzt {unterstuetzt}"
            ),
            LedgerFehler::Einrichten(text) => write!(f, "Schema einrichten: {text}"),
        }
    }
}

impl std::error::Error for LedgerFehler {}
