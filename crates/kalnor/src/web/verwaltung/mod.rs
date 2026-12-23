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
use kalnor_protocol::RunId;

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
            .map_err(|_| Fehl::intern("Management file is invalid; nothing was overwritten")),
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
    Err("Cycle in conversation chain")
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

mod api;
use api::*;
pub(super) use api::{
    archiv, einstellungen, endgueltig, hinweis_quittieren, lesen, meta, papierkorb,
    projekt_bearbeiten, projekt_neu, projekt_weg, projekt_zurueck, wiederherstellen_route,
};
mod loeschung;
pub(crate) use loeschung::chat_laufziele;
pub(super) use loeschung::listen_wurzeln;
use loeschung::*;
mod validierung;
use validierung::*;
pub(super) use validierung::{
    projekt_finden_nach_id, projekt_finden_nach_ordner, projekt_id_gueltig,
    projekt_kontext_anhaengen, projekt_nach_ordner_in, projekte_und_gespraeche_lesen,
};

#[cfg(test)]
mod tests;
