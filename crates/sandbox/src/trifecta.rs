//! Trifecta check: at most two of the three risk factors may apply.

use std::fmt;

/// Error from the Trifecta check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrifectaFehler {
    /// All three factors apply.
    AlleDrei,
}

impl fmt::Display for TrifectaFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TrifectaFehler::AlleDrei => write!(f, "all three Trifecta factors apply"),
        }
    }
}

impl std::error::Error for TrifectaFehler {}

/// Three risk factors; at most two may apply simultaneously.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trifecta {
    /// The data is private.
    pub daten_privat: bool,
    /// The content is untrusted.
    pub inhalt_unvertraut: bool,
    /// An exfiltration path exists.
    pub exfiltrationsweg: bool,
}

impl Trifecta {
    /// Counts how many risk factors apply.
    #[must_use]
    pub fn anzahl(self) -> u8 {
        u8::from(self.daten_privat)
            + u8::from(self.inhalt_unvertraut)
            + u8::from(self.exfiltrationsweg)
    }

    /// Returns `true` if the combination is permitted.
    #[must_use]
    pub fn erlaubt(self) -> bool {
        self.anzahl() < 3
    }

    /// Checks the combination and returns an error when all three factors apply.
    ///
    /// # Errors
    ///
    /// Returns [`TrifectaFehler::AlleDrei`] when all three risk factors are set
    /// simultaneously.
    pub fn pruefe(self) -> Result<(), TrifectaFehler> {
        if self.erlaubt() {
            Ok(())
        } else {
            Err(TrifectaFehler::AlleDrei)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Trifecta, TrifectaFehler};

    #[test]
    fn zwei_faktoren_sind_erlaubt() {
        let trifecta = Trifecta {
            daten_privat: true,
            inhalt_unvertraut: true,
            exfiltrationsweg: false,
        };
        assert_eq!(trifecta.anzahl(), 2);
        assert_eq!(trifecta.pruefe(), Ok(()));
    }

    #[test]
    fn drei_faktoren_schlagen_fehl() {
        let trifecta = Trifecta {
            daten_privat: true,
            inhalt_unvertraut: true,
            exfiltrationsweg: true,
        };
        assert_eq!(trifecta.pruefe(), Err(TrifectaFehler::AlleDrei));
    }

    #[test]
    fn kein_faktor_ist_erlaubt() {
        let trifecta = Trifecta {
            daten_privat: false,
            inhalt_unvertraut: false,
            exfiltrationsweg: false,
        };
        assert_eq!(trifecta.pruefe(), Ok(()));
    }
}
