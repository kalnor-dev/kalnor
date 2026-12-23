//! CLI des Assistenten fuer das Schreiben (P3, P6): `settings adopt|optimize|apply|history|undo` und die
//! Startliste fuer `local add`. Jede Aenderung laeuft als Plan: Vorschau, Bestaetigung, Schreiben.

use std::io::{BufRead, IsTerminal, Write};

use serde_json::{Value, json};

use super::optimieren::Ziel;
use super::plan::{self, Optimiert, Plan};
use super::schreiber::{self, Absicht, Kat, Uebernommen};
use crate::cli::{
    SettingsApplyArgs, SettingsHistoryArgs, SettingsHistoryBefehl, SettingsOptimizeArgs,
    SettingsPlanArgs, SettingsUndoArgs,
};
use crate::fehler::Fehler;
use crate::konfig;
use crate::lokal::Server;
use crate::terminal::{json_zeile, terminal_sicher_zeile as sicher};

fn bedienung(t: impl Into<String>) -> Fehler {
    Fehler::Bedienung(t.into())
}

/// Ohne Terminal und ohne `--yes` (oder `--json`) endet der Befehl mit Exit 2, bevor er etwas
/// rechnet oder ablegt.
fn bestaetigung_pruefen(befehl: &str, yes: bool, json: bool) -> Result<(), Fehler> {
    if yes || json || std::io::stdin().is_terminal() {
        return Ok(());
    }
    Err(bedienung(format!(
        "{befehl}: ohne Terminal braucht der Befehl --yes (übernehmen) oder --json (nur den Plan ausgeben)"
    )))
}

fn frage_ja() -> bool {
    print!("Übernehmen? [j/N] ");
    let _ = std::io::stdout().flush();
    let mut zeile = String::new();
    if std::io::stdin().lock().read_line(&mut zeile).is_err() {
        return false;
    }
    matches!(
        zeile.trim().to_lowercase().as_str(),
        "j" | "ja" | "y" | "yes"
    )
}

fn ergebnis_text(u: &Uebernommen) -> String {
    if u.keine_aenderung {
        return "keine Änderung: die Datei bleibt unverändert, nichts im Verlauf.".to_owned();
    }
    let mut t = format!(
        "übernommen: {} ({} Eintrag{}); ein laufender verwalteter Server bekommt die neuen Werte erst beim nächsten Start. Zurücknehmen: kalnor settings undo {}",
        u.change_id,
        u.felder.len(),
        if u.felder.len() == 1 { "" } else { "e" },
        u.change_id
    );
    if u.followup_failed {
        t = format!(
            "Übernommen, Nachbereitung fehlgeschlagen; wird beim nächsten Zugriff nachgeholt. ({})",
            u.change_id
        );
    }
    t
}

/// Zeigt den Plan, fragt (ausser mit `--yes`) und uebernimmt genau diesen Plan.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn die Uebernahme des Plans im Schreiber fehlschlaegt.
pub fn plan_uebernehmen(plan: &Plan, yes: bool) -> Result<i32, Fehler> {
    print!("{}", plan.text());
    if !yes && !frage_ja() {
        println!(
            "Abgebrochen, nichts geändert. Plan {} bleibt 60 Minuten gültig.",
            plan.plan_id
        );
        return Ok(1);
    }
    let u = schreiber::aendern(Absicht::Plan {
        plan_id: plan.plan_id.clone(),
        plan_sha256: Some(plan.plan_sha256.clone()),
    })?;
    println!("{}", ergebnis_text(&u));
    Ok(0)
}

/// `local add` ohne Serverliste: Plan `adopt` mit dem neuen Server, Vorschau, Bestaetigung (E4).
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn kein Terminal vorhanden ist (ohne `--yes`), die Planerstellung
/// oder die Uebernahme fehlschlaegt.
pub fn startliste_anlegen(server: Server, yes: bool) -> Result<i32, Fehler> {
    bestaetigung_pruefen("local add", yes, false)?;
    let plan = plan::planen_adopt(Some(server))?;
    plan_uebernehmen(&plan, yes)
}

/// `settings adopt`.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn die Bestaetigungspruefung, die Planerstellung, die
/// JSON-Ausgabe oder die Uebernahme fehlschlaegt.
pub fn adopt(args: &SettingsPlanArgs) -> Result<i32, Fehler> {
    bestaetigung_pruefen("settings adopt", args.yes, args.json)?;
    let plan = plan::planen_adopt(None)?;
    if args.json {
        println!("{}", json_zeile(&plan.ansicht())?);
        return Ok(0);
    }
    plan_uebernehmen(&plan, args.yes)
}

/// `settings optimize --server NAME [--target ...]`: Empfehlung als Plan mit Vorschau. Ist nichts
/// zu aendern oder der Server nicht bewertbar, gibt es keinen Plan und der Befehl endet mit 0.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn das Ziel ungueltig ist, kein Terminal ohne `--yes`/`--json`
/// vorliegt oder Planerstellung, JSON-Ausgabe bzw. Uebernahme fehlschlagen.
pub fn optimize(args: &SettingsOptimizeArgs) -> Result<i32, Fehler> {
    bestaetigung_pruefen("settings optimize", args.yes, args.json)?;
    let ziel = Ziel::parse(&args.target).ok_or_else(|| bedienung("settings optimize: --target"))?;
    match plan::planen_optimize(&args.server, ziel)? {
        Optimiert::Keine(k) => {
            if args.json {
                println!("{}", json_zeile(&k.ansicht())?);
            } else {
                print!("{}", k.text());
            }
            Ok(0)
        }
        Optimiert::Plan(p) => {
            if args.json {
                println!("{}", json_zeile(&p.ansicht())?);
                return Ok(0);
            }
            plan_uebernehmen(&p, args.yes)
        }
    }
}

/// `settings undo`.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn die Bestaetigungspruefung, die Planerstellung, die
/// JSON-Ausgabe oder die Uebernahme fehlschlaegt.
pub fn undo(args: &SettingsUndoArgs) -> Result<i32, Fehler> {
    bestaetigung_pruefen("settings undo", args.yes, args.json)?;
    let plan = plan::planen_undo(args.change_id.as_deref())?;
    if args.json {
        println!("{}", json_zeile(&plan.ansicht())?);
        return Ok(0);
    }
    plan_uebernehmen(&plan, args.yes)
}

/// `settings apply PLAN_ID`.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn der Plan nicht ladbar, abgelaufen oder per `--sha256`
/// abweichend ist, oder wenn Uebernahme bzw. JSON-Ausgabe fehlschlagen.
pub fn apply(args: &SettingsApplyArgs) -> Result<i32, Fehler> {
    bestaetigung_pruefen("settings apply", args.yes, args.json)?;
    let daten = konfig::daten_verzeichnis_lesend()?;
    let plan = plan::laden(&daten, &args.plan_id)?;
    if plan.abgelaufen(schreiber::jetzt()) {
        return Err(schreiber::fehler(Kat::PlanExpired, args.plan_id.clone()).into());
    }
    if args.json && !args.yes {
        println!("{}", json_zeile(&plan.ansicht())?);
        return Ok(0);
    }
    if let Some(h) = &args.sha256
        && *h != plan.plan_sha256
    {
        return Err(schreiber::fehler(Kat::PlanMismatch, args.plan_id.clone()).into());
    }
    if args.json {
        let u = schreiber::aendern(Absicht::Plan {
            plan_id: plan.plan_id.clone(),
            plan_sha256: args.sha256.clone().or(Some(plan.plan_sha256.clone())),
        })?;
        println!("{}", json_zeile(&uebernommen_json(&u))?);
        return Ok(0);
    }
    plan_uebernehmen(&plan, args.yes)
}

/// Antwort von `apply`: `{change_id, followup}` (wie `POST /api/settings/plans/{id}/apply`).
#[must_use]
pub fn uebernommen_json(u: &Uebernommen) -> Value {
    json!({
        "change_id": if u.keine_aenderung { Value::Null } else { json!(u.change_id) },
        "no_change": u.keine_aenderung,
        "followup": if u.followup_failed { "failed" } else { "ok" },
    })
}

fn art_text(zeile: &Value) -> String {
    match zeile["kind"].as_str().unwrap_or_default() {
        "adopt" => "Erkannte Server eingetragen".to_owned(),
        "optimize" => "Optimieren".to_owned(),
        "undo" => format!(
            "Zurückgenommen ({})",
            zeile["undoes"].as_str().unwrap_or("?")
        ),
        _ => "Direkt geändert".to_owned(),
    }
}

fn zeit_text(ts: &str) -> String {
    // 2026-11-14T14:43:10Z -> 14.11. 14:43
    match (ts.get(5..7), ts.get(8..10), ts.get(11..16)) {
        (Some(m), Some(t), Some(z)) => format!("{t}.{m}. {z}"),
        _ => ts.to_owned(),
    }
}

/// `settings history [show CHANGE_ID]`.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn das Datenverzeichnis nicht lesbar ist, ein Eintrag fehlt
/// oder die JSON-Serialisierung fehlschlaegt.
pub fn history(args: &SettingsHistoryArgs) -> Result<i32, Fehler> {
    let daten = konfig::daten_verzeichnis_lesend()?;
    if let Some(SettingsHistoryBefehl::Show(zeigen)) = &args.befehl {
        let j = schreiber::verlauf_zeigen(&daten, &zeigen.change_id)?;
        if zeigen.json || args.json {
            println!("{}", json_zeile(&j)?);
            return Ok(0);
        }
        println!(
            "{}  {}  {}  {}",
            j["change_id"].as_str().unwrap_or_default(),
            zeit_text(j["ts"].as_str().unwrap_or_default()),
            j["origin"].as_str().unwrap_or_default(),
            art_text(&j)
        );
        for c in j["changes"].as_array().into_iter().flatten() {
            let ziel = match c["field"].as_str() {
                Some(f) => format!("{}.{f}", c["server"].as_str().unwrap_or_default()),
                None => c["server"].as_str().unwrap_or_default().to_owned(),
            };
            let zeige = |w: &Value| match w {
                Value::Null => "–".to_owned(),
                Value::String(s) => s.clone(),
                andere => andere.to_string(),
            };
            println!(
                "  {:<8} {}: {} -> {}",
                c["op"].as_str().unwrap_or_default(),
                sicher(&ziel),
                sicher(&zeige(&c["old"])),
                sicher(&zeige(&c["new"]))
            );
        }
        return Ok(0);
    }
    let j = schreiber::verlauf_json(&daten);
    if args.json {
        println!("{}", json_zeile(&j)?);
        return Ok(0);
    }
    let zeilen = j["history"].as_array().cloned().unwrap_or_default();
    if zeilen.is_empty() {
        println!("Noch keine Änderungen.");
    }
    for z in &zeilen {
        let felder: Vec<&str> = z["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let mut zeile = format!(
            "{}  {}  {:<4} {:<32} {}",
            z["change_id"].as_str().unwrap_or_default(),
            zeit_text(z["ts"].as_str().unwrap_or_default()),
            z["origin"].as_str().unwrap_or_default(),
            art_text(z),
            sicher(&felder.join(", "))
        );
        match z["reason"].as_str() {
            Some("backup_pruned") => {
                zeile.push_str("  [Sicherung entfernt, nicht mehr zurücknehmbar]")
            }
            Some("recovered_unknown") => {
                zeile.push_str("  [nach Absturz nachgetragen, nicht zurücknehmbar]")
            }
            _ => {}
        }
        println!("{zeile}");
    }
    Ok(0)
}
