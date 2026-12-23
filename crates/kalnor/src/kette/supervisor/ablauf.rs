//! Pruefung, Review, Fast-Profil, Hauptschleife (`lauf`) und geordneter Abschluss.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kalnor_lifecycle::Ablaeufe;
use kalnor_protocol::ereignis::{
    KetteBereit, KetteGestartet, KettePlanAngenommen, KetteSchrittGestartet, KettenAusgang,
    KettenRouter, KettenSchritt, KettenUrteil, LaufBeendet, LaufEndStatus,
    PruefErgebnis as PruefErgebnisEreignis, ReviewAufgezeichnet,
};
use kalnor_protocol::kanonisch::hash_wert;
use kalnor_protocol::{Payload, Wert};
use kalnor_workcopy::{Arbeitskopie, ArbeitskopieFehler};
use serde_json::json;

use crate::git_worktree::erkenne_git_repo;
use crate::kette::dateien::{ketten_verzeichnis, ordner_anlegen, plan_datei_schreiben};
use crate::kette::diffblock;
use crate::kette::plan::{Plan, plan_aus_json};
use crate::kette::prompts;
use crate::kette::pruefung::{PruefFehler, PruefGrenzen, PruefUmgebung, pruefung_ausfuehren};
use crate::kette::reservierung::{AufraeumNachweis, freigeben};
use crate::kette::review::{
    Akteur, Entscheidung, HostBefund, HostTeil, ModellReview, PruefRef, Urteil,
    modell_review_lesen, modell_review_pruefen, review_dokument, urteil,
};
use crate::kette::router::{
    Anlass, KontingentQuelle, MessQuelle, PolitikQuelle, RouterSchritt, Wahl, plan_merkmale,
};
use crate::kette::schritt::{self};
use crate::kette::stand::{self};
use crate::kette::wellen::{self, TicketWellenStatus, WellenZustand};
use crate::konfig;

use super::*;

impl Kette<'_> {
    /// Pruefen: ignorierte Eintraege entfernen, Basis und Kandidat festhalten, die
    /// Pruefbefehle ausfuehren.
    pub(super) fn pruefen(&mut self, runde: u64) -> Result<Pruefstand, KettenEnde> {
        self.ereignis(Payload::ChainStepStarted(KetteSchrittGestartet {
            step: KettenSchritt::Check,
            attempt: runde,
            step_run_id: None,
            grant_sha256: None,
            role_spec: None,
        }))?;
        let fehler_ende = |k: &Self, f: KettenEnde, ignoriert: Option<Vec<String>>| {
            let _ = k.schritt_beendet(
                KettenSchritt::Check,
                runde,
                None,
                KettenAusgang::Error,
                None,
                ignoriert,
            );
            f
        };
        self.fortschritt(&format!("check (Runde {runde}) ..."));
        let ak = match self.arbeitskopie() {
            Ok(ak) => ak,
            Err(f) => return Err(fehler_ende(self, f, None)),
        };
        // 1. Ignorierte Eintraege entfernen (exklusive Sperre, danach sofort frei).
        let entfernt = match self.ignorierte_vor_pruefung(&ak) {
            Ok(e) => e,
            Err(f) => return Err(fehler_ende(self, f, None)),
        };
        let ignoriert = (!entfernt.is_empty()).then(|| {
            entfernt
                .iter()
                .take(MAX_IGNORIERTE_EREIGNIS)
                .cloned()
                .collect::<Vec<_>>()
        });
        pause("check.before");
        // 2. Basis unveraendert (vor dem Pruefen), Kandidat festhalten.
        if let Err(f) = self.basis_pruefen() {
            return Err(fehler_ende(self, f, ignoriert));
        }
        let mom = match stand::momentaufnahme(&ak, &self.basis_hash) {
            Ok(m) => m,
            Err(f) => {
                return Err(fehler_ende(
                    self,
                    KettenEnde::Fehler(f.to_string()),
                    ignoriert,
                ));
            }
        };
        let candidate = mom.candidate_sha256.clone();
        // 3. Pruefbefehle; die Arbeitskopie bleibt dabei gemeinsam gesperrt.
        let _wache = match ak.sperren_gemeinsam() {
            Ok(w) => w,
            Err(f) => {
                return Err(fehler_ende(
                    self,
                    KettenEnde::Fehler(format!("Arbeitskopie gesperrt: {f}")),
                    ignoriert,
                ));
            }
        };
        let (ergebnisse, host) = match self.pruefbefehle_ausfuehren(&ak, runde, &candidate) {
            Ok(erg) => erg,
            Err((ausgang, f)) => {
                let _ = self.schritt_beendet(
                    KettenSchritt::Check,
                    runde,
                    None,
                    ausgang,
                    Some(candidate.clone()),
                    ignoriert,
                );
                return Err(f);
            }
        };
        self.pruef_abschluss(&ak, runde, &mom, candidate, ergebnisse, host, ignoriert)
    }

    #[allow(clippy::too_many_arguments)]
    fn pruef_abschluss(
        &mut self,
        ak: &Arbeitskopie,
        runde: u64,
        mom: &stand::Momentaufnahme,
        candidate: String,
        ergebnisse: Vec<(String, crate::kette::pruefung::PruefErgebnis)>,
        host: Vec<HostBefund>,
        ignoriert: Option<Vec<String>>,
    ) -> Result<Pruefstand, KettenEnde> {
        if let Err(f) = stand::kandidat_pruefen(ak, &self.basis_hash, &candidate) {
            let _ = self.schritt_beendet(
                KettenSchritt::Check,
                runde,
                None,
                KettenAusgang::Error,
                Some(candidate.clone()),
                ignoriert,
            );
            return Err(KettenEnde::Fehler(format!("candidate_mismatch: {f}")));
        }
        let diff = diffblock::sammeln(ak, &mom.stand.entries);
        let outcome = if host.is_empty() {
            KettenAusgang::Ok
        } else {
            KettenAusgang::CheckFailed
        };
        self.schritt_beendet(
            KettenSchritt::Check,
            runde,
            None,
            outcome,
            Some(candidate.clone()),
            ignoriert,
        )?;
        Ok(Pruefstand {
            candidate,
            pfade: mom.stand.entries.iter().map(|e| e.path.clone()).collect(),
            diff,
            ergebnisse,
            host,
        })
    }

    fn ignorierte_vor_pruefung(&self, ak: &Arbeitskopie) -> Result<Vec<String>, KettenEnde> {
        let ende = Instant::now() + Duration::from_secs(5);
        let sperre = loop {
            match ak.sperren() {
                Ok(s) => break s,
                Err(ArbeitskopieFehler::Gesperrt) if Instant::now() < ende => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(f) => {
                    return Err(KettenEnde::Fehler(format!("Arbeitskopie gesperrt: {f}")));
                }
            }
        };
        stand::ignorierte_entfernen(ak, &sperre).map_err(|f| KettenEnde::Fehler(f.to_string()))
    }

    #[allow(clippy::type_complexity)]
    fn pruefbefehle_ausfuehren(
        &mut self,
        ak: &Arbeitskopie,
        runde: u64,
        candidate: &str,
    ) -> Result<
        (
            Vec<(String, crate::kette::pruefung::PruefErgebnis)>,
            Vec<HostBefund>,
        ),
        (KettenAusgang, KettenEnde),
    > {
        let pid_ordner = self.pruef_pid_ordner();
        let ergebnis_ordner = ketten_verzeichnis(&self.daten.wurzel, self.run_id.as_str())
            .map_err(|f| (KettenAusgang::Error, KettenEnde::Fehler(f)))?
            .join("checks");
        let mut ergebnisse: Vec<(String, crate::kette::pruefung::PruefErgebnis)> = Vec::new();
        let mut host: Vec<HostBefund> = Vec::new();
        for (nr, pruefung) in self.pruefdefinition.pruefungen.clone().iter().enumerate() {
            if self.abbruch.ist_gesetzt() {
                return Err((KettenAusgang::Cancelled, KettenEnde::Abgebrochen));
            }
            if self.rest().is_zero() {
                return Err((
                    KettenAusgang::Timeout,
                    KettenEnde::Timeout(
                        "chain_time",
                        "Die Kettenzeit ist beim Prüfen abgelaufen".to_owned(),
                    ),
                ));
            }
            let grenzen = PruefGrenzen {
                zeit: PruefGrenzen::default().zeit.min(self.rest()),
                ..PruefGrenzen::default()
            };
            let umgebung = PruefUmgebung {
                programm: &self.programm,
                cgroup_wurzel: PruefUmgebung::standard_cgroup(),
                kette_id: self.run_id.as_str(),
                arbeitskopie: ak,
                daten: &self.daten.wurzel,
                grenzen,
                abbruch: Some(&self.abbruch),
                pid_verzeichnis: Some(&pid_ordner),
            };
            let _ = ordner_anlegen(&ergebnis_ordner);
            let datei = ergebnis_ordner.join(format!("runde{runde}-{}.out", nr + 1));
            self.fortschritt(&format!("check: {}", pruefung.label));
            match pruefung_ausfuehren(&umgebung, pruefung, Some(&datei)) {
                Ok(e) => {
                    self.ereignis(Payload::CheckResult(PruefErgebnisEreignis {
                        label: pruefung.label.clone(),
                        argv_sha256: pruefung.argv_sha256(),
                        exit_code: e.exit_code,
                        signal: e.signal.clone(),
                        timed_out: e.timed_out,
                        output_sha256: e.output_sha256.clone(),
                        truncated: e.truncated,
                        duration_ms: e.duration_ms,
                        candidate_sha256: candidate.to_owned(),
                    }))
                    .map_err(|f| (KettenAusgang::Error, f))?;
                    if !e.gruen() {
                        host.push(HostBefund::PruefungRot {
                            label: pruefung.label.clone(),
                        });
                    }
                    ergebnisse.push((pruefung.label.clone(), e));
                }
                Err(PruefFehler::Abgebrochen) => {
                    self.aufraeumen_der_pruefung_pruefen(&pid_ordner);
                    return Err((KettenAusgang::Cancelled, KettenEnde::Abgebrochen));
                }
                Err(PruefFehler::Infrastruktur(text)) => {
                    self.aufraeumen_der_pruefung_pruefen(&pid_ordner);
                    return Err((
                        KettenAusgang::Error,
                        KettenEnde::Fehler(format!(
                            "Prüf-Infrastrukturfehler bei {}: {text}",
                            pruefung.label
                        )),
                    ));
                }
            }
        }
        Ok((ergebnisse, host))
    }

    pub(super) fn pruef_pid_ordner(&self) -> PathBuf {
        ketten_verzeichnis(&self.daten.wurzel, self.run_id.as_str())
            .map(|o| o.join("checks-pid"))
            .unwrap_or_default()
    }

    /// Bleibt nach einem Pruef-Fehler eine PID-Datei stehen, ist die Pruef-cgroup
    /// nicht bestaetigt entfernt: die Reservierung bleibt.
    pub(super) fn aufraeumen_der_pruefung_pruefen(&mut self, pid_ordner: &Path) {
        let uebrig = std::fs::read_dir(pid_ordner)
            .map(|mut d| d.next().is_some())
            .unwrap_or(false);
        if uebrig {
            self.aufgeraeumt = false;
        }
    }

    /// Review: ein Versuch, bei ungueltiger Ausgabe genau ein weiterer.
    pub(super) fn review(
        &mut self,
        plan: &Plan,
        pruefstand: &Pruefstand,
        runde: u64,
        umsetzer: Option<&Wahl>,
    ) -> Result<(ModellReview, Akteur), KettenEnde> {
        let rolle = self.rollen.review.clone();
        let mut fehler: Option<String> = None;
        let mut erste_wahl: Option<Wahl> = None;
        for versuch in 1..=2_u64 {
            // Router: Versuch 1 `initial` gegen den Umsetzer der Runde, Versuch 2 `repeat`.
            let anlass = match erste_wahl.take() {
                Some(vorher) => Anlass::Wiederholung {
                    vorher,
                    ausfall: None,
                },
                None => Anlass::Initial,
            };
            let wahl = self.wahl_fuer(&rolle, || {
                anfrage(
                    RouterSchritt::Review,
                    versuch,
                    Some(runde),
                    anlass,
                    umsetzer.cloned(),
                    None,
                )
            });
            let ui_profil = prompts::lade_ui_profil_text(&self.cwd);
            let standards = prompts::lade_standards_text(&self.cwd);
            let prompt = prompts::reviewer_mit_kontext(
                &self.marke,
                &self.auftrag,
                plan,
                &pruefstand.ergebnisse,
                &pruefstand.pfade,
                &pruefstand.diff,
                fehler.as_deref(),
                ui_profil.as_deref(),
                standards.as_deref(),
            );
            let g =
                self.lauf_schritt(KettenSchritt::Review, versuch, &wahl, "read", prompt, None)?;
            erste_wahl.clone_from(&g.wahl);
            match modell_review_lesen(&g.text, plan) {
                Ok(modell) => {
                    self.schritt_beendet(
                        g.step,
                        g.attempt,
                        Some(&g.schritt),
                        KettenAusgang::Ok,
                        Some(pruefstand.candidate.clone()),
                        None,
                    )?;
                    return Ok((modell, akteur(&g.rolle, g.schritt.step_run_id.as_str())));
                }
                Err(grund) => {
                    self.schritt_beendet(
                        g.step,
                        g.attempt,
                        Some(&g.schritt),
                        KettenAusgang::InvalidOutput,
                        None,
                        None,
                    )?;
                    if versuch == 2 {
                        return Err(KettenEnde::Fehler(format!(
                            "Review ungültig (Urteil unreviewed): {}",
                            prompts::kuerzen(&grund, 800)
                        )));
                    }
                    fehler = Some(grund);
                }
            }
        }
        Err(KettenEnde::Fehler("Review nicht erstellt".to_owned()))
    }

    /// Der ganze Ablauf bis `chain_ready`.
    /// `chain_started.router` (nur Modus auto).
    pub(super) fn router_ereignis(&self) -> Option<KettenRouter> {
        let kk = self.router.as_ref()?;
        Some(KettenRouter {
            policy_source: match kk.politik.quelle() {
                PolitikQuelle::Eingebettet => "embedded",
                PolitikQuelle::Override => "override",
            }
            .to_owned(),
            policy_sha256: kk.politik.sha256().to_owned(),
            repo_files: kk.merkmale.repo_files.unwrap_or(0),
            repo_bytes: kk.merkmale.repo_bytes.unwrap_or(0),
            quota_source: match kk.kontingente.1 {
                KontingentQuelle::NichtAbgefragt => "not_queried",
                // Eine Kette fragt die Kontingente selbst ab; `Ledger` gibt es nur in der Vorschau.
                KontingentQuelle::Snapshot { .. } | KontingentQuelle::Ledger => "snapshot",
            }
            .to_owned(),
            quota_status: kk.kontingente.0.clone(),
            measured_chains: match kk.messung.1 {
                MessQuelle::Kettenbericht { ketten } => u64::try_from(ketten).unwrap_or(u64::MAX),
                MessQuelle::KeinLedger => 0,
            },
            budget_equiv_micro_usd: kk.budget_equiv_micro_usd,
        })
    }

    /// Rollenwahl fuer eine deterministische Pre-Review-`CheckFix`-Runde: bleibt gezielt beim
    /// Implementer (gleiche Stufe, keine Eskalation und kein Reviewer-LLM).
    pub(super) fn check_fix_wahl(&self, umsetzer: Option<&Wahl>) -> RollenWahl {
        match (self.router.is_some(), umsetzer) {
            (true, Some(vorher)) => RollenWahl::Router(anfrage(
                RouterSchritt::Repair,
                1,
                None,
                Anlass::Wiederholung {
                    vorher: vorher.clone(),
                    ausfall: None,
                },
                None,
                None,
            )),
            _ => RollenWahl::Fest(self.rollen.implement.clone()),
        }
    }

    /// Rolle der Reparatur. Modus fixed: der Umsetzer. Modus auto: Eskalation um eine
    /// Stufe; ist sie blockiert, nach Entscheidung O1 dieselbe Rolle auf gleicher Stufe
    /// (`repeat`, Hinweis `escalation_blocked(<grund>)`), ausser beim Grund
    /// `needs_allow_escalation`: dann `Err(grund)`, und die Kette endet mit
    /// `changes_remaining`.
    pub(super) fn reparatur_wahl(
        &mut self,
        versuch: u64,
        umsetzer: Option<&Wahl>,
    ) -> Result<Result<RollenWahl, &'static str>, KettenEnde> {
        let (true, Some(vorher)) = (self.router.is_some(), umsetzer) else {
            return Ok(Ok(RollenWahl::Fest(self.rollen.implement.clone())));
        };
        let eskalation = anfrage(
            RouterSchritt::Repair,
            versuch,
            None,
            Anlass::Eskalation {
                vorher: vorher.clone(),
            },
            None,
            None,
        );
        match wahl_oder_grund(&self.waehlen(&eskalation)?) {
            Ok(_) => Ok(Ok(RollenWahl::Router(eskalation))),
            Err(grund @ "needs_allow_escalation") => Ok(Err(grund)),
            Err(grund) => {
                self.eskalation_hinweis = Some(grund);
                self.fortschritt(&format!(
                    "escalation_blocked({grund}): Reparatur auf gleicher Stufe mit {}",
                    vorher.id()
                ));
                Ok(Ok(RollenWahl::Router(anfrage(
                    RouterSchritt::Repair,
                    versuch,
                    None,
                    Anlass::Wiederholung {
                        vorher: vorher.clone(),
                        ausfall: None,
                    },
                    None,
                    None,
                ))))
            }
        }
    }

    pub(super) fn fast_plan(&mut self) -> Result<Plan, KettenEnde> {
        let einzeilig: String = self
            .auftrag
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let titel = {
            let k = prompts::kuerzen(&einzeilig, 120);
            if k.is_empty() {
                "Fast-Kettenauftrag".to_owned()
            } else {
                k
            }
        };
        let ziel = {
            let trim = self.auftrag.trim();
            if trim.is_empty() {
                "Auftrag umsetzen und Prüfbefehle grün halten.".to_owned()
            } else {
                prompts::kuerzen(trim, 1500)
            }
        };
        let wert = json!({
            "schema_version": 1,
            "title": titel,
            "goal": ziel,
            "assumptions": [
                "Fast-Profil: direkter Ablauf Umsetzung -> Prüfung ohne Plan- und Review-LLM."
            ],
            "tickets": [{
                "id": "T1",
                "title": titel,
                "goal": ziel,
                "criteria": ["Alle konfigurierten Prüfbefehle laufen grün durch."],
                "priority": 1,
                "depends_on": [],
                "source_ref": null,
                "evidence_requirements": [{
                    "kind": "executed_check",
                    "source_paths": []
                }],
                "execution": {
                    "kind": "code_change",
                    "write_paths": self.fast_write_paths,
                    "existing_work_item_id": null
                }
            }]
        });
        let plan = plan_aus_json(wert)
            .map_err(|f| KettenEnde::Fehler(format!("Fast-Plan ungültig: {f}")))?;
        self.ereignis(Payload::ChainPlanAccepted(KettePlanAngenommen {
            plan_sha256: plan.plan_sha256.clone(),
            plan: plan.json.clone(),
        }))?;
        self.fortschritt("Fast-Profil: Host-Plan T1 erzeugt");
        Ok(plan)
    }

    pub(super) fn fast_review(
        &self,
        plan: &Plan,
        pruefstand: &Pruefstand,
    ) -> Result<(ModellReview, Akteur), KettenEnde> {
        let gruen =
            pruefstand.host.is_empty() && pruefstand.ergebnisse.iter().all(|(_, e)| e.gruen());
        let begruendung = if gruen {
            format!(
                "Fast-Prüfung: alle {} Prüfbefehl(e) grün ohne Hostbefunde.",
                pruefstand.ergebnisse.len()
            )
        } else {
            let mut probleme = Vec::new();
            for (label, e) in &pruefstand.ergebnisse {
                if !e.gruen() {
                    probleme.push(format!("Prüfung {label} rot"));
                }
            }
            for befund in &pruefstand.host {
                if !matches!(befund, HostBefund::PruefungRot { .. }) {
                    probleme.push(format!("Hostbefund: {}", befund.art()));
                }
            }
            let text = prompts::kuerzen(&probleme.join("; "), 1000);
            if text.is_empty() {
                "Fast-Prüfung nicht bestanden.".to_owned()
            } else {
                text
            }
        };
        let wert = json!({
            "plan_covers_request": true,
            "criteria": [{
                "ticket_id": "T1",
                "index": 0,
                "verdict": if gruen { "satisfied" } else { "unsatisfied" },
                "reason": begruendung
            }],
            "findings": []
        });
        let modell = modell_review_pruefen(wert, plan)
            .map_err(|f| KettenEnde::Fehler(format!("Fast-Review ungültig: {f}")))?;
        let reviewer = Akteur {
            backend: "host".to_owned(),
            model: None,
            profile_id: "fast-check".to_owned(),
            step_run_id: self.run_id.as_str().to_owned(),
        };
        Ok((modell, reviewer))
    }

    pub(super) fn lauf(&mut self) -> Result<(), KettenEnde> {
        self.ereignis(Payload::ChainStarted(KetteGestartet {
            workcopy_id: self.workcopy_id.clone(),
            check_set_sha256: self.pruefdefinition.check_set_sha256.clone(),
            base_tree_sha256: self.basis_hash.clone(),
            roles: self.rollen.ereignis(),
            class: self.klasse.clone(),
            budget_micro_usd: self.budget,
            max_repairs: self.max_repairs,
            router: self.router_ereignis(),
        }))?;
        self.fortschritt(&format!(
            "{}{}: plan {}, implement {}, review {}; {} Prüfbefehl(e)",
            if self.router.is_some() {
                "Router (auto), Startbesetzung"
            } else {
                "Rollen"
            },
            if self.profil == KettenProfil::Fast {
                " (Profil fast)"
            } else {
                ""
            },
            self.rollen.plan.profil(),
            self.rollen.implement.profil(),
            self.rollen.review.profil(),
            self.pruefdefinition.pruefungen.len()
        ));
        pause("chain.started");
        let plan = if self.profil == KettenProfil::Fast {
            self.fast_plan()?
        } else {
            self.planen()?
        };
        if let Err(fehler) =
            plan_datei_schreiben(&self.daten.wurzel, self.run_id.as_str(), &plan.json)
        {
            self.fortschritt(&format!("Plan-Datei nicht geschrieben: {fehler}"));
        }
        let plan_hinweis = if self.pause_after_plan {
            self.warte_auf_plan_freigabe()?
        } else {
            None
        };
        if let Some(kk) = self.router.as_mut() {
            // Arbeitsklasse aus den Zaehlungen des host-validierten Plans.
            let (tickets, kriterien, pfade) = plan_merkmale(&plan);
            kk.merkmale.tickets = Some(tickets);
            kk.merkmale.criteria = Some(kriterien);
            kk.merkmale.write_paths = Some(pfade);
        }
        let ui_profil = prompts::lade_ui_profil_text(&self.cwd);
        let standards = prompts::lade_standards_text(&self.cwd);
        let wellen_plan = wellen::plan_wellen(&plan)
            .map_err(|f| KettenEnde::Fehler(format!("Wellenplan ungültig: {f}")))?;
        let ist_git_repo = erkenne_git_repo(&self.cwd).is_some();
        let wellen_modus = if plan.tickets.len() == 1 {
            "single"
        } else if ist_git_repo && wellen_plan.hat_parallele_wellen() {
            "parallel_worktrees"
        } else {
            "sequential"
        };
        let mut wellen_zustand = WellenZustand::neu(&plan, &wellen_plan, wellen_modus);
        self.wellen_zustand_speichern(&wellen_zustand);

        let (mut builder_run, mut builder_rolle, mut builder_wahl) = if plan.tickets.len() == 1 {
            self.einzel_ticket_umsetzen(
                &plan,
                &mut wellen_zustand,
                ui_profil.as_deref(),
                standards.as_deref(),
                plan_hinweis.as_deref(),
            )?
        } else {
            self.wellen_umsetzen(
                &plan,
                &wellen_plan,
                &mut wellen_zustand,
                ist_git_repo,
                ui_profil.as_deref(),
                standards.as_deref(),
                plan_hinweis.as_deref(),
            )?
        };
        self.pruef_und_review_schleife(
            &plan,
            &mut builder_run,
            &mut builder_rolle,
            &mut builder_wahl,
        )
    }

    fn einzel_ticket_umsetzen(
        &mut self,
        plan: &Plan,
        wellen_zustand: &mut WellenZustand,
        ui_profil: Option<&str>,
        standards: Option<&str>,
        plan_hinweis: Option<&str>,
    ) -> Result<(schritt::Schritt, Rolle, Option<Wahl>), KettenEnde> {
        let ticket_id = plan.tickets[0].id.clone();
        wellen_zustand.setze_welle(1, TicketWellenStatus::Running);
        wellen_zustand.setze_ticket(1, &ticket_id, TicketWellenStatus::Running, None, None, None);
        self.wellen_zustand_speichern(wellen_zustand);
        let prompt = prompts::umsetzer_mit_hinweis(
            &self.marke,
            &self.auftrag,
            plan,
            ui_profil,
            standards,
            plan_hinweis,
        );
        let wahl = self.wahl_fuer(&self.rollen.implement, || {
            anfrage(
                RouterSchritt::Implement,
                1,
                None,
                Anlass::Initial,
                None,
                None,
            )
        });
        match self.umsetzen(KettenSchritt::Implement, 1, plan, prompt, &wahl) {
            Ok(erg) => {
                wellen_zustand.setze_ticket(
                    1,
                    &ticket_id,
                    TicketWellenStatus::Done,
                    Some(erg.0.step_run_id.as_str().to_owned()),
                    None,
                    None,
                );
                wellen_zustand.setze_welle(1, TicketWellenStatus::Done);
                self.wellen_zustand_speichern(wellen_zustand);
                Ok(erg)
            }
            Err(fehler) => {
                wellen_zustand.setze_ticket(
                    1,
                    &ticket_id,
                    TicketWellenStatus::Failed,
                    None,
                    None,
                    Some(format!("{fehler:?}")),
                );
                wellen_zustand.setze_welle(1, TicketWellenStatus::Failed);
                self.wellen_zustand_speichern(wellen_zustand);
                Err(fehler)
            }
        }
    }

    fn pruef_und_review_schleife(
        &mut self,
        plan: &Plan,
        builder_run: &mut schritt::Schritt,
        builder_rolle: &mut Rolle,
        builder_wahl: &mut Option<Wahl>,
    ) -> Result<(), KettenEnde> {
        let mut reparaturen: u64 = 0;
        let mut check_fixes: u64 = 0;
        let mut check_runde: u64 = 0;
        let mut review_runde: u64 = 0;
        let mut vorheriges: Option<serde_json::Value> = None;
        loop {
            check_runde += 1;
            let pruefstand = self.pruefen(check_runde)?;
            match pre_review_gate(
                self.profil,
                !pruefstand.host.is_empty(),
                check_fixes,
                self.max_check_fixes,
            ) {
                PreReviewGate::CheckFix { versuch } => {
                    self.check_fix_ausfuehren(
                        plan,
                        &pruefstand,
                        versuch,
                        check_fixes + reparaturen + 1,
                        builder_run,
                        builder_rolle,
                        builder_wahl,
                    )?;
                    check_fixes += 1;
                    continue;
                }
                PreReviewGate::Erschoepft => {
                    return self.check_fix_erschoepft(&pruefstand, check_fixes, reparaturen);
                }
                PreReviewGate::WeiterZumReview => {}
            }
            review_runde += 1;
            let (modell, reviewer) = if self.profil == KettenProfil::Fast {
                self.fast_review(plan, &pruefstand)?
            } else {
                self.review(plan, &pruefstand, review_runde, builder_wahl.as_ref())?
            };
            pause("review.done");
            self.basis_pruefen()?;
            self.kandidat_pruefen(&pruefstand.candidate)?;
            let entscheidung = urteil(&Entscheidung {
                modell: &modell,
                host: &pruefstand.host,
                pruefbefehle: self.pruefdefinition.pruefungen.len(),
                reparaturen,
                max_reparaturen: self.max_repairs,
            });
            let dokument = self.review_aufzeichnen(
                plan,
                &pruefstand,
                review_runde,
                vorheriges.as_ref(),
                builder_run,
                builder_rolle,
                reviewer,
                &modell,
                entscheidung,
            )?;
            vorheriges = Some(dokument);
            self.fortschritt(&format!(
                "Review Runde {review_runde}: {}",
                entscheidung.name()
            ));
            let mut eskalation_blockiert: Option<&'static str> = None;
            if entscheidung == Urteil::Repair {
                match self.reparatur_wahl(reparaturen + 1, builder_wahl.as_ref())? {
                    Ok(wahl) => {
                        reparaturen += 1;
                        let prompt = prompts::reparatur(
                            &self.marke,
                            &self.auftrag,
                            plan,
                            &modell,
                            &pruefstand.ergebnisse,
                            &pruefstand.host,
                        );
                        (*builder_run, *builder_rolle, *builder_wahl) = self.umsetzen(
                            KettenSchritt::Repair,
                            check_fixes + reparaturen,
                            plan,
                            prompt,
                            &wahl,
                        )?;
                        continue;
                    }
                    Err(grund) => {
                        self.fortschritt(&format!("escalation_blocked({grund}): keine Reparatur"));
                        eskalation_blockiert = Some(grund);
                    }
                }
            }
            return self.kette_bereit_melden(
                &pruefstand,
                entscheidung,
                &modell,
                eskalation_blockiert,
                check_fixes + reparaturen,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_fix_ausfuehren(
        &mut self,
        plan: &Plan,
        pruefstand: &Pruefstand,
        versuch: u64,
        repair_attempt: u64,
        builder_run: &mut schritt::Schritt,
        builder_rolle: &mut Rolle,
        builder_wahl: &mut Option<Wahl>,
    ) -> Result<(), KettenEnde> {
        self.fortschritt(&format!(
            "Pre-Review-Gate: Prüfbefehle rot -> CheckFix {versuch}/{} beim Implementer (kein Reviewer-LLM)",
            self.max_check_fixes
        ));
        let prompt = prompts::check_fix(
            &self.marke,
            &self.auftrag,
            plan,
            &pruefstand.ergebnisse,
            &pruefstand.host,
            versuch,
            self.max_check_fixes,
        );
        let wahl = self.check_fix_wahl(builder_wahl.as_ref());
        (*builder_run, *builder_rolle, *builder_wahl) =
            self.umsetzen(KettenSchritt::Repair, repair_attempt, plan, prompt, &wahl)?;
        Ok(())
    }

    fn check_fix_erschoepft(
        &mut self,
        pruefstand: &Pruefstand,
        check_fixes: u64,
        reparaturen: u64,
    ) -> Result<(), KettenEnde> {
        let rote_labels: Vec<&str> = pruefstand
            .host
            .iter()
            .filter_map(|b| match b {
                HostBefund::PruefungRot { label } => Some(label.as_str()),
                _ => None,
            })
            .collect();
        let note = if self.max_check_fixes == 0 {
            format!(
                "Pre-Review-Gate: Prüfbefehle rot ({}) und CheckFix abgeschaltet (max_check_fixes=0); kein Reviewer-LLM aufgerufen",
                rote_labels.join(", ")
            )
        } else {
            format!(
                "Pre-Review-Gate: Prüfbefehle bleiben nach {check_fixes} CheckFix-Versuch(en) rot ({}); kein Reviewer-LLM aufgerufen",
                rote_labels.join(", ")
            )
        };
        self.fortschritt(&note);
        self.kette_ready_schreiben(
            pruefstand,
            KettenUrteil::ChangesRemaining,
            check_fixes + reparaturen,
            Some(note),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn review_aufzeichnen(
        &mut self,
        plan: &Plan,
        pruefstand: &Pruefstand,
        review_runde: u64,
        vorheriges: Option<&serde_json::Value>,
        builder_run: &schritt::Schritt,
        builder_rolle: &Rolle,
        reviewer: Akteur,
        modell: &ModellReview,
        entscheidung: Urteil,
    ) -> Result<serde_json::Value, KettenEnde> {
        let host_teil = HostTeil {
            chain_run_id: self.run_id.as_str().to_owned(),
            round: review_runde,
            plan_sha256: plan.plan_sha256.clone(),
            candidate_sha256: pruefstand.candidate.clone(),
            prev_review_sha256: match vorheriges {
                Some(dok) => Some(
                    hash_wert(dok)
                        .map_err(|f| KettenEnde::Fehler(format!("Review nicht hashbar: {f}")))?,
                ),
                None => None,
            },
            pruefungen: pruefstand
                .ergebnisse
                .iter()
                .zip(&self.pruefdefinition.pruefungen)
                .map(|((label, e), p)| PruefRef {
                    label: label.clone(),
                    argv_sha256: p.argv_sha256(),
                    output_sha256: e.output_sha256.clone(),
                    gruen: e.gruen(),
                })
                .collect(),
            builder: akteur(builder_rolle, builder_run.step_run_id.as_str()),
            reviewer,
        };
        let dokument = review_dokument(&host_teil, modell, &pruefstand.host, entscheidung)
            .map_err(KettenEnde::Fehler)?;
        self.ereignis(Payload::ReviewRecorded(ReviewAufgezeichnet {
            review: dokument.clone(),
        }))?;
        Ok(dokument)
    }

    fn kette_bereit_melden(
        &mut self,
        pruefstand: &Pruefstand,
        entscheidung: Urteil,
        modell: &ModellReview,
        eskalation_blockiert: Option<&'static str>,
        repairs: u64,
    ) -> Result<(), KettenEnde> {
        let (verdict, note) = match entscheidung {
            Urteil::Pass => (KettenUrteil::Pass, None),
            Urteil::PassUnchecked => (KettenUrteil::PassUnchecked, None),
            Urteil::Repair => (
                KettenUrteil::ChangesRemaining,
                eskalation_blockiert.map(|g| format!("escalation_blocked({g})")),
            ),
            Urteil::ChangesRemaining => (
                KettenUrteil::ChangesRemaining,
                Some(if !modell.plan_covers_request {
                    "Plan deckt den Auftrag nicht ab".to_owned()
                } else if self.max_repairs == 0 {
                    "Mängel bleiben; die Reparatur ist abgeschaltet (--max-repairs 0)".to_owned()
                } else {
                    "Mängel bleiben nach der Reparatur".to_owned()
                }),
            ),
        };
        let note = match (self.eskalation_hinweis, note) {
            (Some(g), Some(n)) => Some(format!("escalation_blocked({g}); {n}")),
            (Some(g), None) => Some(format!("escalation_blocked({g})")),
            (None, n) => n,
        };
        self.kette_ready_schreiben(pruefstand, verdict, repairs, note)
    }

    fn kette_ready_schreiben(
        &mut self,
        pruefstand: &Pruefstand,
        verdict: KettenUrteil,
        repairs: u64,
        note: Option<String>,
    ) -> Result<(), KettenEnde> {
        pause("ready.before");
        self.basis_pruefen()?;
        self.kandidat_pruefen(&pruefstand.candidate)?;
        pause("ready.checked");
        self.vor_ende()?;
        self.ereignis(Payload::ChainReady(KetteBereit {
            verdict,
            candidate_sha256: pruefstand.candidate.clone(),
            changed_paths: pruefstand
                .pfade
                .iter()
                .take(MAX_PFADE_EREIGNIS)
                .cloned()
                .collect(),
            repairs,
            note,
        }))?;
        self.geaenderte = pruefstand.pfade.len();
        self.urteil = Some(verdict);
        pause("ready.after");
        Ok(())
    }

    /// Jedes Ende: Aufraeumen bestaetigen, `run_finished`, Reservierung freigeben.
    pub(super) fn abschliessen(
        &mut self,
        ende: Result<(), KettenEnde>,
        waechter_stop: &Arc<AtomicBool>,
        waechter: std::thread::JoinHandle<()>,
    ) -> Ausgang {
        let sperre_frei = schritt::sperre_frei(&self.daten.wurzel, &self.workcopy_id, &self.cwd);
        let pid_leer = std::fs::read_dir(self.pruef_pid_ordner())
            .map(|mut d| d.next().is_none())
            .unwrap_or(true);
        let nachweis = AufraeumNachweis::bestaetigt(
            self.aufgeraeumt && pid_leer,
            self.aufgeraeumt && pid_leer,
            sperre_frei,
        );
        waechter_stop.store(true, Ordering::Relaxed);
        let _ = waechter.join();
        pause("finish.before");
        // Unmittelbar vor `run_finished` (nach Hashes, Aufraeumpruefung und Waechter): Abbruch
        // und Frist zaehlen noch, killed bzw. timeout statt completed.
        let ende = match ende {
            Ok(()) => self.vor_ende(),
            fehler => fehler,
        };
        let (status, exit_code, detail) = self.abschluss_status(&ende, nachweis.is_some());
        let abschluss = Ablaeufe::neu(self.ledger()).abschliessen(
            &self.run_id,
            &self.actor,
            self.epoche,
            &self.actor,
            &konfig::jetzt_ts(),
            LaufBeendet {
                status,
                exit_code,
                signal: None,
                detail: Wert::Bekannt(if detail.is_empty() {
                    "ohne Detail".to_owned()
                } else {
                    detail.clone()
                }),
                reported_cost_micro_usd: None,
                failure: None,
            },
        );
        if let Err(fehler) = abschluss {
            eprintln!(
                "chain: run_finished nicht geschrieben: {}",
                crate::terminal::terminal_sicher_zeile(&fehler.to_string())
            );
        }
        pause("finish.after");
        let mut frei = false;
        if let Some(nachweis) = &nachweis {
            match freigeben(
                &self.daten.wurzel,
                &self.cwd,
                self.run_id.as_str(),
                nachweis,
            ) {
                Ok(()) => frei = true,
                Err(fehler) => eprintln!(
                    "chain: Reservierung nicht freigegeben: {}",
                    crate::terminal::terminal_sicher_zeile(&fehler.to_string())
                ),
            }
        } else {
            eprintln!(
                "chain: Aufräumen nicht bestätigt; der Arbeitsordner bleibt reserviert (`kalnor recover`)"
            );
        }
        Ausgang {
            run_id: self.run_id.as_str().to_owned(),
            status,
            urteil: self.urteil.map(|u| {
                match u {
                    KettenUrteil::Pass => "pass",
                    KettenUrteil::PassUnchecked => "pass_unchecked",
                    KettenUrteil::ChangesRemaining => "changes_remaining",
                }
                .to_owned()
            }),
            geaenderte: self.geaenderte,
            detail,
            frei,
        }
    }

    fn abschluss_status(
        &self,
        ende: &Result<(), KettenEnde>,
        nachweis_ok: bool,
    ) -> (LaufEndStatus, Option<i64>, String) {
        let (status, exit_code, detail) = match (ende, nachweis_ok) {
            (Ok(()), true) => (
                LaufEndStatus::Completed,
                Some(0),
                format!(
                    "chain_ready: {}",
                    self.urteil.map_or("?", |u| match u {
                        KettenUrteil::Pass => "pass",
                        KettenUrteil::PassUnchecked => "pass_unchecked",
                        KettenUrteil::ChangesRemaining => "changes_remaining",
                    })
                ),
            ),
            (Ok(()), false) => (
                LaufEndStatus::Error,
                None,
                "chain_ready erreicht, aber das Aufräumen ist nicht bestätigt (die Reservierung bleibt; `kalnor recover`)".to_owned(),
            ),
            (Err(KettenEnde::Fehler(text)), _) => (LaufEndStatus::Error, None, text.clone()),
            (Err(KettenEnde::Timeout(grund, text)), _) => (
                LaufEndStatus::Timeout,
                Some(1),
                format!("{grund}: {text}"),
            ),
            (Err(KettenEnde::Abgebrochen), _) => (
                LaufEndStatus::Killed,
                Some(1),
                "Abbruch durch den Bediener".to_owned(),
            ),
        };
        let detail = match (ende, self.eskalation_hinweis) {
            (Err(_), Some(grund)) => format!("{detail}; escalation_blocked({grund})"),
            _ => detail,
        };
        (status, exit_code, detail)
    }
}
