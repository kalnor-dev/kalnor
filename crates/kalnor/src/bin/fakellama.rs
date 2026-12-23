//! Test-Ersatz fuer `llama-server`: `/health`, `/slots`, `/v1/chat/completions`
//! (mit `timings`) und `/_sicht` (was der Prozess in seiner Huelle sieht).
//! Nur fuer Tests; wird nie von Kalnor selbst gestartet.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

const HILFE: &str = "\
-t,    --threads N                      number of CPU threads
-c,    --ctx-size N                     size of the prompt context
-fa,   --flash-attn [on|off|auto]       set Flash Attention use
-ctk,  --cache-type-k TYPE              KV cache data type for K
-ctv,  --cache-type-v TYPE              KV cache data type for V
-ncmoe, --n-cpu-moe N                   keep the MoE weights of the first N layers in the CPU
-ngl,  --gpu-layers, --n-gpu-layers N   max. number of layers to store in VRAM, either an exact number,
                                        'auto', or 'all' (default: auto)
-m,    --model FNAME                    model path to load
-md,   --model-draft FNAME              draft model
--spec-draft-n-max N                    number of tokens to draft
-a,    --alias STRING                   set model name aliases
--host HOST                             IP addresses to listen on
--port PORT                             port to listen
-np,   --parallel N                     number of server slots
--ui,  --webui, --no-ui, --no-webui     whether to enable the Web UI
--slots, --no-slots                     expose slots monitoring endpoint
--jinja, --no-jinja                     whether to use jinja template engine
";

fn antwort(strom: &mut TcpStream, status: &str, koerper: &Value) {
    let text = koerper.to_string();
    let _ = write!(
        strom,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
}

fn sicht(args: &[String]) -> Value {
    let modell = args
        .iter()
        .position(|a| a == "-m")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_default();
    let schreibbar = std::fs::OpenOptions::new()
        .append(true)
        .open(&modell)
        .is_ok();
    let home_eintraege: Vec<String> = std::fs::read_dir("/home")
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    let home = std::env::var("HOME").unwrap_or_default();
    let home_inhalt: Vec<String> = std::fs::read_dir(&home)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    json!({
        "args": args,
        "env": std::env::vars().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
        "home": home,
        "home_inhalt": home_inhalt,
        "home_eintraege": home_eintraege,
        "modell_pfad": modell,
        "modell_kopf": std::fs::read(&modell)
            .map(|b| String::from_utf8_lossy(&b[..b.len().min(24)]).into_owned())
            .unwrap_or_default(),
        "modell_lesbar": std::fs::File::open(&modell).is_ok(),
        "modell_schreibbar": schreibbar,
        "schreiben_tmp": std::fs::write("/tmp/probe", b"x").is_ok(),
        "schreiben_usr": std::fs::write("/usr/probe", b"x").is_ok(),
    })
}

fn bearbeiten(mut strom: TcpStream, args: &[String], aktiv: &AtomicBool) {
    let _ = strom.set_read_timeout(Some(Duration::from_secs(10)));
    let Ok(klon) = strom.try_clone() else {
        return;
    };
    let mut leser = BufReader::new(klon);
    let mut zeile = String::new();
    if leser.read_line(&mut zeile).unwrap_or(0) == 0 {
        return;
    }
    let mut teile = zeile.split_whitespace();
    let (methode, ziel) = (
        teile.next().unwrap_or("").to_owned(),
        teile.next().unwrap_or("").to_owned(),
    );
    let mut laenge = 0usize;
    loop {
        let mut kopf = String::new();
        if leser.read_line(&mut kopf).unwrap_or(0) == 0 || kopf == "\r\n" {
            break;
        }
        if let Some(w) = kopf.to_ascii_lowercase().strip_prefix("content-length:") {
            laenge = w.trim().parse().unwrap_or(0);
        }
    }
    let mut koerper = vec![0u8; laenge.min(1 << 20)];
    let _ = leser.read_exact(&mut koerper);
    let koerper = String::from_utf8_lossy(&koerper).into_owned();
    let pfad = ziel.split('?').next().unwrap_or("");
    match (methode.as_str(), pfad) {
        ("GET", "/health") => antwort(&mut strom, "200 OK", &json!({"status": "ok"})),
        ("GET", "/slots") => antwort(
            &mut strom,
            "200 OK",
            &json!([{"id": 0, "is_processing": aktiv.load(Ordering::Relaxed)}]),
        ),
        ("GET", "/v1/models") => antwort(&mut strom, "200 OK", &json!({"data": [{"id": "fake"}]})),
        ("GET", "/_sicht") => antwort(&mut strom, "200 OK", &sicht(args)),
        ("GET", "/_existiert") => {
            let p = ziel.split_once("p=").map_or("", |(_, p)| p);
            antwort(
                &mut strom,
                "200 OK",
                &json!({"exists": std::path::Path::new(p).exists()}),
            );
        }
        ("POST", "/v1/chat/completions") => {
            aktiv.store(true, Ordering::Relaxed);
            if koerper.contains("SLOW") {
                std::thread::sleep(Duration::from_secs(3));
            }
            let max_angegeben = serde_json::from_str::<Value>(&koerper)
                .ok()
                .and_then(|w| w.get("max_tokens").and_then(Value::as_u64));
            let max: u64 = max_angegeben.unwrap_or(16);
            // Messungen setzen `max_tokens` und enden an der Grenze (`length`); ein normaler
            // Lauf ohne Grenze endet regulaer (`stop`), sonst waere er eine abgeschnittene Antwort.
            let finish = if max_angegeben.is_some() {
                "length"
            } else {
                "stop"
            };
            let n = max.min(64);
            antwort(
                &mut strom,
                "200 OK",
                &json!({"choices": [{"index": 0, "finish_reason": finish,
                        "message": {"role": "assistant", "content": "hallo"}}],
                    "usage": {"prompt_tokens": 12, "completion_tokens": n, "total_tokens": 12 + n},
                    "timings": {"prompt_n": 12, "prompt_ms": 6.0, "prompt_per_second": 2000.0,
                        "predicted_n": n, "predicted_ms": n as f64 * 10.0, "predicted_per_second": 100.0}}),
            );
            aktiv.store(false, Ordering::Relaxed);
        }
        _ => antwort(
            &mut strom,
            "404 Not Found",
            &json!({"error": "nicht gefunden"}),
        ),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{HILFE}");
        // Das echte `--help` ist lang: Fuellzeilen (rund 200 KiB, unter der Grenze der
        // Hilfe-Sonde von 512 KiB) halten den Pfad "lange Hilfe" in jedem Test mit Start offen.
        for i in 0..4000 {
            println!("      --fuell-{i:04}  Fuellzeile, keine echte Option, nur Laenge der Hilfe");
        }
        return;
    }
    let port: u16 = args
        .iter()
        .position(|a| a == "--port")
        .and_then(|i| args.get(i + 1))
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);
    // Testhaken: traegt die Modell-Datei "langsam" im Kopf, laedt der Server 6 s, bevor er den
    // Port bindet (langsamer Modellstart, z. B. fuer Abbruch und Zeitlimit waehrend des Autostarts).
    let langsam = args
        .iter()
        .position(|a| a == "-m")
        .and_then(|i| args.get(i + 1))
        .and_then(|modell| std::fs::read(modell).ok())
        .is_some_and(|inhalt| {
            inhalt[..inhalt.len().min(64)]
                .windows(7)
                .any(|fenster| fenster == b"langsam")
        });
    if langsam {
        std::thread::sleep(Duration::from_secs(6));
    }
    let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) else {
        eprintln!("fakellama: Port {port} belegt");
        std::process::exit(1);
    };
    eprintln!("fakellama: listening on 127.0.0.1:{port}");
    let args = Arc::new(args);
    let aktiv = Arc::new(AtomicBool::new(false));
    for strom in listener.incoming().flatten() {
        let (args, aktiv) = (Arc::clone(&args), Arc::clone(&aktiv));
        std::thread::spawn(move || bearbeiten(strom, &args, &aktiv));
    }
}
