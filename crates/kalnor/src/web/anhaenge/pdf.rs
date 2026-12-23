//! File type detection, text decoding, and PDF text extraction / page rendering.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OfficeFormat {
    Docx,
    Xlsx,
    Pptx,
    Ods,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Art {
    Text,
    Pdf,
    Bild,
    Office(OfficeFormat),
}

pub(super) fn ist_bild_magic(b: &[u8]) -> bool {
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

pub(super) fn art_bestimmen(name: &str, bytes: &[u8]) -> Result<Art, String> {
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
        return Err("Not a valid PDF file.".to_owned());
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
            return Err("Not a valid Office file (invalid ZIP archive).".to_owned());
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

pub(super) fn text_dekodieren(bytes: &[u8]) -> Result<String, String> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    if bytes.contains(&0) {
        return Err("The file is not text (contains binary data).".to_owned());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| {
        "Die Datei ist kein gültiges UTF-8. Speichere sie als UTF-8-Text.".to_owned()
    })?;
    Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// Sucht ein Programm ueber `PATH` (kein fester Pfad).
pub(super) fn programm_suchen(name: &str) -> Option<PathBuf> {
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
pub(super) fn pdf_text(datei: &Path) -> Result<String, String> {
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
        .map_err(|_| "Could not start pdftotext.".to_owned())?;
    let Some(stdout) = kind.stdout.take() else {
        let _ = kind.kill();
        return Err("Could not start pdftotext.".to_owned());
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
        return Err("Could not read PDF (encrypted or corrupted).".to_owned());
    }
    if ausgabe.len() as u64 > PDF_AUSGABE_MAX {
        return Err("Extracted PDF text is too large.".to_owned());
    }
    let text = String::from_utf8_lossy(&ausgabe).replace('\u{c}', "\n");
    let text: Vec<&str> = text.lines().map(str::trim_end).collect();
    Ok(text.join("\n").trim().to_owned())
}

// ---------------------------------------------------------------------------
// PDF-Vision-Vorbereitung (pdftoppm -> temporäre bereinigte PNGs, max. 3 Seiten)
// ---------------------------------------------------------------------------

pub(super) struct TempOrdner(PathBuf);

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

pub(super) fn pdf_text_zu_wenig(text: &str) -> bool {
    text.chars().filter(|c| !c.is_whitespace()).count() < PDF_WENIG_TEXT_SCHWELLE
}

pub(super) fn seiten_nummer_aus_png(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("page-")?.strip_suffix(".png")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse::<u32>().ok()
}

/// Rendert bis zu `max_seiten` (max. 3) eines PDF ueber `pdftoppm` sicher in bereinigte PNGs.
/// Fehlt `pdftoppm`, liefert sie `Ok(Vec::new())` (fail-open auf `pdftotext`).
pub(super) fn pdf_seiten_rendern(
    pdf_datei: &Path,
    max_seiten: usize,
) -> Result<Vec<Vec<u8>>, String> {
    pdf_seiten_rendern_mit(
        programm_suchen("pdftoppm").as_deref(),
        pdf_datei,
        max_seiten,
    )
}

pub(super) fn pdf_seiten_rendern_mit(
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
            return Err("Rendered PDF page exceeds 5 MiB.".to_owned());
        }
        let mut roh = Vec::new();
        datei
            .take(BILD_MAX_BYTES as u64 + 1)
            .read_to_end(&mut roh)
            .map_err(|_| "Gerenderte PDF-Seite nicht lesbar.".to_owned())?;
        if roh.len() > BILD_MAX_BYTES {
            return Err("Rendered PDF page exceeds 5 MiB.".to_owned());
        }
        let (bereinigt, mime, _) = bilder::bereinigen(&roh)?;
        if mime != "image/png" {
            return Err("Rendered PDF page is not a valid PNG.".to_owned());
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
