//! Entscheidungsverfahren (`waehle`, `erklaeren`, `plan_merkmale`) und Filterlogik.

use std::collections::{BTreeMap, BTreeSet};

use kalnor_ledger::preise::{PreisTabelle, TokenZaehler, listenpreis};
use kalnor_protocol::Wert;
use kalnor_protocol::ereignis::{FehlerKlasse, Grundlage};
use serde_json::{Value, json};

use crate::anbieter::Abrechnung;
use crate::backend::Backend;
use crate::kette::plan::Plan;
use crate::kette::rollen::Rolle;
use crate::konfig;

use super::*;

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

pub(super) struct Klasse {
    pub(super) name: &'static str,
    pub(super) quelle: &'static str,
    pub(super) merkmal: Option<&'static str>,
}

/// Bestimmt die Aufgabenklasse nach Spec, Abschnitt "Aufgabenklasse".
pub(super) fn klasse_bestimmen(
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
pub(super) fn preis_provider(backend: Backend) -> Option<&'static str> {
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
pub(super) fn statische_schaetzung(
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
pub(super) struct Quelle {
    pub(super) backend: Backend,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) tier: Option<u8>,
    pub(super) rank: Option<u32>,
    pub(super) auto: Option<bool>,
}

/// Baut einen Kandidaten mit Messwert und Schaetzungen (noch ungefiltert).
pub(super) fn kandidat_bauen(
    p: &Politik,
    k: &Kontext<'_>,
    rolle: LeiterRolle,
    q: Quelle,
) -> Kandidat {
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
pub(super) fn eintrag_kandidat(
    p: &Politik,
    k: &Kontext<'_>,
    rolle: LeiterRolle,
    e: &Eintrag,
) -> Kandidat {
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
pub(super) fn pin_kandidat(
    p: &Politik,
    k: &Kontext<'_>,
    rolle: LeiterRolle,
    pin: &Rolle,
) -> Kandidat {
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
pub(super) fn ueber_budget(budget: Option<u64>, ausgaben: u64, schaetzung: Option<u64>) -> bool {
    let Some(budget) = budget else {
        return false;
    };
    match schaetzung.and_then(|s| ausgaben.checked_add(s)) {
        Some(summe) => summe > budget,
        None => true,
    }
}

/// `true`, wenn `ausgaben + a + b` das Budget haelt; unbekannt oder Ueberlauf haelt nie.
pub(super) fn haelt_budget(
    budget: Option<u64>,
    ausgaben: u64,
    a: Option<u64>,
    b: Option<u64>,
) -> bool {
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
pub(super) enum Art {
    Initial,
    PlanRetry,
    Eskalation,
    Wiederholung,
    Ausweichen,
}

/// Der feste Reviewer (Pin) mit bekannter oder unbekannter Stufe.
pub(super) struct ReviewerPin {
    pub(super) backend: Backend,
    pub(super) tier: Option<u8>,
    pub(super) familie: Option<&'static str>,
}

/// Der Umsetzer, gegen den ein Reviewer geprueft wird.
#[derive(Debug, Clone, Copy)]
pub(super) struct UmsetzerInfo {
    pub(super) backend: Backend,
    pub(super) tier: Option<u8>,
    pub(super) familie: Option<&'static str>,
}

/// Wie ein Kandidat geprueft wird.
pub(super) struct Modus<'a> {
    pub(super) schritt: RouterSchritt,
    pub(super) art: Art,
    pub(super) vorher: Option<&'a Wahl>,
    /// Umsetzer, gegen den ein Reviewer geprueft wird.
    pub(super) umsetzer: Option<UmsetzerInfo>,
    /// Filter 11c: nur Kandidaten mit groesserem Kontext als `vorher`.
    pub(super) groesserer_kontext: bool,
    /// Pin-Filter statt Leiterfilter.
    pub(super) pin: bool,
    /// Hoechste Filternummer, die geprueft wird.
    pub(super) bis: u8,
}

pub(super) struct Lauf<'a> {
    pub(super) p: &'a Politik,
    pub(super) k: &'a Kontext<'a>,
    /// `start_tier` der Review-Leiter der Arbeitsklasse (0 beim Planer, ungenutzt).
    pub(super) review_start: u8,
    pub(super) review_pin: Option<ReviewerPin>,
    /// Review-Leiter der Arbeitsklasse als Kandidaten (nur Umsetzer und Reparatur
    /// mit geroutetem Reviewer).
    pub(super) reviewer: Vec<Kandidat>,
    /// Der Reviewer-Pin als Kandidat (nur Umsetzer und Reparatur).
    pub(super) reviewer_pin: Option<Kandidat>,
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

pub(super) struct Ausgang {
    pub(super) ergebnis: Ergebnis,
    pub(super) rueckfall: Option<&'static str>,
    pub(super) ursache: Option<&'static str>,
    pub(super) grundlage: Option<Grundlage>,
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
pub(super) fn beste_in_stufe(kandidaten: &[Kandidat], stufe: u8) -> Option<(&Kandidat, Grundlage)> {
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
pub(super) fn grund_der_zielstufe(kandidaten: &[Kandidat], ziel: Option<u16>) -> &'static str {
    ziel.and_then(|z| kandidaten.iter().find(|c| c.tier.map(u16::from) == Some(z)))
        .map_or("top_tier", |c| c.gefiltert.unwrap_or("no_candidate"))
}

pub(super) fn waehle_aus_leiter(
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

pub(super) fn anfrage_pruefen(a: &Anfrage) -> Result<(), String> {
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
pub(super) fn wahl_pruefen(p: &Politik, w: &Wahl, name: &str) -> Result<(), String> {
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

pub(super) fn kontext_pruefen(k: &Kontext<'_>) -> Result<(), String> {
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
pub(super) fn wahl_von(e: &Entscheidung) -> Option<Wahl> {
    match &e.ergebnis {
        Ergebnis::Gewaehlt(w) => Some(w.clone()),
        Ergebnis::Gepinnt(_) | Ergebnis::Blockiert(_) => None,
    }
}

/// Fuehrt eine Anfrage aus, haengt ihr JSON an und liefert die Wahl, wenn sie `chosen` ist.
pub(super) fn szenario(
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

pub(super) fn anfrage(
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
