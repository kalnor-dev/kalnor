use std::path::PathBuf;

use clap::{Args, Subcommand};

use crate::cli::HILFE_OPTIONEN;

/// Arguments for `kalnor env`.
#[derive(Debug, Args)]
#[command(
    help_template = HILFE_OPTIONEN,
    disable_help_flag = true,
    subcommand_help_heading = "Subcommands",
    subcommand_value_name = "COMMAND"
)]
pub struct EnvArgs {
    /// Environment subcommand to run.
    #[command(subcommand)]
    pub befehl: EnvBefehl,
}

/// Subcommands for `kalnor env`.
#[derive(Debug, Subcommand)]
pub enum EnvBefehl {
    /// Synchronize MCP servers from `environment.json` idempotently (add-only).
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Sync(EnvSyncArgs),
    /// Distribute `AGENTS.md` atomically as a regular file into agent configurations.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Rules(EnvRulesArgs),
    /// Link skills (`skills-extern`, `skills`, `skills-claude`) into agent directories.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Skills(EnvDirArgs),
    /// Register native `kalnor hook` handlers and Claude baseline idempotently.
    #[cfg_attr(
        windows,
        command(about = "Register SessionStart for Claude and Codex.")
    )]
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Hooks(EnvHooksArgs),
    /// Check profile, rules, hooks, skills, Git access, resolver, and inventory.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Check(EnvCheckArgs),
    /// Record this machine's state under `KALNOR_DATA/inventory/`.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Inventory(EnvInventoryArgs),
    /// Configure Git identities (`includeIf`, SSH alias) or verify remote access.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    GitIdentity(EnvGitIdentityArgs),
    /// Fully set up this machine (`desktop` or `server`).
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    #[cfg(not(windows))]
    Bootstrap(EnvBootstrapArgs),
}

/// Shared `--env-dir` option for `kalnor env`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvDirArgs {
    /// Alternate path to the `env/` or `ai/` directory.
    #[arg(long, value_name = "DIR")]
    pub env_dir: Option<PathBuf>,
}

/// Arguments for `kalnor env sync`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvSyncArgs {
    /// Show only what would be created or updated.
    #[arg(long)]
    pub dry_run: bool,
    /// Alternate path to the `env/` or `ai/` directory.
    #[arg(long, value_name = "DIR")]
    pub env_dir: Option<PathBuf>,
}

/// Arguments for `kalnor env rules`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvRulesArgs {
    /// Create missing directories. On Linux, also back up foreign files once.
    #[arg(long)]
    pub bootstrap: bool,
    /// Alternate path to the `env/` or `ai/` directory.
    #[arg(long, value_name = "DIR")]
    pub env_dir: Option<PathBuf>,
}

/// Arguments for `kalnor env hooks`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvHooksArgs {
    /// Alternate path to the `kalnor` binary for hook commands.
    #[arg(long, value_name = "PATH")]
    pub binary: Option<PathBuf>,
    /// Path to the knowledge repository for Codex `writable_roots`.
    #[arg(long, value_name = "DIR")]
    pub wissen_repo: Option<PathBuf>,
}

/// Arguments for `kalnor env check`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvCheckArgs {
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
    /// Alternate path to the `env/` or `ai/` directory.
    #[arg(long, value_name = "DIR")]
    pub env_dir: Option<PathBuf>,
}

/// Arguments for `kalnor env inventory`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvInventoryArgs {
    /// Print the result only without writing under `KALNOR_DATA/inventory/`.
    #[arg(long = "print")]
    pub print_only: bool,
    /// Alternate path to the `env/` or `ai/` directory.
    #[arg(long, value_name = "DIR")]
    pub env_dir: Option<PathBuf>,
}

/// Arguments for `kalnor env git-identity`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvGitIdentityArgs {
    /// On Windows, display the local `includeIf` rules without modifying anything.
    #[cfg(windows)]
    #[arg(long, conflicts_with = "check")]
    pub dry_run: bool,
    /// Output the local preview as machine-readable JSON.
    #[cfg(windows)]
    #[arg(long, requires = "dry_run")]
    pub json: bool,
    /// Check remote access (`git ls-remote`) only without modifying anything.
    #[arg(long)]
    pub check: bool,
    /// Git repository to check (default: repository containing `--env-dir`).
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,
    /// Alternate path to the `env/` or `ai/` directory.
    #[arg(long, value_name = "DIR")]
    pub env_dir: Option<PathBuf>,
}

/// Arguments for `kalnor env bootstrap`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvBootstrapArgs {
    /// Machine profile (`desktop` or `server`, default: `desktop`).
    #[arg(value_name = "PROFILE")]
    pub profil: Option<String>,
    /// Alternate path to the `env/` or `ai/` directory.
    #[arg(long, value_name = "DIR")]
    pub env_dir: Option<PathBuf>,
}
