//! Der Ketten-Supervisor (`kalnor chain run`): ein eigener Lauf mit Backend
//! `chain`, der Planen, Umsetzen, Pruefen, Review und die eine Reparatur als
//! `kalnor run`-Kindprozesse mit Schrittfreigabe steuert (Spec "Planen" bis
//! "Budget und Grenzen", Uebergangstabelle).
//!
//! Aufbau: [`ausfuehren`] reserviert den Arbeitsordner, legt Owner-Datei und
//! Ledger-Lauf an und ruft den Ablauf ([`Kette::lauf`]). Jedes Ende fuehrt durch
//! [`Kette::abschliessen`]: Aufraeumen bestaetigen, `run_finished`, Reservierung nur
//! mit [`AufraeumNachweis`] freigeben.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kalnor_arbeitskopie::{Arbeitskopie, ArbeitskopieFehler, KandidatStand, workcopy_id_neu};
use kalnor_lebenszyklus::Ablaeufe;
use kalnor_ledger::preise::PreisTabelle;
use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protokoll::ereignis::{
    AuftragEingereicht, KetteBereit, KetteGestartet, KettePlanAbgelehnt, KettePlanAngenommen,
    KetteSchrittBeendet, KetteSchrittGestartet, KetteSchrittZurueckgesetzt, KetteWartet,
    KettenAusgang, KettenRolle, KettenRouter, KettenSchritt, KettenUrteil, LaufBeendet,
    LaufEndStatus, LaufGestartet, PruefErgebnis as PruefErgebnisEreignis, ReviewAufgezeichnet,
};
use kalnor_protokoll::kanonisch::hash_wert;
use kalnor_protokoll::{FehlerKlasse, LaufFehler, NeuesEreignis, Payload, RunId, Wert, ZugriffArt};
use kalnor_runner::Abbruch;
use serde_json::json;

use super::dateien::{
    Owner, abbruch_angefordert, ketten_verzeichnis, ordner_anlegen, plan_datei_schreiben,
    plan_freigabe_lesen, zufall_hex,
};
use super::diffblock;
use super::pfadregel::plan_pfad_pruefen;
use super::plan::{Plan, plan_aus_json, plan_pruefen};
use super::prompts;
use super::pruefung::{
    PruefFehler, PruefGrenzen, PruefUmgebung, Pruefdefinition, pruefung_ausfuehren,
};
use super::reservierung::{
    AufraeumNachweis, Reservierung, ReservierungFehler, freigeben, reservieren,
};
use super::review::{
    Akteur, Entscheidung, HostBefund, HostTeil, ModellReview, PruefRef, Urteil,
    modell_review_lesen, modell_review_pruefen, review_dokument, urteil,
};
use super::rollen::{Belegung, Rolle, Rollen, Ueberschreibung, pins_pruefen};
use super::router::{
    Anfrage, Anlass, Ausfall, Ausgaben, Ausweichregel, Entscheidung as RouterEntscheidung,
    Ergebnis as RouterErgebnis, KontingentQuelle, Merkmale, MessQuelle, PolitikQuelle,
    RouterSchritt, Sperre, Wahl, kostenart, plan_merkmale, waehle,
};
use super::router_kontext::{self, KettenKontext, grund_text};
use super::schritt::{self, Ende, Grenzen, Kosten, Umgebung};
use super::stand::{self, SchrittPfadFehler, StandFehler};
use super::wellen::{
    self, TicketWellenStatus, Welle, WellenFehler, WellenPlan, WellenWorktreeWache, WellenZustand,
};
use crate::backend::Backend;
use crate::befehle::Daten;
use crate::fehler::Fehler;
use crate::git_worktree::{GitWorktree, erkenne_git_repo};
use crate::konfig;

/// Lease-Dauer der Kette.
const LEASE_MS: u64 = 60_000;
/// Lease-Epoche einer frischen Kette (die erste Lease eines neuen Laufs).
const LEASE_EPOCHE: u64 = 1;
/// Hoechstzahl der Pfade im Ereignis `chain_ready`.
const MAX_PFADE_EREIGNIS: usize = 1000;
/// Hoechstzahl der entfernten ignorierten Eintraege im Ereignis.
const MAX_IGNORIERTE_EREIGNIS: usize = 100;
/// Standard: Schrittlaeufe je Kette.
pub const MAX_STEPS_STANDARD: u64 = 6;
/// Standard: deterministische Pre-Review-CheckFix-Versuche bei roten Checks im `full`-Profil.
pub const MAX_CHECK_FIXES_STANDARD: u64 = 2;
/// Obergrenze fuer `max_check_fixes`.
pub const MAX_CHECK_FIXES_LIMIT: u64 = 5;
/// Standard: Kettenzeit in Sekunden.
pub const TIMEOUT_STANDARD: u64 = 3600;

/// Optionen von `kalnor chain run`.
#[derive(Debug, Clone)]
pub struct Optionen {
    /// Arbeitsordner.
    pub cwd: PathBuf,
    /// Vertraulichkeitsklasse (`local`, `subscription`, `external`).
    pub klasse: String,
    /// Aufruf-Ueberschreibung der Rollen.
    pub rollen: Ueberschreibung,
    /// `--plan-effort`, `--implement-effort`, `--review-effort` (wirken auf die
    /// aufgeloeste Rolle, auch auf die aus `chains.v1.json`).
    pub efforts: [Option<String>; 3],
    /// `write` oder `exec`.
    pub zugriff: String,
    /// Wiederholbare `--check-json`-Werte.
    pub check_json: Vec<String>,
    /// 0 oder 1.
    pub max_repairs: u64,
    /// Hoechstzahl gezielter Pre-Review-CheckFix-Runden bei roten Checks im `full`-Profil
    /// (Standard: [`MAX_CHECK_FIXES_STANDARD`] = 2).
    pub max_check_fixes: u64,
    /// Budget in Mikro-USD.
    pub budget_micro_usd: Option<u64>,
    /// Budget auf den API-Gegenwert in Mikro-USD (`--budget-equiv-usd`, nur `--route auto`).
    pub budget_equiv_micro_usd: Option<u64>,
    /// Hoechste zulaessige Stufe (`--max-tier`, nur `--route auto`).
    pub max_tier: Option<u8>,
    /// Freigegebene Eintraege fuer die Eskalation, exakt `(backend, model)`
    /// (`--allow-escalation`, nur `--route auto`).
    pub allow_escalation: Vec<(Backend, String)>,
    /// Rollenwahl: `auto` (Standard, Router) oder `fixed` (R21).
    pub route: Route,
    /// Ablaufprofil (`--profile`: `full` oder `fast`).
    pub profil: KettenProfil,
    /// Erlaubte Schreibpfade fuer `--profile fast` (`--write-path`).
    pub fast_write_paths: Vec<String>,
    /// Nach erfolgreichem Plan-Schritt zur Freigabe pausieren (`--pause-after-plan`).
    pub pause_after_plan: bool,
    /// Hoechstzahl Schrittlaeufe.
    pub max_steps: u64,
    /// Kettenzeit in Sekunden.
    pub timeout: u64,
    /// Der Auftrag.
    pub prompt: String,
}

/// Rollenwahl der Kette (`--route`, Router-Spec "Ausblick P4" und "Umsetzung P5").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Route {
    /// Feste Rollen aus `chains.v1.json` und den Aufrufangaben (R21).
    Fixed,
    /// Der Router waehlt je Schritt (`config/router.v1.json`), Standard seit P5.
    #[default]
    Auto,
}

impl Route {
    /// Parst `auto` oder `fixed`.
    pub fn parsen(text: &str) -> Result<Route, String> {
        match text {
            "fixed" => Ok(Route::Fixed),
            "auto" => Ok(Route::Auto),
            _ => Err(format!(
                "--route: ungültiger Wert {text:?} (erlaubt: auto, fixed)"
            )),
        }
    }
}

/// Ablaufprofil der Kette (`--profile`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum KettenProfil {
    /// Vollstaendiger Ablauf: Plan -> Umsetzung -> Pruefung -> Review (+ Reparatur).
    #[default]
    Full,
    /// Schneller Ablauf: Umsetzung -> Pruefung ohne Plan- und Review-LLM.
    Fast,
}

impl KettenProfil {
    /// Parst `full` oder `fast`.
    pub fn parsen(text: &str) -> Result<KettenProfil, String> {
        match text {
            "full" => Ok(KettenProfil::Full),
            "fast" => Ok(KettenProfil::Fast),
            _ => Err(format!(
                "--profile: ungültiger Wert {text:?} (erlaubt: full, fast)"
            )),
        }
    }
}

/// Entscheidung des deterministischen Pre-Review-Gates nach `pruefen()` im `full`-Profil.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreReviewGate {
    /// Checks sind gruen (oder Profil `fast`): regulaer weiter zum Review.
    WeiterZumReview,
    /// Rote Checks im `full`-Profil: gezielte `CheckFix`-Runde beim Implementer ohne
    /// Reviewer-LLM-Aufruf.
    CheckFix { versuch: u64 },
    /// Rote Checks bleiben nach allen `max_check_fixes`-Versuchen rot: klares Scheitern
    /// (`changes_remaining`) ohne unnoetigen Reviewer-LLM-Aufruf.
    Erschoepft,
}

/// Reine Entscheidungsfunktion fuer das deterministische Pre-Review-Gate:
/// - Im `fast`-Profil oder ohne rote Checks -> [`PreReviewGate::WeiterZumReview`].
/// - Bei roten Checks im `full`-Profil -> [`PreReviewGate::CheckFix`] solange
///   `check_fixes_bisher < max_check_fixes`, danach [`PreReviewGate::Erschoepft`].
#[must_use]
pub(crate) fn pre_review_gate(
    profil: KettenProfil,
    hat_rote_checks: bool,
    check_fixes_bisher: u64,
    max_check_fixes: u64,
) -> PreReviewGate {
    if profil != KettenProfil::Full || !hat_rote_checks {
        return PreReviewGate::WeiterZumReview;
    }
    if check_fixes_bisher < max_check_fixes {
        PreReviewGate::CheckFix {
            versuch: check_fixes_bisher + 1,
        }
    } else {
        PreReviewGate::Erschoepft
    }
}

/// Parst `--budget-usd` (Dezimalzahl mit hoechstens 6 Nachkommastellen) in Mikro-USD,
/// ohne Gleitkomma.
pub fn budget_parsen(text: &str) -> Result<u64, String> {
    betrag_parsen(text, "--budget-usd")
}

/// Parst `--budget-equiv-usd` wie [`budget_parsen`] (Budget auf den API-Gegenwert).
pub fn budget_equiv_parsen(text: &str) -> Result<u64, String> {
    betrag_parsen(text, "--budget-equiv-usd")
}

fn betrag_parsen(text: &str, flag: &str) -> Result<u64, String> {
    let fehler = || {
        format!(
            "{flag}: ungültiger Betrag {text:?} (erwartet eine Dezimalzahl in USD, \
             höchstens 6 Nachkommastellen)"
        )
    };
    let (ganz, rest) = match text.split_once('.') {
        Some((g, r)) => (g, r),
        None => (text, ""),
    };
    if ganz.is_empty() && rest.is_empty() {
        return Err(fehler());
    }
    if !ganz.bytes().all(|b| b.is_ascii_digit())
        || !rest.bytes().all(|b| b.is_ascii_digit())
        || rest.len() > 6
        || ganz.len() > 12
    {
        return Err(fehler());
    }
    let ganz_wert: u64 = if ganz.is_empty() {
        0
    } else {
        ganz.parse().map_err(|_| fehler())?
    };
    let mut nach = rest.to_owned();
    while nach.len() < 6 {
        nach.push('0');
    }
    let nach_wert: u64 = nach.parse().map_err(|_| fehler())?;
    ganz_wert
        .checked_mul(1_000_000)
        .and_then(|g| g.checked_add(nach_wert))
        .ok_or_else(fehler)
}

/// Ende einer Kette, wenn es nicht `chain_ready` ist (oder der Grund dafuer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KettenEnde {
    /// Endstatus `error`.
    Fehler(String),
    /// Endstatus `timeout` mit Grund (`chain_time`, `budget`, `unknown_cost`, `max_steps`).
    Timeout(&'static str, String),
    /// Endstatus `killed`.
    Abgebrochen,
}

/// Ausgang eines Kettenlaufs fuer die CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ausgang {
    /// Lauf-ID der Kette.
    pub run_id: String,
    /// Endstatus.
    pub status: LaufEndStatus,
    /// Urteil (`pass`, `pass_unchecked`, `changes_remaining`), wenn `chain_ready` erreicht wurde.
    pub urteil: Option<String>,
    /// Anzahl geaenderter Pfade bei `chain_ready`.
    pub geaenderte: usize,
    /// Detail des Endes.
    pub detail: String,
    /// Die Reservierung wurde freigegeben (sonst: `kalnor recover`).
    pub frei: bool,
}

/// Ergebnis von [`ausfuehren`].
#[derive(Debug)]
pub enum Ergebnis {
    /// Die Kette ist gelaufen (egal wie sie endete).
    Gelaufen(Ausgang),
    /// Der Arbeitsordner ist reserviert oder in Benutzung; nichts wurde angelegt.
    Abgelehnt(String),
}

fn bedienung(text: impl Into<String>) -> Fehler {
    Fehler::Bedienung(format!("chain run: {}", text.into()))
}

/// Fortschrittszeile auf stderr. Der Text enthaelt Modell-, Projekt- und
/// Pruefdefinitionstext (zum Beispiel Labels der Pruefbefehle): einzeilig filtern.
fn fortschritt_zeile(text: &str) -> String {
    format!("chain: {}", crate::terminal::terminal_sicher_zeile(text))
}

/// Testhaken (nur mit `debug_assertions`, im Release-Build wirkungslos): haelt den Supervisor an einer benannten Stelle an, damit Tests ihn
/// dort beenden oder den Stand veraendern koennen. Aktiv nur mit
/// `KALNOR_CHAIN_TEST_PAUSE=<Stelle>[,<Stelle>]` und `KALNOR_CHAIN_TEST_PAUSE_DIR`:
/// der Supervisor legt `<Stelle>.reached` an und wartet (hoechstens 120 s) auf
/// `<Stelle>.go`. Stellen: `<schritt>.before_start`, `<schritt>.after_start`,
/// `<schritt>.after_end` (Schritt: plan, implement, repair, review), `<schritt>.routed` (nur
/// `--route auto`: nach `routing_decision`, vor `chain_step_started`), `start.before_ledger`,
/// `ready.checked`, `finish.before`,
/// `finish.after` (nach `run_finished`, vor der Freigabe der Reservierung),
/// `chain.started`, `check.before`, `review.done`, `ready.before`, `ready.after`.
fn pause(stelle: &str) {
    // Nur in Debug-Builds (Tests); ein installiertes Release-Binary ignoriert die Variable.
    if !cfg!(debug_assertions) {
        return;
    }
    let (Ok(gewollt), Ok(ordner)) = (
        std::env::var("KALNOR_CHAIN_TEST_PAUSE"),
        std::env::var("KALNOR_CHAIN_TEST_PAUSE_DIR"),
    ) else {
        return;
    };
    if !gewollt.split(',').any(|s| s == stelle) {
        return;
    }
    let ordner = Path::new(&ordner);
    let _ = std::fs::write(ordner.join(format!("{stelle}.reached")), "1");
    let go = ordner.join(format!("{stelle}.go"));
    let ende = Instant::now() + Duration::from_secs(120);
    while !go.exists() && Instant::now() < ende {
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn schritt_name(schritt: KettenSchritt) -> &'static str {
    match schritt {
        KettenSchritt::Plan => "plan",
        KettenSchritt::Implement => "implement",
        KettenSchritt::Check => "check",
        KettenSchritt::Review => "review",
        KettenSchritt::Repair => "repair",
    }
}

/// Fuehrt eine Kette aus (siehe Moduldoku).
pub(crate) fn ausfuehren(
    daten: &Daten,
    optionen: Optionen,
    abbruch: &Abbruch,
) -> Result<Ergebnis, Fehler> {
    if optionen.prompt.trim().is_empty() {
        return Err(bedienung("Auftrag fehlt (nach -- oder mit --prompt-stdin)"));
    }
    if optionen.prompt.starts_with('-') {
        return Err(bedienung("der Auftrag darf nicht mit '-' beginnen"));
    }
    if !optionen.cwd.is_dir() {
        return Err(bedienung(format!(
            "--cwd ist kein Verzeichnis: {}",
            optionen.cwd.display()
        )));
    }
    if optionen.max_repairs > 1 {
        return Err(bedienung("--max-repairs erlaubt nur 0 oder 1"));
    }
    if optionen.max_check_fixes > MAX_CHECK_FIXES_LIMIT {
        return Err(bedienung(format!(
            "max_check_fixes erlaubt höchstens {MAX_CHECK_FIXES_LIMIT}"
        )));
    }
    if optionen.max_steps == 0 || optionen.timeout == 0 {
        return Err(bedienung(
            "--max-steps und --timeout müssen größer als 0 sein",
        ));
    }
    let cwd = std::fs::canonicalize(&optionen.cwd)?;
    if optionen.profil == KettenProfil::Full && !optionen.fast_write_paths.is_empty() {
        return Err(bedienung("--write-path ist nur mit --profile fast erlaubt"));
    }
    let fast_write_paths = if optionen.profil == KettenProfil::Fast {
        fast_schreibpfade_aufloesen(&cwd, &optionen.fast_write_paths).map_err(bedienung)?
    } else {
        Vec::new()
    };
    // Modus fixed: Belegung wie in R21. Modus auto: nur die festen Rollen pruefen; die
    // Besetzung waehlt der Router nach dem Basis-Baum (Startpruefung unten).
    let mut rollen = match optionen.route {
        Route::Fixed => Some(
            Belegung::mit_override()
                .and_then(|b| b.aufloesen(&optionen.klasse, &optionen.rollen, &optionen.zugriff))
                .map_err(bedienung)?,
        ),
        Route::Auto => {
            pins_pruefen(&optionen.klasse, &optionen.rollen, &optionen.zugriff)
                .map_err(bedienung)?;
            None
        }
    };
    let mut pins = [
        optionen.rollen.plan.clone(),
        optionen.rollen.implement.clone(),
        optionen.rollen.review.clone(),
    ];
    // Ein Effort-Override gilt fuer die aufgeloeste bzw. feste Rolle; im Modus auto
    // prueft der Router ihn fuer die gerouteten Rollen (Filter 6).
    let ziele: [Option<&mut Rolle>; 3] = match rollen.as_mut() {
        Some(r) => [
            Some(&mut r.plan),
            Some(&mut r.implement),
            Some(&mut r.review),
        ],
        None => {
            let [a, b, c] = &mut pins;
            [a.as_mut(), b.as_mut(), c.as_mut()]
        }
    };
    for (ziel, (effort, name)) in
        ziele
            .into_iter()
            .zip(optionen.efforts.iter().zip(["plan", "implement", "review"]))
    {
        if let (Some(stufe), Some(rolle)) = (effort, ziel) {
            crate::effort::pruefen(rolle.backend, stufe)
                .map_err(|f| bedienung(format!("--{name}-effort: {f}")))?;
            rolle.effort = Some(stufe.clone());
        }
    }
    let preise = konfig::preise_geladen()?;
    // Modus auto: Politik, Messwerte und Kontingent-Snapshot einmal vor dem Start.
    let router_vorlauf = match optionen.route {
        Route::Fixed => None,
        Route::Auto => Some(router_vorlauf(daten, &optionen, pins, &preise)?),
    };
    let programm = std::env::current_exe()?;
    let run_id = RunId::neu()?;

    // Reservierung zuerst: danach darf nichts mehr scheitern, ohne sie freizugeben.
    let owner = Owner::aktuell(LEASE_EPOCHE).map_err(bedienung)?;
    owner
        .schreiben(&daten.wurzel, run_id.as_str())
        .map_err(bedienung)?;
    // Ordner der Schritt-cgroups festhalten: `recover` (anderer Prozess) braucht ihn fuer
    // den Nachweis, dass keine Lauf-cgroup eines Schritts zurueckblieb.
    let cgroup_basis = kalnor_runner::LaufCgroup::erwarteter_pfad(
        &run_id,
        Path::new(kalnor_runner::typen::CGROUP_WURZEL_STANDARD),
    )
    .map_err(|f| bedienung(format!("eigene cgroup nicht ermittelbar: {f}")))
    .and_then(|pfad| {
        let basis = pfad.parent().map(Path::to_path_buf).unwrap_or(pfad);
        super::dateien::cgroup_basis_schreiben(&daten.wurzel, run_id.as_str(), &basis)
            .map_err(bedienung)
    });
    if let Err(f) = cgroup_basis {
        if let Ok(o) = ketten_verzeichnis(&daten.wurzel, run_id.as_str()) {
            let _ = std::fs::remove_dir_all(o);
        }
        return Err(f);
    }
    let reservierung = Reservierung::fuer_diesen_prozess(run_id.as_str(), LEASE_EPOCHE)
        .map_err(|f| bedienung(f.to_string()))?;
    match reservieren(&daten.wurzel, &cwd, &reservierung) {
        Ok(()) => {}
        Err(fehler @ (ReservierungFehler::Reserviert { .. } | ReservierungFehler::InBenutzung)) => {
            let _ = std::fs::remove_dir_all(
                ketten_verzeichnis(&daten.wurzel, run_id.as_str()).map_err(bedienung)?,
            );
            return Ok(Ergebnis::Abgelehnt(fehler.to_string()));
        }
        Err(fehler) => {
            return Err(bedienung(fehler.to_string()));
        }
    }
    let nachweis_leer = AufraeumNachweis::bestaetigt(true, true, true)
        .ok_or_else(|| bedienung("interner Fehler: Nachweis"))?;
    // Start gescheitert, bevor ein Schritt lief: Reservierung und Ketten-Ordner wieder weg.
    let frei_geben = |daten: &Daten| {
        let _ = freigeben(&daten.wurzel, &cwd, run_id.as_str(), &nachweis_leer);
        if let Ok(ordner) = ketten_verzeichnis(&daten.wurzel, run_id.as_str()) {
            let _ = std::fs::remove_dir_all(ordner);
        }
    };

    // Pruefdefinition und Basis-Hash vor jedem Modelllauf.
    let pruefdefinition = match super::pruefung::laden(&cwd, &optionen.check_json) {
        Ok(d) => d,
        Err(text) => {
            frei_geben(daten);
            return Err(bedienung(text));
        }
    };
    if optionen.profil == KettenProfil::Fast && pruefdefinition.pruefungen.is_empty() {
        frei_geben(daten);
        return Err(bedienung(
            "--profile fast braucht mindestens einen Prüfbefehl (--check-json oder .kalnor/checks.json)",
        ));
    }
    let baum = match stand::basis_baum_start(&cwd) {
        Ok(b) => b,
        Err(f) => {
            frei_geben(daten);
            return Err(bedienung(format!(
                "{f} (Arbeitsordner zu groß? Grenze 2 GiB oder 200.000 Dateien)"
            )));
        }
    };
    let basis_hash = baum.sha256.clone();
    // Modus auto: Ordnermerkmale aus demselben Lauf, dann die Startpruefung des Routers.
    let router = match router_vorlauf {
        None => None,
        Some(mut kk) => {
            kk.merkmale.repo_files = Some(baum.dateien);
            kk.merkmale.repo_bytes = Some(baum.bytes);
            match startpruefung(&kk, &preise) {
                Ok(start) => {
                    rollen = Some(start);
                    Some(kk)
                }
                Err(text) => {
                    frei_geben(daten);
                    return Err(bedienung(text));
                }
            }
        }
    };
    let Some(rollen) = rollen else {
        frei_geben(daten);
        return Err(bedienung("interner Fehler: keine Rollen"));
    };
    let workcopy_id = match workcopy_id_neu() {
        Ok(id) => id,
        Err(f) => {
            frei_geben(daten);
            return Err(Fehler::Arbeitskopie(f));
        }
    };

    pause("start.before_ledger");
    // Ledger-Lauf: task_submitted, dann run_started (Backend `chain`).
    let actor = konfig::lease_owner()?;
    let start = (|| -> Result<kalnor_ledger::Lease, Fehler> {
        daten.ledger.anhaengen(
            &run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: konfig::jetzt_ts(),
                actor_id: actor.clone(),
                payload: Payload::TaskSubmitted(AuftragEingereicht {
                    prompt: optionen.prompt.clone(),
                    parent_run_id: None,
                    access: Some(match optionen.zugriff.as_str() {
                        "exec" => ZugriffArt::Ausfuehren,
                        _ => ZugriffArt::Schreiben,
                    }),
                }),
            },
        )?;
        Ok(Ablaeufe::neu(daten.ledger.as_ref()).starten(
            &run_id,
            &actor,
            LEASE_MS,
            &actor,
            &konfig::jetzt_ts(),
            LaufGestartet {
                backend: "chain".to_owned(),
                session_id: Wert::Unbekannt,
                model: Wert::Unbekannt,
                cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                server: None,
                server_kind: None,
                reasoning: None,
                mcp: None,
                mcp_write: None,
                allow_risk: None,
                skills: None,
                workcopy_id: Some(workcopy_id.clone()),
                effort: None,
            },
        )?)
    })();
    let lease = match start {
        Ok(lease) => lease,
        Err(fehler) => {
            frei_geben(daten);
            return Err(fehler);
        }
    };
    eprintln!("run: {run_id}");
    if lease.epoche != LEASE_EPOCHE {
        // Nicht moeglich bei einem frischen Lauf; dann stimmt Owner und Freigabe nicht.
        frei_geben(daten);
        return Err(bedienung("interner Fehler: unerwartete Lease-Epoche"));
    }

    let waechter_stop = Arc::new(AtomicBool::new(false));
    let waechter = waechter_starten(
        daten.ledger.clone(),
        daten.wurzel.clone(),
        run_id.clone(),
        actor.clone(),
        lease.epoche,
        abbruch.clone(),
        waechter_stop.clone(),
    );

    let marke = zufall_hex(8)?;
    let mut kette = Kette {
        daten,
        run_id: run_id.clone(),
        actor,
        epoche: lease.epoche,
        cwd,
        workcopy_id,
        klasse: optionen.klasse.clone(),
        zugriff: optionen.zugriff.clone(),
        rollen,
        router,
        profil: optionen.profil,
        fast_write_paths,
        pause_after_plan: optionen.pause_after_plan,
        schritt_rolle: None,
        eskalation_hinweis: None,
        pruefdefinition,
        basis_hash,
        budget: optionen.budget_micro_usd,
        budget_equiv: optionen.budget_equiv_micro_usd,
        max_repairs: optionen.max_repairs,
        max_check_fixes: optionen.max_check_fixes,
        max_steps: optionen.max_steps,
        frist: Instant::now() + Duration::from_secs(optionen.timeout),
        kettenzeit: Duration::from_secs(optionen.timeout),
        schritte: 0,
        kosten: Kosten::default(),
        abbruch: abbruch.clone(),
        preise,
        programm,
        auftrag: optionen.prompt,
        marke,
        aufgeraeumt: true,
        urteil: None,
        geaenderte: 0,
        sperren: Vec::new(),
        ausweichungen: 0,
        schritt_nr: 0,
        letzter_ausfall: None,
    };
    let ende = kette.lauf();
    let ausgang = kette.abschliessen(ende, &waechter_stop, waechter);
    Ok(Ergebnis::Gelaufen(ausgang))
}

fn fast_schreibpfade_aufloesen(cwd: &Path, vorgaben: &[String]) -> Result<Vec<String>, String> {
    let mut gesehen = BTreeSet::new();
    let mut pfade = Vec::new();
    if !vorgaben.is_empty() {
        for roh in vorgaben {
            let normal = plan_pfad_pruefen(roh)?;
            if gesehen.insert(normal.clone()) {
                pfade.push(normal);
            }
        }
        if pfade.len() > 8 {
            return Err("--write-path: höchstens 8 Schreibpfade erlaubt".to_owned());
        }
        return Ok(pfade);
    }
    let eintraege =
        std::fs::read_dir(cwd).map_err(|f| format!("Arbeitsordner nicht lesbar: {f}"))?;
    let mut kandidaten = Vec::new();
    for eintrag in eintraege {
        let eintrag = eintrag.map_err(|f| format!("Eintrag im Arbeitsordner nicht lesbar: {f}"))?;
        let name = eintrag.file_name();
        let Some(name) = name.to_str() else {
            return Err(
                "--profile fast: nicht-UTF-8-Dateiname im Arbeitsordner; bitte --write-path angeben"
                    .to_owned(),
            );
        };
        if name.starts_with('.') {
            continue;
        }
        kandidaten.push(name.to_owned());
    }
    kandidaten.sort();
    for name in kandidaten {
        let normal = plan_pfad_pruefen(&name)?;
        if gesehen.insert(normal.clone()) {
            pfade.push(normal);
        }
    }
    if pfade.is_empty() {
        return Err(
            "--profile fast: Arbeitsordner hat keine nicht-versteckten Einträge; bitte mit --write-path <PFAD> angeben"
                .to_owned(),
        );
    }
    if pfade.len() > 8 {
        return Err(format!(
            "--profile fast: Arbeitsordner hat {} Top-Level-Einträge (höchstens 8); bitte erlaubte Ziele mit --write-path <PFAD> eingrenzen",
            pfade.len()
        ));
    }
    Ok(pfade)
}

/// Modus auto, vor der Reservierung: Politik laden, Messwerte und Kontingent-Snapshot
/// einmal holen (Router-Spec "Ausblick P4"). Jeder Fehler ist ein Startfehler.
fn router_vorlauf(
    daten: &Daten,
    optionen: &Optionen,
    pins: [Option<Rolle>; 3],
    preise: &PreisTabelle,
) -> Result<KettenKontext, Fehler> {
    let politik = router_kontext::politik_laden().map_err(bedienung)?;
    let messung = router_kontext::messwerte(Some(daten.ledger.as_ref()), preise, &politik)
        .map_err(|f| bedienung(format!("Messwerte für den Router nicht lesbar: {f}")))?;
    let kontingente = kontingente_vor_start(&daten.wurzel).map_err(bedienung)?;
    Ok(KettenKontext {
        politik,
        klasse: optionen.klasse.clone(),
        zugriff: optionen.zugriff.clone(),
        merkmale: Merkmale::default(),
        kontingente,
        messung,
        pins,
        effort_override: optionen.efforts.clone(),
        max_tier: optionen.max_tier,
        allow_escalation: optionen.allow_escalation.clone(),
        budget_micro_usd: optionen.budget_micro_usd,
        budget_equiv_micro_usd: optionen.budget_equiv_micro_usd,
    })
}

/// Zulaessige Kontingentstatus (Vertrag `chain_started.router.quota_status`).
const KONTINGENT_STATUS: [&str; 5] = ["ok", "low", "empty", "exhausted", "unknown"];

/// Kontingent-Snapshot einmal vor dem Kettenstart (Entscheidung O8): ueber
/// `Kontingente::laden(false)`, das je Backend `quota_observed` schreibt und bis 10 s je
/// Anbieter abfragt. Testhaken (nur mit `debug_assertions`):
/// `KALNOR_CHAIN_TEST_QUOTA` mit einem JSON-Objekt `{"<backend>": "<status>"}` ersetzt
/// die Abfrage (keine Netzabfrage, kein `codex app-server` in Tests).
fn kontingente_vor_start(
    daten: &Path,
) -> Result<(BTreeMap<String, String>, KontingentQuelle), String> {
    if cfg!(debug_assertions)
        && let Ok(text) = std::env::var("KALNOR_CHAIN_TEST_QUOTA")
    {
        let vorgabe: BTreeMap<String, String> = serde_json::from_str(&text)
            .map_err(|f| format!("KALNOR_CHAIN_TEST_QUOTA: kein JSON-Objekt: {f}"))?;
        let (mut status, _) = router_kontext::kontingent_status(None);
        for (backend, wert) in vorgabe {
            if !KONTINGENT_STATUS.contains(&wert.as_str()) {
                return Err(format!(
                    "KALNOR_CHAIN_TEST_QUOTA: unbekannter Status {wert}"
                ));
            }
            if let Some(eintrag) = status.get_mut(&backend) {
                *eintrag = wert;
            }
        }
        return Ok((status, KontingentQuelle::Snapshot { observed_at: 0 }));
    }
    let snapshot = crate::kontingente::Kontingente::neu(daten.to_path_buf())
        .laden(false)
        .map_err(|f| format!("Kontingente für den Router nicht abfragbar: {f}"))?;
    Ok(router_kontext::kontingent_status(Some(&snapshot)))
}

/// Anfrage an den Router.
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

/// Wahl einer Entscheidung (gewaehlt oder gepinnt) oder ihr Blockgrund.
fn wahl_oder_grund(e: &RouterEntscheidung) -> Result<Wahl, &'static str> {
    match e.ergebnis() {
        RouterErgebnis::Gewaehlt(w) | RouterErgebnis::Gepinnt(w) => Ok(w.clone()),
        RouterErgebnis::Blockiert(g) => Err(g),
    }
}

/// Umsetzer und Reviewer der ersten Runde, oder die erste nicht besetzbare Rolle mit
/// ihrem Blockgrund.
type Paar = Result<(Wahl, Wahl), (&'static str, &'static str)>;

/// Ausgang der Startbesetzung: Rollen oder je Rolle der Blockgrund.
struct Besetzung {
    plan: Result<Wahl, &'static str>,
    /// Je Arbeitsklasse (`routine`, `hard`) das Paar der ersten Runde.
    arbeit: Vec<(&'static str, Paar)>,
}

impl Besetzung {
    fn ermitteln(kk: &KettenKontext, preise: &PreisTabelle) -> Result<Besetzung, String> {
        let k = kk.kontext(preise, Ausgaben::default())?;
        let p = &kk.politik;
        let plan = waehle(
            p,
            &k,
            &anfrage(RouterSchritt::Plan, 1, None, Anlass::Initial, None, None),
        )?;
        let mut arbeit = Vec::new();
        for klasse in ["routine", "hard"] {
            let umsetzer = waehle(
                p,
                &k,
                &anfrage(
                    RouterSchritt::Implement,
                    1,
                    None,
                    Anlass::Initial,
                    None,
                    Some(klasse),
                ),
            )?;
            let paar = match wahl_oder_grund(&umsetzer) {
                Err(g) => Err(("implement", g)),
                Ok(u) => {
                    let reviewer = waehle(
                        p,
                        &k,
                        &anfrage(
                            RouterSchritt::Review,
                            1,
                            Some(1),
                            Anlass::Initial,
                            Some(u.clone()),
                            Some(klasse),
                        ),
                    )?;
                    wahl_oder_grund(&reviewer)
                        .map(|r| (u, r))
                        .map_err(|g| ("review", g))
                }
            };
            arbeit.push((klasse, paar));
        }
        Ok(Besetzung {
            plan: wahl_oder_grund(&plan),
            arbeit,
        })
    }

    /// Plan besetzbar und mindestens eine Arbeitsklasse mit Umsetzer und Reviewer.
    fn rollen(&self, klasse: &str) -> Option<Rollen> {
        let plan = self.plan.as_ref().ok()?;
        let (umsetzer, reviewer) = self.arbeit.iter().find_map(|(_, p)| p.as_ref().ok())?;
        Some(Rollen {
            klasse: klasse.to_owned(),
            plan: plan.rolle(),
            implement: umsetzer.rolle(),
            review: reviewer.rolle(),
        })
    }

    /// Die nicht besetzbaren Rollen samt Grund, fuer die Meldung.
    fn gruende(&self) -> (Vec<&'static str>, String) {
        let mut rollen: Vec<&'static str> = Vec::new();
        let mut teile: Vec<String> = Vec::new();
        if let Err(g) = &self.plan {
            rollen.push("plan");
            teile.push(format!("plan: {g} ({})", grund_text(g)));
        } else {
            for (klasse, paar) in &self.arbeit {
                if let Err((rolle, g)) = paar {
                    if !rollen.contains(rolle) {
                        rollen.push(rolle);
                    }
                    teile.push(format!("{klasse}: {rolle} {g} ({})", grund_text(g)));
                }
            }
        }
        (rollen, teile.join("; "))
    }
}

/// Startpruefung im Modus auto (Router-Spec "Ausblick P4", O4, O10): Der Planer muss
/// besetzbar sein, und fuer mindestens eine Arbeitsklasse Umsetzer und Reviewer der
/// ersten Runde (die Arbeitsklasse steht erst nach dem Plan fest). Liefert die
/// Startbesetzung fuer `chain_started.roles`. Ein Startfehler nennt den Grund; liegt
/// er an erschoepften Kontingenten (ohne Kontingentstatus waere eine Besetzung
/// moeglich), nennt er die Auswege.
fn startpruefung(kk: &KettenKontext, preise: &PreisTabelle) -> Result<Rollen, String> {
    let besetzung = Besetzung::ermitteln(kk, preise)?;
    if let Some(rollen) = besetzung.rollen(&kk.klasse) {
        return Ok(rollen);
    }
    let (rollen, gruende) = besetzung.gruende();
    let mut ohne_kontingent = kk.clone();
    let (alle_unbekannt, _) = router_kontext::kontingent_status(None);
    ohne_kontingent.kontingente.0 = alle_unbekannt;
    if Besetzung::ermitteln(&ohne_kontingent, preise)?
        .rollen(&kk.klasse)
        .is_some()
    {
        return Err(format!(
            "Der Router findet wegen erschöpfter Kontingente keine zulässige Besetzung \
             ({gruende}). Auswege: --route fixed, feste Rollen (--plan, --implement, \
             --review) oder --class external"
        ));
    }
    let gepinnt: Vec<&str> = rollen
        .iter()
        .copied()
        .filter(|r| {
            let i = ["plan", "implement", "review"]
                .iter()
                .position(|x| x == r)
                .unwrap_or(0);
            kk.pins[i].is_some()
        })
        .collect();
    // Die Obergrenze gilt fuer alle Rollen, auch fuer den Reviewer: eine zu niedrige
    // `--max-tier` laesst keinen Umsetzer mit Reviewer uebrig. Der Zusatz kommt nur, wenn
    // die Kette ohne die Obergrenze besetzbar waere (Ursache ist dann die Obergrenze).
    let obergrenze = match kk.max_tier {
        Some(stufe) => {
            let mut ohne_grenze = kk.clone();
            ohne_grenze.max_tier = None;
            if Besetzung::ermitteln(&ohne_grenze, preise)?
                .rollen(&kk.klasse)
                .is_some()
            {
                format!(
                    ". Die Obergrenze --max-tier (Stufe {stufe}) gilt auch für den Reviewer: \
                     erhöhe sie oder lass sie weg"
                )
            } else {
                String::new()
            }
        }
        None => String::new(),
    };
    if gepinnt.is_empty() {
        Err(format!(
            "Der Router kann die Rolle {} nicht besetzen ({gruende}). Gib sie fest an \
             ({}) oder nutze --route fixed{obergrenze}",
            rollen.join(" und "),
            rollen
                .iter()
                .map(|r| format!("--{r} BACKEND:MODELL"))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    } else {
        Err(format!(
            "Die feste Rolle {} ist im Router-Modus nicht zulässig ({gruende}). Ausweg: eine \
             andere feste Rolle oder --route fixed{obergrenze}",
            gepinnt
                .iter()
                .map(|r| format!("--{r}"))
                .collect::<Vec<_>>()
                .join(" und ")
        ))
    }
}

/// Chain-Ende fuer eine blockierte Entscheidung im Lauf (nach dem Start): Budget-
/// gruende enden wie ein erschoepftes Budget (`timeout`, `budget`), unbekannte
/// bisherige Kosten wie `unknown_cost`, alles andere mit `error`.
fn blockiert_ende(name: &str, grund: &'static str) -> KettenEnde {
    let text = format!(
        "Der Router kann den Schritt {name} nicht besetzen: {grund} ({})",
        grund_text(grund)
    );
    match grund {
        "over_budget_usd" | "over_budget_equiv" | "no_reviewer_in_budget" => {
            KettenEnde::Timeout("budget", text)
        }
        "unknown_cost_usd" | "unknown_cost_equiv" => KettenEnde::Timeout("unknown_cost", text),
        _ => KettenEnde::Fehler(text),
    }
}

/// Rollenwahl eines Schrittlaufs: fest (Modus fixed) oder als Anfrage an den Router,
/// die erst unmittelbar vor der Schrittfreigabe entschieden wird (Modus auto).
#[derive(Debug, Clone)]
enum RollenWahl {
    Fest(Rolle),
    Router(Anfrage),
}

/// Wie lange eine Sperre der Sperrliste gilt (Entwurf 4.5, Sperrliste).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SperrBis {
    /// Bis zu diesem Zeitpunkt (`rate_limited`: `cooldown_ms`; `quota_window`: `resets_at`).
    Zeit(Instant),
    /// Bis zum Ende des laufenden Schritts (`overloaded`, `context_length`); der naechste
    /// Schritt darf den Eintrag wieder nehmen.
    Schritt(u64),
    /// Bis zum Kettenende (`billing`, `quota_window` ohne bekannten Reset).
    Kettenende,
}

/// Ein Eintrag der Sperrliste mit Ablauf. Der Router liest keine Uhr: er bekommt nur die
/// gerade gueltigen [`Sperre`]n.
#[derive(Debug, Clone)]
struct Gesperrt {
    sperre: Sperre,
    bis: SperrBis,
}

/// Ein gescheiterter Schrittlauf mit strukturierter Ursache (Auto-Modus), auf dem der
/// Ausfallpfad entscheidet. `ende` ist das Kettenende, wenn es nicht weitergeht.
#[derive(Debug, Clone)]
struct AusfallInfo {
    step: KettenSchritt,
    attempt: u64,
    step_run_id: String,
    failure: LaufFehler,
    wahl: Option<Wahl>,
    ende: KettenEnde,
}

/// Aufschlag auf die Wartezeit nach einem Fenster-Reset (Sekundenraster von `resets_at`).
const RESET_AUFSCHLAG: Duration = Duration::from_secs(1);
/// Abkuehlzeit einer `rate_limited`-Sperre ohne Angabe in der Politik.
const ABKUEHLUNG_STANDARD: Duration = Duration::from_secs(60);

/// Ablauf der Sperre nach einem Ausfall (Entwurf 4.5): `billing` bis Kettenende,
/// `quota_window` bis `resets_at` (`reset` ist die Wartezeit dorthin; ohne Angabe bis
/// Kettenende), `rate_limited` mindestens so lange wie `Retry-After` und die Abkuehlzeit,
/// alle anderen Klassen fuer den Rest des Schritts `schritt_nr`.
fn sperr_ende(
    f: &LaufFehler,
    abkuehlung_ms: Option<u64>,
    reset: Option<Duration>,
    schritt_nr: u64,
    jetzt: Instant,
) -> SperrBis {
    match f.class {
        FehlerKlasse::Billing => SperrBis::Kettenende,
        FehlerKlasse::QuotaWindow => match (&f.resets_at, reset) {
            (Wert::Bekannt(_), Some(d)) => SperrBis::Zeit(jetzt + d),
            _ => SperrBis::Kettenende,
        },
        FehlerKlasse::RateLimited => {
            let retry = match f.retry_after_ms {
                Wert::Bekannt(ms) => Duration::from_millis(ms),
                Wert::Unbekannt => Duration::ZERO,
            };
            let kuehl = abkuehlung_ms.map_or(ABKUEHLUNG_STANDARD, Duration::from_millis);
            SperrBis::Zeit(jetzt + retry.max(kuehl))
        }
        _ => SperrBis::Schritt(schritt_nr),
    }
}

/// Restzeit, die nach einem Warten mindestens bleiben muss: 5 Minuten oder 20 % der
/// Kettenzeit, je nachdem was mehr ist (siehe [`Kette::mindest_rest`]).
fn mindest_rest_von(kettenzeit: Duration) -> Duration {
    (kettenzeit / 5).max(Duration::from_secs(300))
}

/// Testhaken (nur mit `debug_assertions`): `KALNOR_CHAIN_TEST_FAILURE` ist ein JSON-Array
/// aus Objekten `{"try": n, "class": "<klasse>", "retry_after_ms": ms, "resets_at": unix_s}`.
/// Der n-te Schrittlauf der Kette (1-basiert, jeder Versuch zaehlt) gilt dann als
/// gescheitert mit dieser Ursache, auch wenn das Kind erfolgreich war; sein Antwortskript
/// wird dabei verbraucht. So entstehen `overloaded` und `quota_window` ohne Wartezeiten und
/// ohne Anbieter, die diese Klassen liefern.
fn test_ausfall(versuch: u64, backend: &str, modell: Option<&str>) -> Option<LaufFehler> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let text = std::env::var("KALNOR_CHAIN_TEST_FAILURE").ok()?;
    let liste: Vec<serde_json::Value> = serde_json::from_str(&text).ok()?;
    let eintrag = liste.iter().find(|e| e["try"].as_u64() == Some(versuch))?;
    let klasse = FehlerKlasse::aus_name(eintrag["class"].as_str()?)?;
    let mut f = LaufFehler::neu(klasse, backend);
    f.model = modell.map_or(Wert::Unbekannt, |m| Wert::Bekannt(m.to_owned()));
    if let Some(ms) = eintrag["retry_after_ms"].as_u64() {
        f.retry_after_ms = Wert::Bekannt(ms);
    }
    if let Some(s) = eintrag["resets_at"].as_u64() {
        f.resets_at = Wert::Bekannt(s);
    }
    Some(f)
}

/// Testhaken (nur mit `debug_assertions`): `KALNOR_CHAIN_TEST_WAIT_MS` ersetzt die
/// tatsaechliche Schlafzeit des Wartens; Entscheidung und Ereignis `chain_wait` behalten die
/// berechnete Zeit.
fn test_wartezeit() -> Option<Duration> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let ms: u64 = std::env::var("KALNOR_CHAIN_TEST_WAIT_MS")
        .ok()?
        .parse()
        .ok()?;
    Some(Duration::from_millis(ms))
}

/// Hintergrundfaden: Abbruchmarke der Kette in das Abbruch-Handle uebersetzen und die
/// Lease der Kette verlaengern. Geht die Lease verloren, bricht die Kette ab.
fn waechter_starten(
    ledger: Arc<SqliteLedger>,
    daten: PathBuf,
    run_id: RunId,
    owner: String,
    epoche: u64,
    abbruch: Abbruch,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let intervall = Duration::from_millis(LEASE_MS / 3);
        let mut naechste = Instant::now() + intervall;
        while !stop.load(Ordering::Relaxed) {
            if abbruch_angefordert(&daten, run_id.as_str()) {
                abbruch.ausloesen();
            }
            if Instant::now() >= naechste {
                naechste = Instant::now() + intervall;
                if Ablaeufe::neu(ledger.as_ref())
                    .lease_erneuern(&run_id, &owner, epoche, LEASE_MS)
                    .is_err()
                {
                    abbruch.ausloesen();
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    })
}

/// Zustand einer laufenden Kette.
struct Kette<'a> {
    daten: &'a Daten,
    run_id: RunId,
    actor: String,
    epoche: u64,
    cwd: PathBuf,
    workcopy_id: String,
    klasse: String,
    zugriff: String,
    /// Modus fixed: die Belegung; Modus auto: die Startbesetzung (`chain_started.roles`).
    rollen: Rollen,
    /// Nur Modus auto: der Router-Kontext der Kette.
    router: Option<KettenKontext>,
    profil: KettenProfil,
    fast_write_paths: Vec<String>,
    /// Nach erfolgreichem Plan-Schritt auf `chain proceed` warten.
    pause_after_plan: bool,
    /// Nur Modus auto: Rolle des laufenden Schritts (`role_spec`).
    schritt_rolle: Option<KettenRolle>,
    /// Nur Modus auto: Grund einer blockierten Eskalation, nach der auf gleicher Stufe
    /// repariert wurde (Entscheidung O1; steht in `chain_ready.note`, ohne `chain_ready`
    /// im Detail von `run_finished`).
    eskalation_hinweis: Option<&'static str>,
    pruefdefinition: Pruefdefinition,
    basis_hash: String,
    budget: Option<u64>,
    /// Budget auf den API-Gegenwert (nur Modus auto).
    budget_equiv: Option<u64>,
    max_repairs: u64,
    max_check_fixes: u64,
    max_steps: u64,
    frist: Instant,
    /// Gesamte Kettenzeit (`--timeout`), Grundlage der Mindest-Restzeit nach einem Warten.
    kettenzeit: Duration,
    schritte: u64,
    kosten: Kosten,
    abbruch: Abbruch,
    preise: PreisTabelle,
    programm: PathBuf,
    auftrag: String,
    marke: String,
    /// Alle bisherigen Aufraeumschritte waren bestaetigt.
    aufgeraeumt: bool,
    /// Urteil bei `chain_ready`.
    urteil: Option<KettenUrteil>,
    /// Zahl geaenderter Pfade bei `chain_ready`.
    geaenderte: usize,
    /// Nur Modus auto: Sperrliste der Kette mit Ablaufzeiten (Entwurf 4.5).
    sperren: Vec<Gesperrt>,
    /// Zahl der Versuche des Ausfallpfads (Ausweichen und Warten), Grenze `max_sidesteps`.
    ausweichungen: u64,
    /// Zaehler der logischen Schritte (ein Aufruf von [`Kette::lauf_schritt`]).
    schritt_nr: u64,
    /// Ausfall des zuletzt gescheiterten Schrittlaufs (Modus auto, mit strukturierter Ursache).
    letzter_ausfall: Option<AusfallInfo>,
}

/// Ergebnis eines Pruefens: Kandidat, Ergebnisse und Hostbefunde.
struct Pruefstand {
    candidate: String,
    pfade: Vec<String>,
    /// Diff des Kandidaten gegen den Ausgangsstand fuer den Reviewer; gehoert zu
    /// `candidate` (siehe `diffblock::sammeln`). Den Block formt erst der Reviewer-Prompt,
    /// weil ihm das Byte-Budget des ganzen Prompts die Grenze setzt.
    diff: diffblock::DiffDaten,
    ergebnisse: Vec<(String, super::pruefung::PruefErgebnis)>,
    host: Vec<HostBefund>,
}

/// Ein beendeter Schrittlauf mit Ausgang `ok` auf Prozessebene.
struct Gelaufen {
    step: KettenSchritt,
    attempt: u64,
    schritt: schritt::Schritt,
    text: String,
    /// Tatsaechliche Rolle (wie die Freigabe).
    rolle: Rolle,
    /// Modus auto: die Wahl des Routers (gewaehlt oder gepinnt) samt Stufe.
    wahl: Option<Wahl>,
}

fn akteur(rolle: &Rolle, step_run_id: &str) -> Akteur {
    Akteur {
        backend: rolle.backend.name().to_owned(),
        model: rolle.modell.clone(),
        profile_id: rolle.profil(),
        step_run_id: step_run_id.to_owned(),
    }
}

impl Kette<'_> {
    fn ledger(&self) -> &SqliteLedger {
        self.daten.ledger.as_ref()
    }

    fn ereignis(&self, payload: Payload) -> Result<(), KettenEnde> {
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

    fn umgebung(&self) -> Umgebung<'_> {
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

    fn rest(&self) -> Duration {
        self.frist.saturating_duration_since(Instant::now())
    }

    fn fortschritt(&self, text: &str) {
        eprintln!("{}", fortschritt_zeile(text));
    }

    /// Gemeinsame Vorpruefungen vor jedem Schritt: Abbruch, Kettenzeit, `--max-steps`,
    /// Budget (nur Restbudget und unbekannte Kosten, die beobachtet werden waehrend
    /// des Schritts).
    fn vor_schritt(&self) -> Result<(), KettenEnde> {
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
    fn vor_ende(&self) -> Result<(), KettenEnde> {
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
    fn kosten_pruefen(&self, name: &str, detail: Option<&str>) -> Result<(), KettenEnde> {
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
    fn ausgaben(&self) -> Ausgaben {
        Ausgaben {
            usd: self.kosten.bekannt,
            usd_unbekannt: self.kosten.unbekannt,
            equiv: self.kosten.equiv,
            equiv_unbekannt: self.kosten.equiv_unbekannt,
        }
    }

    /// Entscheidung des Routers mit den bisherigen Ausgaben (nur Modus auto).
    fn waehlen(&self, a: &Anfrage) -> Result<RouterEntscheidung, KettenEnde> {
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
    fn wahl_fuer(&self, fest: &Rolle, a: impl FnOnce() -> Anfrage) -> RollenWahl {
        if self.router.is_some() {
            RollenWahl::Router(a())
        } else {
            RollenWahl::Fest(fest.clone())
        }
    }

    /// Modus auto: entscheidet unmittelbar vor der Schrittfreigabe und schreibt
    /// `routing_decision` (vor `chain_step_started`). Eine blockierte Entscheidung
    /// beendet die Kette.
    fn rolle_aufloesen(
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

    fn schritt_beendet(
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
    fn schritt_beendet_mit_klasse(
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
    fn lauf_schritt_einmal(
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
        let (ende, ergebnis, fehlerausgabe, aufgeraeumt) = {
            let umgebung = self.umgebung();
            let mut laeuft = match schritt::starten(&umgebung, vorbereitet, prompt, self.rest()) {
                Ok(l) => l,
                Err(f) => {
                    if !f.aufgeraeumt {
                        // Reste nicht nachgewiesen: die Reservierung bleibt bis `recover`.
                        self.aufgeraeumt = false;
                    }
                    self.schritt_beendet(
                        step,
                        attempt,
                        Some(&grant),
                        KettenAusgang::Error,
                        None,
                        None,
                    )?;
                    return Err(KettenEnde::Fehler(f.text));
                }
            };
            pause(&format!("{name}.after_start"));
            let ende = schritt::warten(&umgebung, &mut laeuft, &grenzen);
            let aufgeraeumt = schritt::aufraeumen(&umgebung, &mut laeuft);
            let mut ergebnis =
                schritt::ergebnis_lesen(umgebung.ledger, &grant.step_run_id, umgebung.preise);
            if let Some(f) =
                test_ausfall(self.schritte, rolle.backend.name(), rolle.modell.as_deref())
            {
                ergebnis.zustand = "failed".to_owned();
                ergebnis.status = Some(LaufEndStatus::Error);
                ergebnis.failure = Some(f);
            }
            (
                ende,
                ergebnis,
                schritt::llama_kategorie(&laeuft)
                    .map_or_else(|| schritt::fehlerausgabe(&laeuft), |k| format!("llama:{k}")),
                aufgeraeumt,
            )
        };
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
        // Ein Kind, das nach festgestelltem oder angefordertem Abbruch ohne Erfolg endet,
        // endet wegen des Abbruchs: Es kann seine Freigabe wegen `cancel` verweigert haben
        // und vor dem naechsten Abbruchtakt des Supervisors beendet sein. Ein Abbruch durch
        // den Nutzer ist unabhaengig vom Zeitpunkt ein Abbruch, kein Fehler.
        let ende = if ende == Ende::Beendet
            && ergebnis.zustand != "succeeded"
            && (self.abbruch.ist_gesetzt()
                || abbruch_angefordert(&self.daten.wurzel, self.run_id.as_str()))
        {
            Ende::Abbruch
        } else {
            ende
        };
        match ende {
            Ende::Abbruch => {
                self.schritt_beendet(
                    step,
                    attempt,
                    Some(&grant),
                    KettenAusgang::Cancelled,
                    None,
                    None,
                )?;
                return Err(KettenEnde::Abgebrochen);
            }
            Ende::KettenZeit => {
                self.schritt_beendet(
                    step,
                    attempt,
                    Some(&grant),
                    KettenAusgang::Timeout,
                    None,
                    None,
                )?;
                return Err(KettenEnde::Timeout(
                    "chain_time",
                    format!("Die Kettenzeit ist im Schritt {name} abgelaufen"),
                ));
            }
            Ende::Budget => {
                self.schritt_beendet(
                    step,
                    attempt,
                    Some(&grant),
                    KettenAusgang::Timeout,
                    None,
                    None,
                )?;
                return Err(KettenEnde::Timeout(
                    "budget",
                    format!(
                        "Das Budget wurde im Schritt {name} überschritten (der Überhang ist höchstens \
                         die Anfrage, die bei der Beobachtung lief)"
                    ),
                ));
            }
            Ende::UnbekannteKosten => {
                self.schritt_beendet(
                    step,
                    attempt,
                    Some(&grant),
                    KettenAusgang::Timeout,
                    None,
                    None,
                )?;
                return Err(KettenEnde::Timeout(
                    "unknown_cost",
                    format!("Die Kosten im Schritt {name} sind unbekannt, ein Budget ist gesetzt"),
                ));
            }
            Ende::Beendet => {}
        }
        // Finale Kosten nach jedem Kindende, vor allem weiteren (auch vor `chain_ready`).
        if let Err(ende) = self.kosten_pruefen(name, ergebnis.detail.as_deref()) {
            self.schritt_beendet(
                step,
                attempt,
                Some(&grant),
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
                schritt: grant,
                text: ergebnis.text.unwrap_or_default(),
                rolle: rolle.clone(),
                wahl: router_wahl,
            });
        }
        // Kindlauf nicht erfolgreich.
        match ergebnis.status {
            Some(LaufEndStatus::Timeout) => {
                self.schritt_beendet(
                    step,
                    attempt,
                    Some(&grant),
                    KettenAusgang::Timeout,
                    None,
                    None,
                )?;
                if self.rest() <= Duration::from_secs(3) {
                    return Err(KettenEnde::Timeout(
                        "chain_time",
                        format!("Die Kettenzeit ist im Schritt {name} abgelaufen"),
                    ));
                }
                Err(KettenEnde::Fehler(format!(
                    "Der Schrittlauf {name} hat das Zeitlimit erreicht"
                )))
            }
            Some(LaufEndStatus::Killed) => {
                self.schritt_beendet(
                    step,
                    attempt,
                    Some(&grant),
                    KettenAusgang::Cancelled,
                    None,
                    None,
                )?;
                Err(KettenEnde::Abgebrochen)
            }
            _ => {
                // Die Klasse steht nur im Modus auto im Ereignis (Modus fixed bleibt byte-gleich).
                let klasse = ergebnis
                    .failure
                    .as_ref()
                    .map(|f| f.class)
                    .filter(|_| self.router.is_some());
                self.schritt_beendet_mit_klasse(
                    step,
                    attempt,
                    Some(&grant),
                    KettenAusgang::Error,
                    None,
                    None,
                    klasse,
                )?;
                // Mit strukturierter Ursache ersetzt sie die Fehlerausgabe des Kindes (die ihre
                // Meldung schon enthaelt); gespeichert wird nur die zeitlose Form.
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
                // Modus auto mit strukturierter Ursache: der Ausfallpfad entscheidet.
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
                Err(ende)
            }
        }
    }

    /// Fuehrt einen Schritt aus, mit dem Ausfallpfad (Entwurf 4.5, nur Modus auto mit
    /// Abschnitt `failover`): scheitert der Schrittlauf mit strukturierter Ursache, entscheidet
    /// [`Kette::nach_ausfall`] zwischen Ende, Warten mit demselben Eintrag (`repeat`) und
    /// Ausweichen (`sidestep`). Jeder neue Versuch ist ein neuer Schrittlauf mit eigener
    /// Freigabe. `vorher` ist der Stand der Arbeitskopie vor dem Schritt, nur bei Schritten, die
    /// schreiben (Regel 4.4).
    fn lauf_schritt(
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
    fn aktive_sperren(&self) -> Vec<Sperre> {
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
    fn mindest_rest(&self) -> Duration {
        mindest_rest_von(self.kettenzeit)
    }

    /// Wartezeit bis zum Reset, wenn er bekannt und erreichbar ist (hoechstens `max_wait_ms`
    /// und kuerzer als die Restzeit der Kette): `rate_limited` nach `Retry-After`, sonst
    /// `cooldown_ms`; `quota_window` bis `resets_at`. Die Wartezeit zaehlt zur Kettenzeit (F8).
    fn wartezeit(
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
    fn sperren_eintragen(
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
    fn ausfall_ende(a: &AusfallInfo, grund: &'static str) -> KettenEnde {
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
    fn nach_ausfall(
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
    fn arbeitskopie_fuer_neuversuch(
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
    fn warten(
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

    fn arbeitskopie(&self) -> Result<Arbeitskopie, KettenEnde> {
        Arbeitskopie::oeffnen(&self.daten.wurzel, &self.workcopy_id, &self.cwd)
            .map_err(|f| KettenEnde::Fehler(format!("Arbeitskopie: {f}")))
    }

    /// Stand der Arbeitskopie; ohne Arbeitskopie (noch kein Umsetzer lief) der leere Stand.
    fn stand_jetzt(&self) -> Result<KandidatStand, KettenEnde> {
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

    fn basis_pruefen(&self) -> Result<(), KettenEnde> {
        stand::basis_pruefen(&self.cwd, &self.basis_hash).map_err(|f| match f {
            StandFehler::BasisGeaendert { .. } => KettenEnde::Fehler(format!("base_changed: {f}")),
            andere => KettenEnde::Fehler(format!("Stand: {andere}")),
        })
    }

    fn kandidat_pruefen(&self, candidate: &str) -> Result<(), KettenEnde> {
        let ak = self.arbeitskopie()?;
        stand::kandidat_pruefen(&ak, &self.basis_hash, candidate)
            .map_err(|f| KettenEnde::Fehler(format!("candidate_mismatch: {f}")))
    }

    /// Plan holen: ein Versuch, bei ungueltiger Ausgabe genau ein weiterer.
    fn planen(&mut self) -> Result<Plan, KettenEnde> {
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
    fn warte_auf_plan_freigabe(&mut self) -> Result<Option<String>, KettenEnde> {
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
    fn umsetzen(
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
    fn umsetzen_mit_pfaden(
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

    fn wellen_zustand_speichern(&self, zustand: &WellenZustand) {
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
    fn wellen_umsetzen(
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
                let Some(ticket) = plan.tickets.iter().find(|t| &t.id == ticket_id) else {
                    return Err(KettenEnde::Fehler(format!(
                        "Wellenplan: unbekanntes Ticket {ticket_id}"
                    )));
                };
                impl_attempt += 1;
                wellen_zustand.setze_ticket(
                    welle.index,
                    ticket_id,
                    TicketWellenStatus::Running,
                    None,
                    None,
                    None,
                );
                self.wellen_zustand_speichern(wellen_zustand);
                self.fortschritt(&format!(
                    "Welle {}/{wellen_gesamt} (sequentiell): Ticket {} ({})",
                    welle.index, ticket.id, ticket.titel
                ));
                let prompt = prompts::umsetzer_fuer_ticket(
                    &self.marke,
                    &self.auftrag,
                    plan,
                    ticket,
                    welle.index,
                    wellen_gesamt,
                    ui_profil,
                    standards,
                    plan_hinweis,
                );
                let wahl = self.wahl_fuer(&self.rollen.implement, || {
                    anfrage(
                        RouterSchritt::Implement,
                        impl_attempt,
                        None,
                        Anlass::Initial,
                        None,
                        None,
                    )
                });
                match self.umsetzen_mit_pfaden(
                    KettenSchritt::Implement,
                    impl_attempt,
                    &ticket.write_paths,
                    prompt,
                    &wahl,
                ) {
                    Ok((schritt, rolle, router_wahl)) => {
                        wellen_zustand.setze_ticket(
                            welle.index,
                            ticket_id,
                            TicketWellenStatus::Done,
                            Some(schritt.step_run_id.as_str().to_owned()),
                            None,
                            None,
                        );
                        self.wellen_zustand_speichern(wellen_zustand);
                        letzter_builder = Some((schritt, rolle, router_wahl));
                    }
                    Err(fehler) => {
                        wellen_zustand.setze_ticket(
                            welle.index,
                            ticket_id,
                            TicketWellenStatus::Failed,
                            None,
                            None,
                            Some(format!("{fehler:?}")),
                        );
                        wellen_zustand.setze_welle(welle.index, TicketWellenStatus::Failed);
                        self.wellen_zustand_speichern(wellen_zustand);
                        return Err(fehler);
                    }
                }
            }
            wellen_zustand.setze_welle(welle.index, TicketWellenStatus::Done);
            self.wellen_zustand_speichern(wellen_zustand);
        }

        letzter_builder.ok_or_else(|| {
            KettenEnde::Fehler("Wellenplan enthält keine ausführbaren Tickets".to_owned())
        })
    }

    /// Fuehrt mehrere paarweise disjunkte Tickets einer Welle ueber `std::thread::scope`
    /// in isolierten `GitWorktree`s parallel aus und mergt sie danach deterministisch in
    /// stabiler Ticket-Reihenfolge in die Ketten-Arbeitskopie (Konflikt -> Abbruch +
    /// garantierter Cleanup ueber [`WellenWorktreeWache`]).
    #[allow(clippy::too_many_arguments)]
    fn welle_parallel_ausfuehren(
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
            welle.index,
        )
        .map_err(|f| KettenEnde::Fehler(f.to_string()))?;
        wache.registriere_temp_wurzel(wt_wurzel.clone());

        let (merge_id, merge_branch) = wellen::temp_worktree_namen(welle.index, "merge")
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
            wellen::wellen_basis_vorbereiten(merge_wt.baum(), Some(&ziel_ak), welle.index)
                .map_err(|f| KettenEnde::Fehler(f.to_string()))?;
        let merge_wt_idx = wache.registriere_worktree(merge_wt);

        struct ParallelerAuftrag {
            ticket: super::plan::Ticket,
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

        let mut auftraege: Vec<ParallelerAuftrag> = Vec::with_capacity(welle.tickets.len());
        for ticket_id in &welle.tickets {
            self.vor_schritt()?;
            let Some(ticket) = plan.tickets.iter().find(|t| &t.id == ticket_id).cloned() else {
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

            let (wt_id, wt_branch) = wellen::temp_worktree_namen(welle.index, &ticket.id)
                .map_err(|f| KettenEnde::Fehler(f.to_string()))?;
            let wt = GitWorktree::anlegen_ab(
                &wt_wurzel,
                &wt_id,
                &self.cwd,
                Some(&wt_branch),
                self.run_id.as_str(),
                &wave_base_commit,
            )
            .map_err(|f| KettenEnde::Fehler(format!("Ticket-Worktree {}: {f}", ticket.id)))?;
            let wt_baum = wt.baum().to_path_buf();
            let wt_idx = wache.registriere_worktree(wt);

            let ticket_wc_id = workcopy_id_neu()
                .map_err(|f| KettenEnde::Fehler(format!("Ticket-Arbeitskopie: {f}")))?;
            wache.registriere_workcopy_dir(self.daten.wurzel.join("worktrees").join(&ticket_wc_id));

            let rest_budget = self.budget.map(|b| b.saturating_sub(self.kosten.bekannt));
            let ticket_umgebung = Umgebung {
                daten: &self.daten.wurzel,
                ledger: self.ledger(),
                programm: &self.programm,
                kette: self.run_id.as_str(),
                cwd: &wt_baum,
                workcopy_id: &ticket_wc_id,
                klasse: &self.klasse,
                lease_epoch: self.epoche,
                abbruch: &self.abbruch,
                preise: &self.preise,
            };
            let vorbereitet = schritt::vorbereiten(
                &ticket_umgebung,
                "implement",
                &rolle,
                &self.zugriff,
                rest_budget,
            )
            .map_err(|f| KettenEnde::Fehler(format!("Schrittfreigabe: {f}")))?;
            let grant = vorbereitet.schritt.clone();

            self.ereignis(Payload::ChainStepStarted(KetteSchrittGestartet {
                step: KettenSchritt::Implement,
                attempt,
                step_run_id: Some(grant.step_run_id.as_str().to_owned()),
                grant_sha256: Some(grant.grant_sha256.clone()),
                role_spec: role_spec.clone(),
            }))?;

            wellen_zustand.setze_ticket(
                welle.index,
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
                welle.index,
                wellen_gesamt,
                ui_profil,
                standards,
                plan_hinweis,
            );

            auftraege.push(ParallelerAuftrag {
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
            });
        }

        self.fortschritt(&format!(
            "Welle {}/{wellen_gesamt} (parallel, {} Worktrees): {}",
            welle.index,
            auftraege.len(),
            welle.tickets.join(", ")
        ));
        self.wellen_zustand_speichern(wellen_zustand);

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

        let daten_wurzel = &self.daten.wurzel;
        let ledger = self.ledger();
        let programm = &self.programm;
        let kette_id = self.run_id.as_str();
        let klasse = self.klasse.as_str();
        let epoche = self.epoche;
        let abbruch = &self.abbruch;
        let preise = &self.preise;
        let frist = self.frist;
        let budget = self.budget;
        let budget_equiv = self.budget_equiv;
        let kosten_vorher = self.kosten;
        let wache_ref = &wache;
        let base_commit_ref = wave_base_commit.as_str();
        let hat_router = self.router.is_some();

        let ergebnisse: Vec<ParallelesErgebnis> = std::thread::scope(|scope| {
            let handles: Vec<_> = auftraege
                .into_iter()
                .map(|auftrag| {
                    scope.spawn(move || {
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
                        let mut laeuft =
                            match schritt::starten(&umgebung, auftrag.vorbereitet, auftrag.prompt, rest)
                            {
                                Ok(l) => l,
                                Err(f) => {
                                    return ParallelesErgebnis {
                                        ticket_id: auftrag.ticket.id,
                                        attempt: auftrag.attempt,
                                        grant: auftrag.grant,
                                        rolle: auftrag.rolle,
                                        router_wahl: auftrag.router_wahl,
                                        role_spec: auftrag.role_spec,
                                        wt_branch: auftrag.wt_branch,
                                        kosten: Kosten::default(),
                                        detail: None,
                                        failure_class: None,
                                        ausgang: TicketLaufErgebnis::StartFehler {
                                            text: f.text,
                                            aufgeraeumt: f.aufgeraeumt,
                                        },
                                    };
                                }
                            };
                        let ende = schritt::warten(&umgebung, &mut laeuft, &grenzen);
                        let aufgeraeumt = schritt::aufraeumen(&umgebung, &mut laeuft);
                        let ergebnis = schritt::ergebnis_lesen(
                            umgebung.ledger,
                            &auftrag.grant.step_run_id,
                            umgebung.preise,
                        );
                        let fehlerausgabe = schritt::llama_kategorie(&laeuft).map_or_else(
                            || schritt::fehlerausgabe(&laeuft),
                            |k| format!("llama:{k}"),
                        );
                        let failure_class = ergebnis
                            .failure
                            .as_ref()
                            .map(|f| f.class)
                            .filter(|_| hat_router);

                        if !aufgeraeumt.cgroup_leer {
                            return ParallelesErgebnis {
                                ticket_id: auftrag.ticket.id,
                                attempt: auftrag.attempt,
                                grant: auftrag.grant,
                                rolle: auftrag.rolle,
                                router_wahl: auftrag.router_wahl,
                                role_spec: auftrag.role_spec,
                                wt_branch: auftrag.wt_branch,
                                kosten: ergebnis.kosten,
                                detail: ergebnis.detail,
                                failure_class,
                                ausgang: TicketLaufErgebnis::CgroupFehler(
                                    aufgeraeumt.hinweis.unwrap_or_default(),
                                ),
                            };
                        }

                        let ende = if ende == Ende::Beendet
                            && ergebnis.zustand != "succeeded"
                            && (abbruch.ist_gesetzt() || abbruch_angefordert(daten_wurzel, kette_id))
                        {
                            Ende::Abbruch
                        } else {
                            ende
                        };

                        let ausgang = match ende {
                            Ende::Abbruch => TicketLaufErgebnis::Abbruch,
                            Ende::KettenZeit => TicketLaufErgebnis::Timeout(
                                "chain_time",
                                format!(
                                    "Die Kettenzeit ist im Ticket {} abgelaufen",
                                    auftrag.ticket.id
                                ),
                            ),
                            Ende::Budget => TicketLaufErgebnis::Timeout(
                                "budget",
                                format!(
                                    "Das Budget wurde im Ticket {} überschritten",
                                    auftrag.ticket.id
                                ),
                            ),
                            Ende::UnbekannteKosten => TicketLaufErgebnis::Timeout(
                                "unknown_cost",
                                format!(
                                    "Die Kosten im Ticket {} sind unbekannt, ein Budget ist gesetzt",
                                    auftrag.ticket.id
                                ),
                            ),
                            Ende::Beendet if ergebnis.zustand == "succeeded" => {
                                // Per-Ticket-Scope-Pruefung + Uebernahme in den isolierten Worktree + Commit.
                                let leer_stand = KandidatStand {
                                    entries: Vec::new(),
                                    ignored: Vec::new(),
                                };
                                match Arbeitskopie::oeffnen(
                                    daten_wurzel,
                                    &auftrag.ticket_wc_id,
                                    &auftrag.wt_baum,
                                ) {
                                    Ok(mut ticket_ak) => {
                                        match stand::schritt_pfade_pruefen(
                                            &ticket_ak,
                                            &leer_stand,
                                            &auftrag.ticket.write_paths,
                                        ) {
                                            Ok(()) => {
                                                if let Err(f) = ticket_ak.uebernehmen(false) {
                                                    TicketLaufErgebnis::Fehler(format!(
                                                        "Ticket {}: Übernahme in Worktree fehlgeschlagen: {f}",
                                                        auftrag.ticket.id
                                                    ))
                                                } else if let Some(wt) =
                                                    wache_ref.worktree(auftrag.wt_idx)
                                                {
                                                    match wellen::ticket_worktree_committen(
                                                        wt,
                                                        &auftrag.ticket.id,
                                                    )
                                                    .and_then(|_| {
                                                        wellen::ticket_worktree_pfade_pruefen(
                                                            wt,
                                                            base_commit_ref,
                                                            &auftrag.ticket.write_paths,
                                                        )
                                                    }) {
                                                        Ok(pfade) => TicketLaufErgebnis::Ok {
                                                            gepruefte_pfade: pfade,
                                                        },
                                                        Err(WellenFehler::Pfadverstoss(v)) => {
                                                            TicketLaufErgebnis::Pfadverstoss(v)
                                                        }
                                                        Err(f) => TicketLaufErgebnis::Fehler(
                                                            f.to_string(),
                                                        ),
                                                    }
                                                } else {
                                                    TicketLaufErgebnis::Fehler(
                                                        "interner Fehler: Worktree-Index fehlt"
                                                            .to_owned(),
                                                    )
                                                }
                                            }
                                            Err(SchrittPfadFehler::Verstoss(v)) => {
                                                TicketLaufErgebnis::Pfadverstoss(v.to_string())
                                            }
                                            Err(SchrittPfadFehler::Ermittlung(f)) => {
                                                TicketLaufErgebnis::Fehler(f)
                                            }
                                        }
                                    }
                                    Err(ArbeitskopieFehler::Fehlt(_)) => TicketLaufErgebnis::Ok {
                                        gepruefte_pfade: Vec::new(),
                                    },
                                    Err(f) => TicketLaufErgebnis::Fehler(format!(
                                        "Ticket-Arbeitskopie {}: {f}",
                                        auftrag.ticket.id
                                    )),
                                }
                            }
                            Ende::Beendet => match ergebnis.status {
                                Some(LaufEndStatus::Timeout) => TicketLaufErgebnis::Fehler(format!(
                                    "Der Ticket-Lauf {} hat das Zeitlimit erreicht",
                                    auftrag.ticket.id
                                )),
                                Some(LaufEndStatus::Killed) => TicketLaufErgebnis::Abbruch,
                                _ => {
                                    let zusatz =
                                        if fehlerausgabe.is_empty() || ergebnis.failure.is_some() {
                                            String::new()
                                        } else {
                                            format!(": {fehlerausgabe}")
                                        };
                                    let ursache = ergebnis.failure.as_ref().map_or_else(
                                        String::new,
                                        |f| {
                                            format!(
                                                ". Ursache: {}",
                                                crate::fehlermeldung::meldung_absolut(f)
                                            )
                                        },
                                    );
                                    TicketLaufErgebnis::Fehler(format!(
                                        "Ticket {} endete mit Zustand {}{zusatz}{ursache}",
                                        auftrag.ticket.id, ergebnis.zustand
                                    ))
                                }
                            },
                        };

                        ParallelesErgebnis {
                            ticket_id: auftrag.ticket.id,
                            attempt: auftrag.attempt,
                            grant: auftrag.grant,
                            rolle: auftrag.rolle,
                            router_wahl: auftrag.router_wahl,
                            role_spec: auftrag.role_spec,
                            wt_branch: auftrag.wt_branch,
                            kosten: ergebnis.kosten,
                            detail: ergebnis.detail,
                            failure_class,
                            ausgang,
                        }
                    })
                })
                .collect();

            handles
                .into_iter()
                .map(|h| match h.join() {
                    Ok(erg) => Ok(erg),
                    Err(_) => Err(KettenEnde::Fehler(
                        "Paralleler Ticket-Thread abgebrochen (Panik)".to_owned(),
                    )),
                })
                .collect::<Result<Vec<_>, KettenEnde>>()
        })?;

        let mut erster_fehler: Option<KettenEnde> = None;
        let mut ticket_branches: Vec<(String, String)> = Vec::with_capacity(ergebnisse.len());
        let mut letzter_builder: Option<(schritt::Schritt, Rolle, Option<Wahl>)> = None;

        for erg in ergebnisse {
            self.kosten = self.kosten.plus(erg.kosten);
            self.schritt_rolle = erg.role_spec.clone();
            match erg.ausgang {
                TicketLaufErgebnis::Ok { gepruefte_pfade } => {
                    self.schritt_beendet(
                        KettenSchritt::Implement,
                        erg.attempt,
                        Some(&erg.grant),
                        KettenAusgang::Ok,
                        None,
                        None,
                    )?;
                    wellen_zustand.setze_ticket(
                        welle.index,
                        &erg.ticket_id,
                        TicketWellenStatus::Done,
                        Some(erg.grant.step_run_id.as_str().to_owned()),
                        Some(erg.wt_branch.clone()),
                        Some(format!("{} Pfad(e) vorgeprüft", gepruefte_pfade.len())),
                    );
                    ticket_branches.push((erg.ticket_id, erg.wt_branch));
                    letzter_builder = Some((erg.grant, erg.rolle, erg.router_wahl));
                    if let Err(ende) = self.kosten_pruefen("implement", erg.detail.as_deref())
                        && erster_fehler.is_none()
                    {
                        erster_fehler = Some(ende);
                    }
                }
                TicketLaufErgebnis::StartFehler { text, aufgeraeumt } => {
                    if !aufgeraeumt {
                        self.aufgeraeumt = false;
                    }
                    self.schritt_beendet(
                        KettenSchritt::Implement,
                        erg.attempt,
                        Some(&erg.grant),
                        KettenAusgang::Error,
                        None,
                        None,
                    )?;
                    wellen_zustand.setze_ticket(
                        welle.index,
                        &erg.ticket_id,
                        TicketWellenStatus::Failed,
                        None,
                        None,
                        Some(text.clone()),
                    );
                    if erster_fehler.is_none() {
                        erster_fehler = Some(KettenEnde::Fehler(text));
                    }
                }
                TicketLaufErgebnis::CgroupFehler(hinweis) => {
                    self.aufgeraeumt = false;
                    self.schritt_beendet(
                        KettenSchritt::Implement,
                        erg.attempt,
                        Some(&erg.grant),
                        KettenAusgang::Error,
                        None,
                        None,
                    )?;
                    let meldung = format!(
                        "Aufräumen nach Ticket {} fehlgeschlagen: {hinweis}",
                        erg.ticket_id
                    );
                    wellen_zustand.setze_ticket(
                        welle.index,
                        &erg.ticket_id,
                        TicketWellenStatus::Failed,
                        None,
                        None,
                        Some(meldung.clone()),
                    );
                    if erster_fehler.is_none() {
                        erster_fehler = Some(KettenEnde::Fehler(meldung));
                    }
                }
                TicketLaufErgebnis::Abbruch => {
                    self.schritt_beendet(
                        KettenSchritt::Implement,
                        erg.attempt,
                        Some(&erg.grant),
                        KettenAusgang::Cancelled,
                        None,
                        None,
                    )?;
                    wellen_zustand.setze_ticket(
                        welle.index,
                        &erg.ticket_id,
                        TicketWellenStatus::Failed,
                        None,
                        None,
                        Some("abgebrochen".to_owned()),
                    );
                    if erster_fehler.is_none() {
                        erster_fehler = Some(KettenEnde::Abgebrochen);
                    }
                }
                TicketLaufErgebnis::Timeout(grund, text) => {
                    self.schritt_beendet(
                        KettenSchritt::Implement,
                        erg.attempt,
                        Some(&erg.grant),
                        KettenAusgang::Timeout,
                        None,
                        None,
                    )?;
                    wellen_zustand.setze_ticket(
                        welle.index,
                        &erg.ticket_id,
                        TicketWellenStatus::Failed,
                        None,
                        None,
                        Some(text.clone()),
                    );
                    if erster_fehler.is_none() {
                        erster_fehler = Some(KettenEnde::Timeout(grund, text));
                    }
                }
                TicketLaufErgebnis::Pfadverstoss(v) => {
                    self.schritt_beendet(
                        KettenSchritt::Implement,
                        erg.attempt,
                        Some(&erg.grant),
                        KettenAusgang::PathViolation,
                        None,
                        None,
                    )?;
                    let meldung = format!("path_violation: {v}");
                    wellen_zustand.setze_ticket(
                        welle.index,
                        &erg.ticket_id,
                        TicketWellenStatus::Failed,
                        None,
                        None,
                        Some(meldung.clone()),
                    );
                    if erster_fehler.is_none() {
                        erster_fehler = Some(KettenEnde::Fehler(meldung));
                    }
                }
                TicketLaufErgebnis::Fehler(text) => {
                    self.schritt_beendet_mit_klasse(
                        KettenSchritt::Implement,
                        erg.attempt,
                        Some(&erg.grant),
                        KettenAusgang::Error,
                        None,
                        None,
                        erg.failure_class,
                    )?;
                    wellen_zustand.setze_ticket(
                        welle.index,
                        &erg.ticket_id,
                        TicketWellenStatus::Failed,
                        None,
                        None,
                        Some(text.clone()),
                    );
                    if erster_fehler.is_none() {
                        erster_fehler = Some(KettenEnde::Fehler(text));
                    }
                }
            }
        }

        if let Some(fehler) = erster_fehler {
            wellen_zustand.setze_welle(welle.index, TicketWellenStatus::Failed);
            self.wellen_zustand_speichern(wellen_zustand);
            wache.aufraeumen();
            return Err(fehler);
        }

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
            &wave_base_commit,
            &ticket_branches,
            &erlaubte_wellen_pfade,
            &ziel_ak,
        ) {
            Ok(gemergte_pfade) => {
                for (ticket_id, _) in &ticket_branches {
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

    /// Pruefen: ignorierte Eintraege entfernen, Basis und Kandidat festhalten, die
    /// Pruefbefehle ausfuehren.
    fn pruefen(&mut self, runde: u64) -> Result<Pruefstand, KettenEnde> {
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
        let entfernt = {
            // Kurz warten: ein lesender Zugriff von aussen (etwa eine Vorschau der
            // Arbeitsflaeche) haelt die Sperre nur Augenblicke.
            let ende = Instant::now() + Duration::from_secs(5);
            let sperre = loop {
                match ak.sperren() {
                    Ok(s) => break s,
                    Err(ArbeitskopieFehler::Gesperrt) if Instant::now() < ende => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(f) => {
                        return Err(fehler_ende(
                            self,
                            KettenEnde::Fehler(format!("Arbeitskopie gesperrt: {f}")),
                            None,
                        ));
                    }
                }
            };
            stand::ignorierte_entfernen(&ak, &sperre)
                .map_err(|f| fehler_ende(self, KettenEnde::Fehler(f.to_string()), None))?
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
        let pid_ordner = self.pruef_pid_ordner();
        let ergebnis_ordner = ketten_verzeichnis(&self.daten.wurzel, self.run_id.as_str())
            .map_err(KettenEnde::Fehler)?
            .join("checks");
        let mut ergebnisse: Vec<(String, super::pruefung::PruefErgebnis)> = Vec::new();
        let mut host: Vec<HostBefund> = Vec::new();
        for (nr, pruefung) in self.pruefdefinition.pruefungen.clone().iter().enumerate() {
            if self.abbruch.ist_gesetzt() {
                let _ = self.schritt_beendet(
                    KettenSchritt::Check,
                    runde,
                    None,
                    KettenAusgang::Cancelled,
                    Some(candidate.clone()),
                    ignoriert,
                );
                return Err(KettenEnde::Abgebrochen);
            }
            if self.rest().is_zero() {
                let _ = self.schritt_beendet(
                    KettenSchritt::Check,
                    runde,
                    None,
                    KettenAusgang::Timeout,
                    Some(candidate.clone()),
                    ignoriert,
                );
                return Err(KettenEnde::Timeout(
                    "chain_time",
                    "Die Kettenzeit ist beim Prüfen abgelaufen".to_owned(),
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
                arbeitskopie: &ak,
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
                        candidate_sha256: candidate.clone(),
                    }))?;
                    if !e.gruen() {
                        host.push(HostBefund::PruefungRot {
                            label: pruefung.label.clone(),
                        });
                    }
                    ergebnisse.push((pruefung.label.clone(), e));
                }
                Err(PruefFehler::Abgebrochen) => {
                    self.aufraeumen_der_pruefung_pruefen(&pid_ordner);
                    let _ = self.schritt_beendet(
                        KettenSchritt::Check,
                        runde,
                        None,
                        KettenAusgang::Cancelled,
                        Some(candidate.clone()),
                        ignoriert,
                    );
                    return Err(KettenEnde::Abgebrochen);
                }
                Err(PruefFehler::Infrastruktur(text)) => {
                    self.aufraeumen_der_pruefung_pruefen(&pid_ordner);
                    let _ = self.schritt_beendet(
                        KettenSchritt::Check,
                        runde,
                        None,
                        KettenAusgang::Error,
                        Some(candidate.clone()),
                        ignoriert,
                    );
                    return Err(KettenEnde::Fehler(format!(
                        "Prüf-Infrastrukturfehler bei {}: {text}",
                        pruefung.label
                    )));
                }
            }
        }
        // Kette der Pruefung: der Kandidat ist derselbe geblieben.
        if let Err(f) = stand::kandidat_pruefen(&ak, &self.basis_hash, &candidate) {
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
        // Der Diff entsteht hier: die Sperre ist gehalten und der Kandidat gerade als
        // derselbe bestaetigt, er gehoert also zu genau dem Stand, den die Pruefung sah.
        // Fehler bei einem Pfad stehen als Vermerk im Block und brechen nichts ab.
        let diff = diffblock::sammeln(&ak, &mom.stand.entries);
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

    fn pruef_pid_ordner(&self) -> PathBuf {
        ketten_verzeichnis(&self.daten.wurzel, self.run_id.as_str())
            .map(|o| o.join("checks-pid"))
            .unwrap_or_default()
    }

    /// Bleibt nach einem Pruef-Fehler eine PID-Datei stehen, ist die Pruef-cgroup
    /// nicht bestaetigt entfernt: die Reservierung bleibt.
    fn aufraeumen_der_pruefung_pruefen(&mut self, pid_ordner: &Path) {
        let uebrig = std::fs::read_dir(pid_ordner)
            .map(|mut d| d.next().is_some())
            .unwrap_or(false);
        if uebrig {
            self.aufgeraeumt = false;
        }
    }

    /// Review: ein Versuch, bei ungueltiger Ausgabe genau ein weiterer.
    fn review(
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
    fn router_ereignis(&self) -> Option<KettenRouter> {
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
    fn check_fix_wahl(&self, umsetzer: Option<&Wahl>) -> RollenWahl {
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
    fn reparatur_wahl(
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

    fn fast_plan(&mut self) -> Result<Plan, KettenEnde> {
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

    fn fast_review(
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

    fn lauf(&mut self) -> Result<(), KettenEnde> {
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
            let ticket_id = plan.tickets[0].id.clone();
            wellen_zustand.setze_welle(1, TicketWellenStatus::Running);
            wellen_zustand.setze_ticket(
                1,
                &ticket_id,
                TicketWellenStatus::Running,
                None,
                None,
                None,
            );
            self.wellen_zustand_speichern(&wellen_zustand);
            let prompt = prompts::umsetzer_mit_hinweis(
                &self.marke,
                &self.auftrag,
                &plan,
                ui_profil.as_deref(),
                standards.as_deref(),
                plan_hinweis.as_deref(),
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
            match self.umsetzen(KettenSchritt::Implement, 1, &plan, prompt, &wahl) {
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
                    self.wellen_zustand_speichern(&wellen_zustand);
                    erg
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
                    self.wellen_zustand_speichern(&wellen_zustand);
                    return Err(fehler);
                }
            }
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
                    self.fortschritt(&format!(
                        "Pre-Review-Gate: Prüfbefehle rot -> CheckFix {versuch}/{} beim Implementer (kein Reviewer-LLM)",
                        self.max_check_fixes
                    ));
                    let prompt = prompts::check_fix(
                        &self.marke,
                        &self.auftrag,
                        &plan,
                        &pruefstand.ergebnisse,
                        &pruefstand.host,
                        versuch,
                        self.max_check_fixes,
                    );
                    let wahl = self.check_fix_wahl(builder_wahl.as_ref());
                    let repair_attempt = check_fixes + reparaturen + 1;
                    (builder_run, builder_rolle, builder_wahl) =
                        self.umsetzen(KettenSchritt::Repair, repair_attempt, &plan, prompt, &wahl)?;
                    check_fixes += 1;
                    continue;
                }
                PreReviewGate::Erschoepft => {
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
                    pause("ready.before");
                    self.basis_pruefen()?;
                    self.kandidat_pruefen(&pruefstand.candidate)?;
                    pause("ready.checked");
                    self.vor_ende()?;
                    self.ereignis(Payload::ChainReady(KetteBereit {
                        verdict: KettenUrteil::ChangesRemaining,
                        candidate_sha256: pruefstand.candidate.clone(),
                        changed_paths: pruefstand
                            .pfade
                            .iter()
                            .take(MAX_PFADE_EREIGNIS)
                            .cloned()
                            .collect(),
                        repairs: check_fixes + reparaturen,
                        note: Some(note),
                    }))?;
                    self.geaenderte = pruefstand.pfade.len();
                    self.urteil = Some(KettenUrteil::ChangesRemaining);
                    pause("ready.after");
                    return Ok(());
                }
                PreReviewGate::WeiterZumReview => {}
            }
            review_runde += 1;
            let (modell, reviewer) = if self.profil == KettenProfil::Fast {
                self.fast_review(&plan, &pruefstand)?
            } else {
                self.review(&plan, &pruefstand, review_runde, builder_wahl.as_ref())?
            };
            pause("review.done");
            // Nach dem Review: Basis und Kandidat unveraendert.
            self.basis_pruefen()?;
            self.kandidat_pruefen(&pruefstand.candidate)?;
            let entscheidung = urteil(&Entscheidung {
                modell: &modell,
                host: &pruefstand.host,
                pruefbefehle: self.pruefdefinition.pruefungen.len(),
                reparaturen,
                max_reparaturen: self.max_repairs,
            });
            let host_teil =
                HostTeil {
                    chain_run_id: self.run_id.as_str().to_owned(),
                    round: review_runde,
                    plan_sha256: plan.plan_sha256.clone(),
                    candidate_sha256: pruefstand.candidate.clone(),
                    prev_review_sha256: match &vorheriges {
                        Some(dok) => Some(hash_wert(dok).map_err(|f| {
                            KettenEnde::Fehler(format!("Review nicht hashbar: {f}"))
                        })?),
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
                    builder: akteur(&builder_rolle, builder_run.step_run_id.as_str()),
                    reviewer,
                };
            let dokument = review_dokument(&host_teil, &modell, &pruefstand.host, entscheidung)
                .map_err(KettenEnde::Fehler)?;
            self.ereignis(Payload::ReviewRecorded(ReviewAufgezeichnet {
                review: dokument.clone(),
            }))?;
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
                            &plan,
                            &modell,
                            &pruefstand.ergebnisse,
                            &pruefstand.host,
                        );
                        (builder_run, builder_rolle, builder_wahl) = self.umsetzen(
                            KettenSchritt::Repair,
                            check_fixes + reparaturen,
                            &plan,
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
                        "Mängel bleiben; die Reparatur ist abgeschaltet (--max-repairs 0)"
                            .to_owned()
                    } else {
                        "Mängel bleiben nach der Reparatur".to_owned()
                    }),
                ),
            };
            // Modus auto: eine blockierte Eskalation vor einer Reparatur auf
            // gleicher Stufe (O1) steht als Hinweis vorn in der Notiz.
            let note = match (self.eskalation_hinweis, note) {
                (Some(g), Some(n)) => Some(format!("escalation_blocked({g}); {n}")),
                (Some(g), None) => Some(format!("escalation_blocked({g})")),
                (None, n) => n,
            };
            // Bei Ready: Basis und Kandidat noch einmal.
            pause("ready.before");
            self.basis_pruefen()?;
            self.kandidat_pruefen(&pruefstand.candidate)?;
            pause("ready.checked");
            // Unmittelbar vor dem Anhaengen: Abbruch und Frist, nach den Hashes.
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
                repairs: check_fixes + reparaturen,
                note,
            }))?;
            self.geaenderte = pruefstand.pfade.len();
            self.urteil = Some(verdict);
            pause("ready.after");
            return Ok(());
        }
    }

    /// Jedes Ende: Aufraeumen bestaetigen, `run_finished`, Reservierung freigeben.
    fn abschliessen(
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
        let (status, exit_code, detail) = match (&ende, nachweis.is_some()) {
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
            (Err(KettenEnde::Fehler(text)), _) => {
                (LaufEndStatus::Error, None, text.clone())
            }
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
        // Modus auto: endet die Kette nach einer blockierten Eskalation (O1) ohne
        // `chain_ready`, haelt das Detail von `run_finished` den Grund fest.
        let detail = match (&ende, self.eskalation_hinweis) {
            (Err(_), Some(grund)) => format!("{detail}; escalation_blocked({grund})"),
            _ => detail,
        };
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_wird_ohne_gleitkomma_in_mikro_usd_geparst() {
        assert_eq!(budget_parsen("1").unwrap(), 1_000_000);
        assert_eq!(budget_parsen("0.5").unwrap(), 500_000);
        assert_eq!(budget_parsen("0.000001").unwrap(), 1);
        assert_eq!(budget_parsen("12.345678").unwrap(), 12_345_678);
        assert_eq!(budget_parsen(".25").unwrap(), 250_000);
        assert_eq!(budget_parsen("0").unwrap(), 0);
        for kaputt in [
            "",
            ".",
            "-1",
            "1e3",
            "1.0000001",
            "abc",
            "1,5",
            "1.2.3",
            "9999999999999",
        ] {
            assert!(budget_parsen(kaputt).is_err(), "{kaputt}");
        }
    }

    #[test]
    fn fortschrittszeile_filtert_pruefdefinitionstext() {
        let zeile = fortschritt_zeile(
            "check: build\x1b[2J\x1b]52;c;ZXZpbA==\x07\u{9b}31m\u{202e}\nchain: erfunden\r",
        );
        assert!(
            !zeile.chars().any(|c| c.is_control() || c == '\u{202e}'),
            "{zeile:?}"
        );
        assert!(zeile.starts_with("chain: check: build"), "{zeile:?}");
        assert!(zeile.contains("\\nchain: erfunden"), "{zeile:?}");
    }

    #[test]
    fn route_kennt_auto_und_fixed_mit_standard_auto() {
        assert_eq!(Route::default(), Route::Auto);
        assert_eq!(Route::parsen("auto"), Ok(Route::Auto));
        assert_eq!(Route::parsen("fixed"), Ok(Route::Fixed));
        assert!(Route::parsen("Auto").unwrap_err().contains("--route"));
    }

    #[test]
    fn blockierte_entscheidung_im_lauf_endet_nach_dem_grund() {
        for grund in [
            "over_budget_usd",
            "over_budget_equiv",
            "no_reviewer_in_budget",
        ] {
            assert!(matches!(
                blockiert_ende("review", grund),
                KettenEnde::Timeout("budget", ref t) if t.contains(grund) && t.contains("review")
            ));
        }
        for grund in ["unknown_cost_usd", "unknown_cost_equiv"] {
            assert!(matches!(
                blockiert_ende("implement", grund),
                KettenEnde::Timeout("unknown_cost", _)
            ));
        }
        assert!(matches!(
            blockiert_ende("implement", "no_candidate"),
            KettenEnde::Fehler(ref t) if t.contains("kein geeigneter Eintrag")
        ));
    }

    #[test]
    fn schrittnamen_sind_die_vertragswerte() {
        assert_eq!(schritt_name(KettenSchritt::Plan), "plan");
        assert_eq!(schritt_name(KettenSchritt::Repair), "repair");
    }

    #[test]
    fn sperre_nach_rate_limited_haelt_mindestens_retry_after_und_abkuehlzeit() {
        let jetzt = Instant::now();
        let mut f = LaufFehler::neu(FehlerKlasse::RateLimited, "deepseek");
        f.retry_after_ms = Wert::Bekannt(120_000);
        // Retry-After 120 s gegen cooldown 60 s: das Maximum gilt.
        assert_eq!(
            sperr_ende(&f, Some(60_000), None, 1, jetzt),
            SperrBis::Zeit(jetzt + Duration::from_secs(120))
        );
        f.retry_after_ms = Wert::Bekannt(10_000);
        assert_eq!(
            sperr_ende(&f, Some(60_000), None, 1, jetzt),
            SperrBis::Zeit(jetzt + Duration::from_secs(60))
        );
        // Ohne Angabe in beiden: die Standardabkuehlzeit.
        f.retry_after_ms = Wert::Unbekannt;
        assert_eq!(
            sperr_ende(&f, None, None, 1, jetzt),
            SperrBis::Zeit(jetzt + ABKUEHLUNG_STANDARD)
        );
        // Die anderen Klassen.
        let k = |c| LaufFehler::neu(c, "x");
        assert_eq!(
            sperr_ende(&k(FehlerKlasse::Billing), None, None, 7, jetzt),
            SperrBis::Kettenende
        );
        assert_eq!(
            sperr_ende(&k(FehlerKlasse::Overloaded), None, None, 7, jetzt),
            SperrBis::Schritt(7)
        );
        assert_eq!(
            sperr_ende(&k(FehlerKlasse::QuotaWindow), None, None, 7, jetzt),
            SperrBis::Kettenende
        );
    }

    #[test]
    fn mindest_rest_ist_fuenf_minuten_oder_ein_fuenftel_der_kettenzeit() {
        assert_eq!(
            mindest_rest_von(Duration::from_secs(600)),
            Duration::from_secs(300)
        );
        assert_eq!(
            mindest_rest_von(Duration::from_secs(1500)),
            Duration::from_secs(300)
        );
        assert_eq!(
            mindest_rest_von(Duration::from_secs(3600)),
            Duration::from_secs(720)
        );
    }

    #[test]
    fn pre_review_gate_steuert_checkfix_statt_reviewer_bei_rotem_check() {
        // Full-Profil + roter Check -> zuerst CheckFix 1, dann CheckFix 2, dann Erschoepft
        // (kein Reviewer-LLM auf rotem Build!).
        assert_eq!(
            pre_review_gate(KettenProfil::Full, true, 0, MAX_CHECK_FIXES_STANDARD),
            PreReviewGate::CheckFix { versuch: 1 }
        );
        assert_eq!(
            pre_review_gate(KettenProfil::Full, true, 1, MAX_CHECK_FIXES_STANDARD),
            PreReviewGate::CheckFix { versuch: 2 }
        );
        assert_eq!(
            pre_review_gate(KettenProfil::Full, true, 2, MAX_CHECK_FIXES_STANDARD),
            PreReviewGate::Erschoepft
        );

        // Konfigurierbar: max_check_fixes = 0 -> bei rotem Check sofort Erschoepft ohne Reviewer.
        assert_eq!(
            pre_review_gate(KettenProfil::Full, true, 0, 0),
            PreReviewGate::Erschoepft
        );

        // Full-Profil + gruener Check -> unabhaengiger Reviewer darf laufen (auch nach CheckFix).
        assert_eq!(
            pre_review_gate(KettenProfil::Full, false, 0, MAX_CHECK_FIXES_STANDARD),
            PreReviewGate::WeiterZumReview
        );
        assert_eq!(
            pre_review_gate(KettenProfil::Full, false, 2, MAX_CHECK_FIXES_STANDARD),
            PreReviewGate::WeiterZumReview
        );

        // Fast-Profil (hat ohnehin keinen Reviewer-LLM) -> unveraendert WeiterZumReview.
        assert_eq!(
            pre_review_gate(KettenProfil::Fast, true, 0, MAX_CHECK_FIXES_STANDARD),
            PreReviewGate::WeiterZumReview
        );
    }
}
