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

/// Arguments for `kalnor models`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct ModelsArgs {
    /// Show only models from this backend.
    #[arg(long, value_name = "BACKEND")]
    pub backend: Option<String>,
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor catalog`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct KatalogArgs {
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
    /// Connect to each server once (20-second timeout).
    #[arg(long = "check")]
    pub pruefen: bool,
    /// Compare server names with Claude and Codex.
    #[arg(long = "compare")]
    pub abgleich: bool,
}

/// Arguments for `kalnor web`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct WebArgs {
    /// Web workspace subcommand to execute.
    #[command(subcommand)]
    pub befehl: Option<WebBefehl>,

    /// Port the server binds to (default 8741; 0 = pick a free port).
    #[arg(long, global = true, value_name = "PORT")]
    pub port: Option<u16>,

    /// Port for the preview listener (default main port + 1; 0 = pick a free port).
    #[arg(long = "preview-port", global = true, value_name = "PORT")]
    pub vorschau_port: Option<u16>,

    /// Bind IP for the web listener (default 127.0.0.1; LAN RFC1918 and Tailscale 100.64.0.0/10 supported).
    #[arg(long, global = true, value_name = "IP")]
    pub bind: Option<String>,

    /// Additional allowed Host header values for remote LAN/Tailscale access (repeatable).
    #[arg(long = "allow-host", global = true, value_name = "HOST")]
    pub allow_host: Vec<String>,
}

/// Actions for the local web workspace.
#[derive(Debug, Subcommand)]
pub enum WebBefehl {
    /// Start the local web workspace.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Serve,
    /// Generate a new one-time login token.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Login,
    /// Generate a one-time token and open the workspace in a browser.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Open {
        /// Open in a standalone app window (if Chromium/Chrome/Edge is installed).
        #[arg(long)]
        app: bool,
        /// Open in the Kalnor desktop shell with inline browser; falls back to `--app` without Electron.
        #[arg(long)]
        desktop: bool,
    },
    /// Install or remove the desktop launcher (`kalnor.desktop`) for KDE/Freedesktop.
    #[command(name = "install-desktop", disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    InstallDesktop {
        /// Remove the installed desktop launcher.
        #[arg(long)]
        uninstall: bool,
    },
}

/// Arguments for `kalnor chain`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct ChainArgs {
    /// Task chain subcommand to execute.
    #[command(subcommand)]
    pub befehl: ChainBefehl,
}

/// Actions for task chains.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum ChainBefehl {
    /// Start a chain: plan, implement, verify, review, and at most one repair.
    #[command(name = "run", disable_help_flag = true, help_template = HILFE_BLATT)]
    Run(ChainRunArgs),
    /// List chains or show steps, plan, checks, and review for a chain.
    #[command(name = "status", disable_help_flag = true, help_template = HILFE_BLATT)]
    Status(ChainStatusArgs),
    /// Cancel a running chain (stops active step and check).
    #[command(name = "cancel", disable_help_flag = true, help_template = HILFE_BLATT)]
    Cancel(ChainCancelArgs),
    /// Approve a paused chain plan (`waiting_plan_approval`) and continue to implementation.
    #[command(name = "proceed", disable_help_flag = true, help_template = HILFE_BLATT)]
    Proceed(ChainProceedArgs),
    /// Report chain metrics: duration, requests, tokens, and costs by step, role, or model.
    #[command(name = "report", disable_help_flag = true, help_template = HILFE_BLATT)]
    Report(ChainReportArgs),
    /// Explain chain routing policy (read-only, starts nothing).
    #[command(name = "route", disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Route(ChainRouteArgs),
}

/// Arguments for `kalnor chain run`.
#[derive(Debug, Args)]
pub struct ChainRunArgs {
    /// Working directory for the chain.
    #[arg(long, value_name = "DIR")]
    pub cwd: PathBuf,

    /// Confidentiality class for all steps: local, subscription (default), or external.
    #[arg(long = "class", hide_possible_values = true, value_parser = ["local", "subscription", "external"], value_name = "CLASS")]
    pub klasse: Option<String>,

    /// Pin planner: BACKEND[:MODEL][@EFFORT]; otherwise chosen by router (with --route fixed: default from chains.v1.json).
    #[arg(long = "plan", value_name = "ROLE")]
    pub plan: Option<String>,

    /// Pin builder (and repair): BACKEND[:MODEL][@EFFORT]; otherwise chosen by router (with --route fixed: default from chains.v1.json).
    #[arg(long = "implement", value_name = "ROLE")]
    pub implement: Option<String>,

    /// Pin reviewer: BACKEND[:MODEL][@EFFORT]; must differ from builder; otherwise chosen by router (with --route fixed: default from chains.v1.json).
    #[arg(long = "review", value_name = "ROLE")]
    pub review: Option<String>,

    /// Planner effort level (overrides router or chains.v1.json).
    #[arg(long = "plan-effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max"], value_name = "LEVEL")]
    pub plan_effort: Option<String>,

    /// Builder effort level (overrides router or chains.v1.json).
    #[arg(long = "implement-effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max"], value_name = "LEVEL")]
    pub implement_effort: Option<String>,

    /// Reviewer effort level (overrides router or chains.v1.json).
    #[arg(long = "review-effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max"], value_name = "LEVEL")]
    pub review_effort: Option<String>,

    /// Builder access level: write (default) or exec (commands without network).
    #[arg(long = "access", hide_possible_values = true, value_parser = ["write", "exec"], value_name = "ACCESS")]
    pub zugriff: Option<String>,

    /// Check command as JSON array, repeatable, e.g. '["cargo","test","--offline"]'; otherwise .kalnor/checks.json.
    #[arg(long = "check-json", value_name = "ARGV")]
    pub check_json: Vec<String>,

    /// Number of repair rounds: 0 or 1 (default 1).
    #[arg(long = "max-repairs", value_name = "COUNT", value_parser = clap::value_parser!(u64).range(0..=1))]
    pub max_repairs: Option<u64>,

    /// Budget in USD (decimal, up to 6 fractional digits); subscription runs cost 0.
    #[arg(long = "budget-usd", value_name = "USD")]
    pub budget_usd: Option<String>,

    /// Budget on API list-price equivalent in USD (including subscriptions; like --budget-usd); only with --route auto.
    #[arg(long = "budget-equiv-usd", value_name = "USD")]
    pub budget_equiv_usd: Option<String>,

    /// Role selection: auto (default, router per step via router.v1.json) or fixed (roles from chains.v1.json).
    #[arg(long = "route", hide_possible_values = true, value_parser = ["auto", "fixed"], value_name = "MODE")]
    pub route: Option<String>,

    /// Highest tier the router may choose: policy tier name (e.g. light) or number; only with --route auto.
    #[arg(long = "max-tier", value_name = "TIER")]
    pub max_tier: Option<String>,

    /// Models the router may escalate to (MODEL or BACKEND:MODEL, without effort, comma-separated or repeated); only with --route auto.
    #[arg(long = "allow-escalation", value_name = "MODEL", value_delimiter = ',')]
    pub allow_escalation: Vec<String>,

    /// Maximum number of step runs (default 6).
    #[arg(long = "max-steps", value_name = "COUNT")]
    pub max_steps: Option<u64>,

    /// Total chain timeout in seconds (default 3600).
    #[arg(long, value_name = "SECONDS")]
    pub timeout: Option<u64>,

    /// Chain profile: full (plan -> implement -> verify -> review, default) or fast (implement -> verify without plan/review LLM).
    #[arg(long, value_name = "PROFILE")]
    pub profile: Option<String>,

    /// Allowed write path for `--profile fast` (repeatable, max 8).
    #[arg(long = "write-path", value_name = "PATH")]
    pub write_path: Vec<String>,

    /// Pause after successful planning for approval (`waiting_plan_approval`; continue with `chain proceed`).
    #[arg(long = "pause-after-plan")]
    pub pause_after_plan: bool,

    /// Read the prompt from stdin instead of after `--`.
    #[arg(long = "prompt-stdin", conflicts_with = "prompt")]
    pub prompt_stdin: bool,

    /// The prompt, after `--`.
    #[arg(value_name = "PROMPT", last = true)]
    pub prompt: Vec<String>,
}

/// Arguments for `kalnor chain status`.
#[derive(Debug, Args)]
pub struct ChainStatusArgs {
    /// Chain run ID; if omitted, lists all chains.
    #[arg(value_name = "RUN")]
    pub run: Option<String>,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor chain report`.
#[derive(Debug, Args)]
pub struct ChainReportArgs {
    /// Chain run ID; if omitted, summarizes recent chains.
    #[arg(value_name = "RUN")]
    pub run: Option<String>,

    /// Include only the last N chains (default 20; conflicts with RUN).
    #[arg(long, value_name = "N", conflicts_with = "run")]
    pub last: Option<usize>,

    /// Include only chains since this timestamp (UTC, `2026-11-13` or `2026-11-13T12:00:00Z`; conflicts with RUN).
    #[arg(long, value_name = "TS", conflicts_with = "run")]
    pub since: Option<String>,

    /// Group summary by role, model, or verdict.
    #[arg(long, value_name = "ART", hide_possible_values = true, value_parser = ["role", "model", "verdict"])]
    pub by: Option<String>,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor chain route`.
#[derive(Debug, Args)]
pub struct ChainRouteArgs {
    /// Explain router policy decisions for start scenarios, optionally with run overrides (required).
    #[arg(long)]
    pub explain: bool,

    /// Working directory for folder features; if omitted, they are treated as unknown.
    #[arg(long, value_name = "DIR")]
    pub cwd: Option<PathBuf>,

    /// Confidentiality class: local, subscription (default), or external.
    #[arg(long = "class", hide_possible_values = true, value_parser = ["local", "subscription", "external"], value_name = "CLASS")]
    pub klasse: Option<String>,

    /// Pin planner: BACKEND[:MODEL][@EFFORT].
    #[arg(long = "plan", value_name = "ROLE")]
    pub plan: Option<String>,

    /// Pin builder (and repair): BACKEND[:MODEL][@EFFORT].
    #[arg(long = "implement", value_name = "ROLE")]
    pub implement: Option<String>,

    /// Pin reviewer: BACKEND[:MODEL][@EFFORT].
    #[arg(long = "review", value_name = "ROLE")]
    pub review: Option<String>,

    /// Planner effort level.
    #[arg(long = "plan-effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max"], value_name = "LEVEL")]
    pub plan_effort: Option<String>,

    /// Builder effort level.
    #[arg(long = "implement-effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max"], value_name = "LEVEL")]
    pub implement_effort: Option<String>,

    /// Reviewer effort level.
    #[arg(long = "review-effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max"], value_name = "LEVEL")]
    pub review_effort: Option<String>,

    /// Builder access level: write (default) or exec (commands without network).
    #[arg(long = "access", hide_possible_values = true, value_parser = ["write", "exec"], value_name = "ACCESS")]
    pub zugriff: Option<String>,

    /// Highest tier the router may choose: policy tier name (e.g. light) or number.
    #[arg(long = "max-tier", value_name = "TIER")]
    pub max_tier: Option<String>,

    /// Models the router may escalate to (MODEL or BACKEND:MODEL, without effort, comma-separated or repeated).
    #[arg(long = "allow-escalation", value_name = "MODEL", value_delimiter = ',')]
    pub allow_escalation: Vec<String>,

    /// Budget in USD (decimal, up to 6 fractional digits) for actual spend.
    #[arg(long = "budget-usd", value_name = "USD")]
    pub budget_usd: Option<String>,

    /// Budget on API list-price equivalent in USD (like --budget-usd).
    #[arg(long = "budget-equiv-usd", value_name = "USD")]
    pub budget_equiv_usd: Option<String>,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor chain cancel`.
#[derive(Debug, Args)]
pub struct ChainCancelArgs {
    /// Chain run ID.
    #[arg(value_name = "RUN")]
    pub run: String,
}

/// Arguments for `kalnor chain proceed`.
#[derive(Debug, Args)]
pub struct ChainProceedArgs {
    /// Chain run ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Optional correction note for the builder (secret-filtered).
    #[arg(long, value_name = "TEXT")]
    pub note: Option<String>,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Allowed values for `--backend`: claude, codex, agy, runnable registry providers (including
/// custom entries from `providers.v1.json`), and local. Reports the reason if a custom
/// file is unusable.
fn backend_werte() -> clap::builder::ValueParser {
    clap::builder::ValueParser::new(|wert: &str| {
        crate::backend::Backend::parsen(Some(wert))
            .map(|backend| backend.name().to_owned())
            .map_err(|fehler| fehler.to_string())
    })
}

/// Arguments for `kalnor run`.
#[derive(Debug, Clone, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct RunArgs {
    /// Working directory for the run.
    #[arg(long, value_name = "DIR")]
    pub cwd: PathBuf,

    /// Backend: claude (default), codex, agy, local, or a registry provider (see `provider list`).
    #[arg(long, hide_possible_values = true, value_parser = backend_werte(), value_name = "BACKEND")]
    pub backend: Option<String>,

    /// Model; defaults: claude-haiku-5-5 (claude), gemini-pro-orchestrator-neon (agy), CLI default (codex), qwen3:8b (local).
    #[arg(long = "model", value_name = "MODEL")]
    pub modell: Option<String>,

    /// Routing mode: fixed (default, explicit --backend) or auto (15-filter router from router.v1.json incl. sidestep failover).
    #[arg(long = "route", hide_possible_values = true, value_parser = ["auto", "fixed"], value_name = "MODE")]
    pub route: Option<String>,

    /// Highest tier the router may choose (tier name like light/standard or number); only with --route auto.
    #[arg(long = "max-tier", value_name = "TIER")]
    pub max_tier: Option<String>,

    /// Budget on API list-price equivalent in USD (decimal, up to 6 fractional digits); only with --route auto.
    #[arg(long = "budget-equiv-usd", value_name = "USD")]
    pub budget_equiv_usd: Option<String>,

    /// Explain the auto-router decision without starting a run (read-only, no network); only with --route auto.
    #[arg(long = "explain")]
    pub explain: bool,

    /// Timeout in seconds; default 1800.
    #[arg(long, value_name = "SECONDS")]
    pub timeout: Option<u64>,

    /// deepseek/kimi/local only: maximum tool turns; default 20.
    #[arg(long = "max-turns", value_name = "COUNT")]
    pub max_runden: Option<usize>,

    /// Confidentiality class: local, subscription, or external.
    #[arg(long = "class", hide_possible_values = true, value_parser = ["local", "subscription", "external"], value_name = "CLASS")]
    pub klasse: Option<String>,

    /// Tool access level (same across backends): none (no tools), read (default), write (edits in working copy), or exec (also commands in sandbox).
    #[arg(long = "access", hide_possible_values = true, value_parser = ["none", "read", "write", "exec"], value_name = "ACCESS")]
    pub zugriff: Option<String>,

    /// Effort level across backends: low, medium, high, xhigh, or max (claude/agy: all; codex: up to xhigh; local: up to high if supported; deepseek/kimi: none).
    #[arg(long = "effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max"], value_name = "LEVEL")]
    pub effort: Option<String>,

    /// Service tier / speed: fast (claude and codex) or flex (codex only).
    #[arg(long = "service-tier", hide_possible_values = true, value_parser = ["fast", "flex"], value_name = "TIER")]
    pub service_tier: Option<String>,

    /// claude only: fallback model on overload (--fallback-model).
    #[arg(long = "fallback-model", value_name = "MODEL")]
    pub fallback_model: Option<String>,

    /// claude only: single-run budget in USD as a positive decimal (--max-budget-usd).
    #[arg(long = "max-budget-usd", value_name = "AMOUNT")]
    pub max_budget_usd: Option<String>,

    /// agy only: agent name for the CLI session (see `agy agents`).
    #[arg(long = "agent", value_name = "AGENT")]
    pub agent: Option<String>,

    /// agy only: send prompt as NDJSON over stdin (`--input-format stream-json`); enabled automatically for leading `-` or >32 KiB.
    #[arg(long = "stream-input")]
    pub stream_input: bool,

    /// local only: reasoning level low, medium, or high (if supported); off disables inherited level. Alias for --effort on local.
    #[arg(long, hide_possible_values = true, value_parser = ["low", "medium", "high", "off"], value_name = "LEVEL")]
    pub reasoning: Option<String>,

    /// MCP servers from the registry for this run, comma-separated or repeatable.
    #[arg(long = "mcp", value_name = "SERVER", value_delimiter = ',')]
    pub mcp: Vec<String>,

    /// Allow write tools for this server (approval per call); server must be listed in --mcp.
    #[arg(long = "mcp-write", value_name = "SERVER", value_delimiter = ',')]
    pub mcp_schreiben: Vec<String>,

    /// Allow servers without a classification in catalog.v1.json (treated as private, untrusted, and sending).
    #[arg(long = "mcp-allow-risk")]
    pub mcp_risiko: bool,

    /// Desktop session for this run: allows controlling only this app (app ID); consent covers all tools on the desktop server until --desktop-minutes expires without per-call approval. Requires --mcp desktop, --mcp-write desktop, and --desktop-minutes; claude and codex only.
    #[arg(
        long = "desktop-session",
        value_name = "APP_ID",
        requires = "desktop_minuten"
    )]
    pub desktop_sitzung: Option<String>,

    /// Desktop session duration in minutes (1 to 60) from run start.
    #[arg(
        long = "desktop-minutes",
        value_name = "N",
        requires = "desktop_sitzung"
    )]
    pub desktop_minuten: Option<u32>,

    /// Target-scoped session grant for this run (`SERVER:TARGET`): allows the selected MCP server
    /// to operate on only this LAN/system target (host, IP, node, VM, device) until
    /// --target-minutes expires without per-call prompts; missing or mismatched targets fall back to ASK.
    #[arg(
        long = "target-session",
        value_name = "SERVER:TARGET",
        requires = "target_minuten"
    )]
    pub target_sitzung: Option<String>,

    /// Target-scoped session grant duration in minutes (1 to 60) from run start.
    #[arg(long = "target-minutes", value_name = "N", requires = "target_sitzung")]
    pub target_minuten: Option<u32>,

    /// Allow read tools (read_file, search, list_directory) to return typical secret files (.env, *.pem, id_rsa, ...); blocked otherwise. Provider adapter only.
    #[arg(long = "allow-secret-files")]
    pub geheimnisdateien: bool,

    /// codex with --access exec only: allow network access for sandboxed commands (counts toward Trifecta check).
    #[arg(long = "allow-command-net")]
    pub befehle_netz: bool,

    /// Starts a host-allowlist HTTP egress proxy in the parent process (on Linux enforced inside `--unshare-net` via a bind-mounted Unix socket bridge; claude, codex, agy only).
    #[arg(long = "egress-proxy")]
    pub egress_proxy: bool,

    /// Additional allowed upstream host for `--egress-proxy` (repeatable, requires `--egress-proxy`).
    #[arg(long = "egress-allow", value_name = "HOST", requires = "egress_proxy")]
    pub egress_erlaubt: Vec<String>,

    /// Skills for this run: all (default), none, or comma-separated list.
    #[arg(long = "skills", value_name = "SELECTION")]
    pub skills: Option<String>,

    /// Explicitly enable knowledge tools (`wissen_suchen`, `wissen_lesen`) for this run (starts the gateway for claude, codex, and agy).
    #[arg(long = "wissen", conflicts_with = "kein_wissen")]
    pub wissen: bool,

    /// Disable knowledge tools (`wissen_suchen`, `wissen_lesen`) for this run.
    #[arg(long = "no-wissen")]
    pub kein_wissen: bool,

    /// Research mode (claude/codex only, requires --access none): isolated empty browser (playwrightIsolated) for reading and navigating without per-step approval; fixed tool list, no clicking or typing. Conflicts with --mcp, --mcp-write, --skills.
    #[arg(long = "research-browser")]
    pub recherche_browser: bool,

    /// Decide approvals externally without a terminal (kalnor approve, web workspace); otherwise non-TTY denies.
    #[arg(long = "approval-external")]
    pub freigabe_extern: bool,

    /// Session ID to resume (claude/codex: thread ID, provider: sess_ ID).
    #[arg(long, value_name = "SESSION")]
    pub resume: Option<String>,

    /// Isolate Git repositories in a dedicated Git worktree (`kalnor/<id>`) on write/exec.
    #[arg(long = "worktree")]
    pub worktree: bool,

    /// Optional branch name for `--worktree` (default: `kalnor/<short-id>`).
    #[arg(long = "worktree-branch", value_name = "BRANCH", requires = "worktree")]
    pub worktree_branch: Option<String>,

    /// Preceding run ID; recorded as parent_run_id in task_submitted.
    #[arg(long = "follows", value_name = "RUN")]
    pub folgt_auf: Option<String>,

    /// Follow only if the predecessor is still the tip of its branch.
    #[arg(long = "continue-conversation", hide = true, requires = "folgt_auf")]
    pub unterhaltung_fortsetzen: bool,

    /// Read the prompt from stdin instead of after `--` (for long prompts and scripts).
    #[arg(long = "prompt-stdin", conflicts_with = "prompt")]
    pub prompt_stdin: bool,

    /// Stream responses (deepseek/kimi/local and registry providers): on (also bare flag), off, or auto. Auto follows provider default and `KALNOR_STREAM=0|1`.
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

    /// Internal (task chains): file descriptor carrying a step grant nonce; only 0 (stdin).
    #[arg(long = "step-grant-fd", hide = true, value_name = "FD")]
    pub step_grant_fd: Option<u32>,

    /// Attach a PNG, JPEG, WebP, or GIF image file (repeatable).
    #[arg(long = "image", value_name = "DATEI", conflicts_with_all = ["bild_anhaenge", "step_grant_fd"])]
    pub bild_dateien: Vec<PathBuf>,

    /// Internal (web workspace): identifier of an uploaded image attachment (32 hex chars).
    #[arg(long = "image-attachment", hide = true, value_name = "ID")]
    pub bild_anhaenge: Vec<String>,

    /// The prompt, after `--`.
    #[arg(value_name = "PROMPT", last = true)]
    pub prompt: Vec<String>,
}

/// Arguments for `kalnor approve`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct ApproveArgs {
    /// Run ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Approval ID from the approval_requested event (apr_...).
    #[arg(value_name = "APPROVAL")]
    pub approval: String,

    /// Allow the call.
    #[arg(long, conflicts_with = "deny", required_unless_present = "deny")]
    pub allow: bool,

    /// Deny the call.
    #[arg(long)]
    pub deny: bool,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor mcp-proxy`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct McpProxyArgs {
    /// Broker Unix socket path (created by the run).
    #[arg(long, value_name = "PATH")]
    pub socket: PathBuf,
}

/// Arguments for `kalnor chat`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct ChatArgs {
    /// Backend: claude (default), codex, agy, local, or a registry provider (see `provider list`).
    #[arg(long, hide_possible_values = true, value_parser = backend_werte(), value_name = "BACKEND")]
    pub backend: Option<String>,

    /// Model; defaults to the backend's default model.
    #[arg(long = "model", value_name = "MODEL")]
    pub modell: Option<String>,

    /// Tool access level: none, read (default), write, or exec.
    #[arg(long = "access", hide_possible_values = true, value_parser = ["none", "read", "write", "exec"], value_name = "ACCESS")]
    pub zugriff: Option<String>,

    /// Reasoning effort for the selected model; off uses the default.
    #[arg(long, visible_alias = "effort", hide_possible_values = true, value_parser = ["low", "medium", "high", "xhigh", "max", "off"], value_name = "LEVEL")]
    pub reasoning: Option<String>,

    /// Speed/cost tier (codex: fast|flex; claude: fast).
    #[arg(long = "service-tier", hide_possible_values = true, value_parser = ["fast", "flex"], value_name = "TIER")]
    pub service_tier: Option<String>,

    /// Working directory; defaults to the current directory.
    #[arg(long, value_name = "DIR")]
    pub cwd: Option<PathBuf>,

    /// Resume the conversation with this run ID.
    #[arg(long, value_name = "RUN", conflicts_with = "weiter")]
    pub resume: Option<String>,

    /// Resume the latest conversation in the working directory.
    #[arg(long = "continue")]
    pub weiter: bool,

    /// Display reply while streaming: always (even without TTY), auto (default: TTY only; provider default), or never.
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

/// Arguments for `kalnor status`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct StatusArgs {
    /// Run ID; if omitted, lists all runs.
    #[arg(value_name = "RUN")]
    pub run: Option<String>,
}

/// Arguments for `kalnor events`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct EventsArgs {
    /// Run ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Output events as JSON Lines.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor search`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct SearchArgs {
    /// Search query (full-text search over prompts, replies, tools, and errors).
    #[arg(value_name = "QUERY")]
    pub query: String,

    /// Maximum number of matches (1..=200, default 20).
    #[arg(long, default_value_t = 20, value_name = "N")]
    pub limit: usize,

    /// Optionally restrict to a backend (e.g. claude, codex, agy, deepseek, kimi, local, chain).
    #[arg(long, value_name = "BACKEND")]
    pub backend: Option<String>,

    /// Optionally restrict to a project/folder path substring.
    #[arg(long = "project", value_name = "PATH")]
    pub projekt: Option<String>,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor kill`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct KillArgs {
    /// Run ID.
    #[arg(value_name = "RUN")]
    pub run: String,
}

/// Arguments for `kalnor recover`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct RecoverArgs {
    /// Wait until no surviving processes remain.
    #[arg(long = "wait")]
    pub warten: bool,

    /// Clean up only this run.
    #[arg(long, value_name = "RUN")]
    pub run: Option<String>,
}

/// Arguments for `kalnor resolve`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct ResolveArgs {
    /// Run ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Target state: cancelled-by-operator, tombstoned, or superseded.
    #[arg(hide_possible_values = true, value_parser = ["cancelled-by-operator", "tombstoned", "superseded"], value_name = "STATE")]
    pub zustand: String,

    /// Non-empty reason.
    #[arg(long = "reason", value_name = "TEXT")]
    pub grund: String,
}

/// Arguments for `kalnor report`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct ReportArgs {
    /// Break down usage by backend and model (shorthand for `--by model`).
    #[arg(long, conflicts_with_all = ["von", "bis", "by"])]
    pub by_model: bool,

    /// Grouping: by system (backend), by model, or by month.
    #[arg(long, value_parser = ["system", "model", "month"], conflicts_with_all = ["von", "bis"])]
    pub by: Option<String>,

    /// Time period (UTC; week starts Monday).
    #[arg(long, value_parser = ["today", "week", "month", "all"], conflicts_with_all = ["von", "bis"])]
    pub period: Option<String>,
    /// Report only this run.
    #[arg(long, value_name = "RUN")]
    pub run: Option<String>,

    /// Usage origin: Kalnor ledger, external sessions (Claude Code, Codex), or both.
    #[arg(long, value_parser = ["all", "kalnor", "external"], conflicts_with_all = ["von", "bis"])]
    pub origin: Option<String>,

    /// Lower timestamp bound (RFC 3339, UTC).
    #[arg(long = "from", value_name = "TS")]
    pub von: Option<String>,

    /// Upper timestamp bound (RFC 3339, UTC).
    #[arg(long = "to", value_name = "TS")]
    pub bis: Option<String>,

    /// Output report as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor quota`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct QuotaArgs {
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
    /// Re-query sources bypassing the cache.
    #[arg(long)]
    pub refresh: bool,
}

/// Arguments for `kalnor provider`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct ProviderArgs {
    /// Provider subcommand to execute.
    #[command(subcommand)]
    pub befehl: ProviderBefehl,
}

/// Actions for `kalnor provider`.
#[derive(Debug, Subcommand)]
pub enum ProviderBefehl {
    /// List registry providers (built-in and from providers.v1.json) with host, key, and notes.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    List(ProviderListArgs),
    /// Show a provider with dialect, error codes, retries, and models.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Show(ProviderShowArgs),
    /// Validate registry, router policy, and pricing (offline, read-only); exit code 2 on error.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Check(ProviderCheckArgs),
}

/// Arguments for `kalnor provider list`.
#[derive(Debug, Args)]
pub struct ProviderListArgs {
    /// Machine-readable JSON output (matches `GET /api/providers`).
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor provider show`.
#[derive(Debug, Args)]
pub struct ProviderShowArgs {
    /// Provider identifier.
    #[arg(value_name = "ID")]
    pub id: String,
    /// Machine-readable JSON output (matches `GET /api/providers/{id}`).
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor provider check`.
#[derive(Debug, Args)]
pub struct ProviderCheckArgs {
    /// Machine-readable JSON output (matches `GET /api/providers/check`).
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor settings`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct SettingsArgs {
    /// Settings subcommand to execute.
    #[command(subcommand)]
    pub befehl: Option<SettingsBefehl>,
    /// Machine-readable JSON output (matches `GET /api/settings`).
    #[arg(long)]
    pub json: bool,
    /// Re-run program version checks (bypassing the 60-second cache).
    #[arg(long)]
    pub refresh: bool,
}

/// Actions for `kalnor settings`.
#[derive(Debug, Subcommand)]
pub enum SettingsBefehl {
    /// Show how to configure a backend (steps, commands, privacy).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Help(SettingsHelpArgs),
    /// Check an API provider key or codex connectivity (queries exactly one backend).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Check(SettingsCheckArgs),
    /// Add detected local servers to the server list (preview, then confirm).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Adopt(SettingsPlanArgs),
    /// Apply a saved plan (preview, then confirm).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Apply(SettingsApplyArgs),
    /// Show server list change history; `history show` displays fields of a change.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    History(SettingsHistoryArgs),
    /// Undo a change (defaults to latest), with preview and confirmation.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Undo(SettingsUndoArgs),
    /// Show GPUs, VRAM usage, RAM, CPU, free disk space, and model VRAM budget (read-only).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Hardware(SettingsHardwareArgs),
    /// Suggest better parameters for a managed llama.cpp server (preview, then confirm).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Optimize(SettingsOptimizeArgs),
}

/// Arguments for `kalnor settings optimize`.
#[derive(Debug, Args)]
pub struct SettingsOptimizeArgs {
    /// Name of the managed server (see `local status`).
    #[arg(long, value_name = "NAME")]
    pub server: String,
    /// Target: speed (16384 context), balanced (default, 32768), or context (largest fitting context).
    #[arg(long, value_name = "ZIEL", default_value = "balanced", value_parser = ["speed", "balanced", "context"])]
    pub target: String,
    /// Apply without prompting (required non-interactively except with --json).
    #[arg(long)]
    pub yes: bool,
    /// Print the plan only (matches `POST /api/settings/plans`) without writing.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor settings hardware`.
#[derive(Debug, Args)]
pub struct SettingsHardwareArgs {
    /// NVIDIA GPU index for budget calculation (default 0).
    #[arg(long, value_name = "N", default_value_t = 0, value_parser = clap::value_parser!(u32).range(0..=15))]
    pub gpu: u32,
    /// Bypass cache (interactive terminal calls always read fresh).
    #[arg(long)]
    pub refresh: bool,
    /// Machine-readable JSON output (matches `GET /api/settings/hardware`).
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor settings adopt`.
#[derive(Debug, Args)]
pub struct SettingsPlanArgs {
    /// Apply without prompting (required non-interactively except with --json).
    #[arg(long)]
    pub yes: bool,
    /// Print the plan only (matches `POST /api/settings/plans`) without writing.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor settings apply`.
#[derive(Debug, Args)]
pub struct SettingsApplyArgs {
    /// Plan ID (`p-` followed by 12 hex characters).
    #[arg(value_name = "PLAN_ID")]
    pub plan_id: String,
    /// Bind apply to the displayed plan hash (`plan_sha256`).
    #[arg(long, value_name = "HASH")]
    pub sha256: Option<String>,
    /// Apply without prompting (required non-interactively).
    #[arg(long)]
    pub yes: bool,
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor settings history`.
#[derive(Debug, Args)]
pub struct SettingsHistoryArgs {
    /// Optional subcommand for change history.
    #[command(subcommand)]
    pub befehl: Option<SettingsHistoryBefehl>,
    /// Machine-readable JSON output (matches `GET /api/settings/history`).
    #[arg(long)]
    pub json: bool,
}

/// Actions for `kalnor settings history`.
#[derive(Debug, Subcommand)]
pub enum SettingsHistoryBefehl {
    /// Show before/after fields of a change.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Show(SettingsHistoryShowArgs),
}

/// Arguments for `kalnor settings history show`.
#[derive(Debug, Args)]
pub struct SettingsHistoryShowArgs {
    /// Change ID (`c-` followed by digits).
    #[arg(value_name = "CHANGE_ID")]
    pub change_id: String,
    /// Machine-readable JSON output (matches `GET /api/settings/history/{change_id}`).
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor settings undo`.
#[derive(Debug, Args)]
pub struct SettingsUndoArgs {
    /// Change ID; defaults to the latest change.
    #[arg(value_name = "CHANGE_ID")]
    pub change_id: Option<String>,
    /// Apply without prompting (required non-interactively except with --json).
    #[arg(long)]
    pub yes: bool,
    /// Print the plan only without writing.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor settings help`.
#[derive(Debug, Args)]
pub struct SettingsHelpArgs {
    /// Backend: claude, codex, agy, local, or a registry provider (see `provider list`).
    #[arg(value_name = "BACKEND")]
    pub backend: String,
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor settings check`.
#[derive(Debug, Args)]
pub struct SettingsCheckArgs {
    /// Backend: codex or an API provider with balance check (deepseek, kimi).
    #[arg(value_name = "BACKEND")]
    pub backend: String,
    /// Machine-readable JSON output (matches `POST /api/settings/backends/{backend}/check`).
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor usage`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct UsageArgs {
    /// Usage subcommand to execute.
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
    Import(UsageImportArgs),
    /// List imported machines with period, row count, and import timestamp.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Archive(UsageArchiveArgs),
    /// Remove archive rows for a machine (requires --yes).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Forget(UsageForgetArgs),
    /// Sync local usage data with an optional sync folder or Git repo.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Sync(UsageSyncArgs),
    /// Import historical usage events from a (backup) ledger.sqlite into the usage archive.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    ImportLedger(UsageImportLedgerArgs),
}

/// Arguments for `kalnor usage import`.
#[derive(Debug, Args)]
pub struct UsageImportArgs {
    /// Archive file (JSON, max 64 MiB).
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
    /// Alternate path to sync folder/repo (overrides `sources.json:usage_sync.path`).
    #[arg(long, value_name = "DIR")]
    pub path: Option<PathBuf>,
    /// Alternate machine ID (overrides `sources.json:usage_sync.machine_id`).
    #[arg(long, value_name = "ID")]
    pub machine: Option<String>,
    /// Also export a historical `ledger.sqlite` into the sync.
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
    /// Path to the historical `ledger.sqlite`.
    #[arg(value_name = "FILE")]
    pub datei: PathBuf,
    /// Machine name in the usage archive (default: `<machine>-history`).
    #[arg(long, value_name = "ID")]
    pub machine: Option<String>,
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor local`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct LocalArgs {
    /// Local server subcommand to execute.
    #[command(subcommand)]
    pub befehl: LocalBefehl,
}

/// Actions for `kalnor local`.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum LocalBefehl {
    /// List servers with kind, address, reachability, models, and loaded model.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    List(LocalListArgs),
    /// Add a server to local-servers.json (loopback only).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Add(LocalAddArgs),
    /// Remove a server from local-servers.json.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Remove(LocalRemoveArgs),
    /// Start a managed llama.cpp server (waits until /health returns ok).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Start(crate::llama::befehl::LocalStartArgs),
    /// Stop a managed llama.cpp server.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Stop(crate::llama::befehl::LocalStopArgs),
    /// Show status of managed llama.cpp servers.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Status(crate::llama::befehl::LocalStatusArgs),
    /// Benchmark prompt and generation throughput across local servers (Ollama and managed).
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Bench(crate::llama::befehl::LocalBenchArgs),
    /// Suggest gpu_layers, cpu_moe, and ctx for a model (read-only).
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Suggest(crate::llama::befehl::LocalSuggestArgs),
}

/// Arguments for `kalnor local list`.
#[derive(Debug, Args)]
pub struct LocalListArgs {
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor local add`.
#[derive(Debug, Args)]
pub struct LocalAddArgs {
    /// Server name (a-z, 0-9, - and _); used as model prefix.
    #[arg(value_name = "NAME")]
    pub name: String,
    /// Server kind: ollama, strata, lmstudio, llamacpp, or openai.
    #[arg(long, hide_possible_values = true, value_parser = ["ollama", "strata", "lmstudio", "llamacpp", "openai"], value_name = "KIND", required_unless_present = "model")]
    pub kind: Option<String>,
    /// Server URL (loopback only), e.g. http://127.0.0.1:8090; optional with --model (free port starting at 8091).
    #[arg(long, value_name = "URL", required_unless_present = "model")]
    pub url: Option<String>,
    /// Replace an existing server with the same name (errors otherwise).
    #[arg(long)]
    pub replace: bool,
    /// If server list is missing, apply preview without prompting (required non-interactively).
    #[arg(long)]
    pub yes: bool,
    /// Options for a managed local server.
    #[command(flatten)]
    pub verwaltet: crate::llama::befehl::VerwaltetArgs,
}

/// Arguments for `kalnor local remove`.
#[derive(Debug, Args)]
pub struct LocalRemoveArgs {
    /// Server name.
    #[arg(value_name = "NAME")]
    pub name: String,
}

/// Arguments for `kalnor changes`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct AenderungenArgs {
    /// Conversation run ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Machine-readable JSON output (matches web route).
    #[arg(long)]
    pub json: bool,

    /// Show only the diff for a relative path.
    #[arg(long, value_name = "PATH")]
    pub diff: Option<PathBuf>,
}

/// Arguments for `kalnor apply`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct UebernehmenArgs {
    /// Conversation run ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Overwrite unconfirmed conflicts.
    #[arg(long = "force-conflicts")]
    pub trotz_konflikt: bool,

    /// Apply only the previously inspected state (SHA-256).
    #[arg(long = "state", value_name = "HASH")]
    pub stand: Option<String>,

    /// Apply only the specified relative file paths in full (repeatable).
    #[arg(long = "file", value_name = "PATH")]
    pub dateien: Vec<String>,

    /// Apply only the specified text hunks (`<path>:<index>`, 0-based, repeatable).
    #[arg(long = "hunk", value_name = "PATH:INDEX")]
    pub hunks: Vec<String>,

    /// Undo the last apply (unmodified files only).
    #[arg(
        long = "undo",
        conflicts_with_all = ["trotz_konflikt", "stand", "dateien", "hunks"]
    )]
    pub rueckgaengig: bool,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor discard`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct VerwerfenArgs {
    /// Conversation run ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Undo the last discard (as long as no new changes exist).
    #[arg(long = "undo")]
    pub rueckgaengig: bool,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor worktree`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct WorktreeArgs {
    /// Worktree subcommand to execute.
    #[command(subcommand)]
    pub befehl: WorktreeBefehl,
}

/// Subcommands for `kalnor worktree`.
#[derive(Debug, Subcommand)]
pub enum WorktreeBefehl {
    /// Show branch, commits, and pending changes of the Git worktree.
    #[command(name = "status", disable_help_flag = true, help_template = HILFE_BLATT)]
    Status(WorktreeStatusArgs),
    /// Merge the task branch into the base repository.
    #[command(name = "merge", disable_help_flag = true, help_template = HILFE_BLATT)]
    Merge(WorktreeMergeArgs),
    /// Discard the Git worktree and task branch.
    #[command(name = "discard", disable_help_flag = true, help_template = HILFE_BLATT)]
    Discard(WorktreeDiscardArgs),
}

/// Arguments for `kalnor worktree status`.
#[derive(Debug, Args)]
pub struct WorktreeStatusArgs {
    /// Conversation run ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor worktree merge`.
#[derive(Debug, Args)]
pub struct WorktreeMergeArgs {
    /// Conversation run ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Automatically commit uncommitted worktree changes before merging.
    #[arg(long = "commit-dirty")]
    pub commit_dirty: bool,

    /// Keep the worktree and task branch after a successful merge.
    #[arg(long = "keep")]
    pub behalten: bool,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor worktree discard`.
#[derive(Debug, Args)]
pub struct WorktreeDiscardArgs {
    /// Conversation run ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor files`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct FilesArgs {
    /// Conversation run ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Machine-readable JSON output (matches web route).
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor export`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct ExportArgs {
    /// Conversation run ID.
    #[arg(value_name = "RUN")]
    pub run: String,

    /// Write a single output file (path as in `files`, max 50 MiB) to --to.
    #[arg(long, value_name = "PATH", requires = "to")]
    pub file: Option<String>,

    /// Destination file for --file.
    #[arg(long, value_name = "FILE", requires = "file")]
    pub to: Option<PathBuf>,

    /// Write all output files as a ZIP archive (uncompressed, max 200 MiB).
    #[arg(long, value_name = "OUT.zip")]
    pub zip: Option<PathBuf>,

    /// Write the run's reply as Markdown.
    #[arg(long, value_name = "OUT.md")]
    pub answer: Option<PathBuf>,

    /// Write code blocks from the reply as files into this directory.
    #[arg(long = "code-blocks", value_name = "DIR")]
    pub code_blocks: Option<PathBuf>,
}

/// Arguments for `kalnor open`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_BLATT, disable_help_flag = true)]
pub struct OpenArgs {
    /// Conversation run ID.
    #[arg(value_name = "RUN")]
    pub run: String,
}

/// Arguments for `kalnor selftest`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct SelbsttestArgs {
    /// Use the fake runner instead of calling real claude or codex.
    #[arg(long = "offline")]
    pub ohne_live: bool,

    /// Backend: claude (default), codex, agy, local, or a registry provider (see `provider list`).
    #[arg(long, hide_possible_values = true, value_parser = backend_werte(), value_name = "BACKEND")]
    pub backend: Option<String>,

    /// Markdown log path; defaults to the selftest data directory.
    #[arg(long = "log", value_name = "FILE")]
    pub protokoll: Option<PathBuf>,
}

pub use crate::backup_args::BackupArgs;

pub use crate::wissen_args::{WissenArgs, WissenBefehl};

/// Arguments for `kalnor hook`.
#[derive(Debug, Args)]
#[command(
    help_template = HILFE_OPTIONEN,
    disable_help_flag = true,
    subcommand_help_heading = "Subcommands",
    subcommand_value_name = "COMMAND"
)]
pub struct HookArgs {
    /// Hook subcommand to execute.
    #[command(subcommand)]
    pub befehl: HookBefehl,
}

/// Subcommands for `kalnor hook`.
#[derive(Debug, Subcommand)]
pub enum HookBefehl {
    /// Print compact SessionStart context (note count, INDEX, profile) to stdout.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    SessionStart,
    /// Block `git add` on `.env` or secrets (exit 2).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    SecretsGuard,
    /// Block direct mutations in `archiv/`/`archive/` except `git mv` (exit 2).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    ArchiveGuard,
    /// Flush session-end knowledge in the background or via `--worker`.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Flush(HookFlushArgs),
    /// Translate Antigravity hook payloads (`SessionStart`, `PreToolUse`, `Stop`).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    AgyAdapter,
}

/// Arguments for `kalnor hook flush`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct HookFlushArgs {
    /// Internal worker mode for detached execution.
    #[arg(long, hide = true)]
    pub worker: bool,
    /// Internal worker arguments.
    #[arg(hide = true, allow_hyphen_values = true)]
    pub worker_args: Vec<String>,
}

/// Arguments for `kalnor env`.
#[derive(Debug, Args)]
#[command(
    help_template = HILFE_OPTIONEN,
    disable_help_flag = true,
    subcommand_help_heading = "Subcommands",
    subcommand_value_name = "COMMAND"
)]
pub struct EnvArgs {
    /// Environment subcommand to execute.
    #[command(subcommand)]
    pub befehl: EnvBefehl,
}

/// Subcommands for `kalnor env`.
#[derive(Debug, Subcommand)]
pub enum EnvBefehl {
    /// Local stdio relay for the Home Assistant webhook.
    #[command(hide = true)]
    McpWebhook,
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
    /// Create missing directories and back up foreign files once to `*.pre-aios`.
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
    /// Restrict Codex write paths to allowed scopes in this knowledge repo.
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
    /// Print result only without writing under `KALNOR_DATA/inventory/`.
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

/// Arguments for `kalnor ui-check`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct UiCheckArgs {
    /// Project root directory (default: `.`).
    #[arg(long, value_name = "DIR", default_value = ".")]
    pub root: PathBuf,
    /// Path to `.kalnor/ui-profile.json` (default: `<root>/.kalnor/ui-profile.json`).
    #[arg(long, value_name = "FILE")]
    pub profile: Option<PathBuf>,
    /// Fallback preset when no profile file exists (`tool-dense`, `business-clean`, `game-diegetic`).
    #[arg(long, value_name = "PRESET")]
    pub preset: Option<String>,
    /// Loopback URL for headless browser audit (`http://127.0.0.1:...`).
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// Output directory for route screenshots (`<route>_<viewport>.png`).
    #[arg(long, value_name = "DIR")]
    pub screenshots: Option<PathBuf>,
    /// Output file for extracted visible UI copy (copy review).
    #[arg(long, value_name = "FILE")]
    pub copy_dump: Option<PathBuf>,
    /// Check static styles and UI copy only without launching a headless browser.
    #[arg(long)]
    pub no_browser: bool,
    /// Run the native test suite for Flutter (`flutter test --no-pub`) or WPF (`dotnet test --nologo`).
    #[arg(long)]
    pub native_test: bool,
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor standards`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct StandardsArgs {
    /// Standards subcommand to execute.
    #[command(subcommand)]
    pub befehl: StandardsBefehl,
}

/// Subcommands for `kalnor standards`.
#[derive(Debug, Subcommand)]
pub enum StandardsBefehl {
    /// Show effective development standards (global + project override) and active rule preview.
    Show(StandardsShowArgs),
    /// Explain each configurable standard with options and examples.
    Help(StandardsHelpArgs),
    /// Deterministically check commits, version files, changelog, branches, and ADRs against active standards.
    Check(StandardsCheckArgs),
}

/// Arguments for `kalnor standards show`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct StandardsShowArgs {
    /// Project directory for optional `.kalnor/standards.json` (default: `.`).
    #[arg(long, value_name = "DIR", default_value = ".")]
    pub cwd: PathBuf,
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor standards help`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct StandardsHelpArgs {
    /// Machine-readable JSON output (full help catalog).
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor standards check`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OPTIONEN, disable_help_flag = true)]
pub struct StandardsCheckArgs {
    /// Project root directory (default: `.`).
    #[arg(long, value_name = "DIR", default_value = ".")]
    pub root: PathBuf,
    /// Number of recent non-merge commits to check for `commit_style` (default: 5).
    #[arg(long, value_name = "N", default_value_t = 5)]
    pub commits: usize,
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor schedule`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct ScheduleArgs {
    /// Schedule subcommand to execute.
    #[command(subcommand)]
    pub befehl: ScheduleBefehl,
}

/// Subcommands for `kalnor schedule`.
#[derive(Debug, Subcommand)]
pub enum ScheduleBefehl {
    /// List all configured scheduled jobs.
    #[command(name = "list", disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    List(ScheduleListArgs),
    /// Add a new scheduled job with strict safety limits.
    #[command(name = "add", disable_help_flag = true, help_template = HILFE_BLATT)]
    Add(ScheduleAddArgs),
    /// Remove a scheduled job by ID.
    #[command(name = "remove", disable_help_flag = true, help_template = HILFE_BLATT)]
    Remove(ScheduleRemoveArgs),
    /// Check due jobs (with lockfile) and run them via `kalnor run`.
    #[command(name = "run-due", disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    RunDue(ScheduleRunDueArgs),
    /// Print hardened systemd user units or install them with `--install`.
    #[command(
        name = "systemd-unit",
        disable_help_flag = true,
        help_template = HILFE_OPTIONEN
    )]
    SystemdUnit(ScheduleSystemdUnitArgs),
}

/// Arguments for `kalnor schedule list`.
#[derive(Debug, Args)]
pub struct ScheduleListArgs {
    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor schedule add`.
#[derive(Debug, Args)]
pub struct ScheduleAddArgs {
    /// Unique job ID (slug: lowercase letters, digits, `-`, `_`; 1..=64 chars).
    #[arg(long, value_name = "SLUG")]
    pub id: String,

    /// Human-readable job name (1..=120 chars).
    #[arg(long, value_name = "NAME")]
    pub name: String,

    /// Absolute path to working directory (protected folders are rejected).
    #[arg(long, value_name = "DIR")]
    pub cwd: PathBuf,

    /// Run interval in minutes (5..=43200 = 30 days).
    #[arg(long, value_name = "MINUTES")]
    pub interval: u64,

    /// Access level: none, read (default), write, or exec.
    #[arg(
        long = "access",
        hide_possible_values = true,
        value_parser = ["none", "read", "write", "exec"],
        value_name = "ACCESS"
    )]
    pub access: Option<String>,

    /// Optional backend (e.g. claude, codex, agy, deepseek, kimi, local).
    #[arg(long, hide_possible_values = true, value_parser = backend_werte(), value_name = "BACKEND")]
    pub backend: Option<String>,

    /// Optional model (max 128 chars).
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,

    /// API equivalent budget in USD (up to 6 fractional digits, default 1.00).
    /// Checks the estimate beforehand and reported usage afterward.
    /// Delayed reports and in-flight requests may exceed the budget.
    #[arg(long = "budget-equiv-usd", value_name = "USD")]
    pub budget_equiv_usd: Option<String>,

    /// Create the job initially disabled (`enabled: false`).
    #[arg(long)]
    pub disabled: bool,

    /// Prompt text as a flag (secret-filtered).
    #[arg(long = "prompt", value_name = "TEXT", conflicts_with_all = ["prompt_stdin", "prompt"])]
    pub prompt_opt: Option<String>,

    /// Read prompt text from stdin instead of `--prompt` or `--`.
    #[arg(long = "prompt-stdin", conflicts_with = "prompt")]
    pub prompt_stdin: bool,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,

    /// Prompt text after `--`.
    #[arg(value_name = "PROMPT", last = true)]
    pub prompt: Vec<String>,
}

/// Arguments for `kalnor schedule remove`.
#[derive(Debug, Args)]
pub struct ScheduleRemoveArgs {
    /// ID of the job to remove.
    #[arg(value_name = "ID")]
    pub id: String,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor schedule run-due`.
#[derive(Debug, Args)]
pub struct ScheduleRunDueArgs {
    /// List due jobs only without starting them or modifying state.
    #[arg(long = "dry-run")]
    pub dry_run: bool,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor schedule systemd-unit`.
#[derive(Debug, Args)]
pub struct ScheduleSystemdUnitArgs {
    /// Write service and timer units to `$XDG_CONFIG_HOME/systemd/user/` (without calling `systemctl`).
    #[arg(long)]
    pub install: bool,

    /// systemd timer check interval in minutes (5..=43200, default 5).
    #[arg(long = "timer-minutes", default_value_t = 5, value_name = "MINUTES")]
    pub timer_minutes: u64,

    /// Machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `kalnor tasks`.
#[derive(Debug, Args)]
#[command(help_template = HILFE_OBEN, disable_help_flag = true)]
pub struct TasksArgs {
    /// Project directory for `.kalnor/tasks/` (default: current working directory).
    #[arg(long, global = true, value_name = "DIR")]
    pub cwd: Option<PathBuf>,

    /// Machine-readable JSON output for agents and scripts.
    #[arg(long, global = true)]
    pub json: bool,

    /// Tasks subcommand to execute.
    #[command(subcommand)]
    pub befehl: TasksBefehl,
}

/// Subcommands for `kalnor tasks`.
#[derive(Debug, Subcommand)]
pub enum TasksBefehl {
    /// Initialize `.kalnor/tasks/` in the working directory.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Init,
    /// Add a new task with a merge-friendly hash ID (`at-<6hex>`).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Add(TasksAddArgs),
    /// Deterministically list all `open` tasks whose dependencies are all `done`.
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    Ready,
    /// Atomically claim an open task (conflict on double claim -> exit 1).
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Claim(TasksClaimArgs),
    /// Mark a task as `done`.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Done(TasksDoneArgs),
    /// List tasks (optionally filtered by status or owner).
    #[command(disable_help_flag = true, help_template = HILFE_OPTIONEN)]
    List(TasksListArgs),
    /// Show metadata and Markdown body of a single task.
    #[command(disable_help_flag = true, help_template = HILFE_BLATT)]
    Show(TasksShowArgs),
}

/// Arguments for `kalnor tasks add`.
#[derive(Debug, Args)]
pub struct TasksAddArgs {
    /// Short task title.
    #[arg(value_name = "TITLE")]
    pub title: String,
    /// Optional Markdown body.
    #[arg(long, value_name = "TEXT")]
    pub body: Option<String>,
    /// Dependency task IDs (`at-<6hex>`, repeatable or comma-separated).
    #[arg(long = "depends-on", value_name = "ID", value_delimiter = ',')]
    pub depends_on: Vec<String>,
    /// Priority 0..=9 (0 = highest, default 2).
    #[arg(long, value_name = "N")]
    pub priority: Option<u8>,
    /// Optional owner.
    #[arg(long, value_name = "OWNER")]
    pub owner: Option<String>,
    /// Allowed relative write paths (repeatable or comma-separated).
    #[arg(long = "write-path", value_name = "PATH", value_delimiter = ',')]
    pub write_path: Vec<String>,
    /// Initial status: open (default), in_progress, done, or blocked.
    #[arg(long, hide_possible_values = true, value_parser = ["open", "in_progress", "done", "blocked"], value_name = "STATUS")]
    pub status: Option<String>,
}

/// Arguments for `kalnor tasks claim`.
#[derive(Debug, Args)]
pub struct TasksClaimArgs {
    /// Task ID (`at-<6hex>`).
    #[arg(value_name = "ID")]
    pub id: String,
    /// Owner/agent name (default: `$USER` or `agent`).
    #[arg(long, value_name = "OWNER")]
    pub owner: Option<String>,
}

/// Arguments for `kalnor tasks done`.
#[derive(Debug, Args)]
pub struct TasksDoneArgs {
    /// Task ID (`at-<6hex>`).
    #[arg(value_name = "ID")]
    pub id: String,
    /// Optional completion note for the Markdown body.
    #[arg(long, value_name = "TEXT")]
    pub note: Option<String>,
}

/// Arguments for `kalnor tasks list`.
#[derive(Debug, Args)]
pub struct TasksListArgs {
    /// Filter by status (`open`, `in_progress`, `done`, `blocked`).
    #[arg(long, hide_possible_values = true, value_parser = ["open", "in_progress", "done", "blocked"], value_name = "STATUS")]
    pub status: Option<String>,
    /// Filter by owner.
    #[arg(long, value_name = "OWNER")]
    pub owner: Option<String>,
}

/// Arguments for `kalnor tasks show`.
#[derive(Debug, Args)]
pub struct TasksShowArgs {
    /// Task ID (`at-<6hex>`).
    #[arg(value_name = "ID")]
    pub id: String,
}

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::CommandFactory;

    fn pruefe_befehl_rekursiv(cmd: &mut clap::Command, pfad: &str, verboten: &[&str]) {
        let hilfe = cmd.render_long_help().to_string();
        assert!(
            !hilfe
                .chars()
                .any(|c| matches!(c, 'ä' | 'ö' | 'ü' | 'Ä' | 'Ö' | 'Ü' | 'ß')),
            "German umlaut in CLI --help for `{pfad}`:\n{hilfe}"
        );
        for wort in verboten {
            assert!(
                !hilfe.contains(wort),
                "German word {wort:?} in CLI --help for `{pfad}`:\n{hilfe}"
            );
        }
        for sub in cmd.get_subcommands_mut() {
            let name = sub.get_name().to_owned();
            if name == "help" {
                continue;
            }
            let naechster = format!("{pfad} {name}");
            pruefe_befehl_rekursiv(sub, &naechster, verboten);
        }
    }

    #[test]
    fn alle_cli_hilfen_sind_englisch_ohne_umlaute() {
        let verboten = [
            "Verteilt ",
            "Verlinkt ",
            "Registriert ",
            "Konfiguriert ",
            "Richtet ",
            "Argumente fuer",
            "Unterbefehle fuer",
            "Abweichender Pfad",
            "Fehlende Ordner",
            "nicht gefunden",
            "Optionen:",
            "Befehle:",
            "Verwendung:",
            "Unterbefehle:",
        ];
        let mut root = Cli::command();
        pruefe_befehl_rekursiv(&mut root, "kalnor", &verboten);
    }
}
