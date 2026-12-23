//! Die Unterbefehle von `kalnor chain`: `run`, `status`, `report`, `route`, `cancel`.

use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, StateStore};
use kalnor_protocol::ereignis::LaufEndStatus;
use kalnor_protocol::{Payload, RunId, Wert};
use kalnor_runner::Abbruch;
use serde_json::json;

use super::anzeige::{ist_kette, ketten_ids, status_json, status_text, zeile_json};
use super::auswertung::{self, kette_json};
use super::dateien::{
    Owner, OwnerLeben, PlanFreigabeFehler, abbruch_anfordern, abbruch_angefordert, plan_freigeben,
};
use super::reservierung::lesen_fuer;
use super::rollen::{Rolle, Ueberschreibung};
use super::router_kontext::{self, ErklaerFehler, Vorgaben};
use super::supervisor::{
    self, Ergebnis, KettenProfil, MAX_CHECK_FIXES_STANDARD, MAX_STEPS_STANDARD, Optionen, Route,
    TIMEOUT_STANDARD, budget_equiv_parsen, budget_parsen,
};
use super::wiederherstellung::kette_aufraeumen;
use crate::backend::Backend;
use crate::befehle::{daten_nur_lesen, daten_oeffnen, ist_terminal_zustand, prompt_von_stdin};
use crate::cli::{
    ChainCancelArgs, ChainProceedArgs, ChainReportArgs, ChainRouteArgs, ChainRunArgs,
    ChainStatusArgs,
};
use crate::fehler::Fehler;
use crate::konfig;

/// So lange wartet `chain cancel` auf das Ende der Kette.
const CANCEL_FRIST: Duration = Duration::from_secs(120);

fn rolle(text: &Option<String>, name: &str) -> Result<Option<Rolle>, Fehler> {
    match text {
        Some(t) => Rolle::parsen(t)
            .map(Some)
            .map_err(|f| Fehler::Bedienung(format!("chain run: --{name}: {f}"))),
        None => Ok(None),
    }
}

fn parse_run(text: &str) -> Result<RunId, Fehler> {
    RunId::parse(text).map_err(|_| Fehler::Bedienung(format!("ungültige Lauf-ID: {text}")))
}

/// `--max-tier` und `--allow-escalation` nach der Pruefung gegen die Politik.
type RouterGrenzen = (Option<u8>, Vec<(Backend, String)>);

/// Prueft die Router-Flags von `chain run`: Sie gelten nur mit `--route auto` (mit `fixed`
/// ein Bedienfehler mit Hinweis) und werden gegen die Politik geprueft (Stufenname oder
/// -nummer, Modelle der Leitern). Die Politik wird nur geladen, wenn ein Flag gesetzt ist.
fn router_grenzen(
    route: Route,
    max_tier: Option<&str>,
    allow_escalation: &[String],
    budget_equiv: bool,
) -> Result<RouterGrenzen, Fehler> {
    if route == Route::Fixed {
        return match router_kontext::nur_mit_auto(
            max_tier.is_some(),
            !allow_escalation.is_empty(),
            budget_equiv,
        ) {
            Some(f) => Err(Fehler::Bedienung(format!("chain run: {}", f.text))),
            None => Ok((None, Vec::new())),
        };
    }
    if max_tier.is_none() && allow_escalation.is_empty() {
        return Ok((None, Vec::new()));
    }
    let politik = router_kontext::politik_laden()
        .map_err(|f| Fehler::Bedienung(format!("chain run: {f}")))?;
    let stufe = match max_tier {
        Some(t) => Some(
            router_kontext::max_tier_parsen(&politik, t)
                .map_err(|f| Fehler::Bedienung(format!("chain run: {}", f.cli_text())))?,
        ),
        None => None,
    };
    let freigaben = router_kontext::freigaben_parsen(&politik, allow_escalation)
        .map_err(|f| Fehler::Bedienung(format!("chain run: {}", f.cli_text())))?;
    Ok((stufe, freigaben))
}

/// Loest die effektive Vertraulichkeitsklasse fuer `chain run` / `chain route` auf und
/// erzwingt die verbindliche Projekt-/Scope-Mindestklasse (Exit 3 bei Herabstufung).
fn ketten_klasse_fuer_cwd(
    befehl_name: &str,
    klasse_flag: Option<&str>,
    cwd_kanonisch: Option<&std::path::Path>,
) -> Result<String, Fehler> {
    let Some(cwd) = cwd_kanonisch else {
        return Ok(klasse_flag.unwrap_or("subscription").to_owned());
    };
    let vertr = konfig::projekt_vertraulichkeit(cwd)
        .map_err(|f| Fehler::Bedienung(format!("{befehl_name}: {f}")))?;
    if let Some(wert) = klasse_flag {
        if let Ok(gewaehlt) = konfig::klasse_parsen(wert)
            && let Some((mindest, quelle)) = &vertr.mindest_klasse
            && !gewaehlt.darf_klasse(*mindest)
        {
            return Err(Fehler::Vertraulichkeit(format!(
                "{befehl_name}: Arbeitsordner {} verlangt mindestens Klasse {} ({}); \
                 --class {wert} darf sie nicht herabstufen",
                cwd.display(),
                konfig::klasse_name(*mindest),
                quelle
            )));
        }
        return Ok(wert.to_owned());
    }
    let effektiv = vertr
        .mindest_klasse
        .map(|(k, _)| k)
        .or(vertr.standard_klasse)
        .unwrap_or(kalnor_sandbox::Vertraulichkeitsklasse::AboCli);
    Ok(konfig::klasse_name(effektiv).to_owned())
}

/// `kalnor chain run`.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei ungueltigen CLI-/Umgebungsparametern, Datenordner- oder Supervisor-Fehlern.
pub fn run(args: ChainRunArgs, abbruch: &Abbruch) -> Result<i32, Fehler> {
    let optionen = run_optionen(args)?;
    let daten = daten_oeffnen()?;
    match supervisor::ausfuehren(&daten, optionen, abbruch)? {
        Ergebnis::Abgelehnt(text) => {
            // Ablehnungsgruende nennen auch Projekt- und Pruefdefinitionstext: einzeilig.
            eprintln!(
                "chain run: {}",
                crate::terminal::terminal_sicher_zeile(&text)
            );
            Ok(5)
        }
        Ergebnis::Gelaufen(ausgang) => Ok(run_ausgang_ausgeben(&ausgang)),
    }
}

fn run_optionen(args: ChainRunArgs) -> Result<Optionen, Fehler> {
    let prompt = if args.prompt_stdin {
        prompt_von_stdin()?
    } else {
        args.prompt.join(" ")
    };
    let route = match &args.route {
        Some(t) => Route::parsen(t).map_err(Fehler::Bedienung)?,
        None => Route::default(),
    };
    let profil = match &args.profile {
        Some(t) => {
            KettenProfil::parsen(t).map_err(|f| Fehler::Bedienung(format!("chain run: {f}")))?
        }
        None => KettenProfil::default(),
    };
    let budget_equiv_micro_usd = match &args.budget_equiv_usd {
        Some(t) => Some(budget_equiv_parsen(t).map_err(Fehler::Bedienung)?),
        None => None,
    };
    let (max_tier, allow_escalation) = router_grenzen(
        route,
        args.max_tier.as_deref(),
        &args.allow_escalation,
        budget_equiv_micro_usd.is_some(),
    )?;
    let cwd_kanonisch = args
        .cwd
        .is_dir()
        .then(|| std::fs::canonicalize(&args.cwd).ok())
        .flatten();
    let klasse = ketten_klasse_fuer_cwd(
        "chain run",
        args.klasse.as_deref(),
        cwd_kanonisch.as_deref(),
    )?;
    let max_check_fixes = match std::env::var("KALNOR_CHAIN_MAX_CHECK_FIXES") {
        Ok(wert) if !wert.trim().is_empty() => wert.trim().parse::<u64>().map_err(|_| {
            Fehler::Bedienung(format!(
                "chain run: KALNOR_CHAIN_MAX_CHECK_FIXES muss eine ganze Zahl >= 0 sein (erhalten: {wert:?})"
            ))
        })?,
        _ => MAX_CHECK_FIXES_STANDARD,
    };
    Ok(Optionen {
        cwd: args.cwd,
        klasse,
        rollen: Ueberschreibung {
            plan: rolle(&args.plan, "plan")?,
            implement: rolle(&args.implement, "implement")?,
            review: rolle(&args.review, "review")?,
        },
        efforts: [args.plan_effort, args.implement_effort, args.review_effort],
        zugriff: args.zugriff.unwrap_or_else(|| "write".to_owned()),
        check_json: args.check_json,
        max_repairs: args.max_repairs.unwrap_or(1),
        max_check_fixes,
        budget_micro_usd: match &args.budget_usd {
            Some(t) => Some(budget_parsen(t).map_err(Fehler::Bedienung)?),
            None => None,
        },
        budget_equiv_micro_usd,
        max_tier,
        allow_escalation,
        route,
        profil,
        fast_write_paths: args.write_path,
        pause_after_plan: args.pause_after_plan,
        max_steps: args.max_steps.unwrap_or(MAX_STEPS_STANDARD),
        timeout: args.timeout.unwrap_or(TIMEOUT_STANDARD),
        prompt,
    })
}

fn run_ausgang_ausgeben(ausgang: &supervisor::Ausgang) -> i32 {
    let status = serde_json::to_value(ausgang.status)
        .ok()
        .and_then(|w| w.as_str().map(str::to_owned))
        .unwrap_or_default();
    println!("run: {}", ausgang.run_id);
    println!("status: {status}");
    if let Some(urteil) = &ausgang.urteil {
        println!(
            "verdict: {}",
            crate::terminal::terminal_sicher_zeile(urteil)
        );
        println!("changed: {}", ausgang.geaenderte);
        println!(
            "next: kalnor changes {id} | kalnor apply {id} | kalnor discard {id}",
            id = ausgang.run_id
        );
    }
    if ausgang.status != LaufEndStatus::Completed {
        println!(
            "detail: {}",
            crate::terminal::terminal_sicher_zeile(&ausgang.detail)
        );
    }
    if !ausgang.frei {
        eprintln!("chain run: der Arbeitsordner bleibt reserviert; `kalnor recover` räumt auf");
    }
    let gut = ausgang.status == LaufEndStatus::Completed
        && matches!(ausgang.urteil.as_deref(), Some("pass" | "pass_unchecked"));
    i32::from(!gut)
}

/// `kalnor chain status`.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei unlesbarem Datenordner, unbekannter oder ungueltiger Ketten-ID oder Serialisierungsfehler.
pub fn status(args: ChainStatusArgs) -> Result<i32, Fehler> {
    let daten = daten_nur_lesen()?;
    let preise = konfig::preise_geladen()?;
    match &args.run {
        Some(text) => {
            let run = parse_run(text)?;
            let ereignisse = daten
                .ledger
                .ereignisse_gefiltert(&run)
                .map_err(|_| Fehler::Bedienung(format!("chain status: Lauf {text} unbekannt")))?;
            if !ist_kette(&ereignisse) {
                return Err(Fehler::Bedienung(format!(
                    "chain status: {text} ist keine Kette (Backend chain)"
                )));
            }
            let mut status =
                status_json(daten.ledger.as_ref(), &run, &preise).map_err(Fehler::Bedienung)?;
            super::anzeige::wartend_pruefen(&mut status, &daten.wurzel);
            if args.json {
                println!("{}", serde_json::to_string(&status)?);
            } else {
                // `status_text` filtert jedes Feld einzeilig; die Ausgabe hat nur eigene Zeilen.
                print!("{}", status_text(&status));
            }
        }
        None => {
            let zeilen: Vec<serde_json::Value> = ketten_ids(daten.ledger.as_ref(), &daten.wurzel)
                .iter()
                .filter_map(|id| zeile_json(daten.ledger.as_ref(), id, &preise))
                .collect();
            if args.json {
                println!("{}", serde_json::to_string(&json!({"chains": zeilen}))?);
            } else if zeilen.is_empty() {
                println!("Keine Ketten.");
            } else {
                for z in &zeilen {
                    println!(
                        "{}  {}  {}  {}  {}",
                        z["run_id"].as_str().unwrap_or("-"),
                        z["state"].as_str().unwrap_or("-"),
                        z["verdict"].as_str().unwrap_or("-"),
                        z["started"].as_str().unwrap_or("-"),
                        crate::terminal::terminal_sicher_zeile(z["cwd"].as_str().unwrap_or("-"))
                    );
                }
            }
        }
    }
    Ok(0)
}

/// `kalnor chain report`: Exitcode 0; unbekannte oder keine Kette (RUN) sowie
/// ungueltige Argumente enden mit 2.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei ungueltigen Argumenten, unbekannter Kette oder unlesbarem Datenordner/Ledger.
pub fn report(args: ChainReportArgs) -> Result<i32, Fehler> {
    let daten = daten_nur_lesen()?;
    let preise = konfig::preise_geladen()?;
    let ketten: Vec<serde_json::Value> = match &args.run {
        Some(text) => {
            let run = parse_run(text)?;
            let ereignisse = daten
                .ledger
                .ereignisse_gefiltert(&run)
                .map_err(|_| Fehler::Bedienung(format!("chain report: Lauf {text} unbekannt")))?;
            if !ist_kette(&ereignisse) {
                return Err(Fehler::Bedienung(format!(
                    "chain report: {text} ist keine Kette (Backend chain)"
                )));
            }
            vec![kette_json(daten.ledger.as_ref(), &run, &preise).map_err(Fehler::Bedienung)?]
        }
        None => {
            let since = match &args.since {
                Some(t) => Some(auswertung::since_parsen(t).ok_or_else(|| {
                    Fehler::Bedienung(format!(
                        "chain report: --since erwartet ein gültiges Datum (JJJJ-MM-TT) oder eine RFC-3339-Zeit: {t}"
                    ))
                })?),
                None => None,
            };
            let grenze = args.last.unwrap_or(auswertung::LAST_STANDARD);
            auswertung::ketten_laden(daten.ledger.as_ref(), &preise, since, grenze)
                .map_err(|f| Fehler::Bedienung(format!("chain report: {f}")))?
        }
    };
    let bericht = auswertung::bericht(ketten, args.by.as_deref());
    if args.json {
        println!("{}", serde_json::to_string(&bericht)?);
    } else {
        print!("{}", auswertung::bericht_text(&bericht));
    }
    Ok(0)
}

/// `kalnor chain route`: erklaert die Router-Politik der Ketten (`docs/router-spec.md`).
/// Rein lesend: kein Lauf, kein Backend, keine Netzabfrage, kein Ledger-Ereignis, keine
/// Aenderung am Ledger und keine sonstige Datei (nur die von SQLite verwalteten
/// Hilfsdateien `-wal` und `-shm` duerfen entstehen); der Datenordner wird nicht angelegt. Exit 0 auch bei blockierten
/// Entscheidungen. Exit 2 bei fehlendem `--explain`, ungueltigem `--cwd`, ungueltigem
/// Override und bei jedem Fehler des Ordnerlaufs, Exit 1 bei Preistabelle und
/// Lesefehlern am Ledger.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei fehlendem `--explain`, ungueltigen Argumenten, Politik-/Override-Fehlern oder Ledger-/Preistabellenfehlern.
pub fn route(args: ChainRouteArgs) -> Result<i32, Fehler> {
    if !args.explain {
        return Err(Fehler::Bedienung(
            "chain route: --explain fehlt (bisher der einzige Modus): \
             kalnor chain route --explain [--cwd DIR] [--class CLASS] [--json]"
                .to_owned(),
        ));
    }
    let cwd = match &args.cwd {
        Some(pfad) => {
            let kanonisch = std::fs::canonicalize(pfad)
                .map_err(|f| Fehler::Bedienung(format!("chain route: --cwd nicht lesbar: {f}")))?;
            if !kanonisch.is_dir() {
                return Err(Fehler::Bedienung(
                    "chain route: --cwd ist kein Verzeichnis".to_owned(),
                ));
            }
            Some(kanonisch)
        }
        None => None,
    };
    let klasse_aufgeloest =
        ketten_klasse_fuer_cwd("chain route", args.klasse.as_deref(), cwd.as_deref())?;
    let klasse = klasse_aufgeloest.as_str();
    let bedienung = |text: String| Fehler::Bedienung(format!("chain route: {text}"));
    let rolle_von = |text: &Option<String>, name: &str| -> Result<Option<Rolle>, Fehler> {
        match text {
            Some(t) => Rolle::parsen(t)
                .map(Some)
                .map_err(|f| bedienung(format!("--{name}: {f}"))),
            None => Ok(None),
        }
    };
    let betrag = |text: &Option<String>, parser: fn(&str) -> Result<u64, String>| match text {
        Some(t) => parser(t).map(Some).map_err(bedienung),
        None => Ok(None),
    };
    let vorgaben = Vorgaben {
        zugriff: args.zugriff.clone(),
        rollen: Ueberschreibung {
            plan: rolle_von(&args.plan, "plan")?,
            implement: rolle_von(&args.implement, "implement")?,
            review: rolle_von(&args.review, "review")?,
        },
        efforts: [args.plan_effort, args.implement_effort, args.review_effort],
        max_tier: args.max_tier.clone(),
        allow_escalation: args.allow_escalation.clone(),
        budget_micro_usd: betrag(&args.budget_usd, budget_parsen)?,
        budget_equiv_micro_usd: betrag(&args.budget_equiv_usd, budget_equiv_parsen)?,
    };
    let politik = router_kontext::politik_laden().map_err(bedienung)?;
    let probe = router_kontext::probelauf_pruefen(&politik, klasse, &vorgaben)
        .map_err(|f| bedienung(f.cli_text()))?;
    let preise = konfig::preise_geladen()?;
    let ledger = router_kontext::ledger_lesen(&konfig::daten_verzeichnis_lesend()?)?;
    let erklaerung = match router_kontext::erklaerung(
        &politik,
        &preise,
        ledger.as_ref(),
        cwd.as_deref(),
        klasse,
        &probe,
    ) {
        Ok(wert) => wert,
        Err(f @ (ErklaerFehler::Klasse(_) | ErklaerFehler::Ordner(_))) => {
            return Err(bedienung(f.to_string()));
        }
        Err(ErklaerFehler::Messwerte(text)) => {
            eprintln!(
                "chain route: Messwerte nicht lesbar: {}",
                crate::terminal::terminal_sicher(&text)
            );
            return Ok(1);
        }
        Err(ErklaerFehler::Kontingente(text)) => {
            eprintln!(
                "chain route: Kontingent-Beobachtungen nicht lesbar: {}",
                crate::terminal::terminal_sicher(&text)
            );
            return Ok(1);
        }
    };
    if args.json {
        println!("{}", serde_json::to_string(&erklaerung)?);
    } else {
        print!("{}", router_kontext::erklaerung_text(&erklaerung));
    }
    Ok(0)
}

/// `kalnor chain cancel`.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei ungueltiger/unbekannter Ketten-ID, Datenordner- oder Ledger-Fehlern.
pub fn cancel(args: ChainCancelArgs) -> Result<i32, Fehler> {
    let daten = daten_oeffnen()?;
    let run = parse_run(&args.run)?;
    let ereignisse = daten
        .ledger
        .ereignisse(&run)
        .map_err(|_| Fehler::Bedienung(format!("chain cancel: Lauf {} unbekannt", args.run)))?;
    if !ist_kette(&ereignisse) {
        return Err(Fehler::Bedienung(format!(
            "chain cancel: {} ist keine Kette",
            args.run
        )));
    }
    let cwd = ereignisse.iter().find_map(|e| match &e.payload {
        Payload::RunStarted(g) => match &g.cwd {
            Wert::Bekannt(c) => Some(std::path::PathBuf::from(c)),
            Wert::Unbekannt => None,
        },
        _ => None,
    });
    let zustand = daten
        .ledger
        .zustand(&run)
        .map_err(|f| Fehler::Bedienung(format!("chain cancel: {f}")))?;
    let reserviert = |cwd: &Option<std::path::PathBuf>| {
        cwd.as_deref()
            .and_then(|c| lesen_fuer(&daten.wurzel, c).ok().flatten())
            .is_some_and(|r| r.chain_run_id == run.as_str())
    };
    if ist_terminal_zustand(&zustand.zustand) || zustand.zustand == "unknown" {
        println!(
            "chain cancel: {run} ist schon beendet ({})",
            zustand.zustand
        );
        if reserviert(&cwd) {
            eprintln!(
                "chain cancel: der Arbeitsordner bleibt reserviert; `kalnor recover` räumt auf"
            );
            return Ok(1);
        }
        return Ok(0);
    }
    // Zuerst die Marke: danach startet kein neuer Schritt mehr.
    abbruch_anfordern(&daten.wurzel, run.as_str()).map_err(Fehler::Bedienung)?;
    let ende = Instant::now() + CANCEL_FRIST;
    loop {
        let owner = Owner::lesen(&daten.wurzel, run.as_str()).ok().flatten();
        let tot = owner.is_none_or(|o| o.lebt() == OwnerLeben::Tot);
        let aktuell = daten
            .ledger
            .zustand(&run)
            .map_err(|f| Fehler::Bedienung(format!("chain cancel: {f}")))?;
        if tot {
            // Kein Supervisor mehr, der abbrechen koennte: die Recovery raeumt auf.
            let m = kette_aufraeumen(&daten, &run);
            println!(
                "chain cancel: {run}: {}",
                crate::terminal::terminal_sicher_zeile(&m.text)
            );
            return Ok(i32::from(!m.ok));
        }
        if ist_terminal_zustand(&aktuell.zustand) {
            // Der Supervisor gibt nach `run_finished` die Reservierung frei und endet.
            let frist = Instant::now() + Duration::from_secs(20);
            while Instant::now() < frist
                && owner.is_some_and(|o| o.lebt() == OwnerLeben::Lebt)
                && reserviert(&cwd)
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            println!("chain cancel: {run} -> {}", aktuell.zustand);
            if reserviert(&cwd) {
                eprintln!(
                    "chain cancel: der Arbeitsordner bleibt reserviert; `kalnor recover` räumt auf"
                );
                return Ok(1);
            }
            return Ok(0);
        }
        if Instant::now() >= ende {
            eprintln!("chain cancel: {run} nicht innerhalb der Frist beendet");
            return Ok(1);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Ergebnis von [`proceed_kern`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProceedErgebnis {
    pub run_id: String,
    pub state: String,
    pub note: Option<String>,
    pub decided_at: String,
}

/// Fehler von [`proceed_kern`] (fuer CLI und Web-Statuscodes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProceedFehler {
    /// Lauf unbekannt oder keine Kette (`404`).
    Unbekannt,
    /// Ungueltige Eingabe, etwa NUL oder zu langer Hinweis (`400`).
    Ungueltig(String),
    /// Kette steht nicht im Zustand `waiting_plan_approval` (`409`).
    FalscherZustand(String),
    /// Abbruch wurde bereits angefordert (`409`).
    Abgebrochen,
    /// Supervisor der Kette lebt nicht mehr (`409`).
    SupervisorTot,
    /// Plan wurde bereits freigegeben (`409`).
    BereitsFreigegeben,
    /// Interner Speicher-/Dateisystemfehler (`500`).
    Intern(String),
}

impl std::fmt::Display for ProceedFehler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unbekannt => f.write_str("Kette unbekannt"),
            Self::Ungueltig(t) => write!(f, "{t}"),
            Self::FalscherZustand(z) => write!(
                f,
                "Kette wartet nicht auf Plan-Freigabe (aktueller Zustand: {z})"
            ),
            Self::Abgebrochen => {
                f.write_str("Für diese Kette wurde bereits ein Abbruch angefordert")
            }
            Self::SupervisorTot => {
                f.write_str("Der Supervisor der Kette läuft nicht mehr; `kalnor recover` räumt auf")
            }
            Self::BereitsFreigegeben => f.write_str("Der Plan wurde bereits freigegeben"),
            Self::Intern(t) => write!(f, "{t}"),
        }
    }
}

/// Gemeinsame Kernfunktion fuer `kalnor chain proceed` und `POST /api/chains/{run}/proceed`.
pub(crate) fn proceed_kern(
    daten_wurzel: &std::path::Path,
    ledger: &kalnor_ledger::SqliteLedger,
    run: &RunId,
    note: Option<&str>,
) -> Result<ProceedErgebnis, ProceedFehler> {
    let ereignisse = ledger
        .ereignisse(run)
        .map_err(|_| ProceedFehler::Unbekannt)?;
    if !ist_kette(&ereignisse) {
        return Err(ProceedFehler::Unbekannt);
    }
    let zustand = ledger
        .zustand(run)
        .map_err(|f| ProceedFehler::Intern(f.to_string()))?;
    if zustand.zustand != "waiting_plan_approval" {
        return Err(ProceedFehler::FalscherZustand(zustand.zustand));
    }
    if abbruch_angefordert(daten_wurzel, run.as_str()) {
        return Err(ProceedFehler::Abgebrochen);
    }
    let owner = Owner::lesen(daten_wurzel, run.as_str()).map_err(ProceedFehler::Intern)?;
    if !owner.is_some_and(|o| o.lebt() == OwnerLeben::Lebt) {
        return Err(ProceedFehler::SupervisorTot);
    }
    let freigabe = plan_freigeben(daten_wurzel, run.as_str(), note).map_err(|f| match f {
        PlanFreigabeFehler::Ungueltig(t) => ProceedFehler::Ungueltig(t),
        PlanFreigabeFehler::BereitsFreigegeben => ProceedFehler::BereitsFreigegeben,
        PlanFreigabeFehler::Io(t) => ProceedFehler::Intern(t),
    })?;
    // Kurz warten, bis der Supervisor die Freigabe aufnimmt und `running` erreicht.
    let frist = Instant::now() + Duration::from_secs(5);
    let mut aktueller_zustand = zustand.zustand;
    while Instant::now() < frist {
        if let Ok(z) = ledger.zustand(run) {
            aktueller_zustand = z.zustand;
            if aktueller_zustand != "waiting_plan_approval" {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(ProceedErgebnis {
        run_id: run.as_str().to_owned(),
        state: aktueller_zustand,
        note: freigabe.note,
        decided_at: freigabe.decided_at,
    })
}

/// `kalnor chain proceed`.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei ungueltiger Ketten-ID, Datenordnerfehler, Ablehnung durch [`proceed_kern`] oder Serialisierungsfehler.
pub fn proceed(args: ChainProceedArgs) -> Result<i32, Fehler> {
    let run = parse_run(&args.run)?;
    let daten = daten_oeffnen()?;
    match proceed_kern(
        &daten.wurzel,
        daten.ledger.as_ref(),
        &run,
        args.note.as_deref(),
    ) {
        Ok(ergebnis) => {
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "run_id": ergebnis.run_id,
                        "state": ergebnis.state,
                        "note": ergebnis.note,
                        "decided_at": ergebnis.decided_at,
                    }))?
                );
            } else {
                println!(
                    "chain proceed: {} freigegeben ({})",
                    ergebnis.run_id, ergebnis.state
                );
            }
            Ok(0)
        }
        Err(ProceedFehler::Unbekannt) => Err(Fehler::Bedienung(format!(
            "chain proceed: Lauf {} unbekannt oder keine Kette",
            args.run
        ))),
        Err(ProceedFehler::Ungueltig(text)) => {
            Err(Fehler::Bedienung(format!("chain proceed: {text}")))
        }
        Err(
            fehler @ (ProceedFehler::FalscherZustand(_)
            | ProceedFehler::Abgebrochen
            | ProceedFehler::SupervisorTot
            | ProceedFehler::BereitsFreigegeben),
        ) => {
            eprintln!(
                "chain proceed: {}",
                crate::terminal::terminal_sicher_zeile(&fehler.to_string())
            );
            Ok(1)
        }
        Err(ProceedFehler::Intern(text)) => {
            Err(Fehler::Bedienung(format!("chain proceed: {text}")))
        }
    }
}
