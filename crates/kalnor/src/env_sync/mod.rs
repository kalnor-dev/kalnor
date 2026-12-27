//! Internal helpers for resolving Kalnor's configuration folder (`sources.json:env_dir`
//! or `~/.config/kalnor/`) and writing files atomically.
//!
//! Kalnor never mutates external host tool configurations (`~/.ssh/config`,
//! `~/.gitconfig`, `~/.claude/`, `~/.codex/`, `~/.gemini/`, or `~/.kimi-code/`).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::fehler::Fehler;
use crate::katalog::KatalogPfade;

/// Returns `HOME` when set and non-empty.
pub(crate) fn home_dir() -> Result<PathBuf, Fehler> {
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Fehler::Bedienung("HOME is not set".to_owned()))
}

/// Expands `~` and `~/...` relative to `home`.
#[must_use]
pub(crate) fn expand_home(text: &str, home: &Path) -> String {
    if text == "~" {
        home.to_string_lossy().into_owned()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home.join(rest).to_string_lossy().into_owned()
    } else {
        text.to_owned()
    }
}

/// Reads an optional `env_dir` from `<konfig_dir>/sources.json` and resolves `~/`.
/// Does not load the full catalog to avoid recursion through `KatalogPfade`.
pub(crate) fn sources_env_dir(konfig_dir: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let text = fs::read_to_string(konfig_dir.join("sources.json")).ok()?;
    let wert: Value = serde_json::from_str(&text).ok()?;
    let roh = wert.get("env_dir").and_then(Value::as_str)?.trim();
    if roh.is_empty() {
        return None;
    }
    let erweitert = match home {
        Some(h) => expand_home(roh, h),
        None => roh.to_owned(),
    };
    let pfad = PathBuf::from(erweitert);
    [pfad.clone(), pfad.join("env")]
        .into_iter()
        .find(|cand| cand.join("environment.json").is_file())
}

fn finde_env_dir_mit_konfig(
    override_dir: Option<&Path>,
    konfig_dir: Option<&Path>,
    home: Option<&Path>,
) -> Result<PathBuf, Fehler> {
    if let Some(dir) = override_dir {
        let abs = std::path::absolute(dir)
            .map_err(|e| Fehler::Bedienung(format!("invalid environment directory: {e}")))?;
        if abs.join("environment.json").is_file() {
            return Ok(abs);
        }
        if abs.join("env/environment.json").is_file() {
            return Ok(abs.join("env"));
        }
        if abs.join("ai/environment.json").is_file() {
            return Ok(abs.join("ai"));
        }
        return Err(Fehler::Bedienung(format!(
            "No environment.json found under {}",
            abs.display()
        )));
    }
    if let Some(konfig) = konfig_dir {
        if let Some(env_dir) = sources_env_dir(konfig, home) {
            return Ok(env_dir);
        }
        if konfig.join("environment.json").is_file() {
            return Ok(konfig.to_path_buf());
        }
    }
    if let Some(pfade) = KatalogPfade::laden_wenn_eingerichtet()?
        && pfade.ai.join("environment.json").is_file()
    {
        return Ok(pfade.ai);
    }
    Err(Fehler::Bedienung(
        "Environment directory (environment.json) not found - configure it in Settings".to_owned(),
    ))
}

/// Finds the active environment directory (`sources.json:env_dir`, `~/.config/kalnor/`,
/// `env/`, or `ai/`) containing `environment.json`.
///
/// # Errors
///
/// Returns `Err(Fehler::Bedienung)` if no directory containing `environment.json` is found.
pub fn finde_env_dir(override_dir: Option<&Path>) -> Result<PathBuf, Fehler> {
    let konfig_dir = crate::konfig::konfig_verzeichnis();
    let home = home_dir().ok();
    finde_env_dir_mit_konfig(override_dir, konfig_dir.as_deref(), home.as_deref())
}

/// Writes a file atomically (`create_new`, fsync, rename) with an explicit Unix mode.
pub(crate) fn atomar_schreiben_modus(
    pfad: &Path,
    inhalt: &[u8],
    modus: u32,
) -> std::io::Result<()> {
    kalnor_security::fs_atomic::atomic_write_mode(pfad, inhalt, modus)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_env_dir_loest_tilde_und_env_unterordner_auf() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let konfig = home.join("config");
        let profil = home.join("profil/env");
        fs::create_dir_all(&konfig).unwrap();
        fs::create_dir_all(&profil).unwrap();
        fs::write(profil.join("environment.json"), "{}").unwrap();
        fs::write(konfig.join("sources.json"), r#"{"env_dir":"~/profil"}"#).unwrap();

        assert_eq!(sources_env_dir(&konfig, Some(home)), Some(profil.clone()));
        assert_eq!(
            finde_env_dir_mit_konfig(None, Some(&konfig), Some(home)).unwrap(),
            profil
        );
    }

    #[test]
    fn finde_env_dir_mit_override_lehnt_fehlende_datei_ab() {
        let tmp = tempfile::tempdir().unwrap();
        let err = finde_env_dir_mit_konfig(Some(tmp.path()), None, None).unwrap_err();
        assert!(err.to_string().contains("No environment.json"));
    }

    #[test]
    fn finde_env_dir_ohne_konfig_nennt_keinen_veralteten_cli_schalter() {
        let tmp = tempfile::tempdir().unwrap();
        let leer_konfig = tmp.path().join("leer-konfig");
        fs::create_dir_all(&leer_konfig).unwrap();
        if KatalogPfade::laden_wenn_eingerichtet()
            .ok()
            .flatten()
            .is_none()
        {
            let err =
                finde_env_dir_mit_konfig(None, Some(&leer_konfig), Some(tmp.path())).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("configure it in Settings"), "{msg}");
            assert!(!msg.contains("--env-dir"), "{msg}");
        }
    }
}
