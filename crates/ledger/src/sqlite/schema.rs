//! SQLite-Schema, WAL-Aktivierung und atomare Migrationen.

use std::time::Duration;

use rusqlite::{Connection, TransactionBehavior};

use crate::fehler::LedgerFehler;

use super::suche::backfill_suche;

/// Unterstuetzte Schema-Version.
pub(super) const SCHEMA_VERSION: i64 = 2;

pub(super) const SCHEMA: &str = r#"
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
pub(super) const SCHEMA_SUCHE: &str = r#"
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

/// Frist fuer gesperrte Datenbanken, auch beim Wechsel in WAL.
pub(super) const BUSY_FRIST: Duration = Duration::from_secs(10);

/// Schaltet WAL ein. Der Wechsel des Journalmodus beachtet busy_timeout
/// nicht zuverlaessig, wenn mehrere Prozesse eine frische Datei oeffnen;
/// deshalb wird bei SQLITE_BUSY bis zur Frist wiederholt.
pub(super) fn wal_einschalten(verbindung: &Connection) -> Result<(), LedgerFehler> {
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

pub(super) fn ist_busy(fehler: &rusqlite::Error) -> bool {
    matches!(
        fehler.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

/// Legt das Schema an und migriert aeltere Datenbanken atomar. Die Version wird
/// innerhalb der Schreibtransaktion gelesen, damit zwei gleichzeitig oeffnende
/// Prozesse sie nicht doppelt ausfuehren.
pub(super) fn einrichten(verbindung: &mut Connection) -> Result<(), LedgerFehler> {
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
