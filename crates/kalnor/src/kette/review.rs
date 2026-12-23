//! Review-Vertrag und Urteil (Spec "Review"), Vertrag `schemas/chain_review.schema.json`.
//!
//! Der **Host** setzt Identitaet und Herkunft ([`HostTeil`]); das **Modell**
//! liefert nur `criteria` (je `(ticket_id, index)`), `findings` und
//! `plan_covers_request` ([`ModellReview`]). Der Host prueft exakte und
//! vollstaendige Abdeckung aller Plan-Kriterien und entscheidet das Urteil
//! ([`urteil`]); Hostbefunde gewinnen immer ueber ein Modell-`pass`.

use std::collections::{BTreeMap, BTreeSet};

use kalnor_protocol::vertrag::{chain_unabhaengig, pruefe_chain_review_modell, pruefe_vertrag};
use serde_json::{Value, json};

use super::plan::{Plan, letztes_json_objekt};

/// Urteil eines Kriteriums.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KriteriumUrteil {
    /// Erfuellt.
    Satisfied,
    /// Nicht erfuellt.
    Unsatisfied,
    /// Nicht entscheidbar; zaehlt wie nicht erfuellt.
    Uncertain,
}

/// Ein Kriterienurteil des Modells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KriteriumErgebnis {
    /// Ticket-ID.
    pub ticket_id: String,
    /// Index des Kriteriums im Ticket.
    pub index: usize,
    /// Urteil.
    pub urteil: KriteriumUrteil,
}

/// Der gepruefte Modell-Teil eines Reviews.
#[derive(Debug, Clone, PartialEq)]
pub struct ModellReview {
    /// Deckt der Plan den Originalauftrag ab?
    pub plan_covers_request: bool,
    /// Je Plan-Kriterium genau ein Urteil, in Planreihenfolge.
    pub kriterien: Vec<KriteriumErgebnis>,
    /// Anzahl der Befunde.
    pub befunde: usize,
    /// Das Dokument des Modell-Teils (kanonisch sortiert nach Plan).
    pub json: Value,
}

impl ModellReview {
    /// Alle Kriterien erfuellt?
    #[must_use]
    pub fn alle_erfuellt(&self) -> bool {
        self.kriterien
            .iter()
            .all(|k| k.urteil == KriteriumUrteil::Satisfied)
    }
}

/// Liest und prueft die Review-Ausgabe eines Modells gegen den Plan: letztes
/// JSON-Objekt, Vertrag (nur Modell-Teil), exakte Abdeckung. Deutsche Meldung.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn kein JSON-Objekt gefunden wird oder [`modell_review_pruefen`] fehlschlaegt.
pub fn modell_review_lesen(modelltext: &str, plan: &Plan) -> Result<ModellReview, String> {
    let json = letztes_json_objekt(modelltext)
        .ok_or_else(|| "Die Antwort enthält kein JSON-Objekt.".to_owned())?;
    modell_review_pruefen(json, plan)
}

/// Wie [`modell_review_lesen`] fuer ein bereits gelesenes Objekt.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn der Vertrag `chain_review` verletzt ist oder die Kriterien den Plan nicht exakt abdecken.
pub fn modell_review_pruefen(json: Value, plan: &Plan) -> Result<ModellReview, String> {
    pruefe_chain_review_modell(&json)
        .map_err(|fehler| format!("Das Review verletzt den Vertrag chain_review: {fehler}"))?;
    let erwartet: BTreeSet<(String, usize)> = plan.kriterien().into_iter().collect();
    let mut gesehen: BTreeMap<(String, usize), (KriteriumUrteil, Value)> = BTreeMap::new();
    let (mut doppelt, mut fremd) = (Vec::new(), Vec::new());
    for eintrag in json["criteria"].as_array().into_iter().flatten() {
        let id = eintrag["ticket_id"].as_str().unwrap_or("").to_owned();
        let index = eintrag["index"].as_u64().unwrap_or(u64::MAX) as usize;
        let schluessel = (id.clone(), index);
        if !erwartet.contains(&schluessel) {
            fremd.push(format!("{id}[{index}]"));
            continue;
        }
        let urteil = match eintrag["verdict"].as_str() {
            Some("satisfied") => KriteriumUrteil::Satisfied,
            Some("unsatisfied") => KriteriumUrteil::Unsatisfied,
            _ => KriteriumUrteil::Uncertain,
        };
        if gesehen
            .insert(schluessel, (urteil, eintrag.clone()))
            .is_some()
        {
            doppelt.push(format!("{id}[{index}]"));
        }
    }
    let fehlend: Vec<String> = erwartet
        .iter()
        .filter(|k| !gesehen.contains_key(*k))
        .map(|(id, index)| format!("{id}[{index}]"))
        .collect();
    let mut probleme = Vec::new();
    for (name, liste) in [
        ("fehlende Kriterien", &fehlend),
        ("doppelte Kriterien", &doppelt),
        ("fremde Kriterien", &fremd),
    ] {
        if !liste.is_empty() {
            let mut gekuerzt = liste.clone();
            gekuerzt.truncate(10);
            probleme.push(format!("{name}: {}", gekuerzt.join(", ")));
        }
    }
    if !probleme.is_empty() {
        return Err(format!(
            "Das Review deckt die Plan-Kriterien nicht genau ab ({})",
            probleme.join("; ")
        ));
    }
    // In Planreihenfolge ordnen.
    let reihenfolge: Vec<(String, usize)> = plan.kriterien();
    let mut kriterien = Vec::new();
    let mut sortiert = Vec::new();
    for schluessel in &reihenfolge {
        if let Some((urteil, wert)) = gesehen.get(schluessel) {
            kriterien.push(KriteriumErgebnis {
                ticket_id: schluessel.0.clone(),
                index: schluessel.1,
                urteil: *urteil,
            });
            sortiert.push(wert.clone());
        }
    }
    let mut ausgabe = json.clone();
    ausgabe["criteria"] = Value::Array(sortiert);
    Ok(ModellReview {
        plan_covers_request: json["plan_covers_request"].as_bool().unwrap_or(false),
        kriterien,
        befunde: json["findings"].as_array().map_or(0, Vec::len),
        json: ausgabe,
    })
}

/// Ein Befund des Hosts; Hostbefunde lassen sich nie durch ein Modell-`pass`
/// aufheben.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostBefund {
    /// Ein Pruefbefehl lief rot (Exit ungleich 0 oder Timeout des Befehls).
    PruefungRot {
        /// Beschriftung des Pruefbefehls.
        label: String,
    },
    /// Pfadverstoss des Kandidaten.
    Pfadverstoss {
        /// Meldung.
        detail: String,
    },
    /// Der echte Arbeitsordner hat sich geaendert.
    BasisGeaendert,
    /// Der Kandidat weicht vom geprueften Stand ab.
    StandAbweichung,
}

impl HostBefund {
    /// `kind` im Vertrag.
    #[must_use]
    pub fn art(&self) -> &'static str {
        match self {
            Self::PruefungRot { .. } => "check_failed",
            Self::Pfadverstoss { .. } => "path_violation",
            Self::BasisGeaendert => "base_changed",
            Self::StandAbweichung => "candidate_mismatch",
        }
    }

    fn detail(&self) -> String {
        match self {
            Self::PruefungRot { label } => format!("Prüfung {label} ist rot"),
            Self::Pfadverstoss { detail } => detail.chars().take(1000).collect(),
            Self::BasisGeaendert => "Der Arbeitsordner hat sich geändert".to_owned(),
            Self::StandAbweichung => "Der Kandidat weicht vom geprüften Stand ab".to_owned(),
        }
    }

    /// Mit einem Reparaturlauf behebbar (nur rote Pruefungen).
    fn reparierbar(&self) -> bool {
        matches!(self, Self::PruefungRot { .. })
    }
}

/// Urteil der Kette ueber einen Review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urteil {
    /// Alles erfuellt, alle Pruefungen gruen.
    Pass,
    /// Wie `Pass`, aber ohne Pruefbefehle.
    PassUnchecked,
    /// Maengel bleiben; Ende (`chain_ready(changes_remaining)`).
    ChangesRemaining,
    /// Maengel mit offener Reparatur: ein Reparaturlauf folgt.
    Repair,
}

impl Urteil {
    /// Name im Vertrag.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::PassUnchecked => "pass_unchecked",
            Self::ChangesRemaining => "changes_remaining",
            Self::Repair => "repair",
        }
    }
}

/// Eingaben der Entscheidung.
#[derive(Debug, Clone, Copy)]
pub struct Entscheidung<'a> {
    /// Der gepruefte Modell-Teil.
    pub modell: &'a ModellReview,
    /// Hostbefunde (rote Pruefungen, Pfadverstoss, Basis- und Standabweichung).
    pub host: &'a [HostBefund],
    /// Zahl der Pruefbefehle der Kette (0: ungeprueft).
    pub pruefbefehle: usize,
    /// Bisher gelaufene Reparaturen.
    pub reparaturen: u64,
    /// Erlaubte Reparaturen (0 oder 1).
    pub max_reparaturen: u64,
}

/// Entscheidet das Urteil gemaess Spec:
///
/// * `pass` verlangt `plan_covers_request`, alle Kriterien `satisfied`, keine
///   Befunde und keine Hostbefunde (alle Pruefungen gruen); ohne Pruefbefehle
///   heisst es `pass_unchecked`.
/// * `plan_covers_request == false` ist ein Planmangel, den eine Reparatur nicht
///   beheben kann: nie `Repair`.
/// * Hostbefunde gewinnen immer ueber ein Modell-`pass`; nicht reparierbare
///   (Pfadverstoss, Basis- und Standabweichung) fuehren nie zu `Repair`.
#[must_use]
pub fn urteil(e: &Entscheidung<'_>) -> Urteil {
    let modell_ok =
        e.modell.plan_covers_request && e.modell.alle_erfuellt() && e.modell.befunde == 0;
    if modell_ok && e.host.is_empty() {
        return if e.pruefbefehle == 0 {
            Urteil::PassUnchecked
        } else {
            Urteil::Pass
        };
    }
    let reparatur_offen = e.reparaturen < e.max_reparaturen;
    let alle_reparierbar = e.host.iter().all(HostBefund::reparierbar);
    if e.modell.plan_covers_request && alle_reparierbar && reparatur_offen {
        Urteil::Repair
    } else {
        Urteil::ChangesRemaining
    }
}

/// Akteur eines Schritts (aus der Schrittfreigabe, nie aus dem Modell-JSON).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Akteur {
    /// Backend.
    pub backend: String,
    /// Modell oder `None` (Standardmodell).
    pub model: Option<String>,
    /// Profil (`backend:modell`).
    pub profile_id: String,
    /// Lauf-ID des Schrittlaufs.
    pub step_run_id: String,
}

/// Referenz auf ein Pruefergebnis im Review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruefRef {
    /// Beschriftung.
    pub label: String,
    /// Hash des argv.
    pub argv_sha256: String,
    /// Hash des vollstaendigen Ausgabestroms.
    pub output_sha256: String,
    /// Gruen (Exit 0, kein Timeout, kein Signal)?
    pub gruen: bool,
}

/// Der Host-Teil eines Reviews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostTeil {
    /// Lauf-ID der Kette.
    pub chain_run_id: String,
    /// Runde (1 oder 2).
    pub round: u64,
    /// Hash des angenommenen Plans.
    pub plan_sha256: String,
    /// Kandidaten-Hash.
    pub candidate_sha256: String,
    /// Hash des vorigen Review-Dokuments, `None` in Runde 1.
    pub prev_review_sha256: Option<String>,
    /// Pruefergebnisse (Referenzen).
    pub pruefungen: Vec<PruefRef>,
    /// Umsetzer (Umsetzen oder Reparieren).
    pub builder: Akteur,
    /// Reviewer.
    pub reviewer: Akteur,
}

fn akteur_json(a: &Akteur) -> Value {
    json!({
        "backend": a.backend,
        "model": a.model,
        "profile_id": a.profile_id,
        "step_run_id": a.step_run_id,
    })
}

/// Baut das vollstaendige `chain_review`-Dokument (Host- und Modell-Teil) und
/// prueft es gegen den Vertrag. Die Unabhaengigkeit von Umsetzer und Reviewer
/// kommt aus den Freigaben (`builder`, `reviewer`), nie aus dem Modell-JSON.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn Umsetzer und Reviewer nicht unabhaengig sind oder das Dokument gegen den Vertrag verstoesst.
pub fn review_dokument(
    host: &HostTeil,
    modell: &ModellReview,
    befunde: &[HostBefund],
    urteil: Urteil,
) -> Result<Value, String> {
    if !chain_unabhaengig(
        &host.builder.backend,
        host.builder.model.as_deref(),
        &host.reviewer.backend,
        host.reviewer.model.as_deref(),
    ) {
        return Err(
            "Reviewer ist vom Umsetzer nicht unabhängig (anderes Backend oder zwei \
             verschiedene, ausdrücklich genannte Modelle nötig)"
                .to_owned(),
        );
    }
    let dokument = json!({
        "schema_version": 0,
        "chain_run_id": host.chain_run_id,
        "round": host.round,
        "plan_sha256": host.plan_sha256,
        "candidate_sha256": host.candidate_sha256,
        "prev_review_sha256": host.prev_review_sha256,
        "check_results": host.pruefungen.iter().map(|p| json!({
            "label": p.label,
            "argv_sha256": p.argv_sha256,
            "output_sha256": p.output_sha256,
            "green": p.gruen,
        })).collect::<Vec<_>>(),
        "builder": akteur_json(&host.builder),
        "reviewer": akteur_json(&host.reviewer),
        "host_findings": befunde.iter().map(|b| json!({"kind": b.art(), "detail": b.detail()})).collect::<Vec<_>>(),
        "verdict": urteil.name(),
        "plan_covers_request": modell.json["plan_covers_request"],
        "criteria": modell.json["criteria"],
        "findings": modell.json["findings"],
    });
    pruefe_vertrag("chain_review", &dokument)
        .map_err(|fehler| format!("Das Review-Dokument verletzt den Vertrag: {fehler}"))?;
    Ok(dokument)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kette::plan::plan_aus_json;

    fn plan() -> Plan {
        let ticket = |id: &str, kriterien: usize| {
            json!({
                "id": id, "titel": "t", "ziel": "z",
                "kriterien": (0..kriterien).map(|i| format!("k{i}")).collect::<Vec<_>>(),
                "prioritaet": 1, "abhaengig_von": [], "source_ref": null,
                "evidence_requirements": (0..kriterien).map(|_| json!({"kind": "source", "source_paths": []})).collect::<Vec<_>>(),
                "execution": {"kind": "code_change", "write_paths": ["src"], "existing_work_item_id": null}
            })
        };
        plan_aus_json(json!({
            "schema_version": 0, "titel": "p", "ziel": "z", "annahmen": [],
            "tickets": [ticket("T1", 2), ticket("T2", 1)]
        }))
        .unwrap()
    }

    fn kriterium(id: &str, index: usize, urteil: &str) -> Value {
        json!({"ticket_id": id, "index": index, "verdict": urteil, "reason": "weil"})
    }

    fn modell(deckt: bool, kriterien: Vec<Value>, befunde: Vec<Value>) -> Value {
        json!({"plan_covers_request": deckt, "criteria": kriterien, "findings": befunde})
    }

    fn alle_ok() -> Vec<Value> {
        vec![
            kriterium("T1", 0, "satisfied"),
            kriterium("T1", 1, "satisfied"),
            kriterium("T2", 0, "satisfied"),
        ]
    }

    fn befund() -> Value {
        json!({"severity": "high", "path": "src/a.rs", "line": null, "message": "m", "repair_goal": "g"})
    }

    #[test]
    fn exakte_abdeckung_wird_in_planreihenfolge_angenommen() {
        let mut durcheinander = alle_ok();
        durcheinander.reverse();
        let m = modell_review_pruefen(modell(true, durcheinander, vec![]), &plan()).unwrap();
        assert!(m.alle_erfuellt() && m.plan_covers_request);
        let ids: Vec<(&str, usize)> = m
            .kriterien
            .iter()
            .map(|k| (k.ticket_id.as_str(), k.index))
            .collect();
        assert_eq!(ids, [("T1", 0), ("T1", 1), ("T2", 0)]);
        assert_eq!(m.json["criteria"][0]["ticket_id"], "T1");
    }

    #[test]
    fn fehlende_doppelte_und_fremde_kriterien_werden_abgelehnt() {
        let p = plan();
        // fehlend
        let f =
            modell_review_pruefen(modell(true, alle_ok()[..2].to_vec(), vec![]), &p).unwrap_err();
        assert!(f.contains("fehlende Kriterien: T2[0]"), "{f}");
        // doppelt
        let mut doppelt = alle_ok();
        doppelt.push(kriterium("T1", 0, "unsatisfied"));
        let f = modell_review_pruefen(modell(true, doppelt, vec![]), &p).unwrap_err();
        assert!(f.contains("doppelte Kriterien: T1[0]"), "{f}");
        // fremd: unbekanntes Ticket und Index ausserhalb
        let mut fremd = alle_ok();
        fremd.push(kriterium("T9", 0, "satisfied"));
        fremd.push(kriterium("T2", 1, "satisfied"));
        let f = modell_review_pruefen(modell(true, fremd, vec![]), &p).unwrap_err();
        assert!(f.contains("fremde Kriterien: T9[0], T2[1]"), "{f}");
    }

    #[test]
    fn vertragsverletzungen_des_modellteils_werden_abgelehnt() {
        let p = plan();
        // plan_covers_request fehlt.
        let mut ohne = modell(true, alle_ok(), vec![]);
        ohne.as_object_mut().unwrap().remove("plan_covers_request");
        assert!(
            modell_review_pruefen(ohne, &p)
                .unwrap_err()
                .contains("chain_review")
        );
        // Das Modell darf kein Urteil setzen.
        let mut mit_urteil = modell(true, alle_ok(), vec![]);
        mit_urteil["verdict"] = json!("pass");
        assert!(modell_review_pruefen(mit_urteil, &p).is_err());
        // Unbekanntes Urteil.
        let schlecht = modell(true, vec![kriterium("T1", 0, "maybe")], vec![]);
        assert!(modell_review_pruefen(schlecht, &p).is_err());
        assert!(
            modell_review_lesen("nur Text", &p)
                .unwrap_err()
                .contains("kein JSON-Objekt")
        );
    }

    #[test]
    fn modelltext_mit_codeblock_wird_gelesen() {
        let text = format!(
            "Hier mein Review:\n```json\n{}\n```\n",
            modell(true, alle_ok(), vec![])
        );
        assert!(modell_review_lesen(&text, &plan()).unwrap().alle_erfuellt());
    }

    fn eingabe<'a>(
        m: &'a ModellReview,
        host: &'a [HostBefund],
        pruef: usize,
        rep: u64,
        max: u64,
    ) -> Entscheidung<'a> {
        Entscheidung {
            modell: m,
            host,
            pruefbefehle: pruef,
            reparaturen: rep,
            max_reparaturen: max,
        }
    }

    #[test]
    fn urteil_pass_nur_wenn_alles_stimmt_und_unchecked_ohne_pruefbefehle() {
        let p = plan();
        let ok = modell_review_pruefen(modell(true, alle_ok(), vec![]), &p).unwrap();
        assert_eq!(urteil(&eingabe(&ok, &[], 2, 0, 1)), Urteil::Pass);
        assert_eq!(urteil(&eingabe(&ok, &[], 0, 0, 1)), Urteil::PassUnchecked);
    }

    #[test]
    fn hostbefunde_gewinnen_ueber_modell_pass() {
        let p = plan();
        let ok = modell_review_pruefen(modell(true, alle_ok(), vec![]), &p).unwrap();
        let rot = [HostBefund::PruefungRot {
            label: "Tests".into(),
        }];
        assert_eq!(urteil(&eingabe(&ok, &rot, 1, 0, 1)), Urteil::Repair);
        assert_eq!(
            urteil(&eingabe(&ok, &rot, 1, 1, 1)),
            Urteil::ChangesRemaining
        );
        assert_eq!(
            urteil(&eingabe(&ok, &rot, 1, 0, 0)),
            Urteil::ChangesRemaining
        );
        // Nicht reparierbare Hostbefunde fuehren nie zu Repair.
        for fatal in [
            HostBefund::Pfadverstoss { detail: "x".into() },
            HostBefund::BasisGeaendert,
            HostBefund::StandAbweichung,
        ] {
            assert_eq!(
                urteil(&eingabe(&ok, &[fatal], 1, 0, 1)),
                Urteil::ChangesRemaining
            );
        }
    }

    #[test]
    fn maengel_fuehren_zu_repair_dann_zu_changes_remaining() {
        let p = plan();
        let mut kr = alle_ok();
        kr[1] = kriterium("T1", 1, "unsatisfied");
        let mangel = modell_review_pruefen(modell(true, kr.clone(), vec![]), &p).unwrap();
        assert_eq!(urteil(&eingabe(&mangel, &[], 1, 0, 1)), Urteil::Repair);
        assert_eq!(
            urteil(&eingabe(&mangel, &[], 1, 1, 1)),
            Urteil::ChangesRemaining
        );
        // uncertain zaehlt wie unsatisfied.
        kr[1] = kriterium("T1", 1, "uncertain");
        let unsicher = modell_review_pruefen(modell(true, kr, vec![]), &p).unwrap();
        assert_eq!(urteil(&eingabe(&unsicher, &[], 1, 0, 1)), Urteil::Repair);
        // Befunde allein (alles satisfied) sind ein Mangel.
        let befunde = modell_review_pruefen(modell(true, alle_ok(), vec![befund()]), &p).unwrap();
        assert_eq!(urteil(&eingabe(&befunde, &[], 1, 0, 1)), Urteil::Repair);
    }

    #[test]
    fn plan_deckt_auftrag_nicht_ab_gibt_nie_reparatur() {
        let p = plan();
        let luecke = modell_review_pruefen(modell(false, alle_ok(), vec![]), &p).unwrap();
        assert_eq!(
            urteil(&eingabe(&luecke, &[], 1, 0, 1)),
            Urteil::ChangesRemaining
        );
        // Auch mit sonst allem erfuellt, auch ohne Pruefbefehle: kein pass.
        assert_eq!(
            urteil(&eingabe(&luecke, &[], 0, 0, 1)),
            Urteil::ChangesRemaining
        );
        let rot = [HostBefund::PruefungRot { label: "T".into() }];
        assert_eq!(
            urteil(&eingabe(&luecke, &rot, 1, 0, 1)),
            Urteil::ChangesRemaining
        );
    }

    fn host() -> HostTeil {
        HostTeil {
            chain_run_id: "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            round: 1,
            plan_sha256: "1".repeat(64),
            candidate_sha256: "2".repeat(64),
            prev_review_sha256: None,
            pruefungen: vec![PruefRef {
                label: "Tests".into(),
                argv_sha256: "3".repeat(64),
                output_sha256: "4".repeat(64),
                gruen: true,
            }],
            builder: Akteur {
                backend: "claude".into(),
                model: Some("claude-sonnet-5-5".into()),
                profile_id: "claude:claude-sonnet-5-5".into(),
                step_run_id: "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            },
            reviewer: Akteur {
                backend: "codex".into(),
                model: None,
                profile_id: "codex".into(),
                step_run_id: "run_cccccccccccccccccccccccccccccccc".into(),
            },
        }
    }

    #[test]
    fn review_dokument_ist_vertragsgerecht_und_verdict_kommt_vom_host() {
        let p = plan();
        let m = modell_review_pruefen(modell(true, alle_ok(), vec![]), &p).unwrap();
        let dok = review_dokument(&host(), &m, &[], Urteil::Pass).unwrap();
        assert_eq!(dok["verdict"], "pass");
        assert_eq!(pruefe_vertrag("chain_review", &dok), Ok(()));
        // pass trotz rotem Hostbefund: der Vertrag lehnt das Dokument ab.
        let rot = [HostBefund::PruefungRot {
            label: "Tests".into(),
        }];
        assert!(review_dokument(&host(), &m, &rot, Urteil::Pass).is_err());
        // pass_unchecked mit Pruefungen: abgelehnt.
        assert!(review_dokument(&host(), &m, &[], Urteil::PassUnchecked).is_err());
        // Runde 2 braucht prev_review_sha256.
        let mut h2 = host();
        h2.round = 2;
        assert!(review_dokument(&h2, &m, &[], Urteil::Pass).is_err());
        h2.prev_review_sha256 = Some("a".repeat(64));
        assert!(review_dokument(&h2, &m, &[], Urteil::Pass).is_ok());
    }

    #[test]
    fn unabhaengigkeit_kommt_aus_den_freigaben() {
        let p = plan();
        let m = modell_review_pruefen(modell(true, alle_ok(), vec![]), &p).unwrap();
        let mut h = host();
        h.reviewer.backend = "claude".into();
        h.reviewer.model = Some("claude-sonnet-5-5".into());
        assert!(
            review_dokument(&h, &m, &[], Urteil::Pass)
                .unwrap_err()
                .contains("unabhängig")
        );
        // Lokal: gleiches Backend, aber zwei ausdrueckliche Modelle.
        h.builder.backend = "local".into();
        h.reviewer.backend = "local".into();
        h.builder.model = Some("qwen3:8b".into());
        h.reviewer.model = Some("llama3:8b".into());
        assert!(review_dokument(&h, &m, &[], Urteil::Pass).is_ok());
        // Lokal ohne Reviewer-Modell: nicht nachweisbar.
        h.reviewer.model = None;
        assert!(review_dokument(&h, &m, &[], Urteil::Pass).is_err());
    }

    #[test]
    fn repair_dokument_mit_befunden_ist_gueltig() {
        let p = plan();
        let m = modell_review_pruefen(modell(true, alle_ok(), vec![befund()]), &p).unwrap();
        let dok = review_dokument(&host(), &m, &[], Urteil::Repair).unwrap();
        assert_eq!(dok["verdict"], "repair");
        assert_eq!(dok["findings"].as_array().unwrap().len(), 1);
    }
}
