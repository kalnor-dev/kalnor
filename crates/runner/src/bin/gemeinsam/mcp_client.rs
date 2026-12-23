//! Gemeinsamer MCP-Testclient fuer fakeclaude und fakecodex: startet den Server,
//! den claude bzw. codex laut Konfiguration starten wuerden, spricht MCP mit ihm
//! und fuehrt danach Shell-Befehle "des Modells" aus.
//!
//! Skript (JSON): `{"ergebnis": "<datei>", "strom": "<stream-datei>", "aufrufe":
//! [{"name": .., "arguments": {..}}], "zusatz": ["<befehl>", ..]}`.

use std::fs;
use std::io::{self, BufRead, Write};
use std::process::{Command, Stdio};

fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(1);
}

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
    let Ok(mut kind) = Command::new(command)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        fail("MCP-Server starten");
    };
    let Some(mut eingang) = kind.stdin.take() else {
        fail("stdin");
    };
    let Some(stdout) = kind.stdout.take() else {
        fail("stdout");
    };
    let mut ausgang = io::BufReader::new(stdout);
    let mut anfrage = |id: u64, methode: &str, params: serde_json::Value| -> serde_json::Value {
        let z =
            serde_json::json!({"jsonrpc": "2.0", "id": id, "method": methode, "params": params});
        if writeln!(eingang, "{z}").is_err() {
            fail("senden");
        }
        if eingang.flush().is_err() {
            fail("flush");
        }
        let mut zeile = String::new();
        if ausgang.read_line(&mut zeile).is_err() {
            fail("lesen");
        }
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
        if let Some(arr) = ergebnis["ergebnisse"].as_array_mut() {
            arr.push(r);
        }
    }
    ergebnis["zusatz"] = serde_json::json!([]);
    for befehl in skript["zusatz"].as_array().into_iter().flatten() {
        let Ok(aus) = Command::new("sh")
            .arg("-c")
            .arg(befehl.as_str().unwrap_or("false"))
            .output()
        else {
            fail("sh");
        };
        if let Some(arr) = ergebnis["zusatz"].as_array_mut() {
            arr.push(serde_json::json!({
                "code": aus.status.code(),
                "aus": String::from_utf8_lossy(&aus.stdout),
                "fehler": String::from_utf8_lossy(&aus.stderr),
            }));
        }
    }
    drop(eingang);
    let _ = kind.wait();
    if let Some(datei) = skript["ergebnis"].as_str() {
        let _ = fs::write(datei, ergebnis.to_string());
    }
    skript["strom"].as_str().unwrap_or("").to_owned()
}
