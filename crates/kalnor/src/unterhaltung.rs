//! Gemeinsame Startprüfung für Folgeaufträge aus Terminal und Arbeitsfläche.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::Path;

use kalnor_ledger::{SqliteLedger, StateStore};
use kalnor_protokoll::{Payload, RunId};
use rustix::fs::{FlockOperation, Mode, OFlags, flock, open};

use crate::befehle::ist_terminal_zustand;
use crate::fehler::Fehler;

/// Laufbeziehungen mit Zustand. Ein vor dem eigentlichen Laufstart
/// gescheiterter Auftrag bleibt im Ledger, versperrt aber keine Fortsetzung.
pub(crate) struct Zweige {
    kinder: HashMap<String, (String, RunId)>,
}

impl Zweige {
    pub(crate) fn laden(ledger: &SqliteLedger) -> Result<Self, Fehler> {
        let laeufe: HashSet<_> = ledger
            .alle_zustaende()?
            .into_iter()
            .map(|lauf| lauf.run_id)
            .collect();
        let mut kinder = HashMap::new();
        for ereignis in ledger.beziehungs_ereignisse()? {
            let Payload::TaskSubmitted(auftrag) = ereignis.payload else {
                continue;
            };
            let (Some(eltern), Ok(id)) = (auftrag.parent_run_id, RunId::parse(&ereignis.run_id))
            else {
                continue;
            };
            if laeufe.contains(&id) {
                let kandidat = (ereignis.ts, id);
                let kind = kinder.entry(eltern).or_insert_with(|| kandidat.clone());
                if kandidat > *kind {
                    *kind = kandidat;
                }
            }
        }
        Ok(Self { kinder })
    }

    pub(crate) fn spitze(&self, start: &RunId) -> Result<RunId, Fehler> {
        let mut aktuell = start;
        for _ in 0..=self.kinder.len() {
            let Some((_, kind)) = self.kinder.get(aktuell.as_str()) else {
                return Ok(aktuell.clone());
            };
            aktuell = kind;
        }
        Err(Fehler::Bedienung(
            "Unterhaltung enthält einen Zyklus.".to_owned(),
        ))
    }
}

/// Hält die prozessübergreifende Sperre bis der Folgeauftrag beendet ist.
/// Normale Folgeaufträge desselben Vorgängers können damit keinen zweiten
/// Zweig starten. Bewusste Forks laufen über ihren eigenen Einstieg.
pub(crate) fn folge_beginnen(
    daten: &Path,
    ledger: &SqliteLedger,
    vorgaenger: &RunId,
) -> Result<File, Fehler> {
    let ordner = daten.join("folgesperren");
    std::fs::create_dir_all(&ordner)?;
    let datei = open(
        ordner.join(vorgaenger.as_str()),
        OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(std::io::Error::from)?;
    match flock(&datei, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(rustix::io::Errno::WOULDBLOCK) => {
            return Err(Fehler::Bedienung(
                "Ein anderer Folgeauftrag für diese Unterhaltung wird bereits gestartet."
                    .to_owned(),
            ));
        }
        Err(fehler) => return Err(std::io::Error::from(fehler).into()),
    }
    let stand = ledger.zustand(vorgaenger)?;
    if !ist_terminal_zustand(&stand.zustand)
        || Zweige::laden(ledger)?.spitze(vorgaenger)? != *vorgaenger
    {
        return Err(Fehler::Bedienung(
            "Die Unterhaltung ist inzwischen weitergelaufen. Bitte den Auftrag am aktuellen Stand erneut senden.".to_owned(),
        ));
    }
    Ok(File::from(datei))
}

#[cfg(test)]
mod tests {
    use kalnor_ledger::EventStore;
    use kalnor_protokoll::NeuesEreignis;
    use kalnor_protokoll::ereignis::AuftragEingereicht;

    use super::*;

    #[test]
    fn folgestart_reserviert_den_vorgaenger_und_lehnt_veralteten_stand_ab() {
        let daten = tempfile::tempdir().unwrap();
        let db = daten.path().join("ledger.sqlite");
        let cli = SqliteLedger::oeffnen(&db).unwrap();
        let web = SqliteLedger::oeffnen(&db).unwrap();
        let eltern = RunId::neu().unwrap();
        cli.anlegen(&eltern).unwrap();
        let lease = cli.lease_nehmen(&eltern, "test", 60_000).unwrap();
        for (revision, ziel) in ["starting", "running", "succeeded"].into_iter().enumerate() {
            cli.uebergang(&eltern, ziel, revision as u64, lease.epoche, "test")
                .unwrap();
        }

        let guard = folge_beginnen(daten.path(), &cli, &eltern).unwrap();
        assert!(folge_beginnen(daten.path(), &web, &eltern).is_err());
        let kind = RunId::neu().unwrap();
        cli.anhaengen(
            &kind,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-12-10T12:00:00Z".to_owned(),
                actor_id: "test".to_owned(),
                payload: Payload::TaskSubmitted(AuftragEingereicht {
                    prompt: "Folgeauftrag".to_owned(),
                    parent_run_id: Some(eltern.as_str().to_owned()),
                    access: None,
                }),
            },
        )
        .unwrap();
        drop(guard);

        // Ein Startfehler vor Anlage des Laufzustands blockiert die Unterhaltung nicht.
        assert!(folge_beginnen(daten.path(), &web, &eltern).is_ok());
        cli.anlegen(&kind).unwrap();
        assert_eq!(Zweige::laden(&web).unwrap().spitze(&eltern).unwrap(), kind);
        assert!(folge_beginnen(daten.path(), &web, &eltern).is_err());
    }
}
