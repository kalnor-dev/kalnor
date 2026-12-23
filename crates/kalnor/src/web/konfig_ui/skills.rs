//! Skill slug derivation, markdown parsing/building, root scanning, and HTTP handlers.

use super::*;

pub(super) fn gueltiger_skill_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
}

pub(super) fn skill_slug_ableiten(name: &str) -> Option<String> {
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

pub(super) fn yaml_scalar(wert: &str) -> String {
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

pub(super) fn skill_markdown_bauen(
    name: &str,
    description: &str,
    body: &str,
) -> Result<String, &'static str> {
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

pub(super) fn skill_aufteilen(content: &str) -> Option<(String, String, String)> {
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

pub(super) fn skill_wurzeln(konfig_dir: &Path) -> (PathBuf, Vec<PathBuf>) {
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

pub(super) fn wurzel_quelle_name(wurzel: &Path) -> String {
    wurzel
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("skills")
        .to_owned()
}

pub(super) fn skills_zusammenfassen(primaer: &Path, wurzeln: &[PathBuf], home: &Path) -> Value {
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

pub(super) fn skill_detail_lesen_in(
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

pub(super) fn pruefe_schreib_wurzel_sicher(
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
pub(in crate::web) struct SkillForm {
    pub(super) action: String,
    #[serde(default)]
    pub(super) slug: String,
    #[serde(default)]
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: String,
    #[serde(default)]
    pub(super) body: String,
    #[serde(default)]
    pub(super) content: String,
    #[serde(default)]
    pub(super) overwrite: bool,
}

pub(super) enum SkillFehler {
    Status(StatusCode, &'static str),
    Existiert(String),
}

pub(super) fn skill_bearbeiten_in(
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
pub(in crate::web) async fn skills_lesen() -> Response {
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
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Could not read skills"),
    }
}

/// `GET /api/settings/skills/{slug}`: liest Inhalt und Metadaten einer einzelnen `SKILL.md`.
pub(in crate::web) async fn skill_lesen(AxumPfad(slug): AxumPfad<String>) -> Response {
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
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Could not read skill"),
    }
}

/// `POST /api/settings/skills`: legt Skills an, bearbeitet, importiert oder löscht sie.
pub(in crate::web) async fn skills_setzen(
    State(zustand): State<AppState>,
    koerper: Result<Json<SkillForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/skills";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Formular ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input");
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
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Could not save skill"),
    }
}
