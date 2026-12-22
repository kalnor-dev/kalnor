//! Leseprojektion der Codex-Kollaboration. Eine Thread-ID zählt je Lauf genau
//! einmal. Nur das Ergebnis eines zugehörigen Kollaborationsaufrufs darf den
//! Zustand ändern; Ausgabe anderer Werkzeuge bleibt undurchsichtiger Text.

use std::collections::{BTreeMap, BTreeSet};

use kalnor_protokoll::{Ereignis, Payload};
use serde::Serialize;
use serde_json::Value;

/// Belegter letzter Zustand eines Kindes; die UI übernimmt dieselben Updates
/// wie der Aktivitätszähler in der Laufliste.
#[derive(Clone, Serialize)]
struct Kindstand {
    id: String,
    status: String,
}

#[derive(Default)]
pub(super) struct Projektion {
    codex: bool,
    historische: BTreeMap<u64, Payload>,
    updates: BTreeMap<u64, Vec<Kindstand>>,
    threads: BTreeMap<String, String>,
    nachrichten: BTreeSet<(String, String)>,
}

fn werkzeug(daten: &Value) -> Option<&str> {
    if daten.get("type")?.as_str()? != "collab_tool_call" {
        return None;
    }
    let name = daten.get("tool")?.as_str()?;
    matches!(name, "spawn_agent" | "send_input" | "wait" | "close_agent").then_some(name)
}

impl Projektion {
    pub(super) fn lesen(ereignisse: &[Ereignis]) -> Self {
        let mut stand = Self::default();
        if super::lauf_start(ereignisse).is_none_or(|s| s.backend != "codex") {
            return stand;
        }
        stand.codex = true;
        let mut offen = BTreeMap::new();
        for ev in ereignisse {
            let alt = match &ev.payload {
                Payload::Unknown(u) => kalnor_runner::codex::kollaboration_aus_altbestand(u),
                _ => None,
            };
            let payload = alt.as_ref().unwrap_or(&ev.payload);
            match payload {
                Payload::ToolCall(c) => {
                    let key = (ev.actor_id.clone(), c.call_id.clone());
                    offen.remove(&key);
                    if !c.call_id.is_empty() && werkzeug(&c.input) == Some(c.name.as_str()) {
                        offen.insert(key.clone(), c.name.clone());
                        stand.nachrichten.insert(key);
                        stand.beobachten(ev.seq, &c.name, &c.input, false, false);
                    }
                }
                Payload::ToolResult(r) => {
                    let key = (ev.actor_id.clone(), r.call_id.clone());
                    let aufruf = offen.remove(&key);
                    // Ein altes validiertes item.completed kann ohne item.started
                    // vorliegen. Neue Ergebnisse benötigen den vorherigen ToolCall.
                    if (alt.is_some() || aufruf.is_some())
                        && let Ok(daten) = serde_json::from_str::<Value>(&r.output)
                        && let Some(tool) = werkzeug(&daten)
                        && aufruf.as_deref().is_none_or(|name| name == tool)
                    {
                        stand.nachrichten.insert(key);
                        stand.beobachten(
                            ev.seq,
                            tool,
                            &daten,
                            true,
                            r.is_error.bekannt() == Some(&true),
                        );
                    }
                }
                _ => {}
            }
            if let Some(payload) = alt {
                stand.historische.insert(ev.seq, payload);
            }
        }
        stand
    }

    fn beobachten(&mut self, seq: u64, tool: &str, daten: &Value, fertig: bool, fehler: bool) {
        let mut updates = Vec::new();
        if let (Some(ziele), Some(zustaende)) = (
            daten.get("receiver_thread_ids").and_then(Value::as_array),
            daten.get("agents_states").and_then(Value::as_object),
        ) {
            let empfaenger: BTreeSet<_> = ziele.iter().filter_map(Value::as_str).collect();
            let ids: BTreeSet<_> = empfaenger
                .iter()
                .copied()
                .chain(zustaende.keys().map(String::as_str))
                .collect();
            for id in ids.into_iter().filter(|id| !id.trim().is_empty()) {
                let gemeldet = zustaende
                    .get(id)
                    .and_then(|v| v.get("status"))
                    .and_then(Value::as_str);
                let bekannt = self.threads.contains_key(id);
                let ziel = empfaenger.contains(id);
                let status = match gemeldet {
                    Some("not_found") if bekannt => "not_found",
                    Some("not_found") => continue,
                    _ if !bekannt && fehler => continue,
                    Some("running" | "pending_init")
                        if fertig && !fehler && tool == "close_agent" && ziel =>
                    {
                        "shutdown"
                    }
                    Some(
                        s @ ("running" | "pending_init" | "completed" | "errored" | "shutdown"
                        | "interrupted"),
                    ) => s,
                    None if fertig && !fehler && tool == "close_agent" && ziel && bekannt => {
                        "shutdown"
                    }
                    None if fertig && !fehler && tool == "spawn_agent" && ziel && !bekannt => {
                        "unknown"
                    }
                    _ => continue,
                };
                self.threads.insert(id.to_owned(), status.to_owned());
                updates.push(Kindstand {
                    id: id.to_owned(),
                    status: status.to_owned(),
                });
            }
        }
        self.updates.insert(seq, updates);
    }

    pub(super) fn payload<'a>(&'a self, ev: &'a Ereignis) -> &'a Payload {
        self.historische.get(&ev.seq).unwrap_or(&ev.payload)
    }

    /// Die Originale bleiben im Ledger und in dessen Export. Die HTTP-Anzeige
    /// markiert nur aus dem Ereignisprotokoll belegte Kollaboration.
    pub(super) fn ereignis_json(&self, ev: &Ereignis) -> serde_json::Result<Value> {
        let mut wert = serde_json::to_value(ev)?;
        if let Some(p) = self.historische.get(&ev.seq) {
            wert["type"] = serde_json::to_value(p.typ())?;
            wert["payload"] = serde_json::to_value(p)?;
        }
        if let Some(updates) = self.updates.get(&ev.seq) {
            wert["codex_agents"] = serde_json::to_value(updates)?;
            wert["codex_collaboration"] = Value::Bool(true);
        }
        Ok(wert)
    }

    pub(super) fn eigener_aufruf(&self, name: &str) -> bool {
        self.codex && matches!(name, "spawn_agent" | "send_input" | "wait" | "close_agent")
    }

    pub(super) fn anzahl(&self) -> u64 {
        self.threads.len() as u64
    }

    pub(super) fn aktiv(&self) -> u64 {
        self.threads
            .values()
            .filter(|status| matches!(status.as_str(), "running" | "pending_init"))
            .count() as u64
    }

    pub(super) fn nachrichten(&self) -> u64 {
        self.nachrichten.len() as u64
    }
}
