//! Gemeinsame, synchrone Kontingent-Abfrage fuer CLI und Arbeitsflaeche.
//!
//! Antworten werden 60 Sekunden im Prozess gehalten; einzelne Quellen werden
//! mit einem Zeitlimit von 10 Sekunden abgefragt. Zugangsdaten bleiben lokal.

mod balance;
mod probe;
#[cfg(test)]
mod tests;

pub use probe::{
    PROBE_BASIS_URL_ENV, PROBE_QUELLE, ProbeAblehnung, ProbeErgebnis, ProbeKategorie,
    probe_kategorie_aus_quelle, pruefen, ueberschreibung_aktiv, ueberschreibung_variable,
};

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protocol::ereignis::{NeuesEreignis, QuotaArt, QuotaBeobachtet};
use kalnor_protocol::{Payload, RunId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use balance::{
    balance_art, balance_status, fetch_balance, fetch_local, fetch_service_balance,
    latest_codex_ledger, latest_codex_rejection, latest_rate_limits,
};

pub(super) const CACHE_TTL: Duration = Duration::from_secs(60);
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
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

/// Momentaufnahme der beobachteten Kontingente über alle Backends und Dienste.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct KontingenteSnapshot {
    /// Zeitpunkt der Abfrage als Unix-Sekunden.
    pub observed_at: u64,
    /// Kontingentstatus je Backend.
    pub backends: Vec<BackendKontingent>,
    /// Kontingentstatus optionaler Zusatzdienste.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<BackendKontingent>,
    /// Hinweise zur Abfrage, z. B. wenn eine Beobachtung nicht gespeichert werden konnte. Die
    /// Werte oben gelten trotzdem; leer wird das Feld nicht ausgegeben.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hinweise: Vec<String>,
}

/// Beobachteter Kontingentstand eines einzelnen Backends oder Dienstes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BackendKontingent {
    /// Name des Backends bzw. Dienstes.
    pub backend: String,
    /// Normalisierter Status (`ok`, `low`, `exhausted` oder `unknown`).
    pub status: String,
    /// Art des Kontingents (`window`, `balance`, usw.).
    pub kind: String,
    /// Normalisierte Nutzdaten des Kontingents.
    pub values: Value,
    /// Quelle der Beobachtung.
    pub source: String,
    /// Beobachtungszeitpunkt als Unix-Sekunden.
    pub observed_at: Option<u64>,
    /// Alter der Beobachtung in Sekunden.
    pub age_seconds: Option<u64>,
    /// Optionale redigierte Fehlerkennung.
    pub error: Option<String>,
}

/// Fehler beim Laden oder Speichern von Kontingentbeobachtungen.
#[derive(Debug)]
pub enum KontingenteFehler {
    /// Fehler beim Schreiben oder Lesen im Ledger.
    Ledger(kalnor_ledger::EventStoreFehler),
    /// Datenordner oder Ledger liessen sich nicht anlegen oder oeffnen (Grund ohne Geheimnisse).
    Oeffnen(String),
    /// Fehler beim Erzeugen einer Lauf-ID für die Beobachtung.
    RunId(kalnor_protocol::RunIdFehler),
    /// Der interne Cache-Mutex ist vergiftet oder nicht verfügbar.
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
pub(super) fn grund_text(roh: &str) -> String {
    let gefiltert = kalnor_security::filtern(roh);
    let einzeilig: String = gefiltert.split_whitespace().collect::<Vec<_>>().join(" ");
    einzeilig.chars().take(300).collect()
}

#[derive(Clone)]
pub(super) struct CacheEintrag {
    snapshot: KontingenteSnapshot,
    inserted: Instant,
}

/// Prozessweiter Cache und Abfrageschicht. Ein `Kontingente`-Wert wird von
/// CLI und Web gemeinsam gehalten.
pub struct Kontingente {
    daten: PathBuf,
    cache: Mutex<Option<CacheEintrag>>,
}

struct AgyLedgerStand {
    latest_by_window: std::collections::BTreeMap<String, (u64, Value, bool)>,
    latest_at: u64,
    latest_source: &'static str,
    latest_buckets: Option<(u64, Value, String)>,
}

impl Kontingente {
    /// Erzeugt einen neuen Kontingente-Cache für das angegebene Datenverzeichnis.
    #[must_use]
    pub fn neu(daten: PathBuf) -> Self {
        Self {
            daten,
            cache: Mutex::new(None),
        }
    }

    /// Liefert einen Snapshot; `refresh` fordert sofortige Abfragen an, mit einem Zeitlimit von 10 Sekunden je Anbieter.
    ///
    /// # Errors
    ///
    /// Gibt [`KontingenteFehler`] zurück, wenn der Cache-Mutex vergiftet ist, das Ledger
    /// nicht geöffnet oder keine Beobachtungs-Lauf-ID erzeugt werden kann.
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
            kalnor_security::aktiven_schluessel_merken(env_var, &key);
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
                                kalnor_protocol::ereignis::RatenlimitStatus::Rejected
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

    fn agy_ledger_sammeln(ledger: &SqliteLedger) -> Result<AgyLedgerStand, &'static str> {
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
                            kalnor_protocol::ereignis::RatenlimitStatus::Rejected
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
        Ok(AgyLedgerStand {
            latest_by_window,
            latest_at,
            latest_source,
            latest_buckets,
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
        let AgyLedgerStand {
            latest_by_window,
            latest_at,
            latest_source,
            latest_buckets,
        } = Self::agy_ledger_sammeln(ledger)?;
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

pub(super) fn agy_status_aus_werten(values: &Value) -> &'static str {
    let used = hoechste_auslastung(values);
    if used.is_some_and(|v| v >= 1000) {
        "exhausted"
    } else if used.is_some_and(|v| v > 800) {
        "low"
    } else {
        "ok"
    }
}

pub(super) fn agy_usage_live() -> Option<Value> {
    let ausgabe = crate::einstellungen::sonde::ausfuehren(
        crate::einstellungen::sonde::Sondenart::AgyUsage,
        &crate::agy::agy_programm(),
        None,
        None,
    )
    .ok()?;
    parse_agy_usage_stream(&ausgabe.stdout)
}

fn parse_agy_usage_group(group: &Value) -> Option<Value> {
    let group_name = group
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_buckets = group.get("buckets").and_then(Value::as_array)?;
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
        return None;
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
    Some(Value::Object(topf))
}

/// Parst die JSONL-Ausgabe von `agy -p /usage --output-format stream-json` in das
/// normalisierte `buckets`-Format ohne Gleitkommazahlen.
pub(super) fn parse_agy_usage_stream(stdout: &str) -> Option<Value> {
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
        let buckets: Vec<Value> = groups.iter().filter_map(parse_agy_usage_group).collect();
        if !buckets.is_empty() {
            parsed_buckets = Some(buckets);
        }
    }
    parsed_buckets.map(|buckets| json!({ "buckets": buckets }))
}

/// Hoechste Auslastung (Promille) ueber Hauptfenster und alle Toepfe.
pub(super) fn hoechste_auslastung(values: &Value) -> Option<u64> {
    fenster_liste(values, unix_now(), false).into_iter().max()
}

/// Auslastungen (Promille) aller Fenster; mit `nur_gueltige` ohne bereits
/// zurueckgesetzte (Reset verstrichen).
pub(super) fn fenster_liste(values: &Value, now: u64, nur_gueltige: bool) -> Vec<u64> {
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
pub(super) const STATUSLINE_QUELLE: &str = "claude_statusline";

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

pub(super) fn statuszeile_protokollieren(daten: &Path, fenster: Vec<Value>) -> Result<(), ()> {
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
pub(super) fn beobachtung_protokollieren(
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
pub(super) fn ledger_zum_schreiben(daten: &Path) -> Result<Arc<SqliteLedger>, KontingenteFehler> {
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
pub(super) fn backend_namen() -> Vec<&'static str> {
    let mut namen: Vec<&'static str> = crate::backend::Backend::alle()
        .iter()
        .filter(|b| b.eintrag().is_some())
        .map(|b| b.name())
        .collect();
    namen.extend(["codex", "claude", "agy", "local"]);
    namen
}

pub(super) fn ist_anbieter(backend: &str) -> bool {
    crate::backend::Backend::anbieter(backend).is_some()
}

pub(super) fn unknown_owned(backend: &str, kind: &str, error: String) -> BackendKontingent {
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

pub(super) fn unknown(backend: &str, error: &'static str) -> BackendKontingent {
    let kind = if ist_anbieter(backend) {
        "balance"
    } else {
        "window"
    };
    unknown_owned(backend, kind, error.to_owned())
}

pub(super) fn leer() -> KontingenteSnapshot {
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
pub(super) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
pub(super) fn timestamp() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}
pub(super) fn parse_timestamp(ts: &str) -> Option<u64> {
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
    art: kalnor_protocol::ereignis::QuotaArt,
    values: &Value,
    observed_at: u64,
) -> String {
    use kalnor_protocol::ereignis::QuotaArt;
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

pub(super) fn aktualisiere_snapshot(mut snapshot: KontingenteSnapshot) -> KontingenteSnapshot {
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
