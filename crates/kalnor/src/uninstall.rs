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

/// Argumente für `kalnor uninstall`.
#[derive(Debug, Clone, Args, Default)]
pub struct UninstallArgs {
    /// Entfernt nur Dienste, Caches, Electron-Profil und Laufzeitdateien; behält Konfiguration und App-Daten.
    #[arg(long)]
    pub keep_config: bool,
    /// Entfernt zusätzlich App-Daten (Ledger, Sitzungen, Worktrees, Logs).
    #[arg(long)]
    pub purge_data: bool,
    /// Entfernt zusätzlich Konfiguration und Geheimnisse (`~/.config/kalnor`).
    #[arg(long)]
    pub purge_config: bool,
    /// Entfernt Dienste, Caches, Electron-Profil, App-Daten und Konfiguration (lässt Wissens-Repo unberührt).
    #[arg(long)]
    pub purge_all: bool,
    /// Zeigt nur an, was entfernt würde, ohne Änderungen vorzunehmen.
    #[arg(long)]
    pub dry_run: bool,
    /// Bestätigt ohne Rückfrage (erfordert ein Modus-Flag wie `--keep-config` oder `--purge-all`).
    #[arg(long)]
    pub yes: bool,
    /// Erlaubt `--purge-*` auch dann, wenn die gespeicherten Daten von einer neueren Version stammen.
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
pub fn ausfuehren(args: UninstallArgs) -> Result<i32, Fehler> {
    let pfade = ermittle_zielpfade();
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    ausfuehren_mit(&args, &pfade, &mut stdin, &mut stdout)
}

fn ausfuehren_mit(
    args: &UninstallArgs,
    pfade: &ZielPfade,
    eingabe: &mut dyn BufRead,
    ausgabe: &mut dyn Write,
) -> Result<i32, Fehler> {
    let kombat = pruefe_uninstall_kompatibilitaet(pfade)?;
    match &kombat {
        Kompatibilitaet::Neu => {
            let _ = writeln!(
                ausgabe,
                "Uninstall-Version: {CURRENT_APP_VERSION} | Datenstand: keine Bestandsdaten."
            );
        }
        Kompatibilitaet::Kompatibel { state } => {
            let _ = writeln!(
                ausgabe,
                "Uninstall-Version: {CURRENT_APP_VERSION} | Datenstand: {} (Schema {})",
                state.app_version, state.schema_version
            );
        }
        Kompatibilitaet::Upgrade { state } => {
            let _ = writeln!(
                ausgabe,
                "Uninstall-Version: {CURRENT_APP_VERSION} | Datenstand: {} (älteres Schema {})",
                state.app_version, state.schema_version
            );
        }
        Kompatibilitaet::LegacyUnversioniert => {
            let _ = writeln!(
                ausgabe,
                "Uninstall-Version: {CURRENT_APP_VERSION} | Datenstand: unversionierte Bestandsdaten"
            );
        }
        Kompatibilitaet::InkompatibelNeuer { state } => {
            let _ = writeln!(
                ausgabe,
                "WARNUNG: Uninstall-Version ({CURRENT_APP_VERSION}, Schema {CURRENT_SCHEMA_VERSION}) ist älter als der Datenstand ({}, Schema {})!",
                state.app_version, state.schema_version
            );
        }
    }

    let plan = match bestimme_plan(args, eingabe, ausgabe) {
        Ok(Some(p)) => p,
        Ok(None) => {
            let _ = writeln!(
                ausgabe,
                "Deinstallation abgebrochen. Nichts wurde verändert."
            );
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
            "Abgebrochen: Datenstand stammt von einer neueren Version. Verwende `--force-version-mismatch`, um Daten/Konfiguration trotzdem zu löschen."
        );
        return Ok(3);
    }

    if args.dry_run {
        let _ = writeln!(
            ausgabe,
            "Trockenlauf (--dry-run) – keine Dateien werden gelöscht:"
        );
    }

    #[cfg(target_os = "linux")]
    bereinige_systemd_dienste(pfade, args.dry_run, ausgabe);

    for dir in &pfade.cache_dirs {
        entferne_verzeichnis_sicher(dir, pfade.home.as_deref(), "Cache", args.dry_run, ausgabe)?;
    }
    for dir in &pfade.electron_dirs {
        entferne_verzeichnis_sicher(
            dir,
            pfade.home.as_deref(),
            "Desktop-Profil",
            args.dry_run,
            ausgabe,
        )?;
    }
    for dir in &pfade.runtime_dirs {
        entferne_verzeichnis_sicher(
            dir,
            pfade.home.as_deref(),
            "Laufzeitordner",
            args.dry_run,
            ausgabe,
        )?;
    }

    if plan.entferne_daten {
        for dir in &pfade.data_dirs {
            entferne_verzeichnis_sicher(
                dir,
                pfade.home.as_deref(),
                "App-Daten",
                args.dry_run,
                ausgabe,
            )?;
        }
    } else {
        let _ = writeln!(ausgabe, "App-Daten bleiben erhalten.");
    }

    if plan.entferne_konfig {
        for dir in &pfade.config_dirs {
            entferne_verzeichnis_sicher(
                dir,
                pfade.home.as_deref(),
                "Konfiguration & Geheimnisse",
                args.dry_run,
                ausgabe,
            )?;
        }
    } else {
        let _ = writeln!(ausgabe, "Konfiguration & Geheimnisse bleiben erhalten.");
    }

    if plan.entferne_lokale_bins {
        for bin in &pfade.local_bins {
            entferne_datei_sicher(bin, "Lokale Binary", args.dry_run, ausgabe)?;
        }
    }

    let _ = writeln!(
        ausgabe,
        "\nHinweis: Dein Wissens-Repo und externe Profil-Ordner (env_dir) wurden nicht angerührt."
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
        .first()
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
        return Err(
            "Fehler: `--keep-config` kann nicht mit `--purge-*` kombiniert werden.".to_owned(),
        );
    }

    if args.yes && !explizit_gesetztes_ziel {
        return Err(
            "Fehler: `--yes` erfordert ein explizites Modus-Flag (`--keep-config`, `--purge-data`, `--purge-config` oder `--purge-all`).".to_owned(),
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
        "Kalnor-Deinstallation (dein Wissens-Repo bleibt in jedem Fall unberührt)."
    );
    let _ = writeln!(
        ausgabe,
        "Dienste, Caches und das Desktop-Profil werden immer bereinigt."
    );
    if !frage_ja_nein(eingabe, ausgabe, "Fortfahren?", true)? {
        return Ok(None);
    }
    let entferne_daten = frage_ja_nein(
        eingabe,
        ausgabe,
        "App-Daten (Ledger, Gespräche, Worktrees, Logs) ebenfalls entfernen?",
        false,
    )?;
    let entferne_konfig = frage_ja_nein(
        eingabe,
        ausgabe,
        "Konfiguration & Geheimnisse (sources.json, secrets/, environment.json) ebenfalls entfernen?",
        false,
    )?;
    let entferne_lokale_bins = frage_ja_nein(
        eingabe,
        ausgabe,
        "Lokale Cargo-Binaries in ~/.local/bin (falls vorhanden) ebenfalls entfernen?",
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
    let hinweis = if standard_ja { "[J/n]" } else { "[j/N]" };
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
                Ok(matches!(norm.as_str(), "j" | "ja" | "y" | "yes"))
            }
        }
        Err(err) => Err(format!("Eingabefehler: {err}")),
    }
}

#[cfg(target_os = "linux")]
fn bereinige_systemd_dienste(pfade: &ZielPfade, dry_run: bool, ausgabe: &mut dyn Write) {
    let units = [
        "kalnor-web.service",
        "kalnor-tray.service",
        "kalnor-tray-login.service",
    ];
    if pfade.systemctl_aktiv {
        for unit in units {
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
        for unit in units {
            let path = dir.join(unit);
            if path.exists() {
                if dry_run {
                    let _ = writeln!(
                        ausgabe,
                        "  [dry-run] Entferne User-Unit: {}",
                        path.display()
                    );
                } else if fs::remove_file(&path).is_ok() {
                    let _ = writeln!(ausgabe, "  Entfernt (User-Unit): {}", path.display());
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
            "Sicherheitsabbruch: Zielpfad für {label} ist ungültig ({})",
            pfad.display()
        )));
    }
    if dry_run {
        let _ = writeln!(ausgabe, "  [dry-run] Entferne {label}: {}", pfad.display());
        return Ok(());
    }
    if meta.file_type().is_symlink() || meta.is_file() {
        fs::remove_file(pfad).map_err(Fehler::Io)?;
    } else if meta.is_dir() {
        fs::remove_dir_all(pfad).map_err(Fehler::Io)?;
    }
    let _ = writeln!(ausgabe, "  Entfernt ({label}): {}", pfad.display());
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
        let _ = writeln!(ausgabe, "  [dry-run] Entferne {label}: {}", pfad.display());
        return Ok(());
    }
    fs::remove_file(pfad).map_err(Fehler::Io)?;
    let _ = writeln!(ausgabe, "  Entfernt ({label}): {}", pfad.display());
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
        if let Some(xdg_cache) = std::env::var_os("XDG_CACHE_HOME") {
            cache_dirs.push(PathBuf::from(xdg_cache).join("kalnor"));
        } else if let Some(h) = &home {
            cache_dirs.push(h.join(".cache").join("kalnor"));
        }
        if let Some(xdg_cfg) = std::env::var_os("XDG_CONFIG_HOME") {
            electron_dirs.push(PathBuf::from(&xdg_cfg).join("Kalnor"));
        } else if let Some(h) = &home {
            electron_dirs.push(h.join(".config").join("Kalnor"));
        }
        if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR") {
            runtime_dirs.push(PathBuf::from(rt).join("kalnor"));
        }
        if let Some(d) = std::env::var_os("KALNOR_DATA") {
            data_dirs.push(PathBuf::from(d));
        } else if let Some(xdg_data) = std::env::var_os("XDG_DATA_HOME") {
            data_dirs.push(PathBuf::from(xdg_data).join("kalnor"));
        } else if let Some(h) = &home {
            data_dirs.push(h.join(".local/share/kalnor"));
        }
        if let Some(c) = std::env::var_os("KALNOR_CONFIG") {
            config_dirs.push(PathBuf::from(c));
        } else if let Some(xdg_cfg) = std::env::var_os("XDG_CONFIG_HOME") {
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

    let systemd_user_dir = home.as_ref().map(|h| h.join(".config/systemd/user"));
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
            let _ = writeln!(
                ausgabe,
                "Paket unter Arch entfernen: sudo pacman -Rns kalnor"
            );
        } else if Path::new("/etc/debian_version").exists() {
            let _ = writeln!(
                ausgabe,
                "Paket unter Debian/Ubuntu entfernen: sudo apt purge kalnor"
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = writeln!(
            ausgabe,
            "Desktop-App unter macOS entfernen: /Applications/Kalnor.app in den Papierkorb verschieben."
        );
    }
    #[cfg(target_os = "windows")]
    {
        let _ = writeln!(
            ausgabe,
            "Desktop-App unter Windows entfernen: Einstellungen -> Apps -> Installierte Apps -> Kalnor -> Deinstallieren."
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
        let data = home.join(".local/share/kalnor");
        let config = home.join(".config/kalnor");
        let bin1 = home.join(".local/bin/kalnor");
        let bin2 = home.join(".local/bin/fakellama");
        for d in [&cache, &electron, &runtime, &data, &config] {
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
            data_dirs: vec![data],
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
        assert!(!pfade.config_dirs[0].exists());
        assert!(!pfade.local_bins[0].exists());
        assert!(wissen.join("INDEX.md").exists());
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
