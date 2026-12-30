//! Routen der Arbeitsflaeche zu den Ergebnissen einer Unterhaltung.
//!
//! Duenne Huellen um `crate::ergebnisse` (Kernfunktion, geteilt mit der CLI):
//! Liste, Datei (Ansicht/Download), ZIP, Ordner oeffnen, Antwort und
//! Codeblock als Markdown/Datei. Auth, Host- und CSRF-Pruefung liegen in der
//! Middleware `schutz`; Downloads sind immer `attachment`, nie ausfuehrbar.

use std::collections::HashMap;
use std::path::PathBuf;

use axum::Json;
use axum::extract::{Path as AxumPfad, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use kalnor_ledger::{SqliteLedger, StateStore};
use kalnor_protocol::RunId;

use super::{
    AppState, audit_abgewiesen, audit_fehler, json_fehler, ledger_lesen, setze_sicherheits_header,
};
use crate::ergebnisse::{self, ErgebnisFehler};

/// Videotypen und Audiotypen, die inline ueber <video>/<audio> abgespielt werden duerfen.
fn medien_typ(name: &str) -> Option<&'static str> {
    let endung = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match endung.as_str() {
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "ogv" => "video/ogg",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        _ => return None,
    })
}

/// Parst einen einfachen `Range: bytes=...`-Header gegen eine Dateigroesse `gesamt`.
fn parse_byte_range(header_wert: &str, gesamt: usize) -> Result<(usize, usize), ()> {
    if gesamt == 0 {
        return Err(());
    }
    let bereich = header_wert.trim().strip_prefix("bytes=").ok_or(())?.trim();
    if bereich.contains(',') {
        return Err(());
    }
    let (start_str, ende_str) = bereich.split_once('-').ok_or(())?;
    if start_str.is_empty() {
        let suffix: usize = ende_str.trim().parse().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        let start = gesamt.saturating_sub(suffix);
        return Ok((start, gesamt - 1));
    }
    let start: usize = start_str.trim().parse().map_err(|_| ())?;
    if start >= gesamt {
        return Err(());
    }
    let ende = if ende_str.trim().is_empty() {
        gesamt - 1
    } else {
        let geparst: usize = ende_str.trim().parse().map_err(|_| ())?;
        if geparst < start {
            return Err(());
        }
        geparst.min(gesamt - 1)
    };
    Ok((start, ende))
}

fn medien_antwort(typ: &str, name: &str, bytes: Vec<u8>, range_header: Option<&str>) -> Response {
    let gesamt = bytes.len();
    if let Some(roh) = range_header {
        let Ok((start, ende)) = parse_byte_range(roh, gesamt) else {
            let mut antwort = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            let kopf = antwort.headers_mut();
            kopf.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            if let Ok(wert) = HeaderValue::from_str(&format!("bytes */{gesamt}")) {
                kopf.insert(header::CONTENT_RANGE, wert);
            }
            setze_sicherheits_header(kopf);
            return antwort;
        };
        let teil = bytes[start..=ende].to_vec();
        let teil_len = teil.len();
        let mut antwort = (StatusCode::PARTIAL_CONTENT, teil).into_response();
        let kopf = antwort.headers_mut();
        if let Ok(wert) = HeaderValue::from_str(typ) {
            kopf.insert(header::CONTENT_TYPE, wert);
        }
        if let Ok(wert) = HeaderValue::from_str(&disposition("inline", name)) {
            kopf.insert(header::CONTENT_DISPOSITION, wert);
        }
        kopf.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(wert) = HeaderValue::from_str(&format!("bytes {start}-{ende}/{gesamt}")) {
            kopf.insert(header::CONTENT_RANGE, wert);
        }
        if let Ok(wert) = HeaderValue::from_str(&teil_len.to_string()) {
            kopf.insert(header::CONTENT_LENGTH, wert);
        }
        kopf.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        setze_sicherheits_header(kopf);
        return antwort;
    }

    let mut antwort = datei_antwort(typ, "inline", name, bytes);
    antwort
        .headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    antwort
}

/// Bildtypen, die inline gezeigt werden duerfen (kein SVG: das waere ausfuehrbar).
fn bild_typ(name: &str) -> Option<&'static str> {
    let endung = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match endung.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        _ => return None,
    })
}

/// `Content-Disposition` mit ASCII-Fallback und `filename*` (RFC 6266).
fn disposition(art: &str, name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut kodiert = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_') {
            kodiert.push(char::from(byte));
        } else {
            kodiert.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("{art}; filename=\"{ascii}\"; filename*=UTF-8''{kodiert}")
}

fn datei_antwort(typ: &str, art: &str, name: &str, bytes: Vec<u8>) -> Response {
    let mut antwort = (StatusCode::OK, bytes).into_response();
    let kopf = antwort.headers_mut();
    if let Ok(wert) = HeaderValue::from_str(typ) {
        kopf.insert(header::CONTENT_TYPE, wert);
    }
    if let Ok(wert) = HeaderValue::from_str(&disposition(art, name)) {
        kopf.insert(header::CONTENT_DISPOSITION, wert);
    }
    kopf.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    setze_sicherheits_header(kopf);
    antwort
}

fn fehler_antwort(
    zustand: &AppState,
    aktion: &str,
    pfad: &str,
    fehler: &ErgebnisFehler,
) -> Response {
    match fehler {
        ErgebnisFehler::Unbekannt => json_fehler(StatusCode::NOT_FOUND, "Unknown run"),
        ErgebnisFehler::NichtGefunden => json_fehler(StatusCode::NOT_FOUND, "Not found"),
        ErgebnisFehler::Ungueltig(grund) => {
            audit_abgewiesen(zustand, StatusCode::CONFLICT, grund, pfad);
            json_fehler(StatusCode::CONFLICT, "Run cannot be inspected")
        }
        ErgebnisFehler::ZuGross(grund) => json_fehler(StatusCode::PAYLOAD_TOO_LARGE, grund.clone()),
        ErgebnisFehler::Intern(detail) => {
            audit_fehler(zustand, aktion, detail, Some(pfad));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error")
        }
    }
}

fn lauf_und_ledger(
    zustand: &AppState,
    id: &str,
    pfad: &str,
) -> Result<(SqliteLedger, RunId), super::ApiError> {
    let Ok(run_id) = RunId::parse(id) else {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid run ID", pfad);
        return Err(json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id").into());
    };
    match ledger_lesen(&zustand.daten) {
        Ok(Some(ledger)) => Ok((ledger, run_id)),
        Ok(None) => Err(json_fehler(StatusCode::NOT_FOUND, "Unknown run").into()),
        Err(detail) => {
            audit_fehler(zustand, "results", &detail, Some(pfad));
            Err(json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error").into())
        }
    }
}

/// Hoechstzahl gleichzeitiger Exporte (ZIP, Einzeldatei): beide halten bis zu
/// 200 bzw. 50 MiB im Speicher.
const MAX_GLEICHZEITIG: usize = 2;
static EXPORTE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Belegt einen Exportplatz bis zum Herunterfallen; `None`, wenn alle belegt sind.
struct ExportPlatz;

impl ExportPlatz {
    fn belegen() -> Option<Self> {
        use std::sync::atomic::Ordering;
        #[allow(deprecated)] // MSRV 1.95: try_update erst ab Rust 1.100 stabil.
        EXPORTE
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_GLEICHZEITIG).then_some(n + 1)
            })
            .ok()
            .map(|_| Self)
    }
}

impl Drop for ExportPlatz {
    fn drop(&mut self) {
        EXPORTE.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

fn zu_viele() -> Response {
    let mut antwort = json_fehler(
        StatusCode::TOO_MANY_REQUESTS,
        "Too many concurrent exports, please try again shortly",
    );
    antwort
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
    antwort
}

/// Fuehrt `arbeit` im Blockierpool aus (Ledger und Dateisystem sind synchron).
async fn blockierend<F>(arbeit: F) -> Response
where
    F: FnOnce() -> Response + Send + 'static,
{
    tokio::task::spawn_blocking(arbeit)
        .await
        .unwrap_or_else(|_| json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"))
}

pub(super) async fn liste(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    blockierend(move || {
        let pfad = format!("/api/runs/{id}/results");
        let (ledger, run_id) = match lauf_und_ledger(&zustand, &id, &pfad) {
            Ok(ok) => ok,
            Err(antwort) => return antwort.into_response(),
        };
        let pruefer = |cwd: &str| super::aenderungen::gepruefte_cwd(cwd, &zustand);
        match ergebnisse::liste(&ledger, &zustand.daten, &run_id, &pruefer) {
            Ok(liste) => match serde_json::to_value(&liste) {
                Ok(wert) => Json(wert).into_response(),
                Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
            },
            Err(fehler) => fehler_antwort(&zustand, "results", &pfad, &fehler),
        }
    })
    .await
}

pub(super) async fn datei(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    Query(parameter): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let Some(platz) = ExportPlatz::belegen() else {
        return zu_viele();
    };
    let range_header = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    blockierend(move || {
        let _platz = platz;
        let pfad = format!("/api/runs/{id}/results/file");
        let Some(relativ) = parameter.get("path").filter(|p| !p.is_empty()) else {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "path is missing", &pfad);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: path");
        };
        let inline = parameter.get("disposition").is_some_and(|d| d == "inline");
        let (ledger, run_id) = match lauf_und_ledger(&zustand, &id, &pfad) {
            Ok(ok) => ok,
            Err(antwort) => return antwort.into_response(),
        };
        let pruefer = |cwd: &str| super::aenderungen::gepruefte_cwd(cwd, &zustand);
        let bytes =
            match ergebnisse::datei_lesen(&ledger, &zustand.daten, &run_id, &pruefer, relativ) {
                Ok(bytes) => bytes,
                Err(fehler) => {
                    if matches!(fehler, ErgebnisFehler::NichtGefunden) {
                        audit_abgewiesen(
                            &zustand,
                            StatusCode::NOT_FOUND,
                            "Unknown output file",
                            &pfad,
                        );
                    }
                    return fehler_antwort(&zustand, "results_file", &pfad, &fehler);
                }
            };
        let name = relativ.rsplit('/').next().unwrap_or(relativ.as_str());
        if inline {
            if let Some(typ) = bild_typ(name) {
                return datei_antwort(typ, "inline", name, bytes);
            }
            if let Some(typ) = medien_typ(name) {
                return medien_antwort(typ, name, bytes, range_header.as_deref());
            }
            if std::str::from_utf8(&bytes).is_ok() {
                // Nie als HTML/SVG/JS ausgeliefert: immer Klartext.
                return datei_antwort("text/plain; charset=utf-8", "inline", name, bytes);
            }
        }
        datei_antwort("application/octet-stream", "attachment", name, bytes)
    })
    .await
}

pub(super) async fn zip(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let Some(platz) = ExportPlatz::belegen() else {
        return zu_viele();
    };
    blockierend(move || {
        let _platz = platz;
        let pfad = format!("/api/runs/{id}/results/zip");
        let (ledger, run_id) = match lauf_und_ledger(&zustand, &id, &pfad) {
            Ok(ok) => ok,
            Err(antwort) => return antwort.into_response(),
        };
        let pruefer = |cwd: &str| super::aenderungen::gepruefte_cwd(cwd, &zustand);
        match ergebnisse::zip_bauen(&ledger, &zustand.daten, &run_id, &pruefer) {
            Ok(bytes) => datei_antwort(
                "application/zip",
                "attachment",
                &format!("ergebnisse-{}.zip", &id[4..12]),
                bytes,
            ),
            Err(fehler) => fehler_antwort(&zustand, "results_zip", &pfad, &fehler),
        }
    })
    .await
}

pub(super) async fn ordner_oeffnen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    _koerper: Option<Json<Value>>,
) -> Response {
    blockierend(move || {
        let pfad = format!("/api/runs/{id}/results/open-folder");
        // Nur ein lokaler Desktop kann einen Ordner zeigen; der Server bindet
        // ausschliesslich an Loopback, `xdg-open` braucht eine Sitzung.
        let desktop = ["DISPLAY", "WAYLAND_DISPLAY"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|wert| !wert.is_empty()));
        if !desktop {
            return json_fehler(
                StatusCode::CONFLICT,
                "No local desktop reachable: folder cannot be opened here.",
            );
        }
        let (ledger, run_id) = match lauf_und_ledger(&zustand, &id, &pfad) {
            Ok(ok) => ok,
            Err(antwort) => return antwort.into_response(),
        };
        let pruefer = |cwd: &str| super::aenderungen::gepruefte_cwd(cwd, &zustand);
        let liste = match ergebnisse::liste(&ledger, &zustand.daten, &run_id, &pruefer) {
            Ok(liste) => liste,
            Err(fehler) => return fehler_antwort(&zustand, "results_open", &pfad, &fehler),
        };
        // Der Ordner kommt aus dem validierten cwd des Laufs, nie aus der Anfrage.
        match ergebnisse::ordner_oeffnen(&PathBuf::from(&liste.base)) {
            Ok(()) => {
                super::audit_json(
                    &zustand,
                    json!({
                        "ts": crate::konfig::jetzt_ts(),
                        "action": "results_open_folder",
                        "run_id": id,
                        "result": "succeeded",
                    }),
                );
                Json(json!({"opened": liste.base})).into_response()
            }
            Err(fehler) => fehler_antwort(&zustand, "results_open", &pfad, &fehler),
        }
    })
    .await
}

pub(super) async fn antwort(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    blockierend(move || {
        let pfad = format!("/api/runs/{id}/answer");
        let (ledger, run_id) = match lauf_und_ledger(&zustand, &id, &pfad) {
            Ok(ok) => ok,
            Err(antwort) => return antwort.into_response(),
        };
        match ergebnisse::antwort_markdown_mit_sicht(&ledger, &run_id, false) {
            Ok(text) => datei_antwort(
                "text/markdown; charset=utf-8",
                "attachment",
                &format!("antwort-{}.md", &id[4..12]),
                text.into_bytes(),
            ),
            Err(fehler) => fehler_antwort(&zustand, "answer", &pfad, &fehler),
        }
    })
    .await
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExportQuery {
    format: Option<String>,
    #[serde(default)]
    full: bool,
}

pub(super) async fn export(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    Query(query): Query<ExportQuery>,
) -> Response {
    if query.format.as_deref().unwrap_or("md") != "md" {
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: format");
    }
    blockierend(move || {
        let pfad = format!("/api/runs/{id}/export");
        let (ledger, run_id) = match lauf_und_ledger(&zustand, &id, &pfad) {
            Ok(ok) => ok,
            Err(antwort) => return antwort.into_response(),
        };
        if ledger.zustand(&run_id).is_err() {
            return json_fehler(StatusCode::NOT_FOUND, "Unknown run");
        }
        let kette = match super::kette_ids(&ledger, &run_id) {
            Ok(kette) => kette,
            Err(detail) => {
                return fehler_antwort(&zustand, "export", &pfad, &ErgebnisFehler::Intern(detail));
            }
        };
        let ergebnis = if query.full {
            ergebnisse::konversation_markdown_voll(&ledger, &kette)
        } else {
            ergebnisse::konversation_markdown(&ledger, &kette)
        };
        let dateiname = if query.full {
            format!("kalnor-{id}-voll.md")
        } else {
            format!("kalnor-{id}.md")
        };
        match ergebnis {
            Ok(text) => datei_antwort(
                "text/markdown; charset=utf-8",
                "attachment",
                &dateiname,
                text.into_bytes(),
            ),
            Err(fehler) => fehler_antwort(&zustand, "export", &pfad, &fehler),
        }
    })
    .await
}

pub(super) async fn codeblock(
    State(zustand): State<AppState>,
    AxumPfad((id, seq, index)): AxumPfad<(String, u64, usize)>,
) -> Response {
    blockierend(move || {
        let pfad = format!("/api/runs/{id}/answer/blocks/{seq}/{index}");
        let (ledger, run_id) = match lauf_und_ledger(&zustand, &id, &pfad) {
            Ok(ok) => ok,
            Err(antwort) => return antwort.into_response(),
        };
        let rohtext_erlaubt = super::verwaltung::rohtext_erlaubt(&ledger, &zustand.daten, &run_id);
        match ergebnisse::code_bloecke_mit_sicht(&ledger, &run_id, rohtext_erlaubt) {
            Ok(bloecke) => match bloecke
                .into_iter()
                .find(|b| b.seq == seq && b.index == index)
            {
                Some(block) => datei_antwort(
                    "application/octet-stream",
                    "attachment",
                    &block.name,
                    kalnor_security::filtere_anzeige(&block.inhalt).into_bytes(),
                ),
                None => json_fehler(StatusCode::NOT_FOUND, "Unknown code block"),
            },
            Err(fehler) => fehler_antwort(&zustand, "answer_block", &pfad, &fehler),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exportplaetze_sind_begrenzt_und_werden_frei() {
        let erste = ExportPlatz::belegen().expect("1");
        let zweite = ExportPlatz::belegen().expect("2");
        assert!(
            ExportPlatz::belegen().is_none(),
            "dritter Export wird abgelehnt"
        );
        assert_eq!(zu_viele().status(), StatusCode::TOO_MANY_REQUESTS);
        drop(erste);
        let dritte = ExportPlatz::belegen().expect("frei nach drop");
        drop((zweite, dritte));
        assert_eq!(EXPORTE.load(std::sync::atomic::Ordering::Acquire), 0);
    }

    #[test]
    fn medientypen_und_byte_ranges_werden_korrekt_geparst() {
        assert_eq!(medien_typ("clip.MP4"), Some("video/mp4"));
        assert_eq!(medien_typ("demo.webm"), Some("video/webm"));
        assert_eq!(medien_typ("sound.mp3"), Some("audio/mpeg"));
        assert_eq!(medien_typ("script.html"), None);
        assert_eq!(medien_typ("vektor.svg"), None);

        assert_eq!(parse_byte_range("bytes=0-3", 10), Ok((0, 3)));
        assert_eq!(parse_byte_range("bytes=4-", 10), Ok((4, 9)));
        assert_eq!(parse_byte_range("bytes=5-99", 10), Ok((5, 9)));
        assert_eq!(parse_byte_range("bytes=-4", 10), Ok((6, 9)));
        assert_eq!(parse_byte_range("bytes=-20", 10), Ok((0, 9)));

        for schlecht in [
            "bytes=10-12",
            "bytes=5-2",
            "bytes=-0",
            "bytes=0-1,2-3",
            "items=0-3",
            "",
        ] {
            assert!(parse_byte_range(schlecht, 10).is_err(), "{schlecht}");
        }
        assert!(parse_byte_range("bytes=0-0", 0).is_err());
    }
}
