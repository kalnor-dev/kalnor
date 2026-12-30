//! `Wert<T>` holds either a known value or the literal `"unknown"`.
//! Unknown stays unknown: never `0`, never `null`.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A reported value or `"unknown"`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Wert<T> {
    /// The backend reported the value.
    Bekannt(T),
    /// The backend did not report a value.
    Unbekannt,
}

impl<T> Wert<T> {
    /// Returns `true` if the value is known.
    #[must_use]
    pub fn ist_bekannt(&self) -> bool {
        matches!(self, Wert::Bekannt(_))
    }

    /// Returns a reference to the inner value if known.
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
