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
        None => CheckPunkt::fehlt(
            "Maschinenprofil",
            "Profil fehlt, ist unlesbar oder ungueltig",
        ),
    }];

    let registry = finde_env_dir(env_dir)
        .ok()
        .and_then(|ordner| lies_json(&ordner.join("environment.json")).map(|wert| (ordner, wert)));
    if let Some((env_dir, registry)) = registry {
        punkte.push(CheckPunkt::ok(
            "Registry",
            "lokales environment.json ist ein JSON-Objekt",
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
            "environment.json fehlt, ist unlesbar oder ungueltig",
        ));
        for name in ["Globale Anweisung", "Skill-Verlinkung", GIT_REGELN] {
            punkte.push(CheckPunkt::offen(
                name,
                "Registry-Umgebung nicht verifiziert",
            ));
        }
    }

    let (aufbewahrung, baseline, statusline) = pruefe_claude_settings(&home);
    for (name, zustand) in hooks_reg::pruefe_session_start(&home) {
        punkte.push(match zustand {
            Ok(()) => CheckPunkt::ok(name, "Lokaler Handler und Binary-Pfad geprueft"),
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
            "Live-Ausfuehrung, PreToolUse, Flush und agy nicht validiert",
        ),
        CheckPunkt::offen(
            "MCP-Sperren",
            "Effektive Client-Freigaben und Projekt-Sperren nicht validiert",
        ),
        CheckPunkt::offen(
            "MCP-Live-Zugriff",
            "Clients und Server werden nicht gestartet",
        ),
        CheckPunkt::offen(
            "Git-Zugriff",
            "Authentisierter Remote-Zugriff nicht geprueft",
        ),
        CheckPunkt::offen("Default-Branch", "Remote-HEAD nicht geprueft"),
        CheckPunkt::offen("Resolver", "DNS-Aufloesung nicht geprueft"),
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
        return CheckPunkt::fehlt(
            NAME,
            "env/AGENTS.md fehlt oder ist nicht vertrauenswuerdig lesbar",
        );
    };
    if quelle.trim().is_empty() {
        return CheckPunkt::fehlt(NAME, "env/AGENTS.md ist leer");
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
            "Claude, Codex und agy haben identische lokale Regeldateien",
        )
    } else {
        CheckPunkt::fehlt(
            NAME,
            format!(
                "fehlt, weicht ab oder ist unlesbar: {}",
                abweichend.join(", ")
            ),
        )
    }
}

fn pruefe_skills(env_dir: &Path, home: &Path) -> CheckPunkt {
    const NAME: &str = "Skill-Verlinkung";
    match skills::pruefe_links(env_dir, home) {
        Ok((_, 0)) => CheckPunkt::fehlt(NAME, "Keine erwarteten Skill-Links"),
        Ok((korrekt, erwartet)) if korrekt == erwartet => CheckPunkt::ok(
            NAME,
            format!("{korrekt} lokale Junctions zeigen auf ihre Skill-Quellen"),
        ),
        Ok((korrekt, erwartet)) => CheckPunkt::fehlt(
            NAME,
            format!("{korrekt} von {erwartet} lokalen Junctions korrekt"),
        ),
        Err(_) => CheckPunkt::fehlt(
            NAME,
            "Skill-Quellen oder Client-Pfade nicht vertrauenswuerdig lesbar",
        ),
    }
}

fn pruefe_claude_settings(home: &Path) -> (CheckPunkt, CheckPunkt, CheckPunkt) {
    const LOG: &str = "Log-Aufbewahrung";
    const BASELINE: &str = "Claude-Baseline";
    const STATUSLINE: &str = "Claude-Statusline";
    if std::env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|wert| !wert.is_empty()) {
        let grund = "Abweichendes CLAUDE_CONFIG_DIR wird nicht geprueft";
        return (
            CheckPunkt::offen(LOG, grund),
            CheckPunkt::offen(BASELINE, grund),
            CheckPunkt::hinw(STATUSLINE, grund),
        );
    }
    let Some(settings) = lies_json(&home.join(".claude/settings.json")) else {
        let grund = "settings.json fehlt, ist unlesbar oder ungueltig";
        return (
            CheckPunkt::fehlt(LOG, grund),
            CheckPunkt::fehlt(BASELINE, grund),
            CheckPunkt::hinw(STATUSLINE, grund),
        );
    };
    let tage = match settings["cleanupPeriodDays"].as_u64() {
        None | Some(0) => CheckPunkt::fehlt(LOG, "cleanupPeriodDays fehlt oder ist ungueltig"),
        Some(t) if t < 90 => CheckPunkt::hinw(LOG, format!("lokal nur {t} Tage konfiguriert")),
        Some(t) => CheckPunkt::ok(LOG, format!("lokal {t} Tage konfiguriert")),
    };
    let basis = if settings["autoMemoryEnabled"].as_bool() == Some(false)
        && settings["env"]["CLAUDE_CODE_SUBAGENT_MODEL"].as_str() == Some("sonnet")
    {
        CheckPunkt::ok(
            BASELINE,
            "lokal Auto-Memory aus und Subagentenmodell sonnet konfiguriert",
        )
    } else {
        CheckPunkt::fehlt(
            BASELINE,
            "lokale Felder fuer Auto-Memory oder Subagentenmodell weichen ab",
        )
    };
    let statusline = match settings.get("statusLine") {
        None => CheckPunkt::hinw(STATUSLINE, "Kein lokaler Eintrag"),
        Some(line) => match (line["type"].as_str(), line["command"].as_str()) {
            (Some("command"), Some("kalnor statusline" | "kalnor.exe statusline")) => {
                CheckPunkt::ok(STATUSLINE, "Kalnor-Kommando lokal eingetragen")
            }
            (Some("command"), Some(command)) if !command.trim().is_empty() => {
                CheckPunkt::hinw(STATUSLINE, "Abweichendes lokales Kommando")
            }
            _ => CheckPunkt::hinw(STATUSLINE, "Ungueltiger lokaler Eintrag"),
        },
    };
    (tage, basis, statusline)
}

fn pruefe_inventar(profil: Option<&str>) -> CheckPunkt {
    const NAME: &str = "Bootstrap-Alter";
    let Some(profil) = profil else {
        return CheckPunkt::offen(NAME, "Maschinenprofil unbekannt");
    };
    let Ok(host) = winsafe::GetComputerName() else {
        return CheckPunkt::offen(NAME, "Hostname unbekannt");
    };
    let Ok(daten) = daten_verzeichnis() else {
        return CheckPunkt::fehlt(NAME, "KALNOR_DATA nicht verwendbar");
    };
    let name = inventory::inventar_dateiname(profil, &host);
    let Some(inventar) = lies_json(&daten.join("inventory").join(format!("{name}.json"))) else {
        return CheckPunkt::fehlt(NAME, "Lokales Inventar fehlt, ist unlesbar oder ungueltig");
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
            "Inventar passt nicht zu Maschine, Profil oder Plattform",
        );
    }
    let jetzt = OffsetDateTime::now_utc();
    let Some(zeit) = zeit.filter(|zeit| *zeit <= jetzt) else {
        return CheckPunkt::fehlt(NAME, "Inventar-Zeitstempel fehlt oder ist unplausibel");
    };
    let tage = (jetzt - zeit).whole_days();
    if tage > 7 {
        CheckPunkt::hinw(NAME, format!("lokales Inventar {tage} Tage alt"))
    } else {
        CheckPunkt::ok(NAME, format!("lokales Inventar {tage} Tage alt"))
    }
}
