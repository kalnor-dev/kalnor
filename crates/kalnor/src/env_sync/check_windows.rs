//! Lesende und lokal begrenzte Umgebungspruefung unter Windows.

#[path = "check_report.rs"]
mod report;

use std::path::Path;

use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::fehler::Fehler;
use crate::konfig::daten_verzeichnis;

use super::{
    finde_env_dir, git_identitaet, home_dir, hooks_reg, inventory, profil_lesen, registry_lesen,
    skills,
};
use report::CheckPunkt;

const REGELN: [&str; 3] = [".claude/CLAUDE.md", ".codex/AGENTS.md", ".gemini/AGENTS.md"];
const GIT_REGELN: &str = "Lokale Git-Identitaetsregeln";

pub(super) fn ausfuehren(json: bool, env_dir: Option<&Path>) -> Result<i32, Fehler> {
    let home = home_dir()?;
    let profil = profil_lesen().ok();
    let mut punkte = vec![match &profil {
        Some(profil) => CheckPunkt::ok("Maschinenprofil", profil),
        None => CheckPunkt::fehlt("Maschinenprofil", "Profile missing, unreadable, or invalid"),
    }];

    let registry = finde_env_dir(env_dir)
        .ok()
        .and_then(|ordner| lies_json(&ordner.join("environment.json")).map(|wert| (ordner, wert)));
    if let Some((env_dir, registry)) = registry {
        punkte.push(CheckPunkt::ok(
            "Registry",
            "local environment.json is a JSON object",
        ));
        punkte.push(pruefe_regeln(&env_dir, &home));
        punkte.push(pruefe_skills(&env_dir, &home));
        punkte.push(
            match git_identitaet::lokale_regeln_pruefen(&registry, &home) {
                Ok(anzahl) => CheckPunkt::ok(
                    GIT_REGELN,
                    format!("{anzahl} direkte includeIf-Eintraege in .gitconfig stimmen"),
                ),
                Err(grund) => CheckPunkt::fehlt(GIT_REGELN, grund),
            },
        );
    } else {
        punkte.push(CheckPunkt::fehlt(
            "Registry",
            "environment.json missing, unreadable, or invalid",
        ));
        for name in ["Globale Anweisung", "Skill-Verlinkung", GIT_REGELN] {
            punkte.push(CheckPunkt::offen(name, "Registry environment not verified"));
        }
    }

    let (aufbewahrung, baseline, statusline) = pruefe_claude_settings(&home);
    for (name, zustand) in hooks_reg::pruefe_session_start(&home) {
        punkte.push(match zustand {
            Ok(()) => CheckPunkt::ok(name, "Local handler and binary path verified"),
            Err(grund) => CheckPunkt::fehlt(name, grund),
        });
    }
    punkte.extend([
        aufbewahrung,
        baseline,
        statusline,
        pruefe_inventar(profil.as_deref()),
        CheckPunkt::offen(
            "Hooks (Claude/Codex/agy)",
            "Live execution, PreToolUse, Flush, and agy not validated",
        ),
        CheckPunkt::offen(
            "MCP-Sperren",
            "Effective client approvals and project denials not validated",
        ),
        CheckPunkt::offen("MCP-Live-Zugriff", "Clients and servers are not started"),
        CheckPunkt::offen("Git-Zugriff", "Authenticated remote access not checked"),
        CheckPunkt::offen("Default-Branch", "Remote HEAD not checked"),
        CheckPunkt::offen("Resolver", "DNS resolution not checked"),
    ]);

    report::ausgeben(json, &punkte)
}

fn lies_json(pfad: &Path) -> Option<Value> {
    let text = registry_lesen(pfad).ok()??;
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_object)
}

fn pruefe_regeln(env_dir: &Path, home: &Path) -> CheckPunkt {
    const NAME: &str = "Globale Anweisung";
    let Ok(Some(quelle)) = registry_lesen(&env_dir.join("AGENTS.md")) else {
        return CheckPunkt::fehlt(NAME, "env/AGENTS.md missing or not safely readable");
    };
    if quelle.trim().is_empty() {
        return CheckPunkt::fehlt(NAME, "env/AGENTS.md is empty");
    }
    let abweichend: Vec<_> = REGELN
        .iter()
        .filter(|ziel| {
            !registry_lesen(&home.join(ziel)).is_ok_and(|inhalt| inhalt.as_deref() == Some(&quelle))
        })
        .copied()
        .collect();
    if abweichend.is_empty() {
        CheckPunkt::ok(
            NAME,
            "Claude, Codex, and agy have identical local rule files",
        )
    } else {
        CheckPunkt::fehlt(
            NAME,
            format!(
                "missing, divergent, or unreadable: {}",
                abweichend.join(", ")
            ),
        )
    }
}

fn pruefe_skills(env_dir: &Path, home: &Path) -> CheckPunkt {
    const NAME: &str = "Skill-Verlinkung";
    match skills::pruefe_links(env_dir, home) {
        Ok((_, 0)) => CheckPunkt::fehlt(NAME, "No expected skill links"),
        Ok((korrekt, erwartet)) if korrekt == erwartet => CheckPunkt::ok(
            NAME,
            format!("{korrekt} local junctions point to their skill sources"),
        ),
        Ok((korrekt, erwartet)) => CheckPunkt::fehlt(
            NAME,
            format!("{korrekt} of {erwartet} local junctions valid"),
        ),
        Err(_) => CheckPunkt::fehlt(NAME, "Skill sources or client paths not safely readable"),
    }
}

fn pruefe_claude_settings(home: &Path) -> (CheckPunkt, CheckPunkt, CheckPunkt) {
    const LOG: &str = "Log-Aufbewahrung";
    const BASELINE: &str = "Claude-Baseline";
    const STATUSLINE: &str = "Claude-Statusline";
    if std::env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|wert| !wert.is_empty()) {
        let grund = "Custom CLAUDE_CONFIG_DIR is not checked";
        return (
            CheckPunkt::offen(LOG, grund),
            CheckPunkt::offen(BASELINE, grund),
            CheckPunkt::hinw(STATUSLINE, grund),
        );
    }
    let Some(settings) = lies_json(&home.join(".claude/settings.json")) else {
        let grund = "settings.json missing, unreadable, or invalid";
        return (
            CheckPunkt::fehlt(LOG, grund),
            CheckPunkt::fehlt(BASELINE, grund),
            CheckPunkt::hinw(STATUSLINE, grund),
        );
    };
    let tage = match settings["cleanupPeriodDays"].as_u64() {
        None | Some(0) => CheckPunkt::fehlt(LOG, "cleanupPeriodDays missing or invalid"),
        Some(t) if t < 90 => CheckPunkt::hinw(LOG, format!("only {t} days configured locally")),
        Some(t) => CheckPunkt::ok(LOG, format!("lokal {t} Tage konfiguriert")),
    };
    let basis = if settings["autoMemoryEnabled"].as_bool() == Some(false)
        && settings["env"]["CLAUDE_CODE_SUBAGENT_MODEL"].as_str() == Some("sonnet")
    {
        CheckPunkt::ok(
            BASELINE,
            "auto-memory off and subagent model sonnet configured locally",
        )
    } else {
        CheckPunkt::fehlt(
            BASELINE,
            "local auto-memory or subagent model fields differ",
        )
    };
    let statusline = match settings.get("statusLine") {
        None => CheckPunkt::hinw(STATUSLINE, "No local entry"),
        Some(line) => match (line["type"].as_str(), line["command"].as_str()) {
            (Some("command"), Some("kalnor statusline" | "kalnor.exe statusline")) => {
                CheckPunkt::ok(STATUSLINE, "Kalnor-Kommando lokal eingetragen")
            }
            (Some("command"), Some(command)) if !command.trim().is_empty() => {
                CheckPunkt::hinw(STATUSLINE, "Abweichendes lokales Kommando")
            }
            _ => CheckPunkt::hinw(STATUSLINE, "Invalid local entry"),
        },
    };
    (tage, basis, statusline)
}

fn pruefe_inventar(profil: Option<&str>) -> CheckPunkt {
    const NAME: &str = "Bootstrap-Alter";
    let Some(profil) = profil else {
        return CheckPunkt::offen(NAME, "Machine profile unknown");
    };
    let Ok(host) = winsafe::GetComputerName() else {
        return CheckPunkt::offen(NAME, "Hostname unknown");
    };
    let Ok(daten) = daten_verzeichnis() else {
        return CheckPunkt::fehlt(NAME, "KALNOR_DATA unusable");
    };
    let name = inventory::inventar_dateiname(profil, &host);
    let Some(inventar) = lies_json(&daten.join("inventory").join(format!("{name}.json"))) else {
        return CheckPunkt::fehlt(NAME, "Local inventory missing, unreadable, or invalid");
    };
    let maschine = &inventar["maschine"];
    let zeit = maschine["erfasst"]
        .as_str()
        .and_then(|text| OffsetDateTime::parse(text, &Rfc3339).ok());
    if maschine["host"].as_str() != Some(&host)
        || maschine["profil"].as_str() != Some(profil)
        || maschine["plattform"].as_str() != Some("windows")
    {
        return CheckPunkt::fehlt(
            NAME,
            "Inventory does not match machine, profile, or platform",
        );
    }
    let jetzt = OffsetDateTime::now_utc();
    let Some(zeit) = zeit.filter(|zeit| *zeit <= jetzt) else {
        return CheckPunkt::fehlt(NAME, "Inventory timestamp missing or implausible");
    };
    let tage = (jetzt - zeit).whole_days();
    if tage > 7 {
        CheckPunkt::hinw(NAME, format!("lokales Inventar {tage} Tage alt"))
    } else {
        CheckPunkt::ok(NAME, format!("lokales Inventar {tage} Tage alt"))
    }
}
