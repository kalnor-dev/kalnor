//! Statische Stil-, Token- und Anti-AI-Slop-Pruefung auf CSS und HTML.

use std::collections::BTreeSet;
use std::path::Path;

use super::{
    Befund, Kategorie, Schwere, UiAdapter, UiProfil, sammle_projektdateien, sichere_projektdatei,
};
use crate::fehler::Fehler;

const MAX_STIL_DATEI_BYTES: u64 = 2 * 1024 * 1024;

const AI_VERLAUF_MERKMALE: &[&str] = &[
    "#6366f1", "#8b5cf6", "#a855f7", "#ec4899", "#3b82f6", "#7c3aed", "indigo", "purple", "violet",
    "magenta", "fuchsia",
];

const FLUTTER_GRADIENT_FARBEN: &[&str] = &[
    "colors.indigo",
    "colors.purple",
    "colors.deeppurple",
    "colors.pink",
    "colors.fuchsia",
];

pub(super) fn ist_generierte_oder_test_datei(rel: &str) -> bool {
    let norm = rel.replace('\\', "/");
    norm.ends_with("_test.dart")
        || norm.ends_with(".g.dart")
        || norm.ends_with(".freezed.dart")
        || norm
            .split('/')
            .any(|seg| matches!(seg, "bin" | "obj" | ".dart_tool"))
}

/// Prueft alle konfigurierten oder automatisch gefundenen Stil-/UI-Dateien je nach Adapter.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn eine explizit konfigurierte Stildatei ungueltig, ein Symlink
/// oder zu gross ist oder den Projektordner verlaesst.
pub fn pruefen(root: &Path, profil: &UiProfil, adapter: UiAdapter) -> Result<Vec<Befund>, Fehler> {
    let token_set: BTreeSet<String> = profil
        .design
        .token_files
        .iter()
        .map(|s| s.trim_start_matches("./").to_owned())
        .collect();

    let mut pfade = Vec::new();
    if profil.design.style_files.is_empty() {
        let endungen: &[&str] = match adapter {
            UiAdapter::Web => &["css", "html", "htm"],
            UiAdapter::Flutter => &["dart"],
            UiAdapter::Wpf => &["xaml"],
        };
        for pfad in sammle_projektdateien(root, endungen) {
            if let Ok(rel) = pfad.strip_prefix(root) {
                let rel_s = rel.to_string_lossy().into_owned();
                if ist_generierte_oder_test_datei(&rel_s) {
                    continue;
                }
                pfade.push((pfad.clone(), rel_s));
            }
        }
    } else {
        for rel in &profil.design.style_files {
            if let Some(paar) = sichere_projektdatei(root, rel, MAX_STIL_DATEI_BYTES, true)? {
                pfade.push(paar);
            }
        }
    }

    let mut befunde = Vec::new();
    for (pfad, rel) in pfade {
        let Ok(inhalt) = std::fs::read_to_string(&pfad) else {
            continue;
        };
        let norm_rel = rel.trim_start_matches("./");
        let ext = pfad
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let ist_token_datei = token_set.contains(norm_rel);
        match ext.as_str() {
            "css" if !ist_token_datei => pruefe_css(norm_rel, &inhalt, profil, &mut befunde),
            "html" | "htm" => pruefe_html(norm_rel, &inhalt, profil, &mut befunde),
            "dart" if !ist_token_datei => pruefe_dart(norm_rel, &inhalt, profil, &mut befunde),
            "xaml" if !ist_token_datei => pruefe_xaml(norm_rel, &inhalt, profil, &mut befunde),
            _ => {}
        }
    }
    Ok(befunde)
}

fn pruefe_css(pfad: &str, text: &str, profil: &UiProfil, befunde: &mut Vec<Befund>) {
    let bereinigt = kommentare_entfernen_zeilenfest(text);
    let mut tiefe = 0_usize;
    for (idx, zeile) in bereinigt.lines().enumerate() {
        let zeilen_nr = idx + 1;
        let getrimmt = zeile.trim();
        let oeffnend = zeile.bytes().filter(|&b| b == b'{').count();
        let schliessend = zeile.bytes().filter(|&b| b == b'}').count();

        // Deklarationen innerhalb eines Regelblocks pruefen (oder einzeilige Regeln `sel { k: v; }`).
        let deklaration = if tiefe > 0 || (oeffnend > 0 && zeile.contains(':')) {
            let teil = zeile.split('{').next_back().unwrap_or(zeile);
            teil.split('}').next().unwrap_or(teil)
        } else {
            ""
        };

        for einzel in deklaration
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let Some((prop, wert)) = einzel.split_once(':') else {
                continue;
            };
            let prop_klein = prop.trim().to_ascii_lowercase();
            // Custom-Property-Definitionen (`--bg: #...`) sind Token-Definitionen.
            if prop_klein.starts_with("--") {
                continue;
            }
            let ort = format!("{pfad}:{zeilen_nr}");

            if let Some(farbe) = finde_rohe_farbe(wert) {
                befunde.push(Befund {
                    schwere: Schwere::Error,
                    kategorie: Kategorie::Style,
                    regel: "raw_color".to_owned(),
                    ort: ort.clone(),
                    meldung: format!(
                        "Roher Farbwert `{farbe}` in `{prop_klein}` außerhalb von Token-Dateien; nutze CSS-Variable (`var(--...)`)."
                    ),
                });
            }

            if prop_klein == "font-family" {
                let wert_klein = wert.to_ascii_lowercase();
                for schrift in &profil.design.banned_fonts {
                    let gesucht = schrift.trim().to_ascii_lowercase();
                    if !gesucht.is_empty() && enthaelt_schriftname(&wert_klein, &gesucht) {
                        befunde.push(Befund {
                            schwere: Schwere::Warn,
                            kategorie: Kategorie::Style,
                            regel: "banned_font".to_owned(),
                            ort: ort.clone(),
                            meldung: format!(
                                "Verbotene Standard-Schrift `{schrift}` in `font-family`."
                            ),
                        });
                    }
                }
            }

            if profil.design.ban_generic_gradients {
                let wert_klein = wert.to_ascii_lowercase();
                if wert_klein.contains("linear-gradient(")
                    && AI_VERLAUF_MERKMALE.iter().any(|m| wert_klein.contains(m))
                {
                    befunde.push(Befund {
                        schwere: Schwere::Warn,
                        kategorie: Kategorie::Style,
                        regel: "generic_gradient".to_owned(),
                        ort,
                        meldung: "Generischer KI-Farbverlauf (`linear-gradient` mit Standard-Akzentfarbe) erkannt."
                            .to_owned(),
                    });
                }
            }
        }

        if getrimmt.is_empty() {
            continue;
        }
        tiefe = tiefe.saturating_add(oeffnend).saturating_sub(schliessend);
    }
}

fn pruefe_html(pfad: &str, text: &str, profil: &UiProfil, befunde: &mut Vec<Befund>) {
    if !profil.design.ban_inline_styles {
        return;
    }
    let klein = text.to_ascii_lowercase();
    let bytes = klein.as_bytes();
    let orig_bytes = text.as_bytes();
    let mut i = 0_usize;

    while i < bytes.len() {
        if bytes[i..].starts_with(b"<!--") {
            if let Some(rel_ende) = klein[i + 4..].find("-->") {
                i = i + 4 + rel_ende + 3;
                continue;
            }
            break;
        }
        if bytes[i] == b'<' {
            let tag_start = i + 1;
            let Some(rel_gt) = find_tag_ende(orig_bytes, tag_start) else {
                break;
            };
            let tag_slice = &klein[tag_start..rel_gt];
            let name = tag_slice
                .split(|c: char| c.is_ascii_whitespace() || c == '/')
                .find(|s| !s.is_empty())
                .unwrap_or("");
            if name == "script" || name == "style" {
                let close = format!("</{name}");
                if let Some(c_pos) = klein[rel_gt + 1..].find(&close) {
                    i = rel_gt + 1 + c_pos + close.len();
                    continue;
                }
            }
            if hat_inline_style_attribut(&text[tag_start..rel_gt]) {
                let zeile = 1 + text[..i].bytes().filter(|&b| b == b'\n').count();
                befunde.push(Befund {
                    schwere: Schwere::Error,
                    kategorie: Kategorie::Style,
                    regel: "inline_style".to_owned(),
                    ort: format!("{pfad}:{zeile}"),
                    meldung: format!(
                        "Inline-`style`-Attribut an `<{name}>` verboten; Klassen/Tokens in CSS nutzen."
                    ),
                });
            }
            i = rel_gt + 1;
        } else {
            i += 1;
        }
    }
}

fn find_tag_ende(bytes: &[u8], ab: usize) -> Option<usize> {
    let mut i = ab;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        match (quote, bytes[i]) {
            (None, b'"' | b'\'') => quote = Some(bytes[i]),
            (Some(q), b) if b == q => quote = None,
            (None, b'>') => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn hat_inline_style_attribut(tag_inhalt: &str) -> bool {
    let bytes = tag_inhalt.as_bytes();
    let mut i = 0_usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            quote = Some(bytes[i]);
            i += 1;
            continue;
        }
        let davor_ok = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if davor_ok && tag_inhalt.len().saturating_sub(i) >= 5 {
            let sub = &tag_inhalt[i..];
            if sub
                .get(..5)
                .is_some_and(|w| w.eq_ignore_ascii_case("style"))
            {
                let rest = sub[5..].trim_start();
                if rest.starts_with('=') {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

pub(super) fn kommentare_entfernen_zeilenfest(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0_usize;
    let mut in_comment = false;
    while i < chars.len() {
        if in_comment {
            if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                in_comment = false;
                i += 2;
                out.push(' ');
            } else {
                if chars[i] == '\n' {
                    out.push('\n');
                }
                i += 1;
            }
        } else if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
            in_comment = true;
            i += 2;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn finde_rohe_farbe(wert: &str) -> Option<String> {
    let klein = wert.to_ascii_lowercase();
    for funktionsname in ["rgb(", "rgba(", "hsl(", "hsla("] {
        if let Some(pos) = klein.find(funktionsname) {
            let davor = wert[..pos].trim_end();
            // `url(...)` ausschliessen
            if !davor.ends_with("url(") {
                return Some(
                    wert[pos..]
                        .split(')')
                        .next()
                        .map_or_else(|| funktionsname.to_owned(), |s| format!("{s})")),
                );
            }
        }
    }

    let bytes = wert.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b != b'#' {
            continue;
        }
        let davor_ok = idx == 0
            || matches!(
                bytes[idx - 1],
                b' ' | b'\t' | b':' | b'(' | b',' | b'"' | b'\''
            );
        if !davor_ok {
            continue;
        }
        // Nicht innerhalb url(...)
        if klein[..idx].contains("url(") && !klein[..idx].contains(')') {
            continue;
        }
        let mut len = 0_usize;
        while idx + 1 + len < bytes.len() && bytes[idx + 1 + len].is_ascii_hexdigit() {
            len += 1;
        }
        let nach_ok = idx + 1 + len >= bytes.len()
            || !matches!(
                bytes[idx + 1 + len],
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-'
            );
        if nach_ok && matches!(len, 3 | 4 | 6 | 8) {
            return Some(wert[idx..idx + 1 + len].to_owned());
        }
    }
    None
}

fn enthaelt_schriftname(wert_klein: &str, name_klein: &str) -> bool {
    for stueck in wert_klein.split(',') {
        let sauber = stueck.trim().trim_matches('"').trim_matches('\'').trim();
        if sauber == name_klein {
            return true;
        }
    }
    false
}

pub(super) fn c_zeilenkommentare_entfernen(zeile: &str) -> String {
    let bytes = zeile.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0_usize;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == q {
                quote = None;
            }
            i += 1;
        } else if bytes[i] == b'\'' || bytes[i] == b'"' {
            quote = Some(bytes[i]);
            i += 1;
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            return zeile[..i].to_owned();
        } else {
            i += 1;
        }
    }
    zeile.to_owned()
}

pub(super) fn xml_kommentare_entfernen_zeilenfest(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0_usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"<!--") {
            if let Some(rel_end) = text[i + 4..].find("-->") {
                for ch in text[i..i + 4 + rel_end + 3].chars() {
                    if ch == '\n' {
                        out.push('\n');
                    }
                }
                i += 4 + rel_end + 3;
            } else {
                for ch in text[i..].chars() {
                    if ch == '\n' {
                        out.push('\n');
                    }
                }
                break;
            }
        } else if let Some(ch) = text[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn finde_dart_rohe_farben(zeile: &str) -> Vec<String> {
    let mut treffer = Vec::new();
    let bytes = zeile.as_bytes();

    for funktions in ["Color.fromARGB(", "Color.fromRGBO("] {
        if let Some(pos) = zeile.find(funktions) {
            let davor_ok =
                pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric() && bytes[pos - 1] != b'_';
            if davor_ok {
                let stueck = zeile[pos..]
                    .split(')')
                    .next()
                    .map_or_else(|| funktions.to_owned(), |s| format!("{s})"));
                treffer.push(stueck);
            }
        }
    }

    let mut offset = 0_usize;
    while let Some(rel) = zeile[offset..].find("Color(0x") {
        let pos = offset + rel;
        let davor_ok =
            pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric() && bytes[pos - 1] != b'_';
        let nach = &zeile[pos + "Color(0x".len()..];
        let hex_len = nach.bytes().take_while(u8::is_ascii_hexdigit).count();
        if davor_ok && matches!(hex_len, 6 | 8) {
            treffer.push(format!("Color(0x{})", &nach[..hex_len]));
        }
        offset = pos + "Color(0x".len();
    }

    let mut coff = 0_usize;
    while let Some(rel) = zeile[coff..].find("Colors.") {
        let pos = coff + rel;
        let davor_ok =
            pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric() && bytes[pos - 1] != b'_';
        let rest = &zeile[pos + "Colors.".len()..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if davor_ok && !name.is_empty() && name != "transparent" {
            treffer.push(format!("Colors.{name}"));
        }
        coff = pos + "Colors.".len();
    }
    treffer
}

fn finde_dart_font_family(zeile: &str) -> Option<String> {
    let klein = zeile.to_ascii_lowercase();
    let pos = klein.find("fontfamily")?;
    let nach = zeile[pos + "fontfamily".len()..].trim_start();
    let nach = nach.strip_prefix(':')?.trim_start();
    let q = nach.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let innen = &nach[q.len_utf8()..];
    let ende = innen.find(q)?;
    Some(innen[..ende].to_owned())
}

fn pruefe_dart(pfad: &str, text: &str, profil: &UiProfil, befunde: &mut Vec<Befund>) {
    let ohne_block = kommentare_entfernen_zeilenfest(text);
    let mut grad_start_zeile: Option<usize> = None;
    let mut grad_puffer = String::new();
    let mut grad_zeilen_rest = 0_usize;

    for (idx, roh) in ohne_block.lines().enumerate() {
        let zeile_nr = idx + 1;
        let zeile = c_zeilenkommentare_entfernen(roh);
        let ort = format!("{pfad}:{zeile_nr}");

        for farbe in finde_dart_rohe_farben(&zeile) {
            befunde.push(Befund {
                schwere: Schwere::Error,
                kategorie: Kategorie::Style,
                regel: "raw_color".to_owned(),
                ort: ort.clone(),
                meldung: format!(
                    "Roher Farbwert `{farbe}` außerhalb der Theme-/Token-Datei; nutze Theme/ColorScheme."
                ),
            });
        }

        if let Some(font) = finde_dart_font_family(&zeile) {
            let font_klein = font.to_ascii_lowercase();
            for banned in &profil.design.banned_fonts {
                let b = banned.trim().to_ascii_lowercase();
                if !b.is_empty() && enthaelt_schriftname(&font_klein, &b) {
                    befunde.push(Befund {
                        schwere: Schwere::Warn,
                        kategorie: Kategorie::Style,
                        regel: "banned_font".to_owned(),
                        ort: ort.clone(),
                        meldung: format!("Verbotene Standard-Schrift `{banned}` in `fontFamily`."),
                    });
                }
            }
        }

        if profil.design.ban_generic_gradients {
            if grad_start_zeile.is_none() && zeile.contains("LinearGradient(") {
                grad_start_zeile = Some(zeile_nr);
                grad_puffer.clear();
                grad_zeilen_rest = 10;
            }
            if let Some(start_z) = grad_start_zeile {
                grad_puffer.push(' ');
                grad_puffer.push_str(&zeile.to_ascii_lowercase());
                let hat_ki_farbe = AI_VERLAUF_MERKMALE.iter().any(|m| grad_puffer.contains(m))
                    || FLUTTER_GRADIENT_FARBEN
                        .iter()
                        .any(|m| grad_puffer.contains(m));
                if hat_ki_farbe {
                    befunde.push(Befund {
                        schwere: Schwere::Warn,
                        kategorie: Kategorie::Style,
                        regel: "generic_gradient".to_owned(),
                        ort: format!("{pfad}:{start_z}"),
                        meldung: "Generischer KI-Farbverlauf (`LinearGradient` mit Standard-Akzentfarbe) erkannt.".to_owned(),
                    });
                    grad_start_zeile = None;
                    grad_puffer.clear();
                } else if zeile.contains(')') || grad_zeilen_rest == 0 {
                    grad_start_zeile = None;
                    grad_puffer.clear();
                } else {
                    grad_zeilen_rest -= 1;
                }
            }
        }
    }
}

fn lese_xaml_attr(zeile: &str, attr: &str) -> Option<String> {
    let bytes = zeile.as_bytes();
    let mut i = 0_usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            quote = Some(bytes[i]);
            i += 1;
            continue;
        }
        let davor_ok = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if davor_ok
            && zeile
                .get(i..i + attr.len())
                .is_some_and(|w| w.eq_ignore_ascii_case(attr))
        {
            let rest = zeile[i + attr.len()..].trim_start();
            if let Some(nach_eq) = rest.strip_prefix('=') {
                let val_start = nach_eq.trim_start();
                if let Some(q) = val_start
                    .bytes()
                    .next()
                    .filter(|&b| b == b'"' || b == b'\'')
                {
                    let innen = &val_start[1..];
                    if let Some(ende) = innen.find(q as char) {
                        return Some(innen[..ende].to_owned());
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn pruefe_xaml(pfad: &str, text: &str, profil: &UiProfil, befunde: &mut Vec<Befund>) {
    const FARB_ATTRS: [&str; 7] = [
        "Background",
        "Foreground",
        "BorderBrush",
        "Fill",
        "Stroke",
        "Color",
        "OpacityMask",
    ];
    let ohne_kommentare = xml_kommentare_entfernen_zeilenfest(text);
    let mut brush_start: Option<usize> = None;
    let mut brush_puffer = String::new();

    for (idx, zeile) in ohne_kommentare.lines().enumerate() {
        let zeile_nr = idx + 1;
        let ort = format!("{pfad}:{zeile_nr}");

        for attr in FARB_ATTRS {
            if let Some(wert) = lese_xaml_attr(zeile, attr) {
                let getrimmt = wert.trim();
                if !getrimmt.starts_with('{')
                    && let Some(farbe) = finde_rohe_farbe(getrimmt)
                {
                    befunde.push(Befund {
                        schwere: Schwere::Error,
                        kategorie: Kategorie::Style,
                        regel: "raw_color".to_owned(),
                        ort: ort.clone(),
                        meldung: format!(
                            "Roher Farbwert `{farbe}` in XAML-Attribut `{attr}`; nutze `StaticResource` / `DynamicResource`."
                        ),
                    });
                }
            }
        }

        if let Some(font) = lese_xaml_attr(zeile, "FontFamily") {
            let f_klein = font.to_ascii_lowercase();
            for banned in &profil.design.banned_fonts {
                let b = banned.trim().to_ascii_lowercase();
                if !b.is_empty() && enthaelt_schriftname(&f_klein, &b) {
                    befunde.push(Befund {
                        schwere: Schwere::Warn,
                        kategorie: Kategorie::Style,
                        regel: "banned_font".to_owned(),
                        ort: ort.clone(),
                        meldung: format!(
                            "Verbotene Standard-Schrift `{banned}` in XAML `FontFamily`."
                        ),
                    });
                }
            }
        }

        if profil.design.ban_generic_gradients {
            if brush_start.is_none() && zeile.contains("<LinearGradientBrush") {
                brush_start = Some(zeile_nr);
                brush_puffer.clear();
            }
            if let Some(start_z) = brush_start {
                brush_puffer.push(' ');
                brush_puffer.push_str(&zeile.to_ascii_lowercase());
                let hat_ki = AI_VERLAUF_MERKMALE.iter().any(|m| brush_puffer.contains(m))
                    || brush_puffer.contains("deeppurple");
                if hat_ki {
                    befunde.push(Befund {
                        schwere: Schwere::Warn,
                        kategorie: Kategorie::Style,
                        regel: "generic_gradient".to_owned(),
                        ort: format!("{pfad}:{start_z}"),
                        meldung: "Generischer KI-Farbverlauf (`LinearGradientBrush` mit Standard-Akzentfarbe) erkannt.".to_owned(),
                    });
                    brush_start = None;
                    brush_puffer.clear();
                } else if zeile.contains("</LinearGradientBrush>")
                    || (zeile.contains("/>") && zeile.contains("<LinearGradientBrush"))
                {
                    brush_start = None;
                    brush_puffer.clear();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn css_meldet_rohe_farben_verbotene_fonts_und_ki_verlaeufe_ausser_in_token_dateien() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::write(
            root.join("tokens.css"),
            ":root {\n  --bg: #ffffff;\n  --accent: #6366f1;\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("page.css"),
            "body {\n  font-family: 'Inter', sans-serif;\n  color: #112233;\n  background: linear-gradient(90deg, #6366f1, #ec4899);\n  border: 1px solid rgb(10, 20, 30);\n}\n/* #ff0000 im kommentar */\n.ok { --lokal: #abcdef; color: var(--text); }\n",
        )
        .unwrap();

        let mut profil = UiProfil::standard("tool-dense").unwrap();
        profil.design.token_files = vec!["tokens.css".to_owned()];
        profil.design.style_files = vec!["tokens.css".to_owned(), "page.css".to_owned()];

        let befunde = pruefen(&root, &profil, UiAdapter::Web).unwrap();
        assert!(
            befunde
                .iter()
                .any(|b| b.regel == "raw_color" && b.ort == "page.css:3")
        );
        assert!(
            befunde
                .iter()
                .any(|b| b.regel == "banned_font" && b.ort == "page.css:2")
        );
        assert!(
            befunde
                .iter()
                .any(|b| b.regel == "generic_gradient" && b.ort == "page.css:4")
        );
        assert!(
            befunde
                .iter()
                .any(|b| b.regel == "raw_color" && b.ort == "page.css:5")
        );
        // Kommentar + Custom-Property + tokens.css duerfen keine Treffer erzeugen.
        assert!(!befunde.iter().any(|b| b.ort.starts_with("tokens.css")));
        assert!(!befunde.iter().any(|b| b.ort == "page.css:6"));
        assert!(!befunde.iter().any(|b| b.ort == "page.css:7"));
    }

    #[test]
    fn html_erkennt_inline_styles_ausserhalb_script_und_kommentar() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::write(
            root.join("index.html"),
            "<!-- <div style=\"color:red\"> -->\n<script>const x = '<div style=\"a:b\">';</script>\n<button style=\"padding: 8px\" type=\"button\">OK</button>\n",
        )
        .unwrap();

        let mut profil = UiProfil::standard("business-clean").unwrap();
        profil.design.style_files = vec!["index.html".to_owned()];
        let befunde = pruefen(&root, &profil, UiAdapter::Web).unwrap();
        assert_eq!(befunde.len(), 1);
        assert_eq!(befunde[0].regel, "inline_style");
        assert_eq!(befunde[0].ort, "index.html:3");
    }

    #[test]
    fn dart_und_xaml_erkennen_rohe_farben_fonts_und_generische_verlaeufe() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("lib")).unwrap();
        fs::write(root.join("pubspec.yaml"), "name: demo\n").unwrap();
        fs::write(
            root.join("lib/theme.dart"),
            "const brand = Color(0xFF123456);\n",
        )
        .unwrap();
        fs::write(
            root.join("lib/home.dart"),
            "// Colors.red in comment\nfinal s = TextStyle(fontFamily: 'Inter', color: Color(0xFFABCDEF));\nfinal g = LinearGradient(\n  colors: [Colors.indigo, Colors.purple],\n);\nfinal ok = Colors.transparent;\n",
        )
        .unwrap();
        fs::write(
            root.join("lib/home_test.dart"),
            "final ignored = Colors.red;\n",
        )
        .unwrap();

        let mut profil = UiProfil::standard("tool-dense").unwrap();
        profil.design.token_files = vec!["lib/theme.dart".to_owned()];
        let befunde = pruefen(&root, &profil, UiAdapter::Flutter).unwrap();
        assert!(
            befunde
                .iter()
                .any(|b| b.regel == "banned_font" && b.ort == "lib/home.dart:2")
        );
        assert!(
            befunde
                .iter()
                .any(|b| b.regel == "raw_color" && b.ort == "lib/home.dart:2")
        );
        assert!(
            befunde
                .iter()
                .any(|b| b.regel == "generic_gradient" && b.ort == "lib/home.dart:3")
        );
        assert!(!befunde.iter().any(|b| b.ort.starts_with("lib/theme.dart")));
        assert!(
            !befunde
                .iter()
                .any(|b| b.ort.starts_with("lib/home_test.dart"))
        );
        assert!(!befunde.iter().any(|b| b.ort == "lib/home.dart:6"));

        let wpf = tempfile::tempdir().unwrap();
        let wpf_root = wpf.path().canonicalize().unwrap();
        fs::write(
            wpf_root.join("MainWindow.xaml"),
            "<Window FontFamily=\"Roboto\">\n  <Border Background=\"#112233\" BorderBrush=\"{StaticResource BorderBrush}\">\n    <Border.Background>\n      <LinearGradientBrush>\n        <GradientStop Color=\"#6366f1\" Offset=\"0\" />\n      </LinearGradientBrush>\n    </Border.Background>\n  </Border>\n</Window>\n",
        )
        .unwrap();
        let mut wpf_profil = UiProfil::standard("tool-dense").unwrap();
        wpf_profil.adapter = "wpf".to_owned();
        let wpf_befunde = pruefen(&wpf_root, &wpf_profil, UiAdapter::Wpf).unwrap();
        assert!(
            wpf_befunde
                .iter()
                .any(|b| b.regel == "banned_font" && b.ort == "MainWindow.xaml:1")
        );
        assert!(
            wpf_befunde
                .iter()
                .any(|b| b.regel == "raw_color" && b.ort == "MainWindow.xaml:2")
        );
        assert!(
            wpf_befunde
                .iter()
                .any(|b| b.regel == "generic_gradient" && b.ort == "MainWindow.xaml:4")
        );
    }
}
