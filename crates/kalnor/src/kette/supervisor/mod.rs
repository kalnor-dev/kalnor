//! Der Ketten-Supervisor (`kalnor chain run`): ein eigener Lauf mit Backend
//! `chain`, der Planen, Umsetzen, Pruefen, Review und die eine Reparatur als
//! `kalnor run`-Kindprozesse mit Schrittfreigabe steuert (Spec "Planen" bis
//! "Budget und Grenzen", Uebergangstabelle).
//!
//! Aufbau: [`ausfuehren`] reserviert den Arbeitsordner, legt Owner-Datei und
//! Ledger-Lauf an und ruft den Ablauf ([`Kette::lauf`]). Jedes Ende fuehrt durch
//! [`Kette::abschliessen`]: Aufraeumen bestaetigen, `run_finished`, Reservierung nur
//! mit [`AufraeumNachweis`] freigeben.

mod ablauf;
mod ausfuehrung;
mod start;
#[cfg(test)]
mod tests;
mod wellen_lauf;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use kalnor_ledger::EventStore;
use kalnor_ledger::preise::PreisTabelle;
use kalnor_lifecycle::Ablaeufe;
use kalnor_protocol::ereignis::{
    AuftragEingereicht, KettenRolle, KettenSchritt, KettenUrteil, LaufEndStatus, LaufGestartet,
};
use kalnor_protocol::{NeuesEreignis, Payload, RunId, Wert, ZugriffArt};
use kalnor_runner::Abbruch;
use kalnor_workcopy::workcopy_id_neu;

use crate::backend::Backend;
use crate::befehle::Daten;
use crate::fehler::Fehler;
use crate::kette::dateien::{Owner, ketten_verzeichnis};
use crate::kette::diffblock;
use crate::kette::pfadregel::plan_pfad_pruefen;
use crate::kette::pruefung::Pruefdefinition;
use crate::kette::reservierung::{
    AufraeumNachweis, Reservierung, ReservierungFehler, freigeben, reservieren,
};
use crate::kette::review::{Akteur, HostBefund};
use crate::kette::rollen::{Belegung, Rolle, Rollen, Ueberschreibung, pins_pruefen};
use crate::kette::router::Wahl;
use crate::kette::router_kontext::KettenKontext;
use crate::kette::schritt::{self, Kosten};
use crate::kette::stand::{self};
use crate::konfig;

use self::start::{
    AusfallInfo, Gesperrt, RESET_AUFSCHLAG, RollenWahl, SperrBis, anfrage, blockiert_ende,
    mindest_rest_von, router_vorlauf, sperr_ende, startpruefung, test_ausfall, test_wartezeit,
    waechter_starten, wahl_oder_grund,
};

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
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurueck, wenn `text` weder `auto` noch `fixed` ist.
    pub fn parsen(text: &str) -> Result<Route, String> {
        match text {
            "fixed" => Ok(Route::Fixed),
            "auto" => Ok(Route::Auto),
            _ => Err(format!(
                "--route: invalid value {text:?} (allowed: auto, fixed)"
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
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurueck, wenn `text` weder `full` noch `fast` ist.
    pub fn parsen(text: &str) -> Result<KettenProfil, String> {
        match text {
            "full" => Ok(KettenProfil::Full),
            "fast" => Ok(KettenProfil::Fast),
            _ => Err(format!(
                "--profile: invalid value {text:?} (allowed: full, fast)"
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
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn `text` keine gueltige nichtnegative USD-Dezimalzahl ist.
pub fn budget_parsen(text: &str) -> Result<u64, String> {
    betrag_parsen(text, "--budget-usd")
}

/// Parst `--budget-equiv-usd` wie [`budget_parsen`] (Budget auf den API-Gegenwert).
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn `text` keine gueltige nichtnegative USD-Dezimalzahl ist.
pub fn budget_equiv_parsen(text: &str) -> Result<u64, String> {
    betrag_parsen(text, "--budget-equiv-usd")
}

fn betrag_parsen(text: &str, flag: &str) -> Result<u64, String> {
    let fehler = || {
        format!(
            "{flag}: invalid amount {text:?} (expected a decimal amount in USD, \
             at most 6 decimal places)"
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
struct ValidierterStart {
    cwd: PathBuf,
    fast_write_paths: Vec<String>,
    rollen: Option<Rollen>,
    pins: [Option<Rolle>; 3],
}

fn ausfuehren_validieren(optionen: &Optionen) -> Result<ValidierterStart, Fehler> {
    if optionen.prompt.trim().is_empty() {
        return Err(bedienung("prompt missing (after -- or via --prompt-stdin)"));
    }
    if optionen.prompt.starts_with('-') {
        return Err(bedienung("prompt must not start with '-'"));
    }
    if !optionen.cwd.is_dir() {
        return Err(bedienung(format!(
            "--cwd is not a directory: {}",
            optionen.cwd.display()
        )));
    }
    if optionen.max_repairs > 1 {
        return Err(bedienung("--max-repairs only allows 0 or 1"));
    }
    if optionen.max_check_fixes > MAX_CHECK_FIXES_LIMIT {
        return Err(bedienung(format!(
            "max_check_fixes allows at most {MAX_CHECK_FIXES_LIMIT}"
        )));
    }
    if optionen.max_steps == 0 || optionen.timeout == 0 {
        return Err(bedienung(
            "--max-steps and --timeout must be greater than 0",
        ));
    }
    let cwd = std::fs::canonicalize(&optionen.cwd)?;
    if optionen.profil == KettenProfil::Full && !optionen.fast_write_paths.is_empty() {
        return Err(bedienung(
            "--write-path is only allowed with --profile fast",
        ));
    }
    let fast_write_paths = if optionen.profil == KettenProfil::Fast {
        fast_schreibpfade_aufloesen(&cwd, &optionen.fast_write_paths).map_err(bedienung)?
    } else {
        Vec::new()
    };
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
            crate::effort::pruefen_modell(rolle.backend, rolle.modell.as_deref(), stufe)
                .map_err(|f| bedienung(format!("--{name}-effort: {f}")))?;
            rolle.effort = Some(stufe.clone());
        }
    }
    Ok(ValidierterStart {
        cwd,
        fast_write_paths,
        rollen,
        pins,
    })
}

fn kette_reservieren(
    daten: &Daten,
    cwd: &Path,
    run_id: &RunId,
) -> Result<(Owner, Result<(), String>), Fehler> {
    let owner = Owner::aktuell(LEASE_EPOCHE).map_err(bedienung)?;
    owner
        .schreiben(&daten.wurzel, run_id.as_str())
        .map_err(bedienung)?;
    let cgroup_basis = kalnor_runner::LaufCgroup::erwarteter_pfad(
        run_id,
        Path::new(kalnor_runner::typen::CGROUP_WURZEL_STANDARD),
    )
    .map_err(|f| bedienung(format!("cannot determine own cgroup: {f}")))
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
    match reservieren(&daten.wurzel, cwd, &reservierung) {
        Ok(()) => Ok((owner, Ok(()))),
        Err(fehler @ (ReservierungFehler::Reserviert { .. } | ReservierungFehler::InBenutzung)) => {
            let _ = std::fs::remove_dir_all(
                ketten_verzeichnis(&daten.wurzel, run_id.as_str()).map_err(bedienung)?,
            );
            Ok((owner, Err(fehler.to_string())))
        }
        Err(fehler) => Err(bedienung(fehler.to_string())),
    }
}

struct KettenStartZustand {
    pruefdefinition: Pruefdefinition,
    basis_hash: String,
    router: Option<KettenKontext>,
    rollen: Rollen,
    workcopy_id: String,
}

fn kette_start_zustand(
    cwd: &Path,
    optionen: &Optionen,
    router_vorlauf: Option<KettenKontext>,
    mut rollen: Option<Rollen>,
    preise: &PreisTabelle,
) -> Result<KettenStartZustand, Fehler> {
    let pruefdefinition = super::pruefung::laden(cwd, &optionen.check_json).map_err(bedienung)?;
    if optionen.profil == KettenProfil::Fast && pruefdefinition.pruefungen.is_empty() {
        return Err(bedienung(
            "--profile fast requires at least one check command (--check-json or .kalnor/checks.json)",
        ));
    }
    let baum = stand::basis_baum_start(cwd).map_err(|f| {
        bedienung(format!(
            "{f} (working directory too large? limit 2 GiB or 200,000 files)"
        ))
    })?;
    let basis_hash = baum.sha256.clone();
    let router = match router_vorlauf {
        None => None,
        Some(mut kk) => {
            kk.merkmale.repo_files = Some(baum.dateien);
            kk.merkmale.repo_bytes = Some(baum.bytes);
            let start = startpruefung(&kk, preise).map_err(bedienung)?;
            rollen = Some(start);
            Some(kk)
        }
    };
    let rollen = rollen.ok_or_else(|| bedienung("internal error: no roles"))?;
    let workcopy_id = workcopy_id_neu().map_err(Fehler::Arbeitskopie)?;
    Ok(KettenStartZustand {
        pruefdefinition,
        basis_hash,
        router,
        rollen,
        workcopy_id,
    })
}

fn kette_im_ledger_starten(
    daten: &Daten,
    run_id: &RunId,
    actor: &str,
    cwd: &Path,
    workcopy_id: &str,
    optionen: &Optionen,
) -> Result<kalnor_ledger::Lease, Fehler> {
    daten.ledger.anhaengen(
        run_id,
        &NeuesEreignis {
            schema_version: 0,
            ts: konfig::jetzt_ts(),
            actor_id: actor.to_owned(),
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
        run_id,
        actor,
        LEASE_MS,
        actor,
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
            workcopy_id: Some(workcopy_id.to_owned()),
            effort: None,
        },
    )?)
}

pub(crate) fn ausfuehren(
    daten: &Daten,
    optionen: Optionen,
    abbruch: &Abbruch,
) -> Result<Ergebnis, Fehler> {
    let validiert = ausfuehren_validieren(&optionen)?;
    let cwd = validiert.cwd;
    let fast_write_paths = validiert.fast_write_paths;
    let rollen = validiert.rollen;
    let preise = konfig::preise_geladen()?;
    // Modus auto: Politik, Messwerte und Kontingent-Snapshot einmal vor dem Start.
    let router_vorlauf = match optionen.route {
        Route::Fixed => None,
        Route::Auto => Some(router_vorlauf(daten, &optionen, validiert.pins, &preise)?),
    };
    let programm = std::env::current_exe()?;
    let run_id = RunId::neu()?;

    let (owner, reservierung) = kette_reservieren(daten, &cwd, &run_id)?;
    if let Err(text) = reservierung {
        return Ok(Ergebnis::Abgelehnt(text));
    }
    let _ = owner;
    let nachweis_leer = AufraeumNachweis::bestaetigt(true, true, true)
        .ok_or_else(|| bedienung("internal error: cleanup proof"))?;
    let frei_geben = |daten: &Daten| {
        let _ = freigeben(&daten.wurzel, &cwd, run_id.as_str(), &nachweis_leer);
        if let Ok(ordner) = ketten_verzeichnis(&daten.wurzel, run_id.as_str()) {
            let _ = std::fs::remove_dir_all(ordner);
        }
    };
    let start_zustand = match kette_start_zustand(&cwd, &optionen, router_vorlauf, rollen, &preise)
    {
        Ok(zustand) => zustand,
        Err(fehler) => {
            frei_geben(daten);
            return Err(fehler);
        }
    };
    pause("start.before_ledger");
    let actor = konfig::lease_owner()?;
    let lease = match kette_im_ledger_starten(
        daten,
        &run_id,
        &actor,
        &cwd,
        &start_zustand.workcopy_id,
        &optionen,
    ) {
        Ok(lease) => lease,
        Err(fehler) => {
            frei_geben(daten);
            return Err(fehler);
        }
    };
    eprintln!("run: {run_id}");
    if lease.epoche != LEASE_EPOCHE {
        frei_geben(daten);
        return Err(bedienung("internal error: unexpected lease epoch"));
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
    let marke = kalnor_security::crypto::random_hex(8)?;
    let mut kette = kette_erstellen(
        daten,
        run_id,
        actor,
        lease.epoche,
        cwd,
        fast_write_paths,
        start_zustand,
        optionen,
        abbruch,
        preise,
        programm,
        marke,
    );
    let ende = kette.lauf();
    let ausgang = kette.abschliessen(ende, &waechter_stop, waechter);
    Ok(Ergebnis::Gelaufen(ausgang))
}

#[allow(clippy::too_many_arguments)]
fn kette_erstellen<'a>(
    daten: &'a Daten,
    run_id: RunId,
    actor: String,
    epoche: u64,
    cwd: PathBuf,
    fast_write_paths: Vec<String>,
    start_zustand: KettenStartZustand,
    optionen: Optionen,
    abbruch: &Abbruch,
    preise: PreisTabelle,
    programm: PathBuf,
    marke: String,
) -> Kette<'a> {
    Kette {
        daten,
        run_id,
        actor,
        epoche,
        cwd,
        workcopy_id: start_zustand.workcopy_id,
        klasse: optionen.klasse,
        zugriff: optionen.zugriff,
        rollen: start_zustand.rollen,
        router: start_zustand.router,
        profil: optionen.profil,
        fast_write_paths,
        pause_after_plan: optionen.pause_after_plan,
        schritt_rolle: None,
        eskalation_hinweis: None,
        pruefdefinition: start_zustand.pruefdefinition,
        basis_hash: start_zustand.basis_hash,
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
    }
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
            return Err("--write-path: at most 8 write paths allowed".to_owned());
        }
        return Ok(pfade);
    }
    let eintraege =
        std::fs::read_dir(cwd).map_err(|f| format!("working directory not readable: {f}"))?;
    let mut kandidaten = Vec::new();
    for eintrag in eintraege {
        let eintrag =
            eintrag.map_err(|f| format!("entry in working directory not readable: {f}"))?;
        let name = eintrag.file_name();
        let Some(name) = name.to_str() else {
            return Err(
                "--profile fast: non-UTF-8 filename in working directory; specify --write-path"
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
            "--profile fast: working directory has no non-hidden entries; specify with --write-path <PATH>"
                .to_owned(),
        );
    }
    if pfade.len() > 8 {
        return Err(format!(
            "--profile fast: working directory has {} top-level entries (max 8); limit allowed targets with --write-path <PATH>",
            pfade.len()
        ));
    }
    Ok(pfade)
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
