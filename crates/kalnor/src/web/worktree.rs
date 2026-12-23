//! Routen der Arbeitsflaeche rund um Git-Worktrees (`merge` und `discard`).

use std::path::Path;
use std::time::Instant;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPfad, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use kalnor_ledger::SqliteLedger;
use kalnor_protokoll::RunId;

use super::aenderungen::kind_ausfuehren_mit_daten;
use super::{
    AppState, MAX_AUDIT_PFAD, audit_abgewiesen, audit_fehler, audit_json, json_fehler,
    kuerzen_zeichen,
};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MergeFormular {
    #[serde(default)]
    commit_dirty: bool,
    #[serde(default)]
    keep: bool,
}

/// Ermittelt den aktuellen Worktree-Status eines Laufs fuer `detail_json`.
pub(super) fn status_json(daten: &Path, ledger: &SqliteLedger, run_id: &RunId) -> Value {
    let Some(wt) = crate::befehle::worktree_fuer_run_in_ledger(daten, ledger, run_id) else {
        return Value::Null;
    };
    let Ok(st) = wt.status() else {
        return Value::Null;
    };
    json!({
        "active": true,
        "id": st.id,
        "branch": st.branch,
        "base_branch": st.base_branch,
        "base_head": st.base_head,
        "target_branch": st.target_branch,
        "commits_ahead": st.commits_ahead,
        "dirty_files": st.dirty_files,
        "files": st.files,
        "path_display": st.path,
    })
}

pub(super) async fn mergen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    koerper: Result<Json<MergeFormular>, JsonRejection>,
) -> Response {
    let pfad = format!("/api/runs/{id}/worktree/merge");
    let Json(formular) = match koerper {
        Ok(f) => f,
        Err(_) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "ungültiges JSON", &pfad);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body");
        }
    };
    if RunId::parse(&id).is_err() {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Lauf-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    }
    let mut args = vec!["worktree", "merge", id.as_str(), "--json"];
    if formular.commit_dirty {
        args.push("--commit-dirty");
    }
    if formular.keep {
        args.push("--keep");
    }
    worktree_kind(&zustand, &id, &pfad, &args, "worktree_merge").await
}

pub(super) async fn verwerfen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let pfad = format!("/api/runs/{id}/worktree/discard");
    if RunId::parse(&id).is_err() {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Lauf-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    }
    let args = vec!["worktree", "discard", id.as_str(), "--json"];
    worktree_kind(&zustand, &id, &pfad, &args, "worktree_discard").await
}

async fn worktree_kind(
    zustand: &AppState,
    id: &str,
    pfad: &str,
    argumente: &[&str],
    aktion: &str,
) -> Response {
    let programm = match super::aktuelles_programm() {
        Ok(programm) => programm,
        Err(fehler) => {
            audit_fehler(zustand, aktion, &fehler, Some(pfad));
            return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error");
        }
    };
    let start = Instant::now();
    let ergebnis = match kind_ausfuehren_mit_daten(&programm, &zustand.daten, argumente).await {
        Ok(ergebnis) => ergebnis,
        Err(fehler) => {
            audit_fehler(zustand, aktion, &fehler, Some(pfad));
            return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error");
        }
    };
    let dauer_ms = start.elapsed().as_millis();
    let mut audit_wert = json!({
        "ts": crate::konfig::jetzt_ts(),
        "action": aktion,
        "run_id": id,
        "duration_ms": dauer_ms,
        "stdout_bytes": ergebnis.stdout.len(),
        "stderr_bytes": ergebnis.stderr.len(),
    });
    if let Some(code) = ergebnis.code {
        audit_wert["exit_code"] = json!(code);
    } else {
        audit_wert["exit_code"] = Value::Null;
    }
    if ergebnis.abgelaufen {
        audit_wert["result"] = json!("timed_out");
        audit_wert["detail"] = json!("Frist 120 s abgelaufen");
        audit_json(zustand, audit_wert);
        return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error");
    }
    let code = ergebnis.code;
    audit_wert["result"] = json!(match code {
        Some(0) => "succeeded",
        Some(2) => "not_found",
        Some(4) => "conflict_or_dirty",
        Some(5) => "run_active",
        _ => "failed",
    });
    if !matches!(code, Some(0) | Some(2) | Some(4) | Some(5)) {
        audit_wert["detail"] = json!(kuerzen_zeichen(
            &String::from_utf8_lossy(&ergebnis.stderr),
            MAX_AUDIT_PFAD
        ));
    }
    audit_json(zustand, audit_wert);

    let parsed: Option<Value> = serde_json::from_slice(&ergebnis.stdout).ok();
    match code {
        Some(0) => {
            super::gitstand::zuruecksetzen();
            match parsed {
                Some(wert) => Json(wert).into_response(),
                None => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
            }
        }
        Some(2) => {
            let msg = parsed
                .as_ref()
                .and_then(|v| v.get("error").and_then(Value::as_str))
                .unwrap_or("Kein Git-Worktree")
                .to_owned();
            json_fehler(StatusCode::NOT_FOUND, &msg)
        }
        Some(4) => {
            let body = parsed.unwrap_or_else(
                || json!({"error": "Merge blocked", "reason": "conflict", "code": "conflict"}),
            );
            (StatusCode::CONFLICT, Json(body)).into_response()
        }
        Some(5) => {
            let body = parsed.unwrap_or_else(
                || json!({"error": "Run active", "reason": "run_active", "code": "run_active"}),
            );
            (StatusCode::CONFLICT, Json(body)).into_response()
        }
        _ => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}
