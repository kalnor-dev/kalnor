//! Synchronous, bounded MCP client for explicitly approved servers.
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

/// Tool discovery limits (`tools/list`).
pub const ENTDECKUNG_SEITEN_MAX: usize = 50;
/// Maximum total number of discovered tools per server.
pub const ENTDECKUNG_WERKZEUGE_MAX: usize = 1000;
/// Maximum total serialized size of all `tools/list` responses in bytes.
pub const ENTDECKUNG_BYTES_MAX: usize = 4 * 1024 * 1024;
pub use kalnor_security::{SCHWAERZEN_MIN, schwaerzen, schwaerzen_wert};
/// Maximum size of a request sent to a server.
pub const NACHRICHT_MAX: usize = 1024 * 1024;
/// Maximum size of a response from a server: large enough for one image per
/// result (5 MiB raw, ~6.7 MiB base64; the gateway rejects larger images).
pub const ANTWORT_MAX: usize = 8 * 1024 * 1024;
/// Preferred MCP protocol version.
pub const PROTOKOLL: &str = "2026-07-28";
/// Oldest supported fallback protocol version.
pub const RUECKFALL: &str = "2025-06-18";
/// If a server responds with this version (Playwright MCP as of 2026-11), the
/// client uses it: `tools/list` and `tools/call` are unchanged from `RUECKFALL`.
pub const ZWISCHENVERSION: &str = "2025-11-25";
/// Error returned by the synchronous MCP client.
#[derive(Debug)]
pub enum Fehler {
    /// Transport I/O error.
    Io(std::io::Error),
    /// JSON parsing or serialization error.
    Json(serde_json::Error),
    /// MCP/JSON-RPC protocol violation or server error response.
    Protokoll(String),
    /// HTTP/SSE transport error.
    Http(String),
    /// The configured timeout elapsed.
    Frist,
    /// The call was canceled via [`AbbruchHandle`].
    Abgebrochen,
    /// Request or response exceeded the size limits.
    ZuGross,
    /// The server process or connection closed.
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
/// Shared cancellation signal for active MCP requests.
#[derive(Clone, Default)]
pub struct AbbruchHandle(Arc<AtomicBool>);
impl AbbruchHandle {
    /// Creates a new, non-canceled handle.
    pub fn neu() -> Self {
        Self::default()
    }
    /// Signals cancellation to all observing calls.
    pub fn abbrechen(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    /// Checks whether cancellation has already been signaled.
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

/// Timeouts and optional trampoline handshake for the MCP client.
#[derive(Clone)]
pub struct Optionen {
    /// Timeout per request or shared operation.
    pub frist: Duration,
    /// Grace period when shutting down a stdio server.
    pub beenden_frist: Duration,
    /// Line written to stdout by a wrapping trampoline before starting the
    /// server; it is read, verified, and discarded.
    pub handschlag: Option<String>,
    /// Optional handler for MCP elicitation (`elicitation/create`).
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
/// Description of a tool exposed by an MCP server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Werkzeug {
    /// Unique tool name.
    pub name: String,
    /// Optional tool description.
    #[serde(rename = "description", default)]
    pub beschreibung: Option<String>,
    /// JSON Schema for the expected input parameters.
    #[serde(rename = "inputSchema")]
    pub eingabe_schema: Value,
    /// Optional MCP annotations (e.g., `readOnlyHint`).
    #[serde(default)]
    pub annotations: Value,
}
impl Werkzeug {
    /// True if the server reports `annotations.readOnlyHint == true`.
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
/// Synchronous MCP client for stdio and HTTP/SSE servers.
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
    /// The caller configures the sanitized environment, arguments, and optional
    /// cgroup trampoline. The client terminates its direct child process;
    /// isolation and cleanup of the full process tree are the caller's
    /// responsibility.
    ///
    /// # Errors
    ///
    /// Returns [`Fehler::Io`] if the child process cannot be spawned, or
    /// [`Fehler::Beendet`] if stdin/stdout/stderr pipes are unavailable.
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
        let diagnose = spawn_stderr_drain(stderr);
        let stdin = Arc::new(Mutex::new(Some(stdin)));
        let (tx, rx) = mpsc::sync_channel::<Auftrag>(1);
        let in_elicitation = Arc::new(AtomicBool::new(false));
        spawn_stdio_worker(
            stdout,
            stdin.clone(),
            rx,
            optionen.handschlag.clone(),
            optionen.elicitation.clone(),
            in_elicitation.clone(),
        );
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
    /// Creates an HTTP/SSE MCP client without extra headers.
    pub fn http(url: impl Into<String>, optionen: Optionen, abbruch: AbbruchHandle) -> Self {
        Self::http_mit_headern(url, Vec::new(), optionen, abbruch)
    }

    /// Creates an HTTP/SSE MCP client with extra HTTP headers (e.g., `Authorization`).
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
    /// Returns the stderr diagnostic output captured so far (stdio only).
    pub fn diagnose(&self) -> String {
        match &self.transport {
            Transport::Stdio { diagnose, .. } => diagnose
                .lock()
                .map(|v| String::from_utf8_lossy(&v).into_owned())
                .unwrap_or_default(),
            _ => String::new(),
        }
    }
    /// Performs the MCP handshake (`initialize` and `notifications/initialized`).
    ///
    /// # Errors
    ///
    /// Returns any error from [`Client::initialisieren_bis`].
    pub fn initialisieren(&mut self) -> Result<(), Fehler> {
        self.initialisieren_bis(None)
    }
    /// Like `initialisieren`, with a shared deadline (`ende`) for `initialize`
    /// and `notifications/initialized`; each message receives only the remaining time.
    ///
    /// # Errors
    ///
    /// Returns [`Fehler::Frist`], [`Fehler::Abgebrochen`],
    /// [`Fehler::Protokoll`], [`Fehler::Http`], [`Fehler::Io`],
    /// [`Fehler::Json`], [`Fehler::ZuGross`], or [`Fehler::Beendet`].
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
    /// Values to redact in error messages returned by the server.
    pub fn geheim_setzen(&mut self, geheim: Vec<(String, String)>) {
        self.geheim = geheim;
    }
    /// Sets the timeout for subsequent requests (e.g., after `initialize`).
    pub fn frist_setzen(&mut self, frist: Duration) {
        self.optionen.frist = frist;
    }
    /// Returns the negotiated MCP protocol version.
    pub fn protokollversion(&self) -> &str {
        &self.version
    }
    /// Fetches all tools via `tools/list`.
    ///
    /// # Errors
    ///
    /// Returns any error from [`Client::werkzeuge_bis`].
    pub fn werkzeuge(&mut self) -> Result<Vec<Werkzeug>, Fehler> {
        self.werkzeuge_bis(None)
    }
    /// Like `werkzeuge`, with a shared deadline (`ende`) across all pages and
    /// enforcing `ENTDECKUNG_SEITEN_MAX`, `ENTDECKUNG_WERKZEUGE_MAX`, and
    /// `ENTDECKUNG_BYTES_MAX`.
    ///
    /// # Errors
    ///
    /// Returns [`Fehler::Protokoll`] when `initialize` has not run, limits
    /// are exceeded, or a cursor is invalid, as well as [`Fehler::Frist`],
    /// [`Fehler::Abgebrochen`], [`Fehler::Http`], [`Fehler::Io`],
    /// [`Fehler::Json`], [`Fehler::ZuGross`], or [`Fehler::Beendet`].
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
    /// Invokes a tool via `tools/call`.
    ///
    /// # Errors
    ///
    /// Returns [`Fehler::Protokoll`] when `initialize` has not run or on a
    /// JSON-RPC error, as well as [`Fehler::Frist`], [`Fehler::Abgebrochen`],
    /// [`Fehler::Http`], [`Fehler::Io`], [`Fehler::Json`],
    /// [`Fehler::ZuGross`], or [`Fehler::Beendet`].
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
    /// Gracefully shuts down the client and (for stdio) the spawned child process.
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
fn spawn_stderr_drain(mut stderr: std::process::ChildStderr) -> Arc<Mutex<Vec<u8>>> {
    let diagnose = Arc::new(Mutex::new(Vec::new()));
    let d = diagnose.clone();
    thread::spawn(move || {
        let mut b = [0; 1024];
        while let Ok(n) = stderr.read(&mut b) {
            if n == 0 {
                break;
            }
            if let Ok(mut v) = d.lock() {
                let frei = 4096_usize.saturating_sub(v.len());
                v.extend_from_slice(&b[..n.min(frei)]);
            }
        }
    });
    diagnose
}

struct ElicitationGuard(Arc<AtomicBool>);
impl Drop for ElicitationGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn handle_stdio_server_request(
    v: &Value,
    req_id: &Value,
    method: &str,
    elicitation: Option<&ElicitationHandler>,
    in_elicitation: &Arc<AtomicBool>,
) -> Value {
    if method != "elicitation/create" {
        return json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": { "code": -32601, "message": "Method not found" },
        });
    }
    match (elicitation, v.get("params")) {
        (Some(handler), Some(params)) => {
            match serde_json::from_value::<ElicitationRequest>(params.clone()) {
                Ok(req) => {
                    in_elicitation.store(true, Ordering::SeqCst);
                    let _guard = ElicitationGuard(in_elicitation.clone());
                    let resp = handler(&req);
                    drop(_guard);
                    json!({ "jsonrpc": "2.0", "id": req_id, "result": resp })
                }
                Err(_) => json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": { "code": -32602, "message": "Invalid elicitation params" },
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
            "error": { "code": -32602, "message": "Missing elicitation params" },
        }),
    }
}

fn write_stdio_line(
    stdin: &Arc<Mutex<Option<std::process::ChildStdin>>>,
    text: &str,
) -> Result<(), Fehler> {
    let mut guard = stdin.lock().map_err(|_| Fehler::Beendet)?;
    let writer = guard.as_mut().ok_or(Fehler::Beendet)?;
    writer.write_all(text.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

fn spawn_stdio_worker(
    stdout: std::process::ChildStdout,
    writer_stdin: Arc<Mutex<Option<std::process::ChildStdin>>>,
    rx: mpsc::Receiver<Auftrag>,
    handschlag: Option<String>,
    elicitation: Option<ElicitationHandler>,
    in_elicitation: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        if let Some(erwartet) = handschlag {
            match lese_zeile(&mut reader) {
                Ok(zeile) if zeile == erwartet.as_bytes() => {}
                _ => return,
            }
        }
        while let Ok(a) = rx.recv() {
            let result = (|| {
                write_stdio_line(&writer_stdin, &a.text)?;
                if !a.antwort {
                    return Ok(None);
                }
                loop {
                    let line = lese_zeile(&mut reader)?;
                    let v: Value = serde_json::from_slice(&line)?;
                    if let (Some(req_id), Some(method)) =
                        (v.get("id"), v.get("method").and_then(Value::as_str))
                    {
                        let reply = handle_stdio_server_request(
                            &v,
                            req_id,
                            method,
                            elicitation.as_ref(),
                            &in_elicitation,
                        );
                        let text = serde_json::to_string(&reply)?;
                        if text.len() > NACHRICHT_MAX {
                            return Err(Fehler::ZuGross);
                        }
                        write_stdio_line(&writer_stdin, &text)?;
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

/// Sends an MCP message over Streamable HTTP without following redirects.
/// The caller provides an approved URL and bounded JSON, and manages the
/// server-issued session ID between calls.
///
/// # Errors
///
/// Transport errors, invalid responses, and exceeded size limits abort the
/// call. Errors must be redacted at external boundaries.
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

/// Sends an MCP message over Streamable HTTP/SSE with extra headers.
///
/// # Errors
///
/// Transport errors, invalid headers or responses, and exceeded size limits
/// abort the call.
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
