//! Anfrage-, Kontext-, Kandidaten- und Entscheidungstypen des Routers.

use std::collections::BTreeMap;

use kalnor_ledger::preise::PreisTabelle;
use kalnor_protocol::ereignis::{
    FehlerKlasse, GefilterterKandidat, Grundlage, NachAusfall, RoutingAnlass, RoutingEntscheidung,
    Schritt,
};
use kalnor_sandbox::Vertraulichkeitsklasse;
use serde_json::{Value, json};

use crate::backend::Backend;
use crate::kette::rollen::Rolle;

use super::*;

// ---------------------------------------------------------------------------
// Entscheidungsverfahren (`waehle`, `erklaeren`, `plan_merkmale`)

/// Schritt einer Kette. `Repair` nutzt die Leiter von `Implement`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouterSchritt {
    /// Planer.
    Plan,
    /// Umsetzer.
    Implement,
    /// Reparatur (Leiter und Schaetzprofil von `Implement`).
    Repair,
    /// Reviewer.
    Review,
}

impl RouterSchritt {
    /// Leiterrolle des Schritts (`Repair` gehoert zu `Implement`).
    #[must_use]
    pub fn rolle(self) -> LeiterRolle {
        match self {
            RouterSchritt::Plan => LeiterRolle::Plan,
            RouterSchritt::Implement | RouterSchritt::Repair => LeiterRolle::Implement,
            RouterSchritt::Review => LeiterRolle::Review,
        }
    }

    /// Name im JSON (`plan`, `implement`, `repair`, `review`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            RouterSchritt::Plan => "plan",
            RouterSchritt::Implement => "implement",
            RouterSchritt::Repair => "repair",
            RouterSchritt::Review => "review",
        }
    }

    pub(super) fn baut(self) -> bool {
        matches!(self, RouterSchritt::Implement | RouterSchritt::Repair)
    }

    /// Hoechste Versuchsnummer des Schritts.
    pub(super) fn max_versuch(self) -> u64 {
        match self {
            RouterSchritt::Plan | RouterSchritt::Review => 2,
            RouterSchritt::Implement | RouterSchritt::Repair => 1,
        }
    }
}

/// Zaehlbare Merkmale; `None` heisst unbekannt (nie 0).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Merkmale {
    /// Eintraege im Basis-Baum.
    pub repo_files: Option<u64>,
    /// Summe der Dateigroessen.
    pub repo_bytes: Option<u64>,
    /// Zahl der Tickets des Plans.
    pub tickets: Option<u64>,
    /// Zahl aller Kriterien des Plans.
    pub criteria: Option<u64>,
    /// Zahl der erlaubten Schreibpfade des Plans.
    pub write_paths: Option<u64>,
}

/// Messwert eines Eintrags in einer Rolle (Kosten in Mikro-USD, Gegenwert).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Messwert {
    /// Zahl der Schritte mit bekannten Kosten.
    pub n: u64,
    /// Zahl der Schritte mit unbekannten Kosten (zaehlen nicht zu `n`).
    pub unknown: u64,
    /// Median der bekannten Kosten.
    pub median: Option<u64>,
    /// p80 der bekannten Kosten.
    pub p80: Option<u64>,
}

/// Bisherige Ausgaben der Kette.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ausgaben {
    /// Echtes Geld (Mikro-USD).
    pub usd: u64,
    /// Die bisherigen Kosten in echtem Geld sind nicht vollstaendig bekannt.
    pub usd_unbekannt: bool,
    /// API-Gegenwert (Mikro-USD).
    pub equiv: u64,
    /// Der bisherige Gegenwert ist nicht vollstaendig bekannt.
    pub equiv_unbekannt: bool,
}

/// Herkunft der Kontingentstatus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KontingentQuelle {
    /// Nicht abgefragt: alle Status `unknown`.
    NichtAbgefragt,
    /// Stand eines Snapshots.
    Snapshot {
        /// Zeitpunkt der Beobachtung (Sekunden), nur Anzeige.
        observed_at: u64,
    },
    /// Gelesen aus den juengsten `quota_observed`-Ereignissen im Ledger (Vorschau
    /// `chain.route`, O9): ohne Netz, ohne Schreiben. Ein Backend ohne Beobachtung
    /// bleibt `unknown`.
    Ledger,
}

/// Herkunft der Messwerte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessQuelle {
    /// Aus der Kettenauswertung ueber so viele Ketten.
    Kettenbericht {
        /// Zahl der ausgewerteten Ketten.
        ketten: usize,
    },
    /// Kein Ledger vorhanden.
    KeinLedger,
}

/// Alles, was die Entscheidung ausser Politik und Anfrage braucht. Die Felder sind
/// Zahlen, Status und feste Namen; Texte aus Modell oder Projekt gibt es nicht
/// (Spec, Abschnitt "Vertrauen").
#[derive(Debug, Clone)]
pub struct Kontext<'a> {
    /// `subscription`, `external` oder `local`.
    pub klasse: String,
    /// Datenklasse zu `klasse` (`konfig::klasse_parsen`).
    pub datenklasse: Vertraulichkeitsklasse,
    /// `write` oder `exec`.
    pub zugriff: String,
    /// Zaehlbare Merkmale.
    pub merkmale: Merkmale,
    /// Preistabelle.
    pub preise: &'a PreisTabelle,
    /// Effort-Stufen je Backend (`effort::stufen_fuer`).
    pub effort_stufen: fn(Backend) -> &'static [&'static str],
    /// Kontingentstatus je Backend-Name; fehlt ein Name, gilt `unknown`.
    pub kontingente: BTreeMap<String, String>,
    /// Herkunft der Kontingentstatus.
    pub kontingent_quelle: KontingentQuelle,
    /// Messwerte unter `<rolle>/<id>`.
    pub messwerte: BTreeMap<String, Messwert>,
    /// Herkunft der Messwerte.
    pub mess_quelle: MessQuelle,
    /// Feste Rollen (`--plan`, `--implement`, `--review`).
    pub pins: [Option<Rolle>; 3],
    /// Effort-Override je Rolle (plan, implement, review).
    pub effort_override: [Option<String>; 3],
    /// Hoechste zulaessige Stufe.
    pub max_tier: Option<u8>,
    /// Freigegebene Eintraege, exakt `(backend, model)`; der Effort zaehlt nicht.
    pub allow_escalation: Vec<(Backend, String)>,
    /// Budget in echtem Geld (Mikro-USD).
    pub budget_micro_usd: Option<u64>,
    /// Budget auf den API-Gegenwert (Mikro-USD).
    pub budget_equiv_micro_usd: Option<u64>,
    /// Bisherige Ausgaben.
    pub ausgaben: Ausgaben,
    /// Gesperrte Backends oder Backend/Modell-Paare der Kette (Filter 11b). Der
    /// Supervisor fuehrt die Liste samt Ablaufzeiten und uebergibt nur die gerade
    /// gueltigen Sperren; der Router liest keine Uhr.
    pub sperrliste: Vec<Sperre>,
    /// Familie und Kontextlaenge eines Modells (`modellinfo`).
    pub modellinfo: fn(Backend, Option<&str>) -> Modellinfo,
}

/// Eine Sperre der Sperrliste: ein Backend (alle Modelle) oder ein Paar aus Backend und
/// Modell, mit der Klasse des Ausfalls, der sie ausgeloest hat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sperre {
    /// Gesperrtes Backend.
    pub backend: Backend,
    /// `None`: alle Modelle des Backends; sonst nur dieses Modell.
    pub model: Option<String>,
    /// Klasse des Ausfalls.
    pub klasse: FehlerKlasse,
}

impl Sperre {
    /// Sperre nach einem Ausfall der Wahl `gescheitert`: `context_length` trifft nur das
    /// Paar (ein anderes Modell desselben Anbieters kann mehr Kontext haben), alle
    /// anderen Klassen das ganze Backend (Annahme A6, Entwurf 4.5).
    #[must_use]
    pub fn nach_ausfall(klasse: FehlerKlasse, gescheitert: &Wahl) -> Sperre {
        Sperre {
            backend: gescheitert.backend,
            model: if klasse == FehlerKlasse::ContextLength {
                gescheitert.model.clone()
            } else {
                None
            },
            klasse,
        }
    }

    pub(super) fn trifft(&self, backend: Backend, model: Option<&str>) -> bool {
        self.backend == backend && self.model.as_deref().is_none_or(|m| Some(m) == model)
    }
}

/// Modellfamilie und Kontextlaenge; `None` heisst unbekannt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modellinfo {
    /// Familie fuer die Unabhaengigkeit von Umsetzer und Reviewer (F11).
    pub familie: Option<&'static str>,
    /// Kontextfenster in Tokens.
    pub kontext_tokens: Option<u64>,
}

/// Familie und Kontextlaenge aus der Registry. `claude` ist `anthropic`, `codex` ist
/// `openai` (feste Backends ohne Kontextangabe), `local` ist unbekannt; Registry-Anbieter
/// liefern beides je Modell, ein nicht gelistetes Modell ist unbekannt.
#[must_use]
pub fn modellinfo(backend: Backend, model: Option<&str>) -> Modellinfo {
    match backend {
        Backend::Claude => Modellinfo {
            familie: Some("anthropic"),
            kontext_tokens: None,
        },
        Backend::Codex => Modellinfo {
            familie: Some("openai"),
            kontext_tokens: None,
        },
        Backend::Agy => Modellinfo {
            familie: Some("google"),
            kontext_tokens: None,
        },
        Backend::Lokal => Modellinfo::default(),
        Backend::Anbieter(_) => backend
            .eintrag()
            .and_then(|a| {
                let m = model?;
                a.models.iter().find(|x| x.id == m)
            })
            .map_or_else(Modellinfo::default, |m| Modellinfo {
                familie: Some(m.family.as_str()),
                kontext_tokens: m.context_tokens,
            }),
    }
}

/// Eine gewaehlte oder gepinnte Rolle samt Stufe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wahl {
    /// Backend.
    pub backend: Backend,
    /// Modell; `None` heisst Standardmodell des Backends (nur bei Pins).
    pub model: Option<String>,
    /// Wirksamer Effort.
    pub effort: Option<String>,
    /// Stufe; `None`, wenn das Modell in keiner Leiter steht.
    pub tier: Option<u8>,
}

impl Wahl {
    /// `backend[:model][@effort]`.
    #[must_use]
    pub fn id(&self) -> String {
        id_bilden(self.backend, self.model.as_deref(), self.effort.as_deref())
    }

    /// Genau das, was `schritt::vorbereiten` bindet.
    #[must_use]
    pub fn rolle(&self) -> Rolle {
        Rolle {
            backend: self.backend,
            modell: self.model.clone(),
            effort: self.effort.clone(),
        }
    }

    pub(super) fn json(&self) -> Value {
        json!({
            "id": self.id(),
            "backend": self.backend.name(),
            "model": self.model,
            "effort": self.effort,
            "tier": self.tier,
        })
    }
}

pub(super) fn id_bilden(backend: Backend, model: Option<&str>, effort: Option<&str>) -> String {
    let mut id = backend.name().to_owned();
    if let Some(m) = model {
        id.push(':');
        id.push_str(m);
    }
    if let Some(e) = effort {
        id.push('@');
        id.push_str(e);
    }
    id
}

/// Anlass einer Wahl (Spec, "Anfrage und Anlass").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Anlass {
    /// Erste Wahl.
    Initial,
    /// Planer, Versuch 2 nach `invalid_output`.
    PlanRetry {
        /// Wahl von Versuch 1.
        vorher: Wahl,
    },
    /// Reparatur nach dem Review-Urteil `repair`.
    Eskalation {
        /// Umsetzer der Runde.
        vorher: Wahl,
    },
    /// Derselbe Eintrag noch einmal; nach einem Ausfall (Warten, dann `repeat`) mit dem
    /// Ausfall, der im Ereignis als `after_failure` steht.
    Wiederholung {
        /// Der bisherige Eintrag.
        vorher: Wahl,
        /// Der Ausfall, auf den die Wiederholung folgt (nur nach Warten).
        ausfall: Option<Ausfall>,
    },
    /// Ausweichen nach einem Ausfall (contract 0.21.0): ein anderer Eintrag derselben
    /// Stufe, nie hoeher, nie tiefer.
    Ausweichen {
        /// Die gescheiterte Wahl.
        vorher: Wahl,
        /// Der Ausfall.
        ausfall: Ausfall,
    },
}

/// Der Ausfall, auf den ein Ausweichen folgt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ausfall {
    /// Klasse (`run_finished.failure.class`).
    pub klasse: FehlerKlasse,
    /// Gescheiterter Schrittlauf; Pflicht fuer das Ereignis, `None` nur in der
    /// Erklaerung.
    pub step_run_id: Option<String>,
    /// Bisherige Ausweichversuche der Kette (ohne diesen); Grenze ist
    /// `failover.max_sidesteps`.
    pub bisher: u64,
}

impl Anlass {
    pub(super) fn name(&self) -> &'static str {
        match self {
            Anlass::Initial => "initial",
            Anlass::PlanRetry { .. } => "plan_retry",
            Anlass::Eskalation { .. } => "escalation",
            Anlass::Wiederholung { .. } => "repeat",
            Anlass::Ausweichen { .. } => "sidestep",
        }
    }

    pub(super) fn ereignis(&self) -> RoutingAnlass {
        match self {
            Anlass::Initial => RoutingAnlass::Initial,
            Anlass::PlanRetry { .. } => RoutingAnlass::PlanRetry,
            Anlass::Eskalation { .. } => RoutingAnlass::Escalation,
            Anlass::Wiederholung { .. } => RoutingAnlass::Repeat,
            Anlass::Ausweichen { .. } => RoutingAnlass::Sidestep,
        }
    }

    pub(super) fn ausfall(&self) -> Option<&Ausfall> {
        match self {
            Anlass::Ausweichen { ausfall, .. } => Some(ausfall),
            Anlass::Wiederholung { ausfall, .. } => ausfall.as_ref(),
            _ => None,
        }
    }

    pub(super) fn vorher(&self) -> Option<&Wahl> {
        match self {
            Anlass::Initial => None,
            Anlass::PlanRetry { vorher }
            | Anlass::Eskalation { vorher }
            | Anlass::Wiederholung { vorher, .. }
            | Anlass::Ausweichen { vorher, .. } => Some(vorher),
        }
    }

    pub(super) fn art(&self) -> Art {
        match self {
            Anlass::Initial => Art::Initial,
            Anlass::PlanRetry { .. } => Art::PlanRetry,
            Anlass::Eskalation { .. } => Art::Eskalation,
            Anlass::Wiederholung { .. } => Art::Wiederholung,
            Anlass::Ausweichen { .. } => Art::Ausweichen,
        }
    }
}

/// Anfrage an den Router.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anfrage {
    /// Schritt.
    pub schritt: RouterSchritt,
    /// Versuch: plan und review 1 oder 2, implement und repair 1.
    pub versuch: u64,
    /// Review-Runde (1 oder 2); nur bei `review`.
    pub runde: Option<u64>,
    /// Anlass.
    pub anlass: Anlass,
    /// Tatsaechlicher Umsetzer der Runde; Pflicht bei `review`, sonst nicht erlaubt.
    pub umsetzer: Option<Wahl>,
    /// Vorgegebene Aufgabenklasse (`erklaeren`, Startpruefung in P4).
    pub klasse_erzwungen: Option<String>,
}

/// Ergebnis einer Entscheidung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ergebnis {
    /// Vom Router aus der Leiter gewaehlt.
    Gewaehlt(Wahl),
    /// Fest vorgegebene Rolle, die alle Pin-Filter besteht.
    Gepinnt(Wahl),
    /// Nichts waehlbar; maschinenlesbarer Grund.
    Blockiert(&'static str),
}

/// Ein Kandidat der Entscheidung: Leitereintrag oder Pin, mit Messwert,
/// Schaetzungen und dem Grund, an dem er gefiltert wurde.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kandidat {
    pub(super) id: String,
    pub(super) backend: Backend,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) tier: Option<u8>,
    pub(super) rank: Option<u32>,
    pub(super) auto: Option<bool>,
    pub(super) messwert: Option<Messwert>,
    pub(super) gemessen: bool,
    /// Statische Schaetzung des Gegenwerts (Filter 10).
    pub(super) statisch: Option<u64>,
    /// Budgetschaetzung des Gegenwerts.
    pub(super) equiv: Option<u64>,
    /// Budgetschaetzung in echtem Geld.
    pub(super) usd: Option<u64>,
    pub(super) schaetzbasis: &'static str,
    pub(super) gefiltert: Option<&'static str>,
}

impl Kandidat {
    /// `backend[:model][@effort]` mit wirksamem Effort.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Grund, an dem der Kandidat gefiltert wurde; `None`, wenn er geeignet ist.
    #[must_use]
    pub fn gefiltert(&self) -> Option<&'static str> {
        self.gefiltert
    }

    pub(super) fn wahl(&self) -> Wahl {
        Wahl {
            backend: self.backend,
            model: self.model.clone(),
            effort: self.effort.clone(),
            tier: self.tier,
        }
    }

    pub(super) fn json(&self) -> Value {
        let gemessen = self.messwert.as_ref().map(|m| {
            json!({
                "n": m.n,
                "unknown": m.unknown,
                "median_micro_usd": m.median,
                "p80_micro_usd": m.p80,
            })
        });
        json!({
            "id": self.id,
            "backend": self.backend.name(),
            "model": self.model,
            "effort": self.effort,
            "tier": self.tier,
            "rank": self.rank,
            "auto": self.auto,
            "measured": gemessen,
            "estimate_equiv_micro_usd": self.equiv,
            "estimate_micro_usd": self.usd,
            "estimate_basis": self.schaetzbasis,
            "filtered": self.gefiltert,
        })
    }
}

/// Ergebnis von [`waehle`], samt Begruendung. `json` ist das Format der Spec
/// (Abschnitt "JSON der Erklaerung") und die Grundlage fuer das Ereignisprotokoll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entscheidung {
    pub(super) schritt: RouterSchritt,
    pub(super) versuch: u64,
    pub(super) runde: Option<u64>,
    pub(super) anlass: &'static str,
    pub(super) anlass_ereignis: RoutingAnlass,
    pub(super) ausfall: Option<Ausfall>,
    pub(super) vorher: Option<Wahl>,
    pub(super) klasse: &'static str,
    pub(super) klasse_quelle: &'static str,
    pub(super) klasse_merkmal: Option<&'static str>,
    pub(super) umsetzer: Option<Wahl>,
    pub(super) ergebnis: Ergebnis,
    pub(super) rueckfall: Option<&'static str>,
    pub(super) rueckfall_ursache: Option<&'static str>,
    pub(super) grundlage: Option<Grundlage>,
    pub(super) kandidaten: Vec<Kandidat>,
    pub(super) policy_sha256: String,
}

impl Entscheidung {
    /// Ergebnis der Entscheidung.
    #[must_use]
    pub fn ergebnis(&self) -> &Ergebnis {
        &self.ergebnis
    }

    /// Die Kandidaten in der Reihenfolge `(tier, rank, id)`.
    #[must_use]
    pub fn kandidaten(&self) -> &[Kandidat] {
        &self.kandidaten
    }

    /// Aufgabenklasse der Entscheidung (`small`, `large`, `routine`, `hard`).
    #[must_use]
    pub fn klasse(&self) -> &'static str {
        self.klasse
    }

    /// Das Ereignis `routing_decision` fuer den Ketten-Strom (Router-Spec, "Ausblick
    /// P4"): Kandidaten als IDs, gefilterte mit ihrem Code, `chosen` die Wahl,
    /// `basis` die Grundlage (`null` bei einer gepinnten Rolle), `policy_version` der
    /// Hash der Politik, `task_type` `<rolle>.<klasse>`. `scores` bleibt leer, weil der
    /// Router Kosten in Mikro-USD vergleicht, keine Promille. Eine blockierte
    /// Entscheidung ergibt `None`: sie wird nicht als Ereignis geschrieben, sondern
    /// fuehrt zu einem Startfehler oder steht in `chain_ready.note`.
    #[must_use]
    pub fn ereignis(&self) -> Option<RoutingEntscheidung> {
        let wahl = match &self.ergebnis {
            Ergebnis::Gewaehlt(w) | Ergebnis::Gepinnt(w) => w,
            Ergebnis::Blockiert(_) => return None,
        };
        Some(RoutingEntscheidung {
            step: match self.schritt {
                RouterSchritt::Plan => Schritt::Plan,
                RouterSchritt::Implement => Schritt::Implement,
                RouterSchritt::Repair => Schritt::Repair,
                RouterSchritt::Review => Schritt::Review,
            },
            task_type: format!("{}.{}", self.schritt.rolle().name(), self.klasse),
            candidates: self.kandidaten.iter().map(|c| c.id.clone()).collect(),
            filtered_out: self
                .kandidaten
                .iter()
                .filter_map(|c| {
                    c.gefiltert.map(|grund| GefilterterKandidat {
                        candidate: c.id.clone(),
                        reason: grund.to_owned(),
                    })
                })
                .collect(),
            chosen: Some(wahl.id()),
            scores: BTreeMap::new(),
            basis: self.grundlage,
            policy_version: self.policy_sha256.clone(),
            reason: Some(self.anlass_ereignis),
            after_failure: match &self.ausfall {
                Some(f) => Some(NachAusfall {
                    step_run_id: f.step_run_id.clone()?,
                    class: f.klasse,
                }),
                None => None,
            },
        })
    }

    /// Die Entscheidung als JSON (Felder und Werte siehe Spec).
    #[must_use]
    pub fn json(&self) -> Value {
        let (ausgang, gewaehlt, grund) = match &self.ergebnis {
            Ergebnis::Gewaehlt(w) => ("chosen", Some(w), None),
            Ergebnis::Gepinnt(w) => ("pinned", Some(w), None),
            Ergebnis::Blockiert(g) => ("blocked", None, Some(*g)),
        };
        let grundlage = self.grundlage.map(|g| match g {
            Grundlage::Measured => "measured",
            Grundlage::UnmeasuredStartOrder => "unmeasured_start_order",
        });
        let mut j = json!({
            "step": self.schritt.name(),
            "attempt": self.versuch,
            "round": self.runde,
            "reason": self.anlass,
            "previous": self.vorher.as_ref().map(Wahl::json),
            "task_class": self.klasse,
            "task_class_source": self.klasse_quelle,
            "task_class_feature": self.klasse_merkmal,
            "builder": self.umsetzer.as_ref().map(Wahl::json),
            "outcome": ausgang,
            "chosen": gewaehlt.map(Wahl::json),
            "blocked_reason": grund,
            "fallback": self.rueckfall,
            "fallback_cause": self.rueckfall_ursache,
            "basis": grundlage,
            "candidates": self.kandidaten.iter().map(Kandidat::json).collect::<Vec<_>>(),
            "policy_sha256": self.policy_sha256,
        });
        if let (Some(f), Some(o)) = (&self.ausfall, j.as_object_mut()) {
            o.insert(
                "after_failure".to_owned(),
                json!({ "step_run_id": f.step_run_id, "class": f.klasse.name(), "sidesteps_so_far": f.bisher }),
            );
        }
        j
    }
}
