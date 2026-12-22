use std::path::PathBuf;

use clap::{Args, Subcommand};

use crate::cli::{HILFE_BLATT, HILFE_OBEN, HILFE_OPTIONEN};

/// Argumente von `kalnor usage`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct UsageArgs {
    #[command(subcommand)]
    pub befehl: UsageBefehl,
}

/// Aktionen von `kalnor usage`.
#[derive(Debug, Subcommand)]
pub enum UsageBefehl {
    /// Prueft eine Archivdatei ohne Zugriff auf den Verbrauchsindex.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Check(UsageImportArgs),
    /// Importiert eine Archivdatei (format_version 2) in den Verbrauchsindex; ersetzt die Zeilen derselben Maschine.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    #[cfg_attr(windows, command(hide = true))]
    Import(UsageImportArgs),
    /// Listet die importierten Maschinen mit Zeitraum, Zeilen und Importzeit.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    #[cfg_attr(windows, command(hide = true))]
    Archive(UsageArchiveArgs),
    /// Entfernt die Archivzeilen einer Maschine (nur mit --yes).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    #[cfg_attr(windows, command(hide = true))]
    Forget(UsageForgetArgs),
    /// Synchronisiert lokale Verbrauchsdaten mit einem optionalen Sync-Ordner oder Git-Repo.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    #[cfg_attr(windows, command(hide = true))]
    Sync(UsageSyncArgs),
    /// Uebernimmt historische Usage-Events aus einer (Backup-)ledger.sqlite ins Verbrauchsarchiv.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    #[cfg_attr(windows, command(hide = true))]
    ImportLedger(UsageImportLedgerArgs),
}

/// Argumente von `kalnor usage import`.
#[derive(Debug, Args)]
pub struct UsageImportArgs {
    /// Archivdatei (JSON, höchstens 64 MiB).
    #[arg(value_name = "FILE")]
    pub datei: PathBuf,
    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor usage archive`.
#[derive(Debug, Args)]
pub struct UsageArchiveArgs {
    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor usage forget`.
#[derive(Debug, Args)]
pub struct UsageForgetArgs {
    /// Name der Maschine, wie in `usage archive`.
    #[arg(value_name = "MACHINE")]
    pub maschine: String,
    /// Bestätigt das Entfernen.
    #[arg(long)]
    pub yes: bool,
}

/// Argumente von `kalnor usage sync`.
#[derive(Debug, Args)]
pub struct UsageSyncArgs {
    /// Abweichender Pfad zum Sync-Ordner/Repo.
    #[arg(long, value_name = "DIR")]
    pub path: Option<PathBuf>,
    /// Abweichende Maschinenkennung.
    #[arg(long, value_name = "ID")]
    pub machine: Option<String>,
    /// Historische `ledger.sqlite`, die mit exportiert wird.
    #[arg(long, value_name = "FILE")]
    pub from_ledger: Option<PathBuf>,
    /// Git-Pull/-Commit/-Push auch bei `git_sync: true` überspringen.
    #[arg(long)]
    pub no_git: bool,
    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor usage import-ledger`.
#[derive(Debug, Args)]
pub struct UsageImportLedgerArgs {
    /// Pfad zur historischen `ledger.sqlite`.
    #[arg(value_name = "FILE")]
    pub datei: PathBuf,
    /// Maschinenname im Verbrauchsarchiv.
    #[arg(long, value_name = "ID")]
    pub machine: Option<String>,
    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}
