//! Fehler des Codex-Adapters.

use std::fmt;

use kalnor_ledger::ZustandsFehler;
use kalnor_lifecycle::LebenszyklusFehler;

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
            CodexFehler::LeererPrompt => write!(f, "Codex adapter: prompt is empty"),
            CodexFehler::PromptBeginntMitBindestrich => {
                write!(f, "Codex adapter: prompt must not start with '-'")
            }
            CodexFehler::WertBeginntMitBindestrich(name) => {
                write!(f, "Codex adapter: value {name} must not start with '-'")
            }
            CodexFehler::ArbeitsverzeichnisNichtAbsolut(pfad) => {
                write!(
                    f,
                    "Codex adapter: working directory is not absolute: {pfad}"
                )
            }
            CodexFehler::PfadUngueltig(pfad) => {
                write!(f, "Codex adapter: invalid permission table path: {pfad}")
            }
            CodexFehler::HuelleUnpassend => write!(
                f,
                "Codex adapter: wrapper does not pass Codex arguments unchanged"
            ),
            CodexFehler::AboPolicy(text) => {
                write!(f, "Codex adapter: subscription policy violated ({text})")
            }
            CodexFehler::Zustand(fehler) => {
                write!(f, "Codex adapter: state store: {fehler}")
            }
            CodexFehler::Lebenszyklus(fehler) => {
                write!(f, "Codex adapter: lifecycle: {fehler}")
            }
            CodexFehler::Supervisor(fehler) => write!(f, "Codex adapter: supervisor: {fehler}"),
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
