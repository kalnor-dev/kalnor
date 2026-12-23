use clap::{Args, Parser, Subcommand};

pub use crate::backup_args::BackupArgs;
pub use crate::env_args::{EnvArgs, EnvBefehl};
pub use crate::setup::SetupArgs;
pub use crate::uninstall::UninstallArgs;
pub use crate::usage_args::{UsageArgs, UsageBefehl};
pub use crate::wissen_args::{WissenArgs, WissenBefehl};

pub(crate) const HILFE_OBEN: &str =
    "{about-with-newline}Usage: {usage}\n\nCommands:\n{subcommands}\n\nOptions:\n{options}";
pub(crate) const HILFE_BLATT: &str =
    "Usage: {usage}\n\nArguments:\n{positionals}\n\nOptions:\n{options}";
pub(crate) const HILFE_OPTIONEN: &str = "Usage: {usage}\n\nOptions:\n{options}";

#[derive(Debug, Parser)]
#[command(
    name = "kalnor",
    version,
    about = "Kalnor on Windows: knowledge sources, agent environment, and hooks.",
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
    /// Read, search, and validate approved knowledge sources.
    #[command(name = "knowledge", alias = "wissen")]
    Wissen(WissenArgs),
    /// Manage MCP servers, skills, and inventory.
    Env(EnvArgs),
    /// Verify existing SQLite backups on a local NTFS drive.
    Backup(BackupArgs),
    /// Validate a historical usage archive file.
    Usage(UsageArgs),
    /// Display Claude Code model and rate limits from stdin.
    Statusline,
    /// Check existing local data/config and version compatibility (`--keep`, `--reset`, `--check-only`).
    Setup(SetupArgs),
    /// Remove local Kalnor caches and optionally app data/configuration.
    Uninstall(UninstallArgs),
    /// Run Windows-compatible agent hooks.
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
    /// Emit compact context about approved knowledge sources.
    SessionStart,
    /// Block while Windows guards are unavailable.
    PreToolUse,
}
