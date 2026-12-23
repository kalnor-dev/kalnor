//! Kanonische Form und SHA-256 fuer Ereignisse und Werte.

use std::fmt;

use serde_json::Value;
use sha2::{Digest, Sha256};

/// 64 Nullen: `prev_hash` des ersten Ereignisses eines Laufs.
pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Fehler beim Erzeugen der kanonischen Form.
#[derive(Debug)]
pub enum KanonischFehler {
    /// JSON liess sich nicht serialisieren.
    Serialisierung(String),
}

impl fmt::Display for KanonischFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KanonischFehler::Serialisierung(text) => write!(f, "kanonische Form: {text}"),
        }
    }
}

impl std::error::Error for KanonischFehler {}

impl From<serde_json::Error> for KanonischFehler {
    fn from(fehler: serde_json::Error) -> Self {
        KanonischFehler::Serialisierung(fehler.to_string())
    }
}

/// Kanonische Form eines Werts: Schluessel sortiert, kompakt.
///
/// # Errors
///
/// Liefert [`KanonischFehler::Serialisierung`], wenn sich `wert` nicht als JSON
/// serialisieren laesst.
pub fn kanonisch(wert: &Value) -> Result<String, KanonischFehler> {
    Ok(serde_json::to_string(wert)?)
}

/// SHA-256 (hex) eines Werts in kanonischer Form.
///
/// # Errors
///
/// Liefert [`KanonischFehler::Serialisierung`], wenn sich `wert` nicht als JSON
/// serialisieren laesst.
pub fn hash_wert(wert: &Value) -> Result<String, KanonischFehler> {
    Ok(sha256_hex(kanonisch(wert)?.as_bytes()))
}

/// SHA-256 als Hex-Zeichenkette.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{hash_wert, kanonisch, sha256_hex};
    use serde_json::json;

    #[test]
    fn sha256_hex_leerer_eingabe() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn kanonisch_sortiert_schluessel() {
        assert_eq!(
            kanonisch(&json!({"b": 1, "a": 2})).unwrap(),
            "{\"a\":2,\"b\":1}"
        );
    }

    #[test]
    fn hash_ist_stabil() {
        assert_eq!(
            hash_wert(&json!({"a": 1})).unwrap(),
            "015abd7f5cc57a2dd94b7590f04ad8084273905ee33ec5cebeae62276a97f862"
        );
    }
}
