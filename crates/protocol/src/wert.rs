//! `Wert<T>` haelt entweder einen bekannten Wert oder das Literal `"unknown"`.
//! Unbekannt bleibt unbekannt: nie `0`, nie `null`.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Ein gemeldeter Wert oder `"unknown"`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Wert<T> {
    /// Der Backend hat den Wert gemeldet.
    Bekannt(T),
    /// Der Backend hat keinen Wert gemeldet.
    Unbekannt,
}

impl<T> Wert<T> {
    /// Liefert `true`, wenn der Wert bekannt ist.
    #[must_use]
    pub fn ist_bekannt(&self) -> bool {
        matches!(self, Wert::Bekannt(_))
    }

    /// Liefert den inneren Wert als Referenz, falls bekannt.
    #[must_use]
    pub fn bekannt(&self) -> Option<&T> {
        match self {
            Wert::Bekannt(wert) => Some(wert),
            Wert::Unbekannt => None,
        }
    }
}

impl<T: Serialize> Serialize for Wert<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Wert::Bekannt(wert) => wert.serialize(serializer),
            Wert::Unbekannt => serializer.serialize_str("unknown"),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Wert<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wert = serde_json::Value::deserialize(deserializer)?;
        match wert {
            serde_json::Value::String(text) if text == "unknown" => Ok(Wert::Unbekannt),
            anderer => T::deserialize(anderer)
                .map(Wert::Bekannt)
                .map_err(serde::de::Error::custom),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Wert;

    #[test]
    fn bekannt_serialisiert_als_wert() {
        assert_eq!(serde_json::to_string(&Wert::Bekannt(5_u64)).unwrap(), "5");
    }

    #[test]
    fn unbekannt_serialisiert_als_literal() {
        assert_eq!(
            serde_json::to_string(&Wert::<u64>::Unbekannt).unwrap(),
            "\"unknown\""
        );
    }

    #[test]
    fn unbekannt_wird_aus_literal_gelesen() {
        let wert: Wert<u64> = serde_json::from_str("\"unknown\"").unwrap();
        assert_eq!(wert, Wert::Unbekannt);
    }

    #[test]
    fn bekannt_wird_aus_zahl_gelesen() {
        let wert: Wert<u64> = serde_json::from_str("42").unwrap();
        assert_eq!(wert, Wert::Bekannt(42));
    }

    #[test]
    fn text_unbekannt_gewinnt_gegen_string() {
        let wert: Wert<String> = serde_json::from_str("\"unknown\"").unwrap();
        assert_eq!(wert, Wert::Unbekannt);
        let wert: Wert<String> = serde_json::from_str("\"claude\"").unwrap();
        assert_eq!(wert, Wert::Bekannt("claude".to_owned()));
    }

    #[test]
    fn null_ist_kein_gueltiger_wert() {
        assert!(serde_json::from_str::<Wert<u64>>("null").is_err());
    }
}
