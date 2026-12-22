use clap::{Args, Subcommand};

use crate::cli::HILFE_OPTIONEN;
use crate::cli::{HILFE_BLATT, HILFE_OBEN};

/// Argumente von `kalnor wissen`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct WissenArgs {
    #[command(subcommand)]
    pub befehl: WissenBefehl,
}

/// Unterbefehle von `kalnor wissen`.
#[derive(Debug, Subcommand)]
pub enum WissenBefehl {
    /// Generiert `INDEX.md` aus dem Frontmatter aller freigegebenen Notizen.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Index {
        /// Maschinenlesbare JSON-Ausgabe.
        #[arg(long)]
        json: bool,
    },
    /// Prüft Frontmatter, Wiki-Links, Fristen (`stale_after`), offene Konflikte, Geheimnisse und BOM.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Check {
        /// Zählt auch Drafts als Befund im Exitcode.
        #[arg(long = "include-drafts")]
        include_drafts: bool,
        /// Maschinenlesbare JSON-Ausgabe.
        #[arg(long)]
        json: bool,
    },
    /// Durchsucht alle freigegebenen Notizen (gefiltert durch den Geheimnisfilter).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Search {
        /// Suchbegriffe (alle Wörter müssen vorkommen).
        #[arg(value_name = "QUERY")]
        query: String,
        /// Optional auf einen Scope einschränken (`private`, `work`, `public`).
        #[arg(long, value_name = "SCOPE")]
        scope: Option<String>,
        /// Maximale Trefferzahl (1..=100, Standard 20).
        #[arg(long, default_value_t = 20, value_name = "N")]
        limit: usize,
        /// Maschinenlesbare JSON-Ausgabe.
        #[arg(long)]
        json: bool,
    },
    /// Liest eine einzelne Notiz anhand ihrer Kennung (`<scope>/.../<name>.md`).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Read {
        /// Kennung der Notiz (`<scope>/.../<name>.md`).
        #[arg(value_name = "ID")]
        id: String,
        /// Maschinenlesbare JSON-Ausgabe.
        #[arg(long)]
        json: bool,
    },
}
