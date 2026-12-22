//! Mapper fuer den Codex-CLI-Strom (`codex exec --json`).
//!
//! Reine Abbildung von Rohzeilen auf schema-gueltige Payloads. Jede Zeile
//! ist entweder als Ereignis oder als bekannt-redundante Zeile zugeordnet;
//! unbekannte Typen werden nie verworfen, sondern `unknown`. Verlustfrei ist
//! der byte-genaue Rohstrom.

use serde_json::{Map, Value, json};

use kalnor_protokoll::Payload;
use kalnor_protokoll::ereignis::{
    AssistentText, FehlerKlasse, LaufBeendet, LaufEndStatus, LaufFehler, LaufGestartet, Nutzung,
    QuotaArt, QuotaBeobachtet, Ratenlimit, RatenlimitStatus, WerkzeugAufruf, WerkzeugErgebnis,
};
use kalnor_protokoll::wert::Wert;

use crate::gemeinsam::{
    Vorentscheid, detail_anhaengen, exit_und_signal, geprueft as gemeinsam_geprueft, text_wert,
    unbekannt as gemeinsam_unbekannt, vorentscheidung,
};
use crate::typen::Abschlussergebnis;

const BACKEND: &str = "codex";
const PROVIDER: &str = "openai";
/// Laenge, auf die ein Fehlertext im `detail` gekuerzt wird.
const FEHLERTEXT_MAX: usize = 200;

/// Kumulative Zaehler, auf die sich die Deltas einer Wiederaufnahme beziehen.
///
/// Codex meldet je `turn.completed` den Stand der ganzen Sitzung (Thread),
/// nicht den Verbrauch des Zuges. Der Adapter rechnet daraus Deltas.
#[derive(Debug, Clone, PartialEq)]
pub enum CodexBasis {
    /// Neuer Thread: alle Zaehler starten bei 0.
    Null,
    /// Letzter bekannter Stand der Sitzung (Usage-Rohobjekt aus dem Ledger).
    Stand(Value),
    /// Wiederaufnahme ohne bekannten Stand: alle Deltas sind `unknown`.
    Unbekannt,
}

/// Zaehler eines Standes. `None` heisst nicht gemeldet oder nicht bestimmbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Staende {
    input_uncached: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    output: Option<u64>,
    reasoning: Option<u64>,
}

impl Staende {
    const NULL: Staende = Staende {
        input_uncached: Some(0),
        cache_read: Some(0),
        cache_write: Some(0),
        output: Some(0),
        reasoning: Some(0),
    };

    const UNBEKANNT: Staende = Staende {
        input_uncached: None,
        cache_read: None,
        cache_write: None,
        output: None,
        reasoning: None,
    };

    /// Liest die kumulativen Zaehler. `input_tokens` enthaelt die gecachten
    /// Tokens (OpenAI-Semantik); der ungecachte Anteil ist die Differenz.
    fn aus_roh(roh: &Value) -> Staende {
        let zahl = |feld: &str| roh.get(feld).and_then(Value::as_u64);
        let input = zahl("input_tokens");
        let cached = zahl("cached_input_tokens");
        Staende {
            input_uncached: match (input, cached) {
                (Some(input), Some(cached)) => input.checked_sub(cached),
                _ => None,
            },
            cache_read: cached,
            cache_write: zahl("cache_write_input_tokens"),
            output: zahl("output_tokens"),
            reasoning: zahl("reasoning_output_tokens"),
        }
    }
}

/// Delta zweier kumulativer Zaehler; ein Rueckwaertssprung ist `unknown`.
fn delta(neu: Option<u64>, alt: Option<u64>) -> Wert<u64> {
    match (neu, alt) {
        (Some(neu), Some(alt)) => neu.checked_sub(alt).map_or(Wert::Unbekannt, Wert::Bekannt),
        _ => Wert::Unbekannt,
    }
}

/// Zustandsbehafteter Mapper eines Codex-Stroms.
#[derive(Debug)]
pub struct CodexMapper {
    modell: Wert<String>,
    cwd: Wert<String>,
    basis: Staende,
    thread_gesehen: bool,
    thread_id: Option<String>,
    turn_fertig: u64,
    turn_fehler: bool,
    fehlertext: Option<String>,
    letzter_stream_fehler: Option<String>,
    limit_erreicht: bool,
    /// Reset (Unix-Sekunden) des zuletzt als erschoepft beobachteten Fensters.
    limit_reset: Option<u64>,
    file_change_calls: std::collections::HashSet<String>,
    mcp_calls: std::collections::HashSet<String>,
    kollaborationsaufrufe: std::collections::HashSet<String>,
    gateway: Option<crate::gateway::GatewayEintrag>,
    /// Arbeitskopie-ID eines Kettenschritts fuer `run_started`.
    workcopy_id: Option<String>,
    /// Effort fuer `run_started`.
    effort: Option<String>,
    redundante_zeilen: u64,
    stderr_zeilen: u64,
    stderr_bytes: u64,
    stderr_auszug: Option<String>,
}

impl CodexMapper {
    /// Baut einen frischen Mapper. `modell` und `cwd` sind die angeforderten
    /// Werte; der Strom nennt sie nicht.
    #[must_use]
    pub fn neu(modell: Wert<String>, cwd: Wert<String>, basis: &CodexBasis) -> CodexMapper {
        let basis = match basis {
            CodexBasis::Null => Staende::NULL,
            CodexBasis::Stand(roh) => Staende::aus_roh(roh),
            CodexBasis::Unbekannt => Staende::UNBEKANNT,
        };
        CodexMapper {
            modell,
            cwd,
            basis,
            thread_gesehen: false,
            thread_id: None,
            turn_fertig: 0,
            turn_fehler: false,
            fehlertext: None,
            letzter_stream_fehler: None,
            limit_erreicht: false,
            limit_reset: None,
            file_change_calls: std::collections::HashSet::new(),
            mcp_calls: std::collections::HashSet::new(),
            kollaborationsaufrufe: std::collections::HashSet::new(),
            gateway: None,
            workcopy_id: None,
            effort: None,
            redundante_zeilen: 0,
            stderr_zeilen: 0,
            stderr_bytes: 0,
            stderr_auszug: None,
        }
    }

    /// Setzt den Effort, den `run_started` traegt.
    #[must_use]
    pub fn mit_effort(mut self, effort: Option<String>) -> CodexMapper {
        self.effort = effort;
        self
    }

    /// Setzt die Arbeitskopie-ID, die `run_started` traegt (Kettenschritt).
    #[must_use]
    pub fn mit_workcopy(mut self, workcopy_id: Option<String>) -> CodexMapper {
        self.workcopy_id = workcopy_id;
        self
    }

    /// Mit Gateway: `run_started` nennt die Werkzeugauswahl des Laufs.
    #[must_use]
    pub fn mit_gateway(mut self, gateway: Option<crate::gateway::GatewayEintrag>) -> CodexMapper {
        self.gateway = gateway;
        self
    }

    /// Bildet eine Rohzeile auf Ereignisse ab.
    pub fn zeile(&mut self, line: &str) -> Vec<Payload> {
        let payloads = self.zeile_roh(line);
        for payload in &payloads {
            if let Payload::QuotaObserved(beobachtet) = payload
                && let Some(reset) = erschoepftes_fenster_reset(&beobachtet.values)
            {
                self.limit_reset = Some(reset);
            }
        }
        payloads
    }

    fn zeile_roh(&mut self, line: &str) -> Vec<Payload> {
        let parsed = match serde_json::from_str::<Value>(line) {
            Ok(wert) => wert,
            Err(_) => return vec![unbekannt("non_json", line)],
        };
        let Some(objekt) = parsed.as_object() else {
            return vec![unbekannt("non_object", line)];
        };
        let ereignistyp = objekt.get("type").and_then(Value::as_str);
        if matches!(
            ereignistyp,
            Some("rate_limits.updated" | "account.rate_limits.updated" | "event_msg")
        ) && let Some(payload) = objekt
            .get("rate_limits")
            .and_then(Value::as_object)
            .or_else(|| {
                objekt
                    .get("payload")
                    .and_then(|payload| payload.get("rate_limits"))
                    .and_then(Value::as_object)
            })
            .and_then(|limits| {
                quota_payload(limits, objekt.get("timestamp").and_then(Value::as_str))
            })
        {
            return vec![geprueft(payload, line)];
        }
        if let Some(typ @ ("item.started" | "item.completed")) = ereignistyp
            && let Some(item) = objekt.get("item")
            && let Some(payloads) =
                super::kollaboration::ereignisse(typ, item, &mut self.kollaborationsaufrufe)
        {
            return payloads.into_iter().map(|p| geprueft(p, line)).collect();
        }
        match ereignistyp {
            Some("thread.started") => self.thread_started(objekt, line),
            Some("turn.started") => {
                self.redundante_zeilen += 1;
                Vec::new()
            }
            Some("item.started") => self.item_gestartet_mit_zustand(objekt, line),
            Some("item.completed") => self.item_fertig_mit_zustand(objekt, line),
            Some("item.updated") => vec![unbekannt(&item_grund("item.updated", objekt), line)],
            Some("turn.completed") => self.turn_completed(objekt, line),
            Some("turn.failed") => self.turn_failed(objekt, line),
            Some("error") => self.stream_fehler(objekt, line),
            Some(anderes) => vec![unbekannt(&format!("type:{anderes}"), line)],
            None => vec![unbekannt("type:fehlt", line)],
        }
    }

    /// Anzahl der als bekannt-redundant gezaehlten Zeilen (`turn.started`).
    #[must_use]
    pub fn redundante_zeilen(&self) -> u64 {
        self.redundante_zeilen
    }

    /// Anzahl der gesehenen `turn.completed`-Zeilen.
    #[must_use]
    pub fn turn_zeilen(&self) -> u64 {
        self.turn_fertig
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

    /// Bildet eine verworfene, zu lange Rohzeile auf ein `unknown`-Ereignis ab.
    #[must_use]
    pub fn zeile_zu_lang(&self, raw_line: &str) -> Payload {
        unbekannt("zeile_zu_lang", raw_line)
    }

    /// Baut `run_finished` aus dem Supervisor-Ergebnis und dem gesehenen Strom.
    /// Es gibt nie offene Nachrichten; die zweite Rueckgabe ist daher leer.
    pub fn abschluss(&mut self, ergebnis: &Abschlussergebnis) -> (LaufBeendet, Vec<Payload>) {
        let (status, detail) = self.entscheidung(ergebnis);
        let mut teile = Vec::new();
        if self.redundante_zeilen > 0 {
            teile.push(format!("redundant_lines:{}", self.redundante_zeilen));
        }
        if self.turn_fertig > 0 {
            teile.push(format!("turn_completed_lines:{}", self.turn_fertig));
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
            Vec::new(),
        )
    }

    /// Fehlerursache fuer `run_finished.failure`: erschoepftes Kontingentfenster bei
    /// `rate_limited` (Reset aus der letzten Fensterbeobachtung, sonst unbekannt), sonst
    /// `other`; nur bei `error` und `rate_limited`.
    fn fehlerursache(&self, status: LaufEndStatus) -> Option<LaufFehler> {
        let klasse = match status {
            LaufEndStatus::RateLimited => FehlerKlasse::QuotaWindow,
            LaufEndStatus::Error => self
                .letzter_stream_fehler
                .as_deref()
                .and_then(crate::gemeinsam::klassifiziere_fehlertext)
                .or_else(|| {
                    self.fehlertext
                        .as_deref()
                        .and_then(crate::gemeinsam::klassifiziere_fehlertext)
                })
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
        if klasse == FehlerKlasse::QuotaWindow
            && let Some(reset) = self.limit_reset
        {
            ursache.resets_at = Wert::Bekannt(reset);
        }
        Some(ursache)
    }

    fn entscheidung(&self, ergebnis: &Abschlussergebnis) -> (LaufEndStatus, Wert<String>) {
        let code = match vorentscheidung(ergebnis) {
            Vorentscheid::Fest(status, detail) => return (status, detail),
            Vorentscheid::Weiter(code) => code,
        };
        if self.limit_erreicht {
            let text = self
                .letzter_stream_fehler
                .as_deref()
                .or(self.fehlertext.as_deref())
                .unwrap_or("usage limit");
            return (
                LaufEndStatus::RateLimited,
                Wert::Bekannt(format!("usage_limit:{text}")),
            );
        }
        if self.turn_fehler {
            let text = self.fehlertext.as_deref().unwrap_or("unbekannt");
            return (
                LaufEndStatus::Error,
                Wert::Bekannt(format!("turn.failed:{text}")),
            );
        }
        match code {
            Some(0) if self.turn_fertig > 0 => (LaufEndStatus::Completed, Wert::Unbekannt),
            Some(0) => (LaufEndStatus::Error, Wert::Bekannt("no_result".to_owned())),
            Some(code) => (
                LaufEndStatus::Error,
                Wert::Bekannt(match (&self.letzter_stream_fehler, &self.stderr_auszug) {
                    (Some(text), _) => format!("exit code {code}; error:{text}"),
                    (None, Some(stderr)) => format!("exit code {code}: {stderr}"),
                    (None, None) => format!("exit code {code}"),
                }),
            ),
            None => (LaufEndStatus::Error, Wert::Unbekannt),
        }
    }

    fn thread_started(&mut self, objekt: &Map<String, Value>, line: &str) -> Vec<Payload> {
        if self.thread_gesehen {
            return vec![unbekannt("thread.started:doppelt", line)];
        }
        self.thread_gesehen = true;
        self.thread_id = nicht_leer(objekt.get("thread_id"));
        vec![geprueft(
            Payload::RunStarted(LaufGestartet {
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
                session_id: text_wert(objekt.get("thread_id")),
                model: self.modell.clone(),
                cwd: self.cwd.clone(),
            }),
            line,
        )]
    }

    fn turn_completed(&mut self, objekt: &Map<String, Value>, line: &str) -> Vec<Payload> {
        self.turn_fertig += 1;
        let mut payloads = Vec::new();
        if let Some(roh) = objekt.get("usage").filter(|wert| wert.is_object()) {
            let neu = Staende::aus_roh(roh);
            let alt = self.basis;
            self.basis = neu;
            payloads.push(geprueft(
                Payload::Usage(Nutzung {
                    input_tokens: delta(neu.input_uncached, alt.input_uncached),
                    output_tokens: delta(neu.output, alt.output),
                    cache_read_tokens: delta(neu.cache_read, alt.cache_read),
                    cache_write_tokens: delta(neu.cache_write, alt.cache_write),
                    reasoning_tokens: delta(neu.reasoning, alt.reasoning),
                    cost_micro_usd: Wert::Unbekannt,
                    models: vec![match &self.modell {
                        Wert::Bekannt(modell) => modell.clone(),
                        Wert::Unbekannt => "unknown".to_owned(),
                    }],
                    provider: PROVIDER.to_owned(),
                    provider_request_id: self.anfrage_id(roh),
                    raw: roh.clone(),
                    duration_ms: None,
                }),
                line,
            ));
        }
        if let Some(payload) = objekt
            .get("rate_limits")
            .and_then(Value::as_object)
            .and_then(|limits| {
                quota_payload(limits, objekt.get("timestamp").and_then(Value::as_str))
            })
        {
            payloads.push(geprueft(payload, line));
        }
        if payloads.is_empty() {
            vec![unbekannt(
                "turn.completed:keine_usage_oder_rate_limits",
                line,
            )]
        } else {
            payloads
        }
    }

    /// Synthetische, stabile Anfrage-ID `codex:<thread_id>:<input>:<output>`
    /// aus dem kumulativen Stand. Ein Import aus Codex-Sessiondateien kann
    /// dieselbe ID bilden. Ohne Thread-ID oder Zaehler bleibt sie unbekannt.
    fn anfrage_id(&self, roh: &Value) -> Wert<String> {
        let thread = self.thread_id.as_deref();
        let input = roh.get("input_tokens").and_then(Value::as_u64);
        let output = roh.get("output_tokens").and_then(Value::as_u64);
        match (thread, input, output) {
            (Some(thread), Some(input), Some(output)) => {
                Wert::Bekannt(format!("codex:{thread}:{input}:{output}"))
            }
            _ => Wert::Unbekannt,
        }
    }

    fn turn_failed(&mut self, objekt: &Map<String, Value>, line: &str) -> Vec<Payload> {
        self.turn_fehler = true;
        if self.fehlertext.is_none() {
            self.fehlertext = Some(kurz(
                objekt
                    .get("error")
                    .and_then(|fehler| fehler.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("unbekannt"),
            ));
        }
        vec![unbekannt("turn.failed", line)]
    }

    fn stream_fehler(&mut self, objekt: &Map<String, Value>, line: &str) -> Vec<Payload> {
        if let Some(text) = objekt.get("message").and_then(Value::as_str) {
            self.letzter_stream_fehler = Some(kurz(text));
        }
        if objekt
            .get("message")
            .and_then(Value::as_str)
            .is_some_and(ist_usage_limit)
        {
            self.limit_erreicht = true;
            return vec![geprueft(
                Payload::RateLimit(Ratenlimit {
                    status: RatenlimitStatus::Rejected,
                    window: Wert::Unbekannt,
                    utilization: Wert::Unbekannt,
                    // Die Meldung nennt nur eine Ortszeit ohne Zeitzone/Datum.
                    resets_at: Wert::Unbekannt,
                }),
                line,
            )];
        }
        vec![unbekannt("error", line)]
    }

    fn item_gestartet_mit_zustand(
        &mut self,
        objekt: &Map<String, Value>,
        line: &str,
    ) -> Vec<Payload> {
        if let Some((call_id, input)) = file_change(objekt) {
            self.file_change_calls.insert(call_id.clone());
            return vec![geprueft(
                Payload::ToolCall(WerkzeugAufruf {
                    call_id,
                    name: "file_change".to_owned(),
                    input,
                }),
                line,
            )];
        }
        if is_broker_aufruf(objekt) {
            // Aufrufe ueber den Broker schreibt der Broker selbst (geschwaerzt, auch fuer
            // direkte Socket-Aufrufe); der Strom von codex liefert sie nicht zusaetzlich.
            self.redundante_zeilen += 1;
            return Vec::new();
        }
        if let Some((call_id, name, input)) = mcp_aufruf(objekt) {
            self.mcp_calls.insert(call_id.clone());
            return vec![geprueft(
                Payload::ToolCall(WerkzeugAufruf {
                    call_id,
                    name,
                    input,
                }),
                line,
            )];
        }
        item_gestartet(objekt, line)
    }

    /// `mcp_tool_call`-Item abgeschlossen: Ergebnis (und, falls `started`
    /// fehlte, der Aufruf).
    fn mcp_fertig(
        &mut self,
        call_id: String,
        name: String,
        input: Value,
        objekt: &Map<String, Value>,
        line: &str,
    ) -> Vec<Payload> {
        let mut payloads = Vec::new();
        if !self.mcp_calls.remove(&call_id) {
            payloads.push(geprueft(
                Payload::ToolCall(WerkzeugAufruf {
                    call_id: call_id.clone(),
                    name,
                    input,
                }),
                line,
            ));
        }
        let item = objekt.get("item");
        let fehler_text = item
            .and_then(|i| i.get("error"))
            .filter(|e| !e.is_null())
            .map(|e| {
                e.get("message")
                    .and_then(Value::as_str)
                    .map_or_else(|| e.to_string(), str::to_owned)
            });
        let status = item.and_then(|i| i.get("status")).and_then(Value::as_str);
        let mut teile = Vec::new();
        if let Some(inhalt) = item
            .and_then(|i| i.pointer("/result/content"))
            .and_then(Value::as_array)
        {
            for teil in inhalt {
                match teil.get("text").and_then(Value::as_str) {
                    Some(text) => teile.push(text.to_owned()),
                    None => teile.push(teil.to_string()),
                }
            }
        }
        let output = fehler_text.clone().unwrap_or_else(|| teile.join("\n"));
        let is_error = match (&fehler_text, status) {
            (Some(_), _) => Wert::Bekannt(true),
            (None, Some(s)) => Wert::Bekannt(s != "completed"),
            (None, None) => Wert::Unbekannt,
        };
        payloads.push(geprueft(
            Payload::ToolResult(WerkzeugErgebnis {
                call_id,
                output,
                is_error,
                exit_code: Wert::Unbekannt,
                images: Vec::new(),
            }),
            line,
        ));
        payloads
    }

    fn item_fertig_mit_zustand(&mut self, objekt: &Map<String, Value>, line: &str) -> Vec<Payload> {
        if is_broker_aufruf(objekt) {
            self.redundante_zeilen += 1;
            return Vec::new();
        }
        if let Some((call_id, name, input)) = mcp_aufruf(objekt) {
            return self.mcp_fertig(call_id, name, input, objekt, line);
        }
        let Some((call_id, input)) = file_change(objekt) else {
            return item_fertig(objekt, line);
        };
        let mut payloads = Vec::new();
        // Codex meldet file_change meist nur als completed: dann den Aufruf nachziehen.
        if !self.file_change_calls.remove(&call_id) {
            payloads.push(geprueft(
                Payload::ToolCall(WerkzeugAufruf {
                    call_id: call_id.clone(),
                    name: "file_change".to_owned(),
                    input: input.clone(),
                }),
                line,
            ));
        }
        let status = objekt
            .get("item")
            .and_then(|item| item.get("status"))
            .and_then(Value::as_str);
        let ziel = input
            .get("changes")
            .and_then(Value::as_array)
            .map(|liste| {
                liste
                    .iter()
                    .filter_map(|c| {
                        Some(format!(
                            "{} {}",
                            c.get("kind")?.as_str()?,
                            c.get("path")?.as_str()?
                        ))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        payloads.push(geprueft(
            Payload::ToolResult(WerkzeugErgebnis {
                call_id,
                output: ziel,
                is_error: status.map_or(Wert::Unbekannt, |s| Wert::Bekannt(s != "completed")),
                exit_code: Wert::Unbekannt,
                images: Vec::new(),
            }),
            line,
        ));
        payloads
    }
}

/// Ob das Item ein `mcp_tool_call` an den Server `kalnor` (den Broker) ist.
fn is_broker_aufruf(objekt: &Map<String, Value>) -> bool {
    objekt.get("item").is_some_and(|i| {
        i.get("type").and_then(Value::as_str) == Some("mcp_tool_call")
            && i.get("server").and_then(Value::as_str) == Some(crate::gateway::GATEWAY_SERVER)
    })
}

/// `mcp_tool_call`-Item: Aufruf-ID, Name im Ledger und Argumente.
fn mcp_aufruf(objekt: &Map<String, Value>) -> Option<(String, String, Value)> {
    let item = objekt.get("item")?.as_object()?;
    if item.get("type").and_then(Value::as_str) != Some("mcp_tool_call") {
        return None;
    }
    let call_id = nicht_leer(item.get("id"))?;
    let server = item.get("server").and_then(Value::as_str)?;
    let werkzeug = item.get("tool").and_then(Value::as_str)?;
    let name = format!("mcp__{server}__{werkzeug}");
    let input = item.get("arguments").cloned().unwrap_or(Value::Null);
    Some((call_id, name, input))
}

/// `file_change`-Item: Aufruf-ID und Ziel (Pfade mit Art add/update/delete).
fn file_change(objekt: &Map<String, Value>) -> Option<(String, Value)> {
    let item = objekt.get("item")?.as_object()?;
    if item.get("type").and_then(Value::as_str) != Some("file_change") {
        return None;
    }
    let call_id = nicht_leer(item.get("id"))?;
    let changes: Vec<Value> = item
        .get("changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some(json!({"path": c.get("path")?.as_str()?, "kind": c.get("kind")?.as_str()?}))
        })
        .collect();
    Some((call_id, json!({ "changes": changes })))
}

fn ist_usage_limit(text: &str) -> bool {
    text.to_lowercase().contains("usage limit")
}

#[cfg(target_os = "linux")]
impl crate::gemeinsam::StromAbbilder for CodexMapper {
    fn zeile(&mut self, line: &str) -> Vec<Payload> {
        CodexMapper::zeile(self, line)
    }

    fn stderr_zeile(&mut self, bytes: usize) {
        CodexMapper::stderr_zeile(self, bytes);
    }

    fn stderr_text(&mut self, text: &str) {
        crate::gemeinsam::merke_stderr_auszug(&mut self.stderr_auszug, text);
    }

    fn zeile_zu_lang(&self, raw_line: &str) -> Payload {
        CodexMapper::zeile_zu_lang(self, raw_line)
    }

    fn abschluss(&mut self, ergebnis: &Abschlussergebnis) -> (LaufBeendet, Vec<Payload>) {
        CodexMapper::abschluss(self, ergebnis)
    }
}

/// `item.started`: nur `command_execution` ist ein Werkzeugaufruf.
fn item_gestartet(objekt: &Map<String, Value>, line: &str) -> Vec<Payload> {
    let Some(item) = objekt.get("item").and_then(Value::as_object) else {
        return vec![unbekannt("item.started:ohne_item", line)];
    };
    match item.get("type").and_then(Value::as_str) {
        Some("command_execution") => {
            let Some(call_id) = nicht_leer(item.get("id")) else {
                return vec![unbekannt("item.started:command_execution/ohne_id", line)];
            };
            let Some(command) = item.get("command").and_then(Value::as_str) else {
                return vec![unbekannt(
                    "item.started:command_execution/ohne_command",
                    line,
                )];
            };
            vec![geprueft(
                Payload::ToolCall(WerkzeugAufruf {
                    call_id,
                    name: "command_execution".to_owned(),
                    input: json!({ "command": command }),
                }),
                line,
            )]
        }
        _ => vec![unbekannt(&item_grund("item.started", objekt), line)],
    }
}

/// `item.completed`: `agent_message` ist Text, `command_execution` ein Ergebnis.
fn item_fertig(objekt: &Map<String, Value>, line: &str) -> Vec<Payload> {
    let Some(item) = objekt.get("item").and_then(Value::as_object) else {
        return vec![unbekannt("item.completed:ohne_item", line)];
    };
    match item.get("type").and_then(Value::as_str) {
        Some("agent_message") => match item.get("text") {
            Some(Value::String(text)) => vec![geprueft(
                Payload::AssistantText(AssistentText {
                    text: text.clone(),
                    partial: None,
                }),
                line,
            )],
            _ => vec![unbekannt("item.completed:agent_message/ohne_text", line)],
        },
        Some("command_execution") => {
            let Some(call_id) = nicht_leer(item.get("id")) else {
                return vec![unbekannt("item.completed:command_execution/ohne_id", line)];
            };
            let output = match item.get("aggregated_output") {
                Some(Value::String(text)) => text.clone(),
                Some(Value::Null) | None => String::new(),
                Some(anderer) => anderer.to_string(),
            };
            let exit = item.get("exit_code").and_then(Value::as_i64);
            let status = item.get("status").and_then(Value::as_str);
            let is_error = match (status, exit) {
                (Some(status), exit) => {
                    Wert::Bekannt(status != "completed" || exit.is_some_and(|code| code != 0))
                }
                (None, Some(code)) => Wert::Bekannt(code != 0),
                (None, None) => Wert::Unbekannt,
            };
            vec![geprueft(
                Payload::ToolResult(WerkzeugErgebnis {
                    call_id,
                    output,
                    is_error,
                    exit_code: exit.map_or(Wert::Unbekannt, Wert::Bekannt),
                    images: Vec::new(),
                }),
                line,
            )]
        }
        _ => vec![unbekannt(&item_grund("item.completed", objekt), line)],
    }
}

/// Grund `<ereignis>:<item.type>` fuer ein nicht abgebildetes Item.
fn item_grund(ereignis: &str, objekt: &Map<String, Value>) -> String {
    let typ = objekt
        .get("item")
        .and_then(|item| item.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("fehlt");
    format!("{ereignis}:{typ}")
}

fn nicht_leer(wert: Option<&Value>) -> Option<String> {
    wert.and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Liest ausschliesslich die erlaubten Fensterfelder und verwirft alle
/// sonstigen Codex-Daten (insbesondere Authentifizierungsfelder).
fn rate_limit_window(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let mut result = serde_json::Map::new();
    if let Some(used) = object.get("used_percent").and_then(Value::as_f64)
        && used.is_finite()
        && (0.0..=100.0).contains(&used)
    {
        result.insert(
            "used_per_mille".to_owned(),
            json!((used * 10.0).round() as u64),
        );
    }
    if let Some(minutes) = object.get("window_minutes").and_then(Value::as_u64) {
        result.insert("window_minutes".to_owned(), json!(minutes));
    }
    if let Some(reset) = object.get("resets_at").and_then(Value::as_u64) {
        result.insert("resets_at".to_owned(), json!(reset));
    }
    (!result.is_empty()).then_some(Value::Object(result))
}

/// Reset des erschoepften Fensters (`used_per_mille` 1000) in `values`; bei mehreren Fenstern
/// der spaeteste, weil alle zurueckgesetzt sein muessen.
fn erschoepftes_fenster_reset(values: &Value) -> Option<u64> {
    values
        .as_object()?
        .values()
        .filter(|fenster| fenster.get("used_per_mille").and_then(Value::as_u64) >= Some(1000))
        .filter_map(|fenster| fenster.get("resets_at").and_then(Value::as_u64))
        .max()
}

fn quota_payload(limits: &Map<String, Value>, timestamp: Option<&str>) -> Option<Payload> {
    let mut values = Map::new();
    for window in ["primary", "secondary"] {
        if let Some(value) = limits.get(window).and_then(rate_limit_window) {
            values.insert(window.to_owned(), value);
        }
    }
    if values.is_empty() {
        return None;
    }
    let observed_at = timestamp
        .and_then(|ts| {
            time::OffsetDateTime::parse(ts, &time::format_description::well_known::Rfc3339).ok()
        })
        .and_then(|ts| u64::try_from(ts.unix_timestamp()).ok())
        .unwrap_or(0);
    Some(Payload::QuotaObserved(QuotaBeobachtet {
        backend: BACKEND.to_owned(),
        kind: QuotaArt::Window,
        values: Value::Object(values),
        source: "codex_exec_json".to_owned(),
        observed_at,
    }))
}

/// Kuerzt einen Fehlertext auf eine Zeile mit hoechstens `FEHLERTEXT_MAX` Zeichen.
fn kurz(text: &str) -> String {
    let einzeilig: String = text
        .chars()
        .map(|zeichen| if zeichen.is_control() { ' ' } else { zeichen })
        .collect();
    einzeilig.chars().take(FEHLERTEXT_MAX).collect()
}

fn unbekannt(reason: &str, raw_line: &str) -> Payload {
    gemeinsam_unbekannt(BACKEND, reason, raw_line)
}

/// Prueft den Payload ueber einen synthetischen Umschlag; ein Verstoss wird
/// zu `unknown`, damit keine Zeile verloren geht.
fn geprueft(payload: Payload, line: &str) -> Payload {
    gemeinsam_geprueft(BACKEND, payload, line)
}
