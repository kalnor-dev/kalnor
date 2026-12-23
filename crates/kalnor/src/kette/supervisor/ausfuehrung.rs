//! Kernmethoden von `Kette` fuer Schrittausfuehrung, Routing, Kosten-Gate und Ausfallbehandlung.

use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protocol::ereignis::{
    KetteSchrittBeendet, KetteSchrittGestartet, KetteSchrittZurueckgesetzt, KetteWartet,
    KettenAusgang, KettenSchritt, LaufEndStatus,
};
use kalnor_protocol::{FehlerKlasse, LaufFehler, NeuesEreignis, Payload, Wert};
use kalnor_workcopy::{Arbeitskopie, ArbeitskopieFehler, KandidatStand};

use crate::kette::dateien::abbruch_angefordert;
use crate::kette::rollen::Rolle;
use crate::kette::router::{
    Anfrage, Anlass, Ausfall, Ausgaben, Ausweichregel, Entscheidung as RouterEntscheidung, Sperre,
    Wahl, kostenart, waehle,
};
use crate::kette::router_kontext::grund_text;
use crate::kette::schritt::{self, Ende, Grenzen, Umgebung};
use crate::kette::stand::{self, StandFehler};
use crate::konfig;

use super::*;

impl Kette<'_> {
    pub(super) fn ledger(&self) -> &SqliteLedger {
        self.daten.ledger.as_ref()
    }

    pub(super) fn ereignis(&self, payload: Payload) -> Result<(), KettenEnde> {
        self.ledger()
            .anhaengen(
                &self.run_id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: konfig::jetzt_ts(),
                    actor_id: self.actor.clone(),
                    payload,
                },
            )
            .map(|_| ())
            .map_err(|f| KettenEnde::Fehler(format!("Ledger: {f}")))
    }

    pub(super) fn umgebung(&self) -> Umgebung<'_> {
        Umgebung {
            daten: &self.daten.wurzel,
            ledger: self.ledger(),
            programm: &self.programm,
            kette: self.run_id.as_str(),
            cwd: &self.cwd,
            workcopy_id: &self.workcopy_id,
            klasse: &self.klasse,
            lease_epoch: self.epoche,
            abbruch: &self.abbruch,
            preise: &self.preise,
        }
    }

    pub(super) fn rest(&self) -> Duration {
        self.frist.saturating_duration_since(Instant::now())
    }

    pub(super) fn fortschritt(&self, text: &str) {
        eprintln!("{}", fortschritt_zeile(text));
    }

    /// Gemeinsame Vorpruefungen vor jedem Schritt: Abbruch, Kettenzeit, `--max-steps`,
    /// Budget (nur Restbudget und unbekannte Kosten, die beobachtet werden waehrend
    /// des Schritts).
    pub(super) fn vor_schritt(&self) -> Result<(), KettenEnde> {
        self.vor_ende()?;
        if self.schritte >= self.max_steps {
            return Err(KettenEnde::Timeout(
                "max_steps",
                format!(
                    "--max-steps {} erreicht, bevor ein nötiger Schritt gestartet werden konnte",
                    self.max_steps
                ),
            ));
        }
        if let Some(budget) = self.budget {
            if self.kosten.unbekannt {
                return Err(KettenEnde::Timeout(
                    "unknown_cost",
                    "Die Kosten eines Schritts sind unbekannt, ein Budget ist gesetzt".to_owned(),
                ));
            }
            // Im Modus auto beantwortet das Router-Gate (`ausgaben + schaetzung <= budget`)
            // die Budgetfrage vor dem Schritt: ein Abo-Review mit Schaetzung 0 darf nach
            // einem Umsetzer starten, der das Budget genau verbraucht hat.
            if self.router.is_none() && self.kosten.bekannt > 0 && self.kosten.bekannt >= budget {
                return Err(KettenEnde::Timeout(
                    "budget",
                    format!(
                        "Das Budget ist erschöpft ({} von {} Mikro-USD)",
                        self.kosten.bekannt, budget
                    ),
                ));
            }
        }
        if self.budget_equiv.is_some() && self.kosten.equiv_unbekannt {
            return Err(KettenEnde::Timeout(
                "unknown_cost",
                "Der Gegenwert eines Schritts ist unbekannt, ein Gegenwert-Budget ist gesetzt"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// Abbruch und Kettenfrist, unmittelbar vor einem Schritt, vor `chain_ready` und
    /// vor `run_finished`: die Abbruchmarke wird direkt gelesen (der Waechter braucht
    /// einen Takt).
    pub(super) fn vor_ende(&self) -> Result<(), KettenEnde> {
        if self.abbruch.ist_gesetzt()
            || abbruch_angefordert(&self.daten.wurzel, self.run_id.as_str())
        {
            return Err(KettenEnde::Abgebrochen);
        }
        if self.rest().is_zero() {
            return Err(KettenEnde::Timeout(
                "chain_time",
                "Die Kettenzeit ist erschöpft".to_owned(),
            ));
        }
        Ok(())
    }

    /// Kosten nach jedem Kindende (auch dem letzten): Budget ueberschritten oder
    /// Kosten unbekannt bei gesetztem Budget ist ein Stopp, auch wenn der Schritt
    /// selbst gelungen ist. Ein Kind, das sein Kosten-Gate ausgeloest hat, meldet das im Detail.
    pub(super) fn kosten_pruefen(
        &self,
        name: &str,
        detail: Option<&str>,
    ) -> Result<(), KettenEnde> {
        let unbekannt = |was: String| KettenEnde::Timeout("unknown_cost", was);
        let zu_teuer = |was: String| KettenEnde::Timeout("budget", was);
        if let Some(budget) = self.budget {
            if self.kosten.unbekannt || detail.is_some_and(|d| d.starts_with("unknown_cost")) {
                return Err(unbekannt(format!(
                    "Die Kosten im Schritt {name} sind unbekannt, ein Budget ist gesetzt"
                )));
            }
            if self.kosten.bekannt > budget || detail.is_some_and(|d| d.starts_with("budget")) {
                return Err(zu_teuer(format!(
                    "Das Budget wurde im Schritt {name} erreicht oder überschritten ({} von {budget} Mikro-USD; \
                     der Überhang ist höchstens die Anfrage, die schon unterwegs war)",
                    self.kosten.bekannt
                )));
            }
        }
        if let Some(budget) = self.budget_equiv {
            if self.kosten.equiv_unbekannt {
                return Err(unbekannt(format!(
                    "Der Gegenwert im Schritt {name} ist unbekannt, ein Gegenwert-Budget ist gesetzt"
                )));
            }
            if self.kosten.equiv > budget {
                return Err(zu_teuer(format!(
                    "Das Gegenwert-Budget wurde im Schritt {name} überschritten ({} von {budget} Mikro-USD)",
                    self.kosten.equiv
                )));
            }
        }
        Ok(())
    }

    /// Bisherige Ausgaben der Kette fuer den Router.
    pub(super) fn ausgaben(&self) -> Ausgaben {
        Ausgaben {
            usd: self.kosten.bekannt,
            usd_unbekannt: self.kosten.unbekannt,
            equiv: self.kosten.equiv,
            equiv_unbekannt: self.kosten.equiv_unbekannt,
        }
    }

    /// Entscheidung des Routers mit den bisherigen Ausgaben (nur Modus auto).
    pub(super) fn waehlen(&self, a: &Anfrage) -> Result<RouterEntscheidung, KettenEnde> {
        let kk = self
            .router
            .as_ref()
            .ok_or_else(|| KettenEnde::Fehler("interner Fehler: kein Router".to_owned()))?;
        let mut k = kk
            .kontext(&self.preise, self.ausgaben())
            .map_err(|f| KettenEnde::Fehler(format!("Router: {f}")))?;
        k.sperrliste = self.aktive_sperren();
        waehle(&kk.politik, &k, a).map_err(|f| KettenEnde::Fehler(format!("Router: {f}")))
    }

    /// Rollenwahl: im Modus fixed die feste Rolle, im Modus auto die Anfrage.
    pub(super) fn wahl_fuer(&self, fest: &Rolle, a: impl FnOnce() -> Anfrage) -> RollenWahl {
        if self.router.is_some() {
            RollenWahl::Router(a())
        } else {
            RollenWahl::Fest(fest.clone())
        }
    }

    /// Modus auto: entscheidet unmittelbar vor der Schrittfreigabe und schreibt
    /// `routing_decision` (vor `chain_step_started`). Eine blockierte Entscheidung
    /// beendet die Kette.
    pub(super) fn rolle_aufloesen(
        &mut self,
        name: &str,
        wahl: &RollenWahl,
    ) -> Result<(Rolle, Option<Wahl>), KettenEnde> {
        let a = match wahl {
            RollenWahl::Fest(rolle) => return Ok((rolle.clone(), None)),
            RollenWahl::Router(a) => a,
        };
        let entscheidung = self.waehlen(a)?;
        let gewaehlt = wahl_oder_grund(&entscheidung).map_err(|g| blockiert_ende(name, g))?;
        let ereignis = entscheidung.ereignis().ok_or_else(|| {
            KettenEnde::Fehler("interner Fehler: Entscheidung ohne Ereignis".to_owned())
        })?;
        self.ereignis(Payload::RoutingDecision(ereignis))?;
        pause(&format!("{name}.routed"));
        Ok((gewaehlt.rolle(), Some(gewaehlt)))
    }

    pub(super) fn schritt_beendet(
        &self,
        step: KettenSchritt,
        attempt: u64,
        schritt: Option<&schritt::Schritt>,
        outcome: KettenAusgang,
        candidate: Option<String>,
        ignoriert: Option<Vec<String>>,
    ) -> Result<(), KettenEnde> {
        self.schritt_beendet_mit_klasse(step, attempt, schritt, outcome, candidate, ignoriert, None)
    }

    /// Wie [`Kette::schritt_beendet`], mit der Fehlerklasse des Schrittlaufs (nur Modus auto,
    /// contract 0.21.0).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn schritt_beendet_mit_klasse(
        &self,
        step: KettenSchritt,
        attempt: u64,
        schritt: Option<&schritt::Schritt>,
        outcome: KettenAusgang,
        candidate: Option<String>,
        ignoriert: Option<Vec<String>>,
        klasse: Option<FehlerKlasse>,
    ) -> Result<(), KettenEnde> {
        self.ereignis(Payload::ChainStepFinished(KetteSchrittBeendet {
            step,
            attempt,
            step_run_id: schritt.map(|s| s.step_run_id.as_str().to_owned()),
            grant_sha256: schritt.map(|s| s.grant_sha256.clone()),
            outcome,
            candidate_sha256: candidate,
            ignored_removed: ignoriert,
            role_spec: schritt.and(self.schritt_rolle.clone()),
            failure_class: klasse,
        }))
    }

    /// Fuehrt einen Schrittlauf aus. Gibt nur bei einem erfolgreichen Ende des Laufs
    /// ein [`Gelaufen`] zurueck (der Aufrufer schreibt dann `chain_step_finished` nach
    /// seiner Pruefung); in allen anderen Faellen ist `chain_step_finished` geschrieben
    /// und die Kette endet.
    pub(super) fn lauf_schritt_einmal(
        &mut self,
        step: KettenSchritt,
        attempt: u64,
        wahl: &RollenWahl,
        access: &str,
        prompt: String,
    ) -> Result<Gelaufen, KettenEnde> {
        self.vor_schritt()?;
        let name = schritt_name(step);
        let rolle_name = name; // plan, implement, repair, review
        let (rolle, router_wahl) = self.rolle_aufloesen(name, wahl)?;
        let rolle = &rolle;
        self.schritt_rolle = self.router.is_some().then(|| rolle.ereignis());
        self.schritte += 1;
        let rest_budget = self.budget.map(|b| b.saturating_sub(self.kosten.bekannt));
        let (vorbereitet, grant) = {
            let umgebung = self.umgebung();
            let vorbereitet =
                schritt::vorbereiten(&umgebung, rolle_name, rolle, access, rest_budget)
                    .map_err(|f| KettenEnde::Fehler(format!("Schrittfreigabe: {f}")))?;
            let grant = vorbereitet.schritt.clone();
            (vorbereitet, grant)
        };
        self.fortschritt(&format!(
            "{name} (Versuch {attempt}) mit {} ...",
            rolle.profil()
        ));
        self.ereignis(Payload::ChainStepStarted(KetteSchrittGestartet {
            step,
            attempt,
            step_run_id: Some(grant.step_run_id.as_str().to_owned()),
            grant_sha256: Some(grant.grant_sha256.clone()),
            role_spec: self.schritt_rolle.clone(),
        }))?;
        pause(&format!("{name}.before_start"));
        let grenzen = Grenzen {
            frist: self.frist,
            budget: self.budget,
            budget_equiv: self.budget_equiv,
            vorher: self.kosten,
        };
        let (ende, ergebnis, fehlerausgabe, aufgeraeumt) = self.schritt_kind_ausfuehren(
            step,
            attempt,
            name,
            &grant,
            vorbereitet,
            prompt,
            rolle,
            &grenzen,
        )?;
        self.kosten = self.kosten.plus(ergebnis.kosten);
        pause(&format!("{name}.after_end"));
        if !aufgeraeumt.cgroup_leer {
            self.aufgeraeumt = false;
            self.schritt_beendet(
                step,
                attempt,
                Some(&grant),
                KettenAusgang::Error,
                None,
                None,
            )?;
            return Err(KettenEnde::Fehler(format!(
                "Aufräumen nach dem Schritt {name} fehlgeschlagen: {} (die Reservierung bleibt; \
                 `kalnor recover` räumt auf)",
                aufgeraeumt.hinweis.unwrap_or_default()
            )));
        }
        self.ende_auswerten(
            step,
            attempt,
            name,
            &grant,
            ende,
            ergebnis,
            fehlerausgabe,
            rolle,
            router_wahl,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn schritt_kind_ausfuehren(
        &mut self,
        step: KettenSchritt,
        attempt: u64,
        name: &str,
        grant: &schritt::Schritt,
        vorbereitet: schritt::Vorbereitet,
        prompt: String,
        rolle: &Rolle,
        grenzen: &Grenzen,
    ) -> Result<(Ende, schritt::LaufErgebnis, String, schritt::Aufgeraeumt), KettenEnde> {
        let rest = self.rest();
        let schritte = self.schritte;
        let umgebung = self.umgebung();
        let mut laeuft = match schritt::starten(&umgebung, vorbereitet, prompt, rest) {
            Ok(l) => l,
            Err(f) => {
                if !f.aufgeraeumt {
                    self.aufgeraeumt = false;
                }
                self.schritt_beendet(step, attempt, Some(grant), KettenAusgang::Error, None, None)?;
                return Err(KettenEnde::Fehler(f.text));
            }
        };
        pause(&format!("{name}.after_start"));
        let ende = schritt::warten(&umgebung, &mut laeuft, grenzen);
        let aufgeraeumt = schritt::aufraeumen(&umgebung, &mut laeuft);
        let mut ergebnis =
            schritt::ergebnis_lesen(umgebung.ledger, &grant.step_run_id, umgebung.preise);
        if let Some(f) = test_ausfall(schritte, rolle.backend.name(), rolle.modell.as_deref()) {
            ergebnis.zustand = "failed".to_owned();
            ergebnis.status = Some(LaufEndStatus::Error);
            ergebnis.failure = Some(f);
        }
        let fehlerausgabe = schritt::llama_kategorie(&laeuft)
            .map_or_else(|| schritt::fehlerausgabe(&laeuft), |k| format!("llama:{k}"));
        Ok((ende, ergebnis, fehlerausgabe, aufgeraeumt))
    }

    #[allow(clippy::too_many_arguments)]
    fn ende_auswerten(
        &mut self,
        step: KettenSchritt,
        attempt: u64,
        name: &str,
        grant: &schritt::Schritt,
        ende: Ende,
        ergebnis: schritt::LaufErgebnis,
        fehlerausgabe: String,
        rolle: &Rolle,
        router_wahl: Option<Wahl>,
    ) -> Result<Gelaufen, KettenEnde> {
        let ende = if ende == Ende::Beendet
            && ergebnis.zustand != "succeeded"
            && (self.abbruch.ist_gesetzt()
                || abbruch_angefordert(&self.daten.wurzel, self.run_id.as_str()))
        {
            Ende::Abbruch
        } else {
            ende
        };
        if let Some(abgebrochen) = self.ende_abbruch_oder_limit(step, attempt, name, grant, ende)? {
            return Err(abgebrochen);
        }
        // Finale Kosten nach jedem Kindende, vor allem weiteren (auch vor `chain_ready`).
        if let Err(ende) = self.kosten_pruefen(name, ergebnis.detail.as_deref()) {
            self.schritt_beendet(
                step,
                attempt,
                Some(grant),
                KettenAusgang::Timeout,
                None,
                None,
            )?;
            return Err(ende);
        }
        if ergebnis.zustand == "succeeded" {
            return Ok(Gelaufen {
                step,
                attempt,
                schritt: grant.clone(),
                text: ergebnis.text.unwrap_or_default(),
                rolle: rolle.clone(),
                wahl: router_wahl,
            });
        }
        Err(self.ende_fehlgeschlagen(
            step,
            attempt,
            name,
            grant,
            &ergebnis,
            &fehlerausgabe,
            router_wahl,
        )?)
    }

    fn ende_abbruch_oder_limit(
        &mut self,
        step: KettenSchritt,
        attempt: u64,
        name: &str,
        grant: &schritt::Schritt,
        ende: Ende,
    ) -> Result<Option<KettenEnde>, KettenEnde> {
        match ende {
            Ende::Abbruch => {
                self.schritt_beendet(
                    step,
                    attempt,
                    Some(grant),
                    KettenAusgang::Cancelled,
                    None,
                    None,
                )?;
                Ok(Some(KettenEnde::Abgebrochen))
            }
            Ende::KettenZeit => {
                self.schritt_beendet(
                    step,
                    attempt,
                    Some(grant),
                    KettenAusgang::Timeout,
                    None,
                    None,
                )?;
                Ok(Some(KettenEnde::Timeout(
                    "chain_time",
                    format!("Die Kettenzeit ist im Schritt {name} abgelaufen"),
                )))
            }
            Ende::Budget => {
                self.schritt_beendet(
                    step,
                    attempt,
                    Some(grant),
                    KettenAusgang::Timeout,
                    None,
                    None,
                )?;
                Ok(Some(KettenEnde::Timeout(
                    "budget",
                    format!(
                        "Das Budget wurde im Schritt {name} überschritten (der Überhang ist höchstens \
                         die Anfrage, die bei der Beobachtung lief)"
                    ),
                )))
            }
            Ende::UnbekannteKosten => {
                self.schritt_beendet(
                    step,
                    attempt,
                    Some(grant),
                    KettenAusgang::Timeout,
                    None,
                    None,
                )?;
                Ok(Some(KettenEnde::Timeout(
                    "unknown_cost",
                    format!("Die Kosten im Schritt {name} sind unbekannt, ein Budget ist gesetzt"),
                )))
            }
            Ende::Beendet => Ok(None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ende_fehlgeschlagen(
        &mut self,
        step: KettenSchritt,
        attempt: u64,
        name: &str,
        grant: &schritt::Schritt,
        ergebnis: &schritt::LaufErgebnis,
        fehlerausgabe: &str,
        router_wahl: Option<Wahl>,
    ) -> Result<KettenEnde, KettenEnde> {
        match ergebnis.status {
            Some(LaufEndStatus::Timeout) => {
                self.schritt_beendet(
                    step,
                    attempt,
                    Some(grant),
                    KettenAusgang::Timeout,
                    None,
                    None,
                )?;
                if self.rest() <= Duration::from_secs(3) {
                    return Ok(KettenEnde::Timeout(
                        "chain_time",
                        format!("Die Kettenzeit ist im Schritt {name} abgelaufen"),
                    ));
                }
                Ok(KettenEnde::Fehler(format!(
                    "Der Schrittlauf {name} hat das Zeitlimit erreicht"
                )))
            }
            Some(LaufEndStatus::Killed) => {
                self.schritt_beendet(
                    step,
                    attempt,
                    Some(grant),
                    KettenAusgang::Cancelled,
                    None,
                    None,
                )?;
                Ok(KettenEnde::Abgebrochen)
            }
            _ => {
                let klasse = ergebnis
                    .failure
                    .as_ref()
                    .map(|f| f.class)
                    .filter(|_| self.router.is_some());
                self.schritt_beendet_mit_klasse(
                    step,
                    attempt,
                    Some(grant),
                    KettenAusgang::Error,
                    None,
                    None,
                    klasse,
                )?;
                let zusatz = if fehlerausgabe.is_empty() || ergebnis.failure.is_some() {
                    String::new()
                } else {
                    format!(": {fehlerausgabe}")
                };
                let ursache = ergebnis.failure.as_ref().map_or_else(String::new, |f| {
                    format!(". Ursache: {}", crate::fehlermeldung::meldung_absolut(f))
                });
                let ende = KettenEnde::Fehler(format!(
                    "Der Schrittlauf {name} endete mit dem Zustand {}{zusatz}{ursache}",
                    ergebnis.zustand
                ));
                if self.router.is_some()
                    && let Some(failure) = ergebnis.failure.clone()
                {
                    self.letzter_ausfall = Some(AusfallInfo {
                        step,
                        attempt,
                        step_run_id: grant.step_run_id.as_str().to_owned(),
                        failure,
                        wahl: router_wahl,
                        ende: ende.clone(),
                    });
                }
                Ok(ende)
            }
        }
    }

    /// Fuehrt einen Schritt aus, mit dem Ausfallpfad (Entwurf 4.5, nur Modus auto mit
    /// Abschnitt `failover`): scheitert der Schrittlauf mit strukturierter Ursache, entscheidet
    /// [`Kette::nach_ausfall`] zwischen Ende, Warten mit demselben Eintrag (`repeat`) und
    /// Ausweichen (`sidestep`). Jeder neue Versuch ist ein neuer Schrittlauf mit eigener
    /// Freigabe. `vorher` ist der Stand der Arbeitskopie vor dem Schritt, nur bei Schritten, die
    /// schreiben (Regel 4.4).
    pub(super) fn lauf_schritt(
        &mut self,
        step: KettenSchritt,
        attempt: u64,
        wahl: &RollenWahl,
        access: &str,
        prompt: String,
        vorher: Option<&KandidatStand>,
    ) -> Result<Gelaufen, KettenEnde> {
        self.schritt_nr += 1;
        // Der logische Versuch der urspruenglichen Wahl: Wiederholungen (Warten) behalten ihn,
        // nur ein Ausweichen zaehlt fuer den Router als Versuch ab 2.
        let versuch = match wahl {
            RollenWahl::Router(a) => a.versuch,
            RollenWahl::Fest(_) => attempt,
        };
        let mut aktuell = wahl.clone();
        loop {
            self.letzter_ausfall = None;
            match self.lauf_schritt_einmal(step, attempt, &aktuell, access, prompt.clone()) {
                Ok(g) => return Ok(g),
                Err(ende) => {
                    let Some(ausfall) = self.letzter_ausfall.take() else {
                        return Err(ende);
                    };
                    aktuell = self.nach_ausfall(ausfall, &aktuell, versuch, vorher)?;
                }
            }
        }
    }

    /// Die gerade gueltigen Sperren der Sperrliste (abgelaufene fallen heraus).
    pub(super) fn aktive_sperren(&self) -> Vec<Sperre> {
        let jetzt = Instant::now();
        self.sperren
            .iter()
            .filter(|g| match g.bis {
                SperrBis::Zeit(t) => jetzt < t,
                SperrBis::Schritt(nr) => nr == self.schritt_nr,
                SperrBis::Kettenende => true,
            })
            .map(|g| g.sperre.clone())
            .collect()
    }

    /// Restzeit, die nach einem Warten mindestens bleiben muss: 5 Minuten oder 20 % der
    /// Kettenzeit, je nachdem was mehr ist. Ein Schritt (Plan, Umsetzung, Review) braucht
    /// Minuten; wer erst wartet und dann ohnehin in `chain_time` laeuft, haelt die Reservierung
    /// des Ordners fuer nichts. Kurze Ketten warten darum nicht, sie weichen aus oder enden.
    pub(super) fn mindest_rest(&self) -> Duration {
        mindest_rest_von(self.kettenzeit)
    }

    /// Wartezeit bis zum Reset, wenn er bekannt und erreichbar ist (hoechstens `max_wait_ms`
    /// und kuerzer als die Restzeit der Kette): `rate_limited` nach `Retry-After`, sonst
    /// `cooldown_ms`; `quota_window` bis `resets_at`. Die Wartezeit zaehlt zur Kettenzeit (F8).
    pub(super) fn wartezeit(
        &self,
        f: &LaufFehler,
        abkuehlung_ms: Option<u64>,
        max_wait_ms: u64,
    ) -> Option<Duration> {
        let ms = match f.class {
            FehlerKlasse::RateLimited => match f.retry_after_ms {
                Wert::Bekannt(ms) => Some(ms),
                Wert::Unbekannt => abkuehlung_ms,
            },
            FehlerKlasse::QuotaWindow => match f.resets_at {
                Wert::Bekannt(s) => {
                    let jetzt = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
                    Some(
                        s.saturating_mul(1000).saturating_sub(jetzt)
                            + u64::try_from(RESET_AUFSCHLAG.as_millis()).unwrap_or(0),
                    )
                }
                Wert::Unbekannt => None,
            },
            _ => None,
        }?;
        let dauer = Duration::from_millis(ms);
        // Nach dem Warten muss noch Zeit fuer den Schritt bleiben (siehe `mindest_rest`).
        (ms <= max_wait_ms && self.rest().saturating_sub(dauer) >= self.mindest_rest())
            .then_some(dauer)
    }

    /// Traegt den gescheiterten Anbieter in die Sperrliste ein (Entwurf 4.5): `billing` bis
    /// Kettenende, `quota_window` bis `resets_at` (ohne Angabe bis Kettenende), `rate_limited`
    /// fuer die Abkuehlzeit, alle anderen Klassen fuer den Rest des Schritts.
    pub(super) fn sperren_eintragen(
        &mut self,
        f: &LaufFehler,
        gescheitert: &Wahl,
        abkuehlung_ms: Option<u64>,
        reset: Option<Duration>,
    ) {
        let bis = sperr_ende(f, abkuehlung_ms, reset, self.schritt_nr, Instant::now());
        self.sperren.push(Gesperrt {
            sperre: Sperre::nach_ausfall(f.class, gescheitert),
            bis,
        });
    }

    /// Ende der Kette nach einem Ausfall ohne Weg weiter: die urspruengliche Meldung, mit dem
    /// Grund, warum nicht ausgewichen wurde. Budgetgruende enden wie sonst im Lauf.
    pub(super) fn ausfall_ende(a: &AusfallInfo, grund: &'static str) -> KettenEnde {
        match blockiert_ende(schritt_name(a.step), grund) {
            e @ KettenEnde::Timeout(..) => e,
            _ => match &a.ende {
                KettenEnde::Fehler(t) => KettenEnde::Fehler(format!(
                    "{t}; kein Ausweichen: {grund} ({})",
                    grund_text(grund)
                )),
                anderes => anderes.clone(),
            },
        }
    }

    /// Entscheidet nach einem gescheiterten Schrittlauf (Entwurf 4.5). Gibt die Rollenwahl des
    /// neuen Versuchs zurueck (nach Warten `repeat`, sonst `sidestep`) oder das Kettenende.
    pub(super) fn nach_ausfall(
        &mut self,
        a: AusfallInfo,
        aktuell: &RollenWahl,
        versuch: u64,
        vorher: Option<&KandidatStand>,
    ) -> Result<RollenWahl, KettenEnde> {
        let (RollenWahl::Router(alt), Some(gescheitert)) = (aktuell, a.wahl.clone()) else {
            return Err(a.ende);
        };
        let Some(f) = self
            .router
            .as_ref()
            .and_then(|k| k.politik.failover())
            .cloned()
        else {
            return Err(a.ende);
        };
        let regel = f.regel(a.failure.class);
        if !regel.dann.weicht_aus() {
            return Err(a.ende);
        }
        if self.ausweichungen >= f.max_sidesteps {
            return Err(Self::ausfall_ende(&a, "max_sidesteps"));
        }
        let ausfall = Ausfall {
            klasse: a.failure.class,
            step_run_id: Some(a.step_run_id.clone()),
            bisher: self.ausweichungen,
        };
        let warte = self.wartezeit(&a.failure, regel.abkuehlung_ms, f.max_wait_ms);
        let mut neu: Option<(RollenWahl, Option<Duration>)> = None;
        let mut blockiert: &'static str = "no_sidestep_candidate";
        if !(regel.dann == Ausweichregel::WaitThenSidestep && warte.is_some()) {
            // Ausweichen: der Anbieter kommt in die Sperrliste, der Router sucht den Ersatz.
            self.sperren_eintragen(&a.failure, &gescheitert, regel.abkuehlung_ms, warte);
            let anfrage = Anfrage {
                anlass: Anlass::Ausweichen {
                    vorher: gescheitert.clone(),
                    ausfall: ausfall.clone(),
                },
                versuch: versuch.max(2),
                ..alt.clone()
            };
            match wahl_oder_grund(&self.waehlen(&anfrage)?) {
                Ok(ersatz) => {
                    // Wechselt die Kostenart (Abo, API mit echtem Geld, lokal), steht das
                    // sichtbar in der Fortschrittszeile (und im Status).
                    let (von, nach) = (kostenart(gescheitert.backend), kostenart(ersatz.backend));
                    if von != nach {
                        let text = match nach {
                            "api" => "API, echtes Geld",
                            "subscription" => "Abo",
                            _ => "lokal",
                        };
                        self.fortschritt(&format!("ausgewichen auf {} ({text})", ersatz.id()));
                    }
                    neu = Some((RollenWahl::Router(anfrage), None));
                }
                Err(grund) => blockiert = grund,
            }
        }
        if neu.is_none() {
            let wartet = match regel.dann {
                Ausweichregel::WaitThenSidestep | Ausweichregel::SidestepThenWait => warte,
                _ => None,
            };
            let Some(dauer) = wartet else {
                return Err(Self::ausfall_ende(&a, blockiert));
            };
            // Derselbe Eintrag nach dem Reset: die eben eingetragene Sperre entfaellt.
            if regel.dann == Ausweichregel::SidestepThenWait {
                self.sperren.pop();
            }
            let anfrage = Anfrage {
                anlass: Anlass::Wiederholung {
                    vorher: gescheitert.clone(),
                    ausfall: Some(ausfall),
                },
                versuch,
                ..alt.clone()
            };
            // Die Wiederholung muss waehlbar sein, bevor gewartet oder verworfen wird.
            if let Err(grund) = wahl_oder_grund(&self.waehlen(&anfrage)?) {
                return Err(Self::ausfall_ende(&a, grund));
            }
            neu = Some((RollenWahl::Router(anfrage), Some(dauer)));
        }
        let Some((wahl, wartet)) = neu else {
            return Err(a.ende);
        };
        // Grenzen vor dem Verwerfen und Warten: max_steps, Budget, Abbruch und Kettenzeit
        // (sonst wartete die Kette, hielte die Reservierung und endete trotzdem).
        self.vor_schritt()?;
        // Regel 4.4: nur auf sauberem Stand neu starten.
        self.arbeitskopie_fuer_neuversuch(&a, vorher)?;
        if let Some(dauer) = wartet {
            self.warten(&a, &gescheitert, dauer)?;
        }
        self.ausweichungen += 1;
        Ok(wahl)
    }

    /// Regel 4.4 (F10): `plan` und `review` schreiben nicht. Ein Umsetzer, der Aenderungen
    /// hinterliess, wird verworfen (`oben` war vor dem ersten Schreiber leer) und meldet
    /// `chain_step_reset`; eine Reparatur mit Aenderungen beendet die Kette.
    pub(super) fn arbeitskopie_fuer_neuversuch(
        &self,
        a: &AusfallInfo,
        vorher: Option<&KandidatStand>,
    ) -> Result<(), KettenEnde> {
        let Some(vorher) = vorher else {
            return Ok(());
        };
        // Ignorierte Eintraege (Build-Reste wie `target/`) zaehlen als Aenderung.
        let jetzt = self.stand_jetzt()?;
        if jetzt.entries == vorher.entries && jetzt.ignored == vorher.ignored {
            return Ok(());
        }
        if a.step == KettenSchritt::Repair {
            return Err(match &a.ende {
                KettenEnde::Fehler(t) => KettenEnde::Fehler(format!(
                    "{t}; kein Neustart: die Reparatur hat Änderungen hinterlassen"
                )),
                anderes => anderes.clone(),
            });
        }
        let dateien = self
            .arbeitskopie()?
            .verwerfen()
            .map_err(|f| KettenEnde::Fehler(format!("Arbeitskopie nicht verworfen: {f}")))?;
        self.fortschritt(&format!(
            "{} (Versuch {}): {dateien} Datei(en) der gescheiterten Umsetzung verworfen",
            schritt_name(a.step),
            a.attempt
        ));
        self.ereignis(Payload::ChainStepReset(KetteSchrittZurueckgesetzt {
            step: a.step,
            attempt: a.attempt,
            files: dateien as u64,
        }))
    }

    /// Wartet bis zum Reset (`chain_wait`). Unterbrechbar: Abbruch und Kettenzeit gelten in
    /// jedem Takt, ein Abbruch endet die Kette sofort als Abbruch. Die Reservierung des
    /// Ordners bleibt stehen; stirbt der Supervisor, raeumt `recover` auf und setzt nicht fort.
    pub(super) fn warten(
        &self,
        a: &AusfallInfo,
        gescheitert: &Wahl,
        dauer: Duration,
    ) -> Result<(), KettenEnde> {
        let name = schritt_name(a.step);
        let bis = time::OffsetDateTime::now_utc() + dauer;
        let bis_text = bis
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default();
        self.ereignis(Payload::ChainWait(KetteWartet {
            step: a.step,
            attempt: a.attempt,
            backend: gescheitert.backend.name().to_owned(),
            class: a.failure.class,
            until: bis_text,
        }))?;
        self.fortschritt(&format!(
            "{name} (Versuch {}): {} bei {}, wartet {} s, dann derselbe Eintrag noch einmal",
            a.attempt,
            a.failure.class.name(),
            gescheitert.backend.name(),
            dauer.as_secs()
        ));
        pause(&format!("{name}.waiting"));
        let ende = Instant::now() + test_wartezeit().unwrap_or(dauer);
        loop {
            self.vor_ende()?;
            let rest = ende.saturating_duration_since(Instant::now());
            if rest.is_zero() {
                return Ok(());
            }
            std::thread::sleep(rest.min(Duration::from_millis(20)));
        }
    }

    pub(super) fn arbeitskopie(&self) -> Result<Arbeitskopie, KettenEnde> {
        Arbeitskopie::oeffnen(&self.daten.wurzel, &self.workcopy_id, &self.cwd)
            .map_err(|f| KettenEnde::Fehler(format!("Arbeitskopie: {f}")))
    }

    /// Stand der Arbeitskopie; ohne Arbeitskopie (noch kein Umsetzer lief) der leere Stand.
    pub(super) fn stand_jetzt(&self) -> Result<KandidatStand, KettenEnde> {
        match Arbeitskopie::oeffnen(&self.daten.wurzel, &self.workcopy_id, &self.cwd) {
            Ok(ak) => ak
                .kandidat_stand()
                .map_err(|f| KettenEnde::Fehler(format!("Arbeitskopie: {f}"))),
            Err(ArbeitskopieFehler::Fehlt(_)) => Ok(KandidatStand {
                entries: Vec::new(),
                ignored: Vec::new(),
            }),
            Err(f) => Err(KettenEnde::Fehler(format!("Arbeitskopie: {f}"))),
        }
    }

    pub(super) fn basis_pruefen(&self) -> Result<(), KettenEnde> {
        stand::basis_pruefen(&self.cwd, &self.basis_hash).map_err(|f| match f {
            StandFehler::BasisGeaendert { .. } => KettenEnde::Fehler(format!("base_changed: {f}")),
            andere => KettenEnde::Fehler(format!("Stand: {andere}")),
        })
    }

    pub(super) fn kandidat_pruefen(&self, candidate: &str) -> Result<(), KettenEnde> {
        let ak = self.arbeitskopie()?;
        stand::kandidat_pruefen(&ak, &self.basis_hash, candidate)
            .map_err(|f| KettenEnde::Fehler(format!("candidate_mismatch: {f}")))
    }
}
