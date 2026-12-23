use clap::{Args, Subcommand};

use crate::cli::HILFE_OPTIONEN;
use crate::cli::{HILFE_BLATT, HILFE_OBEN};

/// Arguments for `kalnor knowledge` (alias: `wissen`).
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct WissenArgs {
    /// Auszuführender Wissens-Unterbefehl.
    #[command(subcommand)]
    pub befehl: WissenBefehl,
}

/// Subcommands for `kalnor knowledge`.
#[derive(Debug, Subcommand)]
pub enum WissenBefehl {
    /// Generate `INDEX.md` from frontmatter of all approved notes.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Index {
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
    /// Search all approved notes (filtered through the secret scanner).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Search {
        /// Search terms (all words must match).
        #[arg(value_name = "QUERY")]
        query: String,
        /// Restrict to a scope (`private`, `work`, `public`).
        #[arg(long, value_name = "SCOPE")]
        scope: Option<String>,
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
}
