//! HTTP endpoints for MCP Elicitation mid-tool-call dialogs (`GET /api/runs/{id}/elicitations`
//! and `POST /api/runs/{id}/elicitations/{eid}`).

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPfad, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use kalnor_protocol::RunId;

use super::{AppState, audit_abgewiesen, audit_lokal, json_fehler};
use crate::elicitation::{self, ElicitationFehler};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ElicitationFormular {
    action: String,
    #[serde(default)]
    content: Option<Value>,
}

/// `GET /api/runs/{id}/elicitations`: returns pending MCP elicitation requests for a run.
pub(super) async fn liste(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let pfad = format!("/api/runs/{id}/elicitations");
    let Ok(run_id) = RunId::parse(&id) else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid run ID", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    };
    let daten = zustand.daten.clone();
    match tokio::task::spawn_blocking(move || elicitation::offene_elicitations(&daten, &run_id))
        .await
    {
        Ok(items) => Json(json!({ "run_id": id, "elicitations": items })).into_response(),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

/// `POST /api/runs/{id}/elicitations/{eid}`: accepts, declines, or cancels a pending MCP elicitation.
pub(super) async fn entscheiden(
    State(zustand): State<AppState>,
    AxumPfad((id, eid)): AxumPfad<(String, String)>,
    koerper: Result<Json<ElicitationFormular>, JsonRejection>,
) -> Response {
    let pfad = format!("/api/runs/{id}/elicitations/{eid}");
    let Ok(Json(formular)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid JSON", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body");
    };
    let Ok(run_id) = RunId::parse(&id) else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid run ID", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    };
    if !elicitation::id_gueltig(&eid) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "Invalid elicitation ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: elicitation_id");
    }
    let daten = zustand.daten.clone();
    let eid_work = eid.clone();
    let action = formular.action.clone();
    let content = formular.content;
    let res = tokio::task::spawn_blocking(move || {
        elicitation::entscheiden(&daten, &run_id, &eid_work, &action, content, "web")
    })
    .await;
    match res {
        Ok(Ok(resp)) => {
            audit_lokal(
                &zustand,
                "mcp_elicitation",
                "ok",
                "elicitation",
                Some(("action", &resp.action)),
            );
            Json(json!({
                "run_id": id,
                "elicitation_id": eid,
                "action": resp.action,
            }))
            .into_response()
        }
        Ok(Err(ElicitationFehler::Unbekannt)) => {
            json_fehler(StatusCode::NOT_FOUND, "No pending elicitation with this ID")
        }
        Ok(Err(ElicitationFehler::SchonEntschieden)) => {
            json_fehler(StatusCode::CONFLICT, "Elicitation has already been decided")
        }
        Ok(Err(ElicitationFehler::Abgelaufen)) => {
            json_fehler(StatusCode::GONE, "Elicitation deadline has expired")
        }
        Ok(Err(
            err @ (ElicitationFehler::UngueltigeId
            | ElicitationFehler::UngueltigeAktion
            | ElicitationFehler::UngueltigeEingabe(_)),
        )) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, &err.to_string(), &pfad);
            json_fehler(StatusCode::BAD_REQUEST, err.to_string())
        }
        Ok(Err(ElicitationFehler::Io(_))) | Err(_) => {
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error")
        }
    }
}
