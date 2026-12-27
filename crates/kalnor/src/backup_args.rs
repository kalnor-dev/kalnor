use std::path::PathBuf;

use clap::Args;

use crate::cli::HILFE_OPTIONEN;

/// Arguments for `kalnor backup`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct BackupArgs {
    /// Verify checksums, manifest, and restore readability in an isolated copy.
    #[arg(long)]
    pub verify: bool,

    /// Daily backup directory to verify (only with `--verify`; default: newest).
    #[arg(long = "backup-dir", value_name = "DIR", requires = "verify")]
    pub backup_dir: Option<PathBuf>,

    /// Backup root directory (default: `KALNOR_DATA/backups`).
    #[arg(long = "backup-root", value_name = "DIR")]
    pub backup_root: Option<PathBuf>,

    /// Data directory containing `ledger.sqlite` and `extern-usage.sqlite` (default: `KALNOR_DATA`).
    #[arg(long = "state-dir", value_name = "DIR")]
    pub state_dir: Option<PathBuf>,

    /// Number of daily backups to retain (0 = unlimited).
    #[arg(long, default_value_t = 7, value_name = "N")]
    pub keep: usize,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}
