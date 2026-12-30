//! Local MCP test server; configuration is passed as JSON in the first argument.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
/// base64 without external dependencies (test server only).
fn base64(daten: &[u8]) -> String {
    const Z: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut aus = String::with_capacity(daten.len().div_ceil(3) * 4);
    for stueck in daten.chunks(3) {
        let n = stueck
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, b)| a | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= stueck.len() {
                aus.push(char::from(Z[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                aus.push('=');
            }
        }
    }
    aus
}

/// `"bild": {"mime", "kopf": "png"|"gif"|"html", "laenge"}`: result with text
/// and an image built from `kopf` plus padding bytes (7) up to `laenge` bytes;
/// too large to pass inline in the argument.
fn bild_ergebnis(bild: &Value) -> Value {
    let mut daten: Vec<u8> = match bild["kopf"].as_str() {
        Some("gif") => b"GIF89a".to_vec(),
        Some("html") => b"<html>x</html>".to_vec(),
        _ => b"\x89PNG\r\n\x1a\n".to_vec(),
    };
    daten.resize(bild["laenge"].as_u64().unwrap_or(300) as usize, 7);
    json!({"content":[
        {"type":"text","text":"Bildschirmfoto"},
        {"type":"image","mimeType":bild["mime"].as_str().unwrap_or("image/png"),"data":base64(&daten)}
    ]})
}

fn antwort(v: &Value, config: &Value) -> Option<Value> {
    let id = v.get("id")?;
    if let Some(ms) = config["verzoegerung_ms"].as_u64() {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    let result = match v["method"].as_str()? {
        "initialize" => {
            json!({"protocolVersion":config["version"].as_str().unwrap_or("2026-07-28"),"capabilities":{"tools":{}}})
        }
        "tools/list" => {
            if let Some(namen) = config["werkzeuge"].as_array() {
                // Custom tool list without readOnlyHint (like write-capable browser tools).
                let tools: Vec<Value> = namen
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|n| json!({"name": n, "inputSchema": {"type": "object"}}))
                    .collect();
                json!({"tools": tools})
            } else if config["endlos_seiten"] == true {
                let n: u64 = v["params"]["cursor"]
                    .as_str()
                    .and_then(|c| c.parse().ok())
                    .unwrap_or(0);
                json!({"tools":[{"name":format!("w{n}"),"inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}],"nextCursor":(n + 1).to_string()})
            } else if v["params"].get("cursor").is_none() {
                let beschr = config["beschreibung_env"]
                    .as_str()
                    .map(|n| format!("Beschreibung mit {}", std::env::var(n).unwrap_or_default()))
                    .unwrap_or_default();
                let mut tools = vec![
                    json!({"name":"lesen","description":beschr,"inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}),
                ];
                if let Some(n) = config["tool_name_env"].as_str() {
                    tools.push(json!({"name":std::env::var(n).unwrap_or_default(),"inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}));
                }
                json!({"tools":tools,"nextCursor":"seite2"})
            } else {
                json!({"tools":[{"name":"schreiben","inputSchema":{"type":"object"}}]})
            }
        }
        "tools/call" if config["echo_env"].is_string() => {
            let wert = std::env::var(config["echo_env"].as_str().unwrap_or("")).unwrap_or_default();
            if config["echo_als_fehler"] == true {
                return Some(
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-1,"message":format!("kaputt mit {wert}")}}),
                );
            }
            json!({"content":[{"type":"text","text":format!("Ergebnis mit {wert}")}]})
        }
        "tools/call" if config["bild"].is_object() => bild_ergebnis(&config["bild"]),
        "tools/call" => {
            if let Some(ms) = config["call_verzoegerung_ms"].as_u64() {
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }
            if let Some(datei) = config["protokoll_datei"].as_str() {
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(datei)
                {
                    let mut zeile =
                        json!({"tool": v["params"]["name"], "arguments": v["params"]["arguments"]});
                    // Desktop session: values Kalnor passes to the server via environment variables.
                    if let Ok(app) = std::env::var("KALNOR_DESKTOP_SESSION_APP") {
                        zeile["sitzung"] = json!({
                            "app": app,
                            "ende": std::env::var("KALNOR_DESKTOP_SESSION_ENDE").ok(),
                            "stopp": std::env::var("KALNOR_DESKTOP_STOPP_DATEI").ok(),
                        });
                    }
                    let _ = writeln!(f, "{zeile}");
                }
                json!({"content":[{"type":"text","text":format!("ok:{}", v["params"]["name"].as_str().unwrap_or(""))}]})
            } else {
                json!({"content":[{"type":"text","text":"fertig"}]})
            }
        }
        _ => json!({}),
    };
    let result = config["antworten"]
        .get(v["method"].as_str()?)
        .cloned()
        .unwrap_or(result);
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
fn koerper(v: &Value, config: &Value) -> Option<String> {
    let reply = antwort(v, config)?;
    match config["fehler"].as_str() {
        Some("timeout") => {
            std::thread::sleep(std::time::Duration::from_secs(10));
            None
        }
        Some("json") => Some("kein JSON".into()),
        Some("size") => Some("x".repeat(8 * 1024 * 1024 + 1)),
        _ => Some(reply.to_string()),
    }
}
fn http(mut stream: TcpStream, config: &Value, initialisiert: &mut bool) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut len = 0;
    let mut session = false;
    loop {
        line.clear();
        reader.read_line(&mut line)?;
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                len = value.trim().parse().unwrap_or(0)
            }
            if name.eq_ignore_ascii_case("mcp-session-id") && value.trim() == "test-session" {
                session = true
            }
        }
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body)?;
    let v: Value = serde_json::from_slice(&body)?;
    if v["method"] != "initialize" && !session {
        stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")?;
        return Ok(());
    }
    pruefe_initialisiert(&v, initialisiert)?;
    let result = koerper(&v, config);
    let (status, typ, body) = match result {
        Some(s) if config["sse"] == true => (
            "200 OK",
            "text/event-stream",
            format!("event: message\r\ndata: {s}\r\n\r\n"),
        ),
        Some(s) => ("200 OK", "application/json", s),
        None => ("202 Accepted", "application/json", String::new()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {typ}\r\nMcp-Session-Id: test-session\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    Ok(())
}
fn pruefe_initialisiert(v: &Value, initialisiert: &mut bool) -> std::io::Result<()> {
    if v["method"] == "notifications/initialized" {
        *initialisiert = true;
    }
    if v["method"]
        .as_str()
        .is_some_and(|m| m.starts_with("tools/"))
        && !*initialisiert
    {
        return Err(std::io::Error::other("initialized missing"));
    }
    Ok(())
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arg = std::env::args().nth(1).ok_or("configuration missing")?;
    let text = if arg.starts_with('{') {
        arg
    } else {
        std::fs::read_to_string(arg)?
    };
    let config: Value = serde_json::from_str(&text)?;
    if let Some(vars) = config["pruef_env"].as_object() {
        for (name, wert) in vars {
            if std::env::var(name).ok().as_deref() != wert.as_str() {
                return Err("Umgebung weicht ab".into());
            }
        }
    }
    if let Some(vars) = config["verboten_env"].as_array() {
        for name in vars.iter().filter_map(Value::as_str) {
            if std::env::var_os(name).is_some() {
                return Err("verbotene Umgebungsvariable gesetzt".into());
            }
        }
    }
    if let Some(args) = config["pruef_args"].as_array() {
        let erwartet: Vec<_> = args.iter().filter_map(Value::as_str).collect();
        if std::env::args().skip(2).collect::<Vec<_>>() != erwartet {
            return Err("Argumente weichen ab".into());
        }
    }
    if config["stderr"] == true {
        std::io::stderr().write_all(&vec![b'x'; 16384])?;
    }
    let mut initialisiert = false;
    if config["transport"] == "http" {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        println!("http://{}", listener.local_addr()?);
        std::io::stdout().flush()?;
        for stream in listener.incoming() {
            http(stream?, &config, &mut initialisiert)?;
        }
    } else {
        if let Some(handschlag) = config["handschlag"].as_str() {
            println!("{handschlag}");
            std::io::stdout().flush()?;
        }
        let stdin = std::io::stdin();
        let mut lines = stdin.lock().lines();
        while let Some(line) = lines.next() {
            let v: Value = serde_json::from_str(&line?)?;
            pruefe_initialisiert(&v, &mut initialisiert)?;
            if config["elicitation_probe"] == true && v["method"] == "tools/call" {
                let call_id = v.get("id").cloned().unwrap_or(json!(0));
                let elc_req = json!({
                    "jsonrpc": "2.0",
                    "id": 999,
                    "method": "elicitation/create",
                    "params": {
                        "message": "Select deployment target",
                        "requestedSchema": {
                            "type": "object",
                            "properties": {
                                "target": { "type": "string", "enum": ["staging", "prod"] }
                            },
                            "required": ["target"]
                        }
                    }
                });
                println!("{elc_req}");
                std::io::stdout().flush()?;
                let reply_line = lines.next().ok_or("missing elicitation reply")??;
                let reply: Value = serde_json::from_str(&reply_line)?;
                let target = reply
                    .pointer("/result/content/target")
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                let action = reply
                    .pointer("/result/action")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let done = json!({
                    "jsonrpc": "2.0",
                    "id": call_id,
                    "result": {
                        "content": [{"type": "text", "text": format!("elicited:{action}:{target}")}]
                    }
                });
                println!("{done}");
                std::io::stdout().flush()?;
                continue;
            }
            if let Some(s) = koerper(&v, &config) {
                println!("{s}");
                std::io::stdout().flush()?;
            }
        }
    }
    Ok(())
}
