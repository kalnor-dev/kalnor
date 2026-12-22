//! Anzeigewaehrung: `GET/POST /api/settings/currency`. Der Kurs kommt vom Server
//! (`crate::waehrung`, EZB mit 12-h-Cache); der Browser ruft nie einen fremden Server auf.

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use super::{AppState, allgemein, audit_abgewiesen, audit_lokal, json_fehler};

fn antwort(daten: &std::path::Path) -> serde_json::Value {
    let kurse = crate::waehrung::kurse(daten);
    json!({
        "currency": allgemein::waehrung_lesen(),
        "options": allgemein::WAEHRUNGEN,
        "source": "EZB",
        "rate_usd_eur": kurse.as_ref().and_then(crate::waehrung::Kurse::usd_eur),
        "date": kurse.as_ref().map(|k| k.datum.clone()),
        "rates": kurse.as_ref().map(|k| k.raten.clone()).unwrap_or_default(),
    })
}

/// `GET /api/settings/currency`: `{currency, options, source, rate_usd_eur, date, rates}`.
/// `rates[W]` = Einheiten W je 1 EUR; ohne Kurs `rate_usd_eur` und `date` null, `rates` leer.
pub(super) async fn lesen(State(zustand): State<AppState>) -> Response {
    let daten = zustand.daten.clone();
    match tokio::task::spawn_blocking(move || antwort(&daten)).await {
        Ok(wert) => Json(wert).into_response(),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Formular {
    currency: String,
}

/// `POST /api/settings/currency` `{currency}`: "EUR" oder "USD"; Antwort wie `GET`.
pub(super) async fn setzen(
    State(zustand): State<AppState>,
    koerper: Result<Json<Formular>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/currency";
    let Ok(Json(formular)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: currency");
    };
    if !allgemein::WAEHRUNGEN.contains(&formular.currency.as_str()) {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Währung unbekannt", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: currency");
    }
    let neu = formular.currency.clone();
    let daten = zustand.daten.clone();
    let ergebnis = tokio::task::spawn_blocking(move || {
        allgemein::waehrung_setzen(&neu).map(|()| antwort(&daten))
    })
    .await;
    match ergebnis {
        Ok(Ok(wert)) => {
            audit_lokal(
                &zustand,
                "display_currency_set",
                "ok",
                "currency",
                Some(("currency", formular.currency.as_str())),
            );
            Json(wert).into_response()
        }
        Ok(Err(grund)) => {
            audit_lokal(
                &zustand,
                "display_currency_set",
                "failed",
                "currency",
                Some(("reason", grund)),
            );
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, grund)
        }
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}
