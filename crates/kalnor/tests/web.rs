#![cfg(target_os = "linux")]

//! Integrationstests fuer `kalnor web`.
//!
//! Diese Tests starten einen echten Server auf 127.0.0.1:0 und laufen
//! ausserhalb der Codex-Sandbox (Loopback und Kindprozesse sind dort
//! gesperrt); in der Sandbox werden sie nur kompiliert
//! (`cargo test --offline --no-run`).

mod gemeinsam;
mod portvergabe;
mod verwaltung;

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::{CWD, FileType, Mode, XattrFlags, mknodat, setxattr};
use rustix::process::{Pid, PidfdFlags, Signal, kill_process, pidfd_open, pidfd_send_signal};
use serde_json::Value;

use kalnor_ledger::bericht::bericht_zeitraum;
use kalnor_ledger::preise::laden as preise_laden;
use kalnor_ledger::projektion::{BillingEingaben, BillingModus, Quelle, projiziere};
use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protocol::ereignis::{
    AssistentText, AuftragEingereicht, LaufGestartet, Nutzung, WerkzeugAufruf,
};
use kalnor_protocol::kanonisch::sha256_hex;
use kalnor_protocol::{AenderungenAngewandt, DateiEintrag};
use kalnor_protocol::{NeuesEreignis, Payload, RunId, Wert, ZugriffArt};
use kalnor_workcopy::Arbeitskopie;

type HttpResponse = ureq::http::Response<ureq::Body>;

const FRIST: Duration = Duration::from_secs(30);
const CSP_HAUPT_BASIS: &str = "default-src 'none'; font-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; media-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

fn tmp_basis_ausserhalb_tmp() -> PathBuf {
    let target_tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    if !target_tmp.starts_with("/tmp") {
        return target_tmp;
    }
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir() && !p.starts_with("/tmp"))
        .unwrap_or_else(|| PathBuf::from("/dev/shm"))
}

fn csp_haupt_erwartet(vorschau_port: u16) -> String {
    format!("{CSP_HAUPT_BASIS}; frame-src http://*.preview.localhost:{vorschau_port}")
}

fn kalnor_bin() -> PathBuf {
    gemeinsam::kalnor_pfad()
}

fn fakeclaude_bin() -> PathBuf {
    gemeinsam::hilfsbinary("fakeclaude")
}

fn stream_pfad(name: &str) -> String {
    std::fs::canonicalize(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata")
            .join(name),
    )
    .expect("Testdaten")
    .to_string_lossy()
    .into_owned()
}

fn neues_umfeld() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let home = verzeichnis.path().join("home");
    let cwd = home.join("cwd");
    let daten = verzeichnis.path().join("daten");
    fs::create_dir_all(&cwd).expect("cwd anlegen");
    (verzeichnis, daten, cwd, home)
}

/// Beendet beim Verlassen eines Tests alle noch lebenden Prozesse seines Datenordners und
/// wartet auf ihr Ende. Laeufe ueberleben den Server bewusst; ohne diesen Waechter liefen
/// sie nach einem fehlgeschlagenen Test (Panik vor `alle_laufenden_abbrechen`) mit
/// geloeschtem Datenordner weiter. Erkannt wird ueber die Umgebung der Prozesse, nicht ueber
/// das Ledger: So faellt auch ein `kalnor run` darunter, der seinen Lauf noch nicht
/// angelegt hat. SIGTERM loest dessen Abbruch aus; der Supervisor raeumt die Lauf-cgroup
/// selbst. Nach `neues_umfeld` und vor dem Server anlegen: Er faellt dann nach dem Server
/// (danach startet niemand mehr ein Kind) und vor dem Temp-Verzeichnis.
///
/// Reagiert ein Prozess nicht innerhalb von `frist` auf SIGTERM, folgt SIGKILL. Ein so
/// beendeter Supervisor raeumt seine Lauf-cgroup nicht mehr selbst; der Waechter wartet
/// dann das Prozessende ab und raeumt per `kalnor recover --wait` anhand der noch
/// vorhandenen PID-Dateien auf, bevor das Temp-Verzeichnis sie loescht (wie der Server
/// nach einem SIGKILL im Startpfad).
struct LaeufeWache {
    daten: PathBuf,
    frist: Duration,
}

impl LaeufeWache {
    fn neu(daten: &Path) -> LaeufeWache {
        LaeufeWache {
            daten: daten.to_path_buf(),
            frist: FRIST,
        }
    }
}

impl Drop for LaeufeWache {
    fn drop(&mut self) {
        let mut signalisiert = std::collections::HashSet::new();
        let ende = Instant::now() + self.frist;
        let mut hart_beendet = false;
        loop {
            let lebend = prozesse_des_datenordners(&self.daten);
            if lebend.is_empty() {
                break;
            }
            // Nach der Frist hart beenden; eine Panik im Drop wuerde den Testlauf abbrechen.
            let hart = Instant::now() >= ende;
            if hart_beendet && Instant::now() >= ende + FRIST {
                eprintln!("LaeufeWache: Prozesse enden nicht trotz SIGKILL: {lebend:?}");
                break;
            }
            for pid in lebend {
                if hart || signalisiert.insert(pid) {
                    let signal = if hart { Signal::KILL } else { Signal::TERM };
                    signalisiere_wenn_im_datenordner(pid, &self.daten, signal);
                }
            }
            hart_beendet |= hart;
            thread::sleep(Duration::from_millis(50));
        }
        if hart_beendet {
            let recover = gemeinsam::kalnor_befehl()
                .arg("recover")
                .arg("--wait")
                .env("KALNOR_DATA", &self.daten)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if !recover.as_ref().is_ok_and(|status| status.success()) {
                eprintln!("LaeufeWache: kalnor recover nach SIGKILL: {recover:?}");
            }
        }
    }
}

/// PIDs aller eigenen Prozesse, die mit `KALNOR_DATA=<daten>` laufen (Server, `kalnor
/// run`, `kalnor kill`), erkannt an /proc/<pid>/environ. Die Huelle startet ihre Kinder
/// mit leerer Umgebung; sie gehoeren zur Lauf-cgroup, die `kalnor run` selbst raeumt.
/// Zombies haben keine lesbare Umgebung und fallen heraus. Die Liste ist eine Momentaufnahme:
/// Signale nur ueber `signalisiere_wenn_im_datenordner`, nie direkt an diese PIDs.
fn prozesse_des_datenordners(daten: &Path) -> Vec<i32> {
    let gesucht = datenordner_eintraege(daten);
    let eigene = std::process::id();
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|eintrag| eintrag.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| *pid != eigene)
        .filter_map(|pid| i32::try_from(pid).ok())
        .filter(|pid| laeuft_im_datenordner(*pid, &gesucht))
        .collect()
}

/// Die Umgebungseintraege `KALNOR_DATA=<daten>`, an denen ein Prozess des Datenordners zu
/// erkennen ist (Pfad wie uebergeben und kanonisch).
fn datenordner_eintraege(daten: &Path) -> Vec<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    let eintrag = |pfad: &Path| [b"KALNOR_DATA=".as_slice(), pfad.as_os_str().as_bytes()].concat();
    let mut gesucht = vec![eintrag(daten)];
    if let Ok(kanonisch) = fs::canonicalize(daten) {
        gesucht.push(eintrag(&kanonisch));
    }
    gesucht
}

fn laeuft_im_datenordner(pid: i32, gesucht: &[Vec<u8>]) -> bool {
    fs::read(format!("/proc/{pid}/environ")).is_ok_and(|umgebung| {
        umgebung
            .split(|byte| *byte == 0)
            .any(|variable| gesucht.iter().any(|g| g.as_slice() == variable))
    })
}

/// Signalisiert `pid` nur, wenn sie zum Datenordner gehoert. Zuerst wird ein pidfd geoeffnet,
/// danach die Umgebung geprueft und nur ueber diesen pidfd signalisiert: Endet der Prozess
/// nach der Momentaufnahme und erhaelt ein fremder Prozess seine PID, gilt die Pruefung schon
/// dem neuen Prozess, und der pidfd zeigt auf ihn; er wird nicht signalisiert. Endet der
/// Prozess erst nach der Pruefung, trifft das Signal ins Leere (ESRCH), nie einen Nachfolger.
fn signalisiere_wenn_im_datenordner(pid: i32, daten: &Path, signal: Signal) {
    let Some(pid_wert) = Pid::from_raw(pid) else {
        return;
    };
    let Ok(pidfd) = pidfd_open(pid_wert, PidfdFlags::empty()) else {
        return;
    };
    if laeuft_im_datenordner(pid, &datenordner_eintraege(daten)) {
        let _ = pidfd_send_signal(&pidfd, signal);
    }
}

/// Oeffnet das Ledger eines Tests direkt (ohne Server) und legt den
/// Datenordner vorher an. Tests, die Ereignisse von Hand schreiben, nehmen
/// immer diesen Helfer: `neues_umfeld` legt `daten` bewusst nicht an.
fn ledger_direkt(daten: &Path) -> SqliteLedger {
    fs::create_dir_all(daten).expect("Datenordner");
    SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("Ledger")
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into()
}

struct Server {
    kind: Child,
    port: u16,
    token: String,
}

impl Server {
    fn pfad_url(&self, pfad: &str) -> String {
        format!("http://127.0.0.1:{}{pfad}", self.port)
    }

    fn origin(&self) -> String {
        format!("http://kalnor.localhost:{}", self.port)
    }

    fn stoppen(&mut self) {
        if self.kind.try_wait().ok().flatten().is_none() {
            kill_process(
                Pid::from_raw(self.kind.id() as i32).expect("PID"),
                Signal::TERM,
            )
            .expect("SIGTERM an web");
        }
        let _ = self.kind.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.kind.kill();
        let _ = self.kind.wait();
    }
}

/// `extra_env`-Eintrag fuer Tests mit verwalteten Servern aus der Konfigurationsdatei: eine
/// leere `KALNOR_LOCAL_BASE_URL` gilt als nicht gesetzt (die Konfiguration greift), waehrend
/// der Server-Starter sonst eine tote Adresse setzt.
const KONFIG_STATT_STANDARD_SERVER: (&str, &str) = ("KALNOR_LOCAL_BASE_URL", "");

fn server_starten(daten: &Path, home: &Path, extra_env: &[(&str, &str)]) -> Server {
    server_starten_impl(daten, home, extra_env, 0)
}

fn server_starten_mit_port(
    daten: &Path,
    home: &Path,
    extra_env: &[(&str, &str)],
    port: u16,
) -> Server {
    server_starten_impl(daten, home, extra_env, port)
}

fn server_starten_impl(daten: &Path, home: &Path, extra_env: &[(&str, &str)], port: u16) -> Server {
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .arg("web")
        .arg("--port")
        .arg(port.to_string())
        .arg("--preview-port")
        .arg("0")
        .env("KALNOR_DATA", daten)
        .env("HOME", home)
        .env(
            "KALNOR_CONFIG",
            std::path::Path::new(home).join(".config/kalnor"),
        )
        // codex, Anbieter-Schluessel und die automatische Suche nach echten lokalen Servern
        // sperrt `gemeinsam::kalnor_befehl`; `extra_env` darf die Adresse durch einen Fake
        // ersetzen.
        // Fakes laufen in der Huelle und lesen ihre Stroeme aus testdata.
        .env(
            "KALNOR_HULL_RO",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata"),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, wert) in extra_env {
        befehl.env(name, wert);
    }
    let mut kind = befehl.spawn().expect("web starten");

    let stdout = kind.stdout.take().expect("stdout");
    let mut leser = std::io::BufReader::new(stdout);
    let mut zeile = String::new();
    let gelesen = leser.read_line(&mut zeile).expect("URL-Zeile lesen");
    assert!(gelesen > 0, "Server gab keine Anmelde-Adresse aus");
    thread::spawn(move || {
        let mut rest = String::new();
        let _ = leser.read_to_string(&mut rest);
    });
    if let Some(stderr) = kind.stderr.take() {
        thread::spawn(move || {
            let mut leser = std::io::BufReader::new(stderr);
            let mut rest = String::new();
            let _ = leser.read_to_string(&mut rest);
        });
    }

    let zeile = zeile.trim();
    assert!(
        zeile.starts_with("http://kalnor.localhost:"),
        "URL: {zeile}"
    );
    let rest = zeile
        .strip_prefix("http://kalnor.localhost:")
        .expect("Prefix");
    let (port_text, query) = rest.split_once('/').expect("Schraegstrich");
    let port: u16 = port_text.parse().expect("Port");
    let token = query
        .strip_prefix("login?token=")
        .expect("Token-Praefix")
        .to_owned();
    Server { kind, port, token }
}

fn get(server: &Server, pfad: &str) -> HttpResponse {
    agent()
        .get(server.pfad_url(pfad).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .call()
        .expect("GET")
}

fn get_cookie(server: &Server, cookie: &str, pfad: &str) -> HttpResponse {
    agent()
        .get(server.pfad_url(pfad).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie)
        .call()
        .expect("GET mit Cookie")
}

fn post_json(server: &Server, cookie: &str, pfad: &str, koerper: Value) -> HttpResponse {
    let text = serde_json::to_string(&koerper).expect("JSON serialisieren");
    agent()
        .post(server.pfad_url(pfad).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie)
        .header("X-Kalnor", "1")
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .send(text.as_str())
        .expect("POST")
}

fn post_json_ohne_origin(server: &Server, cookie: &str, pfad: &str) -> HttpResponse {
    agent()
        .post(server.pfad_url(pfad).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie)
        .header("X-Kalnor", "1")
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("POST ohne Origin")
}

fn post_json_origin(server: &Server, cookie: &str, pfad: &str, origin: &str) -> HttpResponse {
    agent()
        .post(server.pfad_url(pfad).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie)
        .header("X-Kalnor", "1")
        .header("Origin", origin)
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("POST")
}

fn koerper(mut antwort: HttpResponse) -> String {
    antwort.body_mut().read_to_string().expect("Koerper")
}

fn json_antwort(antwort: HttpResponse) -> Value {
    serde_json::from_str(&koerper(antwort)).expect("JSON")
}

fn anmelden(server: &Server) -> String {
    let antwort = get(server, &format!("/login?token={}", server.token));
    assert_eq!(antwort.status().as_u16(), 303, "Anmeldung muss 303 liefern");
    let cookie = antwort
        .headers()
        .get("set-cookie")
        .expect("Set-Cookie")
        .to_str()
        .expect("Cookie-Text")
        .to_owned();
    let cookie_name = format!("kalnor_session_{}=", server.port);
    assert!(
        cookie.starts_with(&cookie_name),
        "Cookie-Name muss den Hauptserver-Port tragen: {cookie}"
    );
    assert!(cookie.contains("HttpOnly"), "HttpOnly fehlt: {cookie}");
    assert!(
        cookie.contains("SameSite=Strict"),
        "SameSite fehlt: {cookie}"
    );
    assert!(cookie.contains("Path=/"), "Path fehlt: {cookie}");
    assert!(
        cookie.contains("Max-Age=1209600"),
        "Max-Age fehlt oder falsch: {cookie}"
    );
    assert!(!cookie.contains("Secure"), "Secure darf nicht gesetzt sein");
    let location = antwort
        .headers()
        .get("location")
        .expect("Location")
        .to_str()
        .expect("Location-Text");
    assert_eq!(location, "/");
    assert!(!location.contains("token"), "Token in Location");
    cookie
}

fn sitzung_aus_cookie(cookie: &str) -> String {
    cookie
        .split_once('=')
        .expect("Cookie-Praefix")
        .1
        .split(';')
        .next()
        .expect("Sitzung")
        .to_owned()
}

fn audit_pfad(daten: &Path) -> PathBuf {
    daten.join("web").join("audit.jsonl")
}

fn token_pfad(daten: &Path) -> PathBuf {
    daten.join("web").join("token")
}

fn modus(pfad: &Path) -> u32 {
    fs::metadata(pfad).expect("Metadaten").permissions().mode() & 0o777
}

fn zustand_von(server: &Server, cookie: &str, id: &str) -> Option<String> {
    let liste = json_antwort(get_cookie(server, cookie, "/api/runs"));
    liste.as_array()?.iter().find_map(|lauf| {
        if lauf.get("run_id").and_then(Value::as_str) == Some(id) {
            lauf.get("state").and_then(Value::as_str).map(str::to_owned)
        } else {
            None
        }
    })
}

fn warte_auf_zustand(server: &Server, cookie: &str, id: &str, ziele: &[&str]) -> String {
    let ende = Instant::now() + FRIST;
    loop {
        if let Some(zustand) = zustand_von(server, cookie, id)
            && ziele.contains(&zustand.as_str())
        {
            return zustand;
        }
        assert!(Instant::now() < ende, "Lauf {id} erreichte {ziele:?} nicht");
        thread::sleep(Duration::from_millis(100));
    }
}

fn roh_antwort(port: u16, roh: &str) -> (u16, HashMap<String, String>, String) {
    let mut strom = std::net::TcpStream::connect(("127.0.0.1", port)).expect("TCP");
    strom.write_all(roh.as_bytes()).expect("write");
    let mut inhalt = String::new();
    strom.read_to_string(&mut inhalt).expect("read");
    let (kopf_text, koerper) = match inhalt.split_once("\r\n\r\n") {
        Some((kopf, rest)) => (kopf, rest.to_owned()),
        None => (inhalt.as_str(), String::new()),
    };
    let mut zeilen = kopf_text.split("\r\n");
    let status = zeilen
        .next()
        .and_then(|zeile| zeile.split_whitespace().nth(1))
        .and_then(|wert| wert.parse::<u16>().ok())
        .expect("Statuszeile");
    let mut kopf = HashMap::new();
    for zeile in zeilen {
        if zeile.is_empty() {
            break;
        }
        if let Some((name, wert)) = zeile.split_once(':') {
            kopf.insert(name.trim().to_ascii_lowercase(), wert.trim().to_owned());
        }
    }
    (status, kopf, koerper)
}

fn roh_anfrage(port: u16, roh: &str) -> (u16, HashMap<String, String>) {
    let (status, kopf, _) = roh_antwort(port, roh);
    (status, kopf)
}

fn roh_get(
    port: u16,
    host: &str,
    pfad: &str,
    extra: &[(&str, &str)],
) -> (u16, HashMap<String, String>, String) {
    let mut anfrage = format!("GET {pfad} HTTP/1.1\r\nHost: {host}\r\n");
    for (name, wert) in extra {
        anfrage.push_str(&format!("{name}: {wert}\r\n"));
    }
    anfrage.push_str("Connection: close\r\n\r\n");
    roh_antwort(port, &anfrage)
}

fn hat_on_attribute(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index + 2 < bytes.len() {
        // Nur echte Attribute: vor "on" steht Leerraum (nicht "content=").
        let davor_leer = index > 0 && bytes[index - 1].is_ascii_whitespace();
        if davor_leer && bytes[index] == b'o' && bytes[index + 1] == b'n' {
            let mut ende = index + 2;
            while ende < bytes.len() && bytes[ende].is_ascii_lowercase() {
                ende += 1;
            }
            if ende > index + 2 && ende < bytes.len() && bytes[ende] == b'=' {
                return true;
            }
            index += 2;
        } else {
            index += 1;
        }
    }
    false
}

/// Sendet ein POST, ohne die Antwort zu lesen; die Verbindung endet, wenn der Aufrufer den
/// Strom verwirft.
fn roh_post_ohne_antwort(
    port: u16,
    pfad: &str,
    cookie: &str,
    koerper: &str,
) -> std::net::TcpStream {
    let mut strom = std::net::TcpStream::connect(("127.0.0.1", port)).expect("TCP");
    let anfrage = format!(
        "POST {pfad} HTTP/1.1\r\nHost: kalnor.localhost:{port}\r\nCookie: {cookie}\r\n\
         X-Kalnor: 1\r\nOrigin: http://kalnor.localhost:{port}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{koerper}",
        koerper.len()
    );
    strom.write_all(anfrage.as_bytes()).expect("write");
    strom
}

fn laeufe_anzahl(server: &Server, cookie: &str) -> usize {
    let liste = json_antwort(get_cookie(server, cookie, "/api/runs"));
    liste.as_array().map(Vec::len).unwrap_or(0)
}

fn warte_auf_anzahl(server: &Server, cookie: &str, mindestens: usize) {
    let ende = Instant::now() + FRIST;
    loop {
        if laeufe_anzahl(server, cookie) >= mindestens {
            return;
        }
        assert!(
            Instant::now() < ende,
            "Laufliste erreichte {mindestens} nicht"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

fn web_anmeldung(daten: &Path, home: &Path) -> String {
    let ausgabe = gemeinsam::kalnor_befehl()
        .args(["web", "login"])
        .env("KALNOR_DATA", daten)
        .env("HOME", home)
        .env(
            "KALNOR_CONFIG",
            std::path::Path::new(home).join(".config/kalnor"),
        )
        .output()
        .expect("web login ausfuehren");
    assert!(
        ausgabe.status.success(),
        "web login Exit {}: {}",
        ausgabe.status,
        String::from_utf8_lossy(&ausgabe.stderr)
    );
    String::from_utf8(ausgabe.stdout)
        .expect("stdout")
        .trim()
        .to_owned()
}

fn web_anmeldung_ergebnis(daten: &Path, home: &Path) -> (i32, String) {
    let ausgabe = gemeinsam::kalnor_befehl()
        .args(["web", "login"])
        .env("KALNOR_DATA", daten)
        .env("HOME", home)
        .env(
            "KALNOR_CONFIG",
            std::path::Path::new(home).join(".config/kalnor"),
        )
        .output()
        .expect("web login ausfuehren");
    (
        ausgabe.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&ausgabe.stderr).trim().to_owned(),
    )
}

fn skript_schreiben(pfad: &Path, inhalt: &str) {
    fs::write(pfad, inhalt).expect("Skript schreiben");
    let mut rechte = fs::metadata(pfad).expect("Metadaten").permissions();
    rechte.set_mode(0o755);
    fs::set_permissions(pfad, rechte).expect("Skript ausfuehrbar");
}

fn warte_auf_audit(daten: &Path, muster: &str) -> String {
    let pfad = audit_pfad(daten);
    let ende = Instant::now() + FRIST;
    loop {
        if let Ok(inhalt) = fs::read_to_string(&pfad)
            && inhalt.contains(muster)
        {
            return inhalt;
        }
        assert!(Instant::now() < ende, "Audit enthielt {muster} nicht");
        thread::sleep(Duration::from_millis(100));
    }
}

// ---------- Sicherheit ----------

#[path = "web_suites/auth_and_security.rs"]
mod auth_and_security;
#[path = "web_suites/chains.rs"]
mod chains;
#[path = "web_suites/knowledge_and_attachments.rs"]
mod knowledge_and_attachments;
#[path = "web_suites/queues_and_workflow.rs"]
mod queues_and_workflow;
#[path = "web_suites/runs_and_llama.rs"]
mod runs_and_llama;
#[path = "web_suites/terminal_and_preview.rs"]
mod terminal_and_preview;
#[path = "web_suites/ui_and_e2e.rs"]
mod ui_and_e2e;

use chains::{fake_anbieter, kette_text, ketten_server_mit};
use knowledge_and_attachments::{
    allgemein_server, anhang_hochladen, post_status, test_png_mit_meta, wissen_git_repo,
};
use queues_and_workflow::{delete_cookie, folge_testserver};
use runs_and_llama::{
    ALLE_CSS, EINGEBETTETE_CSS, EINGEBETTETE_JS, arbeitskopie_run_anlegen, argumente_zeilen,
    audit_lokal_zeile, audit_zeilen, eintrag_art, lauf_in_zustand, leere_serverliste,
    opaque_markieren, run_started_anhaengen, run_started_mit_mcp, task_submitted_anhaengen,
    warte_auf_kind_ende, zeilen_enthalten_paar,
};
use terminal_and_preview::{antwort_kopf, ergebnis_ereignis};
