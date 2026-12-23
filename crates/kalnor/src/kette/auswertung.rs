//! Kettenbericht (`kalnor chain report`): eine reine Projektion ueber die
//! Ereignisse einer Kette und ihrer Schrittlaeufe (Entwurf R23, Paket P1). Es gibt
//! keine neuen Ereignisse und keine Vertragsaenderung. Die JSON-Form ist die
//! Schnittstelle (englische Schluessel), der Text ist deutsch.
//!
//! Regeln: Kosten kommen bevorzugt aus der Preistabelle (`computed`, API-Gegenwert
//! auch fuer Abo-Laeufe), der vom Backend gemeldete Wert (`reported`) dient als
//! Gegenprobe und als Rueckfall. Fehlende Werte sind `null`, nie 0. Ein Codex-Request
//! ist ein Turn-Aggregat (`requests_kind: "turn"`), kein einzelner Modellaufruf.

use std::collections::BTreeMap;

use kalnor_ledger::SqliteLedger;
use kalnor_ledger::bericht::FeldSumme;
use kalnor_ledger::preise::PreisTabelle;
use kalnor_ledger::projektion::{BillingEingaben, Quelle, projiziere};
use kalnor_protocol::ereignis::Ereignis;
use kalnor_protocol::{Payload, RunId};
use serde_json::{Value, json};

use super::anzeige::{LaufCache, kosten_text, startzeit, status_json_mit, usd, zeit};
use crate::befehle::{billing_modus, gemeldete_laufkosten};
use crate::bericht::zahl_de;

/// Laenge des gekuerzten Auftrags im Bericht (Datenschutz: nie der volle Text).
const AUFTRAG_MAX: usize = 100;

/// Millisekunden von `von` bis `bis`; `None`, wenn eine Zeit fehlt oder rueckwaerts laeuft.
fn ms_zwischen(von: Option<&str>, bis: Option<&str>) -> Option<u64> {
    let d = zeit(bis?)? - zeit(von?)?;
    u64::try_from(d.whole_milliseconds()).ok()
}

/// Summe eines Zaehlers: `null`, sobald ein Teil unbekannt ist.
fn bekannt_oder_null(f: FeldSumme) -> Value {
    if f.unbekannt > 0 {
        Value::Null
    } else {
        json!(f.bekannt)
    }
}

fn kurz(text: &str, max: usize) -> String {
    let einzeilig = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if einzeilig.chars().count() <= max {
        einzeilig
    } else {
        format!("{}...", einzeilig.chars().take(max).collect::<String>())
    }
}

/// Verhaeltnis auf drei Stellen gerundet.
fn verhaeltnis(zaehler: u64, nenner: u64) -> Value {
    if nenner == 0 {
        Value::Null
    } else {
        json!((zaehler as f64 / nenner as f64 * 1000.0).round() / 1000.0)
    }
}

/// Erweitert einen Schritt aus `status_json` um Dauer, Requests, Tokens und Kosten.
fn schritt_json(cache: &LaufCache, s: &Value, preise: &PreisTabelle) -> Result<Value, String> {
    let dauer = ms_zwischen(s["started"].as_str(), s["finished"].as_str());
    let mut aus = json!({
        "step": s["step"],
        "attempt": s["attempt"],
        "role": s["step"],
        "backend": s["backend"],
        "model": s["model"],
        "effort": s["effort"],
        "step_run_id": s["step_run_id"],
        "started": s["started"],
        "finished": s["finished"],
        "duration_ms": dauer,
        "startup_ms": Value::Null,
        "outcome": s["outcome"],
        "requests": Value::Null,
        "requests_kind": Value::Null,
        "tool_calls": Value::Null,
        "tokens": Value::Null,
        "cache_hit_pct": Value::Null,
        "cost_micro_usd": Value::Null,
        "cost_basis": "none",
        "cost_computed_micro_usd": Value::Null,
        "cost_reported_micro_usd": Value::Null,
        "cost_unknown_requests": Value::Null,
        "billing": Value::Null,
    });
    let Some(id) = s["step_run_id"].as_str().and_then(|r| RunId::parse(r).ok()) else {
        return Ok(aus); // Host-Schritt (check): keine Modellkosten.
    };
    let e: std::rc::Rc<Vec<Ereignis>> = cache.schrittlauf(&id)?;
    let modus = billing_modus(&e);
    let projektion = projiziere(&e, Quelle::Live, modus, preise, &BillingEingaben::default());
    let b = projektion.bericht();
    let backend = s["backend"].as_str().unwrap_or("");
    let eingereicht = e.iter().find_map(|x| match &x.payload {
        Payload::TaskSubmitted(_) => Some(x.ts.as_str()),
        _ => None,
    });
    let gestartet = e.iter().find_map(|x| match &x.payload {
        Payload::RunStarted(_) => Some(x.ts.as_str()),
        _ => None,
    });
    aus["startup_ms"] = json!(ms_zwischen(eingereicht, gestartet));
    aus["requests"] = json!(b.anzahl_requests);
    aus["requests_kind"] = json!(if backend == "codex" {
        "turn"
    } else {
        "request"
    });
    aus["tool_calls"] = json!(
        e.iter()
            .filter(|x| matches!(x.payload, Payload::ToolCall(_)))
            .count()
    );
    aus["billing"] = json!(match modus {
        kalnor_ledger::projektion::BillingModus::SubscriptionSeat => "subscription",
        kalnor_ledger::projektion::BillingModus::Local => "local",
        _ => "api",
    });
    let t = b.tokens;
    if b.anzahl_requests > 0 {
        aus["tokens"] = json!({
            "input_new": bekannt_oder_null(t.input_uncached),
            "cache_read": bekannt_oder_null(t.cache_read),
            "cache_write": bekannt_oder_null(t.cache_write),
            "output": bekannt_oder_null(t.output),
            "reasoning": bekannt_oder_null(t.reasoning),
        });
        let teile = [t.input_uncached, t.cache_read, t.cache_write];
        if teile.iter().all(|f| f.unbekannt == 0) {
            let gesamt: u64 = teile.iter().map(|f| f.bekannt).sum();
            if gesamt > 0 {
                aus["cache_hit_pct"] =
                    json!((t.cache_read.bekannt as f64 / gesamt as f64 * 1000.0).round() / 10.0);
            }
        }
    }
    let computed = (b.anzahl_requests > 0 && b.kosten.computed.unbekannt == 0)
        .then_some(b.kosten.computed.bekannt);
    let gemeldet = gemeldete_laufkosten(&e);
    let reported = (gemeldet.unbekannt == 0 && gemeldet.bekannt > 0).then_some(gemeldet.bekannt);
    aus["cost_computed_micro_usd"] = json!(computed);
    aus["cost_reported_micro_usd"] = json!(reported);
    aus["cost_unknown_requests"] = json!(b.kosten.computed.unbekannt);
    match (computed, reported) {
        (Some(c), _) => {
            aus["cost_micro_usd"] = json!(c);
            aus["cost_basis"] = json!("computed");
        }
        (None, Some(r)) => {
            aus["cost_micro_usd"] = json!(r);
            aus["cost_basis"] = json!("reported");
        }
        (None, None) => aus["cost_basis"] = json!("unknown"),
    }
    Ok(aus)
}

/// Kostenblock einer Kette aus den Schritten.
fn kosten_kette(schritte: &[Value]) -> Value {
    let mut api = 0_u64;
    let mut api_unbekannt = false;
    let mut abo = 0_u64;
    let mut abo_luecke = false;
    let (mut abo_n, mut lokal_n, mut unbekannt_n) = (0_u64, 0_u64, 0_u64);
    let (mut computed, mut reported) = (0_u64, 0_u64);
    let (mut probe_n, mut probe_c, mut probe_r) = (0_u64, 0_u64, 0_u64);
    let (mut n_computed, mut n_reported, mut n_unknown, mut n_total) = (0, 0, 0, 0);
    for s in schritte {
        let basis = s["cost_basis"].as_str().unwrap_or("none");
        if basis == "none" {
            continue;
        }
        n_total += 1;
        let wert = s["cost_micro_usd"].as_u64();
        match basis {
            "computed" => n_computed += 1,
            "reported" => n_reported += 1,
            _ => {
                n_unknown += 1;
                unbekannt_n += 1;
            }
        }
        if let Some(c) = s["cost_computed_micro_usd"].as_u64() {
            computed += c;
        }
        if let Some(r) = s["cost_reported_micro_usd"].as_u64() {
            reported += r;
        }
        // Gegenprobe nur ueber Schritte, bei denen beide Werte bekannt sind.
        if let (Some(c), Some(r)) = (
            s["cost_computed_micro_usd"].as_u64(),
            s["cost_reported_micro_usd"].as_u64(),
        ) {
            probe_n += 1;
            probe_c += c;
            probe_r += r;
        }
        match s["billing"].as_str() {
            Some("subscription") => {
                abo_n += 1;
                match wert {
                    Some(w) => abo += w,
                    None => abo_luecke = true,
                }
            }
            Some("local") => lokal_n += 1,
            _ => match wert {
                Some(w) => api += w,
                None => api_unbekannt = true,
            },
        }
    }
    let basis = match (n_total, n_computed, n_reported, n_unknown) {
        (0, ..) => "none",
        (_, _, _, u) if u > 0 => "unknown",
        (n, c, _, _) if c == n => "computed",
        (n, _, r, _) if r == n => "reported",
        _ => "mixed",
    };
    let gesamt = (n_total > 0 && n_unknown == 0).then_some(api + abo);
    let hat_reported = schritte
        .iter()
        .any(|s| s["cost_reported_micro_usd"].as_u64().is_some());
    json!({
        "micro_usd": gesamt,
        "basis": basis,
        "computed_micro_usd": (n_total > 0 && n_computed == n_total).then_some(computed),
        "reported_micro_usd": hat_reported.then_some(reported),
        "cross_check": (probe_n > 0).then(|| json!({
            "steps": probe_n,
            "computed_micro_usd": probe_c,
            "reported_micro_usd": probe_r,
        })),
        "unknown_steps": unbekannt_n,
        "subscription_steps": abo_n,
        "local_steps": lokal_n,
        "api_micro_usd": (n_total > 0).then_some(api),
        "api_unknown": api_unbekannt,
        "subscription_micro_usd": (abo_n > 0 && !abo_luecke).then_some(abo),
    })
}

/// Bericht einer Kette als JSON (Datenmodell des Entwurfs: Kette mit Schritten).
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn die Ereignisse der Kette oder ihrer Schritte nicht geladen werden koennen.
pub fn kette_json(
    ledger: &SqliteLedger,
    run: &RunId,
    preise: &PreisTabelle,
) -> Result<Value, String> {
    kette_json_mit(&LaufCache::neu(ledger), run, preise)
}

/// Wie [`kette_json`], mit geteiltem Ereignis-Cache: jeder Lauf wird einmal geladen.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn Status oder Schritte nicht geladen werden koennen.
pub fn kette_json_mit(
    cache: &LaufCache,
    run: &RunId,
    preise: &PreisTabelle,
) -> Result<Value, String> {
    let st = status_json_mit(cache, run, preise)?;
    let ereignisse = cache.lauf(run)?;
    let beendet = ereignisse.iter().rev().find_map(|e| match &e.payload {
        Payload::RunFinished(_) => Some(e.ts.as_str()),
        _ => None,
    });
    let gestartet = startzeit(&ereignisse);
    let schritte: Vec<Value> = st["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| schritt_json(cache, s, preise))
        .collect::<Result<_, _>>()?;
    let tickets = st["plan"]["document"]["tickets"].as_array();
    let kriterien: Option<u64> = tickets.map(|t| {
        t.iter()
            .map(|x| {
                x.get("criteria")
                    .or_else(|| x.get("kriterien"))
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len) as u64
            })
            .sum()
    });
    let host_ms: u64 = schritte
        .iter()
        .filter(|s| s["step"] == "check")
        .filter_map(|s| s["duration_ms"].as_u64())
        .sum();
    let hat_check = schritte.iter().any(|s| s["step"] == "check");
    let kosten = kosten_kette(&schritte);
    Ok(json!({
        "run_id": st["run_id"],
        "started": gestartet,
        "finished": beendet,
        "wall_ms": ms_zwischen(gestartet, beendet),
        "state": st["state"],
        "status": st["status"],
        "class": st["class"],
        "task": st["task"].as_str().map(|t| kurz(t, AUFTRAG_MAX)),
        "verdict": st["verdict"],
        "repairs": st["ready"]["repairs"],
        "tickets": tickets.map(Vec::len),
        "criteria": kriterien,
        "changed_paths": st["ready"]["changed_paths"].as_array().map(Vec::len),
        "disposition": st["disposition"],
        "host_ms": hat_check.then_some(host_ms),
        "cost": kosten,
        "steps": schritte,
    }))
}

/// Median (Mitte, bei gerader Zahl der ganzzahlige Mittelwert der beiden mittleren Werte).
fn median(sortiert: &[u64]) -> Option<u64> {
    let n = sortiert.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(sortiert[n / 2]),
        _ => Some((sortiert[n / 2 - 1] + sortiert[n / 2]) / 2),
    }
}

/// 80. Perzentil nach dem Nearest-Rank-Verfahren.
fn p80(sortiert: &[u64]) -> Option<u64> {
    let n = sortiert.len();
    if n == 0 {
        return None;
    }
    let rang = (n * 4).div_ceil(5).max(1);
    Some(sortiert[rang - 1])
}

fn lage(werte: &[u64], unbekannt: u64) -> Value {
    let mut s = werte.to_vec();
    s.sort_unstable();
    json!({
        "sum": (!s.is_empty()).then(|| s.iter().sum::<u64>()),
        "median": median(&s),
        "p80": p80(&s),
        "n": s.len(),
        "unknown": unbekannt,
    })
}

/// Eine Auswertungseinheit: ein Schritt (nach Rolle oder Modell) oder eine Kette (nach Urteil).
struct Einheit {
    schluessel: String,
    kette: usize,
    dauer: Option<u64>,
    /// `Some(None)`: Kosten fallen an, sind aber unbekannt; `None`: keine Kosten (Host).
    kosten: Option<Option<u64>>,
    ok: Option<bool>,
    schritte: u64,
}

fn modell_schluessel(s: &Value) -> Option<String> {
    let backend = s["backend"].as_str()?;
    let mut k = backend.to_owned();
    k.push(':');
    k.push_str(s["model"].as_str().unwrap_or("?"));
    if let Some(e) = s["effort"].as_str() {
        k.push('@');
        k.push_str(e);
    }
    Some(k)
}

fn einheiten(ketten: &[Value], nach: &str) -> Vec<Einheit> {
    let mut aus = Vec::new();
    for (i, k) in ketten.iter().enumerate() {
        if nach == "verdict" {
            aus.push(Einheit {
                schluessel: k["verdict"].as_str().unwrap_or("unknown").to_owned(),
                kette: i,
                dauer: k["wall_ms"].as_u64(),
                kosten: (k["cost"]["basis"] != "none").then(|| k["cost"]["micro_usd"].as_u64()),
                ok: None,
                schritte: k["steps"].as_array().map_or(0, Vec::len) as u64,
            });
            continue;
        }
        for s in k["steps"].as_array().into_iter().flatten() {
            let rolle = s["role"].as_str().unwrap_or("unknown");
            let schluessel = match nach {
                "model" => match modell_schluessel(s) {
                    Some(m) => m,
                    None => continue, // Host-Schritt ohne Modell
                },
                // Nur intern (Router-Messwerte): `<rolle>/<modell_schluessel>`.
                "role_model" => match modell_schluessel(s) {
                    Some(m) => format!("{rolle}/{m}"),
                    None => continue, // Host-Schritt ohne Modell
                },
                _ => rolle.to_owned(),
            };
            aus.push(Einheit {
                schluessel,
                kette: i,
                dauer: s["duration_ms"].as_u64(),
                kosten: (s["cost_basis"] != "none").then(|| s["cost_micro_usd"].as_u64()),
                ok: s["outcome"].as_str().map(|o| o == "ok"),
                schritte: 1,
            });
        }
    }
    aus
}

/// Aggregate je Rolle, Modell oder Urteil (`nach`: `role`, `model`, `verdict`). Dazu
/// die nur interne Gruppierung `role_model` (`<rolle>/<modell_schluessel>`, Router-Messwerte);
/// `chain report --by` und der Web-Parameter `by` nehmen sie nicht an.
#[must_use]
pub fn gruppen(ketten: &[Value], nach: &str) -> Vec<Value> {
    let mut je: BTreeMap<String, Vec<Einheit>> = BTreeMap::new();
    for e in einheiten(ketten, nach) {
        je.entry(e.schluessel.clone()).or_default().push(e);
    }
    je.into_iter()
        .map(|(schluessel, liste)| {
            let mut ketten_idx: Vec<usize> = liste.iter().map(|e| e.kette).collect();
            ketten_idx.sort_unstable();
            ketten_idx.dedup();
            let dauern: Vec<u64> = liste.iter().filter_map(|e| e.dauer).collect();
            let dauer_unbekannt = (liste.len() - dauern.len()) as u64;
            let kosten: Vec<u64> = liste.iter().filter_map(|e| e.kosten.flatten()).collect();
            let kosten_unbekannt = liste
                .iter()
                .filter(|e| matches!(e.kosten, Some(None)))
                .count() as u64;
            let mit_ausgang: Vec<bool> = liste.iter().filter_map(|e| e.ok).collect();
            let ok = mit_ausgang.iter().filter(|b| **b).count() as u64;
            let mit_repairs: Vec<u64> = ketten_idx
                .iter()
                .filter_map(|i| ketten[*i]["repairs"].as_u64())
                .collect();
            let repariert = mit_repairs.iter().filter(|r| **r > 0).count() as u64;
            let kriterien: Option<u64> = ketten_idx
                .iter()
                .map(|i| ketten[*i]["criteria"].as_u64())
                .sum();
            let je_kriterium = match (
                kosten_unbekannt,
                kriterien,
                kosten.is_empty(),
                kosten.iter().sum::<u64>(),
            ) {
                (0, Some(k), false, summe) if k > 0 => Some(summe / k),
                _ => None,
            };
            json!({
                "key": schluessel,
                "n_chains": ketten_idx.len(),
                "n_steps": liste.iter().map(|e| e.schritte).sum::<u64>(),
                "duration_ms": lage(&dauern, dauer_unbekannt),
                "cost_micro_usd": lage(&kosten, kosten_unbekannt),
                "ok_rate": verhaeltnis(ok, mit_ausgang.len() as u64),
                "repair_rate": verhaeltnis(repariert, mit_repairs.len() as u64),
                "cost_per_criterion_micro_usd": je_kriterium,
            })
        })
        .collect()
}

/// Summe eines Feldes ueber die Ketten: `null`, sobald ein Summand fehlt; dann stehen
/// die Teilsumme (`<name>_known`) und die Zahl der Ketten ohne Wert (`<name>_unknown_chains`)
/// daneben. Nie still 0.
fn feld_summe(
    ketten: &[Value],
    name: &str,
    wert: impl Fn(&Value) -> Option<u64>,
) -> [(String, Value); 3] {
    let werte: Vec<Option<u64>> = ketten.iter().map(&wert).collect();
    let bekannt: Vec<u64> = werte.iter().flatten().copied().collect();
    let unbekannt = werte.len() - bekannt.len();
    let summe = bekannt.iter().sum::<u64>();
    [
        (
            name.to_owned(),
            if unbekannt == 0 && !bekannt.is_empty() {
                json!(summe)
            } else {
                Value::Null
            },
        ),
        (
            format!("{name}_known"),
            if bekannt.is_empty() {
                Value::Null
            } else {
                json!(summe)
            },
        ),
        (format!("{name}_unknown_chains"), json!(unbekannt)),
    ]
}

/// Summe ueber alle Ketten des Berichts (siehe [`feld_summe`]).
#[must_use]
pub fn summe(ketten: &[Value]) -> Value {
    let mut aus = serde_json::Map::new();
    aus.insert("n_chains".to_owned(), json!(ketten.len()));
    // Kosten: Ketten ohne jede Kostenbasis (`none`) tragen nichts bei.
    let mit_kosten: Vec<Value> = ketten
        .iter()
        .filter(|k| k["cost"]["basis"] != "none")
        .cloned()
        .collect();
    for (name, wert) in feld_summe(ketten, "wall_ms", |k| k["wall_ms"].as_u64())
        .into_iter()
        .chain(feld_summe(&mit_kosten, "cost_micro_usd", |k| {
            k["cost"]["micro_usd"].as_u64()
        }))
        .chain(feld_summe(ketten, "repairs", |k| k["repairs"].as_u64()))
        .chain(feld_summe(ketten, "criteria", |k| k["criteria"].as_u64()))
    {
        aus.insert(name, wert);
    }
    Value::Object(aus)
}

/// Gesamtbericht: Ketten, Summe und optional Gruppen.
#[must_use]
pub fn bericht(ketten: Vec<Value>, nach: Option<&str>) -> Value {
    let groups = nach.map(|n| gruppen(&ketten, n));
    json!({
        "by": nach,
        "totals": summe(&ketten),
        "groups": groups,
        "chains": ketten,
    })
}

/// Voreinstellung fuer `--last` (CLI) und `last` (Web), wenn keine einzelne Kette
/// gewaehlt ist.
pub const LAST_STANDARD: usize = 20;

/// `since`: RFC-3339-Zeit oder Datum `JJJJ-MM-TT` (0 Uhr UTC); sonst `None`.
#[must_use]
pub fn since_parsen(text: &str) -> Option<time::OffsetDateTime> {
    if let Some(t) = zeit(text) {
        return Some(t);
    }
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]").ok()?;
    time::Date::parse(text, &format)
        .ok()
        .map(|d| d.midnight().assume_utc())
}

/// Die letzten `last` Ketten (neueste zuerst), optional ab `since`, als Berichts-JSON.
/// Gemeinsame Auswahl von `kalnor chain report` ohne RUN und der Web-Route
/// `GET /api/chains/report`. Die Kandidaten werden billig bestimmt (nur die
/// `run_started`-Ereignisse der Ketten) und nach Startzeit absteigend geordnet; erst
/// dann wird je Kette geladen. Tolerant: eine Kette, deren Bericht scheitert, wird
/// uebersprungen, ein Lesefehler eines Schrittlaufs ergibt leere Ereignisse.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn die Kettenstarts nicht aus dem Ledger gelesen werden koennen.
pub fn ketten_laden(
    ledger: &SqliteLedger,
    preise: &PreisTabelle,
    since: Option<time::OffsetDateTime>,
    last: usize,
) -> Result<Vec<Value>, String> {
    ketten_auswaehlen(ledger, preise, since, last, false)
}

/// Strenger Ladepfad fuer den Router (`docs/router-spec.md`, Kontextschicht): dieselbe
/// Auswahl wie [`ketten_laden`] ohne `since`, aber jeder Fehler beim Bericht einer Kette
/// und jeder Lesefehler eines verknuepften Schrittlaufs ist ein Fehler. Es gibt keinen
/// Messwert aus unvollstaendigen Daten.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn Kettenstarts, ein Kettenbericht oder ein Schrittlauf nicht gelesen werden koennen.
pub fn ketten_laden_streng(
    ledger: &SqliteLedger,
    preise: &PreisTabelle,
    last: usize,
) -> Result<Vec<Value>, String> {
    ketten_auswaehlen(ledger, preise, None, last, true)
}

fn ketten_auswaehlen(
    ledger: &SqliteLedger,
    preise: &PreisTabelle,
    since: Option<time::OffsetDateTime>,
    last: usize,
    streng: bool,
) -> Result<Vec<Value>, String> {
    let mut kandidaten: Vec<(Option<time::OffsetDateTime>, RunId)> = ledger
        .ketten_starts()
        .map_err(|f| f.to_string())?
        .into_iter()
        .filter_map(|e| RunId::parse(&e.run_id).ok().map(|id| (zeit(&e.ts), id)))
        .collect();
    if let Some(grenze) = since {
        kandidaten.retain(|(t, _)| t.is_none_or(|t| t >= grenze));
    }
    kandidaten.sort_by(|a, b| (b.0, b.1.as_str()).cmp(&(a.0, a.1.as_str())));
    let mut liste = Vec::new();
    for (_, id) in kandidaten {
        if liste.len() >= last {
            break;
        }
        let cache = if streng {
            LaufCache::streng(ledger)
        } else {
            LaufCache::neu(ledger)
        };
        let k = match kette_json_mit(&cache, &id, preise) {
            Ok(k) => k,
            Err(fehler) if streng => return Err(format!("Kette {id}: {fehler}")),
            Err(_) => continue,
        };
        if let Some(grenze) = since
            && k["started"]
                .as_str()
                .and_then(zeit)
                .is_none_or(|t| t < grenze)
        {
            continue;
        }
        liste.push(k);
    }
    Ok(liste)
}

// ---- Text ----

fn sek(ms: Option<u64>) -> String {
    match ms {
        None => "–".to_owned(),
        Some(m) if m < 1000 => format!("{m} ms"),
        Some(m) => format!("{},{} s", zahl_de(m / 1000), (m % 1000) / 100),
    }
}

fn zahl(w: &Value) -> String {
    w.as_u64().map_or_else(|| "–".to_owned(), zahl_de)
}

fn pct(w: &Value) -> String {
    w.as_f64()
        .map_or_else(|| "–".to_owned(), |p| format!("{p:.1} %").replace('.', ","))
}

fn quote(w: &Value) -> String {
    w.as_f64().map_or_else(
        || "–".to_owned(),
        |p| format!("{:.0} %", (p * 100.0).round()),
    )
}

fn betrag(w: &Value) -> String {
    w.as_u64().map_or_else(|| "–".to_owned(), |m| usd(m, false))
}

/// Kostenzeile fuer Kette oder Schritt nach den Regeln von `kosten_text`: Abo mit
/// API-Gegenwert, lokal, sonst Betrag; unbekannt als `–`.
fn kosten_zeile_kette(k: &Value) -> String {
    let c = &k["cost"];
    if c["basis"] == "none" {
        return "–".to_owned();
    }
    let api_bekannt = c["api_micro_usd"].as_u64().unwrap_or(0);
    let api_unbekannt = c["api_unknown"].as_bool().unwrap_or(false);
    let t = kosten_text(&json!({
        "known_micro_usd": api_bekannt,
        "unknown": api_unbekannt,
        "subscription_steps": c["subscription_steps"],
        "local_steps": c["local_steps"],
        "reported_micro_usd": c["subscription_micro_usd"],
    }));
    if api_bekannt == 0 && !api_unbekannt && c["subscription_steps"] == 0 && c["local_steps"] == 0 {
        "–".to_owned()
    } else {
        t
    }
}

fn kosten_zeile_schritt(s: &Value) -> String {
    match s["cost_basis"].as_str() {
        Some("none") | None => return "–".to_owned(),
        _ => {}
    }
    let abo = s["billing"] == "subscription";
    let lokal = s["billing"] == "local";
    let wert = s["cost_micro_usd"].as_u64();
    kosten_text(&json!({
        "known_micro_usd": if abo || lokal { Some(0) } else { wert.or(Some(0)) },
        "unknown": !abo && !lokal && wert.is_none(),
        "billing": s["billing"],
        "reported_micro_usd": if abo { wert } else { None },
    }))
}

pub(super) fn tabelle(zeilen: &[Vec<String>]) -> Vec<String> {
    // Jede Zelle einzeln bereinigen, bevor Zeilen gebaut werden: eingebettete
    // Zeilenumbrueche und Escape-Folgen koennen so keine Zeilen vortaeuschen.
    let zeilen: Vec<Vec<String>> = zeilen
        .iter()
        .map(|z| {
            z.iter()
                .map(|c| crate::terminal::terminal_sicher_zeile(c).into_owned())
                .collect()
        })
        .collect();
    let spalten = zeilen.iter().map(Vec::len).max().unwrap_or(0);
    let breite: Vec<usize> = (0..spalten)
        .map(|i| {
            zeilen
                .iter()
                .filter_map(|z| z.get(i))
                .map(|c| c.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    zeilen
        .iter()
        .map(|z| {
            let mut zeile = String::new();
            for (i, c) in z.iter().enumerate() {
                if i > 0 {
                    zeile.push_str("  ");
                }
                zeile.push_str(c);
                if i + 1 < z.len() {
                    for _ in c.chars().count()..breite[i] {
                        zeile.push(' ');
                    }
                }
            }
            zeile
        })
        .collect()
}

fn urteil_text(k: &Value) -> String {
    let v = k["verdict"].as_str().unwrap_or("-");
    match k["disposition"].as_str() {
        Some("applied") => format!("{v}, übernommen"),
        Some("discarded") => format!("{v}, verworfen"),
        Some("open") => format!("{v}, offen"),
        _ => v.to_owned(),
    }
}

fn rolle_text(s: &Value) -> String {
    let Some(b) = s["backend"].as_str() else {
        return "Host".to_owned();
    };
    let mut t = b.to_owned();
    if let Some(m) = s["model"].as_str() {
        t.push(':');
        t.push_str(m);
    }
    if let Some(e) = s["effort"].as_str() {
        t.push('@');
        t.push_str(e);
    }
    t
}

fn kette_text(k: &Value) -> Vec<String> {
    let mut z = Vec::new();
    z.push(format!(
        "Kette {}: {} ({}), Klasse {}",
        k["run_id"].as_str().unwrap_or("-"),
        k["state"].as_str().unwrap_or("-"),
        urteil_text(k),
        k["class"].as_str().unwrap_or("-")
    ));
    z.push(format!("Auftrag: {}", k["task"].as_str().unwrap_or("-")));
    z.push(format!(
        "Dauer: {}  Host: {}  Reparaturen: {}  Tickets: {}  Kriterien: {}  Geänderte Pfade: {}",
        sek(k["wall_ms"].as_u64()),
        sek(k["host_ms"].as_u64()),
        zahl(&k["repairs"]),
        zahl(&k["tickets"]),
        zahl(&k["criteria"]),
        zahl(&k["changed_paths"]),
    ));
    let basis = match k["cost"]["basis"].as_str() {
        Some("computed") => "berechnet",
        Some("reported") => "gemeldet",
        Some("mixed") => "berechnet und gemeldet gemischt",
        Some("unknown") => "teilweise unbekannt",
        _ => "keine",
    };
    let mut kosten = format!("Kosten: {} (Basis: {basis}", kosten_zeile_kette(k));
    if let (Some(n), Some(c), Some(r)) = (
        k["cost"]["cross_check"]["steps"].as_u64(),
        k["cost"]["cross_check"]["computed_micro_usd"].as_u64(),
        k["cost"]["cross_check"]["reported_micro_usd"].as_u64(),
    ) {
        kosten.push_str(&format!(
            "; Gegenprobe über {n} Schritt(e): gemeldet {} gegen berechnet {}",
            usd(r, false),
            usd(c, false)
        ));
    }
    kosten.push(')');
    z.push(kosten);
    let gesamt = k["wall_ms"].as_u64();
    let mut zeilen = vec![vec![
        "Schritt".to_owned(),
        "Rolle".to_owned(),
        "Dauer".to_owned(),
        "Zeit".to_owned(),
        "Requests".to_owned(),
        "Neu".to_owned(),
        "Cache gel.".to_owned(),
        "Cache gesch.".to_owned(),
        "Ausgabe".to_owned(),
        "Cache".to_owned(),
        "Kosten".to_owned(),
        "Ausgang".to_owned(),
    ]];
    for s in k["steps"].as_array().into_iter().flatten() {
        let anteil = match (s["duration_ms"].as_u64(), gesamt) {
            (Some(d), Some(g)) if g > 0 => format!("{:.0} %", d as f64 / g as f64 * 100.0),
            _ => "–".to_owned(),
        };
        let req = match (s["requests"].as_u64(), s["requests_kind"].as_str()) {
            (Some(n), Some("turn")) => format!("{n} Turn"),
            (Some(n), _) => n.to_string(),
            _ => "–".to_owned(),
        };
        zeilen.push(vec![
            format!("{} #{}", s["step"].as_str().unwrap_or("-"), s["attempt"]),
            rolle_text(s),
            sek(s["duration_ms"].as_u64()),
            anteil,
            req,
            zahl(&s["tokens"]["input_new"]),
            zahl(&s["tokens"]["cache_read"]),
            zahl(&s["tokens"]["cache_write"]),
            zahl(&s["tokens"]["output"]),
            pct(&s["cache_hit_pct"]),
            kosten_zeile_schritt(s),
            s["outcome"].as_str().unwrap_or("läuft/offen").to_owned(),
        ]);
    }
    z.extend(tabelle(&zeilen));
    if k["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|s| s["requests_kind"] == "turn")
    {
        z.push(
            "Hinweis: Ein Turn ist ein Codex-Aggregat mit mehreren Modellaufrufen, kein einzelner Request."
                .to_owned(),
        );
    }
    z
}

fn gruppen_text(by: &str, gruppen: &[Value]) -> Vec<String> {
    let kopf = match by {
        "role" => "Rolle",
        "model" => "Modell",
        _ => "Urteil",
    };
    let mut zeilen = vec![vec![
        kopf.to_owned(),
        "Ketten".to_owned(),
        "Schritte".to_owned(),
        "Dauer Σ".to_owned(),
        "Dauer Median".to_owned(),
        "Dauer p80".to_owned(),
        "Kosten Σ".to_owned(),
        "Kosten Median".to_owned(),
        "Kosten p80".to_owned(),
        "OK-Rate".to_owned(),
        "Reparatur-Rate".to_owned(),
        "je Kriterium".to_owned(),
    ]];
    for g in gruppen {
        let d = &g["duration_ms"];
        let c = &g["cost_micro_usd"];
        let cu = c["unknown"].as_u64().unwrap_or(0);
        let ksum = match (c["sum"].as_u64(), cu) {
            (None, _) => "–".to_owned(),
            (Some(s), 0) => usd(s, false),
            (Some(s), _) => usd(s, true),
        };
        zeilen.push(vec![
            crate::terminal::terminal_sicher_zeile(g["key"].as_str().unwrap_or("-")).into_owned(),
            zahl(&g["n_chains"]),
            zahl(&g["n_steps"]),
            match (d["sum"].as_u64(), d["unknown"].as_u64().unwrap_or(0)) {
                (Some(m), 0) => sek(Some(m)),
                (Some(m), _) => format!("≥ {}", sek(Some(m))),
                (None, _) => "–".to_owned(),
            },
            sek(d["median"].as_u64()),
            sek(d["p80"].as_u64()),
            ksum,
            betrag(&c["median"]),
            betrag(&c["p80"]),
            quote(&g["ok_rate"]),
            quote(&g["repair_rate"]),
            betrag(&g["cost_per_criterion_micro_usd"]),
        ]);
    }
    tabelle(&zeilen)
}

/// Summenwert fuer den Text: Betrag, `≥ Teilsumme (n unbekannt)` oder `–`.
fn summe_text(t: &Value, name: &str, fmt: impl Fn(u64) -> String) -> String {
    if let Some(w) = t[name].as_u64() {
        return fmt(w);
    }
    match t[format!("{name}_known")].as_u64() {
        Some(k) => format!(
            "≥ {} ({} Ketten unbekannt)",
            fmt(k),
            t[format!("{name}_unknown_chains")]
        ),
        None => "–".to_owned(),
    }
}

/// Deutsche Textform des Gesamtberichts. Modellnahe Felder (Auftrag, Modellnamen)
/// laufen durch `terminal_sicher_zeile`, der Rest durch `terminal_sicher`.
#[must_use]
pub fn bericht_text(b: &Value) -> String {
    let ketten = b["chains"].as_array().cloned().unwrap_or_default();
    let mut z: Vec<String> = Vec::new();
    if ketten.len() == 1 && b["by"].is_null() {
        z.extend(kette_text(&ketten[0]));
    } else if ketten.is_empty() {
        z.push("Keine Ketten.".to_owned());
    } else {
        let mut zeilen = vec![vec![
            "Kette".to_owned(),
            "Start".to_owned(),
            "Urteil".to_owned(),
            "Dauer".to_owned(),
            "Reparaturen".to_owned(),
            "Kosten".to_owned(),
        ]];
        for k in &ketten {
            zeilen.push(vec![
                k["run_id"].as_str().unwrap_or("-").to_owned(),
                k["started"].as_str().unwrap_or("-").to_owned(),
                urteil_text(k),
                sek(k["wall_ms"].as_u64()),
                zahl(&k["repairs"]),
                kosten_zeile_kette(k),
            ]);
        }
        z.extend(tabelle(&zeilen));
        let t = &b["totals"];
        z.push(format!(
            "Summe: {} Ketten, Dauer {}, Kosten {}, Reparaturen {}, Kriterien {}",
            zahl(&t["n_chains"]),
            summe_text(t, "wall_ms", |m| sek(Some(m))),
            summe_text(t, "cost_micro_usd", |m| usd(m, false)),
            summe_text(t, "repairs", zahl_de),
            summe_text(t, "criteria", zahl_de),
        ));
    }
    if let (Some(by), Some(g)) = (b["by"].as_str(), b["groups"].as_array()) {
        z.push(String::new());
        z.push(format!("Auswertung nach {by}:"));
        z.extend(gruppen_text(by, g));
    }
    // Zeilen mit fremdem Text (Auftrag, Modellnamen) einzeln bereinigen; die Tabellen
    // sind zellenweise schon bereinigt.
    z.iter()
        .map(|l| crate::terminal::terminal_sicher_zeile(l).into_owned())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_und_p80_nearest_rank() {
        assert_eq!(median(&[]), None);
        assert_eq!(median(&[5]), Some(5));
        assert_eq!(median(&[1, 3]), Some(2));
        assert_eq!(median(&[1, 2, 9]), Some(2));
        assert_eq!(p80(&[]), None);
        assert_eq!(p80(&[7]), Some(7));
        assert_eq!(p80(&[1, 2, 3, 4, 5]), Some(4));
        assert_eq!(p80(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]), Some(8));
    }

    #[test]
    fn sek_und_verhaeltnis() {
        assert_eq!(sek(None), "–");
        assert_eq!(sek(Some(70)), "70 ms");
        assert_eq!(sek(Some(18_200)), "18,2 s");
        assert_eq!(verhaeltnis(0, 0), Value::Null);
        assert_eq!(verhaeltnis(1, 3), json!(0.333));
    }

    fn schritt(rolle: &str, backend: Option<&str>, kosten: Option<u64>) -> Value {
        json!({
            "role": rolle,
            "step": rolle,
            "backend": backend,
            "model": backend.map(|_| "claude-sonnet-5-5"),
            "effort": backend.map(|_| "medium"),
            "outcome": "ok",
            "duration_ms": 10,
            "cost_basis": match (backend, kosten) {
                (None, _) => "none",
                (Some(_), Some(_)) => "computed",
                (Some(_), None) => "unknown",
            },
            "cost_micro_usd": kosten,
        })
    }

    #[test]
    fn gruppierung_role_model_kombiniert_rolle_und_modellschluessel() {
        let ketten = vec![
            json!({"verdict": "pass", "repairs": 0, "criteria": 3, "wall_ms": 1,
            "cost": {"basis": "computed", "micro_usd": 1},
            "steps": [
                schritt("implement", Some("claude"), Some(100)),
                schritt("check", None, None),
                schritt("repair", Some("claude"), Some(70)),
            ]}),
            json!({"verdict": "pass", "repairs": 0, "criteria": 3, "wall_ms": 1,
            "cost": {"basis": "unknown", "micro_usd": null},
            "steps": [
                schritt("implement", Some("claude"), Some(300)),
                schritt("implement", Some("claude"), None),
            ]}),
        ];
        let g = gruppen(&ketten, "role_model");
        let schluessel: Vec<&str> = g.iter().filter_map(|x| x["key"].as_str()).collect();
        // Host-Schritte ohne Modell entfallen; die Rolle bleibt Teil des Schluessels.
        assert_eq!(
            schluessel,
            [
                "implement/claude:claude-sonnet-5-5@medium",
                "repair/claude:claude-sonnet-5-5@medium"
            ]
        );
        let kosten = &g[0]["cost_micro_usd"];
        assert_eq!(kosten["n"], json!(2));
        assert_eq!(kosten["unknown"], json!(1));
        assert_eq!(kosten["median"], json!(200));
        assert_eq!(kosten["p80"], json!(300));
        // Die bestehenden Gruppierungen bleiben unveraendert.
        let nach_rolle: Vec<Value> = gruppen(&ketten, "role");
        assert!(nach_rolle.iter().any(|x| x["key"] == "check"));
        let nach_modell = gruppen(&ketten, "model");
        assert_eq!(nach_modell.len(), 1);
        assert_eq!(nach_modell[0]["key"], "claude:claude-sonnet-5-5@medium");
    }
}
