//! `kalnor env hooks`: registriert native `kalnor hook ...` Handler und Claude-Baseline.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::fehler::Fehler;
use crate::wissen::{Quellen, quellen_laden};

use super::{atomar_schreiben_modus, home_dir, kalnor_binary_pfad, lese_json_objekt};

const BASELINE_SKILLS: [(&str, &str); 46] = [
    ("dataviz", "user-invocable-only"),
    ("keybindings-help", "user-invocable-only"),
    ("artifact-design", "name-only"),
    ("artifact-capabilities", "name-only"),
    ("run-tests", "user-invocable-only"),
    ("test-anti-patterns", "user-invocable-only"),
    ("analyzing-dotnet-performance", "user-invocable-only"),
    ("msbuild-antipatterns", "user-invocable-only"),
    ("binlog-failure-analysis", "user-invocable-only"),
    ("optimizing-ef-core-queries", "user-invocable-only"),
    ("migrate-dotnet10-to-dotnet11", "user-invocable-only"),
    ("csharp-xunit", "user-invocable-only"),
    ("dotnet-best-practices", "user-invocable-only"),
    ("powerbi-modeling", "user-invocable-only"),
    ("power-bi-dax-optimization", "user-invocable-only"),
    ("power-bi-model-design-review", "user-invocable-only"),
    (
        "power-bi-performance-troubleshooting",
        "user-invocable-only",
    ),
    ("multi-stage-dockerfile", "user-invocable-only"),
    ("cdrf-expert", "user-invocable-only"),
    ("cloudflare", "user-invocable-only"),
    ("cloudflare-one", "user-invocable-only"),
    ("cloudflare-one-migrations", "user-invocable-only"),
    ("dart-add-unit-test", "user-invocable-only"),
    ("dart-collect-coverage", "user-invocable-only"),
    ("dart-fix-runtime-errors", "user-invocable-only"),
    ("dart-resolve-package-conflicts", "user-invocable-only"),
    ("dart-run-static-analysis", "user-invocable-only"),
    ("django-access-review", "user-invocable-only"),
    ("django-celery-expert", "user-invocable-only"),
    ("django-expert", "user-invocable-only"),
    ("django-perf-review", "user-invocable-only"),
    ("durable-objects", "user-invocable-only"),
    ("flutter-add-integration-test", "user-invocable-only"),
    ("flutter-add-widget-test", "user-invocable-only"),
    (
        "flutter-apply-architecture-best-practices",
        "user-invocable-only",
    ),
    ("flutter-build-responsive-layout", "user-invocable-only"),
    ("flutter-fix-layout-issues", "user-invocable-only"),
    (
        "flutter-implement-json-serialization",
        "user-invocable-only",
    ),
    ("flutter-setup-declarative-routing", "user-invocable-only"),
    ("flutter-setup-localization", "user-invocable-only"),
    ("postgresql-optimization", "user-invocable-only"),
    ("postgresql-table-design", "user-invocable-only"),
    ("sql-code-review", "user-invocable-only"),
    ("sql-optimization-patterns", "user-invocable-only"),
    ("workers-best-practices", "user-invocable-only"),
    ("wrangler", "user-invocable-only"),
];

const BASELINE_SKILLS_OFF: [&str; 23] = [
    "algorithmic-art",
    "brand-guidelines",
    "built-in-browser",
    "canvas-design",
    "chrome-browser",
    "computer-use",
    "deep-research",
    "doc-coauthoring",
    "docs",
    "docx",
    "google-workspace",
    "import-memory",
    "internal-comms",
    "learn",
    "mcp-builder",
    "morning",
    "pdf",
    "pptx",
    "skill-creator",
    "slack-gif-creator",
    "theme-factory",
    "web-artifacts-builder",
    "xlsx",
];

const BASELINE_CLEANUP_DAYS: u64 = 365;
const AGY_MATCHER: &str = "run_command|write_file|edit_file";

fn handler_text(handler: &Value) -> String {
    if let Some(obj) = handler.as_object() {
        let mut teile = Vec::new();
        if let Some(c) = obj.get("command").and_then(Value::as_str) {
            teile.push(c.to_owned());
        }
        if let Some(cw) = obj.get("commandWindows").and_then(Value::as_str) {
            teile.push(cw.to_owned());
        }
        if let Some(arr) = obj.get("args").and_then(Value::as_array) {
            for a in arr {
                if let Some(s) = a.as_str() {
                    teile.push(s.to_owned());
                }
            }
        }
        teile.join(" ").replace('\\', "/").to_ascii_lowercase()
    } else {
        handler.to_string().replace('\\', "/").to_ascii_lowercase()
    }
}

fn ist_eigener_hook(handler: &Value, py_name: &str, subcmd: &str) -> bool {
    let text = handler_text(handler);
    text.contains(&format!("ai/hooks/{py_name}"))
        || (text.contains("kalnor") && text.contains(&format!("hook {subcmd}")))
}

fn claude_handler(bin: &str, subcmd: &str, msg: &str, timeout: Option<u64>) -> Value {
    let mut m = Map::new();
    m.insert("type".to_owned(), json!("command"));
    m.insert("command".to_owned(), json!(bin));
    m.insert("args".to_owned(), json!(["hook", subcmd]));
    m.insert("statusMessage".to_owned(), json!(msg));
    if let Some(t) = timeout {
        m.insert("timeout".to_owned(), json!(t));
    }
    Value::Object(m)
}

fn merge_claude_event(
    hooks: &mut Map<String, Value>,
    event: &str,
    matcher: Option<&str>,
    wanted: &Value,
    py_name: &str,
    subcmd: &str,
) -> bool {
    let mut changed = false;
    let entries = hooks
        .get(event)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut kept = Vec::new();
    let mut found = false;
    for entry in entries {
        let Some(obj) = entry.as_object() else {
            kept.push(entry);
            continue;
        };
        let entry_matcher = obj.get("matcher").and_then(Value::as_str);
        let Some(inner) = obj.get("hooks").and_then(Value::as_array) else {
            kept.push(entry);
            continue;
        };
        let mut keep_inner = Vec::new();
        for h in inner {
            if !ist_eigener_hook(h, py_name, subcmd) {
                keep_inner.push(h.clone());
            } else if matcher == entry_matcher && h == wanted && !found {
                keep_inner.push(h.clone());
                found = true;
            } else {
                changed = true;
            }
        }
        if !keep_inner.is_empty() {
            let mut neu = obj.clone();
            neu.insert("hooks".to_owned(), Value::Array(keep_inner));
            kept.push(Value::Object(neu));
        } else if !inner.is_empty() {
            changed = true;
        } else {
            kept.push(entry);
        }
    }
    if !found {
        let mut neu = Map::new();
        if let Some(m) = matcher {
            neu.insert("matcher".to_owned(), json!(m));
        }
        neu.insert("hooks".to_owned(), Value::Array(vec![wanted.clone()]));
        kept.push(Value::Object(neu));
        changed = true;
    }
    if changed {
        hooks.insert(event.to_owned(), Value::Array(kept));
    }
    changed
}

fn merge_unique_entries(list: &mut Vec<Value>, wanted: &[Value]) -> bool {
    let mut seen: BTreeSet<String> = list
        .iter()
        .filter_map(|v| serde_json::to_string(v).ok())
        .collect();
    let mut changed = false;
    for item in wanted {
        if let Ok(key) = serde_json::to_string(item)
            && seen.insert(key)
        {
            list.push(item.clone());
            changed = true;
        }
    }
    changed
}

fn claude_baseline_anwenden(settings: &mut Map<String, Value>) -> Result<bool, String> {
    let mut overrides = settings
        .remove("skillOverrides")
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();
    let mut base_changed = false;
    for (skill, mode) in BASELINE_SKILLS {
        if overrides.get(skill).and_then(Value::as_str) != Some(mode) {
            overrides.insert(skill.to_owned(), json!(mode));
            base_changed = true;
        }
    }
    for skill in BASELINE_SKILLS_OFF {
        if overrides.get(skill).and_then(Value::as_str) != Some("off") {
            overrides.insert(skill.to_owned(), json!("off"));
            base_changed = true;
        }
    }
    settings.insert("skillOverrides".to_owned(), Value::Object(overrides));

    if settings.get("autoMemoryEnabled").and_then(Value::as_bool) != Some(false) {
        settings.insert("autoMemoryEnabled".to_owned(), json!(false));
        base_changed = true;
    }
    if settings
        .get("cleanupPeriodDays")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        < BASELINE_CLEANUP_DAYS
    {
        settings.insert("cleanupPeriodDays".to_owned(), json!(BASELINE_CLEANUP_DAYS));
        base_changed = true;
    }

    let mut env = settings
        .remove("env")
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();
    if !env.contains_key("CLAUDE_CODE_SUBAGENT_MODEL") {
        env.insert("CLAUDE_CODE_SUBAGENT_MODEL".to_owned(), json!("sonnet"));
        base_changed = true;
    }
    settings.insert("env".to_owned(), Value::Object(env));

    let mut denied_mcp = settings
        .remove("deniedMcpServers")
        .and_then(|v| match v {
            Value::Array(a) => Some(a),
            _ => None,
        })
        .unwrap_or_default();
    base_changed |= merge_unique_entries(
        &mut denied_mcp,
        &[
            json!({"serverName": "claude.ai Stripe"}),
            json!({"serverUrl": "https://mcp.stripe.com"}),
        ],
    );
    settings.insert("deniedMcpServers".to_owned(), Value::Array(denied_mcp));

    let mut perms = settings
        .remove("permissions")
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();
    if let Some(d) = perms.get("deny")
        && !d.is_array()
    {
        return Err("settings.json: 'permissions.deny' ist keine Liste - Abbruch".to_owned());
    }
    let mut deny_rules = perms
        .remove("deny")
        .and_then(|v| match v {
            Value::Array(a) => Some(a),
            _ => None,
        })
        .unwrap_or_default();
    base_changed |= merge_unique_entries(&mut deny_rules, &[json!("mcp__claude_ai_Stripe")]);
    perms.insert("deny".to_owned(), Value::Array(deny_rules));
    settings.insert("permissions".to_owned(), Value::Object(perms));
    Ok(base_changed)
}

/// Aktualisiert `~/.claude/settings.json` idempotent auf native `kalnor hook`-Aufrufe.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn `settings.json` nicht lesbar/parsebar ist, erwartete
/// JSON-Abschnitte den falschen Typ haben oder die Datei nicht geschrieben werden kann.
pub fn claude_settings_aktualisieren(home: &Path, bin: &str) -> Result<String, String> {
    let claude_dir = home.join(".claude");
    if !claude_dir.is_dir() {
        return Ok("Claude-Hooks: ~/.claude fehlt (uebersprungen)".to_owned());
    }
    let path = claude_dir.join("settings.json");
    let (mut settings, existed) = lese_json_objekt(&path, false)?;

    for key in ["hooks", "skillOverrides", "permissions", "env"] {
        if let Some(val) = settings.get(key)
            && !val.is_object()
        {
            return Err(format!("settings.json: '{key}' ist kein Objekt - Abbruch"));
        }
    }
    if let Some(val) = settings.get("deniedMcpServers")
        && !val.is_array()
    {
        return Err("settings.json: 'deniedMcpServers' ist keine Liste - Abbruch".to_owned());
    }

    let mut hooks = settings
        .remove("hooks")
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();

    let flush_h = claude_handler(bin, "flush", "Kalnor: Sitzung im Daily festhalten", None);
    let ss_h = claude_handler(bin, "session-start", "Kalnor: Wissen laden", None);
    let sg_h = claude_handler(
        bin,
        "secrets-guard",
        "Kalnor: Git auf Secrets pruefen",
        Some(20),
    );
    let ag_h = claude_handler(
        bin,
        "archive-guard",
        "Kalnor: Archivschutz pruefen",
        Some(20),
    );

    let mut changed = false;
    changed |= merge_claude_event(
        &mut hooks,
        "SessionEnd",
        None,
        &flush_h,
        "flush.py",
        "flush",
    );
    changed |= merge_claude_event(
        &mut hooks,
        "PreCompact",
        None,
        &flush_h,
        "flush.py",
        "flush",
    );
    changed |= merge_claude_event(
        &mut hooks,
        "SessionStart",
        None,
        &ss_h,
        "session_start.py",
        "session-start",
    );
    changed |= merge_claude_event(
        &mut hooks,
        "PreToolUse",
        Some("Bash|PowerShell"),
        &sg_h,
        "secrets_guard.py",
        "secrets-guard",
    );
    changed |= merge_claude_event(
        &mut hooks,
        "PreToolUse",
        Some("Edit|Write|MultiEdit|NotebookEdit|Bash"),
        &ag_h,
        "archive_guard.py",
        "archive-guard",
    );
    settings.insert("hooks".to_owned(), Value::Object(hooks));

    let base_changed = claude_baseline_anwenden(&mut settings)?;

    if !changed && !base_changed {
        return Ok("Claude-Settings: bereits aktuell".to_owned());
    }

    if existed {
        let backup = claude_dir.join("settings.json.pre-aios");
        if !backup.exists() {
            let _ = fs::copy(&path, &backup);
        }
    }
    let modus = fs::metadata(&path)
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(0o600);
    let mut text = serde_json::to_string_pretty(&Value::Object(settings))
        .map_err(|e| format!("settings.json Serialisierung: {e}"))?;
    text.push('\n');
    atomar_schreiben_modus(&path, text.as_bytes(), modus)
        .map_err(|e| format!("settings.json schreiben: {e}"))?;
    Ok("Claude-Settings: Hooks und Baseline aktualisiert".to_owned())
}

struct CodexHookSpec<'a> {
    event: &'a str,
    matcher: &'a str,
    py_name: &'a str,
    subcmd: &'a str,
    msg: &'a str,
    timeout: Option<u64>,
}

fn merge_codex_event(hooks: &mut Map<String, Value>, bin: &str, spek: &CodexHookSpec<'_>) -> bool {
    let cmd_str = format!("{bin} hook {}", spek.subcmd);
    let groups = hooks
        .get(spek.event)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut kept = Vec::new();
    let mut found = false;
    let mut changed = false;
    let mut preserved_win: Option<String> = None;
    for group in &groups {
        if let Some(inner) = group.get("hooks").and_then(Value::as_array) {
            for h in inner {
                if ist_eigener_hook(h, spek.py_name, spek.subcmd)
                    && let Some(cw) = h.get("commandWindows").and_then(Value::as_str)
                    && preserved_win.is_none()
                {
                    preserved_win = Some(cw.to_owned());
                }
            }
        }
    }
    let mut wanted = Map::new();
    wanted.insert("type".to_owned(), json!("command"));
    wanted.insert("statusMessage".to_owned(), json!(spek.msg));
    wanted.insert("command".to_owned(), json!(cmd_str));
    if let Some(cw) = preserved_win {
        wanted.insert("commandWindows".to_owned(), json!(cw));
    }
    if let Some(t) = spek.timeout {
        wanted.insert("timeout".to_owned(), json!(t));
    }
    let wanted_val = Value::Object(wanted);

    for group in groups {
        let Some(obj) = group.as_object() else {
            kept.push(group);
            continue;
        };
        let Some(inner) = obj.get("hooks").and_then(Value::as_array) else {
            kept.push(group);
            continue;
        };
        let mut keep_inner = Vec::new();
        for h in inner {
            if !ist_eigener_hook(h, spek.py_name, spek.subcmd) {
                keep_inner.push(h.clone());
            } else if h == &wanted_val && !found {
                keep_inner.push(h.clone());
                found = true;
            } else {
                changed = true;
            }
        }
        if !keep_inner.is_empty() {
            let mut neu = obj.clone();
            neu.insert("hooks".to_owned(), Value::Array(keep_inner));
            kept.push(Value::Object(neu));
        } else if !inner.is_empty() {
            changed = true;
        } else {
            kept.push(group);
        }
    }
    if !found {
        kept.push(json!({"matcher": spek.matcher, "hooks": [wanted_val]}));
        changed = true;
    }
    hooks.insert(spek.event.to_owned(), Value::Array(kept));
    changed
}

/// Aktualisiert `~/.codex/hooks.json` idempotent auf native `kalnor hook`-Befehle.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn `hooks.json` nicht lesbar/parsebar ist, `hooks` kein
/// JSON-Objekt ist oder das Schreiben fehlschlaegt.
pub fn codex_hooks_aktualisieren(home: &Path, bin: &str) -> Result<String, String> {
    let codex_dir = home.join(".codex");
    if !codex_dir.is_dir() {
        return Ok("Codex-Hooks: ~/.codex fehlt (uebersprungen)".to_owned());
    }
    let path = codex_dir.join("hooks.json");
    let (mut data, _) = lese_json_objekt(&path, false)?;
    if let Some(v) = data.get("hooks")
        && !v.is_object()
    {
        return Err("hooks.json: 'hooks' ist kein Objekt - Abbruch".to_owned());
    }
    let mut hooks = data
        .remove("hooks")
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();

    let speks = [
        (
            "SessionStart",
            "*",
            "session_start.py",
            "session-start",
            "Kalnor: Wissen laden",
            None,
        ),
        (
            "PreToolUse",
            "Bash",
            "secrets_guard.py",
            "secrets-guard",
            "Kalnor: Git auf Secrets pruefen",
            Some(20),
        ),
        (
            "PreToolUse",
            "Bash",
            "archive_guard.py",
            "archive-guard",
            "Kalnor: Archivschutz pruefen",
            Some(20),
        ),
        (
            "SessionEnd",
            "*",
            "flush.py",
            "flush",
            "Kalnor: Sitzung im Daily festhalten",
            None,
        ),
        (
            "PreCompact",
            "*",
            "flush.py",
            "flush",
            "Kalnor: Sitzung im Daily festhalten",
            None,
        ),
    ];

    let mut changed = false;
    for (event, matcher, py_name, subcmd, msg, timeout) in speks {
        let spek = CodexHookSpec {
            event,
            matcher,
            py_name,
            subcmd,
            msg,
            timeout,
        };
        changed |= merge_codex_event(&mut hooks, bin, &spek);
    }

    if !changed {
        return Ok("Codex-Hooks: bereits aktuell".to_owned());
    }
    data.insert("hooks".to_owned(), Value::Object(hooks));
    let mut text = serde_json::to_string_pretty(&Value::Object(data))
        .map_err(|e| format!("hooks.json Serialisierung: {e}"))?;
    text.push('\n');
    atomar_schreiben_modus(&path, text.as_bytes(), 0o600)
        .map_err(|e| format!("hooks.json schreiben: {e}"))?;
    Ok("Codex-Hooks: auf native Hooks aktualisiert".to_owned())
}

fn toml_schluessel(zeile: &str) -> &str {
    zeile.split_once('=').map(|(k, _)| k.trim()).unwrap_or("")
}

/// Ein Repository kann mehrere Scopes mit unterschiedlichen Rechten enthalten.
/// Der CLI-Pfad schraenkt die Freigabe ein und erteilt selbst kein Schreibrecht.
fn schreib_pfade(quellen: &Quellen, repo: Option<&Path>) -> Vec<PathBuf> {
    let auswahl = match repo.map(fs::canonicalize).transpose() {
        Ok(pfad) => pfad,
        Err(_) => return Vec::new(),
    };
    quellen
        .write_roots
        .iter()
        .filter_map(|(scope, wurzel)| {
            let wurzel = fs::canonicalize(wurzel).ok()?;
            if auswahl.as_ref().is_some_and(|p| p != &wurzel) {
                return None;
            }
            let ziel = wurzel.join(scope);
            fs::symlink_metadata(&ziel).ok()?.is_dir().then_some(ziel)
        })
        .collect()
}

/// Ergaenzt Dokument-Fallback und explizit schreibbare Wissens-Scopes in Codex.
/// Ohne gueltige Quellenfreigabe bleibt `writable_roots` unveraendert.
///
/// # Errors
/// Liefert einen Fehler bei unlesbarer Konfiguration oder fehlgeschlagener Persistenz.
pub fn codex_config_aktualisieren(
    home: &Path,
    wissen_repo: Option<&Path>,
) -> Result<String, String> {
    let config = home.join(".codex/config.toml");
    if !config.is_file() {
        return Ok("Codex-Config: ~/.codex/config.toml fehlt (uebersprungen)".to_owned());
    }
    let text = fs::read_to_string(&config).map_err(|e| format!("config.toml nicht lesbar: {e}"))?;
    let mut zeilen: Vec<String> = text.lines().map(str::to_owned).collect();
    let mut meldungen = Vec::new();

    if !zeilen
        .iter()
        .any(|z| toml_schluessel(z) == "project_doc_fallback_filenames")
    {
        zeilen.insert(
            0,
            "project_doc_fallback_filenames = [\"CLAUDE.md\"]".to_owned(),
        );
        meldungen.push("project_doc_fallback_filenames gesetzt".to_owned());
    }

    let pfade = quellen_laden()
        .map(|quellen| schreib_pfade(&quellen, wissen_repo))
        .unwrap_or_default();
    if !pfade.is_empty() {
        let wurzeln = serde_json::to_string(&pfade)
            .map_err(|e| format!("Schreibpfade nicht darstellbar: {e}"))?;
        let wurzel_zeile = format!("writable_roots = {wurzeln}");
        let mut in_sektion = false;
        let mut sektion_idx = None;
        let mut roots_idx = None;
        for (i, zeile) in zeilen.iter().enumerate() {
            let kopf = zeile.trim();
            if kopf.starts_with('[') {
                in_sektion = kopf == "[sandbox_workspace_write]";
                if in_sektion {
                    sektion_idx = Some(i);
                }
            } else if in_sektion && toml_schluessel(zeile) == "writable_roots" {
                roots_idx = Some(i);
            }
        }
        if let Some(idx) = roots_idx {
            let wert = zeilen[idx]
                .split_once('=')
                .map(|(_, v)| v.trim())
                .unwrap_or("");
            if wert == wurzeln {
                // bereits enthalten
            } else if wert == "[]" {
                zeilen[idx] = wurzel_zeile;
                meldungen.push("writable_roots: Wissens-Repo eingetragen".to_owned());
            } else {
                meldungen.push(
                    "HINWEIS: writable_roots bereits belegt und enthaelt Wissens-Repo nicht"
                        .to_owned(),
                );
            }
        } else if let Some(idx) = sektion_idx {
            zeilen.insert(idx + 1, wurzel_zeile);
            meldungen.push("writable_roots: Wissens-Repo eingetragen".to_owned());
        } else {
            zeilen.push(String::new());
            zeilen.push("[sandbox_workspace_write]".to_owned());
            zeilen.push(wurzel_zeile);
            meldungen.push("writable_roots: Wissens-Repo eingetragen".to_owned());
        }
    }

    let mut neu = zeilen.join("\n");
    neu.push('\n');
    if neu.trim_end_matches('\n') != text.trim_end_matches('\n') {
        let modus = fs::metadata(&config)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0o600);
        atomar_schreiben_modus(&config, neu.as_bytes(), modus)
            .map_err(|e| format!("config.toml schreiben: {e}"))?;
    }
    if meldungen.is_empty() {
        Ok("Codex-Config: bereits aktuell".to_owned())
    } else {
        Ok(format!("Codex-Config: {}", meldungen.join("; ")))
    }
}

/// Aktualisiert `~/.gemini/config/hooks.json` idempotent auf `<bin> hook agy-adapter`.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn `hooks.json` nicht lesbar/parsebar ist oder nicht geschrieben
/// werden kann.
pub fn agy_hooks_aktualisieren(home: &Path, bin: &str) -> Result<String, String> {
    let dir = home.join(".gemini/config");
    if !dir.is_dir() {
        return Ok("agy-Hooks: ~/.gemini/config fehlt (uebersprungen)".to_owned());
    }
    let path = dir.join("hooks.json");
    let (mut data, _) = lese_json_objekt(&path, true)?;
    let legacy = data.get("kalnor").cloned().unwrap_or(Value::Null);
    let handler = json!({
        "type": "command",
        "command": format!("{bin} hook agy-adapter"),
        "timeout": 60,
    });
    let speks = [
        ("SessionStart", "Kalnor: Wissen laden", json!([handler])),
        (
            "PreToolUse",
            "Kalnor: Secrets und Archivschutz pruefen",
            json!([{"matcher": AGY_MATCHER, "hooks": [handler]}]),
        ),
        (
            "Stop",
            "Kalnor: Sitzung im Daily festhalten",
            json!([handler]),
        ),
    ];

    let mut changed = data.remove("kalnor").is_some();
    for (event, name, handlers) in speks {
        let mut cfg = Map::new();
        cfg.insert(event.to_owned(), handlers);
        let prev = data.get(name).unwrap_or(&legacy);
        if let Some(enabled) = prev.get("enabled") {
            cfg.insert("enabled".to_owned(), enabled.clone());
        }
        let target_val = Value::Object(cfg);
        if data.get(name) != Some(&target_val) {
            data.insert(name.to_owned(), target_val);
            changed = true;
        }
    }
    if !changed {
        return Ok("agy-Hooks: bereits aktuell".to_owned());
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(data))
        .map_err(|e| format!("hooks.json Serialisierung: {e}"))?;
    text.push('\n');
    atomar_schreiben_modus(&path, text.as_bytes(), 0o600)
        .map_err(|e| format!("hooks.json schreiben: {e}"))?;
    Ok("agy-Hooks: auf native Hooks aktualisiert".to_owned())
}

/// CLI-Einstieg fuer `kalnor env hooks`.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn das Home-Verzeichnis nicht bestimmt werden kann.
pub fn ausfuehren(
    binary_override: Option<&Path>,
    wissen_repo_override: Option<&Path>,
) -> Result<i32, Fehler> {
    let home = home_dir()?;
    let bin = kalnor_binary_pfad(binary_override, &home)
        .to_string_lossy()
        .into_owned();
    let ergebnisse = [
        claude_settings_aktualisieren(&home, &bin),
        codex_hooks_aktualisieren(&home, &bin),
        codex_config_aktualisieren(&home, wissen_repo_override),
        agy_hooks_aktualisieren(&home, &bin),
    ];
    let mut hat_fehler = false;
    for res in ergebnisse {
        match res {
            Ok(msg) => println!("{msg}"),
            Err(e) => {
                eprintln!("FEHLER: {e}");
                hat_fehler = true;
            }
        }
    }
    Ok(i32::from(hat_fehler))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_erhaelt_nur_freigegebene_scope_ordner_auch_mit_override() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path();
        fs::create_dir(repo.join("private")).unwrap();
        fs::create_dir(repo.join("work")).unwrap();
        std::os::unix::fs::symlink(repo.join("work"), repo.join("public")).unwrap();
        let mut daten = json!({"version": 1, "sources": {
            "work": {"root": repo, "read": true, "write": false}
        }});
        let laden = |daten: &Value| crate::wissen::quellen_aus_str(&daten.to_string()).unwrap();
        assert!(schreib_pfade(&laden(&daten), None).is_empty());
        assert!(schreib_pfade(&laden(&daten), Some(repo)).is_empty());
        for scope in ["private", "public"] {
            daten["sources"][scope] = json!({"root": repo, "read": true, "write": true});
        }
        let quellen = laden(&daten);
        assert_eq!(schreib_pfade(&quellen, None), vec![repo.join("private")]);
        assert_eq!(
            schreib_pfade(&quellen, Some(repo)),
            vec![repo.join("private")]
        );
        assert!(schreib_pfade(&quellen, Some(&repo.join("work"))).is_empty());
    }

    #[test]
    fn claude_settings_migriert_alt_hooks_und_schont_fremde() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        fs::create_dir_all(home.join(".claude")).unwrap();
        let alt = json!({
            "hooks": {
                "SessionStart": [{
                    "hooks": [
                        {"type": "command", "command": "python3", "args": ["/x/ai/hooks/session_start.py"]},
                        {"type": "command", "command": "/bin/fremd"}
                    ]
                }]
            }
        });
        fs::write(
            home.join(".claude/settings.json"),
            serde_json::to_string_pretty(&alt).unwrap(),
        )
        .unwrap();

        claude_settings_aktualisieren(home, "/home/u/.local/bin/kalnor").unwrap();
        let neu: Value =
            serde_json::from_str(&fs::read_to_string(home.join(".claude/settings.json")).unwrap())
                .unwrap();
        let txt = neu["hooks"]["SessionStart"].to_string();
        assert!(txt.contains("/bin/fremd"));
        assert!(txt.contains("session-start"));
        assert!(!txt.contains("session_start.py"));
        assert_eq!(neu["autoMemoryEnabled"], false);
        assert_eq!(neu["cleanupPeriodDays"], 365);
    }

    #[test]
    fn kaputtes_json_bricht_ohne_aenderung_ab() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        fs::create_dir_all(home.join(".gemini/config")).unwrap();
        fs::write(home.join(".gemini/config/hooks.json"), "{kaputt").unwrap();

        assert!(agy_hooks_aktualisieren(home, "/bin/kalnor").is_err());
        assert_eq!(
            fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap(),
            "{kaputt"
        );
    }
}
