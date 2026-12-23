//! `kalnor env inventory`: erfasst den Zustand dieser Maschine ohne Geheimnisse
//! und speichert ihn atomar unter `KALNOR_DATA/inventory/<profil>-<host>.json`.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(not(windows))]
use std::fs;
#[cfg(not(windows))]
use std::io::{BufRead, BufReader, Write};
#[cfg(not(windows))]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

#[cfg(windows)]
use super::profil_lesen;
use crate::fehler::Fehler;
#[cfg(not(windows))]
use crate::hook::profil_lesen;
use crate::konfig::daten_verzeichnis;

use super::{
    atomar_schreiben_modus, expand_home, finde_env_dir, home_dir, lese_json_objekt,
    run_mit_timeout, which_programm,
};

const PLATTFORM: &str = if cfg!(windows) { "windows" } else { "linux" };

#[cfg(windows)]
#[path = "inventory_windows.rs"]
mod windows;
#[cfg(windows)]
use windows::{
    TOOLS, codex_plan, hostname, mcp_server, os_pretty_name, repos_unter_basis, skills_inventar,
};

/// Liest Host-Anteil einer URL (`scheme://host[:port]/...`) ohne Credentials-Leak.
#[must_use]
pub(crate) fn url_host(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return String::new();
    };
    if scheme.is_empty() {
        return String::new();
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return String::new();
    }
    let host_port = authority.rsplit('@').next().unwrap_or("");
    if let Some(stripped) = host_port.strip_prefix('[') {
        stripped
            .split(']')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
    } else {
        host_port
            .split(':')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
    }
}

fn registry_text(pfad: &Path) -> Option<String> {
    #[cfg(not(windows))]
    return fs::read_to_string(pfad).ok();
    #[cfg(windows)]
    super::registry_lesen(pfad).ok().flatten()
}

#[cfg(not(windows))]
const TOOLS: [(&str, &[&str]); 11] = [
    ("kalnor", &["--version"]),
    ("claude", &["--version"]),
    ("codex", &["--version"]),
    ("kimi", &["--version"]),
    ("node", &["--version"]),
    ("python3", &["--version"]),
    ("gh", &["--version"]),
    ("docker", &["--version"]),
    ("rg", &["--version"]),
    ("fish", &["--version"]),
    ("uv", &["--version"]),
];

#[cfg(not(windows))]
fn kimi_binary(home: &Path) -> Option<PathBuf> {
    if let Some(p) = which_programm("kimi") {
        return Some(p);
    }
    let fb = home.join(".kimi-code/bin/kimi");
    super::ist_ausfuehrbar(&fb).then_some(fb)
}

fn erste_versionsnummer(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            let mut end = i;
            let mut dots = 0;
            while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
                if bytes[end] == b'.' {
                    dots += 1;
                }
                end += 1;
            }
            let cand = line[start..end].trim_end_matches('.');
            if dots >= 1 && cand.contains('.') {
                return Some(cand.to_owned());
            }
            i = end;
        } else {
            i += 1;
        }
    }
    None
}

fn tool_version(name: &str, args: &[&str], _home: &Path) -> Option<String> {
    #[cfg(windows)]
    if name == "kalnor" {
        return Some(env!("CARGO_PKG_VERSION").to_owned());
    }
    #[cfg(not(windows))]
    let prog = if name == "kimi" {
        kimi_binary(_home)?
    } else {
        which_programm(name)?
    };
    #[cfg(windows)]
    let prog = which_programm(name)?;
    let (code, out, err) = run_mit_timeout(&prog, args, Duration::from_secs(20), &[]).ok()?;
    if code != 0 {
        return Some("vorhanden".to_owned());
    }
    let erste_zeile = out
        .lines()
        .chain(err.lines())
        .map(str::trim)
        .find(|z| !z.is_empty())
        .unwrap_or("");
    Some(erste_versionsnummer(erste_zeile).unwrap_or_else(|| "vorhanden".to_owned()))
}

/// Ermittelt den Hostnamen ohne `unsafe`.
#[must_use]
#[cfg(not(windows))]
pub(crate) fn hostname() -> String {
    if let Ok(t) = fs::read_to_string("/proc/sys/kernel/hostname") {
        let s = t.trim();
        if !s.is_empty() {
            return s.to_owned();
        }
    }
    if let Some(prog) = which_programm("hostname")
        && let Ok((0, out, _)) = run_mit_timeout(&prog, &[], Duration::from_secs(5), &[])
    {
        let s = out.trim();
        if !s.is_empty() {
            return s.to_owned();
        }
    }
    std::env::var("HOSTNAME").unwrap_or_else(|_| "unknown".to_owned())
}

#[cfg(not(windows))]
fn os_pretty_name() -> String {
    if let Ok(text) = fs::read_to_string("/etc/os-release") {
        for z in text.lines() {
            if let Some(rest) = z.strip_prefix("PRETTY_NAME=") {
                return rest.trim_matches('"').to_owned();
            }
        }
    }
    std::env::consts::OS.to_owned()
}

#[cfg(not(windows))]
fn codex_plan() -> Option<String> {
    let prog = which_programm("codex")?;
    let mut child = Command::new(prog)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let _ = writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"clientInfo\":{{\"name\":\"kalnor-inventory\",\"version\":\"0.1\"}}}}}}"
    );
    let _ = writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"account/read\",\"params\":{{}}}}"
    );
    let _ = stdin.flush();
    drop(stdin);

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if let Ok(val) = serde_json::from_str::<Value>(&line)
                && val.get("id").and_then(Value::as_u64) == Some(2)
            {
                let _ = tx.send(val);
                break;
            }
        }
    });
    let res = rx.recv_timeout(Duration::from_secs(10)).ok();
    let _ = child.kill();
    let _ = child.wait();
    res?.get("result")
        .and_then(|r| r.get("account"))
        .and_then(|a| a.get("planType"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn abos() -> Value {
    let mut m = Map::new();
    if let Some(claude) = which_programm("claude")
        && let Ok((0, out, _)) =
            run_mit_timeout(&claude, &["auth", "status"], Duration::from_secs(20), &[])
        && let Ok(val) = serde_json::from_str::<Value>(&out)
        && val.get("loggedIn").and_then(Value::as_bool) == Some(true)
    {
        let sub = val
            .get("subscriptionType")
            .and_then(Value::as_str)
            .unwrap_or("?");
        m.insert("claude".to_owned(), json!(sub));
    }
    if which_programm("codex").is_some() {
        m.insert(
            "codex".to_owned(),
            json!(codex_plan().unwrap_or_else(|| "?".to_owned())),
        );
    }
    Value::Object(m)
}

fn mcp_metadata_id(name: &str, profile: &[String], agents: &[String], transport: &str) -> String {
    let payload = format!(
        "{{\"agents\":{},\"name\":{},\"profile\":{},\"transport\":{}}}",
        serde_json::to_string(agents).unwrap_or_default(),
        serde_json::to_string(name).unwrap_or_default(),
        serde_json::to_string(profile).unwrap_or_default(),
        serde_json::to_string(transport).unwrap_or_default(),
    );
    let digest = Sha256::digest(payload.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

fn safe_mcp_identities(
    env_path: &Path,
    profil: &str,
) -> BTreeMap<(String, String, String), Vec<String>> {
    let mut result: BTreeMap<(String, String, String), Vec<String>> = BTreeMap::new();
    let Some(txt) = registry_text(env_path) else {
        return result;
    };
    let Ok(val) = serde_json::from_str::<Value>(&txt) else {
        return result;
    };
    let Some(rows) = val.get("mcp").and_then(Value::as_array) else {
        return result;
    };
    for row in rows {
        #[cfg(windows)]
        if super::sync::plattform_gilt(row) != Ok(true) {
            continue;
        }
        let Some(name) = row.get("name").and_then(Value::as_str) else {
            continue;
        };
        let mut profs: BTreeSet<String> = row
            .get("profile")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if !profs.contains(profil) {
            continue;
        }
        let prof_vec: Vec<String> = std::mem::take(&mut profs).into_iter().collect();
        let agents_set: BTreeSet<String> = row
            .get("agents")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let agents_vec: Vec<String> = agents_set.into_iter().collect();
        let transport = row.get("transport").and_then(Value::as_str).unwrap_or("");
        if transport != "stdio" && transport != "http" && transport != "sse" {
            continue;
        }
        let id = mcp_metadata_id(name, &prof_vec, &agents_vec, transport);
        for agent in agents_vec {
            // Die Registry beschreibt den HTTP-Upstream. Bei Clients steht
            // fuer geschuetzte Webhooks ausschliesslich der stdio-Vermittler.
            let transport = if name == super::webhook::NAME
                && row["url"] == super::webhook::PLATZHALTER
                && agent != "native"
            {
                "stdio"
            } else {
                transport
            };
            result
                .entry((agent, name.to_owned(), transport.to_owned()))
                .or_default()
                .push(id.clone());
        }
    }
    result
}

#[cfg(not(windows))]
fn mcp_server(env_dir: &Path, profil: &str, home: &Path) -> Value {
    let mut result: BTreeMap<&str, Vec<Value>> = BTreeMap::from([
        ("claude", Vec::new()),
        ("codex", Vec::new()),
        ("kimi", Vec::new()),
        ("agy", Vec::new()),
    ]);

    if let Ok((data, true)) = lese_json_objekt(&home.join(".claude.json"), true)
        && let Some(servers) = data.get("mcpServers").and_then(Value::as_object)
    {
        let mut bekannt = BTreeSet::new();
        for (name, entry) in servers {
            let url = entry.get("url").and_then(Value::as_str).unwrap_or("");
            let tr = entry.get("type").and_then(Value::as_str).unwrap_or("stdio");
            bekannt.insert(name.clone());
            result.entry("claude").or_default().push(json!({
                "name": name,
                "host": url_host(url),
                "transport": tr,
                "scope": "user",
            }));
        }
        if let Some(claude) = which_programm("claude")
            && let Ok((0, out, _)) =
                run_mit_timeout(&claude, &["mcp", "list"], Duration::from_secs(30), &[])
        {
            for line in out.lines() {
                if let Some((vor, nach)) = line.trim().split_once(": ") {
                    let name = vor.trim();
                    let rest = nach.trim();
                    if !name.is_empty()
                        && !bekannt.contains(name)
                        && (rest.starts_with("http://") || rest.starts_with("https://"))
                    {
                        let raw_url = rest.split_whitespace().next().unwrap_or("");
                        bekannt.insert(name.to_owned());
                        result.entry("claude").or_default().push(json!({
                            "name": name,
                            "host": url_host(raw_url),
                            "transport": "http",
                            "scope": "connector",
                        }));
                    }
                }
            }
        }
    }

    if let Ok(text) = fs::read_to_string(home.join(".codex/config.toml")) {
        let mut gesehen = BTreeSet::new();
        for zeile in text.lines() {
            let z = zeile.trim();
            if let Some(rest) = z
                .strip_prefix("[mcp_servers.")
                .and_then(|s| s.strip_suffix(']'))
            {
                let raw = rest.split('.').next().unwrap_or("").trim_matches('"');
                if !raw.is_empty() && gesehen.insert(raw.to_owned()) {
                    result.entry("codex").or_default().push(json!({
                        "name": raw,
                        "host": "",
                        "transport": "stdio",
                        "scope": "config",
                    }));
                }
            }
        }
    }

    for (agent, pfad) in [
        ("kimi", home.join(".kimi-code/mcp.json")),
        ("agy", home.join(".gemini/config/mcp_config.json")),
    ] {
        if let Ok((data, true)) = lese_json_objekt(&pfad, true)
            && let Some(servers) = data.get("mcpServers").and_then(Value::as_object)
        {
            for (name, entry) in servers {
                let url = entry.get("url").and_then(Value::as_str).unwrap_or("");
                result.entry(agent).or_default().push(json!({
                    "name": name,
                    "host": url_host(url),
                    "transport": if url.is_empty() { "stdio" } else { "http" },
                    "scope": "user",
                }));
            }
        }
    }

    mcp_identitaeten(env_dir, profil, &mut result);
    json!(result)
}

fn mcp_identitaeten(env_dir: &Path, profil: &str, result: &mut BTreeMap<&str, Vec<Value>>) {
    let ident = safe_mcp_identities(&env_dir.join("environment.json"), profil);
    for (agent, eintraege) in result {
        eintraege.sort_by_key(|v| {
            v.get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase()
        });
        for e in eintraege.iter_mut() {
            if let Some(m) = e.as_object_mut() {
                let name = m
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let tr = m
                    .get("transport")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if let Some(ids) = ident.get(&((*agent).to_owned(), name, tr))
                    && ids.len() == 1
                {
                    m.insert("metadata_id".to_owned(), json!(ids[0]));
                    m.insert("identity_kind".to_owned(), json!("safe_metadata_only"));
                }
            }
        }
    }
}

#[cfg(not(windows))]
fn skills_inventar(env_dir: &Path, home: &Path) -> Value {
    let orte = [
        ("vault", env_dir.join("skills")),
        ("claude", home.join(".claude/skills")),
        ("codex", home.join(".codex/skills")),
        ("kimi", home.join(".kimi-code/skills")),
        ("agy", home.join(".gemini/config/skills")),
    ];
    let mut out = Map::new();
    for (key, dir) in orte {
        let mut namen = Vec::new();
        if let Ok(entries) = fs::read_dir(&dir) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || name.to_ascii_lowercase().starts_with("readme") {
                    continue;
                }
                if e.path().is_dir() || name.ends_with(".md") {
                    namen.push(name.strip_suffix(".md").unwrap_or(&name).to_owned());
                }
            }
            namen.sort();
        }
        out.insert(key.to_owned(), json!(namen));
    }
    Value::Object(out)
}

fn harness_status(home: &Path) -> Value {
    let conf = home.join(".claude/settings.json");
    #[cfg(not(windows))]
    if !conf.is_file() {
        return json!({"settings": false});
    }
    match lese_json_objekt(&conf, false) {
        Ok((_, false)) => json!({"settings": false}),
        Err(_) => json!({"settings": "unlesbar"}),
        Ok((data, true)) => harness_werte(&data),
    }
}

fn harness_werte(data: &Map<String, Value>) -> Value {
    let mut flush_hooks = BTreeSet::new();
    if let Some(hooks) = data.get("hooks").and_then(Value::as_object) {
        for (event, entries) in hooks {
            if let Some(arr) = entries.as_array() {
                for entry in arr {
                    if let Some(inner) = entry.get("hooks").and_then(Value::as_array) {
                        for h in inner {
                            let s = h.to_string();
                            if s.contains("flush.py")
                                || (s.contains("kalnor") && s.contains("flush"))
                            {
                                flush_hooks.insert(event.clone());
                            }
                        }
                    }
                }
            }
        }
    }
    let sl = data
        .get("statusLine")
        .and_then(|s| s.get("command"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let sl_kind = if sl.contains("kalnor") {
        json!("kalnor")
    } else if !sl.is_empty() {
        json!("eigene")
    } else {
        Value::Null
    };
    let overrides: Vec<String> = data
        .get("skillOverrides")
        .and_then(Value::as_object)
        .map(|m| {
            m.keys()
                .filter(|name| inventar_name_gilt(name))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let denied: Vec<String> = data
        .get("deniedMcpServers")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|d| d.get("serverName").and_then(Value::as_str))
                .filter(|name| inventar_name_gilt(name))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    json!({
        "settings": true,
        "flush_hooks": flush_hooks.into_iter().collect::<Vec<_>>(),
        "statusline": sl_kind,
        "skill_overrides": overrides,
        "denied_mcp": denied,
        "effort": inventar_effort(data),
    })
}

#[cfg(windows)]
use windows::sicherer_name as inventar_name_gilt;

#[cfg(not(windows))]
fn inventar_name_gilt(_: &str) -> bool {
    true
}

fn inventar_effort(data: &Map<String, Value>) -> Value {
    let effort = data.get("effortLevel");
    #[cfg(windows)]
    let effort = effort.filter(|v| {
        matches!(
            v.as_str(),
            Some("low" | "medium" | "high" | "xhigh" | "max")
        )
    });
    effort.cloned().unwrap_or(Value::Null)
}

/// Normalisiert sichere Remotes (`git.example.invalid` / `github.com*` / `gitlab.com` / `codeberg.org`) ohne Zugangsdaten.
#[must_use]
pub(crate) fn safe_host_owner_repo(remote: &str) -> Option<(String, String)> {
    const SAFE_HOSTS: [&str; 6] = [
        "github.com",
        "github.com-personal",
        "github.com-work",
        "gitlab.com",
        "codeberg.org",
        "git.example.invalid",
    ];
    if remote.is_empty() || remote.contains('\0') {
        return None;
    }
    let (host, path) = if remote.contains("://") {
        let (scheme, rest) = remote.split_once("://")?;
        let scheme_lc = scheme.to_ascii_lowercase();
        if scheme_lc != "https" && scheme_lc != "ssh" {
            return None;
        }
        if rest.contains(['?', '#']) {
            return None;
        }
        let (auth, raw_path) = rest.split_once('/')?;
        let (user, hp) = match auth.split_once('@') {
            Some((u, hp)) => {
                if u.contains(':') || scheme_lc != "ssh" || u != "git" {
                    return None;
                }
                (Some(u), hp)
            }
            None => (None, auth),
        };
        let _ = user;
        let (h, p) = match hp.split_once(':') {
            Some((h, p)) => (h.to_ascii_lowercase(), Some(p)),
            None => (hp.to_ascii_lowercase(), None),
        };
        if p.is_some() && scheme_lc != "ssh" {
            return None;
        }
        (h, raw_path.to_owned())
    } else {
        let (auth, raw_path) = remote.split_once(':')?;
        if raw_path.contains(['?', '#']) {
            return None;
        }
        let h = match auth.split_once('@') {
            Some((u, h)) => {
                if u != "git" || u.contains('/') {
                    return None;
                }
                h
            }
            None => auth,
        };
        if h.contains('/') {
            return None;
        }
        (h.to_ascii_lowercase(), raw_path.to_owned())
    };
    if !SAFE_HOSTS.contains(&host.as_str()) {
        return None;
    }
    let canonical_host = if host.starts_with("github.com") {
        "github.com".to_owned()
    } else {
        host
    };
    if path.ends_with('/') {
        return None;
    }
    let mut parts = path.split('/');
    let owner = parts.next()?;
    let repo_raw = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let repo = repo_raw.strip_suffix(".git").unwrap_or(repo_raw);
    for seg in [owner, repo] {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        {
            return None;
        }
    }
    Some((canonical_host, format!("{owner}/{repo}")))
}

#[cfg(not(windows))]
fn repos_unter_basis(basis: &Path) -> Vec<Value> {
    let mut out = Vec::new();
    if !basis.is_dir() {
        return out;
    }
    let git = which_programm("git");
    fn gehe(
        ordner: &Path,
        praefix: Vec<String>,
        ebene: usize,
        git: Option<&Path>,
        out: &mut Vec<Value>,
    ) {
        let Ok(entries) = fs::read_dir(ordner) else {
            return;
        };
        let mut kinder: Vec<_> = entries.flatten().collect();
        kinder.sort_by_key(|e| e.file_name());
        for entry in kinder {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            let mut pfad = praefix.clone();
            pfad.push(name);
            if p.join(".git").exists() {
                let erkannt = git.and_then(|g| {
                    run_mit_timeout(
                        g,
                        &["-C", &p.to_string_lossy(), "remote", "get-url", "origin"],
                        Duration::from_secs(5),
                        &[],
                    )
                    .ok()
                    .filter(|(c, _, _)| *c == 0)
                    .and_then(|(_, o, _)| safe_host_owner_repo(o.trim()))
                });
                out.push(json!({
                    "lokaler_pfad": pfad.join("/"),
                    "remote": erkannt.as_ref().map(|(_, r)| r),
                    "host": erkannt.as_ref().map(|(h, _)| h),
                }));
            } else if ebene < 3 {
                gehe(&p, pfad, ebene + 1, git, out);
            }
        }
    }
    gehe(basis, Vec::new(), 1, git.as_deref(), &mut out);
    out
}

pub(crate) fn repo_basis_pfad(env_dir: &Path, profil: &str, home: &Path) -> Option<PathBuf> {
    let txt = registry_text(&env_dir.join("environment.json"))?;
    let val: Value = serde_json::from_str(&txt).ok()?;
    let eintrag = val.get("repo_basis")?.get(profil)?;
    let raw = eintrag
        .as_str()
        .or_else(|| eintrag.get(PLATTFORM).and_then(Value::as_str))?;
    if raw.is_empty() {
        return None;
    }
    Some(PathBuf::from(expand_home(raw, home)))
}

/// Sanitierter Dateiname `<profil>-<host>` fuer `inventory/<name>.json`.
#[must_use]
pub fn inventar_dateiname(profil: &str, host: &str) -> String {
    let raw = format!(
        "{}-{host}",
        if profil.is_empty() {
            "unbekannt"
        } else {
            profil
        }
    )
    .to_ascii_lowercase();
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Sammelt das vollstaendige Maschineninventar (frei von Secrets).
pub fn sammeln(env_dir: &Path, home: &Path) -> Value {
    let profil = profil_lesen().unwrap_or_default();
    let host = hostname();
    let erfasst = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned());
    let tools: Map<String, Value> = TOOLS
        .iter()
        .map(|(n, args)| ((*n).to_owned(), json!(tool_version(n, args, home))))
        .collect();
    let basis = repo_basis_pfad(env_dir, &profil, home);
    let repos = basis.map(|b| repos_unter_basis(&b)).unwrap_or_default();
    let mcp = mcp_server(env_dir, &profil, home);
    let skills = skills_inventar(env_dir, home);
    let inventar = json!({
        "maschine": {
            "host": host,
            "profil": profil,
            "os": os_pretty_name(),
            "plattform": PLATTFORM,
            "erfasst": erfasst,
        },
        "tools": tools,
        "abos": abos(),
        "mcp": mcp,
        "skills": skills,
        "harness": harness_status(home),
        "repos": repos,
    });
    #[cfg(windows)]
    {
        let mut inventar = inventar;
        inventar["wsl"] = windows::wsl_inventar();
        inventar
    }
    #[cfg(not(windows))]
    inventar
}

/// CLI-Einstieg fuer `kalnor env inventory`.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn Home-, Umgebungs- oder Datenverzeichnis fehlen, die
/// JSON-Serialisierung fehlschlaegt oder die Inventardatei nicht geschrieben werden kann.
pub fn ausfuehren(print_only: bool, env_dir_override: Option<&Path>) -> Result<i32, Fehler> {
    let home = home_dir()?;
    let env_dir = finde_env_dir(env_dir_override)?;
    let daten = sammeln(&env_dir, &home);
    if print_only {
        let out = serde_json::to_string_pretty(&daten)
            .map_err(|e| Fehler::Bedienung(format!("JSON-Ausgabe: {e}")))?;
        println!("{out}");
        return Ok(0);
    }

    let daten_dir = daten_verzeichnis()?.join("inventory");
    #[cfg(not(windows))]
    {
        fs::create_dir_all(&daten_dir)?;
        let _ = fs::set_permissions(&daten_dir, fs::Permissions::from_mode(0o700));
    }
    #[cfg(windows)]
    {
        super::privates_verzeichnis_anlegen(&daten_dir)?;
    }
    let profil = daten["maschine"]["profil"].as_str().unwrap_or("");
    let host = daten["maschine"]["host"].as_str().unwrap_or("unknown");
    let ziel = daten_dir.join(format!("{}.json", inventar_dateiname(profil, host)));

    let mut text = serde_json::to_string_pretty(&daten)
        .map_err(|e| Fehler::Bedienung(format!("JSON-Serialisierung: {e}")))?;
    text.push('\n');
    #[cfg(not(windows))]
    atomar_schreiben_modus(&ziel, text.as_bytes(), 0o600)?;
    #[cfg(windows)]
    {
        let _sperre = super::sync_sperre()?;
        let erwartet = super::lies_optionale_datei(&ziel)?;
        atomar_schreiben_modus(&ziel, erwartet.as_deref(), text.as_bytes())?;
    }

    let mcp_anzahl: usize = daten["mcp"]
        .as_object()
        .map(|m| m.values().filter_map(|v| v.as_array().map(Vec::len)).sum())
        .unwrap_or(0);
    let skill_anzahl: usize = daten["skills"]
        .as_object()
        .map(|m| m.values().filter_map(|v| v.as_array().map(Vec::len)).sum())
        .unwrap_or(0);
    let repo_anzahl = daten["repos"].as_array().map_or(0, Vec::len);
    println!(
        "Inventar: inventory/{} ({mcp_anzahl} MCP-Server, {skill_anzahl} Skill-Eintraege, {repo_anzahl} Repos)",
        ziel.file_name().and_then(|n| n.to_str()).unwrap_or("?")
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_host_owner_repo_lehnt_credentials_ab() {
        assert_eq!(
            safe_host_owner_repo("ssh://git@git.example.invalid:2222/example-user/kalnor.git"),
            Some((
                "git.example.invalid".to_owned(),
                "example-user/kalnor".to_owned()
            ))
        );
        assert_eq!(
            safe_host_owner_repo("git@github.com-work:work-org/foo.git"),
            Some(("github.com".to_owned(), "work-org/foo".to_owned()))
        );
        assert_eq!(
            safe_host_owner_repo("https://tok:pw@github.com/a/b.git"),
            None
        );
        assert_eq!(
            safe_host_owner_repo("https://unbekannt.invalid/a/b.git"),
            None
        );
    }

    #[test]
    fn inventar_dateiname_sanitiert() {
        assert_eq!(
            inventar_dateiname("desktop", "Desktop Linux!"),
            "desktop-desktop-linux-"
        );
    }
}
