//! Lauf-IDs: `run_` gefolgt von 32 Hex-Zeichen aus kryptografischem Betriebssystem-Zufall.

use std::fmt;

const PRAEFIX: &str = "run_";
const HEX_LAENGE: usize = 32;

/// Eine gueltige Lauf-ID. Das Format ist `run_[0-9a-f]{32}`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RunId(String);

/// Fehler beim Erzeugen oder Pruefen einer Lauf-ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunIdFehler {
    /// Die Zeichenkette entspricht nicht `run_[0-9a-f]{32}`.
    Format(String),
    /// Die Betriebssystem-Entropiequelle ist nicht verfuegbar.
    Entropie(String),
}

impl fmt::Display for RunIdFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunIdFehler::Format(text) => write!(f, "ungueltige Lauf-ID: {text}"),
            RunIdFehler::Entropie(text) => write!(f, "Entropiequelle: {text}"),
        }
    }
}

impl std::error::Error for RunIdFehler {}

impl RunId {
    /// Erzeugt eine neue Lauf-ID aus kryptografischem Betriebssystem-Zufall.
    ///
    /// # Errors
    ///
    /// Liefert [`RunIdFehler::Entropie`], wenn die Betriebssystem-Entropiequelle
    /// fehlschlaegt.
    pub fn neu() -> Result<Self, RunIdFehler> {
        let mut bytes = [0_u8; HEX_LAENGE / 2];
        getrandom::fill(&mut bytes).map_err(|fehler| RunIdFehler::Entropie(fehler.to_string()))?;
        let mut hex = String::with_capacity(HEX_LAENGE);
        for byte in bytes {
            hex.push_str(&format!("{byte:02x}"));
        }
        Ok(RunId(format!("{PRAEFIX}{hex}")))
    }

    /// Prueft das Format und uebernimmt die Zeichenkette.
    ///
    /// # Errors
    ///
    /// Liefert [`RunIdFehler::Format`], wenn `wert` nicht `run_[0-9a-f]{32}`
    /// entspricht.
    pub fn parse(wert: &str) -> Result<Self, RunIdFehler> {
        if ist_gueltig(wert) {
            Ok(RunId(wert.to_owned()))
        } else {
            Err(RunIdFehler::Format(wert.to_owned()))
        }
    }

    /// Liefert die Lauf-ID als Zeichenkette.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn ist_gueltig(wert: &str) -> bool {
    let Some(hex) = wert.strip_prefix(PRAEFIX) else {
        return false;
    };
    hex.len() == HEX_LAENGE
        && hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::{RunId, RunIdFehler};

    #[test]
    fn gueltige_id_wird_akzeptiert() {
        let id = RunId::parse("run_00000000000000000000000000000000").unwrap();
        assert_eq!(id.as_str(), "run_00000000000000000000000000000000");
    }

    #[test]
    fn falsches_format_wird_abgelehnt() {
        for text in [
            "x",
            "run_",
            "run_0000000000000000000000000000000",
            "run_000000000000000000000000000000000",
            "run_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "run_zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        ] {
            assert!(matches!(RunId::parse(text), Err(RunIdFehler::Format(_))));
        }
    }

    #[test]
    fn neue_id_ist_gueltig() {
        let id = RunId::neu().unwrap();
        assert!(RunId::parse(id.as_str()).is_ok());
    }
}
