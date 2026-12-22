use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use kalnor_ledger::EventStore;
use kalnor_protokoll::{Payload, Wert};

use super::{AppState, audit_abgewiesen, audit_fehler, json_fehler, ledger_lesen, pruefe_cwd};

const MAX_EINTRAEGE: usize = 1000;
const MAX_ZULETZT: usize = 8;
const MELDUNG_UNGUELTIG: &str = "Verzeichnis ungültig";
const MELDUNG_NICHT_LESBAR: &str = "Verzeichnis nicht lesbar";
const MELDUNG_SERVERFEHLER: &str = "Serverfehler";

#[derive(Debug)]
enum VerzeichnisFehler {
    Ungueltig(String),
    NichtLesbar(String),
    Intern(String),
}

impl fmt::Display for VerzeichnisFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ungueltig(detail) | Self::NichtLesbar(detail) | Self::Intern(detail) => {
                f.write_str(detail)
            }
        }
    }
}

impl std::error::Error for VerzeichnisFehler {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VerzeichnisQuery {
    #[serde(rename = "path")]
    pfad: Option<String>,
}

pub(super) async fn liste(
    State(zustand): State<AppState>,
    query: Result<Query<VerzeichnisQuery>, QueryRejection>,
) -> Response {
    const PFAD: &str = "/api/folders";
    let Query(query) = match query {
        Ok(query) => query,
        Err(_) => {
            return fehler_antwort(
                &zustand,
                PFAD,
                VerzeichnisFehler::Ungueltig("ungültige Verzeichnisabfrage".to_owned()),
            );
        }
    };
    let arbeit = zustand.clone();
    let ergebnis =
        tokio::task::spawn_blocking(move || verzeichnis_json(&arbeit, query.pfad.as_deref())).await;
    match ergebnis.unwrap_or_else(|fehler| Err(VerzeichnisFehler::Intern(fehler.to_string()))) {
        Ok(wert) => Json(wert).into_response(),
        Err(fehler) => fehler_antwort(&zustand, PFAD, fehler),
    }
}

pub(super) async fn zuletzt(State(zustand): State<AppState>) -> Response {
    const PFAD: &str = "/api/folders/recent";
    let arbeit = zustand.clone();
    let ergebnis = tokio::task::spawn_blocking(move || zuletzt_json(&arbeit)).await;
    match ergebnis.unwrap_or_else(|fehler| Err(VerzeichnisFehler::Intern(fehler.to_string()))) {
        Ok(wert) => Json(wert).into_response(),
        Err(fehler) => fehler_antwort(&zustand, PFAD, fehler),
    }
}

fn fehler_antwort(zustand: &AppState, pfad: &str, fehler: VerzeichnisFehler) -> Response {
    match fehler {
        VerzeichnisFehler::Ungueltig(detail) => {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, &detail, pfad);
            json_fehler(StatusCode::BAD_REQUEST, MELDUNG_UNGUELTIG)
        }
        VerzeichnisFehler::NichtLesbar(detail) => {
            audit_abgewiesen(zustand, StatusCode::FORBIDDEN, &detail, pfad);
            json_fehler(StatusCode::FORBIDDEN, MELDUNG_NICHT_LESBAR)
        }
        VerzeichnisFehler::Intern(detail) => {
            audit_fehler(zustand, "folders", &detail, Some(pfad));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        }
    }
}

fn verzeichnis_json(zustand: &AppState, pfad: Option<&str>) -> Result<Value, VerzeichnisFehler> {
    let (home, daten) = basis(zustand)?;
    let gewuenscht = match pfad {
        Some(pfad) => PathBuf::from(pfad),
        None => home.clone(),
    };
    let kanonisch = pruefe_verzeichnis(&gewuenscht, &home, &daten)?;
    let (waehlbar, grund) = match pruefe_cwd(&kanonisch.to_string_lossy(), &home, &zustand.daten) {
        Ok(_) => (true, None),
        Err(text) => (false, Some(text)),
    };
    let eltern = if kanonisch == home {
        None
    } else {
        kanonisch
            .parent()
            .map(|pfad| pfad.to_string_lossy().into_owned())
    };
    let mut eintraege = Vec::new();
    let gelesen = std::fs::read_dir(&kanonisch).map_err(|fehler| {
        VerzeichnisFehler::NichtLesbar(format!("Verzeichnis nicht lesbar: {fehler}"))
    })?;
    for eintrag in gelesen {
        let eintrag = eintrag.map_err(|fehler| {
            VerzeichnisFehler::NichtLesbar(format!("Verzeichniseintrag nicht lesbar: {fehler}"))
        })?;
        let name = eintrag.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let Ok(ziel) = std::fs::canonicalize(eintrag.path()) else {
            continue;
        };
        if !ziel.is_dir() || !eintrag_erlaubt(&ziel, &home, &daten) {
            continue;
        }
        eintraege.push((name.to_string_lossy().into_owned(), ziel));
    }
    eintraege.sort_by(|(links, _), (rechts, _)| {
        links
            .to_lowercase()
            .cmp(&rechts.to_lowercase())
            .then_with(|| links.cmp(rechts))
    });
    let abgeschnitten = eintraege.len() > MAX_EINTRAEGE;
    let werte: Vec<Value> = eintraege
        .into_iter()
        .take(MAX_EINTRAEGE)
        .map(|(name, pfad)| {
            json!({
                "name": name,
                "path": pfad.to_string_lossy(),
                "git": pfad.join(".git").exists(),
            })
        })
        .collect();
    Ok(json!({
        "path": kanonisch.to_string_lossy(),
        "display": pfad_anzeige(&kanonisch, &home),
        "parent": eltern,
        "selectable": waehlbar,
        "reason": grund,
        "entries": werte,
        "truncated": abgeschnitten,
    }))
}

fn zuletzt_json(zustand: &AppState) -> Result<Value, VerzeichnisFehler> {
    let (home, _daten) = basis(zustand)?;
    let Some(ledger) = ledger_lesen(&zustand.daten).map_err(VerzeichnisFehler::Intern)? else {
        return Ok(json!([]));
    };
    let run_ids = ledger
        .lauf_ids()
        .map_err(|fehler| VerzeichnisFehler::Intern(format!("Lauf-IDs lesen: {fehler}")))?;
    let mut starts = Vec::new();
    for run_id in run_ids {
        let ereignisse = ledger
            .ereignisse(&run_id)
            .map_err(|fehler| VerzeichnisFehler::Intern(format!("Ereignisse lesen: {fehler}")))?;
        for ereignis in ereignisse {
            if let Payload::RunStarted(gestartet) = ereignis.payload
                && let Wert::Bekannt(cwd) = gestartet.cwd
            {
                starts.push((ereignis.ts, cwd));
                break;
            }
        }
    }
    starts.sort_by(|(links, _), (rechts, _)| rechts.cmp(links));
    let mut gesehen = HashSet::new();
    let mut eintraege = Vec::new();
    for (ts, cwd) in starts {
        let Ok(kanonisch) = pruefe_cwd(&cwd, &home, &zustand.daten) else {
            continue;
        };
        // Gespraeche ohne Projekt haben je Gespraech einen Ordner; sie gehoeren nicht in
        // die Liste der Arbeitsordner.
        if super::allgemein::ist_allgemein(&kanonisch) {
            continue;
        }
        if !gesehen.insert(kanonisch.clone()) {
            continue;
        }
        eintraege.push(json!({
            "path": kanonisch.to_string_lossy(),
            "display": pfad_anzeige(&kanonisch, &home),
            "git": kanonisch.join(".git").exists(),
            "recent": ts,
        }));
        if eintraege.len() == MAX_ZULETZT {
            break;
        }
    }
    Ok(json!(eintraege))
}

fn basis(zustand: &AppState) -> Result<(PathBuf, PathBuf), VerzeichnisFehler> {
    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| VerzeichnisFehler::Ungueltig("HOME fehlt".to_owned()))?;
    let home = std::fs::canonicalize(home)
        .map_err(|fehler| VerzeichnisFehler::Ungueltig(format!("HOME ungültig: {fehler}")))?;
    let daten = std::fs::canonicalize(&zustand.daten)
        .map_err(|fehler| VerzeichnisFehler::Intern(format!("KALNOR_DATA ungültig: {fehler}")))?;
    Ok((home, daten))
}

fn pruefe_verzeichnis(
    pfad: &Path,
    home: &Path,
    daten: &Path,
) -> Result<PathBuf, VerzeichnisFehler> {
    if !pfad.is_absolute()
        || pfad
            .components()
            .any(|teil| matches!(teil, std::path::Component::ParentDir))
    {
        return Err(VerzeichnisFehler::Ungueltig(
            "Pfad ist nicht absolut oder enthaelt ..".to_owned(),
        ));
    }
    let kanonisch = std::fs::canonicalize(pfad).map_err(|fehler| {
        VerzeichnisFehler::Ungueltig(format!("Verzeichnis nicht kanonisierbar: {fehler}"))
    })?;
    if !kanonisch.is_dir() || !eintrag_erlaubt(&kanonisch, home, daten) {
        return Err(VerzeichnisFehler::Ungueltig(
            "Verzeichnis außerhalb der erlaubten Wurzel".to_owned(),
        ));
    }
    Ok(kanonisch)
}

fn eintrag_erlaubt(pfad: &Path, home: &Path, daten: &Path) -> bool {
    if !pfad.starts_with(home) || pfad == daten || pfad.starts_with(daten) {
        return false;
    }
    let Ok(relativ) = pfad.strip_prefix(home) else {
        return false;
    };
    !relativ.components().any(|teil| {
        matches!(teil, std::path::Component::Normal(name) if name.to_string_lossy().starts_with('.'))
    })
}

pub(super) fn pfad_anzeige(pfad: &Path, home: &Path) -> String {
    let home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    if pfad == home {
        return "~".to_owned();
    }
    match pfad.strip_prefix(&home) {
        Ok(relativ) => format!("~/{}", relativ.display()),
        Err(_) => pfad.to_string_lossy().into_owned(),
    }
}
