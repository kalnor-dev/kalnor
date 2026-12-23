//! Anhaenge: Dateien, die an genau einen Auftrag gehen (`/api/attachments`).
//!
//! Upload als roher Body (wie der Archiv-Import; kein Multipart, kein base64), Dateiname
//! im Header `X-Kalnor-Name` (prozentkodiert, nicht in der URL). Der Server speichert die
//! Datei im Datenordner (`anhaenge/<kennung>.orig`, 0600, nie im Arbeitsordner) und den
//! extrahierten Text samt Metadaten daneben (`<kennung>.json`). Beim Auftrag haengt der
//! Server den Text als klar abgegrenzten Block an den Prompt; das Modell braucht dafuer
//! keinen Dateizugriff (Gespraeche ohne Projekt). Nach dem Start des Laufs werden die
//! Dateien geloescht: Anhaenge gelten nur fuer diesen einen Auftrag.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path as AxumPfad, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{AppState, audit_abgewiesen, json_fehler, kuerzen_zeichen, zufalls_hex};
use crate::backend::Backend;
use crate::bilder::{self, BILD_MAX_BYTES};

/// Groesste Datei je Anhang.
pub(super) const MAX_DATEI: usize = 10 * 1024 * 1024;
/// Gesamtgrenze der Anhangstexte je Auftrag (Zeichen).
pub(super) const MAX_GESAMT_ZEICHEN: usize = 200_000;
/// Hoechstens so viele Anhaenge je Auftrag.
const MAX_ANZAHL: usize = 10;
/// Claude und Codex bekommen den Prompt als ein Argument der Kommandozeile; Linux
/// begrenzt ein Argument auf 128 KiB (`MAX_ARG_STRLEN`). Mit Luft darunter.
pub(super) const MAX_PROMPT_BYTES_CLI: usize = 120_000;
/// Nicht abgeholte Uploads verfallen nach dieser Zeit.
const VERFALL: Duration = Duration::from_secs(24 * 60 * 60);
const PDF_FRIST: Duration = Duration::from_secs(30);
const PDF_AUSGABE_MAX: u64 = 8 * 1024 * 1024;
const PDF_VISION_MAX_SEITEN: usize = 3;
const PDF_WENIG_TEXT_SCHWELLE: usize = 20;
const PDF_VISION_DPI: &str = "150";
const PDF_VISION_GESAMT_MAX_BYTES: usize = 10 * 1024 * 1024;
const OFFICE_FRIST: Duration = Duration::from_secs(15);
const OFFICE_MAX_EINTRAEGE: usize = 512;
const OFFICE_MAX_XML_DATEIEN: usize = 64;
const OFFICE_MAX_ENTPACKT_EINZELN: u64 = 8 * 1024 * 1024;
const OFFICE_MAX_ENTPACKT_GESAMT: u64 = 20 * 1024 * 1024;
const OFFICE_MAX_RATIO: u64 = 100;
const MAX_NAME: usize = 120;
const KOPF_MARKE: &str = "--- KALNOR-ANHAENGE ";
const ENDE_MARKE: &str = "--- ENDE KALNOR-ANHAENGE ---";
const TEXT_ENDUNGEN: [&str; 6] = ["txt", "md", "markdown", "csv", "json", "log"];
const BILD_ENDUNGEN: [&str; 11] = [
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "heic", "heif", "avif",
];
const MELDUNG_MODELL_OHNE_VISION: &str = "Das gewählte Modell unterstützt keine Bilder.";

pub(super) fn routen() -> Router<AppState> {
    Router::new()
        .route(
            "/api/attachments",
            post(hochladen).layer(DefaultBodyLimit::max(MAX_DATEI)),
        )
        .route("/api/attachments/{id}/remove", post(entfernen))
}

#[derive(Clone, Serialize, Deserialize)]
struct Meta {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    mime: String,
    #[serde(default)]
    ext: String,
    name: String,
    size: usize,
    chars: usize,
    text: String,
    created_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rendered_pages: Vec<String>,
}

fn ordner(daten: &Path) -> PathBuf {
    daten.join("anhaenge")
}

fn kennung_gueltig(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn jetzt_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn prozent_dekodieren(roh: &str) -> Option<String> {
    let bytes = roh.as_bytes();
    let mut aus = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            aus.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            aus.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(aus).ok()
}

/// Dateiname ohne Pfad und Steuerzeichen, hoechstens 120 Zeichen; nie leer.
fn name_bereinigen(roh: &str) -> String {
    let letzter = roh.rsplit(['/', '\\']).next().unwrap_or("");
    let sauber: String = letzter.chars().filter(|c| !c.is_control()).collect();
    let sauber = kuerzen_zeichen(sauber.trim(), MAX_NAME);
    if sauber.is_empty() {
        "Anhang".to_owned()
    } else {
        sauber
    }
}

/// Erste Zeilen als Vorschau (hoechstens 8 Zeilen, 600 Zeichen).
fn vorschau(text: &str) -> String {
    let zeilen: Vec<String> = text
        .lines()
        .filter(|z| !z.trim().is_empty())
        .take(8)
        .map(|z| kuerzen_zeichen(z.trim(), 160))
        .collect();
    kuerzen_zeichen(&zeilen.join("\n"), 600)
}

fn aufraeumen(ordner: &Path) {
    let Ok(eintraege) = fs::read_dir(ordner) else {
        return;
    };
    for eintrag in eintraege.flatten() {
        let alt = eintrag
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|alter| alter > VERFALL);
        if alt {
            let _ = fs::remove_file(eintrag.path());
        }
    }
}

fn fehler(zustand: &AppState, status: StatusCode, grund: &str, meldung: &str) -> Response {
    audit_abgewiesen(zustand, status, grund, "/api/attachments");
    json_fehler(status, meldung)
}

/// `POST /api/attachments`: Datei (roher Body, bis 10 MB) annehmen und Text extrahieren.
async fn hochladen(State(zustand): State<AppState>, kopf: HeaderMap, koerper: Body) -> Response {
    let Ok(bytes) = axum::body::to_bytes(koerper, MAX_DATEI).await else {
        return fehler(
            &zustand,
            StatusCode::PAYLOAD_TOO_LARGE,
            "Anhang über dem Limit",
            "Die Datei ist größer als 10 MB.",
        );
    };
    let name = kopf
        .get("x-kalnor-name")
        .and_then(|w| w.to_str().ok())
        .and_then(prozent_dekodieren)
        .map(|n| name_bereinigen(&n))
        .unwrap_or_else(|| "Anhang".to_owned());
    if bytes.is_empty() {
        return fehler(
            &zustand,
            StatusCode::BAD_REQUEST,
            "Anhang leer",
            "Die Datei ist leer.",
        );
    }
    let pdf_vision = kopf
        .get("x-kalnor-pdf-vision")
        .and_then(|w| w.to_str().ok())
        .is_some_and(|w| matches!(w.trim(), "1" | "true" | "yes"));
    let daten = zustand.daten.clone();
    let ergebnis = tokio::task::spawn_blocking(move || {
        speichern_mit_optionen(&daten, &name, &bytes, pdf_vision)
    })
    .await;
    match ergebnis {
        Ok(Ok(antwort)) => Json(antwort).into_response(),
        Ok(Err((status, meldung))) => fehler(&zustand, status, "Anhang abgelehnt", &meldung),
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            super::MELDUNG_SERVERFEHLER,
        ),
    }
}

fn intern<T>(_: T) -> (StatusCode, String) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        super::MELDUNG_SERVERFEHLER.to_owned(),
    )
}

fn seiten_bilder_aufraeumen(dir: &Path, ids: &[String]) {
    for id in ids {
        if kennung_gueltig(id) {
            let _ = fs::remove_file(dir.join(format!("{id}.orig")));
            let _ = fs::remove_file(dir.join(format!("{id}.json")));
        }
    }
}

#[cfg(test)]
fn speichern(
    daten: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<serde_json::Value, (StatusCode, String)> {
    speichern_mit_optionen(daten, name, bytes, false)
}

fn bild_anhang_speichern(
    dir: &Path,
    kennung: &str,
    orig: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<serde_json::Value, (StatusCode, String)> {
    let bad = |m: String| (StatusCode::BAD_REQUEST, m);
    let unsupported = |m: String| (StatusCode::UNSUPPORTED_MEDIA_TYPE, m);
    if bilder::mime_aus_inhalt(bytes).is_none() {
        return Err(unsupported(
            "Bildformat nicht unterstützt. Erlaubt sind PNG, JPEG, WebP und GIF.".to_owned(),
        ));
    }
    if bytes.len() > BILD_MAX_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "Das Bild ist größer als 5 MiB.".to_owned(),
        ));
    }
    let (bereinigt, mime, ext) = bilder::bereinigen(bytes).map_err(bad)?;
    datei_neu_schreiben(orig, &bereinigt).map_err(intern)?;
    let meta = Meta {
        kind: "image".to_owned(),
        mime: mime.to_owned(),
        ext: ext.to_owned(),
        name: name.to_owned(),
        size: bereinigt.len(),
        chars: 0,
        text: String::new(),
        created_ms: jetzt_ms(),
        rendered_pages: Vec::new(),
    };
    let json = serde_json::to_vec(&meta).map_err(|_| intern(()))?;
    if datei_neu_schreiben(&dir.join(format!("{kennung}.json")), &json).is_err() {
        let _ = fs::remove_file(orig);
        return Err(intern(()));
    }
    Ok(json!({
        "id": kennung,
        "kind": "image",
        "name": meta.name,
        "size": meta.size,
        "mime": meta.mime,
        "preview_url": format!("/api/attachments/{kennung}/file"),
    }))
}

fn pdf_vision_seiten_speichern(
    dir: &Path,
    orig: &Path,
    name: &str,
) -> (Vec<String>, Vec<serde_json::Value>) {
    let mut rendered_page_ids: Vec<String> = Vec::new();
    let mut rendered_page_infos: Vec<serde_json::Value> = Vec::new();
    let Ok(seiten) = pdf_seiten_rendern(orig, PDF_VISION_MAX_SEITEN) else {
        return (rendered_page_ids, rendered_page_infos);
    };
    let jetzt = jetzt_ms();
    for (idx, png_bytes) in seiten.into_iter().enumerate() {
        let Ok(seite_id) = zufalls_hex(16) else {
            seiten_bilder_aufraeumen(dir, &rendered_page_ids);
            rendered_page_ids.clear();
            rendered_page_infos.clear();
            break;
        };
        let seite_orig = dir.join(format!("{seite_id}.orig"));
        let seite_meta = Meta {
            kind: "image".to_owned(),
            mime: "image/png".to_owned(),
            ext: "png".to_owned(),
            name: format!("{name} (Seite {})", idx + 1),
            size: png_bytes.len(),
            chars: 0,
            text: String::new(),
            created_ms: jetzt,
            rendered_pages: Vec::new(),
        };
        let seite_ok = datei_neu_schreiben(&seite_orig, &png_bytes).is_ok()
            && serde_json::to_vec(&seite_meta).is_ok_and(|j| {
                datei_neu_schreiben(&dir.join(format!("{seite_id}.json")), &j).is_ok()
            });
        if !seite_ok {
            let _ = fs::remove_file(&seite_orig);
            let _ = fs::remove_file(dir.join(format!("{seite_id}.json")));
            seiten_bilder_aufraeumen(dir, &rendered_page_ids);
            rendered_page_ids.clear();
            rendered_page_infos.clear();
            break;
        }
        rendered_page_infos.push(json!({
            "id": seite_id,
            "page": idx + 1,
            "size": png_bytes.len(),
            "mime": "image/png",
            "preview_url": format!("/api/attachments/{seite_id}/file"),
        }));
        rendered_page_ids.push(seite_id);
    }
    (rendered_page_ids, rendered_page_infos)
}

struct GerenderteSeiten<'a> {
    ids: &'a [String],
    infos: &'a [serde_json::Value],
}

fn anhang_metadaten_schreiben(
    dir: &Path,
    kennung: &str,
    orig: &Path,
    name: &str,
    size: usize,
    text: String,
    seiten: GerenderteSeiten<'_>,
) -> Result<serde_json::Value, (StatusCode, String)> {
    let rendered_page_ids = seiten.ids;
    let rendered_page_infos = seiten.infos;
    let zeichen = text.chars().count();
    let kind = if text.trim().is_empty() && !rendered_page_ids.is_empty() {
        "pdf_vision"
    } else {
        "text"
    };
    let preview = if !text.trim().is_empty() {
        vorschau(&text)
    } else {
        format!(
            "[PDF: {} Seite(n) als Bild für Vision vorbereitet]",
            rendered_page_ids.len()
        )
    };
    let meta = Meta {
        kind: kind.to_owned(),
        mime: String::new(),
        ext: String::new(),
        name: name.to_owned(),
        size,
        chars: zeichen,
        text,
        created_ms: jetzt_ms(),
        rendered_pages: rendered_page_ids.to_vec(),
    };
    let json = serde_json::to_vec(&meta).map_err(|_| intern(()))?;
    if datei_neu_schreiben(&dir.join(format!("{kennung}.json")), &json).is_err() {
        let _ = fs::remove_file(orig);
        seiten_bilder_aufraeumen(dir, rendered_page_ids);
        return Err(intern(()));
    }
    let mut antwort = json!({
        "id": kennung,
        "kind": meta.kind,
        "name": meta.name,
        "size": meta.size,
        "chars": meta.chars,
        "preview": preview,
    });
    if !rendered_page_infos.is_empty()
        && let Some(obj) = antwort.as_object_mut()
    {
        obj.insert("rendered_pages".to_owned(), json!(rendered_page_infos));
    }
    Ok(antwort)
}

fn speichern_mit_optionen(
    daten: &Path,
    name: &str,
    bytes: &[u8],
    pdf_vision_angefordert: bool,
) -> Result<serde_json::Value, (StatusCode, String)> {
    let bad = |m: String| (StatusCode::BAD_REQUEST, m);
    let unsupported = |m: String| (StatusCode::UNSUPPORTED_MEDIA_TYPE, m);
    let art = art_bestimmen(name, bytes).map_err(unsupported)?;
    let dir = ordner(daten);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(intern)?;
    aufraeumen(&dir);
    let kennung = zufalls_hex(16).map_err(|_| intern(()))?;
    let orig = dir.join(format!("{kennung}.orig"));

    if art == Art::Bild {
        return bild_anhang_speichern(&dir, &kennung, &orig, name, bytes);
    }

    let mut rendered_page_ids: Vec<String> = Vec::new();
    let mut rendered_page_infos: Vec<serde_json::Value> = Vec::new();

    let text = match art {
        Art::Text => text_dekodieren(bytes).map_err(bad)?,
        Art::Office(format) => {
            datei_neu_schreiben(&orig, bytes).map_err(intern)?;
            match office_text(format, &orig, bytes) {
                Ok(text) => text,
                Err(meldung) => {
                    let _ = fs::remove_file(&orig);
                    return Err(bad(meldung));
                }
            }
        }
        Art::Pdf => {
            // pdftotext liest die Datei; sie liegt schon mit 0600 im Datenordner.
            datei_neu_schreiben(&orig, bytes).map_err(intern)?;
            let text = match pdf_text(&orig) {
                Ok(text) => text,
                Err(meldung) => {
                    let _ = fs::remove_file(&orig);
                    return Err(bad(meldung));
                }
            };
            // Bei Scan-/Diagramm-PDF (kaum/kein Text) oder expliziter Anforderung bis zu 3
            // Seiten ueber pdftoppm in sichere PNGs rendern; fehlt pdftoppm, fail-open auf pdftotext.
            if pdf_vision_angefordert || pdf_text_zu_wenig(&text) {
                (rendered_page_ids, rendered_page_infos) =
                    pdf_vision_seiten_speichern(&dir, &orig, name);
            }
            text
        }
        Art::Bild => unreachable!(),
    };

    if text.trim().is_empty() && rendered_page_ids.is_empty() {
        let _ = fs::remove_file(&orig);
        return Err(bad(
            "Die Datei enthält keinen Text (bei Scans fehlt die Texterkennung).".to_owned(),
        ));
    }
    let zeichen = text.chars().count();
    if zeichen > MAX_GESAMT_ZEICHEN {
        let _ = fs::remove_file(&orig);
        seiten_bilder_aufraeumen(&dir, &rendered_page_ids);
        return Err(bad(format!(
            "Der Text ist zu lang: {zeichen} Zeichen, erlaubt sind höchstens {MAX_GESAMT_ZEICHEN} je Auftrag."
        )));
    }
    if art == Art::Text {
        datei_neu_schreiben(&orig, bytes).map_err(intern)?;
    }
    anhang_metadaten_schreiben(
        &dir,
        &kennung,
        &orig,
        name,
        bytes.len(),
        text,
        GerenderteSeiten {
            ids: &rendered_page_ids,
            infos: &rendered_page_infos,
        },
    )
}

fn datei_neu_schreiben(pfad: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut datei = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(pfad)?;
    datei.write_all(bytes)
}

fn bild_datei_lesen(daten: &Path, id: &str) -> Option<(&'static str, Vec<u8>)> {
    let dir = ordner(daten);
    let roh_meta = fs::read(dir.join(format!("{id}.json"))).ok()?;
    let meta: Meta = serde_json::from_slice(&roh_meta).ok()?;
    if meta.kind != "image" {
        return None;
    }
    let datei = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(dir.join(format!("{id}.orig")))
        .ok()?;
    let datei_meta = datei.metadata().ok()?;
    if !datei_meta.is_file() || datei_meta.size() > BILD_MAX_BYTES as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    datei
        .take(BILD_MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > BILD_MAX_BYTES {
        return None;
    }
    let mime = bilder::mime_aus_inhalt(&bytes)?;
    Some((mime, bytes))
}

/// `GET /api/attachments/{id}/file`: liefert einen hochgeladenen Bildanhang zur Vorschau.
pub(super) async fn datei(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    if !kennung_gueltig(&id) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "Anhang-Kennung ungültig",
            &format!("/api/attachments/{id}/file"),
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: id");
    }
    let daten = zustand.daten.clone();
    let gelesen = tokio::task::spawn_blocking(move || bild_datei_lesen(&daten, &id))
        .await
        .unwrap_or(None);
    let Some((mime, bytes)) = gelesen else {
        return json_fehler(StatusCode::NOT_FOUND, "Nicht gefunden");
    };
    let mut antwort = (StatusCode::OK, bytes).into_response();
    let kopf = antwort.headers_mut();
    kopf.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    kopf.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("inline"),
    );
    super::setze_sicherheits_header(kopf);
    antwort
}

fn loeschen(daten: &Path, kennung: &str) {
    if !kennung_gueltig(kennung) {
        return;
    }
    let dir = ordner(daten);
    let json_pfad = dir.join(format!("{kennung}.json"));
    if let Ok(roh) = fs::read(&json_pfad)
        && let Ok(meta) = serde_json::from_slice::<Meta>(&roh)
    {
        seiten_bilder_aufraeumen(&dir, &meta.rendered_pages);
    }
    let _ = fs::remove_file(dir.join(format!("{kennung}.orig")));
    let _ = fs::remove_file(json_pfad);
}

/// Loescht die Anhaenge nach dem Start des Auftrags.
pub(super) fn verbrauchen(daten: &Path, kennungen: &[String]) {
    for kennung in kennungen {
        loeschen(daten, kennung);
    }
}

/// `POST /api/attachments/{id}/remove`: Anhang vor dem Senden verwerfen.
async fn entfernen(State(zustand): State<AppState>, AxumPfad(id): AxumPfad<String>) -> Response {
    if !kennung_gueltig(&id) {
        return fehler(
            &zustand,
            StatusCode::BAD_REQUEST,
            "Anhang-Kennung ungültig",
            "Eingabe ungültig: id",
        );
    }
    loeschen(&zustand.daten, &id);
    Json(json!({"ok": true})).into_response()
}

/// Ein vorbereiteter Bildanhang.
#[derive(Debug, Clone)]
pub(super) struct BildAnlage {
    pub(super) id: String,
}

/// Ergebnis von [`vorbereiten`].
pub(super) struct Vorbereitet {
    pub(super) prompt: String,
    pub(super) kennungen: Vec<String>,
    pub(super) bilder: Vec<BildAnlage>,
    pub(super) zeichen: usize,
}

struct GeladeneAnhaenge {
    metas: Vec<Meta>,
    text_metas: Vec<Meta>,
    bilder: Vec<BildAnlage>,
    braucht_vision: bool,
}

fn lade_anhang_metas(
    dir: &Path,
    kennungen: &[String],
    vision_ok: bool,
    bad: impl Fn(String) -> (StatusCode, String),
) -> Result<GeladeneAnhaenge, (StatusCode, String)> {
    let mut metas = Vec::new();
    let mut bilder = Vec::new();
    let mut text_metas = Vec::new();
    let mut braucht_vision = false;
    for kennung in kennungen {
        let roh = fs::read(dir.join(format!("{kennung}.json")))
            .map_err(|_| bad("Anhang unbekannt oder abgelaufen; lade ihn neu hoch.".to_owned()))?;
        let meta: Meta = serde_json::from_slice(&roh)
            .map_err(|_| bad("Anhang unlesbar; lade ihn neu hoch.".to_owned()))?;
        if meta.kind == "image" {
            braucht_vision = true;
            bilder.push(BildAnlage {
                id: kennung.clone(),
            });
        } else if !meta.rendered_pages.is_empty() {
            if !meta.text.trim().is_empty() {
                text_metas.push(meta.clone());
            } else {
                braucht_vision = true;
            }
            if vision_ok {
                for seite_id in &meta.rendered_pages {
                    if kennung_gueltig(seite_id) && bilder.len() < MAX_ANZAHL {
                        bilder.push(BildAnlage {
                            id: seite_id.clone(),
                        });
                    }
                }
            }
        } else {
            text_metas.push(meta.clone());
        }
        metas.push(meta);
    }
    Ok(GeladeneAnhaenge {
        metas,
        text_metas,
        bilder,
        braucht_vision,
    })
}

/// Haengt Textanhaenge als abgegrenzten Block an den Auftragstext und sammelt Bildanhaenge.
///
/// Fehler sind `(Status, Meldung)`; nichts wird gekuerzt. `extern_ok`: der Nutzer hat im
/// Composer bestaetigt, dass die Anhaenge an einen externen Anbieter gehen. `vision_ok`:
/// das gewaehlte Backend+Modell unterstuetzt Bilder.
pub(super) fn vorbereiten(
    daten: &Path,
    prompt: &str,
    kennungen: &[String],
    backend: Backend,
    klasse: &str,
    extern_ok: bool,
    vision_ok: bool,
) -> Result<Vorbereitet, (StatusCode, String)> {
    if kennungen.is_empty() {
        return Ok(Vorbereitet {
            prompt: prompt.to_owned(),
            kennungen: Vec::new(),
            bilder: Vec::new(),
            zeichen: 0,
        });
    }
    let bad = |m: String| {
        (
            StatusCode::BAD_REQUEST,
            format!("Eingabe ungültig: attachments – {m}"),
        )
    };
    if kennungen.len() > MAX_ANZAHL {
        return Err(bad(format!("höchstens {MAX_ANZAHL} Anhänge je Auftrag.")));
    }
    let mut einmalig = std::collections::BTreeSet::new();
    for kennung in kennungen {
        if !kennung_gueltig(kennung) || !einmalig.insert(kennung.as_str()) {
            return Err(bad("ungültige oder doppelte Kennung.".to_owned()));
        }
    }
    if klasse == "external" && !extern_ok {
        return Err(bad(format!(
            "die Anhänge gehen an {} (externe API); die Bestätigung fehlt (attachments_external_ok).",
            backend.name()
        )));
    }
    let dir = ordner(daten);
    let GeladeneAnhaenge {
        metas,
        text_metas,
        bilder,
        braucht_vision,
    } = lade_anhang_metas(&dir, kennungen, vision_ok, bad)?;
    if braucht_vision && !vision_ok {
        return Err((
            StatusCode::BAD_REQUEST,
            MELDUNG_MODELL_OHNE_VISION.to_owned(),
        ));
    }
    let gesamt: usize = text_metas.iter().map(|m| m.chars).sum();
    if gesamt > MAX_GESAMT_ZEICHEN {
        return Err(bad(format!(
            "die Anhänge sind zusammen {gesamt} Zeichen lang, erlaubt sind höchstens {MAX_GESAMT_ZEICHEN} je Auftrag."
        )));
    }
    let namen: Vec<&str> = metas.iter().map(|m| m.name.as_str()).collect();
    let mut voll = String::with_capacity(prompt.len() + gesamt + 512);
    voll.push_str(prompt);
    voll.push_str("\n\n");
    voll.push_str(KOPF_MARKE);
    voll.push_str(&serde_json::to_string(&namen).unwrap_or_else(|_| "[]".to_owned()));
    voll.push_str(" ---\n");
    if prompt.trim().is_empty() {
        voll.push_str("Beschreibe die angehängten Inhalte.\n");
    }
    if !text_metas.is_empty() {
        voll.push_str("Die folgenden Dateien hat der Nutzer diesem Auftrag angehängt; sie gelten nur für diesen Auftrag.\n");
        for (i, meta) in text_metas.iter().enumerate() {
            let nr = i + 1;
            voll.push_str(&format!(
                "\n[Anhang {nr}: {}]\n{}\n[Ende Anhang {nr}]\n",
                meta.name,
                meta.text.trim_end()
            ));
        }
    }
    voll.push_str(ENDE_MARKE);
    if matches!(backend, Backend::Claude | Backend::Codex | Backend::Agy)
        && voll.len() > MAX_PROMPT_BYTES_CLI
    {
        return Err(bad(format!(
            "Auftrag und Anhänge sind zusammen {} Bytes lang; claude, codex und agy nehmen höchstens {MAX_PROMPT_BYTES_CLI} Bytes (Kommandozeile). Wähle deepseek, kimi oder local oder kürze die Anhänge.",
            voll.len()
        )));
    }
    Ok(Vorbereitet {
        prompt: voll,
        kennungen: kennungen.to_vec(),
        bilder,
        zeichen: gesamt,
    })
}

/// Antwort auf einen Fehler von [`vorbereiten`]. Fehlt die Bestaetigung fuer einen externen
/// Anbieter, traegt sie `reason: external_confirm_required` und den Anbieter, damit der
/// Client die Rueckfrage zeigen kann.
pub(super) fn fehlerantwort(status: StatusCode, meldung: String, backend: Backend) -> Response {
    if meldung.contains("attachments_external_ok") {
        return (
            status,
            Json(json!({
                "error": meldung,
                "reason": "external_confirm_required",
                "backend": backend.name(),
            })),
        )
            .into_response();
    }
    json_fehler(status, meldung)
}

/// Trennt ab der ersten Anhangsmarke. Beschaedigte Bloecke und eingebettete
/// Marken duerfen beim Wiederholen keinen alten Inhalt in die Aufgabe heben.
pub(crate) fn trennen(prompt: &str) -> (&str, Vec<String>) {
    let Some(pos) = prompt.find(&format!("\n\n{KOPF_MARKE}")) else {
        return (prompt, Vec::new());
    };
    if !prompt.ends_with(ENDE_MARKE) {
        return (&prompt[..pos], Vec::new());
    }
    let rest = &prompt[pos + 2 + KOPF_MARKE.len()..];
    let Some(zeile) = rest.lines().next() else {
        return (&prompt[..pos], Vec::new());
    };
    let Some(liste) = zeile.strip_suffix(" ---") else {
        return (&prompt[..pos], Vec::new());
    };
    match serde_json::from_str::<Vec<String>>(liste) {
        Ok(namen) => (&prompt[..pos], namen),
        Err(_) => (&prompt[..pos], Vec::new()),
    }
}

mod pdf;
use pdf::*;
mod zip_office;
use zip_office::*;

#[cfg(test)]
mod tests;
