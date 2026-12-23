//! Bilder aus MCP-Werkzeugergebnissen: Pruefung, Ablage und Lesen.
//!
//! Der Gateway (claude, codex) reicht ein Bild nur weiter, wenn es hier besteht:
//! Typ `image/png`, `image/jpeg` oder `image/webp` (der Inhalt muss dazu passen),
//! hoechstens [`BILD_MAX_BYTES`] roh, hoechstens [`BILDER_MAX_JE_LAUF`] je Lauf. Ein
//! durchgereichtes Bild liegt je Lauf unter `<Datenordner>/bilder/<run_id>/<n>.<ext>`
//! (Ordner 0700, Datei 0600); das Ledger traegt nur den Verweis (`BildVerweis`).

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use kalnor_protocol::{BildVerweis, RunId};
use sha2::{Digest, Sha256};

/// Groesste erlaubte Bilddatei (roh, nach dem Dekodieren): 5 MiB.
pub const BILD_MAX_BYTES: usize = 5 * 1024 * 1024;
/// Hoechstzahl durchgereichter Bilder je Lauf.
pub const BILDER_MAX_JE_LAUF: u32 = 20;
/// Unterordner des Datenordners.
pub const ORDNER: &str = "bilder";

/// Ein angenommenes Bild, noch nicht abgelegt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bild {
    /// Nummer im Lauf (ab 1).
    pub nr: u32,
    /// Geprüfter MIME-Typ (`image/png`, `image/jpeg`, `image/webp` oder `image/gif`).
    pub mime: &'static str,
    /// Bereinigte Bildbytes.
    pub daten: Vec<u8>,
}

/// Ein abgelegtes Eingabebild eines Auftrags (`<daten>/bilder/<run_id>/input_<nr>.<ext>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EingabeBild {
    /// Laufende Bildnummer (ab 1).
    pub nr: usize,
    /// Geprüfter MIME-Typ des Eingabebilds.
    pub mime: &'static str,
    /// Dateiendung passend zum MIME-Typ.
    pub ext: &'static str,
    /// Absoluter Pfad zur abgelegten Bilddatei.
    pub pfad: PathBuf,
}

/// Erlaubter Medientyp (unveraendert zurueck) und Dateiendung.
#[must_use]
pub fn endung(mime: &str) -> Option<(&'static str, &'static str)> {
    match mime {
        "image/png" => Some(("image/png", "png")),
        "image/jpeg" => Some(("image/jpeg", "jpg")),
        "image/webp" => Some(("image/webp", "webp")),
        "image/gif" => Some(("image/gif", "gif")),
        _ => None,
    }
}

/// Medientyp nach den ersten Bytes (Magic); `None` fuer alles ausser PNG, JPEG, WebP, GIF.
#[must_use]
pub fn mime_aus_inhalt(daten: &[u8]) -> Option<&'static str> {
    if daten.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if daten.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if daten.len() >= 12 && &daten[..4] == b"RIFF" && &daten[8..12] == b"WEBP" {
        Some("image/webp")
    } else if daten.starts_with(b"GIF87a") || daten.starts_with(b"GIF89a") {
        Some("image/gif")
    } else {
        None
    }
}

/// Prueft und bereinigt eine hochgeladene Bilddatei (max. [`BILD_MAX_BYTES`]):
/// erlaubt nur PNG, JPEG, WebP und GIF; verwirft Metadaten (EXIF, XMP, IPTC,
/// PNG-Text/Zeit, JPEG-APP1..15/COM, GIF-Kommentare) und lehnt abgeschnittene
/// oder ungueltige Container ab.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn die Datei leer oder zu groß ist, ein nicht
/// unterstütztes Format vorliegt oder der Bildcontainer beschädigt ist.
pub fn bereinigen(bytes: &[u8]) -> Result<(Vec<u8>, &'static str, &'static str), String> {
    if bytes.is_empty() {
        return Err("Die Bilddatei ist leer.".to_owned());
    }
    if bytes.len() > BILD_MAX_BYTES {
        return Err("Das Bild ist größer als 5 MiB.".to_owned());
    }
    let Some(mime) = mime_aus_inhalt(bytes) else {
        return Err(
            "Bildformat nicht unterstützt. Erlaubt sind PNG, JPEG, WebP und GIF.".to_owned(),
        );
    };
    let bereinigt = match mime {
        "image/png" => bereinigen_png(bytes)?,
        "image/jpeg" => bereinigen_jpeg(bytes)?,
        "image/webp" => bereinigen_webp(bytes)?,
        "image/gif" => bereinigen_gif(bytes)?,
        _ => return Err("Bildformat nicht unterstützt.".to_owned()),
    };
    let (_, ext) = endung(mime).ok_or_else(|| "Bildformat nicht unterstützt.".to_owned())?;
    Ok((bereinigt, mime, ext))
}

fn bereinigen_png(bytes: &[u8]) -> Result<Vec<u8>, String> {
    const SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if !bytes.starts_with(SIG) {
        return Err("Ungültige PNG-Datei.".to_owned());
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(SIG);
    let mut pos = SIG.len();
    let mut chunk_idx = 0usize;
    let mut iend_gesehen = false;

    while pos < bytes.len() {
        if iend_gesehen {
            return Err("Ungültige PNG-Datei: Daten nach IEND.".to_owned());
        }
        let len_bytes: [u8; 4] = bytes
            .get(pos..pos + 4)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| "Abgeschnittene PNG-Datei.".to_owned())?;
        let data_len = u32::from_be_bytes(len_bytes) as usize;
        if data_len > i32::MAX as usize {
            return Err("Ungültige PNG-Chunk-Länge.".to_owned());
        }
        let typ: [u8; 4] = bytes
            .get(pos + 4..pos + 8)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| "Abgeschnittene PNG-Datei.".to_owned())?;
        if !typ.iter().all(u8::is_ascii_alphabetic) {
            return Err("Ungültiger PNG-Chunk-Typ.".to_owned());
        }
        let gesamt = 12usize
            .checked_add(data_len)
            .ok_or_else(|| "Ungültige PNG-Chunk-Länge.".to_owned())?;
        let ende = pos
            .checked_add(gesamt)
            .filter(|&e| e <= bytes.len())
            .ok_or_else(|| "Abgeschnittene PNG-Datei.".to_owned())?;

        if chunk_idx == 0 {
            if &typ != b"IHDR" || data_len != 13 {
                return Err("Ungültige PNG-Datei: IHDR fehlt.".to_owned());
            }
        } else if &typ == b"IHDR" {
            return Err("Ungültige PNG-Datei: doppeltes IHDR.".to_owned());
        }

        if &typ == b"IEND" {
            if data_len != 0 {
                return Err("Ungültige PNG-Datei: IEND nicht leer.".to_owned());
            }
            iend_gesehen = true;
        }

        let behalten = matches!(
            &typ,
            b"IHDR"
                | b"PLTE"
                | b"IDAT"
                | b"IEND"
                | b"tRNS"
                | b"gAMA"
                | b"cHRM"
                | b"sRGB"
                | b"pHYs"
                | b"bKGD"
                | b"sBIT"
        );
        if behalten {
            out.extend_from_slice(&bytes[pos..ende]);
        }
        pos = ende;
        chunk_idx += 1;
    }

    if !iend_gesehen {
        return Err("Abgeschnittene PNG-Datei: IEND fehlt.".to_owned());
    }
    Ok(out)
}

fn bereinigen_jpeg(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return Err("Ungültige JPEG-Datei.".to_owned());
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut pos = 2usize;
    let mut sof_gesehen = false;
    let mut sos_gesehen = false;

    while pos < bytes.len() {
        if bytes[pos] != 0xFF {
            return Err("Ungültige JPEG-Markerstruktur.".to_owned());
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        let marker = *bytes
            .get(pos)
            .ok_or_else(|| "Abgeschnittene JPEG-Datei.".to_owned())?;
        pos += 1;

        match marker {
            0x00 | 0xD8 => return Err("Ungültiger JPEG-Marker.".to_owned()),
            0xD9 => {
                if !sof_gesehen || !sos_gesehen {
                    return Err("Ungültige JPEG-Datei: Bilddaten fehlen.".to_owned());
                }
                out.extend_from_slice(&[0xFF, 0xD9]);
                return Ok(out);
            }
            0x01 | 0xD0..=0xD7 => {
                // Standalone-Marker ohne Laengenfeld ausserhalb des Scans nicht uebernehmen.
            }
            _ => {
                let len_bytes: [u8; 2] = bytes
                    .get(pos..pos + 2)
                    .and_then(|s| s.try_into().ok())
                    .ok_or_else(|| "Abgeschnittene JPEG-Datei.".to_owned())?;
                let seg_len = u16::from_be_bytes(len_bytes) as usize;
                if seg_len < 2 {
                    return Err("Ungültige JPEG-Segmentlänge.".to_owned());
                }
                let seg_ende = pos
                    .checked_add(seg_len)
                    .filter(|&e| e <= bytes.len())
                    .ok_or_else(|| "Abgeschnittene JPEG-Datei.".to_owned())?;

                if marker == 0xDA {
                    if !sof_gesehen {
                        return Err("Ungültige JPEG-Datei: SOS vor SOF.".to_owned());
                    }
                    sos_gesehen = true;
                    out.extend_from_slice(&[0xFF, 0xDA]);
                    out.extend_from_slice(&bytes[pos..seg_ende]);
                    pos = seg_ende;
                    let scan_start = pos;
                    loop {
                        if pos >= bytes.len() {
                            return Err("Abgeschnittene JPEG-Datei: Scan ohne EOI.".to_owned());
                        }
                        if bytes[pos] != 0xFF {
                            pos += 1;
                            continue;
                        }
                        let next = *bytes
                            .get(pos + 1)
                            .ok_or_else(|| "Abgeschnittene JPEG-Datei.".to_owned())?;
                        if next == 0x00 || (0xD0..=0xD7).contains(&next) {
                            pos += 2;
                        } else if next == 0xFF {
                            pos += 1;
                        } else {
                            break;
                        }
                    }
                    out.extend_from_slice(&bytes[scan_start..pos]);
                    continue;
                }

                let ist_sof = matches!(
                    marker,
                    0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
                );
                if ist_sof {
                    sof_gesehen = true;
                }
                let behalten =
                    matches!(marker, 0xE0 | 0xDB | 0xC4 | 0xDD | 0xC0..=0xCF) && marker != 0xC8;
                if behalten {
                    out.extend_from_slice(&[0xFF, marker]);
                    out.extend_from_slice(&bytes[pos..seg_ende]);
                }
                pos = seg_ende;
            }
        }
    }

    Err("Abgeschnittene JPEG-Datei: EOI fehlt.".to_owned())
}

fn bereinigen_webp(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err("Ungültige WebP-Datei.".to_owned());
    }
    let riff_size = u32::from_le_bytes(
        bytes[4..8]
            .try_into()
            .map_err(|_| "Ungültige WebP-Datei.".to_owned())?,
    ) as usize;
    if riff_size < 4 || 8usize.checked_add(riff_size) != Some(bytes.len()) {
        return Err("Ungültige WebP-Dateigröße.".to_owned());
    }
    let first_fourcc: [u8; 4] = bytes
        .get(12..16)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| "Abgeschnittene WebP-Datei.".to_owned())?;
    let first_size = u32::from_le_bytes(
        bytes
            .get(16..20)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| "Abgeschnittene WebP-Datei.".to_owned())?,
    ) as usize;
    let first_padded = first_size
        .checked_add(first_size & 1)
        .ok_or_else(|| "Ungültige WebP-Chunk-Größe.".to_owned())?;
    let first_ende = 20usize
        .checked_add(first_padded)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| "Abgeschnittene WebP-Datei.".to_owned())?;

    if &first_fourcc == b"VP8 " || &first_fourcc == b"VP8L" {
        if first_ende != bytes.len() {
            return Err("Ungültige WebP-Datei: unerwartete Chunks.".to_owned());
        }
        return Ok(bytes.to_vec());
    }

    if &first_fourcc != b"VP8X" || first_size != 10 {
        return Err("Ungültige WebP-Datei.".to_owned());
    }

    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..first_ende]);
    // EXIF- (0x08) und XMP-Bit (0x04) im VP8X-Flag-Byte loeschen.
    out[20] &= !(0x08 | 0x04);

    let mut pos = first_ende;
    while pos < bytes.len() {
        let fourcc: [u8; 4] = bytes
            .get(pos..pos + 4)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| "Abgeschnittene WebP-Datei.".to_owned())?;
        let chunk_size = u32::from_le_bytes(
            bytes
                .get(pos + 4..pos + 8)
                .and_then(|s| s.try_into().ok())
                .ok_or_else(|| "Abgeschnittene WebP-Datei.".to_owned())?,
        ) as usize;
        let padded = chunk_size
            .checked_add(chunk_size & 1)
            .ok_or_else(|| "Ungültige WebP-Chunk-Größe.".to_owned())?;
        let ende = pos
            .checked_add(8)
            .and_then(|p| p.checked_add(padded))
            .filter(|&e| e <= bytes.len())
            .ok_or_else(|| "Abgeschnittene WebP-Datei.".to_owned())?;
        if matches!(
            &fourcc,
            b"VP8 " | b"VP8L" | b"ALPH" | b"ANIM" | b"ANMF" | b"ICCP"
        ) {
            out.extend_from_slice(&bytes[pos..ende]);
        }
        pos = ende;
    }

    let neue_riff =
        u32::try_from(out.len().saturating_sub(8)).map_err(|_| "WebP-Datei zu groß.".to_owned())?;
    out[4..8].copy_from_slice(&neue_riff.to_le_bytes());
    Ok(out)
}

fn gif_subbloecke_ende(bytes: &[u8], mut pos: usize) -> Result<usize, String> {
    loop {
        let len = *bytes
            .get(pos)
            .ok_or_else(|| "Abgeschnittene GIF-Datei.".to_owned())? as usize;
        pos += 1;
        if len == 0 {
            return Ok(pos);
        }
        pos = pos
            .checked_add(len)
            .filter(|&e| e <= bytes.len())
            .ok_or_else(|| "Abgeschnittene GIF-Datei.".to_owned())?;
    }
}

fn bereinigen_gif(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.len() < 13 || (!bytes.starts_with(b"GIF87a") && !bytes.starts_with(b"GIF89a")) {
        return Err("Ungültige GIF-Datei.".to_owned());
    }
    let packed = bytes[10];
    let gct_len = if packed & 0x80 != 0 {
        3usize * (1usize << ((packed & 0x07) + 1))
    } else {
        0
    };
    let kopf_ende = 13usize
        .checked_add(gct_len)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| "Abgeschnittene GIF-Datei.".to_owned())?;

    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..kopf_ende]);
    let mut pos = kopf_ende;

    while pos < bytes.len() {
        match bytes[pos] {
            0x3B => {
                out.push(0x3B);
                return Ok(out);
            }
            0x2C => {
                if pos + 10 > bytes.len() {
                    return Err("Abgeschnittene GIF-Bildbeschreibung.".to_owned());
                }
                let img_packed = bytes[pos + 9];
                let lct_len = if img_packed & 0x80 != 0 {
                    3usize * (1usize << ((img_packed & 0x07) + 1))
                } else {
                    0
                };
                let lzw_pos = pos
                    .checked_add(10)
                    .and_then(|p| p.checked_add(lct_len))
                    .ok_or_else(|| "Abgeschnittene GIF-Datei.".to_owned())?;
                if lzw_pos >= bytes.len() {
                    return Err("Abgeschnittene GIF-Bilddaten.".to_owned());
                }
                let ende = gif_subbloecke_ende(bytes, lzw_pos + 1)?;
                out.extend_from_slice(&bytes[pos..ende]);
                pos = ende;
            }
            0x21 => {
                let label = *bytes
                    .get(pos + 1)
                    .ok_or_else(|| "Abgeschnittene GIF-Erweiterung.".to_owned())?;
                let ende = gif_subbloecke_ende(bytes, pos + 2)?;
                let behalten = match label {
                    0xF9 => true,
                    0xFF => {
                        bytes.get(pos + 2) == Some(&11)
                            && matches!(
                                bytes.get(pos + 3..pos + 14),
                                Some(b"NETSCAPE2.0" | b"ANIMEXTS1.0")
                            )
                    }
                    _ => false,
                };
                if behalten {
                    out.extend_from_slice(&bytes[pos..ende]);
                }
                pos = ende;
            }
            _ => return Err("Ungültiger GIF-Block.".to_owned()),
        }
    }

    Err("Abgeschnittene GIF-Datei: Trailer fehlt.".to_owned())
}

/// Ordner der Bilder eines Laufs.
#[must_use]
pub fn lauf_ordner(daten: &Path, run_id: &RunId) -> PathBuf {
    daten.join(ORDNER).join(run_id.as_str())
}

fn ordner_vorbereiten(ordner: &Path) -> Result<(), String> {
    for pfad in [ordner.parent().unwrap_or(ordner), ordner] {
        if let Ok(meta) = std::fs::symlink_metadata(pfad)
            && (meta.file_type().is_symlink() || !meta.is_dir())
        {
            return Err(format!("Ordner {} ist kein Verzeichnis", pfad.display()));
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(pfad)
            .map_err(|f| format!("Ordner {} nicht anlegbar: {f}", pfad.display()))?;
        std::fs::set_permissions(pfad, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .map_err(|f| format!("Ordner {} nicht 0700: {f}", pfad.display()))?;
    }
    Ok(())
}

/// Legt ein Bild ab (0600 in einem 0700-Ordner, `create_new`: nichts wird ueberschrieben,
/// kein Symlink gefolgt) und liefert den Verweis fuer das Ledger.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn der Medientyp nicht erlaubt ist, der Ordner nicht
/// vorbereitet oder die Bilddatei nicht angelegt bzw. geschrieben werden kann.
pub fn ablegen(daten: &Path, run_id: &RunId, bild: &Bild) -> Result<BildVerweis, String> {
    let Some((_, ext)) = endung(bild.mime) else {
        return Err(format!("Medientyp {} nicht erlaubt", bild.mime));
    };
    let ordner = lauf_ordner(daten, run_id);
    ordner_vorbereiten(&ordner)?;
    let name = format!("{}.{ext}", bild.nr);
    let mut datei = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(ordner.join(&name))
        .map_err(|f| format!("Bild {name} nicht anlegbar: {f}"))?;
    datei
        .write_all(&bild.daten)
        .and_then(|()| datei.sync_all())
        .map_err(|f| format!("Bild {name} nicht schreibbar: {f}"))?;
    let hex: String = Sha256::digest(&bild.daten)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(BildVerweis {
        n: bild.nr,
        path: format!("{ORDNER}/{}/{name}", run_id.as_str()),
        sha256: hex,
        size: bild.daten.len() as u64,
        mime: bild.mime.to_owned(),
    })
}

/// Legt ein Eingabebild eines Auftrags ab (`<daten>/bilder/<run_id>/input_<nr>.<ext>`,
/// `0o700`/`0o600`, `create_new`, `O_NOFOLLOW`) und prueft den Inhalt ueber Magic-Bytes.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn `run_id`, `nr`, Dateigröße oder Bildformat ungültig
/// sind oder der Ordner bzw. die Datei nicht sicher angelegt werden kann.
pub fn ablegen_eingabe(
    daten: &Path,
    run_id: &str,
    nr: usize,
    bytes: &[u8],
) -> Result<EingabeBild, String> {
    let rid = RunId::parse(run_id).map_err(|_| format!("ungültige Lauf-ID: {run_id}"))?;
    if nr == 0 || nr > BILDER_MAX_JE_LAUF as usize {
        return Err(format!("Bildnummer {nr} ungültig"));
    }
    if bytes.is_empty() || bytes.len() > BILD_MAX_BYTES {
        return Err("Eingabebild leer oder größer als 5 MiB".to_owned());
    }
    let mime = mime_aus_inhalt(bytes).ok_or_else(|| "Bildformat nicht unterstützt.".to_owned())?;
    let (_, ext) = endung(mime).ok_or_else(|| "Bildformat nicht unterstützt.".to_owned())?;
    let ordner = lauf_ordner(daten, &rid);
    ordner_vorbereiten(&ordner)?;
    let name = format!("input_{nr}.{ext}");
    let pfad = ordner.join(&name);
    let mut datei = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&pfad)
        .map_err(|f| format!("Eingabebild {name} nicht anlegbar: {f}"))?;
    datei
        .write_all(bytes)
        .and_then(|()| datei.sync_all())
        .map_err(|f| format!("Eingabebild {name} nicht schreibbar: {f}"))?;
    Ok(EingabeBild {
        nr,
        mime,
        ext,
        pfad,
    })
}

/// Listet vorhandene Eingabebilder (`input_<nr>.<ext>`) eines Laufs, sortiert nach `nr`.
#[must_use]
pub fn eingabe_liste(daten: &Path, run_id: &str) -> Vec<(usize, &'static str)> {
    let Ok(rid) = RunId::parse(run_id) else {
        return Vec::new();
    };
    let ordner = lauf_ordner(daten, &rid);
    if !std::fs::symlink_metadata(&ordner).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
    {
        return Vec::new();
    }
    let Ok(eintraege) = std::fs::read_dir(&ordner) else {
        return Vec::new();
    };
    let mut liste = Vec::new();
    for eintrag in eintraege.flatten() {
        let name = eintrag.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(rest) = name_str.strip_prefix("input_") else {
            continue;
        };
        let Some((nr_str, ext)) = rest.split_once('.') else {
            continue;
        };
        if nr_str.is_empty()
            || nr_str.starts_with('0')
            || !nr_str.bytes().all(|b| b.is_ascii_digit())
            || !matches!(ext, "png" | "jpg" | "webp" | "gif")
        {
            continue;
        }
        let Ok(nr) = nr_str.parse::<usize>() else {
            continue;
        };
        if nr == 0 || nr > BILDER_MAX_JE_LAUF as usize {
            continue;
        }
        let Ok(datei) = OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(eintrag.path())
        else {
            continue;
        };
        if let Some((mime, _)) = datei_lesen(datei) {
            liste.push((nr, mime));
        }
    }
    liste.sort_by_key(|(nr, _)| *nr);
    liste
}

/// Liest Eingabebild `nr` eines Laufs (`input_<nr>.<ext>`) mit `O_NOFOLLOW` und Magic-Pruefung.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn `run_id` ungültig ist.
pub fn eingabe_lesen(
    daten: &Path,
    run_id: &str,
    nr: usize,
) -> Result<Option<(Vec<u8>, &'static str)>, String> {
    let rid = RunId::parse(run_id).map_err(|_| format!("ungültige Lauf-ID: {run_id}"))?;
    if nr == 0 || nr > BILDER_MAX_JE_LAUF as usize {
        return Ok(None);
    }
    let ordner = lauf_ordner(daten, &rid);
    if !std::fs::symlink_metadata(&ordner).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
    {
        return Ok(None);
    }
    for ext in ["png", "jpg", "webp", "gif"] {
        let pfad = ordner.join(format!("input_{nr}.{ext}"));
        let Ok(datei) = OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&pfad)
        else {
            continue;
        };
        if let Some((mime, bytes)) = datei_lesen(datei) {
            return Ok(Some((bytes, mime)));
        }
    }
    Ok(None)
}

/// Liest Bild `nr` eines Laufs: Medientyp aus dem Inhalt (nicht aus dem Dateinamen), die
/// Bytes. Der Pfad besteht nur aus Datenordner, Lauf-ID und Nummer; ein Symlink, eine
/// Nicht-Datei, eine zu grosse oder eine nicht als Bild erkannte Datei ist `None`.
#[must_use]
pub fn lesen(daten: &Path, run_id: &RunId, nr: u32) -> Option<(&'static str, Vec<u8>)> {
    if nr == 0 || nr > BILDER_MAX_JE_LAUF {
        return None;
    }
    let ordner = lauf_ordner(daten, run_id);
    for ext in ["png", "jpg", "webp"] {
        let pfad = ordner.join(format!("{nr}.{ext}"));
        let Ok(datei) = OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&pfad)
        else {
            continue;
        };
        if let Some(bild) = datei_lesen(datei) {
            return Some(bild);
        }
    }
    None
}

fn datei_lesen(datei: File) -> Option<(&'static str, Vec<u8>)> {
    let meta = datei.metadata().ok()?;
    if !meta.is_file() || meta.size() > BILD_MAX_BYTES as u64 {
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
    let mime = mime_aus_inhalt(&bytes)?;
    Some((mime, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    fn run() -> RunId {
        RunId::parse("run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap()
    }

    #[test]
    fn magic_erkennt_nur_erlaubte_typen() {
        assert_eq!(mime_aus_inhalt(PNG), Some("image/png"));
        assert_eq!(mime_aus_inhalt(b"\xff\xd8\xff\xe0x"), Some("image/jpeg"));
        assert_eq!(mime_aus_inhalt(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(mime_aus_inhalt(b"GIF87a"), Some("image/gif"));
        assert_eq!(mime_aus_inhalt(b"GIF89a"), Some("image/gif"));
        assert_eq!(endung("image/gif"), Some(("image/gif", "gif")));
        assert_eq!(mime_aus_inhalt(b"<svg></svg>"), None);
        assert!(endung("image/svg+xml").is_none());
    }

    fn png_chunk(typ: &[u8; 4], daten: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + daten.len());
        out.extend_from_slice(&(daten.len() as u32).to_be_bytes());
        out.extend_from_slice(typ);
        out.extend_from_slice(daten);
        out.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
        out
    }

    fn beispiel_png(extra_chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        out.extend(png_chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]));
        out.extend(png_chunk(b"sRGB", &[0]));
        for (typ, daten) in extra_chunks {
            out.extend(png_chunk(typ, daten));
        }
        out.extend(png_chunk(b"IDAT", b"pixeldaten"));
        out.extend(png_chunk(b"IEND", b""));
        out
    }

    fn jpeg_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0xFF, marker];
        let len = (payload.len() + 2) as u16;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn beispiel_jpeg(mit_metadaten: bool) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        out.extend(jpeg_segment(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"));
        if mit_metadaten {
            out.extend(jpeg_segment(0xE1, b"Exif\0\0GEHEIM_GPS_DATEN"));
            out.extend(jpeg_segment(0xED, b"Photoshop 3.0 IPTC"));
            out.extend(jpeg_segment(0xFE, b"Geheimer Kommentar"));
        }
        out.extend(jpeg_segment(0xDB, &[0; 65]));
        out.extend(jpeg_segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]));
        out.extend(jpeg_segment(0xC4, &[0; 16]));
        out.extend(jpeg_segment(0xDA, &[1, 1, 0, 0, 0x3F, 0]));
        // Entropy-Daten inkl. Byte-Stuffing 0xFF 0x00 und Restart-Marker 0xFF 0xD0.
        out.extend_from_slice(&[0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56]);
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    fn riff_chunk(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(fourcc);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn webp_aus_chunks(chunks: &[Vec<u8>]) -> Vec<u8> {
        let body_len: usize = 4 + chunks.iter().map(Vec::len).sum::<usize>();
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&(body_len as u32).to_le_bytes());
        out.extend_from_slice(b"WEBP");
        for chunk in chunks {
            out.extend_from_slice(chunk);
        }
        out
    }

    #[test]
    fn bereinigen_png_entfernt_metadaten_und_behaelt_darstellung() {
        let roh = beispiel_png(&[
            (b"tEXt", b"Author\0Geheim"),
            (b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0<xmp/>"),
            (b"zTXt", b"Comment\0\0komprimiert"),
            (b"eXIf", b"MM\0*GPS"),
            (b"tIME", &[7, 234, 1, 1, 0, 0, 0]),
        ]);
        let (sauber, mime, ext) = bereinigen(&roh).unwrap();
        assert_eq!((mime, ext), ("image/png", "png"));
        assert!(!sauber.windows(4).any(|w| w == b"tEXt"
            || w == b"eXIf"
            || w == b"iTXt"
            || w == b"zTXt"
            || w == b"tIME"));
        assert!(!sauber.windows(6).any(|w| w == b"Geheim"));
        assert!(sauber.windows(4).any(|w| w == b"IHDR"));
        assert!(sauber.windows(4).any(|w| w == b"sRGB"));
        assert!(sauber.windows(4).any(|w| w == b"IDAT"));
        assert!(sauber.windows(4).any(|w| w == b"IEND"));
    }

    #[test]
    fn bereinigen_jpeg_entfernt_app1_bis_app15_und_com() {
        let mit = beispiel_jpeg(true);
        let ohne = beispiel_jpeg(false);
        let (sauber, mime, ext) = bereinigen(&mit).unwrap();
        assert_eq!((mime, ext), ("image/jpeg", "jpg"));
        assert_eq!(sauber, ohne);
        assert!(!sauber.windows(16).any(|w| w == b"GEHEIM_GPS_DATEN"));
        assert!(!sauber.windows(8).any(|w| w == b"Geheimer"));
        assert!(sauber.windows(4).any(|w| w == b"JFIF"));
    }

    #[test]
    fn bereinigen_webp_einfach_und_vp8x_ohne_exif_xmp() {
        let einfach = webp_aus_chunks(&[riff_chunk(b"VP8 ", b"bitstream")]);
        let (sauber, mime, ext) = bereinigen(&einfach).unwrap();
        assert_eq!((mime, ext), ("image/webp", "webp"));
        assert_eq!(sauber, einfach);

        let mut vp8x = vec![0u8; 10];
        vp8x[0] = 0x10 | 0x08 | 0x04; // Alpha + EXIF + XMP
        let mit_meta = webp_aus_chunks(&[
            riff_chunk(b"VP8X", &vp8x),
            riff_chunk(b"VP8 ", b"bild"),
            riff_chunk(b"EXIF", b"ExifSecret"),
            riff_chunk(b"XMP ", b"<x:xmpmeta>Secret</x:xmpmeta>"),
        ]);
        let (sauber, _, _) = bereinigen(&mit_meta).unwrap();
        assert_eq!(sauber[20], 0x10, "EXIF/XMP-Bits geloescht, Alpha erhalten");
        assert!(!sauber.windows(4).any(|w| w == b"EXIF" || w == b"XMP "));
        let riff = u32::from_le_bytes(sauber[4..8].try_into().unwrap()) as usize;
        assert_eq!(riff + 8, sauber.len());
    }

    #[test]
    fn bereinigen_gif_strippt_kommentare_und_behaelt_netscape() {
        let mut gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00".to_vec();
        // NETSCAPE2.0 Application Extension
        gif.extend_from_slice(&[0x21, 0xFF, 0x0B]);
        gif.extend_from_slice(b"NETSCAPE2.0");
        gif.extend_from_slice(&[0x03, 0x01, 0x00, 0x00, 0x00]);
        // Comment Extension (zu entfernen)
        gif.extend_from_slice(&[0x21, 0xFE, 0x0D]);
        gif.extend_from_slice(b"GeheimNotiz!!");
        gif.push(0x00);
        // XMP Application Extension (zu entfernen)
        gif.extend_from_slice(&[0x21, 0xFF, 0x0B]);
        gif.extend_from_slice(b"XMP DataXMP");
        gif.extend_from_slice(&[0x0B]);
        gif.extend_from_slice(b"<xmp>Geheim");
        gif.push(0x00);
        // Plain Text Extension (zu entfernen)
        gif.extend_from_slice(&[0x21, 0x01, 0x0C]);
        gif.extend_from_slice(&[0u8; 12]);
        gif.push(0x00);
        // Graphics Control Extension
        gif.extend_from_slice(&[0x21, 0xF9, 0x04, 0x00, 0x0A, 0x00, 0x00, 0x00]);
        // Image Descriptor + LZW min code size + 1 subblock + terminator + trailer
        gif.extend_from_slice(&[
            0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0x00, 0x02, 0x02, 0x4C, 0x01, 0x00, 0x3B,
        ]);
        let (sauber, mime, ext) = bereinigen(&gif).unwrap();
        assert_eq!((mime, ext), ("image/gif", "gif"));
        assert!(sauber.windows(11).any(|w| w == b"NETSCAPE2.0"));
        assert!(!sauber.windows(11).any(|w| w == b"GeheimNotiz"));
        assert!(!sauber.windows(11).any(|w| w == b"XMP DataXMP"));
        assert!(!sauber.windows(11).any(|w| w == b"<xmp>Geheim"));
        assert!(sauber.ends_with(&[0x3B]));
    }

    #[test]
    fn bereinigen_gif_entfernt_xmp_data_extension() {
        let mut gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00".to_vec();
        gif.extend_from_slice(&[0x21, 0xFF, 0x0B]);
        gif.extend_from_slice(b"XMP DataXMP");
        gif.push(0x0C);
        gif.extend_from_slice(b"SecretXMP123");
        gif.push(0x00);
        gif.extend_from_slice(&[0x21, 0xFF, 0x0B]);
        gif.extend_from_slice(b"ANIMEXTS1.0");
        gif.extend_from_slice(&[0x03, 0x01, 0x00, 0x00, 0x00]);
        gif.extend_from_slice(&[0x21, 0xF9, 0x04, 0x00, 0x0A, 0x00, 0x00, 0x00]);
        gif.extend_from_slice(&[
            0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0x00, 0x02, 0x02, 0x4C, 0x01, 0x00, 0x3B,
        ]);
        let (sauber, mime, ext) = bereinigen(&gif).unwrap();
        assert_eq!((mime, ext), ("image/gif", "gif"));
        assert!(!sauber.windows(11).any(|w| w == b"XMP DataXMP"));
        assert!(!sauber.windows(12).any(|w| w == b"SecretXMP123"));
        assert!(sauber.windows(11).any(|w| w == b"ANIMEXTS1.0"));
        assert!(sauber.windows(2).any(|w| w == [0x21, 0xF9]));
    }

    #[test]
    fn bereinigen_lehnt_ungueltige_und_uebergrosse_dateien_ab() {
        assert!(bereinigen(b"").is_err());
        assert!(bereinigen(b"<svg xmlns='http://www.w3.org/2000/svg'/>").is_err());
        assert!(bereinigen(b"<html><body><img src=x></body></html>").is_err());
        assert!(bereinigen(b"\x89PNG\r\n\x1a\n<html>").is_err());

        let mut zu_gross = beispiel_png(&[]);
        zu_gross.resize(BILD_MAX_BYTES + 1, 0);
        assert!(bereinigen(&zu_gross).is_err());

        // Abgeschnittenes PNG (ohne IEND)
        let mut kaputt_png = beispiel_png(&[]);
        kaputt_png.truncate(kaputt_png.len() - 12);
        assert!(bereinigen(&kaputt_png).is_err());

        // Abgeschnittenes JPEG (ohne EOI)
        let mut kaputt_jpeg = beispiel_jpeg(false);
        kaputt_jpeg.truncate(kaputt_jpeg.len() - 2);
        assert!(bereinigen(&kaputt_jpeg).is_err());
    }

    #[test]
    fn ablegen_schreibt_0600_und_liefert_verweis() {
        let ort = tempfile::tempdir().unwrap();
        let bild = Bild {
            nr: 1,
            mime: "image/png",
            daten: PNG.to_vec(),
        };
        let v = ablegen(ort.path(), &run(), &bild).unwrap();
        assert_eq!(v.n, 1);
        assert_eq!(v.size, PNG.len() as u64);
        assert_eq!(v.mime, "image/png");
        assert_eq!(v.sha256.len(), 64);
        assert_eq!(v.path, "bilder/run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/1.png");
        let datei = ort.path().join(&v.path);
        let modus = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(modus(&datei), 0o600);
        assert_eq!(modus(datei.parent().unwrap()), 0o700);
        assert_eq!(modus(datei.parent().unwrap().parent().unwrap()), 0o700);
        // Ueberschreiben gibt es nicht.
        assert!(ablegen(ort.path(), &run(), &bild).is_err());
        assert_eq!(
            lesen(ort.path(), &run(), 1),
            Some(("image/png", PNG.to_vec()))
        );
    }

    #[test]
    fn lesen_nimmt_nur_gueltige_nummern_und_keine_symlinks() {
        let ort = tempfile::tempdir().unwrap();
        let ordner = lauf_ordner(ort.path(), &run());
        std::fs::create_dir_all(&ordner).unwrap();
        std::fs::write(ordner.join("2.png"), b"<html>kein Bild</html>").unwrap();
        assert_eq!(lesen(ort.path(), &run(), 2), None, "kein Bildinhalt");
        assert_eq!(lesen(ort.path(), &run(), 0), None);
        assert_eq!(lesen(ort.path(), &run(), 21), None);
        let ziel = ort.path().join("fremd.png");
        std::fs::write(&ziel, PNG).unwrap();
        std::os::unix::fs::symlink(&ziel, ordner.join("3.png")).unwrap();
        assert_eq!(lesen(ort.path(), &run(), 3), None, "Symlink");
    }

    #[test]
    fn ablegen_eingabe_liste_und_lesen_pruefen_rechte_und_symlinks() {
        let ort = tempfile::tempdir().unwrap();
        let rid = run();
        let id = rid.as_str();
        let png = beispiel_png(&[]);
        let jpg = beispiel_jpeg(false);

        let e2 = ablegen_eingabe(ort.path(), id, 2, &jpg).unwrap();
        let e1 = ablegen_eingabe(ort.path(), id, 1, &png).unwrap();
        assert_eq!(e1.nr, 1);
        assert_eq!(e1.mime, "image/png");
        assert_eq!(e1.ext, "png");
        assert_eq!(e2.nr, 2);
        assert_eq!(e2.mime, "image/jpeg");
        assert_eq!(e2.ext, "jpg");
        let modus = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(modus(&e1.pfad), 0o600);
        assert_eq!(modus(e1.pfad.parent().unwrap()), 0o700);
        // Ueberschreiben ist verboten.
        assert!(ablegen_eingabe(ort.path(), id, 1, &png).is_err());

        // Symlink und Nicht-Bild werden von eingabe_liste / eingabe_lesen ignoriert.
        let ordner = lauf_ordner(ort.path(), &rid);
        let fremd = ort.path().join("fremd.png");
        std::fs::write(&fremd, &png).unwrap();
        std::os::unix::fs::symlink(&fremd, ordner.join("input_3.png")).unwrap();
        std::fs::write(ordner.join("input_4.png"), b"<html>kein bild</html>").unwrap();

        assert_eq!(
            eingabe_liste(ort.path(), id),
            vec![(1, "image/png"), (2, "image/jpeg")]
        );
        assert_eq!(
            eingabe_lesen(ort.path(), id, 1).unwrap(),
            Some((png, "image/png"))
        );
        assert_eq!(
            eingabe_lesen(ort.path(), id, 2).unwrap(),
            Some((jpg, "image/jpeg"))
        );
        assert_eq!(eingabe_lesen(ort.path(), id, 3).unwrap(), None);
        assert_eq!(eingabe_lesen(ort.path(), id, 4).unwrap(), None);
        assert_eq!(eingabe_lesen(ort.path(), id, 0).unwrap(), None);
        assert!(eingabe_lesen(ort.path(), "../evil", 1).is_err());
        assert!(ablegen_eingabe(ort.path(), "../evil", 1, b"x").is_err());
    }
}
