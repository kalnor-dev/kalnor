//! Planung, Planfreigabe, sequenzielle Umsetzung und parallele Ticket-Wellen.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use kalnor_ledger::StateStore;
use kalnor_protocol::ereignis::{
    KettePlanAbgelehnt, KettePlanAngenommen, KetteSchrittGestartet, KettenAusgang, KettenRolle,
    KettenSchritt, LaufEndStatus,
};
use kalnor_protocol::{FehlerKlasse, Payload};
use kalnor_workcopy::{Arbeitskopie, ArbeitskopieFehler, KandidatStand, workcopy_id_neu};

use crate::git_worktree::GitWorktree;
use crate::kette::dateien::{abbruch_angefordert, plan_freigabe_lesen};
use crate::kette::plan::{Plan, plan_pruefen};
use crate::kette::prompts;
use crate::kette::rollen::Rolle;
use crate::kette::router::{Anlass, RouterSchritt, Wahl};
use crate::kette::schritt::{self, Ende, Grenzen, Kosten, Umgebung};
use crate::kette::stand::{self, SchrittPfadFehler};
use crate::kette::wellen::{
    self, TicketWellenStatus, Welle, WellenFehler, WellenPlan, WellenWorktreeWache, WellenZustand,
};

use super::*;

impl Kette<'_> {
    /// Plan holen: ein Versuch, bei ungueltiger Ausgabe genau ein weiterer.
    pub(super) fn planen(&mut self) -> Result<Plan, KettenEnde> {
        let rolle = self.rollen.plan.clone();
        let mut fehler: Option<String> = None;
        let mut erste_wahl: Option<Wahl> = None;
        let ui_profil = prompts::lade_ui_profil_text(&self.cwd);
        let standards = prompts::lade_standards_text(&self.cwd);
        for versuch in 1..=2_u64 {
            let prompt = prompts::planer_mit_kontext(
                &self.marke,
                &self.auftrag,
                fehler.as_deref(),
                ui_profil.as_deref(),
                standards.as_deref(),
            );
            // Router: Versuch 1 `initial`, Versuch 2 `plan_retry` (Entscheidung 5).
            let anlass = match erste_wahl.take() {
                Some(vorher) => Anlass::PlanRetry { vorher },
                None => Anlass::Initial,
            };
            let wahl = self.wahl_fuer(&rolle, || {
                anfrage(RouterSchritt::Plan, versuch, None, anlass, None, None)
            });
            let g = self.lauf_schritt(KettenSchritt::Plan, versuch, &wahl, "read", prompt, None)?;
            erste_wahl.clone_from(&g.wahl);
            match plan_pruefen(&g.text) {
                Ok(plan) => {
                    self.schritt_beendet(
                        g.step,
                        g.attempt,
                        Some(&g.schritt),
                        KettenAusgang::Ok,
                        None,
                        None,
                    )?;
                    self.ereignis(Payload::ChainPlanAccepted(KettePlanAngenommen {
                        plan_sha256: plan.plan_sha256.clone(),
                        plan: plan.json.clone(),
                    }))?;
                    return Ok(plan);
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
                        let kurz = prompts::kuerzen(&grund.to_string(), 1500);
                        self.ereignis(Payload::ChainPlanRejected(KettePlanAbgelehnt {
                            reason: kurz.clone(),
                        }))?;
                        return Err(KettenEnde::Fehler(format!("Plan abgelehnt: {kurz}")));
                    }
                    fehler = Some(grund.to_string());
                }
            }
        }
        Err(KettenEnde::Fehler("Plan nicht erstellt".to_owned()))
    }

    /// Pausiert nach erfolgreichem Plan im Zustand `waiting_plan_approval` bis
    /// `kalnor chain proceed` (oder Web `POST /api/chains/{run}/proceed`) den Plan
    /// freigibt oder ein Abbruch / Zeitlimit eintritt.
    pub(super) fn warte_auf_plan_freigabe(&mut self) -> Result<Option<String>, KettenEnde> {
        self.vor_ende()?;
        let aktuell = self
            .ledger()
            .zustand(&self.run_id)
            .map_err(|f| KettenEnde::Fehler(format!("Ledger-Zustand: {f}")))?;
        self.ledger()
            .uebergang(
                &self.run_id,
                "waiting_plan_approval",
                aktuell.revision,
                self.epoche,
                &self.actor,
            )
            .map_err(|f| {
                KettenEnde::Fehler(format!("Zustandsübergang waiting_plan_approval: {f}"))
            })?;
        self.fortschritt(&format!(
            "waiting_plan_approval: Plan wartet auf Freigabe (weiter mit `kalnor chain proceed {}`)",
            self.run_id
        ));
        pause("plan.waiting");
        loop {
            self.vor_ende()?;
            match plan_freigabe_lesen(&self.daten.wurzel, self.run_id.as_str()) {
                Ok(Some(freigabe)) => {
                    let jetzt = self
                        .ledger()
                        .zustand(&self.run_id)
                        .map_err(|f| KettenEnde::Fehler(format!("Ledger-Zustand: {f}")))?;
                    self.ledger()
                        .uebergang(
                            &self.run_id,
                            "running",
                            jetzt.revision,
                            self.epoche,
                            &self.actor,
                        )
                        .map_err(|f| {
                            KettenEnde::Fehler(format!("Zustandsübergang running: {f}"))
                        })?;
                    self.fortschritt("Plan freigegeben, starte Umsetzung ...");
                    return Ok(freigabe.note);
                }
                Ok(None) => {}
                Err(fehler) => {
                    return Err(KettenEnde::Fehler(format!(
                        "Plan-Freigabe ungültig: {fehler}"
                    )));
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Umsetzen oder Reparieren: ein Schrittlauf, danach Pfadregel gegen den Stand davor.
    pub(super) fn umsetzen(
        &mut self,
        step: KettenSchritt,
        attempt: u64,
        plan: &Plan,
        prompt: String,
        wahl: &RollenWahl,
    ) -> Result<(schritt::Schritt, Rolle, Option<Wahl>), KettenEnde> {
        let pfade = plan.erlaubte_pfade();
        self.umsetzen_mit_pfaden(step, attempt, &pfade, prompt, wahl)
    }

    /// Wie [`Kette::umsetzen`], aber mit expliziten erlaubten Schreibpfaden (fuer
    /// fokussierte Einzel-Ticket-Schritte mit engem `write_paths`-Scope).
    pub(super) fn umsetzen_mit_pfaden(
        &mut self,
        step: KettenSchritt,
        attempt: u64,
        erlaubte_pfade: &[String],
        prompt: String,
        wahl: &RollenWahl,
    ) -> Result<(schritt::Schritt, Rolle, Option<Wahl>), KettenEnde> {
        let vorher = self.stand_jetzt()?;
        let zugriff = self.zugriff.clone();
        let g = self.lauf_schritt(step, attempt, wahl, &zugriff, prompt, Some(&vorher))?;
        let ak = match self.arbeitskopie() {
            Ok(ak) => ak,
            Err(_) if erlaubte_pfade.is_empty() => {
                // `evidence_only`-Ticket ohne Schreibzugriffe: keine Arbeitskopie angelegt.
                let kandidat = stand::momentaufnahme(
                    &Arbeitskopie::anlegen(&self.daten.wurzel, &self.workcopy_id, &self.cwd)
                        .map_err(|f| KettenEnde::Fehler(format!("Arbeitskopie: {f}")))?,
                    &self.basis_hash,
                )
                .map_err(|f| KettenEnde::Fehler(f.to_string()))?;
                self.schritt_beendet(
                    g.step,
                    g.attempt,
                    Some(&g.schritt),
                    KettenAusgang::Ok,
                    Some(kandidat.candidate_sha256),
                    None,
                )?;
                return Ok((g.schritt, g.rolle, g.wahl));
            }
            Err(f) => {
                let _ = self.schritt_beendet(
                    g.step,
                    g.attempt,
                    Some(&g.schritt),
                    KettenAusgang::Error,
                    None,
                    None,
                );
                return Err(f);
            }
        };
        match stand::schritt_pfade_pruefen(&ak, &vorher, erlaubte_pfade) {
            Ok(()) => {}
            Err(SchrittPfadFehler::Verstoss(v)) => {
                self.schritt_beendet(
                    g.step,
                    g.attempt,
                    Some(&g.schritt),
                    KettenAusgang::PathViolation,
                    None,
                    None,
                )?;
                return Err(KettenEnde::Fehler(format!("path_violation: {v}")));
            }
            Err(f @ SchrittPfadFehler::Ermittlung(_)) => {
                self.schritt_beendet(
                    g.step,
                    g.attempt,
                    Some(&g.schritt),
                    KettenAusgang::Error,
                    None,
                    None,
                )?;
                return Err(KettenEnde::Fehler(f.to_string()));
            }
        }
        let kandidat = stand::momentaufnahme(&ak, &self.basis_hash)
            .map_err(|f| KettenEnde::Fehler(f.to_string()))?;
        self.schritt_beendet(
            g.step,
            g.attempt,
            Some(&g.schritt),
            KettenAusgang::Ok,
            Some(kandidat.candidate_sha256),
            None,
        )?;
        Ok((g.schritt, g.rolle, g.wahl))
    }

    pub(super) fn wellen_zustand_speichern(&self, zustand: &WellenZustand) {
        if let Err(fehler) =
            wellen::wellen_zustand_schreiben(&self.daten.wurzel, self.run_id.as_str(), zustand)
        {
            self.fortschritt(&format!("Wellen-Zustand nicht geschrieben: {fehler}"));
        }
    }

    /// Fuehrt alle Wellen eines Multi-Ticket-Plans aus:
    /// - sequentielle Wellen (oder Nicht-Git-Ordner) laufen ticketweise mit engem
    ///   `write_paths`-Prompt und Pfad-Pre-Check direkt in der Ketten-Arbeitskopie;
    /// - parallele Wellen mit mehreren paarweise disjunkten Tickets in einem Git-Repo
    ///   laufen ueber `std::thread::scope` in isolierten `GitWorktree`s und werden danach
    ///   deterministisch in stabiler Ticket-Reihenfolge gemergt.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn wellen_umsetzen(
        &mut self,
        plan: &Plan,
        wellen_plan: &WellenPlan,
        wellen_zustand: &mut WellenZustand,
        ist_git_repo: bool,
        ui_profil: Option<&str>,
        standards: Option<&str>,
        plan_hinweis: Option<&str>,
    ) -> Result<(schritt::Schritt, Rolle, Option<Wahl>), KettenEnde> {
        let wellen_gesamt = wellen_plan.wellen.len();
        let mut impl_attempt: u64 = 0;
        let mut letzter_builder: Option<(schritt::Schritt, Rolle, Option<Wahl>)> = None;

        for welle in &wellen_plan.wellen {
            self.vor_ende()?;
            wellen_zustand.setze_welle(welle.index, TicketWellenStatus::Running);
            self.wellen_zustand_speichern(wellen_zustand);

            if ist_git_repo && welle.parallel && welle.tickets.len() > 1 {
                let erg = self.welle_parallel_ausfuehren(
                    plan,
                    welle,
                    wellen_gesamt,
                    &mut impl_attempt,
                    wellen_zustand,
                    ui_profil,
                    standards,
                    plan_hinweis,
                )?;
                letzter_builder = Some(erg);
                continue;
            }

            for ticket_id in &welle.tickets {
                let erg = self.welle_ticket_sequentiell(
                    plan,
                    welle.index,
                    wellen_gesamt,
                    ticket_id,
                    &mut impl_attempt,
                    wellen_zustand,
                    ui_profil,
                    standards,
                    plan_hinweis,
                )?;
                letzter_builder = Some(erg);
            }
            wellen_zustand.setze_welle(welle.index, TicketWellenStatus::Done);
            self.wellen_zustand_speichern(wellen_zustand);
        }

        letzter_builder.ok_or_else(|| {
            KettenEnde::Fehler("Wellenplan enthält keine ausführbaren Tickets".to_owned())
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn welle_ticket_sequentiell(
        &mut self,
        plan: &Plan,
        welle_index: usize,
        wellen_gesamt: usize,
        ticket_id: &str,
        impl_attempt: &mut u64,
        wellen_zustand: &mut WellenZustand,
        ui_profil: Option<&str>,
        standards: Option<&str>,
        plan_hinweis: Option<&str>,
    ) -> Result<(schritt::Schritt, Rolle, Option<Wahl>), KettenEnde> {
        let Some(ticket) = plan.tickets.iter().find(|t| t.id == ticket_id) else {
            return Err(KettenEnde::Fehler(format!(
                "Wellenplan: unbekanntes Ticket {ticket_id}"
            )));
        };
        *impl_attempt += 1;
        let attempt = *impl_attempt;
        wellen_zustand.setze_ticket(
            welle_index,
            ticket_id,
            TicketWellenStatus::Running,
            None,
            None,
            None,
        );
        self.wellen_zustand_speichern(wellen_zustand);
        self.fortschritt(&format!(
            "Welle {welle_index}/{wellen_gesamt} (sequentiell): Ticket {} ({})",
            ticket.id, ticket.titel
        ));
        let prompt = prompts::umsetzer_fuer_ticket(
            &self.marke,
            &self.auftrag,
            plan,
            ticket,
            welle_index,
            wellen_gesamt,
            ui_profil,
            standards,
            plan_hinweis,
        );
        let wahl = self.wahl_fuer(&self.rollen.implement, || {
            anfrage(
                RouterSchritt::Implement,
                attempt,
                None,
                Anlass::Initial,
                None,
                None,
            )
        });
        match self.umsetzen_mit_pfaden(
            KettenSchritt::Implement,
            attempt,
            &ticket.write_paths,
            prompt,
            &wahl,
        ) {
            Ok((schritt, rolle, router_wahl)) => {
                wellen_zustand.setze_ticket(
                    welle_index,
                    ticket_id,
                    TicketWellenStatus::Done,
                    Some(schritt.step_run_id.as_str().to_owned()),
                    None,
                    None,
                );
                self.wellen_zustand_speichern(wellen_zustand);
                Ok((schritt, rolle, router_wahl))
            }
            Err(fehler) => {
                wellen_zustand.setze_ticket(
                    welle_index,
                    ticket_id,
                    TicketWellenStatus::Failed,
                    None,
                    None,
                    Some(format!("{fehler:?}")),
                );
                wellen_zustand.setze_welle(welle_index, TicketWellenStatus::Failed);
                self.wellen_zustand_speichern(wellen_zustand);
                Err(fehler)
            }
        }
    }

    /// Fuehrt mehrere paarweise disjunkte Tickets einer Welle ueber `std::thread::scope`
    /// in isolierten `GitWorktree`s parallel aus und mergt sie danach deterministisch in
    /// stabiler Ticket-Reihenfolge in die Ketten-Arbeitskopie (Konflikt -> Abbruch +
    /// garantierter Cleanup ueber [`WellenWorktreeWache`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn welle_parallel_ausfuehren(
        &mut self,
        plan: &Plan,
        welle: &Welle,
        wellen_gesamt: usize,
        impl_attempt: &mut u64,
        wellen_zustand: &mut WellenZustand,
        ui_profil: Option<&str>,
        standards: Option<&str>,
        plan_hinweis: Option<&str>,
    ) -> Result<(schritt::Schritt, Rolle, Option<Wahl>), KettenEnde> {
        let (ziel_ak, mut wache, wt_wurzel, wave_base_commit, merge_wt_idx) =
            self.welle_parallel_vorbereiten(welle.index)?;
        let mut auftraege: Vec<ParallelerAuftrag> = Vec::with_capacity(welle.tickets.len());
        for ticket_id in &welle.tickets {
            let auftrag = self.parallelen_auftrag_vorbereiten(
                plan,
                welle.index,
                wellen_gesamt,
                ticket_id,
                &wt_wurzel,
                &wave_base_commit,
                impl_attempt,
                &mut wache,
                wellen_zustand,
                ui_profil,
                standards,
                plan_hinweis,
            )?;
            auftraege.push(auftrag);
        }
        self.fortschritt(&format!(
            "Welle {}/{wellen_gesamt} (parallel, {} Worktrees): {}",
            welle.index,
            auftraege.len(),
            welle.tickets.join(", ")
        ));
        self.wellen_zustand_speichern(wellen_zustand);
        let ergebnisse = self.parallele_auftraege_starten(auftraege, &wache, &wave_base_commit)?;
        let mut erster_fehler: Option<KettenEnde> = None;
        let mut ticket_branches: Vec<(String, String)> = Vec::with_capacity(ergebnisse.len());
        let mut letzter_builder: Option<(schritt::Schritt, Rolle, Option<Wahl>)> = None;
        for erg in ergebnisse {
            self.paralleles_ergebnis_verbuchen(
                welle.index,
                erg,
                wellen_zustand,
                &mut ticket_branches,
                &mut letzter_builder,
                &mut erster_fehler,
            )?;
        }
        if let Some(fehler) = erster_fehler {
            wellen_zustand.setze_welle(welle.index, TicketWellenStatus::Failed);
            self.wellen_zustand_speichern(wellen_zustand);
            wache.aufraeumen();
            return Err(fehler);
        }
        self.welle_branches_mergen(
            plan,
            welle,
            wellen_gesamt,
            merge_wt_idx,
            &wave_base_commit,
            &ticket_branches,
            &ziel_ak,
            &mut wache,
            wellen_zustand,
            letzter_builder,
        )
    }

    fn welle_parallel_vorbereiten(
        &self,
        welle_index: usize,
    ) -> Result<(Arbeitskopie, WellenWorktreeWache, PathBuf, String, usize), KettenEnde> {
        let ziel_ak = match Arbeitskopie::oeffnen(&self.daten.wurzel, &self.workcopy_id, &self.cwd)
        {
            Ok(ak) => ak,
            Err(ArbeitskopieFehler::Fehlt(_)) => {
                Arbeitskopie::anlegen(&self.daten.wurzel, &self.workcopy_id, &self.cwd)
                    .map_err(|f| KettenEnde::Fehler(format!("Arbeitskopie: {f}")))?
            }
            Err(f) => return Err(KettenEnde::Fehler(format!("Arbeitskopie: {f}"))),
        };
        let mut wache = WellenWorktreeWache::neu();
        let wt_wurzel = wellen::wellen_worktree_wurzel_anlegen(
            &self.daten.wurzel,
            self.run_id.as_str(),
            welle_index,
        )
        .map_err(|f| KettenEnde::Fehler(f.to_string()))?;
        wache.registriere_temp_wurzel(wt_wurzel.clone());
        let (merge_id, merge_branch) = wellen::temp_worktree_namen(welle_index, "merge")
            .map_err(|f| KettenEnde::Fehler(f.to_string()))?;
        let merge_wt = GitWorktree::anlegen(
            &wt_wurzel,
            &merge_id,
            &self.cwd,
            Some(&merge_branch),
            self.run_id.as_str(),
        )
        .map_err(|f| KettenEnde::Fehler(format!("Wellen-Worktree: {f}")))?;
        let wave_base_commit =
            wellen::wellen_basis_vorbereiten(merge_wt.baum(), Some(&ziel_ak), welle_index)
                .map_err(|f| KettenEnde::Fehler(f.to_string()))?;
        let merge_wt_idx = wache.registriere_worktree(merge_wt);
        Ok((ziel_ak, wache, wt_wurzel, wave_base_commit, merge_wt_idx))
    }

    fn parallele_auftraege_starten(
        &self,
        auftraege: Vec<ParallelerAuftrag>,
        wache: &WellenWorktreeWache,
        wave_base_commit: &str,
    ) -> Result<Vec<ParallelesErgebnis>, KettenEnde> {
        let (daten_wurzel, ledger, programm) = (&self.daten.wurzel, self.ledger(), &self.programm);
        let (kette_id, klasse, epoche) = (self.run_id.as_str(), self.klasse.as_str(), self.epoche);
        let (abbruch, preise, frist) = (&self.abbruch, &self.preise, self.frist);
        let (budget, budget_equiv, kosten_vorher) = (self.budget, self.budget_equiv, self.kosten);
        let hat_router = self.router.is_some();
        std::thread::scope(|scope| {
            let handles: Vec<_> = auftraege
                .into_iter()
                .map(|auftrag| {
                    scope.spawn(move || {
                        parallelen_auftrag_ausfuehren(
                            auftrag,
                            daten_wurzel,
                            ledger,
                            programm,
                            kette_id,
                            klasse,
                            epoche,
                            abbruch,
                            preise,
                            frist,
                            budget,
                            budget_equiv,
                            kosten_vorher,
                            wache,
                            wave_base_commit,
                            hat_router,
                        )
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().map_err(|_| {
                        KettenEnde::Fehler(
                            "Paralleler Ticket-Thread abgebrochen (Panik)".to_owned(),
                        )
                    })
                })
                .collect::<Result<Vec<_>, KettenEnde>>()
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn parallelen_auftrag_vorbereiten(
        &mut self,
        plan: &Plan,
        welle_index: usize,
        wellen_gesamt: usize,
        ticket_id: &str,
        wt_wurzel: &Path,
        wave_base_commit: &str,
        impl_attempt: &mut u64,
        wache: &mut WellenWorktreeWache,
        wellen_zustand: &mut WellenZustand,
        ui_profil: Option<&str>,
        standards: Option<&str>,
        plan_hinweis: Option<&str>,
    ) -> Result<ParallelerAuftrag, KettenEnde> {
        self.vor_schritt()?;
        let Some(ticket) = plan.tickets.iter().find(|t| t.id == ticket_id).cloned() else {
            return Err(KettenEnde::Fehler(format!(
                "Wellenplan: unbekanntes Ticket {ticket_id}"
            )));
        };
        *impl_attempt += 1;
        let attempt = *impl_attempt;
        let wahl = self.wahl_fuer(&self.rollen.implement, || {
            anfrage(
                RouterSchritt::Implement,
                attempt,
                None,
                Anlass::Initial,
                None,
                None,
            )
        });
        let (rolle, router_wahl) = self.rolle_aufloesen("implement", &wahl)?;
        let role_spec = self.router.is_some().then(|| rolle.ereignis());
        self.schritt_rolle = role_spec.clone();
        self.schritte += 1;

        let (wt_id, wt_branch) = wellen::temp_worktree_namen(welle_index, &ticket.id)
            .map_err(|f| KettenEnde::Fehler(f.to_string()))?;
        let wt = GitWorktree::anlegen_ab(
            wt_wurzel,
            &wt_id,
            &self.cwd,
            Some(&wt_branch),
            self.run_id.as_str(),
            wave_base_commit,
        )
        .map_err(|f| KettenEnde::Fehler(format!("Ticket-Worktree {}: {f}", ticket.id)))?;
        let wt_baum = wt.baum().to_path_buf();
        let wt_idx = wache.registriere_worktree(wt);

        let ticket_wc_id = workcopy_id_neu()
            .map_err(|f| KettenEnde::Fehler(format!("Ticket-Arbeitskopie: {f}")))?;
        wache.registriere_workcopy_dir(self.daten.wurzel.join("worktrees").join(&ticket_wc_id));

        let rest_budget = self.budget.map(|b| b.saturating_sub(self.kosten.bekannt));
        let (vorbereitet, grant) =
            self.ticket_freigabe_ausstellen(&wt_baum, &ticket_wc_id, &rolle, rest_budget)?;

        self.ereignis(Payload::ChainStepStarted(KetteSchrittGestartet {
            step: KettenSchritt::Implement,
            attempt,
            step_run_id: Some(grant.step_run_id.as_str().to_owned()),
            grant_sha256: Some(grant.grant_sha256.clone()),
            role_spec: role_spec.clone(),
        }))?;

        wellen_zustand.setze_ticket(
            welle_index,
            &ticket.id,
            TicketWellenStatus::Running,
            Some(grant.step_run_id.as_str().to_owned()),
            Some(wt_branch.clone()),
            None,
        );

        let prompt = prompts::umsetzer_fuer_ticket(
            &self.marke,
            &self.auftrag,
            plan,
            &ticket,
            welle_index,
            wellen_gesamt,
            ui_profil,
            standards,
            plan_hinweis,
        );

        Ok(ParallelerAuftrag {
            ticket,
            attempt,
            grant,
            vorbereitet,
            rolle,
            router_wahl,
            role_spec,
            wt_idx,
            wt_baum,
            wt_branch,
            ticket_wc_id,
            prompt,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn paralleles_ergebnis_verbuchen(
        &mut self,
        welle_index: usize,
        erg: ParallelesErgebnis,
        wellen_zustand: &mut WellenZustand,
        ticket_branches: &mut Vec<(String, String)>,
        letzter_builder: &mut Option<(schritt::Schritt, Rolle, Option<Wahl>)>,
        erster_fehler: &mut Option<KettenEnde>,
    ) -> Result<(), KettenEnde> {
        self.kosten = self.kosten.plus(erg.kosten);
        self.schritt_rolle = erg.role_spec.clone();
        let ausgang = erg.ausgang;
        let erg = ParallelesErgebnis {
            ausgang: TicketLaufErgebnis::Abbruch,
            ..erg
        };
        match ausgang {
            TicketLaufErgebnis::Ok { gepruefte_pfade } => self.paralleles_ok_verbuchen(
                welle_index,
                erg,
                gepruefte_pfade,
                wellen_zustand,
                ticket_branches,
                letzter_builder,
                erster_fehler,
            )?,
            TicketLaufErgebnis::StartFehler { text, aufgeraeumt } => {
                if !aufgeraeumt {
                    self.aufgeraeumt = false;
                }
                self.ticket_fehler_verbuchen(
                    welle_index,
                    &erg,
                    KettenAusgang::Error,
                    None,
                    text.clone(),
                    KettenEnde::Fehler(text),
                    wellen_zustand,
                    erster_fehler,
                )?;
            }
            TicketLaufErgebnis::CgroupFehler(hinweis) => {
                self.aufgeraeumt = false;
                let msg = format!(
                    "Aufräumen nach Ticket {} fehlgeschlagen: {hinweis}",
                    erg.ticket_id
                );
                self.ticket_fehler_verbuchen(
                    welle_index,
                    &erg,
                    KettenAusgang::Error,
                    None,
                    msg.clone(),
                    KettenEnde::Fehler(msg),
                    wellen_zustand,
                    erster_fehler,
                )?;
            }
            TicketLaufErgebnis::Abbruch => self.ticket_fehler_verbuchen(
                welle_index,
                &erg,
                KettenAusgang::Cancelled,
                None,
                "abgebrochen".to_owned(),
                KettenEnde::Abgebrochen,
                wellen_zustand,
                erster_fehler,
            )?,
            TicketLaufErgebnis::Timeout(grund, text) => self.ticket_fehler_verbuchen(
                welle_index,
                &erg,
                KettenAusgang::Timeout,
                None,
                text.clone(),
                KettenEnde::Timeout(grund, text),
                wellen_zustand,
                erster_fehler,
            )?,
            TicketLaufErgebnis::Pfadverstoss(v) => {
                let msg = format!("path_violation: {v}");
                self.ticket_fehler_verbuchen(
                    welle_index,
                    &erg,
                    KettenAusgang::PathViolation,
                    None,
                    msg.clone(),
                    KettenEnde::Fehler(msg),
                    wellen_zustand,
                    erster_fehler,
                )?;
            }
            TicketLaufErgebnis::Fehler(text) => self.ticket_fehler_verbuchen(
                welle_index,
                &erg,
                KettenAusgang::Error,
                erg.failure_class,
                text.clone(),
                KettenEnde::Fehler(text),
                wellen_zustand,
                erster_fehler,
            )?,
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn paralleles_ok_verbuchen(
        &mut self,
        welle_index: usize,
        erg: ParallelesErgebnis,
        gepruefte_pfade: Vec<String>,
        wellen_zustand: &mut WellenZustand,
        ticket_branches: &mut Vec<(String, String)>,
        letzter_builder: &mut Option<(schritt::Schritt, Rolle, Option<Wahl>)>,
        erster_fehler: &mut Option<KettenEnde>,
    ) -> Result<(), KettenEnde> {
        self.schritt_beendet(
            KettenSchritt::Implement,
            erg.attempt,
            Some(&erg.grant),
            KettenAusgang::Ok,
            None,
            None,
        )?;
        wellen_zustand.setze_ticket(
            welle_index,
            &erg.ticket_id,
            TicketWellenStatus::Done,
            Some(erg.grant.step_run_id.as_str().to_owned()),
            Some(erg.wt_branch.clone()),
            Some(format!("{} Pfad(e) vorgeprüft", gepruefte_pfade.len())),
        );
        ticket_branches.push((erg.ticket_id, erg.wt_branch));
        *letzter_builder = Some((erg.grant, erg.rolle, erg.router_wahl));
        if let Err(ende) = self.kosten_pruefen("implement", erg.detail.as_deref())
            && erster_fehler.is_none()
        {
            *erster_fehler = Some(ende);
        }
        Ok(())
    }

    fn ticket_freigabe_ausstellen(
        &self,
        wt_baum: &Path,
        ticket_wc_id: &str,
        rolle: &Rolle,
        rest_budget: Option<u64>,
    ) -> Result<(schritt::Vorbereitet, schritt::Schritt), KettenEnde> {
        let ticket_umgebung = Umgebung {
            daten: &self.daten.wurzel,
            ledger: self.ledger(),
            programm: &self.programm,
            kette: self.run_id.as_str(),
            cwd: wt_baum,
            workcopy_id: ticket_wc_id,
            klasse: &self.klasse,
            lease_epoch: self.epoche,
            abbruch: &self.abbruch,
            preise: &self.preise,
        };
        let vorbereitet = schritt::vorbereiten(
            &ticket_umgebung,
            "implement",
            rolle,
            &self.zugriff,
            rest_budget,
        )
        .map_err(|f| KettenEnde::Fehler(format!("Schrittfreigabe: {f}")))?;
        let grant = vorbereitet.schritt.clone();
        Ok((vorbereitet, grant))
    }

    #[allow(clippy::too_many_arguments)]
    fn ticket_fehler_verbuchen(
        &mut self,
        welle_index: usize,
        erg: &ParallelesErgebnis,
        ausgang: KettenAusgang,
        klasse: Option<FehlerKlasse>,
        detail: String,
        ende: KettenEnde,
        wellen_zustand: &mut WellenZustand,
        erster_fehler: &mut Option<KettenEnde>,
    ) -> Result<(), KettenEnde> {
        if let Some(k) = klasse {
            self.schritt_beendet_mit_klasse(
                KettenSchritt::Implement,
                erg.attempt,
                Some(&erg.grant),
                ausgang,
                None,
                None,
                Some(k),
            )?;
        } else {
            self.schritt_beendet(
                KettenSchritt::Implement,
                erg.attempt,
                Some(&erg.grant),
                ausgang,
                None,
                None,
            )?;
        }
        wellen_zustand.setze_ticket(
            welle_index,
            &erg.ticket_id,
            TicketWellenStatus::Failed,
            None,
            None,
            Some(detail),
        );
        if erster_fehler.is_none() {
            *erster_fehler = Some(ende);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn welle_branches_mergen(
        &mut self,
        plan: &Plan,
        welle: &Welle,
        wellen_gesamt: usize,
        merge_wt_idx: usize,
        wave_base_commit: &str,
        ticket_branches: &[(String, String)],
        ziel_ak: &Arbeitskopie,
        wache: &mut WellenWorktreeWache,
        wellen_zustand: &mut WellenZustand,
        letzter_builder: Option<(schritt::Schritt, Rolle, Option<Wahl>)>,
    ) -> Result<(schritt::Schritt, Rolle, Option<Wahl>), KettenEnde> {
        let erlaubte_wellen_pfade: Vec<String> = welle
            .tickets
            .iter()
            .filter_map(|id| plan.tickets.iter().find(|t| &t.id == id))
            .flat_map(|t| t.write_paths.iter().cloned())
            .collect();
        let Some(merge_wt) = wache.worktree(merge_wt_idx) else {
            return Err(KettenEnde::Fehler(
                "interner Fehler: Merge-Worktree fehlt".to_owned(),
            ));
        };

        match wellen::wellen_branches_in_arbeitskopie_mergen(
            merge_wt,
            wave_base_commit,
            ticket_branches,
            &erlaubte_wellen_pfade,
            ziel_ak,
        ) {
            Ok(gemergte_pfade) => {
                for (ticket_id, _) in ticket_branches {
                    wellen_zustand.setze_ticket(
                        welle.index,
                        ticket_id,
                        TicketWellenStatus::Merged,
                        None,
                        None,
                        None,
                    );
                }
                wellen_zustand.setze_welle(welle.index, TicketWellenStatus::Done);
                self.wellen_zustand_speichern(wellen_zustand);
                self.fortschritt(&format!(
                    "Welle {}/{wellen_gesamt} abgeschlossen ({} Tickets parallel gemergt, {} Pfad(e))",
                    welle.index,
                    ticket_branches.len(),
                    gemergte_pfade.len()
                ));
                wache.aufraeumen();
                letzter_builder.ok_or_else(|| {
                    KettenEnde::Fehler("Parallele Welle ohne Builder-Ergebnis".to_owned())
                })
            }
            Err(WellenFehler::Konflikt { ticket, detail }) => {
                wellen_zustand.setze_ticket(
                    welle.index,
                    &ticket,
                    TicketWellenStatus::Conflict,
                    None,
                    None,
                    Some(detail.clone()),
                );
                wellen_zustand.setze_welle(welle.index, TicketWellenStatus::Conflict);
                self.wellen_zustand_speichern(wellen_zustand);
                wache.aufraeumen();
                Err(KettenEnde::Fehler(format!(
                    "Welle {}: Merge-Konflikt bei Ticket {ticket}: {detail}",
                    welle.index
                )))
            }
            Err(fehler) => {
                wellen_zustand.setze_welle(welle.index, TicketWellenStatus::Failed);
                self.wellen_zustand_speichern(wellen_zustand);
                wache.aufraeumen();
                Err(KettenEnde::Fehler(fehler.to_string()))
            }
        }
    }
}

struct ParallelerAuftrag {
    ticket: crate::kette::plan::Ticket,
    attempt: u64,
    grant: schritt::Schritt,
    vorbereitet: schritt::Vorbereitet,
    rolle: Rolle,
    router_wahl: Option<Wahl>,
    role_spec: Option<KettenRolle>,
    wt_idx: usize,
    wt_baum: PathBuf,
    wt_branch: String,
    ticket_wc_id: String,
    prompt: String,
}

enum TicketLaufErgebnis {
    Ok { gepruefte_pfade: Vec<String> },
    StartFehler { text: String, aufgeraeumt: bool },
    CgroupFehler(String),
    Abbruch,
    Timeout(&'static str, String),
    Pfadverstoss(String),
    Fehler(String),
}

struct ParallelesErgebnis {
    ticket_id: String,
    attempt: u64,
    grant: schritt::Schritt,
    rolle: Rolle,
    router_wahl: Option<Wahl>,
    role_spec: Option<KettenRolle>,
    wt_branch: String,
    kosten: Kosten,
    detail: Option<String>,
    failure_class: Option<FehlerKlasse>,
    ausgang: TicketLaufErgebnis,
}

#[allow(clippy::too_many_arguments)]
fn parallelen_auftrag_ausfuehren(
    auftrag: ParallelerAuftrag,
    daten_wurzel: &Path,
    ledger: &kalnor_ledger::SqliteLedger,
    programm: &Path,
    kette_id: &str,
    klasse: &str,
    epoche: u64,
    abbruch: &Abbruch,
    preise: &kalnor_ledger::preise::PreisTabelle,
    frist: Instant,
    budget: Option<u64>,
    budget_equiv: Option<u64>,
    kosten_vorher: Kosten,
    wache_ref: &WellenWorktreeWache,
    base_commit_ref: &str,
    hat_router: bool,
) -> ParallelesErgebnis {
    let umgebung = Umgebung {
        daten: daten_wurzel,
        ledger,
        programm,
        kette: kette_id,
        cwd: &auftrag.wt_baum,
        workcopy_id: &auftrag.ticket_wc_id,
        klasse,
        lease_epoch: epoche,
        abbruch,
        preise,
    };
    let grenzen = Grenzen {
        frist,
        budget,
        budget_equiv,
        vorher: kosten_vorher,
    };
    let rest = frist.saturating_duration_since(Instant::now());
    let wt_baum = auftrag.wt_baum.clone();
    let ticket_wc_id = auftrag.ticket_wc_id.clone();
    let ticket_id = auftrag.ticket.id.clone();
    let write_paths = auftrag.ticket.write_paths.clone();
    let wt_idx = auftrag.wt_idx;
    let mut laeuft = match schritt::starten(&umgebung, auftrag.vorbereitet, auftrag.prompt, rest) {
        Ok(l) => l,
        Err(f) => {
            return paralleles_ergebnis_bauen(
                auftrag.ticket.id,
                auftrag.attempt,
                auftrag.grant,
                auftrag.rolle,
                auftrag.router_wahl,
                auftrag.role_spec,
                auftrag.wt_branch,
                Kosten::default(),
                None,
                None,
                TicketLaufErgebnis::StartFehler {
                    text: f.text,
                    aufgeraeumt: f.aufgeraeumt,
                },
            );
        }
    };
    let (kosten, detail, failure_class, ausgang) = parallelen_auftrag_abschliessen(
        &umgebung,
        &mut laeuft,
        &grenzen,
        &auftrag.grant.step_run_id,
        daten_wurzel,
        kette_id,
        abbruch,
        &ticket_wc_id,
        &wt_baum,
        &ticket_id,
        &write_paths,
        wt_idx,
        wache_ref,
        base_commit_ref,
        hat_router,
    );
    paralleles_ergebnis_bauen(
        auftrag.ticket.id,
        auftrag.attempt,
        auftrag.grant,
        auftrag.rolle,
        auftrag.router_wahl,
        auftrag.role_spec,
        auftrag.wt_branch,
        kosten,
        detail,
        failure_class,
        ausgang,
    )
}

#[allow(clippy::too_many_arguments)]
fn parallelen_auftrag_abschliessen(
    umgebung: &Umgebung<'_>,
    laeuft: &mut schritt::Laeuft,
    grenzen: &Grenzen,
    step_run_id: &RunId,
    daten_wurzel: &Path,
    kette_id: &str,
    abbruch: &Abbruch,
    ticket_wc_id: &str,
    wt_baum: &Path,
    ticket_id: &str,
    write_paths: &[String],
    wt_idx: usize,
    wache_ref: &WellenWorktreeWache,
    base_commit_ref: &str,
    hat_router: bool,
) -> (
    Kosten,
    Option<String>,
    Option<FehlerKlasse>,
    TicketLaufErgebnis,
) {
    let ende = schritt::warten(umgebung, laeuft, grenzen);
    let aufgeraeumt = schritt::aufraeumen(umgebung, laeuft);
    let ergebnis = schritt::ergebnis_lesen(umgebung.ledger, step_run_id, umgebung.preise);
    let fehlerausgabe = schritt::llama_kategorie(laeuft)
        .map_or_else(|| schritt::fehlerausgabe(laeuft), |k| format!("llama:{k}"));
    let failure_class = ergebnis
        .failure
        .as_ref()
        .map(|f| f.class)
        .filter(|_| hat_router);

    if !aufgeraeumt.cgroup_leer {
        return (
            ergebnis.kosten,
            ergebnis.detail,
            failure_class,
            TicketLaufErgebnis::CgroupFehler(aufgeraeumt.hinweis.unwrap_or_default()),
        );
    }

    let ende = if ende == Ende::Beendet
        && ergebnis.zustand != "succeeded"
        && (abbruch.ist_gesetzt() || abbruch_angefordert(daten_wurzel, kette_id))
    {
        Ende::Abbruch
    } else {
        ende
    };

    let ausgang = paralleles_ende_auswerten(
        ende,
        &ergebnis,
        &fehlerausgabe,
        daten_wurzel,
        ticket_wc_id,
        wt_baum,
        ticket_id,
        write_paths,
        wt_idx,
        wache_ref,
        base_commit_ref,
    );
    (ergebnis.kosten, ergebnis.detail, failure_class, ausgang)
}

#[allow(clippy::too_many_arguments)]
fn paralleles_ergebnis_bauen(
    ticket_id: String,
    attempt: u64,
    grant: schritt::Schritt,
    rolle: Rolle,
    router_wahl: Option<Wahl>,
    role_spec: Option<kalnor_protocol::ereignis::KettenRolle>,
    wt_branch: String,
    kosten: Kosten,
    detail: Option<String>,
    failure_class: Option<FehlerKlasse>,
    ausgang: TicketLaufErgebnis,
) -> ParallelesErgebnis {
    ParallelesErgebnis {
        ticket_id,
        attempt,
        grant,
        rolle,
        router_wahl,
        role_spec,
        wt_branch,
        kosten,
        detail,
        failure_class,
        ausgang,
    }
}

#[allow(clippy::too_many_arguments)]
fn paralleles_ende_auswerten(
    ende: Ende,
    ergebnis: &schritt::LaufErgebnis,
    fehlerausgabe: &str,
    daten_wurzel: &Path,
    ticket_wc_id: &str,
    wt_baum: &Path,
    ticket_id: &str,
    write_paths: &[String],
    wt_idx: usize,
    wache_ref: &WellenWorktreeWache,
    base_commit_ref: &str,
) -> TicketLaufErgebnis {
    match ende {
        Ende::Abbruch => TicketLaufErgebnis::Abbruch,
        Ende::KettenZeit => TicketLaufErgebnis::Timeout(
            "chain_time",
            format!("Die Kettenzeit ist im Ticket {ticket_id} abgelaufen"),
        ),
        Ende::Budget => TicketLaufErgebnis::Timeout(
            "budget",
            format!("Das Budget wurde im Ticket {ticket_id} überschritten"),
        ),
        Ende::UnbekannteKosten => TicketLaufErgebnis::Timeout(
            "unknown_cost",
            format!("Die Kosten im Ticket {ticket_id} sind unbekannt, ein Budget ist gesetzt"),
        ),
        Ende::Beendet if ergebnis.zustand == "succeeded" => ticket_worktree_uebernehmen(
            daten_wurzel,
            ticket_wc_id,
            wt_baum,
            ticket_id,
            write_paths,
            wt_idx,
            wache_ref,
            base_commit_ref,
        ),
        Ende::Beendet => match ergebnis.status {
            Some(LaufEndStatus::Timeout) => TicketLaufErgebnis::Fehler(format!(
                "Der Ticket-Lauf {ticket_id} hat das Zeitlimit erreicht"
            )),
            Some(LaufEndStatus::Killed) => TicketLaufErgebnis::Abbruch,
            _ => {
                let zusatz = if fehlerausgabe.is_empty() || ergebnis.failure.is_some() {
                    String::new()
                } else {
                    format!(": {fehlerausgabe}")
                };
                let ursache = ergebnis.failure.as_ref().map_or_else(String::new, |f| {
                    format!(". Ursache: {}", crate::fehlermeldung::meldung_absolut(f))
                });
                TicketLaufErgebnis::Fehler(format!(
                    "Ticket {ticket_id} endete mit Zustand {}{zusatz}{ursache}",
                    ergebnis.zustand
                ))
            }
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn ticket_worktree_uebernehmen(
    daten_wurzel: &Path,
    ticket_wc_id: &str,
    wt_baum: &Path,
    ticket_id: &str,
    write_paths: &[String],
    wt_idx: usize,
    wache_ref: &WellenWorktreeWache,
    base_commit_ref: &str,
) -> TicketLaufErgebnis {
    let leer_stand = KandidatStand {
        entries: Vec::new(),
        ignored: Vec::new(),
    };
    match Arbeitskopie::oeffnen(daten_wurzel, ticket_wc_id, wt_baum) {
        Ok(mut ticket_ak) => {
            match stand::schritt_pfade_pruefen(&ticket_ak, &leer_stand, write_paths) {
                Ok(()) => {
                    if let Err(f) = ticket_ak.uebernehmen(false) {
                        TicketLaufErgebnis::Fehler(format!(
                            "Ticket {ticket_id}: Übernahme in Worktree fehlgeschlagen: {f}"
                        ))
                    } else if let Some(wt) = wache_ref.worktree(wt_idx) {
                        match wellen::ticket_worktree_committen(wt, ticket_id).and_then(|_| {
                            wellen::ticket_worktree_pfade_pruefen(wt, base_commit_ref, write_paths)
                        }) {
                            Ok(pfade) => TicketLaufErgebnis::Ok {
                                gepruefte_pfade: pfade,
                            },
                            Err(WellenFehler::Pfadverstoss(v)) => {
                                TicketLaufErgebnis::Pfadverstoss(v)
                            }
                            Err(f) => TicketLaufErgebnis::Fehler(f.to_string()),
                        }
                    } else {
                        TicketLaufErgebnis::Fehler(
                            "interner Fehler: Worktree-Index fehlt".to_owned(),
                        )
                    }
                }
                Err(SchrittPfadFehler::Verstoss(v)) => {
                    TicketLaufErgebnis::Pfadverstoss(v.to_string())
                }
                Err(SchrittPfadFehler::Ermittlung(f)) => TicketLaufErgebnis::Fehler(f),
            }
        }
        Err(ArbeitskopieFehler::Fehlt(_)) => TicketLaufErgebnis::Ok {
            gepruefte_pfade: Vec::new(),
        },
        Err(f) => TicketLaufErgebnis::Fehler(format!("Ticket-Arbeitskopie {ticket_id}: {f}")),
    }
}
