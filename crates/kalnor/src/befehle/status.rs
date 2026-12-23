//! Status-, Ereignis-, Such-, Kill-, Recover-, Resolve- und Approve-Befehle.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, MAX_SUCH_LIMIT, SqliteLedger, StateStore, SuchAnfrage};
use kalnor_lifecycle::{Ablaeufe, Aufloesung, RecoveryErgebnis};
use kalnor_protocol::ereignis::Ereignis;
use kalnor_protocol::{Payload, RunId};
use kalnor_runner::prozess::signalisiere_supervisor;
use kalnor_runner::{PidDatei, RecoveryAktion, SupervisorSignal, recover as runner_recover};
use rustix::process::Signal;
use serde_json::json;
use time::OffsetDateTime;

use crate::cli::{
    ApproveArgs, EventsArgs, KillArgs, RecoverArgs, ResolveArgs, SearchArgs, StatusArgs,
};
use crate::ergebnisse::ErgebnisFehler;
use crate::{fehler::Fehler, fehlermeldung, konfig};

use super::report::{serde_name, wert_text};
use super::run::{entferne_pid_datei, live_aufraeumen};
use super::{
    KILL_FRIST, LEASE_MS, RECOVER_FRIST, daten_nur_lesen, daten_oeffnen, parse_run_id,
    schreibe_stderr, schreibe_stdout,
};

/// Fuehrt `kalnor status` aus.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei unlesbarem Datenordner, ungueltiger/unbekannter Lauf-ID oder Ausgabefehlern.
pub fn status(args: StatusArgs) -> Result<i32, Fehler> {
    let daten = daten_nur_lesen()?;
    match args.run {
        Some(run) => {
            let run_id = parse_run_id(&run)?;
            let zustand = daten
                .ledger
                .zustand(&run_id)
                .map_err(|_| Fehler::Bedienung(format!("status: Lauf {run} unbekannt")))?;
            if !crate::terminal::stdout_zeile(format_args!(
                "{}  {}  {}  {}",
                zustand.run_id,
                zustand.zustand,
                start_anzeige(daten.ledger.as_ref(), &run_id),
                lease_anzeige(&zustand.lease)
            ))? {
                return Ok(0);
            }
            if !crate::terminal::stdout_zeile("Verlauf:")? {
                return Ok(0);
            }
            for uebergang in daten.ledger.uebergaenge(&run_id)? {
                if !crate::terminal::stdout_zeile(format_args!(
                    "  {}: {} -> {} (owner {})",
                    uebergang.revision, uebergang.von, uebergang.nach, uebergang.owner
                ))? {
                    return Ok(0);
                }
            }
            if let Some(ursache) = daten
                .ledger
                .ereignisse(&run_id)
                .ok()
                .and_then(|ereignisse| letzte_fehlerursache(&ereignisse))
                && !crate::terminal::stdout_zeile(format_args!(
                    "Fehler: {}",
                    fehlermeldung::meldung_jetzt(&ursache)
                ))?
            {
                return Ok(0);
            }
            match daten.ledger.pruefe_lauf(&run_id) {
                Ok(()) => {
                    let _ = crate::terminal::stdout_zeile("Kette: intakt")?;
                }
                Err(fehler) => {
                    let _ = crate::terminal::stdout_zeile(format_args!(
                        "Kette: {}",
                        crate::terminal::terminal_sicher_zeile(&fehler.to_string())
                    ))?;
                }
            }
        }
        None => {
            let zustaende = daten.ledger.alle_zustaende()?;
            let mut eintraege: Vec<(kalnor_ledger::LaufZustand, Option<OffsetDateTime>)> =
                zustaende
                    .into_iter()
                    .map(|zustand| {
                        let start = start_zeitpunkt(daten.ledger.as_ref(), &zustand.run_id);
                        (zustand, start)
                    })
                    .collect();
            eintraege.sort_by_key(|eintrag| std::cmp::Reverse(eintrag.1));
            for (zustand, start) in &eintraege {
                let start = start
                    .map(|wert| wert.format(&time::format_description::well_known::Rfc3339))
                    .transpose()
                    .map_err(Fehler::from)?
                    .unwrap_or_else(|| "-".to_owned());
                if !crate::terminal::stdout_zeile(format_args!(
                    "{}  {}  {}  {}  {}",
                    zustand.run_id,
                    zustand.zustand,
                    start,
                    lease_anzeige(&zustand.lease),
                    supervisor_pid_anzeige(&daten.pid_dir, &zustand.run_id)
                ))? {
                    return Ok(0);
                }
            }
        }
    }
    Ok(0)
}

/// Fuehrt `kalnor events` aus.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei unlesbarem Datenordner, ungueltiger/unbekannter Lauf-ID oder Ausgabefehlern.
pub fn events(args: EventsArgs) -> Result<i32, Fehler> {
    let daten = daten_nur_lesen()?;
    let run_id = parse_run_id(&args.run)?;
    daten
        .ledger
        .zustand(&run_id)
        .map_err(|_| Fehler::Bedienung(format!("events: Lauf {} unbekannt", args.run)))?;
    // Ausgabe der Ablage: geschwaerzte Sicht (Rohtext nur fuer funktionale Leser).
    let ereignisse = daten.ledger.ereignisse_gefiltert(&run_id)?;
    for ereignis in &ereignisse {
        let weiter = if args.json {
            crate::terminal::stdout_zeile(serde_json::to_string(ereignis)?)?
        } else {
            // Eine Zeile je Ereignis; Modell- und Werkzeugtext darf keine Zeile vortaeuschen.
            crate::terminal::stdout_zeile(crate::terminal::terminal_sicher_zeile(&ereignis_zeile(
                ereignis,
            )))?
        };
        if !weiter {
            return Ok(0);
        }
    }
    Ok(0)
}

/// Fuehrt `kalnor search` aus: globale FTS5-Volltextsuche ueber alle Laeufe.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei ungueltigem `--limit`, Ledger- oder Ausgabefehlern.
pub fn search(args: SearchArgs) -> Result<i32, Fehler> {
    if args.limit == 0 || args.limit > MAX_SUCH_LIMIT {
        return Err(Fehler::Bedienung(format!(
            "search: --limit muss zwischen 1 und {MAX_SUCH_LIMIT} liegen"
        )));
    }
    let query = args.query.trim().to_owned();
    let backend = args
        .backend
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_owned);
    let projekt = args
        .projekt
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned);

    let ledger_pfad = konfig::daten_verzeichnis()?.join("ledger.sqlite");
    let treffer = if query.is_empty() || !ledger_pfad.is_file() {
        Vec::new()
    } else {
        let mut ledger = SqliteLedger::oeffnen_nur_lesen(&ledger_pfad)?;
        if !ledger.hat_suchindex()?
            && let Ok(migriert) = SqliteLedger::oeffnen(&ledger_pfad)
        {
            ledger = migriert;
        }
        let anfrage = SuchAnfrage {
            query: query.clone(),
            limit: args.limit,
            backend,
            projekt,
        };
        ledger.suche(&anfrage)?
    };

    if args.json {
        let aus = json!({
            "query": query,
            "count": treffer.len(),
            "results": treffer,
        });
        let gefiltert = kalnor_security::filtern_wert(&aus);
        let _ = crate::terminal::stdout_zeile(serde_json::to_string(&gefiltert)?)?;
    } else if treffer.is_empty() {
        let _ = crate::terminal::stdout_zeile("Keine Treffer.")?;
    } else {
        for eintrag in &treffer {
            let kopf = if eintrag.cwd.is_empty() {
                format!(
                    "{}  {}  {}  {}",
                    eintrag.run_id, eintrag.backend, eintrag.state, eintrag.started_ts
                )
            } else {
                format!(
                    "{}  {}  {}  {}  {}",
                    eintrag.run_id, eintrag.backend, eintrag.state, eintrag.started_ts, eintrag.cwd
                )
            };
            if !crate::terminal::stdout_zeile(crate::terminal::terminal_sicher_zeile(&kopf))? {
                return Ok(0);
            }
            if !eintrag.snippet.is_empty() {
                let zeile = format!("  [{}] {}", eintrag.matched_field, eintrag.snippet);
                if !crate::terminal::stdout_zeile(crate::terminal::terminal_sicher_zeile(&zeile))? {
                    return Ok(0);
                }
            }
        }
    }
    Ok(0)
}

/// Fuehrt `kalnor kill` aus.
/// Hoechstens so lange wartet `kill` auf die PID-Datei eines aktiven Laufs.
const PID_WARTE_FRIST: Duration = Duration::from_secs(5);

/// Fuehrt `kalnor kill` aus.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei ungueltiger/unbekannter Lauf-ID, fehlender PID-Datei bei lebender Lease, Signal- oder Ledger-Fehlern.
pub fn kill(args: KillArgs) -> Result<i32, Fehler> {
    let daten = daten_oeffnen()?;
    let run_id = parse_run_id(&args.run)?;
    let zustand = daten
        .ledger
        .zustand(&run_id)
        .map_err(|_| Fehler::Bedienung(format!("kill: Lauf {} unbekannt", args.run)))?;
    if ist_terminal_zustand(&zustand.zustand) {
        println!("kill: {run_id} ist schon beendet ({})", zustand.zustand);
        return Ok(0);
    }

    let pid_pfad = daten.pid_dir.join(run_id.as_str());
    // Zwischen `running` und dem Start des Supervisors gibt es noch keine
    // PID-Datei. Lebt die Lease, kurz auf sie warten statt abzubrechen; die
    // Datei entsteht atomar per rename.
    let mut gelesen = PidDatei::lesen(&pid_pfad);
    let warte_ende = Instant::now() + PID_WARTE_FRIST;
    while matches!(&gelesen, Err(kalnor_runner::PidDateiFehler::Io(fehler)) if fehler.kind() == ErrorKind::NotFound)
        && zustand.lease.is_some()
        && Instant::now() < warte_ende
    {
        std::thread::sleep(Duration::from_millis(50));
        gelesen = PidDatei::lesen(&pid_pfad);
    }
    match gelesen {
        Ok(pid) => {
            match signalisiere_supervisor(
                pid.supervisor_pid,
                pid.supervisor_startzeit,
                Signal::TERM,
            )? {
                SupervisorSignal::Gesendet => {
                    let frist = Instant::now() + KILL_FRIST;
                    loop {
                        let aktuell = daten.ledger.zustand(&run_id)?;
                        if ist_terminal_zustand(&aktuell.zustand) {
                            println!("kill: {run_id} -> {}", aktuell.zustand);
                            return Ok(0);
                        }
                        if Instant::now() >= frist {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    eprintln!("kill: {run_id} nicht innerhalb der Frist beendet");
                    Ok(1)
                }
                SupervisorSignal::Tot => {
                    let toter_owner =
                        konfig::lease_owner_fuer(pid.supervisor_pid, pid.supervisor_startzeit);
                    let aktion = recover_mit_warten(&pid_pfad, true)?;
                    let neu =
                        after_recover(daten.ledger.as_ref(), &run_id, aktion, Some(&toter_owner))?;
                    if matches!(
                        aktion,
                        RecoveryAktion::Beendet | RecoveryAktion::CgroupVerschwunden
                    ) {
                        entferne_pid_datei(&daten.pid_dir, &run_id);
                        println!("kill: {run_id} -> {neu}");
                        Ok(0)
                    } else {
                        eprintln!("kill: {run_id} nicht aufgeloest ({aktion})");
                        Ok(1)
                    }
                }
            }
        }
        Err(kalnor_runner::PidDateiFehler::Io(fehler)) if fehler.kind() == ErrorKind::NotFound => {
            if zustand.lease.is_some() {
                return Err(Fehler::Bedienung(format!(
                    "kill: {run_id}: keine PID-Datei und Lease lebt noch; nichts unternommen"
                )));
            }
            let owner = konfig::lease_owner()?;
            let ablauf = Ablaeufe::neu(daten.ledger.as_ref());
            ablauf.recover(&run_id, &owner, LEASE_MS, "cli", &konfig::jetzt_ts(), None)?;
            let neu = daten.ledger.zustand(&run_id)?.zustand;
            println!("kill: {run_id} -> {neu}");
            Ok(0)
        }
        Err(fehler) => Err(Fehler::PidDatei(fehler)),
    }
}

/// Fuehrt `kalnor recover` aus.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei Datenordner-, Lease-Owner-, Filter- oder Verzeichnislesefehlern.
pub fn recover(args: RecoverArgs) -> Result<i32, Fehler> {
    let daten = daten_oeffnen()?;
    let owner = konfig::lease_owner()?;
    let ablauf = Ablaeufe::neu(daten.ledger.as_ref());
    let filter = match &args.run {
        Some(wert) => Some(parse_run_id(wert)?),
        None => None,
    };

    let mut fehlgeschlagen = false;
    live_aufraeumen(&daten.wurzel, |run| {
        daten.ledger.zustand(run).ok().map(|z| z.zustand)
    });
    for meldung in crate::kette::wiederherstellung::ketten_aufraeumen(&daten, filter.as_ref()) {
        let text = crate::terminal::terminal_sicher_zeile(&meldung.text);
        println!("recover: Kette {} {}", meldung.run, text);
        if !meldung.ok {
            fehlgeschlagen = true;
        }
    }
    let mut eintraege = std::fs::read_dir(&daten.pid_dir)?.collect::<Result<Vec<_>, _>>()?;
    eintraege.sort_by_key(|eintrag| eintrag.file_name());
    for eintrag in eintraege {
        let dateiname = eintrag.file_name().to_string_lossy().into_owned();
        let Ok(run_id) = RunId::parse(&dateiname) else {
            continue;
        };
        if let Some(gefiltert) = &filter
            && run_id.as_str() != gefiltert.as_str()
        {
            continue;
        }
        if !recover_einzel_lauf(
            &daten,
            &ablauf,
            &owner,
            &run_id,
            &eintrag.path(),
            args.warten,
        ) {
            fehlgeschlagen = true;
        }
    }
    if filter.is_none() && crate::llama::lauf::recover_alle() {
        fehlgeschlagen = true;
    }
    Ok(if fehlgeschlagen { 1 } else { 0 })
}

fn recover_einzel_lauf(
    daten: &super::Daten,
    ablauf: &Ablaeufe<'_, SqliteLedger>,
    owner: &str,
    run_id: &RunId,
    pid_pfad: &Path,
    warten: bool,
) -> bool {
    let pid = match PidDatei::lesen(pid_pfad) {
        Ok(pid) => pid,
        Err(kalnor_runner::PidDateiFehler::Io(fehler)) if fehler.kind() == ErrorKind::NotFound => {
            return true;
        }
        Err(fehler) => {
            schreibe_stderr(&format!("recover: {run_id}: PID-Datei: {fehler}"));
            return false;
        }
    };
    let toter_owner = konfig::lease_owner_fuer(pid.supervisor_pid, pid.supervisor_startzeit);
    let aktion = match recover_mit_warten(pid_pfad, warten) {
        Ok(aktion) => aktion,
        Err(fehler) => {
            schreibe_stderr(&format!("recover: {run_id}: {fehler}"));
            return false;
        }
    };
    let toter_owner = match aktion {
        RecoveryAktion::Beendet | RecoveryAktion::CgroupVerschwunden => Some(toter_owner.as_str()),
        _ => None,
    };
    match aktion {
        RecoveryAktion::Beendet | RecoveryAktion::CgroupVerschwunden => {
            match ablauf.recover(
                run_id,
                owner,
                LEASE_MS,
                "cli",
                &konfig::jetzt_ts(),
                toter_owner,
            ) {
                Ok(RecoveryErgebnis::Wiederhergestellt) => {
                    println!("recover: {run_id} -> unknown (orphaned)");
                }
                Ok(RecoveryErgebnis::QueuedAbgebrochen) => {
                    println!("recover: {run_id} -> cancelled");
                }
                Ok(RecoveryErgebnis::Unveraendert) => {
                    println!("recover: {run_id} unveraendert");
                }
                Err(fehler) => {
                    schreibe_stderr(&format!("recover: {run_id}: {fehler}"));
                    return false;
                }
            }
            entferne_pid_datei(&daten.pid_dir, run_id);
            true
        }
        RecoveryAktion::SupervisorLebt => {
            println!("recover: {run_id} supervisor_lebt");
            true
        }
        RecoveryAktion::Unbekannt => {
            println!("recover: {run_id} supervisor unbekannt");
            false
        }
        RecoveryAktion::Ueberlebende { anzahl } => {
            println!("recover: {run_id} überlebende: {anzahl}");
            false
        }
        RecoveryAktion::Rest => {
            println!("recover: {run_id} rest");
            false
        }
        RecoveryAktion::NichtsZuTun => {
            println!("recover: {run_id} nichts zu tun");
            true
        }
    }
}

/// Fuehrt `kalnor resolve` aus.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei fehlendem Grund, ungueltigem Zielzustand, unbekanntem oder nicht-`unknown` Lauf oder Ledger-Fehlern.
pub fn resolve(args: ResolveArgs) -> Result<i32, Fehler> {
    if args.grund.trim().is_empty() {
        return Err(Fehler::Bedienung("resolve: --reason fehlt".to_owned()));
    }
    if !ist_aufloesungszustand(&args.zustand) {
        return Err(Fehler::Bedienung(format!(
            "resolve: ungültiges Ziel {}",
            args.zustand
        )));
    }
    let daten = daten_oeffnen()?;
    let run_id = parse_run_id(&args.run)?;
    let zustand = daten
        .ledger
        .zustand(&run_id)
        .map_err(|_| Fehler::Bedienung(format!("resolve: Lauf {} unbekannt", args.run)))?;
    if zustand.zustand != "unknown" {
        return Err(Fehler::Bedienung(format!(
            "resolve: nur aus unknown, aktuell {}",
            zustand.zustand
        )));
    }
    let owner = konfig::lease_owner()?;
    let ablauf = Ablaeufe::neu(daten.ledger.as_ref());
    ablauf.aufloesen(
        &run_id,
        Aufloesung {
            ziel: &args.zustand,
            grund: args.grund.trim(),
            owner: &owner,
            lease_ms: LEASE_MS,
            actor_id: "cli",
            ts: &konfig::jetzt_ts(),
        },
    )?;
    println!("resolve: {run_id} -> {}", args.zustand);
    Ok(0)
}

/// Letzter `assistant_text` eines Laufs.
pub(crate) fn letzter_assistent_text(ereignisse: &[Ereignis]) -> Option<String> {
    ereignisse
        .iter()
        .rev()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::AssistantText(text) => Some(text.text.clone()),
            _ => None,
        })
}

/// Start eines Laufs als Text aus dem ersten Ereignis.
pub(super) fn start_anzeige(ledger: &SqliteLedger, run_id: &RunId) -> String {
    start_zeitpunkt(ledger, run_id)
        .and_then(|wert| {
            wert.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_else(|| "-".to_owned())
}

/// Start eines Laufs als Zeitpunkt aus dem ersten Ereignis.
pub(super) fn start_zeitpunkt(ledger: &SqliteLedger, run_id: &RunId) -> Option<OffsetDateTime> {
    ledger
        .ereignisse(run_id)
        .ok()
        .and_then(|ereignisse| ereignisse.into_iter().next())
        .and_then(|ereignis| konfig::parse_ts(&ereignis.ts).ok())
}

/// Lease-Owner als Text.
pub(super) fn lease_anzeige(lease: &Option<kalnor_ledger::Lease>) -> String {
    lease
        .as_ref()
        .map(|lease| lease.owner.clone())
        .unwrap_or_else(|| "-".to_owned())
}

/// Supervisor-PID aus der PID-Datei, falls vorhanden.
pub(super) fn supervisor_pid_anzeige(pid_dir: &Path, run_id: &RunId) -> String {
    PidDatei::lesen(&pid_dir.join(run_id.as_str()))
        .map(|pid| pid.supervisor_pid.to_string())
        .unwrap_or_else(|_| "-".to_owned())
}

/// Prueft, ob der Zustand terminal ist.
pub(crate) fn ist_terminal_zustand(zustand: &str) -> bool {
    kalnor_protocol::lebenszyklus::Lebenszyklus::eingebettet()
        .is_ok_and(|tabelle| tabelle.terminal.iter().any(|ziel| ziel.as_str() == zustand))
}

/// Prueft, ob ein Ziel ein Aufloesungszustand ist.
pub(super) fn ist_aufloesungszustand(zustand: &str) -> bool {
    matches!(
        zustand,
        "cancelled-by-operator" | "tombstoned" | "superseded"
    )
}

/// Fuehrt `runner::recover` aus und wartet bei Bedarf auf das Ende der Ueberlebenden.
pub(super) fn recover_mit_warten(pfad: &Path, warten: bool) -> Result<RecoveryAktion, Fehler> {
    let frist = Instant::now() + RECOVER_FRIST;
    loop {
        let aktion = runner_recover(pfad)?;
        match aktion {
            RecoveryAktion::Ueberlebende { .. } if warten && Instant::now() < frist => {
                std::thread::sleep(Duration::from_millis(100));
            }
            andere => return Ok(andere),
        }
    }
}

/// Setzt nach einer Runner-Recovery den Laufzustand und liefert den neuen Zustand.
pub(super) fn after_recover(
    ledger: &SqliteLedger,
    run_id: &RunId,
    aktion: RecoveryAktion,
    toter_owner: Option<&str>,
) -> Result<String, Fehler> {
    if matches!(
        aktion,
        RecoveryAktion::Beendet | RecoveryAktion::CgroupVerschwunden
    ) {
        let owner = konfig::lease_owner()?;
        let ablauf = Ablaeufe::neu(ledger);
        ablauf.recover(
            run_id,
            &owner,
            LEASE_MS,
            "cli",
            &konfig::jetzt_ts(),
            toter_owner,
        )?;
    }
    Ok(ledger.zustand(run_id)?.zustand)
}

/// Fehlerursache des letzten `run_finished` (contract 0.20.0), falls vorhanden.
pub(crate) fn letzte_fehlerursache(ereignisse: &[Ereignis]) -> Option<kalnor_protocol::LaufFehler> {
    ereignisse
        .iter()
        .rev()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunFinished(beendet) => Some(beendet.failure.clone()),
            _ => None,
        })?
}

/// Kuerzt einen Text fuer die lesbare Ereigniszeile.
pub(super) fn kuerzen(text: &str, max: usize) -> String {
    if text.len() <= max {
        text.to_owned()
    } else {
        format!("{}...", &text[..max.saturating_sub(3)])
    }
}

/// Lesbare Ereigniszeile.
pub(super) fn ereignis_zeile(ereignis: &Ereignis) -> String {
    let (typ, kurz) = ereignis_kette_zeile(&ereignis.payload)
        .unwrap_or_else(|| ereignis_lauf_zeile(&ereignis.payload));
    format!("{} {} {} {}", ereignis.seq, ereignis.ts, typ, kurz)
}

fn ereignis_lauf_zeile(payload: &Payload) -> (&'static str, String) {
    match payload {
        Payload::RoutingDecision(payload) => (
            "routing_decision",
            format!("chosen={}", payload.chosen.as_deref().unwrap_or("null")),
        ),
        Payload::TaskSubmitted(_) => ("task_submitted", "prompt=gespeichert".to_owned()),
        Payload::RunStarted(payload) => (
            "run_started",
            format!(
                "backend={} model={}",
                payload.backend,
                wert_text(&payload.model)
            ),
        ),
        Payload::AssistantText(payload) => (
            "assistant_text",
            format!("text={}", kuerzen(&payload.text, 80)),
        ),
        Payload::ToolCall(payload) => (
            "tool_call",
            format!("name={} call_id={}", payload.name, payload.call_id),
        ),
        Payload::ToolResult(payload) => (
            "tool_result",
            format!(
                "call_id={} is_error={}",
                payload.call_id,
                wert_text(&payload.is_error)
            ),
        ),
        Payload::Usage(payload) => (
            "usage",
            format!(
                "input={} output={} cost={}",
                wert_text(&payload.input_tokens),
                wert_text(&payload.output_tokens),
                wert_text(&payload.cost_micro_usd)
            ),
        ),
        Payload::RateLimit(payload) => (
            "rate_limit",
            format!(
                "status={} window={}",
                serde_name(&payload.status),
                wert_text(&payload.window)
            ),
        ),
        Payload::QuotaObserved(payload) => (
            "quota_observed",
            format!("backend={} source={}", payload.backend, payload.source),
        ),
        Payload::RunFinished(payload) => ("run_finished", {
            let basis = format!(
                "status={} detail={}",
                serde_name(&payload.status),
                wert_text(&payload.detail)
            );
            match &payload.failure {
                Some(f) => format!("{basis} class={}", f.class.name()),
                None => basis,
            }
        }),
        Payload::Unknown(payload) => (
            "unknown",
            format!("reason={} backend={}", payload.reason, payload.backend),
        ),
        Payload::RunResolved(payload) => (
            "run_resolved",
            format!(
                "state={} reason={}",
                serde_name(&payload.state),
                payload.reason
            ),
        ),
        Payload::ChangesApplied(payload) => (
            "changes_applied",
            format!(
                "session={} neu={} geaendert={} geloescht={} bytes={} konflikte={}",
                payload.session_id,
                payload.files_new,
                payload.files_changed,
                payload.files_deleted,
                payload.bytes,
                payload.conflicts_overridden
            ),
        ),
        _ => ereignis_rest_zeile(payload),
    }
}

fn ereignis_rest_zeile(payload: &Payload) -> (&'static str, String) {
    match payload {
        Payload::ChangesDiscarded(payload) => (
            "changes_discarded",
            format!("session={} files={}", payload.session_id, payload.files),
        ),
        Payload::ApprovalRequested(payload) => (
            "approval_requested",
            format!(
                "approval={} server={} tool={}",
                payload.approval_id, payload.server, payload.tool
            ),
        ),
        Payload::ApprovalDecided(payload) => (
            "approval_decided",
            format!(
                "approval={} decision={} by={}",
                payload.approval_id,
                serde_name(&payload.decision),
                payload.decided_by
            ),
        ),
        _ => ("unknown", String::new()),
    }
}

fn ereignis_kette_zeile(payload: &Payload) -> Option<(&'static str, String)> {
    Some(match payload {
        Payload::ChainStarted(payload) => (
            "chain_started",
            format!(
                "class={} max_repairs={} workcopy={}",
                payload.class, payload.max_repairs, payload.workcopy_id
            ),
        ),
        Payload::ChainStepStarted(payload) => (
            "chain_step_started",
            format!(
                "step={} attempt={}",
                serde_name(&payload.step),
                payload.attempt
            ),
        ),
        Payload::ChainStepFinished(payload) => (
            "chain_step_finished",
            format!(
                "step={} attempt={} outcome={}",
                serde_name(&payload.step),
                payload.attempt,
                serde_name(&payload.outcome)
            ),
        ),
        Payload::ChainPlanAccepted(payload) => (
            "chain_plan_accepted",
            format!("plan_sha256={}", payload.plan_sha256),
        ),
        Payload::ChainPlanRejected(payload) => (
            "chain_plan_rejected",
            format!(
                "reason={}",
                payload.reason.chars().take(120).collect::<String>()
            ),
        ),
        Payload::CheckResult(payload) => (
            "check_result",
            format!(
                "label={} exit={} timed_out={}",
                payload.label,
                payload
                    .exit_code
                    .map_or_else(|| "-".to_owned(), |code| code.to_string()),
                payload.timed_out
            ),
        ),
        Payload::ReviewRecorded(payload) => (
            "review_recorded",
            format!(
                "verdict={}",
                payload
                    .review
                    .get("verdict")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("?")
            ),
        ),
        Payload::ChainWait(payload) => (
            "chain_wait",
            format!(
                "step={} attempt={} backend={} class={} until={}",
                serde_name(&payload.step),
                payload.attempt,
                payload.backend,
                payload.class.name(),
                payload.until
            ),
        ),
        Payload::ChainStepReset(payload) => (
            "chain_step_reset",
            format!(
                "step={} attempt={} files={}",
                serde_name(&payload.step),
                payload.attempt,
                payload.files
            ),
        ),
        Payload::ChainReady(payload) => (
            "chain_ready",
            format!(
                "verdict={} repairs={} paths={}",
                serde_name(&payload.verdict),
                payload.repairs,
                payload.changed_paths.len()
            ),
        ),
        _ => return None,
    })
}

/// Entscheidet eine Freigabe (`kalnor approve`). Dieselbe Kernfunktion
/// nutzt die Arbeitsflaeche.
///
/// # Errors
///
/// Gibt einen [`Fehler`] zurueck bei ungueltiger Lauf-ID, Datenordner- oder Freigabefehlern.
pub fn approve(args: ApproveArgs) -> Result<i32, Fehler> {
    let run_id = parse_run_id(&args.run)?;
    let entscheidung = if args.allow {
        kalnor_protocol::FreigabeEntscheidung::Allow
    } else {
        kalnor_protocol::FreigabeEntscheidung::Deny
    };
    let daten = konfig::daten_verzeichnis()?;
    kalnor_provider::freigabe::entscheiden(&daten, &run_id, &args.approval, entscheidung, "cli")
        .map_err(|fehler| Fehler::Bedienung(format!("approve: {fehler}")))?;
    let wort = if args.allow { "allow" } else { "deny" };
    if args.json {
        schreibe_stdout(
            &json!({"run_id": run_id.as_str(), "approval_id": args.approval, "decision": wort})
                .to_string(),
        );
    } else if args.allow {
        schreibe_stdout("Freigabe erlaubt");
    } else {
        schreibe_stdout("Freigabe abgelehnt");
    }
    Ok(0)
}

// ---------- Ergebnisse: files, export, open ----------

impl From<ErgebnisFehler> for Fehler {
    fn from(fehler: ErgebnisFehler) -> Self {
        match fehler {
            ErgebnisFehler::Intern(grund) => Fehler::Io(std::io::Error::other(grund)),
            anderer => Fehler::Bedienung(anderer.to_string()),
        }
    }
}

/// Das `cwd` eines Laufs gilt in der CLI so, wie es im Ledger steht.
pub(super) fn cwd_unveraendert(cwd: &str) -> Result<PathBuf, String> {
    Ok(PathBuf::from(cwd))
}
