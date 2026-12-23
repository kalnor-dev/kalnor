//! Fehler des Claude-Adapters.

use std::fmt;

use kalnor_lebenszyklus::LebenszyklusFehler;
use kalnor_ledger::{EventStoreFehler, ZustandsFehler};

use crate::SupervisorFehler;

/// Fehler beim Bauen, Pruefen oder Ausfuehren eines Claude-Laufs.
#[derive(Debug)]
pub enum ClaudeFehler {
    /// Der Prompt ist leer.
    LeererPrompt,
    /// Der Prompt beginnt mit einem Bindestrich.
    PromptBeginntMitBindestrich,
    /// Ein Wert (Modell, Werkzeug, Regel oder Session) beginnt mit einem Bindestrich.
    WertBeginntMitBindestrich(String),
    /// Ein Profilwert (z. B. Budget oder Fallback-Modell) ist formal ungueltig.
    WertUngueltig(String),
    /// Die Abo-Policy wurde verletzt; der Start findet nicht statt.
    AboPolicy(String),
    /// Die Huelle (bwrap) traegt die claude-Argumente nicht unveraendert.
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

impl fmt::Display for ClaudeFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClaudeFehler::LeererPrompt => write!(f, "Claude-Adapter: Prompt ist leer"),
            ClaudeFehler::PromptBeginntMitBindestrich => {
                write!(f, "Claude-Adapter: Prompt darf nicht mit '-' beginnen")
            }
            ClaudeFehler::WertBeginntMitBindestrich(name) => {
                write!(f, "Claude-Adapter: Wert {name} darf nicht mit '-' beginnen")
            }
            ClaudeFehler::WertUngueltig(text) => {
                write!(f, "Claude-Adapter: Wert ungueltig ({text})")
            }
            ClaudeFehler::AboPolicy(text) => {
                write!(f, "Claude-Adapter: Abo-Policy verletzt ({text})")
            }
            ClaudeFehler::HuelleUnpassend => write!(
                f,
                "Claude-Adapter: Huelle traegt die claude-Argumente nicht unveraendert"
            ),
            ClaudeFehler::Event(fehler) => write!(f, "Claude-Adapter: Ereignis-Speicher: {fehler}"),
            ClaudeFehler::Zustand(fehler) => {
                write!(f, "Claude-Adapter: Zustands-Speicher: {fehler}")
            }
            ClaudeFehler::Lebenszyklus(fehler) => {
                write!(f, "Claude-Adapter: Lebenszyklus: {fehler}")
            }
            ClaudeFehler::Supervisor(fehler) => write!(f, "Claude-Adapter: Supervisor: {fehler}"),
            ClaudeFehler::Zeitstempel(text) => write!(f, "Claude-Adapter: Zeitstempel: {text}"),
        }
    }
}

impl std::error::Error for ClaudeFehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ClaudeFehler::Event(fehler) => Some(fehler),
            ClaudeFehler::Zustand(fehler) => Some(fehler),
            ClaudeFehler::Lebenszyklus(fehler) => Some(fehler),
            ClaudeFehler::Supervisor(fehler) => Some(fehler),
            _ => None,
        }
    }
}

impl From<EventStoreFehler> for ClaudeFehler {
    fn from(fehler: EventStoreFehler) -> Self {
        ClaudeFehler::Event(fehler)
    }
}

impl From<ZustandsFehler> for ClaudeFehler {
    fn from(fehler: ZustandsFehler) -> Self {
        ClaudeFehler::Zustand(fehler)
    }
}

impl From<LebenszyklusFehler> for ClaudeFehler {
    fn from(fehler: LebenszyklusFehler) -> Self {
        ClaudeFehler::Lebenszyklus(fehler)
    }
}

impl From<SupervisorFehler> for ClaudeFehler {
    fn from(fehler: SupervisorFehler) -> Self {
        ClaudeFehler::Supervisor(fehler)
    }
}
