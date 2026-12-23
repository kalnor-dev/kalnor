//! `kalnor hook archive-guard`: PreToolUse-Schutz fuer eingefrorene Archiv-Repos
//! mit Markerdatei `.archive-frozen` im Repo-Root.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::geheimnis_schutz::{self as sg, GuardError};
use super::hooks_state_dir;

const MARKER: &str = ".archive-frozen";
const MEASURE_TIMEOUT: Duration = Duration::from_secs(30);
/// Exit-Code, mit dem der Hook einen unzulässigen Zugriff blockiert.
pub const BLOCK: i32 = 2;

fn file_tool_key(tool: &str) -> Option<&'static str> {
    match tool {
        "Edit" | "Write" | "MultiEdit" => Some("file_path"),
        "NotebookEdit" => Some("notebook_path"),
        _ => None,
    }
}

fn find_root(start: &Path) -> Option<PathBuf> {
    let mut current = std::path::absolute(start).ok()?;
    loop {
        if current.join(MARKER).is_file() {
            return Some(current);
        }
        let parent = current.parent()?;
        current = parent.to_path_buf();
    }
}

fn load_allowlist(root: &Path) -> Result<Vec<String>, GuardError> {
    let text = fs::read_to_string(root.join(MARKER))
        .map_err(|_| GuardError("Marker-Datei unlesbar".to_owned()))?;
    let entries = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.replace('\\', "/"))
        .collect();
    Ok(entries)
}

fn allowed(rel: &str, allowlist: &[String]) -> bool {
    let norm = rel.replace('\\', "/");
    let parts: Vec<&str> = norm
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if parts.is_empty() || parts.contains(&"..") {
        return false;
    }
    let clean = parts.join("/");
    for entry in allowlist {
        if entry.ends_with('/') {
            if clean.starts_with(entry.as_str()) {
                return true;
            }
        } else if clean == *entry {
            return true;
        }
    }
    false
}

/// Kanonisiert wie `os.path.realpath`: loest den laengsten existierenden Vorfahren auf.
fn realpath_best_effort(pfad: &Path) -> PathBuf {
    let mut abs = std::path::absolute(pfad).unwrap_or_else(|_| pfad.to_path_buf());
    for _ in 0..40 {
        let mut rest = Vec::new();
        let mut cur = abs.as_path();
        let folge_link = loop {
            if let Ok(k) = fs::canonicalize(cur) {
                return rest.iter().rev().fold(k, |acc, seg| acc.join(seg));
            }
            if fs::symlink_metadata(cur)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
                && let Ok(ziel) = fs::read_link(cur)
            {
                let basis = if ziel.is_absolute() {
                    ziel
                } else {
                    cur.parent().unwrap_or_else(|| Path::new("/")).join(ziel)
                };
                let neu = rest.iter().rev().fold(basis, |acc, seg| acc.join(seg));
                break Some(std::path::absolute(&neu).unwrap_or(neu));
            }
            match (cur.parent(), cur.file_name()) {
                (Some(eltern), Some(name)) => {
                    rest.push(name.to_os_string());
                    cur = eltern;
                }
                _ => return abs,
            }
        };
        match folge_link {
            Some(neu) => abs = neu,
            None => return abs,
        }
    }
    abs
}

fn relative_posix(root: &Path, pfad: &Path) -> String {
    let root_real = realpath_best_effort(root);
    let pfad_real = realpath_best_effort(pfad);
    let mut rel_parts = Vec::new();
    let r_comps: Vec<_> = root_real.components().collect();
    let p_comps: Vec<_> = pfad_real.components().collect();
    let mut common = 0;
    while common < r_comps.len() && common < p_comps.len() && r_comps[common] == p_comps[common] {
        common += 1;
    }
    for _ in common..r_comps.len() {
        rel_parts.push("..".to_owned());
    }
    for c in &p_comps[common..] {
        rel_parts.push(c.as_os_str().to_string_lossy().into_owned());
    }
    if rel_parts.is_empty() {
        ".".to_owned()
    } else {
        rel_parts.join("/")
    }
}

fn check_file_tool(payload: &Value, tool: &str) -> Result<Vec<String>, GuardError> {
    let Some(key) = file_tool_key(tool) else {
        return Ok(Vec::new());
    };
    let Some(target_raw) = payload
        .get("tool_input")
        .and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Ok(Vec::new());
    };
    let cwd_raw = payload
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(sg::normalize_msys_path)
        .unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| ".".to_owned())
        });
    let target = sg::normalize_msys_path(target_raw);
    let abs = if Path::new(&target).is_absolute() {
        PathBuf::from(&target)
    } else {
        PathBuf::from(&cwd_raw).join(&target)
    };
    let resolved = realpath_best_effort(&abs);
    let start = resolved.parent().unwrap_or(&resolved);
    let Some(root) = find_root(start) else {
        return Ok(Vec::new());
    };
    let allowlist = load_allowlist(&root)?;
    let rel = relative_posix(&root, &resolved);
    if allowed(&rel, &allowlist) {
        Ok(Vec::new())
    } else {
        Ok(vec![rel])
    }
}

fn effective_dir(prefix: &[String], cwd: &Path) -> PathBuf {
    let mut dir = cwd.to_path_buf();
    let mut i = 1usize;
    while i < prefix.len() {
        if prefix[i] == "-C" && i + 1 < prefix.len() {
            dir = dir.join(&prefix[i + 1]);
            i += 2;
        } else if let Some(rest) = prefix[i].strip_prefix("-C") {
            dir = dir.join(rest);
            i += 1;
        } else {
            i += 1;
        }
    }
    dir
}

fn check_git(payload: &Value) -> Result<Option<Vec<String>>, GuardError> {
    if payload.get("tool_name").and_then(Value::as_str) != Some("Bash") {
        return Ok(None);
    }
    let Some(command) = payload
        .get("tool_input")
        .and_then(|v| v.get("command"))
        .and_then(Value::as_str)
    else {
        return Ok(None);
    };
    let segs = sg::segments(command);
    if segs.len() != 1 {
        return Ok(None);
    }
    let (is_stage, direct, _) = sg::stage_command(&segs[0]);
    if !(is_stage && direct) {
        return Ok(None);
    }
    let toks = sg::tokens(command)?;
    let Some((prefix, idx)) = sg::git_prefix(&toks)? else {
        return Ok(None);
    };
    if idx >= toks.len() {
        return Ok(None);
    }
    let sub = &toks[idx];
    let args = &toks[idx + 1..];
    if sub != "add" && sub != "commit" {
        return Ok(None);
    }
    let cwd_raw = payload
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(sg::normalize_msys_path)
        .unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| ".".to_owned())
        });
    let cwd = Path::new(&cwd_raw);
    let dir = effective_dir(&prefix, cwd);
    let Some(root) = find_root(&dir) else {
        return Ok(None);
    };
    let allowlist = load_allowlist(&root)?;
    let paths: Vec<String> = (|| -> Result<Vec<String>, GuardError> {
        sg::reject_git_context_env()?;
        if sub == "add" {
            sg::add_args(args)?;
            let mut argv: Vec<&str> = prefix.iter().map(String::as_str).collect();
            argv.extend(["-c", "core.quotePath=true", "add", "--dry-run", "--verbose"]);
            argv.extend(args.iter().map(String::as_str));
            let out = sg::run_git(&argv, cwd, MEASURE_TIMEOUT)?;
            Ok(sg::add_paths(&out)?.into_iter().map(|(_, p)| p).collect())
        } else {
            let all = sg::commit_all_changes(args)?;
            sg::commit_paths(&prefix, cwd, all, MEASURE_TIMEOUT)
        }
    })()
    .map_err(|exc| {
        GuardError(format!(
            "Messung im eingefrorenen Archiv nicht moeglich ({exc})"
        ))
    })?;

    Ok(Some(
        paths
            .into_iter()
            .filter(|p| !allowed(p, &allowlist))
            .collect(),
    ))
}

fn log_failure(tool: Option<&str>, detail: &str) {
    let dir = hooks_state_dir();
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let ts = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "?".to_owned());
    let path = dir.join("archive_guard.log");
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
    {
        let _ = writeln!(f, "{ts} tool={} {detail}", tool.unwrap_or("none"));
    }
}

/// Prueft ein Hook-Payload; `Err(grund)` bedeutet Blockierung (Exit 2).
///
/// # Errors
///
/// Gibt die Begründung zurück, wenn der Zugriff in einem eingefrorenen Archiv
/// blockiert wird oder die Prüfung fehlgeschlagen ist (fail-closed).
pub fn pruefe_payload(payload: &Value) -> Result<(), String> {
    let Some(tool) = payload.get("tool_name").and_then(Value::as_str) else {
        return Ok(());
    };
    if file_tool_key(tool).is_none() && tool != "Bash" {
        return Ok(());
    }
    let hits = if file_tool_key(tool).is_some() {
        match check_file_tool(payload, tool) {
            Ok(h) => h,
            Err(exc) => {
                log_failure(Some(tool), &format!("blockiert (fail-closed): {exc}"));
                return Err(format!(
                    "BLOCKIERT: Archiv-Guard konnte im eingefrorenen Archiv nicht pruefen: {exc}."
                ));
            }
        }
    } else {
        match check_git(payload) {
            Ok(Some(h)) => h,
            Ok(None) => Vec::new(),
            Err(exc) => {
                if exc.0.starts_with("Messung im eingefrorenen Archiv") {
                    log_failure(Some(tool), &format!("blockiert (fail-closed): {exc}"));
                    return Err(format!(
                        "BLOCKIERT: Archiv-Guard konnte im eingefrorenen Archiv nicht pruefen: {exc}."
                    ));
                }
                log_failure(Some(tool), &format!("nicht messbar (GuardError): {exc}"));
                Vec::new()
            }
        }
    };

    if !hits.is_empty() {
        let shown: Vec<String> = hits.iter().take(8).map(|p| format!("{p:?}")).collect();
        let more = if hits.len() > 8 {
            format!(" (+{} weitere)", hits.len() - 8)
        } else {
            String::new()
        };
        return Err(format!(
            "BLOCKIERT: eingefrorenes Archiv (.archive-frozen), geschuetzter Pfad: {}{more}. \
             Neue Erkenntnisse gehoeren in das Wissens-Repo.",
            shown.join(", ")
        ));
    }
    Ok(())
}

/// CLI-Einstieg: liest Payload von `stdin`, gibt Exit `0` oder `2` zurueck.
pub fn ausfuehren() -> i32 {
    let mut input = String::new();
    if io::stdin().read_to_string(&mut input).is_err() {
        return 0;
    }
    let Ok(payload) = serde_json::from_str::<Value>(&input) else {
        return 0;
    };
    match pruefe_payload(&payload) {
        Ok(()) => 0,
        Err(msg) => {
            eprintln!("{msg}");
            BLOCK
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::process::Command;

    #[test]
    fn eingefrorenes_archiv_blockiert_gesperrte_datei_und_symlinks() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("archiv");
        fs::create_dir_all(repo.join("erlaubt")).unwrap();
        fs::create_dir_all(repo.join("gesperrt")).unwrap();
        fs::write(repo.join(".archive-frozen"), "# comment\nerlaubt/\n").unwrap();

        let p_ok = json!({
            "tool_name": "Write",
            "tool_input": {"file_path": repo.join("erlaubt/notiz.md")},
            "cwd": repo,
        });
        assert!(pruefe_payload(&p_ok).is_ok());

        let p_bad = json!({
            "tool_name": "Edit",
            "tool_input": {"file_path": repo.join("gesperrt/daten.md")},
            "cwd": repo,
        });
        assert!(
            pruefe_payload(&p_bad)
                .unwrap_err()
                .contains(".archive-frozen")
        );

        let link = t.path().join("ausbruch.md");
        std::os::unix::fs::symlink(repo.join("gesperrt/daten.md"), &link).unwrap();
        let p_link = json!({
            "tool_name": "Write",
            "tool_input": {"file_path": link},
            "cwd": t.path(),
        });
        assert!(pruefe_payload(&p_link).is_err());
    }

    #[test]
    fn git_add_und_remove_im_archiv_werden_geprueft() {
        if super::super::git_test_isoliert(false) {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("archiv");
        fs::create_dir_all(repo.join("erlaubt")).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.name", "T"],
            vec!["config", "user.email", "t@e.invalid"],
        ] {
            Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap();
        }
        fs::write(repo.join(".archive-frozen"), "erlaubt/\n").unwrap();
        fs::write(repo.join("alt.txt"), "x\n").unwrap();
        Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["add", "alt.txt"])
            .output()
            .unwrap();
        Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["commit", "-m", "init"])
            .output()
            .unwrap();
        fs::remove_file(repo.join("alt.txt")).unwrap();

        let del = json!({
            "tool_name": "Bash",
            "tool_input": {"command": "git add alt.txt"},
            "cwd": repo,
        });
        assert!(pruefe_payload(&del).is_err());

        fs::write(repo.join("erlaubt/neu.txt"), "ok\n").unwrap();
        let add_ok = json!({
            "tool_name": "Bash",
            "tool_input": {"command": "git add erlaubt/neu.txt"},
            "cwd": repo,
        });
        assert!(pruefe_payload(&add_ok).is_ok());
    }
}
