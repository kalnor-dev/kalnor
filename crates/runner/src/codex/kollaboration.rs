//! Übersetzt die von `codex exec --json` gemeldeten Kollaborationswerkzeuge.
//! Werkzeugstatus und letzter beobachteter Zustand jedes Kindes bleiben getrennt.

use std::collections::HashSet;

use kalnor_protokoll::Payload;
use kalnor_protokoll::ereignis::{Unbekannt, WerkzeugAufruf, WerkzeugErgebnis};
use kalnor_protokoll::wert::Wert;
use serde_json::{Map, Value, json};

struct Kollaboration {
    aufruf: WerkzeugAufruf,
    fehler: Option<bool>,
}

impl Kollaboration {
    /// Übernimmt nur die dokumentierten Exec-Felder. Ein abgeschnittenes oder
    /// unbekanntes Format bleibt über den normalen Unknown-Pfad nachlesbar.
    fn lesen(typ: &str, item: &Value) -> Option<Self> {
        if item.get("type")?.as_str()? != "collab_tool_call" {
            return None;
        }
        let status = item.get("status")?.as_str()?;
        let fehler = match (typ, status) {
            ("item.started", "in_progress") => None,
            ("item.completed", "completed") => Some(false),
            ("item.completed", "failed") => Some(true),
            _ => return None,
        };
        let tool = item.get("tool")?.as_str()?;
        if !matches!(tool, "spawn_agent" | "send_input" | "wait" | "close_agent") {
            return None;
        }
        let call_id = id(item.get("id")?)?;
        let sender = id(item.get("sender_thread_id")?)?;
        let empfaenger = item.get("receiver_thread_ids")?.as_array()?;
        if !empfaenger.iter().all(|wert| id(wert).is_some()) {
            return None;
        }
        let mut staende = Map::new();
        for (kennung, stand) in item.get("agents_states")?.as_object()? {
            if kennung.trim().is_empty() {
                return None;
            }
            let status = stand.get("status")?.as_str()?;
            if !matches!(
                status,
                "pending_init"
                    | "running"
                    | "interrupted"
                    | "completed"
                    | "errored"
                    | "shutdown"
                    | "not_found"
            ) {
                return None;
            }
            staende.insert(
                kennung.clone(),
                json!({"status": status, "message": optionaler_text(stand, "message")?}),
            );
        }
        let input = json!({
            "type": "collab_tool_call", "tool": tool, "sender_thread_id": sender,
            "receiver_thread_ids": empfaenger, "prompt": optionaler_text(item, "prompt")?,
            "agents_states": staende, "status": status,
        });
        Some(Self {
            aufruf: WerkzeugAufruf {
                call_id: call_id.to_owned(),
                name: tool.to_owned(),
                input,
            },
            fehler,
        })
    }

    fn payload(self) -> Payload {
        match self.fehler {
            None => Payload::ToolCall(self.aufruf),
            Some(fehler) => Payload::ToolResult(WerkzeugErgebnis {
                call_id: self.aufruf.call_id,
                output: self.aufruf.input.to_string(),
                is_error: Wert::Bekannt(fehler),
                exit_code: Wert::Unbekannt,
                images: Vec::new(),
            }),
        }
    }
}

fn id(wert: &Value) -> Option<&str> {
    wert.as_str().filter(|s| !s.trim().is_empty())
}

fn optionaler_text<'a>(objekt: &'a Value, feld: &str) -> Option<Option<&'a str>> {
    match objekt.get(feld) {
        None | Some(Value::Null) => Some(None),
        Some(wert) => wert.as_str().map(Some),
    }
}

/// Bei einzeln gemeldeten Abschlüssen liefert das Item auch die Identität des
/// Aufrufs. Dadurch lässt sich ein strukturiertes Ergebnis immer korrelieren.
pub(super) fn ereignisse(
    typ: &str,
    item: &Value,
    offene: &mut HashSet<String>,
) -> Option<Vec<Payload>> {
    let eintrag = Kollaboration::lesen(typ, item)?;
    let call_id = &eintrag.aufruf.call_id;
    let mut payloads = Vec::new();
    if eintrag.fehler.is_none() {
        offene.insert(call_id.clone());
    } else if !offene.remove(call_id) {
        payloads.push(Payload::ToolCall(eintrag.aufruf.clone()));
    }
    payloads.push(eintrag.payload());
    Some(payloads)
}

/// Projiziert eine vor der Unterstützung von `collab_tool_call` abgelegte
/// Unknown-Rohzeile für die Anzeige. Backend, ursprünglicher Grund und Inhalt
/// müssen übereinstimmen. Andere oder unlesbare Daten liefern `None`.
/// Die Projektion verändert weder Ledger-Ereignis noch Prüfkette.
#[must_use]
pub fn kollaboration_aus_altbestand(alt: &Unbekannt) -> Option<Payload> {
    let typ = match (alt.backend.as_str(), alt.reason.as_str()) {
        ("codex", "item.started:collab_tool_call") => "item.started",
        ("codex", "item.completed:collab_tool_call") => "item.completed",
        _ => return None,
    };
    let roh: Value = serde_json::from_str(&alt.raw_line).ok()?;
    if roh.get("type")?.as_str()? != typ {
        return None;
    }
    Some(Kollaboration::lesen(typ, roh.get("item")?)?.payload())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex::{CodexBasis, CodexMapper};

    fn spawn() -> Value {
        json!({"type":"item.completed","item":{
            "id":"call","type":"collab_tool_call","tool":"spawn_agent",
            "sender_thread_id":"parent","receiver_thread_ids":[],"prompt":null,
            "agents_states":{},"status":"failed","extra":"wird nicht übernommen"
        }})
    }

    fn alt(wert: &Value) -> Unbekannt {
        Unbekannt {
            backend: "codex".into(),
            reason: "item.completed:collab_tool_call".into(),
            raw_line: wert.to_string(),
        }
    }

    #[test]
    fn fehlversuch_ohne_empfaenger_bleibt_ohne_kind() {
        let Payload::ToolResult(resultat) = kollaboration_aus_altbestand(&alt(&spawn())).unwrap()
        else {
            panic!("Ergebnis erwartet");
        };
        assert_eq!(resultat.is_error, Wert::Bekannt(true));
        let inhalt: Value = serde_json::from_str(&resultat.output).unwrap();
        assert_eq!(inhalt["receiver_thread_ids"], json!([]));
        assert_eq!(inhalt["agents_states"], json!({}));
        assert!(inhalt.get("extra").is_none());
    }

    #[test]
    fn fremde_oder_beschaedigte_rohzeilen_bleiben_unknown() {
        for (feld, ungueltig) in [
            ("id", json!(" ")),
            ("sender_thread_id", json!(false)),
            ("receiver_thread_ids", json!(["kind", ""])),
            ("agents_states", json!({"kind":{"status":"future"}})),
            (
                "agents_states",
                json!({"kind":{"status":"running","message":42}}),
            ),
            ("prompt", json!({"text":"Auftrag"})),
            ("tool", json!("command_execution")),
            ("status", json!("in_progress")),
            ("type", json!("agent_message")),
        ] {
            let mut probe = spawn();
            probe["item"][feld] = ungueltig;
            let alt = alt(&probe);
            assert!(kollaboration_aus_altbestand(&alt).is_none());
            let mut mapper = CodexMapper::neu(Wert::Unbekannt, Wert::Unbekannt, &CodexBasis::Null);
            assert!(matches!(
                mapper.zeile(&alt.raw_line).as_slice(),
                [Payload::Unknown(_)]
            ));
        }
        let mut eintrag = alt(&spawn());
        eintrag.reason = "item.started:collab_tool_call".into();
        assert!(kollaboration_aus_altbestand(&eintrag).is_none());
        eintrag.backend = "claude".into();
        eintrag.reason = "item.completed:collab_tool_call".into();
        assert!(kollaboration_aus_altbestand(&eintrag).is_none());
        eintrag.backend = "codex".into();
        eintrag.raw_line.pop();
        assert!(kollaboration_aus_altbestand(&eintrag).is_none());
    }
}
