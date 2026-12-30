//! Layer `lebenszyklus`: workflows on top of the shared `LaufSpeicher`.
//!
//! Completion, recovery, and resolution write the event and transition in the
//! same SQLite transaction. Retrying after success is idempotent: the store
//! detects the already-reached state and does not write duplicates.

use std::fmt;
use std::time::{Duration, Instant};

use kalnor_ledger::{
    EventStoreFehler, LaufErgebnis, LaufFehler, LaufSpeicher, LaufZustand, ZustandsFehler,
};
use kalnor_protocol::ereignis::{
    Aufloesungszustand, LaufAufgeloest, LaufBeendet, LaufEndStatus, LaufGestartet,
};
use kalnor_protocol::lebenszyklus::Lebenszyklus;
use kalnor_protocol::{NeuesEreignis, Payload, RunId};

/// Errors produced by lifecycle workflows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LebenszyklusFehler {
    /// Event store error.
    Event(EventStoreFehler),
    /// State store error.
    Zustand(ZustandsFehler),
    /// Error in the combined run store operation.
    Lauf(LaufFehler),
    /// The run is not in the `unknown` state.
    NichtUnbekannt {
        /// Affected run ID.
        run_id: String,
        /// Current state found for the run.
        ist: String,
    },
    /// The target state is not a valid resolution state.
    KeinAufloesungszustand(String),
    /// The resolution reason is empty.
    LeererGrund,
    /// Recovery could not acquire the lease in time.
    LeaseZeitUeberschritten {
        /// Affected run ID.
        run_id: String,
    },
}

impl fmt::Display for LebenszyklusFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LebenszyklusFehler::Event(fehler) => write!(f, "event store: {fehler}"),
            LebenszyklusFehler::Zustand(fehler) => write!(f, "state store: {fehler}"),
            LebenszyklusFehler::Lauf(fehler) => write!(f, "run store: {fehler}"),
            LebenszyklusFehler::NichtUnbekannt { run_id, ist } => {
                write!(f, "run {run_id} is not unknown, it is {ist}")
            }
            LebenszyklusFehler::KeinAufloesungszustand(ziel) => {
                write!(f, "not a resolution state: {ziel}")
            }
            LebenszyklusFehler::LeererGrund => write!(f, "resolution reason is empty"),
            LebenszyklusFehler::LeaseZeitUeberschritten { run_id } => {
                write!(f, "could not acquire lease: {run_id}")
            }
        }
    }
}

impl std::error::Error for LebenszyklusFehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LebenszyklusFehler::Event(fehler) => Some(fehler),
            LebenszyklusFehler::Zustand(fehler) => Some(fehler),
            LebenszyklusFehler::Lauf(fehler) => Some(fehler),
            _ => None,
        }
    }
}

impl From<EventStoreFehler> for LebenszyklusFehler {
    fn from(fehler: EventStoreFehler) -> Self {
        LebenszyklusFehler::Event(fehler)
    }
}

impl From<ZustandsFehler> for LebenszyklusFehler {
    fn from(fehler: ZustandsFehler) -> Self {
        LebenszyklusFehler::Zustand(fehler)
    }
}

impl From<LaufFehler> for LebenszyklusFehler {
    fn from(fehler: LaufFehler) -> Self {
        LebenszyklusFehler::Lauf(fehler)
    }
}

/// Request to resolve a run in the `unknown` state.
pub struct Aufloesung<'a> {
    /// Target state from the allowed resolution states.
    pub ziel: &'a str,
    /// Non-empty rationale for the decision.
    pub grund: &'a str,
    /// Lease owner for the atomic update.
    pub owner: &'a str,
    /// Lease duration in milliseconds.
    pub lease_ms: u64,
    /// Actor recorded in the generated `run_resolved` event.
    pub actor_id: &'a str,
    /// Timestamp recorded in the generated event (RFC 3339 UTC).
    pub ts: &'a str,
}

/// Outcome of a recovery call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryErgebnis {
    /// Nothing changed: the run was already `unknown` or terminal.
    Unveraendert,
    /// Orphaned run atomically moved to `unknown` with a `run_finished` event
    /// (status `orphaned`).
    Wiederhergestellt,
    /// Never-started run (`queued`) moved to `cancelled` with a reason.
    QueuedAbgebrochen,
}

/// Lifecycle workflows over the shared run store.
pub struct Ablaeufe<'a, L: ?Sized> {
    lauf: &'a L,
}

impl<'a, L> Ablaeufe<'a, L>
where
    L: LaufSpeicher + ?Sized,
{
    /// Constructs workflows from a reference to the run store.
    #[must_use]
    pub fn neu(lauf: &'a L) -> Self {
        Self { lauf }
    }

    /// Creates and starts a run (`queued -> starting -> running`).
    ///
    /// # Errors
    ///
    /// Returns [`LebenszyklusFehler::Event`], [`LebenszyklusFehler::Zustand`],
    /// or [`LebenszyklusFehler::Lauf`] if creation, event append, lease
    /// acquisition, or state transition fails.
    pub fn starten(
        &self,
        run_id: &RunId,
        owner: &str,
        lease_ms: u64,
        actor_id: &str,
        ts: &str,
        gestartet: LaufGestartet,
    ) -> Result<kalnor_ledger::Lease, LebenszyklusFehler> {
        self.lauf.anlegen(run_id)?;
        self.lauf.anhaengen(
            run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: ts.to_owned(),
                actor_id: actor_id.to_owned(),
                payload: Payload::RunStarted(gestartet),
            },
        )?;
        let lease = self.lauf.lease_nehmen(run_id, owner, lease_ms)?;
        self.lauf
            .uebergang(run_id, "starting", 0, lease.epoche, owner)?;
        self.lauf
            .uebergang(run_id, "running", 1, lease.epoche, owner)?;
        Ok(lease)
    }

    /// Completes a run. Event and transition are atomic; a second call with
    /// the already-reached terminal state is idempotent.
    ///
    /// # Errors
    ///
    /// Returns [`LebenszyklusFehler::Zustand`] on a mismatched terminal state
    /// or invalid lease, and [`LebenszyklusFehler::Event`] or
    /// [`LebenszyklusFehler::Lauf`] on storage errors.
    pub fn abschliessen(
        &self,
        run_id: &RunId,
        owner: &str,
        epoche: u64,
        actor_id: &str,
        ts: &str,
        beendet: LaufBeendet,
    ) -> Result<LaufErgebnis, LebenszyklusFehler> {
        let ziel = ziel_aus_status(beendet.status);
        let zustand = self.lauf.zustand(run_id)?;
        if ist_terminal(&zustand.zustand)? {
            if zustand.zustand == ziel {
                return Ok(LaufErgebnis::BereitsAusgefuehrt {
                    revision: zustand.revision,
                });
            }
            return Err(LebenszyklusFehler::Zustand(ZustandsFehler::Beendet {
                run_id: run_id.as_str().to_owned(),
            }));
        }
        pruefe_gehaltenen_lease(&zustand, owner, epoche)?;
        let ergebnis = self.lauf.uebergang_mit_ereignis(
            run_id,
            ziel,
            zustand.revision,
            epoche,
            owner,
            &NeuesEreignis {
                schema_version: 0,
                ts: ts.to_owned(),
                actor_id: actor_id.to_owned(),
                payload: Payload::RunFinished(beendet),
            },
        )?;
        self.lauf.lease_abgeben(run_id, owner, epoche)?;
        Ok(ergebnis)
    }

    /// Renews a held lease during a run.
    ///
    /// # Errors
    ///
    /// Returns [`LebenszyklusFehler::Zustand`] if the lease is not held or
    /// renewal fails.
    pub fn lease_erneuern(
        &self,
        run_id: &RunId,
        owner: &str,
        epoche: u64,
        lease_ms: u64,
    ) -> Result<kalnor_ledger::Lease, LebenszyklusFehler> {
        Ok(self.lauf.lease_erneuern(run_id, owner, epoche, lease_ms)?)
    }

    /// Recovery for orphaned runs.
    ///
    /// A run in state `queued` was never started and is transitioned to
    /// `cancelled` with a reason stored in a `run_resolved` event written
    /// atomically alongside the transition. For `starting`, `running`, and
    /// `waiting_input`, exactly one `run_finished` with status `orphaned` is
    /// appended and the state is atomically set to `unknown`. `unknown` and
    /// terminal states remain unchanged. `toter_owner` identifies a provably
    /// dead lease owner; only that owner's lease may be broken. When `None`
    /// or when the owner is live or unknown, the lease is never broken.
    ///
    /// # Errors
    ///
    /// Returns [`LebenszyklusFehler::LeaseZeitUeberschritten`] if the lease
    /// could not be acquired before the deadline, and
    /// [`LebenszyklusFehler::Zustand`] or [`LebenszyklusFehler::Lauf`] on
    /// storage errors.
    pub fn recover(
        &self,
        run_id: &RunId,
        owner: &str,
        lease_ms: u64,
        actor_id: &str,
        ts: &str,
        toter_owner: Option<&str>,
    ) -> Result<RecoveryErgebnis, LebenszyklusFehler> {
        let frist = Instant::now() + Duration::from_secs(2);

        let zustand = self.lauf.zustand(run_id)?;
        if zustand.zustand == "unknown" || ist_terminal(&zustand.zustand)? {
            return Ok(RecoveryErgebnis::Unveraendert);
        }

        let lease = match self.lease_fuer_recovery(run_id, owner, lease_ms, frist, toter_owner) {
            Ok(lease) => lease,
            Err(LebenszyklusFehler::LeaseZeitUeberschritten { .. }) => {
                let akt = self.lauf.zustand(run_id)?;
                if akt.zustand == "unknown" || ist_terminal(&akt.zustand)? {
                    return Ok(RecoveryErgebnis::Unveraendert);
                }
                return Err(LebenszyklusFehler::LeaseZeitUeberschritten {
                    run_id: run_id.as_str().to_owned(),
                });
            }
            Err(fehler) => return Err(fehler),
        };

        let akt = self.lauf.zustand(run_id)?;
        if akt.zustand == "unknown" || ist_terminal(&akt.zustand)? {
            self.lauf.lease_abgeben(run_id, owner, lease.epoche)?;
            return Ok(RecoveryErgebnis::Unveraendert);
        }

        let (nach, ereignis, angewendet) = match akt.zustand.as_str() {
            "queued" => (
                "cancelled",
                self.run_resolved_ereignis(
                    actor_id,
                    ts,
                    Aufloesungszustand::Cancelled,
                    "nie gestartet",
                ),
                RecoveryErgebnis::QueuedAbgebrochen,
            ),
            "starting" | "running" | "waiting_input" | "waiting_plan_approval" => (
                "unknown",
                self.orphaned_ereignis(actor_id, ts),
                RecoveryErgebnis::Wiederhergestellt,
            ),
            _ => {
                self.lauf.lease_abgeben(run_id, owner, lease.epoche)?;
                return Ok(RecoveryErgebnis::Unveraendert);
            }
        };

        let ergebnis = self.lauf.uebergang_mit_ereignis(
            run_id,
            nach,
            akt.revision,
            lease.epoche,
            owner,
            &ereignis,
        )?;
        self.lauf.lease_abgeben(run_id, owner, lease.epoche)?;
        Ok(match ergebnis {
            LaufErgebnis::Angewendet { .. } => angewendet,
            LaufErgebnis::BereitsAusgefuehrt { .. } => RecoveryErgebnis::Unveraendert,
        })
    }

    fn lease_fuer_recovery(
        &self,
        run_id: &RunId,
        owner: &str,
        lease_ms: u64,
        frist: Instant,
        toter_owner: Option<&str>,
    ) -> Result<kalnor_ledger::Lease, LebenszyklusFehler> {
        if let Some(alter) = toter_owner {
            let zustand = self.lauf.zustand(run_id)?;
            if zustand
                .lease
                .as_ref()
                .is_some_and(|lease| lease.owner == alter)
            {
                match self.lauf.lease_brechen(run_id, alter, owner, lease_ms) {
                    Ok(lease) => return Ok(lease),
                    Err(kalnor_ledger::ZustandsFehler::LeaseBelegt { .. }) => {}
                    Err(fehler) => return Err(LebenszyklusFehler::Zustand(fehler)),
                }
            }
        }

        match self.lease_uebernehmen_mit_frist(run_id, owner, lease_ms, frist) {
            Some(lease) => Ok(lease),
            None => {
                if let Some(alter) = toter_owner {
                    match self.lauf.lease_brechen(run_id, alter, owner, lease_ms) {
                        Ok(lease) => return Ok(lease),
                        Err(kalnor_ledger::ZustandsFehler::LeaseBelegt { .. }) => {}
                        Err(fehler) => return Err(LebenszyklusFehler::Zustand(fehler)),
                    }
                }
                Err(LebenszyklusFehler::LeaseZeitUeberschritten {
                    run_id: run_id.as_str().to_owned(),
                })
            }
        }
    }

    /// Resolves a run in state `unknown` to a resolution state.
    ///
    /// # Errors
    ///
    /// Returns [`LebenszyklusFehler::LeererGrund`] if the reason is empty,
    /// [`LebenszyklusFehler::KeinAufloesungszustand`] for a disallowed target,
    /// [`LebenszyklusFehler::NichtUnbekannt`] if the run is not `unknown`, and
    /// [`LebenszyklusFehler::Zustand`] or [`LebenszyklusFehler::Lauf`] on
    /// storage errors.
    pub fn aufloesen(
        &self,
        run_id: &RunId,
        auftrag: Aufloesung<'_>,
    ) -> Result<LaufErgebnis, LebenszyklusFehler> {
        if auftrag.grund.is_empty() {
            return Err(LebenszyklusFehler::LeererGrund);
        }
        let zielzustand = aufloesungszustand(auftrag.ziel)?;
        let zustand = self.lauf.zustand(run_id)?;
        if zustand.zustand == auftrag.ziel {
            return Ok(LaufErgebnis::BereitsAusgefuehrt {
                revision: zustand.revision,
            });
        }
        if zustand.zustand != "unknown" {
            return Err(LebenszyklusFehler::NichtUnbekannt {
                run_id: run_id.as_str().to_owned(),
                ist: zustand.zustand.clone(),
            });
        }
        let lease = self
            .lauf
            .lease_uebernehmen(run_id, auftrag.owner, auftrag.lease_ms)?;
        let akt = self.lauf.zustand(run_id)?;
        if akt.zustand != "unknown" {
            self.lauf
                .lease_abgeben(run_id, auftrag.owner, lease.epoche)?;
            return Err(LebenszyklusFehler::NichtUnbekannt {
                run_id: run_id.as_str().to_owned(),
                ist: akt.zustand.clone(),
            });
        }
        let ergebnis = self.lauf.uebergang_mit_ereignis(
            run_id,
            auftrag.ziel,
            akt.revision,
            lease.epoche,
            auftrag.owner,
            &self.run_resolved_ereignis(auftrag.actor_id, auftrag.ts, zielzustand, auftrag.grund),
        )?;
        self.lauf
            .lease_abgeben(run_id, auftrag.owner, lease.epoche)?;
        Ok(ergebnis)
    }

    fn lease_uebernehmen_mit_frist(
        &self,
        run_id: &RunId,
        owner: &str,
        lease_ms: u64,
        frist: Instant,
    ) -> Option<kalnor_ledger::Lease> {
        loop {
            match self.lauf.lease_uebernehmen(run_id, owner, lease_ms) {
                Ok(lease) => return Some(lease),
                Err(ZustandsFehler::LeaseBelegt { .. }) if Instant::now() < frist => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return None,
            }
        }
    }

    fn orphaned_ereignis(&self, actor_id: &str, ts: &str) -> NeuesEreignis {
        NeuesEreignis {
            schema_version: 0,
            ts: ts.to_owned(),
            actor_id: actor_id.to_owned(),
            payload: Payload::RunFinished(LaufBeendet {
                status: LaufEndStatus::Orphaned,
                exit_code: None,
                signal: None,
                detail: kalnor_protocol::Wert::Unbekannt,
                reported_cost_micro_usd: None,
                failure: None,
            }),
        }
    }

    fn run_resolved_ereignis(
        &self,
        actor_id: &str,
        ts: &str,
        zustand: Aufloesungszustand,
        grund: &str,
    ) -> NeuesEreignis {
        NeuesEreignis {
            schema_version: 0,
            ts: ts.to_owned(),
            actor_id: actor_id.to_owned(),
            payload: Payload::RunResolved(LaufAufgeloest {
                state: zustand,
                reason: grund.to_owned(),
            }),
        }
    }
}

/// Maps a `run_finished` status to exactly one run state.
///
/// `killed` means operator cancellation (`kalnor kill`, signal to the
/// supervisor) and maps to `cancelled`. Forced termination for other reasons
/// is `timeout` or `crashed`. `rate_limited` maps to `failed`: the task is not
/// done and needs a retry; nobody canceled it.
#[must_use]
pub fn ziel_aus_status(status: LaufEndStatus) -> &'static str {
    match status {
        LaufEndStatus::Completed => "succeeded",
        LaufEndStatus::Error => "failed",
        LaufEndStatus::RateLimited => "failed",
        LaufEndStatus::Killed => "cancelled",
        LaufEndStatus::Timeout => "failed",
        LaufEndStatus::Orphaned => "unknown",
        LaufEndStatus::Crashed => "failed",
        LaufEndStatus::Unknown => "unknown",
    }
}

fn pruefe_gehaltenen_lease(
    zustand: &LaufZustand,
    owner: &str,
    epoche: u64,
) -> Result<(), ZustandsFehler> {
    if zustand.epoche != epoche {
        return Err(ZustandsFehler::VeralteteEpoche {
            erwartet: epoche,
            ist: zustand.epoche,
        });
    }
    if zustand
        .lease
        .as_ref()
        .is_some_and(|lease| lease.owner == owner)
    {
        Ok(())
    } else {
        Err(ZustandsFehler::LeaseBelegt {
            run_id: zustand.run_id.as_str().to_owned(),
        })
    }
}

fn ist_terminal(zustand: &str) -> Result<bool, LebenszyklusFehler> {
    let tabelle = Lebenszyklus::eingebettet().map_err(|fehler| {
        LebenszyklusFehler::Zustand(ZustandsFehler::Lebenszyklus(fehler.to_string()))
    })?;
    Ok(tabelle.terminal.iter().any(|ziel| ziel.as_str() == zustand))
}

fn aufloesungszustand(ziel: &str) -> Result<Aufloesungszustand, LebenszyklusFehler> {
    match ziel {
        "cancelled-by-operator" => Ok(Aufloesungszustand::CancelledByOperator),
        "tombstoned" => Ok(Aufloesungszustand::Tombstoned),
        "superseded" => Ok(Aufloesungszustand::Superseded),
        _ => Err(LebenszyklusFehler::KeinAufloesungszustand(ziel.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    #[cfg(not(windows))]
    use std::path::PathBuf;
    #[cfg(not(windows))]
    use std::thread;

    use kalnor_ledger::{EventStore, LaufErgebnis, SqliteLedger, StateStore};
    use kalnor_protocol::RunId;
    use kalnor_protocol::ereignis::LaufEndStatus;
    use kalnor_protocol::wert::Wert;

    use super::{Ablaeufe, Aufloesung, LebenszyklusFehler, RecoveryErgebnis, ziel_aus_status};

    const RUN: &str = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn run_id() -> RunId {
        RunId::parse(RUN).unwrap()
    }

    fn gestartet() -> kalnor_protocol::ereignis::LaufGestartet {
        kalnor_protocol::ereignis::LaufGestartet {
            server: None,
            server_kind: None,
            mcp: None,
            mcp_write: None,
            allow_risk: None,
            skills: None,
            reasoning: None,
            backend: "claude".to_owned(),
            session_id: Wert::Bekannt("sess".to_owned()),
            model: Wert::Bekannt("claude-sonnet-5-5".to_owned()),
            cwd: Wert::Bekannt("/work".to_owned()),
            workcopy_id: None,
            effort: None,
        }
    }

    fn beendet(status: LaufEndStatus) -> kalnor_protocol::ereignis::LaufBeendet {
        kalnor_protocol::ereignis::LaufBeendet {
            status,
            exit_code: Some(0),
            signal: None,
            detail: Wert::Bekannt("fertig".to_owned()),
            reported_cost_micro_usd: None,
            failure: None,
        }
    }

    fn neuer_speicher() -> (tempfile::TempDir, SqliteLedger) {
        let verzeichnis = tempfile::tempdir().unwrap();
        #[cfg(not(windows))]
        let speicher = SqliteLedger::oeffnen(verzeichnis.path().join("ledger.sqlite")).unwrap();
        #[cfg(windows)]
        let speicher = SqliteLedger::synthetischer_testspeicher().unwrap();
        (verzeichnis, speicher)
    }

    #[cfg(not(windows))]
    fn pfad(verzeichnis: &tempfile::TempDir) -> PathBuf {
        verzeichnis.path().join("ledger.sqlite")
    }

    #[test]
    fn abbildung_ist_vollstaendig_und_eindeutig() {
        let status = [
            LaufEndStatus::Completed,
            LaufEndStatus::Error,
            LaufEndStatus::RateLimited,
            LaufEndStatus::Killed,
            LaufEndStatus::Timeout,
            LaufEndStatus::Orphaned,
            LaufEndStatus::Crashed,
            LaufEndStatus::Unknown,
        ];
        let ziele: Vec<&str> = status.iter().map(|s| ziel_aus_status(*s)).collect();
        assert_eq!(
            ziele,
            vec![
                "succeeded",
                "failed",
                "failed",
                "cancelled",
                "failed",
                "unknown",
                "failed",
                "unknown"
            ]
        );
        for ziel in ziele {
            assert!(
                [
                    "queued",
                    "starting",
                    "running",
                    "waiting_input",
                    "succeeded",
                    "failed",
                    "cancelled",
                    "unknown",
                    "cancelled-by-operator",
                    "tombstoned",
                    "superseded"
                ]
                .contains(&ziel)
            );
        }
    }

    #[test]
    fn starten_fuehrt_zu_running_mit_lease() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let ablauf = Ablaeufe::neu(&speicher);
        let lease = ablauf
            .starten(
                &run_id(),
                "owner-a",
                60_000,
                "runner",
                "2026-11-08T10:00:00.000Z",
                gestartet(),
            )
            .unwrap();
        assert_eq!(lease.owner, "owner-a");
        assert_eq!(lease.epoche, 1);
        let zustand = speicher.zustand(&run_id()).unwrap();
        assert_eq!(zustand.zustand, "running");
        assert_eq!(zustand.revision, 2);
        assert_eq!(speicher.ereignisse(&run_id()).unwrap().len(), 1);
    }

    #[test]
    fn abschliessen_haengt_ereignis_und_uebergang_atomar_an() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let ablauf = Ablaeufe::neu(&speicher);
        let lease = ablauf
            .starten(
                &run_id(),
                "owner-a",
                60_000,
                "runner",
                "2026-11-08T10:00:00.000Z",
                gestartet(),
            )
            .unwrap();
        let ergebnis = ablauf
            .abschliessen(
                &run_id(),
                "owner-a",
                lease.epoche,
                "runner",
                "2026-11-08T10:00:06.000Z",
                beendet(LaufEndStatus::Completed),
            )
            .unwrap();
        assert!(matches!(
            ergebnis,
            LaufErgebnis::Angewendet { revision: 3, .. }
        ));
        assert_eq!(speicher.zustand(&run_id()).unwrap().zustand, "succeeded");
        assert_eq!(speicher.ereignisse(&run_id()).unwrap().len(), 2);
        assert_eq!(speicher.zustand(&run_id()).unwrap().lease, None);
    }

    #[test]
    fn abschliessen_ist_idempotent() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let ablauf = Ablaeufe::neu(&speicher);
        let lease = ablauf
            .starten(
                &run_id(),
                "owner-a",
                60_000,
                "runner",
                "2026-11-08T10:00:00.000Z",
                gestartet(),
            )
            .unwrap();
        let epoche = lease.epoche;
        ablauf
            .abschliessen(
                &run_id(),
                "owner-a",
                epoche,
                "runner",
                "2026-11-08T10:00:06.000Z",
                beendet(LaufEndStatus::Completed),
            )
            .unwrap();
        let zweites = ablauf
            .abschliessen(
                &run_id(),
                "owner-a",
                epoche,
                "runner",
                "2026-11-08T10:00:07.000Z",
                beendet(LaufEndStatus::Completed),
            )
            .unwrap();
        assert!(matches!(
            zweites,
            LaufErgebnis::BereitsAusgefuehrt { revision: 3 }
        ));
        assert_eq!(speicher.ereignisse(&run_id()).unwrap().len(), 2);
    }

    #[test]
    fn abschliessen_mit_veralteter_epoche_wird_abgelehnt() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let ablauf = Ablaeufe::neu(&speicher);
        let lease = ablauf
            .starten(
                &run_id(),
                "owner-a",
                60_000,
                "runner",
                "2026-11-08T10:00:00.000Z",
                gestartet(),
            )
            .unwrap();
        let ergebnis = ablauf.abschliessen(
            &run_id(),
            "owner-a",
            lease.epoche + 7,
            "runner",
            "2026-11-08T10:00:06.000Z",
            beendet(LaufEndStatus::Completed),
        );
        assert!(matches!(
            ergebnis,
            Err(LebenszyklusFehler::Zustand(
                kalnor_ledger::ZustandsFehler::VeralteteEpoche { .. }
            ))
        ));
        assert_eq!(speicher.ereignisse(&run_id()).unwrap().len(), 1);
    }

    #[test]
    fn recovery_aus_running_setzt_unknown_und_ist_idempotent() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let ablauf = Ablaeufe::neu(&speicher);
        let lease = ablauf
            .starten(
                &run_id(),
                "owner-a",
                60_000,
                "runner",
                "2026-11-08T10:00:00.000Z",
                gestartet(),
            )
            .unwrap();
        speicher
            .lease_abgeben(&run_id(), "owner-a", lease.epoche)
            .unwrap();
        let erstes = ablauf
            .recover(
                &run_id(),
                "recovery",
                60_000,
                "recovery",
                "2026-11-08T10:00:07.000Z",
                None,
            )
            .unwrap();
        assert_eq!(erstes, RecoveryErgebnis::Wiederhergestellt);
        assert_eq!(speicher.zustand(&run_id()).unwrap().zustand, "unknown");
        assert_eq!(speicher.ereignisse(&run_id()).unwrap().len(), 2);
        let zweites = ablauf
            .recover(
                &run_id(),
                "recovery",
                60_000,
                "recovery",
                "2026-11-08T10:00:08.000Z",
                None,
            )
            .unwrap();
        assert_eq!(zweites, RecoveryErgebnis::Unveraendert);
        assert_eq!(speicher.ereignisse(&run_id()).unwrap().len(), 2);
    }

    #[test]
    fn recovery_bricht_lease_eines_toten_owners() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let ablauf = Ablaeufe::neu(&speicher);
        let lease = ablauf
            .starten(
                &run_id(),
                "owner-a",
                60_000,
                "runner",
                "2026-11-08T10:00:00.000Z",
                gestartet(),
            )
            .unwrap();
        // Lease stays held; only the provably dead owner may break it.
        let ergebnis = ablauf
            .recover(
                &run_id(),
                "recovery",
                60_000,
                "recovery",
                "2026-11-08T10:00:07.000Z",
                Some("owner-a"),
            )
            .unwrap();
        assert_eq!(ergebnis, RecoveryErgebnis::Wiederhergestellt);
        assert_eq!(speicher.zustand(&run_id()).unwrap().zustand, "unknown");
        assert_eq!(speicher.ereignisse(&run_id()).unwrap().len(), 2);
        let zustand = speicher.zustand(&run_id()).unwrap();
        assert_eq!(zustand.epoche, lease.epoche + 1);
    }

    #[test]
    fn recovery_aus_queued_bricht_mit_grund_ab() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let ablauf = Ablaeufe::neu(&speicher);
        speicher.anlegen(&run_id()).unwrap();
        let ergebnis = ablauf
            .recover(
                &run_id(),
                "recovery",
                60_000,
                "recovery",
                "2026-11-08T10:00:07.000Z",
                None,
            )
            .unwrap();
        assert_eq!(ergebnis, RecoveryErgebnis::QueuedAbgebrochen);
        assert_eq!(speicher.zustand(&run_id()).unwrap().zustand, "cancelled");
        let ereignisse = speicher.ereignisse(&run_id()).unwrap();
        assert_eq!(ereignisse.len(), 1);
        assert!(matches!(
            &ereignisse[0].payload,
            kalnor_protocol::Payload::RunResolved(kalnor_protocol::ereignis::LaufAufgeloest {
                state: kalnor_protocol::ereignis::Aufloesungszustand::Cancelled,
                reason,
            }) if reason == "nie gestartet"
        ));
    }

    #[test]
    fn recovery_aus_starting_setzt_unknown() {
        let (_verzeichnis, speicher) = neuer_speicher();
        speicher.anlegen(&run_id()).unwrap();
        let lease = speicher.lease_nehmen(&run_id(), "owner-a", 60_000).unwrap();
        speicher
            .uebergang(&run_id(), "starting", 0, lease.epoche, "owner-a")
            .unwrap();
        speicher
            .lease_abgeben(&run_id(), "owner-a", lease.epoche)
            .unwrap();
        let ablauf = Ablaeufe::neu(&speicher);
        let ergebnis = ablauf
            .recover(
                &run_id(),
                "recovery",
                60_000,
                "recovery",
                "2026-11-08T10:00:07.000Z",
                None,
            )
            .unwrap();
        assert_eq!(ergebnis, RecoveryErgebnis::Wiederhergestellt);
        assert_eq!(speicher.zustand(&run_id()).unwrap().zustand, "unknown");
        assert_eq!(speicher.ereignisse(&run_id()).unwrap().len(), 1);
    }

    #[test]
    fn recovery_aus_waiting_input_setzt_unknown() {
        let (_verzeichnis, speicher) = neuer_speicher();
        speicher.anlegen(&run_id()).unwrap();
        let lease = speicher.lease_nehmen(&run_id(), "owner-a", 60_000).unwrap();
        speicher
            .uebergang(&run_id(), "starting", 0, lease.epoche, "owner-a")
            .unwrap();
        speicher
            .uebergang(&run_id(), "running", 1, lease.epoche, "owner-a")
            .unwrap();
        speicher
            .uebergang(&run_id(), "waiting_input", 2, lease.epoche, "owner-a")
            .unwrap();
        speicher
            .lease_abgeben(&run_id(), "owner-a", lease.epoche)
            .unwrap();
        let ablauf = Ablaeufe::neu(&speicher);
        let ergebnis = ablauf
            .recover(
                &run_id(),
                "recovery",
                60_000,
                "recovery",
                "2026-11-08T10:00:07.000Z",
                None,
            )
            .unwrap();
        assert_eq!(ergebnis, RecoveryErgebnis::Wiederhergestellt);
        assert_eq!(speicher.zustand(&run_id()).unwrap().zustand, "unknown");
        assert_eq!(speicher.ereignisse(&run_id()).unwrap().len(), 1);
    }

    #[test]
    fn recovery_aus_waiting_plan_approval_setzt_unknown() {
        let (_verzeichnis, speicher) = neuer_speicher();
        speicher.anlegen(&run_id()).unwrap();
        let lease = speicher.lease_nehmen(&run_id(), "owner-a", 60_000).unwrap();
        speicher
            .uebergang(&run_id(), "starting", 0, lease.epoche, "owner-a")
            .unwrap();
        speicher
            .uebergang(&run_id(), "running", 1, lease.epoche, "owner-a")
            .unwrap();
        speicher
            .uebergang(
                &run_id(),
                "waiting_plan_approval",
                2,
                lease.epoche,
                "owner-a",
            )
            .unwrap();
        speicher
            .lease_abgeben(&run_id(), "owner-a", lease.epoche)
            .unwrap();
        let ablauf = Ablaeufe::neu(&speicher);
        let ergebnis = ablauf
            .recover(
                &run_id(),
                "recovery",
                60_000,
                "recovery",
                "2026-11-08T10:00:07.000Z",
                None,
            )
            .unwrap();
        assert_eq!(ergebnis, RecoveryErgebnis::Wiederhergestellt);
        assert_eq!(speicher.zustand(&run_id()).unwrap().zustand, "unknown");
        assert_eq!(speicher.ereignisse(&run_id()).unwrap().len(), 1);
    }

    #[test]
    fn recovery_laesst_terminal_unveraendert() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let ablauf = Ablaeufe::neu(&speicher);
        let lease = ablauf
            .starten(
                &run_id(),
                "owner-a",
                60_000,
                "runner",
                "2026-11-08T10:00:00.000Z",
                gestartet(),
            )
            .unwrap();
        ablauf
            .abschliessen(
                &run_id(),
                "owner-a",
                lease.epoche,
                "runner",
                "2026-11-08T10:00:06.000Z",
                beendet(LaufEndStatus::Completed),
            )
            .unwrap();
        let anzahl = speicher.ereignisse(&run_id()).unwrap().len();
        let ergebnis = ablauf
            .recover(
                &run_id(),
                "recovery",
                60_000,
                "recovery",
                "2026-11-08T10:00:07.000Z",
                None,
            )
            .unwrap();
        assert_eq!(ergebnis, RecoveryErgebnis::Unveraendert);
        assert_eq!(speicher.zustand(&run_id()).unwrap().zustand, "succeeded");
        assert_eq!(speicher.ereignisse(&run_id()).unwrap().len(), anzahl);
    }

    #[test]
    fn unknown_wird_mit_grund_aufgeloest() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let ablauf = Ablaeufe::neu(&speicher);
        let lease = ablauf
            .starten(
                &run_id(),
                "owner-a",
                60_000,
                "runner",
                "2026-11-08T10:00:00.000Z",
                gestartet(),
            )
            .unwrap();
        speicher
            .lease_abgeben(&run_id(), "owner-a", lease.epoche)
            .unwrap();
        ablauf
            .recover(
                &run_id(),
                "recovery",
                60_000,
                "recovery",
                "2026-11-08T10:00:07.000Z",
                None,
            )
            .unwrap();
        let ergebnis = ablauf
            .aufloesen(
                &run_id(),
                Aufloesung {
                    ziel: "tombstoned",
                    grund: "manuell verworfen",
                    owner: "recovery",
                    lease_ms: 60_000,
                    actor_id: "recovery",
                    ts: "2026-11-08T10:00:08.000Z",
                },
            )
            .unwrap();
        assert!(matches!(
            ergebnis,
            LaufErgebnis::Angewendet { revision: 4, .. }
        ));
        assert_eq!(speicher.zustand(&run_id()).unwrap().zustand, "tombstoned");
        let ereignisse = speicher.ereignisse(&run_id()).unwrap();
        assert_eq!(ereignisse.len(), 3);
        assert!(matches!(
            &ereignisse[2].payload,
            kalnor_protocol::Payload::RunResolved(kalnor_protocol::ereignis::LaufAufgeloest {
                state: kalnor_protocol::ereignis::Aufloesungszustand::Tombstoned,
                reason,
            }) if reason == "manuell verworfen"
        ));
    }

    #[test]
    fn aufloesen_mit_leerem_grund_wird_vor_lease_abgelehnt() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let ablauf = Ablaeufe::neu(&speicher);
        let lease = ablauf
            .starten(
                &run_id(),
                "owner-a",
                60_000,
                "runner",
                "2026-11-08T10:00:00.000Z",
                gestartet(),
            )
            .unwrap();
        speicher
            .lease_abgeben(&run_id(), "owner-a", lease.epoche)
            .unwrap();
        ablauf
            .recover(
                &run_id(),
                "recovery",
                60_000,
                "recovery",
                "2026-11-08T10:00:07.000Z",
                None,
            )
            .unwrap();
        let ergebnis = ablauf.aufloesen(
            &run_id(),
            Aufloesung {
                ziel: "tombstoned",
                grund: "",
                owner: "recovery",
                lease_ms: 60_000,
                actor_id: "recovery",
                ts: "2026-11-08T10:00:08.000Z",
            },
        );
        assert!(matches!(ergebnis, Err(LebenszyklusFehler::LeererGrund)));
        assert_eq!(speicher.zustand(&run_id()).unwrap().zustand, "unknown");
    }

    #[test]
    fn aufloesen_mit_unbekanntem_ziel_wird_abgelehnt() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let ablauf = Ablaeufe::neu(&speicher);
        let lease = ablauf
            .starten(
                &run_id(),
                "owner-a",
                60_000,
                "runner",
                "2026-11-08T10:00:00.000Z",
                gestartet(),
            )
            .unwrap();
        speicher
            .lease_abgeben(&run_id(), "owner-a", lease.epoche)
            .unwrap();
        ablauf
            .recover(
                &run_id(),
                "recovery",
                60_000,
                "recovery",
                "2026-11-08T10:00:07.000Z",
                None,
            )
            .unwrap();
        assert!(matches!(
            ablauf.aufloesen(
                &run_id(),
                Aufloesung {
                    ziel: "succeeded",
                    grund: "grund",
                    owner: "recovery",
                    lease_ms: 60_000,
                    actor_id: "recovery",
                    ts: "2026-11-08T10:00:08.000Z",
                },
            ),
            Err(LebenszyklusFehler::KeinAufloesungszustand(_))
        ));
    }

    #[test]
    fn lease_erneuern_waehrend_des_laufs() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let ablauf = Ablaeufe::neu(&speicher);
        let lease = ablauf
            .starten(
                &run_id(),
                "owner-a",
                60_000,
                "runner",
                "2026-11-08T10:00:00.000Z",
                gestartet(),
            )
            .unwrap();
        let verlaengert = ablauf
            .lease_erneuern(&run_id(), "owner-a", lease.epoche, 120_000)
            .unwrap();
        assert_eq!(verlaengert.owner, "owner-a");
        assert_eq!(verlaengert.epoche, lease.epoche);
        assert!(verlaengert.bis_ms >= lease.bis_ms);
    }

    #[test]
    #[cfg(not(windows))]
    fn parallele_recover_aufrufe_erzeugen_nur_ein_orphaned() {
        let verzeichnis = tempfile::tempdir().unwrap();
        let pfad = pfad(&verzeichnis);
        {
            let speicher = SqliteLedger::oeffnen(&pfad).unwrap();
            let ablauf = Ablaeufe::neu(&speicher);
            let lease = ablauf
                .starten(
                    &run_id(),
                    "owner-a",
                    60_000,
                    "runner",
                    "2026-11-08T10:00:00.000Z",
                    gestartet(),
                )
                .unwrap();
            speicher
                .lease_abgeben(&run_id(), "owner-a", lease.epoche)
                .unwrap();
        }
        let pfad_a = pfad.clone();
        let pfad_b = pfad.clone();
        let erster = thread::spawn(move || {
            let speicher = SqliteLedger::oeffnen(&pfad_a).unwrap();
            let ablauf = Ablaeufe::neu(&speicher);
            ablauf.recover(
                &run_id(),
                "recovery-a",
                60_000,
                "recovery",
                "2026-11-08T10:00:07.000Z",
                None,
            )
        });
        let zweiter = thread::spawn(move || {
            let speicher = SqliteLedger::oeffnen(&pfad_b).unwrap();
            let ablauf = Ablaeufe::neu(&speicher);
            ablauf.recover(
                &run_id(),
                "recovery-b",
                60_000,
                "recovery",
                "2026-11-08T10:00:07.000Z",
                None,
            )
        });
        let a = erster.join().unwrap().unwrap();
        let b = zweiter.join().unwrap().unwrap();
        assert!(matches!(
            (a, b),
            (
                RecoveryErgebnis::Wiederhergestellt,
                RecoveryErgebnis::Unveraendert
            ) | (
                RecoveryErgebnis::Unveraendert,
                RecoveryErgebnis::Wiederhergestellt
            )
        ));
        let speicher = SqliteLedger::oeffnen(&pfad).unwrap();
        assert_eq!(speicher.zustand(&run_id()).unwrap().zustand, "unknown");
        let ereignisse = speicher.ereignisse(&run_id()).unwrap();
        assert_eq!(ereignisse.len(), 2);
        assert_eq!(
            ereignisse
                .iter()
                .filter(|e| matches!(e.payload, kalnor_protocol::Payload::RunFinished(_)))
                .count(),
            1
        );
    }
}
