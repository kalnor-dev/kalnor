//! Gemeinsame Hilfsfunktionen fuer Sperren, Zeit, Ereignisketten und Laufzustand.

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use kalnor_protocol::kanonisch::{GENESIS_HASH, hash_wert, kanonisch};
use kalnor_protocol::lebenszyklus::Lebenszyklus;
use kalnor_protocol::vertrag::pruefe_vertrag;
use kalnor_protocol::{Ereignis, NeuesEreignis, RunId};

use crate::fehler::{EventStoreFehler, ZustandsFehler};
use crate::typen::{LaufKopf, LaufZustand, Lease};

use super::LaufZeile;
use super::suche::indexiere_ereignis;

pub(super) fn jetzt_ms() -> i64 {
    let seit = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    seit.as_millis().min(i64::MAX as u128) as i64
}

pub(super) fn lease_bis(jetzt: i64, lease_ms: u64) -> i64 {
    jetzt.saturating_add(i64::try_from(lease_ms).unwrap_or(i64::MAX))
}

pub(super) fn sperre_event(
    verbindung: &Mutex<Connection>,
) -> Result<MutexGuard<'_, Connection>, EventStoreFehler> {
    verbindung
        .lock()
        .map_err(|_| EventStoreFehler::Intern("Verbindungs-Mutex vergiftet".to_owned()))
}

pub(super) fn sperre_zustand(
    verbindung: &Mutex<Connection>,
) -> Result<MutexGuard<'_, Connection>, ZustandsFehler> {
    verbindung
        .lock()
        .map_err(|_| ZustandsFehler::Intern("connection mutex poisoned".to_owned()))
}

pub(super) fn event_u64_zu_i64(wert: u64) -> Result<i64, EventStoreFehler> {
    i64::try_from(wert)
        .map_err(|_| EventStoreFehler::Intern(format!("value {wert} does not fit in i64")))
}

pub(super) fn event_i64_zu_u64(wert: i64) -> Result<u64, EventStoreFehler> {
    u64::try_from(wert).map_err(|_| EventStoreFehler::Intern(format!("negative value {wert}")))
}

pub(super) fn zustand_u64_zu_i64(wert: u64) -> Result<i64, ZustandsFehler> {
    i64::try_from(wert)
        .map_err(|_| ZustandsFehler::Intern(format!("value {wert} does not fit in i64")))
}

pub(super) fn zustand_i64_zu_u64(wert: i64) -> Result<u64, ZustandsFehler> {
    u64::try_from(wert).map_err(|_| ZustandsFehler::Intern(format!("negative value {wert}")))
}

pub(super) fn lese_kopf(
    verbindung: &Connection,
    run_id: &RunId,
) -> Result<Option<LaufKopf>, EventStoreFehler> {
    let mut anfrage =
        verbindung.prepare("SELECT last_seq, head_hash, anzahl FROM kopf WHERE run_id = ?1")?;
    let ergebnis = anfrage.query_row(params![run_id.as_str()], |zeile| {
        Ok((
            zeile.get::<_, i64>(0)?,
            zeile.get::<_, String>(1)?,
            zeile.get::<_, i64>(2)?,
        ))
    });
    let Some((letzte_seq, head_hash, anzahl)) = ergebnis.optional()? else {
        return Ok(None);
    };
    Ok(Some(LaufKopf {
        letzte_seq: event_i64_zu_u64(letzte_seq)?,
        head_hash,
        anzahl: event_i64_zu_u64(anzahl)?,
    }))
}

pub(super) fn lese_rohe_ereignisse(
    verbindung: &Connection,
    run_id: &RunId,
) -> Result<Vec<String>, EventStoreFehler> {
    let mut anfrage =
        verbindung.prepare("SELECT kanonisch FROM ereignis WHERE run_id = ?1 ORDER BY seq")?;
    let zeilen = anfrage.query_map(params![run_id.as_str()], |zeile| zeile.get::<_, String>(0))?;
    zeilen.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Marker der Schwaerzung.
pub(super) const MARKER: &str = "[geschwärzt:";

pub(super) fn enthaelt_marker(wert: &serde_json::Value) -> bool {
    match wert {
        serde_json::Value::String(t) => t.contains(MARKER),
        serde_json::Value::Array(l) => l.iter().any(enthaelt_marker),
        serde_json::Value::Object(m) => m
            .iter()
            .any(|(k, w)| k.contains(MARKER) || enthaelt_marker(w)),
        _ => false,
    }
}

/// Passt der geschwaerzte Text `db` zum Rohtext `roh`? Die Stuecke von `db`
/// ausserhalb der Marker `[geschwärzt:NAME]` muessen in derselben
/// Reihenfolge im Rohtext stehen (erstes am Anfang, letztes am Ende).
pub(super) fn text_passt(db: &str, roh: &str) -> bool {
    if db == roh {
        return true;
    }
    let mut stuecke = Vec::new();
    let mut rest = db;
    while let Some(p) = rest.find(MARKER) {
        stuecke.push(&rest[..p]);
        let Some(q) = rest[p..].find(']') else {
            return false;
        };
        rest = &rest[p + q + 1..];
    }
    stuecke.push(rest);
    if stuecke.len() < 2 {
        return false;
    }
    let (erstes, letztes) = (stuecke[0], stuecke[stuecke.len() - 1]);
    if !roh.starts_with(erstes)
        || !roh.ends_with(letztes)
        || roh.len() < erstes.len() + letztes.len()
    {
        return false;
    }
    let mut pos = erstes.len();
    let ende = roh.len() - letztes.len();
    for stueck in &stuecke[1..stuecke.len() - 1] {
        match roh[pos..ende].find(stueck) {
            Some(p) => pos += p + stueck.len(),
            None => return false,
        }
    }
    true
}

/// Gleiche Struktur bis auf Strings mit Marker.
pub(super) fn struktur_passt(db: &serde_json::Value, roh: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (db, roh) {
        (Value::String(a), Value::String(b)) => text_passt(a, b),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| struktur_passt(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, x)| b.get(k).is_some_and(|y| struktur_passt(x, y)))
        }
        (a, b) => a == b,
    }
}

/// Prueft eine Roh-Zeile gegen die Datenbankzeile: Hash des gespeicherten
/// Ereignisses, mindestens eine Schwaerzung in der Ablage und strukturelle
/// Gleichheit bis auf die geschwaerzten Stellen.
pub(super) fn roh_passt(
    db: &serde_json::Value,
    hash: &str,
    roh_payload: &serde_json::Value,
) -> bool {
    let Some(db_payload) = db.get("payload") else {
        return false;
    };
    hash_wert(db).is_ok_and(|h| h == hash)
        && enthaelt_marker(db_payload)
        && struktur_passt(db_payload, roh_payload)
}

/// Haengt ein Ereignis auf einer bereits offenen Verbindung an und liefert
/// das gespeicherte Ereignis. Die Transaktion wird vom Aufrufer verwaltet.
pub(super) fn haenge_an_auf_verbindung(
    verbindung: &Connection,
    run_id: &RunId,
    ereignis: &NeuesEreignis,
    roh_aus: &mut Option<(u64, serde_json::Value, String)>,
) -> Result<Ereignis, EventStoreFehler> {
    let kopf = lese_kopf(verbindung, run_id)?;
    let (naechste_seq, vor_hash, alte_anzahl) = match kopf {
        None => (0_u64, GENESIS_HASH.to_owned(), 0_u64),
        Some(kopf) => (
            kopf.letzte_seq
                .checked_add(1)
                .ok_or_else(|| EventStoreFehler::Intern("seq ueberlaeuft".to_owned()))?,
            kopf.head_hash,
            kopf.anzahl,
        ),
    };
    let mut wert = serde_json::to_value(ereignis)?;
    let mut roh_payload: Option<serde_json::Value> = None;
    // Geheimnisfilter vor jedem persistenten Schreiben (nur der Freitext der
    // Payload; Umschlag und Hashkette entstehen danach aus dem Gefilterten).
    if let Some(payload) = wert.get("payload") {
        let gefiltert = kalnor_security::filtern_wert(payload);
        if &gefiltert != payload {
            roh_payload = Some(payload.clone());
        }
        wert["payload"] = gefiltert;
    }
    wert["run_id"] = serde_json::Value::String(run_id.as_str().to_owned());
    wert["seq"] = serde_json::Value::from(naechste_seq);
    wert["prev_hash"] = serde_json::Value::String(vor_hash.clone());
    pruefe_vertrag("event", &wert)
        .map_err(|fehler| EventStoreFehler::UngueltigesEreignis(fehler.to_string()))?;
    let kanonischer_text =
        kanonisch(&wert).map_err(|fehler| EventStoreFehler::Serialisierung(fehler.to_string()))?;
    let head_hash =
        hash_wert(&wert).map_err(|fehler| EventStoreFehler::Serialisierung(fehler.to_string()))?;
    // Die Roh-Kopie wird an den Hash des gespeicherten Ereignisses gebunden.
    *roh_aus = roh_payload.map(|p| (naechste_seq, p, head_hash.clone()));
    let neue_anzahl = alte_anzahl
        .checked_add(1)
        .ok_or_else(|| EventStoreFehler::Intern("Anzahl ueberlaeuft".to_owned()))?;
    verbindung.execute(
        "INSERT INTO ereignis (run_id, seq, kanonisch) VALUES (?1, ?2, ?3)",
        params![
            run_id.as_str(),
            event_u64_zu_i64(naechste_seq)?,
            kanonischer_text
        ],
    )?;
    verbindung.execute(
        "INSERT INTO kopf (run_id, last_seq, head_hash, anzahl) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(run_id) DO UPDATE SET last_seq = ?2, head_hash = ?3, anzahl = ?4",
        params![
            run_id.as_str(),
            event_u64_zu_i64(naechste_seq)?,
            head_hash,
            event_u64_zu_i64(neue_anzahl)?
        ],
    )?;
    let gespeichert = serde_json::from_value::<Ereignis>(wert).map_err(EventStoreFehler::from)?;
    indexiere_ereignis(verbindung, &gespeichert)?;
    Ok(gespeichert)
}

pub(super) fn lese_lauf(
    verbindung: &Connection,
    run_id: &RunId,
) -> Result<Option<LaufZeile>, ZustandsFehler> {
    let mut anfrage = verbindung.prepare(
        "SELECT zustand, revision, epoche, lease_owner, lease_bis_ms FROM lauf WHERE run_id = ?1",
    )?;
    let ergebnis = anfrage.query_row(params![run_id.as_str()], |zeile| {
        Ok((
            zeile.get::<_, String>(0)?,
            zeile.get::<_, i64>(1)?,
            zeile.get::<_, i64>(2)?,
            zeile.get::<_, Option<String>>(3)?,
            zeile.get::<_, i64>(4)?,
        ))
    });
    let Some((zustand, revision, epoche, lease_owner, lease_bis_ms)) = ergebnis.optional()? else {
        return Ok(None);
    };
    Ok(Some(LaufZeile {
        zustand,
        revision,
        epoche,
        lease_owner,
        lease_bis_ms,
    }))
}

pub(super) fn ist_terminal(zustand: &str) -> Result<bool, ZustandsFehler> {
    let tabelle = Lebenszyklus::eingebettet()
        .map_err(|fehler| ZustandsFehler::Lebenszyklus(fehler.to_string()))?;
    Ok(tabelle.terminal.iter().any(|ziel| ziel.as_str() == zustand))
}

pub(super) fn zeile_zu_laufzustand(
    run_id: &RunId,
    zeile: &LaufZeile,
) -> Result<LaufZustand, ZustandsFehler> {
    let epoche = zustand_i64_zu_u64(zeile.epoche)?;
    let revision = zustand_i64_zu_u64(zeile.revision)?;
    let lease = zeile
        .lease_owner
        .as_ref()
        .filter(|_| zeile.lease_bis_ms >= jetzt_ms())
        .map(|owner| Lease {
            owner: owner.clone(),
            epoche,
            bis_ms: zeile.lease_bis_ms,
        });
    Ok(LaufZustand {
        run_id: run_id.clone(),
        zustand: zeile.zustand.clone(),
        revision,
        epoche,
        lease,
    })
}

pub(super) fn pruefe_cas(
    verbindung: &Connection,
    run_id: &RunId,
    owner: &str,
    erwartete_revision: u64,
    erwartete_epoche: u64,
    jetzt: i64,
) -> Result<LaufZeile, ZustandsFehler> {
    let zeile = lese_lauf(verbindung, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
        run_id: run_id.as_str().to_owned(),
    })?;
    if ist_terminal(&zeile.zustand)? {
        return Err(ZustandsFehler::Beendet {
            run_id: run_id.as_str().to_owned(),
        });
    }
    let revision = zustand_i64_zu_u64(zeile.revision)?;
    if revision != erwartete_revision {
        return Err(ZustandsFehler::Revisionskonflikt {
            erwartet: erwartete_revision,
            ist: revision,
        });
    }
    let epoche = zustand_i64_zu_u64(zeile.epoche)?;
    if epoche != erwartete_epoche {
        return Err(ZustandsFehler::VeralteteEpoche {
            erwartet: erwartete_epoche,
            ist: epoche,
        });
    }
    if zeile.lease_owner.as_deref() != Some(owner) {
        return Err(ZustandsFehler::LeaseBelegt {
            run_id: run_id.as_str().to_owned(),
        });
    }
    if zeile.lease_bis_ms < jetzt {
        return Err(ZustandsFehler::LeaseBelegt {
            run_id: run_id.as_str().to_owned(),
        });
    }
    Ok(zeile)
}
