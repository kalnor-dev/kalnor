//! Einstellungen-Hub fuer Workspace-Pfade, `sources.json`, Wissens-Init, Geheimnisse
//! (`secrets/keys.env`, `secrets/mcp.env`) und MCP-Server (`environment.json`).
//! Geheimniswerte werden niemals im Klartext zurueckgegeben.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPfad, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{AppState, audit_abgewiesen, audit_lokal, json_fehler};
use crate::env_sync::atomar_schreiben_modus;

/// Maximale Request-Groesse fuer Skill-Upload/-Speichern (256 KiB Datei + JSON-Umschlag).
pub(super) const SKILLS_BODY_LIMIT: usize = 300 * 1024;
const MAX_SKILL_NAME: usize = 128;
const MAX_SKILL_DESC: usize = 1024;
const MAX_MCP_NOTE: usize = 200;
const MAX_MCP_ENV: usize = 32;
const MAX_MCP_HEADERS: usize = 16;
const MAX_MCP_ARGS: usize = 64;

const MAX_PFAD: usize = 1024;
const MAX_SECRET_BYTES: usize = 4096;
const STANDARD_KEYS: &[&str] = &[
    "DEEPSEEK_API_KEY",
    "KIMI_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
];
const STANDARD_MCPS: &[&str] = &["GITHUB_TOKEN"];

fn home_pfad() -> Result<PathBuf, &'static str> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or("HOME not set")
}

fn mit_tilde(pfad: &Path, home: &Path) -> String {
    match pfad.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.to_string_lossy()),
        Err(_) => pfad.to_string_lossy().into_owned(),
    }
}

fn sicherer_home_pfad(
    eingabe: &str,
    home: &Path,
    muss_existieren: bool,
) -> Result<PathBuf, &'static str> {
    let eingabe = eingabe.trim();
    if eingabe.is_empty() || eingabe.len() > MAX_PFAD || eingabe.contains('\0') {
        return Err("Invalid path");
    }
    if eingabe.split('/').any(|teil| teil == "..") {
        return Err("Path must not contain ..");
    }
    let absolut = if eingabe == "~" {
        home.to_path_buf()
    } else if let Some(rest) = eingabe.strip_prefix("~/") {
        home.join(rest)
    } else if eingabe.starts_with('/') {
        PathBuf::from(eingabe)
    } else {
        return Err("Path must be absolute or start with ~/");
    };
    let normal: PathBuf = absolut
        .components()
        .filter(|k| !matches!(k, Component::CurDir))
        .collect();
    if normal == home || !normal.starts_with(home) {
        return Err("Path must be inside the home directory");
    }
    let kanonisch_home = fs::canonicalize(home).map_err(|_| "Home directory not readable")?;
    if muss_existieren {
        let kanonisch = fs::canonicalize(&normal).map_err(|_| "Directory does not exist")?;
        if kanonisch == kanonisch_home || !kanonisch.starts_with(&kanonisch_home) {
            return Err("Path must be inside the home directory");
        }
        if !kanonisch.is_dir() {
            return Err("Path is not a directory");
        }
    } else {
        let mut pruefe = normal.as_path();
        while !pruefe.exists() {
            let Some(eltern) = pruefe.parent() else {
                break;
            };
            pruefe = eltern;
        }
        if pruefe.exists() {
            let kanonisch =
                fs::canonicalize(pruefe).map_err(|_| "Target directory not readable")?;
            if kanonisch != kanonisch_home && !kanonisch.starts_with(&kanonisch_home) {
                return Err("Path must be inside the home directory");
            }
        }
    }
    Ok(normal)
}

fn dir_0700(pfad: &Path) -> Result<(), &'static str> {
    fs::create_dir_all(pfad).map_err(|_| "Directory could not be created")?;
    let _ = fs::set_permissions(pfad, fs::Permissions::from_mode(0o700));
    Ok(())
}

fn json_objekt_lesen(pfad: &Path) -> Result<Map<String, Value>, &'static str> {
    if !pfad.exists() {
        return Ok(Map::new());
    }
    let text = fs::read_to_string(pfad).map_err(|_| "Configuration file not readable")?;
    let wert: Value =
        serde_json::from_str(&text).map_err(|_| "Configuration file is not valid JSON")?;
    wert.as_object()
        .cloned()
        .ok_or("Configuration file must be a JSON object")
}

fn json_objekt_schreiben(pfad: &Path, map: &Map<String, Value>) -> Result<(), &'static str> {
    let parent = pfad.parent().ok_or("Invalid file path")?;
    dir_0700(parent)?;
    let mut text = serde_json::to_string_pretty(&Value::Object(map.clone()))
        .map_err(|_| "Configuration could not be serialized")?;
    text.push('\n');
    atomar_schreiben_modus(pfad, text.as_bytes(), 0o600)
        .map_err(|_| "Configuration file could not be written")
}

mod mcps;
#[cfg(test)]
use mcps::*;
pub(super) use mcps::{mcps_lesen, mcps_setzen};
mod env_keys;
#[cfg(test)]
pub(super) use env_keys::registriere_geheimnisse_aus_verzeichnis;
use env_keys::*;
pub(super) use env_keys::{
    geheimnisse_lesen, geheimnisse_loeschen, geheimnisse_setzen,
    registriere_konfigurierte_geheimnisse,
};
mod skills;
#[cfg(test)]
use skills::*;
pub(super) use skills::{skill_lesen, skills_lesen, skills_setzen};
mod workspace;
#[cfg(test)]
use workspace::*;
pub(super) use workspace::{sources_setzen, wissen_init, workspace_lesen};
mod bundles;
pub(super) use bundles::{
    BUNDLE_MAX_BYTES, bundle_deinstallieren, bundle_installieren, bundle_umschalten, bundles_lesen,
};

#[cfg(test)]
mod tests;
