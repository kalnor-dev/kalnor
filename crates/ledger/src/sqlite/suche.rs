//! FTS5-Suchindex, Backfill und Fallback-Suche ohne Index.

use rusqlite::{Connection, OptionalExtension, params};

use kalnor_protocol::Ereignis;

use crate::fehler::{EventStoreFehler, LedgerFehler};
use crate::suche::{
    MAX_ASSISTENT_ZEICHEN, MAX_FEHLER_ZEICHEN, MAX_TASK_ZEICHEN, MAX_TOOL_ZEICHEN, SuchDokument,
    SuchTreffer, aenderung_aus_ereignis, auftrag_vorschau, such_woerter, text_anhaengen,
};

pub(super) fn hat_suchindex_auf_verbindung(
    verbindung: &Connection,
) -> Result<bool, rusqlite::Error> {
    let vorhanden: Option<i64> = verbindung
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'run_search_fts'",
            [],
            |zeile| zeile.get(0),
        )
        .optional()?;
    Ok(vorhanden.is_some())
}

pub(super) fn waehle_snippet<'a>(
    snip_task: &'a str,
    snip_assistant: &'a str,
    snip_tool: &'a str,
    snip_error: &'a str,
    snip_run_id: &'a str,
) -> (&'static str, &'a str) {
    let kandidaten = [
        ("task", snip_task),
        ("assistant_text", snip_assistant),
        ("tool_text", snip_tool),
        ("error_text", snip_error),
        ("run_id", snip_run_id),
    ];
    for (feld, snip) in kandidaten {
        if snip.contains('«') {
            return (feld, snip);
        }
    }
    for (feld, snip) in kandidaten {
        if !snip.trim().is_empty() {
            return (feld, snip);
        }
    }
    ("task", "")
}

/// Parst ein gespeichertes Ereignis aus `ereignis.kanonisch` und wendet den
/// Geheimnisfilter erneut auf `payload` an (Schutz auch fuer Altbestand).
pub(super) fn ereignis_gefiltert_parsen(kanonisch: &str) -> Option<Ereignis> {
    let mut wert: serde_json::Value = serde_json::from_str(kanonisch).ok()?;
    if let Some(payload) = wert.get("payload") {
        wert["payload"] = kalnor_security::filtern_wert(payload);
    }
    serde_json::from_value(wert).ok()
}

/// Fuellt `run_search_doc` (und per Trigger `run_search_fts`) beim Upgrade von
/// Schema v1 auf v2 einmalig aus den bestehenden, geheimnisgefilterten Ereignissen.
pub(super) fn backfill_suche(tx: &Connection) -> Result<(), LedgerFehler> {
    let mut stmt = tx.prepare("SELECT run_id, kanonisch FROM ereignis ORDER BY run_id, seq")?;
    let mut zeilen = stmt.query([])?;
    let mut aktueller_lauf: Option<SuchDokument> = None;

    while let Some(zeile) = zeilen.next()? {
        let run_id: String = zeile.get(0)?;
        let kanonisch: String = zeile.get(1)?;
        let Some(ereignis) = ereignis_gefiltert_parsen(&kanonisch) else {
            continue;
        };
        let Some(aenderung) = aenderung_aus_ereignis(&ereignis) else {
            continue;
        };
        let wechseln = aktueller_lauf
            .as_ref()
            .is_some_and(|doc| doc.run_id != run_id);
        if wechseln && let Some(doc) = aktueller_lauf.take() {
            speichere_suchdokument(tx, &doc)?;
        }
        let doc = aktueller_lauf.get_or_insert_with(|| SuchDokument::neu(run_id));
        doc.uebernehme(&aenderung);
    }
    if let Some(doc) = aktueller_lauf {
        speichere_suchdokument(tx, &doc)?;
    }
    Ok(())
}

pub(super) fn speichere_suchdokument(
    verbindung: &Connection,
    doc: &SuchDokument,
) -> Result<(), rusqlite::Error> {
    verbindung.execute(
        "INSERT OR REPLACE INTO run_search_doc
             (run_id, backend, cwd, model, started_ts, updated_ts,
              task, assistant_text, tool_text, error_text)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            doc.run_id,
            doc.backend,
            doc.cwd,
            doc.model,
            doc.started_ts,
            doc.updated_ts,
            doc.task,
            doc.assistant_text,
            doc.tool_text,
            doc.error_text,
        ],
    )?;
    Ok(())
}

/// Pflegt `run_search_doc` (und per Trigger `run_search_fts`) inkrementell fuer
/// ein neu geschriebenes, bereits geheimnisgefiltertes Ereignis.
pub(super) fn indexiere_ereignis(
    verbindung: &Connection,
    ereignis: &Ereignis,
) -> Result<(), EventStoreFehler> {
    let Some(aenderung) = aenderung_aus_ereignis(ereignis) else {
        return Ok(());
    };
    let bestehend: Option<SuchDokument> = verbindung
        .query_row(
            "SELECT run_id, backend, model, cwd, started_ts, updated_ts,
                    task, assistant_text, tool_text, error_text
             FROM run_search_doc
             WHERE run_id = ?1",
            params![ereignis.run_id],
            |zeile| {
                Ok(SuchDokument {
                    run_id: zeile.get(0)?,
                    backend: zeile.get(1)?,
                    model: zeile.get(2)?,
                    cwd: zeile.get(3)?,
                    started_ts: zeile.get(4)?,
                    updated_ts: zeile.get(5)?,
                    task: zeile.get(6)?,
                    assistant_text: zeile.get(7)?,
                    tool_text: zeile.get(8)?,
                    error_text: zeile.get(9)?,
                })
            },
        )
        .optional()?;

    let Some(mut doc) = bestehend else {
        let mut neu = SuchDokument::neu(ereignis.run_id.clone());
        neu.uebernehme(&aenderung);
        speichere_suchdokument(verbindung, &neu)?;
        return Ok(());
    };

    let meta_geaendert = aktualisiere_such_meta(&mut doc, &aenderung);
    let text_geaendert = aktualisiere_such_text(&mut doc, &aenderung);

    if text_geaendert {
        verbindung.execute(
            "UPDATE run_search_doc
             SET backend = ?1, cwd = ?2, model = ?3, started_ts = ?4, updated_ts = ?5,
                 task = ?6, assistant_text = ?7, tool_text = ?8, error_text = ?9
             WHERE run_id = ?10",
            params![
                doc.backend,
                doc.cwd,
                doc.model,
                doc.started_ts,
                doc.updated_ts,
                doc.task,
                doc.assistant_text,
                doc.tool_text,
                doc.error_text,
                doc.run_id,
            ],
        )?;
    } else if meta_geaendert {
        // Aktualisiert nur Metadaten; der FTS5-UPDATE-Trigger feuert dabei nicht.
        verbindung.execute(
            "UPDATE run_search_doc
             SET backend = ?1, cwd = ?2, model = ?3, started_ts = ?4, updated_ts = ?5
             WHERE run_id = ?6",
            params![
                doc.backend,
                doc.cwd,
                doc.model,
                doc.started_ts,
                doc.updated_ts,
                doc.run_id,
            ],
        )?;
    }
    Ok(())
}

fn aktualisiere_such_meta(doc: &mut SuchDokument, aenderung: &crate::suche::SuchAenderung) -> bool {
    let mut geaendert = false;
    if doc.started_ts.is_empty() && !aenderung.ts.is_empty() {
        doc.started_ts.clone_from(&aenderung.ts);
        geaendert = true;
    }
    if doc.updated_ts != aenderung.ts && !aenderung.ts.is_empty() {
        doc.updated_ts.clone_from(&aenderung.ts);
        geaendert = true;
    }
    for (ziel, quelle) in [
        (&mut doc.backend, aenderung.backend.as_deref()),
        (&mut doc.model, aenderung.model.as_deref()),
        (&mut doc.cwd, aenderung.cwd.as_deref()),
    ] {
        if let Some(wert) = quelle
            && !wert.is_empty()
            && ziel.as_str() != wert
        {
            ziel.clear();
            ziel.push_str(wert);
            geaendert = true;
        }
    }
    geaendert
}

fn aktualisiere_such_text(doc: &mut SuchDokument, aenderung: &crate::suche::SuchAenderung) -> bool {
    if !aenderung.hat_text() {
        return false;
    }
    let mut geaendert = false;
    if let Some(task) = &aenderung.task {
        geaendert |= text_anhaengen(&mut doc.task, task, MAX_TASK_ZEICHEN);
    }
    if let Some(text) = &aenderung.assistant_text {
        geaendert |= text_anhaengen(&mut doc.assistant_text, text, MAX_ASSISTENT_ZEICHEN);
    }
    if let Some(tool) = &aenderung.tool_text {
        geaendert |= text_anhaengen(&mut doc.tool_text, tool, MAX_TOOL_ZEICHEN);
    }
    if let Some(fehler) = &aenderung.error_text {
        geaendert |= text_anhaengen(&mut doc.error_text, fehler, MAX_FEHLER_ZEICHEN);
    }
    geaendert
}

fn lade_suchdokumente(verbindung: &Connection) -> Result<Vec<SuchDokument>, EventStoreFehler> {
    let mut stmt =
        verbindung.prepare("SELECT run_id, kanonisch FROM ereignis ORDER BY run_id, seq")?;
    let mut zeilen = stmt.query([])?;
    let mut docs: Vec<SuchDokument> = Vec::new();
    let mut aktuell: Option<SuchDokument> = None;
    while let Some(zeile) = zeilen.next()? {
        let run_id: String = zeile.get(0)?;
        let kanonisch: String = zeile.get(1)?;
        let Some(ereignis) = ereignis_gefiltert_parsen(&kanonisch) else {
            continue;
        };
        let Some(aenderung) = aenderung_aus_ereignis(&ereignis) else {
            continue;
        };
        if aktuell.as_ref().is_some_and(|d| d.run_id != run_id)
            && let Some(fertig) = aktuell.take()
        {
            docs.push(fertig);
        }
        let doc = aktuell.get_or_insert_with(|| SuchDokument::neu(run_id));
        doc.uebernehme(&aenderung);
    }
    if let Some(fertig) = aktuell {
        docs.push(fertig);
    }
    Ok(docs)
}

fn dokument_zu_treffer(
    doc: SuchDokument,
    woerter: &[String],
    zustaende: &std::collections::HashMap<String, String>,
) -> Option<SuchTreffer> {
    let gesamt = format!(
        "{}\n{}\n{}\n{}\n{}",
        doc.run_id, doc.task, doc.assistant_text, doc.tool_text, doc.error_text
    )
    .to_lowercase();
    if !woerter.iter().all(|w| gesamt.contains(w.as_str())) {
        return None;
    }
    let (feld, quelle) = [
        ("task", doc.task.as_str()),
        ("assistant_text", doc.assistant_text.as_str()),
        ("tool_text", doc.tool_text.as_str()),
        ("error_text", doc.error_text.as_str()),
        ("run_id", doc.run_id.as_str()),
    ]
    .into_iter()
    .find(|(_, text)| {
        let klein = text.to_lowercase();
        woerter.iter().any(|w| klein.contains(w.as_str()))
    })
    .unwrap_or(("task", doc.task.as_str()));
    let snippet = kalnor_security::filtern(&auftrag_vorschau(quelle));
    let task_preview = kalnor_security::filtern(&auftrag_vorschau(&doc.task));
    let state = zustaende
        .get(&doc.run_id)
        .cloned()
        .unwrap_or_else(|| "unknown".to_owned());
    Some(SuchTreffer {
        run_id: doc.run_id,
        backend: if doc.backend.is_empty() {
            "unknown".to_owned()
        } else {
            doc.backend
        },
        model: if doc.model.is_empty() {
            "unknown".to_owned()
        } else {
            doc.model
        },
        cwd: doc.cwd,
        state,
        started_ts: doc.started_ts,
        updated_ts: doc.updated_ts,
        task_preview,
        snippet,
        matched_field: feld.to_owned(),
        rank_score: 1000,
    })
}

/// Schreibfreier Fallback fuer nur-lesend geoeffnete v1-Datenbanken ohne `run_search_fts`.
pub(super) fn suche_ohne_fts(
    verbindung: &Connection,
    query: &str,
    limit: usize,
    backend_filter: Option<&str>,
    projekt_filter: Option<&str>,
) -> Result<Vec<SuchTreffer>, EventStoreFehler> {
    let woerter: Vec<String> = such_woerter(query)
        .into_iter()
        .map(|w| w.to_lowercase())
        .collect();
    if woerter.is_empty() {
        return Ok(Vec::new());
    }
    let mut zustaende = std::collections::HashMap::new();
    {
        let mut stmt = verbindung.prepare("SELECT run_id, zustand FROM lauf")?;
        let zeilen =
            stmt.query_map([], |z| Ok((z.get::<_, String>(0)?, z.get::<_, String>(1)?)))?;
        for eintrag in zeilen {
            let (id, zustand) = eintrag?;
            zustaende.insert(id, zustand);
        }
    }

    let docs = lade_suchdokumente(verbindung)?;
    let projekt_klein = projekt_filter.map(str::to_lowercase);
    let mut treffer: Vec<SuchTreffer> = docs
        .into_iter()
        .filter(|doc| {
            backend_filter.is_none_or(|b| doc.backend.eq_ignore_ascii_case(b))
                && projekt_klein
                    .as_deref()
                    .is_none_or(|p| doc.cwd.to_lowercase().contains(p))
        })
        .filter_map(|doc| dokument_zu_treffer(doc, &woerter, &zustaende))
        .collect();
    treffer.sort_by(|a, b| {
        b.updated_ts
            .cmp(&a.updated_ts)
            .then_with(|| b.run_id.cmp(&a.run_id))
    });
    treffer.truncate(limit);
    Ok(treffer)
}
