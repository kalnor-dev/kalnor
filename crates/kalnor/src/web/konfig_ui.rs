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
    "OPENROUTER_API_KEY",
];
const STANDARD_MCPS: &[&str] = &["GITHUB_TOKEN"];

fn home_pfad() -> Result<PathBuf, &'static str> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or("HOME nicht gesetzt")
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
        return Err("Pfad ungültig");
    }
    if eingabe.split('/').any(|teil| teil == "..") {
        return Err("Pfad darf kein .. enthalten");
    }
    let absolut = if eingabe == "~" {
        home.to_path_buf()
    } else if let Some(rest) = eingabe.strip_prefix("~/") {
        home.join(rest)
    } else if eingabe.starts_with('/') {
        PathBuf::from(eingabe)
    } else {
        return Err("Pfad muss absolut sein oder mit ~/ beginnen");
    };
    let normal: PathBuf = absolut
        .components()
        .filter(|k| !matches!(k, Component::CurDir))
        .collect();
    if normal == home || !normal.starts_with(home) {
        return Err("Pfad muss unter dem Home-Ordner liegen");
    }
    let kanonisch_home = fs::canonicalize(home).map_err(|_| "Home-Ordner nicht lesbar")?;
    if muss_existieren {
        let kanonisch = fs::canonicalize(&normal).map_err(|_| "Ordner existiert nicht")?;
        if kanonisch == kanonisch_home || !kanonisch.starts_with(&kanonisch_home) {
            return Err("Pfad muss unter dem Home-Ordner liegen");
        }
        if !kanonisch.is_dir() {
            return Err("Pfad ist kein Ordner");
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
            let kanonisch = fs::canonicalize(pruefe).map_err(|_| "Zielordner nicht lesbar")?;
            if kanonisch != kanonisch_home && !kanonisch.starts_with(&kanonisch_home) {
                return Err("Pfad muss unter dem Home-Ordner liegen");
            }
        }
    }
    Ok(normal)
}

fn dir_0700(pfad: &Path) -> Result<(), &'static str> {
    fs::create_dir_all(pfad).map_err(|_| "Ordner konnte nicht angelegt werden")?;
    let _ = fs::set_permissions(pfad, fs::Permissions::from_mode(0o700));
    Ok(())
}

fn json_objekt_lesen(pfad: &Path) -> Result<Map<String, Value>, &'static str> {
    if !pfad.exists() {
        return Ok(Map::new());
    }
    let text = fs::read_to_string(pfad).map_err(|_| "Konfigurationsdatei nicht lesbar")?;
    let wert: Value =
        serde_json::from_str(&text).map_err(|_| "Konfigurationsdatei ist kein gültiges JSON")?;
    wert.as_object()
        .cloned()
        .ok_or("Konfigurationsdatei muss ein JSON-Objekt sein")
}

fn json_objekt_schreiben(pfad: &Path, map: &Map<String, Value>) -> Result<(), &'static str> {
    let parent = pfad.parent().ok_or("Ungültiger Dateipfad")?;
    dir_0700(parent)?;
    let mut text = serde_json::to_string_pretty(&Value::Object(map.clone()))
        .map_err(|_| "Konfiguration konnte nicht serialisiert werden")?;
    text.push('\n');
    atomar_schreiben_modus(pfad, text.as_bytes(), 0o600)
        .map_err(|_| "Konfigurationsdatei konnte nicht geschrieben werden")
}

fn scope_wurzel(pfad_str: &str, scope: &str, home: &Path) -> String {
    let trimmed = pfad_str.trim().trim_end_matches('/');
    let suffix = format!("/{scope}");
    let ohne_scope = trimmed.strip_suffix(&suffix).unwrap_or(trimmed);
    let pb = if let Some(rest) = ohne_scope.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(ohne_scope)
    };
    mit_tilde(&pb, home)
}

fn workspace_zusammenfassen(
    konfig_dir: &Path,
    state_dir: &Path,
    home: &Path,
) -> Result<Value, &'static str> {
    let secrets_dir = konfig_dir.join("secrets");
    let sources_pfad = konfig_dir.join("sources.json");
    let env_dir = crate::env_sync::finde_env_dir(None).unwrap_or_else(|_| konfig_dir.to_path_buf());
    let mut knowledge_root = String::new();
    let mut pub_on = false;
    let mut work_on = false;
    let mut priv_on = false;
    let mut env_dir_cfg = String::new();
    let mut usage_enabled = false;
    let mut usage_path = String::new();
    let mut usage_machine = String::new();
    let mut usage_git = false;
    let configured = sources_pfad.is_file();

    if configured && let Ok(obj) = json_objekt_lesen(&sources_pfad) {
        if let Some(src) = obj.get("sources").and_then(Value::as_object) {
            for (scope, flag) in [
                ("public", &mut pub_on),
                ("work", &mut work_on),
                ("private", &mut priv_on),
            ] {
                if let Some(root) = src
                    .get(scope)
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("root"))
                    .and_then(Value::as_str)
                {
                    *flag = true;
                    if knowledge_root.is_empty() {
                        knowledge_root = scope_wurzel(root, scope, home);
                    }
                }
            }
        }
        if let Some(ed) = obj.get("env_dir").and_then(Value::as_str) {
            env_dir_cfg = ed.trim().to_owned();
        }
        if let Some(us) = obj.get("usage_sync").and_then(Value::as_object) {
            usage_path = us
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            usage_enabled = us
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(!usage_path.is_empty());
            usage_machine = us
                .get("machine_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            usage_git = us.get("git_sync").and_then(Value::as_bool).unwrap_or(false);
        }
    }

    Ok(json!({
        "paths": {
            "config": mit_tilde(konfig_dir, home),
            "state": mit_tilde(state_dir, home),
            "secrets": mit_tilde(&secrets_dir, home),
            "env_dir": mit_tilde(&env_dir, home),
            "knowledge": if knowledge_root.is_empty() { Value::Null } else { Value::String(knowledge_root.clone()) },
        },
        "sources": {
            "configured": configured,
            "knowledge_root": knowledge_root,
            "scopes": {
                "public": pub_on,
                "work": work_on,
                "private": priv_on,
            },
            "env_dir": env_dir_cfg,
            "usage_sync": {
                "enabled": usage_enabled,
                "path": usage_path,
                "machine_id": usage_machine,
                "git_sync": usage_git,
            }
        }
    }))
}

/// `GET /api/settings/workspace`: Pfade ("Wo liegt was?") und aktueller Stand von `sources.json`.
pub(super) async fn workspace_lesen() -> Response {
    let antwort = tokio::task::spawn_blocking(|| {
        let home = home_pfad()?;
        let konfig = crate::konfig::konfig_verzeichnis().ok_or("Konfigurationsordner unbekannt")?;
        let state = crate::konfig::daten_verzeichnis_lesend()
            .unwrap_or_else(|_| home.join(".local/state/kalnor"));
        workspace_zusammenfassen(&konfig, &state, &home)
    })
    .await;
    match antwort {
        Ok(Ok(wert)) => Json(wert).into_response(),
        Ok(Err(grund)) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, grund),
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Workspace-Status konnte nicht gelesen werden",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScopesForm {
    public: bool,
    work: bool,
    private: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UsageSyncForm {
    enabled: bool,
    #[serde(default)]
    path: String,
    #[serde(default)]
    machine_id: String,
    #[serde(default)]
    git_sync: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SourcesForm {
    #[serde(default)]
    knowledge_root: String,
    scopes: ScopesForm,
    #[serde(default)]
    env_dir: String,
    usage_sync: UsageSyncForm,
}

fn sources_speichern_in(
    konfig_dir: &Path,
    home: &Path,
    form: &SourcesForm,
) -> Result<(), (StatusCode, &'static str)> {
    let sources_pfad = konfig_dir.join("sources.json");
    let mut obj =
        json_objekt_lesen(&sources_pfad).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if !obj.contains_key("version") {
        obj.insert("version".to_owned(), json!(1));
    }

    let k_root = form.knowledge_root.trim();
    if k_root.is_empty() {
        obj.insert("sources".to_owned(), json!({}));
    } else {
        let abs =
            sicherer_home_pfad(k_root, home, true).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        let base_tilde = mit_tilde(&abs, home);
        let mut src_map = Map::new();
        for (scope, aktiv) in [
            ("public", form.scopes.public),
            ("work", form.scopes.work),
            ("private", form.scopes.private),
        ] {
            if aktiv {
                src_map.insert(
                    scope.to_owned(),
                    json!({ "root": format!("{base_tilde}/{scope}") }),
                );
            }
        }
        obj.insert("sources".to_owned(), Value::Object(src_map));
    }

    let env_dir = form.env_dir.trim();
    if env_dir.is_empty() {
        obj.remove("env_dir");
    } else {
        let abs =
            sicherer_home_pfad(env_dir, home, true).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        obj.insert("env_dir".to_owned(), Value::String(mit_tilde(&abs, home)));
    }

    let u_path = form.usage_sync.path.trim();
    let u_machine = form.usage_sync.machine_id.trim();
    if u_machine.len() > 64 || u_machine.chars().any(|c| c.is_control()) {
        return Err((StatusCode::BAD_REQUEST, "Maschinenkennung ungültig"));
    }
    if !form.usage_sync.enabled && u_path.is_empty() && u_machine.is_empty() {
        obj.remove("usage_sync");
    } else {
        let speicher_pfad = if u_path.is_empty() {
            String::new()
        } else {
            let abs = sicherer_home_pfad(u_path, home, false)
                .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
            mit_tilde(&abs, home)
        };
        obj.insert(
            "usage_sync".to_owned(),
            json!({
                "enabled": form.usage_sync.enabled,
                "path": speicher_pfad,
                "machine_id": u_machine,
                "git_sync": form.usage_sync.git_sync,
            }),
        );
    }

    json_objekt_schreiben(&sources_pfad, &obj).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
}

/// `POST /api/settings/sources`: schreibt `sources.json` atomar (0600).
pub(super) async fn sources_setzen(
    State(zustand): State<AppState>,
    koerper: Result<Json<SourcesForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/sources";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig");
    };
    let ergebnis = tokio::task::spawn_blocking(move || {
        let home = home_pfad().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let konfig = crate::konfig::konfig_verzeichnis().ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Konfigurationsordner unbekannt",
        ))?;
        sources_speichern_in(&konfig, &home, &form)
    })
    .await;
    match ergebnis {
        Ok(Ok(())) => {
            audit_lokal(&zustand, "sources_set", "ok", "sources", None);
            Json(json!({ "ok": true })).into_response()
        }
        Ok(Err((status, grund))) => {
            audit_lokal(
                &zustand,
                "sources_set",
                "rejected",
                "sources",
                Some(("reason", grund)),
            );
            json_fehler(status, grund)
        }
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "sources.json konnte nicht gespeichert werden",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InitWissenForm {
    path: String,
}

fn wissen_init_in(
    konfig_dir: &Path,
    home: &Path,
    pfad_eingabe: &str,
) -> Result<(String, Vec<String>), (StatusCode, &'static str)> {
    let ziel =
        sicherer_home_pfad(pfad_eingabe, home, false).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    fs::create_dir_all(&ziel).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Ordner konnte nicht erstellt werden",
        )
    })?;
    let mut erstellt = Vec::new();
    for unter in ["public", "work", "private", "_meta"] {
        let p = ziel.join(unter);
        if !p.exists() {
            fs::create_dir_all(&p).map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Unterordner konnte nicht erstellt werden",
                )
            })?;
            erstellt.push(format!("{unter}/"));
        }
    }
    let starter = [
        (
            "INDEX.md",
            "# Wissensdatenbank\n\nEinstiegspunkt für kuratierte Notizen (`public/`, `work/`, `private/`).\n",
        ),
        ("log.md", "# Änderungsprotokoll\n"),
        (
            "_meta/frontmatter-schema.md",
            "# Frontmatter-Schema\n\nPflichtfelder für Notizen:\n- `title`: Kurzer Titel\n- `scope`: `public` | `work` | `private`\n- `status`: `draft` | `active` | `archived`\n- `verified`: `false` | `true`\n",
        ),
    ];
    for (rel, inhalt) in starter {
        let p = ziel.join(rel);
        if !p.exists() {
            atomar_schreiben_modus(&p, inhalt.as_bytes(), 0o644).map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Starter-Datei konnte nicht geschrieben werden",
                )
            })?;
            erstellt.push(rel.to_owned());
        }
    }

    let sources_pfad = konfig_dir.join("sources.json");
    let mut obj =
        json_objekt_lesen(&sources_pfad).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if !obj.contains_key("version") {
        obj.insert("version".to_owned(), json!(1));
    }
    let tilde = mit_tilde(&ziel, home);
    obj.insert(
        "sources".to_owned(),
        json!({
            "public": { "root": format!("{tilde}/public") },
            "work": { "root": format!("{tilde}/work") },
            "private": { "root": format!("{tilde}/private") },
        }),
    );
    json_objekt_schreiben(&sources_pfad, &obj)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok((tilde, erstellt))
}

/// `POST /api/settings/knowledge/init`: legt Grundstruktur an und verbindet `sources.json`.
pub(super) async fn wissen_init(
    State(zustand): State<AppState>,
    koerper: Result<Json<InitWissenForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/knowledge/init";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig");
    };
    let ergebnis = tokio::task::spawn_blocking(move || {
        let home = home_pfad().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let konfig = crate::konfig::konfig_verzeichnis().ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Konfigurationsordner unbekannt",
        ))?;
        wissen_init_in(&konfig, &home, &form.path)
    })
    .await;
    match ergebnis {
        Ok(Ok((path, created_files))) => {
            audit_lokal(
                &zustand,
                "knowledge_init",
                "ok",
                "knowledge",
                Some(("path", &path)),
            );
            Json(json!({ "ok": true, "path": path, "created_files": created_files }))
                .into_response()
        }
        Ok(Err((status, grund))) => {
            audit_lokal(
                &zustand,
                "knowledge_init",
                "rejected",
                "knowledge",
                Some(("reason", grund)),
            );
            json_fehler(status, grund)
        }
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Wissensordner konnte nicht initialisiert werden",
        ),
    }
}

fn gueltiger_secret_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 2
        && bytes.len() <= 64
        && bytes[0].is_ascii_uppercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

fn parse_env_keys(pfad: &Path) -> BTreeSet<String> {
    crate::konfig::lese_env_datei(pfad)
        .into_iter()
        .filter(|(k, v)| gueltiger_secret_name(k) && !v.is_empty())
        .map(|(k, _)| k)
        .collect()
}

fn format_env_zeile(name: &str, value: &str) -> String {
    let needs_quotes = value
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | '#' | '$'));
    if !needs_quotes {
        return format!("{name}={value}");
    }
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("{name}=\"{escaped}\"")
}

fn secret_in_datei_setzen(pfad: &Path, name: &str, value: &str) -> Result<(), &'static str> {
    let parent = pfad.parent().ok_or("Ungültiger Geheimnispfad")?;
    dir_0700(parent)?;
    let bestehend = if pfad.exists() {
        fs::read_to_string(pfad).map_err(|_| "Geheimnisdatei nicht lesbar")?
    } else {
        String::new()
    };
    let neue_zeile = format_env_zeile(name, value);
    let mut zeilen = Vec::new();
    let mut ersetzt = false;
    for z in bestehend.lines() {
        let t = z.trim();
        let ohne_export = t.strip_prefix("export ").map(str::trim_start).unwrap_or(t);
        let passt = !t.is_empty()
            && !t.starts_with('#')
            && ohne_export
                .split_once('=')
                .is_some_and(|(k, _)| k.trim() == name);
        if passt {
            if !ersetzt {
                zeilen.push(neue_zeile.clone());
                ersetzt = true;
            }
        } else {
            zeilen.push(z.to_owned());
        }
    }
    if !ersetzt {
        zeilen.push(neue_zeile);
    }
    let mut out = zeilen.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    atomar_schreiben_modus(pfad, out.as_bytes(), 0o600)
        .map_err(|_| "Geheimnisdatei konnte nicht geschrieben werden")
}

fn secret_aus_datei_entfernen(pfad: &Path, name: &str) -> Result<(), &'static str> {
    if !pfad.exists() {
        return Ok(());
    }
    let bestehend = fs::read_to_string(pfad).map_err(|_| "Geheimnisdatei nicht lesbar")?;
    let mut zeilen = Vec::new();
    for z in bestehend.lines() {
        let t = z.trim();
        let ohne_export = t.strip_prefix("export ").map(str::trim_start).unwrap_or(t);
        let passt = !t.is_empty()
            && !t.starts_with('#')
            && ohne_export
                .split_once('=')
                .is_some_and(|(k, _)| k.trim() == name);
        if !passt {
            zeilen.push(z.to_owned());
        }
    }
    let mut out = zeilen.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    atomar_schreiben_modus(pfad, out.as_bytes(), 0o600)
        .map_err(|_| "Geheimnisdatei konnte nicht geschrieben werden")
}

fn geheimnis_liste_bauen(pfad: &Path, standard: &[&str]) -> Vec<Value> {
    let gesetzt = parse_env_keys(pfad);
    let mut eintraege = BTreeMap::<String, bool>::new();
    for k in standard {
        eintraege.insert((*k).to_owned(), true);
    }
    for k in &gesetzt {
        eintraege.entry(k.clone()).or_insert(false);
    }
    eintraege
        .into_iter()
        .map(|(name, ist_standard)| {
            json!({
                "name": name,
                "set": gesetzt.contains(&name),
                "standard": ist_standard,
            })
        })
        .collect()
}

/// `GET /api/settings/secrets`: liefert NUR Key-Namen und `set`-Status, niemals Klartextwerte.
pub(super) async fn geheimnisse_lesen() -> Response {
    let antwort = tokio::task::spawn_blocking(|| {
        let dir = crate::konfig::konfig_verzeichnis_fuer_geheimnisse()
            .ok_or("Geheimnisordner unbekannt")?
            .join("secrets");
        let keys = geheimnis_liste_bauen(&dir.join("keys.env"), STANDARD_KEYS);
        let mcp = geheimnis_liste_bauen(&dir.join("mcp.env"), STANDARD_MCPS);
        Ok::<Value, &'static str>(json!({ "keys": keys, "mcp": mcp }))
    })
    .await;
    match antwort {
        Ok(Ok(wert)) => Json(wert).into_response(),
        Ok(Err(grund)) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, grund),
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Geheimnisstatus konnte nicht gelesen werden",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SecretSetForm {
    file: String,
    name: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SecretDelForm {
    file: String,
    name: String,
}

fn secret_dateiname(file: &str) -> Result<&'static str, &'static str> {
    match file {
        "keys" => Ok("keys.env"),
        "mcp" => Ok("mcp.env"),
        _ => Err("Ungültige Geheimnisdatei (erlaubt: keys oder mcp)"),
    }
}

/// `POST /api/settings/secrets`: setzt einen Schlüssel (atomar `0600`, ohne Rückgabe des Werts).
pub(super) async fn geheimnisse_setzen(
    State(zustand): State<AppState>,
    koerper: Result<Json<SecretSetForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/secrets";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig");
    };
    let name = form.name.trim().to_owned();
    let file_key = form.file.trim().to_owned();
    let value = form.value;
    if !gueltiger_secret_name(&name) {
        return json_fehler(
            StatusCode::BAD_REQUEST,
            "Schlüsselname ungültig (z. B. MY_API_KEY)",
        );
    }
    if value.is_empty()
        || value.len() > MAX_SECRET_BYTES
        || value.contains('\n')
        || value.contains('\r')
        || value.contains('\0')
    {
        return json_fehler(StatusCode::BAD_REQUEST, "Schlüsselwert ungültig");
    }
    let Ok(dateiname) = secret_dateiname(&file_key) else {
        return json_fehler(StatusCode::BAD_REQUEST, "Ungültige Geheimnisdatei");
    };

    let name_audit = name.clone();
    let ergebnis = tokio::task::spawn_blocking(move || {
        let dir = crate::konfig::konfig_verzeichnis_fuer_geheimnisse()
            .ok_or((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Geheimnisordner unbekannt",
            ))?
            .join("secrets");
        secret_in_datei_setzen(&dir.join(dateiname), &name, &value)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
    })
    .await;
    match ergebnis {
        Ok(Ok(())) => {
            audit_lokal(
                &zustand,
                "secret_set",
                "ok",
                "secrets",
                Some(("name", &name_audit)),
            );
            Json(json!({ "ok": true, "file": file_key, "name": name_audit })).into_response()
        }
        Ok(Err((status, grund))) => {
            audit_lokal(
                &zustand,
                "secret_set",
                "failed",
                "secrets",
                Some(("reason", grund)),
            );
            json_fehler(status, grund)
        }
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Schlüssel konnte nicht gespeichert werden",
        ),
    }
}

/// `POST /api/settings/secrets/delete`: entfernt einen Schlüssel aus `keys.env` oder `mcp.env`.
pub(super) async fn geheimnisse_loeschen(
    State(zustand): State<AppState>,
    koerper: Result<Json<SecretDelForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/secrets/delete";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig");
    };
    let name = form.name.trim().to_owned();
    let file_key = form.file.trim().to_owned();
    if !gueltiger_secret_name(&name) {
        return json_fehler(StatusCode::BAD_REQUEST, "Schlüsselname ungültig");
    }
    let Ok(dateiname) = secret_dateiname(&file_key) else {
        return json_fehler(StatusCode::BAD_REQUEST, "Ungültige Geheimnisdatei");
    };
    let name_audit = name.clone();
    let ergebnis = tokio::task::spawn_blocking(move || {
        let dir = crate::konfig::konfig_verzeichnis_fuer_geheimnisse()
            .ok_or((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Geheimnisordner unbekannt",
            ))?
            .join("secrets");
        secret_aus_datei_entfernen(&dir.join(dateiname), &name)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
    })
    .await;
    match ergebnis {
        Ok(Ok(())) => {
            audit_lokal(
                &zustand,
                "secret_delete",
                "ok",
                "secrets",
                Some(("name", &name_audit)),
            );
            Json(json!({ "ok": true, "file": file_key, "name": name_audit })).into_response()
        }
        Ok(Err((status, grund))) => json_fehler(status, grund),
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Schlüssel konnte nicht gelöscht werden",
        ),
    }
}

fn aktive_env_datei(konfig_dir: &Path) -> PathBuf {
    crate::env_sync::finde_env_dir(None)
        .unwrap_or_else(|_| konfig_dir.to_path_buf())
        .join("environment.json")
}

/// Fertige, neutrale MCP-Vorlagen fuer Stdio-, HTTP- und SSE-Server (ohne private/Homelab-Namen).
pub(super) fn neutrale_mcp_vorlagen() -> Value {
    json!([
        {
            "id": "filesystem",
            "name": "filesystem",
            "transport": "stdio",
            "command": "npx",
            "args": ["-y", "@modelcontextprotocol/server-filesystem", "~/Documents"],
            "url": "",
            "env": {},
            "headers": {},
            "secret_keys": [],
            "note": "Local filesystem access (configure allowed directory path)"
        },
        {
            "id": "github",
            "name": "github",
            "transport": "stdio",
            "command": "npx",
            "args": ["-y", "@modelcontextprotocol/server-github"],
            "url": "",
            "env": { "GITHUB_PERSONAL_ACCESS_TOKEN": "${GITHUB_TOKEN}" },
            "headers": {},
            "secret_keys": ["GITHUB_TOKEN"],
            "note": "GitHub repositories, issues and pull requests"
        },
        {
            "id": "fetch",
            "name": "fetch",
            "transport": "stdio",
            "command": "uvx",
            "args": ["mcp-server-fetch"],
            "url": "",
            "env": {},
            "headers": {},
            "secret_keys": [],
            "note": "Fetch and convert web pages to Markdown"
        },
        {
            "id": "postgres",
            "name": "postgres",
            "transport": "stdio",
            "command": "npx",
            "args": ["-y", "@modelcontextprotocol/server-postgres"],
            "url": "",
            "env": { "DATABASE_URL": "${POSTGRES_URL}" },
            "headers": {},
            "secret_keys": ["POSTGRES_URL"],
            "note": "Read-only PostgreSQL schema and query access"
        },
        {
            "id": "remote-http",
            "name": "remote-http",
            "transport": "http",
            "command": "",
            "args": [],
            "url": "https://mcp.example.com/mcp",
            "env": {},
            "headers": { "Authorization": "Bearer ${REMOTE_MCP_TOKEN}" },
            "secret_keys": ["REMOTE_MCP_TOKEN"],
            "note": "Remote Streamable HTTP MCP server with bearer token"
        },
        {
            "id": "remote-sse",
            "name": "remote-sse",
            "transport": "sse",
            "command": "",
            "args": [],
            "url": "https://mcp.example.com/sse",
            "env": {},
            "headers": { "Authorization": "Bearer ${REMOTE_SSE_TOKEN}" },
            "secret_keys": ["REMOTE_SSE_TOKEN"],
            "note": "Remote SSE MCP server with bearer token"
        }
    ])
}

fn sammle_secret_platzhalter(wert: &Value, ziel: &mut BTreeSet<String>) {
    match wert {
        Value::String(text) => {
            let mut rest = text.as_str();
            while let Some((_, nach)) = rest.split_once("${") {
                let Some((name, ende)) = nach.split_once('}') else {
                    break;
                };
                if !name.starts_with("env:") && gueltiger_secret_name(name) {
                    ziel.insert(name.to_owned());
                }
                rest = ende;
            }
        }
        Value::Array(liste) => liste
            .iter()
            .for_each(|v| sammle_secret_platzhalter(v, ziel)),
        Value::Object(map) => map
            .values()
            .for_each(|v| sammle_secret_platzhalter(v, ziel)),
        _ => {}
    }
}

fn json_string_map(wert: Option<&Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(map) = wert.and_then(Value::as_object) {
        for (k, v) in map {
            if let Some(s) = v.as_str() {
                out.insert(k.clone(), s.to_owned());
            }
        }
    }
    out
}

fn mcps_zusammenfassen(
    env_datei: &Path,
    secrets_dir: &Path,
    home: &Path,
) -> Result<Value, &'static str> {
    let exists = env_datei.is_file();
    let mcp_env_pfad = secrets_dir.join("mcp.env");
    let gesetzte_secrets = parse_env_keys(&mcp_env_pfad);
    let available_secrets = geheimnis_liste_bauen(&mcp_env_pfad, STANDARD_MCPS);
    let mut servers = Vec::new();
    if exists {
        let obj = json_objekt_lesen(env_datei)?;
        if let Some(arr) = obj.get("mcp").and_then(Value::as_array) {
            for item in arr {
                let Some(o) = item.as_object() else {
                    continue;
                };
                let Some(name) = o.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let transport = o
                    .get("transport")
                    .and_then(Value::as_str)
                    .unwrap_or("stdio");
                let command = o.get("command").and_then(Value::as_str).unwrap_or("");
                let args: Vec<String> = o
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let url = o.get("url").and_then(Value::as_str).unwrap_or("");
                let env = json_string_map(o.get("env"));
                let headers = json_string_map(o.get("headers"));
                let enabled = o.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                let note = o
                    .get("note")
                    .or_else(|| o.get("hinweis"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mut refs = BTreeSet::new();
                for feld in ["url", "env", "headers"] {
                    if let Some(v) = o.get(feld) {
                        sammle_secret_platzhalter(v, &mut refs);
                    }
                }
                let secret_keys: Vec<Value> = refs
                    .into_iter()
                    .map(|k| {
                        json!({
                            "name": k,
                            "set": gesetzte_secrets.contains(&k),
                        })
                    })
                    .collect();
                servers.push(json!({
                    "name": name,
                    "transport": transport,
                    "command": command,
                    "args": args,
                    "url": url,
                    "env": env,
                    "headers": headers,
                    "enabled": enabled,
                    "note": note,
                    "secret_keys": secret_keys,
                }));
            }
        }
    }
    Ok(json!({
        "path": mit_tilde(env_datei, home),
        "exists": exists,
        "servers": servers,
        "available_secrets": available_secrets,
        "templates": neutrale_mcp_vorlagen(),
    }))
}

/// `GET /api/settings/mcps`: listet konfigurierte MCP-Server, Secret-Status und neutrale Vorlagen.
pub(super) async fn mcps_lesen() -> Response {
    let antwort = tokio::task::spawn_blocking(|| {
        let home = home_pfad()?;
        let konfig = crate::konfig::konfig_verzeichnis().ok_or("Konfigurationsordner unbekannt")?;
        let secrets_dir = crate::konfig::konfig_verzeichnis_fuer_geheimnisse()
            .unwrap_or_else(|| konfig.clone())
            .join("secrets");
        let env_datei = aktive_env_datei(&konfig);
        mcps_zusammenfassen(&env_datei, &secrets_dir, &home)
    })
    .await;
    match antwort {
        Ok(Ok(wert)) => Json(wert).into_response(),
        Ok(Err(grund)) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, grund),
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "MCP-Konfiguration konnte nicht gelesen werden",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct McpForm {
    action: String,
    name: String,
    #[serde(default)]
    transport: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    note: String,
    #[serde(default)]
    enabled: Option<bool>,
}

fn gueltiger_mcp_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

fn gueltiger_platzhalter_ausdruck(wert: &str) -> bool {
    let Some(innen) = wert.strip_prefix("${").and_then(|s| s.strip_suffix('}')) else {
        return false;
    };
    if let Some(env_name) = innen.strip_prefix("env:") {
        crate::katalog::ENV_DURCHREICHEN.contains(&env_name)
    } else {
        gueltiger_secret_name(innen)
    }
}

fn gueltige_mcp_url(url: &str) -> bool {
    if url.is_empty()
        || url.len() > MAX_PFAD
        || url.contains('\0')
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    if gueltiger_platzhalter_ausdruck(url) {
        return true;
    }
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // Keine eingebetteten Klartext-Zugangsdaten (user:pass@host) und kein leerer Host.
    !authority.is_empty() && !authority.contains('@') && !authority.starts_with(':')
}

fn gueltiger_header_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "host" | "content-length" | "transfer-encoding" | "content-type"
    ) {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn header_ist_sensibel(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "authorization"
        || lower == "proxy-authorization"
        || lower == "cookie"
        || lower.contains("auth")
        || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("api-key")
        || lower.contains("apikey")
        || lower.ends_with("-key")
        || lower.ends_with("_key")
}

fn header_wert_nutzt_platzhalter(wert: &str) -> bool {
    let trim = wert.trim();
    if gueltiger_platzhalter_ausdruck(trim) {
        return true;
    }
    if let Some((schema, rest)) = trim.split_once(char::is_whitespace)
        && matches!(
            schema.to_ascii_lowercase().as_str(),
            "bearer" | "token" | "basic"
        )
    {
        return gueltiger_platzhalter_ausdruck(rest.trim());
    }
    false
}

fn mcp_bearbeiten_in(env_datei: &Path, form: &McpForm) -> Result<(), (StatusCode, &'static str)> {
    let name = form.name.trim();
    if !gueltiger_mcp_name(name) {
        return Err((
            StatusCode::BAD_REQUEST,
            "MCP-Name ungültig (z. B. mein-mcp)",
        ));
    }
    let mut obj =
        json_objekt_lesen(env_datei).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut arr = obj
        .get("mcp")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    match form.action.as_str() {
        "delete" => {
            arr.retain(|v| v.get("name").and_then(Value::as_str) != Some(name));
        }
        "toggle" => {
            let Some(pos) = arr
                .iter()
                .position(|v| v.get("name").and_then(Value::as_str) == Some(name))
            else {
                return Err((StatusCode::NOT_FOUND, "MCP-Server nicht gefunden"));
            };
            if let Some(m) = arr[pos].as_object_mut() {
                let aktuell = m.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                m.insert(
                    "enabled".to_owned(),
                    Value::Bool(form.enabled.unwrap_or(!aktuell)),
                );
            }
        }
        "upsert" => {
            let transport = match form.transport.trim() {
                "" | "stdio" => "stdio",
                "http" => "http",
                "sse" => "sse",
                _ => {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "Transport ungültig (erlaubt: stdio, http, sse)",
                    ));
                }
            };
            let existing_pos = arr
                .iter()
                .position(|v| v.get("name").and_then(Value::as_str) == Some(name));
            let existing_obj = existing_pos.and_then(|pos| arr[pos].as_object());

            let note = form.note.trim();
            if note.chars().count() > MAX_MCP_NOTE || note.chars().any(char::is_control) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "Hinweis ungültig (max. 200 Zeichen)",
                ));
            }

            if form.env.len() > MAX_MCP_ENV {
                return Err((StatusCode::BAD_REQUEST, "Zu viele Env-Verknüpfungen"));
            }
            let mut env_map = Map::new();
            for (k, v) in &form.env {
                let k_trim = k.trim();
                let v_trim = v.trim();
                if !gueltiger_secret_name(k_trim) {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "Env-Variablenname ungültig (z. B. GITHUB_TOKEN)",
                    ));
                }
                if !gueltiger_platzhalter_ausdruck(v_trim) {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "Env-Werte müssen als Platzhalter ${SCHLUESSEL} auf secrets/mcp.env verweisen",
                    ));
                }
                env_map.insert(k_trim.to_owned(), json!(v_trim));
            }

            if form.headers.len() > MAX_MCP_HEADERS {
                return Err((StatusCode::BAD_REQUEST, "Zu viele HTTP-Header"));
            }
            let mut header_map = Map::new();
            for (k, v) in &form.headers {
                let k_trim = k.trim();
                let v_trim = v.trim();
                if !gueltiger_header_name(k_trim) {
                    return Err((StatusCode::BAD_REQUEST, "HTTP-Header-Name ungültig"));
                }
                if v_trim.is_empty() || v_trim.len() > 256 || v_trim.contains(['\r', '\n', '\0']) {
                    return Err((StatusCode::BAD_REQUEST, "HTTP-Header-Wert ungültig"));
                }
                if header_ist_sensibel(k_trim) && !header_wert_nutzt_platzhalter(v_trim) {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "Sensible HTTP-Header müssen als Platzhalter ${SCHLUESSEL} auf secrets/mcp.env verweisen",
                    ));
                }
                header_map.insert(k_trim.to_owned(), json!(v_trim));
            }

            let mut eintrag = Map::new();
            eintrag.insert("name".to_owned(), json!(name));
            eintrag.insert("transport".to_owned(), json!(transport));
            eintrag.insert(
                "agents".to_owned(),
                existing_obj
                    .and_then(|o| o.get("agents").cloned())
                    .unwrap_or_else(|| json!(["claude", "codex", "kimi", "agy", "native"])),
            );
            eintrag.insert(
                "profile".to_owned(),
                existing_obj
                    .and_then(|o| o.get("profile").cloned())
                    .unwrap_or_else(|| json!(["desktop"])),
            );
            eintrag.insert(
                "enabled".to_owned(),
                json!(form.enabled.unwrap_or_else(|| {
                    existing_obj
                        .and_then(|o| o.get("enabled"))
                        .and_then(Value::as_bool)
                        .unwrap_or(true)
                })),
            );
            if !note.is_empty() {
                eintrag.insert("note".to_owned(), json!(note));
            }
            if transport == "http" || transport == "sse" {
                let url = form.url.trim();
                if !gueltige_mcp_url(url) {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "URL ungültig (http://, https:// oder ${SCHLUESSEL})",
                    ));
                }
                eintrag.insert("url".to_owned(), json!(url));
                if !header_map.is_empty() {
                    eintrag.insert("headers".to_owned(), Value::Object(header_map));
                }
                if !env_map.is_empty() {
                    eintrag.insert("env".to_owned(), Value::Object(env_map));
                }
                if let Some(oauth) = existing_obj.and_then(|o| o.get("oauth")) {
                    eintrag.insert("oauth".to_owned(), oauth.clone());
                }
            } else {
                let cmd = form.command.trim();
                if cmd.is_empty()
                    || cmd.contains('\0')
                    || cmd.contains("${")
                    || cmd.len() > MAX_PFAD
                {
                    return Err((StatusCode::BAD_REQUEST, "Befehl ungültig"));
                }
                if form.args.len() > MAX_MCP_ARGS
                    || form
                        .args
                        .iter()
                        .any(|a| a.contains('\0') || a.contains("${") || a.len() > MAX_PFAD)
                {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "Argumente ungültig (Geheimnis-Platzhalter gehören in env)",
                    ));
                }
                eintrag.insert("command".to_owned(), json!(cmd));
                eintrag.insert("args".to_owned(), json!(form.args));
                if !env_map.is_empty() {
                    eintrag.insert("env".to_owned(), Value::Object(env_map));
                }
                if form.args.iter().any(|a| a.contains("{repo}"))
                    && let Some(repo_path) = existing_obj.and_then(|o| o.get("repo_path"))
                {
                    eintrag.insert("repo_path".to_owned(), repo_path.clone());
                }
            }
            if let Some(pos) = existing_pos {
                arr[pos] = Value::Object(eintrag);
            } else {
                arr.push(Value::Object(eintrag));
            }
        }
        _ => return Err((StatusCode::BAD_REQUEST, "Unbekannte Aktion")),
    }

    obj.insert("mcp".to_owned(), Value::Array(arr));
    json_objekt_schreiben(env_datei, &obj).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
}

/// `POST /api/settings/mcps`: fügt MCP-Server hinzu, schaltet ihn um oder entfernt ihn.
pub(super) async fn mcps_setzen(
    State(zustand): State<AppState>,
    koerper: Result<Json<McpForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/mcps";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig");
    };
    let name_audit = form.name.trim().to_owned();
    let ergebnis = tokio::task::spawn_blocking(move || {
        let konfig = crate::konfig::konfig_verzeichnis().ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Konfigurationsordner unbekannt",
        ))?;
        let env_datei = aktive_env_datei(&konfig);
        mcp_bearbeiten_in(&env_datei, &form)
    })
    .await;
    match ergebnis {
        Ok(Ok(())) => {
            audit_lokal(
                &zustand,
                "mcp_set",
                "ok",
                "mcps",
                Some(("name", &name_audit)),
            );
            Json(json!({ "ok": true, "name": name_audit })).into_response()
        }
        Ok(Err((status, grund))) => {
            audit_lokal(
                &zustand,
                "mcp_set",
                "rejected",
                "mcps",
                Some(("reason", grund)),
            );
            json_fehler(status, grund)
        }
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "MCP-Konfiguration konnte nicht gespeichert werden",
        ),
    }
}

// ---------- Skills-Verwaltung (`SKILL.md`) ----------

fn gueltiger_skill_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
}

fn skill_slug_ableiten(name: &str) -> Option<String> {
    let mut out = String::new();
    let mut letzter_trenner = false;
    for ch in name.trim().chars() {
        let low = ch.to_ascii_lowercase();
        if low.is_ascii_lowercase() || low.is_ascii_digit() {
            out.push(low);
            letzter_trenner = false;
        } else if matches!(low, '-' | '_' | ' ' | '.' | '/') && !out.is_empty() && !letzter_trenner
        {
            out.push(if low == '_' { '_' } else { '-' });
            letzter_trenner = true;
        }
    }
    let clean = out.trim_matches(['-', '_']);
    let gekuerzt: String = clean.chars().take(64).collect();
    let gekuerzt = gekuerzt.trim_end_matches(['-', '_']).to_owned();
    gueltiger_skill_slug(&gekuerzt).then_some(gekuerzt)
}

fn yaml_scalar(wert: &str) -> String {
    let einfach = !wert.is_empty()
        && !wert.starts_with([
            ' ', '-', '?', ':', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%',
            '@', '`',
        ])
        && !wert.ends_with(' ')
        && wert
            .chars()
            .all(|c| !c.is_control() && !matches!(c, ':' | '#' | '"' | '\'' | '\\'));
    if einfach {
        wert.to_owned()
    } else {
        serde_json::to_string(wert).unwrap_or_else(|_| format!("\"{}\"", wert.replace('"', "")))
    }
}

fn skill_markdown_bauen(name: &str, description: &str, body: &str) -> Result<String, &'static str> {
    let name = name.trim();
    let desc = description.trim();
    if name.is_empty()
        || name.chars().count() > MAX_SKILL_NAME
        || name.chars().any(char::is_control)
    {
        return Err("Skill-Name ungültig (1–128 Zeichen, ohne Steuerzeichen)");
    }
    if desc.chars().count() > MAX_SKILL_DESC || desc.chars().any(char::is_control) {
        return Err("Beschreibung ungültig (max. 1024 Zeichen, ohne Steuerzeichen)");
    }
    if body.contains('\0') {
        return Err("Skill-Inhalt enthält ungültige Zeichen");
    }
    let mut out = format!(
        "---\nname: {}\ndescription: {}\n---\n",
        yaml_scalar(name),
        yaml_scalar(desc)
    );
    let body_trim = body.trim_start_matches(['\r', '\n']);
    if !body_trim.is_empty() {
        out.push('\n');
        out.push_str(body_trim);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    if out.len() > crate::skilldatei::DATEI_GRENZE {
        return Err("SKILL.md ist größer als 256 KiB");
    }
    if crate::katalog::skill_kopf(&out).is_none() {
        return Err("SKILL.md-Frontmatter ungültig");
    }
    Ok(out)
}

fn skill_aufteilen(content: &str) -> Option<(String, String, String)> {
    let kopf = crate::katalog::skill_kopf(content)?;
    let mut zeilen = content.lines();
    if zeilen.next()?.trim() != "---" {
        return None;
    }
    let mut body_zeilen = Vec::new();
    let mut nach_kopf = false;
    for zeile in zeilen {
        if !nach_kopf {
            if zeile.trim() == "---" {
                nach_kopf = true;
            }
            continue;
        }
        body_zeilen.push(zeile);
    }
    let body = body_zeilen.join("\n").trim_start_matches('\n').to_owned();
    Some((kopf.name, kopf.beschreibung, body))
}

fn skill_wurzeln(konfig_dir: &Path) -> (PathBuf, Vec<PathBuf>) {
    if let Ok(Some(pfade)) = crate::katalog::KatalogPfade::laden_wenn_eingerichtet() {
        let mut ordner = pfade.skill_ordner();
        let primaer = ordner
            .first()
            .cloned()
            .unwrap_or_else(|| pfade.ai.join("skills"));
        if !ordner.contains(&primaer) {
            ordner.insert(0, primaer.clone());
        }
        return (primaer, ordner);
    }
    let env_dir = crate::env_sync::finde_env_dir(None).unwrap_or_else(|_| konfig_dir.to_path_buf());
    let primaer = env_dir.join("skills");
    let ordner = vec![
        primaer.clone(),
        env_dir.join("skills-extern"),
        env_dir.join("skills-claude"),
    ];
    (primaer, ordner)
}

fn wurzel_quelle_name(wurzel: &Path) -> String {
    wurzel
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("skills")
        .to_owned()
}

fn skills_zusammenfassen(primaer: &Path, wurzeln: &[PathBuf], home: &Path) -> Value {
    let mut eintraege = Vec::new();
    let mut gesehen = BTreeSet::new();
    for wurzel in wurzeln {
        if !wurzel.exists() {
            continue;
        }
        let Ok(fd) = crate::skilldatei::skill_wurzel_oeffnen(wurzel) else {
            continue;
        };
        let quelle = wurzel_quelle_name(wurzel);
        let editierbar = wurzel == primaer;
        for (slug, sub) in crate::skilldatei::unterordner(&fd) {
            if !gueltiger_skill_slug(&slug) {
                continue;
            }
            let Ok(text) = crate::skilldatei::skill_datei_lesen_fd(&sub, "SKILL.md") else {
                continue;
            };
            let Some(kopf) = crate::katalog::skill_kopf(&text) else {
                continue;
            };
            if !gesehen.insert(slug.clone()) {
                continue;
            }
            let datei_pfad = wurzel.join(&slug).join("SKILL.md");
            eintraege.push(json!({
                "slug": slug,
                "name": kopf.name,
                "description": kopf.beschreibung,
                "source": quelle,
                "editable": editierbar,
                "path": mit_tilde(&datei_pfad, home),
                "bytes": text.len(),
            }));
        }
    }
    eintraege.sort_by(|a, b| {
        a["slug"]
            .as_str()
            .unwrap_or("")
            .cmp(b["slug"].as_str().unwrap_or(""))
    });
    let roots_json: Vec<String> = wurzeln.iter().map(|w| mit_tilde(w, home)).collect();
    json!({
        "root": mit_tilde(primaer, home),
        "roots": roots_json,
        "skills": eintraege,
    })
}

fn skill_detail_lesen_in(
    primaer: &Path,
    wurzeln: &[PathBuf],
    slug: &str,
    home: &Path,
) -> Result<Value, (StatusCode, &'static str)> {
    if !gueltiger_skill_slug(slug) {
        return Err((StatusCode::BAD_REQUEST, "Skill-Slug ungültig"));
    }
    for wurzel in wurzeln {
        if !wurzel.exists() {
            continue;
        }
        let Ok(fd) = crate::skilldatei::skill_wurzel_oeffnen(wurzel) else {
            continue;
        };
        let relativ = format!("{slug}/SKILL.md");
        let Ok(text) = crate::skilldatei::skill_datei_lesen_fd(&fd, &relativ) else {
            continue;
        };
        let Some((name, description, body)) = skill_aufteilen(&text) else {
            continue;
        };
        let datei_pfad = wurzel.join(slug).join("SKILL.md");
        return Ok(json!({
            "slug": slug,
            "name": name,
            "description": description,
            "body": body,
            "content": text,
            "source": wurzel_quelle_name(wurzel),
            "editable": wurzel == primaer,
            "path": mit_tilde(&datei_pfad, home),
        }));
    }
    Err((StatusCode::NOT_FOUND, "Skill nicht gefunden"))
}

fn pruefe_schreib_wurzel_sicher(
    wurzel: &Path,
    home: &Path,
) -> Result<(), (StatusCode, &'static str)> {
    let wurzel_str = wurzel.to_string_lossy();
    sicherer_home_pfad(&wurzel_str, home, false).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    if !wurzel.exists() {
        dir_0700(wurzel).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }
    // Prueft, dass keine Pfadkomponente ein Symlink ist.
    crate::skilldatei::skill_wurzel_oeffnen(wurzel).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "Skill-Ordner nicht sicher lesbar (Symlink im Pfad)",
        )
    })?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SkillForm {
    action: String,
    #[serde(default)]
    slug: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    overwrite: bool,
}

enum SkillFehler {
    Status(StatusCode, &'static str),
    Existiert(String),
}

fn skill_bearbeiten_in(
    primaer: &Path,
    home: &Path,
    form: &SkillForm,
) -> Result<Value, SkillFehler> {
    match form.action.as_str() {
        "delete" => {
            let slug = form.slug.trim();
            if !gueltiger_skill_slug(slug) {
                return Err(SkillFehler::Status(
                    StatusCode::BAD_REQUEST,
                    "Skill-Slug ungültig",
                ));
            }
            pruefe_schreib_wurzel_sicher(primaer, home)
                .map_err(|(s, m)| SkillFehler::Status(s, m))?;
            let ordner = primaer.join(slug);
            let meta_dir = fs::symlink_metadata(&ordner)
                .map_err(|_| SkillFehler::Status(StatusCode::NOT_FOUND, "Skill nicht gefunden"))?;
            if meta_dir.file_type().is_symlink() || !meta_dir.is_dir() {
                return Err(SkillFehler::Status(
                    StatusCode::BAD_REQUEST,
                    "Skill-Ordner ist kein reguläres Verzeichnis",
                ));
            }
            let datei = ordner.join("SKILL.md");
            let meta_file = fs::symlink_metadata(&datei)
                .map_err(|_| SkillFehler::Status(StatusCode::NOT_FOUND, "Skill nicht gefunden"))?;
            if meta_file.file_type().is_symlink() || !meta_file.is_file() || meta_file.nlink() > 1 {
                return Err(SkillFehler::Status(
                    StatusCode::BAD_REQUEST,
                    "SKILL.md ist keine reguläre Datei",
                ));
            }
            fs::remove_file(&datei).map_err(|_| {
                SkillFehler::Status(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "SKILL.md konnte nicht gelöscht werden",
                )
            })?;
            // Leeren Skill-Ordner mit aufraeumen; zusaetzliche Nutzerdateien bleiben erhalten.
            let _ = fs::remove_dir(&ordner);
            Ok(json!({ "ok": true, "slug": slug }))
        }
        "upsert" | "import" => {
            let ist_import = form.action == "import";
            let inhalt = if ist_import || !form.content.trim().is_empty() {
                let roh = form
                    .content
                    .as_str()
                    .strip_prefix('\u{feff}')
                    .unwrap_or(form.content.as_str());
                if roh.trim().is_empty() || roh.contains('\0') {
                    return Err(SkillFehler::Status(
                        StatusCode::BAD_REQUEST,
                        "SKILL.md-Inhalt ungültig oder leer",
                    ));
                }
                if roh.len() > crate::skilldatei::DATEI_GRENZE {
                    return Err(SkillFehler::Status(
                        StatusCode::BAD_REQUEST,
                        "SKILL.md ist größer als 256 KiB",
                    ));
                }
                let mut norm = roh.replace("\r\n", "\n").replace('\r', "\n");
                if crate::katalog::skill_kopf(&norm).is_none() {
                    return Err(SkillFehler::Status(
                        StatusCode::BAD_REQUEST,
                        "SKILL.md benötigt gültiges YAML-Frontmatter mit name: (--- ... ---)",
                    ));
                }
                if !norm.ends_with('\n') {
                    norm.push('\n');
                }
                if norm.len() > crate::skilldatei::DATEI_GRENZE {
                    return Err(SkillFehler::Status(
                        StatusCode::BAD_REQUEST,
                        "SKILL.md ist größer als 256 KiB",
                    ));
                }
                norm
            } else {
                let name = if form.name.trim().is_empty() {
                    form.slug.trim()
                } else {
                    form.name.trim()
                };
                skill_markdown_bauen(name, &form.description, &form.body)
                    .map_err(|m| SkillFehler::Status(StatusCode::BAD_REQUEST, m))?
            };

            let kopf = crate::katalog::skill_kopf(&inhalt).ok_or(SkillFehler::Status(
                StatusCode::BAD_REQUEST,
                "SKILL.md-Frontmatter ungültig",
            ))?;
            if kopf.name.trim().is_empty()
                || kopf.name.chars().count() > MAX_SKILL_NAME
                || kopf.name.chars().any(char::is_control)
            {
                return Err(SkillFehler::Status(
                    StatusCode::BAD_REQUEST,
                    "Skill-Name ungültig (1–128 Zeichen, ohne Steuerzeichen)",
                ));
            }
            if kopf.beschreibung.chars().count() > MAX_SKILL_DESC
                || kopf.beschreibung.chars().any(char::is_control)
            {
                return Err(SkillFehler::Status(
                    StatusCode::BAD_REQUEST,
                    "Beschreibung ungültig (max. 1024 Zeichen, ohne Steuerzeichen)",
                ));
            }

            let slug = if !form.slug.trim().is_empty() {
                let s = form.slug.trim().to_owned();
                if !gueltiger_skill_slug(&s) {
                    return Err(SkillFehler::Status(
                        StatusCode::BAD_REQUEST,
                        "Skill-Slug ungültig (nur Kleinbuchstaben, Ziffern, - und _)",
                    ));
                }
                s
            } else {
                skill_slug_ableiten(&kopf.name).ok_or(SkillFehler::Status(
                    StatusCode::BAD_REQUEST,
                    "Aus dem Skill-Namen konnte kein gültiger Slug abgeleitet werden",
                ))?
            };

            pruefe_schreib_wurzel_sicher(primaer, home)
                .map_err(|(s, m)| SkillFehler::Status(s, m))?;

            let ordner = primaer.join(&slug);
            let datei = ordner.join("SKILL.md");
            if let Ok(meta_dir) = fs::symlink_metadata(&ordner)
                && (meta_dir.file_type().is_symlink() || !meta_dir.is_dir())
            {
                return Err(SkillFehler::Status(
                    StatusCode::BAD_REQUEST,
                    "Zielordner ist ein Symlink oder kein Verzeichnis",
                ));
            }
            if let Ok(meta_file) = fs::symlink_metadata(&datei) {
                if meta_file.file_type().is_symlink()
                    || !meta_file.is_file()
                    || meta_file.nlink() > 1
                {
                    return Err(SkillFehler::Status(
                        StatusCode::BAD_REQUEST,
                        "Ziel-SKILL.md ist keine reguläre Datei",
                    ));
                }
                if !form.overwrite {
                    return Err(SkillFehler::Existiert(slug));
                }
            }

            if !ordner.exists() {
                fs::create_dir(&ordner).map_err(|_| {
                    SkillFehler::Status(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Skill-Ordner konnte nicht angelegt werden",
                    )
                })?;
                let _ = fs::set_permissions(&ordner, fs::Permissions::from_mode(0o755));
            }
            atomar_schreiben_modus(&datei, inhalt.as_bytes(), 0o644).map_err(|_| {
                SkillFehler::Status(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "SKILL.md konnte nicht gespeichert werden",
                )
            })?;

            Ok(json!({
                "ok": true,
                "slug": slug,
                "name": kopf.name,
                "description": kopf.beschreibung,
                "path": mit_tilde(&datei, home),
            }))
        }
        _ => Err(SkillFehler::Status(
            StatusCode::BAD_REQUEST,
            "Unbekannte Aktion",
        )),
    }
}

/// `GET /api/settings/skills`: listet alle erkannten Skills (`SKILL.md`) aus den Skill-Ordnern.
pub(super) async fn skills_lesen() -> Response {
    let antwort = tokio::task::spawn_blocking(|| {
        let home = home_pfad()?;
        let konfig = crate::konfig::konfig_verzeichnis().ok_or("Konfigurationsordner unbekannt")?;
        let (primaer, wurzeln) = skill_wurzeln(&konfig);
        Ok::<Value, &'static str>(skills_zusammenfassen(&primaer, &wurzeln, &home))
    })
    .await;
    match antwort {
        Ok(Ok(wert)) => Json(wert).into_response(),
        Ok(Err(grund)) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, grund),
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Skills konnten nicht gelesen werden",
        ),
    }
}

/// `GET /api/settings/skills/{slug}`: liest Inhalt und Metadaten einer einzelnen `SKILL.md`.
pub(super) async fn skill_lesen(AxumPfad(slug): AxumPfad<String>) -> Response {
    let antwort = tokio::task::spawn_blocking(move || {
        let home = home_pfad().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let konfig = crate::konfig::konfig_verzeichnis().ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Konfigurationsordner unbekannt",
        ))?;
        let (primaer, wurzeln) = skill_wurzeln(&konfig);
        skill_detail_lesen_in(&primaer, &wurzeln, &slug, &home)
    })
    .await;
    match antwort {
        Ok(Ok(wert)) => Json(wert).into_response(),
        Ok(Err((status, grund))) => json_fehler(status, grund),
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Skill konnte nicht gelesen werden",
        ),
    }
}

/// `POST /api/settings/skills`: legt Skills an, bearbeitet, importiert oder löscht sie.
pub(super) async fn skills_setzen(
    State(zustand): State<AppState>,
    koerper: Result<Json<SkillForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/skills";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig");
    };
    let aktion_audit = form.action.clone();
    let slug_audit = form.slug.trim().to_owned();
    let ergebnis = tokio::task::spawn_blocking(move || {
        let home =
            home_pfad().map_err(|e| SkillFehler::Status(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let konfig = crate::konfig::konfig_verzeichnis().ok_or(SkillFehler::Status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Konfigurationsordner unbekannt",
        ))?;
        let (primaer, _) = skill_wurzeln(&konfig);
        skill_bearbeiten_in(&primaer, &home, &form)
    })
    .await;
    match ergebnis {
        Ok(Ok(wert)) => {
            let ziel_slug = wert["slug"].as_str().unwrap_or(&slug_audit);
            let op = match aktion_audit.as_str() {
                "import" => "skill_import",
                "delete" => "skill_delete",
                _ => "skill_set",
            };
            audit_lokal(&zustand, op, "ok", "skills", Some(("slug", ziel_slug)));
            Json(wert).into_response()
        }
        Ok(Err(SkillFehler::Existiert(slug))) => {
            audit_lokal(
                &zustand,
                "skill_set",
                "conflict",
                "skills",
                Some(("slug", &slug)),
            );
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "Ein Skill mit diesem Slug existiert bereits.",
                    "code": "exists",
                    "slug": slug,
                })),
            )
                .into_response()
        }
        Ok(Err(SkillFehler::Status(status, grund))) => {
            audit_lokal(
                &zustand,
                "skill_set",
                "rejected",
                "skills",
                Some(("reason", grund)),
            );
            json_fehler(status, grund)
        }
        Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Skill konnte nicht gespeichert werden",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geheimnisse_geben_keinen_klartext_zurueck_und_wahren_kommentare() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pfad = tmp.path().join("secrets/keys.env");
        fs::create_dir_all(pfad.parent().expect("parent")).expect("mkdir");
        fs::write(&pfad, "# Kommentar\nEXISTING_KEY=alter-wert\n").expect("write");

        secret_in_datei_setzen(&pfad, "TRIPO_API_KEY", "geheim-12345").expect("set");
        let liste = geheimnis_liste_bauen(&pfad, STANDARD_KEYS);
        let json_str = serde_json::to_string(&liste).expect("json");
        assert!(!json_str.contains("geheim-12345"));
        assert!(!json_str.contains("alter-wert"));
        assert!(json_str.contains("TRIPO_API_KEY"));

        let inhalt = fs::read_to_string(&pfad).expect("read");
        assert!(inhalt.contains("# Kommentar"));
        assert!(inhalt.contains("TRIPO_API_KEY=geheim-12345"));
        let mode = fs::metadata(&pfad).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        secret_aus_datei_entfernen(&pfad, "TRIPO_API_KEY").expect("del");
        let inhalt2 = fs::read_to_string(&pfad).expect("read2");
        assert!(inhalt2.contains("# Kommentar"));
        assert!(!inhalt2.contains("TRIPO_API_KEY"));
    }

    #[test]
    fn wissen_init_und_sources_setzen_weisen_traversal_ab() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path();
        let konfig = home.join(".config/kalnor");
        fs::create_dir_all(&konfig).expect("konfig");

        let err = wissen_init_in(&konfig, home, "~/../draussen");
        assert!(err.is_err());

        let (pfad, erstellt) =
            wissen_init_in(&konfig, home, "~/Dokumente/mein-wissen").expect("init");
        assert_eq!(pfad, "~/Dokumente/mein-wissen");
        assert!(erstellt.contains(&"INDEX.md".to_owned()));
        assert!(home.join("Dokumente/mein-wissen/public").is_dir());

        let ws =
            workspace_zusammenfassen(&konfig, &home.join(".local/state/kalnor"), home).expect("ws");
        assert_eq!(ws["sources"]["configured"], json!(true));
        assert_eq!(
            ws["sources"]["knowledge_root"],
            json!("~/Dokumente/mein-wissen")
        );
    }

    #[test]
    fn mcp_upsert_toggle_und_delete_roundtrip() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let env_datei = tmp.path().join("environment.json");
        let secrets_dir = tmp.path().join("secrets");

        mcp_bearbeiten_in(
            &env_datei,
            &McpForm {
                action: "upsert".to_owned(),
                name: "sample-stdio".to_owned(),
                transport: "stdio".to_owned(),
                command: "npx".to_owned(),
                args: vec!["-y".to_owned(), "sample-mcp".to_owned()],
                url: String::new(),
                env: BTreeMap::from([("SAMPLE_TOKEN".to_owned(), "${SAMPLE_TOKEN}".to_owned())]),
                headers: BTreeMap::new(),
                note: "Sample server".to_owned(),
                enabled: Some(true),
            },
        )
        .expect("upsert");

        let sum = mcps_zusammenfassen(&env_datei, &secrets_dir, tmp.path()).expect("sum");
        assert_eq!(sum["servers"].as_array().map(Vec::len), Some(1));
        assert_eq!(sum["servers"][0]["enabled"], json!(true));
        assert_eq!(
            sum["servers"][0]["secret_keys"][0]["name"],
            json!("SAMPLE_TOKEN")
        );
        assert_eq!(sum["servers"][0]["secret_keys"][0]["set"], json!(false));

        secret_in_datei_setzen(&secrets_dir.join("mcp.env"), "SAMPLE_TOKEN", "val-1")
            .expect("secret set");
        let sum_set = mcps_zusammenfassen(&env_datei, &secrets_dir, tmp.path()).expect("sum_set");
        assert_eq!(sum_set["servers"][0]["secret_keys"][0]["set"], json!(true));

        mcp_bearbeiten_in(
            &env_datei,
            &McpForm {
                action: "toggle".to_owned(),
                name: "sample-stdio".to_owned(),
                transport: String::new(),
                command: String::new(),
                args: vec![],
                url: String::new(),
                env: BTreeMap::new(),
                headers: BTreeMap::new(),
                note: String::new(),
                enabled: None,
            },
        )
        .expect("toggle");
        let sum2 = mcps_zusammenfassen(&env_datei, &secrets_dir, tmp.path()).expect("sum2");
        assert_eq!(sum2["servers"][0]["enabled"], json!(false));

        mcp_bearbeiten_in(
            &env_datei,
            &McpForm {
                action: "delete".to_owned(),
                name: "sample-stdio".to_owned(),
                transport: String::new(),
                command: String::new(),
                args: vec![],
                url: String::new(),
                env: BTreeMap::new(),
                headers: BTreeMap::new(),
                note: String::new(),
                enabled: None,
            },
        )
        .expect("delete");
        let sum3 = mcps_zusammenfassen(&env_datei, &secrets_dir, tmp.path()).expect("sum3");
        assert_eq!(sum3["servers"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn mcp_http_und_sse_transport_sowie_platzhalter_schutz() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let env_datei = tmp.path().join("environment.json");
        let secrets_dir = tmp.path().join("secrets");

        // HTTP und SSE mit Platzhalter-Auth sind erlaubt.
        for (name, transport, url, token) in [
            (
                "api-http",
                "http",
                "https://mcp.example.com/mcp",
                "HTTP_TOK",
            ),
            ("api-sse", "sse", "https://mcp.example.com/sse", "SSE_TOK"),
        ] {
            mcp_bearbeiten_in(
                &env_datei,
                &McpForm {
                    action: "upsert".to_owned(),
                    name: name.to_owned(),
                    transport: transport.to_owned(),
                    command: String::new(),
                    args: vec![],
                    url: url.to_owned(),
                    env: BTreeMap::new(),
                    headers: BTreeMap::from([(
                        "Authorization".to_owned(),
                        format!("Bearer ${{{token}}}"),
                    )]),
                    note: String::new(),
                    enabled: Some(true),
                },
            )
            .expect("upsert http/sse");
        }
        let sum = mcps_zusammenfassen(&env_datei, &secrets_dir, tmp.path()).expect("sum");
        assert_eq!(sum["servers"].as_array().map(Vec::len), Some(2));
        assert_eq!(sum["servers"][0]["transport"], json!("http"));
        assert_eq!(sum["servers"][1]["transport"], json!("sse"));

        // Klartext-Secret in env oder Authorization-Header wird abgelehnt.
        let err_env = mcp_bearbeiten_in(
            &env_datei,
            &McpForm {
                action: "upsert".to_owned(),
                name: "bad-env".to_owned(),
                transport: "stdio".to_owned(),
                command: "npx".to_owned(),
                args: vec![],
                url: String::new(),
                env: BTreeMap::from([("API_KEY".to_owned(), "klartext-123".to_owned())]),
                headers: BTreeMap::new(),
                note: String::new(),
                enabled: Some(true),
            },
        );
        assert!(err_env.is_err());

        let err_hdr = mcp_bearbeiten_in(
            &env_datei,
            &McpForm {
                action: "upsert".to_owned(),
                name: "bad-hdr".to_owned(),
                transport: "http".to_owned(),
                command: String::new(),
                args: vec![],
                url: "https://mcp.example.com/mcp".to_owned(),
                env: BTreeMap::new(),
                headers: BTreeMap::from([(
                    "Authorization".to_owned(),
                    "Bearer klartext-token".to_owned(),
                )]),
                note: String::new(),
                enabled: Some(true),
            },
        );
        assert!(err_hdr.is_err());

        // Ungueltiger Transport und ungueltige URL werden abgelehnt.
        let err_tr = mcp_bearbeiten_in(
            &env_datei,
            &McpForm {
                action: "upsert".to_owned(),
                name: "bad-tr".to_owned(),
                transport: "ftp".to_owned(),
                command: String::new(),
                args: vec![],
                url: "https://mcp.example.com/mcp".to_owned(),
                env: BTreeMap::new(),
                headers: BTreeMap::new(),
                note: String::new(),
                enabled: Some(true),
            },
        );
        assert!(err_tr.is_err());

        let err_url = mcp_bearbeiten_in(
            &env_datei,
            &McpForm {
                action: "upsert".to_owned(),
                name: "bad-url".to_owned(),
                transport: "sse".to_owned(),
                command: String::new(),
                args: vec![],
                url: "javascript:alert(1)".to_owned(),
                env: BTreeMap::new(),
                headers: BTreeMap::new(),
                note: String::new(),
                enabled: Some(true),
            },
        );
        assert!(err_url.is_err());
    }

    #[test]
    fn mcp_vorlagen_sind_neutral_und_valide() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let env_datei = tmp.path().join("environment.json");
        let vorlagen = neutrale_mcp_vorlagen();
        let text = vorlagen.to_string().to_ascii_lowercase();
        for verboten in [
            "gitea",
            "home-assistant",
            "ha_mcp",
            "proxmox",
            "synology",
            "192.168.",
        ] {
            assert!(
                !text.contains(verboten),
                "Verbotener Name in Vorlagen: {verboten}"
            );
        }
        let arr = vorlagen.as_array().expect("templates array");
        assert!(arr.len() >= 5);
        assert!(arr.iter().any(|t| t["transport"] == "http"));
        assert!(arr.iter().any(|t| t["transport"] == "sse"));
        assert!(arr.iter().any(|t| t["transport"] == "stdio"));
        for t in arr {
            let args: Vec<String> = t["args"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            mcp_bearbeiten_in(
                &env_datei,
                &McpForm {
                    action: "upsert".to_owned(),
                    name: t["name"].as_str().expect("name").to_owned(),
                    transport: t["transport"].as_str().expect("transport").to_owned(),
                    command: t["command"].as_str().unwrap_or("").to_owned(),
                    args,
                    url: t["url"].as_str().unwrap_or("").to_owned(),
                    env: json_string_map(t.get("env")),
                    headers: json_string_map(t.get("headers")),
                    note: t["note"].as_str().unwrap_or("").to_owned(),
                    enabled: Some(true),
                },
            )
            .expect("jede Vorlage muss valide speicherbar sein");
        }
    }

    #[test]
    fn skills_anlegen_bearbeiten_importieren_und_loeschen() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path();
        let primaer = home.join(".config/kalnor/skills");
        let extern_dir = home.join(".config/kalnor/skills-extern");
        fs::create_dir_all(extern_dir.join("ext-skill")).expect("ext");
        fs::write(
            extern_dir.join("ext-skill/SKILL.md"),
            "---\nname: ext-skill\ndescription: Extern\n---\n\nText\n",
        )
        .expect("write ext");

        // Neu anlegen (strukturiert).
        let neu = skill_bearbeiten_in(
            &primaer,
            home,
            &SkillForm {
                action: "upsert".to_owned(),
                slug: "code-review".to_owned(),
                name: "Code Review".to_owned(),
                description: "Prueft Diffs systematisch".to_owned(),
                body: "# Ablauf\n\n1. Lesen\n".to_owned(),
                content: String::new(),
                overwrite: false,
            },
        );
        assert!(neu.is_ok());

        // Doppeltes Anlegen ohne overwrite -> Existiert (409).
        let doppelt = skill_bearbeiten_in(
            &primaer,
            home,
            &SkillForm {
                action: "upsert".to_owned(),
                slug: "code-review".to_owned(),
                name: "Code Review".to_owned(),
                description: "Neu".to_owned(),
                body: "Body".to_owned(),
                content: String::new(),
                overwrite: false,
            },
        );
        assert!(matches!(doppelt, Err(SkillFehler::Existiert(ref s)) if s == "code-review"));

        // Bearbeiten mit overwrite: true.
        let edit = skill_bearbeiten_in(
            &primaer,
            home,
            &SkillForm {
                action: "upsert".to_owned(),
                slug: "code-review".to_owned(),
                name: "Code Review".to_owned(),
                description: "Aktualisiert: v2".to_owned(),
                body: "# Neu\n".to_owned(),
                content: String::new(),
                overwrite: true,
            },
        );
        assert!(edit.is_ok());

        // Import aus rohem SKILL.md (Slug automatisch aus name abgeleitet).
        let imp = skill_bearbeiten_in(
            &primaer,
            home,
            &SkillForm {
                action: "import".to_owned(),
                slug: String::new(),
                name: String::new(),
                description: String::new(),
                body: String::new(),
                content:
                    "---\nname: Release Check\ndescription: Prueft Releases\n---\n\n## Schritte\n"
                        .to_owned(),
                overwrite: false,
            },
        );
        let imp_val = imp.ok().expect("import ok");
        assert_eq!(imp_val["slug"], json!("release-check"));

        // Ungueltiger Import ohne Frontmatter wird abgelehnt.
        let bad_imp = skill_bearbeiten_in(
            &primaer,
            home,
            &SkillForm {
                action: "import".to_owned(),
                slug: String::new(),
                name: String::new(),
                description: String::new(),
                body: String::new(),
                content: "# Kein Frontmatter\n".to_owned(),
                overwrite: false,
            },
        );
        assert!(matches!(
            bad_imp,
            Err(SkillFehler::Status(StatusCode::BAD_REQUEST, _))
        ));

        // Liste zeigt editierbare + externe Skills.
        let wurzeln = vec![primaer.clone(), extern_dir];
        let liste = skills_zusammenfassen(&primaer, &wurzeln, home);
        let arr = liste["skills"].as_array().expect("skills array");
        assert_eq!(arr.len(), 3);
        let detail =
            skill_detail_lesen_in(&primaer, &wurzeln, "code-review", home).expect("detail");
        assert_eq!(detail["description"], json!("Aktualisiert: v2"));
        assert_eq!(detail["editable"], json!(true));
        let ext_detail =
            skill_detail_lesen_in(&primaer, &wurzeln, "ext-skill", home).expect("ext detail");
        assert_eq!(ext_detail["editable"], json!(false));

        // Traversal-Slug wird abgelehnt.
        assert!(skill_detail_lesen_in(&primaer, &wurzeln, "../etc", home).is_err());

        // Loeschen entfernt Datei und leeren Ordner.
        let del = skill_bearbeiten_in(
            &primaer,
            home,
            &SkillForm {
                action: "delete".to_owned(),
                slug: "release-check".to_owned(),
                name: String::new(),
                description: String::new(),
                body: String::new(),
                content: String::new(),
                overwrite: false,
            },
        );
        assert!(del.is_ok());
        assert!(!primaer.join("release-check").exists());
    }

    #[test]
    fn standard_schluessel_sind_neutral_und_ohne_homelab_spezifika() {
        for verboten in [
            "GITEA_TOKEN",
            "HA_MCP_URL",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
        ] {
            assert!(!STANDARD_KEYS.contains(&verboten), "{verboten} in KEYS");
            assert!(!STANDARD_MCPS.contains(&verboten), "{verboten} in MCPS");
        }
        for erwartet in [
            "DEEPSEEK_API_KEY",
            "KIMI_API_KEY",
            "ANTHROPIC_API_KEY",
            "OPENROUTER_API_KEY",
        ] {
            assert!(STANDARD_KEYS.contains(&erwartet), "{erwartet} fehlt");
        }
        assert_eq!(STANDARD_MCPS, &["GITHUB_TOKEN"]);
    }

    #[test]
    fn mcp_url_header_sicherheit_und_metadaten_erhalt() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let env_datei = tmp.path().join("environment.json");

        // Leerer Host oder eingebettete Zugangsdaten in URL werden abgelehnt.
        for bad_url in [
            "https://",
            "http://:8080/mcp",
            "https://user:pass@mcp.example.com/mcp",
        ] {
            assert!(
                !gueltige_mcp_url(bad_url),
                "URL muss abgelehnt werden: {bad_url}"
            );
        }
        assert!(gueltige_mcp_url("https://mcp.example.com/sse"));
        assert!(gueltige_mcp_url("${MY_MCP_URL}"));

        // Sensible Header wie Proxy-Authorization, Cookie, X-Auth lehnen Klartext ab;
        // kleingeschriebene Schemas mit Platzhalter werden akzeptiert.
        for hdr in ["Proxy-Authorization", "Cookie", "X-Auth", "X-Service-Key"] {
            assert!(header_ist_sensibel(hdr), "Header muss sensibel sein: {hdr}");
        }
        assert!(header_wert_nutzt_platzhalter("token ${MY_TOK}"));
        assert!(header_wert_nutzt_platzhalter("basic ${MY_BASIC}"));
        assert!(!header_wert_nutzt_platzhalter("token klartext"));

        // Bestehendes oauth (http) und repo_path (stdio mit {repo}) bleiben beim Editieren erhalten.
        fs::write(
            &env_datei,
            serde_json::to_string_pretty(&json!({
                "mcp": [
                    {
                        "name": "oauth-srv",
                        "transport": "http",
                        "url": "https://mcp.example.com/mcp",
                        "agents": ["claude", "native"],
                        "profile": ["desktop"],
                        "oauth": { "claude": { "client_id": "cid-1" } }
                    },
                    {
                        "name": "repo-srv",
                        "transport": "stdio",
                        "command": "python3",
                        "args": ["{repo}/server.py"],
                        "repo_path": "owner/tool",
                        "agents": ["native"],
                        "profile": ["desktop"]
                    }
                ]
            }))
            .expect("json"),
        )
        .expect("write");

        mcp_bearbeiten_in(
            &env_datei,
            &McpForm {
                action: "upsert".to_owned(),
                name: "oauth-srv".to_owned(),
                transport: "http".to_owned(),
                command: String::new(),
                args: vec![],
                url: "https://mcp.example.com/v2".to_owned(),
                env: BTreeMap::new(),
                headers: BTreeMap::from([("Authorization".to_owned(), "token ${TOK}".to_owned())]),
                note: "Updated".to_owned(),
                enabled: Some(true),
            },
        )
        .expect("edit oauth-srv");

        mcp_bearbeiten_in(
            &env_datei,
            &McpForm {
                action: "upsert".to_owned(),
                name: "repo-srv".to_owned(),
                transport: "stdio".to_owned(),
                command: "python3".to_owned(),
                args: vec!["{repo}/server.py".to_owned()],
                url: String::new(),
                env: BTreeMap::new(),
                headers: BTreeMap::new(),
                note: "Keep repo".to_owned(),
                enabled: Some(true),
            },
        )
        .expect("edit repo-srv");

        let obj = json_objekt_lesen(&env_datei).expect("read");
        let arr = obj["mcp"].as_array().expect("arr");
        assert_eq!(arr[0]["oauth"]["claude"]["client_id"], json!("cid-1"));
        assert_eq!(arr[1]["repo_path"], json!("owner/tool"));
    }

    #[test]
    fn skills_import_behandelt_bom_und_lehnt_steuerzeichen_ab() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path();
        let primaer = home.join(".config/kalnor/skills");

        // UTF-8 BOM wird sauber entfernt.
        let bom_ok = skill_bearbeiten_in(
            &primaer,
            home,
            &SkillForm {
                action: "import".to_owned(),
                slug: String::new(),
                name: String::new(),
                description: String::new(),
                body: String::new(),
                content: "\u{feff}---\r\nname: Bom Skill\r\ndescription: Windows UTF-8\r\n---\r\n\r\n# Inhalt\r\n"
                    .to_owned(),
                overwrite: false,
            },
        );
        assert!(
            bom_ok.is_ok(),
            "BOM-Import muss gelingen: {:?}",
            bom_ok.err().map(|_| "err")
        );

        // Steuerzeichen im Frontmatter-Namen werden auch beim Roh-Import abgelehnt.
        let ctrl_err = skill_bearbeiten_in(
            &primaer,
            home,
            &SkillForm {
                action: "import".to_owned(),
                slug: "ctrl-bad".to_owned(),
                name: String::new(),
                description: String::new(),
                body: String::new(),
                content: "---\nname: \"Bad\\u0007Name\"\ndescription: ok\n---\n\nText\n".to_owned(),
                overwrite: false,
            },
        );
        assert!(matches!(
            ctrl_err,
            Err(SkillFehler::Status(StatusCode::BAD_REQUEST, _))
        ));
    }

    #[test]
    fn env_secret_roundtrip_preserves_special_characters() {
        let t = tempfile::tempdir().unwrap();
        let pfad = t.path().join("keys.env");
        let values = [
            ("SIMPLE_KEY", "sk-123456"),
            ("QUOTED_KEY", "val with \"quotes\" and \\slash\\"),
            ("TRAIL_KEY", "end\\"),
            ("HASH_KEY", "abc#def $HOME 'single'"),
        ];
        for (k, v) in values {
            secret_in_datei_setzen(&pfad, k, v).unwrap();
        }
        let parsed = crate::konfig::lese_env_datei(&pfad);
        for (k, v) in values {
            assert_eq!(parsed.get(k).map(String::as_str), Some(v), "key {k}");
        }
        let keys = parse_env_keys(&pfad);
        assert_eq!(keys.len(), values.len());
    }
}
