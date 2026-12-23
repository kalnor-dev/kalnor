//! Router-Kern der Auftragsketten (`docs/router-spec.md`): Politik, Laden,
//! Pruefungen und das Entscheidungsverfahren. Rein: keine Datei, kein Netz, keine
//! Uhr, kein Prozess. Das Lesen des Overrides liegt in `router_kontext::politik_laden`.
//!
//! Die Politik (`config/router.v1.json`, Schema `schemas/router.schema.json`)
//! ordnet je Rolle und Aufgabenklasse eine Leiter von Eintraegen (Backend, Modell,
//! Effort) nach Stufe und Rang. [`waehle`] entscheidet je Kettenschritt nach den
//! Filtern und der Auswahl der Spec, [`erklaeren`] zeigt die Entscheidungen der
//! Startszenarien, [`plan_merkmale`] zaehlt die Merkmale eines Plans. Die Regeln der
//! Reviewer-Unabhaengigkeit, von `never_auto`, des Verbots eines stillen Wechsels auf
//! Teureres und des Budget-Gates stehen im Code und lassen sich ueber keine
//! Kombination aus Politik, Pins, Effort-Override und Anfrage umgehen.

mod parser;
#[cfg(test)]
mod tests;
mod typen;
mod wahl;
#[cfg(test)]
mod wahl_tests;

use kalnor_protocol::ereignis::FehlerKlasse;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::backend::Backend;
use crate::konfig;

#[cfg(test)]
use crate::effort;
#[cfg(test)]
use crate::kette::plan::Plan;
#[cfg(test)]
use crate::kette::rollen::Rolle;
#[cfg(test)]
use kalnor_protocol::ereignis::{Grundlage, NachAusfall, RoutingAnlass, RoutingEntscheidung};
#[cfg(test)]
use kalnor_sandbox::Vertraulichkeitsklasse;
#[cfg(test)]
use std::collections::BTreeMap;

use self::parser::*;
use self::typen::*;
pub use self::typen::{
    Anfrage, Anlass, Ausfall, Ausgaben, Entscheidung, Ergebnis, Kandidat, Kontext,
    KontingentQuelle, Merkmale, MessQuelle, Messwert, Modellinfo, RouterSchritt, Sperre, Wahl,
    modellinfo,
};
pub(crate) use self::wahl::profil_schaetzung;
use self::wahl::*;
pub use self::wahl::{erklaeren, kostenart, plan_merkmale, waehle};

const SCHEMA: &str = include_str!("../../../../../schemas/router.schema.json");

/// Rolle einer Leiter. Der Schritt `repair` nutzt die Leiter von `Implement`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeiterRolle {
    /// Planer (Klassen `small`, `large`).
    Plan,
    /// Umsetzer und Reparatur (Klassen `routine`, `hard`).
    Implement,
    /// Reviewer (Klassen `routine`, `hard`).
    Review,
}

impl LeiterRolle {
    /// Alle Rollen in fester Reihenfolge.
    pub const ALLE: [LeiterRolle; 3] = [
        LeiterRolle::Plan,
        LeiterRolle::Implement,
        LeiterRolle::Review,
    ];

    /// Name in der Politikdatei (`plan`, `implement`, `review`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            LeiterRolle::Plan => "plan",
            LeiterRolle::Implement => "implement",
            LeiterRolle::Review => "review",
        }
    }

    /// Klassen der Rolle: erst die untere, dann die obere.
    #[must_use]
    pub fn klassen(self) -> [&'static str; 2] {
        match self {
            LeiterRolle::Plan => ["small", "large"],
            LeiterRolle::Implement | LeiterRolle::Review => ["routine", "hard"],
        }
    }

    fn index(self) -> usize {
        match self {
            LeiterRolle::Plan => 0,
            LeiterRolle::Implement => 1,
            LeiterRolle::Review => 2,
        }
    }
}

/// Eine benannte Stufe (`tiers`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Stufe {
    /// Ganzzahl 1..9.
    pub tier: u8,
    /// Name, etwa `light`.
    pub name: String,
}

/// Ein Eintrag einer Leiter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Eintrag {
    /// Leistungsstufe (global, gilt fuer das Modell in allen Leitern).
    pub tier: u8,
    /// Backend.
    pub backend: Backend,
    /// Modell (nie leer).
    pub model: String,
    /// Effort; `None` heisst Standard des Backends.
    pub effort: Option<String>,
    /// Der Router darf den Eintrag von sich aus nehmen.
    pub auto: bool,
    /// Statische Reihenfolge innerhalb der Leiter (je Leiter eindeutig).
    pub rank: u32,
    /// Herkunft (Freitext).
    pub source: Option<String>,
}

impl Eintrag {
    /// `backend:model`, mit `@effort`, wenn ein Effort gesetzt ist; das
    /// Eingabeformat von `Rolle::parsen`.
    #[must_use]
    pub fn id(&self) -> String {
        let mut id = format!("{}:{}", self.backend.name(), self.model);
        if let Some(effort) = &self.effort {
            id.push('@');
            id.push_str(effort);
        }
        id
    }
}

/// Eine Leiter: Startstufe und Eintraege, nach `rank` aufsteigend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leiter {
    /// Stufe, ab der die erste Wahl sucht.
    pub start_tier: u8,
    /// Eintraege, aufsteigend nach `rank` (unabhaengig von der Reihenfolge in der Datei).
    pub eintraege: Vec<Eintrag>,
}

/// Schwellen der Planer-Klasse (`large_if_any`); `None` heisst: Merkmal nicht beachten.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PlanSchwellen {
    /// Schwelle fuer die Zahl der Eintraege im Basis-Baum.
    pub repo_files: Option<u64>,
    /// Schwelle fuer die Summe der Dateigroessen.
    pub repo_bytes: Option<u64>,
}

/// Schwellen der Arbeitsklasse (`hard_if_any`); `None` heisst: Merkmal nicht beachten.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ArbeitSchwellen {
    /// Schwelle fuer die Zahl der Tickets.
    pub tickets: Option<u64>,
    /// Schwelle fuer die Zahl aller Kriterien.
    pub criteria: Option<u64>,
    /// Schwelle fuer die Zahl der erlaubten Schreibpfade.
    pub write_paths: Option<u64>,
}

/// Klassenregel des Planers.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PlanKlasse {
    /// Schwellen der oberen Klasse `large`.
    pub large_if_any: PlanSchwellen,
    /// Klasse bei unbekanntem Merkmal (`small` oder `large`).
    pub when_unknown: String,
}

/// Klassenregel der Arbeit (`implement`, `repair`, `review`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ArbeitKlasse {
    /// Schwellen der oberen Klasse `hard`.
    pub hard_if_any: ArbeitSchwellen,
    /// Klasse bei unbekanntem Merkmal (`routine` oder `hard`).
    pub when_unknown: String,
}

/// Aufgabenklassen (`task_classes`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Aufgabenklassen {
    /// Klasse des Planers.
    pub plan: PlanKlasse,
    /// Klasse der Arbeit.
    pub work: ArbeitKlasse,
}

/// Messfenster (`measurement`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Messung {
    /// Ab so vielen bekannten Kosten gilt ein Eintrag als gemessen.
    pub min_samples: u64,
    /// Zahl der letzten Ketten, aus denen gemessen wird.
    pub last_chains: u64,
}

/// Token-Mengen eines Schaetzprofils.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Tokenprofil {
    /// Ungecachte Eingabe.
    pub input: u64,
    /// Aus dem Cache gelesen.
    pub cache_read: u64,
    /// Ausgabe.
    pub output: u64,
}

/// Statisches Schaetzprofil je Rolle (`static_estimate_tokens`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Schaetzprofil {
    /// Planer.
    pub plan: Tokenprofil,
    /// Umsetzer und Reparatur.
    pub implement: Tokenprofil,
    /// Reviewer.
    pub review: Tokenprofil,
}

/// Woher die Politik stammt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolitikQuelle {
    /// Eingebettete `config/router.v1.json`.
    Eingebettet,
    /// Override im Konfigurationsordner.
    Override,
}

/// Die geladene und validierte Router-Politik. Nur ueber [`Politik::laden`] und
/// [`Politik::standard`] erzeugbar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Politik {
    tiers: Vec<Stufe>,
    aufgabenklassen: Aufgabenklassen,
    /// Je Rolle (plan, implement, review) die untere und die obere Klasse.
    leitern: [[Leiter; 2]; 3],
    never_auto: Vec<String>,
    block_status: Vec<String>,
    messung: Messung,
    schaetzprofil: Schaetzprofil,
    failover: Option<Failover>,
    default_backend: Option<Backend>,
    sha256: String,
    quelle: PolitikQuelle,
}

impl Politik {
    /// Laedt eine Politik aus Text (Quelle: Override): JSON parsen, gegen das
    /// Schema pruefen, Regeln C1 bis C7 pruefen, Hash bilden. Fehlertexte sind
    /// deutsch, beginnen mit `router.v1.json: ` und geben keine Inhalte der Datei
    /// woertlich wieder.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurueck, wenn JSON, Schema oder die Politikregeln C1 bis C7 verletzt sind.
    pub fn laden(text: &str) -> Result<Politik, String> {
        parsen(text, PolitikQuelle::Override)
    }

    /// Die eingebettete Politik (Quelle: eingebettet), ohne Datei.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurueck, wenn die eingebettete Politik-Datei nicht validiert werden kann.
    pub fn standard() -> Result<Politik, String> {
        parsen(konfig::router_eingebettet(), PolitikQuelle::Eingebettet)
    }

    /// SHA-256 (hex) des geparsten Werts in kanonischer Form.
    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Eingebettet oder Override.
    #[must_use]
    pub fn quelle(&self) -> PolitikQuelle {
        self.quelle
    }

    /// Die Leiter einer Rolle in einer Klasse (`small|large` fuer den Planer,
    /// `routine|hard` sonst); `None` bei einem Klassennamen, den die Rolle nicht kennt.
    #[must_use]
    pub fn leiter(&self, rolle: LeiterRolle, klasse: &str) -> Option<&Leiter> {
        let klasse = rolle.klassen().iter().position(|k| *k == klasse)?;
        Some(&self.leitern[rolle.index()][klasse])
    }

    /// Stufe eines Modells (Backend und Modell, ohne Effort); `None`, wenn es in
    /// keiner Leiter steht. Weil C4 gilt, ist sie in allen Leitern dieselbe.
    #[must_use]
    pub fn stufe_von(&self, backend: Backend, model: &str) -> Option<u8> {
        self.leitern
            .iter()
            .flatten()
            .flat_map(|leiter| &leiter.eintraege)
            .find(|e| e.backend == backend && e.model == model)
            .map(|e| e.tier)
    }

    /// Stufe zu einem Stufennamen (fuer `--max-tier NAME`).
    #[must_use]
    pub fn stufe_nach_name(&self, name: &str) -> Option<u8> {
        self.tiers.iter().find(|s| s.name == name).map(|s| s.tier)
    }

    /// Die Backends, unter denen ein Modell (ohne Effort) in irgendeiner Leiter steht,
    /// einmal je Backend in der Reihenfolge von [`Backend::alle`].
    #[must_use]
    pub fn backends_von_modell(&self, model: &str) -> Vec<Backend> {
        Backend::alle()
            .iter()
            .copied()
            .filter(|b| self.stufe_von(*b, model).is_some())
            .collect()
    }

    /// Die benannten Stufen, aufsteigend nach `tier`.
    #[must_use]
    pub fn stufen(&self) -> &[Stufe] {
        &self.tiers
    }

    /// Schwellen und Rueckfallklassen der Aufgabenklassen.
    #[must_use]
    pub fn aufgabenklassen(&self) -> &Aufgabenklassen {
        &self.aufgabenklassen
    }

    /// Ob `never_auto` den Eintrag trifft: `BACKEND` trifft alle Modelle des
    /// Backends, `BACKEND:MODELL` genau ein Modell (der Effort zaehlt nicht).
    #[must_use]
    pub fn nie_auto(&self, backend: Backend, model: &str) -> bool {
        self.never_auto
            .iter()
            .any(|regel| nie_auto_trifft(regel, backend, model))
    }

    /// Kontingent-Status, die ein Backend sperren (`quota.block_status`).
    #[must_use]
    pub fn block_status(&self) -> &[String] {
        &self.block_status
    }

    /// Messfenster.
    #[must_use]
    pub fn messung(&self) -> &Messung {
        &self.messung
    }

    /// Statisches Schaetzprofil je Rolle.
    #[must_use]
    pub fn schaetzprofil(&self) -> &Schaetzprofil {
        &self.schaetzprofil
    }

    /// Ausfallregeln (`failover`, contract 0.21.0); `None`, wenn der Abschnitt fehlt:
    /// dann endet die Kette bei einem Ausfall wie bisher.
    #[must_use]
    pub fn failover(&self) -> Option<&Failover> {
        self.failover.as_ref()
    }

    /// Optionales Standard-Backend fuer Einzellauefe (`default_backend` in `router.v1.json`).
    #[must_use]
    pub fn standard_backend(&self) -> Option<Backend> {
        self.default_backend
    }
}

/// Was nach einem Ausfall einer Klasse geschieht (`failover.rules.<klasse>.then`,
/// Entwurf 4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ausweichregel {
    /// Ende der Kette.
    Fail,
    /// Auf einen anderen Eintrag derselben Stufe ausweichen.
    Sidestep,
    /// Ausweichen, aber nur auf ein Modell mit groesserem Kontext.
    SidestepLargerContext,
    /// Erst auf den Reset warten (Sache des Supervisors), sonst ausweichen.
    WaitThenSidestep,
    /// Erst ausweichen, bei Misserfolg warten (Sache des Supervisors).
    SidestepThenWait,
}

impl Ausweichregel {
    fn aus_name(name: &str) -> Option<Ausweichregel> {
        Some(match name {
            "fail" => Ausweichregel::Fail,
            "sidestep" => Ausweichregel::Sidestep,
            "sidestep_larger_context" => Ausweichregel::SidestepLargerContext,
            "wait_then_sidestep" => Ausweichregel::WaitThenSidestep,
            "sidestep_then_wait" => Ausweichregel::SidestepThenWait,
            _ => return None,
        })
    }

    /// Name wie in der Politikdatei.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Ausweichregel::Fail => "fail",
            Ausweichregel::Sidestep => "sidestep",
            Ausweichregel::SidestepLargerContext => "sidestep_larger_context",
            Ausweichregel::WaitThenSidestep => "wait_then_sidestep",
            Ausweichregel::SidestepThenWait => "sidestep_then_wait",
        }
    }

    /// Ob der Router nach einem Ausfall dieser Klasse einen Ersatz sucht.
    #[must_use]
    pub fn weicht_aus(self) -> bool {
        self != Ausweichregel::Fail
    }
}

/// Regel einer Fehlerklasse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KlassenRegel {
    /// Was geschieht.
    pub dann: Ausweichregel,
    /// Abkuehlzeit der Sperre in Millisekunden (nur `wait_then_sidestep`).
    pub abkuehlung_ms: Option<u64>,
}

/// Abschnitt `failover` der Politik. Rein lesend: Warten und Neustart sind Sache des
/// Supervisors (P8), der Router entscheidet nur, wohin ausgewichen wird.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failover {
    /// Hoechstzahl der Ausweichversuche je Kette.
    pub max_sidesteps: u64,
    /// Laengste Wartezeit auf einen Reset in Millisekunden.
    pub max_wait_ms: u64,
    /// Regel je Klasse in der Reihenfolge von [`FehlerKlasse::ALLE`].
    regeln: [KlassenRegel; 9],
}

impl Failover {
    /// Regel einer Klasse; eine in der Datei fehlende Klasse heisst `fail`.
    #[must_use]
    pub fn regel(&self, klasse: FehlerKlasse) -> KlassenRegel {
        let i = FehlerKlasse::ALLE
            .iter()
            .position(|k| *k == klasse)
            .unwrap_or(8);
        self.regeln[i]
    }

    fn json(&self) -> Value {
        let regeln: serde_json::Map<String, Value> = FehlerKlasse::ALLE
            .iter()
            .map(|k| {
                let r = self.regel(*k);
                (
                    k.name().to_owned(),
                    json!({ "then": r.dann.name(), "cooldown_ms": r.abkuehlung_ms }),
                )
            })
            .collect();
        json!({
            "max_sidesteps": self.max_sidesteps,
            "max_wait_ms": self.max_wait_ms,
            "rules": regeln,
        })
    }
}

fn failover_bauen(roh: RohFailover) -> Result<Failover, String> {
    let mut regeln = [KlassenRegel {
        dann: Ausweichregel::Fail,
        abkuehlung_ms: None,
    }; 9];
    for (name, r) in roh.rules {
        let klasse = FehlerKlasse::aus_name(&name)
            .ok_or_else(|| "router.v1.json: C9: failover.rules: unbekannte Klasse".to_owned())?;
        let dann = Ausweichregel::aus_name(&r.then)
            .ok_or_else(|| "router.v1.json: C9: failover.rules: unbekannte Regel".to_owned())?;
        if r.cooldown_ms.is_some() && dann != Ausweichregel::WaitThenSidestep {
            return Err(format!(
                "router.v1.json: C9: failover.rules.{name}: cooldown_ms gibt es nur bei wait_then_sidestep"
            ));
        }
        let i = FehlerKlasse::ALLE
            .iter()
            .position(|k| *k == klasse)
            .unwrap_or(8);
        regeln[i] = KlassenRegel {
            dann,
            abkuehlung_ms: r.cooldown_ms,
        };
    }
    Ok(Failover {
        max_sidesteps: roh.max_sidesteps,
        max_wait_ms: roh.max_wait_ms,
        regeln,
    })
}

fn nie_auto_trifft(regel: &str, backend: Backend, model: &str) -> bool {
    match regel.split_once(':') {
        None => regel == backend.name(),
        Some((b, m)) => b == backend.name() && m == model,
    }
}
