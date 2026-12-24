//! Aufbau des `routing_decision`-Ereignisses fuer feste Wahl (`--route fixed`)
//! sowie Anbindung des 15-Filter-Routers (`kette/router.rs`) fuer `kalnor run --route auto`
//! inkl. `--max-tier`, `--budget-equiv-usd`, `--explain` und Sidestep-Failover bei
//! `rate_limited`/`overloaded`.

use std::collections::BTreeMap;
use std::path::Path;

use kalnor_ledger::preise::PreisTabelle;
use kalnor_protocol::ereignis::{
    FehlerKlasse, GefilterterKandidat, Grundlage, NachAusfall, RoutingAnlass, RoutingEntscheidung,
    Schritt,
};
use kalnor_sandbox::Vertraulichkeitsklasse;

use crate::backend::Backend;
use crate::effort;
use crate::kette::router::{
    Anfrage, Anlass, Ausfall, Ausgaben, Entscheidung, Ergebnis, Kontext, KontingentQuelle,
    LeiterRolle, Merkmale, MessQuelle, Messwert, Politik, RouterSchritt, Sperre, Wahl, modellinfo,
    waehle,
};
use crate::kette::router_kontext::{
    grund_text, kontingent_aus_ledger, ledger_lesen, max_tier_parsen, messwerte, ordner_merkmale,
    politik_laden,
};
use crate::konfig;
use crate::zugriff::Stufe;

/// Feste Routing-Wahl der CLI: das mit `--backend` gewaehlte Backend, ungemessen.
/// Kandidaten sind immer alle Backends.
pub fn routing_entscheidung(policy_version: String, gewaehlt: Backend) -> RoutingEntscheidung {
    RoutingEntscheidung {
        step: Schritt::Implement,
        task_type: "cli.run".to_owned(),
        candidates: Backend::alle()
            .iter()
            .map(|backend| backend.name().to_owned())
            .collect(),
        filtered_out: Vec::new(),
        chosen: Some(gewaehlt.name().to_owned()),
        scores: BTreeMap::new(),
        basis: Some(Grundlage::UnmeasuredStartOrder),
        policy_version,
        reason: None,
        after_failure: None,
    }
}

/// Liest die `policy_version` aus `config/routing.start.json`.
pub fn routing_policy_version(text: &str) -> String {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|wert| {
            wert.get("policy_version")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "unbekannt".to_owned())
}

/// Parst einen positiven USD-Betrag exakt als ganzzahlige Mikro-USD (ohne Gleitkomma,
/// hoechstens 6 Nachkommastellen).
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn der Betrag leer, negativ, ungültig formatiert ist
/// oder mehr als 6 Nachkommastellen bzw. einen Überlauf enthält.
pub fn usd_mikro_parsen(text: &str) -> Result<u64, String> {
    let sauber = text.trim();
    if sauber.is_empty() {
        return Err("Amount is missing".to_owned());
    }
    if sauber.starts_with('-') || sauber.starts_with('+') {
        return Err(format!("Invalid USD amount {text:?} (must be >= 0)"));
    }
    let (ganz_str, bruch_str) = match sauber.split_once('.') {
        Some((g, b)) => {
            if b.contains('.') {
                return Err(format!("Invalid USD amount {text:?}"));
            }
            (g, b)
        }
        None => (sauber, ""),
    };
    if ganz_str.is_empty() && bruch_str.is_empty() {
        return Err(format!("Invalid USD amount {text:?}"));
    }
    if !ganz_str.bytes().all(|b| b.is_ascii_digit())
        || !bruch_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(format!("Invalid USD amount {text:?}"));
    }
    if bruch_str.len() > 6 {
        return Err(format!(
            "Invalid USD amount {text:?}: at most 6 decimal places allowed"
        ));
    }
    let ganz: u64 = if ganz_str.is_empty() {
        0
    } else {
        ganz_str
            .parse()
            .map_err(|_| format!("USD amount {text:?} is too large"))?
    };
    let mut bruch_mikro: u64 = 0;
    let mut faktor: u64 = 100_000;
    for byte in bruch_str.bytes() {
        bruch_mikro += u64::from(byte - b'0') * faktor;
        faktor /= 10;
    }
    let gesamt = ganz
        .checked_mul(1_000_000)
        .and_then(|v| v.checked_add(bruch_mikro))
        .ok_or_else(|| format!("USD amount {text:?} is too large"))?;
    if gesamt == 0 {
        return Err("Budget must be greater than 0".to_owned());
    }
    Ok(gesamt)
}

/// Eingabeparameter fuer `kalnor run --route auto`.
#[derive(Debug, Clone)]
pub struct AutoRouteOptionen {
    /// Effektive Vertraulichkeitsklasse (`local`, `subscription`, `external`).
    pub klasse: String,
    /// Geparste Datenklasse.
    pub datenklasse: Vertraulichkeitsklasse,
    /// Zugriffsstufe des Einzellaufs (`none`, `read`, `write`, `exec`).
    pub zugriff: Stufe,
    /// Optionale Obergrenze (`--max-tier NAME|N`).
    pub max_tier: Option<String>,
    /// Optionales Gegenwert-Budget in Mikro-USD (`--budget-equiv-usd`).
    pub budget_equiv_micro_usd: Option<u64>,
    /// Optionaler Effort-Override (`--effort`).
    pub effort_override: Option<String>,
}

/// Ein Kandidat in der Einzellauf-Router-Entscheidung (inkl. Filtergrund).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoKandidat {
    /// Eindeutige Kennung des Router-Kandidaten.
    pub id: String,
    /// Optionaler Filtergrund, falls der Kandidat ausgeschlossen wurde.
    pub gefiltert: Option<String>,
}

/// Ergebnis einer Einzellauf-Entscheidung des Auto-Routers.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoEntscheidung {
    /// Abgeleitete Aufgabenklasse (z. B. `routine`, `complex`).
    pub aufgabenklasse: String,
    /// Ausgewählter Kandidat, sofern einer geeignet war.
    pub wahl: Option<Wahl>,
    /// Ablehnungsgrund, falls kein Kandidat gewählt werden konnte.
    pub blockiert_grund: Option<String>,
    /// Alle geprüften Kandidaten samt eventuellem Filtergrund.
    pub kandidaten: Vec<AutoKandidat>,
    /// Protokolliertes `routing_decision`-Ereignis bei erfolgreicher Wahl.
    pub ereignis: Option<RoutingEntscheidung>,
}

/// Zustand des Auto-Routers fuer einen `kalnor run --route auto`-Lauf (inkl. Sidestep-Sperrliste).
#[derive(Debug, Clone)]
pub struct AutoRoutePlaner {
    politik: Politik,
    preise: PreisTabelle,
    merkmale: Merkmale,
    kontingente: BTreeMap<String, String>,
    kontingent_quelle: KontingentQuelle,
    messwerte: BTreeMap<String, Messwert>,
    mess_quelle: MessQuelle,
    klasse: String,
    datenklasse: Vertraulichkeitsklasse,
    zugriff_name: String,
    zugriff_router: String,
    max_tier: Option<u8>,
    budget_equiv_micro_usd: Option<u64>,
    effort_override: Option<String>,
    sperrliste: Vec<Sperre>,
    bisher_ausgewichen: u64,
}

struct KandidatInfo {
    id: String,
    backend: Backend,
    model: Option<String>,
    effort: Option<String>,
    tier: Option<u8>,
    rank: u32,
    gefiltert: Option<String>,
}

impl AutoRoutePlaner {
    /// Laedt Politik, Preistabelle, Ordnermerkmale sowie Messwerte und Kontingentstatus
    /// rein lesend aus dem Ledger (kein Netz, kein Schreiben).
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn Politik, Preistabelle, Ledger, Ordnermerkmale
    /// oder Planer-Optionen nicht gültig geladen werden können.
    pub fn laden(
        cwd: &Path,
        daten_verzeichnis: &Path,
        optionen: AutoRouteOptionen,
    ) -> Result<Self, String> {
        let politik = politik_laden()?;
        let preise = konfig::preise_geladen().map_err(|f| format!("Preistabelle: {f}"))?;
        let ledger =
            ledger_lesen(daten_verzeichnis).map_err(|f| format!("Cannot read ledger: {f}"))?;
        let (mess, mess_quelle) = messwerte(ledger.as_ref(), &preise, &politik)?;
        let (kontingente, kontingent_quelle) = kontingent_aus_ledger(ledger.as_ref())?;
        let mut merkmale =
            ordner_merkmale(Some(cwd)).map_err(|f| format!("Directory features: {f}"))?;
        // Ein Einzellauf entspricht einem Ticket mit kleinem Fokus, sodass die
        // kostenbewusste `implement.routine`-Leiter (ab Tier 1) genutzt wird.
        merkmale.tickets = Some(1);
        merkmale.criteria = Some(1);
        merkmale.write_paths = Some(1);

        Self::aus_komponenten(
            politik,
            preise,
            merkmale,
            kontingente,
            kontingent_quelle,
            mess,
            mess_quelle,
            optionen,
        )
    }

    /// Reiner Konstruktor ohne Dateisystem/Ledger-I/O (ideal fuer deterministische Tests).
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn `max_tier` oder weitere Optionen ungültig sind.
    #[allow(clippy::too_many_arguments)]
    pub fn aus_komponenten(
        politik: Politik,
        preise: PreisTabelle,
        merkmale: Merkmale,
        kontingente: BTreeMap<String, String>,
        kontingent_quelle: KontingentQuelle,
        messwerte: BTreeMap<String, Messwert>,
        mess_quelle: MessQuelle,
        optionen: AutoRouteOptionen,
    ) -> Result<Self, String> {
        let max_tier = match optionen.max_tier.as_deref() {
            Some(text) => Some(max_tier_parsen(&politik, text).map_err(|f| f.cli_text())?),
            None => None,
        };
        let zugriff_router = match optionen.zugriff {
            Stufe::Ausfuehren => "exec".to_owned(),
            Stufe::Kein | Stufe::Lesen | Stufe::Schreiben => "write".to_owned(),
        };
        Ok(Self {
            politik,
            preise,
            merkmale,
            kontingente,
            kontingent_quelle,
            messwerte,
            mess_quelle,
            klasse: optionen.klasse,
            datenklasse: optionen.datenklasse,
            zugriff_name: optionen.zugriff.name().to_owned(),
            zugriff_router,
            max_tier,
            budget_equiv_micro_usd: optionen.budget_equiv_micro_usd,
            effort_override: optionen.effort_override,
            sperrliste: Vec::new(),
            bisher_ausgewichen: 0,
        })
    }

    fn kontext(&self) -> Kontext<'_> {
        Kontext {
            klasse: self.klasse.clone(),
            datenklasse: self.datenklasse,
            zugriff: self.zugriff_router.clone(),
            merkmale: self.merkmale,
            preise: &self.preise,
            effort_stufen: effort::stufen_fuer,
            kontingente: self.kontingente.clone(),
            kontingent_quelle: self.kontingent_quelle,
            messwerte: self.messwerte.clone(),
            mess_quelle: self.mess_quelle,
            pins: [None, None, None],
            effort_override: [None, self.effort_override.clone(), None],
            max_tier: self.max_tier,
            allow_escalation: Vec::new(),
            budget_micro_usd: None,
            budget_equiv_micro_usd: self.budget_equiv_micro_usd,
            ausgaben: Ausgaben::default(),
            sperrliste: self.sperrliste.clone(),
            modellinfo,
        }
    }

    /// Erste deterministische Entscheidung fuer den Einzellauf.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn der Router keine Entscheidung berechnen kann.
    pub fn waehle_initial(&self) -> Result<AutoEntscheidung, String> {
        let kontext = self.kontext();
        let anfrage = Anfrage {
            schritt: RouterSchritt::Implement,
            versuch: 1,
            runde: None,
            anlass: Anlass::Initial,
            umsetzer: None,
            klasse_erzwungen: None,
        };
        let roh = waehle(&self.politik, &kontext, &anfrage)?;
        Ok(self.einzellauf_aufloesen(&roh, RoutingAnlass::Initial, None, None))
    }

    /// Ausweichen (Sidestep) nach `rate_limited` oder `overloaded` auf den naechsten
    /// geeigneten Router-Kandidaten derselben Stufe.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn `ausfall_klasse` kein Sidestep-Auslöser ist oder
    /// die erneute Router-Auswahl fehlschlägt.
    pub fn waehle_sidestep(
        &mut self,
        vorher: &Wahl,
        ausfall_klasse: FehlerKlasse,
        step_run_id: Option<String>,
    ) -> Result<AutoEntscheidung, String> {
        if !matches!(
            ausfall_klasse,
            FehlerKlasse::RateLimited | FehlerKlasse::Overloaded
        ) {
            return Err(format!(
                "Sidestep in `kalnor run` is only supported for rate_limited/overloaded, not {}",
                ausfall_klasse.name()
            ));
        }
        let sperre = Sperre::nach_ausfall(ausfall_klasse, vorher);
        if !self.sperrliste.contains(&sperre) {
            self.sperrliste.push(sperre);
        }
        let kontext = self.kontext();
        let anfrage = Anfrage {
            schritt: RouterSchritt::Implement,
            versuch: self.bisher_ausgewichen.saturating_add(2),
            runde: None,
            anlass: Anlass::Ausweichen {
                vorher: vorher.clone(),
                ausfall: Ausfall {
                    klasse: ausfall_klasse,
                    step_run_id: step_run_id.clone(),
                    bisher: self.bisher_ausgewichen,
                },
            },
            umsetzer: None,
            klasse_erzwungen: None,
        };
        let roh = waehle(&self.politik, &kontext, &anfrage)?;
        let nach_ausfall = step_run_id.map(|id| NachAusfall {
            step_run_id: id,
            class: ausfall_klasse,
        });
        let aufgeloest =
            self.einzellauf_aufloesen(&roh, RoutingAnlass::Sidestep, vorher.tier, nach_ausfall);
        if aufgeloest.wahl.is_some() {
            self.bisher_ausgewichen = self.bisher_ausgewichen.saturating_add(1);
        }
        Ok(aufgeloest)
    }

    /// Bildet das Ergebnis von `kette::router::waehle` auf den Einzellauf ab.
    ///
    /// Im Einzellauf gibt es keinen nachgelagerten Ketten-Reviewer; wenn der 15-Filter-Router
    /// Kandidaten nach erfolgreicher Pruefung aller Einzellauf-Filter (Vertraulichkeit, Zugriff,
    /// Kontingent, Sperrliste, max_tier, Kostenart) ausschliesslich am Ketten-Filter
    /// `no_reviewer` / `no_reviewer_in_budget` blockiert, wertet der Einzellauf diese
    /// Kandidaten gegen das eigene `--budget-equiv-usd` und die Stufenregel aus.
    fn einzellauf_aufloesen(
        &self,
        roh: &Entscheidung,
        anlass: RoutingAnlass,
        sidestep_stufe: Option<u8>,
        after_failure: Option<NachAusfall>,
    ) -> AutoEntscheidung {
        let aufgabenklasse = roh.klasse().to_owned();
        match roh.ergebnis() {
            Ergebnis::Gewaehlt(w) | Ergebnis::Gepinnt(w) => {
                let kandidaten = roh
                    .kandidaten()
                    .iter()
                    .map(|k| AutoKandidat {
                        id: k.id().to_owned(),
                        gefiltert: k.gefiltert().map(str::to_owned),
                    })
                    .collect();
                AutoEntscheidung {
                    aufgabenklasse,
                    wahl: Some(w.clone()),
                    blockiert_grund: None,
                    kandidaten,
                    ereignis: roh.ereignis(),
                }
            }
            Ergebnis::Blockiert(_)
                if roh.kandidaten().iter().any(|k| {
                    matches!(k.gefiltert(), Some("no_reviewer" | "no_reviewer_in_budget"))
                }) =>
            {
                self.loese_ohne_ketten_reviewer(roh, anlass, sidestep_stufe, after_failure)
            }
            Ergebnis::Blockiert(grund) => {
                let kandidaten = roh
                    .kandidaten()
                    .iter()
                    .map(|k| AutoKandidat {
                        id: k.id().to_owned(),
                        gefiltert: k.gefiltert().map(str::to_owned),
                    })
                    .collect();
                AutoEntscheidung {
                    aufgabenklasse,
                    wahl: None,
                    blockiert_grund: Some((*grund).to_owned()),
                    kandidaten,
                    ereignis: None,
                }
            }
        }
    }

    fn kandidaten_aus_json(
        &self,
        json: &serde_json::Value,
        sidestep_stufe: Option<u8>,
    ) -> Vec<KandidatInfo> {
        let mut infos: Vec<KandidatInfo> = Vec::new();
        if let Some(liste) = json["candidates"].as_array() {
            for eintrag in liste {
                let id = eintrag["id"].as_str().unwrap_or_default().to_owned();
                let Ok(backend) = Backend::parsen(eintrag["backend"].as_str()) else {
                    continue;
                };
                let model = eintrag["model"].as_str().map(str::to_owned);
                let effort = eintrag["effort"].as_str().map(str::to_owned);
                let tier = eintrag["tier"].as_u64().and_then(|v| u8::try_from(v).ok());
                let rank = eintrag["rank"]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(u32::MAX);
                let equiv = eintrag["estimate_equiv_micro_usd"].as_u64();
                let roh_filter = eintrag["filtered"].as_str();

                let gefiltert = match roh_filter {
                    None | Some("no_reviewer" | "no_reviewer_in_budget") => {
                        if let Some(ziel_stufe) = sidestep_stufe
                            && tier != Some(ziel_stufe)
                        {
                            Some("wrong_tier".to_owned())
                        } else if let Some(budget) = self.budget_equiv_micro_usd {
                            match equiv {
                                Some(kosten) if kosten <= budget => None,
                                Some(_) => Some("over_budget_equiv".to_owned()),
                                None => Some("unknown_cost_equiv".to_owned()),
                            }
                        } else {
                            None
                        }
                    }
                    Some(anderer) => Some(anderer.to_owned()),
                };

                infos.push(KandidatInfo {
                    id,
                    backend,
                    model,
                    effort,
                    tier,
                    rank,
                    gefiltert,
                });
            }
        }
        infos
    }

    fn loese_ohne_ketten_reviewer(
        &self,
        roh: &Entscheidung,
        anlass: RoutingAnlass,
        sidestep_stufe: Option<u8>,
        after_failure: Option<NachAusfall>,
    ) -> AutoEntscheidung {
        let aufgabenklasse = roh.klasse().to_owned();
        let start_tier = self
            .politik
            .leiter(LeiterRolle::Implement, roh.klasse())
            .map_or(1, |l| l.start_tier);
        let infos = self.kandidaten_aus_json(&roh.json(), sidestep_stufe);

        // Deterministische Auswahl: bei Sidestep exakt dieselbe Stufe, sonst niedrigste
        // verfuegbare Stufe >= start_tier (Fallback auf hoechste darunter liegende Stufe).
        let geeignet: Vec<&KandidatInfo> = infos.iter().filter(|k| k.gefiltert.is_none()).collect();
        let gewaehlt = if let Some(ziel_stufe) = sidestep_stufe {
            geeignet
                .iter()
                .filter(|k| k.tier == Some(ziel_stufe))
                .min_by(|a, b| (a.rank, &a.id).cmp(&(b.rank, &b.id)))
                .copied()
        } else {
            geeignet
                .iter()
                .filter(|k| k.tier.is_some_and(|t| t >= start_tier))
                .min_by(|a, b| (a.tier, a.rank, &a.id).cmp(&(b.tier, b.rank, &b.id)))
                .or_else(|| {
                    geeignet
                        .iter()
                        .max_by(|a, b| a.tier.cmp(&b.tier).then_with(|| b.rank.cmp(&a.rank)))
                })
                .copied()
        };

        let kandidaten: Vec<AutoKandidat> = infos
            .iter()
            .map(|k| AutoKandidat {
                id: k.id.clone(),
                gefiltert: k.gefiltert.clone(),
            })
            .collect();

        if let Some(k) = gewaehlt {
            let wahl = Wahl {
                backend: k.backend,
                model: k.model.clone(),
                effort: k.effort.clone(),
                tier: k.tier,
            };
            let ereignis = RoutingEntscheidung {
                step: Schritt::Implement,
                task_type: format!("implement.{aufgabenklasse}"),
                candidates: infos.iter().map(|c| c.id.clone()).collect(),
                filtered_out: infos
                    .iter()
                    .filter_map(|c| {
                        c.gefiltert.as_ref().map(|grund| GefilterterKandidat {
                            candidate: c.id.clone(),
                            reason: grund.clone(),
                        })
                    })
                    .collect(),
                chosen: Some(wahl.id()),
                scores: BTreeMap::new(),
                basis: Some(Grundlage::UnmeasuredStartOrder),
                policy_version: self.politik.sha256().to_owned(),
                reason: Some(anlass),
                after_failure,
            };
            AutoEntscheidung {
                aufgabenklasse,
                wahl: Some(wahl),
                blockiert_grund: None,
                kandidaten,
                ereignis: Some(ereignis),
            }
        } else {
            let grund = infos
                .iter()
                .find_map(|c| c.gefiltert.clone())
                .unwrap_or_else(|| "no_candidate".to_owned());
            AutoEntscheidung {
                aufgabenklasse,
                wahl: None,
                blockiert_grund: Some(grund),
                kandidaten,
                ereignis: None,
            }
        }
    }

    /// Erzeugt eine kompakte, deterministische Text-Erklaerung fuer `kalnor run --route auto --explain`.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn die initiale Router-Entscheidung fehlschlägt.
    pub fn erklaeren_text(&self) -> Result<(String, bool), String> {
        let initial = self.waehle_initial()?;
        let mut out = String::new();
        out.push_str("route: auto\n");
        out.push_str(&format!("class: {}\n", self.klasse));
        out.push_str(&format!("access: {}\n", self.zugriff_name));
        out.push_str(&format!(
            "task_class: implement.{}\n",
            initial.aufgabenklasse
        ));
        if let Some(t) = self.max_tier {
            out.push_str(&format!("max_tier: {t}\n"));
        }
        if let Some(b) = self.budget_equiv_micro_usd {
            out.push_str(&format!("budget_equiv_micro_usd: {b}\n"));
        }
        out.push_str(&format!("policy_sha256: {}\n", self.politik.sha256()));

        if let Some(w) = &initial.wahl {
            out.push_str(&format!("chosen: {}\n", w.id()));
            out.push_str(&format!("backend: {}\n", w.backend.name()));
            out.push_str(&format!(
                "model: {}\n",
                w.model.as_deref().unwrap_or("(Standard)")
            ));
            out.push_str(&format!(
                "effort: {}\n",
                w.effort.as_deref().unwrap_or("(Standard)")
            ));
            if let Some(tier) = w.tier {
                out.push_str(&format!("tier: {tier}\n"));
            }
        } else {
            let grund = initial.blockiert_grund.as_deref().unwrap_or("no_candidate");
            out.push_str(&format!("blocked: {grund} ({})\n", grund_text(grund)));
        }

        out.push_str("candidates:\n");
        for k in &initial.kandidaten {
            match k.gefiltert.as_deref() {
                None => out.push_str(&format!("  - {} [ok]\n", k.id)),
                Some(grund) => out.push_str(&format!(
                    "  - {} [filtered: {} - {}]\n",
                    k.id,
                    grund,
                    grund_text(grund)
                )),
            }
        }

        if let Some(wahl) = &initial.wahl {
            out.push_str("sidestep_preview:\n");
            for klasse in [FehlerKlasse::Overloaded, FehlerKlasse::RateLimited] {
                let mut kopie = self.clone();
                match kopie.waehle_sidestep(wahl, klasse, None) {
                    Ok(ent) => match &ent.wahl {
                        Some(w) => {
                            out.push_str(&format!("  - {} -> {}\n", klasse.name(), w.id()));
                        }
                        None => {
                            let grund = ent.blockiert_grund.as_deref().unwrap_or("no_candidate");
                            out.push_str(&format!(
                                "  - {} -> blocked ({grund}: {})\n",
                                klasse.name(),
                                grund_text(grund)
                            ));
                        }
                    },
                    Err(fehler) => {
                        out.push_str(&format!("  - {} -> error ({fehler})\n", klasse.name()));
                    }
                }
            }
            Ok((out, true))
        } else {
            Ok((out, false))
        }
    }
}

/// Prueft, ob eine Fehlerursache im Einzellauf einen Router-Sidestep ausloest.
#[must_use]
pub fn ist_sidestep_klasse(klasse: FehlerKlasse) -> bool {
    matches!(klasse, FehlerKlasse::RateLimited | FehlerKlasse::Overloaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_planer(
        klasse: &str,
        zugriff: Stufe,
        max_tier: Option<&str>,
        budget_equiv_micro_usd: Option<u64>,
        kontingente: &[(&str, &str)],
    ) -> AutoRoutePlaner {
        let politik = Politik::standard().unwrap();
        let preise = konfig::preise_geladen().unwrap();
        let mut k_map: BTreeMap<String, String> = Backend::alle()
            .iter()
            .map(|b| (b.name().to_owned(), "unknown".to_owned()))
            .collect();
        for (name, status) in kontingente {
            k_map.insert((*name).to_owned(), (*status).to_owned());
        }
        let merkmale = Merkmale {
            repo_files: Some(12),
            repo_bytes: Some(20_000),
            tickets: Some(1),
            criteria: Some(1),
            write_paths: Some(1),
        };
        AutoRoutePlaner::aus_komponenten(
            politik,
            preise,
            merkmale,
            k_map,
            KontingentQuelle::Ledger,
            BTreeMap::new(),
            MessQuelle::KeinLedger,
            AutoRouteOptionen {
                klasse: klasse.to_owned(),
                datenklasse: konfig::klasse_parsen(klasse).unwrap(),
                zugriff,
                max_tier: max_tier.map(str::to_owned),
                budget_equiv_micro_usd,
                effort_override: None,
            },
        )
        .unwrap()
    }

    #[test]
    fn feste_wahl_ist_ungemessen_mit_claude() {
        let entscheidung = routing_entscheidung("start-0.2.0".to_owned(), Backend::Claude);
        // Kandidaten sind die waehlbaren Backends der Registry: Reihenfolge claude, codex,
        // Anbieter, local (keine festen Namen).
        let alle: Vec<&str> = Backend::alle().iter().map(|b| b.name()).collect();
        assert_eq!(entscheidung.candidates, alle);
        assert_eq!(&entscheidung.candidates[..2], ["claude", "codex"]);
        assert_eq!(
            entscheidung.candidates.last().map(String::as_str),
            Some("local")
        );
        assert_eq!(entscheidung.chosen.as_deref(), Some("claude"));
        assert_eq!(entscheidung.basis, Some(Grundlage::UnmeasuredStartOrder));
        assert!(entscheidung.scores.is_empty());
    }

    #[test]
    fn gewaehltes_backend_steht_in_chosen_beide_in_candidates() {
        let entscheidung = routing_entscheidung("start-0.2.0".to_owned(), Backend::Codex);
        // Kandidaten sind die waehlbaren Backends der Registry: Reihenfolge claude, codex,
        // Anbieter, local (keine festen Namen).
        let alle: Vec<&str> = Backend::alle().iter().map(|b| b.name()).collect();
        assert_eq!(entscheidung.candidates, alle);
        assert_eq!(&entscheidung.candidates[..2], ["claude", "codex"]);
        assert_eq!(
            entscheidung.candidates.last().map(String::as_str),
            Some("local")
        );
        assert_eq!(entscheidung.chosen.as_deref(), Some("codex"));
    }

    #[test]
    fn policy_version_faellt_auf_unbekannt_zurueck() {
        assert_eq!(routing_policy_version("{}"), "unbekannt");
        assert_eq!(
            routing_policy_version(r#"{"policy_version":"start-0.2.0"}"#),
            "start-0.2.0"
        );
    }

    #[test]
    fn usd_mikro_parsen_ist_exakt_ohne_gleitkomma() {
        assert_eq!(usd_mikro_parsen("1").unwrap(), 1_000_000);
        assert_eq!(usd_mikro_parsen("0.5").unwrap(), 500_000);
        assert_eq!(usd_mikro_parsen("2.123456").unwrap(), 2_123_456);
        assert_eq!(usd_mikro_parsen(".25").unwrap(), 250_000);
        assert!(usd_mikro_parsen("0").is_err());
        assert!(usd_mikro_parsen("-1").is_err());
        assert!(usd_mikro_parsen("1.1234567").is_err());
        assert!(usd_mikro_parsen("abc").is_err());
    }

    #[test]
    fn auto_router_waehlt_deterministisch_beachtet_vertraulichkeit_kontingent_und_max_tier() {
        // Subscription + read + light -> waehlt guenstigsten Tier-1-Abo-Kandidaten (codex:gpt-6-luna),
        // filtert deepseek wegen Vertraulichkeit (`class_not_allowed`).
        let p1 = test_planer("subscription", Stufe::Lesen, Some("light"), None, &[]);
        let e1 = p1.waehle_initial().unwrap();
        let e2 = p1.waehle_initial().unwrap();
        assert_eq!(e1, e2, "Router-Entscheidung muss deterministisch sein");
        let wahl1 = e1.wahl.as_ref().expect("Wahl erwartet");
        assert_eq!(wahl1.backend, Backend::Codex);
        assert_eq!(wahl1.model.as_deref(), Some("gpt-6-luna"));
        assert_eq!(wahl1.tier, Some(1));
        assert!(e1.kandidaten.iter().any(|k| k.id.starts_with("deepseek:")
            && k.gefiltert.as_deref() == Some("class_not_allowed")));

        // Wenn codex erschoepft ist, weicht der Router direkt auf claude:claude-haiku-5-5 aus.
        let p_quota = test_planer(
            "subscription",
            Stufe::Schreiben,
            Some("light"),
            None,
            &[("codex", "exhausted")],
        );
        let eq = p_quota.waehle_initial().unwrap();
        let wahl_q = eq.wahl.as_ref().expect("Ersatzwahl erwartet");
        assert_eq!(wahl_q.backend, Backend::Claude);
        assert_eq!(wahl_q.model.as_deref(), Some("claude-haiku-5-5"));

        // Zu knappes --budget-equiv-usd blockiert alle Kandidaten.
        let p_budget = test_planer("subscription", Stufe::Lesen, None, Some(1), &[]);
        let eb = p_budget.waehle_initial().unwrap();
        assert!(eb.wahl.is_none());
        assert!(eb.blockiert_grund.is_some());
    }

    #[test]
    fn auto_router_sidestep_wechselt_bei_rate_limited_und_overloaded_und_schreibt_ledger_event() {
        let mut planer = test_planer("subscription", Stufe::Schreiben, Some("light"), None, &[]);
        let init = planer.waehle_initial().unwrap();
        let erste_wahl = init.wahl.clone().expect("Initialwahl erwartet");
        assert_eq!(erste_wahl.backend, Backend::Codex);
        let init_ev = init.ereignis.expect("Ledger-Event muss entstehen");
        assert_eq!(init_ev.chosen.as_deref(), Some("codex:gpt-6-luna"));
        assert_eq!(init_ev.reason, Some(RoutingAnlass::Initial));

        // Bei Overloaded weicht der Router sauber auf claude:claude-haiku-5-5 aus.
        let side = planer
            .waehle_sidestep(
                &erste_wahl,
                FehlerKlasse::Overloaded,
                Some("run_00000000000000000000000000000001".to_owned()),
            )
            .unwrap();
        let zweite_wahl = side.wahl.clone().expect("Sidestep-Wahl erwartet");
        assert_eq!(zweite_wahl.backend, Backend::Claude);
        assert_eq!(zweite_wahl.model.as_deref(), Some("claude-haiku-5-5"));
        let side_ev = side.ereignis.expect("Sidestep-Ledger-Event");
        assert_eq!(side_ev.reason, Some(RoutingAnlass::Sidestep));
        let af = side_ev.after_failure.expect("after_failure gesetzt");
        assert_eq!(af.class, FehlerKlasse::Overloaded);

        // RateLimited mit zweitem Sidestep: auf subscription gibt es keinen dritten Tier-1-Kandidaten
        // -> sauber blockiert statt still auf teureres/externes Modell zu wechseln.
        let side2 = planer
            .waehle_sidestep(
                &zweite_wahl,
                FehlerKlasse::RateLimited,
                Some("run_00000000000000000000000000000002".to_owned()),
            )
            .unwrap();
        assert!(side2.wahl.is_none());
        assert!(side2.blockiert_grund.is_some());
    }

    #[test]
    fn auto_router_explain_liefert_vollstaendige_nachvollziehbare_erklaerung() {
        let planer = test_planer("subscription", Stufe::Lesen, Some("light"), None, &[]);
        let (text, ok) = planer.erklaeren_text().unwrap();
        assert!(ok);
        assert!(text.contains("route: auto"), "{text}");
        assert!(text.contains("chosen: codex:gpt-6-luna"), "{text}");
        assert!(text.contains("candidates:"), "{text}");
        assert!(text.contains("sidestep_preview:"), "{text}");
        assert!(
            text.contains("overloaded -> claude:claude-haiku-5-5"),
            "{text}"
        );
        assert!(
            text.contains("rate_limited -> claude:claude-haiku-5-5"),
            "{text}"
        );
    }
}
