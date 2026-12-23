//! `kalnor env rules`: verteilt `AGENTS.md` atomar als echte Datei an alle Agenten.

use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::fehler::Fehler;
use crate::katalog::KatalogPfade;

use super::{atomar_schreiben_modus, finde_env_dir, home_dir, repo_root_fuer, run_mit_timeout};

const ALTER_VERWEIS: &[u8] = b"# Globale Regeln: Verweis auf Kalnor";
const ZIELE: [&str; 4] = [
    ".claude/CLAUDE.md",
    ".codex/AGENTS.md",
    ".kimi-code/AGENTS.md",
    ".gemini/AGENTS.md",
];

fn eigener_link(ziel: &Path) -> bool {
    let Ok(link) = fs::read_link(ziel) else {
        return false;
    };
    let mut comps: Vec<String> = link
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    if comps.len() < 2 {
        return false;
    }
    let last = comps.pop().unwrap_or_default();
    let prev = comps.pop().unwrap_or_default();
    (prev == "env" || prev == "ai") && last == "agents.md"
}

fn fruehere_fassung(repo: &Path, ziel: &Path) -> bool {
    if !repo.join(".git").exists() {
        return false;
    }
    let Some(git) = super::which_programm("git") else {
        return false;
    };
    let ziel_s = ziel.to_string_lossy().into_owned();
    let mut blob = None;
    for quelle in ["env/AGENTS.md", "ai/AGENTS.md"] {
        let path_flag = format!("--path={quelle}");
        if let Ok((0, out, _)) = run_mit_timeout(
            &git,
            &[
                "-C",
                &repo.to_string_lossy(),
                "hash-object",
                &path_flag,
                &ziel_s,
            ],
            Duration::from_secs(5),
            &[],
        ) {
            let trimmed = out.trim().to_owned();
            if !trimmed.is_empty() {
                blob = Some(trimmed);
                break;
            }
        }
    }
    let Some(blob) = blob else {
        return false;
    };
    let Ok((0, bekannt, _)) = run_mit_timeout(
        &git,
        &[
            "-C",
            &repo.to_string_lossy(),
            "rev-list",
            "--all",
            "--objects",
            "--",
            "env/AGENTS.md",
            "ai/AGENTS.md",
        ],
        Duration::from_secs(5),
        &[],
    ) else {
        return false;
    };
    bekannt
        .lines()
        .any(|z| z.split(' ').next() == Some(blob.as_str()))
}

fn sichern_exklusiv(ziel: &Path) -> io::Result<Option<PathBuf>> {
    let name = ziel
        .file_name()
        .map(|n| format!("{}.pre-aios", n.to_string_lossy()))
        .unwrap_or_else(|| "AGENTS.md.pre-aios".to_owned());
    let backup = ziel.with_file_name(name);
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&backup)
    {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(None),
        Err(e) => return Err(e),
    }
    if let Err(e) = fs::rename(ziel, &backup) {
        let _ = fs::remove_file(&backup);
        return Err(e);
    }
    Ok(Some(backup))
}

/// Erwartete Zielpfade fuer globale Agenten-Regeln.
#[must_use]
pub fn ziel_pfade(home: &Path) -> Vec<PathBuf> {
    ZIELE.iter().map(|rel| home.join(rel)).collect()
}

/// Gleicht alle Zielkopien gegen `<env_dir>/AGENTS.md` ab.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn `<env_dir>/AGENTS.md` nicht gelesen werden kann.
pub fn aktualisieren_in(
    env_dir: &Path,
    repo: &Path,
    home: &Path,
    bootstrap: bool,
) -> Result<Vec<String>, String> {
    let quelle = env_dir.join("AGENTS.md");
    let inhalt =
        fs::read(&quelle).map_err(|e| format!("Nicht gefunden: {} ({e})", quelle.display()))?;
    let mut meldungen = Vec::new();
    for ziel in ziel_pfade(home) {
        let Some(parent) = ziel.parent() else {
            continue;
        };
        if !parent.is_dir() {
            if !bootstrap {
                continue;
            }
            if let Err(e) = fs::create_dir_all(parent) {
                meldungen.push(format!("Fehler: {}: {e}", ziel.display()));
                continue;
            }
        }
        let meta = fs::symlink_metadata(&ziel);
        let (is_link, exists) = match &meta {
            Ok(m) => (m.file_type().is_symlink(), true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (false, false),
            Err(e) => {
                meldungen.push(format!("Fehler: {}: {e}", ziel.display()));
                continue;
            }
        };
        let eigen = if is_link {
            eigener_link(&ziel)
        } else if exists {
            match fs::read(&ziel) {
                Ok(alt) if alt == inhalt => continue,
                Ok(alt) => alt.starts_with(ALTER_VERWEIS) || fruehere_fassung(repo, &ziel),
                Err(e) => {
                    meldungen.push(format!("Fehler: {}: {e}", ziel.display()));
                    continue;
                }
            }
        } else {
            true
        };

        if !eigen {
            if !bootstrap {
                meldungen.push(format!("Fremd:  {} (unveraendert)", ziel.display()));
                continue;
            }
            match sichern_exklusiv(&ziel) {
                Ok(Some(backup)) => meldungen.push(format!(
                    "Backup: {} -> {}",
                    ziel.display(),
                    backup.display()
                )),
                Ok(None) => {
                    meldungen.push(format!(
                        "Backup existiert schon: {}.pre-aios (Datei bleibt liegen)",
                        ziel.display()
                    ));
                    continue;
                }
                Err(e) => {
                    meldungen.push(format!("Fehler: {}: {e}", ziel.display()));
                    continue;
                }
            }
        } else if is_link && let Err(e) = fs::remove_file(&ziel) {
            meldungen.push(format!("Fehler: {}: {e}", ziel.display()));
            continue;
        }

        match atomar_schreiben_modus(&ziel, &inhalt, 0o644) {
            Ok(()) => meldungen.push(format!("Regeln: {} aktualisiert", ziel.display())),
            Err(e) => meldungen.push(format!("Fehler: {}: {e}", ziel.display())),
        }
    }
    Ok(meldungen)
}

/// Stille Laufzeit-Aktualisierung fuer `kalnor hook session-start` (fail-open).
pub fn aktualisieren_still() {
    let Ok(home) = home_dir() else {
        return;
    };
    let Ok(Some(pfade)) = KatalogPfade::laden_wenn_eingerichtet() else {
        return;
    };
    if pfade.ai.join("AGENTS.md").is_file() {
        let _ = aktualisieren_in(&pfade.ai, &pfade.repo, &home, false);
    }
}

/// CLI-Einstieg fuer `kalnor env rules`.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn Home- oder Umgebungsordner fehlen oder die Quelldatei
/// `AGENTS.md` nicht lesbar ist.
pub fn ausfuehren(bootstrap: bool, env_dir_override: Option<&Path>) -> Result<i32, Fehler> {
    let home = home_dir()?;
    let env_dir = finde_env_dir(env_dir_override)?;
    let repo = repo_root_fuer(&env_dir);
    let meldungen =
        aktualisieren_in(&env_dir, &repo, &home, bootstrap).map_err(Fehler::Bedienung)?;
    if meldungen.is_empty() {
        println!("Regeln: alle Kopien aktuell");
    } else {
        for m in &meldungen {
            println!("{m}");
        }
    }
    let fehler = meldungen
        .iter()
        .any(|m| m.starts_with("Fehler") || m.starts_with("Backup existiert"));
    Ok(i32::from(fehler))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aktualisiert_und_sichert_fremde_datei_exklusiv() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let env_dir = t.path().join("repo/env");
        fs::create_dir_all(&env_dir).unwrap();
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::write(env_dir.join("AGENTS.md"), b"# Kanonisch v1\n").unwrap();
        fs::write(home.join(".claude/CLAUDE.md"), b"Fremder Inhalt").unwrap();

        let meld = aktualisieren_in(&env_dir, &t.path().join("repo"), &home, false).unwrap();
        assert!(meld.iter().any(|m| m.starts_with("Fremd:")));
        assert_eq!(
            fs::read(home.join(".claude/CLAUDE.md")).unwrap(),
            b"Fremder Inhalt"
        );

        let meld = aktualisieren_in(&env_dir, &t.path().join("repo"), &home, true).unwrap();
        assert!(meld.iter().any(|m| m.starts_with("Backup:")));
        assert_eq!(
            fs::read(home.join(".claude/CLAUDE.md.pre-aios")).unwrap(),
            b"Fremder Inhalt"
        );
        assert_eq!(
            fs::read(home.join(".claude/CLAUDE.md")).unwrap(),
            b"# Kanonisch v1\n"
        );

        let meld2 = aktualisieren_in(&env_dir, &t.path().join("repo"), &home, true).unwrap();
        assert!(meld2.is_empty());
    }

    #[test]
    fn eigener_symlink_wird_durch_echte_datei_ersetzt() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let env_dir = t.path().join("repo/env");
        fs::create_dir_all(&env_dir).unwrap();
        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::write(env_dir.join("AGENTS.md"), b"# Neu\n").unwrap();
        std::os::unix::fs::symlink("/alt/ai/AGENTS.md", home.join(".codex/AGENTS.md")).unwrap();

        let _ = aktualisieren_in(&env_dir, &t.path().join("repo"), &home, false).unwrap();
        let meta = fs::symlink_metadata(home.join(".codex/AGENTS.md")).unwrap();
        assert!(!meta.file_type().is_symlink());
        assert_eq!(fs::read(home.join(".codex/AGENTS.md")).unwrap(), b"# Neu\n");
    }
}
