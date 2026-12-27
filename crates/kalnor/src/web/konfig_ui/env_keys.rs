//! Secret key listing, setting, and deletion helpers (values are never returned).

use super::*;

pub(super) fn gueltiger_secret_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 2
        && bytes.len() <= 64
        && bytes[0].is_ascii_uppercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

pub(super) fn parse_env_keys(pfad: &Path) -> BTreeSet<String> {
    crate::konfig::lese_env_datei(pfad)
        .into_iter()
        .filter(|(k, v)| gueltiger_secret_name(k) && !v.is_empty())
        .map(|(k, _)| k)
        .collect()
}

pub(super) fn secret_in_datei_setzen(
    pfad: &Path,
    name: &str,
    value: &str,
) -> Result<(), &'static str> {
    let parent = pfad.parent().ok_or("Invalid secret path")?;
    dir_0700(parent)?;
    let bestehend = if pfad.exists() {
        fs::read_to_string(pfad).map_err(|_| "Secret file not readable")?
    } else {
        String::new()
    };
    let out = kalnor_security::env_codec::upsert_env_text(&bestehend, name, value);
    atomar_schreiben_modus(pfad, out.as_bytes(), 0o600)
        .map_err(|_| "Secret file could not be written")?;
    kalnor_security::registriere_geheimnis(name, value);
    Ok(())
}

/// Loads all configured secrets (`>= 6` chars) from `<konfig_dir>/secrets/{keys,mcp}.env`
/// into [`kalnor_security::registriere_geheimnis`] for cross-process display redaction.
pub(in crate::web) fn registriere_geheimnisse_aus_verzeichnis(konfig_dir: &Path) {
    let secrets_dir = konfig_dir.join("secrets");
    for datei in ["keys.env", "mcp.env"] {
        for (name, wert) in crate::konfig::lese_env_datei(&secrets_dir.join(datei)) {
            if gueltiger_secret_name(&name) && wert.chars().count() >= kalnor_security::AKTIV_MIN {
                kalnor_security::registriere_geheimnis(&name, &wert);
            }
        }
    }
}

/// Loads configured secrets from `KALNOR_CONFIG/secrets/{keys,mcp}.env` (or `~/.config/kalnor/secrets`)
/// into the process-global redaction registry.
pub(in crate::web) fn registriere_konfigurierte_geheimnisse() {
    if let Some(konfig_dir) = crate::konfig::konfig_verzeichnis_fuer_geheimnisse() {
        registriere_geheimnisse_aus_verzeichnis(&konfig_dir);
    }
}

pub(super) fn secret_aus_datei_entfernen(pfad: &Path, name: &str) -> Result<(), &'static str> {
    if !pfad.exists() {
        return Ok(());
    }
    let bestehend = fs::read_to_string(pfad).map_err(|_| "Secret file not readable")?;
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
        .map_err(|_| "Secret file could not be written")
}

pub(super) fn geheimnis_liste_bauen(pfad: &Path, standard: &[&str]) -> Vec<Value> {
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
pub(in crate::web) async fn geheimnisse_lesen() -> Response {
    let antwort = tokio::task::spawn_blocking(|| {
        let dir = crate::konfig::konfig_verzeichnis_fuer_geheimnisse()
            .ok_or("Secrets directory unknown")?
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
            "Could not read secret status",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct SecretSetForm {
    file: String,
    name: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct SecretDelForm {
    file: String,
    name: String,
}

pub(super) fn secret_dateiname(file: &str) -> Result<&'static str, &'static str> {
    match file {
        "keys" => Ok("keys.env"),
        "mcp" => Ok("mcp.env"),
        _ => Err("Invalid secret file (allowed: keys or mcp)"),
    }
}

/// `POST /api/settings/secrets`: setzt einen Schlüssel (atomar `0600`, ohne Rückgabe des Werts).
pub(in crate::web) async fn geheimnisse_setzen(
    State(zustand): State<AppState>,
    koerper: Result<Json<SecretSetForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/secrets";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid form", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input");
    };
    let name = form.name.trim().to_owned();
    let file_key = form.file.trim().to_owned();
    let value = form.value;
    if !gueltiger_secret_name(&name) {
        return json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid key name (e.g. MY_API_KEY)",
        );
    }
    if value.is_empty()
        || value.len() > MAX_SECRET_BYTES
        || value.contains('\n')
        || value.contains('\r')
        || value.contains('\0')
    {
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid key value");
    }
    let Ok(dateiname) = secret_dateiname(&file_key) else {
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid secret file");
    };

    let name_audit = name.clone();
    let ergebnis = tokio::task::spawn_blocking(move || {
        let dir = crate::konfig::konfig_verzeichnis_fuer_geheimnisse()
            .ok_or((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Secrets directory unknown",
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
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Could not save key"),
    }
}

/// `POST /api/settings/secrets/delete`: entfernt einen Schlüssel aus `keys.env` oder `mcp.env`.
pub(in crate::web) async fn geheimnisse_loeschen(
    State(zustand): State<AppState>,
    koerper: Result<Json<SecretDelForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/secrets/delete";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid form", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input");
    };
    let name = form.name.trim().to_owned();
    let file_key = form.file.trim().to_owned();
    if !gueltiger_secret_name(&name) {
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid key name");
    }
    let Ok(dateiname) = secret_dateiname(&file_key) else {
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid secret file");
    };
    let name_audit = name.clone();
    let ergebnis = tokio::task::spawn_blocking(move || {
        let dir = crate::konfig::konfig_verzeichnis_fuer_geheimnisse()
            .ok_or((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Secrets directory unknown",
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
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Could not delete key"),
    }
}
