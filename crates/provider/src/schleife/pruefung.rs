//! Deterministic output-contract verification ("Anti-Lie Gate") and
//! hallucinated-tool feedback for provider agent loops.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use kalnor_runner::Abbruch;
use serde_json::{Value, json};

use crate::WerkzeugAusfuehrer;
use crate::profil::Zugriff;

const MAX_ERWARTETE_DATEIEN: usize = 8;

const ERLAUBTE_ENDUNGEN: &[&str] = &[
    "json", "csv", "tsv", "md", "txt", "yaml", "yml", "toml", "xml", "html", "py", "rs", "js",
    "ts", "sh", "sql",
];

const AUSGABE_VERBEN: &[&str] = &[
    "create",
    "write",
    "generate",
    "save",
    "output",
    "produce",
    "export",
    "erzeuge",
    "erstelle",
    "schreibe",
    "speichere",
    "ausgabe",
    "into",
    "to",
    "als",
];

const EINGABE_MARKER: &[&str] = &[
    "read", "from", "existing", "input", "parse", "load", "open", "lese", "aus",
];

const SHELL_HALLUZINATIONEN: &[&str] = &[
    "bash",
    "sh",
    "shell",
    "chmod",
    "python",
    "python3",
    "run_command",
    "terminal",
    "cmd",
    "exec",
];

/// Normalizes a relative path for set lookups (`./a/b` -> `a/b`).
#[must_use]
pub(super) fn normalisiere_relativ(pfad: &str) -> String {
    let mut s = pfad.trim();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s.replace('\\', "/")
}

/// Checks whether a token looks like a safe explicit relative output filename.
fn ist_sicherer_dateiname(token: &str) -> bool {
    if token.is_empty()
        || token.len() > 160
        || token.starts_with('/')
        || token.starts_with('-')
        || token.contains("://")
        || token.contains("..")
        || token.contains('*')
        || token.contains('?')
    {
        return false;
    }
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
    {
        return false;
    }
    let Some((stamm, endung)) = token.rsplit_once('.') else {
        return false;
    };
    if stamm.is_empty() || stamm.ends_with('/') {
        return false;
    }
    let endung_klein = endung.to_ascii_lowercase();
    ERLAUBTE_ENDUNGEN.contains(&endung_klein.as_str())
}

/// Checks whether the context right before a filename indicates an output artifact
/// rather than an input file to read.
fn kontext_ist_ausgabe(vorher: &str) -> bool {
    let mut fenster = vorher;
    if fenster.len() > 96 {
        let mut start = fenster.len() - 96;
        while start < fenster.len() && !fenster.is_char_boundary(start) {
            start += 1;
        }
        fenster = &fenster[start..];
    }
    let klein = fenster.to_lowercase();
    let woerter: Vec<&str> = klein
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    if woerter.is_empty() {
        return false;
    }
    // Check immediate predecessor (last 1-2 words) for input-only markers.
    let letzte_eingabe = woerter
        .iter()
        .rev()
        .take(2)
        .any(|w| EINGABE_MARKER.contains(w));
    if letzte_eingabe {
        return false;
    }
    // Require a creation/output verb within the preceding window, after any sentence break
    // (avoid splitting on dots inside filenames like `summary.json`).
    let mut letzter_satz_start = 0_usize;
    let bytes = klein.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'\n' {
            letzter_satz_start = i + 1;
        } else if matches!(bytes[i], b'.' | b'!' | b'?') && bytes.get(i + 1) == Some(&b' ') {
            letzter_satz_start = i + 2;
        }
    }
    let letzter_satz = &klein[letzter_satz_start..];
    let satz_woerter: Vec<&str> = letzter_satz
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    // If an input verb appears closer than the output verb, treat the file as an input.
    let mut ausgabe_pos = None;
    let mut eingabe_pos = None;
    for (idx, wort) in satz_woerter.iter().enumerate() {
        if AUSGABE_VERBEN.contains(wort) {
            ausgabe_pos = Some(idx);
        }
        if EINGABE_MARKER.contains(wort) {
            eingabe_pos = Some(idx);
        }
    }
    match (ausgabe_pos, eingabe_pos) {
        (Some(a), Some(e)) => a > e,
        (Some(_), None) => true,
        _ => false,
    }
}

/// Conservatively extracts explicit requested output filenames from a user prompt.
#[must_use]
pub(super) fn erwartete_ausgabedateien(prompt: &str) -> Vec<String> {
    let mut gefunden = Vec::new();
    let mut gesehen = HashSet::new();
    let mut byte_pos = 0_usize;
    for roh_teil in prompt.split_whitespace() {
        let teil_start = prompt[byte_pos..]
            .find(roh_teil)
            .map_or(byte_pos, |rel| byte_pos + rel);
        byte_pos = teil_start.saturating_add(roh_teil.len());

        let bereinigt = roh_teil.trim_matches(|c: char| {
            matches!(
                c,
                '`' | '\'' | '"' | ',' | ';' | ':' | '(' | ')' | '[' | ']' | '{' | '}' | '.'
            )
        });
        let norm = normalisiere_relativ(bereinigt);
        if !ist_sicherer_dateiname(&norm) || gesehen.contains(&norm) {
            continue;
        }
        if kontext_ist_ausgabe(&prompt[..teil_start]) {
            gesehen.insert(norm.clone());
            gefunden.push(norm);
            if gefunden.len() >= MAX_ERWARTETE_DATEIEN {
                break;
            }
        }
    }
    gefunden
}

/// Filters candidate output filenames to those that do NOT already exist before turn 1.
#[must_use]
pub(super) fn snapshot_neue_ausgaben(
    kandidaten: &[String],
    arbeitsverzeichnis: &Path,
    zugriff: Zugriff,
) -> Vec<String> {
    if !zugriff.schreibt() || kandidaten.is_empty() {
        return Vec::new();
    }
    kandidaten
        .iter()
        .filter(|pfad| !arbeitsverzeichnis.join(pfad.as_str()).exists())
        .cloned()
        .collect()
}

/// Verifies which target output files are still missing from the working copy.
pub(super) fn pruefe_fehlende_ausgaben<W: WerkzeugAusfuehrer + ?Sized>(
    ziel_dateien: &[String],
    geschriebene_pfade: &HashSet<String>,
    werkzeug: &mut W,
    frist: Duration,
    abbruch: &Abbruch,
) -> Vec<String> {
    let mut fehlend = Vec::new();
    for pfad in ziel_dateien {
        if geschriebene_pfade.contains(pfad) {
            continue;
        }
        let probe = werkzeug.ausfuehren(
            "read_file",
            &json!({"path": pfad, "limit": 1}),
            frist,
            abbruch,
        );
        let existiert = probe.is_ok_and(|erg| erg.fehler.is_none());
        if !existiert {
            fehlend.push(pfad.clone());
        }
    }
    fehlend
}

/// Returns the sorted list of tool names currently offered in `tools`.
#[must_use]
pub(super) fn erlaubte_werkzeug_namen(tools: &Value) -> Vec<String> {
    let Some(liste) = tools.as_array() else {
        return Vec::new();
    };
    let mut namen: Vec<String> = liste
        .iter()
        .filter_map(|eintrag| eintrag.pointer("/function/name").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    namen.sort();
    namen.dedup();
    namen
}

/// Builds concise, actionable feedback when the model hallucinates a non-existent tool name.
#[must_use]
pub(super) fn unbekanntes_werkzeug_fehler(name: &str, tools: &Value, zugriff: Zugriff) -> String {
    let erlaubt = erlaubte_werkzeug_namen(tools);
    let liste = if erlaubt.is_empty() {
        "none".to_owned()
    } else {
        erlaubt.join(", ")
    };
    let name_klein = name.to_ascii_lowercase();
    if matches!(
        name_klein.as_str(),
        "write_file" | "replace_file" | "execute_command"
    ) {
        return format!(
            "Tool '{name}' is not available at this access level. Allowed tools: {liste}."
        );
    }
    if zugriff == Zugriff::Schreiben && SHELL_HALLUZINATIONEN.contains(&name_klein.as_str()) {
        format!(
            "Unknown tool '{name}'. Shell execution is unavailable at access level 'write'. \
             Compute and write requested output files directly with write_file. \
             Allowed tools: {liste}."
        )
    } else {
        format!("Unknown tool '{name}'. Allowed tools: {liste}.")
    }
}
