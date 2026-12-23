//! Gespraeche ohne Projekt ("Allgemein"): der Server legt je Gespraech einen leeren
//! Ordner an. Zugriff ist dort immer `none`; der Ordner dient nur als Arbeitsverzeichnis
//! des Kindprozesses und als Anker fuer Folgeauftraege.
//!
//! Ort: `web.v1.json` im Konfigurationsordner (`{"general_dir": "~/..."}`), Vorgabe
//! `~/Kalnor/Allgemein`. Je Gespraech ein Unterordner `JJJJ-MM-TT-<hex>` (0700).

use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{pruefe_cwd, zufalls_hex};

/// Neutrale Vorgabe unter `$HOME`.
const VORGABE: &str = "Kalnor/Allgemein";
const DATEI: &str = "web.v1.json";
/// Markierung im Gespraechsordner: sie macht ein Gespraech unabhaengig von spaeteren
/// Konfigurationsaenderungen als "Allgemein" erkennbar.
const MARKE: &str = ".kalnor-allgemein";
/// Name, den die Oberflaeche statt des Pfads zeigt.
pub(super) const ANZEIGE: &str = "Allgemein";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Konfig {
    general_dir: Option<String>,
    /// Recherche im eigenen Browser in Gespraechen ohne Projekt (Standard aus).
    recherche_ohne_projekt: Option<bool>,
    /// Terminal in der App erlaubt (Vorgabe: aus).
    terminal_enabled: Option<bool>,
    /// Anzeigewaehrung fuer Geldbetraege: "EUR" (Standard) oder "USD".
    anzeige_waehrung: Option<String>,
}

/// Waehlbare Anzeigewaehrungen; die erste ist der Standard.
pub(super) const WAEHRUNGEN: [&str; 2] = ["EUR", "USD"];

/// Ob der Ordner ein Allgemein-Gespraech ist (Markierungsdatei vorhanden).
pub(super) fn ist_allgemein(cwd: &Path) -> bool {
    cwd.join(MARKE).is_file()
}

/// Konfigurierte Wurzel (noch nicht angelegt), geprueft gegen Home und geschuetzte Pfade.
pub(super) fn wurzel(home: &Path, daten: &Path) -> Result<PathBuf, String> {
    let roh = match crate::konfig::konfig_verzeichnis().map(|k| k.join(DATEI)) {
        Some(datei) if datei.exists() => {
            let text = std::fs::read_to_string(&datei)
                .map_err(|fehler| format!("{DATEI} could not be read: {fehler}"))?;
            let konfig: Konfig = serde_json::from_str(&text)
                .map_err(|fehler| format!("{DATEI} is invalid: {fehler}"))?;
            konfig.general_dir
        }
        _ => None,
    };
    let roh = roh.unwrap_or_else(|| VORGABE.to_owned());
    // "~/x" und relative Angaben meinen Pfade unter HOME.
    let pfad = match roh.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if Path::new(&roh).is_absolute() => PathBuf::from(&roh),
        None => home.join(&roh),
    };
    wurzel_pruefen(&pfad, home, daten)
}

fn wurzel_pruefen(pfad: &Path, home: &Path, daten: &Path) -> Result<PathBuf, String> {
    if pfad
        .components()
        .any(|teil| matches!(teil, std::path::Component::ParentDir))
    {
        return Err("Conversation folder must not contain ..".to_owned());
    }
    let home_kanonisch = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    if !pfad.starts_with(home) && !pfad.starts_with(&home_kanonisch) {
        return Err("Conversation folder must be under $HOME".to_owned());
    }
    // Vor dem Anlegen: nichts erzeugen, das Geschuetztes (Datenordner, Konfiguration,
    // Registry, Schluessel) enthaelt oder darin liegt.
    let geschuetzt = crate::konfig::geschuetzte_pfade_mit(daten.to_path_buf())
        .map_err(|_| "protected paths could not be determined".to_owned())?;
    crate::konfig::ueberschneidung_pruefen(
        &[("Gesprächsordner".to_owned(), pfad.to_path_buf())],
        &geschuetzt,
        "Gespräche ohne Projekt",
    )
    .map_err(|fehler| format!("{}: {fehler}", super::CWD_GESCHUETZT_PRAEFIX))?;
    Ok(pfad.to_path_buf())
}

/// Legt den Ordner eines neuen Gespraechs an (0700, Markierungsdatei) und prueft ihn
/// mit derselben `pruefe_cwd` wie jeden Arbeitsordner.
pub(super) fn gespraech_anlegen(
    wurzel: &Path,
    home: &Path,
    daten: &Path,
) -> Result<PathBuf, String> {
    let mut baum = std::fs::DirBuilder::new();
    baum.recursive(true).mode(0o700);
    baum.create(wurzel)
        .map_err(|fehler| format!("Could not create conversation folder: {fehler}"))?;
    let tag = tag_text();
    let mut einzeln = std::fs::DirBuilder::new();
    einzeln.mode(0o700);
    for _ in 0..5 {
        let kennung = zufalls_hex(3).map_err(|fehler| fehler.to_string())?;
        let ordner = wurzel.join(format!("{tag}-{kennung}"));
        match einzeln.create(&ordner) {
            Ok(()) => {
                std::fs::write(ordner.join(MARKE), b"")
                    .map_err(|fehler| format!("Could not create conversation folder: {fehler}"))?;
                let kanonisch = pruefe_cwd(&ordner.to_string_lossy(), home, daten)?;
                return Ok(kanonisch);
            }
            Err(fehler) if fehler.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(fehler) => return Err(format!("Could not create conversation folder: {fehler}")),
        }
    }
    Err("Could not create conversation folder: identifier already in use".to_owned())
}

fn tag_text() -> String {
    let jetzt = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}",
        jetzt.year(),
        u8::from(jetzt.month()),
        jetzt.day()
    )
}

/// Ob Gespraeche ohne Projekt den Recherche-Browser bekommen duerfen (Standard aus). Fail-closed:
/// eine fehlende, nicht lesbare oder ungueltige Datei heisst aus.
pub(super) fn recherche_erlaubt() -> bool {
    let Some(datei) = crate::konfig::konfig_verzeichnis().map(|k| k.join(DATEI)) else {
        return false;
    };
    std::fs::read_to_string(datei)
        .ok()
        .and_then(|text| serde_json::from_str::<Konfig>(&text).ok())
        .and_then(|konfig| konfig.recherche_ohne_projekt)
        .unwrap_or(false)
}

/// Setzt `recherche_ohne_projekt` in `web.v1.json` (atomar; alle anderen Felder bleiben). Eine
/// vorhandene, aber ungueltige Datei wird nie ueberschrieben. Fehler sind feste Texte.
pub(super) fn recherche_setzen(an: bool) -> Result<(), &'static str> {
    feld_setzen("recherche_ohne_projekt", serde_json::json!(an))
}

/// Anzeigewaehrung (Standard EUR); fehlende, unlesbare oder unbekannte Angaben heissen EUR.
pub(super) fn waehrung_lesen() -> &'static str {
    let Some(datei) = crate::konfig::konfig_verzeichnis().map(|k| k.join(DATEI)) else {
        return WAEHRUNGEN[0];
    };
    std::fs::read_to_string(datei)
        .ok()
        .and_then(|text| serde_json::from_str::<Konfig>(&text).ok())
        .and_then(|konfig| konfig.anzeige_waehrung)
        .and_then(|w| WAEHRUNGEN.iter().copied().find(|k| *k == w))
        .unwrap_or(WAEHRUNGEN[0])
}

/// Setzt `anzeige_waehrung` (nur aus `WAEHRUNGEN`); alle anderen Felder bleiben.
pub(super) fn waehrung_setzen(waehrung: &str) -> Result<(), &'static str> {
    if !WAEHRUNGEN.contains(&waehrung) {
        return Err("Unknown currency");
    }
    feld_setzen("anzeige_waehrung", serde_json::json!(waehrung))
}

fn feld_setzen(feld: &str, neu: serde_json::Value) -> Result<(), &'static str> {
    let ordner = crate::konfig::konfig_verzeichnis().ok_or("Konfigurationsordner unbekannt")?;
    let ziel = ordner.join(DATEI);
    let mut wert = if ziel.exists() {
        let text = std::fs::read_to_string(&ziel).map_err(|_| "web.v1.json nicht lesbar")?;
        serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .filter(serde_json::Value::is_object)
            .ok_or("web.v1.json ist ungültig; nichts geschrieben")?
    } else {
        serde_json::json!({})
    };
    wert[feld] = neu;
    let mut text = serde_json::to_string_pretty(&wert).map_err(|_| "Konfiguration ungültig")?;
    text.push('\n');
    std::fs::create_dir_all(&ordner).map_err(|_| "Konfigurationsordner nicht schreibbar")?;
    crate::kette::dateien::atomar_schreiben(&ziel, text.as_bytes())
        .map_err(|_| "web.v1.json konnte nicht geschrieben werden")
}

/// Ob das Terminal in der App erlaubt ist. Jeder Fehler (Datei fehlt, unlesbar, ungueltig)
/// heisst "aus": Das Terminal ist Codeausfuehrung und braucht eine ausdrueckliche Freigabe.
pub(super) fn terminal_erlaubt() -> bool {
    let Some(datei) = crate::konfig::konfig_verzeichnis().map(|k| k.join(DATEI)) else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(datei) else {
        return false;
    };
    serde_json::from_str::<Konfig>(&text)
        .ok()
        .and_then(|konfig| konfig.terminal_enabled)
        .unwrap_or(false)
}

/// Schreibt `terminal_enabled` in `web.v1.json` (0600, atomar ueber eine Nachbardatei) und
/// laesst alle anderen Felder unveraendert.
pub(super) fn terminal_setzen(an: bool) -> Result<(), String> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let ordner = crate::konfig::konfig_verzeichnis()
        .ok_or_else(|| "Konfigurationsordner nicht bestimmbar".to_owned())?;
    std::fs::create_dir_all(&ordner)
        .map_err(|fehler| format!("{DATEI} nicht schreibbar: {fehler}"))?;
    let datei = ordner.join(DATEI);
    let mut wert = if datei.exists() {
        let text = std::fs::read_to_string(&datei)
            .map_err(|fehler| format!("{DATEI} nicht lesbar: {fehler}"))?;
        serde_json::from_str::<serde_json::Value>(&text)
            .map_err(|fehler| format!("{DATEI} ungültig: {fehler}"))?
    } else {
        serde_json::json!({})
    };
    let Some(objekt) = wert.as_object_mut() else {
        return Err(format!("Invalid {DATEI}: expected an object"));
    };
    objekt.insert("terminal_enabled".to_owned(), serde_json::Value::Bool(an));
    let neu = ordner.join(format!("{DATEI}.neu"));
    let _ = std::fs::remove_file(&neu);
    let mut ziel = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&neu)
        .map_err(|fehler| format!("{DATEI} nicht schreibbar: {fehler}"))?;
    let text = serde_json::to_string_pretty(&wert).map_err(|fehler| fehler.to_string())?;
    ziel.write_all(text.as_bytes())
        .and_then(|()| ziel.write_all(b"\n"))
        .and_then(|()| ziel.sync_all())
        .map_err(|fehler| format!("{DATEI} nicht schreibbar: {fehler}"))?;
    std::fs::rename(&neu, &datei).map_err(|fehler| format!("{DATEI} nicht schreibbar: {fehler}"))
}
