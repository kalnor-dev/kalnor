//! Schicht `lebenszyklus`: Ablaeufe auf dem gemeinsamen `LaufSpeicher`.
//!
//! Abschluss, Recovery und Aufloesen schreiben Ereignis und Uebergang in
//! derselben SQLite-Transaktion. Eine Wiederholung nach Erfolg ist
//! idempotent: Der Speicher erkennt den bereits erreichten Zustand und
//! schreibt nichts doppelt.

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

/// Fehler der Lebenszyklus-Ablaeufe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LebenszyklusFehler {
    /// Fehler im Ereignis-Speicher.
    Event(EventStoreFehler),
    /// Fehler im Zustands-Speicher.
    Zustand(ZustandsFehler),
    /// Fehler in der kombinierten Lauf-Speicher-Operation.
    Lauf(LaufFehler),
    /// Der Lauf ist nicht im Zustand `unknown`.
    NichtUnbekannt {
        /// Betroffene Lauf-ID.
        run_id: String,
        /// Vorgefundener Zustand des Laufs.
        ist: String,
    },
    /// Der Zielzustand ist kein Aufloesungszustand.
    KeinAufloesungszustand(String),
    /// Der Aufloesungsgrund ist leer.
    LeererGrund,
    /// Recovery konnte den Lease nicht rechtzeitig uebernehmen.
    LeaseZeitUeberschritten {
        /// Betroffene Lauf-ID.
        run_id: String,
    },
}

impl fmt::Display for LebenszyklusFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LebenszyklusFehler::Event(fehler) => write!(f, "Ereignis-Speicher: {fehler}"),
            LebenszyklusFehler::Zustand(fehler) => write!(f, "Zustands-Speicher: {fehler}"),
            LebenszyklusFehler::Lauf(fehler) => write!(f, "Lauf-Speicher: {fehler}"),
            LebenszyklusFehler::NichtUnbekannt { run_id, ist } => {
                write!(f, "Lauf {run_id} ist nicht unknown, sondern {ist}")
            }
            LebenszyklusFehler::KeinAufloesungszustand(ziel) => {
                write!(f, "kein Aufloesungszustand: {ziel}")
            }
            LebenszyklusFehler::LeererGrund => write!(f, "Aufloesungsgrund ist leer"),
            LebenszyklusFehler::LeaseZeitUeberschritten { run_id } => {
                write!(f, "Lease konnte nicht uebernommen werden: {run_id}")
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

/// Auftrag zum Aufloesen eines Laufs im Zustand `unknown`.
pub struct Aufloesung<'a> {
    /// Zielzustand aus den erlaubten Aufloesungszustaenden.
    pub ziel: &'a str,
    /// Nicht-leere Begruendung der Entscheidung.
    pub grund: &'a str,
    /// Lease-Owner fuer die atomare Umschreibung.
    pub owner: &'a str,
    /// Lease-Dauer in Millisekunden.
    pub lease_ms: u64,
    /// Akteur im erzeugten `run_resolved`-Ereignis.
    pub actor_id: &'a str,
    /// Zeitstempel im erzeugten Ereignis (RFC 3339 UTC).
    pub ts: &'a str,
}

/// Ergebnis eines Recovery-Aufrufs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryErgebnis {
    /// Nichts geaendert: Der Lauf war bereits `unknown` oder beendet.
    Unveraendert,
    /// Verwaister Lauf atomar mit einem `run_finished` (Status `orphaned`)
    /// nach `unknown` ueberfuehrt.
    Wiederhergestellt,
    /// Nie gestarteter Lauf (`queued`) mit Grund nach `cancelled` ueberfuehrt.
    QueuedAbgebrochen,
}

/// Ablaeufe auf dem gemeinsamen Lauf-Speicher.
pub struct Ablaeufe<'a, L: ?Sized> {
    lauf: &'a L,
}

impl<'a, L> Ablaeufe<'a, L>
where
    L: LaufSpeicher + ?Sized,
{
    /// Baut die Ablaeufe aus einem Verweis auf den Lauf-Speicher.
    #[must_use]
    pub fn neu(lauf: &'a L) -> Self {
        Self { lauf }
    }

    /// Legt einen Lauf an und startet ihn (`queued -> starting -> running`).
    ///
    /// # Errors
    ///
    /// Liefert [`LebenszyklusFehler::Event`], [`LebenszyklusFehler::Zustand`]
    /// oder [`LebenszyklusFehler::Lauf`], wenn Anlegen, Ereignisanhang,
    /// Lease-Uebernahme oder Zustandsuebergang fehlschlaegt.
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

    /// Schliesst einen Lauf ab. Ereignis und Uebergang sind atomar; ein
    /// zweiter Aufruf mit bereits erreichtem Terminalzustand ist idempotent.
    ///
    /// # Errors
    ///
    /// Liefert [`LebenszyklusFehler::Zustand`] bei abweichendem Terminalzustand
    /// oder ungueltigem Lease sowie [`LebenszyklusFehler::Event`] oder
    /// [`LebenszyklusFehler::Lauf`] bei Speicherfehlern.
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

    /// Verlaengert einen gehaltenen Lease waehrend eines Laufs.
    ///
    /// # Errors
    ///
    /// Liefert [`LebenszyklusFehler::Zustand`], wenn der Lease nicht gehalten
    /// wird oder die Verlaengerung fehlschlaegt.
    pub fn lease_erneuern(
        &self,
        run_id: &RunId,
        owner: &str,
        epoche: u64,
        lease_ms: u64,
    ) -> Result<kalnor_ledger::Lease, LebenszyklusFehler> {
        Ok(self.lauf.lease_erneuern(run_id, owner, epoche, lease_ms)?)
    }

    /// Recovery fuer verwaiste Laeufe.
    ///
    /// Ein Lauf im Zustand `queued` wurde nie gestartet und wird mit Grund
    /// nach `cancelled` ueberfuehrt; der Grund steckt in einem `run_resolved`-
    /// Ereignis, das zusammen mit dem Uebergang atomar geschrieben wird.
    /// Fuer `starting`, `running` und `waiting_input` wird genau ein
    /// `run_finished` mit Status `orphaned` angehaengt und der Zustand
    /// atomar auf `unknown` gesetzt. `unknown` und terminale Zustaende
    /// bleiben unveraendert. `toter_owner` ist der nachweislich tote Lease-
    /// Owner; nur dessen Lease darf gebrochen werden. Bei `None` oder einem
    /// lebenden/unbekannten Owner wird nie gebrochen.
    ///
    /// # Errors
    ///
    /// Liefert [`LebenszyklusFehler::LeaseZeitUeberschritten`], wenn der Lease
    /// innerhalb der Frist nicht uebernommen werden konnte, sowie
    /// [`LebenszyklusFehler::Zustand`] oder [`LebenszyklusFehler::Lauf`] bei
    /// Speicherfehlern.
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

    /// Loest einen Lauf im Zustand `unknown` in einen Aufloesungszustand auf.
    ///
    /// # Errors
    ///
    /// Liefert [`LebenszyklusFehler::LeererGrund`] bei leerem Grund,
    /// [`LebenszyklusFehler::KeinAufloesungszustand`] bei unzulaessigem Ziel,
    /// [`LebenszyklusFehler::NichtUnbekannt`] wenn der Lauf nicht `unknown`
    /// ist, sowie [`LebenszyklusFehler::Zustand`] oder
    /// [`LebenszyklusFehler::Lauf`] bei Speicherfehlern.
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

/// Bildet einen `run_finished`-Status auf genau einen Lauf-Zustand ab.
///
/// `killed` heisst Abbruch durch den Bediener (`kalnor kill`, Signal an den
/// Supervisor) und wird `cancelled`. Erzwungenes Ende aus anderen Gruenden ist
/// `timeout` oder `crashed`. `rate_limited` wird `failed`: Der Auftrag ist
/// nicht erledigt und braucht einen neuen Versuch, abgebrochen hat niemand.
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
        // Lease bleibt gehalten; nur der nachweislich tote Owner darf ihn brechen.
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
