//! Anzeige einer Kette (`kalnor chain status`): Schritte, Runden, Urteil, Kosten,
//! Plan, Pruefergebnisse und Review je Kriterium, gelesen aus den Ketten-Ereignissen
//! und den Ereignissen der Schrittlaeufe. Die JSON-Form ist die Schnittstelle
//! (englische Schluessel); der Text ist deutsch.

use kalnor_ledger::preise::PreisTabelle;
use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protocol::ereignis::{
    Ereignis, KettenAusgang, KettenSchritt, KettenUrteil, RoutingAnlass,
};
use kalnor_protocol::{Payload, RunId, Wert};
use serde_json::{Value, json};

use super::schritt::{Kosten, laufkosten};
use crate::befehle::{billing_modus, gemeldete_laufkosten};
use kalnor_ledger::bericht::FeldSumme;
use kalnor_ledger::projektion::BillingModus;

/// Ereignisse je Lauf, pro Lauf hoechstens einmal aus dem Ledger geladen
/// (Status, Disposition und Auswertung teilen sich die Schrittlaeufe).
pub struct LaufCache<'a> {
    ledger: &'a SqliteLedger,
    streng: bool,
    map: std::cell::RefCell<std::collections::HashMap<String, std::rc::Rc<Vec<Ereignis>>>>,
}

impl<'a> LaufCache<'a> {
    /// Toleranter Cache fuer die Anzeige: ein Lesefehler eines Schrittlaufs
    /// ergibt dort leere Ereignisse (siehe [`LaufCache::schrittlauf`]).
    #[must_use]
    pub fn neu(ledger: &'a SqliteLedger) -> Self {
        Self {
            ledger,
            streng: false,
            map: std::cell::RefCell::default(),
        }
    }

    /// Strenger Cache: jeder Lesefehler eines Schrittlaufs ist ein Fehler.
    #[must_use]
    pub fn streng(ledger: &'a SqliteLedger) -> Self {
        Self {
            streng: true,
            ..Self::neu(ledger)
        }
    }

    /// Das Ledger hinter dem Cache (fuer Zustandsabfragen).
    #[must_use]
    pub fn ledger(&self) -> &'a SqliteLedger {
        self.ledger
    }

    /// Ereignisse eines Laufs; geladen wird nur beim ersten Zugriff.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurueck, wenn die Ereignisse des Laufs nicht aus dem Ledger gelesen werden koennen.
    pub fn lauf(&self, run: &RunId) -> Result<std::rc::Rc<Vec<Ereignis>>, String> {
        if let Some(e) = self.map.borrow().get(run.as_str()) {
            return Ok(e.clone());
        }
        let e = std::rc::Rc::new(
            self.ledger
                .ereignisse_gefiltert(run)
                .map_err(|f| f.to_string())?,
        );
        self.map
            .borrow_mut()
            .insert(run.as_str().to_owned(), e.clone());
        Ok(e)
    }

    /// Ereignisse eines Schrittlaufs einer Kette. Tolerant ersetzt ein Lesefehler
    /// sie durch eine leere Liste (die Anzeige bleibt nutzbar), streng ist er ein
    /// Fehler.
    ///
    /// # Errors
    ///
    /// Gibt im strengen Modus einen Fehler zurueck, wenn der Schrittlauf nicht aus dem Ledger gelesen werden kann.
    pub fn schrittlauf(&self, run: &RunId) -> Result<std::rc::Rc<Vec<Ereignis>>, String> {
        match self.lauf(run) {
            Err(_) if !self.streng => Ok(std::rc::Rc::default()),
            ergebnis => ergebnis,
        }
    }
}

/// Ist das ein Ketten-Lauf (Backend `chain`)?
#[must_use]
pub fn ist_kette(ereignisse: &[Ereignis]) -> bool {
    ereignisse
        .iter()
        .any(|e| matches!(&e.payload, Payload::RunStarted(g) if g.backend == "chain"))
}

fn schritt_text(s: KettenSchritt) -> &'static str {
    match s {
        KettenSchritt::Plan => "plan",
        KettenSchritt::Implement => "implement",
        KettenSchritt::Check => "check",
        KettenSchritt::Review => "review",
        KettenSchritt::Repair => "repair",
    }
}

fn ausgang_text(a: KettenAusgang) -> &'static str {
    match a {
        KettenAusgang::Ok => "ok",
        KettenAusgang::InvalidOutput => "invalid_output",
        KettenAusgang::PathViolation => "path_violation",
        KettenAusgang::CheckFailed => "check_failed",
        KettenAusgang::Error => "error",
        KettenAusgang::Timeout => "timeout",
        KettenAusgang::Cancelled => "cancelled",
    }
}

fn urteil_text(u: KettenUrteil) -> &'static str {
    match u {
        KettenUrteil::Pass => "pass",
        KettenUrteil::PassUnchecked => "pass_unchecked",
        KettenUrteil::ChangesRemaining => "changes_remaining",
    }
}

/// Abrechnungsart eines Schrittlaufs fuer die Anzeige.
fn abrechnung_text(modus: BillingModus) -> &'static str {
    match modus {
        BillingModus::SubscriptionSeat => "subscription",
        BillingModus::Local => "local",
        _ => "api",
    }
}

/// Kosten eines Schritts: `known_micro_usd`/`unknown` sind die berechneten API-Kosten
/// (Abo und lokal kosten 0), `billing` die Abrechnungsart, `reported_micro_usd` der
/// vom Backend gemeldete Gegenwert (`run_finished`), sonst `null`.
fn schritt_kosten_json(k: Kosten, modus: BillingModus, gemeldet: FeldSumme) -> Value {
    json!({
        "known_micro_usd": k.bekannt,
        "unknown": k.unbekannt,
        "billing": abrechnung_text(modus),
        "reported_micro_usd": (gemeldet.unbekannt == 0 && gemeldet.bekannt > 0).then_some(gemeldet.bekannt),
    })
}

/// Schicksal der Aenderungen einer Kette: `applied`/`discarded` nach dem juengsten
/// `changes_applied`/`changes_discarded` der Mitgliedslaeufe mit derselben
/// Arbeitskopie (`session_id` = `workcopy_id`), sonst `open`.
pub fn disposition(cache: &LaufCache, laeufe: &[RunId], workcopy_id: Option<&str>) -> &'static str {
    let Some(wc) = workcopy_id else {
        return "open";
    };
    // Schluessel: geparste Zeit, dann Ledger-seq; Reihenfolge der Laeufe bei Gleichstand.
    type Schluessel = (Option<time::OffsetDateTime>, u64);
    let mut juengster: Option<(Schluessel, &'static str)> = None;
    for id in laeufe {
        let Ok(ereignisse) = cache.lauf(id) else {
            continue;
        };
        for e in ereignisse.iter() {
            let art = match &e.payload {
                Payload::ChangesApplied(a) if a.session_id == wc => {
                    if a.partial == Some(true) {
                        "open"
                    } else {
                        "applied"
                    }
                }
                Payload::ChangesDiscarded(v) if v.session_id == wc => "discarded",
                _ => continue,
            };
            let key: Schluessel = (zeit(&e.ts), e.seq);
            if juengster.as_ref().is_none_or(|(k, _)| key >= *k) {
                juengster = Some((key, art));
            }
        }
    }
    juengster.map_or("open", |(_, art)| art)
}

/// Startzeit einer Kette (eine Definition fuer Auswahl, Sortierung, `--since` und die
/// Ausgabe `started` des Berichts): `run_started` der Kette, sonst das erste Ereignis.
#[must_use]
pub fn startzeit(ereignisse: &[Ereignis]) -> Option<&str> {
    ereignisse
        .iter()
        .find(|e| matches!(e.payload, Payload::RunStarted(_)))
        .or_else(|| ereignisse.first())
        .map(|e| e.ts.as_str())
}

/// RFC3339-Zeitstempel als Zeitpunkt (Nachkommastellen beliebig).
#[must_use]
pub fn zeit(ts: &str) -> Option<time::OffsetDateTime> {
    time::OffsetDateTime::parse(ts, &time::format_description::well_known::Rfc3339).ok()
}

/// Alle Laeufe, die zu `run` gehoeren: ist `run` eine Kette, sie selbst und alle
/// Schrittlaeufe (`task_submitted.parent_run_id` = Ketten-ID); sonst nur `run`.
pub fn mitglieder(ledger: &SqliteLedger, run: &str) -> std::collections::HashSet<String> {
    let mut menge = std::collections::HashSet::from([run.to_owned()]);
    let Ok(id) = RunId::parse(run) else {
        return menge;
    };
    if !ledger.ereignisse(&id).is_ok_and(|e| ist_kette(&e)) {
        return menge;
    }
    if let Ok(alle) = ledger.lauf_ids() {
        for kandidat in alle {
            let Ok(e) = ledger.ereignisse(&kandidat) else {
                continue;
            };
            let gehoert = e.iter().any(|x| {
                matches!(&x.payload, Payload::TaskSubmitted(t) if t.parent_run_id.as_deref() == Some(run))
            });
            if gehoert {
                menge.insert(kandidat.as_str().to_owned());
            }
        }
    }
    menge
}

/// Ketten-Lauf-IDs, neueste zuerst (aus dem Ordner `chains/` und dem Ledger).
pub fn ketten_ids(ledger: &SqliteLedger, daten: &std::path::Path) -> Vec<RunId> {
    let mut ids: Vec<RunId> = Vec::new();
    if let Ok(eintraege) = std::fs::read_dir(daten.join(super::dateien::KETTEN_ORDNER)) {
        for eintrag in eintraege.flatten() {
            let name = eintrag.file_name().to_string_lossy().into_owned();
            if let Ok(id) = RunId::parse(&name)
                && ledger.zustand(&id).is_ok()
            {
                ids.push(id);
            }
        }
    }
    // Laeufe ohne Ketten-Ordner (etwa kopiertes Ledger): ueber das Backend finden.
    if let Ok(alle) = ledger.lauf_ids() {
        for id in alle {
            if ids.iter().any(|b| b.as_str() == id.as_str()) {
                continue;
            }
            if let Ok(e) = ledger.ereignisse(&id)
                && ist_kette(&e)
            {
                ids.push(id);
            }
        }
    }
    ids.sort_by(|a, b| b.as_str().cmp(a.as_str()));
    ids
}

/// Kurzform fuer die Liste der Ketten.
pub fn zeile_json(ledger: &SqliteLedger, run: &RunId, preise: &PreisTabelle) -> Option<Value> {
    let status = status_json(ledger, run, preise).ok()?;
    Some(json!({
        "run_id": status["run_id"],
        "state": status["state"],
        "status": status["status"],
        "verdict": status["verdict"],
        "disposition": status["disposition"],
        "started": status["started"],
        "cwd": status["cwd"],
        "class": status["class"],
        "cost": status["cost"],
    }))
}

/// Vollstaendiger Status einer Kette als JSON.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn der Lauf nicht geladen werden kann oder keine Kette ist.
pub fn status_json(
    ledger: &SqliteLedger,
    run: &RunId,
    preise: &PreisTabelle,
) -> Result<Value, String> {
    status_json_mit(&LaufCache::neu(ledger), run, preise)
}

/// Wie [`status_json`], mit geteiltem Ereignis-Cache.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn die Ereignisse nicht geladen werden koennen oder der Lauf keine Kette ist.
pub fn status_json_mit(
    cache: &LaufCache,
    run: &RunId,
    preise: &PreisTabelle,
) -> Result<Value, String> {
    let ledger = cache.ledger();
    let ereignisse = cache.lauf(run)?;
    if !ist_kette(&ereignisse) {
        return Err(format!("{run} ist keine Kette"));
    }
    let zustand = ledger
        .zustand(run)
        .map(|z| z.zustand)
        .unwrap_or_else(|_| "unknown".to_owned());
    let mut ausgabe = json!({
        "run_id": run.as_str(),
        "state": zustand,
        "started": startzeit(&ereignisse),
        "task": Value::Null,
        "cwd": Value::Null,
        "workcopy_id": Value::Null,
        "class": Value::Null,
        "roles": Value::Null,
        "router": Value::Null,
        "budget_micro_usd": Value::Null,
        "max_repairs": Value::Null,
        "check_set_sha256": Value::Null,
        "base_tree_sha256": Value::Null,
        "status": Value::Null,
        "detail": Value::Null,
        "plan": Value::Null,
        "plan_approval": Value::Null,
        "plan_rejected": Value::Null,
        "waves": Value::Null,
        "steps": [],
        "checks": [],
        "reviews": [],
        "ready": Value::Null,
        "escalation_blocked": Value::Null,
        "waiting": Value::Null,
        "verdict": Value::Null,
        "disposition": Value::Null,
    });
    let mut zustand_sammler = StatusSammler::neu(&mut ausgabe);
    for e in ereignisse.iter() {
        zustand_sammler.verarbeite(e, &mut ausgabe);
    }
    let StatusSammler {
        mut schritte,
        mut pruefungen,
        mut reviews,
        review_ungueltig,
        plan,
        wartet,
        ..
    } = zustand_sammler;
    // Wartend ist nur eine lebende Kette; nach Ende oder Absturz (`recover`) steht dort nichts.
    if ausgabe["state"] == "running" && ausgabe["status"].is_null() {
        ausgabe["waiting"] = wartet.unwrap_or(Value::Null);
    }
    if ausgabe["verdict"].is_null() && review_ungueltig >= 2 {
        ausgabe["verdict"] = json!("unreviewed");
    }
    let (gesamt, abo_schritte, lokal_schritte, abo_gemeldet) =
        schritte_anreichern(cache, &mut schritte, preise, ausgabe["state"].as_str())?;
    kostenart_wechsel_ergaenzen(&mut schritte);
    if let Some(plan) = &plan {
        review_kriterien_ergaenzen(&mut reviews, plan);
    }
    pruefungen_nummerieren(&mut pruefungen);
    if !ausgabe["ready"].is_null() {
        let workcopy = ausgabe["workcopy_id"].as_str().map(str::to_owned);
        let mut laeufe: Vec<RunId> = vec![run.clone()];
        laeufe.extend(
            schritte
                .iter()
                .filter_map(|s| s["step_run_id"].as_str().and_then(|r| RunId::parse(r).ok())),
        );
        ausgabe["disposition"] = json!(disposition(cache, &laeufe, workcopy.as_deref()));
    }
    if ausgabe["router"].is_object() {
        let blockiert = [&ausgabe["ready"]["note"], &ausgabe["detail"]]
            .into_iter()
            .find_map(|t| t.as_str().and_then(eskalation_blockiert_grund));
        eskalation_ergaenzen(&mut schritte, &pruefungen, blockiert.as_deref());
        ausgabe["escalation_blocked"] = json!(blockiert);
    }
    ausgabe["steps"] = Value::Array(schritte);
    ausgabe["checks"] = Value::Array(pruefungen);
    ausgabe["reviews"] = Value::Array(reviews);
    ausgabe["cost"] = json!({
        "known_micro_usd": gesamt.bekannt,
        "unknown": gesamt.unbekannt,
        "subscription_steps": abo_schritte,
        "local_steps": lokal_schritte,
        "reported_micro_usd": (abo_gemeldet > 0).then_some(abo_gemeldet),
    });
    ausgabe["acceptance"] = abnahme_ableiten(&ausgabe);
    Ok(ausgabe)
}

struct StatusSammler {
    schritte: Vec<Value>,
    pruefungen: Vec<Value>,
    reviews: Vec<Value>,
    pruef_runde: u64,
    review_ungueltig: u32,
    plan: Option<Value>,
    nach_ausfall: Option<Value>,
    wartet: Option<Value>,
}

impl StatusSammler {
    fn neu(_ausgabe: &mut Value) -> Self {
        Self {
            schritte: Vec::new(),
            pruefungen: Vec::new(),
            reviews: Vec::new(),
            pruef_runde: 0,
            review_ungueltig: 0,
            plan: None,
            nach_ausfall: None,
            wartet: None,
        }
    }

    fn verarbeite(&mut self, e: &Ereignis, ausgabe: &mut Value) {
        match &e.payload {
            Payload::TaskSubmitted(t) => ausgabe["task"] = json!(t.prompt),
            Payload::RoutingDecision(r) => {
                self.nach_ausfall = match (&r.reason, &r.after_failure) {
                    (Some(grund @ (RoutingAnlass::Sidestep | RoutingAnlass::Repeat)), Some(f)) => {
                        Some(json!({
                            "reason": grund.name(),
                            "step_run_id": f.step_run_id,
                            "class": f.class.name(),
                        }))
                    }
                    _ => None,
                };
            }
            Payload::ChainWait(w) => {
                self.wartet = Some(json!({
                    "step": schritt_text(w.step),
                    "attempt": w.attempt,
                    "backend": w.backend,
                    "class": w.class.name(),
                    "until": w.until,
                }));
            }
            Payload::ChainStepReset(r) => {
                let letzter = self
                    .schritte
                    .iter_mut()
                    .rev()
                    .find(|x| x["step"] == schritt_text(r.step) && x["attempt"] == r.attempt);
                if let Some(eintrag) = letzter {
                    eintrag["reset_files"] = json!(r.files);
                }
            }
            Payload::RunStarted(g) => {
                if let Wert::Bekannt(cwd) = &g.cwd {
                    ausgabe["cwd"] = json!(cwd);
                }
                ausgabe["workcopy_id"] = json!(g.workcopy_id);
            }
            Payload::ChainStarted(k) => {
                ausgabe["class"] = json!(k.class);
                ausgabe["roles"] = serde_json::to_value(&k.roles).unwrap_or(Value::Null);
                ausgabe["router"] = serde_json::to_value(&k.router).unwrap_or(Value::Null);
                ausgabe["budget_micro_usd"] = json!(k.budget_micro_usd);
                ausgabe["max_repairs"] = json!(k.max_repairs);
                ausgabe["check_set_sha256"] = json!(k.check_set_sha256);
                ausgabe["base_tree_sha256"] = json!(k.base_tree_sha256);
            }
            Payload::ChainStepStarted(s) => self.schritt_gestartet(e, s),
            Payload::ChainStepFinished(s) => self.schritt_beendet(e, s),
            Payload::ChainPlanAccepted(p) => {
                self.plan = Some(p.plan.clone());
                let text = plan_lesbar(&p.plan);
                ausgabe["plan"] = json!({
                    "plan_sha256": p.plan_sha256,
                    "document": p.plan,
                    "text": text,
                    "path": Value::Null,
                });
            }
            Payload::ChainPlanRejected(p) => ausgabe["plan_rejected"] = json!(p.reason),
            Payload::CheckResult(c) => {
                self.pruefungen.push(json!({
                    "round": self.pruef_runde,
                    "label": c.label,
                    "green": c.exit_code == Some(0) && !c.timed_out && c.signal.is_none(),
                    "exit_code": c.exit_code,
                    "signal": c.signal,
                    "timed_out": c.timed_out,
                    "duration_ms": c.duration_ms,
                    "truncated": c.truncated,
                    "output_sha256": c.output_sha256,
                    "candidate_sha256": c.candidate_sha256,
                }));
            }
            Payload::ReviewRecorded(r) => self.reviews.push(r.review.clone()),
            Payload::ChainReady(r) => {
                ausgabe["ready"] = json!({
                    "verdict": urteil_text(r.verdict),
                    "candidate_sha256": r.candidate_sha256,
                    "changed_paths": r.changed_paths,
                    "repairs": r.repairs,
                    "note": r.note,
                });
                ausgabe["verdict"] = json!(urteil_text(r.verdict));
            }
            Payload::RunFinished(b) => {
                ausgabe["status"] = serde_json::to_value(b.status).unwrap_or(Value::Null);
                ausgabe["detail"] = match &b.detail {
                    Wert::Bekannt(t) => json!(t),
                    Wert::Unbekannt => Value::Null,
                };
            }
            _ => {}
        }
    }

    fn schritt_gestartet(
        &mut self,
        e: &Ereignis,
        s: &kalnor_protocol::ereignis::KetteSchrittGestartet,
    ) {
        if s.step == KettenSchritt::Check {
            self.pruef_runde = s.attempt;
        }
        let mut eintrag = json!({
            "step": schritt_text(s.step),
            "attempt": s.attempt,
            "step_run_id": s.step_run_id,
            "grant_sha256": s.grant_sha256,
            "started": e.ts,
            "finished": Value::Null,
            "outcome": Value::Null,
            "candidate_sha256": Value::Null,
        });
        self.wartet = None;
        if let Some(f) = self.nach_ausfall.take() {
            eintrag["after_failure"] = f;
        }
        if let Some(r) = &s.role_spec {
            eintrag["backend"] = json!(r.backend);
            eintrag["model"] = json!(r.model);
            eintrag["effort"] = json!(r.effort);
        }
        self.schritte.push(eintrag);
    }

    fn schritt_beendet(
        &mut self,
        e: &Ereignis,
        s: &kalnor_protocol::ereignis::KetteSchrittBeendet,
    ) {
        let offen = self.schritte.iter_mut().rev().find(|x| {
            x["step"] == schritt_text(s.step) && x["attempt"] == s.attempt && x["outcome"].is_null()
        });
        if let Some(eintrag) = offen {
            eintrag["outcome"] = json!(ausgang_text(s.outcome));
            eintrag["finished"] = json!(e.ts);
            eintrag["candidate_sha256"] = json!(s.candidate_sha256);
            if let Some(klasse) = s.failure_class {
                eintrag["failure_class"] = json!(klasse.name());
            }
            if let Some(entfernt) = &s.ignored_removed {
                eintrag["ignored_removed"] = json!(entfernt);
            }
        }
        if s.step == KettenSchritt::Review && s.outcome == KettenAusgang::InvalidOutput {
            self.review_ungueltig += 1;
        }
    }
}

fn schritte_anreichern(
    cache: &LaufCache,
    schritte: &mut [Value],
    preise: &PreisTabelle,
    ketten_zustand: Option<&str>,
) -> Result<(Kosten, u64, u64, u64), String> {
    let ledger = cache.ledger();
    let mut gesamt = Kosten::default();
    let mut abo_schritte = 0_u64;
    let mut lokal_schritte = 0_u64;
    let mut abo_gemeldet = 0_u64;
    for eintrag in schritte {
        let Some(id) = eintrag["step_run_id"]
            .as_str()
            .and_then(|s| RunId::parse(s).ok())
        else {
            continue;
        };
        let e = cache.schrittlauf(&id)?;
        let kosten = laufkosten(&e, preise);
        let modus = billing_modus(&e);
        let gemeldet = gemeldete_laufkosten(&e);
        gesamt = gesamt.plus(kosten);
        match modus {
            BillingModus::SubscriptionSeat => {
                abo_schritte += 1;
                if gemeldet.unbekannt == 0 {
                    abo_gemeldet = abo_gemeldet.saturating_add(gemeldet.bekannt);
                }
            }
            BillingModus::Local => lokal_schritte += 1,
            _ => {}
        }
        let zustand = ledger
            .zustand(&id)
            .map_or_else(|_| "unknown".to_owned(), |z| z.zustand);
        eintrag["state"] = json!(zustand);
        eintrag["cost"] = schritt_kosten_json(kosten, modus, gemeldet);
        if let Some(g) = e.iter().find_map(|x| match &x.payload {
            Payload::RunStarted(g) => Some(g),
            _ => None,
        }) {
            eintrag["backend"] = json!(g.backend);
            eintrag["model"] = match &g.model {
                Wert::Bekannt(m) => json!(m),
                Wert::Unbekannt => Value::Null,
            };
            eintrag["effort"] = json!(g.effort);
        }
        if eintrag["outcome"].is_null() && ketten_zustand == Some("unknown") {
            eintrag["outcome"] = json!("orphaned");
        }
    }
    Ok((gesamt, abo_schritte, lokal_schritte, abo_gemeldet))
}

fn review_kriterien_ergaenzen(reviews: &mut [Value], plan: &Value) {
    for review in reviews {
        let Some(liste) = review["criteria"].as_array_mut() else {
            continue;
        };
        for k in liste {
            let text = plan["tickets"]
                .as_array()
                .and_then(|t| t.iter().find(|x| x["id"] == k["ticket_id"]))
                .and_then(|t| {
                    let list = t
                        .get("criteria")
                        .or_else(|| t.get("kriterien"))
                        .unwrap_or(&Value::Null);
                    list.get(k["index"].as_u64().unwrap_or(u64::MAX) as usize)
                })
                .cloned();
            if let Some(text) = text {
                k["criterion"] = text;
            }
        }
    }
}

fn pruefungen_nummerieren(pruefungen: &mut [Value]) {
    let mut je_runde: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();
    for pruefung in pruefungen {
        let runde = pruefung["round"].as_u64().unwrap_or(0);
        let nr = je_runde.entry(runde).or_insert(0);
        *nr += 1;
        pruefung["index"] = json!(*nr);
    }
}

/// Leitet eine strukturierte Abnahme- und Beleguebersicht (`revision`,
/// `checks`, `review`, `missing_evidence`) rein aus dem Kettenstatus ab.
#[allow(clippy::type_complexity)]
fn review_abnahme(
    letztes_review: Option<&Value>,
    review_candidate: Option<&str>,
    candidate: Option<&str>,
    verdict: Option<&str>,
) -> (
    &'static str,
    Option<String>,
    Option<String>,
    Option<u64>,
    bool,
    u64,
    u64,
    u64,
) {
    let Some(r) = letztes_review else {
        let mode = if verdict == Some("unreviewed") {
            "invalid"
        } else {
            "missing"
        };
        return (mode, None, None, None, false, 0, 0, 0);
    };
    let backend = r["reviewer"]["backend"].as_str().unwrap_or("");
    let profile_id = r["reviewer"]["profile_id"].as_str().map(str::to_owned);
    let mode = if backend == "host" && profile_id.as_deref() == Some("fast-check") {
        "fast_host_only"
    } else {
        "independent"
    };
    let stale = matches!((review_candidate, candidate), (Some(a), Some(b)) if a != b);
    let kriterien = r["criteria"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let c_total = kriterien.len() as u64;
    let c_ok = kriterien
        .iter()
        .filter(|k| k["verdict"].as_str() == Some("satisfied"))
        .count() as u64;
    let f_count = r["findings"].as_array().map_or(0, Vec::len)
        + r["host_findings"].as_array().map_or(0, Vec::len);
    (
        mode,
        profile_id,
        r["verdict"].as_str().map(str::to_owned),
        r["round"].as_u64(),
        stale,
        c_total,
        c_ok,
        f_count as u64,
    )
}

pub(crate) fn abnahme_ableiten(ausgabe: &Value) -> Value {
    let base_tree = ausgabe["base_tree_sha256"].as_str().map(str::to_owned);
    let pruefungen = ausgabe["checks"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let reviews = ausgabe["reviews"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let letzte_runde = pruefungen.iter().filter_map(|c| c["round"].as_u64()).max();
    let letzte_checks: Vec<&Value> = match letzte_runde {
        Some(r) => pruefungen
            .iter()
            .filter(|c| c["round"].as_u64() == Some(r))
            .collect(),
        None => Vec::new(),
    };
    let checks_total = letzte_checks.len() as u64;
    let checks_green = letzte_checks
        .iter()
        .filter(|c| c["green"].as_bool() == Some(true))
        .count() as u64;
    let checks_red = checks_total.saturating_sub(checks_green);
    let checks_candidate = letzte_checks
        .iter()
        .rev()
        .find_map(|c| c["candidate_sha256"].as_str())
        .map(str::to_owned);

    let letztes_review = reviews.last();
    let review_candidate = letztes_review
        .and_then(|r| r["candidate_sha256"].as_str())
        .map(str::to_owned);

    let candidate = ausgabe["ready"]["candidate_sha256"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| checks_candidate.clone())
        .or_else(|| review_candidate.clone());

    let checks_stale = checks_total > 0
        && matches!(
            (checks_candidate.as_deref(), candidate.as_deref()),
            (Some(a), Some(b)) if a != b
        );

    let (
        review_mode,
        reviewer,
        review_verdict,
        review_round,
        review_stale,
        criteria_total,
        criteria_satisfied,
        findings_count,
    ) = review_abnahme(
        letztes_review,
        review_candidate.as_deref(),
        candidate.as_deref(),
        ausgabe["verdict"].as_str(),
    );

    let mut missing_evidence: Vec<&'static str> = Vec::new();
    if checks_total == 0 {
        missing_evidence.push("no_checks");
    } else if checks_red > 0 {
        missing_evidence.push("checks_failed");
    }
    if checks_stale {
        missing_evidence.push("checks_stale");
    }
    match review_mode {
        "fast_host_only" => missing_evidence.push("no_independent_review_fast"),
        "missing" => missing_evidence.push("review_missing"),
        "invalid" => missing_evidence.push("review_invalid"),
        _ => {}
    }
    if review_stale {
        missing_evidence.push("review_stale");
    }

    json!({
        "revision": {
            "base_tree_sha256": base_tree,
            "candidate_sha256": candidate,
        },
        "checks": {
            "total": checks_total, "green": checks_green, "red": checks_red,
            "round": letzte_runde, "candidate_sha256": checks_candidate, "stale": checks_stale,
        },
        "review": {
            "mode": review_mode, "reviewer": reviewer, "verdict": review_verdict,
            "round": review_round, "candidate_sha256": review_candidate, "stale": review_stale,
            "criteria_total": criteria_total,
            "criteria_satisfied": criteria_satisfied,
            "findings_count": findings_count,
        },
        "missing_evidence": missing_evidence,
    })
}

/// Ein Ausweichen kann die Kostenart wechseln (Abo, API mit echtem Geld, lokal): der
/// ausgewichene Schritt traegt dann `after_failure.cost_change` (`from`, `to`, je
/// `subscription`, `api` oder `local`). Quelle ist `cost.billing` des gescheiterten und des
/// ausgewichenen Schrittlaufs.
fn kostenart_wechsel_ergaenzen(schritte: &mut [Value]) {
    for i in 0..schritte.len() {
        if schritte[i]["after_failure"]["reason"] != "sidestep" {
            continue;
        }
        let von = schritte[..i]
            .iter()
            .find(|x| x["step_run_id"] == schritte[i]["after_failure"]["step_run_id"])
            .and_then(|x| x["cost"]["billing"].as_str().map(str::to_owned));
        let nach = schritte[i]["cost"]["billing"].as_str().map(str::to_owned);
        if let (Some(von), Some(nach)) = (von, nach)
            && von != nach
        {
            schritte[i]["after_failure"]["cost_change"] = json!({"from": von, "to": nach});
        }
    }
}

/// Kostenart in der Textausgabe.
fn kostenart_text(art: &str) -> &str {
    match art {
        "subscription" => "Abo",
        "api" => "API, echtes Geld",
        "local" => "lokal",
        andere => andere,
    }
}

/// Kompakter, lesbarer Plantext aus dem validierten Plan-Dokument (Titel, Ziel, Tickets).
fn plan_lesbar(doc: &Value) -> String {
    let mut zeilen: Vec<String> = Vec::new();
    if let Some(titel) = doc["title"].as_str().or_else(|| doc["titel"].as_str()) {
        zeilen.push(format!("Titel: {titel}"));
    }
    if let Some(ziel) = doc["goal"].as_str().or_else(|| doc["ziel"].as_str()) {
        zeilen.push(format!("Ziel: {ziel}"));
    }
    if let Some(tickets) = doc["tickets"].as_array() {
        for t in tickets {
            let id = t["id"].as_str().unwrap_or("-");
            let titel = t["title"]
                .as_str()
                .or_else(|| t["titel"].as_str())
                .unwrap_or("-");
            let pfade: Vec<&str> = t["execution"]["write_paths"]
                .as_array()
                .map(|l| l.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            zeilen.push(format!(
                "- {id}: {titel} (Pfade: {})",
                if pfade.is_empty() {
                    "-".to_owned()
                } else {
                    pfade.join(", ")
                }
            ));
            let kriterien = t
                .get("criteria")
                .or_else(|| t.get("kriterien"))
                .and_then(Value::as_array);
            for k in kriterien.into_iter().flatten() {
                if let Some(ktext) = k.as_str() {
                    zeilen.push(format!("  * {ktext}"));
                }
            }
        }
    }
    zeilen.join("\n")
}

/// Das Warten gilt nur, solange der Supervisor lebt: ein toter Supervisor wartet nicht mehr.
/// Dann steht `waiting` auf `null`, und `supervisor_gone` ist `true` (Hinweis auf
/// `kalnor recover`). Ergaenzt ausserdem `plan.path` und `plan_approval` fuer das
/// interaktive Plan-Gate (`waiting_plan_approval`). `daten` ist der Datenordner.
pub fn wartend_pruefen(status: &mut Value, daten: &std::path::Path) {
    let run_id = status["run_id"].as_str().map(str::to_owned);
    if status["waiting"].is_object() {
        let lebt = run_id.as_deref().is_some_and(|run| {
            super::dateien::Owner::lesen(daten, run)
                .ok()
                .flatten()
                .is_some_and(|o| o.lebt() == super::dateien::OwnerLeben::Lebt)
        });
        if !lebt {
            status["waiting"] = Value::Null;
            status["supervisor_gone"] = json!(true);
        }
    }
    let Some(run) = run_id.as_deref() else {
        return;
    };
    let plan_pfad = super::dateien::plan_datei_pfad(daten, run)
        .ok()
        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_file()));
    if let (Some(pfad), Some(plan_obj)) = (&plan_pfad, status["plan"].as_object_mut()) {
        plan_obj.insert("path".to_owned(), json!(pfad.to_string_lossy()));
    }
    let freigabe = super::dateien::plan_freigabe_lesen(daten, run)
        .ok()
        .flatten();
    if status["state"] == "waiting_plan_approval" {
        let lebt = super::dateien::Owner::lesen(daten, run)
            .ok()
            .flatten()
            .is_some_and(|o| o.lebt() == super::dateien::OwnerLeben::Lebt);
        if !lebt {
            status["supervisor_gone"] = json!(true);
        }
        status["plan_approval"] = json!({
            "waiting": lebt,
            "approved": freigabe.is_some(),
            "plan_sha256": status["plan"]["plan_sha256"],
            "plan_path": plan_pfad.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "note": freigabe.as_ref().and_then(|f| f.note.clone()),
        });
    } else if let Some(f) = freigabe {
        status["plan_approval"] = json!({
            "waiting": false,
            "approved": true,
            "plan_sha256": status["plan"]["plan_sha256"],
            "plan_path": plan_pfad.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "note": f.note,
            "decided_at": f.decided_at,
        });
    }
    if let Ok(Some(wellen)) = super::wellen::wellen_zustand_lesen(daten, run)
        && let Ok(wert) = serde_json::to_value(&wellen)
    {
        status["waves"] = wert;
    }
}

/// Grund aus `escalation_blocked(<grund>)` in `chain_ready.note` oder im Detail des Endes
/// (Router-Spec, "Umsetzung P4"); `None`, wenn der Text das nicht enthaelt.
fn eskalation_blockiert_grund(text: &str) -> Option<String> {
    let rest = &text[text.find("escalation_blocked(")? + "escalation_blocked(".len()..];
    let grund = &rest[..rest.find(')')?];
    (!grund.is_empty()).then(|| grund.to_owned())
}

/// `backend[:model][@effort]` der Rolle eines Schritts; `None` ohne Backend.
fn rolle_id(schritt: &Value) -> Option<String> {
    let mut id = schritt["backend"].as_str()?.to_owned();
    if let Some(m) = schritt["model"].as_str() {
        id.push(':');
        id.push_str(m);
    }
    if let Some(e) = schritt["effort"].as_str() {
        id.push('@');
        id.push_str(e);
    }
    Some(id)
}

/// Modus auto: kennzeichnet einen Reparaturschritt (`escalation` am Schritt). Hat die
/// Reparatur eine andere Rolle als der vorherige Umsetzer-Schritt, ist sie eskaliert
/// (`state: escalated`, `from`, `to`, `reason: quality_gate`, `trigger`: `check_failed`, wenn
/// eine Pruefung der Runde rot war, sonst `review_findings`). Blieb sie wegen einer
/// blockierten Eskalation auf der Rolle (`escalation_blocked(<grund>)`, Entscheidung O1),
/// steht `state: blocked` mit dem Grund. Quelle: `role_spec` bzw. `run_started` der
/// Schritte (die Wahl aus `routing_decision`), `chain_ready.note` und das Detail des Endes.
fn eskalation_ergaenzen(schritte: &mut [Value], pruefungen: &[Value], blockiert: Option<&str>) {
    for i in 0..schritte.len() {
        if schritte[i]["step"] != "repair" {
            continue;
        }
        let vorher = schritte[..i]
            .iter()
            .rev()
            // Gescheiterte Versuche des Ausfallpfads zaehlen nicht als Umsetzer.
            .find(|x| {
                (x["step"] == "implement" || x["step"] == "repair")
                    && x.get("failure_class").is_none()
            })
            .and_then(rolle_id);
        let (Some(vorher), Some(jetzt)) = (vorher, rolle_id(&schritte[i])) else {
            continue;
        };
        let runde = schritte[i]["attempt"].as_u64().unwrap_or(0);
        schritte[i]["escalation"] = if vorher != jetzt {
            let rot = pruefungen
                .iter()
                .any(|p| p["round"].as_u64() == Some(runde) && p["green"] == false);
            json!({
                "state": "escalated",
                "from": vorher,
                "to": jetzt,
                "reason": "quality_gate",
                "trigger": if rot { "check_failed" } else { "review_findings" },
            })
        } else if let Some(grund) = blockiert {
            json!({"state": "blocked", "reason": grund})
        } else {
            continue;
        };
    }
}

/// Betrag wie im Rest der App (`kalnor report`): zwei Nachkommastellen, deutsch.
pub(super) fn usd(mikro: u64, unbekannt: bool) -> String {
    crate::bericht::usd_de(FeldSumme {
        bekannt: mikro,
        unbekannt: u64::from(unbekannt),
    })
}

/// Kosten eines Schritts oder der Kette. Abo-Laeufe stehen als „Abo“ (mit dem
/// gemeldeten API-Gegenwert, falls es einen gibt), lokale als „lokal“; berechnete
/// API-Kosten als Betrag.
pub(super) fn kosten_text(wert: &Value) -> String {
    let bekannt = wert["known_micro_usd"].as_u64().unwrap_or(0);
    let unbekannt = wert["unknown"].as_bool().unwrap_or(false);
    let gemeldet = wert["reported_micro_usd"].as_u64();
    let abo = match wert["billing"].as_str() {
        Some("subscription") => true,
        Some(_) => false,
        None => wert["subscription_steps"].as_u64().unwrap_or(0) > 0,
    };
    let lokal = match wert["billing"].as_str() {
        Some("local") => true,
        Some(_) => false,
        None => wert["local_steps"].as_u64().unwrap_or(0) > 0,
    };
    let mut teile: Vec<String> = Vec::new();
    if bekannt > 0 || unbekannt {
        teile.push(usd(bekannt, unbekannt));
    }
    if abo {
        teile.push(match gemeldet {
            Some(g) => format!("Abo (API-Gegenwert {})", usd(g, false)),
            None => "Abo".to_owned(),
        });
    }
    if lokal && teile.is_empty() {
        teile.push("lokal".to_owned());
    }
    if teile.is_empty() {
        usd(0, false)
    } else {
        teile.join(" + ")
    }
}

fn kurz(text: &str, max: usize) -> String {
    let einzeilig = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if einzeilig.chars().count() <= max {
        einzeilig
    } else {
        format!("{}...", einzeilig.chars().take(max).collect::<String>())
    }
}

/// Kopie von `wert`, in der jede Zeichenkette (auch Schluessel) durch
/// `terminal_sicher_zeile` gelaufen ist.
fn text_sicher(wert: &Value) -> Value {
    use crate::terminal::terminal_sicher_zeile as sicher;
    match wert {
        Value::String(t) => Value::String(sicher(t).into_owned()),
        Value::Array(liste) => Value::Array(liste.iter().map(text_sicher).collect()),
        Value::Object(karte) => Value::Object(
            karte
                .iter()
                .map(|(k, v)| (sicher(k).into_owned(), text_sicher(v)))
                .collect(),
        ),
        andere => andere.clone(),
    }
}

/// Deutsche Textform des Status.
fn status_schritte_text(s: &Value, z: &mut Vec<String>) {
    let text = |p: &Value| p.as_str().unwrap_or("-").to_owned();
    for (i, e) in s["steps"].as_array().into_iter().flatten().enumerate() {
        let rolle = match e["backend"].as_str() {
            Some(b) => format!(
                " {}{}",
                b,
                e["model"]
                    .as_str()
                    .map_or(String::new(), |m| format!(":{m}"))
            ),
            None => String::new(),
        };
        let lauf = e["step_run_id"]
            .as_str()
            .map_or(String::new(), |r| format!(" {r}"));
        let kosten = if e["cost"].is_null() {
            String::new()
        } else {
            format!(" {}", kosten_text(&e["cost"]))
        };
        let eskalation = match e["escalation"]["state"].as_str() {
            Some("escalated") => format!(
                " (eskaliert von {}; Grund: Qualitätsgate nicht bestanden, Auslöser: {})",
                text(&e["escalation"]["from"]),
                match e["escalation"]["trigger"].as_str() {
                    Some("check_failed") => "Prüfung rot",
                    _ => "Befunde des Reviews",
                }
            ),
            Some("blocked") => format!(
                " (Eskalation blockiert: {})",
                text(&e["escalation"]["reason"])
            ),
            _ => String::new(),
        };
        let mut ausfall = String::new();
        if let Some(k) = e["failure_class"].as_str() {
            ausfall.push_str(&format!(" (Ausfall: {k})"));
        }
        match (
            e["after_failure"]["reason"].as_str(),
            e["after_failure"]["class"].as_str(),
        ) {
            (Some("sidestep"), Some(k)) => {
                ausfall.push_str(&format!(" (ausgewichen nach {k}"));
                let w = &e["after_failure"]["cost_change"];
                if let (Some(von), Some(nach)) = (w["from"].as_str(), w["to"].as_str()) {
                    ausfall.push_str(&format!(
                        "; Wechsel der Kostenart: {} auf {}",
                        kostenart_text(von),
                        kostenart_text(nach)
                    ));
                }
                ausfall.push(')');
            }
            (Some(_), Some(k)) => ausfall.push_str(&format!(" (wiederholt nach Warten, {k})")),
            _ => {}
        }
        if let Some(n) = e["reset_files"].as_u64() {
            ausfall.push_str(&format!(" (Arbeitskopie verworfen: {n} Datei(en))"));
        }
        z.push(format!(
            "  {}. {} #{} [{}]{rolle}{eskalation}{ausfall}{lauf}{kosten}",
            i + 1,
            text(&e["step"]),
            e["attempt"],
            e["outcome"].as_str().unwrap_or("läuft/offen"),
        ));
    }
}

fn status_plan_text(s: &Value, z: &mut Vec<String>) {
    let text = |p: &Value| p.as_str().unwrap_or("-").to_owned();
    if let Some(plan) = s["plan"]["document"].as_object() {
        let tickets = plan["tickets"].as_array().cloned().unwrap_or_default();
        z.push(format!(
            "Plan: {} ({} Tickets)",
            plan.get("title")
                .or_else(|| plan.get("titel"))
                .and_then(Value::as_str)
                .unwrap_or("-"),
            tickets.len()
        ));
        for t in &tickets {
            let abhaengig: Vec<&str> = t
                .get("depends_on")
                .or_else(|| t.get("abhaengig_von"))
                .and_then(Value::as_array)
                .map(|l| l.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let pfade: Vec<&str> = t["execution"]["write_paths"]
                .as_array()
                .map(|l| l.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            z.push(format!(
                "  {} {} (Priorität {}, abhängig von: {}, Pfade: {})",
                text(&t["id"]),
                text(t.get("title").unwrap_or(&t["titel"])),
                t.get("priority").unwrap_or(&t["prioritaet"]),
                if abhaengig.is_empty() {
                    "-".to_owned()
                } else {
                    abhaengig.join(", ")
                },
                if pfade.is_empty() {
                    "-".to_owned()
                } else {
                    pfade.join(", ")
                }
            ));
            let kriterien = t
                .get("criteria")
                .or_else(|| t.get("kriterien"))
                .and_then(Value::as_array);
            for (i, k) in kriterien.into_iter().flatten().enumerate() {
                z.push(format!(
                    "      [{i}] {}",
                    kurz(k.as_str().unwrap_or(""), 140)
                ));
            }
        }
    } else if let Some(grund) = s["plan_rejected"].as_str() {
        z.push(format!("Plan abgelehnt: {}", kurz(grund, 300)));
    }
}

fn status_wellen_text(s: &Value, z: &mut Vec<String>) {
    let text = |p: &Value| p.as_str().unwrap_or("-").to_owned();
    if let Some(wellen) = s["waves"].as_object() {
        z.push(format!(
            "Wellen ({}, {}/{} Wellen, {}/{} Tickets):",
            wellen.get("mode").and_then(Value::as_str).unwrap_or("-"),
            wellen
                .get("completed_waves")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            wellen
                .get("total_waves")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            wellen
                .get("completed_tickets")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            wellen
                .get("total_tickets")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        ));
        for w in wellen
            .get("waves")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let modus = if w["parallel"].as_bool().unwrap_or(false) {
                "parallel"
            } else {
                "sequentiell"
            };
            let tickets_kurz: Vec<String> = w["tickets"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| format!("{} [{}]", text(&t["id"]), text(&t["status"])))
                .collect();
            z.push(format!(
                "  Welle {} ({modus}, {}): {}",
                w["index"],
                text(&w["status"]),
                tickets_kurz.join(", ")
            ));
        }
    }
}

fn status_pruefungen_text(s: &Value, z: &mut Vec<String>) {
    let text = |p: &Value| p.as_str().unwrap_or("-").to_owned();
    if s["checks"].as_array().is_some_and(|c| !c.is_empty()) {
        z.push("Prüfungen:".to_owned());
        for c in s["checks"].as_array().into_iter().flatten() {
            let ergebnis = if c["green"].as_bool().unwrap_or(false) {
                "grün".to_owned()
            } else if c["timed_out"].as_bool().unwrap_or(false) {
                "rot (Zeitlimit)".to_owned()
            } else if let Some(sig) = c["signal"].as_str() {
                format!("rot (Signal {sig})")
            } else {
                format!("rot (Exit {})", c["exit_code"])
            };
            z.push(format!(
                "  Runde {}: {}: {ergebnis}, {} ms",
                c["round"],
                text(&c["label"]),
                c["duration_ms"]
            ));
        }
    }
}

fn status_reviews_text(s: &Value, z: &mut Vec<String>) {
    let text = |p: &Value| p.as_str().unwrap_or("-").to_owned();
    for r in s["reviews"].as_array().into_iter().flatten() {
        z.push(format!(
            "Review Runde {}: {} (Plan deckt Auftrag ab: {}), Umsetzer {}, Reviewer {}",
            r["round"],
            text(&r["verdict"]),
            if r["plan_covers_request"].as_bool().unwrap_or(false) {
                "ja"
            } else {
                "nein"
            },
            text(&r["builder"]["profile_id"]),
            text(&r["reviewer"]["profile_id"]),
        ));
        for k in r["criteria"].as_array().into_iter().flatten() {
            z.push(format!(
                "  {}[{}] {}: {} -- {}",
                text(&k["ticket_id"]),
                k["index"],
                text(&k["verdict"]),
                kurz(k["criterion"].as_str().unwrap_or(""), 80),
                kurz(k["reason"].as_str().unwrap_or(""), 160)
            ));
        }
        for b in r["findings"].as_array().into_iter().flatten() {
            z.push(format!(
                "  Befund ({}) {}: {}",
                text(&b["severity"]),
                b["path"].as_str().unwrap_or("-"),
                kurz(b["message"].as_str().unwrap_or(""), 160)
            ));
        }
        for b in r["host_findings"].as_array().into_iter().flatten() {
            z.push(format!(
                "  Hostbefund {}: {}",
                text(&b["kind"]),
                kurz(b["detail"].as_str().unwrap_or(""), 160)
            ));
        }
    }
}

/// Deutsche Textform des Status einer Kette.
#[must_use]
pub fn status_text(s: &Value) -> String {
    let s = &text_sicher(s);
    let mut z: Vec<String> = Vec::new();
    status_kopf_text(s, &mut z);
    z.push("Schritte:".to_owned());
    status_schritte_text(s, &mut z);
    status_plan_text(s, &mut z);
    status_wellen_text(s, &mut z);
    status_pruefungen_text(s, &mut z);
    status_reviews_text(s, &mut z);
    status_abschluss_text(s, &mut z);
    z.join("\n") + "\n"
}

fn status_kopf_text(s: &Value, z: &mut Vec<String>) {
    let text = |p: &Value| p.as_str().unwrap_or("-").to_owned();
    let status = s["status"]
        .as_str()
        .map_or(String::new(), |t| format!(" ({t})"));
    z.push(format!(
        "Kette {}: {}{status}",
        text(&s["run_id"]),
        text(&s["state"])
    ));
    z.push(format!("Auftrag: {}", kurz(&text(&s["task"]), 160)));
    z.push(format!(
        "Ordner: {}  Klasse: {}  Arbeitskopie: {}",
        text(&s["cwd"]),
        text(&s["class"]),
        text(&s["workcopy_id"])
    ));
    let urteil = match s["verdict"].as_str() {
        Some("pass") if s["disposition"] == "applied" => "übernommen (pass)",
        Some("pass") if s["disposition"] == "discarded" => "verworfen (pass)",
        Some("pass_unchecked") if s["disposition"] == "applied" => {
            "übernommen (pass_unchecked: ohne Prüfbefehle)"
        }
        Some("pass_unchecked") if s["disposition"] == "discarded" => {
            "verworfen (pass_unchecked: ohne Prüfbefehle)"
        }
        Some("pass") => "bereit zur Übernahme (pass)",
        Some("pass_unchecked") => "bereit zur Übernahme (pass_unchecked: ohne Prüfbefehle)",
        Some("changes_remaining") => "Mängel bleiben (changes_remaining)",
        Some("unreviewed") => "nicht reviewt (unreviewed)",
        _ => "-",
    };
    z.push(format!("Urteil: {urteil}"));
    if let Some(r) = s["roles"].as_object() {
        let rolle = |n: &str| {
            let w = &r[n];
            let mut t = text(&w["backend"]);
            if let Some(m) = w["model"].as_str() {
                t.push(':');
                t.push_str(m);
            }
            if let Some(e) = w["effort"].as_str() {
                t.push('@');
                t.push_str(e);
            }
            t
        };
        let titel = if s["router"].is_object() {
            "Router (auto), Startbesetzung"
        } else {
            "Rollen"
        };
        z.push(format!(
            "{titel}: plan {}, implement {}, review {}",
            rolle("plan"),
            rolle("implement"),
            rolle("review")
        ));
    }
    if let Some(d) = s["detail"].as_str()
        && s["status"].as_str() != Some("completed")
    {
        z.push(format!("Grund: {d}"));
    }
    if let Some(note) = s["ready"]["note"].as_str() {
        z.push(format!("Hinweis: {note}"));
    }
    z.push(format!("Kosten: {}", kosten_text(&s["cost"])));
    if s["supervisor_gone"] == true {
        z.push(
            "Hinweis: Der Supervisor läuft nicht mehr; `kalnor recover` räumt die Kette auf"
                .to_owned(),
        );
    }
    if s["waiting"].is_object() {
        let w = &s["waiting"];
        z.push(format!(
            "Wartet bis {} ({} {}: {}, danach derselbe Eintrag noch einmal)",
            text(&w["until"]),
            text(&w["step"]),
            text(&w["backend"]),
            text(&w["class"])
        ));
    }
    if s["state"] == "waiting_plan_approval" && s["supervisor_gone"] != true {
        z.push(format!(
            "Plan wartet auf Freigabe: kalnor chain proceed {id} [--note \"...\"] (oder kalnor chain cancel {id})",
            id = text(&s["run_id"])
        ));
    }
}

fn status_abschluss_text(s: &Value, z: &mut Vec<String>) {
    let text = |p: &Value| p.as_str().unwrap_or("-").to_owned();
    if let Some(pfade) = s["ready"]["changed_paths"].as_array() {
        z.push(format!("Geänderte Pfade: {}", pfade.len()));
        for p in pfade.iter().take(20) {
            z.push(format!("  {}", p.as_str().unwrap_or("")));
        }
        if pfade.len() > 20 {
            z.push(format!("  ... und {} weitere", pfade.len() - 20));
        }
        if s["disposition"] == "applied" || s["disposition"] == "discarded" {
            z.push(format!(
                "Änderungen bereits {}.",
                if s["disposition"] == "applied" {
                    "übernommen"
                } else {
                    "verworfen"
                }
            ));
        } else {
            z.push(format!(
                "Weiter: kalnor changes {id}, kalnor apply {id} oder kalnor discard {id}",
                id = text(&s["run_id"])
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usd_formatiert_mikro_usd_mit_zwei_nachkommastellen() {
        assert_eq!(usd(0, false), "0,00 $");
        assert_eq!(usd(12_345_678, false), "12,35 $");
        assert_eq!(usd(5, false), "< 0,01 $");
        assert_eq!(usd(1_500_000, true), "≥ 1,50 $");
    }

    #[test]
    fn kosten_text_zeigt_abo_mit_gemeldetem_gegenwert_statt_null() {
        let abo = json!({"known_micro_usd": 0, "unknown": false, "billing": "subscription",
                         "reported_micro_usd": 1_230_000});
        assert_eq!(kosten_text(&abo), "Abo (API-Gegenwert 1,23 $)");
        let ohne = json!({"known_micro_usd": 0, "unknown": false, "billing": "subscription",
                          "reported_micro_usd": null});
        assert_eq!(kosten_text(&ohne), "Abo");
        let api = json!({"known_micro_usd": 20_000, "unknown": false, "billing": "api",
                         "reported_micro_usd": null});
        assert_eq!(kosten_text(&api), "0,02 $");
        let lokal = json!({"known_micro_usd": 0, "unknown": false, "billing": "local",
                           "reported_micro_usd": null});
        assert_eq!(kosten_text(&lokal), "lokal");
        let gesamt = json!({"known_micro_usd": 20_000, "unknown": true, "subscription_steps": 2,
                            "local_steps": 0, "reported_micro_usd": 2_000_000});
        assert_eq!(
            kosten_text(&gesamt),
            "≥ 0,02 $ + Abo (API-Gegenwert 2,00 $)"
        );
    }

    #[test]
    fn kurz_kuerzt_zeichensicher_und_glaettet_umbrueche() {
        assert_eq!(kurz("a\n  b", 10), "a b");
        assert_eq!(kurz("aeoeue", 3), "aeo...");
    }

    /// Auftrag, Ordner, Labels, Modell- und Plantexte sind Fremdtext: kein Steuerzeichen und
    /// keine vorgetaeuschte Zeile in `kalnor chain status`.
    #[test]
    fn status_text_filtert_fremdtext_und_taeuscht_keine_zeilen_vor() {
        const BOESE: &str =
            "x\u{1b}[2J\u{1b}]52;c;ZXZpbA==\u{7}\u{9b}31m\u{202e}y\nKette run_fake: completed\r";
        let s = json!({
            "run_id": "run_a", "state": "completed", "status": "completed",
            "task": BOESE, "cwd": BOESE, "class": "k", "workcopy_id": "wc",
            "roles": {"plan": {"backend": "claude", "model": BOESE},
                      "implement": {"backend": "codex"}, "review": {"backend": "codex"}},
            "detail": BOESE, "ready": {"note": BOESE},
            "checks": [{"round": 1, "label": BOESE, "green": true, "duration_ms": 5}],
            "plan": {"document": {"titel": BOESE, "tickets": [
                {"id": "t1", "titel": BOESE, "prioritaet": 1, "abhaengig_von": [BOESE],
                 "execution": {"write_paths": [BOESE]}, "kriterien": [BOESE]}]}},
            "steps": [], "cost": {},
        });
        let text = status_text(&s);
        assert!(
            !text
                .chars()
                .any(|c| c != '\n' && (c.is_control() || c == '\u{202e}')),
            "{text:?}"
        );
        // Genau die eigenen Zeilenanfaenge; der eingeschleuste Umbruch bleibt sichtbar `\n`.
        assert!(
            !text.lines().any(|z| z.starts_with("Kette run_fake")),
            "{text}"
        );
        assert!(text.contains("\\nKette run_fake: completed"), "{text}");
        assert_eq!(text.lines().filter(|z| z.starts_with("Kette ")).count(), 1);
    }

    fn schritt(name: &str, attempt: u64, modell: &str) -> Value {
        json!({"step": name, "attempt": attempt, "backend": "claude", "model": modell,
               "effort": null})
    }

    #[test]
    fn eskalation_erkennt_den_rollenwechsel_der_reparatur_und_ihren_ausloeser() {
        let pruefungen = [json!({"round": 1, "green": false})];
        let mut schritte = vec![
            schritt("plan", 1, "a"),
            schritt("implement", 1, "a"),
            schritt("check", 1, "a"),
            schritt("review", 1, "b"),
            schritt("repair", 1, "c"),
        ];
        eskalation_ergaenzen(&mut schritte, &pruefungen, None);
        assert_eq!(
            schritte[4]["escalation"],
            json!({"state": "escalated", "from": "claude:a", "to": "claude:c",
                   "reason": "quality_gate", "trigger": "check_failed"})
        );
        assert!(schritte[..4].iter().all(|s| s.get("escalation").is_none()));
        // Gruene Pruefung, Mangel im Review: Ausloeser sind die Befunde des Reviews.
        let gruen = [json!({"round": 1, "green": true})];
        let mut schritte = vec![schritt("implement", 1, "a"), schritt("repair", 1, "c")];
        eskalation_ergaenzen(&mut schritte, &gruen, None);
        assert_eq!(schritte[1]["escalation"]["trigger"], "review_findings");
        // Gleiche Rolle: ohne Blockade keine Kennzeichnung, mit Blockade `blocked`.
        let mut schritte = vec![schritt("implement", 1, "a"), schritt("repair", 1, "a")];
        eskalation_ergaenzen(&mut schritte, &pruefungen, None);
        assert!(schritte[1].get("escalation").is_none());
        eskalation_ergaenzen(&mut schritte, &pruefungen, Some("no_reviewer"));
        assert_eq!(
            schritte[1]["escalation"],
            json!({"state": "blocked", "reason": "no_reviewer"})
        );
        // Ohne Rolle (Modus fixed ohne role_spec, kein run_started): nichts.
        let mut schritte = vec![json!({"step": "implement"}), json!({"step": "repair"})];
        eskalation_ergaenzen(&mut schritte, &pruefungen, None);
        assert!(schritte[1].get("escalation").is_none());
    }

    #[test]
    fn blockierte_eskalation_wird_aus_note_oder_detail_gelesen() {
        for (text, erwartet) in [
            ("escalation_blocked(no_reviewer)", Some("no_reviewer")),
            (
                "escalation_blocked(top_tier); Mängel bleiben",
                Some("top_tier"),
            ),
            (
                "budget: x; escalation_blocked(above_max_tier)",
                Some("above_max_tier"),
            ),
            ("escalation_blocked()", None),
            ("escalation_blocked(offen", None),
            ("Mängel bleiben", None),
        ] {
            assert_eq!(
                eskalation_blockiert_grund(text).as_deref(),
                erwartet,
                "{text}"
            );
        }
    }

    #[test]
    fn abnahme_trennt_full_fast_fehlend_und_veraltet() {
        let base = "a".repeat(64);
        let cand_1 = "b".repeat(64);
        let cand_2 = "c".repeat(64);

        // 1. Full: gruene Pruefungen + unabhaengiges Review auf demselben Stand
        let full = json!({
            "base_tree_sha256": base,
            "ready": { "candidate_sha256": cand_1 },
            "checks": [
                { "round": 1, "label": "fmt", "green": true, "candidate_sha256": cand_1 },
                { "round": 1, "label": "test", "green": true, "candidate_sha256": cand_1 },
            ],
            "reviews": [{
                "round": 1,
                "verdict": "pass",
                "candidate_sha256": cand_1,
                "reviewer": { "backend": "claude", "profile_id": "claude:sonnet" },
                "criteria": [{ "ticket_id": "T1", "index": 0, "verdict": "satisfied" }],
                "findings": [],
                "host_findings": []
            }]
        });
        let acc_full = abnahme_ableiten(&full);
        assert_eq!(acc_full["checks"]["green"], 2);
        assert_eq!(acc_full["checks"]["stale"], false);
        assert_eq!(acc_full["review"]["mode"], "independent");
        assert_eq!(acc_full["review"]["stale"], false);
        assert_eq!(acc_full["missing_evidence"], json!([]));

        // 2. Fast: nur Host-Checks, kein unabhaengiges Review
        let fast = json!({
            "base_tree_sha256": base,
            "ready": { "candidate_sha256": cand_1 },
            "checks": [
                { "round": 1, "label": "test", "green": true, "candidate_sha256": cand_1 }
            ],
            "reviews": [{
                "round": 1,
                "verdict": "pass",
                "candidate_sha256": cand_1,
                "reviewer": { "backend": "host", "profile_id": "fast-check" },
                "criteria": [{ "ticket_id": "T1", "index": 0, "verdict": "satisfied" }],
                "findings": [],
                "host_findings": []
            }]
        });
        let acc_fast = abnahme_ableiten(&fast);
        assert_eq!(acc_fast["review"]["mode"], "fast_host_only");
        assert_eq!(
            acc_fast["missing_evidence"],
            json!(["no_independent_review_fast"])
        );

        // 3. Fehlend / ungueltig
        let missing = json!({ "checks": [], "reviews": [] });
        let acc_missing = abnahme_ableiten(&missing);
        assert_eq!(acc_missing["review"]["mode"], "missing");
        assert_eq!(
            acc_missing["missing_evidence"],
            json!(["no_checks", "review_missing"])
        );

        let invalid = json!({ "verdict": "unreviewed", "checks": [], "reviews": [] });
        let acc_invalid = abnahme_ableiten(&invalid);
        assert_eq!(acc_invalid["review"]["mode"], "invalid");
        assert_eq!(
            acc_invalid["missing_evidence"],
            json!(["no_checks", "review_invalid"])
        );

        // 4. Veraltet: neuer Kandidatenstand nach altem Check & Review
        let stale = json!({
            "base_tree_sha256": base,
            "ready": { "candidate_sha256": cand_2 },
            "checks": [
                { "round": 1, "label": "test", "green": true, "candidate_sha256": cand_1 }
            ],
            "reviews": [{
                "round": 1,
                "verdict": "pass",
                "candidate_sha256": cand_1,
                "reviewer": { "backend": "codex", "profile_id": "codex" },
                "criteria": [],
                "findings": [],
                "host_findings": []
            }]
        });
        let acc_stale = abnahme_ableiten(&stale);
        assert_eq!(acc_stale["checks"]["stale"], true);
        assert_eq!(acc_stale["review"]["stale"], true);
        assert_eq!(
            acc_stale["missing_evidence"],
            json!(["checks_stale", "review_stale"])
        );
    }
}
