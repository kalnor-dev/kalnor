//! MCP templates, summaries, validation, and HTTP handlers.

use super::*;

pub(super) fn aktive_env_datei(konfig_dir: &Path) -> PathBuf {
    crate::env_sync::finde_env_dir(None)
        .unwrap_or_else(|_| konfig_dir.to_path_buf())
        .join("environment.json")
}

/// Fertige, neutrale MCP-Vorlagen fuer Stdio-, HTTP- und SSE-Server (ohne private/Homelab-Namen).
pub(in crate::web) fn neutrale_mcp_vorlagen() -> Value {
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

pub(super) fn sammle_secret_platzhalter(wert: &Value, ziel: &mut BTreeSet<String>) {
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

pub(super) fn json_string_map(wert: Option<&Value>) -> BTreeMap<String, String> {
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

pub(super) fn mcps_zusammenfassen(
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
pub(in crate::web) async fn mcps_lesen() -> Response {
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
            "Could not read MCP configuration",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct McpForm {
    pub(super) action: String,
    pub(super) name: String,
    #[serde(default)]
    pub(super) transport: String,
    #[serde(default)]
    pub(super) command: String,
    #[serde(default)]
    pub(super) args: Vec<String>,
    #[serde(default)]
    pub(super) url: String,
    #[serde(default)]
    pub(super) env: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) headers: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) note: String,
    #[serde(default)]
    pub(super) enabled: Option<bool>,
}

pub(super) fn gueltiger_mcp_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

pub(super) fn gueltiger_platzhalter_ausdruck(wert: &str) -> bool {
    let Some(innen) = wert.strip_prefix("${").and_then(|s| s.strip_suffix('}')) else {
        return false;
    };
    if let Some(env_name) = innen.strip_prefix("env:") {
        crate::katalog::ENV_DURCHREICHEN.contains(&env_name)
    } else {
        gueltiger_secret_name(innen)
    }
}

pub(super) fn gueltige_mcp_url(url: &str) -> bool {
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

pub(super) fn gueltiger_header_name(name: &str) -> bool {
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

pub(super) fn header_ist_sensibel(name: &str) -> bool {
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

pub(super) fn header_wert_nutzt_platzhalter(wert: &str) -> bool {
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

pub(super) fn mcp_bearbeiten_in(
    env_datei: &Path,
    form: &McpForm,
) -> Result<(), (StatusCode, &'static str)> {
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
pub(in crate::web) async fn mcps_setzen(
    State(zustand): State<AppState>,
    koerper: Result<Json<McpForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/mcps";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input");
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
            "Could not save MCP configuration",
        ),
    }
}

// ---------- Skills-Verwaltung (`SKILL.md`) ----------
