//! Protokoll `anthropic_messages`: Umsetzung zwischen der internen Nachrichtenform der
//! Werkzeugschleife (OpenAI-Muster: `system`, `user`, `assistant` mit `tool_calls`, `tool`)
//! und der Anthropic Messages API (`POST /v1/messages`).
//!
//! Die Schleife bleibt protokollneutral; `HttpClient` setzt Anfrage und Antwort an der
//! Transportgrenze um. Reine Funktionen ohne Netz und ohne Schluessel.
//!
//! - **System** steht oben (`system`, ein Textblock), nicht in `messages`.
//! - **Werkzeuge**: `{name, description, input_schema}`, `tool_choice: {"type":"auto"}`.
//! - **Rundlauf**: der `tool_use`-Block der Antwort wird zu `tool_calls` der internen
//!   Nachricht; mehrere Ergebnisse (`tool`) werden zu einer `user`-Nachricht mit
//!   `tool_result`-Bloecken (`tool_use_id`, bei Werkzeugfehlern `is_error: true`).
//! - **Thinking**: die Inhaltsbloecke der Antwort (`thinking`, `redacted_thinking`, `text`,
//!   `tool_use`) bleiben unveraendert in der Nachricht (`anthropic_content`) und gehen beim
//!   naechsten Request unveraendert zurueck (Signatur). Es wird kein `thinking`-Feld
//!   gesendet: auf den 5.x-Modellen ist adaptives Thinking der Standard; `budget_tokens`
//!   gibt es dort nicht.
//! - **Effort**: `output_config.effort` aus `reasoning_effort`.
//! - **Caching**: `cache_control` mit der TTL des Profils am letzten Werkzeug-Eintrag
//!   (`tools`), am System-Block (`system`) und am letzten Block des Verlaufs (`messages`, 5m);
//!   Nutzung steht in `usage` (`cache_read_input_tokens`, `cache_creation_input_tokens`).
//! - **Strom** (SSE, `stream: true`): [`AnthropicStromAggregat`] setzt die Ereignisse
//!   `message_start`, `content_block_*`, `message_delta` und `message_stop` wieder zur
//!   fertigen Messages-Antwort zusammen; sichtbar gestreamt werden nur `text_delta`.
//!   Mit Strom gilt die hoehere Grenze [`MAX_TOKENS_STROM`].
//! - **Ohne Strom**: `stream` wird nicht gesendet; `max_tokens` ist deshalb begrenzt
//!   (`MAX_TOKENS`), damit die fertige Antwort in die Antwortfrist passt.

use std::collections::BTreeMap;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::profil::AnbieterProfil;
use crate::sse::{AGGREGAT_MAX, StromFehler};

/// Obergrenze der Ausgabe je Request (Text, Thinking und Werkzeugargumente zusammen). Ohne
/// Strom bleibt die Antwortzeit begrenzt; die Doku warnt vor grossen Werten ohne Strom.
pub const MAX_TOKENS: u64 = 16_384;

/// Obergrenze der Ausgabe je Request mit Strom: Leerlauf und Laufzeit begrenzt der
/// Transport, nicht die Antwortfrist.
pub const MAX_TOKENS_STROM: u64 = 64_000;

/// Obergrenze je Bildblock (roh, nach Base64-Dekodierung): 5 MiB gemaess Anthropic Messages API.
pub const MAX_BILD_BYTES: usize = 5 * 1024 * 1024;
/// Maximale Base64-Laenge fuer [`MAX_BILD_BYTES`] (Vorpruefung ohne Allokation).
const MAX_BILD_B64_BYTES: usize = MAX_BILD_BYTES.div_ceil(3) * 4;
/// Maximale Zeichenzahl eines angezeigten MIME-Typs in Ablehnungshinweisen.
const MAX_MIME_HINWEIS_ZEICHEN: usize = 64;

/// Haltepunkt am Praefix (System): TTL des Profils (`dialect.cache_ttl`, `1h`), er aendert sich
/// zwischen den Requests nicht und lohnt den teureren Schreibtarif.
fn cache_control(profil: &AnbieterProfil) -> Option<Value> {
    profil
        .cache_ttl
        .as_deref()
        .map(|ttl| json!({"type": "ephemeral", "ttl": ttl}))
}

/// Wandernder Haltepunkt am Ende des Verlaufs: immer 5 Minuten (Schreiben 1.25x statt 2x je
/// Runde). Die 1h-Eintraege stehen davor (Doku: gemischte TTL, 1h zuerst).
fn cache_control_ende(profil: &AnbieterProfil) -> Option<Value> {
    profil
        .cache_ttl
        .as_ref()
        .map(|_| json!({"type": "ephemeral", "ttl": "5m"}))
}

fn text_inhalt(nachricht: &Value) -> String {
    match nachricht.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(teile)) => teile
            .iter()
            .filter_map(|teil| teil.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn argumente(aufruf: &Value) -> Value {
    aufruf
        .pointer("/function/arguments")
        .and_then(Value::as_str)
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(Map::new()))
}

fn werkzeug_definition(definition: &Value) -> Option<Value> {
    let funktion = definition.get("function")?;
    let name = funktion.get("name")?.as_str()?;
    let mut werkzeug = Map::new();
    werkzeug.insert("name".to_owned(), json!(name));
    if let Some(beschreibung) = funktion.get("description").and_then(Value::as_str) {
        werkzeug.insert("description".to_owned(), json!(beschreibung));
    }
    werkzeug.insert(
        "input_schema".to_owned(),
        funktion
            .get("parameters")
            .cloned()
            .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
    );
    Some(Value::Object(werkzeug))
}

/// Setzt den Haltepunkt auf den letzten cachebaren Block der letzten Nachricht.
fn haltepunkt_am_ende(nachrichten: &mut [Value], cache: &Value) {
    let Some(blocks) = nachrichten
        .last_mut()
        .and_then(|n| n.get_mut("content"))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    if let Some(letzter) = blocks.iter_mut().rev().find(|block| {
        matches!(
            block.get("type").and_then(Value::as_str),
            Some("text" | "tool_use" | "tool_result")
        )
    }) && let Some(felder) = letzter.as_object_mut()
    {
        felder.insert("cache_control".to_owned(), cache.clone());
    }
}

fn normalisiere_bild_mime(mime: &str) -> Option<&'static str> {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" => Some("image/jpeg"),
        "image/webp" => Some("image/webp"),
        "image/gif" => Some("image/gif"),
        _ => None,
    }
}

fn bereinige_mime_hinweis(mime: &str) -> String {
    let sauber: String = mime
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_MIME_HINWEIS_ZEICHEN)
        .collect();
    if sauber.is_empty() {
        "unbekannt".to_owned()
    } else {
        sauber
    }
}

/// Validiert MIME-Typ, Base64-Kodierung und Groessengrenze (`MAX_BILD_BYTES`) und baut einen
/// Anthropic-`image`-Block. Ungueltige Eingaben liefern einen sicheren Platzhaltertext statt
/// eines kaputten API-Blocks.
fn bild_block_bauen(mime: &str, b64: &str) -> Result<Value, String> {
    let Some(norm_mime) = normalisiere_bild_mime(mime) else {
        return Err(format!(
            "[Bild abgelehnt: nicht unterstuetzter Medientyp {}]",
            bereinige_mime_hinweis(mime)
        ));
    };
    if b64.is_empty() {
        return Err("[Bild abgelehnt: leere Base64-Daten]".to_owned());
    }
    if b64.len() > MAX_BILD_B64_BYTES {
        return Err("[Bild abgelehnt: groesser als 5 MiB]".to_owned());
    }
    let Ok(daten) = base64::engine::general_purpose::STANDARD.decode(b64) else {
        return Err("[Bild abgelehnt: ungueltige Base64-Daten]".to_owned());
    };
    if daten.is_empty() {
        return Err("[Bild abgelehnt: leere Base64-Daten]".to_owned());
    }
    if daten.len() > MAX_BILD_BYTES {
        return Err("[Bild abgelehnt: groesser als 5 MiB]".to_owned());
    }
    Ok(json!({
        "type": "image",
        "source": {
            "type": "base64",
            "media_type": norm_mime,
            "data": b64,
        }
    }))
}

fn bild_oder_hinweis(mime: &str, b64: &str) -> Value {
    match bild_block_bauen(mime, b64) {
        Ok(block) => block,
        Err(hinweis) => json!({"type": "text", "text": hinweis}),
    }
}

/// Wandelt ein Inhalts-Array (`text`, `image_url`, MCP-`image` oder Anthropic-`image`) in
/// validierte Anthropic-Inhaltsbloecke um.
fn inhalt_bloecke(teile: &[Value]) -> Vec<Value> {
    let mut bloecke = Vec::new();
    for teil in teile {
        match teil.get("type").and_then(Value::as_str) {
            Some("image_url") => {
                let Some(url) = teil.pointer("/image_url/url").and_then(Value::as_str) else {
                    continue;
                };
                if let Some(rest) = url.strip_prefix("data:") {
                    if let Some((mime, b64)) = rest.split_once(";base64,") {
                        bloecke.push(bild_oder_hinweis(mime, b64));
                    } else {
                        bloecke.push(json!({
                            "type": "text",
                            "text": "[Bild abgelehnt: ungueltige Daten-URI]",
                        }));
                    }
                } else if !url.is_empty() {
                    bloecke.push(json!({"type": "text", "text": url}));
                }
            }
            Some("image") => {
                if let Some(quelle) = teil.get("source").and_then(Value::as_object) {
                    if quelle.get("type").and_then(Value::as_str) == Some("base64") {
                        let mime = quelle
                            .get("media_type")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let b64 = quelle.get("data").and_then(Value::as_str).unwrap_or("");
                        bloecke.push(bild_oder_hinweis(mime, b64));
                    } else {
                        bloecke.push(json!({
                            "type": "text",
                            "text": "[Bild abgelehnt: nur Base64-Quelle unterstuetzt]",
                        }));
                    }
                } else {
                    let mime = teil
                        .get("mimeType")
                        .or_else(|| teil.get("mime_type"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let b64 = teil.get("data").and_then(Value::as_str).unwrap_or("");
                    bloecke.push(bild_oder_hinweis(mime, b64));
                }
            }
            Some("text") => {
                if let Some(text) = teil.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    bloecke.push(json!({"type": "text", "text": text}));
                }
            }
            _ => {}
        }
    }
    bloecke
}

fn user_bloecke(nachricht: &Value) -> Vec<Value> {
    if let Some(Value::Array(teile)) = nachricht.get("content") {
        let mut bloecke = inhalt_bloecke(teile);
        if bloecke.is_empty() {
            bloecke.push(json!({"type": "text", "text": "(leer)"}));
        }
        return bloecke;
    }
    let text = text_inhalt(nachricht);
    let text = if text.is_empty() {
        "(leer)".to_owned()
    } else {
        text
    };
    vec![json!({"type": "text", "text": text})]
}

/// Setzt `content` einer internen `tool`-Nachricht fuer einen `tool_result`-Block um:
/// reiner String bleibt String, Inhalts-Arrays werden inkl. validierter Bildbloecke
/// (`image_url`, MCP-`image`, Anthropic-`image`) durchgereicht.
fn tool_result_inhalt(nachricht: &Value) -> Option<Value> {
    match nachricht.get("content") {
        Some(Value::String(text)) => (!text.is_empty()).then(|| json!(text)),
        Some(Value::Array(teile)) => {
            let bloecke = inhalt_bloecke(teile);
            (!bloecke.is_empty()).then_some(Value::Array(bloecke))
        }
        _ => None,
    }
}

/// Baut den Body der Messages API aus dem internen Chat-Body der Schleife.
#[must_use]
pub fn anfrage_umsetzen(profil: &AnbieterProfil, intern: &Value) -> Value {
    let cache = cache_control(profil);
    let mut system = Vec::new();
    let mut nachrichten: Vec<Value> = Vec::new();
    // Ergebnisse aufeinanderfolgender `tool`-Nachrichten sammeln sich in einer user-Nachricht.
    let mut ergebnisse: Vec<Value> = Vec::new();
    let verlauf = intern
        .get("messages")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let abschliessen = |ergebnisse: &mut Vec<Value>, nachrichten: &mut Vec<Value>| {
        if !ergebnisse.is_empty() {
            nachrichten.push(json!({"role": "user", "content": std::mem::take(ergebnisse)}));
        }
    };
    for nachricht in verlauf {
        let rolle = nachricht.get("role").and_then(Value::as_str).unwrap_or("");
        if rolle == "tool" {
            let mut block = Map::new();
            block.insert("type".to_owned(), json!("tool_result"));
            block.insert(
                "tool_use_id".to_owned(),
                nachricht
                    .get("tool_call_id")
                    .cloned()
                    .unwrap_or_else(|| json!("")),
            );
            // Das interne Feld `is_error` setzt die Schleife (nur bei `anthropic_messages`).
            if nachricht.get("is_error").and_then(Value::as_bool) == Some(true) {
                block.insert("is_error".to_owned(), json!(true));
            }
            if let Some(inhalt) = tool_result_inhalt(nachricht) {
                block.insert("content".to_owned(), inhalt);
            }
            ergebnisse.push(Value::Object(block));
            continue;
        }
        abschliessen(&mut ergebnisse, &mut nachrichten);
        match rolle {
            "system" => {
                let text = text_inhalt(nachricht);
                if !text.is_empty() {
                    system.push(text);
                }
            }
            "user" => {
                let mut bloecke = user_bloecke(nachricht);
                if let Some(letzte) = nachrichten.last_mut()
                    && letzte.get("role").and_then(Value::as_str) == Some("user")
                    && let Some(arr) = letzte.get_mut("content").and_then(Value::as_array_mut)
                {
                    arr.append(&mut bloecke);
                } else {
                    nachrichten.push(json!({"role": "user", "content": bloecke}));
                }
            }
            "assistant" => {
                let blocks = if let Some(roh) = nachricht
                    .get("anthropic_content")
                    .and_then(Value::as_array)
                    .filter(|b| !b.is_empty())
                {
                    roh.clone()
                } else {
                    let mut blocks = Vec::new();
                    let text = text_inhalt(nachricht);
                    if !text.trim().is_empty() {
                        blocks.push(json!({"type": "text", "text": text}));
                    }
                    for aufruf in nachricht
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .map_or(&[][..], Vec::as_slice)
                    {
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": aufruf.get("id").cloned().unwrap_or_else(|| json!("")),
                            "name": aufruf.pointer("/function/name").cloned().unwrap_or_else(|| json!("")),
                            "input": argumente(aufruf),
                        }));
                    }
                    blocks
                };
                if !blocks.is_empty() {
                    nachrichten.push(json!({"role": "assistant", "content": blocks}));
                }
            }
            _ => {}
        }
    }
    abschliessen(&mut ergebnisse, &mut nachrichten);
    if let Some(cache) = cache_control_ende(profil) {
        haltepunkt_am_ende(&mut nachrichten, &cache);
    }

    let mut koerper = Map::new();
    let strom = intern.get("stream").and_then(Value::as_bool) == Some(true);
    koerper.insert("model".to_owned(), json!(profil.modell));
    koerper.insert(
        "max_tokens".to_owned(),
        json!(if strom { MAX_TOKENS_STROM } else { MAX_TOKENS }),
    );
    if strom {
        koerper.insert("stream".to_owned(), json!(true));
    }
    if !system.is_empty() {
        let mut block = json!({"type": "text", "text": system.join("\n\n")});
        if let (Some(cache), Some(felder)) = (&cache, block.as_object_mut()) {
            felder.insert("cache_control".to_owned(), cache.clone());
        }
        koerper.insert("system".to_owned(), json!([block]));
    }
    koerper.insert("messages".to_owned(), Value::Array(nachrichten));
    let mut werkzeuge: Vec<Value> = intern
        .get("tools")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(werkzeug_definition)
        .collect();
    if !werkzeuge.is_empty() {
        if let (Some(cache), Some(letztes)) = (&cache, werkzeuge.last_mut())
            && let Some(felder) = letztes.as_object_mut()
        {
            felder.insert("cache_control".to_owned(), cache.clone());
        }
        koerper.insert("tools".to_owned(), Value::Array(werkzeuge));
        koerper.insert("tool_choice".to_owned(), json!({"type": "auto"}));
    }
    if let Some(stufe) = intern.get("reasoning_effort").and_then(Value::as_str) {
        koerper.insert("output_config".to_owned(), json!({"effort": stufe}));
    }
    Value::Object(koerper)
}

/// Setzt eine erfolgreiche Messages-Antwort in die interne Form (`choices[0].message`) um;
/// `usage` bleibt unveraendert (Anthropic-Felder). Ein Body ohne `content`-Liste (auch eine
/// OpenAI-foermige Antwort) bleibt, wie er ist; der Aufruf bekommt `false` und meldet eine
/// ungueltige Antwort.
pub fn antwort_umsetzen(koerper: &mut Value) -> bool {
    let Some(inhalt) = koerper.get("content").and_then(Value::as_array).cloned() else {
        return false;
    };
    let stop = koerper
        .get("stop_reason")
        .and_then(Value::as_str)
        .unwrap_or("end_turn")
        .to_owned();
    let mut text = String::new();
    let mut aufrufe = Vec::new();
    for block in &inhalt {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(teil) = block.get("text").and_then(Value::as_str) {
                    text.push_str(teil);
                }
            }
            Some("tool_use") => aufrufe.push(json!({
                "id": block.get("id").cloned().unwrap_or_else(|| json!("")),
                "type": "function",
                "function": {
                    "name": block.get("name").cloned().unwrap_or_else(|| json!("")),
                    "arguments": block.get("input").cloned().unwrap_or_else(|| json!({})).to_string(),
                },
            })),
            _ => {}
        }
    }
    let finish = match stop.as_str() {
        "tool_use" => "tool_calls",
        // Abgeschnitten: die Schleife haengt zu jedem `tool_use` ein Fehlerergebnis an (der
        // Block bleibt, damit Rundlauf und Thinking-Signatur stimmen) oder beendet den Lauf.
        "max_tokens" => "length",
        "model_context_window_exceeded" => "context_length_exceeded",
        "refusal" => "content_filter",
        _ => "stop",
    };
    let mut message = Map::new();
    message.insert("role".to_owned(), json!("assistant"));
    message.insert("content".to_owned(), json!(text));
    if !aufrufe.is_empty() {
        message.insert("tool_calls".to_owned(), Value::Array(aufrufe));
    }
    message.insert("anthropic_content".to_owned(), Value::Array(inhalt));
    let neu = json!({
        "id": koerper.get("id").cloned().unwrap_or(Value::Null),
        "model": koerper.get("model").cloned().unwrap_or(Value::Null),
        "choices": [{"index": 0, "message": Value::Object(message), "finish_reason": finish}],
        "usage": koerper.get("usage").cloned().unwrap_or_else(|| json!({})),
        "stop_reason": stop,
        "stop_details": koerper.get("stop_details").cloned().unwrap_or(Value::Null),
    });
    *koerper = neu;
    true
}

/// Ein Inhaltsblock im Aufbau.
#[derive(Debug, Default)]
struct StromBlock {
    /// Der Block, wie ihn `content_block_start` meldete (ohne die Deltas).
    basis: Map<String, Value>,
    text: String,
    thinking: String,
    signatur: String,
    /// Angesammeltes `input_json_delta` eines `tool_use`-Blocks.
    json: String,
    geschlossen: bool,
}

/// Setzt einen Anthropic-Messages-Strom (SSE) wieder zur fertigen Antwort zusammen. Reine
/// Funktionen ohne Netz; `rahmen` bekommt den JSON-Text eines `data:`-Rahmens.
#[derive(Debug, Default)]
pub struct AnthropicStromAggregat {
    id: Option<String>,
    modell: Option<String>,
    usage: Map<String, Value>,
    bloecke: BTreeMap<u64, StromBlock>,
    stop_reason: Option<String>,
    stop_details: Option<Value>,
    groesse: usize,
    inhalt: bool,
    fertig: bool,
}

impl AnthropicStromAggregat {
    #[must_use]
    pub fn neu() -> Self {
        Self::default()
    }

    /// Kam schon Inhalt (Text, Thinking oder ein Werkzeugfragment)?
    #[must_use]
    pub fn inhalt_gesehen(&self) -> bool {
        self.inhalt
    }

    /// Hat der Strom ein `stop_reason` gemeldet (`message_delta`)?
    #[must_use]
    pub fn hat_ende(&self) -> bool {
        self.stop_reason.is_some()
    }

    /// Kam `message_stop`?
    #[must_use]
    pub fn ist_fertig(&self) -> bool {
        self.fertig
    }

    fn zaehlen(&mut self, n: usize) -> Result<(), StromFehler> {
        self.groesse = self.groesse.saturating_add(n);
        if self.groesse > AGGREGAT_MAX {
            return Err(StromFehler::ZuGross);
        }
        Ok(())
    }

    fn usage_mischen(&mut self, usage: Option<&Value>) {
        if let Some(Value::Object(felder)) = usage {
            for (name, wert) in felder {
                if !wert.is_null() {
                    self.usage.insert(name.clone(), wert.clone());
                }
            }
        }
    }

    /// Verarbeitet den JSON-Inhalt eines `data`-Rahmens; liefert sichtbaren Text
    /// (nur `text_delta`, nie Thinking oder Werkzeugargumente).
    pub fn rahmen(&mut self, json_text: &str) -> Result<Option<String>, StromFehler> {
        let ereignis: Value =
            serde_json::from_str(json_text).map_err(|_| StromFehler::Ungueltig("json"))?;
        let index = ereignis.get("index").and_then(Value::as_u64);
        match ereignis.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                let nachricht = ereignis.get("message");
                self.id = nachricht
                    .and_then(|n| n.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                self.modell = nachricht
                    .and_then(|n| n.get("model"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                self.usage_mischen(nachricht.and_then(|n| n.get("usage")));
                Ok(None)
            }
            Some("content_block_start") => {
                let index = index.ok_or(StromFehler::Ungueltig("index"))?;
                let basis = ereignis
                    .get("content_block")
                    .and_then(Value::as_object)
                    .cloned()
                    .ok_or(StromFehler::Ungueltig("content_block"))?;
                self.zaehlen(64)?;
                let mut block = StromBlock {
                    basis,
                    ..StromBlock::default()
                };
                // Ein Startblock kann schon Inhalt tragen (`text`, `thinking`).
                if let Some(text) = block
                    .basis
                    .remove("text")
                    .and_then(|t| t.as_str().map(str::to_owned))
                {
                    block.text = text;
                }
                if let Some(t) = block
                    .basis
                    .remove("thinking")
                    .and_then(|t| t.as_str().map(str::to_owned))
                {
                    block.thinking = t;
                }
                if let Some(s) = block
                    .basis
                    .remove("signature")
                    .and_then(|t| t.as_str().map(str::to_owned))
                {
                    block.signatur = s;
                }
                let vorab = block.text.clone();
                self.bloecke.insert(index, block);
                if vorab.is_empty() {
                    Ok(None)
                } else {
                    self.inhalt = true;
                    Ok(Some(vorab))
                }
            }
            Some("content_block_delta") => {
                let index = index.ok_or(StromFehler::Ungueltig("index"))?;
                let delta = ereignis
                    .get("delta")
                    .ok_or(StromFehler::Ungueltig("delta"))?;
                let art = delta
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let teil = |feld: &str| {
                    delta
                        .get(feld)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned()
                };
                let (feld, wert) = match art {
                    "text_delta" => ("text", teil("text")),
                    "thinking_delta" => ("thinking", teil("thinking")),
                    "signature_delta" => ("signature", teil("signature")),
                    "input_json_delta" => ("json", teil("partial_json")),
                    // Unbekannte Deltas (kuenftige Blocktypen) aendern die Antwort nicht.
                    _ => return Ok(None),
                };
                self.zaehlen(wert.len())?;
                let block = self
                    .bloecke
                    .get_mut(&index)
                    .ok_or(StromFehler::Ungueltig("block"))?;
                match feld {
                    "text" => block.text.push_str(&wert),
                    "thinking" => block.thinking.push_str(&wert),
                    "signature" => block.signatur.push_str(&wert),
                    _ => block.json.push_str(&wert),
                }
                if feld != "signature" && !wert.is_empty() {
                    self.inhalt = true;
                }
                Ok((feld == "text" && !wert.is_empty()).then_some(wert))
            }
            Some("content_block_stop") => {
                if let Some(block) = index.and_then(|i| self.bloecke.get_mut(&i)) {
                    block.geschlossen = true;
                }
                Ok(None)
            }
            Some("message_delta") => {
                if let Some(delta) = ereignis.get("delta") {
                    if let Some(grund) = delta.get("stop_reason").and_then(Value::as_str) {
                        self.stop_reason = Some(grund.to_owned());
                    }
                    if let Some(details) = delta.get("stop_details").filter(|d| !d.is_null()) {
                        self.stop_details = Some(details.clone());
                    }
                }
                let usage = ereignis.get("usage").cloned();
                self.usage_mischen(usage.as_ref());
                Ok(None)
            }
            Some("message_stop") => {
                self.fertig = true;
                Ok(None)
            }
            Some("error") => Err(StromFehler::Fehlerrahmen(
                ereignis.get("error").cloned().unwrap_or(ereignis),
            )),
            // `ping` und kuenftige Ereignisse ohne Wirkung.
            _ => Ok(None),
        }
    }

    /// Die Antwort in der internen Form (`choices[0].message`, `anthropic_content` mit
    /// Thinking-Signaturen, `tool_calls`), wie sie [`antwort_umsetzen`] aus dem JSON-Body baut.
    /// Ein angefangener `tool_use` ohne gueltiges JSON bekommt `{}` (die Schleife verwirft
    /// Werkzeugaufrufe eines abgebrochenen Stroms).
    #[must_use]
    pub fn koerper(&self) -> Value {
        let inhalt: Vec<Value> = self
            .bloecke
            .values()
            .map(|block| {
                let mut felder = block.basis.clone();
                match felder.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        felder.insert("text".to_owned(), json!(block.text));
                    }
                    Some("thinking") => {
                        felder.insert("thinking".to_owned(), json!(block.thinking));
                        felder.insert("signature".to_owned(), json!(block.signatur));
                    }
                    Some("tool_use" | "server_tool_use") => {
                        let eingabe = if block.json.trim().is_empty() {
                            felder.get("input").cloned().filter(Value::is_object)
                        } else {
                            serde_json::from_str::<Value>(&block.json)
                                .ok()
                                .filter(Value::is_object)
                        };
                        felder.insert("input".to_owned(), eingabe.unwrap_or_else(|| json!({})));
                    }
                    _ => {}
                }
                Value::Object(felder)
            })
            .collect();
        let mut koerper = json!({
            "id": self.id,
            "model": self.modell,
            "type": "message",
            "role": "assistant",
            "content": inhalt,
            "stop_reason": self.stop_reason,
            "stop_details": self.stop_details,
            "usage": Value::Object(self.usage.clone()),
        });
        antwort_umsetzen(&mut koerper);
        koerper
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profil::{AuthArt, Protokoll, UsageArt};

    fn profil() -> AnbieterProfil {
        let mut p = AnbieterProfil::deepseek("claude-sonnet-5-5".to_owned());
        p.name = "anthropic-api".to_owned();
        p.protokoll = Protokoll::AnthropicMessages;
        p.auth = AuthArt::XApiKey;
        p.usage = UsageArt::Anthropic;
        p.anthropic_version = "2026-10-21".to_owned();
        p.cache_ttl = Some("1h".to_owned());
        p
    }

    #[test]
    fn anfrage_mit_system_werkzeugen_und_rundlauf() {
        let intern = json!({
            "model": "x", "stream": false, "tool_choice": "auto",
            "reasoning_effort": "high",
            "tools": [{"type":"function","function":{"name":"datei_lesen","description":"d",
                "parameters":{"type":"object","properties":{"pfad":{"type":"string"}}}}}],
            "messages": [
                {"role":"system","content":"Sei knapp."},
                {"role":"user","content":"Lies a.txt"},
                {"role":"assistant","content":"Ich lese.","tool_calls":[
                    {"id":"toolu_1","type":"function","function":{"name":"datei_lesen","arguments":"{\"pfad\":\"a.txt\"}"}},
                    {"id":"toolu_2","type":"function","function":{"name":"datei_lesen","arguments":"kaputt"}}],
                 "anthropic_content":[
                    {"type":"thinking","thinking":"","signature":"SIG"},
                    {"type":"text","text":"Ich lese."},
                    {"type":"tool_use","id":"toolu_1","name":"datei_lesen","input":{"pfad":"a.txt"}},
                    {"type":"tool_use","id":"toolu_2","name":"datei_lesen","input":{}}]},
                {"role":"tool","tool_call_id":"toolu_1","content":"inhalt"},
                {"role":"tool","tool_call_id":"toolu_2","content":"Fehler: nicht gefunden","is_error":true}
            ]
        });
        let wire = anfrage_umsetzen(&profil(), &intern);
        assert_eq!(wire["model"], "claude-sonnet-5-5");
        assert_eq!(wire["max_tokens"], MAX_TOKENS);
        assert!(wire.get("stream").is_none());
        assert!(wire.get("thinking").is_none());
        assert!(wire.get("temperature").is_none());
        assert_eq!(wire["output_config"], json!({"effort": "high"}));
        assert_eq!(wire["tool_choice"], json!({"type":"auto"}));
        assert_eq!(wire["tools"][0]["name"], "datei_lesen");
        assert_eq!(wire["tools"][0]["input_schema"]["type"], "object");
        assert_eq!(
            wire["tools"][0]["cache_control"],
            json!({"type":"ephemeral","ttl":"1h"})
        );
        assert_eq!(wire["system"][0]["text"], "Sei knapp.");
        assert_eq!(
            wire["system"][0]["cache_control"],
            json!({"type":"ephemeral","ttl":"1h"})
        );
        let m = wire["messages"].as_array().unwrap();
        assert_eq!(
            m.len(),
            3,
            "system raus, zwei tool-Nachrichten zu einer user-Nachricht"
        );
        assert_eq!(m[0]["role"], "user");
        // Thinking-Block unveraendert zurueck, mit Signatur.
        assert_eq!(
            m[1]["content"][0],
            json!({"type":"thinking","thinking":"","signature":"SIG"})
        );
        assert_eq!(m[1]["content"][2]["id"], "toolu_1");
        assert_eq!(m[2]["role"], "user");
        let ergebnisse = m[2]["content"].as_array().unwrap();
        assert_eq!(ergebnisse[0]["type"], "tool_result");
        assert_eq!(ergebnisse[0]["tool_use_id"], "toolu_1");
        assert!(ergebnisse[0].get("is_error").is_none());
        assert_eq!(ergebnisse[1]["is_error"], true);
        // Wandernder Haltepunkt am letzten Block: 5 Minuten (nur der System-Praefix hat 1h).
        assert_eq!(
            ergebnisse[1]["cache_control"],
            json!({"type":"ephemeral","ttl":"5m"})
        );
        assert!(ergebnisse[0].get("cache_control").is_none());
    }

    #[test]
    fn cache_control_auf_letztem_werkzeug_nur_bei_nicht_leerer_liste_und_aktivem_cache() {
        let intern = json!({
            "tools": [
                {"type":"function","function":{"name":"read_file","description":"a","parameters":{"type":"object"}}},
                {"type":"function","function":{"name":"search","description":"b","parameters":{"type":"object"}}},
                {"type":"function","function":{"name":"update_plan","description":"c","parameters":{"type":"object"}}}
            ],
            "messages": [
                {"role":"system","content":"System"},
                {"role":"user","content":"Los"}
            ]
        });
        let wire = anfrage_umsetzen(&profil(), &intern);
        let tools = wire["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 3);
        assert!(tools[0].get("cache_control").is_none());
        assert!(tools[1].get("cache_control").is_none());
        assert_eq!(
            tools[2]["cache_control"],
            json!({"type": "ephemeral", "ttl": "1h"})
        );
        assert_eq!(
            wire["system"][0]["cache_control"],
            json!({"type": "ephemeral", "ttl": "1h"})
        );
        assert_eq!(
            wire["messages"][0]["content"][0]["cache_control"],
            json!({"type": "ephemeral", "ttl": "5m"})
        );

        // Ohne cache_ttl kein cache_control auf tools.
        let mut ohne_cache = profil();
        ohne_cache.cache_ttl = None;
        let wire_ohne = anfrage_umsetzen(&ohne_cache, &intern);
        assert!(
            wire_ohne["tools"]
                .as_array()
                .unwrap()
                .iter()
                .all(|t| t.get("cache_control").is_none())
        );

        // Leere tools-Liste -> kein tools-Feld.
        let leer = json!({
            "tools": [],
            "messages": [{"role":"user","content":"hi"}]
        });
        let wire_leer = anfrage_umsetzen(&profil(), &leer);
        assert!(wire_leer.get("tools").is_none());
    }

    #[test]
    fn assistent_ohne_roh_inhalt_wird_aus_tool_calls_gebaut_und_ohne_cache_kein_haltepunkt() {
        let mut p = profil();
        p.cache_ttl = None;
        let intern = json!({"messages":[
            {"role":"user","content":"hi"},
            {"role":"assistant","content":null,"tool_calls":[
                {"id":"t1","type":"function","function":{"name":"n","arguments":"{\"a\":1}"}},
                {"id":"t2","type":"function","function":{"name":"n","arguments":"kaputt"}}]}]});
        let wire = anfrage_umsetzen(&p, &intern);
        let blocks = wire["messages"][1]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2, "kein leerer Textblock");
        assert_eq!(blocks[0]["input"], json!({"a": 1}));
        assert_eq!(blocks[1]["input"], json!({}));
        assert!(wire.to_string().find("cache_control").is_none());
        assert!(wire.get("tools").is_none() && wire.get("tool_choice").is_none());
        assert!(wire.get("output_config").is_none());
    }

    #[test]
    fn antwort_mit_thinking_text_und_tool_use() {
        let mut koerper = json!({
            "id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-5-5",
            "content":[
                {"type":"thinking","thinking":"","signature":"SIG"},
                {"type":"text","text":"Ich "},{"type":"text","text":"lese."},
                {"type":"tool_use","id":"toolu_1","name":"datei_lesen","input":{"pfad":"a"}}],
            "stop_reason":"tool_use",
            "usage":{"input_tokens":10,"output_tokens":5}});
        antwort_umsetzen(&mut koerper);
        let m = &koerper["choices"][0]["message"];
        assert_eq!(koerper["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(m["content"], "Ich lese.");
        assert_eq!(m["tool_calls"][0]["id"], "toolu_1");
        assert_eq!(m["tool_calls"][0]["function"]["name"], "datei_lesen");
        let args: Value = serde_json::from_str(
            m["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(args, json!({"pfad":"a"}));
        assert_eq!(m["anthropic_content"][0]["signature"], "SIG");
        assert_eq!(koerper["id"], "msg_1");
        assert_eq!(koerper["usage"]["output_tokens"], 5);
    }

    #[test]
    fn stop_gruende_und_abgeschnittene_werkzeugaufrufe() {
        for (stop, erwartet) in [
            ("end_turn", "stop"),
            ("stop_sequence", "stop"),
            ("refusal", "content_filter"),
            ("model_context_window_exceeded", "context_length_exceeded"),
        ] {
            let mut k = json!({"content":[{"type":"text","text":"x"}],"stop_reason":stop,
                "stop_details":{"category":"cyber"}});
            assert!(antwort_umsetzen(&mut k));
            assert_eq!(k["stop_details"]["category"], "cyber");
            assert_eq!(k["choices"][0]["finish_reason"], erwartet, "{stop}");
        }
        // Abgeschnittene Antwort: der tool_use-Block bleibt (Rundlauf, Signatur), `length`.
        let mut k = json!({"content":[
            {"type":"text","text":"abgebr"},
            {"type":"tool_use","id":"t","name":"n","input":{}}],"stop_reason":"max_tokens"});
        assert!(antwort_umsetzen(&mut k));
        assert_eq!(k["choices"][0]["finish_reason"], "length");
        assert_eq!(k["choices"][0]["message"]["tool_calls"][0]["id"], "t");
        assert_eq!(
            k["choices"][0]["message"]["anthropic_content"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(k["stop_reason"], "max_tokens");
    }

    #[test]
    fn body_ohne_content_bleibt_unveraendert() {
        let mut k = json!({"type":"error","error":{"type":"x"}});
        let vorher = k.clone();
        assert!(!antwort_umsetzen(&mut k));
        assert_eq!(k, vorher);
        // Auch eine OpenAI-foermige Antwort ist keine Messages-Antwort.
        let mut o = json!({"choices":[{"message":{"role":"assistant","content":"x"}}]});
        assert!(!antwort_umsetzen(&mut o));
    }

    #[test]
    fn konvertiert_image_url_zu_anthropic_image_und_setzt_kein_cache_control_auf_bilder() {
        let intern = json!({
            "messages": [
                {"role": "system", "content": "System"},
                {"role": "user", "content": [
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}},
                    {"type": "text", "text": "Was siehst du?"}
                ]}
            ]
        });
        let wire = anfrage_umsetzen(&profil(), &intern);
        let bloecke = wire["messages"][0]["content"].as_array().unwrap();
        assert_eq!(bloecke.len(), 2);
        assert_eq!(
            bloecke[0],
            json!({
                "type": "image",
                "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}
            })
        );
        assert!(bloecke[0].get("cache_control").is_none());
        assert_eq!(bloecke[1]["type"], "text");
        assert_eq!(bloecke[1]["text"], "Was siehst du?");
        assert_eq!(
            bloecke[1]["cache_control"],
            json!({"type": "ephemeral", "ttl": "5m"})
        );

        // Auch wenn ein Bild am Ende steht, darf cache_control nie auf den image-Block.
        let nur_bild = json!({
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "Vorweg"},
                    {"type": "image_url", "image_url": {"url": "data:image/webp;base64,UklGRg=="}}
                ]}
            ]
        });
        let wire2 = anfrage_umsetzen(&profil(), &nur_bild);
        let bloecke2 = wire2["messages"][0]["content"].as_array().unwrap();
        assert_eq!(bloecke2[1]["type"], "image");
        assert!(bloecke2[1].get("cache_control").is_none());
        assert_eq!(
            bloecke2[0]["cache_control"],
            json!({"type": "ephemeral", "ttl": "5m"})
        );
    }

    #[test]
    fn harness_hinweis_nach_tool_ergebnis_wird_in_dieselbe_user_nachricht_gemergt() {
        let intern = json!({
            "messages": [
                {"role": "system", "content": "System"},
                {"role": "user", "content": "Aufgabe"},
                {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "replace_file", "arguments": "{\"path\":\"a.txt\"}"}
                    }]
                },
                {"role": "tool", "tool_call_id": "call_1", "content": "Fehler: old kommt nicht vor", "is_error": true},
                {"role": "user", "content": "[HARNESS-HINWEIS: Wiederholter Fehlschlag erkannt.]"}
            ]
        });
        let wire = anfrage_umsetzen(&profil(), &intern);
        let msgs = wire["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3, "messages: {msgs:?}");
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[2]["role"], "user");
        let bloecke = msgs[2]["content"].as_array().unwrap();
        assert_eq!(bloecke.len(), 2);
        assert_eq!(bloecke[0]["type"], "tool_result");
        assert_eq!(bloecke[0]["is_error"], json!(true));
        assert_eq!(bloecke[1]["type"], "text");
        assert!(
            bloecke[1]["text"]
                .as_str()
                .unwrap()
                .contains("[HARNESS-HINWEIS:")
        );
    }

    #[test]
    fn tool_result_reicht_text_und_bilder_gemischt_durch() {
        let intern = json!({
            "messages": [
                {"role": "user", "content": "Mach einen Screenshot"},
                {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "toolu_img_1",
                        "type": "function",
                        "function": {"name": "mcp__desktop__screenshot", "arguments": "{}"}
                    }]
                },
                {
                    "role": "tool",
                    "tool_call_id": "toolu_img_1",
                    "content": [
                        {"type": "text", "text": "Screenshot erstellt"},
                        {"type": "image", "mimeType": "IMAGE/PNG", "data": "iVBORw0KGgo="},
                        {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,/9j/"}},
                        {
                            "type": "image",
                            "source": {"type": "base64", "media_type": "image/webp", "data": "UklGRg=="}
                        }
                    ]
                }
            ]
        });
        let wire = anfrage_umsetzen(&profil(), &intern);
        let tr = &wire["messages"][2]["content"][0];
        assert_eq!(tr["type"], "tool_result");
        assert_eq!(tr["tool_use_id"], "toolu_img_1");
        assert_eq!(
            tr["cache_control"],
            json!({"type": "ephemeral", "ttl": "5m"})
        );
        let inhalt = tr["content"].as_array().unwrap();
        assert_eq!(inhalt.len(), 4);
        assert_eq!(
            inhalt[0],
            json!({"type": "text", "text": "Screenshot erstellt"})
        );
        assert_eq!(
            inhalt[1],
            json!({
                "type": "image",
                "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}
            })
        );
        assert_eq!(
            inhalt[2],
            json!({
                "type": "image",
                "source": {"type": "base64", "media_type": "image/jpeg", "data": "/9j/"}
            })
        );
        assert_eq!(
            inhalt[3],
            json!({
                "type": "image",
                "source": {"type": "base64", "media_type": "image/webp", "data": "UklGRg=="}
            })
        );
        assert!(inhalt[1].get("cache_control").is_none());
    }

    #[test]
    fn tool_result_nur_bild_wird_als_content_array_gesendet() {
        let intern = json!({
            "messages": [
                {"role": "user", "content": "Zeig das Bild"},
                {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [
                        {"id": "toolu_a", "type": "function", "function": {"name": "shot_a", "arguments": "{}"}},
                        {"id": "toolu_b", "type": "function", "function": {"name": "shot_b", "arguments": "{}"}}
                    ]
                },
                {
                    "role": "tool",
                    "tool_call_id": "toolu_a",
                    "content": [
                        {"type": "image", "mimeType": "image/gif", "data": "R0lGODlh"}
                    ]
                },
                {
                    "role": "tool",
                    "tool_call_id": "toolu_b",
                    "content": [
                        {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}}
                    ]
                }
            ]
        });
        let wire = anfrage_umsetzen(&profil(), &intern);
        let ergebnisse = wire["messages"][2]["content"].as_array().unwrap();
        assert_eq!(ergebnisse.len(), 2);
        assert_eq!(
            ergebnisse[0]["content"],
            json!([{
                "type": "image",
                "source": {"type": "base64", "media_type": "image/gif", "data": "R0lGODlh"}
            }])
        );
        assert_eq!(
            ergebnisse[1]["content"],
            json!([{
                "type": "image",
                "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}
            }])
        );
    }

    #[test]
    fn tool_result_ungueltiger_mime_base64_und_fremdquellen_sicher_behandelt() {
        let boeser_mime = format!("image/svg+xml\r\n<script>{}", "x".repeat(100));
        let intern = json!({
            "messages": [
                {"role": "user", "content": "Pruefe"},
                {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{"id": "toolu_bad", "type": "function", "function": {"name": "t", "arguments": "{}"}}]
                },
                {
                    "role": "tool",
                    "tool_call_id": "toolu_bad",
                    "content": [
                        {"type": "image", "mimeType": boeser_mime, "data": "PHN2Zy8+"},
                        {"type": "image_url", "image_url": {"url": "data:application/pdf;base64,JVBERi0="}},
                        {"type": "image", "mimeType": "image/png", "data": "%%%nicht-base64%%%"},
                        {"type": "image", "mimeType": "image/png", "data": ""},
                        {"type": "image", "source": {"type": "url", "url": "http://127.0.0.1/secret"}},
                        {"type": "image_url", "image_url": {"url": "data:image/png,ohne-base64"}},
                        {"type": "image_url", "image_url": {"url": "[bild:image/png,16B,sha256:01234567]"}}
                    ]
                }
            ]
        });
        let wire = anfrage_umsetzen(&profil(), &intern);
        let inhalt = wire["messages"][2]["content"][0]["content"]
            .as_array()
            .unwrap();
        assert_eq!(inhalt.len(), 7);
        for block in inhalt {
            assert_eq!(
                block["type"], "text",
                "ungueltige Bilder nie als image senden: {block}"
            );
            let text = block["text"].as_str().unwrap();
            assert!(
                !text.chars().any(char::is_control),
                "keine Steuerzeichen: {text:?}"
            );
        }
        assert!(
            inhalt[0]["text"]
                .as_str()
                .unwrap()
                .contains("nicht unterstuetzter Medientyp")
        );
        assert!(inhalt[0]["text"].as_str().unwrap().len() < 128);
        assert!(
            inhalt[1]["text"]
                .as_str()
                .unwrap()
                .contains("application/pdf")
        );
        assert!(
            inhalt[2]["text"]
                .as_str()
                .unwrap()
                .contains("ungueltige Base64-Daten")
        );
        assert!(
            inhalt[3]["text"]
                .as_str()
                .unwrap()
                .contains("leere Base64-Daten")
        );
        assert!(
            inhalt[4]["text"]
                .as_str()
                .unwrap()
                .contains("nur Base64-Quelle unterstuetzt")
        );
        assert!(
            inhalt[5]["text"]
                .as_str()
                .unwrap()
                .contains("ungueltige Daten-URI")
        );
        assert_eq!(inhalt[6]["text"], "[bild:image/png,16B,sha256:01234567]");
    }

    #[test]
    fn tool_result_bild_groessengrenzen() {
        let unter = base64::engine::general_purpose::STANDARD.encode(vec![0u8; MAX_BILD_BYTES - 1]);
        let genau = base64::engine::general_purpose::STANDARD.encode(vec![0u8; MAX_BILD_BYTES]);
        let drueber =
            base64::engine::general_purpose::STANDARD.encode(vec![0u8; MAX_BILD_BYTES + 1]);
        let riesig = "A".repeat(MAX_BILD_B64_BYTES + 4);

        let intern = json!({
            "messages": [
                {"role": "user", "content": "Groessen"},
                {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{"id": "toolu_sz", "type": "function", "function": {"name": "t", "arguments": "{}"}}]
                },
                {
                    "role": "tool",
                    "tool_call_id": "toolu_sz",
                    "content": [
                        {"type": "image", "mimeType": "image/png", "data": unter},
                        {"type": "image", "mimeType": "image/png", "data": genau},
                        {"type": "image", "mimeType": "image/png", "data": drueber},
                        {"type": "image", "mimeType": "image/png", "data": riesig}
                    ]
                }
            ]
        });
        let wire = anfrage_umsetzen(&profil(), &intern);
        let inhalt = wire["messages"][2]["content"][0]["content"]
            .as_array()
            .unwrap();
        assert_eq!(inhalt.len(), 4);
        assert_eq!(inhalt[0]["type"], "image");
        assert_eq!(inhalt[1]["type"], "image");
        assert_eq!(inhalt[2]["type"], "text");
        assert!(
            inhalt[2]["text"]
                .as_str()
                .unwrap()
                .contains("groesser als 5 MiB")
        );
        assert_eq!(inhalt[3]["type"], "text");
        assert!(
            inhalt[3]["text"]
                .as_str()
                .unwrap()
                .contains("groesser als 5 MiB")
        );
    }

    fn strom(ereignisse: &[Value]) -> (AnthropicStromAggregat, String) {
        let mut agg = AnthropicStromAggregat::neu();
        let mut sichtbar = String::new();
        for e in ereignisse {
            if let Some(t) = agg.rahmen(&e.to_string()).unwrap() {
                sichtbar.push_str(&t);
            }
        }
        (agg, sichtbar)
    }

    #[test]
    fn strom_mit_thinking_text_und_werkzeug_wird_zur_internen_antwort() {
        let (agg, sichtbar) = strom(&[
            json!({"type":"message_start","message":{"id":"msg_1","model":"claude-sonnet-5-5",
                "usage":{"input_tokens":10,"cache_read_input_tokens":5,"cache_creation_input_tokens":0,"output_tokens":1}}}),
            json!({"type":"ping"}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"geheim "}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"denken"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"SIG"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Ich "}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"lese."}}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_1","name":"read_file","input":{}}}),
            json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"pa"}}),
            json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"th\":\"a.txt\"}"}}),
            json!({"type":"content_block_stop","index":2}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use","stop_details":null},"usage":{"output_tokens":42}}),
            json!({"type":"message_stop"}),
        ]);
        assert_eq!(
            sichtbar, "Ich lese.",
            "Thinking und Werkzeugargumente bleiben unsichtbar"
        );
        assert!(agg.ist_fertig() && agg.hat_ende() && agg.inhalt_gesehen());
        let k = agg.koerper();
        assert_eq!(k["id"], "msg_1");
        assert_eq!(k["choices"][0]["finish_reason"], "tool_calls");
        let m = &k["choices"][0]["message"];
        assert_eq!(m["content"], "Ich lese.");
        assert_eq!(m["tool_calls"][0]["id"], "toolu_1");
        assert_eq!(
            m["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"a.txt\"}"
        );
        assert_eq!(m["anthropic_content"][0]["thinking"], "geheim denken");
        assert_eq!(m["anthropic_content"][0]["signature"], "SIG");
        assert_eq!(k["usage"]["input_tokens"], 10);
        assert_eq!(k["usage"]["cache_read_input_tokens"], 5);
        assert_eq!(k["usage"]["output_tokens"], 42);
    }

    #[test]
    fn strom_fehlerrahmen_groesse_und_abbruch() {
        let mut agg = AnthropicStromAggregat::neu();
        let fehler = agg.rahmen(
            &json!({"type":"error","error":{"type":"overloaded_error","message":"busy"}})
                .to_string(),
        );
        assert!(
            matches!(fehler, Err(StromFehler::Fehlerrahmen(ref w)) if w["type"] == "overloaded_error")
        );
        assert!(matches!(
            agg.rahmen("kein json"),
            Err(StromFehler::Ungueltig(_))
        ));

        // Abbruch nach dem ersten Text: Teiltext steht im Koerper, angefangenes JSON wird {}.
        let (agg, sichtbar) = strom(&[
            json!({"type":"message_start","message":{"id":"m","model":"x","usage":{}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"halb"}}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"t","name":"n","input":{}}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"a\":"}}),
        ]);
        assert_eq!(sichtbar, "halb");
        assert!(!agg.ist_fertig() && !agg.hat_ende());
        let k = agg.koerper();
        assert_eq!(k["choices"][0]["message"]["content"], "halb");
        assert_eq!(
            k["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
            "{}"
        );

        // Grenze des Aggregats.
        let mut gross = AnthropicStromAggregat::neu();
        gross
            .rahmen(&json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}).to_string())
            .unwrap();
        let stueck = "x".repeat(1024 * 1024);
        let mut ergebnis = Ok(None);
        for _ in 0..12 {
            ergebnis = gross.rahmen(
                &json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":stueck}}).to_string(),
            );
            if ergebnis.is_err() {
                break;
            }
        }
        assert!(matches!(ergebnis, Err(StromFehler::ZuGross)));
    }

    #[test]
    fn anfrage_mit_strom_setzt_stream_und_hoehere_grenze() {
        let intern = json!({"model":"x","stream":true,"stream_options":{"include_usage":true},
            "messages":[{"role":"user","content":"hi"}]});
        let wire = anfrage_umsetzen(&profil(), &intern);
        assert_eq!(wire["stream"], true);
        assert_eq!(wire["max_tokens"], MAX_TOKENS_STROM);
        assert!(wire.get("stream_options").is_none());
    }
}
