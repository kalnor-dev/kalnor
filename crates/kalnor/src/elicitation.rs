//! File-based MCP Elicitation bridge (`elicitation/create`) between a waiting
//! MCP tool call and interactive clients (Web UI or CLI).
//!
//! Each elicitation request is stored under `KALNOR_DATA/elicitations/<run_id>/<eid>.request`
//! (mode `0600` in a `0700` directory). The first respondent atomically publishes
//! `<eid>.response` via temp file + hardlink so partial reads or duplicate decisions
//! cannot occur.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use kalnor_mcp::{ElicitationHandler, ElicitationRequest, ElicitationResponse};
use kalnor_protocol::RunId;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Default timeout after which an unanswered elicitation is declined (5 minutes).
pub const FRIST_STANDARD: Duration = Duration::from_secs(300);

const PRAEFIX: &str = "elc_";
const HEX_LAENGE: usize = 16;
const MAX_MESSAGE_CHARS: usize = 2000;
const MAX_SCHEMA_BYTES: usize = 32 * 1024;
const MAX_CONTENT_BYTES: usize = 32 * 1024;
const MAX_FIELDS: usize = 32;

/// Stored MCP elicitation request shown in the UI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OffeneElicitation {
    /// Unique elicitation identifier (`elc_` + 16 lowercase hex chars).
    pub elicitation_id: String,
    /// Name of the MCP server requesting input.
    pub server: String,
    /// Human-readable prompt text.
    pub message: String,
    /// JSON Schema (`type: "object"`) describing requested fields.
    pub requested_schema: Value,
    /// Unix timestamp in milliseconds after which the request expires.
    pub expires_at_ms: u64,
}

/// Errors returned while creating, reading, validating, or deciding an elicitation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElicitationFehler {
    /// Elicitation ID does not match `elc_<16 hex>`.
    UngueltigeId,
    /// Action is not one of `accept`, `decline`, `cancel`.
    UngueltigeAktion,
    /// Submitted form content violates the requested schema.
    UngueltigeEingabe(String),
    /// No pending elicitation exists for the given run and ID.
    Unbekannt,
    /// Elicitation has already been decided.
    SchonEntschieden,
    /// Elicitation deadline has expired.
    Abgelaufen,
    /// Filesystem I/O failure.
    Io(String),
}

impl std::fmt::Display for ElicitationFehler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UngueltigeId => f.write_str("Invalid elicitation ID"),
            Self::UngueltigeAktion => {
                f.write_str("Invalid elicitation action (expected accept, decline, or cancel)")
            }
            Self::UngueltigeEingabe(msg) => write!(f, "Invalid elicitation input: {msg}"),
            Self::Unbekannt => f.write_str("No pending elicitation with this ID"),
            Self::SchonEntschieden => f.write_str("Elicitation has already been decided"),
            Self::Abgelaufen => f.write_str("Elicitation deadline has expired"),
            Self::Io(msg) => write!(f, "Elicitation file: {msg}"),
        }
    }
}

impl std::error::Error for ElicitationFehler {}

/// Validates an elicitation ID format (`elc_` + 16 lowercase hex chars).
#[must_use]
pub fn id_gueltig(wert: &str) -> bool {
    wert.strip_prefix(PRAEFIX).is_some_and(|hex| {
        hex.len() == HEX_LAENGE
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Generates a cryptographically random elicitation ID.
///
/// # Errors
/// Returns [`ElicitationFehler::Io`] if random bytes cannot be generated.
pub fn neue_id() -> Result<String, ElicitationFehler> {
    let mut bytes = [0_u8; HEX_LAENGE / 2];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| ElicitationFehler::Io(e.to_string()))?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{PRAEFIX}{hex}"))
}

/// Current Unix timestamp in milliseconds.
#[must_use]
pub fn jetzt_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Directory holding elicitation files for a run.
#[must_use]
pub fn verzeichnis(daten: &Path, run_id: &RunId) -> PathBuf {
    daten.join("elicitations").join(run_id.as_str())
}

/// Sanitizes an incoming MCP `requestedSchema` to a bounded flat primitive object schema.
#[must_use]
pub fn bereinige_schema(raw: &Value) -> Value {
    let mut props = Map::new();
    let mut required = Vec::new();
    if let Some(obj) = raw.as_object() {
        if let Some(raw_props) = obj.get("properties").and_then(Value::as_object) {
            for (k, v) in raw_props.iter().take(MAX_FIELDS) {
                if k.is_empty()
                    || k.len() > 64
                    || !k
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    continue;
                }
                let Some(field) = v.as_object() else {
                    continue;
                };
                let typ = field
                    .get("type")
                    .and_then(Value::as_str)
                    .filter(|t| matches!(*t, "string" | "number" | "integer" | "boolean"))
                    .unwrap_or("string");
                let mut clean = Map::new();
                clean.insert("type".to_owned(), json!(typ));
                if let Some(title) = field.get("title").and_then(Value::as_str) {
                    clean.insert(
                        "title".to_owned(),
                        json!(title.chars().take(120).collect::<String>()),
                    );
                }
                if let Some(desc) = field.get("description").and_then(Value::as_str) {
                    clean.insert(
                        "description".to_owned(),
                        json!(desc.chars().take(300).collect::<String>()),
                    );
                }
                if let Some(enum_vals) = field.get("enum").and_then(Value::as_array) {
                    let allowed: Vec<Value> = enum_vals
                        .iter()
                        .filter(|v| v.is_string())
                        .take(32)
                        .cloned()
                        .collect();
                    if !allowed.is_empty() {
                        clean.insert("enum".to_owned(), Value::Array(allowed));
                    }
                }
                if let Some(def) = field.get("default")
                    && (def.is_string() || def.is_boolean() || def.is_number())
                {
                    clean.insert("default".to_owned(), def.clone());
                }
                props.insert(k.clone(), Value::Object(clean));
            }
        }
        if let Some(req) = obj.get("required").and_then(Value::as_array) {
            for r in req {
                if let Some(name) = r.as_str()
                    && props.contains_key(name)
                {
                    required.push(json!(name));
                }
            }
        }
    }
    let out = json!({
        "type": "object",
        "properties": props,
        "required": required,
    });
    if out.to_string().len() > MAX_SCHEMA_BYTES {
        json!({"type": "object", "properties": {}, "required": []})
    } else {
        out
    }
}

/// Validates user-submitted elicitation content against the stored schema.
///
/// # Errors
/// Returns [`ElicitationFehler::UngueltigeEingabe`] if a required field is missing,
/// an unknown key is present, or a field value has an incompatible type.
pub fn validiere_inhalt(schema: &Value, content: &Value) -> Result<Value, ElicitationFehler> {
    let serialized = content.to_string();
    if serialized.len() > MAX_CONTENT_BYTES || serialized.contains('\0') {
        return Err(ElicitationFehler::UngueltigeEingabe(
            "Content exceeds size limit or contains NUL".to_owned(),
        ));
    }
    let Some(obj) = content.as_object() else {
        return Err(ElicitationFehler::UngueltigeEingabe(
            "Content must be a JSON object".to_owned(),
        ));
    };
    let props = schema
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut clean = Map::new();
    for (key, val) in obj {
        let Some(spec) = props.get(key) else {
            return Err(ElicitationFehler::UngueltigeEingabe(format!(
                "Unknown field `{key}`"
            )));
        };
        let expected = spec.get("type").and_then(Value::as_str).unwrap_or("string");
        match expected {
            "string" => {
                let Some(s) = val.as_str() else {
                    return Err(ElicitationFehler::UngueltigeEingabe(format!(
                        "Field `{key}` must be a string"
                    )));
                };
                if let Some(allowed) = spec.get("enum").and_then(Value::as_array)
                    && !allowed.iter().any(|v| v.as_str() == Some(s))
                {
                    return Err(ElicitationFehler::UngueltigeEingabe(format!(
                        "Field `{key}` must match one of the allowed options"
                    )));
                }
                clean.insert(key.clone(), json!(s));
            }
            "boolean" => {
                let Some(b) = val.as_bool() else {
                    return Err(ElicitationFehler::UngueltigeEingabe(format!(
                        "Field `{key}` must be a boolean"
                    )));
                };
                clean.insert(key.clone(), json!(b));
            }
            "integer" => {
                let Some(n) = val.as_i64() else {
                    return Err(ElicitationFehler::UngueltigeEingabe(format!(
                        "Field `{key}` must be an integer"
                    )));
                };
                clean.insert(key.clone(), json!(n));
            }
            "number" => {
                if !val.is_number() {
                    return Err(ElicitationFehler::UngueltigeEingabe(format!(
                        "Field `{key}` must be a number"
                    )));
                }
                clean.insert(key.clone(), val.clone());
            }
            _ => {
                clean.insert(key.clone(), val.clone());
            }
        }
    }
    for req in required {
        match clean.get(req) {
            None => {
                return Err(ElicitationFehler::UngueltigeEingabe(format!(
                    "Required field `{req}` is missing"
                )));
            }
            Some(Value::String(s)) if s.trim().is_empty() => {
                return Err(ElicitationFehler::UngueltigeEingabe(format!(
                    "Required field `{req}` must not be empty"
                )));
            }
            _ => {}
        }
    }
    Ok(Value::Object(clean))
}

/// Persists a new pending MCP elicitation request under `KALNOR_DATA/elicitations/<run_id>/`.
///
/// # Errors
/// Returns [`ElicitationFehler::UngueltigeId`] or [`ElicitationFehler::Io`].
pub fn anfrage_ablegen(
    daten: &Path,
    run_id: &RunId,
    server: &str,
    request: &ElicitationRequest,
    ablauf_ms: u64,
) -> Result<OffeneElicitation, ElicitationFehler> {
    let eid = neue_id()?;
    let message: String = request
        .message
        .trim()
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(MAX_MESSAGE_CHARS)
        .collect();
    let entry = OffeneElicitation {
        elicitation_id: eid.clone(),
        server: server.trim().chars().take(64).collect(),
        message: if message.is_empty() {
            "Connector requests input".to_owned()
        } else {
            message
        },
        requested_schema: bereinige_schema(&request.requested_schema),
        expires_at_ms: ablauf_ms,
    };
    let ordner = verzeichnis(daten, run_id);
    let io = |f: std::io::Error| ElicitationFehler::Io(f.to_string());
    fs::create_dir_all(&ordner).map_err(io)?;
    for pfad in [ordner.parent().unwrap_or(&ordner), ordner.as_path()] {
        let _ = fs::set_permissions(pfad, fs::Permissions::from_mode(0o700));
    }
    let payload = serde_json::to_vec(&entry).map_err(|e| ElicitationFehler::Io(e.to_string()))?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(ordner.join(format!("{eid}.request")))
        .and_then(|mut f| f.write_all(&payload))
        .map_err(io)?;
    Ok(entry)
}

/// Lists all currently pending (undecided and non-expired) elicitations for a run.
#[must_use]
pub fn offene_elicitations(daten: &Path, run_id: &RunId) -> Vec<OffeneElicitation> {
    let ordner = verzeichnis(daten, run_id);
    let Ok(entries) = fs::read_dir(&ordner) else {
        return Vec::new();
    };
    let jetzt = jetzt_ms();
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(eid) = name_str.strip_suffix(".request") else {
            continue;
        };
        if !id_gueltig(eid) || ordner.join(format!("{eid}.response")).exists() {
            continue;
        }
        let Ok(raw) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<OffeneElicitation>(&raw) else {
            continue;
        };
        if parsed.expires_at_ms > jetzt {
            out.push(parsed);
        }
    }
    out.sort_by(|a, b| a.elicitation_id.cmp(&b.elicitation_id));
    out
}

/// Atomically decides a pending MCP elicitation (`accept`, `decline`, or `cancel`).
///
/// # Errors
/// Returns [`ElicitationFehler`] on invalid ID/action/content, unknown/expired/already-decided
/// request, or I/O failure.
pub fn entscheiden(
    daten: &Path,
    run_id: &RunId,
    eid: &str,
    action: &str,
    content: Option<Value>,
    decided_by: &str,
) -> Result<ElicitationResponse, ElicitationFehler> {
    if !id_gueltig(eid) {
        return Err(ElicitationFehler::UngueltigeId);
    }
    if !matches!(action, "accept" | "decline" | "cancel") {
        return Err(ElicitationFehler::UngueltigeAktion);
    }
    let ordner = verzeichnis(daten, run_id);
    let req_path = ordner.join(format!("{eid}.request"));
    if !req_path.is_file() {
        return Err(ElicitationFehler::Unbekannt);
    }
    let io = |f: std::io::Error| ElicitationFehler::Io(f.to_string());
    let req_raw = fs::read_to_string(&req_path).map_err(io)?;
    let req: OffeneElicitation =
        serde_json::from_str(&req_raw).map_err(|e| ElicitationFehler::Io(e.to_string()))?;
    if decided_by != "timeout" && jetzt_ms() >= req.expires_at_ms {
        return Err(ElicitationFehler::Abgelaufen);
    }
    let response = if action == "accept" {
        let validated =
            validiere_inhalt(&req.requested_schema, &content.unwrap_or_else(|| json!({})))?;
        ElicitationResponse::accept(validated)
    } else if action == "cancel" {
        ElicitationResponse::cancel()
    } else {
        ElicitationResponse::decline()
    };

    let ziel = ordner.join(format!("{eid}.response"));
    let stored = json!({
        "action": response.action,
        "content": response.content,
        "decided_by": decided_by,
        "decided_at_ms": jetzt_ms(),
    })
    .to_string();
    let mut zufall = [0_u8; 8];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut zufall))
        .map_err(io)?;
    let hex: String = zufall.iter().map(|b| format!("{b:02x}")).collect();
    let temp = ordner.join(format!("{eid}.{hex}.tmp"));
    let mut datei = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(io)?;
    datei.write_all(stored.as_bytes()).map_err(io)?;
    datei.sync_all().map_err(io)?;
    drop(datei);
    let link = fs::hard_link(&temp, &ziel);
    let _ = fs::remove_file(&temp);
    match link {
        Ok(()) => Ok(response),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(ElicitationFehler::SchonEntschieden)
        }
        Err(e) => Err(io(e)),
    }
}

/// Reads an already-written elicitation response if present.
#[must_use]
pub fn antwort_lesen(daten: &Path, run_id: &RunId, eid: &str) -> Option<ElicitationResponse> {
    if !id_gueltig(eid) {
        return None;
    }
    let text =
        fs::read_to_string(verzeichnis(daten, run_id).join(format!("{eid}.response"))).ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    let action = val.get("action")?.as_str()?.to_owned();
    let content = val.get("content").filter(|v| !v.is_null()).cloned();
    Some(ElicitationResponse { action, content })
}

/// Creates a synchronous [`ElicitationHandler`] backed by the file-based elicitation
/// directory for a specific run and MCP server.
#[must_use]
pub fn datei_handler(
    daten: PathBuf,
    run_id: RunId,
    server: String,
    frist: Duration,
    abbruch: kalnor_mcp::AbbruchHandle,
) -> ElicitationHandler {
    Arc::new(move |req: &ElicitationRequest| {
        let ablauf_ms =
            jetzt_ms().saturating_add(u64::try_from(frist.as_millis()).unwrap_or(300_000));
        let Ok(stored) = anfrage_ablegen(&daten, &run_id, &server, req, ablauf_ms) else {
            return ElicitationResponse::decline();
        };
        let eid = stored.elicitation_id;
        loop {
            if abbruch.abgebrochen() {
                let _ = entscheiden(&daten, &run_id, &eid, "cancel", None, "timeout");
                return ElicitationResponse::cancel();
            }
            if let Some(resp) = antwort_lesen(&daten, &run_id, &eid) {
                return resp;
            }
            if jetzt_ms() >= ablauf_ms {
                if matches!(
                    entscheiden(&daten, &run_id, &eid, "decline", None, "timeout"),
                    Err(ElicitationFehler::SchonEntschieden)
                ) && let Some(resp) = antwort_lesen(&daten, &run_id, &eid)
                {
                    return resp;
                }
                return ElicitationResponse::decline();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_run_id() -> RunId {
        RunId::parse("run_0123456789abcdef0123456789abcdef").unwrap()
    }

    #[test]
    fn elicitation_lifecycle_validates_schema_and_prevents_double_decision() {
        let dir = tempfile::tempdir().unwrap();
        let run_id = test_run_id();
        let req = ElicitationRequest {
            message: "Choose target environment".to_owned(),
            requested_schema: json!({
                "type": "object",
                "properties": {
                    "env": { "type": "string", "enum": ["staging", "prod"] },
                    "dry_run": { "type": "boolean", "default": true },
                    "retries": { "type": "integer" }
                },
                "required": ["env"]
            }),
        };
        let ablauf = jetzt_ms() + 60_000;
        let stored = anfrage_ablegen(dir.path(), &run_id, "cloudflare", &req, ablauf).unwrap();
        assert!(id_gueltig(&stored.elicitation_id));
        assert_eq!(offene_elicitations(dir.path(), &run_id).len(), 1);

        // Missing required field fails.
        assert!(matches!(
            entscheiden(
                dir.path(),
                &run_id,
                &stored.elicitation_id,
                "accept",
                Some(json!({"dry_run": true})),
                "web"
            ),
            Err(ElicitationFehler::UngueltigeEingabe(_))
        ));

        // Invalid enum option fails.
        assert!(matches!(
            entscheiden(
                dir.path(),
                &run_id,
                &stored.elicitation_id,
                "accept",
                Some(json!({"env": "invalid"})),
                "web"
            ),
            Err(ElicitationFehler::UngueltigeEingabe(_))
        ));

        // Valid accept succeeds.
        let resp = entscheiden(
            dir.path(),
            &run_id,
            &stored.elicitation_id,
            "accept",
            Some(json!({"env": "staging", "dry_run": false, "retries": 2})),
            "web",
        )
        .unwrap();
        assert_eq!(resp.action, "accept");
        assert_eq!(resp.content.unwrap()["env"], "staging");

        // Second decision rejected.
        assert_eq!(
            entscheiden(
                dir.path(),
                &run_id,
                &stored.elicitation_id,
                "decline",
                None,
                "web"
            ),
            Err(ElicitationFehler::SchonEntschieden)
        );
        assert!(offene_elicitations(dir.path(), &run_id).is_empty());
        assert_eq!(
            antwort_lesen(dir.path(), &run_id, &stored.elicitation_id)
                .unwrap()
                .action,
            "accept"
        );
    }

    #[test]
    fn expired_elicitation_is_rejected_and_not_listed() {
        let dir = tempfile::tempdir().unwrap();
        let run_id = test_run_id();
        let req = ElicitationRequest {
            message: "Expired".to_owned(),
            requested_schema: json!({"type": "object", "properties": {}}),
        };
        let stored = anfrage_ablegen(dir.path(), &run_id, "github", &req, 1).unwrap();
        assert!(offene_elicitations(dir.path(), &run_id).is_empty());
        assert_eq!(
            entscheiden(
                dir.path(),
                &run_id,
                &stored.elicitation_id,
                "accept",
                Some(json!({})),
                "web"
            ),
            Err(ElicitationFehler::Abgelaufen)
        );
    }
}
