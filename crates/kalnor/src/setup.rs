//! Installations-Assistent (`kalnor setup`) zur Prüfung vorhandener lokaler
//! Konfigurationen, App-Daten und Versionskompatibilität.
//!
//! # Invarianten
//! - Externe Wissens-Repositories (`knowledge_root`) und Profil-Repos (`env_dir`)
//!   werden niemals verschoben, überschrieben oder gelöscht.
//! - `--reset` sichert vorhandene Konfigurations-/Datenordner per Umbenennen in
//!   `kalnor-backup-<version>-<unix_ts>` statt destruktiven Löschens.

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::Args;

use crate::fehler::Fehler;
use crate::install_state::{
    CURRENT_APP_VERSION, CURRENT_SCHEMA_VERSION, InstallState, Kompatibilitaet,
    pruefe_kompatibilitaet, speichere_install_state, standard_konfig_und_daten_dir,
};

/// Argumente für `kalnor setup`.
#[derive(Debug, Clone, Args, Default)]
pub struct SetupArgs {
    /// Übernimmt vorhandene Konfiguration und App-Daten und aktualisiert `install-state.json`.
    #[arg(long)]
    pub keep: bool,
    /// Sichert vorhandene Konfiguration/App-Daten als Backup und startet frisch (Wissens-Repo bleibt unberührt).
    #[arg(long)]
    pub reset: bool,
    /// Prüft nur den vorhandenen Datenstand und die Versionskompatibilität ohne Änderungen.
    #[arg(long)]
    pub check_only: bool,
    /// Erlaubt `--keep` auch bei Downgrade / neuerer Datenversion.
    #[arg(long)]
    pub force_downgrade: bool,
}

/// Führt `kalnor setup` aus und liefert den Exitcode.
pub fn ausfuehren(args: SetupArgs) -> Result<i32, Fehler> {
    let (cfg, data) = standard_konfig_und_daten_dir();
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    ausfuehren_mit(
        &args,
        &cfg,
        &data,
        CURRENT_APP_VERSION,
        CURRENT_SCHEMA_VERSION,
        &mut stdin,
        &mut stdout,
    )
}

fn ausfuehren_mit(
    args: &SetupArgs,
    config_dir: &Path,
    data_dir: &Path,
    current_app: &str,
    current_schema: u32,
    eingabe: &mut dyn BufRead,
    ausgabe: &mut dyn Write,
) -> Result<i32, Fehler> {
    if args.keep && args.reset {
        let _ = writeln!(
            ausgabe,
            "Fehler: `--keep` und `--reset` schließen sich gegenseitig aus."
        );
        return Ok(2);
    }

    let kombat = pruefe_kompatibilitaet(config_dir, data_dir, current_app, current_schema)?;
    match &kombat {
        Kompatibilitaet::Neu => {
            let _ = writeln!(
                ausgabe,
                "Status: Neuinstallation (Version {current_app}, Schema {current_schema})."
            );
            if args.check_only {
                return Ok(0);
            }
            let state = neuer_state(current_app, current_schema);
            speichere_install_state(config_dir, &state)?;
            let _ = writeln!(
                ausgabe,
                "Installationsstand gespeichert: {}",
                config_dir.join("install-state.json").display()
            );
            Ok(0)
        }
        Kompatibilitaet::Kompatibel { state } => {
            let _ = writeln!(
                ausgabe,
                "Vorhandene Daten gefunden: Version {} (Schema {}) – kompatibel mit {current_app}.",
                state.app_version, state.schema_version
            );
            handle_existing(
                args,
                &kombat,
                &state.app_version,
                config_dir,
                data_dir,
                current_app,
                current_schema,
                0,
                eingabe,
                ausgabe,
            )
        }
        Kompatibilitaet::Upgrade { state } => {
            let _ = writeln!(
                ausgabe,
                "Vorhandene Daten gefunden: Version {} (Schema {}) – Upgrade auf {current_app} (Schema {current_schema}).",
                state.app_version, state.schema_version
            );
            handle_existing(
                args,
                &kombat,
                &state.app_version,
                config_dir,
                data_dir,
                current_app,
                current_schema,
                0,
                eingabe,
                ausgabe,
            )
        }
        Kompatibilitaet::LegacyUnversioniert => {
            let _ = writeln!(
                ausgabe,
                "Vorhandene unversionierte Bestandsdaten gefunden (ohne install-state.json)."
            );
            handle_existing(
                args,
                &kombat,
                "legacy",
                config_dir,
                data_dir,
                current_app,
                current_schema,
                4,
                eingabe,
                ausgabe,
            )
        }
        Kompatibilitaet::InkompatibelNeuer { state } => {
            let _ = writeln!(
                ausgabe,
                "WARNUNG: Vorhandene Daten stammen von einer neueren Version ({}, Schema {}) als diese Installation ({current_app}, Schema {current_schema}).",
                state.app_version, state.schema_version
            );
            handle_existing(
                args,
                &kombat,
                &state.app_version,
                config_dir,
                data_dir,
                current_app,
                current_schema,
                3,
                eingabe,
                ausgabe,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_existing(
    args: &SetupArgs,
    kombat: &Kompatibilitaet,
    old_ver: &str,
    config_dir: &Path,
    data_dir: &Path,
    current_app: &str,
    current_schema: u32,
    check_exit: i32,
    eingabe: &mut dyn BufRead,
    ausgabe: &mut dyn Write,
) -> Result<i32, Fehler> {
    if args.check_only {
        return Ok(check_exit);
    }

    let ist_downgrade = matches!(kombat, Kompatibilitaet::InkompatibelNeuer { .. });

    let wahl = if args.keep {
        Wahl::Keep
    } else if args.reset {
        Wahl::Reset
    } else {
        frage_wahl(ist_downgrade, eingabe, ausgabe)?
    };

    match wahl {
        Wahl::Cancel => {
            let _ = writeln!(ausgabe, "Setup abgebrochen. Vorhandene Daten unverändert.");
            Ok(0)
        }
        Wahl::Keep => {
            if ist_downgrade && !args.force_downgrade {
                let _ = writeln!(
                    ausgabe,
                    "Abgebrochen: Übernahme von neuerer Datenversion erfordert `--force-downgrade` (oder `--reset` für Backup + Frischstart)."
                );
                return Ok(3);
            }
            let state = neuer_state(current_app, current_schema);
            speichere_install_state(config_dir, &state)?;
            let _ = writeln!(
                ausgabe,
                "Vorhandene Daten übernommen und auf Version {current_app} (Schema {current_schema}) registriert."
            );
            Ok(0)
        }
        Wahl::Reset => {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let sicher_ver: String = old_ver
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            if config_dir.exists() {
                let ziel = backup_pfad(config_dir, &sicher_ver, ts)?;
                fs::rename(config_dir, &ziel).map_err(Fehler::Io)?;
                let _ = writeln!(ausgabe, "  Backup (Konfiguration): {}", ziel.display());
            }
            if data_dir.exists() {
                let ziel = backup_pfad(data_dir, &sicher_ver, ts)?;
                fs::rename(data_dir, &ziel).map_err(Fehler::Io)?;
                let _ = writeln!(ausgabe, "  Backup (App-Daten): {}", ziel.display());
            }
            let state = neuer_state(current_app, current_schema);
            speichere_install_state(config_dir, &state)?;
            let _ = writeln!(
                ausgabe,
                "Frischer Konfigurationsstand ({current_app}) angelegt. Dein Wissens-Repo bleibt unberührt."
            );
            Ok(0)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wahl {
    Keep,
    Reset,
    Cancel,
}

fn frage_wahl(
    ist_downgrade: bool,
    eingabe: &mut dyn BufRead,
    ausgabe: &mut dyn Write,
) -> Result<Wahl, Fehler> {
    let _ = writeln!(
        ausgabe,
        "Wie möchtest du mit den vorhandenen Daten verfahren?"
    );
    if ist_downgrade {
        let _ = writeln!(
            ausgabe,
            "  [1] Trotz Downgrade-Warnung übernehmen\n  [2] Sicherung (Backup) anlegen & frisch starten (Empfohlen)\n  [3] Abbrechen"
        );
        let _ = write!(ausgabe, "Auswahl [2]: ");
    } else {
        let _ = writeln!(
            ausgabe,
            "  [1] Vorhandene Daten übernehmen (Empfohlen)\n  [2] Sicherung (Backup) anlegen & frisch starten\n  [3] Abbrechen"
        );
        let _ = write!(ausgabe, "Auswahl [1]: ");
    }
    let _ = ausgabe.flush();
    let mut zeile = String::new();
    match eingabe.read_line(&mut zeile) {
        Ok(0) => Ok(if ist_downgrade {
            Wahl::Cancel
        } else {
            Wahl::Keep
        }),
        Ok(_) => match zeile.trim() {
            "" => Ok(if ist_downgrade {
                Wahl::Reset
            } else {
                Wahl::Keep
            }),
            "1" => Ok(Wahl::Keep),
            "2" => Ok(Wahl::Reset),
            _ => Ok(Wahl::Cancel),
        },
        Err(err) => Err(Fehler::Io(err)),
    }
}

fn backup_pfad(dir: &Path, ver: &str, ts: u64) -> Result<PathBuf, Fehler> {
    let Some(parent) = dir.parent() else {
        return Err(Fehler::Bedienung(format!(
            "Kann kein Backup-Verzeichnis für {} bestimmen",
            dir.display()
        )));
    };
    let name = dir.file_name().and_then(|s| s.to_str()).unwrap_or("kalnor");
    let mut kandidat = parent.join(format!("{name}-backup-{ver}-{ts}"));
    let mut idx = 1u32;
    while kandidat.exists() {
        kandidat = parent.join(format!("{name}-backup-{ver}-{ts}-{idx}"));
        idx += 1;
    }
    Ok(kandidat)
}

fn neuer_state(app_version: &str, schema_version: u32) -> InstallState {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    InstallState {
        schema_version,
        app_version: app_version.to_owned(),
        min_compatible_version: app_version.to_owned(),
        updated_at_unix: now,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install_state::lade_install_state;
    use std::io::Cursor;

    #[test]
    fn neu_legt_install_state_an() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg = tmp.path().join("cfg/kalnor");
        let data = tmp.path().join("data/kalnor");
        let mut inp = Cursor::new(b"");
        let mut out = Vec::new();
        let code = ausfuehren_mit(
            &SetupArgs::default(),
            &cfg,
            &data,
            "0.1.0",
            1,
            &mut inp,
            &mut out,
        )
        .expect("ok");
        assert_eq!(code, 0);
        let st = lade_install_state(&cfg).expect("load").expect("state");
        assert_eq!(st.app_version, "0.1.0");
        assert_eq!(st.schema_version, 1);
    }

    #[test]
    fn reset_erstellt_backup_und_schuetzt_wissen() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg = tmp.path().join("cfg/kalnor");
        let data = tmp.path().join("data/kalnor");
        let wissen = tmp.path().join("kalnor-wissen");
        fs::create_dir_all(&cfg).expect("cfg");
        fs::create_dir_all(&data).expect("data");
        fs::create_dir_all(&wissen).expect("wissen");
        fs::write(cfg.join("sources.json"), "{\"knowledge_root\":\"x\"}").expect("src");
        fs::write(data.join("ledger.sqlite"), "db").expect("db");
        fs::write(wissen.join("INDEX.md"), "# Wissen").expect("idx");

        let args = SetupArgs {
            reset: true,
            ..Default::default()
        };
        let mut inp = Cursor::new(b"");
        let mut out = Vec::new();
        let code = ausfuehren_mit(&args, &cfg, &data, "0.2.0", 1, &mut inp, &mut out).expect("ok");
        assert_eq!(code, 0);
        assert!(!cfg.join("sources.json").exists());
        assert!(cfg.join("install-state.json").exists());
        assert!(wissen.join("INDEX.md").exists());

        let cfg_backups: Vec<_> = fs::read_dir(tmp.path().join("cfg"))
            .expect("dir")
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("kalnor-backup-")
            })
            .collect();
        assert_eq!(cfg_backups.len(), 1);
    }

    #[test]
    fn downgrade_wird_ohne_force_blockiert_und_mit_force_erlaubt() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg = tmp.path().join("cfg/kalnor");
        let data = tmp.path().join("data/kalnor");
        let neuer = InstallState {
            schema_version: 2,
            app_version: "0.9.0".to_owned(),
            min_compatible_version: "0.9.0".to_owned(),
            updated_at_unix: 10,
        };
        speichere_install_state(&cfg, &neuer).expect("save");

        let args_keep = SetupArgs {
            keep: true,
            ..Default::default()
        };
        let mut inp = Cursor::new(b"");
        let mut out = Vec::new();
        let code =
            ausfuehren_mit(&args_keep, &cfg, &data, "0.1.0", 1, &mut inp, &mut out).expect("ok");
        assert_eq!(code, 3);

        let args_force = SetupArgs {
            keep: true,
            force_downgrade: true,
            ..Default::default()
        };
        let mut out2 = Vec::new();
        let code2 =
            ausfuehren_mit(&args_force, &cfg, &data, "0.1.0", 1, &mut inp, &mut out2).expect("ok");
        assert_eq!(code2, 0);
    }

    #[test]
    fn check_only_liefert_passende_exitcodes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg = tmp.path().join("cfg/kalnor");
        let data = tmp.path().join("data/kalnor");
        let args = SetupArgs {
            check_only: true,
            ..Default::default()
        };
        let mut inp = Cursor::new(b"");
        let mut out = Vec::new();
        assert_eq!(
            ausfuehren_mit(&args, &cfg, &data, "0.1.0", 1, &mut inp, &mut out).expect("ok"),
            0
        );

        fs::create_dir_all(&cfg).expect("mkdir");
        fs::write(cfg.join("sources.json"), "{}").expect("write");
        assert_eq!(
            ausfuehren_mit(&args, &cfg, &data, "0.1.0", 1, &mut inp, &mut out).expect("ok"),
            4
        );
    }
}
