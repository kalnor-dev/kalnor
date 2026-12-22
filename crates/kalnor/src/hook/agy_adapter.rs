//! `kalnor hook agy-adapter`: Adapter fuer Antigravity-CLI (`agy`) auf die
//! Kalnor-Hooks (`session-start`, `secrets-guard`, `archive-guard`, `flush`).

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::{archive_guard, flush, geheimnis_schutz, hooks_state_dir, session_start};
use crate::agy_pre_tool_use;
use crate::kette::dateien::atomar_schreiben;

const FLUSH_ABSTAND: Duration = Duration::from_secs(15 * 60);

fn pre_tool_use(data: &Value) -> Value {
    agy_pre_tool_use::entscheidung(data, |payload| {
        geheimnis_schutz::pruefe_payload(payload)?;
        archive_guard::pruefe_payload(payload)
    })
}

fn merkdatei(konversation: &str) -> PathBuf {
    let sauber: String = konversation
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(64)
        .collect();
    let name = if sauber.is_empty() {
        "unbekannt"
    } else {
        sauber.as_str()
    };
    hooks_state_dir().join(format!("agy-flush-{name}.json"))
}

fn jetzt_epoch_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn flush_starten(merk: &Value) {
    let sid = merk
        .get("konversation")
        .and_then(Value::as_str)
        .unwrap_or("");
    let transcript = merk.get("transcript").and_then(Value::as_str).unwrap_or("");
    let cwd = merk.get("cwd").and_then(Value::as_str).unwrap_or("");
    let payload = json!({
        "hook_event_name": "Stop-agy",
        "session_id": format!("agy-{sid}"),
        "transcript_path": transcript,
        "cwd": cwd,
    });
    flush::verarbeite_payload(&payload);
}

fn nachzuegler_flushen(eigene: Option<&str>) {
    let dir = hooks_state_dir();
    let Ok(eintraege) = fs::read_dir(&dir) else {
        return;
    };
    let jetzt = SystemTime::now();
    for eintrag in eintraege.flatten() {
        let pfad = eintrag.path();
        let Some(name) = pfad.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !(name.starts_with("agy-flush-") && name.ends_with(".json")) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&pfad) else {
            continue;
        };
        let Ok(merk) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if merk.get("konversation").and_then(Value::as_str) == eigene {
            continue;
        }
        let alt = eintrag
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|mtime| jetzt.duration_since(mtime).unwrap_or_default() >= FLUSH_ABSTAND);
        if merk.get("offen").and_then(Value::as_bool) == Some(true) && alt {
            flush_starten(&merk);
        }
        if alt {
            let _ = fs::remove_file(&pfad);
        }
    }
}

fn session_start(data: &Value) -> Value {
    let eigene = data.get("conversationId").and_then(Value::as_str);
    nachzuegler_flushen(eigene);
    let Ok(text) = session_start::kontext_text() else {
        return json!({});
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return json!({});
    }
    json!({"injectSteps": [{"systemMessage": {"systemMessage": trimmed}}]})
}

fn stop(data: &Value) -> Value {
    let konversation = data
        .get("conversationId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let transcript = data
        .get("transcriptPath")
        .and_then(Value::as_str)
        .unwrap_or("");
    if konversation.is_empty() || transcript.is_empty() {
        return json!({});
    }
    let datei = merkdatei(konversation);
    let bisher = fs::read_to_string(&datei)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("letzter_flush").and_then(Value::as_f64))
        .unwrap_or(0.0);
    let jetzt = jetzt_epoch_s();
    let faellig = (jetzt - bisher) >= FLUSH_ABSTAND.as_secs_f64();
    let merk = json!({
        "konversation": konversation,
        "transcript": transcript,
        "cwd": data.get("cwd").and_then(Value::as_str).unwrap_or(""),
        "letzter_flush": if faellig { jetzt } else { bisher },
        "offen": !faellig,
    });
    let dir = hooks_state_dir();
    if fs::create_dir_all(&dir).is_ok() {
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        let _ = atomar_schreiben(&datei, merk.to_string().as_bytes());
    }
    if faellig {
        flush_starten(&merk);
    }
    json!({})
}

/// Verarbeitet ein Antigravity-Hook-JSON und liefert immer gueltiges Antwort-JSON.
#[must_use]
pub fn antwort(data: &Value) -> Value {
    let ereignis = data.get("hookEventName").and_then(Value::as_str);
    match ereignis {
        Some("PreToolUse") => pre_tool_use(data),
        Some("SessionStart") => session_start(data),
        Some("Stop") => stop(data),
        _ => json!({}),
    }
}

/// CLI-Einstieg: gibt immer gueltiges JSON und Exit `0` zurueck (`agy` blockiert sonst Tools).
pub fn ausfuehren() -> i32 {
    let ergebnis = agy_pre_tool_use::lese_antwort(io::stdin().lock(), antwort);
    agy_pre_tool_use::antworte(io::stdout().lock(), &ergebnis)
        .expect("Antigravity-Hook-Antwort schreiben")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_tool_use_blockiert_env_und_fragt_bei_fremdem_tool() {
        let block = json!({
            "hookEventName": "PreToolUse",
            "toolCall": {
                "name": "run_command",
                "args": {"CommandLine": "git add .env", "Cwd": std::env::current_dir().unwrap()}
            },
        });
        let a = antwort(&block);
        assert_eq!(a["decision"], "deny");

        let fremd = json!({
            "hookEventName": "PreToolUse",
            "cwd": ".",
            "toolCall": {"name": "read_file", "args": {"Path": "src/lib.rs"}},
        });
        assert_eq!(antwort(&fremd)["decision"], "ask");
    }

    #[test]
    fn unbekanntes_ereignis_liefert_leeres_objekt() {
        assert_eq!(antwort(&json!({"hookEventName": "Other"})), json!({}));
    }
}
