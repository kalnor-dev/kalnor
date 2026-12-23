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
pub(super) const ABGESCHNITTEN_ERGEBNIS: &str = "Ausgabe abgeschnitten, bitte kürzer antworten";

/// Text, mit dem ein nie beantworteter Werkzeugaufruf im Verlauf abgeschlossen wird.
pub(super) const ABGEBROCHEN_ERGEBNIS: &str =
    "abgebrochen: Der Lauf endete, bevor das Werkzeug ein Ergebnis lieferte.";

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
                    "erwartet wurde ein JSON-Objekt, erhalten: {}",
                    json_wert_typ(&anderer)
                )),
                Err(fehler) => Err(fehler.to_string()),
            }
        }
        Some(anderer) => Err(format!(
            "erwartet wurde ein JSON-String mit Objekt, erhalten: {}",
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
        return Some("keine Parameter ({})".to_owned());
    };
    if props.is_empty() {
        return Some("keine Parameter ({})".to_owned());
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
            "Ungueltiges Argument-JSON fuer Werkzeug '{name}': {fehler}. \
             Erwartetes JSON-Objekt mit Parametern: {hinweis}. \
             Bitte rufe '{name}' erneut mit gueltigem JSON-Objekt auf."
        ),
        None => format!(
            "Ungueltiges Argument-JSON fuer Werkzeug '{name}': {fehler}. \
             Werkzeug '{name}' ist unbekannt. \
             Bitte rufe ein bekanntes Werkzeug erneut mit gueltigem JSON-Objekt auf."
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
        koerper.insert("reasoning_effort".to_owned(), json!(stufe));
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
        gefiltert.push_str(&format!("\n[... {bezeichnung} bei 8 KiB gekürzt]"));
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

pub(super) fn system_nachricht(
    cwd: &std::path::Path,
    zugriff: Zugriff,
    standards_guide: Option<&str>,
    ui_profil_einbinden: bool,
) -> String {
    if zugriff == Zugriff::Kein {
        return "Du bist ein hilfreicher Assistent in einem reinen Gespräch. Du hast keine \
                Werkzeuge und keinen Zugriff auf Dateien oder Befehle. Antworte knapp."
            .to_owned();
    }
    let werkzeuge = match zugriff {
        Zugriff::Kein | Zugriff::Lesen => {
            "read_file, list_directory, find_files, repo_map, search und update_plan"
        }
        Zugriff::Schreiben => {
            "read_file, list_directory, find_files, repo_map, search, update_plan, write_file und replace_file"
        }
        Zugriff::Ausfuehren => {
            "read_file, list_directory, find_files, repo_map, search, update_plan, write_file, replace_file und execute_command"
        }
    };
    let netz_hinweis = if zugriff.fuehrt_aus() {
        " Du hast kein Netz, nur der Arbeitsordner ist beschreibbar; Git-Commits werden nicht übernommen."
    } else {
        ""
    };
    let arbeitsweise = if zugriff.fuehrt_aus() {
        " Orientiere dich zuerst gezielt mit find_files oder search und prüfe relevante Stellen mit read_file(line_numbers=true), bevor du etwas änderst. \
          Pflege bei mehrschrittigen Aufgaben zu Beginn und nach Meilensteinen einen kurzen Plan mit update_plan. \
          Verifiziere geänderten Code mit execute_command (Tests/Build/Linter), bevor du fertig meldest, und berichte Fehlschläge oder Lücken ehrlich."
    } else {
        " Orientiere dich zuerst gezielt mit find_files oder search und prüfe relevante Stellen mit read_file(line_numbers=true). \
          Pflege bei mehrschrittigen Aufgaben zu Beginn und nach Meilensteinen einen kurzen Plan mit update_plan. \
          Melde Lücken oder Unsicherheiten ehrlich."
    };
    // Statisches Prefix ohne laufspezifische Pfade (`cwd` steht im ersten User-Turn),
    // damit der KV-/Prompt-Cache ueber Worktrees und Runden stabil bleibt.
    let mut text = format!(
        "Du bist ein Codier-Agent. Nutze nur die Werkzeuge {werkzeuge}. \
         Alle Pfade sind relativ zum Arbeitsverzeichnis.{netz_hinweis}{arbeitsweise} Antworte knapp."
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
            "\n\nUI- & Sprach-Vertrag (.kalnor/ui-profile.json) — halte Tokens, Primitives, \
             Anredeform und Verbotslisten strikt ein; nutze bei Werkzeug-/App-Oberflächen die \
             volle Breite (Master-Detail, breite Tabellen, Neben-Panels; keine zentrierten \
             50-%-Container wie `max-w-4xl mx-auto`) und begrenze nur Fließtext/Formulare innen \
             auf 60–75 ch; 4px/8px-Spacing-Raster, `tabular-nums` für Zahlen/Tabellen, `min-width: 0` gegen Überlauf und Tabellenköpfe/-zellen nicht mitten im Wort umbrechen (`overflow-wrap: normal`, horizontaler Scroll bei Bedarf); Dark Mode in abgestuftem Schiefer-/Graphitgrau ohne \
             Rein-Schwarz (`#000000`) oder Schlammbraun, Elevation über Helligkeit + feine Hairlines, \
             weiches Off-White für Text, gedämpfte Akzent-/Auswahlflächen (keine grellen weißen \
             Blöcke) und >= 4,5:1 Kontrast in Hell und Dunkel; alle UI-Zustände (Leer mit Aktion, \
             Laden ohne Sprung, Fehler mit Wiederholen, `disabled` beim Senden, Undo/Bestätigung) \
             ausbauen; semantische `<button>`/`<a>`, echte `<label>` (Placeholder ersetzt kein \
             Label), `:focus-visible`, `Esc`-Schließen, `prefers-reduced-motion` sowie >= 44 px \
             Touch-Ziele beachten; keine KI-Floskeln und keine Entwickler-/Design-Begründungen \
             in UI-Texten:\n",
        );
        text.push_str(&ui_profil);
    }
    text
}

pub(super) fn baue_tools(spez: &ProviderLaufSpez) -> Value {
    let mut tools = if spez.zugriff == Zugriff::Kein {
        json!([])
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

fn lese_werkzeug_definitionen() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Liest eine Textdatei relativ zum Arbeitsverzeichnis (Standard: höchstens 250 Zeilen, max. 2000 Zeilen, bis 256 KiB).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Pfad relativ zum Arbeitsverzeichnis"},
                        "offset": {"type": "integer", "description": "Anzahl Zeilen, die am Anfang übersprungen werden (Standard 0)"},
                        "limit": {"type": "integer", "description": "Höchstens so viele Zeilen lesen (Standard 250, max. 2000)"},
                        "line_numbers": {"type": "boolean", "description": "Zeilennummern voranstellen (hilfreich vor replace_file); Standard false"}
                    },
                    "required": ["path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "list_directory",
                "description": "Listet ein Verzeichnis relativ zum Arbeitsverzeichnis.",
                "parameters": {
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "required": ["path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "find_files",
                "description": "Findet Dateipfade unter einem Pfad relativ zum Arbeitsverzeichnis (ignoriert standardmäßig .git, target, node_modules usw., höchstens 200 Treffer).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Startverzeichnis relativ zum Arbeitsverzeichnis (z. B. '.')"},
                        "pattern": {"type": "string", "description": "Optionales Glob-Muster (z. B. '*.rs' oder 'crates/**/*.toml')"}
                    },
                    "required": ["path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "repo_map",
                "description": "Erzeugt eine deterministische Struktur- und Symbolkarte (Dateibaum + Top-Level-Signaturen für Rust, TypeScript/JS, Python, C#, Go), ignoriert .git/target/node_modules/geschützte Ordner und kappt auf max_chars (Standard 12288).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Startverzeichnis relativ zum Arbeitsverzeichnis (Standard '.')"},
                        "max_chars": {"type": "integer", "description": "Zeichenbudget (Standard 12288, Bereich 512..65536)"},
                        "max_depth": {"type": "integer", "description": "Maximale Verzeichnistiefe (Standard 12, Bereich 1..32)"}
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
            "description": "Durchsucht Textdateien unter einem Pfad relativ zum Arbeitsverzeichnis (ignoriert .git, target, node_modules usw.).",
            "parameters": {
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Gesuchte Teilzeichenkette oder regulärer Ausdruck (mit regex=true)"},
                    "path": {"type": "string", "description": "Startpfad relativ zum Arbeitsverzeichnis"},
                    "case_insensitive": {"type": "boolean", "description": "Groß-/Kleinschreibung ignorieren (Standard false)"},
                    "regex": {"type": "boolean", "description": "Muster als regulären Ausdruck auswerten (Standard false)"},
                    "file_glob": {"type": "string", "description": "Optionaler Dateifilter (z. B. '*.rs' oder 'src/**/*.ts')"}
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
            "description": "Pflegt einen kurzen strukturierten Arbeitsplan bei mehrschrittigen Aufgaben (bleibt bei langer Laufzeit und Kontext-Kompaktierung erhalten).",
            "parameters": {
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "description": "Geordnete Arbeitsschritte (höchstens 16)",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": {"type": "string", "description": "Kurzer Schritttitel (max. 120 Zeichen)"},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "done", "blocked"]}
                            },
                            "required": ["title", "status"]
                        }
                    },
                    "notes": {"type": "string", "description": "Optionale knappe Notizen zu Entscheidungen oder Blockern"}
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
                "description": "Legt eine Datei relativ zum Arbeitsverzeichnis an oder überschreibt sie; Elternordner werden angelegt. Der Inhalt ist auf 1 MiB begrenzt.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Pfad relativ zum Arbeitsverzeichnis"},
                        "content": {"type": "string", "description": "Vollständiger neuer Dateiinhalt"}
                    },
                    "required": ["path", "content"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "replace_file",
                "description": "Ersetzt alt durch neu in einer Datei relativ zum Arbeitsverzeichnis; alt muss genau einmal vorkommen.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Pfad relativ zum Arbeitsverzeichnis"},
                        "old": {"type": "string", "description": "Text, der ersetzt wird"},
                        "new": {"type": "string", "description": "Neuer Text"}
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
            "description": "Führt einen Shell-Befehl im Arbeitsordner ohne Netz aus; Frist in Sekunden (Standard 120, höchstens 900).",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "Auszuführender Shell-Befehl"},
                    "timeout_s": {"type": "integer", "description": "Frist in Sekunden (Standard 120, höchstens 900)"}
                },
                "required": ["command"]
            }
        }
    })
}
