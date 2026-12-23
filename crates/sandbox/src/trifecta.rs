//! Trifecta-Pruefung: hoechstens zwei der drei Risikofaktoren.

use std::fmt;

/// Fehler der Trifecta-Pruefung.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrifectaFehler {
    /// Alle drei Faktoren treffen zu.
    AlleDrei,
}

impl fmt::Display for TrifectaFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TrifectaFehler::AlleDrei => write!(f, "alle drei Trifecta-Faktoren treffen zu"),
        }
    }
}

impl std::error::Error for TrifectaFehler {}

/// Drei Risikofaktoren; hoechstens zwei duerfen zutreffen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trifecta {
    /// Die Daten sind privat.
    pub daten_privat: bool,
    /// Der Inhalt ist nicht vertrauenswuerdig.
    pub inhalt_unvertraut: bool,
    /// Es besteht ein Exfiltrationsweg.
    pub exfiltrationsweg: bool,
}

impl Trifecta {
    /// Zaehlt die zutreffenden Faktoren.
    #[must_use]
    pub fn anzahl(self) -> u8 {
        u8::from(self.daten_privat)
            + u8::from(self.inhalt_unvertraut)
            + u8::from(self.exfiltrationsweg)
    }

    /// Liefert `true`, wenn die Kombination erlaubt ist.
    #[must_use]
    pub fn erlaubt(self) -> bool {
        self.anzahl() < 3
    }

    /// Prueft die Kombination und liefert bei drei Faktoren einen Fehler.
    ///
    /// # Errors
    ///
    /// Liefert [`TrifectaFehler::AlleDrei`], wenn alle drei Risikofaktoren
    /// gleichzeitig gesetzt sind.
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
