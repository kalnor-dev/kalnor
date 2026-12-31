//! Local SQLite FTS5 hybrid search cache for `kalnor knowledge search` and `index`.
//!
//! Stores a purely derived, rebuildable database at `<KALNOR_DATA>/knowledge.sqlite`
//! (mode `0600` on Unix) outside every knowledge repository. Never writes to any
//! vault. Optional `note_chunks_vec` embeddings are strictly opt-in and restricted
//! to loopback endpoints (`127.0.0.1`, `localhost`, `[::1]`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::{Connection, OptionalExtension, params};

#[cfg(not(windows))]
use super::sammle_aus_quellen;
use super::suche::{SuchOptionen, SuchTreffer};
use super::{
    ERLAUBTE_STATUS, MAX_DATEI_BYTES, MAX_FUNDSATZ, MAX_WOERTER, Quellen, SCOPES, ist_archiv_pfad,
    lese_regulaer_begrenzt, ohne_frontmatter, parse_frontmatter, parse_tags,
};

const SCHEMA_VERSION: &str = "1";
const DB_FILENAME: &str = "knowledge.sqlite";

/// Resolved cache location for the knowledge FTS5 database.
enum DbTarget {
    File(PathBuf),
    Memory,
}

fn resolve_db_target(override_path: Option<&Path>) -> DbTarget {
    if let Some(p) = override_path {
        return DbTarget::File(p.to_path_buf());
    }
    if cfg!(test) && std::env::var_os("KALNOR_DATA").is_none_or(|v| v.is_empty()) {
        return DbTarget::Memory;
    }
    match crate::konfig::daten_verzeichnis_lesend() {
        Ok(dir) => DbTarget::File(dir.join(DB_FILENAME)),
        Err(_) => DbTarget::Memory,
    }
}

/// Set restrictive Unix permissions (`0700` on parent dir, `0600` on DB file).
fn harden_db_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Some(parent) = path.parent() {
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
        if path.is_file() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn open_connection(target: &DbTarget) -> Result<Connection, String> {
    let conn = match target {
        DbTarget::Memory => Connection::open_in_memory()
            .map_err(|e| format!("Failed to open in-memory knowledge index: {e}"))?,
        DbTarget::File(path) => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create cache dir {}: {e}", parent.display()))?;
            }
            if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(format!(
                    "Refusing symlinked knowledge cache database: {}",
                    path.display()
                ));
            }
            let conn = Connection::open(path)
                .map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
            harden_db_permissions(path);
            conn
        }
    };
    let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
    ensure_schema(&conn)?;
    Ok(conn)
}

fn create_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS notes (
             id TEXT PRIMARY KEY,
             scope TEXT NOT NULL,
             path TEXT NOT NULL,
             title TEXT NOT NULL,
             type TEXT NOT NULL,
             status TEXT NOT NULL,
             verified TEXT NOT NULL,
             updated TEXT NOT NULL,
             stale_after TEXT NOT NULL,
             tags TEXT NOT NULL,
             headings TEXT NOT NULL,
             mtime_ns INTEGER NOT NULL,
             sha256 TEXT NOT NULL,
             is_archive INTEGER NOT NULL
         );
         CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(
             title,
             tags,
             headings,
             body,
             tokenize='unicode61 remove_diacritics 2'
         );
         CREATE TABLE IF NOT EXISTS note_chunks_vec (
             note_id TEXT NOT NULL,
             chunk_index INTEGER NOT NULL,
             heading TEXT NOT NULL,
             line_start INTEGER NOT NULL,
             line_end INTEGER NOT NULL,
             embedding_json TEXT NOT NULL,
             model TEXT NOT NULL,
             PRIMARY KEY(note_id, chunk_index)
         );",
    )
    .map_err(|e| format!("Failed to initialize knowledge FTS5 schema: {e}"))?;
    conn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('schema_version', ?1)",
        params![SCHEMA_VERSION],
    )
    .map_err(|e| format!("Failed to write knowledge schema version: {e}"))?;
    Ok(())
}

fn reset_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "DROP TABLE IF EXISTS note_chunks_vec;
         DROP TABLE IF EXISTS notes_fts;
         DROP TABLE IF EXISTS notes;
         DROP TABLE IF EXISTS meta;",
    )
    .map_err(|e| format!("Failed to reset knowledge FTS5 schema: {e}"))?;
    create_schema(conn)
}

fn ensure_schema(conn: &Connection) -> Result<(), String> {
    let existing: Result<Option<String>, _> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .optional();
    match existing {
        Ok(Some(v)) if v == SCHEMA_VERSION => Ok(()),
        Ok(None) => create_schema(conn),
        Ok(Some(_)) | Err(_) => reset_schema(conn),
    }
}

fn file_mtime_ns(path: &Path) -> i64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
}

fn extract_headings(body: &str) -> String {
    let mut out = Vec::new();
    let mut in_fence = false;
    for line in body.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || !trimmed.starts_with('#') {
            continue;
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) {
            let rest = trimmed[hashes..].trim();
            if !rest.is_empty() {
                out.push(rest);
            }
        }
    }
    out.join("\n")
}

fn upsert_note_row(
    conn: &Connection,
    rel: &str,
    abs_path: &Path,
    mtime_ns: i64,
    existing: Option<(i64, String, i64)>,
) -> Result<(), String> {
    let Some(content) = lese_regulaer_begrenzt(abs_path, MAX_DATEI_BYTES)
        .ok()
        .flatten()
    else {
        return Ok(());
    };
    let sha256 = kalnor_protocol::kanonisch::sha256_hex(content.as_bytes());
    if let Some((old_rowid, old_sha, _)) = existing {
        if old_sha == sha256 {
            conn.execute(
                "UPDATE notes SET mtime_ns = ?1 WHERE rowid = ?2",
                params![mtime_ns, old_rowid],
            )
            .map_err(|e| format!("Failed to update mtime for {rel}: {e}"))?;
            return Ok(());
        }
        let _ = conn.execute("DELETE FROM notes_fts WHERE rowid = ?1", params![old_rowid]);
        let _ = conn.execute("DELETE FROM notes WHERE rowid = ?1", params![old_rowid]);
        let _ = conn.execute(
            "DELETE FROM note_chunks_vec WHERE note_id = ?1",
            params![rel],
        );
    }

    let fm = parse_frontmatter(&content);
    let tags = parse_tags(&content).join(" ");
    let scope = rel.split('/').next().unwrap_or("");
    let path_only = rel.split_once('/').map_or(rel, |(_, rest)| rest);
    let title = fm
        .get("title")
        .filter(|t| !t.is_empty())
        .cloned()
        .unwrap_or_else(|| rel.to_owned());
    let type_name = fm.get("type").cloned().unwrap_or_default();
    let status = fm.get("status").cloned().unwrap_or_default();
    let verified = fm.get("verified").cloned().unwrap_or_default();
    let updated = fm.get("updated").cloned().unwrap_or_default();
    let stale_after = fm.get("stale_after").cloned().unwrap_or_default();
    let is_archive = i64::from(ist_archiv_pfad(rel) || status == "deprecated");
    let body = ohne_frontmatter(&content);
    let headings = extract_headings(body);

    conn.execute(
        "INSERT INTO notes(
             id, scope, path, title, type, status, verified, updated, stale_after,
             tags, headings, mtime_ns, sha256, is_archive
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            rel,
            scope,
            path_only,
            title,
            type_name,
            status,
            verified,
            updated,
            stale_after,
            tags,
            headings,
            mtime_ns,
            sha256,
            is_archive,
        ],
    )
    .map_err(|e| format!("Failed to insert note metadata for {rel}: {e}"))?;
    let rowid = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO notes_fts(rowid, title, tags, headings, body) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![rowid, title, tags, headings, body],
    )
    .map_err(|e| format!("Failed to insert FTS5 entry for {rel}: {e}"))?;
    Ok(())
}

fn sync_connection(
    conn: &Connection,
    notes: &[(String, PathBuf)],
) -> Result<BTreeMap<String, PathBuf>, String> {
    let mut existing: BTreeMap<String, (i64, String, i64)> = BTreeMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT rowid, id, sha256, mtime_ns FROM notes")
            .map_err(|e| format!("Failed to query existing FTS5 notes: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(|e| format!("Failed to iterate FTS5 notes: {e}"))?;
        for row in rows.flatten() {
            existing.insert(row.1, (row.0, row.2, row.3));
        }
    }

    let mut path_map = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for (rel, abs_path) in notes {
        seen.insert(rel.clone());
        path_map.insert(rel.clone(), abs_path.clone());
        let mtime_ns = file_mtime_ns(abs_path);
        if let Some((_, _, old_mtime)) = existing.get(rel)
            && *old_mtime == mtime_ns
        {
            continue;
        }
        let prev = existing.remove(rel);
        upsert_note_row(conn, rel, abs_path, mtime_ns, prev)?;
    }

    for (stale_id, (rowid, _, _)) in existing {
        if !seen.contains(&stale_id) {
            let _ = conn.execute("DELETE FROM notes_fts WHERE rowid = ?1", params![rowid]);
            let _ = conn.execute("DELETE FROM notes WHERE rowid = ?1", params![rowid]);
            let _ = conn.execute(
                "DELETE FROM note_chunks_vec WHERE note_id = ?1",
                params![stale_id],
            );
        }
    }
    Ok(path_map)
}

/// Incrementally synchronize the derived SQLite FTS5 cache for all readable notes.
///
/// # Errors
///
/// Returns `Err` if reading the vault or updating `knowledge.sqlite` fails.
pub fn sync_knowledge_index(quellen: &Quellen) -> Result<usize, String> {
    sync_knowledge_index_at(quellen, None)
}

pub(super) fn sync_knowledge_index_at(
    quellen: &Quellen,
    override_path: Option<&Path>,
) -> Result<usize, String> {
    #[cfg(not(windows))]
    let notes = sammle_aus_quellen(quellen, false)?;
    #[cfg(windows)]
    let notes: Vec<(String, PathBuf)> = Vec::new();
    let target = resolve_db_target(override_path);
    let conn = open_connection(&target)?;
    let _ = sync_connection(&conn, &notes)?;
    if let DbTarget::File(ref p) = target {
        harden_db_permissions(p);
    }
    Ok(notes.len())
}

/// Escape user search terms into a safe FTS5 `MATCH` expression.
fn build_fts_query(query: &str) -> Result<String, String> {
    let mut parts = Vec::new();
    for raw in query.split_whitespace().take(MAX_WOERTER) {
        let cleaned: String = raw
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if !cleaned.is_empty() {
            parts.push(format!("\"{}\"", cleaned.replace('"', "\"\"")));
        }
    }
    if parts.is_empty() {
        return Err("Search query must not be empty".to_owned());
    }
    Ok(parts.join(" AND "))
}

fn fold_diacritics_lower(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        for lower in ch.to_lowercase() {
            match lower {
                '\u{00e0}'..='\u{00e5}' => out.push('a'),
                '\u{00e7}' => out.push('c'),
                '\u{00e8}'..='\u{00eb}' => out.push('e'),
                '\u{00ec}'..='\u{00ef}' => out.push('i'),
                '\u{00f1}' => out.push('n'),
                '\u{00f2}'..='\u{00f6}' | '\u{00f8}' => out.push('o'),
                '\u{00f9}'..='\u{00fc}' => out.push('u'),
                '\u{00fd}' | '\u{00ff}' => out.push('y'),
                '\u{00df}' => out.push_str("ss"),
                other => out.push(other),
            }
        }
    }
    out
}

struct SectionSnippet {
    heading: Option<String>,
    line_start: Option<usize>,
    line_end: Option<usize>,
    snippet: Option<String>,
}

fn extract_section_snippet(text: &str, folded_terms: &[String]) -> SectionSnippet {
    let body = ohne_frontmatter(text);
    let lines: Vec<&str> = body.lines().collect();
    let mut current_heading: Option<String> = None;
    let mut in_fence = false;
    let mut match_idx: Option<usize> = None;
    let mut match_heading: Option<String> = None;

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
        } else if !in_fence && trimmed.starts_with('#') {
            let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
            if (1..=6).contains(&hashes) {
                let title = trimmed[hashes..].trim();
                if !title.is_empty() {
                    current_heading = Some(title.to_owned());
                }
            }
        }
        let folded = fold_diacritics_lower(line);
        if folded_terms.iter().any(|t| folded.contains(t.as_str())) {
            match_idx = Some(idx);
            match_heading = current_heading.clone();
            break;
        }
    }

    let Some(idx) = match_idx else {
        return SectionSnippet {
            heading: None,
            line_start: None,
            line_end: None,
            snippet: None,
        };
    };

    let line = lines[idx].trim();
    let folded_line = fold_diacritics_lower(line);
    let start_char = folded_terms
        .iter()
        .filter_map(|t| folded_line.find(t.as_str()))
        .min()
        .map_or(0, |byte| folded_line[..byte].chars().count());
    let chars: Vec<char> = line.chars().collect();
    let from = start_char.saturating_sub(50).min(chars.len());
    let to = (from + MAX_FUNDSATZ).min(chars.len());
    let mut excerpt: String = chars[from..to].iter().collect();
    if from > 0 {
        excerpt.insert(0, '\u{2026}');
    }
    if to < chars.len() {
        excerpt.push('\u{2026}');
    }
    let excerpt = excerpt.replace("[[", "").replace("]]", "");
    let line_start = idx + 1;
    let line_end = (idx + 1).min(lines.len());
    SectionSnippet {
        heading: match_heading.map(|h| kalnor_security::filtern(&h)),
        line_start: Some(line_start),
        line_end: Some(line_end),
        snippet: Some(kalnor_security::filtern(&excerpt)),
    }
}

fn validate_embeddings_endpoint(endpoint: &str) -> Result<(), String> {
    let without_scheme = endpoint
        .strip_prefix("http://")
        .or_else(|| endpoint.strip_prefix("https://"))
        .ok_or_else(|| {
            format!("embeddings.endpoint must start with http:// or https://: {endpoint}")
        })?;
    let authority = without_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed
            .split(']')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
    } else {
        authority
            .split(':')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
    };
    if matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1") {
        Ok(())
    } else {
        Err(format!(
            "embeddings.endpoint must target a loopback host (127.0.0.1, localhost, [::1]), got '{host}'"
        ))
    }
}

/// Validate optional `embeddings` config from `sources.json`.
pub(super) fn parse_embeddings_config(
    val: Option<&serde_json::Value>,
) -> Result<Option<super::EmbeddingsConfig>, String> {
    let Some(obj) = val.and_then(serde_json::Value::as_object) else {
        return Ok(None);
    };
    let enabled = obj
        .get("enabled")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let endpoint = obj
        .get("endpoint")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let model = obj
        .get("model")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if enabled {
        if endpoint.is_empty() {
            return Err("sources.json: embeddings.endpoint is required when enabled".to_owned());
        }
        validate_embeddings_endpoint(&endpoint)?;
    }
    Ok(Some(super::EmbeddingsConfig {
        enabled,
        endpoint,
        model,
    }))
}

/// Search notes through the incremental SQLite FTS5 index.
///
/// # Errors
///
/// Returns `Err` if the scope/status filter is invalid, the query is empty, or
/// the cache database cannot be synced or queried.
pub(super) fn search_with_db(
    quellen: &Quellen,
    query: &str,
    opts: &SuchOptionen,
    override_path: Option<&Path>,
) -> Result<Vec<SuchTreffer>, String> {
    if let Some(s) = opts.scope.as_deref()
        && !SCOPES.contains(&s)
    {
        return Err(format!("Unknown scope: {s}"));
    }
    if let Some(st) = opts.status.as_deref()
        && !ERLAUBTE_STATUS.contains(&st)
    {
        return Err(format!(
            "Unknown status '{st}' (allowed: draft, active, deprecated)"
        ));
    }
    let fts_query = build_fts_query(query)?;
    let max_hits = opts.limit.clamp(1, 100);
    let folded_terms: Vec<String> = query
        .split_whitespace()
        .take(MAX_WOERTER)
        .map(fold_diacritics_lower)
        .filter(|t| !t.is_empty())
        .collect();

    #[cfg(not(windows))]
    let notes = sammle_aus_quellen(quellen, false)?;
    #[cfg(windows)]
    let notes: Vec<(String, PathBuf)> = Vec::new();
    let target = resolve_db_target(override_path);
    let conn = open_connection(&target)?;
    let path_map = sync_connection(&conn, &notes)?;
    if let DbTarget::File(ref p) = target {
        harden_db_permissions(p);
    }

    let sql = "SELECT n.id, n.title, n.status, n.updated, n.tags, n.headings,
                      bm25(notes_fts, 10.0, 5.0, 3.0, 1.0) AS score
               FROM notes_fts
               JOIN notes n ON n.rowid = notes_fts.rowid
               WHERE notes_fts MATCH ?1
                 AND (?2 IS NULL OR n.scope = ?2)
                 AND (?3 IS NULL OR n.status = ?3)
                 AND (?4 = 1 OR n.is_archive = 0)
               ORDER BY
                 (score - CASE n.status WHEN 'active' THEN 0.5 WHEN 'draft' THEN 0.1 ELSE 0.0 END) ASC,
                 n.id ASC
               LIMIT ?5";
    let include_archive = i64::from(opts.include_archive);
    let mut stmt = conn
        .prepare(sql)
        .map_err(|e| format!("Failed to prepare FTS5 query: {e}"))?;
    let rows = stmt
        .query_map(
            params![
                fts_query,
                opts.scope.as_deref(),
                opts.status.as_deref(),
                include_archive,
                i64::try_from(max_hits).unwrap_or(100),
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .map_err(|e| format!("Failed to execute FTS5 query: {e}"))?;

    let mut hits = Vec::new();
    for row in rows.flatten() {
        let (id, title, status, updated, tags) = row;
        let head_haystack = fold_diacritics_lower(&format!("{title} {tags} {id}"));
        let match_in = if folded_terms
            .iter()
            .all(|t| head_haystack.contains(t.as_str()))
        {
            "title"
        } else {
            "text"
        };
        let section = path_map
            .get(&id)
            .and_then(|p| lese_regulaer_begrenzt(p, MAX_DATEI_BYTES).ok().flatten())
            .map(|content| extract_section_snippet(&content, &folded_terms));
        hits.push(SuchTreffer {
            id,
            title,
            status,
            updated,
            match_in,
            snippet: section.as_ref().and_then(|s| s.snippet.clone()),
            heading: section.as_ref().and_then(|s| s.heading.clone()),
            line_start: section.as_ref().and_then(|s| s.line_start),
            line_end: section.as_ref().and_then(|s| s.line_end),
        });
    }
    Ok(hits)
}
