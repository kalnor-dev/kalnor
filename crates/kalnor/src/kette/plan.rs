//! Plan-Host-Validator (Spec "Planen"): aus dem Modelltext das letzte JSON-Objekt
//! lesen, den Vertrag `plan_ticket` und die Host-Regeln pruefen, alles oder nichts.
//!
//! Host-Regeln (der Vertrag selbst kennt nur Kernschluesselwoerter): 1..6 Tickets,
//! Ticket-IDs `T<Zahl>` eindeutig, Laengengrenzen, keine Zyklen in `abhaengig_von`,
//! Pfadregeln fuer `write_paths`, `code_change` braucht mindestens einen
//! Schreibpfad, `evidence_only` keinen. **Nicht unterstuetzt und abgelehnt:**
//! `existing_work_item_id` ungleich null und Evidenzart `external`.

use std::collections::{BTreeMap, BTreeSet};

use kalnor_protokoll::kanonisch::hash_wert;
use kalnor_protokoll::vertrag::pruefe_vertrag;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::pfadregel::plan_pfad_pruefen;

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
    /// Titel.
    pub titel: String,
    /// Prioritaet 1 (wichtigst) bis 5.
    pub prioritaet: i64,
    /// IDs der Tickets, die zuerst fertig sein muessen (`abhaengig_von` oder `depends_on`).
    #[serde(default, alias = "depends_on")]
    pub abhaengig_von: Vec<String>,
    /// Pruefbare Kriterien (Index = Position).
    #[serde(default)]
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

/// Pruefung des Modelltexts: Vertrag plus Host-Regeln, alles oder nichts.
/// Der Fehlertext ist deutsch und nennt hoechstens [`MAX_FEHLER`] Verstoesse.
pub fn plan_pruefen(modelltext: &str) -> Result<Plan, String> {
    let json = letztes_json_objekt(modelltext)
        .ok_or_else(|| "Die Antwort enthält kein JSON-Objekt.".to_owned())?;
    plan_aus_json(json)
}

/// Wie [`plan_pruefen`] fuer ein bereits gelesenes Objekt.
pub fn plan_aus_json(json: Value) -> Result<Plan, String> {
    pruefe_vertrag("plan_ticket", &json)
        .map_err(|fehler| format!("Der Plan verletzt den Vertrag plan_ticket: {fehler}"))?;
    let mut fehler: Vec<String> = Vec::new();
    let mut tickets: Vec<Ticket> = Vec::new();

    let text = |wert: &Value, name: &str| -> String {
        wert.get(name)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    if !laenge_ok(&text(&json, "titel"), 1, 120) {
        fehler.push("titel muss 1 bis 120 Zeichen haben".to_owned());
    }
    if !laenge_ok(&text(&json, "ziel"), 1, 1500) {
        fehler.push("ziel muss 1 bis 1500 Zeichen haben".to_owned());
    }
    let annahmen = json
        .get("annahmen")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if annahmen.len() > 10 {
        fehler.push("annahmen: höchstens 10 Einträge".to_owned());
    }
    if annahmen
        .iter()
        .any(|a| !a.as_str().is_some_and(|t| laenge_ok(t, 0, 300)))
    {
        fehler.push("annahmen: jeder Eintrag höchstens 300 Zeichen".to_owned());
    }
    let roh = json
        .get("tickets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if roh.is_empty() || roh.len() > MAX_TICKETS {
        fehler.push(format!(
            "tickets: 1 bis {MAX_TICKETS} Tickets erlaubt, der Plan hat {}",
            roh.len()
        ));
    }
    let mut ids: BTreeSet<String> = BTreeSet::new();
    for (position, ticket) in roh.iter().enumerate() {
        let id = text(ticket, "id");
        let wo = if id.is_empty() {
            format!("Ticket {}", position + 1)
        } else {
            format!("Ticket {id}")
        };
        if !ticket_id_gueltig(&id) {
            fehler.push(format!("{wo}: id muss T1, T2, ... heißen"));
        } else if !ids.insert(id.clone()) {
            fehler.push(format!("{wo}: id kommt doppelt vor"));
        }
        if !laenge_ok(&text(ticket, "titel"), 1, 120) {
            fehler.push(format!("{wo}: titel muss 1 bis 120 Zeichen haben"));
        }
        if !laenge_ok(&text(ticket, "ziel"), 1, 1500) {
            fehler.push(format!("{wo}: ziel muss 1 bis 1500 Zeichen haben"));
        }
        let kriterien: Vec<String> = ticket
            .get("kriterien")
            .and_then(Value::as_array)
            .map(|liste| {
                liste
                    .iter()
                    .map(|k| k.as_str().unwrap_or("").to_owned())
                    .collect()
            })
            .unwrap_or_default();
        if kriterien.is_empty() || kriterien.len() > 8 {
            fehler.push(format!("{wo}: 1 bis 8 Kriterien erlaubt"));
        }
        if kriterien.iter().any(|k| !laenge_ok(k, 1, 300)) {
            fehler.push(format!("{wo}: jedes Kriterium hat 1 bis 300 Zeichen"));
        }
        let prioritaet = ticket
            .get("prioritaet")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if !(1..=5).contains(&prioritaet) {
            fehler.push(format!("{wo}: prioritaet muss 1 bis 5 sein"));
        }
        let abhaengig: Vec<String> = ticket
            .get("abhaengig_von")
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .map(|d| d.as_str().unwrap_or("").to_owned())
                    .collect()
            })
            .unwrap_or_default();
        // Evidenz: je Kriterium ein Eintrag, nie `external`.
        let evidenz = ticket
            .get("evidence_requirements")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if evidenz.len() != kriterien.len() {
            fehler.push(format!(
                "{wo}: evidence_requirements braucht genau einen Eintrag je Kriterium"
            ));
        }
        for eintrag in &evidenz {
            if eintrag.get("kind").and_then(Value::as_str) == Some("external") {
                fehler.push(format!(
                    "{wo}: die Evidenzart external wird in Ketten nicht unterstützt"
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
        let ausfuehrung = ticket.get("execution").cloned().unwrap_or(Value::Null);
        if !ausfuehrung
            .get("existing_work_item_id")
            .is_none_or(Value::is_null)
        {
            fehler.push(format!(
                "{wo}: existing_work_item_id muss null sein (nicht unterstützt)"
            ));
        }
        let mut write_paths: Vec<String> = Vec::new();
        let roh_pfade = ausfuehrung
            .get("write_paths")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if roh_pfade.len() > 8 {
            fehler.push(format!("{wo}: höchstens 8 write_paths"));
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
                    "{wo}: code_change braucht mindestens einen write_path"
                ));
            }
            Some("evidence_only") if !roh_pfade.is_empty() => {
                fehler.push(format!("{wo}: evidence_only darf keine write_paths haben"));
            }
            _ => {}
        }
        tickets.push(Ticket {
            id,
            titel: text(ticket, "titel"),
            prioritaet,
            abhaengig_von: abhaengig,
            kriterien,
            write_paths,
        });
    }
    // Abhaengigkeiten: bekannte IDs, keine Selbstreferenz, keine Zyklen.
    for ticket in &tickets {
        for dep in &ticket.abhaengig_von {
            if dep == &ticket.id {
                fehler.push(format!("Ticket {}: hängt von sich selbst ab", ticket.id));
            } else if !ids.contains(dep) {
                fehler.push(format!(
                    "Ticket {}: abhaengig_von nennt das unbekannte Ticket {dep}",
                    ticket.id
                ));
            }
        }
    }
    if zyklus(&tickets) {
        fehler.push("abhaengig_von enthält einen Zyklus".to_owned());
    }
    if !fehler.is_empty() {
        let gesamt = fehler.len();
        fehler.truncate(MAX_FEHLER);
        let mut meldung = format!("Der Plan ist ungültig: {}", fehler.join("; "));
        if gesamt > MAX_FEHLER {
            meldung.push_str(&format!("; und {} weitere", gesamt - MAX_FEHLER));
        }
        return Err(meldung);
    }
    let plan_sha256 = hash_wert(&json).map_err(|fehler| format!("Plan nicht hashbar: {fehler}"))?;
    Ok(Plan {
        json,
        plan_sha256,
        tickets,
    })
}

/// Gibt es einen Zyklus in `abhaengig_von` (nur bekannte IDs zaehlen)?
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

    fn ticket(id: &str, abhaengig: &[&str], pfade: &[&str]) -> Value {
        json!({
            "id": id,
            "titel": format!("Titel {id}"),
            "ziel": "Ziel",
            "kriterien": ["Kriterium A", "Kriterium B"],
            "prioritaet": 2,
            "abhaengig_von": abhaengig,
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
            "schema_version": 0,
            "titel": "Plan",
            "ziel": "Das Ziel",
            "annahmen": ["Annahme"],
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
        plan_aus_json(plan_json).unwrap_err()
    }

    #[test]
    fn host_regeln_lehnen_ab_alles_oder_nichts() {
        // Zyklus.
        let zyklus = plan(vec![
            ticket("T1", &["T2"], &["a"]),
            ticket("T2", &["T1"], &["b"]),
        ]);
        assert!(fehler_von(zyklus).contains("Zyklus"));
        // Selbstreferenz und unbekannte Abhaengigkeit.
        let selbst = plan(vec![ticket("T1", &["T1"], &["a"])]);
        assert!(fehler_von(selbst).contains("von sich selbst"));
        let fremd = plan(vec![ticket("T1", &["T9"], &["a"])]);
        assert!(fehler_von(fremd).contains("unbekannte Ticket T9"));
        // Doppelte und ungueltige IDs.
        let doppelt = plan(vec![ticket("T1", &[], &["a"]), ticket("T1", &[], &["b"])]);
        assert!(fehler_von(doppelt).contains("doppelt"));
        assert!(fehler_von(plan(vec![ticket("X1", &[], &["a"])])).contains("T1, T2"));
        // Zu viele Tickets / keine Tickets.
        let sieben: Vec<Value> = (1..=7)
            .map(|i| ticket(&format!("T{i}"), &[], &["a"]))
            .collect();
        assert!(fehler_von(plan(sieben)).contains("1 bis 6"));
        assert!(fehler_von(plan(vec![])).contains("1 bis 6"));
        // Pfadregeln.
        for pfad in ["../x", "/abs", ".git/x", ".kalnor/checks.json", "a\\b", ""] {
            let f = fehler_von(plan(vec![ticket("T1", &[], &[pfad])]));
            assert!(f.contains("write_paths"), "{pfad}: {f}");
        }
        // code_change ohne Pfad / evidence_only mit Pfad.
        let mut t = ticket("T1", &[], &["a"]);
        t["execution"]["write_paths"] = json!([]);
        assert!(fehler_von(plan(vec![t])).contains("code_change braucht"));
        let mut t = ticket("T1", &[], &[]);
        t["execution"]["write_paths"] = json!(["a"]);
        t["execution"]["kind"] = json!("evidence_only");
        assert!(fehler_von(plan(vec![t])).contains("evidence_only darf keine"));
        // Mehr als 8 Pfade.
        let neun: Vec<String> = (0..9).map(|i| format!("p{i}")).collect();
        let refs: Vec<&str> = neun.iter().map(String::as_str).collect();
        assert!(fehler_von(plan(vec![ticket("T1", &[], &refs)])).contains("höchstens 8"));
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
        t["titel"] = json!("x".repeat(121));
        assert!(fehler_von(plan(vec![t])).contains("titel"));
        let mut t = ticket("T1", &[], &["a"]);
        t["prioritaet"] = json!(6);
        assert!(fehler_von(plan(vec![t])).contains("prioritaet"));
        let mut t = ticket("T1", &[], &["a"]);
        t["kriterien"] = json!(["x".repeat(301), "ok"]);
        assert!(fehler_von(plan(vec![t])).contains("300"));
        let mut t = ticket("T1", &[], &["a"]);
        t["kriterien"] = json!(["a", "b", "c", "d", "e", "f", "g", "h", "i"]);
        let f = fehler_von(plan(vec![t]));
        assert!(f.contains("1 bis 8 Kriterien"), "{f}");
        let mut t = ticket("T1", &[], &["a"]);
        t["evidence_requirements"] = json!([{"kind": "source", "source_paths": []}]);
        assert!(fehler_von(plan(vec![t])).contains("genau einen Eintrag je Kriterium"));
        let mut p = gut();
        p["annahmen"] = json!(vec!["a"; 11]);
        assert!(fehler_von(p).contains("höchstens 10"));
    }

    #[test]
    fn vertragsverletzung_wird_als_solche_gemeldet() {
        let mut p = gut();
        p.as_object_mut().unwrap().remove("tickets");
        let f = fehler_von(p);
        assert!(f.contains("plan_ticket"), "{f}");
        let f = plan_pruefen("nur Prosa").unwrap_err();
        assert!(f.contains("kein JSON-Objekt"), "{f}");
    }

    #[test]
    fn reihenfolge_beachtet_abhaengigkeit_und_prioritaet() {
        let mut a = ticket("T1", &["T3"], &["a"]);
        a["prioritaet"] = json!(1);
        let mut b = ticket("T2", &[], &["b"]);
        b["prioritaet"] = json!(3);
        let mut c = ticket("T3", &[], &["c"]);
        c["prioritaet"] = json!(5);
        let plan = plan_aus_json(plan(vec![a, b, c])).unwrap();
        // T2 (Prio 3) vor T3 (Prio 5); T1 haengt von T3 ab.
        assert_eq!(plan.reihenfolge(), ["T2", "T3", "T1"]);
    }
}
