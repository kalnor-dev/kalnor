//! Laden der Vertraulichkeits-Konfiguration.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::klasse::Vertraulichkeitsklasse;

/// Fehler beim Laden der Konfiguration.
#[derive(Debug)]
pub enum KonfigurationsFehler {
    /// Die Datei liess sich nicht lesen.
    Io(std::io::Error),
    /// Der Text liess sich nicht parsen.
    Json(String),
}

impl fmt::Display for KonfigurationsFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KonfigurationsFehler::Io(fehler) => write!(f, "Konfiguration lesen: {fehler}"),
            KonfigurationsFehler::Json(text) => write!(f, "Konfiguration parsen: {text}"),
        }
    }
}

impl std::error::Error for KonfigurationsFehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            KonfigurationsFehler::Io(fehler) => Some(fehler),
            KonfigurationsFehler::Json(_) => None,
        }
    }
}

impl From<std::io::Error> for KonfigurationsFehler {
    fn from(fehler: std::io::Error) -> Self {
        KonfigurationsFehler::Io(fehler)
    }
}

/// Vertraulichkeits-Konfiguration im Format von `config/confidentiality.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Konfiguration {
    /// Optionale Standardklasse, wenn kein Projekt- oder Auftragseintrag greift.
    #[serde(
        default,
        rename = "default_class",
        with = "option_klasse",
        skip_serializing_if = "Option::is_none"
    )]
    pub standard_klasse: Option<Vertraulichkeitsklasse>,
    /// Vertraulichkeitsklassen je Projektname oder `<parent>/<name>`.
    #[serde(default, rename = "projects", with = "klassen")]
    pub projekte: BTreeMap<String, Vertraulichkeitsklasse>,
    /// Vertraulichkeitsklassen je Auftragsname.
    #[serde(default, rename = "tasks", with = "klassen")]
    pub auftraege: BTreeMap<String, Vertraulichkeitsklasse>,
}

fn klasse_zu_str(klasse: Vertraulichkeitsklasse) -> &'static str {
    match klasse {
        Vertraulichkeitsklasse::LocalOnly => "local",
        Vertraulichkeitsklasse::AboCli => "subscription",
        Vertraulichkeitsklasse::ApiExtern => "external",
    }
}

fn klasse_aus_str<E: serde::de::Error>(wert: &str) -> Result<Vertraulichkeitsklasse, E> {
    match wert {
        "local" => Ok(Vertraulichkeitsklasse::LocalOnly),
        "subscription" => Ok(Vertraulichkeitsklasse::AboCli),
        "external" => Ok(Vertraulichkeitsklasse::ApiExtern),
        _ => Err(E::custom(format!(
            "unbekannte Vertraulichkeitsklasse: {wert}"
        ))),
    }
}

mod option_klasse {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        wert: &Option<Vertraulichkeitsklasse>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match wert {
            Some(klasse) => serializer.serialize_some(klasse_zu_str(*klasse)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Vertraulichkeitsklasse>, D::Error> {
        let roh = Option::<String>::deserialize(deserializer)?;
        match roh {
            Some(wert) => klasse_aus_str(&wert).map(Some),
            None => Ok(None),
        }
    }
}

mod klassen {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        werte: &BTreeMap<String, Vertraulichkeitsklasse>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let werte: BTreeMap<_, _> = werte
            .iter()
            .map(|(key, klasse)| (key, klasse_zu_str(*klasse)))
            .collect();
        werte.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<String, Vertraulichkeitsklasse>, D::Error> {
        BTreeMap::<String, String>::deserialize(deserializer)?
            .into_iter()
            .map(|(key, wert)| Ok((key, klasse_aus_str(&wert)?)))
            .collect()
    }
}

impl Konfiguration {
    /// Parst die Konfiguration aus JSON-Text.
    ///
    /// # Errors
    ///
    /// Liefert [`KonfigurationsFehler::Json`], wenn `text` kein gueltiges JSON
    /// im erwarteten Format ist.
    pub fn laden(text: &str) -> Result<Self, KonfigurationsFehler> {
        serde_json::from_str(text).map_err(|fehler| KonfigurationsFehler::Json(fehler.to_string()))
    }

    /// Laedt die Konfiguration aus einer Datei.
    ///
    /// # Errors
    ///
    /// Liefert [`KonfigurationsFehler::Io`], wenn `pfad` nicht gelesen werden
    /// kann, oder [`KonfigurationsFehler::Json`] bei ungueltigem Inhalt.
    pub fn datei(pfad: &Path) -> Result<Self, KonfigurationsFehler> {
        let text = fs::read_to_string(pfad)?;
        Self::laden(&text)
    }

    /// Klasse eines Projekts, falls gesetzt.
    #[must_use]
    pub fn klasse_fuer_projekt(&self, projekt: &str) -> Option<Vertraulichkeitsklasse> {
        self.projekte.get(projekt).copied()
    }

    /// Klasse eines Auftrags, falls gesetzt.
    #[must_use]
    pub fn klasse_fuer_auftrag(&self, auftrag: &str) -> Option<Vertraulichkeitsklasse> {
        self.auftraege.get(auftrag).copied()
    }

    /// Bestimmt die spezifischste Projekt- oder Auftragsklasse fuer einen Pfad
    /// (inklusive `<parent>/<name>` und uebergeordneter Projektordner) samt Quellenhinweis.
    #[must_use]
    pub fn klasse_fuer_pfad(&self, cwd: &Path) -> Option<(Vertraulichkeitsklasse, String)> {
        if let Some(name) = cwd.file_name().and_then(|w| w.to_str())
            && let Some(klasse) = self.klasse_fuer_auftrag(name)
        {
            return Some((klasse, format!("tasks.{name}")));
        }
        for ordner in cwd.ancestors() {
            let Some(name) = ordner.file_name().and_then(|w| w.to_str()) else {
                continue;
            };
            if let Some(eltern) = ordner
                .parent()
                .and_then(Path::file_name)
                .and_then(|w| w.to_str())
            {
                let schluessel = format!("{eltern}/{name}");
                if let Some(klasse) = self.klasse_fuer_projekt(&schluessel) {
                    return Some((klasse, format!("projects.{schluessel}")));
                }
            }
            if let Some(klasse) = self.klasse_fuer_projekt(name) {
                return Some((klasse, format!("projects.{name}")));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::Konfiguration;
    use crate::klasse::Vertraulichkeitsklasse;

    const BEISPIEL: &str = include_str!("../../../config/confidentiality.json");

    #[test]
    fn beispiel_laesst_sich_laden() {
        let konfiguration = Konfiguration::laden(BEISPIEL).unwrap();
        assert_eq!(konfiguration.standard_klasse, None);
        assert_eq!(
            konfiguration.klasse_fuer_projekt("beispiel-privat"),
            Some(Vertraulichkeitsklasse::LocalOnly)
        );
        assert_eq!(
            konfiguration.klasse_fuer_auftrag("beispiel-auftrag-1"),
            Some(Vertraulichkeitsklasse::LocalOnly)
        );
    }

    #[test]
    fn default_class_und_pfad_aufloesung() {
        let json = r#"{
            "default_class": "subscription",
            "projects": {
                "kalnor": "external",
                "example-user/wissen-repo": "subscription",
                "geheim-tresor": "local"
            }
        }"#;
        let konf = Konfiguration::laden(json).unwrap();
        assert_eq!(konf.standard_klasse, Some(Vertraulichkeitsklasse::AboCli));
        assert_eq!(
            konf.klasse_fuer_pfad(Path::new("/home/user/dev/example-user/kalnor")),
            Some((
                Vertraulichkeitsklasse::ApiExtern,
                "projects.kalnor".to_owned()
            ))
        );
        assert_eq!(
            konf.klasse_fuer_pfad(Path::new(
                "/home/user/dev/example-user/wissen-repo/private/projekte"
            )),
            Some((
                Vertraulichkeitsklasse::AboCli,
                "projects.example-user/wissen-repo".to_owned()
            ))
        );
        assert_eq!(
            konf.klasse_fuer_pfad(Path::new("/tmp/geheim-tresor/unterordner")),
            Some((
                Vertraulichkeitsklasse::LocalOnly,
                "projects.geheim-tresor".to_owned()
            ))
        );
    }

    #[test]
    fn unbekannter_schluessel_ist_leer() {
        let konfiguration = Konfiguration::laden(BEISPIEL).unwrap();
        assert_eq!(konfiguration.klasse_fuer_projekt("fehlt"), None);
        assert_eq!(
            konfiguration.klasse_fuer_pfad(Path::new("/tmp/fehlt")),
            None
        );
    }

    #[test]
    fn kaputter_text_schlaegt_fehl() {
        assert!(Konfiguration::laden("{").is_err());
        assert!(Konfiguration::laden(r#"{"default_class":"unbekannt"}"#).is_err());
    }
}
