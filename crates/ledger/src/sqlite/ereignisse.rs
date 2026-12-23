//! Implementierung von `EventStore` fuer `SqliteLedger`.

use rusqlite::TransactionBehavior;

use kalnor_protocol::kanonisch::{hash_wert, kanonisch};
use kalnor_protocol::kette::pruefe_kette;
use kalnor_protocol::{Ereignis, NeuesEreignis, RunId};

use crate::EventStore;
use crate::fehler::EventStoreFehler;
use crate::typen::LaufKopf;

use super::SqliteLedger;
use super::helfer::{
    haenge_an_auf_verbindung, lese_kopf, lese_rohe_ereignisse, roh_passt, sperre_event,
};

impl EventStore for SqliteLedger {
    fn anhaengen(
        &self,
        run_id: &RunId,
        ereignis: &NeuesEreignis,
    ) -> Result<Ereignis, EventStoreFehler> {
        let mut verbindung = sperre_event(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut roh = None;
        let gespeichert = haenge_an_auf_verbindung(&tx, run_id, ereignis, &mut roh)?;
        tx.commit()?;
        #[cfg(not(windows))]
        if let Some((seq, payload, hash)) = roh {
            self.roh_ablegen(run_id, seq, &hash, &payload);
        }
        Ok(gespeichert)
    }

    /// Ereignisse mit Rohtext: wo die Schwaerzung etwas geaendert hat, steht
    /// die Roh-Payload aus der 0600-Kopie. Das ist die Sicht fuer alle
    /// funktionalen Leser (Plan, Review, Befehle, Codebloecke, Freigaben).
    /// Fehlt die Kopie, bleibt der geschwaerzte Text.
    fn ereignisse(&self, run_id: &RunId) -> Result<Vec<Ereignis>, EventStoreFehler> {
        let rohe = {
            let verbindung = sperre_event(&self.verbindung)?;
            lese_rohe_ereignisse(&verbindung, run_id)?
        };
        let roh = self.roh_lesen(run_id);
        if roh.is_empty() {
            return rohe
                .iter()
                .map(|text| serde_json::from_str(text).map_err(EventStoreFehler::from))
                .collect();
        }
        rohe.iter()
            .map(|text| {
                let wert: serde_json::Value = serde_json::from_str(text)?;
                let Some(seq) = wert.get("seq").and_then(serde_json::Value::as_u64) else {
                    return serde_json::from_value(wert).map_err(EventStoreFehler::from);
                };
                if let Some(kandidaten) = roh.get(&seq) {
                    // Die erste Zeile, die zur Ablage passt, gilt; Rest wird verworfen.
                    for (hash, payload) in kandidaten {
                        if roh_passt(&wert, hash, payload) {
                            let mut mit_roh = wert.clone();
                            mit_roh["payload"] = payload.clone();
                            // Typfremde Roh-Payloads fuehren nie zu einem Lesefehler.
                            if let Ok(ereignis) = serde_json::from_value(mit_roh) {
                                return Ok(ereignis);
                            }
                        }
                    }
                    eprintln!(
                        "Warnung: Roh-Kopie {run_id} Ereignis {seq} passt nicht zur Ablage; verworfen",
                        run_id = run_id.as_str()
                    );
                }
                serde_json::from_value(wert).map_err(EventStoreFehler::from)
            })
            .collect()
    }

    fn kopf(&self, run_id: &RunId) -> Result<Option<LaufKopf>, EventStoreFehler> {
        let verbindung = sperre_event(&self.verbindung)?;
        lese_kopf(&verbindung, run_id)
    }

    fn lauf_ids(&self) -> Result<Vec<RunId>, EventStoreFehler> {
        let rohe = {
            let verbindung = sperre_event(&self.verbindung)?;
            let mut anfrage = verbindung.prepare(
                "SELECT run_id FROM kopf UNION SELECT run_id FROM ereignis ORDER BY run_id",
            )?;
            let zeilen = anfrage.query_map([], |zeile| zeile.get::<_, String>(0))?;
            zeilen.collect::<Result<Vec<_>, _>>()?
        };
        rohe.iter()
            .map(|text| {
                RunId::parse(text).map_err(|_| {
                    EventStoreFehler::Intern(format!("ungueltige Lauf-ID in der Datenbank: {text}"))
                })
            })
            .collect()
    }

    fn pruefe_lauf(&self, run_id: &RunId) -> Result<(), EventStoreFehler> {
        let (kopf, rohe) = {
            let mut verbindung = sperre_event(&self.verbindung)?;
            let tx = verbindung.transaction_with_behavior(TransactionBehavior::Deferred)?;
            (lese_kopf(&tx, run_id)?, lese_rohe_ereignisse(&tx, run_id)?)
        };
        let kopf = match kopf {
            Some(kopf) => kopf,
            None if rohe.is_empty() => {
                return Err(EventStoreFehler::LaufFehlt {
                    run_id: run_id.as_str().to_owned(),
                });
            }
            None => {
                return Err(EventStoreFehler::KopfFehlt {
                    run_id: run_id.as_str().to_owned(),
                });
            }
        };

        let mut werte = Vec::with_capacity(rohe.len());
        for (index, text) in rohe.iter().enumerate() {
            let wert: serde_json::Value = serde_json::from_str(text)?;
            let erwarteter_text = kanonisch(&wert)
                .map_err(|fehler| EventStoreFehler::Serialisierung(fehler.to_string()))?;
            if erwarteter_text != *text {
                let seq = wert
                    .get("seq")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(index as u64);
                return Err(EventStoreFehler::NichtKanonisch {
                    seq,
                    erwartet: erwarteter_text,
                    ist: text.clone(),
                });
            }
            let ist_run_id = wert
                .get("run_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if ist_run_id != run_id.as_str() {
                return Err(EventStoreFehler::FremdeRunId {
                    erwartet: run_id.as_str().to_owned(),
                    ist: ist_run_id.to_owned(),
                });
            }
            werte.push(wert);
        }

        let ist = werte.len() as u64;
        if ist != kopf.anzahl {
            return Err(EventStoreFehler::Abschneiden {
                erwartet: kopf.anzahl,
                ist,
            });
        }
        let letztes = werte
            .last()
            .ok_or_else(|| EventStoreFehler::Intern("Kette leer".to_owned()))?;
        let letzte_seq = letztes
            .get("seq")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(u64::MAX);
        if letzte_seq != kopf.letzte_seq {
            return Err(EventStoreFehler::Abschneiden {
                erwartet: kopf.letzte_seq,
                ist: letzte_seq,
            });
        }
        pruefe_kette(&werte).map_err(EventStoreFehler::Kette)?;
        let letzter_hash = hash_wert(letztes)
            .map_err(|fehler| EventStoreFehler::Serialisierung(fehler.to_string()))?;
        if letzter_hash != kopf.head_hash {
            return Err(EventStoreFehler::KopfHashStimmtNicht {
                erwartet: kopf.head_hash,
                ist: letzter_hash,
            });
        }
        Ok(())
    }
}
