//! Fehler der Speicherschicht.

use std::fmt;

use kalnor_protocol::kette::KettenFehler;

/// Fehler des Ereignis-Speichers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventStoreFehler {
    /// SQLite meldete einen Fehler.
    Sqlite(String),
    /// Der vollstaendige Umschlag verletzt den Ereignis-Vertrag.
    UngueltigesEreignis(String),
    /// Zum Lauf existieren keine Ereignisse.
    LaufFehlt {
        /// Kennung des gesuchten Laufs.
        run_id: String,
    },
    /// Ereignisse existieren, aber der zugehoerige Kopf fehlt.
    KopfFehlt {
        /// Kennung des betroffenen Laufs.
        run_id: String,
    },
    /// Die Kette ist ungueltig (Manipulation oder Umordnung).
    Kette(KettenFehler),
    /// Die Ereignisse gehoeren nicht zum angefragten Lauf.
    FremdeRunId {
        /// Angefragte Lauf-ID.
        erwartet: String,
        /// Im Ereignis gefundene Lauf-ID.
        ist: String,
    },
    /// Der gespeicherte Text ist nicht die kanonische Form.
    NichtKanonisch {
        /// Sequenznummer des betroffenen Ereignisses.
        seq: u64,
        /// Erwartete kanonische Darstellung.
        erwartet: String,
        /// Tatsaechlich gespeicherter Text.
        ist: String,
    },
    /// Die Kette wurde am Ende abgeschnitten.
    Abschneiden {
        /// Laut Kopf erwartete Anzahl oder letzte `seq`.
        erwartet: u64,
        /// Tatsaechlich gefundene Anzahl oder letzte `seq`.
        ist: u64,
    },
    /// Der Kopf-Hash passt nicht zum letzten Ereignis.
    KopfHashStimmtNicht {
        /// Im Kopf gespeicherter Hash.
        erwartet: String,
        /// Aus dem letzten Ereignis berechneter Hash.
        ist: String,
    },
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
    LaufFehlt {
        /// Kennung des gesuchten Laufs.
        run_id: String,
    },
    /// Der Lauf existiert bereits.
    Existiert {
        /// Kennung des bereits vorhandenen Laufs.
        run_id: String,
    },
    /// Der Lauf ist beendet; Schreiben ist verboten.
    Beendet {
        /// Kennung des beendeten Laufs.
        run_id: String,
    },
    /// Der Lease wird von jemand anderem gehalten oder ist abgelaufen.
    LeaseBelegt {
        /// Kennung des betroffenen Laufs.
        run_id: String,
    },
    /// Die erwartete Epoche stimmt nicht mit der aktuellen ueberein.
    VeralteteEpoche {
        /// Vom Aufrufer erwartete Epoche.
        erwartet: u64,
        /// Aktuelle Epoche in der Datenbank.
        ist: u64,
    },
    /// Die erwartete Revision stimmt nicht mit der aktuellen ueberein.
    Revisionskonflikt {
        /// Vom Aufrufer erwartete Revision.
        erwartet: u64,
        /// Aktuelle Revision in der Datenbank.
        ist: u64,
    },
    /// Der Uebergang ist laut Lebenszyklus-Tabelle verboten.
    VerbotenerUebergang {
        /// Aktueller Ausgangszustand.
        von: String,
        /// Angeforderter Zielzustand.
        nach: String,
    },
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
    Fehlt {
        /// Erwarteter Dateipfad der Datenbank.
        pfad: String,
    },
    /// Die Datenbank hat eine neuere Schema-Version.
    ZuNeueDatenbank {
        /// Gefundene Schema-Version (`PRAGMA user_version`).
        version: i64,
        /// Hoechste von dieser Version unterstuetzte Schema-Version.
        unterstuetzt: i64,
    },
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
