//! Authentifizierter WAV-Upload. Host-, Sitzungs- und Originprüfung übernimmt `schutz`
//! wie für alle schreibenden Routen. Der Handler erzeugt ausschließlich einen Textentwurf.

use axum::Json;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, FailedToBufferBody};
use axum::extract::{FromRequest, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use std::time::Duration;

use super::{AppState, audit, json_fehler};
use crate::sprache::{Diktat, Sprachfehler};

/// Gibt nur einen Entwurf zurück. Jeder reservierte Platz wird bei verworfenem Upload,
/// abgeschlossenem Auftrag, Timeout oder Abbruch des Clients wieder freigegeben.
pub(super) async fn diktat(State(zustand): State<AppState>, request: Request) -> Response {
    let antwort = verarbeiten(request).await;
    audit(&zustand, "speech_transcribe", antwort.status().as_str());
    antwort
}

async fn verarbeiten(request: Request) -> Response {
    if !request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|typ| typ.eq_ignore_ascii_case("audio/wav"))
    {
        return json_fehler(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Audio als audio/wav senden.",
        );
    }
    let platz = match Diktat::reservieren() {
        Ok(platz) => platz,
        Err(fehler) => return antwort(fehler),
    };
    let wav = match tokio::time::timeout(Duration::from_secs(15), Bytes::from_request(request, &()))
        .await
    {
        Ok(Ok(wav)) => wav,
        Ok(Err(BytesRejection::FailedToBufferBody(FailedToBufferBody::LengthLimitError(_)))) => {
            return antwort(Sprachfehler::ZuGross);
        }
        Ok(Err(_)) => return antwort(Sprachfehler::Format),
        Err(_) => {
            return json_fehler(
                StatusCode::REQUEST_TIMEOUT,
                "Die Aufnahme wurde nicht rechtzeitig übertragen.",
            );
        }
    };
    let (abbruch, verbindung) = tokio::sync::oneshot::channel::<()>();
    let ergebnis =
        tokio::task::spawn_blocking(move || platz.lesen(&wav, || abbruch.is_closed())).await;
    drop(verbindung);
    match ergebnis {
        Ok(Ok(text)) => Json(json!({"text": text})).into_response(),
        Ok(Err(fehler)) => antwort(fehler),
        Err(_) => antwort(Sprachfehler::Verarbeitung),
    }
}

fn antwort(fehler: Sprachfehler) -> Response {
    let code = match fehler {
        Sprachfehler::Format => StatusCode::BAD_REQUEST,
        Sprachfehler::ZuGross => StatusCode::PAYLOAD_TOO_LARGE,
        Sprachfehler::Belegt => StatusCode::TOO_MANY_REQUESTS,
        Sprachfehler::ModellFehlt | Sprachfehler::ProgrammFehlt => StatusCode::SERVICE_UNAVAILABLE,
        Sprachfehler::Frist => StatusCode::GATEWAY_TIMEOUT,
        Sprachfehler::Abbruch => StatusCode::REQUEST_TIMEOUT,
        Sprachfehler::KeineSprache => StatusCode::UNPROCESSABLE_ENTITY,
        Sprachfehler::Verarbeitung => StatusCode::INTERNAL_SERVER_ERROR,
    };
    json_fehler(code, fehler.to_string())
}
