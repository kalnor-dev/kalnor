//! Laden, JSON-Schema-Validierung und Regelpruefung der Router-Politik.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use kalnor_protocol::kanonisch::hash_wert;
use serde::Deserialize;
use serde_json::Value;

use crate::backend::Backend;
use crate::effort;
use crate::kette::rollen::Rolle;

use super::*;

// ---------------------------------------------------------------------------
// Laden

#[derive(Deserialize)]
pub(super) struct RohEintrag {
    pub(super) tier: u8,
    pub(super) backend: String,
    pub(super) model: String,
    pub(super) effort: Option<String>,
    pub(super) auto: bool,
    pub(super) rank: u32,
    pub(super) source: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct RohLeiter {
    pub(super) start_tier: u8,
    pub(super) entries: Vec<RohEintrag>,
}

#[derive(Deserialize)]
pub(super) struct RohQuota {
    pub(super) block_status: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct RohRegel {
    pub(super) then: String,
    pub(super) cooldown_ms: Option<u64>,
}

#[derive(Deserialize)]
pub(super) struct RohFailover {
    pub(super) max_sidesteps: u64,
    pub(super) max_wait_ms: u64,
    pub(super) rules: BTreeMap<String, RohRegel>,
}

#[derive(Deserialize)]
pub(super) struct Roh {
    #[serde(default)]
    pub(super) default_backend: Option<String>,
    pub(super) tiers: Vec<Stufe>,
    pub(super) task_classes: Aufgabenklassen,
    pub(super) ladders: BTreeMap<String, BTreeMap<String, RohLeiter>>,
    pub(super) never_auto: Vec<String>,
    pub(super) quota: RohQuota,
    pub(super) measurement: Messung,
    pub(super) static_estimate_tokens: Schaetzprofil,
    #[serde(default)]
    pub(super) failover: Option<RohFailover>,
}

pub(super) fn validierer() -> Result<&'static jsonschema::Validator, String> {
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
pub(super) fn ganzzahlen_normalisieren(wert: &mut Value) {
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
pub(super) fn zahlen_exakt_pruefen(text: &str) -> Result<(), String> {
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

pub(super) fn parsen(text: &str, quelle: PolitikQuelle) -> Result<Politik, String> {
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

pub(super) fn leiter_bauen(
    rolle: LeiterRolle,
    klasse: &str,
    roh: RohLeiter,
) -> Result<Leiter, String> {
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
pub(super) fn ort(rolle: LeiterRolle, klasse_index: usize) -> String {
    format!("ladders.{}.{}", rolle.name(), rolle.klassen()[klasse_index])
}

pub(super) fn alle_leitern(leitern: &[[Leiter; 2]; 3]) -> impl Iterator<Item = (String, &Leiter)> {
    LeiterRolle::ALLE
        .into_iter()
        .flat_map(move |rolle| (0..2).map(move |k| (ort(rolle, k), &leitern[rolle.index()][k])))
}

pub(super) fn regeln_pruefen(
    tiers: &[Stufe],
    leitern: &[[Leiter; 2]; 3],
    never_auto: &[String],
) -> Result<(), String> {
    let fehler = |regel: &str, ort: &str, text: String| -> Result<(), String> {
        Err(format!("router.v1.json: Regel {regel}, {ort}: {text}"))
    };

    let werte = pruefe_c1_tiers(tiers, fehler)?;
    pruefe_c2_stufen_bekannt(leitern, &werte, fehler)?;
    pruefe_c3_leitern(leitern, fehler)?;
    pruefe_c4_einheitliche_stufe(leitern, fehler)?;
    pruefe_c5_effort(leitern, fehler)?;
    pruefe_c6_rollen_roundtrip(leitern, fehler)?;
    pruefe_c7_auto(leitern, never_auto, fehler)
}

fn pruefe_c1_tiers(
    tiers: &[Stufe],
    fehler: impl Fn(&str, &str, String) -> Result<(), String>,
) -> Result<BTreeSet<u8>, String> {
    let werte: BTreeSet<u8> = tiers.iter().map(|s| s.tier).collect();
    if werte.len() != tiers.len() {
        fehler("C1", "tiers", "eine Stufe kommt doppelt vor".to_owned())?;
    }
    if let Some(luecke) =
        (1..=tiers.len()).find(|n| u8::try_from(*n).is_ok_and(|n| !werte.contains(&n)))
    {
        fehler(
            "C1",
            "tiers",
            format!("die Stufen müssen lückenlos bei 1 beginnen, Stufe {luecke} fehlt"),
        )?;
    }
    let namen: BTreeSet<&str> = tiers.iter().map(|s| s.name.as_str()).collect();
    if namen.len() != tiers.len() {
        fehler("C1", "tiers", "ein Stufenname kommt doppelt vor".to_owned())?;
    }
    Ok(werte)
}

fn pruefe_c2_stufen_bekannt(
    leitern: &[[Leiter; 2]; 3],
    werte: &BTreeSet<u8>,
    fehler: impl Fn(&str, &str, String) -> Result<(), String>,
) -> Result<(), String> {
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
    Ok(())
}

fn pruefe_c3_leitern(
    leitern: &[[Leiter; 2]; 3],
    fehler: impl Fn(&str, &str, String) -> Result<(), String>,
) -> Result<(), String> {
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
    Ok(())
}

fn pruefe_c4_einheitliche_stufe(
    leitern: &[[Leiter; 2]; 3],
    fehler: impl Fn(&str, &str, String) -> Result<(), String>,
) -> Result<(), String> {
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
    Ok(())
}

fn pruefe_c5_effort(
    leitern: &[[Leiter; 2]; 3],
    fehler: impl Fn(&str, &str, String) -> Result<(), String>,
) -> Result<(), String> {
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
    Ok(())
}

fn pruefe_c6_rollen_roundtrip(
    leitern: &[[Leiter; 2]; 3],
    fehler: impl Fn(&str, &str, String) -> Result<(), String>,
) -> Result<(), String> {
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
    Ok(())
}

fn pruefe_c7_auto(
    leitern: &[[Leiter; 2]; 3],
    never_auto: &[String],
    fehler: impl Fn(&str, &str, String) -> Result<(), String>,
) -> Result<(), String> {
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
