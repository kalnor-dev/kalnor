//! Konfigurierbare Entwicklungsstandards (Clean Code, Conventional Commits,
//! SemVer, Changelog, Branching, Security, Tests, ADRs und UI-Vorgaben).
//!
//! Aufbau:
//! - Globale Vorgabe: `~/.config/kalnor/standards.v1.json` (in Einstellungen pflegbar)
//! - Projekt-Ueberschreibung: optional `<repo>/.kalnor/standards.json` (Teilmenge moeglich)
//! - Hilfekatalog: gemeinsame Quelle fuer CLI (`kalnor standards help`) und Web-UI
//! - Guide & Sensor: kompakter Prompt-Block plus deterministischer Host-Check (`standards check`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cli::{StandardsArgs, StandardsBefehl};
use crate::fehler::Fehler;

const SCHEMA: &str = include_str!("../../../schemas/standards.schema.json");
const GLOBAL_DATEI: &str = "standards.v1.json";
const PROJEKT_DATEI: &str = ".kalnor/standards.json";
const MAX_DATEI_BYTES: u64 = 64 * 1024;
const MAX_COMMIT_LEN: usize = 100;

fn standard_version() -> u32 {
    1
}

const fn wahr() -> bool {
    true
}

/// Stil fuer Commit-Nachrichten.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitStil {
    /// Conventional-Commits-Format (`typ(scope): beschreibung`).
    #[default]
    Conventional,
    /// Keine Formatvorgabe fuer Commit-Betreffs.
    Off,
}

/// Versionierungsschema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Versionierung {
    /// Semantic Versioning (`MAJOR.MINOR.PATCH`).
    #[default]
    Semver,
    /// Calendar Versioning (`JJJJ.MM[.PATCH]`).
    Calver,
    /// Keine Versionspruefung.
    Off,
}

/// Changelog-Format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangelogFormat {
    /// Keep-a-Changelog-Abschnitte (`## [Version]` / `## [Unreleased]`).
    #[default]
    #[serde(rename = "keep_a_changelog")]
    KeepAChangelog,
    /// Keine Vorgabe fuer das Changelog-Format.
    Off,
}

/// Git-Branch-Modell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BranchingModell {
    /// Entwicklung auf benannten Task-Branches mit Merge nach gruener Pruefung.
    #[default]
    TaskBranch,
    /// Zusammenfuehrung nur ueber Pull Request.
    PrRequired,
    /// Direkte Commits auf dem Hauptzweig.
    TrunkBased,
    /// Keine Branch-Vorgabe.
    Off,
}

/// Standard-UI-Preset fuer Projekte ohne `.kalnor/ui-profile.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum UiStandardPreset {
    /// Kompaktes Werkzeug-Layout mit voller Desktop-Breite.
    #[default]
    #[serde(rename = "tool-dense")]
    ToolDense,
    /// Sachliches Layout fuer Formulare und Geschaeftsanwendungen.
    #[serde(rename = "business-clean")]
    BusinessClean,
    /// Diegetisches Layout fuer Spiele.
    #[serde(rename = "game-diegetic")]
    GameDiegetic,
}

/// Standard-Anredeform fuer Projekte ohne `.kalnor/ui-profile.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnredeStandard {
    /// Informelle Du-Form.
    #[default]
    Du,
    /// Formelle Sie-Form.
    Sie,
    /// Neutrale Formulierung ohne direkte Anrede.
    None,
}

/// Vollstaendige Entwicklungsstandards (Schema v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Standards {
    /// Schemaversion (derzeit immer `1`).
    #[serde(default = "standard_version")]
    pub version: u32,
    /// Ob Clean-Code- und KISS-Richtlinien aktiv sind.
    #[serde(default = "wahr")]
    pub clean_code: bool,
    /// Gewaehlter Stil fuer Commit-Nachrichten.
    #[serde(default)]
    pub commit_style: CommitStil,
    /// Gewaehltes Versionierungsschema.
    #[serde(default)]
    pub versioning: Versionierung,
    /// Gewaehltes Changelog-Format.
    #[serde(default)]
    pub changelog: ChangelogFormat,
    /// Gewaehltes Git-Branch-Modell.
    #[serde(default)]
    pub branching: BranchingModell,
    /// Ob die Sicherheits- und Datenschutz-Baseline gilt.
    #[serde(default = "wahr")]
    pub security_baseline: bool,
    /// Ob Fehler-, Grenz- und Missbrauchstests verpflichtend sind.
    #[serde(default = "wahr")]
    pub test_discipline: bool,
    /// Ob ADRs unter `docs/adr/` erwartet werden.
    #[serde(default)]
    pub adr: bool,
    /// Standard-UI-Preset ohne projektlokales UI-Profil.
    #[serde(default)]
    pub ui_default_preset: UiStandardPreset,
    /// Standard-Anredeform ohne projektlokales UI-Profil.
    #[serde(default)]
    pub ui_default_address: AnredeStandard,
}

impl Default for Standards {
    fn default() -> Self {
        Self {
            version: 1,
            clean_code: true,
            commit_style: CommitStil::Conventional,
            versioning: Versionierung::Semver,
            changelog: ChangelogFormat::KeepAChangelog,
            branching: BranchingModell::TaskBranch,
            security_baseline: true,
            test_discipline: true,
            adr: false,
            ui_default_preset: UiStandardPreset::ToolDense,
            ui_default_address: AnredeStandard::Du,
        }
    }
}

/// Teil-Ueberschreibung pro Projekt (`.kalnor/standards.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjektStandards {
    /// Optionale Schemaversion (muss `1` sein).
    pub version: Option<u32>,
    /// Optionale Ueberschreibung fuer `clean_code`.
    pub clean_code: Option<bool>,
    /// Optionale Ueberschreibung fuer `commit_style`.
    pub commit_style: Option<CommitStil>,
    /// Optionale Ueberschreibung fuer `versioning`.
    pub versioning: Option<Versionierung>,
    /// Optionale Ueberschreibung fuer `changelog`.
    pub changelog: Option<ChangelogFormat>,
    /// Optionale Ueberschreibung fuer `branching`.
    pub branching: Option<BranchingModell>,
    /// Optionale Ueberschreibung fuer `security_baseline`.
    pub security_baseline: Option<bool>,
    /// Optionale Ueberschreibung fuer `test_discipline`.
    pub test_discipline: Option<bool>,
    /// Optionale Ueberschreibung fuer `adr`.
    pub adr: Option<bool>,
    /// Optionale Ueberschreibung fuer `ui_default_preset`.
    pub ui_default_preset: Option<UiStandardPreset>,
    /// Optionale Ueberschreibung fuer `ui_default_address`.
    pub ui_default_address: Option<AnredeStandard>,
}

/// Effektive Standards eines Laufs inklusive Herkunft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GeladeneStandards {
    /// Zusammengefuehrte wirksame Standards.
    pub standards: Standards,
    /// Ob eine globale Konfigurationsdatei geladen wurde.
    pub quelle_global: bool,
    /// Ob eine projektlokale `.kalnor/standards.json` geladen wurde.
    pub quelle_projekt: bool,
}

/// Befundschwere eines Standard-Checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Schwere {
    /// Fehlerhafter Befund.
    Error,
    /// Warnender Hinweis.
    Warn,
}

/// Ein einzelner Pruefbefund von `kalnor standards check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Befund {
    /// Schweregrad des Befunds.
    pub severity: Schwere,
    /// Name der ausgeloesten Regel.
    pub rule: String,
    /// Ort des Befunds (z. B. Dateiname, Branch oder Commit).
    pub location: String,
    /// Lesbare Beschreibung des Befunds.
    pub message: String,
}

/// Gesamtbericht von `kalnor standards check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PruefBericht {
    /// Gepruefte wirksame Standards.
    pub standards: Standards,
    /// Ob globale Standards geladen wurden.
    pub quelle_global: bool,
    /// Ob projektlokale Standards geladen wurden.
    pub quelle_projekt: bool,
    /// Anzahl der Befunde mit Schwere `Error`.
    pub errors: usize,
    /// Anzahl der Befunde mit Schwere `Warn`.
    pub warnings: usize,
    /// Alle ermittelten Befunde.
    pub findings: Vec<Befund>,
}

fn validierer() -> Result<&'static jsonschema::Validator, String> {
    static VALIDIERER: OnceLock<Result<jsonschema::Validator, String>> = OnceLock::new();
    VALIDIERER
        .get_or_init(|| {
            let schema: Value = serde_json::from_str(SCHEMA)
                .map_err(|f| format!("standards.schema.json unreadable: {f}"))?;
            jsonschema::options()
                .offline()
                .build(&schema)
                .map_err(|f| format!("standards.schema.json cannot be compiled: {f}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Prueft einen Wert gegen `schemas/standards.schema.json`.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn das Schema nicht geladen/gebaut werden kann oder `wert`
/// das Schema verletzt.
pub fn schema_pruefen(wert: &Value) -> Result<(), String> {
    let val = validierer()?;
    if let Err(fehler) = val.validate(wert) {
        return Err(format!("Standards violate schema: {fehler}"));
    }
    Ok(())
}

/// Pfad zur globalen Standard-Konfiguration (`KALNOR_CONFIG` oder `~/.config/kalnor`).
/// In Unit-Tests ohne gesetztes `KALNOR_CONFIG` wird nie das echte Home gelesen.
#[must_use]
pub fn global_datei() -> Option<PathBuf> {
    if let Some(pfad) = std::env::var_os("KALNOR_CONFIG")
        && !pfad.is_empty()
    {
        return Some(PathBuf::from(pfad).join(GLOBAL_DATEI));
    }
    if cfg!(test) {
        return None;
    }
    crate::konfig::konfig_verzeichnis().map(|k| k.join(GLOBAL_DATEI))
}

fn sichere_json_datei(pfad: &Path, bezeichnung: &str) -> Result<Value, String> {
    let meta = fs::symlink_metadata(pfad)
        .map_err(|f| format!("{bezeichnung} unreadable ({}): {f}", pfad.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "{bezeichnung} must be a regular file, not a symlink ({})",
            pfad.display()
        ));
    }
    if meta.len() > MAX_DATEI_BYTES {
        return Err(format!(
            "{bezeichnung} exceeds limit of {} KiB",
            MAX_DATEI_BYTES / 1024
        ));
    }
    let text = fs::read_to_string(pfad)
        .map_err(|f| format!("{bezeichnung} unreadable ({}): {f}", pfad.display()))?;
    serde_json::from_str(&text)
        .map_err(|f| format!("{bezeichnung} invalid JSON ({}): {f}", pfad.display()))
}

/// Laedt die globalen Entwicklungsstandards; fehlt die Datei, greifen die Defaults.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn die Datei ein Symlink, zu gross, unlesbar oder ungueltig ist
/// oder das Schema/die Versionsnummer verletzt.
pub fn laden_global() -> Result<(Standards, bool), String> {
    let Some(pfad) = global_datei() else {
        return Ok((Standards::default(), false));
    };
    if fs::symlink_metadata(&pfad).is_err() {
        return Ok((Standards::default(), false));
    }
    let wert = sichere_json_datei(&pfad, GLOBAL_DATEI)?;
    let s: Standards = serde_json::from_value(wert)
        .map_err(|f| format!("{GLOBAL_DATEI} invalid ({}): {f}", pfad.display()))?;
    if s.version != 1 {
        return Err(format!(
            "{GLOBAL_DATEI}: supported version is 1 (found: {})",
            s.version
        ));
    }
    let kanon = serde_json::to_value(&s).map_err(|f| f.to_string())?;
    schema_pruefen(&kanon)?;
    Ok((s, true))
}

/// Laedt effektive Standards fuer ein Projekt (Global + optional `<cwd>/.kalnor/standards.json`).
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn globale oder projektlokale Standards unlesbar, ungueltig,
/// ein Symlink oder nicht schemakonform sind.
pub fn laden_fuer_projekt(cwd: &Path) -> Result<GeladeneStandards, String> {
    let (mut standards, quelle_global) = laden_global()?;
    let projekt_pfad = cwd.join(PROJEKT_DATEI);
    if fs::symlink_metadata(&projekt_pfad).is_err() {
        return Ok(GeladeneStandards {
            standards,
            quelle_global,
            quelle_projekt: false,
        });
    }
    let wert = sichere_json_datei(&projekt_pfad, PROJEKT_DATEI)?;
    let ueberschreibung: ProjektStandards =
        serde_json::from_value(wert).map_err(|f| format!("{PROJEKT_DATEI} invalid: {f}"))?;
    if let Some(v) = ueberschreibung.version
        && v != 1
    {
        return Err(format!(
            "{PROJEKT_DATEI}: supported version is 1 (found: {v})"
        ));
    }
    if let Some(v) = ueberschreibung.clean_code {
        standards.clean_code = v;
    }
    if let Some(v) = ueberschreibung.commit_style {
        standards.commit_style = v;
    }
    if let Some(v) = ueberschreibung.versioning {
        standards.versioning = v;
    }
    if let Some(v) = ueberschreibung.changelog {
        standards.changelog = v;
    }
    if let Some(v) = ueberschreibung.branching {
        standards.branching = v;
    }
    if let Some(v) = ueberschreibung.security_baseline {
        standards.security_baseline = v;
    }
    if let Some(v) = ueberschreibung.test_discipline {
        standards.test_discipline = v;
    }
    if let Some(v) = ueberschreibung.adr {
        standards.adr = v;
    }
    if let Some(v) = ueberschreibung.ui_default_preset {
        standards.ui_default_preset = v;
    }
    if let Some(v) = ueberschreibung.ui_default_address {
        standards.ui_default_address = v;
    }
    let kanon = serde_json::to_value(&standards).map_err(|f| f.to_string())?;
    schema_pruefen(&kanon)?;
    Ok(GeladeneStandards {
        standards,
        quelle_global,
        quelle_projekt: true,
    })
}

/// Speichert die globalen Standards atomar (`0600`, ohne Symlink-Ziel).
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn kein Konfigurationsordner bestimmbar ist, Version/Schema
/// ungueltig sind, das Ziel ein Symlink ist oder das Schreiben fehlschlaegt.
pub fn speichern_global(s: &Standards) -> Result<(), String> {
    let pfad =
        global_datei().ok_or_else(|| "Cannot determine configuration directory".to_owned())?;
    speichern_in(&pfad, s)
}

fn speichern_in(pfad: &Path, s: &Standards) -> Result<(), String> {
    if s.version != 1 {
        return Err(format!("Standards version must be 1 (got {})", s.version));
    }
    let wert =
        serde_json::to_value(s).map_err(|f| format!("Serialisierung fehlgeschlagen: {f}"))?;
    schema_pruefen(&wert)?;
    let ordner = pfad
        .parent()
        .ok_or_else(|| "Cannot determine configuration directory".to_owned())?;
    if let Ok(meta) = fs::symlink_metadata(pfad)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "{GLOBAL_DATEI} must not be a symlink ({})",
            pfad.display()
        ));
    }
    fs::create_dir_all(ordner)
        .map_err(|f| format!("Cannot create configuration directory: {f}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(ordner, fs::Permissions::from_mode(0o700));
    }
    let mut text = serde_json::to_string_pretty(&wert)
        .map_err(|f| format!("JSON-Formatierung fehlgeschlagen: {f}"))?;
    text.push('\n');
    kalnor_security::fs_atomic::atomic_write(pfad, text.as_bytes())
        .map_err(|f| format!("Failed to save {GLOBAL_DATEI}: {f}"))
}

fn katalog_code_und_qualitaet() -> Vec<Value> {
    vec![
        json!({
            "key": "clean_code",
            "gruppe": "Code & Quality",
            "typ": "bool",
            "titel": "Clean Code & KISS",
            "kurz": "Small, clearly named functions without duplication or quick workarounds.",
            "erklaerung": "Requires simple, easy-to-follow solutions: factor out repeated logic, avoid deep nesting, fix root causes, and avoid speculative code. Keeps the project maintainable even when another model continues the work later.",
            "beispiel": "Extract a shared parser into a helper instead of copying the same block three times; fix the actual bug instead of masking the symptom."
        }),
        json!({
            "key": "security_baseline",
            "gruppe": "Code & Quality",
            "typ": "bool",
            "titel": "Security & Privacy Baseline",
            "kurz": "Validate inputs at trust boundaries and never put secrets in code or logs.",
            "erklaerung": "Requires agents to validate API, file, and shell boundaries: inputs are data and are never executed as commands, secrets stay outside the repository, and cryptography is never hand-rolled. Best left enabled at all times.",
            "beispiel": "Check paths for traversal, parameterize SQL/shell arguments, read tokens only from `~/.config/kalnor/secrets/`."
        }),
        json!({
            "key": "test_discipline",
            "gruppe": "Code & Quality",
            "typ": "bool",
            "titel": "Test & Boundary Discipline",
            "kurz": "Test error, boundary, and abuse cases with synthetic test data in addition to happy paths.",
            "erklaerung": "Happy-path-only tests often miss off-by-one bugs, invalid inputs, or cancellations. This rule requires checking values just below, at, and above limits as well as clean rejections — always with isolated synthetic data.",
            "beispiel": "Test empty input, max value + 1, invalid Unicode/JSON, and missing permissions alongside the normal case."
        }),
        json!({
            "key": "adr",
            "gruppe": "Code & Quality",
            "typ": "bool",
            "titel": "Architecture Notes (ADRs)",
            "kurz": "Records major architecture decisions concisely and dated under `docs/adr/`.",
            "erklaerung": "An Architecture Decision Record explains the problem, the chosen solution, and why alternatives were rejected in a few lines. Useful for larger or long-lived projects; overhead for tiny one-off scripts.",
            "beispiel": "`docs/adr/0001-sqlite-ledger.md`: decision for append-only SQLite instead of a distributed database, including consequences."
        }),
    ]
}

fn katalog_branching() -> Value {
    json!({
        "key": "branching",
        "gruppe": "Git & Versioning",
        "typ": "select",
        "titel": "Branching Model",
        "kurz": "Controls whether changes are developed on task branches, via pull requests, or directly.",
        "erklaerung": "Clean task branches keep `main` buildable at all times, even if a session aborts or experiments are discarded. `PR required` fits team repositories with a second reviewer.",
        "beispiel": "`feat/login-reset` or `fix/table-overflow` instead of unfinished commits on `main`.",
        "optionen": [
            {
                "value": "task_branch",
                "label": "Task Branch (Default)",
                "kurz": "Work on `feat|fix|docs|refactor|test|chore/<short-name>`; merge to `main` only after green tests.",
                "beispiel": "git checkout -b fix/row-alignment"
            },
            {
                "value": "pr_required",
                "label": "Pull Request Required (Team)",
                "kurz": "Like task branch, but never merge directly to `main` — integrate via pull request.",
                "beispiel": "Push task branch and open a PR for approval"
            },
            {
                "value": "trunk_based",
                "label": "Trunk-Based (Direct on Main Branch)",
                "kurz": "Small, immediately green commits directly on the main branch (e.g. pure notes or single-file docs).",
                "beispiel": "Direct commit with immediate validation"
            },
            {
                "value": "off",
                "label": "Off",
                "kurz": "No branching requirement.",
                "beispiel": "Any local branch structure"
            }
        ]
    })
}

fn katalog_git_und_versionierung() -> Vec<Value> {
    vec![
        json!({
            "key": "commit_style",
            "gruppe": "Git & Versioning",
            "typ": "select",
            "titel": "Commit Messages (Conventional Commits)",
            "kurz": "Consistent prefix like `feat:` or `fix:` for clear history and automatic version bumps.",
            "erklaerung": "Conventional Commits give each commit a clear type (`feat`, `fix`, `refactor`, `docs`, `test`, `chore`). That makes history readable and maps directly to SemVer bumps. `kalnor standards check` validates recent commits automatically.",
            "beispiel": "`feat(auth): add password reset` or `fix(web): fix table overflow`",
            "optionen": [
                {
                    "value": "conventional",
                    "label": "Conventional Commits",
                    "kurz": "Prefix `feat|fix|refactor|docs|test|chore(scope): description` (max 100 chars, no trailing period).",
                    "beispiel": "feat(ui): add engineering standards tab"
                },
                {
                    "value": "off",
                    "label": "Off (freeform)",
                    "kurz": "No format requirement for commit subjects.",
                    "beispiel": "Fix table alignment in dashboard"
                }
            ]
        }),
        json!({
            "key": "versioning",
            "gruppe": "Git & Versioning",
            "typ": "select",
            "titel": "Versioning",
            "kurz": "Defines how releases are numbered and how version files are checked.",
            "erklaerung": "A clear versioning rule prevents drift across `VERSION`, `Cargo.toml`, or `package.json`. The host check validates existing version files and warns on mismatches.",
            "beispiel": "With SemVer: `fix` → `1.2.4`, `feat` → `1.3.0`, breaking change → `2.0.0`.",
            "optionen": [
                {
                    "value": "semver",
                    "label": "SemVer (MAJOR.MINOR.PATCH)",
                    "kurz": "PATCH for bug fixes, MINOR for compatible features, MAJOR for breaking changes.",
                    "beispiel": "0.18.1 → 0.19.0 (new feature)"
                },
                {
                    "value": "calver",
                    "label": "CalVer (YYYY.MM[.PATCH])",
                    "kurz": "Date-based versions, e.g. for continuously deployed homelab or config repos.",
                    "beispiel": "2026.12 or 2026.12.1"
                },
                {
                    "value": "off",
                    "label": "Off",
                    "kurz": "No automatic check of version files.",
                    "beispiel": "Internal prototypes without a version number"
                }
            ]
        }),
        json!({
            "key": "changelog",
            "gruppe": "Git & Versioning",
            "typ": "select",
            "titel": "Changelog Format",
            "kurz": "Defines how visible changes are documented in `CHANGELOG.md`.",
            "erklaerung": "With `Keep a Changelog`, changes are grouped under `Added`, `Changed`, `Fixed`, and `Removed` per version instead of raw Git logs.",
            "beispiel": "`## [0.19.0] - 2026-12-03` with items under `### Added` / `### Fixed`.",
            "optionen": [
                {
                    "value": "keep_a_changelog",
                    "label": "Keep a Changelog",
                    "kurz": "Structured `## [Version]` and `[Unreleased]` sections in `CHANGELOG.md`.",
                    "beispiel": "## [1.2.0] - 2026-12-03"
                },
                {
                    "value": "off",
                    "label": "Off",
                    "kurz": "No format requirement for `CHANGELOG.md`.",
                    "beispiel": "Small tool without release notes"
                }
            ]
        }),
        katalog_branching(),
    ]
}

fn katalog_ui() -> Vec<Value> {
    vec![
        json!({
            "key": "ui_default_preset",
            "gruppe": "UI Default (without project profile)",
            "typ": "select",
            "titel": "Default UI Profile",
            "kurz": "Applies automatically when a project has no `.kalnor/ui-profile.json` yet.",
            "erklaerung": "Sets the visual frame for new interfaces: compact tools use full desktop width (`workspace-full`, prose inside capped at 60-75 characters), business UIs stay calm and orderly, games match their world. Includes cool slate/graphite dark mode (no pure `#000` or glaring white blocks), luminance elevation with subtle borders, muted accent colors, complete states (empty/loading/error/disabled), `tabular-nums` for numbers, and accessibility (`<label>`, `:focus-visible`, contrast >= 4.5:1 in light and dark).",
            "beispiel": "For admin tools and dashboards use `Tool / Dense`; for articles or portals use `Business / Clean`.",
            "optionen": [
                {
                    "value": "tool-dense",
                    "label": "Tool / Dense (Full Width)",
                    "kurz": "Full desktop width with master-detail/tables/panels, compact controls, prose inside max 60-75 chars.",
                    "beispiel": "IDE, operations console, ticket tool, dashboards"
                },
                {
                    "value": "business-clean",
                    "label": "Business / Clean",
                    "kurz": "Calm layout with generous whitespace, clear forms, and consistent action heights.",
                    "beispiel": "Customer portal, booking, company web app"
                },
                {
                    "value": "game-diegetic",
                    "label": "Game / Diegetic",
                    "kurz": "Atmospheric interfaces matching the game world without generic SaaS visuals.",
                    "beispiel": "Inventory, map, quest log in a game"
                }
            ]
        }),
        json!({
            "key": "ui_default_address",
            "gruppe": "UI Default (without project profile)",
            "typ": "select",
            "titel": "Default Form of Address in UI Copy",
            "kurz": "Keeps `Du` and `Sie` consistent across all views in German UI copy.",
            "erklaerung": "Mixing informal and formal address reads like stitched-together copy. This setting keeps the tone consistent unless a project profile overrides it.",
            "beispiel": "`Du`: informal, direct wording across labels and hints.",
            "optionen": [
                {
                    "value": "du",
                    "label": "Du (informal)",
                    "kurz": "Personal, direct address in forms, help text, and messages.",
                    "beispiel": "Choose a folder to get started."
                },
                {
                    "value": "sie",
                    "label": "Sie (formal)",
                    "kurz": "Polite formal address for customer or public-sector apps.",
                    "beispiel": "Please select a folder to begin."
                },
                {
                    "value": "none",
                    "label": "Neutral (no direct address)",
                    "kurz": "Avoids direct pronouns using neutral imperatives or nouns.",
                    "beispiel": "Select folder to start."
                }
            ]
        }),
    ]
}

/// Vollstaendiger Hilfekatalog fuer Web-UI und CLI (`kalnor standards help`).
#[must_use]
pub fn katalog() -> Value {
    let mut eintraege = katalog_code_und_qualitaet();
    eintraege.extend(katalog_git_und_versionierung());
    eintraege.extend(katalog_ui());
    Value::Array(eintraege)
}

fn ist_regulaere_datei(pfad: &Path) -> bool {
    std::fs::symlink_metadata(pfad)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_file())
}

fn datei_enthaelt_muster(pfad: &Path, muster: &[&str]) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(pfad) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 64 * 1024 {
        return false;
    }
    let Ok(inhalt) = std::fs::read_to_string(pfad) else {
        return false;
    };
    muster.iter().any(|m| inhalt.contains(m))
}

fn ordner_hat_ui_dateien(ordner: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(ordner) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    let Ok(eintraege) = std::fs::read_dir(ordner) else {
        return false;
    };
    const UI_ENDUNGEN: &[&str] = &[
        "html", "htm", "css", "scss", "sass", "less", "tsx", "jsx", "vue", "svelte", "xaml",
        "axaml",
    ];
    for eintrag in eintraege.take(128).flatten() {
        let pfad = eintrag.path();
        let Ok(m) = std::fs::symlink_metadata(&pfad) else {
            continue;
        };
        if m.file_type().is_symlink() || !m.is_file() {
            continue;
        }
        let endung = pfad
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        if let Some(ext) = endung.as_deref() {
            if UI_ENDUNGEN.contains(&ext) {
                return true;
            }
            if ext == "csproj"
                && datei_enthaelt_muster(
                    &pfad,
                    &[
                        "<UseWPF>true</UseWPF>",
                        "<UseMaui>true</UseMaui>",
                        "Avalonia",
                    ],
                )
            {
                return true;
            }
        }
    }
    false
}

/// Erkennt deterministisch (ohne Symlink-Verfolgung), ob im Projektordner ein
/// Frontend-/UI-Stack oder ein `.kalnor/ui-profile.json` vorhanden ist.
/// Verhindert unnoetige UI-Default-Bloecke in reinen CLI-/Backend-Projekten.
#[must_use]
pub fn hat_frontend_stack(cwd: &Path) -> bool {
    if ist_regulaere_datei(&cwd.join(".kalnor/ui-profile.json")) {
        return true;
    }
    if std::fs::symlink_metadata(cwd.join("src-tauri"))
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
    {
        return true;
    }
    const MARKER: &[&str] = &[
        "pubspec.yaml",
        "index.html",
        "vite.config.ts",
        "vite.config.js",
        "vite.config.mjs",
        "next.config.js",
        "next.config.mjs",
        "next.config.ts",
        "nuxt.config.ts",
        "svelte.config.js",
        "angular.json",
        "astro.config.mjs",
        "tailwind.config.js",
        "tailwind.config.ts",
        "Trunk.toml",
        "Dioxus.toml",
    ];
    const PACKAGE_UI_DEPS: &[&str] = &[
        "\"react\"",
        "\"vue\"",
        "\"svelte\"",
        "\"next\"",
        "\"nuxt\"",
        "\"vite\"",
        "\"@angular/core\"",
        "\"tailwindcss\"",
        "\"astro\"",
        "\"solid-js\"",
        "\"preact\"",
        "\"lit\"",
        "\"electron\"",
        "\"@tauri-apps/",
    ];
    let kandidaten = [
        cwd.to_path_buf(),
        cwd.join("web"),
        cwd.join("frontend"),
        cwd.join("ui"),
        cwd.join("client"),
        cwd.join("app"),
    ];
    for basis in &kandidaten {
        for marker in MARKER {
            if ist_regulaere_datei(&basis.join(marker)) {
                return true;
            }
        }
        if datei_enthaelt_muster(&basis.join("package.json"), PACKAGE_UI_DEPS) {
            return true;
        }
        if ordner_hat_ui_dateien(basis) {
            return true;
        }
    }
    if ordner_hat_ui_dateien(&cwd.join("src")) || ordner_hat_ui_dateien(&cwd.join("src/web")) {
        return true;
    }
    // Workspace-Crates (z. B. `crates/*/src/web`): eine Ebene pruefen.
    if let Ok(eintraege) = std::fs::read_dir(cwd.join("crates")) {
        for eintrag in eintraege.take(32).flatten() {
            if ordner_hat_ui_dateien(&eintrag.path().join("src/web")) {
                return true;
            }
        }
    }
    false
}

/// Kompakter Regelblock fuer System-Prompts (Provider-Loop & Chain) mit Projekterkennung:
/// UI-Defaults werden nur eingebunden, wenn kein eigenes `.kalnor/ui-profile.json` vorliegt
/// UND im Projekt ein Frontend-/UI-Stack erkannt wurde.
#[must_use]
pub fn als_guide_text_fuer_projekt(s: &Standards, cwd: &Path) -> String {
    let hat_ui_profil = ist_regulaere_datei(&cwd.join(".kalnor/ui-profile.json"));
    let ui_defaults = !hat_ui_profil && hat_frontend_stack(cwd);
    als_guide_text_mit_ui_defaults(s, ui_defaults)
}

/// Kompakter Regelblock fuer System-Prompts (Provider-Loop & Chain).
/// Entfaellt bei `hat_ui_profil == true` fuer die UI-Defaults, weil `.kalnor/ui-profile.json` Vorrang hat.
#[must_use]
pub fn als_guide_text(s: &Standards, hat_ui_profil: bool) -> String {
    als_guide_text_mit_ui_defaults(s, !hat_ui_profil)
}

fn als_guide_text_mit_ui_defaults(s: &Standards, ui_defaults_einbinden: bool) -> String {
    let mut zeilen = Vec::new();
    if s.clean_code {
        zeilen.push(
            "- Clean Code (KISS/YAGNI): small, focused functions; no duplication; fix root causes instead of workarounds."
                .to_owned(),
        );
    }
    match s.commit_style {
        CommitStil::Conventional => zeilen.push(
            "- Commits: Conventional Commits (`feat|fix|refactor|docs|test|chore(scope): description`, <=100 chars, no trailing period)."
                .to_owned(),
        ),
        CommitStil::Off => {}
    }
    match s.versioning {
        Versionierung::Semver => zeilen.push(
            "- Versioning: SemVer (`MAJOR.MINOR.PATCH`: `fix` -> PATCH, `feat` -> MINOR, breaking change -> MAJOR); keep version files consistent."
                .to_owned(),
        ),
        Versionierung::Calver => zeilen.push(
            "- Versioning: CalVer (`YYYY.MM` / `YYYY.MM.PATCH`) kept consistent across all version files."
                .to_owned(),
        ),
        Versionierung::Off => {}
    }
    match s.changelog {
        ChangelogFormat::KeepAChangelog => zeilen.push(
            "- Changelog: keep user-facing changes under `## [Version]` / `Unreleased` following Keep a Changelog (when `CHANGELOG.md` exists)."
                .to_owned(),
        ),
        ChangelogFormat::Off => {}
    }
    match s.branching {
        BranchingModell::TaskBranch => zeilen.push(
            "- Git workflow: never leave unfinished work on `main`; work on a task branch (`feat|fix|docs|refactor|test|chore/<name>`) and merge only after green tests."
                .to_owned(),
        ),
        BranchingModell::PrRequired => zeilen.push(
            "- Git workflow: use a task branch, never merge directly to `main` — submit changes via Pull Request."
                .to_owned(),
        ),
        BranchingModell::TrunkBased => zeilen.push(
            "- Git workflow: small, immediately tested changes directly on the main branch."
                .to_owned(),
        ),
        BranchingModell::Off => {}
    }
    if s.security_baseline {
        zeilen.push(
            "- Security: validate inputs at trust boundaries; no secrets in code or logs; no custom cryptographic primitives."
                .to_owned(),
        );
    }
    if s.test_discipline {
        zeilen.push(
            "- Tests: always test error, boundary, and abuse cases with isolated synthetic data — not just the happy path."
                .to_owned(),
        );
    }
    if s.adr {
        zeilen.push(
            "- Architecture notes: record major design decisions concisely and dated under `docs/adr/`."
                .to_owned(),
        );
    }
    if ui_defaults_einbinden {
        let preset = match s.ui_default_preset {
            UiStandardPreset::ToolDense => {
                "tool-dense (full desktop width for tools/tables, prose 60-75 ch inside, consistent controls, no AI slop)"
            }
            UiStandardPreset::BusinessClean => {
                "business-clean (calm layout, consistent controls, no AI slop or developer jargon in UI)"
            }
            UiStandardPreset::GameDiegetic => {
                "game-diegetic (diegetic to the game world without generic SaaS visuals, no developer jargon in UI)"
            }
        };
        let anrede = match s.ui_default_address {
            AnredeStandard::Du => "du",
            AnredeStandard::Sie => "sie",
            AnredeStandard::None => "neutral (no direct address)",
        };
        zeilen.push(format!(
            "- UI default (no project .kalnor/ui-profile.json): style `{preset}`, address `{anrede}`."
        ));
        zeilen.push(
            "- UI best practices (default for interfaces): cool slate/graphite dark mode (no #000000, no muddy brown, no glaring pure-white blocks, off-white text >= 4.5:1, elevation via brightness + subtle borders, muted accent/semantic colors); 4px/8px grid, tabular-nums for numbers/tables, min-width: 0 in flex/grid; do not wrap table headers/cells mid-word (overflow-wrap: normal, horizontal scroll if needed); real empty/loading/error/disabled states; semantic <button>/<a>/<label>, :focus-visible, Esc, and prefers-reduced-motion."
                .to_owned(),
        );
    }
    zeilen.join("\n")
}

/// Prueft einen einzelnen Conventional-Commit-Betreff.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn der Betreff leer oder zu lang ist, mit `.` endet oder
/// Format, Scope bzw. Commit-Typ nicht den Conventional-Commits-Regeln entsprechen.
pub fn commit_betreff_pruefen(betreff: &str) -> Result<(), String> {
    let text = betreff.trim();
    if text.is_empty() {
        return Err("Commit subject is empty".to_owned());
    }
    if text.chars().count() > MAX_COMMIT_LEN {
        return Err(format!(
            "Commit subject exceeds {MAX_COMMIT_LEN} characters ({})",
            text.chars().count()
        ));
    }
    if text.ends_with('.') {
        return Err("Commit subject should not end with '.'".to_owned());
    }
    let Some((kopf, rest)) = text.split_once(": ") else {
        return Err(
            "Expected format `type[(scope)][!]: description` (missing space after ':')".to_owned(),
        );
    };
    if rest.trim().is_empty() {
        return Err("Missing description after ': '".to_owned());
    }
    let kopf = kopf.strip_suffix('!').unwrap_or(kopf);
    let (typ, scope) = match kopf.split_once('(') {
        Some((t, s)) => {
            let Some(s) = s.strip_suffix(')') else {
                return Err("Scope in commit header is missing closing ')'".to_owned());
            };
            if s.is_empty()
                || !s.bytes().all(|b| {
                    b.is_ascii_lowercase()
                        || b.is_ascii_digit()
                        || matches!(b, b'.' | b'_' | b'/' | b'-')
                })
            {
                return Err(format!("Invalid commit scope `({s})`"));
            }
            (t, Some(s))
        }
        None => (kopf, None),
    };
    let _ = scope;
    const TYPEN: &[&str] = &[
        "feat", "fix", "docs", "refactor", "test", "chore", "ci", "perf", "build", "style",
        "revert",
    ];
    if !TYPEN.contains(&typ) {
        return Err(format!(
            "Unknown commit type `{typ}` (allowed: {})",
            TYPEN.join(", ")
        ));
    }
    Ok(())
}

fn ohne_fuehrende_null(teil: &str) -> bool {
    !teil.is_empty()
        && teil.bytes().all(|b| b.is_ascii_digit())
        && (teil == "0" || !teil.starts_with('0'))
}

/// Prueft gueltige SemVer-Notation (`MAJOR.MINOR.PATCH[-pre][+build]`).
#[must_use]
pub fn ist_semver(v: &str) -> bool {
    let ohne_build = match v.split_once('+') {
        Some((links, build)) => {
            if build.is_empty()
                || !build
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            {
                return false;
            }
            links
        }
        None => v,
    };
    let kern = match ohne_build.split_once('-') {
        Some((k, pre)) => {
            if pre.is_empty()
                || pre.split('.').any(|seg| {
                    seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
            {
                return false;
            }
            k
        }
        None => ohne_build,
    };
    let teile: Vec<&str> = kern.split('.').collect();
    teile.len() == 3
        && ohne_fuehrende_null(teile[0])
        && ohne_fuehrende_null(teile[1])
        && ohne_fuehrende_null(teile[2])
}

/// Prueft gueltige CalVer-Notation (`JJJJ.MM`, `JJJJ.MM.DD` / `JJJJ.MM.PATCH`).
#[must_use]
pub fn ist_calver(v: &str) -> bool {
    let kern = v.split_once('-').map_or(v, |(k, _)| k);
    let teile: Vec<&str> = kern.split('.').collect();
    if teile.len() < 2 || teile.len() > 3 {
        return false;
    }
    let jahr_ok = teile[0].len() == 4
        && teile[0].bytes().all(|b| b.is_ascii_digit())
        && teile[0].starts_with("20");
    let monat_ok = teile[1].parse::<u32>().is_ok_and(|m| (1..=12).contains(&m));
    let dritt_ok = teile
        .get(2)
        .is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    jahr_ok && monat_ok && dritt_ok
}

fn ast_name_gueltig(zweig: &str) -> bool {
    let Some((praefix, rest)) = zweig.split_once('/') else {
        return false;
    };
    const ERLAUBT: &[&str] = &[
        "feat", "fix", "docs", "refactor", "test", "chore", "ci", "perf", "build", "wissen",
    ];
    ERLAUBT.contains(&praefix)
        && !rest.is_empty()
        && !rest.contains("..")
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
}

fn cargo_toml_version(text: &str) -> Option<String> {
    let mut im_paket_abschnitt = false;
    for rohe in text.lines() {
        let z = rohe.trim();
        if z.starts_with('[') {
            im_paket_abschnitt = z == "[package]" || z == "[workspace.package]";
            continue;
        }
        if !im_paket_abschnitt || z.starts_with('#') {
            continue;
        }
        if let Some((schluessel, wert)) = z.split_once('=')
            && schluessel.trim() == "version"
        {
            let wert = wert.trim();
            if let Some(rest) = wert.strip_prefix('"')
                && let Some((v, _)) = rest.split_once('"')
            {
                return Some(v.to_owned());
            }
        }
    }
    None
}

fn lese_projekt_versionen(root: &Path) -> BTreeMap<&'static str, String> {
    let mut gefundene = BTreeMap::new();
    let p_version = root.join("VERSION");
    if fs::symlink_metadata(&p_version).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
        && let Ok(t) = fs::read_to_string(&p_version)
    {
        let v = t.trim();
        if !v.is_empty() {
            gefundene.insert("VERSION", v.to_owned());
        }
    }
    let p_cargo = root.join("Cargo.toml");
    if fs::symlink_metadata(&p_cargo).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
        && let Ok(t) = fs::read_to_string(&p_cargo)
        && let Some(v) = cargo_toml_version(&t)
    {
        gefundene.insert("Cargo.toml", v);
    }
    let p_pkg = root.join("package.json");
    if fs::symlink_metadata(&p_pkg).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
        && let Ok(t) = fs::read_to_string(&p_pkg)
        && let Ok(val) = serde_json::from_str::<Value>(&t)
        && let Some(v) = val.get("version").and_then(Value::as_str)
    {
        gefundene.insert("package.json", v.trim().to_owned());
    }
    let p_pubspec = root.join("pubspec.yaml");
    if fs::symlink_metadata(&p_pubspec).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
        && let Ok(t) = fs::read_to_string(&p_pubspec)
    {
        for zeile in t.lines() {
            let z = zeile.trim();
            if z.starts_with('#') {
                continue;
            }
            if let Some(rest) = z.strip_prefix("version:") {
                let v = rest.trim().trim_matches('"').trim_matches('\'');
                if !v.is_empty() {
                    gefundene.insert("pubspec.yaml", v.to_owned());
                }
                break;
            }
        }
    }
    gefundene
}

fn git_ausgabe(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn pruefe_git_regeln(root: &Path, s: &Standards, commits: usize, findings: &mut Vec<Befund>) {
    if s.commit_style == CommitStil::Conventional {
        let anzahl = commits.to_string();
        if let Some(aus) = git_ausgabe(
            root,
            &["log", "--no-merges", "-n", &anzahl, "--format=%H\t%s"],
        ) {
            for zeile in aus.lines() {
                if let Some((hash, betreff)) = zeile.split_once('\t')
                    && let Err(grund) = commit_betreff_pruefen(betreff)
                {
                    let kurz: String = hash.chars().take(7).collect();
                    findings.push(Befund {
                        severity: Schwere::Error,
                        rule: "conventional_commit".to_owned(),
                        location: format!("git:{kurz}"),
                        message: format!("{grund}: `{betreff}`"),
                    });
                }
            }
        }
    }
    if matches!(
        s.branching,
        BranchingModell::TaskBranch | BranchingModell::PrRequired
    ) && let Some(zweig) = git_ausgabe(root, &["symbolic-ref", "--short", "HEAD"])
    {
        let zweig = zweig.trim();
        let schmutzig =
            git_ausgabe(root, &["status", "--porcelain"]).is_some_and(|st| !st.trim().is_empty());
        if (zweig == "main" || zweig == "master") && schmutzig {
            findings.push(Befund {
                severity: Schwere::Warn,
                rule: "dirty_main_branch".to_owned(),
                location: format!("branch:{zweig}"),
                message: format!("Uncommitted changes directly on `{zweig}` (use a task branch)."),
            });
        } else if zweig != "main"
            && zweig != "master"
            && zweig != "development"
            && !ast_name_gueltig(zweig)
        {
            findings.push(Befund {
                severity: Schwere::Warn,
                rule: "branch_naming".to_owned(),
                location: format!("branch:{zweig}"),
                message: format!(
                    "Branch `{zweig}` does not match `feat|fix|docs|refactor|test|chore/<name>`."
                ),
            });
        }
    }
}

fn pruefe_versionen_und_changelog(root: &Path, s: &Standards, findings: &mut Vec<Befund>) {
    let versionen = lese_projekt_versionen(root);
    if s.versioning != Versionierung::Off {
        for (datei, wert) in &versionen {
            let gueltig = match s.versioning {
                Versionierung::Semver => ist_semver(wert),
                Versionierung::Calver => ist_calver(wert),
                Versionierung::Off => true,
            };
            if !gueltig {
                let schema_name = if s.versioning == Versionierung::Semver {
                    "SemVer"
                } else {
                    "CalVer"
                };
                findings.push(Befund {
                    severity: Schwere::Error,
                    rule: "version_format".to_owned(),
                    location: (*datei).to_owned(),
                    message: format!("Version `{wert}` does not match {schema_name}."),
                });
            }
        }
        if let Some(ssot_ver) = versionen.get("VERSION") {
            for (datei, wert) in &versionen {
                if *datei != "VERSION" && wert != ssot_ver {
                    findings.push(Befund {
                        severity: Schwere::Warn,
                        rule: "version_mismatch".to_owned(),
                        location: (*datei).to_owned(),
                        message: format!("Version `{wert}` differs from VERSION (`{ssot_ver}`)."),
                    });
                }
            }
        }
    }

    if s.changelog == ChangelogFormat::KeepAChangelog {
        let p_changelog = root.join("CHANGELOG.md");
        if fs::symlink_metadata(&p_changelog)
            .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
            && let Ok(inhalt) = fs::read_to_string(&p_changelog)
        {
            let hat_abschnitte = inhalt.lines().any(|z| z.trim_start().starts_with("## ["));
            if !hat_abschnitte {
                findings.push(Befund {
                    severity: Schwere::Warn,
                    rule: "changelog_format".to_owned(),
                    location: "CHANGELOG.md".to_owned(),
                    message: "No `## [Version]` or `## [Unreleased]` sections found per Keep a Changelog."
                        .to_owned(),
                });
            }
            if let Some(ssot_ver) = versionen.get("VERSION")
                && !inhalt.contains(&format!("[{ssot_ver}]"))
            {
                findings.push(Befund {
                    severity: Schwere::Warn,
                    rule: "changelog_version_missing".to_owned(),
                    location: "CHANGELOG.md".to_owned(),
                    message: format!("Aktuelle VERSION `{ssot_ver}` hat keinen Eintrag `[{ssot_ver}]` im Changelog."),
                });
            }
        }
    }
}

/// Fuehrt den deterministischen Standard-Check fuer ein Projekt aus.
///
/// # Errors
///
/// Gibt `Err(Fehler::Bedienung)` zurueck, wenn `root` kein Verzeichnis ist, `commits`
/// ausserhalb von `1..=100` liegt oder die Standards nicht geladen werden koennen.
pub fn pruefe_projekt(root: &Path, commits: usize) -> Result<PruefBericht, Fehler> {
    if !root.is_dir() {
        return Err(Fehler::Bedienung(format!(
            "standards check: --root is not a directory: {}",
            root.display()
        )));
    }
    if commits == 0 || commits > 100 {
        return Err(Fehler::Bedienung(
            "standards check: --commits must be between 1 and 100".to_owned(),
        ));
    }
    let geladen =
        laden_fuer_projekt(root).map_err(|f| Fehler::Bedienung(format!("standards check: {f}")))?;
    let s = &geladen.standards;
    let mut findings = Vec::new();
    let ist_git = root.join(".git").exists();

    if ist_git {
        pruefe_git_regeln(root, s, commits, &mut findings);
    }
    pruefe_versionen_und_changelog(root, s, &mut findings);

    if s.adr && !root.join("docs/adr").is_dir() {
        findings.push(Befund {
            severity: Schwere::Warn,
            rule: "adr_dir_missing".to_owned(),
            location: "docs/adr".to_owned(),
            message: "ADR standard is enabled, but `docs/adr/` directory does not exist yet."
                .to_owned(),
        });
    }

    let errors = findings
        .iter()
        .filter(|b| b.severity == Schwere::Error)
        .count();
    let warnings = findings.len() - errors;
    Ok(PruefBericht {
        standards: geladen.standards,
        quelle_global: geladen.quelle_global,
        quelle_projekt: geladen.quelle_projekt,
        errors,
        warnings,
        findings,
    })
}

/// CLI-Einstiegspunkt `kalnor standards`.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn der ausgewaehlte Unterbefehl oder die JSON-Ausgabe fehlschlaegt.
pub fn ausfuehren(args: StandardsArgs) -> Result<i32, Fehler> {
    match args.befehl {
        StandardsBefehl::Show(a) => {
            let geladen = laden_fuer_projekt(&a.cwd)
                .map_err(|f| Fehler::Bedienung(format!("standards show: {f}")))?;
            let hat_ui_profil = a.cwd.join(".kalnor/ui-profile.json").is_file();
            let guide = als_guide_text(&geladen.standards, hat_ui_profil);
            if a.json {
                let aus = json!({
                    "standards": geladen.standards,
                    "quelle_global": geladen.quelle_global,
                    "quelle_projekt": geladen.quelle_projekt,
                    "hat_ui_profil": hat_ui_profil,
                    "guide": guide,
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&aus)
                        .map_err(|f| Fehler::Bedienung(f.to_string()))?
                );
            } else {
                println!(
                    "Quelle: global={} | projekt={} (.kalnor/standards.json)",
                    if geladen.quelle_global {
                        "ja"
                    } else {
                        "standard"
                    },
                    if geladen.quelle_projekt { "ja" } else { "nein" }
                );
                println!("{guide}");
            }
            Ok(0)
        }
        StandardsBefehl::Help(a) => {
            let kat = katalog();
            if a.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&kat)
                        .map_err(|f| Fehler::Bedienung(f.to_string()))?
                );
            } else if let Some(liste) = kat.as_array() {
                for eintrag in liste {
                    let titel = eintrag["titel"].as_str().unwrap_or("");
                    let gruppe = eintrag["gruppe"].as_str().unwrap_or("");
                    let key = eintrag["key"].as_str().unwrap_or("");
                    let kurz = eintrag["kurz"].as_str().unwrap_or("");
                    let erkl = eintrag["erklaerung"].as_str().unwrap_or("");
                    let bsp = eintrag["beispiel"].as_str().unwrap_or("");
                    println!("[{gruppe}] {titel} ({key})");
                    println!("  Kurz:       {kurz}");
                    println!("  Bedeutung:  {erkl}");
                    println!("  Beispiel:   {bsp}");
                    if let Some(opts) = eintrag["optionen"].as_array() {
                        println!("  Optionen:");
                        for o in opts {
                            println!(
                                "    - {} ({}): {} (Beispiel: {})",
                                o["label"].as_str().unwrap_or(""),
                                o["value"].as_str().unwrap_or(""),
                                o["kurz"].as_str().unwrap_or(""),
                                o["beispiel"].as_str().unwrap_or(""),
                            );
                        }
                    }
                    println!();
                }
            }
            Ok(0)
        }
        StandardsBefehl::Check(a) => {
            let bericht = pruefe_projekt(&a.root, a.commits)?;
            if a.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&bericht)
                        .map_err(|f| Fehler::Bedienung(f.to_string()))?
                );
            } else {
                println!(
                    "Standards check: {} error(s), {} warning(s)",
                    bericht.errors, bericht.warnings
                );
                for b in &bericht.findings {
                    let sev = if b.severity == Schwere::Error {
                        "ERROR"
                    } else {
                        "WARNING"
                    };
                    println!("- [{sev}] {} ({}): {}", b.rule, b.location, b.message);
                }
            }
            Ok(i32::from(bericht.errors > 0))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_standards_pass_json_schema_and_unknown_field_fails() {
        let mut val = serde_json::to_value(Standards::default()).unwrap();
        schema_pruefen(&val).unwrap();
        val["unbekannt"] = json!(true);
        assert!(schema_pruefen(&val).is_err());
    }

    #[test]
    fn projekt_ueberschreibung_mergt_teilmenge_und_lehnt_symlink_ab() {
        let ort = tempfile::tempdir().unwrap();
        let kalnor_dir = ort.path().join(".kalnor");
        fs::create_dir_all(&kalnor_dir).unwrap();
        fs::write(
            kalnor_dir.join("standards.json"),
            r#"{"commit_style":"off","adr":true,"ui_default_address":"sie"}"#,
        )
        .unwrap();

        let g = laden_fuer_projekt(ort.path()).unwrap();
        assert!(g.quelle_projekt);
        assert_eq!(g.standards.commit_style, CommitStil::Off);
        assert!(g.standards.adr);
        assert_eq!(g.standards.ui_default_address, AnredeStandard::Sie);
        assert!(g.standards.clean_code);

        #[cfg(unix)]
        {
            let ziel = ort.path().join("ziel.json");
            fs::write(&ziel, "{}").unwrap();
            let sym = tempfile::tempdir().unwrap();
            fs::create_dir_all(sym.path().join(".kalnor")).unwrap();
            std::os::unix::fs::symlink(&ziel, sym.path().join(".kalnor/standards.json")).unwrap();
            assert!(laden_fuer_projekt(sym.path()).is_err());
        }
    }

    #[test]
    fn guide_text_blendet_ausgeschaltetes_und_ui_defaults_bei_ui_profile_aus() {
        let s = Standards {
            clean_code: false,
            commit_style: CommitStil::Off,
            versioning: Versionierung::Off,
            changelog: ChangelogFormat::Off,
            branching: BranchingModell::Off,
            security_baseline: false,
            test_discipline: false,
            adr: false,
            ..Standards::default()
        };
        assert!(als_guide_text(&s, true).is_empty());
        assert!(als_guide_text(&s, false).contains("UI default"));
        assert!(!als_guide_text(&Standards::default(), true).contains("UI default"));
        let standard_ui = als_guide_text(&Standards::default(), false);
        assert!(standard_ui.contains("UI default"));
        assert!(standard_ui.contains("UI best practices"));
        assert!(standard_ui.contains("overflow-wrap: normal"));
    }

    #[test]
    fn speichern_in_schreibt_atomar_mit_rechten_und_lehnt_symlink_ab() {
        let ort = tempfile::tempdir().unwrap();
        let ziel = ort.path().join("cfg/standards.v1.json");
        let s = Standards {
            adr: true,
            commit_style: CommitStil::Off,
            ..Standards::default()
        };
        speichern_in(&ziel, &s).unwrap();
        let val = sichere_json_datei(&ziel, GLOBAL_DATEI).unwrap();
        let geladen: Standards = serde_json::from_value(val).unwrap();
        assert_eq!(geladen, s);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&ziel).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let sym = ort.path().join("cfg/symlink.json");
            std::os::unix::fs::symlink(&ziel, &sym).unwrap();
            assert!(speichern_in(&sym, &s).is_err());
        }
    }

    #[test]
    fn commit_und_versions_pruefungen() {
        assert!(commit_betreff_pruefen("feat(ui): neuer Standards-Tab").is_ok());
        assert!(commit_betreff_pruefen("fix!: korrektur nach crash").is_ok());
        assert!(commit_betreff_pruefen("Update stuff").is_err());
        assert!(commit_betreff_pruefen("feat: Punkt am Ende.").is_err());
        assert!(commit_betreff_pruefen(&format!("feat: {}", "x".repeat(100))).is_err());

        assert!(ist_semver("0.1.0"));
        assert!(ist_semver("1.2.3-alpha.1+build.4"));
        assert!(!ist_semver("01.2.3"));
        assert!(!ist_semver("1.2"));

        assert!(ist_calver("2026.12"));
        assert!(ist_calver("2026.12.3"));
        assert!(!ist_calver("2026.13"));
    }

    #[test]
    fn projekt_check_findet_mismatch_changelog_und_adr() {
        let ort = tempfile::tempdir().unwrap();
        fs::create_dir_all(ort.path().join(".kalnor")).unwrap();
        fs::write(ort.path().join(".kalnor/standards.json"), r#"{"adr":true}"#).unwrap();
        fs::write(ort.path().join("VERSION"), "1.2.0\n").unwrap();
        fs::write(
            ort.path().join("Cargo.toml"),
            "[package]\nname = \"x\"\nversion = \"1.1.0\"\n",
        )
        .unwrap();
        fs::write(
            ort.path().join("CHANGELOG.md"),
            "# Changes\nOhne Klammern\n",
        )
        .unwrap();

        let b = pruefe_projekt(ort.path(), 5).unwrap();
        assert_eq!(b.errors, 0);
        assert_eq!(b.warnings, 4);
        assert!(b.findings.iter().any(|f| f.rule == "version_mismatch"));
        assert!(b.findings.iter().any(|f| f.rule == "changelog_format"));
        assert!(
            b.findings
                .iter()
                .any(|f| f.rule == "changelog_version_missing")
        );
        assert!(b.findings.iter().any(|f| f.rule == "adr_dir_missing"));
    }

    #[test]
    fn hilfekatalog_deckt_alle_schluessel_und_optionen_ab() {
        let kat = katalog();
        let eintraege = kat.as_array().unwrap();
        let schluessel: Vec<&str> = eintraege.iter().filter_map(|e| e["key"].as_str()).collect();
        for erwartet in [
            "clean_code",
            "security_baseline",
            "test_discipline",
            "adr",
            "commit_style",
            "versioning",
            "changelog",
            "branching",
            "ui_default_preset",
            "ui_default_address",
        ] {
            assert!(
                schluessel.contains(&erwartet),
                "Schlüssel fehlt: {erwartet}"
            );
        }
        for e in eintraege {
            assert!(!e["kurz"].as_str().unwrap().is_empty());
            assert!(!e["erklaerung"].as_str().unwrap().is_empty());
            assert!(!e["beispiel"].as_str().unwrap().is_empty());
            if e["typ"] == "select" {
                let opts = e["optionen"].as_array().unwrap();
                assert!(opts.len() >= 2);
                for o in opts {
                    assert!(!o["value"].as_str().unwrap().is_empty());
                    assert!(!o["label"].as_str().unwrap().is_empty());
                    assert!(!o["kurz"].as_str().unwrap().is_empty());
                }
            }
        }
    }

    #[test]
    fn frontend_stack_erkennung_steuert_ui_defaults() {
        // Reines Rust-/CLI-Projekt ohne UI-Dateien oder ui-profile.json -> keine UI-Defaults!
        let backend = tempfile::tempdir().unwrap();
        std::fs::write(
            backend.path().join("Cargo.toml"),
            "[package]\nname = \"cli\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(backend.path().join("src")).unwrap();
        std::fs::write(backend.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        assert!(!hat_frontend_stack(backend.path()));
        let guide_backend = als_guide_text_fuer_projekt(&Standards::default(), backend.path());
        assert!(guide_backend.contains("Clean Code"), "{guide_backend}");
        assert!(
            !guide_backend.contains("UI-Vorgabe"),
            "CLI-Projekt darf keine UI-Defaults erhalten: {guide_backend}"
        );
        assert!(
            !guide_backend.contains("UI-Best-Practices"),
            "{guide_backend}"
        );

        // Frontend-Projekt (package.json mit react) ohne ui-profile.json -> UI-Defaults aktiv!
        let frontend = tempfile::tempdir().unwrap();
        std::fs::write(
            frontend.path().join("package.json"),
            r#"{"dependencies":{"react":"^19.0.0"}}"#,
        )
        .unwrap();
        assert!(hat_frontend_stack(frontend.path()));
        let guide_frontend = als_guide_text_fuer_projekt(&Standards::default(), frontend.path());
        assert!(guide_frontend.contains("UI default"), "{guide_frontend}");
        assert!(
            guide_frontend.contains("UI best practices"),
            "{guide_frontend}"
        );

        // Flutter-Projekt (pubspec.yaml) -> erkannt!
        let flutter = tempfile::tempdir().unwrap();
        std::fs::write(flutter.path().join("pubspec.yaml"), "name: app\n").unwrap();
        assert!(hat_frontend_stack(flutter.path()));

        // Mit eigenem .kalnor/ui-profile.json -> UI-Defaults entfallen zugunsten ui-profile.json.
        std::fs::create_dir_all(frontend.path().join(".kalnor")).unwrap();
        std::fs::write(
            frontend.path().join(".kalnor/ui-profile.json"),
            r#"{"version":1}"#,
        )
        .unwrap();
        let guide_mit_profil = als_guide_text_fuer_projekt(&Standards::default(), frontend.path());
        assert!(
            !guide_mit_profil.contains("UI default"),
            "{guide_mit_profil}"
        );
    }
}
