use std::path::PathBuf;

use clap::{Args, Subcommand};

use crate::cli::{HILFE_BLATT, HILFE_OBEN, HILFE_OPTIONEN};

/// Arguments for `kalnor usage`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct UsageArgs {
    #[command(subcommand)]
    pub befehl: UsageBefehl,
}

/// Actions for `kalnor usage`.
#[derive(Debug, Subcommand)]
pub enum UsageBefehl {
    /// Validate an archive file without touching the usage index.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Check(UsageImportArgs),
    /// Import an archive file (format_version 2) into the usage index; replaces rows for the same machine.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    #[cfg_attr(windows, command(hide = true))]
    Import(UsageImportArgs),
    /// List imported machines with date range, row count, and import timestamp.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    #[cfg_attr(windows, command(hide = true))]
    Archive(UsageArchiveArgs),
    /// Remove archive rows for a machine (requires --yes).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    #[cfg_attr(windows, command(hide = true))]
    Forget(UsageForgetArgs),
    /// Sync local usage data with an optional sync folder or Git repository.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    #[cfg_attr(windows, command(hide = true))]
    Sync(UsageSyncArgs),
    /// Import historical usage events from a (backup) ledger.sqlite into the usage archive.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    #[cfg_attr(windows, command(hide = true))]
    ImportLedger(UsageImportLedgerArgs),
}

/// Arguments for `kalnor usage import`.
#[derive(Debug, Args)]
pub struct UsageImportArgs {
    /// Archive file (JSON, at most 64 MiB).
    #[arg(value_name = "FILE")]
    pub datei: PathBuf,
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor usage archive`.
#[derive(Debug, Args)]
pub struct UsageArchiveArgs {
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor usage forget`.
#[derive(Debug, Args)]
pub struct UsageForgetArgs {
    /// Machine name as shown in `usage archive`.
    #[arg(value_name = "MACHINE")]
    pub maschine: String,
    /// Confirm removal.
    #[arg(long)]
    pub yes: bool,
}

/// Arguments for `kalnor usage sync`.
#[derive(Debug, Args)]
pub struct UsageSyncArgs {
    /// Alternate path to the sync folder or repository.
    #[arg(long, value_name = "DIR")]
    pub path: Option<PathBuf>,
    /// Alternate machine identifier.
    #[arg(long, value_name = "ID")]
    pub machine: Option<String>,
    /// Historical `ledger.sqlite` to include in the export.
    #[arg(long, value_name = "FILE")]
    pub from_ledger: Option<PathBuf>,
    /// Skip git pull/commit/push even when `git_sync: true`.
    #[arg(long)]
    pub no_git: bool,
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor usage import-ledger`.
#[derive(Debug, Args)]
pub struct UsageImportLedgerArgs {
    /// Path to historical `ledger.sqlite`.
    #[arg(value_name = "FILE")]
    pub datei: PathBuf,
    /// Machine name in the usage archive.
    #[arg(long, value_name = "ID")]
    pub machine: Option<String>,
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}
