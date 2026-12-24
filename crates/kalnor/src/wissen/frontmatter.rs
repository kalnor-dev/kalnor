//! Parsing und Validierung von YAML-Frontmatter, Tags, Wiki-Links und Konflikten.
//!
//! Prueft Pflichtfelder, erlaubte Typen/Status sowie ISO-Datumsangaben ohne
//! externe YAML-Bibliothek.

use std::collections::BTreeMap;

use time::{Date, Month};

use super::{ERLAUBTE_STATUS, ERLAUBTE_TYPEN, PFLICHTFELDER};

/// Parst den Frontmatter-Block (`---` am Dateianfang) wie `fmlib.parse`.
#[must_use]
pub fn parse_frontmatter(text: &str) -> BTreeMap<String, String> {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return BTreeMap::new();
    };
    let mut block_ende = None;
    let mut pos = 0;
    for zeile in rest.split_inclusive('\n') {
        if zeile.trim_end_matches(['\r', '\n']) == "---" {
            block_ende = Some(pos);
            break;
        }
        pos += zeile.len();
    }
    let Some(ende) = block_ende else {
        return BTreeMap::new();
    };

    let mut fm = BTreeMap::new();
    let mut aktuell_key = false;
    for roh in rest[..ende].lines() {
        if (roh.starts_with("  ") || roh.starts_with('\t') || roh.starts_with("- ")) && aktuell_key
        {
            continue;
        }
        if let Some((k, v)) = roh.split_once(':') {
            let key = k.trim();
            if !key.is_empty() {
                let wert = v.trim().trim_matches('"').to_owned();
                fm.insert(key.to_owned(), wert);
                aktuell_key = true;
            }
        }
    }
    fm
}

pub(super) fn ohne_frontmatter(text: &str) -> &str {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return text;
    };
    let mut pos = 0;
    for zeile in rest.split_inclusive('\n') {
        if zeile.trim_end_matches(['\r', '\n']) == "---" {
            return &rest[pos + zeile.len()..];
        }
        pos += zeile.len();
    }
    text
}

pub(super) fn parse_tags(text: &str) -> Vec<String> {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return Vec::new();
    };
    let mut tags = Vec::new();
    let mut in_tags = false;
    for zeile in rest.lines() {
        if zeile.trim_end() == "---" {
            break;
        }
        if in_tags {
            let t = zeile.trim_start();
            if zeile.starts_with([' ', '\t']) || t.starts_with('-') {
                if let Some(eintrag) = t.strip_prefix('-') {
                    let sauber = eintrag.trim().trim_matches(['"', '\'']).trim();
                    if !sauber.is_empty() {
                        tags.push(sauber.to_owned());
                    }
                }
                continue;
            }
            in_tags = false;
        }
        if let Some((k, v)) = zeile.split_once(':')
            && k.trim() == "tags"
        {
            let wert = v.trim();
            if let Some(innen) = wert.strip_prefix('[') {
                for teil in innen.trim_end_matches(']').split(',') {
                    let sauber = teil.trim().trim_matches(['"', '\'']).trim();
                    if !sauber.is_empty() {
                        tags.push(sauber.to_owned());
                    }
                }
            } else if wert.is_empty() {
                in_tags = true;
            }
        }
    }
    tags
}

fn gueltiges_projekt(wert: &str) -> bool {
    let b = wert.as_bytes();
    (1..=64).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-')
        })
}

pub(super) fn iso_datum_gueltig(text: &str) -> bool {
    let teile: Vec<&str> = text.split('-').collect();
    if teile.len() != 3 || teile[0].len() != 4 || teile[1].len() != 2 || teile[2].len() != 2 {
        return false;
    }
    let (Ok(j), Ok(m), Ok(t)) = (
        teile[0].parse::<i32>(),
        teile[1].parse::<u8>(),
        teile[2].parse::<u8>(),
    ) else {
        return false;
    };
    Month::try_from(m)
        .ok()
        .and_then(|monat| Date::from_calendar_date(j, monat, t).ok())
        .is_some()
}

/// Validiert ein Frontmatter-Dict gegen `_meta/frontmatter-schema.md`.
#[must_use]
pub fn validiere_frontmatter(fm: &BTreeMap<String, String>) -> Vec<String> {
    if fm.is_empty() {
        return vec!["missing frontmatter".to_owned()];
    }
    let mut errs = Vec::new();
    for feld in PFLICHTFELDER {
        if fm.get(feld).is_none_or(String::is_empty) {
            errs.push(format!("missing required field: {feld}"));
        }
    }
    if let Some(t) = fm.get("type").filter(|v| !v.is_empty())
        && !ERLAUBTE_TYPEN.contains(&t.as_str())
    {
        errs.push(format!("invalid type: {t}"));
    }
    if let Some(s) = fm.get("status").filter(|v| !v.is_empty())
        && !ERLAUBTE_STATUS.contains(&s.as_str())
    {
        errs.push(format!("invalid status: {s}"));
    }
    if let Some(p) = fm.get("projekt").filter(|v| !v.is_empty())
        && !gueltiges_projekt(p)
    {
        errs.push(format!("invalid project: {p}"));
    }
    for feld in ["created", "updated", "stale_after"] {
        if let Some(d) = fm.get(feld).filter(|v| !v.is_empty())
            && !iso_datum_gueltig(d)
        {
            errs.push(format!("{feld} is not a valid date: {d}"));
        }
    }
    errs
}

/// Extrahiert alle `[[Wiki-Links]]` (ohne `#abschnitt` und `|alias`).
#[must_use]
pub fn wiki_links(text: &str) -> Vec<String> {
    let mut ziele = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("[[") {
        let nach = &rest[start + 2..];
        let Some(ende) = nach.find("]]") else {
            break;
        };
        let innen = &nach[..ende];
        if !innen.contains('[') && !innen.contains('\n') {
            let ohne_alias = innen.split('|').next().unwrap_or("");
            let ohne_anker = ohne_alias.split('#').next().unwrap_or("").trim();
            if !ohne_anker.is_empty() {
                ziele.push(ohne_anker.to_owned());
            }
        }
        rest = &nach[ende + 2..];
    }
    ziele
}

/// Zaehlt Zeilen, die einen offenen `> KONFLIKT`-Block beginnen.
#[must_use]
pub fn offene_konflikte(text: &str) -> usize {
    text.lines()
        .filter(|zeile| {
            let Some(rest) = zeile.strip_prefix("> KONFLIKT") else {
                return false;
            };
            rest.is_empty() || rest.starts_with(':') || rest.starts_with(char::is_whitespace)
        })
        .count()
}
