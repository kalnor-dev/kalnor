use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};
use tarseer_nt::Buffer;

use crate::wissen::windows::Wurzel;

use super::{lese_json_objekt, mcp_identitaeten, safe_host_owner_repo, url_host};

pub(super) const TOOLS: [(&str, &[&str]); 12] = [
    ("kalnor", &["--version"]),
    ("claude", &["--version"]),
    ("codex", &["--version"]),
    ("kimi", &["--version"]),
    ("agy", &["--version"]),
    ("node", &["--version"]),
    ("python", &["--version"]),
    ("git", &["--version"]),
    ("gh", &["--version"]),
    ("docker", &["--version"]),
    ("rg", &["--version"]),
    ("uv", &["--version"]),
];

pub(super) fn hostname() -> String {
    winsafe::GetComputerName().unwrap_or_else(|_| "unknown".to_owned())
}

pub(super) fn os_pretty_name() -> String {
    "Windows".to_owned()
}

pub(super) fn codex_plan() -> Option<String> {
    let programm = crate::env_sync::which_programm("codex")?;
    let ausgabe = crate::env_sync::prozess::codex_konto(&programm).ok()?;
    let antwort = ausgabe
        .split(|byte| *byte == b'\n')
        .filter_map(|zeile| serde_json::from_slice::<Value>(zeile).ok())
        .find(|wert| wert["id"] == 2)?;
    let plan = antwort["result"]["account"]["planType"].as_str()?;
    sicherer_name(plan).then(|| plan.to_owned())
}

pub(super) fn wsl_inventar() -> Value {
    match crate::env_sync::prozess::wsl_distributionen() {
        Ok(text) => {
            let distributionen: BTreeSet<_> = text
                .lines()
                .map(str::trim)
                .filter(|name| !name.is_empty() && name.len() <= 128)
                .filter(|name| {
                    name.chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
                })
                .collect();
            json!({"status": "gelesen", "distributionen": distributionen})
        }
        Err(_) => json!({"status": "nicht_lesbar", "distributionen": []}),
    }
}

pub(super) fn mcp_server(env_dir: &Path, profil: &str, home: &Path) -> Value {
    let mut result = BTreeMap::new();
    for (agent, pfad) in [
        ("claude", home.join(".claude.json")),
        ("kimi", home.join(".kimi-code/mcp.json")),
        ("agy", home.join(".gemini/config/mcp_config.json")),
    ] {
        let mut servers = Vec::new();
        if let Ok((data, _)) = lese_json_objekt(&pfad, true)
            && let Some(data) = data.get("mcpServers").and_then(Value::as_object)
        {
            for (name, entry) in data.iter().filter(|(name, _)| sicherer_name(name)) {
                servers.push(mcp_eintrag(name, entry, "user"));
            }
        }
        result.insert(agent, servers);
    }

    let config = crate::env_sync::codex_konfig(home);
    let codex = crate::env_sync::lies_optionale_datei(&config)
        .ok()
        .flatten()
        .and_then(|text| text.parse::<toml::Table>().ok())
        .and_then(|table| {
            table
                .get("mcp_servers")
                .and_then(toml::Value::as_table)
                .cloned()
        })
        .into_iter()
        .flatten()
        .filter(|(name, _)| sicherer_name(name))
        .filter_map(|(name, entry)| {
            let entry = serde_json::to_value(entry).ok()?;
            Some(mcp_eintrag(&name, &entry, "config"))
        })
        .collect();
    result.insert("codex", codex);
    mcp_identitaeten(env_dir, profil, &mut result);
    json!(result)
}

pub(super) fn sicherer_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn mcp_eintrag(name: &str, eintrag: &Value, scope: &str) -> Value {
    let url = eintrag.get("url").and_then(Value::as_str).unwrap_or("");
    let host = url_host(url);
    let host = if host.len() <= 253
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b':'))
    {
        host
    } else {
        String::new()
    };
    json!({
        "name": name,
        "host": host,
        "transport": if url.is_empty() { "stdio" } else { "http" },
        "scope": scope,
    })
}

pub(super) fn skills_inventar(env_dir: &Path, home: &Path) -> Value {
    let mut puffer = Buffer::default();
    let mut budget = 20_000;
    let mut inventar = BTreeMap::new();
    for (schluessel, ordner) in [
        ("vault", env_dir.join("skills")),
        ("claude", home.join(".claude/skills")),
        ("codex", home.join(".codex/skills")),
        ("kimi", home.join(".kimi-code/skills")),
        ("agy", home.join(".gemini/config/skills")),
    ] {
        let mut namen = Vec::new();
        if let Ok(mut root) = Wurzel::oeffnen(&ordner)
            && let Ok(eintraege) =
                root.liste_wurzel(&mut budget, &mut puffer, schluessel != "vault")
        {
            for eintrag in eintraege {
                let Ok(name) = eintrag.name.into_string() else {
                    continue;
                };
                if name.len() > 128
                    || name.chars().any(char::is_control)
                    || name.starts_with('.')
                    || name.to_ascii_lowercase().starts_with("readme")
                {
                    continue;
                }
                if eintrag.ordner || (!eintrag.reparse && name.ends_with(".md")) {
                    namen.push(name.strip_suffix(".md").unwrap_or(&name).to_owned());
                }
            }
        }
        namen.sort();
        inventar.insert(schluessel, namen);
    }
    json!(inventar)
}

pub(super) fn repos_unter_basis(basis: &Path) -> Vec<Value> {
    const MAX_CONFIG: u64 = 256 * 1024;
    let mut inventar = Vec::new();
    let mut puffer = Buffer::default();
    let mut budget = 20_000;
    let mut ordner = vec![(basis.to_path_buf(), Vec::new())];
    while let Some((pfad, relativ)) = ordner.pop() {
        let Ok(mut root) = Wurzel::oeffnen(&pfad) else {
            continue;
        };
        let Ok(eintraege) = root.liste_wurzel(&mut budget, &mut puffer, false) else {
            break;
        };
        if !relativ.is_empty()
            && eintraege
                .iter()
                .any(|entry| entry.name.eq_ignore_ascii_case(".git"))
        {
            let remote = root
                .lies(Path::new(".git/config"), MAX_CONFIG)
                .ok()
                .flatten()
                .and_then(|bytes| git_remote(&bytes));
            inventar.push(json!({
                "lokaler_pfad": relativ.join("/"),
                "remote": remote.as_ref().map(|(_, repo)| repo),
                "host": remote.as_ref().map(|(host, _)| host),
            }));
            continue;
        }
        if relativ.len() >= 3 {
            continue;
        }
        for eintrag in eintraege.into_iter().filter(|entry| entry.ordner) {
            let Ok(name) = eintrag.name.into_string() else {
                continue;
            };
            if name.len() > 128 || name.chars().any(char::is_control) || name.starts_with('.') {
                continue;
            }
            let mut kind = relativ.clone();
            kind.push(name.clone());
            ordner.push((pfad.join(name), kind));
        }
    }
    inventar.sort_by(|a, b| a["lokaler_pfad"].as_str().cmp(&b["lokaler_pfad"].as_str()));
    inventar
}

fn git_remote(bytes: &[u8]) -> Option<(String, String)> {
    // Dieser Parser verarbeitet nur die Bytes des geankerten .git/config.
    // Er laedt weder includeIf-Dateien noch globale Git-Konfigurationen.
    let config = gix_config::File::try_from(std::str::from_utf8(bytes).ok()?).ok()?;
    let url = config.string("remote.origin.url")?;
    safe_host_owner_repo(std::str::from_utf8(url.as_ref()).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_remote_liefert_nur_erkannte_credentialfreie_metadaten() {
        let erlaubter_remote = b"[remote \"origin\"]\n\turl = \"ssh://git@github.com/a/b.git\"\n";
        assert_eq!(
            git_remote(erlaubter_remote),
            Some(("github.com".to_owned(), "a/b".to_owned()))
        );
        assert!(
            git_remote(b"[remote \"origin\"]\n\turl = https://secret@example.invalid/a/b.git\n")
                .is_none()
        );
        assert!(git_remote(b"[include]\n\tpath = ausserhalb.config\n").is_none());
    }
}
