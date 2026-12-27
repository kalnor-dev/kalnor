//! Plan-Host-Validator (Spec "Planen"): aus dem Modelltext das letzte JSON-Objekt
//! lesen, den Vertrag `plan_ticket` und die Host-Regeln pruefen, alles oder nichts.
//!
//! Host-Regeln (der Vertrag selbst kennt nur Kernschluesselwoerter): 1..6 Tickets,
//! Ticket-IDs `T<Zahl>` eindeutig, Laengengrenzen, keine Zyklen in `abhaengig_von`,
//! Pfadregeln fuer `write_paths`, `code_change` braucht mindestens einen
//! Schreibpfad, `evidence_only` keinen. **Nicht unterstuetzt und abgelehnt:**
//! `existing_work_item_id` ungleich null und Evidenzart `external`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use kalnor_protocol::kanonisch::hash_wert;
use kalnor_protocol::vertrag::{VertragsFehler, pruefe_vertrag};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::pfadregel::plan_pfad_pruefen;

/// Error returned when parsing or validating a planner `plan_ticket` document.
#[derive(Debug)]
pub enum PlanError {
    /// The model response did not contain a top-level JSON object.
    MissingJsonObject,
    /// The document violated the JSON Schema contract (`plan_ticket` or `plan_ticket_v0`).
    Contract {
        /// Name of the validated contract schema.
        schema: &'static str,
        /// Underlying schema validation error.
        source: VertragsFehler,
    },
    /// One or more host-side validation rules failed.
    Invalid {
        /// Formatted list of violations (at most [`MAX_FEHLER`] shown).
        summary: String,
    },
    /// Canonical JSON hashing failed.
    Hash(kalnor_protocol::kanonisch::KanonischFehler),
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanError::MissingJsonObject => {
                f.write_str("The response does not contain a JSON object.")
            }
            PlanError::Contract { schema, source } => {
                write!(f, "The plan violates the {schema} contract: {source}")
            }
            PlanError::Invalid { summary } => write!(f, "The plan is invalid: {summary}"),
            PlanError::Hash(source) => write!(f, "Could not hash plan: {source}"),
        }
    }
}

impl std::error::Error for PlanError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PlanError::Contract { source, .. } => Some(source),
            PlanError::Hash(source) => Some(source),
            PlanError::MissingJsonObject | PlanError::Invalid { .. } => None,
        }
    }
}

/// Hoechstzahl Tickets eines Plans in Ketten.
pub const MAX_TICKETS: usize = 6;
/// Hoechstlaenge des Modelltexts, der durchsucht wird (1 MiB).
const MAX_TEXT: usize = 1024 * 1024;
/// Hoechstzahl der in der Fehlermeldung genannten Fehler.
const MAX_FEHLER: usize = 8;

/// Ein geprueftes Ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    /// Ticket-ID (`T1`, ...).
    pub id: String,
    /// Titel (`titel` or v1 `title`).
    #[serde(alias = "title")]
    pub titel: String,
    /// Prioritaet 1 (wichtigst) bis 5 (`prioritaet` or v1 `priority`).
    #[serde(alias = "priority")]
    pub prioritaet: i64,
    /// IDs der Tickets, die zuerst fertig sein muessen (`abhaengig_von` oder `depends_on`).
    #[serde(default, alias = "depends_on")]
    pub abhaengig_von: Vec<String>,
    /// Pruefbare Kriterien (Index = Position; `kriterien` or v1 `criteria`).
    #[serde(default, alias = "criteria")]
    pub kriterien: Vec<String>,
    /// Normalisierte Schreibpfade.
    #[serde(default)]
    pub write_paths: Vec<String>,
}

impl Ticket {
    /// Abhaengigkeiten dieses Tickets (Alias fuer `abhaengig_von`).
    #[must_use]
    pub fn depends_on(&self) -> &[String] {
        &self.abhaengig_von
    }
}

/// Ein angenommener Plan.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Das gepruefte Dokument unveraendert.
    pub json: Value,
    /// `plan_sha256`: SHA-256 des kanonischen JSON.
    pub plan_sha256: String,
    /// Tickets in Dokumentreihenfolge.
    pub tickets: Vec<Ticket>,
}

impl Plan {
    /// Vereinigung aller `write_paths` (sortiert, ohne Duplikate): die erlaubten
    /// Praefixe fuer Umsetzen und Reparatur.
    #[must_use]
    pub fn erlaubte_pfade(&self) -> Vec<String> {
        let menge: BTreeSet<&String> = self.tickets.iter().flat_map(|t| &t.write_paths).collect();
        menge.into_iter().cloned().collect()
    }

    /// Ticket-IDs in Abhaengigkeitsfolge (Kahn); bei Gleichstand die kleinere
    /// Prioritaetszahl (wichtiger) zuerst, dann die ID.
    #[must_use]
    pub fn reihenfolge(&self) -> Vec<String> {
        let mut offen: BTreeMap<&str, BTreeSet<&str>> = self
            .tickets
            .iter()
            .map(|t| {
                (
                    t.id.as_str(),
                    t.abhaengig_von.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        let prio: BTreeMap<&str, i64> = self
            .tickets
            .iter()
            .map(|t| (t.id.as_str(), t.prioritaet))
            .collect();
        let mut ergebnis = Vec::new();
        while !offen.is_empty() {
            let mut bereit: Vec<&str> = offen
                .iter()
                .filter(|(_, deps)| deps.is_empty())
                .map(|(id, _)| *id)
                .collect();
            if bereit.is_empty() {
                break; // nicht erreichbar: Zyklen sind validiert
            }
            bereit.sort_by_key(|id| (prio.get(id).copied().unwrap_or(5), *id));
            let naechstes = bereit[0];
            offen.remove(naechstes);
            for deps in offen.values_mut() {
                deps.remove(naechstes);
            }
            ergebnis.push(naechstes.to_owned());
        }
        ergebnis
    }

    /// Alle Kriteriumsschluessel `(ticket_id, index)` des Plans.
    #[must_use]
    pub fn kriterien(&self) -> Vec<(String, usize)> {
        self.tickets
            .iter()
            .flat_map(|t| (0..t.kriterien.len()).map(|i| (t.id.clone(), i)))
            .collect()
    }
}

/// Liest das letzte JSON-Objekt der obersten Ebene aus einem Modelltext
/// (Codeblock oder nacktes Objekt, mit beliebigem Text drumherum).
///
/// Es zaehlt nur ein Objekt, das sich vollstaendig als JSON lesen laesst; ein
/// Objekt in einem frueheren Objekt zaehlt nicht eigens. Die Suche beginnt an
/// jedem `{`; Text darum (auch Markdown-Zaeune) stoert nicht.
#[must_use]
pub fn letztes_json_objekt(text: &str) -> Option<Value> {
    let text = if text.len() > MAX_TEXT {
        // Am Ende liegt in der Regel die Antwort; an einer Zeichengrenze kuerzen.
        let mut start = text.len() - MAX_TEXT;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        &text[start..]
    } else {
        text
    };
    let mut letztes = None;
    let mut pos = 0;
    while let Some(rel) = text[pos..].find('{') {
        let start = pos + rel;
        let mut strom = serde_json::Deserializer::from_str(&text[start..]).into_iter::<Value>();
        match strom.next() {
            Some(Ok(wert)) if wert.is_object() => {
                pos = start + strom.byte_offset();
                letztes = Some(wert);
            }
            _ => pos = start + 1,
        }
    }
    letztes
}

fn laenge_ok(wert: &str, min: usize, max: usize) -> bool {
    let n = wert.chars().count();
    (min..=max).contains(&n)
}

fn ticket_id_gueltig(id: &str) -> bool {
    id.strip_prefix('T').is_some_and(|rest| {
        !rest.is_empty() && rest.len() <= 3 && rest.bytes().all(|b| b.is_ascii_digit())
    })
}

/// Validates the model output against the `plan_ticket` contract (v1 English or legacy v0
/// German) and host rules, all-or-nothing.
///
/// # Errors
/// Returns [`PlanError`] if no JSON object is present, the contract is violated, host rules fail
/// (at most [`MAX_FEHLER`] violations are listed), or canonical hashing fails.
pub fn plan_pruefen(modelltext: &str) -> Result<Plan, PlanError> {
    let json = letztes_json_objekt(modelltext).ok_or(PlanError::MissingJsonObject)?;
    plan_aus_json(json)
}

/// Like [`plan_pruefen`] for an already parsed JSON object.
///
/// # Errors
/// Returns [`PlanError`] if the contract is violated, host rules fail, or canonical hashing fails.
pub fn plan_aus_json(json: Value) -> Result<Plan, PlanError> {
    let is_v0 = json.get("schema_version").and_then(Value::as_u64) == Some(0);
    let schema = if is_v0 {
        "plan_ticket_v0"
    } else {
        "plan_ticket"
    };
    pruefe_vertrag(schema, &json).map_err(|source| PlanError::Contract { schema, source })?;
    let mut fehler: Vec<String> = Vec::new();
    let mut tickets: Vec<Ticket> = Vec::new();

    let (k_title, k_goal, k_assumptions, k_criteria, k_priority, k_depends) = if is_v0 {
        (
            "titel",
            "ziel",
            "annahmen",
            "kriterien",
            "prioritaet",
            "abhaengig_von",
        )
    } else {
        (
            "title",
            "goal",
            "assumptions",
            "criteria",
            "priority",
            "depends_on",
        )
    };

    let roh = plan_kopf_pruefen(&json, k_title, k_goal, k_assumptions, &mut fehler);
    let mut ids: BTreeSet<String> = BTreeSet::new();
    let schluessel = PlanSchluessel {
        title: k_title,
        goal: k_goal,
        criteria: k_criteria,
        priority: k_priority,
        depends: k_depends,
    };
    for (position, ticket) in roh.iter().enumerate() {
        let geparst = ticket_validieren(ticket, position, &schluessel, &mut ids, &mut fehler);
        tickets.push(geparst);
    }
    // Dependencies: known IDs, no self-reference, no cycles.
    for ticket in &tickets {
        for dep in &ticket.abhaengig_von {
            if dep == &ticket.id {
                fehler.push(format!("Ticket {}: depends on itself", ticket.id));
            } else if !ids.contains(dep) {
                fehler.push(format!(
                    "Ticket {}: {k_depends} references unknown ticket {dep}",
                    ticket.id
                ));
            }
        }
    }
    if zyklus(&tickets) {
        fehler.push(format!("{k_depends} contains a cycle"));
    }
    if !fehler.is_empty() {
        let gesamt = fehler.len();
        fehler.truncate(MAX_FEHLER);
        let mut summary = fehler.join("; ");
        if gesamt > MAX_FEHLER {
            summary.push_str(&format!("; and {} more", gesamt - MAX_FEHLER));
        }
        return Err(PlanError::Invalid { summary });
    }
    let plan_sha256 = hash_wert(&json).map_err(PlanError::Hash)?;
    Ok(Plan {
        json,
        plan_sha256,
        tickets,
    })
}

/// Gibt es einen Zyklus in `abhaengig_von` (nur bekannte IDs zaehlen)?
struct PlanSchluessel<'a> {
    title: &'a str,
    goal: &'a str,
    criteria: &'a str,
    priority: &'a str,
    depends: &'a str,
}

fn plan_kopf_pruefen(
    json: &Value,
    k_title: &str,
    k_goal: &str,
    k_assumptions: &str,
    fehler: &mut Vec<String>,
) -> Vec<Value> {
    let text = |wert: &Value, name: &str| -> String {
        wert.get(name)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    if !laenge_ok(&text(json, k_title), 1, 120) {
        fehler.push(format!("{k_title} must be 1 to 120 characters"));
    }
    if !laenge_ok(&text(json, k_goal), 1, 1500) {
        fehler.push(format!("{k_goal} must be 1 to 1500 characters"));
    }
    let annahmen = json
        .get(k_assumptions)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if annahmen.len() > 10 {
        fehler.push(format!("{k_assumptions}: at most 10 entries"));
    }
    if annahmen
        .iter()
        .any(|a| !a.as_str().is_some_and(|t| laenge_ok(t, 0, 300)))
    {
        fehler.push(format!(
            "{k_assumptions}: each entry at most 300 characters"
        ));
    }
    let roh = json
        .get("tickets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if roh.is_empty() || roh.len() > MAX_TICKETS {
        fehler.push(format!(
            "tickets: 1 to {MAX_TICKETS} tickets allowed, plan has {}",
            roh.len()
        ));
    }
    roh
}

fn ticket_validieren(
    ticket: &Value,
    position: usize,
    k: &PlanSchluessel<'_>,
    ids: &mut BTreeSet<String>,
    fehler: &mut Vec<String>,
) -> Ticket {
    let text = |wert: &Value, name: &str| -> String {
        wert.get(name)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let id = text(ticket, "id");
    let wo = if id.is_empty() {
        format!("Ticket {}", position + 1)
    } else {
        format!("Ticket {id}")
    };
    if !ticket_id_gueltig(&id) {
        fehler.push(format!("{wo}: id must be T1, T2, ..."));
    } else if !ids.insert(id.clone()) {
        fehler.push(format!("{wo}: duplicate id"));
    }
    if !laenge_ok(&text(ticket, k.title), 1, 120) {
        fehler.push(format!("{wo}: {} must be 1 to 120 characters", k.title));
    }
    if !laenge_ok(&text(ticket, k.goal), 1, 1500) {
        fehler.push(format!("{wo}: {} must be 1 to 1500 characters", k.goal));
    }
    let kriterien: Vec<String> = ticket
        .get(k.criteria)
        .and_then(Value::as_array)
        .map(|liste| {
            liste
                .iter()
                .map(|x| x.as_str().unwrap_or("").to_owned())
                .collect()
        })
        .unwrap_or_default();
    if kriterien.is_empty() || kriterien.len() > 8 {
        fehler.push(format!("{wo}: 1 to 8 criteria allowed"));
    }
    if kriterien.iter().any(|x| !laenge_ok(x, 1, 300)) {
        fehler.push(format!("{wo}: each criterion must be 1 to 300 characters"));
    }
    let prioritaet = ticket.get(k.priority).and_then(Value::as_i64).unwrap_or(0);
    if !(1..=5).contains(&prioritaet) {
        fehler.push(format!("{wo}: {} must be 1 to 5", k.priority));
    }
    let abhaengig: Vec<String> = ticket
        .get(k.depends)
        .and_then(Value::as_array)
        .map(|l| {
            l.iter()
                .map(|d| d.as_str().unwrap_or("").to_owned())
                .collect()
        })
        .unwrap_or_default();
    let evidenz = ticket
        .get("evidence_requirements")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if evidenz.len() != kriterien.len() {
        fehler.push(format!(
            "{wo}: evidence_requirements requires exactly one entry per criterion"
        ));
    }
    for eintrag in &evidenz {
        if eintrag.get("kind").and_then(Value::as_str) == Some("external") {
            fehler.push(format!(
                "{wo}: evidence kind external is not supported in chains"
            ));
        }
        if let Some(pfade) = eintrag.get("source_paths").and_then(Value::as_array) {
            for pfad in pfade {
                if let Err(grund) = plan_pfad_pruefen(pfad.as_str().unwrap_or("")) {
                    fehler.push(format!("{wo}: source_paths: {grund}"));
                }
            }
        }
    }
    let write_paths = ticket_write_paths_pruefen(ticket, &wo, fehler);
    Ticket {
        id,
        titel: text(ticket, k.title),
        prioritaet,
        abhaengig_von: abhaengig,
        kriterien,
        write_paths,
    }
}

fn ticket_write_paths_pruefen(ticket: &Value, wo: &str, fehler: &mut Vec<String>) -> Vec<String> {
    let ausfuehrung = ticket.get("execution").cloned().unwrap_or(Value::Null);
    if !ausfuehrung
        .get("existing_work_item_id")
        .is_none_or(Value::is_null)
    {
        fehler.push(format!(
            "{wo}: existing_work_item_id must be null (not supported)"
        ));
    }
    let mut write_paths: Vec<String> = Vec::new();
    let roh_pfade = ausfuehrung
        .get("write_paths")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if roh_pfade.len() > 8 {
        fehler.push(format!("{wo}: at most 8 write_paths"));
    }
    for pfad in &roh_pfade {
        match plan_pfad_pruefen(pfad.as_str().unwrap_or("")) {
            Ok(normal) => write_paths.push(normal),
            Err(grund) => fehler.push(format!("{wo}: write_paths: {grund}")),
        }
    }
    match ausfuehrung.get("kind").and_then(Value::as_str) {
        Some("code_change") if roh_pfade.is_empty() => {
            fehler.push(format!(
                "{wo}: code_change requires at least one write_path"
            ));
        }
        Some("evidence_only") if !roh_pfade.is_empty() => {
            fehler.push(format!("{wo}: evidence_only must not have write_paths"));
        }
        _ => {}
    }
    write_paths
}

fn zyklus(tickets: &[Ticket]) -> bool {
    let mut offen: BTreeMap<&str, BTreeSet<&str>> = tickets
        .iter()
        .map(|t| {
            (
                t.id.as_str(),
                t.abhaengig_von
                    .iter()
                    .map(String::as_str)
                    .filter(|d| tickets.iter().any(|x| x.id == *d) && *d != t.id)
                    .collect(),
            )
        })
        .collect();
    loop {
        let frei: Vec<&str> = offen
            .iter()
            .filter(|(_, deps)| deps.is_empty())
            .map(|(id, _)| *id)
            .collect();
        if frei.is_empty() {
            return !offen.is_empty();
        }
        for id in frei {
            offen.remove(id);
            for deps in offen.values_mut() {
                deps.remove(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ticket(id: &str, depends_on: &[&str], pfade: &[&str]) -> Value {
        json!({
            "id": id,
            "title": format!("Title {id}"),
            "goal": "Goal",
            "criteria": ["Criterion A", "Criterion B"],
            "priority": 2,
            "depends_on": depends_on,
            "source_ref": null,
            "evidence_requirements": [
                {"kind": "source", "source_paths": ["src/a.rs"]},
                {"kind": "executed_check", "source_paths": []}
            ],
            "execution": {
                "kind": if pfade.is_empty() { "evidence_only" } else { "code_change" },
                "write_paths": pfade,
                "existing_work_item_id": null
            }
        })
    }

    fn plan(tickets: Vec<Value>) -> Value {
        json!({
            "schema_version": 1,
            "title": "Plan",
            "goal": "The goal",
            "assumptions": ["Assumption"],
            "tickets": tickets
        })
    }

    fn gut() -> Value {
        plan(vec![
            ticket("T1", &[], &["src/a"]),
            ticket("T2", &["T1"], &["docs"]),
        ])
    }

    #[test]
    fn json_objekt_aus_codeblock_nacktem_objekt_und_text_drumherum() {
        let objekt = gut();
        let kompakt = serde_json::to_string(&objekt).unwrap();
        let schoen = serde_json::to_string_pretty(&objekt).unwrap();
        for text in [
            kompakt.clone(),
            format!("Hier ist der Plan:\n```json\n{schoen}\n```\nViel Erfolg!"),
            format!("Text {{ nicht json }} dann {kompakt} danach {{x}} und {{}}"),
            format!("```\n{kompakt}\n```"),
            format!("{{\"frueher\": 1}}\n\n{kompakt}"),
        ] {
            let gelesen = letztes_json_objekt(&text);
            // Das letzte Objekt der obersten Ebene; `{}` nach dem Plan zaehlt als Objekt.
            if text.contains("und {}") {
                assert_eq!(gelesen, Some(json!({})), "{text}");
            } else {
                assert_eq!(gelesen, Some(objekt.clone()), "{text}");
            }
        }
        assert_eq!(letztes_json_objekt("kein json hier"), None);
        assert_eq!(letztes_json_objekt("{ kaputt"), None);
        // Strings mit Klammern und Umlauten stoeren nicht.
        let mit_klammern = json!({"a": "x } { y \" ä", "b": {"c": 1}});
        let text = format!("vorher\n{}\nnachher", mit_klammern);
        assert_eq!(letztes_json_objekt(&text), Some(mit_klammern));
    }

    #[test]
    fn gueltiger_plan_wird_angenommen_mit_hash_pfaden_und_reihenfolge() {
        let text = format!(
            "```json\n{}\n```",
            serde_json::to_string_pretty(&gut()).unwrap()
        );
        let plan = plan_pruefen(&text).unwrap();
        assert_eq!(plan.tickets.len(), 2);
        assert_eq!(plan.plan_sha256, hash_wert(&gut()).unwrap());
        assert_eq!(plan.erlaubte_pfade(), ["docs", "src/a"]);
        assert_eq!(plan.reihenfolge(), ["T1", "T2"]);
        assert_eq!(
            plan.kriterien(),
            [
                ("T1".into(), 0),
                ("T1".into(), 1),
                ("T2".into(), 0),
                ("T2".into(), 1)
            ]
        );
        // Der Hash haengt nur am Inhalt, nicht an Schluesselreihenfolge oder Formatierung.
        let anders = plan_pruefen(&serde_json::to_string(&gut()).unwrap()).unwrap();
        assert_eq!(anders.plan_sha256, plan.plan_sha256);
    }

    fn fehler_von(plan_json: Value) -> String {
        plan_aus_json(plan_json).unwrap_err().to_string()
    }

    #[test]
    fn host_regeln_lehnen_ab_alles_oder_nichts() {
        // Cycle.
        let zyklus = plan(vec![
            ticket("T1", &["T2"], &["a"]),
            ticket("T2", &["T1"], &["b"]),
        ]);
        assert!(fehler_von(zyklus).contains("cycle"));
        // Self-reference and unknown dependency.
        let selbst = plan(vec![ticket("T1", &["T1"], &["a"])]);
        assert!(fehler_von(selbst).contains("depends on itself"));
        let fremd = plan(vec![ticket("T1", &["T9"], &["a"])]);
        assert!(fehler_von(fremd).contains("unknown ticket T9"));
        // Duplicate and invalid IDs.
        let doppelt = plan(vec![ticket("T1", &[], &["a"]), ticket("T1", &[], &["b"])]);
        assert!(fehler_von(doppelt).contains("duplicate id"));
        assert!(fehler_von(plan(vec![ticket("X1", &[], &["a"])])).contains("T1, T2"));
        // Too many tickets / empty tickets.
        let sieben: Vec<Value> = (1..=7)
            .map(|i| ticket(&format!("T{i}"), &[], &["a"]))
            .collect();
        assert!(fehler_von(plan(sieben)).contains("1 to 6"));
        assert!(fehler_von(plan(vec![])).contains("1 to 6"));
        // Path rules.
        for pfad in ["../x", "/abs", ".git/x", ".kalnor/checks.json", "a\\b", ""] {
            let f = fehler_von(plan(vec![ticket("T1", &[], &[pfad])]));
            assert!(f.contains("write_paths"), "{pfad}: {f}");
        }
        // code_change without path / evidence_only with path.
        let mut t = ticket("T1", &[], &["a"]);
        t["execution"]["write_paths"] = json!([]);
        assert!(fehler_von(plan(vec![t])).contains("code_change requires"));
        let mut t = ticket("T1", &[], &[]);
        t["execution"]["write_paths"] = json!(["a"]);
        t["execution"]["kind"] = json!("evidence_only");
        assert!(fehler_von(plan(vec![t])).contains("evidence_only must not"));
        // More than 8 paths.
        let neun: Vec<String> = (0..9).map(|i| format!("p{i}")).collect();
        let refs: Vec<&str> = neun.iter().map(String::as_str).collect();
        assert!(fehler_von(plan(vec![ticket("T1", &[], &refs)])).contains("at most 8"));
    }

    #[test]
    fn nicht_unterstuetztes_wird_abgelehnt() {
        let mut t = ticket("T1", &[], &["a"]);
        t["execution"]["existing_work_item_id"] = json!("WI-7");
        let f = fehler_von(plan(vec![t]));
        assert!(f.contains("existing_work_item_id"), "{f}");
        let mut t = ticket("T1", &[], &["a"]);
        t["evidence_requirements"][0]["kind"] = json!("external");
        let f = fehler_von(plan(vec![t]));
        assert!(f.contains("external"), "{f}");
    }

    #[test]
    fn grenzen_von_laengen_prioritaet_und_evidenzanzahl() {
        let mut t = ticket("T1", &[], &["a"]);
        t["title"] = json!("x".repeat(121));
        assert!(fehler_von(plan(vec![t])).contains("title"));
        let mut t = ticket("T1", &[], &["a"]);
        t["priority"] = json!(6);
        assert!(fehler_von(plan(vec![t])).contains("priority"));
        let mut t = ticket("T1", &[], &["a"]);
        t["criteria"] = json!(["x".repeat(301), "ok"]);
        assert!(fehler_von(plan(vec![t])).contains("300"));
        let mut t = ticket("T1", &[], &["a"]);
        t["criteria"] = json!(["a", "b", "c", "d", "e", "f", "g", "h", "i"]);
        let f = fehler_von(plan(vec![t]));
        assert!(f.contains("1 to 8 criteria"), "{f}");
        let mut t = ticket("T1", &[], &["a"]);
        t["evidence_requirements"] = json!([{"kind": "source", "source_paths": []}]);
        assert!(fehler_von(plan(vec![t])).contains("exactly one entry per criterion"));
        let mut p = gut();
        p["assumptions"] = json!(vec!["a"; 11]);
        assert!(fehler_von(p).contains("at most 10"));
    }

    #[test]
    fn vertragsverletzung_wird_als_solche_gemeldet() {
        let mut p = gut();
        p.as_object_mut().unwrap().remove("tickets");
        let f = fehler_von(p);
        assert!(f.contains("plan_ticket"), "{f}");
        let f = plan_pruefen("nur Prosa").unwrap_err().to_string();
        assert!(f.contains("does not contain a JSON object"), "{f}");
    }

    #[test]
    fn reihenfolge_beachtet_abhaengigkeit_und_prioritaet() {
        let mut a = ticket("T1", &["T3"], &["a"]);
        a["priority"] = json!(1);
        let mut b = ticket("T2", &[], &["b"]);
        b["priority"] = json!(3);
        let mut c = ticket("T3", &[], &["c"]);
        c["priority"] = json!(5);
        let plan = plan_aus_json(plan(vec![a, b, c])).unwrap();
        // T2 (prio 3) before T3 (prio 5); T1 depends on T3.
        assert_eq!(plan.reihenfolge(), ["T2", "T3", "T1"]);
    }

    #[test]
    fn legacy_v0_german_plan_is_still_accepted() {
        let v0 = json!({
            "schema_version": 0,
            "titel": "Alter Plan",
            "ziel": "Das Ziel",
            "annahmen": ["Annahme"],
            "tickets": [{
                "id": "T1",
                "titel": "Titel T1",
                "ziel": "Ziel",
                "kriterien": ["Kriterium A"],
                "prioritaet": 2,
                "abhaengig_von": [],
                "source_ref": null,
                "evidence_requirements": [
                    {"kind": "source", "source_paths": ["src/a.rs"]}
                ],
                "execution": {
                    "kind": "code_change",
                    "write_paths": ["src/a"],
                    "existing_work_item_id": null
                }
            }]
        });
        let parsed = plan_aus_json(v0).expect("legacy v0 plan must validate");
        assert_eq!(parsed.tickets.len(), 1);
        assert_eq!(parsed.tickets[0].titel, "Titel T1");
        assert_eq!(parsed.tickets[0].prioritaet, 2);
    }
}
