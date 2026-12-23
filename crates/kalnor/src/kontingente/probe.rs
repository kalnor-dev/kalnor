//! Aktive Einzelnutzungs-Proben (`kalnor settings check`).

use std::path::Path;

use kalnor_protocol::RunId;
use serde::Serialize;
use serde_json::{Value, json};

use super::balance::{BalanceFehler, balance_art, fetch_balance_typisiert, fetch_local};
use super::{
    BackendKontingent, agy_status_aus_werten, agy_usage_live, beobachtung_protokollieren,
    hoechste_auslastung, ledger_zum_schreiben, unix_now,
};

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
    /// Name des geprüften Backends.
    pub backend: String,
    /// Klassifiziertes Ergebnis der Probe.
    pub kategorie: ProbeKategorie,
    /// HTTP-Status, soweit eine Antwort kam.
    pub http_status: Option<u16>,
    /// Fehlerklasse nach Anbieter P6 (`FehlerKlasse`), je Ausgang ausser `ok`.
    pub fehlerklasse: Option<kalnor_protocol::FehlerKlasse>,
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
pub(super) fn klasse_fuer_status(
    profil: &kalnor_provider::AnbieterProfil,
    status: u16,
) -> kalnor_protocol::FehlerKlasse {
    let antwort = kalnor_provider::ApiAntwort {
        status,
        koerper: Value::Null,
        fehler_code: None,
        fehler_text: String::new(),
        retry_after: None,
    };
    kalnor_provider::fehlerklasse::klassifiziere_antwort(profil, &antwort)
        .unwrap_or(kalnor_protocol::FehlerKlasse::Other)
}

/// Kategorie und Klasse eines gescheiterten Abrufs.
pub(super) fn probe_aus_fehler(
    profil: &kalnor_provider::AnbieterProfil,
    fehler: BalanceFehler,
) -> (ProbeKategorie, Option<u16>, kalnor_protocol::FehlerKlasse) {
    use kalnor_protocol::FehlerKlasse;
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
pub(super) fn probe_beobachtung(
    backend: &str,
    ergebnis: &ProbeErgebnis,
    kind: &str,
) -> BackendKontingent {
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
///
/// # Errors
///
/// Gibt [`ProbeAblehnung`] zurück, wenn das Backend keine Probe unterstützt, eine
/// Basis-URL-Überschreibung aktiv ist, der Schlüssel fehlt oder die Beobachtung nicht
/// gespeichert werden kann.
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
pub(super) fn pruefen_codex(daten: &Path) -> Result<ProbeErgebnis, ProbeAblehnung> {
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
                fehlerklasse: Some(kalnor_protocol::FehlerKlasse::Other),
            };
            let item = probe_beobachtung("codex", &ergebnis, "window");
            (ergebnis, item)
        }
    };
    probe_speichern(daten, &beobachtung)?;
    Ok(ergebnis)
}

pub(super) fn pruefen_agy(daten: &Path) -> Result<ProbeErgebnis, ProbeAblehnung> {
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
                fehlerklasse: Some(kalnor_protocol::FehlerKlasse::Other),
            };
            let item = probe_beobachtung("agy", &ergebnis, "window");
            (ergebnis, item)
        }
    };
    probe_speichern(daten, &beobachtung)?;
    Ok(ergebnis)
}

pub(super) fn parse_claude_auth_status(stdout: &str) -> Option<bool> {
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

pub(super) fn pruefen_claude(daten: &Path) -> Result<ProbeErgebnis, ProbeAblehnung> {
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
            fehlerklasse: Some(kalnor_protocol::FehlerKlasse::Other),
        };
        let item = probe_beobachtung("claude", &ergebnis, "window");
        (ergebnis, item)
    };
    probe_speichern(daten, &beobachtung)?;
    Ok(ergebnis)
}

pub(super) fn pruefen_local(daten: &Path) -> Result<ProbeErgebnis, ProbeAblehnung> {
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
                fehlerklasse: Some(kalnor_protocol::FehlerKlasse::Other),
            };
            let item = probe_beobachtung("local", &ergebnis, "window");
            (ergebnis, item)
        }
    };
    probe_speichern(daten, &beobachtung)?;
    Ok(ergebnis)
}

pub(super) fn probe_speichern(
    daten: &Path,
    item: &BackendKontingent,
) -> Result<(), ProbeAblehnung> {
    let ledger = ledger_zum_schreiben(daten).map_err(|_| ProbeAblehnung::Speichern)?;
    let run = RunId::neu().map_err(|_| ProbeAblehnung::Speichern)?;
    beobachtung_protokollieren(&ledger, &run, item).map_err(|_| ProbeAblehnung::Speichern)
}
