//! Synchroner, begrenzter MCP-Client fuer explizit freigegebene Server.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

/// Grenzen der Werkzeug-Entdeckung (`tools/list`).
pub const ENTDECKUNG_SEITEN_MAX: usize = 50;
/// Maximale Gesamtanzahl entdeckter Werkzeuge je Server.
pub const ENTDECKUNG_WERKZEUGE_MAX: usize = 1000;
/// Maximale serialisierte Gesamtgroesse aller `tools/list`-Antworten in Bytes.
pub const ENTDECKUNG_BYTES_MAX: usize = 4 * 1024 * 1024;
pub use kalnor_security::{SCHWAERZEN_MIN, schwaerzen, schwaerzen_wert};
/// Hoechstgroesse einer Anfrage an einen Server.
pub const NACHRICHT_MAX: usize = 1024 * 1024;
/// Hoechstgroesse einer Antwort eines Servers: gross genug fuer ein Bild je Ergebnis
/// (5 MiB roh, base64 rund 6,7 MiB; das Gateway lehnt groessere Bilder ab).
pub const ANTWORT_MAX: usize = 8 * 1024 * 1024;
/// Bevorzugte MCP-Protokollversion.
pub const PROTOKOLL: &str = "2026-07-28";
/// Aelteste unterstuetzte Rueckfall-Protokollversion.
pub const RUECKFALL: &str = "2025-06-18";
/// Antwortet ein Server mit dieser Version (Playwright-MCP, Stand 2026-11), arbeitet der Client mit ihr:
/// `tools/list` und `tools/call` sind gegenueber `RUECKFALL` unveraendert.
pub const ZWISCHENVERSION: &str = "2025-11-25";
/// Fehler des synchronen MCP-Clients.
#[derive(Debug)]
pub enum Fehler {
    /// Ein-/Ausgabefehler beim Transport.
    Io(std::io::Error),
    /// Fehler beim Parsen oder Serialisieren von JSON.
    Json(serde_json::Error),
    /// Verletzung des MCP-/JSON-RPC-Protokolls oder Server-Fehlerantwort.
    Protokoll(String),
    /// Fehler beim HTTP-/SSE-Transport.
    Http(String),
    /// Die gesetzte Frist wurde ueberschritten.
    Frist,
    /// Der Aufruf wurde ueber [`AbbruchHandle`] abgebrochen.
    Abgebrochen,
    /// Anfrage oder Antwort ueberschreitet die Groessengrenzen.
    ZuGross,
    /// Der Serverprozess oder die Verbindung wurde beendet.
    Beendet,
}
impl fmt::Display for Fehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "MCP-E/A: {e}"),
            Self::Json(e) => write!(f, "MCP-JSON: {e}"),
            Self::Protokoll(e) => write!(f, "MCP-Protokoll: {e}"),
            Self::Http(e) => write!(f, "MCP-HTTP: {e}"),
            Self::Frist => f.write_str("MCP request timed out"),
            Self::Abgebrochen => f.write_str("MCP request canceled"),
            Self::ZuGross => {
                f.write_str("MCP message too large (request > 1 MiB, response > 8 MiB)")
            }
            Self::Beendet => f.write_str("MCP connection closed"),
        }
    }
}
impl std::error::Error for Fehler {}
impl From<std::io::Error> for Fehler {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<serde_json::Error> for Fehler {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}
/// Gemeinsam nutzbares Abbruchsignal fuer laufende MCP-Anfragen.
#[derive(Clone, Default)]
pub struct AbbruchHandle(Arc<AtomicBool>);
impl AbbruchHandle {
    /// Erzeugt ein neues, nicht abgebrochenes Handle.
    pub fn neu() -> Self {
        Self::default()
    }
    /// Signalisiert einen Abbruch fuer alle beobachtenden Aufrufe.
    pub fn abbrechen(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    /// Prueft, ob bereits abgebrochen wurde.
    pub fn abgebrochen(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}
/// Structured user-input request sent by an MCP server via `elicitation/create`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ElicitationRequest {
    /// Human-readable prompt explaining what input is requested.
    pub message: String,
    /// JSON Schema (`type: "object"`) describing the requested fields.
    #[serde(rename = "requestedSchema", default)]
    pub requested_schema: Value,
}

/// User response to an MCP `elicitation/create` request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ElicitationResponse {
    /// One of `"accept"`, `"decline"`, or `"cancel"`.
    pub action: String,
    /// Structured response fields when `action == "accept"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
}

impl ElicitationResponse {
    /// Declines an elicitation request without supplying data.
    #[must_use]
    pub fn decline() -> Self {
        Self {
            action: "decline".to_owned(),
            content: None,
        }
    }

    /// Cancels an elicitation request.
    #[must_use]
    pub fn cancel() -> Self {
        Self {
            action: "cancel".to_owned(),
            content: None,
        }
    }

    /// Accepts an elicitation request with validated structured content.
    #[must_use]
    pub fn accept(content: Value) -> Self {
        Self {
            action: "accept".to_owned(),
            content: Some(content),
        }
    }
}

/// Callback invoked synchronously when an MCP server sends `elicitation/create`.
pub type ElicitationHandler = Arc<dyn Fn(&ElicitationRequest) -> ElicitationResponse + Send + Sync>;

/// Zeitgrenzen und optionaler Trampolin-Handschlag fuer den MCP-Client.
#[derive(Clone)]
pub struct Optionen {
    /// Frist je Anfrage oder gemeinsamem Ablauf.
    pub frist: Duration,
    /// Wartezeit beim geordneten Beenden eines stdio-Servers.
    pub beenden_frist: Duration,
    /// Zeile, die ein vorgeschaltetes Trampolin vor dem Start des Servers auf
    /// stdout schreibt; sie wird gelesen, geprueft und verworfen.
    pub handschlag: Option<String>,
    /// Optionaler Handler fuer MCP-Elicitation (`elicitation/create`).
    pub elicitation: Option<ElicitationHandler>,
}
impl Default for Optionen {
    fn default() -> Self {
        Self {
            frist: Duration::from_secs(60),
            beenden_frist: Duration::from_millis(500),
            handschlag: None,
            elicitation: None,
        }
    }
}
/// Beschreibung eines vom MCP-Server angebotenen Werkzeugs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Werkzeug {
    /// Eindeutiger Werkzeugname.
    pub name: String,
    /// Optionale Beschreibung des Werkzeugs.
    #[serde(rename = "description", default)]
    pub beschreibung: Option<String>,
    /// JSON-Schema der erwarteten Eingabeparameter.
    #[serde(rename = "inputSchema")]
    pub eingabe_schema: Value,
    /// Optionale MCP-Annotationen (z. B. `readOnlyHint`).
    #[serde(default)]
    pub annotations: Value,
}
impl Werkzeug {
    /// True, wenn der Server `annotations.readOnlyHint == true` meldet.
    pub fn nur_lesen(&self) -> bool {
        self.annotations
            .get("readOnlyHint")
            .and_then(Value::as_bool)
            == Some(true)
    }
}
struct Auftrag {
    text: String,
    antwort: bool,
    kanal: mpsc::SyncSender<Result<Option<Value>, Fehler>>,
}
enum Transport {
    Stdio {
        kanal: Option<mpsc::SyncSender<Auftrag>>,
        kind: Child,
        stdin: Arc<Mutex<Option<std::process::ChildStdin>>>,
        diagnose: Arc<Mutex<Vec<u8>>>,
        in_elicitation: Arc<AtomicBool>,
    },
    Http {
        url: String,
        headers: Vec<(String, String)>,
        session: Option<String>,
    },
}
/// Synchroner MCP-Client fuer stdio- und HTTP-/SSE-Server.
pub struct Client {
    transport: Transport,
    optionen: Optionen,
    abbruch: AbbruchHandle,
    nummer: u64,
    version: String,
    bereit: bool,
    beendet: bool,
    geheim: Vec<(String, String)>,
}
impl Client {
    /// Der Aufrufer setzt bereinigte Umgebung, Argumente und gegebenenfalls das cgroup-Trampolin.
    /// Der Client beendet sein direktes Kind. Isolation und Aufraeumen des
    /// gesamten Prozessbaums liegen beim Aufrufer.
    ///
    /// # Errors
    ///
    /// Liefert [`Fehler::Io`], wenn der Kindprozess nicht gestartet werden
    /// kann, oder [`Fehler::Beendet`], wenn stdin/stdout/stderr fehlen.
    pub fn stdio(
        command: &mut Command,
        optionen: Optionen,
        abbruch: AbbruchHandle,
    ) -> Result<Self, Fehler> {
        let mut kind = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = kind.stdin.take().ok_or(Fehler::Beendet)?;
        let stdout = kind.stdout.take().ok_or(Fehler::Beendet)?;
        let stderr = kind.stderr.take().ok_or(Fehler::Beendet)?;
        let diagnose = Arc::new(Mutex::new(Vec::new()));
        let d = diagnose.clone();
        thread::spawn(move || {
            let mut r = stderr;
            let mut b = [0; 1024];
            while let Ok(n) = r.read(&mut b) {
                if n == 0 {
                    break;
                }
                if let Ok(mut v) = d.lock() {
                    let frei = 4096_usize.saturating_sub(v.len());
                    v.extend_from_slice(&b[..n.min(frei)]);
                }
            }
        });
        let stdin = Arc::new(Mutex::new(Some(stdin)));
        let writer_stdin = stdin.clone();
        let (tx, rx) = mpsc::sync_channel::<Auftrag>(1);
        let handschlag = optionen.handschlag.clone();
        let elicitation = optionen.elicitation.clone();
        let in_elicitation = Arc::new(AtomicBool::new(false));
        let in_elc_reader = in_elicitation.clone();
        thread::spawn(move || {
            struct ElicitationGuard(Arc<AtomicBool>);
            impl Drop for ElicitationGuard {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::SeqCst);
                }
            }
            let mut reader = BufReader::new(stdout);
            if let Some(erwartet) = handschlag {
                match lese_zeile(&mut reader) {
                    Ok(zeile) if zeile == erwartet.as_bytes() => {}
                    _ => return,
                }
            }
            while let Ok(a) = rx.recv() {
                let result = (|| {
                    {
                        let mut guard = writer_stdin.lock().map_err(|_| Fehler::Beendet)?;
                        let writer = guard.as_mut().ok_or(Fehler::Beendet)?;
                        writer.write_all(a.text.as_bytes())?;
                        writer.write_all(b"\n")?;
                        writer.flush()?;
                    }
                    if !a.antwort {
                        return Ok(None);
                    }
                    loop {
                        let line = lese_zeile(&mut reader)?;
                        let v: Value = serde_json::from_slice(&line)?;
                        if let (Some(req_id), Some(method)) =
                            (v.get("id"), v.get("method").and_then(Value::as_str))
                        {
                            let reply = if method == "elicitation/create" {
                                match (&elicitation, v.get("params")) {
                                    (Some(handler), Some(params)) => {
                                        match serde_json::from_value::<ElicitationRequest>(
                                            params.clone(),
                                        ) {
                                            Ok(req) => {
                                                in_elc_reader.store(true, Ordering::SeqCst);
                                                let _guard =
                                                    ElicitationGuard(in_elc_reader.clone());
                                                let resp = handler(&req);
                                                drop(_guard);
                                                json!({
                                                    "jsonrpc": "2.0",
                                                    "id": req_id,
                                                    "result": resp,
                                                })
                                            }
                                            Err(_) => json!({
                                                "jsonrpc": "2.0",
                                                "id": req_id,
                                                "error": {
                                                    "code": -32602,
                                                    "message": "Invalid elicitation params",
                                                },
                                            }),
                                        }
                                    }
                                    (None, _) => json!({
                                        "jsonrpc": "2.0",
                                        "id": req_id,
                                        "result": ElicitationResponse::decline(),
                                    }),
                                    (_, None) => json!({
                                        "jsonrpc": "2.0",
                                        "id": req_id,
                                        "error": {
                                            "code": -32602,
                                            "message": "Missing elicitation params",
                                        },
                                    }),
                                }
                            } else {
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "error": {
                                        "code": -32601,
                                        "message": "Method not found",
                                    },
                                })
                            };
                            let text = serde_json::to_string(&reply)?;
                            if text.len() > NACHRICHT_MAX {
                                return Err(Fehler::ZuGross);
                            }
                            let mut guard = writer_stdin.lock().map_err(|_| Fehler::Beendet)?;
                            let writer = guard.as_mut().ok_or(Fehler::Beendet)?;
                            writer.write_all(text.as_bytes())?;
                            writer.write_all(b"\n")?;
                            writer.flush()?;
                            continue;
                        }
                        if v.get("id").is_some() {
                            return Ok(Some(v));
                        }
                        if v.get("method").is_none() {
                            return Err(Fehler::Protokoll("message missing id or method".into()));
                        }
                    }
                })();
                let fehler = result.is_err();
                let _ = a.kanal.send(result);
                if fehler {
                    break;
                }
            }
        });
        Ok(Self {
            transport: Transport::Stdio {
                kanal: Some(tx),
                kind,
                stdin,
                diagnose,
                in_elicitation,
            },
            optionen,
            abbruch,
            nummer: 0,
            version: PROTOKOLL.into(),
            bereit: false,
            beendet: false,
            geheim: Vec::new(),
        })
    }
    /// Erzeugt einen HTTP-/SSE-MCP-Client ohne zusaetzliche Header.
    pub fn http(url: impl Into<String>, optionen: Optionen, abbruch: AbbruchHandle) -> Self {
        Self::http_mit_headern(url, Vec::new(), optionen, abbruch)
    }

    /// HTTP-/SSE-MCP-Client mit zusaetzlichen HTTP-Headern (z. B. `Authorization`).
    pub fn http_mit_headern(
        url: impl Into<String>,
        headers: Vec<(String, String)>,
        optionen: Optionen,
        abbruch: AbbruchHandle,
    ) -> Self {
        Self {
            transport: Transport::Http {
                url: url.into(),
                headers,
                session: None,
            },
            optionen,
            abbruch,
            nummer: 0,
            version: PROTOKOLL.into(),
            bereit: false,
            beendet: false,
            geheim: Vec::new(),
        }
    }
    /// Liefert den bisher gesammelten stderr-Diagnosetext (nur bei stdio).
    pub fn diagnose(&self) -> String {
        match &self.transport {
            Transport::Stdio { diagnose, .. } => diagnose
                .lock()
                .map(|v| String::from_utf8_lossy(&v).into_owned())
                .unwrap_or_default(),
            _ => String::new(),
        }
    }
    /// Fuehrt den MCP-Handschlag (`initialize` und `notifications/initialized`) aus.
    ///
    /// # Errors
    ///
    /// Liefert alle Fehler von [`Client::initialisieren_bis`].
    pub fn initialisieren(&mut self) -> Result<(), Fehler> {
        self.initialisieren_bis(None)
    }
    /// Wie `initialisieren`, mit gemeinsamer Frist (`ende`) fuer `initialize` und
    /// `notifications/initialized`; jede Nachricht bekommt nur die Restzeit.
    ///
    /// # Errors
    ///
    /// Liefert [`Fehler::Frist`], [`Fehler::Abgebrochen`],
    /// [`Fehler::Protokoll`], [`Fehler::Http`], [`Fehler::Io`],
    /// [`Fehler::Json`], [`Fehler::ZuGross`] oder [`Fehler::Beendet`].
    pub fn initialisieren_bis(&mut self, ende: Option<Instant>) -> Result<(), Fehler> {
        let normal = self.optionen.frist;
        let r = self.initialisieren_schritte(ende);
        self.optionen.frist = normal;
        r
    }
    fn restzeit(&mut self, ende: Option<Instant>) -> Result<(), Fehler> {
        if let Some(ende) = ende {
            let rest = ende.saturating_duration_since(Instant::now());
            if rest.is_zero() {
                self.beenden();
                return Err(Fehler::Frist);
            }
            self.optionen.frist = rest;
        }
        Ok(())
    }
    fn initialisieren_schritte(&mut self, ende: Option<Instant>) -> Result<(), Fehler> {
        self.restzeit(ende)?;
        let capabilities = if self.optionen.elicitation.is_some() {
            json!({"elicitation": {}})
        } else {
            json!({})
        };
        let result = self.anfrage(
            "initialize",
            json!({
                "protocolVersion": PROTOKOLL,
                "capabilities": capabilities,
                "clientInfo": {"name": "kalnor", "version": env!("CARGO_PKG_VERSION")}
            }),
        );
        let result = result?;
        let version = result
            .get("protocolVersion")
            .and_then(Value::as_str)
            .ok_or_else(|| Fehler::Protokoll("protocolVersion is missing".into()))?;
        if version != PROTOKOLL && version != ZWISCHENVERSION && version != RUECKFALL {
            return Err(Fehler::Protokoll("protocol version not supported".into()));
        }
        self.version = version.into();
        self.restzeit(ende)?;
        self.senden(
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            false,
        )?;
        self.bereit = true;
        Ok(())
    }
    /// Werte, die in Fehlermeldungen des Servers geschwaerzt werden.
    pub fn geheim_setzen(&mut self, geheim: Vec<(String, String)>) {
        self.geheim = geheim;
    }
    /// Setzt die Frist fuer die folgenden Anfragen (z. B. nach `initialize`).
    pub fn frist_setzen(&mut self, frist: Duration) {
        self.optionen.frist = frist;
    }
    /// Liefert die ausgehandelte MCP-Protokollversion.
    pub fn protokollversion(&self) -> &str {
        &self.version
    }
    /// Ruft alle Werkzeuge ueber `tools/list` ab.
    ///
    /// # Errors
    ///
    /// Liefert alle Fehler von [`Client::werkzeuge_bis`].
    pub fn werkzeuge(&mut self) -> Result<Vec<Werkzeug>, Fehler> {
        self.werkzeuge_bis(None)
    }
    /// Wie `werkzeuge`, mit gemeinsamer Frist (`ende`) fuer alle Seiten und den
    /// Grenzen `ENTDECKUNG_SEITEN_MAX`, `ENTDECKUNG_WERKZEUGE_MAX` und
    /// `ENTDECKUNG_BYTES_MAX`.
    ///
    /// # Errors
    ///
    /// Liefert [`Fehler::Protokoll`] bei fehlendem `initialize`,
    /// ueberschrittenen Grenzen oder ungueltigem Cursor sowie
    /// [`Fehler::Frist`], [`Fehler::Abgebrochen`], [`Fehler::Http`],
    /// [`Fehler::Io`], [`Fehler::Json`], [`Fehler::ZuGross`] oder
    /// [`Fehler::Beendet`].
    pub fn werkzeuge_bis(&mut self, ende: Option<Instant>) -> Result<Vec<Werkzeug>, Fehler> {
        self.pruefe_bereit()?;
        let normal = self.optionen.frist;
        let ergebnis = self.werkzeuge_seiten(ende);
        self.optionen.frist = normal;
        ergebnis
    }
    fn werkzeuge_seiten(&mut self, ende: Option<Instant>) -> Result<Vec<Werkzeug>, Fehler> {
        let mut alle = Vec::new();
        let mut cursor = None;
        let mut gesehen = std::collections::HashSet::new();
        let mut seiten = 0_usize;
        let mut bytes = 0_usize;
        loop {
            self.restzeit(ende)?;
            seiten += 1;
            if seiten > ENTDECKUNG_SEITEN_MAX {
                return Err(Fehler::Protokoll("too many pages in tools/list".into()));
            }
            let params = cursor
                .as_ref()
                .map(|c| json!({"cursor":c}))
                .unwrap_or_else(|| json!({}));
            let result = self.anfrage("tools/list", params)?;
            let tools = result
                .get("tools")
                .ok_or_else(|| Fehler::Protokoll("tools field is missing".into()))?;
            bytes += tools.to_string().len();
            if bytes > ENTDECKUNG_BYTES_MAX {
                return Err(Fehler::Protokoll("tools/list response too large".into()));
            }
            alle.extend(serde_json::from_value::<Vec<Werkzeug>>(tools.clone())?);
            if alle.len() > ENTDECKUNG_WERKZEUGE_MAX {
                return Err(Fehler::Protokoll("too many tools".into()));
            }
            match result.get("nextCursor") {
                None | Some(Value::Null) => return Ok(alle),
                Some(Value::String(c)) if !c.is_empty() && gesehen.insert(c.clone()) => {
                    cursor = Some(c.clone())
                }
                _ => {
                    return Err(Fehler::Protokoll("invalid or repeated cursor".into()));
                }
            }
        }
    }
    /// Ruft ein Werkzeug ueber `tools/call` auf.
    ///
    /// # Errors
    ///
    /// Liefert [`Fehler::Protokoll`] bei fehlendem `initialize` oder
    /// JSON-RPC-Fehler sowie [`Fehler::Frist`], [`Fehler::Abgebrochen`],
    /// [`Fehler::Http`], [`Fehler::Io`], [`Fehler::Json`],
    /// [`Fehler::ZuGross`] oder [`Fehler::Beendet`].
    pub fn aufrufen(&mut self, name: &str, argumente: &Value) -> Result<Value, Fehler> {
        self.pruefe_bereit()?;
        self.anfrage("tools/call", json!({"name":name,"arguments":argumente}))
    }
    fn pruefe_bereit(&self) -> Result<(), Fehler> {
        if self.bereit {
            Ok(())
        } else {
            Err(Fehler::Protokoll("initialize response is missing".into()))
        }
    }
    fn anfrage(&mut self, methode: &str, params: Value) -> Result<Value, Fehler> {
        self.nummer = self
            .nummer
            .checked_add(1)
            .ok_or_else(|| Fehler::Protokoll("ID-Ueberlauf".into()))?;
        let id = self.nummer;
        let v = self
            .senden(
                json!({"jsonrpc":"2.0","id":id,"method":methode,"params":params}),
                true,
            )?
            .ok_or(Fehler::Beendet)?;
        if v.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || v.get("id").and_then(Value::as_u64) != Some(id)
        {
            return Err(Fehler::Protokoll("invalid JSON-RPC id or version".into()));
        }
        if let Some(fehler) = v.get("error") {
            let text = fehler
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let text = schwaerzen(text, &self.geheim);
            let text: String = text.chars().take(300).collect();
            return Err(Fehler::Protokoll(format!(
                "server returned JSON-RPC error: {text}"
            )));
        }
        v.get("result")
            .cloned()
            .ok_or_else(|| Fehler::Protokoll("result field is missing".into()))
    }
    fn senden(&mut self, wert: Value, antwort: bool) -> Result<Option<Value>, Fehler> {
        if self.abbruch.abgebrochen() {
            return Err(Fehler::Abgebrochen);
        }
        if self.beendet {
            return Err(Fehler::Beendet);
        }
        let text = serde_json::to_string(&wert)?;
        if text.len() > NACHRICHT_MAX {
            return Err(Fehler::ZuGross);
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let (http, in_elicitation) = match &mut self.transport {
            Transport::Stdio {
                kanal,
                in_elicitation,
                ..
            } => {
                kanal
                    .as_ref()
                    .ok_or(Fehler::Beendet)?
                    .send(Auftrag {
                        text,
                        antwort,
                        kanal: tx,
                    })
                    .map_err(|_| Fehler::Beendet)?;
                (false, Some(in_elicitation.clone()))
            }
            Transport::Http {
                url,
                headers,
                session,
            } => {
                let url = url.clone();
                let headers = headers.clone();
                let session = session.clone();
                let version = self.version.clone();
                let frist = self.optionen.frist;
                thread::spawn(move || {
                    let _ = tx.send(
                        http_post_mit_headern(
                            &url,
                            &headers,
                            session.as_deref(),
                            &version,
                            &text,
                            antwort,
                            frist,
                        )
                        .map(|(v, s)| Some(json!({"wert":v,"session":s}))),
                    );
                });
                (true, None)
            }
        };
        let mut verstrichen = Duration::ZERO;
        let mut letzter_tick = Instant::now();
        loop {
            if self.abbruch.abgebrochen() {
                self.beenden();
                return Err(Fehler::Abgebrochen);
            }
            let jetzt = Instant::now();
            let pausiert = in_elicitation
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst));
            if !pausiert {
                verstrichen =
                    verstrichen.saturating_add(jetzt.saturating_duration_since(letzter_tick));
            }
            letzter_tick = jetzt;
            if verstrichen >= self.optionen.frist {
                self.beenden();
                return Err(Fehler::Frist);
            }
            match rx.recv_timeout(Duration::from_millis(10)) {
                Ok(result) => {
                    let value = result?;
                    if http {
                        let pack = value.ok_or(Fehler::Beendet)?;
                        if let Transport::Http { session, .. } = &mut self.transport
                            && let Some(s) = pack["session"].as_str()
                        {
                            *session = Some(s.into())
                        }
                        return Ok(if pack["wert"].is_null() {
                            None
                        } else {
                            Some(pack["wert"].clone())
                        });
                    }
                    return Ok(value);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return Err(Fehler::Beendet),
            }
        }
    }
    /// Beendet den Client und (bei stdio) den gestarteten Kindprozess geordnet.
    pub fn beenden(&mut self) {
        self.beendet = true;
        self.bereit = false;
        if let Transport::Stdio {
            kanal, kind, stdin, ..
        } = &mut self.transport
        {
            kanal.take();
            if let Ok(mut guard) = stdin.try_lock() {
                guard.take();
            }
            let start = Instant::now();
            loop {
                match kind.try_wait() {
                    Ok(Some(_)) => return,
                    Err(_) => break,
                    _ => {}
                }
                if start.elapsed() >= self.optionen.beenden_frist {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            let _ = kind.kill();
            let _ = kind.wait();
        }
        self.bereit = false;
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.beenden()
    }
}
fn lese_zeile(reader: &mut impl BufRead) -> Result<Vec<u8>, Fehler> {
    let mut b = Vec::new();
    loop {
        let part = reader.fill_buf()?;
        if part.is_empty() {
            return Err(Fehler::Beendet);
        }
        let n = part
            .iter()
            .position(|b| *b == b'\n')
            .map(|p| p + 1)
            .unwrap_or(part.len());
        if b.len() + n > ANTWORT_MAX + 1 {
            return Err(Fehler::ZuGross);
        }
        let ende = part[n - 1] == b'\n';
        b.extend_from_slice(&part[..n]);
        reader.consume(n);
        if ende {
            b.pop();
            if b.len() > ANTWORT_MAX {
                return Err(Fehler::ZuGross);
            }
            if b.last() == Some(&b'\r') {
                b.pop();
            }
            return Ok(b);
        }
    }
}

/// Sendet eine MCP-Nachricht per Streamable HTTP ohne Weiterleitungen.
/// Der Aufrufer liefert eine freigegebene URL und begrenztes JSON. Er verwaltet
/// die vom Server ausgegebene Sitzungskennung zwischen den Aufrufen.
///
/// # Errors
/// Transportfehler, ungueltige Antworten und ueberschrittene Groessenlimits
/// brechen ab. An einer externen Grenze sind die Fehler zu redigieren.
pub fn http_post(
    url: &str,
    session: Option<&str>,
    version: &str,
    text: &str,
    antwort: bool,
    frist: Duration,
) -> Result<(Option<Value>, Option<String>), Fehler> {
    http_post_mit_headern(url, &[], session, version, text, antwort, frist)
}

/// Sendet eine MCP-Nachricht per Streamable HTTP/SSE mit zusaetzlichen Headern.
///
/// # Errors
/// Transportfehler, ungueltige Header/Antworten und ueberschrittene Groessenlimits
/// brechen ab.
pub fn http_post_mit_headern(
    url: &str,
    headers: &[(String, String)],
    session: Option<&str>,
    version: &str,
    text: &str,
    antwort: bool,
    frist: Duration,
) -> Result<(Option<Value>, Option<String>), Fehler> {
    if text.len() > NACHRICHT_MAX {
        return Err(Fehler::ZuGross);
    }
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(frist))
        .max_redirects(0)
        .build();
    let agent: ureq::Agent = config.into();
    let mut req = agent
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", version);
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host" | "content-length" | "transfer-encoding" | "content-type"
        ) || name.is_empty()
            || name.contains(['\r', '\n', '\0'])
            || value.contains(['\r', '\n', '\0'])
        {
            return Err(Fehler::Http("invalid HTTP header".into()));
        }
        req = req.header(name.as_str(), value.as_str());
    }
    if let Some(s) = session {
        req = req.header("Mcp-Session-Id", s)
    }
    let mut response = req
        .send(text)
        .map_err(|_| Fehler::Http("Transportfehler".into()))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(Fehler::Http(format!("Status {status}")));
    }
    let session = response
        .headers()
        .get("Mcp-Session-Id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    if !antwort {
        return Ok((None, session));
    }
    let sse = response
        .headers()
        .get("Content-Type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.starts_with("text/event-stream"));
    let mut reader = BufReader::new(response.body_mut().as_reader());
    if sse {
        let mut data = Vec::new();
        loop {
            let line = lese_zeile(&mut reader)?;
            if line.is_empty() || line == b"\r" {
                if !data.is_empty() {
                    let v: Value = serde_json::from_slice(&data)?;
                    data.clear();
                    if v.get("id").is_some() {
                        return Ok((Some(v), session));
                    }
                }
            } else if let Some(part) = line.strip_prefix(b"data:") {
                let part = part.strip_prefix(b" ").unwrap_or(part);
                if data.len() + part.len() + 1 > ANTWORT_MAX {
                    return Err(Fehler::ZuGross);
                }
                if !data.is_empty() {
                    data.push(b'\n')
                }
                data.extend_from_slice(part);
            }
        }
    }
    let mut body = Vec::new();
    reader
        .take((ANTWORT_MAX + 1) as u64)
        .read_to_end(&mut body)?;
    if body.len() > ANTWORT_MAX {
        return Err(Fehler::ZuGross);
    }
    Ok((Some(serde_json::from_slice(&body)?), session))
}
