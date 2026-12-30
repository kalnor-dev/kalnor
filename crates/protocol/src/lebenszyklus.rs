//! Embedded lifecycle table from `schemas/lifecycle.json`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::OnceLock;

use serde::Deserialize;

/// Lifecycle table listing allowed state transitions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Lebenszyklus {
    /// Schema version of the lifecycle table.
    #[serde(rename = "schema_version")]
    pub schema_version: u64,
    /// Initial state of a new run.
    pub initial: String,
    /// All valid states.
    pub states: Vec<String>,
    /// States reached by explicit decision rather than process exit.
    pub resolution_states: Vec<String>,
    /// Terminal states with no outgoing transitions.
    pub terminal: Vec<String>,
    /// Allowed target states per source state.
    pub transitions: BTreeMap<String, Vec<String>>,
}

/// Error loading the embedded lifecycle table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LebenszyklusFehler {
    /// The embedded table could not be parsed.
    Parsen(String),
}

impl fmt::Display for LebenszyklusFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LebenszyklusFehler::Parsen(text) => write!(f, "Lebenszyklus parsen: {text}"),
        }
    }
}

impl std::error::Error for LebenszyklusFehler {}

impl Lebenszyklus {
    /// Embedded table; parsed once.
    ///
    /// # Errors
    ///
    /// Returns [`LebenszyklusFehler::Parsen`] if the embedded
    /// `schemas/lifecycle.json` cannot be parsed.
    pub fn eingebettet() -> Result<&'static Lebenszyklus, LebenszyklusFehler> {
        static TABELLE: OnceLock<Result<Lebenszyklus, LebenszyklusFehler>> = OnceLock::new();
        TABELLE
            .get_or_init(parsen)
            .as_ref()
            .map_err(LebenszyklusFehler::clone)
    }

    /// Checks whether transitioning from `von` to `nach` is allowed.
    #[must_use]
    pub fn uebergang_erlaubt(&self, von: &str, nach: &str) -> bool {
        self.transitions
            .get(von)
            .is_some_and(|ziele| ziele.iter().any(|ziel| ziel.as_str() == nach))
    }
}

fn parsen() -> Result<Lebenszyklus, LebenszyklusFehler> {
    serde_json::from_str(include_str!("../../../schemas/lifecycle.json"))
        .map_err(|fehler| LebenszyklusFehler::Parsen(fehler.to_string()))
}

/// "Transition allowed" query against the embedded table.
///
/// # Errors
///
/// Returns [`LebenszyklusFehler::Parsen`] if the embedded table cannot be
/// parsed.
pub fn uebergang_erlaubt(von: &str, nach: &str) -> Result<bool, LebenszyklusFehler> {
    Ok(Lebenszyklus::eingebettet()?.uebergang_erlaubt(von, nach))
}

#[cfg(test)]
mod tests {
    use super::{Lebenszyklus, uebergang_erlaubt};

    #[test]
    fn tabelle_wird_geladen() {
        assert_eq!(Lebenszyklus::eingebettet().unwrap().initial, "queued");
    }

    #[test]
    fn normaler_start_ist_erlaubt() {
        assert!(uebergang_erlaubt("queued", "starting").unwrap());
    }

    #[test]
    fn sprung_ueber_start_ist_nicht_erlaubt() {
        assert!(!uebergang_erlaubt("queued", "running").unwrap());
    }

    #[test]
    fn terminaler_zustand_hat_keinen_ausgang() {
        assert!(!uebergang_erlaubt("succeeded", "running").unwrap());
    }
}
