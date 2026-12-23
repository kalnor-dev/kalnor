//! Interaktive Werkzeug-Freigabe ueber Terminal (TTY) und Ereignisprotokoll.

use std::time::{Duration, Instant};

use kalnor_ledger::LaufSpeicher;
use kalnor_protocol::FreigabeEntscheidung;
use kalnor_protocol::ereignis::{FreigabeAngefragt, FreigabeEntschieden};
use kalnor_protocol::{Payload, RunId};
use kalnor_runner::Abbruch;
use serde_json::Value;

use crate::fehler::ProviderFehler;
use crate::freigabe::{self, FreigabeModus};

use super::{POLL_INTERVALL, ProviderLaufSpez, haenge_an, uebergang_mit_ereignis};

/// Rendert die vollstaendige TTY-Anfrage als sichere JSON-Zeilen. Auch Namen
/// kommen vom Server. Externe Entscheider lesen die Argumente aus dem Ledger.
pub(super) fn freigabe_text(
    run_id: &RunId,
    approval_id: &str,
    server: &str,
    tool: &str,
    argumente: Option<&Value>,
) -> Result<String, ProviderFehler> {
    let server = freigabe::json_zeile(server)?;
    let tool = freigabe::json_zeile(tool)?;
    let kopf = format!(
        "approval: {run_id} {approval_id} {server} {tool}\nFreigabe nötig: {server} / {tool}"
    );
    let befehl = format!("kalnor approve {run_id} {approval_id} --allow|--deny");
    match argumente {
        Some(wert) => {
            let json = freigabe::json_zeile(wert)?;
            Ok(format!(
                "{kopf}\nArgumente: {json}\nErlauben? [j/N] (oder: {befehl})"
            ))
        }
        None => Ok(format!("{kopf}; entscheiden mit: {befehl}")),
    }
}

/// Holt die Freigabe fuer einen Aufruf ein: `approval_requested` mit dem
/// Uebergang nach `waiting_input`, Warten auf die Entscheidung (Terminal oder
/// extern, Frist), dann `approval_decided` mit dem Uebergang zurueck nach
/// `running`. Nach Fristablauf gilt der Aufruf als abgelehnt. Abbruch und
/// Laufzeitgrenze beenden das Warten mit dem jeweiligen Fehler.
#[allow(clippy::too_many_arguments)]
pub(super) fn freigabe_einholen<L: LaufSpeicher + ?Sized>(
    lauf: &L,
    spez: &ProviderLaufSpez,
    start: Instant,
    abbruch: &Abbruch,
    call_id: &str,
    server: &str,
    tool: &str,
    argumente: &Value,
) -> Result<(FreigabeEntscheidung, String), ProviderFehler> {
    let approval_id = freigabe::neue_id()?;
    let angefragt = FreigabeAngefragt {
        approval_id: approval_id.clone(),
        call_id: call_id.to_owned(),
        server: server.to_owned(),
        tool: tool.to_owned(),
        input: argumente.clone(),
    };
    let entschieden = |entscheidung, von: &str| FreigabeEntschieden {
        approval_id: approval_id.clone(),
        decision: entscheidung,
        decided_by: von.to_owned(),
    };
    let daten = match (&spez.daten_wurzel, spez.freigabe_modus) {
        (Some(daten), FreigabeModus::Terminal | FreigabeModus::Extern) => daten.clone(),
        _ => {
            // Kein Entscheider erreichbar: nachvollziehbar ablehnen.
            haenge_an(
                lauf,
                &spez.run_id,
                &spez.actor_id,
                Payload::ApprovalRequested(angefragt),
            )?;
            haenge_an(
                lauf,
                &spez.run_id,
                &spez.actor_id,
                Payload::ApprovalDecided(entschieden(FreigabeEntscheidung::Deny, "policy")),
            )?;
            return Ok((FreigabeEntscheidung::Deny, "policy".to_owned()));
        }
    };
    let ablauf_ms = freigabe::jetzt_ms()
        .saturating_add(u64::try_from(spez.freigabe_frist.as_millis()).unwrap_or(u64::MAX));
    freigabe::anfrage_ablegen(&daten, &spez.run_id, &approval_id, ablauf_ms)
        .map_err(|fehler| ProviderFehler::Io(fehler.to_string()))?;
    uebergang_mit_ereignis(
        lauf,
        spez,
        "waiting_input",
        Payload::ApprovalRequested(angefragt),
    )?;
    let terminal = spez.freigabe_modus == FreigabeModus::Terminal;
    let anzeige = freigabe_text(
        &spez.run_id,
        &approval_id,
        server,
        tool,
        terminal.then_some(argumente),
    )?;
    // Offene Argumente muessen vollstaendig sichtbar sein. Eine Umleitung
    // von stderr darf die ungeschwaerzten Werte nicht in eine Logdatei kopieren.
    use std::io::{IsTerminal as _, Write as _};
    if terminal && !std::io::stderr().is_terminal() {
        let mut tty = std::fs::OpenOptions::new().write(true).open("/dev/tty")?;
        writeln!(tty, "{anzeige}")?;
    } else {
        writeln!(std::io::stderr().lock(), "{anzeige}")?;
    }
    let (entscheidung, von) = freigabe::abwarten(
        &daten,
        &spez.run_id,
        &approval_id,
        ablauf_ms,
        abbruch,
        &mut || {
            if let Some(timeout) = spez.timeout
                && start.elapsed() >= timeout
            {
                return Err(ProviderFehler::Zeitueberschritten);
            }
            if terminal && stdin_bereit(POLL_INTERVALL * 2) {
                let mut zeile = String::new();
                let gelesen = std::io::stdin().read_line(&mut zeile).unwrap_or(0);
                let antwort = zeile.trim().to_lowercase();
                let erlaubt = matches!(antwort.as_str(), "j" | "ja" | "y" | "yes");
                // EOF oder andere Eingabe zaehlt als Ablehnung.
                let _ = freigabe::entscheiden(
                    &daten,
                    &spez.run_id,
                    &approval_id,
                    if gelesen > 0 && erlaubt {
                        FreigabeEntscheidung::Allow
                    } else {
                        FreigabeEntscheidung::Deny
                    },
                    "terminal",
                );
            } else if !terminal {
                std::thread::sleep(POLL_INTERVALL);
            }
            Ok(())
        },
    )?;
    uebergang_mit_ereignis(
        lauf,
        spez,
        "running",
        Payload::ApprovalDecided(entschieden(entscheidung, &von)),
    )?;
    Ok((entscheidung, von))
}

/// Wartet bis zu `frist`, ob auf stdin etwas lesbar ist.
pub(super) fn stdin_bereit(frist: Duration) -> bool {
    use rustix::event::Timespec;
    use rustix::event::{PollFd, PollFlags, poll};
    let stdin = std::io::stdin();
    let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
    let zeit = Timespec {
        tv_sec: i64::try_from(frist.as_secs()).unwrap_or(0),
        tv_nsec: i64::from(frist.subsec_nanos()),
    };
    matches!(poll(&mut fds, Some(&zeit)), Ok(n) if n > 0)
}
