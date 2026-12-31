use std::path::PathBuf;

use clap::{Args, Subcommand};

use crate::cli::HILFE_OPTIONEN;
use crate::cli::{HILFE_BLATT, HILFE_OBEN};

/// Arguments for `kalnor knowledge` (alias: `wissen`).
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct WissenArgs {
    /// Knowledge subcommand to execute.
    #[command(subcommand)]
    pub befehl: WissenBefehl,
}

/// Subcommands for `kalnor knowledge`.
#[derive(Debug, Subcommand)]
pub enum WissenBefehl {
    /// Generate `INDEX.md` from frontmatter of all approved notes.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Index {
        /// Generate a compact index containing only `compact_types` or `compact: true` notes.
        #[arg(long)]
        compact: bool,
        /// Machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Validate frontmatter, wiki links, `stale_after` dates, open conflicts, secrets, and BOM.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Check {
        /// Include drafts as findings in the exit code.
        #[arg(long = "include-drafts")]
        include_drafts: bool,
        /// Machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Search all approved notes via the local SQLite FTS5 index (secret-filtered).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Search {
        /// Search terms (all words must match).
        #[arg(value_name = "QUERY")]
        query: String,
        /// Restrict to a scope (`private`, `work`, `public`).
        #[arg(long, value_name = "SCOPE")]
        scope: Option<String>,
        /// Restrict to a status (`active`, `draft`, `deprecated`).
        #[arg(long, value_name = "STATUS")]
        status: Option<String>,
        /// Include archived directories and `status: deprecated` notes.
        #[arg(long = "include-archive")]
        include_archive: bool,
        /// Maximum number of matches (1..=100, default 20).
        #[arg(long, default_value_t = 20, value_name = "N")]
        limit: usize,
        /// Machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Read a single note by its identifier (`<scope>/.../<name>.md`).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Read {
        /// Note identifier (`<scope>/.../<name>.md`).
        #[arg(value_name = "ID")]
        id: String,
        /// Machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Install a portable POSIX `sh` pre-commit hook or print a CI workflow template.
    #[command(name = "install-hook", disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    InstallHook {
        /// Target git repository (defaults to the single writable root in `sources.json`).
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,
        /// Overwrite an existing unmanaged `.git/hooks/pre-commit` hook.
        #[arg(long)]
        force: bool,
        /// Print a CI workflow template (`github` or `gitea`) to stdout instead of installing.
        #[arg(long = "print-ci", value_name = "PROVIDER")]
        print_ci: Option<String>,
        /// Machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Run a strictly read-only drift report (stale notes, drafts, conflicts, and `tracks:`).
    #[command(name = "drift-check", disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    DriftCheck {
        /// Report notes whose `stale_after` is within this many days from today.
        #[arg(long = "stale-days", default_value_t = 14, value_name = "DAYS")]
        stale_days: u32,
        /// Restrict to a scope (`private`, `work`, `public`).
        #[arg(long, value_name = "SCOPE")]
        scope: Option<String>,
        /// Machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}
