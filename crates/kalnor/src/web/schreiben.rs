//! Routen des Einstellungs-Assistenten zum Schreiben (P3): Plaene, Uebernehmen, Verlauf.
//!
//! Die Antworten nennen nie Pfade, Schluessel oder Freitext: Fehler tragen nur Kategorie und festen
//! Kurztext, den Volltext gibt es in der CLI. Jeder POST laeuft durch denselben Schutz wie die
//! anderen Routen (Host, Cookie, `X-Kalnor`, `Origin`) und schreibt eine Audit-Zeile ohne Werte.

use axum::Json;
use axum::Router;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPfad, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AppState, audit_abgewiesen, audit_json, json_fehler, kuerzen_zeichen};
use crate::einstellungen::optimieren::Ziel;
use crate::einstellungen::plan::{self, Optimiert};
use crate::einstellungen::schreiber::{self, Absicht, Kat, SchreibFehler};
use crate::konfig;
use crate::llama::Verwaltet;
use crate::lokal::Server;

pub(super) fn routen() -> Router<AppState> {
    Router::new()
        .route("/api/settings/plans", post(plan_erzeugen))
        .route("/api/settings/plans/{plan_id}", get(plan_lesen))
        .route(
            "/api/settings/plans/{plan_id}/apply",
            post(plan_uebernehmen),
        )
        .route("/api/settings/history", get(verlauf))
        .route("/api/settings/history/{change_id}", get(verlauf_zeigen))
}

/// Antwort mit Kategorie und festem Kurztext (HTTP-Status je Kategorie, Abschnitt 4.5).
pub(super) fn schreib_antwort(f: &SchreibFehler) -> Response {
    let status = StatusCode::from_u16(f.kat.http()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut antwort = (
        status,
        Json(json!({"error": f.kat.text(), "category": f.kat.name()})),
    )
        .into_response();
    super::setze_sicherheits_header(antwort.headers_mut());
    antwort
}

fn audit_schreiben(
    zustand: &AppState,
    aktion: &str,
    ergebnis: &str,
    plan_id: Option<&str>,
    change_id: Option<&str>,
    felder: &[String],
) {
    let mut zeile = json!({
        "ts": konfig::jetzt_ts(), "action": aktion, "result": ergebnis,
        "file": crate::lokal::DATEI,
    });
    if let Some(p) = plan_id {
        zeile["plan_id"] = json!(kuerzen_zeichen(p, 32));
    }
    if let Some(c) = change_id {
        zeile["change_id"] = json!(kuerzen_zeichen(c, 32));
    }
    if !felder.is_empty() {
        zeile["fields"] = json!(
            felder
                .iter()
                .take(50)
                .map(|f| kuerzen_zeichen(f, 96))
                .collect::<Vec<_>>()
        );
    }
    audit_json(zustand, zeile);
}

/// Volltext fuer das Audit: nur bei Ein-/Ausgabefehlern (Pfad und Systemmeldung). Alles andere
/// kann Inhalte der Konfigurationsdatei wiedergeben (etwa eine Adresse mit Zugangsdaten).
fn audit_detail(f: &SchreibFehler) -> String {
    match f.kat {
        Kat::WriteFailed | Kat::BackupFailed => kuerzen_zeichen(&f.detail, 400),
        _ => String::new(),
    }
}

/// Server, den ein Plan `adopt` zusaetzlich eintraegt (aus dem Formular).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Zusatz {
    name: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    managed: Option<Verwaltet>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanAnfrage {
    kind: String,
    #[serde(default)]
    change_id: Option<String>,
    #[serde(default)]
    add: Option<Zusatz>,
    /// Nur `optimize`: Name des verwalteten Servers.
    #[serde(default)]
    server: Option<String>,
    /// Nur `optimize`: `speed`, `balanced` (Standard) oder `context`.
    #[serde(default)]
    target: Option<String>,
}

fn zusatz_server(z: Zusatz) -> Result<Server, SchreibFehler> {
    match z.managed {
        Some(v) => {
            // Ohne Adresse waehlt der Plan den Port gegen die eingetragenen Server.
            let url = z.base_url.unwrap_or_default();
            Ok(Server {
                name: z.name,
                kind: "llamacpp".to_owned(),
                base_url: url,
                managed: Some(v),
            })
        }
        None => Ok(Server {
            name: z.name,
            kind: z.kind.unwrap_or_default(),
            base_url: z.base_url.unwrap_or_default(),
            managed: None,
        }),
    }
}

/// `POST /api/settings/plans` `{kind, change_id?, add?}`: rechnet einen Plan, legt ihn ab und
/// antwortet 201 mit der Vorschau. Die Konfiguration aendert sich dabei nicht.
async fn plan_erzeugen(
    State(zustand): State<AppState>,
    koerper: Result<Json<PlanAnfrage>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/plans";
    let Ok(Json(anfrage)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig");
    };
    let kind = anfrage.kind.clone();
    let ergebnis = tokio::task::spawn_blocking(move || match anfrage.kind.as_str() {
        "adopt" => {
            let add = anfrage.add.map(zusatz_server).transpose()?;
            if anfrage.change_id.is_some() || anfrage.server.is_some() || anfrage.target.is_some() {
                return Err(schreiber::fehler(Kat::InputInvalid, "change_id"));
            }
            plan::planen_adopt(add).map(|p| Optimiert::Plan(Box::new(p)))
        }
        "undo" if anfrage.add.is_none() && anfrage.server.is_none() && anfrage.target.is_none() => {
            plan::planen_undo(anfrage.change_id.as_deref()).map(|p| Optimiert::Plan(Box::new(p)))
        }
        "optimize" if anfrage.add.is_none() && anfrage.change_id.is_none() => {
            let name = anfrage.server.as_deref().unwrap_or_default();
            let ziel = anfrage
                .target
                .as_deref()
                .map_or(Some(Ziel::Balanced), Ziel::parse)
                .ok_or_else(|| schreiber::fehler(Kat::InputInvalid, "target"))?;
            if name.is_empty()
                || name.len() > 32
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
            {
                return Err(schreiber::fehler(Kat::InputInvalid, "server"));
            }
            plan::planen_optimize(name, ziel)
        }
        _ => Err(schreiber::fehler(Kat::InputInvalid, "kind")),
    })
    .await;
    match ergebnis {
        Ok(Ok(Optimiert::Plan(p))) => {
            audit_schreiben(&zustand, "settings_plan", "ok", Some(&p.plan_id), None, &[]);
            let mut antwort = (StatusCode::CREATED, Json(p.ansicht())).into_response();
            super::setze_sicherheits_header(antwort.headers_mut());
            antwort
        }
        // `optimize` ohne Plan (schon passend, nicht bewertbar): 200, nichts abgelegt.
        Ok(Ok(Optimiert::Keine(k))) => {
            audit_json(
                &zustand,
                json!({"ts": konfig::jetzt_ts(), "action": "settings_plan", "result": k.status,
                       "kind": "optimize", "file": crate::lokal::DATEI}),
            );
            let mut antwort = Json(k.ansicht()).into_response();
            super::setze_sicherheits_header(antwort.headers_mut());
            antwort
        }
        Ok(Err(f)) => {
            audit_json(
                &zustand,
                json!({"ts": konfig::jetzt_ts(), "action": "settings_plan", "result": f.kat.name(),
                       "kind": kuerzen_zeichen(&kind, 16), "detail": audit_detail(&f)}),
            );
            schreib_antwort(&f)
        }
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Der Vorschlag konnte nicht berechnet werden",
        ),
    }
}

/// `GET /api/settings/plans/{plan_id}`: Plan lesen; 404 `plan_unknown`, 410 `plan_expired`.
async fn plan_lesen(
    State(zustand): State<AppState>,
    AxumPfad(plan_id): AxumPfad<String>,
) -> Response {
    let daten = zustand.daten.clone();
    match tokio::task::spawn_blocking(move || plan::laden(&daten, &plan_id)).await {
        Ok(Ok(p)) if p.abgelaufen(schreiber::jetzt()) => {
            schreib_antwort(&schreiber::fehler(Kat::PlanExpired, p.plan_id))
        }
        Ok(Ok(p)) => Json(p.ansicht()).into_response(),
        Ok(Err(f)) => schreib_antwort(&f),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Plan nicht lesbar"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UebernehmenAnfrage {
    plan_sha256: String,
}

/// `POST /api/settings/plans/{plan_id}/apply` `{plan_sha256}`: schreibt genau den abgelegten
/// Plan. 200 `{change_id, followup}`; `followup: "failed"` heisst: uebernommen, Verlaufseintrag
/// wird beim naechsten Zugriff nachgetragen.
async fn plan_uebernehmen(
    State(zustand): State<AppState>,
    AxumPfad(plan_id): AxumPfad<String>,
    koerper: Result<Json<UebernehmenAnfrage>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/plans/{plan_id}/apply";
    let Ok(Json(anfrage)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig");
    };
    let id = plan_id.clone();
    let ergebnis = tokio::task::spawn_blocking(move || {
        schreiber::aendern(Absicht::Plan {
            plan_id,
            plan_sha256: Some(anfrage.plan_sha256),
        })
    })
    .await;
    match ergebnis {
        Ok(Ok(u)) => {
            audit_schreiben(
                &zustand,
                "settings_apply",
                if u.followup_failed {
                    "followup_failed"
                } else {
                    "ok"
                },
                Some(&id),
                Some(&u.change_id),
                &u.felder,
            );
            Json(crate::einstellungen::befehl::uebernommen_json(&u)).into_response()
        }
        Ok(Err(f)) => {
            audit_json(
                &zustand,
                json!({"ts": konfig::jetzt_ts(), "action": "settings_apply", "result": "failed",
                       "reason": f.kat.name(), "plan_id": kuerzen_zeichen(&id, 32),
                       "file": crate::lokal::DATEI, "detail": audit_detail(&f)}),
            );
            schreib_antwort(&f)
        }
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Der Vorschlag konnte nicht übernommen werden",
        ),
    }
}

/// `GET /api/settings/history`: Verlauf ohne Werte, je Zeile `can_view`, `can_undo`, `reason`.
async fn verlauf(State(zustand): State<AppState>) -> Response {
    let daten = zustand.daten.clone();
    match tokio::task::spawn_blocking(move || schreiber::verlauf_json(&daten)).await {
        Ok(j) => Json(j).into_response(),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Verlauf nicht lesbar"),
    }
}

/// `GET /api/settings/history/{change_id}`: Felder vorher und nachher aus den Sicherungen;
/// 404 `change_unknown`, 410 `backup_pruned`.
async fn verlauf_zeigen(
    State(zustand): State<AppState>,
    AxumPfad(change_id): AxumPfad<String>,
) -> Response {
    let daten = zustand.daten.clone();
    let ok = change_id.len() <= 10
        && change_id.len() >= 6
        && change_id.starts_with("c-")
        && change_id[2..].bytes().all(|b| b.is_ascii_digit());
    if !ok {
        return schreib_antwort(&schreiber::fehler(Kat::ChangeUnknown, "Kennung"));
    }
    match tokio::task::spawn_blocking(move || schreiber::verlauf_zeigen(&daten, &change_id)).await {
        Ok(Ok(j)) => Json::<Value>(j).into_response(),
        Ok(Err(f)) => schreib_antwort(&f),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Verlauf nicht lesbar"),
    }
}
