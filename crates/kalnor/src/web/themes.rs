//! Authenticated theme package management. Imports are bounded JSON data only.
//! Colors and paths cross one canonical validator before storage, export or CSS.

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, extract::rejection::JsonRejection};
use serde::Deserialize;
use serde_json::json;

use super::{AppState, audit_lokal, json_fehler};
use crate::theme_pack::{self, ThemeError, ThemeMode, ThemePack};

/// Fixed mapping; imported packages cannot introduce selectors, CSS names or URLs.
const CSS_ROLES: &[(&str, &str)] = &[
    ("background", "bg"),
    ("surface", "flaeche"),
    ("surface_alt", "flaeche_2"),
    ("hover", "hover"),
    ("border", "rand"),
    ("border_strong", "rand_bedienelement"),
    ("text", "text"),
    ("text_muted", "text_2"),
    ("text_subtle", "text_3"),
    ("accent", "akzent"),
    ("accent_hover", "akzent-hover"),
    ("accent_text", "akzent-auf"),
    ("selection", "wahl-bg"),
    ("selection_text", "wahl-text"),
    ("selection_border", "wahl-rand"),
    ("info", "signal"),
    ("info_surface", "signal_flaeche_leicht"),
    ("info_text", "signal_flaeche_text"),
    ("success", "ok"),
    ("error", "fehler"),
    ("error_surface", "fehler_flaeche"),
    ("warning", "warnung_vollzugriff"),
    ("warning_surface", "warnung_flaeche"),
    ("diff_add", "diff_plus"),
    ("diff_add_surface", "diff_plus_flaeche"),
    ("diff_remove", "diff_minus"),
    ("diff_remove_surface", "diff_minus_flaeche"),
];

fn error_response(error: ThemeError) -> Response {
    let (status, message) = match error {
        ThemeError::Conflict => (
            StatusCode::CONFLICT,
            "Paketstand geändert oder ID bereits vorhanden. Auswahl neu laden.",
        ),
        ThemeError::InUse => (
            StatusCode::CONFLICT,
            "Aktives Theme oder Standardpaar kann nicht entfernt werden",
        ),
        ThemeError::NotFound => (StatusCode::NOT_FOUND, "Theme nicht gefunden"),
        ThemeError::Io(_)
        | ThemeError::PublicationSync(_)
        | ThemeError::Registry
        | ThemeError::InvalidFile => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Theme-Ablage konnte nicht verarbeitet werden",
        ),
        ThemeError::Contrast { .. } => (
            StatusCode::BAD_REQUEST,
            "Theme hat unzureichende Farbkontraste",
        ),
        ThemeError::SizeLimit => (
            StatusCode::PAYLOAD_TOO_LARGE,
            "Theme-Paket überschreitet die Größenbegrenzung",
        ),
        _ => (
            StatusCode::BAD_REQUEST,
            "Ungültiges Theme-Paket: Schema, Farben oder Symbolpfade prüfen",
        ),
    };
    json_fehler(status, message)
}

/// `GET /api/settings/themes`: visible packages and the original fallback symbol set.
pub(super) async fn list(State(state): State<AppState>) -> Response {
    match tokio::task::spawn_blocking(move || {
        Ok::<_, ThemeError>(json!({
            "themes": theme_pack::catalog(&state.daten)?.into_iter().map(|pack| {
                let revision = theme_pack::revision(&pack)?;
                let mut value = serde_json::to_value(pack).map_err(ThemeError::Json)?;
                value["revision"] = json!(revision);
                Ok(value)
            }).collect::<Result<Vec<_>,ThemeError>>()?,
            "builtin_ids": theme_pack::builtin_themes()?.into_iter().map(|p| p.id).collect::<Vec<_>>(),
            "icons": theme_pack::default_icons()?,
        }))
    }).await {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => error_response(error),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

/// `POST /api/settings/themes/import`: never overwrites an existing package.
pub(super) async fn import(
    State(state): State<AppState>,
    body: Result<Json<ThemePack>, JsonRejection>,
) -> Response {
    let Ok(Json(pack)) = body else {
        return json_fehler(StatusCode::BAD_REQUEST, "Ungültiges Theme-JSON");
    };
    let data = state.daten.clone();
    let id = pack.id.clone();
    match tokio::task::spawn_blocking(move || theme_pack::import(&data, pack)).await {
        Ok(Ok(())) => {
            audit_lokal(&state, "theme_import", "ok", "theme", None);
            Json(json!({"ok": true, "id": id})).into_response()
        }
        Ok(Err(error)) => {
            audit_lokal(&state, "theme_import", "rejected", "theme", None);
            error_response(error)
        }
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RemoveRequest {
    id: String,
    revision: String,
}

/// `POST /api/settings/themes/remove`: custom removal or builtin hiding, active slots protected.
pub(super) async fn remove(
    State(state): State<AppState>,
    body: Result<Json<RemoveRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return json_fehler(StatusCode::BAD_REQUEST, "Ungültige Theme-Auswahl");
    };
    let data = state.daten.clone();
    match tokio::task::spawn_blocking(move || {
        theme_pack::remove_checked(&data, &body.id, &body.revision)
    })
    .await
    {
        Ok(Ok(())) => {
            audit_lokal(&state, "theme_remove", "ok", "theme", None);
            Json(json!({"ok": true})).into_response()
        }
        Ok(Err(error)) => error_response(error),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

/// `POST /api/settings/themes/restore`: re-enable packaged themes; custom packages are retained.
pub(super) async fn restore(State(state): State<AppState>) -> Response {
    let data = state.daten.clone();
    match tokio::task::spawn_blocking(move || theme_pack::restore_builtins(&data)).await {
        Ok(Ok(())) => Json(json!({"ok": true})).into_response(),
        Ok(Err(error)) => error_response(error),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

/// `GET /api/settings/themes/{id}/export`: complete package with fallback icon paths included.
pub(super) async fn export(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    match tokio::task::spawn_blocking(move || {
        let mut pack = theme_pack::get(&state.daten, &id)?.ok_or(ThemeError::NotFound)?;
        // Custom overrides already satisfy the 64-KiB wire budget; expanding them
        // would make some valid imports impossible to export. The v1 base is inherited.
        if pack.id.starts_with("kalnor-") {
            let mut icons = theme_pack::default_icons()?;
            icons.extend(pack.icons);
            pack.icons = icons;
        }
        Ok::<_, ThemeError>((pack.id.clone(), pack.to_json()?))
    })
    .await
    {
        Ok(Ok((id, bytes))) => (
            [
                (
                    header::CONTENT_TYPE,
                    "application/json; charset=utf-8".to_owned(),
                ),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{id}.kalnor-theme.json\""),
                ),
                (header::CACHE_CONTROL, "no-store".to_owned()),
            ],
            bytes,
        )
            .into_response(),
        Ok(Err(error)) => error_response(error),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StyleQuery {
    light: Option<String>,
    dark: Option<String>,
}

fn package_css(pack: &ThemePack) -> String {
    let mode = match pack.mode {
        ThemeMode::Light => "light",
        ThemeMode::Dark => "dark",
    };
    let mut css = format!(
        ":root[data-resolved-theme=\"{mode}\"][data-palette-{mode}=\"{}\"]{{",
        pack.id
    );
    for (role, variable) in CSS_ROLES {
        if let Some(color) = pack.colors.get(*role) {
            css.push_str(&format!("--{variable}:{color};"));
        }
    }
    if let Some(info) = pack.colors.get("info")
        && let Ok(foreground) = theme_pack::foreground_on(info)
    {
        css.push_str(&format!("--signal_auf:{foreground};"));
    }
    css.push_str("--akzent-text:var(--akzent);--accent:var(--akzent);--run:var(--signal);}\n");
    css
}

fn legacy(id: &str, mode: ThemeMode) -> bool {
    match mode {
        ThemeMode::Light => matches!(
            id,
            "werkbuch" | "github-light" | "solarized-light" | "catppuccin-latte"
        ),
        ThemeMode::Dark => matches!(id, "slate" | "monokai" | "catppuccin-mocha" | "dracula"),
    }
}

/// `GET /api/settings/themes/style.css`: only validated values enter fixed CSS selectors.
pub(super) async fn stylesheet(
    State(state): State<AppState>,
    Query(query): Query<StyleQuery>,
) -> Response {
    match tokio::task::spawn_blocking(move || {
        let (appearance, _) =
            crate::appearance::Appearance::load(&state.daten).map_err(|_| ThemeError::Registry)?;
        let choices = [
            (
                query.light.unwrap_or(appearance.palette_light),
                ThemeMode::Light,
            ),
            (
                query.dark.unwrap_or(appearance.palette_dark),
                ThemeMode::Dark,
            ),
        ];
        let mut css = String::from("@layer themes {\n");
        for (id, mode) in choices {
            if legacy(&id, mode) {
                continue;
            }
            let pack = theme_pack::get(&state.daten, &id)?.ok_or(ThemeError::NotFound)?;
            if pack.mode != mode {
                return Err(ThemeError::Identifier);
            }
            pack.validate()?;
            css.push_str(&package_css(&pack));
        }
        css.push_str("}\n");
        Ok::<_, ThemeError>(css)
    })
    .await
    {
        Ok(Ok(css)) => {
            let mut response = Response::new(Body::from(css));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("text/css; charset=utf-8"),
            );
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("no-store"),
            );
            response
        }
        Ok(Err(error)) => error_response(error),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Serverfehler"),
    }
}
