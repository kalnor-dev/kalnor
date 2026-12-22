//! Fehlerklassen des Provider-Adapters (contract 0.20.0): Abbildung von HTTP-Antworten und
//! Provider-Fehlern auf `FehlerKlasse` und `run_finished.failure`. Reine Funktionen.

use kalnor_protokoll::{FehlerKlasse, LaufFehler, Wert};

use crate::client::ApiAntwort;
use crate::fehler::ProviderFehler;
use crate::profil::{AnbieterProfil, Protokoll};

fn enthaelt(liste: &[String], code: Option<&str>) -> bool {
    code.is_some_and(|code| liste.iter().any(|erwartet| erwartet == code))
}

/// Erkennt eine Kontextueberschreitung im Fehlertext eines 400 (nur zum Abgleich, der Text
/// wird nirgends gespeichert).
fn meldet_kontext(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "context length",
        "context_length",
        "maximum context",
        "context window",
        // Anthropic (400 `invalid_request_error`, aus Nutzerberichten, nicht aus der Doku):
        // "prompt is too long: N tokens > M maximum" und
        // "input length and `max_tokens` exceed context limit".
        "prompt is too long",
        "exceed context limit",
    ]
    .iter()
    .any(|muster| text.contains(muster))
}

/// Erkennt leeres Guthaben im Text eines 400 (Anthropic meldet es als `invalid_request_error`:
/// "Your credit balance is too low ..."; aus Nutzerberichten, nicht aus der Doku).
fn meldet_guthaben(text: &str) -> bool {
    text.to_ascii_lowercase()
        .contains("credit balance is too low")
}

/// Klasse einer HTTP-Antwort; `None` bei Erfolg (2xx ohne Guthabenregel).
///
/// Reihenfolge: Guthaben (Registry), Erfolg, Codes der Registry, dann der Status.
#[must_use]
pub fn klassifiziere_antwort(
    profil: &AnbieterProfil,
    antwort: &ApiAntwort,
) -> Option<FehlerKlasse> {
    let code = antwort.fehler_code.as_deref();
    if profil.quota_fehler.trifft_zu(antwort.status, code) {
        return Some(FehlerKlasse::Billing);
    }
    if (200..300).contains(&antwort.status) {
        return None;
    }
    let regeln = &profil.fehler;
    if enthaelt(&regeln.quota_window_codes, code) {
        return Some(FehlerKlasse::QuotaWindow);
    }
    if enthaelt(&regeln.overload_codes, code) {
        return Some(FehlerKlasse::Overloaded);
    }
    if enthaelt(&regeln.rate_limit_codes, code) {
        return Some(FehlerKlasse::RateLimited);
    }
    if enthaelt(&regeln.context_codes, code) {
        return Some(FehlerKlasse::ContextLength);
    }
    if enthaelt(&regeln.policy_codes, code) {
        return Some(FehlerKlasse::Policy);
    }
    Some(match antwort.status {
        401 | 403 => FehlerKlasse::Auth,
        402 => FehlerKlasse::Billing,
        // Anthropic: 413 `request_too_large` ist die Groesse in Bytes, nicht die Kontextlaenge
        // in Token (die kommt als 400 oder `model_context_window_exceeded`).
        413 if profil.protokoll == Protokoll::AnthropicMessages => FehlerKlasse::InvalidRequest,
        413 => FehlerKlasse::ContextLength,
        400 if meldet_guthaben(&antwort.fehler_text) => FehlerKlasse::Billing,
        429 => FehlerKlasse::RateLimited,
        500..=599 => FehlerKlasse::Overloaded,
        400 if meldet_kontext(&antwort.fehler_text) => FehlerKlasse::ContextLength,
        400..=499 => FehlerKlasse::InvalidRequest,
        _ => FehlerKlasse::Other,
    })
}

/// Klasse eines Provider-Fehlers; `None` fuer Ausgaenge ohne Fehlerklasse (Zeitlimit,
/// Budget, Abbruch).
#[must_use]
pub fn klasse_von(fehler: &ProviderFehler) -> Option<FehlerKlasse> {
    match fehler {
        ProviderFehler::Http { klasse, .. } => Some(*klasse),
        ProviderFehler::Guthaben => Some(FehlerKlasse::Billing),
        ProviderFehler::Netzwerk(_)
        | ProviderFehler::LokalNichtErreichbar
        | ProviderFehler::LokalStart(_) => Some(FehlerKlasse::Overloaded),
        // Verbindungsabriss und Leerlauf wie ein Netzfehler; ein ungueltiger Strom nicht.
        ProviderFehler::Strom(grund)
            if matches!(grund.as_str(), "leerlauf" | "verbindung" | "ohne_ende") =>
        {
            Some(FehlerKlasse::Overloaded)
        }
        ProviderFehler::ModellFehlt(_) => Some(FehlerKlasse::InvalidRequest),
        ProviderFehler::Zeitueberschritten
        | ProviderFehler::Budget(_)
        | ProviderFehler::Abgebrochen => None,
        _ => Some(FehlerKlasse::Other),
    }
}

/// Baut `run_finished.failure` fuer einen Provider-Fehler. Enthaelt nie Freitext des
/// Anbieters; der Code ist bereinigt.
#[must_use]
pub fn fehler_ursache(fehler: &ProviderFehler, profil: &AnbieterProfil) -> LaufFehler {
    let klasse = klasse_von(fehler).unwrap_or(FehlerKlasse::Other);
    let mut ursache = LaufFehler::neu(klasse, &profil.name);
    ursache.model = Wert::Bekannt(profil.modell.clone());
    match fehler {
        ProviderFehler::Http {
            status,
            code,
            retry_after,
            ..
        } => {
            if (100..=599).contains(status) {
                ursache.http_status = Wert::Bekannt(*status);
            }
            ursache.code = LaufFehler::code_bereinigt(code.as_deref());
            if let Some(sekunden) = retry_after {
                ursache.retry_after_ms = Wert::Bekannt(sekunden.saturating_mul(1000));
            }
        }
        ProviderFehler::Netzwerk(_) => ursache.code = Wert::Bekannt("network_error".to_owned()),
        ProviderFehler::Strom(grund) => {
            ursache.code = LaufFehler::code_bereinigt(Some(&format!("stream_{grund}")));
        }
        ProviderFehler::LokalNichtErreichbar => {
            ursache.code = Wert::Bekannt("unreachable".to_owned());
        }
        ProviderFehler::LokalStart(_) => {
            ursache.code = Wert::Bekannt("local_start_failed".to_owned());
        }
        ProviderFehler::ModellFehlt(_) => ursache.code = Wert::Bekannt("model_missing".to_owned()),
        ProviderFehler::AusgabeAbgeschnitten => {
            ursache.code = Wert::Bekannt("output_truncated".to_owned());
        }
        _ => {}
    }
    ursache
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn antwort(status: u16, code: Option<&str>, text: &str) -> ApiAntwort {
        ApiAntwort {
            status,
            koerper: json!({}),
            fehler_code: code.map(str::to_owned),
            fehler_text: text.to_owned(),
            retry_after: None,
        }
    }

    #[test]
    fn tabelle_status_zu_klasse() {
        let profil = AnbieterProfil::deepseek("m".to_owned());
        let fall = |status, code: Option<&str>, text: &str| {
            klassifiziere_antwort(&profil, &antwort(status, code, text))
        };
        assert_eq!(fall(200, None, ""), None);
        assert_eq!(fall(401, None, ""), Some(FehlerKlasse::Auth));
        assert_eq!(fall(403, None, ""), Some(FehlerKlasse::Auth));
        assert_eq!(fall(402, None, ""), Some(FehlerKlasse::Billing));
        assert_eq!(fall(429, None, ""), Some(FehlerKlasse::RateLimited));
        assert_eq!(fall(500, None, ""), Some(FehlerKlasse::Overloaded));
        assert_eq!(fall(503, None, ""), Some(FehlerKlasse::Overloaded));
        assert_eq!(fall(529, None, ""), Some(FehlerKlasse::Overloaded));
        assert_eq!(fall(413, None, ""), Some(FehlerKlasse::ContextLength));
        assert_eq!(
            fall(400, None, "This model's maximum context length is 8192"),
            Some(FehlerKlasse::ContextLength)
        );
        assert_eq!(
            fall(400, None, "missing field: context"),
            Some(FehlerKlasse::InvalidRequest)
        );
        assert_eq!(
            fall(400, None, "bad field"),
            Some(FehlerKlasse::InvalidRequest)
        );
        assert_eq!(fall(404, None, ""), Some(FehlerKlasse::InvalidRequest));
        assert_eq!(fall(302, None, ""), Some(FehlerKlasse::Other));
    }

    #[test]
    fn registry_codes_gehen_dem_status_vor() {
        let mut profil = AnbieterProfil::kimi("m".to_owned());
        profil.fehler.overload_codes = vec!["engine_overloaded_error".to_owned()];
        profil.fehler.quota_window_codes = vec!["tpd_reached".to_owned()];
        profil.fehler.policy_codes = vec!["content_policy".to_owned()];
        profil.fehler.context_codes = vec!["too_long".to_owned()];
        let fall =
            |status, code: &str| klassifiziere_antwort(&profil, &antwort(status, Some(code), ""));
        assert_eq!(
            fall(429, "engine_overloaded_error"),
            Some(FehlerKlasse::Overloaded)
        );
        assert_eq!(fall(429, "tpd_reached"), Some(FehlerKlasse::QuotaWindow));
        assert_eq!(fall(400, "content_policy"), Some(FehlerKlasse::Policy));
        assert_eq!(fall(400, "too_long"), Some(FehlerKlasse::ContextLength));
        // Guthaben der Registry bleibt Billing, auch bei 429.
        assert_eq!(
            fall(429, "exceeded_current_quota_error"),
            Some(FehlerKlasse::Billing)
        );
        assert_eq!(fall(429, "anderes"), Some(FehlerKlasse::RateLimited));
    }

    #[test]
    fn ursache_enthaelt_keinen_freitext() {
        let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
        let fehler = ProviderFehler::Http {
            status: 400,
            code: Some("sk-geheim mit Leerzeichen".to_owned()),
            detail: "Schluessel sk-geheim ungueltig".to_owned(),
            klasse: FehlerKlasse::InvalidRequest,
            retry_after: Some(7),
        };
        let ursache = fehler_ursache(&fehler, &profil);
        assert_eq!(ursache.code, Wert::Unbekannt);
        assert_eq!(ursache.retry_after_ms, Wert::Bekannt(7000));
        assert_eq!(ursache.http_status, Wert::Bekannt(400));
        let seltsam = ProviderFehler::Http {
            status: 0,
            code: None,
            detail: String::new(),
            klasse: FehlerKlasse::Other,
            retry_after: None,
        };
        assert_eq!(
            fehler_ursache(&seltsam, &profil).http_status,
            Wert::Unbekannt
        );
        assert_eq!(ursache.provider, "deepseek");
        assert_eq!(ursache.model, Wert::Bekannt("deepseek-flash".to_owned()));
        assert!(!serde_json::to_string(&ursache).unwrap().contains("geheim"));
    }

    #[test]
    fn ausgaenge_ohne_klasse() {
        assert_eq!(klasse_von(&ProviderFehler::Zeitueberschritten), None);
        assert_eq!(klasse_von(&ProviderFehler::Abgebrochen), None);
        assert_eq!(
            klasse_von(&ProviderFehler::Budget("budget:x".to_owned())),
            None
        );
        assert_eq!(
            klasse_von(&ProviderFehler::Netzwerk("x".to_owned())),
            Some(FehlerKlasse::Overloaded)
        );
        assert_eq!(
            klasse_von(&ProviderFehler::MaxRunden),
            Some(FehlerKlasse::Other)
        );
    }
}
