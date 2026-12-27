//! Eingebettete Lebenszyklus-Tabelle aus `schemas/lifecycle.json`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::OnceLock;

use serde::Deserialize;

/// Lebenszyklus-Tabelle mit erlaubten Uebergaengen.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Lebenszyklus {
    /// Schemaversion der Lebenszyklus-Tabelle.
    #[serde(rename = "schema_version")]
    pub schema_version: u64,
    /// Startzustand eines neuen Laufs.
    pub initial: String,
    /// Alle gueltigen Zustaende.
    pub states: Vec<String>,
    /// Zustaende, die per Entscheidung statt per Prozessende erreicht werden.
    pub resolution_states: Vec<String>,
    /// Endzustaende ohne ausgehende Uebergaenge.
    pub terminal: Vec<String>,
    /// Erlaubte Folge-Zustaende je Ausgangszustand.
    pub transitions: BTreeMap<String, Vec<String>>,
}

/// Fehler beim Laden der eingebetteten Lebenszyklus-Tabelle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LebenszyklusFehler {
    /// Die eingebettete Tabelle liess sich nicht parsen.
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
    /// Eingebettete Tabelle; wird einmalig geparst.
    ///
    /// # Errors
    ///
    /// Liefert [`LebenszyklusFehler::Parsen`], wenn das eingebettete
    /// `schemas/lifecycle.json` nicht geparst werden kann.
    pub fn eingebettet() -> Result<&'static Lebenszyklus, LebenszyklusFehler> {
        static TABELLE: OnceLock<Result<Lebenszyklus, LebenszyklusFehler>> = OnceLock::new();
        TABELLE
            .get_or_init(parsen)
            .as_ref()
            .map_err(LebenszyklusFehler::clone)
    }

    /// Prueft, ob der Uebergang von `von` nach `nach` erlaubt ist.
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

/// Abfrage "Uebergang erlaubt" fuer die eingebettete Tabelle.
///
/// # Errors
///
/// Liefert [`LebenszyklusFehler::Parsen`], wenn die eingebettete Tabelle nicht
/// geparst werden kann.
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
