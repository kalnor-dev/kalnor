//! Rettung von Werkzeugaufrufen, die ein Modell als Text statt als strukturierte
//! `tool_calls` ausgibt (Qwen3-Coder-XML, Hermes-JSON).
//!
//! Konservativ: Eine Antwort wird nur als Ganzes uebernommen. Ist irgendein Teil des
//! Markups unvollstaendig, unlesbar, nennt ein nicht angebotenes Werkzeug oder verletzt das
//! Parameter-Schema, ist das Ergebnis [`Textaufrufe::Unbrauchbar`]; nichts wird geraten und
//! nichts davon ausgefuehrt.

use serde_json::{Map, Value};

/// Ein aus dem Text gewonnener Aufruf.
#[derive(Debug, Clone, PartialEq)]
pub struct GeretteterAufruf {
    /// Name des aufgerufenen Werkzeugs.
    pub name: String,
    /// Geparste Argumente als JSON-Wert.
    pub argumente: Value,
}

/// Ergebnis der Auswertung eines Antworttextes.
#[derive(Debug, Clone, PartialEq)]
pub enum Textaufrufe {
    /// Kein Werkzeug-Markup im Text.
    Keine,
    /// Vollstaendig und schemagerecht gelesene Aufrufe; `text` ist die Antwort ohne Markup.
    Aufrufe {
        /// Liste der vollstaendig gelesenen Werkzeugaufrufe.
        aufrufe: Vec<GeretteterAufruf>,
        /// Verbleibender Antworttext ohne Werkzeug-Markup.
        text: String,
    },
    /// Erkennbares, aber nicht verwertbares Markup; `grund` ist ein kurzer Hinweis.
    Unbrauchbar {
        /// Kurzer Grund fuer die Ablehnung.
        grund: String,
    },
}

const OEFFNER_TOOL: &str = "<tool_call>";
const SCHLIESSER_TOOL: &str = "</tool_call>";
const OEFFNER_FUNKTION: &str = "<function=";
const SCHLIESSER_FUNKTION: &str = "</function>";
const OEFFNER_PARAMETER: &str = "<parameter=";
const SCHLIESSER_PARAMETER: &str = "</parameter>";

/// Marken, die erkennbares Werkzeug-Markup einleiten (fuer die Live-Anzeige: ab hier wird
/// nichts mehr angezeigt, die Rettung arbeitet auf dem aggregierten Text).
pub const MARKEN: [&str; 4] = [
    OEFFNER_TOOL,
    SCHLIESSER_TOOL,
    OEFFNER_FUNKTION,
    OEFFNER_PARAMETER,
];

/// True, wenn der Text erkennbares Werkzeug-Markup enthaelt.
#[must_use]
pub fn enthaelt_markup(text: &str) -> bool {
    [
        OEFFNER_TOOL,
        SCHLIESSER_TOOL,
        OEFFNER_FUNKTION,
        OEFFNER_PARAMETER,
    ]
    .iter()
    .any(|marke| text.contains(marke))
}

/// Wertet `text` aus; `tools` ist die Werkzeugliste des Requests (OpenAI-Format).
#[must_use]
pub fn auswerten(text: &str, tools: &Value) -> Textaufrufe {
    if !enthaelt_markup(text) {
        return Textaufrufe::Keine;
    }
    match auswerten_innen(text, tools) {
        Ok((aufrufe, text)) if !aufrufe.is_empty() => Textaufrufe::Aufrufe { aufrufe, text },
        // Nur verwaiste Marker, aber echter Text davor: eine normale Antwort mit Zierrat.
        Ok((_, text)) if !text.is_empty() => Textaufrufe::Keine,
        Ok(_) => Textaufrufe::Unbrauchbar {
            grund: "markup only, no tool call".to_owned(),
        },
        Err(grund) => Textaufrufe::Unbrauchbar { grund },
    }
}

fn auswerten_innen(text: &str, tools: &Value) -> Result<(Vec<GeretteterAufruf>, String), String> {
    let mut aufrufe = Vec::new();
    let mut rest_text = String::new();
    let mut rest = text;
    loop {
        let tool = rest.find(OEFFNER_TOOL);
        let funktion = rest.find(OEFFNER_FUNKTION);
        let stray = rest.find(SCHLIESSER_TOOL);
        let naechste = [tool, funktion, stray].into_iter().flatten().min();
        let Some(pos) = naechste else {
            rest_text.push_str(rest);
            break;
        };
        rest_text.push_str(&rest[..pos]);
        let ab = &rest[pos..];
        if let Some(danach) = ab.strip_prefix(SCHLIESSER_TOOL) {
            // Verwaister Schliesser (Qwen-Eigenheit nach `</function>`): ohne Wirkung.
            rest = danach;
        } else if let Some(innen_start) = ab.strip_prefix(OEFFNER_TOOL) {
            let Some(ende) = innen_start.find(SCHLIESSER_TOOL) else {
                // Ein verwaister Oeffner ganz am Ende ohne jeden Inhalt (beobachtet nach einer
                // vollstaendigen Schlussantwort) enthaelt keinen Aufruf: ohne Wirkung.
                if innen_start.trim().is_empty() {
                    rest = "";
                    continue;
                }
                return Err("`<tool_call>` without closing tag".to_owned());
            };
            let innen = innen_start[..ende].trim();
            if innen.starts_with('{') {
                aufrufe.push(hermes(innen, tools)?);
            } else if innen.starts_with(OEFFNER_FUNKTION) {
                let (aufruf, nach) = qwen(innen, tools)?;
                if !nach.trim().is_empty() {
                    return Err("text after `</function>` inside `<tool_call>`".to_owned());
                }
                aufrufe.push(aufruf);
            } else {
                return Err("`<tool_call>` with unrecognized content".to_owned());
            }
            rest = &innen_start[ende + SCHLIESSER_TOOL.len()..];
        } else {
            let (aufruf, nach) = qwen(ab, tools)?;
            aufrufe.push(aufruf);
            rest = nach;
        }
    }
    Ok((aufrufe, rest_text.trim().to_owned()))
}

/// Liest `<function=NAME> ... </function>` am Anfang von `ab`; liefert den Rest dahinter.
fn qwen<'a>(ab: &'a str, tools: &Value) -> Result<(GeretteterAufruf, &'a str), String> {
    let nach_marke = &ab[OEFFNER_FUNKTION.len()..];
    let name_ende = nach_marke.find('>').ok_or("`<function=` without `>`")?;
    let name = nach_marke[..name_ende].trim().to_owned();
    let body_start = &nach_marke[name_ende + 1..];
    let ende = body_start
        .find(SCHLIESSER_FUNKTION)
        .ok_or("`<function=` without `</function>`")?;
    let mut body = &body_start[..ende];
    let mut roh = Vec::new();
    loop {
        body = body.trim_start();
        if body.is_empty() {
            break;
        }
        let nach = body
            .strip_prefix(OEFFNER_PARAMETER)
            .ok_or("unerwarteter Text im `<function>`")?;
        let schluessel_ende = nach.find('>').ok_or("`<parameter=` without `>`")?;
        let schluessel = nach[..schluessel_ende].trim().to_owned();
        let wert_start = &nach[schluessel_ende + 1..];
        let wert_ende = wert_start
            .find(SCHLIESSER_PARAMETER)
            .ok_or("`<parameter=` without `</parameter>`")?;
        // Qwen setzt je einen Zeilenumbruch vor und nach den Wert; sonst bleibt er wortgleich.
        let wert = &wert_start[..wert_ende];
        let wert = wert.strip_prefix('\n').unwrap_or(wert);
        let wert = wert.strip_suffix('\n').unwrap_or(wert);
        roh.push((schluessel, Roh::Text(wert.to_owned())));
        body = &wert_start[wert_ende + SCHLIESSER_PARAMETER.len()..];
    }
    let argumente = pruefen(&name, roh, tools)?;
    Ok((
        GeretteterAufruf { name, argumente },
        &body_start[ende + SCHLIESSER_FUNKTION.len()..],
    ))
}

/// Liest `{"name": ..., "arguments": {...}}`.
fn hermes(innen: &str, tools: &Value) -> Result<GeretteterAufruf, String> {
    let wert: Value = serde_json::from_str(innen).map_err(|_| "invalid JSON in `<tool_call>`")?;
    let objekt = wert.as_object().ok_or("`<tool_call>` is not an object")?;
    let name = objekt
        .get("name")
        .and_then(Value::as_str)
        .ok_or("`<tool_call>` missing `name`")?
        .to_owned();
    let argumente = match objekt.get("arguments") {
        Some(Value::Object(karte)) => karte.clone(),
        // Manche Modelle senden die Argumente als JSON-String.
        Some(Value::String(text)) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(karte)) => karte,
            _ => return Err("`arguments` is not a JSON object".to_owned()),
        },
        None => Map::new(),
        Some(_) => return Err("`arguments` has wrong type".to_owned()),
    };
    let roh = argumente
        .into_iter()
        .map(|(schluessel, wert)| (schluessel, Roh::Json(wert)))
        .collect();
    let argumente = pruefen(&name, roh, tools)?;
    Ok(GeretteterAufruf { name, argumente })
}

enum Roh {
    /// Aus XML: immer Text, wird nach Schema-Typ umgewandelt.
    Text(String),
    /// Aus JSON: Typ muss passen.
    Json(Value),
}

/// Prueft Name und Parameter gegen die angebotene Werkzeugdefinition.
fn pruefen(name: &str, roh: Vec<(String, Roh)>, tools: &Value) -> Result<Value, String> {
    let definition = tools
        .as_array()
        .into_iter()
        .flatten()
        .find(|tool| tool.pointer("/function/name").and_then(Value::as_str) == Some(name))
        .ok_or_else(|| format!("tool `{name}` is not available"))?;
    let schema = definition.pointer("/function/parameters");
    let eigenschaften = schema
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object);
    let mut ergebnis = Map::new();
    for (schluessel, wert) in roh {
        if ergebnis.contains_key(&schluessel) {
            return Err(format!("duplicate parameter `{schluessel}`"));
        }
        let typ = match eigenschaften {
            Some(eigenschaften) => Some(
                eigenschaften
                    .get(&schluessel)
                    .ok_or_else(|| format!("unknown parameter `{schluessel}` in `{name}`"))?
                    .get("type")
                    .and_then(Value::as_str),
            ),
            None => None,
        }
        .flatten();
        let wert = umwandeln(&schluessel, wert, typ)?;
        ergebnis.insert(schluessel, wert);
    }
    let pflicht = schema
        .and_then(|s| s.get("required"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    for feld in pflicht {
        if !ergebnis.contains_key(feld) {
            return Err(format!("required parameter `{feld}` missing in `{name}`"));
        }
    }
    Ok(Value::Object(ergebnis))
}

fn umwandeln(schluessel: &str, wert: Roh, typ: Option<&str>) -> Result<Value, String> {
    let falsch = || format!("parameter `{schluessel}` has wrong type");
    match (wert, typ) {
        (Roh::Text(text), None | Some("string")) => Ok(Value::String(text)),
        (Roh::Text(text), Some("integer")) => text
            .trim()
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| falsch()),
        (Roh::Text(text), Some("number")) => text
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .ok_or_else(falsch),
        (Roh::Text(text), Some("boolean")) => match text.trim() {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err(falsch()),
        },
        (Roh::Text(text), Some("array" | "object")) => {
            serde_json::from_str(&text).map_err(|_| falsch())
        }
        (Roh::Json(wert), None) => Ok(wert),
        (Roh::Json(wert), Some(typ)) => {
            let passt = match typ {
                "string" => wert.is_string(),
                "integer" => wert.is_i64() || wert.is_u64(),
                "number" => wert.is_number(),
                "boolean" => wert.is_boolean(),
                "array" => wert.is_array(),
                "object" => wert.is_object(),
                _ => true,
            };
            if passt { Ok(wert) } else { Err(falsch()) }
        }
        (Roh::Text(_), Some(_)) => Err(falsch()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tools() -> Value {
        json!([
            {"type":"function","function":{"name":"read_file","parameters":{
                "type":"object",
                "properties":{"path":{"type":"string"},"offset":{"type":"integer"}},
                "required":["path"]}}},
            {"type":"function","function":{"name":"list_directory","parameters":{
                "type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}}
        ])
    }

    fn aufrufe(text: &str) -> Vec<GeretteterAufruf> {
        match auswerten(text, &tools()) {
            Textaufrufe::Aufrufe { aufrufe, .. } => aufrufe,
            anderes => panic!("erwartet Aufrufe, war {anderes:?}"),
        }
    }

    #[test]
    fn qwen_beispiel_mit_verwaistem_schliesser() {
        let text = "Ich schaue nach.\n\n<function=read_file>\n<parameter=path>\nlimiter.py\n</parameter>\n</function>\n</tool_call>";
        match auswerten(text, &tools()) {
            Textaufrufe::Aufrufe { aufrufe, text } => {
                assert_eq!(aufrufe.len(), 1);
                assert_eq!(aufrufe[0].argumente, json!({"path":"limiter.py"}));
                assert_eq!(text, "Ich schaue nach.");
            }
            anderes => panic!("{anderes:?}"),
        }
    }

    #[test]
    fn typ_wird_aus_schema_umgewandelt() {
        let a = aufrufe(
            "<function=read_file><parameter=path>a</parameter><parameter=offset>3</parameter></function>",
        );
        assert_eq!(a[0].argumente, json!({"path":"a","offset":3}));
    }

    #[test]
    fn hermes_json_und_mehrere_aufrufe() {
        let a = aufrufe(
            "<tool_call>{\"name\":\"read_file\",\"arguments\":{\"path\":\"a\"}}</tool_call>\n\
             <tool_call>\n<function=list_directory>\n<parameter=path>\n.\n</parameter>\n</function>\n</tool_call>",
        );
        assert_eq!(a.len(), 2);
        assert_eq!(a[1].name, "list_directory");
    }

    #[test]
    fn hermes_arguments_als_string() {
        let a = aufrufe(
            "<tool_call>{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"a\\\"}\"}</tool_call>",
        );
        assert_eq!(a[0].argumente, json!({"path":"a"}));
    }

    #[test]
    fn unbrauchbar_wird_nicht_geraten() {
        for text in [
            "<function=read_file>\n<parameter=path>\na.py",
            "<tool_call>{\"name\":\"read_file\",\"arguments\":{\"path\":",
            "<function=unbekannt><parameter=path>a</parameter></function>",
            "<function=read_file></function>",
            "<function=read_file><parameter=path>a</parameter><parameter=x>1</parameter></function>",
            "<function=read_file><parameter=path>a</parameter><parameter=offset>x</parameter></function>",
            "<tool_call>{\"name\":\"read_file\",\"arguments\":{\"path\":1}}</tool_call>",
            "<function=read_file>Text<parameter=path>a</parameter></function>",
            "</tool_call>",
        ] {
            assert!(
                matches!(auswerten(text, &tools()), Textaufrufe::Unbrauchbar { .. }),
                "{text}"
            );
        }
    }

    #[test]
    fn ein_schlechter_aufruf_verwirft_alle() {
        let text = "<function=read_file><parameter=path>a</parameter></function>\
                    <function=nope><parameter=path>a</parameter></function>";
        assert!(matches!(
            auswerten(text, &tools()),
            Textaufrufe::Unbrauchbar { .. }
        ));
    }

    #[test]
    fn verwaister_oeffner_nach_vollstaendiger_antwort_ist_keine() {
        assert_eq!(
            auswerten("Fertig, alles erledigt.<tool_call>", &tools()),
            Textaufrufe::Keine
        );
        assert_eq!(
            auswerten("Fertig.</tool_call>\n", &tools()),
            Textaufrufe::Keine
        );
    }

    #[test]
    fn text_ohne_markup_ist_keine() {
        assert_eq!(auswerten("fertig", &tools()), Textaufrufe::Keine);
    }
}
