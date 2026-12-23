//! Guthaben-, Service-, Lokal- und Codex-Rollout-Abfragen fuer Kontingente.

use std::fs;
use std::path::{Path, PathBuf};

use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protocol::Payload;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{BackendKontingent, REQUEST_TIMEOUT, parse_timestamp, unix_now};

/// Guthabenart (`balance.kind`) des eingebetteten Registry-Eintrags; `None` ohne Eintrag oder
/// ohne Guthabenabfrage.
pub(super) fn balance_art(backend: &str) -> Option<&'static str> {
    crate::backend::registry_anbieter(backend)?
        .balance
        .as_ref()
        .map(|g| g.kind.as_str())
}

pub(super) fn fetch_balance(backend: &str) -> Result<BackendKontingent, &'static str> {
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
pub(super) enum BalanceFehler {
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

pub(super) fn fetch_balance_at(
    backend: &str,
    kind: &str,
    base: &str,
    path: &str,
    key: &str,
) -> Result<BackendKontingent, &'static str> {
    fetch_balance_typisiert(backend, kind, base, path, key).map_err(BalanceFehler::text)
}

pub(super) fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(REQUEST_TIMEOUT))
        .timeout_recv_body(Some(REQUEST_TIMEOUT))
        .timeout_global(Some(REQUEST_TIMEOUT))
        .max_redirects(0)
        .build()
        .into()
}

pub(super) fn fetch_balance_typisiert(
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

pub(super) fn service_base_url(standard: &str) -> Result<String, String> {
    // Der Schluessel geht nie an eine fremde Adresse aus `KALNOR_PROVIDER_BASE_URL` (E7).
    kalnor_provider::basis_url_ueberschreibung_pruefen()
        .map_err(|_| "Basis-URL-Überschreibung ist keine Loopback-Adresse".to_owned())?;
    Ok(std::env::var(kalnor_provider::BASE_URL_VARIABLE)
        .ok()
        .filter(|wert| !wert.is_empty())
        .unwrap_or_else(|| standard.to_owned()))
}

pub(super) fn fetch_service_balance(service: &str, key: &str) -> Result<BackendKontingent, String> {
    let standard = match service {
        "fal" => "https://api.fal.ai",
        "tripo3d" => "https://openapi.tripo3d.ai",
        _ => return Err("Dienst unbekannt".to_owned()),
    };
    let base = service_base_url(standard)?;
    fetch_service_balance_at(service, &base, key)
}

pub(super) fn fetch_service_balance_at(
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

pub(super) fn fetch_local() -> Result<BackendKontingent, &'static str> {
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
pub(super) struct CodexLine {
    timestamp: Option<String>,
    rate_limits: Option<CodexLimits>,
    payload: Option<CodexPayload>,
}
#[derive(Deserialize)]
pub(super) struct CodexPayload {
    rate_limits: Option<CodexLimits>,
}
#[derive(Deserialize)]
pub(super) struct CodexLimits {
    primary: Option<CodexWindow>,
    secondary: Option<CodexWindow>,
}
#[derive(Deserialize)]
pub(super) struct CodexWindow {
    used_percent: Option<f64>,
    window_minutes: Option<u64>,
    resets_at: Option<u64>,
}

pub(super) fn latest_rate_limits(root: &Path) -> Option<(Value, u64)> {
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

pub(super) fn codex_limits_value(limits: CodexLimits) -> Option<Value> {
    let mut values = serde_json::Map::new();
    if let Some(primary) = limits.primary.and_then(codex_window_value) {
        values.insert("primary".to_owned(), primary);
    }
    if let Some(secondary) = limits.secondary.and_then(codex_window_value) {
        values.insert("secondary".to_owned(), secondary);
    }
    (!values.is_empty()).then_some(Value::Object(values))
}
pub(super) fn codex_window_value(window: CodexWindow) -> Option<Value> {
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
pub(super) fn latest_codex_rejection(ledger: &SqliteLedger) -> Option<u64> {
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
                    if rate.status == kalnor_protocol::ereignis::RatenlimitStatus::Rejected
            ) && let Some(ts) = parse_timestamp(&event.ts)
            {
                latest = latest.max(Some(ts));
            }
        }
    }
    latest
}

pub(super) fn latest_codex_ledger(ledger: &SqliteLedger) -> Option<(Value, u64)> {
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

pub(super) fn collect_rollouts(root: &Path, found: &mut Vec<PathBuf>) {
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

pub(super) fn read_json_limited(body: &mut ureq::Body) -> Result<Value, ()> {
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
pub(super) fn parse_nonneg_f64(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(|number| {
            number
                .as_f64()
                .or_else(|| number.as_str().and_then(|text| text.parse::<f64>().ok()))
        })
        .filter(|number| number.is_finite() && *number >= 0.0)
}

pub(super) fn f64_zu_u64(wert: f64) -> Option<u64> {
    let gerundet = wert.round();
    if gerundet.is_finite() && (0.0..=9_007_199_254_740_991.0_f64).contains(&gerundet) {
        Some(gerundet as u64)
    } else {
        None
    }
}

pub(super) fn f64_zu_mikro(wert: f64) -> Option<u64> {
    f64_zu_u64(wert * 1_000_000.0)
}

pub(super) fn number_or_unknown(value: Option<&Value>) -> Value {
    parse_nonneg_f64(value)
        .and_then(f64_zu_mikro)
        .map(|mikro| json!(mikro))
        .unwrap_or_else(|| json!("unknown"))
}

pub(super) fn balance_status(kind: &str, values: &Value) -> &'static str {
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
