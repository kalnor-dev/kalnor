//! Bounded ZIP archive inspection, XML tokenization, and Office/ODF text extraction.

use super::*;

pub(super) struct ZipEintrag {
    name: String,
    methode: u16,
    crc32: u32,
    komprimiert: u32,
    entpackt: u32,
    daten_start: usize,
    daten_ende: usize,
}

pub(super) fn crc32_ieee(daten: &[u8]) -> u32 {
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

pub(super) fn lese_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

pub(super) fn lese_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

pub(super) fn zip_pfad_sicher(name: &str) -> bool {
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

pub(super) fn zip_eintrag_name_unzip_sicher(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'.'))
}

struct EocdInfo {
    anzahl: usize,
    cd_start: usize,
    cd_ende: usize,
}

fn lese_eocd(bytes: &[u8]) -> Result<EocdInfo, String> {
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
        return Err("Multi-part or corrupted ZIP archives are rejected.".to_owned());
    }
    if anzahl_gesamt == u16::MAX || cd_groesse == u32::MAX || cd_offset == u32::MAX {
        return Err("ZIP64 archives are not supported.".to_owned());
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
    Ok(EocdInfo {
        anzahl,
        cd_start,
        cd_ende,
    })
}

fn pruefe_lokalen_zip_header(
    bytes: &[u8],
    lokal_offset: u32,
    cd_start: usize,
    methode: u16,
    flags: u16,
    komprimiert: u32,
    entpackt: u32,
) -> Result<(usize, usize), String> {
    let lokal = lokal_offset as usize;
    if lokal.checked_add(30).is_none_or(|e| e > cd_start)
        || lese_u32_le(bytes, lokal) != Some(0x0403_4B50)
    {
        return Err("Corrupted local ZIP header.".to_owned());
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
        return Err("Mismatched size fields in ZIP header.".to_owned());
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
    Ok((daten_start, daten_ende))
}

fn pruefe_zip_bombe_grenzen(
    komprimiert: u32,
    entpackt: u32,
    summe_komprimiert: &mut u64,
    summe_entpackt: &mut u64,
) -> Result<(), String> {
    if u64::from(entpackt) > OFFICE_MAX_ENTPACKT_EINZELN {
        return Err(
            "ZIP-Bombe oder zu großer Eintrag erkannt (Einzeldatei-Limit überschritten)."
                .to_owned(),
        );
    }
    *summe_komprimiert = summe_komprimiert
        .checked_add(u64::from(komprimiert))
        .filter(|&s| s <= MAX_DATEI as u64)
        .ok_or_else(|| "ZIP-Kompressionsgröße überschreitet das Limit.".to_owned())?;
    *summe_entpackt = summe_entpackt
        .checked_add(u64::from(entpackt))
        .filter(|&s| s <= OFFICE_MAX_ENTPACKT_GESAMT)
        .ok_or_else(|| {
            "ZIP-Bombe erkannt (entpackte Gesamtgröße überschreitet 20 MiB).".to_owned()
        })?;
    if entpackt > 65_536
        && (komprimiert == 0 || u64::from(entpackt) / u64::from(komprimiert) > OFFICE_MAX_RATIO)
    {
        return Err("ZIP bomb detected (excessive compression ratio).".to_owned());
    }
    Ok(())
}

/// Parst und prueft das Central Directory + Local Headers eines ZIP-Archivs auf
/// Zip-Bombs, Path-Traversal, Symlinks, Verschluesselung und Beschaedigung.
pub(super) fn zip_verzeichnis_pruefen(bytes: &[u8]) -> Result<Vec<ZipEintrag>, String> {
    if bytes.len() < 22 || !bytes.starts_with(b"PK\x03\x04") {
        return Err("Invalid or truncated ZIP archive.".to_owned());
    }
    if bytes.len() > MAX_DATEI {
        return Err("The Office file exceeds the size limit.".to_owned());
    }
    let EocdInfo {
        anzahl,
        cd_start,
        cd_ende,
    } = lese_eocd(bytes)?;

    let mut pos = cd_start;
    let mut summe_komprimiert: u64 = 0;
    let mut summe_entpackt: u64 = 0;
    let mut gesehen = std::collections::BTreeSet::new();
    let mut eintraege = Vec::with_capacity(anzahl);

    for _ in 0..anzahl {
        if pos.checked_add(46).is_none_or(|e| e > cd_ende)
            || lese_u32_le(bytes, pos) != Some(0x0201_4B50)
        {
            return Err("Corrupted ZIP central directory.".to_owned());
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
            return Err("Encrypted Office files are not supported.".to_owned());
        }
        if methode != 0 && methode != 8 {
            return Err("Unsupported ZIP compression method.".to_owned());
        }
        if komprimiert == u32::MAX || entpackt == u32::MAX || lokal_offset == u32::MAX {
            return Err("ZIP64 entries are not supported.".to_owned());
        }
        // Unix-Symlinks im ZIP-Archiv ablehnen.
        if (version_made >> 8) == 3 && ((ext_attr >> 16) & 0o170_000) == 0o120_000 {
            return Err("ZIP archive contains disallowed symlinks.".to_owned());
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
            return Err(format!("Disallowed path in ZIP archive: {name}"));
        }
        if !gesehen.insert(name.clone()) {
            return Err("ZIP archive contains duplicate entries.".to_owned());
        }

        pruefe_zip_bombe_grenzen(
            komprimiert,
            entpackt,
            &mut summe_komprimiert,
            &mut summe_entpackt,
        )?;
        let (daten_start, daten_ende) = pruefe_lokalen_zip_header(
            bytes,
            lokal_offset,
            cd_start,
            methode,
            flags,
            komprimiert,
            entpackt,
        )?;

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

pub(super) fn zip_eintrag_entpacken(
    zip_pfad: &Path,
    zip_bytes: &[u8],
    eintrag: &ZipEintrag,
    rest_gesamt: &mut u64,
) -> Result<String, String> {
    if !zip_eintrag_name_unzip_sicher(&eintrag.name) {
        return Err(format!("Disallowed XML entry name: {}", eintrag.name));
    }
    let roh = if eintrag.methode == 0 {
        if eintrag.komprimiert != eintrag.entpackt {
            return Err("Inkonsistenter unkomprimierter ZIP-Eintrag.".to_owned());
        }
        let slice = zip_bytes
            .get(eintrag.daten_start..eintrag.daten_ende)
            .ok_or_else(|| "ZIP-Eintrag außerhalb der Archivgrenzen.".to_owned())?;
        if slice.len() as u64 > OFFICE_MAX_ENTPACKT_EINZELN || slice.len() as u64 > *rest_gesamt {
            return Err("ZIP bomb detected (decompression limit exceeded).".to_owned());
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
            .map_err(|_| "Could not start unzip.".to_owned())?;
        let Some(stdout) = kind.stdout.take() else {
            let _ = kind.kill();
            return Err("Could not start unzip.".to_owned());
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
            return Err("ZIP bomb detected (extracted data exceeds limit).".to_owned());
        }
        let Some(status) = status else {
            return Err("Entpacken der Office-Datei dauert zu lange (Frist 15 s).".to_owned());
        };
        if !status.success() {
            return Err("Office file is corrupted and cannot be extracted.".to_owned());
        }
        ausgabe
    };

    if crc32_ieee(&roh) != eintrag.crc32 {
        return Err("Office file is corrupted (CRC-32 check failed).".to_owned());
    }
    *rest_gesamt = rest_gesamt.saturating_sub(roh.len() as u64);
    let ohne_bom = roh.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&roh);
    String::from_utf8(ohne_bom.to_vec())
        .map_err(|_| "XML-Inhalt der Office-Datei ist kein gültiges UTF-8.".to_owned())
}

/// Dekodiert ausschliesslich die 5 vordefinierten XML-Zeichenreferenzen sowie sichere
/// numerische Zeichenreferenzen. Benutzerdefinierte/externe Entities (XXE, Billion Laughs)
/// werden NIEMALS aufgeloest und bleiben harmloser Rohtext.
pub(super) fn xml_entitaeten_dekodieren(text: &str) -> String {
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

pub(super) enum XmlToken<'a> {
    Start { name: &'a str, roh: &'a str },
    Ende(&'a str),
    Text(String),
}

pub(super) fn xml_tag_ende(bytes: &[u8], start: usize) -> Option<usize> {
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

pub(super) fn xml_doctype_ende(bytes: &[u8], start: usize) -> Option<usize> {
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
pub(super) fn xml_durchlaufen(xml: &str, mut f: impl FnMut(XmlToken<'_>)) {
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

pub(super) fn xml_attr<'a>(tag_roh: &'a str, attr_name: &str) -> Option<&'a str> {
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

pub(super) fn normalisiere_office_text(roh: &str) -> String {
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

pub(super) fn nummer_suffix(pfad: &str, praefix: &str, endung: &str) -> Option<u32> {
    let mitte = pfad.strip_prefix(praefix)?.strip_suffix(endung)?;
    if mitte.is_empty() || !mitte.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    mitte.parse::<u32>().ok()
}

pub(super) fn docx_xml_text(xml: &str) -> String {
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

pub(super) fn xlsx_shared_strings_parsen(xml: &str) -> Vec<String> {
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
pub(super) fn xlsx_sheet_text(
    xml: &str,
    shared: &[String],
    rest: &mut usize,
) -> Result<String, String> {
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

pub(super) fn xlsx_limit_fehler() -> String {
    format!("Der XLSX-Text ist zu lang. Erlaubt sind höchstens {MAX_GESAMT_ZEICHEN} Zeichen.")
}

pub(super) fn pptx_slide_text(xml: &str) -> String {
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

pub(super) fn ods_content_text(xml: &str) -> String {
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
pub(super) fn office_text(
    format: OfficeFormat,
    zip_pfad: &Path,
    bytes: &[u8],
) -> Result<String, String> {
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
                return Err("Not a valid XLSX file (no worksheets found).".to_owned());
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
                return Err("Not a valid PPTX file (no slides found).".to_owned());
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
