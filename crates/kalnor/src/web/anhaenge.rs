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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OfficeFormat {
    Docx,
    Xlsx,
    Pptx,
    Ods,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Art {
    Text,
    Pdf,
    Bild,
    Office(OfficeFormat),
}

fn ist_bild_magic(b: &[u8]) -> bool {
    b.starts_with(b"\x89PNG")
        || b.starts_with(&[0xFF, 0xD8, 0xFF])
        || b.starts_with(b"GIF8")
        || (b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP")
        || b.starts_with(b"BM") && b.len() > 14 && b[6..10] == [0, 0, 0, 0]
        || b.starts_with(b"II*\0")
        || b.starts_with(b"MM\0*")
        || (b.len() >= 12
            && &b[4..8] == b"ftyp"
            && matches!(&b[8..12], b"heic" | b"heix" | b"mif1" | b"avif"))
}

fn art_bestimmen(name: &str, bytes: &[u8]) -> Result<Art, String> {
    let ende = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    if ist_bild_magic(bytes) || BILD_ENDUNGEN.contains(&ende.as_str()) {
        return Ok(Art::Bild);
    }
    let kopf = &bytes[..bytes.len().min(1024)];
    if kopf.windows(5).any(|f| f == b"%PDF-") && (ende == "pdf" || kopf.starts_with(b"%PDF-")) {
        return Ok(Art::Pdf);
    }
    if ende == "pdf" {
        return Err("Keine gültige PDF-Datei.".to_owned());
    }
    let office = match ende.as_str() {
        "docx" => Some(OfficeFormat::Docx),
        "xlsx" => Some(OfficeFormat::Xlsx),
        "pptx" => Some(OfficeFormat::Pptx),
        "ods" => Some(OfficeFormat::Ods),
        _ => None,
    };
    if let Some(format) = office {
        if !bytes.starts_with(b"PK\x03\x04") {
            return Err("Keine gültige Office-Datei (ungültiges ZIP-Archiv).".to_owned());
        }
        return Ok(Art::Office(format));
    }
    if TEXT_ENDUNGEN.contains(&ende.as_str()) {
        return Ok(Art::Text);
    }
    Err(
        "Dateityp nicht unterstützt. Erlaubt sind PDF, DOCX, XLSX, PPTX, ODS, txt, md, csv, json und log."
            .to_owned(),
    )
}

fn text_dekodieren(bytes: &[u8]) -> Result<String, String> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    if bytes.contains(&0) {
        return Err("Die Datei ist kein Text (enthält Binärdaten).".to_owned());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| {
        "Die Datei ist kein gültiges UTF-8. Speichere sie als UTF-8-Text.".to_owned()
    })?;
    Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// Sucht ein Programm ueber `PATH` (kein fester Pfad).
fn programm_suchen(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|p| {
            fs::metadata(p)
                .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        })
}

/// PDF-Text ueber `pdftotext` (ohne Shell, Datei als Argument, mit Frist und Ausgabegrenze).
fn pdf_text(datei: &Path) -> Result<String, String> {
    let Some(programm) = programm_suchen("pdftotext") else {
        return Err(
            "PDF-Text kann nicht gelesen werden: pdftotext (poppler-utils) ist nicht installiert."
                .to_owned(),
        );
    };
    let mut kind = Command::new(programm)
        .args(["-enc", "UTF-8", "-layout"])
        .arg(datei)
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "pdftotext lässt sich nicht starten.".to_owned())?;
    let Some(stdout) = kind.stdout.take() else {
        let _ = kind.kill();
        return Err("pdftotext lässt sich nicht starten.".to_owned());
    };
    let leser = std::thread::spawn(move || {
        let mut puffer = Vec::new();
        let _ = stdout.take(PDF_AUSGABE_MAX + 1).read_to_end(&mut puffer);
        puffer
    });
    let start = std::time::Instant::now();
    let status = loop {
        match kind.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if start.elapsed() < PDF_FRIST => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = kind.kill();
                let _ = kind.wait();
                break None;
            }
        }
    };
    let ausgabe = leser.join().unwrap_or_default();
    let Some(status) = status else {
        return Err("Das PDF braucht zu lange zum Lesen (Frist 30 s).".to_owned());
    };
    if !status.success() {
        return Err("Das PDF lässt sich nicht lesen (verschlüsselt oder beschädigt).".to_owned());
    }
    if ausgabe.len() as u64 > PDF_AUSGABE_MAX {
        return Err("Der Text des PDF ist zu groß.".to_owned());
    }
    let text = String::from_utf8_lossy(&ausgabe).replace('\u{c}', "\n");
    let text: Vec<&str> = text.lines().map(str::trim_end).collect();
    Ok(text.join("\n").trim().to_owned())
}

// ---------------------------------------------------------------------------
// PDF-Vision-Vorbereitung (pdftoppm -> temporäre bereinigte PNGs, max. 3 Seiten)
// ---------------------------------------------------------------------------

struct TempOrdner(PathBuf);

impl TempOrdner {
    fn neu(praefix: &str) -> Result<Self, String> {
        let zufall = zufalls_hex(8).map_err(|_| "Temporärer Ordner nicht erzeugbar.".to_owned())?;
        let pfad = std::env::temp_dir().join(format!("{praefix}-{zufall}"));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&pfad)
            .map_err(|_| "Temporärer Ordner nicht anlegbar.".to_owned())?;
        Ok(Self(pfad))
    }

    fn pfad(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempOrdner {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn pdf_text_zu_wenig(text: &str) -> bool {
    text.chars().filter(|c| !c.is_whitespace()).count() < PDF_WENIG_TEXT_SCHWELLE
}

fn seiten_nummer_aus_png(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("page-")?.strip_suffix(".png")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse::<u32>().ok()
}

/// Rendert bis zu `max_seiten` (max. 3) eines PDF ueber `pdftoppm` sicher in bereinigte PNGs.
/// Fehlt `pdftoppm`, liefert sie `Ok(Vec::new())` (fail-open auf `pdftotext`).
fn pdf_seiten_rendern(pdf_datei: &Path, max_seiten: usize) -> Result<Vec<Vec<u8>>, String> {
    pdf_seiten_rendern_mit(
        programm_suchen("pdftoppm").as_deref(),
        pdf_datei,
        max_seiten,
    )
}

fn pdf_seiten_rendern_mit(
    programm: Option<&Path>,
    pdf_datei: &Path,
    max_seiten: usize,
) -> Result<Vec<Vec<u8>>, String> {
    let Some(programm) = programm else {
        return Ok(Vec::new());
    };
    let seiten_limit = max_seiten.clamp(1, PDF_VISION_MAX_SEITEN);
    let temp = TempOrdner::neu("kalnor-pdf")?;
    let abs_pdf = std::path::absolute(pdf_datei)
        .map_err(|_| "PDF-Pfad konnte nicht aufgelöst werden.".to_owned())?;
    let praefix = temp.pfad().join("page");

    let mut kind = Command::new(programm)
        .args([
            "-png",
            "-r",
            PDF_VISION_DPI,
            "-f",
            "1",
            "-l",
            &seiten_limit.to_string(),
        ])
        .arg(&abs_pdf)
        .arg(&praefix)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "pdftoppm lässt sich nicht starten.".to_owned())?;

    let start = std::time::Instant::now();
    let status = loop {
        match kind.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if start.elapsed() < PDF_FRIST => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = kind.kill();
                let _ = kind.wait();
                break None;
            }
        }
    };
    let Some(status) = status else {
        return Err("PDF-Rendering braucht zu lange (Frist 30 s).".to_owned());
    };
    if !status.success() {
        return Err("PDF-Seiten konnten nicht gerendert werden.".to_owned());
    }

    let mut dateien: Vec<(u32, PathBuf)> = Vec::new();
    let eintraege =
        fs::read_dir(temp.pfad()).map_err(|_| "Gerenderte Seiten nicht lesbar.".to_owned())?;
    for eintrag in eintraege.flatten() {
        let name = eintrag.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(nr) = seiten_nummer_aus_png(name_str) {
            dateien.push((nr, eintrag.path()));
        }
    }
    dateien.sort_by_key(|(nr, _)| *nr);
    dateien.truncate(seiten_limit);

    let mut ergebnis = Vec::with_capacity(dateien.len());
    let mut gesamt_bytes: usize = 0;
    for (_, pfad) in dateien {
        let datei = OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&pfad)
            .map_err(|_| "Gerenderte PDF-Seite nicht lesbar.".to_owned())?;
        let meta = datei
            .metadata()
            .map_err(|_| "Metadaten der PDF-Seite nicht lesbar.".to_owned())?;
        if !meta.is_file() || meta.size() > BILD_MAX_BYTES as u64 {
            return Err("Gerenderte PDF-Seite überschreitet 5 MiB.".to_owned());
        }
        let mut roh = Vec::new();
        datei
            .take(BILD_MAX_BYTES as u64 + 1)
            .read_to_end(&mut roh)
            .map_err(|_| "Gerenderte PDF-Seite nicht lesbar.".to_owned())?;
        if roh.len() > BILD_MAX_BYTES {
            return Err("Gerenderte PDF-Seite überschreitet 5 MiB.".to_owned());
        }
        let (bereinigt, mime, _) = bilder::bereinigen(&roh)?;
        if mime != "image/png" {
            return Err("Gerenderte PDF-Seite ist kein gültiges PNG.".to_owned());
        }
        gesamt_bytes = gesamt_bytes
            .checked_add(bereinigt.len())
            .filter(|&summe| summe <= PDF_VISION_GESAMT_MAX_BYTES)
            .ok_or_else(|| "Gerenderte PDF-Seiten überschreiten das Gesamtlimit.".to_owned())?;
        ergebnis.push(bereinigt);
    }
    Ok(ergebnis)
}

// ---------------------------------------------------------------------------
// Sichere Office-Verarbeitung (.docx, .xlsx, .pptx, .ods)
// ---------------------------------------------------------------------------

struct ZipEintrag {
    name: String,
    methode: u16,
    crc32: u32,
    komprimiert: u32,
    entpackt: u32,
    daten_start: usize,
    daten_ende: usize,
}

fn crc32_ieee(daten: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in daten {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn lese_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn lese_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn zip_pfad_sicher(name: &str) -> bool {
    if name.is_empty() || name.len() > 256 {
        return false;
    }
    if name.starts_with('/')
        || name.contains('\\')
        || name.contains(':')
        || name.chars().any(char::is_control)
    {
        return false;
    }
    for teil in name.split('/') {
        if teil == ".." || teil == "." {
            return false;
        }
    }
    true
}

fn zip_eintrag_name_unzip_sicher(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'.'))
}

/// Parst und prueft das Central Directory + Local Headers eines ZIP-Archivs auf
/// Zip-Bombs, Path-Traversal, Symlinks, Verschluesselung und Beschaedigung.
fn zip_verzeichnis_pruefen(bytes: &[u8]) -> Result<Vec<ZipEintrag>, String> {
    if bytes.len() < 22 || !bytes.starts_with(b"PK\x03\x04") {
        return Err("Ungültiges oder abgeschnittenes ZIP-Archiv.".to_owned());
    }
    if bytes.len() > MAX_DATEI {
        return Err("Die Office-Datei überschreitet das Größenlimit.".to_owned());
    }
    let min_eocd = bytes.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    for pos in (min_eocd..=bytes.len() - 22).rev() {
        if lese_u32_le(bytes, pos) == Some(0x0605_4B50)
            && let Some(kommentar_len) = lese_u16_le(bytes, pos + 20)
            && pos + 22 + usize::from(kommentar_len) == bytes.len()
        {
            eocd_pos = Some(pos);
            break;
        }
    }
    let eocd = eocd_pos.ok_or_else(|| "Ungültiges ZIP-Archiv (EOCD fehlt).".to_owned())?;
    let disk_nr = lese_u16_le(bytes, eocd + 4).unwrap_or(1);
    let cd_disk = lese_u16_le(bytes, eocd + 6).unwrap_or(1);
    let anzahl_disk = lese_u16_le(bytes, eocd + 8).unwrap_or(0);
    let anzahl_gesamt = lese_u16_le(bytes, eocd + 10).unwrap_or(0);
    let cd_groesse = lese_u32_le(bytes, eocd + 12).unwrap_or(0);
    let cd_offset = lese_u32_le(bytes, eocd + 16).unwrap_or(0);

    if disk_nr != 0 || cd_disk != 0 || anzahl_disk != anzahl_gesamt {
        return Err("Mehrteilige oder beschädigte ZIP-Archive werden abgelehnt.".to_owned());
    }
    if anzahl_gesamt == u16::MAX || cd_groesse == u32::MAX || cd_offset == u32::MAX {
        return Err("ZIP64-Archive werden nicht unterstützt.".to_owned());
    }
    let anzahl = usize::from(anzahl_gesamt);
    if anzahl == 0 {
        return Err("Das ZIP-Archiv ist leer.".to_owned());
    }
    if anzahl > OFFICE_MAX_EINTRAEGE {
        return Err(format!(
            "ZIP-Archiv enthält zu viele Einträge ({anzahl}, erlaubt höchstens {OFFICE_MAX_EINTRAEGE})."
        ));
    }
    let cd_start = cd_offset as usize;
    let cd_ende = cd_start
        .checked_add(cd_groesse as usize)
        .filter(|&e| e <= eocd)
        .ok_or_else(|| "Ungültiges ZIP-Inhaltsverzeichnis.".to_owned())?;

    let mut pos = cd_start;
    let mut summe_komprimiert: u64 = 0;
    let mut summe_entpackt: u64 = 0;
    let mut gesehen = std::collections::BTreeSet::new();
    let mut eintraege = Vec::with_capacity(anzahl);

    for _ in 0..anzahl {
        if pos.checked_add(46).is_none_or(|e| e > cd_ende)
            || lese_u32_le(bytes, pos) != Some(0x0201_4B50)
        {
            return Err("Beschädigtes ZIP-Inhaltsverzeichnis.".to_owned());
        }
        let version_made = lese_u16_le(bytes, pos + 4).unwrap_or(0);
        let flags = lese_u16_le(bytes, pos + 8).unwrap_or(0);
        let methode = lese_u16_le(bytes, pos + 10).unwrap_or(u16::MAX);
        let crc = lese_u32_le(bytes, pos + 16).unwrap_or(0);
        let komprimiert = lese_u32_le(bytes, pos + 20).unwrap_or(u32::MAX);
        let entpackt = lese_u32_le(bytes, pos + 24).unwrap_or(u32::MAX);
        let name_len = usize::from(lese_u16_le(bytes, pos + 28).unwrap_or(0));
        let extra_len = usize::from(lese_u16_le(bytes, pos + 30).unwrap_or(0));
        let kommentar_len = usize::from(lese_u16_le(bytes, pos + 32).unwrap_or(0));
        let ext_attr = lese_u32_le(bytes, pos + 38).unwrap_or(0);
        let lokal_offset = lese_u32_le(bytes, pos + 42).unwrap_or(u32::MAX);

        if flags & 0x0001 != 0 {
            return Err("Verschlüsselte Office-Dateien werden nicht unterstützt.".to_owned());
        }
        if methode != 0 && methode != 8 {
            return Err("Nicht unterstützte ZIP-Kompressionsmethode.".to_owned());
        }
        if komprimiert == u32::MAX || entpackt == u32::MAX || lokal_offset == u32::MAX {
            return Err("ZIP64-Einträge werden nicht unterstützt.".to_owned());
        }
        // Unix-Symlinks im ZIP-Archiv ablehnen.
        if (version_made >> 8) == 3 && ((ext_attr >> 16) & 0o170_000) == 0o120_000 {
            return Err("ZIP-Archiv enthält unzulässige Symlinks.".to_owned());
        }

        let name_start = pos + 46;
        let name_ende = name_start
            .checked_add(name_len)
            .filter(|&e| e <= cd_ende)
            .ok_or_else(|| "Beschädigter ZIP-Dateiname.".to_owned())?;
        let name = std::str::from_utf8(&bytes[name_start..name_ende])
            .map_err(|_| "ZIP-Dateiname ist kein gültiges UTF-8.".to_owned())?
            .to_owned();
        if !zip_pfad_sicher(&name) {
            return Err(format!("Unzulässiger Pfad im ZIP-Archiv: {name}"));
        }
        if !gesehen.insert(name.clone()) {
            return Err("ZIP-Archiv enthält doppelte Einträge.".to_owned());
        }

        if u64::from(entpackt) > OFFICE_MAX_ENTPACKT_EINZELN {
            return Err(
                "ZIP-Bombe oder zu großer Eintrag erkannt (Einzeldatei-Limit überschritten)."
                    .to_owned(),
            );
        }
        summe_komprimiert = summe_komprimiert
            .checked_add(u64::from(komprimiert))
            .filter(|&s| s <= MAX_DATEI as u64)
            .ok_or_else(|| "ZIP-Kompressionsgröße überschreitet das Limit.".to_owned())?;
        summe_entpackt = summe_entpackt
            .checked_add(u64::from(entpackt))
            .filter(|&s| s <= OFFICE_MAX_ENTPACKT_GESAMT)
            .ok_or_else(|| {
                "ZIP-Bombe erkannt (entpackte Gesamtgröße überschreitet 20 MiB).".to_owned()
            })?;
        if entpackt > 65_536
            && (komprimiert == 0 || u64::from(entpackt) / u64::from(komprimiert) > OFFICE_MAX_RATIO)
        {
            return Err("ZIP-Bombe erkannt (unzulässiges Kompressionsverhältnis).".to_owned());
        }

        let lokal = lokal_offset as usize;
        if lokal.checked_add(30).is_none_or(|e| e > cd_start)
            || lese_u32_le(bytes, lokal) != Some(0x0403_4B50)
        {
            return Err("Beschädigter lokaler ZIP-Header.".to_owned());
        }
        let l_methode = lese_u16_le(bytes, lokal + 8).unwrap_or(u16::MAX);
        let l_komp = lese_u32_le(bytes, lokal + 18).unwrap_or(0);
        let l_entp = lese_u32_le(bytes, lokal + 22).unwrap_or(0);
        let l_name_len = usize::from(lese_u16_le(bytes, lokal + 26).unwrap_or(0));
        let l_extra_len = usize::from(lese_u16_le(bytes, lokal + 28).unwrap_or(0));
        if l_methode != methode {
            return Err("Abweichende Kompressionsmethode im ZIP-Header.".to_owned());
        }
        if flags & 0x0008 == 0 && (l_komp != komprimiert || l_entp != entpackt) {
            return Err("Abweichende Größenangaben im ZIP-Header.".to_owned());
        }
        let daten_start = lokal
            .checked_add(30)
            .and_then(|v| v.checked_add(l_name_len))
            .and_then(|v| v.checked_add(l_extra_len))
            .ok_or_else(|| "Ungültiger ZIP-Datenversatz.".to_owned())?;
        let daten_ende = daten_start
            .checked_add(komprimiert as usize)
            .filter(|&e| e <= cd_start)
            .ok_or_else(|| "ZIP-Daten überschreiten Archivgrenze.".to_owned())?;

        eintraege.push(ZipEintrag {
            name,
            methode,
            crc32: crc,
            komprimiert,
            entpackt,
            daten_start,
            daten_ende,
        });

        pos = name_ende
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(kommentar_len))
            .filter(|&e| e <= cd_ende)
            .ok_or_else(|| "Beschädigter ZIP-Verzeichniseintrag.".to_owned())?;
    }

    Ok(eintraege)
}

fn zip_eintrag_entpacken(
    zip_pfad: &Path,
    zip_bytes: &[u8],
    eintrag: &ZipEintrag,
    rest_gesamt: &mut u64,
) -> Result<String, String> {
    if !zip_eintrag_name_unzip_sicher(&eintrag.name) {
        return Err(format!("Unzulässiger XML-Eintragsname: {}", eintrag.name));
    }
    let roh = if eintrag.methode == 0 {
        if eintrag.komprimiert != eintrag.entpackt {
            return Err("Inkonsistenter unkomprimierter ZIP-Eintrag.".to_owned());
        }
        let slice = zip_bytes
            .get(eintrag.daten_start..eintrag.daten_ende)
            .ok_or_else(|| "ZIP-Eintrag außerhalb der Archivgrenzen.".to_owned())?;
        if slice.len() as u64 > OFFICE_MAX_ENTPACKT_EINZELN || slice.len() as u64 > *rest_gesamt {
            return Err("ZIP-Bombe erkannt (Entpack-Limit überschritten).".to_owned());
        }
        slice.to_vec()
    } else {
        let Some(programm) = programm_suchen("unzip") else {
            return Err(
                "Office-Datei kann nicht entpackt werden: unzip ist nicht installiert.".to_owned(),
            );
        };
        let abs_zip = std::path::absolute(zip_pfad)
            .map_err(|_| "Archivpfad konnte nicht aufgelöst werden.".to_owned())?;
        let einzel_limit = OFFICE_MAX_ENTPACKT_EINZELN.min(*rest_gesamt);
        let mut kind = Command::new(programm)
            .args(["-p", "-qq"])
            .arg(&abs_zip)
            .arg(&eintrag.name)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "unzip lässt sich nicht starten.".to_owned())?;
        let Some(stdout) = kind.stdout.take() else {
            let _ = kind.kill();
            return Err("unzip lässt sich nicht starten.".to_owned());
        };
        let leser = std::thread::spawn(move || {
            let mut puffer = Vec::new();
            let _ = stdout.take(einzel_limit + 1).read_to_end(&mut puffer);
            puffer
        });
        let start = std::time::Instant::now();
        let status = loop {
            match kind.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if start.elapsed() < OFFICE_FRIST => {
                    std::thread::sleep(Duration::from_millis(15));
                }
                _ => {
                    let _ = kind.kill();
                    let _ = kind.wait();
                    break None;
                }
            }
        };
        let ausgabe = leser.join().unwrap_or_default();
        if ausgabe.len() as u64 > einzel_limit {
            return Err("ZIP-Bombe erkannt (entpackte Daten überschreiten Limit).".to_owned());
        }
        let Some(status) = status else {
            return Err("Entpacken der Office-Datei dauert zu lange (Frist 15 s).".to_owned());
        };
        if !status.success() {
            return Err("Office-Datei ist beschädigt und lässt sich nicht entpacken.".to_owned());
        }
        ausgabe
    };

    if crc32_ieee(&roh) != eintrag.crc32 {
        return Err("Office-Datei ist beschädigt (CRC-32-Prüfung fehlgeschlagen).".to_owned());
    }
    *rest_gesamt = rest_gesamt.saturating_sub(roh.len() as u64);
    let ohne_bom = roh.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&roh);
    String::from_utf8(ohne_bom.to_vec())
        .map_err(|_| "XML-Inhalt der Office-Datei ist kein gültiges UTF-8.".to_owned())
}

/// Dekodiert ausschliesslich die 5 vordefinierten XML-Zeichenreferenzen sowie sichere
/// numerische Zeichenreferenzen. Benutzerdefinierte/externe Entities (XXE, Billion Laughs)
/// werden NIEMALS aufgeloest und bleiben harmloser Rohtext.
fn xml_entitaeten_dekodieren(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut aus = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        aus.push_str(&rest[..amp]);
        let ab = &rest[amp..];
        let Some(semi) = ab.find(';').filter(|&s| s <= 16) else {
            aus.push('&');
            rest = &ab[1..];
            continue;
        };
        let token = &ab[1..semi];
        let ersetzt = match token {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if token.starts_with("#x") || token.starts_with("#X") => {
                u32::from_str_radix(&token[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                    .filter(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r'))
            }
            _ if token.starts_with('#') => token[1..]
                .parse::<u32>()
                .ok()
                .and_then(char::from_u32)
                .filter(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r')),
            _ => None,
        };
        if let Some(ch) = ersetzt {
            aus.push(ch);
            rest = &ab[semi + 1..];
        } else {
            // Unbekannte Entity (z. B. &xxe;, &lol9;) niemals aufloesen.
            aus.push_str(&ab[..=semi]);
            rest = &ab[semi + 1..];
        }
    }
    aus.push_str(rest);
    aus
}

enum XmlToken<'a> {
    Start { name: &'a str, roh: &'a str },
    Ende(&'a str),
    Text(String),
}

fn xml_tag_ende(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            None => {}
        }
        i += 1;
    }
    None
}

fn xml_doctype_ende(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let mut tiefe: usize = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'[' => tiefe = tiefe.saturating_add(1),
            None if b == b']' => tiefe = tiefe.saturating_sub(1),
            None if b == b'>' && tiefe == 0 => return Some(i),
            None => {}
        }
        i += 1;
    }
    None
}

/// Durchlaeuft XML ohne DTD-/Entity-Auswertung: `<!DOCTYPE ...>`, `<!ENTITY ...>`,
/// Kommentare und Processing-Instructions werden uebersprungen; CDATA bleibt Rohtext.
fn xml_durchlaufen(xml: &str, mut f: impl FnMut(XmlToken<'_>)) {
    let bytes = xml.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        if bytes[pos] != b'<' {
            let ende = xml[pos..].find('<').map_or(bytes.len(), |off| pos + off);
            f(XmlToken::Text(xml_entitaeten_dekodieren(&xml[pos..ende])));
            pos = ende;
            continue;
        }
        let rest = &xml[pos..];
        if rest.starts_with("<!--") {
            pos = rest.find("-->").map_or(bytes.len(), |off| pos + off + 3);
            continue;
        }
        if let Some(cdata_rest) = rest.strip_prefix("<![CDATA[") {
            if let Some(off) = cdata_rest.find("]]>") {
                let inhalt = &cdata_rest[..off];
                f(XmlToken::Text(inhalt.to_owned()));
                pos += 9 + off + 3;
            } else {
                pos = bytes.len();
            }
            continue;
        }
        if rest.starts_with("<?") {
            pos = rest.find("?>").map_or(bytes.len(), |off| pos + off + 2);
            continue;
        }
        if rest.starts_with("<!") {
            pos = xml_doctype_ende(bytes, pos + 2).map_or(bytes.len(), |ende| ende + 1);
            continue;
        }
        let Some(ende) = xml_tag_ende(bytes, pos + 1) else {
            break;
        };
        let innen = xml[pos + 1..ende].trim();
        pos = ende + 1;
        if innen.is_empty() {
            continue;
        }
        if let Some(name) = innen.strip_prefix('/') {
            let name = name.split_whitespace().next().unwrap_or("");
            if !name.is_empty() {
                f(XmlToken::Ende(name));
            }
            continue;
        }
        let selbstschliessend = innen.ends_with('/');
        let koerper = if selbstschliessend {
            innen[..innen.len() - 1].trim_end()
        } else {
            innen
        };
        let name = koerper.split_whitespace().next().unwrap_or("");
        if !name.is_empty() {
            f(XmlToken::Start { name, roh: koerper });
            if selbstschliessend {
                f(XmlToken::Ende(name));
            }
        }
    }
}

fn xml_attr<'a>(tag_roh: &'a str, attr_name: &str) -> Option<&'a str> {
    let muster = format!("{attr_name}=");
    let mut ab = 0;
    while let Some(rel) = tag_roh[ab..].find(&muster) {
        let start = ab + rel;
        let davor_ok = start > 0 && tag_roh.as_bytes()[start - 1].is_ascii_whitespace();
        let nach = &tag_roh[start + muster.len()..];
        if davor_ok && let Some(quote) = nach.bytes().next().filter(|&b| b == b'"' || b == b'\'') {
            let inhalt = &nach[1..];
            if let Some(ende) = inhalt.find(quote as char) {
                return Some(&inhalt[..ende]);
            }
        }
        ab = start + muster.len();
    }
    None
}

fn normalisiere_office_text(roh: &str) -> String {
    let mut sauber = String::with_capacity(roh.len());
    for c in roh.chars() {
        if c == '\r' {
            continue;
        }
        if !c.is_control() || matches!(c, '\n' | '\t') {
            sauber.push(c);
        }
    }
    let mut zeilen = Vec::new();
    let mut leer_folge = 0usize;
    for zeile in sauber.lines() {
        let getrimmt = zeile.trim_end();
        if getrimmt.is_empty() {
            leer_folge += 1;
            if leer_folge <= 1 {
                zeilen.push("");
            }
        } else {
            leer_folge = 0;
            zeilen.push(getrimmt);
        }
    }
    zeilen.join("\n").trim().to_owned()
}

fn nummer_suffix(pfad: &str, praefix: &str, endung: &str) -> Option<u32> {
    let mitte = pfad.strip_prefix(praefix)?.strip_suffix(endung)?;
    if mitte.is_empty() || !mitte.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    mitte.parse::<u32>().ok()
}

fn docx_xml_text(xml: &str) -> String {
    let mut aus = String::new();
    let mut in_text = false;
    xml_durchlaufen(xml, |tok| match tok {
        XmlToken::Start { name, .. } => match name {
            "w:t" | "t" => in_text = true,
            "w:tab" => aus.push('\t'),
            "w:br" | "w:cr" => aus.push('\n'),
            _ => {}
        },
        XmlToken::Ende(name) => match name {
            "w:t" | "t" => in_text = false,
            "w:tc" => aus.push('\t'),
            "w:p" | "w:tr" => aus.push('\n'),
            _ => {}
        },
        XmlToken::Text(t) if in_text => aus.push_str(&t),
        XmlToken::Text(_) => {}
    });
    aus
}

fn xlsx_shared_strings_parsen(xml: &str) -> Vec<String> {
    let mut strings = Vec::new();
    let mut in_si = false;
    let mut in_t = false;
    let mut aktuell = String::new();
    xml_durchlaufen(xml, |tok| match tok {
        XmlToken::Start { name, .. } => match name {
            "si" => {
                in_si = true;
                aktuell.clear();
            }
            "t" if in_si => in_t = true,
            _ => {}
        },
        XmlToken::Ende(name) => match name {
            "t" => in_t = false,
            "si" if in_si => {
                in_si = false;
                in_t = false;
                strings.push(std::mem::take(&mut aktuell));
            }
            _ => {}
        },
        XmlToken::Text(t) if in_si && in_t => aktuell.push_str(&t),
        XmlToken::Text(_) => {}
    });
    strings
}

/// Budget fuer das gesamte Dokument. Eine winzige Referenz kann auf einen
/// sehr grossen Shared String zeigen, deshalb vor jeder Kopie abbuchen.
fn xlsx_sheet_text(xml: &str, shared: &[String], rest: &mut usize) -> Result<String, String> {
    let mut aus = String::new();
    let mut zeile = String::new();
    let mut tabs = 0usize;
    let mut zu_lang = false;
    let mut in_c = false;
    let mut in_v = false;
    let mut in_is = false;
    let mut in_t = false;
    let mut zell_typ = String::new();
    let mut zell_wert = String::new();

    xml_durchlaufen(xml, |tok| {
        if zu_lang {
            return;
        }
        match tok {
            XmlToken::Start { name, roh } => match name {
                "row" => {
                    zeile.clear();
                    tabs = 0;
                }
                "c" => {
                    in_c = true;
                    in_v = false;
                    in_is = false;
                    in_t = false;
                    zell_typ = xml_attr(roh, "t").unwrap_or("").to_owned();
                    zell_wert.clear();
                }
                "v" if in_c => in_v = true,
                "is" if in_c => in_is = true,
                "t" if in_c && in_is => in_t = true,
                _ => {}
            },
            XmlToken::Ende(name) => match name {
                "v" => in_v = false,
                "t" => in_t = false,
                "is" => {
                    in_is = false;
                    in_t = false;
                }
                "c" if in_c => {
                    in_c = false;
                    let wert = match zell_typ.as_str() {
                        "s" => zell_wert
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|idx| shared.get(idx))
                            .map(String::as_str)
                            .unwrap_or_default(),
                        "b" => match zell_wert.trim() {
                            "1" => "TRUE",
                            "0" => "FALSE",
                            anderes => anderes,
                        },
                        _ => zell_wert.trim(),
                    };
                    if !wert.is_empty() {
                        let zeichen = wert.chars().take(*rest + 1).count();
                        let kosten =
                            tabs + zeichen + usize::from(zeile.is_empty() && !aus.is_empty());
                        let Some(neu) = rest.checked_sub(kosten) else {
                            zu_lang = true;
                            return;
                        };
                        *rest = neu;
                        zeile.extend(std::iter::repeat_n('\t', tabs));
                        zeile.push_str(wert);
                        tabs = 0;
                    }
                    tabs += 1;
                    zell_wert.clear();
                }
                "row" => {
                    if !zeile.is_empty() {
                        if !aus.is_empty() {
                            aus.push('\n');
                        }
                        aus.push_str(&zeile);
                    }
                    tabs = 0;
                    zeile.clear();
                }
                _ => {}
            },
            XmlToken::Text(t) if in_c && (in_v || (in_is && in_t)) => zell_wert.push_str(&t),
            XmlToken::Text(_) => {}
        }
    });
    if zu_lang {
        return Err(xlsx_limit_fehler());
    }
    Ok(aus)
}

fn xlsx_limit_fehler() -> String {
    format!("Der XLSX-Text ist zu lang. Erlaubt sind höchstens {MAX_GESAMT_ZEICHEN} Zeichen.")
}

fn pptx_slide_text(xml: &str) -> String {
    let mut aus = String::new();
    let mut in_text = false;
    xml_durchlaufen(xml, |tok| match tok {
        XmlToken::Start { name, .. } => match name {
            "a:t" => in_text = true,
            "a:br" => aus.push('\n'),
            _ => {}
        },
        XmlToken::Ende(name) => match name {
            "a:t" => in_text = false,
            "a:p" => aus.push('\n'),
            _ => {}
        },
        XmlToken::Text(t) if in_text => aus.push_str(&t),
        XmlToken::Text(_) => {}
    });
    aus
}

fn ods_content_text(xml: &str) -> String {
    let mut aus = String::new();
    let mut zeile: Vec<String> = Vec::new();
    let mut zelle = String::new();
    let mut in_zelle = false;
    let mut text_tiefe: usize = 0;

    xml_durchlaufen(xml, |tok| match tok {
        XmlToken::Start { name, roh } => match name {
            "table:table" => {
                if let Some(tname) = xml_attr(roh, "table:name").filter(|n| !n.trim().is_empty()) {
                    if !aus.is_empty() && !aus.ends_with('\n') {
                        aus.push('\n');
                    }
                    aus.push_str(&format!(
                        "[Tabelle: {}]\n",
                        xml_entitaeten_dekodieren(tname)
                    ));
                }
            }
            "table:table-row" => zeile.clear(),
            "table:table-cell" => {
                in_zelle = true;
                zelle.clear();
            }
            "text:p" | "text:h" | "text:span" => {
                if in_zelle && !zelle.is_empty() && matches!(name, "text:p" | "text:h") {
                    zelle.push('\n');
                }
                text_tiefe = text_tiefe.saturating_add(1);
            }
            "text:s" if text_tiefe > 0 => {
                let anzahl = xml_attr(roh, "text:c")
                    .and_then(|c| c.parse::<usize>().ok())
                    .unwrap_or(1)
                    .min(64);
                let ziel = if in_zelle { &mut zelle } else { &mut aus };
                for _ in 0..anzahl {
                    ziel.push(' ');
                }
            }
            "text:tab" if text_tiefe > 0 => {
                let ziel = if in_zelle { &mut zelle } else { &mut aus };
                ziel.push('\t');
            }
            "text:line-break" if text_tiefe > 0 => {
                let ziel = if in_zelle { &mut zelle } else { &mut aus };
                ziel.push('\n');
            }
            _ => {}
        },
        XmlToken::Ende(name) => match name {
            "text:p" | "text:h" | "text:span" => {
                text_tiefe = text_tiefe.saturating_sub(1);
                if !in_zelle && matches!(name, "text:p" | "text:h") {
                    aus.push('\n');
                }
            }
            "table:table-cell" if in_zelle => {
                in_zelle = false;
                zeile.push(zelle.trim().to_owned());
                zelle.clear();
            }
            "table:table-row" => {
                while zeile.last().is_some_and(|z| z.is_empty()) {
                    zeile.pop();
                }
                if !zeile.is_empty() {
                    aus.push_str(&zeile.join("\t"));
                    aus.push('\n');
                }
                zeile.clear();
            }
            _ => {}
        },
        XmlToken::Text(t) if text_tiefe > 0 => {
            if in_zelle {
                zelle.push_str(&t);
            } else {
                aus.push_str(&t);
            }
        }
        XmlToken::Text(_) => {}
    });
    aus
}

/// Extrahiert Text sicher aus `.docx`, `.xlsx`, `.pptx` oder `.ods` mit strengen
/// Zip-Bomb-Grenzen und ohne XXE-/Entity-Aufloesung.
fn office_text(format: OfficeFormat, zip_pfad: &Path, bytes: &[u8]) -> Result<String, String> {
    let eintraege = zip_verzeichnis_pruefen(bytes)?;
    let mut rest_gesamt = OFFICE_MAX_ENTPACKT_GESAMT;
    let finde = |ziel: &str| eintraege.iter().find(|e| e.name == ziel);

    let roh = match format {
        OfficeFormat::Docx => {
            let doc = finde("word/document.xml")
                .ok_or_else(|| "Keine gültige DOCX-Datei (word/document.xml fehlt).".to_owned())?;
            let mut teile = Vec::new();
            let mut kopf_fuss: Vec<&ZipEintrag> = eintraege
                .iter()
                .filter(|e| {
                    nummer_suffix(&e.name, "word/header", ".xml").is_some()
                        || nummer_suffix(&e.name, "word/footer", ".xml").is_some()
                })
                .take(OFFICE_MAX_XML_DATEIEN.saturating_sub(1))
                .collect();
            kopf_fuss.sort_by(|a, b| a.name.cmp(&b.name));

            let haupt_xml = zip_eintrag_entpacken(zip_pfad, bytes, doc, &mut rest_gesamt)?;
            teile.push(docx_xml_text(&haupt_xml));
            for extra in kopf_fuss {
                let xml = zip_eintrag_entpacken(zip_pfad, bytes, extra, &mut rest_gesamt)?;
                let text = docx_xml_text(&xml);
                if !text.trim().is_empty() {
                    teile.push(text);
                }
            }
            teile.join("\n\n")
        }
        OfficeFormat::Xlsx => {
            let shared = match finde("xl/sharedStrings.xml") {
                Some(e) => {
                    let xml = zip_eintrag_entpacken(zip_pfad, bytes, e, &mut rest_gesamt)?;
                    xlsx_shared_strings_parsen(&xml)
                }
                None => Vec::new(),
            };
            let mut blaetter: Vec<(u32, &ZipEintrag)> = eintraege
                .iter()
                .filter_map(|e| {
                    nummer_suffix(&e.name, "xl/worksheets/sheet", ".xml").map(|nr| (nr, e))
                })
                .collect();
            blaetter.sort_by_key(|(nr, _)| *nr);
            blaetter.truncate(OFFICE_MAX_XML_DATEIEN);
            if blaetter.is_empty() {
                return Err("Keine gültige XLSX-Datei (keine Arbeitsblätter gefunden).".to_owned());
            }
            let mehrere = blaetter.len() > 1;
            let mut rest = MAX_GESAMT_ZEICHEN;
            let mut teile = Vec::new();
            for (nr, blatt) in blaetter {
                let xml = zip_eintrag_entpacken(zip_pfad, bytes, blatt, &mut rest_gesamt)?;
                let text = xlsx_sheet_text(&xml, &shared, &mut rest)?;
                if !text.trim().is_empty() {
                    if mehrere {
                        let kopf = format!("[Blatt {nr}]\n");
                        let kosten = kopf.len() + if teile.is_empty() { 0 } else { 2 };
                        rest = rest.checked_sub(kosten).ok_or_else(xlsx_limit_fehler)?;
                        teile.push(format!("{kopf}{}", text.trim_end()));
                    } else {
                        teile.push(text);
                    }
                }
            }
            teile.join("\n\n")
        }
        OfficeFormat::Pptx => {
            let mut folien: Vec<(u32, &ZipEintrag)> = eintraege
                .iter()
                .filter_map(|e| {
                    nummer_suffix(&e.name, "ppt/slides/slide", ".xml").map(|nr| (nr, e))
                })
                .collect();
            folien.sort_by_key(|(nr, _)| *nr);
            folien.truncate(OFFICE_MAX_XML_DATEIEN);
            if folien.is_empty() {
                return Err("Keine gültige PPTX-Datei (keine Folien gefunden).".to_owned());
            }
            let mut teile = Vec::new();
            for (nr, folie) in folien {
                let xml = zip_eintrag_entpacken(zip_pfad, bytes, folie, &mut rest_gesamt)?;
                let text = pptx_slide_text(&xml);
                if !text.trim().is_empty() {
                    teile.push(format!("[Folie {nr}]\n{}", text.trim_end()));
                }
            }
            teile.join("\n\n")
        }
        OfficeFormat::Ods => {
            let content = finde("content.xml")
                .ok_or_else(|| "Keine gültige ODS-Datei (content.xml fehlt).".to_owned())?;
            let xml = zip_eintrag_entpacken(zip_pfad, bytes, content, &mut rest_gesamt)?;
            ods_content_text(&xml)
        }
    };

    Ok(normalisiere_office_text(&roh))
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
        datei_neu_schreiben(&orig, &bereinigt).map_err(intern)?;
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
            let _ = fs::remove_file(&orig);
            return Err(intern(()));
        }
        return Ok(json!({
            "id": kennung,
            "kind": "image",
            "name": meta.name,
            "size": meta.size,
            "mime": meta.mime,
            "preview_url": format!("/api/attachments/{kennung}/file"),
        }));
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
            if (pdf_vision_angefordert || pdf_text_zu_wenig(&text))
                && let Ok(seiten) = pdf_seiten_rendern(&orig, PDF_VISION_MAX_SEITEN)
            {
                let jetzt = jetzt_ms();
                for (idx, png_bytes) in seiten.into_iter().enumerate() {
                    let Ok(seite_id) = zufalls_hex(16) else {
                        seiten_bilder_aufraeumen(&dir, &rendered_page_ids);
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
                        seiten_bilder_aufraeumen(&dir, &rendered_page_ids);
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
        size: bytes.len(),
        chars: zeichen,
        text,
        created_ms: jetzt_ms(),
        rendered_pages: rendered_page_ids.clone(),
    };
    let json = serde_json::to_vec(&meta).map_err(|_| intern(()))?;
    if datei_neu_schreiben(&dir.join(format!("{kennung}.json")), &json).is_err() {
        let _ = fs::remove_file(&orig);
        seiten_bilder_aufraeumen(&dir, &rendered_page_ids);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trennen_ist_umkehrung_von_block() {
        let voll =
            format!("Frage\n\n{KOPF_MARKE}[\"a.txt\",\"b \\\"x\\\".md\"] ---\nText\n{ENDE_MARKE}");
        let (text, namen) = trennen(&voll);
        assert_eq!(text, "Frage");
        assert_eq!(namen, vec!["a.txt".to_owned(), "b \"x\".md".to_owned()]);
        assert_eq!(trennen("nur Text").0, "nur Text");
    }

    #[test]
    fn kaputte_und_eingebettete_anhangsmarken_legen_keinen_inhalt_offen() {
        for rest in [
            "[] ---\nprivat".to_owned(),
            format!("kaputt ---\nprivat\n{ENDE_MARKE}"),
            format!("[] ---\nprivat\n\n{KOPF_MARKE}[] ---\nText\n{ENDE_MARKE}"),
        ] {
            assert_eq!(
                trennen(&format!("Frage\n\n{KOPF_MARKE}{rest}")),
                ("Frage", vec![])
            );
        }
    }

    #[test]
    fn namen_werden_bereinigt() {
        assert_eq!(name_bereinigen("../../etc/pass\nwd.txt"), "passwd.txt");
        assert_eq!(name_bereinigen("  "), "Anhang");
        assert_eq!(prozent_dekodieren("a%20b%C3%A4"), Some("a bä".to_owned()));
        assert_eq!(prozent_dekodieren("%zz"), None);
    }

    #[test]
    fn arten_werden_erkannt() {
        assert!(matches!(art_bestimmen("a.txt", b"hi"), Ok(Art::Text)));
        assert!(matches!(art_bestimmen("a.bin", b"%PDF-1.4"), Ok(Art::Pdf)));
        assert!(matches!(
            art_bestimmen("a.txt", b"\x89PNG\r\n"),
            Ok(Art::Bild)
        ));
        assert!(art_bestimmen("a.exe", b"MZ").is_err());
        assert!(art_bestimmen("a.pdf", b"kein pdf").is_err());
    }

    #[test]
    fn vorbereiten_trennt_bilder_vom_textblock_und_prueft_vision() {
        let dir = tempfile::tempdir().unwrap();
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&(13u32).to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 0, 0, 0, 0]);
        png.extend_from_slice(&(0u32).to_be_bytes());
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&[0, 0, 0, 0]);

        let bild_res = speichern(dir.path(), "bild.png", &png).unwrap();
        let text_res = speichern(dir.path(), "notiz.txt", b"Hallo Text").unwrap();
        let bild_id = bild_res["id"].as_str().unwrap().to_owned();
        let text_id = text_res["id"].as_str().unwrap().to_owned();

        // Rueckwaertskompatible Meta ohne `kind` wird wie Text gelesen.
        let alt_id = "0123456789abcdef0123456789abcdef";
        fs::write(
            ordner(dir.path()).join(format!("{alt_id}.json")),
            r#"{"name":"alt.txt","size":3,"chars":3,"text":"alt","created_ms":1}"#,
        )
        .unwrap();
        let alt_vorb = vorbereiten(
            dir.path(),
            "Frage",
            &[alt_id.to_owned()],
            Backend::Claude,
            "subscription",
            false,
            false,
        )
        .unwrap();
        assert!(alt_vorb.bilder.is_empty());
        assert!(
            alt_vorb
                .prompt
                .contains("[Anhang 1: alt.txt]\nalt\n[Ende Anhang 1]")
        );

        // Ohne Vision-Unterstuetzung wird ein Bildanhang abgelehnt.
        let err = vorbereiten(
            dir.path(),
            "Frage",
            std::slice::from_ref(&bild_id),
            Backend::Claude,
            "subscription",
            false,
            false,
        )
        .err()
        .unwrap();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert_eq!(err.1, MELDUNG_MODELL_OHNE_VISION);

        // Mit Vision + Text: Bild wird nicht als [Anhang ...]-Text geklebt, Name bleibt in Metadaten.
        let vorb = vorbereiten(
            dir.path(),
            "Frage",
            &[text_id, bild_id.clone()],
            Backend::Claude,
            "subscription",
            false,
            true,
        )
        .unwrap();
        assert_eq!(vorb.bilder.len(), 1);
        assert_eq!(vorb.bilder[0].id, bild_id);
        assert!(!vorb.prompt.contains("[Anhang 2:"));
        assert!(
            vorb.prompt
                .contains("[Anhang 1: notiz.txt]\nHallo Text\n[Ende Anhang 1]")
        );
        let (aufgabe, namen) = trennen(&vorb.prompt);
        assert_eq!(aufgabe, "Frage");
        assert_eq!(namen, vec!["notiz.txt".to_owned(), "bild.png".to_owned()]);
    }

    struct TestZipEintrag<'a> {
        name: &'a str,
        daten: &'a [u8],
        methode: u16,
        flags: u16,
        entpackt_override: Option<u32>,
        komprimiert_override: Option<u32>,
        crc_override: Option<u32>,
        unix_mode: u32,
    }

    impl<'a> TestZipEintrag<'a> {
        fn stored(name: &'a str, daten: &'a [u8]) -> Self {
            Self {
                name,
                daten,
                methode: 0,
                flags: 0x0800,
                entpackt_override: None,
                komprimiert_override: None,
                crc_override: None,
                unix_mode: 0o100_644,
            }
        }
    }

    fn test_zip_bauen(eintraege: &[TestZipEintrag<'_>]) -> Vec<u8> {
        let mut aus = Vec::new();
        let mut zentral = Vec::new();
        for e in eintraege {
            let offset = aus.len() as u32;
            let crc = e.crc_override.unwrap_or_else(|| crc32_ieee(e.daten));
            let komp = e.komprimiert_override.unwrap_or(e.daten.len() as u32);
            let entp = e.entpackt_override.unwrap_or(e.daten.len() as u32);
            let name_b = e.name.as_bytes();
            let name_len = name_b.len() as u16;

            aus.extend_from_slice(&0x0403_4B50_u32.to_le_bytes());
            aus.extend_from_slice(&20_u16.to_le_bytes());
            aus.extend_from_slice(&e.flags.to_le_bytes());
            aus.extend_from_slice(&e.methode.to_le_bytes());
            aus.extend_from_slice(&0_u16.to_le_bytes());
            aus.extend_from_slice(&0x0021_u16.to_le_bytes());
            aus.extend_from_slice(&crc.to_le_bytes());
            aus.extend_from_slice(&komp.to_le_bytes());
            aus.extend_from_slice(&entp.to_le_bytes());
            aus.extend_from_slice(&name_len.to_le_bytes());
            aus.extend_from_slice(&0_u16.to_le_bytes());
            aus.extend_from_slice(name_b);
            aus.extend_from_slice(e.daten);

            zentral.extend_from_slice(&0x0201_4B50_u32.to_le_bytes());
            zentral.extend_from_slice(&0x031E_u16.to_le_bytes());
            zentral.extend_from_slice(&20_u16.to_le_bytes());
            zentral.extend_from_slice(&e.flags.to_le_bytes());
            zentral.extend_from_slice(&e.methode.to_le_bytes());
            zentral.extend_from_slice(&0_u16.to_le_bytes());
            zentral.extend_from_slice(&0x0021_u16.to_le_bytes());
            zentral.extend_from_slice(&crc.to_le_bytes());
            zentral.extend_from_slice(&komp.to_le_bytes());
            zentral.extend_from_slice(&entp.to_le_bytes());
            zentral.extend_from_slice(&name_len.to_le_bytes());
            zentral.extend_from_slice(&0_u16.to_le_bytes());
            zentral.extend_from_slice(&0_u16.to_le_bytes());
            zentral.extend_from_slice(&0_u16.to_le_bytes());
            zentral.extend_from_slice(&0_u16.to_le_bytes());
            zentral.extend_from_slice(&(e.unix_mode << 16).to_le_bytes());
            zentral.extend_from_slice(&offset.to_le_bytes());
            zentral.extend_from_slice(name_b);
        }
        let cd_offset = aus.len() as u32;
        let cd_size = zentral.len() as u32;
        let anzahl = eintraege.len() as u16;
        aus.extend_from_slice(&zentral);
        aus.extend_from_slice(&0x0605_4B50_u32.to_le_bytes());
        aus.extend_from_slice(&0_u16.to_le_bytes());
        aus.extend_from_slice(&0_u16.to_le_bytes());
        aus.extend_from_slice(&anzahl.to_le_bytes());
        aus.extend_from_slice(&anzahl.to_le_bytes());
        aus.extend_from_slice(&cd_size.to_le_bytes());
        aus.extend_from_slice(&cd_offset.to_le_bytes());
        aus.extend_from_slice(&0_u16.to_le_bytes());
        aus
    }

    fn minimal_pdf_seiten(seiten: &[&str]) -> Vec<u8> {
        let mut objekte: Vec<String> = Vec::new();
        let mut kids = Vec::new();
        // 1: Catalog, 2: Pages, 3: Font
        objekte.push("<< /Type /Catalog /Pages 2 0 R >>".to_owned());
        objekte.push(String::new());
        objekte.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());
        for text in seiten {
            let page_id = objekte.len() + 1;
            let content_id = page_id + 1;
            kids.push(format!("{page_id} 0 R"));
            objekte.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 120] /Contents {content_id} 0 R /Resources << /Font << /F1 3 0 R >> >> >>"
            ));
            let stream = if text.is_empty() {
                "0.2 0.4 0.8 rg 20 20 100 60 re f".to_owned()
            } else {
                format!("BT /F1 14 Tf 20 60 Td ({text}) Tj ET")
            };
            objekte.push(format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ));
        }
        objekte[1] = format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            seiten.len()
        );
        let mut pdf = String::from("%PDF-1.4\n");
        let mut stellen = Vec::new();
        for (i, objekt) in objekte.iter().enumerate() {
            stellen.push(pdf.len());
            pdf.push_str(&format!("{} 0 obj\n{objekt}\nendobj\n", i + 1));
        }
        let xref = pdf.len();
        pdf.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objekte.len() + 1
        ));
        for stelle in &stellen {
            pdf.push_str(&format!("{stelle:010} 00000 n \n"));
        }
        pdf.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objekte.len() + 1
        ));
        pdf.into_bytes()
    }

    #[test]
    fn xlsx_begrenzt_shared_strings_vor_dem_kopieren_ueber_alle_blaetter() {
        let zelle = r#"<c t="s"><v>0</v></c>"#;
        for n in [
            MAX_GESAMT_ZEICHEN - 1,
            MAX_GESAMT_ZEICHEN,
            MAX_GESAMT_ZEICHEN + 1,
        ] {
            let mut rest = MAX_GESAMT_ZEICHEN;
            let text = xlsx_sheet_text(&format!("<row>{zelle}</row>"), &["ä".repeat(n)], &mut rest);
            assert_eq!(text.is_ok(), n <= MAX_GESAMT_ZEICHEN);
            if let Ok(text) = text {
                assert_eq!(text.chars().count(), n);
            }
        }
        let mut rest = 6;
        assert_eq!(
            xlsx_sheet_text(
                "<row><c/><c><v>12</v></c></row><row><c><v>34</v></c></row>",
                &[],
                &mut rest
            )
            .unwrap(),
            "\t12\n34"
        );
        assert_eq!(rest, 0);
        let dir = tempfile::tempdir().unwrap();
        let ss = format!("<sst><si><t>{}</t></si></sst>", "x".repeat(32_000));
        for (anzahl, zweites_blatt) in [(7, 0), (4, 3)] {
            let blatt = |n| format!("<row>{}</row>", zelle.repeat(n));
            let xlsx = test_zip_bauen(&[
                TestZipEintrag::stored("xl/sharedStrings.xml", ss.as_bytes()),
                TestZipEintrag::stored("xl/worksheets/sheet1.xml", blatt(anzahl).as_bytes()),
                TestZipEintrag::stored("xl/worksheets/sheet2.xml", blatt(zweites_blatt).as_bytes()),
            ]);
            assert!(
                speichern(dir.path(), "gross.xlsx", &xlsx)
                    .unwrap_err()
                    .1
                    .contains("XLSX-Text")
            );
        }
    }

    #[test]
    fn office_formate_docx_xlsx_pptx_ods_werden_sicher_extrahiert() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Minimal-DOCX
        let docx_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Vertrag &amp; Anlage</w:t></w:r></w:p>
    <w:p><w:r><w:t>Änderung</w:t><w:tab/><w:t>2026</w:t></w:r></w:p>
  </w:body>
</w:document>"#
            .as_bytes();
        let docx = test_zip_bauen(&[TestZipEintrag::stored("word/document.xml", docx_xml)]);
        let res = speichern(dir.path(), "angebot.docx", &docx).unwrap();
        assert_eq!(res["kind"], "text");
        assert!(
            res["preview"]
                .as_str()
                .unwrap()
                .contains("Vertrag & Anlage")
        );
        assert!(res["preview"].as_str().unwrap().contains("Änderung\t2026"));

        // 2. Minimal-XLSX (SharedStrings + InlineStr + Zahlen)
        let ss_xml = br#"<sst><si><t>Artikel</t></si><si><t>Preis</t></si></sst>"#;
        let sheet1_xml = br#"<worksheet><sheetData>
            <row><c t="s"><v>0</v></c><c t="s"><v>1</v></c></row>
            <row><c t="inlineStr"><is><t>Server</t></is></c><c><v>1299</v></c></row>
        </sheetData></worksheet>"#;
        let xlsx = test_zip_bauen(&[
            TestZipEintrag::stored("xl/sharedStrings.xml", ss_xml),
            TestZipEintrag::stored("xl/worksheets/sheet1.xml", sheet1_xml),
        ]);
        let res = speichern(dir.path(), "kalkulation.xlsx", &xlsx).unwrap();
        assert_eq!(res["kind"], "text");
        let v = res["preview"].as_str().unwrap();
        assert!(v.contains("Artikel\tPreis"), "{v}");
        assert!(v.contains("Server\t1299"), "{v}");

        // 3. Minimal-PPTX
        let slide1 = r#"<p:sld><p:cSld><p:spTree><p:sp><p:txBody>
            <a:p><a:r><a:t>Architektur-Überblick</a:t></a:r></a:p>
        </p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
            .as_bytes();
        let pptx = test_zip_bauen(&[TestZipEintrag::stored("ppt/slides/slide1.xml", slide1)]);
        let res = speichern(dir.path(), "slides.pptx", &pptx).unwrap();
        assert_eq!(res["kind"], "text");
        let v = res["preview"].as_str().unwrap();
        assert!(v.contains("[Folie 1]"), "{v}");
        assert!(v.contains("Architektur-Überblick"), "{v}");

        // 4. Minimal-ODS (inkl. extremem text:c Space-Bomb-Schutz)
        let ods_xml = br#"<office:document-content>
          <office:body><office:spreadsheet>
            <table:table table:name="Budget">
              <table:table-row>
                <table:table-cell><text:p>Monat<text:s text:c="9999999"/>Mai</text:p></table:table-cell>
                <table:table-cell><text:p>420 EUR</text:p></table:table-cell>
              </table:table-row>
            </table:table>
          </office:spreadsheet></office:body>
        </office:document-content>"#;
        let ods = test_zip_bauen(&[TestZipEintrag::stored("content.xml", ods_xml)]);
        let res = speichern(dir.path(), "budget.ods", &ods).unwrap();
        assert_eq!(res["kind"], "text");
        let v = res["preview"].as_str().unwrap();
        assert!(v.contains("[Tabelle: Budget]"), "{v}");
        assert!(v.contains("420 EUR"), "{v}");
        assert!(res["chars"].as_u64().unwrap() < 200);
    }

    #[test]
    fn office_deflate_entpacken_ueber_unzip_falls_vorhanden() {
        if programm_suchen("unzip").is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let xml = b"<w:document><w:body><w:p><w:r><w:t>Deflate OK</w:t></w:r></w:p></w:body></w:document>";
        // RFC 1951 gueltiger Raw-Deflate-Block (BFINAL=1, BTYPE=00 stored block) fuer Methode 8.
        let len = xml.len() as u16;
        let nlen = !len;
        let mut deflate_stream = Vec::with_capacity(5 + xml.len());
        deflate_stream.push(0x01);
        deflate_stream.extend_from_slice(&len.to_le_bytes());
        deflate_stream.extend_from_slice(&nlen.to_le_bytes());
        deflate_stream.extend_from_slice(xml);

        let eintrag = TestZipEintrag {
            name: "word/document.xml",
            daten: &deflate_stream,
            methode: 8,
            flags: 0x0800,
            entpackt_override: Some(xml.len() as u32),
            komprimiert_override: Some(deflate_stream.len() as u32),
            crc_override: Some(crc32_ieee(xml)),
            unix_mode: 0o100_644,
        };
        let docx = test_zip_bauen(&[eintrag]);
        let res = speichern(dir.path(), "komprimiert.docx", &docx).unwrap();
        assert!(res["preview"].as_str().unwrap().contains("Deflate OK"));
    }

    #[test]
    fn office_lehnt_zip_bombe_traversal_symlink_und_kaputtes_zip_ab() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Keine ZIP-Signatur -> 415
        let err = speichern(dir.path(), "kaputt.docx", b"kein zip").unwrap_err();
        assert_eq!(err.0, StatusCode::UNSUPPORTED_MEDIA_TYPE);

        // 2. Abgeschnittenes ZIP mit PK-Signatur -> 400
        let err = speichern(dir.path(), "abgeschnitten.docx", b"PK\x03\x04kaputt").unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);

        // 3. Zip-Bomb: deklarierte entpackte Groesse > 8 MiB
        let bomb_entry = TestZipEintrag {
            name: "word/document.xml",
            daten: b"x",
            methode: 8,
            flags: 0x0800,
            entpackt_override: Some(9 * 1024 * 1024),
            komprimiert_override: Some(1),
            crc_override: Some(0),
            unix_mode: 0o100_644,
        };
        let bomb = test_zip_bauen(&[bomb_entry]);
        let err = speichern(dir.path(), "bombe.docx", &bomb).unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(
            err.1.contains("ZIP-Bombe") || err.1.contains("Limit"),
            "{}",
            err.1
        );

        // 4. Zip-Bomb: unzulaessiges Kompressionsverhaeltnis (> 100x bei > 64 KiB)
        let ratio_entry = TestZipEintrag {
            name: "word/document.xml",
            daten: &[b'A'; 100],
            methode: 8,
            flags: 0x0800,
            entpackt_override: Some(200_000),
            komprimiert_override: Some(100),
            crc_override: Some(0),
            unix_mode: 0o100_644,
        };
        let ratio_bomb = test_zip_bauen(&[ratio_entry]);
        let err = speichern(dir.path(), "ratio.docx", &ratio_bomb).unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(err.1.contains("Kompressionsverhältnis"), "{}", err.1);

        // 5. Zu viele Eintraege (> 512)
        let namen: Vec<String> = (0..513).map(|i| format!("f{i}.xml")).collect();
        let viele: Vec<TestZipEintrag<'_>> = namen
            .iter()
            .map(|n| TestZipEintrag::stored(n, b"a"))
            .collect();
        let zu_viele = test_zip_bauen(&viele);
        let err = speichern(dir.path(), "viele.docx", &zu_viele).unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(err.1.contains("zu viele Einträge"), "{}", err.1);

        // 6. Path-Traversal im ZIP-Eintrag
        let trav = test_zip_bauen(&[TestZipEintrag::stored("../etc/passwd", b"x")]);
        let err = speichern(dir.path(), "trav.docx", &trav).unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(err.1.contains("Unzulässiger Pfad"), "{}", err.1);

        // 7. Symlink im ZIP-Eintrag
        let sym = TestZipEintrag {
            unix_mode: 0o120_777,
            ..TestZipEintrag::stored("word/document.xml", b"/etc/passwd")
        };
        let sym_zip = test_zip_bauen(&[sym]);
        let err = speichern(dir.path(), "sym.docx", &sym_zip).unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(err.1.contains("Symlinks"), "{}", err.1);

        // 8. Verschluesseltes ZIP
        let enc = TestZipEintrag {
            flags: 0x0001,
            ..TestZipEintrag::stored("word/document.xml", b"x")
        };
        let enc_zip = test_zip_bauen(&[enc]);
        let err = speichern(dir.path(), "enc.docx", &enc_zip).unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(err.1.contains("Verschlüsselte"), "{}", err.1);
    }

    #[test]
    fn office_xml_blockiert_xxe_und_billion_laughs_als_harmlosen_text() {
        let dir = tempfile::tempdir().unwrap();
        let xxe_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE foo [
  <!ENTITY xxe SYSTEM "file:///etc/passwd">
  <!ENTITY lol "LOLOLOLOLOLOLOLOLOLOL">
  <!ENTITY lol2 "&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;">
]>
<w:document>
  <w:body>
    <w:p><w:r><w:t>Sicher &xxe; &lol2; &amp; &lt;ok&gt;</w:t></w:r></w:p>
  </w:body>
</w:document>"#;
        let docx = test_zip_bauen(&[TestZipEintrag::stored("word/document.xml", xxe_xml)]);
        let res = speichern(dir.path(), "xxe.docx", &docx).unwrap();
        let preview = res["preview"].as_str().unwrap();
        assert!(preview.contains("Sicher &xxe; &lol2; & <ok>"), "{preview}");
        assert!(!preview.contains("root:"), "{preview}");
        assert!(!preview.contains("LOLOLOL"), "{preview}");
    }

    #[test]
    fn pdf_vision_fail_open_ohne_pdftoppm_und_rendert_bis_max_3_seiten() {
        let dir = tempfile::tempdir().unwrap();
        let scan_pdf = minimal_pdf_seiten(&[""]);
        let pdf_pfad = dir.path().join("scan.pdf");
        fs::write(&pdf_pfad, &scan_pdf).unwrap();

        // Fail-open wenn pdftoppm fehlt: kein Fehler, leere Liste.
        let ohne = pdf_seiten_rendern_mit(None, &pdf_pfad, 3).unwrap();
        assert!(ohne.is_empty());

        if programm_suchen("pdftotext").is_none() || programm_suchen("pdftoppm").is_none() {
            return;
        }

        // Scan-PDF ohne extrahierbaren Text wird automatisch ueber pdftoppm als Vision-Bild vorbereitet.
        let res = speichern(dir.path(), "scan.pdf", &scan_pdf).unwrap();
        assert_eq!(res["kind"], "pdf_vision");
        let seiten = res["rendered_pages"].as_array().unwrap();
        assert_eq!(seiten.len(), 1);
        let seite_id = seiten[0]["id"].as_str().unwrap().to_owned();
        let pdf_id = res["id"].as_str().unwrap().to_owned();

        // Gerenderte Seite ist ein gueltiges bereinigtes PNG.
        let (mime, png_bytes) = bild_datei_lesen(dir.path(), &seite_id).unwrap();
        assert_eq!(mime, "image/png");
        assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        // Ohne Vision-Modell wird reines Scan-PDF abgelehnt, mit Vision-Modell als Bild durchgereicht.
        let err = vorbereiten(
            dir.path(),
            "Was steht im Scan?",
            std::slice::from_ref(&pdf_id),
            Backend::Claude,
            "subscription",
            false,
            false,
        )
        .err()
        .unwrap();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert_eq!(err.1, MELDUNG_MODELL_OHNE_VISION);

        let vorb = vorbereiten(
            dir.path(),
            "",
            std::slice::from_ref(&pdf_id),
            Backend::Claude,
            "subscription",
            false,
            true,
        )
        .unwrap();
        assert_eq!(vorb.bilder.len(), 1);
        assert_eq!(vorb.bilder[0].id, seite_id);
        assert!(vorb.prompt.contains("Beschreibe die angehängten Inhalte."));
        assert_eq!(trennen(&vorb.prompt).0, "");

        // Verbrauchen raeumt PDF UND gerenderte Seiten-PNGs vollstaendig auf.
        verbrauchen(dir.path(), std::slice::from_ref(&pdf_id));
        assert!(!ordner(dir.path()).join(format!("{pdf_id}.orig")).exists());
        assert!(!ordner(dir.path()).join(format!("{seite_id}.orig")).exists());
        assert!(!ordner(dir.path()).join(format!("{seite_id}.json")).exists());

        // Mehrseitiges PDF (5 Seiten) mit optionaler Vision-Anforderung: maximal 3 Seiten gerendert!
        let fuenf_seiten = minimal_pdf_seiten(&[
            "Seite eins langer Text fuer normalen PDF Test",
            "Seite zwei",
            "Seite drei",
            "Seite vier",
            "Seite fuenf",
        ]);
        let res5 = speichern_mit_optionen(dir.path(), "bericht.pdf", &fuenf_seiten, true).unwrap();
        assert_eq!(res5["kind"], "text");
        assert_eq!(res5["rendered_pages"].as_array().unwrap().len(), 3);
    }
}
