//! Fehler des Antigravity-Adapters (`agy`).

use std::fmt;

use kalnor_lebenszyklus::LebenszyklusFehler;
use kalnor_ledger::{EventStoreFehler, ZustandsFehler};

use crate::SupervisorFehler;

/// Fehler beim Bauen, Pruefen oder Ausfuehren eines `agy`-Laufs.
#[derive(Debug)]
pub enum AgyFehler {
    /// Der Prompt ist leer.
    LeererPrompt,
    /// Der Prompt beginnt mit einem Bindestrich.
    PromptBeginntMitBindestrich,
    /// Ein Wert (Modell, Effort, Agent, Session oder Settings-Pfad) beginnt mit einem Bindestrich.
    WertBeginntMitBindestrich(String),
    /// Ein Argumentwert (z. B. Agent-Name) enthaelt ungueltige Zeichen oder ist zu lang.
    WertUngueltig(String),
    /// Ein Pfad (etwa `--settings`) ist nicht absolut oder enthaelt Null-Bytes.
    PfadUngueltig(String),
    /// Die Abo-Policy wurde verletzt; der Start findet nicht statt.
    AboPolicy(String),
    /// Die Huelle (bwrap) traegt die `agy`-Argumente nicht unveraendert.
    HuelleUnpassend,
    /// Fehler im Ereignis-Speicher.
    Event(EventStoreFehler),
    /// Fehler im Zustands-Speicher.
    Zustand(ZustandsFehler),
    /// Fehler in einem Lebenszyklus-Ablauf.
    Lebenszyklus(LebenszyklusFehler),
    /// Fehler im Supervisor.
    Supervisor(SupervisorFehler),
    /// Zeitstempel liess sich nicht erzeugen.
    Zeitstempel(String),
}

impl fmt::Display for AgyFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AgyFehler::LeererPrompt => write!(f, "Agy-Adapter: Prompt ist leer"),
            AgyFehler::PromptBeginntMitBindestrich => {
                write!(f, "Agy-Adapter: Prompt darf nicht mit '-' beginnen")
            }
            AgyFehler::WertBeginntMitBindestrich(name) => {
                write!(f, "Agy-Adapter: Wert {name} darf nicht mit '-' beginnen")
            }
            AgyFehler::WertUngueltig(text) => {
                write!(f, "Agy-Adapter: Wert ungueltig ({text})")
            }
            AgyFehler::PfadUngueltig(pfad) => {
                write!(f, "Agy-Adapter: Pfad ungueltig ({pfad})")
            }
            AgyFehler::AboPolicy(text) => {
                write!(f, "Agy-Adapter: Abo-Policy verletzt ({text})")
            }
            AgyFehler::HuelleUnpassend => write!(
                f,
                "Agy-Adapter: Huelle traegt die agy-Argumente nicht unveraendert"
            ),
            AgyFehler::Event(fehler) => write!(f, "Agy-Adapter: Ereignis-Speicher: {fehler}"),
            AgyFehler::Zustand(fehler) => {
                write!(f, "Agy-Adapter: Zustands-Speicher: {fehler}")
            }
            AgyFehler::Lebenszyklus(fehler) => {
                write!(f, "Agy-Adapter: Lebenszyklus: {fehler}")
            }
            AgyFehler::Supervisor(fehler) => write!(f, "Agy-Adapter: Supervisor: {fehler}"),
            AgyFehler::Zeitstempel(text) => write!(f, "Agy-Adapter: Zeitstempel: {text}"),
        }
    }
}

impl std::error::Error for AgyFehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AgyFehler::Event(fehler) => Some(fehler),
            AgyFehler::Zustand(fehler) => Some(fehler),
            AgyFehler::Lebenszyklus(fehler) => Some(fehler),
            AgyFehler::Supervisor(fehler) => Some(fehler),
            _ => None,
        }
    }
}

impl From<EventStoreFehler> for AgyFehler {
    fn from(fehler: EventStoreFehler) -> Self {
        AgyFehler::Event(fehler)
    }
}

impl From<ZustandsFehler> for AgyFehler {
    fn from(fehler: ZustandsFehler) -> Self {
        AgyFehler::Zustand(fehler)
    }
}

impl From<LebenszyklusFehler> for AgyFehler {
    fn from(fehler: LebenszyklusFehler) -> Self {
        AgyFehler::Lebenszyklus(fehler)
    }
}

impl From<SupervisorFehler> for AgyFehler {
    fn from(fehler: SupervisorFehler) -> Self {
        AgyFehler::Supervisor(fehler)
    }
}
