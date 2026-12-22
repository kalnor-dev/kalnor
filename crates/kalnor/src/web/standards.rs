//! Entwicklungsstandards in den Web-Einstellungen: `GET/POST /api/settings/standards`.

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use super::{AppState, audit_abgewiesen, audit_lokal, json_fehler};
use crate::standards::{self, Standards};

fn antwort(s: &Standards, quelle_global: bool) -> serde_json::Value {
    let standards_ohne_ui = standards::als_guide_text(s, false);
    json!({
        "standards": s,
        "defaults": Standards::default(),
        "quelle_global": quelle_global,
        "katalog": standards::katalog(),
        "guide_preview": standards_ohne_ui,
    })
}

/// `GET /api/settings/standards`: aktuelle globale Defaults, Katalog mit Erklaerungen und Guide-Vorschau.
pub(super) async fn lesen() -> Response {
    match tokio::task::spawn_blocking(|| {
        standards::laden_global().map(|(s, quelle)| antwort(&s, quelle))
    })
    .await
    {
        Ok(Ok(wert)) => Json(wert).into_response(),
        Ok(Err(grund)) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, grund),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

/// `POST /api/settings/standards`: prueft und speichert die globalen Standards atomar (`0600`).
pub(super) async fn setzen(
    State(zustand): State<AppState>,
    koerper: Result<Json<Standards>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/standards";
    let Ok(Json(neu)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: standards");
    };
    if neu.version != 1 {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Version ungültig", PFAD);
        return json_fehler(
            StatusCode::BAD_REQUEST,
            "Eingabe ungültig: standards.version muss 1 sein",
        );
    }
    let zum_speichern = neu.clone();
    let ergebnis = tokio::task::spawn_blocking(move || {
        standards::speichern_global(&zum_speichern).map(|()| antwort(&zum_speichern, true))
    })
    .await;
    match ergebnis {
        Ok(Ok(wert)) => {
            audit_lokal(&zustand, "standards_set", "ok", "standards", None);
            Json(wert).into_response()
        }
        Ok(Err(grund)) => {
            audit_lokal(
                &zustand,
                "standards_set",
                "failed",
                "standards",
                Some(("reason", &grund)),
            );
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, grund)
        }
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}
