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

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use kalnor_ledger::preise::{PreisTabelle, TokenZaehler, listenpreis};
use kalnor_protokoll::Wert;
use kalnor_protokoll::ereignis::{
    FehlerKlasse, GefilterterKandidat, Grundlage, NachAusfall, RoutingAnlass, RoutingEntscheidung,
    Schritt,
};
use kalnor_protokoll::kanonisch::hash_wert;
use kalnor_sandbox::Vertraulichkeitsklasse;
use serde::Deserialize;
use serde_json::{Value, json};

use super::plan::Plan;
use super::rollen::Rolle;
use crate::anbieter::Abrechnung;
use crate::backend::Backend;
use crate::{effort, konfig};

const SCHEMA: &str = include_str!("../../../../schemas/router.schema.json");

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
    pub fn laden(text: &str) -> Result<Politik, String> {
        parsen(text, PolitikQuelle::Override)
    }

    /// Die eingebettete Politik (Quelle: eingebettet), ohne Datei.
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

// ---------------------------------------------------------------------------
// Laden

#[derive(Deserialize)]
struct RohEintrag {
    tier: u8,
    backend: String,
    model: String,
    effort: Option<String>,
    auto: bool,
    rank: u32,
    source: Option<String>,
}

#[derive(Deserialize)]
struct RohLeiter {
    start_tier: u8,
    entries: Vec<RohEintrag>,
}

#[derive(Deserialize)]
struct RohQuota {
    block_status: Vec<String>,
}

#[derive(Deserialize)]
struct RohRegel {
    then: String,
    cooldown_ms: Option<u64>,
}

#[derive(Deserialize)]
struct RohFailover {
    max_sidesteps: u64,
    max_wait_ms: u64,
    rules: BTreeMap<String, RohRegel>,
}

#[derive(Deserialize)]
struct Roh {
    #[serde(default)]
    default_backend: Option<String>,
    tiers: Vec<Stufe>,
    task_classes: Aufgabenklassen,
    ladders: BTreeMap<String, BTreeMap<String, RohLeiter>>,
    never_auto: Vec<String>,
    quota: RohQuota,
    measurement: Messung,
    static_estimate_tokens: Schaetzprofil,
    #[serde(default)]
    failover: Option<RohFailover>,
}

fn validierer() -> Result<&'static jsonschema::Validator, String> {
    static VALIDIERER: OnceLock<Result<jsonschema::Validator, String>> = OnceLock::new();
    VALIDIERER
        .get_or_init(|| {
            let schema: Value = serde_json::from_str(SCHEMA)
                .map_err(|f| format!("router.v1.json: Schema nicht lesbar: {f}"))?;
            jsonschema::options()
                .offline()
                .build(&schema)
                .map_err(|f| format!("router.v1.json: Schema nicht baubar: {f}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Ersetzt jede Zahl mit ganzzahligem Wert im sicheren Bereich (|x| <= 2^53,
/// verlustfrei in f64) durch eine Ganzzahl; echte Bruchwerte bleiben unveraendert
/// und scheitern am Schema.
fn ganzzahlen_normalisieren(wert: &mut Value) {
    match wert {
        Value::Number(n) if !n.is_i64() && !n.is_u64() => {
            if let Some(f) = n.as_f64()
                && f.fract() == 0.0
                && f.abs() <= 9_007_199_254_740_992.0
            {
                // Verlustfrei: f ist ganzzahlig und betragsmaessig <= 2^53.
                #[allow(clippy::cast_possible_truncation)]
                let i = f as i64;
                *n = i.into();
            }
        }
        Value::Array(liste) => liste.iter_mut().for_each(ganzzahlen_normalisieren),
        Value::Object(map) => map.values_mut().for_each(ganzzahlen_normalisieren),
        _ => {}
    }
}

/// Prueft die Zahlentoken des (bereits als JSON gelesenen) Textes exakt, bevor
/// serde sie in f64 rundet: Gleitkommaschreibweise ist nur erlaubt, wenn der
/// dezimale Wert exakt ganzzahlig ist und |x| <= 2^53 nicht ueberschreitet;
/// Ganzzahlschreibweise muss in i64 oder u64 passen. Echte Bruchwerte bleiben
/// unberuehrt und scheitern am Schema, solange die Rundung sie nicht ganzzahlig
/// macht (`1000.00000000000001`, `1e-400`).
fn zahlen_exakt_pruefen(text: &str) -> Result<(), String> {
    const MAX_SICHER: u128 = 9_007_199_254_740_992; // 2^53
    let fehler =
        |pos: usize| format!("router.v1.json: Zahl bei Byte {pos} nicht verlustfrei darstellbar");
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                while i < bytes.len()
                    && matches!(bytes[i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                {
                    i += 1;
                }
                let token = &text[start..i];
                if !token.contains(['.', 'e', 'E']) {
                    if token.parse::<i64>().is_err() && token.parse::<u64>().is_err() {
                        return Err(fehler(start));
                    }
                    continue;
                }
                let (mantisse, exponent_text) = match token.split_once(['e', 'E']) {
                    Some((m, e)) => (m, Some(e)),
                    None => (token, None),
                };
                let mantisse = mantisse.trim_start_matches('-');
                let (ganz, bruch) = mantisse.split_once('.').unwrap_or((mantisse, ""));
                let ziffern = format!("{ganz}{bruch}");
                let ziffern = ziffern.trim_start_matches('0');
                let rest = ziffern.trim_end_matches('0');
                if rest.is_empty() {
                    // Nullmantisse: exakt 0, egal wie gross der Exponent ist.
                    continue;
                }
                let exponent = match exponent_text {
                    Some(e) => e.parse::<i64>().map_err(|_| fehler(start))?,
                    None => 0,
                };
                // Wert = rest * 10^e10 (rest ohne Nullen an den Raendern).
                let e10 = exponent
                    .saturating_sub(i64::try_from(bruch.len()).unwrap_or(i64::MAX))
                    .saturating_add(i64::try_from(ziffern.len() - rest.len()).unwrap_or(0));
                let ganzzahlig = e10 >= 0;
                let stellen = i64::try_from(rest.len()).unwrap_or(i64::MAX);
                let sicher = ganzzahlig && stellen.saturating_add(e10) <= 16 && {
                    let m: u128 = rest.parse().map_err(|_| fehler(start))?;
                    m.saturating_mul(10u128.pow(u32::try_from(e10).unwrap_or(0))) <= MAX_SICHER
                };
                if sicher {
                    continue;
                }
                // Nicht exakt ganzzahlig oder zu gross: nur zulaessig, wenn die
                // Rundung auf f64 den Wert nicht ganzzahlig macht (dann meldet
                // das Schema den Bruchwert).
                let f: f64 = token.parse().map_err(|_| fehler(start))?;
                if ganzzahlig || f.fract() == 0.0 {
                    return Err(fehler(start));
                }
            }
            _ => i += 1,
        }
    }
    Ok(())
}

fn parsen(text: &str, quelle: PolitikQuelle) -> Result<Politik, String> {
    let mut wert: Value =
        serde_json::from_str(text).map_err(|f| format!("router.v1.json: kein JSON: {f}"))?;
    // serde rundet Gleitkommazahlen in f64: exakt am Text pruefen, bevor die
    // Normalisierung gerundete Werte als ganzzahlig durchwinkt.
    zahlen_exakt_pruefen(text)?;
    // JSON Schema zaehlt `5.0` und `5e0` als integer, serde als u64 nicht: vor
    // Schema und Deserialisierung auf Ganzzahlen normalisieren.
    ganzzahlen_normalisieren(&mut wert);
    // Nur Ort und Schema-Regel melden, nie den Wert aus der Datei.
    validierer()?.validate(&wert).map_err(|fehler| {
        let ort = fehler.instance_path().to_string();
        format!(
            "router.v1.json: verletzt das Schema bei {} (Regel {})",
            if ort.is_empty() { "/" } else { &ort },
            fehler.schema_path()
        )
    })?;
    let roh: Roh = serde_json::from_value(wert.clone())
        .map_err(|_| "router.v1.json: Aufbau nicht lesbar".to_owned())?;
    let sha256 = hash_wert(&wert).map_err(|f| format!("router.v1.json: Hash: {f}"))?;

    let mut ladders = roh.ladders;
    let mut leitern: Vec<[Leiter; 2]> = Vec::new();
    for rolle in LeiterRolle::ALLE {
        let mut klassen = ladders
            .remove(rolle.name())
            .ok_or_else(|| format!("router.v1.json: ladders.{} fehlt", rolle.name()))?;
        let mut paar: Vec<Leiter> = Vec::new();
        for klasse in rolle.klassen() {
            let roh_leiter = klassen.remove(klasse).ok_or_else(|| {
                format!("router.v1.json: ladders.{}.{klasse} fehlt", rolle.name())
            })?;
            paar.push(leiter_bauen(rolle, klasse, roh_leiter)?);
        }
        let Ok(paar) = <[Leiter; 2]>::try_from(paar) else {
            return Err("router.v1.json: Leiterpaar unvollständig".to_owned());
        };
        leitern.push(paar);
    }
    let Ok(mut leitern) = <[[Leiter; 2]; 3]>::try_from(leitern) else {
        return Err("router.v1.json: Leitern unvollständig".to_owned());
    };

    // C8: jedes Backend einer Leiter (in `leiter_bauen`) und jeder `never_auto`-Eintrag ist
    // ein bekanntes Backend (fest oder aus der Registry).
    for eintrag in &roh.never_auto {
        let backend = eintrag.split_once(':').map_or(eintrag.as_str(), |(b, _)| b);
        if Backend::parsen(Some(backend)).is_err() {
            return Err(format!(
                "router.v1.json: C8: never_auto: unbekanntes Backend {backend}"
            ));
        }
    }
    let default_backend = match &roh.default_backend {
        Some(name) => {
            let b = Backend::parsen(Some(name)).map_err(|_| {
                format!("router.v1.json: C8: default_backend: unbekanntes Backend {name}")
            })?;
            Some(b)
        }
        None => None,
    };
    let failover = roh.failover.map(failover_bauen).transpose()?;
    let mut tiers = roh.tiers;
    regeln_pruefen(&tiers, &leitern, &roh.never_auto)?;

    // Ordnung unabhaengig von der Reihenfolge in der Datei.
    tiers.sort_by_key(|s| s.tier);
    for leiter in leitern.iter_mut().flatten() {
        leiter.eintraege.sort_by_key(|e| e.rank);
    }
    Ok(Politik {
        tiers,
        aufgabenklassen: roh.task_classes,
        leitern,
        never_auto: roh.never_auto,
        block_status: roh.quota.block_status,
        messung: roh.measurement,
        schaetzprofil: roh.static_estimate_tokens,
        failover,
        default_backend,
        sha256,
        quelle,
    })
}

fn leiter_bauen(rolle: LeiterRolle, klasse: &str, roh: RohLeiter) -> Result<Leiter, String> {
    let mut eintraege = Vec::with_capacity(roh.entries.len());
    for (nr, e) in roh.entries.into_iter().enumerate() {
        let backend = Backend::parsen(Some(&e.backend)).map_err(|_| {
            format!(
                "router.v1.json: C8: ladders.{}.{klasse}: Eintrag {}: unbekanntes Backend {}",
                rolle.name(),
                nr + 1,
                e.backend
            )
        })?;
        eintraege.push(Eintrag {
            tier: e.tier,
            backend,
            model: e.model,
            effort: e.effort,
            auto: e.auto,
            rank: e.rank,
            source: e.source,
        });
    }
    Ok(Leiter {
        start_tier: roh.start_tier,
        eintraege,
    })
}

// ---------------------------------------------------------------------------
// Pruefungen C1 bis C7

/// Ort einer Leiter fuer Meldungen, etwa `ladders.plan.small`.
fn ort(rolle: LeiterRolle, klasse_index: usize) -> String {
    format!("ladders.{}.{}", rolle.name(), rolle.klassen()[klasse_index])
}

fn alle_leitern(leitern: &[[Leiter; 2]; 3]) -> impl Iterator<Item = (String, &Leiter)> {
    LeiterRolle::ALLE
        .into_iter()
        .flat_map(move |rolle| (0..2).map(move |k| (ort(rolle, k), &leitern[rolle.index()][k])))
}

fn regeln_pruefen(
    tiers: &[Stufe],
    leitern: &[[Leiter; 2]; 3],
    never_auto: &[String],
) -> Result<(), String> {
    let fehler = |regel: &str, ort: &str, text: String| -> Result<(), String> {
        Err(format!("router.v1.json: Regel {regel}, {ort}: {text}"))
    };

    // C1: tiers lueckenlos 1..k, Wert und Name je einmal.
    let werte: BTreeSet<u8> = tiers.iter().map(|s| s.tier).collect();
    if werte.len() != tiers.len() {
        return fehler("C1", "tiers", "eine Stufe kommt doppelt vor".to_owned());
    }
    if let Some(luecke) =
        (1..=tiers.len()).find(|n| u8::try_from(*n).is_ok_and(|n| !werte.contains(&n)))
    {
        return fehler(
            "C1",
            "tiers",
            format!("die Stufen müssen lückenlos bei 1 beginnen, Stufe {luecke} fehlt"),
        );
    }
    let namen: BTreeSet<&str> = tiers.iter().map(|s| s.name.as_str()).collect();
    if namen.len() != tiers.len() {
        return fehler("C1", "tiers", "ein Stufenname kommt doppelt vor".to_owned());
    }

    // C2: jeder Eintrag hat eine Stufe aus tiers.
    for (ort, leiter) in alle_leitern(leitern) {
        for (nr, e) in leiter.eintraege.iter().enumerate() {
            if !werte.contains(&e.tier) {
                return fehler(
                    "C2",
                    &ort,
                    format!("Eintrag {}: Stufe {} steht nicht in tiers", nr + 1, e.tier),
                );
            }
        }
    }

    // C3: je Leiter (backend, model) und rank eindeutig, Stufen lueckenlos,
    // start_tier eine davon.
    for (ort, leiter) in alle_leitern(leitern) {
        let mut modelle = BTreeSet::new();
        let mut raenge = BTreeSet::new();
        for (nr, e) in leiter.eintraege.iter().enumerate() {
            if !modelle.insert((e.backend.name(), e.model.as_str())) {
                return fehler(
                    "C3",
                    &ort,
                    format!(
                        "Eintrag {}: Backend und Modell kommen in der Leiter doppelt vor",
                        nr + 1
                    ),
                );
            }
            if !raenge.insert(e.rank) {
                return fehler(
                    "C3",
                    &ort,
                    format!(
                        "Eintrag {}: Rang {} kommt in der Leiter doppelt vor",
                        nr + 1,
                        e.rank
                    ),
                );
            }
        }
        let stufen: BTreeSet<u8> = leiter.eintraege.iter().map(|e| e.tier).collect();
        if let (Some(&klein), Some(&gross)) = (stufen.first(), stufen.last())
            && let Some(luecke) = (klein..=gross).find(|t| !stufen.contains(t))
        {
            return fehler(
                "C3",
                &ort,
                format!("die Stufen der Leiter sind nicht lückenlos, Stufe {luecke} fehlt"),
            );
        }
        if !stufen.contains(&leiter.start_tier) {
            return fehler(
                "C3",
                &ort,
                format!(
                    "start_tier {} kommt in der Leiter nicht vor",
                    leiter.start_tier
                ),
            );
        }
    }

    // C4: gleiches (backend, model) hat in allen Leitern dieselbe Stufe.
    let mut bekannt: BTreeMap<(&str, &str), (u8, String)> = BTreeMap::new();
    for (ort, leiter) in alle_leitern(leitern) {
        for (nr, e) in leiter.eintraege.iter().enumerate() {
            let schluessel = (e.backend.name(), e.model.as_str());
            match bekannt.get(&schluessel) {
                Some((tier, erster)) if *tier != e.tier => {
                    return fehler(
                        "C4",
                        &ort,
                        format!(
                            "Eintrag {}: Stufe {} weicht von Stufe {tier} desselben Modells in {erster} ab",
                            nr + 1,
                            e.tier
                        ),
                    );
                }
                Some(_) => {}
                None => {
                    bekannt.insert(schluessel, (e.tier, ort.clone()));
                }
            }
        }
    }

    // C5: Effort passt zum Backend (effort::pruefen), mit eigener Meldung.
    for (ort, leiter) in alle_leitern(leitern) {
        for (nr, e) in leiter.eintraege.iter().enumerate() {
            if let Some(stufe) = &e.effort
                && effort::pruefen(e.backend, stufe).is_err()
            {
                return fehler(
                    "C5",
                    &ort,
                    format!(
                        "Eintrag {}: Effort {stufe} passt nicht zum Backend {}",
                        nr + 1,
                        e.backend.name()
                    ),
                );
            }
        }
    }

    // C6: Rolle::parsen("backend:model[@effort]") gelingt und liefert genau
    // Backend, Modell und Effort des Eintrags zurueck (Roundtrip). Sonst deutete
    // die Rolle ein anderes Modell, als C3, C4 und C7 geprueft haben (etwa
    // `model: "x@high"` ohne Effort, das als Modell `x` mit Effort `high` bindet).
    for (ort, leiter) in alle_leitern(leitern) {
        for (nr, e) in leiter.eintraege.iter().enumerate() {
            let gleich = Rolle::parsen(&e.id()).is_ok_and(|r| {
                r.backend == e.backend
                    && r.modell.as_deref() == Some(e.model.as_str())
                    && r.effort == e.effort
            });
            if !gleich {
                return fehler(
                    "C6",
                    &ort,
                    format!(
                        "Eintrag {}: keine gültige Rollenangabe BACKEND:MODELL[@EFFORT]",
                        nr + 1
                    ),
                );
            }
        }
    }

    // C7: was never_auto trifft und jedes lokale Modell hat auto: false.
    for (ort, leiter) in alle_leitern(leitern) {
        for (nr, e) in leiter.eintraege.iter().enumerate() {
            if !e.auto {
                continue;
            }
            if e.backend == Backend::Lokal {
                return fehler(
                    "C7",
                    &ort,
                    format!("Eintrag {}: ein lokales Modell darf nie auto sein", nr + 1),
                );
            }
            if never_auto
                .iter()
                .any(|regel| nie_auto_trifft(regel, e.backend, &e.model))
            {
                return fehler(
                    "C7",
                    &ort,
                    format!(
                        "Eintrag {}: never_auto trifft den Eintrag, auto muss false sein",
                        nr + 1
                    ),
                );
            }
        }
    }
    Ok(())
}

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

    fn baut(self) -> bool {
        matches!(self, RouterSchritt::Implement | RouterSchritt::Repair)
    }

    /// Hoechste Versuchsnummer des Schritts.
    fn max_versuch(self) -> u64 {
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

    fn trifft(&self, backend: Backend, model: Option<&str>) -> bool {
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

    fn json(&self) -> Value {
        json!({
            "id": self.id(),
            "backend": self.backend.name(),
            "model": self.model,
            "effort": self.effort,
            "tier": self.tier,
        })
    }
}

fn id_bilden(backend: Backend, model: Option<&str>, effort: Option<&str>) -> String {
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
    fn name(&self) -> &'static str {
        match self {
            Anlass::Initial => "initial",
            Anlass::PlanRetry { .. } => "plan_retry",
            Anlass::Eskalation { .. } => "escalation",
            Anlass::Wiederholung { .. } => "repeat",
            Anlass::Ausweichen { .. } => "sidestep",
        }
    }

    fn ereignis(&self) -> RoutingAnlass {
        match self {
            Anlass::Initial => RoutingAnlass::Initial,
            Anlass::PlanRetry { .. } => RoutingAnlass::PlanRetry,
            Anlass::Eskalation { .. } => RoutingAnlass::Escalation,
            Anlass::Wiederholung { .. } => RoutingAnlass::Repeat,
            Anlass::Ausweichen { .. } => RoutingAnlass::Sidestep,
        }
    }

    fn ausfall(&self) -> Option<&Ausfall> {
        match self {
            Anlass::Ausweichen { ausfall, .. } => Some(ausfall),
            Anlass::Wiederholung { ausfall, .. } => ausfall.as_ref(),
            _ => None,
        }
    }

    fn vorher(&self) -> Option<&Wahl> {
        match self {
            Anlass::Initial => None,
            Anlass::PlanRetry { vorher }
            | Anlass::Eskalation { vorher }
            | Anlass::Wiederholung { vorher, .. }
            | Anlass::Ausweichen { vorher, .. } => Some(vorher),
        }
    }

    fn art(&self) -> Art {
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
    id: String,
    backend: Backend,
    model: Option<String>,
    effort: Option<String>,
    tier: Option<u8>,
    rank: Option<u32>,
    auto: Option<bool>,
    messwert: Option<Messwert>,
    gemessen: bool,
    /// Statische Schaetzung des Gegenwerts (Filter 10).
    statisch: Option<u64>,
    /// Budgetschaetzung des Gegenwerts.
    equiv: Option<u64>,
    /// Budgetschaetzung in echtem Geld.
    usd: Option<u64>,
    schaetzbasis: &'static str,
    gefiltert: Option<&'static str>,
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

    fn wahl(&self) -> Wahl {
        Wahl {
            backend: self.backend,
            model: self.model.clone(),
            effort: self.effort.clone(),
            tier: self.tier,
        }
    }

    fn json(&self) -> Value {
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
    schritt: RouterSchritt,
    versuch: u64,
    runde: Option<u64>,
    anlass: &'static str,
    anlass_ereignis: RoutingAnlass,
    ausfall: Option<Ausfall>,
    vorher: Option<Wahl>,
    klasse: &'static str,
    klasse_quelle: &'static str,
    klasse_merkmal: Option<&'static str>,
    umsetzer: Option<Wahl>,
    ergebnis: Ergebnis,
    rueckfall: Option<&'static str>,
    rueckfall_ursache: Option<&'static str>,
    grundlage: Option<Grundlage>,
    kandidaten: Vec<Kandidat>,
    policy_sha256: String,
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

/// Zaehlt Tickets, Kriterien und Schreibpfade eines host-validierten Plans. Nur
/// Zahlen, keine Texte (Spec, "Vertrauen").
#[must_use]
pub fn plan_merkmale(plan: &Plan) -> (u64, u64, u64) {
    let zahl = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let kriterien = plan.tickets.iter().map(|t| t.kriterien.len()).sum();
    (
        zahl(plan.tickets.len()),
        zahl(kriterien),
        zahl(plan.erlaubte_pfade().len()),
    )
}

// --- Aufgabenklasse --------------------------------------------------------

struct Klasse {
    name: &'static str,
    quelle: &'static str,
    merkmal: Option<&'static str>,
}

/// Bestimmt die Aufgabenklasse nach Spec, Abschnitt "Aufgabenklasse".
fn klasse_bestimmen(
    p: &Politik,
    k: &Kontext<'_>,
    rolle: LeiterRolle,
    erzwungen: Option<&str>,
) -> Result<Klasse, String> {
    let [unten, oben] = rolle.klassen();
    if let Some(wunsch) = erzwungen {
        let name = [unten, oben]
            .into_iter()
            .find(|n| *n == wunsch)
            .ok_or_else(|| {
                format!(
                    "Router: Klasse {wunsch:?} gibt es für die Rolle {} nicht",
                    rolle.name()
                )
            })?;
        return Ok(Klasse {
            name,
            quelle: "forced",
            merkmal: None,
        });
    }
    let m = &k.merkmale;
    let klassen = p.aufgabenklassen();
    // (Merkmal, Wert, Schwelle) in der festen Reihenfolge der Spec.
    let (regeln, wenn_unbekannt) = match rolle {
        LeiterRolle::Plan => (
            [
                (
                    "repo_files",
                    m.repo_files,
                    klassen.plan.large_if_any.repo_files,
                ),
                (
                    "repo_bytes",
                    m.repo_bytes,
                    klassen.plan.large_if_any.repo_bytes,
                ),
            ]
            .to_vec(),
            klassen.plan.when_unknown.as_str(),
        ),
        LeiterRolle::Implement | LeiterRolle::Review => (
            [
                ("tickets", m.tickets, klassen.work.hard_if_any.tickets),
                ("criteria", m.criteria, klassen.work.hard_if_any.criteria),
                (
                    "write_paths",
                    m.write_paths,
                    klassen.work.hard_if_any.write_paths,
                ),
            ]
            .to_vec(),
            klassen.work.when_unknown.as_str(),
        ),
    };
    for (name, wert, schwelle) in &regeln {
        if let (Some(w), Some(s)) = (wert, schwelle)
            && w >= s
        {
            return Ok(Klasse {
                name: oben,
                quelle: "features",
                merkmal: Some(*name),
            });
        }
    }
    if regeln
        .iter()
        .any(|(_, wert, schwelle)| schwelle.is_some() && wert.is_none())
    {
        return Ok(Klasse {
            name: if wenn_unbekannt == oben { oben } else { unten },
            quelle: "unknown_default",
            merkmal: None,
        });
    }
    Ok(Klasse {
        name: unten,
        quelle: "features",
        merkmal: None,
    })
}

// --- Kosten ----------------------------------------------------------------

/// Kostenart eines Backends fuer den Wechsel beim Ausweichen: `claude` und `codex` laufen im
/// Abo (`subscription`), Registry-Anbieter mit `billing_mode: api_metered` kosten echtes Geld
/// (`api`), alles andere (lokal, `self_hosted`) kostet nichts (`local`).
#[must_use]
pub fn kostenart(backend: Backend) -> &'static str {
    match backend {
        Backend::Claude | Backend::Codex | Backend::Agy => "subscription",
        Backend::Lokal => "local",
        Backend::Anbieter(_) => {
            if backend
                .eintrag()
                .is_some_and(|a| a.billing_mode == crate::anbieter::Abrechnung::ApiMetered)
            {
                "api"
            } else {
                "local"
            }
        }
    }
}

/// Preis-Provider zum Backend; `None` fuer lokal (kostet 0, ohne Preiseintrag).
fn preis_provider(backend: Backend) -> Option<&'static str> {
    match backend {
        Backend::Claude => Some("anthropic"),
        Backend::Codex => Some("openai"),
        Backend::Agy => Some("google"),
        Backend::Lokal => None,
        Backend::Anbieter(_) => backend.eintrag().and_then(|a| a.price_provider.as_deref()),
    }
}

/// Statische Schaetzung des Gegenwerts (Spec, "Statische Schaetzung"): Maximum
/// ueber alle Preisfenster; unbekannt, wenn der Eintrag oder ein Fenster fehlt.
fn statische_schaetzung(
    p: &Politik,
    k: &Kontext<'_>,
    rolle: LeiterRolle,
    backend: Backend,
    model: Option<&str>,
) -> Option<u64> {
    let profil = match rolle {
        LeiterRolle::Plan => &p.schaetzprofil().plan,
        LeiterRolle::Implement => &p.schaetzprofil().implement,
        LeiterRolle::Review => &p.schaetzprofil().review,
    };
    profil_schaetzung(k.preise, profil, backend, model)
}

/// Gegenwert eines Tokenprofils zum hoechsten Listenpreis der Zeitfenster.
/// Router und Zeitplan pruefen damit auch fest gewaehlte Modelle identisch.
pub(crate) fn profil_schaetzung(
    preise: &PreisTabelle,
    profil: &Tokenprofil,
    backend: Backend,
    model: Option<&str>,
) -> Option<u64> {
    let Some(provider) = preis_provider(backend) else {
        return (kostenart(backend) == "local").then_some(0);
    };
    let eintrag = preise.finde_eintrag(provider, model?)?;
    let zaehler = TokenZaehler {
        input_uncached: Wert::Bekannt(profil.input),
        cache_read: Wert::Bekannt(profil.cache_read),
        cache_write: Wert::Bekannt(0),
        output: Wert::Bekannt(profil.output),
        reasoning: Wert::Bekannt(0),
    };
    let mut hoechster: Option<u64> = None;
    for fenster in &eintrag.fenster {
        match listenpreis(fenster, &zaehler) {
            Wert::Bekannt(v) => hoechster = Some(hoechster.map_or(v, |h| h.max(v))),
            Wert::Unbekannt => return None,
        }
    }
    hoechster
}

/// Angaben zu einem Kandidaten vor Messwert und Schaetzung.
struct Quelle {
    backend: Backend,
    model: Option<String>,
    effort: Option<String>,
    tier: Option<u8>,
    rank: Option<u32>,
    auto: Option<bool>,
}

/// Baut einen Kandidaten mit Messwert und Schaetzungen (noch ungefiltert).
fn kandidat_bauen(p: &Politik, k: &Kontext<'_>, rolle: LeiterRolle, q: Quelle) -> Kandidat {
    let Quelle {
        backend,
        model,
        effort,
        tier,
        rank,
        auto,
    } = q;
    let id = id_bilden(backend, model.as_deref(), effort.as_deref());
    let messwert = k.messwerte.get(&format!("{}/{id}", rolle.name())).cloned();
    let gemessen = messwert
        .as_ref()
        .is_some_and(|m| m.n >= p.messung().min_samples && m.median.is_some());
    let statisch = statische_schaetzung(p, k, rolle, backend, model.as_deref());
    // Die Basis folgt aus "gemessen", nicht aus dem p80: Fehlt bei einem gemessenen
    // Messwert der p80, bleibt die Budgetschaetzung unbekannt (nie die statische).
    let (equiv, schaetzbasis) = match messwert.as_ref().filter(|_| gemessen) {
        Some(m) => (m.p80, "measured_p80"),
        None => (statisch, "static"),
    };
    // Echtes Geld: nur API-Backends kosten, alle anderen 0 (auch ohne Preis).
    let usd = match backend {
        Backend::Anbieter(_)
            if backend.eintrag().map(|a| a.billing_mode) == Some(Abrechnung::ApiMetered) =>
        {
            equiv
        }
        Backend::Claude | Backend::Codex | Backend::Agy | Backend::Lokal | Backend::Anbieter(_) => {
            Some(0)
        }
    };
    Kandidat {
        id,
        backend,
        model,
        effort,
        tier,
        rank,
        auto,
        messwert,
        gemessen,
        statisch,
        equiv,
        usd,
        schaetzbasis,
        gefiltert: None,
    }
}

/// Leitereintrag als Kandidat; der Effort-Override der Rolle ersetzt den Effort.
fn eintrag_kandidat(p: &Politik, k: &Kontext<'_>, rolle: LeiterRolle, e: &Eintrag) -> Kandidat {
    let effort = k.effort_override[rolle.index()]
        .clone()
        .or_else(|| e.effort.clone());
    let q = Quelle {
        backend: e.backend,
        model: Some(e.model.clone()),
        effort,
        tier: Some(e.tier),
        rank: Some(e.rank),
        auto: Some(e.auto),
    };
    kandidat_bauen(p, k, rolle, q)
}

/// Pin als Kandidat: Stufe aus der Politik oder unbekannt, kein Rang, kein `auto`.
fn pin_kandidat(p: &Politik, k: &Kontext<'_>, rolle: LeiterRolle, pin: &Rolle) -> Kandidat {
    let effort = k.effort_override[rolle.index()]
        .clone()
        .or_else(|| pin.effort.clone());
    let tier = pin
        .modell
        .as_deref()
        .and_then(|m| p.stufe_von(pin.backend, m));
    let q = Quelle {
        backend: pin.backend,
        model: pin.modell.clone(),
        effort,
        tier,
        rank: None,
        auto: None,
    };
    kandidat_bauen(p, k, rolle, q)
}

/// `true`, wenn `ausgaben + schaetzung` ein gesetztes Budget uebersteigt. Eine
/// unbekannte Schaetzung oder ein Ueberlauf zaehlt als darueber.
fn ueber_budget(budget: Option<u64>, ausgaben: u64, schaetzung: Option<u64>) -> bool {
    let Some(budget) = budget else {
        return false;
    };
    match schaetzung.and_then(|s| ausgaben.checked_add(s)) {
        Some(summe) => summe > budget,
        None => true,
    }
}

/// `true`, wenn `ausgaben + a + b` das Budget haelt; unbekannt oder Ueberlauf haelt nie.
fn haelt_budget(budget: Option<u64>, ausgaben: u64, a: Option<u64>, b: Option<u64>) -> bool {
    let Some(budget) = budget else {
        return true;
    };
    let summe = a
        .zip(b)
        .and_then(|(a, b)| ausgaben.checked_add(a)?.checked_add(b));
    summe.is_some_and(|s| s <= budget)
}

// --- Filter ----------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Art {
    Initial,
    PlanRetry,
    Eskalation,
    Wiederholung,
    Ausweichen,
}

/// Der feste Reviewer (Pin) mit bekannter oder unbekannter Stufe.
struct ReviewerPin {
    backend: Backend,
    tier: Option<u8>,
    familie: Option<&'static str>,
}

/// Der Umsetzer, gegen den ein Reviewer geprueft wird.
#[derive(Debug, Clone, Copy)]
struct UmsetzerInfo {
    backend: Backend,
    tier: Option<u8>,
    familie: Option<&'static str>,
}

/// Wie ein Kandidat geprueft wird.
struct Modus<'a> {
    schritt: RouterSchritt,
    art: Art,
    vorher: Option<&'a Wahl>,
    /// Umsetzer, gegen den ein Reviewer geprueft wird.
    umsetzer: Option<UmsetzerInfo>,
    /// Filter 11c: nur Kandidaten mit groesserem Kontext als `vorher`.
    groesserer_kontext: bool,
    /// Pin-Filter statt Leiterfilter.
    pin: bool,
    /// Hoechste Filternummer, die geprueft wird.
    bis: u8,
}

struct Lauf<'a> {
    p: &'a Politik,
    k: &'a Kontext<'a>,
    /// `start_tier` der Review-Leiter der Arbeitsklasse (0 beim Planer, ungenutzt).
    review_start: u8,
    review_pin: Option<ReviewerPin>,
    /// Review-Leiter der Arbeitsklasse als Kandidaten (nur Umsetzer und Reparatur
    /// mit geroutetem Reviewer).
    reviewer: Vec<Kandidat>,
    /// Der Reviewer-Pin als Kandidat (nur Umsetzer und Reparatur).
    reviewer_pin: Option<Kandidat>,
}

impl Lauf<'_> {
    /// Passende Reviewer fuer einen Umsetzer: Filter 2 (ohne Freischaltung), 3, 4, 6
    /// (Override von review), 7, 8, 10 und 11, oder der Pin.
    fn reviewer_menge(&self, umsetzer: &Kandidat) -> Vec<&Kandidat> {
        if let Some(pin) = &self.reviewer_pin {
            return vec![pin];
        }
        let modus = Modus {
            schritt: RouterSchritt::Review,
            art: Art::Initial,
            vorher: None,
            umsetzer: Some(UmsetzerInfo {
                backend: umsetzer.backend,
                tier: umsetzer.tier,
                familie: (self.k.modellinfo)(umsetzer.backend, umsetzer.model.as_deref()).familie,
            }),
            groesserer_kontext: false,
            pin: false,
            bis: 11,
        };
        self.reviewer
            .iter()
            .filter(|r| self.filter(r, &modus).is_none())
            .collect()
    }

    /// Erster Filter, an dem der Kandidat scheitert (Spec, Filtertabelle).
    fn filter(&self, c: &Kandidat, m: &Modus<'_>) -> Option<&'static str> {
        let (p, k) = (self.p, self.k);
        let rolle = m.schritt.rolle();
        let model = c.model.as_deref().unwrap_or_default();

        // 1: Zielstufe bzw. bisheriger Eintrag (nur Leiter).
        if !m.pin {
            match (m.art, m.vorher) {
                (Art::Eskalation | Art::PlanRetry, vorher) => {
                    let ziel = vorher.and_then(|v| v.tier).map(|t| u16::from(t) + 1);
                    if ziel.is_none() || c.tier.map(u16::from) != ziel {
                        return Some("not_target_tier");
                    }
                }
                (Art::Wiederholung, vorher) => {
                    let gleich =
                        vorher.is_some_and(|v| v.backend == c.backend && v.model == c.model);
                    if !gleich {
                        return Some("not_previous");
                    }
                }
                (Art::Ausweichen, vorher) => {
                    let stufe = vorher.and_then(|v| v.tier);
                    if stufe.is_none() || c.tier != stufe {
                        return Some("not_same_tier");
                    }
                }
                (Art::Initial, _) => {}
            }
        }
        // 2: auto und never_auto (nur Leiter; ein Pin ist eine ausdrueckliche Angabe).
        // Das Flag schaltet nur bei der Reparatur frei (Eskalation und deren
        // Wiederholung), nie in plan, implement oder review (A3, "Begriffe/auto").
        if !m.pin && (c.auto != Some(true) || p.nie_auto(c.backend, model)) {
            let wartet_auf_flag = m.schritt == RouterSchritt::Repair
                && matches!(m.art, Art::Eskalation | Art::Wiederholung);
            let frei = wartet_auf_flag
                && k.allow_escalation
                    .iter()
                    .any(|(b, mo)| *b == c.backend && mo == model);
            if !frei {
                return Some(if wartet_auf_flag {
                    "needs_allow_escalation"
                } else {
                    "not_auto"
                });
            }
        }
        // 3: Stufengrenze (nur Leiter).
        if !m.pin
            && let (Some(max), Some(tier)) = (k.max_tier, c.tier)
            && tier > max
        {
            return Some("above_max_tier");
        }
        // 4: Vertraulichkeitsklasse.
        if !c.backend.klasse().darf_klasse(k.datenklasse) {
            return Some("class_not_allowed");
        }
        // 5: entfallen (codex fuehrt auf `exec` in Ketten ebenfalls netzlos aus).
        // 6: Effort-Override muss zum Backend passen (nur Leiter; ein Pin ist eine
        // ausdrueckliche Angabe, sein Override prueft wie in R21 der Supervisor).
        if !m.pin
            && let Some(effort) = &k.effort_override[rolle.index()]
            && !(k.effort_stufen)(c.backend).contains(&effort.as_str())
        {
            return Some("effort_unsupported");
        }
        if m.bis < 7 {
            return None;
        }
        // 7 und 8: Reviewer-Regel gegen den Umsetzer.
        if m.schritt == RouterSchritt::Review {
            let Some(u) = m.umsetzer else {
                return Some("same_backend_as_builder");
            };
            if c.backend == u.backend {
                return Some("same_backend_as_builder");
            }
            // F11: auch dieselbe Modellfamilie ist nicht unabhaengig (`claude` und
            // `anthropic-api`). Eine unbekannte Familie faellt auf die Backend-Regel zurueck.
            let familie = (k.modellinfo)(c.backend, c.model.as_deref()).familie;
            if familie.is_some() && familie == u.familie {
                return Some("same_family_as_builder");
            }
            let unter = c.tier.is_some_and(|t| match u.tier {
                Some(u) => t < u,
                None => t < self.review_start,
            });
            if unter {
                return Some("below_builder_tier");
            }
        }
        // 9: Umsetzer gegen den festen Reviewer.
        if m.schritt.baut()
            && let Some(rp) = &self.review_pin
        {
            let familie = (k.modellinfo)(c.backend, c.model.as_deref()).familie;
            let konflikt = c.backend == rp.backend
                || (familie.is_some() && familie == rp.familie)
                || rp.tier.is_some_and(|rt| match c.tier {
                    Some(ct) => ct > rt,
                    None => rt < self.review_start,
                });
            if konflikt {
                return Some("pinned_reviewer_conflict");
            }
        }
        // 10: Preis (Pins: nur wenn die fehlende Schaetzung ein gesetztes Budget trifft).
        if m.pin {
            let fehlt = (c.equiv.is_none() && k.budget_equiv_micro_usd.is_some())
                || (c.usd.is_none() && k.budget_micro_usd.is_some());
            if fehlt {
                return Some("no_price");
            }
        } else if c.backend != Backend::Lokal && c.statisch.is_none() {
            return Some("no_price");
        }
        // 11: Kontingent des Backends (nur Leiter).
        if !m.pin {
            let status = k
                .kontingente
                .get(c.backend.name())
                .map_or("unknown", String::as_str);
            if p.block_status().iter().any(|s| s == status) {
                match status {
                    "exhausted" => return Some("quota_exhausted"),
                    "empty" => return Some("quota_empty"),
                    "low" => return Some("quota_low"),
                    _ => {}
                }
            }
        }
        // 11b und 11c: Sperrliste der Kette und beim Ausweichen die gescheiterte Wahl
        // selbst; 11c nur bei `sidestep_larger_context` (unbekannte Laenge filtert).
        if !m.pin {
            // 11a: Ein Anbieter ausserhalb von `Backend::alle()` (eingebetteter
            // `anthropic_messages`-Eintrag ohne gesetzten Schluessel) ist nicht konfiguriert:
            // die Leiter darf ihn nicht waehlen, sonst scheiterte der Schritt am fehlenden
            // Schluessel.
            if matches!(c.backend, Backend::Anbieter(_)) && !Backend::alle().contains(&c.backend) {
                return Some("not_configured");
            }
            let model = c.model.as_deref();
            let ist_vorher = m.art == Art::Ausweichen
                && m.vorher
                    .is_some_and(|v| v.backend == c.backend && v.model == c.model);
            if ist_vorher || k.sperrliste.iter().any(|s| s.trifft(c.backend, model)) {
                return Some("backend_blocked");
            }
            // Ein Ausweichen vom Abo auf einen Anbieter mit echtem Geld braucht ein gesetztes
            // `--budget-usd`: ohne Obergrenze koennte der Ausfall still Geld kosten.
            if m.art == Art::Ausweichen
                && k.budget_micro_usd.is_none()
                && m.vorher
                    .is_some_and(|v| kostenart(v.backend) == "subscription")
                && kostenart(c.backend) == "api"
            {
                return Some("sidestep_requires_budget");
            }
            if m.groesserer_kontext {
                let alt = m
                    .vorher
                    .and_then(|v| (k.modellinfo)(v.backend, v.model.as_deref()).kontext_tokens);
                let neu = (k.modellinfo)(c.backend, model).kontext_tokens;
                if !matches!((alt, neu), (Some(a), Some(n)) if n > a) {
                    return Some("context_too_small");
                }
            }
        }
        if m.bis < 12 {
            return None;
        }
        // 12: Umsetzer brauchen einen zulaessigen Reviewer (nur geroutet).
        if m.schritt.baut() && self.review_pin.is_none() && self.reviewer_menge(c).is_empty() {
            return Some("no_reviewer");
        }
        // 13 und 14: Budget-Gate.
        if ueber_budget(k.budget_micro_usd, k.ausgaben.usd, c.usd) {
            return Some("over_budget_usd");
        }
        if ueber_budget(k.budget_equiv_micro_usd, k.ausgaben.equiv, c.equiv) {
            return Some("over_budget_equiv");
        }
        // 15: Umsetzer und Reviewer muessen zusammen in jedes gesetzte Budget passen.
        if m.schritt.baut() && (k.budget_micro_usd.is_some() || k.budget_equiv_micro_usd.is_some())
        {
            let passt = self.reviewer_menge(c).iter().any(|r| {
                haelt_budget(k.budget_micro_usd, k.ausgaben.usd, c.usd, r.usd)
                    && haelt_budget(k.budget_equiv_micro_usd, k.ausgaben.equiv, c.equiv, r.equiv)
            });
            if !passt {
                return Some("no_reviewer_in_budget");
            }
        }
        None
    }
}

// --- Auswahl ---------------------------------------------------------------

struct Ausgang {
    ergebnis: Ergebnis,
    rueckfall: Option<&'static str>,
    ursache: Option<&'static str>,
    grundlage: Option<Grundlage>,
}

impl Ausgang {
    fn blockiert(grund: &'static str) -> Ausgang {
        Ausgang {
            ergebnis: Ergebnis::Blockiert(grund),
            rueckfall: None,
            ursache: None,
            grundlage: None,
        }
    }

    fn gewaehlt(
        kandidat: &Kandidat,
        grundlage: Grundlage,
        rueckfall: Option<&'static str>,
        ursache: Option<&'static str>,
    ) -> Ausgang {
        Ausgang {
            ergebnis: Ergebnis::Gewaehlt(kandidat.wahl()),
            rueckfall,
            ursache,
            grundlage: Some(grundlage),
        }
    }
}

/// Der erste Kandidat der Stufe in der Reihenfolge `(tier, rank, id)` unter den
/// geeigneten, mit der Grundlage: Sind alle geeigneten der Stufe gemessen, zaehlt
/// `(median, rank, id)`, sonst `(rank, id)`.
fn beste_in_stufe(kandidaten: &[Kandidat], stufe: u8) -> Option<(&Kandidat, Grundlage)> {
    let geeignet: Vec<&Kandidat> = kandidaten
        .iter()
        .filter(|c| c.gefiltert.is_none() && c.tier == Some(stufe))
        .collect();
    let gemessen = !geeignet.is_empty() && geeignet.iter().all(|c| c.gemessen);
    if gemessen {
        geeignet
            .into_iter()
            .min_by(|a, b| {
                let ma = a.messwert.as_ref().and_then(|m| m.median);
                let mb = b.messwert.as_ref().and_then(|m| m.median);
                (ma, a.rank, &a.id).cmp(&(mb, b.rank, &b.id))
            })
            .map(|c| (c, Grundlage::Measured))
    } else {
        geeignet
            .into_iter()
            .min_by(|a, b| (a.rank, &a.id).cmp(&(b.rank, &b.id)))
            .map(|c| (c, Grundlage::UnmeasuredStartOrder))
    }
}

/// Grund des ersten Kandidaten der Zielstufe `vorher.tier + 1`, oder `top_tier`,
/// wenn die Leiter keine solche Stufe hat.
fn grund_der_zielstufe(kandidaten: &[Kandidat], ziel: Option<u16>) -> &'static str {
    ziel.and_then(|z| kandidaten.iter().find(|c| c.tier.map(u16::from) == Some(z)))
        .map_or("top_tier", |c| c.gefiltert.unwrap_or("no_candidate"))
}

fn waehle_aus_leiter(
    lauf: &Lauf<'_>,
    modus_basis: &Modus<'_>,
    leiter: &Leiter,
    kandidaten: &mut [Kandidat],
    anlass: &Anlass,
) -> Ausgang {
    match anlass {
        Anlass::Initial => {
            let start = leiter.start_tier;
            let ursache = kandidaten
                .iter()
                .find(|c| c.tier == Some(start))
                .and_then(|c| c.gefiltert);
            let stufen: BTreeSet<u8> = kandidaten
                .iter()
                .filter(|c| c.gefiltert.is_none())
                .filter_map(|c| c.tier)
                .collect();
            let (stufe, rueckfall) = if let Some(&t) = stufen.range(start..).next() {
                (t, (t > start).then_some("above_start_tier"))
            } else if let Some(&t) = stufen.iter().next_back() {
                (t, Some("below_start_tier"))
            } else {
                return Ausgang::blockiert("no_candidate");
            };
            match beste_in_stufe(kandidaten, stufe) {
                Some((c, g)) => Ausgang::gewaehlt(c, g, rueckfall, rueckfall.and(ursache)),
                None => Ausgang::blockiert("no_candidate"),
            }
        }
        Anlass::Eskalation { vorher } | Anlass::PlanRetry { vorher } => {
            let ziel = vorher.tier.map(|t| u16::from(t) + 1);
            let zielstufe = ziel.and_then(|z| u8::try_from(z).ok());
            if let Some((c, g)) = zielstufe.and_then(|t| beste_in_stufe(kandidaten, t)) {
                return Ausgang::gewaehlt(c, g, None, None);
            }
            let grund = grund_der_zielstufe(kandidaten, ziel);
            if !matches!(anlass, Anlass::PlanRetry { .. }) {
                return Ausgang::blockiert(grund);
            }
            // Planer-Retry: Rueckfall auf `repeat` von `vorher` (A2), neu gefiltert.
            let Some(i) = kandidaten
                .iter()
                .position(|c| c.backend == vorher.backend && c.model == vorher.model)
            else {
                return Ausgang::blockiert("previous_not_in_ladder");
            };
            let modus = Modus {
                art: Art::Wiederholung,
                vorher: Some(vorher),
                ..*modus_basis
            };
            kandidaten[i].gefiltert = lauf.filter(&kandidaten[i], &modus);
            match kandidaten[i].gefiltert {
                Some(g) => Ausgang::blockiert(g),
                None => {
                    let grundlage = if kandidaten[i].gemessen {
                        Grundlage::Measured
                    } else {
                        Grundlage::UnmeasuredStartOrder
                    };
                    Ausgang::gewaehlt(&kandidaten[i], grundlage, Some("same_tier"), Some(grund))
                }
            }
        }
        Anlass::Ausweichen { vorher, .. } => {
            // Dieselbe Stufe wie `vorher` (Filter 1c); die gescheiterte Wahl und die
            // Sperrliste sind gefiltert. Ein teurerer Kandidat derselben Stufe ist
            // zulaessig, solange die Budgets halten (F7); der Anlass steht im Ereignis.
            let Some(stufe) = vorher.tier else {
                return Ausgang::blockiert("previous_not_in_ladder");
            };
            match beste_in_stufe(kandidaten, stufe) {
                Some((c, g)) => Ausgang::gewaehlt(c, g, None, None),
                None => Ausgang::blockiert(
                    kandidaten
                        .iter()
                        .find(|c| c.tier == Some(stufe) && c.gefiltert != Some("backend_blocked"))
                        .and_then(|c| c.gefiltert)
                        .unwrap_or("no_sidestep_candidate"),
                ),
            }
        }
        Anlass::Wiederholung { vorher, .. } => {
            let Some(c) = kandidaten
                .iter()
                .find(|c| c.backend == vorher.backend && c.model == vorher.model)
            else {
                return Ausgang::blockiert("previous_not_in_ladder");
            };
            match c.gefiltert {
                Some(g) => Ausgang::blockiert(g),
                None => {
                    let grundlage = if c.gemessen {
                        Grundlage::Measured
                    } else {
                        Grundlage::UnmeasuredStartOrder
                    };
                    Ausgang::gewaehlt(c, grundlage, None, None)
                }
            }
        }
    }
}

// --- waehle ----------------------------------------------------------------

fn anfrage_pruefen(a: &Anfrage) -> Result<(), String> {
    let fehler = |text: &str| Err(format!("Router: Aufruffehler: {text}"));
    let schritt = a.schritt;
    let zulaessig = match (&a.anlass, schritt) {
        (Anlass::Initial, RouterSchritt::Repair) => false,
        (Anlass::Initial, _)
        | (Anlass::Wiederholung { .. }, _)
        | (Anlass::Ausweichen { .. }, _) => true,
        (Anlass::PlanRetry { .. }, s) => s == RouterSchritt::Plan,
        (Anlass::Eskalation { .. }, s) => s == RouterSchritt::Repair,
    };
    if !zulaessig {
        return fehler(&format!(
            "der Anlass {} ist für den Schritt {} nicht zulässig",
            a.anlass.name(),
            schritt.name()
        ));
    }
    // Ein Ausweichen ist nie der erste Versuch; die Obergrenze zaehlt der Supervisor
    // (`max_sidesteps`, `--max-steps`).
    if let Anlass::Ausweichen { .. } = a.anlass {
        if a.versuch < 2 {
            return fehler("der Anlass sidestep gilt erst ab Versuch 2");
        }
    } else if a.versuch == 0 || a.versuch > schritt.max_versuch() {
        return fehler(&format!(
            "Versuch {} gibt es für den Schritt {} nicht",
            a.versuch,
            schritt.name()
        ));
    }
    match a.anlass {
        Anlass::Initial if a.versuch != 1 => {
            return fehler("der Anlass initial gilt nur für Versuch 1");
        }
        Anlass::PlanRetry { .. } if a.versuch != 2 => {
            return fehler("der Anlass plan_retry gilt nur für Versuch 2");
        }
        _ => {}
    }
    match (schritt, a.runde) {
        (RouterSchritt::Review, Some(1 | 2)) => {}
        (RouterSchritt::Review, _) => return fehler("review braucht die Runde 1 oder 2"),
        (_, None) => {}
        (_, Some(_)) => return fehler("nur review hat eine Runde"),
    }
    match (schritt, &a.umsetzer) {
        (RouterSchritt::Review, None) => return fehler("review braucht den Umsetzer"),
        (RouterSchritt::Review, Some(_)) | (_, None) => {}
        (_, Some(_)) => return fehler("nur review hat einen Umsetzer"),
    }
    Ok(())
}

/// Die Stufe einer uebergebenen Wahl muss die der Politik sein: Eskalation,
/// Planer-Retry und Reviewer-Regel rechnen mit ihr, und das Entscheidungs-JSON
/// zeigt sie. Eine abweichende Angabe ist ein Aufruffehler.
fn wahl_pruefen(p: &Politik, w: &Wahl, name: &str) -> Result<(), String> {
    let politik = w.model.as_deref().and_then(|m| p.stufe_von(w.backend, m));
    if w.tier == politik {
        return Ok(());
    }
    Err(format!(
        "Router: Aufruffehler: {name} {} hat die Stufe {:?}, die Politik sagt {politik:?}",
        w.id(),
        w.tier
    ))
}

fn kontext_pruefen(k: &Kontext<'_>) -> Result<(), String> {
    if !matches!(k.zugriff.as_str(), "write" | "exec") {
        return Err("Router: Kontext: Zugriff muss write oder exec sein".to_owned());
    }
    let passt = konfig::klasse_parsen(&k.klasse).is_ok_and(|d| d == k.datenklasse);
    if !passt {
        return Err("Router: Kontext: Klasse und Datenklasse passen nicht zusammen".to_owned());
    }
    Ok(())
}

/// Waehlt Backend, Modell und Effort fuer einen Schritt nach `docs/router-spec.md`.
/// Rein und deterministisch: keine Datei, kein Netz, keine Uhr, kein Zufall.
///
/// `Err` nur bei Aufruffehlern (unzulaessige Kombination aus Schritt, Anlass,
/// Versuch, Runde und Umsetzer, `vorher` ohne Stufe bei Eskalation und Planer-Retry
/// einer gerouteten Rolle, unbekannte erzwungene Klasse, widerspruechlicher
/// Kontext). Alles andere ist eine [`Entscheidung`], auch `Blockiert`.
pub fn waehle(p: &Politik, k: &Kontext<'_>, a: &Anfrage) -> Result<Entscheidung, String> {
    anfrage_pruefen(a)?;
    kontext_pruefen(k)?;
    if let Some(v) = a.anlass.vorher() {
        wahl_pruefen(p, v, "vorher")?;
    }
    if let Some(u) = &a.umsetzer {
        wahl_pruefen(p, u, "umsetzer")?;
    }
    let rolle = a.schritt.rolle();
    let klasse = klasse_bestimmen(p, k, rolle, a.klasse_erzwungen.as_deref())?;
    let pin = k.pins[rolle.index()].as_ref();
    let vorher = a.anlass.vorher();
    // Eine geroutete Eskalation und ein Planer-Retry brauchen die Stufe von `vorher`.
    if pin.is_none()
        && matches!(
            a.anlass,
            Anlass::Eskalation { .. } | Anlass::PlanRetry { .. } | Anlass::Ausweichen { .. }
        )
        && vorher.is_none_or(|v| v.tier.is_none())
    {
        return Err("Router: Aufruffehler: vorher hat keine Stufe".to_owned());
    }
    let fertig =
        |ergebnis: Ergebnis, ausgang: Option<Ausgang>, kandidaten: Vec<Kandidat>| -> Entscheidung {
            let (rueckfall, rueckfall_ursache, grundlage) = ausgang
                .map(|x| (x.rueckfall, x.ursache, x.grundlage))
                .unwrap_or_default();
            Entscheidung {
                schritt: a.schritt,
                versuch: a.versuch,
                runde: a.runde,
                anlass: a.anlass.name(),
                anlass_ereignis: a.anlass.ereignis(),
                ausfall: a.anlass.ausfall().cloned(),
                vorher: vorher.cloned(),
                klasse: klasse.name,
                klasse_quelle: klasse.quelle,
                klasse_merkmal: klasse.merkmal,
                umsetzer: a.umsetzer.clone(),
                ergebnis,
                rueckfall,
                rueckfall_ursache,
                grundlage,
                kandidaten,
                policy_sha256: p.sha256().to_owned(),
            }
        };

    // 1: Vorpruefung Budget, auch fuer gepinnte Rollen.
    if k.budget_micro_usd.is_some() && k.ausgaben.usd_unbekannt {
        return Ok(fertig(
            Ergebnis::Blockiert("unknown_cost_usd"),
            None,
            Vec::new(),
        ));
    }
    if k.budget_equiv_micro_usd.is_some() && k.ausgaben.equiv_unbekannt {
        return Ok(fertig(
            Ergebnis::Blockiert("unknown_cost_equiv"),
            None,
            Vec::new(),
        ));
    }

    // Ausweichen: gepinnte Rollen weichen nicht aus; ohne `failover`, bei einer Klasse mit
    // `fail` und nach `max_sidesteps` endet die Kette. Warten ist Sache des Supervisors.
    let mut groesserer_kontext = false;
    if let Anlass::Ausweichen { ausfall, .. } = &a.anlass {
        let grund = if pin.is_some() {
            Some("pinned_no_sidestep")
        } else if let Some(f) = p.failover() {
            let regel = f.regel(ausfall.klasse).dann;
            groesserer_kontext = regel == Ausweichregel::SidestepLargerContext;
            if !regel.weicht_aus() {
                Some("no_sidestep_for_class")
            } else if ausfall.bisher >= f.max_sidesteps {
                Some("max_sidesteps")
            } else {
                None
            }
        } else {
            Some("failover_off")
        };
        if let Some(grund) = grund {
            return Ok(fertig(Ergebnis::Blockiert(grund), None, Vec::new()));
        }
    }

    // Review-Leiter der Arbeitsklasse (Filter 8, 9, 12, 15); der Planer hat keine.
    let review_leiter =
        if rolle == LeiterRolle::Plan {
            None
        } else {
            Some(p.leiter(LeiterRolle::Review, klasse.name).ok_or_else(|| {
                format!("Router: keine Review-Leiter für die Klasse {}", klasse.name)
            })?)
        };
    let review_pin = if a.schritt.baut() {
        k.pins[LeiterRolle::Review.index()].as_ref()
    } else {
        None
    };
    let lauf = Lauf {
        p,
        k,
        review_start: review_leiter.map_or(0, |l| l.start_tier),
        review_pin: review_pin.map(|r| ReviewerPin {
            backend: r.backend,
            tier: r.modell.as_deref().and_then(|m| p.stufe_von(r.backend, m)),
            familie: (k.modellinfo)(r.backend, r.modell.as_deref()).familie,
        }),
        reviewer: match (review_leiter, a.schritt.baut(), review_pin) {
            (Some(l), true, None) => l
                .eintraege
                .iter()
                .map(|e| eintrag_kandidat(p, k, LeiterRolle::Review, e))
                .collect(),
            _ => Vec::new(),
        },
        reviewer_pin: review_pin.map(|r| pin_kandidat(p, k, LeiterRolle::Review, r)),
    };
    // Die Stufe des Umsetzers kommt aus der Politik (und stimmt nach `wahl_pruefen`
    // mit dem Feld des Aufrufers ueberein).
    let umsetzer = a.umsetzer.as_ref().map(|u| UmsetzerInfo {
        backend: u.backend,
        tier: u.model.as_deref().and_then(|m| p.stufe_von(u.backend, m)),
        familie: (k.modellinfo)(u.backend, u.model.as_deref()).familie,
    });
    let modus = Modus {
        schritt: a.schritt,
        art: a.anlass.art(),
        vorher,
        umsetzer,
        groesserer_kontext,
        pin: pin.is_some(),
        bis: 15,
    };

    // 3: gepinnt. Der Pin ist der einzige Kandidat, bei jedem Anlass.
    if let Some(pin) = pin {
        let mut kand = pin_kandidat(p, k, rolle, pin);
        kand.gefiltert = lauf.filter(&kand, &modus);
        let ergebnis = match kand.gefiltert {
            Some(grund) => Ergebnis::Blockiert(grund),
            None => Ergebnis::Gepinnt(kand.wahl()),
        };
        return Ok(fertig(ergebnis, None, vec![kand]));
    }

    // 4 und 5: Kandidaten in der Reihenfolge (tier, rank, id), gefiltert.
    let leiter = p.leiter(rolle, klasse.name).ok_or_else(|| {
        format!(
            "Router: keine Leiter für {} in der Klasse {}",
            rolle.name(),
            klasse.name
        )
    })?;
    let mut kandidaten: Vec<Kandidat> = leiter
        .eintraege
        .iter()
        .map(|e| eintrag_kandidat(p, k, rolle, e))
        .collect();
    kandidaten.sort_by(|a, b| (a.tier, a.rank, &a.id).cmp(&(b.tier, b.rank, &b.id)));
    let gruende: Vec<Option<&'static str>> =
        kandidaten.iter().map(|c| lauf.filter(c, &modus)).collect();
    for (c, grund) in kandidaten.iter_mut().zip(gruende) {
        c.gefiltert = grund;
    }
    // 6 und 7: Auswahl nach Anlass.
    let ausgang = waehle_aus_leiter(&lauf, &modus, leiter, &mut kandidaten, &a.anlass);
    let ergebnis = ausgang.ergebnis.clone();
    Ok(fertig(ergebnis, Some(ausgang), kandidaten))
}

// --- erklaeren -------------------------------------------------------------

/// Nur `chosen` setzt die Szenarien fort ("Szenarien der Erklaerung"): bei `pinned`
/// oder `blocked` entfallen die abhaengigen Eintraege.
fn wahl_von(e: &Entscheidung) -> Option<Wahl> {
    match &e.ergebnis {
        Ergebnis::Gewaehlt(w) => Some(w.clone()),
        Ergebnis::Gepinnt(_) | Ergebnis::Blockiert(_) => None,
    }
}

/// Fuehrt eine Anfrage aus, haengt ihr JSON an und liefert die Wahl, wenn sie `chosen` ist.
fn szenario(
    p: &Politik,
    k: &Kontext<'_>,
    anfrage: Anfrage,
    ausgabe: &mut Vec<Value>,
) -> Option<Wahl> {
    match waehle(p, k, &anfrage) {
        Ok(e) => {
            ausgabe.push(e.json());
            wahl_von(&e)
        }
        Err(fehler) => {
            // Nur bei widerspruechlichem Kontext moeglich; die Anfragen sind gueltig.
            ausgabe.push(json!({ "step": anfrage.schritt.name(), "error": fehler }));
            None
        }
    }
}

fn anfrage(
    schritt: RouterSchritt,
    versuch: u64,
    runde: Option<u64>,
    anlass: Anlass,
    umsetzer: Option<Wahl>,
    klasse: Option<&str>,
) -> Anfrage {
    Anfrage {
        schritt,
        versuch,
        runde,
        anlass,
        umsetzer,
        klasse_erzwungen: klasse.map(str::to_owned),
    }
}

/// Erklaert die Politik im Kontext: die feste Folge der Szenarien aus der Spec
/// (Planer, dann fuer `routine` und `hard` je Umsetzer, Review, Reparatur und
/// Review der zweiten Runde) samt Kopf mit Politik, Grenzen, Merkmalen,
/// Kontingenten und Messung. Fehlt die Voraussetzung eines Szenarios (keine Wahl),
/// entfallen die davon abhaengigen.
#[must_use]
pub fn erklaeren(p: &Politik, k: &Kontext<'_>) -> Value {
    let mut entscheidungen: Vec<Value> = Vec::new();
    let ausgabe = &mut entscheidungen;
    // Gewaehlte Rollen, fuer die bei vorhandenem `failover` ein Ausweichen nach
    // `overloaded` gezeigt wird: (Schritt, Wahl, Umsetzer, Klasse).
    let mut ersetzbar: Vec<(RouterSchritt, Wahl, Option<Wahl>, Option<&str>)> = Vec::new();
    if let Some(v) = szenario(
        p,
        k,
        anfrage(RouterSchritt::Plan, 1, None, Anlass::Initial, None, None),
        ausgabe,
    ) {
        ersetzbar.push((RouterSchritt::Plan, v.clone(), None, None));
        szenario(
            p,
            k,
            anfrage(
                RouterSchritt::Plan,
                2,
                None,
                Anlass::PlanRetry { vorher: v },
                None,
                None,
            ),
            ausgabe,
        );
    }
    for klasse in ["routine", "hard"] {
        let Some(umsetzer) = szenario(
            p,
            k,
            anfrage(
                RouterSchritt::Implement,
                1,
                None,
                Anlass::Initial,
                None,
                Some(klasse),
            ),
            ausgabe,
        ) else {
            continue;
        };
        ersetzbar.push((
            RouterSchritt::Implement,
            umsetzer.clone(),
            None,
            Some(klasse),
        ));
        if let Some(pruefer) = szenario(
            p,
            k,
            anfrage(
                RouterSchritt::Review,
                1,
                Some(1),
                Anlass::Initial,
                Some(umsetzer.clone()),
                Some(klasse),
            ),
            ausgabe,
        ) {
            ersetzbar.push((
                RouterSchritt::Review,
                pruefer,
                Some(umsetzer.clone()),
                Some(klasse),
            ));
        }
        if let Some(reparatur) = szenario(
            p,
            k,
            anfrage(
                RouterSchritt::Repair,
                1,
                None,
                Anlass::Eskalation { vorher: umsetzer },
                None,
                Some(klasse),
            ),
            ausgabe,
        ) {
            szenario(
                p,
                k,
                anfrage(
                    RouterSchritt::Review,
                    1,
                    Some(2),
                    Anlass::Initial,
                    Some(reparatur),
                    Some(klasse),
                ),
                ausgabe,
            );
        }
    }

    if p.failover().is_some() {
        for (schritt, vorher, umsetzer, klasse) in ersetzbar {
            let runde = (schritt == RouterSchritt::Review).then_some(1);
            let anlass = Anlass::Ausweichen {
                vorher,
                ausfall: Ausfall {
                    klasse: FehlerKlasse::Overloaded,
                    step_run_id: None,
                    bisher: 0,
                },
            };
            szenario(
                p,
                k,
                anfrage(schritt, 2, runde, anlass, umsetzer, klasse),
                &mut entscheidungen,
            );
        }
    }

    let rolle_id = |r: &Option<Rolle>| {
        r.as_ref()
            .map(|r| id_bilden(r.backend, r.modell.as_deref(), r.effort.as_deref()))
    };
    let freigaben: BTreeSet<String> = k
        .allow_escalation
        .iter()
        .map(|(b, m)| format!("{}:{m}", b.name()))
        .collect();
    let status: BTreeMap<&str, &str> = Backend::alle()
        .iter()
        .map(|b| {
            let s = k
                .kontingente
                .get(b.name())
                .map_or("unknown", String::as_str);
            (b.name(), s)
        })
        .collect();
    let (mess_quelle, ketten) = match k.mess_quelle {
        MessQuelle::Kettenbericht { ketten } => ("chain_report", ketten),
        MessQuelle::KeinLedger => ("no_ledger", 0),
    };
    let mut erklaerung = json!({
        "policy": {
            "source": match p.quelle() {
                PolitikQuelle::Eingebettet => "embedded",
                PolitikQuelle::Override => "override",
            },
            "sha256": p.sha256(),
        },
        "class": k.klasse,
        "access": k.zugriff,
        "pins": {
            "plan": rolle_id(&k.pins[0]),
            "implement": rolle_id(&k.pins[1]),
            "review": rolle_id(&k.pins[2]),
        },
        "effort_overrides": {
            "plan": k.effort_override[0],
            "implement": k.effort_override[1],
            "review": k.effort_override[2],
        },
        "limits": {
            "max_tier": k.max_tier,
            "allow_escalation": freigaben,
            "budget_micro_usd": k.budget_micro_usd,
            "budget_equiv_micro_usd": k.budget_equiv_micro_usd,
        },
        "spent": {
            "micro_usd": k.ausgaben.usd,
            "micro_usd_unknown": k.ausgaben.usd_unbekannt,
            "equiv_micro_usd": k.ausgaben.equiv,
            "equiv_micro_usd_unknown": k.ausgaben.equiv_unbekannt,
        },
        "features": {
            "repo_files": k.merkmale.repo_files,
            "repo_bytes": k.merkmale.repo_bytes,
            "tickets": k.merkmale.tickets,
            "criteria": k.merkmale.criteria,
            "write_paths": k.merkmale.write_paths,
        },
        "quota": {
            "source": match k.kontingent_quelle {
                KontingentQuelle::NichtAbgefragt => "not_queried",
                KontingentQuelle::Snapshot { .. } => "snapshot",
                KontingentQuelle::Ledger => "ledger",
            },
            "status": status,
        },
        "measurements": {
            "source": mess_quelle,
            "chains": ketten,
            "last_chains": p.messung().last_chains,
            "min_samples": p.messung().min_samples,
        },
        "decisions": entscheidungen,
    });
    // Nur mit `failover` in der Politik bzw. mit gesperrten Eintraegen, damit die Erklaerung
    // ohne beides unveraendert bleibt.
    if let Some(o) = erklaerung.as_object_mut() {
        if let Some(f) = p.failover() {
            o.insert("failover".to_owned(), f.json());
        }
        if !k.sperrliste.is_empty() {
            let sperren: Vec<Value> = k
                .sperrliste
                .iter()
                .map(|s| {
                    json!({ "backend": s.backend.name(), "model": s.model, "class": s.klasse.name() })
                })
                .collect();
            o.insert("blocklist".to_owned(), Value::Array(sperren));
        }
    }
    erklaerung
}

#[cfg(test)]
mod wahl_tests;

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn standard_wert() -> Value {
        serde_json::from_str(konfig::router_eingebettet()).unwrap()
    }

    fn laden_wert(wert: &Value) -> Result<Politik, String> {
        Politik::laden(&serde_json::to_string(wert).unwrap())
    }

    /// Wendet `aendern` auf die Startwerte an und laedt das Ergebnis.
    fn mit(aendern: impl FnOnce(&mut Value)) -> Result<Politik, String> {
        let mut wert = standard_wert();
        aendern(&mut wert);
        laden_wert(&wert)
    }

    fn setze(wert: &mut Value, zeiger: &str, neu: Value) {
        *wert
            .pointer_mut(zeiger)
            .unwrap_or_else(|| panic!("Zeiger {zeiger} fehlt")) = neu;
    }

    fn entferne(wert: &mut Value, zeiger: &str) {
        let (eltern, schluessel) = zeiger.rsplit_once('/').unwrap();
        let eltern = wert.pointer_mut(eltern).unwrap();
        match eltern {
            Value::Object(o) => {
                o.remove(schluessel).unwrap();
            }
            Value::Array(a) => {
                a.remove(schluessel.parse().unwrap());
            }
            _ => panic!("kein Container"),
        }
    }

    fn eintrag(
        tier: u8,
        backend: &str,
        model: &str,
        effort: Value,
        auto: bool,
        rank: u32,
    ) -> Value {
        json!({"tier": tier, "backend": backend, "model": model, "effort": effort,
               "auto": auto, "rank": rank})
    }

    fn haenge_an(wert: &mut Value, zeiger: &str, neu: Value) {
        wert.pointer_mut(zeiger)
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(neu);
    }

    // --- Schema -----------------------------------------------------------

    #[test]
    fn schema_ist_gueltiges_2020_12_und_offline_baubar() {
        let schema: Value = serde_json::from_str(SCHEMA).unwrap();
        assert_eq!(
            schema["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        jsonschema::meta::validate(&schema).expect("Meta-Schema 2020-12");
        jsonschema::options()
            .offline()
            .build(&schema)
            .expect("offline baubar");
    }

    #[test]
    fn eingebettete_politik_besteht_das_schema() {
        let wert = standard_wert();
        let ergebnis = validierer().unwrap().validate(&wert);
        assert!(ergebnis.is_ok(), "{ergebnis:?}");
    }

    /// C8: ein Backend, das das Namensmuster erfuellt, aber weder fest noch in der Registry
    /// steht, scheitert im Lader (Leiter und `never_auto`), nicht am Schema.
    #[test]
    fn c8_unbekanntes_backend_scheitert_im_lader() {
        let f = mit(|w| {
            w["ladders"]["plan"]["small"]["entries"][0]["backend"] = json!("gemini");
        })
        .unwrap_err();
        assert!(
            f.contains("C8") && f.contains("unbekanntes Backend gemini"),
            "{f}"
        );
        assert!(!f.contains("verletzt das Schema"), "{f}");
        let f = mit(|w| {
            w["never_auto"][0] = json!("gemini:x");
        })
        .unwrap_err();
        assert!(
            f.contains("C8") && f.contains("never_auto") && f.contains("gemini"),
            "{f}"
        );
        // Ein bekannter Registry-Anbieter ist als never_auto-Eintrag zulaessig.
        assert!(mit(|w| w["never_auto"] = json!(["local", "kimi"])).is_ok());
    }

    /// Mutationen, die schon am Schema scheitern (Test 2 der Spec, strukturell).
    #[test]
    fn strukturelle_mutationen_scheitern_am_schema() {
        let eintrag0 = "/ladders/plan/small/entries/0";
        let lang = "m".repeat(201);
        let stufen: Vec<Value> = (1..=10)
            .map(|n| json!({"tier": n, "name": format!("s{n}")}))
            .collect();
        let setzen: Vec<(&str, String, Value)> = vec![
            ("version 2", "/version".into(), json!(2)),
            (
                "unbekannter Schluessel im Eintrag",
                format!("{eintrag0}/x"),
                json!(1),
            ),
            ("unbekannter Schluessel oben", "/extra".into(), json!(1)),
            (
                "leere Leiter",
                "/ladders/plan/small/entries".into(),
                json!([]),
            ),
            (
                "Backend verletzt das Namensmuster",
                format!("{eintrag0}/backend"),
                json!("Gemini"),
            ),
            ("Modell leer", format!("{eintrag0}/model"), json!("")),
            (
                "Modell mit Leerzeichen",
                format!("{eintrag0}/model"),
                json!("a b"),
            ),
            (
                "Modell mit fuehrendem Minus",
                format!("{eintrag0}/model"),
                json!("-x"),
            ),
            ("Modell zu lang", format!("{eintrag0}/model"), json!(lang)),
            (
                "unbekannter Effort",
                format!("{eintrag0}/effort"),
                json!("ultra"),
            ),
            ("Stufe 0", format!("{eintrag0}/tier"), json!(0)),
            ("Stufe 10", format!("{eintrag0}/tier"), json!(10)),
            ("Rang 0", format!("{eintrag0}/rank"), json!(0)),
            ("Rang 1000", format!("{eintrag0}/rank"), json!(1000)),
            (
                "auto kein Wahrheitswert",
                format!("{eintrag0}/auto"),
                json!("ja"),
            ),
            (
                "source mit Umlaut",
                format!("{eintrag0}/source"),
                json!("Größe"),
            ),
            ("note mit Umlaut", "/note".into(), json!("Größe")),
            ("tiers leer", "/tiers".into(), json!([])),
            ("zehn Stufen", "/tiers".into(), json!(stufen)),
            (
                "Stufenname mit Grossbuchstaben",
                "/tiers/0/name".into(),
                json!("Light"),
            ),
            (
                "Schwelle 0",
                "/task_classes/plan/large_if_any/repo_files".into(),
                json!(0),
            ),
            (
                "when_unknown falsch",
                "/task_classes/plan/when_unknown".into(),
                json!("hard"),
            ),
            (
                "never_auto verletzt das Namensmuster",
                "/never_auto/0".into(),
                json!("Gemini"),
            ),
            (
                "never_auto doppelt",
                "/never_auto".into(),
                json!(["local", "local"]),
            ),
            (
                "unbekannter block_status",
                "/quota/block_status/0".into(),
                json!("ok"),
            ),
            (
                "block_status doppelt",
                "/quota/block_status".into(),
                json!(["empty", "empty"]),
            ),
            ("min_samples 0", "/measurement/min_samples".into(), json!(0)),
            ("last_chains 0", "/measurement/last_chains".into(), json!(0)),
            (
                "last_chains 101",
                "/measurement/last_chains".into(),
                json!(101),
            ),
            (
                "reviewer.other_backend false",
                "/reviewer/other_backend".into(),
                json!(false),
            ),
            (
                "reviewer.min_builder_tier false",
                "/reviewer/min_builder_tier".into(),
                json!(false),
            ),
            (
                "Tokenmenge negativ",
                "/static_estimate_tokens/plan/input".into(),
                json!(-1),
            ),
            (
                "Tokenmenge zu gross",
                "/static_estimate_tokens/plan/output".into(),
                json!(100_000_001_u64),
            ),
        ];
        for (name, zeiger, neu) in setzen {
            // Neue Schluessel entstehen ueber `einfuegen`, vorhandene werden ersetzt.
            let ergebnis = mit(|w| match w.pointer_mut(&zeiger) {
                Some(ziel) => *ziel = neu,
                None => {
                    let (eltern, schluessel) = zeiger.rsplit_once('/').unwrap();
                    w.pointer_mut(if eltern.is_empty() { "" } else { eltern })
                        .unwrap()
                        .as_object_mut()
                        .unwrap()
                        .insert(schluessel.to_owned(), neu);
                }
            });
            let fehler = ergebnis.expect_err(name);
            assert!(
                fehler.starts_with("router.v1.json: verletzt das Schema"),
                "{name}: {fehler}"
            );
        }
        // Fehlende Pflichtfelder, Klassen und Rollen.
        for zeiger in [
            "/version",
            "/ladders/plan/large",
            "/ladders/review",
            "/ladders/plan/small/entries/0/effort",
            "/task_classes/work/hard_if_any/criteria",
            "/quota/block_status",
            "/reviewer",
            "/never_auto",
        ] {
            let fehler = mit(|w| entferne(w, zeiger)).expect_err(zeiger);
            assert!(
                fehler.starts_with("router.v1.json: verletzt das Schema"),
                "{zeiger}: {fehler}"
            );
        }
        // 33 Eintraege.
        let fehler = mit(|w| {
            let e = w["ladders"]["plan"]["small"]["entries"][0].clone();
            w["ladders"]["plan"]["small"]["entries"] = json!(vec![e; 33]);
        })
        .unwrap_err();
        assert!(fehler.starts_with("router.v1.json: verletzt das Schema"));
    }

    #[test]
    fn kein_json_ist_ein_fehler_mit_praefix() {
        let fehler = Politik::laden("{nicht json").unwrap_err();
        assert!(fehler.starts_with("router.v1.json: kein JSON"), "{fehler}");
        let fehler = Politik::laden("").unwrap_err();
        assert!(fehler.starts_with("router.v1.json: "), "{fehler}");
    }

    #[test]
    fn schemafehler_geben_keine_dateiinhalte_wieder() {
        let fehler = mit(|w| {
            setze(
                w,
                "/ladders/plan/small/entries/0/backend",
                json!("GEHEIMER-WERT-4711"),
            );
        })
        .unwrap_err();
        assert!(!fehler.contains("GEHEIMER-WERT-4711"), "{fehler}");
        let fehler = mit(|w| w["GEHEIMER-SCHLUESSEL-4711"] = json!(1)).unwrap_err();
        assert!(!fehler.contains("GEHEIMER-SCHLUESSEL-4711"), "{fehler}");
    }

    // --- Startwerte -------------------------------------------------------

    type Zeile<'a> = (u8, &'a str, &'a str, Option<&'a str>, bool, u32);

    fn pruefe_leiter(p: &Politik, rolle: LeiterRolle, klasse: &str, start: u8, soll: &[Zeile<'_>]) {
        let leiter = p.leiter(rolle, klasse).unwrap();
        assert_eq!(leiter.start_tier, start, "{} {klasse}", rolle.name());
        let ist: Vec<Zeile<'_>> = leiter
            .eintraege
            .iter()
            .map(|e| {
                (
                    e.tier,
                    e.backend.name(),
                    e.model.as_str(),
                    e.effort.as_deref(),
                    e.auto,
                    e.rank,
                )
            })
            .collect();
        assert_eq!(ist, soll, "{} {klasse}", rolle.name());
    }

    #[test]
    fn startwerte_sind_gueltig_und_entsprechen_der_spec() {
        use LeiterRolle::{Implement, Plan, Review};
        let p = Politik::standard().unwrap();
        assert_eq!(p.quelle(), PolitikQuelle::Eingebettet);
        let stufen: Vec<(u8, &str)> = p
            .stufen()
            .iter()
            .map(|s| (s.tier, s.name.as_str()))
            .collect();
        assert_eq!(
            stufen,
            [
                (1, "light"),
                (2, "standard"),
                (3, "strong"),
                (4, "frontier")
            ]
        );
        let sonnet = "claude-sonnet-5-5";
        let opus = "claude-opus-5-5";
        let haiku = "claude-haiku-5-5";
        let fable = "claude-fable-5-1";
        let luna = "gpt-6-luna";
        let sol = "gpt-6.1-sol";
        let flash = "deepseek-flash";
        let pro = "deepseek-v4-pro";
        pruefe_leiter(
            &p,
            Plan,
            "small",
            2,
            &[
                (2, "claude", sonnet, None, true, 1),
                (1, "deepseek", flash, None, true, 2),
                (1, "claude", haiku, None, true, 3),
                (3, "claude", opus, Some("high"), true, 4),
            ],
        );
        pruefe_leiter(
            &p,
            Plan,
            "large",
            3,
            &[
                (3, "claude", opus, Some("high"), true, 1),
                (2, "codex", sol, None, true, 2),
                (4, "claude", fable, None, false, 3),
            ],
        );
        pruefe_leiter(
            &p,
            Implement,
            "routine",
            1,
            &[
                (1, "codex", luna, None, true, 1),
                (2, "deepseek", pro, None, true, 2),
                (2, "claude", sonnet, Some("medium"), true, 3),
                (1, "claude", haiku, None, true, 4),
                (1, "deepseek", flash, None, true, 5),
            ],
        );
        pruefe_leiter(
            &p,
            Implement,
            "hard",
            2,
            &[
                (2, "deepseek", pro, None, true, 1),
                (2, "claude", sonnet, Some("high"), true, 2),
                (2, "codex", sol, None, true, 3),
                (3, "claude", opus, None, true, 4),
                (4, "claude", fable, None, false, 5),
            ],
        );
        pruefe_leiter(
            &p,
            Review,
            "routine",
            2,
            &[
                (2, "claude", sonnet, None, true, 1),
                (1, "codex", luna, None, true, 2),
                (1, "deepseek", flash, None, true, 3),
                (1, "claude", haiku, None, true, 4),
                (2, "codex", sol, Some("high"), true, 5),
            ],
        );
        pruefe_leiter(
            &p,
            Review,
            "hard",
            3,
            &[
                (3, "claude", opus, None, true, 1),
                (2, "codex", sol, Some("high"), true, 2),
                (4, "claude", fable, None, false, 3),
            ],
        );

        let k = p.aufgabenklassen();
        assert_eq!(k.plan.large_if_any.repo_files, Some(100));
        assert_eq!(k.plan.large_if_any.repo_bytes, Some(2_097_152));
        assert_eq!(k.plan.when_unknown, "large");
        assert_eq!(k.work.hard_if_any.tickets, Some(4));
        assert_eq!(k.work.hard_if_any.criteria, Some(20));
        assert_eq!(k.work.hard_if_any.write_paths, Some(8));
        assert_eq!(k.work.when_unknown, "hard");
        assert_eq!(p.block_status(), ["exhausted", "empty"]);
        assert_eq!(p.messung().min_samples, 5);
        assert_eq!(p.messung().last_chains, 50);
        let s = p.schaetzprofil();
        assert_eq!(
            (s.plan.input, s.plan.cache_read, s.plan.output),
            (20_000, 60_000, 8_000)
        );
        assert_eq!(
            (
                s.implement.input,
                s.implement.cache_read,
                s.implement.output
            ),
            (40_000, 400_000, 24_000)
        );
        assert_eq!(
            (s.review.input, s.review.cache_read, s.review.output),
            (30_000, 120_000, 6_000)
        );
        // never_auto: lokal und Fable, in Gaenze.
        assert!(p.nie_auto(Backend::Lokal, "irgendeins"));
        assert!(p.nie_auto(Backend::Claude, "claude-fable-5-1"));
        assert!(p.nie_auto(Backend::Claude, "claude-fable-5"));
        assert!(p.nie_auto(Backend::Claude, "claude-fable-5-2"));
        assert!(!p.nie_auto(Backend::Claude, sonnet));
        assert!(!p.nie_auto(Backend::Codex, "claude-fable-5-1"));
    }

    #[test]
    fn startwerte_weichen_nicht_von_der_spec_ab() {
        // Der Beispielblock der Spec ist der Quelltext von config/router.v1.json.
        let spec = include_str!("../../../../docs/router-spec.md");
        let beginn = spec.find("### Startwerte").unwrap();
        let rest = &spec[beginn..];
        let von = rest.find("```json\n").unwrap() + "```json\n".len();
        let bis = von + rest[von..].find("\n```").unwrap();
        let aus_spec: Value = serde_json::from_str(&rest[von..bis]).unwrap();
        assert_eq!(aus_spec, standard_wert());
    }

    #[test]
    fn abfragen_stufe_von_und_stufe_nach_name_und_leiter() {
        let p = Politik::standard().unwrap();
        assert_eq!(p.stufe_von(Backend::Claude, "claude-haiku-5-5"), Some(1));
        assert_eq!(p.stufe_von(Backend::Codex, "gpt-6.1-sol"), Some(2));
        assert_eq!(p.stufe_von(Backend::Claude, "claude-opus-5-5"), Some(3));
        assert_eq!(p.stufe_von(Backend::Claude, "claude-fable-5-1"), Some(4));
        // Backend und Modell zusammen: derselbe Name unter anderem Backend zaehlt nicht.
        assert_eq!(p.stufe_von(Backend::Codex, "claude-opus-5-5"), None);
        assert_eq!(p.stufe_von(Backend::Claude, "unbekannt"), None);
        assert_eq!(p.stufe_nach_name("light"), Some(1));
        assert_eq!(p.stufe_nach_name("frontier"), Some(4));
        assert_eq!(p.stufe_nach_name("Light"), None);
        assert!(p.leiter(LeiterRolle::Plan, "small").is_some());
        assert!(p.leiter(LeiterRolle::Plan, "routine").is_none());
        assert!(p.leiter(LeiterRolle::Review, "large").is_none());
    }

    #[test]
    fn eintrags_id_hat_das_format_von_rolle_parsen() {
        let p = Politik::standard().unwrap();
        for rolle in LeiterRolle::ALLE {
            for klasse in rolle.klassen() {
                for e in &p.leiter(rolle, klasse).unwrap().eintraege {
                    let r = Rolle::parsen(&e.id()).unwrap();
                    assert_eq!(r.backend, e.backend);
                    assert_eq!(r.modell.as_deref(), Some(e.model.as_str()));
                    assert_eq!(r.effort, e.effort);
                }
            }
        }
        let opus = &p.leiter(LeiterRolle::Plan, "large").unwrap().eintraege[0];
        assert_eq!(opus.id(), "claude:claude-opus-5-5@high");
    }

    // --- Override ---------------------------------------------------------

    #[test]
    fn override_ersetzt_die_politik_vollstaendig() {
        let standard = Politik::standard().unwrap();
        let mut wert = standard_wert();
        setze(&mut wert, "/ladders/plan/small/start_tier", json!(1));
        setze(&mut wert, "/measurement/min_samples", json!(9));
        let p = laden_wert(&wert).unwrap();
        assert_eq!(p.quelle(), PolitikQuelle::Override);
        assert_ne!(p.sha256(), standard.sha256());
        assert_eq!(p.leiter(LeiterRolle::Plan, "small").unwrap().start_tier, 1);
        assert_eq!(p.messung().min_samples, 9);
        // Nichts wird gemischt: der Standardwert ist weg.
        assert_ne!(p, standard);
    }

    /// Startwerte als Text, `"min_samples": 5` durch `ersatz` ersetzt.
    fn text_mit_min_samples(ersatz: &str) -> String {
        let text = serde_json::to_string(&standard_wert()).unwrap();
        let alt = format!(
            "\"min_samples\":{}",
            standard_wert()["measurement"]["min_samples"]
        );
        assert!(text.contains(&alt), "{alt}");
        text.replace(&alt, &format!("\"min_samples\":{ersatz}"))
    }

    #[test]
    fn ganzzahlige_gleitkommaschreibweise_gilt_wie_im_schema() {
        let standard = Politik::standard().unwrap();
        let soll = standard.messung().min_samples;
        let ersatz = [
            format!("{soll}.0"),
            format!("{soll}e0"),
            format!("{soll}.00"),
        ];
        for schreibweise in ersatz {
            let p = Politik::laden(&text_mit_min_samples(&schreibweise))
                .unwrap_or_else(|f| panic!("{schreibweise}: {f}"));
            assert_eq!(p.messung().min_samples, soll, "{schreibweise}");
            // Gleicher Wert, gleicher Hash, wie die Ganzzahl.
            assert_eq!(p.sha256(), standard.sha256(), "{schreibweise}");
        }
        // Echte Bruchwerte scheitern weiter am Schema.
        for bruch in ["5.5", "4.9999", "1e-1"] {
            let fehler = Politik::laden(&text_mit_min_samples(bruch)).unwrap_err();
            assert!(fehler.contains("verletzt das Schema"), "{bruch}: {fehler}");
        }
    }

    #[test]
    fn gerundete_gleitkommawerte_werden_nicht_als_ganzzahl_durchgewunken() {
        // Die f64-Rundung macht diese Werte ganzzahlig und im sicheren Bereich;
        // exakt gelesen sind sie es nicht.
        for zahl in [
            "1000.00000000000001",
            "5.000000000000000001",
            "4.9999999999999999999",
            "1e-400",
            "9007199254740993.0",
            "9007199254740992.5",
            "9007199254740993e0",
            "90071992547409.93e2",
            "1e17",
            "18446744073709551616",
        ] {
            let fehler = Politik::laden(&text_mit_min_samples(zahl)).unwrap_err();
            assert!(fehler.contains("nicht verlustfrei"), "{zahl}: {fehler}");
            assert!(!fehler.contains(zahl), "{zahl}: Wert in der Meldung");
        }
        // Gleicher Fall an einem Feld mit grossem Wertebereich (repo_bytes).
        let text = serde_json::to_string(&standard_wert()).unwrap();
        assert!(text.contains("\"repo_bytes\":2097152"));
        let text = text.replace(
            "\"repo_bytes\":2097152",
            "\"repo_bytes\":9007199254740993.0",
        );
        assert!(
            Politik::laden(&text)
                .unwrap_err()
                .contains("nicht verlustfrei")
        );
        // Exakt ganzzahlige Schreibweisen bleiben gueltig, auch mit Exponent
        // und Nullen an den Raendern.
        let soll = Politik::standard().unwrap().messung().min_samples;
        assert_eq!(soll, 5);
        for zahl in ["5.0", "5e0", "0.5e1", "50e-1", "0.05E2", "500.00e-2"] {
            let p = Politik::laden(&text_mit_min_samples(zahl))
                .unwrap_or_else(|f| panic!("{zahl}: {f}"));
            assert_eq!(p.messung().min_samples, soll, "{zahl}");
        }
        // Nullmantisse mit riesigem Exponenten ist exakt 0 und bleibt zulaessig;
        // eine Mantisse ungleich 0 mit solchem Exponenten wird abgelehnt.
        for zahl in [
            "0e9223372036854775808",
            "0.0E-9223372036854775809",
            "-0e99999999999999999999",
        ] {
            assert!(
                zahlen_exakt_pruefen(&text_mit_min_samples(zahl)).is_ok(),
                "{zahl}"
            );
        }
        for zahl in ["1e9223372036854775808", "1e-9223372036854775809"] {
            let fehler = zahlen_exakt_pruefen(&text_mit_min_samples(zahl)).unwrap_err();
            assert!(fehler.contains("nicht verlustfrei"), "{zahl}: {fehler}");
        }
        // Zeichenketten mit Ziffern und Anfuehrungszeichen stoeren den Scan nicht.
        let mut wert = standard_wert();
        wert["note"] = json!("a \\\" 1.00000000000000001 b");
        assert!(zahlen_exakt_pruefen(&wert.to_string()).is_ok());
    }

    #[test]
    fn gleicher_text_als_override_hat_gleichen_hash_aber_andere_quelle() {
        let standard = Politik::standard().unwrap();
        let override_ = Politik::laden(konfig::router_eingebettet()).unwrap();
        assert_eq!(override_.sha256(), standard.sha256());
        assert_eq!(override_.quelle(), PolitikQuelle::Override);
        assert_eq!(standard.quelle(), PolitikQuelle::Eingebettet);
        assert_eq!(standard.sha256().len(), 64);
        assert!(standard.sha256().bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn hash_haengt_nicht_von_schluesselreihenfolge_und_leerraum_ab() {
        let standard = Politik::standard().unwrap();
        let wert = standard_wert();
        // Kompakt statt eingerueckt, umgekehrte Schluesselreihenfolge im Text.
        let Value::Object(objekt) = &wert else {
            panic!("kein Objekt")
        };
        let teile: Vec<String> = objekt
            .iter()
            .rev()
            .map(|(k, v)| format!("{}:{}", serde_json::to_string(k).unwrap(), v))
            .collect();
        let text = format!("{{{}}}", teile.join(","));
        assert_eq!(Politik::laden(&text).unwrap().sha256(), standard.sha256());
    }

    #[test]
    fn eintraege_sind_nach_rang_geordnet_unabhaengig_von_der_dateireihenfolge() {
        let standard = Politik::standard().unwrap();
        let mut wert = standard_wert();
        wert["ladders"]["review"]["routine"]["entries"]
            .as_array_mut()
            .unwrap()
            .reverse();
        wert["tiers"].as_array_mut().unwrap().reverse();
        let p = laden_wert(&wert).unwrap();
        for rolle in LeiterRolle::ALLE {
            for klasse in rolle.klassen() {
                assert_eq!(p.leiter(rolle, klasse), standard.leiter(rolle, klasse));
            }
        }
        assert_eq!(p.stufen(), standard.stufen());
    }

    // --- Pruefungen C1 bis C7 ---------------------------------------------

    fn muss_scheitern(regel: &str, aendern: impl FnOnce(&mut Value)) {
        let fehler = mit(aendern).expect_err(regel);
        assert!(
            fehler.starts_with("router.v1.json: Regel "),
            "{regel}: {fehler}"
        );
        assert!(
            fehler.starts_with(&format!("router.v1.json: Regel {regel},")),
            "{regel}: {fehler}"
        );
    }

    fn muss_gelingen(was: &str, aendern: impl FnOnce(&mut Value)) {
        if let Err(fehler) = mit(aendern) {
            panic!("{was}: {fehler}");
        }
    }

    #[test]
    fn c1_tiers_lueckenlos_und_eindeutig() {
        muss_gelingen("Reihenfolge frei", |w| {
            w["tiers"].as_array_mut().unwrap().reverse();
        });
        muss_gelingen("ungenutzte Stufe 5", |w| {
            haenge_an(w, "/tiers", json!({"tier": 5, "name": "ultra"}));
        });
        // Luecke: 1, 2, 3, 5.
        muss_scheitern("C1", |w| setze(w, "/tiers/3/tier", json!(5)));
        // Beginnt nicht bei 1: 2, 3, 4, 5.
        muss_scheitern("C1", |w| {
            for (i, n) in (2..=5).enumerate() {
                w["tiers"][i]["tier"] = json!(n);
            }
        });
        // Doppelter Wert.
        muss_scheitern("C1", |w| setze(w, "/tiers/1/tier", json!(1)));
        // Doppelter Name.
        muss_scheitern("C1", |w| setze(w, "/tiers/1/name", json!("light")));
    }

    #[test]
    fn c2_eintrag_hat_stufe_aus_tiers() {
        // Stufe 5 ist deklariert und darf benutzt werden (Leiter bleibt lueckenlos: 3..5).
        muss_gelingen("Stufe deklariert", |w| {
            haenge_an(w, "/tiers", json!({"tier": 5, "name": "ultra"}));
            haenge_an(
                w,
                "/ladders/plan/large/entries",
                eintrag(5, "claude", "claude-fable-6", json!(null), false, 4),
            );
        });
        // Stufe 5 ist nicht deklariert.
        muss_scheitern("C2", |w| {
            haenge_an(
                w,
                "/ladders/plan/large/entries",
                eintrag(5, "claude", "claude-fable-6", json!(null), false, 4),
            );
        });
    }

    #[test]
    fn c3_leiter_eindeutig_lueckenlos_mit_start_tier() {
        muss_gelingen("Eintraege umgeordnet", |w| {
            w["ladders"]["plan"]["small"]["entries"]
                .as_array_mut()
                .unwrap()
                .reverse();
        });
        muss_gelingen("start_tier an der oberen Grenze", |w| {
            setze(w, "/ladders/implement/hard/start_tier", json!(4));
        });
        muss_gelingen("start_tier an der unteren Grenze", |w| {
            setze(w, "/ladders/implement/hard/start_tier", json!(2));
        });
        muss_gelingen("derselbe Rang in verschiedenen Leitern", |w| {
            setze(w, "/ladders/plan/large/entries/0/rank", json!(1));
        });
        // Doppeltes (backend, model), auch mit anderem Effort und Rang.
        muss_scheitern("C3", |w| {
            haenge_an(
                w,
                "/ladders/plan/small/entries",
                eintrag(2, "claude", "claude-sonnet-5-5", json!("low"), true, 9),
            );
        });
        // Doppelter Rang.
        muss_scheitern("C3", |w| {
            setze(w, "/ladders/plan/small/entries/1/rank", json!(1));
        });
        // Stufenluecke in der Leiter: plan.large hat 2, 3, 4; Stufe 3 faellt weg.
        muss_scheitern("C3", |w| entferne(w, "/ladders/plan/large/entries/0"));
        // start_tier nicht in der Leiter: plan.large reicht von 2 bis 4.
        muss_scheitern("C3", |w| {
            setze(w, "/ladders/plan/large/start_tier", json!(1));
        });
        muss_scheitern("C3", |w| {
            setze(w, "/ladders/implement/routine/start_tier", json!(3));
        });
    }

    #[test]
    fn c4_gleiches_modell_hat_ueberall_dieselbe_stufe() {
        muss_gelingen("gleiche Stufe in anderer Leiter", |w| {
            haenge_an(
                w,
                "/ladders/plan/large/entries",
                eintrag(2, "claude", "claude-sonnet-5-5", json!("high"), true, 9),
            );
        });
        muss_gelingen("gleicher Name, anderes Backend, andere Stufe", |w| {
            haenge_an(
                w,
                "/ladders/plan/large/entries",
                eintrag(2, "kimi", "claude-opus-5-5", json!(null), true, 9),
            );
        });
        // Sonnet in plan.large auf Stufe 3 statt 2 (Leiter bleibt lueckenlos).
        muss_scheitern("C4", |w| {
            haenge_an(
                w,
                "/ladders/plan/large/entries",
                eintrag(3, "claude", "claude-sonnet-5-5", json!(null), true, 9),
            );
        });
    }

    #[test]
    fn c5_effort_passt_zum_backend() {
        muss_gelingen("claude@max", |w| {
            setze(w, "/ladders/plan/small/entries/0/effort", json!("max"));
        });
        muss_gelingen("codex@xhigh", |w| {
            setze(w, "/ladders/plan/large/entries/1/effort", json!("xhigh"));
        });
        muss_gelingen("local@high", |w| {
            haenge_an(
                w,
                "/ladders/implement/routine/entries",
                eintrag(1, "local", "qwen3", json!("high"), false, 9),
            );
        });
        muss_scheitern("C5", |w| {
            setze(w, "/ladders/plan/small/entries/1/effort", json!("low"));
        });
        muss_scheitern("C5", |w| {
            setze(w, "/ladders/plan/large/entries/1/effort", json!("max"));
        });
        muss_scheitern("C5", |w| {
            haenge_an(
                w,
                "/ladders/implement/routine/entries",
                eintrag(1, "local", "qwen3", json!("xhigh"), false, 9),
            );
        });
        muss_scheitern("C5", |w| {
            haenge_an(
                w,
                "/ladders/implement/routine/entries",
                eintrag(1, "kimi", "kimi-k3", json!("low"), true, 9),
            );
        });
    }

    #[test]
    fn c6_rollenangabe_ist_parsbar() {
        // Doppelpunkt im Modell ist erlaubt (wie `qwen3:8b`).
        muss_gelingen("Modell mit Doppelpunkt", |w| {
            haenge_an(
                w,
                "/ladders/implement/routine/entries",
                eintrag(1, "local", "qwen3:8b", json!(null), false, 9),
            );
        });
        // NUL besteht das Schema, nicht aber Rolle::parsen.
        muss_scheitern("C6", |w| {
            haenge_an(
                w,
                "/ladders/implement/routine/entries",
                eintrag(1, "local", "qwen3\u{0}8b", json!(null), false, 9),
            );
        });
        // `@` im Modell erzeugt einen Effort-Rest, den Rolle::parsen ablehnt.
        muss_scheitern("C6", |w| {
            haenge_an(
                w,
                "/ladders/implement/routine/entries",
                eintrag(1, "local", "qwen3@8b", json!(null), false, 9),
            );
        });
        // `@` mit gueltigem Effort: Rolle::parsen gelingt, bindet aber Modell
        // `claude-fable-5-1` mit Effort `high` statt des Eintrags (Roundtrip),
        // und never_auto (C7) trifft den Rohnamen nicht.
        muss_scheitern("C6", |w| {
            haenge_an(
                w,
                "/ladders/implement/routine/entries",
                eintrag(1, "claude", "claude-fable-5-1@high", json!(null), true, 9),
            );
        });
        // Gleiche ID `claude:claude-sonnet-5-5@high` wie Modell + Effort high.
        muss_scheitern("C6", |w| {
            haenge_an(
                w,
                "/ladders/plan/large/entries",
                eintrag(2, "claude", "claude-sonnet-5-5@high", json!(null), true, 9),
            );
        });
    }

    #[test]
    fn c7_never_auto_und_lokal_sind_nicht_auto() {
        muss_gelingen("never_auto ohne Treffer", |w| {
            haenge_an(w, "/never_auto", json!("kimi"));
        });
        muss_gelingen("never_auto trifft ein auto-false-Modell", |w| {
            haenge_an(w, "/never_auto", json!("codex:gpt-nicht-in-der-politik"));
        });
        muss_gelingen("lokal mit auto false", |w| {
            haenge_an(
                w,
                "/ladders/implement/routine/entries",
                eintrag(1, "local", "qwen3", json!(null), false, 9),
            );
        });
        // Modellgenau.
        muss_scheitern("C7", |w| {
            haenge_an(w, "/never_auto", json!("claude:claude-haiku-5-5"));
        });
        // Ganzes Backend.
        muss_scheitern("C7", |w| haenge_an(w, "/never_auto", json!("codex")));
        // Lokal mit auto true, auch wenn never_auto `local` nicht nennt.
        muss_scheitern("C7", |w| {
            setze(w, "/never_auto", json!(["claude:claude-fable-5-1"]));
            haenge_an(
                w,
                "/ladders/implement/routine/entries",
                eintrag(1, "local", "qwen3", json!(null), true, 9),
            );
        });
        // Fable auf auto true.
        muss_scheitern("C7", |w| {
            setze(w, "/ladders/plan/large/entries/2/auto", json!(true));
        });
    }

    #[test]
    fn regelfehler_nennen_keine_modellnamen_aus_der_datei() {
        let fehler = mit(|w| {
            haenge_an(
                w,
                "/ladders/implement/routine/entries",
                eintrag(1, "local", "GEHEIM-4711", json!(null), true, 9),
            );
        })
        .unwrap_err();
        assert!(fehler.contains("Regel C7"), "{fehler}");
        assert!(!fehler.contains("GEHEIM-4711"), "{fehler}");
        let fehler = mit(|w| {
            haenge_an(
                w,
                "/ladders/plan/small/entries",
                eintrag(2, "claude", "claude-sonnet-5-5", json!("low"), true, 9),
            );
        })
        .unwrap_err();
        assert!(fehler.contains("Regel C3"), "{fehler}");
        assert!(!fehler.contains("claude-sonnet"), "{fehler}");
    }
}
