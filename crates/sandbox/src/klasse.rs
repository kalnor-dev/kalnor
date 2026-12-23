//! Vertraulichkeitsklassen mit Ordnung und der Pruefung "Backend darf Klasse".

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::trifecta::{Trifecta, TrifectaFehler};

/// Vertraulichkeitsklasse; die Ableitungs-Reihenfolge ist die Staerke der
/// Einschraenkung (api-extern < abo-cli < local-only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Vertraulichkeitsklasse {
    /// Daten duerfen zu beliebigen externen APIs.
    ApiExtern,
    /// Daten duerfen zur abonnierten CLI/API.
    AboCli,
    /// Daten bleiben auf diesem Rechner.
    LocalOnly,
}

impl Vertraulichkeitsklasse {
    /// Prueft, ob ein Backend dieser Klasse die Datenklasse verarbeiten darf.
    #[must_use]
    pub fn darf_klasse(self, daten: Self) -> bool {
        self >= daten
    }
}

/// Deklaration eines Auftrags; daraus stammen die Trifecta-Faktoren.
///
/// Die Klasse kommt aus der Projekt-/Auftragskonfiguration. Fehlt sie,
/// gilt `abo-cli` als Gesamtplan-Vorgabe und das Ergebnis meldet
/// `nachfragen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Auftragsdeklaration {
    /// Explizite Vertraulichkeitsklasse; fehlt sie, gilt `AboCli` mit Rueckfrage.
    pub klasse: Option<Vertraulichkeitsklasse>,
    /// True, wenn der Auftrag private oder schuetzenswerte Daten verarbeitet.
    pub daten_privat: bool,
    /// True, wenn alle verarbeiteten Inhalte vertrauenswuerdig sind.
    pub inhalt_vertrauenswuerdig: bool,
    /// True, wenn ein technischer Exfiltrationsweg besteht.
    pub exfiltrationsweg: bool,
}

/// Ergebnis der Zulaessigkeitspruefung.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entscheidung {
    /// Backend und Datenklasse passen ohne weitere Rueckfrage zusammen.
    Erlaubt,
    /// Keine explizite Datenklasse gesetzt; Rueckfrage vor Ausfuehrung noetig.
    Nachfragen,
}

/// Fehler der Zulaessigkeitspruefung.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZulaessigkeitsFehler {
    /// Die Klasse des Backends ist niedriger als die geforderte Datenklasse.
    BackendNichtStrengGenug {
        /// Klasse des gewaehlten Backends.
        backend: Vertraulichkeitsklasse,
        /// Geforderte Datenklasse des Auftrags.
        daten: Vertraulichkeitsklasse,
    },
    /// Alle drei Trifecta-Risikofaktoren treffen gleichzeitig zu.
    Trifecta(TrifectaFehler),
}

impl fmt::Display for ZulaessigkeitsFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ZulaessigkeitsFehler::BackendNichtStrengGenug { backend, daten } => write!(
                f,
                "Backendklasse {backend:?} ist nicht streng genug fuer Datenklasse {daten:?}"
            ),
            ZulaessigkeitsFehler::Trifecta(fehler) => fehler.fmt(f),
        }
    }
}

impl std::error::Error for ZulaessigkeitsFehler {}

/// Prueft, ob ein Backend fuer eine Auftragsdeklaration zulaessig ist.
///
/// Der Klassenvergleich nutzt die deklarierte Klasse (Fallback `abo-cli`);
/// anschliessend wird die Trifecta-Regel geprueft.
///
/// # Errors
///
/// Liefert [`ZulaessigkeitsFehler::BackendNichtStrengGenug`], wenn die
/// Backendklasse schwaecher als die Datenklasse ist, oder
/// [`ZulaessigkeitsFehler::Trifecta`], wenn alle drei Risikofaktoren zutreffen.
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
