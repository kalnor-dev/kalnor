//! Parsing und Validierung von YAML-Frontmatter, Tags, Wiki-Links und Konflikten.
//!
//! Prueft Pflichtfelder, erlaubte Typen/Status sowie ISO-Datumsangaben ohne
//! externe YAML-Bibliothek.

use std::collections::BTreeMap;

use time::{Date, Month};

use super::{ERLAUBTE_STATUS, ERLAUBTE_TYPEN, PFLICHTFELDER};

/// Strict frontmatter key allowlist matching `_meta/frontmatter-schema.md`
/// plus optional opt-in automation keys (`compact`, `tracks`).
const ERLAUBTE_FELDER: [&str; 12] = [
    "title",
    "type",
    "status",
    "created",
    "updated",
    "tags",
    "verified",
    "stale_after",
    "sources",
    "projekt",
    "compact",
    "tracks",
];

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
        if roh.trim_start().starts_with('#') {
            continue;
        }
        if (roh.starts_with("  ") || roh.starts_with('\t') || roh.starts_with("- ")) && aktuell_key
        {
            continue;
        }
        if let Some((k, v)) = roh.split_once(':') {
            let key = k.trim();
            if !key.is_empty() {
                let wert = v.trim().trim_matches(['"', '\'']).to_owned();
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

pub(super) fn parse_yaml_list(text: &str, target_key: &str) -> Vec<String> {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return Vec::new();
    };
    let mut items = Vec::new();
    let mut in_list = false;
    for zeile in rest.lines() {
        if zeile.trim_end() == "---" {
            break;
        }
        if in_list {
            let t = zeile.trim_start();
            if zeile.starts_with([' ', '\t']) || t.starts_with('-') {
                if let Some(eintrag) = t.strip_prefix('-') {
                    let sauber = eintrag.trim().trim_matches(['"', '\'']).trim();
                    if !sauber.is_empty() {
                        items.push(sauber.to_owned());
                    }
                }
                continue;
            }
            in_list = false;
        }
        if let Some((k, v)) = zeile.split_once(':')
            && k.trim() == target_key
        {
            let wert = v.trim();
            if let Some(innen) = wert.strip_prefix('[') {
                for teil in innen.trim_end_matches(']').split(',') {
                    let sauber = teil.trim().trim_matches(['"', '\'']).trim();
                    if !sauber.is_empty() {
                        items.push(sauber.to_owned());
                    }
                }
            } else if wert.is_empty() {
                in_list = true;
            } else {
                let sauber = wert.trim_matches(['"', '\'']).trim();
                if !sauber.is_empty() {
                    items.push(sauber.to_owned());
                }
            }
        }
    }
    items
}

pub(super) fn parse_tags(text: &str) -> Vec<String> {
    parse_yaml_list(text, "tags")
}

pub(super) fn parse_tracks(text: &str) -> Vec<String> {
    parse_yaml_list(text, "tracks")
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
    if let Some(v) = fm.get("verified").filter(|v| !v.is_empty())
        && !matches!(v.as_str(), "true" | "false")
    {
        errs.push(format!("invalid verified value: {v}"));
    }
    if let Some(c) = fm.get("compact").filter(|v| !v.is_empty())
        && !matches!(c.as_str(), "true" | "false")
    {
        errs.push(format!("invalid compact value: {c}"));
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

/// Allowed frontmatter `type` values for a top-level category drawer under `<scope>/<drawer>/`.
fn erlaubte_typen_fuer_ordner(drawer: &str) -> Option<&'static [&'static str]> {
    match drawer {
        "kontext" => Some(&["kontext"]),
        "projekte" => Some(&["projekt", "entscheidung"]),
        "bereiche" => Some(&["bereich"]),
        "wissen" | "ressourcen" => Some(&["wissen", "entscheidung"]),
        "inbox" => Some(&["inbox"]),
        _ => None,
    }
}

/// Validate frontmatter plus lifecycle, strict key allowlist, and folder-type invariants.
///
/// Historical notes under archive directories skip strict key allowlist and folder-type
/// checks so frozen exports do not trigger false failures while still enforcing
/// `status: deprecated`.
pub(super) fn validiere_frontmatter_erweitert(
    rel: &str,
    fm: &BTreeMap<String, String>,
    ist_archiv: bool,
) -> Vec<String> {
    let mut errs = validiere_frontmatter(fm);
    if fm.is_empty() {
        return errs;
    }
    let status = fm.get("status").map(String::as_str).unwrap_or("");
    if ist_archiv && status != "deprecated" {
        errs.push(format!(
            "archived note must have status: deprecated (found: {status})"
        ));
    }
    if !ist_archiv && status == "deprecated" {
        errs.push("deprecated note must be stored under archiv/".to_owned());
    }
    if status == "active" && fm.get("verified").map(String::as_str) == Some("false") {
        errs.push("active note cannot have verified: false".to_owned());
    }
    if ist_archiv {
        return errs;
    }
    for key in fm.keys() {
        if !ERLAUBTE_FELDER.contains(&key.as_str()) {
            errs.push(format!("unknown frontmatter key: {key}"));
        }
    }
    let teile: Vec<&str> = rel.split('/').collect();
    if teile.len() >= 3
        && let Some(allowed) = erlaubte_typen_fuer_ordner(teile[1])
        && let Some(ty) = fm.get("type").filter(|v| !v.is_empty())
        && ERLAUBTE_TYPEN.contains(&ty.as_str())
        && !allowed.contains(&ty.as_str())
    {
        errs.push(format!("type '{ty}' does not match folder '{}/'", teile[1]));
    }
    errs
}

/// Remove frontmatter, fenced code blocks, and inline backtick spans from Markdown text.
pub(super) fn ohne_code_bloecke(text: &str) -> String {
    let body = ohne_frontmatter(text);
    let mut out = String::with_capacity(body.len());
    let mut fence: Option<(char, usize)> = None;
    for line in body.lines() {
        let trimmed = line.trim_start();
        if let Some((ch, min_len)) = fence {
            let count = trimmed.chars().take_while(|&c| c == ch).count();
            if count >= min_len && trimmed[count..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        let ticks = trimmed.chars().take_while(|&c| c == '`').count();
        let tildes = trimmed.chars().take_while(|&c| c == '~').count();
        if ticks >= 3 {
            fence = Some(('`', ticks));
            continue;
        }
        if tildes >= 3 {
            fence = Some(('~', tildes));
            continue;
        }
        out.push_str(&entferne_inline_code(line));
        out.push('\n');
    }
    out
}

/// Strip inline backtick code spans (supporting multi-backtick delimiters) from a single line.
fn entferne_inline_code(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'`' {
            let ch = line[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let mut delim = 0usize;
        while i + delim < bytes.len() && bytes[i + delim] == b'`' {
            delim += 1;
        }
        let start = i + delim;
        let mut search = start;
        let mut closed = None;
        while search < bytes.len() {
            if bytes[search] == b'`' {
                let mut run = 0usize;
                while search + run < bytes.len() && bytes[search + run] == b'`' {
                    run += 1;
                }
                if run == delim {
                    closed = Some(search + run);
                    break;
                }
                search += run;
            } else {
                search += 1;
            }
        }
        if let Some(end) = closed {
            out.push(' ');
            i = end;
        } else {
            out.push_str(&line[i..start]);
            i = start;
        }
    }
    out
}

/// Extract all `[[Wiki-Links]]` outside frontmatter, fenced code blocks, and inline code
/// (stripping `#section` anchors and `|alias` suffixes).
#[must_use]
pub fn wiki_links(text: &str) -> Vec<String> {
    let cleaned = ohne_code_bloecke(text);
    let mut ziele = Vec::new();
    let mut rest = cleaned.as_str();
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

/// Extract relative Markdown link targets `[label](target)` outside frontmatter and code.
///
/// External URIs, mailto/tel links, image embeds (`![...]`), and pure fragment anchors
/// (`#section`) are skipped. Fragments and query strings are stripped from returned paths.
pub(super) fn relative_markdown_links(text: &str) -> Vec<String> {
    let cleaned = ohne_code_bloecke(text);
    let bytes = cleaned.as_bytes();
    let mut targets = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'[' {
            i += 1;
            continue;
        }
        if i > 0 && bytes[i - 1] == b'!' {
            i += 1;
            continue;
        }
        let Some(close_rel) = cleaned[i + 1..].find(']') else {
            break;
        };
        let close = i + 1 + close_rel;
        if cleaned[i + 1..close].contains('\n') || bytes.get(close + 1) != Some(&b'(') {
            i = close + 1;
            continue;
        }
        let url_start = close + 2;
        let Some(end_rel) = cleaned[url_start..].find(')') else {
            break;
        };
        let raw = cleaned[url_start..url_start + end_rel].trim();
        let trimmed = raw
            .strip_prefix('<')
            .and_then(|s| s.strip_suffix('>'))
            .unwrap_or(raw)
            .trim();
        if let Some(target) = filter_relativ_link(trimmed) {
            targets.push(target);
        }
        i = url_start + end_rel + 1;
    }
    targets
}

fn filter_relativ_link(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.starts_with('#') {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    for scheme in [
        "http://", "https://", "mailto:", "file://", "tel:", "ftp://", "data:",
    ] {
        if lower.starts_with(scheme) {
            return None;
        }
    }
    let path = raw
        .split('#')
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("")
        .trim();
    (!path.is_empty()).then(|| path.to_owned())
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
