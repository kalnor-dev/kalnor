//! Mapper fuer den Antigravity-CLI-Strom (`agy --output-format stream-json`).
//!
//! Reine Abbildung von Rohzeilen auf schema-gueltige Payloads. Unbekannte
//! Ereignisse oder JSON-Strukturen werden als `unknown` bewahrt; der
//! byte-genaue Rohstrom bleibt verlustfrei.

use std::collections::{BTreeMap, HashSet};

use serde_json::{Map, Value};

use kalnor_protocol::wert::Wert;
use kalnor_protocol::{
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

const BACKEND: &str = "agy";
const FEHLERTEXT_MAX: usize = 200;

/// Ordnet dem Modellnamen den zugrunde liegenden Anbieter zu.
#[must_use]
pub fn provider_fuer_modell(modell: &str) -> &'static str {
    let klein = modell.trim().to_ascii_lowercase();
    if klein.starts_with("claude-") {
        "anthropic"
    } else if klein.starts_with("gpt-") {
        "openai"
    } else {
        "google"
    }
}

/// Zustandsbehafteter Mapper eines `agy`-`stream-json`-Stroms.
#[derive(Debug)]
pub struct AgyMapper {
    modell: Wert<String>,
    cwd: Wert<String>,
    conversation_id: Option<String>,
    saw_result: bool,
    result_fehler: bool,
    limit_erreicht: bool,
    finished_reason: Option<String>,
    fehlertext: Option<String>,
    text_puffer: BTreeMap<u64, String>,
    aktueller_text_schritt: Option<u64>,
    hat_text_gesendet: bool,
    step_usage_gesendet: bool,
    seen_tool_calls: HashSet<String>,
    seen_tool_results: HashSet<String>,
    broker_aufrufe: HashSet<String>,
    redundante_zeilen: u64,
    result_zeilen: u64,
    stderr_zeilen: u64,
    stderr_bytes: u64,
    stderr_auszug: Option<String>,
    gateway: Option<crate::gateway::GatewayEintrag>,
    workcopy_id: Option<String>,
    effort: Option<String>,
}

impl Default for AgyMapper {
    fn default() -> Self {
        Self::neu(Wert::Unbekannt, Wert::Unbekannt)
    }
}

impl AgyMapper {
    /// Baut einen frischen Mapper mit optional vorgegebenem Modell und Arbeitsverzeichnis.
    #[must_use]
    pub fn neu(modell: Wert<String>, cwd: Wert<String>) -> Self {
        Self {
            modell,
            cwd,
            conversation_id: None,
            saw_result: false,
            result_fehler: false,
            limit_erreicht: false,
            finished_reason: None,
            fehlertext: None,
            text_puffer: BTreeMap::new(),
            aktueller_text_schritt: None,
            hat_text_gesendet: false,
            step_usage_gesendet: false,
            seen_tool_calls: HashSet::new(),
            seen_tool_results: HashSet::new(),
            broker_aufrufe: HashSet::new(),
            redundante_zeilen: 0,
            result_zeilen: 0,
            stderr_zeilen: 0,
            stderr_bytes: 0,
            stderr_auszug: None,
            gateway: None,
            workcopy_id: None,
            effort: None,
        }
    }

    /// Setzt den Effort, den `run_started` traegt.
    #[must_use]
    pub fn mit_effort(mut self, effort: Option<String>) -> Self {
        self.effort = effort;
        self
    }

    /// Setzt die Arbeitskopie-ID, die `run_started` traegt (Kettenschritt).
    #[must_use]
    pub fn mit_workcopy(mut self, workcopy_id: Option<String>) -> Self {
        self.workcopy_id = workcopy_id;
        self
    }

    /// Mit Gateway: `run_started` nennt die Werkzeugauswahl des Laufs.
    #[must_use]
    pub fn mit_gateway(mut self, gateway: Option<crate::gateway::GatewayEintrag>) -> Self {
        self.gateway = gateway;
        self
    }

    /// Bildet eine Rohzeile auf Ereignisse ab.
    pub fn zeile(&mut self, line: &str) -> Vec<Payload> {
        let parsed = match serde_json::from_str::<Value>(line) {
            Ok(wert) => wert,
            Err(_) => return vec![unbekannt("non_json", line)],
        };
        let Some(objekt) = parsed.as_object() else {
            return vec![unbekannt("non_object", line)];
        };
        match objekt.get("event").and_then(Value::as_str) {
            Some("init") => self.init(objekt, line),
            Some("step_update") => self.step_update(objekt, line),
            Some("result") => self.result(objekt, line),
            Some(anderes) => vec![unbekannt(&format!("event:{anderes}"), line)],
            None => vec![unbekannt("event:fehlt", line)],
        }
    }

    /// Anzahl der als bekannt-redundant gezaehlten Zeilen.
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

    /// Zaehlt eine stderr-Zeile; sie erzeugt keine Ereignisse.
    pub fn stderr_zeile(&mut self, bytes: usize) {
        self.stderr_zeilen += 1;
        self.stderr_bytes += bytes as u64;
    }

    /// Nimmt eine stderr-Zeile zur Fehlerdiagnose auf (max. 300 Bytes, bereinigt).
    pub fn stderr_text(&mut self, text: &str) {
        crate::gemeinsam::merke_stderr_auszug(&mut self.stderr_auszug, text);
    }

    /// Bildet eine verworfene, zu lange Rohzeile auf ein `unknown`-Ereignis ab.
    #[must_use]
    pub fn zeile_zu_lang(&self, raw_line: &str) -> Payload {
        unbekannt("zeile_zu_lang", raw_line)
    }

    /// Flusht gepufferte Text-Deltas als `AssistantText`.
    pub fn finalisieren(&mut self) -> Vec<Payload> {
        let schritte: Vec<u64> = self.text_puffer.keys().copied().collect();
        let mut ausgabe = Vec::new();
        for schritt in schritte {
            if let Some(text) = self.text_puffer.remove(&schritt)
                && !text.is_empty()
            {
                self.hat_text_gesendet = true;
                ausgabe.push(Payload::AssistantText(AssistentText {
                    text,
                    partial: None,
                }));
            }
        }
        self.aktueller_text_schritt = None;
        ausgabe
    }

    /// Baut `run_finished` aus dem Supervisor-Ergebnis und dem gesehenen Strom.
    pub fn abschluss(&mut self, ergebnis: &Abschlussergebnis) -> (LaufBeendet, Vec<Payload>) {
        let offene = self.finalisieren();
        let (status, detail) = self.entscheidung(ergebnis);
        let mut teile = Vec::new();
        if self.redundante_zeilen > 0 {
            teile.push(format!("redundant_lines:{}", self.redundante_zeilen));
        }
        if self.result_zeilen > 0 {
            teile.push(format!("result_lines:{}", self.result_zeilen));
        }
        if self.stderr_zeilen > 0 {
            teile.push(format!("stderr_lines:{}", self.stderr_zeilen));
        }
        if self.stderr_bytes > 0 {
            teile.push(format!("stderr_bytes:{}", self.stderr_bytes));
        }
        let detail = detail_anhaengen(detail, &teile);
        let (exit_code, signal) = exit_und_signal(ergebnis, status);
        let failure = self.fehlerursache(status);
        (
            LaufBeendet {
                status,
                exit_code,
                signal,
                detail,
                reported_cost_micro_usd: None,
                failure,
            },
            offene,
        )
    }

    fn init(&mut self, objekt: &Map<String, Value>, line: &str) -> Vec<Payload> {
        let Some(init) = objekt.get("init").and_then(Value::as_object) else {
            return vec![unbekannt("init:no_init", line)];
        };
        let session_id = text_wert(objekt.get("conversation_id"));
        if let Wert::Bekannt(id) = &session_id {
            self.conversation_id = Some(id.clone());
        }
        let model = match text_wert(init.get("model")) {
            Wert::Bekannt(m) => {
                self.modell = Wert::Bekannt(m.clone());
                Wert::Bekannt(m)
            }
            Wert::Unbekannt => self.modell.clone(),
        };
        let cwd = match text_wert(init.get("cwd")) {
            Wert::Bekannt(c) => {
                self.cwd = Wert::Bekannt(c.clone());
                Wert::Bekannt(c)
            }
            Wert::Unbekannt => self.cwd.clone(),
        };
        vec![geprueft(
            Payload::RunStarted(LaufGestartet {
                backend: BACKEND.to_owned(),
                session_id,
                model,
                cwd,
                server: None,
                server_kind: None,
                reasoning: None,
                mcp: self.gateway.as_ref().map(|g| g.mcp.clone()),
                mcp_write: self.gateway.as_ref().map(|g| g.mcp_write.clone()),
                allow_risk: self.gateway.as_ref().map(|g| g.allow_risk),
                skills: self.gateway.as_ref().map(|g| g.skills_wert()),
                workcopy_id: self.workcopy_id.clone(),
                effort: self.effort.clone(),
            }),
            line,
        )]
    }

    fn step_update(&mut self, objekt: &Map<String, Value>, line: &str) -> Vec<Payload> {
        let Some(step) = objekt.get("step_update").and_then(Value::as_object) else {
            return vec![unbekannt("step_update:no_body", line)];
        };
        let step_index = step.get("step_index").and_then(Value::as_u64).unwrap_or(0);
        let state = step.get("state").and_then(Value::as_str).unwrap_or("");
        let ist_fertig = matches!(state, "DONE" | "COMPLETED" | "FINISHED");

        let mut ausgabe = Vec::new();

        if let Some(prev) = self.aktueller_text_schritt
            && prev != step_index
            && let Some(text) = self.text_puffer.remove(&prev)
            && !text.is_empty()
        {
            self.hat_text_gesendet = true;
            ausgabe.push(geprueft(
                Payload::AssistantText(AssistentText {
                    text,
                    partial: None,
                }),
                line,
            ));
        }

        if let Some(delta) = step.get("text_delta").and_then(Value::as_str)
            && !delta.is_empty()
        {
            self.aktueller_text_schritt = Some(step_index);
            self.text_puffer
                .entry(step_index)
                .or_default()
                .push_str(delta);
        }

        if ist_fertig
            && let Some(text) = self.text_puffer.remove(&step_index)
            && !text.is_empty()
        {
            self.hat_text_gesendet = true;
            ausgabe.push(geprueft(
                Payload::AssistantText(AssistentText {
                    text,
                    partial: None,
                }),
                line,
            ));
        }

        if let Some(call) = step.get("tool_call").and_then(Value::as_object)
            && let Some(payload) = self.map_tool_call(call, step_index, line)
        {
            ausgabe.push(payload);
        }

        if let Some(res) = step.get("tool_result").and_then(Value::as_object)
            && let Some(payload) = self.map_tool_result(res, step_index, line)
        {
            ausgabe.push(payload);
        }

        if let Some(tool_info) = step.get("tool_info").and_then(Value::as_object) {
            ausgabe.extend(self.map_tool_info(tool_info, step, step_index, ist_fertig, line));
        }

        if let Some(sub_info) = step.get("subagent_info").and_then(Value::as_object) {
            ausgabe.extend(self.map_subagent_info(sub_info, step, step_index, ist_fertig, line));
        }

        if let Some(usage) = step.get("usage").and_then(Value::as_object) {
            let duration_ms = step
                .get("duration_seconds")
                .and_then(Value::as_f64)
                .and_then(sekunden_zu_ms)
                .map(Wert::Bekannt);
            let schritt_modell = step
                .get("model")
                .or_else(|| usage.get("model"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let req_id = self
                .conversation_id
                .as_deref()
                .map(|id| Wert::Bekannt(format!("{id}:step:{step_index}")))
                .unwrap_or(Wert::Unbekannt);
            self.step_usage_gesendet = true;
            ausgabe.push(geprueft(
                self.baue_nutzung(usage, schritt_modell, req_id, duration_ms),
                line,
            ));
        }

        if ausgabe.is_empty() {
            self.redundante_zeilen += 1;
        }
        ausgabe
    }

    fn map_tool_call(
        &mut self,
        call: &Map<String, Value>,
        step_index: u64,
        line: &str,
    ) -> Option<Payload> {
        let call_id = call
            .get("call_id")
            .or_else(|| call.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("agy-step-{step_index}"));
        let name = call
            .get("name")
            .or_else(|| call.get("tool_name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)?;
        let input = extrahiere_tool_input(call);
        self.baue_tool_call_payload(call_id, name, input, line)
    }

    fn baue_tool_call_payload(
        &mut self,
        call_id: String,
        name: String,
        input: Value,
        line: &str,
    ) -> Option<Payload> {
        if self.ist_broker_aufruf(&name, &input) {
            self.broker_aufrufe.insert(call_id);
            return None;
        }
        if !self.seen_tool_calls.insert(call_id.clone()) {
            return None;
        }
        Some(geprueft(
            Payload::ToolCall(WerkzeugAufruf {
                call_id,
                name,
                input,
            }),
            line,
        ))
    }

    fn map_tool_info(
        &mut self,
        info: &Map<String, Value>,
        step: &Map<String, Value>,
        step_index: u64,
        ist_fertig: bool,
        line: &str,
    ) -> Vec<Payload> {
        let mut ausgabe = Vec::new();
        let call_id = info
            .get("call_id")
            .or_else(|| info.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("agy-step-{step_index}"));
        let name = info
            .get("name")
            .or_else(|| step.get("tool_name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if let Some(name) = name {
            let input = extrahiere_tool_input(info);
            if let Some(payload) = self.baue_tool_call_payload(call_id.clone(), name, input, line) {
                ausgabe.push(payload);
            }
        }

        let hat_output = info.get("output").is_some();
        let fehler_wert = info.get("error");
        let hat_error = fehler_wert.is_some();
        if (ist_fertig || hat_output || hat_error)
            && !self.broker_aufrufe.remove(&call_id)
            && self.seen_tool_results.insert(call_id.clone())
        {
            let fehler_text = fehler_wert.and_then(formatiere_tool_error);
            let output_roh = match info.get("output") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => String::new(),
                Some(anderes) => anderes.to_string(),
            };
            let output = if output_roh.is_empty() {
                fehler_text.clone().unwrap_or_default()
            } else {
                output_roh
            };
            let is_error = if let Some(Value::Bool(b)) = info.get("is_error") {
                Wert::Bekannt(*b)
            } else if fehler_text.is_some() || matches!(fehler_wert, Some(Value::Bool(true))) {
                Wert::Bekannt(true)
            } else if ist_fertig || matches!(fehler_wert, Some(Value::Bool(false))) {
                Wert::Bekannt(false)
            } else {
                Wert::Unbekannt
            };
            let exit_code = info
                .get("exit_code")
                .and_then(Value::as_i64)
                .map(Wert::Bekannt)
                .unwrap_or(Wert::Unbekannt);
            ausgabe.push(geprueft(
                Payload::ToolResult(WerkzeugErgebnis {
                    call_id,
                    output,
                    is_error,
                    exit_code,
                    images: Vec::new(),
                }),
                line,
            ));
        }

        ausgabe
    }

    fn map_subagent_info(
        &mut self,
        sub_info: &Map<String, Value>,
        step: &Map<String, Value>,
        step_index: u64,
        ist_fertig: bool,
        line: &str,
    ) -> Vec<Payload> {
        let mut ausgabe = Vec::new();
        let call_id = format!("agy-subagent-{step_index}");
        let name = step
            .get("tool_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("subagent_info")
            .to_owned();

        if self.seen_tool_calls.insert(call_id.clone()) {
            ausgabe.push(geprueft(
                Payload::ToolCall(WerkzeugAufruf {
                    call_id: call_id.clone(),
                    name,
                    input: Value::Object(sub_info.clone()),
                }),
                line,
            ));
        }

        if ist_fertig && self.seen_tool_results.insert(call_id.clone()) {
            let output = formatiere_subagenten(sub_info.get("subagents"));
            ausgabe.push(geprueft(
                Payload::ToolResult(WerkzeugErgebnis {
                    call_id,
                    output,
                    is_error: Wert::Bekannt(false),
                    exit_code: Wert::Unbekannt,
                    images: Vec::new(),
                }),
                line,
            ));
        }

        ausgabe
    }

    fn map_tool_result(
        &mut self,
        res: &Map<String, Value>,
        step_index: u64,
        line: &str,
    ) -> Option<Payload> {
        let call_id = res
            .get("call_id")
            .or_else(|| res.get("tool_call_id"))
            .or_else(|| res.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("agy-step-{step_index}"));
        if self.broker_aufrufe.remove(&call_id) {
            return None;
        }
        if !self.seen_tool_results.insert(call_id.clone()) {
            return None;
        }
        let output = match res
            .get("output")
            .or_else(|| res.get("content"))
            .or_else(|| res.get("result"))
        {
            Some(Value::String(s)) => s.clone(),
            Some(anderes) => anderes.to_string(),
            None => String::new(),
        };
        let is_error = match res.get("is_error") {
            Some(Value::Bool(b)) => Wert::Bekannt(*b),
            _ => match res.get("error") {
                Some(Value::Bool(b)) => Wert::Bekannt(*b),
                Some(Value::String(s)) if !s.is_empty() => Wert::Bekannt(true),
                _ => Wert::Unbekannt,
            },
        };
        let exit_code = res
            .get("exit_code")
            .and_then(Value::as_i64)
            .map(Wert::Bekannt)
            .unwrap_or(Wert::Unbekannt);
        Some(geprueft(
            Payload::ToolResult(WerkzeugErgebnis {
                call_id,
                output,
                is_error,
                exit_code,
                images: Vec::new(),
            }),
            line,
        ))
    }

    fn ist_broker_aufruf(&self, name: &str, input: &Value) -> bool {
        if name.starts_with(crate::gateway::GATEWAY_PRAEFIX) {
            return true;
        }
        if name == "call_mcp_tool" && self.gateway.is_some() {
            let server = input
                .get("ServerName")
                .or_else(|| input.get("server_name"))
                .or_else(|| input.get("server"))
                .and_then(Value::as_str);
            return server == Some(crate::gateway::GATEWAY_SERVER);
        }
        false
    }

    fn result(&mut self, objekt: &Map<String, Value>, line: &str) -> Vec<Payload> {
        let Some(res) = objekt.get("result").and_then(Value::as_object) else {
            return vec![unbekannt("result:no_body", line)];
        };
        self.saw_result = true;
        self.result_zeilen += 1;

        let mut ausgabe = self.finalisieren();

        if !self.hat_text_gesendet
            && let Some(text) = res.get("response").and_then(Value::as_str)
            && !text.is_empty()
        {
            self.hat_text_gesendet = true;
            ausgabe.push(geprueft(
                Payload::AssistantText(AssistentText {
                    text: text.to_owned(),
                    partial: None,
                }),
                line,
            ));
        }

        let status_str = res.get("status").and_then(Value::as_str).unwrap_or("");
        let erfolg = status_str.eq_ignore_ascii_case("SUCCESS");
        if !erfolg {
            self.result_fehler = true;
            let grund = res
                .get("finished_reason")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            if let Some(g) = grund {
                self.finished_reason = Some(g.to_owned());
            }
            let err_text = res
                .get("error")
                .and_then(formatiere_tool_error)
                .or_else(|| {
                    res.get("error_message")
                        .or_else(|| res.get("message"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                });
            if let Some(ref t) = err_text {
                self.fehlertext = Some(kuerzen(t, FEHLERTEXT_MAX));
            }
            if ist_rate_limit(grund, err_text.as_deref()) {
                self.limit_erreicht = true;
                let resets_at = res
                    .get("resets_at")
                    .and_then(Value::as_u64)
                    .map(Wert::Bekannt)
                    .unwrap_or(Wert::Unbekannt);
                ausgabe.push(geprueft(
                    Payload::RateLimit(Ratenlimit {
                        status: RatenlimitStatus::Rejected,
                        window: Wert::Unbekannt,
                        utilization: Wert::Unbekannt,
                        resets_at,
                    }),
                    line,
                ));
            }
        }

        if !self.step_usage_gesendet
            && let Some(usage) = res.get("usage").and_then(Value::as_object)
            && (erfolg || hat_tokens(usage))
        {
            let duration_ms = res
                .get("duration_seconds")
                .and_then(Value::as_f64)
                .and_then(sekunden_zu_ms)
                .map(Wert::Bekannt);
            let req_id = self
                .conversation_id
                .as_deref()
                .map(|id| Wert::Bekannt(format!("{id}:result")))
                .unwrap_or(Wert::Unbekannt);
            ausgabe.push(geprueft(
                self.baue_nutzung(usage, None, req_id, duration_ms),
                line,
            ));
        }

        ausgabe
    }

    fn baue_nutzung(
        &self,
        usage: &Map<String, Value>,
        schritt_modell: Option<&str>,
        provider_request_id: Wert<String>,
        duration_ms: Option<Wert<u64>>,
    ) -> Payload {
        let modell_name = match schritt_modell {
            Some(m) if !m.is_empty() => m.to_owned(),
            _ => match &self.modell {
                Wert::Bekannt(m) if !m.is_empty() => m.clone(),
                _ => "unknown".to_owned(),
            },
        };
        let provider = provider_fuer_modell(&modell_name).to_owned();
        let zahl = |feld: &str| {
            usage
                .get(feld)
                .and_then(Value::as_u64)
                .map(Wert::Bekannt)
                .unwrap_or(Wert::Unbekannt)
        };
        let input_tokens = zahl("input_tokens");
        let output_tokens = zahl("output_tokens");
        let cache_feld = |keys: &[&str]| -> Wert<u64> {
            for key in keys {
                if let Some(val) = usage.get(*key) {
                    return val.as_u64().map(Wert::Bekannt).unwrap_or(Wert::Unbekannt);
                }
            }
            if matches!(input_tokens, Wert::Bekannt(_)) {
                Wert::Bekannt(0)
            } else {
                Wert::Unbekannt
            }
        };
        let cache_read = cache_feld(&["cache_read_tokens", "cache_read_input_tokens"]);
        let cache_write = cache_feld(&["cache_write_tokens", "cache_creation_input_tokens"]);
        let reasoning = match zahl("thinking_tokens") {
            Wert::Bekannt(v) => Wert::Bekannt(v),
            Wert::Unbekannt => zahl("reasoning_tokens"),
        };
        Payload::Usage(Nutzung {
            input_tokens,
            output_tokens,
            cache_read_tokens: cache_read,
            cache_write_tokens: cache_write,
            reasoning_tokens: reasoning,
            cost_micro_usd: Wert::Unbekannt,
            models: vec![modell_name],
            provider,
            provider_request_id,
            raw: Value::Object(usage.clone()),
            duration_ms,
        })
    }

    fn entscheidung(&self, ergebnis: &Abschlussergebnis) -> (LaufEndStatus, Wert<String>) {
        let code = match vorentscheidung(ergebnis) {
            Vorentscheid::Fest(status, detail) => return (status, detail),
            Vorentscheid::Weiter(code) => code,
        };
        if self.limit_erreicht {
            (LaufEndStatus::RateLimited, self.fehler_detail(ergebnis))
        } else if self.result_fehler {
            (LaufEndStatus::Error, self.fehler_detail(ergebnis))
        } else if code == Some(0) && self.saw_result {
            (
                LaufEndStatus::Completed,
                self.fehler_detail_optional(ergebnis),
            )
        } else if code == Some(0) {
            (LaufEndStatus::Error, Wert::Bekannt("no_result".to_owned()))
        } else {
            (LaufEndStatus::Error, self.fehler_detail(ergebnis))
        }
    }

    fn fehler_detail(&self, ergebnis: &Abschlussergebnis) -> Wert<String> {
        let spezifischer_grund = self
            .finished_reason
            .as_deref()
            .filter(|r| !r.eq_ignore_ascii_case("error"));
        if let Some(reason) = spezifischer_grund {
            if let Some(text) = &self.fehlertext {
                return Wert::Bekannt(format!("{reason}: {text}"));
            }
            return Wert::Bekannt(reason.to_owned());
        }
        if let Some(text) = &self.fehlertext {
            return Wert::Bekannt(text.clone());
        }
        if let Some(stderr) = &self.stderr_auszug {
            return match crate::gemeinsam::exit_code_aus(ergebnis) {
                Some(code) => Wert::Bekannt(format!("exit code {code}: {stderr}")),
                None => Wert::Bekannt(stderr.clone()),
            };
        }
        if let Some(reason) = &self.finished_reason {
            return Wert::Bekannt(reason.clone());
        }
        match crate::gemeinsam::exit_code_aus(ergebnis) {
            Some(code) => Wert::Bekannt(format!("exit code {code}")),
            None => Wert::Unbekannt,
        }
    }

    fn fehler_detail_optional(&self, ergebnis: &Abschlussergebnis) -> Wert<String> {
        if let Some(reason) = &self.finished_reason {
            return Wert::Bekannt(reason.clone());
        }
        match crate::gemeinsam::exit_code_aus(ergebnis) {
            Some(code) => Wert::Bekannt(format!("exit code {code}")),
            None => Wert::Unbekannt,
        }
    }

    fn fehlerursache(&self, status: LaufEndStatus) -> Option<LaufFehler> {
        let klasse = match status {
            LaufEndStatus::RateLimited => FehlerKlasse::QuotaWindow,
            LaufEndStatus::Error => self
                .fehlertext
                .as_deref()
                .and_then(crate::gemeinsam::klassifiziere_fehlertext)
                .or_else(|| {
                    self.stderr_auszug
                        .as_deref()
                        .and_then(crate::gemeinsam::klassifiziere_fehlertext)
                })
                .unwrap_or(FehlerKlasse::Other),
            _ => return None,
        };
        let mut ursache = LaufFehler::neu(klasse, BACKEND);
        ursache.model = self.modell.clone();
        if let Some(reason) = &self.finished_reason {
            ursache.code = LaufFehler::code_bereinigt(Some(reason));
        }
        Some(ursache)
    }
}

fn extrahiere_tool_input(call: &Map<String, Value>) -> Value {
    match call
        .get("parameters")
        .or_else(|| call.get("input"))
        .or_else(|| call.get("arguments"))
        .or_else(|| call.get("args"))
    {
        Some(Value::String(raw)) => {
            serde_json::from_str::<Value>(raw).unwrap_or_else(|_| Value::String(raw.clone()))
        }
        Some(wert) => wert.clone(),
        None => Value::Null,
    }
}

fn formatiere_tool_error(wert: &Value) -> Option<String> {
    match wert {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Object(obj) => {
            let typ = obj
                .get("type")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let msg = obj
                .get("message")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            match (typ, msg) {
                (Some(t), Some(m)) => Some(format!("{t}: {m}")),
                (None, Some(m)) => Some(m.to_owned()),
                (Some(t), None) => Some(t.to_owned()),
                (None, None) => Some(wert.to_string()),
            }
        }
        _ => None,
    }
}

fn formatiere_subagenten(wert: Option<&Value>) -> String {
    let Some(liste) = wert.and_then(Value::as_array) else {
        return String::new();
    };
    let mut zeilen = Vec::with_capacity(liste.len());
    for eintrag in liste {
        let Some(obj) = eintrag.as_object() else {
            continue;
        };
        let rolle = obj
            .get("role")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Subagent");
        let typ = obj
            .get("type_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let conv = obj
            .get("conversation_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let workspaces = obj
            .get("workspace_uris")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|s| !s.is_empty());
        let mut kopf = match typ {
            Some(t) => format!("{rolle} ({t})"),
            None => rolle.to_owned(),
        };
        if let Some(id) = conv {
            kopf.push_str(&format!(" · {id}"));
        }
        if let Some(ws) = workspaces {
            kopf.push_str(&format!(" · {ws}"));
        }
        zeilen.push(kopf);
    }
    zeilen.join("\n")
}

fn hat_tokens(usage: &Map<String, Value>) -> bool {
    [
        "input_tokens",
        "output_tokens",
        "thinking_tokens",
        "total_tokens",
    ]
    .iter()
    .any(|k| usage.get(*k).and_then(Value::as_u64).unwrap_or(0) > 0)
}

fn ist_rate_limit(grund: Option<&str>, fehler: Option<&str>) -> bool {
    let hat_marker = |s: &str| {
        let k = s.to_ascii_lowercase();
        k.contains("rate_limit")
            || k.contains("rate limit")
            || k.contains("quota")
            || k.contains("resource_exhausted")
            || k.contains("too many requests")
            || k.contains("429")
    };
    grund.is_some_and(hat_marker) || fehler.is_some_and(hat_marker)
}

fn sekunden_zu_ms(sek: f64) -> Option<u64> {
    if sek.is_finite() && sek >= 0.0 {
        let ms = (sek * 1000.0).round();
        if ms >= 0.0 && ms <= u64::MAX as f64 {
            return Some(ms as u64);
        }
    }
    None
}

fn kuerzen(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_owned()
    } else {
        text.chars().take(max).collect()
    }
}

fn unbekannt(reason: &str, raw_line: &str) -> Payload {
    gemeinsam_unbekannt(BACKEND, reason, raw_line)
}

fn geprueft(payload: Payload, line: &str) -> Payload {
    gemeinsam_geprueft(BACKEND, payload, line)
}

#[cfg(target_os = "linux")]
impl crate::gemeinsam::StromAbbilder for AgyMapper {
    fn zeile(&mut self, line: &str) -> Vec<Payload> {
        AgyMapper::zeile(self, line)
    }

    fn stderr_zeile(&mut self, bytes: usize) {
        AgyMapper::stderr_zeile(self, bytes);
    }

    fn stderr_text(&mut self, text: &str) {
        AgyMapper::stderr_text(self, text);
    }

    fn zeile_zu_lang(&self, raw_line: &str) -> Payload {
        AgyMapper::zeile_zu_lang(self, raw_line)
    }

    fn abschluss(&mut self, ergebnis: &Abschlussergebnis) -> (LaufBeendet, Vec<Payload>) {
        AgyMapper::abschluss(self, ergebnis)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use kalnor_protocol::ereignis::{FehlerKlasse, LaufEndStatus, RatenlimitStatus};
    use kalnor_protocol::{Payload, Wert};

    use super::{AgyMapper, provider_fuer_modell};
    use crate::gateway::GatewayEintrag;
    use crate::typen::{Abschlussergebnis, Beendigung, Grund};

    fn abschluss_mit(beendigung: Beendigung) -> Abschlussergebnis {
        Abschlussergebnis {
            grund: Grund::Beendet,
            beendigung: Some(beendigung),
            ausgabe_vollstaendig: true,
            ziel_blockiert: false,
            ausgabe_detail: None,
            dauer_ms: 0,
            ueberlebende: Vec::new(),
            aufraeum_fehler: None,
            cgroup_entfernt: true,
            rest_nach_wurzel: Vec::new(),
            nachlauf_ms: 0,
            cgroup_kill: false,
        }
    }

    fn abschluss_ok() -> Abschlussergebnis {
        abschluss_mit(Beendigung::ExitCode(0))
    }

    #[test]
    fn provider_wird_nach_modellpraefix_aufgeloest() {
        assert_eq!(provider_fuer_modell("claude-sonnet-4-6"), "anthropic");
        assert_eq!(provider_fuer_modell("gpt-5.3"), "openai");
        assert_eq!(provider_fuer_modell("gemini-3-pro"), "google");
        assert_eq!(provider_fuer_modell("unknown"), "google");
    }

    #[test]
    fn bildet_echten_agy_strom_mit_init_delta_usage_und_result_ab() {
        let mut mapper = AgyMapper::neu(
            Wert::Bekannt("claude-sonnet-4-6".to_owned()),
            Wert::Unbekannt,
        );

        let init = r#"{"event":"init","conversation_id":"conv-1","init":{"cwd":"/repo","tools":["view_file"]}}"#;
        let e0 = mapper.zeile(init);
        assert_eq!(e0.len(), 1);
        match &e0[0] {
            Payload::RunStarted(rs) => {
                assert_eq!(rs.backend, "agy");
                assert_eq!(rs.session_id, Wert::Bekannt("conv-1".to_owned()));
                assert_eq!(rs.model, Wert::Bekannt("claude-sonnet-4-6".to_owned()));
                assert_eq!(rs.cwd, Wert::Bekannt("/repo".to_owned()));
            }
            anderes => panic!("unerwartet: {anderes:?}"),
        }

        let user_step = r#"{"event":"step_update","step_update":{"conversation_id":"conv-1","step_index":0,"state":"DONE","step_type":"user_input"}}"#;
        assert!(mapper.zeile(user_step).is_empty());

        let d1 = r#"{"event":"step_update","step_update":{"conversation_id":"conv-1","step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"Hallo "}}"#;
        assert!(mapper.zeile(d1).is_empty());

        let d2 = r#"{"event":"step_update","step_update":{"conversation_id":"conv-1","step_index":1,"state":"DONE","step_type":"agent_response","text_delta":"Welt!","duration_seconds":1.5,"usage":{"input_tokens":100,"output_tokens":20,"thinking_tokens":5,"cache_read_tokens":10,"total_tokens":120}}}"#;
        let e2 = mapper.zeile(d2);
        assert_eq!(e2.len(), 2);
        assert!(matches!(&e2[0], Payload::AssistantText(t) if t.text == "Hallo Welt!"));
        match &e2[1] {
            Payload::Usage(u) => {
                assert_eq!(u.input_tokens, Wert::Bekannt(100));
                assert_eq!(u.output_tokens, Wert::Bekannt(20));
                assert_eq!(u.reasoning_tokens, Wert::Bekannt(5));
                assert_eq!(u.cache_read_tokens, Wert::Bekannt(10));
                assert_eq!(u.provider, "anthropic");
                assert_eq!(u.models, vec!["claude-sonnet-4-6"]);
                assert_eq!(u.duration_ms, Some(Wert::Bekannt(1500)));
            }
            anderes => panic!("unerwartet: {anderes:?}"),
        }

        // `result` mit gleichem Usage darf Usage und Text nicht verdoppeln.
        let res = r#"{"event":"result","result":{"conversation_id":"conv-1","status":"SUCCESS","response":"Hallo Welt!","duration_seconds":1.6,"num_turns":1,"usage":{"input_tokens":100,"output_tokens":20,"thinking_tokens":5,"cache_read_tokens":10,"total_tokens":120}}}"#;
        assert!(mapper.zeile(res).is_empty());

        let (beendet, rest) = mapper.abschluss(&abschluss_ok());
        assert!(rest.is_empty());
        assert_eq!(beendet.status, LaufEndStatus::Completed);
        assert_eq!(beendet.exit_code, Some(0));
    }

    #[test]
    fn dedupliziert_broker_werkzeuge_und_bildet_lokale_werkzeuge_ab() {
        let gw = GatewayEintrag {
            programm: PathBuf::from("/usr/bin/kalnor"),
            socket: PathBuf::from("/run/x/b.sock"),
            mcp: vec!["gridcraft".to_owned()],
            mcp_write: vec![],
            allow_risk: false,
            skills: None,
        };
        let mut mapper = AgyMapper::neu(Wert::Bekannt("gpt-5.3".to_owned()), Wert::Unbekannt)
            .mit_gateway(Some(gw));

        // 1. Broker-Aufruf ueber `mcp__kalnor__*` wird unterdrueckt.
        let broker_call = r#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","tool_call":{"id":"c1","name":"mcp__kalnor__gridcraft_read","input":{"a":1}}}}"#;
        assert!(mapper.zeile(broker_call).is_empty());
        let broker_res = r#"{"event":"step_update","step_update":{"step_index":1,"state":"DONE","tool_result":{"call_id":"c1","output":"ok","is_error":false}}}"#;
        assert!(mapper.zeile(broker_res).is_empty());

        // 2. Broker-Aufruf ueber `call_mcp_tool` an `kalnor` wird ebenfalls unterdrueckt.
        let mcp_call = r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","tool_call":{"id":"c2","name":"call_mcp_tool","input":{"ServerName":"kalnor","ToolName":"read"}}}}"#;
        assert!(mapper.zeile(mcp_call).is_empty());
        let mcp_res = r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","tool_result":{"call_id":"c2","output":"ok","is_error":false}}}"#;
        assert!(mapper.zeile(mcp_res).is_empty());

        // 3. Normales Tool wird genau einmal abgebildet (auch wenn ACTIVE + DONE beide tool_call senden).
        let lokal_a = r#"{"event":"step_update","step_update":{"step_index":3,"state":"ACTIVE","tool_call":{"id":"c3","name":"view_file","input":{"path":"a.rs"}}}}"#;
        let lokal_b = r#"{"event":"step_update","step_update":{"step_index":3,"state":"DONE","tool_call":{"id":"c3","name":"view_file","input":{"path":"a.rs"}},"tool_result":{"call_id":"c3","output":"fn main(){}","is_error":false,"exit_code":0}}}"#;
        let ea = mapper.zeile(lokal_a);
        assert!(
            matches!(&ea[0], Payload::ToolCall(tc) if tc.call_id == "c3" && tc.name == "view_file")
        );
        let eb = mapper.zeile(lokal_b);
        assert_eq!(eb.len(), 1);
        assert!(
            matches!(&eb[0], Payload::ToolResult(tr) if tr.call_id == "c3" && tr.output == "fn main(){}")
        );
    }

    #[test]
    fn bildet_rate_limit_und_unbekannte_zeilen_verlustfrei_ab() {
        let mut mapper = AgyMapper::neu(Wert::Bekannt("gemini-3-pro".to_owned()), Wert::Unbekannt);
        let unk = mapper.zeile("kein json");
        assert!(
            matches!(&unk[0], Payload::Unknown(u) if u.backend == "agy" && u.reason == "non_json")
        );

        let rl = r#"{"event":"result","result":{"conversation_id":"c","status":"ERROR","response":"","error":"429 RESOURCE_EXHAUSTED quota exceeded","finished_reason":"rate_limit","usage":{"input_tokens":0,"output_tokens":0}}}"#;
        let e = mapper.zeile(rl);
        assert!(matches!(
            &e[0],
            Payload::RateLimit(r) if r.status == RatenlimitStatus::Rejected
        ));

        let (beendet, _) = mapper.abschluss(&abschluss_mit(Beendigung::ExitCode(1)));
        assert_eq!(beendet.status, LaufEndStatus::RateLimited);
        assert_eq!(
            beendet.failure.as_ref().map(|f| f.class),
            Some(FehlerKlasse::QuotaWindow)
        );
    }

    #[test]
    fn bildet_reales_tool_info_subagent_info_und_schrittmodell_ab() {
        let gw = GatewayEintrag {
            programm: PathBuf::from("/usr/bin/kalnor"),
            socket: PathBuf::from("/run/x/b.sock"),
            mcp: vec!["gridcraft".to_owned()],
            mcp_write: vec![],
            allow_risk: false,
            skills: None,
        };
        let mut mapper = AgyMapper::neu(
            Wert::Bekannt("gemini-pro-orchestrator-neon".to_owned()),
            Wert::Unbekannt,
        )
        .mit_gateway(Some(gw));

        let init = r#"{"event":"init","conversation_id":"conv-o","init":{"cwd":"/repo","tools":["run_command","exit_plan_mode","update_steps","invoke_subagent"]}}"#;
        assert_eq!(mapper.zeile(init).len(), 1);

        // 1. tool_info: ACTIVE + DONE dedupliziert Call und emittiert genau ein Ergebnis.
        let t_active = r#"{"event":"step_update","step_update":{"conversation_id":"conv-o","step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"echo hi"}}}}"#;
        let t_done = r#"{"event":"step_update","step_update":{"conversation_id":"conv-o","step_index":2,"state":"DONE","step_type":"tool","tool_name":"run_command","model":"gemini-4-neon-medium","duration_seconds":0.25,"tool_info":{"name":"run_command","parameters":{"CommandLine":"echo hi"},"output":"hi\n"},"usage":{"input_tokens":50,"output_tokens":10}}}"#;
        let e1 = mapper.zeile(t_active);
        assert_eq!(e1.len(), 1);
        assert!(matches!(
            &e1[0],
            Payload::ToolCall(tc) if tc.call_id == "agy-step-2" && tc.name == "run_command" && tc.input["CommandLine"] == "echo hi"
        ));
        let e2 = mapper.zeile(t_done);
        assert_eq!(e2.len(), 2);
        assert!(matches!(
            &e2[0],
            Payload::ToolResult(tr) if tr.call_id == "agy-step-2" && tr.output == "hi\n" && tr.is_error == Wert::Bekannt(false)
        ));
        assert!(matches!(
            &e2[1],
            Payload::Usage(u) if u.models == vec!["gemini-4-neon-medium"] && u.provider == "google"
        ));

        // 2. tool_info Fehlerfall mit error-Objekt.
        let t_err = r#"{"event":"step_update","step_update":{"conversation_id":"conv-o","step_index":3,"state":"DONE","step_type":"tool","tool_name":"exit_plan_mode","tool_info":{"name":"exit_plan_mode","parameters":{"plan":"1. Schritt"},"error":{"type":"PermissionDenied","message":"abgelehnt"}}}}"#;
        let e3 = mapper.zeile(t_err);
        assert_eq!(e3.len(), 2);
        assert!(matches!(
            &e3[1],
            Payload::ToolResult(tr) if tr.is_error == Wert::Bekannt(true) && tr.output == "PermissionDenied: abgelehnt"
        ));

        // 3. Broker-Aufrufe in tool_info werden unterdrueckt.
        let b_done = r#"{"event":"step_update","step_update":{"step_index":4,"state":"DONE","tool_name":"call_mcp_tool","tool_info":{"name":"call_mcp_tool","parameters":{"ServerName":"kalnor","ToolName":"read"},"output":"ok"}}}"#;
        assert!(mapper.zeile(b_done).is_empty());

        // 4. subagent_info wird als ToolCall + ToolResult abgebildet.
        let sub = r#"{"event":"step_update","step_update":{"conversation_id":"conv-o","step_index":5,"state":"DONE","step_type":"tool","tool_name":"invoke_subagent","subagent_info":{"subagents":[{"type_name":"builder","role":"Code Builder","conversation_id":"sub-1","log_uri":"file:///tmp/t.jsonl","workspace_uris":["file:///repo"]}]}}}"#;
        let e5 = mapper.zeile(sub);
        assert_eq!(e5.len(), 2);
        assert!(matches!(
            &e5[0],
            Payload::ToolCall(tc) if tc.call_id == "agy-subagent-5" && tc.name == "invoke_subagent"
        ));
        assert!(matches!(
            &e5[1],
            Payload::ToolResult(tr) if tr.call_id == "agy-subagent-5" && tr.output.contains("Code Builder (builder)") && tr.output.contains("sub-1")
        ));
    }

    #[test]
    fn fehler_mit_generischem_reason_nutzt_stderr_und_klassifiziert() {
        let mut mapper = AgyMapper::neu(
            Wert::Bekannt("claude-opus-5-5-high".into()),
            Wert::Unbekannt,
        );
        mapper.stderr_zeile(24);
        mapper.stderr_text("\x1b[31mcontext window exceeded\x1b[0m");
        let res = r#"{"event":"result","result":{"status":"ERROR","finished_reason":"error"}}"#;
        assert!(mapper.zeile(res).is_empty());
        let (beendet, _) = mapper.abschluss(&abschluss_mit(Beendigung::ExitCode(3)));
        assert_eq!(beendet.status, LaufEndStatus::Error);
        assert_eq!(
            beendet.failure.as_ref().map(|f| f.class),
            Some(FehlerKlasse::ContextLength)
        );
        match &beendet.detail {
            Wert::Bekannt(text) => assert!(
                text.contains("context window exceeded"),
                "detail sollte stderr enthalten: {text}"
            ),
            Wert::Unbekannt => panic!("detail erwartet"),
        }
    }

    #[test]
    fn strukturierter_result_fehler_wird_erfasst_und_klassifiziert() {
        let mut mapper = AgyMapper::neu(
            Wert::Bekannt("claude-opus-5-5-high".into()),
            Wert::Unbekannt,
        );
        let res = r#"{"event":"result","result":{"status":"ERROR","finished_reason":"error","error":{"type":"overloaded","message":"model capacity exceeded (503)"}}}"#;
        assert!(mapper.zeile(res).is_empty());
        let (beendet, _) = mapper.abschluss(&abschluss_mit(Beendigung::ExitCode(3)));
        assert_eq!(beendet.status, LaufEndStatus::Error);
        assert_eq!(
            beendet.failure.as_ref().map(|f| f.class),
            Some(FehlerKlasse::Overloaded)
        );
        match &beendet.detail {
            Wert::Bekannt(text) => assert!(
                text.contains("overloaded: model capacity exceeded (503)"),
                "detail sollte strukturierten Fehler enthalten: {text}"
            ),
            Wert::Unbekannt => panic!("detail erwartet"),
        }
    }

    #[test]
    fn fehlende_cache_felder_bei_bekanntem_input_werden_null_aber_fehler_bleiben_unbekannt() {
        let mut mapper = AgyMapper::neu(Wert::Bekannt("gemini-helium".to_owned()), Wert::Unbekannt);
        let ok_line = r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":1,"state":"DONE","step_type":"agent_response","usage":{"input_tokens":13941,"output_tokens":759}}}"#;
        let ev = mapper.zeile(ok_line);
        match &ev[0] {
            Payload::Usage(u) => {
                assert_eq!(u.input_tokens, Wert::Bekannt(13941));
                assert_eq!(u.output_tokens, Wert::Bekannt(759));
                assert_eq!(u.cache_read_tokens, Wert::Bekannt(0));
                assert_eq!(u.cache_write_tokens, Wert::Bekannt(0));
            }
            other => panic!("unexpected payload: {other:?}"),
        }

        let bad_cache = r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":2,"state":"DONE","step_type":"agent_response","usage":{"input_tokens":100,"output_tokens":10,"cache_read_tokens":"bad"}}}"#;
        let ev2 = mapper.zeile(bad_cache);
        match &ev2[0] {
            Payload::Usage(u) => {
                assert_eq!(u.cache_read_tokens, Wert::Unbekannt);
                assert_eq!(u.cache_write_tokens, Wert::Bekannt(0));
            }
            other => panic!("unexpected payload: {other:?}"),
        }

        let missing_input = r#"{"event":"step_update","step_update":{"conversation_id":"c1","step_index":3,"state":"DONE","step_type":"agent_response","usage":{"output_tokens":10}}}"#;
        let ev3 = mapper.zeile(missing_input);
        match &ev3[0] {
            Payload::Usage(u) => {
                assert_eq!(u.input_tokens, Wert::Unbekannt);
                assert_eq!(u.cache_read_tokens, Wert::Unbekannt);
                assert_eq!(u.cache_write_tokens, Wert::Unbekannt);
            }
            other => panic!("unexpected payload: {other:?}"),
        }
    }
}
