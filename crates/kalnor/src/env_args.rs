use std::path::PathBuf;

use clap::{Args, Subcommand};

use crate::cli::HILFE_OPTIONEN;

/// Argumente fuer `kalnor env`.
#[derive(Debug, Args)]
#[command(
    help_template = HILFE_OPTIONEN,
    disable_help_flag = true,
    subcommand_help_heading = "Unterbefehle",
    subcommand_value_name = "BEFEHL"
)]
pub struct EnvArgs {
    /// Konkreter Umgebungs-Unterbefehl.
    #[command(subcommand)]
    pub befehl: EnvBefehl,
}

/// Unterbefehle fuer `kalnor env`.
#[derive(Debug, Subcommand)]
pub enum EnvBefehl {
    /// Synchronisiert MCP-Server aus `environment.json` idempotent (add-only).
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Sync(EnvSyncArgs),
    /// Verteilt `AGENTS.md` atomar als echte Datei in die Agenten-Konfigurationen.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Rules(EnvRulesArgs),
    /// Verlinkt Skills (`skills-extern`, `skills`, `skills-claude`) in die Agenten-Ordner.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Skills(EnvDirArgs),
    /// Registriert native `kalnor hook`-Handler und Claude-Baseline idempotent.
    #[cfg_attr(
        windows,
        command(about = "Registriert SessionStart fuer Claude und Codex.")
    )]
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Hooks(EnvHooksArgs),
    /// Prueft Profil, Regeln, Hooks, Skills, Git-Zugriff, Resolver und Inventar.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Check(EnvCheckArgs),
    /// Erfasst den Zustand dieser Maschine unter `KALNOR_DATA/inventory/`.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Inventory(EnvInventoryArgs),
    /// Konfiguriert Git-Identitaeten (`includeIf`, SSH-Alias) oder prueft den Remote-Zugriff.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    GitIdentity(EnvGitIdentityArgs),
    /// Richtet diese Maschine vollstaendig ein (`desktop` oder `server`).
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    #[cfg(not(windows))]
    Bootstrap(EnvBootstrapArgs),
}

/// Gemeinsame `--env-dir`-Option fuer `kalnor env`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvDirArgs {
    /// Abweichender Pfad zum `env/`- oder `ai/`-Ordner.
    #[arg(long, value_name = "DIR")]
    pub env_dir: Option<PathBuf>,
}

/// Argumente fuer `kalnor env sync`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvSyncArgs {
    /// Nur anzeigen, was angelegt wuerde.
    #[arg(long)]
    pub dry_run: bool,
    /// Abweichender Pfad zum `env/`- oder `ai/`-Ordner.
    #[arg(long, value_name = "DIR")]
    pub env_dir: Option<PathBuf>,
}

/// Argumente fuer `kalnor env rules`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvRulesArgs {
    /// Fehlende Ordner anlegen. Unter Linux auch fremde Dateien einmalig sichern.
    #[arg(long)]
    pub bootstrap: bool,
    /// Abweichender Pfad zum `env/`- oder `ai/`-Ordner.
    #[arg(long, value_name = "DIR")]
    pub env_dir: Option<PathBuf>,
}

/// Argumente fuer `kalnor env hooks`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvHooksArgs {
    /// Abweichender Pfad zum `kalnor`-Binary fuer Hook-Befehle.
    #[arg(long, value_name = "PATH")]
    pub binary: Option<PathBuf>,
    /// Pfad zum Wissens-Repo fuer Codex `writable_roots`.
    #[arg(long, value_name = "DIR")]
    pub wissen_repo: Option<PathBuf>,
}

/// Argumente fuer `kalnor env check`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvCheckArgs {
    /// Maschinenlesbare JSON-Ausgabe.
    #[arg(long)]
    pub json: bool,
    /// Abweichender Pfad zum `env/`- oder `ai/`-Ordner.
    #[arg(long, value_name = "DIR")]
    pub env_dir: Option<PathBuf>,
}

/// Argumente fuer `kalnor env inventory`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvInventoryArgs {
    /// Ergebnis nur ausgeben, nicht unter `KALNOR_DATA/inventory/` schreiben.
    #[arg(long = "print")]
    pub print_only: bool,
    /// Abweichender Pfad zum `env/`- oder `ai/`-Ordner.
    #[arg(long, value_name = "DIR")]
    pub env_dir: Option<PathBuf>,
}

/// Argumente fuer `kalnor env git-identity`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvGitIdentityArgs {
    /// Unter Windows die lokalen includeIf-Regeln anzeigen.
    #[cfg(windows)]
    #[arg(long, conflicts_with = "check")]
    pub dry_run: bool,
    /// Lokale Vorschau als maschinenlesbares JSON ausgeben.
    #[cfg(windows)]
    #[arg(long, requires = "dry_run")]
    pub json: bool,
    /// Nur Remote-Zugriff (`git ls-remote`) pruefen, nichts aendern.
    #[arg(long)]
    pub check: bool,
    /// Zu pruefendes Git-Repository (Standard: Repo von `--env-dir`).
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,
    /// Abweichender Pfad zum `env/`- oder `ai/`-Ordner.
    #[arg(long, value_name = "DIR")]
    pub env_dir: Option<PathBuf>,
}

/// Argumente fuer `kalnor env bootstrap`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct EnvBootstrapArgs {
    /// Maschinenprofil (`desktop` oder `server`, Standard: `desktop`).
    #[arg(value_name = "PROFILE")]
    pub profil: Option<String>,
    /// Abweichender Pfad zum `env/`- oder `ai/`-Ordner.
    #[arg(long, value_name = "DIR")]
    pub env_dir: Option<PathBuf>,
}
