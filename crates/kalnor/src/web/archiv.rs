//! Verbrauchsarchiv in der Arbeitsflaeche: Liste, Import, Entfernen.
//!
//! Dieselbe Pruefung und derselbe Index wie `kalnor usage ...`
//! (`verbrauch_archiv`). Der Import nimmt die Archivdatei selbst als
//! JSON-Body (hoechstens 64 MiB); CSRF- und Anmeldeschutz liefert die
//! gemeinsame Middleware.

use std::sync::atomic::{AtomicBool, Ordering};

use axum::Json;
use axum::body::Body;
use axum::extract::{Path as AxumPfad, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use super::{AppState, MELDUNG_SERVERFEHLER, audit, audit_abgewiesen, json_fehler};
use crate::extern_verbrauch::ExternIndex;
use crate::verbrauch_archiv as archiv;

const PFAD: &str = "/api/usage/archive";

/// Hoechstens ein Import zugleich: jeder puffert bis zu 64 MiB.
static IMPORT_LAEUFT: AtomicBool = AtomicBool::new(false);

/// Haelt die Import-Sperre, bis der Import (auch im Blocking-Thread) endet.
struct ImportSperre;

impl ImportSperre {
    fn nehmen() -> Option<Self> {
        // `then`, nicht `then_some`: der Waechter darf nur bei erfolgreichem
        // Erwerb entstehen, sonst gaebe sein Drop die fremde Sperre frei.
        (!IMPORT_LAEUFT.swap(true, Ordering::AcqRel)).then(|| Self)
    }
}

impl Drop for ImportSperre {
    fn drop(&mut self) {
        IMPORT_LAEUFT.store(false, Ordering::Release);
    }
}

fn index_pfad(zustand: &AppState) -> std::path::PathBuf {
    zustand.daten.join("extern-usage.sqlite")
}

/// `GET /api/usage/archive`: importierte Maschinen.
pub(super) async fn liste(State(zustand): State<AppState>) -> Response {
    let pfad = index_pfad(&zustand);
    let ergebnis = tokio::task::spawn_blocking(move || -> Result<_, String> {
        match ExternIndex::oeffnen_lesend(&pfad)? {
            Some(index) => index.archiv_liste(),
            None => Ok(Vec::new()),
        }
    })
    .await;
    match ergebnis {
        Ok(Ok(maschinen)) => Json(json!({"machines": maschinen})).into_response(),
        _ => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER),
    }
}

fn ist_json(kopf: &HeaderMap) -> bool {
    kopf.get(header::CONTENT_TYPE)
        .and_then(|wert| wert.to_str().ok())
        .and_then(|wert| wert.split(';').next())
        .is_some_and(|typ| typ.trim().eq_ignore_ascii_case("application/json"))
}

/// `POST /api/usage/archive`: Archivdatei importieren (ersetzt die Maschine).
pub(super) async fn importieren(
    State(zustand): State<AppState>,
    kopf: HeaderMap,
    koerper: Body,
) -> Response {
    if !ist_json(&kopf) {
        audit_abgewiesen(
            &zustand,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type nicht application/json",
            PFAD,
        );
        return json_fehler(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type muss application/json sein",
        );
    }
    let Some(sperre) = ImportSperre::nehmen() else {
        return json_fehler(
            StatusCode::TOO_MANY_REQUESTS,
            "Es läuft bereits ein Archiv-Import. Bitte warten, bis er fertig ist.",
        );
    };
    let Ok(bytes) = axum::body::to_bytes(koerper, super::MAX_ARCHIV_BODY).await else {
        audit_abgewiesen(
            &zustand,
            StatusCode::PAYLOAD_TOO_LARGE,
            "Archiv zu groß",
            PFAD,
        );
        return json_fehler(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Archivdatei ist größer als 64 MiB",
        );
    };
    let pfad = index_pfad(&zustand);
    let ergebnis = tokio::task::spawn_blocking(move || -> Result<_, (StatusCode, String)> {
        let _sperre = sperre;
        let a = archiv::pruefe(&bytes).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        ExternIndex::oeffnen(&pfad)
            .and_then(|mut index| index.archiv_ersetzen(&a))
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
    })
    .await;
    match ergebnis {
        Ok(Ok(ergebnis)) => {
            audit(&zustand, "usage_archive_import", "succeeded");
            Json(ergebnis).into_response()
        }
        Ok(Err((status, text))) if status == StatusCode::BAD_REQUEST => {
            audit_abgewiesen(&zustand, status, "Archiv ungültig", PFAD);
            json_fehler(status, text)
        }
        _ => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER),
    }
}

/// `POST /api/usage/archive/{machine}/remove`: Archivzeilen einer Maschine entfernen.
pub(super) async fn entfernen(
    State(zustand): State<AppState>,
    AxumPfad(maschine): AxumPfad<String>,
) -> Response {
    if !archiv::maschinenname_gueltig(&maschine) {
        return json_fehler(StatusCode::BAD_REQUEST, "Maschinenname ungültig");
    }
    let pfad = index_pfad(&zustand);
    let ergebnis = tokio::task::spawn_blocking(move || -> Result<u64, String> {
        if !pfad.is_file() {
            return Ok(0);
        }
        ExternIndex::oeffnen(&pfad)?.archiv_entfernen(&maschine)
    })
    .await;
    match ergebnis {
        Ok(Ok(0)) => json_fehler(StatusCode::NOT_FOUND, "Maschine nicht im Archiv"),
        Ok(Ok(_)) => {
            audit(&zustand, "usage_archive_forget", "succeeded");
            Json(json!({"ok": true})).into_response()
        }
        _ => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER),
    }
}

#[cfg(test)]
mod tests {
    use super::ImportSperre;

    #[test]
    fn nur_ein_import_zugleich() {
        let erste = ImportSperre::nehmen().expect("frei");
        assert!(ImportSperre::nehmen().is_none());
        // ein abgewiesener Versuch darf die gehaltene Sperre nicht freigeben
        assert!(ImportSperre::nehmen().is_none());
        drop(erste);
        assert!(ImportSperre::nehmen().is_some());
    }
}
