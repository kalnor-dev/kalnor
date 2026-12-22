//! Ort der Registry (Wissens-Repo mit `ai/environment.json` und `secrets/`):
//! `GET` zeigt den aktiven Pfad samt Quelle, `POST` setzt den Eintrag `registry` in
//! `catalog.v1.json`. Der Pfad bestimmt, welcher Ordner vor Laeufen geschuetzt wird; darum
//! wird streng geprueft und nur dieser eine Eintrag geschrieben.

use std::path::{Component, Path, PathBuf};

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AppState, audit_abgewiesen, audit_lokal, json_fehler};
use crate::katalog::{KatalogPfade, RegistryQuelle};

const MAX_PFAD: usize = 1024;
const PFAD: &str = "/api/settings/registry";

/// Pfad mit `~` statt HOME fuer Anzeige und Audit.
fn mit_tilde(pfad: &Path, home: &Path) -> String {
    match pfad.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.to_string_lossy()),
        Err(_) => pfad.to_string_lossy().into_owned(),
    }
}

/// `GET /api/settings/registry`: `{configured, source, path, text?}`; `source` ist `config`
/// (catalog.v1.json), `aios` (~/.config/aios/repo) oder `none`.
pub(super) async fn lesen() -> Response {
    let antwort = tokio::task::spawn_blocking(|| match KatalogPfade::laden() {
        Ok(p) => json!({
            "configured": true,
            "source": match p.registry_quelle {
                RegistryQuelle::Konfig => "config",
                RegistryQuelle::Aios => "aios",
            },
            "path": mit_tilde(&p.repo, &p.home),
        }),
        Err(fehler) => json!({
            "configured": false,
            "source": "none",
            "path": null,
            "text": fehler.to_string(),
        }),
    })
    .await;
    match antwort {
        Ok(wert) => Json(wert).into_response(),
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Registry konnte nicht gelesen werden",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Formular {
    path: String,
}

fn finde_registry_datei(absolut: &Path) -> Option<PathBuf> {
    let env = absolut.join("env/environment.json");
    if env.is_file() {
        return Some(env);
    }
    let ai = absolut.join("ai/environment.json");
    if ai.is_file() {
        return Some(ai);
    }
    None
}

/// Prueft den Repo-Pfad und liefert ihn absolut. Fehler sind feste Texte.
fn repo_pruefen(eingabe: &str, home: &Path) -> Result<PathBuf, &'static str> {
    let eingabe = eingabe.trim();
    if eingabe.is_empty() || eingabe.len() > MAX_PFAD || eingabe.contains('\0') {
        return Err("Pfad ungültig");
    }
    if eingabe.split('/').any(|teil| teil == "..") {
        return Err("Pfad darf kein .. enthalten");
    }
    let absolut = if let Some(rest) = eingabe.strip_prefix("~/") {
        home.join(rest)
    } else if eingabe.starts_with('/') {
        PathBuf::from(eingabe)
    } else {
        return Err("Pfad muss absolut sein oder mit ~/ beginnen");
    };
    // Normalisieren (doppelte und abschliessende Schraegstriche, `.`).
    let absolut: PathBuf = absolut
        .components()
        .filter(|k| !matches!(k, Component::CurDir))
        .collect();
    if absolut == home || !absolut.starts_with(home) {
        return Err("Pfad muss unter dem Home-Ordner liegen");
    }
    // Symlinks nicht aus dem Home-Ordner heraus folgen lassen.
    let kanonisch = std::fs::canonicalize(&absolut).map_err(|_| "Ordner existiert nicht")?;
    let kanonisch_home = std::fs::canonicalize(home).map_err(|_| "Home-Ordner nicht lesbar")?;
    if kanonisch == kanonisch_home || !kanonisch.starts_with(&kanonisch_home) {
        return Err("Pfad muss unter dem Home-Ordner liegen");
    }
    if !kanonisch.is_dir() {
        return Err("Pfad ist kein Ordner");
    }
    let registry = finde_registry_datei(&absolut)
        .ok_or("env/environment.json (oder ai/environment.json) fehlt oder ist nicht lesbar")?;
    let text = std::fs::read_to_string(&registry).map_err(
        |_| "env/environment.json (oder ai/environment.json) fehlt oder ist nicht lesbar",
    )?;
    serde_json::from_str::<Value>(&text).map_err(|_| "environment.json ist kein gültiges JSON")?;
    Ok(absolut)
}

/// Setzt `registry` in `catalog.v1.json` (atomar, andere Eintraege bleiben). Fehler sind
/// feste Texte; eine vorhandene, aber ungueltige Datei wird nie ueberschrieben.
fn eintragen(repo: &Path, home: &Path) -> Result<(), &'static str> {
    let ordner = crate::konfig::konfig_verzeichnis().ok_or("Konfigurationsordner unbekannt")?;
    let ziel = ordner.join("catalog.v1.json");
    let mut konfig =
        match crate::konfig::lies_konfig_mit_rueckfall("catalog.v1.json", "katalog.v1.json") {
            Some(text) => serde_json::from_str::<Value>(&text)
                .ok()
                .filter(Value::is_object)
                .ok_or("catalog.v1.json ist ungültig; nichts geschrieben")?,
            None if ziel.exists() => return Err("catalog.v1.json kann nicht gelesen werden"),
            None => json!({}),
        };
    let datei = finde_registry_datei(repo).unwrap_or_else(|| repo.join("env/environment.json"));
    konfig["registry"] = json!(mit_tilde(&datei, home));
    let mut text = serde_json::to_string_pretty(&konfig).map_err(|_| "Konfiguration ungültig")?;
    text.push('\n');
    std::fs::create_dir_all(&ordner).map_err(|_| "Konfigurationsordner nicht schreibbar")?;
    crate::kette::dateien::atomar_schreiben(&ziel, text.as_bytes())
        .map_err(|_| "catalog.v1.json konnte nicht geschrieben werden")
}

/// `POST /api/settings/registry` `{path}`: 200 `{ok, path}`; 400 bei ungueltigem Pfad.
pub(super) async fn setzen(
    State(zustand): State<AppState>,
    koerper: Result<Json<Formular>, JsonRejection>,
) -> Response {
    let Ok(Json(formular)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig");
    };
    let Some(home) = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
    else {
        return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "HOME nicht gesetzt");
    };
    let ergebnis = tokio::task::spawn_blocking(move || {
        let repo = repo_pruefen(&formular.path, &home).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        eintragen(&repo, &home).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        Ok::<String, (StatusCode, &'static str)>(mit_tilde(&repo, &home))
    })
    .await;
    match ergebnis {
        Ok(Ok(pfad)) => {
            audit_lokal(
                &zustand,
                "registry_set",
                "ok",
                "registry",
                Some(("path", &pfad)),
            );
            Json(json!({"ok": true, "path": pfad})).into_response()
        }
        Ok(Err((status, grund))) => {
            let ergebnis = if status == StatusCode::BAD_REQUEST {
                "rejected"
            } else {
                "failed"
            };
            audit_lokal(
                &zustand,
                "registry_set",
                ergebnis,
                "registry",
                Some(("reason", grund)),
            );
            json_fehler(status, grund)
        }
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Registry konnte nicht gespeichert werden",
        ),
    }
}
