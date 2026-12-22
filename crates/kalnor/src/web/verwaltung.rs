//! Verwaltung von Gespraechen und Projekten (GUI-Konzept P2a).
//!
//! Zwei kleine JSON-Dateien, das Ledger bleibt unberuehrt (append-only, Hash-Kette):
//!
//! - `gespraeche.v1.json` im Datenordner: Metadaten je Gespraech (Titel, angeheftet, Lesemarker,
//!   Archiv, Papierkorb, manuelle Projektzuordnung) und die Fristen. Das sind Zustand und
//!   Verlauf, keine Einstellung; darum im Datenordner.
//! - `projects.v1.json` im Konfigurationsordner (`KALNOR_CONFIG`, ohne ihn der Datenordner): die
//!   Projekt-Registry. Projekte sind bewusst gepflegte Angaben wie die anderen `*.v1.json`.
//!
//! Ein Gespraech ist der Eintrag der Liste: der Wurzellauf einer Folgekette (Schluessel = dessen
//! `run_id`), samt Schrittlaeufen von Ketten. Die automatische Projektzuordnung (Ordner) macht
//! der Client auf den Anzeigepfaden; der Server speichert nur die manuelle Zuordnung.
//!
//! Loeschen ist zweistufig: Archiv (nur Markierung) und Papierkorb (30 Tage, dann endgueltig).
//! Endgueltig entfernt Rohablage, Klartextkopien, Bilder, Sitzungsdatei und eine unveraenderte Arbeitskopie des
//! Gespraechs. Die Ereignisse im Ledger lassen sich nicht loeschen (Trigger, Hash-Kette): das
//! Gespraech bleibt dort mit Kosten und Auftragstext, ist aber ausgeblendet (Grabstein).

mod liste;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

use axum::Json;
use axum::Router;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPfad, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use rustix::fs::{AtFlags, Dir, Mode, OFlags, open, unlinkat};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

use super::{AppState, audit_lokal, json_fehler};
use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protokoll::RunId;

const DATEI_GESPRAECHE: &str = "gespraeche.v1.json";
const DATEI_PROJEKTE: &str = "projects.v1.json";
const VORGABE_TAGE: u32 = 30;
const MAX_TITEL: usize = 120;
const MAX_NAME: usize = 60;
const MAX_PFAD: usize = 1024;
const MAX_PROJEKTE: usize = 200;
const MAX_INSTRUCTIONS_BYTES: usize = 16 * 1024;
const MAX_MODELL_ZEICHEN: usize = 128;
const MAX_DEFAULT_MCP: usize = 64;
const MAX_PINNED_NOTES: usize = 20;
const MAX_PINNED_NOTE_PFAD: usize = 256;
const ZUGRIFF_STUFEN: &[&str] = &["none", "read", "write", "exec"];
pub(super) const PROJEKT_KONTEXT_START: &str = "--- KALNOR-PROJEKT-KONTEXT ---";
pub(super) const PROJEKT_KONTEXT_ENDE: &str = "--- ENDE KALNOR-PROJEKT-KONTEXT ---";
/// Auto-Archiv und Papierkorb-Frist laufen hoechstens stuendlich (und beim ersten Abruf).
const SWEEP_ABSTAND_S: i64 = 3600;

/// Symbole fuer Projekte: nur Namen aus dem vorhandenen Icon-Satz (`#i-<name>` in index.html).
pub(super) const SYMBOLE: &[&str] = &[
    "folder", "git", "file", "message", "chart", "terminal", "wissen", "shield", "gauge", "route",
    "flag", "gear", "list", "eye", "lock", "clock",
];

static SPERRE: Mutex<()> = Mutex::new(());
static LETZTER_SWEEP: AtomicI64 = AtomicI64::new(0);

type Ergebnis<T> = Result<T, Fehl>;

/// HTTP-Status und fester Text; nie Pfade oder Dateiinhalte.
#[derive(Debug)]
pub(super) struct Fehl(StatusCode, &'static str);

impl Fehl {
    fn eingabe(text: &'static str) -> Self {
        Self(StatusCode::BAD_REQUEST, text)
    }
    fn nicht_gefunden(text: &'static str) -> Self {
        Self(StatusCode::NOT_FOUND, text)
    }
    fn konflikt(text: &'static str) -> Self {
        Self(StatusCode::CONFLICT, text)
    }
    fn intern(text: &'static str) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, text)
    }
}

// ---------- Datenmodell ----------

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub(super) struct Meta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) title: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) pinned: bool,
    /// Ausdruecklich "als ungelesen markiert".
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) unread: bool,
    /// Zuletzt geoeffnet (Server-Zeit); neuere Antworten gelten danach als ungelesen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) read_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) archived_at: Option<String>,
    /// `auto` bei Auto-Archiv.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) archived_by: Option<String>,
    /// Auto-Archiv wartet auf den Hinweis beim naechsten Start.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) notice: bool,
    /// Wiederhergestellt: das Auto-Archiv laesst das Gespraech fuer die Frist in Ruhe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) kept_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) trashed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) purged_at: Option<String>,
    /// Exakte Auswahl beim Verschieben in den Papierkorb; alte Einträge werden
    /// mit der damaligen Gruppierung zum Ablagezeitpunkt gelesen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    members: Option<Vec<String>>,
    /// Projekt-ID oder `none` (ausdruecklich ohne Projekt); sonst gilt die Ordner-Ableitung.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) project: Option<String>,
    /// Serverseitiges Schloss: dieses Gespraech darf nie auf ein Online-Backend wechseln.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) local_only: bool,
}

fn is_false(wert: &bool) -> bool {
    !*wert
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Einstellungen {
    /// 0 = aus.
    auto_archive_days: u32,
    trash_days: u32,
}

impl Default for Einstellungen {
    fn default() -> Self {
        Self {
            auto_archive_days: VORGABE_TAGE,
            trash_days: VORGABE_TAGE,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Gespraeche {
    version: u32,
    /// Erster Start mit Verwaltung: aeltere Gespraeche gelten nie als ungelesen.
    baseline: String,
    #[serde(default)]
    settings: Einstellungen,
    #[serde(default)]
    pub(super) conversations: BTreeMap<String, Meta>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct Projekt {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) icon: String,
    /// Absoluter, kanonischer Ordner; Projekte ohne Ordner sind erlaubt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) folder: Option<String>,
    /// Projekt-Instruktionen (geheimnisgefiltert, max. 16 KiB, NUL-frei).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) instructions: Option<String>,
    /// Standard-Backend fuer neue Laeufe in diesem Projekt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) default_backend: Option<String>,
    /// Standard-Modell fuer neue Laeufe in diesem Projekt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) default_model: Option<String>,
    /// Standard-Zugriffsstufe (`none|read|write|exec`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) default_access: Option<String>,
    /// Standard-MCP-Server fuer neue Laeufe in diesem Projekt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) default_mcp: Vec<String>,
    /// Angeheftete Wissensnotizen (relative Pfade ohne Traversal).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) pinned_notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Projekte {
    version: u32,
    /// Die Reihenfolge der Liste ist die Reihenfolge in der Oberflaeche.
    pub(super) projects: Vec<Projekt>,
}

impl Default for Projekte {
    fn default() -> Self {
        Self {
            version: 1,
            projects: Vec::new(),
        }
    }
}

fn zeit_text(zeit: OffsetDateTime) -> String {
    zeit.format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

fn zeit_lesen(text: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text, &Rfc3339).ok()
}

// ---------- Speicher ----------

fn pfad_gespraeche(daten: &Path) -> PathBuf {
    daten.join(DATEI_GESPRAECHE)
}

/// Orte der beiden Dateien; die Registry liegt im Konfigurationsordner, ohne ihn im Datenordner.
#[derive(Clone)]
pub(super) struct Ort {
    daten: PathBuf,
    projekte: PathBuf,
}

impl Ort {
    pub(super) fn neu(daten: &Path) -> Self {
        Self {
            daten: daten.to_path_buf(),
            projekte: crate::konfig::konfig_verzeichnis()
                .unwrap_or_else(|| daten.to_path_buf())
                .join(DATEI_PROJEKTE),
        }
    }
}

fn datei_lesen<T: for<'a> Deserialize<'a>>(pfad: &Path) -> Ergebnis<Option<T>> {
    match std::fs::read_to_string(pfad) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|_| Fehl::intern("Verwaltungsdatei ist ungültig; nichts wurde überschrieben")),
        Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Fehl::intern("Verwaltungsdatei nicht lesbar")),
    }
}

/// Ein Grabstein sperrt den Rohtext sofort, auch vor der Altbestandsbereinigung.
/// Die Wurzel kann mehrere Folgeauftraege oder Kettenschritte zurueckliegen.
/// Bei kaputten Metadaten oder Zyklen bleibt nur die geschwaerzte Ledger-Sicht.
pub(super) fn rohtext_erlaubt(ledger: &SqliteLedger, daten: &Path, run_id: &RunId) -> bool {
    let gespraeche = match datei_lesen::<Gespraeche>(&pfad_gespraeche(daten)) {
        Ok(Some(g)) => g,
        Ok(None) => return true,
        Err(_) => return false,
    };
    if !gespraeche
        .conversations
        .values()
        .any(|m| m.purged_at.is_some())
    {
        return true;
    }
    let mut aktuell = run_id.clone();
    let mut gesehen = HashSet::new();
    while gesehen.insert(aktuell.clone()) {
        if let Some(m) = gespraeche.conversations.get(aktuell.as_str())
            && m.purged_at.is_some()
        {
            if aktuell == *run_id || m.members.is_none() {
                return false;
            }
            // Erst eine zum Ledger passende Auswahl belegt, dass ein überlebender
            // Seitenzweig Rohtext behalten darf. Ein beschädigter Grabstein sperrt ihn.
            let Ok(laeufe) = laeufe_lesen(ledger) else {
                return false;
            };
            let Ok(zeilen) = eintraege_bauen(&laeufe, &gespraeche.conversations) else {
                return false;
            };
            return zeilen.iter().any(|e| {
                gespraeche
                    .conversations
                    .get(&e.wurzel)
                    .is_none_or(|meta| meta.purged_at.is_none())
                    && e.laeufe.iter().any(|&i| laeufe[i].id == run_id.as_str())
            });
        }
        let Ok(ereignisse) = ledger.ereignisse_gefiltert(&aktuell) else {
            return false;
        };
        let Some(eltern) = super::vorgaenger_id(&ereignisse) else {
            return true;
        };
        let Ok(id) = RunId::parse(&eltern) else {
            return false;
        };
        aktuell = id;
    }
    false
}

/// Prueft serverseitig, ob ein Lauf (oder ein Vorfahre/die Wurzel seines Gespraechs)
/// als `local_only` gesperrt ist. Fail-closed: bei unlesbarer/kaputter Verwaltungsdatei
/// wird ein Fehler gemeldet.
pub(super) fn ist_local_only(
    ledger: &SqliteLedger,
    daten: &Path,
    run_id: &RunId,
) -> Result<bool, &'static str> {
    let gespraeche = match datei_lesen::<Gespraeche>(&pfad_gespraeche(daten)) {
        Ok(Some(g)) => g,
        Ok(None) => return Ok(false),
        Err(f) => return Err(f.1),
    };
    if !gespraeche.conversations.values().any(|m| m.local_only) {
        return Ok(false);
    }
    let mut aktuell = run_id.clone();
    let mut gesehen = HashSet::new();
    while gesehen.insert(aktuell.clone()) {
        if gespraeche
            .conversations
            .get(aktuell.as_str())
            .is_some_and(|m| m.local_only)
        {
            return Ok(true);
        }
        let ereignisse = ledger
            .ereignisse_gefiltert(&aktuell)
            .map_err(|_| "Ledger nicht lesbar")?;
        let Some(eltern) = super::vorgaenger_id(&ereignisse) else {
            return Ok(false);
        };
        let id = RunId::parse(&eltern).map_err(|_| "Ungültige Vorgänger-ID im Ledger")?;
        aktuell = id;
    }
    Err("Zyklus in der Gesprächskette")
}

/// Liefert alle als `local_only` gesperrten Gespraechswurzeln fuer die Listenansicht.
pub(super) fn local_only_wurzeln(daten: &Path) -> Result<HashSet<String>, &'static str> {
    let gespraeche = match datei_lesen::<Gespraeche>(&pfad_gespraeche(daten)) {
        Ok(Some(g)) => g,
        Ok(None) => return Ok(HashSet::new()),
        Err(f) => return Err(f.1),
    };
    Ok(gespraeche
        .conversations
        .into_iter()
        .filter_map(|(id, m)| m.local_only.then_some(id))
        .collect())
}

/// Setzt das serverseitige Schloss `local_only` fuer eine neue Gespraechswurzel.
pub(super) fn local_only_setzen(daten: &Path, run_id: &str) -> Ergebnis<()> {
    id_pruefen(run_id)?;
    gespraeche_aendern(daten, jetzt(), |g| {
        let m = g.conversations.entry(run_id.to_owned()).or_default();
        m.local_only = true;
        Ok(())
    })
}

fn datei_schreiben<T: Serialize>(pfad: &Path, wert: &T) -> Ergebnis<()> {
    let mut text = serde_json::to_string_pretty(wert)
        .map_err(|_| Fehl::intern("Verwaltungsdatei nicht schreibbar"))?;
    text.push('\n');
    if let Some(ordner) = pfad.parent() {
        std::fs::create_dir_all(ordner)
            .map_err(|_| Fehl::intern("Verwaltungsdatei nicht schreibbar"))?;
    }
    crate::kette::dateien::atomar_schreiben(pfad, text.as_bytes())
        .map_err(|_| Fehl::intern("Verwaltungsdatei nicht schreibbar"))
}

/// Liest die Gespraechsdatei; fehlt sie, entsteht sie mit der Baseline `jetzt`.
fn gespraeche_laden(daten: &Path, jetzt: OffsetDateTime) -> Ergebnis<Gespraeche> {
    let pfad = pfad_gespraeche(daten);
    if let Some(g) = datei_lesen::<Gespraeche>(&pfad)? {
        return Ok(g);
    }
    let neu = Gespraeche {
        version: 1,
        baseline: zeit_text(jetzt),
        settings: Einstellungen::default(),
        conversations: BTreeMap::new(),
    };
    datei_schreiben(&pfad, &neu)?;
    Ok(neu)
}

fn projekte_laden(datei: &Path) -> Ergebnis<Projekte> {
    Ok(datei_lesen::<Projekte>(datei)?.unwrap_or_default())
}

/// Lesen, aendern, schreiben unter einer Sperre. Leere Eintraege entfallen.
fn gespraeche_aendern<T>(
    daten: &Path,
    jetzt: OffsetDateTime,
    f: impl FnOnce(&mut Gespraeche) -> Ergebnis<T>,
) -> Ergebnis<T> {
    let _sperre = SPERRE.lock().unwrap_or_else(|e| e.into_inner());
    let mut g = gespraeche_laden(daten, jetzt)?;
    let ergebnis = f(&mut g)?;
    g.conversations.retain(|_, m| *m != Meta::default());
    datei_schreiben(&pfad_gespraeche(daten), &g)?;
    Ok(ergebnis)
}

fn projekte_aendern<T>(datei: &Path, f: impl FnOnce(&mut Projekte) -> Ergebnis<T>) -> Ergebnis<T> {
    let _sperre = SPERRE.lock().unwrap_or_else(|e| e.into_inner());
    let mut p = projekte_laden(datei)?;
    let ergebnis = f(&mut p)?;
    datei_schreiben(datei, &p)?;
    Ok(ergebnis)
}

// ---------- Eingaben pruefen ----------

fn text_pruefen(wert: &Value, max: usize, was: &'static str) -> Ergebnis<String> {
    let Some(text) = wert.as_str() else {
        return Err(Fehl::eingabe(was));
    };
    let text = text.trim();
    if text.is_empty() || text.chars().count() > max || text.chars().any(char::is_control) {
        return Err(Fehl::eingabe(was));
    }
    Ok(text.to_owned())
}

fn symbol_pruefen(wert: &Value) -> Ergebnis<String> {
    match wert.as_str() {
        Some(name) if SYMBOLE.contains(&name) => Ok(name.to_owned()),
        _ => Err(Fehl::eingabe("Symbol ungültig")),
    }
}

/// Ordner eines Projekts: absolut, ohne `..`, kanonisch, wenn er existiert. Nicht der
/// Datenordner und nicht der Konfigurationsordner (dort liegen Zustand und Geheimnisse).
fn ordner_pruefen(wert: &Value, daten: &Path) -> Ergebnis<String> {
    let Some(roh) = wert.as_str() else {
        return Err(Fehl::eingabe("Ordner ungültig"));
    };
    let roh = roh.trim();
    // `~/x` ist die Anzeigeform der Liste (cwd_display); sie wird unter HOME aufgeloest.
    let erweitert = match roh.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(rest).to_string_lossy().into_owned()),
        None => Some(roh.to_owned()),
    };
    let Some(roh) = erweitert.as_deref() else {
        return Err(Fehl::eingabe("Ordner ungültig"));
    };
    if roh.is_empty() || roh.len() > MAX_PFAD || roh.contains('\0') || !roh.starts_with('/') {
        return Err(Fehl::eingabe("Ordner ungültig"));
    }
    if roh.split('/').any(|teil| teil == "..") {
        return Err(Fehl::eingabe("Ordner ungültig"));
    }
    let pfad: PathBuf = Path::new(roh)
        .components()
        .filter(|k| !matches!(k, std::path::Component::CurDir))
        .collect();
    let pfad = std::fs::canonicalize(&pfad).unwrap_or(pfad);
    let mut gesperrt = vec![daten.to_path_buf()];
    gesperrt.extend(crate::konfig::konfig_verzeichnis());
    for sperre in gesperrt {
        let sperre = std::fs::canonicalize(&sperre).unwrap_or(sperre);
        if pfad.starts_with(&sperre) {
            return Err(Fehl::eingabe("Ordner ist für Projekte nicht erlaubt"));
        }
    }
    if pfad == Path::new("/") {
        return Err(Fehl::eingabe("Ordner ungültig"));
    }
    Ok(pfad.to_string_lossy().into_owned())
}

fn projekt_id_neu(p: &Projekte) -> String {
    loop {
        let id = format!(
            "p_{}",
            crate::kette::dateien::zufall_hex(5).unwrap_or_else(|_| "0".repeat(10))
        );
        if !p.projects.iter().any(|x| x.id == id) {
            return id;
        }
    }
}

pub(super) fn projekt_id_gueltig(id: &str) -> bool {
    id.len() == 12
        && id.starts_with("p_")
        && id[2..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn instructions_pruefen(wert: &Value) -> Ergebnis<Option<String>> {
    if wert.is_null() {
        return Ok(None);
    }
    let Some(roh) = wert.as_str() else {
        return Err(Fehl::eingabe("Instruktionen ungültig"));
    };
    if roh.len() > MAX_INSTRUCTIONS_BYTES
        || roh.contains('\0')
        || roh
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(Fehl::eingabe("Instruktionen ungültig"));
    }
    let getrimmt = roh.trim();
    if getrimmt.is_empty() {
        return Ok(None);
    }
    Ok(Some(kalnor_geheimnis::filtern(getrimmt)))
}

fn default_backend_pruefen(wert: &Value) -> Ergebnis<Option<String>> {
    if wert.is_null() {
        return Ok(None);
    }
    let Some(roh) = wert.as_str() else {
        return Err(Fehl::eingabe("Standard-Backend ungültig"));
    };
    let name = roh.trim();
    if name.is_empty()
        || name.len() > 32
        || name.contains('\0')
        || name.chars().any(char::is_control)
        || crate::backend::Backend::parsen(Some(name)).is_err()
    {
        return Err(Fehl::eingabe("Standard-Backend ungültig"));
    }
    Ok(Some(name.to_owned()))
}

fn default_model_pruefen(wert: &Value) -> Ergebnis<Option<String>> {
    if wert.is_null() {
        return Ok(None);
    }
    let Some(roh) = wert.as_str() else {
        return Err(Fehl::eingabe("Standard-Modell ungültig"));
    };
    let modell = roh.trim();
    if modell.is_empty()
        || modell.chars().count() > MAX_MODELL_ZEICHEN
        || modell.starts_with('-')
        || !modell.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(Fehl::eingabe("Standard-Modell ungültig"));
    }
    Ok(Some(modell.to_owned()))
}

fn default_access_pruefen(wert: &Value) -> Ergebnis<Option<String>> {
    if wert.is_null() {
        return Ok(None);
    }
    match wert.as_str() {
        Some(stufe) if ZUGRIFF_STUFEN.contains(&stufe) => Ok(Some(stufe.to_owned())),
        _ => Err(Fehl::eingabe("Standard-Zugriff ungültig")),
    }
}

fn default_mcp_pruefen(wert: &Value) -> Ergebnis<Vec<String>> {
    if wert.is_null() {
        return Ok(Vec::new());
    }
    let Some(liste) = wert.as_array() else {
        return Err(Fehl::eingabe("Standard-MCP ungültig"));
    };
    if liste.len() > MAX_DEFAULT_MCP {
        return Err(Fehl::eingabe("Standard-MCP ungültig"));
    }
    let mut aus = Vec::with_capacity(liste.len());
    let mut gesehen = HashSet::new();
    for eintrag in liste {
        let Some(name) = eintrag.as_str() else {
            return Err(Fehl::eingabe("Standard-MCP ungültig"));
        };
        let ok = (1..=64).contains(&name.len())
            && !name.starts_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
        if !ok {
            return Err(Fehl::eingabe("Standard-MCP ungültig"));
        }
        if gesehen.insert(name.to_owned()) {
            aus.push(name.to_owned());
        }
    }
    Ok(aus)
}

fn pinned_note_pfad_ok(pfad: &str) -> bool {
    if pfad.is_empty()
        || pfad.len() > MAX_PINNED_NOTE_PFAD
        || pfad.starts_with('/')
        || pfad.starts_with('~')
        || pfad.contains(['\\', ':', '\0'])
        || pfad.chars().any(char::is_control)
    {
        return false;
    }
    let teile: Vec<&str> = pfad.split('/').collect();
    !teile.is_empty()
        && teile.len() <= 16
        && teile
            .iter()
            .all(|t| !t.is_empty() && *t != "." && *t != ".." && !t.starts_with('.'))
}

fn pinned_notes_pruefen(wert: &Value) -> Ergebnis<Vec<String>> {
    if wert.is_null() {
        return Ok(Vec::new());
    }
    let Some(liste) = wert.as_array() else {
        return Err(Fehl::eingabe("Angeheftete Notizen ungültig"));
    };
    if liste.len() > MAX_PINNED_NOTES {
        return Err(Fehl::eingabe("Angeheftete Notizen ungültig"));
    }
    let mut aus = Vec::with_capacity(liste.len());
    let mut gesehen = HashSet::new();
    for eintrag in liste {
        let Some(roh) = eintrag.as_str() else {
            return Err(Fehl::eingabe("Angeheftete Notizen ungültig"));
        };
        let pfad = roh.trim();
        if !pinned_note_pfad_ok(pfad) {
            return Err(Fehl::eingabe("Angeheftete Notizen ungültig"));
        }
        if gesehen.insert(pfad.to_owned()) {
            aus.push(pfad.to_owned());
        }
    }
    Ok(aus)
}

/// Haengt Projekt-Instruktionen als klar abgegrenzten, geheimnisgefilterten Block an.
pub(super) fn projekt_kontext_anhaengen(prompt: String, instructions: &str) -> String {
    let gefiltert = kalnor_geheimnis::filtern(instructions.trim());
    if gefiltert.is_empty() {
        return prompt;
    }
    format!("{prompt}\n\n{PROJEKT_KONTEXT_START}\n{gefiltert}\n{PROJEKT_KONTEXT_ENDE}")
}

/// Sucht ein Projekt nach ID (ohne die Datei anzulegen).
pub(super) fn projekt_finden_nach_id(daten: &Path, id: &str) -> Ergebnis<Option<Projekt>> {
    let p = projekte_laden(&Ort::neu(daten).projekte)?;
    Ok(p.projects.into_iter().find(|x| x.id == id))
}

/// Sucht das Projekt mit dem laengsten passenden Ordner-Praefix fuer `cwd`.
pub(super) fn projekt_finden_nach_ordner(daten: &Path, cwd: &Path) -> Option<Projekt> {
    let p = projekte_laden(&Ort::neu(daten).projekte).ok()?;
    projekt_nach_ordner_in(&p.projects, cwd).cloned()
}

pub(super) fn projekt_nach_ordner_in<'a>(
    projekte: &'a [Projekt],
    cwd: &Path,
) -> Option<&'a Projekt> {
    let kanon_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut treffer: Option<(usize, &'a Projekt)> = None;
    for p in projekte {
        let Some(ref ordner) = p.folder else {
            continue;
        };
        let basis = Path::new(ordner);
        let kanon_basis = std::fs::canonicalize(basis).unwrap_or_else(|_| basis.to_path_buf());
        if kanon_cwd == kanon_basis || kanon_cwd.starts_with(&kanon_basis) {
            let laenge = kanon_basis.as_os_str().len();
            if treffer.is_none_or(|(best, _)| laenge > best) {
                treffer = Some((laenge, p));
            }
        }
    }
    treffer.map(|(_, p)| p)
}

/// Lesezugriff fuer `inbox` ohne Dateien anzulegen.
pub(super) fn projekte_und_gespraeche_lesen(
    daten: &Path,
) -> Ergebnis<(Projekte, Option<Gespraeche>)> {
    let ort = Ort::neu(daten);
    let _sperre = SPERRE.lock().unwrap_or_else(|e| e.into_inner());
    let projekte = projekte_laden(&ort.projekte)?;
    let gespraeche = datei_lesen::<Gespraeche>(&pfad_gespraeche(&ort.daten))?;
    Ok((projekte, gespraeche))
}

// ---------- Aktionen auf Metadaten ----------

/// `body` ist ein JSON-Objekt mit beliebigen Feldern aus `title`, `pinned`, `unread`, `project`,
/// `read`, `local_only`; `null` bei `title` und `project` nimmt den Wert zurueck.
fn meta_setzen(
    g: &mut Gespraeche,
    projekte: &Projekte,
    id: &str,
    body: &Map<String, Value>,
    jetzt: OffsetDateTime,
) -> Ergebnis<()> {
    for schluessel in body.keys() {
        if !["title", "pinned", "unread", "project", "read", "local_only"]
            .contains(&schluessel.as_str())
        {
            return Err(Fehl::eingabe("Eingabe ungültig"));
        }
    }
    let m = g.conversations.entry(id.to_owned()).or_default();
    if m.purged_at.is_some() {
        return Err(Fehl::nicht_gefunden("Gespräch ist endgültig gelöscht"));
    }
    if let Some(titel) = body.get("title") {
        m.title = if titel.is_null() {
            None
        } else {
            Some(text_pruefen(titel, MAX_TITEL, "Titel ungültig")?)
        };
    }
    if let Some(wert) = body.get("pinned") {
        m.pinned = wert.as_bool().ok_or(Fehl::eingabe("Eingabe ungültig"))?;
    }
    if let Some(wert) = body.get("unread") {
        m.unread = wert.as_bool().ok_or(Fehl::eingabe("Eingabe ungültig"))?;
    }
    if body.get("read").and_then(Value::as_bool) == Some(true) {
        m.unread = false;
        m.read_at = Some(zeit_text(jetzt));
    }
    if let Some(projekt) = body.get("project") {
        m.project = match projekt.as_str() {
            _ if projekt.is_null() => None,
            Some("none") => Some("none".to_owned()),
            Some(pid) if projekte.projects.iter().any(|p| p.id == pid) => Some(pid.to_owned()),
            _ => return Err(Fehl::eingabe("Projekt unbekannt")),
        };
    }
    if let Some(wert) = body.get("local_only") {
        let sperren = wert.as_bool().ok_or(Fehl::eingabe("Eingabe ungültig"))?;
        if !sperren && m.local_only {
            return Err(Fehl::konflikt(
                "Die Sperre „Nur lokal“ kann für dieses Gespräch nicht wieder aufgehoben werden. Starte bei Bedarf ein neues Gespräch.",
            ));
        }
        if sperren {
            m.local_only = true;
        }
    }
    Ok(())
}

fn archivieren(g: &mut Gespraeche, id: &str, jetzt: OffsetDateTime) -> Ergebnis<()> {
    let m = g.conversations.entry(id.to_owned()).or_default();
    if m.purged_at.is_some() || m.trashed_at.is_some() {
        return Err(Fehl::konflikt("Gespräch liegt im Papierkorb"));
    }
    m.archived_at = Some(zeit_text(jetzt));
    m.archived_by = None;
    m.notice = false;
    Ok(())
}

/// Aus dem Papierkorb zurueck (an den frueheren Platz) bzw. aus dem Archiv in die Liste.
fn wiederherstellen(g: &mut Gespraeche, id: &str, jetzt: OffsetDateTime) -> Ergebnis<()> {
    let m = g.conversations.entry(id.to_owned()).or_default();
    if m.purged_at.is_some() {
        return Err(Fehl::konflikt("Gespräch ist endgültig gelöscht"));
    }
    m.members = None;
    if m.trashed_at.take().is_none() {
        m.archived_at = None;
        m.archived_by = None;
        m.notice = false;
    }
    m.kept_at = Some(zeit_text(jetzt));
    Ok(())
}

fn in_papierkorb(g: &mut Gespraeche, id: &str, jetzt: OffsetDateTime) -> Ergebnis<()> {
    let m = g.conversations.entry(id.to_owned()).or_default();
    if m.purged_at.is_some() {
        return Err(Fehl::konflikt("Gespräch ist endgültig gelöscht"));
    }
    if m.trashed_at.is_some() {
        return Err(Fehl::konflikt("Gespräch liegt bereits im Papierkorb"));
    }
    m.trashed_at = Some(zeit_text(jetzt));
    m.pinned = false;
    Ok(())
}

// ---------- Struktur der Laeufe (aus dem Ledger) ----------

struct LaufInfo {
    id: String,
    vorgaenger: Option<String>,
    ketten_eltern: Option<String>,
    start: String,
    letzte: Option<OffsetDateTime>,
    terminal: bool,
    /// Schluessel von Sitzungsdatei und Arbeitskopie.
    sitzung: Option<String>,
    cwd: Option<String>,
    /// True nur, wenn `run_started` eindeutig das lokale Backend meldet (fail-closed).
    ist_lokal: bool,
}

/// Ein Gespraech der Liste: Wurzel, Folgekette und Schrittlaeufe.
struct Eintrag {
    wurzel: String,
    laeufe: Vec<usize>,
}

fn laeufe_lesen(ledger: &SqliteLedger) -> Ergebnis<Vec<LaufInfo>> {
    let zustaende = ledger
        .alle_zustaende()
        .map_err(|_| Fehl::intern("Ledger nicht lesbar"))?;
    let mut ausgabe = Vec::with_capacity(zustaende.len());
    for lauf in &zustaende {
        let ereignisse = ledger
            .ereignisse(&lauf.run_id)
            .map_err(|_| Fehl::intern("Ledger nicht lesbar"))?;
        let start = super::lauf_start(&ereignisse);
        let ist_lokal = start.is_some_and(|s| super::externer_backend_name(&s.backend) == "local");
        ausgabe.push(LaufInfo {
            id: lauf.run_id.as_str().to_owned(),
            vorgaenger: super::folge_vorgaenger(ledger, &ereignisse),
            ketten_eltern: super::ketten_eltern(ledger, &ereignisse),
            start: ereignisse.first().map(|e| e.ts.clone()).unwrap_or_default(),
            letzte: ereignisse.last().and_then(|e| zeit_lesen(&e.ts)),
            terminal: crate::befehle::ist_terminal_zustand(&lauf.zustand),
            sitzung: start
                .and_then(|s| s.arbeitskopie_schluessel())
                .map(str::to_owned),
            cwd: start.and_then(|s| s.cwd.bekannt().cloned()),
            ist_lokal,
        });
    }
    Ok(ausgabe)
}

/// Verwendet genau die Gesprächsgrenzen, die GET /api/runs an die Oberfläche liefert.
fn eintraege_bauen(laeufe: &[LaufInfo], meta: &BTreeMap<String, Meta>) -> Ergebnis<Vec<Eintrag>> {
    let knoten: Vec<_> = laeufe.iter().map(liste::Knoten::from).collect();
    liste::gruppieren(&knoten, meta)
}

/// Ordnet die sichtbaren Läufe ihrem fortsetzbaren Zweigende zu, einschließlich
/// archivierter Gruppen. Papierkorb und Grabsteine verbergen ihre festgehaltenen
/// Mitglieder. Ein Kettenschritt bleibt als eigenständiger Lauf adressierbar.
pub(crate) fn chat_laufziele(
    daten: &Path,
    ledger: &SqliteLedger,
) -> Result<HashMap<String, String>, String> {
    let g = datei_lesen::<Gespraeche>(&pfad_gespraeche(daten)).map_err(|f| f.1.to_owned())?;
    let meta = g.map(|g| g.conversations).unwrap_or_default();
    let laeufe = laeufe_lesen(ledger).map_err(|f| f.1.to_owned())?;
    let mut ziele = HashMap::new();
    for zeile in eintraege_bauen(&laeufe, &meta).map_err(|f| f.1.to_owned())? {
        if meta
            .get(&zeile.wurzel)
            .is_some_and(|m| m.trashed_at.is_some() || m.purged_at.is_some())
        {
            continue;
        }
        let spitze = zeile
            .laeufe
            .iter()
            .rev()
            .map(|&i| &laeufe[i])
            .find(|l| l.ketten_eltern.is_none())
            .map_or(zeile.wurzel.as_str(), |l| l.id.as_str());
        for i in zeile.laeufe {
            let lauf = &laeufe[i];
            let ziel = if lauf.ketten_eltern.is_some() {
                &lauf.id
            } else {
                spitze
            };
            ziele.insert(lauf.id.clone(), ziel.to_owned());
        }
    }
    Ok(ziele)
}

/// Berechnet die Verwaltungs-ID aller gelisteten Läufe aus demselben Cache-Snapshot.
/// Fehlerhafte Verwaltungsdaten dürfen keine irreführenden Aktionsziele ergeben.
pub(super) fn listen_wurzeln(
    daten: &Path,
    index: &super::KettenIndex<'_>,
) -> Result<HashMap<String, String>, String> {
    let g = datei_lesen::<Gespraeche>(&pfad_gespraeche(daten)).map_err(|f| f.1.to_owned())?;
    let meta = g.map(|g| g.conversations).unwrap_or_default();
    let knoten: Vec<_> = index
        .cache
        .iter()
        .map(|(id, lauf)| liste::Knoten {
            id,
            start: lauf.started_at.as_deref().unwrap_or(""),
            vorgaenger: index.folge_vorgaenger(id),
            kette: index.ketten_eltern(id),
        })
        .collect();
    let mut wurzeln = HashMap::with_capacity(knoten.len());
    for e in liste::gruppieren(&knoten, &meta).map_err(|f| f.1.to_owned())? {
        for i in e.laeufe {
            wurzeln.insert(knoten[i].id.to_owned(), e.wurzel.clone());
        }
    }
    Ok(wurzeln)
}

fn eintrag_finden<'a>(eintraege: &'a [Eintrag], id: &str) -> Option<&'a Eintrag> {
    eintraege.iter().find(|e| e.wurzel == id)
}

fn eintrag_laeuft(laeufe: &[LaufInfo], e: &Eintrag) -> bool {
    e.laeufe.iter().any(|&i| !laeufe[i].terminal)
}

fn eintrag_zuletzt(laeufe: &[LaufInfo], e: &Eintrag) -> Option<OffsetDateTime> {
    e.laeufe.iter().filter_map(|&i| laeufe[i].letzte).max()
}

fn ledger_oeffnen(daten: &Path) -> Ergebnis<SqliteLedger> {
    match super::ledger_lesen(daten) {
        Ok(Some(l)) => Ok(l),
        Ok(None) => Err(Fehl::nicht_gefunden("Gespräch nicht gefunden")),
        Err(_) => Err(Fehl::intern("Ledger nicht lesbar")),
    }
}

fn id_pruefen(id: &str) -> Ergebnis<RunId> {
    RunId::parse(id).map_err(|_| Fehl::eingabe("Eingabe ungültig: id"))
}

// ---------- Endgueltig loeschen ----------

/// Was `endgueltig_loeschen` entfernt hat (Zahlen, keine Pfade).
#[derive(Debug, Default, Serialize, PartialEq)]
pub(super) struct Entfernt {
    raw_files: usize,
    image_dirs: usize,
    session_files: usize,
    workcopies: usize,
    workcopies_kept: usize,
}

fn loeschfehler() -> Fehl {
    Fehl::intern("Löschen unvollständig. Bitte erneut versuchen.")
}

/// Haelt den Ablageordner bis zum Unlink offen. Symlinks auf andere Ordner
/// sind kein Loeschziel. Fehlende Dateien und Ordner erlauben einen erneuten Versuch.
fn ablage_oeffnen(pfad: &Path) -> Ergebnis<Option<OwnedFd>> {
    match open(
        pfad,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => Ok(Some(fd)),
        Err(Errno::NOENT) => Ok(None),
        Err(_) => Err(loeschfehler()),
    }
}

/// Nur einzelne Dateinamen aus validierten IDs oder direkt aus dem Verzeichnis.
fn datei_entfernen(ordner: &OwnedFd, name: impl rustix::path::Arg) -> Ergebnis<usize> {
    match unlinkat(ordner, name, AtFlags::empty()) {
        Ok(()) => Ok(1),
        Err(Errno::NOENT) => Ok(0),
        Err(_) => Err(loeschfehler()),
    }
}

/// Alte Grabsteine koennen noch Klartext haben. Fuer sie nur Laeufe
/// beruecksichtigen, die beim Loeschen bereits abgeschlossen waren.
fn klartext_entfernen(
    daten: &Path,
    laeufe: &[LaufInfo],
    e: &Eintrag,
    grabstein: Option<OffsetDateTime>,
) -> Ergebnis<usize> {
    let Some(fd) = ablage_oeffnen(&daten.join("roh-text"))? else {
        return Ok(0);
    };
    let mut anzahl = 0;
    for &i in &e.laeufe {
        let lauf = &laeufe[i];
        if grabstein.is_some_and(|bis| !lauf.terminal || lauf.letzte.is_none_or(|t| t > bis)) {
            continue;
        }
        let run = RunId::parse(&lauf.id).map_err(|_| loeschfehler())?;
        anzahl += datei_entfernen(&fd, format!("{}.jsonl", run.as_str()))?;
    }
    Ok(anzahl)
}

/// Entfernt die Rohdaten eines Gespraechs. Das Ledger bleibt (siehe Moduldoku). Arbeitskopien
/// nur, wenn kein anderer Lauf ausserhalb des Gespraechs ihren Schluessel teilt und sie
/// nachweislich keine offenen Aenderungen haben; sonst bleiben sie (`workcopies_kept`).
fn endgueltig_loeschen(daten: &Path, laeufe: &[LaufInfo], e: &Eintrag) -> Ergebnis<Entfernt> {
    let mut aus = Entfernt {
        raw_files: klartext_entfernen(daten, laeufe, e, None)?,
        ..Entfernt::default()
    };
    let eigene: HashSet<usize> = e.laeufe.iter().copied().collect();
    let fremde_sitzungen: HashSet<&str> = laeufe
        .iter()
        .enumerate()
        .filter(|(i, _)| !eigene.contains(i))
        .filter_map(|(_, l)| l.sitzung.as_deref())
        .collect();
    let roh = ablage_oeffnen(&daten.join("roh"))?;
    let mut roh_namen = Vec::new();
    if let Some(fd) = &roh {
        for eintrag in Dir::read_from(fd).map_err(|_| loeschfehler())? {
            roh_namen.push(eintrag.map_err(|_| loeschfehler())?.file_name().to_owned());
        }
    }
    let mut sitzungen: HashSet<&str> = HashSet::new();
    for &i in &e.laeufe {
        let l = &laeufe[i];
        let run = RunId::parse(&l.id).map_err(|_| loeschfehler())?;
        if let Some(fd) = &roh {
            let vorsatz = format!("{}.", run.as_str());
            for name in roh_namen
                .iter()
                .filter(|n| n.to_bytes().starts_with(vorsatz.as_bytes()))
            {
                aus.raw_files += datei_entfernen(fd, name.as_c_str())?;
            }
        }
        let bilder = crate::bilder::lauf_ordner(daten, &run);
        match std::fs::remove_dir_all(&bilder) {
            Ok(()) => aus.image_dirs += 1,
            Err(f) if f.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(loeschfehler()),
        }
        if let Some(s) = l.sitzung.as_deref() {
            sitzungen.insert(s);
        }
    }
    for sitzung in sitzungen {
        if fremde_sitzungen.contains(sitzung) {
            continue;
        }
        if kalnor_arbeitskopie::session_id_gueltig(sitzung)
            && let Some(fd) = ablage_oeffnen(&daten.join("sessions"))?
        {
            aus.session_files += datei_entfernen(&fd, format!("{sitzung}.json"))?;
        }
        if !kalnor_arbeitskopie::arbeitskopie_id_gueltig(sitzung) {
            continue;
        }
        let wurzel =
            kalnor_arbeitskopie::arbeitskopie::arbeitskopien_verzeichnis(daten).join(sitzung);
        if !wurzel.is_dir() {
            continue;
        }
        let basis = e
            .laeufe
            .iter()
            .map(|&i| &laeufe[i])
            .find(|l| l.sitzung.as_deref() == Some(sitzung))
            .and_then(|l| l.cwd.as_deref());
        let sauber = basis
            .and_then(|b| {
                kalnor_arbeitskopie::Arbeitskopie::oeffnen(daten, sitzung, Path::new(b)).ok()
            })
            .and_then(|ak| ak.aenderungen().ok())
            .is_some_and(|a| {
                a.zusammenfassung.neu + a.zusammenfassung.geaendert + a.zusammenfassung.geloescht
                    == 0
            });
        if sauber && std::fs::remove_dir_all(&wurzel).is_ok() {
            aus.workcopies += 1;
        } else {
            aus.workcopies_kept += 1;
        }
    }
    Ok(aus)
}

/// Markiert als endgueltig geloescht und entfernt persoenliche Angaben der Metadaten.
fn grabstein_setzen(g: &mut Gespraeche, id: &str, jetzt: OffsetDateTime) {
    let m = g.conversations.entry(id.to_owned()).or_default();
    *m = Meta {
        purged_at: Some(zeit_text(jetzt)),
        trashed_at: m.trashed_at.take(),
        members: m.members.take(),
        ..Meta::default()
    };
}

// ---------- Fristen (Auto-Archiv, Papierkorb) ----------

/// Ergebnis eines Durchgangs; `jetzt` ist ein Parameter, damit Tests mit fester Zeit laufen.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Durchgang {
    archiviert: Vec<String>,
    geloescht: Vec<String>,
}

fn durchgang(daten: &Path, laeufe: &[LaufInfo], jetzt: OffsetDateTime) -> Ergebnis<Durchgang> {
    let mut fehler = None;
    let aus = gespraeche_aendern(daten, jetzt, |g| {
        let eintraege = eintraege_bauen(laeufe, &g.conversations)?;
        let mut aus = Durchgang::default();
        let archiv_tage = g.settings.auto_archive_days;
        let papier_tage = g.settings.trash_days;
        for e in &eintraege {
            let m = g.conversations.get(&e.wurzel).cloned().unwrap_or_default();
            if let Some(ts) = m.purged_at.as_deref() {
                if let Some(bis) = zeit_lesen(ts)
                    && let Err(f) = klartext_entfernen(daten, laeufe, e, Some(bis))
                {
                    fehler = Some(f);
                }
                continue;
            }
            if let Some(ts) = m.trashed_at.as_deref().and_then(zeit_lesen) {
                if papier_tage > 0
                    && jetzt - ts >= Duration::days(i64::from(papier_tage))
                    && !eintrag_laeuft(laeufe, e)
                {
                    // Erfolgreiche Loeschungen auch bei einem anderen defekten Eintrag speichern.
                    if let Err(f) = endgueltig_loeschen(daten, laeufe, e) {
                        fehler = Some(f);
                        continue;
                    }
                    grabstein_setzen(g, &e.wurzel, jetzt);
                    aus.geloescht.push(e.wurzel.clone());
                }
                continue;
            }
            if archiv_tage == 0 || m.archived_at.is_some() || m.pinned || eintrag_laeuft(laeufe, e)
            {
                continue;
            }
            let grenze = jetzt - Duration::days(i64::from(archiv_tage));
            let Some(zuletzt) = eintrag_zuletzt(laeufe, e) else {
                continue;
            };
            let baseline = zeit_lesen(&g.baseline);
            let gehalten = m.kept_at.as_deref().and_then(zeit_lesen);
            // Nichts, was erst nach der Grenze bewegt, wiederhergestellt oder gerade eingefuehrt wurde
            let jung = zuletzt > grenze
                || gehalten.is_some_and(|k| k > grenze)
                || baseline.is_some_and(|b| b > grenze);
            if jung {
                continue;
            }
            let mm = g.conversations.entry(e.wurzel.clone()).or_default();
            mm.archived_at = Some(zeit_text(jetzt));
            mm.archived_by = Some("auto".to_owned());
            mm.notice = true;
            aus.archiviert.push(e.wurzel.clone());
        }
        Ok(aus)
    })?;
    fehler.map_or(Ok(aus), Err)
}

// ---------- HTTP ----------

fn jetzt() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}

fn antwort(ergebnis: Ergebnis<Value>) -> Response {
    match ergebnis {
        Ok(wert) => Json(wert).into_response(),
        Err(Fehl(status, text)) => json_fehler(status, text),
    }
}

async fn blockieren<T: Send + 'static>(
    f: impl FnOnce() -> Ergebnis<T> + Send + 'static,
) -> Ergebnis<T> {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|_| Err(Fehl::intern("Verwaltung fehlgeschlagen")))
}

fn koerper_objekt(k: Result<Json<Value>, JsonRejection>) -> Ergebnis<Map<String, Value>> {
    match k {
        Ok(Json(Value::Object(m))) => Ok(m),
        _ => Err(Fehl::eingabe("Eingabe ungültig")),
    }
}

fn projekt_json(p: &Projekt) -> Value {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    let anzeige = match (&p.folder, &home) {
        (Some(f), Some(h)) => Some(super::verzeichnisse::pfad_anzeige(Path::new(f), h)),
        (Some(f), None) => Some(f.clone()),
        _ => None,
    };
    let instructions = p.instructions.as_deref().map(kalnor_geheimnis::filtern);
    json!({
        "id": p.id,
        "name": p.name,
        "icon": p.icon,
        "folder": p.folder,
        "folder_display": anzeige,
        "instructions": instructions,
        "default_backend": p.default_backend,
        "default_model": p.default_model,
        "default_access": p.default_access,
        "default_mcp": p.default_mcp,
        "pinned_notes": p.pinned_notes,
    })
}

fn uebersicht(ort: &Ort) -> Ergebnis<Value> {
    let t = jetzt();
    let g = {
        let _s = SPERRE.lock().unwrap_or_else(|e| e.into_inner());
        gespraeche_laden(&ort.daten, t)?
    };
    let p = projekte_laden(&ort.projekte)?;
    Ok(json!({
        "projects": p.projects.iter().map(projekt_json).collect::<Vec<_>>(),
        "conversations": g.conversations,
        "settings": g.settings,
        "baseline": g.baseline,
        "now": zeit_text(t),
        "symbols": SYMBOLE,
    }))
}

/// `GET /api/verwaltung`: Projekte, Metadaten, Fristen. Fuehrt hoechstens stuendlich den
/// Durchgang fuer Auto-Archiv und Papierkorb aus.
pub(super) async fn lesen(State(zustand): State<AppState>) -> Response {
    let daten = zustand.daten.clone();
    let z2 = zustand.clone();
    antwort(
        blockieren(move || {
            let t = jetzt();
            let letzter = LETZTER_SWEEP.load(Ordering::Acquire);
            let mut geloescht = 0;
            if t.unix_timestamp() - letzter >= SWEEP_ABSTAND_S {
                LETZTER_SWEEP.store(t.unix_timestamp(), Ordering::Release);
                if let Ok(Some(ledger)) = super::ledger_lesen(&daten) {
                    let laeufe = laeufe_lesen(&ledger)?;
                    geloescht = durchgang(&daten, &laeufe, t)?.geloescht.len();
                }
            }
            let mut wert = uebersicht(&Ort::neu(&daten))?;
            if geloescht > 0 {
                wert["purged_now"] = json!(geloescht);
            }
            Ok(wert)
        })
        .await
        .inspect_err(|f| {
            audit_lokal(&z2, "verwaltung_read", "failed", "-", Some(("reason", f.1)));
        }),
    )
}

/// `POST /api/conversations/{id}/meta` `{title?, pinned?, unread?, project?, read?}`.
pub(super) async fn meta(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    k: Result<Json<Value>, JsonRejection>,
) -> Response {
    aktion(zustand, id, "meta", Some(k), |g, p, id, body, t| {
        meta_setzen(g, p, id, body.unwrap_or(&Map::new()), t)
    })
    .await
}

pub(super) async fn archiv(State(z): State<AppState>, AxumPfad(id): AxumPfad<String>) -> Response {
    aktion(z, id, "archive", None, |g, _, id, _, t| {
        archivieren(g, id, t)
    })
    .await
}

pub(super) async fn wiederherstellen_route(
    State(z): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    aktion(z, id, "restore", None, |g, _, id, _, t| {
        wiederherstellen(g, id, t)
    })
    .await
}

pub(super) async fn papierkorb(
    State(z): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    aktion(z, id, "trash", None, |g, _, id, _, t| {
        in_papierkorb(g, id, t)
    })
    .await
}

type Aenderung = fn(
    &mut Gespraeche,
    &Projekte,
    &str,
    Option<&Map<String, Value>>,
    OffsetDateTime,
) -> Ergebnis<()>;

/// Gemeinsamer Ablauf: ID pruefen, Gespraech im Ledger finden, laufende ablehnen (ausser
/// reine Metadaten), aendern, Zustand des Gespraechs zurueckgeben.
async fn aktion(
    zustand: AppState,
    id: String,
    name: &'static str,
    body: Option<Result<Json<Value>, JsonRejection>>,
    f: Aenderung,
) -> Response {
    let daten = zustand.daten.clone();
    let objekt = match body.map(koerper_objekt).transpose() {
        Ok(o) => o,
        Err(fehler) => return antwort(Err(fehler)),
    };
    let wirkung = antwort_aktion(daten, id.clone(), name, objekt, f).await;
    let ergebnis = if wirkung.is_ok() { "ok" } else { "failed" };
    audit_lokal(
        &zustand,
        "conversation_meta",
        ergebnis,
        &id,
        Some(("op", name)),
    );
    antwort(wirkung)
}

async fn antwort_aktion(
    daten: PathBuf,
    id: String,
    name: &'static str,
    objekt: Option<Map<String, Value>>,
    f: Aenderung,
) -> Ergebnis<Value> {
    blockieren(move || {
        id_pruefen(&id)?;
        let ledger = ledger_oeffnen(&daten)?;
        let laeufe = laeufe_lesen(&ledger)?;
        let t = jetzt();
        let projekte = projekte_laden(&Ort::neu(&daten).projekte)?;
        gespraeche_aendern(&daten, t, |g| {
            let eintraege = eintraege_bauen(&laeufe, &g.conversations)?;
            let Some(e) = eintrag_finden(&eintraege, &id) else {
                return Err(Fehl::nicht_gefunden("Gespräch nicht gefunden"));
            };
            let aendert_ort = matches!(name, "archive" | "trash");
            if aendert_ort && eintrag_laeuft(&laeufe, e) {
                return Err(Fehl::konflikt(
                    "Laufende Gespräche lassen sich nicht archivieren oder löschen",
                ));
            }
            if name == "meta"
                && objekt
                    .as_ref()
                    .and_then(|o| o.get("local_only"))
                    .and_then(Value::as_bool)
                    == Some(true)
                && !e.laeufe.iter().all(|&i| laeufe[i].ist_lokal)
            {
                return Err(Fehl::konflikt(
                    "Dieses Gespräch enthält bereits Online-Aufträge und kann nicht mehr als „Nur lokal“ gesperrt werden.",
                ));
            }
            f(g, &projekte, &id, objekt.as_ref(), t)?;
            if name == "trash" {
                let m = g.conversations.entry(id.clone()).or_default();
                m.members = Some(e.laeufe.iter().map(|&i| laeufe[i].id.clone()).collect());
                // Bei widersprüchlichen Altzweigen den neuen Papierkorbeintrag nie veröffentlichen.
                eintraege_bauen(&laeufe, &g.conversations)?;
            }
            Ok(json!({"ok": true, "meta": g.conversations.get(&id)}))
        })
    })
    .await
}

/// `POST /api/conversations/{id}/purge`: nur aus dem Papierkorb, nicht umkehrbar.
pub(super) async fn endgueltig(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let daten = zustand.daten.clone();
    let id2 = id.clone();
    let ergebnis = blockieren(move || {
        id_pruefen(&id2)?;
        let ledger = ledger_oeffnen(&daten)?;
        let laeufe = laeufe_lesen(&ledger)?;
        let t = jetzt();
        gespraeche_aendern(&daten, t, |g| {
            let eintraege = eintraege_bauen(&laeufe, &g.conversations)?;
            let Some(e) = eintrag_finden(&eintraege, &id2) else {
                return Err(Fehl::nicht_gefunden("Gespräch nicht gefunden"));
            };
            if eintrag_laeuft(&laeufe, e) {
                return Err(Fehl::konflikt(
                    "Laufende Gespräche lassen sich nicht löschen",
                ));
            }
            let m = g.conversations.get(&id2).cloned().unwrap_or_default();
            if m.purged_at.is_some() {
                return Err(Fehl::konflikt("Gespräch ist schon endgültig gelöscht"));
            }
            if m.trashed_at.is_none() {
                return Err(Fehl::konflikt("Nur Gespräche im Papierkorb"));
            }
            let entfernt = endgueltig_loeschen(&daten, &laeufe, e)?;
            grabstein_setzen(g, &id2, t);
            Ok(json!({"ok": true, "removed": entfernt}))
        })
    })
    .await;
    audit_lokal(
        &zustand,
        "conversation_purge",
        if ergebnis.is_ok() { "ok" } else { "failed" },
        &id,
        None,
    );
    antwort(ergebnis)
}

/// `POST /api/conversations/settings` `{auto_archive_days?, trash_days?}` (0 = aus bei
/// Auto-Archiv; die Papierkorb-Frist ist mindestens 1 Tag).
pub(super) async fn einstellungen(
    State(zustand): State<AppState>,
    k: Result<Json<Value>, JsonRejection>,
) -> Response {
    let daten = zustand.daten.clone();
    let ergebnis = blockieren(move || {
        let body = koerper_objekt(k)?;
        let zahl = |name: &str, min: u64| -> Ergebnis<Option<u32>> {
            match body.get(name) {
                None => Ok(None),
                Some(w) => match w.as_u64() {
                    Some(n) if (min..=3650).contains(&n) => Ok(Some(n as u32)),
                    _ => Err(Fehl::eingabe("Eingabe ungültig")),
                },
            }
        };
        let archiv = zahl("auto_archive_days", 0)?;
        let papier = zahl("trash_days", 1)?;
        if body
            .keys()
            .any(|k| k != "auto_archive_days" && k != "trash_days")
        {
            return Err(Fehl::eingabe("Eingabe ungültig"));
        }
        gespraeche_aendern(&daten, jetzt(), |g| {
            if let Some(n) = archiv {
                g.settings.auto_archive_days = n;
            }
            if let Some(n) = papier {
                g.settings.trash_days = n;
            }
            Ok(json!({"ok": true, "settings": g.settings}))
        })
    })
    .await;
    antwort(ergebnis)
}

/// `POST /api/conversations/auto-notice/ack`: der Hinweis auf Auto-Archiv wurde gezeigt.
pub(super) async fn hinweis_quittieren(State(zustand): State<AppState>) -> Response {
    let daten = zustand.daten.clone();
    antwort(
        blockieren(move || {
            gespraeche_aendern(&daten, jetzt(), |g| {
                for m in g.conversations.values_mut() {
                    m.notice = false;
                }
                Ok(json!({"ok": true}))
            })
        })
        .await,
    )
}

// ---------- Projekte ----------

const PROJEKT_FELDER: &[&str] = &[
    "name",
    "icon",
    "folder",
    "instructions",
    "default_backend",
    "default_model",
    "default_access",
    "default_mcp",
    "pinned_notes",
];

fn projekt_aus(p: &mut Projekt, body: &Map<String, Value>, daten: &Path) -> Ergebnis<()> {
    if let Some(n) = body.get("name") {
        p.name = text_pruefen(n, MAX_NAME, "Name ungültig")?;
    }
    if let Some(i) = body.get("icon") {
        p.icon = symbol_pruefen(i)?;
    }
    if let Some(f) = body.get("folder") {
        p.folder = if f.is_null() {
            None
        } else {
            Some(ordner_pruefen(f, daten)?)
        };
    }
    if let Some(w) = body.get("instructions") {
        p.instructions = instructions_pruefen(w)?;
    }
    if let Some(w) = body.get("default_backend") {
        p.default_backend = default_backend_pruefen(w)?;
    }
    if let Some(w) = body.get("default_model") {
        p.default_model = default_model_pruefen(w)?;
    }
    if let Some(w) = body.get("default_access") {
        p.default_access = default_access_pruefen(w)?;
    }
    if let Some(w) = body.get("default_mcp") {
        p.default_mcp = default_mcp_pruefen(w)?;
    }
    if let Some(w) = body.get("pinned_notes") {
        p.pinned_notes = pinned_notes_pruefen(w)?;
    }
    Ok(())
}

fn projekt_anlegen(ort: &Ort, body: &Map<String, Value>) -> Ergebnis<Value> {
    if body.keys().any(|k| !PROJEKT_FELDER.contains(&k.as_str())) {
        return Err(Fehl::eingabe("Eingabe ungültig"));
    }
    projekte_aendern(&ort.projekte, |ps| {
        if ps.projects.len() >= MAX_PROJEKTE {
            return Err(Fehl::konflikt("Zu viele Projekte"));
        }
        let mut p = Projekt {
            id: projekt_id_neu(ps),
            name: String::new(),
            icon: "folder".to_owned(),
            folder: None,
            instructions: None,
            default_backend: None,
            default_model: None,
            default_access: None,
            default_mcp: Vec::new(),
            pinned_notes: Vec::new(),
        };
        if !body.contains_key("name") {
            return Err(Fehl::eingabe("Name ungültig"));
        }
        projekt_aus(&mut p, body, &ort.daten)?;
        let wert = projekt_json(&p);
        ps.projects.push(p);
        Ok(json!({"ok": true, "project": wert}))
    })
}

/// Aendert Projektfelder (`folder: null` usw. entfernen Werte) und/oder die Position (`move`:
/// `up`, `down`, `first`).
fn projekt_aendern(ort: &Ort, id: &str, body: &Map<String, Value>) -> Ergebnis<Value> {
    if !projekt_id_gueltig(id) {
        return Err(Fehl::eingabe("Eingabe ungültig: id"));
    }
    if body
        .keys()
        .any(|k| !PROJEKT_FELDER.contains(&k.as_str()) && k != "move")
    {
        return Err(Fehl::eingabe("Eingabe ungültig"));
    }
    projekte_aendern(&ort.projekte, |ps| {
        let Some(pos) = ps.projects.iter().position(|p| p.id == id) else {
            return Err(Fehl::nicht_gefunden("Projekt nicht gefunden"));
        };
        projekt_aus(&mut ps.projects[pos], body, &ort.daten)?;
        if let Some(r) = body.get("move") {
            let ziel = match r.as_str() {
                Some("up") => pos.saturating_sub(1),
                Some("down") => (pos + 1).min(ps.projects.len() - 1),
                Some("first") => 0,
                _ => return Err(Fehl::eingabe("Eingabe ungültig")),
            };
            let p = ps.projects.remove(pos);
            ps.projects.insert(ziel, p);
        }
        let wert = ps.projects.iter().find(|p| p.id == id).map(projekt_json);
        Ok(json!({"ok": true, "project": wert}))
    })
}

/// Loescht den Registry-Eintrag und nimmt manuelle Zuordnungen zurueck (die Gespraeche fallen
/// auf die Ordner-Ableitung zurueck). Die Antwort reicht fuer `restore`.
fn projekt_loeschen(ort: &Ort, id: &str) -> Ergebnis<Value> {
    if !projekt_id_gueltig(id) {
        return Err(Fehl::eingabe("Eingabe ungültig: id"));
    }
    let t = jetzt();
    let (projekt, index) = projekte_aendern(&ort.projekte, |ps| {
        let Some(pos) = ps.projects.iter().position(|p| p.id == id) else {
            return Err(Fehl::nicht_gefunden("Projekt nicht gefunden"));
        };
        Ok((ps.projects.remove(pos), pos))
    })?;
    let zugeordnet = gespraeche_aendern(&ort.daten, t, |g| {
        let mut ids = Vec::new();
        for (k, m) in g.conversations.iter_mut() {
            if m.project.as_deref() == Some(id) {
                m.project = None;
                ids.push(k.clone());
            }
        }
        Ok(ids)
    })?;
    Ok(json!({"ok": true, "project": projekt, "index": index, "assigned": zugeordnet}))
}

/// Rueckgaengig fuer `projekt_loeschen`: gleiche ID, Position und Zuordnungen.
fn projekt_wiederherstellen(ort: &Ort, body: &Map<String, Value>) -> Ergebnis<Value> {
    let projekt: Projekt = body
        .get("project")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or(Fehl::eingabe("Eingabe ungültig"))?;
    if !projekt_id_gueltig(&projekt.id) || !SYMBOLE.contains(&projekt.icon.as_str()) {
        return Err(Fehl::eingabe("Eingabe ungültig"));
    }
    text_pruefen(&json!(projekt.name), MAX_NAME, "Name ungültig")?;
    let folder = projekt
        .folder
        .as_ref()
        .map(|f| ordner_pruefen(&json!(f), &ort.daten))
        .transpose()?;
    let instructions = projekt
        .instructions
        .as_ref()
        .map(|v| instructions_pruefen(&json!(v)))
        .transpose()?
        .flatten();
    let default_backend = projekt
        .default_backend
        .as_ref()
        .map(|v| default_backend_pruefen(&json!(v)))
        .transpose()?
        .flatten();
    let default_model = projekt
        .default_model
        .as_ref()
        .map(|v| default_model_pruefen(&json!(v)))
        .transpose()?
        .flatten();
    let default_access = projekt
        .default_access
        .as_ref()
        .map(|v| default_access_pruefen(&json!(v)))
        .transpose()?
        .flatten();
    let default_mcp = default_mcp_pruefen(&json!(projekt.default_mcp))?;
    let pinned_notes = pinned_notes_pruefen(&json!(projekt.pinned_notes))?;
    let index = body.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
    let zugeordnet: Vec<String> = body
        .get("assigned")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let id = projekt.id.clone();
    projekte_aendern(&ort.projekte, |ps| {
        if ps.projects.iter().any(|p| p.id == projekt.id) {
            return Err(Fehl::konflikt("Projekt existiert schon"));
        }
        let pos = index.min(ps.projects.len());
        ps.projects.insert(
            pos,
            Projekt {
                folder,
                instructions,
                default_backend,
                default_model,
                default_access,
                default_mcp,
                pinned_notes,
                ..projekt
            },
        );
        Ok(())
    })?;
    gespraeche_aendern(&ort.daten, jetzt(), |g| {
        for k in zugeordnet.iter().filter(|k| RunId::parse(k).is_ok()) {
            let m = g.conversations.entry(k.clone()).or_default();
            if m.project.is_none() {
                m.project = Some(id.clone());
            }
        }
        Ok(())
    })?;
    Ok(json!({"ok": true}))
}

async fn projekt_route(
    zustand: AppState,
    aktion: &'static str,
    id: String,
    k: Option<Result<Json<Value>, JsonRejection>>,
    f: fn(&Ort, &str, &Map<String, Value>) -> Ergebnis<Value>,
) -> Response {
    let ort = Ort::neu(&zustand.daten);
    let objekt = match k.map(koerper_objekt).transpose() {
        Ok(o) => o.unwrap_or_default(),
        Err(fehler) => return antwort(Err(fehler)),
    };
    let ergebnis = blockieren(move || f(&ort, &id, &objekt)).await;
    audit_lokal(
        &zustand,
        aktion,
        if ergebnis.is_ok() { "ok" } else { "failed" },
        "-",
        None,
    );
    antwort(ergebnis)
}

pub(super) async fn projekt_neu(
    State(z): State<AppState>,
    k: Result<Json<Value>, JsonRejection>,
) -> Response {
    projekt_route(z, "project_create", String::new(), Some(k), |d, _, b| {
        projekt_anlegen(d, b)
    })
    .await
}

pub(super) async fn projekt_bearbeiten(
    State(z): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    k: Result<Json<Value>, JsonRejection>,
) -> Response {
    projekt_route(z, "project_update", id, Some(k), projekt_aendern).await
}

pub(super) async fn projekt_weg(
    State(z): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    projekt_route(z, "project_delete", id, None, |d, i, _| {
        projekt_loeschen(d, i)
    })
    .await
}

pub(super) async fn projekt_zurueck(
    State(z): State<AppState>,
    k: Result<Json<Value>, JsonRejection>,
) -> Response {
    projekt_route(z, "project_restore", String::new(), Some(k), |d, _, b| {
        projekt_wiederherstellen(d, b)
    })
    .await
}

pub(super) fn routen() -> Router<AppState> {
    Router::new()
        .route("/api/verwaltung", get(lesen))
        .route("/api/conversations/settings", post(einstellungen))
        .route(
            "/api/conversations/auto-notice/ack",
            post(hinweis_quittieren),
        )
        .route("/api/conversations/{id}/meta", post(meta))
        .route("/api/conversations/{id}/archive", post(archiv))
        .route(
            "/api/conversations/{id}/restore",
            post(wiederherstellen_route),
        )
        .route("/api/conversations/{id}/trash", post(papierkorb))
        .route("/api/conversations/{id}/purge", post(endgueltig))
        .route("/api/projects", post(projekt_neu))
        .route("/api/projects/restore", post(projekt_zurueck))
        .route(
            "/api/projects/{id}",
            post(projekt_bearbeiten).patch(projekt_bearbeiten),
        )
        .route("/api/projects/{id}/delete", post(projekt_weg))
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: &str = "run_00000000000000000000000000000009";

    fn t(text: &str) -> OffsetDateTime {
        zeit_lesen(text).expect("Zeit")
    }

    fn lauf(id: &str, vorg: Option<&str>, start: &str, ende: &str, terminal: bool) -> LaufInfo {
        LaufInfo {
            id: id.to_owned(),
            vorgaenger: vorg.map(str::to_owned),
            ketten_eltern: None,
            start: start.to_owned(),
            letzte: Some(t(ende)),
            terminal,
            sitzung: None,
            cwd: None,
            ist_lokal: false,
        }
    }

    #[test]
    fn eintraege_folgen_dem_ersten_kind_und_haengen_schritte_an() {
        let mut laeufe = vec![
            lauf(
                "a",
                None,
                "2026-01-01T00:00:00Z",
                "2026-01-01T00:01:00Z",
                true,
            ),
            lauf(
                "b",
                Some("a"),
                "2026-01-02T00:00:00Z",
                "2026-01-02T00:01:00Z",
                true,
            ),
            lauf(
                "c",
                Some("a"),
                "2026-01-03T00:00:00Z",
                "2026-01-03T00:01:00Z",
                true,
            ),
            lauf(
                "s",
                None,
                "2026-01-03T00:00:10Z",
                "2026-01-03T00:00:20Z",
                true,
            ),
            lauf(
                "x",
                None,
                "2026-02-01T00:00:00Z",
                "2026-02-01T00:01:00Z",
                true,
            ),
        ];
        laeufe[3].ketten_eltern = Some("c".to_owned());
        // /api/runs liefert die jüngsten zuerst, die Verwaltung liest nach run_id.
        // Der Seitenzweig bleibt in beiden Reihenfolgen dieselbe Zeile.
        for _ in 0..2 {
            let zeilen = eintraege_bauen(&laeufe, &BTreeMap::new()).unwrap();
            let mitglieder = |id| {
                eintrag_finden(&zeilen, id)
                    .expect("Zeile")
                    .laeufe
                    .iter()
                    .map(|&i| laeufe[i].id.as_str())
                    .collect::<Vec<_>>()
            };
            assert_eq!(mitglieder("a"), ["a", "b"]);
            assert_eq!(mitglieder("c"), ["c", "s"]);
            assert_eq!(mitglieder("x"), ["x"]);
            assert_eq!(zeilen.len(), 3);
            laeufe.reverse();
        }
    }

    #[test]
    fn ablage_loescht_nur_die_damals_gewaehlte_zeile() {
        let a = "run_00000000000000000000000000000001";
        let b = "run_00000000000000000000000000000002";
        let c = "run_00000000000000000000000000000003";
        let d = "run_00000000000000000000000000000004";
        let session = "sess_00000000000000000000000000000001";
        let alt = "2026-01-01T10:00:00Z";
        let zweig = "2026-01-02T10:00:00Z";
        let ablage = "2026-01-03T10:00:00Z";
        let spaeter = "2026-01-04T10:00:00Z";
        let ende = t("2026-02-05T10:00:00Z");
        let mut laeufe = vec![
            lauf(a, None, alt, alt, true),
            lauf(b, Some(a), alt, alt, true),
            lauf(c, Some(a), zweig, zweig, true),
            lauf(d, Some(b), spaeter, spaeter, true),
        ];
        for l in &mut laeufe {
            l.sitzung = Some(session.to_owned());
        }
        for historisch in [false, true] {
            let ordner = tempfile::tempdir().unwrap();
            let daten = ordner.path();
            let roh = daten.join("roh");
            let sitzungen = daten.join("sessions");
            std::fs::create_dir(&roh).unwrap();
            std::fs::create_dir(&sitzungen).unwrap();
            let datei = |id: &str| roh.join(format!("{id}.provider.zst"));
            for l in &laeufe {
                std::fs::write(datei(&l.id), &l.id).unwrap();
            }
            let geteilt = sitzungen.join(format!("{session}.json"));
            std::fs::write(&geteilt, "gemeinsam").unwrap();
            gespraeche_aendern(daten, t(ablage), |g| {
                in_papierkorb(g, a, t(ablage))?;
                if !historisch {
                    g.conversations.get_mut(a).unwrap().members = Some(vec![a.into(), b.into()]);
                }
                // Ein zweites Fenster darf die Frist nicht zurücksetzen.
                assert!(in_papierkorb(g, a, t(spaeter)).is_err());
                Ok(())
            })
            .unwrap();
            assert_eq!(durchgang(daten, &laeufe, ende).unwrap().geloescht, [a]);
            let (geloescht, behalten) = if historisch { (c, b) } else { (b, c) };
            assert!(!datei(a).exists() && !datei(geloescht).exists());
            assert_eq!(std::fs::read_to_string(datei(behalten)).unwrap(), behalten);
            assert_eq!(std::fs::read_to_string(datei(d)).unwrap(), d);
            assert_eq!(std::fs::read_to_string(geteilt).unwrap(), "gemeinsam");
        }
    }

    #[test]
    fn widerspruechliche_ablage_laesst_dateien_und_metadaten_intakt() {
        let a = "run_00000000000000000000000000000001";
        let b = "run_00000000000000000000000000000002";
        let c = "run_00000000000000000000000000000003";
        let fremd = "run_00000000000000000000000000000004";
        let fehlt = "run_00000000000000000000000000000005";
        let start = "2026-01-01T00:00:00Z";
        let ablage = "2026-01-02T00:00:00Z";
        let laeufe = [
            lauf(a, None, start, start, true),
            lauf(b, Some(a), start, start, true),
            lauf(c, Some(a), start, start, true),
            lauf(fremd, None, start, start, true),
        ];
        for (wurzel, ids, ueberlappt) in [
            (a, vec![b], false),
            (a, vec![a], false),
            (a, vec![a, fehlt], false),
            (a, vec![a, b, b], false),
            (a, vec![a, fremd], false),
            (a, vec![a, c], false),
            (fehlt, vec![fehlt], false),
            (a, vec![a, b], true),
        ] {
            let ordner = tempfile::tempdir().unwrap();
            let daten = ordner.path();
            let roh = daten.join("roh");
            std::fs::create_dir(&roh).unwrap();
            for l in &laeufe {
                std::fs::write(roh.join(format!("{}.provider", l.id)), &l.id).unwrap();
            }
            gespraeche_aendern(daten, t(ablage), |g| {
                let m = g.conversations.entry(wurzel.to_owned()).or_default();
                m.trashed_at = Some(ablage.into());
                m.members = Some(ids.iter().map(|id| (*id).into()).collect());
                if ueberlappt {
                    let anderes = g.conversations.entry(b.to_owned()).or_default();
                    anderes.trashed_at = Some(ablage.into());
                    anderes.members = Some(vec![b.into()]);
                }
                Ok(())
            })
            .unwrap();
            let vorher = std::fs::read(pfad_gespraeche(daten)).unwrap();
            assert!(durchgang(daten, &laeufe, t("2026-03-01T00:00:00Z")).is_err());
            assert_eq!(std::fs::read(pfad_gespraeche(daten)).unwrap(), vorher);
            for l in &laeufe {
                assert_eq!(
                    std::fs::read_to_string(roh.join(format!("{}.provider", l.id))).unwrap(),
                    l.id
                );
            }
        }
    }

    #[test]
    fn meta_setzen_prueft_eingaben_und_projekt() {
        let mut g = Gespraeche {
            version: 1,
            baseline: "2026-01-01T00:00:00Z".to_owned(),
            settings: Einstellungen::default(),
            conversations: BTreeMap::new(),
        };
        let projekte = Projekte {
            version: 1,
            projects: vec![Projekt {
                id: "p_0123456789".to_owned(),
                name: "x".to_owned(),
                icon: "folder".to_owned(),
                folder: None,
                instructions: None,
                default_backend: None,
                default_model: None,
                default_access: None,
                default_mcp: Vec::new(),
                pinned_notes: Vec::new(),
            }],
        };
        let jetzt = t("2026-03-01T00:00:00Z");
        let b = |w: Value| w.as_object().cloned().expect("Objekt");
        meta_setzen(
            &mut g,
            &projekte,
            "r",
            &b(json!({"title": "  Mein Name ", "pinned": true})),
            jetzt,
        )
        .expect("ok");
        assert_eq!(g.conversations["r"].title.as_deref(), Some("Mein Name"));
        assert!(g.conversations["r"].pinned);
        for schlecht in [
            json!({"title": ""}),
            json!({"title": "a\nb"}),
            json!({"title": 5}),
            json!({"pinned": "ja"}),
            json!({"project": "p_ffffffffff"}),
            json!({"quatsch": true}),
        ] {
            assert!(meta_setzen(&mut g, &projekte, "r", &b(schlecht), jetzt).is_err());
        }
        meta_setzen(
            &mut g,
            &projekte,
            "r",
            &b(json!({"project": "p_0123456789"})),
            jetzt,
        )
        .expect("ok");
        meta_setzen(
            &mut g,
            &projekte,
            "r",
            &b(json!({"project": "none"})),
            jetzt,
        )
        .expect("ok");
        assert_eq!(g.conversations["r"].project.as_deref(), Some("none"));
        meta_setzen(
            &mut g,
            &projekte,
            "r",
            &b(json!({"project": null, "title": null})),
            jetzt,
        )
        .expect("ok");
        assert!(g.conversations["r"].project.is_none() && g.conversations["r"].title.is_none());
        meta_setzen(&mut g, &projekte, "r", &b(json!({"unread": true})), jetzt).expect("ok");
        meta_setzen(&mut g, &projekte, "r", &b(json!({"read": true})), jetzt).expect("ok");
        assert!(!g.conversations["r"].unread);
        assert_eq!(
            g.conversations["r"].read_at.as_deref(),
            Some("2026-03-01T00:00:00Z")
        );
    }

    #[test]
    fn archiv_papierkorb_wiederherstellen_kehren_an_den_alten_platz_zurueck() {
        let mut g = Gespraeche {
            version: 1,
            baseline: "2026-01-01T00:00:00Z".to_owned(),
            settings: Einstellungen::default(),
            conversations: BTreeMap::new(),
        };
        let jetzt = t("2026-03-01T00:00:00Z");
        archivieren(&mut g, "r", jetzt).expect("archiv");
        assert!(g.conversations["r"].archived_at.is_some());
        in_papierkorb(&mut g, "r", jetzt).expect("papierkorb");
        assert!(
            archivieren(&mut g, "r", jetzt).is_err(),
            "aus dem Papierkorb nicht archivieren"
        );
        wiederherstellen(&mut g, "r", jetzt).expect("aus Papierkorb");
        assert!(g.conversations["r"].trashed_at.is_none());
        assert!(
            g.conversations["r"].archived_at.is_some(),
            "zurueck ins Archiv"
        );
        wiederherstellen(&mut g, "r", jetzt).expect("aus Archiv");
        assert!(g.conversations["r"].archived_at.is_none());
        assert!(g.conversations["r"].kept_at.is_some());
    }

    #[test]
    fn durchgang_archiviert_alte_und_loescht_nach_frist_mit_fester_zeit() {
        let ordner = tempfile::tempdir().expect("Ordner");
        let daten = ordner.path();
        std::fs::create_dir_all(daten.join("roh")).expect("roh");
        let alt = "run_00000000000000000000000000000001";
        let neu = "run_00000000000000000000000000000002";
        let weg = "run_00000000000000000000000000000003";
        let laeuft = "run_00000000000000000000000000000004";
        let angeheftet = "run_00000000000000000000000000000005";
        for lauf_id in [alt, weg] {
            std::fs::write(
                daten.join("roh").join(format!("{lauf_id}.provider.zst")),
                b"x",
            )
            .expect("roh");
        }
        let bilder = daten.join("bilder").join(weg);
        std::fs::create_dir_all(&bilder).expect("bilder");
        std::fs::write(bilder.join("1.png"), b"x").expect("bild");
        let laeufe = vec![
            lauf(
                alt,
                None,
                "2026-01-01T00:00:00Z",
                "2026-01-01T00:10:00Z",
                true,
            ),
            lauf(
                neu,
                None,
                "2026-03-20T00:00:00Z",
                "2026-03-20T00:10:00Z",
                true,
            ),
            lauf(
                weg,
                None,
                "2026-01-02T00:00:00Z",
                "2026-01-02T00:10:00Z",
                true,
            ),
            lauf(
                laeuft,
                None,
                "2026-01-02T00:00:00Z",
                "2026-01-02T00:10:00Z",
                false,
            ),
            lauf(
                angeheftet,
                None,
                "2026-01-02T00:00:00Z",
                "2026-01-02T00:10:00Z",
                true,
            ),
        ];
        // Baseline weit zurueck, damit sie die Frist nicht bremst
        let start = t("2025-12-01T00:00:00Z");
        gespraeche_aendern(daten, start, |g| {
            g.conversations
                .entry(weg.to_owned())
                .or_default()
                .trashed_at = Some("2026-02-01T00:00:00Z".to_owned());
            g.conversations
                .entry(angeheftet.to_owned())
                .or_default()
                .pinned = true;
            Ok(())
        })
        .expect("vorbereiten");
        let jetzt = t("2026-03-25T00:00:00Z");
        let d = durchgang(daten, &laeufe, jetzt).expect("Durchgang");
        assert_eq!(d.archiviert, [alt]);
        assert_eq!(d.geloescht, [weg]);
        assert!(
            !daten
                .join("roh")
                .join(format!("{weg}.provider.zst"))
                .exists()
        );
        assert!(
            daten
                .join("roh")
                .join(format!("{alt}.provider.zst"))
                .exists(),
            "archiviert, nicht geloescht"
        );
        assert!(!bilder.exists());
        let g = gespraeche_laden(daten, jetzt).expect("laden");
        assert!(g.conversations[weg].purged_at.is_some());
        assert_eq!(g.conversations[alt].archived_by.as_deref(), Some("auto"));
        assert!(g.conversations[alt].notice);
        assert!(!g.conversations.contains_key(neu));
        assert!(!g.conversations.contains_key(laeuft));
        // Frist noch nicht erreicht: einen Tag frueher passiert nichts mit einem frisch Getrashten
        gespraeche_aendern(daten, jetzt, |g| {
            g.conversations
                .entry(neu.to_owned())
                .or_default()
                .trashed_at = Some("2026-03-01T00:00:00Z".to_owned());
            Ok(())
        })
        .expect("trash");
        let d2 = durchgang(daten, &laeufe, t("2026-03-30T00:00:00Z")).expect("Durchgang");
        assert!(d2.geloescht.is_empty(), "29 Tage sind noch keine 30");
        let d3 = durchgang(daten, &laeufe, t("2026-03-31T00:00:00Z")).expect("Durchgang");
        assert_eq!(d3.geloescht, [neu]);
    }

    #[test]
    fn rohtext_eines_geschwisterzweigs_bleibt_nur_bei_belegter_zuordnung_lesbar() {
        use kalnor_ledger::StateStore;
        use kalnor_protokoll::ereignis::AuftragEingereicht;
        use kalnor_protokoll::{NeuesEreignis, Payload};

        let ordner = tempfile::tempdir().unwrap();
        let daten = ordner.path();
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        let a = "run_00000000000000000000000000000001";
        let b = "run_00000000000000000000000000000002";
        let c = "run_00000000000000000000000000000003";
        let ts = "2026-01-01T10:00:00Z";
        for (id, parent) in [(a, None), (b, Some(a)), (c, Some(a))] {
            let id = RunId::parse(id).unwrap();
            ledger.anlegen(&id).unwrap();
            ledger
                .anhaengen(
                    &id,
                    &NeuesEreignis {
                        schema_version: 0,
                        ts: ts.into(),
                        actor_id: "test".into(),
                        payload: Payload::TaskSubmitted(AuftragEingereicht {
                            prompt: "Test".into(),
                            parent_run_id: parent.map(str::to_owned),
                            access: None,
                        }),
                    },
                )
                .unwrap();
        }
        let zeit = t("2026-02-01T00:00:00Z");
        let lesbar = |id| rohtext_erlaubt(&ledger, daten, &RunId::parse(id).unwrap());
        gespraeche_aendern(daten, zeit, |g| {
            let m = g.conversations.entry(a.into()).or_default();
            m.trashed_at = Some(zeit_text(zeit));
            m.members = Some(vec![a.into(), b.into()]);
            grabstein_setzen(g, a, zeit);
            Ok(())
        })
        .unwrap();
        assert!(!lesbar(a) && !lesbar(b) && lesbar(c));
        gespraeche_aendern(daten, zeit, |g| {
            g.conversations.get_mut(a).unwrap().members = Some(vec![a.into()]);
            Ok(())
        })
        .unwrap();
        assert!(!lesbar(b) && !lesbar(c));
    }

    #[test]
    fn alter_grabstein_entfernt_keine_spaeteren_oder_laufenden_rohkopien() {
        let ordner = tempfile::tempdir().unwrap();
        let roh = ordner.path().join("roh-text");
        std::fs::create_dir(&roh).unwrap();
        let alt = "run_00000000000000000000000000000001";
        let neu = "run_00000000000000000000000000000002";
        let aktiv = "run_00000000000000000000000000000003";
        let vorher = "2026-01-01T00:00:00Z";
        let nachher = "2026-01-02T00:00:00Z";
        let laeufe = [
            lauf(alt, None, vorher, vorher, true),
            lauf(neu, Some(alt), nachher, nachher, true),
            lauf(aktiv, Some(neu), vorher, vorher, false),
        ];
        let datei = |id| roh.join(format!("{id}.jsonl"));
        for id in [alt, neu, aktiv] {
            std::fs::write(datei(id), "Kontrolle").unwrap();
        }
        gespraeche_aendern(ordner.path(), t(vorher), |g| {
            grabstein_setzen(g, alt, t(vorher));
            Ok(())
        })
        .unwrap();
        durchgang(ordner.path(), &laeufe, t(nachher)).unwrap();
        assert!(!datei(alt).exists());
        assert!(datei(neu).is_file() && datei(aktiv).is_file());
    }

    #[test]
    fn wiederhergestellte_werden_nicht_sofort_wieder_archiviert() {
        let ordner = tempfile::tempdir().expect("Ordner");
        let daten = ordner.path();
        let alt = "run_00000000000000000000000000000001";
        let laeufe = vec![lauf(
            alt,
            None,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:10:00Z",
            true,
        )];
        let start = t("2025-12-01T00:00:00Z");
        gespraeche_aendern(daten, start, |_| Ok(())).expect("anlegen");
        let d = durchgang(daten, &laeufe, t("2026-03-01T00:00:00Z")).expect("Durchgang");
        assert_eq!(d.archiviert, [alt]);
        gespraeche_aendern(daten, start, |g| {
            wiederherstellen(g, alt, t("2026-03-01T00:00:01Z"))
        })
        .expect("restore");
        let d = durchgang(daten, &laeufe, t("2026-03-02T00:00:00Z")).expect("Durchgang");
        assert!(d.archiviert.is_empty());
        let d = durchgang(daten, &laeufe, t("2026-04-01T00:00:02Z")).expect("Durchgang");
        assert_eq!(d.archiviert, [alt], "nach der Frist wieder");
    }

    #[test]
    fn projekt_loeschen_nimmt_zuordnungen_zurueck_und_stellt_wieder_her() {
        let ordner = tempfile::tempdir().expect("Ordner");
        let daten = ordner.path().join("daten");
        std::fs::create_dir_all(&daten).expect("daten");
        let ort = Ort {
            daten: daten.clone(),
            projekte: ordner.path().join("konfig").join(DATEI_PROJEKTE),
        };
        let p = Projekt {
            id: "p_0123456789".into(),
            name: "Alpha".into(),
            icon: "git".into(),
            folder: None,
            instructions: None,
            default_backend: None,
            default_model: None,
            default_access: None,
            default_mcp: Vec::new(),
            pinned_notes: Vec::new(),
        };
        datei_schreiben(
            &ort.projekte,
            &Projekte {
                version: 1,
                projects: vec![p.clone()],
            },
        )
        .expect("schreiben");
        gespraeche_aendern(&daten, t("2026-01-01T00:00:00Z"), |g| {
            g.conversations.entry(R.into()).or_default().project = Some(p.id.clone());
            Ok(())
        })
        .expect("zuordnen");
        let weg = projekt_loeschen(&ort, &p.id).expect("loeschen");
        let g = gespraeche_laden(&daten, t("2026-01-02T00:00:00Z")).expect("laden");
        assert!(
            !g.conversations.contains_key(R),
            "Zuordnung entfernt, Eintrag leer"
        );
        assert_eq!(weg["assigned"], json!([R]));
        projekt_wiederherstellen(&ort, weg.as_object().expect("Objekt")).expect("zurueck");
        let g = gespraeche_laden(&daten, t("2026-01-02T00:00:00Z")).expect("laden");
        assert_eq!(g.conversations[R].project.as_deref(), Some("p_0123456789"));
        assert_eq!(
            projekte_laden(&ort.projekte).expect("laden").projects,
            vec![p]
        );
    }

    #[test]
    fn defekte_datei_wird_nie_ueberschrieben() {
        let ordner = tempfile::tempdir().expect("Ordner");
        let daten = ordner.path();
        std::fs::write(pfad_gespraeche(daten), "{kaputt").expect("schreiben");
        let r = gespraeche_aendern(daten, t("2026-01-01T00:00:00Z"), |_| Ok(()));
        assert!(r.is_err());
        assert_eq!(
            std::fs::read_to_string(pfad_gespraeche(daten)).expect("lesen"),
            "{kaputt"
        );
    }

    #[test]
    fn symbole_sind_gueltige_icon_namen() {
        let html = include_str!("index.html");
        for s in SYMBOLE {
            assert!(html.contains(&format!("id=\"i-{s}\"")), "Icon fehlt: {s}");
        }
    }

    #[test]
    fn alte_projects_v1_json_laedt_abwaertskompatibel() {
        let alt = r#"{
            "version": 1,
            "projects": [
                {"id": "p_0123456789", "name": "Alt", "icon": "git", "folder": "/tmp/alt"}
            ]
        }"#;
        let geladen: Projekte = serde_json::from_str(alt).expect("altes Schema");
        assert_eq!(geladen.projects.len(), 1);
        let p = &geladen.projects[0];
        assert_eq!(p.id, "p_0123456789");
        assert_eq!(p.name, "Alt");
        assert_eq!(p.folder.as_deref(), Some("/tmp/alt"));
        assert!(p.instructions.is_none());
        assert!(p.default_backend.is_none());
        assert!(p.default_model.is_none());
        assert!(p.default_access.is_none());
        assert!(p.default_mcp.is_empty());
        assert!(p.pinned_notes.is_empty());
    }

    #[test]
    fn projekt_kontext_crud_validierung_geheimnisfilter_und_grenzen() {
        let ordner = tempfile::tempdir().expect("Ordner");
        let daten = ordner.path().join("daten");
        let projekt_dir = ordner.path().join("workspace").join("app");
        std::fs::create_dir_all(&daten).expect("daten");
        std::fs::create_dir_all(&projekt_dir).expect("app");
        let ort = Ort {
            daten: daten.clone(),
            projekte: ordner.path().join("konfig").join(DATEI_PROJEKTE),
        };
        let b = |w: Value| w.as_object().cloned().expect("Objekt");

        // Anlegen mit allen neuen Feldern + Geheimnis in instructions
        let geheim = "Nutze sk-ant-api03-1234567890abcdefghijklmnopqrstuvwxyz1234567890 nicht";
        let angelegt = projekt_anlegen(
            &ort,
            &b(json!({
                "name": "Kontext-Projekt",
                "icon": "git",
                "folder": projekt_dir.to_str().expect("pfad"),
                "instructions": geheim,
                "default_backend": "deepseek",
                "default_model": "deepseek-chat",
                "default_access": "write",
                "default_mcp": ["filesystem", "git.tools", "filesystem"],
                "pinned_notes": ["work/wissen/arch.md", "public/kontext/index.md", "work/wissen/arch.md"]
            })),
        )
        .expect("anlegen");
        let pid = angelegt["project"]["id"].as_str().expect("id").to_owned();
        let gespeicherte_instr = angelegt["project"]["instructions"]
            .as_str()
            .expect("instructions");
        assert!(
            !gespeicherte_instr.contains("sk-ant-api03-"),
            "Geheimnis muss beim Speichern gefiltert sein"
        );
        assert_eq!(angelegt["project"]["default_backend"], "deepseek");
        assert_eq!(angelegt["project"]["default_model"], "deepseek-chat");
        assert_eq!(angelegt["project"]["default_access"], "write");
        assert_eq!(
            angelegt["project"]["default_mcp"],
            json!(["filesystem", "git.tools"])
        );
        assert_eq!(
            angelegt["project"]["pinned_notes"],
            json!(["work/wissen/arch.md", "public/kontext/index.md"])
        );

        // Exakt 16 KiB erlaubt, 16 KiB + 1 abgelehnt
        let genau_16k = "a".repeat(MAX_INSTRUCTIONS_BYTES);
        projekt_aendern(&ort, &pid, &b(json!({"instructions": genau_16k}))).expect("16 KiB ok");
        let zu_gross = "a".repeat(MAX_INSTRUCTIONS_BYTES + 1);
        assert!(projekt_aendern(&ort, &pid, &b(json!({"instructions": zu_gross}))).is_err());

        // Ungueltige Eingaben, Traversal, NUL, unbekannte Backends/Zugriffe
        for schlecht in [
            json!({"instructions": "abc\0def"}),
            json!({"instructions": "abc\x07def"}),
            json!({"instructions": 42}),
            json!({"default_backend": "unbekannt"}),
            json!({"default_backend": ""}),
            json!({"default_model": "-flag"}),
            json!({"default_model": "mit leerzeichen"}),
            json!({"default_model": "m".repeat(MAX_MODELL_ZEICHEN + 1)}),
            json!({"default_access": "admin"}),
            json!({"default_access": ""}),
            json!({"default_mcp": ["-flag"]}),
            json!({"default_mcp": ["bad;cmd"]}),
            json!({"default_mcp": "kein-array"}),
            json!({"pinned_notes": ["../secret.md"]}),
            json!({"pinned_notes": ["work/../../etc/passwd"]}),
            json!({"pinned_notes": ["/etc/passwd"]}),
            json!({"pinned_notes": ["~/secret.md"]}),
            json!({"pinned_notes": ["work/.env"]}),
            json!({"pinned_notes": ["work\\sub.md"]}),
            json!({"pinned_notes": ["work/a\0b.md"]}),
            json!({"pinned_notes": ["work//leer.md"]}),
            json!({"unbekanntes_feld": true}),
        ] {
            assert!(
                projekt_aendern(&ort, &pid, &b(schlecht.clone())).is_err(),
                "muss abgelehnt werden: {schlecht}"
            );
        }

        // Loeschen und Wiederherstellen bewahrt alle Felder
        let geloescht = projekt_loeschen(&ort, &pid).expect("loeschen");
        projekt_wiederherstellen(&ort, geloescht.as_object().expect("Objekt")).expect("restore");
        let nach = projekte_laden(&ort.projekte).expect("laden");
        assert_eq!(nach.projects.len(), 1);
        assert_eq!(
            nach.projects[0].default_backend.as_deref(),
            Some("deepseek")
        );
        assert_eq!(nach.projects[0].default_access.as_deref(), Some("write"));

        // Felder per null zuruecksetzen
        let geleert = projekt_aendern(
            &ort,
            &pid,
            &b(json!({
                "instructions": null,
                "default_backend": null,
                "default_model": null,
                "default_access": null,
                "default_mcp": [],
                "pinned_notes": []
            })),
        )
        .expect("leeren");
        assert!(geleert["project"]["instructions"].is_null());
        assert!(geleert["project"]["default_backend"].is_null());
        assert_eq!(geleert["project"]["default_mcp"], json!([]));
        assert_eq!(geleert["project"]["pinned_notes"], json!([]));
    }

    #[test]
    fn projekt_kontext_anhaengen_grenzt_ab_und_filtert_geheimnisse() {
        let aus = projekt_kontext_anhaengen(
            "Bitte pruefe main.rs".to_owned(),
            "Nutze token sk-ant-api03-1234567890abcdefghijklmnopqrstuvwxyz1234567890 niemals",
        );
        assert!(aus.starts_with("Bitte pruefe main.rs\n\n"));
        assert!(aus.contains(PROJEKT_KONTEXT_START));
        assert!(aus.contains(PROJEKT_KONTEXT_ENDE));
        assert!(!aus.contains("sk-ant-api03-"));
    }
}
