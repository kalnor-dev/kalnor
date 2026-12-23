//! `kalnor env sync`: stellt die MCP-Server aus `environment.json` idempotent
//! (add-only) fuer `claude`, `codex`, `kimi` und `agy` bereit.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(not(windows))]
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value};

use super::webhook;
use crate::fehler::Fehler;
#[cfg(not(windows))]
use crate::hook::profil_lesen;

use super::{
    atomar_schreiben_modus, expand_home, finde_env_dir, home_dir, lese_json_objekt, mit_tilde,
    run_mit_timeout, which_programm,
};

#[cfg(windows)]
use super::{cli_bestand, lies_optionale_datei, profil_lesen, registry_lesen, sync_sperre};

const AGENTEN: [&str; 4] = ["claude", "codex", "kimi", "agy"];
const DATEI_AGENTEN: [&str; 2] = ["kimi", "agy"];

/// Der native Katalog verbindet HTTP selbst. Externe Clients bekommen nur
/// den lokalen stdio-Befehl. Unbekannte Geheimnisvorlagen werden abgelehnt.
fn client_transport(mut server: Value, home: &Path) -> Result<Value, &'static str> {
    let url = server.get("url").and_then(Value::as_str).unwrap_or("");
    if server["name"] == webhook::NAME {
        if server["transport"] != "http" || url != webhook::PLATZHALTER {
            return Err("Home Assistant braucht den freigegebenen URL-Platzhalter");
        }
        server["transport"] = Value::String("stdio".into());
        server["command"] = serde_json::json!(super::kalnor_binary_pfad(None, home));
        server["args"] = serde_json::json!(["env", "mcp-webhook"]);
        if let Some(obj) = server.as_object_mut() {
            obj.remove("url");
        }
    } else if url.contains("${") || url.contains("/webhook/") {
        return Err("Geheime HTTP-URL ohne lokalen Vermittler");
    }
    Ok(server)
}

fn maskiere_webhook_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find("webhook/") {
        out.push_str(&rest[..idx + "webhook/".len()]);
        let after = &rest[idx + "webhook/".len()..];
        let tok_len = after
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            .count();
        if tok_len > 0 {
            out.push_str("<TOKEN>");
            rest = &after[tok_len..];
        } else {
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

pub(crate) fn plattform_gilt(server: &Value) -> Result<bool, String> {
    let Some(pl) = server.get("platforms") else {
        return Ok(true);
    };
    let Some(arr) = pl.as_array() else {
        return Err("platforms must be a non-empty list".to_owned());
    };
    if arr.is_empty() {
        return Err("platforms must be a non-empty list".to_owned());
    }
    let mut erlaubt = false;
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err("invalid platform entry".to_owned());
        };
        if s != "linux" && s != "windows" {
            return Err(format!("unknown platform: {s}"));
        }
        if s == std::env::consts::OS {
            erlaubt = true;
        }
    }
    Ok(erlaubt)
}

/// Prueft `repo_path` strikt (`owner/repo` oder `host/owner/repo`, keine Traversal).
pub(crate) fn validate_repo_path(repo_path: &str) -> Option<String> {
    if repo_path.is_empty() || repo_path.contains('\\') || repo_path.starts_with('/') {
        return None;
    }
    let parts: Vec<&str> = repo_path.split('/').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    for part in &parts {
        if *part == "."
            || *part == ".."
            || part.is_empty()
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        {
            return None;
        }
    }
    Some(parts.join("/"))
}

pub(crate) fn resolve_server(
    server: &Value,
    repo_basis: &Map<String, Value>,
    profile: &str,
) -> Result<Value, String> {
    let Some(obj) = server.as_object() else {
        return Err("server is not an object".to_owned());
    };
    let mut result = obj.clone();
    #[cfg(windows)]
    for (quelle, ziel) in [("command_windows", "command"), ("args_windows", "args")] {
        if let Some(wert) = obj.get(quelle) {
            let gueltig = if ziel == "command" {
                wert.as_str()
                    .is_some_and(|text| !text.is_empty() && !text.contains('\0'))
            } else {
                wert.as_array().is_some_and(|args| {
                    args.iter()
                        .all(|arg| arg.as_str().is_some_and(|text| !text.contains('\0')))
                })
            };
            if !gueltig {
                return Err(format!("{quelle} ungueltig"));
            }
            result.insert(ziel.to_owned(), wert.clone());
        }
    }
    let transport = obj.get("transport").and_then(Value::as_str).unwrap_or("");
    if transport != "stdio" && transport != "http" && transport != "sse" {
        return Err(format!("unsupported transport: {transport}"));
    }
    if transport == "http" || transport == "sse" {
        if obj.contains_key("repo_path") {
            return Err("repo_path not allowed for http transport".to_owned());
        }
        return Ok(Value::Object(result));
    }
    let Some(raw_repo) = obj.get("repo_path").and_then(Value::as_str) else {
        return Ok(Value::Object(result));
    };
    let repo_path =
        validate_repo_path(raw_repo).ok_or_else(|| format!("invalid repo_path: {raw_repo}"))?;
    let base_entry = repo_basis
        .get(profile)
        .ok_or_else(|| format!("missing repo_basis for profile {profile}"))?;
    let base = if let Some(s) = base_entry.as_str() {
        s
    } else if let Some(m) = base_entry.as_object() {
        let plattform = std::env::consts::OS;
        m.get(plattform)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("missing {plattform} repo_basis for {profile}"))?
    } else {
        return Err("invalid repo_basis".to_owned());
    };
    if base.is_empty() {
        return Err("empty repo_basis".to_owned());
    }
    let joined = format!("{}/{repo_path}", base.trim_end_matches(['/', '\\']));
    let Some(args) = result.get("args").and_then(Value::as_array) else {
        return Err("args must be a list".to_owned());
    };
    let mut out_args = Vec::with_capacity(args.len());
    let mut has_marker = false;
    for a in args {
        let Some(s) = a.as_str() else {
            return Err("args entries must be strings".to_owned());
        };
        if s.contains("{repo}") {
            has_marker = true;
        }
        out_args.push(Value::String(s.replace("{repo}", &joined)));
    }
    if !has_marker {
        return Err("args must contain {repo} marker".to_owned());
    }
    result.insert("args".to_owned(), Value::Array(out_args));
    Ok(Value::Object(result))
}

fn stdio_aufruf(server: &Value, home: &Path) -> (String, Vec<String>) {
    let cmd_raw = server.get("command").and_then(Value::as_str).unwrap_or("");
    let cmd = expand_home(cmd_raw, home);
    let args = server
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|a| expand_home(a, home))
                .collect()
        })
        .unwrap_or_default();
    (cmd, args)
}

#[cfg(not(windows))]
fn interpreter_vorspann(pfad: &str) -> Vec<String> {
    let p = Path::new(pfad);
    let Ok(meta) = fs::metadata(p) else {
        return Vec::new();
    };
    if !meta.is_file() || (meta.permissions().mode() & 0o111) != 0 {
        return Vec::new();
    }
    let Ok(bytes) = fs::read(p) else {
        return Vec::new();
    };
    let first_line = bytes.split(|b| *b == b'\n').next().unwrap_or(&[]);
    let Some(rest) = first_line.strip_prefix(b"#!") else {
        return Vec::new();
    };
    String::from_utf8_lossy(rest)
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

fn datei_eintrag(server: &Value, url: &str, home: &Path) -> Value {
    if server.get("transport").and_then(Value::as_str) == Some("stdio") {
        let (pfad, args) = stdio_aufruf(server, home);
        #[cfg(not(windows))]
        let vorspann = interpreter_vorspann(&pfad);
        #[cfg(not(windows))]
        if !vorspann.is_empty() {
            let cmd = vorspann[0].clone();
            let mut merged: Vec<String> = vorspann[1..].to_vec();
            merged.push(pfad);
            merged.extend(args);
            return serde_json::json!({"command": cmd, "args": merged});
        }
        return serde_json::json!({"command": pfad, "args": args});
    }
    serde_json::json!({"url": url})
}

fn mcp_datei(agent: &str, home: &Path) -> PathBuf {
    if agent == "kimi" {
        home.join(".kimi-code/mcp.json")
    } else {
        home.join(".gemini/config/mcp_config.json")
    }
}

fn agent_da(agent: &str, home: &Path) -> bool {
    if DATEI_AGENTEN.contains(&agent) {
        mcp_datei(agent, home).parent().is_some_and(Path::is_dir)
    } else {
        which_programm(agent).is_some()
    }
}

#[cfg(not(windows))]
fn datei_bestand(agent: &str, home: &Path) -> BTreeSet<String> {
    let Ok((data, true)) = lese_json_objekt(&mcp_datei(agent, home), true) else {
        return BTreeSet::new();
    };
    data.get("mcpServers")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

/// Schreibt einen Server atomar (`0600`) in die JSON-MCP-Datei von `kimi` oder `agy`.
pub(crate) fn datei_schreiben_in(
    agent: &str,
    name: &str,
    eintrag: &Value,
    home: &Path,
) -> Result<(), String> {
    let pfad = mcp_datei(agent, home);
    let Some(parent) = pfad.parent() else {
        return Err("MCP-Pfad ohne Elternordner".to_owned());
    };
    if !parent.is_dir() {
        return Err(format!(
            "{} existiert nicht ({agent} zuerst einmal starten)",
            parent.display()
        ));
    }
    #[cfg(not(windows))]
    let (mut daten, _) = lese_json_objekt(&pfad, true)?;
    #[cfg(windows)]
    let bestand = lies_optionale_datei(&pfad).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    let mut daten = super::parse_json_objekt(bestand.as_deref(), true)?;
    if !daten.contains_key("mcpServers") {
        daten.insert("mcpServers".to_owned(), Value::Object(Map::new()));
    }
    let Some(servers) = daten.get_mut("mcpServers").and_then(Value::as_object_mut) else {
        return Err("mcpServers ist kein Objekt - unveraendert gelassen".to_owned());
    };
    #[cfg(windows)]
    if servers.contains_key(name) {
        return Ok(());
    }
    servers.insert(name.to_owned(), eintrag.clone());
    let mut text = serde_json::to_string_pretty(&Value::Object(daten))
        .map_err(|e| format!("JSON-Serialisierung: {e}"))?;
    text.push('\n');
    #[cfg(not(windows))]
    let ergebnis = atomar_schreiben_modus(&pfad, text.as_bytes(), 0o600);
    #[cfg(windows)]
    let ergebnis = atomar_schreiben_modus(&pfad, bestand.as_deref(), text.as_bytes());
    ergebnis.map_err(|e| format!("{} nicht schreibbar: {e}", pfad.display()))
}

/// Pruefung und Rechtekorrektur gelten demselben Inode. Kein Pfadbestandteil
/// darf ein Symlink sein und ein zweiter Hardlink darf keine fremde Datei treffen.
fn datei_rechte_sichern(home: &Path) {
    use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};

    for agent in DATEI_AGENTEN {
        let Ok(fd) = openat2(
            CWD,
            mcp_datei(agent, home),
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        ) else {
            continue;
        };
        let datei = fs::File::from(fd);
        if let Ok(m) = datei.metadata()
            && m.is_file()
            && m.nlink() == 1
            && m.uid() == rustix::process::geteuid().as_raw()
            && (m.permissions().mode() & 0o077) != 0
        {
            let _ = datei.set_permissions(fs::Permissions::from_mode(0o600));
        }
    }
}

#[cfg(not(windows))]
fn vorhandene(agent: &str, home: &Path) -> BTreeSet<String> {
    if DATEI_AGENTEN.contains(&agent) {
        return datei_bestand(agent, home);
    }
    let Some(bin) = which_programm(agent) else {
        return BTreeSet::new();
    };
    let Ok((0, out, _)) = run_mit_timeout(&bin, &["mcp", "list"], Duration::from_secs(60), &[])
    else {
        return BTreeSet::new();
    };
    let mut namen = BTreeSet::new();
    for zeile in out.lines() {
        let z = zeile.trim();
        if z.is_empty() {
            continue;
        }
        if agent == "claude" {
            if let Some((vor, _)) = zeile.split_once(": ") {
                let k = vor.trim();
                if !k.to_ascii_lowercase().starts_with("checking") && !k.is_empty() {
                    namen.insert(k.to_owned());
                }
            }
        } else if let Some(wort) = z.split_whitespace().next()
            && wort != "Name"
            && wort
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        {
            namen.insert(wort.to_owned());
        }
    }
    namen
}

fn befehl_fuer(agent: &str, server: &Value, url: &str, home: &Path) -> Option<Vec<String>> {
    let name = server.get("name")?.as_str()?;
    let oauth = server.get("oauth").and_then(|o| o.get(agent));
    let transport = server.get("transport").and_then(Value::as_str)?;
    if agent == "claude" {
        if transport == "stdio" {
            let (pfad, args) = stdio_aufruf(server, home);
            let mut cmd = vec![
                "claude".to_owned(),
                "mcp".to_owned(),
                "add".to_owned(),
                name.to_owned(),
                "-s".to_owned(),
                "user".to_owned(),
                "--".to_owned(),
                pfad,
            ];
            cmd.extend(args);
            return Some(cmd);
        }
        let mut cmd = vec![
            "claude".to_owned(),
            "mcp".to_owned(),
            "add".to_owned(),
            "--transport".to_owned(),
            if transport == "sse" { "sse" } else { "http" }.to_owned(),
            name.to_owned(),
            url.to_owned(),
            "-s".to_owned(),
            "user".to_owned(),
        ];
        if let Some(cid) = oauth
            .and_then(|o| o.get("client_id"))
            .and_then(Value::as_str)
        {
            cmd.push("--client-id".to_owned());
            cmd.push(cid.to_owned());
        }
        if let Some(port) = oauth
            .and_then(|o| o.get("callback_port"))
            .and_then(Value::as_u64)
        {
            cmd.push("--callback-port".to_owned());
            cmd.push(port.to_string());
        }
        return Some(cmd);
    }
    if agent == "codex" {
        if transport == "stdio" {
            let (pfad, args) = stdio_aufruf(server, home);
            let mut cmd = vec![
                "codex".to_owned(),
                "mcp".to_owned(),
                "add".to_owned(),
                name.to_owned(),
                "--".to_owned(),
                pfad,
            ];
            cmd.extend(args);
            return Some(cmd);
        }
        let mut cmd = vec![
            "codex".to_owned(),
            "mcp".to_owned(),
            "add".to_owned(),
            name.to_owned(),
            "--url".to_owned(),
            url.to_owned(),
        ];
        if let Some(cid) = oauth
            .and_then(|o| o.get("client_id"))
            .and_then(Value::as_str)
        {
            cmd.push("--oauth-client-id".to_owned());
            cmd.push(cid.to_owned());
        }
        return Some(cmd);
    }
    None
}

#[derive(Default)]
struct SyncZaehler {
    angelegt: usize,
    uebersprungen: usize,
    fehler: usize,
}

fn unbekannte_agenten(mcp_list: &[Value]) -> BTreeSet<String> {
    let mut unbekannt = BTreeSet::new();
    for server in mcp_list {
        if let Some(agents) = server.get("agents").and_then(Value::as_array) {
            for a in agents.iter().filter_map(Value::as_str) {
                if !AGENTEN.contains(&a) && a != "native" {
                    unbekannt.insert(a.to_owned());
                }
            }
        }
    }
    unbekannt
}

fn fehlende_codex_approvals(
    home: &Path,
    mcp_list: &[Value],
    mein_profil: &str,
) -> Result<Vec<String>, Fehler> {
    let mut fehlende = Vec::new();
    #[cfg(not(windows))]
    let ctext = fs::read_to_string(home.join(".codex/config.toml")).ok();
    #[cfg(windows)]
    let ctext = if agent_da("codex", home) {
        lies_optionale_datei(&super::codex_konfig(home))?
    } else {
        None
    };
    if let Some(ctext) = ctext {
        for server in mcp_list {
            let Some(name) = server.get("name").and_then(Value::as_str) else {
                continue;
            };
            let gilt = server
                .get("profile")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|p| p.as_str() == Some(mein_profil)));
            if !gilt {
                continue;
            }
            if let Some(tools) = server
                .get("tool_approvals")
                .and_then(|ta| ta.get("codex"))
                .and_then(Value::as_object)
            {
                for tool in tools.keys() {
                    let marke = format!("[mcp_servers.{name}.tools.{tool}]");
                    if !ctext.contains(&marke) {
                        fehlende.push(format!("{name}.{tool}"));
                    }
                }
            }
        }
    }
    Ok(fehlende)
}

fn registriere_server_cli(
    agent: &str,
    name: &str,
    server: &Value,
    url: &str,
    home: &Path,
    dry_run: bool,
    zaehler: &mut SyncZaehler,
    #[cfg(windows)] bestand: &mut BTreeMap<String, BTreeSet<String>>,
) {
    let Some(cmd) = befehl_fuer(agent, server, url, home) else {
        return;
    };
    if dry_run {
        let sicher: Vec<String> = cmd.iter().map(|c| maskiere_webhook_tokens(c)).collect();
        println!("  wuerde anlegen: {}", sicher.join(" "));
        zaehler.angelegt += 1;
        return;
    }
    let Some(prog) = which_programm(&cmd[0]) else {
        return;
    };
    let args_ref: Vec<&str> = cmd[1..].iter().map(String::as_str).collect();
    match run_mit_timeout(&prog, &args_ref, Duration::from_secs(90), &[]) {
        Ok((0, _, _)) => {
            #[cfg(windows)]
            match cli_bestand(agent, &mcp_datei(agent, home), home) {
                Ok(namen) if namen.contains(name) => {
                    bestand.insert(agent.to_owned(), namen);
                }
                _ => {
                    eprintln!(
                        "  FEHLER {agent}/{name}: Eintrag nach der Registrierung nicht nachweisbar"
                    );
                    zaehler.fehler += 1;
                    return;
                }
            }
            zaehler.angelegt += 1;
            println!("  angelegt: {name} in {agent}");
            if let Some(h) = server.get("hinweis").and_then(Value::as_str) {
                println!("      {}", maskiere_webhook_tokens(h));
            }
        }
        #[cfg(windows)]
        Ok((code, _, _)) => {
            eprintln!("  FEHLER {agent}/{name}: Client-CLI meldet Exitcode {code}");
            zaehler.fehler += 1;
        }
        #[cfg(not(windows))]
        Ok((_, out, err)) => {
            let msg = if err.trim().is_empty() {
                out.trim()
            } else {
                err.trim()
            };
            let sicher = maskiere_webhook_tokens(msg);
            let kurz: String = sicher.chars().take(200).collect();
            eprintln!("  FEHLER {agent}/{name}: {kurz}");
            zaehler.fehler += 1;
        }
        Err(err) => {
            let sicher = maskiere_webhook_tokens(&err);
            eprintln!("  {agent}/{name}: {sicher}");
            zaehler.fehler += 1;
        }
    }
}

struct SyncKontext<'a> {
    home: &'a Path,
    repo_basis: &'a Map<String, Value>,
    mein_profil: &'a str,
    dry_run: bool,
    #[cfg(not(windows))]
    bestand: &'a BTreeMap<&'static str, BTreeSet<String>>,
    #[cfg(windows)]
    bestand: &'a mut BTreeMap<String, BTreeSet<String>>,
    #[cfg(windows)]
    werte: &'a BTreeMap<String, String>,
}

fn sync_server_fuer_agent(
    agent: &str,
    name: &str,
    server: &Value,
    url: &str,
    #[cfg(not(windows))] ctx: &SyncKontext<'_>,
    #[cfg(windows)] ctx: &mut SyncKontext<'_>,
    zaehler: &mut SyncZaehler,
) {
    if !AGENTEN.contains(&agent) || !agent_da(agent, ctx.home) {
        return;
    }
    #[cfg(windows)]
    if let std::collections::btree_map::Entry::Vacant(platz) = ctx.bestand.entry(agent.to_owned()) {
        match cli_bestand(agent, &mcp_datei(agent, ctx.home), ctx.home) {
            Ok(namen) => {
                platz.insert(namen);
            }
            Err(err) => {
                let sicher = geheimnisse_maskieren(&err, ctx.werte, server);
                eprintln!("  FEHLER {agent}: {sicher}");
                zaehler.fehler += 1;
                return;
            }
        }
    }
    if ctx.bestand.get(agent).is_some_and(|s| s.contains(name)) {
        if name == webhook::NAME {
            eprintln!(
                "Hinweis {agent}/{name}: vorhandene Registrierung auf lokalen 'kalnor env mcp-webhook' pruefen. Alte HTTP-Eintraege separat ersetzen."
            );
        }
        zaehler.uebersprungen += 1;
        return;
    }
    if DATEI_AGENTEN.contains(&agent) {
        let eintrag = datei_eintrag(server, url, ctx.home);
        let ziel = mit_tilde(&mcp_datei(agent, ctx.home), ctx.home);
        if ctx.dry_run {
            let sicher = maskiere_webhook_tokens(&eintrag.to_string());
            println!("  wuerde in {ziel} anlegen: {name} = {sicher}");
            zaehler.angelegt += 1;
            return;
        }
        if let Err(err) = datei_schreiben_in(agent, name, &eintrag, ctx.home) {
            let sicher = maskiere_webhook_tokens(&err);
            eprintln!("  FEHLER {agent}/{name}: {sicher}");
            zaehler.fehler += 1;
            return;
        }
        #[cfg(windows)]
        ctx.bestand
            .entry(agent.to_owned())
            .or_default()
            .insert(name.to_owned());
        zaehler.angelegt += 1;
        println!("  angelegt: {name} in {agent}");
        if let Some(h) = server.get("hinweis").and_then(Value::as_str) {
            println!("      {}", maskiere_webhook_tokens(h));
        }
        return;
    }

    registriere_server_cli(
        agent,
        name,
        server,
        url,
        ctx.home,
        ctx.dry_run,
        zaehler,
        #[cfg(windows)]
        ctx.bestand,
    );
}

fn sync_server_eintrag(
    server_raw: &Value,
    #[cfg(not(windows))] ctx: &SyncKontext<'_>,
    #[cfg(windows)] ctx: &mut SyncKontext<'_>,
    zaehler: &mut SyncZaehler,
) {
    let name = server_raw
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("?");
    #[cfg(windows)]
    if !name
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        eprintln!("Fehler: ungueltiger MCP-Servername");
        zaehler.fehler += 1;
        return;
    }
    if server_raw.get("enabled").and_then(Value::as_bool) == Some(false) {
        return;
    }
    let gilt_profil = server_raw
        .get("profile")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|p| p.as_str() == Some(ctx.mein_profil)));
    if !gilt_profil {
        return;
    }
    match plattform_gilt(server_raw) {
        Ok(true) => {}
        Ok(false) => return,
        Err(_) => {
            eprintln!("Fehler: Ungueltiger Plattformfilter: {name}");
            zaehler.fehler += 1;
            return;
        }
    }
    let server = match resolve_server(server_raw, ctx.repo_basis, ctx.mein_profil) {
        Ok(s) => s,
        Err(_) => {
            eprintln!("Fehler: Server konnte nicht aufgeloest werden: {name}");
            zaehler.fehler += 1;
            return;
        }
    };
    let server = match client_transport(server, ctx.home) {
        Ok(s) => s,
        Err(grund) => {
            eprintln!("Fehler: {name}: {grund}");
            zaehler.fehler += 1;
            return;
        }
    };
    let url = server.get("url").and_then(Value::as_str).unwrap_or("");

    let agents = server
        .get("agents")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    for agent in agents.iter().filter_map(Value::as_str) {
        #[cfg(not(windows))]
        sync_server_fuer_agent(agent, name, &server, url, ctx, zaehler);
        #[cfg(windows)]
        sync_server_fuer_agent(agent, name, &server, url, ctx, zaehler);
    }
}

/// CLI-Einstieg fuer `kalnor env sync`.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn Home-/Umgebungsordner fehlen, `environment.json` unlesbar
/// oder ungueltig ist oder das Maschinenprofil noch nicht eingerichtet wurde.
pub fn ausfuehren(dry_run: bool, env_dir_override: Option<&Path>) -> Result<i32, Fehler> {
    let home = home_dir()?;
    let env_dir = finde_env_dir(env_dir_override)?;
    let definition = env_dir.join("environment.json");
    #[cfg(not(windows))]
    if !definition.is_file() {
        println!("environment.json fehlt - nichts zu tun");
        return Ok(0);
    }
    #[cfg(not(windows))]
    let text = fs::read_to_string(&definition)
        .map_err(|e| Fehler::Bedienung(format!("environment.json unlesbar: {e}")))?;
    #[cfg(windows)]
    let text = registry_lesen(&definition)?
        .ok_or_else(|| Fehler::Bedienung("environment.json fehlt".to_owned()))?;
    let daten: Value = serde_json::from_str(&text)
        .map_err(|e| Fehler::Bedienung(format!("environment.json ungueltig: {e}")))?;

    let mein_profil = profil_lesen().map_err(|e| {
        Fehler::Bedienung(format!(
            "{e} (~/.config/kalnor/profile) - erst bootstrap ausfuehren"
        ))
    })?;

    let bestand: BTreeMap<&str, BTreeSet<String>> =
        AGENTEN.iter().map(|&a| (a, vorhandene(a, &home))).collect();
    if !dry_run {
        datei_rechte_sichern(&home);
    }

    let empty_map = Map::new();
    let repo_basis = daten
        .get("repo_basis")
        .and_then(Value::as_object)
        .unwrap_or(&empty_map);
    #[cfg(not(windows))]
    let mcp_list = daten
        .get("mcp")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    #[cfg(windows)]
    let mcp_list = daten
        .get("mcp")
        .and_then(Value::as_array)
        .ok_or_else(|| Fehler::Bedienung("environment.json braucht eine MCP-Liste".to_owned()))?;
    let unbekannt = unbekannte_agenten(mcp_list);

    #[cfg(not(windows))]
    let ctx = SyncKontext {
        home: &home,
        repo_basis,
        mein_profil: &mein_profil,
        dry_run,
        bestand: &bestand,
    };
    #[cfg(windows)]
    let mut ctx = SyncKontext {
        home: &home,
        repo_basis,
        mein_profil: &mein_profil,
        dry_run,
        bestand: &mut bestand,
        werte: &werte,
    };
    let mut zaehler = SyncZaehler::default();
    for server_raw in mcp_list {
        #[cfg(not(windows))]
        sync_server_eintrag(server_raw, &ctx, &mut zaehler);
        #[cfg(windows)]
        sync_server_eintrag(server_raw, &mut ctx, &mut zaehler);
    }

    let fehlende_approvals = fehlende_codex_approvals(&home, mcp_list, &mein_profil)?;

    println!(
        "Umgebung: Profil {mein_profil}, {} angelegt, {} bereits vorhanden",
        zaehler.angelegt, zaehler.uebersprungen
    );
    if !fehlende_approvals.is_empty() {
        eprintln!(
            "  ACHTUNG - Approval-Pflicht fehlt in ~/.codex/config.toml fuer: {}",
            fehlende_approvals.join(", ")
        );
    }
    if !unbekannt.is_empty() {
        let liste: Vec<String> = unbekannt.into_iter().collect();
        eprintln!(
            "  ACHTUNG - unbekannter Agent in environment.json, nichts registriert: {}",
            liste.join(", ")
        );
    }
    Ok(i32::from(zaehler.fehler > 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rechtekorrektur_schont_fremde_linkziele() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let fremd = t.path().join("mcp.json");
        let link = mcp_datei("kimi", &home);
        let normal = mcp_datei("agy", &home);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        fs::create_dir_all(normal.parent().unwrap()).unwrap();
        for p in [&normal, &fremd] {
            fs::write(p, "Kontrolle").unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(0o644)).unwrap();
        }
        let modus = |p: &Path| fs::metadata(p).unwrap().mode() & 0o777;
        std::os::unix::fs::symlink(&fremd, &link).unwrap();
        datei_rechte_sichern(&home);
        assert_eq!(modus(&normal), 0o600);
        assert_eq!(modus(&fremd), 0o644);
        fs::remove_file(&link).unwrap();
        fs::hard_link(&fremd, &link).unwrap();
        datei_rechte_sichern(&home);
        assert_eq!(modus(&fremd), 0o644);
        fs::remove_file(&link).unwrap();
        fs::remove_dir(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(t.path(), link.parent().unwrap()).unwrap();
        datei_rechte_sichern(&home);
        assert_eq!(modus(&fremd), 0o644);
        assert_eq!(fs::read_to_string(fremd).unwrap(), "Kontrolle");
    }

    #[test]
    fn repo_path_validierung_lehnt_ausbruch_ab() {
        assert_eq!(
            validate_repo_path("git.example.invalid/example-user/kalnor"),
            Some("git.example.invalid/example-user/kalnor".to_owned())
        );
        assert_eq!(validate_repo_path("../geheim"), None);
        assert_eq!(validate_repo_path("/abs/pfad"), None);
        assert_eq!(validate_repo_path("a\\b/c"), None);
        assert_eq!(validate_repo_path("nur-eins"), None);
    }

    #[test]
    fn unbekannte_url_geheimnisse_werden_nicht_registriert() {
        for url in ["https://host/webhook/abc123XYZ", "https://host/${TOKEN}"] {
            let server = json!({"name":"andere","transport":"http","url":url});
            assert!(client_transport(server, Path::new("/test")).is_err());
        }
        assert_eq!(maskiere_webhook_tokens("webhook/RAW99"), "webhook/<TOKEN>");
    }

    #[test]
    #[cfg(not(windows))]
    fn datei_schreiben_schuetzt_kaputtes_json_und_setzt_0600() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        fs::create_dir_all(home.join(".kimi-code")).unwrap();
        fs::write(home.join(".kimi-code/mcp.json"), "{kaputt").unwrap();
        assert!(datei_schreiben_in("kimi", "x", &json!({"url": "https://a"}), home).is_err());

        fs::remove_file(home.join(".kimi-code/mcp.json")).unwrap();
        datei_schreiben_in("kimi", "x", &json!({"url": "https://a"}), home).unwrap();
        let mode = fs::metadata(home.join(".kimi-code/mcp.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}
