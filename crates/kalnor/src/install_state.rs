//! Versions- und Schemakompatibilität für lokale Kalnor-Konfigurationen und App-Daten.
//!
//! # Invarianten
//! - `install-state.json` und `version.txt` liegen ausschließlich im lokalen
//!   Konfigurationsordner (`KALNOR_CONFIG` bzw. `~/.config/kalnor`), niemals in
//!   einem Wissens-Repo oder Projektverzeichnis.
//! - Keine `unwrap()`/`expect()` außerhalb von `#[cfg(test)]`.

use std::cmp::Ordering;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::fehler::Fehler;

/// Aktuelle Schemaversion der lokalen Kalnor-Konfiguration und App-Daten.
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// Aktuelle Version des Kalnor-Binaries.
pub const CURRENT_APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Persistierter Installations- und Datenstand unter `install-state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallState {
    /// Schemaversion der lokalen Konfiguration und Daten.
    pub schema_version: u32,
    /// Version des installierten Kalnor-Binaries.
    pub app_version: String,
    /// Niedrigste noch kompatible Kalnor-Version.
    pub min_compatible_version: String,
    /// Zeitpunkt der letzten Aktualisierung als Unix-Sekunden.
    pub updated_at_unix: u64,
}

impl InstallState {
    /// Erzeugt einen `InstallState` für die aktuell laufende Kalnor-Version.
    pub fn aktuell() -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            app_version: CURRENT_APP_VERSION.to_owned(),
            min_compatible_version: CURRENT_APP_VERSION.to_owned(),
            updated_at_unix: now,
        }
    }
}

/// Ergebnis der Kompatibilitätsprüfung zwischen lokalem Datenstand und aktueller Version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kompatibilitaet {
    /// Weder Konfigurations- noch Datenordner enthalten relevante Bestandsdaten.
    Neu,
    /// Vorhandener Datenstand passt zum aktuellen Schema und `existing_app <= current_app`.
    Kompatibel {
        /// Geladener Installationsstand.
        state: InstallState,
    },
    /// Vorhandener Datenstand stammt von einer älteren Schemaversion (`existing_schema < current_schema`).
    Upgrade {
        /// Geladener Installationsstand vor dem Upgrade.
        state: InstallState,
    },
    /// Bestandsdaten existieren, aber es liegt noch keine `install-state.json` vor.
    LegacyUnversioniert,
    /// Vorhandener Datenstand ist neuer als das aktuelle Binary (höheres Schema oder höhere SemVer).
    InkompatibelNeuer {
        /// Geladener neuerer Installationsstand.
        state: InstallState,
    },
}

/// Vergleicht zwei SemVer-Strings (`major.minor.patch`, ignoriert optionales `-prerelease`/`+build`).
pub fn vergleiche_semver(a: &str, b: &str) -> Option<Ordering> {
    let parse = |raw: &str| -> Option<(u64, u64, u64)> {
        let basis = raw.trim().split(['-', '+']).next()?;
        let mut teile = basis.split('.');
        let major = teile.next()?.parse::<u64>().ok()?;
        let minor = teile.next()?.parse::<u64>().ok()?;
        let patch = teile.next()?.parse::<u64>().ok()?;
        if teile.next().is_some() {
            return None;
        }
        Some((major, minor, patch))
    };
    Some(parse(a)?.cmp(&parse(b)?))
}

/// Liest `install-state.json` aus `config_dir`, falls vorhanden.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] bei ungültigem JSON oder [`Fehler::Io`] bei Lesefehlern
/// außer `NotFound` zurück.
pub fn lade_install_state(config_dir: &Path) -> Result<Option<InstallState>, Fehler> {
    let pfad = config_dir.join("install-state.json");
    match fs::read_to_string(&pfad) {
        Ok(inhalt) => {
            let state: InstallState = serde_json::from_str(&inhalt)
                .map_err(|err| Fehler::Bedienung(format!("Invalid {} ({err})", pfad.display())))?;
            Ok(Some(state))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(Fehler::Io(err)),
    }
}

/// Schreibt `install-state.json` sowie `version.txt` in `config_dir`.
///
/// # Errors
///
/// Gibt [`Fehler::Io`] bei Verzeichnis- oder Schreibfehlern oder [`Fehler::Bedienung`]
/// bei Serialisierungsfehlern zurück.
pub fn speichere_install_state(config_dir: &Path, state: &InstallState) -> Result<(), Fehler> {
    fs::create_dir_all(config_dir).map_err(Fehler::Io)?;
    let json = serde_json::to_string_pretty(state)
        .map_err(|err| Fehler::Bedienung(format!("Serialization error: {err}")))?;
    fs::write(config_dir.join("install-state.json"), format!("{json}\n")).map_err(Fehler::Io)?;
    fs::write(
        config_dir.join("version.txt"),
        format!("{}\n", state.app_version.trim()),
    )
    .map_err(Fehler::Io)?;
    Ok(())
}

/// Prüft, ob in `config_dir` oder `data_dir` Bestandsdaten existieren und wie sie zur
/// aktuellen Version (`current_app`, `current_schema`) stehen.
///
/// # Errors
///
/// Gibt Fehler aus [`lade_install_state`] oder [`Fehler::Io`] beim Prüfen der
/// Bestandsdaten zurück.
pub fn pruefe_kompatibilitaet(
    config_dir: &Path,
    data_dir: &Path,
    current_app: &str,
    current_schema: u32,
) -> Result<Kompatibilitaet, Fehler> {
    if let Some(state) = lade_install_state(config_dir)? {
        if state.schema_version > current_schema {
            return Ok(Kompatibilitaet::InkompatibelNeuer { state });
        }
        if state.schema_version < current_schema {
            return Ok(Kompatibilitaet::Upgrade { state });
        }
        if vergleiche_semver(&state.app_version, current_app) == Some(Ordering::Greater) {
            return Ok(Kompatibilitaet::InkompatibelNeuer { state });
        }
        return Ok(Kompatibilitaet::Kompatibel { state });
    }

    if hat_relevante_dateien(config_dir) || hat_relevante_dateien(data_dir) {
        return Ok(Kompatibilitaet::LegacyUnversioniert);
    }
    Ok(Kompatibilitaet::Neu)
}

/// Liefert den primären Konfigurations- und Datenordner für das aktuelle System.
pub fn standard_konfig_und_daten_dir() -> (PathBuf, PathBuf) {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    #[cfg(target_os = "windows")]
    let (cfg, data) = {
        let cfg = std::env::var_os("KALNOR_CONFIG")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("kalnor")))
            .unwrap_or_else(|| home.join(".config").join("kalnor"));
        let data = std::env::var_os("KALNOR_DATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("LOCALAPPDATA")
                    .filter(|v| !v.is_empty())
                    .map(|p| PathBuf::from(p).join("kalnor"))
            })
            .unwrap_or_else(|| home.join(".local/state/kalnor"));
        (cfg, data)
    };

    #[cfg(target_os = "macos")]
    let (cfg, data) = {
        let cfg = std::env::var_os("KALNOR_CONFIG")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config/kalnor"));
        let data = std::env::var_os("KALNOR_DATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("Library/Application Support/kalnor"));
        (cfg, data)
    };

    #[cfg(target_os = "linux")]
    let (cfg, data) = linux_konfig_und_daten_dir(
        &home,
        std::env::var_os("KALNOR_CONFIG").as_deref(),
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("KALNOR_DATA").as_deref(),
        std::env::var_os("XDG_STATE_HOME").as_deref(),
    );

    (cfg, data)
}

#[cfg(target_os = "linux")]
fn linux_konfig_und_daten_dir(
    home: &Path,
    kalnor_config: Option<&std::ffi::OsStr>,
    xdg_config_home: Option<&std::ffi::OsStr>,
    kalnor_data: Option<&std::ffi::OsStr>,
    xdg_state_home: Option<&std::ffi::OsStr>,
) -> (PathBuf, PathBuf) {
    let cfg = kalnor_config
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            xdg_config_home
                .filter(|v| !v.is_empty())
                .map(|p| PathBuf::from(p).join("kalnor"))
        })
        .unwrap_or_else(|| home.join(".config/kalnor"));
    let data = kalnor_data
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            xdg_state_home
                .filter(|v| !v.is_empty())
                .map(|p| PathBuf::from(p).join("kalnor"))
        })
        .unwrap_or_else(|| home.join(".local/state/kalnor"));
    (cfg, data)
}

fn hat_relevante_dateien(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s != "install-state.json" && s != "version.txt" {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vergleiche_semver_korrekt() {
        assert_eq!(vergleiche_semver("0.1.0", "0.1.0"), Some(Ordering::Equal));
        assert_eq!(vergleiche_semver("0.1.0", "0.2.0"), Some(Ordering::Less));
        assert_eq!(vergleiche_semver("0.2.0", "0.1.9"), Some(Ordering::Greater));
        assert_eq!(
            vergleiche_semver("1.0.0-rc.1", "0.9.9"),
            Some(Ordering::Greater)
        );
        assert_eq!(vergleiche_semver("ungueltig", "0.1.0"), None);
    }

    #[test]
    fn speichere_und_lade_roundtrip() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg = tmp.path().join("kalnor");
        let state = InstallState {
            schema_version: 1,
            app_version: "0.1.0".to_owned(),
            min_compatible_version: "0.1.0".to_owned(),
            updated_at_unix: 123456,
        };
        speichere_install_state(&cfg, &state).expect("save");
        assert_eq!(
            fs::read_to_string(cfg.join("version.txt")).expect("ver"),
            "0.1.0\n"
        );
        assert_eq!(lade_install_state(&cfg).expect("load"), Some(state));
    }

    #[test]
    fn pruefe_kompatibilitaet_deckt_alle_faelle_ab() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg = tmp.path().join("cfg/kalnor");
        let data = tmp.path().join("data/kalnor");

        assert_eq!(
            pruefe_kompatibilitaet(&cfg, &data, "0.1.0", 1).expect("neu"),
            Kompatibilitaet::Neu
        );

        fs::create_dir_all(&cfg).expect("mkdir");
        fs::write(cfg.join("sources.json"), "{}").expect("write");
        assert_eq!(
            pruefe_kompatibilitaet(&cfg, &data, "0.1.0", 1).expect("legacy"),
            Kompatibilitaet::LegacyUnversioniert
        );

        let kompatibel = InstallState {
            schema_version: 1,
            app_version: "0.1.0".to_owned(),
            min_compatible_version: "0.1.0".to_owned(),
            updated_at_unix: 1,
        };
        speichere_install_state(&cfg, &kompatibel).expect("save");
        assert!(matches!(
            pruefe_kompatibilitaet(&cfg, &data, "0.2.0", 1).expect("kompatibel"),
            Kompatibilitaet::Kompatibel { .. }
        ));

        let upgrade = InstallState {
            schema_version: 1,
            ..kompatibel.clone()
        };
        speichere_install_state(&cfg, &upgrade).expect("save");
        assert!(matches!(
            pruefe_kompatibilitaet(&cfg, &data, "0.2.0", 2).expect("upgrade"),
            Kompatibilitaet::Upgrade { .. }
        ));

        let neuer_app = InstallState {
            schema_version: 1,
            app_version: "0.9.0".to_owned(),
            min_compatible_version: "0.9.0".to_owned(),
            updated_at_unix: 1,
        };
        speichere_install_state(&cfg, &neuer_app).expect("save");
        assert!(matches!(
            pruefe_kompatibilitaet(&cfg, &data, "0.1.0", 1).expect("inkompatibel app"),
            Kompatibilitaet::InkompatibelNeuer { .. }
        ));

        let neuer_schema = InstallState {
            schema_version: 3,
            app_version: "0.1.0".to_owned(),
            min_compatible_version: "0.1.0".to_owned(),
            updated_at_unix: 1,
        };
        speichere_install_state(&cfg, &neuer_schema).expect("save");
        assert!(matches!(
            pruefe_kompatibilitaet(&cfg, &data, "0.1.0", 1).expect("inkompatibel schema"),
            Kompatibilitaet::InkompatibelNeuer { .. }
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_standard_datenordner_nutzt_local_state_kalnor() {
        use std::ffi::OsStr;
        let home = Path::new("/home/tester");
        let (cfg, data) = linux_konfig_und_daten_dir(home, None, None, None, None);
        assert_eq!(cfg, PathBuf::from("/home/tester/.config/kalnor"));
        assert_eq!(data, PathBuf::from("/home/tester/.local/state/kalnor"));

        let (cfg_xdg, data_xdg) = linux_konfig_und_daten_dir(
            home,
            None,
            Some(OsStr::new("/xdg/cfg")),
            None,
            Some(OsStr::new("/xdg/state")),
        );
        assert_eq!(cfg_xdg, PathBuf::from("/xdg/cfg/kalnor"));
        assert_eq!(data_xdg, PathBuf::from("/xdg/state/kalnor"));

        let (cfg_ov, data_ov) = linux_konfig_und_daten_dir(
            home,
            Some(OsStr::new("/custom/c")),
            Some(OsStr::new("/xdg/cfg")),
            Some(OsStr::new("/custom/d")),
            Some(OsStr::new("/xdg/state")),
        );
        assert_eq!(cfg_ov, PathBuf::from("/custom/c"));
        assert_eq!(data_ov, PathBuf::from("/custom/d"));
    }
}
