//! Fehler des Codex-Adapters.

use std::fmt;

use kalnor_lebenszyklus::LebenszyklusFehler;
use kalnor_ledger::ZustandsFehler;

use crate::SupervisorFehler;

/// Fehler beim Bauen, Pruefen oder Ausfuehren eines Codex-Laufs.
#[derive(Debug)]
pub enum CodexFehler {
    /// Der Prompt ist leer.
    LeererPrompt,
    /// Der Prompt beginnt mit einem Bindestrich.
    PromptBeginntMitBindestrich,
    /// Ein Wert (Modell, Session oder Verzeichnis) beginnt mit einem Bindestrich.
    WertBeginntMitBindestrich(String),
    /// Das Arbeitsverzeichnis ist nicht absolut.
    ArbeitsverzeichnisNichtAbsolut(String),
    /// Ein Pfad der Rechte-Tabelle ist nicht absolut oder enthaelt Zeichen, die in der
    /// Konfiguration nicht sicher quotierbar sind.
    PfadUngueltig(String),
    /// Die Huelle (etwa bwrap) traegt die Codex-Argumente nicht unveraendert.
    HuelleUnpassend,
    /// Die Abo-Policy wurde verletzt; der Start findet nicht statt.
    AboPolicy(String),
    /// Fehler im Zustands-Speicher.
    Zustand(ZustandsFehler),
    /// Fehler in einem Lebenszyklus-Ablauf.
    Lebenszyklus(LebenszyklusFehler),
    /// Fehler im Supervisor.
    Supervisor(SupervisorFehler),
}

impl fmt::Display for CodexFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CodexFehler::LeererPrompt => write!(f, "Codex-Adapter: Prompt ist leer"),
            CodexFehler::PromptBeginntMitBindestrich => {
                write!(f, "Codex-Adapter: Prompt darf nicht mit '-' beginnen")
            }
            CodexFehler::WertBeginntMitBindestrich(name) => {
                write!(f, "Codex-Adapter: Wert {name} darf nicht mit '-' beginnen")
            }
            CodexFehler::ArbeitsverzeichnisNichtAbsolut(pfad) => {
                write!(
                    f,
                    "Codex-Adapter: Arbeitsverzeichnis ist nicht absolut: {pfad}"
                )
            }
            CodexFehler::PfadUngueltig(pfad) => {
                write!(f, "Codex-Adapter: Pfad der Rechte-Tabelle ungültig: {pfad}")
            }
            CodexFehler::HuelleUnpassend => write!(
                f,
                "Codex-Adapter: Huelle traegt die Codex-Argumente nicht unveraendert"
            ),
            CodexFehler::AboPolicy(text) => {
                write!(f, "Codex-Adapter: Abo-Policy verletzt ({text})")
            }
            CodexFehler::Zustand(fehler) => {
                write!(f, "Codex-Adapter: Zustands-Speicher: {fehler}")
            }
            CodexFehler::Lebenszyklus(fehler) => {
                write!(f, "Codex-Adapter: Lebenszyklus: {fehler}")
            }
            CodexFehler::Supervisor(fehler) => write!(f, "Codex-Adapter: Supervisor: {fehler}"),
        }
    }
}

impl std::error::Error for CodexFehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CodexFehler::Zustand(fehler) => Some(fehler),
            CodexFehler::Lebenszyklus(fehler) => Some(fehler),
            CodexFehler::Supervisor(fehler) => Some(fehler),
            _ => None,
        }
    }
}

impl From<ZustandsFehler> for CodexFehler {
    fn from(fehler: ZustandsFehler) -> Self {
        CodexFehler::Zustand(fehler)
    }
}

impl From<LebenszyklusFehler> for CodexFehler {
    fn from(fehler: LebenszyklusFehler) -> Self {
        CodexFehler::Lebenszyklus(fehler)
    }
}

impl From<SupervisorFehler> for CodexFehler {
    fn from(fehler: SupervisorFehler) -> Self {
        CodexFehler::Supervisor(fehler)
    }
}
