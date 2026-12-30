//! Validation of a run's hash chain.

use std::fmt;

use serde_json::Value;

use crate::kanonisch::{GENESIS_HASH, hash_wert};
use crate::vertrag::pruefe_vertrag;

/// Error during chain validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KettenFehler {
    /// The chain is empty.
    Leer,
    /// `seq` does not match its position (gap or reordering).
    Sequenz {
        /// Index in the event sequence.
        position: usize,
        /// Expected sequence number.
        erwartet: u64,
        /// Actual sequence number found.
        ist: u64,
    },
    /// `run_id` changes in the middle of the chain.
    RunIdWechsel {
        /// Index of the first event with a differing `run_id`.
        position: usize,
    },
    /// The first event does not carry the genesis hash.
    FalschesGenesis {
        /// Index of the checked starting entry (always `0`).
        position: usize,
    },
    /// `prev_hash` does not match its predecessor (tampering).
    HashStimmtNicht {
        /// Index of the event with a mismatched `prev_hash`.
        position: usize,
    },
    /// An entry violates the event contract.
    Vertrag {
        /// Index of the invalid event.
        position: usize,
        /// Error message from contract validation.
        text: String,
    },
    /// The canonical form could not be produced.
    Kanonisch(String),
}

impl fmt::Display for KettenFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KettenFehler::Leer => write!(f, "chain is empty"),
            KettenFehler::Sequenz {
                position,
                erwartet,
                ist,
            } => write!(f, "seq {position}: expected {erwartet}, got {ist}"),
            KettenFehler::RunIdWechsel { position } => {
                write!(f, "run_id changes at seq {position}")
            }
            KettenFehler::FalschesGenesis { position } => {
                write!(f, "seq {position}: prev_hash is not the genesis hash")
            }
            KettenFehler::HashStimmtNicht { position } => {
                write!(f, "seq {position}: prev_hash does not match predecessor")
            }
            KettenFehler::Vertrag { position, text } => {
                write!(f, "seq {position} violates the contract: {text}")
            }
            KettenFehler::Kanonisch(text) => write!(f, "canonical form: {text}"),
        }
    }
}

impl std::error::Error for KettenFehler {}

/// Checks whether the raw event values form a valid chain.
///
/// Hashing uses the raw value validated against the contract, never a
/// re-serialization, so unknown fields are not silently dropped.
///
/// # Errors
///
/// Returns [`KettenFehler::Leer`] for empty input, [`KettenFehler::Vertrag`]
/// for schema or semantic rule violations, [`KettenFehler::Sequenz`] for gaps
/// or reordering, [`KettenFehler::RunIdWechsel`] when `run_id` changes,
/// [`KettenFehler::FalschesGenesis`] or [`KettenFehler::HashStimmtNicht`] for
/// broken hash chaining, and [`KettenFehler::Kanonisch`] when a predecessor
/// cannot be canonicalized.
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
