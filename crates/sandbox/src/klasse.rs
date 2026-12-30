//! Confidentiality classes with ordering and the "backend may process class" check.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::trifecta::{Trifecta, TrifectaFehler};

/// Confidentiality class; the derived ordering represents the strength of the
/// restriction (`api-extern < abo-cli < local-only`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Vertraulichkeitsklasse {
    /// Data may be sent to arbitrary external APIs.
    ApiExtern,
    /// Data may be sent to the subscribed CLI/API.
    AboCli,
    /// Data stays on this machine.
    LocalOnly,
}

impl Vertraulichkeitsklasse {
    /// Checks whether a backend of this class is allowed to process the given data class.
    #[must_use]
    pub fn darf_klasse(self, daten: Self) -> bool {
        self >= daten
    }
}

/// Declaration of a task; the trifecta factors are derived from this.
///
/// The class comes from project or task configuration. If missing,
/// `abo-cli` applies as the overall default and the result reports
/// `nachfragen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Auftragsdeklaration {
    /// Explicit confidentiality class; if omitted, `AboCli` applies with confirmation required.
    pub klasse: Option<Vertraulichkeitsklasse>,
    /// True if the task processes private or sensitive data.
    pub daten_privat: bool,
    /// True if all processed content is trusted.
    pub inhalt_vertrauenswuerdig: bool,
    /// True if a technical exfiltration path exists.
    pub exfiltrationsweg: bool,
}

/// Outcome of the eligibility check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entscheidung {
    /// Backend and data class match with no further confirmation required.
    Erlaubt,
    /// No explicit data class set; user confirmation required before execution.
    Nachfragen,
}

/// Error returned by the eligibility check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZulaessigkeitsFehler {
    /// The backend class is lower than the required data class.
    BackendNichtStrengGenug {
        /// Class of the selected backend.
        backend: Vertraulichkeitsklasse,
        /// Required data class of the task.
        daten: Vertraulichkeitsklasse,
    },
    /// All three trifecta risk factors apply simultaneously.
    Trifecta(TrifectaFehler),
}

impl fmt::Display for ZulaessigkeitsFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ZulaessigkeitsFehler::BackendNichtStrengGenug { backend, daten } => write!(
                f,
                "backend class {backend:?} is not strict enough for data class {daten:?}"
            ),
            ZulaessigkeitsFehler::Trifecta(fehler) => fehler.fmt(f),
        }
    }
}

impl std::error::Error for ZulaessigkeitsFehler {}

/// Checks whether a backend is permitted for a task declaration.
///
/// The class comparison uses the declared class (falling back to `abo-cli`);
/// afterwards the trifecta rule is evaluated.
///
/// # Errors
///
/// Returns [`ZulaessigkeitsFehler::BackendNichtStrengGenug`] if the
/// backend class is weaker than the data class, or
/// [`ZulaessigkeitsFehler::Trifecta`] if all three risk factors apply.
pub fn backend_zulaessig(
    backend_klasse: Vertraulichkeitsklasse,
    auftrag: &Auftragsdeklaration,
) -> Result<Entscheidung, ZulaessigkeitsFehler> {
    let datenklasse = auftrag.klasse.unwrap_or(Vertraulichkeitsklasse::AboCli);
    let nachfragen = auftrag.klasse.is_none();
    if !backend_klasse.darf_klasse(datenklasse) {
        return Err(ZulaessigkeitsFehler::BackendNichtStrengGenug {
            backend: backend_klasse,
            daten: datenklasse,
        });
    }
    let trifecta = Trifecta {
        daten_privat: auftrag.daten_privat,
        inhalt_unvertraut: !auftrag.inhalt_vertrauenswuerdig,
        exfiltrationsweg: auftrag.exfiltrationsweg,
    };
    trifecta.pruefe().map_err(ZulaessigkeitsFehler::Trifecta)?;
    Ok(if nachfragen {
        Entscheidung::Nachfragen
    } else {
        Entscheidung::Erlaubt
    })
}

#[cfg(test)]
mod tests {
    use super::{Auftragsdeklaration, Entscheidung, Vertraulichkeitsklasse, backend_zulaessig};
    use crate::trifecta::TrifectaFehler;

    #[test]
    fn ordnung_ist_strenger_nach_oben() {
        assert!(
            Vertraulichkeitsklasse::LocalOnly > Vertraulichkeitsklasse::AboCli
                && Vertraulichkeitsklasse::AboCli > Vertraulichkeitsklasse::ApiExtern
        );
    }

    #[test]
    fn lokales_backend_darf_alles() {
        assert!(Vertraulichkeitsklasse::LocalOnly.darf_klasse(Vertraulichkeitsklasse::ApiExtern));
        assert!(Vertraulichkeitsklasse::LocalOnly.darf_klasse(Vertraulichkeitsklasse::LocalOnly));
    }

    #[test]
    fn externes_backend_darf_keine_privaten_daten() {
        assert!(!Vertraulichkeitsklasse::ApiExtern.darf_klasse(Vertraulichkeitsklasse::LocalOnly));
        assert!(Vertraulichkeitsklasse::ApiExtern.darf_klasse(Vertraulichkeitsklasse::ApiExtern));
    }

    #[test]
    fn serialisierung_ist_kebab_case() {
        assert_eq!(
            serde_json::to_string(&Vertraulichkeitsklasse::LocalOnly).unwrap(),
            "\"local-only\""
        );
    }

    #[test]
    fn fehlende_klasse_nutzt_abo_cli_und_meldet_nachfragen() {
        let auftrag = Auftragsdeklaration {
            klasse: None,
            daten_privat: true,
            inhalt_vertrauenswuerdig: true,
            exfiltrationsweg: false,
        };
        assert_eq!(
            backend_zulaessig(Vertraulichkeitsklasse::AboCli, &auftrag),
            Ok(Entscheidung::Nachfragen)
        );
    }

    #[test]
    fn backend_zu_schwach_schlaegt_fehl() {
        let auftrag = Auftragsdeklaration {
            klasse: Some(Vertraulichkeitsklasse::LocalOnly),
            daten_privat: true,
            inhalt_vertrauenswuerdig: true,
            exfiltrationsweg: false,
        };
        assert_eq!(
            backend_zulaessig(Vertraulichkeitsklasse::ApiExtern, &auftrag),
            Err(super::ZulaessigkeitsFehler::BackendNichtStrengGenug {
                backend: Vertraulichkeitsklasse::ApiExtern,
                daten: Vertraulichkeitsklasse::LocalOnly,
            })
        );
    }

    #[test]
    fn trifecta_mit_drei_faktoren_schlaegt_fehl() {
        let auftrag = Auftragsdeklaration {
            klasse: Some(Vertraulichkeitsklasse::AboCli),
            daten_privat: true,
            inhalt_vertrauenswuerdig: false,
            exfiltrationsweg: true,
        };
        assert_eq!(
            backend_zulaessig(Vertraulichkeitsklasse::LocalOnly, &auftrag),
            Err(super::ZulaessigkeitsFehler::Trifecta(
                TrifectaFehler::AlleDrei
            ))
        );
    }
}
