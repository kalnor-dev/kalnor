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
                .map_err(|f| format!("standards.schema.json nicht lesbar: {f}"))?;
            jsonschema::options()
                .offline()
                .build(&schema)
                .map_err(|f| format!("standards.schema.json nicht baubar: {f}"))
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
        return Err(format!("Standards verletzen das Schema: {fehler}"));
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
        .map_err(|f| format!("{bezeichnung} nicht lesbar ({}): {f}", pfad.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "{bezeichnung} darf kein Symlink sein und muss eine reguläre Datei sein ({})",
            pfad.display()
        ));
    }
    if meta.len() > MAX_DATEI_BYTES {
        return Err(format!(
            "{bezeichnung} überschreitet das Limit von {} KiB",
            MAX_DATEI_BYTES / 1024
        ));
    }
    let text = fs::read_to_string(pfad)
        .map_err(|f| format!("{bezeichnung} nicht lesbar ({}): {f}", pfad.display()))?;
    serde_json::from_str(&text)
        .map_err(|f| format!("{bezeichnung} ungültiges JSON ({}): {f}", pfad.display()))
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
        .map_err(|f| format!("{GLOBAL_DATEI} ungültig ({}): {f}", pfad.display()))?;
    if s.version != 1 {
        return Err(format!(
            "{GLOBAL_DATEI}: unterstützte Version ist 1 (gefunden: {})",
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
        serde_json::from_value(wert).map_err(|f| format!("{PROJEKT_DATEI} ungültig: {f}"))?;
    if let Some(v) = ueberschreibung.version
        && v != 1
    {
        return Err(format!(
            "{PROJEKT_DATEI}: unterstützte Version ist 1 (gefunden: {v})"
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
    let pfad = global_datei().ok_or_else(|| "Konfigurationsordner nicht bestimmbar".to_owned())?;
    speichern_in(&pfad, s)
}

fn speichern_in(pfad: &Path, s: &Standards) -> Result<(), String> {
    if s.version != 1 {
        return Err(format!(
            "Standards-Version muss 1 sein (erhalten: {})",
            s.version
        ));
    }
    let wert =
        serde_json::to_value(s).map_err(|f| format!("Serialisierung fehlgeschlagen: {f}"))?;
    schema_pruefen(&wert)?;
    let ordner = pfad
        .parent()
        .ok_or_else(|| "Konfigurationsordner nicht bestimmbar".to_owned())?;
    if let Ok(meta) = fs::symlink_metadata(pfad)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "{GLOBAL_DATEI} darf kein Symlink sein ({})",
            pfad.display()
        ));
    }
    fs::create_dir_all(ordner).map_err(|f| format!("Konfigurationsordner nicht anlegbar: {f}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(ordner, fs::Permissions::from_mode(0o700));
    }
    let mut text = serde_json::to_string_pretty(&wert)
        .map_err(|f| format!("JSON-Formatierung fehlgeschlagen: {f}"))?;
    text.push('\n');
    crate::kette::dateien::atomar_schreiben(pfad, text.as_bytes())
        .map_err(|f| format!("{GLOBAL_DATEI} konnte nicht gespeichert werden: {f}"))
}

fn katalog_code_und_qualitaet() -> Vec<Value> {
    vec![
        json!({
            "key": "clean_code",
            "gruppe": "Code & Qualität",
            "typ": "bool",
            "titel": "Clean Code & KISS",
            "kurz": "Kleine, klar benannte Funktionen ohne Duplikate und ohne schnelle Workarounds.",
            "erklaerung": "Verlangt einfache, direkt verständliche Lösungen: wiederkehrende Logik bündeln, tiefe Verschachtelung vermeiden, bei Fehlern die Ursache beheben und keine Code-Teile auf Vorrat anlegen. So bleibt das Projekt wartbar, auch wenn später ein anderes Modell daran weiterarbeitet.",
            "beispiel": "Gemeinsamen Parser in eine Hilfsfunktion auslagern statt denselben Block dreimal zu kopieren; echte Fehlerursache fixen statt ein Symptom zu überdecken."
        }),
        json!({
            "key": "security_baseline",
            "gruppe": "Code & Qualität",
            "typ": "bool",
            "titel": "Security- & Privacy-Baseline",
            "kurz": "Eingaben an Systemgrenzen prüfen und nie Geheimnisse in Code oder Logs legen.",
            "erklaerung": "Verpflichtet Agenten auf saubere Validierung an API-, Datei- und Shell-Grenzen: Eingaben sind Daten und werden nie als Befehle ausgeführt, Geheimnisse bleiben außerhalb des Repos, und Krypto wird nie selbst erfunden. Ideal immer aktiv lassen — schützt auch interne Tools vor Fehlern und Datenlecks.",
            "beispiel": "Pfade auf Traversal prüfen, SQL/Shell-Argumente parametrisieren, Tokens nur aus `~/.config/kalnor/secrets/` lesen."
        }),
        json!({
            "key": "test_discipline",
            "gruppe": "Code & Qualität",
            "typ": "bool",
            "titel": "Test- & Grenzfall-Disziplin",
            "kurz": "Neben Erfolgsfällen auch Fehler-, Grenz- und Missbrauchsfälle mit künstlichen Testdaten prüfen.",
            "erklaerung": "Reine Schönwetter-Tests übersehen oft Off-by-one-Fehler, ungültige Eingaben oder Abbrüche. Mit dieser Regel prüft der Agent Werte direkt unter, auf und über Grenzen sowie klare Ablehnungsfälle — immer mit isolierten Testdaten statt echten Kontodaten.",
            "beispiel": "Leere Eingabe, Maximalwert + 1, ungültiges Unicode/JSON und fehlende Rechte genauso testen wie den Normalfall."
        }),
        json!({
            "key": "adr",
            "gruppe": "Code & Qualität",
            "typ": "bool",
            "titel": "Architektur-Notizen (ADRs)",
            "kurz": "Hält größere Architektur-Entscheidungen kurz und datiert unter `docs/adr/` fest.",
            "erklaerung": "Ein Architecture Decision Record erklärt in wenigen Zeilen das Problem, die gewählte Lösung und warum Alternativen verworfen wurden. Sinnvoll für größere oder langlebige Projekte; bei kleinen Einmal-Skripten eher Ballast.",
            "beispiel": "`docs/adr/0001-sqlite-ledger.md`: Entscheidung für append-only SQLite statt verteilter Datenbank samt Konsequenzen."
        }),
    ]
}

fn katalog_branching() -> Value {
    json!({
        "key": "branching",
        "gruppe": "Git & Versionierung",
        "typ": "select",
        "titel": "Branch-Modell",
        "kurz": "Steuert, ob Änderungen auf Task-Branches, per Pull Request oder direkt entwickelt werden.",
        "erklaerung": "Saubere Task-Branches halten `main` jederzeit baubar, auch wenn eine Sitzung abbricht oder Experimente verworfen werden. `PR Pflicht` passt besonders für Team-Repos mit zweitem Review.",
        "beispiel": "`feat/login-reset` oder `fix/table-overflow` statt unfertiger Commits auf `main`.",
        "optionen": [
            {
                "value": "task_branch",
                "label": "Task-Branch (Standard)",
                "kurz": "Arbeit auf `feat|fix|docs|refactor|test|chore/<kurzname>`; Merge nach `main` erst nach grünen Tests.",
                "beispiel": "git checkout -b fix/row-alignment"
            },
            {
                "value": "pr_required",
                "label": "Pull Request Pflicht (Team)",
                "kurz": "Wie Task-Branch, aber nie Direkt-Merge auf `main` — Zusammenführung über Pull Request.",
                "beispiel": "Task-Branch pushen und PR zur Freigabe öffnen"
            },
            {
                "value": "trunk_based",
                "label": "Trunk-Based (Direkt auf Hauptzweig)",
                "kurz": "Kleine, sofort grüne Commits direkt auf dem Hauptzweig (z. B. reine Wissens- oder Einzel-Notizen).",
                "beispiel": "Direkter Commit mit unmittelbarer Validierung"
            },
            {
                "value": "off",
                "label": "Aus",
                "kurz": "Keine Vorgabe zu Branches.",
                "beispiel": "Beliebige lokale Zweigstruktur"
            }
        ]
    })
}

fn katalog_git_und_versionierung() -> Vec<Value> {
    vec![
        json!({
            "key": "commit_style",
            "gruppe": "Git & Versionierung",
            "typ": "select",
            "titel": "Commit-Nachrichten (Conventional Commits)",
            "kurz": "Einheitliches Präfix wie `feat:` oder `fix:` für klare Historie und automatische Versionssprünge.",
            "erklaerung": "Conventional Commits geben jedem Commit einen klaren Typ (`feat`, `fix`, `refactor`, `docs`, `test`, `chore`). Dadurch erkennt man sofort, was passiert ist — und welches SemVer-Update daraus folgt. `kalnor standards check` prüft die letzten Commits automatisch.",
            "beispiel": "`feat(auth): Passwort-Reset ergänzen` oder `fix(web): Überlauf in Tabelle beheben`",
            "optionen": [
                {
                    "value": "conventional",
                    "label": "Conventional Commits",
                    "kurz": "Präfix `feat|fix|refactor|docs|test|chore(bereich): beschreibung` (max. 100 Zeichen, kein Punkt am Ende).",
                    "beispiel": "feat(ui): Tab für Entwicklungsstandards ergänzt"
                },
                {
                    "value": "off",
                    "label": "Aus (frei)",
                    "kurz": "Keine Formatvorgabe für Commit-Betreffs.",
                    "beispiel": "Tabellen-Alignment im Dashboard korrigiert"
                }
            ]
        }),
        json!({
            "key": "versioning",
            "gruppe": "Git & Versionierung",
            "typ": "select",
            "titel": "Versionierung",
            "kurz": "Legt fest, wie Releases gezählt und Versionsdateien geprüft werden.",
            "erklaerung": "Eine klare Versionsregel verhindert chaotische Sprünge zwischen `VERSION`, `Cargo.toml` oder `package.json`. Der Host-Check prüft vorhandene Versionsdateien auf gültiges Format und warnt bei Abweichungen untereinander.",
            "beispiel": "Bei SemVer: `fix` → `1.2.4`, `feat` → `1.3.0`, inkompatibler Umbau → `2.0.0`.",
            "optionen": [
                {
                    "value": "semver",
                    "label": "SemVer (MAJOR.MINOR.PATCH)",
                    "kurz": "PATCH für Fehlerbehebungen, MINOR für abwärtskompatible Features, MAJOR für Breaking Changes.",
                    "beispiel": "0.18.1 → 0.19.0 (neues Feature)"
                },
                {
                    "value": "calver",
                    "label": "CalVer (JJJJ.MM[.PATCH])",
                    "kurz": "Datumsbasierte Versionen, z. B. für laufend deployte Homelab- oder Konfig-Repos.",
                    "beispiel": "2026.12 oder 2026.12.1"
                },
                {
                    "value": "off",
                    "label": "Aus",
                    "kurz": "Keine automatische Prüfung von Versionsdateien.",
                    "beispiel": "Interne Prototypen ohne Versionsnummer"
                }
            ]
        }),
        json!({
            "key": "changelog",
            "gruppe": "Git & Versionierung",
            "typ": "select",
            "titel": "Changelog-Format",
            "kurz": "Legt fest, wie sichtbare Änderungen in `CHANGELOG.md` dokumentiert werden.",
            "erklaerung": "Mit `Keep a Changelog` landen Änderungen lesbar nach `Added`, `Changed`, `Fixed`, `Removed` unter der jeweiligen Version statt roher Git-Logs. So sieht man vor einem Release auf einen Blick, was sich geändert hat.",
            "beispiel": "`## [0.19.0] - 2026-12-03` mit Unterpunkten unter `### Added` / `### Fixed`.",
            "optionen": [
                {
                    "value": "keep_a_changelog",
                    "label": "Keep a Changelog",
                    "kurz": "Strukturierte Abschnitte `## [Version]` und `[Unreleased]` in `CHANGELOG.md`.",
                    "beispiel": "## [1.2.0] - 2026-12-03"
                },
                {
                    "value": "off",
                    "label": "Aus",
                    "kurz": "Keine Vorgabe für das Format von `CHANGELOG.md`.",
                    "beispiel": "Kleines Tool ohne Release-Notes"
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
            "gruppe": "UI-Vorgabe (ohne Projektprofil)",
            "typ": "select",
            "titel": "Standard-UI-Profil",
            "kurz": "Greift automatisch, wenn ein Projekt noch keine eigene `.kalnor/ui-profile.json` mitbringt.",
            "erklaerung": "Bestimmt den gestalterischen Rahmen neuer Oberflächen: kompakte Werkzeuge nutzen auf Desktops die volle Breite (`workspace-full`, Fließtext innen auf 60–75 Zeichen begrenzt), sachliche Business-UIs bleiben ruhig und aufgeräumt, Spiele folgen ihrer Welt. Dazu gehören kühles Schiefergrau im Dark Mode (ohne Rein-Schwarz `#000` oder grelle Weiß-Blöcke), Helligkeits-Elevation mit feinen Linien, gedämpfte Akzentfarben, vollständige Zustände (Leer/Laden/Fehler/Disabled), `tabular-nums` für Zahlen und Barrierefreiheit (`<label>`, `:focus-visible`, Kontrast >= 4,5:1 in Hell und Dunkel).",
            "beispiel": "Für Admin-Tools und Dashboards passt `Werkzeug / Dense`; für Artikel oder Portale `Sachlich / Clean`.",
            "optionen": [
                {
                    "value": "tool-dense",
                    "label": "Werkzeug / Dense (Vollbreite)",
                    "kurz": "Volle Desktop-Breite mit Master-Detail/Tabellen/Panels, kompakte Kontrollen, Fließtext innen max. 60–75 Zeichen.",
                    "beispiel": "IDE, Leitstand, Ticket-Tool, Dashboards"
                },
                {
                    "value": "business-clean",
                    "label": "Sachlich / Clean",
                    "kurz": "Ruhiges Layout mit großzügigem Weißraum, klaren Formularen und einheitlichen Aktionshöhen.",
                    "beispiel": "Kundenportal, Buchung, Unternehmens-Webapp"
                },
                {
                    "value": "game-diegetic",
                    "label": "Spiel / Diegetisch",
                    "kurz": "Atmosphärische Oberflächen passend zur Spielwelt ohne generische SaaS-Optik.",
                    "beispiel": "Inventar, Karte, Quest-Log im Spiel"
                }
            ]
        }),
        json!({
            "key": "ui_default_address",
            "gruppe": "UI-Vorgabe (ohne Projektprofil)",
            "typ": "select",
            "titel": "Standard-Anrede in UI-Texten",
            "kurz": "Hält `Du` und `Sie` über alle Seiten hinweg einheitlich.",
            "erklaerung": "Vermischte Anreden („Wählen Sie eine Datei“ neben „Klicke auf Speichern“) fallen sofort als zusammengestückelte KI-Texte auf. Mit dieser Vorgabe bleibt die Ansprache konsistent, sofern kein Projektprofil etwas anderes verlangt.",
            "beispiel": "`Du`: „Speichern kannst du hier jederzeit rückgängig machen.“",
            "optionen": [
                {
                    "value": "du",
                    "label": "Du (informell)",
                    "kurz": "Persönliche, direkte Ansprache in Formularen, Hilfetexten und Meldungen.",
                    "beispiel": "Wähle einen Ordner, um zu starten."
                },
                {
                    "value": "sie",
                    "label": "Sie (formell)",
                    "kurz": "Sachlich-höfliche Sie-Form für Kunden- oder Behörden-Apps.",
                    "beispiel": "Wählen Sie einen Ordner, um zu starten."
                },
                {
                    "value": "none",
                    "label": "Neutral (ohne direkte Anrede)",
                    "kurz": "Vermeidet sowohl Du als auch Sie durch sachliche Imperative oder Substantive.",
                    "beispiel": "Ordner wählen, um zu starten."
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
            "- Clean Code (KISS/YAGNI): kleine, fokussierte Funktionen; keine Duplikate; Bugs an der Ursache beheben statt Workarounds."
                .to_owned(),
        );
    }
    match s.commit_style {
        CommitStil::Conventional => zeilen.push(
            "- Commits: Conventional Commits (`feat|fix|refactor|docs|test|chore(scope): beschreibung`, <=100 Zeichen, kein Punkt am Ende)."
                .to_owned(),
        ),
        CommitStil::Off => {}
    }
    match s.versioning {
        Versionierung::Semver => zeilen.push(
            "- Versionierung: SemVer (`MAJOR.MINOR.PATCH`: `fix` -> PATCH, `feat` -> MINOR, Breaking Change -> MAJOR); Versionsdateien konsistent halten."
                .to_owned(),
        ),
        Versionierung::Calver => zeilen.push(
            "- Versionierung: CalVer (`JJJJ.MM` / `JJJJ.MM.PATCH`) über alle Versionsdateien konsistent halten."
                .to_owned(),
        ),
        Versionierung::Off => {}
    }
    match s.changelog {
        ChangelogFormat::KeepAChangelog => zeilen.push(
            "- Changelog: Änderungen nutzerverständlich unter `## [Version]` / `Unreleased` nach Keep a Changelog führen (wenn `CHANGELOG.md` existiert)."
                .to_owned(),
        ),
        ChangelogFormat::Off => {}
    }
    match s.branching {
        BranchingModell::TaskBranch => zeilen.push(
            "- Git-Workflow: Nie unfertig direkt auf `main`; auf Task-Branch (`feat|fix|docs|refactor|test|chore/<name>`) arbeiten und erst nach grünen Tests mergen."
                .to_owned(),
        ),
        BranchingModell::PrRequired => zeilen.push(
            "- Git-Workflow: Task-Branch nutzen, nie direkt auf `main` mergen — Änderungen über Pull Request einreichen."
                .to_owned(),
        ),
        BranchingModell::TrunkBased => zeilen.push(
            "- Git-Workflow: Kleine, sofort getestete Änderungen direkt auf dem Hauptzweig."
                .to_owned(),
        ),
        BranchingModell::Off => {}
    }
    if s.security_baseline {
        zeilen.push(
            "- Sicherheit: Eingaben an Trust-Boundaries prüfen; keine Secrets in Code/Logs; keine eigenen Krypto-Primitiven."
                .to_owned(),
        );
    }
    if s.test_discipline {
        zeilen.push(
            "- Tests: Immer auch Fehler-, Grenz- und Missbrauchsfälle mit isolierten synthetischen Daten testen — nicht nur den Erfolgsfall."
                .to_owned(),
        );
    }
    if s.adr {
        zeilen.push(
            "- Architektur-Notizen: Größere Design-Entscheidungen knapp und datiert unter `docs/adr/` festhalten."
                .to_owned(),
        );
    }
    if ui_defaults_einbinden {
        let preset = match s.ui_default_preset {
            UiStandardPreset::ToolDense => {
                "tool-dense (volle Desktop-Breite für Werkzeuge/Tabellen, Fließtext innen 60–75 ch, einheitliche Controls, kein AI-Slop)"
            }
            UiStandardPreset::BusinessClean => {
                "business-clean (ruhiges Layout, einheitliche Controls, kein AI-Slop oder Entwickler-Jargon im UI)"
            }
            UiStandardPreset::GameDiegetic => {
                "game-diegetic (spielweltpassend ohne generische SaaS-Optik, kein Entwickler-Jargon im UI)"
            }
        };
        let anrede = match s.ui_default_address {
            AnredeStandard::Du => "du",
            AnredeStandard::Sie => "sie",
            AnredeStandard::None => "neutral (ohne Du/Sie)",
        };
        zeilen.push(format!(
            "- UI-Vorgabe (ohne eigenes .kalnor/ui-profile.json): Stil `{preset}`, Anrede `{anrede}`."
        ));
        zeilen.push(
            "- UI-Best-Practices (Standard für Oberflächen): Kühler Schiefer-/Graphit-Dark-Mode (kein #000000, kein matschiges Braun, keine grellen reinweißen Blöcke, Off-White-Text >= 4,5:1, Elevation über Helligkeit + feine Linien, gedämpfte Akzent-/Semantikfarben); 4px/8px-Raster, tabular-nums für Zahlen/Tabellen, min-width: 0 in Flex/Grid; Tabellenköpfe/-zellen nicht mitten im Wort umbrechen (overflow-wrap: normal, horizontaler Scroll bei Bedarf); echte Leer-/Lade-/Fehler-/Disabled-Zustände; semantische <button>/<a>/<label>, :focus-visible, Esc und prefers-reduced-motion."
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
        return Err("Commit-Betreff ist leer".to_owned());
    }
    if text.chars().count() > MAX_COMMIT_LEN {
        return Err(format!(
            "Commit-Betreff überschreitet {MAX_COMMIT_LEN} Zeichen ({})",
            text.chars().count()
        ));
    }
    if text.ends_with('.') {
        return Err("Commit-Betreff sollte nicht mit '.' enden".to_owned());
    }
    let Some((kopf, rest)) = text.split_once(": ") else {
        return Err(
            "Format `typ[(scope)][!]: beschreibung` erwartet (Leerzeichen nach ':' fehlt)"
                .to_owned(),
        );
    };
    if rest.trim().is_empty() {
        return Err("Beschreibung nach ': ' fehlt".to_owned());
    }
    let kopf = kopf.strip_suffix('!').unwrap_or(kopf);
    let (typ, scope) = match kopf.split_once('(') {
        Some((t, s)) => {
            let Some(s) = s.strip_suffix(')') else {
                return Err("Scope im Commit-Kopf ist nicht mit ')' geschlossen".to_owned());
            };
            if s.is_empty()
                || !s.bytes().all(|b| {
                    b.is_ascii_lowercase()
                        || b.is_ascii_digit()
                        || matches!(b, b'.' | b'_' | b'/' | b'-')
                })
            {
                return Err(format!("Ungültiger Commit-Scope `({s})`"));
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
            "Unbekannter Commit-Typ `{typ}` (erlaubt: {})",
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
                message: format!(
                    "Uncommittete Änderungen direkt auf `{zweig}` (vorgesehen ist ein Task-Branch)."
                ),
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
                    "Branch `{zweig}` folgt nicht dem Muster `feat|fix|docs|refactor|test|chore/<kurzname>`."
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
                    message: format!("Version `{wert}` entspricht nicht {schema_name}."),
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
                        message: format!("Version `{wert}` weicht von VERSION (`{ssot_ver}`) ab."),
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
                    message: "Keine `## [Version]`- oder `## [Unreleased]`-Abschnitte nach Keep a Changelog gefunden."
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
            "standards check: --root ist kein Verzeichnis: {}",
            root.display()
        )));
    }
    if commits == 0 || commits > 100 {
        return Err(Fehler::Bedienung(
            "standards check: --commits muss zwischen 1 und 100 liegen".to_owned(),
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
            message: "ADR-Standard ist aktiv, aber Verzeichnis `docs/adr/` existiert noch nicht."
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
                    "Standards-Check: {} Fehler, {} Warnung(en)",
                    bericht.errors, bericht.warnings
                );
                for b in &bericht.findings {
                    let sev = if b.severity == Schwere::Error {
                        "FEHLER"
                    } else {
                        "WARNUNG"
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
        assert!(als_guide_text(&s, false).contains("UI-Vorgabe"));
        assert!(!als_guide_text(&Standards::default(), true).contains("UI-Vorgabe"));
        let standard_ui = als_guide_text(&Standards::default(), false);
        assert!(standard_ui.contains("UI-Vorgabe"));
        assert!(standard_ui.contains("UI-Best-Practices"));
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
        assert!(guide_frontend.contains("UI-Vorgabe"), "{guide_frontend}");
        assert!(
            guide_frontend.contains("UI-Best-Practices"),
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
            !guide_mit_profil.contains("UI-Vorgabe"),
            "{guide_mit_profil}"
        );
    }
}
