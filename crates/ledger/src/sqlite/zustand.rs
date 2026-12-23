//! Implementierungen von `StateStore` und `LaufSpeicher` fuer `SqliteLedger`.

use rusqlite::{TransactionBehavior, params};

use kalnor_protocol::lebenszyklus::{Lebenszyklus, uebergang_erlaubt};
use kalnor_protocol::{NeuesEreignis, RunId};

use crate::fehler::{LaufFehler, ZustandsFehler};
use crate::typen::{LaufErgebnis, LaufZustand, Lease, Uebergang};
use crate::{LaufSpeicher, StateStore};

use super::SqliteLedger;
use super::helfer::{
    haenge_an_auf_verbindung, ist_terminal, jetzt_ms, lease_bis, lese_lauf, pruefe_cas,
    sperre_zustand, zeile_zu_laufzustand, zustand_i64_zu_u64, zustand_u64_zu_i64,
};

impl StateStore for SqliteLedger {
    fn anlegen(&self, run_id: &RunId) -> Result<(), ZustandsFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if lese_lauf(&tx, run_id)?.is_some() {
            return Err(ZustandsFehler::Existiert {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let initial = Lebenszyklus::eingebettet()
            .map_err(|fehler| ZustandsFehler::Lebenszyklus(fehler.to_string()))?
            .initial
            .clone();
        tx.execute(
            "INSERT INTO lauf (run_id, zustand, revision, epoche, lease_owner, lease_bis_ms)
             VALUES (?1, ?2, 0, 0, NULL, 0)",
            params![run_id.as_str(), initial],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn zustand(&self, run_id: &RunId) -> Result<LaufZustand, ZustandsFehler> {
        let verbindung = sperre_zustand(&self.verbindung)?;
        let zeile = lese_lauf(&verbindung, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
            run_id: run_id.as_str().to_owned(),
        })?;
        zeile_zu_laufzustand(run_id, &zeile)
    }

    fn lease_nehmen(
        &self,
        run_id: &RunId,
        owner: &str,
        lease_ms: u64,
    ) -> Result<Lease, ZustandsFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let zeile = lese_lauf(&tx, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
            run_id: run_id.as_str().to_owned(),
        })?;
        if ist_terminal(&zeile.zustand)? {
            return Err(ZustandsFehler::Beendet {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let jetzt = jetzt_ms();
        if zeile.lease_owner.is_some() && zeile.lease_bis_ms >= jetzt {
            return Err(ZustandsFehler::LeaseBelegt {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let neue_epoche = zustand_i64_zu_u64(zeile.epoche)?
            .checked_add(1)
            .ok_or_else(|| ZustandsFehler::Intern("Epoche ueberlaeuft".to_owned()))?;
        let bis_ms = lease_bis(jetzt, lease_ms);
        tx.execute(
            "UPDATE lauf SET lease_owner = ?1, lease_bis_ms = ?2, epoche = ?3 WHERE run_id = ?4",
            params![
                owner,
                bis_ms,
                zustand_u64_zu_i64(neue_epoche)?,
                run_id.as_str()
            ],
        )?;
        tx.commit()?;
        Ok(Lease {
            owner: owner.to_owned(),
            epoche: neue_epoche,
            bis_ms,
        })
    }

    fn lease_erneuern(
        &self,
        run_id: &RunId,
        owner: &str,
        epoche: u64,
        lease_ms: u64,
    ) -> Result<Lease, ZustandsFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let zeile = lese_lauf(&tx, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
            run_id: run_id.as_str().to_owned(),
        })?;
        if ist_terminal(&zeile.zustand)? {
            return Err(ZustandsFehler::Beendet {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let aktuelle_epoche = zustand_i64_zu_u64(zeile.epoche)?;
        if aktuelle_epoche != epoche {
            return Err(ZustandsFehler::VeralteteEpoche {
                erwartet: epoche,
                ist: aktuelle_epoche,
            });
        }
        let jetzt = jetzt_ms();
        if zeile.lease_owner.as_deref() != Some(owner) || zeile.lease_bis_ms < jetzt {
            return Err(ZustandsFehler::LeaseBelegt {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let bis_ms = lease_bis(jetzt, lease_ms);
        tx.execute(
            "UPDATE lauf SET lease_bis_ms = ?1 WHERE run_id = ?2",
            params![bis_ms, run_id.as_str()],
        )?;
        tx.commit()?;
        Ok(Lease {
            owner: owner.to_owned(),
            epoche,
            bis_ms,
        })
    }

    fn lease_abgeben(
        &self,
        run_id: &RunId,
        owner: &str,
        epoche: u64,
    ) -> Result<(), ZustandsFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let zeile = lese_lauf(&tx, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
            run_id: run_id.as_str().to_owned(),
        })?;
        let aktuelle_epoche = zustand_i64_zu_u64(zeile.epoche)?;
        if aktuelle_epoche != epoche {
            return Err(ZustandsFehler::VeralteteEpoche {
                erwartet: epoche,
                ist: aktuelle_epoche,
            });
        }
        if zeile.lease_owner.as_deref() != Some(owner) {
            return Err(ZustandsFehler::LeaseBelegt {
                run_id: run_id.as_str().to_owned(),
            });
        }
        tx.execute(
            "UPDATE lauf SET lease_owner = NULL, lease_bis_ms = 0 WHERE run_id = ?1",
            params![run_id.as_str()],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn lease_uebernehmen(
        &self,
        run_id: &RunId,
        owner: &str,
        lease_ms: u64,
    ) -> Result<Lease, ZustandsFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let zeile = lese_lauf(&tx, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
            run_id: run_id.as_str().to_owned(),
        })?;
        if ist_terminal(&zeile.zustand)? {
            return Err(ZustandsFehler::Beendet {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let jetzt = jetzt_ms();
        if zeile.lease_owner.is_some() && zeile.lease_bis_ms >= jetzt {
            return Err(ZustandsFehler::LeaseBelegt {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let neue_epoche = zustand_i64_zu_u64(zeile.epoche)?
            .checked_add(1)
            .ok_or_else(|| ZustandsFehler::Intern("Epoche ueberlaeuft".to_owned()))?;
        let bis_ms = lease_bis(jetzt, lease_ms);
        tx.execute(
            "UPDATE lauf SET lease_owner = ?1, lease_bis_ms = ?2, epoche = ?3 WHERE run_id = ?4",
            params![
                owner,
                bis_ms,
                zustand_u64_zu_i64(neue_epoche)?,
                run_id.as_str()
            ],
        )?;
        tx.commit()?;
        Ok(Lease {
            owner: owner.to_owned(),
            epoche: neue_epoche,
            bis_ms,
        })
    }

    fn lease_brechen(
        &self,
        run_id: &RunId,
        alter_owner: &str,
        neuer_owner: &str,
        lease_ms: u64,
    ) -> Result<Lease, ZustandsFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let zeile = lese_lauf(&tx, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
            run_id: run_id.as_str().to_owned(),
        })?;
        if ist_terminal(&zeile.zustand)? {
            return Err(ZustandsFehler::Beendet {
                run_id: run_id.as_str().to_owned(),
            });
        }
        if zeile.lease_owner.as_deref() != Some(alter_owner) {
            return Err(ZustandsFehler::LeaseBelegt {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let neue_epoche = zustand_i64_zu_u64(zeile.epoche)?
            .checked_add(1)
            .ok_or_else(|| ZustandsFehler::Intern("Epoche ueberlaeuft".to_owned()))?;
        let bis_ms = lease_bis(jetzt_ms(), lease_ms);
        tx.execute(
            "UPDATE lauf SET lease_owner = ?1, lease_bis_ms = ?2, epoche = ?3 WHERE run_id = ?4",
            params![
                neuer_owner,
                bis_ms,
                zustand_u64_zu_i64(neue_epoche)?,
                run_id.as_str()
            ],
        )?;
        tx.commit()?;
        Ok(Lease {
            owner: neuer_owner.to_owned(),
            epoche: neue_epoche,
            bis_ms,
        })
    }

    fn uebergang(
        &self,
        run_id: &RunId,
        nach: &str,
        erwartete_revision: u64,
        erwartete_epoche: u64,
        owner: &str,
    ) -> Result<u64, ZustandsFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let zeile = pruefe_cas(
            &tx,
            run_id,
            owner,
            erwartete_revision,
            erwartete_epoche,
            jetzt_ms(),
        )?;
        if !uebergang_erlaubt(&zeile.zustand, nach)
            .map_err(|fehler| ZustandsFehler::Lebenszyklus(fehler.to_string()))?
        {
            return Err(ZustandsFehler::VerbotenerUebergang {
                von: zeile.zustand.clone(),
                nach: nach.to_owned(),
            });
        }
        let neue_revision = erwartete_revision
            .checked_add(1)
            .ok_or_else(|| ZustandsFehler::Intern("Revision ueberlaeuft".to_owned()))?;
        tx.execute(
            "UPDATE lauf SET zustand = ?1, revision = ?2 WHERE run_id = ?3",
            params![nach, zustand_u64_zu_i64(neue_revision)?, run_id.as_str()],
        )?;
        tx.execute(
            "INSERT INTO uebergang (run_id, revision, von, nach, epoche, owner, ts_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                run_id.as_str(),
                zustand_u64_zu_i64(neue_revision)?,
                zeile.zustand,
                nach,
                zustand_u64_zu_i64(erwartete_epoche)?,
                owner,
                jetzt_ms()
            ],
        )?;
        tx.commit()?;
        Ok(neue_revision)
    }

    fn uebergaenge(&self, run_id: &RunId) -> Result<Vec<Uebergang>, ZustandsFehler> {
        let verbindung = sperre_zustand(&self.verbindung)?;
        let mut anfrage = verbindung.prepare(
            "SELECT revision, von, nach, epoche, owner, ts_ms FROM uebergang
             WHERE run_id = ?1 ORDER BY revision",
        )?;
        let zeilen = anfrage.query_map(params![run_id.as_str()], |zeile| {
            Ok((
                zeile.get::<_, i64>(0)?,
                zeile.get::<_, String>(1)?,
                zeile.get::<_, String>(2)?,
                zeile.get::<_, i64>(3)?,
                zeile.get::<_, String>(4)?,
                zeile.get::<_, i64>(5)?,
            ))
        })?;
        let mut liste = Vec::new();
        for zeile in zeilen {
            let (revision, von, nach, epoche, owner, ts_ms) = zeile?;
            liste.push(Uebergang {
                run_id: run_id.clone(),
                von,
                nach,
                revision: zustand_i64_zu_u64(revision)?,
                epoche: zustand_i64_zu_u64(epoche)?,
                owner,
                ts_ms,
            });
        }
        Ok(liste)
    }
}

impl LaufSpeicher for SqliteLedger {
    fn uebergang_mit_ereignis(
        &self,
        run_id: &RunId,
        nach: &str,
        erwartete_revision: u64,
        erwartete_epoche: u64,
        owner: &str,
        ereignis: &NeuesEreignis,
    ) -> Result<LaufErgebnis, LaufFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(ZustandsFehler::from)?;
        let aktuelle = lese_lauf(&tx, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
            run_id: run_id.as_str().to_owned(),
        })?;
        if ist_terminal(&aktuelle.zustand)? || aktuelle.zustand == nach {
            return Ok(LaufErgebnis::BereitsAusgefuehrt {
                revision: zustand_i64_zu_u64(aktuelle.revision)?,
            });
        }
        let zeile = pruefe_cas(
            &tx,
            run_id,
            owner,
            erwartete_revision,
            erwartete_epoche,
            jetzt_ms(),
        )?;
        let mut roh = None;
        let gespeichert = haenge_an_auf_verbindung(&tx, run_id, ereignis, &mut roh)?;
        if !uebergang_erlaubt(&zeile.zustand, nach)
            .map_err(|fehler| ZustandsFehler::Lebenszyklus(fehler.to_string()))?
        {
            return Err(LaufFehler::Zustand(ZustandsFehler::VerbotenerUebergang {
                von: zeile.zustand.clone(),
                nach: nach.to_owned(),
            }));
        }
        let neue_revision = erwartete_revision
            .checked_add(1)
            .ok_or_else(|| ZustandsFehler::Intern("Revision ueberlaeuft".to_owned()))?;
        tx.execute(
            "UPDATE lauf SET zustand = ?1, revision = ?2 WHERE run_id = ?3",
            params![nach, zustand_u64_zu_i64(neue_revision)?, run_id.as_str()],
        )?;
        tx.execute(
            "INSERT INTO uebergang (run_id, revision, von, nach, epoche, owner, ts_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                run_id.as_str(),
                zustand_u64_zu_i64(neue_revision)?,
                zeile.zustand,
                nach,
                zustand_u64_zu_i64(erwartete_epoche)?,
                owner,
                jetzt_ms()
            ],
        )?;
        tx.commit()?;
        #[cfg(not(windows))]
        if let Some((seq, payload, hash)) = roh {
            self.roh_ablegen(run_id, seq, &hash, &payload);
        }
        Ok(LaufErgebnis::Angewendet {
            revision: neue_revision,
            ereignis: Box::new(gespeichert),
        })
    }
}
