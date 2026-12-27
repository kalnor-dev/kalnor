//! Gegenwert geplanter Laeufe. Die statische Router-Schaetzung begrenzt
//! den Start. Spaet gemeldete Usage kann die Schwelle ueberschreiten.

use kalnor_ledger::preise::PreisTabelle;
use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protocol::{Ereignis, Payload, RunId};
use kalnor_runner::Abbruch;

use super::{JOB_BUDGET_ENV, budget_pruefen};
use crate::backend::Backend;
use crate::fehler::Fehler;
use crate::kette::{router, router_kontext, schritt};
use crate::konfig;
use std::time::Duration;

/// Budget eines geplanten Laufs. Alle Phasen verwenden dieselbe Preistabelle.
pub(crate) struct JobBudget {
    grenze: u64,
    preise: PreisTabelle,
}

impl JobBudget {
    /// Vor dem Start wird das tatsaechlich gewaehlte Modell mit dem statischen
    /// Profil fuer Einzellaeufe geprueft. Nur lokale Backends kosten sicher null.
    pub(crate) fn vorpruefen(
        backend: Backend,
        modell: Option<&str>,
    ) -> Result<Option<Self>, Fehler> {
        let Some(roh) = std::env::var_os(JOB_BUDGET_ENV) else {
            return Ok(None);
        };
        let grenze =
            budget_pruefen(roh.to_str().and_then(|s| s.parse().ok()).ok_or_else(|| {
                Fehler::Bedienung("schedule: invalid budget in child process".to_owned())
            })?)?;
        if router::kostenart(backend) == "local" {
            return Ok(None);
        }
        let politik = router_kontext::politik_laden().map_err(Fehler::Bedienung)?;
        let preise = konfig::preise_geladen()?;
        let schaetzung =
            router::profil_schaetzung(&preise, &politik.schaetzprofil().implement, backend, modell)
                .ok_or_else(|| {
                    Fehler::Bedienung(
                        "unknown_cost: schedule requires a fixed model with a known list price."
                            .to_owned(),
                    )
                })?;
        if schaetzung > grenze {
            return Err(Fehler::Bedienung(format!(
                "budget: estimate {schaetzung} micro-USD exceeds job budget of {grenze} micro-USD."
            )));
        }
        Ok(Some(Self { grenze, preise }))
    }

    /// Provider melden Usage nach dem Request. Das Ketten-Gate prueft vor
    /// jedem weiteren Request. Bei API-Backends entsprechen Kosten dem Gegenwert.
    pub(crate) fn kosten_gate(
        &self,
        ledger: std::sync::Arc<SqliteLedger>,
        run: RunId,
    ) -> kalnor_provider::KostenGate {
        schritt::kosten_gate(ledger, run, Some(self.preise.clone()), self.grenze)
    }

    /// Am Ende muss auch ein kurzer Lauf eine bewertbare Usage hinterlassen
    /// haben. Eine letzte Antwort genau auf dem Budget ist zulaessig.
    pub(crate) fn pruefen(&self, ev: &[Ereignis], abgeschlossen: bool) -> Result<(), String> {
        let kosten = schritt::laufkosten(ev, &self.preise);
        if kosten.equiv_unbekannt
            || (abgeschlossen && !ev.iter().any(|e| matches!(e.payload, Payload::Usage(_))))
        {
            return Err(
                "unknown_cost: API-equivalent cost of scheduled run is unknown.".to_owned(),
            );
        }
        if kosten.equiv > self.grenze {
            return Err(format!(
                "budget: usage {} micro-USD exceeds job budget of {} micro-USD.",
                kosten.equiv, self.grenze
            ));
        }
        Ok(())
    }
}

/// Abo-CLIs steuern ihre Requests selbst. Bei zu hohem oder unbekanntem
/// gemeldetem Gegenwert den Supervisor abbrechen. Die abschliessende Pruefung
/// in `run` erfasst auch Laeufe, die vor dem ersten Poll enden.
pub(crate) fn cli_mit_budget<T, E: std::fmt::Display>(
    budget: Option<&JobBudget>,
    ledger: &SqliteLedger,
    run: &RunId,
    abbruch: &Abbruch,
    starten: impl FnOnce() -> Result<T, E>,
) -> Result<(), String> {
    let ausfuehren = || starten().map(|_| ()).map_err(|e| e.to_string());
    let Some(budget) = budget else {
        return ausfuehren();
    };
    std::thread::scope(|scope| {
        let (ende, empfang) = std::sync::mpsc::channel::<()>();
        let wache = std::thread::Builder::new()
            .spawn_scoped(scope, move || {
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    empfang.recv_timeout(Duration::from_millis(250))
                {
                    let pruefung = ledger
                        .ereignisse(run)
                        .map_err(|_| "unknown_cost: ledger is unreadable.".to_owned())
                        .and_then(|ev| budget.pruefen(&ev, false));
                    if let Err(grund) = pruefung {
                        abbruch.ausloesen();
                        return Err(grund);
                    }
                }
                Ok(())
            })
            .map_err(|e| format!("schedule: failed to start budget check: {e}"))?;
        let ergebnis = ausfuehren();
        drop(ende);
        wache
            .join()
            .map_err(|_| "schedule: budget check aborted".to_owned())??;
        ergebnis
    })
}
