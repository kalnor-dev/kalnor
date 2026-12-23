//! SQLite-Umsetzung der Speicher-Traits. Einziges Modul, das rusqlite kennt.

mod ereignisse;
mod helfer;
mod schema;
mod suche;
#[cfg(test)]
mod tests;
mod zustand;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{Connection, OpenFlags, params};

use kalnor_protocol::{Ereignis, RunId};

use crate::fehler::{EventStoreFehler, LedgerFehler, ZustandsFehler};
use crate::suche::{
    MAX_SUCH_LIMIT, SuchAnfrage, SuchTreffer, auftrag_vorschau, bm25_zu_rank_score, einzeilig,
    normalisiere_backend, sanitisiere_fts5_query,
};
use crate::typen::LaufZustand;

use self::helfer::{
    event_u64_zu_i64, lese_rohe_ereignisse, sperre_event, sperre_zustand, zeile_zu_laufzustand,
};
use self::schema::{BUSY_FRIST, einrichten, wal_einschalten};
use self::suche::{hat_suchindex_auf_verbindung, suche_ohne_fts, waehle_snippet};

/// SQLite-Speicher, der beide Traits umsetzt.
///
/// Entwurf: eine einzige `Connection` hinter einem `Mutex`. Unter dem Lock
/// wird nur gelesen und kopiert; Parsen und Hashen laufen nach dem Freigeben
/// des Locks, damit lange Pruefungen keine Schreiber blockieren.
pub struct SqliteLedger {
    verbindung: Mutex<Connection>,
    /// Ordner der Roh-Kopien geschwaerzter Ereignisse (`<ledger-ordner>/roh-text`).
    roh_verzeichnis: Option<PathBuf>,
}

/// Ordner der Roh-Kopien neben der Ledger-Datei.
pub(super) fn roh_ordner_zu(pfad: &Path) -> PathBuf {
    pfad.parent()
        .map_or_else(|| PathBuf::from("roh-text"), |p| p.join("roh-text"))
}

/// Ein Lauf in der Tabelle `lauf`.
pub(super) struct LaufZeile {
    zustand: String,
    revision: i64,
    epoche: i64,
    lease_owner: Option<String>,
    lease_bis_ms: i64,
}

fn dateispeicher_pruefen() -> Result<(), LedgerFehler> {
    if cfg!(windows) {
        return Err(LedgerFehler::Oeffnen(
            "Dateibasierte Ledger sind unter Windows ohne geprueften NTFS-Dateischutz nicht verfuegbar"
                .to_owned(),
        ));
    }
    Ok(())
}

impl SqliteLedger {
    /// Expliziter, fluechtiger Speicher fuer synthetische Windows-Tests.
    /// Keine Dateioeffnung, keine Rohablage und kein Produktiv-Fallback.
    #[cfg(all(windows, any(test, feature = "test-fixture")))]
    #[doc(hidden)]
    pub fn synthetischer_testspeicher() -> Result<Self, LedgerFehler> {
        let mut verbindung = Connection::open_in_memory()
            .map_err(|fehler| LedgerFehler::Oeffnen(fehler.to_string()))?;
        verbindung.execute_batch("PRAGMA temp_store = MEMORY;")?;
        einrichten(&mut verbindung)?;
        Ok(Self {
            verbindung: Mutex::new(verbindung),
            roh_verzeichnis: None,
        })
    }

    /// Oeffnet (oder erzeugt) die Datenbank unter `pfad`.
    ///
    /// # Errors
    ///
    /// Liefert `LedgerFehler::Oeffnen`, wenn die Datei nicht geoeffnet werden
    /// kann oder Windows ohne NTFS-Dateischutz abgelehnt wird,
    /// `LedgerFehler::ZuNeueDatenbank` bei hoeherer Schema-Version oder
    /// `LedgerFehler::Einrichten` bei WAL-/Schema-Fehlern.
    pub fn oeffnen(pfad: impl AsRef<Path>) -> Result<Self, LedgerFehler> {
        dateispeicher_pruefen()?;
        let mut verbindung = Connection::open(pfad.as_ref())
            .map_err(|fehler| LedgerFehler::Oeffnen(fehler.to_string()))?;
        verbindung.busy_timeout(BUSY_FRIST)?;
        wal_einschalten(&verbindung)?;
        verbindung.execute_batch("PRAGMA synchronous = FULL;")?;
        einrichten(&mut verbindung)?;
        Ok(Self {
            verbindung: Mutex::new(verbindung),
            roh_verzeichnis: Some(roh_ordner_zu(pfad.as_ref())),
        })
    }

    /// Oeffnet eine bestehende Datenbank ausschliesslich lesend.
    ///
    /// Es werden weder Datei noch Schema angelegt; WAL und Schema-Einrichtung
    /// bleiben aus, damit kein Schreibzugriff entsteht.
    ///
    /// # Errors
    ///
    /// Liefert `LedgerFehler::Fehlt`, wenn `pfad` keine Datei ist,
    /// `LedgerFehler::Oeffnen` unter Windows oder bei SQLite-Oeffnungsfehlern
    /// sowie `LedgerFehler::Einrichten`, wenn das Timeout nicht gesetzt werden kann.
    pub fn oeffnen_nur_lesen(pfad: impl AsRef<Path>) -> Result<Self, LedgerFehler> {
        dateispeicher_pruefen()?;
        let pfad = pfad.as_ref();
        if !pfad.is_file() {
            return Err(LedgerFehler::Fehlt {
                pfad: pfad.display().to_string(),
            });
        }
        let verbindung = Connection::open_with_flags(
            pfad,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|fehler| LedgerFehler::Oeffnen(fehler.to_string()))?;
        verbindung.busy_timeout(BUSY_FRIST)?;
        Ok(Self {
            verbindung: Mutex::new(verbindung),
            roh_verzeichnis: Some(roh_ordner_zu(pfad)),
        })
    }

    /// Ereignisse so, wie sie in der Datenbank stehen: Freitext geschwaerzt.
    /// Fuer Anzeige und Ausgabe; funktionale Leser nutzen `ereignisse`
    /// (Rohtext).
    ///
    /// # Errors
    ///
    /// Liefert `EventStoreFehler::Sqlite` bei Datenbankfehlern,
    /// `EventStoreFehler::Serialisierung` bei ungueltigem JSON oder
    /// `EventStoreFehler::Intern` bei vergiftetem Verbindungs-Mutex.
    pub fn ereignisse_gefiltert(&self, run_id: &RunId) -> Result<Vec<Ereignis>, EventStoreFehler> {
        let rohe = {
            let verbindung = sperre_event(&self.verbindung)?;
            lese_rohe_ereignisse(&verbindung, run_id)?
        };
        // Beim Lesen erneut filtern: auch Altbestand (vor dem Filter geschrieben).
        rohe.iter()
            .map(|text| {
                let mut wert: serde_json::Value = serde_json::from_str(text)?;
                if let Some(payload) = wert.get("payload") {
                    wert["payload"] = kalnor_security::filtern_wert(payload);
                }
                serde_json::from_value(wert).map_err(EventStoreFehler::from)
            })
            .collect()
    }

    /// Haengt die Roh-Payload (vor der Schwaerzung) an die Roh-Kopie des
    /// Laufs an, gebunden an den Hash des gespeicherten (geschwaerzten)
    /// Ereignisses. Nur Ereignisse, in denen die Schwaerzung etwas geaendert
    /// hat. Rechte 0600, Ordner 0700. Schreibfehler werden gewarnt (Rueckfall
    /// auf den geschwaerzten Text); ein fehlendes Zeilenende am Dateiende wird
    /// vorangestellt, damit eine abgebrochene Zeile die neue nicht ansteckt.
    #[cfg(not(windows))]
    fn roh_ablegen(&self, run_id: &RunId, seq: u64, hash: &str, roh: &serde_json::Value) {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
        let Some(ordner) = &self.roh_verzeichnis else {
            return;
        };
        let pfad = ordner.join(format!("{}.jsonl", run_id.as_str()));
        let ergebnis = (|| -> std::io::Result<()> {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(ordner)?;
            let mut datei = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .append(true)
                .mode(0o600)
                .open(&pfad)?;
            let laenge = datei.metadata()?.len();
            let mut zeile = String::new();
            if laenge > 0 {
                let mut letztes = [0_u8; 1];
                datei.read_exact_at(&mut letztes, laenge - 1)?;
                if letztes[0] != b'\n' {
                    zeile.push('\n');
                }
            }
            zeile.push_str(
                &serde_json::json!({"seq": seq, "hash": hash, "payload": roh}).to_string(),
            );
            zeile.push('\n');
            datei.write_all(zeile.as_bytes())
        })();
        if let Err(fehler) = ergebnis {
            eprintln!(
                "Warnung: Roh-Kopie {} nicht schreibbar ({fehler}); es gilt der geschwärzte Text",
                pfad.display()
            );
        }
    }

    /// Liest die Roh-Zeilen eines Laufs (`seq` -> (Hash, Payload)); kaputte
    /// Zeilen werden uebergangen.
    fn roh_lesen(
        &self,
        run_id: &RunId,
    ) -> std::collections::HashMap<u64, Vec<(String, serde_json::Value)>> {
        let mut aus: std::collections::HashMap<u64, Vec<(String, serde_json::Value)>> =
            std::collections::HashMap::new();
        let Some(ordner) = &self.roh_verzeichnis else {
            return aus;
        };
        let Ok(text) = std::fs::read_to_string(ordner.join(format!("{}.jsonl", run_id.as_str())))
        else {
            return aus;
        };
        for zeile in text.lines() {
            if let Ok(serde_json::Value::Object(mut o)) = serde_json::from_str(zeile)
                && let (Some(seq), Some(hash), Some(payload)) = (
                    o.get("seq").and_then(serde_json::Value::as_u64),
                    o.get("hash")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned),
                    o.remove("payload"),
                )
            {
                aus.entry(seq).or_default().push((hash, payload));
            }
        }
        aus
    }

    /// `run_started`-Ereignisse aller Ketten (Backend `chain`) ueber eine
    /// Abfrage, ohne die Ereignisse aller Laeufe zu laden. Ein Treffer des
    /// Textfilters wird nach dem Parsen noch auf Typ und Backend geprueft.
    ///
    /// # Errors
    ///
    /// Liefert `EventStoreFehler::Sqlite`, `EventStoreFehler::Serialisierung`
    /// oder `EventStoreFehler::Intern` bei vergiftetem Verbindungs-Mutex.
    pub fn ketten_starts(&self) -> Result<Vec<Ereignis>, EventStoreFehler> {
        let rohe = {
            let verbindung = sperre_event(&self.verbindung)?;
            let mut anfrage = verbindung.prepare(
                "SELECT kanonisch FROM ereignis WHERE kanonisch LIKE '%\"type\":\"run_started\"%' \
                 AND kanonisch LIKE '%\"backend\":\"chain\"%'",
            )?;
            let zeilen = anfrage.query_map([], |zeile| zeile.get::<_, String>(0))?;
            zeilen.collect::<Result<Vec<_>, _>>()?
        };
        let mut aus = Vec::new();
        for text in &rohe {
            let e: Ereignis = serde_json::from_str(text).map_err(EventStoreFehler::from)?;
            if matches!(&e.payload, kalnor_protocol::Payload::RunStarted(g) if g.backend == "chain")
            {
                aus.push(e);
            }
        }
        Ok(aus)
    }

    /// `quota_observed`-Ereignisse aller Laeufe ueber eine Abfrage, ohne die Ereignisse
    /// aller Laeufe zu laden (rein lesend; Router-Vorschau, O9). Ein Treffer des
    /// Textfilters wird nach dem Parsen noch auf den Typ geprueft. Die Reihenfolge ist
    /// nicht zugesagt: Aufrufer ordnen nach `observed_at`.
    ///
    /// # Errors
    ///
    /// Liefert `EventStoreFehler::Sqlite`, `EventStoreFehler::Serialisierung`
    /// oder `EventStoreFehler::Intern` bei vergiftetem Verbindungs-Mutex.
    pub fn quota_beobachtungen(&self) -> Result<Vec<Ereignis>, EventStoreFehler> {
        let rohe = {
            let verbindung = sperre_event(&self.verbindung)?;
            let mut anfrage = verbindung.prepare(
                "SELECT kanonisch FROM ereignis WHERE kanonisch LIKE '%\"type\":\"quota_observed\"%'",
            )?;
            let zeilen = anfrage.query_map([], |zeile| zeile.get::<_, String>(0))?;
            zeilen.collect::<Result<Vec<_>, _>>()?
        };
        let mut aus = Vec::new();
        for text in &rohe {
            let e: Ereignis = serde_json::from_str(text).map_err(EventStoreFehler::from)?;
            if matches!(&e.payload, kalnor_protocol::Payload::QuotaObserved(_)) {
                aus.push(e);
            }
        }
        Ok(aus)
    }

    /// Alle `task_submitted`- und `run_started`-Ereignisse (kanonisch/geschwaerzt)
    /// ueber eine Abfrage, ohne restliche Ereignisse aller Laeufe zu laden.
    ///
    /// # Errors
    ///
    /// Liefert `EventStoreFehler::Sqlite`, `EventStoreFehler::Serialisierung`
    /// oder `EventStoreFehler::Intern` bei vergiftetem Verbindungs-Mutex.
    pub fn beziehungs_ereignisse(&self) -> Result<Vec<Ereignis>, EventStoreFehler> {
        let rohe = {
            let verbindung = sperre_event(&self.verbindung)?;
            let mut anfrage = verbindung.prepare(
                "SELECT kanonisch FROM ereignis \
                 WHERE kanonisch LIKE '%\"type\":\"task_submitted\"%' \
                    OR kanonisch LIKE '%\"type\":\"run_started\"%' \
                 ORDER BY run_id, seq",
            )?;
            let zeilen = anfrage.query_map([], |zeile| zeile.get::<_, String>(0))?;
            zeilen.collect::<Result<Vec<_>, _>>()?
        };
        let mut aus = Vec::new();
        for text in &rohe {
            let e: Ereignis = serde_json::from_str(text).map_err(EventStoreFehler::from)?;
            if matches!(
                &e.payload,
                kalnor_protocol::Payload::TaskSubmitted(_)
                    | kalnor_protocol::Payload::RunStarted(_)
            ) {
                aus.push(e);
            }
        }
        Ok(aus)
    }

    /// Hoechste vorhandene Ereignis-Sequenz je `run_id` ueber eine einzelne Index-Abfrage.
    ///
    /// # Errors
    ///
    /// Liefert `EventStoreFehler::Sqlite` bei Datenbankfehlern oder
    /// `EventStoreFehler::Intern` bei vergiftetem Mutex oder negativer Sequenznummer.
    pub fn lauf_max_seqs(
        &self,
    ) -> Result<std::collections::HashMap<String, u64>, EventStoreFehler> {
        let verbindung = sperre_event(&self.verbindung)?;
        let mut anfrage =
            verbindung.prepare("SELECT run_id, MAX(seq) FROM ereignis GROUP BY run_id")?;
        let zeilen = anfrage.query_map([], |zeile| {
            Ok((zeile.get::<_, String>(0)?, zeile.get::<_, i64>(1)?))
        })?;
        let mut aus = std::collections::HashMap::new();
        for zeile in zeilen {
            let (run_id, max_seq) = zeile?;
            let seq = u64::try_from(max_seq).map_err(|_| {
                EventStoreFehler::Intern(format!(
                    "ungueltige Sequenznummer {max_seq} fuer Lauf {run_id}"
                ))
            })?;
            aus.insert(run_id, seq);
        }
        Ok(aus)
    }

    /// Liefert alle Lauf-Zustaende, nach Run-ID sortiert.
    ///
    /// # Errors
    ///
    /// Liefert `ZustandsFehler::Sqlite` bei Datenbankfehlern oder
    /// `ZustandsFehler::Intern` bei vergiftetem Mutex, ungueltiger Lauf-ID
    /// oder negativen Zaehlern.
    pub fn alle_zustaende(&self) -> Result<Vec<LaufZustand>, ZustandsFehler> {
        let verbindung = sperre_zustand(&self.verbindung)?;
        let mut anfrage = verbindung.prepare(
            "SELECT run_id, zustand, revision, epoche, lease_owner, lease_bis_ms \
             FROM lauf ORDER BY run_id",
        )?;
        let zeilen = anfrage.query_map([], |zeile| {
            Ok((
                zeile.get::<_, String>(0)?,
                zeile.get::<_, String>(1)?,
                zeile.get::<_, i64>(2)?,
                zeile.get::<_, i64>(3)?,
                zeile.get::<_, Option<String>>(4)?,
                zeile.get::<_, i64>(5)?,
            ))
        })?;
        let mut ergebnis = Vec::new();
        for zeile in zeilen {
            let (run_id, zustand, revision, epoche, lease_owner, lease_bis_ms) = zeile?;
            let run_id = RunId::parse(&run_id).map_err(|_| {
                ZustandsFehler::Intern(format!("ungueltige Lauf-ID in der Datenbank: {run_id}"))
            })?;
            ergebnis.push(zeile_zu_laufzustand(
                &run_id,
                &LaufZeile {
                    zustand,
                    revision,
                    epoche,
                    lease_owner,
                    lease_bis_ms,
                },
            )?);
        }
        Ok(ergebnis)
    }

    /// Prueft, ob der SQLite-FTS5-Suchindex (`run_search_fts`) im Schema vorhanden ist.
    ///
    /// # Errors
    ///
    /// Liefert `EventStoreFehler::Sqlite` bei Datenbankfehlern oder
    /// `EventStoreFehler::Intern` bei vergiftetem Verbindungs-Mutex.
    pub fn hat_suchindex(&self) -> Result<bool, EventStoreFehler> {
        let verbindung = sperre_event(&self.verbindung)?;
        hat_suchindex_auf_verbindung(&verbindung).map_err(EventStoreFehler::from)
    }

    /// Volltextsuche ueber alle Laeufe (Auftraege, Antworten, Tool-Ziele und Fehler)
    /// mit sicherer FTS5-Query-Bereinigung, optionalem Backend-/Projektfilter,
    /// BM25-Ranking und kompakten Snippets.
    ///
    /// Auf einer nur-lesend geoeffneten v1-Datenbank ohne `run_search_fts` faellt
    /// die Suche schreibfrei auf einen geheimnisgefilterten Scan zurueck.
    ///
    /// # Errors
    ///
    /// Liefert `EventStoreFehler::Sqlite` bei Abfragefehlern oder
    /// `EventStoreFehler::Intern` bei vergiftetem Mutex oder Limit-Konvertierung.
    pub fn suche(&self, anfrage: &SuchAnfrage) -> Result<Vec<SuchTreffer>, EventStoreFehler> {
        let Some(fts_query) = sanitisiere_fts5_query(&anfrage.query) else {
            return Ok(Vec::new());
        };
        let limit = anfrage.limit.clamp(1, MAX_SUCH_LIMIT);
        let backend_filter = anfrage
            .backend
            .as_deref()
            .map(normalisiere_backend)
            .filter(|b| !b.is_empty());
        let projekt_filter = anfrage
            .projekt
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned);

        let verbindung = sperre_event(&self.verbindung)?;
        if !hat_suchindex_auf_verbindung(&verbindung)? {
            return suche_ohne_fts(
                &verbindung,
                &anfrage.query,
                limit,
                backend_filter.as_deref(),
                projekt_filter.as_deref(),
            );
        }
        suche_mit_fts(
            &verbindung,
            &fts_query,
            backend_filter.as_deref(),
            projekt_filter.as_deref(),
            limit,
        )
    }
}

fn suche_mit_fts(
    verbindung: &Connection,
    fts_query: &str,
    backend_filter: Option<&str>,
    projekt_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<SuchTreffer>, EventStoreFehler> {
    let mut stmt = verbindung.prepare(
        "SELECT
             d.run_id,
             d.backend,
             d.model,
             d.cwd,
             COALESCE(l.zustand, 'unknown') AS zustand,
             d.started_ts,
             d.updated_ts,
             d.task,
             snippet(run_search_fts, 1, '«', '»', '…', 20) AS snip_task,
             snippet(run_search_fts, 2, '«', '»', '…', 24) AS snip_assistant,
             snippet(run_search_fts, 3, '«', '»', '…', 20) AS snip_tool,
             snippet(run_search_fts, 4, '«', '»', '…', 20) AS snip_error,
             snippet(run_search_fts, 0, '«', '»', '…', 12) AS snip_run_id,
             bm25(run_search_fts, 3.0, 4.0, 2.0, 1.5, 1.0) AS score
         FROM run_search_fts
         JOIN run_search_doc d ON d.doc_id = run_search_fts.rowid
         LEFT JOIN lauf l ON l.run_id = d.run_id
         WHERE run_search_fts MATCH ?1
           AND (?2 IS NULL OR lower(d.backend) = lower(?2))
           AND (?3 IS NULL OR instr(lower(d.cwd), lower(?3)) > 0 OR instr(d.cwd, ?3) > 0)
         ORDER BY score ASC, d.updated_ts DESC, d.run_id DESC
         LIMIT ?4",
    )?;
    let limit_i64 = event_u64_zu_i64(limit as u64)?;
    let zeilen = stmt.query_map(
        params![fts_query, backend_filter, projekt_filter, limit_i64],
        |zeile| {
            Ok((
                zeile.get::<_, String>(0)?,
                zeile.get::<_, String>(1)?,
                zeile.get::<_, String>(2)?,
                zeile.get::<_, String>(3)?,
                zeile.get::<_, String>(4)?,
                zeile.get::<_, String>(5)?,
                zeile.get::<_, String>(6)?,
                zeile.get::<_, String>(7)?,
                zeile.get::<_, String>(8)?,
                zeile.get::<_, String>(9)?,
                zeile.get::<_, String>(10)?,
                zeile.get::<_, String>(11)?,
                zeile.get::<_, String>(12)?,
                zeile.get::<_, f64>(13)?,
            ))
        },
    )?;
    let mut treffer = Vec::new();
    for zeile in zeilen {
        let (
            run_id,
            backend,
            model,
            cwd,
            state,
            started_ts,
            updated_ts,
            task,
            snip_task,
            snip_assistant,
            snip_tool,
            snip_error,
            snip_run_id,
            score,
        ) = zeile?;
        let (matched_field, roh_snippet) = waehle_snippet(
            &snip_task,
            &snip_assistant,
            &snip_tool,
            &snip_error,
            &snip_run_id,
        );
        let snippet = kalnor_security::filtern(&einzeilig(roh_snippet));
        let task_preview = kalnor_security::filtern(&auftrag_vorschau(&task));
        treffer.push(SuchTreffer {
            run_id,
            backend: if backend.is_empty() {
                "unknown".to_owned()
            } else {
                backend
            },
            model: if model.is_empty() {
                "unknown".to_owned()
            } else {
                model
            },
            cwd,
            state,
            started_ts,
            updated_ts,
            task_preview,
            snippet,
            matched_field: matched_field.to_owned(),
            rank_score: bm25_zu_rank_score(score),
        });
    }
    Ok(treffer)
}

impl From<rusqlite::Error> for LedgerFehler {
    fn from(fehler: rusqlite::Error) -> Self {
        LedgerFehler::Einrichten(fehler.to_string())
    }
}

impl From<rusqlite::Error> for EventStoreFehler {
    fn from(fehler: rusqlite::Error) -> Self {
        EventStoreFehler::Sqlite(fehler.to_string())
    }
}

impl From<rusqlite::Error> for ZustandsFehler {
    fn from(fehler: rusqlite::Error) -> Self {
        ZustandsFehler::Sqlite(fehler.to_string())
    }
}
