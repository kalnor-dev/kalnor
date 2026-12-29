//! Kontext-Hygiene, Arbeitsplan (`update_plan`), Hysterese-Pruning,
//! Disk-Spilling fuer grosse Werkzeugausgaben und zwei-stufige Verdichtung.
//!
//! Haelt lange Agent-Laeufe ohne externen Tokenizer deterministisch innerhalb
//! eines realistischen Kontextbudgets, bewahrt die KV-Cache-Stabilitaet durch
//! Hysterese (High-Watermark 75% -> Batch-Prune auf Low-Watermark 50%) und
//! lagert uebergrosse Shell-/MCP-Ausgaben geheimnisgefiltert auf Platte aus.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::werkzeug::{INHALT_GRENZE, MAX_LESE_ZEILEN, STANDARD_LESE_ZEILEN};

/// Hoechstzahl Schritte in einem `update_plan`-Aufruf.
pub const MAX_PLAN_SCHRITTE: usize = 16;
/// Name des internen Arbeitsplan-Werkzeugs.
pub const WERKZEUG_UPDATE_PLAN: &str = "update_plan";
/// Hoechstzahl Zeichen pro Schritttitel in `update_plan`.
pub const MAX_PLAN_TITEL_ZEICHEN: usize = 120;
/// Konservativer Fallback fuer das Kontextfenster, wenn das Profil keine Zahl nennt.
pub const STANDARD_KONTEXT_FENSTER_TOKENS: usize = 128_000;
/// Weiches Hygiene-Zielbudget in Tokens: verhindert, dass 1M-Modelle erst bei
/// 550k–750k Tokens aufgeraeumt werden.
pub const SOFT_KONTEXT_ZIEL_TOKENS: usize = 160_000;
/// Hoechstzahl automatischer Kompaktierungen pro Lauf.
pub const MAX_KOMPAKTIERUNGEN_PRO_LAUF: usize = 2;
/// Schwelle (Bytes), ab der Shell-/MCP-Ausgaben atomar auf Platte ausgelagert werden.
pub const SPILL_SCHWELLE_BYTES: usize = 8 * 1024;

/// High-Watermark fuer Tier-1-Hysterese-Pruning (Prozent des effektiven Budgets).
pub const PRUNE_HIGH_PROZENT: usize = 75;
/// Low-Watermark fuer Tier-1-Hysterese-Pruning (Ziel nach Batch-Prune).
pub const PRUNE_LOW_PROZENT: usize = 50;
/// Ausloeseschwelle fuer proaktive Tier-2-Kompaktierung nach Tier-1-Pruning.
const KOMPAKT_SCHWELLE_PROZENT: usize = 85;
const PRUNE_BEHALTE_LETZTE_RUNDEN: usize = 4;
const KOMPAKT_BEHALTE_LETZTE_RUNDEN: usize = 2;
const PRUNE_BYTE_SCHWELLE: usize = 1500;
const PRUNE_VORSCHAU_ZEICHEN: usize = 200;
const KOMPAKT_MIN_RUNDEN: usize = 6;
const HANDOFF_KOPF: &str = "[CONTEXT-HANDOFF";

const SPILL_KOPF_ZEILEN: usize = 15;
const SPILL_FEHLER_ZEILEN: usize = 15;
const SPILL_ENDE_ZEILEN: usize = 20;
const SPILL_ZEILE_MAX_ZEICHEN: usize = 240;

/// Effektives Kontextbudget fuer Hygiene-Schwellen: deckelt unrealistisch grosse
/// Roh-Kontextfenster (z. B. 1_000_000) auf [`SOFT_KONTEXT_ZIEL_TOKENS`], behaelt
/// kleinere Modellfenster unveraendert.
#[must_use]
pub fn effektives_hygiene_budget(kontext_fenster: usize) -> usize {
    kontext_fenster.clamp(1, SOFT_KONTEXT_ZIEL_TOKENS)
}

const ERLAUBTE_PLAN_STATI: &[&str] = &["pending", "in_progress", "done", "blocked"];

/// Ein einzelner Schritt des internen Arbeitsplans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanSchritt {
    /// Kurze Beschreibung des Arbeitsschritts.
    pub titel: String,
    /// Status (`pending`, `in_progress`, `done` oder `blocked`).
    pub status: String,
}

/// Aktueller Arbeitsplan eines Laufs (`update_plan`).
#[derive(Debug, Clone, Default)]
pub struct Arbeitsplan {
    /// Geordnete Schritte des aktuellen Plans.
    pub schritte: Vec<PlanSchritt>,
    /// Optionale kurze Arbeitsnotizen.
    pub notizen: Option<String>,
}

impl Arbeitsplan {
    /// Validiert und uebernimmt einen `update_plan`-Toolaufruf.
    ///
    /// # Errors
    ///
    /// Liefert eine Fehlermeldung, wenn `steps` fehlt, leer ist, die
    /// Schrittgrenze ueberschreitet oder Eintraege ungueltig sind.
    pub fn aktualisieren(&mut self, argumente: &Value) -> Result<String, String> {
        let Some(rohe_schritte) = argumente.get("steps").and_then(Value::as_array) else {
            return Err("steps must be a JSON array".to_owned());
        };
        if rohe_schritte.is_empty() {
            return Err("steps must not be empty".to_owned());
        }
        if rohe_schritte.len() > MAX_PLAN_SCHRITTE {
            return Err(format!("at most {MAX_PLAN_SCHRITTE} steps allowed"));
        }

        let mut schritte = Vec::with_capacity(rohe_schritte.len());
        for (idx, eintrag) in rohe_schritte.iter().enumerate() {
            let Some(obj) = eintrag.as_object() else {
                return Err(format!("steps[{idx}] must be a JSON object"));
            };
            let titel = obj
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if titel.is_empty() {
                return Err(format!("steps[{idx}].title must not be empty"));
            }
            if titel.chars().count() > MAX_PLAN_TITEL_ZEICHEN {
                return Err(format!(
                    "steps[{idx}].title exceeds {MAX_PLAN_TITEL_ZEICHEN} characters"
                ));
            }
            let status = obj
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !ERLAUBTE_PLAN_STATI.contains(&status) {
                return Err(format!(
                    "steps[{idx}].status '{status}' is invalid (allowed: pending, in_progress, done, blocked)"
                ));
            }
            schritte.push(PlanSchritt {
                titel: titel.to_owned(),
                status: status.to_owned(),
            });
        }

        let notizen = argumente
            .get("notes")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| kuerze_zeichen(s, 500));

        self.schritte = schritte;
        self.notizen = notizen;

        let erledigt = self.schritte.iter().filter(|s| s.status == "done").count();
        let gesamt = self.schritte.len();
        let mut ausgabe = format!("Plan updated ({erledigt}/{gesamt} done):");
        for (idx, s) in self.schritte.iter().enumerate() {
            ausgabe.push_str(&format!("\n{}. [{}] {}", idx + 1, s.status, s.titel));
        }
        if let Some(n) = &self.notizen {
            ausgabe.push_str(&format!("\nNotizen: {n}"));
        }
        Ok(ausgabe)
    }

    /// Formatiert den gespeicherten Plan fuer Handoffs oder leer `None`.
    pub fn formatiert(&self) -> Option<String> {
        if self.schritte.is_empty() {
            return None;
        }
        let erledigt = self.schritte.iter().filter(|s| s.status == "done").count();
        let gesamt = self.schritte.len();
        let mut zeilen = vec![format!("Plan ({erledigt}/{gesamt} done):")];
        for (idx, s) in self.schritte.iter().enumerate() {
            zeilen.push(format!("{}. [{}] {}", idx + 1, s.status, s.titel));
        }
        if let Some(n) = &self.notizen {
            zeilen.push(format!("Notizen: {n}"));
        }
        Some(zeilen.join("\n"))
    }
}

/// Konservative deterministische Token-Schaetzung ueber den Nachrichtenverlauf
/// (~3 JSON-Bytes pro Token, rein ganzzahlig).
pub fn schaetze_verlauf_tokens(nachrichten: &[Value]) -> usize {
    let mut gesamt_bytes = 0_usize;
    for m in nachrichten {
        gesamt_bytes = gesamt_bytes
            .saturating_add(16)
            .saturating_add(wert_bytes(m));
    }
    gesamt_bytes.div_ceil(3)
}

fn wert_bytes(wert: &Value) -> usize {
    match wert {
        Value::Null => 4,
        Value::Bool(b) => {
            if *b {
                4
            } else {
                5
            }
        }
        Value::Number(_) => 8,
        Value::String(s) => s.len().saturating_add(2),
        Value::Array(arr) => 2_usize.saturating_add(arr.iter().fold(0_usize, |acc, v| {
            acc.saturating_add(wert_bytes(v)).saturating_add(1)
        })),
        Value::Object(map) => 2_usize.saturating_add(map.iter().fold(0_usize, |acc, (k, v)| {
            acc.saturating_add(k.len())
                .saturating_add(4)
                .saturating_add(wert_bytes(v))
        })),
    }
}

/// Kuerzt UTF-8-sicher auf hoechstens `max_zeichen` Unicode-Skalarwerte.
pub fn kuerze_zeichen(text: &str, max_zeichen: usize) -> String {
    let mut ergebnis = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_zeichen {
            ergebnis.push_str("...");
            break;
        }
        ergebnis.push(ch);
    }
    ergebnis
}

fn assistenten_indizes(nachrichten: &[Value]) -> Vec<usize> {
    nachrichten
        .iter()
        .enumerate()
        .filter(|(_, m)| m.get("role").and_then(Value::as_str) == Some("assistant"))
        .map(|(i, _)| i)
        .collect()
}

/// Tier-1-Kontext-Hygiene mit Hysterese:
/// - Unterhalb des High-Watermarks ([`PRUNE_HIGH_PROZENT`], 75 % des effektiven Budgets)
///   geschieht **nichts** (0 Mutationen -> stabiler KV-Cache ueber viele Runden).
/// - Ab dem High-Watermark werden aeltere lange Werkzeugausgaben (`role == "tool"`)
///   in einem Batch von alt nach neu gekuerzt, bis das Low-Watermark
///   ([`PRUNE_LOW_PROZENT`], 50 %) erreicht ist oder alle kuerzbaren Nachrichten
///   vor den letzten 4 Assistenten-Runden verdichtet sind.
pub fn kuerze_alte_werkzeugausgaben(nachrichten: &mut [Value], kontext_fenster: usize) -> usize {
    let budget = effektives_hygiene_budget(kontext_fenster);
    let geschaetzt = schaetze_verlauf_tokens(nachrichten);
    if geschaetzt.saturating_mul(100) < budget.saturating_mul(PRUNE_HIGH_PROZENT) {
        return 0;
    }
    let runden = assistenten_indizes(nachrichten);
    if runden.len() <= PRUNE_BEHALTE_LETZTE_RUNDEN {
        return 0;
    }
    let geschuetzt_ab = runden[runden.len() - PRUNE_BEHALTE_LETZTE_RUNDEN];
    let letzter_user = nachrichten
        .iter()
        .rposition(|m| m.get("role").and_then(Value::as_str) == Some("user"));
    let low_watermark_tokens = budget.saturating_mul(PRUNE_LOW_PROZENT) / 100;

    let mut gekuerzt = 0_usize;
    for idx in 1..geschuetzt_ab {
        if Some(idx) == letzter_user {
            continue;
        }
        let m = &mut nachrichten[idx];
        if m.get("role").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        let Some(inhalt) = m.get("content").and_then(Value::as_str) else {
            continue;
        };
        if inhalt.len() <= PRUNE_BYTE_SCHWELLE
            || inhalt.contains("[... truncated by context hygiene:")
        {
            continue;
        }
        let vorschau = kuerze_zeichen(inhalt, PRUNE_VORSCHAU_ZEICHEN);
        let neu = format!(
            "{vorschau}\n[... truncated by context hygiene: originally {} bytes; reload if needed]",
            inhalt.len()
        );
        if let Some(obj) = m.as_object_mut() {
            obj.insert("content".to_owned(), Value::String(neu));
            gekuerzt += 1;
        }
        if schaetze_verlauf_tokens(nachrichten) <= low_watermark_tokens {
            break;
        }
    }
    gekuerzt
}

/// Prueft vor einer Anfrage, ob eine proaktive Tier-2-Kompaktierung noetig ist
/// (ab 85 % des effektiven Budgets nach Tier-1-Hysterese-Pruning und mindestens 6 Runden).
pub fn braucht_proaktive_kompaktierung(
    nachrichten: &[Value],
    kontext_fenster: usize,
    anzahl_kompaktierungen: usize,
) -> bool {
    if anzahl_kompaktierungen >= MAX_KOMPAKTIERUNGEN_PRO_LAUF {
        return false;
    }
    let runden = assistenten_indizes(nachrichten);
    if runden.len() < KOMPAKT_MIN_RUNDEN {
        return false;
    }
    let budget = effektives_hygiene_budget(kontext_fenster);
    let geschaetzt = schaetze_verlauf_tokens(nachrichten);
    geschaetzt.saturating_mul(100) >= budget.saturating_mul(KOMPAKT_SCHWELLE_PROZENT)
}

/// Tier-2-Kompaktierung: Ersetzt aeltere Nachrichten durch einen strukturierten
/// `[KONTEXT-HANDOFF nach Runde N]` und bewahrt `nachrichten[0]` (System-Prompt)
/// sowie die letzten 2 vollstaendigen Assistenten-Runden. Gibt `true` zurueck,
/// falls Nachrichten komprimiert oder gekuerzt wurden.
pub fn kompaktiere_verlauf(
    nachrichten: &mut Vec<Value>,
    urspruenglicher_auftrag: &str,
    plan: &Arbeitsplan,
    runde: usize,
    reaktiv: bool,
) -> bool {
    if nachrichten.len() <= 2 {
        return false;
    }
    let runden = assistenten_indizes(nachrichten);
    let behalte_runden = if reaktiv && runden.len() <= KOMPAKT_BEHALTE_LETZTE_RUNDEN {
        1
    } else {
        KOMPAKT_BEHALTE_LETZTE_RUNDEN
    };

    if runden.len() <= behalte_runden {
        // Bei sehr wenigen Runden und ContextLength zumindest vorhandene Tool-Outputs hart stutzen.
        return kuerze_alle_werkzeugausgaben_hart(nachrichten);
    }

    let schnitt = runden[runden.len() - behalte_runden];
    if schnitt <= 1 {
        return kuerze_alle_werkzeugausgaben_hart(nachrichten);
    }

    let system = nachrichten[0].clone();
    let behaltene_runde: Vec<Value> = nachrichten[schnitt..].to_vec();
    let handoff = baue_handoff_text(
        &nachrichten[1..schnitt],
        urspruenglicher_auftrag,
        plan,
        runde,
    );

    nachrichten.clear();
    nachrichten.push(system);
    nachrichten.push(json!({
        "role": "user",
        "content": handoff,
    }));
    nachrichten.extend(behaltene_runde);

    if reaktiv {
        // Reaktiv zusaetzlich uebergrosse Tool-Outputs im verbliebenen Fenster begrenzen,
        // falls eine einzelne juengste Ausgabe das Fenster gesprengt hat.
        kuerze_alle_werkzeugausgaben_hart(nachrichten);
    }
    true
}

fn kuerze_alle_werkzeugausgaben_hart(nachrichten: &mut [Value]) -> bool {
    let mut geaendert = false;
    for m in nachrichten.iter_mut() {
        if m.get("role").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        let Some(inhalt) = m.get("content").and_then(Value::as_str) else {
            continue;
        };
        if inhalt.len() <= 600 {
            continue;
        }
        let vorschau = kuerze_zeichen(inhalt, PRUNE_VORSCHAU_ZEICHEN);
        let neu = format!(
            "{vorschau}\n[... hard-truncated on ContextLength: originally {} bytes]",
            inhalt.len()
        );
        if let Some(obj) = m.as_object_mut() {
            obj.insert("content".to_owned(), Value::String(neu));
            geaendert = true;
        }
    }
    geaendert
}

fn baue_handoff_text(
    aeltere_nachrichten: &[Value],
    urspruenglicher_auftrag: &str,
    plan: &Arbeitsplan,
    runde: usize,
) -> String {
    let mut geaenderte_dateien = BTreeSet::new();
    let mut gelesene_dateien = BTreeSet::new();
    let mut letzte_aktionen = Vec::new();

    // Bereits vorhandene Handoffs aus frueheren Kompaktierungen uebernehmen,
    // damit kumulierte Aenderungen nicht verloren gehen.
    for m in aeltere_nachrichten {
        if m.get("role").and_then(Value::as_str) == Some("user")
            && let Some(text) = m.get("content").and_then(Value::as_str)
            && text.starts_with(HANDOFF_KOPF)
        {
            uebernehme_vorige_handoff_dateien(text, &mut geaenderte_dateien);
        }
    }

    let aufrufe = sammle_tool_aufrufe(aeltere_nachrichten);
    werte_tool_ergebnisse_aus(
        aeltere_nachrichten,
        &aufrufe,
        &mut geaenderte_dateien,
        &mut gelesene_dateien,
        &mut letzte_aktionen,
    );

    let auftrag_kurz = kuerze_zeichen(urspruenglicher_auftrag.trim(), 1200);
    let mut teile = vec![format!("{HANDOFF_KOPF} after turn {runde}]")];
    teile.push(format!("Original task:\n{auftrag_kurz}"));

    if let Some(plan_text) = plan.formatiert() {
        teile.push(plan_text);
    }
    if !geaenderte_dateien.is_empty() {
        let liste = geaenderte_dateien
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ");
        teile.push(format!("Modified files: {liste}"));
    }
    if !gelesene_dateien.is_empty() {
        let liste = gelesene_dateien
            .into_iter()
            .take(12)
            .collect::<Vec<_>>()
            .join(", ");
        teile.push(format!("Previously read files: {liste}"));
    }
    if !letzte_aktionen.is_empty() {
        let ab = letzte_aktionen.len().saturating_sub(5);
        teile.push(format!(
            "Key recent commands/errors:\n{}",
            letzte_aktionen[ab..].join("\n")
        ));
    }
    teile.push("Continue working purposefully from the current state.".to_owned());
    teile.join("\n\n")
}

/// Tool-Call-ID -> `(tool_name, target_info)` aus Assistenten-Nachrichten abbilden.
fn sammle_tool_aufrufe(aeltere_nachrichten: &[Value]) -> HashMap<String, (String, String)> {
    let mut aufrufe: HashMap<String, (String, String)> = HashMap::new();
    for m in aeltere_nachrichten {
        if m.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(calls) = m.get("tool_calls").and_then(Value::as_array) else {
            continue;
        };
        for call in calls {
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let func = call.get("function");
            let name = func
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let args_roh = func
                .and_then(|f| f.get("arguments"))
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let args: Value = serde_json::from_str(args_roh).unwrap_or(Value::Null);
            let ziel = if name == "execute_command" {
                args.get("command")
                    .and_then(Value::as_str)
                    .map(|c| kuerze_zeichen(c, 80))
                    .unwrap_or_default()
            } else {
                args.get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            if !id.is_empty() && !name.is_empty() {
                aufrufe.insert(id, (name, ziel));
            }
        }
    }
    aufrufe
}

fn werte_tool_ergebnisse_aus(
    aeltere_nachrichten: &[Value],
    aufrufe: &HashMap<String, (String, String)>,
    geaenderte_dateien: &mut BTreeSet<String>,
    gelesene_dateien: &mut BTreeSet<String>,
    letzte_aktionen: &mut Vec<String>,
) {
    for m in aeltere_nachrichten {
        if m.get("role").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        let call_id = m
            .get("tool_call_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let ergebnis_roh = m.get("content").and_then(Value::as_str).unwrap_or("");
        let ist_fehler = m.get("is_error").and_then(Value::as_bool) == Some(true)
            || ergebnis_roh.starts_with("Error:")
            || ergebnis_roh.starts_with("Fehler:");

        if let Some((name, ziel)) = aufrufe.get(call_id) {
            if !ist_fehler && (name == "write_file" || name == "replace_file") && !ziel.is_empty() {
                geaenderte_dateien.insert(ziel.clone());
            } else if !ist_fehler && name == "read_file" && !ziel.is_empty() {
                gelesene_dateien.insert(ziel.clone());
            }
            if name == "execute_command" || ist_fehler {
                let erste_zeile = ergebnis_roh.lines().next().unwrap_or("").trim();
                let status = if ist_fehler { "ERROR" } else { "OK" };
                let eintrag = format!(
                    "- {name}({ziel}) [{status}]: {}",
                    kuerze_zeichen(erste_zeile, 100)
                );
                letzte_aktionen.push(eintrag);
            }
        }
    }
}

fn uebernehme_vorige_handoff_dateien(text: &str, ziel: &mut BTreeSet<String>) {
    for zeile in text.lines() {
        if let Some(rest) = zeile.strip_prefix("Modified files:") {
            for pfad in rest.split(',') {
                let sauber = pfad.trim();
                if !sauber.is_empty() {
                    ziel.insert(sauber.to_owned());
                }
            }
        }
    }
}

/// Ueberwacht den Lauf auf Festfahren (wiederholte identische Fehlversuche,
/// reine Fehlerrunden oder unveraendertes erneutes Schreiben derselben Datei)
/// und erzeugt bei Bedarf einmalige/gezielte Harness-Hinweise.
#[derive(Debug, Default)]
pub struct FestfahrWaechter {
    letzter_fehler_schluessel: Option<(String, String, String)>,
    identische_fehler_serie: usize,
    aufeinanderfolgende_fehler_runden: usize,
    letzte_schreib_hashes: HashMap<String, (usize, u64)>,
}

fn fnv1a_64(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn normalisiere_schreibpfad(pfad: &str) -> String {
    let mut s = pfad.trim();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s.replace('\\', "/")
}

impl FestfahrWaechter {
    /// Meldet alle Werkzeug-Ergebnisse einer abgeschlossenen Runde und liefert
    /// optional einen korrigierenden `[HARNESS-HINWEIS: ...]`-Text.
    pub fn runde_auswerten(&mut self, aufrufe: &[(&str, &Value, Option<&str>)]) -> Option<String> {
        if aufrufe.is_empty() {
            self.aufeinanderfolgende_fehler_runden = 0;
            self.letzter_fehler_schluessel = None;
            self.identische_fehler_serie = 0;
            return None;
        }

        let mut alle_fehlerhaft = true;
        let mut doppelter_fehler_erkannt = false;
        let mut doppeltes_schreiben: Option<String> = None;

        for &(name, argumente, fehler_opt) in aufrufe {
            if let Some(fehler) = fehler_opt {
                let kanonisch = kanonische_argumente(argumente);
                let fehler_prefix = kuerze_zeichen(fehler.trim(), 120);
                let schluessel = (name.to_owned(), kanonisch, fehler_prefix);
                if self.letzter_fehler_schluessel.as_ref() == Some(&schluessel) {
                    self.identische_fehler_serie += 1;
                    if self.identische_fehler_serie >= 2 {
                        doppelter_fehler_erkannt = true;
                    }
                } else {
                    self.letzter_fehler_schluessel = Some(schluessel);
                    self.identische_fehler_serie = 1;
                }
            } else {
                alle_fehlerhaft = false;
                self.letzter_fehler_schluessel = None;
                self.identische_fehler_serie = 0;
                if name == "write_file"
                    && let (Some(pfad), Some(inhalt)) = (
                        argumente.get("path").and_then(Value::as_str),
                        argumente.get("content").and_then(Value::as_str),
                    )
                {
                    let norm = normalisiere_schreibpfad(pfad);
                    let signatur = (inhalt.len(), fnv1a_64(inhalt));
                    if self.letzte_schreib_hashes.get(&norm) == Some(&signatur) {
                        doppeltes_schreiben = Some(norm);
                    } else {
                        if self.letzte_schreib_hashes.len() >= 128 {
                            self.letzte_schreib_hashes.clear();
                        }
                        self.letzte_schreib_hashes.insert(norm, signatur);
                    }
                } else if name == "replace_file"
                    && let Some(pfad) = argumente.get("path").and_then(Value::as_str)
                {
                    self.letzte_schreib_hashes
                        .remove(&normalisiere_schreibpfad(pfad));
                }
            }
        }

        if alle_fehlerhaft {
            self.aufeinanderfolgende_fehler_runden += 1;
        } else {
            self.aufeinanderfolgende_fehler_runden = 0;
        }

        if doppelter_fehler_erkannt {
            self.identische_fehler_serie = 0;
            self.letzter_fehler_schluessel = None;
            self.aufeinanderfolgende_fehler_runden = 0;
            return Some(
                "[HARNESS NOTE: Repeated identical failure detected. Do not retry the same call unchanged: inspect exact lines with read_file(line_numbers=true) or find_files, change your approach, or use update_plan to re-plan.]".to_owned(),
            );
        }
        if self.aufeinanderfolgende_fehler_runden >= 3 {
            self.aufeinanderfolgende_fehler_runden = 0;
            self.identische_fehler_serie = 0;
            self.letzter_fehler_schluessel = None;
            return Some(
                "[HARNESS NOTE: Three consecutive turns failed completely. Pause and carefully re-read the error messages and relevant files before taking the next step.]".to_owned(),
            );
        }
        if let Some(pfad) = doppeltes_schreiben {
            return Some(format!(
                "[HARNESS NOTE: Identical content was written to '{pfad}' again. Do not rewrite unchanged files; proceed with the remaining tasks or finish.]"
            ));
        }
        None
    }
}

fn kanonische_argumente(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut sortiert = BTreeMap::new();
            for (k, val) in map {
                sortiert.insert(k.as_str(), kanonische_argumente(val));
            }
            let teile: Vec<String> = sortiert
                .into_iter()
                .map(|(k, s)| format!("{k}:{s}"))
                .collect();
            format!("{{{}}}", teile.join(","))
        }
        Value::Array(arr) => {
            let teile: Vec<String> = arr.iter().map(kanonische_argumente).collect();
            format!("[{}]", teile.join(","))
        }
        other => other.to_string(),
    }
}

/// Lauf-Temp-Speicher fuer ausgelagerte grosse Werkzeugausgaben (`execute_command`, MCP).
///
/// Schreibt vollstaendige (vorher geheimnisgefilterte!) Ausgaben ab [`SPILL_SCHWELLE_BYTES`]
/// atomar mit Modus `0600` in einen laufspezifischen `0700`-Ordner und erlaubt gezieltes
/// Nachlesen ausschliesslich fuer die in diesem Lauf registrierten Dateien ueber `read_file`.
#[derive(Debug, Clone)]
pub struct SpillSpeicher {
    ordner: PathBuf,
    zaehler: usize,
    dateien: HashMap<String, PathBuf>,
}

impl SpillSpeicher {
    /// Erzeugt einen neuen Spill-Speicher fuer den angegebenen Lauf-Temp-Ordner.
    /// Der Ordner wird erst beim ersten Auslagern angelegt.
    #[must_use]
    pub fn neu(ordner: PathBuf) -> Self {
        Self {
            ordner,
            zaehler: 0,
            dateien: HashMap::new(),
        }
    }

    /// Lagert `ausgabe` atomar (0600, vorher geheimnisgefiltert) aus, sobald sie
    /// [`SPILL_SCHWELLE_BYTES`] ueberschreitet, und liefert eine kompakte Summary samt
    /// exaktem Dateipfad und Zeilenanzahl fuer `read_file`.
    /// Bei `<= SPILL_SCHWELLE_BYTES` bleibt die Ausgabe unveraendert (`None`).
    pub fn verarbeite_ausgabe(
        &mut self,
        werkzeug_name: &str,
        ausgabe: &str,
        exit_code: Option<i64>,
    ) -> Option<String> {
        if ausgabe.len() <= SPILL_SCHWELLE_BYTES {
            return None;
        }
        // Geheimnisse IMMER vor dem Schreiben auf Platte entfernen.
        let gefiltert = kalnor_security::filtern(ausgabe);
        self.zaehler = self.zaehler.saturating_add(1);
        let sauber_name: String = werkzeug_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .take(32)
            .collect();
        let dateiname = format!("tool-{:03}-{sauber_name}.log", self.zaehler);
        let pfad_hinweis = match self.schreibe_atomar(&dateiname, &gefiltert) {
            Ok(ziel) => {
                let anzeige = ziel.to_string_lossy().into_owned();
                self.dateien.insert(anzeige.clone(), ziel);
                Some(anzeige)
            }
            Err(_) => None,
        };
        Some(baue_spill_summary(
            werkzeug_name,
            &gefiltert,
            exit_code,
            pfad_hinweis.as_deref(),
        ))
    }

    /// Liest eine zuvor in diesem Lauf ausgelagerte Datei mit `offset`, `limit` und
    /// `line_numbers` (identisch zu `read_file`). Fremde Pfade liefern `None`.
    pub fn lese_datei(
        &self,
        pfad: &str,
        offset: Option<u64>,
        limit: Option<u64>,
        line_numbers: Option<bool>,
    ) -> Option<Result<String, String>> {
        let ziel = self.dateien.get(pfad)?;
        Some(lese_spill_datei_bereich(ziel, offset, limit, line_numbers))
    }

    fn stelle_ordner_sicher(&self) -> Result<(), String> {
        if let Ok(meta) = fs::symlink_metadata(&self.ordner) {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err("Spill directory is not a regular directory".to_owned());
            }
            #[cfg(unix)]
            let _ = fs::set_permissions(&self.ordner, fs::Permissions::from_mode(0o700));
            return Ok(());
        }
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(0o700);
        builder
            .create(&self.ordner)
            .map_err(|f| format!("Cannot create spill directory: {f}"))?;
        #[cfg(unix)]
        fs::set_permissions(&self.ordner, fs::Permissions::from_mode(0o700))
            .map_err(|f| format!("Cannot set spill directory permissions: {f}"))?;
        Ok(())
    }

    fn schreibe_atomar(&self, dateiname: &str, inhalt: &str) -> Result<PathBuf, String> {
        self.stelle_ordner_sicher()?;
        let ziel = self.ordner.join(dateiname);
        kalnor_security::fs_atomic::atomic_write(&ziel, inhalt.as_bytes())
            .map_err(|fehler| format!("Cannot write spill file: {fehler}"))?;
        Ok(ziel)
    }
}

fn ist_fehlerzeile(zeile: &str) -> bool {
    let klein = zeile.trim().to_ascii_lowercase();
    if klein.is_empty() {
        return false;
    }
    const MUSTER: &[&str] = &[
        "error",
        "failed",
        "fail:",
        "failure",
        "panic",
        "panicked",
        "exception",
        "traceback",
        "fatal",
        "assertion",
        "syntaxerror",
        "typeerror",
        "cannot find",
        "unresolved",
        "fehler:",
        "abgebrochen",
        "timed out",
        "timeout",
    ];
    MUSTER.iter().any(|m| klein.contains(m))
}

fn kuerze_zeile_mit_ende(zeile: &str, max_zeichen: usize) -> String {
    let gesamt = zeile.chars().count();
    if gesamt <= max_zeichen {
        return zeile.to_owned();
    }
    let haelfte = max_zeichen / 2;
    let kopf: String = zeile.chars().take(haelfte).collect();
    let ende: String = zeile.chars().skip(gesamt.saturating_sub(haelfte)).collect();
    format!("{kopf}...{ende}")
}

fn baue_spill_summary(
    werkzeug_name: &str,
    gefiltert: &str,
    exit_code: Option<i64>,
    pfad: Option<&str>,
) -> String {
    let zeilen: Vec<&str> = gefiltert.lines().collect();
    let gesamt_zeilen = zeilen.len();
    let gesamt_bytes = gefiltert.len();

    let mut abschnitte: Vec<String> = Vec::new();
    let kopf_exit = match exit_code {
        Some(code) => format!("exit={code}"),
        None => {
            if let Some(erste) = zeilen.first()
                && erste.starts_with("exit=")
            {
                kuerze_zeichen(erste, 80)
            } else {
                "ok".to_owned()
            }
        }
    };
    abschnitte.push(format!(
        "[Compact output for {werkzeug_name} ({kopf_exit}) | total: {gesamt_zeilen} lines, {gesamt_bytes} bytes]"
    ));

    let kopf_ende = gesamt_zeilen.min(SPILL_KOPF_ZEILEN);
    if kopf_ende > 0 {
        let mut kopf = Vec::with_capacity(kopf_ende + 1);
        kopf.push(format!("--- Kopfzeilen (1..{kopf_ende}) ---"));
        for (idx, z) in zeilen[..kopf_ende].iter().enumerate() {
            let text = if idx + 1 == gesamt_zeilen {
                kuerze_zeile_mit_ende(z, SPILL_ZEILE_MAX_ZEICHEN)
            } else {
                kuerze_zeichen(z, SPILL_ZEILE_MAX_ZEICHEN)
            };
            kopf.push(format!("L{}: {text}", idx + 1));
        }
        abschnitte.push(kopf.join("\n"));
    }

    let tail_start = gesamt_zeilen
        .saturating_sub(SPILL_ENDE_ZEILEN)
        .max(kopf_ende);
    if tail_start > kopf_ende {
        let mut fehler_zeilen = Vec::new();
        for (rel_idx, z) in zeilen[kopf_ende..tail_start].iter().enumerate() {
            if ist_fehlerzeile(z) {
                let nr = kopf_ende + rel_idx + 1;
                fehler_zeilen.push(format!(
                    "L{nr}: {}",
                    kuerze_zeichen(z, SPILL_ZEILE_MAX_ZEICHEN)
                ));
                if fehler_zeilen.len() >= SPILL_FEHLER_ZEILEN {
                    break;
                }
            }
        }
        if !fehler_zeilen.is_empty() {
            abschnitte.push(format!(
                "--- Detected error lines ({}) ---\n{}",
                fehler_zeilen.len(),
                fehler_zeilen.join("\n")
            ));
        }
    }

    if tail_start < gesamt_zeilen {
        let mut ende = Vec::with_capacity(gesamt_zeilen - tail_start + 1);
        ende.push(format!(
            "--- Ende ({}..{gesamt_zeilen}) ---",
            tail_start + 1
        ));
        for (rel_idx, z) in zeilen[tail_start..].iter().enumerate() {
            let nr = tail_start + rel_idx + 1;
            let text = if nr == gesamt_zeilen {
                kuerze_zeile_mit_ende(z, SPILL_ZEILE_MAX_ZEICHEN)
            } else {
                kuerze_zeichen(z, SPILL_ZEILE_MAX_ZEICHEN)
            };
            ende.push(format!("L{nr}: {text}"));
        }
        abschnitte.push(ende.join("\n"));
    }

    if let Some(pfad) = pfad {
        abschnitte.push(format!(
            "[Full output ({gesamt_zeilen} lines, {gesamt_bytes} bytes) saved to: {pfad}]\n\
             [Read specific sections with: read_file(path=\"{pfad}\", offset=0, limit=250)]"
        ));
    } else {
        abschnitte.push(format!(
            "[Note: spilling to disk failed; truncated {gesamt_zeilen} lines / {gesamt_bytes} bytes]"
        ));
    }

    abschnitte.join("\n\n")
}

fn lese_spill_datei_bereich(
    pfad: &Path,
    offset: Option<u64>,
    limit: Option<u64>,
    line_numbers: Option<bool>,
) -> Result<String, String> {
    let meta = fs::symlink_metadata(pfad).map_err(|f| format!("Cannot read spilled file: {f}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("Spilled file is not a regular file".to_owned());
    }
    let daten = fs::read(pfad).map_err(|f| format!("Cannot read spilled file: {f}"))?;
    let text = String::from_utf8_lossy(&daten);
    let offset =
        usize::try_from(offset.unwrap_or(0)).map_err(|_| "offset is too large".to_owned())?;
    let (limit_u64, automatisch_begrenzt) = match limit {
        Some(0) => return Err("limit must be at least 1".to_owned()),
        Some(l) if l > MAX_LESE_ZEILEN => (MAX_LESE_ZEILEN, true),
        Some(l) => (l, false),
        None => (STANDARD_LESE_ZEILEN, true),
    };
    let limit = usize::try_from(limit_u64).map_err(|_| "limit is too large".to_owned())?;
    let mit_zeilennummern = line_numbers.unwrap_or(false);
    let mut gesamt = 0_usize;
    let mut gelesen = 0_usize;
    let mut auszug = String::new();
    let mut byte_begrenzt = false;
    for (index, zeile) in text.split_inclusive('\n').enumerate() {
        gesamt += 1;
        if index >= offset && gelesen < limit {
            let stueck = if mit_zeilennummern {
                format!("{:>4} | {}", index + 1, zeile)
            } else {
                zeile.to_owned()
            };
            if auszug.len().saturating_add(stueck.len()) > INHALT_GRENZE {
                byte_begrenzt = true;
                continue;
            }
            auszug.push_str(&stueck);
            gelesen += 1;
        }
    }
    let ende = offset.saturating_add(gelesen);
    if (automatisch_begrenzt || byte_begrenzt) && ende < gesamt {
        let start = offset.saturating_add(1);
        auszug.push_str(&format!(
            "\n[... showing lines {start}..{ende} of {gesamt}; use offset={ende} and limit for more]"
        ));
    }
    Ok(auszug)
}

#[cfg(test)]
mod tests {
    use super::{
        Arbeitsplan, FestfahrWaechter, MAX_PLAN_SCHRITTE, MAX_PLAN_TITEL_ZEICHEN,
        SOFT_KONTEXT_ZIEL_TOKENS, SPILL_SCHWELLE_BYTES, SpillSpeicher,
        braucht_proaktive_kompaktierung, effektives_hygiene_budget, kompaktiere_verlauf,
        kuerze_alte_werkzeugausgaben, schaetze_verlauf_tokens,
    };
    use serde_json::{Value, json};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn arbeitsplan_prueft_grenzen_stati_und_unicode() {
        let mut plan = Arbeitsplan::default();
        assert!(plan.aktualisieren(&json!({"steps": []})).is_err());
        assert!(
            plan.aktualisieren(&json!({"steps": [{"title": "", "status": "pending"}]}))
                .is_err()
        );
        assert!(
            plan.aktualisieren(&json!({"steps": [{"title": "x", "status": "kaputt"}]}))
                .is_err()
        );
        let zu_lang = "ü".repeat(MAX_PLAN_TITEL_ZEICHEN + 1);
        assert!(
            plan.aktualisieren(&json!({"steps": [{"title": zu_lang, "status": "pending"}]}))
                .is_err()
        );
        let gerade_ok = "ü".repeat(MAX_PLAN_TITEL_ZEICHEN);
        assert!(
            plan.aktualisieren(&json!({"steps": [{"title": gerade_ok, "status": "in_progress"}]}))
                .is_ok()
        );

        let zu_viele: Vec<Value> = (0..=MAX_PLAN_SCHRITTE)
            .map(|i| json!({"title": format!("S{i}"), "status": "pending"}))
            .collect();
        assert!(plan.aktualisieren(&json!({"steps": zu_viele})).is_err());

        let ausgabe = plan
            .aktualisieren(&json!({
                "steps": [
                    {"title": "Analysieren", "status": "done"},
                    {"title": "Testen", "status": "in_progress"}
                ],
                "notes": "Tests laufen"
            }))
            .unwrap();
        assert!(ausgabe.contains("1/2 done"), "{ausgabe}");
        assert!(ausgabe.contains("[done] Analysieren"), "{ausgabe}");
        assert!(ausgabe.contains("Notizen: Tests laufen"), "{ausgabe}");
        assert!(plan.formatiert().unwrap().contains("Plan (1/2 done)"));
    }

    fn runde_msgs(id: usize, tool_name: &str, path: &str, tool_text: &str) -> (Value, Value) {
        (
            json!({
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": format!("call_{id}"),
                    "type": "function",
                    "function": {
                        "name": tool_name,
                        "arguments": json!({"path": path}).to_string()
                    }
                }]
            }),
            json!({
                "role": "tool",
                "tool_call_id": format!("call_{id}"),
                "content": tool_text
            }),
        )
    }

    #[test]
    fn tier1_pruning_schont_prefix_unter_schwelle_und_kuerzt_darueber_nur_alte_runden() {
        let mut msgs = vec![
            json!({"role": "system", "content": "Sys"}),
            json!({"role": "user", "content": "Aufgabe"}),
        ];
        let lang = "x".repeat(3000);
        for i in 0..6 {
            let (a, t) = runde_msgs(i, "read_file", &format!("f{i}.rs"), &lang);
            msgs.push(a);
            msgs.push(t);
        }

        // Grosses Fenster -> unter 55% -> unveraendert fuer Prefix-Cache.
        assert_eq!(kuerze_alte_werkzeugausgaben(&mut msgs, 200_000), 0);

        // Kleineres Fenster, sodass Verlauf >55% liegt -> nur die aeltesten 2 Runden (von 6) kuerzen.
        let tok = schaetze_verlauf_tokens(&msgs);
        let gekuerzt = kuerze_alte_werkzeugausgaben(&mut msgs, tok + 50);
        assert_eq!(gekuerzt, 2, "nur Runden 0 und 1 vor den letzten 4 Runden");
        assert!(
            msgs[3]["content"]
                .as_str()
                .unwrap()
                .contains("truncated by context hygiene")
        );
        // Letzte 4 Runden bleiben voll erhalten.
        assert_eq!(msgs[7]["content"].as_str().unwrap().len(), 3000);
        assert_eq!(
            msgs.last().unwrap()["content"].as_str().unwrap().len(),
            3000
        );
        assert_eq!(msgs[1]["content"], "Aufgabe");
    }

    #[test]
    fn tier2_kompaktierung_erzeugt_strukturierten_handoff_und_uebernimmt_vorige_dateien() {
        let mut plan = Arbeitsplan::default();
        plan.aktualisieren(&json!({
            "steps": [{"title": "Umsetzen", "status": "done"}]
        }))
        .unwrap();

        let mut kurz = vec![
            json!({"role": "system", "content": "Sys"}),
            json!({"role": "user", "content": "Start"}),
        ];
        assert!(!kompaktiere_verlauf(&mut kurz, "Start", &plan, 0, true));

        let mut msgs = vec![
            json!({"role": "system", "content": "Sys"}),
            json!({"role": "user", "content": "Baue Feature"}),
        ];
        let (a0, t0) = runde_msgs(0, "read_file", "src/lib.rs", "inhalt");
        let (a1, t1) = runde_msgs(1, "replace_file", "src/lib.rs", "Datei ersetzt: src/lib.rs");
        let (a2, t2) = runde_msgs(2, "execute_command", "", "Fehler: exit=1 dauer=5ms\nboom");
        let (a3, t3) = runde_msgs(3, "read_file", "tests/a.rs", "ok");
        msgs.extend([a0, t0, a1, t1, a2, t2, a3, t3]);

        assert!(braucht_proaktive_kompaktierung(
            &[
                msgs[0].clone(),
                msgs[1].clone(),
                msgs[2].clone(),
                msgs[4].clone(),
                msgs[6].clone(),
                msgs[8].clone(),
                msgs[2].clone(),
                msgs[4].clone(),
                json!({"role": "tool", "content": "a".repeat(5000)})
            ],
            1000,
            0
        ));

        // Mit genau 4 Runden -> die ersten 2 werden in Handoff komprimiert, letzte 2 bleiben.
        let ok = kompaktiere_verlauf(&mut msgs, "Baue Feature", &plan, 4, false);
        assert!(ok);
        assert_eq!(msgs[0]["content"], "Sys");
        let handoff = msgs[1]["content"].as_str().unwrap();
        assert!(
            handoff.contains("[CONTEXT-HANDOFF after turn 4]"),
            "{handoff}"
        );
        assert!(handoff.contains("Baue Feature"), "{handoff}");
        assert!(handoff.contains("[done] Umsetzen"), "{handoff}");
        assert!(handoff.contains("Modified files: src/lib.rs"), "{handoff}");
        // Nach behaltenen Runden (jetzt Indizes 2..6): Runde 2 & 3 sind geblieben.
        assert_eq!(msgs.len(), 6);
    }

    #[test]
    fn festfahr_waechter_erkennt_wiederholte_identische_fehler_und_fehlerrunden() {
        let mut w = FestfahrWaechter::default();
        let a1 = json!({"path": "a.rs", "old": "x"});
        let a2 = json!({"old": "x", "path": "a.rs"});
        assert!(
            w.runde_auswerten(&[("replace_file", &a1, Some("old kommt nicht vor"))])
                .is_none()
        );
        let h = w
            .runde_auswerten(&[("replace_file", &a2, Some("old kommt nicht vor"))])
            .expect("2x identischer Fehlschlag");
        assert!(h.contains("[HARNESS NOTE:"), "{h}");

        // Unterschiedliche Fehler in 3 reinen Fehlerrunden hintereinander.
        for i in 1..=2 {
            let arg = json!({"i": i});
            assert!(
                w.runde_auswerten(&[("execute_command", &arg, Some(&format!("err {i}")))])
                    .is_none()
            );
        }
        let h3 = w
            .runde_auswerten(&[("execute_command", &json!({"i": 3}), Some("err 3"))])
            .expect("3 reine Fehlerrunden");
        assert!(h3.contains("Three consecutive turns"), "{h3}");

        // Erfolg setzt alles zurueck.
        assert!(w.runde_auswerten(&[("read_file", &a1, None)]).is_none());
    }

    #[test]
    fn hysterese_pruning_schont_cache_zwischen_low_und_high_und_deckelt_1m_fenster() {
        assert_eq!(
            effektives_hygiene_budget(1_000_000),
            SOFT_KONTEXT_ZIEL_TOKENS
        );
        assert_eq!(effektives_hygiene_budget(32_000), 32_000);
        assert_eq!(effektives_hygiene_budget(0), 1);

        // 12 Runden mit grossen Tool-Outputs bauen.
        let mut msgs = vec![
            json!({"role": "system", "content": "Sys"}),
            json!({"role": "user", "content": "Aufgabe"}),
        ];
        let lang = "a".repeat(3000);
        for i in 0..12 {
            let (a, t) = runde_msgs(i, "read_file", &format!("f{i}.rs"), &lang);
            msgs.push(a);
            msgs.push(t);
        }
        let tok_voll = schaetze_verlauf_tokens(&msgs);
        // Budget so waehlen, dass wir bei ~65% liegen (zwischen Low 50% und High 75%).
        let budget_65 = tok_voll * 100 / 65;
        assert_eq!(
            kuerze_alte_werkzeugausgaben(&mut msgs, budget_65),
            0,
            "unterhalb High-Watermark (75%) keine Per-Turn-Mutation"
        );

        // Budget so waehlen, dass wir bei ~82% liegen (>= High-Watermark 75%).
        let budget_82 = tok_voll * 100 / 82;
        let low_ziel = budget_82 * 50 / 100;
        let gekuerzt = kuerze_alte_werkzeugausgaben(&mut msgs, budget_82);
        assert!(
            gekuerzt >= 3,
            "Batch-Prune muss mehrere alte Runden kuerzen: {gekuerzt}"
        );
        let tok_danach = schaetze_verlauf_tokens(&msgs);
        assert!(
            tok_danach <= low_ziel,
            "Nach Batch-Prune unter/auf Low-Watermark: {tok_danach} <= {low_ziel}"
        );

        // Nach dem Batch-Prune fuehren weitere Runden unterhalb von 75% zu 0 Mutationen!
        let snapshot_nach_prune = msgs.clone();
        for extra in 12..14 {
            let (a, t) = runde_msgs(
                extra,
                "read_file",
                &format!("f{extra}.rs"),
                &"b".repeat(1800),
            );
            msgs.push(a);
            msgs.push(t);
            let t_now = schaetze_verlauf_tokens(&msgs);
            assert!(
                t_now * 100 < budget_82 * 75,
                "Testannahme: noch unter 75% ({t_now} / {budget_82})"
            );
            assert_eq!(
                kuerze_alte_werkzeugausgaben(&mut msgs, budget_82),
                0,
                "Hysterese: keine Mutation zwischen 50% und 75%"
            );
        }
        // Prefix bis zum alten Stand blieb byte-identisch!
        assert_eq!(&msgs[..snapshot_nach_prune.len()], &snapshot_nach_prune[..]);
    }

    #[test]
    fn disk_spilling_grenze_0600_geheimnisfilter_und_read_file_nachlesen() {
        let tmp = tempfile::tempdir().unwrap();
        let spill_dir = tmp.path().join("spill-run");
        let mut speicher = SpillSpeicher::neu(spill_dir.clone());

        // Grenze genau <= 8 KiB bleibt unveraendert (kein Spilling, kein Ordner).
        let genau_grenze = "x".repeat(SPILL_SCHWELLE_BYTES);
        assert!(
            speicher
                .verarbeite_ausgabe("execute_command", &genau_grenze, Some(0))
                .is_none()
        );
        assert!(!spill_dir.exists());

        // Ueber 8 KiB mit Geheimnis + Fehlerzeilen in der Mitte + Tail.
        let geheim = "sk-ant-api03-1234567890abcdef1234567890abcdef";
        let mut zeilen = vec!["exit=1 dauer=42ms".to_owned()];
        for i in 1..=200 {
            if i == 80 {
                zeilen.push(format!(
                    "error[E0425]: cannot find value `foo` token={geheim}"
                ));
            } else if i == 120 {
                zeilen.push("thread 'main' panicked at src/lib.rs:42".to_owned());
            } else {
                zeilen.push(format!("zeile {i:03}: {}", "daten-".repeat(12)));
            }
        }
        zeilen.push("FINAL_TAIL_MARKER".to_owned());
        let gross = zeilen.join("\n");
        assert!(gross.len() > SPILL_SCHWELLE_BYTES);

        let summary = speicher
            .verarbeite_ausgabe("execute_command", &gross, Some(1))
            .expect("muss ab >8 KiB auslagern");
        assert!(summary.len() < gross.len() / 2, "Summary muss kompakt sein");
        assert!(summary.contains("exit=1"), "{summary}");
        assert!(summary.contains("L81: error[E0425]"), "{summary}");
        assert!(summary.contains("panicked at src/lib.rs:42"), "{summary}");
        assert!(summary.contains("FINAL_TAIL_MARKER"), "{summary}");
        assert!(
            !summary.contains(geheim),
            "Geheimnis darf nie in Summary stehen"
        );

        // Datei auf Platte pruefen: 0700 Ordner, 0600 Datei, Geheimnis vor Schreiben geschwaerzt!
        #[cfg(unix)]
        {
            let dir_mode = std::fs::metadata(&spill_dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
        }
        let datei_pfad = spill_dir.join("tool-001-execute_command.log");
        assert!(datei_pfad.is_file());
        #[cfg(unix)]
        {
            let file_mode = std::fs::metadata(&datei_pfad).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
        }
        let auf_platte = std::fs::read_to_string(&datei_pfad).unwrap();
        assert!(
            !auf_platte.contains(geheim),
            "Geheimnis darf nie ungeschwaerzt auf Platte landen!"
        );
        assert!(auf_platte.contains("[geschwärzt:"), "{auf_platte}");
        assert!(auf_platte.contains("FINAL_TAIL_MARKER"));

        // Gezieltes Nachlesen ueber SpillSpeicher::lese_datei (mit offset/limit/line_numbers).
        let pfad_str = datei_pfad.to_string_lossy().into_owned();
        assert!(summary.contains(&pfad_str), "{summary}");
        let auszug = speicher
            .lese_datei(&pfad_str, Some(80), Some(3), Some(true))
            .expect("registrierte Spill-Datei muss lesbar sein")
            .unwrap();
        assert!(auszug.contains("  81 | error[E0425]"), "{auszug}");
        assert!(!auszug.contains(geheim));

        // Unregistrierte Pfade werden nie ueber SpillSpeicher bedient.
        assert!(
            speicher
                .lese_datei("/etc/passwd", None, None, None)
                .is_none()
        );
        assert!(speicher.lese_datei("README.md", None, None, None).is_none());
    }

    #[test]
    fn festfahr_waechter_erkennt_doppeltes_write_file_und_resettet_bei_aenderung() {
        let mut w = FestfahrWaechter::default();
        let args = json!({"path": "./a.py", "content": "print(1)\n"});
        assert!(w.runde_auswerten(&[("write_file", &args, None)]).is_none());
        let hinweis = w
            .runde_auswerten(&[("write_file", &args, None)])
            .expect("muss doppeltes identisches Schreiben melden");
        assert!(hinweis.contains("a.py"), "{hinweis}");
        let neu = json!({"path": "a.py", "content": "print(2)\n"});
        assert!(w.runde_auswerten(&[("write_file", &neu, None)]).is_none());
        let rep = json!({"path": "a.py", "old": "2", "new": "3"});
        assert!(w.runde_auswerten(&[("replace_file", &rep, None)]).is_none());
        assert!(w.runde_auswerten(&[("write_file", &neu, None)]).is_none());
    }
}
