//! Wissen (Stufe A, nur lesend): Notizen des Wissens-Repos (Registry-Repo) als Liste, einzelne
//! Notiz und schlichte Teilstringsuche. Es wird nichts geschrieben und nichts an ein Backend
//! geschickt.
//!
//! Grenzen: nur `.md` unter `public/`, `work/` und `private/` der Wurzel; keine Symlinks
//! (weder Zwischenordner noch Datei), keine Punktdateien, nie `secrets/`, `_meta/` und `ai/`,
//! keine Verwaltungsdateien auf Scope-Ebene (`INDEX.md`, `README.md`, `CLAUDE.md`, `log.md`,
//! `pflege-log.md`). Welche Scopes lesbar sind, bestimmt `KALNOR_CONFIG/sources.json`
//! (fehlt die Datei, gilt die Registry-Wurzel fuer alle drei; ist eine vorhandene Datei
//! ungueltig, ist nichts freigegeben).
//! Fundsaetze laufen durch den Geheimnisfilter.

mod durchsicht;
mod git;
mod kopf;
pub(crate) mod notiz_anhaenge;
mod pflege;

pub(super) use durchsicht::{durchsicht_einstellung, durchsicht_lesen, spaeter};
pub(super) use pflege::{
    SCHREIB_LIMIT, bestaetigen, festhalten, gehoert_zu, klaeren, rueckgaengig, speichern,
    verwerfen, verwerfen_batch,
};

use std::fs::File;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AppState, audit_abgewiesen, audit_fehler, json_fehler, json_fehler_code};
use crate::katalog::KatalogPfade;

/// Reihenfolge der Scopes; Ordnername, Sichtbarkeit in der Oberflaeche.
pub(super) const SCOPES: [(&str, &str); 3] = [
    ("public", "oeffentlich"),
    ("work", "firma"),
    ("private", "privat"),
];
const MAX_DATEIEN: usize = 5000;
const MAX_TIEFE: usize = 10;
/// Groessere Notizen werden gelistet, aber nicht gelesen oder durchsucht.
pub(super) const MAX_NOTIZ: u64 = 1024 * 1024;
const MAX_SUCHE_GESAMT: usize = 32 * 1024 * 1024;
const MAX_ANFRAGE: usize = 200;
const MAX_WOERTER: usize = 8;
const MAX_ID: usize = 512;
const MAX_TREFFER: usize = 50;
const MAX_FUNDSATZ: usize = 180;
const MELDUNG_FEHLT: &str = "Registry is not configured";
const MELDUNG_UNGUELTIG: &str = "Invalid note";
const MELDUNG_NICHT_GEFUNDEN: &str = "Note not found";
const MELDUNG_ZU_GROSS: &str = "Note is too large to display";
const MELDUNG_FIRMA_ODER_SCOPE: &str = "This knowledge base is not enabled on this machine.";
const MELDUNG_SERVERFEHLER: &str = "Internal server error";
const MELDUNG_FIRMA: &str = "Company knowledge is not enabled on this machine.";
const VERWALTUNG: [&str; 5] = [
    "index.md",
    "readme.md",
    "claude.md",
    "log.md",
    "pflege-log.md",
];
const GESPERRTE_ORDNER: [&str; 3] = ["secrets", "_meta", "ai"];

#[derive(Debug)]
pub(super) enum WissenFehler {
    NichtEingerichtet,
    Ungueltig(String),
    NichtGefunden,
    Verweigert,
    ZuGross,
    Intern(String),
}

/// Lesbare Wurzeln je Scope und die nicht freigegebenen Scopes.
pub(super) struct Wurzeln {
    lesbar: Vec<(&'static str, &'static str, PathBuf)>,
    verweigert: Vec<&'static str>,
    /// Scopes (Ordnernamen), in die geschrieben werden darf (`write: true`; ohne
    /// `sources.json` gilt die Registry-Wurzel fuer alle drei).
    schreiben: Vec<&'static str>,
    /// Ordner des Wissens-Repos (Registry), dort liegen `ai/scripts/` und `ai/environment.json`.
    repo: PathBuf,
}

pub(super) fn wurzeln() -> Result<Wurzeln, WissenFehler> {
    let pfade = match KatalogPfade::laden_wenn_eingerichtet() {
        Ok(Some(pfade)) => pfade,
        Ok(None) => return Err(WissenFehler::NichtEingerichtet),
        Err(fehler) => return Err(WissenFehler::Intern(fehler.to_string())),
    };
    wurzeln_mit(crate::konfig::konfig_verzeichnis().as_deref(), &pfade)
}

fn sources_datei_lesen(konfig: Option<&Path>) -> Option<String> {
    let primaer = konfig?.join("sources.json");
    match std::fs::read_to_string(&primaer) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        // Existiert/unlesbar -> fail-closed.
        Err(_) => Some(String::new()),
    }
}

fn wurzeln_mit(konfig: Option<&Path>, pfade: &KatalogPfade) -> Result<Wurzeln, WissenFehler> {
    if !pfade.repo.is_dir() {
        return Err(WissenFehler::Intern(
            "Registry directory not readable".into(),
        ));
    }
    let freigaben = sources_datei_lesen(konfig);
    let mut aus = Wurzeln {
        lesbar: Vec::new(),
        verweigert: Vec::new(),
        schreiben: Vec::new(),
        repo: pfade.repo.clone(),
    };
    let quellen = freigaben.as_ref().map(|text| {
        serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|w| w.get("sources").cloned())
    });
    for (ordner, sichtbar) in SCOPES {
        let wurzel = match &quellen {
            None => Some(pfade.repo.clone()),
            Some(Some(quellen)) => quellen
                .get(ordner)
                .filter(|e| e.get("read").and_then(Value::as_bool) == Some(true))
                .and_then(|e| e.get("root"))
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute()),
            Some(None) => None,
        };
        let schreibbar = match &quellen {
            None => wurzel.is_some(),
            Some(Some(quellen)) => {
                wurzel.is_some()
                    && quellen
                        .get(ordner)
                        .and_then(|e| e.get("write"))
                        .and_then(Value::as_bool)
                        == Some(true)
            }
            Some(None) => false,
        };
        if schreibbar {
            aus.schreiben.push(ordner);
        }
        match wurzel {
            Some(wurzel) => aus.lesbar.push((ordner, sichtbar, wurzel)),
            None => aus.verweigert.push(sichtbar),
        }
    }
    Ok(aus)
}

// ---------- Lesen der Dateien ----------

fn kein_symlink_ordner(pfad: &Path) -> bool {
    std::fs::symlink_metadata(pfad).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// Liest eine regulaere Datei ohne Symlink zu folgen, hoechstens `grenze` Bytes;
/// `Ok(None)`, wenn sie groesser ist.
pub(super) fn datei_lesen(pfad: &Path, grenze: u64) -> Result<Option<Vec<u8>>, std::io::Error> {
    let mut datei = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(pfad)?;
    let info = datei.metadata()?;
    if !info.is_file() {
        return Err(std::io::Error::other("not a file"));
    }
    if info.len() > grenze {
        return Ok(None);
    }
    let mut puffer = Vec::new();
    File::by_ref(&mut datei)
        .take(grenze + 1)
        .read_to_end(&mut puffer)?;
    Ok((puffer.len() as u64 <= grenze).then_some(puffer))
}

/// Ein Pfadteil der Notiz-Kennung: nicht leer, kein `.`/`..`, keine Punktdatei, keine
/// Trenner, Steuerzeichen oder Doppelpunkte.
fn teil_ok(teil: &str) -> bool {
    !teil.is_empty()
        && !teil.starts_with('.')
        && !teil.contains(['/', '\\', ':'])
        && !teil.chars().any(char::is_control)
}

/// Prueft `scope/…/datei.md` und liefert Scope-Index und Teile.
pub(super) fn kennung_pruefen(id: &str) -> Result<(usize, Vec<&str>), WissenFehler> {
    let ungueltig = || WissenFehler::Ungueltig("Invalid identifier".into());
    if id.is_empty() || id.len() > MAX_ID {
        return Err(ungueltig());
    }
    let teile: Vec<&str> = id.split('/').collect();
    if teile.len() < 2 || teile.len() > MAX_TIEFE + 1 || !teile.iter().all(|t| teil_ok(t)) {
        return Err(ungueltig());
    }
    let scope = SCOPES
        .iter()
        .position(|(ordner, _)| *ordner == teile[0])
        .ok_or_else(ungueltig)?;
    let (name, ordner) = teile[1..].split_last().ok_or_else(ungueltig)?;
    if !name.to_lowercase().ends_with(".md") || name.len() < 4 {
        return Err(ungueltig());
    }
    if ordner.iter().any(|t| GESPERRTE_ORDNER.contains(t)) {
        return Err(ungueltig());
    }
    if teile.len() == 2 && VERWALTUNG.contains(&name.to_lowercase().as_str()) {
        return Err(ungueltig());
    }
    Ok((scope, teile))
}

// ---------- Notizen ----------

struct Notiz {
    id: String,
    scope: usize,
    art: &'static str,
    name: String,
    titel: String,
    entwurf: bool,
    projekt: Option<String>,
    projekt_gesetzt: bool,
    stand: String,
    veraltet: bool,
    widerspruch: bool,
    zu_gross: bool,
    tags: Vec<String>,
    text: String,
    sha256: String,
    // Zwischenwerte der Projektableitung
    projekt_feld: Option<String>,
    ist_projektnotiz: bool,
    /// `stale_after` aus den Kopfdaten (leer, wenn nicht gesetzt oder ungueltig).
    stale_after: String,
    /// `type` aus den Kopfdaten (leer, wenn nicht gesetzt).
    typ: String,
    /// Deduplizierte ausgehende `[[wikilink]]`-Ziele (max. 64).
    links: Vec<String>,
    /// Verstoesse gegen das Schema (Wortlaut wie `fmlib.validate`), nur fuer die Durchsicht.
    kopf_fehler: Vec<String>,
}

#[derive(Default)]
struct Kopf {
    title: String,
    typ: String,
    status: String,
    verified: Option<bool>,
    updated: String,
    stale_after: String,
    projekt: String,
    tags: Vec<String>,
}

fn ohne_anfuehrung(wert: &str) -> String {
    let w = wert.trim();
    for q in ['"', '\''] {
        if w.len() >= 2 && w.starts_with(q) && w.ends_with(q) {
            return w[1..w.len() - 1].trim().to_owned();
        }
    }
    w.to_owned()
}

/// Trennt Kopfdaten (`---` … `---`) vom Text. Ohne gueltigen Kopf ist alles Text.
fn kopf_trennen(text: &str) -> (Option<&str>, &str) {
    let rest = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = rest
        .strip_prefix("---\n")
        .or_else(|| rest.strip_prefix("---\r\n"))
    else {
        return (None, text);
    };
    let mut pos = 0;
    for zeile in rest.split_inclusive('\n') {
        if zeile.trim_end() == "---" {
            return (Some(&rest[..pos]), &rest[pos + zeile.len()..]);
        }
        pos += zeile.len();
    }
    (None, text)
}

fn kopf_lesen(kopf: &str) -> Kopf {
    let mut aus = Kopf::default();
    let mut in_tags = false;
    for zeile in kopf.lines() {
        if in_tags {
            let t = zeile.trim_start();
            if zeile.starts_with([' ', '\t']) || t.starts_with('-') {
                if let Some(eintrag) = t.strip_prefix('-') {
                    let w = ohne_anfuehrung(eintrag);
                    if !w.is_empty() {
                        aus.tags.push(w);
                    }
                }
                continue;
            }
            in_tags = false;
        }
        if zeile.starts_with([' ', '\t', '#']) {
            continue;
        }
        let Some((schluessel, wert)) = zeile.split_once(':') else {
            continue;
        };
        let wert = wert.trim();
        match schluessel.trim() {
            "title" => aus.title = ohne_anfuehrung(wert),
            "type" => aus.typ = ohne_anfuehrung(wert),
            "status" => aus.status = ohne_anfuehrung(wert),
            "updated" => aus.updated = ohne_anfuehrung(wert),
            "stale_after" => aus.stale_after = ohne_anfuehrung(wert),
            "projekt" => aus.projekt = ohne_anfuehrung(wert),
            "verified" => {
                aus.verified = match ohne_anfuehrung(wert).to_lowercase().as_str() {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                };
            }
            "tags" => {
                if let Some(innen) = wert.strip_prefix('[') {
                    aus.tags = innen
                        .trim_end_matches(']')
                        .split(',')
                        .map(ohne_anfuehrung)
                        .filter(|t| !t.is_empty())
                        .collect();
                } else if wert.is_empty() {
                    in_tags = true;
                }
            }
            _ => {}
        }
    }
    aus
}

fn iso_datum(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

/// Ueberschrift erster Ebene als Titelrueckfall.
pub(super) fn erste_ueberschrift(text: &str) -> Option<String> {
    text.lines()
        .find_map(|z| z.strip_prefix("# "))
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
}

fn hat_widerspruch(text: &str) -> bool {
    let mut im_codeblock = false;
    for zeile in text.lines() {
        let getrimmt = zeile.trim_start();
        if getrimmt.starts_with("```") || getrimmt.starts_with("~~~") {
            im_codeblock = !im_codeblock;
            continue;
        }
        if !im_codeblock
            && getrimmt
                .strip_prefix('>')
                .is_some_and(|r| r.trim_start().starts_with("KONFLIKT"))
        {
            return true;
        }
    }
    false
}

fn notiz_bauen(scope: usize, teile: &[&str], inhalt: Option<Vec<u8>>, heute: &str) -> Notiz {
    let id = teile.join("/");
    let name = teile
        .last()
        .map(|n| n[..n.len() - 3].to_owned())
        .unwrap_or_default();
    let art = match teile.get(1).copied() {
        Some("archiv") if teile.len() > 2 => "archiv",
        Some("daily") if teile.len() > 2 => "tagesnotiz",
        _ => "aktuell",
    };
    let zu_gross = inhalt.is_none();
    let roh = inhalt.unwrap_or_default();
    let sha256 = if zu_gross {
        String::new()
    } else {
        kalnor_protocol::kanonisch::sha256_hex(&roh)
    };
    let gesamt = String::from_utf8_lossy(&roh).into_owned();
    let (kopf, text) = kopf_trennen(&gesamt);
    let kopf_fehler = if zu_gross {
        Vec::new()
    } else {
        kopf::validieren(kopf::zerlegen(&gesamt).kopf.as_deref())
    };
    let kopf = kopf.map(kopf_lesen).unwrap_or_default();
    let titel = if kopf.title.is_empty() {
        erste_ueberschrift(text).unwrap_or_else(|| name.clone())
    } else {
        kopf.title.clone()
    };
    // verified entscheidet; fehlt es, gilt handkuratiert (Schema), ausser status draft.
    let entwurf = match kopf.verified {
        Some(v) => !v,
        None => kopf.status == "draft",
    };
    let stand = if iso_datum(&kopf.updated) {
        kopf.updated.clone()
    } else {
        String::new()
    };
    let veraltet = iso_datum(&kopf.stale_after) && kopf.stale_after.as_str() < heute;
    let projekt_feld = Some(kopf.projekt.to_lowercase()).filter(|p| !p.is_empty());
    Notiz {
        widerspruch: hat_widerspruch(text),
        text: text.to_owned(),
        id,
        scope,
        art,
        name,
        titel,
        entwurf,
        projekt: None,
        projekt_gesetzt: false,
        stand,
        veraltet,
        zu_gross,
        ist_projektnotiz: kopf.typ == "projekt",
        tags: kopf.tags,
        sha256,
        projekt_feld,
        stale_after: if iso_datum(&kopf.stale_after) {
            kopf.stale_after.clone()
        } else {
            String::new()
        },
        typ: kopf.typ,
        links: {
            let mut out: Vec<String> = Vec::new();
            for ziel in durchsicht::verweise(text) {
                let z = ziel.trim();
                if !z.is_empty() && !out.iter().any(|x| x == z) {
                    out.push(z.to_owned());
                    if out.len() >= 64 {
                        break;
                    }
                }
            }
            out
        },
        kopf_fehler,
    }
}

/// Alle lesbaren Notizen (ohne Text, wenn `mit_text` falsch ist), sortiert nach Kennung.
fn alle_notizen(wurzeln: &Wurzeln, mit_text: bool) -> Result<Vec<Notiz>, WissenFehler> {
    let heute = time::OffsetDateTime::now_utc().date().to_string();
    let mut aus: Vec<Notiz> = Vec::new();
    let mut dateien = 0usize;
    for (scope, (ordner, _, wurzel)) in wurzeln.lesbar.iter().map(|(o, s, w)| {
        (
            SCOPES.iter().position(|(x, _)| x == o).unwrap_or(0),
            (o, s, w),
        )
    }) {
        let baum = wurzel.join(ordner);
        if !wurzel.is_dir() || !kein_symlink_ordner(&baum) {
            continue;
        }
        let mut stapel: Vec<(PathBuf, Vec<String>)> = vec![(baum, vec![(*ordner).to_owned()])];
        while let Some((pfad, teile)) = stapel.pop() {
            let Ok(eintraege) = std::fs::read_dir(&pfad) else {
                continue;
            };
            for eintrag in eintraege.flatten() {
                let Ok(art) = eintrag.file_type() else {
                    continue;
                };
                let name_os = eintrag.file_name();
                let Some(name) = name_os.to_str() else {
                    continue;
                };
                if art.is_symlink() || !teil_ok(name) {
                    continue;
                }
                let mut neu = teile.clone();
                neu.push(name.to_owned());
                if art.is_dir() {
                    if neu.len() <= MAX_TIEFE && !GESPERRTE_ORDNER.contains(&name) {
                        stapel.push((eintrag.path(), neu));
                    }
                } else if art.is_file() && name.to_lowercase().ends_with(".md") && name.len() > 3 {
                    if neu.len() == 2 && VERWALTUNG.contains(&name.to_lowercase().as_str()) {
                        continue;
                    }
                    dateien += 1;
                    if dateien > MAX_DATEIEN {
                        return Err(WissenFehler::Intern("too many notes".into()));
                    }
                    let inhalt = datei_lesen(&eintrag.path(), MAX_NOTIZ).unwrap_or(None);
                    let teile_ref: Vec<&str> = neu.iter().map(String::as_str).collect();
                    let mut notiz = notiz_bauen(scope, &teile_ref, inhalt, &heute);
                    if !mit_text {
                        notiz.text = String::new();
                    }
                    aus.push(notiz);
                }
            }
        }
    }
    aus.sort_by(|a, b| a.id.cmp(&b.id));
    projekte_ableiten(&mut aus);
    Ok(aus)
}

/// Projekt aus der Ablage bzw. den Schlagworten, falls kein Feld `projekt` gesetzt ist.
fn projekte_ableiten(notizen: &mut [Notiz]) {
    let ablage = |n: &Notiz| -> Option<String> {
        let t: Vec<&str> = n.id.split('/').collect();
        let roh = match (t.get(1).copied(), t.get(2).copied()) {
            (Some("claude-memory"), Some("projects")) => t.get(3).copied(),
            (Some("projekte"), Some(_)) if t.len() > 3 => t.get(2).copied(),
            _ => None,
        }?;
        let roh = roh.strip_suffix(".md").unwrap_or(roh);
        Some(roh.to_lowercase())
    };
    let mut bekannt: Vec<String> = Vec::new();
    for n in notizen.iter() {
        let kandidaten = [
            n.projekt_feld.clone(),
            n.ist_projektnotiz
                .then(|| n.tags.first().map(|t| t.to_lowercase()))
                .flatten(),
            ablage(n),
        ];
        for k in kandidaten.into_iter().flatten() {
            if !bekannt.contains(&k) {
                bekannt.push(k);
            }
        }
    }
    for n in notizen.iter_mut() {
        if n.projekt_feld.is_some() {
            n.projekt = n.projekt_feld.clone();
            n.projekt_gesetzt = true;
            continue;
        }
        n.projekt = n
            .tags
            .iter()
            .map(|t| t.to_lowercase())
            .find(|t| bekannt.contains(t))
            .or_else(|| ablage(n));
    }
}

/// Zeile fuer die Oberflaeche samt Bestaetigungsstand und Zurueckstellung.
fn angereichert(n: &Notiz, zusatz: &pflege::Zusatz) -> Value {
    let mut z = notiz_zeile(n);
    zusatz.anreichern(n, &mut z);
    z
}

fn notiz_zeile(n: &Notiz) -> Value {
    json!({
        "id": n.id,
        "name": n.name,
        "title": n.titel,
        "state": if n.entwurf { "entwurf" } else { "bestaetigt" },
        "visibility": SCOPES[n.scope].1,
        "scope": SCOPES[n.scope].0,
        "type": n.typ,
        "project": n.projekt,
        "project_set": n.projekt_gesetzt,
        "updated": n.stand,
        "stale_after": n.stale_after,
        "outdated": n.veraltet,
        "conflict": n.widerspruch,
        "tags": n.tags,
        "links": n.links,
        "kind": n.art,
        "readonly": n.art != "aktuell",
        "too_large": n.zu_gross,
    })
}

fn gesundheit_aus(notizen: &[Notiz], heute: time::Date) -> Value {
    let fmt = |d: time::Date| format!("{:04}-{:02}-{:02}", d.year(), d.month() as u8, d.day());
    let heute_s = fmt(heute);
    let in_14 = fmt(heute.checked_add(time::Duration::days(14)).unwrap_or(heute));
    let vor_7 = fmt(heute.checked_sub(time::Duration::days(7)).unwrap_or(heute));
    let (mut total, mut confirmed, mut drafts) = (0usize, 0usize, 0usize);
    let (mut outdated, mut due_soon, mut conflicts, mut recent_week) =
        (0usize, 0usize, 0usize, 0usize);
    for n in notizen.iter().filter(|n| n.art == "aktuell") {
        total += 1;
        if n.entwurf {
            drafts += 1;
        } else {
            confirmed += 1;
        }
        if n.veraltet {
            outdated += 1;
        } else if !n.stale_after.is_empty() && n.stale_after.as_str() <= in_14.as_str() {
            due_soon += 1;
        }
        if n.widerspruch {
            conflicts += 1;
        }
        if !n.stand.is_empty() && n.stand.as_str() >= vor_7.as_str() {
            recent_week += 1;
        }
    }
    json!({
        "total": total,
        "confirmed": confirmed,
        "drafts": drafts,
        "outdated": outdated,
        "due_soon": due_soon,
        "conflicts": conflicts,
        "recent_week": recent_week,
        "today": heute_s,
    })
}

// ---------- Suche ----------

fn woerter(anfrage: &str) -> Vec<String> {
    let mut w: Vec<String> = Vec::new();
    for teil in anfrage.split_whitespace() {
        let klein = teil.to_lowercase();
        if !w.contains(&klein) {
            w.push(klein);
        }
    }
    w.truncate(MAX_WOERTER);
    w
}

/// Zeile mit dem ersten Treffer, auf Fundsatzlaenge gekuerzt und gefiltert.
fn fundsatz(text: &str, woerter: &[String]) -> Option<String> {
    let (zeile, klein) = text.lines().find_map(|z| {
        let klein = z.to_lowercase();
        woerter
            .iter()
            .any(|w| klein.contains(w.as_str()))
            .then(|| (z.trim(), klein))
    })?;
    let anfang = woerter
        .iter()
        .filter_map(|w| klein.find(w.as_str()))
        .min()
        .map_or(0, |byte| klein[..byte].chars().count());
    let zeichen: Vec<char> = zeile.chars().collect();
    let von = anfang.saturating_sub(50).min(zeichen.len());
    let bis = (von + MAX_FUNDSATZ).min(zeichen.len());
    let mut satz: String = zeichen[von..bis].iter().collect();
    if von > 0 {
        satz.insert(0, '…');
    }
    if bis < zeichen.len() {
        satz.push('…');
    }
    let satz = satz.replace("[[", "").replace("]]", "");
    Some(kalnor_security::filtern(&satz))
}

fn suchen(wurzeln: &Wurzeln, anfrage: &str) -> Result<Value, WissenFehler> {
    let ws = woerter(anfrage);
    let phrase = anfrage.trim().to_lowercase();
    let notizen = alle_notizen(wurzeln, true)?;
    let zusatz = pflege::Zusatz::laden();
    let mut titel: Vec<(bool, Value)> = Vec::new();
    let mut text: Vec<(bool, Value)> = Vec::new();
    let mut gelesen = 0usize;
    for n in &notizen {
        gelesen += n.text.len();
        if gelesen > MAX_SUCHE_GESAMT {
            break;
        }
        let kopf = format!("{} {}", n.titel, n.tags.join(" ")).to_lowercase();
        let im_kopf = ws.iter().all(|w| kopf.contains(w.as_str()));
        let klein = n.text.to_lowercase();
        let im_text = ws
            .iter()
            .all(|w| kopf.contains(w.as_str()) || klein.contains(w.as_str()));
        if !im_text {
            continue;
        }
        let genau = kopf.contains(&phrase) || klein.contains(&phrase);
        let mut zeile = angereichert(n, &zusatz);
        zeile["snippet"] = fundsatz(&n.text, &ws).map_or(Value::Null, Value::String);
        if im_kopf {
            titel.push((genau, zeile));
        } else {
            text.push((genau, zeile));
        }
    }
    let ordnen = |mut liste: Vec<(bool, Value)>| -> (Vec<Value>, bool) {
        liste.sort_by_key(|(genau, _)| !genau);
        let mehr = liste.len() > MAX_TREFFER;
        (
            liste
                .into_iter()
                .take(MAX_TREFFER)
                .map(|(_, z)| z)
                .collect(),
            mehr,
        )
    };
    let (in_titel, mehr_t) = ordnen(titel);
    let (im_text, mehr_x) = ordnen(text);
    Ok(json!({
        "configured": true,
        "query": anfrage.trim(),
        "terms": ws,
        "in_title": in_titel,
        "in_text": im_text,
        "truncated": mehr_t || mehr_x,
        "denied": wurzeln.verweigert,
    }))
}

const AUTO_MAX_TREFFER: usize = 3;
const AUTO_MIN_SCORE: usize = 7;

const AUTO_STOPPWOERTER: &[&str] = &[
    "aber",
    "alle",
    "also",
    "auch",
    "aus",
    "bei",
    "bitte",
    "can",
    "das",
    "dem",
    "den",
    "der",
    "des",
    "die",
    "dir",
    "doch",
    "ein",
    "eine",
    "einem",
    "einen",
    "einer",
    "eines",
    "find",
    "for",
    "from",
    "fuer",
    "für",
    "gibt",
    "habe",
    "haben",
    "hallo",
    "hier",
    "ich",
    "ihr",
    "ist",
    "kann",
    "kannst",
    "keine",
    "mal",
    "mein",
    "meine",
    "mir",
    "mit",
    "nach",
    "nicht",
    "noch",
    "nur",
    "oder",
    "please",
    "raussuchen",
    "schon",
    "search",
    "show",
    "sich",
    "sind",
    "such",
    "suche",
    "suchen",
    "that",
    "the",
    "this",
    "ueber",
    "über",
    "und",
    "uns",
    "von",
    "vor",
    "war",
    "was",
    "wie",
    "will",
    "with",
    "wo",
    "würde",
    "you",
    "zeig",
    "zeige",
    "zeigen",
    "zum",
    "zur",
];

fn auto_stoppwort(w: &str) -> bool {
    AUTO_STOPPWOERTER.contains(&w)
}

fn auto_suchwoerter(prompt: &str) -> (Vec<String>, Vec<String>) {
    let roh: Vec<String> = prompt
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.chars().count() >= 3)
        .filter(|t| !auto_stoppwort(t))
        .map(ToOwned::to_owned)
        .collect();
    let mut bigrams = Vec::new();
    for paar in roh.windows(2) {
        let a = &paar[0];
        let b = &paar[1];
        bigrams.push(format!("{a} {b}"));
        bigrams.push(format!("{a}-{b}"));
        bigrams.push(format!("{a}{b}"));
    }
    let mut einzel = Vec::new();
    for w in roh {
        if !einzel.contains(&w) {
            einzel.push(w);
        }
        if einzel.len() >= 12 {
            break;
        }
    }
    bigrams.truncate(24);
    (einzel, bigrams)
}

fn auto_id_ausschliessen(id: &str) -> bool {
    let id = id.to_lowercase();
    id.contains("/archiv/")
        || id.contains("/archive/")
        || id.contains("/daily/")
        || id == "index.md"
        || id.ends_with("/index.md")
        || id == "log.md"
        || id.ends_with("/pflege-log.md")
}

struct AutoNotizKandidat {
    id: String,
    titel: String,
    tags: Vec<String>,
    text: String,
}

/// Schlanker Verzeichnisscan fuer `auto_kontext_notizen`: liest nur zulassbare aktuelle
/// Notizen innerhalb der Scopegrenzen und verzichtet auf SHA-256, Schema-Pruefung,
/// Konfliktscan und Projektableitung.
fn notizen_fuer_auto_suche(
    wurzeln: &Wurzeln,
    klasse: &str,
    ausschliessen: &[String],
) -> Result<Vec<AutoNotizKandidat>, WissenFehler> {
    let mut aus = Vec::new();
    let mut dateien = 0usize;
    let mut gelesen = 0usize;
    for (scope, (ordner, _, wurzel)) in wurzeln.lesbar.iter().map(|(o, s, w)| {
        (
            SCOPES.iter().position(|(x, _)| x == o).unwrap_or(0),
            (o, s, w),
        )
    }) {
        if klasse == "external" && scope != 0 {
            continue;
        }
        let baum = wurzel.join(ordner);
        if !wurzel.is_dir() || !kein_symlink_ordner(&baum) {
            continue;
        }
        let mut stapel: Vec<(PathBuf, Vec<String>)> = vec![(baum, vec![(*ordner).to_owned()])];
        while let Some((pfad, teile)) = stapel.pop() {
            let Ok(eintraege) = std::fs::read_dir(&pfad) else {
                continue;
            };
            for eintrag in eintraege.flatten() {
                let Ok(art) = eintrag.file_type() else {
                    continue;
                };
                let name_os = eintrag.file_name();
                let Some(name) = name_os.to_str() else {
                    continue;
                };
                if art.is_symlink() || !teil_ok(name) {
                    continue;
                }
                let mut neu = teile.clone();
                neu.push(name.to_owned());
                if art.is_dir() {
                    if neu.len() <= MAX_TIEFE
                        && !GESPERRTE_ORDNER.contains(&name)
                        && !matches!(name, "archiv" | "archive" | "daily")
                    {
                        stapel.push((eintrag.path(), neu));
                    }
                } else if art.is_file() && name.to_lowercase().ends_with(".md") && name.len() > 3 {
                    let name_klein = name.to_lowercase();
                    if neu.len() == 2 && VERWALTUNG.contains(&name_klein.as_str()) {
                        continue;
                    }
                    if matches!(name_klein.as_str(), "index.md" | "log.md" | "pflege-log.md") {
                        continue;
                    }
                    let id = neu.join("/");
                    if auto_id_ausschliessen(&id) || ausschliessen.iter().any(|x| x == &id) {
                        continue;
                    }
                    dateien += 1;
                    if dateien > MAX_DATEIEN {
                        return Err(WissenFehler::Intern("too many notes".into()));
                    }
                    let Some(roh) = datei_lesen(&eintrag.path(), MAX_NOTIZ).unwrap_or(None) else {
                        continue;
                    };
                    gelesen = gelesen.saturating_add(roh.len());
                    if gelesen > MAX_SUCHE_GESAMT {
                        break;
                    }
                    let gesamt = String::from_utf8_lossy(&roh);
                    let (kopf, text) = kopf_trennen(&gesamt);
                    let kopf = kopf.map(kopf_lesen).unwrap_or_default();
                    let dateiname = &name[..name.len() - 3];
                    let titel = if kopf.title.is_empty() {
                        erste_ueberschrift(text).unwrap_or_else(|| dateiname.to_owned())
                    } else {
                        kopf.title
                    };
                    aus.push(AutoNotizKandidat {
                        id,
                        titel,
                        tags: kopf.tags,
                        text: text.to_owned(),
                    });
                }
            }
            if gelesen > MAX_SUCHE_GESAMT {
                break;
            }
        }
        if gelesen > MAX_SUCHE_GESAMT {
            break;
        }
    }
    aus.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(aus)
}

/// Searches the configured knowledge base for up to 3 relevant, current notes matching `prompt`.
///
/// Enforces the hard privacy boundary (Entscheidung 1a): when `klasse == "external"`, only
/// `public` notes (`scope == 0`) are ever returned. Fails silently to an empty list when the
/// knowledge base is not configured or cannot be read.
pub(super) fn auto_kontext_notizen(
    prompt: &str,
    klasse: &str,
    ausschliessen: &[String],
) -> Vec<String> {
    let Ok(w) = wurzeln() else {
        return Vec::new();
    };
    auto_kontext_notizen_in(&w, prompt, klasse, ausschliessen)
}

fn auto_kontext_notizen_in(
    w: &Wurzeln,
    prompt: &str,
    klasse: &str,
    ausschliessen: &[String],
) -> Vec<String> {
    let suchtext = prompt
        .rsplit_once(super::KONTEXT_ANFRAGE_MARKE)
        .map_or(prompt, |(_, neu)| neu);
    let (woerter, bigrams) = auto_suchwoerter(suchtext);
    if woerter.is_empty() {
        return Vec::new();
    }
    let Ok(notizen) = notizen_fuer_auto_suche(w, klasse, ausschliessen) else {
        return Vec::new();
    };
    let mut treffer: Vec<(usize, usize, String)> = Vec::new();
    let mut gelesen = 0usize;
    for n in &notizen {
        gelesen = gelesen.saturating_add(n.text.len());
        if gelesen > MAX_SUCHE_GESAMT {
            break;
        }
        let kopf = format!("{} {} {}", n.titel, n.id, n.tags.join(" ")).to_lowercase();
        let text = n.text.to_lowercase();
        let mut score = 0usize;
        let mut kopf_treffer = 0usize;
        for bg in &bigrams {
            if kopf.contains(bg.as_str()) {
                score += 12;
                kopf_treffer += 1;
            } else if text.contains(bg.as_str()) {
                score += 6;
            }
        }
        for w in &woerter {
            if kopf.contains(w.as_str()) {
                score += 5;
                kopf_treffer += 1;
            } else if text.contains(w.as_str()) {
                score += 2;
            }
        }
        if score >= AUTO_MIN_SCORE {
            treffer.push((score, kopf_treffer, n.id.clone()));
        }
    }
    treffer.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    treffer
        .into_iter()
        .take(AUTO_MAX_TREFFER)
        .map(|(_, _, id)| id)
        .collect()
}

// ---------- Routen ----------

fn fehler_antwort(zustand: &AppState, pfad: &str, fehler: WissenFehler) -> Response {
    match fehler {
        WissenFehler::NichtEingerichtet => json_fehler_code(
            StatusCode::CONFLICT,
            json!({"error": MELDUNG_FEHLT, "configured": false, "code": "not_configured"}),
        ),
        WissenFehler::Ungueltig(detail) => {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, &detail, pfad);
            json_fehler(StatusCode::BAD_REQUEST, MELDUNG_UNGUELTIG)
        }
        WissenFehler::NichtGefunden => json_fehler(StatusCode::NOT_FOUND, MELDUNG_NICHT_GEFUNDEN),
        WissenFehler::Verweigert => json_fehler(StatusCode::FORBIDDEN, MELDUNG_FIRMA_ODER_SCOPE),
        WissenFehler::ZuGross => json_fehler(StatusCode::PAYLOAD_TOO_LARGE, MELDUNG_ZU_GROSS),
        WissenFehler::Intern(detail) => {
            audit_fehler(zustand, "knowledge", &detail, Some(pfad));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        }
    }
}

async fn ausfuehren<F>(zustand: &AppState, pfad: &str, arbeit: F) -> Response
where
    F: FnOnce() -> Result<Value, WissenFehler> + Send + 'static,
{
    match tokio::task::spawn_blocking(arbeit).await {
        Ok(Ok(wert)) => Json(wert).into_response(),
        Ok(Err(fehler)) => fehler_antwort(zustand, pfad, fehler),
        Err(f) => fehler_antwort(zustand, pfad, WissenFehler::Intern(f.to_string())),
    }
}

/// `GET /api/knowledge`: `{configured, notes[], denied[], message?}`. Ohne Registry
/// `configured: false` und `message`.
pub(super) async fn liste(State(zustand): State<AppState>) -> Response {
    ausfuehren(&zustand, "/api/knowledge", || {
        let w = match wurzeln() {
            Ok(w) => w,
            Err(WissenFehler::NichtEingerichtet) => {
                return Ok(json!({"configured": false, "message": MELDUNG_FEHLT, "notes": []}));
            }
            Err(f) => return Err(f),
        };
        let notizen = alle_notizen(&w, false)?;
        let zusatz = pflege::Zusatz::laden();
        let health = gesundheit_aus(&notizen, time::OffsetDateTime::now_utc().date());
        Ok(json!({
            "configured": true,
            "notes": notizen.iter().map(|n| angereichert(n, &zusatz)).collect::<Vec<_>>(),
            "health": health,
            "writable": w.schreiben,
            "denied": w.verweigert,
            "denied_text": if w.verweigert.contains(&"firma") { Value::from(MELDUNG_FIRMA) } else { Value::Null },
        }))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NotizAbfrage {
    id: String,
}

/// `GET /api/knowledge/note?id=<scope>/<pfad>.md`: Notiz ohne Kopfdaten samt SHA-256 der Datei.
pub(super) async fn notiz(
    State(zustand): State<AppState>,
    abfrage: Result<Query<NotizAbfrage>, QueryRejection>,
) -> Response {
    const PFAD: &str = "/api/knowledge/note";
    let Ok(Query(abfrage)) = abfrage else {
        return fehler_antwort(
            &zustand,
            PFAD,
            WissenFehler::Ungueltig("Invalid query".into()),
        );
    };
    ausfuehren(&zustand, PFAD, move || {
        let w = wurzeln()?;
        let (scope, teile, pfad) = aufloesen(&w, &abfrage.id, false)?;
        let teile_ref: Vec<&str> = teile.iter().map(String::as_str).collect();
        let inhalt = match datei_lesen(&pfad, MAX_NOTIZ) {
            Ok(Some(inhalt)) => inhalt,
            Ok(None) => return Err(WissenFehler::ZuGross),
            Err(_) => return Err(WissenFehler::NichtGefunden),
        };
        let heute = time::OffsetDateTime::now_utc().date().to_string();
        let mut n = notiz_bauen(scope, &teile_ref, Some(inhalt), &heute);
        // Projekt wie in der Liste ableiten (gleiche Regeln, ganze Menge).
        let alle = alle_notizen(&w, false)?;
        if let Some(x) = alle.iter().find(|x| x.id == n.id) {
            n.projekt = x.projekt.clone();
            n.projekt_gesetzt = x.projekt_gesetzt;
        }
        let zusatz = pflege::Zusatz::laden();
        let mut wert = angereichert(&n, &zusatz);
        wert["configured"] = Value::Bool(true);
        wert["tags"] = json!(n.tags);
        wert["text"] = Value::String(n.text.clone());
        wert["sha256"] = Value::String(n.sha256.clone());
        wert["writable"] =
            Value::Bool(n.art == "aktuell" && w.schreiben.contains(&SCOPES[scope].0));
        wert["conflicts"] = Value::Array(
            kopf::widersprueche(&n.text)
                .iter()
                .map(|b| {
                    let aussage = |a: &Option<kopf::Aussage>| {
                        a.as_ref().map_or(
                            Value::Null,
                            |a| json!({"text": kopf::aussage_text(a), "source": a.quelle}),
                        )
                    };
                    json!({
                        "date": b.datum,
                        "a": aussage(&b.a),
                        "b": aussage(&b.b),
                        "lines": b.zeilen.join("\n"),
                    })
                })
                .collect(),
        );
        Ok(wert)
    })
    .await
}

/// Loest eine Notizkennung zu Scope, Teilen und Dateipfad auf; jeden Teil ohne Symlink-Folgen.
/// Mit `schreiben` muss der Scope beschreibbar und die Notiz aktuell sein (kein Archiv, keine
/// Tagesnotiz).
pub(super) fn aufloesen(
    w: &Wurzeln,
    id: &str,
    schreiben: bool,
) -> Result<(usize, Vec<String>, PathBuf), WissenFehler> {
    let (scope, teile) = kennung_pruefen(id)?;
    let ordner = SCOPES[scope].0;
    let Some((_, _, wurzel)) = w.lesbar.iter().find(|(o, _, _)| *o == ordner) else {
        return Err(WissenFehler::Verweigert);
    };
    if schreiben {
        if !w.schreiben.contains(&ordner) {
            return Err(WissenFehler::Verweigert);
        }
        if matches!(teile.get(1).copied(), Some("archiv" | "daily")) && teile.len() > 2 {
            return Err(WissenFehler::Ungueltig("Note is read-only".into()));
        }
    }
    let mut pfad = wurzel.clone();
    for (i, teil) in teile.iter().enumerate() {
        pfad.push(teil);
        let Ok(info) = std::fs::symlink_metadata(&pfad) else {
            return Err(WissenFehler::NichtGefunden);
        };
        let letzte = i + 1 == teile.len();
        if info.file_type().is_symlink() || (letzte != info.is_file()) {
            return Err(WissenFehler::NichtGefunden);
        }
    }
    Ok((scope, teile.iter().map(|t| (*t).to_owned()).collect(), pfad))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SuchAbfrage {
    q: String,
}

/// `GET /api/knowledge/search?q=…`: Teilstring ueber Titel, Schlagworte und Text; alle Woerter
/// muessen vorkommen. `{in_title[], in_text[], terms[]}`, Fundsaetze gefiltert.
pub(super) async fn suche(
    State(zustand): State<AppState>,
    abfrage: Result<Query<SuchAbfrage>, QueryRejection>,
) -> Response {
    const PFAD: &str = "/api/knowledge/search";
    let Ok(Query(abfrage)) = abfrage else {
        return fehler_antwort(
            &zustand,
            PFAD,
            WissenFehler::Ungueltig("Invalid query".into()),
        );
    };
    let q = abfrage.q.trim().to_owned();
    if q.is_empty() || q.chars().count() > MAX_ANFRAGE || q.chars().any(char::is_control) {
        return fehler_antwort(
            &zustand,
            PFAD,
            WissenFehler::Ungueltig("Invalid search query".into()),
        );
    }
    ausfuehren(&zustand, PFAD, move || suchen(&wurzeln()?, &q)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::katalog::RegistryQuelle;

    fn test_pfade(home: &Path, repo: &Path) -> KatalogPfade {
        KatalogPfade {
            home: home.to_path_buf(),
            konfig: Value::Null,
            registry_pfad: repo.join("ai/environment.json"),
            registry_quelle: RegistryQuelle::Konfig,
            ai: repo.join("ai"),
            repo: repo.to_path_buf(),
        }
    }

    #[test]
    fn sources_json_bevorzugt_kalnor_config_und_fail_closed() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let konfig = home.join(".config/kalnor");
        let fremd = home.join(".config/fremd");
        let repo = home.join("wissen");
        let extra = home.join("extra");
        std::fs::create_dir_all(&konfig).unwrap();
        std::fs::create_dir_all(&fremd).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&extra).unwrap();

        std::fs::write(
            fremd.join("sources.json"),
            json!({"sources": {"public": {"root": extra, "read": true, "write": false}}})
                .to_string(),
        )
        .unwrap();
        let pfade = test_pfade(&home, &repo);
        // Ohne KALNOR_CONFIG/sources.json gilt die eingerichtete Registry-Wurzel fuer alle drei Scopes.
        let w = wurzeln_mit(Some(&konfig), &pfade).unwrap();
        assert_eq!(w.lesbar.len(), 3);

        // Mit KALNOR_CONFIG/sources.json gilt ausschliesslich diese Datei.
        std::fs::write(
            konfig.join("sources.json"),
            json!({"sources": {"private": {"root": extra, "read": true, "write": true}}})
                .to_string(),
        )
        .unwrap();
        let w = wurzeln_mit(Some(&konfig), &pfade).unwrap();
        assert_eq!(w.lesbar.len(), 1);
        assert_eq!(w.lesbar[0].0, "private");
        assert_eq!(w.lesbar[0].2, extra);
        assert_eq!(w.schreiben, vec!["private"]);

        // Defektes KALNOR_CONFIG/sources.json sperrt fail-closed.
        std::fs::write(konfig.join("sources.json"), "{kaputt").unwrap();
        let w = wurzeln_mit(Some(&konfig), &pfade).unwrap();
        assert!(w.lesbar.is_empty());
        assert!(w.schreiben.is_empty());
    }

    #[test]
    fn hat_widerspruch_ignoriert_codebloecke() {
        assert!(!hat_widerspruch(
            "Beispiel:\n```\n> KONFLIKT (2026-07-31):\n> A sagt X.\n```\n"
        ));
        assert!(!hat_widerspruch("~~~\n> KONFLIKT: test\n~~~\n"));
        assert!(hat_widerspruch("Text\n> KONFLIKT: real conflict\n"));
        assert!(hat_widerspruch("  > KONFLIKT (2026-12-25): indented\n"));
    }

    #[test]
    fn auto_kontext_notizen_respektiert_relevanz_archiv_und_datenschutz() {
        let t = tempfile::tempdir().unwrap();
        let pub_dir = t.path().join("public/wissen");
        let work_dir = t.path().join("work/wissen");
        let priv_dir = t.path().join("private/projekte");
        let arch_dir = t.path().join("private/archiv");
        let daily_dir = t.path().join("private/daily");
        for d in [&pub_dir, &work_dir, &priv_dir, &arch_dir, &daily_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            priv_dir.join("produktnamen-acme-nova.md"),
            "---\ntitle: Acme Nova Design\nstatus: draft\n---\n# Acme Nova\n\nApp Design Richtlinien und Farbpalette fuer Acme Nova.",
        )
        .unwrap();
        std::fs::write(
            arch_dir.join("alt-acme-nova.md"),
            "# Acme Nova Archiv\nAlte App Design Richtlinien.",
        )
        .unwrap();
        std::fs::write(
            daily_dir.join("2026-12-25.md"),
            "# Daily\nAcme Nova Design besprochen.",
        )
        .unwrap();
        std::fs::write(
            priv_dir.join("index.md"),
            "# Index\nAcme Nova App Design Richtlinien.",
        )
        .unwrap();
        std::fs::write(
            priv_dir.join("pflege-log.md"),
            "# Pflege-Log\nAcme Nova App Design Richtlinien.",
        )
        .unwrap();
        std::fs::write(
            pub_dir.join("design-basis.md"),
            "---\ntitle: Acme Nova Public Guide\nstatus: draft\n---\n# Acme Nova Public Guide\n\nPublic app design overview.",
        )
        .unwrap();
        std::fs::write(
            work_dir.join("intern.md"),
            "# Intern\nAcme Nova internes App Design Dokument.",
        )
        .unwrap();
        let w = Wurzeln {
            lesbar: vec![
                ("public", "oeffentlich", t.path().to_path_buf()),
                ("work", "firma", t.path().to_path_buf()),
                ("private", "privat", t.path().to_path_buf()),
            ],
            schreiben: vec![],
            verweigert: vec![],
            repo: t.path().to_path_buf(),
        };
        let prompt = "Kannst Du mir die App Design Richtlinien von acme nova raussuchen?";

        let abo = auto_kontext_notizen_in(&w, prompt, "subscription", &[]);
        assert!(
            abo.contains(&"private/projekte/produktnamen-acme-nova.md".to_owned()),
            "{abo:?}"
        );
        assert!(
            !abo.iter().any(|id| id.contains("/archiv/")
                || id.contains("/daily/")
                || id.ends_with("/index.md")
                || id.ends_with("/pflege-log.md")),
            "{abo:?}"
        );

        let extern_res = auto_kontext_notizen_in(&w, prompt, "external", &[]);
        assert_eq!(extern_res, vec!["public/wissen/design-basis.md"]);

        let ausschl = vec!["private/projekte/produktnamen-acme-nova.md".to_owned()];
        let ohne = auto_kontext_notizen_in(&w, prompt, "subscription", &ausschl);
        assert!(!ohne.iter().any(|id| id == &ausschl[0]), "{ohne:?}");

        assert!(
            auto_kontext_notizen_in(&w, "Hallo, wie geht es dir?", "subscription", &[]).is_empty()
        );

        let wrapped = format!(
            "{}new section with agy (gemini-pro-orchestrator-neon)]\n\
             Nutzer: Wie funktioniert kalnor router antigravity?\n\
             Assistent: kalnor antigravity router details\n\n\
             {}\n\
             Kannst Du mir die App Design Richtlinien von acme nova raussuchen?",
            super::super::KONTEXT_KOPF_PRAEFIX,
            super::super::KONTEXT_ANFRAGE_MARKE
        );
        let wrapped_res = auto_kontext_notizen_in(&w, &wrapped, "subscription", &[]);
        assert!(
            wrapped_res.contains(&"private/projekte/produktnamen-acme-nova.md".to_owned()),
            "{wrapped_res:?}"
        );
    }
}
