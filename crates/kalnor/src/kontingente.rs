//! Gemeinsame, synchrone Kontingent-Abfrage fuer CLI und Arbeitsflaeche.
//!
//! Antworten werden 60 Sekunden im Prozess gehalten; einzelne Quellen werden
//! mit einem Zeitlimit von 10 Sekunden abgefragt. Zugangsdaten bleiben lokal.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protokoll::ereignis::{NeuesEreignis, QuotaArt, QuotaBeobachtet};
use kalnor_protokoll::{Payload, RunId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const CACHE_TTL: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Obergrenze einer vollen Abfrage in [`Kontingente::laden`]: die Anbieter und
/// MCP-Dienste laufen nacheinander (deepseek, kimi, fal, tripo3d je [`REQUEST_TIMEOUT`],
/// `codex app-server` mit [`crate::kontingente_codex::FRIST`], `agy /usage` mit
/// [`crate::einstellungen::sonde::Sondenart::AgyUsage`]), dazu 10 s Reserve fuer den
/// Claude-Snapshot aus dem Ledger und die lokalen Server (je 1 s, parallel). Wer auf `laden`
/// wartet, etwa der Kettenstart im Modus auto, rechnet mit dieser Zeit.
pub const LADEN_OBERGRENZE: Duration = Duration::from_secs(
    4 * REQUEST_TIMEOUT.as_secs()
        + crate::kontingente_codex::FRIST.as_secs()
        + crate::einstellungen::sonde::Sondenart::AgyUsage
            .frist()
            .as_secs()
        + 10,
);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct KontingenteSnapshot {
    pub observed_at: u64,
    pub backends: Vec<BackendKontingent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<BackendKontingent>,
    /// Hinweise zur Abfrage, z. B. wenn eine Beobachtung nicht gespeichert werden konnte. Die
    /// Werte oben gelten trotzdem; leer wird das Feld nicht ausgegeben.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hinweise: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BackendKontingent {
    pub backend: String,
    pub status: String,
    pub kind: String,
    pub values: Value,
    pub source: String,
    pub observed_at: Option<u64>,
    pub age_seconds: Option<u64>,
    pub error: Option<String>,
}

#[derive(Debug)]
pub enum KontingenteFehler {
    Ledger(kalnor_ledger::EventStoreFehler),
    /// Datenordner oder Ledger liessen sich nicht anlegen oder oeffnen (Grund ohne Geheimnisse).
    Oeffnen(String),
    RunId(kalnor_protokoll::RunIdFehler),
    Mutex,
}

impl std::fmt::Display for KontingenteFehler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ledger(fehler) => write!(
                f,
                "Kontingent-Beobachtung konnte nicht gespeichert werden: {}",
                grund_text(&fehler.to_string())
            ),
            Self::Oeffnen(grund) => write!(
                f,
                "Ledger fuer Kontingente nicht verfuegbar: {}",
                grund_text(grund)
            ),
            Self::RunId(_) => {
                f.write_str("Kontingent-Beobachtung konnte nicht protokolliert werden")
            }
            Self::Mutex => f.write_str("Kontingent-Cache ist nicht verfuegbar"),
        }
    }
}
impl std::error::Error for KontingenteFehler {}

/// Grund fuer Hinweise und Fehlermeldungen: einzeilig, ohne Geheimnisse, begrenzt.
fn grund_text(roh: &str) -> String {
    let gefiltert = kalnor_geheimnis::filtern(roh);
    let einzeilig: String = gefiltert.split_whitespace().collect::<Vec<_>>().join(" ");
    einzeilig.chars().take(300).collect()
}

#[derive(Clone)]
struct CacheEintrag {
    snapshot: KontingenteSnapshot,
    inserted: Instant,
}

/// Prozessweiter Cache und Abfrageschicht. Ein `Kontingente`-Wert wird von
/// CLI und Web gemeinsam gehalten.
pub struct Kontingente {
    daten: PathBuf,
    cache: Mutex<Option<CacheEintrag>>,
}

impl Kontingente {
    #[must_use]
    pub fn neu(daten: PathBuf) -> Self {
        Self {
            daten,
            cache: Mutex::new(None),
        }
    }

    /// Liefert einen Snapshot; `refresh` fordert sofortige Abfragen an, mit einem Zeitlimit von 10 Sekunden je Anbieter.
    pub fn laden(&self, refresh: bool) -> Result<KontingenteSnapshot, KontingenteFehler> {
        let mut guard = self.cache.lock().map_err(|_| KontingenteFehler::Mutex)?;
        if !refresh
            && guard
                .as_ref()
                .is_some_and(|entry| entry.inserted.elapsed() < CACHE_TTL)
        {
            return Ok(guard
                .as_ref()
                .map(|entry| aktualisiere_snapshot(entry.snapshot.clone()))
                .unwrap_or_else(leer));
        }
        let ledger = ledger_zum_schreiben(&self.daten)?;
        let mut backends = Vec::new();
        let mut hinweise = Vec::new();
        let observation_run = RunId::neu().map_err(KontingenteFehler::RunId)?;
        for backend in backend_namen() {
            {
                let result = match backend {
                    name if balance_art(name).is_some() => fetch_balance(name),
                    name if ist_anbieter(name) => Err("Keine Guthabenabfrage"),
                    "codex" => self.codex_snapshot(&ledger),
                    "claude" => self.claude_snapshot(&ledger),
                    "agy" => self.agy_snapshot(&ledger),
                    _ => fetch_local(),
                };
                let item = result.unwrap_or_else(|error| unknown(backend, error));
                // Ein Speicherfehler leert die Anzeige nicht: die Werte bleiben, der Grund
                // steht als Hinweis im Snapshot (nie still).
                if let Err(fehler) = self.protokolliere(&ledger, &observation_run, &item) {
                    hinweise.push(format!("{backend}: {fehler}"));
                }
                backends.push(item);
            }
        }
        let mut services = Vec::new();
        for (service, env_var) in [("fal", "FAL_AI"), ("tripo3d", "BLENDERMCP_TRIPO_API_KEY")] {
            let Some(key) = crate::konfig::dienst_schluessel(env_var) else {
                continue;
            };
            kalnor_geheimnis::aktiven_schluessel_merken(env_var, &key);
            let item = fetch_service_balance(service, &key)
                .unwrap_or_else(|error| unknown_owned(service, "balance", error));
            if let Err(fehler) = self.protokolliere(&ledger, &observation_run, &item) {
                hinweise.push(format!("{service}: {fehler}"));
            }
            services.push(item);
        }
        let now = unix_now();
        for item in backends.iter_mut().chain(services.iter_mut()) {
            item.age_seconds = item.observed_at.map(|ts| now.saturating_sub(ts));
        }
        let snapshot = aktualisiere_snapshot(KontingenteSnapshot {
            observed_at: now,
            backends,
            services,
            hinweise,
        });
        *guard = Some(CacheEintrag {
            snapshot: snapshot.clone(),
            inserted: Instant::now(),
        });
        Ok(snapshot)
    }

    /// Cache-only-Zugriff fuer Ansichten, die keine Live-Abfrage ausloesen.
    #[must_use]
    pub fn cache(&self) -> KontingenteSnapshot {
        self.cache
            .lock()
            .ok()
            .and_then(|entry| {
                entry
                    .as_ref()
                    .map(|entry| aktualisiere_snapshot(entry.snapshot.clone()))
            })
            .unwrap_or_else(leer)
    }

    fn protokolliere(
        &self,
        ledger: &SqliteLedger,
        run_id: &RunId,
        item: &BackendKontingent,
    ) -> Result<(), KontingenteFehler> {
        beobachtung_protokollieren(ledger, run_id, item)
    }

    fn codex_snapshot(&self, ledger: &SqliteLedger) -> Result<BackendKontingent, &'static str> {
        let live = crate::kontingente_codex::abfragen(
            &crate::codex::codex_programm(),
            crate::kontingente_codex::FRIST,
        )
        .ok()
        .map(|values| (values, unix_now(), "codex_app_server"));
        let session_data = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".codex")))
            .and_then(|home| latest_rate_limits(&home.join("sessions")))
            .map(|(values, timestamp)| (values, timestamp, "codex_session"));
        let ledger_data = latest_codex_ledger(ledger)
            .map(|(values, timestamp)| (values, timestamp, "codex_exec_json"));
        let newest = match (live, session_data, ledger_data) {
            (Some(live), _, _) => live,
            (None, Some(session), Some(event)) => {
                if session.1 >= event.1 {
                    session
                } else {
                    event
                }
            }
            (None, Some(session), None) => session,
            (None, None, Some(event)) => event,
            (None, None, None) => return Err("Keine Codex-Kontingentmeldung gefunden"),
        };
        let used = hoechste_auslastung(&newest.0);
        let mut status = if used.is_some_and(|used| used > 800) {
            "low"
        } else {
            "ok"
        };
        let mut values = newest.0;
        let mut observed_at = newest.1;
        // Eine spaetere Nutzungslimit-Rueckweisung (Strom: error/turn.failed) gewinnt;
        // die Meldung nennt keine verwertbare Zeit, ein bekanntes Fenster-Reset hilft.
        if let Some(rejected_at) = latest_codex_rejection(ledger)
            && rejected_at >= observed_at
        {
            status = "exhausted";
            observed_at = rejected_at;
            let reset = ["/primary/resets_at", "/secondary/resets_at"]
                .iter()
                .filter_map(|p| values.pointer(p).and_then(Value::as_u64))
                .filter(|reset| *reset > rejected_at)
                .max();
            values["windows"] =
                json!([{"status": "rejected", "resets_at": reset, "observed_at": rejected_at}]);
        }
        Ok(BackendKontingent {
            backend: "codex".to_owned(),
            status: status.to_owned(),
            kind: "window".to_owned(),
            values,
            source: newest.2.to_owned(),
            observed_at: Some(observed_at),
            age_seconds: None,
            error: None,
        })
    }

    fn claude_snapshot(&self, ledger: &SqliteLedger) -> Result<BackendKontingent, &'static str> {
        let ids = ledger
            .lauf_ids()
            .map_err(|_| "Claude-Ledger nicht verfuegbar")?;
        let mut latest_by_window: std::collections::BTreeMap<String, (u64, Value, bool)> =
            std::collections::BTreeMap::new();
        let mut latest_at = 0_u64;
        let mut latest_source = "ledger";
        let mut merke =
            |key: String, at: u64, value: Value, rejected: bool, source: &'static str| {
                if latest_by_window
                    .get(&key)
                    .is_none_or(|(old, _, _)| at >= *old)
                {
                    latest_by_window.insert(key, (at, value, rejected));
                }
                if at >= latest_at {
                    latest_at = at;
                    latest_source = source;
                }
            };
        for id in ids {
            if let Ok(events) = ledger.ereignisse(&id) {
                for event in events {
                    match event.payload {
                        Payload::RateLimit(rate) => {
                            let observed_at = parse_timestamp(&event.ts).unwrap_or(0);
                            let rejected = matches!(
                                rate.status,
                                kalnor_protokoll::ereignis::RatenlimitStatus::Rejected
                            );
                            let key = rate.window.bekannt().cloned().unwrap_or_default();
                            let value = json!({"status": format!("{:?}", rate.status).to_ascii_lowercase(), "window": key, "utilization": rate.utilization.bekannt().map_or(json!("unknown"), |v| json!(v)), "resets_at": rate.resets_at.bekannt().map_or(json!("unknown"), |v| json!(v)), "observed_at": observed_at});
                            merke(key, observed_at, value, rejected, "ledger");
                        }
                        Payload::QuotaObserved(quota)
                            if quota.backend == "claude" && quota.source == "claude_statusline" =>
                        {
                            for fenster in quota
                                .values
                                .get("windows")
                                .and_then(Value::as_array)
                                .into_iter()
                                .flatten()
                            {
                                let Some(key) = fenster.get("window").and_then(Value::as_str)
                                else {
                                    continue;
                                };
                                let rejected = fenster.get("status").and_then(Value::as_str)
                                    == Some("rejected");
                                let mut value = fenster.clone();
                                value["observed_at"] = json!(quota.observed_at);
                                merke(
                                    key.to_owned(),
                                    quota.observed_at,
                                    value,
                                    rejected,
                                    "claude_statusline",
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if latest_by_window.is_empty() {
            return Err("Keine Claude-Kontingentmeldung gefunden");
        }
        // Nur die juengste Meldung je Fenster zaehlt: danach erlaubt = nicht mehr erschoepft.
        let exhausted = latest_by_window.values().any(|(_, _, rejected)| *rejected);
        let windows: Vec<Value> = latest_by_window.into_values().map(|(_, v, _)| v).collect();
        let values = json!({"windows": windows});
        let status = if exhausted { "exhausted" } else { "ok" };
        Ok(BackendKontingent {
            backend: "claude".to_owned(),
            status: status.to_owned(),
            kind: "window".to_owned(),
            values,
            source: latest_source.to_owned(),
            observed_at: Some(latest_at),
            age_seconds: None,
            error: None,
        })
    }

    fn agy_snapshot(&self, ledger: &SqliteLedger) -> Result<BackendKontingent, &'static str> {
        if let Some(values) = agy_usage_live() {
            let status = agy_status_aus_werten(&values);
            return Ok(BackendKontingent {
                backend: "agy".to_owned(),
                status: status.to_owned(),
                kind: "window".to_owned(),
                values,
                source: "agy_usage".to_owned(),
                observed_at: Some(unix_now()),
                age_seconds: None,
                error: None,
            });
        }
        let ids = ledger
            .lauf_ids()
            .map_err(|_| "Agy-Ledger nicht verfuegbar")?;
        let mut latest_by_window: std::collections::BTreeMap<String, (u64, Value, bool)> =
            std::collections::BTreeMap::new();
        let mut latest_at = 0_u64;
        let mut latest_source = "ledger";
        let mut latest_buckets: Option<(u64, Value, String)> = None;
        let mut merke =
            |key: String, at: u64, value: Value, rejected: bool, source: &'static str| {
                if latest_by_window
                    .get(&key)
                    .is_none_or(|(old, _, _)| at >= *old)
                {
                    latest_by_window.insert(key, (at, value, rejected));
                }
                if at >= latest_at {
                    latest_at = at;
                    latest_source = source;
                }
            };
        for id in ids {
            let Ok(events) = ledger.ereignisse(&id) else {
                continue;
            };
            let is_agy = events
                .iter()
                .any(|e| matches!(&e.payload, Payload::RunStarted(s) if s.backend == "agy"));
            for event in events {
                match event.payload {
                    Payload::RateLimit(rate) if is_agy => {
                        let observed_at = parse_timestamp(&event.ts).unwrap_or(0);
                        let rejected = matches!(
                            rate.status,
                            kalnor_protokoll::ereignis::RatenlimitStatus::Rejected
                        );
                        let key = rate.window.bekannt().cloned().unwrap_or_default();
                        let value = json!({"status": format!("{:?}", rate.status).to_ascii_lowercase(), "window": key, "utilization": rate.utilization.bekannt().map_or(json!("unknown"), |v| json!(v)), "resets_at": rate.resets_at.bekannt().map_or(json!("unknown"), |v| json!(v)), "observed_at": observed_at});
                        merke(key, observed_at, value, rejected, "ledger");
                    }
                    Payload::QuotaObserved(quota) if quota.backend == "agy" => {
                        if let Some(buckets) = quota.values.get("buckets").and_then(Value::as_array)
                            && !buckets.is_empty()
                            && latest_buckets
                                .as_ref()
                                .is_none_or(|(old, _, _)| quota.observed_at >= *old)
                        {
                            latest_buckets =
                                Some((quota.observed_at, quota.values.clone(), quota.source));
                        }
                        for fenster in quota
                            .values
                            .get("windows")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                        {
                            let Some(key) = fenster.get("window").and_then(Value::as_str) else {
                                continue;
                            };
                            let rejected =
                                fenster.get("status").and_then(Value::as_str) == Some("rejected");
                            let mut value = fenster.clone();
                            value["observed_at"] = json!(quota.observed_at);
                            merke(key.to_owned(), quota.observed_at, value, rejected, "ledger");
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some((observed_at, values, source)) = latest_buckets
            && (latest_by_window.is_empty() || observed_at >= latest_at)
        {
            let status = agy_status_aus_werten(&values);
            return Ok(BackendKontingent {
                backend: "agy".to_owned(),
                status: status.to_owned(),
                kind: "window".to_owned(),
                values,
                source,
                observed_at: Some(observed_at),
                age_seconds: None,
                error: None,
            });
        }
        if latest_by_window.is_empty() {
            return Err("Keine Agy-Kontingentmeldung gefunden");
        }
        let exhausted = latest_by_window.values().any(|(_, _, rejected)| *rejected);
        let windows: Vec<Value> = latest_by_window.into_values().map(|(_, v, _)| v).collect();
        let values = json!({"windows": windows});
        let status = if exhausted { "exhausted" } else { "ok" };
        Ok(BackendKontingent {
            backend: "agy".to_owned(),
            status: status.to_owned(),
            kind: "window".to_owned(),
            values,
            source: latest_source.to_owned(),
            observed_at: Some(latest_at),
            age_seconds: None,
            error: None,
        })
    }
}

fn agy_status_aus_werten(values: &Value) -> &'static str {
    let used = hoechste_auslastung(values);
    if used.is_some_and(|v| v >= 1000) {
        "exhausted"
    } else if used.is_some_and(|v| v > 800) {
        "low"
    } else {
        "ok"
    }
}

fn agy_usage_live() -> Option<Value> {
    let ausgabe = crate::einstellungen::sonde::ausfuehren(
        crate::einstellungen::sonde::Sondenart::AgyUsage,
        &crate::agy::agy_programm(),
        None,
        None,
    )
    .ok()?;
    parse_agy_usage_stream(&ausgabe.stdout)
}

/// Parst die JSONL-Ausgabe von `agy -p /usage --output-format stream-json` in das
/// normalisierte `buckets`-Format ohne Gleitkommazahlen.
fn parse_agy_usage_stream(stdout: &str) -> Option<Value> {
    let mut parsed_buckets: Option<Vec<Value>> = None;
    for zeile in stdout.lines() {
        let zeile = zeile.trim();
        if !zeile.starts_with('{') {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(zeile) else {
            continue;
        };
        let is_result = obj.get("event").and_then(Value::as_str) == Some("command_result")
            || obj.get("type").and_then(Value::as_str) == Some("command_result");
        if !is_result {
            continue;
        }
        let Some(cmd) = obj
            .get("command")
            .or_else(|| obj.pointer("/result/command"))
        else {
            continue;
        };
        if cmd.get("name").and_then(Value::as_str) != Some("usage") {
            continue;
        }
        let Some(groups) = cmd.pointer("/data/groups").and_then(Value::as_array) else {
            continue;
        };
        let mut buckets = Vec::new();
        for group in groups {
            let group_name = group
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(raw_buckets) = group.get("buckets").and_then(Value::as_array) else {
                continue;
            };
            let mut primary: Option<Value> = None;
            let mut secondary: Option<Value> = None;
            let mut first_id: Option<&str> = None;
            for b in raw_buckets {
                let bid = b.get("id").and_then(Value::as_str);
                if first_id.is_none() {
                    first_id = bid;
                }
                let window = b.get("window").and_then(Value::as_str);
                let role = if window == Some("5h") || bid.is_some_and(|s| s.ends_with("-5h")) {
                    Some(("primary", 300_u64))
                } else if window == Some("weekly") || bid.is_some_and(|s| s.ends_with("-weekly")) {
                    Some(("secondary", 10080_u64))
                } else {
                    None
                };
                let Some((role_name, window_minutes)) = role else {
                    continue;
                };
                let Some(rem) = b.get("remaining_fraction").and_then(Value::as_f64) else {
                    continue;
                };
                if !rem.is_finite() {
                    continue;
                }
                let used_per_mille = ((1.0 - rem.clamp(0.0, 1.0)) * 1000.0).round() as u64;
                let mut fenster = serde_json::Map::new();
                fenster.insert("used_per_mille".to_owned(), json!(used_per_mille));
                fenster.insert("window_minutes".to_owned(), json!(window_minutes));
                if let Some(ts) = b
                    .get("reset_time")
                    .and_then(Value::as_str)
                    .and_then(parse_timestamp)
                    .filter(|ts| *ts > 0)
                {
                    fenster.insert("resets_at".to_owned(), json!(ts));
                }
                let slot = Value::Object(fenster);
                if role_name == "primary" {
                    primary = Some(slot);
                } else {
                    secondary = Some(slot);
                }
            }
            if primary.is_none() && secondary.is_none() {
                continue;
            }
            let slug = first_id
                .and_then(|s| s.split('-').next())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    group_name
                        .unwrap_or("agy")
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() {
                                c.to_ascii_lowercase()
                            } else {
                                '_'
                            }
                        })
                        .collect::<String>()
                });
            let mut topf = serde_json::Map::new();
            topf.insert("id".to_owned(), json!(slug));
            if let Some(name) = group_name {
                topf.insert("name".to_owned(), json!(name));
            }
            if let Some(p) = primary {
                topf.insert("primary".to_owned(), p);
            }
            if let Some(s) = secondary {
                topf.insert("secondary".to_owned(), s);
            }
            buckets.push(Value::Object(topf));
        }
        if !buckets.is_empty() {
            parsed_buckets = Some(buckets);
        }
    }
    parsed_buckets.map(|buckets| json!({ "buckets": buckets }))
}

/// Hoechste Auslastung (Promille) ueber Hauptfenster und alle Toepfe.
fn hoechste_auslastung(values: &Value) -> Option<u64> {
    fenster_liste(values, unix_now(), false).into_iter().max()
}

/// Auslastungen (Promille) aller Fenster; mit `nur_gueltige` ohne bereits
/// zurueckgesetzte (Reset verstrichen).
fn fenster_liste(values: &Value, now: u64, nur_gueltige: bool) -> Vec<u64> {
    let mut alle: Vec<&Value> = Vec::new();
    for pointer in ["/primary", "/secondary"] {
        alle.extend(values.pointer(pointer));
    }
    for topf in values
        .get("buckets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for key in ["primary", "secondary"] {
            alle.extend(topf.get(key));
        }
    }
    alle.extend(
        values
            .get("windows")
            .and_then(Value::as_array)
            .into_iter()
            .flatten(),
    );
    alle.into_iter()
        .filter(|fenster| {
            !(nur_gueltige
                && fenster
                    .get("resets_at")
                    .and_then(Value::as_u64)
                    .is_some_and(|reset| reset <= now))
        })
        .filter_map(|fenster| {
            fenster
                .get("used_per_mille")
                .or_else(|| fenster.get("utilization"))
                .and_then(Value::as_u64)
        })
        .collect()
}

/// Quelle der Statuszeilen-Beobachtung.
const STATUSLINE_QUELLE: &str = "claude_statusline";

/// Verarbeitet das JSON, das Claude Code einem statusLine-Kommando auf stdin
/// gibt: schreibt (hoechstens einmal je 60 s) eine Beobachtung ins Ledger und
/// liefert die Statuszeile. Scheitert nie; Fehler fuehren nur zur Zeile ohne
/// Beobachtung.
#[must_use]
pub fn statuszeile(eingabe: &str, daten: Option<&Path>) -> String {
    let (text, fenster) = crate::statusline::darstellen(eingabe);
    if let Some(daten) = daten
        && !fenster.is_empty()
    {
        let _ = statuszeile_protokollieren(daten, fenster);
    }
    text
}

fn statuszeile_protokollieren(daten: &Path, fenster: Vec<Value>) -> Result<(), ()> {
    let marke = daten.join("statusline.stamp");
    let alt = fs::metadata(&marke)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|zeit| zeit.elapsed().ok());
    if alt.is_some_and(|alter| alter < CACHE_TTL) {
        return Ok(());
    }
    fs::create_dir_all(daten).map_err(|_| ())?;
    let run = fs::read_to_string(&marke)
        .ok()
        .and_then(|text| RunId::parse(text.trim()).ok())
        .map_or_else(|| RunId::neu().map_err(|_| ()), Ok)?;
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).map_err(|_| ())?;
    let jetzt = unix_now();
    let fenster: Vec<Value> = fenster
        .into_iter()
        .map(|mut f| {
            f["observed_at"] = json!(jetzt);
            f
        })
        .collect();
    let ereignis = NeuesEreignis {
        schema_version: 0,
        ts: timestamp(),
        actor_id: "kalnor-statusline".to_owned(),
        payload: Payload::QuotaObserved(QuotaBeobachtet {
            backend: "claude".to_owned(),
            kind: QuotaArt::Window,
            values: json!({ "windows": fenster }),
            source: STATUSLINE_QUELLE.to_owned(),
            observed_at: jetzt,
        }),
    };
    ledger.anhaengen(&run, &ereignis).map_err(|_| ())?;
    fs::write(&marke, run.to_string()).map_err(|_| ())
}

/// Haengt eine Beobachtung als `quota_observed` an das Ledger. Ein Batch verwendet eine neue,
/// zustandslose Systemlauf-ID.
fn beobachtung_protokollieren(
    ledger: &SqliteLedger,
    run_id: &RunId,
    item: &BackendKontingent,
) -> Result<(), KontingenteFehler> {
    let observed = item.observed_at.unwrap_or_else(unix_now);
    let kind = if item.kind == "window" {
        QuotaArt::Window
    } else {
        QuotaArt::Balance
    };
    let payload = QuotaBeobachtet {
        backend: item.backend.clone(),
        kind,
        values: item.values.clone(),
        source: item.source.clone(),
        observed_at: observed,
    };
    let event = NeuesEreignis {
        schema_version: 0,
        ts: timestamp(),
        actor_id: "kalnor-quota".to_owned(),
        payload: Payload::QuotaObserved(payload),
    };
    ledger
        .anhaengen(run_id, &event)
        .map_err(KontingenteFehler::Ledger)?;
    Ok(())
}

/// Oeffnet (und legt an) das Ledger im Datenordner mit den Rechten 0700 und 0600.
fn ledger_zum_schreiben(daten: &Path) -> Result<Arc<SqliteLedger>, KontingenteFehler> {
    std::fs::create_dir_all(daten)
        .map_err(|e| KontingenteFehler::Oeffnen(format!("Datenordner: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(daten, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| KontingenteFehler::Oeffnen(format!("Datenordner-Rechte: {e}")))?;
    }
    let ledger_path = daten.join("ledger.sqlite");
    let ledger = Arc::new(
        SqliteLedger::oeffnen(&ledger_path)
            .map_err(|e| KontingenteFehler::Oeffnen(e.to_string()))?,
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ledger_path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| KontingenteFehler::Oeffnen(format!("Ledger-Rechte: {e}")))?;
    }
    Ok(ledger)
}

/// Namen aller Kontingent-Backends: lauffaehige Registry-Anbieter in Registry-Reihenfolge,
/// danach `codex`, `claude`, `agy`, `local`.
fn backend_namen() -> Vec<&'static str> {
    let mut namen: Vec<&'static str> = crate::backend::Backend::alle()
        .iter()
        .filter(|b| b.eintrag().is_some())
        .map(|b| b.name())
        .collect();
    namen.extend(["codex", "claude", "agy", "local"]);
    namen
}

fn ist_anbieter(backend: &str) -> bool {
    crate::backend::Backend::anbieter(backend).is_some()
}

/// Guthabenart (`balance.kind`) des eingebetteten Registry-Eintrags; `None` ohne Eintrag oder
/// ohne Guthabenabfrage.
fn balance_art(backend: &str) -> Option<&'static str> {
    crate::backend::registry_anbieter(backend)?
        .balance
        .as_ref()
        .map(|g| g.kind.as_str())
}

fn fetch_balance(backend: &str) -> Result<BackendKontingent, &'static str> {
    let kind = balance_art(backend).ok_or("Keine Guthabenabfrage")?;
    // Unbekannte Arten laufen nie in den Pfad einer anderen Art.
    let path = match kind {
        "deepseek" => "/user/balance",
        "kimi" => "/users/me/balance",
        _ => return Err("Guthabenart unbekannt"),
    };
    // Der Schluessel geht nie an eine fremde Adresse aus `KALNOR_PROVIDER_BASE_URL` (E7).
    kalnor_provider::basis_url_ueberschreibung_pruefen()
        .map_err(|_| "Basis-URL-Überschreibung ist keine Loopback-Adresse")?;
    // Schluesselvariable und Host stammen aus dem eingebetteten Registry-Eintrag; die
    // Abfrage geht nur an dessen `base_url`.
    let anbieter = crate::backend::Backend::anbieter(backend).ok_or("Anbieter unbekannt")?;
    // Guthabenabfragen sind Code und nur fuer eingebettete Eintraege erlaubt; ein Eintrag aus
    // der Datei bekommt nie eine Abfrage mit seinem Schluessel.
    if anbieter.herkunft() != Some(crate::anbieter::Herkunft::Eingebettet) {
        return Err("Keine Guthabenabfrage");
    }
    let profile = anbieter
        .anbieter_profil(String::new())
        .map_err(|_| "Anbieterprofil ungueltig")?;
    let (key_name, base) = (profile.schluessel_variable, profile.base_url);
    let key = crate::konfig::anbieter_schluessel(&key_name).ok_or("Schlüssel fehlt")?;
    fetch_balance_at(backend, kind, &base, path, &key)
}

/// Warum eine Guthabenabfrage scheitert (typisiert; die Schluesselprobe wertet es aus).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BalanceFehler {
    /// Antwort mit einem anderen Status als 200.
    Status(u16),
    /// Kein Netz, Zeitlimit oder Verbindung verweigert.
    Netz,
    /// Antwort nicht lesbar oder nicht im erwarteten Aufbau.
    Antwort(&'static str),
}

impl BalanceFehler {
    /// Der feste Text, den `laden` je Fehler in die Beobachtung schreibt.
    fn text(self) -> &'static str {
        match self {
            Self::Status(_) => "Anbieterabfrage fehlgeschlagen",
            Self::Netz => "Anbieter nicht erreichbar",
            Self::Antwort(text) => text,
        }
    }
}

fn fetch_balance_at(
    backend: &str,
    kind: &str,
    base: &str,
    path: &str,
    key: &str,
) -> Result<BackendKontingent, &'static str> {
    fetch_balance_typisiert(backend, kind, base, path, key).map_err(BalanceFehler::text)
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(REQUEST_TIMEOUT))
        .timeout_recv_body(Some(REQUEST_TIMEOUT))
        .timeout_global(Some(REQUEST_TIMEOUT))
        .max_redirects(0)
        .build()
        .into()
}

fn fetch_balance_typisiert(
    backend: &str,
    kind: &str,
    base: &str,
    path: &str,
    key: &str,
) -> Result<BackendKontingent, BalanceFehler> {
    let agent = http_agent();
    let mut response = agent
        .get(&format!("{}{}", base.trim_end_matches('/'), path))
        .header("Authorization", &format!("Bearer {key}"))
        .call()
        .map_err(|_| BalanceFehler::Netz)?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(BalanceFehler::Status(status));
    }
    let body = read_json_limited(response.body_mut())
        .map_err(|_| BalanceFehler::Antwort("Anbieterantwort ungueltig"))?;
    let values = if kind == "deepseek" {
        let infos = body
            .pointer("/balance_infos")
            .and_then(Value::as_array)
            .ok_or(BalanceFehler::Antwort("Balance-Antwort ungueltig"))?;
        let values = infos.iter().filter_map(|info| {
            let currency = info.get("currency")?.as_str()?;
            Some(json!({"currency": currency, "total_balance": number_or_unknown(info.get("total_balance")), "granted_balance": number_or_unknown(info.get("granted_balance")), "topped_up_balance": number_or_unknown(info.get("topped_up_balance"))}))
        }).collect::<Vec<_>>();
        let mut normalized = json!({"balances": values});
        if let Some(available) = body.get("is_available").and_then(Value::as_bool) {
            normalized["is_available"] = json!(available);
        }
        normalized
    } else {
        let data = body
            .get("data")
            .ok_or(BalanceFehler::Antwort("Balance-Antwort ungueltig"))?;
        json!({"currency": if base.contains(".cn") {"CNY"} else {"USD"}, "available_balance": number_or_unknown(data.get("available_balance")), "voucher_balance": number_or_unknown(data.get("voucher_balance")), "cash_balance": number_or_unknown(data.get("cash_balance"))})
    };
    let status = balance_status(kind, &values);
    Ok(BackendKontingent {
        backend: backend.to_owned(),
        status: status.to_owned(),
        kind: "balance".to_owned(),
        values,
        source: path.to_owned(),
        observed_at: Some(unix_now()),
        age_seconds: Some(0),
        error: None,
    })
}

fn service_base_url(standard: &str) -> Result<String, String> {
    // Der Schluessel geht nie an eine fremde Adresse aus `KALNOR_PROVIDER_BASE_URL` (E7).
    kalnor_provider::basis_url_ueberschreibung_pruefen()
        .map_err(|_| "Basis-URL-Überschreibung ist keine Loopback-Adresse".to_owned())?;
    Ok(std::env::var(kalnor_provider::BASE_URL_VARIABLE)
        .ok()
        .filter(|wert| !wert.is_empty())
        .unwrap_or_else(|| standard.to_owned()))
}

fn fetch_service_balance(service: &str, key: &str) -> Result<BackendKontingent, String> {
    let standard = match service {
        "fal" => "https://api.fal.ai",
        "tripo3d" => "https://openapi.tripo3d.ai",
        _ => return Err("Dienst unbekannt".to_owned()),
    };
    let base = service_base_url(standard)?;
    fetch_service_balance_at(service, &base, key)
}

fn fetch_service_balance_at(
    service: &str,
    base: &str,
    key: &str,
) -> Result<BackendKontingent, String> {
    let (path, source, auth, netz_fehler) = match service {
        "fal" => (
            "/v1/account/billing?expand=credits",
            "/v1/account/billing",
            format!("Key {key}"),
            "fal.ai nicht erreichbar",
        ),
        "tripo3d" => (
            "/v3/account/balance",
            "/v3/account/balance",
            format!("Bearer {key}"),
            "Tripo3D nicht erreichbar",
        ),
        _ => return Err("Dienst unbekannt".to_owned()),
    };
    let mut response = http_agent()
        .get(&format!("{}{path}", base.trim_end_matches('/')))
        .header("Authorization", &auth)
        .call()
        .map_err(|_| netz_fehler.to_owned())?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(match (service, status) {
            ("fal", 401) => {
                "fal.ai: Authentifizierung mit FAL_AI fehlgeschlagen (HTTP 401)".to_owned()
            }
            ("fal", 403) => format!("fal.ai verweigert FAL_AI den Zugriff auf {source} (HTTP 403)"),
            ("tripo3d", 401 | 403) => {
                format!("BLENDERMCP_TRIPO_API_KEY abgelehnt (HTTP {status})")
            }
            _ => format!("Dienstabfrage fehlgeschlagen (HTTP {status})"),
        });
    }
    let body = read_json_limited(response.body_mut())
        .map_err(|()| "Dienstantwort ungueltig".to_owned())?;
    let values = if service == "fal" {
        let credits = body
            .get("credits")
            .and_then(Value::as_object)
            .ok_or_else(|| "Balance-Antwort ungueltig".to_owned())?;
        let balance = parse_nonneg_f64(credits.get("current_balance"))
            .ok_or_else(|| "Balance-Antwort ungueltig".to_owned())?;
        let currency = credits
            .get("currency")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("USD");
        let mikro = f64_zu_mikro(balance).ok_or_else(|| "Balance-Antwort ungueltig".to_owned())?;
        json!({
            "currency": currency,
            "available_balance": mikro,
            "is_available": mikro > 0,
        })
    } else {
        let code = body
            .get("code")
            .and_then(Value::as_i64)
            .ok_or_else(|| "Balance-Antwort ungueltig".to_owned())?;
        if code != 0 {
            return Err(format!("Tripo3D API-Fehler (code {code})"));
        }
        let data = body
            .get("data")
            .and_then(Value::as_object)
            .ok_or_else(|| "Balance-Antwort ungueltig".to_owned())?;
        let balance = parse_nonneg_f64(data.get("balance"))
            .ok_or_else(|| "Balance-Antwort ungueltig".to_owned())?;
        // Tripo-Abrechnung ab 01.12.2026: 1 API-Credit = 0,01 USD.
        // Der Saldo 720 entspricht laut Kontoseite 720 Credits / 7,20 USD.
        if data
            .get("currency")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("USD"))
        {
            return Err("Tripo3D: unbekannte Guthabenwährung".to_owned());
        }
        let mikro =
            f64_zu_u64(balance * 10_000.0).ok_or_else(|| "Balance-Antwort ungueltig".to_owned())?;
        let is_available = balance > 0.0;
        json!({
            "currency": "USD",
            "available_balance": mikro,
            "credits": {
                "has_credits": is_available,
                "balance": balance.to_string(),
            },
            "is_available": is_available,
        })
    };
    let status = balance_status(service, &values);
    Ok(BackendKontingent {
        backend: service.to_owned(),
        status: status.to_owned(),
        kind: "balance".to_owned(),
        values,
        source: source.to_owned(),
        observed_at: Some(unix_now()),
        age_seconds: Some(0),
        error: None,
    })
}

fn fetch_local() -> Result<BackendKontingent, &'static str> {
    let stati =
        crate::lokal::status_alle().map_err(|_| "Konfiguration der lokalen Server ungültig")?;
    let erreichbar = stati.iter().any(|status| status.reachable);
    let geladen: Vec<String> = stati
        .iter()
        .flat_map(|status| {
            status
                .geladen()
                .into_iter()
                .map(|id| status.praefix_id(id))
                .collect::<Vec<_>>()
        })
        .collect();
    // Das Ledger nimmt kein JSON-null: fehlende Werte werden weggelassen.
    let server: Vec<Value> = stati
        .iter()
        .map(|status| {
            let mut eintrag = json!({
                "name": status.name,
                "kind": status.kind,
                "base_url": status.base_url,
                "reachable": status.reachable,
                "loaded": status.geladen(),
                "model_count": status.models.len(),
            });
            if let Some(fehler) = &status.error {
                eintrag["error"] = json!(fehler);
            }
            if let Some(zustand) = &status.managed_state {
                eintrag["managed_state"] = json!(zustand);
            }
            if let Some(kontext) = status
                .models
                .iter()
                .filter(|modell| modell.loaded == Some(true))
                .find_map(|modell| modell.context)
            {
                eintrag["context"] = json!(kontext);
            }
            eintrag
        })
        .collect();
    Ok(BackendKontingent {
        backend: "local".to_owned(),
        status: if erreichbar { "ok" } else { "unknown" }.to_owned(),
        kind: "window".to_owned(),
        values: json!({"reachable": erreichbar, "models": geladen, "servers": server}),
        source: "local-servers".to_owned(),
        observed_at: erreichbar.then(unix_now),
        age_seconds: erreichbar.then_some(0),
        error: (!erreichbar).then(|| "Kein lokaler Server erreichbar".to_owned()),
    })
}

#[derive(Deserialize)]
struct CodexLine {
    timestamp: Option<String>,
    rate_limits: Option<CodexLimits>,
    payload: Option<CodexPayload>,
}
#[derive(Deserialize)]
struct CodexPayload {
    rate_limits: Option<CodexLimits>,
}
#[derive(Deserialize)]
struct CodexLimits {
    primary: Option<CodexWindow>,
    secondary: Option<CodexWindow>,
}
#[derive(Deserialize)]
struct CodexWindow {
    used_percent: Option<f64>,
    window_minutes: Option<u64>,
    resets_at: Option<u64>,
}

fn latest_rate_limits(root: &Path) -> Option<(Value, u64)> {
    let mut files = Vec::new();
    collect_rollouts(root, &mut files);
    files.sort_by_key(|path| fs::metadata(path).and_then(|m| m.modified()).ok());
    for path in files.into_iter().rev() {
        let modified = fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        for line in text.lines().rev() {
            let Ok(entry) = serde_json::from_str::<CodexLine>(line) else {
                continue;
            };
            if let Some(values) = entry
                .rate_limits
                .or_else(|| entry.payload.and_then(|payload| payload.rate_limits))
                .and_then(codex_limits_value)
            {
                let ts = entry
                    .timestamp
                    .as_deref()
                    .and_then(parse_timestamp)
                    .or(modified)?;
                return Some((values, ts));
            }
        }
    }
    None
}

fn codex_limits_value(limits: CodexLimits) -> Option<Value> {
    let mut values = serde_json::Map::new();
    if let Some(primary) = limits.primary.and_then(codex_window_value) {
        values.insert("primary".to_owned(), primary);
    }
    if let Some(secondary) = limits.secondary.and_then(codex_window_value) {
        values.insert("secondary".to_owned(), secondary);
    }
    (!values.is_empty()).then_some(Value::Object(values))
}
fn codex_window_value(window: CodexWindow) -> Option<Value> {
    let mut fields = serde_json::Map::new();
    if let Some(percent) = window
        .used_percent
        .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
    {
        fields.insert(
            "used_per_mille".to_owned(),
            json!((percent * 10.0).round() as u64),
        );
    }
    if let Some(minutes) = window.window_minutes {
        fields.insert("window_minutes".to_owned(), json!(minutes));
    }
    if let Some(reset) = window.resets_at {
        fields.insert("resets_at".to_owned(), json!(reset));
    }
    (!fields.is_empty()).then_some(Value::Object(fields))
}

/// Zeitpunkt der juengsten abgewiesenen Anfrage eines Codex-Laufs im Ledger.
fn latest_codex_rejection(ledger: &SqliteLedger) -> Option<u64> {
    let mut latest = None;
    for id in ledger.lauf_ids().ok()? {
        let events = ledger.ereignisse(&id).ok()?;
        let is_codex = events
            .iter()
            .any(|e| matches!(&e.payload, Payload::RunStarted(start) if start.backend == "codex"));
        if !is_codex {
            continue;
        }
        for event in events {
            if matches!(
                &event.payload,
                Payload::RateLimit(rate)
                    if rate.status == kalnor_protokoll::ereignis::RatenlimitStatus::Rejected
            ) && let Some(ts) = parse_timestamp(&event.ts)
            {
                latest = latest.max(Some(ts));
            }
        }
    }
    latest
}

fn latest_codex_ledger(ledger: &SqliteLedger) -> Option<(Value, u64)> {
    let mut latest: Option<(Value, u64)> = None;
    for id in ledger.lauf_ids().ok()? {
        for event in ledger.ereignisse(&id).ok()? {
            if let Payload::QuotaObserved(quota) = event.payload
                && quota.backend == "codex"
                && quota.source == "codex_exec_json"
                && latest
                    .as_ref()
                    .is_none_or(|(_, old)| quota.observed_at >= *old)
            {
                latest = Some((quota.values, quota.observed_at));
            }
        }
    }
    latest
}

fn collect_rollouts(root: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            collect_rollouts(&path, found);
        } else if kind.is_file()
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
        {
            found.push(path);
        }
    }
}

fn read_json_limited(body: &mut ureq::Body) -> Result<Value, ()> {
    use std::io::Read;
    let mut bytes = Vec::new();
    body.as_reader()
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() > 1024 * 1024 {
        return Err(());
    }
    serde_json::from_slice(&bytes).map_err(|_| ())
}
fn parse_nonneg_f64(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(|number| {
            number
                .as_f64()
                .or_else(|| number.as_str().and_then(|text| text.parse::<f64>().ok()))
        })
        .filter(|number| number.is_finite() && *number >= 0.0)
}

fn f64_zu_u64(wert: f64) -> Option<u64> {
    let gerundet = wert.round();
    if gerundet.is_finite() && (0.0..=9_007_199_254_740_991.0_f64).contains(&gerundet) {
        Some(gerundet as u64)
    } else {
        None
    }
}

fn f64_zu_mikro(wert: f64) -> Option<u64> {
    f64_zu_u64(wert * 1_000_000.0)
}

fn number_or_unknown(value: Option<&Value>) -> Value {
    parse_nonneg_f64(value)
        .and_then(f64_zu_mikro)
        .map(|mikro| json!(mikro))
        .unwrap_or_else(|| json!("unknown"))
}

fn balance_status(kind: &str, values: &Value) -> &'static str {
    if !matches!(kind, "deepseek" | "kimi" | "fal" | "tripo3d") {
        return "unknown";
    }
    if matches!(kind, "deepseek" | "fal" | "tripo3d")
        && values.get("is_available").and_then(Value::as_bool) == Some(false)
    {
        return "empty";
    }
    if kind == "tripo3d"
        && values.get("available_balance").is_none()
        && let Some(credits_wert) = values.pointer("/credits/balance")
    {
        let credits = credits_wert
            .as_u64()
            .or_else(|| credits_wert.as_str().and_then(|s| s.parse::<u64>().ok()));
        return match credits {
            None => "unknown",
            Some(0) => "empty",
            Some(n) if n < 100 => "low",
            Some(_) => "ok",
        };
    }
    let is_low = |value: u64, currency: &str| {
        value
            < if currency == "CNY" {
                7_000_000_u64
            } else {
                1_000_000_u64
            }
    };
    let nums = if kind == "deepseek" {
        values
            .get("balances")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| {
                let currency = v.get("currency").and_then(Value::as_str).unwrap_or("USD");
                Some((v.get("total_balance").and_then(Value::as_u64)?, currency))
            })
            .collect::<Vec<_>>()
    } else {
        let currency = values
            .get("currency")
            .and_then(Value::as_str)
            .unwrap_or("USD");
        values
            .get("available_balance")
            .and_then(Value::as_u64)
            .map(|n| (n, currency))
            .into_iter()
            .collect()
    };
    if nums.is_empty() {
        "unknown"
    } else if nums.iter().all(|(n, _)| *n == 0) {
        "empty"
    } else if nums.iter().any(|(n, c)| is_low(*n, c)) {
        "low"
    } else {
        "ok"
    }
}
// ---------------------------------------------------------------------------
// Schluesselprobe (`settings check`, `POST /api/settings/backends/{backend}/check`)

/// Debug-Haken fuer Tests: Basis-URL (nur Loopback), an die die Schluesselprobe statt an den
/// Anbieter geht. Im Release-Build ohne Wirkung. Eine gesetzte Ueberschreibung des Anbieters
/// (E7) sperrt die Probe weiterhin zuerst.
pub const PROBE_BASIS_URL_ENV: &str = "KALNOR_SETTINGS_CHECK_BASE_URL";

/// Ergebnis einer Schluesselprobe: eine feste Kategorie je Ausgang.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeKategorie {
    /// Antwort 200 im erwarteten Aufbau.
    Ok,
    /// 401 oder 403: der Anbieter lehnt den Schluessel ab.
    KeyRejected,
    /// 429: Anfragegrenze, spaeter erneut pruefen.
    RateLimited,
    /// Anderer Status des Anbieters (5xx, 402, uebrige 4xx).
    ProviderError,
    /// Anbieter nicht erreichbar (Netz, Zeitlimit).
    NetworkError,
    /// 200, aber nicht lesbar oder nicht im erwarteten Aufbau.
    InvalidResponse,
    /// Nur `codex`: `codex app-server` antwortet nicht (nicht startbar, nicht angemeldet, Frist).
    ConnectionFailed,
}

impl ProbeKategorie {
    /// Stabile Kennung (ASCII).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::KeyRejected => "key_rejected",
            Self::RateLimited => "rate_limited",
            Self::ProviderError => "provider_error",
            Self::NetworkError => "network_error",
            Self::InvalidResponse => "invalid_response",
            Self::ConnectionFailed => "connection_failed",
        }
    }
}

/// Ergebnis einer Schluesselprobe. Enthaelt nie Rohantwort, Header oder Schluessel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeErgebnis {
    pub backend: String,
    pub kategorie: ProbeKategorie,
    /// HTTP-Status, soweit eine Antwort kam.
    pub http_status: Option<u16>,
    /// Fehlerklasse nach Anbieter P6 (`FehlerKlasse`), je Ausgang ausser `ok`.
    pub fehlerklasse: Option<kalnor_protokoll::FehlerKlasse>,
}

/// Warum eine Schluesselprobe gar nicht erst abfragt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeAblehnung {
    /// Das Backend kennt keine Probe (kein Guthaben, `claude`, `local`, unbekannt).
    NichtUnterstuetzt,
    /// Eine Basis-URL-Ueberschreibung ist gesetzt: der Schluessel ginge an einen anderen Host (E7).
    UeberschreibungAktiv,
    /// Die Schluesselvariable fehlt oder ist leer.
    SchluesselFehlt,
    /// Beobachtung konnte nicht ins Ledger geschrieben werden.
    Speichern,
}

impl ProbeAblehnung {
    /// Stabile Kennung (ASCII).
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::NichtUnterstuetzt => "check_not_supported",
            Self::UeberschreibungAktiv => "override_active",
            Self::SchluesselFehlt => "key_missing",
            Self::Speichern => "observation_not_saved",
        }
    }
}

/// Ob fuer das Backend eine Basis-URL-Ueberschreibung gesetzt ist: `KALNOR_PROVIDER_BASE_URL`
/// (alle) oder `<ID>_BASE_URL` (nur eingebettete `deepseek` und `kimi`, K-C).
#[must_use]
pub fn ueberschreibung_aktiv(backend: &str) -> bool {
    ueberschreibung_variable(backend).is_some()
}

/// Name der gesetzten Ueberschreibungsvariable des Backends (Vorrang wie in
/// `basis_url_aufloesen`); nie ihr Wert.
#[must_use]
pub fn ueberschreibung_variable(backend: &str) -> Option<String> {
    let gesetzt = |name: &str| std::env::var_os(name).is_some_and(|w| !w.is_empty());
    if gesetzt(kalnor_provider::profil::BASE_URL_VARIABLE) {
        return Some(kalnor_provider::profil::BASE_URL_VARIABLE.to_owned());
    }
    let eigene = format!("{}_BASE_URL", backend.to_uppercase());
    let eingebettet = crate::backend::Backend::anbieter(backend)
        .and_then(crate::backend::Backend::herkunft)
        == Some(crate::anbieter::Herkunft::Eingebettet);
    (eingebettet && matches!(backend, "deepseek" | "kimi") && gesetzt(&eigene)).then_some(eigene)
}

/// Fehlerklasse (Anbieter P6) einer Antwort mit dem Status, nach den Fehlerregeln des Profils.
fn klasse_fuer_status(
    profil: &kalnor_provider::AnbieterProfil,
    status: u16,
) -> kalnor_protokoll::FehlerKlasse {
    let antwort = kalnor_provider::ApiAntwort {
        status,
        koerper: Value::Null,
        fehler_code: None,
        fehler_text: String::new(),
        retry_after: None,
    };
    kalnor_provider::fehlerklasse::klassifiziere_antwort(profil, &antwort)
        .unwrap_or(kalnor_protokoll::FehlerKlasse::Other)
}

/// Kategorie und Klasse eines gescheiterten Abrufs.
fn probe_aus_fehler(
    profil: &kalnor_provider::AnbieterProfil,
    fehler: BalanceFehler,
) -> (ProbeKategorie, Option<u16>, kalnor_protokoll::FehlerKlasse) {
    use kalnor_protokoll::FehlerKlasse;
    match fehler {
        BalanceFehler::Status(status) => {
            let klasse = klasse_fuer_status(profil, status);
            let kategorie = match klasse {
                FehlerKlasse::Auth => ProbeKategorie::KeyRejected,
                FehlerKlasse::RateLimited => ProbeKategorie::RateLimited,
                _ => ProbeKategorie::ProviderError,
            };
            (kategorie, Some(status), klasse)
        }
        BalanceFehler::Netz => (ProbeKategorie::NetworkError, None, FehlerKlasse::Overloaded),
        BalanceFehler::Antwort(_) => (ProbeKategorie::InvalidResponse, None, FehlerKlasse::Other),
    }
}

/// Praefix der Quelle einer gescheiterten Probe im Ledger: `settings_check:<kategorie>`. Das
/// Schema von `quota_observed.values` ist geschlossen; die Kategorie steht darum in der freien
/// Quelle (kein Vertragswechsel). Status und Fehlerklasse stehen nur in der Antwort der Probe.
pub const PROBE_QUELLE: &str = "settings_check:";

/// Kategorie einer gescheiterten Probe aus der Quelle einer Beobachtung (`None` bei jeder
/// anderen Quelle, auch bei aelteren Beobachtungen ohne Kategorie).
#[must_use]
pub fn probe_kategorie_aus_quelle(quelle: &str) -> Option<&str> {
    quelle.strip_prefix(PROBE_QUELLE).filter(|k| !k.is_empty())
}

/// Beobachtung einer gescheiterten Probe fuer das Ledger: ohne Werte des Anbieters (leere
/// Werte wie bei einer fehlgeschlagenen Abfrage in `laden`), die Kategorie in der Quelle.
fn probe_beobachtung(backend: &str, ergebnis: &ProbeErgebnis, kind: &str) -> BackendKontingent {
    BackendKontingent {
        backend: backend.to_owned(),
        status: "unknown".to_owned(),
        kind: kind.to_owned(),
        values: json!({}),
        source: format!("{PROBE_QUELLE}{}", ergebnis.kategorie.name()),
        observed_at: Some(unix_now()),
        age_seconds: Some(0),
        error: Some(ergebnis.kategorie.name().to_owned()),
    }
}

/// Schluesselprobe fuer genau ein Backend: `deepseek`, `kimi` (Guthabenabfrage am Standardhost
/// des eingebetteten Eintrags) oder `codex` (`codex app-server`). Schreibt ihre Beobachtung
/// ins Ledger (`quota_observed`, Quelle `settings_check` bei Fehlern). Eine gesetzte
/// Basis-URL-Ueberschreibung verweigert die Abfrage (E7), bevor ein Schluessel gelesen wird.
/// Schluessel- bzw. Verbindungsprobe fuer ein Backend (`deepseek`, `kimi`, `codex`, `claude`,
/// `agy`, `local`). Schreibt die Beobachtung ins Ledger; Basis-URL-Ueberschreibungen verweigern
/// externe API-Proben (E7).
pub fn pruefen(daten: &Path, backend: &str) -> Result<ProbeErgebnis, ProbeAblehnung> {
    match backend {
        "codex" => return pruefen_codex(daten),
        "agy" => return pruefen_agy(daten),
        "claude" => return pruefen_claude(daten),
        "local" => return pruefen_local(daten),
        _ => {}
    }
    let kind = balance_art(backend).ok_or(ProbeAblehnung::NichtUnterstuetzt)?;
    let anbieter =
        crate::backend::Backend::anbieter(backend).ok_or(ProbeAblehnung::NichtUnterstuetzt)?;
    // Guthabenabfragen gibt es nur fuer eingebettete Eintraege (Code, nicht Datei).
    if anbieter.herkunft() != Some(crate::anbieter::Herkunft::Eingebettet) {
        return Err(ProbeAblehnung::NichtUnterstuetzt);
    }
    let path = match kind {
        "deepseek" => "/user/balance",
        "kimi" => "/users/me/balance",
        _ => return Err(ProbeAblehnung::NichtUnterstuetzt),
    };
    if ueberschreibung_aktiv(backend) {
        return Err(ProbeAblehnung::UeberschreibungAktiv);
    }
    let eintrag = anbieter
        .eintrag()
        .ok_or(ProbeAblehnung::NichtUnterstuetzt)?;
    // Ohne Ueberschreibung ist die Basis-URL die des Eintrags; nur der Debug-Haken ersetzt sie.
    let mut base = eintrag.base_url.clone();
    if cfg!(debug_assertions)
        && let Some(haken) = std::env::var(PROBE_BASIS_URL_ENV)
            .ok()
            .filter(|w| !w.is_empty())
        && kalnor_provider::profil::loopback_url_pruefen(&haken).is_ok()
    {
        base = haken;
    }
    let profil = anbieter
        .anbieter_profil(String::new())
        .map_err(|_| ProbeAblehnung::NichtUnterstuetzt)?;
    let key = crate::konfig::anbieter_schluessel(&profil.schluessel_variable)
        .ok_or(ProbeAblehnung::SchluesselFehlt)?;
    let (ergebnis, beobachtung) = match fetch_balance_typisiert(backend, kind, &base, path, &key) {
        Ok(item) => (
            ProbeErgebnis {
                backend: backend.to_owned(),
                kategorie: ProbeKategorie::Ok,
                http_status: Some(200),
                fehlerklasse: None,
            },
            item,
        ),
        Err(fehler) => {
            let (kategorie, status, klasse) = probe_aus_fehler(&profil, fehler);
            let ergebnis = ProbeErgebnis {
                backend: backend.to_owned(),
                kategorie,
                http_status: status,
                fehlerklasse: Some(klasse),
            };
            let item = probe_beobachtung(backend, &ergebnis, "balance");
            (ergebnis, item)
        }
    };
    probe_speichern(daten, &beobachtung)?;
    Ok(ergebnis)
}

/// `codex app-server` einmal abfragen (Sonde `CodexAppServer`, Profil `authenticated`).
fn pruefen_codex(daten: &Path) -> Result<ProbeErgebnis, ProbeAblehnung> {
    let live = crate::kontingente_codex::abfragen(
        &crate::codex::codex_programm(),
        crate::kontingente_codex::FRIST,
    );
    let (ergebnis, beobachtung) = match live {
        Ok(values) => {
            let used = hoechste_auslastung(&values);
            let status = if used.is_some_and(|used| used > 800) {
                "low"
            } else {
                "ok"
            };
            (
                ProbeErgebnis {
                    backend: "codex".to_owned(),
                    kategorie: ProbeKategorie::Ok,
                    http_status: None,
                    fehlerklasse: None,
                },
                BackendKontingent {
                    backend: "codex".to_owned(),
                    status: status.to_owned(),
                    kind: "window".to_owned(),
                    values,
                    source: "codex_app_server".to_owned(),
                    observed_at: Some(unix_now()),
                    age_seconds: Some(0),
                    error: None,
                },
            )
        }
        Err(_) => {
            let ergebnis = ProbeErgebnis {
                backend: "codex".to_owned(),
                kategorie: ProbeKategorie::ConnectionFailed,
                http_status: None,
                fehlerklasse: Some(kalnor_protokoll::FehlerKlasse::Other),
            };
            let item = probe_beobachtung("codex", &ergebnis, "window");
            (ergebnis, item)
        }
    };
    probe_speichern(daten, &beobachtung)?;
    Ok(ergebnis)
}

fn pruefen_agy(daten: &Path) -> Result<ProbeErgebnis, ProbeAblehnung> {
    let (ergebnis, beobachtung) = match agy_usage_live() {
        Some(values) => {
            let status = agy_status_aus_werten(&values);
            (
                ProbeErgebnis {
                    backend: "agy".to_owned(),
                    kategorie: ProbeKategorie::Ok,
                    http_status: None,
                    fehlerklasse: None,
                },
                BackendKontingent {
                    backend: "agy".to_owned(),
                    status: status.to_owned(),
                    kind: "window".to_owned(),
                    values,
                    source: "agy_usage".to_owned(),
                    observed_at: Some(unix_now()),
                    age_seconds: Some(0),
                    error: None,
                },
            )
        }
        None => {
            let ergebnis = ProbeErgebnis {
                backend: "agy".to_owned(),
                kategorie: ProbeKategorie::ConnectionFailed,
                http_status: None,
                fehlerklasse: Some(kalnor_protokoll::FehlerKlasse::Other),
            };
            let item = probe_beobachtung("agy", &ergebnis, "window");
            (ergebnis, item)
        }
    };
    probe_speichern(daten, &beobachtung)?;
    Ok(ergebnis)
}

fn parse_claude_auth_status(stdout: &str) -> Option<bool> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed)
        && let Some(logged_in) = val.get("loggedIn").and_then(Value::as_bool)
    {
        return Some(logged_in);
    }
    for zeile in trimmed.lines() {
        let zeile = zeile.trim();
        if zeile.starts_with('{')
            && let Ok(val) = serde_json::from_str::<Value>(zeile)
            && let Some(logged_in) = val.get("loggedIn").and_then(Value::as_bool)
        {
            return Some(logged_in);
        }
    }
    None
}

fn pruefen_claude(daten: &Path) -> Result<ProbeErgebnis, ProbeAblehnung> {
    let logged_in = crate::einstellungen::sonde::ausfuehren(
        crate::einstellungen::sonde::Sondenart::ClaudeAuthStatus,
        &crate::befehle::claude_programm(),
        None,
        None,
    )
    .ok()
    .and_then(|ausgabe| parse_claude_auth_status(&ausgabe.stdout))
        == Some(true);
    let (ergebnis, beobachtung) = if logged_in {
        (
            ProbeErgebnis {
                backend: "claude".to_owned(),
                kategorie: ProbeKategorie::Ok,
                http_status: None,
                fehlerklasse: None,
            },
            BackendKontingent {
                backend: "claude".to_owned(),
                status: "ok".to_owned(),
                kind: "window".to_owned(),
                values: json!({"is_available": true}),
                source: "claude_auth_status".to_owned(),
                observed_at: Some(unix_now()),
                age_seconds: Some(0),
                error: None,
            },
        )
    } else {
        let ergebnis = ProbeErgebnis {
            backend: "claude".to_owned(),
            kategorie: ProbeKategorie::ConnectionFailed,
            http_status: None,
            fehlerklasse: Some(kalnor_protokoll::FehlerKlasse::Other),
        };
        let item = probe_beobachtung("claude", &ergebnis, "window");
        (ergebnis, item)
    };
    probe_speichern(daten, &beobachtung)?;
    Ok(ergebnis)
}

fn pruefen_local(daten: &Path) -> Result<ProbeErgebnis, ProbeAblehnung> {
    let (ergebnis, beobachtung) = match fetch_local() {
        Ok(mut item) if item.values.get("reachable").and_then(Value::as_bool) == Some(true) => {
            item.age_seconds = Some(0);
            (
                ProbeErgebnis {
                    backend: "local".to_owned(),
                    kategorie: ProbeKategorie::Ok,
                    http_status: None,
                    fehlerklasse: None,
                },
                item,
            )
        }
        _ => {
            let ergebnis = ProbeErgebnis {
                backend: "local".to_owned(),
                kategorie: ProbeKategorie::ConnectionFailed,
                http_status: None,
                fehlerklasse: Some(kalnor_protokoll::FehlerKlasse::Other),
            };
            let item = probe_beobachtung("local", &ergebnis, "window");
            (ergebnis, item)
        }
    };
    probe_speichern(daten, &beobachtung)?;
    Ok(ergebnis)
}

fn probe_speichern(daten: &Path, item: &BackendKontingent) -> Result<(), ProbeAblehnung> {
    let ledger = ledger_zum_schreiben(daten).map_err(|_| ProbeAblehnung::Speichern)?;
    let run = RunId::neu().map_err(|_| ProbeAblehnung::Speichern)?;
    beobachtung_protokollieren(&ledger, &run, item).map_err(|_| ProbeAblehnung::Speichern)
}

fn unknown_owned(backend: &str, kind: &str, error: String) -> BackendKontingent {
    BackendKontingent {
        backend: backend.to_owned(),
        status: "unknown".to_owned(),
        kind: kind.to_owned(),
        values: json!({}),
        source: "unknown".to_owned(),
        observed_at: None,
        age_seconds: None,
        error: Some(error),
    }
}

fn unknown(backend: &str, error: &'static str) -> BackendKontingent {
    let kind = if ist_anbieter(backend) {
        "balance"
    } else {
        "window"
    };
    unknown_owned(backend, kind, error.to_owned())
}

fn leer() -> KontingenteSnapshot {
    KontingenteSnapshot {
        observed_at: unix_now(),
        backends: backend_namen()
            .into_iter()
            .map(|b| unknown(b, "Noch keine Beobachtung"))
            .collect(),
        services: Vec::new(),
        hinweise: Vec::new(),
    }
}
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
fn timestamp() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}
fn parse_timestamp(ts: &str) -> Option<u64> {
    time::OffsetDateTime::parse(ts, &time::format_description::well_known::Rfc3339)
        .ok()
        .and_then(|date| u64::try_from(date.unix_timestamp()).ok())
}

/// Status einer gespeicherten Beobachtung (`quota_observed`), rein aus ihren Werten: das
/// Ereignis traegt den Status nicht. Dieselben Regeln wie `laden` und
/// `aktualisiere_snapshot` (Guthaben, Fenster, Reset verstrichen). Ein Fenster-Backend
/// ohne Fensterwerte (fehlgeschlagene Abfrage) und ein nicht erreichbarer lokaler Server
/// sind `unknown`.
#[must_use]
pub fn status_aus_beobachtung(
    backend: &str,
    art: kalnor_protokoll::ereignis::QuotaArt,
    values: &Value,
    observed_at: u64,
) -> String {
    use kalnor_protokoll::ereignis::QuotaArt;
    if backend == "local" {
        let erreichbar = values.get("reachable").and_then(Value::as_bool) == Some(true);
        return if erreichbar { "ok" } else { "unknown" }.to_owned();
    }
    if art == QuotaArt::Balance {
        let art_name = balance_art(backend)
            .or_else(|| matches!(backend, "fal" | "tripo3d").then_some(backend))
            .unwrap_or("");
        return balance_status(art_name, values).to_owned();
    }
    let gesperrt = values
        .get("windows")
        .and_then(Value::as_array)
        .is_some_and(|fenster| {
            fenster
                .iter()
                .any(|f| f.get("status").and_then(Value::as_str) == Some("rejected"))
        });
    let hat_fenster = values
        .get("windows")
        .and_then(Value::as_array)
        .is_some_and(|f| !f.is_empty())
        || !fenster_liste(values, observed_at, false).is_empty();
    if !gesperrt && !hat_fenster {
        // Eine fehlgeschlagene Abfrage (`unknown`) steht ohne Werte im Ledger.
        return "unknown".to_owned();
    }
    let eintrag = BackendKontingent {
        backend: backend.to_owned(),
        status: if gesperrt { "exhausted" } else { "ok" }.to_owned(),
        kind: "window".to_owned(),
        values: values.clone(),
        source: String::new(),
        observed_at: Some(observed_at),
        age_seconds: None,
        error: None,
    };
    let snapshot = aktualisiere_snapshot(KontingenteSnapshot {
        observed_at,
        backends: vec![eintrag],
        services: Vec::new(),
        hinweise: Vec::new(),
    });
    snapshot
        .backends
        .into_iter()
        .next()
        .map_or_else(|| "unknown".to_owned(), |b| b.status)
}

fn aktualisiere_snapshot(mut snapshot: KontingenteSnapshot) -> KontingenteSnapshot {
    let now = unix_now();
    for item in &mut snapshot.services {
        item.age_seconds = item.observed_at.map(|ts| now.saturating_sub(ts));
    }
    for item in &mut snapshot.backends {
        item.age_seconds = item.observed_at.map(|ts| now.saturating_sub(ts));
        let rejected_active = item
            .values
            .get("windows")
            .and_then(Value::as_array)
            .is_some_and(|windows| {
                windows.iter().any(|window| {
                    window.get("status").and_then(Value::as_str) == Some("rejected")
                        && window
                            .get("resets_at")
                            .and_then(Value::as_u64)
                            // Ohne Reset-Zeit: hoechstens 5 h ab Meldung als erschoepft werten.
                            .or_else(|| {
                                window
                                    .get("observed_at")
                                    .and_then(Value::as_u64)
                                    .map(|at| at + 5 * 3600)
                            })
                            .is_none_or(|reset| reset > now)
                })
            });
        if item.status == "exhausted" && !rejected_active {
            item.status = "ok".to_owned();
        }
        if item.status == "low" && item.kind == "window" {
            // "low" eines Fensters wird unten aus den noch gueltigen Fenstern neu bestimmt.
            item.status = "ok".to_owned();
        }
        if item.status != "exhausted" && item.status != "empty" {
            // Ein Fenster, dessen Reset verstrichen ist, ist bereits zurueckgesetzt:
            // seine alte Auslastung zaehlt nicht mehr.
            let used = fenster_liste(&item.values, now, true);
            let full = used.iter().any(|value| *value >= 1000);
            if full {
                item.status = "exhausted".to_owned();
            } else if used.iter().any(|value| *value > 800) {
                item.status = "low".to_owned();
            }
        }
    }
    snapshot
}

#[cfg(test)]
mod tests {
    use super::{
        BackendKontingent, KontingenteSnapshot, LADEN_OBERGRENZE, REQUEST_TIMEOUT,
        aktualisiere_snapshot, fetch_balance_at, unix_now,
    };
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn guthabenart_kommt_aus_der_registry() {
        assert_eq!(super::balance_art("deepseek"), Some("deepseek"));
        assert_eq!(super::balance_art("kimi"), Some("kimi"));
        // anthropic-api ist eingetragen, hat aber `balance: null`.
        assert_eq!(super::balance_art("anthropic-api"), None);
        assert_eq!(super::balance_art("codex"), None);
        assert_eq!(
            super::backend_namen(),
            ["deepseek", "kimi", "codex", "claude", "agy", "local"]
        );
    }

    #[test]
    fn unbekannte_guthabenart_nimmt_nie_den_kimi_pfad() {
        let werte = json!({"available_balance": 5_000_000_u64});
        assert_eq!(super::balance_status("kimi", &werte), "ok");
        assert_eq!(super::balance_status("neu", &werte), "unknown");
        assert_eq!(super::balance_status("", &werte), "unknown");
        assert!(super::fetch_balance("anthropic-api").is_err());
    }

    #[test]
    fn laden_obergrenze_deckt_die_abfragen_nacheinander() {
        // laden fragt deepseek, kimi, fal, tripo3d, codex und agy nacheinander; jede darf ihre Frist ausreizen.
        let nacheinander = REQUEST_TIMEOUT * 4
            + crate::kontingente_codex::FRIST
            + crate::einstellungen::sonde::Sondenart::AgyUsage.frist();
        assert!(LADEN_OBERGRENZE > nacheinander, "{LADEN_OBERGRENZE:?}");
    }

    #[test]
    fn kimi_balance_nutzt_users_me_balance_und_gibt_keinen_key_aus() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("fake listener");
        let address = listener.local_addr().expect("fake address");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("fake request");
            let mut request = [0_u8; 4096];
            let read = stream.read(&mut request).expect("request read");
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("GET /v1/users/me/balance HTTP/1.1"));
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("authorization: bearer fake-secret")
            );
            let body =
                r#"{"data":{"available_balance":2.5,"voucher_balance":1,"cash_balance":1.5}}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).expect("response");
        });
        let result = fetch_balance_at(
            "kimi",
            "kimi",
            &format!("http://{address}/v1"),
            "/users/me/balance",
            "fake-secret",
        )
        .expect("quota response");
        server.join().expect("fake server");
        assert_eq!(result.values["available_balance"], 2_500_000);
        assert_eq!(result.status, "ok");
        assert!(
            !serde_json::to_string(&result)
                .expect("serialize")
                .contains("fake-secret")
        );
    }

    /// Antwortet auf genau eine Anfrage mit `status` und `body`.
    fn fake_einmal(status: u16, body: &'static str) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("fake listener");
        let base = format!("http://{}/v1", listener.local_addr().expect("address"));
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("fake request");
            let mut puffer = [0_u8; 4096];
            let _ = stream.read(&mut puffer);
            write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("response");
        });
        (base, handle)
    }

    #[test]
    fn probe_unterscheidet_status_netz_und_antwort_mit_fehlerklasse() {
        use super::{BalanceFehler, ProbeKategorie, fetch_balance_typisiert, probe_aus_fehler};
        use kalnor_protokoll::FehlerKlasse;
        let profil = crate::backend::Backend::anbieter("kimi")
            .expect("kimi")
            .anbieter_profil(String::new())
            .expect("Profil");
        for (status, kategorie, klasse) in [
            (401, ProbeKategorie::KeyRejected, FehlerKlasse::Auth),
            (403, ProbeKategorie::KeyRejected, FehlerKlasse::Auth),
            (429, ProbeKategorie::RateLimited, FehlerKlasse::RateLimited),
            (500, ProbeKategorie::ProviderError, FehlerKlasse::Overloaded),
            (503, ProbeKategorie::ProviderError, FehlerKlasse::Overloaded),
            (
                400,
                ProbeKategorie::ProviderError,
                FehlerKlasse::InvalidRequest,
            ),
        ] {
            let (base, server) = fake_einmal(status, "{}");
            let fehler = fetch_balance_typisiert("kimi", "kimi", &base, "/users/me/balance", "k")
                .expect_err("Fehlerstatus");
            server.join().expect("fake server");
            assert_eq!(fehler, BalanceFehler::Status(status));
            assert_eq!(
                probe_aus_fehler(&profil, fehler),
                (kategorie, Some(status), klasse),
                "{status}"
            );
        }
        // 200, aber kein JSON beziehungsweise nicht im erwarteten Aufbau.
        for body in ["kein json", "{}"] {
            let (base, server) = fake_einmal(200, body);
            let fehler = fetch_balance_typisiert("kimi", "kimi", &base, "/users/me/balance", "k")
                .expect_err("Antwort");
            server.join().expect("fake server");
            assert_eq!(
                probe_aus_fehler(&profil, fehler).0,
                ProbeKategorie::InvalidResponse
            );
        }
        // Nichts lauscht.
        let tot = TcpListener::bind("127.0.0.1:0").expect("port");
        let base = format!("http://{}/v1", tot.local_addr().expect("addr"));
        drop(tot);
        let fehler = fetch_balance_typisiert("kimi", "kimi", &base, "/users/me/balance", "k")
            .expect_err("Netz");
        assert_eq!(fehler, BalanceFehler::Netz);
        assert_eq!(
            probe_aus_fehler(&profil, fehler).0,
            ProbeKategorie::NetworkError
        );
    }

    #[test]
    fn fehlgeschlagene_probe_traegt_nur_die_kategorie_in_der_quelle() {
        use super::{ProbeErgebnis, ProbeKategorie, probe_beobachtung, probe_kategorie_aus_quelle};
        let ergebnis = ProbeErgebnis {
            backend: "kimi".to_owned(),
            kategorie: ProbeKategorie::KeyRejected,
            http_status: Some(401),
            fehlerklasse: Some(kalnor_protokoll::FehlerKlasse::Auth),
        };
        let beob = probe_beobachtung("kimi", &ergebnis, "balance");
        assert_eq!(beob.values, json!({}));
        assert_eq!(
            probe_kategorie_aus_quelle(&beob.source),
            Some("key_rejected")
        );
        assert_eq!(probe_kategorie_aus_quelle("claude_statusline"), None);
        assert_eq!(probe_kategorie_aus_quelle("settings_check:"), None);
    }

    fn codex(values: serde_json::Value) -> KontingenteSnapshot {
        let mut snapshot = super::leer();
        snapshot.backends = vec![BackendKontingent {
            backend: "codex".to_owned(),
            status: "ok".to_owned(),
            kind: "window".to_owned(),
            values,
            source: "codex_session".to_owned(),
            observed_at: Some(unix_now()),
            age_seconds: None,
            error: None,
        }];
        snapshot
    }

    #[test]
    fn volles_codex_fenster_ist_erschoepft_bis_zum_reset() {
        let now = unix_now();
        let voll = codex(json!({"primary": {"used_per_mille": 1000, "resets_at": now + 600}}));
        assert_eq!(aktualisiere_snapshot(voll).backends[0].status, "exhausted");
        let alt = codex(json!({"primary": {"used_per_mille": 1000, "resets_at": now - 1}}));
        assert_eq!(aktualisiere_snapshot(alt).backends[0].status, "ok");
        let knapp = codex(json!({"secondary": {"used_per_mille": 850, "resets_at": now + 600}}));
        assert_eq!(aktualisiere_snapshot(knapp).backends[0].status, "low");
        // Beim Abruf als "low" eingestuft, inzwischen ist das Fenster zurueckgesetzt.
        let mut veraltet =
            codex(json!({"primary": {"used_per_mille": 1000, "resets_at": now - 1}}));
        veraltet.backends[0].status = "low".to_owned();
        assert_eq!(aktualisiere_snapshot(veraltet).backends[0].status, "ok");
    }

    #[test]
    fn statuszeile_schreibt_hoechstens_einmal_je_minute_und_scheitert_nie() {
        let dir = std::env::temp_dir().join(format!("kalnor-statusline-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let eingabe = r#"{"model":{"display_name":"Opus"},"rate_limits":{"five_hour":{"used_percentage":12.4,"resets_at":1900000000},"seven_day":{"used_percentage":40,"resets_at":1900100000}}}"#;
        assert_eq!(
            super::statuszeile(eingabe, Some(&dir)),
            "Opus | 5 h 12 % | Woche 40 %"
        );
        assert_eq!(
            super::statuszeile(eingabe, Some(&dir)),
            "Opus | 5 h 12 % | Woche 40 %"
        );
        let ledger = kalnor_ledger::SqliteLedger::oeffnen(dir.join("ledger.sqlite")).unwrap();
        let anzahl: usize = {
            use kalnor_ledger::EventStore;
            ledger
                .lauf_ids()
                .unwrap()
                .iter()
                .map(|id| ledger.ereignisse(id).unwrap().len())
                .sum()
        };
        assert_eq!(anzahl, 1);
        // Nur die Claude-Quelle: `laden` fragt auch codex, Anbieter und lokale Server ab.
        let claude = super::Kontingente::neu(dir.clone())
            .claude_snapshot(&ledger)
            .unwrap();
        assert_eq!(claude.source, "claude_statusline");
        assert_eq!(claude.values["windows"].as_array().unwrap().len(), 2);
        // Fehlendes Feld, kaputtes JSON, kein Datenverzeichnis: trotzdem eine Zeile.
        assert_eq!(
            super::statuszeile(r#"{"model":{"display_name":"Sonnet"}}"#, None),
            "Sonnet"
        );
        assert_eq!(super::statuszeile("kein json", None), "Claude");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn fake_service(
        expected_path: &'static str,
        expected_auth: &'static str,
        status: u16,
        body: String,
    ) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("fake listener");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("fake request");
            let mut puffer = [0_u8; 4096];
            let read = stream.read(&mut puffer).expect("request read");
            let req = String::from_utf8_lossy(&puffer[..read]);
            assert!(
                req.starts_with(&format!("GET {expected_path} HTTP/1.1")),
                "{req}"
            );
            assert!(
                req.to_ascii_lowercase()
                    .contains(&expected_auth.to_ascii_lowercase()),
                "{req}"
            );
            write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("response");
        });
        (base, handle)
    }

    #[test]
    fn fal_balance_faelle_und_schluesselschutz() {
        use kalnor_protokoll::ereignis::QuotaArt;
        for (body, status_soll, mikro_soll, avail_soll) in [
            (
                r#"{"credits":{"current_balance":12.5,"currency":"USD"}}"#,
                "ok",
                12_500_000_u64,
                true,
            ),
            (
                r#"{"credits":{"current_balance":"0.50","currency":"USD"}}"#,
                "low",
                500_000_u64,
                true,
            ),
            (
                r#"{"credits":{"current_balance":0,"currency":"USD"}}"#,
                "empty",
                0_u64,
                false,
            ),
        ] {
            let (base, server) = fake_service(
                "/v1/account/billing?expand=credits",
                "authorization: key fal-fake-key",
                200,
                body.to_owned(),
            );
            let res = super::fetch_service_balance_at("fal", &base, "fal-fake-key").expect("ok");
            server.join().expect("server");
            assert_eq!(res.status, status_soll);
            assert_eq!(res.values["currency"], "USD");
            assert_eq!(res.values["available_balance"], mikro_soll);
            assert_eq!(res.values["is_available"], avail_soll);
            assert_eq!(
                super::status_aus_beobachtung("fal", QuotaArt::Balance, &res.values, 1),
                status_soll
            );
            assert!(
                !serde_json::to_string(&res)
                    .unwrap()
                    .contains("fal-fake-key")
            );
        }

        let (base, server) = fake_service(
            "/v1/account/billing?expand=credits",
            "authorization: key fal-fake-key",
            403,
            r#"{"error":"forbidden"}"#.to_owned(),
        );
        let err = super::fetch_service_balance_at("fal", &base, "fal-fake-key").unwrap_err();
        server.join().expect("server");
        assert!(
            err.contains("403") && err.contains("/v1/account/billing"),
            "{err}"
        );
        assert!(!err.contains("fal-fake-key"));
    }

    #[test]
    fn tripo3d_balance_credits_usd_und_fehler() {
        use kalnor_protokoll::ereignis::QuotaArt;
        for (balance, status_soll, balance_text, avail_soll) in [
            ("10000", "ok", "10000", true),
            ("99", "low", "99", true),
            ("0", "empty", "0", false),
        ] {
            let body = format!(r#"{{"code":0,"data":{{"balance":{balance},"frozen":0}}}}"#);
            let (base, server) = fake_service(
                "/v3/account/balance",
                "authorization: bearer tripo-fake-key",
                200,
                body,
            );
            let res =
                super::fetch_service_balance_at("tripo3d", &base, "tripo-fake-key").expect("ok");
            server.join().expect("server");
            assert_eq!(res.status, status_soll);
            assert_eq!(res.values["credits"]["balance"], balance_text);
            assert_eq!(res.values["credits"]["has_credits"], avail_soll);
            assert_eq!(res.values["is_available"], avail_soll);
            assert_eq!(
                super::status_aus_beobachtung("tripo3d", QuotaArt::Balance, &res.values, 1),
                status_soll
            );
            assert!(
                !serde_json::to_string(&res)
                    .unwrap()
                    .contains("tripo-fake-key")
            );
        }

        // Beispiel der Tripo-Abrechnungsseite.
        let (base, server) = fake_service(
            "/v3/account/balance",
            "authorization: bearer tripo-fake-key",
            200,
            r#"{"code":0,"data":{"balance":720,"frozen":0,"currency":"USD"}}"#.to_owned(),
        );
        let res =
            super::fetch_service_balance_at("tripo3d", &base, "tripo-fake-key").expect("Saldo");
        server.join().expect("server");
        assert_eq!(res.values["available_balance"], 7_200_000);
        assert_eq!(res.values["currency"], "USD");

        // API-Fehler code != 0
        let (base, server) = fake_service(
            "/v3/account/balance",
            "authorization: bearer tripo-fake-key",
            200,
            r#"{"code":1004,"message":"invalid"}"#.to_owned(),
        );
        let err = super::fetch_service_balance_at("tripo3d", &base, "tripo-fake-key").unwrap_err();
        server.join().expect("server");
        assert!(err.contains("1004"), "{err}");
    }

    #[test]
    fn uebergrosse_guthabenwerte_werden_abgelehnt() {
        let (base, server) = fake_service(
            "/v1/account/billing?expand=credits",
            "authorization: key fal-fake-key",
            200,
            r#"{"credits":{"current_balance":1e305,"currency":"USD"}}"#.to_owned(),
        );
        let err = super::fetch_service_balance_at("fal", &base, "fal-fake-key").unwrap_err();
        server.join().expect("server");
        assert_eq!(err, "Balance-Antwort ungueltig");

        let (base, server) = fake_service(
            "/v3/account/balance",
            "authorization: bearer tripo-fake-key",
            200,
            r#"{"code":0,"data":{"balance":1e20,"frozen":0}}"#.to_owned(),
        );
        let err = super::fetch_service_balance_at("tripo3d", &base, "tripo-fake-key").unwrap_err();
        server.join().expect("server");
        assert_eq!(err, "Balance-Antwort ungueltig");
    }

    #[test]
    fn parse_agy_usage_stream_parst_reale_antigravity_ausgabe() {
        let stream = concat!(
            "noise line before json\n",
            r#"{"event":"session_start","session":"abc"}"#,
            "\n",
            r#"{"event":"command_result","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.37352970242500305,"reset_time":"2026-12-08T09:01:39Z"},{"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.7381893396377563,"reset_time":"2026-12-03T17:35:31Z"}]},{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"},{"id":"3p-5h","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}]}]}}}"#,
            "\n"
        );
        let values = super::parse_agy_usage_stream(stream).expect("valid agy usage stream");
        let buckets = values["buckets"].as_array().expect("buckets array");
        assert_eq!(buckets.len(), 2);

        assert_eq!(buckets[0]["id"], "gemini");
        assert_eq!(buckets[0]["name"], "Gemini Models");
        assert_eq!(buckets[0]["primary"]["used_per_mille"], 262);
        assert_eq!(buckets[0]["primary"]["window_minutes"], 300);
        assert!(buckets[0]["primary"]["resets_at"].is_u64());
        assert_eq!(buckets[0]["secondary"]["used_per_mille"], 626);
        assert_eq!(buckets[0]["secondary"]["window_minutes"], 10080);
        assert!(buckets[0]["secondary"]["resets_at"].is_u64());

        assert_eq!(buckets[1]["id"], "3p");
        assert_eq!(buckets[1]["name"], "Claude and GPT models");
        assert_eq!(buckets[1]["primary"]["used_per_mille"], 0);
        assert_eq!(buckets[1]["primary"]["window_minutes"], 300);
        assert!(
            buckets[1]["primary"].get("resets_at").is_none(),
            "Epoch-0 darf nicht als resets_at gespeichert werden"
        );
        assert_eq!(buckets[1]["secondary"]["used_per_mille"], 0);
        assert_eq!(buckets[1]["secondary"]["window_minutes"], 10080);
        assert!(buckets[1]["secondary"].get("resets_at").is_none());

        assert_eq!(super::agy_status_aus_werten(&values), "ok");
    }

    #[test]
    fn parse_agy_usage_stream_lehnt_ungueltige_und_leere_eingaben_ab() {
        assert!(super::parse_agy_usage_stream("").is_none());
        assert!(super::parse_agy_usage_stream("not json\n{\"event\":\"other\"}\n").is_none());
        assert!(
            super::parse_agy_usage_stream(
                r#"{"event":"command_result","command":{"name":"usage","data":{"groups":[]}}}"#
            )
            .is_none()
        );
        assert!(
            super::parse_agy_usage_stream(
                r#"{"event":"command_result","command":{"name":"usage","data":{"groups":[{"name":"Broken","buckets":[{"id":"x-5h","window":"5h"}]}]}}}"#
            )
            .is_none()
        );

        let grenzen = r#"{"event":"command_result","command":{"name":"usage","data":{"groups":[{"name":"Bounds","buckets":[{"id":"b-5h","window":"5h","remaining_fraction":0.0},{"id":"b-weekly","window":"weekly","remaining_fraction":-0.5}]}]}}}"#;
        let parsed = super::parse_agy_usage_stream(grenzen).expect("clamped bounds");
        assert_eq!(parsed["buckets"][0]["primary"]["used_per_mille"], 1000);
        assert_eq!(parsed["buckets"][0]["secondary"]["used_per_mille"], 1000);
        assert_eq!(super::agy_status_aus_werten(&parsed), "exhausted");

        let ueber_eins = r#"{"event":"command_result","command":{"name":"usage","data":{"groups":[{"name":"Over","buckets":[{"id":"o-5h","window":"5h","remaining_fraction":1.5}]}]}}}"#;
        let parsed_over = super::parse_agy_usage_stream(ueber_eins).expect("clamped > 1");
        assert_eq!(parsed_over["buckets"][0]["primary"]["used_per_mille"], 0);
        assert_eq!(super::agy_status_aus_werten(&parsed_over), "ok");
    }

    #[test]
    fn parse_claude_auth_status_prueft_logged_in() {
        assert_eq!(
            super::parse_claude_auth_status(r#"{"loggedIn":true,"email":"a@b"}"#),
            Some(true)
        );
        assert_eq!(
            super::parse_claude_auth_status(r#"{"loggedIn":false}"#),
            Some(false)
        );
        assert_eq!(super::parse_claude_auth_status(""), None);
        assert_eq!(super::parse_claude_auth_status("ungueltig"), None);
    }

    #[test]
    fn claude_probe_beobachtung_ist_schema_konform() {
        let dir = tempfile::tempdir().unwrap();
        let item = BackendKontingent {
            backend: "claude".to_owned(),
            status: "ok".to_owned(),
            kind: "window".to_owned(),
            values: json!({"is_available": true}),
            source: "claude_auth_status".to_owned(),
            observed_at: Some(unix_now()),
            age_seconds: Some(0),
            error: None,
        };
        super::probe_speichern(dir.path(), &item).expect("claude_auth_status schema-konform");
    }
}
