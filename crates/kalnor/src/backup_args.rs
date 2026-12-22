use std::path::PathBuf;

use clap::Args;

use crate::cli::HILFE_OPTIONEN;

/// Argumente von `kalnor backup`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct BackupArgs {
    /// Prüft Prüfsummen, Manifest und Restore-Lesbarkeit in einer isolierten Kopie.
    #[arg(long)]
    pub verify: bool,

    /// Zu prüfender Tagesordner der Sicherung (nur mit `--verify`; Standard: jüngster).
    #[arg(long = "backup-dir", value_name = "DIR", requires = "verify")]
    pub backup_dir: Option<PathBuf>,

    /// Wurzelordner der Sicherungen (Standard: `KALNOR_DATA/backups`).
    #[arg(long = "backup-root", value_name = "DIR")]
    pub backup_root: Option<PathBuf>,

    /// Datenordner mit `ledger.sqlite` und `extern-usage.sqlite` (Standard: `KALNOR_DATA`).
    #[arg(long = "state-dir", value_name = "DIR")]
    pub state_dir: Option<PathBuf>,

    /// Anzahl aufbewahrter Tagesordner (0 = unbegrenzt).
    #[arg(long, default_value_t = 7, value_name = "N")]
    pub keep: usize,

    /// Maschinenlesbare JSON-Ausgabe.
    #[arg(long)]
    pub json: bool,
}
