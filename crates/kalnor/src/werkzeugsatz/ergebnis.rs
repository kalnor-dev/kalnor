//! Umwandlung von MCP-`tools/call`-Antworten in `WerkzeugErgebnis` und Bilder.
//!
//! Kuerzt Textausgaben auf `DATEI_GRENZE` und prueft Bildbloecke ueber die
//! uebergebene Annahmefunktion, ohne Inhalte still abzuschneiden.

use kalnor_provider::WerkzeugErgebnis;
use serde_json::Value;

use crate::bilder::Bild;
use crate::skilldatei::DATEI_GRENZE;

pub(super) fn fehler_ergebnis(text: &str) -> WerkzeugErgebnis {
    WerkzeugErgebnis {
        inhalt: String::new(),
        fehler: Some(text.to_owned()),
        exit_code: None,
    }
}

/// Wandelt das `result` von `tools/call` in Text; kuerzt auf `DATEI_GRENZE`. Jeden
/// Bildblock prueft `annehmen` (Medientyp, base64-Daten, Fehlerergebnis); ein
/// angenommenes Bild kommt in die Liste und steht im Text als Hinweis, ein abgelehntes
/// als Platzhalter mit Grund (nichts wird still verkleinert oder abgeschnitten).
pub(super) fn mcp_ergebnis(
    wert: &Value,
    annehmen: &mut dyn FnMut(&str, &str, bool) -> Result<Bild, String>,
) -> (WerkzeugErgebnis, Vec<Bild>) {
    let fehlerergebnis = wert.get("isError").and_then(Value::as_bool) == Some(true);
    let mut bilder = Vec::new();
    let mut teile = Vec::new();
    if let Some(inhalt) = wert.get("content").and_then(Value::as_array) {
        for teil in inhalt {
            match teil.get("type").and_then(Value::as_str) {
                Some("text") => {
                    teile.push(
                        teil.get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                    );
                }
                Some("image") => {
                    let mime = teil
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("unbekannt");
                    let daten = teil.get("data").and_then(Value::as_str).unwrap_or("");
                    match annehmen(mime, daten, fehlerergebnis) {
                        Ok(bild) => {
                            teile.push(format!(
                                "[Bild {} ({}, {} Bytes) an das Modell uebergeben]",
                                bild.nr,
                                bild.mime,
                                bild.daten.len()
                            ));
                            bilder.push(bild);
                        }
                        Err(grund) => {
                            teile.push(format!("[image ({mime}) nicht angezeigt: {grund}]"));
                        }
                    }
                }
                Some("audio") => teile.push(format!(
                    "[audio ({}) nicht angezeigt]",
                    teil.get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("unbekannt")
                )),
                Some("resource") => teile.push(
                    teil.pointer("/resource/text")
                        .and_then(Value::as_str)
                        .map_or_else(|| "[Ressource ohne Text]".to_owned(), str::to_owned),
                ),
                Some(anderer) => teile.push(format!("[{anderer} nicht angezeigt]")),
                None => {}
            }
        }
    }
    if teile.is_empty()
        && let Some(strukturiert) = wert.get("structuredContent")
    {
        teile.push(strukturiert.to_string());
    }
    let mut text = teile.join("\n");
    if text.len() > DATEI_GRENZE {
        let mut ende = DATEI_GRENZE;
        while !text.is_char_boundary(ende) {
            ende -= 1;
        }
        text.truncate(ende);
        text.push_str("\n[Antwort auf 256 KiB gekürzt]");
    }
    let ergebnis = if fehlerergebnis {
        WerkzeugErgebnis {
            inhalt: String::new(),
            fehler: Some(text),
            exit_code: None,
        }
    } else {
        WerkzeugErgebnis {
            inhalt: text,
            fehler: None,
            exit_code: None,
        }
    };
    (ergebnis, bilder)
}
