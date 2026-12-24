//! Stdio-zu-HTTP-Vermittler fuer Home Assistant. Die Ziel-URL kommt nur aus
//! der lokalen Geheimnisdatei, niemals aus Argumenten oder Modellnachrichten.

use std::io::{self, BufRead, Read, Write};
use std::time::Duration;

use kalnor_mcp::{NACHRICHT_MAX, PROTOKOLL, http_post};
use serde_json::Value;

use crate::fehler::Fehler;
use crate::konfig::{konfig_verzeichnis_fuer_geheimnisse, lese_env_datei};

pub(super) const NAME: &str = "home_assistant";
pub(super) const PLATZHALTER: &str = "${HA_MCP_URL}";

/// Jede Clientverbindung hat eine eigene HTTP-Sitzung. Keine Protokollierung
/// von HTTP-Fehlertexten, Nachrichten oder Serverantworten auf stderr.
pub(super) fn ausfuehren() -> Result<i32, Fehler> {
    let url = konfig_verzeichnis_fuer_geheimnisse()
        .map(|k| k.join("secrets"))
        .filter(|p| p.symlink_metadata().is_ok_and(|m| m.is_dir()))
        .and_then(|k| lese_env_datei(&k.join("mcp.env")).remove("HA_MCP_URL"))
        .filter(|url| kalnor_provider::externe_url_pruefen(url, true).is_ok())
        .ok_or_else(|| Fehler::Bedienung("HA_MCP_URL is missing or invalid".into()))?;
    let mut geheim = vec![("HA_MCP_URL".into(), url.clone())];
    if let Some((_, rest)) = url.split_once("/webhook/")
        && let Some(token) = rest.split(['/', '?', '#']).next()
    {
        if token.chars().count() < kalnor_security::SCHWAERZEN_MIN {
            return Err(Fehler::Bedienung("Webhook credential too short".into()));
        }
        geheim.push(("HA_MCP_URL".into(), token.to_owned()));
    }
    let mut eingabe = io::stdin().lock();
    let mut ausgabe = io::stdout().lock();
    let mut session = None;
    let mut version = PROTOKOLL.to_owned();
    loop {
        let Some((text, msg)) = nachricht(&mut eingabe)? else {
            return Ok(0);
        };
        let (antwort, neue_session) = http_post(
            &url,
            session.as_deref(),
            &version,
            &text,
            msg.get("id").is_some(),
            Duration::from_secs(60),
        )
        .map_err(|_| Fehler::Bedienung("MCP webhook unreachable or invalid response".into()))?;
        if neue_session.is_some() {
            session = neue_session;
        }
        if let Some(antwort) = antwort {
            if antwort.get("id") != msg.get("id") || antwort["jsonrpc"] != "2.0" {
                return Err(Fehler::Bedienung(
                    "MCP response does not match request".into(),
                ));
            }
            if msg["method"] == "initialize"
                && let Some(v) = antwort["result"]["protocolVersion"].as_str()
            {
                version = v.to_owned();
            }
            serde_json::to_writer(
                &mut ausgabe,
                &kalnor_security::schwaerzen_wert(&antwort, &geheim),
            )?;
            ausgabe.write_all(b"\n")?;
            ausgabe.flush()?;
        }
    }
}

/// Begrenzung vor dem JSON-Parser, CRLF und LF zaehlen nicht zur Nutzlast.
fn nachricht(eingabe: &mut impl BufRead) -> Result<Option<(String, Value)>, Fehler> {
    let mut text = String::new();
    if eingabe
        .take(NACHRICHT_MAX as u64 + 2)
        .read_line(&mut text)?
        == 0
    {
        return Ok(None);
    }
    if text.pop() != Some('\n') {
        return Err(Fehler::Bedienung("MCP line too long or incomplete".into()));
    }
    if text.ends_with('\r') {
        text.pop();
    }
    if text.len() > NACHRICHT_MAX {
        return Err(Fehler::Bedienung("MCP line too long".into()));
    }
    let msg: Value =
        serde_json::from_str(&text).map_err(|_| Fehler::Bedienung("Invalid MCP message".into()))?;
    if msg["jsonrpc"] != "2.0" || !msg["method"].is_string() {
        return Err(Fehler::Bedienung("Invalid MCP request".into()));
    }
    Ok(Some((text, msg)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eingabe_begrenzt_utf8_bytes_vor_dem_versand() {
        let start = r#"{"jsonrpc":"2.0","method":"ping","params":{"test":""#;
        let ende = r#""}}"#;
        for grenze in [NACHRICHT_MAX - 1, NACHRICHT_MAX, NACHRICHT_MAX + 1] {
            let bytes = grenze - start.len() - ende.len();
            let text = format!(
                "{start}{}{}{ende}\r\n",
                "\u{e4}".repeat(bytes / 2),
                "x".repeat(bytes % 2)
            );
            assert_eq!(
                nachricht(&mut text.as_bytes()).is_ok(),
                grenze <= NACHRICHT_MAX
            );
        }
        for text in [
            "{}\n",
            "kein-json\n",
            r#"{"jsonrpc":"2.0","method":"ping"}"#,
        ] {
            assert!(nachricht(&mut text.as_bytes()).is_err());
        }
    }
}
