//! Kommandozeilen-Definitionen mit clap derive.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

pub use crate::setup::SetupArgs;
pub use crate::uninstall::UninstallArgs;

/// Exit codes documented in `--help`.
const EXITCODES: &str = "\
Exit codes:
  0  Success; for `run`: the run finished `succeeded`. For `selftest`: all checks passed.
  1  Error; for `run`: the run did not finish `succeeded`. Also storage or process errors. For `selftest`: failed.
  2  Usage error: invalid or missing arguments.
  3  Rejected by confidentiality check (e.g. `--class local` with claude).
  4  `apply`: unconfirmed conflicts.
  5  `apply`/`discard`: workcopy locked; `settings apply`, `local add`/`remove`: write lock held.
  6  `apply --state`, `settings apply`: state changed.
";

const HILFE_EINSTIEG: &str = "\
{about-with-newline}\
Usage: {usage}

Quick start:
  Chat and models      kalnor chat            kalnor models
  Runs and history     kalnor run --help      kalnor status
  Review changes       kalnor changes --help  kalnor files --help
  Configuration        kalnor settings        kalnor quota

Running `kalnor` without arguments opens the terminal chat.
Use `kalnor COMMAND --help` to view options for a command.

Commands:
{subcommands}

Options:
{options}

{after-help}";

/// Top-level help template: commands and options.
pub(crate) const HILFE_OBEN: &str = "\
{before-help}{about-with-newline}\
Usage: {usage}\n\
\n\
Commands:\n{subcommands}\n\
\n\
Options:\n{options}\n\
\n\
{after-help}";

/// Subcommand help template with positional arguments.
pub(crate) const HILFE_BLATT: &str = "\
{before-help}{about-with-newline}\
Usage: {usage}\n\
\n\
Arguments:\n{positionals}\n\
\n\
Options:\n{options}\n\
\n\
{after-help}";

/// Subcommand help template without positional arguments.
pub(crate) const HILFE_OPTIONEN: &str = "\
{before-help}{about-with-newline}\
Usage: {usage}\n\
\n\
Options:\n{options}\n\
\n\
{after-help}";

/// kalnor: thin, deterministic core. Single binary, Linux first.
#[derive(Debug, Parser)]
#[command(
    name = "kalnor",
    version,
    about = "Kalnor · AI conversations, task chains, and local tools",
    help_template = HILFE_EINSTIEG,
    disable_help_subcommand = true,
    disable_help_flag = true,
    disable_version_flag = true,
    subcommand_value_name = "COMMAND",
    after_help = EXITCODES
)]
pub struct Cli {
    /// Show help information.
    #[arg(short = 'h', long, global = true, action = clap::ArgAction::Help)]
    pub help: Option<bool>,
    /// Show version information.
    #[arg(short = 'V', long, action = clap::ArgAction::Version)]
    pub version: Option<bool>,
    /// Selected top-level CLI subcommand.
    #[command(subcommand)]
    pub befehl: Befehl,
}

/// Top-level CLI subcommands.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum Befehl {
    /// List MCP servers and skills from the registry.
    #[command(name = "catalog")]
    Katalog(KatalogArgs),
    /// Start a run via claude, codex, agy, or the provider adapter.
    Run(RunArgs),
    /// Start the local web workspace (127.0.0.1 only).
    Web(WebArgs),
    /// Task chains: plan, implement, verify, and review across multiple models.
    Chain(ChainArgs),
    /// Show runs or the history of a single run.
    Status(StatusArgs),
    /// Show the events of a run.
    Events(EventsArgs),
    /// Full-text search across all ledger runs (prompts, replies, tools, errors).
    Search(SearchArgs),
    /// Stop the supervisor of a run via SIGTERM.
    Kill(KillArgs),
    /// Clean up orphans from terminated supervisors.
    Recover(RecoverArgs),
    /// Resolve a run in the unknown state.
    Resolve(ResolveArgs),
    /// Build a report from the projection.
    Report(ReportArgs),
    /// Show quotas and balances across all backends.
    Quota(QuotaArgs),
    /// Manage and search the knowledge base (`index`, `check`, `search`, `read`).
    #[command(name = "knowledge", alias = "wissen")]
    Wissen(WissenArgs),
    /// Create a consistent backup of Kalnor databases (VACUUM INTO) or verify a backup.
    Backup(BackupArgs),
    /// Agent hooks for Claude Code, Codex, and Antigravity (`session-start`, `secrets-guard`, `archive-guard`, `flush`, `agy-adapter`).
    #[command(name = "hook")]
    Hook(HookArgs),
    /// Manage the AI environment (`sync`, `rules`, `skills`, `hooks`, `check`, `inventory`, `git-identity`, `bootstrap`).
    #[command(name = "env")]
    Env(EnvArgs),
    /// Manage the usage archive (legacy dashboard data).
    Usage(UsageArgs),
    /// Inspect and validate the provider registry (read-only, offline).
    Provider(ProviderArgs),
    /// Show what is configured and what is missing (backends, keys, subscriptions, local servers).
    Settings(SettingsArgs),
    /// Show and manage local OpenAI-compatible servers (Ollama, Strata, LM Studio, llama.cpp).
    Local(LocalArgs),
    /// Status line for Claude Code: reads JSON from stdin and records quotas.
    Statusline,
    /// Start an interactive terminal conversation (also the default without a command).
    Chat(ChatArgs),
    /// List models, defaults, and backend startup status.
    Models(ModelsArgs),
    /// Show workcopy changes for a conversation.
    #[command(name = "changes")]
    Aenderungen(AenderungenArgs),
    /// Apply workcopy changes to the real project folder.
    #[command(name = "apply")]
    Uebernehmen(UebernehmenArgs),
    /// Discard workcopy changes.
    #[command(name = "discard")]
    Verwerfen(VerwerfenArgs),
    /// Manage isolated Git worktrees and task branches (`status`, `merge`, `discard`).
    #[command(name = "worktree")]
    Worktree(WorktreeArgs),
    /// List output files for a conversation (pending, applied, discarded).
    #[command(name = "files")]
    Files(FilesArgs),
    /// Export results: all files as ZIP, reply as Markdown, or code blocks as files.
    #[command(name = "export")]
    Export(ExportArgs),
    /// Open the conversation's project folder with xdg-open.
    #[command(name = "open")]
    Open(OpenArgs),
    /// Decide a pending approval requested by a run (write-capable MCP tool).
    #[command(name = "approve")]
    Approve(ApproveArgs),
    /// Byte relay between stdio and a Unix socket for claude and codex (internal use only).
    #[command(name = "mcp-proxy")]
    McpProxy(McpProxyArgs),
    /// Run Phase 1a acceptance self-tests.
    #[command(name = "selftest")]
    Selbsttest(SelbsttestArgs),
    /// Check UI consistency, design tokens, AI slop, and developer jargon in UI texts.
    #[command(name = "ui-check")]
    UiCheck(UiCheckArgs),
    /// Show, explain, and check configurable engineering standards (Clean Code, SemVer, commits).
    #[command(name = "standards")]
    Standards(StandardsArgs),
    /// Manage scheduled local automations (`list`, `add`, `remove`, `run-due`, `systemd-unit`).
    #[command(name = "schedule")]
    Schedule(ScheduleArgs),
    /// Manage persistent tasks as a Git-friendly task DAG under `.kalnor/tasks/` (`init`, `add`, `ready`, `claim`, `done`, `list`, `show`).
    #[command(name = "tasks")]
    Tasks(TasksArgs),
    /// Check existing local data/config and version compatibility (`--keep`, `--reset`, `--check-only`).
    #[command(name = "setup", disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Setup(SetupArgs),
    /// Remove local Kalnor services, caches, and optionally app data/configuration.
    #[command(name = "uninstall", disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Uninstall(UninstallArgs),
}

/// Argumente von `kalnor models`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct ModelsArgs {
    /// Zeigt nur Modelle dieses Backends.
    #[arg(long, value_name = "BACKEND")]
    pub backend: Option<String>,
    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor catalog`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct KatalogArgs {
    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
    /// Verbindet jeden Server einmal (Frist 20 Sekunden).
    #[arg(long = "check")]
    pub pruefen: bool,
    /// Vergleicht die Servernamen mit Claude und Codex.
    #[arg(long = "compare")]
    pub abgleich: bool,
}

/// Argumente von `kalnor web`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct WebArgs {
    /// Auszuführender Unterbefehl für die Web-Arbeitsfläche.
    #[command(subcommand)]
    pub befehl: Option<WebBefehl>,

    /// Port, an den der Server bindet (Standard 8741; 0 = frei wählen).
    #[arg(long, global = true, value_name = "PORT")]
    pub port: Option<u16>,

    /// Port des Vorschau-Listeners (Standard Hauptport plus 1; 0 = frei wählen).
    #[arg(long = "preview-port", global = true, value_name = "PORT")]
    pub vorschau_port: Option<u16>,
}

/// Aktionen der lokalen Arbeitsfläche.
#[derive(Debug, Subcommand)]
pub enum WebBefehl {
    /// Startet die lokale Arbeitsfläche.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Serve,
    /// Erzeugt ein neues Einmal-Token.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Login,
    /// Erzeugt ein Einmal-Token und öffnet die Arbeitsfläche im Browser.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Open {
        /// Als eigenes App-Fenster öffnen (sofern Chromium/Chrome/Edge installiert ist).
        #[arg(long)]
        app: bool,
        /// In der Kalnor Desktop-Shell mit integriertem Inline-Browser öffnen; fällt ohne Electron auf `--app` zurück.
        #[arg(long)]
        desktop: bool,
    },
    /// Installiert oder entfernt den Desktop-Starter (`kalnor.desktop`) für KDE/Freedesktop.
    #[command(name = "install-desktop", disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    InstallDesktop {
        /// Entfernt den installierten Desktop-Starter wieder.
        #[arg(long)]
        uninstall: bool,
    },
}

/// Argumente von `kalnor chain`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct ChainArgs {
    /// Auszuführender Ketten-Unterbefehl.
    #[command(subcommand)]
    pub befehl: ChainBefehl,
}

/// Aktionen der Auftragsketten.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum ChainBefehl {
    /// Startet eine Kette: Plan, Umsetzung, Prüfung, Review, höchstens eine Reparatur.
    #[command(name = "run", disable_help_flag = true, help_template = HILFE_BLATT)]
    Run(ChainRunArgs),
    /// Zeigt die Ketten oder Schritte, Plan, Prüfungen und Review einer Kette.
    #[command(name = "status", disable_help_flag = true, help_template = HILFE_BLATT)]
    Status(ChainStatusArgs),
    /// Bricht eine laufende Kette ab (Schritt und Prüfung werden beendet).
    #[command(name = "cancel", disable_help_flag = true, help_template = HILFE_BLATT)]
    Cancel(ChainCancelArgs),
    /// Gibt den pausierten Plan einer Kette (`waiting_plan_approval`) frei und führt ab Umsetzung weiter.
    #[command(name = "proceed", disable_help_flag = true, help_template = HILFE_BLATT)]
    Proceed(ChainProceedArgs),
    /// Wertet Ketten aus: Zeit, Requests, Tokens und Kosten je Schritt, Rolle oder Modell.
    #[command(name = "report", disable_help_flag = true, help_template = HILFE_BLATT)]
    Report(ChainReportArgs),
    /// Erklärt die Router-Politik der Ketten (liest nur, startet nichts).
    #[command(name = "route", disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Route(ChainRouteArgs),
}

/// Argumente von `kalnor chain run`.
#[derive(Debug, Args)]
pub struct ChainRunArgs {
    /// Arbeitsverzeichnis der Kette.
    #[arg(long, value_name = "DIR")]
    pub cwd: PathBuf,

    /// Vertraulichkeitsklasse für alle Schritte: local, subscription (Standard) oder external.
    #[arg(long = "class", hide_possible_values = true, value_parser = ["local", "subscription", "external"], value_name = "CLASS")]
    pub klasse: Option<String>,

    /// Planer fest vorgeben: BACKEND[:MODELL][@EFFORT]; ohne Angabe wählt der Router (mit --route fixed: Standard aus chains.v1.json).
    #[arg(long = "plan", value_name = "ROLE")]
    pub plan: Option<String>,

    /// Umsetzer (und Reparatur) fest vorgeben: BACKEND[:MODELL][@EFFORT]; ohne Angabe wählt der Router (mit --route fixed: Standard aus chains.v1.json).
    #[arg(long = "implement", value_name = "ROLE")]
    pub implement: Option<String>,

    /// Reviewer fest vorgeben: BACKEND[:MODELL][@EFFORT]; muss vom Umsetzer unabhängig sein; ohne Angabe wählt der Router (mit --route fixed: Standard aus chains.v1.json).
    #[arg(long = "review", value_name = "ROLE")]
    pub review: Option<String>,

    /// Effort des Planers (überschreibt den Effort aus Router oder chains.v1.json).
    #[arg(long = "plan-effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max"], value_name = "LEVEL")]
    pub plan_effort: Option<String>,

    /// Effort des Umsetzers (überschreibt den Effort aus Router oder chains.v1.json).
    #[arg(long = "implement-effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max"], value_name = "LEVEL")]
    pub implement_effort: Option<String>,

    /// Effort des Reviewers (überschreibt den Effort aus Router oder chains.v1.json).
    #[arg(long = "review-effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max"], value_name = "LEVEL")]
    pub review_effort: Option<String>,

    /// Zugriff des Umsetzers: write (Standard) oder exec (Befehle ohne Netz).
    #[arg(long = "access", hide_possible_values = true, value_parser = ["write", "exec"], value_name = "ACCESS")]
    pub zugriff: Option<String>,

    /// Prüfbefehl als JSON-Array, wiederholbar, etwa '["cargo","test","--offline"]'; sonst .kalnor/checks.json.
    #[arg(long = "check-json", value_name = "ARGV")]
    pub check_json: Vec<String>,

    /// Reparaturläufe: 0 oder 1 (Standard 1).
    #[arg(long = "max-repairs", value_name = "COUNT", value_parser = clap::value_parser!(u64).range(0..=1))]
    pub max_repairs: Option<u64>,

    /// Budget in USD (Dezimalzahl, höchstens 6 Nachkommastellen); Abo-Läufe kosten 0.
    #[arg(long = "budget-usd", value_name = "USD")]
    pub budget_usd: Option<String>,

    /// Budget auf den API-Gegenwert in USD (Listenpreis, auch Abo-Läufe; wie --budget-usd); nur mit --route auto.
    #[arg(long = "budget-equiv-usd", value_name = "USD")]
    pub budget_equiv_usd: Option<String>,

    /// Rollenwahl: auto (Standard, Router je Schritt nach router.v1.json) oder fixed (Rollen aus chains.v1.json, wie vor R23).
    #[arg(long = "route", hide_possible_values = true, value_parser = ["auto", "fixed"], value_name = "MODE")]
    pub route: Option<String>,

    /// Höchste Stufe, die der Router wählen darf: Stufenname der Politik (etwa light) oder Nummer; nur mit --route auto.
    #[arg(long = "max-tier", value_name = "TIER")]
    pub max_tier: Option<String>,

    /// Modelle, auf die der Router eskalieren darf (MODELL oder BACKEND:MODELL, ohne Effort, kommagetrennt oder wiederholt); nur mit --route auto.
    #[arg(long = "allow-escalation", value_name = "MODEL", value_delimiter = ',')]
    pub allow_escalation: Vec<String>,

    /// Höchstzahl der Schrittläufe (Standard 6).
    #[arg(long = "max-steps", value_name = "COUNT")]
    pub max_steps: Option<u64>,

    /// Kettenzeit in Sekunden (Standard 3600).
    #[arg(long, value_name = "SECONDS")]
    pub timeout: Option<u64>,

    /// Kettenprofil: full (Plan -> Umsetzung -> Prüfung -> Review, Standard) oder fast (Umsetzung -> Prüfung ohne Plan-/Review-LLM).
    #[arg(long, value_name = "PROFILE")]
    pub profile: Option<String>,

    /// Erlaubter Schreibpfad für `--profile fast` (wiederholbar, höchstens 8).
    #[arg(long = "write-path", value_name = "PATH")]
    pub write_path: Vec<String>,

    /// Pausiert nach erfolgreicher Planungsphase zur Freigabe (`waiting_plan_approval`; weiter mit `chain proceed`).
    #[arg(long = "pause-after-plan")]
    pub pause_after_plan: bool,

    /// Liest den Auftrag von stdin statt nach `--`.
    #[arg(long = "prompt-stdin", conflicts_with = "prompt")]
    pub prompt_stdin: bool,

    /// Der Auftrag, nach `--`.
    #[arg(value_name = "PROMPT", last = true)]
    pub prompt: Vec<String>,
}

/// Argumente von `kalnor chain status`.
#[derive(Debug, Args)]
pub struct ChainStatusArgs {
    /// Lauf-ID der Kette; ohne Angabe werden alle Ketten gelistet.
    #[arg(value_name = "RUN")]
    pub run: Option<String>,

    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor chain report`.
#[derive(Debug, Args)]
pub struct ChainReportArgs {
    /// Lauf-ID der Kette; ohne Angabe werden die letzten Ketten zusammengefasst.
    #[arg(value_name = "RUN")]
    pub run: Option<String>,

    /// Nur die letzten N Ketten (Standard 20; nicht mit RUN).
    #[arg(long, value_name = "N", conflicts_with = "run")]
    pub last: Option<usize>,

    /// Nur Ketten ab diesem Zeitpunkt (UTC, `2026-11-13` oder `2026-11-13T12:00:00Z`; nicht mit RUN).
    #[arg(long, value_name = "TS", conflicts_with = "run")]
    pub since: Option<String>,

    /// Zusammenfassen nach role, model oder verdict.
    #[arg(long, value_name = "ART", hide_possible_values = true, value_parser = ["role", "model", "verdict"])]
    pub by: Option<String>,

    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor chain route`.
#[derive(Debug, Args)]
pub struct ChainRouteArgs {
    /// Erklärt die Entscheidungen der Router-Politik für die Startszenarien, auf Wunsch mit den Vorgaben eines Aufrufs (Pflicht).
    #[arg(long)]
    pub explain: bool,

    /// Arbeitsverzeichnis für die Ordnermerkmale; ohne Angabe sind sie unbekannt.
    #[arg(long, value_name = "DIR")]
    pub cwd: Option<PathBuf>,

    /// Vertraulichkeitsklasse: local, subscription (Standard) oder external.
    #[arg(long = "class", hide_possible_values = true, value_parser = ["local", "subscription", "external"], value_name = "CLASS")]
    pub klasse: Option<String>,

    /// Planer fest vorgeben: BACKEND[:MODELL][@EFFORT].
    #[arg(long = "plan", value_name = "ROLE")]
    pub plan: Option<String>,

    /// Umsetzer (und Reparatur) fest vorgeben: BACKEND[:MODELL][@EFFORT].
    #[arg(long = "implement", value_name = "ROLE")]
    pub implement: Option<String>,

    /// Reviewer fest vorgeben: BACKEND[:MODELL][@EFFORT].
    #[arg(long = "review", value_name = "ROLE")]
    pub review: Option<String>,

    /// Effort des Planers.
    #[arg(long = "plan-effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max"], value_name = "LEVEL")]
    pub plan_effort: Option<String>,

    /// Effort des Umsetzers.
    #[arg(long = "implement-effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max"], value_name = "LEVEL")]
    pub implement_effort: Option<String>,

    /// Effort des Reviewers.
    #[arg(long = "review-effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max"], value_name = "LEVEL")]
    pub review_effort: Option<String>,

    /// Zugriff des Umsetzers: write (Standard) oder exec (Befehle ohne Netz).
    #[arg(long = "access", hide_possible_values = true, value_parser = ["write", "exec"], value_name = "ACCESS")]
    pub zugriff: Option<String>,

    /// Höchste Stufe, die der Router wählen darf: Stufenname der Politik (etwa light) oder Nummer.
    #[arg(long = "max-tier", value_name = "TIER")]
    pub max_tier: Option<String>,

    /// Modelle, auf die der Router eskalieren darf (MODELL oder BACKEND:MODELL, ohne Effort, kommagetrennt oder wiederholt).
    #[arg(long = "allow-escalation", value_name = "MODEL", value_delimiter = ',')]
    pub allow_escalation: Vec<String>,

    /// Budget in USD (Dezimalzahl, höchstens 6 Nachkommastellen) für echtes Geld.
    #[arg(long = "budget-usd", value_name = "USD")]
    pub budget_usd: Option<String>,

    /// Budget auf den API-Gegenwert in USD (wie --budget-usd).
    #[arg(long = "budget-equiv-usd", value_name = "USD")]
    pub budget_equiv_usd: Option<String>,

    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor chain cancel`.
#[derive(Debug, Args)]
pub struct ChainCancelArgs {
    /// Lauf-ID der Kette.
    #[arg(value_name = "RUN")]
    pub run: String,
}

/// Argumente von `kalnor chain proceed`.
#[derive(Debug, Args)]
pub struct ChainProceedArgs {
    /// Lauf-ID der Kette.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Optionaler Korrektur-Hinweis für den Umsetzer (geheimnisgefiltert).
    #[arg(long, value_name = "TEXT")]
    pub note: Option<String>,

    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Erlaubte Werte von `--backend`: claude, codex, agy, die lauffaehigen Registry-Anbieter (auch
/// eigene aus `providers.v1.json`) und local. Die Meldung nennt bei einer unbrauchbaren
/// eigenen Datei den Grund.
fn backend_werte() -> clap::builder::ValueParser {
    clap::builder::ValueParser::new(|wert: &str| {
        crate::backend::Backend::parsen(Some(wert))
            .map(|backend| backend.name().to_owned())
            .map_err(|fehler| fehler.to_string())
    })
}

/// Argumente von `kalnor run`.
#[derive(Debug, Clone, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct RunArgs {
    /// Arbeitsverzeichnis des Laufs.
    #[arg(long, value_name = "DIR")]
    pub cwd: PathBuf,

    /// Backend: claude (Standard), codex, agy, local oder ein Anbieter der Registry (siehe `provider list`).
    #[arg(long, hide_possible_values = true, value_parser = backend_werte(), value_name = "BACKEND")]
    pub backend: Option<String>,

    /// Modell; Standard bei claude claude-haiku-5-5, bei agy gemini-pro-orchestrator-neon, bei codex das der CLI, bei local qwen3:8b.
    #[arg(long = "model", value_name = "MODEL")]
    pub modell: Option<String>,

    /// Routing-Modus: fixed (Standard, feste Wahl über --backend) oder auto (15-Filter-Router aus router.v1.json inkl. Sidestep-Failover).
    #[arg(long = "route", hide_possible_values = true, value_parser = ["auto", "fixed"], value_name = "MODE")]
    pub route: Option<String>,

    /// Höchste Stufe, die der Router wählen darf (Stufenname wie light/standard oder Nummer); nur mit --route auto.
    #[arg(long = "max-tier", value_name = "TIER")]
    pub max_tier: Option<String>,

    /// Budget auf den API-Gegenwert in USD (Dezimalzahl, max. 6 Nachkommastellen); nur mit --route auto.
    #[arg(long = "budget-equiv-usd", value_name = "USD")]
    pub budget_equiv_usd: Option<String>,

    /// Erklärt die Auto-Router-Entscheidung ohne Laufstart (nur lesend, kein Netz); nur mit --route auto.
    #[arg(long = "explain")]
    pub explain: bool,

    /// Zeitlimit in Sekunden; Standard 1800.
    #[arg(long, value_name = "SECONDS")]
    pub timeout: Option<u64>,

    /// Nur deepseek/kimi/local: maximale Werkzeugrunden; Standard 20.
    #[arg(long = "max-turns", value_name = "COUNT")]
    pub max_runden: Option<usize>,

    /// Vertraulichkeitsklasse: local, subscription oder external.
    #[arg(long = "class", hide_possible_values = true, value_parser = ["local", "subscription", "external"], value_name = "CLASS")]
    pub klasse: Option<String>,

    /// Zugriffsstufe der Werkzeuge, für alle Backends gleich: none (keine Werkzeuge), read (Standard), write (Änderungen in der Arbeitskopie) oder exec (zusätzlich Befehle in der Sandbox).
    #[arg(long = "access", hide_possible_values = true, value_parser = ["none", "read", "write", "exec"], value_name = "ACCESS")]
    pub zugriff: Option<String>,

    /// Effort für alle Backends: low, medium, high, xhigh oder max (claude und agy: alle; codex: bis xhigh; local: bis high, nur wenn der Server sie kennt; deepseek und kimi kennen keinen Effort).
    #[arg(long = "effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max"], value_name = "LEVEL")]
    pub effort: Option<String>,

    /// Service-Tier / Tempo: fast (claude und codex) oder flex (nur codex).
    #[arg(long = "service-tier", hide_possible_values = true, value_parser = ["fast", "flex"], value_name = "TIER")]
    pub service_tier: Option<String>,

    /// Nur claude: Ausweichmodell bei Überlast (--fallback-model).
    #[arg(long = "fallback-model", value_name = "MODEL")]
    pub fallback_model: Option<String>,

    /// Nur claude: Einzellauf-Budget in USD als positive Dezimalzahl (--max-budget-usd).
    #[arg(long = "max-budget-usd", value_name = "AMOUNT")]
    pub max_budget_usd: Option<String>,

    /// Nur agy: Agent-Name für die CLI-Sitzung (siehe `agy agents`).
    #[arg(long = "agent", value_name = "AGENT")]
    pub agent: Option<String>,

    /// Nur agy: Prompt als NDJSON über stdin (`--input-format stream-json`) senden; bei führendem `-` oder über 32 KiB automatisch aktiv.
    #[arg(long = "stream-input")]
    pub stream_input: bool,

    /// Nur local: Reasoning-Stufe low, medium oder high (nur wenn der Server sie kennt); off schaltet die vom Vorlauf geerbte Stufe ab. Alias für --effort bei local.
    #[arg(long, hide_possible_values = true, value_parser = ["low", "medium", "high", "off"], value_name = "LEVEL")]
    pub reasoning: Option<String>,

    /// MCP-Server dieses Laufs aus der Registry, kommagetrennt oder wiederholbar.
    #[arg(long = "mcp", value_name = "SERVER", value_delimiter = ',')]
    pub mcp: Vec<String>,

    /// Schreibende Werkzeuge dieses Servers zulassen (Freigabe je Aufruf); der Server muss in --mcp stehen.
    #[arg(long = "mcp-write", value_name = "SERVER", value_delimiter = ',')]
    pub mcp_schreiben: Vec<String>,

    /// Server ohne Einstufung in catalog.v1.json trotzdem zulassen (gelten als privat, fremd und sendend).
    #[arg(long = "mcp-allow-risk")]
    pub mcp_risiko: bool,

    /// Desktop-Sitzung dieses Auftrags: Der Lauf darf genau diese App (App-ID) bedienen; die Zustimmung gilt für alle Werkzeuge des Servers desktop bis zum Ende von --desktop-minutes, ohne Freigabe je Aufruf. Braucht --mcp desktop, --mcp-write desktop und --desktop-minutes; nur claude und codex. Andere Server bleiben bei der Freigabe je Aufruf.
    #[arg(
        long = "desktop-session",
        value_name = "APP_ID",
        requires = "desktop_minuten"
    )]
    pub desktop_sitzung: Option<String>,

    /// Dauer der Desktop-Sitzung in Minuten (1 bis 60), ab Start des Laufs.
    #[arg(
        long = "desktop-minutes",
        value_name = "N",
        requires = "desktop_sitzung"
    )]
    pub desktop_minuten: Option<u32>,

    /// Zielgebundene Sitzungsfreigabe dieses Auftrags (`SERVER:TARGET`): Der gewählte MCP-Server
    /// darf genau dieses LAN-/Systemziel (Host, IP, Node, VM, Device) bis zum Ende von
    /// --target-minutes ohne Einzel-Rückfrage bedienen; fehlende oder abweichende Ziele fallen auf ASK zurück.
    #[arg(
        long = "target-session",
        value_name = "SERVER:TARGET",
        requires = "target_minuten"
    )]
    pub target_sitzung: Option<String>,

    /// Dauer der zielgebundenen Sitzungsfreigabe in Minuten (1 bis 60), ab Start des Laufs.
    #[arg(long = "target-minutes", value_name = "N", requires = "target_sitzung")]
    pub target_minuten: Option<u32>,

    /// Lesewerkzeuge (read_file, search, list_directory) dürfen typische Geheimnisdateien liefern (.env, *.pem, id_rsa, ...); sonst gesperrt. Gilt nur für den Provider-Adapter.
    #[arg(long = "allow-secret-files")]
    pub geheimnisdateien: bool,

    /// Nur codex mit --access exec: Befehlen in der Sandbox Netzzugriff erlauben (fließt in die Trifecta-Prüfung ein).
    #[arg(long = "allow-command-net")]
    pub befehle_netz: bool,

    /// Starts a host-allowlist HTTP egress proxy in the parent process (on Linux enforced inside `--unshare-net` via a bind-mounted Unix socket bridge; claude, codex, agy only).
    #[arg(long = "egress-proxy")]
    pub egress_proxy: bool,

    /// Zusätzlicher erlaubter Upstream-Host für `--egress-proxy` (mehrfach verwendbar, braucht `--egress-proxy`).
    #[arg(long = "egress-allow", value_name = "HOST", requires = "egress_proxy")]
    pub egress_erlaubt: Vec<String>,

    /// Skills des Laufs: all (Standard), none oder Liste kommagetrennt.
    #[arg(long = "skills", value_name = "SELECTION")]
    pub skills: Option<String>,

    /// Wissenswerkzeuge (`wissen_suchen`, `wissen_lesen`) ausdrücklich für diesen Lauf einbinden (startet bei claude, codex und agy das Gateway).
    #[arg(long = "wissen", conflicts_with = "kein_wissen")]
    pub wissen: bool,

    /// Wissenswerkzeuge (`wissen_suchen`, `wissen_lesen`) für diesen Lauf abschalten.
    #[arg(long = "no-wissen")]
    pub kein_wissen: bool,

    /// Recherche-Modus (nur claude, codex, nur mit --access none): der eigene, leere Browser (playwrightIsolated) zum Lesen und Navigieren, ohne Freigabe je Schritt; feste Werkzeugliste, kein Klicken und keine Eingaben. Nicht mit --mcp, --mcp-write, --skills.
    #[arg(long = "research-browser")]
    pub recherche_browser: bool,

    /// Freigaben ohne Terminal extern entscheiden (kalnor approve, Arbeitsfläche); sonst gilt ohne TTY eine Ablehnung.
    #[arg(long = "approval-external")]
    pub freigabe_extern: bool,

    /// Session-ID für eine Wiederaufnahme (claude/codex: Thread-ID, Provider: sess_-ID).
    #[arg(long, value_name = "SESSION")]
    pub resume: Option<String>,

    /// Git-Repositories bei write/exec als eigenen Git-Worktree (`kalnor/<id>`) isolieren.
    #[arg(long = "worktree")]
    pub worktree: bool,

    /// Optionaler Branch-Name für `--worktree` (Standard: `kalnor/<kurz-id>`).
    #[arg(long = "worktree-branch", value_name = "BRANCH", requires = "worktree")]
    pub worktree_branch: Option<String>,

    /// Lauf-ID des Vorgängers; erscheint als parent_run_id in task_submitted.
    #[arg(long = "follows", value_name = "RUN")]
    pub folgt_auf: Option<String>,

    /// Folgt nur dann, wenn der Vorgänger noch das Ende seines Zweigs ist.
    #[arg(long = "continue-conversation", hide = true, requires = "folgt_auf")]
    pub unterhaltung_fortsetzen: bool,

    /// Liest den Prompt von stdin statt nach `--` (für lange Aufträge und Skripte).
    #[arg(long = "prompt-stdin", conflicts_with = "prompt")]
    pub prompt_stdin: bool,

    /// Antwort als Strom holen (nur deepseek/kimi/local und Anbieter der Registry): on (auch ohne Wert), off oder auto. Auto folgt dem Anbieter (deepseek, kimi und Registry-Einträge mit dialect.stream: an; local und eigene Einträge: aus) und `KALNOR_STREAM=0|1`.
    #[arg(
        long,
        value_name = "MODE",
        value_parser = ["on", "off", "auto", "always", "never"],
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "on",
        hide_possible_values = true
    )]
    pub stream: Option<String>,

    /// Intern (Auftragsketten): Deskriptor mit der Nonce einer Schrittfreigabe; nur 0 (stdin).
    #[arg(long = "step-grant-fd", hide = true, value_name = "FD")]
    pub step_grant_fd: Option<u32>,

    /// Hängt eine PNG-, JPEG-, WebP- oder GIF-Datei an (wiederholbar).
    #[arg(long = "image", value_name = "DATEI", conflicts_with_all = ["bild_anhaenge", "step_grant_fd"])]
    pub bild_dateien: Vec<PathBuf>,

    /// Intern (Arbeitsfläche): Kennung eines hochgeladenen Bildanhangs (32 Hex-Zeichen).
    #[arg(long = "image-attachment", hide = true, value_name = "ID")]
    pub bild_anhaenge: Vec<String>,

    /// Der Prompt, nach `--`.
    #[arg(value_name = "PROMPT", last = true)]
    pub prompt: Vec<String>,
}

/// Argumente von `kalnor approve`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct ApproveArgs {
    /// Lauf-ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Freigabe-ID aus dem Ereignis approval_requested (apr_...).
    #[arg(value_name = "APPROVAL")]
    pub approval: String,

    /// Aufruf erlauben.
    #[arg(long, conflicts_with = "deny", required_unless_present = "deny")]
    pub allow: bool,

    /// Aufruf ablehnen.
    #[arg(long)]
    pub deny: bool,

    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor mcp-proxy`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct McpProxyArgs {
    /// Unix-Socket des Brokers (vom Lauf angelegt).
    #[arg(long, value_name = "PATH")]
    pub socket: PathBuf,
}

/// Argumente von `kalnor chat`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct ChatArgs {
    /// Backend: claude (Standard), codex, agy, local oder ein Anbieter der Registry (siehe `provider list`).
    #[arg(long, hide_possible_values = true, value_parser = backend_werte(), value_name = "BACKEND")]
    pub backend: Option<String>,

    /// Modell; ohne Angabe das Standardmodell des Backends.
    #[arg(long = "model", value_name = "MODEL")]
    pub modell: Option<String>,

    /// Zugriffsstufe der Werkzeuge: none, read (Standard), write oder exec.
    #[arg(long = "access", hide_possible_values = true, value_parser = ["none", "read", "write", "exec"], value_name = "ACCESS")]
    pub zugriff: Option<String>,

    /// Reasoning-Aufwand für das gewählte Modell; off verwendet den Standard.
    #[arg(long, visible_alias = "effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max", "off"], value_name = "LEVEL")]
    pub reasoning: Option<String>,

    /// Arbeitsordner; Standard ist der aktuelle Ordner.
    #[arg(long, value_name = "DIR")]
    pub cwd: Option<PathBuf>,

    /// Setzt die Unterhaltung mit dieser Lauf-ID fort.
    #[arg(long, value_name = "RUN", conflicts_with = "weiter")]
    pub resume: Option<String>,

    /// Setzt die letzte Unterhaltung im Arbeitsordner fort.
    #[arg(long = "continue")]
    pub weiter: bool,

    /// Antwort während der Erzeugung anzeigen: always (auch ohne Terminal, und local streamt dann), auto (Standard: nur mit Terminal; Anbieter nach Voreinstellung) oder never.
    #[arg(
        long,
        value_name = "MODE",
        value_parser = ["always", "auto", "never", "on", "off"],
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "always",
        hide_possible_values = true
    )]
    pub stream: Option<String>,
}

/// Argumente von `kalnor status`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct StatusArgs {
    /// Lauf-ID; ohne Angabe werden alle Läufe gelistet.
    #[arg(value_name = "RUN")]
    pub run: Option<String>,
}

/// Argumente von `kalnor events`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct EventsArgs {
    /// Lauf-ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Ereignisse als JSON-Zeilen ausgeben.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor search`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct SearchArgs {
    /// Suchanfrage (Volltextsuche über Aufträge, Antworten, Werkzeuge und Fehler).
    #[arg(value_name = "QUERY")]
    pub query: String,

    /// Maximale Trefferzahl (1..=200, Standard 20).
    #[arg(long, default_value_t = 20, value_name = "N")]
    pub limit: usize,

    /// Optional auf ein Backend einschränken (z. B. claude, codex, agy, deepseek, kimi, local, chain).
    #[arg(long, value_name = "BACKEND")]
    pub backend: Option<String>,

    /// Optional auf einen Projekt-/Ordnerpfad (Teilstring) einschränken.
    #[arg(long = "project", value_name = "PATH")]
    pub projekt: Option<String>,

    /// Maschinenlesbare JSON-Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor kill`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct KillArgs {
    /// Lauf-ID.
    #[arg(value_name = "RUN")]
    pub run: String,
}

/// Argumente von `kalnor recover`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct RecoverArgs {
    /// Warten, bis keine Überlebenden mehr da sind.
    #[arg(long = "wait")]
    pub warten: bool,

    /// Nur diesen Lauf aufräumen.
    #[arg(long, value_name = "RUN")]
    pub run: Option<String>,
}

/// Argumente von `kalnor resolve`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct ResolveArgs {
    /// Lauf-ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Zielzustand: cancelled-by-operator, tombstoned oder superseded.
    #[arg(hide_possible_values = true, value_parser = ["cancelled-by-operator", "tombstoned", "superseded"], value_name = "STATE")]
    pub zustand: String,

    /// Begründung, nicht leer.
    #[arg(long = "reason", value_name = "TEXT")]
    pub grund: String,
}

/// Argumente von `kalnor report`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct ReportArgs {
    /// Schlüsselt den Verbrauch je Backend und Modell auf (Kurzform von `--by model`).
    #[arg(long, conflicts_with_all = ["von", "bis", "by"])]
    pub by_model: bool,

    /// Gruppierung: je System (Backend), je Modell oder je Monat.
    #[arg(long, value_parser = ["system", "model", "month"], conflicts_with_all = ["von", "bis"])]
    pub by: Option<String>,

    /// Zeitraum (UTC; Woche ab Montag).
    #[arg(long, value_parser = ["today", "week", "month", "all"], conflicts_with_all = ["von", "bis"])]
    pub period: Option<String>,
    /// Nur diesen Lauf berichten.
    #[arg(long, value_name = "RUN")]
    pub run: Option<String>,

    /// Herkunft des Verbrauchs: Kalnor-Ledger, externe Sitzungen (Claude Code, Codex) oder beides.
    #[arg(long, value_parser = ["all", "kalnor", "external"], conflicts_with_all = ["von", "bis"])]
    pub origin: Option<String>,

    /// Untere Zeitgrenze (RFC 3339, UTC).
    #[arg(long = "from", value_name = "TS")]
    pub von: Option<String>,

    /// Obere Zeitgrenze (RFC 3339, UTC).
    #[arg(long = "to", value_name = "TS")]
    pub bis: Option<String>,

    /// Bericht als JSON ausgeben.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor quota`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct QuotaArgs {
    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
    /// Fragt die Quellen trotz Zwischenspeicher erneut ab.
    #[arg(long)]
    pub refresh: bool,
}

/// Argumente von `kalnor provider`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct ProviderArgs {
    /// Auszuführender Provider-Unterbefehl.
    #[command(subcommand)]
    pub befehl: ProviderBefehl,
}

/// Aktionen von `kalnor provider`.
#[derive(Debug, Subcommand)]
pub enum ProviderBefehl {
    /// Listet die Anbieter der Registry (eingebettet und aus providers.v1.json) mit Host, Schlüssel und Hinweisen.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    List(ProviderListArgs),
    /// Zeigt einen Anbieter mit Dialekt, Fehlercodes, Wiederholung und Modellen.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Show(ProviderShowArgs),
    /// Prüft Registry, Router-Politik und Preise (offline, ohne Schreiben); Exitcode 2 bei einem Fehler.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Check(ProviderCheckArgs),
}

/// Argumente von `kalnor provider list`.
#[derive(Debug, Args)]
pub struct ProviderListArgs {
    /// Maschinenlesbare Ausgabe (Form von `GET /api/providers`).
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor provider show`.
#[derive(Debug, Args)]
pub struct ProviderShowArgs {
    /// Kennung des Anbieters.
    #[arg(value_name = "ID")]
    pub id: String,
    /// Maschinenlesbare Ausgabe (Form von `GET /api/providers/{id}`).
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor provider check`.
#[derive(Debug, Args)]
pub struct ProviderCheckArgs {
    /// Maschinenlesbare Ausgabe (Form von `GET /api/providers/check`).
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor settings`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct SettingsArgs {
    /// Auszuführender Einstellungs-Unterbefehl.
    #[command(subcommand)]
    pub befehl: Option<SettingsBefehl>,
    /// Maschinenlesbare Ausgabe (Form von `GET /api/settings`).
    #[arg(long)]
    pub json: bool,
    /// Versionsabfragen der Programme erneut ausführen (statt des 60-Sekunden-Zwischenspeichers).
    #[arg(long)]
    pub refresh: bool,
}

/// Aktionen von `kalnor settings`.
#[derive(Debug, Subcommand)]
pub enum SettingsBefehl {
    /// Zeigt, wie man ein Backend einrichtet (Schritte, Befehle, Datenschutz).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Help(SettingsHelpArgs),
    /// Prüft den Schlüssel eines API-Anbieters oder die Verbindung zu codex (fragt genau ein Backend ab).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Check(SettingsCheckArgs),
    /// Trägt erkannte lokale Server in die Serverliste ein (Vorschau, dann Bestätigung).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Adopt(SettingsPlanArgs),
    /// Übernimmt einen abgelegten Plan (Vorschau, dann Bestätigung).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Apply(SettingsApplyArgs),
    /// Zeigt den Verlauf der Änderungen an der Serverliste; `history show` die Felder einer Änderung.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    History(SettingsHistoryArgs),
    /// Nimmt eine Änderung zurück (ohne Angabe die letzte), mit Vorschau und Bestätigung.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Undo(SettingsUndoArgs),
    /// Zeigt GPUs, VRAM-Belegung, RAM, CPU, freien Platz und das VRAM-Budget für Modelle (nur lesend).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Hardware(SettingsHardwareArgs),
    /// Schlägt für einen verwalteten llama.cpp-Server bessere Werte vor (Vorschau, dann Bestätigung).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Optimize(SettingsOptimizeArgs),
}

/// Argumente von `kalnor settings optimize`.
#[derive(Debug, Args)]
pub struct SettingsOptimizeArgs {
    /// Name des verwalteten Servers (siehe `local status`).
    #[arg(long, value_name = "NAME")]
    pub server: String,
    /// Ziel: speed (Tempo, 16384 Kontext), balanced (Standard, 32768) oder context (größter Kontext, der passt).
    #[arg(long, value_name = "ZIEL", default_value = "balanced", value_parser = ["speed", "balanced", "context"])]
    pub target: String,
    /// Ohne Rückfrage übernehmen (nötig ohne Terminal, außer mit --json).
    #[arg(long)]
    pub yes: bool,
    /// Nur den Plan ausgeben (Form von `POST /api/settings/plans`), nichts schreiben.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor settings hardware`.
#[derive(Debug, Args)]
pub struct SettingsHardwareArgs {
    /// NVIDIA-GPU, für die das Budget gilt (Standard 0).
    #[arg(long, value_name = "N", default_value_t = 0, value_parser = clap::value_parser!(u32).range(0..=15))]
    pub gpu: u32,
    /// Zwischenspeicher umgehen (der Aufruf im Terminal liest immer frisch).
    #[arg(long)]
    pub refresh: bool,
    /// Maschinenlesbare Ausgabe (Form von `GET /api/settings/hardware`).
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor settings adopt`.
#[derive(Debug, Args)]
pub struct SettingsPlanArgs {
    /// Ohne Rückfrage übernehmen (nötig ohne Terminal, außer mit --json).
    #[arg(long)]
    pub yes: bool,
    /// Nur den Plan ausgeben (Form von `POST /api/settings/plans`), nichts schreiben.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor settings apply`.
#[derive(Debug, Args)]
pub struct SettingsApplyArgs {
    /// Kennung des Plans (`p-` und 12 Hex-Zeichen).
    #[arg(value_name = "PLAN_ID")]
    pub plan_id: String,
    /// Bindet die Übernahme an den angezeigten Plan-Hash (`plan_sha256`).
    #[arg(long, value_name = "HASH")]
    pub sha256: Option<String>,
    /// Ohne Rückfrage übernehmen (nötig ohne Terminal).
    #[arg(long)]
    pub yes: bool,
    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor settings history`.
#[derive(Debug, Args)]
pub struct SettingsHistoryArgs {
    /// Optionaler Unterbefehl für den Änderungsverlauf.
    #[command(subcommand)]
    pub befehl: Option<SettingsHistoryBefehl>,
    /// Maschinenlesbare Ausgabe (Form von `GET /api/settings/history`).
    #[arg(long)]
    pub json: bool,
}

/// Aktionen von `kalnor settings history`.
#[derive(Debug, Subcommand)]
pub enum SettingsHistoryBefehl {
    /// Zeigt die Felder vorher und nachher einer Änderung.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Show(SettingsHistoryShowArgs),
}

/// Argumente von `kalnor settings history show`.
#[derive(Debug, Args)]
pub struct SettingsHistoryShowArgs {
    /// Kennung der Änderung (`c-` und Ziffern).
    #[arg(value_name = "CHANGE_ID")]
    pub change_id: String,
    /// Maschinenlesbare Ausgabe (Form von `GET /api/settings/history/{change_id}`).
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor settings undo`.
#[derive(Debug, Args)]
pub struct SettingsUndoArgs {
    /// Kennung der Änderung; ohne Angabe die letzte.
    #[arg(value_name = "CHANGE_ID")]
    pub change_id: Option<String>,
    /// Ohne Rückfrage übernehmen (nötig ohne Terminal, außer mit --json).
    #[arg(long)]
    pub yes: bool,
    /// Nur den Plan ausgeben, nichts schreiben.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor settings help`.
#[derive(Debug, Args)]
pub struct SettingsHelpArgs {
    /// Backend: claude, codex, agy, local oder ein Anbieter der Registry (siehe `provider list`).
    #[arg(value_name = "BACKEND")]
    pub backend: String,
    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor settings check`.
#[derive(Debug, Args)]
pub struct SettingsCheckArgs {
    /// Backend: codex oder ein API-Anbieter mit Guthabenabfrage (deepseek, kimi).
    #[arg(value_name = "BACKEND")]
    pub backend: String,
    /// Maschinenlesbare Ausgabe (Form der Antwort von `POST /api/settings/backends/{backend}/check`).
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor usage`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct UsageArgs {
    /// Auszuführender Verbrauchs-Unterbefehl.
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
    Import(UsageImportArgs),
    /// Listet die importierten Maschinen mit Zeitraum, Zeilen und Importzeit.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Archive(UsageArchiveArgs),
    /// Entfernt die Archivzeilen einer Maschine (nur mit --yes).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Forget(UsageForgetArgs),
    /// Synchronisiert lokale Verbrauchsdaten mit einem optionalen Sync-Ordner oder Git-Repo.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Sync(UsageSyncArgs),
    /// Übernimmt historische Usage-Events aus einer (Backup-)ledger.sqlite ins Verbrauchsarchiv.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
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
    /// Abweichender Pfad zum Sync-Ordner/Repo (überschreibt `sources.json:usage_sync.path`).
    #[arg(long, value_name = "DIR")]
    pub path: Option<PathBuf>,
    /// Abweichende Maschinenkennung (überschreibt `sources.json:usage_sync.machine_id`).
    #[arg(long, value_name = "ID")]
    pub machine: Option<String>,
    /// Zusätzliche historische `ledger.sqlite` mit in den Sync exportieren.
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
    /// Maschinenname im Verbrauchsarchiv (Standard: `<maschine>-historie`).
    #[arg(long, value_name = "ID")]
    pub machine: Option<String>,
    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor local`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct LocalArgs {
    /// Auszuführender Unterbefehl für lokale Server.
    #[command(subcommand)]
    pub befehl: LocalBefehl,
}

/// Aktionen von `kalnor local`.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum LocalBefehl {
    /// Listet die Server mit Art, Adresse, Erreichbarkeit, Modellen und geladenem Modell.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    List(LocalListArgs),
    /// Trägt einen Server in local-servers.json ein (nur Loopback).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Add(LocalAddArgs),
    /// Entfernt einen Server aus local-servers.json.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Remove(LocalRemoveArgs),
    /// Startet einen verwalteten llama.cpp-Server (wartet bis /health ok meldet).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Start(crate::llama::befehl::LocalStartArgs),
    /// Hält einen verwalteten llama.cpp-Server an.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Stop(crate::llama::befehl::LocalStopArgs),
    /// Zeigt den Zustand verwalteter llama.cpp-Server.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Status(crate::llama::befehl::LocalStatusArgs),
    /// Misst Prompt- und Generierungsgeschwindigkeit lokaler Server (Ollama und verwaltete) im Vergleich.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Bench(crate::llama::befehl::LocalBenchArgs),
    /// Schlägt gpu_layers, cpu_moe und ctx für ein Modell vor (schreibt nichts).
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Suggest(crate::llama::befehl::LocalSuggestArgs),
}

/// Argumente von `kalnor local list`.
#[derive(Debug, Args)]
pub struct LocalListArgs {
    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor local add`.
#[derive(Debug, Args)]
pub struct LocalAddArgs {
    /// Name des Servers (a-z, 0-9, - und _); dient als Modellpräfix.
    #[arg(value_name = "NAME")]
    pub name: String,
    /// Art: ollama, strata, lmstudio, llamacpp oder openai.
    #[arg(long, hide_possible_values = true, value_parser = ["ollama", "strata", "lmstudio", "llamacpp", "openai"], value_name = "KIND", required_unless_present = "model")]
    pub kind: Option<String>,
    /// Adresse des Servers (nur Loopback), z. B. http://127.0.0.1:8090; bei --model optional (freier Port ab 8091).
    #[arg(long, value_name = "URL", required_unless_present = "model")]
    pub url: Option<String>,
    /// Einen vorhandenen Server mit gleichem Namen ersetzen (sonst Fehler).
    #[arg(long)]
    pub replace: bool,
    /// Fehlt die Serverliste, die Vorschau ohne Rückfrage übernehmen (nötig ohne Terminal).
    #[arg(long)]
    pub yes: bool,
    /// Optionen für einen verwalteten lokalen Server.
    #[command(flatten)]
    pub verwaltet: crate::llama::befehl::VerwaltetArgs,
}

/// Argumente von `kalnor local remove`.
#[derive(Debug, Args)]
pub struct LocalRemoveArgs {
    /// Name des Servers.
    #[arg(value_name = "NAME")]
    pub name: String,
}

/// Argumente von `kalnor changes`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct AenderungenArgs {
    /// Lauf-ID der Unterhaltung.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Maschinenlesbare Ausgabe (Form der Web-Route).
    #[arg(long)]
    pub json: bool,

    /// Zeigt nur den Diff eines relativen Pfads.
    #[arg(long, value_name = "PATH")]
    pub diff: Option<PathBuf>,
}

/// Argumente von `kalnor apply`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct UebernehmenArgs {
    /// Lauf-ID der Unterhaltung.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Unbestätigte Konflikte überschreiben.
    #[arg(long = "force-conflicts")]
    pub trotz_konflikt: bool,

    /// Nur den zuvor angesehenen Stand übernehmen (SHA-256).
    #[arg(long = "state", value_name = "HASH")]
    pub stand: Option<String>,

    /// Nur bestimmte relative Dateipfade vollständig übernehmen (mehrfach nutzbar).
    #[arg(long = "file", value_name = "PATH")]
    pub dateien: Vec<String>,

    /// Nur bestimmte Text-Hunks übernehmen (`<pfad>:<index>`, 0-basiert, mehrfach nutzbar).
    #[arg(long = "hunk", value_name = "PATH:INDEX")]
    pub hunks: Vec<String>,

    /// Die letzte Übernahme zurücknehmen (nur unveränderte Dateien).
    #[arg(
        long = "undo",
        conflicts_with_all = ["trotz_konflikt", "stand", "dateien", "hunks"]
    )]
    pub rueckgaengig: bool,

    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor discard`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct VerwerfenArgs {
    /// Lauf-ID der Unterhaltung.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Das letzte Verwerfen zurücknehmen (solange keine neuen Änderungen entstanden sind).
    #[arg(long = "undo")]
    pub rueckgaengig: bool,

    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor worktree`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct WorktreeArgs {
    /// Auszuführender Worktree-Unterbefehl.
    #[command(subcommand)]
    pub befehl: WorktreeBefehl,
}

/// Unterbefehle von `kalnor worktree`.
#[derive(Debug, Subcommand)]
pub enum WorktreeBefehl {
    /// Zeigt Branch, Commits und offene Änderungen des Git-Worktrees.
    #[command(name = "status", disable_help_flag = true, help_template = HILFE_BLATT)]
    Status(WorktreeStatusArgs),
    /// Übernimmt den Aufgaben-Branch ins Basis-Repository.
    #[command(name = "merge", disable_help_flag = true, help_template = HILFE_BLATT)]
    Merge(WorktreeMergeArgs),
    /// Verwirft Git-Worktree und Aufgaben-Branch.
    #[command(name = "discard", disable_help_flag = true, help_template = HILFE_BLATT)]
    Discard(WorktreeDiscardArgs),
}

/// Argumente von `kalnor worktree status`.
#[derive(Debug, Args)]
pub struct WorktreeStatusArgs {
    /// Lauf-ID der Unterhaltung.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor worktree merge`.
#[derive(Debug, Args)]
pub struct WorktreeMergeArgs {
    /// Lauf-ID der Unterhaltung.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Nicht committete Änderungen im Worktree vor dem Merge automatisch committen.
    #[arg(long = "commit-dirty")]
    pub commit_dirty: bool,

    /// Worktree und Aufgaben-Branch nach erfolgreichem Merge behalten.
    #[arg(long = "keep")]
    pub behalten: bool,

    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor worktree discard`.
#[derive(Debug, Args)]
pub struct WorktreeDiscardArgs {
    /// Lauf-ID der Unterhaltung.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Maschinenlesbare Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor files`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct FilesArgs {
    /// Lauf-ID der Unterhaltung.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Maschinenlesbare Ausgabe (Form der Web-Route).
    #[arg(long)]
    pub json: bool,
}

/// Argumente von `kalnor export`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct ExportArgs {
    /// Lauf-ID der Unterhaltung.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Schreibt eine einzelne Ergebnisdatei (Pfad wie in `files`, höchstens 50 MiB) nach --to.
    #[arg(long, value_name = "PATH", requires = "to")]
    pub file: Option<String>,

    /// Zieldatei zu --file.
    #[arg(long, value_name = "FILE", requires = "file")]
    pub to: Option<PathBuf>,

    /// Schreibt alle Ergebnisdateien als ZIP (ohne Kompression, höchstens 200 MiB).
    #[arg(long, value_name = "OUT.zip")]
    pub zip: Option<PathBuf>,

    /// Schreibt die Antwort des Laufs als Markdown.
    #[arg(long, value_name = "OUT.md")]
    pub answer: Option<PathBuf>,

    /// Schreibt die Codeblöcke der Antwort als Dateien in diesen Ordner.
    #[arg(long = "code-blocks", value_name = "DIR")]
    pub code_blocks: Option<PathBuf>,
}

/// Argumente von `kalnor open`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct OpenArgs {
    /// Lauf-ID der Unterhaltung.
    #[arg(value_name = "RUN")]
    pub run: String,
}

/// Argumente von `kalnor selftest`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct SelbsttestArgs {
    /// Nutzt den Fake-Runner statt eines echten claude- oder codex-Aufrufs.
    #[arg(long = "offline")]
    pub ohne_live: bool,

    /// Backend: claude (Standard), codex, agy, local oder ein Anbieter der Registry (siehe `provider list`).
    #[arg(long, hide_possible_values = true, value_parser = backend_werte(), value_name = "BACKEND")]
    pub backend: Option<String>,

    /// Markdown-Protokoll; Standard im Selbsttest-Datenordner.
    #[arg(long = "log", value_name = "FILE")]
    pub protokoll: Option<PathBuf>,
}

pub use crate::backup_args::BackupArgs;

pub use crate::wissen_args::{WissenArgs, WissenBefehl};

/// Argumente fuer `kalnor hook`.
#[derive(Debug, Args)]
#[command(
    help_template = HILFE_OPTIONEN,
    disable_help_flag = true,
    subcommand_help_heading = "Unterbefehle",
    subcommand_value_name = "BEFEHL"
)]
pub struct HookArgs {
    /// Konkreter Hook-Unterbefehl.
    #[command(subcommand)]
    pub befehl: HookBefehl,
}

/// Unterbefehle fuer `kalnor hook`.
#[derive(Debug, Subcommand)]
pub enum HookBefehl {
    /// Gibt kompakten SessionStart-Kontext (Notizzahl, INDEX, Profil) auf stdout aus.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    SessionStart,
    /// Blockiert `git add` auf `.env` oder Secrets (Exit 2).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    SecretsGuard,
    /// Blockiert direkte Mutationen in `archiv/`/`archive/` ausser `git mv` (Exit 2).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    ArchiveGuard,
    /// Sichert Sitzungsende-Wissen im Hintergrund oder per `--worker`.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Flush(HookFlushArgs),
    /// Uebersetzt Antigravity-Hook-Payloads (`SessionStart`, `PreToolUse`, `Stop`).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    AgyAdapter,
}

/// Argumente fuer `kalnor hook flush`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct HookFlushArgs {
    /// Interner Worker-Modus für abgekoppelte Ausführung.
    #[arg(long, hide = true)]
    pub worker: bool,
    /// Interne Worker-Argumente.
    #[arg(hide = true, allow_hyphen_values = true)]
    pub worker_args: Vec<String>,
}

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
    /// Lokaler stdio-Vermittler fuer den Home-Assistant-Webhook.
    #[command(hide = true)]
    McpWebhook,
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
    /// Fehlende Ordner anlegen und fremde Dateien einmalig nach `*.pre-aios` sichern.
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
    /// Beschraenkt Codex-Schreibpfade auf freigegebene Scopes in diesem Wissens-Repo.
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

/// Argumente fuer `kalnor ui-check`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct UiCheckArgs {
    /// Wurzelordner des Projekts (Standard: `.`).
    #[arg(long, value_name = "DIR", default_value = ".")]
    pub root: PathBuf,
    /// Pfad zu `.kalnor/ui-profile.json` (Standard: `<root>/.kalnor/ui-profile.json`).
    #[arg(long, value_name = "FILE")]
    pub profile: Option<PathBuf>,
    /// Fallback-Preset ohne Profil-Datei (`tool-dense`, `business-clean`, `game-diegetic`).
    #[arg(long, value_name = "PRESET")]
    pub preset: Option<String>,
    /// Loopback-URL fuer das Headless-Browser-Audit (`http://127.0.0.1:...`).
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// Zielordner fuer Routen-Screenshots (`<route>_<viewport>.png`).
    #[arg(long, value_name = "DIR")]
    pub screenshots: Option<PathBuf>,
    /// Zieldatei fuer die extrahierten sichtbaren UI-Texte (Copy-Review).
    #[arg(long, value_name = "FILE")]
    pub copy_dump: Option<PathBuf>,
    /// Nur statische Stile und UI-Texte pruefen, keinen Headless-Browser starten.
    #[arg(long)]
    pub no_browser: bool,
    /// Führt für Flutter (`flutter test --no-pub`) oder WPF (`dotnet test --nologo`) die native Testsuite aus.
    #[arg(long)]
    pub native_test: bool,
    /// Maschinenlesbare JSON-Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente fuer `kalnor standards`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct StandardsArgs {
    /// Auszuführender Standards-Unterbefehl.
    #[command(subcommand)]
    pub befehl: StandardsBefehl,
}

/// Unterbefehle von `kalnor standards`.
#[derive(Debug, Subcommand)]
pub enum StandardsBefehl {
    /// Zeigt die effektiven Entwicklungsstandards (Global + Projekt-Override) und die aktive Regel-Vorschau.
    Show(StandardsShowArgs),
    /// Erklärt jeden einstellbaren Standard samt Optionen und Beispielen auf Deutsch.
    Help(StandardsHelpArgs),
    /// Prüft Commits, Versionsdateien, Changelog, Branches und ADRs deterministisch gegen aktive Standards.
    Check(StandardsCheckArgs),
}

/// Argumente fuer `kalnor standards show`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct StandardsShowArgs {
    /// Projektordner fuer optionale `.kalnor/standards.json` (Standard: `.`).
    #[arg(long, value_name = "DIR", default_value = ".")]
    pub cwd: PathBuf,
    /// Maschinenlesbare JSON-Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente fuer `kalnor standards help`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct StandardsHelpArgs {
    /// Maschinenlesbare JSON-Ausgabe (vollständiger Hilfekatalog).
    #[arg(long)]
    pub json: bool,
}

/// Argumente fuer `kalnor standards check`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct StandardsCheckArgs {
    /// Wurzelordner des Projekts (Standard: `.`).
    #[arg(long, value_name = "DIR", default_value = ".")]
    pub root: PathBuf,
    /// Zahl der letzten Nicht-Merge-Commits für `commit_style` (Standard: 5).
    #[arg(long, value_name = "N", default_value_t = 5)]
    pub commits: usize,
    /// Maschinenlesbare JSON-Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente fuer `kalnor schedule`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct ScheduleArgs {
    /// Auszuführender Zeitplan-Unterbefehl.
    #[command(subcommand)]
    pub befehl: ScheduleBefehl,
}

/// Unterbefehle von `kalnor schedule`.
#[derive(Debug, Subcommand)]
pub enum ScheduleBefehl {
    /// Listet alle konfigurierten geplanten Jobs.
    #[command(name = "list", disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    List(ScheduleListArgs),
    /// Legt einen neuen geplanten Job mit harten Sicherheitsgrenzen an.
    #[command(name = "add", disable_help_flag = true, help_template = HILFE_BLATT)]
    Add(ScheduleAddArgs),
    /// Entfernt einen geplanten Job anhand seiner ID.
    #[command(name = "remove", disable_help_flag = true, help_template = HILFE_BLATT)]
    Remove(ScheduleRemoveArgs),
    /// Prüft fällige Jobs (mit Lockfile) und führt sie über `kalnor run` aus.
    #[command(name = "run-due", disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    RunDue(ScheduleRunDueArgs),
    /// Gibt gehärtete systemd User-Units aus oder installiert sie mit `--install`.
    #[command(
        name = "systemd-unit",
        disable_help_flag = true,
        help_template = HILFE_OPTIONEN
    )]
    SystemdUnit(ScheduleSystemdUnitArgs),
}

/// Argumente fuer `kalnor schedule list`.
#[derive(Debug, Args)]
pub struct ScheduleListArgs {
    /// Maschinenlesbare JSON-Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente fuer `kalnor schedule add`.
#[derive(Debug, Args)]
pub struct ScheduleAddArgs {
    /// Eindeutige Job-ID (Slug: Kleinbuchstaben, Ziffern, `-`, `_`; 1..=64 Zeichen).
    #[arg(long, value_name = "SLUG")]
    pub id: String,

    /// Menschenlesbarer Name des Jobs (1..=120 Zeichen).
    #[arg(long, value_name = "NAME")]
    pub name: String,

    /// Absoluter Pfad zum Arbeitsverzeichnis (geschützte Ordner werden abgelehnt).
    #[arg(long, value_name = "DIR")]
    pub cwd: PathBuf,

    /// Ausführungsintervall in Minuten (5..=43200 = 30 Tage).
    #[arg(long, value_name = "MINUTES")]
    pub interval: u64,

    /// Zugriffsstufe: none, read (Standard), write oder exec.
    #[arg(
        long = "access",
        hide_possible_values = true,
        value_parser = ["none", "read", "write", "exec"],
        value_name = "ACCESS"
    )]
    pub access: Option<String>,

    /// Optionales Backend (z. B. claude, codex, agy, deepseek, kimi, local).
    #[arg(long, hide_possible_values = true, value_parser = backend_werte(), value_name = "BACKEND")]
    pub backend: Option<String>,

    /// Optionales Modell (max. 128 Zeichen).
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,

    /// API-Gegenwert in USD (max. 6 Nachkommastellen, Standard 1.00).
    /// Prüft vorab die Schätzung und danach gemeldeten Verbrauch.
    /// Verzögerte Meldungen und laufende Anfragen können das Budget überschreiten.
    #[arg(long = "budget-equiv-usd", value_name = "USD")]
    pub budget_equiv_usd: Option<String>,

    /// Job zunächst deaktiviert anlegen (`enabled: false`).
    #[arg(long)]
    pub disabled: bool,

    /// Auftragstext direkt als Option (geheimnisgefiltert).
    #[arg(long = "prompt", value_name = "TEXT", conflicts_with_all = ["prompt_stdin", "prompt"])]
    pub prompt_opt: Option<String>,

    /// Liest den Auftragstext von stdin statt über `--prompt` oder `--`.
    #[arg(long = "prompt-stdin", conflicts_with = "prompt")]
    pub prompt_stdin: bool,

    /// Maschinenlesbare JSON-Ausgabe.
    #[arg(long)]
    pub json: bool,

    /// Auftragstext nach `--`.
    #[arg(value_name = "PROMPT", last = true)]
    pub prompt: Vec<String>,
}

/// Argumente fuer `kalnor schedule remove`.
#[derive(Debug, Args)]
pub struct ScheduleRemoveArgs {
    /// ID des zu entfernenden Jobs.
    #[arg(value_name = "ID")]
    pub id: String,

    /// Maschinenlesbare JSON-Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente fuer `kalnor schedule run-due`.
#[derive(Debug, Args)]
pub struct ScheduleRunDueArgs {
    /// Listet nur fällige Jobs ohne Start und ohne Zustandsänderung.
    #[arg(long = "dry-run")]
    pub dry_run: bool,

    /// Maschinenlesbare JSON-Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente fuer `kalnor schedule systemd-unit`.
#[derive(Debug, Args)]
pub struct ScheduleSystemdUnitArgs {
    /// Schreibt Service- und Timer-Unit nach `$XDG_CONFIG_HOME/systemd/user/` (ohne `systemctl` aufzurufen).
    #[arg(long)]
    pub install: bool,

    /// Prüfintervall des systemd-Timers in Minuten (5..=43200, Standard 5).
    #[arg(long = "timer-minutes", default_value_t = 5, value_name = "MINUTES")]
    pub timer_minutes: u64,

    /// Maschinenlesbare JSON-Ausgabe.
    #[arg(long)]
    pub json: bool,
}

/// Argumente fuer `kalnor tasks`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct TasksArgs {
    /// Projektverzeichnis fuer `.kalnor/tasks/` (Standard: aktuelles Arbeitsverzeichnis).
    #[arg(long, global = true, value_name = "DIR")]
    pub cwd: Option<PathBuf>,

    /// Maschinenlesbare JSON-Ausgabe fuer Agents und Skripte.
    #[arg(long, global = true)]
    pub json: bool,

    /// Auszuführender Aufgaben-Unterbefehl.
    #[command(subcommand)]
    pub befehl: TasksBefehl,
}

/// Unterbefehle von `kalnor tasks`.
#[derive(Debug, Subcommand)]
pub enum TasksBefehl {
    /// Initialisiert `.kalnor/tasks/` im Arbeitsverzeichnis.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Init,
    /// Legt einen neuen Task mit merge-konfliktfreier Hash-ID (`at-<6hex>`) an.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Add(TasksAddArgs),
    /// Listet deterministisch alle `open`-Tasks, deren Abhängigkeiten alle `done` sind.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Ready,
    /// Übernimmt einen offenen Task atomar (Konflikt bei Doppel-Claim -> Exit 1).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Claim(TasksClaimArgs),
    /// Markiert einen Task als `done`.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Done(TasksDoneArgs),
    /// Listet Tasks (optional nach Status oder Owner gefiltert).
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    List(TasksListArgs),
    /// Zeigt Metadaten und Markdown-Body eines einzelnen Tasks.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Show(TasksShowArgs),
}

/// Argumente fuer `kalnor tasks add`.
#[derive(Debug, Args)]
pub struct TasksAddArgs {
    /// Kurzer Task-Titel.
    #[arg(value_name = "TITLE")]
    pub title: String,
    /// Optionaler Markdown-Body.
    #[arg(long, value_name = "TEXT")]
    pub body: Option<String>,
    /// Abhängige Task-IDs (`at-<6hex>`, wiederholbar oder kommagetrennt).
    #[arg(long = "depends-on", value_name = "ID", value_delimiter = ',')]
    pub depends_on: Vec<String>,
    /// Priorität 0..=9 (0 = höchste, Standard 2).
    #[arg(long, value_name = "N")]
    pub priority: Option<u8>,
    /// Optionaler Owner.
    #[arg(long, value_name = "OWNER")]
    pub owner: Option<String>,
    /// Erlaubte relative Schreibpfade (wiederholbar oder kommagetrennt).
    #[arg(long = "write-path", value_name = "PATH", value_delimiter = ',')]
    pub write_path: Vec<String>,
    /// Anfangsstatus: open (Standard), in_progress, done oder blocked.
    #[arg(long, hide_possible_values = true, value_parser = ["open", "in_progress", "done", "blocked"], value_name = "STATUS")]
    pub status: Option<String>,
}

/// Argumente fuer `kalnor tasks claim`.
#[derive(Debug, Args)]
pub struct TasksClaimArgs {
    /// Task-ID (`at-<6hex>`).
    #[arg(value_name = "ID")]
    pub id: String,
    /// Owner/Agent-Name (Standard: `$USER` oder `agent`).
    #[arg(long, value_name = "OWNER")]
    pub owner: Option<String>,
}

/// Argumente fuer `kalnor tasks done`.
#[derive(Debug, Args)]
pub struct TasksDoneArgs {
    /// Task-ID (`at-<6hex>`).
    #[arg(value_name = "ID")]
    pub id: String,
    /// Optionale Abschlussnotiz für den Markdown-Body.
    #[arg(long, value_name = "TEXT")]
    pub note: Option<String>,
}

/// Argumente fuer `kalnor tasks list`.
#[derive(Debug, Args)]
pub struct TasksListArgs {
    /// Filtert nach Status (`open`, `in_progress`, `done`, `blocked`).
    #[arg(long, hide_possible_values = true, value_parser = ["open", "in_progress", "done", "blocked"], value_name = "STATUS")]
    pub status: Option<String>,
    /// Filtert nach Owner.
    #[arg(long, value_name = "OWNER")]
    pub owner: Option<String>,
}

/// Argumente fuer `kalnor tasks show`.
#[derive(Debug, Args)]
pub struct TasksShowArgs {
    /// Task-ID (`at-<6hex>`).
    #[arg(value_name = "ID")]
    pub id: String,
}
