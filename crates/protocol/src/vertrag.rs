//! Vertragspruefung gegen die eingebetteten Schemas plus Zusatzregeln.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::OnceLock;

use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::kanonisch::hash_wert;
use crate::lebenszyklus;

const CHAIN_REVIEW: &str = include_str!("../../../schemas/chain_review.schema.json");
const BROWSER_ANCHOR: &str = include_str!("../../../schemas/browser_anchor.schema.json");
const BILLING: &str = include_str!("../../../schemas/billing.schema.json");
const CANDIDATE: &str = include_str!("../../../schemas/candidate.schema.json");
const EVENT: &str = include_str!("../../../schemas/event.schema.json");
const LIFECYCLE: &str = include_str!("../../../schemas/lifecycle.schema.json");
const PLAN_TICKET: &str = include_str!("../../../schemas/plan_ticket.schema.json");
const PLAN_TICKET_V0: &str = include_str!("../../../schemas/plan_ticket.v0.schema.json");
const PROFILE: &str = include_str!("../../../schemas/profile.schema.json");
const RECEIPT: &str = include_str!("../../../schemas/receipt.schema.json");
const REQUEST: &str = include_str!("../../../schemas/request.schema.json");
const REVIEW: &str = include_str!("../../../schemas/review.schema.json");
const REVISION: &str = include_str!("../../../schemas/revision.schema.json");

type Validierer = BTreeMap<&'static str, jsonschema::Validator>;

/// Fehler der Vertragspruefung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VertragsFehler {
    /// Der Vertragsname ist unbekannt.
    UnbekannterVertrag(String),
    /// Der Vertrag liess sich nicht bauen.
    Aufbau(String),
    /// Das Dokument verletzt das Schema.
    Schema(String),
    /// Das Dokument verletzt eine Zusatzregel.
    Semantisch(String),
}

impl fmt::Display for VertragsFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VertragsFehler::UnbekannterVertrag(name) => write!(f, "unknown contract: {name}"),
            VertragsFehler::Aufbau(text) => write!(f, "could not build contract: {text}"),
            VertragsFehler::Schema(text) => write!(f, "schema violated: {text}"),
            VertragsFehler::Semantisch(text) => write!(f, "semantic rule violated: {text}"),
        }
    }
}

impl std::error::Error for VertragsFehler {}

/// Prueft ein Dokument gegen den benannten Vertrag.
///
/// # Errors
///
/// Liefert [`VertragsFehler::Aufbau`], wenn die eingebetteten Schemas nicht
/// gebaut werden koennen, [`VertragsFehler::UnbekannterVertrag`] bei einem
/// unbekannten Vertragsnamen, [`VertragsFehler::Schema`] bei einer
/// Schemaverletzung sowie [`VertragsFehler::Semantisch`] bei einer verletzten
/// Zusatzregel.
pub fn pruefe_vertrag(name: &str, wert: &Value) -> Result<(), VertragsFehler> {
    validierer(name)?.validate(wert).map_err(|fehler| {
        VertragsFehler::Schema(format!(
            "{} @ {}: {fehler}",
            fehler.instance_path(),
            fehler.schema_path()
        ))
    })?;
    match name {
        "event" => pruefe_event(wert)?,
        "billing" => pruefe_billing(wert)?,
        "chain_review" => pruefe_chain_review(wert)?,
        "lifecycle" => pruefe_lebenszyklus(wert)?,
        "profile" => pruefe_profil(wert)?,
        "review" => pruefe_review(wert)?,
        "revision" => pruefe_revision(wert)?,
        _ => {}
    }
    Ok(())
}

fn validierer(name: &str) -> Result<&'static jsonschema::Validator, VertragsFehler> {
    static CACHE: OnceLock<Result<Validierer, String>> = OnceLock::new();
    let ergebnis = CACHE.get_or_init(bauen);
    let map = ergebnis
        .as_ref()
        .map_err(|text| VertragsFehler::Aufbau(text.clone()))?;
    map.get(name)
        .ok_or_else(|| VertragsFehler::UnbekannterVertrag(name.to_owned()))
}

fn bauen() -> Result<Validierer, String> {
    let registry = registratur()?;
    let mut map = BTreeMap::new();
    for &(name, text) in schemata() {
        let schema: Value = serde_json::from_str(text).map_err(|fehler| fehler.to_string())?;
        let validierer = jsonschema::options()
            .with_registry(&registry)
            .offline()
            .build(&schema)
            .map_err(|fehler| fehler.to_string())?;
        map.insert(name, validierer);
    }
    Ok(map)
}

fn registratur() -> Result<jsonschema::Registry<'static>, String> {
    let mut paare = Vec::new();
    for &(name, text) in schemata() {
        let wert: Value = serde_json::from_str(text).map_err(|fehler| fehler.to_string())?;
        let id = wert
            .get("$id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("schema {name} missing $id"))?;
        paare.push((id, wert));
    }
    jsonschema::Registry::new()
        .extend(paare)
        .map_err(|fehler| fehler.to_string())?
        .prepare()
        .map_err(|fehler| fehler.to_string())
}

fn schemata() -> &'static [(&'static str, &'static str)] {
    &[
        ("billing", BILLING),
        ("browser_anchor", BROWSER_ANCHOR),
        ("candidate", CANDIDATE),
        ("chain_review", CHAIN_REVIEW),
        ("event", EVENT),
        ("lifecycle", LIFECYCLE),
        ("plan_ticket", PLAN_TICKET),
        ("plan_ticket_v0", PLAN_TICKET_V0),
        ("profile", PROFILE),
        ("receipt", RECEIPT),
        ("request", REQUEST),
        ("review", REVIEW),
        ("revision", REVISION),
    ]
}

fn semantisch(text: &str) -> VertragsFehler {
    VertragsFehler::Semantisch(text.to_owned())
}

fn pruefe_event(wert: &Value) -> Result<(), VertragsFehler> {
    let typ = wert.get("type").and_then(Value::as_str);
    pruefe_ts(wert)?;
    if let Some(payload) = wert.get("payload") {
        match typ {
            Some("routing_decision") => pruefe_routing(payload)?,
            Some("run_finished") => pruefe_run_finished(payload)?,
            Some("check_result") => pruefe_check_result(payload)?,
            Some("review_recorded") => {
                if let Some(review) = payload.get("review") {
                    pruefe_vertrag("chain_review", review)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// `ts` wird als RFC 3339 geparst; nur UTC mit `Z` ist erlaubt.
fn pruefe_ts(wert: &Value) -> Result<(), VertragsFehler> {
    let ts = wert
        .get("ts")
        .and_then(Value::as_str)
        .ok_or_else(|| semantisch("ts is missing"))?;
    let gueltig = ts.ends_with('Z') && OffsetDateTime::parse(ts, &Rfc3339).is_ok();
    if gueltig {
        Ok(())
    } else {
        Err(semantisch("ts is not a valid RFC-3339 timestamp with Z"))
    }
}

/// `signal` und `exit_code` schliessen sich gegenseitig aus.
fn pruefe_run_finished(payload: &Value) -> Result<(), VertragsFehler> {
    let signal_null = payload.get("signal").is_none_or(Value::is_null);
    let exit_code_null = payload.get("exit_code").is_none_or(Value::is_null);
    if !signal_null && !exit_code_null {
        return Err(semantisch(
            "run_finished: signal and exit_code cannot both be set",
        ));
    }
    Ok(())
}

/// `signal` und `exit_code` schliessen sich gegenseitig aus; ein Prozess ohne
/// beides ist nur bei `timed_out` zulaessig.
fn pruefe_check_result(payload: &Value) -> Result<(), VertragsFehler> {
    let signal_null = payload.get("signal").is_none_or(Value::is_null);
    let exit_code_null = payload.get("exit_code").is_none_or(Value::is_null);
    let timed_out = payload
        .get("timed_out")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !signal_null && !exit_code_null {
        return Err(semantisch(
            "check_result: signal and exit_code cannot both be set",
        ));
    }
    if signal_null && exit_code_null && !timed_out {
        return Err(semantisch(
            "check_result: without exit_code and signal only timed_out is allowed",
        ));
    }
    Ok(())
}

fn pruefe_routing(payload: &Value) -> Result<(), VertragsFehler> {
    let kandidaten = payload
        .get("candidates")
        .and_then(Value::as_array)
        .ok_or_else(|| semantisch("candidates is missing"))?;
    let mut gefilterte: Vec<&str> = Vec::new();
    if let Some(liste) = payload.get("filtered_out").and_then(Value::as_array) {
        for eintrag in liste {
            if let Some(name) = eintrag.get("candidate").and_then(Value::as_str) {
                gefilterte.push(name);
            }
        }
    }
    match payload.get("chosen") {
        Some(Value::String(gewaehlt)) => {
            let vorhanden = kandidaten
                .iter()
                .any(|kandidat| kandidat.as_str() == Some(gewaehlt.as_str()));
            if !vorhanden {
                return Err(semantisch("routing: chosen is not a candidate"));
            }
            if gefilterte.contains(&gewaehlt.as_str()) {
                return Err(semantisch("routing: chosen was filtered out"));
            }
        }
        Some(Value::Null) => {
            for kandidat in kandidaten {
                let name = kandidat
                    .as_str()
                    .ok_or_else(|| semantisch("routing: candidates contains a non-string entry"))?;
                if !gefilterte.contains(&name) {
                    return Err(semantisch(
                        "routing: chosen is null even though a candidate is eligible",
                    ));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn pruefe_lebenszyklus(wert: &Value) -> Result<(), VertragsFehler> {
    let von = wert
        .get("from")
        .and_then(Value::as_str)
        .ok_or_else(|| semantisch("from is missing"))?;
    let nach = wert
        .get("to")
        .and_then(Value::as_str)
        .ok_or_else(|| semantisch("to is missing"))?;
    lebenszyklus::uebergang_erlaubt(von, nach)
        .map_err(|fehler| semantisch(&fehler.to_string()))
        .and_then(|erlaubt| {
            if erlaubt {
                Ok(())
            } else {
                Err(semantisch(&format!(
                    "transition {von} -> {nach} is not allowed"
                )))
            }
        })
}

fn pruefe_billing(wert: &Value) -> Result<(), VertragsFehler> {
    let mode = wert
        .get("billing_mode")
        .and_then(Value::as_str)
        .ok_or_else(|| semantisch("billing_mode is missing"))?;
    let quota_null = wert.get("quota_window_id").is_some_and(Value::is_null);
    if (mode == "api_metered" || mode == "local") && !quota_null {
        return Err(semantisch(
            "quota_window_id must be null for api_metered or local",
        ));
    }
    Ok(())
}

fn pruefe_profil(wert: &Value) -> Result<(), VertragsFehler> {
    let gemeldet = wert
        .get("sha")
        .and_then(Value::as_str)
        .ok_or_else(|| semantisch("sha is missing"))?;
    let mut ohne_sha = wert.clone();
    if let Some(objekt) = ohne_sha.as_object_mut() {
        objekt.remove("sha");
    }
    let erwartet = hash_wert(&ohne_sha).map_err(|fehler| semantisch(&fehler.to_string()))?;
    if erwartet == gemeldet {
        Ok(())
    } else {
        Err(semantisch("sha does not match content"))
    }
}

fn pruefe_review(wert: &Value) -> Result<(), VertragsFehler> {
    let round = wert
        .get("round")
        .and_then(Value::as_i64)
        .ok_or_else(|| semantisch("round is missing"))?;
    let vor_hash_null = wert.get("prev_review_hash").is_some_and(Value::is_null);
    if round == 1 {
        if !vor_hash_null {
            return Err(semantisch("Runde 1 braucht prev_review_hash null"));
        }
    } else if vor_hash_null {
        return Err(semantisch("Runde > 1 braucht prev_review_hash"));
    }

    let verdict = wert
        .get("verdict")
        .and_then(Value::as_str)
        .ok_or_else(|| semantisch("verdict is missing"))?;
    let kriterien = wert
        .get("criteria")
        .and_then(Value::as_array)
        .ok_or_else(|| semantisch("criteria is missing"))?;
    let findings = wert
        .get("findings")
        .and_then(Value::as_array)
        .ok_or_else(|| semantisch("findings is missing"))?;
    let alle_erfuellt = kriterien
        .iter()
        .all(|kriterium| kriterium.get("verdict").and_then(Value::as_str) == Some("satisfied"));
    let ein_mangel = kriterien
        .iter()
        .any(|kriterium| kriterium.get("verdict").and_then(Value::as_str) != Some("satisfied"));
    match verdict {
        "pass" if !(alle_erfuellt && findings.is_empty()) => {
            return Err(semantisch("pass requires all criteria met and no findings"));
        }
        "changes_requested" if !ein_mangel && findings.is_empty() => {
            return Err(semantisch("changes_requested requires at least one defect"));
        }
        _ => {}
    }

    let builder_profil = wert
        .get("builder_profile_id")
        .and_then(Value::as_str)
        .ok_or_else(|| semantisch("builder_profile_id is missing"))?;
    let reviewer_profil = wert
        .get("reviewer_profile")
        .and_then(Value::as_object)
        .and_then(|objekt| objekt.get("profile_id"))
        .and_then(Value::as_str)
        .ok_or_else(|| semantisch("reviewer_profile.profile_id is missing"))?;
    let builder_modell = wert
        .get("builder_model")
        .and_then(Value::as_str)
        .ok_or_else(|| semantisch("builder_model is missing"))?;
    let reviewer_modell = wert
        .get("reviewer_model")
        .and_then(Value::as_str)
        .ok_or_else(|| semantisch("reviewer_model is missing"))?;
    if reviewer_profil == builder_profil {
        return Err(semantisch("reviewer must not be the builder"));
    }
    if builder_modell == "unknown" || reviewer_modell == "unknown" {
        return Err(semantisch("independence cannot be verified when unknown"));
    }
    if reviewer_modell == builder_modell {
        return Err(semantisch(
            "reviewer model matches builder model: not independent",
        ));
    }
    Ok(())
}

/// Prueft nur den Modell-Teil eines Reviews (`plan_covers_request`, `criteria`,
/// `findings`) gegen `#/$defs/model_output` von `chain_review`.
///
/// # Errors
///
/// Liefert [`VertragsFehler::Aufbau`], wenn der Teil-Validator nicht gebaut
/// werden kann, oder [`VertragsFehler::Schema`], wenn `wert` dem Schema nicht
/// entspricht.
pub fn pruefe_chain_review_modell(wert: &Value) -> Result<(), VertragsFehler> {
    static CACHE: OnceLock<Result<jsonschema::Validator, String>> = OnceLock::new();
    let ergebnis = CACHE.get_or_init(|| {
        let registry = registratur()?;
        let schema: Value = serde_json::json!({
            "$ref": "urn:kalnor:schema:chain_review:v1#/$defs/model_output"
        });
        jsonschema::options()
            .with_registry(&registry)
            .offline()
            .build(&schema)
            .map_err(|fehler| fehler.to_string())
    });
    let validierer = ergebnis
        .as_ref()
        .map_err(|text| VertragsFehler::Aufbau(text.clone()))?;
    validierer.validate(wert).map_err(|fehler| {
        VertragsFehler::Schema(format!(
            "{} @ {}: {fehler}",
            fehler.instance_path(),
            fehler.schema_path()
        ))
    })
}

/// Unabhaengigkeit von Umsetzer und Reviewer: anderes Backend, oder dasselbe
/// Backend mit zwei verschiedenen, ausdruecklich genannten Modellen.
#[must_use]
pub fn chain_unabhaengig(
    builder_backend: &str,
    builder_modell: Option<&str>,
    reviewer_backend: &str,
    reviewer_modell: Option<&str>,
) -> bool {
    if builder_backend != reviewer_backend {
        return true;
    }
    matches!((builder_modell, reviewer_modell), (Some(a), Some(b)) if a != b)
}

fn pruefe_chain_review(wert: &Value) -> Result<(), VertragsFehler> {
    let feld = |name: &str| {
        wert.get(name)
            .ok_or_else(|| semantisch(&format!("{name} is missing")))
    };
    let round = feld("round")?
        .as_i64()
        .ok_or_else(|| semantisch("round is missing"))?;
    let vor_null = feld("prev_review_sha256")?.is_null();
    if round == 1 && !vor_null {
        return Err(semantisch("Runde 1 braucht prev_review_sha256 null"));
    }
    if round > 1 && vor_null {
        return Err(semantisch("Runde > 1 braucht prev_review_sha256"));
    }
    let kriterien = feld("criteria")?
        .as_array()
        .ok_or_else(|| semantisch("criteria is missing"))?;
    let mut gesehen = std::collections::BTreeSet::new();
    for kriterium in kriterien {
        let schluessel = (
            kriterium
                .get("ticket_id")
                .and_then(Value::as_str)
                .unwrap_or(""),
            kriterium.get("index").and_then(Value::as_u64).unwrap_or(0),
        );
        if !gesehen.insert(schluessel) {
            return Err(semantisch("criteria: duplicate verdict for a criterion"));
        }
    }
    let alle_erfuellt = kriterien
        .iter()
        .all(|k| k.get("verdict").and_then(Value::as_str) == Some("satisfied"));
    let findings_leer = feld("findings")?.as_array().is_some_and(Vec::is_empty);
    let deckt = feld("plan_covers_request")?.as_bool().unwrap_or(false);
    let host_leer = feld("host_findings")?.as_array().is_some_and(Vec::is_empty);
    let pruefungen = feld("check_results")?
        .as_array()
        .ok_or_else(|| semantisch("check_results is missing"))?;
    let alle_gruen = pruefungen
        .iter()
        .all(|p| p.get("green").and_then(Value::as_bool) == Some(true));
    let sauber = deckt && alle_erfuellt && findings_leer && host_leer && alle_gruen;
    match feld("verdict")?.as_str() {
        Some("pass") if !sauber || pruefungen.is_empty() => {
            return Err(semantisch(
                "pass requires plan_covers_request, all criteria met, no findings, and passing checks",
            ));
        }
        Some("pass_unchecked") if !sauber || !pruefungen.is_empty() => {
            return Err(semantisch(
                "pass_unchecked applies only with no check commands and no findings",
            ));
        }
        Some("repair" | "changes_remaining") if sauber => {
            return Err(semantisch(
                "repair and changes_remaining require at least one defect",
            ));
        }
        _ => {}
    }
    let akteur = |name: &str| -> Result<(String, Option<String>), VertragsFehler> {
        let objekt = feld(name)?;
        let backend = objekt
            .get("backend")
            .and_then(Value::as_str)
            .ok_or_else(|| semantisch(&format!("{name}.backend is missing")))?;
        let modell = objekt
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Ok((backend.to_owned(), modell))
    };
    let (bb, bm) = akteur("builder")?;
    let (rb, rm) = akteur("reviewer")?;
    if !chain_unabhaengig(&bb, bm.as_deref(), &rb, rm.as_deref()) {
        return Err(semantisch("reviewer is not independent from builder"));
    }
    Ok(())
}

/// Prueft einen Review gegen seinen Vorgaenger in der Review-Kette.
///
/// `prev_review_hash` muss der kanonische Hash des Vorgaengers sein und
/// `round` muss genau eins groesser als die Vorgaengerrunde sein.
///
/// # Errors
///
/// Liefert [`VertragsFehler::Semantisch`], wenn `round` oder
/// `prev_review_hash` fehlt, ueberlaeuft oder nicht zum Vorgaenger passt.
pub fn pruefe_review_kette(review: &Value, vorgaenger: &Value) -> Result<(), VertragsFehler> {
    let round = review
        .get("round")
        .and_then(Value::as_i64)
        .ok_or_else(|| semantisch("round is missing"))?;
    let vor_round = vorgaenger
        .get("round")
        .and_then(Value::as_i64)
        .ok_or_else(|| semantisch("previous round is missing"))?;
    let soll_round = vor_round
        .checked_add(1)
        .ok_or_else(|| semantisch("Vorgaenger-round ueberlaeuft"))?;
    if round != soll_round {
        return Err(semantisch("round must equal previous round + 1"));
    }
    let gemeldet = review
        .get("prev_review_hash")
        .and_then(Value::as_str)
        .ok_or_else(|| semantisch("prev_review_hash is missing"))?;
    let erwartet = hash_wert(vorgaenger).map_err(|fehler| semantisch(&fehler.to_string()))?;
    if gemeldet == erwartet {
        Ok(())
    } else {
        Err(semantisch("prev_review_hash does not match predecessor"))
    }
}

fn pruefe_revision(wert: &Value) -> Result<(), VertragsFehler> {
    let erwartet = wert
        .get("expected_revision")
        .and_then(Value::as_i64)
        .ok_or_else(|| semantisch("expected_revision is missing"))?;
    let neu = wert
        .get("new_revision")
        .and_then(Value::as_i64)
        .ok_or_else(|| semantisch("new_revision is missing"))?;
    let soll = erwartet
        .checked_add(1)
        .ok_or_else(|| semantisch("expected_revision ueberlaeuft"))?;
    if neu != soll {
        return Err(semantisch("new_revision must equal expected_revision + 1"));
    }
    let vor_hash_null = wert.get("previous_sha256").is_some_and(Value::is_null);
    if erwartet == 0 {
        if !vor_hash_null {
            return Err(semantisch("Erstellung braucht previous_sha256 null"));
        }
    } else if vor_hash_null {
        return Err(semantisch("Update braucht previous_sha256"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{pruefe_review_kette, pruefe_vertrag};
    use crate::kanonisch::hash_wert;
    use serde_json::json;

    const RUN_ID: &str = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn gueltiges_ereignis_besteht() {
        let wert = json!({
            "schema_version": 0,
            "run_id": RUN_ID,
            "seq": 0,
            "ts": "2026-11-08T10:00:00.000Z",
            "type": "run_started",
            "actor_id": "runner",
            "payload": {"backend": "claude", "session_id": "s", "model": "m", "cwd": "/"},
            "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
        });
        assert_eq!(pruefe_vertrag("event", &wert), Ok(()));
    }

    /// Contract 0.23.0: `tool_result` traegt optional `images` (nur Verweise); alte Ergebnisse
    /// ohne das Feld bleiben gueltig und ein base64-Feld oder ein fremder Typ nicht.
    #[test]
    fn tool_result_mit_bildverweisen() {
        let ereignis = |payload: serde_json::Value| {
            json!({
                "schema_version": 0,
                "run_id": RUN_ID,
                "seq": 1,
                "ts": "2026-11-22T10:00:00.000Z",
                "type": "tool_result",
                "actor_id": "runner",
                "payload": payload,
                "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
            })
        };
        let bild = json!({"n": 1, "path": "bilder/run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/1.png",
            "sha256": "1111111111111111111111111111111111111111111111111111111111111111",
            "size": 300, "mime": "image/png"});
        let basis =
            json!({"call_id": "c1", "output": "ok", "is_error": false, "exit_code": "unknown"});
        assert_eq!(pruefe_vertrag("event", &ereignis(basis.clone())), Ok(()));
        let mut mit = basis.clone();
        mit["images"] = json!([bild]);
        assert_eq!(pruefe_vertrag("event", &ereignis(mit.clone())), Ok(()));
        let mut daten = mit.clone();
        daten["images"][0]["data"] = json!("AAAA");
        assert!(pruefe_vertrag("event", &ereignis(daten)).is_err());
        let mut gif = mit.clone();
        gif["images"][0]["mime"] = json!("image/gif");
        assert!(pruefe_vertrag("event", &ereignis(gif)).is_err());
        let mut leer = basis;
        leer["images"] = json!([]);
        assert!(pruefe_vertrag("event", &ereignis(leer)).is_err());
        // Rust-Typ: Hin und zurueck, ohne Bild bleibt das Feld weg (byte-gleich zu 0.22.0).
        let gelesen: crate::Ereignis = serde_json::from_value(ereignis(mit.clone())).unwrap();
        assert_eq!(serde_json::to_value(&gelesen).unwrap(), ereignis(mit));
    }

    /// Contract 0.24.0: `changes_applied` traegt optional `partial: bool`; ohne das Feld
    /// bleiben Altereignisse und vollstaendige Uebernahmen gueltig und byte-gleich.
    #[test]
    fn changes_applied_partial_ist_additiv_und_schema_gueltig() {
        let ereignis = |payload: serde_json::Value| {
            json!({
                "schema_version": 0,
                "run_id": RUN_ID,
                "seq": 1,
                "ts": "2026-12-08T10:00:00.000Z",
                "type": "changes_applied",
                "actor_id": "cli",
                "payload": payload,
                "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
            })
        };
        let basis = json!({
            "session_id": "sess_0123456789abcdef0123456789abcdef",
            "files_new": 0,
            "files_changed": 1,
            "files_deleted": 0,
            "bytes": 42,
            "conflicts_overridden": 0
        });
        assert_eq!(pruefe_vertrag("event", &ereignis(basis.clone())), Ok(()));
        let mut teilweise = basis.clone();
        teilweise["partial"] = json!(true);
        assert_eq!(
            pruefe_vertrag("event", &ereignis(teilweise.clone())),
            Ok(())
        );
        let mut ungueltig = basis.clone();
        ungueltig["partial"] = json!("yes");
        assert!(pruefe_vertrag("event", &ereignis(ungueltig)).is_err());

        let gelesen_voll: crate::Ereignis =
            serde_json::from_value(ereignis(basis.clone())).unwrap();
        assert_eq!(
            serde_json::to_value(&gelesen_voll).unwrap(),
            ereignis(basis)
        );
        let gelesen_teil: crate::Ereignis =
            serde_json::from_value(ereignis(teilweise.clone())).unwrap();
        assert_eq!(
            serde_json::to_value(&gelesen_teil).unwrap(),
            ereignis(teilweise)
        );
    }

    #[test]
    fn chain_review_modellteil_wird_allein_geprueft() {
        let gut = json!({
            "plan_covers_request": true,
            "criteria": [{"ticket_id": "T1", "index": 0, "verdict": "satisfied", "reason": "ok"}],
            "findings": []
        });
        assert_eq!(super::pruefe_chain_review_modell(&gut), Ok(()));
        // Hostfelder gehoeren nicht in die Modellausgabe.
        let mut mit_host = gut.clone();
        mit_host["verdict"] = json!("pass");
        assert!(super::pruefe_chain_review_modell(&mit_host).is_err());
        let mut ohne = gut.clone();
        ohne.as_object_mut().unwrap().remove("plan_covers_request");
        assert!(super::pruefe_chain_review_modell(&ohne).is_err());
        let mut leer = gut;
        leer["criteria"] = json!([]);
        assert!(super::pruefe_chain_review_modell(&leer).is_err());
    }

    #[test]
    fn unabhaengigkeit_braucht_anderes_backend_oder_zwei_modelle() {
        use super::chain_unabhaengig as u;
        assert!(u("claude", Some("a"), "codex", None));
        assert!(u("local", Some("a"), "local", Some("b")));
        assert!(!u("local", Some("a"), "local", Some("a")));
        assert!(!u("local", None, "local", Some("b")));
        assert!(!u("claude", None, "claude", None));
    }

    #[test]
    fn unbekannter_vertrag_schlaegt_fehl() {
        assert!(matches!(
            pruefe_vertrag("gibt-es-nicht", &json!({})),
            Err(super::VertragsFehler::UnbekannterVertrag(_))
        ));
    }

    #[test]
    fn routing_null_mit_offenem_kandidaten_schlaegt_fehl() {
        let wert = json!({
            "schema_version": 0,
            "run_id": RUN_ID,
            "seq": 1,
            "ts": "2026-11-08T10:00:01.000Z",
            "type": "routing_decision",
            "actor_id": "runner",
            "payload": {
                "step": "implement",
                "task_type": "code_change",
                "candidates": ["a", "b"],
                "filtered_out": [{"candidate": "b", "reason": "budget"}],
                "chosen": null,
                "scores": {},
                "basis": "measured",
                "policy_version": "v"
            },
            "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
        });
        assert!(matches!(
            pruefe_vertrag("event", &wert),
            Err(super::VertragsFehler::Semantisch(_))
        ));
    }

    #[test]
    fn ts_ungueltiges_kalenderdatum_schlaegt_fehl() {
        let wert = json!({
            "schema_version": 0,
            "run_id": RUN_ID,
            "seq": 0,
            "ts": "2026-13-40T25:61:61Z",
            "type": "run_started",
            "actor_id": "runner",
            "payload": {"backend": "claude", "session_id": "s", "model": "m", "cwd": "/"},
            "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
        });
        assert!(matches!(
            pruefe_vertrag("event", &wert),
            Err(super::VertragsFehler::Semantisch(_))
        ));
    }

    #[test]
    fn revision_ueberlauf_schlaegt_fehl() {
        let wert = json!({
            "schema_version": 0,
            "entity": "policy",
            "entity_id": "p1",
            "expected_revision": 9223372036854775807_i64,
            "new_revision": 9223372036854775807_i64,
            "previous_sha256": "0000000000000000000000000000000000000000000000000000000000000000",
            "new_sha256": "0000000000000000000000000000000000000000000000000000000000000000"
        });
        assert!(matches!(
            pruefe_vertrag("revision", &wert),
            Err(super::VertragsFehler::Semantisch(_))
        ));
    }

    #[test]
    fn run_finished_mit_signal_und_exit_schlaegt_fehl() {
        let wert = json!({
            "schema_version": 0,
            "run_id": RUN_ID,
            "seq": 6,
            "ts": "2026-11-08T10:00:06.000Z",
            "type": "run_finished",
            "actor_id": "runner",
            "payload": {"status": "completed", "exit_code": 0, "signal": "SIGTERM", "detail": "unknown"},
            "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
        });
        assert!(matches!(
            pruefe_vertrag("event", &wert),
            Err(super::VertragsFehler::Semantisch(_))
        ));
    }

    #[test]
    fn billing_quota_fenster_bei_api_metered_schlaegt_fehl() {
        let wert = json!({
            "schema_version": 0,
            "run_id": RUN_ID,
            "request_id": "req-1",
            "billing_mode": "api_metered",
            "cost_basis": "actual_bill",
            "cost_reported_micro_usd": 41200,
            "cost_computed_micro_usd": 40500,
            "cost_billed_micro_usd": 40000,
            "cost_status": "billed",
            "price_table_version": "2026-11-01",
            "quota_window_id": "five_hour:2026-11-08T10"
        });
        assert!(matches!(
            pruefe_vertrag("billing", &wert),
            Err(super::VertragsFehler::Semantisch(_))
        ));
    }

    #[test]
    fn review_kette_mit_echtem_hash_besteht() {
        let vorgaenger = json!({
            "schema_version": 0,
            "review_id": "rv-1",
            "candidate_commit_oid": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "round": 1,
            "prev_review_hash": null,
            "reviewer_profile": {"profile_id": "codex-review", "revision": 1, "sha256": "5555555555555555555555555555555555555555555555555555555555555555"},
            "builder_profile_id": "claude-abo-impl",
            "builder_model": "claude-sonnet-5-5",
            "reviewer_model": "gpt-5-codex",
            "verdict": "pass",
            "criteria": [{"index": 0, "verdict": "satisfied", "reason": "ok"}],
            "findings": []
        });
        let review = json!({
            "schema_version": 0,
            "review_id": "rv-2",
            "candidate_commit_oid": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "round": 2,
            "prev_review_hash": hash_wert(&vorgaenger).unwrap(),
            "reviewer_profile": {"profile_id": "codex-review", "revision": 2, "sha256": "5555555555555555555555555555555555555555555555555555555555555555"},
            "builder_profile_id": "claude-abo-impl",
            "builder_model": "claude-sonnet-5-5",
            "reviewer_model": "gpt-5-codex",
            "verdict": "changes_requested",
            "criteria": [{"index": 0, "verdict": "unsatisfied", "reason": "ok"}],
            "findings": [{"severity": "high", "path": null, "line": null, "message": "Test fehlt", "repair_goal": "Test ergaenzen"}]
        });
        assert_eq!(pruefe_review_kette(&review, &vorgaenger), Ok(()));
    }

    #[test]
    fn review_kette_mit_falschem_hash_schlaegt_fehl() {
        let vorgaenger = json!({
            "schema_version": 0,
            "review_id": "rv-1",
            "candidate_commit_oid": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "round": 1,
            "prev_review_hash": null,
            "reviewer_profile": {"profile_id": "codex-review", "revision": 1, "sha256": "5555555555555555555555555555555555555555555555555555555555555555"},
            "builder_profile_id": "claude-abo-impl",
            "builder_model": "claude-sonnet-5-5",
            "reviewer_model": "gpt-5-codex",
            "verdict": "pass",
            "criteria": [{"index": 0, "verdict": "satisfied", "reason": "ok"}],
            "findings": []
        });
        let review = json!({
            "schema_version": 0,
            "review_id": "rv-2",
            "candidate_commit_oid": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "round": 2,
            "prev_review_hash": "0000000000000000000000000000000000000000000000000000000000000000",
            "reviewer_profile": {"profile_id": "codex-review", "revision": 2, "sha256": "5555555555555555555555555555555555555555555555555555555555555555"},
            "builder_profile_id": "claude-abo-impl",
            "builder_model": "claude-sonnet-5-5",
            "reviewer_model": "gpt-5-codex",
            "verdict": "changes_requested",
            "criteria": [{"index": 0, "verdict": "unsatisfied", "reason": "ok"}],
            "findings": [{"severity": "high", "path": null, "line": null, "message": "Test fehlt", "repair_goal": "Test ergaenzen"}]
        });
        assert!(matches!(
            pruefe_review_kette(&review, &vorgaenger),
            Err(super::VertragsFehler::Semantisch(_))
        ));
    }
}
