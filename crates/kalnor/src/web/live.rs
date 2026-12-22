//! `GET /api/runs/{id}/live?offset=N`: laufender Antworttext aus der Live-Datei (Paket R23).
//!
//! Die Datei ist fluechtig und kein Teil des Vertrags; das Ledger (`GET /api/runs/{id}`)
//! bleibt die einzige Wahrheit und ersetzt den live gezeigten Text, sobald der
//! `assistant_text` da ist. Die Route liegt hinter derselben Anmeldung (Cookie, Host-Pruefung)
//! wie alle `/api/runs/*`-Routen.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path as AxumPfad, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use kalnor_protokoll::RunId;
use serde_json::json;

use super::{AppState, json_fehler};

/// Hoechstmenge je Antwort.
const MAX_BYTES: usize = 64 * 1024;

pub(super) async fn lauf_live(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    Query(parameter): Query<HashMap<String, String>>,
) -> Response {
    let Ok(run_id) = RunId::parse(&id) else {
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: id");
    };
    let offset = match parameter.get("offset") {
        None => 0,
        Some(wert) => match wert.parse::<u64>() {
            Ok(offset) => offset,
            Err(_) => return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: offset"),
        },
    };
    let daten = zustand.daten.clone();
    let lesung = tokio::task::spawn_blocking(move || {
        kalnor_provider::live::lesen(&daten, &run_id, offset, MAX_BYTES)
    })
    .await;
    match lesung {
        Ok(lesung) => Json(json!({
            "offset": lesung.offset,
            "events": lesung.ereignisse,
            "done": !lesung.vorhanden,
        }))
        .into_response(),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}
