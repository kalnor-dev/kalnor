//! Saubere, kontrollierte Deinstallation lokaler Kalnor-Dienste, Caches,
//! App-Daten und Konfigurationen.
//!
//! # Invarianten
//! - Externe Wissens-Repositories (`knowledge_root`) und optionale Profil-Ordner
//!   (`env_dir`) werden **niemals** gelöscht oder verändert.
//! - Kein Verzeichnis wird ohne Sicherheitsprüfung gelöscht (nie `$HOME`, nie
//!   `/`, immer expliziter Kalnor-Pfad).
//! - Mit `--yes` ist immer ein ausdrücklicher Modus (`--keep-config`,
//!   `--purge-data`, `--purge-config` oder `--purge-all`) erforderlich.

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::Command;

use clap::Args;

use crate::fehler::Fehler;
use crate::install_state::{
    CURRENT_APP_VERSION, CURRENT_SCHEMA_VERSION, Kompatibilitaet, pruefe_kompatibilitaet,
};

/// Arguments for `kalnor uninstall`.
#[derive(Debug, Clone, Args, Default)]
pub struct UninstallArgs {
    /// Remove only services, caches, Electron profile, and runtime files; keep config and app data.
    #[arg(long)]
    pub keep_config: bool,
    /// Also remove app data (ledger, sessions, worktrees, logs).
    #[arg(long)]
    pub purge_data: bool,
    /// Also remove configuration and secrets (`~/.config/kalnor`).
    #[arg(long)]
    pub purge_config: bool,
    /// Remove services, caches, Electron profile, app data, and configuration (leaves knowledge repo untouched).
    #[arg(long)]
    pub purge_all: bool,
    /// Show what would be removed without making changes.
    #[arg(long)]
    pub dry_run: bool,
    /// Confirm without prompting (requires a mode flag such as `--keep-config` or `--purge-all`).
    #[arg(long)]
    pub yes: bool,
    /// Allow `--purge-*` even when stored data originates from a newer version.
    #[arg(long)]
    pub force_version_mismatch: bool,
}

#[derive(Debug, Clone)]
struct ZielPfade {
    home: Option<PathBuf>,
    systemd_user_dir: Option<PathBuf>,
    cache_dirs: Vec<PathBuf>,
    electron_dirs: Vec<PathBuf>,
    runtime_dirs: Vec<PathBuf>,
    data_dirs: Vec<PathBuf>,
    config_dirs: Vec<PathBuf>,
    local_bins: Vec<PathBuf>,
    systemctl_aktiv: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BereinigungsPlan {
    entferne_daten: bool,
    entferne_konfig: bool,
    entferne_lokale_bins: bool,
}

/// Führt `kalnor uninstall` aus und liefert den Exitcode.
///
/// # Errors
///
/// Gibt Fehler beim Prüfen der Kompatibilität oder beim Entfernen von Dateien und
/// Verzeichnissen zurück.
pub fn ausfuehren(args: UninstallArgs) -> Result<i32, Fehler> {
    let pfade = ermittle_zielpfade();
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    ausfuehren_mit(&args, &pfade, &mut stdin, &mut stdout)
}

fn zeige_kompatibilitaet(kombat: &Kompatibilitaet, ausgabe: &mut dyn Write) {
    match kombat {
        Kompatibilitaet::Neu => {
            let _ = writeln!(
                ausgabe,
                "Uninstall version: {CURRENT_APP_VERSION} | Data state: no existing data."
            );
        }
        Kompatibilitaet::Kompatibel { state } => {
            let _ = writeln!(
                ausgabe,
                "Uninstall version: {CURRENT_APP_VERSION} | Data state: {} (schema {})",
                state.app_version, state.schema_version
            );
        }
        Kompatibilitaet::Upgrade { state } => {
            let _ = writeln!(
                ausgabe,
                "Uninstall version: {CURRENT_APP_VERSION} | Data state: {} (older schema {})",
                state.app_version, state.schema_version
            );
        }
        Kompatibilitaet::LegacyUnversioniert => {
            let _ = writeln!(
                ausgabe,
                "Uninstall version: {CURRENT_APP_VERSION} | Data state: unversioned existing data"
            );
        }
        Kompatibilitaet::InkompatibelNeuer { state } => {
            let _ = writeln!(
                ausgabe,
                "WARNING: Uninstall version ({CURRENT_APP_VERSION}, schema {CURRENT_SCHEMA_VERSION}) is older than the data state ({}, schema {})!",
                state.app_version, state.schema_version
            );
        }
    }
}

fn ausfuehren_mit(
    args: &UninstallArgs,
    pfade: &ZielPfade,
    eingabe: &mut dyn BufRead,
    ausgabe: &mut dyn Write,
) -> Result<i32, Fehler> {
    let kombat = pruefe_uninstall_kompatibilitaet(pfade)?;
    zeige_kompatibilitaet(&kombat, ausgabe);

    let plan = match bestimme_plan(args, eingabe, ausgabe) {
        Ok(Some(p)) => p,
        Ok(None) => {
            let _ = writeln!(ausgabe, "Uninstall aborted. Nothing was modified.");
            return Ok(0);
        }
        Err(msg) => {
            let _ = writeln!(ausgabe, "{msg}");
            return Ok(2);
        }
    };

    if matches!(kombat, Kompatibilitaet::InkompatibelNeuer { .. })
        && (plan.entferne_daten || plan.entferne_konfig)
        && !args.force_version_mismatch
        && !args.dry_run
    {
        let _ = writeln!(
            ausgabe,
            "Aborted: data state is from a newer version. Use `--force-version-mismatch` to remove data/config anyway."
        );
        return Ok(3);
    }

    if args.dry_run {
        let _ = writeln!(ausgabe, "Dry run (--dry-run) - no files will be deleted:");
    }

    #[cfg(target_os = "linux")]
    bereinige_systemd_dienste(pfade, args.dry_run, ausgabe);

    for (dirs, label) in [
        (&pfade.cache_dirs, "Cache"),
        (&pfade.electron_dirs, "Desktop profile"),
        (&pfade.runtime_dirs, "Runtime directory"),
    ] {
        for dir in dirs {
            entferne_verzeichnis_sicher(dir, pfade.home.as_deref(), label, args.dry_run, ausgabe)?;
        }
    }

    if plan.entferne_daten {
        for dir in &pfade.data_dirs {
            entferne_verzeichnis_sicher(
                dir,
                pfade.home.as_deref(),
                "App data",
                args.dry_run,
                ausgabe,
            )?;
        }
    } else {
        let _ = writeln!(ausgabe, "App data will be preserved.");
    }

    if plan.entferne_konfig {
        for dir in &pfade.config_dirs {
            entferne_verzeichnis_sicher(
                dir,
                pfade.home.as_deref(),
                "Configuration & Secrets",
                args.dry_run,
                ausgabe,
            )?;
        }
    } else {
        let _ = writeln!(ausgabe, "Configuration & secrets will be preserved.");
    }

    if plan.entferne_lokale_bins {
        for bin in &pfade.local_bins {
            entferne_datei_sicher(bin, "Local binary", args.dry_run, ausgabe)?;
        }
    }

    let _ = writeln!(
        ausgabe,
        "\nNote: Your knowledge repository and external profile directory (env_dir) were left untouched."
    );
    gib_paket_hinweis(ausgabe);
    Ok(0)
}

fn pruefe_uninstall_kompatibilitaet(pfade: &ZielPfade) -> Result<Kompatibilitaet, Fehler> {
    let cfg = pfade
        .config_dirs
        .first()
        .map(PathBuf::as_path)
        .unwrap_or_else(|| Path::new(""));
    let data = pfade
        .data_dirs
        .iter()
        .find(|pfad| pfad.exists())
        .or_else(|| pfade.data_dirs.first())
        .map(PathBuf::as_path)
        .unwrap_or_else(|| Path::new(""));
    pruefe_kompatibilitaet(cfg, data, CURRENT_APP_VERSION, CURRENT_SCHEMA_VERSION)
}

fn bestimme_plan(
    args: &UninstallArgs,
    eingabe: &mut dyn BufRead,
    ausgabe: &mut dyn Write,
) -> Result<Option<BereinigungsPlan>, String> {
    let explizit_gesetztes_ziel =
        args.keep_config || args.purge_data || args.purge_config || args.purge_all;

    if args.keep_config && (args.purge_data || args.purge_config || args.purge_all) {
        return Err("Error: `--keep-config` cannot be combined with `--purge-*`.".to_owned());
    }

    if args.yes && !explizit_gesetztes_ziel {
        return Err(
            "Error: `--yes` requires an explicit mode flag (`--keep-config`, `--purge-data`, `--purge-config`, or `--purge-all`).".to_owned(),
        );
    }

    if explizit_gesetztes_ziel {
        return Ok(Some(BereinigungsPlan {
            entferne_daten: args.purge_all || args.purge_data,
            entferne_konfig: args.purge_all || args.purge_config,
            entferne_lokale_bins: args.purge_all,
        }));
    }

    if args.dry_run {
        return Ok(Some(BereinigungsPlan {
            entferne_daten: false,
            entferne_konfig: false,
            entferne_lokale_bins: false,
        }));
    }

    let _ = writeln!(
        ausgabe,
        "Kalnor uninstall (your knowledge repository is always left untouched)."
    );
    let _ = writeln!(
        ausgabe,
        "Services, caches, and the desktop profile are always cleaned up."
    );
    if !frage_ja_nein(eingabe, ausgabe, "Continue?", true)? {
        return Ok(None);
    }
    let entferne_daten = frage_ja_nein(
        eingabe,
        ausgabe,
        "Also remove app data (ledger, conversations, worktrees, logs)?",
        false,
    )?;
    let entferne_konfig = frage_ja_nein(
        eingabe,
        ausgabe,
        "Also remove configuration & secrets (sources.json, secrets/, environment.json)?",
        false,
    )?;
    let entferne_lokale_bins = frage_ja_nein(
        eingabe,
        ausgabe,
        "Also remove local Cargo binaries in ~/.local/bin (if present)?",
        false,
    )?;
    Ok(Some(BereinigungsPlan {
        entferne_daten,
        entferne_konfig,
        entferne_lokale_bins,
    }))
}

fn frage_ja_nein(
    eingabe: &mut dyn BufRead,
    ausgabe: &mut dyn Write,
    frage: &str,
    standard_ja: bool,
) -> Result<bool, String> {
    let hinweis = if standard_ja { "[Y/n]" } else { "[y/N]" };
    let _ = write!(ausgabe, "{frage} {hinweis}: ");
    let _ = ausgabe.flush();
    let mut zeile = String::new();
    match eingabe.read_line(&mut zeile) {
        Ok(0) => Ok(standard_ja),
        Ok(_) => {
            let norm = zeile.trim().to_ascii_lowercase();
            if norm.is_empty() {
                Ok(standard_ja)
            } else {
                Ok(matches!(norm.as_str(), "y" | "yes" | "j" | "ja"))
            }
        }
        Err(err) => Err(format!("Input error: {err}")),
    }
}

#[cfg(target_os = "linux")]
fn ist_kalnor_schedule_unit(name: &str) -> bool {
    let ist_unit = name.ends_with(".service") || name.ends_with(".timer");
    ist_unit
        && (name == "kalnor-schedule.service"
            || name == "kalnor-schedule.timer"
            || name.starts_with("kalnor-schedule-"))
}

#[cfg(target_os = "linux")]
fn sammle_systemd_units(systemd_user_dir: Option<&Path>) -> Vec<String> {
    let mut timer_units = vec!["kalnor-schedule.timer".to_owned()];
    let mut service_units = vec![
        "kalnor-web.service".to_owned(),
        "kalnor-tray.service".to_owned(),
        "kalnor-tray-login.service".to_owned(),
        "kalnor-schedule.service".to_owned(),
    ];
    if let Some(dir) = systemd_user_dir
        && let Ok(entries) = fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if ist_kalnor_schedule_unit(&name) {
                if name.ends_with(".timer") {
                    if !timer_units.contains(&name) {
                        timer_units.push(name);
                    }
                } else if !service_units.contains(&name) {
                    service_units.push(name);
                }
            }
        }
    }
    timer_units.sort();
    timer_units.extend(service_units);
    timer_units
}

#[cfg(target_os = "linux")]
fn entferne_unit_datei(path: &Path, dry_run: bool, ausgabe: &mut dyn Write) {
    if fs::symlink_metadata(path).is_err() {
        return;
    }
    if dry_run {
        let _ = writeln!(ausgabe, "  [dry-run] Remove user unit: {}", path.display());
    } else if fs::remove_file(path).is_ok() {
        let _ = writeln!(ausgabe, "  Removed (user unit): {}", path.display());
    }
}

#[cfg(target_os = "linux")]
fn bereinige_systemd_dienste(pfade: &ZielPfade, dry_run: bool, ausgabe: &mut dyn Write) {
    let units = sammle_systemd_units(pfade.systemd_user_dir.as_deref());
    if pfade.systemctl_aktiv {
        for unit in &units {
            if dry_run {
                let _ = writeln!(ausgabe, "  [dry-run] systemctl --user stop/disable {unit}");
            } else {
                let _ = Command::new("systemctl")
                    .args(["--user", "stop", unit])
                    .output();
                let _ = Command::new("systemctl")
                    .args(["--user", "disable", unit])
                    .output();
            }
        }
    }
    if let Some(dir) = &pfade.systemd_user_dir
        && dir.is_dir()
    {
        for unit in &units {
            entferne_unit_datei(&dir.join(unit), dry_run, ausgabe);
        }
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().is_some_and(|ext| ext == "wants") && p.is_dir() {
                    for unit in &units {
                        entferne_unit_datei(&p.join(unit), dry_run, ausgabe);
                    }
                }
            }
        }
        if pfade.systemctl_aktiv && !dry_run {
            let _ = Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .output();
        }
    }
}

fn entferne_verzeichnis_sicher(
    pfad: &Path,
    home: Option<&Path>,
    label: &str,
    dry_run: bool,
    ausgabe: &mut dyn Write,
) -> Result<(), Fehler> {
    let meta = match fs::symlink_metadata(pfad) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(Fehler::Io(err)),
    };
    if !ist_sicherer_zielpfad(pfad, home) {
        return Err(Fehler::Bedienung(format!(
            "Safety abort: target path for {label} is invalid ({})",
            pfad.display()
        )));
    }
    if dry_run {
        let _ = writeln!(ausgabe, "  [dry-run] Remove {label}: {}", pfad.display());
        return Ok(());
    }
    if meta.file_type().is_symlink() || meta.is_file() {
        fs::remove_file(pfad).map_err(Fehler::Io)?;
    } else if meta.is_dir() {
        fs::remove_dir_all(pfad).map_err(Fehler::Io)?;
    }
    let _ = writeln!(ausgabe, "  Removed ({label}): {}", pfad.display());
    Ok(())
}

fn entferne_datei_sicher(
    pfad: &Path,
    label: &str,
    dry_run: bool,
    ausgabe: &mut dyn Write,
) -> Result<(), Fehler> {
    if !pfad.exists() {
        return Ok(());
    }
    if dry_run {
        let _ = writeln!(ausgabe, "  [dry-run] Remove {label}: {}", pfad.display());
        return Ok(());
    }
    fs::remove_file(pfad).map_err(Fehler::Io)?;
    let _ = writeln!(ausgabe, "  Removed ({label}): {}", pfad.display());
    Ok(())
}

fn ist_sicherer_zielpfad(pfad: &Path, home: Option<&Path>) -> bool {
    if pfad == Path::new("/") || pfad.as_os_str().is_empty() {
        return false;
    }
    if let Some(h) = home
        && pfad == h
    {
        return false;
    }
    let Some(name) = pfad.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let norm = name.to_ascii_lowercase();
    matches!(norm.as_str(), "kalnor" | "cache" | "kalnor-desktop-updater")
}

#[cfg(target_os = "linux")]
fn pfad_einmalig_anhaengen(liste: &mut Vec<PathBuf>, pfad: PathBuf) {
    if !liste.contains(&pfad) {
        liste.push(pfad);
    }
}

#[cfg(target_os = "linux")]
fn linux_datenverzeichnisse(home: Option<&Path>) -> Vec<PathBuf> {
    if let Some(d) = std::env::var_os("KALNOR_DATA").filter(|v| !v.is_empty()) {
        return vec![PathBuf::from(d)];
    }
    let mut data_dirs = Vec::new();
    if let Some(xdg_state) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        pfad_einmalig_anhaengen(&mut data_dirs, PathBuf::from(xdg_state).join("kalnor"));
    }
    if let Some(h) = home {
        pfad_einmalig_anhaengen(&mut data_dirs, h.join(".local/state/kalnor"));
    }
    if let Some(xdg_data) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        pfad_einmalig_anhaengen(&mut data_dirs, PathBuf::from(xdg_data).join("kalnor"));
    }
    if let Some(h) = home {
        pfad_einmalig_anhaengen(&mut data_dirs, h.join(".local/share/kalnor"));
    }
    data_dirs
}

fn ermittle_zielpfade() -> ZielPfade {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);

    let mut cache_dirs = Vec::new();
    let mut electron_dirs = Vec::new();
    let mut runtime_dirs = Vec::new();
    let mut data_dirs = Vec::new();
    let mut config_dirs = Vec::new();
    let mut local_bins = Vec::new();

    #[cfg(target_os = "linux")]
    {
        if let Some(xdg_cache) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
            cache_dirs.push(PathBuf::from(xdg_cache).join("kalnor"));
        } else if let Some(h) = &home {
            cache_dirs.push(h.join(".cache").join("kalnor"));
        }
        if let Some(xdg_cfg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            electron_dirs.push(PathBuf::from(&xdg_cfg).join("Kalnor"));
        } else if let Some(h) = &home {
            electron_dirs.push(h.join(".config").join("Kalnor"));
        }
        if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            runtime_dirs.push(PathBuf::from(rt).join("kalnor"));
        }
        data_dirs.extend(linux_datenverzeichnisse(home.as_deref()));
        if let Some(c) = std::env::var_os("KALNOR_CONFIG").filter(|v| !v.is_empty()) {
            config_dirs.push(PathBuf::from(c));
        } else if let Some(xdg_cfg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty())
        {
            config_dirs.push(PathBuf::from(xdg_cfg).join("kalnor"));
        } else if let Some(h) = &home {
            config_dirs.push(h.join(".config/kalnor"));
        }
        if let Some(h) = &home {
            local_bins.push(h.join(".local/bin/kalnor"));
            local_bins.push(h.join(".local/bin/fakellama"));
        }
    }

    #[cfg(target_os = "macos")]
    if let Some(h) = &home {
        cache_dirs.push(h.join("Library/Caches/Kalnor"));
        electron_dirs.push(h.join("Library/Application Support/Kalnor"));
        if let Some(d) = std::env::var_os("KALNOR_DATA") {
            data_dirs.push(PathBuf::from(d));
        } else {
            data_dirs.push(h.join("Library/Application Support/kalnor"));
        }
        if let Some(c) = std::env::var_os("KALNOR_CONFIG") {
            config_dirs.push(PathBuf::from(c));
        } else {
            config_dirs.push(h.join(".config/kalnor"));
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(local_app) = std::env::var_os("LOCALAPPDATA") {
            let p = PathBuf::from(local_app);
            cache_dirs.push(p.join("kalnor").join("cache"));
            electron_dirs.push(p.join("kalnor-desktop-updater"));
            data_dirs.push(p.join("kalnor"));
        }
        if let Some(app) = std::env::var_os("APPDATA") {
            let p = PathBuf::from(app);
            electron_dirs.push(p.join("Kalnor"));
            config_dirs.push(p.join("kalnor"));
        }
        if let Some(c) = std::env::var_os("KALNOR_CONFIG") {
            config_dirs.push(PathBuf::from(c));
        } else if let Some(h) = &home {
            config_dirs.push(h.join(".config").join("kalnor"));
        }
    }

    let systemd_user_dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(|xdg| PathBuf::from(xdg).join("systemd/user"))
        .or_else(|| home.as_ref().map(|h| h.join(".config/systemd/user")));
    ZielPfade {
        home,
        systemd_user_dir,
        cache_dirs,
        electron_dirs,
        runtime_dirs,
        data_dirs,
        config_dirs,
        local_bins,
        systemctl_aktiv: cfg!(target_os = "linux"),
    }
}

fn gib_paket_hinweis(ausgabe: &mut dyn Write) {
    #[cfg(target_os = "linux")]
    {
        if Path::new("/etc/arch-release").exists() {
            let _ = writeln!(ausgabe, "Remove package on Arch: sudo pacman -Rns kalnor");
        } else if Path::new("/etc/debian_version").exists() {
            let _ = writeln!(
                ausgabe,
                "Remove package on Debian/Ubuntu: sudo apt purge kalnor"
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = writeln!(
            ausgabe,
            "To remove the desktop app on macOS: move /Applications/Kalnor.app to the Trash."
        );
    }
    #[cfg(target_os = "windows")]
    {
        let _ = writeln!(
            ausgabe,
            "To remove the desktop app on Windows: Settings -> Apps -> Installed apps -> Kalnor -> Uninstall."
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn test_pfade(root: &Path) -> ZielPfade {
        let home = root.join("home");
        let cache = home.join(".cache/kalnor");
        let electron = home.join(".config/Kalnor");
        let runtime = root.join("run/kalnor");
        let data_state = home.join(".local/state/kalnor");
        let data_legacy = home.join(".local/share/kalnor");
        let config = home.join(".config/kalnor");
        let bin1 = home.join(".local/bin/kalnor");
        let bin2 = home.join(".local/bin/fakellama");
        for d in [
            &cache,
            &electron,
            &runtime,
            &data_state,
            &data_legacy,
            &config,
        ] {
            fs::create_dir_all(d).expect("mkdir");
            fs::write(d.join("probe.txt"), "x").expect("write");
        }
        fs::create_dir_all(home.join(".local/bin")).expect("bin dir");
        fs::write(&bin1, "bin").expect("bin1");
        fs::write(&bin2, "bin").expect("bin2");
        ZielPfade {
            home: Some(home),
            systemd_user_dir: None,
            cache_dirs: vec![cache],
            electron_dirs: vec![electron],
            runtime_dirs: vec![runtime],
            data_dirs: vec![data_state, data_legacy],
            config_dirs: vec![config],
            local_bins: vec![bin1, bin2],
            systemctl_aktiv: false,
        }
    }

    #[test]
    fn dry_run_veraendert_keine_dateien() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pfade = test_pfade(tmp.path());
        let args = UninstallArgs {
            keep_config: true,
            dry_run: true,
            yes: true,
            ..Default::default()
        };
        let mut inp = Cursor::new(b"");
        let mut out = Vec::new();
        let code = ausfuehren_mit(&args, &pfade, &mut inp, &mut out).expect("ok");
        assert_eq!(code, 0);
        assert!(pfade.cache_dirs[0].exists());
        assert!(pfade.electron_dirs[0].exists());
        assert!(pfade.config_dirs[0].exists());
    }

    #[test]
    fn keep_config_loescht_nur_cache_und_electron_und_behaelt_config_und_daten() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pfade = test_pfade(tmp.path());
        let args = UninstallArgs {
            keep_config: true,
            yes: true,
            ..Default::default()
        };
        let mut inp = Cursor::new(b"");
        let mut out = Vec::new();
        let code = ausfuehren_mit(&args, &pfade, &mut inp, &mut out).expect("ok");
        assert_eq!(code, 0);
        assert!(!pfade.cache_dirs[0].exists());
        assert!(!pfade.electron_dirs[0].exists());
        assert!(!pfade.runtime_dirs[0].exists());
        assert!(pfade.data_dirs[0].exists());
        assert!(pfade.config_dirs[0].exists());
        assert!(pfade.local_bins[0].exists());
    }

    #[test]
    fn purge_all_schuetzt_externes_wissens_repo() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pfade = test_pfade(tmp.path());
        let wissen = tmp.path().join("kalnor-wissen");
        fs::create_dir_all(&wissen).expect("wissen");
        fs::write(wissen.join("INDEX.md"), "# Wissen").expect("index");

        let args = UninstallArgs {
            purge_all: true,
            yes: true,
            ..Default::default()
        };
        let mut inp = Cursor::new(b"");
        let mut out = Vec::new();
        let code = ausfuehren_mit(&args, &pfade, &mut inp, &mut out).expect("ok");
        assert_eq!(code, 0);
        assert!(!pfade.cache_dirs[0].exists());
        assert!(!pfade.data_dirs[0].exists());
        assert!(!pfade.data_dirs[1].exists());
        assert!(!pfade.config_dirs[0].exists());
        assert!(!pfade.local_bins[0].exists());
        assert!(wissen.join("INDEX.md").exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn purge_all_raeumt_kalnor_schedule_units_und_timer_auf() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut pfade = test_pfade(tmp.path());
        let systemd = tmp.path().join("home/.config/systemd/user");
        let wants = systemd.join("timers.target.wants");
        fs::create_dir_all(&wants).expect("wants");
        for unit in [
            "kalnor-web.service",
            "kalnor-schedule.service",
            "kalnor-schedule.timer",
            "kalnor-schedule-daily.service",
            "kalnor-schedule-daily.timer",
            "unrelated.service",
        ] {
            fs::write(systemd.join(unit), "[Unit]\n").expect("write unit");
        }
        std::os::unix::fs::symlink(
            systemd.join("kalnor-schedule-daily.timer"),
            wants.join("kalnor-schedule-daily.timer"),
        )
        .expect("symlink");
        pfade.systemd_user_dir = Some(systemd.clone());

        let args = UninstallArgs {
            purge_all: true,
            yes: true,
            ..Default::default()
        };
        let mut inp = Cursor::new(b"");
        let mut out = Vec::new();
        let code = ausfuehren_mit(&args, &pfade, &mut inp, &mut out).expect("ok");
        assert_eq!(code, 0);
        for entfernt in [
            "kalnor-web.service",
            "kalnor-schedule.service",
            "kalnor-schedule.timer",
            "kalnor-schedule-daily.service",
            "kalnor-schedule-daily.timer",
        ] {
            assert!(!systemd.join(entfernt).exists(), "{entfernt} blieb");
        }
        assert!(!wants.join("kalnor-schedule-daily.timer").exists());
        assert!(systemd.join("unrelated.service").exists());
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.contains("Removed (user unit):"), "{text}");
    }

    #[test]
    fn yes_ohne_modus_wird_abgelehnt() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pfade = test_pfade(tmp.path());
        let args = UninstallArgs {
            yes: true,
            ..Default::default()
        };
        let mut inp = Cursor::new(b"");
        let mut out = Vec::new();
        let code = ausfuehren_mit(&args, &pfade, &mut inp, &mut out).expect("ok");
        assert_eq!(code, 2);
        assert!(pfade.config_dirs[0].exists());
    }

    #[test]
    fn sicherheitspruefung_verweigert_home_verzeichnis() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).expect("home");
        let mut out = Vec::new();
        let res = entferne_verzeichnis_sicher(&home, Some(&home), "Test", false, &mut out);
        assert!(res.is_err());
        assert!(home.exists());
    }

    #[test]
    fn uninstall_blockiert_purge_bei_neuerer_datenversion_ohne_force() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pfade = test_pfade(tmp.path());
        let neuer = crate::install_state::InstallState {
            schema_version: CURRENT_SCHEMA_VERSION + 1,
            app_version: "9.9.9".to_owned(),
            min_compatible_version: "9.9.9".to_owned(),
            updated_at_unix: 10,
        };
        crate::install_state::speichere_install_state(&pfade.config_dirs[0], &neuer).expect("save");

        let args = UninstallArgs {
            purge_all: true,
            yes: true,
            ..Default::default()
        };
        let mut inp = Cursor::new(b"");
        let mut out = Vec::new();
        let code = ausfuehren_mit(&args, &pfade, &mut inp, &mut out).expect("ok");
        assert_eq!(code, 3);
        assert!(pfade.config_dirs[0].exists());

        let args_force = UninstallArgs {
            purge_all: true,
            yes: true,
            force_version_mismatch: true,
            ..Default::default()
        };
        let mut out2 = Vec::new();
        let code2 = ausfuehren_mit(&args_force, &pfade, &mut inp, &mut out2).expect("ok");
        assert_eq!(code2, 0);
        assert!(!pfade.config_dirs[0].exists());
    }
}
