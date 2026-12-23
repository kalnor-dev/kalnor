//! `kalnor local bench`: gleicher Prompt gegen mehrere lokale Server,
//! Kaltstart getrennt, Werte aus den Server-Angaben, VRAM ueber nvidia-smi.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kalnor_provider::loopback_url_pruefen;
use serde::Serialize;
use serde_json::{Value, json};

use super::hardware::{self, Hardware};
use super::lauf::{self, Art};
use super::ollama;
use crate::fehler::Fehler;
use crate::konfig;
use crate::lokal::{self, Server};

/// Name der Ergebnisdatei in `KALNOR_DATA`.
pub const DATEI: &str = "local-bench.jsonl";
const ANFRAGE_FRIST: Duration = Duration::from_secs(900);
const ANTWORT_GRENZE: u64 = 8 * 1024 * 1024;

/// Gesamtfrist einer Messung.
pub const GESAMTFRIST: Duration = Duration::from_secs(15 * 60);
/// Hoechstens so viele Server je Auftrag.
pub const MAX_SERVER: usize = 4;
/// Hoechstens so viele Messlaeufe je Server.
pub const MAX_LAEUFE: u32 = 5;

/// Abbruch und Gesamtfrist einer Messung.
#[derive(Clone)]
pub struct Steuerung {
    /// Gemeinsames Abbruch-Flag fuer den laufenden Messauftrag.
    pub abbruch: Arc<AtomicBool>,
    ende: Instant,
}

impl Steuerung {
    /// Erzeugt eine neue Steuerung mit Abbruch-Flag und relativer Gesamtfrist.
    #[must_use]
    pub fn neu(abbruch: Arc<AtomicBool>, frist: Duration) -> Self {
        Self {
            abbruch,
            ende: Instant::now() + frist,
        }
    }

    /// Grund zum Aufhoeren, falls es einen gibt.
    #[must_use]
    pub fn grund(&self) -> Option<&'static str> {
        if self.abbruch.load(Ordering::Relaxed) {
            Some("abgebrochen")
        } else if Instant::now() >= self.ende {
            Some("Gesamtfrist abgelaufen")
        } else {
            None
        }
    }

    fn rest(&self) -> Duration {
        self.ende.saturating_duration_since(Instant::now())
    }
}

/// Parameter von `local bench`.
#[derive(Debug, Clone)]
pub struct Auftrag {
    /// Leer: alle Server, die das Modell bedienen koennen.
    pub servers: Vec<String>,
    /// Zu messender Modellname oder Ollama-Bezeichner.
    pub model: String,
    /// Gewuenschte Promptlaenge in Tokens.
    pub prompt_tokens: u32,
    /// Gewuenschte Ausgabelaenge in Tokens.
    pub gen_tokens: u32,
    /// Anzahl der Wiederholungen je Server.
    pub runs: u32,
}

/// Ein Messlauf.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Messung {
    /// Anzahl der verarbeiteten Prompt-Tokens.
    pub prompt_n: u64,
    /// Prompt-Verarbeitungsrate in Tokens pro Sekunde.
    pub prompt_tps: Option<f64>,
    /// Anzahl der erzeugten Ausgabe-Tokens.
    pub gen_n: u64,
    /// Ausgaberate in Tokens pro Sekunde.
    pub gen_tps: Option<f64>,
    /// Ladezeit in ms, soweit der Server sie meldet (Ollama `load_duration`).
    pub load_ms: Option<f64>,
    /// Gemessene Wanduhrzeit des Laufs in Millisekunden.
    pub wall_ms: f64,
    /// `server` (Zeiten des Servers) oder `wanduhr`.
    pub quelle: String,
    /// Ob dieser Lauf als Kaltstart eingestuft wurde.
    pub kalt: bool,
}

/// Ergebnis je Server.
#[derive(Debug, Clone, Serialize)]
pub struct Ergebnis {
    /// Name des gemessenen Servers.
    pub server: String,
    /// Serverart (z.B. `llamacpp`, `ollama`).
    pub kind: String,
    /// Gemessener Modellname.
    pub model: String,
    /// Serialisierte Servereinstellungen (oder `null`).
    pub settings: Value,
    /// Einzelne Messlaeufe.
    pub runs: Vec<Messung>,
    /// Median der Prompt-Tokens/s (vorzugsweise aus warmen Laeufen).
    pub median_prompt_tps: Option<f64>,
    /// Median der Ausgabe-Tokens/s (vorzugsweise aus warmen Laeufen).
    pub median_gen_tps: Option<f64>,
    /// Ladezeit des Kaltstarts in ms (Start des verwalteten Servers oder Ollama-`load_duration`).
    pub ladezeit_ms: Option<f64>,
    /// Belegtes VRAM vor der Messung in MiB.
    pub vram_vorher_mib: Option<u64>,
    /// Belegtes VRAM nach der Messung in MiB.
    pub vram_nachher_mib: Option<u64>,
    /// Optionaler Hinweis bei Ueberspringen, Abbruch oder Fehlern.
    pub hinweis: Option<String>,
    /// Fehler beim Aufraeumen (selbst gestarteten Server anhalten, Ollama entladen).
    pub bereinigung: Option<String>,
}

fn bedienung(text: impl Into<String>) -> Fehler {
    Fehler::Llama(super::Kategorie::KonfigUngueltig, text.into())
}

/// Agent fuer kurze Abfragen (`/api/ps`): feste, kurze Frist.
fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .max_redirects(0)
        .build()
        .into()
}

/// Dekodiert einen `Transfer-Encoding: chunked`-Koerper.
fn chunked_dekodieren(roh: &[u8]) -> Result<Vec<u8>, String> {
    let mut aus = Vec::new();
    let mut rest = roh;
    loop {
        let ende = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "Chunk-Kopf unvollständig".to_owned())?;
        let kopf =
            std::str::from_utf8(&rest[..ende]).map_err(|_| "Chunk-Kopf ungültig".to_owned())?;
        let groesse = usize::from_str_radix(kopf.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| "Chunk-Größe ungültig".to_owned())?;
        rest = &rest[ende + 2..];
        if groesse == 0 {
            return Ok(aus);
        }
        let mit_ende = groesse.checked_add(2);
        let gesamt = aus.len().checked_add(groesse);
        if mit_ende.is_none_or(|n| rest.len() < n)
            || gesamt.is_none_or(|g| g > ANTWORT_GRENZE as usize)
        {
            return Err("Chunk unvollständig".to_owned());
        }
        aus.extend_from_slice(&rest[..groesse]);
        rest = &rest[groesse + 2..];
    }
}

/// POST per Loopback-Socket. Der Socket liegt in `slot`, damit ein Abbruch die Verbindung
/// schliessen und den blockierten Lesevorgang beenden kann. `frist` ist die GESAMTfrist
/// (Deadline); `steuerung` wird beim Veroeffentlichen des Sockets und vor dem Senden erneut
/// geprueft (ein Abbruch waehrend `connect` bleibt so nicht wirkungslos).
fn http_post(
    url: &str,
    koerper: &Value,
    frist: Duration,
    slot: &Mutex<Option<TcpStream>>,
    steuerung: Option<&Steuerung>,
) -> Result<Value, String> {
    let ende = Instant::now() + frist;
    let abbruch = || steuerung.and_then(Steuerung::grund);
    if let Some(grund) = abbruch() {
        return Err(grund.to_owned());
    }
    loopback_url_pruefen(url).map_err(|e| e.to_string())?;
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| "nur http auf Loopback".to_owned())?;
    let (authority, pfad) = rest
        .split_once('/')
        .map_or((rest, "/".to_owned()), |(a, p)| (a, format!("/{p}")));
    let adresse = if authority.contains(':') {
        authority.to_owned()
    } else {
        format!("{authority}:80")
    };
    let ziel = adresse
        .to_socket_addrs()
        .map_err(|f| f.to_string())?
        .next()
        .ok_or_else(|| "Adresse nicht auflösbar".to_owned())?;
    let verbinden = Duration::from_secs(5).min(ende.saturating_duration_since(Instant::now()));
    let mut strom = TcpStream::connect_timeout(&ziel, verbinden.max(Duration::from_millis(1)))
        .map_err(|f| f.to_string())?;
    *slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some(strom.try_clone().map_err(|f| f.to_string())?);
    // Nach dem Veroeffentlichen erneut pruefen: ein Abbruch waehrend connect schliesst hier.
    if let Some(grund) = abbruch() {
        let _ = strom.shutdown(std::net::Shutdown::Both);
        return Err(grund.to_owned());
    }
    strom
        .set_write_timeout(Some(Duration::from_secs(10)))
        .map_err(|f| f.to_string())?;
    let text = koerper.to_string();
    write!(
        strom,
        "POST {pfad} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    )
    .map_err(|f| f.to_string())?;
    let roh = lese_http_antwort(&strom, ende)?;
    parse_http_json_antwort(&roh)
}

fn lese_http_antwort(strom: &TcpStream, ende: Instant) -> Result<Vec<u8>, String> {
    // Lesen mit Deadline: die Restzeit gilt je read als Timeout.
    let mut roh = Vec::new();
    let mut puffer = [0u8; 16384];
    loop {
        let rest_zeit = ende.saturating_duration_since(Instant::now());
        if rest_zeit.is_zero() {
            return Err("Frist abgelaufen".to_owned());
        }
        strom
            .set_read_timeout(Some(rest_zeit))
            .map_err(|f| f.to_string())?;
        match (&*strom).read(&mut puffer) {
            Ok(0) => return Ok(roh),
            Ok(n) => {
                roh.extend_from_slice(&puffer[..n]);
                if roh.len() as u64 > ANTWORT_GRENZE {
                    return Err("Antwort zu groß".to_owned());
                }
            }
            Err(f)
                if matches!(
                    f.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err("Frist abgelaufen".to_owned());
            }
            Err(f) if f.kind() == std::io::ErrorKind::Interrupted => {}
            Err(f) => return Err(f.to_string()),
        }
    }
}

fn parse_http_json_antwort(roh: &[u8]) -> Result<Value, String> {
    let trenner = roh
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "Antwort unvollständig".to_owned())?;
    let kopf = String::from_utf8_lossy(&roh[..trenner]).into_owned();
    let mut zeilen = kopf.lines();
    let status: u16 = zeilen
        .next()
        .and_then(|z| z.split_whitespace().nth(1))
        .and_then(|z| z.parse().ok())
        .ok_or_else(|| "Statuszeile ungültig".to_owned())?;
    let chunked = zeilen.any(|z| {
        let z = z.to_ascii_lowercase();
        z.starts_with("transfer-encoding:") && z.contains("chunked")
    });
    let body = &roh[trenner + 4..];
    let body = if chunked {
        chunked_dekodieren(body)?
    } else {
        body.to_vec()
    };
    if status != 200 {
        return Err(format!(
            "HTTP {status}: {}",
            String::from_utf8_lossy(&body)
                .chars()
                .take(200)
                .collect::<String>()
        ));
    }
    serde_json::from_slice(&body).map_err(|f| f.to_string())
}

/// POST ohne Abbruchsteuerung (Aufraeumen).
fn post_roh(url: &str, koerper: &Value, frist: Duration) -> Result<Value, String> {
    http_post(url, koerper, frist, &Mutex::new(None), None)
}

/// Anfrage in eigenem Thread. Bei Abbruch oder Fristende wird die Verbindung geschlossen;
/// der Lesevorgang endet sofort, der Server bricht die Generierung ab.
fn post_json(url: &str, koerper: &Value, steuerung: &Steuerung) -> Result<Value, String> {
    if let Some(grund) = steuerung.grund() {
        return Err(grund.to_owned());
    }
    let frist = ANFRAGE_FRIST.min(steuerung.rest());
    let slot: Arc<Mutex<Option<TcpStream>>> = Arc::new(Mutex::new(None));
    let (sender, empfaenger) = std::sync::mpsc::channel();
    let (url, koerper, slot_thread) = (url.to_owned(), koerper.clone(), Arc::clone(&slot));
    let steuerung_thread = steuerung.clone();
    std::thread::spawn(move || {
        let _ = sender.send(http_post(
            &url,
            &koerper,
            frist,
            &slot_thread,
            Some(&steuerung_thread),
        ));
    });
    loop {
        match empfaenger.recv_timeout(Duration::from_millis(100)) {
            Ok(ergebnis) => return ergebnis,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if let Some(grund) = steuerung.grund() {
                    if let Some(strom) = slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                    {
                        let _ = strom.shutdown(std::net::Shutdown::Both);
                    }
                    // Der Thread endet jetzt; kurz abwarten, damit nichts nachlaeuft.
                    let _ = empfaenger.recv_timeout(Duration::from_secs(2));
                    return Err(grund.to_owned());
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("Anfrage abgebrochen".to_owned());
            }
        }
    }
}

/// Prompt mit ungefaehr `tokens` Tokens; die Kennung vorn verhindert Prompt-Cache-Treffer.
#[must_use]
pub fn prompt_bauen(tokens: u32, kennung: &str) -> String {
    let satz = "the quick brown fox jumps over the lazy dog ";
    let wiederholungen = (tokens / 9).max(1) as usize;
    format!(
        "Run {kennung}. Read the following text and then write a long, detailed story about it.\n{}",
        satz.repeat(wiederholungen)
    )
}

/// Median einer Liste (ignoriert `None`).
#[must_use]
pub fn median(werte: &[Option<f64>]) -> Option<f64> {
    let mut v: Vec<f64> = werte
        .iter()
        .flatten()
        .copied()
        .filter(|w| w.is_finite())
        .collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let mitte = v.len() / 2;
    Some(if v.len() % 2 == 1 {
        v[mitte]
    } else {
        (v[mitte - 1] + v[mitte]) / 2.0
    })
}

fn zahl(w: &Value, pfad: &str) -> Option<f64> {
    w.pointer(pfad).and_then(Value::as_f64)
}

/// Liest eine llama.cpp-Antwort (`timings`, sonst `usage` und Wanduhr).
#[must_use]
pub fn messung_aus_llama(antwort: &Value, wall: Duration) -> Messung {
    let wall_ms = wall.as_secs_f64() * 1000.0;
    if let Some(t) = antwort.get("timings") {
        let tps = |n: &str, ms: &str, rate: &str| {
            zahl(t, rate).or_else(|| match (zahl(t, n), zahl(t, ms)) {
                (Some(n), Some(ms)) if ms > 0.0 => Some(n / (ms / 1000.0)),
                _ => None,
            })
        };
        return Messung {
            prompt_n: zahl(t, "/prompt_n").unwrap_or(0.0) as u64,
            prompt_tps: tps("/prompt_n", "/prompt_ms", "/prompt_per_second"),
            gen_n: zahl(t, "/predicted_n").unwrap_or(0.0) as u64,
            gen_tps: tps("/predicted_n", "/predicted_ms", "/predicted_per_second"),
            load_ms: None,
            wall_ms,
            quelle: "server".to_owned(),
            kalt: false,
        };
    }
    wanduhr(antwort, wall_ms)
}

fn wanduhr(antwort: &Value, wall_ms: f64) -> Messung {
    let gen_n = zahl(antwort, "/usage/completion_tokens").unwrap_or(0.0) as u64;
    Messung {
        prompt_n: zahl(antwort, "/usage/prompt_tokens").unwrap_or(0.0) as u64,
        prompt_tps: None,
        gen_n,
        gen_tps: (gen_n > 0 && wall_ms > 0.0).then(|| gen_n as f64 / (wall_ms / 1000.0)),
        load_ms: None,
        wall_ms,
        quelle: "wanduhr".to_owned(),
        kalt: false,
    }
}

/// Liest eine Ollama-Antwort (`eval_count`, `eval_duration` in ns).
#[must_use]
pub fn messung_aus_ollama(antwort: &Value, wall: Duration) -> Messung {
    let wall_ms = wall.as_secs_f64() * 1000.0;
    let rate = |n: &str, d: &str| match (zahl(antwort, n), zahl(antwort, d)) {
        (Some(n), Some(d)) if d > 0.0 => Some(n / (d / 1e9)),
        _ => None,
    };
    Messung {
        prompt_n: zahl(antwort, "/prompt_eval_count").unwrap_or(0.0) as u64,
        prompt_tps: rate("/prompt_eval_count", "/prompt_eval_duration"),
        gen_n: zahl(antwort, "/eval_count").unwrap_or(0.0) as u64,
        gen_tps: rate("/eval_count", "/eval_duration"),
        load_ms: zahl(antwort, "/load_duration").map(|ns| ns / 1e6),
        wall_ms,
        quelle: "server".to_owned(),
        kalt: false,
    }
}

fn modell_ohne_praefix<'a>(modell: &'a str, server: &str) -> &'a str {
    modell
        .strip_prefix(&format!("{server}:"))
        .or_else(|| modell.strip_prefix("ollama:"))
        .unwrap_or(modell)
}

/// Passt die Konfiguration des verwalteten Servers zum gemessenen Ollama-Modell?
fn verwaltet_passt(server: &Server, modell: &str) -> bool {
    server
        .managed
        .as_ref()
        .is_some_and(|m| m.model == format!("ollama:{modell}") || m.model == modell)
}

/// Ist das Modell in Ollama geladen? Fehler, Timeout und ungueltiges JSON sind
/// "Zustand unbekannt" (Err), nie "entladen".
fn ollama_geladen(origin: &str, modell: &str) -> Result<bool, String> {
    let url = format!("{origin}/api/ps");
    loopback_url_pruefen(&url).map_err(|e| e.to_string())?;
    let mut antwort = agent()
        .get(&url)
        .call()
        .map_err(|f| format!("/api/ps: {f}"))?;
    if antwort.status().as_u16() != 200 {
        return Err(format!("/api/ps: HTTP {}", antwort.status().as_u16()));
    }
    let mut bytes = Vec::new();
    antwort
        .body_mut()
        .as_reader()
        .take(ANTWORT_GRENZE)
        .read_to_end(&mut bytes)
        .map_err(|f| format!("/api/ps: {f}"))?;
    let wert: Value = serde_json::from_slice(&bytes).map_err(|f| format!("/api/ps: {f}"))?;
    let liste = wert
        .get("models")
        .and_then(Value::as_array)
        .ok_or_else(|| "/api/ps: Antwort ohne models".to_owned())?;
    Ok(liste.iter().any(|m| {
        m.get("name").and_then(Value::as_str) == Some(modell)
            || m.get("model").and_then(Value::as_str) == Some(modell)
    }))
}

/// Entlaedt ein Ollama-Modell (`keep_alive: 0`) und prueft ueber `/api/ps`, bis es weg ist.
/// Wiederholt bis zu 30 s; Fehler werden gemeldet, nicht verschluckt.
fn ollama_entladen(origin: &str, modell: &str) -> Result<(), String> {
    let frist = if cfg!(debug_assertions) {
        std::env::var("KALNOR_BENCH_ENTLADEN_FRIST_S")
            .ok()
            .and_then(|w| w.parse().ok())
            .unwrap_or(30)
    } else {
        30
    };
    let ende = Instant::now() + Duration::from_secs(frist);
    let mut letzter = String::from("Modell weiterhin geladen");
    loop {
        match post_roh(
            &format!("{origin}/api/generate"),
            &json!({"model": modell, "keep_alive": 0}),
            Duration::from_secs(10),
        ) {
            Ok(_) => match ollama_geladen(origin, modell) {
                Ok(false) => return Ok(()),
                Ok(true) => "Modell weiterhin geladen".clone_into(&mut letzter),
                Err(f) => letzter = format!("Zustand unbekannt ({f})"),
            },
            Err(f) => letzter = f,
        }
        if Instant::now() >= ende {
            return Err(format!("Ollama-Modell {modell} nicht entladen: {letzter}"));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn median_zeile(laeufe: &[Messung], f: fn(&Messung) -> Option<f64>) -> Option<f64> {
    let warm: Vec<Option<f64>> = laeufe.iter().filter(|m| !m.kalt).map(f).collect();
    if warm.iter().any(Option::is_some) {
        median(&warm)
    } else {
        median(&laeufe.iter().map(f).collect::<Vec<_>>())
    }
}

fn messen_server(
    server: &Server,
    auftrag: &Auftrag,
    hw_gpu: u32,
    steuerung: &Steuerung,
) -> Ergebnis {
    let modell = modell_ohne_praefix(&auftrag.model, &server.name).to_owned();
    let mut ergebnis = Ergebnis {
        server: server.name.clone(),
        kind: server.kind.clone(),
        model: modell.clone(),
        settings: server.managed.as_ref().map_or(Value::Null, |m| {
            serde_json::to_value(m).unwrap_or(Value::Null)
        }),
        runs: Vec::new(),
        median_prompt_tps: None,
        median_gen_tps: None,
        ladezeit_ms: None,
        vram_vorher_mib: None,
        vram_nachher_mib: None,
        hinweis: None,
        bereinigung: None,
    };
    let origin = server.origin();
    let verwaltet = server.managed.is_some();
    let mut bereinigung: Vec<String> = Vec::new();
    let (selbst_gestartet, ollama_selbst_geladen, start_ms) = match server_vorbereiten(
        server,
        &origin,
        &modell,
        verwaltet,
        steuerung,
        &mut bereinigung,
    ) {
        Ok(s) => s,
        Err(hinweis) => {
            ergebnis.hinweis = Some(hinweis);
            return ergebnis;
        }
    };
    ergebnis.vram_vorher_mib = hardware::vram_belegung(hw_gpu).map(|v| v.0);
    let basis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for i in 0..auftrag.runs.max(1) {
        if let Some(grund) = steuerung.grund() {
            ergebnis.hinweis = Some(format!("Messung {grund}"));
            break;
        }
        let prompt = prompt_bauen(auftrag.prompt_tokens, &format!("{basis}-{i}"));
        match messlauf_ausfuehren(
            server,
            &origin,
            &modell,
            &prompt,
            auftrag.gen_tokens,
            steuerung,
        ) {
            Ok(mut m) => {
                if i == 0 && (selbst_gestartet || m.load_ms.is_some_and(|ms| ms > 1000.0)) {
                    m.kalt = true;
                }
                ergebnis.runs.push(m);
            }
            Err(f) => {
                ergebnis.hinweis = Some(format!("Anfrage fehlgeschlagen: {f}"));
                break;
            }
        }
    }
    ergebnis.vram_nachher_mib = hardware::vram_belegung(hw_gpu).map(|v| v.0);
    ergebnis.ladezeit_ms = start_ms.or_else(|| {
        ergebnis
            .runs
            .iter()
            .find(|m| m.kalt)
            .and_then(|m| m.load_ms)
    });
    ergebnis.median_prompt_tps = median_zeile(&ergebnis.runs, |m| m.prompt_tps);
    ergebnis.median_gen_tps = median_zeile(&ergebnis.runs, |m| m.gen_tps);
    // Zustand wie vorgefunden hinterlassen, damit der naechste Server das VRAM hat.
    if selbst_gestartet && let Err(f) = lauf::stop(&server.name) {
        bereinigung.push(format!("Server {} nicht angehalten: {f}", server.name));
    }
    if ollama_selbst_geladen && let Err(f) = ollama_entladen(&origin, &modell) {
        bereinigung.push(f);
    }
    if !bereinigung.is_empty() {
        let text = bereinigung.join("; ");
        ergebnis.hinweis = Some(match ergebnis.hinweis.take() {
            Some(h) => format!("{h}; Aufräumen: {text}"),
            None => format!("Aufräumen fehlgeschlagen: {text}"),
        });
        ergebnis.bereinigung = Some(text);
    }
    ergebnis
}

fn server_vorbereiten(
    server: &Server,
    origin: &str,
    modell: &str,
    verwaltet: bool,
    steuerung: &Steuerung,
    bereinigung: &mut Vec<String>,
) -> Result<(bool, bool, Option<f64>), String> {
    if verwaltet {
        if !verwaltet_passt(server, modell) {
            return Err(format!(
                "übersprungen: Server {} ist für {} konfiguriert, nicht für {modell}",
                server.name,
                server.managed.as_ref().map_or("", |m| m.model.as_str())
            ));
        }
        match lauf::status(server) {
            Ok(z) if z.state == Art::Bereit => Ok((false, false, None)),
            _ => {
                let t0 = Instant::now();
                lauf::start_mit(
                    server,
                    true,
                    lauf::START_FRIST.min(steuerung.rest()),
                    Some(&steuerung.abbruch),
                )
                .map_err(|f| format!("Start fehlgeschlagen: {f}"))?;
                Ok((true, false, Some(t0.elapsed().as_secs_f64() * 1000.0)))
            }
        }
    } else if server.kind == "ollama" {
        match ollama_geladen(origin, modell) {
            Ok(geladen) => Ok((false, !geladen, None)),
            Err(f) => {
                // Zustand unbekannt: nichts entladen, aber melden.
                bereinigung.push(format!(
                    "Ollama-Zustand unbekannt, Modell wird nicht automatisch entladen ({f})"
                ));
                Ok((false, false, None))
            }
        }
    } else {
        Ok((false, false, None))
    }
}

fn messlauf_ausfuehren(
    server: &Server,
    origin: &str,
    modell: &str,
    prompt: &str,
    gen_tokens: u32,
    steuerung: &Steuerung,
) -> Result<Messung, String> {
    let t0 = Instant::now();
    if server.kind == "ollama" {
        post_json(
            &format!("{origin}/api/generate"),
            &json!({"model": modell, "prompt": prompt, "stream": false, "think": false,
                    "options": {"num_predict": gen_tokens, "temperature": 0}}),
            steuerung,
        )
        .map(|w| messung_aus_ollama(&w, t0.elapsed()))
    } else {
        let name = server
            .managed
            .as_ref()
            .map_or(modell, |m| m.alias_oder(&server.name))
            .to_owned();
        post_json(
            &format!("{}/chat/completions", server.v1_url()),
            &json!({"model": name, "messages": [{"role": "user", "content": prompt}],
                    "max_tokens": gen_tokens, "temperature": 0,
                    "cache_prompt": false, "stream": false}),
            steuerung,
        )
        .map(|w| messung_aus_llama(&w, t0.elapsed()))
    }
}

/// Fuehrt die Messung aus und haengt die Ergebnisse an `local-bench.jsonl`.
///
/// # Errors
/// Gibt `Fehler::Llama` zurueck, wenn Modellname oder Zahlengrenzen ungueltig sind, die
/// Serverliste nicht ladbar ist oder kein passender Server gefunden wird.
pub fn messen(
    auftrag: &Auftrag,
    steuerung: &Steuerung,
) -> Result<(Hardware, Vec<Ergebnis>), Fehler> {
    if auftrag.model.is_empty() || auftrag.model.starts_with('-') {
        return Err(bedienung("local bench: --model ungültig"));
    }
    if !(1..=100_000).contains(&auftrag.prompt_tokens)
        || !(1..=8192).contains(&auftrag.gen_tokens)
        || !(1..=MAX_LAEUFE).contains(&auftrag.runs)
    {
        return Err(bedienung(
            "local bench: --prompt-tokens 1..100000, --gen-tokens 1..8192, --runs 1..5",
        ));
    }
    let alle = lokal::server_liste()?;
    let mut namen: Vec<&String> = Vec::new();
    for n in &auftrag.servers {
        if !namen.contains(&n) {
            namen.push(n);
        }
    }
    if namen.len() > MAX_SERVER {
        return Err(bedienung(format!(
            "local bench: höchstens {MAX_SERVER} Server je Messung"
        )));
    }
    let ausgewaehlt: Vec<Server> = if namen.is_empty() {
        let mut liste: Vec<Server> = alle
            .into_iter()
            .filter(|s| s.kind == "ollama" || s.managed.is_some())
            .collect();
        liste.truncate(MAX_SERVER);
        liste
    } else {
        let mut liste = Vec::new();
        for name in namen {
            let server = alle.iter().find(|s| &s.name == name).ok_or_else(|| {
                Fehler::Llama(
                    super::Kategorie::ServerUnbekannt,
                    format!("local bench: Server {name} unbekannt"),
                )
            })?;
            liste.push(server.clone());
        }
        liste
    };
    if ausgewaehlt.is_empty() {
        return Err(bedienung(
            "local bench: kein passender Server (Ollama oder verwaltet)",
        ));
    }
    let gpu = ausgewaehlt
        .iter()
        .find_map(|s| s.managed.as_ref().map(|m| m.gpu))
        .unwrap_or(0);
    let hw = hardware::erkennen(gpu);
    let mut ergebnisse = Vec::new();
    for server in &ausgewaehlt {
        if steuerung.grund().is_some() {
            break;
        }
        ergebnisse.push(messen_server(server, auftrag, gpu, steuerung));
    }
    if let Some(grund) = steuerung.grund() {
        let aufraeumen: Vec<&str> = ergebnisse
            .iter()
            .filter_map(|e| e.bereinigung.as_deref())
            .collect();
        let zusatz = if aufraeumen.is_empty() {
            String::new()
        } else {
            format!("; Aufräumen fehlgeschlagen: {}", aufraeumen.join("; "))
        };
        let kategorie = if grund == "abgebrochen" {
            super::Kategorie::Abgebrochen
        } else {
            super::Kategorie::Frist
        };
        return Err(Fehler::Llama(
            kategorie,
            format!("local bench: Messung {grund}; keine Ergebnisse gespeichert{zusatz}"),
        ));
    }
    let pfad = konfig::daten_verzeichnis()?.join(DATEI);
    std::fs::create_dir_all(pfad.parent().unwrap_or(std::path::Path::new(".")))?;
    let mut datei = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&pfad)?;
    let ts = konfig::jetzt_ts();
    for e in ergebnisse.iter().filter(|e| !e.runs.is_empty()) {
        let zeile = json!({
            "ts": ts, "hardware": hw.kennung(), "hardware_detail": hw,
            "server": e.server, "kind": e.kind, "model": e.model, "settings": e.settings,
            "prompt_tokens": auftrag.prompt_tokens, "gen_tokens": auftrag.gen_tokens,
            "runs": e.runs, "median_prompt_tps": e.median_prompt_tps,
            "median_gen_tps": e.median_gen_tps, "ladezeit_ms": e.ladezeit_ms,
            "vram_vorher_mib": e.vram_vorher_mib, "vram_nachher_mib": e.vram_nachher_mib,
        });
        writeln!(datei, "{zeile}")?;
    }
    Ok((hw, ergebnisse))
}

fn tps(w: Option<f64>) -> String {
    w.map_or_else(|| "-".to_owned(), |w| format!("{w:.1}"))
}

/// Tabelle fuer die Konsole.
#[must_use]
pub fn tabelle(hw: &Hardware, ergebnisse: &[Ergebnis]) -> String {
    use crate::terminal::terminal_sicher_zeile as sicher;
    let mut text = format!("Hardware: {}\n", sicher(&hw.kennung()));
    text.push_str("Server          Prompt t/s   Gen t/s  Lade s   VRAM vor/nach MiB  Läufe\n");
    for e in ergebnisse {
        if let Some(h) = &e.hinweis
            && e.runs.is_empty()
        {
            text.push_str(&format!("{:<15} {}\n", sicher(&e.server), sicher(h)));
            continue;
        }
        text.push_str(&format!(
            "{:<15} {:>10} {:>9} {:>7}   {:>8}/{:<8}  {}\n",
            sicher(&e.server),
            tps(e.median_prompt_tps),
            tps(e.median_gen_tps),
            e.ladezeit_ms
                .map_or("-".to_owned(), |ms| format!("{:.1}", ms / 1000.0)),
            e.vram_vorher_mib.map_or("-".to_owned(), |v| v.to_string()),
            e.vram_nachher_mib.map_or("-".to_owned(), |v| v.to_string()),
            e.runs.len()
        ));
        for (i, m) in e.runs.iter().enumerate() {
            text.push_str(&format!(
                "    Lauf {}{}: Prompt {} Tokens {} t/s, Generierung {} Tokens {} t/s ({})\n",
                i + 1,
                if m.kalt { " (Kaltstart)" } else { "" },
                m.prompt_n,
                tps(m.prompt_tps),
                m.gen_n,
                tps(m.gen_tps),
                sicher(&m.quelle)
            ));
        }
        if let Some(h) = &e.hinweis {
            text.push_str(&format!("    Hinweis: {}\n", sicher(h)));
        }
    }
    text
}

/// Modellliste von Ollama-Manifesten fuer Anzeige und Empfehlung.
#[must_use]
pub fn ollama_modelle() -> Vec<String> {
    let mut alle: Vec<String> = ollama::modelle_wurzeln()
        .iter()
        .flat_map(|w| ollama::installierte(w))
        .collect();
    alle.sort();
    alle.dedup();
    alle
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hinweise enthalten Serverantworten (`HTTP 500: <Text>`): keine Steuerzeichen, keine
    /// vorgetaeuschte Tabellenzeile in `local bench`.
    #[test]
    fn tabelle_filtert_servertext_und_gpu_name() {
        let boese = "HTTP 500: \x1b[2J\x1b]52;c;ZXZpbA==\x07\u{9b}31m\u{202e}\nfake  1.0  2.0  0.1  1/1  9\r";
        let hw = Hardware {
            gpu_name: Some(boese.to_owned()),
            vram_gesamt_mib: Some(1),
            vram_belegt_mib: Some(0),
            vram_frei_mib: Some(1),
            ram_gesamt_mib: 1,
            ram_verfuegbar_mib: 1,
            threads: 1,
        };
        let ergebnis = |runs: Vec<Messung>| Ergebnis {
            server: "s".to_owned(),
            kind: "openai".to_owned(),
            model: "m".to_owned(),
            settings: Value::Null,
            runs,
            median_prompt_tps: None,
            median_gen_tps: None,
            ladezeit_ms: None,
            vram_vorher_mib: None,
            vram_nachher_mib: None,
            hinweis: Some(boese.to_owned()),
            bereinigung: None,
        };
        let lauf = Messung {
            kalt: false,
            quelle: boese.to_owned(),
            ..messung_aus_llama(
                &json!({"timings": {"prompt_n": 1, "prompt_ms": 1.0, "predicted_n": 1, "predicted_ms": 1.0}}),
                Duration::from_secs(1),
            )
        };
        let text = tabelle(&hw, &[ergebnis(Vec::new()), ergebnis(vec![lauf])]);
        assert!(
            !text
                .chars()
                .any(|c| c != '\n' && (c.is_control() || c == '\u{202e}')),
            "{text:?}"
        );
        // Keine vorgetaeuschte Zeile: erlaubt sind nur die eigenen Zeilenanfaenge.
        for zeile in text.lines() {
            assert!(
                ["Hardware: ", "Server ", "s  ", "    "]
                    .iter()
                    .any(|k| zeile.starts_with(k)),
                "{zeile:?}"
            );
        }
    }

    #[test]
    fn werte_aus_servern() {
        let llama = json!({"timings": {"prompt_n": 100, "prompt_ms": 50.0, "prompt_per_second": 2000.0,
            "predicted_n": 64, "predicted_ms": 1000.0, "predicted_per_second": 64.0}});
        let m = messung_aus_llama(&llama, Duration::from_secs(2));
        assert_eq!((m.prompt_n, m.gen_n), (100, 64));
        assert_eq!(m.gen_tps, Some(64.0));
        assert_eq!(m.quelle, "server");
        // Ohne fertige Rate wird aus n und ms gerechnet.
        let ohne = json!({"timings": {"prompt_n": 10, "prompt_ms": 100.0, "predicted_n": 20, "predicted_ms": 500.0}});
        assert_eq!(messung_aus_llama(&ohne, Duration::ZERO).gen_tps, Some(40.0));
        // Ohne timings: Wanduhr aus usage.
        let usage = json!({"usage": {"prompt_tokens": 5, "completion_tokens": 30}});
        let w = messung_aus_llama(&usage, Duration::from_secs(3));
        assert_eq!((w.quelle.as_str(), w.gen_tps), ("wanduhr", Some(10.0)));
        let ollama = json!({"prompt_eval_count": 200, "prompt_eval_duration": 100_000_000u64,
            "eval_count": 50, "eval_duration": 1_000_000_000u64, "load_duration": 2_500_000_000u64});
        let o = messung_aus_ollama(&ollama, Duration::ZERO);
        assert_eq!(o.prompt_tps, Some(2000.0));
        assert_eq!(o.gen_tps, Some(50.0));
        assert_eq!(o.load_ms, Some(2500.0));
    }

    #[test]
    fn chunked_koerper_wird_dekodiert() {
        assert_eq!(
            chunked_dekodieren(b"5\r\nhallo\r\n6\r\n welt!\r\n0\r\n\r\n").unwrap(),
            b"hallo welt!"
        );
        for kaputt in [&b"zz\r\nx"[..], b"5\r\nab", b"", b"5"] {
            assert!(chunked_dekodieren(kaputt).is_err());
        }
    }

    /// Einmaliger Loopback-Server; `antwort` bekommt die Verbindung.
    fn server(antwort: impl Fn(std::net::TcpStream) + Send + 'static) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                antwort(s);
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    fn mit_antwort(s: &mut std::net::TcpStream, status: &str, body: &str) {
        let mut puffer = [0u8; 4096];
        let _ = s.read(&mut puffer);
        let _ = write!(
            s,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }

    #[test]
    fn chunked_ueberlauf_ist_ein_fehler_kein_panic() {
        assert!(chunked_dekodieren(b"1\r\nx\r\nffffffffffffffff\r\nz").is_err());
        assert!(chunked_dekodieren(b"ffffffffffffffff\r\n").is_err());
        assert!(chunked_dekodieren(b"fffffffffffffffe\r\nx").is_err());
        assert!(chunked_dekodieren(b"10000000000000000\r\n").is_err());
    }

    #[test]
    fn ps_fehler_sind_zustand_unbekannt() {
        let gut = server(|mut s| mit_antwort(&mut s, "200 OK", r#"{"models":[{"name":"a:1"}]}"#));
        assert_eq!(ollama_geladen(&gut, "a:1"), Ok(true));
        assert_eq!(ollama_geladen(&gut, "b:1"), Ok(false));
        for (status, body) in [
            ("500 Internal Server Error", "{}"),
            ("200 OK", "kaputt"),
            ("200 OK", r#"{"andere":1}"#),
        ] {
            let url = server(move |mut s| mit_antwort(&mut s, status, body));
            assert!(ollama_geladen(&url, "a:1").is_err(), "{status} {body}");
        }
        // Nicht erreichbar: ebenfalls unbekannt, nicht "entladen".
        assert!(ollama_geladen("http://127.0.0.1:1", "a:1").is_err());
    }

    #[test]
    fn gesamtfrist_gilt_auch_bei_tropfender_antwort() {
        // Der Server schickt langsam einzelne Bytes: eine Frist je read griffe nie.
        let url = server(|mut s| {
            let mut puffer = [0u8; 4096];
            let _ = s.read(&mut puffer);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n");
            for _ in 0..50 {
                std::thread::sleep(Duration::from_millis(200));
                if s.write_all(b"x").is_err() {
                    return;
                }
            }
        });
        let start = Instant::now();
        let r = post_roh(&format!("{url}/x"), &json!({}), Duration::from_secs(1));
        assert!(r.is_err());
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn abbruch_schliesst_die_verbindung() {
        let (sender, empfaenger) = std::sync::mpsc::channel();
        let url = server(move |mut s| {
            let mut puffer = [0u8; 4096];
            let _ = s.read(&mut puffer);
            // Liest, bis der Client schliesst (Kopf und Koerper kommen getrennt an).
            let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
            let geschlossen = loop {
                match s.read(&mut puffer) {
                    Ok(0) | Err(_) => break true,
                    Ok(_) => {}
                }
            };
            let _ = sender.send(geschlossen);
        });
        let abbruch = Arc::new(AtomicBool::new(false));
        let steuerung = Steuerung::neu(Arc::clone(&abbruch), Duration::from_secs(60));
        let a2 = Arc::clone(&abbruch);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            a2.store(true, Ordering::Relaxed);
        });
        let start = Instant::now();
        let r = post_json(&format!("{url}/x"), &json!({"a": 1}), &steuerung);
        assert_eq!(r, Err("abgebrochen".to_owned()));
        assert!(start.elapsed() < Duration::from_secs(4));
        assert_eq!(
            empfaenger.recv_timeout(Duration::from_secs(5)),
            Ok(true),
            "Server sieht Schliessen"
        );
        // Schon abgebrochen: gar nicht erst verbinden.
        let r = http_post(
            &format!("{url}/x"),
            &json!({}),
            Duration::from_secs(5),
            &Mutex::new(None),
            Some(&steuerung),
        );
        assert_eq!(r, Err("abgebrochen".to_owned()));
    }

    #[test]
    fn median_und_prompt() {
        assert_eq!(median(&[Some(3.0), None, Some(1.0), Some(2.0)]), Some(2.0));
        assert_eq!(median(&[Some(1.0), Some(3.0)]), Some(2.0));
        assert_eq!(median(&[None]), None);
        let a = prompt_bauen(900, "a");
        let b = prompt_bauen(900, "b");
        assert_ne!(a, b);
        assert!(a.len() > 900);
    }

    #[test]
    fn kalte_laeufe_zaehlen_nicht_in_den_median() {
        let m = |tps, kalt| Messung {
            prompt_n: 1,
            prompt_tps: Some(tps),
            gen_n: 1,
            gen_tps: Some(tps),
            load_ms: None,
            wall_ms: 1.0,
            quelle: "server".to_owned(),
            kalt,
        };
        let l = [m(1.0, true), m(10.0, false), m(20.0, false)];
        assert_eq!(median_zeile(&l, |m| m.gen_tps), Some(15.0));
        assert_eq!(median_zeile(&l[..1], |m| m.gen_tps), Some(1.0));
    }
}
