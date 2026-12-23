//! Synchroner Host-Allowlist HTTP-Egress-Proxy mit SSRF-Schutz und Parent-Credential-Injection.
//!
//! Laeuft im vertrauten Elternprozess auf `127.0.0.1:0` ohne neue Crate-Abhaengigkeiten.
//! Unterstuetzt:
//! 1. `CONNECT host:port HTTP/1.1` mit Host-Allowlist, Port-Allowlist und SSRF-Sperre auf allen
//!    aufgeloesten IPs (inklusive IPv4-mapped IPv6).
//! 2. Plain-HTTP Forward-Proxy (`METHOD http://host[:port]/path HTTP/1.1`) mit denselben Pruefungen.
//! 3. Parent-Credential-Reverse-Proxy (`/upstream/<route>/...`): entfernt Kind-Auth-Header
//!    (`Authorization`, `Proxy-Authorization`, `x-api-key`, `api-key`) und delegiert an den
//!    [`CredentialHandler`] des Elternprozesses.

use std::collections::BTreeSet;
use std::fmt;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const MAX_KOPF_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Fehler beim Start oder Konfigurieren des Egress-Proxys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EgressFehler {
    /// Der angegebene Hostname ist leer, zu lang oder enthaelt unzulaessige Zeichen.
    UngueltigerHost(String),
    /// Das Binden des Loopback-TCP- oder Unix-Domain-Sockets schlug fehl.
    Bind(String),
}

impl fmt::Display for EgressFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UngueltigerHost(h) => write!(f, "egress-proxy: ungültiger Host `{h}`"),
            Self::Bind(msg) => write!(f, "egress-proxy: Bind fehlgeschlagen: {msg}"),
        }
    }
}

impl std::error::Error for EgressFehler {}

/// Host-/Port-Allowlist und Verbindungslimits fuer den Egress-Proxy.
#[derive(Debug, Clone)]
pub struct EgressPolitik {
    /// Zugelassene Ziel-Hostnamen in Kleinschreibung.
    pub erlaubte_hosts: BTreeSet<String>,
    /// Zugelassene Ziel-Ports.
    pub erlaubte_ports: BTreeSet<u16>,
    /// Erlaubt ausnahmsweise private oder Loopback-Zieladressen.
    pub private_ziele_erlaubt: bool,
    /// Maximale Anzahl gleichzeitiger Client-Verbindungen.
    pub max_verbindungen: usize,
    /// Verbindungs- sowie Lese-/Schreib-Timeout je Proxy-Verbindung.
    pub verbindung_timeout: Duration,
}

impl Default for EgressPolitik {
    fn default() -> Self {
        Self {
            erlaubte_hosts: BTreeSet::new(),
            erlaubte_ports: BTreeSet::from([80, 443]),
            private_ziele_erlaubt: false,
            max_verbindungen: 64,
            verbindung_timeout: Duration::from_secs(15),
        }
    }
}

impl EgressPolitik {
    /// Allowlist fuer Claude Code im Abo-Betrieb.
    #[must_use]
    pub fn fuer_claude() -> Self {
        let mut p = Self::default();
        for host in ["api.anthropic.com", "claude.ai", "platform.claude.com"] {
            p.erlaubte_hosts.insert(host.to_owned());
        }
        p
    }

    /// Allowlist fuer Codex CLI im Abo-Betrieb.
    #[must_use]
    pub fn fuer_codex() -> Self {
        let mut p = Self::default();
        for host in ["api.openai.com", "chatgpt.com", "auth.openai.com"] {
            p.erlaubte_hosts.insert(host.to_owned());
        }
        p
    }

    /// Allowlist fuer Antigravity CLI (`agy`).
    #[must_use]
    pub fn fuer_agy() -> Self {
        let mut p = Self::default();
        for host in [
            "daily-cloudcode-pa.googleapis.com",
            "cloudcode-pa.googleapis.com",
            "oauth2.googleapis.com",
            "accounts.google.com",
            "www.googleapis.com",
            "generativelanguage.googleapis.com",
        ] {
            p.erlaubte_hosts.insert(host.to_owned());
        }
        p
    }

    /// Fuegt einen Host nach Validierung (keine Wildcards, Leerzeichen, Pfade) hinzu.
    ///
    /// # Errors
    ///
    /// Liefert [`EgressFehler::UngueltigerHost`], wenn `host` leer, zu lang,
    /// mit Wildcard oder mit unzulaessigen Zeichen angegeben ist.
    pub fn host_hinzufuegen(&mut self, host: &str) -> Result<(), EgressFehler> {
        let norm = validiere_host(host)?;
        self.erlaubte_hosts.insert(norm);
        Ok(())
    }
}

fn validiere_host(host: &str) -> Result<String, EgressFehler> {
    let sauber = host.trim().trim_start_matches('[').trim_end_matches(']');
    if sauber.is_empty()
        || sauber.len() > 253
        || sauber.starts_with('-')
        || sauber.contains('*')
        || !sauber
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
    {
        return Err(EgressFehler::UngueltigerHost(host.to_owned()));
    }
    Ok(sauber.to_ascii_lowercase())
}

/// Protokolleintrag ueber eine gepruefte Egress-Verbindung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressEreignis {
    /// HTTP-Methode (z. B. `CONNECT`, `GET`, `POST`).
    pub methode: String,
    /// Gepruefter Ziel-Host oder Zieltext.
    pub host: String,
    /// Gepruefter Ziel-Port (`0`, falls vor dem Parsing abgelehnt).
    pub port: u16,
    /// True, wenn die Verbindung zugelassen wurde.
    pub erlaubt: bool,
    /// Kurzbeschreibung der Entscheidung.
    pub grund: String,
}

/// Anfrage an einen im Elternprozess registrierten Credential-Handler (`/upstream/<route>/...`).
#[derive(Debug, Clone)]
pub struct ProxyAnfrage {
    /// HTTP-Methode der Anfrage.
    pub methode: String,
    /// Origin-Form-Pfad inklusive Query-String.
    pub pfad: String,
    /// Wert des `Host`-Headers, falls vorhanden.
    pub host: String,
    /// Bereinigte HTTP-Header ohne Kind-Authentifizierungsheader.
    pub header: Vec<(String, String)>,
    /// Gelesener Request-Body.
    pub body: Vec<u8>,
}

/// Antwort eines Credential-Handlers an den Kindprozess.
#[derive(Debug, Clone)]
pub struct ProxyAntwort {
    /// HTTP-Statuscode der Antwort.
    pub status: u16,
    /// Antwort-Header.
    pub header: Vec<(String, String)>,
    /// Antwort-Body.
    pub body: Vec<u8>,
}

/// Callback im Elternprozess, der Credentials fuer `/upstream/...` injiziert.
pub type CredentialHandler =
    Arc<dyn Fn(ProxyAnfrage) -> Result<ProxyAntwort, String> + Send + Sync>;

/// Accepted client connection from either the loopback TCP listener or the Unix domain socket.
enum ClientStream {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(UnixStream),
}

impl ClientStream {
    fn try_clone(&self) -> io::Result<Self> {
        match self {
            Self::Tcp(s) => s.try_clone().map(Self::Tcp),
            #[cfg(unix)]
            Self::Unix(s) => s.try_clone().map(Self::Unix),
        }
    }

    fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_nonblocking(nonblocking),
            #[cfg(unix)]
            Self::Unix(s) => s.set_nonblocking(nonblocking),
        }
    }

    fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_read_timeout(dur),
            #[cfg(unix)]
            Self::Unix(s) => s.set_read_timeout(dur),
        }
    }

    fn set_write_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_write_timeout(dur),
            #[cfg(unix)]
            Self::Unix(s) => s.set_write_timeout(dur),
        }
    }

    fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.shutdown(how),
            #[cfg(unix)]
            Self::Unix(s) => s.shutdown(how),
        }
    }
}

impl Read for ClientStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(s) => s.read(buf),
            #[cfg(unix)]
            Self::Unix(s) => s.read(buf),
        }
    }
}

impl Write for ClientStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(s) => s.write(buf),
            #[cfg(unix)]
            Self::Unix(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.flush(),
            #[cfg(unix)]
            Self::Unix(s) => s.flush(),
        }
    }
}

/// Laufender Loopback- oder Unix-Socket-Egress-Proxy mit geordnetem `Drop`.
pub struct EgressProxy {
    adresse: SocketAddr,
    #[cfg(unix)]
    unix_socket: Option<PathBuf>,
    #[cfg(unix)]
    unix_cleanup_dir: Option<PathBuf>,
    stopp: Arc<AtomicBool>,
    ereignisse: Arc<Mutex<Vec<EgressEreignis>>>,
    accept_thread: Option<JoinHandle<()>>,
}

struct ZaehlerWache(Arc<AtomicUsize>);

impl Drop for ZaehlerWache {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn spawn_client_worker(
    stream: ClientStream,
    politik: Arc<EgressPolitik>,
    ereignisse: Arc<Mutex<Vec<EgressEreignis>>>,
    handler: Option<CredentialHandler>,
    aktive: &Arc<AtomicUsize>,
) {
    let vorher = aktive.fetch_add(1, Ordering::AcqRel);
    if vorher >= politik.max_verbindungen {
        aktive.fetch_sub(1, Ordering::AcqRel);
        let _ = stream.shutdown(Shutdown::Both);
        return;
    }
    let ak = Arc::clone(aktive);
    thread::spawn(move || {
        let _wache = ZaehlerWache(ak);
        verarbeite_verbindung(stream, &politik, &ereignisse, handler.as_ref());
    });
}

impl EgressProxy {
    /// Startet den Proxy ohne Credential-Handler.
    ///
    /// # Errors
    /// Returns [`EgressFehler::Bind`] if the loopback TCP listener cannot be bound.
    pub fn starten(politik: EgressPolitik) -> Result<Self, EgressFehler> {
        Self::starten_intern(politik, None)
    }

    /// Startet den Proxy mit Credential-Handler fuer `/upstream/<route>/...`.
    ///
    /// # Errors
    /// Returns [`EgressFehler::Bind`] if the loopback TCP listener cannot be bound.
    pub fn starten_mit_handler(
        politik: EgressPolitik,
        handler: CredentialHandler,
    ) -> Result<Self, EgressFehler> {
        Self::starten_intern(politik, Some(handler))
    }

    /// Starts the egress proxy on a Unix domain socket with `0o600` permissions (for `--unshare-net`
    /// sandboxes where only this socket is bind-mounted into the isolated network namespace).
    ///
    /// When `cleanup_dir` is `Some(dir)`, `Drop` attempts to remove `dir` after unlinking the
    /// socket file.
    ///
    /// # Errors
    /// Returns [`EgressFehler::Bind`] if binding or chmodding `socket_pfad` fails.
    #[cfg(unix)]
    pub fn starten_unix(
        politik: EgressPolitik,
        socket_pfad: PathBuf,
        cleanup_dir: Option<PathBuf>,
    ) -> Result<Self, EgressFehler> {
        Self::starten_unix_intern(politik, socket_pfad, cleanup_dir, None)
    }

    /// Starts the egress proxy on a Unix domain socket with a parent-side [`CredentialHandler`].
    ///
    /// # Errors
    /// Returns [`EgressFehler::Bind`] if binding or chmodding `socket_pfad` fails.
    #[cfg(unix)]
    pub fn starten_unix_mit_handler(
        politik: EgressPolitik,
        socket_pfad: PathBuf,
        cleanup_dir: Option<PathBuf>,
        handler: CredentialHandler,
    ) -> Result<Self, EgressFehler> {
        Self::starten_unix_intern(politik, socket_pfad, cleanup_dir, Some(handler))
    }

    fn starten_intern(
        politik: EgressPolitik,
        handler: Option<CredentialHandler>,
    ) -> Result<Self, EgressFehler> {
        let listener =
            TcpListener::bind("127.0.0.1:0").map_err(|e| EgressFehler::Bind(e.to_string()))?;
        let adresse = listener
            .local_addr()
            .map_err(|e| EgressFehler::Bind(e.to_string()))?;
        let _ = listener.set_nonblocking(true);

        let stopp = Arc::new(AtomicBool::new(false));
        let ereignisse = Arc::new(Mutex::new(Vec::new()));
        let aktive = Arc::new(AtomicUsize::new(0));

        let stopp_cl = Arc::clone(&stopp);
        let ereignisse_cl = Arc::clone(&ereignisse);
        let politik = Arc::new(politik);
        let accept_thread = thread::spawn(move || {
            while !stopp_cl.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if stopp_cl.load(Ordering::Relaxed) {
                            break;
                        }
                        spawn_client_worker(
                            ClientStream::Tcp(stream),
                            Arc::clone(&politik),
                            Arc::clone(&ereignisse_cl),
                            handler.clone(),
                            &aktive,
                        );
                    }
                    Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(15));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            adresse,
            #[cfg(unix)]
            unix_socket: None,
            #[cfg(unix)]
            unix_cleanup_dir: None,
            stopp,
            ereignisse,
            accept_thread: Some(accept_thread),
        })
    }

    #[cfg(unix)]
    fn starten_unix_intern(
        politik: EgressPolitik,
        socket_pfad: PathBuf,
        cleanup_dir: Option<PathBuf>,
        handler: Option<CredentialHandler>,
    ) -> Result<Self, EgressFehler> {
        let listener =
            UnixListener::bind(&socket_pfad).map_err(|e| EgressFehler::Bind(e.to_string()))?;
        if let Err(e) =
            std::fs::set_permissions(&socket_pfad, std::fs::Permissions::from_mode(0o600))
        {
            let _ = std::fs::remove_file(&socket_pfad);
            return Err(EgressFehler::Bind(e.to_string()));
        }
        let _ = listener.set_nonblocking(true);

        let stopp = Arc::new(AtomicBool::new(false));
        let ereignisse = Arc::new(Mutex::new(Vec::new()));
        let aktive = Arc::new(AtomicUsize::new(0));

        let stopp_cl = Arc::clone(&stopp);
        let ereignisse_cl = Arc::clone(&ereignisse);
        let politik = Arc::new(politik);
        let accept_thread = thread::spawn(move || {
            while !stopp_cl.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if stopp_cl.load(Ordering::Relaxed) {
                            break;
                        }
                        spawn_client_worker(
                            ClientStream::Unix(stream),
                            Arc::clone(&politik),
                            Arc::clone(&ereignisse_cl),
                            handler.clone(),
                            &aktive,
                        );
                    }
                    Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(15));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            adresse: SocketAddr::from(([127, 0, 0, 1], 0)),
            unix_socket: Some(socket_pfad),
            unix_cleanup_dir: cleanup_dir,
            stopp,
            ereignisse,
            accept_thread: Some(accept_thread),
        })
    }

    /// HTTP-Proxy-URL (`http://127.0.0.1:<port>`).
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://{}", self.adresse)
    }

    /// Loopback-Socketadresse.
    #[must_use]
    pub fn adresse(&self) -> SocketAddr {
        self.adresse
    }

    /// Path of the bound Unix domain socket, if started with [`Self::starten_unix`].
    #[cfg(unix)]
    #[must_use]
    pub fn socket_pfad(&self) -> Option<&Path> {
        self.unix_socket.as_deref()
    }

    /// Alle bisher protokollierten Egress-Entscheidungen.
    #[must_use]
    pub fn ereignisse(&self) -> Vec<EgressEreignis> {
        self.ereignisse
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Alle abgelehnten Egress-Versuche.
    #[must_use]
    pub fn geblockte_ereignisse(&self) -> Vec<EgressEreignis> {
        self.ereignisse()
            .into_iter()
            .filter(|e| !e.erlaubt)
            .collect()
    }
}

impl Drop for EgressProxy {
    fn drop(&mut self) {
        self.stopp.store(true, Ordering::SeqCst);
        #[cfg(unix)]
        if let Some(ref pfad) = self.unix_socket {
            let _ = UnixStream::connect(pfad);
            if let Some(t) = self.accept_thread.take() {
                let _ = t.join();
            }
            let _ = std::fs::remove_file(pfad);
            if let Some(ref dir) = self.unix_cleanup_dir {
                let _ = std::fs::remove_dir(dir);
            }
            return;
        }
        let _ = TcpStream::connect_timeout(&self.adresse, Duration::from_millis(200));
        if let Some(t) = self.accept_thread.take() {
            let _ = t.join();
        }
    }
}

fn vermerke(
    ereignisse: &Mutex<Vec<EgressEreignis>>,
    methode: &str,
    host: &str,
    port: u16,
    erlaubt: bool,
    grund: &str,
) {
    if let Ok(mut liste) = ereignisse.lock() {
        if liste.len() >= 1024 {
            liste.remove(0);
        }
        liste.push(EgressEreignis {
            methode: methode.to_owned(),
            host: host.to_owned(),
            port,
            erlaubt,
            grund: grund.to_owned(),
        });
    }
}

/// Prueft ob eine IP (inkl. IPv4-mapped IPv6 wie `::ffff:127.0.0.1`) ein privates/lokales/
/// Link-Local/Metadata-Ziel ist.
#[must_use]
pub fn ist_privates_ziel(ip: IpAddr) -> bool {
    kalnor_security::net::is_private_ip(ip)
}

fn pruefe_und_aufloesen(
    host_roh: &str,
    port: u16,
    politik: &EgressPolitik,
) -> Result<(String, SocketAddr), String> {
    let host = validiere_host(host_roh).map_err(|e| e.to_string())?;
    if !politik.erlaubte_ports.contains(&port) {
        return Err(format!("port_not_allowed:{port}"));
    }
    if !politik.erlaubte_hosts.contains(&host) {
        return Err("host_not_in_allowlist".to_owned());
    }
    let addrs: Vec<SocketAddr> = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|_| "dns_resolution_failed".to_owned())?
        .collect();
    if addrs.is_empty() {
        return Err("dns_no_records".to_owned());
    }
    if !politik.private_ziele_erlaubt && addrs.iter().any(|a| ist_privates_ziel(a.ip())) {
        return Err("ssrf_private_address_blocked".to_owned());
    }
    Ok((host, addrs[0]))
}

fn lese_http_kopf(stream: &mut ClientStream) -> Result<(Vec<u8>, Vec<u8>), &'static str> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0_u8; 2048];
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buf.split_off(pos + 4);
            return Ok((buf, rest));
        }
        if buf.len() >= MAX_KOPF_BYTES {
            return Err("header_too_large");
        }
        let n = stream.read(&mut chunk).map_err(|_| "read_failed")?;
        if n == 0 {
            return Err("eof");
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn sende_403(stream: &mut ClientStream, grund: &str) {
    let body = format!("blocked-by-allowlist ({grund})\n");
    let resp = format!(
        "HTTP/1.1 403 Forbidden\r\nX-Kalnor-Egress: blocked-by-allowlist\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn sende_fehler(stream: &mut ClientStream, status: u16, reason: &str, text: &str) {
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        text.len(),
        text
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn parse_host_port(autoritaet: &str, default_port: u16) -> Option<(String, u16)> {
    let trim = autoritaet.trim();
    if trim.is_empty() || trim.contains('@') {
        return None;
    }
    if let Some(rest) = trim.strip_prefix('[') {
        let (ip, nach) = rest.split_once(']')?;
        if nach.is_empty() {
            return Some((ip.to_owned(), default_port));
        }
        let port = nach.strip_prefix(':')?.parse::<u16>().ok()?;
        return Some((ip.to_owned(), port));
    }
    if let Some((h, p)) = trim.rsplit_once(':')
        && !h.contains(':')
    {
        let port = p.parse::<u16>().ok()?;
        return Some((h.to_owned(), port));
    }
    Some((trim.to_owned(), default_port))
}

struct GeparsteAnfrage {
    methode: String,
    ziel: String,
    header: Vec<(String, String)>,
    content_length: usize,
}

fn parse_http_anfrage(kopf_bytes: &[u8], client: &mut ClientStream) -> Option<GeparsteAnfrage> {
    let kopf_text = String::from_utf8_lossy(kopf_bytes);
    let mut lines = kopf_text.split("\r\n");
    let Some(start) = lines.next() else {
        sende_fehler(client, 400, "Bad Request", "invalid request\n");
        return None;
    };
    let mut teile = start.split_whitespace();
    let (Some(methode), Some(ziel), Some(_proto)) = (teile.next(), teile.next(), teile.next())
    else {
        sende_fehler(client, 400, "Bad Request", "invalid request line\n");
        return None;
    };
    let mut header = Vec::new();
    let mut content_length: usize = 0;
    for z in lines {
        if z.is_empty() {
            continue;
        }
        if let Some((k, v)) = z.split_once(':') {
            let kn = k.trim();
            let vn = v.trim();
            if kn.eq_ignore_ascii_case("content-length") {
                content_length = match vn.parse::<usize>() {
                    Ok(n) if n <= MAX_BODY_BYTES => n,
                    _ => {
                        sende_fehler(client, 413, "Payload Too Large", "body too large\n");
                        return None;
                    }
                };
            }
            header.push((kn.to_owned(), vn.to_owned()));
        }
    }
    Some(GeparsteAnfrage {
        methode: methode.to_owned(),
        ziel: ziel.to_owned(),
        header,
        content_length,
    })
}

fn lese_http_body(
    client: &mut ClientStream,
    vorlauf: &[u8],
    content_length: usize,
) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    if content_length == 0 {
        return Some(body);
    }
    let take_vorlauf = content_length.min(vorlauf.len());
    body.extend_from_slice(&vorlauf[..take_vorlauf]);
    while body.len() < content_length {
        let mut rest_buf = [0_u8; 4096];
        let fehlend = (content_length - body.len()).min(rest_buf.len());
        match client.read(&mut rest_buf[..fehlend]) {
            Ok(0) | Err(_) => {
                sende_fehler(client, 400, "Bad Request", "incomplete body\n");
                return None;
            }
            Ok(n) => body.extend_from_slice(&rest_buf[..n]),
        }
    }
    Some(body)
}

fn verarbeite_connect(
    mut client: ClientStream,
    ziel: &str,
    vorlauf: &[u8],
    politik: &EgressPolitik,
    ereignisse: &Mutex<Vec<EgressEreignis>>,
) {
    let Some((host_roh, port)) = parse_host_port(ziel, 443) else {
        vermerke(ereignisse, "CONNECT", ziel, 0, false, "invalid_authority");
        sende_403(&mut client, "invalid_authority");
        return;
    };
    let (host, sock_addr) = match pruefe_und_aufloesen(&host_roh, port, politik) {
        Ok(v) => v,
        Err(grund) => {
            vermerke(ereignisse, "CONNECT", &host_roh, port, false, &grund);
            sende_403(&mut client, &grund);
            return;
        }
    };
    let Ok(upstream) = TcpStream::connect_timeout(&sock_addr, politik.verbindung_timeout) else {
        vermerke(
            ereignisse,
            "CONNECT",
            &host,
            port,
            false,
            "upstream_connect_failed",
        );
        sende_fehler(&mut client, 502, "Bad Gateway", "connect failed\n");
        return;
    };
    vermerke(ereignisse, "CONNECT", &host, port, true, "allowed");
    if client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .is_err()
    {
        return;
    }
    let _ = client.flush();
    let _ = client.set_read_timeout(None);
    let _ = client.set_write_timeout(None);
    let _ = upstream.set_read_timeout(None);
    let _ = upstream.set_write_timeout(None);
    tunnel_bidirektional(client, upstream, vorlauf);
}

fn verarbeite_upstream(
    client: &mut ClientStream,
    req: GeparsteAnfrage,
    body: Vec<u8>,
    ereignisse: &Mutex<Vec<EgressEreignis>>,
    handler: Option<&CredentialHandler>,
) {
    let Some(h) = handler else {
        vermerke(ereignisse, &req.methode, "upstream", 0, false, "no_handler");
        sende_403(client, "credential_proxy_disabled");
        return;
    };
    let saubere_header: Vec<(String, String)> = req
        .header
        .into_iter()
        .filter(|(k, _)| {
            !k.eq_ignore_ascii_case("authorization")
                && !k.eq_ignore_ascii_case("proxy-authorization")
                && !k.eq_ignore_ascii_case("x-api-key")
                && !k.eq_ignore_ascii_case("api-key")
        })
        .collect();
    let host_hdr = saubere_header
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("host"))
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let anfrage = ProxyAnfrage {
        methode: req.methode.clone(),
        pfad: req.ziel,
        host: host_hdr,
        header: saubere_header,
        body,
    };
    match h(anfrage) {
        Ok(ant) => {
            vermerke(
                ereignisse,
                &req.methode,
                "upstream",
                443,
                true,
                "credential_injected",
            );
            schreibe_proxy_antwort(client, &ant);
        }
        Err(err) => {
            vermerke(
                ereignisse,
                &req.methode,
                "upstream",
                443,
                false,
                "handler_error",
            );
            sende_fehler(client, 502, "Bad Gateway", &format!("{err}\n"));
        }
    }
}

fn verarbeite_forward_http(
    client: &mut ClientStream,
    methode: &str,
    rest: &str,
    header: &[(String, String)],
    body: &[u8],
    politik: &EgressPolitik,
    ereignisse: &Mutex<Vec<EgressEreignis>>,
) {
    let (autoritaet, pfad) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let Some((host_roh, port)) = parse_host_port(autoritaet, 80) else {
        vermerke(
            ereignisse,
            methode,
            autoritaet,
            0,
            false,
            "invalid_authority",
        );
        sende_403(client, "invalid_authority");
        return;
    };
    let (host, sock_addr) = match pruefe_und_aufloesen(&host_roh, port, politik) {
        Ok(v) => v,
        Err(grund) => {
            vermerke(ereignisse, methode, &host_roh, port, false, &grund);
            sende_403(client, &grund);
            return;
        }
    };
    let Ok(mut upstream) = TcpStream::connect_timeout(&sock_addr, politik.verbindung_timeout)
    else {
        vermerke(
            ereignisse,
            methode,
            &host,
            port,
            false,
            "upstream_connect_failed",
        );
        sende_fehler(client, 502, "Bad Gateway", "connect failed\n");
        return;
    };
    vermerke(ereignisse, methode, &host, port, true, "allowed");
    let _ = upstream.set_read_timeout(Some(politik.verbindung_timeout));
    let _ = upstream.set_write_timeout(Some(politik.verbindung_timeout));

    let mut req_out = format!("{methode} {pfad} HTTP/1.1\r\nHost: {autoritaet}\r\n");
    for (k, v) in header {
        if k.eq_ignore_ascii_case("host")
            || k.eq_ignore_ascii_case("proxy-connection")
            || k.eq_ignore_ascii_case("proxy-authorization")
            || k.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        req_out.push_str(&format!("{k}: {v}\r\n"));
    }
    req_out.push_str("Connection: close\r\n\r\n");
    if upstream.write_all(req_out.as_bytes()).is_err()
        || (!body.is_empty() && upstream.write_all(body).is_err())
    {
        return;
    }
    let _ = upstream.flush();
    let _ = std::io::copy(&mut upstream, client);
}

fn verarbeite_verbindung(
    mut client: ClientStream,
    politik: &EgressPolitik,
    ereignisse: &Mutex<Vec<EgressEreignis>>,
    handler: Option<&CredentialHandler>,
) {
    let _ = client.set_nonblocking(false);
    let _ = client.set_read_timeout(Some(politik.verbindung_timeout));
    let _ = client.set_write_timeout(Some(politik.verbindung_timeout));

    let Ok((kopf_bytes, vorlauf)) = lese_http_kopf(&mut client) else {
        return;
    };
    let Some(req) = parse_http_anfrage(&kopf_bytes, &mut client) else {
        return;
    };
    if req.methode.eq_ignore_ascii_case("CONNECT") {
        verarbeite_connect(client, &req.ziel, &vorlauf, politik, ereignisse);
        return;
    }
    let Some(body) = lese_http_body(&mut client, &vorlauf, req.content_length) else {
        return;
    };
    // Origin-Form `/upstream/<route>/...` -> Parent Credential Injection!
    if req.ziel.starts_with("/upstream/") {
        verarbeite_upstream(&mut client, req, body, ereignisse, handler);
        return;
    }
    // Plain-HTTP Forward-Proxy: `http://host[:port]/path`
    if let Some(rest) = req.ziel.strip_prefix("http://") {
        verarbeite_forward_http(
            &mut client,
            &req.methode,
            rest,
            &req.header,
            &body,
            politik,
            ereignisse,
        );
        return;
    }
    vermerke(
        ereignisse,
        &req.methode,
        &req.ziel,
        0,
        false,
        "unsupported_scheme",
    );
    sende_403(&mut client, "unsupported_scheme");
}

fn schreibe_proxy_antwort(stream: &mut ClientStream, ant: &ProxyAntwort) {
    let reason = match ant.status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        _ => "OK",
    };
    let mut head = format!("HTTP/1.1 {} {reason}\r\n", ant.status);
    let mut hat_cl = false;
    for (k, v) in &ant.header {
        if k.eq_ignore_ascii_case("transfer-encoding")
            || k.eq_ignore_ascii_case("connection")
            || k.eq_ignore_ascii_case("keep-alive")
        {
            continue;
        }
        if k.eq_ignore_ascii_case("content-length") {
            hat_cl = true;
        }
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if !hat_cl {
        head.push_str(&format!("Content-Length: {}\r\n", ant.body.len()));
    }
    head.push_str("Connection: close\r\n\r\n");
    let _ = stream.write_all(head.as_bytes());
    if !ant.body.is_empty() {
        let _ = stream.write_all(&ant.body);
    }
    let _ = stream.flush();
}

fn tunnel_bidirektional(mut client: ClientStream, mut upstream: TcpStream, vorlauf: &[u8]) {
    if !vorlauf.is_empty() && upstream.write_all(vorlauf).is_err() {
        return;
    }
    let (Ok(mut c_read), Ok(mut u_write)) = (client.try_clone(), upstream.try_clone()) else {
        return;
    };
    let h = thread::spawn(move || {
        let _ = std::io::copy(&mut c_read, &mut u_write);
        let _ = u_write.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut upstream, &mut client);
    let _ = client.shutdown(Shutdown::Write);
    let _ = h.join();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;

    #[test]
    fn connect_allowlist_ssrf_schutz_und_blocked_events() {
        // Echo-Server auf Loopback starten.
        let echo = TcpListener::bind("127.0.0.1:0").unwrap();
        let echo_port = echo.local_addr().unwrap().port();
        let echo_stop = Arc::new(AtomicBool::new(false));
        let echo_stop_cl = Arc::clone(&echo_stop);
        let _echo_h = thread::spawn(move || {
            let _ = echo.set_nonblocking(true);
            while !echo_stop_cl.load(Ordering::Relaxed) {
                if let Ok((mut s, _)) = echo.accept() {
                    let _ = s.set_nonblocking(false);
                    let mut buf = [0_u8; 64];
                    if let Ok(n) = s.read(&mut buf) {
                        let _ = s.write_all(&buf[..n]);
                    }
                } else {
                    thread::sleep(Duration::from_millis(10));
                }
            }
        });

        // 1) Mit private_ziele_erlaubt=false muss CONNECT 127.0.0.1 & localhost hart 403 liefern (SSRF).
        let mut p_ssrf = EgressPolitik::default();
        p_ssrf.host_hinzufuegen("127.0.0.1").unwrap();
        p_ssrf.host_hinzufuegen("localhost").unwrap();
        p_ssrf.erlaubte_ports.insert(echo_port);
        let proxy_ssrf = EgressProxy::starten(p_ssrf).unwrap();

        for target in [
            format!("127.0.0.1:{echo_port}"),
            format!("localhost:{echo_port}"),
        ] {
            let mut s = TcpStream::connect(proxy_ssrf.adresse()).unwrap();
            write!(s, "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").unwrap();
            let mut resp = String::new();
            s.read_to_string(&mut resp).unwrap();
            assert!(
                resp.starts_with("HTTP/1.1 403 Forbidden"),
                "{target}: {resp}"
            );
            assert!(resp.contains("X-Kalnor-Egress: blocked-by-allowlist"));
        }
        assert!(
            proxy_ssrf
                .geblockte_ereignisse()
                .iter()
                .all(|e| e.grund == "ssrf_private_address_blocked")
        );

        // 2) Nicht erlaubter Host -> 403 + Audit-Eintrag; erlaubter Host -> 200 Tunnel + Echo.
        let mut p_ok = EgressPolitik {
            private_ziele_erlaubt: true,
            ..EgressPolitik::default()
        };
        p_ok.host_hinzufuegen("127.0.0.1").unwrap();
        p_ok.erlaubte_ports.insert(echo_port);
        let proxy_ok = EgressProxy::starten(p_ok).unwrap();

        let mut blocked = TcpStream::connect(proxy_ok.adresse()).unwrap();
        blocked
            .write_all(b"CONNECT evil.example:443 HTTP/1.1\r\nHost: evil.example:443\r\n\r\n")
            .unwrap();
        let mut b_resp = String::new();
        blocked.read_to_string(&mut b_resp).unwrap();
        assert!(b_resp.starts_with("HTTP/1.1 403 Forbidden"));
        assert!(
            proxy_ok
                .geblockte_ereignisse()
                .iter()
                .any(|e| e.host == "evil.example" && !e.erlaubt)
        );

        let mut ok_conn = TcpStream::connect(proxy_ok.adresse()).unwrap();
        write!(
            ok_conn,
            "CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: 127.0.0.1:{echo_port}\r\n\r\n"
        )
        .unwrap();
        let mut kopf = [0_u8; 64];
        let n = ok_conn.read(&mut kopf).unwrap();
        let kopf_s = String::from_utf8_lossy(&kopf[..n]);
        assert!(kopf_s.contains("200 Connection Established"), "{kopf_s}");
        ok_conn.write_all(b"PING").unwrap();
        ok_conn.shutdown(Shutdown::Write).unwrap();
        let mut echo_out = String::new();
        ok_conn.read_to_string(&mut echo_out).unwrap();
        assert_eq!(echo_out, "PING");

        echo_stop.store(true, Ordering::Relaxed);
    }

    #[test]
    fn erkennt_private_und_ipv4_mapped_ipv6_adressen() {
        assert!(ist_privates_ziel("127.0.0.1".parse().unwrap()));
        assert!(ist_privates_ziel("169.254.169.254".parse().unwrap()));
        assert!(ist_privates_ziel("10.1.2.3".parse().unwrap()));
        assert!(ist_privates_ziel("172.16.0.1".parse().unwrap()));
        assert!(ist_privates_ziel("192.168.1.1".parse().unwrap()));
        assert!(ist_privates_ziel(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        let mapped = Ipv6Addr::from(0xffff_7f00_0001_u128);
        assert!(ist_privates_ziel(IpAddr::V6(mapped)));
        assert!(!ist_privates_ziel("93.184.216.34".parse().unwrap()));
    }

    #[test]
    fn credential_handler_strippt_kind_auth_header_und_injiziert_parent_secret() {
        let gesehen_auth = Arc::new(Mutex::new(Vec::<String>::new()));
        let gesehen_cl = Arc::clone(&gesehen_auth);
        let handler: CredentialHandler = Arc::new(move |anfrage| {
            let auth_header: Vec<String> = anfrage
                .header
                .iter()
                .filter(|(k, _)| {
                    k.eq_ignore_ascii_case("authorization") || k.eq_ignore_ascii_case("x-api-key")
                })
                .map(|(_, v)| v.clone())
                .collect();
            gesehen_cl.lock().unwrap().extend(auth_header);
            // Injiziert erst hier das echte Secret fuer den Upstream.
            Ok(ProxyAntwort {
                status: 200,
                header: vec![("Content-Type".to_owned(), "application/json".to_owned())],
                body: b"{\"ok\":true,\"injected\":\"parent-secret\"}".to_vec(),
            })
        });

        let proxy = EgressProxy::starten_mit_handler(EgressPolitik::default(), handler).unwrap();
        let mut s = TcpStream::connect(proxy.adresse()).unwrap();
        s.write_all(
            b"GET /upstream/demo/v1/models HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer child-fake\r\nx-api-key: child-key\r\n\r\n",
        )
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        assert!(resp.contains("HTTP/1.1 200 OK"), "{resp}");
        assert!(resp.contains("{\"ok\":true"), "{resp}");
        assert!(gesehen_auth.lock().unwrap().is_empty());
    }
}
