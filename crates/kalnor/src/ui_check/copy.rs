//! UI-Copy-, Anti-AI-Slop- und Implementierungsleakage-Sensor.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::Value;

use super::style::{
    c_zeilenkommentare_entfernen, ist_generierte_oder_test_datei, kommentare_entfernen_zeilenfest,
    xml_kommentare_entfernen_zeilenfest,
};
use super::{
    Befund, Kategorie, Schwere, SichtbarerText, UiAdapter, UiProfil, sammle_projektdateien,
    sichere_projektdatei,
};
use crate::fehler::Fehler;

const MAX_COPY_DATEI_BYTES: u64 = 2 * 1024 * 1024;

const AI_KLISCHEES: &[&str] = &[
    "nahtlos",
    "leistungsstark",
    "revolutionär",
    "revolutionaer",
    "eintauchen",
    "entfesseln",
    "auf das nächste level",
    "auf das naechste level",
    "hier kannst du ganz einfach",
    "willkommen in deinem",
    "es ist wichtig zu beachten",
    "seamless",
    "supercharge",
    "cutting-edge",
    "revolutionize",
    "elevate your",
    "unlock the power",
    "delve into",
];

const DEV_RECHTFERTIGUNGEN: &[&str] = &[
    "bewusst schlicht",
    "bewusst weggelassen",
    "bewusst reduziert",
    "bewusst vereinfacht",
    "derzeit nicht implementiert",
    "noch nicht implementiert",
    "platzhalter für",
    "platzhalter fuer",
    "später in phase",
    "spaeter in phase",
];

const DEV_BEGRIFFE: &[&str] = &[
    "undefined",
    "nan",
    "nullreference",
    "stacktrace",
    "traceback",
    "payload",
    "endpoint",
    "fallback",
    "backend",
    "json",
    "sql",
    "cache",
    "regex",
    "symlink",
    "mutex",
    "socket",
    "exception",
    "mvp",
    "todo",
    "fixme",
    "tbd",
];

const SIE_FORMEN: &[&str] = &[
    "sie können",
    "sie koennen",
    "ihre ",
    "ihren ",
    "ihrem ",
    "ihrer ",
    "ihnen ",
    "bitte geben sie",
    "wählen sie",
    "waehlen sie",
    "klicken sie",
    "klicken sie hier",
];

const DU_FORMEN: &[&str] = &[
    "du kannst",
    "deine ",
    "deinen ",
    "deinem ",
    "deiner ",
    "dir ",
    "wähle ",
    "waehle ",
    "klicke ",
];

const TEXT_TAGS: &[&str] = &[
    "button", "a", "label", "h1", "h2", "h3", "h4", "h5", "h6", "th", "p", "option", "legend",
    "caption",
];

/// Liest statische Textquellen (HTML/JSON/Dart/ARB/XAML/RESX) aus und prueft alle sichtbaren Texte.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn eine explizit konfigurierte Textquelle ungueltig, ein Symlink
/// oder zu gross ist oder den Projektordner verlaesst.
pub fn pruefen_dateien(
    root: &Path,
    profil: &UiProfil,
    adapter: UiAdapter,
) -> Result<(Vec<SichtbarerText>, Vec<Befund>), Fehler> {
    let mut pfade = Vec::new();
    if profil.copy.source_files.is_empty() {
        let endungen: &[&str] = match adapter {
            UiAdapter::Web => &["html", "htm", "json"],
            UiAdapter::Flutter => &["dart", "arb"],
            UiAdapter::Wpf => &["xaml", "resx"],
        };
        for pfad in sammle_projektdateien(root, endungen) {
            if let Ok(rel) = pfad.strip_prefix(root) {
                let rel_s = rel.to_string_lossy().into_owned();
                if rel_s.starts_with(".kalnor/")
                    || rel_s.ends_with("ui-profile.json")
                    || rel_s.ends_with(".schema.json")
                    || ist_generierte_oder_test_datei(&rel_s)
                {
                    continue;
                }
                pfade.push((pfad.clone(), rel_s));
            }
        }
    } else {
        for rel in &profil.copy.source_files {
            if let Some(paar) = sichere_projektdatei(root, rel, MAX_COPY_DATEI_BYTES, true)? {
                pfade.push(paar);
            }
        }
    }

    let mut texte = Vec::new();
    for (pfad, rel) in pfade {
        let Ok(inhalt) = std::fs::read_to_string(&pfad) else {
            continue;
        };
        let norm = rel.trim_start_matches("./");
        let ext = pfad
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "json" => {
                if let Ok(wert) = serde_json::from_str::<Value>(&inhalt) {
                    extrahiere_json_texte(norm, "", &wert, &mut texte);
                }
            }
            "arb" => {
                if let Ok(wert) = serde_json::from_str::<Value>(&inhalt) {
                    extrahiere_arb_texte(norm, &wert, &mut texte);
                }
            }
            "html" | "htm" => extrahiere_html_texte(norm, &inhalt, &mut texte),
            "dart" => extrahiere_dart_texte(norm, &inhalt, &mut texte),
            "xaml" => extrahiere_xaml_texte(norm, &inhalt, &mut texte),
            "resx" => extrahiere_resx_texte(norm, &inhalt, &mut texte),
            _ => {}
        }
    }
    let befunde = pruefe_texte(&texte, profil);
    Ok((texte, befunde))
}

/// Prueft bereits extrahierte UI-Texte gegen AI-Slop, Dev-Leakage, Verbotsliste,
/// Anredeform, Buttonlaenge und Control-Emojis.
pub fn pruefe_texte(texte: &[SichtbarerText], profil: &UiProfil) -> Vec<Befund> {
    let allow: BTreeSet<String> = profil
        .copy
        .allow_terms
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    let mut befunde = Vec::new();

    for eintrag in texte {
        let sauber = eintrag.text.trim();
        if sauber.is_empty() {
            continue;
        }
        let klein = sauber.to_lowercase();
        pruefe_klischees_und_leakage(eintrag, sauber, &klein, profil, &allow, &mut befunde);
        pruefe_verbote_und_anrede(eintrag, sauber, &klein, profil, &mut befunde);
        pruefe_button_und_emoji(eintrag, sauber, profil, &mut befunde);
    }

    befunde
}

fn pruefe_klischees_und_leakage(
    eintrag: &SichtbarerText,
    sauber: &str,
    klein: &str,
    profil: &UiProfil,
    allow: &BTreeSet<String>,
    befunde: &mut Vec<Befund>,
) {
    if profil.copy.ban_ai_cliches {
        for klischee in AI_KLISCHEES {
            if hat_wortphrase(klein, klischee) {
                befunde.push(Befund {
                    schwere: Schwere::Warn,
                    kategorie: Kategorie::Copy,
                    regel: "ai_cliche".to_owned(),
                    ort: eintrag.ort.clone(),
                    meldung: format!(
                        "Typische KI-Floskel `{klischee}` in `{}`.",
                        kuerze(sauber, 80)
                    ),
                });
            }
        }
    }

    if profil.copy.ban_dev_leakage {
        for phrasen in DEV_RECHTFERTIGUNGEN {
            if klein.contains(phrasen) {
                befunde.push(Befund {
                    schwere: Schwere::Error,
                    kategorie: Kategorie::Copy,
                    regel: "dev_leakage".to_owned(),
                    ort: eintrag.ort.clone(),
                    meldung: format!(
                        "Design-/Entscheidungsrechtfertigung `{phrasen}` gehoert nicht ins UI (`{}`).",
                        kuerze(sauber, 80)
                    ),
                });
            }
        }
        if let Some(kuerzel) = finde_phasen_kuerzel(sauber, allow) {
            befunde.push(Befund {
                schwere: Schwere::Error,
                kategorie: Kategorie::Copy,
                regel: "dev_leakage".to_owned(),
                ort: eintrag.ort.clone(),
                meldung: format!(
                    "Internes Kuerzel `{kuerzel}` gehoert nicht in sichtbaren UI-Text (`{}`).",
                    kuerze(sauber, 80)
                ),
            });
        }
        for begriff in DEV_BEGRIFFE {
            if !allow.contains(*begriff) && hat_wortphrase(klein, begriff) {
                befunde.push(Befund {
                    schwere: Schwere::Error,
                    kategorie: Kategorie::Copy,
                    regel: "dev_leakage".to_owned(),
                    ort: eintrag.ort.clone(),
                    meldung: format!(
                        "Entwickler-/Technikbegriff `{begriff}` im sichtbaren UI-Text (`{}`).",
                        kuerze(sauber, 80)
                    ),
                });
            }
        }
    }
}

fn pruefe_verbote_und_anrede(
    eintrag: &SichtbarerText,
    sauber: &str,
    klein: &str,
    profil: &UiProfil,
    befunde: &mut Vec<Befund>,
) {
    for verbot in &profil.copy.forbidden_terms {
        let v_sauber = verbot.trim();
        if v_sauber.is_empty() {
            continue;
        }
        let v_klein = v_sauber.to_lowercase();
        if hat_wortphrase(klein, &v_klein) {
            befunde.push(Befund {
                schwere: Schwere::Error,
                kategorie: Kategorie::Copy,
                regel: "forbidden_term".to_owned(),
                ort: eintrag.ort.clone(),
                meldung: format!(
                    "Verbotener Begriff `{v_sauber}` im UI-Text (`{}`).",
                    kuerze(sauber, 80)
                ),
            });
        }
    }

    match profil.address_form.as_str() {
        "du" => {
            for sie in SIE_FORMEN {
                if hat_wortphrase(klein, sie.trim()) {
                    befunde.push(Befund {
                        schwere: Schwere::Warn,
                        kategorie: Kategorie::Copy,
                        regel: "address_form_mismatch".to_owned(),
                        ort: eintrag.ort.clone(),
                        meldung: format!(
                            "Anrede-Bruch: `{}` passt nicht zum vereinbarten `du` (`{}`).",
                            sie.trim(),
                            kuerze(sauber, 80)
                        ),
                    });
                }
            }
        }
        "sie" => {
            for du in DU_FORMEN {
                if hat_wortphrase(klein, du.trim()) {
                    befunde.push(Befund {
                        schwere: Schwere::Warn,
                        kategorie: Kategorie::Copy,
                        regel: "address_form_mismatch".to_owned(),
                        ort: eintrag.ort.clone(),
                        meldung: format!(
                            "Anrede-Bruch: `{}` passt nicht zum vereinbarten `sie` (`{}`).",
                            du.trim(),
                            kuerze(sauber, 80)
                        ),
                    });
                }
            }
        }
        _ => {}
    }
}

fn pruefe_button_und_emoji(
    eintrag: &SichtbarerText,
    sauber: &str,
    profil: &UiProfil,
    befunde: &mut Vec<Befund>,
) {
    let ist_button = eintrag.rolle == "button" || eintrag.rolle == "tab";
    if ist_button {
        let zeichen = sauber.chars().count();
        let woerter = sauber.split_whitespace().count();
        if zeichen > profil.copy.max_button_chars || woerter > profil.copy.max_button_words {
            befunde.push(Befund {
                schwere: Schwere::Warn,
                kategorie: Kategorie::Copy,
                regel: "button_too_long".to_owned(),
                ort: eintrag.ort.clone(),
                meldung: format!(
                    "Button-/Tab-Text zu lang ({zeichen} Zeichen, {woerter} Woerter; Grenze {}/{}): `{}`.",
                    profil.copy.max_button_chars,
                    profil.copy.max_button_words,
                    kuerze(sauber, 80)
                ),
            });
        }
    }

    let ist_control = matches!(eintrag.rolle.as_str(), "button" | "tab" | "th" | "label");
    if profil.copy.ban_emojis_in_controls
        && ist_control
        && enthaelt_control_emoji_oder_pfeil(sauber)
    {
        befunde.push(Befund {
            schwere: Schwere::Error,
            kategorie: Kategorie::Copy,
            regel: "emoji_in_control".to_owned(),
            ort: eintrag.ort.clone(),
            meldung: format!(
                "Dekoratives Emoji oder KI-Pfeil in Kontrollelement `{}` nicht erlaubt (`{}`).",
                eintrag.rolle,
                kuerze(sauber, 80)
            ),
        });
    }
}

fn extrahiere_json_texte(
    pfad: &str,
    zeiger: &str,
    wert: &Value,
    ausgabe: &mut Vec<SichtbarerText>,
) {
    match wert {
        Value::String(s) => {
            let sauber = bereinige_ws(s);
            if !sauber.is_empty() {
                ausgabe.push(SichtbarerText {
                    rolle: "copy".to_owned(),
                    ort: if zeiger.is_empty() {
                        pfad.to_owned()
                    } else {
                        format!("{pfad}#{zeiger}")
                    },
                    text: sauber,
                });
            }
        }
        Value::Array(arr) => {
            for (idx, e) in arr.iter().enumerate() {
                extrahiere_json_texte(pfad, &format!("{zeiger}/{idx}"), e, ausgabe);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                extrahiere_json_texte(pfad, &format!("{zeiger}/{k}"), v, ausgabe);
            }
        }
        _ => {}
    }
}

fn extrahiere_html_texte(pfad: &str, html: &str, ausgabe: &mut Vec<SichtbarerText>) {
    let mut stapel: Vec<(String, String, usize, String)> = Vec::new();
    let mut svg_tiefe = 0_usize;
    let bytes = html.as_bytes();
    let mut i = 0_usize;

    while i < bytes.len() {
        if bytes[i..].starts_with(b"<!--") {
            if let Some(pos) = html[i + 4..].find("-->") {
                i = i + 4 + pos + 3;
                continue;
            }
            break;
        }
        if bytes[i] == b'<' {
            let tag_start = i + 1;
            let Some(gt) = finde_tag_ende(bytes, tag_start) else {
                break;
            };
            let roh = &html[tag_start..gt];
            let getrimmt = roh.trim();
            if let Some(rest) = getrimmt.strip_prefix('/') {
                schliesse_html_tag(pfad, rest, &mut svg_tiefe, &mut stapel, ausgabe);
                i = gt + 1;
                continue;
            }
            let zeile = 1 + html[..i].bytes().filter(|&b| b == b'\n').count();
            i = verarbeite_html_start_tag(
                pfad,
                html,
                bytes,
                gt,
                roh,
                getrimmt,
                zeile,
                &mut svg_tiefe,
                &mut stapel,
                ausgabe,
            );
        } else {
            let text_start = i;
            while i < bytes.len() && bytes[i] != b'<' {
                i += 1;
            }
            if svg_tiefe == 0
                && let Some((_, _, _, ziel)) = stapel.last_mut()
            {
                ziel.push_str(&html[text_start..i]);
                ziel.push(' ');
            }
        }
    }
}

fn schliesse_html_tag(
    pfad: &str,
    rest: &str,
    svg_tiefe: &mut usize,
    stapel: &mut Vec<(String, String, usize, String)>,
    ausgabe: &mut Vec<SichtbarerText>,
) {
    let name = rest
        .split(|c: char| c.is_ascii_whitespace())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if name == "svg" {
        *svg_tiefe = svg_tiefe.saturating_sub(1);
    } else if *svg_tiefe == 0
        && let Some(pos) = stapel.iter().rposition(|(tag, _, _, _)| *tag == name)
    {
        let (_tag, rolle, zeile, gesammelt) = stapel.remove(pos);
        let sauber = bereinige_ws(&dekodiere_entitaeten(&gesammelt));
        if !sauber.is_empty() {
            ausgabe.push(SichtbarerText {
                rolle,
                ort: format!("{pfad}:{zeile}"),
                text: sauber,
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn verarbeite_html_start_tag(
    pfad: &str,
    html: &str,
    bytes: &[u8],
    gt: usize,
    roh: &str,
    getrimmt: &str,
    zeile: usize,
    svg_tiefe: &mut usize,
    stapel: &mut Vec<(String, String, usize, String)>,
    ausgabe: &mut Vec<SichtbarerText>,
) -> usize {
    let selbstschliessend = getrimmt.ends_with('/');
    let name = getrimmt
        .split(|c: char| c.is_ascii_whitespace() || c == '/')
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_ascii_lowercase();

    if name == "script" || name == "style" || name == "noscript" {
        let ende_tag = format!("</{name}");
        let klein_rest = html[gt + 1..].to_ascii_lowercase();
        if let Some(c_pos) = klein_rest.find(&ende_tag)
            && let Some(ende_gt) = finde_tag_ende(bytes, gt + 1 + c_pos + ende_tag.len())
        {
            return ende_gt + 1;
        }
        return gt + 1;
    }
    if name == "svg" {
        if !selbstschliessend {
            *svg_tiefe += 1;
        }
        return gt + 1;
    }

    if *svg_tiefe == 0 {
        for (attr, attr_rolle) in [
            ("placeholder", "placeholder"),
            ("title", "title"),
            ("aria-label", "aria-label"),
        ] {
            if let Some(val) = lese_attribut(roh, attr) {
                let sauber = bereinige_ws(&dekodiere_entitaeten(&val));
                if !sauber.is_empty() {
                    ausgabe.push(SichtbarerText {
                        rolle: attr_rolle.to_owned(),
                        ort: format!("{pfad}:{zeile}"),
                        text: sauber,
                    });
                }
            }
        }
        if !selbstschliessend && TEXT_TAGS.contains(&name.as_str()) {
            let effektive_rolle = if name == "button"
                && lese_attribut(roh, "role").is_some_and(|r| r.eq_ignore_ascii_case("tab"))
            {
                "tab".to_owned()
            } else {
                match name.as_str() {
                    "a" => "link".to_owned(),
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "heading".to_owned(),
                    "p" => "paragraph".to_owned(),
                    other => other.to_owned(),
                }
            };
            stapel.push((name, effektive_rolle, zeile, String::new()));
        }
    }
    gt + 1
}

fn finde_tag_ende(bytes: &[u8], ab: usize) -> Option<usize> {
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

fn lese_attribut(tag_inhalt: &str, name: &str) -> Option<String> {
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
        if davor_ok
            && tag_inhalt
                .get(i..i + name.len())
                .is_some_and(|w| w.eq_ignore_ascii_case(name))
        {
            let rest = tag_inhalt[i + name.len()..].trim_start();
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

fn dekodiere_entitaeten(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

fn bereinige_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn kuerze(text: &str, max_zeichen: usize) -> String {
    let mut out = String::new();
    for (i, ch) in text.chars().enumerate() {
        if i >= max_zeichen {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

fn hat_wortphrase(text_klein: &str, phrase_klein: &str) -> bool {
    if phrase_klein.is_empty() {
        return false;
    }
    let mut offset = 0_usize;
    while let Some(pos) = text_klein[offset..].find(phrase_klein) {
        let abs_pos = offset + pos;
        let ende = abs_pos + phrase_klein.len();
        let links_ok = text_klein[..abs_pos]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        let rechts_ok = text_klein[ende..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        if links_ok && rechts_ok {
            return true;
        }
        offset = abs_pos + phrase_klein.chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn finde_phasen_kuerzel(text: &str, allow: &BTreeSet<String>) -> Option<String> {
    let klein = text.to_lowercase();
    for wort in text.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_') {
        let sauber = wort.trim();
        let mut chars = sauber.chars();
        if matches!(chars.next(), Some('R' | 'r')) {
            let rest: String = chars.take_while(|c| c.is_ascii_digit()).collect();
            if rest.len() == 2 && sauber.len() == 3 && !allow.contains(&sauber.to_lowercase()) {
                return Some(sauber.to_owned());
            }
        }
    }
    for muster in ["phase ", "paket "] {
        if let Some(pos) = klein.find(muster) {
            let nach = klein[pos + muster.len()..].trim_start();
            if nach.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                let ziffern: String = nach.chars().take_while(|c| c.is_alphanumeric()).collect();
                let kandidat = format!("{}{ziffern}", muster.trim());
                if !allow.contains(&kandidat.to_lowercase()) {
                    return Some(format!(
                        "{} {ziffern}",
                        if muster.starts_with("phase") {
                            "Phase"
                        } else {
                            "Paket"
                        }
                    ));
                }
            }
        }
    }
    None
}

fn enthaelt_control_emoji_oder_pfeil(text: &str) -> bool {
    text.chars()
        .any(|ch| matches!(ch as u32, 0x1F300..=0x1FAFF | 0x2600..=0x27BF) || ch == '→')
}

fn extrahiere_arb_texte(pfad: &str, wert: &Value, ausgabe: &mut Vec<SichtbarerText>) {
    let Some(map) = wert.as_object() else {
        return;
    };
    for (k, v) in map {
        if k.starts_with('@') {
            continue;
        }
        if let Some(s) = v.as_str() {
            let sauber = bereinige_ws(s);
            if !sauber.is_empty() {
                ausgabe.push(SichtbarerText {
                    rolle: "copy".to_owned(),
                    ort: format!("{pfad}#/{k}"),
                    text: sauber,
                });
            }
        }
    }
}

fn lese_dart_string_nach_kuerzel(rest: &str) -> Option<String> {
    let getrimmt = rest.trim_start();
    let q = getrimmt
        .chars()
        .next()
        .filter(|c| *c == '\'' || *c == '"')?;
    let chars = getrimmt[q.len_utf8()..].chars();
    let mut out = String::new();
    let mut escape = false;
    for c in chars {
        if escape {
            match c {
                'n' => out.push(' '),
                't' => out.push(' '),
                '\\' | '\'' | '"' | '$' => out.push(c),
                andere => out.push(andere),
            }
            escape = false;
            continue;
        }
        if c == '\\' {
            escape = true;
            continue;
        }
        if c == q {
            let sauber = bereinige_ws(&out);
            if sauber.is_empty()
                || sauber.contains('$')
                || sauber.starts_with("http://")
                || sauber.starts_with("https://")
                || sauber.starts_with("assets/")
                || (sauber.starts_with('/') && !sauber.contains(' '))
            {
                return None;
            }
            return Some(sauber);
        }
        out.push(c);
    }
    None
}

fn extrahiere_dart_texte(pfad: &str, dart: &str, ausgabe: &mut Vec<SichtbarerText>) {
    const BUTTON_WIDGETS: [&str; 5] = [
        "ElevatedButton",
        "FilledButton",
        "OutlinedButton",
        "TextButton",
        "FloatingActionButton",
    ];
    let ohne_block = kommentare_entfernen_zeilenfest(dart);
    let mut button_kontext_rest = 0_usize;

    for (idx, roh) in ohne_block.lines().enumerate() {
        let zeile_nr = idx + 1;
        let zeile = c_zeilenkommentare_entfernen(roh);
        if BUTTON_WIDGETS.iter().any(|w| zeile.contains(w)) {
            button_kontext_rest = 4;
        } else {
            button_kontext_rest = button_kontext_rest.saturating_sub(1);
        }
        let ort = format!("{pfad}:{zeile_nr}");

        let mut offset = 0_usize;
        while let Some(rel) = zeile[offset..].find("Text(") {
            let pos = offset + rel;
            let davor_ok = pos == 0
                || !zeile.as_bytes()[pos - 1].is_ascii_alphanumeric()
                    && zeile.as_bytes()[pos - 1] != b'_';
            if davor_ok
                && let Some(text) = lese_dart_string_nach_kuerzel(&zeile[pos + "Text(".len()..])
            {
                let rolle = if button_kontext_rest > 0 {
                    "button"
                } else {
                    "copy"
                };
                ausgabe.push(SichtbarerText {
                    rolle: rolle.to_owned(),
                    ort: ort.clone(),
                    text,
                });
            }
            offset = pos + "Text(".len();
        }

        if let Some(pos) = zeile.find("Tooltip(") {
            let davor_ok = pos == 0
                || !zeile.as_bytes()[pos - 1].is_ascii_alphanumeric()
                    && zeile.as_bytes()[pos - 1] != b'_';
            if davor_ok
                && let Some(mpos) = zeile[pos..].find("message:")
                && let Some(text) =
                    lese_dart_string_nach_kuerzel(&zeile[pos + mpos + "message:".len()..])
            {
                ausgabe.push(SichtbarerText {
                    rolle: "label".to_owned(),
                    ort: ort.clone(),
                    text,
                });
            }
        }

        for key in ["labelText:", "hintText:", "helperText:"] {
            if let Some(pos) = zeile.find(key)
                && let Some(text) = lese_dart_string_nach_kuerzel(&zeile[pos + key.len()..])
            {
                ausgabe.push(SichtbarerText {
                    rolle: "label".to_owned(),
                    ort: ort.clone(),
                    text,
                });
            }
        }
    }
}

fn extrahiere_xaml_texte(pfad: &str, xaml: &str, ausgabe: &mut Vec<SichtbarerText>) {
    const ATTRS: [&str; 6] = [
        "Content",
        "Text",
        "Header",
        "Title",
        "ToolTip",
        "PlaceholderText",
    ];
    let bereinigt = xml_kommentare_entfernen_zeilenfest(xaml);
    let bytes = bereinigt.as_bytes();
    let mut i = 0_usize;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            let tag_start = i + 1;
            let Some(gt) = finde_tag_ende(bytes, tag_start) else {
                break;
            };
            let roh = bereinigt[tag_start..gt].trim();
            if roh.starts_with('/') || roh.starts_with('?') || roh.starts_with('!') {
                i = gt + 1;
                continue;
            }
            let tag_voll = roh
                .split(|c: char| c.is_ascii_whitespace() || c == '/')
                .find(|s| !s.is_empty())
                .unwrap_or("");
            let tag = tag_voll
                .rsplit(':')
                .next()
                .unwrap_or(tag_voll)
                .to_ascii_lowercase();
            let zeile = 1 + bereinigt[..i].bytes().filter(|&b| b == b'\n').count();
            let basis_rolle = match tag.as_str() {
                "button" | "togglebutton" | "repeatbutton" | "tabitem" | "menuitem" => "button",
                "label" | "textblock" => "label",
                "window" | "groupbox" => "heading",
                _ => "copy",
            };

            for attr in ATTRS {
                if let Some(val) = lese_attribut(roh, attr) {
                    let sauber = bereinige_ws(&dekodiere_entitaeten(&val));
                    if !sauber.is_empty() && !sauber.starts_with('{') {
                        let rolle = if attr.eq_ignore_ascii_case("ToolTip") {
                            "label"
                        } else {
                            basis_rolle
                        };
                        ausgabe.push(SichtbarerText {
                            rolle: rolle.to_owned(),
                            ort: format!("{pfad}:{zeile}"),
                            text: sauber,
                        });
                    }
                }
            }
            i = gt + 1;
        } else {
            i += 1;
        }
    }
}

fn extrahiere_resx_texte(pfad: &str, resx: &str, ausgabe: &mut Vec<SichtbarerText>) {
    let bereinigt = xml_kommentare_entfernen_zeilenfest(resx);
    let mut offset = 0_usize;
    while let Some(rel_data) = bereinigt[offset..].find("<data") {
        let data_start = offset + rel_data;
        let Some(gt) = finde_tag_ende(bereinigt.as_bytes(), data_start + 5) else {
            break;
        };
        let header = &bereinigt[data_start + 5..gt];
        let name = lese_attribut(header, "name").unwrap_or_else(|| "item".to_owned());
        let nach_data = &bereinigt[gt + 1..];
        let Some(end_data_rel) = nach_data.find("</data>") else {
            break;
        };
        let innen = &nach_data[..end_data_rel];
        if let Some(v_start) = innen.find("<value>")
            && let Some(v_end) = innen[v_start + 7..].find("</value>")
        {
            let wert = &innen[v_start + 7..v_start + 7 + v_end];
            let sauber = bereinige_ws(&dekodiere_entitaeten(wert));
            if !sauber.is_empty() {
                let zeile = 1 + bereinigt[..data_start]
                    .bytes()
                    .filter(|&b| b == b'\n')
                    .count();
                ausgabe.push(SichtbarerText {
                    rolle: "copy".to_owned(),
                    ort: format!("{pfad}:{zeile}#{name}"),
                    text: sauber,
                });
            }
        }
        offset = gt + 1 + end_data_rel + "</data>".len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_sensor_erkennt_klischees_leaks_anrede_laenge_und_emojis() {
        let mut profil = UiProfil::standard("tool-dense").unwrap();
        profil.address_form = "du".to_owned();
        profil.copy.allow_terms = vec!["JSON".to_owned()];
        profil.copy.forbidden_terms = vec!["Gilded Seed".to_owned()];

        let texte = vec![
            SichtbarerText {
                rolle: "paragraph".to_owned(),
                ort: "index.html:10".to_owned(),
                text: "Hier kannst du ganz einfach nahtlos arbeiten. Bitte geben Sie den Wert ein."
                    .to_owned(),
            },
            SichtbarerText {
                rolle: "paragraph".to_owned(),
                ort: "index.html:12".to_owned(),
                text: "Dieses Fenster ist bewusst schlicht gehalten und wird in Phase 2 per Fallback im Backend als JSON ergänzt."
                    .to_owned(),
            },
            SichtbarerText {
                rolle: "button".to_owned(),
                ort: "index.html:14".to_owned(),
                text: "🚀 Reise jetzt mit diesem extrem langen Überlängenbutton sofort starten →"
                    .to_owned(),
            },
            SichtbarerText {
                rolle: "label".to_owned(),
                ort: "i18n.json#/meta".to_owned(),
                text: "R21 Prüfung und Gilded Seed".to_owned(),
            },
        ];

        let befunde = pruefe_texte(&texte, &profil);
        assert!(
            befunde
                .iter()
                .any(|b| b.regel == "ai_cliche" && b.meldung.contains("nahtlos"))
        );
        assert!(
            befunde.iter().any(
                |b| b.regel == "address_form_mismatch" && b.meldung.contains("bitte geben sie")
            )
        );
        assert!(
            befunde
                .iter()
                .any(|b| b.regel == "dev_leakage" && b.meldung.contains("bewusst schlicht"))
        );
        assert!(
            befunde
                .iter()
                .any(|b| b.regel == "dev_leakage" && b.meldung.contains("Phase 2"))
        );
        assert!(
            befunde
                .iter()
                .any(|b| b.regel == "dev_leakage" && b.meldung.contains("fallback"))
        );
        // JSON steht in allow_terms -> kein Treffer fuer "json".
        assert!(
            !befunde
                .iter()
                .any(|b| b.regel == "dev_leakage" && b.meldung.contains("`json`"))
        );
        assert!(befunde.iter().any(|b| b.regel == "button_too_long"));
        assert!(befunde.iter().any(|b| b.regel == "emoji_in_control"));
        assert!(
            befunde
                .iter()
                .any(|b| b.regel == "dev_leakage" && b.meldung.contains("R21"))
        );
        assert!(
            befunde
                .iter()
                .any(|b| b.regel == "forbidden_term" && b.meldung.contains("Gilded Seed"))
        );
    }

    #[test]
    fn html_extraktor_ignoriert_svg_script_und_liest_controls_mit_umlauten() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::write(
            root.join("seite.html"),
            r#"<!doctype html>
<html>
<head><style>.x { color: red; }</style></head>
<body>
  <script>const s = "<button>Ignorieren</button>";</script>
  <button type="button" title="Änderung prüfen"><svg><title>Icon</title></svg> Speichern</button>
  <input placeholder="Suchen &amp; filtern">
</body>
</html>"#,
        )
        .unwrap();

        let mut profil = UiProfil::standard("tool-dense").unwrap();
        profil.copy.source_files = vec!["seite.html".to_owned()];
        let (texte, _) = pruefen_dateien(&root, &profil, UiAdapter::Web).unwrap();
        assert!(
            texte
                .iter()
                .any(|t| t.rolle == "button" && t.text == "Speichern")
        );
        assert!(
            texte
                .iter()
                .any(|t| t.rolle == "title" && t.text == "Änderung prüfen")
        );
        assert!(
            texte
                .iter()
                .any(|t| t.rolle == "placeholder" && t.text == "Suchen & filtern")
        );
        assert!(!texte.iter().any(|t| t.text.contains("Ignorieren")));
        assert!(!texte.iter().any(|t| t.text == "Icon"));
    }

    #[test]
    fn flutter_und_wpf_copy_extraktoren_erkennen_controls_arb_und_resx() {
        let fl = tempfile::tempdir().unwrap();
        let fl_root = fl.path().canonicalize().unwrap();
        std::fs::create_dir_all(fl_root.join("lib")).unwrap();
        std::fs::create_dir_all(fl_root.join("l10n")).unwrap();
        std::fs::write(fl_root.join("pubspec.yaml"), "name: demo\n").unwrap();
        std::fs::write(
            fl_root.join("lib/home.dart"),
            "ElevatedButton(\n  onPressed: () {},\n  child: const Text('🚀 Speichern Phase 2'),\n);\nconst a = Tooltip(message: 'Bitte geben Sie den Namen ein');\nconst b = Text('Wert $x');\n",
        )
        .unwrap();
        std::fs::write(
            fl_root.join("l10n/app_de.arb"),
            r#"{"title":"Nahtlos im Backend","@title":{"description":"Phase 2 Dev Note"}}"#,
        )
        .unwrap();
        let profil = UiProfil::standard("tool-dense").unwrap();
        let (fl_texte, fl_befunde) =
            pruefen_dateien(&fl_root, &profil, UiAdapter::Flutter).unwrap();
        assert!(
            fl_texte
                .iter()
                .any(|t| t.rolle == "button" && t.text.contains("Speichern"))
        );
        assert!(!fl_texte.iter().any(|t| t.text.contains("$x")));
        assert!(!fl_texte.iter().any(|t| t.text.contains("Phase 2 Dev Note")));
        assert!(fl_befunde.iter().any(|b| b.regel == "emoji_in_control"));
        assert!(fl_befunde.iter().any(|b| b.regel == "dev_leakage"));
        assert!(fl_befunde.iter().any(|b| b.regel == "ai_cliche"));
        assert!(
            fl_befunde
                .iter()
                .any(|b| b.regel == "address_form_mismatch")
        );

        let wpf = tempfile::tempdir().unwrap();
        let wpf_root = wpf.path().canonicalize().unwrap();
        std::fs::write(
            wpf_root.join("MainWindow.xaml"),
            "<Window Title=\"Hauptfenster\">\n  <Button Content=\"🚀 Aktion mit sehr langem Übertext im Button\" />\n  <TextBlock Text=\"{Binding StatusText}\" />\n</Window>\n",
        )
        .unwrap();
        std::fs::write(
            wpf_root.join("Strings.resx"),
            "<root><data name=\"Hint\"><value>Fallback im Backend</value></data></root>",
        )
        .unwrap();
        let (wpf_texte, wpf_befunde) = pruefen_dateien(&wpf_root, &profil, UiAdapter::Wpf).unwrap();
        assert!(
            wpf_texte
                .iter()
                .any(|t| t.rolle == "button" && t.text.contains("Übertext"))
        );
        assert!(
            !wpf_texte
                .iter()
                .any(|t| t.text.contains("Binding StatusText"))
        );
        assert!(wpf_befunde.iter().any(|b| b.regel == "button_too_long"));
        assert!(wpf_befunde.iter().any(|b| b.regel == "emoji_in_control"));
        assert!(wpf_befunde.iter().any(|b| b.regel == "dev_leakage"));
    }
}
