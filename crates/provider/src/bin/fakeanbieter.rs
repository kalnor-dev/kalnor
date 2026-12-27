//! Test-Hilfsbinary: spielt einen OpenAI-kompatiblen Chat-Completions-Server.
//!
//! Aufruf: `fakeanbieter <skript> <anfragen_datei> <port_datei>`.
//!
//! - Binden an `127.0.0.1:0`; der tatsaechliche Port wird als Dezimalzahl
//!   plus Zeilenumbruch in `port_datei` geschrieben.
//! - Das Skript ist JSONL, eine Antwort je Zeile:
//!   `{"status":200,"body":{...},"delay_ms":0,"retry_after":null}`.
//!   Sind keine Eintraege mehr da, antwortet der Server mit 500 und `{}`.
//! - Streaming (Paket R23): ein Eintrag mit `stream` (Liste von Rahmen) antwortet als
//!   `text/event-stream` mit `Transfer-Encoding: chunked`. Ein Rahmen ist ein JSON-Objekt
//!   (wird `data: <json>`) oder eine Zeichenkette (roh, etwa `": keep-alive"` oder
//!   `"data: [DONE]"`; es folgt eine Leerzeile). Weitere Felder: `chunk_delay_ms` (Pause
//!   nach jedem Rahmen), `ohne_done` (kein abschliessendes `data: [DONE]`), `abbruch_nach`
//!   (Verbindung nach n Rahmen ohne Ende der Antwort schliessen), `haengen_nach` (nach n
//!   Rahmen die Verbindung 30 s offen halten, ohne ein Byte), `content_type` (ersetzt den
//!   Content-Type; `application/json` mit `body` simuliert einen Server ohne SSE).
//! - Je Verbindung wird genau eine HTTP/1.1-Anfrage gelesen (Content-Length)
//!   und beantwortet, danach schliesst die Verbindung.
//! - Jede empfangene Anfrage landet als JSON-Zeile in `anfragen_datei`:
//!   Methode, Pfad, Header (Werte von `Authorization` und `x-api-key` ersetzt durch
//!   `<weggelassen>`) und Body.
//! - Anthropic-Modus (Protokoll `anthropic_messages`, Paket P5): kein eigener Schalter, das
//!   Skript liefert die Bodies der Messages API (`content`-Bloecke, `stop_reason`, `usage`,
//!   Fehler als `{"type":"error","error":{"type":...}}`); der Server prueft nur den Pfad
//!   (`path` im Eintrag) und protokolliert Header und Body wie sonst.

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::net::{TcpListener, TcpStream};

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct AntwortEintrag {
    #[serde(default = "standard_status")]
    status: u16,
    #[serde(default)]
    body: Value,
    #[serde(default)]
    delay_ms: u64,
    #[serde(default)]
    retry_after: Option<u64>,
    /// Optional erwarteter Request-Pfad fuer Provider-Quota-Endpunkte.
    #[serde(default)]
    path: Option<String>,
    /// SSE-Rahmen (siehe Kopfkommentar); ohne diese Liste antwortet der Eintrag mit `body`.
    #[serde(default)]
    stream: Option<Vec<Value>>,
    #[serde(default)]
    chunk_delay_ms: u64,
    #[serde(default)]
    ohne_done: bool,
    #[serde(default)]
    abbruch_nach: Option<usize>,
    #[serde(default)]
    haengen_nach: Option<usize>,
    #[serde(default)]
    content_type: Option<String>,
    /// Antwort ohne Strom, deren Body kuerzer endet als `Content-Length` (Verbindung reisst
    /// nach dem Senden ab).
    #[serde(default)]
    body_abbruch: bool,
}

fn standard_status() -> u16 {
    200
}

fn main() {
    let argumente: Vec<String> = std::env::args().collect();
    if argumente.len() != 4 {
        eprintln!("fakeanbieter: expected <script> <requests_file> <port_file>");
        std::process::exit(2);
    }
    if let Err(fehler) = server(&argumente[1], &argumente[2], &argumente[3]) {
        eprintln!("fakeanbieter: {fehler}");
        std::process::exit(1);
    }
}

fn server(skript_pfad: &str, anfragen_pfad: &str, port_pfad: &str) -> io::Result<()> {
    let antworten = lade_skript(skript_pfad)?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    fs::write(port_pfad, format!("{port}\n"))?;

    let anfragen_datei = File::create(anfragen_pfad)?;
    let mut anfragen = BufWriter::new(anfragen_datei);
    let mut index = 0_usize;

    for stream in listener.incoming() {
        let mut stream = match stream {
            Ok(stream) => stream,
            Err(_) => continue,
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let anfrage = match lese_anfrage(&mut stream) {
            Ok(anfrage) => anfrage,
            Err(_) => continue,
        };
        schreibe_anfrage(&mut anfragen, &anfrage)?;

        let antwort = antworten
            .get(index)
            .cloned()
            .unwrap_or_else(|| AntwortEintrag {
                status: 500,
                body: Value::Object(Map::new()),
                delay_ms: 0,
                retry_after: None,
                path: None,
                stream: None,
                chunk_delay_ms: 0,
                ohne_done: false,
                abbruch_nach: None,
                haengen_nach: None,
                content_type: None,
                body_abbruch: false,
            });
        index += 1;
        if antwort
            .path
            .as_deref()
            .is_some_and(|expected| request_path(&anfrage.zeile) != expected)
        {
            schreibe_antwort(
                &mut stream,
                &AntwortEintrag {
                    status: 404,
                    body: Value::Object(Map::new()),
                    delay_ms: 0,
                    retry_after: None,
                    path: None,
                    stream: None,
                    chunk_delay_ms: 0,
                    ohne_done: false,
                    abbruch_nach: None,
                    haengen_nach: None,
                    content_type: None,
                    body_abbruch: false,
                },
            )?;
            continue;
        }
        if antwort.delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(antwort.delay_ms));
        }
        schreibe_antwort(&mut stream, &antwort)?;
    }
    Ok(())
}

fn request_path(request_line: &str) -> &str {
    request_line
        .split_ascii_whitespace()
        .nth(1)
        .unwrap_or_default()
}

fn lade_skript(pfad: &str) -> io::Result<Vec<AntwortEintrag>> {
    let text = fs::read_to_string(pfad)?;
    let mut antworten = Vec::new();
    for zeile in text
        .lines()
        .map(str::trim)
        .filter(|zeile| !zeile.is_empty())
    {
        match serde_json::from_str::<AntwortEintrag>(zeile) {
            Ok(eintrag) => antworten.push(eintrag),
            Err(fehler) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Invalid script line: {fehler}"),
                ));
            }
        }
    }
    Ok(antworten)
}

struct Anfrage {
    zeile: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn lese_anfrage(stream: &mut TcpStream) -> io::Result<Anfrage> {
    let mut puffer = Vec::new();
    let mut stueck = [0_u8; 4096];
    let ende = b"\r\n\r\n";
    while !enthaelt(&puffer, ende) && puffer.len() <= 64 * 1024 {
        let gelesen = stream.read(&mut stueck)?;
        if gelesen == 0 {
            break;
        }
        puffer.extend_from_slice(&stueck[..gelesen]);
    }
    let position = suche(&puffer, ende)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Missing header terminator"))?;
    let kopf = String::from_utf8_lossy(&puffer[..position]).into_owned();
    let mut rest: Vec<u8> = puffer[position + 4..].to_vec();

    let mut zeilen = kopf.split("\r\n");
    let zeile = zeilen.next().unwrap_or_default().to_owned();
    let mut headers = Vec::new();
    for kopzeile in zeilen {
        if let Some((name, wert)) = kopzeile.split_once(':') {
            headers.push((name.trim().to_owned(), wert.trim().to_owned()));
        }
    }
    let content_length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, wert)| wert.parse::<usize>().ok())
        .unwrap_or(0);
    while rest.len() < content_length {
        let gelesen = stream.read(&mut stueck)?;
        if gelesen == 0 {
            break;
        }
        rest.extend_from_slice(&stueck[..gelesen]);
    }
    rest.truncate(content_length);
    Ok(Anfrage {
        zeile,
        headers,
        body: rest,
    })
}

fn enthaelt(puffer: &[u8], marke: &[u8]) -> bool {
    suche(puffer, marke).is_some()
}

fn suche(puffer: &[u8], marke: &[u8]) -> Option<usize> {
    puffer
        .windows(marke.len())
        .position(|fenster| fenster == marke)
}

fn schreibe_anfrage(ausgabe: &mut BufWriter<File>, anfrage: &Anfrage) -> io::Result<()> {
    let mut headers = Map::new();
    for (name, wert) in &anfrage.headers {
        let wert = if name.eq_ignore_ascii_case("authorization")
            || name.eq_ignore_ascii_case("x-api-key")
        {
            "<weggelassen>".to_owned()
        } else {
            wert.clone()
        };
        headers.insert(name.clone(), Value::String(wert));
    }
    let mut teile = anfrage.zeile.splitn(3, ' ');
    let methode = teile.next().unwrap_or_default();
    let pfad = teile.next().unwrap_or_default();
    let body = serde_json::from_slice::<Value>(&anfrage.body)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&anfrage.body).into_owned()));
    let zeile = serde_json::json!({
        "methode": methode,
        "path": pfad,
        "headers": headers,
        "body": body,
    });
    serde_json::to_writer(&mut *ausgabe, &zeile)?;
    ausgabe.write_all(b"\n")?;
    ausgabe.flush()
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        529 => "Overloaded",
        _ => "Status",
    }
}

fn schreibe_strom(
    stream: &mut TcpStream,
    antwort: &AntwortEintrag,
    rahmen: &[Value],
) -> io::Result<()> {
    let typ = antwort
        .content_type
        .as_deref()
        .unwrap_or("text/event-stream");
    let kopf = format!(
        "HTTP/1.1 {status} {text}\r\nContent-Type: {typ}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        status = antwort.status,
        text = status_text(antwort.status),
    );
    stream.write_all(kopf.as_bytes())?;
    stream.flush()?;
    let mut senden = |inhalt: &str| -> io::Result<()> {
        stream.write_all(format!("{:x}\r\n", inhalt.len()).as_bytes())?;
        stream.write_all(inhalt.as_bytes())?;
        stream.write_all(b"\r\n")?;
        stream.flush()?;
        if antwort.chunk_delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(antwort.chunk_delay_ms));
        }
        Ok(())
    };
    let mut alle: Vec<String> = rahmen
        .iter()
        .map(|r| match r {
            Value::String(roh) => format!("{roh}\n\n"),
            anderes => format!("data: {anderes}\n\n"),
        })
        .collect();
    if !antwort.ohne_done && antwort.abbruch_nach.is_none() && antwort.haengen_nach.is_none() {
        alle.push("data: [DONE]\n\n".to_owned());
    }
    for (index, text) in alle.iter().enumerate() {
        if antwort.abbruch_nach == Some(index) {
            // Verbindung ohne Ende der Antwort schliessen (abgerissener Strom).
            return Ok(());
        }
        if antwort.haengen_nach == Some(index) {
            std::thread::sleep(Duration::from_secs(30));
            return Ok(());
        }
        senden(text)?;
    }
    if antwort.abbruch_nach.is_some_and(|n| n >= alle.len()) {
        return Ok(());
    }
    if antwort.haengen_nach.is_some_and(|n| n >= alle.len()) {
        std::thread::sleep(Duration::from_secs(30));
        return Ok(());
    }
    stream.write_all(b"0\r\n\r\n")?;
    stream.flush()
}

fn schreibe_antwort(stream: &mut TcpStream, antwort: &AntwortEintrag) -> io::Result<()> {
    if let Some(rahmen) = &antwort.stream {
        return schreibe_strom(stream, antwort, rahmen);
    }
    let body = serde_json::to_string(&antwort.body)
        .map_err(|fehler| io::Error::new(io::ErrorKind::InvalidData, fehler.to_string()))?;
    let mut kopf = format!(
        "HTTP/1.1 {status} {text}\r\nContent-Type: application/json\r\nContent-Length: {laenge}\r\nConnection: close\r\n",
        status = antwort.status,
        text = status_text(antwort.status),
        laenge = body.len() + if antwort.body_abbruch { 200 } else { 0 }
    );
    if let Some(sekunden) = antwort.retry_after {
        kopf.push_str(&format!("Retry-After: {sekunden}\r\n"));
    }
    kopf.push_str("\r\n");
    stream.write_all(kopf.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()?;
    if antwort.body_abbruch {
        // Der Body ist kuerzer als angekuendigt: der Client sieht eine abgerissene Antwort.
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }
    Ok(())
}
