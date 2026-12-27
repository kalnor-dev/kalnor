//! Agenten-Hooks fuer Claude Code, Codex und Antigravity (`agy`).

pub mod agy_adapter;
pub mod archive_guard;
pub mod flush;
pub mod geheimnis_schutz;
pub mod session_start;

use std::fs;
use std::path::{Path, PathBuf};

use crate::cli::{HookArgs, HookBefehl};
use crate::fehler::Fehler;
use crate::konfig::{daten_verzeichnis_lesend, konfig_verzeichnis};

/// Fuehrt Git-Tests im eigenen Prozess aus. Geerbte GIT_CONFIG_* oder
/// GIT_DIR muessen bei echten Hooks weiterhin zur Ablehnung fuehren.
/// Keine prozessweite Env-Mutation waehrend paralleler Tests.
#[cfg(test)]
fn git_test_isoliert(mehrdeutig: bool) -> bool {
    if std::env::var_os("KALNOR_HOOK_TEST_KIND").is_some() {
        return false;
    }
    let home = tempfile::tempdir().unwrap();
    let thread = std::thread::current();
    let name = thread.name().unwrap();
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", name, "--nocapture"])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home.path())
        .env("KALNOR_HOOK_TEST_KIND", "1");
    if mehrdeutig {
        cmd.env("GIT_DIR", home.path().join("fremd"));
    }
    let aus = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&aus.stdout);
    assert!(
        aus.status.success() && stdout.contains("1 passed"),
        "{stdout} {}",
        String::from_utf8_lossy(&aus.stderr)
    );
    true
}

#[test]
fn git_guard_blockiert_fremden_kontext() {
    if !git_test_isoliert(true) {
        assert!(geheimnis_schutz::reject_git_context_env().is_err());
    }
}

const PROFILE: [&str; 2] = ["desktop", "server"];

/// State-Ordner fuer Hooks (`KALNOR_DATA/hooks`).
#[must_use]
pub fn hooks_state_dir() -> PathBuf {
    daten_verzeichnis_lesend()
        .map(|d| d.join("hooks"))
        .unwrap_or_else(|_| std::env::temp_dir().join("kalnor-hooks"))
}

/// Liest das Maschinenprofil (`desktop` oder `server`) aus `KALNOR_CONFIG/profile`.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn kein Konfigurationsverzeichnis aufgelöst werden kann,
/// die Profildatei nicht lesbar ist oder ein unbekanntes Profil enthält.
pub fn profil_lesen() -> Result<String, String> {
    profil_lesen_in(konfig_verzeichnis().as_deref())
}

pub(crate) fn profil_lesen_in(konfig: Option<&Path>) -> Result<String, String> {
    let Some(primaer) = konfig.map(|k| k.join("profile")) else {
        return Err("Machine profile missing".to_owned());
    };
    let raw = match fs::read_to_string(&primaer) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("Machine profile missing".to_owned());
        }
        Err(e) => return Err(format!("Profile {} unreadable: {e}", primaer.display())),
    };
    let profil = raw.trim().to_owned();
    if !PROFILE.contains(&profil.as_str()) {
        return Err(format!("Unknown machine profile: {profil}"));
    }
    Ok(profil)
}

#[test]
fn profil_lesen_akzeptiert_nur_kalnor_config() {
    let tmp = tempfile::tempdir().unwrap();
    let konfig = tmp.path().join("kalnor");
    fs::create_dir_all(&konfig).unwrap();
    assert_eq!(
        profil_lesen_in(Some(&konfig)).unwrap_err(),
        "Machine profile missing"
    );
    fs::write(konfig.join("profile"), "desktop\n").unwrap();
    assert_eq!(profil_lesen_in(Some(&konfig)).unwrap(), "desktop");
    fs::write(konfig.join("profile"), "invalid\n").unwrap();
    assert!(profil_lesen_in(Some(&konfig)).is_err());
}

/// CLI-Dispatcher fuer `kalnor hook ...`.
///
/// # Errors
///
/// Derzeit fehlerfrei; gibt `Result` für die einheitliche CLI-Signatur zurück.
pub fn ausfuehren(args: HookArgs) -> Result<i32, Fehler> {
    let code = match args.befehl {
        HookBefehl::SessionStart => session_start::ausfuehren(),
        HookBefehl::SecretsGuard => geheimnis_schutz::ausfuehren(),
        HookBefehl::ArchiveGuard => archive_guard::ausfuehren(),
        HookBefehl::Flush(f) => flush::ausfuehren(f),
        HookBefehl::AgyAdapter => agy_adapter::ausfuehren(),
    };
    Ok(code)
}
