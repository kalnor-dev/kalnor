//! Pruefung der Hash-Kette eines Laufs.

use std::fmt;

use serde_json::Value;

use crate::kanonisch::{GENESIS_HASH, hash_wert};
use crate::vertrag::pruefe_vertrag;

/// Fehler bei der Kettenpruefung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KettenFehler {
    /// Die Kette ist leer.
    Leer,
    /// `seq` passt nicht zur Position (Luecke oder Umordnung).
    Sequenz {
        /// Index in der Ereignisfolge.
        position: usize,
        /// Erwartete Sequenznummer.
        erwartet: u64,
        /// Tatsaechlich vorgefundene Sequenznummer.
        ist: u64,
    },
    /// Die `run_id` wechselt mitten in der Kette.
    RunIdWechsel {
        /// Index des ersten Ereignisses mit abweichender `run_id`.
        position: usize,
    },
    /// Das erste Ereignis traegt nicht den Genesis-Hash.
    FalschesGenesis {
        /// Index des geprueften Starteintrags (immer `0`).
        position: usize,
    },
    /// Der `prev_hash` passt nicht zum Vorgaenger (Aenderung).
    HashStimmtNicht {
        /// Index des Ereignisses mit nicht passendem `prev_hash`.
        position: usize,
    },
    /// Ein Element verletzt den Ereignis-Vertrag.
    Vertrag {
        /// Index des ungueltigen Ereignisses.
        position: usize,
        /// Fehlerbeschreibung der Vertragspruefung.
        text: String,
    },
    /// Die kanonische Form liess sich nicht erzeugen.
    Kanonisch(String),
}

impl fmt::Display for KettenFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KettenFehler::Leer => write!(f, "Kette ist leer"),
            KettenFehler::Sequenz {
                position,
                erwartet,
                ist,
            } => write!(f, "seq {position}: erwartet {erwartet}, ist {ist}"),
            KettenFehler::RunIdWechsel { position } => {
                write!(f, "run_id wechselt bei seq {position}")
            }
            KettenFehler::FalschesGenesis { position } => {
                write!(f, "seq {position}: prev_hash ist nicht der Genesis-Hash")
            }
            KettenFehler::HashStimmtNicht { position } => {
                write!(f, "seq {position}: prev_hash passt nicht zum Vorgaenger")
            }
            KettenFehler::Vertrag { position, text } => {
                write!(f, "seq {position} verletzt den Vertrag: {text}")
            }
            KettenFehler::Kanonisch(text) => write!(f, "kanonische Form: {text}"),
        }
    }
}

impl std::error::Error for KettenFehler {}

/// Prueft, ob die rohen Ereigniswerte eine gueltige Kette bilden.
///
/// Gehasht wird der gegen den Vertrag validierte Rohwert, nie eine
/// Neuserialisierung; so gehen unbekannte Felder nicht still verloren.
///
/// # Errors
///
/// Liefert [`KettenFehler::Leer`] bei leerer Eingabe, [`KettenFehler::Vertrag`]
/// bei Schema- oder Zusatzregelverstoessen, [`KettenFehler::Sequenz`] bei
/// Luecken oder Umordnungen, [`KettenFehler::RunIdWechsel`] bei wechselnder
/// `run_id`, [`KettenFehler::FalschesGenesis`] oder
/// [`KettenFehler::HashStimmtNicht`] bei gebrochener Hash-Verkettung sowie
/// [`KettenFehler::Kanonisch`], wenn ein Vorgaenger nicht kanonisiert werden
/// kann.
pub fn pruefe_kette(ereignisse: &[Value]) -> Result<(), KettenFehler> {
    if ereignisse.is_empty() {
        return Err(KettenFehler::Leer);
    }
    for (position, ereignis) in ereignisse.iter().enumerate() {
        if let Err(fehler) = pruefe_vertrag("event", ereignis) {
            return Err(KettenFehler::Vertrag {
                position,
                text: fehler.to_string(),
            });
        }
    }

    let erstes = &ereignisse[0];
    let erste_run_id = erstes.get("run_id").and_then(Value::as_str).unwrap_or("");
    let mut erwartet = 0_u64;
    for (position, ereignis) in ereignisse.iter().enumerate() {
        let seq = ereignis
            .get("seq")
            .and_then(Value::as_u64)
            .unwrap_or(u64::MAX);
        if seq != erwartet {
            return Err(KettenFehler::Sequenz {
                position,
                erwartet,
                ist: seq,
            });
        }
        let run_id = ereignis.get("run_id").and_then(Value::as_str).unwrap_or("");
        if run_id != erste_run_id {
            return Err(KettenFehler::RunIdWechsel { position });
        }
        erwartet = erwartet.saturating_add(1);
    }

    if erstes.get("prev_hash").and_then(Value::as_str) != Some(GENESIS_HASH) {
        return Err(KettenFehler::FalschesGenesis { position: 0 });
    }
    for position in 1..ereignisse.len() {
        let vorgaenger_hash = hash_wert(&ereignisse[position - 1])
            .map_err(|fehler| KettenFehler::Kanonisch(fehler.to_string()))?;
        let vor_hash = ereignisse[position]
            .get("prev_hash")
            .and_then(Value::as_str)
            .unwrap_or("");
        if vor_hash != vorgaenger_hash {
            return Err(KettenFehler::HashStimmtNicht { position });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{KettenFehler, pruefe_kette};
    use crate::kanonisch::{GENESIS_HASH, hash_wert};
    use serde_json::{Value, json};

    fn start_wert(seq: u64) -> Value {
        json!({
            "schema_version": 0,
            "run_id": "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "seq": seq,
            "ts": "2026-11-08T10:00:00.000Z",
            "type": "run_started",
            "actor_id": "runner",
            "payload": {"backend": "claude", "session_id": "s", "model": "m", "cwd": "/"},
            "prev_hash": GENESIS_HASH
        })
    }

    fn text_wert(seq: u64, vor_hash: &str) -> Value {
        json!({
            "schema_version": 0,
            "run_id": "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "seq": seq,
            "ts": "2026-11-08T10:00:00.000Z",
            "type": "assistant_text",
            "actor_id": "runner",
            "payload": {"text": "x"},
            "prev_hash": vor_hash
        })
    }

    fn gueltige_kette() -> Vec<Value> {
        let mut kette = vec![start_wert(0)];
        for seq in 1..3 {
            let vor_hash = hash_wert(&kette[seq as usize - 1]).unwrap();
            kette.push(text_wert(seq, &vor_hash));
        }
        kette
    }

    #[test]
    fn gueltige_kette_besteht() {
        assert_eq!(pruefe_kette(&gueltige_kette()), Ok(()));
    }

    #[test]
    fn leere_kette_schlaegt_fehl() {
        assert_eq!(pruefe_kette(&[]), Err(KettenFehler::Leer));
    }

    #[test]
    fn luecke_wird_erkannt() {
        let mut kette = gueltige_kette();
        kette.remove(1);
        assert!(matches!(
            pruefe_kette(&kette),
            Err(KettenFehler::Sequenz { .. })
        ));
    }

    #[test]
    fn umordnung_wird_erkannt() {
        let mut kette = gueltige_kette();
        kette.swap(1, 2);
        assert!(matches!(
            pruefe_kette(&kette),
            Err(KettenFehler::Sequenz { .. })
        ));
    }

    #[test]
    fn run_id_wechsel_wird_erkannt() {
        let mut kette = gueltige_kette();
        kette[1]["run_id"] = Value::String("run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned());
        assert!(matches!(
            pruefe_kette(&kette),
            Err(KettenFehler::RunIdWechsel { .. })
        ));
    }

    #[test]
    fn falsches_genesis_wird_erkannt() {
        let mut kette = gueltige_kette();
        kette[0]["prev_hash"] = Value::String("1".repeat(64));
        assert!(matches!(
            pruefe_kette(&kette),
            Err(KettenFehler::FalschesGenesis { .. })
        ));
    }

    #[test]
    fn aenderung_wird_erkannt() {
        let mut kette = gueltige_kette();
        kette[1]["payload"]["text"] = Value::String("gefaelscht".to_owned());
        assert!(matches!(
            pruefe_kette(&kette),
            Err(KettenFehler::HashStimmtNicht { .. })
        ));
    }

    #[test]
    fn extra_feld_mit_stale_hash_wird_erkannt() {
        let mut kette = gueltige_kette();
        kette[1]["payload"]["extra"] = Value::Number(1.into());
        assert!(matches!(
            pruefe_kette(&kette),
            Err(KettenFehler::Vertrag { position: 1, .. })
        ));
    }
}
