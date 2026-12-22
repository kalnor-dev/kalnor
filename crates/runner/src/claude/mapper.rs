//! Mapper fuer den Claude-CLI-Strom (`--output-format stream-json`).
//!
//! Reine Abbildung von Rohzeilen auf schema-gueltige Payloads. Jede Zeile
//! ist entweder als Ereignis oder als bekannt-redundante Teilzeile
//! zugeordnet; verlustfrei ist der byte-genaue Rohstrom.

use std::collections::BTreeMap;

use serde_json::Map;
use serde_json::{Value, json};

use kalnor_protokoll::wert::Wert;
use kalnor_protokoll::{
    Payload,
    ereignis::{
        AssistentText, FehlerKlasse, LaufBeendet, LaufEndStatus, LaufFehler, LaufGestartet,
        Nutzung, Ratenlimit, RatenlimitStatus, WerkzeugAufruf, WerkzeugErgebnis,
    },
};

use crate::gemeinsam::{
    Vorentscheid, detail_anhaengen, exit_und_signal, geprueft as gemeinsam_geprueft, text_wert,
    unbekannt as gemeinsam_unbekannt, vorentscheidung,
};
use crate::typen::Abschlussergebnis;

const BACKEND: &str = "claude";

/// Eine begonnene Assistant-Message. Id und Modell kommen aus `message_start`,
/// die bekannten Zaehler (`start_roh`) fuer den Fall ohne `message_delta`.
#[derive(Debug)]
struct Nachricht {
    id: String,
    model: String,
    start_roh: Value,
    gesendet: bool,
}

/// Zustandsbehafteter Mapper eines Claude-Stroms.
#[derive(Debug)]
pub struct ClaudeMapper {
    saw_rejected: bool,
    /// Spaetester Reset (Unix-Sekunden) der abgelehnten Fenster.
    rejected_reset: Option<u64>,
    saw_result: bool,
    result_fehler: bool,
    terminal_reason: Option<String>,
    aktuelle_id: Option<String>,
    nachrichten: BTreeMap<String, Nachricht>,
    redundante_zeilen: u64,
    result_zeilen: u64,
    stderr_zeilen: u64,
    stderr_bytes: u64,
    stderr_auszug: Option<String>,
    system_status_zeilen: u64,
    system_thinking_tokens_zeilen: u64,
    assistant_thinking_bloecke: u64,
    total_cost_micro_usd: Option<Wert<u64>>,
    gateway: Option<crate::gateway::GatewayEintrag>,
    /// Arbeitskopie-ID eines Kettenschritts fuer `run_started`.
    workcopy_id: Option<String>,
    /// Effort fuer `run_started`.
    effort: Option<String>,
    /// `tool_use`-IDs von Aufrufen ueber den Broker: `tool_call` und `tool_result`
    /// schreibt der Broker selbst, der Strom von claude liefert sie nicht zusaetzlich.
    broker_aufrufe: std::collections::HashSet<String>,
    /// Live-Anzeige (Paket R23): ausstehende Aktionen fuer die Live-Datei.
    #[cfg(target_os = "linux")]
    live_aktionen: Vec<crate::gemeinsam::LiveAktion>,
    /// Geheimnisfilter der sichtbaren Textdeltas (haelt Woerter ueber Chunkgrenzen zurueck).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    delta_filter: Option<kalnor_geheimnis::DeltaFilter>,
    /// Roher Text der laufenden Nachricht aus `text_delta`; Teiltext bei Abbruch.
    strom_text: String,
    /// Ein Live-Segment ist offen (`message_start` ohne `message_stop`).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    strom_offen: bool,
}

impl Default for ClaudeMapper {
    fn default() -> Self {
        ClaudeMapper::neu()
    }
}

impl ClaudeMapper {
    /// Baut einen frischen Mapper.
    #[must_use]
    pub fn neu() -> ClaudeMapper {
        ClaudeMapper {
            saw_rejected: false,
            rejected_reset: None,
            saw_result: false,
            result_fehler: false,
            terminal_reason: None,
            aktuelle_id: None,
            nachrichten: BTreeMap::new(),
            redundante_zeilen: 0,
            result_zeilen: 0,
            stderr_zeilen: 0,
            stderr_bytes: 0,
            stderr_auszug: None,
            system_status_zeilen: 0,
            system_thinking_tokens_zeilen: 0,
            assistant_thinking_bloecke: 0,
            total_cost_micro_usd: None,
            gateway: None,
            workcopy_id: None,
            effort: None,
            broker_aufrufe: std::collections::HashSet::new(),
            #[cfg(target_os = "linux")]
            live_aktionen: Vec::new(),
            delta_filter: None,
            strom_text: String::new(),
            strom_offen: false,
        }
    }

    #[cfg(target_os = "linux")]
    fn live(&mut self, aktion: crate::gemeinsam::LiveAktion) {
        self.live_aktionen.push(aktion);
    }

    #[cfg(not(target_os = "linux"))]
    fn live_start(&mut self) {}

    #[cfg(not(target_os = "linux"))]
    fn live_text(&mut self, _text: &str) {}

    #[cfg(not(target_os = "linux"))]
    fn live_ende(&mut self, _grund: &'static str) {}

    /// Beginn einer Modellnachricht: neues Live-Segment, frischer Filter.
    #[cfg(target_os = "linux")]
    fn live_start(&mut self) {
        if self.strom_offen {
            self.live_ende("fertig");
        }
        self.delta_filter = Some(kalnor_geheimnis::DeltaFilter::neu());
        self.strom_text.clear();
        self.strom_offen = true;
        self.live(crate::gemeinsam::LiveAktion::Start);
    }

    /// Sichtbares Textdelta: gefiltert in die Live-Datei, roh in den Teiltext.
    #[cfg(target_os = "linux")]
    fn live_text(&mut self, text: &str) {
        if !self.strom_offen {
            return;
        }
        self.strom_text.push_str(text);
        let frei = self
            .delta_filter
            .as_mut()
            .map(|f| f.push(text))
            .unwrap_or_default();
        if !frei.is_empty() {
            self.live(crate::gemeinsam::LiveAktion::Text(frei));
        }
    }

    /// Ende des Segments; der Rest des Filters geht noch hinaus.
    #[cfg(target_os = "linux")]
    fn live_ende(&mut self, grund: &'static str) {
        if !self.strom_offen {
            return;
        }
        let rest = self
            .delta_filter
            .take()
            .map(|mut f| f.ende())
            .unwrap_or_default();
        if !rest.is_empty() {
            self.live(crate::gemeinsam::LiveAktion::Text(rest));
        }
        self.live(crate::gemeinsam::LiveAktion::Ende(grund));
        self.strom_offen = false;
    }

    /// Setzt den Effort, den `run_started` traegt.
    #[must_use]
    pub fn mit_effort(mut self, effort: Option<String>) -> ClaudeMapper {
        self.effort = effort;
        self
    }

    /// Setzt die Arbeitskopie-ID, die `run_started` traegt (Kettenschritt).
    #[must_use]
    pub fn mit_workcopy(mut self, workcopy_id: Option<String>) -> ClaudeMapper {
        self.workcopy_id = workcopy_id;
        self
    }

    /// Mit Gateway: `run_started` nennt die Werkzeugauswahl des Laufs.
    #[must_use]
    pub fn mit_gateway(mut self, gateway: Option<crate::gateway::GatewayEintrag>) -> ClaudeMapper {
        self.gateway = gateway;
        self
    }

    /// Bildet eine Rohzeile auf Ereignisse ab; eine redundante Teilzeile
    /// erzeugt keine eigenen Ereignisse und wird gezaehlt.
    pub fn zeile(&mut self, line: &str) -> Vec<Payload> {
        let parsed = match serde_json::from_str::<Value>(line) {
            Ok(wert) => wert,
            Err(_) => return vec![unbekannt("non_json", line)],
        };
        let Some(objekt) = parsed.as_object() else {
            return vec![unbekannt("non_object", line)];
        };
        match objekt.get("type").and_then(Value::as_str) {
            Some("system") => self.system(objekt, line),
            Some("assistant") => self.assistant(objekt, line),
            Some("user") => self.user(objekt, line),
            Some("rate_limit_event") => self.rate_limit(objekt, line),
            Some("stream_event") => self.stream_event(objekt, line),
            Some("result") => self.result(objekt, line),
            // Herzschlag eines laufenden Werkzeugaufrufs (z. B. waehrend einer Freigabe im
            // Gateway); keine eigene Information.
            Some("tool_progress") => {
                self.redundante_zeilen += 1;
                Vec::new()
            }
            Some(anderes) => vec![unbekannt(&format!("type:{anderes}"), line)],
            None => vec![unbekannt("type:fehlt", line)],
        }
    }

    /// Anzahl der als bekannt-redundant gezaehlten Teilzeilen.
    #[must_use]
    pub fn redundante_zeilen(&self) -> u64 {
        self.redundante_zeilen
    }

    /// Anzahl der als `result` verarbeiteten Zeilen.
    #[must_use]
    pub fn result_zeilen(&self) -> u64 {
        self.result_zeilen
    }

    /// Anzahl der gezaehlten stderr-Zeilen.
    #[must_use]
    pub fn stderr_zeilen(&self) -> u64 {
        self.stderr_zeilen
    }

    /// Anzahl der gezaehlten stderr-Bytes.
    #[must_use]
    pub fn stderr_bytes(&self) -> u64 {
        self.stderr_bytes
    }

    /// Anzahl der bekannten `system/status`-Zeilen.
    #[must_use]
    pub fn system_status_zeilen(&self) -> u64 {
        self.system_status_zeilen
    }

    /// Anzahl der bekannten `system/thinking_tokens`-Zeilen.
    #[must_use]
    pub fn system_thinking_tokens_zeilen(&self) -> u64 {
        self.system_thinking_tokens_zeilen
    }

    /// Anzahl der bekannten `assistant`-Bloecke vom Typ `thinking`.
    #[must_use]
    pub fn assistant_thinking_bloecke(&self) -> u64 {
        self.assistant_thinking_bloecke
    }

    /// Zaehlt eine stderr-Zeile; sie erzeugt keine Ereignisse.
    pub fn stderr_zeile(&mut self, bytes: usize) {
        self.stderr_zeilen += 1;
        self.stderr_bytes += bytes as u64;
    }

    /// Bildet eine verworfenen, zu langen Rohzeile auf ein `unknown`-Ereignis ab.
    #[must_use]
    pub fn zeile_zu_lang(&self, raw_line: &str) -> Payload {
        unbekannt("zeile_zu_lang", raw_line)
    }

    /// Flusht offene Nachrichten ohne `message_delta` als `usage` mit den
    /// bekannten Zaehlern; `output_tokens` und `reasoning_tokens` bleiben
    /// `unknown` (ausser bei synthetischer Null-Usage).
    pub fn finalisieren(&mut self) -> Vec<Payload> {
        let offene: Vec<String> = self
            .nachrichten
            .iter()
            .filter(|(_, nachricht)| !nachricht.gesendet)
            .map(|(id, _)| id.clone())
            .collect();
        let mut ausgabe = Vec::new();
        for id in offene {
            ausgabe.extend(self.sende_nutzung(&id, None));
        }
        ausgabe
    }

    /// Baut `run_finished` aus dem Supervisor-Ergebnis und dem gesehenen Strom.
    ///
    /// Flusht zuvor offene Nachrichten und liefert deren `usage`-Ereignisse,
    /// damit der Aufrufer sie vor dem Abschluss anhaengen kann.
    pub fn abschluss(&mut self, ergebnis: &Abschlussergebnis) -> (LaufBeendet, Vec<Payload>) {
        let mut offene = self.finalisieren();
        let (status, detail) = entscheidung(self, ergebnis);
        // Live-Segment schliessen; ein nicht abgeschlossener Text geht als Teiltext
        // (`assistant_text` mit `partial: true`, contract 0.25.0) ins Ledger, das ihn beim
        // Anhaengen schwaerzt.
        let grund = if status == LaufEndStatus::Killed {
            "abbruch"
        } else {
            "fehler"
        };
        self.live_ende(grund);
        if status != LaufEndStatus::Completed && !self.strom_text.trim().is_empty() {
            let text = std::mem::take(&mut self.strom_text);
            offene.insert(
                0,
                Payload::AssistantText(AssistentText {
                    text,
                    partial: Some(true),
                }),
            );
        }
        self.strom_text.clear();
        let zaehler = DetailZaehler {
            redundante_zeilen: self.redundante_zeilen,
            system_status_zeilen: self.system_status_zeilen,
            system_thinking_tokens_zeilen: self.system_thinking_tokens_zeilen,
            assistant_thinking_bloecke: self.assistant_thinking_bloecke,
            result_zeilen: self.result_zeilen,
            stderr_zeilen: self.stderr_zeilen,
            stderr_bytes: self.stderr_bytes,
        };
        let detail = detail_mit_zaehlern(detail, &zaehler);
        let (exit_code, signal) = exit_und_signal(ergebnis, status);
        let failure = self.fehlerursache(status);
        (
            LaufBeendet {
                status,
                exit_code,
                signal,
                detail,
                reported_cost_micro_usd: self.total_cost_micro_usd.clone(),
                failure,
            },
            offene,
        )
    }

    /// Fehlerursache fuer `run_finished.failure`. `claude` meldet ein erschoepftes Fenster
    /// als `rate_limited` mit Reset aus dem Ereignis; jeder andere Fehler ist `other`, weil
    /// es keine aufgenommene Ausgabe fuer Ueberlast oder Auth gibt (Klasse nicht ableitbar).
    fn fehlerursache(&self, status: LaufEndStatus) -> Option<LaufFehler> {
        let klasse = match status {
            LaufEndStatus::RateLimited => FehlerKlasse::QuotaWindow,
            LaufEndStatus::Error => self
                .stderr_auszug
                .as_deref()
                .and_then(crate::gemeinsam::klassifiziere_fehlertext)
                .unwrap_or(FehlerKlasse::Other),
            _ => return None,
        };
        let mut ursache = LaufFehler::neu(klasse, BACKEND);
        if klasse == FehlerKlasse::QuotaWindow
            && let Some(reset) = self.rejected_reset
        {
            ursache.resets_at = Wert::Bekannt(reset);
        }
        Some(ursache)
    }

    fn system(&mut self, objekt: &Map<String, Value>, line: &str) -> Vec<Payload> {
        match objekt.get("subtype").and_then(Value::as_str) {
            Some("init") => vec![Payload::RunStarted(LaufGestartet {
                server: None,
                server_kind: None,
                mcp: self.gateway.as_ref().map(|g| g.mcp.clone()),
                mcp_write: self.gateway.as_ref().map(|g| g.mcp_write.clone()),
                allow_risk: self.gateway.as_ref().map(|g| g.allow_risk),
                skills: self.gateway.as_ref().map(|g| g.skills_wert()),
                workcopy_id: self.workcopy_id.clone(),
                effort: self.effort.clone(),
                reasoning: None,
                backend: BACKEND.to_owned(),
                session_id: text_wert(objekt.get("session_id")),
                model: text_wert(objekt.get("model")),
                cwd: text_wert(objekt.get("cwd")),
            })],
            Some("status") => {
                self.system_status_zeilen += 1;
                Vec::new()
            }
            Some("thinking_tokens") => {
                self.system_thinking_tokens_zeilen += 1;
                Vec::new()
            }
            anderer => {
                let subtype = anderer.unwrap_or("fehlt");
                vec![unbekannt(&format!("system:{subtype}"), line)]
            }
        }
    }

    fn stream_event(&mut self, objekt: &Map<String, Value>, line: &str) -> Vec<Payload> {
        let Some(event) = objekt.get("event").and_then(Value::as_object) else {
            return vec![unbekannt("stream_event:no_event", line)];
        };
        let aussen_id = objekt
            .get("api_message_id")
            .and_then(Value::as_str)
            .filter(|wert| !wert.is_empty());
        match event.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                self.live_start();
                self.message_start(event, line)
            }
            Some("message_delta") => self.message_delta(event, aussen_id, line),
            Some("content_block_delta") => {
                // Nur `text_delta` ist sichtbar; Thinking und Werkzeugargumente nie.
                if let Some(delta) = event.get("delta")
                    && delta.get("type").and_then(Value::as_str) == Some("text_delta")
                    && let Some(text) = delta.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    let text = text.to_owned();
                    self.live_text(&text);
                }
                self.redundante_zeilen += 1;
                Vec::new()
            }
            Some("message_stop") => {
                self.live_ende("fertig");
                self.redundante_zeilen += 1;
                Vec::new()
            }
            Some("content_block_start" | "content_block_stop") => {
                self.redundante_zeilen += 1;
                Vec::new()
            }
            Some(anderes) => vec![unbekannt(&format!("stream_event:{anderes}"), line)],
            None => vec![unbekannt("stream_event:type_fehlend", line)],
        }
    }

    fn message_start(&mut self, event: &Map<String, Value>, line: &str) -> Vec<Payload> {
        self.redundante_zeilen += 1;
        let Some(nachricht) = event.get("message").and_then(Value::as_object) else {
            return vec![unbekannt(
                "stream_event:message_start/keine_nachricht",
                line,
            )];
        };
        let Some(id) = nachricht
            .get("id")
            .and_then(Value::as_str)
            .filter(|wert| !wert.is_empty())
        else {
            return vec![unbekannt("stream_event:message_start/keine_id", line)];
        };
        let model = nachricht
            .get("model")
            .and_then(Value::as_str)
            .filter(|wert| !wert.is_empty())
            .unwrap_or("unknown");
        let start_roh = nachricht
            .get("usage")
            .and_then(Value::as_object)
            .cloned()
            .map(Value::Object)
            .unwrap_or_else(|| json!({}));
        self.nachrichten
            .entry(id.to_owned())
            .or_insert_with(|| Nachricht {
                id: id.to_owned(),
                model: model.to_owned(),
                start_roh,
                gesendet: false,
            });
        self.aktuelle_id = Some(id.to_owned());
        Vec::new()
    }

    fn message_delta(
        &mut self,
        event: &Map<String, Value>,
        aussen_id: Option<&str>,
        line: &str,
    ) -> Vec<Payload> {
        self.redundante_zeilen += 1;
        let id = aussen_id
            .map(str::to_owned)
            .or_else(|| self.aktuelle_id.clone());
        let Some(id) = id else {
            return vec![unbekannt("stream_event:message_delta/keine_id", line)];
        };
        let Some(usage) = event.get("usage") else {
            return vec![unbekannt("stream_event:message_delta/keine_usage", line)];
        };
        if !self.nachrichten.contains_key(&id) {
            return vec![unbekannt("stream_event:message_delta/ohne_nachricht", line)];
        }
        self.sende_nutzung(&id, Some(usage))
    }

    fn assistant(&mut self, objekt: &Map<String, Value>, line: &str) -> Vec<Payload> {
        let Some(nachricht) = objekt.get("message").and_then(Value::as_object) else {
            return vec![unbekannt("assistant:no_message", line)];
        };
        let id = nachricht
            .get("id")
            .and_then(Value::as_str)
            .filter(|wert| !wert.is_empty());
        let model = nachricht
            .get("model")
            .and_then(Value::as_str)
            .filter(|wert| !wert.is_empty())
            .unwrap_or("unknown");
        let roh = nachricht
            .get("usage")
            .and_then(Value::as_object)
            .cloned()
            .map(Value::Object)
            .unwrap_or_else(|| json!({}));

        let mut ausgabe = Vec::new();
        let mut redundante_bloecke = 0_u64;
        if let Some(id) = id {
            if self.aktuelle_id.as_deref() != Some(id) {
                if let Some(vorher) = self.aktuelle_id.clone() {
                    ausgabe.extend(self.sende_nutzung(&vorher, None));
                }
                self.aktuelle_id = Some(id.to_owned());
            }
            self.nachrichten
                .entry(id.to_owned())
                .or_insert_with(|| Nachricht {
                    id: id.to_owned(),
                    model: model.to_owned(),
                    start_roh: roh.clone(),
                    gesendet: false,
                });
        }

        let content = nachricht.get("content").and_then(Value::as_array);
        let Some(content) = content else {
            if ausgabe.is_empty() {
                return vec![unbekannt("assistant:no_content", line)];
            }
            return ausgabe;
        };
        for block in content {
            let Some(block) = block.as_object() else {
                ausgabe.push(unbekannt("block:non_object", line));
                continue;
            };
            match block.get("type").and_then(Value::as_str) {
                Some("text") => match block.get("text") {
                    Some(Value::String(text)) => {
                        // Der fertige Text steht im Ledger; kein Teiltext mehr offen.
                        self.strom_text.clear();
                        ausgabe.push(geprueft(
                            Payload::AssistantText(AssistentText {
                                text: text.clone(),
                                partial: None,
                            }),
                            line,
                        ));
                    }
                    _ => ausgabe.push(unbekannt("block:assistant/text", line)),
                },
                Some("tool_use") => {
                    let call_id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    // Aufrufe ueber den Broker schreibt der Broker selbst (mit geschwaerztem
                    // Ergebnis und auch fuer direkte Socket-Aufrufe); hier nicht doppelt.
                    if name.starts_with(crate::gateway::GATEWAY_PRAEFIX) {
                        self.broker_aufrufe.insert(call_id);
                        redundante_bloecke += 1;
                        continue;
                    }
                    let input = block.get("input").cloned().unwrap_or(Value::Null);
                    ausgabe.push(geprueft(
                        Payload::ToolCall(WerkzeugAufruf {
                            call_id,
                            name,
                            input,
                        }),
                        line,
                    ));
                }
                Some("thinking") => {
                    self.assistant_thinking_bloecke += 1;
                    redundante_bloecke += 1;
                }
                Some(anderes) => {
                    ausgabe.push(unbekannt(&format!("block:assistant/{anderes}"), line))
                }
                None => ausgabe.push(unbekannt("block:assistant/fehlt", line)),
            }
        }
        if ausgabe.is_empty() && redundante_bloecke > 0 {
            Vec::new()
        } else if ausgabe.is_empty() {
            vec![unbekannt("assistant:empty_content", line)]
        } else {
            ausgabe
        }
    }

    fn user(&mut self, objekt: &Map<String, Value>, line: &str) -> Vec<Payload> {
        let Some(nachricht) = objekt.get("message").and_then(Value::as_object) else {
            return vec![unbekannt("user:no_message", line)];
        };
        let content = nachricht.get("content").and_then(Value::as_array);
        let Some(content) = content else {
            return vec![unbekannt("user:no_content", line)];
        };
        let mut ausgabe = Vec::new();
        let mut broker_ergebnisse = 0_u64;
        for block in content {
            let Some(block) = block.as_object() else {
                ausgabe.push(unbekannt("block:non_object", line));
                continue;
            };
            if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                let call_id = block
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                // Ergebnis eines Broker-Aufrufs: der Broker hat es schon geschrieben.
                if self.broker_aufrufe.remove(&call_id) {
                    broker_ergebnisse += 1;
                    continue;
                }
                let output = match block.get("content") {
                    Some(Value::String(text)) => text.clone(),
                    Some(anderer) => anderer.to_string(),
                    None => String::new(),
                };
                let is_error = block
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .map(Wert::Bekannt)
                    .unwrap_or(Wert::Unbekannt);
                ausgabe.push(geprueft(
                    Payload::ToolResult(WerkzeugErgebnis {
                        call_id,
                        output,
                        is_error,
                        exit_code: Wert::Unbekannt,
                        images: Vec::new(),
                    }),
                    line,
                ));
            } else {
                ausgabe.push(unbekannt("block:user/anderes", line));
            }
        }
        if ausgabe.is_empty() && broker_ergebnisse > 0 {
            self.redundante_zeilen += 1;
            Vec::new()
        } else if ausgabe.is_empty() {
            vec![unbekannt("user:empty_content", line)]
        } else {
            ausgabe
        }
    }

    fn merke_reset(&mut self, reset: Option<u64>) {
        if let Some(reset) = reset {
            self.rejected_reset = Some(self.rejected_reset.map_or(reset, |alt| alt.max(reset)));
        }
    }

    fn rate_limit(&mut self, objekt: &Map<String, Value>, _line: &str) -> Vec<Payload> {
        let info = objekt.get("rate_limit_info").and_then(Value::as_object);
        let roh_status = info
            .and_then(|wert| wert.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let status = match roh_status {
            "allowed" => RatenlimitStatus::Allowed,
            "allowed_warning" => RatenlimitStatus::AllowedWarning,
            "rejected" => RatenlimitStatus::Rejected,
            _ => RatenlimitStatus::Unknown,
        };
        if status == RatenlimitStatus::Rejected {
            self.saw_rejected = true;
            self.merke_reset(
                info.and_then(|wert| wert.get("resetsAt"))
                    .and_then(Value::as_u64),
            );
        }

        let fenster = info
            .and_then(|wert| wert.get("unifiedWindows"))
            .and_then(Value::as_object)
            .filter(|fenster| !fenster.is_empty());
        if let Some(fenster) = fenster {
            // Jedes Fenster (five_hour, seven_day, seven_day_*, ...) wird ein eigenes Ereignis.
            return fenster
                .iter()
                .map(|(name, eintrag)| {
                    let eintrag = eintrag.as_object();
                    let fenster_status = match eintrag
                        .and_then(|wert| wert.get("status"))
                        .and_then(Value::as_str)
                    {
                        Some("allowed") => RatenlimitStatus::Allowed,
                        Some("allowed_warning") => RatenlimitStatus::AllowedWarning,
                        Some("rejected") => RatenlimitStatus::Rejected,
                        _ => RatenlimitStatus::Unknown,
                    };
                    if fenster_status == RatenlimitStatus::Rejected {
                        self.saw_rejected = true;
                        self.merke_reset(
                            eintrag
                                .and_then(|wert| wert.get("resetsAt"))
                                .and_then(Value::as_u64),
                        );
                    }
                    Payload::RateLimit(Ratenlimit {
                        status: fenster_status,
                        window: Wert::Bekannt(name.clone()),
                        utilization: eintrag
                            .and_then(|wert| wert.get("utilization"))
                            .and_then(Value::as_f64)
                            .and_then(promille)
                            .map(Wert::Bekannt)
                            .unwrap_or(Wert::Unbekannt),
                        resets_at: eintrag
                            .and_then(|wert| wert.get("resetsAt"))
                            .and_then(Value::as_u64)
                            .map(Wert::Bekannt)
                            .unwrap_or(Wert::Unbekannt),
                    })
                })
                .collect();
        }
        let window_roh = info
            .and_then(|wert| wert.get("rateLimitType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let window = if window_roh.is_empty() {
            Wert::Unbekannt
        } else {
            Wert::Bekannt(window_roh.to_owned())
        };
        let eintrag = info
            .and_then(|wert| wert.get("unifiedWindows"))
            .and_then(Value::as_object)
            .and_then(|fenster| fenster.get(window_roh))
            .and_then(Value::as_object);
        let utilization = eintrag
            .and_then(|wert| wert.get("utilization"))
            .and_then(Value::as_f64)
            .and_then(promille)
            .map(Wert::Bekannt)
            .unwrap_or(Wert::Unbekannt);
        let resets_at = info
            .and_then(|wert| wert.get("resetsAt"))
            .and_then(Value::as_u64)
            .map(Wert::Bekannt)
            .unwrap_or(Wert::Unbekannt);
        vec![Payload::RateLimit(Ratenlimit {
            status,
            window,
            utilization,
            resets_at,
        })]
    }

    fn result(&mut self, objekt: &Map<String, Value>, _line: &str) -> Vec<Payload> {
        self.result_zeilen += 1;
        let ausgabe = self.finalisieren();
        self.aktuelle_id = None;
        self.saw_result = true;
        self.result_fehler = objekt.get("is_error").and_then(Value::as_bool) == Some(true);
        self.terminal_reason = objekt
            .get("terminal_reason")
            .and_then(Value::as_str)
            .filter(|wert| !wert.is_empty())
            .map(str::to_owned);
        self.total_cost_micro_usd = objekt
            .get("total_cost_usd")
            .map(|wert| match wert.as_f64() {
                Some(betrag) => mikro_usd(betrag),
                None => Wert::Unbekannt,
            });
        ausgabe
    }

    fn sende_nutzung(&mut self, id: &str, delta: Option<&Value>) -> Vec<Payload> {
        let Some(nachricht) = self.nachrichten.get(id) else {
            return Vec::new();
        };
        if nachricht.gesendet {
            return Vec::new();
        }
        let payload = nutzung_payload(nachricht, delta);
        if let Some(nachricht) = self.nachrichten.get_mut(id) {
            nachricht.gesendet = true;
        }
        vec![payload]
    }
}

fn entscheidung(
    mapper: &ClaudeMapper,
    ergebnis: &Abschlussergebnis,
) -> (LaufEndStatus, Wert<String>) {
    let code = match vorentscheidung(ergebnis) {
        Vorentscheid::Fest(status, detail) => return (status, detail),
        Vorentscheid::Weiter(code) => code,
    };
    if mapper.saw_rejected && (mapper.result_fehler || !mapper.saw_result || code != Some(0)) {
        (
            LaufEndStatus::RateLimited,
            terminal_detail(mapper, ergebnis),
        )
    } else if mapper.result_fehler {
        (LaufEndStatus::Error, terminal_detail(mapper, ergebnis))
    } else if code == Some(0) && mapper.saw_result {
        (LaufEndStatus::Completed, terminal_detail(mapper, ergebnis))
    } else if code == Some(0) {
        (LaufEndStatus::Error, Wert::Bekannt("no_result".to_owned()))
    } else {
        (LaufEndStatus::Error, terminal_detail(mapper, ergebnis))
    }
}

fn terminal_detail(mapper: &ClaudeMapper, ergebnis: &Abschlussergebnis) -> Wert<String> {
    if let Some(reason) = &mapper.terminal_reason {
        return Wert::Bekannt(reason.clone());
    }
    match crate::gemeinsam::exit_code_aus(ergebnis) {
        Some(code) => match &mapper.stderr_auszug {
            Some(stderr) if code != 0 => Wert::Bekannt(format!("exit code {code}: {stderr}")),
            _ => Wert::Bekannt(format!("exit code {code}")),
        },
        None => mapper
            .stderr_auszug
            .clone()
            .map(Wert::Bekannt)
            .unwrap_or(Wert::Unbekannt),
    }
}

/// Zaehler fuer das `detail` von `run_finished`.
struct DetailZaehler {
    redundante_zeilen: u64,
    system_status_zeilen: u64,
    system_thinking_tokens_zeilen: u64,
    assistant_thinking_bloecke: u64,
    result_zeilen: u64,
    stderr_zeilen: u64,
    stderr_bytes: u64,
}

fn detail_mit_zaehlern(detail: Wert<String>, zaehler: &DetailZaehler) -> Wert<String> {
    let mut teile = Vec::new();
    if zaehler.redundante_zeilen > 0 {
        teile.push(format!("redundant_lines:{}", zaehler.redundante_zeilen));
    }
    if zaehler.system_status_zeilen > 0 {
        teile.push(format!(
            "system_status_lines:{}",
            zaehler.system_status_zeilen
        ));
    }
    if zaehler.system_thinking_tokens_zeilen > 0 {
        teile.push(format!(
            "system_thinking_tokens_lines:{}",
            zaehler.system_thinking_tokens_zeilen
        ));
    }
    if zaehler.assistant_thinking_bloecke > 0 {
        teile.push(format!(
            "assistant_thinking_blocks:{}",
            zaehler.assistant_thinking_bloecke
        ));
    }
    if zaehler.result_zeilen > 0 {
        teile.push(format!("result_lines:{}", zaehler.result_zeilen));
    }
    if zaehler.stderr_zeilen > 0 {
        teile.push(format!("stderr_lines:{}", zaehler.stderr_zeilen));
    }
    if zaehler.stderr_bytes > 0 {
        teile.push(format!("stderr_bytes:{}", zaehler.stderr_bytes));
    }
    detail_anhaengen(detail, &teile)
}

fn nutzung_payload(nachricht: &Nachricht, delta: Option<&Value>) -> Payload {
    let synthetisch = nachricht.model == "<synthetic>";
    match delta {
        Some(roh) => Payload::Usage(Nutzung {
            input_tokens: zaehler(roh, "input_tokens", synthetisch),
            output_tokens: zaehler(roh, "output_tokens", synthetisch),
            cache_read_tokens: zaehler(roh, "cache_read_input_tokens", synthetisch),
            cache_write_tokens: zaehler(roh, "cache_creation_input_tokens", synthetisch),
            reasoning_tokens: reasoning(roh),
            cost_micro_usd: Wert::Unbekannt,
            models: vec![nachricht.model.clone()],
            provider: "anthropic".to_owned(),
            provider_request_id: Wert::Bekannt(nachricht.id.clone()),
            raw: roh.clone(),
            duration_ms: None,
        }),
        None => {
            let start = &nachricht.start_roh;
            Payload::Usage(Nutzung {
                input_tokens: zaehler(start, "input_tokens", synthetisch),
                output_tokens: if synthetisch {
                    zaehler(start, "output_tokens", true)
                } else {
                    Wert::Unbekannt
                },
                cache_read_tokens: zaehler(start, "cache_read_input_tokens", synthetisch),
                cache_write_tokens: zaehler(start, "cache_creation_input_tokens", synthetisch),
                reasoning_tokens: Wert::Unbekannt,
                cost_micro_usd: Wert::Unbekannt,
                models: vec![nachricht.model.clone()],
                provider: "anthropic".to_owned(),
                provider_request_id: Wert::Bekannt(nachricht.id.clone()),
                raw: start.clone(),
                duration_ms: None,
            })
        }
    }
}

fn zaehler(roh: &Value, feld: &str, synthetisch: bool) -> Wert<u64> {
    match roh.get(feld).and_then(Value::as_u64) {
        Some(wert) => Wert::Bekannt(wert),
        None if synthetisch => Wert::Bekannt(0),
        None => Wert::Unbekannt,
    }
}

fn reasoning(roh: &Value) -> Wert<u64> {
    roh.get("output_tokens_details")
        .and_then(|details| details.get("thinking_tokens"))
        .and_then(Value::as_u64)
        .map(Wert::Bekannt)
        .unwrap_or(Wert::Unbekannt)
}

fn promille(anteil: f64) -> Option<u64> {
    if anteil.is_finite() && anteil >= 0.0 {
        Some((anteil * 1000.0).round() as u64)
    } else {
        None
    }
}

fn mikro_usd(betrag: f64) -> Wert<u64> {
    if !betrag.is_finite() || betrag < 0.0 {
        return Wert::Unbekannt;
    }
    let produkt = betrag * 1_000_000.0;
    if !produkt.is_finite() {
        return Wert::Unbekannt;
    }
    let gerundet = produkt.round();
    if gerundet < 0.0 || gerundet > u64::MAX as f64 {
        return Wert::Unbekannt;
    }
    Wert::Bekannt(gerundet as u64)
}

fn unbekannt(reason: &str, raw_line: &str) -> Payload {
    gemeinsam_unbekannt(BACKEND, reason, raw_line)
}

/// Prueft den Payload ueber einen synthetischen Umschlag; ein Verstoss wird
/// zu `unknown`, damit keine Zeile verloren geht.
fn geprueft(payload: Payload, line: &str) -> Payload {
    gemeinsam_geprueft(BACKEND, payload, line)
}

#[cfg(target_os = "linux")]
impl crate::gemeinsam::StromAbbilder for ClaudeMapper {
    fn zeile(&mut self, line: &str) -> Vec<Payload> {
        ClaudeMapper::zeile(self, line)
    }

    fn stderr_zeile(&mut self, bytes: usize) {
        ClaudeMapper::stderr_zeile(self, bytes);
    }

    fn stderr_text(&mut self, text: &str) {
        crate::gemeinsam::merke_stderr_auszug(&mut self.stderr_auszug, text);
    }

    fn zeile_zu_lang(&self, raw_line: &str) -> Payload {
        ClaudeMapper::zeile_zu_lang(self, raw_line)
    }

    fn abschluss(&mut self, ergebnis: &Abschlussergebnis) -> (LaufBeendet, Vec<Payload>) {
        ClaudeMapper::abschluss(self, ergebnis)
    }

    fn live_aktionen(&mut self) -> Vec<crate::gemeinsam::LiveAktion> {
        std::mem::take(&mut self.live_aktionen)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod live_tests {
    use super::ClaudeMapper;
    use crate::gemeinsam::LiveAktion;
    use crate::typen::{Abschlussergebnis, Beendigung, Grund};
    use kalnor_protokoll::Payload;
    use serde_json::json;

    fn ergebnis(grund: Grund) -> Abschlussergebnis {
        Abschlussergebnis {
            beendigung: Some(Beendigung::ExitCode(0)),
            grund,
            ausgabe_vollstaendig: true,
            ausgabe_detail: None,
            dauer_ms: 0,
            ueberlebende: Vec::new(),
            ziel_blockiert: false,
            aufraeum_fehler: None,
            cgroup_entfernt: true,
            rest_nach_wurzel: Vec::new(),
            nachlauf_ms: 0,
            cgroup_kill: false,
        }
    }

    fn strom(m: &mut ClaudeMapper, event: serde_json::Value) {
        let zeile = json!({"type": "stream_event", "event": event}).to_string();
        let _ = m.zeile(&zeile);
    }

    fn texte(aktionen: &[LiveAktion]) -> String {
        aktionen
            .iter()
            .filter_map(|a| match a {
                LiveAktion::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn text_deltas_gehen_gefiltert_in_die_live_datei_thinking_nie() {
        let mut m = ClaudeMapper::neu();
        strom(
            &mut m,
            json!({"type":"message_start","message":{"id":"msg_1","model":"m","usage":{}}}),
        );
        strom(
            &mut m,
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"geheim"}}),
        );
        strom(
            &mut m,
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hallo "}}),
        );
        strom(
            &mut m,
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Welt"}}),
        );
        strom(&mut m, json!({"type":"message_stop"}));
        let aktionen = m.live_aktionen.clone();
        assert_eq!(aktionen.first(), Some(&LiveAktion::Start));
        assert_eq!(aktionen.last(), Some(&LiveAktion::Ende("fertig")));
        assert_eq!(texte(&aktionen), "Hallo Welt");
        assert!(!texte(&aktionen).contains("geheim"));
    }

    #[test]
    fn schluessel_ueber_chunkgrenzen_erscheint_nie_live() {
        let mut m = ClaudeMapper::neu();
        strom(
            &mut m,
            json!({"type":"message_start","message":{"id":"msg_1","model":"m","usage":{}}}),
        );
        for stueck in [
            "Key: sk-ant-api03-",
            "abcdefghij",
            "klmnopqrstuvwxyz0123456789 fertig",
        ] {
            strom(
                &mut m,
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":stueck}}),
            );
        }
        strom(&mut m, json!({"type":"message_stop"}));
        let live = texte(&m.live_aktionen);
        assert!(!live.contains("abcdefghij"), "{live}");
        assert!(live.contains("fertig"), "{live}");
    }

    #[test]
    fn abbruch_vor_dem_fertigen_text_liefert_partial_und_ende_abbruch() {
        let mut m = ClaudeMapper::neu();
        strom(
            &mut m,
            json!({"type":"message_start","message":{"id":"msg_1","model":"m","usage":{}}}),
        );
        strom(
            &mut m,
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"halber Satz"}}),
        );
        let (beendet, offene) = m.abschluss(&ergebnis(Grund::Abgebrochen));
        assert_eq!(
            beendet.status,
            kalnor_protokoll::ereignis::LaufEndStatus::Killed
        );
        assert!(matches!(&offene[0], Payload::AssistantText(t)
            if t.text == "halber Satz" && t.partial == Some(true)));
        assert_eq!(m.live_aktionen.last(), Some(&LiveAktion::Ende("abbruch")));
    }

    #[test]
    fn fertiger_text_im_ledger_erzeugt_kein_partial() {
        let mut m = ClaudeMapper::neu();
        strom(
            &mut m,
            json!({"type":"message_start","message":{"id":"msg_1","model":"m","usage":{}}}),
        );
        strom(
            &mut m,
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ganz"}}),
        );
        let _ = m.zeile(
            &json!({"type":"assistant","message":{"id":"msg_1","model":"m",
            "content":[{"type":"text","text":"ganz"}]}})
            .to_string(),
        );
        let (_, offene) = m.abschluss(&ergebnis(Grund::Abgebrochen));
        assert!(
            !offene
                .iter()
                .any(|p| matches!(p, Payload::AssistantText(_)))
        );
    }
}
