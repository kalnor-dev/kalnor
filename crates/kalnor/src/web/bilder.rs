//! Route `GET /api/runs/{id}/bilder/{n}`: ein Bild, das der Gateway aus einem
//! MCP-Werkzeugergebnis an das Modell weitergegeben hat (`crate::bilder`).
//!
//! Anmeldung, Host-Pruefung und Sicherheits-Header liegen in der Middleware `schutz`. Aus
//! der Anfrage kommen nur die Lauf-ID (als `RunId` geprueft) und die Nummer (nur
//! Ziffern, 1 bis 20); der Dateipfad entsteht allein daraus. Der Content-Type folgt dem
//! Inhalt der Datei, nie ihrem Namen; `nosniff` setzt `setze_sicherheits_header`.

use axum::extract::{Path as AxumPfad, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use kalnor_protokoll::RunId;

use super::{AppState, audit_abgewiesen, json_fehler, setze_sicherheits_header};
use crate::bilder::{self, BILDER_MAX_JE_LAUF};

/// Nummer aus dem Pfad: nur ASCII-Ziffern ohne fuehrende Null, 1 bis `BILDER_MAX_JE_LAUF`.
fn nummer(text: &str) -> Option<u32> {
    if text.is_empty() || text.len() > 2 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if text.starts_with('0') {
        return None;
    }
    text.parse()
        .ok()
        .filter(|n| (1..=BILDER_MAX_JE_LAUF).contains(n))
}

pub(super) async fn bild(
    State(zustand): State<AppState>,
    AxumPfad((id, n)): AxumPfad<(String, String)>,
) -> Response {
    let pfad = format!("/api/runs/{id}/bilder/{n}");
    let Ok(run_id) = RunId::parse(&id) else {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Lauf-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: id");
    };
    let Some(nr) = nummer(&n) else {
        return json_fehler(StatusCode::NOT_FOUND, "Nicht gefunden");
    };
    let daten = zustand.daten.clone();
    let gelesen = tokio::task::spawn_blocking(move || bilder::lesen(&daten, &run_id, nr))
        .await
        .unwrap_or(None);
    let Some((mime, bytes)) = gelesen else {
        return json_fehler(StatusCode::NOT_FOUND, "Nicht gefunden");
    };
    bild_antwort(mime, bytes)
}

/// `GET /api/runs/{id}/input-images/{nr}`: ein Eingabebild, das der Nutzer an den
/// Auftrag gehaengt hat (`crate::bilder::eingabe_lesen`).
pub(super) async fn eingabe_bild(
    State(zustand): State<AppState>,
    AxumPfad((id, n)): AxumPfad<(String, String)>,
) -> Response {
    let pfad = format!("/api/runs/{id}/input-images/{n}");
    if RunId::parse(&id).is_err() {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Lauf-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: id");
    }
    let Some(nr) = nummer(&n) else {
        return json_fehler(StatusCode::NOT_FOUND, "Nicht gefunden");
    };
    let daten = zustand.daten.clone();
    let gelesen =
        tokio::task::spawn_blocking(move || bilder::eingabe_lesen(&daten, &id, nr as usize))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten();
    let Some((bytes, mime)) = gelesen else {
        return json_fehler(StatusCode::NOT_FOUND, "Nicht gefunden");
    };
    bild_antwort(mime, bytes)
}

fn bild_antwort(mime: &'static str, bytes: Vec<u8>) -> Response {
    let mut antwort = (StatusCode::OK, bytes).into_response();
    let kopf = antwort.headers_mut();
    kopf.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    kopf.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("inline"),
    );
    setze_sicherheits_header(kopf);
    antwort
}

#[cfg(test)]
mod tests {
    use super::nummer;

    #[test]
    fn nummer_nimmt_nur_eins_bis_zwanzig_ohne_zusaetze() {
        assert_eq!(nummer("1"), Some(1));
        assert_eq!(nummer("20"), Some(20));
        for schlecht in [
            "", "0", "21", "01", "1.png", "-1", "+1", "../1", "1/", "100", " 1", "١",
        ] {
            assert_eq!(nummer(schlecht), None, "{schlecht:?}");
        }
    }
}
