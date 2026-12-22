//! `kalnor chat --resume` und `--continue`: Unterhaltung aus dem Ledger laden.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protokoll::{Ereignis, Payload, RunId, ZugriffArt};
use kalnor_provider::{sitzung_laden, sitzungs_verzeichnis};

use crate::backend::Backend;

/// Stand einer fortgesetzten Unterhaltung.
#[derive(Debug)]
pub struct Fortsetzung {
    /// Laeufe der Unterhaltung, aeltester zuerst.
    pub kette: Vec<RunId>,
    /// Sitzung des letzten Laufs, falls fortsetzbar.
    pub session: Option<String>,
    pub backend: Backend,
    pub modell: Option<String>,
    pub zugriff: String,
    pub reasoning: Option<String>,
    pub cwd: PathBuf,
    /// Werkzeugauswahl des letzten Laufs (`run_started`).
    pub mcp: Vec<String>,
    pub mcp_write: Vec<String>,
    pub skills: Option<String>,
    /// Letzte Wochenbeobachtung des fortgesetzten Laufs, wenn vorhanden.
    pub(super) wochenrest: Option<super::statuszeile::Wochenrest>,
}

fn vorgaenger(ereignisse: &[Ereignis]) -> Option<String> {
    ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::TaskSubmitted(auftrag) => auftrag.parent_run_id.clone(),
            _ => None,
        })
}

/// Letzter Lauf mit `run_started` im Ordner (nach Startzeit).
pub fn letzter_im_ordner(ledger: &SqliteLedger, cwd: &Path) -> Result<RunId, String> {
    let mut bester: Option<(String, RunId)> = None;
    for id in ledger.lauf_ids().map_err(|fehler| fehler.to_string())? {
        let ereignisse = ledger
            .ereignisse(&id)
            .map_err(|fehler| fehler.to_string())?;
        let Some(ordner) = ereignisse
            .iter()
            .find_map(|ereignis| match &ereignis.payload {
                Payload::RunStarted(gestartet) => gestartet.cwd.bekannt().cloned(),
                _ => None,
            })
        else {
            continue;
        };
        let pfad = Path::new(&ordner);
        let gleich =
            pfad == cwd || std::fs::canonicalize(pfad).is_ok_and(|kanonisch| kanonisch == cwd);
        if !gleich {
            continue;
        }
        let ts = ereignisse.first().map(|e| e.ts.clone()).unwrap_or_default();
        if bester.as_ref().is_none_or(|(beste, _)| ts > *beste) {
            bester = Some((ts, id));
        }
    }
    bester
        .map(|(_, id)| id)
        .ok_or_else(|| format!("Keine Unterhaltung in {} gefunden.", cwd.display()))
}

/// Eine sichtbare Zeile der numerischen Laufauswahl.
pub(super) struct Listeneintrag {
    pub id: RunId,
    pub zustand: String,
    pub zeit: String,
    pub cwd: String,
    pub prompt: String,
}

/// Liest die gekürzten Auftragstitel und sortiert die sichtbaren Läufe nach Startzeit.
pub(super) fn laufliste(
    ledger: &SqliteLedger,
    sichtbar: &HashMap<String, String>,
) -> Result<Vec<Listeneintrag>, String> {
    let mut eintraege: HashMap<_, _> = ledger
        .alle_zustaende()
        .map_err(|fehler| fehler.to_string())?
        .into_iter()
        .filter(|lauf| sichtbar.contains_key(lauf.run_id.as_str()))
        .map(|lauf| {
            (
                lauf.run_id.as_str().to_owned(),
                Listeneintrag {
                    id: lauf.run_id,
                    zustand: lauf.zustand,
                    zeit: String::new(),
                    cwd: String::new(),
                    prompt: String::new(),
                },
            )
        })
        .collect();
    for ereignis in ledger
        .beziehungs_ereignisse()
        .map_err(|fehler| fehler.to_string())?
    {
        let Some(lauf) = eintraege.get_mut(&ereignis.run_id) else {
            continue;
        };
        if lauf.zeit.is_empty() {
            lauf.zeit = ereignis.ts;
        }
        match ereignis.payload {
            Payload::TaskSubmitted(auftrag) => {
                lauf.prompt = crate::web::auftrags_titel_aus_prompt(&auftrag.prompt)
                    .map(|titel| kalnor_geheimnis::filtern(&titel))
                    .unwrap_or_default();
            }
            Payload::RunStarted(start) => {
                lauf.cwd = start.cwd.bekannt().cloned().unwrap_or_default();
            }
            _ => {}
        }
    }
    let mut liste: Vec<_> = eintraege.into_values().collect();
    liste.sort_unstable_by(|a, b| (&b.zeit, &b.id).cmp(&(&a.zeit, &a.id)));
    Ok(liste)
}

/// Laedt die Unterhaltung, zu der `start` gehoert (am juengsten Lauf).
pub fn laden(ledger: &SqliteLedger, daten: &Path, start: &RunId) -> Result<Fortsetzung, String> {
    ledger
        .zustand(start)
        .map_err(|_| format!("Lauf {start} ist unbekannt."))?;
    let spitze = crate::unterhaltung::Zweige::laden(ledger)
        .and_then(|zweige| zweige.spitze(start))
        .map_err(|fehler| fehler.to_string())?;
    let stand = ledger
        .zustand(&spitze)
        .map_err(|fehler| fehler.to_string())?;
    if !crate::befehle::ist_terminal_zustand(&stand.zustand) {
        return Err(format!(
            "Lauf {spitze} läuft noch (Zustand {}).",
            stand.zustand
        ));
    }
    laden_am_lauf(ledger, daten, &spitze)
}

/// Lädt genau diesen Lauf, auch während er aktiv ist.
pub(super) fn laden_am_lauf(
    ledger: &SqliteLedger,
    daten: &Path,
    spitze: &RunId,
) -> Result<Fortsetzung, String> {
    let ereignisse = ledger
        .ereignisse(spitze)
        .map_err(|fehler| fehler.to_string())?;
    let gestartet = ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunStarted(gestartet) => Some(gestartet),
            _ => None,
        })
        .ok_or_else(|| format!("Lauf {spitze} wurde nie gestartet."))?;
    let backend = Backend::parsen(Some(Backend::name_normalisiert(&gestartet.backend)))
        .map_err(|fehler| fehler.to_string())?;
    let cwd = gestartet
        .cwd
        .bekannt()
        .map(PathBuf::from)
        .ok_or_else(|| format!("Lauf {spitze} hat keinen Arbeitsordner."))?;
    let modell = match (&gestartet.server, gestartet.model.bekannt()) {
        (Some(server), Some(modell)) if backend == Backend::Lokal => {
            Some(format!("{server}:{modell}"))
        }
        (_, modell) => modell.cloned(),
    };
    let session = gestartet
        .session_id
        .bekannt()
        .filter(|session| !session.is_empty())
        .filter(|session| {
            !backend.ist_provider() || sitzung_laden(&sitzungs_verzeichnis(daten), session).is_ok()
        })
        .cloned();
    let zugriff = ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::TaskSubmitted(auftrag) => auftrag.access,
            _ => None,
        })
        .map_or("read", |art| match art {
            ZugriffArt::Schreiben => "write",
            ZugriffArt::Ausfuehren => "exec",
            ZugriffArt::Kein => "none",
            ZugriffArt::Lesen => "read",
        })
        .to_owned();
    let mut kette = vec![spitze.clone()];
    let reasoning = gestartet.effort.clone().or_else(|| {
        (backend == Backend::Lokal)
            .then(|| gestartet.reasoning.clone())
            .flatten()
    });
    let mcp = gestartet.mcp.clone().unwrap_or_default();
    let mcp_write = gestartet.mcp_write.clone().unwrap_or_default();
    let skills = match &gestartet.skills {
        Some(serde_json::Value::String(text)) => Some(text.clone()),
        Some(serde_json::Value::Array(liste)) => {
            let namen: Vec<&str> = liste.iter().filter_map(serde_json::Value::as_str).collect();
            Some(if namen.is_empty() {
                "none".to_owned()
            } else {
                namen.join(",")
            })
        }
        _ => None,
    };
    let mut aktuell = ereignisse.clone();
    for _ in 0..100_000 {
        let Some(eltern) = vorgaenger(&aktuell).and_then(|id| RunId::parse(&id).ok()) else {
            break;
        };
        if kette.contains(&eltern) {
            break;
        }
        let Ok(naechste) = ledger.ereignisse(&eltern) else {
            break;
        };
        kette.insert(0, eltern);
        aktuell = naechste;
    }
    Ok(Fortsetzung {
        wochenrest: super::statuszeile::woche(&ereignisse),
        kette,
        session,
        backend,
        modell,
        zugriff,
        reasoning,
        cwd,
        mcp,
        mcp_write,
        skills,
    })
}
