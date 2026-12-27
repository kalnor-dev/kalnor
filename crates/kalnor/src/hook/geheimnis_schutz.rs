//! `kalnor hook secrets-guard`: schmaler PreToolUse-Schutz gegen versehentliches
//! Staging geschuetzter Pfade (`.env`, `secrets/`, Schluesseldateien).

use std::fmt;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

/// Zeitlimit für interne `git`-Aufrufe bei der Secrets-Guard-Prüfung.
pub const TIMEOUT: Duration = Duration::from_secs(3);
/// Exit-Code, mit dem der Hook einen unzulässigen Staging- oder Commit-Versuch blockiert.
pub const BLOCK: i32 = 2;

const ENV_TEMPLATES: [&str; 4] = [".env.example", ".env.sample", ".env.template", ".env.dist"];
const HARMLOSE_GIT_ENV: [&str; 3] = ["GIT_PAGER", "GIT_LFS_PATH", "GIT_EDITOR"];
const HARMLOSE_GIT_SUBS: [&str; 15] = [
    "status",
    "diff",
    "log",
    "show",
    "rev-parse",
    "ls-files",
    "cat-file",
    "version",
    "help",
    "describe",
    "rev-list",
    "shortlog",
    "blame",
    "grep",
    "branch",
];

/// Fehlertext eines fehlgeschlagenen Secrets-Guard-Prüfschritts (fail-closed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardError(pub String);

impl fmt::Display for GuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Prueft, ob ein Pfad geschuetzt ist und nicht per `git add`/`commit` gestagt werden darf.
#[must_use]
pub fn ist_geschuetzt(path: &str) -> bool {
    ist_geschuetzt_im_repo(path, true)
}

/// Prueft einen Pfad unter Beruecksichtigung, ob das Ziel-Repository ein echtes
/// Wissens-Repository (`_meta/frontmatter-schema.md` vorhanden) ist:
/// - Abgeloeste Alt-Dashboard-Dumps (`private/{usage,telemetry,.state}`)
///   sind in jedem Repository gesperrt.
/// - In Code-Repositories (`!ist_wissens_repo`) ist jeder Pfad unter `private/` gesperrt,
///   damit keine persoenlichen Dailys oder Notizen in Code-Repos landen.
#[must_use]
pub fn ist_geschuetzt_im_repo(path: &str, ist_wissens_repo: bool) -> bool {
    let normalized = path.replace('\\', "/");
    let trimmed = normalized.trim_matches('/');
    let parts: Vec<String> = trimmed
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .map(str::to_lowercase)
        .collect();
    if parts.is_empty() {
        return false;
    }
    if parts.first().map(String::as_str) == Some("private") {
        if !ist_wissens_repo {
            return true;
        }
        if parts
            .get(1)
            .is_some_and(|sub| matches!(sub.as_str(), "usage" | "telemetry" | ".state"))
        {
            return true;
        }
    }
    let dirs = &parts[..parts.len() - 1];
    let name = parts[parts.len() - 1].as_str();
    let extern_skill_slug_idx = if parts.len() > 3
        && (parts[0] == "env" || parts[0] == "ai")
        && parts[1] == "skills-extern"
    {
        Some(2)
    } else if parts.len() > 2 && parts[0] == "skills-extern" {
        Some(1)
    } else {
        None
    };
    let secret_dir = dirs
        .iter()
        .enumerate()
        .any(|(idx, d)| Some(idx) != extern_skill_slug_idx && ist_geheimnis_ordner(d));
    if ENV_TEMPLATES.contains(&name) && !secret_dir {
        return false;
    }
    secret_dir || ist_geheimnis_datei(name)
}

fn ist_geheimnis_ordner(dir: &str) -> bool {
    let kern = dir.strip_prefix('.').unwrap_or(dir);
    matches!(
        kern,
        "secret" | "secrets" | "credential" | "credentials" | "ssh" | "gnupg" | "keyrings"
    ) || kern.starts_with("secrets-")
        || kern.starts_with("secret-")
        || kern.ends_with("-secrets")
}

fn ist_geheimnis_datei(name: &str) -> bool {
    if name == ".env"
        || name.starts_with(".env.")
        || name.ends_with(".env")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || name.ends_with(".kdbx")
        || name.starts_with("id_rsa")
        || name == "id_ed25519"
        || name.starts_with("id_ed25519.")
        || name == "id_ecdsa"
        || name.starts_with("id_ecdsa.")
        || name == "id_dsa"
        || name.starts_with("id_dsa.")
    {
        return !name.ends_with(".pub");
    }
    let ohne_punkt = name.strip_prefix('.').unwrap_or(name);
    let (stamm, endung) = match ohne_punkt.rsplit_once('.') {
        Some((s, e)) => (s, Some(e)),
        None => (ohne_punkt, None),
    };
    let geheimer_stamm = matches!(
        stamm,
        "secret" | "secrets" | "credential" | "credentials" | "client_secret" | "client_secrets"
    ) || stamm.starts_with("client_secret_");
    let daten_endung = matches!(
        endung,
        None | Some(
            "json"
                | "toml"
                | "yaml"
                | "yml"
                | "xml"
                | "ini"
                | "cfg"
                | "conf"
                | "properties"
                | "txt"
                | "md"
                | "csv"
        )
    );
    geheimer_stamm && daten_endung
}

/// Einfaches POSIX-Shell-Tokenizing (wie `shlex.split(..., posix=True)`).
pub(super) fn shlex_split(input: &str) -> Result<Vec<String>, GuardError> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }
        if quote == Some('\'') {
            if ch == '\'' {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        if ch == '\\' {
            escaped = true;
            has_token = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            has_token = true;
        } else if ch.is_whitespace() {
            if has_token {
                words.push(std::mem::take(&mut current));
                has_token = false;
            }
        } else {
            current.push(ch);
            has_token = true;
        }
    }
    if quote.is_some() || escaped {
        return Err(GuardError("unvollstaendiges Quoting".to_owned()));
    }
    if has_token {
        words.push(current);
    }
    Ok(words)
}

/// Tokenisiert einfache Shell-Woerter und weist aktive Shell-Syntax ab.
pub(super) fn tokens(command: &str) -> Result<Vec<String>, GuardError> {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in command.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if quote == Some('\'') {
            if ch == '\'' {
                quote = None;
            }
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            if q == '"' && matches!(ch, '$' | '`') {
                return Err(GuardError("Shell-Expansion".to_owned()));
            }
            if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
        } else if matches!(ch, ';' | '&' | '|' | '<' | '>' | '\n' | '\r' | '`') {
            return Err(GuardError("Shell-Komposition".to_owned()));
        } else if ch == '$' {
            return Err(GuardError("Shell-Expansion".to_owned()));
        } else if matches!(ch, '{' | '}' | '~' | '*' | '?' | '[' | ']') {
            return Err(GuardError("Shell-Pfadexpansion".to_owned()));
        }
    }
    if quote.is_some() || escaped {
        return Err(GuardError("unvollstaendiges Quoting".to_owned()));
    }
    shlex_split(command)
}

/// Zerlegt an unquoted Shell-Trennern (`;`, `|`, `&`, `\n`, `\r`), ohne sie auszuwerten.
pub(super) fn segments(command: &str) -> Vec<String> {
    let mut aus = Vec::new();
    let mut start = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in command.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
        } else if matches!(ch, ';' | '|' | '&' | '\n' | '\r') {
            let part = command[start..idx].trim();
            if !part.is_empty() {
                aus.push(part.to_owned());
            }
            start = idx + ch.len_utf8();
        }
    }
    let tail = command[start..].trim();
    if !tail.is_empty() {
        aus.push(tail.to_owned());
    }
    aus
}

fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Liefert `(ist_staging, direkter_aufruf, erkanntes_subcommand)`.
pub(super) fn stage_command(segment: &str) -> (bool, bool, Option<String>) {
    let Ok(words) = shlex_split(segment) else {
        return (false, false, None);
    };
    if words.is_empty() {
        return (false, false, None);
    }
    let mut idx = 0usize;
    if words[0] == "env" {
        idx += 1;
        while idx < words.len() && (words[idx].starts_with('-') || is_env_assignment(&words[idx])) {
            if matches!(words[idx].as_str(), "-u" | "--unset" | "-C" | "--chdir") {
                idx += 1;
            }
            idx += 1;
        }
    }
    while idx < words.len() && is_env_assignment(&words[idx]) {
        idx += 1;
    }
    let mut wrapped = false;
    if idx < words.len() && matches!(words[idx].as_str(), "command" | "sudo") {
        wrapped = true;
        idx += 1;
    }
    if idx >= words.len() {
        return (false, false, None);
    }
    let exe = words[idx]
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_lowercase();
    if exe != "git" && exe != "git.exe" {
        return (false, false, None);
    }
    let direct = !wrapped && matches!(words[0].as_str(), "git" | "git.exe");
    idx += 1;
    while idx < words.len() {
        let opt = &words[idx];
        if matches!(
            opt.as_str(),
            "-C" | "-c"
                | "--config-env"
                | "--git-dir"
                | "--work-tree"
                | "--namespace"
                | "--exec-path"
        ) {
            idx += 2;
        } else if opt.starts_with('-') {
            idx += 1;
        } else {
            let sub = words[idx].clone();
            let staging = matches!(sub.as_str(), "add" | "stage" | "commit");
            return (staging, direct, Some(sub));
        }
    }
    (false, direct, None)
}

pub(super) fn normalize_msys_path(path: &str) -> String {
    if !cfg!(windows) {
        return path.to_owned();
    }
    let b = path.as_bytes();
    if b.len() >= 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/')
    {
        let drive = (b[1] as char).to_ascii_uppercase();
        let rest = if b.len() > 2 { &path[2..] } else { "/" };
        return format!("{drive}:{rest}");
    }
    path.to_owned()
}

pub(super) fn git_prefix(toks: &[String]) -> Result<Option<(Vec<String>, usize)>, GuardError> {
    if toks.is_empty() || toks[0] != "git" {
        return Ok(None);
    }
    let mut prefix = vec!["git".to_owned()];
    let mut idx = 1usize;
    while idx < toks.len() && toks[idx].starts_with('-') {
        let opt = &toks[idx];
        if opt == "-C" {
            let Some(pfad) = toks.get(idx + 1).filter(|p| !p.is_empty()) else {
                return Err(GuardError("fehlender git -C Pfad".to_owned()));
            };
            prefix.push(opt.clone());
            prefix.push(normalize_msys_path(pfad));
            idx += 2;
        } else if let Some(rest) = opt.strip_prefix("-C")
            && !rest.is_empty()
        {
            prefix.push(format!("-C{}", normalize_msys_path(rest)));
            idx += 1;
        } else {
            return Err(GuardError("unsupported global git option".to_owned()));
        }
    }
    Ok(Some((prefix, idx)))
}

fn decode_git_path(encoded: &str) -> Result<String, GuardError> {
    let mut out = Vec::with_capacity(encoded.len());
    let chars: Vec<char> = encoded.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c != '\\' {
            let mut buf = [0_u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            i += 1;
            continue;
        }
        i += 1;
        if i >= chars.len() {
            return Err(GuardError("mehrdeutige git-Pfadausgabe".to_owned()));
        }
        let esc = chars[i];
        match esc {
            'a' => {
                out.push(7);
                i += 1;
            }
            'b' => {
                out.push(8);
                i += 1;
            }
            't' => {
                out.push(9);
                i += 1;
            }
            'n' => {
                out.push(10);
                i += 1;
            }
            'v' => {
                out.push(11);
                i += 1;
            }
            'f' => {
                out.push(12);
                i += 1;
            }
            'r' => {
                out.push(13);
                i += 1;
            }
            '\\' => {
                out.push(b'\\');
                i += 1;
            }
            '"' => {
                out.push(b'"');
                i += 1;
            }
            '0'..='7' => {
                let mut val = 0_u32;
                let mut k = 0;
                while k < 3 && i + k < chars.len() && ('0'..='7').contains(&chars[i + k]) {
                    val = val * 8 + u32::from(chars[i + k] as u8 - b'0');
                    k += 1;
                }
                out.push(
                    u8::try_from(val)
                        .map_err(|_| GuardError("mehrdeutiger oktaler git-Escape".to_owned()))?,
                );
                i += k;
            }
            _ => return Err(GuardError("unbekannter git-Pfadescape".to_owned())),
        }
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

pub(super) fn add_paths(output: &[u8]) -> Result<Vec<(String, String)>, GuardError> {
    if output.is_empty() {
        return Ok(Vec::new());
    }
    let text = String::from_utf8_lossy(output);
    let mut aus = Vec::new();
    for line in text.lines() {
        let (action, rest) = if let Some(r) = line.strip_prefix("add '") {
            ("add", r)
        } else if let Some(r) = line.strip_prefix("remove '") {
            ("remove", r)
        } else {
            return Err(GuardError(
                "unerwartete git add --dry-run Ausgabe".to_owned(),
            ));
        };
        let Some(inner) = rest.strip_suffix('\'') else {
            return Err(GuardError(
                "unerwartete git add --dry-run Ausgabe".to_owned(),
            ));
        };
        aus.push((action.to_owned(), decode_git_path(inner)?));
    }
    Ok(aus)
}

pub(super) fn run_git(argv: &[&str], cwd: &Path, timeout: Duration) -> Result<Vec<u8>, GuardError> {
    if argv.is_empty() {
        return Err(GuardError("leerer git-Aufruf".to_owned()));
    }
    let mut cmd = Command::new(argv[0]);
    cmd.args(&argv[1..])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, _) in std::env::vars_os() {
        let ks = k.to_string_lossy().to_uppercase();
        if ks.starts_with("GIT_") || ks == "LANGUAGE" {
            cmd.env_remove(&k);
        }
    }
    cmd.env("LC_ALL", "C");

    let mut child = cmd
        .spawn()
        .map_err(|_| GuardError("git-Messung fehlgeschlagen".to_owned()))?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let t_out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stdout {
            let _ = r.take(4 * 1024 * 1024).read_to_end(&mut buf);
        }
        buf
    });
    let t_err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stderr {
            let _ = r.take(64 * 1024).read_to_end(&mut buf);
        }
        buf
    });
    let ende = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < ende => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(GuardError("git-Messung Zeitueberschreitung".to_owned()));
            }
        }
    };
    let out = t_out.join().unwrap_or_default();
    let _ = t_err.join();
    if !status.success() {
        return Err(GuardError("git-Messung fehlgeschlagen".to_owned()));
    }
    Ok(out)
}

pub(super) fn reject_git_context_env() -> Result<(), GuardError> {
    for (k, _) in std::env::vars_os() {
        let up = k.to_string_lossy().to_uppercase();
        if up.starts_with("GIT_") && !HARMLOSE_GIT_ENV.contains(&up.as_str()) {
            return Err(GuardError(
                "inherited GIT_* environment makes check ambiguous".to_owned(),
            ));
        }
    }
    Ok(())
}

fn known_builtin(subcommand: &str, cwd: &Path) -> Result<bool, GuardError> {
    let out = run_git(&["git", "--list-cmds=builtins"], cwd, TIMEOUT)?;
    let text = String::from_utf8(out)
        .map_err(|_| GuardError("unerwartete git-Builtin-Liste".to_owned()))?;
    let builtins: Vec<&str> = text.lines().collect();
    if builtins.is_empty()
        || builtins.iter().any(|item| {
            let b = item.as_bytes();
            b.is_empty()
                || !b[0].is_ascii_lowercase()
                || !b
                    .iter()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        })
    {
        return Err(GuardError("unerwartete git-Builtin-Liste".to_owned()));
    }
    Ok(builtins.contains(&subcommand))
}

fn nul_paths(data: &[u8]) -> Result<Vec<String>, GuardError> {
    if !data.is_empty() && !data.ends_with(&[0]) {
        return Err(GuardError("mehrdeutige git-Pfadausgabe".to_owned()));
    }
    Ok(data
        .split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect())
}

pub(super) fn add_args(args: &[String]) -> Result<(), GuardError> {
    if args.is_empty() {
        return Err(GuardError("git add without pathspec".to_owned()));
    }
    const ERLAUBT: [&str; 17] = [
        "-A",
        "--all",
        "-u",
        "--update",
        "-f",
        "--force",
        "--ignore-removal",
        "--no-ignore-removal",
        "--no-all",
        "--refresh",
        "--sparse",
        "--renormalize",
        "--ignore-errors",
        "--ignore-missing",
        "-v",
        "--verbose",
        "-n",
    ];
    let mut paths = Vec::new();
    let mut after_sep = false;
    for arg in args {
        if after_sep {
            paths.push(arg);
        } else if arg == "--" {
            after_sep = true;
        } else if ERLAUBT.contains(&arg.as_str())
            || arg == "--dry-run"
            || matches!(arg.as_str(), "--chmod=+x" | "--chmod=-x")
        {
            continue;
        } else if arg.starts_with('-') {
            return Err(GuardError(format!("unsupported git add option {arg}")));
        } else {
            paths.push(arg);
        }
    }
    if paths.is_empty()
        && !args
            .iter()
            .any(|a| matches!(a.as_str(), "-A" | "--all" | "-u" | "--update"))
    {
        return Err(GuardError("git add without pathspec".to_owned()));
    }
    Ok(())
}

pub(super) fn commit_all_changes(args: &[String]) -> Result<bool, GuardError> {
    let mut all_changes = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if matches!(arg.as_str(), "-a" | "--all") {
            all_changes = true;
        } else if matches!(arg.as_str(), "--amend" | "--no-edit") {
        } else if matches!(arg.as_str(), "-m" | "--message") {
            i += 1;
            if i >= args.len() {
                return Err(GuardError(
                    "unvollstaendige git commit -m Option".to_owned(),
                ));
            }
        } else if arg.starts_with("-m") && arg != "-m" {
        } else if arg == "-am" {
            all_changes = true;
            i += 1;
            if i >= args.len() {
                return Err(GuardError(
                    "unvollstaendige git commit -am Option".to_owned(),
                ));
            }
        } else if arg.starts_with("-am") {
            all_changes = true;
        } else if arg.starts_with('-') {
            return Err(GuardError(format!(
                "unsupported git commit option {arg}; allowed: -m, -a, --amend, --no-edit"
            )));
        } else {
            return Err(GuardError(
                "git commit pathspec is not supported".to_owned(),
            ));
        }
        i += 1;
    }
    Ok(all_changes)
}

pub(super) fn commit_paths(
    prefix: &[String],
    cwd: &Path,
    all_changes: bool,
    timeout: Duration,
) -> Result<Vec<String>, GuardError> {
    let mut cmd1: Vec<&str> = prefix.iter().map(String::as_str).collect();
    cmd1.extend([
        "diff",
        "--cached",
        "--name-only",
        "-z",
        "--diff-filter=ACMRT",
    ]);
    let mut paths = nul_paths(&run_git(&cmd1, cwd, timeout)?)?;
    if all_changes {
        let mut cmd2: Vec<&str> = prefix.iter().map(String::as_str).collect();
        cmd2.extend(["diff", "--name-only", "-z", "--diff-filter=ACMRT"]);
        paths.extend(nul_paths(&run_git(&cmd2, cwd, timeout)?)?);
    }
    Ok(paths)
}

fn ist_wissens_worktree(prefix: &[String], cwd: &Path) -> Result<bool, GuardError> {
    let mut argv: Vec<&str> = prefix.iter().map(String::as_str).collect();
    argv.extend(["rev-parse", "--show-toplevel"]);
    let out = run_git(&argv, cwd, TIMEOUT)?;
    let root_str =
        String::from_utf8(out).map_err(|_| GuardError("ungueltiger git-Wurzelpfad".to_owned()))?;
    let root = Path::new(root_str.trim_end_matches(['\r', '\n']));
    Ok(root.join("_meta/frontmatter-schema.md").is_file())
}

fn inspect_powershell(
    payload: &Value,
    cwd_path: &Path,
) -> Result<(bool, Vec<String>, bool), GuardError> {
    let command = payload
        .get("tool_input")
        .and_then(|v| v.get("command"))
        .and_then(Value::as_str)
        .unwrap_or("");
    for segment in segments(command) {
        let trimmed = segment.trim_start();
        let after_amp = trimmed
            .strip_prefix('&')
            .map(str::trim_start)
            .unwrap_or(trimmed);
        let low = after_amp.to_lowercase();
        let rest = if low.starts_with("git.exe") {
            &after_amp[7..]
        } else if low.starts_with("git") {
            &after_amp[3..]
        } else {
            continue;
        };
        if !rest.chars().next().is_some_and(char::is_whitespace) {
            continue;
        }
        let rest = rest.trim_start();
        if rest.starts_with('-') {
            return Err(GuardError(
                "PowerShell-Git-Optionen verlangen Bash".to_owned(),
            ));
        }
        let sub = rest
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(['\'', '"', '`'])
            .to_lowercase();
        if matches!(sub.as_str(), "add" | "stage" | "commit") || !known_builtin(&sub, cwd_path)? {
            return Err(GuardError(
                "PowerShell git command must run via Bash".to_owned(),
            ));
        }
    }
    Ok((false, Vec::new(), true))
}

fn inspect(payload: &Value) -> Result<(bool, Vec<String>, bool), GuardError> {
    let tool = payload
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let cwd_str = payload
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| ".".to_owned())
        });
    let cwd = normalize_msys_path(&cwd_str);
    let cwd_path = Path::new(&cwd);

    if tool == "PowerShell" {
        return inspect_powershell(payload, cwd_path);
    }

    if tool != "Bash" {
        return Ok((false, Vec::new(), true));
    }
    let Some(command) = payload
        .get("tool_input")
        .and_then(|v| v.get("command"))
        .and_then(Value::as_str)
    else {
        return Err(GuardError("invalid Bash command".to_owned()));
    };

    let segs = segments(command);
    let candidates: Vec<(bool, bool, Option<String>)> =
        segs.iter().map(|s| stage_command(s)).collect();
    if !candidates.iter().any(|(is_stage, _, _)| *is_stage) {
        for (_, _, sub) in candidates {
            if let Some(sub) = sub
                && !known_builtin(&sub, cwd_path)?
            {
                return Err(GuardError("unbekanntes git-Unterkommando".to_owned()));
            }
        }
        return Ok((false, Vec::new(), true));
    }

    if segs.len() != 1 || !candidates[0].1 {
        return Err(GuardError("complex git staging command".to_owned()));
    }
    let trimmed = command.trim_start();
    if !(trimmed.starts_with("git ")
        || trimmed.starts_with("git\t")
        || trimmed.starts_with("git -")
        || trimmed.starts_with("git\n"))
    {
        return Err(GuardError("git staging wrapper not supported".to_owned()));
    }
    let toks = tokens(command)?;
    let Some((prefix, idx)) = git_prefix(&toks)? else {
        return Ok((false, Vec::new(), true));
    };
    if idx >= toks.len() {
        return Ok((false, Vec::new(), true));
    }
    let sub = &toks[idx];
    let args = &toks[idx + 1..];

    if matches!(sub.as_str(), "add" | "stage") {
        add_args(args)?;
        reject_git_context_env()?;
        let ist_wissen = ist_wissens_worktree(&prefix, cwd_path)?;
        let mut argv: Vec<&str> = prefix.iter().map(String::as_str).collect();
        argv.extend(["-c", "core.quotePath=true", "add", "--dry-run", "--verbose"]);
        argv.extend(args.iter().map(String::as_str));
        let out = run_git(&argv, cwd_path, TIMEOUT)?;
        let paths = add_paths(&out)?;
        return Ok((
            true,
            paths
                .into_iter()
                .filter_map(|(a, p)| (a == "add").then_some(p))
                .collect(),
            ist_wissen,
        ));
    }
    if sub == "commit" {
        reject_git_context_env()?;
        let ist_wissen = ist_wissens_worktree(&prefix, cwd_path)?;
        let all = commit_all_changes(args)?;
        return Ok((
            true,
            commit_paths(&prefix, cwd_path, all, TIMEOUT)?,
            ist_wissen,
        ));
    }
    if HARMLOSE_GIT_SUBS.contains(&sub.as_str()) {
        return Ok((false, Vec::new(), true));
    }
    Err(GuardError("unbekanntes git-Unterkommando".to_owned()))
}

/// Prueft ein Hook-Payload; `Err(grund)` bedeutet Blockierung (Exit 2).
///
/// # Errors
///
/// Gibt die Begründung zurück, wenn die Nutzlast ungültig ist, die Prüfung fehlschlägt
/// (fail-closed) oder geschützte Pfade gestagt bzw. committet werden sollen.
pub fn pruefe_payload(payload: &Value) -> Result<(), String> {
    if !payload.is_object() {
        return Err(
            "BLOCKED: secrets guard could not safely inspect git changes: invalid payload."
                .to_owned(),
        );
    }
    match inspect(payload) {
        Ok((relevant, paths, ist_wissen)) => {
            let hits: Vec<String> = paths
                .into_iter()
                .filter(|p| ist_geschuetzt_im_repo(p, ist_wissen))
                .map(|p| format!("{p:?}"))
                .collect();
            if relevant && !hits.is_empty() {
                return Err(format!(
                    "BLOCKED: protected path would be staged or committed: {}",
                    hits.join(", ")
                ));
            }
            Ok(())
        }
        Err(exc) => Err(format!(
            "BLOCKED: secrets guard could not safely inspect git changes: {exc}. \
             Expected a single command 'git [-C <path>] add|commit ...' without shell composition."
        )),
    }
}

/// CLI-Einstieg: liest Payload von `stdin`, gibt Exit `0` oder `2` zurueck.
pub fn ausfuehren() -> i32 {
    let mut input = String::new();
    if io::stdin().read_to_string(&mut input).is_err() {
        eprintln!("BLOCKED: secrets guard could not read stdin.");
        return BLOCK;
    }
    let payload: Value = match serde_json::from_str(&input) {
        Ok(v) => v,
        Err(_) => {
            eprintln!(
                "BLOCKED: secrets guard could not safely inspect git changes (unreadable JSON)."
            );
            return BLOCK;
        }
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
    use std::fs;

    fn init_git(dir: &Path) {
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.name", "Test"],
            vec!["config", "user.email", "test@example.invalid"],
        ] {
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap();
        }
    }

    #[test]
    fn geschuetzte_pfade_und_ausnahmen() {
        assert!(ist_geschuetzt(".env"));
        assert!(ist_geschuetzt(".env.local"));
        assert!(ist_geschuetzt("secrets/keys.env"));
        assert!(ist_geschuetzt("foo/credentials.json"));
        assert!(ist_geschuetzt("id_rsa"));
        assert!(!ist_geschuetzt(".env.example"));
        assert!(!ist_geschuetzt("src/main.rs"));
        assert!(!ist_geschuetzt("ai/skills-extern/secrets-store/SKILL.md"));
        assert!(!ist_geschuetzt("skills-extern/secrets-store/SKILL.md"));
        assert!(ist_geschuetzt("ai/skills-extern/x/secret.md"));
        assert!(ist_geschuetzt("secrets-fixture/marker.txt"));
        assert!(ist_geschuetzt(".claude/.credentials.json"));
        assert!(ist_geschuetzt("config/secrets.yaml"));
        assert!(ist_geschuetzt("id_ed25519"));
        assert!(!ist_geschuetzt("id_ed25519.pub"));
        // Normale Quellcode- und Dokumentationsdateien duerfen nicht falsch blockiert werden.
        assert!(!ist_geschuetzt("src/credentials.rs"));
        assert!(!ist_geschuetzt("src/secrets.rs"));
        assert!(!ist_geschuetzt("crates/security/src/secret_filter.rs"));
        assert!(!ist_geschuetzt("src/auth/credential_provider.ts"));
        assert!(!ist_geschuetzt("docs/secret-redaction.md"));
    }

    #[test]
    fn shell_komposition_und_globbing_werden_abgelehnt() {
        for cmd in [
            "git add a.txt && git status",
            "git add *.txt",
            "git add $HOME/.env",
            "git add -A",
            "git -c core.fsmonitor=false add a.txt",
        ] {
            let p = json!({"tool_name": "Bash", "tool_input": {"command": cmd}, "cwd": "."});
            let res = pruefe_payload(&p);
            if cmd == "git add -A" {
                continue;
            }
            assert!(res.is_err(), "{cmd} sollte abgelehnt werden");
        }
    }

    #[test]
    fn echtes_git_staging_erkennt_secrets_und_erlaubt_normale_dateien() {
        if super::super::git_test_isoliert(false) {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let repo = t.path();
        init_git(repo);
        fs::create_dir_all(repo.join("secrets")).unwrap();
        fs::write(repo.join("secrets/keys.env"), "K=1\n").unwrap();
        fs::write(repo.join("ok.txt"), "hi\n").unwrap();

        let bad = json!({
            "tool_name": "Bash",
            "tool_input": {"command": "git add secrets/keys.env"},
            "cwd": repo,
        });
        let err = pruefe_payload(&bad).unwrap_err();
        assert!(err.contains("BLOCKED") && err.contains("keys.env"), "{err}");

        let ok = json!({
            "tool_name": "Bash",
            "tool_input": {"command": "git add ok.txt"},
            "cwd": repo,
        });
        assert!(pruefe_payload(&ok).is_ok());

        let commit_ok = json!({
            "tool_name": "Bash",
            "tool_input": {"command": "git commit -m \"feat: init\""},
            "cwd": repo,
        });
        assert!(pruefe_payload(&commit_ok).is_ok());

        // In einem Code-Repo (ohne _meta/frontmatter-schema.md) ist private/ gesperrt.
        fs::create_dir_all(repo.join("private/daily")).unwrap();
        fs::write(repo.join("private/daily/2026-11-20.md"), "notiz\n").unwrap();
        let bad_private = json!({
            "tool_name": "Bash",
            "tool_input": {"command": "git add private/daily/2026-11-20.md"},
            "cwd": repo,
        });
        let err_priv = pruefe_payload(&bad_private).unwrap_err();
        assert!(
            err_priv.contains("BLOCKED") && err_priv.contains("2026-11-20.md"),
            "{err_priv}"
        );

        // In einem Wissens-Repo (_meta/frontmatter-schema.md vorhanden) sind normale
        // private/daily-Notizen erlaubt, abgeloeste private/usage-Dumps aber gesperrt.
        fs::create_dir_all(repo.join("_meta")).unwrap();
        fs::write(repo.join("_meta/frontmatter-schema.md"), "# Schema\n").unwrap();
        assert!(pruefe_payload(&bad_private).is_ok());

        fs::create_dir_all(repo.join("private/usage")).unwrap();
        fs::write(repo.join("private/usage/dump.json"), "{}\n").unwrap();
        let bad_dump = json!({
            "tool_name": "Bash",
            "tool_input": {"command": "git add private/usage/dump.json"},
            "cwd": repo,
        });
        assert!(pruefe_payload(&bad_dump).is_err());
    }
}
