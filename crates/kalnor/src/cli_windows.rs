use clap::{Args, Parser, Subcommand};

pub use crate::backup_args::BackupArgs;
pub use crate::env_args::{EnvArgs, EnvBefehl};
pub use crate::setup::SetupArgs;
pub use crate::uninstall::UninstallArgs;
pub use crate::usage_args::{UsageArgs, UsageBefehl};
pub use crate::wissen_args::{WissenArgs, WissenBefehl};

pub(crate) const HILFE_OBEN: &str =
    "{about-with-newline}Nutzung: {usage}\n\nBefehle:\n{subcommands}\n\nOptionen:\n{options}";
pub(crate) const HILFE_BLATT: &str =
    "Nutzung: {usage}\n\nArgumente:\n{positionals}\n\nOptionen:\n{options}";
pub(crate) const HILFE_OPTIONEN: &str = "Nutzung: {usage}\n\nOptionen:\n{options}";

#[derive(Debug, Parser)]
#[command(
    name = "kalnor",
    version,
    about = "Kalnor unter Windows: Wissensquellen, Agenten-Umgebung und Hooks.",
    help_template = HILFE_OBEN,
    disable_help_subcommand = true,
    disable_help_flag = true
)]
pub struct Cli {
    #[arg(short = 'h', long, global = true, action = clap::ArgAction::Help)]
    pub help: Option<bool>,
    #[command(subcommand)]
    pub befehl: Befehl,
}

#[derive(Debug, Subcommand)]
pub enum Befehl {
    /// Liest, durchsucht und prüft freigegebene Wissensquellen.
    Wissen(WissenArgs),
    /// Verwaltet MCP-Server, Skills und Inventar.
    Env(EnvArgs),
    /// Prüft vorhandene SQLite-Sicherungen auf einem lokalen NTFS-Laufwerk.
    Backup(BackupArgs),
    /// Prueft eine historische Usage-Archivdatei.
    Usage(UsageArgs),
    /// Zeigt Claude Codes Modell und Rate-Limits aus stdin.
    Statusline,
    /// Prüft vorhandene lokale Daten/Konfiguration und Versionskompatibilität (`--keep`, `--reset`, `--check-only`).
    Setup(SetupArgs),
    /// Entfernt lokale Kalnor-Caches und optional App-Daten/Konfiguration.
    Uninstall(UninstallArgs),
    /// Fuehrt unter Windows verfuegbare Agenten-Hooks aus.
    #[command(subcommand)]
    Hook(HookBefehl),
    #[command(hide = true)]
    Changes(ArbeitskopieArgs),
    #[command(hide = true)]
    Apply(ArbeitskopieArgs),
    #[command(hide = true)]
    Discard(ArbeitskopieArgs),
}

#[derive(Debug, Args)]
pub struct ArbeitskopieArgs {
    #[arg(allow_hyphen_values = true, trailing_var_arg = true)]
    argumente: Vec<std::ffi::OsString>,
}

#[derive(Debug, Subcommand)]
pub enum HookBefehl {
    /// Gibt kompakten Kontext zu freigegebenen Wissensquellen aus.
    SessionStart,
    /// Blockiert, solange die Windows-Guards nicht verfuegbar sind.
    PreToolUse,
}
