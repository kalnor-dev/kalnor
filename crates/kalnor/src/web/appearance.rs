//! Shared theme preference API for web, CLI, and desktop chrome.

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use super::{AppState, audit_abgewiesen, audit_lokal, json_fehler};
use crate::appearance::{Appearance, AppearanceError};

/// `GET /api/settings/appearance`: global selection and whether a file already existed.
pub(super) async fn lesen(State(state): State<AppState>) -> Response {
    match tokio::task::spawn_blocking(move || Appearance::load(&state.daten)).await {
        Ok(Ok((appearance, configured))) => Json(json!({
            "theme": appearance.theme,
            "palette_light": appearance.palette_light,
            "palette_dark": appearance.palette_dark,
            "configured": configured,
        }))
        .into_response(),
        Ok(Err(_)) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Design-Einstellung konnte nicht gelesen werden",
        ),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

/// `POST /api/settings/appearance`: validates and atomically saves the global selection.
pub(super) async fn setzen(
    State(state): State<AppState>,
    koerper: Result<Json<Appearance>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/appearance";
    let Ok(Json(appearance)) = koerper else {
        audit_abgewiesen(&state, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: appearance");
    };
    let data_dir = state.daten.clone();
    let result = tokio::task::spawn_blocking(move || appearance.save(&data_dir)).await;
    match result {
        Ok(Ok(())) => {
            audit_lokal(&state, "appearance_set", "ok", "appearance", None);
            Json(json!({ "ok": true })).into_response()
        }
        Ok(Err(
            AppearanceError::InvalidPreference
            | AppearanceError::Theme(
                crate::theme_pack::ThemeError::Identifier | crate::theme_pack::ThemeError::NotFound,
            ),
        )) => {
            audit_abgewiesen(
                &state,
                StatusCode::BAD_REQUEST,
                "Design-Auswahl ungültig",
                PFAD,
            );
            json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: appearance")
        }
        Ok(Err(_)) => {
            audit_lokal(&state, "appearance_set", "failed", "appearance", None);
            json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Design-Auswahl konnte nicht gespeichert werden",
            )
        }
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}
