//! Gemeinsamer MCP-Testclient fuer fakeclaude und fakecodex: startet den Server,
//! den claude bzw. codex laut Konfiguration starten wuerden, spricht MCP mit ihm
//! und fuehrt danach Shell-Befehle "des Modells" aus.
//!
//! Skript (JSON): `{"ergebnis": "<datei>", "strom": "<stream-datei>", "aufrufe":
//! [{"name": .., "arguments": {..}}], "zusatz": ["<befehl>", ..]}`.

use std::fs;
use std::io::{self, BufRead, Write};
use std::process::{Command, Stdio};

/// Liest das Skript, startet `command args`, fuehrt es aus und schreibt das
/// Ergebnis (`config` wird unveraendert hineinkopiert). Liefert den Pfad des Stroms.
pub fn ausfuehren(
    skript: &str,
    config: serde_json::Value,
    command: &str,
    args: &[String],
) -> String {
    let skript: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(skript).unwrap_or_default()).unwrap_or_default();
    let mut ergebnis = serde_json::json!({"config": config, "ergebnisse": []});
    let mut kind = Command::new(command)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("MCP-Server starten");
    let mut eingang = kind.stdin.take().expect("stdin");
    let mut ausgang = io::BufReader::new(kind.stdout.take().expect("stdout"));
    let mut anfrage = |id: u64, methode: &str, params: serde_json::Value| -> serde_json::Value {
        let z =
            serde_json::json!({"jsonrpc": "2.0", "id": id, "method": methode, "params": params});
        writeln!(eingang, "{z}").expect("senden");
        eingang.flush().expect("flush");
        let mut zeile = String::new();
        ausgang.read_line(&mut zeile).expect("lesen");
        serde_json::from_str(&zeile).unwrap_or_else(|_| serde_json::json!({"fehler": zeile}))
    };
    ergebnis["init"] = anfrage(
        1,
        "initialize",
        serde_json::json!({"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "fake", "version": "0"}}),
    );
    let liste = anfrage(2, "tools/list", serde_json::json!({}));
    ergebnis["tools"] = liste["result"]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str().map(|n| serde_json::json!(n)))
        .collect();
    for (i, a) in skript["aufrufe"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let r = anfrage(
            10 + i as u64,
            "tools/call",
            serde_json::json!({"name": a["name"], "arguments": a["arguments"]}),
        );
        ergebnis["ergebnisse"]
            .as_array_mut()
            .expect("array")
            .push(r);
    }
    ergebnis["zusatz"] = serde_json::json!([]);
    for befehl in skript["zusatz"].as_array().into_iter().flatten() {
        let aus = Command::new("sh")
            .arg("-c")
            .arg(befehl.as_str().unwrap_or("false"))
            .output()
            .expect("sh");
        ergebnis["zusatz"]
            .as_array_mut()
            .expect("array")
            .push(serde_json::json!({
                "code": aus.status.code(),
                "aus": String::from_utf8_lossy(&aus.stdout),
                "fehler": String::from_utf8_lossy(&aus.stderr),
            }));
    }
    drop(eingang);
    let _ = kind.wait();
    if let Some(datei) = skript["ergebnis"].as_str() {
        let _ = fs::write(datei, ergebnis.to_string());
    }
    skript["strom"].as_str().unwrap_or("").to_owned()
}
