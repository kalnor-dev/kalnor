//! `kalnor env check`: prueft Profil, Regeln, native Hooks, Skills, Git-Zugriff,
//! Default-Branch, DNS-Resolver und Inventar-Alter.

use std::collections::BTreeSet;
use std::fs;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::fehler::Fehler;
use crate::hook::profil_lesen_in;
use crate::konfig::{daten_verzeichnis_lesend, konfig_verzeichnis};

use super::{
    finde_env_dir, git_identitaet, home_dir, inventory, lese_json_objekt, repo_root_fuer, rules,
    run_mit_timeout, which_programm,
};

const BOOTSTRAP_MAX_TAGE: u64 = 7;

#[derive(Debug, Default, PartialEq, Eq)]
struct CheckKonfig {
    resolver_host: Option<String>,
    resolver_ip: Option<String>,
}

fn check_konfig_lesen(env_dir: &Path) -> CheckKonfig {
    let pfad = env_dir.join("check.v1.json");
    let Ok(raw) = fs::read_to_string(&pfad) else {
        return CheckKonfig::default();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return CheckKonfig::default();
    };
    let Some(obj) = val.as_object() else {
        return CheckKonfig::default();
    };
    let resolver_host = obj
        .get("resolver_host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| {
            !s.is_empty() && s.is_ascii() && !s.chars().any(|c| c.is_whitespace() || c.is_control())
        })
        .map(str::to_owned);
    let resolver_ip = obj
        .get("resolver_ip")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| s.parse::<IpAddr>().is_ok())
        .map(str::to_owned);
    CheckKonfig {
        resolver_host,
        resolver_ip,
    }
}

#[path = "check_report.rs"]
mod report;
pub use report::{CheckPunkt, CheckStatus};

fn pruefe_profil(konfig: Option<&Path>, home: &Path) -> CheckPunkt {
    match profil_lesen_in(konfig, home) {
        Ok(p) => CheckPunkt::ok("Maschinenprofil", p),
        Err(e) => CheckPunkt::fehlt("Maschinenprofil", format!("{e} — 'kalnor env bootstrap'")),
    }
}

fn pruefe_anweisung(env_dir: &Path, home: &Path) -> CheckPunkt {
    let quelle_pfad = env_dir.join("AGENTS.md");
    let Ok(quelle) = fs::read(&quelle_pfad) else {
        return CheckPunkt::fehlt("Globale Anweisung", "AGENTS.md fehlt im env-Ordner");
    };
    let ziele = rules::ziel_pfade(home);
    let mut fehlend = Vec::new();
    let mut abweichend = Vec::new();
    let mut vorhanden = 0usize;
    for z in &ziele {
        if z.parent().is_some_and(Path::is_dir) && !z.exists() {
            let label = z
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("?");
            fehlend.push(format!(
                "{label}/{}",
                z.file_name()
                    .map(|n| n.to_string_lossy())
                    .unwrap_or_default()
            ));
        } else if z.exists() {
            vorhanden += 1;
            let meta = fs::symlink_metadata(z);
            let ist_link = meta.map(|m| m.file_type().is_symlink()).unwrap_or(false);
            let gleich = fs::read(z).map(|b| b == quelle).unwrap_or(false);
            if ist_link || !gleich {
                let label = z
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("?");
                abweichend.push(label.to_owned());
            }
        }
    }
    if !fehlend.is_empty() {
        return CheckPunkt::fehlt(
            "Globale Anweisung",
            format!(
                "{} fehlt — 'kalnor env rules --bootstrap'",
                fehlend.join(", ")
            ),
        );
    }
    if !abweichend.is_empty() {
        return CheckPunkt::fehlt(
            "Globale Anweisung",
            format!(
                "{} weicht von env/AGENTS.md ab — 'kalnor env rules'",
                abweichend.join(", ")
            ),
        );
    }
    CheckPunkt::ok(
        "Globale Anweisung",
        format!("in {vorhanden} Agenten als gleiche Datei"),
    )
}

fn handler_ist_nativ(h: &Value, subcmd: &str) -> bool {
    let cmd = h.get("command").and_then(Value::as_str).unwrap_or("");
    let args: Vec<&str> = h
        .get("args")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let pfad_ok = |p: &str| p == "kalnor" || p.ends_with("/kalnor");
    if pfad_ok(cmd) && args.first() == Some(&"hook") && args.get(1) == Some(&subcmd) {
        return Path::new(cmd).is_file() || which_programm(cmd).is_some();
    }
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    if parts.len() >= 3 && pfad_ok(parts[0]) && parts[1] == "hook" && parts[2] == subcmd {
        return Path::new(parts[0]).is_file() || which_programm(parts[0]).is_some();
    }
    false
}

fn pruefe_hooks(home: &Path) -> CheckPunkt {
    let path = home.join(".claude/settings.json");
    let Ok((settings, true)) = lese_json_objekt(&path, false) else {
        return CheckPunkt::fehlt(
            "Hooks (Claude/Codex/agy)",
            "Claude settings.json fehlt/unlesbar",
        );
    };
    let mut claude_events = 0usize;
    let mut claude_flush = false;
    if let Some(hooks) = settings.get("hooks").and_then(Value::as_object) {
        claude_events = hooks.len();
        for arr in hooks.values().filter_map(Value::as_array) {
            for e in arr {
                if let Some(inner) = e.get("hooks").and_then(Value::as_array) {
                    for h in inner {
                        if handler_ist_nativ(h, "flush") {
                            claude_flush = true;
                        }
                    }
                }
            }
        }
    }
    if !claude_flush {
        return CheckPunkt::fehlt(
            "Hooks (Claude/Codex/agy)",
            "native kalnor-Hooks in Claude fehlen — 'kalnor env hooks'",
        );
    }
    let codex_ok = if home.join(".codex").is_dir() {
        lese_json_objekt(&home.join(".codex/hooks.json"), false)
            .ok()
            .is_some_and(|(m, existed)| existed && m.get("hooks").is_some())
    } else {
        true
    };
    let agy_ok = if home.join(".gemini/config").is_dir() {
        lese_json_objekt(&home.join(".gemini/config/hooks.json"), true)
            .ok()
            .is_some_and(|(m, existed)| {
                existed && m.values().any(|v| v.to_string().contains("agy-adapter"))
            })
    } else {
        true
    };
    if !codex_ok || !agy_ok {
        return CheckPunkt::fehlt(
            "Hooks (Claude/Codex/agy)",
            "Codex oder agy noch nicht auf native Hooks umgestellt — 'kalnor env hooks'",
        );
    }
    CheckPunkt::ok(
        "Hooks (Claude/Codex/agy)",
        format!("nativ aktiv ({claude_events} Claude-Events, Codex, agy)"),
    )
}

fn pruefe_claude_settings(home: &Path) -> (CheckPunkt, CheckPunkt) {
    let Ok((settings, true)) = lese_json_objekt(&home.join(".claude/settings.json"), false) else {
        return (
            CheckPunkt::fehlt("Log-Aufbewahrung", "settings.json fehlt"),
            CheckPunkt::fehlt("Claude-Baseline", "settings.json fehlt"),
        );
    };
    let aufbewahrung = match settings.get("cleanupPeriodDays").and_then(Value::as_u64) {
        None | Some(0) => {
            CheckPunkt::fehlt("Log-Aufbewahrung", "Standard 30 Tage — 'kalnor env hooks'")
        }
        Some(t) if t < 90 => CheckPunkt::hinw("Log-Aufbewahrung", format!("nur {t} Tage")),
        Some(t) => CheckPunkt::ok("Log-Aufbewahrung", format!("{t} Tage")),
    };
    let mut fehlt = Vec::new();
    if settings.get("autoMemoryEnabled").and_then(Value::as_bool) != Some(false) {
        fehlt.push("autoMemoryEnabled=false");
    }
    if settings
        .get("env")
        .and_then(|e| e.get("CLAUDE_CODE_SUBAGENT_MODEL"))
        .and_then(Value::as_str)
        != Some("sonnet")
    {
        fehlt.push("CLAUDE_CODE_SUBAGENT_MODEL=sonnet");
    }
    let baseline = if fehlt.is_empty() {
        CheckPunkt::ok("Claude-Baseline", "Auto-Memory aus, Subagenten sonnet")
    } else {
        CheckPunkt::fehlt(
            "Claude-Baseline",
            format!("{} — 'kalnor env hooks'", fehlt.join(", ")),
        )
    };
    (aufbewahrung, baseline)
}

fn pruefe_mcp_sperren(home: &Path) -> CheckPunkt {
    let pfad = home.join(".claude.json");
    if !pfad.is_file() {
        return CheckPunkt::ok("MCP-Sperren", "keine Claude-Konfiguration");
    }
    let Ok((data, true)) = lese_json_objekt(&pfad, false) else {
        return CheckPunkt::hinw("MCP-Sperren", "~/.claude.json nicht lesbar");
    };
    let mut sperren = Vec::new();
    if let Some(projekte) = data.get("projects").and_then(Value::as_object) {
        for (ort, wert) in projekte {
            if let Some(arr) = wert.get("disabledMcpServers").and_then(Value::as_array)
                && !arr.is_empty()
            {
                let namen: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                sperren.push(format!("{ort}: {}", namen.join(", ")));
            }
        }
    }
    if sperren.is_empty() {
        CheckPunkt::ok("MCP-Sperren", "keine Projekt-Sperren")
    } else {
        CheckPunkt::hinw("MCP-Sperren", format!("{} - /mcp", sperren.join("; ")))
    }
}

fn pruefe_skills(env_dir: &Path, home: &Path) -> CheckPunkt {
    let mut erwartet = BTreeSet::new();
    for ordner in ["skills", "skills-extern"] {
        if let Ok(entries) = fs::read_dir(env_dir.join(ordner)) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir()
                    && p.join("SKILL.md").is_file()
                    && let Some(n) = p.file_name().and_then(|s| s.to_str())
                {
                    erwartet.insert(n.to_owned());
                }
            }
        }
    }
    if erwartet.is_empty() {
        return CheckPunkt::hinw("Skill-Verlinkung", "keine Skills im env-Ordner");
    }
    let orte = [
        ("claude", home.join(".claude/skills")),
        ("codex", home.join(".codex/skills")),
        ("kimi", home.join(".kimi-code/skills")),
        ("agy", home.join(".gemini/config/skills")),
    ];
    let mut fehlend = Vec::new();
    let mut da = 0usize;
    for (agent, ort) in &orte {
        if ort.parent().is_some_and(Path::is_dir) {
            da += 1;
            for n in &erwartet {
                if !ort.join(n).exists() {
                    fehlend.push(format!("{agent}/{n}"));
                }
            }
        }
    }
    if fehlend.is_empty() {
        CheckPunkt::ok(
            "Skill-Verlinkung",
            format!("{} Skills in {da} Agenten", erwartet.len()),
        )
    } else {
        CheckPunkt::fehlt(
            "Skill-Verlinkung",
            format!("fehlt: {} — 'kalnor env skills'", fehlend.join(", ")),
        )
    }
}

fn pruefe_git_zugriff(repo: &Path, home: &Path) -> CheckPunkt {
    let Some(git) = which_programm("git") else {
        return CheckPunkt::hinw("Git-Zugriff", "git fehlt");
    };
    let mail = run_mit_timeout(
        &git,
        &["-C", &repo.to_string_lossy(), "config", "user.email"],
        Duration::from_secs(5),
        &[],
    )
    .ok()
    .map(|(_, o, _)| o.trim().to_owned())
    .filter(|s| !s.is_empty())
    .unwrap_or_else(|| "(nicht gesetzt)".to_owned());
    let erg = git_identitaet::zugriff_pruefen(repo, home);
    if erg.starts_with("KEIN") {
        CheckPunkt::fehlt("Git-Zugriff", format!("{erg} ({mail})"))
    } else {
        CheckPunkt::ok("Git-Zugriff", format!("als {mail}"))
    }
}

fn pruefe_default_branch(repo: &Path, git_host: Option<&str>) -> CheckPunkt {
    let Some(expected_host) = git_host else {
        return CheckPunkt::ok(
            "Default-Branch",
            "kein privater Git-Host konfiguriert (optional in env/check.v1.json)",
        );
    };
    let Some(parent) = repo.parent() else {
        return CheckPunkt::ok("Default-Branch", "uebersprungen");
    };
    let Some(git) = which_programm("git") else {
        return CheckPunkt::hinw("Default-Branch", "git fehlt");
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return CheckPunkt::ok("Default-Branch", "keine Geschwister-Checkouts");
    };
    let mut checkouts: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join(".git").exists())
        .collect();
    checkouts.sort();
    if checkouts.is_empty() {
        return CheckPunkt::ok("Default-Branch", "keine Checkouts gefunden");
    }

    let ergebnisse: Vec<(String, Option<String>)> = std::thread::scope(|s| {
        let handles: Vec<_> = checkouts
            .iter()
            .map(|p| {
                let git_ref = &git;
                s.spawn(move || {
                    let name = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("?")
                        .to_owned();
                    let url = run_mit_timeout(
                        git_ref,
                        &["-C", &p.to_string_lossy(), "remote", "get-url", "origin"],
                        Duration::from_secs(5),
                        &[],
                    )
                    .ok()
                    .filter(|(c, _, _)| *c == 0)
                    .map(|(_, o, _)| o.trim().to_owned())
                    .unwrap_or_default();
                    let Some((host, _or)) = inventory::safe_host_owner_repo(&url) else {
                        return (name, None);
                    };
                    if host != expected_host {
                        return (name, None);
                    }
                    let env = [
                        ("GIT_TERMINAL_PROMPT", "0"),
                        ("SSH_ASKPASS_REQUIRE", "never"),
                    ];
                    let sym = run_mit_timeout(
                        git_ref,
                        &[
                            "-C",
                            &p.to_string_lossy(),
                            "ls-remote",
                            "--symref",
                            "origin",
                            "HEAD",
                        ],
                        Duration::from_secs(15),
                        &env,
                    );
                    let branch = match sym {
                        Ok((0, out, _)) => out
                            .lines()
                            .find(|z| z.starts_with("ref:"))
                            .and_then(|z| z.split_whitespace().nth(1))
                            .map(|r| r.strip_prefix("refs/heads/").unwrap_or(r).to_owned())
                            .unwrap_or_else(|| "?".to_owned()),
                        _ => "?".to_owned(),
                    };
                    (name, Some(branch))
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    let geprueft: Vec<(String, String)> = ergebnisse
        .into_iter()
        .filter_map(|(n, b)| b.map(|b| (n, b)))
        .collect();
    let abweichend: Vec<String> = geprueft
        .iter()
        .filter(|(_, b)| b != "main" && b != "?")
        .map(|(n, b)| format!("{n} -> {b}"))
        .collect();
    if !abweichend.is_empty() {
        return CheckPunkt::hinw(
            "Default-Branch",
            format!("nicht main: {}", abweichend.join(", ")),
        );
    }
    let unklar: Vec<String> = geprueft
        .iter()
        .filter(|(_, b)| b == "?")
        .map(|(n, _)| n.clone())
        .collect();
    if !unklar.is_empty() {
        return CheckPunkt::hinw(
            "Default-Branch",
            format!("{} nicht erreichbar ({})", unklar.len(), unklar.join(", ")),
        );
    }
    CheckPunkt::ok(
        "Default-Branch",
        format!("alle {} Gitea-Repos auf main", geprueft.len()),
    )
}

fn pruefe_resolver(konfig: Option<&Path>, home: &Path, check_konfig: &CheckKonfig) -> CheckPunkt {
    let profil = profil_lesen_in(konfig, home).unwrap_or_default();
    if profil != "desktop" {
        return CheckPunkt::ok(
            "Resolver",
            format!(
                "nicht zutreffend (Profil {})",
                if profil.is_empty() {
                    "unbekannt"
                } else {
                    &profil
                }
            ),
        );
    }
    let (Some(probe), Some(soll)) = (
        check_konfig.resolver_host.as_deref(),
        check_konfig.resolver_ip.as_deref(),
    ) else {
        return CheckPunkt::ok(
            "Resolver",
            "nicht konfiguriert (optional in env/check.v1.json)",
        );
    };
    let Ok(addrs) = format!("{probe}:22").to_socket_addrs() else {
        return CheckPunkt::hinw("Resolver", "nicht aufloesbar");
    };
    let Some(ip) = addrs.map(|a| a.ip().to_string()).next() else {
        return CheckPunkt::hinw("Resolver", "nicht aufloesbar");
    };
    if ip == soll {
        CheckPunkt::ok(
            "Resolver",
            format!("{probe} -> {ip} ueber konfigurierten Resolver"),
        )
    } else {
        CheckPunkt::hinw("Resolver", format!("{probe} -> {ip} (erwartet {soll})"))
    }
}

fn pruefe_bootstrap_alter(konfig: Option<&Path>, home: &Path) -> CheckPunkt {
    let profil = profil_lesen_in(konfig, home).unwrap_or_default();
    let host = inventory::hostname();
    let Ok(daten) = daten_verzeichnis_lesend() else {
        return CheckPunkt::hinw("Bootstrap-Alter", "Datenordner unbekannt");
    };
    let name = format!("{}.json", inventory::inventar_dateiname(&profil, &host));
    let datei = daten.join("inventory").join(&name);
    if !datei.is_file() {
        return CheckPunkt::hinw(
            "Bootstrap-Alter",
            format!("kein lokales Inventar {name} — 'kalnor env inventory'"),
        );
    }
    let Ok(mtime) = fs::metadata(&datei).and_then(|m| m.modified()) else {
        return CheckPunkt::hinw("Bootstrap-Alter", format!("Inventar {name} nicht lesbar"));
    };
    let tage = SystemTime::now()
        .duration_since(mtime)
        .map(|d| d.as_secs() / 86400)
        .unwrap_or(0);
    if tage > BOOTSTRAP_MAX_TAGE {
        CheckPunkt::hinw(
            "Bootstrap-Alter",
            format!("Inventar {tage} Tage alt — 'kalnor env bootstrap'"),
        )
    } else {
        CheckPunkt::ok("Bootstrap-Alter", format!("Inventar {tage} Tage alt"))
    }
}

/// CLI-Einstieg fuer `kalnor env check`.
pub fn ausfuehren(json_out: bool, env_dir_override: Option<&Path>) -> Result<i32, Fehler> {
    let home = home_dir()?;
    let env_dir = finde_env_dir(env_dir_override)?;
    let repo = repo_root_fuer(&env_dir);
    let konfig = konfig_verzeichnis();
    let check_konfig = check_konfig_lesen(&env_dir);
    let (aufbewahrung, baseline) = pruefe_claude_settings(&home);
    let punkte = vec![
        pruefe_profil(konfig.as_deref(), &home),
        pruefe_anweisung(&env_dir, &home),
        pruefe_hooks(&home),
        aufbewahrung,
        baseline,
        pruefe_mcp_sperren(&home),
        pruefe_skills(&env_dir, &home),
        pruefe_git_zugriff(&repo, &home),
        pruefe_default_branch(&repo, check_konfig.resolver_host.as_deref()),
        pruefe_resolver(konfig.as_deref(), &home, &check_konfig),
        pruefe_bootstrap_alter(konfig.as_deref(), &home),
    ];
    report::ausgeben(json_out, &punkte)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_hook_erkennung_greift_fuer_alle_clients() {
        assert!(!handler_ist_nativ(
            &serde_json::json!({"command": "sh", "args": ["hook", "flush"]}),
            "flush"
        ));
        assert!(!handler_ist_nativ(
            &serde_json::json!({"command": "/bin/sh", "args": []}),
            "flush"
        ));
        let t = tempfile::tempdir().unwrap();
        let fake = t.path().join("kalnor");
        fs::write(&fake, "x").unwrap();
        assert!(handler_ist_nativ(
            &serde_json::json!({"command": fake.to_string_lossy(), "args": ["hook", "flush"]}),
            "flush"
        ));
        assert!(handler_ist_nativ(
            &serde_json::json!({"command": format!("{} hook secrets-guard", fake.display())}),
            "secrets-guard"
        ));
    }

    #[test]
    fn anweisung_check_meldet_abweichung() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let env_dir = t.path().join("env");
        fs::create_dir_all(&env_dir).unwrap();
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::write(env_dir.join("AGENTS.md"), "A").unwrap();
        fs::write(home.join(".claude/CLAUDE.md"), "B").unwrap();
        let res = pruefe_anweisung(&env_dir, &home);
        assert_eq!(res.status, CheckStatus::Fehlt);

        fs::write(home.join(".claude/CLAUDE.md"), "A").unwrap();
        let res = pruefe_anweisung(&env_dir, &home);
        assert_eq!(res.status, CheckStatus::Ok);
    }

    #[test]
    fn check_konfig_liest_optionale_felder_und_ignoriert_ungueltige() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(check_konfig_lesen(t.path()), CheckKonfig::default());
        assert_eq!(
            pruefe_default_branch(t.path(), None).status,
            CheckStatus::Ok
        );

        fs::write(
            t.path().join("check.v1.json"),
            r#"{"version":1,"resolver_host":"git.example.invalid","resolver_ip":"192.0.2.53"}"#,
        )
        .unwrap();
        assert_eq!(
            check_konfig_lesen(t.path()),
            CheckKonfig {
                resolver_host: Some("git.example.invalid".to_owned()),
                resolver_ip: Some("192.0.2.53".to_owned()),
            }
        );

        fs::write(
            t.path().join("check.v1.json"),
            r#"{"version":1,"resolver_host":"bad host","resolver_ip":"not-an-ip"}"#,
        )
        .unwrap();
        assert_eq!(check_konfig_lesen(t.path()), CheckKonfig::default());
    }
}
