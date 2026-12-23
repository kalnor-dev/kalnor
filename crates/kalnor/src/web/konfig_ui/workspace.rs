//! Workspace path summaries, sources.json updates, and knowledge-repo initialization.

use super::*;

pub(super) fn scope_wurzel(pfad_str: &str, scope: &str, home: &Path) -> String {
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

pub(super) fn workspace_zusammenfassen(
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
pub(in crate::web) async fn workspace_lesen() -> Response {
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
            "Could not read workspace status",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct ScopesForm {
    public: bool,
    work: bool,
    private: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct UsageSyncForm {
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
pub(in crate::web) struct SourcesForm {
    #[serde(default)]
    knowledge_root: String,
    scopes: ScopesForm,
    #[serde(default)]
    env_dir: String,
    usage_sync: UsageSyncForm,
}

pub(super) fn sources_speichern_in(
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
pub(in crate::web) async fn sources_setzen(
    State(zustand): State<AppState>,
    koerper: Result<Json<SourcesForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/sources";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input");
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
            "Could not save sources.json",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct InitWissenForm {
    path: String,
}

pub(super) fn wissen_init_in(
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
pub(in crate::web) async fn wissen_init(
    State(zustand): State<AppState>,
    koerper: Result<Json<InitWissenForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/knowledge/init";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input");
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
            "Could not initialize knowledge folder",
        ),
    }
}
