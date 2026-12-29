//! Nachrichtenbau, Antwortzerlegung, Werkzeugdefinitionen und System-Prompts.

use base64::Engine as _;
use serde_json::{Map, Value, json};

use kalnor_protocol::ereignis::Nutzung;
use kalnor_protocol::{FehlerKlasse, Wert};

use crate::client::ApiAntwort;
use crate::fehler::ProviderFehler;
use crate::profil::{
    AnbieterProfil, Protokoll, ReasoningRegel, TokenGrenzFeld, ToolMessageForm, Zugriff,
};

use super::zaehler::tokenzaehler;
use super::{BildEingabe, ProviderLaufSpez};

pub(super) fn user_nachricht(prompt: &str, bilder: &[BildEingabe]) -> Value {
    if bilder.is_empty() {
        return json!({"role": "user", "content": prompt});
    }
    let mut teile = Vec::with_capacity(bilder.len() + 1);
    for bild in bilder {
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bild.daten);
        let url = format!("data:{};base64,{b64}", bild.mime);
        teile.push(json!({
            "type": "image_url",
            "image_url": {"url": url},
        }));
    }
    teile.push(json!({"type": "text", "text": prompt}));
    json!({"role": "user", "content": teile})
}

/// Maskierte Bild-Eintraege (`[bild:...]`) aus einer geladenen Session duerfen in einem
/// Folgeauftrag nicht als `image_url` an das Modell gehen, sondern als Text-Hinweis.
pub(super) fn verlauf_maskierte_bilder_als_text(verlauf: &mut [Value]) {
    for nachricht in verlauf {
        let Some(teile) = nachricht.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        for teil in teile {
            if teil.get("type").and_then(Value::as_str) == Some("image_url")
                && let Some(url) = teil.pointer("/image_url/url").and_then(Value::as_str)
                && !url.starts_with("data:")
            {
                let hinweis = url.to_owned();
                *teil = json!({"type": "text", "text": hinweis});
            }
        }
    }
}

/// Fehlertext fuer einen Werkzeugaufruf, dessen Antwort an der Ausgabegrenze abgeschnitten wurde.
pub(super) const ABGESCHNITTEN_ERGEBNIS: &str = "Output truncated; please respond more concisely";

/// Text, mit dem ein nie beantworteter Werkzeugaufruf im Verlauf abgeschlossen wird.
pub(super) const ABGEBROCHEN_ERGEBNIS: &str =
    "aborted: run ended before the tool returned a result.";

/// Schliesst Werkzeugaufrufe der letzten Assistenten-Nachricht ohne Ergebnis
/// mit einem Ergebnis "abgebrochen" ab; die API der Anbieter lehnt einen
/// Verlauf mit offenen Aufrufen sonst ab.
pub(super) fn schliesse_offene_aufrufe(profil: &AnbieterProfil, nachrichten: &mut Vec<Value>) {
    let Some(index) = nachrichten
        .iter()
        .rposition(|nachricht| nachricht.get("role").and_then(Value::as_str) == Some("assistant"))
    else {
        return;
    };
    let aufrufe = nachrichten[index]
        .get("tool_calls")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let beantwortet: Vec<String> = nachrichten[index + 1..]
        .iter()
        .filter(|nachricht| nachricht.get("role").and_then(Value::as_str) == Some("tool"))
        .filter_map(|nachricht| nachricht.get("tool_call_id").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    for aufruf in &aufrufe {
        let call_id = aufruf.get("id").and_then(Value::as_str).unwrap_or_default();
        if beantwortet.iter().any(|id| id == call_id) {
            continue;
        }
        let name = aufruf
            .pointer("/function/name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        nachrichten.push(werkzeug_nachricht(
            profil,
            call_id,
            name,
            ABGEBROCHEN_ERGEBNIS,
            true,
        ));
    }
}

pub(super) fn json_wert_typ(wert: &Value) -> &'static str {
    match wert {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub(super) fn pruefe_werkzeug_argumente(aufruf: &Value) -> Result<Value, String> {
    match aufruf.pointer("/function/arguments") {
        None | Some(Value::Null) => Ok(Value::Object(Map::new())),
        Some(Value::String(text)) => {
            if text.trim().is_empty() {
                return Ok(Value::Object(Map::new()));
            }
            match serde_json::from_str::<Value>(text) {
                Ok(wert @ Value::Object(_)) => Ok(wert),
                Ok(anderer) => Err(format!(
                    "expected a JSON object, got: {}",
                    json_wert_typ(&anderer)
                )),
                Err(fehler) => Err(fehler.to_string()),
            }
        }
        Some(anderer) => Err(format!(
            "expected a JSON string containing an object, got: {}",
            json_wert_typ(anderer)
        )),
    }
}

pub(super) fn parameter_hinweis(tools: &Value, name: &str) -> Option<String> {
    let liste = tools.as_array()?;
    let werkzeug = liste
        .iter()
        .find(|eintrag| eintrag.pointer("/function/name").and_then(Value::as_str) == Some(name))?;
    let params = werkzeug.pointer("/function/parameters");
    let required: Vec<&str> = params
        .and_then(|p| p.get("required"))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let Some(props) = params
        .and_then(|p| p.get("properties"))
        .and_then(Value::as_object)
    else {
        return Some("no parameters ({})".to_owned());
    };
    if props.is_empty() {
        return Some("no parameters ({})".to_owned());
    }
    let felder: Vec<String> = props
        .keys()
        .map(|schluessel| {
            if required.contains(&schluessel.as_str()) {
                format!("{schluessel} (required)")
            } else {
                schluessel.clone()
            }
        })
        .collect();
    Some(felder.join(", "))
}

pub(super) fn ungueltiges_json_meldung(tools: &Value, name: &str, fehler: &str) -> String {
    match parameter_hinweis(tools, name) {
        Some(hinweis) => format!(
            "Invalid argument JSON for tool '{name}': {fehler}. \
             Expected a JSON object with parameters: {hinweis}. \
             Please call '{name}' again with a valid JSON object."
        ),
        None => format!(
            "Invalid argument JSON for tool '{name}': {fehler}. \
             Tool '{name}' is unknown. \
             Please call a known tool again with a valid JSON object."
        ),
    }
}

pub(super) fn assistent_nachricht(profil: &AnbieterProfil, message: &Value) -> Value {
    match profil.reasoning {
        ReasoningRegel::NachrichtUnveraendert => message.clone(),
        ReasoningRegel::ReasoningContentMitsenden => {
            let mut nachricht = Map::new();
            nachricht.insert("role".to_owned(), json!("assistant"));
            nachricht.insert(
                "content".to_owned(),
                message.get("content").cloned().unwrap_or(Value::Null),
            );
            if let Some(reasoning) = message.get("reasoning_content") {
                nachricht.insert("reasoning_content".to_owned(), reasoning.clone());
            }
            nachricht.insert(
                "tool_calls".to_owned(),
                message.get("tool_calls").cloned().unwrap_or(Value::Null),
            );
            Value::Object(nachricht)
        }
        ReasoningRegel::NichtAusgeben => {
            let mut nachricht = Map::new();
            nachricht.insert("role".to_owned(), json!("assistant"));
            nachricht.insert("content".to_owned(), json!(inhalt_ohne_think(message)));
            nachricht.insert(
                "tool_calls".to_owned(),
                message.get("tool_calls").cloned().unwrap_or(Value::Null),
            );
            Value::Object(nachricht)
        }
    }
}

/// Text einer Antwort fuer `assistant_text`; beim lokalen Profil wird
/// `<think>...</think>` defensiv aus `content` entfernt.
pub(super) fn inhalt_fuer_assistent_text(profil: &AnbieterProfil, message: &Value) -> String {
    if matches!(profil.reasoning, ReasoningRegel::NichtAusgeben) {
        inhalt_ohne_think(message)
    } else {
        message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }
}

/// `content` ohne `<think>...</think>`-Bloecke.
pub(super) fn inhalt_ohne_think(message: &Value) -> String {
    let text = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    think_entfernen(text)
}

/// Entfernt alle `<think>...</think>`-Bloecke; ein ungeschlossenes
/// `<think>` verwirft den Rest.
pub(super) fn think_entfernen(text: &str) -> String {
    let mut ergebnis = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<think>") {
        ergebnis.push_str(&rest[..start]);
        let nach_start = &rest[start + "<think>".len()..];
        match nach_start.find("</think>") {
            Some(ende) => rest = &nach_start[ende + "</think>".len()..],
            None => return ergebnis,
        }
    }
    ergebnis.push_str(rest);
    ergebnis
}

pub(super) fn werkzeug_nachricht(
    profil: &AnbieterProfil,
    call_id: &str,
    name: &str,
    inhalt: &str,
    fehler: bool,
) -> Value {
    let mut nachricht = Map::new();
    nachricht.insert("role".to_owned(), json!("tool"));
    // Nur `anthropic_messages` kennt `is_error`; `openai_chat`-Bodies bleiben unveraendert.
    if profil.protokoll == Protokoll::AnthropicMessages {
        nachricht.insert("is_error".to_owned(), json!(fehler));
    }
    nachricht.insert("tool_call_id".to_owned(), json!(call_id));
    if matches!(profil.tool_message_form, ToolMessageForm::NameUndToolCallId) {
        nachricht.insert("name".to_owned(), json!(name));
    }
    nachricht.insert("content".to_owned(), json!(inhalt));
    Value::Object(nachricht)
}

/// `strom`: `Some(include_usage)` fragt einen Strom an (`stream:true`, optional mit
/// `stream_options.include_usage`), `None` die fertige Antwort.
pub(super) fn anfrage_koerper(
    profil: &AnbieterProfil,
    nachrichten: &[Value],
    tools: &Value,
    strom: Option<bool>,
) -> Value {
    let mut koerper = Map::new();
    koerper.insert("model".to_owned(), json!(profil.modell));
    koerper.insert("messages".to_owned(), json!(nachrichten));
    if tools.as_array().is_none_or(|liste| !liste.is_empty()) {
        koerper.insert("tools".to_owned(), tools.clone());
        koerper.insert("tool_choice".to_owned(), json!("auto"));
    }
    koerper.insert("stream".to_owned(), json!(strom.is_some()));
    if strom == Some(true) && profil.protokoll != Protokoll::AnthropicMessages {
        koerper.insert("stream_options".to_owned(), json!({"include_usage": true}));
    }
    if let Some(stufe) = &profil.reasoning_effort {
        if stufe == "off" && profil.protokoll == Protokoll::OpenAiChat {
            koerper.insert("reasoning_effort".to_owned(), json!("none"));
            if profil.server_art.as_deref() == Some("llamacpp") {
                koerper.insert(
                    "chat_template_kwargs".to_owned(),
                    json!({"enable_thinking": false}),
                );
            }
        } else {
            koerper.insert("reasoning_effort".to_owned(), json!(stufe));
        }
    }
    match profil.token_grenzfeld {
        TokenGrenzFeld::Kein => {}
        TokenGrenzFeld::MaxTokens => {
            koerper.insert("max_tokens".to_owned(), Value::Null);
        }
        TokenGrenzFeld::MaxCompletionTokens => {
            koerper.insert("max_completion_tokens".to_owned(), Value::Null);
        }
    }
    Value::Object(koerper)
}

pub(super) fn zerlege_antwort(
    antwort: &ApiAntwort,
) -> (Option<Value>, Value, String, Wert<String>) {
    let id = antwort
        .koerper
        .get("id")
        .and_then(Value::as_str)
        .filter(|wert| !wert.is_empty())
        .map(|wert| Wert::Bekannt(wert.to_owned()))
        .unwrap_or(Wert::Unbekannt);
    let modell = antwort
        .koerper
        .get("model")
        .and_then(Value::as_str)
        .filter(|wert| !wert.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "unknown".to_owned());
    let usage = antwort
        .koerper
        .get("usage")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let message = antwort.koerper.pointer("/choices/0/message").cloned();
    (message, usage, modell, id)
}

/// `finish_reason: content_filter`: der Anbieter hat die Antwort wegen einer Inhaltsregel
/// abgebrochen.
pub(super) fn ist_inhaltsfilter(antwort: &ApiAntwort) -> bool {
    antwort
        .koerper
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        == Some("content_filter")
}

/// Fehler fuer eine Antwort mit Inhaltsfilter; die Kosten stehen bereits im Ledger. Bei
/// `anthropic_messages` (`stop_reason: refusal`) steht die Kategorie aus `stop_details` im
/// Code (`refusal:<kategorie>`), nur wenn sie aus `[a-z0-9_-]` besteht (kein Freitext aus der Antwort).
pub(super) fn inhaltsfilter_fehler(antwort: &ApiAntwort) -> ProviderFehler {
    let refusal = antwort.koerper.get("stop_reason").and_then(Value::as_str) == Some("refusal");
    let kategorie = antwort
        .koerper
        .pointer("/stop_details/category")
        .and_then(Value::as_str)
        .filter(|k| {
            !k.is_empty()
                && k.len() <= 40
                && k.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        });
    let code = if refusal {
        kategorie.map_or_else(|| "refusal".to_owned(), |k| format!("refusal:{k}"))
    } else {
        "content_filter".to_owned()
    };
    let detail = code.clone();
    ProviderFehler::Http {
        status: antwort.status,
        code: Some(code),
        detail,
        klasse: FehlerKlasse::Policy,
        retry_after: None,
    }
}

/// `usage` mit unbekannten Zaehlern fuer eine Anfrage, deren Antwort fehlt (Zeitueberschreitung
/// nach dem Senden): moeglicherweise berechnet, Kosten unbekannt.
pub(super) fn unbekannte_nutzung(profil: &AnbieterProfil, duration_ms: u64, raw: Value) -> Nutzung {
    let zaehler = tokenzaehler(profil, &json!({}));
    Nutzung {
        input_tokens: zaehler.input_uncached,
        output_tokens: zaehler.output,
        cache_read_tokens: zaehler.cache_read,
        cache_write_tokens: zaehler.cache_write,
        reasoning_tokens: zaehler.reasoning,
        cost_micro_usd: Wert::Unbekannt,
        models: vec![profil.modell.clone()],
        provider: profil.name.clone(),
        provider_request_id: Wert::Unbekannt,
        raw,
        duration_ms: Some(Wert::Bekannt(duration_ms)),
    }
}

/// Das teurere von zwei Modellen nach der eingebetteten Preistabelle (Summe der groessten
/// Preise von Eingabe, Cache-Schreiben und Ausgabe ueber alle Fenster); `None`, wenn eines der
/// beiden fehlt.
pub(super) fn teureres_modell(provider: &str, a: &str, b: &str) -> Option<String> {
    let tabelle = kalnor_ledger::preise::PreisTabelle::eingebettet().ok()?;
    let gewicht = |name: &str| -> Option<u128> {
        let eintrag = tabelle.finde_eintrag(provider, name)?;
        eintrag
            .fenster
            .iter()
            .map(|f| {
                let preis = |wert: &Wert<u64>| wert.bekannt().copied();
                Some(
                    u128::from(preis(&f.input_uncached_micro_usd_per_mtok)?)
                        + u128::from(preis(&f.cache_write_micro_usd_per_mtok)?)
                        + u128::from(preis(&f.output_micro_usd_per_mtok)?),
                )
            })
            .try_fold(0_u128, |max, w| Some(max.max(w?)))
    };
    Some(if gewicht(a)? >= gewicht(b)? { a } else { b }.to_owned())
}

/// Modell, mit dem eine Antwort verbucht wird: weicht das gemeldete Modell vom angefragten ab
/// (Alias, Umleitung), gilt bei `anthropic_messages` das teurere der beiden; fehlt der Preis
/// eines der beiden, bleiben beide stehen (Kosten dann unbekannt).
pub(super) fn verbuchtes_modell(profil: &AnbieterProfil, gemeldet: String) -> Vec<String> {
    if profil.protokoll != Protokoll::AnthropicMessages
        || gemeldet == "unknown"
        || gemeldet == profil.modell
    {
        return vec![gemeldet];
    }
    match teureres_modell("anthropic", &gemeldet, &profil.modell) {
        Some(modell) => vec![modell],
        None => vec![gemeldet, profil.modell.clone()],
    }
}

pub(super) const AGENTS_GUIDE_MAX_BYTES: usize = 8 * 1024;

pub(super) fn lade_datei_begrenzt(pfad: &std::path::Path, bezeichnung: &str) -> Option<String> {
    let meta = std::fs::symlink_metadata(pfad).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let roh = std::fs::read_to_string(pfad).ok()?;
    let getrimmt = roh.trim();
    if getrimmt.is_empty() {
        return None;
    }
    let (ausschnitt, gekuerzt) = if getrimmt.len() > AGENTS_GUIDE_MAX_BYTES {
        let mut schnitt = AGENTS_GUIDE_MAX_BYTES;
        while schnitt > 0 && !getrimmt.is_char_boundary(schnitt) {
            schnitt -= 1;
        }
        (&getrimmt[..schnitt], true)
    } else {
        (getrimmt, false)
    };
    let mut gefiltert = kalnor_security::filtern(ausschnitt).trim().to_owned();
    if gefiltert.is_empty() {
        return None;
    }
    if gekuerzt {
        gefiltert.push_str(&format!("\n[... {bezeichnung} truncated at 8 KiB]"));
    }
    Some(gefiltert)
}

pub(super) fn lade_projekt_guide(cwd: &std::path::Path) -> Option<String> {
    lade_datei_begrenzt(&cwd.join("AGENTS.md"), "AGENTS.md")
}

pub(super) fn lade_ui_profil_guide(cwd: &std::path::Path) -> Option<String> {
    lade_datei_begrenzt(&cwd.join(".kalnor/ui-profile.json"), "ui-profile.json")
}

/// Prueft, ob grosse Ausgaben dieses Werkzeugs beim Entstehen auf Platte ausgelagert
/// werden sollen (Shell-Befehle sowie MCP-Werkzeugaufrufe, nicht aber `mcp_schema`/Skills/Wissen).
pub(super) fn ist_spill_werkzeug(name: &str, ist_erweiterung: bool) -> bool {
    if name == "execute_command" {
        return true;
    }
    ist_erweiterung && (name == "mcp_call" || name.starts_with("mcp__"))
}

/// Prueft konservativ, ob ein Nutzerprompt UI-/Frontend-Bezug hat.
/// Verhindert bei kompakten lokalen Profilen unnötige Token-Kosten durch
/// `.kalnor/ui-profile.json` bei reinen Backend-/CLI-/Daten-Aufgaben.
pub(super) fn prompt_ist_ui_relevant(prompt: &str) -> bool {
    const STICHWOERTER: &[&str] = &[
        "ui",
        "css",
        "html",
        "layout",
        "button",
        "theme",
        "design",
        "frontend",
        "component",
        "web",
        "dialog",
        "modal",
        "sidebar",
        "icon",
        "style",
        "color",
        "font",
        "tailwind",
        "react",
        "vue",
        "svelte",
        "flutter",
        "wpf",
        "oberflaeche",
        "oberfläche",
        "ansicht",
        "screen",
        "widget",
    ];
    let klein = prompt.to_lowercase();
    klein
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .any(|wort| !wort.is_empty() && STICHWOERTER.contains(&wort))
}

pub(super) fn system_nachricht(
    cwd: &std::path::Path,
    zugriff: Zugriff,
    standards_guide: Option<&str>,
    ui_profil_einbinden: bool,
    kompakt: bool,
) -> String {
    if zugriff == Zugriff::Kein {
        return "You are a helpful assistant in a text-only conversation. You have no \
                tools and no access to files or commands. Respond concisely."
            .to_owned();
    }
    let werkzeuge = if kompakt {
        match zugriff {
            Zugriff::Kein | Zugriff::Lesen => "read_file, find_files, and search",
            Zugriff::Schreiben => "read_file, find_files, search, write_file, and replace_file",
            Zugriff::Ausfuehren => "read_file, write_file, replace_file, and execute_command",
        }
    } else {
        match zugriff {
            Zugriff::Kein | Zugriff::Lesen => {
                "read_file, list_directory, find_files, repo_map, search, and update_plan"
            }
            Zugriff::Schreiben => {
                "read_file, list_directory, find_files, repo_map, search, update_plan, write_file, and replace_file"
            }
            Zugriff::Ausfuehren => {
                "read_file, list_directory, find_files, repo_map, search, update_plan, write_file, replace_file, and execute_command"
            }
        }
    };
    let netz_hinweis = if zugriff.fuehrt_aus() {
        " You have no network access and only the working directory is writable; git commits are not persisted."
    } else {
        ""
    };
    let arbeitsweise = if kompakt {
        if zugriff.fuehrt_aus() {
            " Inspect relevant lines with read_file(line_numbers=true) before editing. \
              Verify changed code with execute_command before reporting completion, and report failures or gaps honestly."
        } else {
            " Inspect relevant lines with read_file(line_numbers=true) before editing. \
              Report gaps or uncertainties honestly."
        }
    } else if zugriff.fuehrt_aus() {
        " Orient yourself first with find_files or search and inspect relevant lines with read_file(line_numbers=true) before making edits. \
          For multi-step tasks, keep a short plan updated with update_plan at the start and after milestones. \
          Verify changed code with execute_command (tests/build/linter) before reporting completion, and report failures or gaps honestly."
    } else {
        " Orient yourself first with find_files or search and inspect relevant lines with read_file(line_numbers=true). \
          For multi-step tasks, keep a short plan updated with update_plan at the start and after milestones. \
          Report gaps or uncertainties honestly."
    };
    // Statisches Prefix ohne laufspezifische Pfade (`cwd` steht im ersten User-Turn),
    // damit der KV-/Prompt-Cache ueber Worktrees und Runden stabil bleibt.
    let mut text = format!(
        "You are a coding agent. Use only the tools {werkzeuge}. \
         All paths are relative to the working directory.{netz_hinweis}{arbeitsweise} Respond concisely."
    );
    if let Some(standards) = standards_guide {
        let gefiltert = kalnor_security::filtern(standards).trim().to_owned();
        if !gefiltert.is_empty() {
            text.push_str("\n\nEntwicklungsstandards:\n");
            text.push_str(&gefiltert);
        }
    }
    if let Some(guide) = lade_projekt_guide(cwd) {
        text.push_str("\n\nProjekt-Hinweise (AGENTS.md):\n");
        text.push_str(&guide);
    }
    if ui_profil_einbinden && let Some(ui_profil) = lade_ui_profil_guide(cwd) {
        text.push_str(
            "\n\nUI & Language Contract (.kalnor/ui-profile.json) — strictly follow tokens, primitives, \
             tone, and forbidden lists; use full width for tool/app surfaces (master-detail, wide tables, \
             side panels; no centered 50% containers like `max-w-4xl mx-auto`) and cap only prose/forms \
             at 60-75 ch; 4px/8px spacing grid, `tabular-nums` for numbers/tables, `min-width: 0` against \
             overflow, and avoid mid-word wrapping in table headers/cells (`overflow-wrap: normal`, \
             horizontal scroll as needed); dark mode in stepped slate/graphite grays without pure black \
             (`#000000`) or muddy brown, elevation via luminance + fine hairlines, soft off-white text, \
             muted accent/selection surfaces (no harsh white blocks), and >= 4.5:1 contrast in light and \
             dark; implement all UI states (empty with action, non-jumping loading, error with retry, \
             `disabled` while submitting, undo/confirmation); use semantic `<button>`/`<a>`, real `<label>` \
             (placeholders do not replace labels), `:focus-visible`, `Esc` close, `prefers-reduced-motion`, \
             and >= 44 px touch targets; no AI filler phrasing or dev/design rationale in UI copy:\n",
        );
        text.push_str(&ui_profil);
    }
    text
}

pub(super) fn baue_tools(spez: &ProviderLaufSpez) -> Value {
    let mut tools = if spez.zugriff == Zugriff::Kein {
        json!([])
    } else if spez.profil.kompakt_werkzeuge {
        kompakt_werkzeug_definitionen(spez.zugriff)
    } else {
        werkzeug_definitionen(spez.zugriff)
    };
    if spez.zugriff != Zugriff::Kein
        && let (Some(erweiterung), Some(liste)) = (&spez.erweiterung, tools.as_array_mut())
    {
        liste.extend(erweiterung.definitionen());
    }
    tools
}

fn kompakt_werkzeug_definitionen(zugriff: Zugriff) -> Value {
    let mut werkzeuge = vec![read_file_werkzeug_definition()];
    match zugriff {
        Zugriff::Kein | Zugriff::Lesen => {
            werkzeuge.push(find_files_werkzeug_definition());
            werkzeuge.push(search_werkzeug_definition());
        }
        Zugriff::Schreiben => {
            werkzeuge.push(find_files_werkzeug_definition());
            werkzeuge.push(search_werkzeug_definition());
            werkzeuge.extend(schreib_werkzeug_definitionen());
        }
        Zugriff::Ausfuehren => {
            werkzeuge.extend(schreib_werkzeug_definitionen());
            werkzeuge.push(befehl_werkzeug_definition());
        }
    }
    Value::Array(werkzeuge)
}

pub(super) fn werkzeug_definitionen(zugriff: Zugriff) -> Value {
    let mut werkzeuge = lese_werkzeug_definitionen();
    if zugriff.schreibt() {
        werkzeuge.extend(schreib_werkzeug_definitionen());
    }
    if zugriff.fuehrt_aus() {
        werkzeuge.push(befehl_werkzeug_definition());
    }
    Value::Array(werkzeuge)
}

fn read_file_werkzeug_definition() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "read_file",
            "description": "Reads a text file relative to the working directory (default: up to 250 lines, max 2000 lines, up to 256 KiB).",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path relative to the working directory"},
                    "offset": {"type": "integer", "description": "Number of lines to skip from the start (default 0)"},
                    "limit": {"type": "integer", "description": "Maximum number of lines to read (default 250, max 2000)"},
                    "line_numbers": {"type": "boolean", "description": "Prefix lines with line numbers (helpful before replace_file); default false"}
                },
                "required": ["path"]
            }
        }
    })
}

fn find_files_werkzeug_definition() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "find_files",
            "description": "Finds file paths under a path relative to the working directory (ignores .git, target, node_modules, etc. by default; max 200 hits).",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Start directory relative to the working directory (e.g. '.')"},
                    "pattern": {"type": "string", "description": "Optional glob pattern (e.g. '*.rs' or 'crates/**/*.toml')"}
                },
                "required": ["path"]
            }
        }
    })
}

fn lese_werkzeug_definitionen() -> Vec<Value> {
    vec![
        read_file_werkzeug_definition(),
        json!({
            "type": "function",
            "function": {
                "name": "list_directory",
                "description": "Lists a directory relative to the working directory.",
                "parameters": {
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "required": ["path"]
                }
            }
        }),
        find_files_werkzeug_definition(),
        json!({
            "type": "function",
            "function": {
                "name": "repo_map",
                "description": "Generates a deterministic structure and symbol map (file tree + top-level signatures for Rust, TypeScript/JS, Python, C#, Go), ignores .git/target/node_modules/protected directories, and caps at max_chars (default 12288).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Start directory relative to the working directory (default '.')"},
                        "max_chars": {"type": "integer", "description": "Character budget (default 12288, range 512..65536)"},
                        "max_depth": {"type": "integer", "description": "Maximum directory depth (default 12, range 1..32)"}
                    },
                    "required": []
                }
            }
        }),
        search_werkzeug_definition(),
        update_plan_werkzeug_definition(),
    ]
}

fn search_werkzeug_definition() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "search",
            "description": "Searches text files under a path relative to the working directory (ignores .git, target, node_modules, etc.).",
            "parameters": {
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Substring or regular expression to search for (with regex=true)"},
                    "path": {"type": "string", "description": "Start path relative to the working directory"},
                    "case_insensitive": {"type": "boolean", "description": "Case-insensitive search (default false)"},
                    "regex": {"type": "boolean", "description": "Treat pattern as a regular expression (default false)"},
                    "file_glob": {"type": "string", "description": "Optional file filter (e.g. '*.rs' or 'src/**/*.ts')"}
                },
                "required": ["pattern", "path"]
            }
        }
    })
}

fn update_plan_werkzeug_definition() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "update_plan",
            "description": "Maintains a short structured plan for multi-step tasks (preserved across long runs and context compaction).",
            "parameters": {
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "description": "Ordered plan steps (max 16)",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": {"type": "string", "description": "Short step title (max 120 characters)"},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "done", "blocked"]}
                            },
                            "required": ["title", "status"]
                        }
                    },
                    "notes": {"type": "string", "description": "Optional brief notes on decisions or blockers"}
                },
                "required": ["steps"]
            }
        }
    })
}

fn schreib_werkzeug_definitionen() -> [Value; 2] {
    [
        json!({
            "type": "function",
            "function": {
                "name": "write_file",
                "description": "Creates or overwrites a file relative to the working directory; parent directories are created. Content is limited to 1 MiB.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Path relative to the working directory"},
                        "content": {"type": "string", "description": "Full new file content"}
                    },
                    "required": ["path", "content"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "replace_file",
                "description": "Replaces old with new in a file relative to the working directory; old must occur exactly once.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Path relative to the working directory"},
                        "old": {"type": "string", "description": "Text to replace"},
                        "new": {"type": "string", "description": "New text"}
                    },
                    "required": ["path", "old", "new"]
                }
            }
        }),
    ]
}

fn befehl_werkzeug_definition() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "execute_command",
            "description": "Runs a shell command in the working directory without network access; timeout in seconds (default 120, max 900).",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "Shell command to execute"},
                    "timeout_s": {"type": "integer", "description": "Timeout in seconds (default 120, max 900)"}
                },
                "required": ["command"]
            }
        }
    })
}
