//! Einheitlicher Fehlertyp (Text fuer das Modell, nie Geheimnisse).

use std::fmt;

/// Einheitlicher Fehlertyp (Text fuer das Modell, nie Geheimnisse).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fehler(pub String);

impl fmt::Display for Fehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Fehler {}

/// Kurzform: `fehler("text")`.
pub fn fehler(text: impl Into<String>) -> Fehler {
    Fehler(text.into())
}

/// Ergebnis-Alias mit [`Fehler`] als Fehlertyp.
pub type Ergebnis<T> = Result<T, Fehler>;
