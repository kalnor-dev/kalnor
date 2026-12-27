//! Statusanzeige aus dem JSON, das Claude Code auf stdin liefert.

use std::io::Read as _;

use serde_json::{Value, json};

const MAX_EINGABE_BYTES: usize = 1024 * 1024;

/// Zeigt das Modell und die aktuellen Rate Limits aus der stdin-Eingabe.
pub fn ausfuehren() -> i32 {
    let mut bytes = Vec::new();
    let gelesen = std::io::stdin()
        .take((MAX_EINGABE_BYTES + 1) as u64)
        .read_to_end(&mut bytes);
    let eingabe = if gelesen.is_ok() && bytes.len() <= MAX_EINGABE_BYTES {
        std::str::from_utf8(&bytes).unwrap_or_default()
    } else {
        ""
    };

    #[cfg(not(windows))]
    let text = crate::kontingente::statuszeile(
        eingabe,
        crate::konfig::daten_verzeichnis().ok().as_deref(),
    );
    #[cfg(windows)]
    let (text, _) = darstellen(eingabe);

    println!("{}", crate::terminal::terminal_sicher_zeile(&text));
    0
}

pub(crate) fn darstellen(eingabe: &str) -> (String, Vec<Value>) {
    let json: Value = serde_json::from_str(eingabe).unwrap_or(Value::Null);
    let modell = json
        .pointer("/model/display_name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or("Claude");
    let mut teile = vec![modell.to_owned()];
    let mut fenster = Vec::new();
    for (schluessel, kurz) in [("five_hour", "5 h"), ("seven_day", "Woche")] {
        let Some(eintrag) = json.pointer(&format!("/rate_limits/{schluessel}")) else {
            continue;
        };
        let Some(prozent) = eintrag
            .get("used_percentage")
            .and_then(Value::as_f64)
            .filter(|p| p.is_finite() && *p >= 0.0)
        else {
            continue;
        };
        teile.push(format!("{kurz} {} %", prozent.round() as u64));
        fenster.push(json!({
            "window": schluessel,
            "status": if prozent >= 100.0 { "rejected" } else { "allowed" },
            "utilization": (prozent * 10.0).round() as u64,
            "resets_at": eintrag.get("resets_at").and_then(Value::as_u64).map_or(json!("unknown"), |v| json!(v)),
            "observed_at": 0,
        }));
    }
    (teile.join(" | "), fenster)
}
