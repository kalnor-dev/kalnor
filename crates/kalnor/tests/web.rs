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

#[test]
fn ohne_cookie_antwortet_401() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    for pfad in [
        "/",
        "/api/runs",
        "/api/report",
        "/api/backends",
        "/api/folders",
        "/api/folders/recent",
        "/app.js",
    ] {
        let antwort = get(&server, pfad);
        assert_eq!(antwort.status().as_u16(), 401, "Pfad {pfad}");
    }
    server.stoppen();
}

#[test]
fn falsches_token_401_und_audit() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let antwort = get(&server, "/login?token=falsch");
    assert_eq!(antwort.status().as_u16(), 401);
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("\"action\":\"login\""));
    assert!(audit.contains("\"result\":\"failed\""));
    server.stoppen();
}

#[test]
fn richtiges_token_setzt_cookie_und_redirect_ohne_token() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    assert!(!cookie.is_empty());
    let sitzung = sitzung_aus_cookie(&cookie);
    assert_eq!(sitzung.len(), 64, "Sitzungs-ID muss 32 Byte hex sein");
    server.stoppen();
}

#[test]
fn falscher_host_header_421() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let roh = "GET / HTTP/1.1\r\nHost: boese.example\r\nConnection: close\r\n\r\n".to_string();
    let (status, kopf) = roh_anfrage(server.port, &roh);
    assert_eq!(status, 421);
    assert!(kopf.contains_key("content-security-policy"));
    server.stoppen();
}

#[test]
fn host_varianten_werden_abgelehnt() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let faelle = [
        format!(
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            server.port
        ),
        format!(
            "GET / HTTP/1.1\r\nHost: localhost:{}\r\nConnection: close\r\n\r\n",
            server.port
        ),
        "GET / HTTP/1.1\r\nConnection: close\r\n\r\n".to_string(),
        format!(
            "GET / HTTP/1.1\r\nHost: localhost.:{}\r\nConnection: close\r\n\r\n",
            server.port
        ),
        format!(
            "GET / HTTP/1.1\r\nHost: LOCALHOST:{}\r\nConnection: close\r\n\r\n",
            server.port
        ),
        format!(
            "GET / HTTP/1.1\r\nHost: kalnor.localhost:{}\r\nConnection: close\r\n\r\n",
            server.port.wrapping_add(1)
        ),
        format!(
            "GET / HTTP/1.1\r\nHost: [::1]:{}\r\nConnection: close\r\n\r\n",
            server.port
        ),
    ];
    for roh in faelle {
        let (status, kopf) = roh_anfrage(server.port, &roh);
        assert_eq!(status, 421, "Host-Fall: {roh}");
        let csp = kopf.get("content-security-policy").map(String::as_str);
        assert!(
            csp.is_some_and(|wert| wert.starts_with(CSP_HAUPT_BASIS)),
            "CSP-Basis bei Host-Fall {roh}"
        );
        assert!(
            csp.is_some_and(|wert| wert.contains("frame-src http://*.preview.localhost:")),
            "frame-src bei Host-Fall {roh}"
        );
        assert_eq!(
            kopf.get("cross-origin-resource-policy").map(String::as_str),
            Some("same-origin")
        );
    }
    server.stoppen();
}

#[test]
fn post_ohne_x_kalnor_403() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = agent()
        .post(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("POST");
    assert_eq!(antwort.status().as_u16(), 403);
    server.stoppen();
}

#[test]
fn post_mit_fremdem_origin_403() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json_origin(&server, &cookie, "/api/runs", "http://boese.example");
    assert_eq!(antwort.status().as_u16(), 403);
    server.stoppen();
}

#[test]
fn origin_varianten_werden_abgelehnt() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let ohne = post_json_ohne_origin(&server, &cookie, "/api/runs");
    assert_eq!(ohne.status().as_u16(), 403, "fehlender Origin");

    for origin in [
        "null".to_string(),
        format!("http://127.0.0.1:{}", server.port.wrapping_add(1)),
        format!("http://localhost:{}", server.port.wrapping_add(1)),
    ] {
        let antwort = post_json_origin(&server, &cookie, "/api/runs", &origin);
        assert_eq!(antwort.status().as_u16(), 403, "Origin {origin}");
    }
    server.stoppen();
}

#[test]
fn get_routen_aendern_nichts() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let erste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let zweite = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    assert_eq!(erste, zweite, "GET /api/runs muss idempotent sein");
    assert!(
        !daten.join("ledger.sqlite").exists(),
        "GET darf kein Ledger anlegen"
    );
    for pfad in [
        "/api/backends",
        "/api/folders",
        "/api/folders/recent",
        "/api/settings",
        "/api/settings?refresh=1",
        "/api/settings/hardware",
        "/api/settings/hardware?gpu=1&refresh=1",
    ] {
        let antwort = get_cookie(&server, &cookie, pfad);
        assert_eq!(antwort.status().as_u16(), 200, "GET {pfad}");
    }
    assert!(
        !daten.join("ledger.sqlite").exists(),
        "neue GET-Routen duerfen kein Ledger anlegen"
    );

    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(!audit.contains("\"action\":\"started_at\""));
    assert!(!audit.contains("\"action\":\"cancel\""));
    server.stoppen();
}

#[test]
fn head_put_options_aendern_nichts() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let vorher = json_antwort(get_cookie(&server, &cookie, "/api/runs"));

    let head = agent()
        .head(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .call()
        .expect("HEAD");
    assert_ne!(head.status().as_u16(), 0);

    for methode in ["PUT", "OPTIONS"] {
        let roh = format!(
            "{methode} /api/runs HTTP/1.1\r\nHost: kalnor.localhost:{}\r\nCookie: {}\r\nConnection: close\r\n\r\n",
            server.port, cookie
        );
        let (status, _kopf) = roh_anfrage(server.port, &roh);
        let _ = status;
    }

    let nachher = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    assert_eq!(vorher, nachher, "HEAD/PUT/OPTIONS duerfen nichts aendern");
    assert!(!daten.join("ledger.sqlite").exists(), "kein Ledger anlegen");
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(!audit.contains("\"action\":\"started_at\""));
    assert!(!audit.contains("\"action\":\"cancel\""));
    server.stoppen();
}

#[test]
fn sicherheitsheader_auf_antworten() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let faelle: Vec<(u16, HttpResponse)> = vec![
        (200, get_cookie(&server, &cookie, "/")),
        (401, get(&server, "/")),
        (
            403,
            agent()
                .post(server.pfad_url("/api/runs").as_str())
                .header("Host", &format!("kalnor.localhost:{}", server.port))
                .header("Cookie", cookie.as_str())
                .header("Origin", server.origin().as_str())
                .header("Content-Type", "application/json")
                .send("{}")
                .expect("POST"),
        ),
        (404, get_cookie(&server, &cookie, "/api/gibt-es-nicht")),
    ];
    for (erwartet, antwort) in faelle {
        assert_eq!(antwort.status().as_u16(), erwartet);
        let kopf = antwort.headers();
        let csp = kopf
            .get("content-security-policy")
            .and_then(|wert| wert.to_str().ok());
        assert!(csp.is_some(), "CSP fehlt bei {erwartet}");
        assert!(
            csp.is_some_and(|wert| wert.starts_with(CSP_HAUPT_BASIS)),
            "CSP-Basis bei {erwartet}"
        );
        assert!(
            csp.is_some_and(|wert| wert.contains("frame-src http://*.preview.localhost:")),
            "frame-src bei {erwartet}"
        );
        assert_eq!(
            kopf.get("cross-origin-resource-policy")
                .and_then(|wert| wert.to_str().ok()),
            Some("same-origin"),
            "CORP bei {erwartet}"
        );
        assert_eq!(
            kopf.get("x-content-type-options")
                .and_then(|wert| wert.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            kopf.get("referrer-policy")
                .and_then(|wert| wert.to_str().ok()),
            Some("no-referrer")
        );
        assert_eq!(
            kopf.get("cache-control")
                .and_then(|wert| wert.to_str().ok()),
            Some("no-store")
        );
    }

    let roh = "GET / HTTP/1.1\r\nHost: boese.example\r\nConnection: close\r\n\r\n".to_string();
    let (status, kopf) = roh_anfrage(server.port, &roh);
    assert_eq!(status, 421);
    let csp = kopf.get("content-security-policy").map(String::as_str);
    assert!(csp.is_some_and(|wert| wert.starts_with(CSP_HAUPT_BASIS)));
    assert!(csp.is_some_and(|wert| wert.contains("frame-src http://*.preview.localhost:")));
    assert_eq!(
        kopf.get("cross-origin-resource-policy").map(String::as_str),
        Some("same-origin")
    );
    server.stoppen();
}

#[test]
fn keine_access_control_header() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = get_cookie(&server, &cookie, "/");
    assert!(
        antwort
            .headers()
            .get("access-control-allow-origin")
            .is_none()
    );
    assert!(
        antwort
            .headers()
            .get("access-control-allow-methods")
            .is_none()
    );
    server.stoppen();
}

#[test]
fn bind_adresse_und_token_datei() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    assert!(server.pfad_url("/").starts_with("http://127.0.0.1:"));
    assert_eq!(modus(&daten.join("web")), 0o700, "web-Verzeichnis 0700");
    assert_eq!(modus(&token_pfad(&daten)), 0o600, "Token 0600");
    server.stoppen();
    assert!(!token_pfad(&daten).exists(), "Token nach SIGTERM geloescht");
}

#[test]
fn token_ist_nur_einmal_gueltig() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    assert!(!cookie.is_empty());
    assert!(
        !token_pfad(&daten).exists(),
        "Token-Datei nach Anmeldung geloescht"
    );

    let zweite = get(&server, &format!("/login?token={}", server.token));
    assert_eq!(zweite.status().as_u16(), 401);
    server.stoppen();
}

#[test]
fn abmelden_beendet_die_sitzung() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let antwort = agent()
        .post(server.pfad_url("/logout").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .header("X-Kalnor", "1")
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("POST /logout");
    assert_eq!(antwort.status().as_u16(), 200);

    let danach = get_cookie(&server, &cookie, "/api/runs");
    assert_eq!(danach.status().as_u16(), 401);
    server.stoppen();
}

#[test]
fn token_und_sitzung_nicht_in_antworten_oder_audit() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let sitzung = sitzung_aus_cookie(&cookie);

    let antworten = [
        koerper(get_cookie(&server, &cookie, "/")),
        koerper(get_cookie(&server, &cookie, "/api/runs")),
        koerper(get_cookie(&server, &cookie, "/api/report")),
        koerper(get_cookie(&server, &cookie, "/api/backends")),
        koerper(get(&server, "/login?token=falsch")),
    ];
    for inhalt in antworten {
        assert!(!inhalt.contains(&server.token), "Token in Antwort");
        assert!(!inhalt.contains(&sitzung), "Sitzung in Antwort");
    }

    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(!audit.contains(&server.token), "Token im Audit");
    assert!(!audit.contains(&sitzung), "Sitzung im Audit");
    server.stoppen();
}

// ---------- Eingaben ----------

#[test]
fn backends_liefern_modelle_aus_den_festgelegten_quellen() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let codex = home.join(".codex");
    fs::create_dir_all(&codex).expect("Codex-Verzeichnis");
    fs::write(
        codex.join("models_cache.json"),
        serde_json::json!({
            "models": [
                {"slug":"gpt-erst","display_name":"GPT Erst","description":"Erstes Modell","visibility":"list"},
                {"slug":"gpt-versteckt","display_name":"GPT Versteckt","description":"Unsichtbar","visibility":"hidden"},
                {"slug":"gpt-zweit","display_name":"GPT Zweit","description":"Zweites Modell","visibility":"list"}
            ]
        })
        .to_string(),
    )
    .expect("Codex-Modelle");
    fs::write(codex.join("config.toml"), "model = \"gpt-zweit\"\n").expect("Codex-Konfiguration");
    fs::write(codex.join("auth.json"), "GEHEIM-NICHT-LESEN").expect("Schein-Auth");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/backends"));
    assert!(!liste.to_string().contains("GEHEIM-NICHT-LESEN"));
    let eintraege = liste.as_array().expect("Backend-Liste");
    let backend = |name: &str| {
        eintraege
            .iter()
            .find(|eintrag| eintrag["backend"] == name)
            .expect("Backend")
    };

    let claude = backend("claude");
    let claude_modelle = claude["models"].as_array().expect("Claude-Modelle");
    assert_eq!(claude_modelle.len(), 4);
    assert_eq!(
        claude_modelle
            .iter()
            .filter(|modell| modell["default"] == true)
            .count(),
        1
    );
    assert!(
        claude_modelle
            .iter()
            .any(|modell| { modell["id"] == "claude-haiku-5-5" && modell["default"] == true })
    );
    assert_eq!(claude["provider"], "Anthropic (Abo)");
    assert!(
        claude["class_text"]
            .as_str()
            .expect("Klassentext")
            .contains("Anthropic")
    );
    assert_eq!(
        claude["access"]["levels"],
        serde_json::json!(["none", "read", "write", "exec"])
    );
    assert_eq!(claude["access"]["default"], serde_json::json!("read"));
    assert_eq!(
        claude["access"]["tools"]["read"],
        serde_json::json!(["Read", "Grep", "Glob", "LS"])
    );
    assert_eq!(
        claude["access"]["tools"]["write"],
        serde_json::json!(["Read", "Grep", "Glob", "LS", "Edit", "Write"])
    );
    assert_eq!(claude["access"]["tools"]["none"], serde_json::json!([]));
    assert_eq!(
        claude["access"]["tools"]["exec"],
        serde_json::json!(["Read", "Grep", "Glob", "LS", "Edit", "Write", "Bash"])
    );
    assert_eq!(claude["access"]["blocked"], serde_json::json!({}));
    assert_eq!(claude["access"]["direct"], serde_json::json!(false));

    let codex_modelle = backend("codex")["models"]
        .as_array()
        .expect("Codex-Modelle")
        .clone();
    let codex_ids: Vec<&str> = codex_modelle
        .iter()
        .map(|modell| modell["id"].as_str().expect("Codex-ID"))
        .collect();
    assert_eq!(codex_ids, vec!["gpt-erst", "gpt-zweit"]);
    assert_eq!(codex_modelle[0]["name"], "GPT Erst");
    assert_eq!(codex_modelle[0]["description"], "Erstes Modell");
    assert!(!codex_modelle[0]["default"].as_bool().expect("Standard"));
    assert!(codex_modelle[1]["default"].as_bool().expect("Standard"));
    assert_eq!(
        backend("codex")["access"]["levels"],
        serde_json::json!(["none", "read", "write", "exec"])
    );
    assert_eq!(
        backend("codex")["access"]["direct"],
        serde_json::json!(false)
    );
    assert_eq!(
        backend("codex")["access"]["tools"]["none"],
        serde_json::json!([])
    );
    assert_eq!(
        backend("codex")["access"]["tools"]["read"],
        serde_json::json!(["Shell (read-only)"])
    );
    assert_eq!(
        backend("codex")["access"]["tools"]["write"],
        serde_json::json!(["Shell (workcopy, no network)"])
    );
    assert_eq!(
        backend("codex")["access"]["tools"]["exec"],
        serde_json::json!(["Shell (workcopy, no network)"])
    );
    assert_eq!(
        backend("codex")["access"]["commands_network"]["exec"],
        serde_json::json!(false)
    );

    let preise = preise_laden(include_str!("../../../config/prices.v3.json")).expect("Preise");
    for name in ["deepseek", "kimi"] {
        let modelle = backend(name)["models"].as_array().expect("Preismodelle");
        let erwartet = preise
            .eintraege
            .iter()
            .filter(|eintrag| eintrag.provider == name)
            .count();
        assert_eq!(modelle.len(), erwartet, "Modelle fuer {name}");
        assert_eq!(
            modelle
                .iter()
                .filter(|modell| modell["default"] == true)
                .count(),
            1
        );
        assert!(modelle.iter().all(|modell| {
            modell["description"]
                .as_str()
                .is_some_and(|text| text.contains("USD") && text.contains("1 Mio. Tokens"))
        }));
        assert_eq!(
            backend(name)["access"]["levels"],
            serde_json::json!(["none", "read", "write", "exec"])
        );
        assert_eq!(backend(name)["access"]["direct"], serde_json::json!(false));
        assert_eq!(backend(name)["access"]["blocked"], serde_json::json!({}));
    }
    for name in ["deepseek", "kimi", "local"] {
        assert_eq!(
            backend(name)["access"]["levels"],
            serde_json::json!(["none", "read", "write", "exec"])
        );
        assert_eq!(backend(name)["access"]["direct"], serde_json::json!(false));
        assert_eq!(backend(name)["access"]["blocked"], serde_json::json!({}));
    }
    server.stoppen();
}

#[test]
fn zugriff_modell_und_unbekannte_felder_werden_geprueft() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let argumente = home.join("argumente.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);

    let keiner = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","access":"none"}),
    );
    assert_eq!(keiner.status().as_u16(), 202);
    let argumente_text = fs::read_to_string(&argumente).expect("Argumente keiner");
    let zeilen: Vec<&str> = argumente_text.lines().collect();
    assert!(!zeilen.contains(&"--tools"));
    assert!(!zeilen.contains(&"--allow"));
    assert!(
        zeilen
            .windows(2)
            .any(|paar| { paar[0] == "--access" && paar[1] == "none" })
    );
    assert!(
        zeilen
            .windows(2)
            .any(|paar| { paar[0] == "--class" && paar[1] == "subscription" })
    );

    let lesen = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","access":"read","model":"claude-haiku-5-5"}),
    );
    assert_eq!(lesen.status().as_u16(), 202);
    let argumente_text = fs::read_to_string(&argumente).expect("Argumente lesen");
    let zeilen: Vec<&str> = argumente_text.lines().collect();
    assert!(
        zeilen
            .windows(2)
            .any(|paar| { paar[0] == "--access" && paar[1] == "read" })
    );
    // Die Projektion der Stufe auf Werkzeuge macht `run`, nicht der Web-Server.
    assert!(!zeilen.contains(&"--tools"));
    assert!(!zeilen.contains(&"--allow"));

    // Alle Stufen gehen fuer alle Backends.
    for backend in ["claude", "codex", "deepseek", "kimi", "local"] {
        for stufe in ["none", "read", "write", "exec"] {
            let antwort = post_json(
                &server,
                &cookie,
                "/api/runs",
                serde_json::json!({"backend":backend,"cwd":cwd,"prompt":"test","access":stufe}),
            );
            assert_eq!(antwort.status().as_u16(), 202, "{backend} {stufe}");
            let text = fs::read_to_string(&argumente).expect("Argumente");
            let zeilen: Vec<&str> = text.lines().collect();
            assert!(
                zeilen
                    .windows(2)
                    .any(|paar| { paar[0] == "--access" && paar[1] == stufe }),
                "{backend} {stufe}: {zeilen:?}"
            );
        }
    }

    let ungueltig = [
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","access":"unknown"}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","access":"none","mcp":["x"]}),
        serde_json::json!({"backend":"codex","cwd":cwd,"prompt":"test","access":"none","skills":"all"}),
        // read ist eine Schreibobergrenze: schreibende MCP-Werkzeuge gehen nur mit write oder exec.
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","access":"read","mcp":["x"],"mcp_write":["x"]}),
        serde_json::json!({"backend":"deepseek","cwd":cwd,"prompt":"test","access":"none","mcp":["x"],"mcp_write":["x"]}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","model":"nicht-in-der-liste"}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","tools":"Read"}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","class":"subscription"}),
        // Effort: nur die Stufen, die das Backend abbildet.
        serde_json::json!({"backend":"deepseek","cwd":cwd,"prompt":"test","effort":"low"}),
        serde_json::json!({"backend":"codex","cwd":cwd,"prompt":"test","effort":"max"}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","effort":"ultra"}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","reasoning":"low"}),
    ];
    for formular in ungueltig {
        let antwort = post_json(&server, &cookie, "/api/runs", formular);
        assert_eq!(antwort.status().as_u16(), 400);
    }
    server.stoppen();
}

#[test]
fn eingaben_werden_serverseitig_abgelehnt() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let ausserhalb = std::env::temp_dir();
    let nicht_existent = home.join("gibt-es-nicht");
    let mit_punkten = format!("{}/../cwd", cwd.display());
    let faelle = vec![
        serde_json::json!({"backend":"claude","cwd": ausserhalb.to_string_lossy(),"prompt":"hallo"}),
        serde_json::json!({"backend":"claude","cwd": home.to_string_lossy(),"prompt":"hallo"}),
        serde_json::json!({"backend":"claude","cwd": nicht_existent.to_string_lossy(),"prompt":"hallo"}),
        serde_json::json!({"backend":"claude","cwd": mit_punkten,"prompt":"hallo"}),
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"-hallo"}),
        serde_json::json!({"backend":"gpt","cwd": cwd.to_string_lossy(),"prompt":"hallo"}),
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"hallo","model":"-foo"}),
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"hallo","timeout_s":0}),
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"hallo","timeout_s":86401}),
    ];
    for formular in faelle {
        let antwort = post_json(&server, &cookie, "/api/runs", formular);
        assert_eq!(antwort.status().as_u16(), 400);
    }
    server.stoppen();
}

#[test]
fn cwd_symlinks_dot_verzeichnisse_und_daten_werden_abgelehnt() {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let home = verzeichnis.path().join("home");
    let projekt = home.join("projekt");
    let daten = projekt.join("daten");
    let cwd = home.join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    fs::create_dir_all(&projekt).expect("projekt");

    let aussen = verzeichnis.path().join("aussen");
    fs::create_dir_all(&aussen).expect("aussen");
    fs::create_dir_all(home.join(".ssh")).expect(".ssh");
    std::os::unix::fs::symlink(&home, home.join("link-nach-home")).expect("Symlink home");
    std::os::unix::fs::symlink(&aussen, home.join("link-nach-aussen")).expect("Symlink aussen");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let faelle = [
        home.join("link-nach-home").to_string_lossy().into_owned(),
        home.join("link-nach-aussen").to_string_lossy().into_owned(),
        home.join(".ssh").to_string_lossy().into_owned(),
        daten.to_string_lossy().into_owned(),
        // Der Datenordner liegt IN diesem Ordner: kein Grund zur Ablehnung mehr (ausgeblendet),
        // aber der Ordner im Datenordner bleibt abgelehnt.
        daten.join("projekt").to_string_lossy().into_owned(),
    ];
    fs::create_dir_all(daten.join("projekt")).expect("Ordner im Datenordner");
    for cwd_wert in faelle {
        let antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend":"claude","cwd": cwd_wert,"prompt":"hallo"}),
        );
        assert_eq!(antwort.status().as_u16(), 400, "cwd {cwd_wert}");
    }
    server.stoppen();
}

#[test]
fn cwd_mit_geschuetztem_pfad_wird_mit_grund_abgelehnt() {
    // Ein Ordner IN der Konfiguration scheitert sonst erst in `kalnor run` und der Dialog
    // zeigte nur "Start fehlgeschlagen". Ein Ordner, der sie nur ENTHAELT, geht: die Huelle
    // blendet sie aus.
    let (verzeichnis, daten, _cwd, home) = neues_umfeld();
    let werk = home.join("werk");
    let konfig = werk.join("konfig");
    fs::create_dir_all(konfig.join("unter")).expect("konfig");
    let konfig_text = konfig.to_string_lossy().into_owned();
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_CONFIG", konfig_text.as_str()),
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);
    // Elternordner: erlaubt.
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": werk.to_string_lossy(),"prompt":"hallo"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    // Die Konfiguration selbst und Ordner darin: abgelehnt, mit Grund.
    for ziel in [konfig.clone(), konfig.join("unter")] {
        let mut antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend":"claude","cwd": ziel.to_string_lossy(),"prompt":"hallo"}),
        );
        assert_eq!(antwort.status().as_u16(), 400, "{}", ziel.display());
        let text = antwort.body_mut().read_to_string().expect("Koerper");
        assert!(text.contains("protected data"), "{text}");
        assert!(
            text.contains("cwd"),
            "das Feld cwd wird im Dialog markiert: {text}"
        );
    }
    drop(verzeichnis);
    server.stoppen();
}

#[test]
fn verzeichnisse_filtern_markieren_und_pruefen_die_auswahl() {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let home = verzeichnis.path().join("home");
    let projekt = home.join("Projekt");
    let ziel = home.join("target");
    let daten = home.join("daten");
    let aussen = verzeichnis.path().join("aussen");
    fs::create_dir_all(projekt.join(".git")).expect("Projekt und Git");
    fs::create_dir_all(&ziel).expect("Symlink-Ziel");
    fs::create_dir_all(home.join(".privat")).expect("Punkt-Ordner");
    fs::create_dir_all(&aussen).expect("Aussen");
    fs::write(home.join("datei.txt"), "keine Auswahl").expect("Datei");
    std::os::unix::fs::symlink(&ziel, home.join("verlinkt")).expect("Symlink innen");
    std::os::unix::fs::symlink(&aussen, home.join("nach-aussen")).expect("Symlink aussen");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = json_antwort(get_cookie(&server, &cookie, "/api/folders"));
    assert_eq!(antwort["display"], "~");
    assert_eq!(antwort["parent"], Value::Null);
    assert_eq!(antwort["selectable"], false);
    assert!(
        antwort["reason"].as_str().is_some_and(|r| !r.is_empty()),
        "{antwort:?}"
    );
    assert_eq!(antwort["truncated"], false);
    let eintraege = antwort["entries"].as_array().expect("Eintraege");
    let namen: Vec<&str> = eintraege
        .iter()
        .map(|eintrag| eintrag["name"].as_str().expect("Name"))
        .collect();
    assert!(namen.contains(&"Projekt"));
    assert!(namen.contains(&"target"));
    assert!(namen.contains(&"verlinkt"));
    assert!(!namen.contains(&".privat"));
    assert!(!namen.contains(&"daten"));
    assert!(!namen.contains(&"nach-aussen"));
    assert!(!namen.contains(&"datei.txt"));
    let sortiert = {
        let mut namen_sortiert = namen.clone();
        namen_sortiert.sort_by_key(|name| name.to_lowercase());
        namen_sortiert == namen
    };
    assert!(sortiert, "Eintraege nicht alphabetisch: {namen:?}");
    let projekt_eintrag = eintraege
        .iter()
        .find(|eintrag| eintrag["name"] == "Projekt")
        .expect("Projekt-Eintrag");
    assert_eq!(projekt_eintrag["git"], true);
    let verlinkt = eintraege
        .iter()
        .find(|eintrag| eintrag["name"] == "verlinkt")
        .expect("Symlink-Eintrag");
    assert_eq!(verlinkt["path"], serde_json::json!(ziel.to_string_lossy()));

    let projekt_url = format!("/api/folders?path={}", projekt.display());
    let projekt_antwort = json_antwort(get_cookie(&server, &cookie, &projekt_url));
    assert_eq!(projekt_antwort["display"], "~/Projekt");
    assert_eq!(
        projekt_antwort["parent"],
        serde_json::json!(home.to_string_lossy())
    );
    assert_eq!(projekt_antwort["selectable"], true);
    assert_eq!(projekt_antwort["reason"], Value::Null);

    let datei = home.join("datei.txt");
    let mit_parent = format!("{}/Projekt/../Projekt", home.display());
    for pfad in [
        aussen.to_string_lossy().into_owned(),
        home.join(".privat").to_string_lossy().into_owned(),
        home.join("fehlt").to_string_lossy().into_owned(),
        daten.to_string_lossy().into_owned(),
        datei.to_string_lossy().into_owned(),
        mit_parent,
    ] {
        let url = format!("/api/folders?path={pfad}");
        let antwort = get_cookie(&server, &cookie, &url);
        assert_eq!(antwort.status().as_u16(), 400, "Pfad {pfad}");
        assert_eq!(json_antwort(antwort)["error"], "Invalid directory");
    }
    server.stoppen();
}

#[test]
fn verzeichnisse_schneiden_bei_tausend_eintraegen_ab() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let viele = home.join("viele");
    fs::create_dir_all(&viele).expect("Viele");
    for index in 0..1001 {
        fs::create_dir(viele.join(format!("ordner-{index:04}"))).expect("Ordner");
    }
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/folders?path={}", viele.display()),
    ));
    assert_eq!(
        antwort["entries"].as_array().expect("Eintraege").len(),
        1000
    );
    assert_eq!(antwort["truncated"], true);
    server.stoppen();
}

/// Echtes HTTP mit einem isolierten Offline-Decoder. Ablehnungen dürfen weder den Decoder
/// ausführen noch Läufe erzeugen. Das Audit darf den erkannten Satz nicht enthalten.
#[test]
fn sprache_als_entwurf_prueft_sitzung_format_und_groessen() {
    let (temp, daten, _, home) = neues_umfeld();
    let modell = temp.path().join("modell.bin");
    fs::write(&modell, b"synthetisch").unwrap();
    let bin = temp.path().join("diktat");
    fs::write(
        &bin,
        r#"#!/usr/bin/python3
import pathlib, sys
pathlib.Path(sys.argv[sys.argv.index("-m") + 1]).with_suffix(".start").touch()
assert "-otxt" in sys.argv and sys.argv[sys.argv.index("-of") + 1] == "-"
samples = sys.stdin.buffer.read()
assert samples[:4] == b"RIFF" and len(samples) == 44 + 1920000
print("Sieben Kreidestifte")
"#,
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WHISPER_BIN", bin.to_str().unwrap()),
            ("KALNOR_WHISPER_MODEL", modell.to_str().unwrap()),
        ],
    );
    let cookie = anmelden(&server);
    let route = "/api/speech/transcribe";
    let senden = |cookie: &str, origin: &str, typ: &str, audio: &[u8]| {
        agent()
            .post(server.pfad_url(route))
            .header("Host", format!("kalnor.localhost:{}", server.port))
            .header("Cookie", cookie)
            .header("Origin", origin)
            .header("X-Kalnor", "1")
            .header("Content-Type", typ)
            .send(audio)
            .unwrap()
    };
    let origin = server.origin();
    let wav = kalnor::sprache::wav_aus_pcm(&[1, 2]).unwrap();
    for (cookie, ort, typ, bytes, status) in [
        ("", origin.as_str(), "audio/wav", wav.as_slice(), 401),
        (
            cookie.as_str(),
            "http://example.invalid",
            "audio/wav",
            wav.as_slice(),
            403,
        ),
        (
            &cookie,
            &origin,
            "application/json",
            br#"{"path":"/synthetisch"}"#.as_slice(),
            415,
        ),
        (
            &cookie,
            &origin,
            "audio/wav",
            b"/synthetisch".as_slice(),
            400,
        ),
    ] {
        let antwort = senden(cookie, ort, typ, bytes);
        assert_eq!(antwort.status().as_u16(), status);
        assert!(json_antwort(antwort)["error"].is_string());
    }
    let zu_lang = format!(
        "POST {route} HTTP/1.1\r\nHost: kalnor.localhost:{}\r\nCookie: {cookie}\r\nOrigin: {origin}\r\nX-Kalnor: 1\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        server.port,
        kalnor::sprache::MAX_WAV_BYTES + 1
    );
    assert_eq!(roh_anfrage(server.port, &zu_lang).0, 413);
    assert!(!modell.with_extension("start").exists());

    let max = kalnor::sprache::wav_aus_pcm(&vec![1; kalnor::sprache::MAX_PCM_BYTES]).unwrap();
    let antwort = senden(&cookie, &origin, "audio/wav", &max);
    assert_eq!(antwort.status().as_u16(), 200);
    assert_eq!(
        json_antwort(antwort),
        serde_json::json!({"text":"Sieben Kreidestifte"})
    );
    assert!(modell.with_extension("start").is_file());
    fs::remove_file(&modell).unwrap();
    let fehlt = senden(&cookie, &origin, "audio/wav", &wav);
    assert_eq!(fehlt.status().as_u16(), 503);
    assert!(!koerper(fehlt).contains(temp.path().to_str().unwrap()));
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, "/api/runs")),
        serde_json::json!([])
    );
    let audit = fs::read_to_string(audit_pfad(&daten)).unwrap();
    assert!(audit.contains("speech_transcribe"));
    assert!(!audit.contains("Sieben Kreidestifte"));
}

#[test]
fn request_body_ueber_64_kib_wird_abgelehnt() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let prompt = "x".repeat(70_000);
    let koerper_text = serde_json::json!({
        "backend": "claude",
        "cwd": cwd.to_string_lossy(),
        "prompt": prompt
    })
    .to_string();
    assert!(koerper_text.len() > 64 * 1024);
    let antwort = agent()
        .post(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .header("X-Kalnor", "1")
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .send(koerper_text.as_str())
        .expect("POST gross");
    assert_eq!(antwort.status().as_u16(), 413);
    server.stoppen();
}

#[test]
fn ungueltige_lauf_id_ergibt_400() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let detail = get_cookie(&server, &cookie, "/api/runs/ungueltig");
    assert_eq!(detail.status().as_u16(), 400, "GET Detail");

    let abbrechen = post_json(
        &server,
        &cookie,
        "/api/runs/ungueltig/cancel",
        serde_json::json!({}),
    );
    assert_eq!(abbrechen.status().as_u16(), 400, "POST abbrechen");
    server.stoppen();
}

/// `GET /api/runs/{id}/bilder/{n}`: nur mit Anmeldung, nur Nummern 1 bis 20 ohne Zusaetze, der
/// Content-Type folgt dem Inhalt der Datei (nie dem Namen), `nosniff` und CSP stehen dran; ein
/// Symlink, eine Datei ohne Bildinhalt und ein fehlendes Bild sind 404, eine ungueltige Lauf-ID 400.
#[test]
fn bildroute_liefert_nur_angemeldet_und_nur_gueltige_nummern() {
    use std::os::unix::fs::PermissionsExt;
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let run = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let ordner = daten.join("bilder").join(run);
    fs::create_dir_all(&ordner).expect("Ordner");
    fs::set_permissions(&ordner, fs::Permissions::from_mode(0o700)).expect("0700");
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(b"inhalt");
    fs::write(ordner.join("1.png"), &png).expect("Bild 1");
    // Name sagt png, Inhalt ist HTML: wird nie als Bild geliefert.
    fs::write(
        ordner.join("2.png"),
        "<html><script>alert(1)</script></html>",
    )
    .expect("Bild 2");
    // JPEG unter der Endung jpg: der Typ kommt aus dem Inhalt.
    fs::write(ordner.join("4.jpg"), b"\xff\xd8\xff\xe0jpeg").expect("Bild 4");
    let fremd = daten.join("fremd.png");
    fs::write(&fremd, &png).expect("fremd");
    std::os::unix::fs::symlink(&fremd, ordner.join("3.png")).expect("Symlink");
    let mut server = server_starten(&daten, &home, &[]);
    let pfad = |n: &str| format!("/api/runs/{run}/bilder/{n}");

    // Ohne Anmeldung nichts, auch nicht fuer eine vorhandene Datei.
    assert_eq!(get(&server, &pfad("1")).status().as_u16(), 401);

    let cookie = anmelden(&server);
    let mut antwort = get_cookie(&server, &cookie, &pfad("1"));
    assert_eq!(antwort.status().as_u16(), 200);
    let kopf = antwort.headers().clone();
    assert_eq!(kopf["content-type"], "image/png");
    assert_eq!(kopf["x-content-type-options"], "nosniff");
    assert_eq!(kopf["cache-control"], "no-store");
    assert!(
        kopf["content-security-policy"]
            .to_str()
            .expect("CSP")
            .contains("img-src 'self'")
    );
    assert_eq!(
        antwort.body_mut().read_to_vec().expect("Koerper"),
        png,
        "Bytes unveraendert"
    );
    let jpeg = get_cookie(&server, &cookie, &pfad("4"));
    assert_eq!(jpeg.status().as_u16(), 200);
    assert_eq!(jpeg.headers()["content-type"], "image/jpeg");

    // Kein Bildinhalt, Symlink, fehlend, Nummern ausserhalb und mit Zusaetzen: 404.
    for n in [
        "2", "3", "5", "0", "21", "01", "1.png", "-1", "%2e%2e", "..%2f1", "abc", "1%2f", "100",
    ] {
        let a = get_cookie(&server, &cookie, &pfad(n));
        assert_eq!(a.status().as_u16(), 404, "Nummer {n}");
        assert_ne!(
            a.headers()
                .get("content-type")
                .and_then(|w| w.to_str().ok()),
            Some("image/png"),
            "Nummer {n}"
        );
    }
    // Lauf-ID ungueltig: 400; fremder Lauf ohne Bilder: 404.
    let a = get_cookie(&server, &cookie, "/api/runs/ungueltig/bilder/1");
    assert_eq!(a.status().as_u16(), 400);
    let a = get_cookie(
        &server,
        &cookie,
        "/api/runs/run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/bilder/1",
    );
    assert_eq!(a.status().as_u16(), 404);
    // Nur lesend: POST auf die Route aendert nichts (405).
    let a = post_json(&server, &cookie, &pfad("1"), serde_json::json!({}));
    assert_eq!(a.status().as_u16(), 405);
    server.stoppen();
}

/// Sucht eine Datei namens `name` unterhalb von `ort` (Arbeitskopien im Datenordner).
fn suche_datei(ort: &Path, name: &str) -> Option<PathBuf> {
    for eintrag in fs::read_dir(ort).ok()?.flatten() {
        let pfad = eintrag.path();
        let art = eintrag.file_type().ok()?;
        if art.is_dir() {
            if let Some(f) = suche_datei(&pfad, name) {
                return Some(f);
            }
        } else if art.is_file() && pfad.file_name().is_some_and(|n| n == name) {
            return Some(pfad);
        }
    }
    None
}

#[test]
fn shell_metazeichen_kommen_woertlich_an() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let skript = home.join("fakeclaude-echo.sh");
    fs::write(
        &skript,
        // Die Huelle schreibt nie ins Projekt: `argv.txt` landet in der Arbeitskopie.
        "#!/bin/sh\nprintf '%s\\0' \"$@\" > argv.txt\n",
    )
    .expect("Skript schreiben");
    let mut rechte = fs::metadata(&skript)
        .expect("Skript-Metadaten")
        .permissions();
    rechte.set_mode(0o755);
    fs::set_permissions(&skript, rechte).expect("Skript ausfuehrbar");

    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_CLAUDE_BIN", skript.to_str().expect("Skript-Pfad"))],
    );
    let cookie = anmelden(&server);

    for prompt in ["; rm -rf ~", "$(id)"] {
        while let Some(alt) = suche_datei(&daten, "argv.txt") {
            let _ = fs::remove_file(alt);
        }
        let antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt": prompt,"access":"write"}),
        );
        assert_eq!(antwort.status().as_u16(), 202, "Prompt {prompt}");

        let ende = Instant::now() + FRIST;
        let ziel = loop {
            if let Some(ziel) = suche_datei(&daten, "argv.txt") {
                break ziel;
            }
            assert!(Instant::now() < ende, "argv.txt fehlt fuer {prompt}");
            thread::sleep(Duration::from_millis(50));
        };
        thread::sleep(Duration::from_millis(100));
        let inhalt = fs::read(&ziel).expect("argv.txt lesen");
        let eintraege: Vec<String> = inhalt
            .split(|byte| *byte == 0)
            .filter(|teil| !teil.is_empty())
            .map(|teil| String::from_utf8_lossy(teil).into_owned())
            .collect();
        assert!(
            eintraege.contains(&prompt.to_owned()),
            "Prompt {prompt} nicht woertlich in {eintraege:?}"
        );
    }
    server.stoppen();
}

// ---------- Funktion ----------

#[test]
fn start_mit_fakeclaude_und_bericht() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);
    let prompt = stream_pfad("claude/claude-partial.jsonl");
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt": prompt}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let id = json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    let zustand = warte_auf_zustand(&server, &cookie, &id, &["succeeded", "failed", "cancelled"]);
    assert_eq!(zustand, "succeeded");

    let bericht = json_antwort(get_cookie(&server, &cookie, "/api/report"));
    assert!(bericht["total"]["run_count"].as_u64().unwrap() >= 1);
    assert!(
        bericht["by_backend"]["claude"]["run_count"]
            .as_u64()
            .unwrap()
            >= 1
    );

    let ledger = ledger_direkt(&daten);
    let preise = preise_laden(include_str!("../../../config/prices.v3.json")).expect("Preise");
    let mut projektionen = Vec::new();
    for run_id in ledger.lauf_ids().expect("Lauf-IDs") {
        let ereignisse = ledger.ereignisse(&run_id).expect("Ereignisse");
        if ereignisse.is_empty() {
            continue;
        }
        projektionen.push(projiziere(
            &ereignisse,
            Quelle::Live,
            BillingModus::SubscriptionSeat,
            &preise,
            &BillingEingaben::default(),
        ));
    }
    let gesamt = bericht_zeitraum(&projektionen);
    assert_eq!(
        bericht["total"]["run_count"].as_u64().unwrap(),
        gesamt.anzahl_laeufe
    );
    assert_eq!(
        bericht["total"]["request_count"].as_u64().unwrap(),
        gesamt.anzahl_requests
    );
    server.stoppen();
}

#[test]
fn zuletzt_sortiert_ordner_und_laufliste_zeigt_cwd_und_titel() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let zweites_cwd = home.join("zweites-projekt");
    fs::create_dir_all(&zweites_cwd).expect("Zweites Projekt");
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    // fakeclaude spielt den Strom ab; dessen init-Zeile meldet den cwd, den
    // das Ledger in run_started uebernimmt. Daher je Ordner eine Kopie mit
    // passendem cwd.
    let vorlage = fs::read_to_string(stream_pfad("claude/claude-partial.jsonl")).expect("Vorlage");
    let mut erwartete_titel = Vec::new();
    for (nummer, ziel) in [&cwd, &zweites_cwd].into_iter().enumerate() {
        // Der Fake sieht in der Huelle nur das Projekt: Strom dorthin legen.
        let strom = ziel.join(format!("strom-{nummer}.jsonl"));
        erwartete_titel.push(strom.to_string_lossy().into_owned());
        let cwd_json = serde_json::to_string(&ziel.to_string_lossy()).expect("cwd als JSON");
        fs::write(
            &strom,
            vorlage.replace(
                "\"cwd\":\"/tmp/kalnor-fixture\"",
                &format!("\"cwd\":{cwd_json}"),
            ),
        )
        .expect("Strom schreiben");
        let antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({
                "backend":"claude",
                "cwd":ziel.to_string_lossy(),
                "prompt":strom.to_string_lossy()
            }),
        );
        assert_eq!(antwort.status().as_u16(), 202);
        let id = json_antwort(antwort)["run_id"]
            .as_str()
            .expect("run_id")
            .to_owned();
        assert_eq!(
            warte_auf_zustand(&server, &cookie, &id, &["succeeded"]),
            "succeeded"
        );
        thread::sleep(Duration::from_millis(20));
    }

    let zuletzt = json_antwort(get_cookie(&server, &cookie, "/api/folders/recent"));
    let ordner = zuletzt.as_array().expect("Zuletzt-Liste");
    assert_eq!(ordner.len(), 2);
    assert_eq!(
        ordner[0]["path"],
        serde_json::json!(zweites_cwd.to_string_lossy())
    );
    assert_eq!(ordner[0]["display"], "~/zweites-projekt");
    assert_eq!(ordner[1]["path"], serde_json::json!(cwd.to_string_lossy()));
    assert!(ordner.iter().all(|eintrag| eintrag["recent"].is_string()));

    let laeufe = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let laufliste = laeufe.as_array().expect("Laufliste");
    assert_eq!(laufliste.len(), erwartete_titel.len());
    for lauf in laufliste {
        assert!(
            lauf["cwd_display"]
                .as_str()
                .expect("cwd_display")
                .starts_with("~/")
        );
        assert!(
            erwartete_titel
                .iter()
                .any(|titel| lauf["title"] == titel.as_str())
        );
    }

    fs::remove_dir_all(&zweites_cwd).expect("Zweites Projekt entfernen");
    let zuletzt = json_antwort(get_cookie(&server, &cookie, "/api/folders/recent"));
    let ordner = zuletzt.as_array().expect("Zuletzt nach Entfernen");
    assert_eq!(ordner.len(), 1);
    assert_eq!(ordner[0]["path"], serde_json::json!(cwd.to_string_lossy()));
    server.stoppen();
}

#[test]
fn laufliste_und_detail_zeigen_titel_und_auftrag_aus_dem_ledger() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);
    let prompt = "antwort.jsonl";
    fs::copy(stream_pfad("claude/claude-partial.jsonl"), cwd.join(prompt)).expect("Teststrom");
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt": prompt}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let id = json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    assert_eq!(
        warte_auf_zustand(&server, &cookie, &id, &["succeeded"]),
        "succeeded"
    );

    let laeufe = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let lauf = laeufe
        .as_array()
        .expect("Laufliste")
        .iter()
        .find(|lauf| lauf["run_id"] == id.as_str())
        .expect("Lauf");
    assert_eq!(lauf["title"], serde_json::json!(prompt));
    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{id}")));
    assert_eq!(detail["task"], serde_json::json!(prompt));
    server.stoppen();
}

#[test]
fn laufliste_und_detail_ohne_task_submitted_zeigen_null() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000000").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    speicher
        .anhaengen(
            &run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-08T10:00:00.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::RunStarted(LaufGestartet {
                    server: None,
                    server_kind: None,
                    mcp: None,
                    mcp_write: None,
                    allow_risk: None,
                    skills: None,
                    reasoning: None,
                    backend: "claude".to_owned(),
                    session_id: Wert::Unbekannt,
                    model: Wert::Unbekannt,
                    cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                    workcopy_id: None,
                    effort: None,
                }),
            },
        )
        .expect("run_started");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let laeufe = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let lauf = laeufe
        .as_array()
        .expect("Laufliste")
        .iter()
        .find(|lauf| lauf["run_id"] == run_id.as_str())
        .expect("Lauf");
    assert_eq!(lauf["title"], Value::Null);
    assert_eq!(lauf["last_event_at"], "2026-11-08T10:00:00.000Z");
    let detail = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", run_id.as_str()),
    ));
    assert_eq!(detail["task"], Value::Null);
    server.stoppen();
}

#[test]
fn lokaler_lauf_hat_bekannte_nullkosten_in_laufliste_und_bericht() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_11111111111111111111111111111111").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    speicher
        .anhaengen(
            &run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-08T10:00:00.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::RunStarted(LaufGestartet {
                    server: None,
                    server_kind: None,
                    mcp: None,
                    mcp_write: None,
                    allow_risk: None,
                    skills: None,
                    reasoning: None,
                    backend: "lokal".to_owned(),
                    session_id: Wert::Unbekannt,
                    model: Wert::Bekannt("qwen3-coder".to_owned()),
                    cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                    workcopy_id: None,
                    effort: None,
                }),
            },
        )
        .expect("run_started");
    speicher
        .anhaengen(
            &run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-08T10:00:01.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::Usage(Nutzung {
                    input_tokens: Wert::Bekannt(100),
                    output_tokens: Wert::Bekannt(50),
                    cache_read_tokens: Wert::Unbekannt,
                    cache_write_tokens: Wert::Unbekannt,
                    reasoning_tokens: Wert::Unbekannt,
                    cost_micro_usd: Wert::Unbekannt,
                    models: vec!["qwen3-coder".to_owned()],
                    provider: "lokal".to_owned(),
                    provider_request_id: Wert::Unbekannt,
                    raw: serde_json::json!({"prompt_eval_count": 100}),
                    duration_ms: None,
                }),
            },
        )
        .expect("usage");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let laeufe = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let lauf = laeufe
        .as_array()
        .expect("Laufliste")
        .iter()
        .find(|lauf| lauf["run_id"] == run_id.as_str())
        .expect("Lauf");
    assert_eq!(
        lauf["cost_computed"],
        serde_json::json!({"known": 0, "unknown": 0})
    );

    let bericht = json_antwort(get_cookie(&server, &cookie, "/api/report"));
    assert_eq!(
        bericht["total"]["cost"]["computed"],
        serde_json::json!({"known": 0, "unknown": 0})
    );
    assert_eq!(
        bericht["by_backend"]["local"]["cost"]["computed"],
        serde_json::json!({"known": 0, "unknown": 0})
    );
    server.stoppen();
}

#[test]
fn abbrechen_haengenden_lauf() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"haengt"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let id = json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    warte_auf_zustand(&server, &cookie, &id, &["running"]);

    let abbrechen = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{id}/cancel"),
        serde_json::json!({}),
    );
    assert_eq!(abbrechen.status().as_u16(), 200);
    let zustand = warte_auf_zustand(&server, &cookie, &id, &["cancelled"]);
    assert_eq!(zustand, "cancelled");
    server.stoppen();
}

#[test]
fn hoechstens_vier_gleichzeitige_kinder() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);
    let mut ids = Vec::new();

    for _ in 0..4 {
        let antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"haengt"}),
        );
        assert_eq!(antwort.status().as_u16(), 202);
        ids.push(
            json_antwort(antwort)["run_id"]
                .as_str()
                .expect("run_id")
                .to_owned(),
        );
    }

    let fuenfter = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"haengt"}),
    );
    assert_eq!(fuenfter.status().as_u16(), 429);

    let _ = ids;
    alle_laufenden_abbrechen(&server, &cookie);
    server.stoppen();
}

// ---------- Abbruch, Fristablauf, neue Anmeldung ----------

#[test]
fn client_abbruch_waehrend_start_zaehlt_und_gibt_platz_frei() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let tor = home.join("start-tor");
    let mut server = server_starten(
        &daten,
        &home,
        &[
            (
                "KALNOR_CLAUDE_BIN",
                fakeclaude_bin().to_str().expect("Pfad"),
            ),
            ("KALNOR_WEB_TEST_START_GATE", tor.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);
    let koerper = serde_json::json!({
        "backend": "claude",
        "cwd": cwd.to_string_lossy(),
        "prompt": "haengt"
    })
    .to_string();
    let strom = roh_post_ohne_antwort(server.port, "/api/runs", &cookie, &koerper);
    // Erst trennen, wenn der Server den Start angenommen hat: Dann steht das Kind mit seinen
    // ersten Ereignissen im Ledger am Tor vor der Lauf-ID-Zeile, und der Server wartet auf
    // sie. Ein frueher getrennter Client kann die Anfrage unbearbeitet verwerfen lassen (kein
    // Lauf, kein Platz); dann pruefte der Test nichts und wartete vergeblich auf den Lauf.
    let id = warte_auf_lauf_vor_dem_anlegen(&daten).as_str().to_owned();
    drop(strom);
    // Das Tor erst oeffnen, wenn der Server den Abbruch bemerkt und den Handler verworfen hat
    // (Audit `client_closed` ohne Lauf-ID): Dann liegt der Abbruch auch serverseitig sicher
    // vor der Lauf-ID, und die ID trifft auf einen Startpfad ohne Abnehmer.
    let audit = warte_auf_audit(&daten, "\"action\":\"client_closed\"");
    let getrennt: Vec<Value> = audit
        .lines()
        .filter_map(|zeile| serde_json::from_str::<Value>(zeile).ok())
        .filter(|zeile| zeile["action"] == "client_closed")
        .collect();
    assert_eq!(getrennt.len(), 1, "{audit}");
    assert!(getrennt[0].get("run_id").is_none(), "{audit}");
    fs::write(&tor, "").expect("Tor oeffnen");

    warte_auf_anzahl(&server, &cookie, 1);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    assert_eq!(liste[0]["run_id"], id.as_str());
    // Kein zweites `client_closed` mit Lauf-ID: Der Abbruch steht genau einmal im Audit.
    let audit = warte_auf_audit(&daten, &format!("\"run_id\":\"{id}\""));
    assert_eq!(audit.matches("\"action\":\"client_closed\"").count(), 1);

    for _ in 0..3 {
        let antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"haengt"}),
        );
        assert_eq!(antwort.status().as_u16(), 202);
    }

    let fuenfter = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"haengt"}),
    );
    assert_eq!(fuenfter.status().as_u16(), 429);

    let abbrechen = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{id}/cancel"),
        serde_json::json!({}),
    );
    assert_eq!(abbrechen.status().as_u16(), 200);
    let zustand = warte_auf_zustand(&server, &cookie, &id, &["cancelled"]);
    assert_eq!(zustand, "cancelled");
    // Der Platz wird erst frei, wenn der Server das Kind eingesammelt hat; das kann
    // nach dem Endzustand im Ledger sein.
    warte_auf_kind_ende(&daten, &id);

    let sechster = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"haengt"}),
    );
    assert_eq!(sechster.status().as_u16(), 202);
    alle_laufenden_abbrechen(&server, &cookie);
    server.stoppen();
}

/// Panikprobe fuer `LaeufeWache`: Der Test bricht ab, waehrend `kalnor run` seinen Lauf
/// noch nicht angelegt hat (Ereignisse im Ledger, aber noch kein Laufzustand). Der
/// Testhaken `KALNOR_WEB_TEST_START_HOLD` haelt den Start genau dort an, bis der
/// Waechter ihn abbricht; ohne Server, damit keine Startfrist den Halt vorher beendet.
/// Der Waechter muss auch diesen Prozess beenden und auf sein Ende warten, bevor der
/// Testordner verschwindet.
#[test]
fn laeufe_wache_beendet_lauf_vor_dem_anlegen() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut kind = None;
    let mut lauf = None;
    let probe = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _laeufe = LaeufeWache::neu(&daten);
        kind = Some(lauf_direkt_starten(
            &daten,
            &cwd,
            &home,
            &[("KALNOR_WEB_TEST_START_HOLD", "1")],
        ));
        lauf = Some(warte_auf_lauf_vor_dem_anlegen(&daten));
        panic!("Probe: Testpanik vor dem Anlegen des Laufs");
    }));
    assert!(probe.is_err(), "Probe ohne Panik");
    let status = kind
        .expect("Lauf gestartet")
        .wait()
        .expect("kalnor run einsammeln");
    let lauf = lauf.expect("Lauf vor dem Anlegen gesehen");
    let uebrig = prozesse_des_datenordners(&daten);
    assert!(
        uebrig.is_empty(),
        "Prozesse des Testordners ueberleben den Waechter: {uebrig:?}"
    );
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("Ledger");
    let zustand = ledger.zustand(&lauf).expect("Laufzustand").zustand;
    assert_eq!(zustand, "cancelled", "Lauf {lauf}, {status}");
}

/// Der Waechter signalisiert nur Prozesse, deren Umgebung zum Datenordner gehoert; die
/// Pruefung gilt dem Prozess hinter dem schon geoeffneten pidfd. Ein fremder Prozess (hier
/// einer ohne `KALNOR_DATA`, wie ein Nachfolger mit wiederverwendeter PID) bleibt unberuehrt.
#[test]
fn laeufe_wache_signalisiert_keine_fremden_prozesse() {
    let (_verzeichnis, daten, _cwd, _home) = neues_umfeld();
    let mut fremd = Command::new("sleep")
        .arg("30")
        .env_remove("KALNOR_DATA")
        .env("KALNOR_TEST_FREMD", "1")
        .spawn()
        .expect("fremden Prozess starten");
    let mut eigen = Command::new("sleep")
        .arg("30")
        .env("KALNOR_DATA", &daten)
        .spawn()
        .expect("eigenen Prozess starten");
    let fremd_pid = i32::try_from(fremd.id()).expect("PID");
    let eigen_pid = i32::try_from(eigen.id()).expect("PID");
    // Erst wenn das exec fertig ist, traegt /proc/<pid>/environ die Umgebung des Kindes;
    // davor die des Testprozesses oder nichts. Deshalb auf die eigene Umgebung jedes Kindes
    // warten.
    let ende = Instant::now() + FRIST;
    while !laeuft_im_datenordner(fremd_pid, &[b"KALNOR_TEST_FREMD=1".to_vec()])
        || !laeuft_im_datenordner(eigen_pid, &datenordner_eintraege(&daten))
    {
        assert!(Instant::now() < ende, "sleep startete nicht");
        thread::sleep(Duration::from_millis(10));
    }
    signalisiere_wenn_im_datenordner(fremd_pid, &daten, Signal::KILL);
    signalisiere_wenn_im_datenordner(eigen_pid, &daten, Signal::KILL);
    let status = eigen.wait().expect("eigenen Prozess einsammeln");
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(9)
    );
    assert!(
        fremd.try_wait().expect("fremden Prozess pruefen").is_none(),
        "fremder Prozess wurde signalisiert"
    );
    fremd.kill().expect("fremden Prozess beenden");
    fremd.wait().expect("fremden Prozess einsammeln");
}

/// Haengt ein Supervisor ueber die Frist hinaus, beendet der Waechter ihn per SIGKILL.
/// Dessen Lauf-cgroup bleibt dann ohne Aufraeumen zurueck; der Waechter muss sie per
/// `kalnor recover` entfernen, solange die PID-Datei noch da ist. Frist null: Der
/// Waechter sendet sofort SIGKILL, unabhaengig davon, wie schnell der Supervisor waere.
#[test]
fn laeufe_wache_raeumt_lauf_cgroup_nach_sigkill() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    // Netz fuer eine Panik vor dem eigentlichen Waechter; danach findet es nichts mehr.
    let _laeufe = LaeufeWache::neu(&daten);
    let mut kind = lauf_direkt_starten(&daten, &cwd, &home, &[]);
    let (lauf, pid) = warte_auf_laufendes_kind(&daten);
    assert!(pid.cgroup_pfad.exists(), "Lauf-cgroup fehlt");
    drop(LaeufeWache {
        daten: daten.clone(),
        frist: Duration::ZERO,
    });
    let status = kind.wait().expect("kalnor run einsammeln");
    assert!(!status.success(), "kalnor run endete regulaer: {status}");
    let uebrig = prozesse_des_datenordners(&daten);
    assert!(
        uebrig.is_empty(),
        "Prozesse des Testordners ueberleben den Waechter: {uebrig:?}"
    );
    assert!(
        !pid.cgroup_pfad.exists(),
        "Lauf-cgroup bleibt nach SIGKILL zurueck: {}",
        pid.cgroup_pfad.display()
    );
    assert!(
        !daten.join("pid").join(lauf.as_str()).exists(),
        "PID-Datei nach recover noch da"
    );
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("Ledger");
    assert_eq!(
        ledger.zustand(&lauf).expect("Laufzustand").zustand,
        "unknown"
    );
}

/// Startet `kalnor run` mit dem Claude-Fake direkt, ohne Server.
fn lauf_direkt_starten(daten: &Path, cwd: &Path, home: &Path, extra_env: &[(&str, &str)]) -> Child {
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .arg("run")
        .arg("--backend")
        .arg("claude")
        .arg("--cwd")
        .arg(cwd)
        .arg("--")
        .arg("haengt")
        .env("KALNOR_DATA", daten)
        .env("HOME", home)
        .env(
            "KALNOR_CONFIG",
            std::path::Path::new(home).join(".config/kalnor"),
        )
        .env("KALNOR_CLAUDE_BIN", fakeclaude_bin())
        .env(
            "KALNOR_HULL_RO",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata"),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (name, wert) in extra_env {
        befehl.env(name, wert);
    }
    befehl.spawn().expect("kalnor run starten")
}

/// Wartet, bis ein Lauf sein Kind gestartet hat (PID-Datei mit Kind), und liefert Lauf
/// und PID-Datei.
fn warte_auf_laufendes_kind(daten: &Path) -> (RunId, kalnor_runner::PidDatei) {
    let ende = Instant::now() + FRIST;
    loop {
        let gefunden = fs::read_dir(daten.join("pid"))
            .into_iter()
            .flatten()
            .flatten()
            .find_map(|eintrag| {
                let lauf = RunId::parse(eintrag.file_name().to_str()?).ok()?;
                let pid = kalnor_runner::PidDatei::lesen(&eintrag.path()).ok()?;
                (pid.kind_pid != 0).then_some((lauf, pid))
            });
        if let Some(gefunden) = gefunden {
            return gefunden;
        }
        assert!(Instant::now() < ende, "kein Lauf mit gestartetem Kind");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Wartet, bis ein Lauf Ereignisse im Ledger hat, und prueft, dass er noch keinen
/// Laufzustand hat (also vor `lauf.anlegen` steht).
fn warte_auf_lauf_vor_dem_anlegen(daten: &Path) -> RunId {
    let pfad = daten.join("ledger.sqlite");
    let ende = Instant::now() + FRIST;
    loop {
        if pfad.exists()
            && let Ok(ledger) = SqliteLedger::oeffnen(&pfad)
            && let Some(id) = ledger.lauf_ids().unwrap_or_default().into_iter().next()
        {
            assert!(
                ledger.zustand(&id).is_err(),
                "Lauf {id} ist schon angelegt; die Probe kam zu spaet"
            );
            return id;
        }
        assert!(Instant::now() < ende, "kein Lauf im Ledger");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Wartet auf die Audit-Zeile `child_exit` des Laufs; danach ist der Platz seines Kindes
/// im Laufzaehler frei.
fn warte_auf_kind_ende(daten: &Path, id: &str) {
    let ende = Instant::now() + FRIST;
    loop {
        let eingesammelt = fs::read_to_string(audit_pfad(daten))
            .unwrap_or_default()
            .lines()
            .filter_map(|zeile| serde_json::from_str::<Value>(zeile).ok())
            .any(|zeile| {
                zeile["action"] == "child_exit"
                    && zeile["result"] == "eingesammelt"
                    && zeile["run_id"] == id
            });
        if eingesammelt {
            return;
        }
        assert!(
            Instant::now() < ende,
            "Kind von {id} wurde nicht eingesammelt"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// Wartet, bis mindestens `anzahl` Kinder eingesammelt sind (Audit-Zeilen `child_exit`),
/// fuer Tests, deren Fake-Kinder alle dieselbe Lauf-ID melden.
fn warte_auf_eingesammelte(daten: &Path, anzahl: usize) {
    let ende = Instant::now() + FRIST;
    loop {
        let eingesammelt = fs::read_to_string(audit_pfad(daten))
            .unwrap_or_default()
            .lines()
            .filter_map(|zeile| serde_json::from_str::<Value>(zeile).ok())
            .filter(|zeile| zeile["action"] == "child_exit" && zeile["result"] == "eingesammelt")
            .count();
        if eingesammelt >= anzahl {
            return;
        }
        assert!(
            Instant::now() < ende,
            "nur {eingesammelt} von {anzahl} Kindern eingesammelt"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// Bricht alle noch aktiven Laeufe ab; Laeufe ueberleben den Server bewusst,
/// ein Test darf deshalb keine haengenden Laeufe zuruecklassen.
fn alle_laufenden_abbrechen(server: &Server, cookie: &str) {
    let liste = json_antwort(get_cookie(server, cookie, "/api/runs"));
    let aktiv: Vec<String> = liste
        .as_array()
        .map(|laeufe| {
            laeufe
                .iter()
                .filter(|lauf| {
                    matches!(
                        lauf.get("state").and_then(Value::as_str),
                        Some("queued" | "starting" | "running" | "waiting_input")
                    )
                })
                .filter_map(|lauf| {
                    lauf.get("run_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    for id in &aktiv {
        let antwort = post_json(
            server,
            cookie,
            &format!("/api/runs/{id}/cancel"),
            serde_json::json!({}),
        );
        assert_eq!(antwort.status().as_u16(), 200, "Abbrechen von {id}");
    }
    for id in &aktiv {
        warte_auf_zustand(
            server,
            cookie,
            id,
            &["cancelled", "failed", "succeeded", "unknown"],
        );
    }
}

#[test]
fn fristablauf_beendet_kind_per_sigterm_ohne_prozessrest() {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let daten = verzeichnis.path().join("daten");
    let home = verzeichnis.path().join("home");
    let cwd = home.join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    let marker = verzeichnis.path().join("marker");
    let pid_datei = verzeichnis.path().join("pid");
    let skript = verzeichnis.path().join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s' \"$$\" > \"$FAKE_PID_FILE\"\nprintf START > \"$FAKE_MARKER\"\ntrap 'printf TERM > \"$FAKE_MARKER\"; exit 0' TERM\nwhile :; do sleep 1; done\n",
    );

    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_MARKER", marker.to_str().expect("Marker")),
            ("FAKE_PID_FILE", pid_datei.to_str().expect("PID")),
        ],
    );
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"test"}),
    );
    assert_eq!(antwort.status().as_u16(), 500);

    let ende = Instant::now() + FRIST;
    // Das Kind schreibt zuerst START und erst beim SIGTERM TERM.
    loop {
        if fs::read_to_string(&marker).is_ok_and(|inhalt| inhalt == "TERM") {
            break;
        }
        assert!(
            Instant::now() < ende,
            "Kind bekam kein SIGTERM (Marker: {:?})",
            fs::read_to_string(&marker).ok()
        );
        thread::sleep(Duration::from_millis(100));
    }

    let pid: i32 = fs::read_to_string(&pid_datei)
        .expect("PID-Datei")
        .trim()
        .parse()
        .expect("PID");
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let ende = Instant::now() + FRIST;
    while proc.exists() {
        assert!(Instant::now() < ende, "Prozess {pid} blieb bestehen");
        thread::sleep(Duration::from_millis(100));
    }
    server.stoppen();
}

#[test]
fn web_anmeldung_erzeugt_neues_token() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let _cookie = anmelden(&server);

    let url = web_anmeldung(&daten, &home);
    let rest = url
        .strip_prefix("http://kalnor.localhost:")
        .expect("URL-Praefix");
    let (_port, query) = rest.split_once('/').expect("Schraegstrich");
    let neues_token = query
        .strip_prefix("login?token=")
        .expect("Token-Praefix")
        .to_owned();

    let alt = get(&server, &format!("/login?token={}", server.token));
    assert_eq!(alt.status().as_u16(), 401);

    let erste = get(&server, &format!("/login?token={neues_token}"));
    assert_eq!(erste.status().as_u16(), 303);
    let zweite = get(&server, &format!("/login?token={neues_token}"));
    assert_eq!(zweite.status().as_u16(), 401);
    server.stoppen();
}

#[test]
fn web_anmeldung_ohne_server_endet_mit_exit_1() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let (code, stderr) = web_anmeldung_ergebnis(&daten, &home);
    assert_eq!(code, 1);
    assert!(stderr.contains("kalnor web"), "Meldung: {stderr}");
}

#[test]
fn nul_in_feldern_ergibt_400() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let faelle = vec![
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"a\u{0}b"}),
        serde_json::json!({"backend":"claude","cwd": format!("{}\u{0}", cwd.display()),"prompt":"hallo"}),
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"hallo","model":"m\u{0}"}),
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"hallo","access":"lesen\u{0}"}),
    ];
    for formular in faelle {
        let antwort = post_json(&server, &cookie, "/api/runs", formular);
        assert_eq!(antwort.status().as_u16(), 400);
    }
    server.stoppen();
}

#[test]
fn chunked_body_ueber_limit_ergibt_413() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let koerper = serde_json::json!({
        "backend": "claude",
        "cwd": cwd.to_string_lossy(),
        "prompt": "x".repeat(70_000)
    })
    .to_string();
    let roh = format!(
        "POST /api/runs HTTP/1.1\r\nHost: kalnor.localhost:{}\r\nCookie: {}\r\n\
         X-Kalnor: 1\r\nOrigin: http://kalnor.localhost:{}\r\n\
         Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n\
         Connection: close\r\n\r\n{:X}\r\n{}\r\n0\r\n\r\n",
        server.port,
        cookie,
        server.port,
        koerper.len(),
        koerper
    );
    let (status, _kopf) = roh_anfrage(server.port, &roh);
    assert_eq!(status, 413);
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("\"status\":413"));
    server.stoppen();
}

#[test]
fn audit_enthaelt_nie_den_prompt_bei_fehlstart() {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let daten = verzeichnis.path().join("daten");
    let home = verzeichnis.path().join("home");
    let cwd = home.join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    let skript = verzeichnis.path().join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprompt=\"\"\nfor arg in \"$@\"; do\n  prompt=\"$arg\"\ndone\nprintf '%s\\n' \"$prompt\" >&2\nexit 1\n",
    );

    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad"))],
    );
    let cookie = anmelden(&server);
    let markant = "MARKANT-PROMPT-0c2b7a9f";
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt": markant}),
    );
    assert_eq!(antwort.status().as_u16(), 500);

    let audit = warte_auf_audit(&daten, "unerwartete Ausgabe");
    assert!(!audit.contains(markant), "Prompt im Audit");
    server.stoppen();
}

#[test]
fn audit_enthaelt_nie_den_prompt_nach_start() {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let daten = verzeichnis.path().join("daten");
    let home = verzeichnis.path().join("home");
    let cwd = home.join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    let skript = verzeichnis.path().join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nprompt=\"\"\nfor arg in \"$@\"; do\n  prompt=\"$arg\"\ndone\nprintf '%s\\n' \"$prompt\" >&2\nexit 0\n",
    );

    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad"))],
    );
    let cookie = anmelden(&server);
    let markant = "MARKANT-PROMPT-8f1e2d04";
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt": markant}),
    );
    assert_eq!(antwort.status().as_u16(), 202);

    let audit = warte_auf_audit(&daten, "\"action\":\"started_at\"");
    assert!(!audit.contains(markant), "Prompt im Audit");
    server.stoppen();
}

#[test]
fn drosselung_der_401_audits() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    for _ in 0..70 {
        let antwort = get(&server, "/");
        assert_eq!(antwort.status().as_u16(), 401);
    }
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    let zeilen = audit
        .lines()
        .filter(|zeile| zeile.contains("\"reason\":\"Not signed in\""))
        .count();
    assert_eq!(zeilen, 60, "zu viele oder zu wenige 401-Zeilen");
    assert!(!audit.contains("unterdrueckt"));
    server.stoppen();
}

// ---------- R15: Schreiben, Folgeaufträge, Kennzahlen ----------

fn argumente_zeilen(pfad: &Path) -> Vec<String> {
    fs::read_to_string(pfad)
        .expect("Argumente")
        .lines()
        .map(str::to_owned)
        .collect()
}

fn zeilen_enthalten_paar(zeilen: &[String], links: &str, rechts: &str) -> bool {
    zeilen
        .windows(2)
        .any(|paar| paar[0] == links && paar[1] == rechts)
}

fn lauf_in_zustand(speicher: &SqliteLedger, run_id: &RunId, ziel: &str) {
    let lease = speicher
        .lease_uebernehmen(run_id, "web-test", 60_000)
        .expect("Lease");
    let epoche = lease.epoche;
    let mut revision = 0;
    let schritte: &[&str] = if ziel == "running" {
        &["starting", "running"]
    } else {
        &["starting", "running", ziel]
    };
    for nach in schritte {
        revision = speicher
            .uebergang(run_id, nach, revision, epoche, "web-test")
            .expect("uebergang");
    }
    let zustand = speicher.zustand(run_id).expect("state");
    assert_eq!(zustand.zustand, ziel);
}

fn run_started_anhaengen(
    speicher: &SqliteLedger,
    run_id: &RunId,
    backend: &str,
    session: Option<&str>,
    modell: Option<&str>,
    cwd: &Path,
) {
    run_started_mit_mcp(speicher, run_id, backend, session, modell, cwd, None);
}

fn run_started_mit_mcp(
    speicher: &SqliteLedger,
    run_id: &RunId,
    backend: &str,
    session: Option<&str>,
    modell: Option<&str>,
    cwd: &Path,
    mcp: Option<Vec<String>>,
) {
    speicher
        .anhaengen(
            run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-08T10:00:00.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::RunStarted(LaufGestartet {
                    server: None,
                    server_kind: None,
                    mcp,
                    mcp_write: None,
                    allow_risk: None,
                    skills: None,
                    reasoning: None,
                    backend: backend.to_owned(),
                    session_id: session
                        .map_or(Wert::Unbekannt, |wert| Wert::Bekannt(wert.to_owned())),
                    model: modell.map_or(Wert::Unbekannt, |wert| Wert::Bekannt(wert.to_owned())),
                    cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                    workcopy_id: None,
                    effort: None,
                }),
            },
        )
        .expect("run_started");
}

fn task_submitted_anhaengen(
    speicher: &SqliteLedger,
    run_id: &RunId,
    prompt: &str,
    vorgaenger: Option<&str>,
) {
    speicher
        .anhaengen(
            run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-08T10:00:01.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::TaskSubmitted(AuftragEingereicht {
                    prompt: prompt.to_owned(),
                    parent_run_id: vorgaenger.map(str::to_owned),
                    access: None,
                }),
            },
        )
        .expect("task_submitted");
}

fn task_submitted_anhaengen_mit_zugriff(
    speicher: &SqliteLedger,
    run_id: &RunId,
    prompt: &str,
    zugriff: Option<ZugriffArt>,
) {
    speicher
        .anhaengen(
            run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-08T10:00:01.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::TaskSubmitted(AuftragEingereicht {
                    prompt: prompt.to_owned(),
                    parent_run_id: None,
                    access: zugriff,
                }),
            },
        )
        .expect("task_submitted");
}

fn whiteout_anlegen(pfad: &Path) {
    if let Some(eltern) = pfad.parent() {
        fs::create_dir_all(eltern).expect("Whiteout-Eltern");
    }
    mknodat(
        CWD,
        pfad,
        FileType::CharacterDevice,
        Mode::from_raw_mode(0o600),
        0,
    )
    .expect("Whiteout mknod");
}

fn opaque_markieren(pfad: &Path) {
    setxattr(pfad, "user.overlay.opaque", b"y", XattrFlags::empty()).expect("opaque");
}

fn arbeitskopie_run_anlegen(daten: &Path, cwd: &Path, run_id: &RunId) -> Arbeitskopie {
    let session = "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let ak = Arbeitskopie::anlegen(daten, session, cwd).expect("Arbeitskopie");
    let speicher = ledger_direkt(daten);
    speicher.anlegen(run_id).expect("anlegen");
    lauf_in_zustand(&speicher, run_id, "succeeded");
    run_started_anhaengen(&speicher, run_id, "deepseek", Some(session), None, cwd);
    task_submitted_anhaengen(&speicher, run_id, "test", None);
    drop(speicher);
    ak
}

fn eintrag_art(wert: &Value, pfad: &str) -> Option<String> {
    wert["entries"]
        .as_array()?
        .iter()
        .find(|eintrag| eintrag["path"] == pfad)
        .and_then(|eintrag| eintrag["kind"].as_str())
        .map(str::to_owned)
}

fn eintrag_typ(wert: &Value, pfad: &str) -> Option<String> {
    wert["entries"]
        .as_array()?
        .iter()
        .find(|eintrag| eintrag["path"] == pfad)
        .and_then(|eintrag| eintrag["type"].as_str())
        .map(str::to_owned)
}

fn usage_anhaengen(
    speicher: &SqliteLedger,
    run_id: &RunId,
    input: u64,
    output: u64,
    cache_read: u64,
    reasoning: u64,
    duration_ms: Option<u64>,
) {
    speicher
        .anhaengen(
            run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-08T10:00:02.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::Usage(Nutzung {
                    input_tokens: Wert::Bekannt(input),
                    output_tokens: Wert::Bekannt(output),
                    cache_read_tokens: Wert::Bekannt(cache_read),
                    cache_write_tokens: Wert::Unbekannt,
                    reasoning_tokens: Wert::Bekannt(reasoning),
                    cost_micro_usd: Wert::Unbekannt,
                    models: vec!["testmodell".to_owned()],
                    provider: "local".to_owned(),
                    provider_request_id: Wert::Unbekannt,
                    raw: serde_json::json!({}),
                    duration_ms: duration_ms.map(Wert::Bekannt),
                }),
            },
        )
        .expect("usage");
}

#[test]
fn zugriffsstufen_werden_je_backend_auf_argumente_abgebildet() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let argumente = home.join("argumente.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);

    // Alle Backends bekommen dieselbe Stufe als `--access`; die Projektion auf
    // Werkzeuge macht `kalnor run`, nicht der Web-Server.
    let mut gestartet = 0;
    for backend in ["claude", "codex", "deepseek", "kimi", "local"] {
        for stufe in ["none", "read", "write", "exec"] {
            // Der Platz des vorigen Kindes wird erst frei, wenn der Server es eingesammelt
            // hat; ohne dieses Warten liefen unter Last bis zu vier Plaetze voll (429).
            warte_auf_eingesammelte(&daten, gestartet);
            let antwort = post_json(
                &server,
                &cookie,
                "/api/runs",
                serde_json::json!({"backend": backend, "cwd": cwd.to_string_lossy(), "prompt": "test", "access": stufe}),
            );
            assert_eq!(antwort.status().as_u16(), 202, "{backend} {stufe}");
            gestartet += 1;
            let zeilen = argumente_zeilen(&argumente);
            assert!(
                zeilen_enthalten_paar(&zeilen, "--access", stufe),
                "{backend} {stufe}: {zeilen:?}"
            );
            for alt in ["--tools", "--allow", "--sandbox", "--read-sandbox"] {
                assert!(
                    !zeilen.iter().any(|zeile| zeile == alt),
                    "{backend} {stufe}: {alt}"
                );
            }
        }
    }
    server.stoppen();
}

#[test]
fn folge_lehnt_unbekannte_stufe_ab() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000001").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(
        &speicher,
        &run_id,
        "claude",
        Some("sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        None,
        &cwd,
    );
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/follow-up", run_id.as_str()),
        serde_json::json!({"prompt": "test", "access": "unknown"}),
    );
    assert_eq!(antwort.status().as_u16(), 400);
    server.stoppen();
}

#[test]
fn folge_mit_ungueltiger_oder_unbekannter_id() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let ungueltig = post_json(
        &server,
        &cookie,
        "/api/runs/nicht-gueltig/follow-up",
        serde_json::json!({"prompt": "test"}),
    );
    assert_eq!(ungueltig.status().as_u16(), 400);

    let unbekannt = post_json(
        &server,
        &cookie,
        "/api/runs/run_00000000000000000000000000000009/follow-up",
        serde_json::json!({"prompt": "test"}),
    );
    assert_eq!(unbekannt.status().as_u16(), 404);
    server.stoppen();
}

#[test]
fn folge_ohne_x_kalnor_403() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = agent()
        .post(
            server
                .pfad_url("/api/runs/run_00000000000000000000000000000009/follow-up")
                .as_str(),
        )
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .send("{\"prompt\":\"test\"}")
        .expect("POST ohne X-Kalnor");
    assert_eq!(antwort.status().as_u16(), 403);
    server.stoppen();
}

#[test]
fn folge_auf_laufenden_lauf_409() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000002").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "running");
    run_started_anhaengen(
        &speicher,
        &run_id,
        "claude",
        Some("sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        None,
        &cwd,
    );
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/follow-up", run_id.as_str()),
        serde_json::json!({"prompt": "test"}),
    );
    assert_eq!(antwort.status().as_u16(), 409);
    server.stoppen();
}

#[test]
fn folge_ohne_session_409() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000003").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(&speicher, &run_id, "claude", None, None, &cwd);
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/follow-up", run_id.as_str()),
        serde_json::json!({"prompt": "test"}),
    );
    assert_eq!(antwort.status().as_u16(), 409);
    server.stoppen();
}

#[test]
fn provider_folge_braucht_sitzungsdatei_und_kind_exit_2_ist_konflikt() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_000000000000000000000000000000ab").expect("RunId");
    let session = "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(&speicher, &run_id, "deepseek", Some(session), None, &cwd);
    drop(speicher);
    let skript = home.join("nicht-fortsetzbar.sh");
    fs::write(&skript, "#!/bin/sh\necho Sitzung fehlt >&2\nexit 2\n").expect("Skript");
    fs::set_permissions(&skript, fs::Permissions::from_mode(0o700)).expect("Rechte");
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad"))],
    );
    let cookie = anmelden(&server);
    let detail_pfad = format!("/api/runs/{run_id}");
    let folge_pfad = format!("{detail_pfad}/follow-up");
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, &detail_pfad))["resumable"],
        false
    );
    let antwort = post_json(
        &server,
        &cookie,
        &folge_pfad,
        serde_json::json!({"prompt": "weiter"}),
    );
    assert_eq!(antwort.status().as_u16(), 409);
    assert_eq!(json_antwort(antwort)["reason"], "not_resumable");
    fs::create_dir_all(daten.join("sessions")).expect("Sitzungen");
    fs::write(daten.join("sessions").join(format!("{session}.json")), "{}").expect("Sitzung");
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, &detail_pfad))["resumable"],
        true
    );
    let antwort = post_json(
        &server,
        &cookie,
        &folge_pfad,
        serde_json::json!({"prompt": "weiter"}),
    );
    assert_eq!(antwort.status().as_u16(), 409);
    assert_eq!(json_antwort(antwort)["reason"], "not_resumable");
    server.stoppen();
}

#[test]
fn folge_startet_mit_resume_und_folgt_auf() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000004").expect("RunId");
    let session = "sess_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(
        &speicher,
        &run_id,
        "claude",
        Some(session),
        Some("claude-haiku-5-5"),
        &cwd,
    );
    drop(speicher);

    let argumente = home.join("folge-argumente.txt");
    let skript = home.join("fake-folge.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nprintf 'run: run_00000000000000000000000000000005\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/follow-up", run_id.as_str()),
        serde_json::json!({"prompt": "zweiter auftrag", "access": "write"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let neue_id = json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    assert_ne!(neue_id, run_id.as_str());

    let zeilen = argumente_zeilen(&argumente);
    assert!(zeilen_enthalten_paar(&zeilen, "--resume", session));
    assert!(zeilen_enthalten_paar(&zeilen, "--follows", run_id.as_str()));
    assert!(zeilen_enthalten_paar(&zeilen, "--backend", "claude"));
    assert!(zeilen_enthalten_paar(
        &zeilen,
        "--model",
        "claude-haiku-5-5"
    ));
    assert!(zeilen_enthalten_paar(&zeilen, "--access", "write"));
    assert!(!zeilen.iter().any(|zeile| zeile == "--allow"));
    server.stoppen();
}

#[test]
fn folge_und_warteschlange_bleiben_im_adressierten_zweig() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let wurzel = RunId::parse("run_000000000000000000000000000000a0").unwrap();
    let a = RunId::parse("run_000000000000000000000000000000a1").unwrap();
    let b = RunId::parse("run_000000000000000000000000000000a2").unwrap();
    let a2 = RunId::parse("run_000000000000000000000000000000a3").unwrap();
    let session_a = "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let session_b = "sess_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let speicher = ledger_direkt(&daten);
    for (id, session, prompt, eltern) in [
        (
            &wurzel,
            "sess_cccccccccccccccccccccccccccccccc",
            "WURZEL",
            None,
        ),
        (&a, session_a, "ZWEIG_A", Some(wurzel.as_str())),
        (&b, session_b, "ZWEIG_B", Some(wurzel.as_str())),
    ] {
        speicher.anlegen(id).unwrap();
        lauf_in_zustand(&speicher, id, "succeeded");
        run_started_anhaengen(
            &speicher,
            id,
            "claude",
            Some(session),
            Some("claude-haiku-5-5"),
            &cwd,
        );
        task_submitted_anhaengen(&speicher, id, prompt, eltern);
    }
    let (mut server, argumente, eingabe) = folge_testserver(&daten, &home);
    let cookie = anmelden(&server);
    let posten = |id: &RunId, auftrag| {
        post_status(
            &server,
            &cookie,
            &format!("/api/runs/{id}/follow-up"),
            auftrag,
        )
    };
    let zweig = |id: &RunId| {
        json_antwort(get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{wurzel}?branch={id}"),
        ))
    };
    for (id, session) in [(&a, session_a), (&b, session_b)] {
        assert_eq!(
            zweig(id)["conversation"],
            serde_json::json!([wurzel.as_str(), id.as_str()])
        );
        let (status, antwort) = posten(id, serde_json::json!({"prompt":"Weiter"}));
        assert_eq!(status, 202, "{antwort}");
        let args = argumente_zeilen(&argumente);
        assert!(
            zeilen_enthalten_paar(&args, "--resume", session),
            "{args:?}"
        );
        assert!(
            zeilen_enthalten_paar(&args, "--follows", id.as_str()),
            "{args:?}"
        );
    }
    let (status, antwort) = posten(
        &a,
        serde_json::json!({"prompt":"Wechsel","backend":"deepseek"}),
    );
    assert_eq!(status, 202, "{antwort}");
    let args = argumente_zeilen(&argumente);
    assert!(!args.iter().any(|arg| arg == "--resume"));
    assert!(zeilen_enthalten_paar(&args, "--follows", a.as_str()));
    let stdin = fs::read_to_string(&eingabe).unwrap();
    assert!(
        stdin.contains("WURZEL") && stdin.contains("ZWEIG_A") && !stdin.contains("ZWEIG_B"),
        "{stdin}"
    );

    // Beim Wiederholen bleibt nur der Vorgaenger im Kontext.
    let (status, antwort) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{a}/fork"),
        serde_json::json!({"prompt":"Erneut"}),
    );
    assert_eq!(status, 202, "{antwort}");
    assert_eq!(antwort["parent_run_id"], wurzel.as_str());
    let stdin = fs::read_to_string(&eingabe).unwrap();
    assert!(
        stdin.contains("WURZEL") && !stdin.contains("ZWEIG_"),
        "{stdin}"
    );

    speicher.anlegen(&a2).unwrap();
    lauf_in_zustand(&speicher, &a2, "running");
    run_started_anhaengen(
        &speicher,
        &a2,
        "claude",
        Some(session_a),
        Some("claude-haiku-5-5"),
        &cwd,
    );
    task_submitted_anhaengen(&speicher, &a2, "LAUF_A2", Some(a.as_str()));
    let (status, queue) = posten(&a, serde_json::json!({"prompt":"Weiter A2","enqueue":true}));
    assert_eq!(status, 202, "{queue}");
    assert_eq!(queue["queued_items"][0]["target_run_id"], a2.as_str());
    for formular in [
        serde_json::json!({"prompt":"Weiter B","enqueue":true}),
        serde_json::json!({"prompt":"Sofort B","interrupt":true}),
    ] {
        let (status, antwort) = posten(&b, formular);
        assert_eq!(status, 409, "{antwort}");
        assert_eq!(antwort["reason"], "queue_other_branch");
    }
    assert_eq!(zweig(&b)["queued"], serde_json::json!([]));
    assert_eq!(zweig(&a)["queued"], queue["queued_items"]);
    let stand = speicher.zustand(&a2).unwrap();
    speicher
        .uebergang(&a2, "succeeded", stand.revision, stand.epoche, "web-test")
        .unwrap();
    let eintrag = &queue["queue_id"];
    let pfad = format!("/api/chains/{wurzel}/queue/{eintrag}/now");
    // Ein fehlgeschlagener Start darf den eingereihten Auftrag nicht verlieren.
    let skript = home.join("fake-folge-wechsel.sh");
    let pausiert = home.join("pausiert");
    fs::rename(&skript, &pausiert).unwrap();
    assert_eq!(
        post_status(&server, &cookie, &pfad, serde_json::json!({})).0,
        500
    );
    fs::rename(&pausiert, &skript).unwrap();
    assert_eq!(zweig(&a)["queued"], queue["queued_items"]);

    // Ein Fork nach dem Einreihen hat eine eigene Session und darf weder
    // der Vorgaenger noch das Resume-Ziel des wartenden Auftrags werden.
    let fork = RunId::parse("run_000000000000000000000000000000a4").unwrap();
    speicher.anlegen(&fork).unwrap();
    lauf_in_zustand(&speicher, &fork, "succeeded");
    run_started_anhaengen(
        &speicher,
        &fork,
        "claude",
        Some(session_b),
        Some("claude-haiku-5-5"),
        &cwd,
    );
    task_submitted_anhaengen(&speicher, &fork, "SPAETER_FORK", Some(a2.as_str()));
    let (status, antwort) = post_status(&server, &cookie, &pfad, serde_json::json!({}));
    assert_eq!(status, 202, "{antwort}");
    let args = argumente_zeilen(&argumente);
    assert!(
        zeilen_enthalten_paar(&args, "--follows", a2.as_str()),
        "{args:?}"
    );
    assert!(
        zeilen_enthalten_paar(&args, "--resume", session_a),
        "{args:?}"
    );
    server.stoppen();
}

#[test]
fn laeufe_und_detail_zeigen_vorgaenger_fortsetzbar_und_kette() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let wurzel = RunId::parse("run_00000000000000000000000000000006").expect("Wurzel");
    let kind = RunId::parse("run_00000000000000000000000000000007").expect("Kind");
    let enkel = RunId::parse("run_00000000000000000000000000000008").expect("Enkel");
    let session = "sess_cccccccccccccccccccccccccccccccc";
    let speicher = ledger_direkt(&daten);
    for run_id in [&wurzel, &kind, &enkel] {
        speicher.anlegen(run_id).expect("anlegen");
        lauf_in_zustand(&speicher, run_id, "succeeded");
        run_started_anhaengen(&speicher, run_id, "claude", Some(session), None, &cwd);
    }
    task_submitted_anhaengen(&speicher, &wurzel, "wurzel", None);
    task_submitted_anhaengen(&speicher, &kind, "kind", Some(wurzel.as_str()));
    task_submitted_anhaengen(&speicher, &enkel, "enkel", Some(kind.as_str()));
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let detail = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", enkel.as_str()),
    ));
    assert_eq!(detail["predecessor"], serde_json::json!(kind.as_str()));
    assert_eq!(detail["resumable"], true);
    assert_eq!(
        detail["conversation"],
        serde_json::json!([wurzel.as_str(), kind.as_str(), enkel.as_str()])
    );

    for id in [&wurzel, &kind] {
        let anderer = json_antwort(get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{}", id.as_str()),
        ));
        assert_eq!(anderer["conversation"], detail["conversation"]);
    }
    let zweig = RunId::parse("run_00000000000000000000000000000009").unwrap();
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&zweig).unwrap();
    lauf_in_zustand(&speicher, &zweig, "succeeded");
    run_started_anhaengen(&speicher, &zweig, "claude", Some(session), None, &cwd);
    task_submitted_anhaengen(&speicher, &zweig, "zweig", Some(kind.as_str()));
    drop(speicher);
    for id in [&wurzel, &kind, &enkel, &zweig] {
        let anderer = json_antwort(get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{}", id.as_str()),
        ));
        // Ein direkt adressiertes Blatt bleibt auch nach einem Fork sichtbar.
        let ziel = if id == &enkel { &enkel } else { &zweig };
        assert_eq!(
            anderer["conversation"],
            serde_json::json!([wurzel.as_str(), kind.as_str(), ziel.as_str()])
        );
    }

    let liste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let eintrag = liste
        .as_array()
        .expect("Laufliste")
        .iter()
        .find(|lauf| lauf["run_id"] == enkel.as_str())
        .expect("Enkel-Eintrag");
    assert_eq!(eintrag["predecessor"], serde_json::json!(kind.as_str()));
    assert_eq!(eintrag["resumable"], true);
    server.stoppen();
}

#[test]
fn tokens_kennzahlen_mit_und_ohne_dauer() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mit_dauer = RunId::parse("run_0000000000000000000000000000000a").expect("Mit Dauer");
    let ohne_dauer = RunId::parse("run_0000000000000000000000000000000b").expect("Ohne Dauer");
    let speicher = ledger_direkt(&daten);
    for run_id in [&mit_dauer, &ohne_dauer] {
        speicher.anlegen(run_id).expect("anlegen");
        lauf_in_zustand(&speicher, run_id, "succeeded");
        run_started_anhaengen(
            &speicher,
            run_id,
            "local",
            Some("sess_dddddddddddddddddddddddddddddddd"),
            Some("qwen3-coder"),
            &cwd,
        );
    }
    usage_anhaengen(&speicher, &mit_dauer, 10, 40, 5, 3, Some(2000));
    usage_anhaengen(&speicher, &mit_dauer, 20, 60, 7, 4, Some(2000));
    usage_anhaengen(&speicher, &ohne_dauer, 10, 30, 0, 0, None);
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let detail = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", mit_dauer.as_str()),
    ));
    assert_eq!(
        detail["tokens"]["input"],
        serde_json::json!({"known": 30, "unknown": 0})
    );
    assert_eq!(
        detail["tokens"]["cache_read"],
        serde_json::json!({"known": 12, "unknown": 0})
    );
    assert_eq!(
        detail["tokens"]["output"],
        serde_json::json!({"known": 100, "unknown": 0})
    );
    assert_eq!(
        detail["tokens"]["reasoning"],
        serde_json::json!({"known": 7, "unknown": 0})
    );
    assert_eq!(detail["tokens"]["requests"], serde_json::json!(2));
    assert_eq!(detail["tokens"]["output_per_s"], serde_json::json!(25.0));

    let ohne = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", ohne_dauer.as_str()),
    ));
    assert_eq!(ohne["tokens"]["requests"], serde_json::json!(1));
    assert_eq!(ohne["tokens"]["output_per_s"], Value::Null);
    server.stoppen();
}

#[test]
fn folge_audit_enthaelt_vorgaenger_und_zugriff_ohne_prompt() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_0000000000000000000000000000000c").expect("RunId");
    let session = "sess_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(&speicher, &run_id, "claude", Some(session), None, &cwd);
    drop(speicher);

    let skript = home.join("fake-folge-audit.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf 'run: run_0000000000000000000000000000000d\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad"))],
    );
    let cookie = anmelden(&server);
    let markant = "FOLGE-PROMPT-GEHEIM-4a1c";
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/follow-up", run_id.as_str()),
        serde_json::json!({"prompt": markant, "access": "write"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);

    let audit = warte_auf_audit(&daten, "\"predecessor\"");
    assert!(audit.contains("\"predecessor\""));
    assert!(audit.contains(run_id.as_str()));
    assert!(audit.contains("\"access\":\"write\""));
    assert!(!audit.contains(markant), "Prompt im Audit");
    server.stoppen();
}

#[test]
fn schreibstart_steht_mit_zugriff_im_audit() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let skript = home.join("fake-schreibstart.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf 'run: run_0000000000000000000000000000000e\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad"))],
    );
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend": "claude", "cwd": cwd.to_string_lossy(), "prompt": "schreibe", "access": "write"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);

    let audit = warte_auf_audit(&daten, "\"access\":\"write\"");
    assert!(audit.contains("\"action\":\"started_at\""));
    assert!(audit.contains("\"access\":\"write\""));
    server.stoppen();
}

// ---------- R16: Aenderungen der Arbeitsflaeche ----------

#[test]
fn aenderungen_liste_und_diff_folgen_den_festgelegten_formen() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::create_dir_all(cwd.join("unter")).expect("unter");
    fs::write(cwd.join("index.html"), "<p>alt</p>\n").expect("index.html");
    fs::write(cwd.join("unter").join("alt.txt"), "alt\n").expect("alt.txt");
    let run_id = RunId::parse("run_00000000000000000000000000000020").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);

    fs::create_dir_all(ak.oben().join("unter")).expect("oben/unter");
    fs::write(ak.oben().join("neu.txt"), "neu\n").expect("neu.txt");
    fs::write(ak.oben().join("index.html"), "<p>neu</p>\n").expect("index.html");
    whiteout_anlegen(&ak.oben().join("unter").join("alt.txt"));

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let wert = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes", run_id.as_str()),
    ));
    assert_eq!(wert["working_copy"], serde_json::json!(true));
    assert_eq!(
        wert["base_display"],
        serde_json::json!(cwd.to_string_lossy())
    );
    assert_eq!(wert["truncated"], serde_json::json!(false));
    assert_eq!(eintrag_art(&wert, "neu.txt"), Some("new".to_owned()));
    assert_eq!(eintrag_typ(&wert, "neu.txt"), Some("file".to_owned()));
    assert_eq!(eintrag_art(&wert, "index.html"), Some("changed".to_owned()));
    assert_eq!(
        eintrag_art(&wert, "unter/alt.txt"),
        Some("deleted".to_owned())
    );
    assert_eq!(wert["summary"]["new"], serde_json::json!(1));
    assert_eq!(wert["summary"]["changed"], serde_json::json!(1));
    assert_eq!(wert["summary"]["deleted"], serde_json::json!(1));

    let diff = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes/diff?path=index.html", run_id.as_str()),
    ));
    assert_eq!(diff["path"], serde_json::json!("index.html"));
    assert_eq!(diff["kind"], serde_json::json!("changed"));
    assert_eq!(diff["binary"], serde_json::json!(false));
    assert_eq!(diff["too_large"], serde_json::json!(false));
    let zeilen = diff["hunks"][0]["lines"].as_array().expect("Zeilen");
    assert!(
        zeilen
            .iter()
            .any(|zeile| zeile["kind"] == "-" && zeile["text"] == "<p>alt</p>")
    );
    assert!(
        zeilen
            .iter()
            .any(|zeile| zeile["kind"] == "+" && zeile["text"] == "<p>neu</p>")
    );
    server.stoppen();
}

#[test]
fn rechteaenderung_steht_in_liste_und_diff() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("start.sh"), "echo test\n").expect("Basis");
    fs::set_permissions(cwd.join("start.sh"), fs::Permissions::from_mode(0o644))
        .expect("Basisrechte");
    let run_id = RunId::parse("run_000000000000000000000000000000ac").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("start.sh"), "echo test\n").expect("Oben");
    fs::set_permissions(
        ak.oben().join("start.sh"),
        fs::Permissions::from_mode(0o755),
    )
    .expect("Rechte");
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let pfad = format!("/api/runs/{run_id}/changes");
    let liste = json_antwort(get_cookie(&server, &cookie, &pfad));
    let rechte = serde_json::json!({"old": "644", "new": "755"});
    assert_eq!(liste["entries"][0]["kind"], "changed");
    assert_eq!(liste["entries"][0]["permissions"], rechte);
    assert_eq!(liste["state_hash"].as_str().expect("Stand").len(), 64);
    let diff = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("{pfad}/diff?path=start.sh"),
    ));
    assert_eq!(diff["permissions"], rechte);
    server.stoppen();
}

#[test]
fn aenderungen_ohne_arbeitskopie_melden_false() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000021").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(
        &speicher,
        &run_id,
        "claude",
        Some("sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        None,
        &cwd,
    );
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let wert = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes", run_id.as_str()),
    ));
    assert_eq!(wert["working_copy"], serde_json::json!(false));
    assert_eq!(wert["base_display"], serde_json::Value::Null);
    assert_eq!(wert["entries"], serde_json::json!([]));
    server.stoppen();
}

#[test]
fn aenderungen_erkennen_opaque_ordner() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::create_dir_all(cwd.join("opak")).expect("opak");
    fs::write(cwd.join("opak").join("alt.txt"), "alt\n").expect("old");
    let run_id = RunId::parse("run_00000000000000000000000000000024").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::create_dir_all(ak.oben().join("opak")).expect("oben/opak");
    opaque_markieren(&ak.oben().join("opak"));
    fs::write(ak.oben().join("opak").join("neu.txt"), "neu\n").expect("new");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let wert = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes", run_id.as_str()),
    ));
    assert_eq!(
        eintrag_art(&wert, "opak/alt.txt"),
        Some("deleted".to_owned())
    );
    assert_eq!(eintrag_art(&wert, "opak/neu.txt"), Some("new".to_owned()));
    server.stoppen();
}

#[test]
fn uebernehmen_und_verwerfen_laufen_als_echter_kindprozess() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("basis.txt"), "basis\n").expect("basis.txt");
    let run_id = RunId::parse("run_00000000000000000000000000000022").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("neu.txt"), "neu\n").expect("neu.txt");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let aenderungen_pfad = format!("/api/runs/{}/changes", run_id.as_str());
    let stand = json_antwort(get_cookie(&server, &cookie, &aenderungen_pfad))["state_hash"].clone();
    let ohne_stand = post_json(
        &server,
        &cookie,
        &format!("{aenderungen_pfad}/apply"),
        serde_json::json!({}),
    );
    assert_eq!(ohne_stand.status().as_u16(), 400);
    let veraltet = post_json(
        &server,
        &cookie,
        &format!("{aenderungen_pfad}/apply"),
        serde_json::json!({"state_hash": "0".repeat(64)}),
    );
    assert_eq!(veraltet.status().as_u16(), 409);
    assert_eq!(json_antwort(veraltet)["reason"], "state_hash");
    assert!(!cwd.join("neu.txt").exists());
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes/apply", run_id.as_str()),
        serde_json::json!({"state_hash": stand}),
    );
    assert_eq!(antwort.status().as_u16(), 200);
    let bericht = json_antwort(antwort);
    assert_eq!(bericht["new"], serde_json::json!(1));
    assert_eq!(
        bericht["target_display"],
        serde_json::json!(cwd.to_string_lossy())
    );
    assert_eq!(
        fs::read_to_string(cwd.join("neu.txt")).expect("uebernommen"),
        "neu\n"
    );
    assert!(!ak.oben().join("neu.txt").exists());

    fs::write(ak.oben().join("weg.txt"), "weg\n").expect("weg.txt");
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes/discard", run_id.as_str()),
        serde_json::json!({}),
    );
    assert_eq!(antwort.status().as_u16(), 200);
    let bericht = json_antwort(antwort);
    assert!(bericht["discarded"].is_number());
    assert_eq!(fs::read_dir(ak.oben()).expect("oben").count(), 0);
    server.stoppen();
}

#[test]
fn aenderungen_und_uebernehmen_nach_backend_wechsel_konsistent() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("basis.txt"), "basis\n").expect("basis.txt");
    let run1 = RunId::parse("run_00000000000000000000000000000023").expect("RunId 1");
    let run2 = RunId::parse("run_00000000000000000000000000000024").expect("RunId 2");
    let sess1 = "sess_11111111111111111111111111111111";
    let sess2 = "sess_22222222222222222222222222222222";
    let ak1 = Arbeitskopie::anlegen(&daten, sess1, &cwd).expect("AK 1");
    let ak2 = Arbeitskopie::anlegen(&daten, sess2, &cwd).expect("AK 2");
    fs::write(ak1.oben().join("alt.txt"), "alt\n").expect("alt.txt");
    fs::write(ak2.oben().join("neu.txt"), "neu\n").expect("neu.txt");

    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run1).expect("anlegen 1");
    lauf_in_zustand(&speicher, &run1, "succeeded");
    run_started_anhaengen(&speicher, &run1, "agy", Some(sess1), None, &cwd);
    task_submitted_anhaengen(&speicher, &run1, "erster", None);

    speicher.anlegen(&run2).expect("anlegen 2");
    lauf_in_zustand(&speicher, &run2, "succeeded");
    run_started_anhaengen(&speicher, &run2, "codex", Some(sess2), None, &cwd);
    task_submitted_anhaengen(&speicher, &run2, "zweiter", Some(run1.as_str()));

    // Fall 2: Kette ohne eigene AK im zweiten Lauf (nach Fix), uebernimmt AK des Vorlaufs.
    let run3 = RunId::parse("run_00000000000000000000000000000025").expect("RunId 3");
    let run4 = RunId::parse("run_00000000000000000000000000000026").expect("RunId 4");
    let sess3 = "sess_33333333333333333333333333333333";
    let sess4 = "sess_44444444444444444444444444444444";
    let ak3 = Arbeitskopie::anlegen(&daten, sess3, &cwd).expect("AK 3");
    fs::write(ak3.oben().join("geteilte.txt"), "geteilt\n").expect("geteilte.txt");
    speicher.anlegen(&run3).expect("anlegen 3");
    lauf_in_zustand(&speicher, &run3, "succeeded");
    run_started_anhaengen(&speicher, &run3, "agy", Some(sess3), None, &cwd);
    task_submitted_anhaengen(&speicher, &run3, "dritter", None);
    speicher.anlegen(&run4).expect("anlegen 4");
    lauf_in_zustand(&speicher, &run4, "succeeded");
    run_started_anhaengen(&speicher, &run4, "codex", Some(sess4), None, &cwd);
    task_submitted_anhaengen(&speicher, &run4, "vierter", Some(run3.as_str()));
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    // 1. Lauf2 hat eigene AK -> GET und apply muessen auf ak2 zeigen (kein 409 state_hash).
    let aend2 = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes", run2.as_str()),
    ));
    assert_eq!(eintrag_art(&aend2, "neu.txt").as_deref(), Some("new"));
    assert_eq!(eintrag_art(&aend2, "alt.txt"), None);
    let apply2 = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes/apply", run2.as_str()),
        serde_json::json!({"state_hash": aend2["state_hash"]}),
    );
    assert_eq!(apply2.status().as_u16(), 200);
    assert!(cwd.join("neu.txt").exists());
    assert!(!cwd.join("alt.txt").exists());

    // 2. Lauf4 hat keine eigene AK -> GET und apply muessen konsistent ak3 finden.
    let aend4 = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes", run4.as_str()),
    ));
    assert_eq!(eintrag_art(&aend4, "geteilte.txt").as_deref(), Some("new"));
    let apply4 = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes/apply", run4.as_str()),
        serde_json::json!({"state_hash": aend4["state_hash"]}),
    );
    assert_eq!(apply4.status().as_u16(), 200);
    assert!(cwd.join("geteilte.txt").exists());

    server.stoppen();
}

#[test]
fn verwerfen_laesst_sich_ueber_die_route_rueckgaengig_machen() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("basis.txt"), "basis\n").expect("basis.txt");
    let run_id = RunId::parse("run_00000000000000000000000000000031").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("neu.txt"), "neu\n").expect("neu.txt");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let basis_pfad = format!("/api/runs/{}/changes", run_id.as_str());
    // Ohne vorheriges Verwerfen gibt es nichts zurueckzunehmen.
    let leer = post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/discard/undo"),
        serde_json::json!({}),
    );
    assert_eq!(leer.status().as_u16(), 409);
    assert_eq!(json_antwort(leer)["reason"], "undo_unavailable");

    let verworfen = post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/discard"),
        serde_json::json!({}),
    );
    assert_eq!(verworfen.status().as_u16(), 200);
    assert!(!ak.oben().join("neu.txt").exists());
    let liste = json_antwort(get_cookie(&server, &cookie, &basis_pfad));
    assert_eq!(liste["entries"], serde_json::json!([]));
    assert_eq!(liste["undo"]["discard"], true);

    let zurueck = post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/discard/undo"),
        serde_json::json!({}),
    );
    assert_eq!(zurueck.status().as_u16(), 200);
    assert_eq!(
        fs::read_to_string(ak.oben().join("neu.txt")).expect("zurueck"),
        "neu\n"
    );
    let liste = json_antwort(get_cookie(&server, &cookie, &basis_pfad));
    assert_eq!(liste["entries"][0]["path"], "neu.txt");
    assert_eq!(liste["undo"]["discard"], false);
    server.stoppen();
}

#[test]
fn uebernehmen_laesst_sich_rueckgaengig_machen_und_verweigert_bei_aenderung() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("alt.txt"), "alt\n").expect("alt.txt");
    let run_id = RunId::parse("run_00000000000000000000000000000032").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("alt.txt"), "alt\nneu\n").expect("alt.txt oben");
    fs::write(ak.oben().join("neu.txt"), "neu\n").expect("neu.txt");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let basis_pfad = format!("/api/runs/{}/changes", run_id.as_str());
    let liste = json_antwort(get_cookie(&server, &cookie, &basis_pfad));
    let eintrag = |name: &str| {
        liste["entries"]
            .as_array()
            .expect("Eintraege")
            .iter()
            .find(|e| e["path"] == name)
            .expect("Eintrag")
            .clone()
    };
    assert_eq!(eintrag("alt.txt")["lines_added"], 1);
    assert_eq!(eintrag("alt.txt")["lines_removed"], 0);
    assert_eq!(eintrag("neu.txt")["lines_added"], 1);
    let stand = liste["state_hash"].clone();

    let bericht = json_antwort(post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/apply"),
        serde_json::json!({"state_hash": stand}),
    ));
    assert_eq!(bericht["undo_available"], true);
    assert_eq!(
        fs::read_to_string(cwd.join("alt.txt")).expect("alt"),
        "alt\nneu\n"
    );

    let zurueck = post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/apply/undo"),
        serde_json::json!({}),
    );
    assert_eq!(zurueck.status().as_u16(), 200);
    assert_eq!(
        fs::read_to_string(cwd.join("alt.txt")).expect("alt"),
        "alt\n"
    );
    assert!(!cwd.join("neu.txt").exists());
    assert_eq!(
        fs::read_to_string(ak.oben().join("neu.txt")).expect("wieder offen"),
        "neu\n"
    );

    // Erneut uebernehmen, dann von Hand weiterbearbeiten: Rueckgaengig verweigert.
    let liste = json_antwort(get_cookie(&server, &cookie, &basis_pfad));
    assert!(liste["entries"][0]["conflict"] == false);
    let erneut = post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/apply"),
        serde_json::json!({"state_hash": liste["state_hash"]}),
    );
    assert_eq!(erneut.status().as_u16(), 200);
    fs::write(cwd.join("neu.txt"), "von Hand\n").expect("Handarbeit");
    let verweigert = post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/apply/undo"),
        serde_json::json!({}),
    );
    assert_eq!(verweigert.status().as_u16(), 409);
    let wert = json_antwort(verweigert);
    assert_eq!(wert["reason"], "undo_conflicts");
    assert_eq!(wert["conflicts"], serde_json::json!(["neu.txt"]));
    assert_eq!(
        fs::read_to_string(cwd.join("neu.txt")).expect("neu"),
        "von Hand\n"
    );
    assert_eq!(
        fs::read_to_string(cwd.join("alt.txt")).expect("alt"),
        "alt\nneu\n"
    );
    server.stoppen();
}

#[test]
fn aenderungsliste_nennt_git_stand_des_zielordners() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let git = |argumente: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&cwd)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(argumente)
            .output()
    };
    if git(&["--version"]).is_err() {
        return;
    }
    assert!(
        git(&["init", "-b", "haupt"])
            .expect("init")
            .status
            .success()
    );
    fs::write(cwd.join("a.txt"), "a\n").expect("a.txt");
    assert!(git(&["add", "a.txt"]).expect("add").status.success());
    assert!(
        git(&["commit", "-m", "start"])
            .expect("commit")
            .status
            .success()
    );
    let run_id = RunId::parse("run_00000000000000000000000000000033").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("b.txt"), "b\n").expect("b.txt");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let pfad = format!("/api/runs/{}/changes", run_id.as_str());
    let liste = json_antwort(get_cookie(&server, &cookie, &pfad));
    assert_eq!(liste["git"]["repo"], true);
    assert_eq!(liste["git"]["branch"], "haupt");
    assert_eq!(liste["git"]["clean"], true);
    assert_eq!(liste["git"]["changed"], 0);
    server.stoppen();
}

#[test]
fn laufliste_und_detail_zeigen_zugriff_und_aenderungen_offen() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000023").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("eins.txt"), "eins\n").expect("eins");
    fs::write(ak.oben().join("zwei.txt"), "zwei\n").expect("zwei");
    let speicher = ledger_direkt(&daten);
    task_submitted_anhaengen_mit_zugriff(&speicher, &run_id, "test", Some(ZugriffArt::Ausfuehren));
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let eintrag = liste
        .as_array()
        .expect("Liste")
        .iter()
        .find(|eintrag| eintrag["run_id"] == run_id.as_str())
        .expect("Lauf");
    assert_eq!(eintrag["access"], serde_json::json!("exec"));
    assert_eq!(eintrag["pending_changes"], serde_json::json!(2));

    let detail = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", run_id.as_str()),
    ));
    assert_eq!(detail["access"], serde_json::json!("exec"));
    assert_eq!(detail["pending_changes"], serde_json::json!(2));
    server.stoppen();
}

// ---------- R16: Sitzungen ueberleben Neustarts ----------

fn sitzungen_pfad(daten: &Path) -> PathBuf {
    daten.join("web").join("sessions.json")
}

#[test]
fn sitzung_gilt_nach_neustart_weiter_und_datei_ist_sicher() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    // Fester Port aus der Portvergabe: ein Port-0-Port waere nach dem Stoppen frei fuer
    // jeden anderen Port-0-Bind, bevor der zweite Server ihn wieder bindet.
    let port = portvergabe::freier_port();
    let mut erster = server_starten_mit_port(&daten, &home, &[], port);
    let cookie = anmelden(&erster);
    let sitzung = sitzung_aus_cookie(&cookie);
    erster.stoppen();

    let mut zweiter = server_starten_mit_port(&daten, &home, &[], port);
    let antwort = get_cookie(
        &zweiter,
        &format!("kalnor_session_{port}={sitzung}"),
        "/api/runs",
    );
    assert_eq!(antwort.status().as_u16(), 200, "Sitzung gilt nach Neustart");
    assert_eq!(modus(&sitzungen_pfad(&daten)), 0o600);
    let inhalt = fs::read_to_string(sitzungen_pfad(&daten)).expect("Sitzungsdatei");
    assert!(!inhalt.contains(&sitzung), "Datei enthaelt die Sitzungs-ID");
    zweiter.stoppen();
}

#[test]
fn logout_sperrt_alten_stand_bei_schreibfehler_auch_nach_neustart() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let port = portvergabe::freier_port();
    let mut server = server_starten_mit_port(&daten, &home, &[], port);
    let cookie = anmelden(&server);
    let sperre = sitzungen_pfad(&daten).with_extension("json.lock");
    fs::remove_file(&sperre).unwrap();
    fs::create_dir(&sperre).unwrap();
    let antwort = post_json(&server, &cookie, "/logout", serde_json::json!({}));
    assert_eq!(antwort.status().as_u16(), 500);
    assert!(
        antwort.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    let audit = fs::read_to_string(audit_pfad(&daten)).unwrap();
    assert!(audit.lines().any(|text| {
        let zeile: Value = serde_json::from_str(text).unwrap();
        zeile["action"] == "logout" && zeile["result"] == "failed"
    }));
    assert_eq!(
        get_cookie(&server, &cookie, "/api/runs").status().as_u16(),
        401
    );
    server.stoppen();
    fs::remove_dir(&sperre).unwrap();

    let mut neu = server_starten_mit_port(&daten, &home, &[], port);
    assert_eq!(
        get_cookie(&neu, &cookie, "/api/runs").status().as_u16(),
        401
    );
    let frisch = anmelden(&neu);
    neu.stoppen();
    let mut danach = server_starten_mit_port(&daten, &home, &[], port);
    assert_eq!(
        get_cookie(&danach, &cookie, "/api/runs").status().as_u16(),
        401
    );
    assert_eq!(
        get_cookie(&danach, &frisch, "/api/runs").status().as_u16(),
        200
    );
    danach.stoppen();
}

#[test]
fn abgelaufene_sitzung_gilt_nach_neustart_nicht() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let port = portvergabe::freier_port();
    let sitzung = "sitzung-abgelaufen".to_owned();
    let ablauf = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("Uhr")
        .as_secs()
        - 10;
    fs::create_dir_all(daten.join("web")).expect("web");
    fs::write(
        sitzungen_pfad(&daten),
        serde_json::json!([{
            "hash": sha256_hex(sitzung.as_bytes()),
            "expires_at": ablauf,
            "port": port,
        }])
        .to_string(),
    )
    .expect("Sitzungsdatei");

    let mut server = server_starten_mit_port(&daten, &home, &[], port);
    let antwort = get_cookie(
        &server,
        &format!("kalnor_session_{port}={sitzung}"),
        "/api/runs",
    );
    assert_eq!(antwort.status().as_u16(), 401);
    server.stoppen();
}

#[test]
fn kaputte_sitzungsdatei_startet_ohne_sitzungen_mit_audit() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    fs::create_dir_all(daten.join("web")).expect("web");
    fs::write(sitzungen_pfad(&daten), "{kaputt").expect("kaputte Datei");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = get_cookie(&server, &cookie, "/api/runs");
    assert_eq!(antwort.status().as_u16(), 200);
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("\"action\":\"sessions\""), "Audit: {audit}");
    assert!(audit.contains("\"result\":\"failed\""), "Audit: {audit}");
    server.stoppen();
}

// ---------- verwaltete llama.cpp-Server (R22L) ----------

fn llama_voraussetzungen() -> bool {
    if !Path::new("/usr/bin/bwrap").exists() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return false;
    }
    let eigene = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let Some(eigene) = eigene.lines().find_map(|z| z.strip_prefix("0::")) else {
        return false;
    };
    let ok = fs::create_dir_all(
        Path::new("/sys/fs/cgroup")
            .join(eigene.trim_start_matches('/'))
            .join("kalnor"),
    )
    .is_ok();
    if !ok {
        eprintln!("cgroup nicht beschreibbar, Test uebersprungen");
    }
    ok
}

/// Legt eine leere Serverliste an: ohne Datei entsteht sie nur ueber den Plan `adopt` (E4), und
/// die Formularrouten antworten mit `startlist_needed`.
fn leere_serverliste(konfig: &Path) {
    fs::create_dir_all(konfig).unwrap();
    fs::write(
        konfig.join("local-servers.json"),
        r#"{"version":1,"servers":[]}"#,
    )
    .unwrap();
}

/// Audit-Zeilen der Arbeitsflaeche als JSON, in Schreibreihenfolge.
fn audit_zeilen(daten: &Path) -> Vec<Value> {
    fs::read_to_string(audit_pfad(daten))
        .unwrap_or_default()
        .lines()
        .map(|z| serde_json::from_str(z).expect("Audit-Zeile ist JSON"))
        .collect()
}

fn audit_lokal_zeile<'a>(
    zeilen: &'a [Value],
    aktion: &str,
    ergebnis: &str,
    name: &str,
) -> Option<&'a Value> {
    zeilen
        .iter()
        .find(|z| z["action"] == aktion && z["result"] == ergebnis && z["name"] == name)
}

/// Anlegen und Entfernen lokaler Server schreiben je eine Audit-Zeile mit Aktion, Ergebnis
/// und Name, auch bei Abweisung und Fehler; nie Adresse, Pfade oder Steuerzeichen.
#[test]
fn lokale_server_anlegen_und_entfernen_stehen_im_audit() {
    let (verz, daten, _cwd, home) = neues_umfeld();
    let konfig = verz.path().join("konfig");
    fs::create_dir_all(&konfig).unwrap();
    let konfig_text = konfig.to_string_lossy().into_owned();
    leere_serverliste(&konfig);
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_CONFIG", konfig_text.as_str()),
            KONFIG_STATT_STANDARD_SERVER,
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
        ],
    );
    let cookie = anmelden(&server);
    let neu = |name: &str, url: &str| {
        post_json(
            &server,
            &cookie,
            "/api/local/servers",
            serde_json::json!({"name": name, "kind": "strata", "base_url": url}),
        )
        .status()
        .as_u16()
    };
    let weg = |name: &str| {
        post_json(
            &server,
            &cookie,
            &format!("/api/local/servers/{name}/remove"),
            serde_json::json!({}),
        )
        .status()
        .as_u16()
    };
    // Anlegen.
    assert_eq!(neu("s1", "http://127.0.0.1:9"), 200);
    let zeilen = audit_zeilen(&daten);
    let z = audit_lokal_zeile(&zeilen, "local_add", "ok", "s1").expect("Audit zum Anlegen");
    assert!(z["ts"].is_string());
    // E12: derselbe Name noch einmal ist eine Rueckfrage (409) mit Audit, kein Ersetzen; mit
    // `replace` wird ersetzt.
    assert_eq!(neu("s1", "http://127.0.0.1:10"), 409);
    let zeilen = audit_zeilen(&daten);
    let z = audit_lokal_zeile(&zeilen, "local_add", "rejected", "s1").expect("Audit zum 409");
    assert_eq!(z["reason"], "Server existiert bereits");
    let liste = fs::read_to_string(konfig.join("local-servers.json")).unwrap();
    assert!(
        liste.contains("127.0.0.1:9") && !liste.contains("127.0.0.1:10"),
        "{liste}"
    );
    let ersetzt = post_json(
        &server,
        &cookie,
        "/api/local/servers",
        serde_json::json!({"name": "s1", "kind": "strata", "base_url": "http://127.0.0.1:10", "replace": true}),
    );
    assert_eq!(ersetzt.status().as_u16(), 200);
    let liste = fs::read_to_string(konfig.join("local-servers.json")).unwrap();
    assert!(
        liste.contains("127.0.0.1:10") && !liste.contains("127.0.0.1:9\""),
        "{liste}"
    );
    // Abweisung: Adresse ausserhalb von Loopback. Der Name steht im Audit, die Adresse nicht.
    assert_eq!(neu("s2", "http://192.168.1.5:1"), 400);
    let zeilen = audit_zeilen(&daten);
    let z = audit_lokal_zeile(&zeilen, "local_add", "rejected", "s2").expect("Audit zur Abweisung");
    assert!(z["reason"].is_string());
    assert!(!z.to_string().contains("192.168"), "{z}");
    // Abweisung mit Steuerzeichen im Namen: im Audit maskiert, nie roh.
    assert_eq!(neu("x\u{1b}[31m\u{9b}\u{202e}", "http://127.0.0.1:9"), 400);
    let roh = fs::read_to_string(audit_pfad(&daten)).unwrap();
    assert!(
        !roh.chars()
            .any(|c| c != '\n' && (c.is_control() || c == '\u{202e}')),
        "{roh:?}"
    );
    // Entfernen und Entfernen eines unbekannten Servers.
    assert_eq!(weg("s1"), 200);
    assert_eq!(weg("nix"), 404);
    let zeilen = audit_zeilen(&daten);
    assert!(audit_lokal_zeile(&zeilen, "local_remove", "ok", "s1").is_some());
    let z = audit_lokal_zeile(&zeilen, "local_remove", "rejected", "nix").expect("Audit 404");
    assert_eq!(z["reason"], "Server not in configuration");
    // Fehlerfall: unlesbare Konfigurationsdatei.
    fs::write(konfig.join("local-servers.json"), "kaputt").unwrap();
    // Eine ungueltige Datei wird nie ueberschrieben: 400 `config_invalid` (Abschnitt 4.4).
    assert_eq!(neu("s3", "http://127.0.0.1:9"), 400);
    assert_eq!(weg("s3"), 400);
    assert_eq!(
        fs::read_to_string(konfig.join("local-servers.json")).unwrap(),
        "kaputt"
    );
    let zeilen = audit_zeilen(&daten);
    let z = audit_lokal_zeile(&zeilen, "local_add", "failed", "s3").expect("Audit Fehler Anlegen");
    assert_eq!(z["reason"], "config_invalid");
    assert!(audit_lokal_zeile(&zeilen, "local_remove", "failed", "s3").is_some());
    // Bestandskonfiguration mit Zugangsdaten in der Adresse: der Fehlertext (der sie
    // wiedergeben kann) gelangt nie ins Audit, nur der feste Kategoriename.
    fs::write(
        konfig.join("local-servers.json"),
        r#"{"version":1,"servers":[{"name":"a","kind":"strata","base_url":"http://benutzer:geheim123@127.0.0.1:9/v1"}]}"#,
    )
    .unwrap();
    assert_eq!(neu("s4", "http://127.0.0.1:9"), 400);
    assert_eq!(weg("s4"), 400);
    let roh = fs::read_to_string(audit_pfad(&daten)).unwrap();
    assert!(
        !roh.contains("geheim123") && !roh.contains("benutzer"),
        "{roh}"
    );
    let zeilen = audit_zeilen(&daten);
    assert!(audit_lokal_zeile(&zeilen, "local_add", "failed", "s4").is_some());
    // Kein Geheimnis und kein Token im Audit.
    let roh = fs::read_to_string(audit_pfad(&daten)).unwrap();
    assert!(!roh.contains(&server.token), "Token im Audit");
    server.stoppen();
}

#[test]
fn llama_verwaltung_ueber_die_web_api() {
    if !llama_voraussetzungen() {
        return;
    }
    let (verz, daten, _cwd, home) = neues_umfeld();
    let ollama = verz.path().join("ollama");
    let hex = "ef".repeat(32);
    let mdir = ollama.join("manifests/registry.ollama.ai/library/fake");
    fs::create_dir_all(&mdir).unwrap();
    fs::create_dir_all(ollama.join("blobs")).unwrap();
    fs::write(
        ollama.join("blobs").join(format!("sha256-{hex}")),
        b"GGUF kaputt",
    )
    .unwrap();
    fs::write(
        mdir.join("1"),
        format!(r#"{{"layers":[{{"mediaType":"application/vnd.ollama.image.model","digest":"sha256:{hex}"}}]}}"#),
    )
    .unwrap();
    let fake = kalnor_bin().parent().unwrap().join("fakellama");
    let ollama_text = ollama.to_string_lossy().into_owned();
    let fake_text = fake.to_string_lossy().into_owned();
    let port = portvergabe::freier_port();
    leere_serverliste(&home.join(".config/kalnor"));
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_LLAMA_SERVER", fake_text.as_str()),
            KONFIG_STATT_STANDARD_SERVER,
            ("OLLAMA_MODELS", ollama_text.as_str()),
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
            ("KALNOR_LLAMA_IDLE_EINHEIT_S", "1"),
            ("KALNOR_LLAMA_TEST_KLON", "kopie"),
        ],
    );
    // Ohne Anmeldung kein Zugriff.
    assert_eq!(get(&server, "/api/local/managed").status().as_u16(), 401);
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/local/managed"));
    assert_eq!(liste["servers"].as_array().unwrap().len(), 0);
    assert!(
        liste["ollama_models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "fake:1")
    );
    assert!(!liste["allowed_options"].as_array().unwrap().is_empty());
    // Ungueltige Eingaben.
    let schlecht = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "managed": {"model": "ollama:fake:1", "extra_args": ["--host", "0.0.0.0"]}}),
    );
    assert_eq!(schlecht.status().as_u16(), 400);
    let schlecht = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "managed": {"model": "ollama:fake:1", "unbekannt": 1}}),
    );
    assert_eq!(schlecht.status().as_u16(), 400);
    let schlecht = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "base_url": "http://192.168.1.2:8091/v1", "managed": {"model": "ollama:fake:1"}}),
    );
    assert_eq!(schlecht.status().as_u16(), 400);
    // Anlegen.
    let ok = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "base_url": format!("http://127.0.0.1:{port}/v1"),
               "managed": {"model": "ollama:fake:1", "ctx": 2048, "idle_stop_min": 600}}),
    );
    assert_eq!(ok.status().as_u16(), 200);
    // E12: derselbe Name noch einmal ist 409 (Audit `rejected`), Ersetzen nur mit `replace`.
    let doppelt = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "base_url": format!("http://127.0.0.1:{port}/v1"),
               "managed": {"model": "ollama:fake:1", "ctx": 4096, "idle_stop_min": 600}}),
    );
    assert_eq!(doppelt.status().as_u16(), 409);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/local/managed"));
    assert_eq!(liste["servers"][0]["config"]["ctx"], 2048);
    let ersetzt = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "replace": true, "base_url": format!("http://127.0.0.1:{port}/v1"),
               "managed": {"model": "ollama:fake:1", "ctx": 2048, "idle_stop_min": 600}}),
    );
    assert_eq!(ersetzt.status().as_u16(), 200);
    let zeilen = audit_zeilen(&daten);
    assert!(audit_lokal_zeile(&zeilen, "local_add", "rejected", "llama").is_some());
    assert!(audit_lokal_zeile(&zeilen, "local_add", "ok", "llama").is_some());
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/local/managed"));
    assert_eq!(liste["servers"][0]["name"], "llama");
    assert_eq!(liste["servers"][0]["state"], "gestoppt");
    assert_eq!(liste["servers"][0]["config"]["ctx"], 2048);
    // Gestoppt: Modell trotzdem waehlbar, Zustand sichtbar.
    let server_liste = json_antwort(get_cookie(&server, &cookie, "/api/local/servers"));
    let eintrag = server_liste["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "llama")
        .unwrap();
    assert_eq!(eintrag["managed_state"], "gestoppt");
    assert_eq!(eintrag["models"][0]["id"], "llama");
    // Start, zweiter Start, Zustand.
    let start = json_antwort(post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/start",
        serde_json::json!({}),
    ));
    assert_eq!(start["started"], true, "{start}");
    let start = json_antwort(post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/start",
        serde_json::json!({}),
    ));
    assert_eq!(start["started"], false);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/local/managed"));
    assert_eq!(liste["servers"][0]["state"], "bereit");
    // Stopp.
    let stopp = json_antwort(post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/stop",
        serde_json::json!({}),
    ));
    assert_eq!(stopp["was_running"], true);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/local/managed"));
    assert_eq!(liste["servers"][0]["state"], "gestoppt");
    // Unbekannter Server, Vorschlag mit kaputter Datei, falsche Eingaben.
    assert_eq!(
        post_json(
            &server,
            &cookie,
            "/api/local/servers/nix/start",
            serde_json::json!({})
        )
        .status()
        .as_u16(),
        409
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/api/local/suggest?model=ollama:fake:1")
            .status()
            .as_u16(),
        409
    );
    assert_eq!(
        get_cookie(
            &server,
            &cookie,
            "/api/local/suggest?model=x&cache_type=evil"
        )
        .status()
        .as_u16(),
        400
    );
    assert_eq!(
        post_json(
            &server,
            &cookie,
            "/api/local/bench",
            serde_json::json!({"nope": 1})
        )
        .status()
        .as_u16(),
        400
    );
    // Entfernen raeumt auf.
    let weg = post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/remove",
        serde_json::json!({}),
    );
    assert_eq!(weg.status().as_u16(), 200);
    assert!(
        audit_lokal_zeile(&audit_zeilen(&daten), "local_remove", "ok", "llama").is_some(),
        "Entfernen eines verwalteten Servers steht im Audit"
    );
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/local/managed"));
    assert_eq!(liste["servers"].as_array().unwrap().len(), 0);
    server.stoppen();
}

/// Umfeld fuer Web-Laeufe gegen einen verwalteten `fakellama`: Ollama-Store mit dem Modell
/// `fake:1`, Konfigurationsdatei mit dem Server `llama` (gestoppt), Web-Server mit Anmeldung.
/// Der Drop haelt den Server an, auch wenn der Test vorher scheitert.
struct LlamaWeb {
    server: Server,
    cookie: String,
    cwd: PathBuf,
    ollama: PathBuf,
    daten: PathBuf,
    home: PathBuf,
    fake: PathBuf,
    port: u16,
    _verz: tempfile::TempDir,
}

impl LlamaWeb {
    /// `blob`: Inhalt des Ollama-Modells `fake:1` (mit "langsam" im Kopf laedt der Fake 6 s).
    /// `fehlende_datei`: Dateiname einer nicht vorhandenen Modell-Datei in `Kunden-Geheim-Ablage`;
    /// dann zeigt die Konfiguration auf sie statt auf das Ollama-Modell.
    fn neu(blob: &[u8], fehlende_datei: Option<&str>, extra_env: &[(&str, &str)]) -> LlamaWeb {
        let (verz, daten, cwd, home) = neues_umfeld();
        let ollama = verz.path().join("ollama");
        let hex = "ef".repeat(32);
        let mdir = ollama.join("manifests/registry.ollama.ai/library/fake");
        fs::create_dir_all(&mdir).unwrap();
        fs::create_dir_all(ollama.join("blobs")).unwrap();
        fs::write(ollama.join("blobs").join(format!("sha256-{hex}")), blob).unwrap();
        fs::write(
            mdir.join("1"),
            format!(r#"{{"layers":[{{"mediaType":"application/vnd.ollama.image.model","digest":"sha256:{hex}"}}]}}"#),
        )
        .unwrap();
        let port = portvergabe::freier_port();
        let modell = fehlende_datei.map_or_else(
            || "ollama:fake:1".to_owned(),
            |name| {
                verz.path()
                    .join("Kunden-Geheim-Ablage")
                    .join(name)
                    .to_string_lossy()
                    .into_owned()
            },
        );
        fs::create_dir_all(home.join(".config/kalnor")).unwrap();
        fs::write(
            home.join(".config/kalnor/local-servers.json"),
            serde_json::json!({"version": 1, "servers": [{
                "name": "llama", "kind": "llamacpp",
                "base_url": format!("http://127.0.0.1:{port}/v1"),
                "managed": {"model": modell, "ctx": 2048, "idle_stop_min": 600}}]})
            .to_string(),
        )
        .unwrap();
        let fake = kalnor_bin().parent().unwrap().join("fakellama");
        let ollama_text = ollama.to_string_lossy().into_owned();
        let fake_text = fake.to_string_lossy().into_owned();
        let mut env: Vec<(&str, &str)> = vec![
            ("KALNOR_LLAMA_SERVER", fake_text.as_str()),
            KONFIG_STATT_STANDARD_SERVER,
            ("OLLAMA_MODELS", ollama_text.as_str()),
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
            ("KALNOR_LLAMA_IDLE_EINHEIT_S", "1"),
            ("KALNOR_LLAMA_TEST_KLON", "kopie"),
        ];
        env.extend_from_slice(extra_env);
        let server = server_starten(&daten, &home, &env);
        let cookie = anmelden(&server);
        LlamaWeb {
            server,
            cookie,
            cwd,
            ollama,
            daten,
            home,
            fake,
            port,
            _verz: verz,
        }
    }

    /// Modell-ID des gestoppten Servers, wie die Oberflaeche sie anbietet.
    fn modell_id(&self) -> String {
        let liste = json_antwort(get_cookie(&self.server, &self.cookie, "/api/backends"));
        let id = liste
            .as_array()
            .or_else(|| liste["backends"].as_array())
            .expect("Backend-Liste")
            .iter()
            .find(|b| b["backend"] == "local")
            .and_then(|b| b["models"].as_array())
            .and_then(|m| m.first())
            .and_then(|m| m["id"].as_str())
            .expect("Modell des gestoppten Servers in der Backend-Liste");
        id.to_owned()
    }

    /// Server- und GPU-Startsperre sind frei: beide lassen sich ohne Warten selbst nehmen
    /// (nicht blockierendes `flock`), sonst haelt noch jemand eine Sperre.
    fn startsperren_frei(&self) -> bool {
        use rustix::fs::{FlockOperation::NonBlockingLockExclusive, flock};
        let ordner = self.daten.join("local-managed");
        ["llama.lock", "gpu-0.start.lock"].iter().all(|name| {
            let datei = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(ordner.join(name))
                .unwrap();
            flock(&datei, NonBlockingLockExclusive).is_ok()
        })
    }

    fn server_laeuft(&self) -> bool {
        let Ok(mut s) = std::net::TcpStream::connect_timeout(
            &([127, 0, 0, 1], self.port).into(),
            Duration::from_secs(1),
        ) else {
            return false;
        };
        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = s.write_all(b"GET /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
        let mut roh = String::new();
        let _ = s.read_to_string(&mut roh);
        roh.starts_with("HTTP/1.1 200")
    }

    fn lauf_starten(&self, modell: &str) -> HttpResponse {
        post_json(
            &self.server,
            &self.cookie,
            "/api/runs",
            serde_json::json!({"backend": "local", "cwd": self.cwd, "model": modell,
                "prompt": "sag hallo", "access": "read"}),
        )
    }

    /// Alle Ereignisse eines Laufs als JSON (aus dem Ledger).
    fn ereignisse(&self, id: &str) -> Vec<Value> {
        let ledger = SqliteLedger::oeffnen(self.daten.join("ledger.sqlite")).expect("Ledger");
        let run = RunId::parse(id).expect("Lauf-ID");
        ledger
            .ereignisse(&run)
            .expect("Ereignisse")
            .iter()
            .map(|e| serde_json::to_value(e).expect("JSON"))
            .collect()
    }

    /// Ereignisfolge eines Laufs ohne Modellanfrage: Typen in fester Reihenfolge, `seq` lueckenlos.
    /// Liefert das Ende (`run_finished`).
    fn ende_ohne_modellanfrage(&self, id: &str) -> Value {
        let ereignisse = self.ereignisse(id);
        let typen: Vec<&str> = ereignisse
            .iter()
            .map(|e| e["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            typen,
            [
                "routing_decision",
                "task_submitted",
                "run_started",
                "run_finished"
            ],
            "{ereignisse:?}"
        );
        let seq: Vec<u64> = ereignisse
            .iter()
            .map(|e| e["seq"].as_u64().unwrap())
            .collect();
        assert!(seq.windows(2).all(|p| p[1] == p[0] + 1), "{seq:?}");
        ereignisse[3]["payload"].clone()
    }

    /// Lauf starten und die Lauf-ID aus der 202-Antwort nehmen.
    fn lauf_id(&self, antwort: HttpResponse) -> String {
        let status = antwort.status().as_u16();
        let text = koerper(antwort);
        assert_eq!(status, 202, "{text}");
        serde_json::from_str::<Value>(&text).unwrap()["run_id"]
            .as_str()
            .expect("run_id")
            .to_owned()
    }

    /// Zustand des verwalteten Servers laut `kalnor local status` (JSON).
    fn server_zustand(&self) -> String {
        let o = gemeinsam::kalnor_befehl()
            .args(["local", "status", "llama", "--json"])
            .env("KALNOR_DATA", &self.daten)
            .env("HOME", &self.home)
            .env(
                "KALNOR_CONFIG",
                std::path::Path::new(&self.home).join(".config/kalnor"),
            )
            .env("KALNOR_LLAMA_SERVER", &self.fake)
            .env("OLLAMA_MODELS", &self.ollama)
            .output()
            .expect("local status");
        let j: Value = serde_json::from_slice(&o.stdout).expect("JSON");
        j["servers"][0]["state"].as_str().unwrap().to_owned()
    }
}

impl Drop for LlamaWeb {
    fn drop(&mut self) {
        let _ = gemeinsam::kalnor_befehl()
            .args(["local", "stop", "llama"])
            .env("KALNOR_DATA", &self.daten)
            .env("HOME", &self.home)
            .env(
                "KALNOR_CONFIG",
                std::path::Path::new(&self.home).join(".config/kalnor"),
            )
            .env("KALNOR_LLAMA_SERVER", &self.fake)
            .env("OLLAMA_MODELS", &self.ollama)
            .output();
    }
}

/// Ein Lauf aus der Arbeitsflaeche gegen einen gestoppten verwalteten Server: die Antwort
/// kommt mit Lauf-ID, der Autostart ist Teil des Laufs, der Lauf endet erfolgreich.
#[test]
fn web_lauf_gegen_gestoppten_verwalteten_server_startet_ihn_und_endet_erfolgreich() {
    if !llama_voraussetzungen() {
        return;
    }
    let mut w = LlamaWeb::neu(b"GGUF kaputt", None, &[]);
    assert!(!w.server_laeuft());
    let modell = w.modell_id();
    let id = w.lauf_id(w.lauf_starten(&modell));
    let zustand = warte_auf_zustand(&w.server, &w.cookie, &id, &["succeeded", "failed"]);
    assert_eq!(zustand, "succeeded", "{:?}", w.ereignisse(&id));
    assert!(
        w.server_laeuft(),
        "der Autostart muss den Server gestartet haben"
    );
    // Ledger: Anfrage und Antwort kamen vom gestarteten Server, der Lauf endet abgeschlossen.
    let typen: Vec<String> = w
        .ereignisse(&id)
        .iter()
        .map(|e| e["type"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(typen.first().map(String::as_str), Some("routing_decision"));
    assert!(typen.contains(&"usage".to_owned()), "{typen:?}");
    assert_eq!(typen.last().map(String::as_str), Some("run_finished"));
    // Zweiter Lauf: der Server laeuft schon, kein erneuter Start.
    let modell2 = w.modell_id();
    let id2 = w.lauf_id(w.lauf_starten(&modell2));
    assert_eq!(
        warte_auf_zustand(&w.server, &w.cookie, &id2, &["succeeded", "failed"]),
        "succeeded"
    );
    w.server.stoppen();
}

/// Scheitert der Autostart (Modell-Datei fehlt), antwortet die Arbeitsflaeche trotzdem mit einer
/// Lauf-ID; der Lauf endet `failed` mit fester Kategorie, ohne Modellanfrage, und keine Antwort
/// der Arbeitsflaeche enthaelt den Modellpfad.
#[test]
fn web_lauf_mit_gescheitertem_autostart_endet_failed_mit_kategorie_ohne_pfad() {
    if !llama_voraussetzungen() {
        return;
    }
    let mut w = LlamaWeb::neu(b"GGUF kaputt", Some("fehlt-modell.gguf"), &[]);
    let modell = w.modell_id();
    let antwort = w.lauf_starten(&modell);
    let status = antwort.status().as_u16();
    let start_text = koerper(antwort);
    assert_eq!(status, 202, "{start_text}");
    let id = serde_json::from_str::<Value>(&start_text).unwrap()["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    assert_eq!(
        warte_auf_zustand(&w.server, &w.cookie, &id, &["succeeded", "failed"]),
        "failed"
    );
    let ende = w.ende_ohne_modellanfrage(&id);
    assert_eq!(ende["status"], "error", "{ende}");
    assert_eq!(ende["detail"], "llama:model_unreadable", "{ende}");
    // Keine Kosten, keine Tokens.
    let laeufe = koerper(get_cookie(&w.server, &w.cookie, "/api/runs"));
    let lauf = koerper(get_cookie(&w.server, &w.cookie, &format!("/api/runs/{id}")));
    let backends = koerper(get_cookie(&w.server, &w.cookie, "/api/backends"));
    let server_liste = koerper(get_cookie(&w.server, &w.cookie, "/api/local/servers"));
    for (was, text) in [
        ("start", &start_text),
        ("laeufe", &laeufe),
        ("lauf", &lauf),
        ("backends", &backends),
        ("servers", &server_liste),
    ] {
        // Der Ordner kommt nirgends vor; der Dateiname nur dort, wo die Oberflaeche ihn
        // ausdruecklich zeigt (Backend- und Serverliste), nie in Laeufen.
        let lauf_text = matches!(was, "start" | "laeufe" | "lauf");
        for muster in ["Kunden-Geheim", "fehlt-modell", ".gguf"] {
            assert!(
                !text.contains(muster) || (!lauf_text && muster != "Kunden-Geheim"),
                "{was}: {muster} in {text}"
            );
        }
    }
    assert!(lauf.contains("llama:model_unreadable"), "{lauf}");
    // Die Hash-Kette des Laufs ist in Ordnung.
    let lauf_json: Value = serde_json::from_str(&lauf).unwrap();
    assert_eq!(lauf_json["chain_check"]["ok"], true, "{lauf}");
    let eintrag: Value = serde_json::from_str(&laeufe).unwrap();
    assert_eq!(eintrag[0]["tokens"]["requests"], 0, "{laeufe}");
    assert_eq!(w.server_zustand(), "gestoppt");
    w.server.stoppen();
}

/// Abbrechen in der Arbeitsflaeche waehrend des Autostarts: der Lauf endet `cancelled`, der
/// selbst gestartete Server ist weg (kein Waise, keine Sperre), es gab keine Modellanfrage.
#[test]
fn web_abbruch_waehrend_des_autostarts_beendet_lauf_und_server() {
    if !llama_voraussetzungen() {
        return;
    }
    let mut w = LlamaWeb::neu(b"GGUF langsam", None, &[]);
    let modell = w.modell_id();
    let id = w.lauf_id(w.lauf_starten(&modell));
    // Der Fake laedt 6 s: der Lauf laeuft, der Server steht (noch) nicht.
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        zustand_von(&w.server, &w.cookie, &id).as_deref(),
        Some("running")
    );
    assert!(!w.server_laeuft());
    let t0 = Instant::now();
    let r = post_json(
        &w.server,
        &w.cookie,
        &format!("/api/runs/{id}/cancel"),
        serde_json::json!({}),
    );
    assert_eq!(r.status().as_u16(), 200, "{}", koerper(r));
    assert_eq!(
        warte_auf_zustand(
            &w.server,
            &w.cookie,
            &id,
            &["cancelled", "failed", "succeeded"]
        ),
        "cancelled"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "Abbruch dauerte {:?}",
        t0.elapsed()
    );
    let ende = w.ende_ohne_modellanfrage(&id);
    assert_eq!(ende["status"], "killed", "{ende}");
    // Kein Waise: Server und Aufsicht sind weg, auch nach dem Ende der Ladezeit des Fakes.
    assert_eq!(w.server_zustand(), "gestoppt");
    thread::sleep(Duration::from_secs(6));
    assert!(!w.server_laeuft());
    assert_eq!(w.server_zustand(), "gestoppt");
    w.server.stoppen();
}

/// Zeitlimit waehrend des Autostarts: der Lauf endet mit `run_finished.status: timeout`, der
/// Server wird angehalten.
#[test]
fn web_zeitlimit_waehrend_des_autostarts_beendet_lauf_als_timeout() {
    if !llama_voraussetzungen() {
        return;
    }
    let mut w = LlamaWeb::neu(b"GGUF langsam", None, &[]);
    let modell = w.modell_id();
    let id = w.lauf_id(post_json(
        &w.server,
        &w.cookie,
        "/api/runs",
        serde_json::json!({"backend": "local", "cwd": w.cwd, "model": modell,
            "prompt": "sag hallo", "access": "read", "timeout_s": 2}),
    ));
    // Der Zustand `failed` ist der des Ledgers fuer `run_finished.status: timeout`.
    assert_eq!(
        warte_auf_zustand(&w.server, &w.cookie, &id, &["failed", "succeeded"]),
        "failed"
    );
    let ende = w.ende_ohne_modellanfrage(&id);
    assert_eq!(ende["status"], "timeout", "{ende}");
    assert_eq!(ende["detail"], "timeout", "{ende}");
    assert_eq!(w.server_zustand(), "gestoppt");
    thread::sleep(Duration::from_secs(6));
    assert!(!w.server_laeuft());
    w.server.stoppen();
}

/// Ein `llama-server`-Ersatz, dessen `--help` haengt (haelt Server- und GPU-Startsperre, bis
/// Frist oder Abbruch greifen).
fn haengende_hilfe(ordner: &Path) -> PathBuf {
    let skript = ordner.join("haengende-hilfe-llama");
    fs::write(&skript, "#!/bin/sh\nexec sleep 60\n").unwrap();
    fs::set_permissions(&skript, fs::Permissions::from_mode(0o755)).unwrap();
    skript
}

/// Haengendes `llama-server --help` waehrend des Autostarts: das Zeitlimit des Laufs greift
/// (nicht erst nach 30 s Hilfe-Frist), der Lauf endet `timeout` statt `llama:config_invalid`,
/// ohne Modellanfrage und ohne haengende Sperre.
#[test]
fn web_zeitlimit_greift_waehrend_haengender_server_hilfe() {
    if !llama_voraussetzungen() {
        return;
    }
    let skripte = tempfile::tempdir().unwrap();
    let hilfe = haengende_hilfe(skripte.path());
    let mut w = LlamaWeb::neu(
        b"GGUF kaputt",
        None,
        &[("KALNOR_LLAMA_SERVER", hilfe.to_str().unwrap())],
    );
    let modell = w.modell_id();
    let t0 = Instant::now();
    let id = w.lauf_id(post_json(
        &w.server,
        &w.cookie,
        "/api/runs",
        serde_json::json!({"backend": "local", "cwd": w.cwd, "model": modell,
            "prompt": "sag hallo", "access": "read", "timeout_s": 2}),
    ));
    assert_eq!(
        warte_auf_zustand(&w.server, &w.cookie, &id, &["failed", "succeeded"]),
        "failed"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(12),
        "Zeitlimit dauerte {:?}",
        t0.elapsed()
    );
    let ende = w.ende_ohne_modellanfrage(&id);
    assert_eq!(ende["status"], "timeout", "{ende}");
    assert_eq!(ende["detail"], "timeout", "{ende}");
    assert_eq!(w.server_zustand(), "gestoppt");
    // Die Startsperren sind frei: unmittelbar selbst nehmbar (sonst wuerde der Folgelauf nur
    // wegen einer haengenden Sperre in sein eigenes Zeitlimit laufen und trotzdem bestehen).
    assert!(
        w.startsperren_frei(),
        "Server- oder GPU-Startsperre nach dem Zeitlimit noch belegt"
    );
    // Ein weiterer Lauf endet ebenfalls mit Zeitlimit.
    let id2 = w.lauf_id(post_json(
        &w.server,
        &w.cookie,
        "/api/runs",
        serde_json::json!({"backend": "local", "cwd": w.cwd, "model": w.modell_id(),
            "prompt": "sag hallo", "access": "read", "timeout_s": 2}),
    ));
    assert_eq!(
        warte_auf_zustand(&w.server, &w.cookie, &id2, &["failed", "succeeded"]),
        "failed"
    );
    assert_eq!(w.ende_ohne_modellanfrage(&id2)["status"], "timeout");
    w.server.stoppen();
}

/// Haengendes `llama-server --help` bei reichlich Restzeit des Laufs: nach Ablauf der Hilfe-Frist
/// (hier per Testhaken auf 1,5 s gekuerzt, sonst 30 s) endet der Start als `llama:timeout`, nicht als
/// `llama:config_invalid`; die Startsperren sind danach frei.
#[test]
fn web_ablauf_der_hilfe_frist_endet_als_frist_nicht_als_konfigurationsfehler() {
    if !llama_voraussetzungen() {
        return;
    }
    let skripte = tempfile::tempdir().unwrap();
    let hilfe = haengende_hilfe(skripte.path());
    let mut w = LlamaWeb::neu(
        b"GGUF kaputt",
        None,
        &[
            ("KALNOR_LLAMA_SERVER", hilfe.to_str().unwrap()),
            ("KALNOR_LLAMA_HILFE_FRIST_MS", "1500"),
        ],
    );
    let modell = w.modell_id();
    let id = w.lauf_id(w.lauf_starten(&modell));
    assert_eq!(
        warte_auf_zustand(&w.server, &w.cookie, &id, &["failed", "succeeded"]),
        "failed"
    );
    let ende = w.ende_ohne_modellanfrage(&id);
    assert_eq!(ende["status"], "error", "{ende}");
    assert_eq!(ende["detail"], "llama:timeout", "{ende}");
    assert_eq!(w.server_zustand(), "gestoppt");
    assert!(
        w.startsperren_frei(),
        "Startsperre nach der Hilfe-Frist belegt"
    );
    w.server.stoppen();
}

/// Abbrechen in der Arbeitsflaeche waehrend eines haengenden `llama-server --help`: der Lauf
/// endet sofort `cancelled` (`killed`), nicht erst nach der Hilfe-Frist als Konfigurationsfehler.
#[test]
fn web_abbruch_greift_waehrend_haengender_server_hilfe() {
    if !llama_voraussetzungen() {
        return;
    }
    let skripte = tempfile::tempdir().unwrap();
    let hilfe = haengende_hilfe(skripte.path());
    let mut w = LlamaWeb::neu(
        b"GGUF kaputt",
        None,
        &[("KALNOR_LLAMA_SERVER", hilfe.to_str().unwrap())],
    );
    let modell = w.modell_id();
    let id = w.lauf_id(w.lauf_starten(&modell));
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        zustand_von(&w.server, &w.cookie, &id).as_deref(),
        Some("running")
    );
    let t0 = Instant::now();
    let r = post_json(
        &w.server,
        &w.cookie,
        &format!("/api/runs/{id}/cancel"),
        serde_json::json!({}),
    );
    assert_eq!(r.status().as_u16(), 200, "{}", koerper(r));
    assert_eq!(
        warte_auf_zustand(
            &w.server,
            &w.cookie,
            &id,
            &["cancelled", "failed", "succeeded"]
        ),
        "cancelled"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "Abbruch dauerte {:?}",
        t0.elapsed()
    );
    let ende = w.ende_ohne_modellanfrage(&id);
    assert_eq!(ende["status"], "killed", "{ende}");
    assert_eq!(w.server_zustand(), "gestoppt");
    w.server.stoppen();
}

/// Haelt ein anderer Prozess die Klonsperre laenger als das Zeitlimit, endet der Lauf `timeout`
/// (nicht `llama:clone_lock_busy`): das Zeitlimit zaehlt unabhaengig von der Sperrkategorie.
#[test]
fn web_zeitlimit_an_belegter_klonsperre_endet_als_timeout() {
    if !llama_voraussetzungen() {
        return;
    }
    let mut w = LlamaWeb::neu(b"GGUF kaputt", None, &[]);
    let modelle = w.daten.join("local-managed/models");
    fs::create_dir_all(&modelle).unwrap();
    let sperre = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(modelle.join("llama.lock"))
        .unwrap();
    rustix::fs::flock(&sperre, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let modell = w.modell_id();
    let id = w.lauf_id(post_json(
        &w.server,
        &w.cookie,
        "/api/runs",
        serde_json::json!({"backend": "local", "cwd": w.cwd, "model": modell,
            "prompt": "sag hallo", "access": "read", "timeout_s": 2}),
    ));
    assert_eq!(
        warte_auf_zustand(&w.server, &w.cookie, &id, &["failed", "succeeded"]),
        "failed"
    );
    let ende = w.ende_ohne_modellanfrage(&id);
    assert_eq!(ende["status"], "timeout", "{ende}");
    assert_eq!(ende["detail"], "timeout", "{ende}");
    assert_eq!(w.server_zustand(), "gestoppt");
    drop(sperre);
    w.server.stoppen();
}

#[test]
fn llama_web_zeigt_von_dateimodellen_nur_den_dateinamen() {
    if !llama_voraussetzungen() {
        return;
    }
    let (verz, daten, _cwd, home) = neues_umfeld();
    let modelle = verz.path().join("Kunden-Geheim-Ablage");
    fs::create_dir_all(&modelle).unwrap();
    let haupt = modelle.join("haupt-modell.gguf");
    let entwurf = modelle.join("entwurf-modell.gguf");
    let fehlt = modelle.join("fehlt-modell.gguf");
    fs::write(&haupt, b"GGUF kaputt").unwrap();
    fs::write(&entwurf, b"GGUF kaputt").unwrap();
    // Alles, woran sich der Verzeichnispfad erkennen laesst.
    let ordner = modelle.to_string_lossy().into_owned();
    let fake = kalnor_bin().parent().unwrap().join("fakellama");
    let fake_text = fake.to_string_lossy().into_owned();
    leere_serverliste(&home.join(".config/kalnor"));
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_LLAMA_SERVER", fake_text.as_str()),
            KONFIG_STATT_STANDARD_SERVER,
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
            ("KALNOR_LLAMA_IDLE_EINHEIT_S", "1"),
            ("KALNOR_LLAMA_TEST_KLON", "kopie"),
        ],
    );
    let cookie = anmelden(&server);
    let sauber = |was: &str, text: &str| {
        for muster in [ordner.as_str(), "Kunden-Geheim", "Geheim-Ablage"] {
            assert!(!text.contains(muster), "{was}: {muster} in {text}");
        }
    };
    // Anlegen (die Eingabe enthaelt den Pfad, die Antwort nicht).
    let r = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "base_url": format!("http://127.0.0.1:{}/v1", portvergabe::freier_port()),
            "managed": {"model": haupt, "draft_model": entwurf, "idle_stop_min": 600}}),
    );
    assert_eq!(r.status().as_u16(), 200);
    sauber("anlegen", &koerper(r));
    let r = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "fehlt", "base_url": format!("http://127.0.0.1:{}/v1", portvergabe::freier_port()),
            "managed": {"model": fehlt}}),
    );
    assert_eq!(r.status().as_u16(), 200);
    // Der volle Pfad bleibt in der Konfigurationsdatei.
    let datei = fs::read_to_string(home.join(".config/kalnor/local-servers.json")).unwrap();
    assert!(datei.contains(&ordner), "{datei}");
    // Liste: nur Dateinamen, keine Pfadfelder.
    let text = koerper(get_cookie(&server, &cookie, "/api/local/managed"));
    sauber("liste", &text);
    let liste: Value = serde_json::from_str(&text).unwrap();
    let konfig = &liste["servers"][0]["config"];
    assert_eq!(konfig["model_name"], "haupt-modell.gguf", "{text}");
    assert_eq!(konfig["draft_model_name"], "entwurf-modell.gguf", "{text}");
    assert!(konfig.get("model").is_none() && konfig.get("draft_model").is_none());
    assert_eq!(konfig["model_source"], "file", "{text}");
    assert_eq!(konfig["draft_model_source"], "file", "{text}");
    assert_eq!(konfig["idle_stop_min"], 600);
    // Serverliste und Backend-Liste (Modelltext des gestoppten Servers).
    let text = koerper(get_cookie(&server, &cookie, "/api/local/servers"));
    sauber("servers", &text);
    assert!(text.contains("starts on run (haupt-modell.gguf)"), "{text}");
    let text = koerper(get_cookie(&server, &cookie, "/api/backends"));
    sauber("backends", &text);
    assert!(text.contains("starts on run (haupt-modell.gguf)"), "{text}");
    // Vorschlag mit dem Pfad als Eingabe: Fehlerantwort ohne Pfad.
    let r = get_cookie(
        &server,
        &cookie,
        &format!(
            "/api/local/suggest?model={}",
            ordner.replace('/', "%2F") + "%2Fhaupt-modell.gguf"
        ),
    );
    assert_eq!(r.status().as_u16(), 409);
    sauber("suggest", &koerper(r));
    // Start einer fehlenden Datei: Fehlerantwort ohne Pfad, Diagnose im Audit-Log.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/servers/fehlt/start",
        serde_json::json!({}),
    );
    assert_eq!(r.status().as_u16(), 409);
    sauber("start-fehlt", &koerper(r));
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("Kunden-Geheim-Ablage"), "Audit: {audit}");
    // Start, Messen ohne model (der Server loest das Modell aus der Konfiguration auf), Stopp.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/start",
        serde_json::json!({}),
    );
    let (status, text) = (r.status().as_u16(), koerper(r));
    assert_eq!(status, 200, "{text}");
    sauber("start", &text);
    let text = koerper(get_cookie(&server, &cookie, "/api/local/servers"));
    sauber("servers-laufend", &text);
    let r = post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/stop",
        serde_json::json!({}),
    );
    sauber("stop", &koerper(r));
    // Messen ohne `model`: genau ein Server noetig, sonst 400; unbekannter Server 409.
    for body in [
        serde_json::json!({}),
        serde_json::json!({"servers": ["llama", "fehlt"]}),
    ] {
        let r = post_json(&server, &cookie, "/api/local/bench", body);
        assert_eq!(r.status().as_u16(), 400);
        sauber("bench-ohne-modell", &koerper(r));
    }
    let r = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"servers": ["nix"]}),
    );
    assert_eq!(r.status().as_u16(), 409);
    assert!(koerper(r).contains("server_unknown"));
    for body in [
        serde_json::json!({"servers": ["llama"], "runs": 1, "prompt_tokens": 16, "gen_tokens": 8}),
        // Ein Aufrufer mit dem vollen Pfad (wie die CLI) bekommt trotzdem nur den Namen zurueck.
        serde_json::json!({"model": haupt, "servers": ["llama"], "runs": 1, "prompt_tokens": 16, "gen_tokens": 8}),
    ] {
        let r = post_json(&server, &cookie, "/api/local/bench", body);
        assert_eq!(r.status().as_u16(), 202);
        let z = auf_zustand_warten(&server, &cookie, "done");
        let text = z.to_string();
        sauber("bench", &text);
        let e = &z["result"]["results"][0];
        // Die Messung lief wirklich (Fake-Werte), ohne Hinweis und ohne Aufraeum-Problem.
        assert_eq!(e["runs"].as_array().map(Vec::len), Some(1), "{text}");
        assert_eq!(e["median_gen_tps"], 100.0, "{text}");
        assert_eq!(e["median_prompt_tps"], 2000.0, "{text}");
        assert!(
            e["hinweis"].is_null() && e["bereinigung"].is_null(),
            "{text}"
        );
        assert_eq!(e["server"], "llama", "{text}");
        assert_eq!(e["model"], "haupt-modell.gguf", "{text}");
        assert_eq!(e["settings"]["model_name"], "haupt-modell.gguf", "{text}");
        assert_eq!(
            e["settings"]["draft_model_name"], "entwurf-modell.gguf",
            "{text}"
        );
        assert!(e["settings"].get("model").is_none(), "{text}");
        assert_eq!(e["settings"]["model_source"], "file", "{text}");
        sauber(
            "bench-status",
            &koerper(get_cookie(&server, &cookie, "/api/local/bench")),
        );
    }
    // Fremdes Server-Praefix vor dem Pfad (der Server `fehlt` ist anders konfiguriert und wird
    // uebersprungen): das Ergebnis traegt trotzdem keinen Pfad.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"model": format!("llama:{}", haupt.display()), "servers": ["fehlt"], "runs": 1}),
    );
    assert_eq!(r.status().as_u16(), 202);
    let z = auf_zustand_warten(&server, &cookie, "done");
    let text = z.to_string();
    sauber("bench-praefix", &text);
    assert_eq!(
        z["result"]["results"][0]["model"], "haupt-modell.gguf",
        "{text}"
    );
    assert!(z["result"]["results"][0]["hinweis"].is_string(), "{text}");
    sauber(
        "bench-praefix-status",
        &koerper(get_cookie(&server, &cookie, "/api/local/bench")),
    );
    // Entfernen.
    for name in ["llama", "fehlt"] {
        let r = post_json(
            &server,
            &cookie,
            &format!("/api/local/servers/{name}/remove"),
            serde_json::json!({}),
        );
        assert_eq!(r.status().as_u16(), 200);
        sauber("remove", &koerper(r));
    }
    server.stoppen();
}

fn langsames_fake_ollama() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    thread::spawn(move || {
        for s in l.incoming().flatten() {
            thread::spawn(move || {
                use std::io::{Read, Write};
                let mut s = s;
                let mut roh: Vec<u8> = Vec::new();
                let mut puffer = vec![0u8; 65536];
                loop {
                    let n = s.read(&mut puffer).unwrap_or(0);
                    roh.extend_from_slice(&puffer[..n]);
                    let text = String::from_utf8_lossy(&roh).into_owned();
                    let fertig = text.split_once("\r\n\r\n").is_some_and(|(kopf, rest)| {
                        let laenge = kopf
                            .to_ascii_lowercase()
                            .split("content-length:")
                            .nth(1)
                            .and_then(|r| {
                                r.split_whitespace()
                                    .next()
                                    .and_then(|z| z.parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        rest.len() >= laenge
                    });
                    if n == 0 || fertig {
                        break;
                    }
                }
                let anfrage = String::from_utf8_lossy(&roh).into_owned();
                if anfrage.contains("\"prompt\"") {
                    thread::sleep(Duration::from_secs(60));
                }
                let koerper = r#"{"models":[]}"#;
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{koerper}",
                    koerper.len()
                );
            });
        }
    });
    port
}

fn bench_zustand(server: &Server, cookie: &str) -> Value {
    json_antwort(get_cookie(server, cookie, "/api/local/bench"))
}

fn auf_zustand_warten(server: &Server, cookie: &str, ziel: &str) -> Value {
    let ende = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let z = bench_zustand(server, cookie);
        if z["state"] == ziel {
            return z;
        }
        assert!(
            std::time::Instant::now() < ende,
            "Zustand {ziel} nicht erreicht: {z}"
        );
        thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn bench_laeuft_im_hintergrund_und_laesst_sich_abbrechen() {
    let (_verz, daten, _cwd, home) = neues_umfeld();
    let po = langsames_fake_ollama();
    let url = format!("http://127.0.0.1:{po}/v1");
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_LOCAL_BASE_URL", url.as_str()),
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
        ],
    );
    let cookie = anmelden(&server);
    assert_eq!(bench_zustand(&server, &cookie)["state"], "idle");
    assert_eq!(
        post_json(
            &server,
            &cookie,
            "/api/local/bench/cancel",
            serde_json::json!({})
        )
        .status()
        .as_u16(),
        409
    );
    // Ungueltige Parameter: der Auftrag scheitert mit kurzer Meldung.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"model": "fake:1", "runs": 6}),
    );
    assert_eq!(r.status().as_u16(), 202);
    let z = auf_zustand_warten(&server, &cookie, "failed");
    assert_eq!(z["category"], "config_invalid", "{z}");
    // Langer Auftrag: laeuft, zweiter wird abgewiesen, Abbruch gibt alles frei.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"model": "fake:1", "runs": 1, "servers": ["ollama"]}),
    );
    assert_eq!(r.status().as_u16(), 202);
    assert_eq!(bench_zustand(&server, &cookie)["state"], "running");
    let zweiter = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"model": "fake:1"}),
    );
    assert_eq!(zweiter.status().as_u16(), 409);
    thread::sleep(Duration::from_millis(800));
    let c = post_json(
        &server,
        &cookie,
        "/api/local/bench/cancel",
        serde_json::json!({}),
    );
    assert_eq!(c.status().as_u16(), 200);
    let z = auf_zustand_warten(&server, &cookie, "cancelled");
    assert_eq!(z["category"], "aborted", "{z}");
    // Danach ist die Sperre frei.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"model": "fake:1", "runs": 1, "servers": ["ollama"]}),
    );
    assert_eq!(r.status().as_u16(), 202);
    post_json(
        &server,
        &cookie,
        "/api/local/bench/cancel",
        serde_json::json!({}),
    );
    auf_zustand_warten(&server, &cookie, "cancelled");
    server.stoppen();
}

#[test]
fn llama_web_antworten_enthalten_keine_pfade_oder_freitexte() {
    if !llama_voraussetzungen() {
        return;
    }
    const PFAD: &str = "/home/u/Kunde Geheim.gguf";
    let (_verz, daten, _cwd, home) = neues_umfeld();
    let fake = kalnor_bin().parent().unwrap().join("fakellama");
    let fake_text = fake.to_string_lossy().into_owned();
    leere_serverliste(&home.join(".config/kalnor"));
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_LLAMA_SERVER", fake_text.as_str()),
            KONFIG_STATT_STANDARD_SERVER,
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
        ],
    );
    let cookie = anmelden(&server);
    let port = portvergabe::freier_port();
    let sauber = |was: &str, text: &str| {
        for muster in ["Kunde", "Geheim", "/home", "<Pfad>"] {
            assert!(!text.contains(muster), "{was}: {muster} in {text}");
        }
    };
    // Anlegen mit ungueltiger Konfiguration (Pfad in der Eingabe): 400 mit Kategorie.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "base_url": "http://192.168.1.2:8091/v1",
                           "managed": {"model": PFAD}}),
    );
    assert_eq!(r.status().as_u16(), 400);
    let t = koerper(r);
    sauber("anlegen", &t);
    assert!(t.contains("config_invalid"), "{t}");
    // Anlegen mit Pfad-Modell, das nicht existiert.
    let ok = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "base_url": format!("http://127.0.0.1:{port}/v1"),
                           "managed": {"model": PFAD}}),
    );
    assert_eq!(ok.status().as_u16(), 200);
    // Liste: kein Log-Ende, Hinweis auf die CLI; die eigene Konfiguration bleibt ausgenommen.
    let mut liste = json_antwort(get_cookie(&server, &cookie, "/api/local/managed"));
    assert!(liste["servers"][0].get("log_tail").is_none(), "{liste}");
    assert_eq!(
        liste["servers"][0]["logs_hint"],
        "Logs: kalnor local status llama"
    );
    liste["servers"][0]["config"] = Value::Null;
    sauber("liste", &liste.to_string());
    // Start: Modell-Datei fehlt.
    let start = post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/start",
        serde_json::json!({}),
    );
    assert_eq!(start.status().as_u16(), 409);
    let t = koerper(start);
    sauber("start", &t);
    assert!(t.contains("model_unreadable"), "{t}");
    // Stopp (nichts laeuft) und unbekannter Server.
    let stopp = post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/stop",
        serde_json::json!({}),
    );
    sauber("stop", &koerper(stopp));
    let nix = post_json(
        &server,
        &cookie,
        "/api/local/servers/Kunde-Geheim/stop",
        serde_json::json!({}),
    );
    assert_eq!(nix.status().as_u16(), 409);
    let t = koerper(nix);
    assert!(t.contains("server_unknown"), "{t}");
    // Suggest mit Pfad.
    let r = get_cookie(
        &server,
        &cookie,
        "/api/local/suggest?model=%2Fhome%2Fu%2FKunde%20Geheim.gguf",
    );
    assert_eq!(r.status().as_u16(), 409);
    sauber("suggest", &koerper(r));
    // Bench: scheitert je Server; Freitexte werden durch feste Hinweise ersetzt.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"model": PFAD, "servers": ["llama"], "runs": 1}),
    );
    assert_eq!(r.status().as_u16(), 202);
    let z = auf_zustand_warten(&server, &cookie, "done");
    let t = z["result"]["results"].to_string();
    assert!(t.contains("Measurement incomplete"), "{t}");
    let mut z2 = z.clone();
    z2["result"]["results"][0]["model"] = Value::Null;
    z2["result"]["results"][0]["settings"] = Value::Null;
    sauber("bench", &z2.to_string());
    // Bench-Fehlerauftrag (ungueltige Parameter): Kategorie statt Freitext.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"model": PFAD, "runs": 6}),
    );
    assert_eq!(r.status().as_u16(), 202);
    let z = auf_zustand_warten(&server, &cookie, "failed");
    sauber("bench-fehler", &z.to_string());
    assert_eq!(z["category"], "config_invalid", "{z}");
    // Die Diagnose steht im Audit-Log.
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("Geheim"), "Audit: {audit}");
    // Kaputte Konfigurationsdatei (Pfad im serde-Fehler): Serverliste und Backend-Grund
    // zeigen nur Kategorie und festen Kurztext.
    let konfig = home.join(".config/kalnor");
    fs::create_dir_all(&konfig).unwrap();
    fs::write(
        konfig.join("local-servers.json"),
        format!(
            r#"{{"version":1,"servers":[{{"name":"a","kind":"llamacpp","base_url":"http://127.0.0.1:1/v1","managed":{{"model":"{PFAD}","/home/u/Kunde Geheim":1}}}}]}}"#
        ),
    )
    .unwrap();
    let r = get_cookie(&server, &cookie, "/api/local/servers");
    assert_eq!(r.status().as_u16(), 409);
    let t = koerper(r);
    sauber("servers", &t);
    assert!(t.contains("config_invalid"), "{t}");
    let t = koerper(get_cookie(&server, &cookie, "/api/backends"));
    sauber("backends", &t);
    assert!(t.contains("config_invalid"), "{t}");
    server.stoppen();
}

// ---------- Struktur ----------

const EINGEBETTETE_CSS: &[(&str, &str)] = &[
    ("css/tokens.css", include_str!("../src/web/css/tokens.css")),
    ("css/themes.css", include_str!("../src/web/css/themes.css")),
    ("css/base.css", include_str!("../src/web/css/base.css")),
    ("css/layout.css", include_str!("../src/web/css/layout.css")),
    (
        "css/components.css",
        include_str!("../src/web/css/components.css"),
    ),
    ("css/views.css", include_str!("../src/web/css/views.css")),
    ("app.css", include_str!("../src/web/app.css")),
];

const EINGEBETTETE_JS: &[(&str, &str)] = &[
    ("app.js", include_str!("../src/web/app.js")),
    ("app/main.js", include_str!("../src/web/app/main.js")),
    ("app/cockpit.js", include_str!("../src/web/app/cockpit.js")),
    ("app/dom.js", include_str!("../src/web/app/dom.js")),
    ("app/palette.js", include_str!("../src/web/app/palette.js")),
    (
        "app/diff_select.js",
        include_str!("../src/web/app/diff_select.js"),
    ),
    (
        "app/plan_gate.js",
        include_str!("../src/web/app/plan_gate.js"),
    ),
    (
        "app/branches.js",
        include_str!("../src/web/app/branches.js"),
    ),
    ("app/inbox.js", include_str!("../src/web/app/inbox.js")),
    (
        "app/hardware.js",
        include_str!("../src/web/app/hardware.js"),
    ),
    (
        "app/project_context.js",
        include_str!("../src/web/app/project_context.js"),
    ),
    (
        "app/seasonal.js",
        include_str!("../src/web/app/seasonal.js"),
    ),
    (
        "app/side_chat.js",
        include_str!("../src/web/app/side_chat.js"),
    ),
    (
        "app/context_doctor.js",
        include_str!("../src/web/app/context_doctor.js"),
    ),
    ("app/bundles.js", include_str!("../src/web/app/bundles.js")),
    (
        "app/elicitation.js",
        include_str!("../src/web/app/elicitation.js"),
    ),
    ("terminal.js", include_str!("../src/web/terminal.js")),
];

const ALLE_CSS: &str = concat!(
    include_str!("../src/web/css/tokens.css"),
    "\n",
    include_str!("../src/web/css/themes.css"),
    "\n",
    include_str!("../src/web/css/base.css"),
    "\n",
    include_str!("../src/web/css/layout.css"),
    "\n",
    include_str!("../src/web/css/components.css"),
    "\n",
    include_str!("../src/web/css/views.css"),
);

#[test]
fn eingebettete_dateien_sind_frei_von_gefaehrlichen_konstrukten() {
    let html = include_str!("../src/web/index.html");

    let verboten = [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "eval(",
        "new Function",
        "document.write",
        "setAttribute",
        ".href=",
        ".src=",
        "srcdoc",
        "javascript:",
        "DOMParser",
    ];
    let mut alle: Vec<(&str, &str)> = vec![("index.html", html)];
    alle.extend_from_slice(EINGEBETTETE_CSS);
    alle.extend_from_slice(EINGEBETTETE_JS);
    for (name, text) in alle {
        for muster in verboten {
            assert!(!text.contains(muster), "{name} enthaelt {muster}");
        }
        assert!(!hat_on_attribute(text), "{name} enthaelt on*-Attribut");
        assert!(!text.contains("style="), "{name} enthaelt style=-Attribut");
    }

    assert!(!html.contains("<script>"), "kein Inline-Script erlaubt");
    assert!(html.contains("<script src=\"/app.js\" defer></script>"));
    assert!(html.contains(
        "<link id=\"app-favicon\" rel=\"icon\" type=\"image/svg+xml\" href=\"/favicon.svg\">"
    ));
    let css_links = [
        "<link rel=\"stylesheet\" href=\"/css/tokens.css\">",
        "<link rel=\"stylesheet\" href=\"/css/themes.css\">",
        "<link rel=\"stylesheet\" href=\"/css/base.css\">",
        "<link rel=\"stylesheet\" href=\"/css/layout.css\">",
        "<link rel=\"stylesheet\" href=\"/css/components.css\">",
        "<link rel=\"stylesheet\" href=\"/css/views.css\">",
    ];
    let mut letzte_pos = 0;
    for link in css_links {
        let pos = html
            .find(link)
            .unwrap_or_else(|| panic!("index.html ohne {link}"));
        assert!(
            pos >= letzte_pos,
            "CSS-Layer-Reihenfolge verletzt bei {link}"
        );
        letzte_pos = pos;
    }
    assert_eq!(
        html.matches("<script").count(),
        2,
        "nur Bootstrap und /app.js einbinden"
    );
    assert!(html.contains("<script src=\"/app/theme-bootstrap.js\"></script>"));
    assert!(html.contains(
        "<link rel=\"manifest\" href=\"/manifest.webmanifest\" crossorigin=\"use-credentials\">"
    ));
    assert_eq!(
        html.matches("<link").count(),
        3 + css_links.len(),
        "nur Favicon, PWA-Manifest, sechs CSS-Assets und die validierte Paket-CSS einbinden"
    );
}

#[test]
fn modulare_asset_routen_mit_allowlist_und_schutz() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);

    // Ohne Sitzung muessen alle Asset-Routen mit 401 abgewiesen werden.
    for pfad in ["/css/tokens.css", "/css/views.css", "/app/main.js"] {
        assert_eq!(
            get(&server, pfad).status().as_u16(),
            401,
            "{pfad} nur mit Sitzung"
        );
    }

    let cookie = anmelden(&server);
    for datei in [
        "tokens.css",
        "themes.css",
        "base.css",
        "layout.css",
        "components.css",
        "views.css",
    ] {
        let mut antwort = get_cookie(&server, &cookie, &format!("/css/{datei}"));
        assert_eq!(antwort.status().as_u16(), 200, "/css/{datei}");
        assert_eq!(
            antwort
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("text/css; charset=utf-8"),
            "Content-Type /css/{datei}"
        );
        assert!(
            antwort.headers().get("content-security-policy").is_some(),
            "CSP-Header fehlt bei /css/{datei}"
        );
        let text = antwort.body_mut().read_to_string().expect("CSS-Body");
        assert!(text.contains("@layer"), "/css/{datei} ohne @layer");
    }

    for js_datei in [
        "main.js",
        "cockpit.js",
        "dom.js",
        "palette.js",
        "diff_select.js",
        "plan_gate.js",
        "branches.js",
        "inbox.js",
        "project_context.js",
    ] {
        let mut js_antwort = get_cookie(&server, &cookie, &format!("/app/{js_datei}"));
        assert_eq!(js_antwort.status().as_u16(), 200, "/app/{js_datei}");
        assert_eq!(
            js_antwort
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("text/javascript; charset=utf-8"),
            "Content-Type /app/{js_datei}"
        );
        assert!(
            js_antwort
                .headers()
                .get("content-security-policy")
                .is_some(),
            "CSP-Header fehlt bei /app/{js_datei}"
        );
        let js_text = js_antwort.body_mut().read_to_string().expect("JS-Body");
        if js_datei == "main.js" {
            assert!(
                js_text.contains("UI_STRANGLER_PHASE"),
                "/app/main.js Inhalt unerwartet"
            );
        } else {
            assert!(!js_text.is_empty(), "/app/{js_datei} darf nicht leer sein");
        }
    }

    // Unbekannte Namen und Pfad-Traversal liefern immer 404.
    for ungueltig in [
        "/css/unbekannt.css",
        "/css/..%2Fmod.rs",
        "/app/unbekannt.js",
        "/app/..%2Fmod.rs",
    ] {
        assert_eq!(
            get_cookie(&server, &cookie, ungueltig).status().as_u16(),
            404,
            "{ungueltig} muss 404 liefern"
        );
    }
    server.stoppen();
}

#[test]
fn cockpit_phase2_und_3_struktur_und_es_module_tests() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    for marker in [
        "id=\"palette-knopf\"",
        "id=\"dlg-palette\"",
        "id=\"palette-eingabe\"",
        "id=\"palette-backend\"",
        "id=\"palette-liste\"",
        "id=\"k-plan-gate\"",
        "id=\"k-plan-inhalt\"",
        "id=\"k-plan-hinweis\"",
        "id=\"k-plan-freigeben\"",
        "id=\"k-plan-abbrechen\"",
        "id=\"nk-pause-after-plan\"",
        "id=\"a-auswahl-uebernehmen\"",
        "id=\"a-auswahl-leiste\"",
        "id=\"a-auswahl-zaehler\"",
        "id=\"a-auswahl-alle\"",
        "id=\"projekt-instruktionen\"",
        "id=\"projekt-backend\"",
        "id=\"projekt-modell\"",
        "id=\"projekt-zugriff\"",
        "id=\"projekt-mcp\"",
        "id=\"projekt-notizen\"",
    ] {
        assert!(html.contains(marker), "index.html ohne {marker}");
    }
    assert!(!css.contains("999px"), "keine 999px-Pille im CSS");
    for (name, text) in EINGEBETTETE_JS {
        if name.starts_with("app/") {
            assert!(!text.contains(".style"), "{name} darf kein .style nutzen");
        }
    }

    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("node fehlt: cockpit_modules.mjs übersprungen");
        return;
    }
    let aus = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/js/cockpit_modules.mjs"
        ))
        .output()
        .expect("node");
    assert!(
        aus.status.success(),
        "cockpit_modules.mjs fehlgeschlagen: {}",
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// P1c-Struktur: Die Schrift kommt nur aus dem Binary ueber `/schrift/…` desselben Origins.
#[test]
fn schrift_route_liefert_woff2_und_ofl_text() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    assert_eq!(
        get(&server, "/schrift/kalnor-sans-400.woff2")
            .status()
            .as_u16(),
        401,
        "Schrift nur mit Sitzung"
    );
    let cookie = anmelden(&server);
    for name in [
        "kalnor-sans-400.woff2",
        "kalnor-sans-500.woff2",
        "kalnor-sans-600.woff2",
        "kalnor-mono-400.woff2",
    ] {
        let mut antwort = get_cookie(&server, &cookie, &format!("/schrift/{name}"));
        assert_eq!(antwort.status().as_u16(), 200, "{name}");
        assert_eq!(
            antwort
                .headers()
                .get("content-type")
                .and_then(|wert| wert.to_str().ok()),
            Some("font/woff2"),
            "{name}"
        );
        let csp = antwort
            .headers()
            .get("content-security-policy")
            .and_then(|wert| wert.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        assert!(csp.starts_with(CSP_HAUPT_BASIS), "CSP bei {name}: {csp}");
        let bytes = antwort.body_mut().read_to_vec().expect("Schriftdaten");
        assert!(bytes.starts_with(b"wOF2"), "{name} ist kein woff2");
        assert!(
            bytes.len() > 4000 && bytes.len() < 120_000,
            "{name}: {} Byte",
            bytes.len()
        );
    }
    let lizenz = get_cookie(&server, &cookie, "/schrift/OFL.txt");
    assert_eq!(lizenz.status().as_u16(), 200);
    let text = koerper(lizenz);
    assert!(text.contains("SIL OPEN FONT LICENSE Version 1.1"));
    assert!(text.contains("Reserved Font Name"));
    for pfad in [
        "/schrift/unbekannt.woff2",
        "/schrift/..%2Fmod.rs",
        "/schrift/kalnor-sans-700.woff2",
    ] {
        assert_eq!(
            get_cookie(&server, &cookie, pfad).status().as_u16(),
            404,
            "{pfad}"
        );
    }
    server.stoppen();
}

// ---------- Terminal in der App ----------

/// Rohe WebSocket-Verbindung (ohne Client-Bibliothek): Handshake, maskierte Rahmen senden,
/// Server-Rahmen lesen. Liefert Status und, bei 101, den Strom.
fn ws_verbinden(
    server: &Server,
    cookie: Option<&str>,
    origin: Option<&str>,
    query: &str,
) -> (u16, Option<std::net::TcpStream>) {
    use std::net::TcpStream;
    let mut strom = TcpStream::connect(("127.0.0.1", server.port)).expect("verbinden");
    strom
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("Timeout");
    let mut anfrage = format!(
        "GET /api/terminal{query} HTTP/1.1\r\nHost: kalnor.localhost:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n",
        server.port
    );
    if let Some(cookie) = cookie {
        anfrage.push_str(&format!("Cookie: {cookie}\r\n"));
    }
    if let Some(origin) = origin {
        anfrage.push_str(&format!("Origin: {origin}\r\n"));
    }
    anfrage.push_str("\r\n");
    strom
        .write_all(anfrage.as_bytes())
        .expect("Handshake senden");
    let mut kopf = Vec::new();
    let ende = Instant::now() + Duration::from_secs(10);
    while !kopf.windows(4).any(|f| f == b"\r\n\r\n") {
        assert!(Instant::now() < ende, "Handshake-Antwort fehlt");
        let mut b = [0_u8; 1];
        match strom.read(&mut b) {
            Ok(0) => break,
            Ok(_) => kopf.push(b[0]),
            Err(_) => {}
        }
    }
    let text = String::from_utf8_lossy(&kopf).into_owned();
    let status: u16 = text
        .split_whitespace()
        .nth(1)
        .and_then(|z| z.parse().ok())
        .expect("Status");
    if status == 101 {
        (status, Some(strom))
    } else {
        (status, None)
    }
}

fn ws_senden(strom: &mut std::net::TcpStream, opcode: u8, nutzlast: &[u8]) {
    let maske = [0x12_u8, 0x34, 0x56, 0x78];
    let mut rahmen = vec![0x80 | opcode];
    if nutzlast.len() < 126 {
        rahmen.push(0x80 | nutzlast.len() as u8);
    } else {
        rahmen.push(0x80 | 126);
        rahmen.extend_from_slice(&(nutzlast.len() as u16).to_be_bytes());
    }
    rahmen.extend_from_slice(&maske);
    rahmen.extend(nutzlast.iter().enumerate().map(|(i, b)| b ^ maske[i % 4]));
    strom.write_all(&rahmen).expect("Rahmen senden");
}

/// Liest Rahmen, bis `nadel` in der gesammelten Ausgabe steht (true) oder die Frist ablaeuft
/// beziehungsweise die Verbindung endet (false).
fn ws_lesen_bis(strom: &mut std::net::TcpStream, nadel: &str, frist: Duration) -> bool {
    let ende = Instant::now() + frist;
    let mut gesamt = Vec::new();
    while Instant::now() < ende {
        match ws_rahmen(strom) {
            Rahmen::Daten(d) => {
                gesamt.extend_from_slice(&d);
                if String::from_utf8_lossy(&gesamt).contains(nadel) {
                    return true;
                }
            }
            Rahmen::Nichts => {}
            Rahmen::Ende => return false,
        }
    }
    false
}

/// Wartet, bis der Server die Verbindung beendet (Close-Rahmen oder EOF).
fn ws_ende_abwarten(strom: &mut std::net::TcpStream, frist: Duration) -> bool {
    let ende = Instant::now() + frist;
    while Instant::now() < ende {
        if matches!(ws_rahmen(strom), Rahmen::Ende) {
            return true;
        }
    }
    false
}

enum Rahmen {
    Daten(Vec<u8>),
    Nichts,
    Ende,
}

fn ws_rahmen(strom: &mut std::net::TcpStream) -> Rahmen {
    let mut kopf = [0_u8; 2];
    match strom.read(&mut kopf[..1]) {
        Ok(0) => return Rahmen::Ende,
        Ok(_) => {}
        Err(f)
            if matches!(
                f.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            return Rahmen::Nichts;
        }
        Err(_) => return Rahmen::Ende,
    }
    let voll = |strom: &mut std::net::TcpStream, ziel: &mut [u8]| -> bool {
        let mut fertig = 0;
        let ende = Instant::now() + Duration::from_secs(5);
        while fertig < ziel.len() && Instant::now() < ende {
            match strom.read(&mut ziel[fertig..]) {
                Ok(0) => return false,
                Ok(n) => fertig += n,
                Err(_) => {}
            }
        }
        fertig == ziel.len()
    };
    if !voll(strom, &mut kopf[1..2]) {
        return Rahmen::Ende;
    }
    let opcode = kopf[0] & 0x0f;
    let mut laenge = usize::from(kopf[1] & 0x7f);
    if laenge == 126 {
        let mut b = [0_u8; 2];
        if !voll(strom, &mut b) {
            return Rahmen::Ende;
        }
        laenge = usize::from(u16::from_be_bytes(b));
    } else if laenge == 127 {
        let mut b = [0_u8; 8];
        if !voll(strom, &mut b) {
            return Rahmen::Ende;
        }
        laenge = usize::try_from(u64::from_be_bytes(b)).expect("Laenge");
    }
    let mut nutzlast = vec![0_u8; laenge];
    if !voll(strom, &mut nutzlast) {
        return Rahmen::Ende;
    }
    if opcode == 8 {
        Rahmen::Ende
    } else if opcode == 2 {
        Rahmen::Daten(nutzlast)
    } else {
        Rahmen::Nichts
    }
}

fn setsid_da() -> bool {
    std::env::var_os("PATH")
        .is_some_and(|pfade| std::env::split_paths(&pfade).any(|p| p.join("setsid").is_file()))
}

fn terminal_umgebung() -> [(&'static str, &'static str); 3] {
    [
        ("SHELL", "/bin/sh"),
        ("DEEPSEEK_API_KEY", "geheim123456789abc"),
        ("MEIN_DIENST_TOKEN", "geheim123456789abc"),
    ]
}

fn terminal_erlauben(server: &Server, cookie: &str, an: bool) {
    let antwort = post_json(
        server,
        cookie,
        "/api/terminal/settings",
        serde_json::json!({"enabled": an}),
    );
    assert_eq!(antwort.status().as_u16(), 200);
}

#[test]
fn terminal_ist_standardmaessig_aus_und_der_server_lehnt_ab() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &terminal_umgebung());
    let cookie = anmelden(&server);
    let einstellung = json_antwort(get_cookie(&server, &cookie, "/api/terminal/settings"));
    assert_eq!(einstellung["enabled"], false);
    let (status, _) = ws_verbinden(&server, Some(&cookie), Some(&server.origin()), "");
    assert_eq!(status, 403, "aus: Verbindung abgelehnt");

    // Schalter nur per POST mit X-Kalnor und Origin.
    assert_eq!(
        post_json_ohne_origin(&server, &cookie, "/api/terminal/settings")
            .status()
            .as_u16(),
        403
    );
    let (status, _) = ws_verbinden(&server, Some(&cookie), Some(&server.origin()), "");
    assert_eq!(status, 403, "weiter aus nach abgelehntem POST");

    // Ein / ist serverseitig gespeichert, andere Felder bleiben erhalten.
    let konfig = home.join(".config/kalnor/web.v1.json");
    fs::create_dir_all(konfig.parent().expect("Ordner")).expect("Konfigordner");
    fs::write(&konfig, r#"{"general_dir": "~/Kalnor/Allgemein"}"#).expect("Konfig");
    terminal_erlauben(&server, &cookie, true);
    let gespeichert: Value =
        serde_json::from_str(&fs::read_to_string(&konfig).expect("lesen")).expect("JSON");
    assert_eq!(gespeichert["terminal_enabled"], true);
    assert_eq!(gespeichert["general_dir"], "~/Kalnor/Allgemein");
    assert_eq!(
        fs::metadata(&konfig).expect("Meta").permissions().mode() & 0o777,
        0o600
    );
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("\"terminal_setting\""), "{audit}");
    terminal_erlauben(&server, &cookie, false);
    let (status, _) = ws_verbinden(&server, Some(&cookie), Some(&server.origin()), "");
    assert_eq!(status, 403);
    server.stoppen();
}

#[test]
fn terminal_verlangt_sitzung_und_exakten_origin() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &terminal_umgebung());
    let cookie = anmelden(&server);
    terminal_erlauben(&server, &cookie, true);
    let (status, _) = ws_verbinden(&server, None, Some(&server.origin()), "");
    assert_eq!(status, 401, "ohne Cookie");
    let (status, _) = ws_verbinden(
        &server,
        Some("kalnor_session_1=falsch"),
        Some(&server.origin()),
        "",
    );
    assert_eq!(status, 401, "falsches Cookie");
    let (status, _) = ws_verbinden(&server, Some(&cookie), None, "");
    assert_eq!(status, 403, "ohne Origin");
    for origin in [
        "http://evil.example",
        "http://127.0.0.1:1",
        format!("http://kalnor.localhost:{}", server.port + 1).as_str(),
        format!("https://kalnor.localhost:{}", server.port).as_str(),
    ] {
        let (status, _) = ws_verbinden(&server, Some(&cookie), Some(origin), "");
        assert_eq!(status, 403, "Origin {origin}");
    }
    server.stoppen();
}

#[test]
fn terminal_echo_umgebung_limit_und_ende() {
    if !setsid_da() {
        eprintln!("setsid fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &terminal_umgebung());
    let cookie = anmelden(&server);
    terminal_erlauben(&server, &cookie, true);
    let origin = server.origin();

    let (status, strom) = ws_verbinden(&server, Some(&cookie), Some(&origin), "?cols=100&rows=30");
    assert_eq!(status, 101);
    let mut erstes = strom.expect("Strom");
    ws_senden(&mut erstes, 2, b"echo kalnor-$((1+1))\n");
    assert!(
        ws_lesen_bis(&mut erstes, "kalnor-2", Duration::from_secs(10)),
        "Echo des Befehls"
    );
    // Keine Schluessel in der Umgebung; Groesse stammt aus der Abfrage und aus resize.
    ws_senden(
        &mut erstes,
        2,
        b"echo K=$(env | grep -c -E '_API_KEY|_TOKEN|_SECRET')\n",
    );
    assert!(
        ws_lesen_bis(&mut erstes, "K=0", Duration::from_secs(10)),
        "Umgebung ohne Schluessel"
    );
    ws_senden(&mut erstes, 2, b"echo S=$(stty size | tr ' ' x)\n");
    assert!(ws_lesen_bis(
        &mut erstes,
        "S=30x100",
        Duration::from_secs(10)
    ));
    ws_senden(&mut erstes, 1, br#"{"resize":[90,20]}"#);
    ws_senden(&mut erstes, 2, b"echo R=$(stty size | tr ' ' x)\n");
    assert!(
        ws_lesen_bis(&mut erstes, "R=20x90", Duration::from_secs(10)),
        "resize"
    );

    // Limit 4.
    let mut weitere = Vec::new();
    for _ in 0..3 {
        let (status, strom) = ws_verbinden(&server, Some(&cookie), Some(&origin), "");
        assert_eq!(status, 101);
        weitere.push(strom.expect("Strom"));
    }
    let (status, _) = ws_verbinden(&server, Some(&cookie), Some(&origin), "");
    assert_eq!(status, 429, "fuenftes Terminal");

    // Die Shell endet mit `exit`; danach ist wieder Platz.
    ws_senden(&mut erstes, 2, b"exit\n");
    assert!(
        ws_ende_abwarten(&mut erstes, Duration::from_secs(10)),
        "Ende nach exit"
    );
    let ende = Instant::now() + Duration::from_secs(10);
    let mut sechstes = loop {
        let (status, strom) = ws_verbinden(&server, Some(&cookie), Some(&origin), "");
        if status == 101 {
            break strom.expect("Strom");
        }
        assert!(Instant::now() < ende, "Platz wird nicht frei: {status}");
        thread::sleep(Duration::from_millis(200));
    };

    // Abmelden beendet alle Terminals.
    let antwort = agent()
        .post(server.pfad_url("/logout").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .header("X-Kalnor", "1")
        .header("Origin", origin.as_str())
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("POST /logout");
    assert_eq!(antwort.status().as_u16(), 200);
    assert!(
        ws_ende_abwarten(&mut sechstes, Duration::from_secs(10)),
        "Ende beim Abmelden"
    );
    for strom in &mut weitere {
        assert!(
            ws_ende_abwarten(strom, Duration::from_secs(10)),
            "Ende beim Abmelden"
        );
    }
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("\"terminal_open\""), "{audit}");
    assert!(audit.contains("\"terminal_close\""), "{audit}");
    assert!(!audit.contains("kalnor-2"), "kein Inhalt im Audit");
    server.stoppen();
}

#[test]
fn terminal_endet_wenn_der_schalter_ausgeschaltet_wird() {
    if !setsid_da() {
        eprintln!("setsid fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &terminal_umgebung());
    let cookie = anmelden(&server);
    terminal_erlauben(&server, &cookie, true);
    let (status, strom) = ws_verbinden(&server, Some(&cookie), Some(&server.origin()), "");
    assert_eq!(status, 101);
    let mut strom = strom.expect("Strom");
    terminal_erlauben(&server, &cookie, false);
    assert!(ws_ende_abwarten(&mut strom, Duration::from_secs(10)));
    server.stoppen();
}

/// Strukturregeln fuer den Terminal-Client und das eingebettete xterm.js: terminal.js folgt den
/// Regeln des eigenen Client-Codes, xterm.mjs ist als Fremdcode ausgenommen (eigene Datei,
/// Patch fuer die CSP), die CSP bleibt unveraendert.
#[test]
fn terminal_struktur_csp_unveraendert_und_xterm_gepatcht() {
    let js = include_str!("../src/web/terminal.js");
    for muster in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "eval(",
        "new Function",
        "document.write",
        "setAttribute",
        ".href=",
        ".src=",
        "srcdoc",
        "javascript:",
        "DOMParser",
        "style=",
        "createElement",
    ] {
        assert!(!js.contains(muster), "terminal.js enthaelt {muster}");
    }
    assert!(
        !js.contains("window.addEventListener"),
        "keine Fensternachrichten"
    );
    assert_eq!(js.matches("new WebSocket(").count(), 1);
    assert!(
        js.contains("\"ws://\" + window.location.host"),
        "nur der eigene Origin"
    );
    let xterm = include_str!("../src/web/vendor/xterm/xterm.mjs");
    assert!(
        !xterm.contains("createElement(\"style\")"),
        "kein <style>-Element"
    );
    assert!(
        !xterm.contains("setAttribute(\"style\""),
        "kein style-Attribut"
    );
    assert!(!xterm.contains("eval(") && !xterm.contains("new Function"));
    assert!(xterm.contains("adoptedStyleSheets"));
    let readme = include_str!("../src/web/vendor/xterm/README.md");
    assert!(
        readme.contains("sha512-TQwDdQGtwwDt"),
        "Pruefsumme dokumentiert"
    );
    assert!(
        include_str!("../src/web/vendor/xterm/LICENSE").contains("Permission is hereby granted")
    );
    assert!(include_str!("../../../docs/lizenzen.md").contains("xterm.js"));
    // Die CSP bleibt wie sie war: kein unsafe-inline, kein ws:, connect-src 'self'.
    let server = include_str!("../src/web/mod.rs");
    assert!(server.contains(
        "default-src 'none'; font-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; media-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
    ));
    assert!(!server.contains("unsafe-inline"));
}

/// P1c-Struktur: Schrift-Regeln im Strukturtest. Nur `font-src 'self'` kommt zur CSP dazu, jede
/// `url(` im CSS zeigt auf eine eingebundene Schriftdatei, kein `@import`, keine fremde Adresse,
/// der Schriftstapel nennt IBM Plex mit Rueckfall und ohne Inter, der OFL-Text liegt bei.
#[test]
fn schrift_regeln_im_strukturtest() {
    let css = ALLE_CSS;
    let html = include_str!("../src/web/index.html");
    let server = include_str!("../src/web/mod.rs");
    assert_eq!(
        server.matches("font-src").count(),
        1,
        "genau eine font-src-Angabe"
    );
    assert!(server.contains("default-src 'none'; font-src 'self'; script-src 'self';"));
    for (name, text) in EINGEBETTETE_CSS
        .iter()
        .chain(EINGEBETTETE_JS.iter())
        .chain(std::iter::once(&("index.html", html)))
    {
        assert!(!text.contains("@import"), "{name}: kein @import");
        assert!(
            !text.contains("fonts.googleapis"),
            "{name}: keine fremde Schrift"
        );
    }
    for (name, text) in EINGEBETTETE_CSS
        .iter()
        .chain(std::iter::once(&("index.html", html)))
    {
        assert!(
            !text.contains("http://") && !text.contains("https://"),
            "{name}: keine absolute Adresse im Markup oder CSS"
        );
    }
    assert_eq!(css.matches("@font-face").count(), 4, "vier Schnitte");
    for (i, _) in css.match_indices("url(") {
        let rest = &css[i..];
        assert!(
            rest.starts_with("url(\"/schrift/kalnor-"),
            "url( nur fuer eingebundene Schriften: {}",
            &rest[..rest.len().min(60)]
        );
        let datei = rest
            .trim_start_matches("url(\"/schrift/")
            .split('"')
            .next()
            .expect("Dateiname");
        assert!(
            server.contains(&format!("include_bytes!(\"schrift/{datei}\")")),
            "{datei} ist nicht eingebunden"
        );
    }
    assert!(css.contains("\"IBM Plex Sans\", system-ui, \"Segoe UI\", sans-serif"));
    assert!(css.contains("\"IBM Plex Mono\", \"Noto Sans Mono\", ui-monospace, monospace"));
    assert!(
        !css.contains("Inter,") && !css.contains("Inter\""),
        "Inter ist gestrichen"
    );
    let ofl = include_str!("../src/web/schrift/OFL.txt");
    assert!(ofl.contains("SIL OPEN FONT LICENSE Version 1.1"));
    assert!(ofl.contains("Copyright © 2017 IBM Corp."));
}

/// P1c-Struktur: Strukturregeln des Fenstergeruests. Breiten schreibt nur `layoutCssSetzen`
/// (CSSOM), sonst greift kein Code auf `.style` zu; jede Zone hat ihren Griff als Separator mit
/// Tastaturfokus; die Reiterleiste des Arbeitsbereichs folgt dem APG-Muster; es gibt eine
/// Live-Region; jeder Bereich der Registry hat seinen Inhalt im Markup.
#[test]
fn fenstergeruest_strukturregeln() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");

    // Zwei sanktionierte Stellen: die Breiten (`layoutCssSetzen`) und die Position des
    // Aktionsmenues (`menuePlatzieren`, Variablen --menue-x/-y am Popover).
    assert_eq!(
        js.matches(".style.setProperty").count(),
        2,
        "genau zwei Stellen setzen CSS-Variablen"
    );
    assert_eq!(
        js.matches(".style").count(),
        2,
        "kein weiterer Zugriff auf .style"
    );
    let menue_stelle = js
        .split("function menuePlatzieren(x, y, rechtsbuendig) {")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("menuePlatzieren");
    assert!(menue_stelle.contains("--menue-x") && menue_stelle.contains("--menue-y"));
    let stelle = js
        .split("function layoutCssSetzen(breiten) {")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("layoutCssSetzen");
    assert!(stelle.contains("document.documentElement"));
    assert!(stelle.contains(".style.setProperty"));
    for variable in [
        "--breite-links",
        "--breite-arbeitsbereich",
        "--breite-details",
        "--hoehe-eingabe",
    ] {
        assert!(
            css.contains(&format!("{variable}: ")),
            "{variable} fehlt auf :root"
        );
        assert!(
            css.contains(&format!("var({variable})")),
            "{variable} wird nicht benutzt"
        );
        assert!(
            js.contains(&format!("\"{variable}\"")),
            "{variable} im Client"
        );
    }

    for (zone, ziel) in [
        ("liste", "spalte"),
        ("arbeit", "z-arbeit"),
        ("details", "z-details"),
    ] {
        let anfang = html
            .find(&format!("id=\"griff-{zone}\""))
            .unwrap_or_else(|| panic!("Griff {zone} fehlt"));
        let tag_anfang = html[..anfang].rfind('<').expect("Tag-Anfang");
        let tag_ende = anfang + html[anfang..].find('>').expect("Tag-Ende");
        let tag = &html[tag_anfang..=tag_ende];
        for teil in [
            "role=\"separator\"",
            "tabindex=\"0\"",
            "aria-orientation=\"vertical\"",
            "aria-label=\"",
        ] {
            assert!(tag.contains(teil), "Griff {zone} ohne {teil}: {tag}");
        }
        assert!(
            tag.contains(&format!("aria-controls=\"{ziel}\"")),
            "Griff {zone}: {tag}"
        );
    }
    for (id, ziel) in [
        ("griff-start-eingabe", "c-prompt"),
        ("griff-folge-eingabe", "folge-prompt"),
    ] {
        let anfang = html
            .find(&format!("id=\"{id}\""))
            .unwrap_or_else(|| panic!("Griff {id} fehlt"));
        let tag_anfang = html[..anfang].rfind('<').expect("Tag-Anfang");
        let tag_ende = anfang + html[anfang..].find('>').expect("Tag-Ende");
        let tag = &html[tag_anfang..=tag_ende];
        for teil in [
            "role=\"separator\"",
            "tabindex=\"0\"",
            "aria-orientation=\"horizontal\"",
            "aria-label=\"",
        ] {
            assert!(tag.contains(teil), "Griff {id} ohne {teil}: {tag}");
        }
        assert!(
            tag.contains(&format!("aria-controls=\"{ziel}\"")),
            "Griff {id}: {tag}"
        );
    }
    assert!(
        js.contains(
            "details: { variable: \"--breite-details\", min: 260, max: 640, standard: 320, richtung: -1, name: \"Details\" }"
        ),
        "Rechte Detailsspalte muss bis 640 px verbreiterbar sein wie die linke Liste"
    );

    for teil in [
        "setPointerCapture",
        "\"dblclick\"",
        "ariaValueNow",
        "ariaValueMax",
    ] {
        assert!(js.contains(teil), "Griffe ohne {teil}");
    }

    // Reiter nach ARIA-APG: tablist, Pfeile, Pos1/Ende, Roving-Tabindex, aria-controls
    let reiter = html
        .split("id=\"d-reiter\"")
        .nth(1)
        .and_then(|t| t.split("</div>").next())
        .expect("Reiterleiste");
    assert!(
        !reiter.contains("tab-verlauf"),
        "der Verlauf ist kein Reiter mehr"
    );
    assert_eq!(reiter.matches("role=\"tab\"").count(), 7);
    assert_eq!(reiter.matches("aria-controls=\"panel-").count(), 7);
    let tasten = js
        .split("function reiterTasten(ereignis) {")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("reiterTasten");
    for taste in ["ArrowRight", "ArrowLeft", "Home", "End"] {
        assert!(tasten.contains(taste), "Reiter ohne {taste}");
    }
    assert!(js.contains("k.tabIndex = k === gewaehlt ? 0 : -1;"));

    assert!(html.contains(
        "<div id=\"live\" class=\"sr-only\" aria-live=\"polite\" aria-atomic=\"true\"></div>"
    ));
    let registry = js
        .split("const BEREICHE = [")
        .nth(1)
        .and_then(|t| t.split("\n];").next())
        .expect("Registry");
    let mut anzahl = 0;
    for zeile in registry.lines().filter(|z| z.contains("id: \"")) {
        let id = zeile
            .split("id: \"")
            .nth(1)
            .and_then(|t| t.split('"').next())
            .expect("id");
        assert!(
            html.contains(&format!("data-bereich=\"{id}\"")),
            "Bereich {id} ohne Markup"
        );
        anzahl += 1;
    }
    assert!(anzahl >= 3, "Registry mit {anzahl} Bereichen");
    assert!(html.contains("<template id=\"t-bereich-kopf\">"));
    let startlink = html
        .split("<nav id=\"rail\"")
        .nth(1)
        .and_then(|rail| rail.split("<a ").nth(1))
        .and_then(|link| link.split("</a>").next())
        .expect("Link zur Startseite");
    for merkmal in [
        "href=\"#/\"",
        "data-i18n-aria-label=\"nav.home\"",
        "data-i18n-title=\"nav.home\"",
        "<use href=\"#i-home\"",
    ] {
        assert!(startlink.contains(merkmal), "{merkmal} fehlt im Startlink");
    }
    assert!(!startlink.contains("<span"));
    assert!(html.contains("<symbol id=\"i-home\""));
    assert!(css.contains("width: var(--breite-rail);") && css.contains("--breite-rail: 56px;"));
    // Speicher nur in try/catch
    let speicher = js
        .split("function layoutRoh() {")
        .nth(1)
        .and_then(|t| t.split("function layoutLaden()").next())
        .expect("Speicher");
    assert_eq!(
        speicher.matches("localStorage").count(),
        speicher.matches("try {").count(),
        "jeder Zugriff auf localStorage in try"
    );
}

/// P1c-Struktur: Fuehrt die reinen Funktionen des Fenstergeruests (app.js, „P1c: Fenstergerüst“
/// bis „Fenstergerüst: DOM“) in Node aus: Breiten und Grenzen, Verdraengung, Verlauf >= 520 px,
/// Tastatur am Griff, Lesen, Neuladen und Zuruecksetzen des gespeicherten Zustands.
#[test]
fn fenstergeruest_breite_reset_und_tastatur() {
    let js = include_str!("../src/web/app.js");
    let logik = js
        .split("/* ---------- P1c: Fenstergerüst ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Fenstergerüst: DOM ---------- */")
                .next()
        })
        .expect("Logik des Fenstergeruests");
    for verboten in ["document", "window", "localStorage", "$("] {
        assert!(
            !logik.contains(verboten),
            "reine Layout-Logik enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test des Fenstergeruests uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    const TR_STUB: &str = "function tr(_k, f, p) { if (typeof f === 'string' && p) { let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{' + k + '}').join(String(v)); return t; } return f; }\n";
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!(
            "{TR_STUB}/* ---------- P1c: Fenstergerüst ----------{logik}\n{}",
            include_str!("js/layout_geruest.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Fuehrt den Originalcode des Markdown-Renderers (app.js, „Markdown: Logik“ bis „Markdown: Ende“) in Node
/// aus: Antworttext wird zu DOM-Knoten (nur textContent), boesartige Eingaben (Skript-Tags, javascript:-
/// Links, HTML im Text) werden nie ausfuehrbar; Unbekanntes bleibt Text.
#[test]
fn markdown_renderer_macht_aus_boesartigem_text_nichts_ausfuehrbares() {
    let js = include_str!("../src/web/app.js");
    let logik = js
        .split("/* ---------- Markdown: Logik ----------")
        .nth(1)
        .and_then(|t| t.split("/* ---------- Markdown: Ende ---------- */").next())
        .expect("Logik des Markdown-Renderers");
    for verboten in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "setAttribute",
        "window",
        "localStorage",
        "$(",
    ] {
        assert!(
            !logik.contains(verboten),
            "Markdown-Code enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test des Markdown-Renderers uebersprungen");
        return;
    }
    let vorlage = include_str!("js/markdown_render.js");
    let (kopf, szenarien) = vorlage
        .split_once("// ---- Szenarien ----")
        .expect("Szenarien");
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!("{kopf}\n/* ---------- Markdown: Logik ----------{logik}\n// ---- Szenarien ----{szenarien}"),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Listenlogik (app.js, „Liste nach Projekt: Logik“ bis „Liste nach Projekt: Ende“) in Node: Gruppierung
/// nach Projekt (jedes Gespraech genau einmal, Allgemein zuletzt), gemerkte Werte, Fenstertitel.
#[test]
fn liste_nach_projekt_gruppiert_jedes_gespraech_einmal() {
    let js = include_str!("../src/web/app.js");
    let logik = js
        .split("/* ---------- Liste nach Projekt: Logik ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Liste nach Projekt: Ende ---------- */")
                .next()
        })
        .expect("Listenlogik");
    for verboten in ["document", "window", "localStorage", "$("] {
        assert!(
            !logik.contains(verboten),
            "reine Listenlogik enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test der Listenlogik uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    let s_tr = "function tr(_k, f, p) { if (typeof f === 'string' && p) { let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{' + k + '}').join(String(v)); return t; } return f; }\n";
    fs::write(
        &datei,
        format!(
            "{s_tr}/* ---------- Liste nach Projekt: Logik ----------{logik}\n{}",
            include_str!("js/liste_projekte.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Struktur der Liste links, Stilreste nach Werkbuch: keine Pillen, kein Gruen ausser im Diff, keine
/// Seitenstreifen am Du-Block und am Ketten-Urteil, Icons aus Templates, Braucht-dich-Zaehler.
#[test]
fn arbeitsbereich_aenderungen_struktur_rueckgaengig_statt_bestaetigung() {
    let html = include_str!("../src/web/index.html");
    let js = include_str!("../src/web/app.js");
    let css = ALLE_CSS;
    // Verwerfen fragt nicht mehr; nur der Konflikt-Dialog beim Uebernehmen bleibt.
    assert!(
        !html.contains("dlg-verwerfen"),
        "Verwerfen-Dialog ist entfallen"
    );
    assert!(html.contains("id=\"dlg-uebernehmen\""));
    for id in [
        "id=\"a-git\"",
        "data-f=\"uebernehmen\"",
        "data-f=\"verwerfen\"",
        "data-f=\"zaehler\"",
    ] {
        assert!(html.contains(id), "index.html ohne {id}");
    }
    for muster in [
        "/changes/apply/undo",
        "/changes/discard/undo",
        "hinweisZeigen(",
        "function verwerfenSofort",
        "function uebernehmenSofort",
        "lines_added",
    ] {
        assert!(js.contains(muster), "app.js ohne {muster}");
    }
    // Diff: Plus gruen, Minus blau (Konzept 21.11.), nie Farbe allein (Zeichen im Text).
    assert!(css.contains(".minus-zahl { color: var(--diff_minus); }"));
    assert!(css.contains(".dz-minus .dzeichen { color: var(--diff_minus); }"));
    // Nur Text ueber textContent/Knoten, kein HTML aus Antworten.
    assert!(!js.contains("innerHTML"));
}

#[test]
fn liste_nach_projekt_struktur_und_stilreste() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");
    assert!(!css.contains("999px"), "Pille (border-radius 999px) im CSS");
    assert!(!html.contains(" style="), "style= im HTML");
    for id in [
        "id=\"braucht-knopf\"",
        "id=\"braucht-menue\"",
        "data-liste-ansicht=\"projekte\"",
        "data-liste-ansicht=\"zuletzt\"",
        "<template id=\"t-gruppe\">",
    ] {
        assert!(html.contains(id), "index.html ohne {id}");
    }
    assert!(js.contains("document.title = fensterTitel("));
    assert!(!js.contains("innerHTML"));
    // Gruen nur im Diff: --ok ist neutral, die Diff-Regeln nutzen --diff_plus direkt
    assert!(css.contains("--ok: var(--text_2);"));
    assert!(!css.contains("--ok: var(--diff_plus)"));
    {
        let block = ".k-urteil {";
        let rumpf = css
            .split(block)
            .nth(1)
            .and_then(|t| t.split('}').next())
            .expect(block);
        assert!(!rumpf.contains("border-left"), "Seitenstreifen in {block}");
    }
    // Du-Block: kompakte rechtsbuendige Bubble ohne vollen Rahmen
    let du = css
        .split(".nachricht.auftrag {")
        .nth(1)
        .and_then(|t| t.split('}').next())
        .expect("Du-Block");
    assert!(du.contains("margin-left: auto;") && du.contains("border-radius: 14px;"));
    assert!(!du.contains("border: 1px"), "voller Rahmen am Du-Block");
    assert!(
        !css.contains(".k-urteil.z-ok"),
        "Urteilsstreifen in Zustandsfarbe"
    );
    assert!(
        !css.contains(".lauf.gewaehlt::before"),
        "Randstreifen an der gewaehlten Zeile"
    );
    // Kennzahlkarten im Details-Bereich: Wertezeile statt Karten
    let zahlen = css
        .split(".d-zahlen div {")
        .nth(1)
        .and_then(|t| t.split('}').next())
        .expect("d-zahlen");
    assert!(!zahlen.contains("background") && !zahlen.contains("border-radius"));
    // Markdown-Listen: Marker sichtbar
    assert!(css.contains("list-style: disc outside;"));
    assert!(css.contains(".md-liste > li {\n  display: list-item;"));
}

/// Fuehrt den Originalcode der Tastenregel (app.js, „Sendetaste: Logik“ bis „Sendetaste: Ende“) in
/// Node aus: Enter sendet, Umschalt+Enter bricht um, Strg+Enter reiht waehrend eines Laufs ein (sonst
/// sendet es), alte Belegung, IME-Komposition sendet nie.
#[test]
fn sendetaste_regel_enter_umschalt_strg_und_komposition() {
    let js = include_str!("../src/web/app.js");
    let logik = js
        .split("/* ---------- Sendetaste: Logik ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Sendetaste: Ende ---------- */")
                .next()
        })
        .expect("Logik der Sendetaste");
    for verboten in ["document", "window", "localStorage", "$("] {
        assert!(
            !logik.contains(verboten),
            "reine Tastenregel enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test der Sendetaste uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!(
            "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n/* ---------- Sendetaste: Logik ----------{logik}\n{}",
            include_str!("js/sendetaste.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Zentrale Geldformatierung (app.js, „Waehrung: Logik“ bis „Waehrung: Ende“) in Node: zwei
/// Nachkommastellen, EUR/USD, Kreuzkurs, fehlender Kurs, Titel mit Original und Kursdatum.
#[test]
fn waehrung_formatierung_zwei_nachkommastellen_und_umrechnung() {
    let js = include_str!("../src/web/app.js");
    let logik = js
        .split("/* ---------- Waehrung: Logik ----------")
        .nth(1)
        .and_then(|t| t.split("/* ---------- Waehrung: Ende ---------- */").next())
        .expect("Logik der Waehrung");
    for verboten in ["document", "window", "localStorage", "$("] {
        assert!(
            !logik.contains(verboten),
            "reine Waehrungslogik enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test der Waehrung uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    let s_tr = "function tr(_k, f, p) { if (typeof f === 'string' && p) { let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{' + k + '}').join(String(v)); return t; } return f; }\nfunction _nf(_k, opts) { return new Intl.NumberFormat('de-DE', opts); }\n";
    fs::write(
        &datei,
        format!(
            "{s_tr}/* ---------- Waehrung: Logik ----------{logik}\n{}",
            include_str!("js/waehrung.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Fake-EZB: liefert `antworten` der Reihe nach (Status, Koerper) und zaehlt die Abrufe; danach 500.
fn fake_ezb(
    antworten: Vec<(u16, String)>,
) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!(
        "http://{}/eurofxref-daily.xml",
        listener.local_addr().expect("addr")
    );
    let zaehler = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let z = zaehler.clone();
    thread::spawn(move || {
        for (i, strom) in listener.incoming().enumerate() {
            let Ok(mut strom) = strom else { break };
            let mut puffer = [0_u8; 2048];
            let _ = strom.read(&mut puffer);
            z.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (status, text) = antworten.get(i).cloned().unwrap_or((500, String::new()));
            let _ = write!(
                strom,
                "HTTP/1.1 {status} X\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    (url, zaehler)
}

/// Anzeigewaehrung: Standard EUR, Kurs vom Server (EZB-Fake) mit Cache im Datenordner, Einstellung
/// nur mit X-Kalnor/Origin und strengem Formular, Audit, fremde Felder bleiben, kein Netz -> Cache.
#[test]
fn anzeigewaehrung_einstellung_kurs_cache_und_route() {
    let xml = include_str!("fixtures/eurofxref-daily.xml").to_owned();
    let (url, zaehler) = fake_ezb(vec![(200, xml)]);
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let web_konfig = home.join(".config/kalnor/web.v1.json");
    fs::create_dir_all(web_konfig.parent().expect("Ordner")).expect("Konfigordner");
    fs::write(&web_konfig, r#"{"general_dir": "~/Gespraeche"}"#).expect("web.v1.json");
    let mut server = server_starten(&daten, &home, &[("KALNOR_EZB_URL", url.as_str())]);
    let cookie = anmelden(&server);
    let a = json_antwort(get_cookie(&server, &cookie, "/api/settings/currency"));
    assert_eq!(a["currency"], "EUR", "Standard EUR");
    assert_eq!(a["date"], "2026-11-21");
    assert_eq!(a["source"], "EZB");
    assert!((a["rate_usd_eur"].as_f64().expect("Kurs") - 1.0 / 1.1632).abs() < 1e-9);
    assert_eq!(a["rates"]["CNY"], 8.2744);
    assert_eq!(a["options"], serde_json::json!(["EUR", "USD"]));
    assert!(
        daten.join("waehrung-ezb.v1.json").is_file(),
        "Cache im Datenordner"
    );
    // Zweiter Aufruf: aus dem Cache, kein weiterer Abruf.
    let _ = json_antwort(get_cookie(&server, &cookie, "/api/settings/currency"));
    assert_eq!(zaehler.load(std::sync::atomic::Ordering::SeqCst), 1);
    // Schreiben: Origin Pflicht, strenges Formular, nur EUR/USD.
    let ohne_origin = post_json_ohne_origin(&server, &cookie, "/api/settings/currency");
    assert_eq!(ohne_origin.status().as_u16(), 403);
    for falsch in [
        serde_json::json!({"currency": "EUR", "x": 1}),
        serde_json::json!({"currency": "GBP"}),
        serde_json::json!({}),
    ] {
        let r = post_json(&server, &cookie, "/api/settings/currency", falsch);
        assert_eq!(r.status().as_u16(), 400);
    }
    let usd = post_json(
        &server,
        &cookie,
        "/api/settings/currency",
        serde_json::json!({"currency": "USD"}),
    );
    assert_eq!(usd.status().as_u16(), 200);
    assert_eq!(json_antwort(usd)["currency"], "USD");
    let gespeichert: Value =
        serde_json::from_str(&fs::read_to_string(&web_konfig).expect("lesen")).expect("JSON");
    assert_eq!(gespeichert["general_dir"], "~/Gespraeche");
    assert_eq!(gespeichert["anzeige_waehrung"], "USD");
    let audit = warte_auf_audit(&daten, "display_currency_set");
    assert!(audit.contains("\"currency\":\"USD\""), "{audit}");
    server.stoppen();
    // Neustart ohne erreichbare Quelle: der Cache bleibt, die Einstellung auch.
    let mut zweiter = server_starten(
        &daten,
        &home,
        &[("KALNOR_EZB_URL", "http://127.0.0.1:9/x.xml")],
    );
    let cookie = anmelden(&zweiter);
    let b = json_antwort(get_cookie(&zweiter, &cookie, "/api/settings/currency"));
    assert_eq!(b["currency"], "USD");
    assert_eq!(b["date"], "2026-11-21");
    zweiter.stoppen();
    // Ohne Cache und ohne Netz: kein Kurs, Standard bleibt gueltig.
    fs::remove_file(daten.join("waehrung-ezb.v1.json")).expect("Cache weg");
    let mut dritter = server_starten(
        &daten,
        &home,
        &[("KALNOR_EZB_URL", "http://127.0.0.1:9/x.xml")],
    );
    let cookie = anmelden(&dritter);
    let c = json_antwort(get_cookie(&dritter, &cookie, "/api/settings/currency"));
    assert!(c["rate_usd_eur"].is_null() && c["date"].is_null());
    dritter.stoppen();
}

/// Browser-Chip, reine Logik (app.js, „Browser-Chip: Logik“ bis „Browser-Chip: Ende“) in Node: der
/// Chip setzt dieselbe MCP-Auswahl wie der Dialog (eigener Browser = playwrightIsolated, mit
/// Anmeldungen = playwright), die Bestaetigung kommt nur bei „mit Anmeldungen“, die Trifecta-Regel
/// sperrt, Kein Zugriff, Backend ohne MCP, fehlender Katalog und fehlender Server sperren mit Grund,
/// Browser-Schritte werden lesbar („Oeffnet example.com“).
#[test]
fn browser_chip_logik_waehlt_mcp_bestaetigt_und_sperrt_mit_grund() {
    let js = include_str!("../src/web/app.js");
    let logik = js
        .split("/* ---------- Browser-Chip: Logik ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Browser-Chip: Ende ---------- */")
                .next()
        })
        .expect("Logik des Browser-Chips");
    for verboten in ["document", "window", "localStorage", "$(", "el("] {
        assert!(
            !logik.contains(verboten),
            "reine Browser-Logik enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test des Browser-Chips uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!(
            "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n/* ---------- Browser-Chip: Logik ----------{logik}\n{}",
            include_str!("js/browser_chip.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Desktop-Chip, reine Logik (app.js, „Desktop-Chip: Logik“) in Node: Auswahl wie im Dialog (Server
/// `desktop` mit mcp_write), Optionen je App der Allowlist, nur claude/codex ab Zugriff Schreiben,
/// Sperre mit Grund (aus, leere Liste, Katalog, weitere Server, Trifecta), Bestaetigung je App, Auftragshinweis.
#[test]
fn desktop_chip_logik_waehlt_mcp_bestaetigt_und_sperrt_mit_grund() {
    let js = include_str!("../src/web/app.js");
    let teil = |von: &str, bis: &str| {
        js.split(von)
            .nth(1)
            .and_then(|t| t.split(bis).next())
            .unwrap_or_else(|| panic!("Abschnitt {von}"))
            .to_owned()
    };
    let browser = teil(
        "/* ---------- Browser-Chip: Logik ----------",
        "/* ---------- Browser-Chip: Ende ---------- */",
    );
    let desktop = teil(
        "/* ---------- Desktop-Chip: Logik ----------",
        "/* ---------- Desktop-Chip: Ende ---------- */",
    );
    for verboten in ["document", "window", "localStorage", "$(", "el("] {
        assert!(
            !desktop.contains(verboten),
            "reine Desktop-Logik enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test des Desktop-Chips uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!(
            "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n/* ---------- Browser-Chip: Logik ----------{browser}\n/* ---------- Desktop-Chip: Logik ----------{desktop}\n{}",
            include_str!("js/desktop_chip.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Desktop-Chip, Struktur: Chip, Popover und Bestaetigungszeile im Composer, Body nur ueber
/// werkzeugBody (der Chip schreibt die Haken des Dialogs, keine zweite MCP-Logik), Risiko-Freigabe
/// ueber den vorhandenen Haken, Frage im Wortlaut, keine Browser-Dialoge, CSP unveraendert.
#[test]
fn desktop_chip_hat_chip_bestaetigung_und_keine_zweite_mcp_logik() {
    let html = include_str!("../src/web/index.html");
    let js = include_str!("../src/web/app.js");
    let mod_rs = include_str!("../src/web/mod.rs");
    for id in [
        "id=\"c-desktop\"",
        "id=\"c-desktop-text\"",
        "id=\"c-pop-desktop\"",
        "id=\"c-desktop-frage\"",
        "id=\"c-desktop-frage-text\"",
        "id=\"c-desktop-ja\"",
        "id=\"c-desktop-nein\"",
    ] {
        assert!(html.contains(id), "index.html ohne {id}");
    }
    assert!(html.contains("Yes, just this once"));
    assert!(js.contains("Der Lauf darf \" + name + \" \" + n + (n === 1 ? \" Minute\" : \" Minuten\") + tr(\"app.s_2d2bb11c17\"") || js.contains("const DESKTOP_FRAGE") || js.contains("Allow for this task only?"));
    assert!(js.contains("api(\"/api/settings/desktop\")"));
    assert!(!js.contains("window.confirm(") && !js.contains("confirm(\""));
    // Keine zweite Auswahl: der Chip setzt die Haken des Dialogs und ruft aktualisiereMcp
    let waehle = js
        .split("function desktopWaehle(")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("desktopWaehle");
    assert!(
        waehle.contains("desktopAuswahl(mcpGewaehlt(), wert)")
            && waehle.contains("desktopSchreiben(mcpSchreiben(), wert)")
            && waehle.contains("aktualisiereMcp();")
            && !waehle.contains("body")
            && !waehle.contains("allow_risk")
            && !waehle.contains("neu-mcp-risiko")
    );
    // Der Body entsteht nur in werkzeugBody; allow_risk nur dort, aus dem Haken des Dialogs
    assert_eq!(js.matches("body.allow_risk").count(), 1);
    assert_eq!(js.matches("body.mcp_write").count(), 1);
    assert_eq!(js.matches("body.mcp = ").count(), 1);
    // Der Haken wird erst mit "Ja, nur dieses Mal" gesetzt, nie beim Waehlen
    let bestaetigt = js
        .split("function desktopBestaetigt(")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("desktopBestaetigt");
    assert!(bestaetigt.contains("neu-mcp-risiko\").checked = true"));
    // Senden: Frage vor dem Senden, Hinweis auf die App-ID im Auftrag
    let senden = js
        .split("async function composerSenden(")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("composerSenden");
    assert!(
        senden.contains("desktopBestaetigungNoetig(desktopEffektiv(), C.desktopOkFuer)")
            && senden.contains("body.prompt = desktopAuftrag(body.prompt, desktopEffektiv())")
    );
    // Lesen, Schreiben (Einstellungen) und die Liste der laufenden Apps; die CSP ist unveraendert
    assert!(mod_rs.contains("get(werkzeuge::desktop_lesen).post(werkzeuge::desktop_setzen)"));
    assert!(mod_rs.contains("get(werkzeuge::desktop_apps_lesen)"));
}

/// Desktop-Reiter, Struktur: Reiter, Liste und Stopp-Knopf im Arbeitsbereich, Schritte nur aus dem Ledger (Text,
/// nie innerHTML, nie Bild), Stopp nur ueber die Route `/api/runs/<id>/desktop/stop`, die Zustimmung je Auftrag
/// (`desktop_session`) entsteht nur in composerSenden aus der bestaetigten App, CSP unveraendert.
#[test]
fn desktop_reiter_hat_liste_stopp_und_zustimmung_je_auftrag() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");
    let mod_rs = include_str!("../src/web/mod.rs");
    for id in [
        "id=\"tab-desktop\"",
        "id=\"panel-desktop\"",
        "id=\"dt-liste\"",
        "id=\"dt-status\"",
        "id=\"dt-stopp\"",
    ] {
        assert!(html.contains(id), "index.html ohne {id}");
    }
    let panel = html
        .split("<div id=\"panel-desktop\"")
        .nth(1)
        .and_then(|t| t.split("<div id=\"panel-ergebnisse\"").next())
        .expect("Panel Desktop");
    assert!(
        !panel.contains("<img") && !panel.contains("data:") && !panel.contains("<iframe"),
        "Panel zeigt nie Bilder"
    );
    assert!(panel.contains("Stop") && panel.contains("class=\"knopf gefahr-voll\""));
    let render = js
        .split("function renderDesktopReiter()")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("renderDesktopReiter");
    assert!(
        !render.contains("innerHTML")
            && !render.contains("data:")
            && !render.contains("createElement(\"img\")")
    );
    // Stopp: genau diese Route, danach kein eigener Abbruchweg im Frontend
    let stopp = js
        .split("async function desktopStoppen()")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("desktopStoppen");
    assert!(stopp.contains("\"/desktop/stop\"") && stopp.contains("post("));
    assert!(js.contains("$(\"dt-stopp\").addEventListener(\"click\", desktopStoppen);"));
    assert!(
        js.contains("\"/desktop\")")
            && js.contains("api(\"/api/runs/\" + encodeURIComponent(id) + \"/desktop\")")
    );
    // Routen: Stand nur lesend, Stopp nur POST (Leerraum des Formatierers egal)
    let kompakt = mod_rs.split_whitespace().collect::<Vec<_>>().join("");
    assert!(kompakt.contains("\"/api/runs/{id}/desktop\",get(werkzeuge::desktop_stand_lesen)"));
    assert!(kompakt.contains("\"/api/runs/{id}/desktop/stop\",post(werkzeuge::desktop_stoppen)"));
    // Zustimmung je Auftrag: nur in composerSenden, nur ueber die reine Funktion
    assert_eq!(js.matches("body.desktop_session").count(), 1);
    let senden = js
        .split("async function composerSenden(")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("composerSenden");
    assert!(senden.contains("desktopSitzungBody(desktopEffektiv(), N.desktop)"));
    assert!(js.contains("aenderungen|vorschau|ergebnisse|browser|desktop|swarm|terminal|wissen"));
    // CSP unveraendert
    assert!(mod_rs.contains("img-src 'self'") && !mod_rs.contains("img-src 'self' data:"));
    // Werkbuch: neue Regeln ohne Pillen, Seitenstreifen, Farbwerte
    let neu_css = css
        .split(".dt-kopf {")
        .nth(1)
        .and_then(|t| t.split(".cpop {").next())
        .expect("CSS des Desktop-Reiters");
    assert!(
        !neu_css.contains("999px")
            && !neu_css.contains("border-left")
            && !neu_css.contains("border-right")
            && !neu_css.contains('#')
    );
}

/// Desktop-Sitzung ueber den Lauf-Ordner des Brokers: Stand nur lesend (Restzeit), Stopp legt die
/// Stopp-Datei fuer den Server an (0600, kein Ueberschreiben fremder Pfade) und bricht den Lauf ab;
/// ohne Sitzungsdatei gibt es weder Stand noch Stopp.
#[test]
fn desktop_stand_und_stopp_laufen_ueber_den_lauf_ordner() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let basis = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from("/dev/shm"));
    let laufbasis = tempfile::Builder::new()
        .prefix("at")
        .tempdir_in(basis)
        .expect("kurzer Ordner");
    let argumente = home.join("desktop-stopp-argumente.txt");
    let (mut server, _skript) = allgemein_server(
        &daten,
        &home,
        &argumente,
        &[(
            "KALNOR_RUNTIME_DIR",
            laufbasis.path().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);
    let run = "run_00000000000000000000000000000072";
    let url = format!("/api/runs/{run}/desktop");
    // Ohne Lauf-Ordner: inaktiv, Stopp 404.
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, &url))["active"],
        false
    );
    let stopp_url = format!("{url}/stop");
    assert_eq!(
        post_json(&server, &cookie, &stopp_url, serde_json::json!({}))
            .status()
            .as_u16(),
        404
    );
    // Lauf-Ordner mit Sitzungsdatei (so legt ihn der Broker an).
    let ordner = laufbasis.path().join(run);
    fs::create_dir_all(&ordner).expect("Lauf-Ordner");
    let ende = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("Zeit")
        .as_secs()
        + 300;
    fs::write(
        ordner.join("desktop-sitzung.json"),
        serde_json::json!({"app": "org.kde.kcalc", "minuten": 5, "ende_epoch_s": ende}).to_string(),
    )
    .expect("Sitzungsdatei");
    let stand = json_antwort(get_cookie(&server, &cookie, &url));
    assert_eq!(stand["active"], true);
    assert_eq!(stand["app"], "org.kde.kcalc");
    assert_eq!(stand["stopped"], false);
    let rest = stand["remaining_s"].as_u64().expect("Restzeit");
    assert!((200..=300).contains(&rest), "{rest}");
    // Abgelaufen: nicht mehr aktiv.
    fs::write(
        ordner.join("desktop-sitzung.json"),
        serde_json::json!({"app": "org.kde.kcalc", "minuten": 5, "ende_epoch_s": 1}).to_string(),
    )
    .expect("Sitzungsdatei");
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, &url))["active"],
        false
    );
    // Stopp: legt die Datei an; der Abbruch des (hier nicht vorhandenen) Laufs ist kein Hindernis.
    let antwort = post_json(&server, &cookie, &stopp_url, serde_json::json!({}));
    assert_eq!(antwort.status().as_u16(), 200);
    let datei = ordner.join("desktop-stopp");
    assert!(datei.is_file());
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(
            &fs::metadata(&datei).expect("Metadaten").permissions()
        ) & 0o777,
        0o600
    );
    let stand = json_antwort(get_cookie(&server, &cookie, &url));
    assert_eq!(stand["stopped"], true);
    assert_eq!(stand["active"], false);
    // Ein Symlink statt der Stopp-Datei wird nie verfolgt.
    fs::remove_file(&datei).expect("entfernen");
    let ziel = laufbasis.path().join("fremd.txt");
    fs::write(&ziel, "unberuehrt").expect("Ziel");
    std::os::unix::fs::symlink(&ziel, &datei).expect("Symlink");
    let antwort = post_json(&server, &cookie, &stopp_url, serde_json::json!({}));
    assert_eq!(antwort.status().as_u16(), 500);
    assert_eq!(fs::read_to_string(&ziel).expect("lesen"), "unberuehrt");
    server.stoppen();
}

/// Browser-Chip, Struktur: Chip mit Popover und Bestaetigungszeile im Composer, Reiter „Browser“ im
/// Arbeitsbereich mit Bildern nur ueber die Route /api/runs/<id>/bilder/<n> und ohne data:-URLs (CSP bleibt unveraendert), keine zweite
/// MCP-Logik (der Body entsteht nur in werkzeugBody), Werkbuch-Regeln im neuen CSS.
#[test]
fn browser_chip_hat_chip_bestaetigung_reiter_und_keine_zweite_mcp_logik() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");
    let mod_rs = include_str!("../src/web/mod.rs");

    for id in [
        "id=\"c-browser\"",
        "id=\"c-browser-text\"",
        "id=\"c-pop-browser\"",
        "id=\"c-browser-frage\"",
        "id=\"c-browser-ja\"",
        "id=\"c-browser-nein\"",
        "id=\"tab-browser\"",
        "id=\"panel-browser\"",
        "id=\"b-liste\"",
    ] {
        assert!(html.contains(id), "index.html ohne {id}");
    }
    // Bestaetigung ist eine Zeile im Composer, kein Browser-Dialog
    let ohne_kommentare = js;
    for verboten in ["window.confirm(", "confirm(\"", "alert(\""] {
        assert!(
            !ohne_kommentare.contains(verboten),
            "Browser-Dialog {verboten}"
        );
    }
    assert!(js.contains("const BROWSER_FRAGE = tr(") && js.contains("This run can use your logged-in browser accounts and send data. Allow for this task only?"));
    // Panel: nur Liste, nie Bild oder data:-URL
    let panel = html
        .split("<div id=\"panel-browser\"")
        .nth(1)
        .and_then(|t| t.split("<div id=\"panel-ergebnisse\"").next())
        .expect("Panel Browser");
    assert!(!panel.contains("<img") && !panel.contains("data:") && !panel.contains("<iframe"));
    let render = js
        .split("function renderBrowserReiter()")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("renderBrowserReiter");
    assert!(
        !render.contains("data:")
            && !render.contains("createElement(\"img\")")
            && !render.contains("innerHTML")
            && !render.contains("style")
    );
    // Bilder: Adresse nur aus Lauf-ID und Nummer, <img src> per DOM (img-src 'self' reicht)
    let adresse = js
        .split("function bildAdresse(")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("bildAdresse");
    assert!(
        adresse.contains("\"/api/runs/\" + runId + \"/bilder/\" + n")
            && adresse.contains("run_[0-9a-f]{32}")
            && !adresse.contains("data:")
    );
    let knoten = js
        .split("function bildKnoten(")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("bildKnoten");
    assert!(
        knoten.contains("el(\"img\", klasse)")
            && knoten.contains("bild.src = adresse;")
            && !knoten.contains("data:")
            && !knoten.contains("innerHTML")
    );
    assert!(render.contains("bildAdresse(s.run, n)") && render.contains("b-letztes"));
    assert!(!html.contains("Bildschirmfotos des Browsers zeigt Kalnor noch nicht"));
    // Keine zweite Auswahl: der Chip schreibt die Haken des Dialogs, den Body baut nur werkzeugBody
    let waehle = js
        .split("function browserWaehle(")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("browserWaehle");
    assert!(
        waehle.contains("browserAuswahl(mcpGewaehlt(), wert)")
            && waehle.contains("browserSchreiben(mcpSchreiben(), wert)")
            && waehle.contains("aktualisiereMcp();")
    );
    assert!(!waehle.contains("body"));
    assert_eq!(
        js.matches("body.mcp =").count(),
        1,
        "MCP-Body nur in werkzeugBody"
    );
    assert!(js.contains("function werkzeugBody(body) {"));
    // Sperren und Vorgabe
    assert!(js.contains("access: N.access"));
    assert!(js.contains("browserBestaetigungNoetig(browserEffektiv(), C.browserOk)"));
    assert!(js.contains("/* \"mit deinen Anmeldungen\" gilt nur für diesen Auftrag */"));
    // Verlauf: lesbare Zeile statt Werkzeugname, Reiter in der Adresse
    assert!(js.contains("browser ? browser.text"));
    assert!(js.contains("aenderungen|vorschau|ergebnisse|browser"));
    // CSP unveraendert: img-src nur 'self', kein data:
    assert!(
        mod_rs.contains("img-src 'self'") && !mod_rs.contains("img-src 'self' data:"),
        "CSP img-src veraendert"
    );
    // Werkbuch: keine Pillen, keine Seitenstreifen, keine Farbwerte im neuen CSS
    let neu_css = css
        .split(".b-liste {")
        .nth(1)
        .and_then(|t| t.split(".auftrag-anhaenge {").next())
        .expect("CSS des Browser-Reiters");
    assert!(
        !neu_css.contains("999px")
            && !neu_css.contains("border-left")
            && !neu_css.contains("border-right")
    );
    assert!(!neu_css.contains('#') && !neu_css.contains("style="));
}

/// Browser ueber die Arbeitsflaeche: der Body des Chips (`mcp` und `mcp_write` mit `playwrightIsolated`, Zugriff
/// write) wird geprueft und als `--mcp`/`--mcp-write` an `kalnor run` gereicht; Lesen hat keine schreibenden
/// Werkzeuge (400); „Kein Zugriff“ heisst keine Werkzeuge (400, deshalb sperrt der Chip
/// dort), der Server `playwright` (privat, fremd, sendend) scheitert an der Trifecta-Regel auch mit
/// `allow_risk`.
#[test]
fn browser_ueber_den_web_body_folgt_den_regeln_des_kerns() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let schreibe = |pfad: PathBuf, text: String| {
        fs::create_dir_all(pfad.parent().expect("Elternordner")).expect("Ordner");
        fs::write(pfad, text).expect("Datei");
    };
    schreibe(
        home.join("wissen/ai/environment.json"),
        serde_json::json!({
            "repo_basis": home.join("repos"),
            "mcp": [
                {"name": "playwrightIsolated", "agents": ["native"], "profile": ["desktop"],
                 "transport": "stdio", "command": "false", "hinweis": "Eigener Browser."},
                {"name": "playwright", "agents": ["native"], "profile": ["desktop"],
                 "transport": "stdio", "command": "false", "hinweis": "Profil mit Anmeldungen."}
            ]
        })
        .to_string(),
    );
    schreibe(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({
            "registry": home.join("wissen/ai/environment.json"),
            "profile": "desktop",
            "servers": {
                "playwrightIsolated": {"provides_private": false, "provides_untrusted": true, "can_send": true},
                "playwright": {"provides_private": true, "provides_untrusted": true, "can_send": true}
            }
        })
        .to_string(),
    );
    let argumente = home.join("argumente.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
            ("DEEPSEEK_API_KEY", "x"),
        ],
    );
    let cookie = anmelden(&server);
    let katalog = json_antwort(get_cookie(&server, &cookie, "/api/catalog"));
    let namen: Vec<&str> = katalog["servers"]
        .as_array()
        .expect("servers")
        .iter()
        .map(|s| s["name"].as_str().expect("name"))
        .collect();
    assert_eq!(namen, ["playwright", "playwrightIsolated"]);
    let basis = |backend: &str, extra: Value| {
        let mut wert =
            serde_json::json!({"backend":backend,"cwd":cwd,"prompt":"Oeffne https://example.com"});
        for (k, v) in extra.as_object().expect("Objekt") {
            wert[k] = v.clone();
        }
        wert
    };
    // Body des Chips „eigener Browser“: Server und schreibende Werkzeuge (navigate, click: Freigabe je
    // Schritt) bei Zugriff Schreiben; geprueft, gestartet, als --mcp und --mcp-write weitergereicht.
    let ok = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(
            "deepseek",
            serde_json::json!({"mcp":["playwrightIsolated"],"mcp_write":["playwrightIsolated"],"access":"write"}),
        ),
    );
    assert_eq!(ok.status().as_u16(), 202, "{}", koerper(ok));
    let text = fs::read_to_string(&argumente).expect("Argumente");
    let zeilen: Vec<&str> = text.lines().collect();
    for flag in ["--mcp", "--mcp-write"] {
        assert!(
            zeilen
                .windows(2)
                .any(|p| p[0] == flag && p[1] == "playwrightIsolated"),
            "{flag} playwrightIsolated fehlt: {zeilen:?}"
        );
    }
    assert!(zeilen.contains(&"--approval-external") && !zeilen.contains(&"--mcp-allow-risk"));
    // Bei Zugriff Lesen gibt es keine schreibenden Werkzeuge: der Chip sperrt dort mit Grund.
    let lesen = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(
            "deepseek",
            serde_json::json!({"mcp":["playwrightIsolated"],"mcp_write":["playwrightIsolated"],"access":"read"}),
        ),
    );
    assert_eq!(lesen.status().as_u16(), 400);
    assert!(koerper(lesen).contains("write or exec"));
    // Kein Zugriff heisst keine Werkzeuge: auch kein Browser (der Chip sperrt dort mit Grund).
    let keiner = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(
            "deepseek",
            serde_json::json!({"mcp":["playwrightIsolated"],"access":"none"}),
        ),
    );
    assert_eq!(keiner.status().as_u16(), 400);
    assert!(koerper(keiner).contains("none means no tools"));
    // Mit deinen Anmeldungen: der Kern lehnt ab (Trifecta), auch mit allow_risk; claude und die Klasse external.
    for formular in [
        basis("claude", serde_json::json!({"mcp":["playwright"]})),
        basis(
            "claude",
            serde_json::json!({"mcp":["playwright"],"allow_risk":true}),
        ),
    ] {
        let mut antwort = post_json(&server, &cookie, "/api/runs", formular.clone());
        assert_eq!(antwort.status().as_u16(), 400, "{formular}");
        let text = antwort.body_mut().read_to_string().unwrap_or_default();
        assert!(text.contains("Trifecta"), "{formular}: {text}");
    }
    let fremd = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis("deepseek", serde_json::json!({"mcp":["playwright"]})),
    );
    assert_eq!(fremd.status().as_u16(), 400);
    assert!(koerper(fremd).contains("external"));
    server.stoppen();
}

/// P1c-Startansicht: Arbeitsstand ohne Kennzahlkarten, Composer unten mit Chips (Ordner, Backend und
/// Modell, Denktiefe, Zugriff, Weitere Optionen, Senden), Popover per Listbox, der Dialog bleibt fuer
/// Ketten erreichbar; Folgeauftrag und Dialog nutzen dieselbe Tastenregel; die Einstellung fuer die
/// alte Belegung steht in den Einstellungen; keine Pillen und keine Seitenstreifen im neuen CSS.
#[test]
fn startansicht_hat_composer_mit_chips_und_gemeinsamer_tastenregel() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");

    let start = html
        .split("<section id=\"ansicht-start\"")
        .nth(1)
        .and_then(|t| t.split("<section id=\"ansicht-detail\"").next())
        .expect("Startansicht");
    for id in [
        "id=\"start-braucht\"",
        "id=\"start-laeuft\"",
        "id=\"start-zuletzt\"",
        "id=\"composer\"",
        "id=\"c-prompt\"",
        "id=\"c-projekt\"",
        "id=\"c-backend\"",
        "id=\"c-effort\"",
        "id=\"c-tier\"",
        "id=\"c-zugriff\"",
        "id=\"c-browser\"",
        "id=\"c-desktop\"",
        "id=\"c-mehr\"",
        "id=\"c-senden\"",
        "id=\"c-fehler\"",
    ] {
        assert!(start.contains(id), "Startansicht ohne {id}");
    }
    for weg in ["kachel", "start-modelle", "Bereit f"] {
        assert!(!start.contains(weg), "Startansicht enthaelt noch {weg}");
    }
    assert_eq!(start.matches("aria-haspopup=\"listbox\"").count(), 9);
    assert!(start.contains("placeholder=\"Ask anything — @ for notes, / for actions\""));
    // Icons aus Templates/Symbolen, nie als Text eingebettet
    assert!(!start.contains("<img"));

    // Dialog „Neuer Lauf“ bleibt (Ketten, Zeitlimit, Werkzeuge), Denktiefe statt Effort
    assert!(html.contains("<dialog id=\"dlg-neu\""));
    assert!(
        html.contains("for=\"neu-reasoning\" data-i18n=\"ui.reasoning_depth\">Reasoning depth<")
    );
    // Einstellung fuer die alte Belegung
    assert!(html.contains("id=\"ein-senden-strg\""));
    assert!(html.contains("Send with Ctrl+Enter (legacy layout)"));
    assert!(js.contains("sendenStrg"));

    // Eine Tastenregel fuer alle drei Felder
    for feld in [
        "$(\"c-prompt\")",
        "$(\"folge-prompt\")",
        "$(\"neu-prompt\")",
    ] {
        assert!(
            js.contains(&format!("sendeTasteVerdrahten({feld}")),
            "Tastenregel fehlt fuer {feld}"
        );
    }
    assert!(
        !js.contains("ereignis.key === \"Enter\" && (ereignis.ctrlKey || ereignis.metaKey)"),
        "alte Strg+Enter-Pruefung im Handler"
    );
    // Gemeinsame Logik statt Duplikat: Composer sendet ueber neuBody und neuFehlerFeld
    for muster in [
        "function neuBody(",
        "function neuFehlerFeld(",
        "function neuAbgeschickt(",
        "neuBody(prompt)",
    ] {
        assert!(js.contains(muster), "app.js ohne {muster}");
    }
    // Zugriff: Ocker und Dreieck nur fuer die hoechste Stufe
    assert!(js.contains("const voll = stufe === \"exec\";"));
    // Esc schliesst nur das Popover
    assert!(js.contains("ereignis.key === \"Escape\" && C.offen === name"));

    // CSS: keine neuen Pillen, keine Seitenstreifen im Composer- und Startblock
    let neu_css = css
        .split("/* Arbeitsstand: ruhige Zeilen mit Haarlinien, keine Karten */")
        .nth(1)
        .and_then(|t| t.split(".kacheln {").next())
        .expect("CSS der Startansicht");
    assert!(!neu_css.contains("999px"), "Pille im neuen CSS");
    assert!(
        !neu_css.contains("border-left"),
        "Seitenstreifen im neuen CSS"
    );
    assert!(
        !neu_css.contains("border-right"),
        "Seitenstreifen im neuen CSS"
    );
    assert!(!neu_css.contains("style="));
    assert!(!neu_css.contains("#"), "Farbwerte gehoeren in die Tokens");
}

/// P1c-Struktur: Titel brechen um und werden nie abgeschnitten. Laedt `tests/js/titelumbruch.html`
/// mit dem echten app.css in Chrome headless und misst langes Kompositum und Pfad ohne Leerzeichen
/// in Liste, Kopf und Bereichskopf. Ohne Chrome wird der Test uebersprungen.
#[test]
fn titel_brechen_um_und_werden_nie_abgeschnitten() {
    let css = ALLE_CSS;
    let regel = css
        .split("/* Titel brechen um und werden nie abgeschnitten")
        .nth(1)
        .and_then(|t| t.split('}').next())
        .expect("Regel Titelumbruch");
    assert!(regel.contains(".d-titel") && regel.contains(".lauf-titel"));
    assert!(regel.contains("min-width: 0;") && regel.contains("overflow-wrap: anywhere;"));
    let d_titel = css
        .split("\n.d-titel {")
        .nth(1)
        .and_then(|t| t.split('}').next())
        .expect(".d-titel");
    assert!(!d_titel.contains("ellipsis") && !d_titel.contains("nowrap"));
    let lauf_titel = css
        .split("\n.lauf-titel {")
        .nth(1)
        .and_then(|t| t.split('}').next())
        .expect(".lauf-titel");
    assert!(
        lauf_titel.contains("line-clamp: 2;"),
        "Liste bequem: zwei Zeilen"
    );

    let chrome = ["google-chrome-stable", "google-chrome", "chromium"]
        .into_iter()
        .find(|name| {
            Command::new(name)
                .arg("--version")
                .output()
                .map(|a| a.status.success())
                .unwrap_or(false)
        });
    let Some(chrome) = chrome else {
        eprintln!("Chrome fehlt: Messung des Titelumbruchs uebersprungen");
        return;
    };
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    fs::write(verzeichnis.path().join("app.css"), css).expect("app.css");
    let seite = verzeichnis.path().join("seite.html");
    fs::write(&seite, include_str!("js/titelumbruch.html")).expect("Seite");
    let profil = verzeichnis.path().join("profil");
    let aus = Command::new(chrome)
        .args([
            "--headless=new",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--window-size=1200,900",
            "--virtual-time-budget=3000",
        ])
        .arg(format!("--user-data-dir={}", profil.display()))
        .arg("--dump-dom")
        .arg(format!("file://{}", seite.display()))
        .output()
        .expect("Chrome");
    let dom = String::from_utf8_lossy(&aus.stdout);
    let ergebnis = dom
        .split("<title>ERGEBNIS")
        .nth(1)
        .and_then(|t| t.split("ENDE</title>").next())
        .unwrap_or_else(|| panic!("kein Ergebnis von Chrome:\n{dom}"));
    let wert: Value = serde_json::from_str(&ergebnis.replace("&gt;", ">").replace("&lt;", "<"))
        .expect("Ergebnis-JSON");
    assert_eq!(wert["fehler"], serde_json::json!([]), "{wert}");
    assert_eq!(wert["zeilen"]["bequemListe"], 2, "{wert}");
    assert_eq!(wert["zeilen"]["kompaktListe"], 1, "{wert}");
}

#[test]
fn on_attribut_detektor_erkennt_attribute_und_ignoriert_woerter() {
    assert!(hat_on_attribute("<button onclick=\"x()\">"));
    assert!(hat_on_attribute("<img\nonerror=x>"));
    assert!(!hat_on_attribute(
        "<meta name=\"viewport\" content=\"width=device-width\">"
    ));
    assert!(!hat_on_attribute("<p>Version=1</p>"));
}

// ---------- Vorschau ----------

const VORSCHAU_PERMISSIONS_ERWARTET: &str = "camera=(), microphone=(), geolocation=(), usb=(), serial=(), bluetooth=(), hid=(), payment=(), display-capture=(), clipboard-read=()";

fn vorschau_csp_erwartet(hauptport: u16) -> String {
    format!(
        "default-src 'self' data: blob:; script-src 'none'; style-src 'self' 'unsafe-inline'; connect-src 'self'; form-action 'self'; base-uri 'self'; object-src 'none'; webrtc 'block'; frame-ancestors 'self' http://kalnor.localhost:{hauptport}"
    )
}

fn vorschau_port_aus_url(url: &str) -> u16 {
    let rest = url.strip_prefix("http://v-").expect("Vorschau-Praefix");
    let rest = rest
        .split_once(".preview.localhost:")
        .expect("Vorschau-Host")
        .1;
    let port_text = rest.split('/').next().expect("Port");
    port_text.parse().expect("Port")
}

fn vorschau_grund(cwd: &Path) {
    fs::create_dir_all(cwd.join("unter")).expect("unter");
    fs::write(
        cwd.join("index.html"),
        "<!doctype html><title>Vorschau</title><p>Inhalt</p>",
    )
    .expect("index.html");
    fs::write(cwd.join("style.css"), "body{color:black}").expect("style.css");
    fs::write(cwd.join("unter").join("seite.html"), "<h1>Unter</h1>").expect("seite.html");
    fs::write(cwd.join("notiz.txt"), "text").expect("notiz.txt");
    fs::write(cwd.join("seite.php"), "<?php").expect("seite.php");
}

fn vorschau_run_anlegen(daten: &Path, cwd: &Path, run_id: &RunId) {
    let speicher = ledger_direkt(daten);
    speicher.anlegen(run_id).expect("anlegen");
    lauf_in_zustand(&speicher, run_id, "succeeded");
    run_started_anhaengen(
        &speicher,
        run_id,
        "claude",
        Some("sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        None,
        cwd,
    );
    drop(speicher);
}

fn vorschau_starten(server: &Server, cookie: &str, id: &str, datei: &str) -> (u16, String) {
    let antwort = post_json(
        server,
        cookie,
        &format!("/api/runs/{id}/preview"),
        serde_json::json!({"file": datei}),
    );
    assert_eq!(antwort.status().as_u16(), 200, "POST Vorschau");
    let wert = json_antwort(antwort);
    let url = wert["url"].as_str().expect("url").to_owned();
    let port = vorschau_port_aus_url(&url);
    (port, url)
}

fn vorschau_host_aus_url(url: &str) -> String {
    let rest = url.strip_prefix("http://").expect("http");
    rest.split('/').next().expect("Host").to_owned()
}

fn roh_post(port: u16, host: &str, pfad: &str) -> (u16, HashMap<String, String>, String) {
    let anfrage = format!(
        "POST {pfad} HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    roh_antwort(port, &anfrage)
}

#[test]
fn vorschau_liste_und_start_liefern_url_und_dateien() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000010").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let liste = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/preview", run_id.as_str()),
    ));
    let dateien = liste["files"]
        .as_array()
        .expect("files")
        .iter()
        .map(|wert| wert.as_str().expect("Pfad"))
        .collect::<Vec<_>>();
    assert_eq!(liste["scripts"], false);
    assert_eq!(dateien[0], "index.html");
    assert!(dateien.contains(&"unter/seite.html"));

    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    assert!(port > 0);
    let token = url
        .strip_prefix("http://v-")
        .unwrap()
        .split_once(".preview.localhost:")
        .unwrap()
        .0;
    assert_eq!(token.len(), 32);
    assert!(
        token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
    assert!(url.ends_with("/index.html"));
    server.stoppen();
}

#[test]
fn vorschau_liefert_datei_mit_exakten_headern_und_ohne_cookie() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000011").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let host = vorschau_host_aus_url(&url);

    let (status, kopf, koerper) = roh_get(
        port,
        &host,
        "/index.html",
        &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Mode", "navigate")],
    );
    assert_eq!(status, 200);
    assert!(koerper.contains("Inhalt"));
    assert_eq!(
        kopf.get("content-type").map(String::as_str),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        kopf.get("content-security-policy").map(String::as_str),
        Some(vorschau_csp_erwartet(server.port).as_str())
    );
    assert_eq!(
        kopf.get("x-content-type-options").map(String::as_str),
        Some("nosniff")
    );
    assert_eq!(
        kopf.get("referrer-policy").map(String::as_str),
        Some("no-referrer")
    );
    assert_eq!(
        kopf.get("cache-control").map(String::as_str),
        Some("no-store")
    );
    assert_eq!(
        kopf.get("cross-origin-resource-policy").map(String::as_str),
        Some("same-origin")
    );
    assert_eq!(
        kopf.get("x-dns-prefetch-control").map(String::as_str),
        Some("off")
    );
    assert_eq!(
        kopf.get("permissions-policy").map(String::as_str),
        Some(VORSCHAU_PERMISSIONS_ERWARTET)
    );
    assert!(!kopf.contains_key("set-cookie"), "kein Cookie");
    assert!(
        !kopf.contains_key("access-control-allow-origin"),
        "kein CORS-Origin"
    );
    assert!(
        !kopf.contains_key("access-control-allow-methods"),
        "kein CORS-Methods"
    );
    server.stoppen();
}

#[test]
fn vorschau_skripte_sind_bewusste_wahl_je_unterhaltung() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000019").unwrap();
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let route = format!("/api/runs/{}/preview", run_id.as_str());
    let antwort = json_antwort(post_json(
        &server,
        &cookie,
        &route,
        serde_json::json!({"file": "index.html", "scripts": true}),
    ));
    assert_eq!(antwort["scripts"], true);
    let url = antwort["url"].as_str().unwrap();
    let (status, header, _) = roh_get(
        vorschau_port_aus_url(url),
        &vorschau_host_aus_url(url),
        "/index.html",
        &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Mode", "navigate")],
    );
    assert_eq!(status, 200);
    let csp = header.get("content-security-policy").unwrap();
    assert!(!csp.contains("script-src 'none'"));
    assert!(csp.contains("webrtc 'block'"));
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, &route))["scripts"],
        true
    );
    let antwort = json_antwort(post_json(
        &server,
        &cookie,
        &route,
        serde_json::json!({"file": "index.html", "scripts": false}),
    ));
    assert_eq!(antwort["scripts"], false);
    server.stoppen();
}

#[test]
fn vorschau_skripte_nach_klasse_des_ersten_laufs() {
    for backend in ["local", "deepseek", "claude"] {
        let (_verzeichnis, daten, cwd, home) = neues_umfeld();
        vorschau_grund(&cwd);
        let id = RunId::parse("run_00000000000000000000000000000019").unwrap();
        let speicher = ledger_direkt(&daten);
        speicher.anlegen(&id).unwrap();
        lauf_in_zustand(&speicher, &id, "succeeded");
        run_started_anhaengen(&speicher, &id, backend, None, None, &cwd);
        drop(speicher);
        let mut server = server_starten(&daten, &home, &[]);
        let cookie = anmelden(&server);
        let route = format!("/api/runs/{}/preview", id.as_str());
        let liste = json_antwort(get_cookie(&server, &cookie, &route));
        assert_eq!(liste["scripts_blocked"].is_string(), backend == "local");
        let antwort = post_json(
            &server,
            &cookie,
            &route,
            serde_json::json!({"file": "index.html", "scripts": true}),
        );
        if backend == "local" {
            assert_eq!(antwort.status(), 409);
            assert_eq!(json_antwort(antwort)["reason"], "scripts_blocked");
            let (port, url) = vorschau_starten(&server, &cookie, id.as_str(), "index.html");
            let (status, header, _) = roh_get(
                port,
                &vorschau_host_aus_url(&url),
                "/index.html",
                &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Mode", "navigate")],
            );
            assert_eq!(status, 200);
            assert!(header["content-security-policy"].contains("script-src 'none'"));
            assert!(warte_auf_audit(&daten, "scripts_blocked").contains("scripts_blocked"));
        } else {
            assert_eq!(json_antwort(antwort)["scripts"], true);
            assert!(liste["scripts_blocked"].is_null());
        }
        server.stoppen();
    }
}

#[test]
fn vorschau_host_und_token_pruefung() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000012").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (port, _url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");

    let (status, _, _) = roh_get(port, "boese.example", "/index.html", &[]);
    assert_eq!(status, 421);

    let host = format!("v-00000000000000000000000000000000.preview.localhost:{port}");
    let (status, _, _) = roh_get(port, &host, "/index.html", &[]);
    assert_eq!(status, 404);
    server.stoppen();
}

#[test]
fn vorschau_liest_den_kandidatenstand_der_arbeitskopie() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("index.html"), "<p>echt</p>").expect("echte index.html");
    fs::write(cwd.join("style.css"), "body{color:black}").expect("style.css");
    let run_id = RunId::parse("run_00000000000000000000000000000019").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("index.html"), "<p>kandidat</p>").expect("Kandidat");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/preview", run_id.as_str()),
    ));
    assert!(
        liste["files"]
            .as_array()
            .is_some_and(|dateien| dateien.contains(&serde_json::json!("index.html")))
    );
    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let host = vorschau_host_aus_url(&url);
    let (status, _, koerper) = roh_get(
        port,
        &host,
        "/index.html",
        &[("Sec-Fetch-Mode", "navigate"), ("Sec-Fetch-Dest", "iframe")],
    );
    assert_eq!(status, 200);
    assert_eq!(koerper, "<p>kandidat</p>");
    server.stoppen();
}

#[test]
fn vorschau_html_nur_im_rahmen() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000013").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let host = vorschau_host_aus_url(&url);

    let (status, _, _) = roh_get(port, &host, "/index.html", &[]);
    assert_eq!(status, 403, "ohne Sec-Fetch-Dest");
    let (status, _, _) = roh_get(port, &host, "/index.html", &[("Sec-Fetch-Dest", "iframe")]);
    assert_eq!(status, 403, "ohne Sec-Fetch-Mode");
    for endung in ["htm", "svg", "xml"] {
        fs::write(cwd.join(format!("dokument.{endung}")), "<svg/>").unwrap();
        let (status, _, _) = roh_get(port, &host, &format!("/dokument.{endung}"), &[]);
        assert_eq!(status, 403, "{endung} braucht einen Rahmen");
        let (status, _, _) = roh_get(
            port,
            &host,
            &format!("/dokument.{endung}"),
            &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Mode", "navigate")],
        );
        assert_eq!(status, 200);
    }
    let (status, _, _) = roh_get(port, &host, "/style.css", &[]);
    assert_eq!(status, 200, "CSS braucht keinen Rahmen");
    server.stoppen();
}

#[test]
fn vorschau_pfade_endungen_und_symlink() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    fs::write(cwd.join(".versteckt.html"), "x").expect("versteckt");
    let _ = std::os::unix::fs::symlink("/etc/hostname", cwd.join("aussen.html"));
    let run_id = RunId::parse("run_00000000000000000000000000000014").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let host = vorschau_host_aus_url(&url);

    for pfad in ["/../etc/passwd", "/%2e%2e/etc/passwd", "/.versteckt.html"] {
        let (status, _, _) = roh_get(
            port,
            &host,
            pfad,
            &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Mode", "navigate")],
        );
        assert_ne!(status, 200, "Pfad {pfad}");
    }
    let (status, _, _) = roh_get(port, &host, "/seite.php", &[]);
    assert_eq!(status, 403, "nicht erlaubte Endung");
    let (status, _, _) = roh_get(
        port,
        &host,
        "/aussen.html",
        &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Mode", "navigate")],
    );
    assert_ne!(status, 200, "Symlink nach aussen");
    let (status, _, _) = roh_get(port, &host, "/style.css", &[]);
    assert_eq!(status, 200);
    server.stoppen();
}

#[test]
fn vorschau_lehnt_zu_grosse_datei_ab() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let gross = cwd.join("gross.mp4");
    let datei = fs::File::create(&gross).expect("anlegen");
    datei.set_len(33 * 1024 * 1024).expect("set_len");
    drop(datei);
    let run_id = RunId::parse("run_00000000000000000000000000000015").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let host = vorschau_host_aus_url(&url);

    let (status, _, _) = roh_get(port, &host, "/gross.mp4", &[]);
    assert_eq!(status, 413);
    server.stoppen();
}

#[test]
fn vorschau_port_lehnt_post_ab() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000016").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let host = vorschau_host_aus_url(&url);

    let (status, _, _) = roh_post(port, &host, "/index.html");
    assert!(status >= 400, "POST auf dem Vorschau-Port");
    server.stoppen();
}

#[test]
fn vorschau_und_haupt_port_getrennt() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000017").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let host = vorschau_host_aus_url(&url);

    let (status, _, _) = roh_get(port, &host, "/api/runs", &[]);
    assert_eq!(status, 404, "keine API auf dem Vorschau-Port");

    let antwort = get_cookie(&server, &cookie, "/index.html");
    assert_eq!(
        antwort.status().as_u16(),
        404,
        "keine Vorschau auf dem Haupt-Port"
    );
    server.stoppen();
}

#[test]
fn vorschau_haupt_csp_exakt_und_corp() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000018").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (vorschau_port, _url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let csp = csp_haupt_erwartet(vorschau_port);

    let faelle: Vec<(u16, HttpResponse)> = vec![
        (200, get_cookie(&server, &cookie, "/")),
        (401, get(&server, "/")),
        (404, get_cookie(&server, &cookie, "/api/gibt-es-nicht")),
    ];
    for (erwartet, antwort) in faelle {
        assert_eq!(antwort.status().as_u16(), erwartet);
        let kopf = antwort.headers();
        assert_eq!(
            kopf.get("content-security-policy")
                .and_then(|wert| wert.to_str().ok()),
            Some(csp.as_str()),
            "CSP exakt bei {erwartet}"
        );
        assert_eq!(
            kopf.get("cross-origin-resource-policy")
                .and_then(|wert| wert.to_str().ok()),
            Some("same-origin"),
            "CORP bei {erwartet}"
        );
    }

    let roh = "GET / HTTP/1.1\r\nHost: boese.example\r\nConnection: close\r\n\r\n";
    let (status, kopf) = roh_anfrage(server.port, roh);
    assert_eq!(status, 421);
    assert_eq!(
        kopf.get("content-security-policy").map(String::as_str),
        Some(csp.as_str())
    );
    assert_eq!(
        kopf.get("cross-origin-resource-policy").map(String::as_str),
        Some("same-origin")
    );
    server.stoppen();
}

#[test]
fn vorschau_struktur_ein_iframe_und_elementnavigation() {
    let html = include_str!("../src/web/index.html");
    let js = include_str!("../src/web/app.js");

    let anzahl = html.matches("<iframe").count();
    assert_eq!(anzahl, 1, "genau ein iframe");
    if anzahl > 0 {
        let anfang = html.find("<iframe").expect("iframe");
        let ende = html[anfang..]
            .find('>')
            .map(|relativ| anfang + relativ)
            .expect("iframe-Ende");
        let tag = &html[anfang..=ende];
        assert!(
            tag.contains("sandbox=\"allow-scripts allow-same-origin allow-forms allow-modals\""),
            "iframe sandbox: {tag}"
        );
        assert!(
            tag.contains("referrerpolicy=\"no-referrer\""),
            "iframe referrerpolicy: {tag}"
        );
        assert!(!tag.contains("src="), "iframe ohne src: {tag}");
        assert!(!tag.contains("srcdoc"), "iframe ohne srcdoc: {tag}");
    }
    let alt =
        js.matches("window.open(").count() == 1 && js.matches("location.replace(").count() == 0;
    let neu = !js.contains("window.open") && js.matches("location.replace(").count() == 1;
    assert!(
        alt || neu,
        "genau eine Vorschau-Navigation (Uebergang oder Zielzustand)"
    );
    assert!(
        !js.contains("addEventListener(\"message\""),
        "app.js darf keine Nachrichten aus dem Vorschau-Rahmen annehmen"
    );
    assert!(
        !js.contains("onmessage"),
        "app.js darf keinen onmessage-Handler setzen"
    );
}

fn registry_fuer_web(home: &Path) {
    let schreibe = |pfad: PathBuf, text: String| {
        fs::create_dir_all(pfad.parent().expect("Elternordner")).expect("Ordner");
        fs::write(pfad, text).expect("Datei");
    };
    schreibe(
        home.join("wissen/ai/environment.json"),
        serde_json::json!({
            "repo_basis": home.join("repos"),
            "mcp": [
                {"name": "harmlos", "agents": ["native"], "profile": ["desktop"],
                 "transport": "stdio", "command": "false",
                 "hinweis": format!("Lokaler Server. {}", "Sehr lange Beschreibung. ".repeat(30))},
                {"name": "privat", "agents": ["native"], "profile": ["desktop"],
                 "transport": "stdio", "command": "false"},
                {"name": "ohne", "agents": ["native"], "profile": ["desktop"],
                 "transport": "stdio", "command": "false"},
                {"name": "nur-claude", "agents": ["claude"], "profile": ["desktop"],
                 "transport": "stdio", "command": "false"}
            ]
        })
        .to_string(),
    );
    schreibe(
        home.join("skills/beispiel/SKILL.md"),
        "---\nname: beispiel\ndescription: Ein Beispiel-Skill.\n---\nInhalt\n".to_owned(),
    );
    schreibe(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({
            "registry": home.join("wissen/ai/environment.json"),
            "skills": [home.join("skills")],
            "profile": "desktop",
            "servers": {
                "harmlos": {"provides_private": false, "provides_untrusted": false, "can_send": false},
                "privat": {"provides_private": true, "provides_untrusted": false, "can_send": false}
            }
        })
        .to_string(),
    );
}

#[test]
fn katalog_route_liefert_server_mit_einstufung_und_skills() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    registry_fuer_web(&home);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = get_cookie(&server, &cookie, "/api/catalog");
    assert_eq!(antwort.status().as_u16(), 200);
    let wert = json_antwort(antwort);
    let liste = wert["servers"].as_array().expect("servers");
    let namen: Vec<&str> = liste
        .iter()
        .map(|s| s["name"].as_str().expect("name"))
        .collect();
    assert_eq!(
        namen,
        ["harmlos", "ohne", "privat"],
        "nur Eintraege fuer native"
    );
    let harmlos = &liste[0];
    assert_eq!(harmlos["classification"]["provides_private"], false);
    assert!(
        harmlos["note"].as_str().expect("note").chars().count() <= 201,
        "note gekuerzt"
    );
    assert_eq!(liste[1]["classification"], "unknown");
    assert_eq!(liste[2]["classification"]["provides_private"], true);
    assert_eq!(wert["skills"][0]["name"], "beispiel");
    server.stoppen();
}

#[test]
fn start_mit_mcp_wird_geprueft_und_an_kalnor_run_weitergereicht() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    registry_fuer_web(&home);
    let argumente = home.join("argumente.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
            ("DEEPSEEK_API_KEY", "x"),
        ],
    );
    let cookie = anmelden(&server);
    let basis = |extra: Value| {
        let mut wert = serde_json::json!({"backend":"deepseek","cwd":cwd,"prompt":"test"});
        for (k, v) in extra.as_object().expect("Objekt") {
            wert[k] = v.clone();
        }
        wert
    };
    let ok = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(
            serde_json::json!({"mcp":["harmlos"],"mcp_write":["harmlos"],"skills":["beispiel"],"access":"write"}),
        ),
    );
    assert_eq!(ok.status().as_u16(), 202, "{}", koerper(ok));
    let text = fs::read_to_string(&argumente).expect("Argumente");
    let zeilen: Vec<&str> = text.lines().collect();
    for (flag, wert) in [
        ("--mcp", "harmlos"),
        ("--mcp-write", "harmlos"),
        ("--skills", "beispiel"),
    ] {
        assert!(
            zeilen.windows(2).any(|p| p[0] == flag && p[1] == wert),
            "{flag} fehlt: {zeilen:?}"
        );
    }
    assert!(zeilen.contains(&"--approval-external"));
    assert!(!zeilen.contains(&"--mcp-allow-risk"));

    // read ist eine Schreibobergrenze: schreibende Server gehen dort nicht.
    let read_schreiben = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(serde_json::json!({"mcp":["harmlos"],"mcp_write":["harmlos"],"access":"read"})),
    );
    assert_eq!(read_schreiben.status().as_u16(), 400);
    assert!(koerper(read_schreiben).contains("write or exec"));

    // Klasse external bekommt keinen privaten Server; der Grund steht in der Antwort.
    let privat = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(serde_json::json!({"mcp":["privat"]})),
    );
    assert_eq!(privat.status().as_u16(), 400);
    assert!(koerper(privat).contains("external"));
    // Nicht eingestuft: braucht allow_risk, und external lehnt es auch dann ab.
    let ohne = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(serde_json::json!({"mcp":["ohne"]})),
    );
    assert_eq!(ohne.status().as_u16(), 400);
    let ohne = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(serde_json::json!({"mcp":["ohne"],"allow_risk":true})),
    );
    assert_eq!(ohne.status().as_u16(), 400);
    // Unbekannt, falscher Name, mcp_write ohne mcp, Broker mit Datenordner unter /tmp.
    for formular in [
        basis(serde_json::json!({"mcp":["gibtsnicht"]})),
        basis(serde_json::json!({"mcp":["-x"]})),
        basis(serde_json::json!({"mcp_write":["harmlos"]})),
        // claude mit MCP bekommt den Broker; der Datenordner dieser Tests liegt unter /tmp,
        // wo das Modell schreiben koennte: abgelehnt (gilt auch fuer die Arbeitsflaeche).
        basis(serde_json::json!({"mcp":["harmlos"],"backend":"claude"})),
        basis(serde_json::json!({"mcp":["harmlos"],"backend":"codex"})),
        basis(serde_json::json!({"skills":"gibtsnicht"})),
        basis(serde_json::json!({"skills":["gibtsnicht"]})),
    ] {
        let antwort = post_json(&server, &cookie, "/api/runs", formular.clone());
        assert_eq!(antwort.status().as_u16(), 400, "{formular}");
    }
    // Die Ablehnung fuer claude und codex nennt die Ueberschneidung.
    for backend in ["claude", "codex"] {
        let mut antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            basis(serde_json::json!({"mcp":["harmlos"],"backend":backend})),
        );
        assert_eq!(antwort.status().as_u16(), 400);
        let text = antwort.body_mut().read_to_string().unwrap_or_default();
        assert!(text.contains("overlaps"), "{backend}: {text}");
    }
    server.stoppen();
}

#[test]
fn freigabe_route_entscheidet_einmal() {
    use kalnor_protocol::FreigabeEntscheidung;
    use kalnor_provider::freigabe;
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    fs::create_dir_all(&daten).expect("Daten");
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let id = RunId::parse("run_11111111111111111111111111111111").expect("RunId");
    let aid = freigabe::neue_id().expect("ID");
    let pfad = format!("/api/runs/{}/approvals/{aid}", id.as_str());
    // Unbekannte Freigabe.
    let r = post_json(
        &server,
        &cookie,
        &pfad,
        serde_json::json!({"decision":"allow"}),
    );
    assert_eq!(r.status().as_u16(), 404);
    freigabe::anfrage_ablegen(&daten, &id, &aid, freigabe::jetzt_ms() + 60_000).expect("Anfrage");
    // Ungueltige Eingaben.
    for (p, k) in [
        (pfad.clone(), serde_json::json!({"decision":"vielleicht"})),
        (pfad.clone(), serde_json::json!({})),
        (
            pfad.clone(),
            serde_json::json!({"decision":"allow","extra":1}),
        ),
        (
            format!("/api/runs/{}/approvals/apr_zzzz", id.as_str()),
            serde_json::json!({"decision":"allow"}),
        ),
        (
            format!("/api/runs/{}/approvals/..%2F..", id.as_str()),
            serde_json::json!({"decision":"allow"}),
        ),
    ] {
        let r = post_json(&server, &cookie, &p, k);
        assert!(matches!(r.status().as_u16(), 400 | 404), "{p}");
    }
    assert!(freigabe::entscheidung_lesen(&daten, &id, &aid).is_none());
    let r = post_json(
        &server,
        &cookie,
        &pfad,
        serde_json::json!({"decision":"deny"}),
    );
    assert_eq!(r.status().as_u16(), 200);
    let wert = json_antwort(r);
    assert_eq!(wert["decision"], "deny");
    assert_eq!(
        freigabe::entscheidung_lesen(&daten, &id, &aid),
        Some((FreigabeEntscheidung::Deny, "web".to_owned()))
    );
    let r = post_json(
        &server,
        &cookie,
        &pfad,
        serde_json::json!({"decision":"allow"}),
    );
    assert_eq!(r.status().as_u16(), 409);
    // Ohne Anmeldung und ohne X-Kalnor greift der Schutz wie bei jeder POST-Route.
    let r = post_json_ohne_origin(&server, &cookie, &pfad);
    assert_eq!(r.status().as_u16(), 403);
    server.stoppen();
}

// ---------- Ergebnisse ----------

fn ergebnis_ereignis(speicher: &SqliteLedger, run_id: &RunId, n: u32, payload: Payload) {
    speicher
        .anhaengen(
            run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: format!("2026-11-08T10:00:{n:02}.000Z"),
                actor_id: "runner".to_owned(),
                payload,
            },
        )
        .expect("Ereignis");
}

fn antwort_kopf(antwort: &HttpResponse, name: &str) -> String {
    antwort
        .headers()
        .get(name)
        .map(|wert| wert.to_str().expect("Kopf").to_owned())
        .unwrap_or_default()
}

fn bytes_antwort(mut antwort: HttpResponse) -> Vec<u8> {
    antwort.body_mut().read_to_vec().expect("Koerper")
}

#[test]
fn ergebnis_routen_liste_download_zip_antwort_und_ordner() {
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("rechner.html"), "<script>alert(1)</script>\n").expect("html");
    fs::write(cwd.join("notiz.txt"), "Hallo\n").expect("txt");
    fs::write(cwd.join("bild.png"), [0x89, b'P', b'N', b'G']).expect("png");
    fs::write(cwd.join("daten.bin"), [0xff, 0xfe, 0x00]).expect("bin");
    fs::write(cwd.join("rest.txt"), "kein Ergebnis\n").expect("rest");
    let aussen = verzeichnis.path().join("geheim.txt");
    fs::write(&aussen, "geheim\n").expect("geheim");
    std::os::unix::fs::symlink(&aussen, cwd.join("link.txt")).expect("Symlink");

    let run_id = RunId::parse("run_00000000000000000000000000000030").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("offen.txt"), "offen\n").expect("offen");
    {
        let speicher = ledger_direkt(&daten);
        let schreiben = |n: u32, pfad: &str| {
            ergebnis_ereignis(
                &speicher,
                &run_id,
                n,
                Payload::ToolCall(WerkzeugAufruf {
                    call_id: format!("c{n}"),
                    name: "write_file".to_owned(),
                    input: serde_json::json!({"path": pfad}),
                }),
            );
        };
        for (n, pfad) in [
            "rechner.html",
            "notiz.txt",
            "bild.png",
            "daten.bin",
            "link.txt",
        ]
        .iter()
        .enumerate()
        {
            schreiben(10 + n as u32, pfad);
        }
        ergebnis_ereignis(
            &speicher,
            &run_id,
            20,
            Payload::ChangesApplied(AenderungenAngewandt {
                session_id: "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
                files_new: 1,
                files_changed: 0,
                files_deleted: 0,
                bytes: 1,
                conflicts_overridden: 0,
                entries: Some(vec![DateiEintrag {
                    path: "rechner.html".to_owned(),
                    kind: "new".to_owned(),
                    size: 26,
                }]),
                partial: None,
            }),
        );
        ergebnis_ereignis(
            &speicher,
            &run_id,
            21,
            Payload::AssistantText(AssistentText {
                text: "Hier `rechner.html`:\n```html\n<p>x</p>\n```\n".to_owned(),
                partial: None,
            }),
        );
    }
    let id = run_id.as_str();

    // fake xdg-open: kein echtes Fenster im Test.
    let bin = verzeichnis.path().join("bin");
    fs::create_dir_all(&bin).expect("bin");
    let marke = verzeichnis.path().join("marke.txt");
    let skript = bin.join("xdg-open");
    fs::write(
        &skript,
        // Erst in eine Nebendatei schreiben, dann umbenennen: die Marke ist nie leer sichtbar.
        format!(
            "#!/bin/sh\nprintf '%s' \"$1\" > '{m}.neu' && mv '{m}.neu' '{m}'\n",
            m = marke.display()
        ),
    )
    .expect("Skript");
    fs::set_permissions(&skript, fs::Permissions::from_mode(0o755)).expect("chmod");
    let pfad_env = format!("{}:/usr/bin:/bin", bin.display());
    let mut server = server_starten(&daten, &home, &[("PATH", &pfad_env), ("DISPLAY", ":0")]);
    let rohe_liste = format!("/api/runs/{id}/results");

    // Ohne Anmeldung: 401 auf jeder Ergebnisroute.
    for pfad in [
        rohe_liste.clone(),
        format!("{rohe_liste}/file?path=notiz.txt"),
        format!("{rohe_liste}/zip"),
        format!("/api/runs/{id}/answer"),
        format!("/api/runs/{id}/answer/blocks/1/0"),
    ] {
        assert_eq!(get(&server, &pfad).status().as_u16(), 401, "{pfad}");
    }
    let cookie = anmelden(&server);

    // Liste.
    let liste = json_antwort(get_cookie(&server, &cookie, &rohe_liste));
    assert_eq!(liste["working_copy"], serde_json::json!(true));
    assert_eq!(liste["open"], serde_json::json!(1));
    let datei = |p: &str| {
        liste["files"]
            .as_array()
            .expect("files")
            .iter()
            .find(|d| d["path"] == p)
            .cloned()
            .unwrap_or_else(|| panic!("{p} fehlt"))
    };
    assert_eq!(datei("offen.txt")["state"], serde_json::json!("open"));
    assert_eq!(datei("rechner.html")["state"], serde_json::json!("applied"));
    assert_eq!(
        datei("notiz.txt")["abs_path"],
        serde_json::json!(cwd.join("notiz.txt").to_string_lossy())
    );
    assert_eq!(datei("link.txt")["downloadable"], serde_json::json!(false));

    // Download: immer attachment und nosniff; Inhalt bleibt unveraendert.
    let r = get_cookie(
        &server,
        &cookie,
        &format!("{rohe_liste}/file?path=rechner.html"),
    );
    assert_eq!(r.status().as_u16(), 200);
    assert!(antwort_kopf(&r, "content-disposition").starts_with("attachment;"));
    assert_eq!(antwort_kopf(&r, "x-content-type-options"), "nosniff");
    assert_eq!(antwort_kopf(&r, "content-type"), "application/octet-stream");
    assert_eq!(bytes_antwort(r), b"<script>alert(1)</script>\n");
    // Offene Datei kommt aus der Arbeitskopie.
    let r = get_cookie(
        &server,
        &cookie,
        &format!("{rohe_liste}/file?path=offen.txt"),
    );
    assert_eq!(bytes_antwort(r), b"offen\n");

    // Inline: HTML wird nie als HTML ausgeliefert, Text als text/plain, Bild als Bild.
    let r = get_cookie(
        &server,
        &cookie,
        &format!("{rohe_liste}/file?path=rechner.html&disposition=inline"),
    );
    assert_eq!(
        antwort_kopf(&r, "content-type"),
        "text/plain; charset=utf-8"
    );
    assert_eq!(antwort_kopf(&r, "x-content-type-options"), "nosniff");
    let r = get_cookie(
        &server,
        &cookie,
        &format!("{rohe_liste}/file?path=bild.png&disposition=inline"),
    );
    assert_eq!(antwort_kopf(&r, "content-type"), "image/png");
    let r = get_cookie(
        &server,
        &cookie,
        &format!("{rohe_liste}/file?path=daten.bin&disposition=inline"),
    );
    assert!(antwort_kopf(&r, "content-disposition").starts_with("attachment;"));

    // Pfadangriffe: 404, nie Inhalt.
    for pfad in [
        "../geheim.txt",
        "%2e%2e/geheim.txt",
        "/etc/passwd",
        "link.txt",
        "rest.txt",
        "fehlt.txt",
    ] {
        let r = get_cookie(&server, &cookie, &format!("{rohe_liste}/file?path={pfad}"));
        assert_eq!(r.status().as_u16(), 404, "{pfad}");
    }
    assert_eq!(
        get_cookie(&server, &cookie, &format!("{rohe_liste}/file"))
            .status()
            .as_u16(),
        400
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/api/runs/run_zzzz/results")
            .status()
            .as_u16(),
        400
    );

    // ZIP.
    let r = get_cookie(&server, &cookie, &format!("{rohe_liste}/zip"));
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(antwort_kopf(&r, "content-type"), "application/zip");
    assert!(antwort_kopf(&r, "content-disposition").starts_with("attachment;"));
    let zip = bytes_antwort(r);
    let mut namen: Vec<String> = kalnor::ergebnisse::zip_eintraege(&zip)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    namen.sort();
    assert_eq!(
        namen,
        vec![
            "bild.png",
            "daten.bin",
            "notiz.txt",
            "offen.txt",
            "rechner.html"
        ]
    );

    // Antwort und Codeblock.
    let r = get_cookie(&server, &cookie, &format!("/api/runs/{id}/answer"));
    assert!(antwort_kopf(&r, "content-type").starts_with("text/markdown"));
    assert!(antwort_kopf(&r, "content-disposition").starts_with("attachment;"));
    assert!(koerper(r).contains("```html"));
    let ereignisse = ledger_direkt(&daten)
        .ereignisse(&run_id)
        .expect("Ereignisse");
    let seq = ereignisse
        .iter()
        .find(|e| matches!(e.payload, Payload::AssistantText(_)))
        .expect("Text")
        .seq;
    let r = get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{id}/answer/blocks/{seq}/0"),
    );
    assert_eq!(r.status().as_u16(), 200);
    assert!(antwort_kopf(&r, "content-disposition").contains("filename=\"rechner.html\""));
    assert_eq!(koerper(r), "<p>x</p>");
    let r = get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{id}/answer/blocks/{seq}/7"),
    );
    assert_eq!(r.status().as_u16(), 404);

    // Ordner oeffnen: wie jede POST-Route mit X-Kalnor und Origin.
    let pfad = format!("{rohe_liste}/open-folder");
    assert_eq!(
        post_json_ohne_origin(&server, &cookie, &pfad)
            .status()
            .as_u16(),
        403
    );
    let r = post_json(&server, &cookie, &pfad, serde_json::json!({}));
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(
        json_antwort(r)["opened"],
        serde_json::json!(cwd.to_string_lossy())
    );
    let ende = Instant::now() + FRIST;
    while !marke.exists() && Instant::now() < ende {
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        fs::read_to_string(&marke).expect("Marke"),
        fs::canonicalize(&cwd).expect("kanonisch").to_string_lossy()
    );
    server.stoppen();

    // Ohne Desktop (kein DISPLAY/WAYLAND_DISPLAY) wird nichts geoeffnet.
    let _ = fs::remove_file(&marke);
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("PATH", &pfad_env),
            ("DISPLAY", ""),
            ("WAYLAND_DISPLAY", ""),
        ],
    );
    let cookie = anmelden(&server);
    let r = post_json(&server, &cookie, &pfad, serde_json::json!({}));
    assert_eq!(r.status().as_u16(), 409);
    assert!(!marke.exists());
    server.stoppen();
}

// ---------- Verbrauchsarchiv ----------

fn archiv_json(maschine: &str, zeilen: usize) -> String {
    let mut text = format!(
        r#"{{"format_version":2,"maschine":"{maschine}","host":"fremder-rechner","profil":"p","erzeugt":"x","granularitaet":"minute","hinweis":"","spalten":["ts","agent","project","model","branch","effort","sidechain","input","output","cache_read","cache_write","cache_write_1h","messages","duration_minutes"],"zeilen":["#
    );
    for i in 0..zeilen {
        if i > 0 {
            text.push(',');
        }
        text.push_str(&format!(
            r#"["2026-10-{:02}T10:{:02}","claude","/home/GEHEIM-PFAD-{i}","claude-opus-5","GEHEIMER-BRANCH","",0,1,2,3,4,0,1,1]"#,
            1 + (i % 28),
            i % 60
        ));
    }
    text.push_str("]}");
    text
}

fn post_roh(server: &Server, cookie: &str, pfad: &str, typ: &str, text: &str) -> HttpResponse {
    agent()
        .post(server.pfad_url(pfad).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie)
        .header("X-Kalnor", "1")
        .header("Origin", server.origin().as_str())
        .header("Content-Type", typ)
        .send(text)
        .expect("POST")
}

#[test]
fn archiv_api_importiert_listet_berichtet_und_entfernt() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let leer = json_antwort(get_cookie(&server, &cookie, "/api/usage/archive"));
    assert_eq!(leer["machines"].as_array().expect("Liste").len(), 0);

    // Groesser als das normale 64-KiB-Limit, aber unter dem Archivlimit.
    let archiv = archiv_json("host-win", 3000);
    assert!(archiv.len() > 200 * 1024);
    let antwort = post_roh(
        &server,
        &cookie,
        "/api/usage/archive",
        "application/json",
        &archiv,
    );
    assert_eq!(antwort.status().as_u16(), 200);
    let wert = json_antwort(antwort);
    assert_eq!(wert["machine"], "host-win");
    assert_eq!(wert["rows"], 3000);
    // zweiter Import derselben Datei: gleiche Summen
    let wert = json_antwort(post_roh(
        &server,
        &cookie,
        "/api/usage/archive",
        "application/json; charset=utf-8",
        &archiv,
    ));
    assert_eq!(wert["agents"]["claude"]["requests"], 3000);

    let liste = json_antwort(get_cookie(&server, &cookie, "/api/usage/archive"));
    assert_eq!(liste["machines"].as_array().expect("Liste").len(), 1);
    assert_eq!(liste["machines"][0]["machine"], "host-win");

    let bericht = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/report?group=model&period=all&origin=external",
    ));
    assert_eq!(bericht["total"]["request_count"], 3000);
    let zeile = &bericht["by_model"][0];
    assert_eq!(zeile["source"], "archive");
    assert_eq!(zeile["machine"], "host-win");
    assert_eq!(zeile["origin"], "external");
    // Gesamtansicht: je System, Monatsverlauf und Daten seit
    let bericht = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/report?group=system&period=all&origin=all",
    ));
    assert_eq!(bericht["by_backend"]["claude"]["request_count"], 3000);
    assert!(
        bericht["by_month"]
            .as_array()
            .expect("by_month")
            .iter()
            .all(|z| {
                z["month"].as_str().is_some_and(|m| m.len() == 7) && z["backend"] == "claude"
            })
    );
    assert!(!bericht["by_month"].as_array().expect("by_month").is_empty());
    assert!(
        bericht["coverage"]
            .as_array()
            .expect("coverage")
            .iter()
            .any(|a| a["source"] == "archive" && a["machine"] == "host-win")
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/api/report?group=month")
            .status()
            .as_u16(),
        200
    );
    // nur Kalnor: ohne Archiv
    let bericht = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/report?group=model&period=all&origin=kalnor",
    ));
    assert_eq!(bericht["total"]["request_count"], 0);

    // Entfernen: ungueltiger Name 400, unbekannt 404, vorhanden 200
    let leer = serde_json::json!({});
    let r = post_json(
        &server,
        &cookie,
        "/api/usage/archive/A%20B/remove",
        leer.clone(),
    );
    assert_eq!(r.status().as_u16(), 400);
    let r = post_json(
        &server,
        &cookie,
        "/api/usage/archive/unbekannt/remove",
        leer.clone(),
    );
    assert_eq!(r.status().as_u16(), 404);
    let r = post_json(&server, &cookie, "/api/usage/archive/host-win/remove", leer);
    assert_eq!(r.status().as_u16(), 200);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/usage/archive"));
    assert_eq!(liste["machines"].as_array().expect("Liste").len(), 0);
    server.stoppen();
}

#[test]
fn archiv_api_prueft_content_type_validierung_und_csrf() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let gut = archiv_json("host-win", 2);
    let r = post_roh(&server, &cookie, "/api/usage/archive", "text/plain", &gut);
    assert_eq!(r.status().as_u16(), 415);
    let r = post_roh(
        &server,
        &cookie,
        "/api/usage/archive",
        "application/json",
        "{kaputt",
    );
    assert_eq!(r.status().as_u16(), 400);
    let fehler = json_antwort(r)["error"].as_str().expect("Text").to_owned();
    assert!(fehler.contains("Invalid archive file"), "{fehler}");
    let r = post_roh(
        &server,
        &cookie,
        "/api/usage/archive",
        "application/json",
        &gut.replace("\"format_version\":2", "\"format_version\":3"),
    );
    assert_eq!(r.status().as_u16(), 400);
    // Schutz wie bei anderen POST: ohne Origin 403, ohne Anmeldung 401
    let r = post_json_ohne_origin(&server, &cookie, "/api/usage/archive");
    assert_eq!(r.status().as_u16(), 403);
    let r = agent()
        .get(server.pfad_url("/api/usage/archive").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .call()
        .expect("GET");
    assert_eq!(r.status().as_u16(), 401);
    server.stoppen();
}

// ---------- Auftragsketten (R21c) ----------

const KETTE_BWRAP: &str = "/usr/bin/bwrap";

/// Ketten brauchen bwrap und eine delegierte cgroup-v2; sonst werden die Tests uebersprungen.
fn ketten_umgebung_ok() -> bool {
    if !Path::new(KETTE_BWRAP).is_file() {
        eprintln!("{KETTE_BWRAP} fehlt, Test uebersprungen");
        return false;
    }
    let probe = RunId::neu().expect("Probe-ID");
    match kalnor_runner::LaufCgroup::vorbereiten(&probe, Path::new("/sys/fs/cgroup")) {
        Ok(cgroup) => {
            let _ = cgroup.aufraeumen(Duration::from_secs(2), true);
            true
        }
        Err(fehler) => {
            eprintln!("cgroup nicht nutzbar ({fehler}), Test uebersprungen");
            false
        }
    }
}

struct FakeAnbieter {
    kind: Child,
    port: u16,
}

impl Drop for FakeAnbieter {
    fn drop(&mut self) {
        let _ = self.kind.kill();
        let _ = self.kind.wait();
    }
}

fn fake_anbieter(skript: &[Value], ordner: &Path) -> FakeAnbieter {
    fs::create_dir_all(ordner).expect("Skriptordner");
    let datei = ordner.join("skript.jsonl");
    let text: String = skript.iter().map(|z| format!("{z}\n")).collect();
    fs::write(&datei, text).expect("Skript");
    let port_datei = ordner.join("skript.port");
    let pfad = gemeinsam::hilfsbinary("fakeanbieter");
    #[allow(clippy::zombie_processes)]
    let kind = Command::new(pfad)
        .arg(&datei)
        .arg(ordner.join("anfragen.jsonl"))
        .arg(&port_datei)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("fakeanbieter starten");
    let ende = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(t) = fs::read_to_string(&port_datei)
            && let Ok(port) = t.trim().parse()
        {
            return FakeAnbieter { kind, port };
        }
        assert!(Instant::now() < ende, "fakeanbieter ohne Port");
        thread::sleep(Duration::from_millis(20));
    }
}

fn kette_antwort(inhalt: Value) -> Value {
    static ZAEHLER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nr = ZAEHLER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    serde_json::json!({"status": 200, "body": {
        "id": format!("web-resp-{nr}"), "model": "deepseek-flash",
        "choices": [{"message": inhalt}],
        "usage": {"prompt_tokens": 10, "prompt_cache_hit_tokens": 0,
                  "prompt_cache_miss_tokens": 10, "completion_tokens": 5,
                  "completion_tokens_details": {"reasoning_tokens": 0}}
    }})
}

fn kette_text(text: &str) -> Value {
    kette_antwort(serde_json::json!({"role": "assistant", "content": text}))
}

fn kette_skript(verzoegerung_ms: u64) -> Vec<Value> {
    let plan = serde_json::json!({
        "schema_version": 0, "titel": "Webplan", "ziel": "Datei anlegen", "annahmen": [],
        "tickets": [{
            "id": "T1", "titel": "Datei", "ziel": "Die Datei anlegen",
            "kriterien": ["src/neu.rs existiert"], "prioritaet": 1, "abhaengig_von": [],
            "source_ref": null,
            "evidence_requirements": [{"kind": "source", "source_paths": ["src/neu.rs"]}],
            "execution": {"kind": "code_change", "write_paths": ["src"], "existing_work_item_id": null}
        }]
    });
    let mut plan_antwort = kette_text(&format!("Plan:\n```json\n{plan}\n```"));
    if verzoegerung_ms > 0 {
        plan_antwort["delay_ms"] = serde_json::json!(verzoegerung_ms);
    }
    let schreiben = kette_antwort(serde_json::json!({"role": "assistant", "content": null,
        "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "write_file",
            "arguments": serde_json::json!({"path": "src/neu.rs", "content": "fn neu() {}\n"}).to_string()}}]}));
    let review = kette_text(
        &serde_json::json!({
            "plan_covers_request": true,
            "criteria": [{"ticket_id": "T1", "index": 0, "verdict": "satisfied", "reason": "geprueft"}],
            "findings": []
        })
        .to_string(),
    );
    vec![plan_antwort, schreiben, kette_text("fertig"), review]
}

/// Server mit Fake-Anbieter fuer Ketten (alle Rollen ueber deepseek).
fn ketten_server(daten: &Path, home: &Path, anbieter: &FakeAnbieter) -> Server {
    ketten_server_mit(daten, home, anbieter, &[])
}

fn ketten_server_mit(
    daten: &Path,
    home: &Path,
    anbieter: &FakeAnbieter,
    extra_env: &[(&str, &str)],
) -> Server {
    let cache = daten.parent().expect("Elternordner").join("cache");
    fs::create_dir_all(&cache).expect("Cache");
    let basis = format!("http://127.0.0.1:{}", anbieter.port);
    let mut env = vec![
        ("KALNOR_PROVIDER_BASE_URL", basis.as_str()),
        ("DEEPSEEK_API_KEY", "testschluessel-web-kette"),
        ("XDG_CACHE_HOME", cache.to_str().expect("Pfad")),
    ];
    env.extend_from_slice(extra_env);
    server_starten(daten, home, &env)
}

fn kette_body(cwd: &Path, prompt: &str) -> Value {
    serde_json::json!({
        "cwd": cwd.to_string_lossy(),
        "prompt": prompt,
        "class": "external",
        // Seit R23 P5 ist `auto` der Standard von `route`; diese Tests prueften R21 (feste
        // Rollen aus den Angaben), also ausdruecklich `fixed`.
        "route": "fixed",
        "roles": {
            "plan": {"backend": "deepseek", "model": "deepseek-flash"},
            "implement": {"backend": "deepseek", "model": "deepseek-flash"},
            "review": {"backend": "deepseek", "model": "deepseek-pro"}
        },
        "checks": [["test", "-f", "src/neu.rs"]]
    })
}

fn kette_status(server: &Server, cookie: &str, id: &str) -> Value {
    json_antwort(get_cookie(server, cookie, &format!("/api/chains/{id}")))
}

fn warte_auf_kette(server: &Server, cookie: &str, id: &str) -> Value {
    let ende = Instant::now() + Duration::from_secs(120);
    loop {
        let antwort = get_cookie(server, cookie, &format!("/api/chains/{id}"));
        if antwort.status().as_u16() == 200 {
            let status = json_antwort(antwort);
            let zustand = status["state"].as_str().unwrap_or("").to_owned();
            if ["succeeded", "failed", "cancelled", "unknown"].contains(&zustand.as_str()) {
                return status;
            }
        }
        assert!(Instant::now() < ende, "Kette {id} endete nicht");
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn ketten_defaults_zeigen_rollen_und_pruefbefehle_des_ordners() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    fs::create_dir_all(cwd.join(".kalnor")).expect("Ordner");
    fs::write(
        cwd.join(".kalnor/checks.json"),
        r#"{"version":1,"checks":[{"label":"Test","argv":["cargo","test","--offline"]}]}"#,
    )
    .expect("checks.json");
    let d = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/chains/defaults?cwd={}", cwd.to_string_lossy()),
    ));
    let abo = &d["classes"]["subscription"];
    assert_eq!(abo["plan"]["backend"], "claude");
    assert_eq!(abo["review"]["backend"], "codex");
    assert!(d["classes"]["local"]["implement"].is_null());
    assert_eq!(d["checks"]["source"], ".kalnor/checks.json");
    assert_eq!(d["checks"]["commands"][0]["label"], "Test");
    assert_eq!(d["checks"]["commands"][0]["argv"][0], "cargo");
    // Ohne Ordner keine Pruefbefehle; ein unzulaessiger Ordner ist 400.
    let ohne = json_antwort(get_cookie(&server, &cookie, "/api/chains/defaults"));
    assert!(ohne["checks"].is_null());
    let schlecht = get_cookie(&server, &cookie, "/api/chains/defaults?cwd=/etc");
    assert_eq!(schlecht.status().as_u16(), 400);
    server.stoppen();
}

#[test]
fn ketten_start_validiert_wie_die_cli_und_legt_nichts_an() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let gut = kette_body(&cwd, "Lege src/neu.rs an.");
    let faelle: Vec<(&str, Value, &str)> = vec![
        (
            "leerer Auftrag",
            {
                let mut b = gut.clone();
                b["prompt"] = "".into();
                b
            },
            "prompt",
        ),
        (
            "Bindestrich",
            {
                let mut b = gut.clone();
                b["prompt"] = "--evil".into();
                b
            },
            "prompt",
        ),
        (
            "fremder Ordner",
            {
                let mut b = gut.clone();
                b["cwd"] = "/etc".into();
                b
            },
            "cwd",
        ),
        (
            "unbekannte Klasse",
            {
                let mut b = gut.clone();
                b["class"] = "geheim".into();
                b
            },
            "class",
        ),
        (
            "Zugriff",
            {
                let mut b = gut.clone();
                b["access"] = "read".into();
                b
            },
            "access",
        ),
        (
            "Reviewer nicht unabhaengig",
            {
                let mut b = gut.clone();
                b["roles"]["review"] =
                    serde_json::json!({"backend": "deepseek", "model": "deepseek-flash"});
                b
            },
            "independent",
        ),
        (
            "Backend nicht in der Klasse",
            {
                let mut b = gut.clone();
                b["class"] = "local".into();
                b
            },
            "roles",
        ),
        (
            "Effort ohne Unterstuetzung",
            {
                let mut b = gut.clone();
                b["roles"]["plan"]["effort"] = "high".into();
                b
            },
            "effort",
        ),
        (
            "Effort unbekannt",
            {
                let mut b = gut.clone();
                b["roles"]["plan"]["effort"] = "enorm".into();
                b
            },
            "effort",
        ),
        (
            "Pruefbefehl leer",
            {
                let mut b = gut.clone();
                b["checks"] = serde_json::json!([[]]);
                b
            },
            "checks",
        ),
        (
            "Pruefbefehl mit Bindestrich",
            {
                let mut b = gut.clone();
                b["checks"] = serde_json::json!([["-x"]]);
                b
            },
            "checks",
        ),
        (
            "Reparaturen",
            {
                let mut b = gut.clone();
                b["max_repairs"] = 2.into();
                b
            },
            "max_repairs",
        ),
        (
            "Budget",
            {
                let mut b = gut.clone();
                b["budget_usd"] = "viel".into();
                b
            },
            "budget_usd",
        ),
        (
            "Schritte",
            {
                let mut b = gut.clone();
                b["max_steps"] = 0.into();
                b
            },
            "max_steps",
        ),
        (
            "Zeit",
            {
                let mut b = gut.clone();
                b["timeout"] = 0.into();
                b
            },
            "timeout",
        ),
        (
            "unbekanntes Feld",
            {
                let mut b = gut.clone();
                b["zusatz"] = 1.into();
                b
            },
            "body",
        ),
    ];
    for (name, body, enthaelt) in faelle {
        let antwort = post_json(&server, &cookie, "/api/chains", body);
        assert_eq!(antwort.status().as_u16(), 400, "{name}");
        let fehler = json_antwort(antwort)["error"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        assert!(fehler.starts_with("Invalid input"), "{name}: {fehler}");
        assert!(fehler.contains(enthaelt), "{name}: {fehler}");
    }
    // Nichts wurde gestartet.
    assert_eq!(laeufe_anzahl(&server, &cookie), 0);
    // CSRF: ohne Origin und ohne X-Kalnor kein Start.
    assert_eq!(
        post_json_ohne_origin(&server, &cookie, "/api/chains")
            .status()
            .as_u16(),
        403
    );
    assert_eq!(
        post_json_origin(
            &server,
            &cookie,
            "/api/chains/run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/cancel",
            "http://boese.example"
        )
        .status()
        .as_u16(),
        403
    );
    // Ohne Anmeldung 401.
    let roh = agent()
        .get(server.pfad_url("/api/chains").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .call()
        .expect("GET");
    assert_eq!(roh.status().as_u16(), 401);
    // Ungueltige und unbekannte IDs.
    assert_eq!(
        get_cookie(&server, &cookie, "/api/chains/kaputt")
            .status()
            .as_u16(),
        400
    );
    assert_eq!(
        get_cookie(
            &server,
            &cookie,
            "/api/chains/run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        )
        .status()
        .as_u16(),
        404
    );
    assert_eq!(
        post_json(
            &server,
            &cookie,
            "/api/chains/run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/cancel",
            serde_json::json!({})
        )
        .status()
        .as_u16(),
        404
    );
    server.stoppen();
}

#[test]
fn ketten_start_auf_reserviertem_ordner_ist_409_chain_reserved() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let kette = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let ordner = fs::canonicalize(&cwd).expect("cwd");
    let r = kalnor::kette::reservierung::Reservierung::fuer_diesen_prozess(kette, 1)
        .expect("Reservierung");
    kalnor::kette::reservierung::reservieren(&daten, &ordner, &r).expect("reservieren");
    let antwort = post_json(
        &server,
        &cookie,
        "/api/chains",
        kette_body(&cwd, "Lege src/neu.rs an."),
    );
    assert_eq!(antwort.status().as_u16(), 409);
    let wert = json_antwort(antwort);
    assert_eq!(wert["reason"], "chain_reserved");
    assert_eq!(wert["chain_run_id"], kette);
    assert!(wert["error"].as_str().unwrap_or("").contains("chain"));
    // Auch ein Schreiblauf wird abgelehnt (bestehendes Verhalten), ein Lauf nur lesend nicht geprueft.
    server.stoppen();
}

/// Das Test-Startprogramm ersetzt `kalnor chain run`: schreibt die Argumente
/// und antwortet wie die CLI.
fn fake_start(ordner: &Path, skript: &str) -> PathBuf {
    let pfad = ordner.join("fake-kalnor");
    skript_schreiben(&pfad, skript);
    pfad
}

#[test]
fn ketten_start_reicht_die_validierten_argumente_an_chain_run_weiter() {
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    let args = verzeichnis.path().join("args.txt");
    let bin = fake_start(
        verzeichnis.path(),
        &format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > {}\necho 'run: run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' >&2\nsleep 1\n",
            args.display()
        ),
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", bin.to_str().expect("Pfad")),
            ("DEEPSEEK_API_KEY", "testschluessel"),
        ],
    );
    let cookie = anmelden(&server);
    let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
    body["budget_usd"] = "2.5".into();
    body["max_repairs"] = 0.into();
    body["access"] = "exec".into();
    body["roles"]["plan"]["effort"] = serde_json::Value::Null;
    let antwort = post_json(&server, &cookie, "/api/chains", body);
    assert_eq!(antwort.status().as_u16(), 202, "Start");
    assert_eq!(
        json_antwort(antwort)["run_id"],
        "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    );
    let zeilen = argumente_zeilen(&args);
    assert_eq!(&zeilen[..2], ["chain", "run"]);
    assert!(zeilen_enthalten_paar(&zeilen, "--route", "fixed"));
    assert!(zeilen_enthalten_paar(&zeilen, "--class", "external"));
    assert!(zeilen_enthalten_paar(&zeilen, "--access", "exec"));
    assert!(zeilen_enthalten_paar(&zeilen, "--max-repairs", "0"));
    assert!(zeilen_enthalten_paar(&zeilen, "--budget-usd", "2.5"));
    assert!(zeilen_enthalten_paar(
        &zeilen,
        "--plan",
        "deepseek:deepseek-flash"
    ));
    assert!(zeilen_enthalten_paar(
        &zeilen,
        "--review",
        "deepseek:deepseek-pro"
    ));
    assert!(zeilen_enthalten_paar(
        &zeilen,
        "--check-json",
        r#"["test","-f","src/neu.rs"]"#
    ));
    // Der Auftrag steht nach `--`, nie als Option.
    let n = zeilen.len();
    assert_eq!(zeilen[n - 2], "--");
    assert_eq!(zeilen[n - 1], "Lege src/neu.rs an.");
    // Audit: Start mit Backend chain, ohne Auftragstext.
    let audit = warte_auf_audit(&daten, "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    assert!(audit.contains("\"backend\":\"chain\""), "{audit}");
    assert!(!audit.contains("src/neu.rs an"), "Auftrag im Audit");
    // Auch das Kind einer Kette gibt seinen Platz im Laufzaehler frei und meldet das.
    warte_auf_kind_ende(&daten, "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    server.stoppen();
}

#[test]
fn ketten_start_nimmt_route_an_wie_die_cli() {
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    let args = verzeichnis.path().join("args.txt");
    let bin = fake_start(
        verzeichnis.path(),
        &format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > {}\necho 'run: run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' >&2\nsleep 1\n",
            args.display()
        ),
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", bin.to_str().expect("Pfad"))],
    );
    let cookie = anmelden(&server);
    // Ohne `route` gilt der Standard auto (wie die CLI), mit `fixed` und `auto` steht die Wahl
    // ausdruecklich im Befehl: `--route` ist immer da.
    for (route, erwartet) in [
        (None, "auto"),
        (Some("fixed"), "fixed"),
        (Some("auto"), "auto"),
    ] {
        let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
        body.as_object_mut().unwrap().remove("route");
        if let Some(r) = route {
            body["route"] = r.into();
        }
        let antwort = post_json(&server, &cookie, "/api/chains", body);
        assert_eq!(antwort.status().as_u16(), 202, "{route:?}");
        assert!(
            zeilen_enthalten_paar(&argumente_zeilen(&args), "--route", erwartet),
            "{route:?}: {:?}",
            argumente_zeilen(&args)
        );
        std::thread::sleep(std::time::Duration::from_millis(1200));
    }
    // Modus auto mit gleichem Backend und Modell fuer Umsetzer und Reviewer: nur die festen
    // Rollen werden hier geprueft, die Paarung prueft der Router beim Start der Kette.
    let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
    body["route"] = "auto".into();
    body["roles"]["review"] = serde_json::json!({"backend": "deepseek", "model": "deepseek-flash"});
    let antwort = post_json(&server, &cookie, "/api/chains", body.clone());
    assert_eq!(antwort.status().as_u16(), 202, "auto");
    std::thread::sleep(std::time::Duration::from_millis(1200));
    // Dieselben Rollen im Modus fixed: nicht unabhaengig (400 wie die CLI).
    body["route"] = "fixed".into();
    let antwort = post_json(&server, &cookie, "/api/chains", body);
    assert_eq!(antwort.status().as_u16(), 400);
    // Ungueltige Werte und eine fuer die Klasse unzulaessige Rolle im Modus auto sind Bedienfehler
    // (codex mit exec ist dagegen seit der Vereinheitlichung erlaubt).
    let mut falsch = kette_body(&cwd, "Lege src/neu.rs an.");
    falsch["route"] = "router".into();
    let antwort = post_json(&server, &cookie, "/api/chains", falsch);
    assert_eq!(antwort.status().as_u16(), 400);
    assert!(
        json_antwort(antwort)["error"]
            .as_str()
            .unwrap_or("")
            .contains("route")
    );
    let mut ungueltige_klasse = kette_body(&cwd, "Lege src/neu.rs an.");
    ungueltige_klasse["route"] = "auto".into();
    ungueltige_klasse["class"] = "subscription".into();
    ungueltige_klasse["access"] = "exec".into();
    ungueltige_klasse["roles"] =
        serde_json::json!({"implement": {"backend": "deepseek", "model": "deepseek-v4-pro"}});
    let antwort = post_json(&server, &cookie, "/api/chains", ungueltige_klasse);
    assert_eq!(antwort.status().as_u16(), 400);
    assert!(
        json_antwort(antwort)["error"]
            .as_str()
            .unwrap_or("")
            .contains("subscription")
    );
    server.stoppen();
}

#[test]
fn ketten_start_nimmt_die_router_felder_an_und_prueft_sie_wie_die_cli() {
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    let args = verzeichnis.path().join("args.txt");
    let bin = fake_start(
        verzeichnis.path(),
        &format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > {}\necho 'run: run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' >&2\nsleep 1\n",
            args.display()
        ),
    );
    // Server und CLI-Kind laufen isoliert: eigener Konfigurationsordner (kein Router-Override
    // der Entwicklermaschine, Stufennamen der eingebetteten Politik), eigener Datenordner und
    // der Testhaken statt der Kontingentabfrage (kein Netz, kein Schreiben ins echte Ledger).
    let konfig = verzeichnis.path().join("konfig");
    let konfig_text = konfig.to_str().expect("Pfad");
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", bin.to_str().expect("Pfad")),
            ("KALNOR_CONFIG", konfig_text),
            ("KALNOR_CHAIN_TEST_QUOTA", "{}"),
        ],
    );
    let cookie = anmelden(&server);
    // Gueltig, auch ohne `route` (Standard auto); `max_tier` als Name oder Nummer.
    for (stufe, erwartet) in [
        (serde_json::json!("standard"), "standard"),
        (serde_json::json!(2), "2"),
    ] {
        let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
        body.as_object_mut().unwrap().remove("route");
        body["max_tier"] = stufe;
        body["allow_escalation"] = serde_json::json!(["claude-fable-5-1", "codex:gpt-6.1-sol"]);
        body["budget_equiv_usd"] = "2.5".into();
        let antwort = post_json(&server, &cookie, "/api/chains", body);
        assert_eq!(antwort.status().as_u16(), 202, "{erwartet}");
        let zeilen = argumente_zeilen(&args);
        assert!(zeilen_enthalten_paar(&zeilen, "--route", "auto"));
        assert!(zeilen_enthalten_paar(&zeilen, "--max-tier", erwartet));
        assert!(zeilen_enthalten_paar(
            &zeilen,
            "--allow-escalation",
            "claude-fable-5-1,codex:gpt-6.1-sol"
        ));
        assert!(zeilen_enthalten_paar(&zeilen, "--budget-equiv-usd", "2.5"));
        std::thread::sleep(std::time::Duration::from_millis(1200));
    }
    // Leere Angaben gelten als nicht gesetzt: der Befehl bleibt ohne die Flags.
    let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
    body.as_object_mut().unwrap().remove("route");
    body["max_tier"] = "".into();
    body["allow_escalation"] = serde_json::json!([]);
    body["budget_equiv_usd"] = serde_json::Value::Null;
    assert_eq!(
        post_json(&server, &cookie, "/api/chains", body)
            .status()
            .as_u16(),
        202
    );
    let zeilen = argumente_zeilen(&args);
    for flag in ["--max-tier", "--allow-escalation", "--budget-equiv-usd"] {
        assert!(!zeilen.iter().any(|z| z == flag), "{flag}");
    }
    std::thread::sleep(std::time::Duration::from_millis(1200));
    // Mit fixed sind die Flags ein Bedienfehler (400), wie in der CLI.
    for (feld, wert) in [
        ("max_tier", serde_json::json!("light")),
        ("allow_escalation", serde_json::json!(["claude-fable-5-1"])),
        ("budget_equiv_usd", serde_json::json!("1")),
    ] {
        let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
        body[feld] = wert;
        let antwort = post_json(&server, &cookie, "/api/chains", body);
        assert_eq!(antwort.status().as_u16(), 400, "{feld}");
        let text = json_antwort(antwort)["error"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        assert!(
            text.starts_with(&format!("Invalid input: {feld}: "))
                && text.contains("only valid with --route auto"),
            "{text}"
        );
    }
    // Ungueltige Werte: dieselbe Meldung wie die CLI (hinter dem Praefix), 400 vs. Exit 2.
    let cli_meldung = |flags: &[&str]| -> String {
        let aus = gemeinsam::kalnor_befehl()
            .env("KALNOR_DATA", &daten)
            .env("HOME", &home)
            .env("KALNOR_CONFIG", &konfig)
            .env("KALNOR_CHAIN_TEST_QUOTA", "{}")
            .args(["chain", "run", "--cwd"])
            .arg(&cwd)
            .args(flags)
            .args(["--", "A"])
            .output()
            .expect("kalnor");
        assert_eq!(aus.status.code(), Some(2), "{flags:?}");
        String::from_utf8_lossy(&aus.stderr)
            .trim()
            .trim_start_matches("chain run: ")
            .to_owned()
    };
    for (feld, wert, flags) in [
        (
            "max_tier",
            serde_json::json!("gibts-nicht"),
            vec!["--max-tier", "gibts-nicht"],
        ),
        ("max_tier", serde_json::json!(9), vec!["--max-tier", "9"]),
        (
            "allow_escalation",
            serde_json::json!(["gibts-nicht"]),
            vec!["--allow-escalation", "gibts-nicht"],
        ),
        (
            "allow_escalation",
            serde_json::json!(["claude-opus-5-5@high"]),
            vec!["--allow-escalation", "claude-opus-5-5@high"],
        ),
        (
            "allow_escalation",
            serde_json::json!(["claude:gpt-6.1-sol"]),
            vec!["--allow-escalation", "claude:gpt-6.1-sol"],
        ),
        (
            "budget_equiv_usd",
            serde_json::json!("abc"),
            vec!["--budget-equiv-usd", "abc"],
        ),
    ] {
        let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
        body["route"] = "auto".into();
        body[feld] = wert;
        let antwort = post_json(&server, &cookie, "/api/chains", body);
        assert_eq!(antwort.status().as_u16(), 400, "{feld}");
        let web = json_antwort(antwort)["error"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let cli = cli_meldung(&flags);
        // CLI: `--flag: Text`; Web: `Invalid input: feld: Text`.
        let text_cli = cli.split_once(": ").map_or(cli.as_str(), |(_, t)| t);
        assert!(
            web.starts_with(&format!("Invalid input: {feld}: ")) && web.ends_with(text_cli),
            "{feld}: web {web:?} cli {cli:?}"
        );
    }
    // Falsche Typen sind ein ungueltiger Body.
    for (feld, wert) in [
        ("max_tier", serde_json::json!(true)),
        ("max_tier", serde_json::json!(-1)),
        ("allow_escalation", serde_json::json!("claude-fable-5-1")),
        ("budget_equiv_usd", serde_json::json!(true)),
    ] {
        let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
        body["route"] = "auto".into();
        body[feld] = wert;
        let antwort = post_json(&server, &cookie, "/api/chains", body);
        assert_eq!(antwort.status().as_u16(), 400, "{feld}");
    }
    server.stoppen();
}

#[test]
fn ketten_start_uebersetzt_exit_codes_des_kindes_in_antworten() {
    for (code, status, grund, enthaelt) in [
        (5, 409, "chain_reserved", ""),
        (2, 400, "", "Invalid input"),
        (1, 500, "", "Start fehlgeschlagen"),
    ] {
        let (verzeichnis, daten, cwd, home) = neues_umfeld();
        let bin = fake_start(
            verzeichnis.path(),
            &format!(
                "#!/bin/sh\necho 'chain run: Der Arbeitsordner ist von der Kette X reserviert' >&2\nexit {code}\n"
            ),
        );
        let mut server = server_starten(
            &daten,
            &home,
            &[
                ("KALNOR_WEB_TEST_START_BIN", bin.to_str().expect("Pfad")),
                ("DEEPSEEK_API_KEY", "testschluessel"),
            ],
        );
        let cookie = anmelden(&server);
        let antwort = post_json(
            &server,
            &cookie,
            "/api/chains",
            kette_body(&cwd, "Lege src/neu.rs an."),
        );
        assert_eq!(antwort.status().as_u16(), status, "Exit {code}");
        let wert = json_antwort(antwort);
        if !grund.is_empty() {
            assert_eq!(wert["reason"], grund);
        }
        assert!(
            wert["error"].as_str().unwrap_or("").contains(enthaelt),
            "{wert}"
        );
        server.stoppen();
    }
}

/// `folder_reserved` meldet nur einen Rest. Zwischen `run_finished` und der Freigabe haelt
/// der noch lebende Supervisor die Reservierung (Pause `finish.after`); die Antwort meldet
/// dort schon den Endzustand, aber keinen Rest, dafuer `folder_release_pending`. Stirbt der
/// Supervisor an dieser Stelle, bleibt die Reservierung stehen, und erst dann meldet die
/// Antwort `true` (und keine ausstehende Freigabe mehr).
#[test]
fn kette_meldet_reservierung_erst_nach_totem_supervisor_als_rest() {
    if !ketten_umgebung_ok() {
        return;
    }
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    fs::create_dir_all(cwd.join("src")).expect("src");
    fs::write(cwd.join("README.md"), "readme\n").expect("README");
    let pause = verzeichnis.path().join("pause");
    fs::create_dir_all(&pause).expect("Pausenordner");
    let anbieter = fake_anbieter(&kette_skript(0), &verzeichnis.path().join("fake"));
    let mut server = ketten_server_mit(
        &daten,
        &home,
        &anbieter,
        &[
            ("KALNOR_CHAIN_TEST_PAUSE", "finish.after"),
            ("KALNOR_CHAIN_TEST_PAUSE_DIR", pause.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/chains",
        kette_body(&cwd, "Lege src/neu.rs an."),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let id = json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    let ende = Instant::now() + Duration::from_secs(120);
    while !pause.join("finish.after.reached").exists() {
        assert!(
            Instant::now() < ende,
            "Kette {id} erreichte finish.after nicht"
        );
        thread::sleep(Duration::from_millis(50));
    }
    let pfad = format!("/api/chains/{id}");
    let status = json_antwort(get_cookie(&server, &cookie, &pfad));
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["folder_reserved"], false, "{status}");
    // Die Antwort meldet den Zwischenzustand ausdruecklich; die Oberflaeche fragt deshalb weiter.
    assert_eq!(status["folder_release_pending"], true, "{status}");

    let owner =
        fs::read_to_string(daten.join("chains").join(&id).join("owner")).expect("Owner-Datei");
    let pid: i32 = owner
        .lines()
        .nth(1)
        .and_then(|zeile| zeile.split_whitespace().next())
        .and_then(|pid| pid.parse().ok())
        .expect("Supervisor-PID");
    kill_process(Pid::from_raw(pid).expect("PID"), Signal::KILL).expect("SIGKILL");
    warte_auf_kind_ende(&daten, &id);
    let status = json_antwort(get_cookie(&server, &cookie, &pfad));
    assert_eq!(status["folder_reserved"], true, "{status}");
    assert_eq!(status["folder_release_pending"], false, "{status}");
    server.stoppen();
}

#[test]
fn kette_laeuft_ueber_die_arbeitsflaeche_bis_zur_bereitschaft() {
    if !ketten_umgebung_ok() {
        return;
    }
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::create_dir_all(cwd.join("src")).expect("src");
    fs::write(cwd.join("README.md"), "readme\n").expect("README");
    let anbieter = fake_anbieter(&kette_skript(0), &verzeichnis.path().join("fake"));
    let mut server = ketten_server(&daten, &home, &anbieter);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/chains",
        kette_body(&cwd, "Lege src/neu.rs an."),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let id = json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    let status = warte_auf_kette(&server, &cookie, &id);
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["verdict"], "pass");
    assert_eq!(status["steps"].as_array().expect("Schritte").len(), 4);
    assert_eq!(status["plan"]["document"]["tickets"][0]["id"], "T1");
    assert_eq!(
        status["reviews"][0]["criteria"][0]["criterion"],
        "src/neu.rs existiert"
    );
    assert_eq!(status["checks"][0]["green"], true);
    assert_eq!(status["checks"][0]["index"], 1);
    assert_eq!(status["checks"][0]["output_available"], true);
    assert_eq!(status["cancel_requested"], false);
    assert_eq!(status["folder_reserved"], false);
    assert!(
        status["cwd_display"]
            .as_str()
            .unwrap_or("")
            .starts_with('~')
    );
    // Kosten: DeepSeek ist ein API-Lauf, kein Abo.
    assert_eq!(status["steps"][0]["cost"]["billing"], "api");
    assert!(status["cost"]["known_micro_usd"].as_u64().is_some());
    // Pruefausgabe als Ergebnisdatei.
    let ausgabe = get_cookie(
        &server,
        &cookie,
        &format!("/api/chains/{id}/checks/1/1/output"),
    );
    assert_eq!(ausgabe.status().as_u16(), 200);
    assert!(antwort_kopf(&ausgabe, "content-type").starts_with("text/plain"));
    assert!(antwort_kopf(&ausgabe, "content-disposition").starts_with("attachment"));
    let nein = get_cookie(
        &server,
        &cookie,
        &format!("/api/chains/{id}/checks/9/9/output"),
    );
    assert_eq!(nein.status().as_u16(), 404);
    // Liste.
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/chains"));
    assert_eq!(liste["chains"][0]["run_id"], id.as_str());
    assert_eq!(liste["chains"][0]["verdict"], "pass");
    // Laufliste: Kette erkennbar, Schrittlaeufe tragen chain_id und sind keine Folgeauftraege.
    let laeufe = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let laeufe = laeufe.as_array().expect("Laeufe");
    let kette = laeufe
        .iter()
        .find(|l| l["run_id"] == id.as_str())
        .expect("Kette in der Laufliste");
    assert_eq!(kette["backend"], "chain");
    assert!(kette["chain_id"].is_null());
    let schritte: Vec<&Value> = laeufe
        .iter()
        .filter(|l| l["chain_id"] == id.as_str())
        .collect();
    assert_eq!(schritte.len(), 3, "Plan, Umsetzen, Review");
    for s in &schritte {
        assert!(s["predecessor"].is_null(), "Schrittlauf ohne predecessor");
    }
    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{id}")));
    assert_eq!(detail["conversation"], serde_json::json!([id]));
    // Aenderungen ueber die Ketten-run_id; Uebernehmen legt die Datei im echten Ordner an.
    assert!(!cwd.join("src/neu.rs").exists());
    let aend = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{id}/changes"),
    ));
    assert!(aend["working_copy"].as_bool().unwrap_or(false), "{aend}");
    // Abbruch einer beendeten Kette ist unschaedlich.
    let ab = post_json(
        &server,
        &cookie,
        &format!("/api/chains/{id}/cancel"),
        serde_json::json!({}),
    );
    assert_eq!(ab.status().as_u16(), 200);
    // Zweite Kette im selben Ordner startet wieder (Reservierung frei).
    server.stoppen();
}

/// `kalnor ... --json` gegen denselben Datenordner wie der Server (nur lesende Befehle).
fn cli_json(daten: &Path, home: &Path, argumente: &[&str]) -> Value {
    let aus = gemeinsam::kalnor_befehl()
        .args(argumente)
        .env("KALNOR_DATA", daten)
        .env("HOME", home)
        .env(
            "KALNOR_CONFIG",
            std::path::Path::new(home).join(".config/kalnor"),
        )
        .output()
        .expect("kalnor starten");
    assert!(
        aus.status.success(),
        "{argumente:?}: {}",
        String::from_utf8_lossy(&aus.stderr)
    );
    serde_json::from_slice(&aus.stdout).expect("CLI-JSON")
}

fn kette_starten(server: &Server, cookie: &str, cwd: &Path) -> String {
    let antwort = post_json(
        server,
        cookie,
        "/api/chains",
        kette_body(cwd, "Lege src/neu.rs an."),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned()
}

#[test]
fn kettenbericht_und_uebernahme_im_web_gleichen_der_cli() {
    if !ketten_umgebung_ok() {
        return;
    }
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    let cwd2 = home.join("cwd2");
    for ordner in [&cwd, &cwd2] {
        fs::create_dir_all(ordner.join("src")).expect("src");
        fs::write(ordner.join("README.md"), "readme\n").expect("README");
    }
    let skript: Vec<Value> = [kette_skript(0), kette_skript(0)].concat();
    let anbieter = fake_anbieter(&skript, &verzeichnis.path().join("fake"));
    let mut server = ketten_server(&daten, &home, &anbieter);
    let cookie = anmelden(&server);
    let uebernommen = kette_starten(&server, &cookie, &cwd);
    let status = warte_auf_kette(&server, &cookie, &uebernommen);
    assert_eq!(status["verdict"], "pass", "{status}");
    assert_eq!(status["disposition"], "open");
    let verworfen = kette_starten(&server, &cookie, &cwd2);
    let status = warte_auf_kette(&server, &cookie, &verworfen);
    assert_eq!(status["verdict"], "pass", "{status}");
    assert_eq!(status["disposition"], "open");

    // Uebernehmen (Kette 1) und Verwerfen (Kette 2) ueber die Ketten-run_id.
    let aend = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{uebernommen}/changes"),
    ));
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{uebernommen}/changes/apply"),
        serde_json::json!({"state_hash": aend["state_hash"]}),
    );
    assert_eq!(antwort.status().as_u16(), 200);
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{verworfen}/changes/discard"),
        serde_json::json!({}),
    );
    assert_eq!(antwort.status().as_u16(), 200);

    // Der Web-Status traegt dieselbe Disposition wie `chain status --json`.
    for (id, erwartet) in [(&uebernommen, "applied"), (&verworfen, "discarded")] {
        let web = kette_status(&server, &cookie, id);
        assert_eq!(web["disposition"], erwartet, "{web}");
        let cli = cli_json(&daten, &home, &["chain", "status", id, "--json"]);
        assert_eq!(cli["disposition"], erwartet);
    }
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/chains"));
    for (id, erwartet) in [(&uebernommen, "applied"), (&verworfen, "discarded")] {
        let zeile = liste["chains"]
            .as_array()
            .expect("Ketten")
            .iter()
            .find(|z| z["run_id"] == id.as_str())
            .expect("Zeile");
        assert_eq!(zeile["disposition"], erwartet);
        assert_eq!(zeile["verdict"], "pass");
    }

    // Bericht einer Kette: gleiches JSON wie `chain report RUN --json`.
    for id in [&uebernommen, &verworfen] {
        let antwort = get_cookie(&server, &cookie, &format!("/api/chains/{id}/report"));
        assert_eq!(antwort.status().as_u16(), 200);
        assert_eq!(antwort_kopf(&antwort, "x-content-type-options"), "nosniff");
        assert_eq!(antwort_kopf(&antwort, "cache-control"), "no-store");
        let web = json_antwort(antwort);
        let cli = cli_json(&daten, &home, &["chain", "report", id, "--json"]);
        assert_eq!(web, cli, "Bericht von {id}");
        let kette = &web["chains"][0];
        assert_eq!(kette["run_id"], id.as_str());
        assert!(web["by"].is_null());
        assert_eq!(
            kette["disposition"],
            if id == &uebernommen {
                "applied"
            } else {
                "discarded"
            }
        );
        let schritte = kette["steps"].as_array().expect("Schritte");
        assert_eq!(schritte.len(), 4);
        let plan = schritte.iter().find(|s| s["step"] == "plan").expect("plan");
        assert_eq!(plan["requests_kind"], "request");
        assert!(plan["requests"].as_u64().is_some_and(|n| n > 0));
        assert_eq!(plan["cost_basis"], "computed");
        // Host-Schritt: keine Modellwerte, nie 0 statt unbekannt.
        let check = schritte
            .iter()
            .find(|s| s["step"] == "check")
            .expect("check");
        assert!(check["requests"].is_null());
        assert!(check["cost_micro_usd"].is_null());
        // Datenschutz: der Auftrag steht hoechstens gekuerzt im Bericht.
        assert!(kette["task"].as_str().expect("Auftrag").len() <= 103);
    }
    // by=role fuer eine Kette.
    let web = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/chains/{uebernommen}/report?by=role"),
    ));
    let cli = cli_json(
        &daten,
        &home,
        &["chain", "report", &uebernommen, "--json", "--by", "role"],
    );
    assert_eq!(web, cli);
    assert_eq!(web["by"], "role");

    // Aggregat ohne RUN: gleiche Voreinstellungen und Filter wie die CLI.
    let faelle: [(&str, Vec<&str>); 6] = [
        ("", vec![]),
        ("?by=role", vec!["--by", "role"]),
        ("?by=model", vec!["--by", "model"]),
        ("?by=verdict", vec!["--by", "verdict"]),
        ("?last=1&by=role", vec!["--last", "1", "--by", "role"]),
        (
            "?since=2020-01-01&by=model",
            vec!["--since", "2020-01-01", "--by", "model"],
        ),
    ];
    for (query, args) in faelle {
        let web = json_antwort(get_cookie(
            &server,
            &cookie,
            &format!("/api/chains/report{query}"),
        ));
        let mut cli_args = vec!["chain", "report", "--json"];
        cli_args.extend(args);
        let cli = cli_json(&daten, &home, &cli_args);
        assert_eq!(web, cli, "Aggregat {query}");
    }
    let alle = json_antwort(get_cookie(&server, &cookie, "/api/chains/report?by=role"));
    assert_eq!(alle["chains"].as_array().expect("Ketten").len(), 2);
    assert_eq!(alle["totals"]["n_chains"], 2);
    let rollen: Vec<&str> = alle["groups"]
        .as_array()
        .expect("Gruppen")
        .iter()
        .filter_map(|g| g["key"].as_str())
        .collect();
    for rolle in ["plan", "implement", "check", "review"] {
        assert!(rollen.contains(&rolle), "{rolle} fehlt: {rollen:?}");
    }
    let zukunft = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/chains/report?since=2999-01-01",
    ));
    assert_eq!(zukunft["chains"], serde_json::json!([]));
    assert_eq!(zukunft["totals"]["n_chains"], 0);
    server.stoppen();
}

#[test]
fn kettenbericht_im_web_schuetzt_und_validiert_wie_die_ketten_endpunkte() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    // Ein Lauf, der keine Kette ist, im Ledger.
    let einzel = RunId::parse("run_00000000000000000000000000000031").expect("RunId");
    let speicher = ledger_direkt(&daten);
    task_submitted_anhaengen(&speicher, &einzel, "Kein Kettenlauf", None);
    drop(speicher);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let unbekannt = "run_00000000000000000000000000000099";

    // 401 ohne Anmeldung, auch fuer die statische Route.
    for pfad in [
        format!("/api/chains/{unbekannt}/report"),
        "/api/chains/report".to_owned(),
        "/api/chains/report?by=role".to_owned(),
    ] {
        let antwort = get(&server, &pfad);
        assert_eq!(antwort.status().as_u16(), 401, "{pfad}");
    }

    // `report` wird nie als Lauf-ID gelesen: 200 mit leerem Aggregat.
    let leer = get_cookie(&server, &cookie, "/api/chains/report");
    assert_eq!(leer.status().as_u16(), 200);
    assert_eq!(antwort_kopf(&leer, "x-content-type-options"), "nosniff");
    let leer = json_antwort(leer);
    assert_eq!(leer["chains"], serde_json::json!([]));
    assert_eq!(leer["totals"]["n_chains"], 0);

    // 404: unbekannter Lauf und Lauf ohne Kette; keine Pfade, keine Rohtexte.
    for id in [unbekannt, einzel.as_str()] {
        let antwort = get_cookie(&server, &cookie, &format!("/api/chains/{id}/report"));
        assert_eq!(antwort.status().as_u16(), 404, "{id}");
        assert_eq!(antwort_kopf(&antwort, "x-content-type-options"), "nosniff");
        assert_eq!(antwort_kopf(&antwort, "cache-control"), "no-store");
        assert_eq!(json_antwort(antwort)["error"], "Unknown chain");
    }

    // 400: ungueltige Lauf-ID und ungueltige Parameter.
    let schlecht = [
        "/api/chains/keinlauf/report".to_owned(),
        format!("/api/chains/{unbekannt}/report?by=farbe"),
        format!("/api/chains/{unbekannt}/report?last=3"),
        format!("/api/chains/{unbekannt}/report?since=2020-01-01"),
        "/api/chains/report?since=gestern".to_owned(),
        "/api/chains/report?since=".to_owned(),
        "/api/chains/report?last=abc".to_owned(),
        "/api/chains/report?last=-1".to_owned(),
        "/api/chains/report?last=101".to_owned(),
        "/api/chains/report?by=farbe".to_owned(),
        "/api/chains/report?by=".to_owned(),
        "/api/chains/report?cwd=/etc".to_owned(),
        "/api/chains/report?class=external".to_owned(),
    ];
    for pfad in &schlecht {
        let antwort = get_cookie(&server, &cookie, pfad);
        assert_eq!(antwort.status().as_u16(), 400, "{pfad}");
        assert_eq!(antwort_kopf(&antwort, "x-content-type-options"), "nosniff");
        let text = json_antwort(antwort)["error"]
            .as_str()
            .expect("Meldung")
            .to_owned();
        assert!(text.starts_with("Invalid input: "), "{pfad}: {text}");
        for roh in ["gestern", "farbe", "abc", "/etc", "external"] {
            assert!(
                !text.contains(roh),
                "{pfad}: Rohtext in der Meldung: {text}"
            );
        }
        assert!(!text.contains(cwd.to_str().expect("Pfad")), "{text}");
    }
    // Obergrenze und Voreinstellung: last=100 ist erlaubt.
    let ok = get_cookie(
        &server,
        &cookie,
        "/api/chains/report?last=100&since=2020-01-01T00:00:00Z",
    );
    assert_eq!(ok.status().as_u16(), 200);
    server.stoppen();
}

#[test]
fn laufende_kette_laesst_sich_abbrechen_und_sperrt_den_ordner_bis_dahin() {
    if !ketten_umgebung_ok() {
        return;
    }
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::create_dir_all(cwd.join("src")).expect("src");
    // Der Planer antwortet erst nach 60 s: genug Zeit zum Abbrechen.
    let anbieter = fake_anbieter(&kette_skript(60_000), &verzeichnis.path().join("fake"));
    let mut server = ketten_server(&daten, &home, &anbieter);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/chains",
        kette_body(&cwd, "Lege src/neu.rs an."),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let id = json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    // Warten, bis der Planer laeuft.
    let ende = Instant::now() + FRIST;
    loop {
        let s = kette_status(&server, &cookie, &id);
        if s["steps"]
            .as_array()
            .is_some_and(|l| !l.is_empty() && l[0]["state"] == "running")
        {
            break;
        }
        assert!(Instant::now() < ende, "Planer startete nicht: {s}");
        thread::sleep(Duration::from_millis(100));
    }
    // Zweite Kette auf demselben Ordner: 409 chain_reserved.
    let zweite = post_json(
        &server,
        &cookie,
        "/api/chains",
        kette_body(&cwd, "Noch ein Auftrag."),
    );
    assert_eq!(zweite.status().as_u16(), 409);
    assert_eq!(json_antwort(zweite)["reason"], "chain_reserved");
    // Abbrechen.
    let ab = post_json(
        &server,
        &cookie,
        &format!("/api/chains/{id}/cancel"),
        serde_json::json!({}),
    );
    assert_eq!(ab.status().as_u16(), 200, "Abbruch");
    let status = warte_auf_kette(&server, &cookie, &id);
    assert!(
        ["cancelled", "failed"].contains(&status["state"].as_str().unwrap_or("")),
        "{status}"
    );
    assert!(status["verdict"].is_null());
    assert_eq!(status["folder_reserved"], false);
    server.stoppen();
}

#[test]
fn ketten_oberflaeche_und_paritaet_mit_funktionen_md() {
    use clap::CommandFactory;
    let vertrag = include_str!("../../../docs/funktionen.md");
    let web_doku = include_str!("../../../docs/web.md");
    let router = include_str!("../src/web/ketten.rs");
    let js = include_str!("../src/web/app.js");
    let html = include_str!("../src/web/index.html");
    for (kennung, cli, route) in [
        ("chain.run", "kalnor chain run", "POST /api/chains"),
        (
            "chain.status",
            "kalnor chain status",
            "GET /api/chains/{run}",
        ),
        (
            "chain.cancel",
            "kalnor chain cancel",
            "POST /api/chains/{run}/cancel",
        ),
        (
            "chain.report",
            "kalnor chain report",
            "GET /api/chains/{run}/report",
        ),
        ("chain.route", "kalnor chain route", "GET /api/chains/route"),
    ] {
        let zeile = vertrag
            .lines()
            .find(|z| z.contains(&format!("`{kennung}`")))
            .unwrap_or_else(|| panic!("{kennung} fehlt in funktionen.md"));
        assert!(zeile.contains(cli), "CLI fehlt: {kennung}");
        assert!(zeile.contains(route), "Web fehlt: {kennung}");
        assert!(
            !zeile.contains("R21c"),
            "{kennung} noch als geplant markiert"
        );
    }
    let cli = kalnor::cli::Cli::command();
    let kette = cli.find_subcommand("chain").expect("chain");
    for name in ["run", "status", "cancel", "report", "route"] {
        assert!(kette.find_subcommand(name).is_some(), "chain {name} fehlt");
    }
    for pfad in [
        "/api/chains",
        "/api/chains/defaults",
        "/api/chains/{id}",
        "/api/chains/{id}/cancel",
        "/api/chains/{id}/report",
        "/api/chains/report",
        "/api/chains/route",
        "/api/chains/{id}/checks/{runde}/{index}/output",
    ] {
        assert!(
            router.contains(&format!("\"{pfad}\"")),
            "Router kennt {pfad} nicht"
        );
    }
    for stueck in [
        "/api/chains",
        "/api/chains/defaults",
        "/api/chains/route",
        "/checks/",
        "Ready to apply",
        "Ready (unverified)",
        "Issues open",
        "API-Gegenwert",
        "chain_reserved",
    ] {
        assert!(js.contains(stueck), "App nutzt {stueck} nicht");
    }
    for id in [
        "neu-modus",
        "neu-kette",
        "nk-rollen",
        "nk-checks",
        "nk-repair",
        "nk-budget",
        "nk-zugriff",
        "k-ansicht",
        "k-urteil",
        "k-leiste",
        "k-schritte",
        "k-auswertung",
        "k-auswertung-koerper",
        "nk-router",
        "nk-router-laden",
        "nk-router-meldung",
        "nk-router-koerper",
        "verbrauch-quelle",
        "verbrauch-ketten",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "index.html ohne {id}"
        );
    }
    assert!(web_doku.contains("POST /api/chains"));
    assert!(web_doku.contains("GET /api/chains/{run}"));
    assert!(web_doku.contains("POST /api/chains/{run}/cancel"));
    assert!(web_doku.contains("GET /api/chains/{run}/report"));
    assert!(web_doku.contains("GET /api/chains/report"));
    assert!(web_doku.contains("GET /api/chains/route"));
    assert!(
        !vertrag
            .lines()
            .any(|z| z.contains("`chain.report`") && z.contains("Web folgt")),
        "chain.report noch als geplant markiert"
    );
}

#[test]
fn router_vorschau_ist_nur_lesend_setzt_texte_nur_als_text_und_kennt_alle_filtercodes() {
    let js = include_str!("../src/web/app.js");
    let code = js
        .split("/* ---------- R23 P3: Router-Vorschau")
        .nth(1)
        .and_then(|t| t.split("/* ---------- R23: Verbrauch, Quelle").next())
        .expect("Code der Router-Vorschau");
    // Nur eine lesende Anfrage an die Route, mit Ordner und Klasse des Dialogs und (im
    // Router-Modus) den Angaben des Dialogs: dieselben Namen wie die Flags von `chain route`.
    assert!(code.contains("/api/chains/route?"));
    assert!(code.contains("class=") && code.contains("cwd="));
    for parameter in [
        "_effort=",
        "access=",
        "max_tier=",
        "allow_escalation=",
        "budget_usd=",
        "budget_equiv_usd=",
    ] {
        assert!(
            code.contains(parameter),
            "Parameter {parameter} fehlt in der Vorschau"
        );
    }
    assert!(!code.contains("post(") && !code.contains("method:"));
    // Texte aus der Antwort (IDs aus der Politik) nur ueber textContent.
    assert!(code.contains("textContent"));
    for verboten in [
        "innerHTML",
        "insertAdjacentHTML",
        "outerHTML",
        "setAttribute",
        "document.write",
        "style=",
    ] {
        assert!(
            !code.contains(verboten),
            "Router-Vorschau enthaelt {verboten}"
        );
    }
    // Jeder Filtercode und Blockgrund der Spec hat einen deutschen Text (Gegenstueck:
    // `router_kontext::tests::jeder_filtercode_der_spec_hat_einen_deutschen_text`).
    for code_name in [
        "not_target_tier",
        "not_previous",
        "needs_allow_escalation",
        "not_auto",
        "above_max_tier",
        "class_not_allowed",
        "codex_exec",
        "effort_unsupported",
        "same_backend_as_builder",
        "below_builder_tier",
        "pinned_reviewer_conflict",
        "no_price",
        "quota_exhausted",
        "quota_empty",
        "quota_low",
        "no_reviewer",
        "over_budget_usd",
        "over_budget_equiv",
        "no_reviewer_in_budget",
        "no_candidate",
        "top_tier",
        "unknown_cost_usd",
        "unknown_cost_equiv",
        "previous_not_in_ladder",
    ] {
        assert!(
            code.contains(&format!("{code_name}: \""))
                || code.contains(&format!("{code_name}: tr(\"")),
            "Text fuer {code_name} fehlt in der Router-Vorschau"
        );
    }
    // Der Knopf ist der einzige Ausloeser: kein Laden beim Oeffnen oder bei jeder Eingabe.
    assert!(js.contains("$(\"nk-router-laden\").addEventListener(\"click\", routerVorschauLaden)"));
    assert_eq!(
        js.matches("routerVorschauLaden(").count(),
        1,
        "nur die Definition, kein weiterer Aufruf"
    );
    let html = include_str!("../src/web/index.html");
    assert!(html.contains("Router preview") && html.contains("Load preview"));
    assert!(html.contains("The preview starts nothing and does not change the run"));
}

/// R23 P5: Der Dialog „Neuer Lauf“ kennt die Wahl „Rollen: Router / Fest“ samt Obergrenze,
/// Freigaben und Gegenwert-Budget und schickt sie mit `route`, `max_tier`, `allow_escalation` und
/// `budget_equiv_usd` an `POST /api/chains`; die Schrittleiste kennzeichnet eskalierte Schritte.
/// Alle Texte aus Status und Antworten gehen nur ueber textContent.
#[test]
fn dialog_kennt_router_wahl_und_schrittleiste_zeigt_eskaliert_nur_als_text() {
    let html = include_str!("../src/web/index.html");
    for id in [
        "nk-route",
        "nk-route-info",
        "nk-router-grenzen",
        "nk-max-tier",
        "nk-allow",
        "nk-budget-equiv",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "{id} fehlt im Dialog"
        );
    }
    assert!(html.contains("data-route=\"auto\"") && html.contains("data-route=\"fixed\""));
    assert!(
        html.contains("data-fehler=\"max_tier\"") && html.contains("data-fehler=\"budget_equiv\"")
    );
    let js = include_str!("../src/web/app.js");
    let senden = js
        .split("async function sendeNeuKette")
        .nth(1)
        .and_then(|t| t.split("/* ---------- Laufliste").next())
        .expect("sendeNeuKette");
    for stueck in [
        "route: K.route",
        "body.max_tier",
        "body.allow_escalation",
        "body.budget_equiv_usd",
    ] {
        assert!(senden.contains(stueck), "sendeNeuKette ohne {stueck}");
    }
    // Die Router-Angaben gehen nur im Router-Modus mit.
    assert!(senden.contains("if (auto) {"));
    // Fehler der Server-Pruefung stehen am Feld.
    for feld in ["max_tier", "allow_escalation", "budget_equiv_usd"] {
        assert!(
            js.contains(&format!("{feld}: ")),
            "Fehlerzuordnung fuer {feld}"
        );
    }
    // Die Schrittleiste: Kennzeichen „eskaliert“ mit Grund und Ausloeser, nur als Text.
    let eskalation = js
        .split("/* ---------- R23 P5: Eskalation in der Schrittleiste")
        .nth(1)
        .and_then(|t| t.split("/* ---------- Ende Eskalation ----------").next())
        .expect("Code der Eskalation");
    for stueck in [
        "eskaliert",
        "Eskaliert von",
        "Grund: ",
        "Trigger: ",
        "Quality gate failed",
        "Check failed",
    ] {
        assert!(eskalation.contains(stueck), "Eskalation ohne {stueck}");
    }
    let leiste = js
        .split("function renderKetteLeiste")
        .nth(1)
        .and_then(|t| t.split("function ketteSchrittKopf").next())
        .expect("renderKetteLeiste");
    assert!(leiste.contains("k-chip-marke") && leiste.contains("x.marke"));
    for verboten in [
        "innerHTML",
        "insertAdjacentHTML",
        "outerHTML",
        "setAttribute",
        "document.write",
        "style=",
    ] {
        assert!(
            !eskalation.contains(verboten)
                && !leiste.contains(verboten)
                && !senden.contains(verboten),
            "Eskalation, Leiste oder Senden enthaelt {verboten}"
        );
    }
    assert!(js.contains("ketteEskalationText(schritt.escalation)"));
    assert!(ALLE_CSS.contains(".k-chip-marke"));
}

/// Fuehrt den Originalcode der Router-Vorschau (app.js, `const RV` und `routerVorschauVeraltet`
/// bis `routerVorschauLaden`) in Node aus: Die Vorschau gilt nur fuer Ordner und Klasse, mit denen
/// sie geladen wurde. Dazu prueft er, dass jeder Weg, der den Ordner aendern kann, die Pruefung
/// aufruft: Auswahl (`ketteOrdnerGeaendert`) sowie Moduswechsel und Oeffnen (`ketteSetzeModus`,
/// ueber `ketteBeiOeffnen` auch von `oeffneNeu` mit „Zuletzt“-Vorgabe).
#[test]
fn router_vorschau_verschwindet_bei_jedem_ordner_und_klassenwechsel() {
    let js = include_str!("../src/web/app.js");
    let rv = js
        .split("const RV = {")
        .nth(1)
        .and_then(|t| t.split('\n').next())
        .expect("RV");
    let logik = js
        .split("function routerVorschauVeraltet() {")
        .nth(1)
        .and_then(|t| t.split("/* ---------- R23: Verbrauch, Quelle").next())
        .expect("Logik der Router-Vorschau");
    let modus = js
        .split("function ketteSetzeModus")
        .nth(1)
        .and_then(|t| t.split("function ketteBeiOeffnen").next())
        .expect("ketteSetzeModus");
    assert!(modus.contains("routerVorschauPruefen()"));
    let ordner = js
        .split("function ketteOrdnerGeaendert")
        .nth(1)
        .and_then(|t| t.split("function ketteRollenAusDefaults").next())
        .expect("ketteOrdnerGeaendert");
    assert!(ordner.contains("routerVorschauPruefen()"));
    assert!(js.contains("function ketteBeiOeffnen() {\n  ketteSetzeModus(K.modus);"));
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test der Router-Vorschau uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let vorlage = include_str!("js/router_vorschau_ordner.js");
    let (kopf, lauf) = vorlage.split_once("(async () => {").expect("Szenarien");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!("function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n{kopf}\nconst RV = {{{rv}\nfunction routerVorschauVeraltet() {{{logik}\n(async () => {{{lauf}"),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Fuehrt den Originalcode der Schrittleiste (app.js, „R23 P5: Eskalation in der Schrittleiste“ bis
/// `ketteUrteilInfo` und `renderKetteLeiste`) in Node aus: eskalierte Schritte tragen das Kennzeichen
/// „eskaliert“ mit Grund und Ausloeser, blockierte „Eskalation blockiert“; Texte nur als textContent.
#[test]
fn schrittleiste_zeigt_eskalierte_schritte_mit_grund_und_ausloeser() {
    let js = include_str!("../src/web/app.js");
    let stufen = js
        .split("/* ---------- R23 P5: Eskalation in der Schrittleiste")
        .nth(1)
        .and_then(|t| t.split("function ketteUrteilInfo").next())
        .expect("Code der Stufen");
    let leiste = js
        .split("function renderKetteLeiste")
        .nth(1)
        .and_then(|t| t.split("function ketteSchrittKopf").next())
        .expect("renderKetteLeiste");
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test der Schrittleiste uebersprungen");
        return;
    }
    let vorlage = include_str!("js/ketten_eskalation_leiste.js");
    let (kopf, lauf) = vorlage.split_once("(async () => {").expect("Szenarien");
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!(
            "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n{kopf}\n/* ---------- R23 P5: Eskalation in der Schrittleiste{stufen}\nfunction renderKetteLeiste{leiste}\n(async () => {{{lauf}"
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Fuehrt den Originalcode des Nachladens (app.js, `const KB` bis `function kbZahl`) in Node aus:
/// Kettenwechsel bei laufender Anfrage und gescheitertes Nachladen mit vorhandenen Daten.
#[test]
fn ketten_auswertung_laedt_bei_kettenwechsel_und_nach_fehler_richtig() {
    let js = include_str!("../src/web/app.js");
    let code = js
        .split("const KB = {")
        .nth(1)
        .and_then(|t| t.split("/* Zahl oder, wenn der Wert fehlt").next())
        .expect("Ladecode der Auswertung");
    // Der Fehlerfall zeigt die alten Daten samt Hinweis und Retry.
    let render = js
        .split("function renderKetteBericht")
        .nth(1)
        .and_then(|t| t.split("/* ---------- R23: Verbrauch").next())
        .expect("renderKetteBericht");
    assert!(
        render.contains("Refresh failed") && render.contains("veraltet"),
        "Fehler bei vorhandenen Daten wird nicht angezeigt"
    );
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test der Auswertungslogik uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let skript = format!(
        "{}\nconst KB = {{{}",
        include_str!("js/ketten_bericht_laden.js")
            .split("(async () => {")
            .next()
            .expect("Stubs"),
        code
    );
    let lauf = include_str!("js/ketten_bericht_laden.js")
        .split("(async () => {")
        .nth(1)
        .expect("Szenarien");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(&datei, format!("{skript}\n(async () => {{{lauf}")).expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Fuehrt `ketteHoleStatus` aus app.js in Node aus: Meldet der Status einer beendeten Kette
/// `folder_release_pending`, fragt die Oberflaeche weiter, bis das Feld `false` ist, und zeigt
/// dann einen gebliebenen Rest (`folder_reserved`). Ohne das Nachfragen bliebe der Hinweis auf
/// `kalnor recover` bis zum Neuladen der Seite aus.
#[test]
fn ketten_oberflaeche_fragt_status_bis_zur_freigabe_weiter() {
    let js = include_str!("../src/web/app.js");
    let code = js
        .split("async function ketteHoleStatus(gen) {")
        .nth(1)
        .and_then(|t| t.split("function ketteStufenZustand").next())
        .expect("ketteHoleStatus");
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test des Status-Nachfragens uebersprungen");
        return;
    }
    let skript = format!(
        r#"const assert = require("assert");
const TAKT_LAUFEND = 2000;
const laeuft = (z) => ["queued", "starting", "running", "waiting_input"].includes(z);
const D = {{ id: "K", gen: 1, runs: new Map([["K", {{ state: "succeeded" }}]]) }};
const K = {{ status: null, statusLaedt: false, statusNochmal: false }};
const antworten = [];
function api() {{ return Promise.resolve(antworten.shift()); }}
const gerendert = [];
function renderKette() {{ gerendert.push(K.status); }}
const timer = [];
const window = {{ setTimeout: (f, ms) => timer.push({{ f, ms }}) }};
function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}
async function ketteHoleStatus(gen) {{{code}
(async () => {{
  antworten.push({{ state: "succeeded", folder_reserved: false, folder_release_pending: true }});
  await ketteHoleStatus(1);
  assert.equal(timer.length, 1, "beendete Kette mit ausstehender Freigabe: weiter fragen");
  antworten.push({{ state: "succeeded", folder_reserved: true, folder_release_pending: false }});
  const naechster = timer.shift();
  assert.equal(naechster.ms, TAKT_LAUFEND);
  naechster.f();
  await new Promise((r) => setImmediate(r));
  assert.equal(K.status.folder_reserved, true, "Rest wird nach dem Ende des Supervisors gezeigt");
  assert.equal(timer.length, 0, "ohne ausstehende Freigabe kein weiteres Fragen");
  assert.equal(gerendert.length, 2);
}})().catch((f) => {{ console.error(f); process.exit(1); }});
"#
    );
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("status.js");
    fs::write(&datei, skript).expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenario schlaegt fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

#[test]
fn ketten_oberflaeche_wertet_disposition_aus_und_setzt_berichtsdaten_nur_als_text() {
    let js = include_str!("../src/web/app.js");
    // Teil 1: Uebernahme-Zustand und kein Einstieg zum Uebernehmen danach.
    let urteil = js
        .split("function ketteUrteilInfo")
        .nth(1)
        .and_then(|t| t.split("function renderKetteUrteil").next())
        .expect("ketteUrteilInfo");
    for stueck in [
        "s.disposition",
        "\"applied\"",
        "\"discarded\"",
        "Übernommen",
        "Discarded",
    ] {
        assert!(urteil.contains(stueck), "ketteUrteilInfo ohne {stueck}");
    }
    let render = js
        .split("function renderKetteUrteil")
        .nth(1)
        .and_then(|t| t.split("function ketteDauerText").next())
        .expect("renderKetteUrteil");
    assert!(
        render.contains("!info.erledigt"),
        "Einstieg ohne Pruefung der Disposition"
    );
    // Teil 2: Bericht nur ueber die Route, nur als Text.
    let bericht = js
        .split("function ketteBerichtZuruecksetzen")
        .nth(1)
        .and_then(|t| t.split("function ketteAbbruchText").next())
        .expect("Berichtscode");
    assert!(bericht.contains("/api/chains/\" + encodeURIComponent(id) + \"/report"));
    assert!(bericht.contains("/api/chains/report?"));
    assert!(bericht.contains("textContent"));
    for verboten in [
        "innerHTML",
        "insertAdjacentHTML",
        "outerHTML",
        "setAttribute",
        "style=",
    ] {
        assert!(
            !bericht.contains(verboten),
            "Berichtscode enthaelt {verboten}"
        );
    }
    // Fehlende Werte nie als 0: unbekannt oder Strich.
    assert!(bericht.contains("\"unbekannt\"") && bericht.contains("\"–\""));
}

/// `GET /api/runs/{id}/live` (Paket R23): Anmeldung, Eingabepruefung, Offsets, `done`,
/// Begrenzung der Antwortgroesse und kein Folgen von Symlinks.
#[test]
fn live_route_prueft_anmeldung_ids_und_offsets_und_liest_begrenzt() {
    use kalnor_provider::live::{LiveDatei, pfad as live_pfad};
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let wache = LaeufeWache::neu(&daten);
    let mut server = server_starten(&daten, &home, &[]);
    let run = RunId::parse("run_44444444444444444444444444444444").expect("RunId");

    // Ohne Anmeldung 401.
    let antwort = get(&server, &format!("/api/runs/{}/live", run.as_str()));
    assert_eq!(antwort.status().as_u16(), 401);
    let cookie = anmelden(&server);

    // Ungueltige Lauf-IDs (auch Pfadtricks) und Offsets: 400 bzw. 404 der Route, nie ein
    // Dateizugriff ausserhalb des Live-Ordners.
    for id in [
        "run_xyz",
        "..",
        "run_44444444444444444444444444444444x",
        "%2e%2e%2f%2e%2e%2fetc",
    ] {
        let antwort = get_cookie(&server, &cookie, &format!("/api/runs/{id}/live"));
        let status = antwort.status().as_u16();
        assert!(status == 400 || status == 404, "{id}: {status}");
    }
    for offset in ["abc", "-1", "1.5", ""] {
        let antwort = get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{}/live?offset={offset}", run.as_str()),
        );
        assert_eq!(antwort.status().as_u16(), 400, "offset={offset:?}");
    }

    // Ohne Datei: leer und done.
    let leer = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/live", run.as_str()),
    ));
    assert_eq!(leer["done"], true);
    assert_eq!(leer["offset"], 0);
    assert_eq!(leer["events"].as_array().expect("events").len(), 0);

    // Mit Datei: Ereignisse, Offset, done false; Weiterlesen ab dem Offset liefert nichts.
    let mut live = LiveDatei::oeffnen(&daten, &run).expect("Live-Datei");
    live.start(0);
    live.text(0, "Hallo <b>fett</b> & Welt");
    live.ende(0, "fertig");
    let a = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/live", run.as_str()),
    ));
    assert_eq!(a["done"], false);
    let events = a["events"].as_array().expect("events");
    assert_eq!(events[0]["t"], "kopf");
    assert_eq!(events[2]["t"], "text");
    assert_eq!(events[2]["d"], "Hallo <b>fett</b> & Welt");
    assert_eq!(events[3]["grund"], "fertig");
    let offset = a["offset"].as_u64().expect("offset");
    let b = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/live?offset={offset}", run.as_str()),
    ));
    assert_eq!(b["events"].as_array().expect("events").len(), 0);
    assert_eq!(b["offset"], offset);

    // Grosse Datei: jede Antwort bleibt unter 64 KiB (plus Rahmen), insgesamt kommt alles an.
    let stueck = "x".repeat(4000);
    for _ in 0..60 {
        live.text(0, &stueck);
    }
    live.ende(0, "fertig");
    drop(live);
    let mut gelesen = 0_usize;
    let mut offset = offset;
    for _ in 0..20 {
        let roh = koerper(get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{}/live?offset={offset}", run.as_str()),
        ));
        assert!(roh.len() < 100 * 1024, "{} Bytes", roh.len());
        let wert: Value = serde_json::from_str(&roh).expect("JSON");
        let liste = wert["events"].as_array().expect("events");
        if liste.is_empty() {
            break;
        }
        for e in liste {
            if e["t"] == "text" {
                gelesen += e["d"].as_str().expect("d").len();
            }
        }
        offset = wert["offset"].as_u64().expect("offset");
    }
    assert_eq!(gelesen, 60 * 4000);

    // Ein Symlink statt der Datei wird nicht gelesen.
    let andere = RunId::parse("run_55555555555555555555555555555555").expect("RunId");
    let ziel = daten.join("ziel.txt");
    fs::write(&ziel, "{\"t\":\"gekappt\"}\n").expect("ziel");
    std::os::unix::fs::symlink(&ziel, live_pfad(&daten, &andere)).expect("symlink");
    let s = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/live", andere.as_str()),
    ));
    assert_eq!(s["done"], true);
    assert_eq!(s["events"].as_array().expect("events").len(), 0);
    server.stoppen();
    drop(wache);
}

/// Fuehrt den Originalcode des Live-Texts (app.js, `/* ---------- Live-Text (R23)` bis
/// `function verarbeiteLauf`) in Node aus: Nachfuehrregel (ein `assistant_text` des Ledgers
/// ersetzt das zugehoerige Segment der Reihe nach), abgebrochene Segmente bleiben
/// "unvollstaendig", und aller Text kommt nur ueber `textContent` in den Baum.
#[test]
fn live_text_oberflaeche_folgt_der_nachfuehrregel_und_setzt_nur_textcontent() {
    let js = include_str!("../src/web/app.js");
    let code = js
        .split("/* ---------- Live-Text (R23)")
        .nth(1)
        .and_then(|t| t.split("function verarbeiteLauf").next())
        .expect("Live-Code");
    assert!(!code.contains("innerHTML") && !code.contains("insertAdjacentHTML"));
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test des Live-Texts uebersprungen");
        return;
    }
    let skript = format!(
        r#"const assert = require("assert");
const TAKT_LAUFEND = 2000;
const laeuft = (z) => z === "running";
const S = {{ ansicht: "detail", sitzungEnde: false }};
const events = {{ kinder: [], appendChild(k) {{ this.kinder = this.kinder.filter((x) => x !== k); this.kinder.push(k); }} }};
const D = {{ letzter: "R", runs: new Map([["R", {{ state: "running", daten: {{ events: [] }}, events }}]]) }};
const window = {{ setTimeout: () => 1, clearTimeout: () => {{}} }};
function api() {{ return Promise.reject(new Error("kein Netz im Test")); }}
function knoten(tag) {{
  return {{ tag, className: "", textContent: "", kinder: [],
    appendChild(k) {{ this.kinder.push(k); }},
    replaceChildren(...k) {{ this.kinder = k; }},
    remove() {{ this.entfernt = true; }} }};
}}
const document = {{ createElement: knoten }};
function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}
/*{code}
const lauf = D.runs.get("R");
const ledger = (...texte) => {{ lauf.daten.events = texte.map((t) => ({{ type: "assistant_text", payload: {{ text: t }} }})); }};
const sichtbar = () => (LIVE.knoten && !LIVE.knoten.entfernt ? LIVE.knoten.kinder.map((k) => k.kinder.map((c) => c.textContent).join("|")) : []);
LIVE.run = "R";

// Segment 0 fertig (Werkzeugrunde mit Begleittext), Segment 1 noch im Gang.
[{{ t: "start", seg: 0 }}, {{ t: "text", seg: 0, d: "Ich lese <img src=x onerror=alert(1)>" }}, {{ t: "ende", seg: 0, grund: "fertig" }},
 {{ t: "start", seg: 1 }}, {{ t: "text", seg: 1, d: "Antwort teil" }}].forEach(liveEreignis);
liveZeichnen(lauf);
assert.deepStrictEqual(sichtbar(), ["Ich lese <img src=x onerror=alert(1)>|Generating reply ...", "Antwort teil|Generating reply ..."]);
assert.strictEqual(events.kinder[events.kinder.length - 1], LIVE.knoten, "Live-Block ist das letzte Kind");

// Der erste assistant_text des Ledgers ersetzt Segment 0; Segment 1 bleibt sichtbar.
ledger("Ich lese <img src=x onerror=alert(1)>");
liveNachfuehren(lauf);
liveZeichnen(lauf);
assert.deepStrictEqual(sichtbar(), ["Antwort teil|Generating reply ..."]);
assert.strictEqual(LIVE.gesetzt, 1);

// Der zweite Ledger-Text ersetzt Segment 1 erst, wenn dessen Ende gelesen wurde.
ledger("Ich lese <img src=x onerror=alert(1)>", "Antwort teil ganz");
liveNachfuehren(lauf);
assert.strictEqual(LIVE.gesetzt, 1, "Segment 1 ist noch nicht zu Ende");
liveEreignis({{ t: "ende", seg: 1, grund: "fertig" }});
liveNachfuehren(lauf);
liveZeichnen(lauf);
assert.strictEqual(LIVE.gesetzt, 2);
assert.deepStrictEqual(sichtbar(), []);

// Abgebrochenes Segment: bleibt als unvollstaendig sichtbar, auch nach dem Laufende.
[{{ t: "start", seg: 2 }}, {{ t: "text", seg: 2, d: "halber Satz" }}, {{ t: "ende", seg: 2, grund: "fehler" }}].forEach(liveEreignis);
lauf.state = "failed";
liveNachfuehren(lauf);
liveZeichnen(lauf);
assert.deepStrictEqual(sichtbar(), ["halber Satz|incomplete"]);

// Teiltext im Ledger (partial, contract 0.25.0): ersetzt das abgebrochene Segment, kein Doppeltext.
lauf.daten.events.push({{ type: "assistant_text", payload: {{ text: "halber Satz", partial: true }} }});
liveNachfuehren(lauf);
liveZeichnen(lauf);
assert.strictEqual(LIVE.gesetzt, 3);
assert.deepStrictEqual(sichtbar(), []);

// Leeres Segment einer Werkzeugrunde ohne Begleittext wird nicht von einem Text verbraucht.
LIVE.segs = [];
LIVE.gesetzt = 0;
lauf.state = "running";
[{{ t: "start", seg: 0 }}, {{ t: "ende", seg: 0, grund: "fertig" }}, {{ t: "start", seg: 1 }}, {{ t: "text", seg: 1, d: "Ziel" }}, {{ t: "ende", seg: 1, grund: "fertig" }}].forEach(liveEreignis);
ledger("Ziel");
liveNachfuehren(lauf);
assert.strictEqual(LIVE.segs[1].verbraucht, true);
assert.strictEqual(LIVE.segs[0].verbraucht, false);
console.log("ok");
"#
    );
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("live.js");
    fs::write(&datei, skript).expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

// ---------- Einstellungen (Lagebild und Schluesselprobe) ----------

const WEB_GEHEIM: &str = "kalnor-test-geheim-7f3a";

/// Jede Zeichenkette im JSON: nie ein Pfad (kein fuehrendes `/`, kein Home, kein Tempordner).
fn keine_pfade(wert: &Value, ausgeschlossen: &[&str], stelle: &str) {
    match wert {
        Value::String(text) => {
            assert!(
                !text.starts_with('/') && ausgeschlossen.iter().all(|a| !text.contains(a)),
                "Pfad oder Geheimnis in {stelle}: {text}"
            );
        }
        Value::Array(liste) => {
            for (i, w) in liste.iter().enumerate() {
                keine_pfade(w, ausgeschlossen, &format!("{stelle}[{i}]"));
            }
        }
        Value::Object(objekt) => {
            for (k, w) in objekt {
                keine_pfade(w, ausgeschlossen, &format!("{stelle}.{k}"));
            }
        }
        _ => {}
    }
}

fn versions_skript(home: &Path) -> PathBuf {
    let ordner = home.join("bin");
    fs::create_dir_all(&ordner).expect("bin");
    fs::set_permissions(&ordner, fs::Permissions::from_mode(0o755)).expect("Rechte");
    let pfad = ordner.join("claude");
    fs::write(&pfad, "#!/bin/sh\necho '2.4.1 (Claude Code)'\n").expect("Skript");
    fs::set_permissions(&pfad, fs::Permissions::from_mode(0o755)).expect("Rechte");
    pfad
}

/// Fake-`nvidia-smi` mit zwei GPUs (neue Spaltenform mit Index und Treiber) in eigenem Ordner.
fn smi_skript(home: &Path) -> PathBuf {
    let ordner = home.join("smibin");
    fs::create_dir_all(&ordner).expect("smibin");
    fs::set_permissions(&ordner, fs::Permissions::from_mode(0o755)).expect("Rechte");
    let pfad = ordner.join("nvidia-smi");
    fs::write(
        &pfad,
        "#!/bin/sh\nprintf '0, NVIDIA GeForce RTX 4070, 12282, 1971, 10311, 620.70.06\\n1, NVIDIA Test, Zwei, 8000, 100, 7900, 620.70.06\\n'\n",
    )
    .expect("Skript");
    fs::set_permissions(&pfad, fs::Permissions::from_mode(0o755)).expect("Rechte");
    pfad
}

#[test]
fn hardware_route_ist_lesend_pfadfrei_und_gleich_der_cli() {
    let (verzeichnis, daten, _cwd, home) = neues_umfeld();
    let smi = smi_skript(&home);
    let drm = verzeichnis.path().join("drm");
    for (karte, vendor) in [("card0", "0x10de\n"), ("card1", "0x1002\n")] {
        let d = drm.join(karte).join("device");
        fs::create_dir_all(&d).expect("drm");
        fs::write(d.join("vendor"), vendor).expect("vendor");
    }
    let modelle = verzeichnis.path().join("ollama-modelle");
    fs::create_dir_all(modelle.join("manifests")).expect("manifests");
    let env = [
        ("KALNOR_NVIDIA_SMI", smi.to_str().unwrap()),
        ("KALNOR_DRM_ROOT", drm.to_str().unwrap()),
        ("OLLAMA_MODELS", modelle.to_str().unwrap()),
    ];
    let mut server = server_starten(&daten, &home, &env);
    let cookie = anmelden(&server);
    let antwort = get_cookie(&server, &cookie, "/api/settings/hardware");
    assert_eq!(antwort.status().as_u16(), 200);
    let text = koerper(antwort);
    let j: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(j["gpu_status"], "ok");
    assert_eq!(j["gpus"].as_array().unwrap().len(), 3, "{j}");
    assert_eq!(j["gpus"][1]["name"], "NVIDIA Test, Zwei");
    assert_eq!(j["gpus"][0]["driver"], "620.70.06");
    assert_eq!(j["gpus"][2]["vendor"], "amd");
    assert!(j["gpus"][2]["vram_total_mib"].is_null());
    assert_eq!(j["budget"]["gpu"], 0);
    assert_eq!(j["budget"]["vram_for_models_mib"], 10311 - 1536);
    assert_eq!(j["storage"][0]["store"], "ollama");
    assert!(j["storage"][0]["free_bytes"].as_u64().unwrap() > 0);
    keine_pfade(
        &j,
        &[
            verzeichnis.path().to_str().unwrap(),
            home.to_str().unwrap(),
            "ollama-modelle",
        ],
        "hardware",
    );
    // Die GPU des Budgets ist waehlbar; eine unbekannte ergibt kein Budget.
    let zweite = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/settings/hardware?gpu=1&refresh=1",
    ));
    assert_eq!(zweite["budget"]["vram_for_models_mib"], 7900 - 1536);
    let keine = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/settings/hardware?gpu=9&refresh=1",
    ));
    assert!(keine["budget"].is_null());
    for schlecht in [
        "/api/settings/hardware?gpu=16",
        "/api/settings/hardware?gpu=x",
        "/api/settings/hardware?refresh=2",
        "/api/settings/hardware?unbekannt=1",
    ] {
        assert_eq!(
            get_cookie(&server, &cookie, schlecht).status().as_u16(),
            400,
            "{schlecht}"
        );
    }
    // Dieselben Fakes ueber die CLI: gleiche Antwort (ohne Zwischenspeicher-Unterschied).
    let cli = gemeinsam::kalnor_befehl()
        .args(["settings", "hardware", "--json"])
        .env("KALNOR_DATA", &daten)
        .env("KALNOR_CONFIG", verzeichnis.path().join("konfig"))
        .env("HOME", &home)
        .env("KALNOR_NVIDIA_SMI", &smi)
        .env("KALNOR_DRM_ROOT", &drm)
        .env("OLLAMA_MODELS", &modelle)
        .output()
        .expect("settings hardware");
    assert!(cli.status.success());
    let cli_json: Value = serde_json::from_slice(&cli.stdout).expect("CLI-JSON");
    let web_json = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/settings/hardware?refresh=1",
    ));
    // RAM- und Platzwerte schwanken zwischen zwei Aufrufen; alles andere ist gleich.
    let ohne_ram = |mut w: Value| {
        w.as_object_mut().unwrap().remove("ram");
        w.as_object_mut().unwrap().remove("storage");
        w
    };
    assert_eq!(ohne_ram(web_json), ohne_ram(cli_json));
    assert!(!daten.join("ledger.sqlite").exists());
    server.stoppen();
}

#[test]
fn einstellungen_route_ist_lesend_pfadfrei_und_gleich_der_cli() {
    let (verzeichnis, daten, _cwd, home) = neues_umfeld();
    let claude = versions_skript(&home);
    let anbieter = gemeinsam::FakeHttp::starten(vec![("/", 200, "{}")]);
    let env = [
        ("KALNOR_CLAUDE_BIN", claude.to_str().unwrap()),
        ("DEEPSEEK_API_KEY", WEB_GEHEIM),
        ("KALNOR_PROVIDER_BASE_URL", &anbieter.url()),
    ];
    let mut server = server_starten(&daten, &home, &env);
    let cookie = anmelden(&server);
    let antwort = get_cookie(&server, &cookie, "/api/settings");
    assert_eq!(antwort.status().as_u16(), 200);
    let text = koerper(antwort);
    let j: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(
        get_cookie(&server, &cookie, "/api/settings?refresh=2")
            .status()
            .as_u16(),
        400
    );
    // Kein Schluessel, kein Pfad, kein Tempordner, kein Home.
    assert!(!text.contains(WEB_GEHEIM));
    keine_pfade(
        &j,
        &[
            verzeichnis.path().to_str().unwrap(),
            home.to_str().unwrap(),
            "bin/claude",
        ],
        "settings",
    );
    let backend = |name: &str| {
        j["backends"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["backend"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(backend("claude")["state"], "ready");
    assert_eq!(backend("claude")["program"]["version"], "2.4.1");
    assert_eq!(backend("deepseek")["key"]["set"], true);
    assert_eq!(backend("kimi")["state"], "missing_key");
    // Rein lesend: kein Anbieter wurde abgefragt, kein Ledger entstand.
    assert!(anbieter.anfragen().is_empty(), "{:?}", anbieter.anfragen());
    assert!(!daten.join("ledger.sqlite").exists());
    // Parität: dieselbe Antwort wie `kalnor settings --json` (ohne Zeitstempel).
    let cli = gemeinsam::kalnor_befehl()
        .args(["settings", "--json"])
        .env("KALNOR_DATA", &daten)
        .env("HOME", &home)
        .env("KALNOR_CONFIG", home.join(".config/kalnor"))
        .envs(env)
        .output()
        .expect("settings");
    let mut aus_cli: Value = serde_json::from_slice(&cli.stdout).expect("CLI-JSON");
    let mut aus_web = j.clone();
    for w in [&mut aus_cli, &mut aus_web] {
        w.as_object_mut().unwrap().remove("checked_at");
    }
    assert_eq!(aus_cli, aus_web);
    server.stoppen();
}

#[test]
fn einstellungen_pruefung_typisiert_sperrt_und_protokolliert_ohne_werte() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let abgelehnt = gemeinsam::FakeHttp::starten(vec![("/v1/users/me/balance", 401, "{}")]);
    let basis = format!("{}/v1", abgelehnt.url());
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KIMI_API_KEY", WEB_GEHEIM),
            ("KALNOR_SETTINGS_CHECK_BASE_URL", &basis),
        ],
    );
    let cookie = anmelden(&server);
    // Ohne X-Kalnor und mit fremdem Origin wird abgewiesen, ohne Abfrage.
    let ohne = agent()
        .post(
            server
                .pfad_url("/api/settings/backends/kimi/check")
                .as_str(),
        )
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("POST");
    assert_eq!(ohne.status().as_u16(), 403);
    let fremd = post_json_origin(
        &server,
        &cookie,
        "/api/settings/backends/kimi/check",
        "http://boese.example",
    );
    assert_eq!(fremd.status().as_u16(), 403);
    assert!(abgelehnt.anfragen().is_empty());

    // Die Probe: 401 ergibt key_rejected, Fehlerklasse auth, genau eine Anfrage.
    let antwort = post_json(
        &server,
        &cookie,
        "/api/settings/backends/kimi/check",
        serde_json::json!({}),
    );
    assert_eq!(antwort.status().as_u16(), 200);
    let text = koerper(antwort);
    let j: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(j["category"], "key_rejected", "{j}");
    assert_eq!(j["failure_class"], "auth");
    assert_eq!(j["http_status"], 401);
    assert_eq!(j["ok"], false);
    assert!(!text.contains(WEB_GEHEIM));
    assert_eq!(abgelehnt.anfragen().len(), 1);
    // Das Lagebild kennt den Zustand danach aus dem Ledger.
    let lage = json_antwort(get_cookie(&server, &cookie, "/api/settings"));
    let kimi = lage["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == "kimi")
        .unwrap();
    assert_eq!(kimi["state"], "key_rejected", "{kimi}");
    // Audit: eine Zeile mit Ergebnis, nie ein Wert.
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(!audit.contains(WEB_GEHEIM));
    let zeilen = audit_zeilen(&daten);
    assert!(
        audit_lokal_zeile(&zeilen, "settings_check", "key_rejected", "kimi").is_some(),
        "{zeilen:?}"
    );

    // Kein Schluessel, keine Probe, unbekanntes Backend.
    let kein = post_json(
        &server,
        &cookie,
        "/api/settings/backends/deepseek/check",
        serde_json::json!({}),
    );
    assert_eq!(kein.status().as_u16(), 409);
    assert_eq!(json_antwort(kein)["code"], "key_missing");
    let ungestuetzt = post_json(
        &server,
        &cookie,
        "/api/settings/backends/anthropic-api/check",
        serde_json::json!({}),
    );
    assert_eq!(ungestuetzt.status().as_u16(), 422);
    assert_eq!(json_antwort(ungestuetzt)["code"], "check_not_supported");
    let nope = post_json(
        &server,
        &cookie,
        "/api/settings/backends/gibt-es-nicht/check",
        serde_json::json!({}),
    );
    assert_eq!(nope.status().as_u16(), 404);
    server.stoppen();
}

#[test]
fn einstellungen_pruefung_ist_bei_ueberschreibung_gesperrt() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let fremd = gemeinsam::FakeHttp::starten(vec![("/", 200, "{}")]);
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KIMI_API_KEY", WEB_GEHEIM),
            ("KIMI_BASE_URL", &fremd.url()),
        ],
    );
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/settings/backends/kimi/check",
        serde_json::json!({}),
    );
    assert_eq!(antwort.status().as_u16(), 409);
    let j = json_antwort(antwort);
    assert_eq!(j["code"], "override_active");
    assert!(j["error"].as_str().unwrap().contains("blocked"), "{j}");
    assert!(fremd.anfragen().is_empty(), "{:?}", fremd.anfragen());
    assert!(!daten.join("ledger.sqlite").exists());
    let lage = json_antwort(get_cookie(&server, &cookie, "/api/settings"));
    let kimi = lage["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == "kimi")
        .unwrap();
    assert_eq!(kimi["key"]["base_url_override"], "127.0.0.1");
    assert_eq!(kimi["check"]["reason"], "override_active");
    server.stoppen();
}

#[test]
fn backends_startable_folgt_bei_claude_und_codex_der_pfad_aufloesung() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let claude = versions_skript(&home);
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_CLAUDE_BIN", claude.to_str().unwrap())],
    );
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/backends"));
    let finde = |name: &str| {
        liste
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["backend"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(finde("claude")["startable"], true);
    // codex zeigt im Test auf einen Pfad ohne Programm.
    assert_eq!(finde("codex")["startable"], false);
    assert_eq!(finde("codex")["reason"], "codex program not found");
    server.stoppen();
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_CLAUDE_BIN", "/nonexistent/kalnor-kein-claude")],
    );
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/backends"));
    let claude = liste
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == "claude")
        .unwrap();
    assert_eq!(claude["startable"], false);
    assert_eq!(claude["reason"], "claude program not found");
    server.stoppen();
}

#[test]
fn einstellungen_pruefung_hat_mindestabstand_je_backend() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let fake = gemeinsam::FakeHttp::starten(vec![(
        "/v1/users/me/balance",
        200,
        r#"{"data":{"available_balance":2.5,"voucher_balance":1,"cash_balance":1.5}}"#,
    )]);
    let basis = format!("{}/v1", fake.url());
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KIMI_API_KEY", WEB_GEHEIM),
            ("DEEPSEEK_API_KEY", WEB_GEHEIM),
            ("KALNOR_SETTINGS_CHECK_BASE_URL", &basis),
        ],
    );
    let cookie = anmelden(&server);
    let erste = post_json(
        &server,
        &cookie,
        "/api/settings/backends/kimi/check",
        serde_json::json!({}),
    );
    assert_eq!(erste.status().as_u16(), 200);
    let zweite = post_json(
        &server,
        &cookie,
        "/api/settings/backends/kimi/check",
        serde_json::json!({}),
    );
    assert_eq!(zweite.status().as_u16(), 429);
    let warte: u64 = zweite
        .headers()
        .get("retry-after")
        .expect("Retry-After")
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=15).contains(&warte), "{warte}");
    let j = json_antwort(zweite);
    assert_eq!(j["code"], "check_busy");
    assert_eq!(j["ok"], false);
    // Nur eine Anfrage erreichte den Anbieter; ein anderes Backend ist nicht gesperrt.
    assert_eq!(fake.anfragen().len(), 1);
    let andere = post_json(
        &server,
        &cookie,
        "/api/settings/backends/deepseek/check",
        serde_json::json!({}),
    );
    assert_ne!(andere.status().as_u16(), 429);
    server.stoppen();
}

// ---------- Einstellungs-Assistent P3: Plaene, Uebernehmen, Verlauf ----------

/// Plan, Uebernehmen, Verlauf und Zuruecknehmen ueber die Web-API: Vorschau ohne Pfade, Bindung
/// an `plan_sha256`, Audit ohne Werte, Formularroute `startlist_needed`, Plan nur einmal gueltig.
#[test]
fn einstellungen_plan_uebernehmen_verlauf_ueber_die_web_api() {
    let (verz, daten, _cwd, home) = neues_umfeld();
    let konfig = home.join(".config/kalnor");
    let ollama =
        gemeinsam::FakeHttp::starten(vec![("/api/tags", 200, r#"{"models":[{"name":"m:1"}]}"#)]);
    let lm = gemeinsam::FakeHttp::starten(vec![(
        "/v1/models",
        200,
        r#"{"data":[{"id":"/home/geheim/x.gguf"}]}"#,
    )]);
    let erkennung = format!(
        "ollama:ollama:{},lmstudio:lmstudio:{}",
        ollama.port, lm.port
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            KONFIG_STATT_STANDARD_SERVER,
            ("KALNOR_LOCAL_ERKENNUNG", erkennung.as_str()),
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
        ],
    );
    let cookie = anmelden(&server);
    // POST ohne X-Kalnor/Origin wird abgewiesen und protokolliert.
    let r = post_json_ohne_origin(&server, &cookie, "/api/settings/plans");
    assert!(r.status().as_u16() >= 400, "{}", r.status());
    assert!(!konfig.join("local-servers.json").exists());
    // Eingaben: unbekannte Felder und noch nicht freigegebene Arten.
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "adopt", "extra": 1}),
    );
    assert_eq!(r.status().as_u16(), 400);
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "optimize"}),
    );
    assert_eq!(r.status().as_u16(), 400);
    // Plan erzeugen: 201, nichts geschrieben, keine Pfade.
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "adopt"}),
    );
    assert_eq!(r.status().as_u16(), 201);
    let plan = json_antwort(r);
    assert_eq!(plan["changes"].as_array().unwrap().len(), 2, "{plan}");
    assert!(!konfig.join("local-servers.json").exists());
    let roh = plan.to_string();
    for muster in [
        verz.path().to_str().unwrap(),
        "/home/geheim",
        "local-servers.json.lock",
    ] {
        assert!(!roh.contains(muster), "{muster} in {roh}");
    }
    let id = plan["plan_id"].as_str().unwrap().to_owned();
    let hash = plan["plan_sha256"].as_str().unwrap().to_owned();
    // Lesen des Plans.
    let r = get_cookie(&server, &cookie, &format!("/api/settings/plans/{id}"));
    assert_eq!(r.status().as_u16(), 200);
    // Uebernehmen mit falschem Hash: 409 plan_mismatch, Datei unveraendert, Audit.
    let pfad = format!("/api/settings/plans/{id}/apply");
    let r = post_json(
        &server,
        &cookie,
        &pfad,
        serde_json::json!({"plan_sha256": "0".repeat(64)}),
    );
    assert_eq!(r.status().as_u16(), 409);
    let j = json_antwort(r);
    assert_eq!(j["category"], "plan_mismatch");
    assert!(!konfig.join("local-servers.json").exists());
    let zeilen = audit_zeilen(&daten);
    assert!(
        zeilen
            .iter()
            .any(|z| z["action"] == "settings_apply" && z["reason"] == "plan_mismatch")
    );
    // Mit dem Hash: 200, change_id, Audit ohne Werte.
    let r = post_json(
        &server,
        &cookie,
        &pfad,
        serde_json::json!({"plan_sha256": hash}),
    );
    assert_eq!(r.status().as_u16(), 200);
    let j = json_antwort(r);
    assert_eq!(j["change_id"], "c-0001");
    assert_eq!(j["followup"], "ok");
    assert!(konfig.join("local-servers.json").is_file());
    let zeilen = audit_zeilen(&daten);
    let z = zeilen
        .iter()
        .find(|z| z["action"] == "settings_apply" && z["result"] == "ok")
        .expect("Audit zum Uebernehmen");
    assert_eq!(z["plan_id"], id.as_str());
    assert_eq!(z["change_id"], "c-0001");
    assert!(
        !z.to_string().contains("127.0.0.1"),
        "keine Werte im Audit: {z}"
    );
    // Der Plan ist verbraucht.
    let r = post_json(
        &server,
        &cookie,
        &pfad,
        serde_json::json!({"plan_sha256": hash}),
    );
    assert_eq!(r.status().as_u16(), 404);
    assert_eq!(json_antwort(r)["category"], "plan_unknown");
    let r = get_cookie(&server, &cookie, &format!("/api/settings/plans/{id}"));
    assert_eq!(r.status().as_u16(), 404);
    // Verlauf und Detail.
    let v = json_antwort(get_cookie(&server, &cookie, "/api/settings/history"));
    let h = v["history"].as_array().unwrap();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0]["origin"], "web");
    assert_eq!(h[0]["can_undo"], true);
    let d = json_antwort(get_cookie(&server, &cookie, "/api/settings/history/c-0001"));
    assert_eq!(d["changes"].as_array().unwrap().len(), 2);
    assert!(!d.to_string().contains(verz.path().to_str().unwrap()));
    assert_eq!(
        get_cookie(&server, &cookie, "/api/settings/history/c-9999")
            .status()
            .as_u16(),
        404
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/api/settings/history/..")
            .status()
            .as_u16(),
        404
    );
    // Zuruecknehmen auf „Datei fehlt“.
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "undo", "change_id": "c-0001"}),
    );
    assert_eq!(r.status().as_u16(), 201);
    let plan = json_antwort(r);
    assert!(plan["target_sha256"].is_null());
    let r = post_json(
        &server,
        &cookie,
        &format!(
            "/api/settings/plans/{}/apply",
            plan["plan_id"].as_str().unwrap()
        ),
        serde_json::json!({"plan_sha256": plan["plan_sha256"]}),
    );
    assert_eq!(r.status().as_u16(), 200);
    assert!(!konfig.join("local-servers.json").exists());
    // Formularroute ohne Datei: 409 startlist_needed, nichts geschrieben.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/servers",
        serde_json::json!({"name": "neu", "kind": "ollama", "base_url": "http://127.0.0.1:9"}),
    );
    assert_eq!(r.status().as_u16(), 409);
    assert_eq!(json_antwort(r)["category"], "startlist_needed");
    assert!(!konfig.join("local-servers.json").exists());
    // Dasselbe als Plan `adopt` mit dem neuen Server.
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "adopt",
            "add": {"name": "neu", "kind": "ollama", "base_url": "http://127.0.0.1:9"}}),
    );
    assert_eq!(r.status().as_u16(), 201);
    let plan = json_antwort(r);
    assert!(
        plan["flags"]
            .as_array()
            .unwrap()
            .contains(&"ends_autodetect".into())
    );
    let r = post_json(
        &server,
        &cookie,
        &format!(
            "/api/settings/plans/{}/apply",
            plan["plan_id"].as_str().unwrap()
        ),
        serde_json::json!({"plan_sha256": plan["plan_sha256"]}),
    );
    assert_eq!(r.status().as_u16(), 200);
    let datei = fs::read_to_string(konfig.join("local-servers.json")).unwrap();
    for name in ["ollama", "lmstudio", "neu"] {
        assert!(datei.contains(&format!("\"{name}\"")), "{name}: {datei}");
    }
    // Direkte Aenderung ueber die Formularroute: ab jetzt mit Verlauf und Sicherung.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/servers/neu/remove",
        serde_json::json!({}),
    );
    assert_eq!(r.status().as_u16(), 200);
    let v = json_antwort(get_cookie(&server, &cookie, "/api/settings/history"));
    assert_eq!(v["history"][0]["kind"], "direct");
    assert_eq!(v["history"][0]["can_undo"], true);
    // Abgelaufener Plan: 410.
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "undo"}),
    );
    let plan = json_antwort(r);
    let id = plan["plan_id"].as_str().unwrap();
    let ablage = daten.join(format!("settings/plans/{id}.json"));
    let mut w: Value = serde_json::from_str(&fs::read_to_string(&ablage).unwrap()).unwrap();
    w["expires"] = 1.into();
    fs::write(&ablage, w.to_string()).unwrap();
    let r = get_cookie(&server, &cookie, &format!("/api/settings/plans/{id}"));
    assert_eq!(r.status().as_u16(), 410);
    let r = post_json(
        &server,
        &cookie,
        &format!("/api/settings/plans/{id}/apply"),
        serde_json::json!({"plan_sha256": plan["plan_sha256"]}),
    );
    assert_eq!(r.status().as_u16(), 410);
    assert_eq!(json_antwort(r)["category"], "plan_expired");
    server.stoppen();
}

/// Modellpfade erscheinen bei Feldaenderungen nie im Verlauf oder Plan; ein verwalteter Server
/// ohne Adresse bekommt im Plan einen Port, den die eingetragenen Server nicht belegen.
#[test]
fn einstellungen_plan_zeigt_keine_modellpfade_und_waehlt_freie_ports() {
    let (_verz, daten, _cwd, home) = neues_umfeld();
    leere_serverliste(&home.join(".config/kalnor"));
    let mut server = server_starten(
        &daten,
        &home,
        &[
            KONFIG_STATT_STANDARD_SERVER,
            ("KALNOR_LOCAL_ERKENNUNG", "none"),
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
        ],
    );
    let cookie = anmelden(&server);
    let anlegen = |modell: &str, replace: bool| {
        post_json(
            &server,
            &cookie,
            "/api/local/managed",
            serde_json::json!({"name": "m", "base_url": "http://127.0.0.1:8091/v1",
                "managed": {"model": modell}, "replace": replace}),
        )
        .status()
        .as_u16()
    };
    assert_eq!(anlegen("/home/u/geheim/a.gguf", false), 200);
    assert_eq!(anlegen("/home/u/geheim/b.gguf", true), 200);
    let d = koerper(get_cookie(&server, &cookie, "/api/settings/history/c-0002"));
    assert!(!d.contains("/home/u") && d.contains("b.gguf"), "{d}");
    let plan = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "undo"}),
    );
    assert_eq!(plan.status().as_u16(), 201);
    let t = koerper(plan);
    assert!(!t.contains("/home/u") && t.contains("a.gguf"), "{t}");
    // Port: 8091 ist schon eingetragen.
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "adopt", "add": {"name": "n", "managed": {"model": "/x/y.gguf"}}}),
    );
    assert_eq!(r.status().as_u16(), 201);
    let p = json_antwort(r);
    let url = p["changes"][0]["new"]["base_url"].as_str().unwrap();
    assert!(!url.contains(":8091/"), "{url}");
    server.stoppen();
}

// ---------- Einstellungs-Assistent P6: Optimieren ----------

/// `kind: "optimize"` ueber die Web-API: Plan mit Begruendung ohne Pfade, 200 ohne Plan wenn alles
/// passt oder nichts bewertbar ist, Uebernehmen nur ueber den Plan, Zuruecknehmen ueber `undo`.
#[test]
fn einstellungen_optimieren_ueber_die_web_api() {
    let (verz, daten, _cwd, home) = neues_umfeld();
    let konfig = home.join(".config/kalnor");
    fs::create_dir_all(&konfig).unwrap();
    fs::set_permissions(&konfig, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let bin = verz.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let smi = bin.join("nvidia-smi");
    fs::write(
        &smi,
        "#!/bin/sh\nprintf '0, NVIDIA GeForce RTX 4070, 12282, 1971, 10311, 620.70.06\\n'\n",
    )
    .unwrap();
    fs::set_permissions(&smi, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let modell = verz.path().join("qwen30.gguf");
    gemeinsam::schreibe_moe_modell(&modell, 18);
    let datei = konfig.join("local-servers.json");
    let eintrag = |managed: &str| {
        format!(
            r#"{{"version":1,"servers":[{{"name":"q30","kind":"llamacpp","base_url":"http://127.0.0.1:8099/v1","managed":{{"model":{},{managed}}}}},{{"name":"fremd","kind":"ollama","base_url":"http://127.0.0.1:11999/v1"}}]}}"#,
            serde_json::to_string(modell.to_str().unwrap()).unwrap()
        )
    };
    fs::write(
        &datei,
        eintrag(r#""ctx":131072,"gpu_layers":99,"cpu_moe":0"#),
    )
    .unwrap();
    let original = fs::read(&datei).unwrap();
    let mut server = server_starten(
        &daten,
        &home,
        &[
            KONFIG_STATT_STANDARD_SERVER,
            ("KALNOR_LOCAL_ERKENNUNG", "none"),
            ("KALNOR_NVIDIA_SMI", smi.to_str().unwrap()),
        ],
    );
    let cookie = anmelden(&server);
    let plaene = "/api/settings/plans";
    // Eingaben: Server fehlt, unbekanntes Ziel, fremde Felder, ungueltiger Name, nicht verwaltet.
    for body in [
        serde_json::json!({"kind": "optimize"}),
        serde_json::json!({"kind": "optimize", "server": "q30", "target": "turbo"}),
        serde_json::json!({"kind": "optimize", "server": "../x"}),
        serde_json::json!({"kind": "optimize", "server": "q30", "change_id": "c-0001"}),
        serde_json::json!({"kind": "optimize", "server": "fremd"}),
        serde_json::json!({"kind": "adopt", "server": "q30"}),
        serde_json::json!({"kind": "undo", "target": "speed"}),
    ] {
        let r = post_json(&server, &cookie, plaene, body.clone());
        assert_eq!(r.status().as_u16(), 400, "{body}");
    }
    let r = post_json(
        &server,
        &cookie,
        plaene,
        serde_json::json!({"kind": "optimize", "server": "gibtsnicht"}),
    );
    assert_eq!(r.status().as_u16(), 404);
    assert_eq!(fs::read(&datei).unwrap(), original);
    // Plan: 201, Ziel und Server, geschaetzt, keine Pfade, Datei unveraendert.
    let r = post_json(
        &server,
        &cookie,
        plaene,
        serde_json::json!({"kind": "optimize", "server": "q30", "target": "speed"}),
    );
    assert_eq!(r.status().as_u16(), 201);
    let plan = json_antwort(r);
    assert_eq!(plan["kind"], "optimize");
    assert_eq!(plan["goal"], "speed");
    assert_eq!(plan["server"], "q30");
    assert!(
        plan["flags"]
            .as_array()
            .unwrap()
            .contains(&"estimate_only".into())
    );
    let felder: Vec<&str> = plan["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["field"].as_str().unwrap())
        .collect();
    assert!(
        felder.contains(&"managed.ctx") && felder.contains(&"managed.cpu_moe"),
        "{plan}"
    );
    let roh = plan.to_string();
    for muster in [modell.to_str().unwrap(), verz.path().to_str().unwrap()] {
        assert!(!roh.contains(muster), "{muster} in {roh}");
    }
    assert_eq!(fs::read(&datei).unwrap(), original);
    // Uebernehmen: genau der gezeigte Plan, Audit ohne Werte.
    let id = plan["plan_id"].as_str().unwrap().to_owned();
    let r = post_json(
        &server,
        &cookie,
        &format!("/api/settings/plans/{id}/apply"),
        serde_json::json!({"plan_sha256": plan["plan_sha256"]}),
    );
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(json_antwort(r)["change_id"], "c-0001");
    let neu: Value = serde_json::from_slice(&fs::read(&datei).unwrap()).unwrap();
    assert_eq!(neu["servers"][0]["managed"]["ctx"], 16384);
    let audit = audit_zeilen(&daten);
    assert!(
        audit
            .iter()
            .any(|z| z["action"] == "settings_plan" && z["result"] == "ok")
    );
    assert!(!audit.iter().any(|z| z.to_string().contains("qwen30")));
    // Gleiches Ziel nochmal: 200 ohne Plan, nichts abgelegt.
    let r = post_json(
        &server,
        &cookie,
        plaene,
        serde_json::json!({"kind": "optimize", "server": "q30", "target": "speed"}),
    );
    assert_eq!(r.status().as_u16(), 200);
    let j = json_antwort(r);
    assert_eq!(j["status"], "nothing_to_change");
    assert!(j["plan_id"].is_null());
    assert!(
        !daten
            .join("settings/plans")
            .read_dir()
            .unwrap()
            .any(|e| { e.unwrap().file_name().to_string_lossy().starts_with("p-") })
    );
    // Zuruecknehmen ueber den vorhandenen undo-Plan stellt die Bytes her.
    let r = post_json(
        &server,
        &cookie,
        plaene,
        serde_json::json!({"kind": "undo", "change_id": "c-0001"}),
    );
    let undo = json_antwort(r);
    let r = post_json(
        &server,
        &cookie,
        &format!(
            "/api/settings/plans/{}/apply",
            undo["plan_id"].as_str().unwrap()
        ),
        serde_json::json!({"plan_sha256": undo["plan_sha256"]}),
    );
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(fs::read(&datei).unwrap(), original);
    // Nicht bewertbar (speicherwirksames extra_args): 200 mit Code, kein Plan.
    fs::write(
        &datei,
        eintrag(r#""ctx":131072,"extra_args":["--no-kv-offload"]"#),
    )
    .unwrap();
    let j = json_antwort(post_json(
        &server,
        &cookie,
        plaene,
        serde_json::json!({"kind": "optimize", "server": "q30"}),
    ));
    assert_eq!(j["status"], "not_rated");
    assert_eq!(j["code"], "extra_args_unrated");
    server.stoppen();
}

#[test]
fn registry_pfad_setzen_schreibt_nur_den_eintrag_und_lehnt_ungueltiges_ab() {
    let (verz, daten, _cwd, home) = neues_umfeld();
    let konfig = verz.path().join("konfig");
    fs::create_dir_all(&konfig).unwrap();
    let konfig_text = konfig.to_string_lossy().into_owned();
    // Vorhandene Konfiguration mit weiteren Eintraegen.
    fs::write(
        konfig.join("catalog.v1.json"),
        r#"{"profile":"desktop","skills":["~/s"]}"#,
    )
    .unwrap();
    let repo = home.join("repos/wissen");
    fs::create_dir_all(repo.join("ai")).unwrap();
    fs::write(repo.join("ai/environment.json"), r#"{"mcp":[]}"#).unwrap();
    // Repo ohne ai/environment.json und ein Repo ausserhalb von HOME.
    fs::create_dir_all(home.join("repos/leer")).unwrap();
    let aussen = verz.path().join("aussen");
    fs::create_dir_all(aussen.join("ai")).unwrap();
    fs::write(aussen.join("ai/environment.json"), "{}").unwrap();
    let mut server = server_starten(&daten, &home, &[("KALNOR_CONFIG", konfig_text.as_str())]);
    let cookie = anmelden(&server);

    // Ohne Eintrag: nicht eingerichtet.
    let lage = json_antwort(get_cookie(&server, &cookie, "/api/settings/registry"));
    assert_eq!(lage["configured"], false);
    assert_eq!(lage["source"], "none");

    let senden = |pfad: &str| {
        post_json(
            &server,
            &cookie,
            "/api/settings/registry",
            serde_json::json!({ "path": pfad }),
        )
        .status()
        .as_u16()
    };
    assert_eq!(senden("~/repos/leer"), 400);
    assert_eq!(senden("~/repos/gibtsnicht"), 400);
    assert_eq!(senden(&aussen.to_string_lossy()), 400);
    assert_eq!(senden("~/repos/../repos/wissen"), 400);
    assert_eq!(senden("repos/wissen"), 400);
    assert_eq!(senden("~"), 400);
    let unveraendert: Value =
        serde_json::from_str(&fs::read_to_string(konfig.join("catalog.v1.json")).unwrap()).unwrap();
    assert!(unveraendert.get("registry").is_none());

    assert_eq!(senden("~/repos/wissen"), 200);
    let wert: Value =
        serde_json::from_str(&fs::read_to_string(konfig.join("catalog.v1.json")).unwrap()).unwrap();
    assert_eq!(wert["registry"], "~/repos/wissen/ai/environment.json");
    assert_eq!(wert["profile"], "desktop");
    assert_eq!(wert["skills"][0], "~/s");
    let lage = json_antwort(get_cookie(&server, &cookie, "/api/settings/registry"));
    assert_eq!(lage["configured"], true);
    assert_eq!(lage["source"], "config");
    assert_eq!(lage["path"], "~/repos/wissen");
    let zeilen = audit_zeilen(&daten);
    assert!(
        audit_lokal_zeile(&zeilen, "registry_set", "ok", "registry").is_some(),
        "Audit-Zeile fehlt"
    );
    assert!(audit_lokal_zeile(&zeilen, "registry_set", "rejected", "registry").is_some());

    // Ohne X-Kalnor: 403.
    let antwort = agent()
        .post(server.pfad_url("/api/settings/registry").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .send(r#"{"path":"~/repos/wissen"}"#)
        .expect("POST");
    assert_eq!(antwort.status().as_u16(), 403);
    server.stoppen();
}

// ---------- Gespraeche ohne Projekt (Allgemein) ----------

fn allgemein_server(
    daten: &Path,
    home: &Path,
    argumente: &Path,
    extra: &[(&str, &str)],
) -> (Server, PathBuf) {
    let skript = home.join("fake-allgemein.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nprintf 'run: run_00000000000000000000000000000071\\n' >&2\nexit 0\n",
    );
    let mut env = vec![
        ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
        ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
    ];
    env.extend_from_slice(extra);
    (server_starten(daten, home, &env), skript)
}

#[test]
fn start_ohne_cwd_mit_none_legt_gespraechsordner_an() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let argumente = home.join("allgemein-argumente.txt");
    let (mut server, _skript) = allgemein_server(&daten, &home, &argumente, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","prompt":"Steuerfrage","access":"none"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let zeilen = argumente_zeilen(&argumente);
    assert!(zeilen_enthalten_paar(&zeilen, "--access", "none"));
    let wurzel = home.join("Kalnor").join("Allgemein");
    let eintraege: Vec<PathBuf> = fs::read_dir(&wurzel)
        .expect("Wurzel angelegt")
        .map(|e| e.expect("Eintrag").path())
        .collect();
    assert_eq!(eintraege.len(), 1, "{eintraege:?}");
    let ordner = fs::canonicalize(&eintraege[0]).expect("kanonisch");
    assert!(zeilen_enthalten_paar(
        &zeilen,
        "--cwd",
        &ordner.to_string_lossy()
    ));
    assert_eq!(modus(&ordner) & 0o777, 0o700);
    assert_eq!(modus(&wurzel) & 0o777, 0o700);
    let name = ordner.file_name().expect("Name").to_string_lossy();
    assert!(
        name.len() == "2026-11-22-abcdef".len() && name.as_bytes()[4] == b'-',
        "{name}"
    );
    // explizites null ist dasselbe wie fehlend
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":null,"prompt":"zweite","access":"none"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    assert_eq!(fs::read_dir(&wurzel).expect("Wurzel").count(), 2);
    server.stoppen();
}

#[test]
fn start_ohne_cwd_mit_standard_none_und_expliziten_stufen_erlaubt() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let argumente = home.join("allgemein-argumente.txt");
    let (mut server, _skript) = allgemein_server(&daten, &home, &argumente, &[]);
    let cookie = anmelden(&server);
    // Ohne access gilt sicherer Standard "none".
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","prompt":"hallo"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let zeilen = argumente_zeilen(&argumente);
    assert!(zeilen_enthalten_paar(&zeilen, "--access", "none"));
    // Explizite hoehere Stufen sind im isolierten Gespraechsordner zulaessig.
    for stufe in ["read", "write", "exec"] {
        let antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend":"claude","prompt":"hallo","access":stufe}),
        );
        assert_eq!(antwort.status().as_u16(), 202, "{stufe}");
        let zeilen = argumente_zeilen(&argumente);
        assert!(zeilen_enthalten_paar(&zeilen, "--access", stufe));
    }
    server.stoppen();
}

#[test]
fn allgemein_folgeauftrag_nutzt_denselben_ordner_und_bleibt_bei_none() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let argumente = home.join("allgemein-argumente.txt");
    let (mut server, _skript) = allgemein_server(&daten, &home, &argumente, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","prompt":"erste","access":"none"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let ordner = fs::read_dir(home.join("Kalnor").join("Allgemein"))
        .expect("Wurzel")
        .next()
        .expect("Ordner")
        .expect("Eintrag")
        .path();
    let ordner = fs::canonicalize(ordner).expect("kanonisch");

    let run_id = RunId::parse("run_00000000000000000000000000000072").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(
        &speicher,
        &run_id,
        "claude",
        Some("sess_cccccccccccccccccccccccccccccccc"),
        Some("claude-haiku-5-5"),
        &ordner,
    );
    drop(speicher);

    let liste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let eintrag = liste
        .as_array()
        .expect("Liste")
        .iter()
        .find(|e| e["run_id"] == run_id.as_str())
        .expect("Lauf in Liste");
    assert_eq!(eintrag["cwd_display"], "Allgemein");
    assert_eq!(eintrag["general"], true);
    // Der Ordner taucht nicht unter den zuletzt benutzten Arbeitsordnern auf.
    let zuletzt = json_antwort(get_cookie(&server, &cookie, "/api/folders/recent"));
    assert!(zuletzt.as_array().expect("Liste").is_empty(), "{zuletzt}");

    let folge = format!("/api/runs/{}/follow-up", run_id.as_str());
    // Explizite Stufen sind im isolierten Gespraechsordner erlaubt.
    for stufe in ["read", "write", "exec"] {
        let antwort = post_json(
            &server,
            &cookie,
            &folge,
            serde_json::json!({"prompt":"zweiter","access":stufe}),
        );
        assert_eq!(antwort.status().as_u16(), 202, "{stufe}");
        let zeilen = argumente_zeilen(&argumente);
        assert!(zeilen_enthalten_paar(&zeilen, "--access", stufe));
        assert!(zeilen_enthalten_paar(
            &zeilen,
            "--cwd",
            &ordner.to_string_lossy()
        ));
    }

    // ohne Angabe gilt none (nicht read)
    let antwort = post_json(
        &server,
        &cookie,
        &folge,
        serde_json::json!({"prompt":"zweiter"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let zeilen = argumente_zeilen(&argumente);
    assert!(zeilen_enthalten_paar(&zeilen, "--access", "none"));
    assert!(zeilen_enthalten_paar(
        &zeilen,
        "--cwd",
        &ordner.to_string_lossy()
    ));
    assert!(zeilen_enthalten_paar(&zeilen, "--follows", run_id.as_str()));
    server.stoppen();
}

#[test]
fn allgemein_ort_in_geschuetztem_pfad_wird_abgelehnt() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let konfig = home.join("konfig");
    fs::create_dir_all(&konfig).expect("konfig");
    // Wurzel liegt im Konfigurationsordner; "~/" steht fuer HOME.
    fs::write(
        konfig.join("web.v1.json"),
        r#"{"general_dir": "~/konfig/allgemein"}"#,
    )
    .expect("web.v1.json");
    let argumente = home.join("allgemein-argumente.txt");
    let konfig_text = konfig.to_string_lossy().into_owned();
    let (mut server, _skript) = allgemein_server(
        &daten,
        &home,
        &argumente,
        &[("KALNOR_CONFIG", konfig_text.as_str())],
    );
    let cookie = anmelden(&server);
    let mut antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","prompt":"hallo","access":"none"}),
    );
    assert_eq!(antwort.status().as_u16(), 400);
    let text = antwort.body_mut().read_to_string().expect("Koerper");
    assert!(text.contains("protected data"), "{text}");
    assert!(!konfig.join("allgemein").exists());
    assert!(!argumente.exists());
    server.stoppen();
}

#[test]
fn allgemein_ort_ist_ueber_web_v1_json_konfigurierbar() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let konfig = home.join(".config").join("kalnor");
    fs::create_dir_all(&konfig).expect("konfig");
    fs::write(
        konfig.join("web.v1.json"),
        r#"{"general_dir": "~/Gespraeche"}"#,
    )
    .expect("web.v1.json");
    let argumente = home.join("allgemein-argumente.txt");
    let (mut server, _skript) = allgemein_server(&daten, &home, &argumente, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","prompt":"hallo","access":"none"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    assert_eq!(
        fs::read_dir(home.join("Gespraeche"))
            .expect("Wurzel")
            .count(),
        1
    );
    assert!(!home.join("Kalnor").exists());
    server.stoppen();
}

/// Recherche im eigenen Browser ohne Projekt: Standard aus, nur ueber die Einstellung, nur
/// Allgemein mit none, nie mit Anhaengen, nie mit anderen Werkzeugen, nur claude und codex.
#[test]
fn recherche_ohne_projekt_ist_standardmaessig_aus_und_folgt_den_regeln() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let schreibe = |pfad: PathBuf, text: String| {
        fs::create_dir_all(pfad.parent().expect("Elternordner")).expect("Ordner");
        fs::write(pfad, text).expect("Datei");
    };
    schreibe(
        home.join("wissen/ai/environment.json"),
        serde_json::json!({
            "repo_basis": home.join("repos"),
            "mcp": [{"name": "playwrightIsolated", "agents": ["native"], "profile": ["desktop"],
                     "transport": "stdio", "command": "false", "hinweis": "Eigener Browser."}]
        })
        .to_string(),
    );
    schreibe(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({
            "registry": home.join("wissen/ai/environment.json"),
            "profile": "desktop",
            "servers": {"playwrightIsolated": {"provides_private": false, "provides_untrusted": true, "can_send": true}}
        })
        .to_string(),
    );
    // Vorhandene Felder der Konfiguration bleiben beim Umschalten erhalten.
    let web_konfig = home.join(".config/kalnor/web.v1.json");
    fs::write(&web_konfig, r#"{"general_dir": "~/Gespraeche"}"#).expect("web.v1.json");
    let argumente = home.join("allgemein-argumente.txt");
    let (mut server, _skript) = allgemein_server(&daten, &home, &argumente, &[]);
    let cookie = anmelden(&server);
    let start = |extra: Value| {
        let mut wert = serde_json::json!({"backend":"claude","prompt":"Was steht auf https://example.com?","access":"none","research_browser":true});
        for (k, v) in extra.as_object().expect("Objekt") {
            if v.is_null() {
                wert.as_object_mut().expect("Objekt").remove(k);
            } else {
                wert[k] = v.clone();
            }
        }
        post_json(&server, &cookie, "/api/runs", wert)
    };
    // Standard aus: abgelehnt, nichts gestartet, kein Gespraechsordner.
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, "/api/settings/research"))["enabled"],
        false
    );
    let aus = start(serde_json::json!({}));
    assert_eq!(aus.status().as_u16(), 403);
    assert!(koerper(aus).contains("disabled"));
    assert!(!argumente.exists() && !home.join("Gespraeche").exists());
    // Umschalten: nur mit X-Kalnor/Origin, strenges Formular, Audit; general_dir bleibt.
    let ohne_origin = post_json_ohne_origin(&server, &cookie, "/api/settings/research");
    assert_eq!(ohne_origin.status().as_u16(), 403);
    let fremd = post_json(
        &server,
        &cookie,
        "/api/settings/research",
        serde_json::json!({"enabled": true, "x": 1}),
    );
    assert_eq!(fremd.status().as_u16(), 400);
    let an = post_json(
        &server,
        &cookie,
        "/api/settings/research",
        serde_json::json!({"enabled": true}),
    );
    assert_eq!(an.status().as_u16(), 200);
    let gespeichert: Value =
        serde_json::from_str(&fs::read_to_string(&web_konfig).expect("lesen")).expect("JSON");
    assert_eq!(gespeichert["general_dir"], "~/Gespraeche");
    assert_eq!(gespeichert["recherche_ohne_projekt"], true);
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, "/api/settings/research"))["enabled"],
        true
    );
    let audit = warte_auf_audit(&daten, "research_without_project_set");
    assert!(audit.contains("\"enabled\":\"true\""), "{audit}");
    // An: Start mit --research-browser, none, ohne --mcp.
    let ok = start(serde_json::json!({}));
    assert_eq!(ok.status().as_u16(), 202, "{}", koerper(ok));
    let zeilen = argumente_zeilen(&argumente);
    assert!(
        zeilen.contains(&"--research-browser".to_owned()),
        "{zeilen:?}"
    );
    assert!(zeilen_enthalten_paar(&zeilen, "--access", "none"));
    assert!(!zeilen.contains(&"--mcp".to_owned()) && !zeilen.contains(&"--mcp-write".to_owned()));
    fs::remove_file(&argumente).expect("Argumente");
    // Abgelehnt: Anhaenge, Projekt, andere Werkzeuge, Backend ohne Gateway, Zugriff ueber none.
    let anhang =
        start(serde_json::json!({"attachments": ["att_00000000000000000000000000000001"]}));
    assert_eq!(anhang.status().as_u16(), 400);
    assert!(koerper(anhang).contains("Attachments and browser research"));
    let projekt = start(serde_json::json!({"cwd": cwd}));
    assert_eq!(projekt.status().as_u16(), 400);
    assert!(koerper(projekt).contains("without a project"));
    let werkzeug = start(serde_json::json!({"mcp": ["playwrightIsolated"]}));
    assert_eq!(werkzeug.status().as_u16(), 400);
    let skills = start(serde_json::json!({"skills": "all"}));
    assert_eq!(skills.status().as_u16(), 400);
    let provider = start(serde_json::json!({"backend": "deepseek"}));
    assert_eq!(provider.status().as_u16(), 400);
    assert!(koerper(provider).contains("claude and codex"));
    let lesen = start(serde_json::json!({"access": "read", "cwd": null}));
    assert_eq!(lesen.status().as_u16(), 400);
    // none bleibt ohne Recherche keine Werkzeuge, auch bei eingeschalteter Einstellung.
    let server_bei_none = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","prompt":"x","access":"none","mcp":["playwrightIsolated"]}),
    );
    assert_eq!(server_bei_none.status().as_u16(), 400);
    assert!(koerper(server_bei_none).contains("none means no tools"));
    assert!(!argumente.exists());
    // Wieder aus: abgelehnt wie zu Beginn.
    let aus_wieder = post_json(
        &server,
        &cookie,
        "/api/settings/research",
        serde_json::json!({"enabled": false}),
    );
    assert_eq!(aus_wieder.status().as_u16(), 200);
    assert_eq!(start(serde_json::json!({})).status().as_u16(), 403);
    server.stoppen();
}

/// Folgeauftraege: Recherche wird vom Vorlauf geerbt (nur wenn die Einstellung noch an ist), nie
/// mit Anhaengen, nie mitten im Gespraech eingeschaltet.
#[test]
fn recherche_folgeauftrag_erbt_nur_vom_vorlauf_und_nie_mit_anhaengen() {
    // Nicht unter /tmp: der Broker (claude) verlangt einen Datenordner ausserhalb davon.
    let verzeichnis = tempfile::Builder::new()
        .prefix("rf")
        .tempdir_in(tmp_basis_ausserhalb_tmp())
        .expect("Tempdir");
    let wurzel = fs::canonicalize(verzeichnis.path()).expect("kanonisch");
    let home = wurzel.join("home");
    let daten = wurzel.join("daten");
    fs::create_dir_all(&home).expect("home");
    let schreibe = |pfad: PathBuf, text: String| {
        fs::create_dir_all(pfad.parent().expect("Elternordner")).expect("Ordner");
        fs::write(pfad, text).expect("Datei");
    };
    schreibe(
        home.join("wissen/ai/environment.json"),
        serde_json::json!({"repo_basis": home.join("repos"), "mcp": [{"name": "playwrightIsolated",
            "agents": ["native"], "profile": ["desktop"], "transport": "stdio", "command": "false"}]})
        .to_string(),
    );
    schreibe(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({"registry": home.join("wissen/ai/environment.json"), "profile": "desktop",
            "servers": {"playwrightIsolated": {"provides_private": false, "provides_untrusted": true, "can_send": true}}})
        .to_string(),
    );
    let web_konfig = home.join(".config/kalnor/web.v1.json");
    fs::write(&web_konfig, r#"{"recherche_ohne_projekt": true}"#).expect("web.v1.json");
    let argumente = home.join("allgemein-argumente.txt");
    let (mut server, _skript) = allgemein_server(&daten, &home, &argumente, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","prompt":"erste","access":"none"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let ordner = fs::canonicalize(
        fs::read_dir(home.join("Kalnor").join("Allgemein"))
            .expect("Wurzel")
            .next()
            .expect("Ordner")
            .expect("Eintrag")
            .path(),
    )
    .expect("kanonisch");
    let mit = RunId::parse("run_00000000000000000000000000000081").expect("RunId");
    let ohne = RunId::parse("run_00000000000000000000000000000082").expect("RunId");
    let speicher = ledger_direkt(&daten);
    for (id, mcp) in [
        (&mit, Some(vec!["playwrightIsolated".to_owned()])),
        (&ohne, None),
    ] {
        speicher.anlegen(id).expect("anlegen");
        lauf_in_zustand(&speicher, id, "succeeded");
        run_started_mit_mcp(
            &speicher,
            id,
            "claude",
            Some("sess_dddddddddddddddddddddddddddddddd"),
            Some("claude-haiku-5-5"),
            &ordner,
            mcp,
        );
    }
    drop(speicher);
    let folge = |id: &RunId, body: Value| {
        post_json(
            &server,
            &cookie,
            &format!("/api/runs/{}/follow-up", id.as_str()),
            body,
        )
    };
    let hat_flag = || {
        let ja = argumente_zeilen(&argumente).contains(&"--research-browser".to_owned());
        fs::remove_file(&argumente).expect("Argumente");
        ja
    };
    // Geerbt (Einstellung an): ohne Angabe und mit true; mit false aus.
    let erste = folge(&mit, serde_json::json!({"prompt": "zweiter"}));
    assert_eq!(erste.status().as_u16(), 202, "{}", koerper(erste));
    assert!(hat_flag());
    assert_eq!(
        folge(
            &mit,
            serde_json::json!({"prompt": "zweiter", "research_browser": false})
        )
        .status()
        .as_u16(),
        202
    );
    assert!(!hat_flag());
    // Mit Anhang: abgelehnt, klare Meldung.
    let anhang = folge(
        &mit,
        serde_json::json!({"prompt": "z", "attachments": ["att_00000000000000000000000000000001"]}),
    );
    assert_eq!(anhang.status().as_u16(), 400);
    assert!(koerper(anhang).contains("Attachments and browser research"));
    assert!(!argumente.exists());
    // Mitten im Gespraech (Vorlauf ohne Recherche) einschalten: abgelehnt; ohne Angabe: kein Browser.
    let mitten = folge(
        &ohne,
        serde_json::json!({"prompt": "z", "research_browser": true}),
    );
    assert_eq!(mitten.status().as_u16(), 400);
    assert!(koerper(mitten).contains("when starting"));
    assert_eq!(
        folge(&ohne, serde_json::json!({"prompt": "z"}))
            .status()
            .as_u16(),
        202
    );
    assert!(!hat_flag());
    // Einstellung inzwischen aus: der Folgeauftrag bekommt keinen Browser.
    fs::write(&web_konfig, r#"{"recherche_ohne_projekt": false}"#).expect("web.v1.json");
    assert_eq!(
        folge(&mit, serde_json::json!({"prompt": "z"}))
            .status()
            .as_u16(),
        202
    );
    assert!(!hat_flag());
    server.stoppen();
}

// ---------------------------------------------------------------------------
// Anhaenge (POST /api/attachments, "attachments" am Auftrag)
// ---------------------------------------------------------------------------

fn anhang_hochladen(server: &Server, cookie: &str, name: &str, bytes: &[u8]) -> HttpResponse {
    let kodiert: String = name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    agent()
        .post(server.pfad_url("/api/attachments").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie)
        .header("X-Kalnor", "1")
        .header("Origin", server.origin().as_str())
        .header("X-Kalnor-Name", kodiert.as_str())
        .header("Content-Type", "application/octet-stream")
        .send(bytes)
        .expect("POST Anhang")
}

/// Kleine gueltige PDF mit einer Textzeile (Offsets der Xref-Tabelle berechnet).
fn test_pdf(text: &str) -> Vec<u8> {
    let inhalt = format!("BT /F1 18 Tf 20 100 Td ({text}) Tj ET");
    let objekte = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{inhalt}\nendstream", inhalt.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    let mut pdf = String::from("%PDF-1.4\n");
    let mut stellen = Vec::new();
    for (i, objekt) in objekte.iter().enumerate() {
        stellen.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{objekt}\nendobj\n", i + 1));
    }
    let xref = pdf.len();
    pdf.push_str(&format!(
        "xref\n0 {}\n0000000000 65535 f \n",
        objekte.len() + 1
    ));
    for stelle in &stellen {
        pdf.push_str(&format!("{stelle:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objekte.len() + 1
    ));
    pdf.into_bytes()
}

fn pdftotext_vorhanden() -> bool {
    std::env::var_os("PATH").is_some_and(|pfade| {
        std::env::split_paths(&pfade).any(|dir| dir.join("pdftotext").is_file())
    })
}

#[test]
fn anhang_upload_text_pdf_und_ablehnungen() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    // Ohne X-Kalnor-Header: 403 wie bei jedem POST.
    let ohne = agent()
        .post(server.pfad_url("/api/attachments").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .send("x")
        .expect("POST");
    assert_eq!(ohne.status().as_u16(), 403);

    // Text mit Umlaut und CRLF; Name prozentkodiert, Pfadanteile fallen weg.
    let antwort = anhang_hochladen(
        &server,
        &cookie,
        "../Kontoauszug März.csv",
        "Datum;Betrag\r\n01.03.;12,50\r\n".as_bytes(),
    );
    assert_eq!(antwort.status().as_u16(), 200);
    let meta = json_antwort(antwort);
    assert_eq!(meta["name"], "Kontoauszug März.csv");
    assert_eq!(meta["chars"], 26);
    assert!(
        meta["preview"]
            .as_str()
            .expect("Vorschau")
            .starts_with("Datum;Betrag\n01.03.;12,50")
    );
    let id = meta["id"].as_str().expect("id").to_owned();
    assert_eq!(id.len(), 32);
    let ordner = daten.join("anhaenge");
    assert_eq!(modus(&ordner.join(format!("{id}.orig"))), 0o600);
    assert_eq!(modus(&ordner.join(format!("{id}.json"))), 0o600);
    assert_eq!(modus(&ordner), 0o700);

    // Verwerfen loescht beide Dateien; ungueltige Kennung ist 400.
    let weg = post_json(
        &server,
        &cookie,
        &format!("/api/attachments/{id}/remove"),
        serde_json::json!({}),
    );
    assert_eq!(weg.status().as_u16(), 200);
    assert!(!ordner.join(format!("{id}.orig")).exists());
    assert!(!ordner.join(format!("{id}.json")).exists());
    let kaputt = post_json(
        &server,
        &cookie,
        "/api/attachments/../remove",
        serde_json::json!({}),
    );
    assert!(kaputt.status().as_u16() >= 400);

    // PDF: Text kommt ueber pdftotext.
    if pdftotext_vorhanden() {
        let antwort = anhang_hochladen(
            &server,
            &cookie,
            "Bescheid.pdf",
            &test_pdf("Erbschein Aktenzeichen 4711"),
        );
        assert_eq!(antwort.status().as_u16(), 200);
        let meta = json_antwort(antwort);
        assert!(
            meta["preview"]
                .as_str()
                .expect("Vorschau")
                .contains("Erbschein Aktenzeichen 4711"),
            "{meta}"
        );
        assert_eq!(meta["name"], "Bescheid.pdf");
        let kaputt = anhang_hochladen(&server, &cookie, "kaputt.pdf", b"das ist kein pdf");
        assert_eq!(kaputt.status().as_u16(), 415);
    } else {
        eprintln!("pdftotext fehlt: PDF-Teil uebersprungen");
    }

    // Kaputte Bilder (400), nicht unterstuetzte Formate (415), Binaerdaten, kein UTF-8, leer.
    let bild = anhang_hochladen(&server, &cookie, "foto.png", b"\x89PNG\r\n\x1a\nxxxx");
    assert_eq!(bild.status().as_u16(), 400);
    // Ein getarntes kaputtes Bild mit Textendung wird am Inhalt erkannt und abgelehnt.
    let getarnt = anhang_hochladen(&server, &cookie, "foto.txt", b"\xFF\xD8\xFF\xE0xxxx");
    assert_eq!(getarnt.status().as_u16(), 400);
    assert_eq!(
        anhang_hochladen(&server, &cookie, "vektor.svg", b"<svg></svg>")
            .status()
            .as_u16(),
        415
    );
    assert_eq!(
        anhang_hochladen(&server, &cookie, "prog.exe", b"MZ")
            .status()
            .as_u16(),
        415
    );
    assert_eq!(
        anhang_hochladen(&server, &cookie, "a.txt", b"\xFF\xFEabc")
            .status()
            .as_u16(),
        400
    );
    assert_eq!(
        anhang_hochladen(&server, &cookie, "a.txt", b"a\0b")
            .status()
            .as_u16(),
        400
    );
    assert_eq!(
        anhang_hochladen(&server, &cookie, "a.txt", b"")
            .status()
            .as_u16(),
        400
    );
    // Zu gross: 10 MB + 1 Byte (Content-Length-Pruefung der Schutzschicht).
    let roh = format!(
        "POST /api/attachments HTTP/1.1\r\nHost: kalnor.localhost:{}\r\nCookie: {cookie}\r\nX-Kalnor: 1\r\nOrigin: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        server.port,
        server.origin(),
        10 * 1024 * 1024 + 1
    );
    assert_eq!(roh_antwort(server.port, &roh).0, 413);
    // Genau 10 MB sind erlaubt, scheitern aber an der Textgrenze des Auftrags (200000 Zeichen).
    let genau = vec![b'a'; 10 * 1024 * 1024];
    let antwort = anhang_hochladen(&server, &cookie, "genau.txt", &genau);
    assert_eq!(antwort.status().as_u16(), 400);
    assert!(
        json_antwort(antwort)["error"]
            .as_str()
            .expect("Fehler")
            .contains("too long")
    );
    server.stoppen();
}

#[test]
fn auftrag_mit_anhang_geht_per_stdin_und_wird_verbraucht() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let argumente = home.join("argumente.txt");
    let eingabe = home.join("stdin.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\ncat > \"$FAKE_STDIN\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
            ("FAKE_STDIN", eingabe.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);
    let hoch = |name: &str, text: &str| {
        json_antwort(anhang_hochladen(&server, &cookie, name, text.as_bytes()))["id"]
            .as_str()
            .expect("id")
            .to_owned()
    };
    let a = hoch("bescheid.txt", "Erbschein vom 4. März");
    let b = hoch("notiz.md", "# Notiz\nGeheimzahl 8842");

    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"Fasse zusammen","access":"none","attachments":[a, b]}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let stdin = fs::read_to_string(&eingabe).expect("stdin");
    assert!(
        stdin.starts_with(
            "Fasse zusammen\n\n--- KALNOR-ANHAENGE [\"bescheid.txt\",\"notiz.md\"] ---"
        ),
        "{stdin}"
    );
    assert!(stdin.contains("[Anhang 1: bescheid.txt]\nErbschein vom 4. März\n[Ende Anhang 1]"));
    assert!(stdin.contains("[Anhang 2: notiz.md]\n# Notiz\nGeheimzahl 8842\n[Ende Anhang 2]"));
    assert!(stdin.ends_with("--- ENDE KALNOR-ANHAENGE ---"));
    // Der Inhalt steht nicht in der Argumentliste.
    let args = fs::read_to_string(&argumente).expect("Argumente");
    assert!(args.lines().any(|z| z == "--prompt-stdin"));
    assert!(
        !args.contains("Geheimzahl") && !args.contains("Fasse zusammen"),
        "{args}"
    );
    // Verbraucht: ein zweiter Auftrag mit derselben Kennung scheitert.
    let nochmal = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"x","access":"none","attachments":[a]}),
    );
    assert_eq!(nochmal.status().as_u16(), 400);
    assert!(
        json_antwort(nochmal)["error"]
            .as_str()
            .expect("Fehler")
            .contains("unknown or expired")
    );

    // Ohne Anhaenge bleibt der Prompt ein Argument nach "--".
    let ohne = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"nur Text","access":"none"}),
    );
    assert_eq!(ohne.status().as_u16(), 202);
    let args = fs::read_to_string(&argumente).expect("Argumente");
    assert!(args.lines().any(|z| z == "nur Text") && !args.contains("--prompt-stdin"));
    server.stoppen();
}

#[test]
fn anhaenge_grenzen_und_externe_bestaetigung() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\ncat > /dev/null\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad"))],
    );
    let cookie = anmelden(&server);
    let hoch = |name: &str, text: &str| {
        json_antwort(anhang_hochladen(&server, &cookie, name, text.as_bytes()))["id"]
            .as_str()
            .expect("id")
            .to_owned()
    };
    let fehler = |antwort: HttpResponse| {
        assert_eq!(antwort.status().as_u16(), 400);
        json_antwort(antwort)["error"]
            .as_str()
            .expect("Fehler")
            .to_owned()
    };
    // 3 x 100000 Zeichen: je Datei erlaubt, zusammen ueber 200000.
    let block = "a".repeat(100_000);
    let ids: Vec<String> = (0..3).map(|i| hoch(&format!("t{i}.txt"), &block)).collect();
    let meldung = fehler(post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"deepseek","cwd":cwd,"prompt":"x","access":"none","attachments":ids,"attachments_external_ok":true}),
    ));
    assert!(meldung.contains("total 300000 characters"), "{meldung}");
    // Zwei davon: 200000 Zeichen gehen bei Providern, nicht bei claude (Argumentgrenze).
    let zwei = &ids[..2];
    let meldung = fehler(post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"x","access":"none","attachments":zwei}),
    ));
    assert!(meldung.contains("command line"), "{meldung}");
    // Extern ohne Bestaetigung: 400; mit Bestaetigung geht es.
    let klein = hoch("k.txt", "klein");
    let meldung = fehler(post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"deepseek","cwd":cwd,"prompt":"x","access":"none","attachments":[klein]}),
    ));
    assert!(
        meldung.contains("external API") && meldung.contains("deepseek"),
        "{meldung}"
    );
    let ok = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"deepseek","cwd":cwd,"prompt":"x","access":"none","attachments":[klein],"attachments_external_ok":true}),
    );
    assert_eq!(ok.status().as_u16(), 202);
    // Doppelte und ungueltige Kennungen.
    let dopp = hoch("d.txt", "d");
    fehler(post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"x","access":"none","attachments":[dopp, dopp]}),
    ));
    fehler(post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"x","access":"none","attachments":["../../etc/passwd"]}),
    ));
    server.stoppen();
}

fn test_png_mit_meta() -> Vec<u8> {
    let chunk = |typ: &[u8; 4], daten: &[u8]| -> Vec<u8> {
        let mut c = Vec::with_capacity(12 + daten.len());
        c.extend_from_slice(&(daten.len() as u32).to_be_bytes());
        c.extend_from_slice(typ);
        c.extend_from_slice(daten);
        c.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
        c
    };
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend(chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]));
    png.extend(chunk(b"tEXt", b"Comment\0GeheimeMeta"));
    png.extend(chunk(b"IDAT", b"abc"));
    png.extend(chunk(b"IEND", b""));
    png
}

#[test]
fn anhang_bild_upload_preview_und_vision_pruefung() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let eingabe = home.join("stdin.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\ncat > \"$FAKE_STDIN\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_STDIN", eingabe.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);

    // 1. Upload gueltiges PNG mit tEXt-Metadaten -> 200, Metadaten entfernt.
    let png = test_png_mit_meta();
    let antwort = anhang_hochladen(&server, &cookie, "foto.png", &png);
    assert_eq!(antwort.status().as_u16(), 200);
    let meta = json_antwort(antwort);
    assert_eq!(meta["kind"], "image");
    assert_eq!(meta["mime"], "image/png");
    let id = meta["id"].as_str().expect("id").to_owned();
    let preview_url = meta["preview_url"]
        .as_str()
        .expect("preview_url")
        .to_owned();
    assert_eq!(preview_url, format!("/api/attachments/{id}/file"));

    let gespeicherte_bytes = fs::read(daten.join("anhaenge").join(format!("{id}.orig"))).unwrap();
    assert!(!gespeicherte_bytes.windows(11).any(|w| w == b"GeheimeMeta"));
    assert_eq!(
        modus(&daten.join("anhaenge").join(format!("{id}.orig"))),
        0o600
    );

    // 2. Preview-Route: unauth -> 401, invalid id -> 400, unbekannt -> 404, gueltig -> 200 + Header.
    let ohne_cookie = agent()
        .get(server.pfad_url(&preview_url).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .call()
        .expect("GET");
    assert_eq!(ohne_cookie.status().as_u16(), 401);

    let ungueltig = get_cookie(&server, &cookie, "/api/attachments/bad/file");
    assert_eq!(ungueltig.status().as_u16(), 400);

    let fehlt = get_cookie(
        &server,
        &cookie,
        "/api/attachments/00000000000000000000000000000000/file",
    );
    assert_eq!(fehlt.status().as_u16(), 404);

    let vorschau = get_cookie(&server, &cookie, &preview_url);
    assert_eq!(vorschau.status().as_u16(), 200);
    assert_eq!(antwort_kopf(&vorschau, "content-type"), "image/png");
    assert_eq!(antwort_kopf(&vorschau, "x-content-type-options"), "nosniff");
    assert_eq!(antwort_kopf(&vorschau, "content-disposition"), "inline");
    assert_eq!(antwort_kopf(&vorschau, "cache-control"), "no-store");
    assert_eq!(
        antwort_kopf(&vorschau, "cross-origin-resource-policy"),
        "same-origin"
    );
    let mut koerper = vorschau.into_body();
    assert_eq!(koerper.read_to_vec().unwrap(), gespeicherte_bytes);

    // 3. BMP und > 5 MiB Bild werden abgelehnt.
    let mut bmp = b"BM".to_vec();
    bmp.extend_from_slice(&[0u8; 20]);
    assert_eq!(
        anhang_hochladen(&server, &cookie, "bild.bmp", &bmp)
            .status()
            .as_u16(),
        415
    );
    let mut gross_png = png.clone();
    gross_png.resize(5 * 1024 * 1024 + 1, 0);
    assert_eq!(
        anhang_hochladen(&server, &cookie, "gross.png", &gross_png)
            .status()
            .as_u16(),
        413
    );

    // 4. GET /api/backends liefert vision-Flags.
    let backends = json_antwort(get_cookie(&server, &cookie, "/api/backends"));
    let ds = backends
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == "deepseek")
        .unwrap();
    let ds_flash = ds["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "deepseek-flash")
        .unwrap();
    let ds_pro = ds["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "deepseek-v4-pro")
        .unwrap();
    assert_eq!(ds_flash["vision"], true);
    assert_eq!(ds_pro["vision"], false);

    // 5. Externer Anbieter braucht auch fuer reine Bildanhaenge Bestaetigung.
    let ohne_best = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"deepseek","model":"deepseek-flash","cwd":cwd,"prompt":"Beschreibe","access":"none","attachments":[id]}),
    );
    assert_eq!(ohne_best.status().as_u16(), 400);
    assert_eq!(
        json_antwort(ohne_best)["reason"],
        "external_confirm_required"
    );

    // 6. Modell ohne Vision lehnt Bildanhang ab.
    let ohne_vision = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"deepseek","model":"deepseek-v4-pro","cwd":cwd,"prompt":"Beschreibe","access":"none","attachments":[id],"attachments_external_ok":true}),
    );
    assert_eq!(ohne_vision.status().as_u16(), 400);
    assert_eq!(
        json_antwort(ohne_vision)["error"],
        "The selected model does not support images."
    );

    // 7. Modell mit Vision + Bestaetigung -> 202, Bild nicht als Text im Prompt.
    let ok = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"deepseek","model":"deepseek-flash","cwd":cwd,"prompt":"Beschreibe","access":"none","attachments":[id],"attachments_external_ok":true}),
    );
    assert_eq!(ok.status().as_u16(), 202);
    let stdin = fs::read_to_string(&eingabe).unwrap();
    assert!(stdin.starts_with("Beschreibe\n\n--- KALNOR-ANHAENGE [\"foto.png\"] ---"));
    assert!(!stdin.contains("[Anhang 1:"));
    // Verbraucht: Preview danach 404.
    assert_eq!(
        get_cookie(&server, &cookie, &preview_url).status().as_u16(),
        404
    );

    server.stoppen();
}

// ---------- Wissen (Stufe A, nur lesend) ----------

/// Fake-Wissens-Repo unter `home/wissen` samt `catalog.v1.json`; liefert die Wurzel.
fn wissen_repo(home: &Path) -> PathBuf {
    let wurzel = home.join("wissen");
    let schreibe = |rel: &str, text: &str| {
        let pfad = wurzel.join(rel);
        fs::create_dir_all(pfad.parent().expect("Elternordner")).expect("Ordner");
        fs::write(pfad, text).expect("Datei");
    };
    schreibe("ai/environment.json", "{\"mcp\":[]}");
    schreibe(
        "private/projekte/homelab-plan.md",
        "---\ntitle: \"Homelab: Plan\"\ntype: projekt\nstatus: active\nupdated: 2026-11-18\nverified: true\ntags: [homelab, docker]\n---\n# Homelab\nSiehe [[logs-begrenzen]].\n",
    );
    schreibe(
        "private/wissen/logs-begrenzen.md",
        "---\ntitle: Logs begrenzen\ntype: wissen\nstatus: draft\nupdated: 2026-11-10\nverified: false\ntags: [homelab, logs]\n---\nSetze max-size im Compose-Dienst.\nToken ghp_abcdefghijklmnopqrstuvwxyz0123456789ABCD gehoert nie hierher.\n\n> KONFLIKT (2026-11-18):\n> A sagt 30 s.\n",
    );
    schreibe(
        "work/wissen/proxy.md",
        "---\ntitle: Proxy im Buero\ntype: wissen\nstatus: active\nupdated: 2026-10-20\nprojekt: Buero\n---\nNur Port 443.\n",
    );
    schreibe(
        "public/wissen/oeffentlich.md",
        "---\ntitle: Oeffentliche Notiz\ntype: wissen\nstatus: active\nupdated: 2026-07-02\nverified: true\n---\nLogs nennen nie Werte.\n",
    );
    schreibe(
        "private/archiv/alt.md",
        "---\ntitle: Alt\ntype: wissen\nstatus: deprecated\nupdated: 2026-09-01\n---\nLogs frueher im Archiv.\n",
    );
    schreibe("private/daily/2026-11-21.md", "# Daily\nLogs besprochen.\n");
    schreibe(
        "private/secrets/key.md",
        "---\ntitle: Geheim\n---\ngeheim-logs\n",
    );
    schreibe("private/_meta/x.md", "---\ntitle: Meta\n---\nmeta-logs\n");
    schreibe("private/INDEX.md", "# Index\nindex-logs\n");
    schreibe("private/pflege-log.md", "# Pflege\npflege-logs\n");
    schreibe("private/wissen/notiz.txt", "logs-txt");
    schreibe(
        "private/wissen/.versteckt.md",
        "---\ntitle: V\n---\nversteckt-logs\n",
    );
    std::os::unix::fs::symlink("/etc/hostname", wurzel.join("private/wissen/link.md"))
        .expect("Symlink");
    let aussen = home.join("aussen");
    fs::create_dir_all(&aussen).expect("aussen");
    fs::write(
        aussen.join("draussen.md"),
        "---\ntitle: Draussen\n---\naussen-logs\n",
    )
    .expect("aussen");
    std::os::unix::fs::symlink(&aussen, wurzel.join("private/wissen/ordnerlink")).expect("Symlink");
    fs::create_dir_all(home.join(".config/kalnor")).expect("Konfig");
    fs::write(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({"registry": wurzel.join("ai/environment.json")}).to_string(),
    )
    .expect("catalog");
    wurzel
}

#[test]
fn wissen_liste_notiz_und_suche_lesen_nur() {
    let (_verz, daten, _cwd, home) = neues_umfeld();
    wissen_repo(&home);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let liste = json_antwort(get_cookie(&server, &cookie, "/api/knowledge"));
    assert_eq!(liste["configured"], true);
    let notizen = liste["notes"].as_array().expect("notes");
    let ids: Vec<&str> = notizen.iter().map(|n| n["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        [
            "private/archiv/alt.md",
            "private/daily/2026-11-21.md",
            "private/projekte/homelab-plan.md",
            "private/wissen/logs-begrenzen.md",
            "public/wissen/oeffentlich.md",
            "work/wissen/proxy.md",
        ],
        "secrets, _meta, INDEX, pflege-log, Punktdateien, Symlinks und Nicht-md fehlen"
    );
    let je = |id: &str| notizen.iter().find(|n| n["id"] == id).expect(id);
    let plan = je("private/projekte/homelab-plan.md");
    assert_eq!(plan["title"], "Homelab: Plan");
    assert_eq!(plan["state"], "bestaetigt");
    assert_eq!(plan["visibility"], "privat");
    assert_eq!(plan["project"], "homelab");
    assert_eq!(plan["project_set"], false);
    assert_eq!(plan["updated"], "2026-11-18");
    let logs = je("private/wissen/logs-begrenzen.md");
    assert_eq!(logs["state"], "entwurf");
    assert_eq!(logs["project"], "homelab", "aus Schlagwort des Projekts");
    assert_eq!(logs["conflict"], true);
    let proxy = je("work/wissen/proxy.md");
    assert_eq!(proxy["visibility"], "firma");
    assert_eq!(proxy["project"], "buero");
    assert_eq!(proxy["project_set"], true);
    assert_eq!(
        proxy["state"], "bestaetigt",
        "ohne verified und ohne draft: handkuratiert"
    );
    assert_eq!(
        je("public/wissen/oeffentlich.md")["visibility"],
        "oeffentlich"
    );
    assert_eq!(je("private/archiv/alt.md")["readonly"], true);
    assert_eq!(je("private/archiv/alt.md")["kind"], "archiv");
    assert_eq!(je("private/daily/2026-11-21.md")["kind"], "tagesnotiz");
    assert_eq!(je("private/daily/2026-11-21.md")["title"], "Daily");
    assert!(!liste.to_string().contains("secrets"));

    // Notiz ohne Kopfdaten, mit Pruefsumme der Datei.
    let antwort = get_cookie(
        &server,
        &cookie,
        "/api/knowledge/note?id=private/projekte/homelab-plan.md",
    );
    assert_eq!(antwort.status().as_u16(), 200);
    let n = json_antwort(antwort);
    assert_eq!(n["text"], "# Homelab\nSiehe [[logs-begrenzen]].\n");
    let datei = fs::read(home.join("wissen/private/projekte/homelab-plan.md")).unwrap();
    assert_eq!(n["sha256"], sha256_hex(&datei));
    assert_eq!(n["project"], "homelab");

    // Suche: Titel und Text getrennt, alle Woerter, Gross/Klein egal, Fundsatz gefiltert.
    let s = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/search?q=LOGS"));
    let titel: Vec<&str> = s["in_title"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    let text: Vec<&str> = s["in_text"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(titel, ["private/wissen/logs-begrenzen.md"]);
    for erwartet in [
        "private/archiv/alt.md",
        "private/daily/2026-11-21.md",
        "public/wissen/oeffentlich.md",
        "private/projekte/homelab-plan.md",
    ] {
        assert!(text.contains(&erwartet), "{erwartet} in {text:?}");
    }
    let alle = s.to_string();
    for nie in [
        "geheim-logs",
        "meta-logs",
        "index-logs",
        "pflege-logs",
        "txt",
        "versteckt-logs",
        "aussen-logs",
    ] {
        assert!(!alle.contains(nie), "{nie} in Suche");
    }
    let zwei = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/knowledge/search?q=max-size+compose",
    ));
    assert_eq!(
        zwei["in_title"].as_array().unwrap().len() + zwei["in_text"].as_array().unwrap().len(),
        1
    );
    let leer = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/knowledge/search?q=gibtesnicht",
    ));
    assert!(
        leer["in_title"].as_array().unwrap().is_empty()
            && leer["in_text"].as_array().unwrap().is_empty()
    );
    // Fundsatz durch den Geheimnisfilter.
    let t = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/knowledge/search?q=gehoert",
    ));
    let satz = t["in_text"][0]["snippet"].as_str().expect("Fundsatz");
    assert!(
        satz.contains("gehoert") && satz.contains("[geschwärzt:"),
        "{satz}"
    );
    assert!(!satz.contains("ghp_abcdef"), "{satz}");
    for pfad in [
        "/api/knowledge/search?q=",
        "/api/knowledge/search?q=%20%20",
        "/api/knowledge/search",
    ] {
        assert_eq!(
            get_cookie(&server, &cookie, pfad).status().as_u16(),
            400,
            "{pfad}"
        );
    }
    let lang = "a".repeat(201);
    assert_eq!(
        get_cookie(&server, &cookie, &format!("/api/knowledge/search?q={lang}"))
            .status()
            .as_u16(),
        400
    );
    // Ohne Anmeldung nichts.
    assert_eq!(get(&server, "/api/knowledge").status().as_u16(), 401);
    server.stoppen();
}

#[test]
fn wissen_notiz_lehnt_traversal_symlinks_und_gesperrtes_ab() {
    let (_verz, daten, _cwd, home) = neues_umfeld();
    wissen_repo(&home);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let status = |id: &str| {
        let q = id
            .replace('%', "%25")
            .replace(' ', "%20")
            .replace('#', "%23")
            .replace('&', "%26");
        get_cookie(&server, &cookie, &format!("/api/knowledge/note?id={q}"))
            .status()
            .as_u16()
    };
    assert_eq!(status("private/wissen/logs-begrenzen.md"), 200);
    for boese in [
        "../ai/environment.json",
        "private/../ai/environment.json",
        "private/wissen/../../ai/environment.json",
        "private/wissen/..%2f..%2fai/x.md",
        "/etc/passwd",
        "private//wissen/logs-begrenzen.md",
        "private/wissen/./logs-begrenzen.md",
        "private\\wissen\\logs-begrenzen.md",
        "private/secrets/key.md",
        "private/_meta/x.md",
        "private/ai/environment.json",
        "private/INDEX.md",
        "private/pflege-log.md",
        "private/wissen/.versteckt.md",
        "private/wissen/notiz.txt",
        "private/wissen/link.md",
        "private/wissen/ordnerlink/draussen.md",
        "ai/environment.json",
        "private",
        "private/wissen",
        "",
        "C:/x.md",
    ] {
        let s = status(boese);
        assert!(s == 400 || s == 404, "{boese}: {s}");
    }
    assert_eq!(status("private/wissen/gibtsnicht.md"), 404);
    // Ueberlange Kennung.
    assert_eq!(status(&format!("private/{}.md", "a".repeat(600))), 400);
    // Symlink-Datei und -Ordner erscheinen nie in Liste oder Suche (oben geprueft), und die
    // Zieldatei wird nicht ausgeliefert.
    let roh = koerper(get_cookie(
        &server,
        &cookie,
        "/api/knowledge/note?id=private/wissen/link.md",
    ));
    assert!(!roh.contains("hostname") || roh.contains("error"));
    server.stoppen();
}

#[test]
fn wissen_ohne_registry_und_ohne_firmenfreigabe_sagt_es_klar() {
    let (_verz, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/knowledge"));
    assert_eq!(liste["configured"], false);
    assert!(
        liste["message"]
            .as_str()
            .unwrap()
            .contains("Registry is not configured")
    );
    for pfad in [
        "/api/knowledge/note?id=private/a.md",
        "/api/knowledge/search?q=x",
    ] {
        let a = get_cookie(&server, &cookie, pfad);
        assert_eq!(a.status().as_u16(), 409, "{pfad}");
        let w = json_antwort(a);
        assert_eq!(w["configured"], false);
        assert!(
            w["error"]
                .as_str()
                .unwrap()
                .contains("Registry is not configured")
        );
    }
    server.stoppen();

    // Freigaben aus sources.json: ohne Lesefreigabe fuer work bleibt Firmenwissen verborgen.
    let (_verz, daten, _cwd, home) = neues_umfeld();
    let wurzel = wissen_repo(&home);
    fs::create_dir_all(home.join(".config/kalnor")).unwrap();
    let w = wurzel.to_string_lossy().into_owned();
    fs::write(
        home.join(".config/kalnor/sources.json"),
        serde_json::json!({"version":1,"sources":{
            "private":{"root":w,"read":true},
            "public":{"root":w,"read":true},
            "work":{"root":w,"read":false}}})
        .to_string(),
    )
    .unwrap();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/knowledge"));
    assert_eq!(liste["denied"], serde_json::json!(["firma"]));
    assert!(
        liste["denied_text"]
            .as_str()
            .unwrap()
            .contains("not enabled")
    );
    assert!(!liste.to_string().contains("work/"));
    assert_eq!(
        get_cookie(
            &server,
            &cookie,
            "/api/knowledge/note?id=work/wissen/proxy.md"
        )
        .status()
        .as_u16(),
        403
    );
    let s = koerper(get_cookie(&server, &cookie, "/api/knowledge/search?q=port"));
    assert!(!s.contains("work/"), "{s}");
    server.stoppen();
}

#[test]
fn wissen_client_nutzt_nur_sichere_bausteine() {
    let js = include_str!("../src/web/app.js");
    let html = include_str!("../src/web/index.html");
    let anfang = js.find("/* ---------- Wissen (Reiter)").expect("Abschnitt");
    let ende = js[anfang..]
        .find("/* ---------- Browser (Reiter)")
        .expect("Ende")
        + anfang;
    let abschnitt = &js[anfang..ende];
    for verboten in [
        "innerHTML",
        "insertAdjacentHTML",
        "setAttribute",
        "style=",
        "eval(",
        ".href=",
        ".src=",
        "document.write",
    ] {
        assert!(
            !abschnitt.contains(verboten),
            "Wissen-Abschnitt enthaelt {verboten}"
        );
    }
    assert!(abschnitt.contains("mdBauen(") && abschnitt.contains("textContent"));
    // Stufe B: die Schreibknoepfe stehen im Client, Bestaetigen nie fuer mehrere.
    for knopf in [
        "Confirm",
        "Bearbeiten",
        "Verwerfen",
        "Record and confirm",
        "Discard my change",
        "A gilt",
        "Neu formulieren",
    ] {
        assert!(abschnitt.contains(knopf), "{knopf}");
    }
    assert!(!abschnitt.contains("{ ids"), "Bestaetigen nie mit Liste");
    let panel = &html[html.find("id=\"panel-wissen\"").unwrap()
        ..html.find("id=\"ansicht-durchsicht\"").unwrap()];
    assert!(!panel.contains("<script") && !panel.contains(" on"));
}

// ---------- Wissen (Stufe B, Schreiben) ----------

fn git_ok(wurzel: &Path, args: &[&str]) -> String {
    let aus = Command::new("git")
        .arg("-C")
        .arg(wurzel)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git");
    assert!(
        aus.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&aus.stderr)
    );
    String::from_utf8_lossy(&aus.stdout).trim_end().to_owned()
}

fn heute_iso() -> String {
    time::OffsetDateTime::now_utc().date().to_string()
}

const FAKE_INDEX_SKRIPT: &str = r##"import os, re, sys
repo = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
out = ["# Index", ""]
for scope in ("private", "public", "work"):
    for d, _, fs in sorted(os.walk(os.path.join(repo, scope))):
        for f in sorted(fs):
            if not f.endswith(".md") or f in ("pflege-log.md", "INDEX.md"):
                continue
            rel = os.path.relpath(os.path.join(d, f), repo)
            t = open(os.path.join(repo, rel), encoding="utf-8").read()
            m = re.search(r'^title: "?(.*?)"?$', t, re.M)
            out.append("- [%s](%s) - %s" % (rel, rel, m.group(1) if m else f))
open(os.path.join(repo, "INDEX.md"), "w", encoding="utf-8").write("\n".join(out) + "\n")
"##;

/// Fake-Wissens-Repo als echtes Git-Repo auf `main` unter `home/wissen`.
fn wissen_git_repo(home: &Path) -> PathBuf {
    let wurzel = home.join("wissen");
    let schreibe = |rel: &str, text: &str| {
        let pfad = wurzel.join(rel);
        fs::create_dir_all(pfad.parent().expect("Elternordner")).expect("Ordner");
        fs::write(pfad, text).expect("Datei");
    };
    schreibe("ai/environment.json", "{\"mcp\":[]}");
    schreibe("ai/scripts/generate_index.py", FAKE_INDEX_SKRIPT);
    schreibe("INDEX.md", "# Index\n");
    for scope in ["private", "work", "public"] {
        schreibe(
            &format!("{scope}/pflege-log.md"),
            "# Pflegeprotokoll\n\nAppend-only.\n\n2026-10-01 | alt.md | Anfang | Test\n",
        );
    }
    schreibe(
        "private/projekte/homelab-plan.md",
        "---\ntitle: \"Homelab: Plan\"\ntype: projekt\nstatus: active\ncreated: 2026-10-01\nupdated: 2026-11-18\nverified: true\ntags: [homelab, docker]\n---\n# Homelab\nSiehe [[logs-begrenzen]].\n",
    );
    schreibe(
        "private/wissen/logs-begrenzen.md",
        "---\ntitle: Logs begrenzen\ntype: wissen\nstatus: draft\ncreated: 2026-10-01\nupdated: 2026-11-10\nverified: false\ntags:\n  - homelab\n  - logs\nfremd: [1, 2]\nstale_after: 2026-10-15\n---\nSetze max-size im Compose-Dienst.\nSiehe [[gibt-es-nicht]].\n\n> KONFLIKT (2026-11-18):\n> A sagt 30 s (Quelle: [[homelab-plan]]).\n> B sagt 10 s (Quelle: Lauf 2).\n> Entscheidung offen.\n\nEnde.\n",
    );
    for i in 1..=3 {
        schreibe(
            &format!("private/inbox/alt-{i}.md"),
            &format!(
                "---\ntitle: Alt {i}\ntype: inbox\nstatus: draft\ncreated: 2026-09-0{i}\nupdated: 2026-09-0{i}\nverified: false\ntags: [homelab]\n---\nText {i}.\n"
            ),
        );
    }
    schreibe(
        "work/wissen/proxy.md",
        "---\ntitle: Proxy\ntype: wissen\nstatus: draft\ncreated: 2026-10-01\nupdated: 2026-10-20\nverified: false\n---\nNur Port 443.\n",
    );
    schreibe(
        "public/wissen/oeffentlich.md",
        "---\ntitle: Oeffentliche Notiz\ntype: wissen\nstatus: active\ncreated: 2026-07-02\nupdated: 2026-07-02\nverified: true\n---\nOeffentlich.\n",
    );
    schreibe("private/daily/2026-11-21.md", "# Daily\nLogs besprochen.\n");
    fs::create_dir_all(home.join(".config/kalnor")).expect("Konfig");
    fs::write(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({"registry": wurzel.join("ai/environment.json")}).to_string(),
    )
    .expect("catalog");
    git_ok(&wurzel, &["init", "-b", "main"]);
    git_ok(&wurzel, &["config", "user.name", "Test User"]);
    git_ok(&wurzel, &["config", "user.email", "user@example.invalid"]);
    git_ok(&wurzel, &["config", "commit.gpgsign", "false"]);
    git_ok(&wurzel, &["add", "-A"]);
    git_ok(&wurzel, &["commit", "-m", "chore: Ausgang"]);
    wurzel
}

fn schreib_umfeld() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf, Server, String) {
    let (verz, daten, _cwd, home) = neues_umfeld();
    let wurzel = wissen_git_repo(&home);
    let server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    (verz, daten, home, wurzel, server, cookie)
}

fn notiz_lesen(server: &Server, cookie: &str, id: &str) -> Value {
    let q = id.replace('/', "%2F");
    json_antwort(get_cookie(
        server,
        cookie,
        &format!("/api/knowledge/note?id={q}"),
    ))
}

fn post_status(server: &Server, cookie: &str, pfad: &str, k: Value) -> (u16, Value) {
    let text = serde_json::to_string(&k).expect("JSON");
    let antwort = agent()
        .post(server.pfad_url(pfad).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie)
        .header("X-Kalnor", "1")
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .config()
        .http_status_as_error(false)
        .build()
        .send(text.as_str())
        .expect("POST");
    let status = antwort.status().as_u16();
    (status, json_antwort(antwort))
}

fn anzahl_commits(wurzel: &Path) -> usize {
    git_ok(wurzel, &["rev-list", "--count", "HEAD"])
        .parse()
        .expect("Zahl")
}

const LOGS: &str = "private/wissen/logs-begrenzen.md";

#[test]
fn wissen_speichern_committet_protokolliert_und_erkennt_konflikte() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    let n = notiz_lesen(&server, &cookie, LOGS);
    assert_eq!(n["writable"], true);
    let sha = n["sha256"].as_str().unwrap().to_owned();
    let vorher = anzahl_commits(&wurzel);
    let neu_text = n["text"].as_str().unwrap().replace("30 s", "10 s");
    // Speichern: 200, ein Commit, Kopf bleibt (unbekanntes Feld, Liste), updated gesetzt.
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": LOGS, "sha256": sha, "text": neu_text}),
    );
    assert_eq!(status, 200, "{a}");
    assert_eq!(anzahl_commits(&wurzel), vorher + 1);
    let datei = fs::read_to_string(wurzel.join(LOGS)).unwrap();
    assert!(datei.contains("fremd: [1, 2]") && datei.contains("  - homelab\n  - logs"));
    assert!(datei.contains(&format!("updated: {}", heute_iso())));
    assert!(datei.contains("B sagt 10 s") && !datei.contains("A sagt 30 s"));
    assert_eq!(a["sha256"], sha256_hex(datei.as_bytes()));
    assert_eq!(a["commit"], git_ok(&wurzel, &["rev-parse", "HEAD"]));
    let msg = git_ok(&wurzel, &["log", "-1", "--format=%B"]);
    assert!(
        msg.starts_with("docs(wissen): korrigiere logs-begrenzen"),
        "{msg}"
    );
    assert!(msg.is_ascii() && msg.contains("Kalnor-Werkbuch: Handlung durch Nutzer"));
    let log = fs::read_to_string(wurzel.join("private/pflege-log.md")).unwrap();
    let zeile = log.lines().last().unwrap();
    assert!(
        zeile.starts_with(&format!(
            "{} | wissen/logs-begrenzen.md | Text korrigiert",
            heute_iso()
        )),
        "{zeile}"
    );
    assert!(log.contains("2026-10-01 | alt.md"), "append-only");
    assert_eq!(
        git_ok(&wurzel, &["status", "--porcelain"]),
        "",
        "Baum sauber"
    );
    // Konflikt: alte Pruefsumme.
    let (status, k) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": LOGS, "sha256": sha, "text": "Eigener Text\n"}),
    );
    assert_eq!(status, 409);
    assert_eq!(k["error"], "Modified in the meantime");
    assert_eq!(k["code"], "changed");
    assert!(
        k["current"]["text"]
            .as_str()
            .unwrap()
            .contains("B sagt 10 s")
    );
    assert_eq!(
        fs::read_to_string(wurzel.join(LOGS)).unwrap(),
        datei,
        "nichts ueberschrieben"
    );
    // Keine Aenderung: kein Commit.
    let n2 = notiz_lesen(&server, &cookie, LOGS);
    let (status, u) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": LOGS, "sha256": n2["sha256"], "text": n2["text"]}),
    );
    assert_eq!((status, &u["unchanged"]), (200, &Value::Bool(true)));
    assert_eq!(anzahl_commits(&wurzel), vorher + 1);
    // Archiv, Tagesnotiz und Pfadtricks lassen sich nicht schreiben.
    for id in [
        "private/daily/2026-11-21.md",
        "private/../etc/x.md",
        "private/_meta/x.md",
        "private/pflege-log.md",
    ] {
        let (status, _) = post_status(
            &server,
            &cookie,
            "/api/knowledge/save",
            serde_json::json!({"id": id, "sha256": "x", "text": "x"}),
        );
        assert_eq!(status, 400, "{id}");
    }
    // Zu grosser Koerper, falsche Felder.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": LOGS, "sha256": n2["sha256"], "text": n2["text"], "extra": 1}),
    );
    assert_eq!(status, 400);
    assert_eq!(anzahl_commits(&wurzel), vorher + 1);
    server.stoppen();
}

#[test]
fn wissen_schreiben_lehnt_bei_fremdem_zweig_und_offenen_aenderungen_ab() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    let n = notiz_lesen(&server, &cookie, LOGS);
    let sha = n["sha256"].as_str().unwrap().to_owned();
    let vorher = anzahl_commits(&wurzel);
    let speichern = |text: &str| {
        post_status(
            &server,
            &cookie,
            "/api/knowledge/save",
            serde_json::json!({"id": LOGS, "sha256": sha, "text": text}),
        )
    };
    // Fremder Zweig.
    git_ok(&wurzel, &["checkout", "-b", "feat/anderes"]);
    let (status, a) = speichern("Neu\n");
    assert_eq!(status, 423, "{a}");
    assert_eq!(a["code"], "repo_branch");
    assert!(a["error"].as_str().unwrap().contains("feat/anderes"), "{a}");
    assert!(a["error"].as_str().unwrap().contains("retry later"));
    // Auch Festhalten und Bestaetigen lehnen ab.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": LOGS, "sha256": sha}),
    );
    assert_eq!(status, 423);
    git_ok(&wurzel, &["checkout", "main"]);
    // Offene Aenderung im Protokoll.
    let log = wurzel.join("private/pflege-log.md");
    let log_alt = fs::read(&log).unwrap();
    let mut fremd = log_alt.clone();
    fremd.extend_from_slice(b"fremde Zeile\n");
    fs::write(&log, &fremd).unwrap();
    let (status, a) = speichern("Neu\n");
    assert_eq!(status, 423);
    assert_eq!(a["code"], "repo_dirty");
    assert!(
        a["error"].as_str().unwrap().contains("pflege-log.md"),
        "{a}"
    );
    assert_eq!(
        fs::read(&log).unwrap(),
        fremd,
        "fremde Aenderung unangetastet"
    );
    fs::write(&log, &log_alt).unwrap();
    // Offene Aenderung in der Notiz selbst.
    let notiz = wurzel.join(LOGS);
    let alt = fs::read(&notiz).unwrap();
    let mut fremd = alt.clone();
    fremd.extend_from_slice(b"Agentenzeile\n");
    fs::write(&notiz, &fremd).unwrap();
    let (status, a) = speichern("Neu\n");
    assert_eq!(status, 423);
    assert!(a["error"].as_str().unwrap().contains("dieser Notiz"), "{a}");
    fs::write(&notiz, &alt).unwrap();
    assert_eq!(anzahl_commits(&wurzel), vorher);
    // Fremde offene Aenderung an anderer Stelle stoert nicht und wird nie mitcommittet.
    let andere = wurzel.join("private/inbox/alt-1.md");
    let mut fremd = fs::read(&andere).unwrap();
    fremd.extend_from_slice(b"offen\n");
    fs::write(&andere, &fremd).unwrap();
    fs::write(wurzel.join("private/inbox/neu-untracked.md"), "x\n").unwrap();
    let (status, a) = speichern("Neu\n");
    assert_eq!(status, 200, "{a}");
    let geaendert = git_ok(&wurzel, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(
        geaendert.lines().collect::<Vec<_>>(),
        ["private/pflege-log.md", LOGS]
    );
    assert_eq!(fs::read(&andere).unwrap(), fremd);
    let st = git_ok(&wurzel, &["status", "--porcelain"]);
    assert!(
        st.contains("alt-1.md") && st.contains("neu-untracked.md"),
        "{st}"
    );
    // Laufender Git-Vorgang.
    fs::write(
        wurzel.join(".git/MERGE_HEAD"),
        "0000000000000000000000000000000000000000\n",
    )
    .unwrap();
    let n3 = notiz_lesen(&server, &cookie, LOGS);
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": LOGS, "sha256": n3["sha256"], "text": "Zwei\n"}),
    );
    assert_eq!((status, a["code"].as_str()), (423, Some("repo_busy")));
    server.stoppen();
}

#[test]
fn wissen_schreiben_weist_geheimnisse_und_kein_repo_ab() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    let n = notiz_lesen(&server, &cookie, LOGS);
    let vorher = anzahl_commits(&wurzel);
    let alt = fs::read(wurzel.join(LOGS)).unwrap();
    let geheim = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    for text in [
        format!("Token {geheim} gehoert nie hierher.\n"),
        "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n".to_owned(),
        "id AKIAABCDEFGHIJKLMNOP ende\n".to_owned(),
    ] {
        let (status, a) = post_status(
            &server,
            &cookie,
            "/api/knowledge/save",
            serde_json::json!({"id": LOGS, "sha256": n["sha256"], "text": text}),
        );
        assert_eq!(status, 422, "{a}");
        assert_eq!(a["code"], "secret");
        assert!(
            !a.to_string().contains(geheim),
            "Wert wird nie zurueckgegeben"
        );
    }
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/create",
        serde_json::json!({"title": "T", "text": format!("x {geheim}"), "visibility": "privat"}),
    );
    assert_eq!((status, a["code"].as_str()), (422, Some("secret")));
    assert_eq!(anzahl_commits(&wurzel), vorher);
    assert_eq!(fs::read(wurzel.join(LOGS)).unwrap(), alt);
    assert_eq!(git_ok(&wurzel, &["status", "--porcelain"]), "");
    server.stoppen();
}

#[test]
fn wissen_bestaetigen_einzeln_und_seit_bestaetigung_geaendert() {
    let (_verz, daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    let id = "private/inbox/alt-1.md";
    let n = notiz_lesen(&server, &cookie, id);
    assert_eq!(n["state"], "entwurf");
    // Nie fuer mehrere: Listen werden nicht angenommen.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"ids": [id, "private/inbox/alt-2.md"], "sha256": n["sha256"]}),
    );
    assert_eq!(status, 400);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": [id, "private/inbox/alt-2.md"], "sha256": n["sha256"]}),
    );
    assert_eq!(status, 400);
    // Bestaetigen mit falscher Pruefsumme: Konflikt, nichts geschrieben.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": id, "sha256": "0000"}),
    );
    assert_eq!(status, 409);
    // Bestaetigen.
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": id, "sha256": n["sha256"]}),
    );
    assert_eq!(status, 200, "{a}");
    let datei = fs::read_to_string(wurzel.join(id)).unwrap();
    assert!(
        datei.contains("verified: true") && datei.contains("status: active"),
        "{datei}"
    );
    assert!(datei.contains(&format!("updated: {}", heute_iso())));
    let n = notiz_lesen(&server, &cookie, id);
    assert_eq!(n["state"], "bestaetigt");
    assert_eq!(n["confirmed_on"], heute_iso());
    assert_eq!(n["changed_since_confirmation"], false);
    let store = fs::read_to_string(daten.join("wissen/bestaetigt.v1.json")).unwrap();
    assert!(store.contains(&sha256_hex(datei.as_bytes())) && store.contains(id));
    assert_eq!(
        modus(&daten.join("wissen/bestaetigt.v1.json")) & 0o777,
        0o600
    );
    let log = fs::read_to_string(wurzel.join("private/pflege-log.md")).unwrap();
    assert!(log.contains("inbox/alt-1.md | Notiz bestätigt"));
    // Zweites Bestaetigen derselben Fassung: nichts zu tun.
    let (status, u) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": id, "sha256": n["sha256"]}),
    );
    assert_eq!((status, &u["unchanged"]), (200, &Value::Bool(true)));
    // Eigene Korrektur einer bestaetigten Fassung bleibt bestaetigt.
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": id, "sha256": n["sha256"], "text": "Neuer Text 1.\n"}),
    );
    assert_eq!((status, &a["confirmed"]), (200, &Value::Bool(true)), "{a}");
    let n = notiz_lesen(&server, &cookie, id);
    assert_eq!(n["state"], "bestaetigt");
    assert_eq!(n["changed_since_confirmation"], false);
    // Fremde Aenderung (Agent, Obsidian, anderer Rechner): seit Bestaetigung geaendert.
    let mut fremd = fs::read_to_string(wurzel.join(id)).unwrap();
    fremd.push_str("Agent ergaenzt.\n");
    fs::write(wurzel.join(id), fremd).unwrap();
    git_ok(&wurzel, &["commit", "-am", "chore: fremd"]);
    let n = notiz_lesen(&server, &cookie, id);
    assert_eq!(n["state"], "bestaetigt");
    assert_eq!(n["changed_since_confirmation"], true);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/knowledge"));
    let zeile = liste["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == id)
        .unwrap();
    assert_eq!(zeile["changed_since_confirmation"], true);
    // Eigene Korrektur einer Fassung mit fremder Aenderung: Bestaetigung entfaellt.
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": id, "sha256": n["sha256"], "text": "Text, neu gefasst.\n"}),
    );
    assert_eq!((status, &a["confirmed"]), (200, &Value::Bool(false)), "{a}");
    let n = notiz_lesen(&server, &cookie, id);
    assert_eq!(n["state"], "entwurf");
    // Offener Widerspruch: Bestaetigen geht nicht.
    let l = notiz_lesen(&server, &cookie, LOGS);
    assert_eq!(l["conflicts"].as_array().unwrap().len(), 1);
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": LOGS, "sha256": l["sha256"]}),
    );
    assert_eq!(status, 400, "{a}");
    assert!(a["error"].as_str().unwrap().contains("conflict"));
    server.stoppen();
}

#[test]
fn wissen_festhalten_mit_beiden_knoepfen_und_sichtbarkeit() {
    let (_verz, daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    // „Festhalten“: Entwurf in der Inbox.
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/create",
        serde_json::json!({
            "title": "Logs der Testdienste: Größe \"begrenzen\"",
            "text": "Die Logs liegen in einem eigenen Volume.",
            "visibility": "privat",
            "project": "Homelab",
            "origin": "Antwort von Claude, Lauf 3",
        }),
    );
    assert_eq!(status, 200, "{a}");
    let id = a["id"].as_str().unwrap().to_owned();
    assert_eq!(
        id,
        "private/inbox/logs-der-testdienste-groesse-begrenzen.md"
    );
    let datei = fs::read_to_string(wurzel.join(&id)).unwrap();
    assert!(datei.starts_with(
        "---\ntitle: \"Logs der Testdienste: Größe 'begrenzen'\"\ntype: inbox\nstatus: draft\n"
    ));
    assert!(datei.contains("verified: false") && datei.contains("projekt: homelab"));
    assert!(
        datei.contains("sources: [\"kalnor-werkbuch:")
            && datei.contains("Antwort von Claude, Lauf 3")
    );
    assert!(datei.ends_with("---\nDie Logs liegen in einem eigenen Volume.\n"));
    let n = notiz_lesen(&server, &cookie, &id);
    assert_eq!(n["state"], "entwurf");
    assert_eq!(n["project"], "homelab");
    assert_eq!(n["project_set"], true);
    let msg = git_ok(&wurzel, &["log", "-1", "--format=%s"]);
    assert_eq!(
        msg,
        "docs(wissen): halte fest logs-der-testdienste-groesse-begrenzen"
    );
    let log = fs::read_to_string(wurzel.join("private/pflege-log.md")).unwrap();
    assert!(log.contains(
        "inbox/logs-der-testdienste-groesse-begrenzen.md | Neue Notiz festgehalten (Entwurf)"
    ));
    assert!(!daten.join("wissen/bestaetigt.v1.json").exists());
    // „Festhalten und bestaetigen“: gleich bestaetigt, Vermerk mit Pruefsumme der Fassung.
    let (status, b) = post_status(
        &server,
        &cookie,
        "/api/knowledge/create",
        serde_json::json!({
            "title": "Logs der Testdienste: Größe \"begrenzen\"",
            "text": "Zweite Notiz.",
            "visibility": "privat",
            "confirm": true,
        }),
    );
    assert_eq!(status, 200, "{b}");
    assert_eq!(
        b["id"], "private/inbox/logs-der-testdienste-groesse-begrenzen-2.md",
        "Kollision"
    );
    let datei2 = fs::read_to_string(wurzel.join(b["id"].as_str().unwrap())).unwrap();
    assert!(datei2.contains("verified: true") && datei2.contains("status: active"));
    let n2 = notiz_lesen(&server, &cookie, b["id"].as_str().unwrap());
    assert_eq!(n2["state"], "bestaetigt");
    assert_eq!(n2["changed_since_confirmation"], false);
    assert!(
        fs::read_to_string(daten.join("wissen/bestaetigt.v1.json"))
            .unwrap()
            .contains(&sha256_hex(datei2.as_bytes()))
    );
    // Sichtbarkeit: breiter nur mit ausdruecklicher Erweiterung, im passenden Scope.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/create",
        serde_json::json!({"title": "Firma", "text": "x", "visibility": "firma"}),
    );
    assert_eq!(status, 400);
    let (status, f) = post_status(
        &server,
        &cookie,
        "/api/knowledge/create",
        serde_json::json!({"title": "Firma", "text": "x", "visibility": "firma", "expanded": true}),
    );
    assert_eq!(
        (status, f["id"].as_str()),
        (200, Some("work/inbox/firma.md"))
    );
    let (status, o) = post_status(
        &server,
        &cookie,
        "/api/knowledge/create",
        serde_json::json!({"title": "Oeffentlich", "text": "x", "visibility": "oeffentlich", "expanded": true}),
    );
    assert_eq!(
        (status, o["id"].as_str()),
        (200, Some("public/inbox/oeffentlich.md"))
    );
    assert!(
        fs::read_to_string(wurzel.join("work/pflege-log.md"))
            .unwrap()
            .contains("inbox/firma.md")
    );
    for schlecht in [
        serde_json::json!({"title": "", "text": "x", "visibility": "privat"}),
        serde_json::json!({"title": "T", "text": "  ", "visibility": "privat"}),
        serde_json::json!({"title": "T", "text": "x", "visibility": "geheim"}),
        serde_json::json!({"title": "T", "text": "x", "visibility": "privat", "project": "a b"}),
    ] {
        let (status, _) = post_status(&server, &cookie, "/api/knowledge/create", schlecht);
        assert_eq!(status, 400);
    }
    // INDEX wurde neu erzeugt (Fake-Skript, wenn python3 da ist).
    if Command::new("python3").arg("--version").output().is_ok() {
        let index = fs::read_to_string(wurzel.join("INDEX.md")).unwrap();
        assert!(
            index.contains("private/inbox/logs-der-testdienste-groesse-begrenzen.md"),
            "{index}"
        );
        let geaendert = git_ok(&wurzel, &["show", "--name-only", "--format=", "HEAD~2"]);
        assert!(geaendert.contains("INDEX.md"), "{geaendert}");
    }
    assert_eq!(git_ok(&wurzel, &["status", "--porcelain"]), "");
    server.stoppen();
}

#[test]
fn wissen_widerspruch_klaeren_und_zuordnung_setzen() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    let n = notiz_lesen(&server, &cookie, LOGS);
    let b = &n["conflicts"][0];
    assert_eq!(b["date"], "2026-11-18");
    assert_eq!(b["a"]["text"], "30 s (Quelle: [[homelab-plan]]).");
    assert_eq!(b["a"]["source"], "[[homelab-plan]]");
    assert_eq!(b["b"]["source"], "Lauf 2");
    assert_eq!(n["conflict"], true);
    // Ungueltiger Block und Auswahl.
    for k in [
        serde_json::json!({"id": LOGS, "sha256": n["sha256"], "block": 3, "choice": "a"}),
        serde_json::json!({"id": LOGS, "sha256": n["sha256"], "block": 0, "choice": "c"}),
        serde_json::json!({"id": LOGS, "sha256": n["sha256"], "block": 0, "choice": "neu"}),
    ] {
        let (status, _) = post_status(&server, &cookie, "/api/knowledge/resolve", k);
        assert_eq!(status, 400);
    }
    // B gilt: Block ersetzt, andere Aussage im Protokoll.
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/resolve",
        serde_json::json!({"id": LOGS, "sha256": n["sha256"], "block": 0, "choice": "b"}),
    );
    assert_eq!(status, 200, "{a}");
    let datei = fs::read_to_string(wurzel.join(LOGS)).unwrap();
    assert!(
        !datei.contains("KONFLIKT") && datei.contains("\n10 s (Quelle: Lauf 2).\n\nEnde."),
        "{datei}"
    );
    let n2 = notiz_lesen(&server, &cookie, LOGS);
    assert_eq!(n2["conflict"], false);
    assert_eq!(n2["conflicts"].as_array().unwrap().len(), 0);
    let log = fs::read_to_string(wurzel.join("private/pflege-log.md")).unwrap();
    let zeile = log.lines().last().unwrap();
    assert!(
        zeile.contains("Widerspruch geklärt: B gilt")
            && zeile.contains("30 s (Quelle: [[homelab-plan]])."),
        "{zeile}"
    );
    assert_eq!(
        git_ok(&wurzel, &["log", "-1", "--format=%s"]),
        "docs(wissen): klaere widerspruch in logs-begrenzen"
    );
    // Nach der Klaerung ist Bestaetigen moeglich.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": LOGS, "sha256": n2["sha256"]}),
    );
    assert_eq!(status, 200);
    // Neu formulieren (zweite Notiz mit freiem Block).
    let frei = "private/wissen/frei.md";
    fs::write(
        wurzel.join(frei),
        "---\ntitle: Frei\ntype: wissen\nstatus: draft\ncreated: 2026-10-01\nupdated: 2026-10-02\nverified: false\n---\nVor.\n> KONFLIKT: Anleitung nennt X, Praxis Y.\nNach.\n",
    )
    .unwrap();
    git_ok(&wurzel, &["add", frei]);
    git_ok(&wurzel, &["commit", "-m", "chore: frei"]);
    let f = notiz_lesen(&server, &cookie, frei);
    assert!(f["conflicts"][0]["a"].is_null());
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/resolve",
        serde_json::json!({"id": frei, "sha256": f["sha256"], "block": 0, "choice": "neu", "text": "Es gilt X, in der Praxis Y.\nZweite Zeile."}),
    );
    assert_eq!(status, 200, "{a}");
    assert!(
        fs::read_to_string(wurzel.join(frei))
            .unwrap()
            .ends_with("---\nVor.\nEs gilt X, in der Praxis Y.\nZweite Zeile.\nNach.\n")
    );
    // Gehoert zu: setzt das Feld projekt, Leerwert entfernt es.
    let f = notiz_lesen(&server, &cookie, frei);
    assert_eq!(f["project_set"], false);
    let (status, p) = post_status(
        &server,
        &cookie,
        "/api/knowledge/project",
        serde_json::json!({"id": frei, "sha256": f["sha256"], "project": "Homelab"}),
    );
    assert_eq!(status, 200, "{p}");
    assert!(
        fs::read_to_string(wurzel.join(frei))
            .unwrap()
            .contains("\nprojekt: homelab\n")
    );
    let f = notiz_lesen(&server, &cookie, frei);
    assert_eq!(
        (f["project"].as_str(), f["project_set"].as_bool()),
        (Some("homelab"), Some(true))
    );
    let (status, u) = post_status(
        &server,
        &cookie,
        "/api/knowledge/project",
        serde_json::json!({"id": frei, "sha256": f["sha256"], "project": "homelab"}),
    );
    assert_eq!((status, &u["unchanged"]), (200, &Value::Bool(true)));
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/project",
        serde_json::json!({"id": frei, "sha256": f["sha256"], "project": ""}),
    );
    assert_eq!(status, 200);
    assert!(
        !fs::read_to_string(wurzel.join(frei))
            .unwrap()
            .contains("projekt:")
    );
    server.stoppen();
}

#[test]
fn wissen_durchsicht_portion_hinweise_und_spaeter() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    // 12 weitere Entwuerfe, damit die Portion greift.
    for i in 10..22 {
        let pfad = wurzel.join(format!("private/inbox/massen-{i}.md"));
        fs::write(
            pfad,
            format!("---\ntitle: Massen {i}\ntype: inbox\nstatus: draft\ncreated: 2026-10-{i}\nupdated: 2026-10-{i}\nverified: false\n---\nText.\n"),
        )
        .unwrap();
    }
    git_ok(&wurzel, &["add", "-A"]);
    git_ok(&wurzel, &["commit", "-m", "chore: massen"]);
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(r["portion"], 10);
    assert_eq!(r["counts"]["conflicts"], 1);
    assert_eq!(r["counts"]["changed"], 0);
    // Entwuerfe: 3 alt, 12 massen, proxy, logs (Widerspruch zaehlt dort) -> Bestand ohne Widerspruch.
    assert_eq!(r["counts"]["drafts"], 3 + 12 + 1);
    let items = r["items"].as_array().unwrap();
    assert_eq!(items.len(), 1 + 10, "Widerspruch plus Portion");
    assert_eq!(items[0]["id"], LOGS, "Widerspruch zuerst");
    assert_eq!(items[0]["why"], "Open conflict");
    let hinweise = items[0]["hints"].as_array().unwrap();
    let h: Vec<&str> = hinweise.iter().map(|x| x.as_str().unwrap()).collect();
    assert!(
        h.iter().any(|x| x.starts_with("Review date overdue by ")),
        "{h:?}"
    );
    assert!(h.contains(&"1 broken link"), "{h:?}");
    assert!(h.contains(&"Open conflict"));
    assert_eq!(items[1]["why"], "Draft, never confirmed");
    // Die Reihenfolge im Rest: aelteste zuerst.
    assert_eq!(items[1]["id"], "private/inbox/alt-1.md");
    assert_eq!(r["line"]["stock"], 10);
    // Portion 25 und alle, ungueltig abgelehnt, gespeichert.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/review/settings",
        serde_json::json!({"portion": "7"}),
    );
    assert_eq!(status, 400);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/review/settings",
        serde_json::json!({"portion": "25"}),
    );
    assert_eq!(status, 200);
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(
        (r["portion"].as_u64(), r["items"].as_array().unwrap().len()),
        (Some(25), 1 + 16)
    );
    post_status(
        &server,
        &cookie,
        "/api/knowledge/review/settings",
        serde_json::json!({"portion": "alle"}),
    );
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(
        (r["portion"].as_u64(), r["items"].as_array().unwrap().len()),
        (Some(0), 1 + 16)
    );
    post_status(
        &server,
        &cookie,
        "/api/knowledge/review/settings",
        serde_json::json!({"portion": "10"}),
    );
    // Projektumfang.
    let r = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/knowledge/review?project=homelab",
    ));
    let ids: Vec<&str> = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap())
        .collect();
    assert!(
        ids.contains(&LOGS)
            && ids.contains(&"private/inbox/alt-1.md")
            && !ids.contains(&"work/wissen/proxy.md"),
        "{ids:?}"
    );
    assert_eq!(r["scope"], "homelab");
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/later",
        serde_json::json!({"id": "x"}),
    );
    assert_eq!(status, 400);
    // Spaeter: 30 Tage, verschwindet aus der Schlange, Rueckgaengig bringt sie zurueck.
    let (status, s) = post_status(
        &server,
        &cookie,
        "/api/knowledge/later",
        serde_json::json!({"id": "private/inbox/alt-1.md", "review": true}),
    );
    assert_eq!(status, 200, "{s}");
    let bis = s["until"].as_str().unwrap().to_owned();
    let erwartet = (time::OffsetDateTime::now_utc().date() + time::Duration::days(30)).to_string();
    assert_eq!(bis, erwartet);
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(r["counts"]["postponed"], 1);
    assert_eq!(r["done_today"], 1);
    assert_eq!(r["line"]["stock"], 9, "Tagesportion 10 minus 1 erledigt");
    assert!(
        !r["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["id"] == "private/inbox/alt-1.md")
    );
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/knowledge"));
    let z = liste["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == "private/inbox/alt-1.md")
        .unwrap();
    assert_eq!(z["later_until"], bis);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/later",
        serde_json::json!({"id": "private/inbox/alt-1.md", "undo": true, "review": true}),
    );
    assert_eq!(status, 200);
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(
        (r["counts"]["postponed"].as_u64(), r["done_today"].as_u64()),
        (Some(0), Some(0))
    );
    // Bestaetigen und Verwerfen mit review-Kennzeichen zaehlen die Tagesportion.
    let n = notiz_lesen(&server, &cookie, "private/inbox/alt-2.md");
    post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": "private/inbox/alt-2.md", "sha256": n["sha256"], "review": true}),
    );
    let n = notiz_lesen(&server, &cookie, "private/inbox/alt-3.md");
    post_status(
        &server,
        &cookie,
        "/api/knowledge/discard",
        serde_json::json!({"id": "private/inbox/alt-3.md", "sha256": n["sha256"], "review": true}),
    );
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(r["done_today"], 2);
    // Der Wissensstand schreibt nichts ins Wissens-Repo ausser den Handlungen: Baum sauber.
    assert_eq!(git_ok(&wurzel, &["status", "--porcelain"]), "");
    server.stoppen();
}

#[test]
fn wissen_verwerfen_archiviert_und_rueckgaengig_stellt_her() {
    let (_verz, daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    let id = "private/inbox/alt-2.md";
    let n = notiz_lesen(&server, &cookie, id);
    let vorher = fs::read(wurzel.join(id)).unwrap();
    let anfang = git_ok(&wurzel, &["rev-parse", "HEAD"]);
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/discard",
        serde_json::json!({"id": id, "sha256": n["sha256"]}),
    );
    assert_eq!(
        status,
        200,
        "{a} {}",
        fs::read_to_string(audit_pfad(&daten)).unwrap_or_default()
    );
    assert_eq!(a["archived_id"], "private/archiv/alt-2.md");
    assert!(!wurzel.join(id).exists(), "nicht mehr an alter Stelle");
    let archiv = fs::read_to_string(wurzel.join("private/archiv/alt-2.md")).unwrap();
    assert!(
        archiv.contains("status: deprecated") && archiv.contains("Text 2."),
        "nichts geloescht"
    );
    let k = notiz_lesen(&server, &cookie, "private/archiv/alt-2.md");
    assert_eq!(k["kind"], "archiv");
    assert_eq!(k["writable"], false);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": "private/archiv/alt-2.md", "sha256": k["sha256"], "text": "x"}),
    );
    assert_eq!(status, 400, "Archiv ist nur lesbar");
    if Command::new("python3").arg("--version").output().is_ok() {
        assert!(
            !fs::read_to_string(wurzel.join("INDEX.md"))
                .unwrap()
                .contains("private/inbox/alt-2.md")
        );
    }
    // Rueckgaengig per revert des eigenen Commits.
    let undo = a["commit"].as_str().unwrap();
    let (status, u) = post_status(
        &server,
        &cookie,
        "/api/knowledge/undo",
        serde_json::json!({"commit": undo}),
    );
    assert_eq!(status, 200, "{u}");
    assert_eq!(
        fs::read(wurzel.join(id)).unwrap(),
        vorher,
        "bytegleich zurueck"
    );
    assert!(!wurzel.join("private/archiv/alt-2.md").exists());
    let msg = git_ok(&wurzel, &["log", "-1", "--format=%s"]);
    assert_eq!(msg, "docs(wissen): nimm Aenderung an alt-2 zurueck");
    let log = fs::read_to_string(wurzel.join("private/pflege-log.md")).unwrap();
    assert!(
        log.contains("Notiz verworfen, archiviert")
            && log
                .lines()
                .last()
                .unwrap()
                .contains("Handlung zurückgenommen"),
        "append-only: {log}"
    );
    assert_eq!(git_ok(&wurzel, &["status", "--porcelain"]), "");
    assert_ne!(git_ok(&wurzel, &["rev-parse", "HEAD"]), anfang);
    // Rueckgaengig fuer Bestaetigen stellt den Vermerk wieder her.
    let n = notiz_lesen(&server, &cookie, id);
    let (_, b) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": id, "sha256": n["sha256"]}),
    );
    assert!(
        fs::read_to_string(daten.join("wissen/bestaetigt.v1.json"))
            .unwrap()
            .contains(id)
    );
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/undo",
        serde_json::json!({"commit": b["commit"]}),
    );
    assert_eq!(status, 200);
    assert!(
        !fs::read_to_string(daten.join("wissen/bestaetigt.v1.json"))
            .unwrap()
            .contains(id)
    );
    assert_eq!(notiz_lesen(&server, &cookie, id)["state"], "entwurf");
    // Rueckgaengig, nachdem sich die Notiz seither geaendert hat: abgelehnt, nichts ueberschrieben.
    let n = notiz_lesen(&server, &cookie, id);
    let (_, s1) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": id, "sha256": n["sha256"], "text": "Eins.\n"}),
    );
    let n = notiz_lesen(&server, &cookie, id);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": id, "sha256": n["sha256"], "text": "Zwei.\n"}),
    );
    assert_eq!(status, 200);
    let (status, u) = post_status(
        &server,
        &cookie,
        "/api/knowledge/undo",
        serde_json::json!({"commit": s1["commit"]}),
    );
    assert_eq!(status, 409, "{u}");
    assert!(
        u["error"]
            .as_str()
            .unwrap()
            .starts_with("Undo is not possible")
    );
    assert!(
        fs::read_to_string(wurzel.join(id))
            .unwrap()
            .contains("Zwei.")
    );
    // Fremde Commits und unbekannte Kennungen lassen sich nie zuruecknehmen.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/undo",
        serde_json::json!({"commit": anfang}),
    );
    assert_eq!(
        status, 400,
        "Ausgangscommit ist keine Handlung aus dem Werkbuch"
    );
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/undo",
        serde_json::json!({"commit": "abc"}),
    );
    assert_eq!(status, 400);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/undo",
        serde_json::json!({"commit": "0".repeat(40)}),
    );
    assert_eq!(status, 400);
    server.stoppen();
}

#[test]
fn wissen_schreibrouten_brauchen_anmeldung_und_begrenzen_den_koerper() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    for pfad in [
        "/api/knowledge/save",
        "/api/knowledge/confirm",
        "/api/knowledge/discard",
        "/api/knowledge/discard-batch",
        "/api/knowledge/resolve",
        "/api/knowledge/project",
        "/api/knowledge/create",
        "/api/knowledge/undo",
        "/api/knowledge/later",
        "/api/knowledge/review/settings",
    ] {
        let ohne = agent()
            .post(server.pfad_url(pfad).as_str())
            .header("Host", &format!("kalnor.localhost:{}", server.port))
            .header("X-Kalnor", "1")
            .header("Origin", server.origin().as_str())
            .header("Content-Type", "application/json")
            .config()
            .http_status_as_error(false)
            .build()
            .send("{}")
            .expect("POST ohne Cookie");
        assert_eq!(ohne.status().as_u16(), 401, "{pfad}");
        let fremd = post_json_origin(&server, &cookie, pfad, "http://boese.example");
        let _ = fremd;
    }
    let n = notiz_lesen(&server, &cookie, LOGS);
    let gross = "x".repeat(2 * 1024 * 1024);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": LOGS, "sha256": n["sha256"], "text": gross}),
    );
    assert_eq!(status, 413);
    // Knapp unter der Notizgrenze geht, darueber wird abgelehnt.
    let zu_gross = "y".repeat(1_100_000);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": LOGS, "sha256": n["sha256"], "text": zu_gross}),
    );
    assert_eq!(status, 400);
    assert_eq!(git_ok(&wurzel, &["status", "--porcelain"]), "");
    server.stoppen();
}

#[test]
fn wissen_notiz_anhaenge_datenklasse_grenzen_und_detail() {
    let (_verz, daten, cwd, home) = neues_umfeld();
    let wurzel = wissen_git_repo(&home);
    // Zusaetzlich gesperrte Dateien + Symlink fuer Sicherheitspruefungen.
    fs::create_dir_all(wurzel.join("secrets")).unwrap();
    fs::write(wurzel.join("secrets/a.md"), "---\ntitle: S\n---\nGeheim\n").unwrap();
    fs::create_dir_all(wurzel.join("_meta")).unwrap();
    fs::write(wurzel.join("_meta/x.md"), "---\ntitle: M\n---\nMeta\n").unwrap();
    std::os::unix::fs::symlink(
        wurzel.join("secrets/a.md"),
        wurzel.join("public/wissen/link.md"),
    )
    .unwrap();

    let argumente = home.join("argumente.txt");
    let eingabe = home.join("stdin.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\ncat > \"$FAKE_STDIN\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
            ("FAKE_STDIN", eingabe.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);

    // 1. Entscheidung 1a: public + deepseek -> 202, Frontmatter abgestreift, stdin genutzt.
    let (status, ok_pub) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "deepseek",
            "cwd": cwd,
            "prompt": "Fasse oeffentlich zusammen",
            "access": "none",
            "notes": ["public/wissen/oeffentlich.md"]
        }),
    );
    assert_eq!(status, 202, "{ok_pub}");
    let stdin = fs::read_to_string(&eingabe).unwrap();
    assert!(stdin.contains("Oeffentlich."), "{stdin}");
    assert!(!stdin.contains("status: active"), "{stdin}");
    let args = fs::read_to_string(&argumente).unwrap();
    assert!(args.lines().any(|z| z == "--prompt-stdin"), "{args}");
    assert!(!args.contains("Oeffentlich."), "{args}");

    // 2. work & private mit deepseek / kimi -> 403 note_class_denied (auch mit attachments_external_ok: true).
    for backend in ["deepseek", "kimi"] {
        let (status, err) = post_status(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({
                "backend": backend,
                "cwd": cwd,
                "prompt": "Frage",
                "access": "none",
                "attachments_external_ok": true,
                "notes": [
                    "public/wissen/oeffentlich.md",
                    "work/wissen/proxy.md",
                    "private/wissen/logs-begrenzen.md"
                ]
            }),
        );
        assert_eq!(status, 403, "{backend}: {err}");
        assert_eq!(err["code"], "note_class_denied", "{err}");
        assert_eq!(
            err["blocked_ids"],
            serde_json::json!(["work/wissen/proxy.md", "private/wissen/logs-begrenzen.md"])
        );
    }
    let audit = fs::read_to_string(audit_pfad(&daten)).unwrap_or_default();
    assert!(
        !audit.contains("Logs begrenzen") && !audit.contains("Compose-Dienst"),
        "Audit darf keine Notiz-Titel oder Inhalte enthalten: {audit}"
    );

    // 3. work & private mit claude, codex, local -> 202 erlaubt.
    for backend in ["claude", "codex", "local"] {
        let (status, res) = post_status(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({
                "backend": backend,
                "cwd": cwd,
                "prompt": "Frage",
                "access": "none",
                "notes": ["work/wissen/proxy.md", "private/wissen/logs-begrenzen.md"]
            }),
        );
        assert_eq!(status, 202, "{backend}: {res}");
    }

    // 4. Recherche-Modus lehnt notes und withheld_notes ab (400 Bad Request).
    fs::create_dir_all(home.join(".config/kalnor")).unwrap();
    let (status_ein, _) = post_status(
        &server,
        &cookie,
        "/api/settings/research",
        serde_json::json!({"enabled": true}),
    );
    assert_eq!(status_ein, 200);
    for feld in ["notes", "withheld_notes"] {
        let (status, _) = post_status(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({
                "backend": "claude",
                "prompt": "Suche",
                "access": "none",
                "research_browser": true,
                feld: ["public/wissen/oeffentlich.md"]
            }),
        );
        assert_eq!(status, 400, "research_browser + {feld} muss 400 liefern");
    }

    // 5. Traversal, Symlink, Duplikate, > 10 Notizen -> abgelehnt.
    for bad in ["../secrets/a.md", "secrets/a.md", "_meta/x.md"] {
        let (status, _) = post_status(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend": "claude", "cwd": cwd, "prompt": "x", "access": "none", "notes": [bad]}),
        );
        assert_eq!(status, 400, "{bad}");
    }
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend": "claude", "cwd": cwd, "prompt": "x", "access": "none", "notes": ["public/wissen/link.md"]}),
    );
    assert_eq!(status, 404);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend": "claude", "cwd": cwd, "prompt": "x", "access": "none", "notes": ["public/wissen/oeffentlich.md", "public/wissen/oeffentlich.md"]}),
    );
    assert_eq!(status, 400);
    let elf: Vec<String> = (0..11).map(|i| format!("public/wissen/n{i}.md")).collect();
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend": "claude", "cwd": cwd, "prompt": "x", "access": "none", "notes": elf}),
    );
    assert_eq!(status, 400);

    // 6. Datei-Anhang + notes + withheld_notes auf deepseek -> withheld-Text nie im Prompt,
    //    erscheint aber verifiziert in detail_json und task bleibt sauber.
    let att_id = json_antwort(anhang_hochladen(
        &server,
        &cookie,
        "notiz.txt",
        b"Anhangtext",
    ))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, res) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "deepseek",
            "cwd": cwd,
            "prompt": "Fasse zusammen",
            "access": "none",
            "attachments": [att_id],
            "attachments_external_ok": true,
            "notes": ["public/wissen/oeffentlich.md"],
            "withheld_notes": ["private/wissen/logs-begrenzen.md"]
        }),
    );
    assert_eq!(status, 202, "{res}");
    let prompt_gesendet = fs::read_to_string(&eingabe).unwrap();
    assert!(prompt_gesendet.contains("Anhangtext"), "{prompt_gesendet}");
    assert!(
        prompt_gesendet.contains("Oeffentlich."),
        "{prompt_gesendet}"
    );
    assert!(
        !prompt_gesendet.contains("Setze max-size im Compose-Dienst."),
        "withheld_notes Text darf nie im Modell-Prompt landen: {prompt_gesendet}"
    );

    // Im Ledger als succeeded + TaskSubmitted ablegen (wie `kalnor run`), dann detail_json & follow-up pruefen.
    let session = "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    fs::create_dir_all(daten.join("sessions")).unwrap();
    fs::write(daten.join("sessions").join(format!("{session}.json")), "{}").unwrap();
    let speicher = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    let rid = RunId::parse("run_00000000000000000000000000000001").unwrap();
    speicher.anlegen(&rid).unwrap();
    lauf_in_zustand(&speicher, &rid, "succeeded");
    run_started_anhaengen(&speicher, &rid, "deepseek", Some(session), None, &cwd);
    task_submitted_anhaengen(&speicher, &rid, &prompt_gesendet, None);

    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{rid}")));
    assert_eq!(detail["task"], "Fasse zusammen");
    assert_eq!(detail["attachments"], serde_json::json!(["notiz.txt"]));
    assert_eq!(
        detail["notes"],
        serde_json::json!([{
            "id": "public/wissen/oeffentlich.md",
            "title": "Oeffentliche Notiz",
            "visibility": "oeffentlich"
        }])
    );
    assert_eq!(
        detail["withheld_notes"],
        serde_json::json!([{
            "id": "private/wissen/logs-begrenzen.md",
            "title": "Logs begrenzen",
            "visibility": "privat"
        }])
    );

    // 6b. "Ohne sie senden": nur withheld_notes auf deepseek -> 202, kein Notiztext in stdin,
    //     detail_json liefert trotzdem withheld_notes und sauberen task.
    let (status, res_only_withheld) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "deepseek",
            "cwd": cwd,
            "prompt": "Nur Frage ohne Notizen",
            "access": "none",
            "withheld_notes": ["private/wissen/logs-begrenzen.md"]
        }),
    );
    assert_eq!(status, 202, "{res_only_withheld}");
    let prompt_nur_withheld = fs::read_to_string(&eingabe).unwrap();
    assert!(!prompt_nur_withheld.contains("Setze max-size im Compose-Dienst."));
    assert!(!prompt_nur_withheld.contains("[Notiz "));
    let rid2 = RunId::parse("run_00000000000000000000000000000002").unwrap();
    speicher.anlegen(&rid2).unwrap();
    lauf_in_zustand(&speicher, &rid2, "succeeded");
    run_started_anhaengen(&speicher, &rid2, "deepseek", Some(session), None, &cwd);
    task_submitted_anhaengen(&speicher, &rid2, &prompt_nur_withheld, None);
    let detail2 = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{rid2}")));
    assert_eq!(detail2["task"], "Nur Frage ohne Notizen");
    assert!(detail2.get("notes").is_none());
    assert_eq!(
        detail2["withheld_notes"],
        serde_json::json!([{
            "id": "private/wissen/logs-begrenzen.md",
            "title": "Logs begrenzen",
            "visibility": "privat"
        }])
    );

    // 7. Follow-up auf deepseek-Lauf mit privater Notiz -> ebenfalls 403 note_class_denied; mit public -> 202.
    let (status, err) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/follow-up"),
        serde_json::json!({
            "prompt": "Nachfrage",
            "attachments_external_ok": true,
            "notes": ["private/wissen/logs-begrenzen.md"]
        }),
    );
    assert_eq!(status, 403, "{err}");
    assert_eq!(err["code"], "note_class_denied");
    let (status, ok_folge) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/follow-up"),
        serde_json::json!({
            "prompt": "Nachfrage oeffentlich",
            "notes": ["public/wissen/oeffentlich.md"]
        }),
    );
    assert_eq!(status, 202, "{ok_folge}");

    // 8. sources.json mit work.read: false -> work-Notiz abgelehnt (403).
    fs::create_dir_all(home.join(".config/kalnor")).unwrap();
    fs::write(
        home.join(".config/kalnor/sources.json"),
        serde_json::json!({
            "version": 1,
            "sources": {
                "public": {"read": true, "write": true, "root": wurzel},
                "work": {"read": false, "write": false, "root": wurzel},
                "private": {"read": true, "write": true, "root": wurzel}
            }
        })
        .to_string(),
    )
    .unwrap();
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": "x",
            "access": "none",
            "notes": ["work/wissen/proxy.md"]
        }),
    );
    assert_eq!(status, 403);

    server.stoppen();
}

#[test]
fn wissen_batch_later_und_discard_mit_undo() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();

    // 1. Batch-later + undo
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/later",
        serde_json::json!({
            "ids": ["private/inbox/alt-1.md", "private/inbox/alt-2.md"],
            "review": true
        }),
    );
    assert_eq!(status, 200, "{a}");
    assert_eq!(a["count"], 2);
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(r["counts"]["postponed"], 2);
    assert_eq!(r["done_today"], 2);

    let (status, u) = post_status(
        &server,
        &cookie,
        "/api/knowledge/later",
        serde_json::json!({
            "ids": ["private/inbox/alt-1.md", "private/inbox/alt-2.md"],
            "undo": true,
            "review": true
        }),
    );
    assert_eq!(status, 200, "{u}");
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(r["counts"]["postponed"], 0);
    assert_eq!(r["done_today"], 0);

    // Ungueltige Kombination id + ids -> 400
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/later",
        serde_json::json!({"id": "private/inbox/alt-1.md", "ids": ["private/inbox/alt-2.md"]}),
    );
    assert_eq!(status, 400);

    // 2. Batch-discard ueber zwei Scopes (private + work) -> genau ein Commit je Scope
    let id1 = "private/inbox/alt-1.md";
    let id2 = "private/inbox/alt-2.md";
    let id3 = "work/wissen/proxy.md";
    let b1 = fs::read(wurzel.join(id1)).unwrap();
    let b2 = fs::read(wurzel.join(id2)).unwrap();
    let b3 = fs::read(wurzel.join(id3)).unwrap();
    let n1 = notiz_lesen(&server, &cookie, id1);
    let n2 = notiz_lesen(&server, &cookie, id2);
    let n3 = notiz_lesen(&server, &cookie, id3);

    let commits_vorher = anzahl_commits(&wurzel);
    let (status, res) = post_status(
        &server,
        &cookie,
        "/api/knowledge/discard-batch",
        serde_json::json!({
            "items": [
                {"id": id1, "sha256": n1["sha256"]},
                {"id": id2, "sha256": n2["sha256"]},
                {"id": id3, "sha256": n3["sha256"]}
            ]
        }),
    );
    assert_eq!(status, 200, "{res}");
    assert_eq!(res["count"], 3);
    let commits = res["commits"].as_array().unwrap();
    assert_eq!(
        commits.len(),
        2,
        "genau ein Commit je betroffenem Scope: {res}"
    );
    assert_eq!(anzahl_commits(&wurzel), commits_vorher + 2);
    assert!(!wurzel.join(id1).exists());
    assert!(!wurzel.join(id2).exists());
    assert!(!wurzel.join(id3).exists());
    assert!(wurzel.join("private/archiv/alt-1.md").exists());
    assert!(wurzel.join("private/archiv/alt-2.md").exists());
    assert!(wurzel.join("work/archiv/proxy.md").exists());
    assert_eq!(git_ok(&wurzel, &["status", "--porcelain"]), "");

    // 3. Undo in umgekehrter Reihenfolge stellt alle 3 Notizen bytegleich wieder her
    for commit in commits.iter().rev() {
        let (status, u) = post_status(
            &server,
            &cookie,
            "/api/knowledge/undo",
            serde_json::json!({"commit": commit}),
        );
        assert_eq!(status, 200, "{u}");
    }
    assert_eq!(fs::read(wurzel.join(id1)).unwrap(), b1);
    assert_eq!(fs::read(wurzel.join(id2)).unwrap(), b2);
    assert_eq!(fs::read(wurzel.join(id3)).unwrap(), b3);
    assert!(!wurzel.join("private/archiv/alt-1.md").exists());
    assert!(!wurzel.join("private/archiv/alt-2.md").exists());
    assert!(!wurzel.join("work/archiv/proxy.md").exists());
    assert_eq!(git_ok(&wurzel, &["status", "--porcelain"]), "");

    server.stoppen();
}

/// Desktop-Chip, Server: `GET /api/settings/desktop` liest `desktop.v1.json` nur lesend und
/// fail-closed; der Body des Chips (desktop in mcp und mcp_write plus allow_risk) wird fuer claude
/// bei Zugriff Schreiben gestartet und als --mcp, --mcp-write, --mcp-allow-risk weitergereicht,
/// fuer die Klasse external (deepseek) abgelehnt.
#[test]
fn desktop_chip_route_liest_fail_closed_und_body_wird_geprueft_durchgereicht() {
    // claude (Broker) lehnt Datenordner unter /tmp ab: das Umfeld liegt unter target/tmp.
    let verzeichnis = tempfile::tempdir_in(tmp_basis_ausserhalb_tmp()).expect("Tempdir");
    let home = verzeichnis.path().join("home");
    let cwd = home.join("cwd");
    let daten = verzeichnis.path().join("daten");
    fs::create_dir_all(&cwd).expect("cwd anlegen");
    let schreibe = |pfad: PathBuf, text: String| {
        fs::create_dir_all(pfad.parent().expect("Elternordner")).expect("Ordner");
        fs::write(pfad, text).expect("Datei");
    };
    schreibe(
        home.join("wissen/ai/environment.json"),
        serde_json::json!({
            "repo_basis": home.join("repos"),
            "mcp": [{"name": "desktop", "agents": ["native"], "profile": ["desktop"],
                     "transport": "stdio", "command": "false", "hinweis": "Desktop."}]
        })
        .to_string(),
    );
    schreibe(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({"registry": home.join("wissen/ai/environment.json"), "profile": "desktop"})
            .to_string(),
    );
    let argumente = home.join("desktop-argumente.txt");
    let (mut server, _skript) =
        allgemein_server(&daten, &home, &argumente, &[("DEEPSEEK_API_KEY", "x")]);
    let cookie = anmelden(&server);
    // Ohne Datei: aus, leere Liste.
    let leer = json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"));
    assert_eq!(leer["enabled"], false);
    assert_eq!(leer["apps"], serde_json::json!([]));
    // Schalter aus: keine Liste. Schalter an: kleingeschriebene, exakte IDs, Muster fallen weg.
    let datei = home.join(".config/kalnor/desktop.v1.json");
    schreibe(
        datei.clone(),
        r#"{"desktop_bedienen": false, "allowlist": ["org.kde.kcalc"]}"#.to_owned(),
    );
    let aus = json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"));
    assert_eq!(aus["enabled"], false);
    schreibe(
        datei.clone(),
        r#"{"desktop_bedienen": true, "allowlist": ["org.kde.KCalc", "org.*", 7, ""]}"#.to_owned(),
    );
    let an = json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"));
    assert_eq!(an["enabled"], true);
    let ids = |w: &Value| -> Vec<String> {
        w["apps"]
            .as_array()
            .expect("apps")
            .iter()
            .filter(|a| a["state"] == "erlaubt")
            .map(|a| a["app_id"].as_str().expect("id").to_owned())
            .collect()
    };
    assert_eq!(ids(&an), ["org.kde.kcalc"], "Muster und Unsinn fallen weg");
    // Kaputte Datei: aus.
    schreibe(datei.clone(), "{kaputt".to_owned());
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"))["enabled"],
        false
    );
    // Kaputte Datei wird nie ueberschrieben: POST scheitert mit 409, Datei bleibt.
    let post = post_json(
        &server,
        &cookie,
        "/api/settings/desktop",
        serde_json::json!({"enabled": true}),
    );
    assert_eq!(post.status().as_u16(), 409);
    assert_eq!(fs::read_to_string(&datei).expect("lesen"), "{kaputt");
    // Ohne Datei bleibt die alte Allowlist-Datei im Modus allowlist (Abwaertskompatibilitaet).
    schreibe(
        datei.clone(),
        r#"{"desktop_bedienen": true, "allowlist": ["org.kde.kcalc"]}"#.to_owned(),
    );
    let alt = json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"));
    assert_eq!(alt["mode"], "allowlist");
    assert_eq!(ids(&alt), ["org.kde.kcalc"]);
    assert_eq!(alt["legacy"], true);
    // Body des Chips.
    let body = |backend: &str| {
        serde_json::json!({"backend": backend, "cwd": cwd, "prompt": "Rechne in kcalc",
            "access": "write", "mcp": ["desktop"], "mcp_write": ["desktop"], "allow_risk": true})
    };
    let ok = post_json(&server, &cookie, "/api/runs", body("claude"));
    assert_eq!(ok.status().as_u16(), 202, "{}", koerper(ok));
    let zeilen = argumente_zeilen(&argumente);
    assert!(zeilen_enthalten_paar(&zeilen, "--mcp", "desktop"));
    assert!(zeilen_enthalten_paar(&zeilen, "--mcp-write", "desktop"));
    assert!(zeilen.contains(&"--mcp-allow-risk".to_owned()));
    // Ohne allow_risk lehnt der Kern den nicht eingestuften Server ab (Chip setzt es nur mit Bestaetigung).
    let mut ohne = body("claude");
    ohne.as_object_mut().expect("Objekt").remove("allow_risk");
    assert_eq!(
        post_json(&server, &cookie, "/api/runs", ohne)
            .status()
            .as_u16(),
        400
    );
    // Klasse external bekommt den Server nie, auch nicht mit Bestaetigung.
    assert_eq!(
        post_json(&server, &cookie, "/api/runs", body("deepseek"))
            .status()
            .as_u16(),
        400
    );
    // Zustimmung je Auftrag: Dauer aus zeitlimit_s des Servers (aufgerundet), Standard 10.
    schreibe(
        datei.clone(),
        r#"{"desktop_bedienen": true, "allowlist": ["org.kde.kcalc"]}"#.to_owned(),
    );
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"))["minutes"],
        10
    );
    schreibe(
        datei.clone(),
        r#"{"desktop_bedienen": true, "allowlist": ["org.kde.kcalc"], "zeitlimit_s": 250}"#
            .to_owned(),
    );
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"))["minutes"],
        5
    );
    let mit_sitzung = |backend: &str, app: &str, minuten: u64| {
        let mut b = body(backend);
        b["desktop_session"] = serde_json::json!({"app_id": app, "minutes": minuten});
        b
    };
    let ok = post_json(
        &server,
        &cookie,
        "/api/runs",
        mit_sitzung("claude", "Org.KDE.kcalc", 5),
    );
    assert_eq!(ok.status().as_u16(), 202, "{}", koerper(ok));
    let zeilen = argumente_zeilen(&argumente);
    assert!(zeilen_enthalten_paar(
        &zeilen,
        "--desktop-session",
        "org.kde.kcalc"
    ));
    assert!(zeilen_enthalten_paar(&zeilen, "--desktop-minutes", "5"));
    // Ungueltig: Dauer, App-ID, deepseek, ohne gewaehlten schreibenden desktop-Server, unbekanntes Feld.
    for schlecht in [
        mit_sitzung("claude", "org.kde.kcalc", 0),
        mit_sitzung("claude", "org.kde.kcalc", 61),
        mit_sitzung("claude", "org.kde kcalc", 5),
        mit_sitzung("claude", "", 5),
        mit_sitzung("deepseek", "org.kde.kcalc", 5),
        {
            let mut b = mit_sitzung("claude", "org.kde.kcalc", 5);
            b["mcp_write"] = serde_json::json!([]);
            b
        },
        {
            let mut b = mit_sitzung("claude", "org.kde.kcalc", 5);
            b["desktop_session"]["alles"] = serde_json::json!(true);
            b
        },
    ] {
        let antwort = post_json(&server, &cookie, "/api/runs", schlecht.clone());
        assert!(
            antwort.status().is_client_error(),
            "{schlecht}: {}",
            antwort.status()
        );
    }
    // Stand und Stopp: ohne Desktop-Sitzung inaktiv bzw. 404; ungueltige ID 400.
    let stand = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/runs/run_00000000000000000000000000000001/desktop",
    ));
    assert_eq!(stand["active"], false);
    let stopp = post_json(
        &server,
        &cookie,
        "/api/runs/run_00000000000000000000000000000001/desktop/stop",
        serde_json::json!({}),
    );
    assert_eq!(stopp.status().as_u16(), 404);
    assert_eq!(
        post_json(
            &server,
            &cookie,
            "/api/runs/x/desktop/stop",
            serde_json::json!({})
        )
        .status()
        .as_u16(),
        400
    );
    server.stoppen();
}

/// Einstellungen Desktop-Bedienung: Modus, Listen, Vorgabe-Freigabe mit Bestaetigung, atomar 0600,
/// andere Felder bleiben, laufende Apps ueber die Fensterliste (Mock) mit Einstufung.
#[test]
fn desktop_einstellungen_post_modus_listen_und_laufende_apps() {
    use std::os::unix::fs::PermissionsExt as _;
    let verzeichnis = tempfile::tempdir_in(tmp_basis_ausserhalb_tmp()).expect("Tempdir");
    let home = verzeichnis.path().join("home");
    let daten = verzeichnis.path().join("daten");
    fs::create_dir_all(home.join(".config/kalnor")).expect("Konfig");
    let fenster = |klasse: &str, titel: &str| {
        serde_json::json!({"uuid": format!("{{{klasse}}}"), "klasse": klasse, "titel": titel,
            "x": 0.0, "y": 0.0, "b": 100.0, "h": 100.0, "aktiv": false})
    };
    let liste = home.join("fenster.json");
    fs::write(
        &liste,
        serde_json::json!([
            fenster("org.kde.kcalc", "Rechner"),
            fenster("org.kde.kate", "Notizen"),
            fenster("org.kde.kate", "Zweites"),
            fenster("firefox", "Geheime Bank"),
            fenster("org.kde.konsole", "root"),
            fenster("signal-desktop", "Chat"),
            fenster("org.kde.dolphin", "Kalnor"),
            fenster("plasmashell", "Desktop"),
            fenster("chrome-abc-default", "Web-App"),
            fenster("chatgpt", "Chat")
        ])
        .to_string(),
    )
    .expect("Fensterliste");
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_DESKTOP_FENSTER_DATEI",
            liste.to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);
    let datei = home.join(".config/kalnor/desktop.v1.json");
    let desk = |s: &Server, c: &str| json_antwort(get_cookie(s, c, "/api/settings/desktop"));
    let setze = |s: &Server, c: &str, b: Value| post_json(s, c, "/api/settings/desktop", b);

    // Ohne Datei: aus, Standardmodus sperrliste, Gruppen sichtbar (feste Sperre nur lesend).
    let leer = desk(&server, &cookie);
    assert_eq!(leer["enabled"], false);
    assert_eq!(leer["mode"], "sperrliste");
    assert!(leer["fixed"].as_array().expect("fixed").len() >= 4);
    let namen = |w: &Value, feld: &str| -> Vec<String> {
        w[feld]
            .as_array()
            .expect("Gruppen")
            .iter()
            .map(|g| g["name"].as_str().expect("name").to_owned())
            .collect()
    };
    assert_eq!(
        namen(&leer, "preset"),
        ["browser", "mail", "messenger", "finanz", "ki", "ide"]
    );
    assert!(namen(&leer, "fixed").contains(&"shell".to_owned()));
    let fest_ids: Vec<&str> = leer["fixed"]
        .as_array()
        .expect("fixed")
        .iter()
        .flat_map(|g| g["entries"].as_array().expect("entries"))
        .map(|e| e["key"].as_str().expect("key"))
        .collect();
    for id in [
        "plasmashell",
        "krunner",
        "kwin_wayland",
        "xdg-desktop-portal",
        "org.kde.kded",
        "ksmserver-logout-greeter",
        "org.kde.ksmserver",
    ] {
        assert!(fest_ids.contains(&id), "{id} fehlt in der festen Sperre");
    }

    // CSRF: ohne Origin/X-Kalnor abgelehnt.
    let ohne = post_json_ohne_origin(&server, &cookie, "/api/settings/desktop");
    assert!(ohne.status().as_u16() == 403 || ohne.status().as_u16() == 400);
    assert!(!datei.exists());

    // Einschalten legt die Datei an (0600) und haelt den Modus ausdruecklich fest.
    assert_eq!(
        setze(&server, &cookie, serde_json::json!({"enabled": true}))
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        fs::metadata(&datei).expect("Datei").permissions().mode() & 0o777,
        0o600
    );
    let wert: Value =
        serde_json::from_str(&fs::read_to_string(&datei).expect("lesen")).expect("JSON");
    assert_eq!(wert["desktop_bedienen"], true);
    assert_eq!(wert["modus"], "sperrliste");
    assert_eq!(wert["apps"], serde_json::json!({}));
    assert_eq!(desk(&server, &cookie)["enabled"], true);

    // Fremde Felder bleiben erhalten; geschrieben wird die eine App-Tabelle.
    fs::write(
        &datei,
        r#"{"desktop_bedienen": true, "zeitlimit_s": 250, "audit_datei": "/x/audit.jsonl"}"#,
    )
    .expect("schreiben");
    let r = setze(
        &server,
        &cookie,
        serde_json::json!({"apps": [{"app_id": "Org.KDE.Kate", "state": "gesperrt"}]}),
    );
    assert_eq!(r.status().as_u16(), 200, "{}", koerper(r));
    let lies = || -> Value {
        serde_json::from_str(&fs::read_to_string(&datei).expect("lesen")).expect("JSON")
    };
    let wert = lies();
    assert_eq!(wert["zeitlimit_s"], 250);
    assert_eq!(wert["audit_datei"], "/x/audit.jsonl");
    assert_eq!(
        wert["apps"],
        serde_json::json!({"org.kde.kate": "gesperrt"})
    );

    // Laufende Apps: gruppiert, mit Einstufung; Titel gesperrter Apps fehlen.
    let apps_lesen = || json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop/apps"));
    let finde = |apps: &Value, id: &str| -> Value {
        apps["apps"]
            .as_array()
            .expect("apps")
            .iter()
            .find(|a| a["app_id"] == id)
            .unwrap_or_else(|| panic!("{id} fehlt: {apps}"))
            .clone()
    };
    let apps = apps_lesen();
    assert_eq!(apps["available"], true);
    assert_eq!(finde(&apps, "org.kde.kcalc")["blocked"], false);
    assert_eq!(finde(&apps, "org.kde.kcalc")["title"], "Rechner");
    assert_eq!(finde(&apps, "org.kde.kate")["stage"], "eigene");
    assert_eq!(finde(&apps, "org.kde.kate")["windows"], 2);
    assert_eq!(finde(&apps, "firefox")["stage"], "vorgabe");
    assert_eq!(finde(&apps, "firefox")["title"], "");
    assert_eq!(finde(&apps, "signal-desktop")["stage"], "vorgabe");
    assert_eq!(finde(&apps, "org.kde.konsole")["stage"], "fest");
    assert_eq!(
        finde(&apps, "org.kde.dolphin")["stage"],
        "fest",
        "Titel Kalnor"
    );
    assert_eq!(finde(&apps, "plasmashell")["stage"], "fest");
    assert_eq!(finde(&apps, "chrome-abc-default")["stage"], "vorgabe");
    assert_eq!(finde(&apps, "chatgpt")["stage"], "vorgabe", "KI-Gruppe");

    // Vorgabe freigeben (Zustand erlaubt) braucht die Bestaetigung.
    let tabelle = |eintraege: &[(&str, &str)]| -> Value {
        Value::Array(
            eintraege
                .iter()
                .map(|(i, z)| serde_json::json!({"app_id": i, "state": z}))
                .collect(),
        )
    };
    let ohne_ok = setze(
        &server,
        &cookie,
        serde_json::json!({"apps": tabelle(&[("firefox", "erlaubt")])}),
    );
    assert_eq!(ohne_ok.status().as_u16(), 400);
    assert!(koerper(ohne_ok).contains("confirm_release"));
    assert!(
        !fs::read_to_string(&datei)
            .expect("lesen")
            .contains("firefox")
    );
    let ok = setze(
        &server,
        &cookie,
        serde_json::json!({"apps": tabelle(&[("firefox", "erlaubt")]), "confirm_release": true}),
    );
    assert_eq!(ok.status().as_u16(), 200);
    assert_eq!(lies()["apps"], serde_json::json!({"firefox": "erlaubt"}));
    assert_eq!(
        finde(&apps_lesen(), "firefox")["blocked"],
        false,
        "freigegeben"
    );
    // Bereits Freigegebenes bleibt ohne neue Bestaetigung stehen; Rest aendern geht frei.
    let ok = setze(
        &server,
        &cookie,
        serde_json::json!({"apps": tabelle(&[("firefox", "erlaubt"), ("org.kde.kate", "gesperrt")])}),
    );
    assert_eq!(ok.status().as_u16(), 200, "{}", koerper(ok));
    // Zuruecknehmen (Eintrag weg = wieder Vorgabe) braucht keine Bestaetigung.
    assert_eq!(
        setze(&server, &cookie, serde_json::json!({"apps": []}))
            .status()
            .as_u16(),
        200
    );
    assert_eq!(finde(&apps_lesen(), "firefox")["blocked"], true);

    // Widerspruch (dieselbe App erlaubt und gesperrt) wird abgelehnt, nichts geschrieben.
    let vorher = fs::read_to_string(&datei).expect("lesen");
    for schlecht in [
        tabelle(&[("org.kde.kate", "erlaubt"), ("ORG.kde.kate", "gesperrt")]),
        tabelle(&[("a", "vielleicht")]),
        tabelle(&[("org.*", "erlaubt")]),
        tabelle(&[("", "erlaubt")]),
    ] {
        let r = setze(&server, &cookie, serde_json::json!({"apps": schlecht}));
        assert_eq!(r.status().as_u16(), 400, "{schlecht}");
    }
    let r = setze(
        &server,
        &cookie,
        serde_json::json!({"apps": tabelle(&[("kate", "erlaubt"), ("kate", "gesperrt")])}),
    );
    assert!(koerper(r).contains("widerspruch"));
    // Fest gesperrte Apps lassen sich nie eintragen, weder erlaubt noch gesperrt.
    for fest in [
        "org.kde.konsole",
        "plasmashell",
        "xdg-desktop-portal-kde",
        "Kalnor",
    ] {
        for z in ["erlaubt", "gesperrt"] {
            let r = setze(
                &server,
                &cookie,
                serde_json::json!({"apps": tabelle(&[(fest, z)]), "confirm_release": true}),
            );
            assert_eq!(r.status().as_u16(), 400, "{fest} {z}");
        }
    }
    assert_eq!(fs::read_to_string(&datei).expect("lesen"), vorher);

    // Allowlist-Modus: nicht gelistet = gesperrt; erlaubt wirkt.
    let ok = setze(
        &server,
        &cookie,
        serde_json::json!({"mode": "allowlist", "apps": tabelle(&[("org.kde.kcalc", "erlaubt"), ("org.kde.kate", "gesperrt")])}),
    );
    assert_eq!(ok.status().as_u16(), 200);
    let d = desk(&server, &cookie);
    assert_eq!(d["mode"], "allowlist");
    assert_eq!(d["apps"].as_array().expect("apps").len(), 2);
    let apps = apps_lesen();
    assert_eq!(finde(&apps, "org.kde.kate")["blocked"], true);
    assert_eq!(finde(&apps, "org.kde.kcalc")["blocked"], false);
    assert_eq!(finde(&apps, "org.kde.konsole")["stage"], "fest");
    assert_eq!(
        finde(&apps, "signal-desktop")["blocked"],
        true,
        "nicht gelistet, im Modus allowlist gesperrt"
    );

    // Ungueltige Koerper: unbekanntes Feld, leer, falscher Modus, altes Feld.
    for schlecht in [
        serde_json::json!({"x": 1}),
        serde_json::json!({}),
        serde_json::json!({"mode": "alles"}),
        serde_json::json!({"allowlist": ["a"]}),
        serde_json::json!({"apps": [{"app_id": "a"}]}),
    ] {
        assert_eq!(setze(&server, &cookie, schlecht).status().as_u16(), 400);
    }
    // Audit.
    let audit = warte_auf_audit(&daten, "desktop_settings_set");
    assert!(audit.contains("\"result\":\"ok\""));
    server.stoppen();
}

/// Einstellungen Desktop-Bedienung, Struktur: eine Tabelle mit Zustand je App, Auswahl mit Suche statt Tippen
/// (Freitext nur im Menue "Mehr" der Auswahl), keine alten Listenfelder, kein innerHTML, echte Umlaute,
/// keine Backticks in sichtbaren Texten, Route fuer installierte Apps.
#[test]
fn desktop_einstellungen_haben_eine_tabelle_auswahl_und_keine_id_wueste() {
    let html = include_str!("../src/web/index.html");
    let js = include_str!("../src/web/app.js");
    let mod_rs = include_str!("../src/web/mod.rs");
    let abschnitt = html
        .split("<section id=\"ein-desktop\"")
        .nth(1)
        .and_then(|t| t.split("</section>").next())
        .expect("Abschnitt ein-desktop");
    for id in [
        "ein-desktop-an",
        "ein-desktop-m-sperrliste",
        "ein-desktop-m-allowlist",
        "ein-desktop-tabelle",
        "ein-desktop-add",
        "ein-desktop-wahl",
        "ein-desktop-suche",
        "ein-desktop-zu",
        "ein-desktop-wahlliste",
        "ein-desktop-frei",
        "ein-desktop-frage",
    ] {
        assert!(abschnitt.contains(&format!("id=\"{id}\"")), "{id} fehlt");
    }
    for weg in [
        "ein-desktop-liste",
        "ein-desktop-vorgabe",
        "ein-desktop-fest",
        "ein-desktop-app\"",
    ] {
        assert!(!abschnitt.contains(weg), "alter Block {weg} noch da");
    }
    assert!(!abschnitt.contains('`'), "Backtick im sichtbaren Text");
    for ersatz in ["ae", "oe", "ue"] {
        // ASCII-Ersatz fuer Umlaute in deutschen Woertern des Abschnitts
        for wort in abschnitt.split(|c: char| !c.is_alphabetic()) {
            let w = wort.to_lowercase();
            assert!(
                !(w.len() > 4
                    && w.contains(ersatz)
                    && [
                        "fuer",
                        "waehl",
                        "hinzufueg",
                        "pruef",
                        "aender",
                        "koenn",
                        "loesch"
                    ]
                    .iter()
                    .any(|b| w.contains(b))),
                "ASCII-Ersatz in {wort}"
            );
        }
    }
    // Freitext nur im Menue der Auswahl
    let mehr = abschnitt
        .split("<details class=\"ein-desktop-mehr\"")
        .nth(1)
        .and_then(|t| t.split("</details>").next())
        .expect("Menue Mehr");
    assert!(mehr.contains("id=\"ein-desktop-frei\""));
    assert!(
        !abschnitt
            .replace(mehr, "")
            .contains("id=\"ein-desktop-frei\"")
    );
    // JS: Render ohne innerHTML, Tabelle als Quelle, Route der installierten Apps
    let render = js
        .split("function renderDesktopEinstellung()")
        .nth(1)
        .and_then(|t| t.split("\nfunction desktopEinstellungVerdrahten()").next())
        .expect("renderDesktopEinstellung");
    assert!(!render.contains("innerHTML") && !render.contains("insertAdjacentHTML"));
    assert!(js.contains("api(\"/api/settings/desktop/installed\")"));
    assert!(js.contains("api(\"/api/settings/desktop/apps\")"));
    assert!(!js.contains("blocklist") && !js.contains("lists.release"));
    assert!(mod_rs.contains("\"/api/settings/desktop/installed\""));
    assert!(mod_rs.contains("get(werkzeuge::desktop_installiert_lesen)"));
    // Der Chip nutzt die Einstufung des Servers (laufende Apps), keine zweite Pruefung im Browser
    assert!(js.contains("desktopChipApps(apps, gelistet, config.namen)"));
}

/// Migration alt -> neu: Alte Felder werden beim Lesen in die eine App-Tabelle ueberfuehrt, ein Widerspruch
/// gilt als gesperrt (fail-closed) und wird gemeldet; geschrieben wird nur noch das neue Format, andere
/// Felder bleiben, atomar mit 0600.
#[test]
fn desktop_migration_alter_felder_widerspruch_ist_gesperrt_und_schreiben_nur_neu() {
    use std::os::unix::fs::PermissionsExt as _;
    let verzeichnis = tempfile::tempdir_in(tmp_basis_ausserhalb_tmp()).expect("Tempdir");
    let home = verzeichnis.path().join("home");
    let daten = verzeichnis.path().join("daten");
    fs::create_dir_all(home.join(".config/kalnor")).expect("Konfig");
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let datei = home.join(".config/kalnor/desktop.v1.json");
    fs::write(
        &datei,
        r#"{"desktop_bedienen": true, "zeitlimit_s": 250,
            "allowlist": ["org.kde.kcalc", "org.kde.kate", "firefox", "org.kde.konsole"],
            "sperrliste": ["Org.KDE.Kate", "org.kde.okular"],
            "vorgabe_freigeben": ["signal-desktop"]}"#,
    )
    .expect("schreiben");
    let d = json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"));
    assert_eq!(d["mode"], "allowlist", "allowlist ohne modus bleibt");
    assert_eq!(d["legacy"], true);
    let zustand = |id: &str| -> Value {
        d["apps"]
            .as_array()
            .expect("apps")
            .iter()
            .find(|a| a["app_id"] == id)
            .map_or(Value::Null, |a| a["state"].clone())
    };
    assert_eq!(zustand("org.kde.kcalc"), "erlaubt");
    assert_eq!(
        zustand("org.kde.kate"),
        "gesperrt",
        "Widerspruch: fail-closed"
    );
    assert_eq!(d["conflicts"], serde_json::json!(["org.kde.kate"]));
    assert_eq!(zustand("org.kde.okular"), "gesperrt");
    assert_eq!(zustand("signal-desktop"), "erlaubt");
    assert_eq!(
        zustand("firefox"),
        Value::Null,
        "frueher wirkungslos, nicht uebernommen"
    );
    assert_eq!(zustand("org.kde.konsole"), Value::Null, "fest");
    assert_eq!(
        d["discarded"],
        serde_json::json!(["firefox", "org.kde.konsole"])
    );
    // Schreiben (hier nur der Schalter) ueberfuehrt in das neue Format; andere Felder bleiben.
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/desktop",
        serde_json::json!({"enabled": true}),
    );
    assert_eq!(r.status().as_u16(), 200);
    let wert: Value =
        serde_json::from_str(&fs::read_to_string(&datei).expect("lesen")).expect("JSON");
    for alt in ["allowlist", "sperrliste", "vorgabe_freigeben"] {
        assert!(wert.get(alt).is_none(), "{alt} geschrieben");
    }
    assert_eq!(wert["zeitlimit_s"], 250);
    assert_eq!(wert["modus"], "allowlist");
    assert_eq!(
        wert["apps"],
        serde_json::json!({"org.kde.kcalc": "erlaubt", "org.kde.kate": "gesperrt",
            "org.kde.okular": "gesperrt", "signal-desktop": "erlaubt"})
    );
    assert_eq!(
        fs::metadata(&datei).expect("Datei").permissions().mode() & 0o777,
        0o600
    );
    let d = json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"));
    assert_eq!(d["legacy"], false);
    assert_eq!(d["conflicts"], serde_json::json!([]));
    server.stoppen();
}

/// Installierte Apps: Route liest `.desktop`-Dateien (XDG_DATA_HOME und XDG_DATA_DIRS), blendet NoDisplay und
/// Hidden aus, nutzt StartupWMClass als Alias, liefert nie Exec und stuft mit der zentralen Pruefung ein.
#[test]
fn desktop_installierte_apps_aus_desktop_dateien() {
    let verzeichnis = tempfile::tempdir_in(tmp_basis_ausserhalb_tmp()).expect("Tempdir");
    let home = verzeichnis.path().join("home");
    let daten = verzeichnis.path().join("daten");
    let nutzer = home.join("daten-nutzer");
    let system = verzeichnis.path().join("system");
    for ordner in [nutzer.join("applications"), system.join("applications")] {
        fs::create_dir_all(&ordner).expect("Ordner");
    }
    fs::create_dir_all(home.join(".config/kalnor")).expect("Konfig");
    let eintrag = |extra: &str, name: &str| {
        format!(
            "[Desktop Entry]\nType=Application\nName={name}\nIcon=symbol\nExec=geheim --start\nCategories=Qt;Utility;\n{extra}"
        )
    };
    let schreibe = |ordner: &PathBuf, datei: &str, text: String| {
        fs::write(ordner.join("applications").join(datei), text).expect("Datei");
    };
    schreibe(&nutzer, "org.kde.kate.desktop", eintrag("", "Kate"));
    schreibe(
        &system,
        "org.kde.kate.desktop",
        eintrag("", "Kate (System)"),
    );
    schreibe(
        &system,
        "versteckt.desktop",
        eintrag("NoDisplay=true\n", "Versteckt"),
    );
    schreibe(&system, "weg.desktop", eintrag("Hidden=true\n", "Weg"));
    schreibe(
        &system,
        "org.mozilla.firefox.desktop",
        eintrag("StartupWMClass=Firefox\n", "Firefox"),
    );
    schreibe(&system, "org.kde.konsole.desktop", eintrag("", "Konsole"));
    schreibe(&system, "kein.txt", "x".to_owned());
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("XDG_DATA_HOME", nutzer.to_str().expect("Pfad")),
            ("XDG_DATA_DIRS", system.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);
    let roh = koerper(get_cookie(
        &server,
        &cookie,
        "/api/settings/desktop/installed",
    ));
    assert!(
        !roh.contains("geheim"),
        "keine Exec-Zeile ausliefern: {roh}"
    );
    let w: Value = serde_json::from_str(&roh).expect("JSON");
    let apps = w["apps"].as_array().expect("apps");
    let ids: Vec<&str> = apps
        .iter()
        .map(|a| a["app_id"].as_str().expect("id"))
        .collect();
    assert_eq!(
        ids,
        ["org.mozilla.firefox", "org.kde.kate", "org.kde.konsole"],
        "nach Name sortiert"
    );
    assert!(!ids.contains(&"versteckt") && !ids.contains(&"weg") && !ids.contains(&"kein"));
    let finde = |id: &str| -> &Value { apps.iter().find(|a| a["app_id"] == id).expect(id) };
    assert_eq!(
        finde("org.kde.kate")["name"],
        "Kate",
        "Nutzerordner gewinnt"
    );
    assert_eq!(finde("org.kde.kate")["icon"], "symbol");
    assert_eq!(finde("org.kde.kate")["category"], "Utility");
    assert_eq!(finde("org.kde.kate")["blocked"], false);
    assert_eq!(finde("org.mozilla.firefox")["alias"], "firefox");
    assert_eq!(finde("org.mozilla.firefox")["stage"], "vorgabe");
    assert_eq!(finde("org.kde.konsole")["stage"], "fest");
    assert!(
        apps.iter()
            .all(|a| a.get("exec").is_none() && a.get("Exec").is_none()),
        "nur Name, ID, Icon, Kategorie"
    );
    // Die Tabelle zeigt den Namen aus den installierten Apps.
    assert_eq!(
        post_json(
            &server,
            &cookie,
            "/api/settings/desktop",
            serde_json::json!({"enabled": true, "apps": [{"app_id": "org.kde.kate", "state": "gesperrt"}]})
        )
        .status()
        .as_u16(),
        200
    );
    let d = json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"));
    assert_eq!(d["apps"][0]["name"], "Kate");
    server.stoppen();
}

/// Regressionen fuer Paket A (GUI-Usability-Fixpaket): keine Funktionskollision bei Verlauf,
/// lesbare Segment-Tabs, ausgeblendete Details auf Vollflaechen, App-Picker-Schliessen und Begriffe.
#[test]
fn gui_usability_paket_a_regressionen() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");

    // 1. Einstellungen-Verlauf hat eigenen Namen und kollidiert nicht mit Monatsverlauf
    assert!(js.contains("function renderEinVerlauf()"));
    assert_eq!(js.matches("function renderVerlauf(").count(), 1);
    assert!(js.contains("renderEinVerlauf();"));

    // 2 & 3. Aktiver Tab bleibt bei Hover lesbar, Einstellungs-Reiter hat aktiven Stil
    assert!(css.contains(
        ".segment-knopf:hover:not([aria-selected=\"true\"]):not([aria-pressed=\"true\"])"
    ));
    assert!(css.contains(".ein-reiter[aria-selected=\"true\"]"));
    assert!(css.contains(".segment-knopf[aria-selected=\"true\"]"));

    // 4. Zugriffs-Chip bleibt in jedem Workspace waehlbar (auto_knowledge verfuegbar)
    assert!(css.contains(".cchip-zugriff:disabled"));
    assert!(!js.contains("locked without a project"));
    assert!(js.contains("auto_knowledge"));

    // 5. Modell-Popover mit hoeherem max-height und scrollIntoView
    assert!(css.contains("max-height: min(70dvh, 540px);"));
    assert!(js.contains("scrollIntoView({ block: \"nearest\" })"));

    // 6. Details-Zone auf Vollflaechen ausgeblendet
    for ansicht in ["kosten", "einstellungen", "durchsicht"] {
        assert!(css.contains(&format!(".app[data-ansicht=\"{ansicht}\"] .zone-details")));
        assert!(css.contains(&format!(".app[data-ansicht=\"{ansicht}\"] #griff-details")));
        assert!(css.contains(&format!(".app[data-ansicht=\"{ansicht}\"] .details-leiste")));
    }

    // 7. Desktop-Bedienung aus daempft Unterbereich; Picker hat Schliessen-Knopf
    assert!(css.contains(".ein-desktop-block:has(#ein-desktop-an:not(:checked)) .ein-unter"));
    assert!(html.contains("id=\"ein-desktop-zu\""));
    assert!(js.contains("$(\"ein-desktop-zu\")"));

    // 8. Begriffe, Kuerzelmenue, Fokusring, Ghost-Buttons
    assert!(
        html.contains("<h2 id=\"neu-titel\" data-i18n=\"dialog.new_run\">Set up conversation</h2>")
    );
    assert!(html.contains("<kbd>Enter</kbd> (Liste)"));
    assert!(html.contains("<kbd>Enter</kbd> (Eingabe)"));
    assert!(css.contains("#griff-details:focus-visible"));
    assert!(css.contains(".kontingente-karten .quota-werte > .knopf"));
}

#[test]
fn eingabebilder_route_detail_und_cli_bruecke() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::create_dir_all(&daten).expect("daten");
    let argv_datei = home.join("argv.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\ncat > /dev/null\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGV\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );

    // Zwei Laeufe im Ledger anlegen: einer mit Eingabebildern, einer ohne.
    let run_mit = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let run_ohne = "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let speicher = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("Ledger");
    for id_str in [run_mit, run_ohne] {
        let rid = RunId::parse(id_str).expect("RunId");
        speicher.anlegen(&rid).expect("anlegen");
        let lease = speicher.lease_nehmen(&rid, "t", 60_000).expect("lease");
        speicher
            .uebergang(&rid, "starting", 0, lease.epoche, "t")
            .expect("starting");
        speicher
            .uebergang(&rid, "running", 1, lease.epoche, "t")
            .expect("running");
        run_started_anhaengen(&speicher, &rid, "claude", None, None, &cwd);
        task_submitted_anhaengen(&speicher, &rid, "Analysiere Bild", None);
    }

    let bild_ordner = daten.join("bilder").join(run_mit);
    fs::create_dir_all(&bild_ordner).expect("bilder ordner");
    fs::set_permissions(&bild_ordner, fs::Permissions::from_mode(0o700)).expect("0700");
    let png = test_png_mit_meta();
    let jpg =
        b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00\xff\xd9".to_vec();
    fs::write(bild_ordner.join("input_2.jpg"), &jpg).expect("input_2.jpg");
    fs::write(bild_ordner.join("input_1.png"), &png).expect("input_1.png");
    fs::write(
        bild_ordner.join("input_4.png"),
        b"<html><script>alert(1)</script></html>",
    )
    .expect("nicht-bild");
    let fremd = daten.join("fremd_input.png");
    fs::write(&fremd, &png).expect("fremd");
    std::os::unix::fs::symlink(&fremd, bild_ordner.join("input_3.png")).expect("symlink");

    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGV", argv_datei.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);

    // 1. Unangemeldet -> 401
    let ohne_auth = agent()
        .get(
            server
                .pfad_url(&format!("/api/runs/{run_mit}/input-images/1"))
                .as_str(),
        )
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .call()
        .expect("GET");
    assert_eq!(ohne_auth.status().as_u16(), 401);

    // 2. Gueltige Eingabebilder + Sicherheitsheader
    let mut r1 = get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{run_mit}/input-images/1"),
    );
    assert_eq!(r1.status().as_u16(), 200);
    assert_eq!(antwort_kopf(&r1, "content-type"), "image/png");
    assert_eq!(antwort_kopf(&r1, "x-content-type-options"), "nosniff");
    assert_eq!(antwort_kopf(&r1, "cache-control"), "no-store");
    assert_eq!(antwort_kopf(&r1, "content-disposition"), "inline");
    assert_eq!(
        antwort_kopf(&r1, "cross-origin-resource-policy"),
        "same-origin"
    );
    assert!(antwort_kopf(&r1, "content-security-policy").contains("img-src 'self'"));
    assert_eq!(r1.body_mut().read_to_vec().unwrap(), png);

    let mut r2 = get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{run_mit}/input-images/2"),
    );
    assert_eq!(r2.status().as_u16(), 200);
    assert_eq!(antwort_kopf(&r2, "content-type"), "image/jpeg");
    assert_eq!(r2.body_mut().read_to_vec().unwrap(), jpg);

    // 3. Symlink, Nicht-Bild, ungueltige Nummern -> 404; ungueltige Lauf-ID -> 400
    for nr in ["3", "4", "5", "0", "21", "01", "1.png", "abc"] {
        let res = get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{run_mit}/input-images/{nr}"),
        );
        assert_eq!(res.status().as_u16(), 404, "nr={nr}");
    }
    assert_eq!(
        get_cookie(&server, &cookie, "/api/runs/ungueltig/input-images/1")
            .status()
            .as_u16(),
        400
    );

    // 4. detail_json liefert task_images sortiert (und laesst es ohne Bilder weg)
    let detail_mit = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{run_mit}"),
    ));
    assert_eq!(
        detail_mit["task_images"],
        serde_json::json!([
            {"nr": 1, "url": format!("/api/runs/{run_mit}/input-images/1")},
            {"nr": 2, "url": format!("/api/runs/{run_mit}/input-images/2")},
        ])
    );
    let detail_ohne = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{run_ohne}"),
    ));
    assert!(detail_ohne.get("task_images").is_none());

    // 5. Bildanhang hochladen + Start ohne Text -> --image-attachment <id> wird an CLI uebergeben
    let up = json_antwort(anhang_hochladen(&server, &cookie, "screen.png", &png));
    let id = up["id"].as_str().expect("id").to_owned();
    let start = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"deepseek","model":"deepseek-flash","cwd":cwd,"prompt":"","access":"none","attachments":[id],"attachments_external_ok":true}),
    );
    assert_eq!(start.status().as_u16(), 202);
    let argv = fs::read_to_string(&argv_datei).expect("argv");
    let zeilen: Vec<&str> = argv.lines().collect();
    assert!(
        zeilen
            .windows(2)
            .any(|w| w == ["--image-attachment", id.as_str()]),
        "argv ohne --image-attachment: {zeilen:?}"
    );

    server.stoppen();
}

#[test]
fn composer_bilder_ui_paste_und_csp() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");
    let mod_rs = include_str!("../src/web/mod.rs");

    // accept-Attribute im Composer und Folgeauftrag
    for id in ["id=\"c-datei\"", "id=\"folge-datei\""] {
        let zeile = html
            .lines()
            .find(|z| z.contains(id))
            .unwrap_or_else(|| panic!("{id} fehlt"));
        for wert in [
            ".png,.jpg,.jpeg,.webp,.gif",
            "image/png,image/jpeg,image/webp,image/gif",
        ] {
            assert!(zeile.contains(wert), "{id} ohne {wert}: {zeile}");
        }
    }
    assert!(html.contains("data-f=\"bilder\" class=\"auftrag-bilder\""));

    // JS: Bildendungen, Strg+V-Paste, Thumbnails, Vision-Hinweis, keine CSP-Verstoesse
    assert!(js.contains(
        "const ANH_BILD_ENDUNGEN = [\".png\", \".jpg\", \".jpeg\", \".webp\", \".gif\"]"
    ));
    assert!(!js.contains("Bilder werden noch nicht unterstützt."));
    assert!(js.contains("addEventListener(\"paste\""));
    assert!(js.contains("clipboardData.items"));
    assert!(js.contains("getAsFile()"));
    assert!(js.contains("zwischenablage-"));
    assert!(js.contains("anhang-bild"));
    assert!(js.contains("daten.task_images"));
    assert!(js.contains("auftrag-bild-link"));
    assert!(js.contains("auftrag-bild"));
    assert!(js.contains("The selected model does not support images."));
    assert!(!js.contains("innerHTML"));
    assert!(!js.contains("blob:"));

    // CSP unveraendert strikt
    assert!(mod_rs.contains("img-src 'self'"));
    assert!(!mod_rs.contains("img-src 'self' data:"));
    assert!(!mod_rs.contains("img-src 'self' blob:"));

    // CSS fuer Thumbnails und Auftragsbilder
    assert!(css.contains(".anhang-bild {"));
    assert!(css.contains(".auftrag-bilder {"));
    assert!(css.contains(".auftrag-bild {"));
}

#[test]
fn wissen_mitgeben_logik_und_auswahlbereich() {
    let js = include_str!("../src/web/app.js");
    let logik = js
        .split("/* ---------- Wissen mitgeben: Logik ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Wissen mitgeben: Ende ---------- */")
                .next()
        })
        .expect("Logik fuer Wissen mitgeben");
    for verboten in ["document", "window", "localStorage", "$(", "el("] {
        assert!(
            !logik.contains(verboten),
            "reine Wissen-mitgeben-Logik enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test von wissen_mitgeben.js uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!(
            "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n/* ---------- Wissen mitgeben: Logik ----------{logik}\n{}",
            include_str!("js/wissen_mitgeben.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien in wissen_mitgeben.js schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

#[test]
fn wissen_stufe_c_und_b_reste_ui_und_csp() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");

    for id in [
        "id=\"c-notiz-knopf\"",
        "id=\"folge-notiz-knopf\"",
        "id=\"c-pop-notiz\"",
        "id=\"folge-pop-notiz\"",
        "id=\"c-notizen\"",
        "id=\"folge-notizen\"",
        "id=\"c-notiz-sperre\"",
        "id=\"folge-notiz-sperre\"",
        "id=\"w-auswahl-leiste\"",
        "id=\"w-auswahl-spaeter\"",
        "id=\"w-auswahl-verwerfen\"",
        "id=\"w-auswahl-aufheben\"",
        "data-f=\"notizen\"",
        "data-f=\"zurueckgehalten\"",
    ] {
        assert!(html.contains(id), "index.html ohne {id}");
    }
    assert!(html.contains("Confirm items individually, next to the full text."));

    // Undo-Sekundenzaehler entfernt, Hinweiszeile laeuft still per setTimeout
    assert!(!html.contains("hinweis-rest"));
    assert!(!css.contains(".hinweis-rest"));
    assert!(!js.contains("hinweis-rest"));
    assert!(js.contains("function hinweisTimerStarten()"));
    assert!(js.contains("window.setTimeout(hinweisEnde"));

    // Widerspruch-Block ent-ockert (neutrale Werkbuch-Tokens)
    let wsp = css
        .split(".w-widerspruch {")
        .nth(1)
        .and_then(|t| t.split("/* ---------- Wissen schreiben").next())
        .expect("Widerspruch-CSS");
    assert!(!wsp.contains("--warnung_vollzugriff") && !wsp.contains("--warnung_flaeche"));
    assert!(wsp.contains("--rand_bedienelement") && wsp.contains("--flaeche"));

    // Stufe C + Stufe B-Reste im Client, ohne CSP-Verstoesse
    assert!(!js.contains("whether A or B is right"));
    for muster in [
        "Mitgeben",
        "Nicht mitgeben",
        "Review",
        "Review the open conflict in the attached note",
        "Check the attached note",
        "/api/knowledge/discard-batch",
        "/api/knowledge/later",
        "mitgegeben: ",
        "held back: ",
        "withheld_notes",
    ] {
        assert!(js.contains(muster), "app.js ohne {muster}");
    }
    assert!(!html.contains(" style="));
    assert!(!js.contains("innerHTML"));
    assert!(!css.contains("999px"));
}

#[test]
fn konversation_export_liefert_kette_bereinigt_gefiltert_und_prueft_eingaben() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run1 = RunId::parse("run_00000000000000000000000000000091").expect("Run1");
    let run2 = RunId::parse("run_00000000000000000000000000000092").expect("Run2");
    let unbekannt_id = "run_00000000000000000000000000000099";
    let geheim_muster = ["sk", "-", "test1234567890abcdef1234567890"].concat();
    let withheld_prompt = concat!(
        "Erste Frage\n\n",
        "--- KALNOR-NOTIZEN {\"notes\":[],\"withheld_notes\":[{\"id\":\"priv/geheim.md\",",
        "\"title\":\"Geheime Privatnotiz\",\"visibility\":\"private\"}]} ---\n",
        "--- ENDE KALNOR-NOTIZEN ---",
    );
    {
        use kalnor_protocol::ereignis::{LaufBeendet, LaufEndStatus};
        let speicher = ledger_direkt(&daten);
        speicher.anlegen(&run1).expect("anlegen 1");
        run_started_anhaengen(
            &speicher,
            &run1,
            "claude",
            Some("s1"),
            Some("claude-sonnet-4-6"),
            &cwd,
        );
        task_submitted_anhaengen(&speicher, &run1, withheld_prompt, None);
        ergebnis_ereignis(
            &speicher,
            &run1,
            2,
            Payload::AssistantText(AssistentText {
                text: format!("Erste Antwort mit Schluessel {geheim_muster}"),
                partial: None,
            }),
        );
        ergebnis_ereignis(
            &speicher,
            &run1,
            3,
            Payload::RunFinished(LaufBeendet {
                status: LaufEndStatus::Completed,
                exit_code: Some(0),
                signal: None,
                detail: Wert::Unbekannt,
                reported_cost_micro_usd: None,
                failure: None,
            }),
        );

        speicher.anlegen(&run2).expect("anlegen 2");
        run_started_anhaengen(
            &speicher,
            &run2,
            "claude",
            Some("s1"),
            Some("claude-sonnet-4-6"),
            &cwd,
        );
        task_submitted_anhaengen(&speicher, &run2, "Zweite Nachfrage", Some(run1.as_str()));
        ergebnis_ereignis(
            &speicher,
            &run2,
            2,
            Payload::AssistantText(AssistentText {
                text: "Zweite Antwort".to_owned(),
                partial: None,
            }),
        );
        ergebnis_ereignis(
            &speicher,
            &run2,
            3,
            Payload::RunFinished(LaufBeendet {
                status: LaufEndStatus::Completed,
                exit_code: Some(0),
                signal: None,
                detail: Wert::Unbekannt,
                reported_cost_micro_usd: None,
                failure: None,
            }),
        );
    }

    let mut server = server_starten(&daten, &home, &[]);
    let pfad_run2 = format!("/api/runs/{}/export?format=md", run2.as_str());

    // Ohne Session-Cookie: 401 wie bei /answer.
    assert_eq!(get(&server, &pfad_run2).status().as_u16(), 401);
    let cookie = anmelden(&server);

    // Gueltiger Export der Multi-Turn-Kette ueber run2 (Default format und ?format=md).
    let r = get_cookie(&server, &cookie, &pfad_run2);
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(
        antwort_kopf(&r, "content-type"),
        "text/markdown; charset=utf-8"
    );
    let disp = antwort_kopf(&r, "content-disposition");
    assert!(
        disp.contains(&format!(
            "attachment; filename=\"kalnor-{}.md\"",
            run2.as_str()
        )),
        "Content-Disposition unerwartet: {disp}"
    );
    let text = koerper(r);
    assert!(text.contains("Erste Frage"), "{text}");
    assert!(text.contains("Erste Antwort"), "{text}");
    assert!(text.contains("Zweite Nachfrage"), "{text}");
    assert!(text.contains("Zweite Antwort"), "{text}");
    let pos1 = text.find("Erste Frage").expect("pos1");
    let pos2 = text.find("Erste Antwort").expect("pos2");
    let pos3 = text.find("Zweite Nachfrage").expect("pos3");
    let pos4 = text.find("Zweite Antwort").expect("pos4");
    assert!(
        pos1 < pos2 && pos2 < pos3 && pos3 < pos4,
        "Reihenfolge: {text}"
    );

    // Keine withheld_notes oder Block-JSON-Header.
    assert!(!text.contains("priv/geheim.md"), "{text}");
    assert!(!text.contains("Geheime Privatnotiz"), "{text}");
    assert!(!text.contains("withheld_notes"), "{text}");
    assert!(!text.contains("KALNOR-NOTIZEN"), "{text}");

    // API-Key-Muster wird redigiert.
    assert!(!text.contains(&geheim_muster), "{text}");
    assert!(text.contains("[geschwärzt:"), "{text}");

    // Default ohne ?format-Parameter liefert ebenfalls 200.
    let r_default = get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/export", run1.as_str()),
    );
    assert_eq!(r_default.status().as_u16(), 200);

    // Ungueltiges format -> 400; unbekannter Query-Parameter -> 400; ungueltige/unbekannte ID -> 400/404.
    assert_eq!(
        get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{}/export?format=json", run1.as_str())
        )
        .status()
        .as_u16(),
        400
    );
    assert_eq!(
        get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{}/export?extra=1", run1.as_str())
        )
        .status()
        .as_u16(),
        400
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/api/runs/ungueltig/export")
            .status()
            .as_u16(),
        400
    );
    assert_eq!(
        get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{unbekannt_id}/export")
        )
        .status()
        .as_u16(),
        404
    );

    // Same-Origin SVG-Favicons (D1.7): 401 ohne Anmeldung, 200 mit image/svg+xml nach Anmeldung.
    for fav in ["/favicon.svg", "/favicon-aktiv.svg", "/favicon-wartet.svg"] {
        assert_eq!(get(&server, fav).status().as_u16(), 401, "{fav}");
        let rf = get_cookie(&server, &cookie, fav);
        assert_eq!(rf.status().as_u16(), 200, "{fav}");
        assert_eq!(
            antwort_kopf(&rf, "content-type"),
            "image/svg+xml; charset=utf-8",
            "{fav}"
        );
        let svg = koerper(rf);
        assert!(
            svg.starts_with("<svg ") && !svg.contains("<script"),
            "{fav}"
        );
    }

    server.stoppen();
}

fn delete_cookie(server: &Server, cookie: &str, pfad: &str) -> HttpResponse {
    agent()
        .delete(server.pfad_url(pfad).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie)
        .header("X-Kalnor", "1")
        .header("Origin", server.origin().as_str())
        .call()
        .expect("DELETE mit Cookie")
}

#[test]
fn folge_backend_wechsel_mit_notiz_klasse_und_bruecke() {
    for schwaerzen in [false, true] {
        pruefe_wechsel_mit_notiz(schwaerzen);
    }
}

fn folge_testserver(daten: &Path, home: &Path) -> (Server, PathBuf, PathBuf) {
    let argumente = home.join("folge-wechsel-args.txt");
    let eingabe = home.join("folge-wechsel-stdin.txt");
    let skript = home.join("fake-folge-wechsel.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\ncat > \"$FAKE_STDIN\"\nprintf 'run: run_000000000000000000000000000000f2\\n' >&2\nexit 0\n",
    );

    let server = server_starten(
        daten,
        home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
            ("FAKE_STDIN", eingabe.to_str().expect("Pfad")),
        ],
    );
    (server, argumente, eingabe)
}

fn pruefe_wechsel_mit_notiz(schwaerzen: bool) {
    let (_verz, daten, cwd, home) = neues_umfeld();
    let _wurzel = wissen_git_repo(&home);
    let run1 = RunId::parse("run_000000000000000000000000000000f1").expect("RunId");
    let session = "sess_ffffffffffffffffffffffffffffffff";
    let body = if schwaerzen {
        concat!(
            "[Notiz work/wissen/arbeit.md]\nAuthorization: Bearer tok_0123456789abcdefghijABCDEFGHIJ\n",
            "GEHEIMER_WORK_TEXT\n\n--- KALNOR-NOTIZEN {\"notes\":[]} ---\nINNEN\n"
        )
    } else {
        "[Notiz work/wissen/arbeit.md]\nGEHEIMER_WORK_TEXT\n"
    };
    let body_hash = sha256_hex(body.as_bytes());
    let prompt_vorlauf = format!(
        "Startfrage fuer Claude\n\n--- KALNOR-ANHAENGE [\"alt.txt\"] ---\n[Anhang 1: alt.txt]\nALTER_ANHANG_TEXT\n[Ende Anhang 1]\n--- ENDE KALNOR-ANHAENGE ---\n\n--- KALNOR-NOTIZEN {{\"notes\":[{{\"id\":\"work/wissen/arbeit.md\",\"title\":\"Arbeit\",\"visibility\":\"arbeit\"}}],\"withheld_notes\":[{{\"id\":\"private/wissen/logs-begrenzen.md\",\"title\":\"Logs begrenzen\",\"visibility\":\"privat\"}}],\"body_sha256\":\"{body_hash}\"}} ---\n{body}--- ENDE KALNOR-NOTIZEN ---"
    );

    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run1).expect("anlegen");
    lauf_in_zustand(&speicher, &run1, "succeeded");
    run_started_anhaengen(
        &speicher,
        &run1,
        "claude",
        Some(session),
        Some("claude-haiku-5-5"),
        &cwd,
    );
    task_submitted_anhaengen(&speicher, &run1, &prompt_vorlauf, None);
    if schwaerzen {
        let gefiltert = speicher.ereignisse_gefiltert(&run1).unwrap();
        let prompt = gefiltert
            .iter()
            .find_map(|e| match &e.payload {
                Payload::TaskSubmitted(t) => Some(t.prompt.as_str()),
                _ => None,
            })
            .unwrap();
        assert!(prompt.contains("[geschwärzt:"));
        assert!(prompt.contains(&body_hash));
        assert!(prompt.contains("GEHEIMER_WORK_TEXT"));
    }
    speicher
        .anhaengen(
            &run1,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-23T10:00:05.000Z".to_owned(),
                actor_id: "test".to_owned(),
                payload: Payload::AssistantText(AssistentText {
                    text: "Erste Claude-Antwort".to_owned(),
                    partial: None,
                }),
            },
        )
        .expect("assistant");
    drop(speicher);

    let (mut server, argumente, eingabe) = folge_testserver(&daten, &home);
    let cookie = anmelden(&server);

    // 1. Wechsel auf external (deepseek) mit privater Notiz -> 403 note_class_denied.
    let (status, err) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({
            "prompt": "Bitte weiter mit DeepSeek",
            "backend": "deepseek",
            "notes": ["private/wissen/logs-begrenzen.md"]
        }),
    );
    assert_eq!(status, 403, "{err}");
    assert_eq!(err["code"], "note_class_denied");

    // 2. Gleiches Backend (claude) mit Modell- und Effortwechsel behaelt --resume.
    let (status, ok_claude) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({
            "prompt": "Verfeinere auf Claude",
            "model": "claude-opus-5-5",
            "effort": "high"
        }),
    );
    assert_eq!(status, 202, "{ok_claude}");
    let args_claude = argumente_zeilen(&argumente);
    assert!(zeilen_enthalten_paar(&args_claude, "--resume", session));
    assert!(zeilen_enthalten_paar(
        &args_claude,
        "--model",
        "claude-opus-5-5"
    ));
    assert!(zeilen_enthalten_paar(&args_claude, "--effort", "high"));

    // 3. Wechsel auf deepseek mit oeffentlicher Notiz -> 202, kein --resume, --follows gesetzt,
    //    bereinigter Gespraechskontext + neue oeffentliche Notiz auf stdin ohne Alt-Notizen/withheld.
    let (status, ok_ds) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({
            "prompt": "Weiter mit DeepSeek",
            "backend": "deepseek",
            "notes": ["public/wissen/oeffentlich.md"]
        }),
    );
    assert_eq!(status, 202, "{ok_ds}");
    let args_ds = argumente_zeilen(&argumente);
    assert!(!args_ds.iter().any(|z| z == "--resume"), "{args_ds:?}");
    assert!(zeilen_enthalten_paar(&args_ds, "--follows", run1.as_str()));
    assert!(zeilen_enthalten_paar(&args_ds, "--backend", "deepseek"));
    assert!(args_ds.iter().any(|z| z == "--prompt-stdin"));

    let stdin = fs::read_to_string(&eingabe).expect("stdin");
    assert!(stdin.contains("Startfrage fuer Claude"), "{stdin}");
    assert!(!stdin.contains("Erste Claude-Antwort"), "{stdin}");
    assert!(stdin.contains("Weiter mit DeepSeek"), "{stdin}");
    assert!(stdin.contains("Oeffentlich."), "{stdin}");
    assert!(!stdin.contains("GEHEIMER_WORK_TEXT"), "{stdin}");
    assert!(!stdin.contains("ALTER_ANHANG_TEXT"), "{stdin}");
    assert!(!stdin.contains("Logs begrenzen"), "{stdin}");
    assert!(!stdin.contains("withheld_notes"), "{stdin}");
    assert!(!stdin.contains("INNEN"), "{stdin}");

    // Auch ohne neuen Notizblock darf der Vortext nicht als Nutzereingabe
    // oder als Zitat in der Antwort beim externen Backend landen.
    let (status, antwort) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": "Ohne neue Notiz", "backend": "deepseek"}),
    );
    assert_eq!(status, 202, "{antwort}");
    let stdin = fs::read_to_string(&eingabe).expect("stdin");
    assert!(stdin.contains("Startfrage fuer Claude"), "{stdin}");
    assert!(stdin.ends_with("Ohne neue Notiz"), "{stdin}");
    for verboten in [
        "GEHEIMER_WORK_TEXT",
        "INNEN",
        "ALTER_ANHANG_TEXT",
        "withheld_notes",
        "Erste Claude-Antwort",
        "KALNOR-NOTIZEN",
    ] {
        assert!(!stdin.contains(verboten), "{stdin}");
    }

    server.stoppen();
}

#[test]
fn warteschlange_einreihen_entfernen_und_automatischer_dispatch_mit_fakeclaude() {
    let (_verz, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let vorlage = fs::read_to_string(stream_pfad("claude/claude-partial.jsonl")).expect("Vorlage");
    let strom_pfad = cwd.join("strom.jsonl");
    let cwd_json = serde_json::to_string(&cwd.to_string_lossy()).expect("cwd");
    fs::write(
        &strom_pfad,
        vorlage.replace(
            "\"cwd\":\"/tmp/kalnor-fixture\"",
            &format!("\"cwd\":{cwd_json}"),
        ),
    )
    .expect("Strom schreiben");
    let stream = strom_pfad.to_string_lossy().into_owned();
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    // Erster Lauf laeuft ~1.5 s und endet regulaer mit succeeded.
    let start = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": format!("langsam:150:{stream}"),
            "access": "read"
        }),
    );
    assert_eq!(start.status().as_u16(), 202);
    let run1 = json_antwort(start)["run_id"]
        .as_str()
        .expect("run1")
        .to_owned();
    warte_auf_zustand(&server, &cookie, &run1, &["running"]);

    // Ohne enqueue: 409 run_active.
    let (status_409, err_409) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": stream.clone()}),
    );
    assert_eq!(status_409, 409, "{err_409}");
    assert_eq!(err_409["reason"], "run_active");

    // Zwei Folgeauftraege einreihen.
    let (s1, q1_json) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": stream.clone(), "enqueue": true}),
    );
    assert_eq!(s1, 202, "{q1_json}");
    assert_eq!(q1_json["queued"], true);
    assert_eq!(q1_json["chain_id"], run1);
    let q1 = q1_json["queue_id"].as_u64().expect("queue_id 1");

    let (s2, q2_json) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": stream.clone(), "model": "claude-sonnet-5-5", "enqueue": true}),
    );
    assert_eq!(s2, 202, "{q2_json}");
    let q2 = q2_json["queue_id"].as_u64().expect("queue_id 2");
    assert_ne!(q1, q2);
    assert_eq!(q2_json["queued_items"].as_array().unwrap().len(), 2);

    // detail_json zeigt beide eingereihten Items.
    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    assert_eq!(detail["queued"].as_array().unwrap().len(), 2);

    // DELETE ohne X-Kalnor -> 403.
    let ohne_csrf = agent()
        .delete(
            server
                .pfad_url(&format!("/api/chains/{run1}/queue/{q1}"))
                .as_str(),
        )
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .call()
        .expect("DELETE ohne CSRF");
    assert_eq!(ohne_csrf.status().as_u16(), 403);

    // Ersten Eintrag gezielt entfernen -> nur noch q2 uebrig; unbekannter Eintrag -> 404.
    let del1 = delete_cookie(&server, &cookie, &format!("/api/chains/{run1}/queue/{q1}"));
    assert_eq!(del1.status().as_u16(), 200);
    let del1_json = json_antwort(del1);
    assert_eq!(del1_json["queued"].as_array().unwrap().len(), 1);
    assert_eq!(del1_json["queued"][0]["id"], q2);

    let del_404 = delete_cookie(
        &server,
        &cookie,
        &format!("/api/chains/{run1}/queue/999999"),
    );
    assert_eq!(del_404.status().as_u16(), 404);

    // Auf Ende von run1 warten; q2 startet genau einmal automatisch als run2 und beendet sich mit succeeded.
    let z1 = warte_auf_zustand(
        &server,
        &cookie,
        &run1,
        &["succeeded", "failed", "cancelled"],
    );
    assert_eq!(z1, "succeeded");

    let ende = Instant::now() + FRIST;
    let run2 = loop {
        let d = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        let conv = d["conversation"].as_array().unwrap();
        if conv.len() >= 2 && d["queued"].as_array().unwrap().is_empty() {
            assert_eq!(conv.len(), 2, "kein Doppelstart erlaubt: {conv:?}");
            break conv[1].as_str().unwrap().to_owned();
        }
        assert!(
            Instant::now() < ende,
            "Warteschlange hat nicht gestartet: {d}"
        );
        thread::sleep(Duration::from_millis(50));
    };
    let z2 = warte_auf_zustand(
        &server,
        &cookie,
        &run2,
        &["succeeded", "failed", "cancelled"],
    );
    assert_eq!(z2, "succeeded");
    let detail2 = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run2}")));
    assert_eq!(detail2["predecessor"], run1);
    assert_eq!(detail2["queued"], serde_json::json!([]));

    server.stoppen();
}

#[test]
fn warteschlange_stoppt_bei_abbruch_und_bei_fehler() {
    // Teil A: Abbruch leert Queue und startet Folgeauftrag nicht.
    {
        let (_verz, daten, cwd, home) = neues_umfeld();
        let _laeufe = LaeufeWache::neu(&daten);
        let mut server = server_starten(
            &daten,
            &home,
            &[(
                "KALNOR_CLAUDE_BIN",
                fakeclaude_bin().to_str().expect("Pfad"),
            )],
        );
        let cookie = anmelden(&server);
        let start = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend": "claude", "cwd": cwd, "prompt": "haengt"}),
        );
        assert_eq!(start.status().as_u16(), 202);
        let run1 = json_antwort(start)["run_id"].as_str().unwrap().to_owned();
        warte_auf_zustand(&server, &cookie, &run1, &["running"]);

        let (sq, q_json) = post_status(
            &server,
            &cookie,
            &format!("/api/runs/{run1}/follow-up"),
            serde_json::json!({"prompt": "darf nie starten", "enqueue": true}),
        );
        assert_eq!(sq, 202, "{q_json}");

        let cancel = post_json(
            &server,
            &cookie,
            &format!("/api/runs/{run1}/cancel"),
            serde_json::json!({}),
        );
        assert_eq!(cancel.status().as_u16(), 200);
        let z = warte_auf_zustand(
            &server,
            &cookie,
            &run1,
            &["cancelled", "failed", "succeeded"],
        );
        assert_eq!(z, "cancelled");
        thread::sleep(Duration::from_millis(200));

        let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        assert_eq!(detail["queued"], serde_json::json!([]));
        assert!(
            detail["queue_notice"]
                .as_str()
                .is_some_and(|n| n.contains("Queue stopped")),
            "{detail}"
        );
        assert_eq!(detail["conversation"].as_array().unwrap().len(), 1);
        server.stoppen();
    }

    // Teil B: Fehlerhafter Lauf (Exit 1) leert Queue und startet Folgeauftrag nicht.
    {
        let (_verz, daten, cwd, home) = neues_umfeld();
        let _laeufe = LaeufeWache::neu(&daten);
        let fail_bin = home.join("fake-claude-fail.sh");
        skript_schreiben(&fail_bin, "#!/bin/sh\nsleep 0.5\necho boom >&2\nexit 1\n");
        let mut server = server_starten(
            &daten,
            &home,
            &[("KALNOR_CLAUDE_BIN", fail_bin.to_str().expect("Pfad"))],
        );
        let cookie = anmelden(&server);
        let start = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend": "claude", "cwd": cwd, "prompt": "schlaegt fehl"}),
        );
        assert_eq!(start.status().as_u16(), 202);
        let run1 = json_antwort(start)["run_id"].as_str().unwrap().to_owned();
        warte_auf_zustand(&server, &cookie, &run1, &["running", "failed"]);

        let (sq, q_json) = post_status(
            &server,
            &cookie,
            &format!("/api/runs/{run1}/follow-up"),
            serde_json::json!({"prompt": "darf nach fehler nicht starten", "enqueue": true}),
        );
        assert_eq!(sq, 202, "{q_json}");

        let z = warte_auf_zustand(
            &server,
            &cookie,
            &run1,
            &["failed", "succeeded", "cancelled"],
        );
        assert_eq!(z, "failed");

        let ende = Instant::now() + FRIST;
        loop {
            let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
            if detail["queued"].as_array().unwrap().is_empty()
                && detail.get("queue_notice").is_some()
            {
                assert_eq!(detail["conversation"].as_array().unwrap().len(), 1);
                break;
            }
            assert!(
                Instant::now() < ende,
                "Queue nach Fehler nicht geleert: {detail}"
            );
            thread::sleep(Duration::from_millis(50));
        }
        server.stoppen();
    }
}

#[test]
fn warteschlange_gleichzeitige_requests_deterministisch_limit_und_anhaenge() {
    let (_verz, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let _wurzel = wissen_git_repo(&home);
    let vorlage = fs::read_to_string(stream_pfad("claude/claude-partial.jsonl")).expect("Vorlage");
    let strom_pfad = cwd.join("strom.jsonl");
    let cwd_json = serde_json::to_string(&cwd.to_string_lossy()).expect("cwd");
    fs::write(
        &strom_pfad,
        vorlage.replace(
            "\"cwd\":\"/tmp/kalnor-fixture\"",
            &format!("\"cwd\":{cwd_json}"),
        ),
    )
    .expect("Strom schreiben");
    let stream = strom_pfad.to_string_lossy().into_owned();
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    // 1. Lauf starten (langsam genug fuer gleichzeitige Enqueues + Anhangstest).
    let start = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": format!("langsam:200:{stream}")
        }),
    );
    assert_eq!(start.status().as_u16(), 202);
    let run1 = json_antwort(start)["run_id"].as_str().unwrap().to_owned();
    warte_auf_zustand(&server, &cookie, &run1, &["running"]);

    // 2. Fail-closed beim Einreihen: private Notiz + deepseek -> 403 note_class_denied; Queue bleibt leer.
    let (s_err, e_err) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({
            "prompt": "verboten",
            "backend": "deepseek",
            "notes": ["private/wissen/logs-begrenzen.md"],
            "enqueue": true
        }),
    );
    assert_eq!(s_err, 403, "{e_err}");
    assert_eq!(e_err["code"], "note_class_denied");

    // 3. Anhang hochladen, einreihen und pruefen, dass der Anhang bis zum echten Start erhalten bleibt.
    let att_id = json_antwort(anhang_hochladen(
        &server,
        &cookie,
        "wartend.txt",
        b"Anhang Inhalt",
    ))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (s_att, j_att) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({
            "prompt": stream.clone(),
            "attachments": [att_id],
            "enqueue": true
        }),
    );
    assert_eq!(s_att, 202, "{j_att}");
    assert!(
        daten.join(format!("anhaenge/{att_id}.json")).exists(),
        "Anhang darf beim Enqueue noch nicht geloescht werden"
    );

    // 4. Zwei gleichzeitige Enqueues bleiben deterministisch und liefern verschiedene IDs.
    let pfad = format!("/api/runs/{run1}/follow-up");
    let (r_a, r_b) = thread::scope(|s| {
        let h1 = s.spawn(|| {
            post_status(
                &server,
                &cookie,
                &pfad,
                serde_json::json!({"prompt": stream.clone(), "enqueue": true}),
            )
        });
        let h2 = s.spawn(|| {
            post_status(
                &server,
                &cookie,
                &pfad,
                serde_json::json!({"prompt": stream.clone(), "enqueue": true}),
            )
        });
        (h1.join().unwrap(), h2.join().unwrap())
    });
    assert_eq!(r_a.0, 202, "{:?}", r_a.1);
    assert_eq!(r_b.0, 202, "{:?}", r_b.1);
    assert_ne!(r_a.1["queue_id"], r_b.1["queue_id"]);

    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    assert_eq!(detail["queued"].as_array().unwrap().len(), 3);

    // 5. Limit MAX_QUEUE_PRO_KETTE = 10 testen, danach ueberzaehlige per DELETE aufraeumen.
    for i in 0..7 {
        let (st, js) = post_status(
            &server,
            &cookie,
            &pfad,
            serde_json::json!({"prompt": format!("{stream} #{i}"), "enqueue": true}),
        );
        assert_eq!(st, 202, "{js}");
    }
    let (st_voll, js_voll) = post_status(
        &server,
        &cookie,
        &pfad,
        serde_json::json!({"prompt": "ueber limit", "enqueue": true}),
    );
    assert_eq!(st_voll, 429, "{js_voll}");

    // Queue auf nur den Anhangs-Eintrag reduzieren (die anderen per DELETE weg) und verifizieren,
    // dass der Anhang beim automatischen Start konsumiert wird.
    let detail_voll = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    for item in detail_voll["queued"].as_array().unwrap().iter().skip(1) {
        let eid = item["id"].as_u64().unwrap();
        let d = delete_cookie(&server, &cookie, &format!("/api/chains/{run1}/queue/{eid}"));
        assert_eq!(d.status().as_u16(), 200);
    }

    assert_eq!(
        warte_auf_zustand(
            &server,
            &cookie,
            &run1,
            &["succeeded", "failed", "cancelled"]
        ),
        "succeeded"
    );
    let ende = Instant::now() + FRIST;
    let run2 = loop {
        let d = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        let conv = d["conversation"].as_array().unwrap();
        if conv.len() >= 2 && d["queued"].as_array().unwrap().is_empty() {
            break conv[1].as_str().unwrap().to_owned();
        }
        assert!(
            Instant::now() < ende,
            "Anhangs-Eintrag nicht gestartet: {d}"
        );
        thread::sleep(Duration::from_millis(50));
    };
    let _ = warte_auf_zustand(
        &server,
        &cookie,
        &run2,
        &["succeeded", "failed", "cancelled"],
    );
    assert!(
        !daten.join(format!("anhaenge/{att_id}.json")).exists(),
        "Anhang muss nach Start des eingereihten Laufs verbraucht sein"
    );

    server.stoppen();
}

/// Fuehrt die reine Folge-Logik (Abschnittshinweis, Backend/Modell/Effort-Auswahl) sowie
/// `EINREIHEN_MOEGLICH` + `sendeAktion` aus `app.js` in Node aus.
#[test]
fn gespraechsfluss_logik_und_einreihen_in_node() {
    let js = include_str!("../src/web/app.js");
    let folge_logik = js
        .split("/* ---------- Folge: Logik ---------- */")
        .nth(1)
        .and_then(|t| t.split("/* ---------- Folge: Ende ---------- */").next())
        .expect("Logik fuer Folgeauftrag");
    for verboten in ["document", "window", "localStorage", "$("] {
        assert!(
            !folge_logik.contains(verboten),
            "reine Folge-Logik enthaelt {verboten}"
        );
    }
    let sende_logik = js
        .split("/* ---------- Sendetaste: Logik ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Sendetaste: Ende ---------- */")
                .next()
        })
        .expect("Logik der Sendetaste");
    let einreihen_zeile = js
        .lines()
        .find(|z| z.contains("const EINREIHEN_MOEGLICH ="))
        .expect("EINREIHEN_MOEGLICH");
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test von gespraechsfluss.js uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!(
            "/* ---------- Folge: Logik ---------- */\n{folge_logik}\n/* ---------- Sendetaste: Logik ----------{sende_logik}\n{einreihen_zeile}\n{}",
            include_str!("js/gespraechsfluss.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien in gespraechsfluss.js schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

#[test]
fn gespraechsfluss_ui_struktur_und_csp() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");

    for id in [
        "id=\"d-freigabe-karte\"",
        "id=\"fr-inline-server\"",
        "id=\"fr-inline-tool\"",
        "id=\"fr-inline-args\"",
        "id=\"fr-inline-fehler\"",
        "id=\"fr-inline-ja\"",
        "id=\"fr-inline-nein\"",
        "id=\"fr-inline-details\"",
        "id=\"folge-backend\"",
        "id=\"folge-modell\"",
        "id=\"folge-effort\"",
        "id=\"folge-abschnitt-hinweis\"",
        "id=\"folge-queue-hinweis\"",
        "id=\"folge-queue\"",
        "id=\"folge-queue-titel\"",
        "id=\"folge-queue-leeren\"",
        "id=\"folge-queue-liste\"",
    ] {
        assert!(html.contains(id), "index.html ohne {id}");
    }
    assert!(html.contains("New section with conversation context"));
    assert!(!html.contains(" style="));

    let aktualisiere_freigabe = js
        .split("function aktualisiereFreigabe()")
        .nth(1)
        .and_then(|t| t.split("function zeigeFreigabeDialog()").next())
        .expect("aktualisiereFreigabe");
    assert!(
        !aktualisiere_freigabe.contains("zeigeFreigabeDialog()"),
        "aktualisiereFreigabe darf Modal nicht automatisch oeffnen"
    );

    for muster in [
        "const EINREIHEN_MOEGLICH = true;",
        "function del(pfad)",
        "\"X-Kalnor\": \"1\"",
        "function folgeEffektiv(",
        "function aktualisiereWarteschlange()",
        "body.enqueue = true;",
    ] {
        assert!(js.contains(muster), "app.js ohne {muster}");
    }
    assert!(!js.contains("innerHTML"));
    assert!(!js.contains("insertAdjacentHTML"));

    for selector in [
        ".freigabe-karte",
        ".folge-queue",
        ".folge-abschnitt-hinweis",
    ] {
        assert!(css.contains(selector), "app.css ohne {selector}");
    }
    assert!(!css.contains(".folge-innen {\n  position: relative;"));
    let folge_popup = css
        .split(".folge-popup {")
        .nth(1)
        .and_then(|t| t.split('}').next())
        .expect(".folge-popup");
    assert!(folge_popup.contains("pointer-events: none;"));
    assert!(!css.contains("999px"));
}

#[test]
fn warteschlange_materialisiert_formular_nach_loeschen_des_vorgaengers() {
    let (verz, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let anbieter = fake_anbieter(
        &[kette_text("Antwort von deepseek-v4-pro")],
        &verz.path().join("fake-anbieter"),
    );
    let vorlage = fs::read_to_string(stream_pfad("claude/claude-partial.jsonl")).expect("Vorlage");
    let strom_pfad = cwd.join("strom.jsonl");
    let cwd_json = serde_json::to_string(&cwd.to_string_lossy()).expect("cwd");
    fs::write(
        &strom_pfad,
        vorlage.replace(
            "\"cwd\":\"/tmp/kalnor-fixture\"",
            &format!("\"cwd\":{cwd_json}"),
        ),
    )
    .expect("Strom schreiben");
    let stream = strom_pfad.to_string_lossy().into_owned();
    let mut server = ketten_server_mit(
        &daten,
        &home,
        &anbieter,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    // Q0: laeuft ~1.5 s auf claude und endet mit succeeded.
    let start = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": format!("langsam:150:{stream}"),
            "access": "read"
        }),
    );
    assert_eq!(start.status().as_u16(), 202);
    let run1 = json_antwort(start)["run_id"]
        .as_str()
        .expect("run1")
        .to_owned();
    warte_auf_zustand(&server, &cookie, &run1, &["running"]);
    let start_warten = Instant::now() + FRIST;
    loop {
        let d = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        if d["events"]
            .as_array()
            .is_some_and(|evs| evs.iter().any(|e| e["type"] == "run_started"))
        {
            break;
        }
        assert_ne!(d["state"], "failed", "Q0 fehlgeschlagen: {d}");
        assert!(Instant::now() < start_warten, "run_started fehlt: {d}");
        thread::sleep(Duration::from_millis(20));
    }

    // Q1: wechselt von claude auf deepseek.
    let (s1, q1_json) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({
            "prompt": "Erst zu DeepSeek",
            "backend": "deepseek",
            "access": "none",
            "enqueue": true
        }),
    );
    assert_eq!(s1, 202, "{q1_json}");
    let q1 = q1_json["queue_id"].as_u64().expect("q1");

    // Q2: laesst backend weg und waehlt nur ein deepseek-Modell.
    let (s2, q2_json) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({
            "prompt": "Weiter auf deepseek-v4-pro",
            "model": "deepseek-v4-pro",
            "access": "none",
            "enqueue": true
        }),
    );
    assert_eq!(s2, 202, "{q2_json}");
    let q2 = q2_json["queue_id"].as_u64().expect("q2");
    assert_eq!(q2_json["queued_items"][1]["backend"], "deepseek");
    assert_eq!(q2_json["queued_items"][1]["model"], "deepseek-v4-pro");

    // Q1 entfernen -> Q2 bleibt mit materialisiertem backend ("deepseek") erhalten.
    let del1 = delete_cookie(&server, &cookie, &format!("/api/chains/{run1}/queue/{q1}"));
    assert_eq!(del1.status().as_u16(), 200);
    let del1_json = json_antwort(del1);
    assert_eq!(del1_json["queued"].as_array().unwrap().len(), 1);
    assert_eq!(del1_json["queued"][0]["id"], q2);
    assert_eq!(del1_json["queued"][0]["backend"], "deepseek");
    assert_eq!(del1_json["queued"][0]["model"], "deepseek-v4-pro");

    // Nach Ende von Q0 startet Q2 sauber auf deepseek mit deepseek-v4-pro.
    assert_eq!(
        warte_auf_zustand(
            &server,
            &cookie,
            &run1,
            &["succeeded", "failed", "cancelled"]
        ),
        "succeeded"
    );
    let ende = Instant::now() + FRIST;
    let run2 = loop {
        let d = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        let conv = d["conversation"].as_array().unwrap();
        if conv.len() >= 2 && d["queued"].as_array().unwrap().is_empty() {
            assert!(
                d.get("queue_notice").is_none(),
                "kein Fehlerhinweis erwartet: {d}"
            );
            break conv[1].as_str().unwrap().to_owned();
        }
        assert!(Instant::now() < ende, "Q2 nicht gestartet: {d}");
        thread::sleep(Duration::from_millis(50));
    };
    let z2 = warte_auf_zustand(
        &server,
        &cookie,
        &run2,
        &["succeeded", "failed", "cancelled"],
    );
    assert_eq!(z2, "succeeded");
    let detail2 = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run2}")));
    let gestartet = detail2["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "run_started")
        .expect("run_started");
    assert_eq!(gestartet["payload"]["backend"], "deepseek");
    assert_eq!(gestartet["payload"]["model"], "deepseek-v4-pro");

    server.stoppen();
}

#[test]
fn standards_route_liefert_katalog_und_speichert_geprueft() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let konfig = home.join(".config/kalnor");
    fs::create_dir_all(&konfig).expect("Konfigordner");
    let konfig_text = konfig.to_string_lossy().into_owned();
    let mut server = server_starten(&daten, &home, &[("KALNOR_CONFIG", konfig_text.as_str())]);
    let cookie = anmelden(&server);

    let g = json_antwort(get_cookie(&server, &cookie, "/api/settings/standards"));
    assert_eq!(g["standards"]["version"], 1);
    assert_eq!(g["standards"]["commit_style"], "conventional");
    assert_eq!(g["standards"]["versioning"], "semver");
    assert_eq!(g["quelle_global"], false);
    assert!(
        g["katalog"]
            .as_array()
            .expect("katalog")
            .iter()
            .any(|e| e["key"] == "clean_code"
                && !e["erklaerung"].as_str().unwrap_or_default().is_empty())
    );
    assert!(
        g["guide_preview"]
            .as_str()
            .unwrap_or_default()
            .contains("Conventional Commits")
    );

    // Ohne Origin/X-Kalnor abgelehnt (403).
    let ohne_origin = post_json_ohne_origin(&server, &cookie, "/api/settings/standards");
    assert_eq!(ohne_origin.status().as_u16(), 403);

    // Ungueltige Eingabe / unbekanntes Feld -> 400.
    let falsch = post_json(
        &server,
        &cookie,
        "/api/settings/standards",
        serde_json::json!({"version": 1, "unbekannt": true}),
    );
    assert_eq!(falsch.status().as_u16(), 400);

    // Gueltiges Update speichern und gegen Persistenzdatei pruefen.
    let mut neu = g["standards"].clone();
    neu["adr"] = serde_json::json!(true);
    neu["versioning"] = serde_json::json!("calver");
    let gespeichert = post_json(&server, &cookie, "/api/settings/standards", neu);
    assert_eq!(gespeichert.status().as_u16(), 200);
    let gj = json_antwort(gespeichert);
    assert_eq!(gj["standards"]["adr"], true);
    assert_eq!(gj["standards"]["versioning"], "calver");
    assert!(
        gj["guide_preview"]
            .as_str()
            .unwrap_or_default()
            .contains("CalVer")
    );
    assert!(konfig.join("standards.v1.json").is_file());

    let erneut = json_antwort(get_cookie(&server, &cookie, "/api/settings/standards"));
    assert_eq!(erneut["quelle_global"], true);
    assert_eq!(erneut["standards"]["adr"], true);
    assert_eq!(erneut["standards"]["versioning"], "calver");

    server.stoppen();
}

#[test]
fn ergebnisse_liefert_video_und_audio_inline_mit_range_und_csp() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("clip.mp4"), b"0123456789").expect("mp4");
    fs::write(cwd.join("sound.mp3"), b"ABCDEFGH").expect("mp3");

    let run_id = RunId::parse("run_00000000000000000000000000000039").expect("RunId");
    let _ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    {
        let speicher = ledger_direkt(&daten);
        ergebnis_ereignis(
            &speicher,
            &run_id,
            10,
            Payload::ToolCall(WerkzeugAufruf {
                call_id: "c1".to_owned(),
                name: "write_to_file".to_owned(),
                input: serde_json::json!({"TargetFile": "clip.mp4"}),
            }),
        );
        ergebnis_ereignis(
            &speicher,
            &run_id,
            11,
            Payload::ToolCall(WerkzeugAufruf {
                call_id: "c2".to_owned(),
                name: "write_file".to_owned(),
                input: serde_json::json!({"Path": "sound.mp3"}),
            }),
        );
        ergebnis_ereignis(
            &speicher,
            &run_id,
            12,
            Payload::ChangesApplied(AenderungenAngewandt {
                session_id: "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
                files_new: 2,
                files_changed: 0,
                files_deleted: 0,
                bytes: 18,
                conflicts_overridden: 0,
                entries: Some(vec![
                    DateiEintrag {
                        path: "clip.mp4".to_owned(),
                        kind: "new".to_owned(),
                        size: 10,
                    },
                    DateiEintrag {
                        path: "sound.mp3".to_owned(),
                        kind: "new".to_owned(),
                        size: 8,
                    },
                ]),
                partial: None,
            }),
        );
    }

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let inline_mp4 = format!(
        "/api/runs/{}/results/file?disposition=inline&path=clip.mp4",
        run_id.as_str()
    );

    let mut voll = get_cookie(&server, &cookie, &inline_mp4);
    assert_eq!(voll.status().as_u16(), 200);
    assert_eq!(antwort_kopf(&voll, "content-type"), "video/mp4");
    assert_eq!(antwort_kopf(&voll, "accept-ranges"), "bytes");
    assert!(antwort_kopf(&voll, "content-disposition").starts_with("inline;"));
    assert!(antwort_kopf(&voll, "content-security-policy").contains("media-src 'self'"));
    assert_eq!(voll.body_mut().read_to_vec().unwrap(), b"0123456789");

    let mut teil = agent()
        .get(server.pfad_url(&inline_mp4).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .header("Range", "bytes=0-3")
        .call()
        .expect("GET range");
    assert_eq!(teil.status().as_u16(), 206);
    assert_eq!(antwort_kopf(&teil, "content-type"), "video/mp4");
    assert_eq!(antwort_kopf(&teil, "content-range"), "bytes 0-3/10");
    assert_eq!(teil.body_mut().read_to_vec().unwrap(), b"0123");

    let ungueltig = agent()
        .get(server.pfad_url(&inline_mp4).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .header("Range", "bytes=99-100")
        .call()
        .expect("GET invalid range");
    assert_eq!(ungueltig.status().as_u16(), 416);
    assert_eq!(antwort_kopf(&ungueltig, "content-range"), "bytes */10");

    let inline_mp3 = format!(
        "/api/runs/{}/results/file?disposition=inline&path=sound.mp3",
        run_id.as_str()
    );
    let mut audio = get_cookie(&server, &cookie, &inline_mp3);
    assert_eq!(audio.status().as_u16(), 200);
    assert_eq!(antwort_kopf(&audio, "content-type"), "audio/mpeg");
    assert_eq!(antwort_kopf(&audio, "accept-ranges"), "bytes");
    assert_eq!(audio.body_mut().read_to_vec().unwrap(), b"ABCDEFGH");

    let dl_mp4 = format!("/api/runs/{}/results/file?path=clip.mp4", run_id.as_str());
    let dl = get_cookie(&server, &cookie, &dl_mp4);
    assert_eq!(dl.status().as_u16(), 200);
    assert_eq!(
        antwort_kopf(&dl, "content-type"),
        "application/octet-stream"
    );
    assert!(antwort_kopf(&dl, "content-disposition").starts_with("attachment;"));

    server.stoppen();
}

#[test]
fn start_lauf_prueft_agent_und_agy_vision_bei_access_none() {
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    let bin = verzeichnis.path().join("bin");
    fs::create_dir_all(&bin).expect("bin");
    for prog in ["claude", "agy"] {
        let p = bin.join(prog);
        fs::write(&p, "#!/bin/sh\nexit 0\n").expect("stub");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let start_skript = bin.join("fake-start.sh");
    let argv_datei = verzeichnis.path().join("argv.txt");
    fs::write(
        &start_skript,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 0\n",
            argv_datei.display()
        ),
    )
    .expect("start_skript");
    fs::set_permissions(&start_skript, fs::Permissions::from_mode(0o755)).expect("chmod");
    let path_env = format!("{}:/usr/bin:/bin", bin.display());

    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("PATH", path_env.as_str()),
            ("KALNOR_WEB_TEST_START_BIN", start_skript.to_str().unwrap()),
        ],
    );
    let cookie = anmelden(&server);

    // 1. agent auf anderem Backend (claude) -> 400
    let claude_agent = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": "Hallo",
            "access": "read",
            "agent": "planner"
        }),
    );
    assert_eq!(claude_agent.status().as_u16(), 400);

    // 2. ungueltiger agent auf agy -> 400
    for bad in ["-x", "a/b", "mit leerzeichen", "a\0b"] {
        let r = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({
                "backend": "agy",
                "cwd": cwd,
                "prompt": "Hallo",
                "access": "read",
                "agent": bad
            }),
        );
        assert_eq!(r.status().as_u16(), 400, "bad={bad:?}");
    }

    // 3. Bildanhang bei agy mit access=none -> 400
    let png = test_png_mit_meta();
    let up = json_antwort(anhang_hochladen(&server, &cookie, "screen.png", &png));
    let bild_id = up["id"].as_str().expect("id").to_owned();
    let agy_none = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "agy",
            "cwd": cwd,
            "prompt": "Pruefe Bild",
            "access": "none",
            "attachments": [bild_id]
        }),
    );
    assert_eq!(agy_none.status().as_u16(), 400);

    server.stoppen();
}

#[test]
fn target_session_wird_geprueft_und_stopp_route_erstellt_not_aus() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let basis = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from("/dev/shm"));
    let laufbasis = tempfile::Builder::new()
        .prefix("ats")
        .tempdir_in(basis)
        .expect("kurzer Ordner");
    let argumente = home.join("target-args.txt");
    let (mut server, _skript) = allgemein_server(
        &daten,
        &home,
        &argumente,
        &[(
            "KALNOR_RUNTIME_DIR",
            laufbasis.path().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    // 1. target_session ohne mcp_write/mcp oder mit Wildcard/Minuten=0 -> 400
    for payload in [
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": "Check Proxmox",
            "access": "write",
            "target_session": {"server": "proxmox", "target": "pve-node1", "minutes": 10}
        }),
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": "Check Proxmox",
            "access": "write",
            "mcp": ["proxmox"],
            "mcp_write": ["proxmox"],
            "target_session": {"server": "proxmox", "target": "*", "minutes": 10}
        }),
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": "Check Proxmox",
            "access": "write",
            "mcp": ["proxmox"],
            "mcp_write": ["proxmox"],
            "target_session": {"server": "proxmox", "target": "pve-node1", "minutes": 0}
        }),
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": "Check Desktop",
            "access": "write",
            "mcp": ["desktop"],
            "mcp_write": ["desktop"],
            "target_session": {"server": "desktop", "target": "org.kde.kcalc", "minutes": 5}
        }),
    ] {
        let resp = post_json(&server, &cookie, "/api/runs", payload);
        assert_eq!(resp.status().as_u16(), 400);
    }

    // 2. target-stop ohne Sitzung -> 404
    let run = "run_00000000000000000000000000000073";
    let stopp_route = format!("/api/runs/{run}/target-stop");
    assert_eq!(
        post_json(&server, &cookie, &stopp_route, serde_json::json!({}))
            .status()
            .as_u16(),
        404
    );

    // 3. Mit target-sitzung.json im Lauf-Ordner legt target-stop die Stopp-Datei an.
    let run_dir = laufbasis.path().join(run);
    fs::create_dir_all(&run_dir).unwrap();
    fs::write(
        run_dir.join("target-sitzung.json"),
        r#"{"server":"proxmox","target":"pve-node1","minuten":10,"ende_epoch_s":4102444800}"#,
    )
    .unwrap();
    let stopp_resp = post_json(&server, &cookie, &stopp_route, serde_json::json!({}));
    assert_eq!(stopp_resp.status().as_u16(), 200);
    let stopp_json = json_antwort(stopp_resp);
    assert_eq!(stopp_json["stopped"], true);
    assert!(run_dir.join("target-stopp").is_file());

    server.stoppen();
}

#[test]
fn arbeitsraum_sichtbarkeit_und_antigravity_bezeichnung() {
    let html = include_str!("../src/web/index.html");
    let js = include_str!("../src/web/app.js");
    for marker in [
        "id=\"kopf-arbeitsraum\"",
        "id=\"d-arbeitsraum-zeile\"",
        "id=\"d-ordner-wechsel\"",
        "id=\"folge-arbeitsraum\"",
        "class=\"gruppe-neu klein-knopf\"",
    ] {
        assert!(html.contains(marker), "index.html ohne {marker}");
    }
    assert!(js.contains("agy: \"Antigravity\""));
    assert!(js.contains("function aktualisiereKopfArbeitsraum()"));
    assert!(js.contains("function gruppeNeuerLauf(g)"));
    assert!(js.contains("Create new project ..."));

    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let argumente = home.join("backends-args.txt");
    let (mut server, _skript) = allgemein_server(&daten, &home, &argumente, &[]);
    let cookie = anmelden(&server);
    let resp = get_cookie(&server, &cookie, "/api/backends");
    assert_eq!(resp.status().as_u16(), 200);
    let body = json_antwort(resp);
    let agy = body
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == "agy")
        .expect("agy in /api/backends");
    assert_eq!(agy["class_text"], "Daten gehen an Google, Abo-Bedingungen");
    server.stoppen();
}

#[test]
fn dark_mode_nutzt_cool_slate_tokens_und_auswahl_tokens_in_beiden_bloecken() {
    let themes = include_str!("../src/web/css/themes.css");
    let css = ALLE_CSS;
    let (_, nach_theme) = themes
        .split_once(":root[data-theme=\"dark\"],")
        .expect("dark theme block");
    let (theme_block, nach_media) = nach_theme
        .split_once("@media (prefers-color-scheme: dark) {")
        .expect("prefers-color-scheme dark block");
    let (media_block, _) = nach_media
        .split_once("/* Auswaehlbare Light-Paletten")
        .expect("end of base dark token blocks");

    for marker in [
        "--bg: #101320;",
        "--flaeche: #171c2c;",
        "--rand_bedienelement: #7884a2;",
        "--akzent: #c6adff;",
        "--wahl-bg: #30304f;",
        "--wahl-text: #eef1fb;",
        "--wahl-rand: #7884a2;",
        "--signal: #c6adff;",
    ] {
        assert!(theme_block.contains(marker), "theme block ohne {marker}");
        assert!(media_block.contains(marker), "media block ohne {marker}");
    }
    assert!(css.contains("background: var(--wahl-bg);"));
    assert!(css.contains("color: var(--wahl-text);"));
    assert!(css.contains("border-color: var(--wahl-rand);"));
}

#[test]
fn md_tabelle_verhindert_worttrennung_mitten_im_wort() {
    let css = ALLE_CSS;
    let (_, rest) = css
        .split_once(".md-tabelle table {")
        .expect(".md-tabelle table Regel");
    let (table_block, rest) = rest.split_once('}').expect("Ende .md-tabelle table");
    let (_, rest) = rest
        .split_once(".md-tabelle th {")
        .expect(".md-tabelle th Regel");
    let (th_block, rest) = rest.split_once('}').expect("Ende .md-tabelle th");
    let (_, rest) = rest
        .split_once(".md-tabelle td {")
        .expect(".md-tabelle td Regel");
    let (td_block, _) = rest.split_once('}').expect("Ende .md-tabelle td");

    assert!(table_block.contains("overflow-wrap: normal;"));
    assert!(table_block.contains("word-break: normal;"));
    assert!(table_block.contains("font-variant-numeric: tabular-nums;"));
    assert!(th_block.contains("white-space: nowrap;"));
    assert!(th_block.contains("overflow-wrap: normal;"));
    assert!(th_block.contains("word-break: normal;"));
    assert!(td_block.contains("overflow-wrap: normal;"));
    assert!(td_block.contains("word-break: normal;"));
}

#[test]
fn composer_sichtbarkeit_und_folge_popup_ohne_ueberdeckung() {
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");

    let (_, nach_disabled) = css
        .split_once(".knopf.primaer:disabled {")
        .expect(".knopf.primaer:disabled");
    let (disabled_block, _) = nach_disabled.split_once('}').expect("Ende disabled");
    assert!(disabled_block.contains("opacity: 1;"));
    assert!(disabled_block.contains("color: var(--text-2);"));

    let (_, nach_popup) = css.split_once(".folge-popup {").expect(".folge-popup");
    let (popup_block, _) = nach_popup.split_once('}').expect("Ende .folge-popup");
    assert!(!popup_block.contains("position: absolute;"));
    assert!(popup_block.contains("pointer-events: none;"));

    assert!(css.contains(".composer-box:has(.composer-feld:focus)"));
    assert!(!css.contains(".composer-box:focus-within"));

    let (_, nach_hinweis) = css
        .split_once(".composer-hinweis {")
        .expect(".composer-hinweis");
    let (hinweis_block, _) = nach_hinweis
        .split_once('}')
        .expect("Ende .composer-hinweis");
    assert!(hinweis_block.contains("margin-left: auto;"));

    assert!(js.contains("$(\"folge-senden\").title = laeuftKette"));
    assert!(js.contains("w.hidden = sel.value !== \"full\";"));
    assert!(js.contains("sel.title = beschreibung.trim();"));
    assert!(js.contains("eSel.title = \"Denktiefe\";"));
}

#[test]
fn folge_interrupt_bricht_lauf_ab_und_startet_sofort_ohne_queue_stoerung() {
    let html = include_str!("../src/web/index.html");
    let js = include_str!("../src/web/app.js");
    for marker in ["id=\"folge-unterbrechen\"", "id=\"i-stop\""] {
        assert!(html.contains(marker), "index.html ohne {marker}");
    }
    for marker in [
        "body.interrupt = true;",
        "starteWarteschlangenEintragSofort",
        "/now",
    ] {
        assert!(js.contains(marker), "app.js ohne {marker}");
    }

    let (_verz, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let vorlage = fs::read_to_string(stream_pfad("claude/claude-partial.jsonl")).expect("Vorlage");
    let strom_pfad = cwd.join("interrupt-strom.jsonl");
    let cwd_json = serde_json::to_string(&cwd.to_string_lossy()).expect("cwd");
    fs::write(
        &strom_pfad,
        vorlage.replace(
            "\"cwd\":\"/tmp/kalnor-fixture\"",
            &format!("\"cwd\":{cwd_json}"),
        ),
    )
    .expect("Strom schreiben");
    let stream = strom_pfad.to_string_lossy().into_owned();

    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    let start = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": format!("langsam:1000:{stream}")
        }),
    );
    assert_eq!(start.status().as_u16(), 202);
    let run1 = json_antwort(start)["run_id"].as_str().unwrap().to_owned();
    warte_auf_zustand(&server, &cookie, &run1, &["running"]);
    let ses_ende = Instant::now() + FRIST;
    let mut ses_ok = false;
    while Instant::now() < ses_ende {
        let d = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        let hat_ses = d["events"].as_array().is_some_and(|ev| {
            ev.iter().any(|e| {
                e["type"] == "run_started"
                    && e["payload"]["session_id"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && s != "unknown")
            })
        });
        if hat_ses {
            ses_ok = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(ses_ok, "run1 hat keine session_id gemeldet");

    // 1. enqueue + interrupt zusammen werden mit 400 abgelehnt; Lauf bleibt aktiv.
    let (s_both, j_both) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": stream.clone(), "enqueue": true, "interrupt": true}),
    );
    assert_eq!(s_both, 400, "{j_both}");

    // 2. Ungueltiges Backend darf den laufenden Job NICHT abbrechen.
    let (s_bad, j_bad) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": stream.clone(), "backend": "unbekannt", "interrupt": true}),
    );
    assert_eq!(s_bad, 400, "{j_bad}");

    // Einreihen funktioniert weiter -> laufender Job ist noch aktiv.
    let (s_enq, j_enq) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": "wird durch interrupt verworfen", "enqueue": true}),
    );
    assert_eq!(s_enq, 202, "{j_enq}");

    // 3. Sofort unterbrechen und neu starten.
    let (s_int, j_int) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": "Bitte auch die Tests prüfen.", "interrupt": true}),
    );
    assert_eq!(s_int, 202, "{j_int}");
    let run2 = j_int["run_id"].as_str().unwrap().to_owned();
    assert_ne!(run2, run1);

    assert_eq!(
        warte_auf_zustand(
            &server,
            &cookie,
            &run1,
            &["cancelled", "failed", "succeeded"]
        ),
        "cancelled"
    );
    assert_eq!(
        warte_auf_zustand(
            &server,
            &cookie,
            &run2,
            &["succeeded", "failed", "cancelled"]
        ),
        "succeeded"
    );
    let ersatz = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run2}")));
    assert_eq!(
        ersatz["task"],
        format!("langsam:1000:{stream}\n\nSupplement:\nBitte auch die Tests prüfen.")
    );
    thread::sleep(Duration::from_millis(200));

    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    assert_eq!(detail["queued"], serde_json::json!([]));
    assert!(
        detail["queue_notice"].is_null(),
        "kein fehlerhaftes 'Warteschlange gestoppt' nach gewolltem Interrupt: {detail}"
    );
    assert_eq!(
        detail["conversation"],
        serde_json::json!([run1, run2]),
        "{detail}"
    );
    server.stoppen();
}

#[test]
fn appearance_api_is_shared_and_rejects_unknown_palettes() {
    let (_temp, data, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&data, &home, &[]);
    let cookie = anmelden(&server);
    let path = "/api/settings/appearance";

    let initial = json_antwort(get_cookie(&server, &cookie, path));
    assert_eq!(initial["configured"], false);
    assert_eq!(initial["theme"], "dark");
    assert_eq!(initial["palette_dark"], "kalnor-lime-dark");

    let chosen = serde_json::json!({
        "theme": "dark",
        "palette_light": "solarized-light",
        "palette_dark": "dracula"
    });
    let (saved_status, _) = post_status(&server, &cookie, path, chosen.clone());
    assert_eq!(saved_status, 200);
    let current = json_antwort(get_cookie(&server, &cookie, path));
    assert_eq!(current["configured"], true);
    assert_eq!(current["theme"], chosen["theme"]);
    assert_eq!(current["palette_dark"], chosen["palette_dark"]);

    let (invalid_status, _) = post_status(
        &server,
        &cookie,
        path,
        serde_json::json!({
            "theme": "dark",
            "palette_light": "unknown",
            "palette_dark": "dracula"
        }),
    );
    assert_eq!(invalid_status, 400);
    let after_rejection = json_antwort(get_cookie(&server, &cookie, path));
    assert_eq!(after_rejection["palette_light"], chosen["palette_light"]);
    server.stoppen();
}

#[test]
fn warteschlange_eintrag_sofort_starten_unterbricht_lauf_und_behaelt_rest() {
    let (_verz, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let vorlage = fs::read_to_string(stream_pfad("claude/claude-partial.jsonl")).expect("Vorlage");
    let strom_pfad = cwd.join("queue-now-strom.jsonl");
    let cwd_json = serde_json::to_string(&cwd.to_string_lossy()).expect("cwd");
    fs::write(
        &strom_pfad,
        vorlage.replace(
            "\"cwd\":\"/tmp/kalnor-fixture\"",
            &format!("\"cwd\":{cwd_json}"),
        ),
    )
    .expect("Strom schreiben");
    let stream = strom_pfad.to_string_lossy().into_owned();

    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    // Fehlerfaelle der Route.
    assert_eq!(
        post_status(
            &server,
            &cookie,
            "/api/chains/nicht-gueltig/queue/1/now",
            serde_json::json!({})
        )
        .0,
        400
    );

    let start = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": format!("langsam:1000:{stream}")
        }),
    );
    assert_eq!(start.status().as_u16(), 202);
    let run1 = json_antwort(start)["run_id"].as_str().unwrap().to_owned();
    warte_auf_zustand(&server, &cookie, &run1, &["running"]);
    let ses_ende = Instant::now() + FRIST;
    let mut ses_ok = false;
    while Instant::now() < ses_ende {
        let d = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        let hat_ses = d["events"].as_array().is_some_and(|ev| {
            ev.iter().any(|e| {
                e["type"] == "run_started"
                    && e["payload"]["session_id"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && s != "unknown")
            })
        });
        if hat_ses {
            ses_ok = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(ses_ok, "run1 hat keine session_id gemeldet");

    assert_eq!(
        post_status(
            &server,
            &cookie,
            &format!("/api/chains/{run1}/queue/keine-zahl/now"),
            serde_json::json!({})
        )
        .0,
        400
    );
    assert_eq!(
        post_status(
            &server,
            &cookie,
            &format!("/api/chains/{run1}/queue/999999/now"),
            serde_json::json!({})
        )
        .0,
        404
    );

    // Zwei Eintraege einreihen (#1 und #2).
    let (s1, q1) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": stream.clone(), "enqueue": true}),
    );
    assert_eq!(s1, 202, "{q1}");
    let qid1 = q1["queue_id"].as_u64().unwrap();

    let (s2, q2) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": stream, "enqueue": true}),
    );
    assert_eq!(s2, 202, "{q2}");

    // Eintrag #1 sofort starten -> run1 abbrechen, run2 (#1) startet sofort, #2 bleibt danach automatisch in der Queue und startet nach run2!
    let (snow, jnow) = post_status(
        &server,
        &cookie,
        &format!("/api/chains/{run1}/queue/{qid1}/now"),
        serde_json::json!({}),
    );
    assert_eq!(snow, 202, "{jnow}");
    let run2 = jnow["run_id"].as_str().unwrap().to_owned();
    assert_ne!(run2, run1);

    assert_eq!(
        warte_auf_zustand(
            &server,
            &cookie,
            &run1,
            &["cancelled", "failed", "succeeded"]
        ),
        "cancelled"
    );
    assert_eq!(
        warte_auf_zustand(
            &server,
            &cookie,
            &run2,
            &["succeeded", "failed", "cancelled"]
        ),
        "succeeded"
    );

    let ende = Instant::now() + FRIST;
    let run3 = loop {
        let d = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        let conv = d["conversation"].as_array().unwrap();
        if conv.len() >= 3 && d["queued"].as_array().unwrap().is_empty() {
            break conv[2].as_str().unwrap().to_owned();
        }
        assert!(
            Instant::now() < ende,
            "Zweiter Queue-Eintrag wurde nicht automatisch nach run2 gestartet: {d}"
        );
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(
        warte_auf_zustand(
            &server,
            &cookie,
            &run3,
            &["succeeded", "failed", "cancelled"]
        ),
        "succeeded"
    );
    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    assert!(detail["queue_notice"].is_null(), "{detail}");
    assert!(
        detail["conversation"] == serde_json::json!([run1, run2, run3]),
        "{detail}"
    );
    server.stoppen();
}

#[test]
fn detail_json_liefert_git_stand_und_ui_hat_branch_und_arbeitskopie_status() {
    let html = include_str!("../src/web/index.html");
    let js = include_str!("../src/web/app.js");
    for marker in ["id=\"d-arbeitsraum-git\"", "id=\"d-arbeitsraum-ak\""] {
        assert!(html.contains(marker), "index.html ohne {marker}");
    }
    assert!(js.contains("git.branch"));
    assert!(js.contains("Working copy: 0 changes"));

    let (_verz, daten, cwd, home) = neues_umfeld();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-b", "feat/demo-app-probe"])
            .current_dir(&cwd)
            .status()
            .expect("git init")
            .success()
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);
    let start = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend": "claude", "cwd": cwd, "prompt": "haengt"}),
    );
    assert_eq!(start.status().as_u16(), 202);
    let run1 = json_antwort(start)["run_id"].as_str().unwrap().to_owned();
    warte_auf_zustand(&server, &cookie, &run1, &["running"]);

    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    assert_eq!(detail["git"]["repo"], true, "{detail}");
    assert_eq!(detail["git"]["branch"], "feat/demo-app-probe", "{detail}");
    assert_eq!(detail["pending_changes"], 0, "{detail}");

    let _ = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/cancel"),
        serde_json::json!({}),
    );
    server.stoppen();
}

#[test]
fn worktree_parameter_und_validierung() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let argumente = home.join("argumente.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nprintf 'run: run_00000000000000000000000000000077\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);

    // Ungueltige Branch-Namen oder worktree_branch ohne worktree -> 400.
    for body in [
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"t","access":"write","worktree":true,"worktree_branch":"-bad"}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"t","access":"write","worktree":true,"worktree_branch":"main"}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"t","access":"write","worktree":false,"worktree_branch":"kalnor/ok"}),
    ] {
        let antwort = post_json(&server, &cookie, "/api/runs", body);
        assert_eq!(antwort.status().as_u16(), 400);
    }

    // Gueltiges worktree + worktree_branch reicht --worktree und --worktree-branch an CLI weiter.
    let ok = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"t","access":"write","worktree":true,"worktree_branch":"kalnor/demo-web"}),
    );
    assert_eq!(ok.status().as_u16(), 202);
    let text = fs::read_to_string(&argumente).expect("Args lesen");
    let zeilen: Vec<&str> = text.lines().collect();
    assert!(zeilen.contains(&"--worktree"), "{text}");
    assert!(
        zeilen
            .windows(2)
            .any(|p| p == ["--worktree-branch", "kalnor/demo-web"]),
        "{text}"
    );
    server.stoppen();
}

#[test]
fn worktree_detail_merge_konflikt_und_discard() {
    let html = include_str!("../src/web/index.html");
    let js = include_str!("../src/web/app.js");
    for marker in [
        "id=\"c-worktree\"",
        "id=\"d-arbeitsraum-wt\"",
        "id=\"d-wt-mergen\"",
        "id=\"d-wt-verwerfen\"",
    ] {
        assert!(html.contains(marker), "index.html ohne {marker}");
    }
    assert!(js.contains("/worktree/merge"));
    assert!(js.contains("/worktree/discard"));

    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&cwd, &["init", "-b", "main"]);
    git(&cwd, &["config", "user.name", "Test"]);
    git(&cwd, &["config", "user.email", "test@example.com"]);
    fs::write(cwd.join("README.md"), "basis\n").expect("README");
    git(&cwd, &["add", "README.md"]);
    git(&cwd, &["commit", "-m", "init"]);

    // Lauf 1 mit GitWorktree (uncommittete Aenderung -> commit_dirty testen + merge).
    let run1 = RunId::parse("run_00000000000000000000000000000081").expect("RunId");
    let sess1 = "sess_11111111111111111111111111111181";
    let wt1 = kalnor::git_worktree::GitWorktree::anlegen(
        &daten,
        sess1,
        &cwd,
        Some("kalnor/web-merge"),
        run1.as_str(),
    )
    .expect("wt1");
    fs::write(wt1.baum().join("feature.txt"), "fertig\n").expect("feature");

    // Lauf 2 mit GitWorktree zum Testen von Discard.
    let run2 = RunId::parse("run_00000000000000000000000000000082").expect("RunId");
    let sess2 = "sess_22222222222222222222222222222282";
    let wt2 = kalnor::git_worktree::GitWorktree::anlegen(
        &daten,
        sess2,
        &cwd,
        Some("kalnor/web-discard"),
        run2.as_str(),
    )
    .expect("wt2");
    fs::write(wt2.baum().join("weg.txt"), "weg\n").expect("weg");

    let speicher = ledger_direkt(&daten);
    for (run_id, sess) in [(&run1, sess1), (&run2, sess2)] {
        speicher.anlegen(run_id).expect("anlegen");
        lauf_in_zustand(&speicher, run_id, "succeeded");
        run_started_anhaengen(&speicher, run_id, "claude", Some(sess), None, &cwd);
    }
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    // GET /api/runs/{run1} zeigt aktiven Worktree mit 1 dirty File.
    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    assert_eq!(detail["worktree"]["active"], true, "{detail}");
    assert_eq!(detail["worktree"]["branch"], "kalnor/web-merge", "{detail}");
    assert_eq!(detail["worktree"]["dirty_files"], 1, "{detail}");

    // Merge ohne commit_dirty schlaegt mit 409 dirty fehl.
    let (st_dirty, j_dirty) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/worktree/merge"),
        serde_json::json!({"commit_dirty": false, "keep": false}),
    );
    assert_eq!(st_dirty, 409, "{j_dirty}");
    assert_eq!(j_dirty["reason"], "dirty", "{j_dirty}");
    assert!(!cwd.join("feature.txt").exists());

    // Merge mit commit_dirty committet, merged und raeumt auf.
    let (st_ok, j_ok) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/worktree/merge"),
        serde_json::json!({"commit_dirty": true, "keep": false}),
    );
    assert_eq!(st_ok, 200, "{j_ok}");
    assert_eq!(j_ok["merged"], true, "{j_ok}");
    assert_eq!(j_ok["auto_committed"], true, "{j_ok}");
    assert_eq!(j_ok["cleaned_up"], true, "{j_ok}");
    assert_eq!(
        fs::read_to_string(cwd.join("feature.txt")).expect("merged"),
        "fertig\n"
    );

    let detail_nachher = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    assert!(detail_nachher["worktree"].is_null(), "{detail_nachher}");

    // Discard fuer run2 -> 200, danach 404.
    let (st_disc, j_disc) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run2}/worktree/discard"),
        serde_json::json!({}),
    );
    assert_eq!(st_disc, 200, "{j_disc}");
    assert_eq!(j_disc["discarded"], true, "{j_disc}");
    assert!(!cwd.join("weg.txt").exists());

    let (st_404, _) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run2}/worktree/discard"),
        serde_json::json!({}),
    );
    assert_eq!(st_404, 404);

    server.stoppen();
}

#[test]
fn verlaufsschritte_und_schwarmnachrichten() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("node fehlt: Verlaufsschritte und Schwarmnachrichten übersprungen");
        return;
    }
    let aus = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/js/verlaufsschritte.js"
        ))
        .output()
        .expect("node");
    assert!(
        aus.status.success(),
        "Verlaufsschritte und Schwarmnachrichten: {}",
        String::from_utf8_lossy(&aus.stderr)
    );
    let css = ALLE_CSS;
    for marker in [
        ".schritt-marke::after",
        "rotate(45deg)",
        ".schritt-marke[data-art=\"antwort\"]::before",
        "border: 2.5px solid currentColor",
        ".schritt-gruppe-zahl",
        "data-art=\"gruppe\"",
    ] {
        assert!(
            css.contains(marker),
            "app.css ohne Stationen-Spur: {marker}"
        );
    }
    let marke_block = css
        .split(".schritt-marke::before {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .expect(".schritt-marke::before-Block");
    assert!(
        !marke_block.contains("height: 2px;"),
        "Alte horizontale Strich-Marke noch vorhanden"
    );
}

#[test]
fn details_aktivitaet_bereich_und_subagenten_erkennung() {
    let html = include_str!("../src/web/index.html");
    let js = include_str!("../src/web/app.js");
    for marker in [
        "data-bereich=\"aktivitaet\"",
        "id=\"d-akt-phase\"",
        "id=\"d-akt-schritte\"",
        "id=\"d-akt-sub\"",
        "id=\"d-akt-sub-meta\"",
    ] {
        assert!(html.contains(marker), "index.html ohne {marker}");
    }
    for marker in [
        "id: \"aktivitaet\"",
        "istSubagentWerkzeug",
        "extrahierenAktivitaet",
    ] {
        assert!(js.contains(marker), "app.js ohne {marker}");
    }

    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }
    let slice_start = js.find("function erstePlanZeile(").expect("erstePlanZeile");
    let slice_end = js
        .find("function leereAktivitaet(")
        .expect("leereAktivitaet");
    let helper_js = &js[slice_start..slice_end];
    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n\
         function unbekannt(v) {{ return v === undefined || v === null || v === 'unknown'; }}\n\
         function kuerzen(s, n) {{ return String(s || '').slice(0, n); }}\n\
         function werkzeugZiel() {{ return ''; }}\n\
         {helper_js}\n\
         const events = [\n\
           {{ type: 'tool_call', payload: {{ call_id: 'c1', name: 'enter_plan_mode', input: {{}} }} }},\n\
           {{ type: 'tool_call', payload: {{ call_id: 'c2', name: 'exit_plan_mode', input: {{ plan: '# Plan' }} }} }},\n\
           {{ type: 'tool_call', payload: {{ call_id: 'c3', name: 'update_steps', input: {{ steps: [{{ status: 'done', title: 'A' }}, {{ status: 'in_progress', title: 'B' }}] }} }} }},\n\
           {{ type: 'tool_call', payload: {{ call_id: 'c4', name: 'invoke_subagent', input: {{ Role: 'Builder', TypeName: 'builder' }} }} }},\n\
           {{ type: 'tool_result', payload: {{ call_id: 'c4', is_error: false }} }},\n\
           {{ type: 'tool_call', payload: {{ call_id: 'c5', name: 'Agent', input: {{ description: 'Recherche', subagent_type: 'Explore' }} }} }}\n\
         ];\n\
         const a = extrahierenAktivitaet(events, true);\n\
         if (a.phase !== 'Umsetzung' || a.planWechsel !== 2) throw new Error('phase');\n\
         if (a.werkzeugAnzahl !== 5 || a.schritte.length !== 2 || a.schritteErledigt !== 1) throw new Error('steps');\n\
         if (a.subagenten.length !== 2 || a.subAktiv !== 1) throw new Error('subagents: ' + JSON.stringify(a));\n\
         if (a.subagenten[0].status !== 'fertig' || a.subagenten[1].status !== 'laeuft') throw new Error('status');\n\
         if (a.subagenten[1].typ !== 'Explore') throw new Error('claude type');\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn folge_basis_behalt_backend_und_modell_vor_run_started() {
    let js = include_str!("../src/web/app.js");
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }
    let slice_start = js.find("const CLI_BACKENDS =").expect("CLI_BACKENDS");
    let slice_end = js.find("function folgeEffektiv(").expect("folgeEffektiv");
    let folge_logic = &js[slice_start..slice_end];
    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n\
         const D = {{ id: 'run_1', wurzel: 'run_1', ids: ['run_1', 'run_2'], runs: new Map(), queued: [], extra: [] }};\n\
         const listen = new Map();\n\
         function unbekannt(v) {{ return v === undefined || v === null || v === 'unknown'; }}\n\
         function listenLauf(id) {{ return listen.get(id) || {{}}; }}\n\
         function startPayload(d) {{\n\
           const ev = d && Array.isArray(d.events) ? d.events.find((e) => e && e.type === 'run_started') : null;\n\
           return ev && ev.payload ? ev.payload : {{}};\n\
         }}\n\
         let fakeZ = {{ backend: '', model: '', effort: '', backendGewaehlt: false, modelGewaehlt: false, effortGewaehlt: false, letztesGesendet: null }};\n\
         function folgeZ() {{ return fakeZ; }}\n\
         {folge_logic}\n\
         const backends = [\n\
           {{ backend: 'claude', models: [{{ id: 'claude-haiku-5-5', default: true }}] }},\n\
           {{ backend: 'agy', models: [{{ id: 'gemini-pro-orchestrator-neon', default: true }}, {{ id: 'gemini-pro-high' }}] }}\n\
         ];\n\
         // 0) agy und anthropic-api effort_levels liefern ihre Effort-Stufen.\n\
         const agyStufen = effortStufen({{ backend: 'agy' }}, null);\n\
         if (JSON.stringify(agyStufen) !== JSON.stringify(['low', 'medium', 'high', 'xhigh', 'max'])) {{\n\
           throw new Error('agy effortStufen falsch: ' + JSON.stringify(agyStufen));\n\
         }}\n\
         const apiStufen = effortStufen({{ backend: 'anthropic-api' }}, {{ id: 'claude-sonnet', effort_levels: ['low', 'medium', 'high'] }});\n\
         if (JSON.stringify(apiStufen) !== JSON.stringify(['low', 'medium', 'high'])) {{\n\
           throw new Error('anthropic-api effortStufen falsch: ' + JSON.stringify(apiStufen));\n\
         }}\n\
         const agyNeonStufen = effortStufen({{ backend: 'agy' }}, {{ id: 'gemini-4-neon', effort_levels: ['low', 'medium', 'high', 'xhigh'] }});\n\
         if (JSON.stringify(agyNeonStufen) !== JSON.stringify(['low', 'medium', 'high', 'xhigh'])) {{\n\
           throw new Error('agy modellbezogene effortStufen falsch: ' + JSON.stringify(agyNeonStufen));\n\
         }}\n\
         if (effortStandardText({{ id: 'gemini-4-neon', effort_default: 'medium' }}) !== 'Model default (Mittel)') {{\n\
           throw new Error('Standardstufe fehlt in der Beschriftung');\n\
         }}\n\
         if (effortStandardText({{ id: 'claude-haiku-5-5' }}) !== 'Model default' || effortStandardText(null) !== 'Model default') {{\n\
           throw new Error('unbekannte Standardstufe darf nicht erfunden werden');\n\
         }}\n\
         // 0b) Konkreter agy-Slug aus run_started wird auf Basismodell + Effort normalisiert.\n\
         const normAgy = folgeEffektivLogik(\n\
           {{ backend: 'agy', model: 'gemini-4-neon-high', effort: '' }},\n\
           {{ backend: '', model: '', effort: '', backendGewaehlt: false, modelGewaehlt: false, effortGewaehlt: false }},\n\
           [{{ backend: 'agy', models: [{{ id: 'gemini-4-neon', effort_levels: ['low', 'medium', 'high', 'xhigh'] }}] }}]\n\
         );\n\
         if (normAgy.modell !== 'gemini-4-neon' || normAgy.effort !== 'high') {{\n\
           throw new Error('agy Slug-Normalisierung fehlgeschlagen: ' + JSON.stringify(normAgy));\n\
         }}\n\
         // 1) Vorgaenger hat run_started=agy, neuer Lauf (run_2) ist noch starting ohne run_started -> bleibt auf agy!\n\
         listen.set('run_1', {{ backend: 'agy', model: 'gemini-pro-orchestrator-neon' }});\n\
         listen.set('run_2', {{}});\n\
         D.runs.set('run_1', {{ id: 'run_1', daten: {{ events: [{{ type: 'run_started', payload: {{ backend: 'agy', model: 'gemini-pro-orchestrator-neon' }} }}] }} }});\n\
         D.runs.set('run_2', {{ id: 'run_2', daten: {{ events: [] }} }});\n\
         let eff = folgeEffektivLogik(folgeBasis(D.runs.get('run_2')), fakeZ, backends);\n\
         if (eff.backend !== 'agy' || eff.modell !== 'gemini-pro-orchestrator-neon') {{\n\
           throw new Error('Fallback auf Vorgaenger fehlgeschlagen: ' + JSON.stringify(eff));\n\
         }}\n\
         // 2) Mit letztesGesendet fuer run_2 (z.B. Modellwechsel) gewinnt dieses vor Vorgaenger.\n\
         fakeZ.letztesGesendet = {{ runId: 'run_2', backend: 'agy', model: 'gemini-pro-high', effort: 'high' }};\n\
         eff = folgeEffektivLogik(folgeBasis(D.runs.get('run_2')), fakeZ, backends);\n\
         if (eff.backend !== 'agy' || eff.modell !== 'gemini-pro-high' || eff.prevEffort !== 'high' || eff.effort !== 'high') {{\n\
           throw new Error('letztesGesendet nicht genutzt: ' + JSON.stringify(eff));\n\
         }}\n\
         // 3) Mit Backend claude (hat effortStufen) wird auch eff.effort uebernommen.\n\
         fakeZ.letztesGesendet = {{ runId: 'run_2', backend: 'claude', model: 'claude-haiku-5-5', effort: 'high' }};\n\
         eff = folgeEffektivLogik(folgeBasis(D.runs.get('run_2')), fakeZ, backends);\n\
         if (eff.backend !== 'claude' || eff.modell !== 'claude-haiku-5-5' || eff.effort !== 'high') {{\n\
           throw new Error('claude letztesGesendet nicht genutzt: ' + JSON.stringify(eff));\n\
         }}\n\
         // 4) Vorgaenger nur in listenLauf (D.runs noch nicht geladen) -> trotzdem agy!\n\
         fakeZ.letztesGesendet = null;\n\
         D.runs.delete('run_1');\n\
         eff = folgeEffektivLogik(folgeBasis(D.runs.get('run_2')), fakeZ, backends);\n\
         if (eff.backend !== 'agy' || eff.modell !== 'gemini-pro-orchestrator-neon') {{\n\
           throw new Error('listenLauf Vorgaenger-Fallback fehlgeschlagen: ' + JSON.stringify(eff));\n\
         }}\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn quota_darstellung_und_usage_befehl() {
    let js = include_str!("../src/web/app.js");

    // Statische Pruefung: /usage wird in beiden Sendepfaden abgefangen, bevor ein API-Request gesendet wird.
    let sf_start = js.find("async function sendeFolge(").expect("sendeFolge");
    let sf_sub = &js[sf_start..sf_start + 1200];
    let sf_usage = sf_sub
        .find("fuehreLokalenSlashBefehlAus(prompt, \"folge\")")
        .expect("sendeFolge fuehreLokalenSlashBefehlAus");
    let sf_under = sf_sub
        .find("prompt.trim().startsWith")
        .expect("sendeFolge startsWith");
    assert!(
        sf_usage < sf_under,
        "sendeFolge muss /usage vor dem Senden abfangen"
    );

    let cs_start = js
        .find("async function composerSenden(")
        .expect("composerSenden");
    let cs_sub = &js[cs_start..cs_start + 3000];
    let cs_usage = cs_sub
        .find("fuehreLokalenSlashBefehlAus(prompt, \"composer\")")
        .expect("composerSenden fuehreLokalenSlashBefehlAus");
    let cs_post = cs_sub
        .find("post(\"/api/runs\"")
        .expect("composerSenden post");
    assert!(
        cs_usage < cs_post,
        "composerSenden muss /usage vor /api/runs abfangen"
    );

    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }

    let s_prozent = &js[js.find("function prozentKlasse(").expect("prozentKlasse")
        ..js.find("/* Arbeitsstand:").expect("Arbeitsstand")];
    let s_reset = &js[js.find("const RESET_ZEIT =").expect("RESET_ZEIT")
        ..js.find("function quotaBetrag(").expect("quotaBetrag")];
    let s_wert = &js[js.find("function quotaWert(").expect("quotaWert")
        ..js.find("function lokalServerText(")
            .expect("lokalServerText")];
    let s_fuellen = &js[js
        .find("function quotaWerteFuellen(")
        .expect("quotaWerteFuellen")
        ..js.find("/* ---------- Einstellungen:")
            .expect("Einstellungen")];
    let s_usage = &js[js
        .find("const LOKALE_SLASH_BEFEHLE =")
        .expect("LOKALE_SLASH_BEFEHLE")
        ..js.find("async function sendeFolge(").expect("sendeFolge")];

    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n\
         function mkNode(cls) {{\n\
           const classes = new Set(cls ? cls.split(/\\s+/).filter(Boolean) : []);\n\
           return {{\n\
             children: [],\n\
             textContent: '',\n\
             title: '',\n\
             hidden: false,\n\
             parentElement: null,\n\
             dataset: {{}},\n\
             classList: {{ add: (c) => classes.add(c), has: (c) => classes.has(c), toString: () => Array.from(classes).join(' ') }},\n\
             appendChild(ch) {{ ch.parentElement = this; this.children.push(ch); return ch; }},\n\
             get childElementCount() {{ return this.children.length; }}\n\
           }};\n\
         }}\n\
         const document = {{ createElement: () => mkNode('') }};\n\
         function vorlage(id) {{\n\
           if (id !== 't-quota-wert') throw new Error('unexpected template ' + id);\n\
           const root = mkNode('quota-wert');\n\
           for (const name of ['name', 'wert', 'reset']) {{ const n = mkNode(); n.dataset.f = name; root.appendChild(n); }}\n\
           const balken = mkNode('quota-balken');\n\
           const fuell = mkNode(); fuell.dataset.f = 'fuellung';\n\
           balken.appendChild(fuell);\n\
           root.appendChild(balken);\n\
           return root;\n\
         }}\n\
         function feld(root, name) {{\n\
           for (const ch of root.children) {{\n\
             if (ch.dataset && ch.dataset.f === name) return ch;\n\
             const hit = feld(ch, name);\n\
             if (hit) return hit;\n\
           }}\n\
           return null;\n\
         }}\n\
         function setzeText(root, name, text) {{ const n = feld(root, name); n.textContent = text; return n; }}\n\
         function backendName(b) {{ return b === 'agy' ? 'Antigravity' : b; }}\n\
         function statusText(s) {{ return s; }}\n\
         function quotaBetrag() {{ return {{ text: '', title: '' }}; }}\n\
         {s_prozent}\n\
         {s_reset}\n\
         {s_wert}\n\
         {s_fuellen}\n\
         {s_usage}\n\
         if (!parseLokalerSlashBefehl('/usage') || !parseLokalerSlashBefehl('  /USAGE  ') || parseLokalerSlashBefehl('/usage extra') || parseLokalerSlashBefehl('usage')) {{\n\
           throw new Error('parseLokalerSlashBefehl fehlgeschlagen');\n\
         }}\n\
         const jetztSek = Math.floor(Date.now() / 1000);\n\
         if (relativReset(jetztSek + 4 * 86400 + 14 * 3600 + 49 * 60 + 10) !== 'in 4 Tagen, 14 Std.') {{\n\
           throw new Error('relativReset Tage+Std unerwartet: ' + relativReset(jetztSek + 4 * 86400 + 14 * 3600 + 49 * 60 + 10));\n\
         }}\n\
         if (relativReset(jetztSek + 4 * 3600 + 23 * 60 + 10) !== 'in 4 Std., 23 Min.') {{\n\
           throw new Error('relativReset Std+Min unerwartet: ' + relativReset(jetztSek + 4 * 3600 + 23 * 60 + 10));\n\
         }}\n\
         const zukunft = Math.floor(Date.now() / 1000) + 7200;\n\
         const qAgy = {{\n\
           backend: 'agy',\n\
           status: 'ok',\n\
           kind: 'window',\n\
           values: {{\n\
             buckets: [\n\
               {{\n\
                 id: 'gemini',\n\
                 name: 'Gemini Models',\n\
                 primary: {{ used_per_mille: 262, window_minutes: 300, resets_at: zukunft }},\n\
                 secondary: {{ used_per_mille: 626, window_minutes: 10080, resets_at: zukunft + 86400 }}\n\
               }},\n\
               {{\n\
                 id: '3p',\n\
                 name: 'Claude and GPT models',\n\
                 primary: {{ used_per_mille: 0, window_minutes: 300 }},\n\
                 secondary: {{ used_per_mille: 1000, window_minutes: 10080 }}\n\
               }},\n\
               {{\n\
                 id: 'round',\n\
                 name: 'Rundungsprobe',\n\
                 primary: {{ used_per_mille: 505, window_minutes: 300, resets_at: zukunft }}\n\
               }},\n\
               {{\n\
                 id: 'warn',\n\
                 name: 'Warnschwelle',\n\
                 primary: {{ used_per_mille: 720, window_minutes: 300, resets_at: zukunft }}\n\
               }}\n\
             ]\n\
           }}\n\
         }};\n\
         const werte = mkNode();\n\
         quotaWerteFuellen(qAgy, werte);\n\
         if (werte.children.length !== 6) throw new Error('expected 6 rows, got ' + werte.children.length);\n\
         if (!feld(werte.children[0], 'wert').textContent.includes('74 % frei')) {{\n\
           throw new Error('unerwarteter Werttext: ' + feld(werte.children[0], 'wert').textContent);\n\
         }}\n\
         if (!feld(werte.children[0], 'fuellung').classList.has('b75') || feld(werte.children[0], 'fuellung').classList.has('stufe-warn') || feld(werte.children[0], 'fuellung').classList.has('stufe-kritisch')) {{\n\
           throw new Error('Balkenklasse b75 / ohne Warnstufe erwartet');\n\
         }}\n\
         if (feld(werte.children[2], 'reset').textContent !== 'Reset unknown') {{\n\
           throw new Error('erwartet Reset unknown, war: ' + feld(werte.children[2], 'reset').textContent);\n\
         }}\n\
         if (!feld(werte.children[2], 'wert').textContent.includes('100 % frei')) {{\n\
           throw new Error('0%-Grenzfall unerwartet: ' + feld(werte.children[2], 'wert').textContent);\n\
         }}\n\
         if (!feld(werte.children[3], 'wert').textContent.includes('0 % free') || !feld(werte.children[3], 'fuellung').classList.has('stufe-kritisch')) {{\n\
           throw new Error('100%-Grenzfall / stufe-kritisch unerwartet: ' + feld(werte.children[3], 'wert').textContent);\n\
         }}\n\
         if (!feld(werte.children[4], 'wert').textContent.includes('49 % frei')) {{\n\
           throw new Error('Rundung verletzt 100%-Summe: ' + feld(werte.children[4], 'wert').textContent);\n\
         }}\n\
         if (!feld(werte.children[5], 'fuellung').classList.has('stufe-warn') || feld(werte.children[5], 'fuellung').classList.has('stufe-kritisch')) {{\n\
           throw new Error('72% muss stufe-warn (nicht stufe-kritisch) tragen');\n\
         }}\n\
         const tip = JSON.stringify(quotaUeberblick([qAgy]));\n\
         if (!tip.includes('Gemini Models · 5 Std.') || !tip.includes('Gemini Models · Week')) {{\n\
           throw new Error('Topfname im Tooltip verloren: ' + tip);\n\
         }}\n\
         if (!tip.includes('74 % frei') || !tip.includes('Reset unknown')) {{\n\
           throw new Error('falscher Reset-Zusatz im Tooltip: ' + tip);\n\
         }}\n"
    );

    let css = ALLE_CSS;
    assert!(
        css.contains(".quota-wert {\n  display: flex;\n  flex-wrap: wrap;"),
        "Quota-Zeile muss Flexbox mit Wrap verwenden, um Ueberlappungen auszuschliessen"
    );
    assert!(
        css.contains(".quota-reset {\n  flex: 1 0 100%;"),
        "Reset-Zeile muss volle Breite erhalten statt wortweise umzubrechen"
    );
    assert!(
        css.contains(".quota-balken > span.stufe-warn")
            && css.contains(".quota-balken > span.stufe-kritisch"),
        "Warn- und Kritisch-Stufen fuer Quota-Balken fehlen"
    );

    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn kette_bleibt_fortsetzbar_nach_lauf_ohne_run_started() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let basis = RunId::parse("run_00000000000000000000000000000071").expect("Basis");
    let ohne_start = RunId::parse("run_00000000000000000000000000000072").expect("OhneStart");
    let session = "sess_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&basis).expect("anlegen basis");
    lauf_in_zustand(&speicher, &basis, "cancelled");
    run_started_anhaengen(
        &speicher,
        &basis,
        "claude",
        Some(session),
        Some("claude-sonnet-4-5"),
        &cwd,
    );
    task_submitted_anhaengen(&speicher, &basis, "hauptauftrag", None);

    speicher.anlegen(&ohne_start).expect("anlegen ohne_start");
    lauf_in_zustand(&speicher, &ohne_start, "succeeded");
    task_submitted_anhaengen(&speicher, &ohne_start, "/usage", Some(basis.as_str()));
    drop(speicher);

    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    let detail = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", ohne_start.as_str()),
    ));
    assert_eq!(detail["resumable"], true, "{detail}");

    let liste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let eintrag = liste
        .as_array()
        .expect("Laufliste")
        .iter()
        .find(|lauf| lauf["run_id"] == ohne_start.as_str())
        .expect("Eintrag ohne_start");
    assert_eq!(eintrag["resumable"], true, "{eintrag}");
    assert_eq!(eintrag["backend"], "claude", "{eintrag}");
    assert_eq!(eintrag["model"], "claude-sonnet-4-5", "{eintrag}");

    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/follow-up", ohne_start.as_str()),
        serde_json::json!({"prompt": "mach weiter"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    server.stoppen();
}

#[test]
fn hdpi_skalierung_und_rem_umstellung() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");

    for wert in ["auto", "100", "115", "130", "145"] {
        assert!(
            html.contains(&format!("data-skalierung-wahl=\"{wert}\"")),
            "index.html ohne Skalierungs-Knopf {wert}"
        );
    }
    assert!(css.contains("font-size: 16px;"));
    assert!(css.contains("data-skalierung=\"130\""));
    assert!(
        !css.contains("@media (min-width: 1920px)"),
        "HiDPI-Auto-Zoom-Falle 1920px darf nicht mehr existieren"
    );
    assert!(
        !css.contains("@media (min-width: 2560px)"),
        "HiDPI-Auto-Zoom-Falle 2560px darf nicht mehr existieren"
    );
    assert!(!css.contains("font-size: 12px"));
    assert!(!css.contains("font-size: 14px"));
    assert!(js.contains("skalierungAnwenden"));
}

#[test]
fn lokale_slash_befehle_und_ui_profil_generator() {
    let js = include_str!("../src/web/app.js");
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }

    let s_slash = &js[js
        .find("const LOKALE_SLASH_BEFEHLE =")
        .expect("LOKALE_SLASH_BEFEHLE")
        ..js.find("async function sendeFolge(").expect("sendeFolge")];
    let s_profil = &js[js.find("function kommaliste(").expect("kommaliste")
        ..js.find("const EIN_UI_PROFIL =").expect("EIN_UI_PROFIL")];

    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n\
         {s_slash}\n\
         {s_profil}\n\
         const erwartet = [\n\
           ['/usage', 'kontingente'], ['/quota', 'kontingente'], ['/cost', 'kosten'],\n\
           ['/status', 'status'], ['/diff', 'diff'], ['/changes', 'diff'],\n\
           ['/model', 'modell'], ['/models', 'modell'], ['/mcp', 'einstellungen'],\n\
           ['/settings', 'einstellungen'], ['/config', 'einstellungen'],\n\
           ['/clear', 'neu'], ['/new', 'neu'], ['/help', 'hilfe'],\n\
           ['/exit', 'hinweis'], ['/quit', 'hinweis'],\n\
           ['/login', 'hinweis'], ['/logout', 'hinweis'], ['/schedule', 'hinweis']\n\
         ];\n\
         for (const [b, akt] of erwartet) {{\n\
           const res = parseLokalerSlashBefehl('  ' + b.toUpperCase() + ' ');\n\
           if (!res || res.aktion !== akt) throw new Error('Befehl ' + b + ': ' + JSON.stringify(res));\n\
         }}\n\
         const cp = parseLokalerSlashBefehl('/compact fokus');\n\
         if (!cp || cp.aktion !== 'compact' || cp.argument !== 'fokus') throw new Error('compact: ' + JSON.stringify(cp));\n\
         for (const pass of ['/plan', '/review', '/swarm', '/crew-debug', '/usage extra', 'normale frage']) {{\n\
           if (parseLokalerSlashBefehl(pass) !== null) throw new Error('Darf nicht abgefangen werden: ' + pass);\n\
         }}\n\
         const jsonObj = baueUiProfilJson({{\n\
           domain: 'business-clean',\n\
           language: 'de',\n\
           address_form: 'sie',\n\
           layout_mode: 'reading-centered',\n\
           max_button_chars: '42',\n\
           banned_fonts_text: 'Inter, Roboto',\n\
           allow_terms_text: 'API, JSON',\n\
           forbidden_terms_text: 'Phase 1',\n\
           token_files_text: 'src/app.css',\n\
           stildateien_text: 'src/app.css',\n\
           source_files_text: 'src/index.html'\n\
         }});\n\
         process.stdout.write(JSON.stringify(jsonObj));\n"
    );

    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let tmp = tempfile::tempdir().unwrap();
    let profil_dir = tmp.path().join(".kalnor");
    std::fs::create_dir_all(&profil_dir).unwrap();
    std::fs::write(profil_dir.join("ui-profile.json"), &out.stdout).unwrap();
    let geladen = kalnor::ui_check::lade_profil(tmp.path(), None, None)
        .expect("Erzeugte ui-profile.json muss Schema-valide sein");
    assert_eq!(geladen.address_form, "sie");
    assert_eq!(geladen.copy.max_button_chars, 42);
}

#[test]
fn farbfamilien_und_darstellungsmodus_sind_verbunden() {
    let css = include_str!("../src/web/css/themes.css");
    let html = include_str!("../src/web/index.html");
    let js = include_str!("../src/web/app.js");

    for light in ["github-light", "solarized-light", "catppuccin-latte"] {
        assert!(
            css.contains(&format!(
                ":root[data-resolved-theme=\"light\"][data-palette-light=\"{light}\"]"
            )),
            "themes.css ohne Light-Palette {light}"
        );
        assert!(
            !css.contains(&format!(
                ":root:not([data-theme=\"dark\"])[data-palette-light=\"{light}\"]"
            )),
            "themes.css darf keine doppelte @media-Light-Palette {light} enthalten"
        );
    }
    for dark in ["monokai", "catppuccin-mocha", "dracula"] {
        assert!(
            css.contains(&format!(
                ":root[data-resolved-theme=\"dark\"][data-palette-dark=\"{dark}\"]"
            )),
            "themes.css ohne Dark-Palette {dark}"
        );
        assert!(
            !css.contains(&format!(
                ":root:not([data-theme=\"light\"])[data-palette-dark=\"{dark}\"]"
            )),
            "themes.css darf keine doppelte @media-Dark-Palette {dark} enthalten"
        );
    }
    assert!(js.contains("resolvedThemeAktualisieren"));
    for id in ["am-palette-family", "ein-palette-family"] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "index.html ohne {id}"
        );
    }
    for id in ["am-theme-cycle", "ein-theme-cycle"] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "index.html ohne {id}"
        );
    }
    for family in [
        "lime", "ink", "coast", "sand", "forest", "copper", "berry", "lavender", "graphite",
        "cocoa",
    ] {
        assert!(
            html.contains(&format!("value=\"{family}\"")),
            "Farbfamilie {family} fehlt"
        );
    }
    assert!(!html.contains("id=\"am-palette-light\""));
    assert!(!html.contains("id=\"ein-palette-dark\""));
    assert!(js.contains("const THEME_FAMILIEN"));
    assert!(js.contains("themeCycleKnopfSynchronisieren"));

    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }
    let slice = &js[js.find("const PALETTEN_LIGHT =").expect("PALETTEN_LIGHT")
        ..js.find("function themeAnwenden(").expect("themeAnwenden")];
    let script = format!(
        "{slice}\n\
         if (paletteLightAnwenden('github-light') !== 'github-light') throw new Error('light valid');\n\
         if (paletteLightAnwenden('ungueltig') !== 'kalnor-lime-light') throw new Error('light fallback');\n\
         if (paletteDarkAnwenden('monokai') !== 'monokai') throw new Error('dark valid');\n\
         if (paletteDarkAnwenden('ungueltig') !== 'kalnor-lime-dark') throw new Error('dark fallback');\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn sprung_zum_anfang_der_letzten_antwort() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");

    for erwartet in [
        "id=\"d-sprung\"",
        "id=\"d-antwort-anfang\"",
        "id=\"d-unten\"",
        "Last reply",
        "Jump to end",
    ] {
        assert!(html.contains(erwartet), "index.html ohne {erwartet}");
    }
    assert!(
        css.contains(".sprung-leiste {\n  position: absolute;")
            && css.contains("display: inline-flex;"),
        ".sprung-leiste fehlt im CSS"
    );

    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }

    let start = js.find("function nahAmEnde()").expect("nahAmEnde");
    let ende = js
        .find("function haengeEreignisseAn(")
        .expect("haengeEreignisseAn");
    let slice = &js[start..ende];

    let script = format!(
        "const S = {{ ansicht: 'detail' }};\n\
         const D = {{ reiter: 'verlauf', folgen: true }};\n\
         let zielTopWert = 1000;\n\
         let zeigeAntwortKnoten = true;\n\
         const scrolled = [];\n\
         const haupt = {{\n\
           scrollHeight: 2000,\n\
           clientHeight: 800,\n\
           scrollTop: 1200,\n\
           getBoundingClientRect: () => ({{ top: 100 }}),\n\
           scrollTo: (opts) => {{ scrolled.push(opts); haupt.scrollTop = opts.top; }}\n\
         }};\n\
         const antwortKnoten = {{\n\
           getBoundingClientRect: () => ({{ top: zielTopWert }})\n\
         }};\n\
         const untenKnopf = {{ hidden: true }};\n\
         const antwortKnopf = {{ hidden: true }};\n\
         const zeitleiste = {{\n\
           querySelectorAll: (sel) => {{\n\
             if (!sel.includes('article.nachricht') || !sel.includes('.live-segment')) {{\n\
               throw new Error('unerwarteter Selektor: ' + sel);\n\
             }}\n\
             return zeigeAntwortKnoten ? [antwortKnoten] : [];\n\
           }}\n\
         }};\n\
         const $ = (id) => ({{\n\
           haupt,\n\
           zeitleiste,\n\
           'd-unten': untenKnopf,\n\
           'd-antwort-anfang': antwortKnopf\n\
         }})[id] || null;\n\
         {slice}\n\
         // 1. Ganz unten in langer Antwort (diff = -600, nahAmEnde = true)\n\
         haupt.scrollTop = 1200;\n\
         zielTopWert = -500;\n\
         aktualisiereUntenKnopf();\n\
         if (untenKnopf.hidden !== true) throw new Error('Fall 1: d-unten sollte hidden sein');\n\
         if (antwortKnopf.hidden !== false) throw new Error('Fall 1: d-antwort-anfang sollte sichtbar sein');\n\
         // 2. Klick auf Letzte Antwort setzt D.folgen = false und scrollt zum Anfang (-16px Abstand)\n\
         zurLetztenAntwort(true);\n\
         if (D.folgen !== false) throw new Error('Fall 2: D.folgen sollte false sein');\n\
         if (haupt.scrollTop !== 584) throw new Error('Fall 2: scrollTop erwartet 584, war ' + haupt.scrollTop);\n\
         if (!scrolled.length || scrolled[scrolled.length - 1].behavior !== 'smooth') throw new Error('Fall 2: smooth fehlt');\n\
         // Klemmung bei >= 0 testen\n\
         haupt.scrollTop = 10;\n\
         zielTopWert = 105;\n\
         zurLetztenAntwort(false);\n\
         if (haupt.scrollTop !== 0) throw new Error('Fall 2b: scrollTop sollte auf 0 geklemmt sein, war ' + haupt.scrollTop);\n\
         // 3. Direkt am Anfang der letzten Antwort (diff = 16)\n\
         zielTopWert = 116;\n\
         aktualisiereUntenKnopf();\n\
         if (antwortKnopf.hidden !== true) throw new Error('Fall 3: direkt am Anfang sollte Knopf hidden sein');\n\
         // 4. Ganz oben in langem Verlauf (diff = 900, nahAmEnde = false)\n\
         haupt.scrollTop = 0;\n\
         zielTopWert = 1000;\n\
         aktualisiereUntenKnopf();\n\
         if (untenKnopf.hidden !== false || antwortKnopf.hidden !== false) throw new Error('Fall 4: beide Knoepfe muessen sichtbar sein');\n\
         // 5. Anderer Reiter oder ohne Antwortknoten\n\
         D.reiter = 'aenderungen';\n\
         aktualisiereUntenKnopf();\n\
         if (untenKnopf.hidden !== true || antwortKnopf.hidden !== true) throw new Error('Fall 5a: anderer Reiter muss verstecken');\n\
         D.reiter = 'verlauf';\n\
         zeigeAntwortKnoten = false;\n\
         aktualisiereUntenKnopf();\n\
         if (antwortKnopf.hidden !== true) throw new Error('Fall 5b: ohne Antwort muss d-antwort-anfang hidden sein');\n"
    );

    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn mehrfachauswahl_und_sammel_papierkorb() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");

    for erwartet in [
        "id=\"liste-auswahl-knopf\"",
        "id=\"liste-auswahl-leiste\"",
        "id=\"liste-auswahl-zahl\"",
        "id=\"liste-auswahl-alle\"",
        "id=\"liste-auswahl-papierkorb\"",
        "id=\"liste-auswahl-endgueltig\"",
        "id=\"liste-auswahl-abbrechen\"",
        "id=\"liste-papierkorb-leeren\"",
        "class=\"lauf-wahl\"",
    ] {
        assert!(html.contains(erwartet), "index.html ohne {erwartet}");
    }
    assert!(
        css.contains(".spalte.auswahl-aktiv .lauf-wahl") && css.contains(".lauf-li.markiert"),
        "Auswahl-Regeln fehlen in app.css"
    );
    for fn_name in [
        "function verwPapierkorbMehrere(",
        "function verwEndgueltigFragenListe(",
        "function verwEndgueltigMehrere(",
        "function verwPapierkorbLeeren(",
    ] {
        assert!(js.contains(fn_name), "{fn_name} fehlt in app.js");
    }
    for werkzeug in [
        "\"file_change\"",
        "\"command_execution\"",
        "\"apply_patch\"",
        "\"Bash\"",
    ] {
        assert!(js.contains(werkzeug), "SCHREIB_WERKZEUGE ohne {werkzeug}");
    }
    assert!(
        !js.contains("bleiben im Ledger"),
        "Papierkorb-Hinweis soll ohne Fachwort 'Ledger' auskommen"
    );

    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }

    let start = js
        .find("function auswahlBereichIds(")
        .expect("auswahlBereichIds");
    let ende = js
        .find("function auswahlGesperrtSet(")
        .expect("auswahlGesperrtSet");
    let slice = &js[start..ende];

    let script = format!(
        "{slice}\n\
         const assert = require('assert');\n\
         const sichtbar = ['a', 'b', 'c', 'd', 'e'];\n\
         const gesperrt = new Set(['c']);\n\
         assert.deepStrictEqual(auswahlBereichIds(sichtbar, 'a', 'd', gesperrt), ['a', 'b', 'd']);\n\
         assert.deepStrictEqual(auswahlBereichIds(sichtbar, 'd', 'a', gesperrt), ['a', 'b', 'd']);\n\
         assert.deepStrictEqual(auswahlBereichIds(sichtbar, 'fehlt', 'b', gesperrt), ['b']);\n\
         assert.deepStrictEqual(auswahlBereichIds(sichtbar, 'fehlt', 'c', gesperrt), []);\n\
         const sel = new Set(['a', 'c', 'z']);\n\
         auswahlBereinigen(sel, sichtbar, gesperrt);\n\
         assert.deepStrictEqual(Array.from(sel), ['a']);\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let race = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/js/laufliste_aktualisierung.cjs"
        ))
        .output()
        .expect("node");
    assert!(
        race.status.success(),
        "{}{}",
        String::from_utf8_lossy(&race.stdout),
        String::from_utf8_lossy(&race.stderr)
    );
}

#[test]
fn glossar_und_wort_erklaeren_sowie_harness_woerter_verbot() {
    let profil: Value =
        serde_json::from_str(include_str!("../../../.kalnor/ui-profile.json")).expect("ui-profile");
    let allow = profil["copy"]["allow_terms"]
        .as_array()
        .expect("allow_terms");
    let forbidden = profil["copy"]["forbidden_terms"]
        .as_array()
        .expect("forbidden_terms");
    assert!(
        !allow.iter().any(|w| w.as_str() == Some("Ledger")),
        "Ledger darf nicht in allow_terms stehen"
    );
    for wort in ["Ledger", "Rohdaten", "Workcopy", "State-Hash"] {
        assert!(
            forbidden.iter().any(|w| w.as_str() == Some(wort)),
            "{wort} fehlt in forbidden_terms"
        );
    }

    let html = include_str!("../src/web/index.html");
    let js = include_str!("../src/web/app.js");
    for erwartet in [
        "id=\"dlg-glossar\"",
        "id=\"glossar-suche\"",
        "id=\"glossar-kategorien\"",
        "id=\"glossar-liste\"",
        "id=\"glossar-knopf\"",
        "id=\"d-git-hilfe\"",
        "id=\"wort-erklaeren-leiste\"",
        "id=\"wort-erklaeren-ki\"",
    ] {
        assert!(html.contains(erwartet), "index.html ohne {erwartet}");
    }
    assert!(!html.contains("Ledger"), "index.html enthaelt noch Ledger");
    assert!(
        !html.contains("Rohdaten"),
        "index.html enthaelt noch Rohdaten"
    );

    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }

    let g_start = js.find("const GLOSSAR = [").expect("GLOSSAR");
    let g_ende = js
        .find("function versteckeWortErklaeren(")
        .expect("versteckeWortErklaeren");
    let g_slice = &js[g_start..g_ende];

    let s_start = js
        .find("const LOKALE_SLASH_BEFEHLE = {")
        .expect("LOKALE_SLASH_BEFEHLE");
    let s_ende = js
        .find("function fuehreLokalenSlashBefehlAus(")
        .expect("fuehreLokalenSlashBefehlAus");
    let s_slice = &js[s_start..s_ende];

    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n\
         {g_slice}\n{s_slice}\n\
         const assert = require('assert');\n\
         assert.strictEqual(glossarNormalisiere('  „Sandbox“! '), 'Sandbox');\n\
         assert.strictEqual(glossarNormalisiere('<script>'), 'script');\n\
         assert.strictEqual(glossarNormalisiere('a'), '');\n\
         assert.strictEqual(glossarNormalisiere('eins zwei drei vier'), '');\n\
         assert.strictEqual(glossarNormalisiere('x'.repeat(41)), '');\n\
         assert.strictEqual(glossarFindeBegriff('ledger').begriff, 'Verlaufsprotokoll');\n\
         assert.strictEqual(glossarFindeBegriff('SANDBOX').begriff, 'Sandbox');\n\
         assert.strictEqual(glossarFindeBegriff('branch').begriff, 'Branch');\n\
         assert.strictEqual(glossarFindeBegriff('commit').begriff, 'Commit');\n\
         assert.strictEqual(glossarFindeBegriff('merge').begriff, 'Merge');\n\
         assert.strictEqual(glossarFindeBegriff('pr').begriff, 'Pull Request');\n\
         assert.strictEqual(glossarFindeBegriff('repo').begriff, 'Repository');\n\
         assert.strictEqual(glossarFindeBegriff('push').begriff, 'Push');\n\
         assert.strictEqual(glossarFindeBegriff('pull').begriff, 'Pull');\n\
         assert.strictEqual(glossarFindeBegriff('Quantencomputer'), null);\n\
         assert.ok(glossarSuche('').length >= 20);\n\
         assert.ok(glossarSuche('', 'Git').length >= 10);\n\
         assert.strictEqual(glossarSuche('worktree')[0].begriff, 'Worktree');\n\
         assert.deepStrictEqual(parseLokalerSlashBefehl('/glossar'), {{ befehl: '/glossar', aktion: 'glossar', argument: '' }});\n\
         assert.deepStrictEqual(parseLokalerSlashBefehl('/glossar Sandbox'), {{ befehl: '/glossar', aktion: 'glossar', argument: 'Sandbox' }});\n\
         assert.deepStrictEqual(parseLokalerSlashBefehl('/erklaere MCP'), {{ befehl: '/erklaere', aktion: 'glossar', argument: 'MCP' }});\n\
         assert.deepStrictEqual(parseLokalerSlashBefehl('/erkläre Worktree'), {{ befehl: '/erkläre', aktion: 'glossar', argument: 'Worktree' }});\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn codex_kinder_im_laufdetail_und_in_der_liste_stammen_aus_belegten_ereignissen() {
    use kalnor_protocol::ereignis::{Unbekannt, WerkzeugErgebnis};
    use serde_json::json;

    let (_ort, daten, cwd, home) = neues_umfeld();
    let run = RunId::parse("run_00000000000000000000000000000098").unwrap();
    let ledger = ledger_direkt(&daten);
    ledger.anlegen(&run).unwrap();
    lauf_in_zustand(&ledger, &run, "running");
    run_started_anhaengen(&ledger, &run, "codex", None, None, &cwd);
    let schreibe = |payload| {
        ledger
            .anhaengen(
                &run,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-11-08T10:00:02.000Z".into(),
                    actor_id: "eigener-lease-owner".into(),
                    payload,
                },
            )
            .unwrap();
    };
    let collab = |tool, status, empfaenger: Value, staende: Value| {
        json!({
            "type":"collab_tool_call", "tool":tool, "status":status,
            "sender_thread_id":"vater", "receiver_thread_ids":empfaenger, "agents_states":staende,
            "prompt":null
        })
    };
    let alt = |mut item: Value| {
        item["id"] = json!("historisch");
        Payload::Unknown(Unbekannt {
            backend: "codex".into(),
            reason: "item.completed:collab_tool_call".into(),
            raw_line: json!({"type":"item.completed", "item":item}).to_string(),
        })
    };
    // Nur ein altes item.completed; die Ursprungszeile bleibt im Ledger.
    schreibe(alt(collab(
        "spawn_agent",
        "completed",
        json!(["eins"]),
        json!({"eins":{"status":"running"}}),
    )));
    let wartet = collab(
        "wait",
        "in_progress",
        json!(["eins"]),
        json!({"zwei":{"status":"pending_init"}}),
    );
    schreibe(Payload::ToolCall(WerkzeugAufruf {
        call_id: "ordinaer".into(),
        name: "wait".into(),
        input: wartet,
    }));
    let ergebnis = |id: &str, daten: Value| {
        Payload::ToolResult(WerkzeugErgebnis {
            call_id: id.into(),
            output: daten.to_string(),
            is_error: Wert::Bekannt(false),
            exit_code: Wert::Unbekannt,
            images: vec![],
        })
    };
    schreibe(ergebnis(
        "ordinaer",
        collab(
            "wait",
            "completed",
            json!(["eins", "drei"]),
            json!({"eins":{"status":"completed"},"drei":{"status":"not_found"}}),
        ),
    ));
    // Gleiches Ausgabe-JSON eines Shellbefehls ist keine Kollaboration.
    schreibe(Payload::ToolCall(WerkzeugAufruf {
        call_id: "shell".into(),
        name: "command_execution".into(),
        input: json!({"command":"beispiel"}),
    }));
    schreibe(ergebnis(
        "shell",
        collab("spawn_agent", "completed", json!(["fremd"]), json!({})),
    ));
    schreibe(alt(json!({"type":"collab_tool_call","tool":"spawn_agent"})));
    let roh = ledger.ereignisse(&run).unwrap();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let stand = || {
        let liste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
        liste
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["run_id"] == run.as_str())
            .unwrap()["activity"]
            .clone()
    };
    assert_eq!(stand()["subagents_total"], 2);
    assert_eq!(stand()["subagents_active"], 1);
    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run}")));
    let ev = detail["events"].as_array().unwrap();
    assert_eq!(ev.len(), roh.len());
    for (sicht, original) in ev.iter().zip(&roh) {
        assert_eq!(sicht["seq"], original.seq);
        assert_eq!(sicht["ts"], original.ts);
        assert_eq!(sicht["actor_id"], original.actor_id);
    }
    assert_eq!(ev[1]["type"], "tool_result");
    assert_eq!(
        ev[1]["codex_agents"],
        json!([{"id":"eins","status":"running"}])
    );
    assert_eq!(
        ev[2]["codex_agents"],
        json!([{"id":"zwei","status":"pending_init"}])
    );
    assert_eq!(
        ev[3]["codex_agents"],
        json!([{"id":"eins","status":"completed"}])
    );
    assert!(ev[5].get("codex_collaboration").is_none());
    assert_eq!(ev[6]["type"], "unknown");
    assert_eq!(detail["chain_check"]["ok"], true);
    assert_eq!(ledger.ereignisse(&run).unwrap(), roh);
    ledger.pruefe_lauf(&run).unwrap();

    let zustand = ledger.zustand(&run).unwrap();
    ledger
        .uebergang(
            &run,
            "succeeded",
            zustand.revision,
            zustand.epoche,
            "web-test",
        )
        .unwrap();
    assert_eq!(stand()["subagents_total"], 2);
    assert_eq!(stand()["subagents_active"], 0);
    server.stoppen();
}

#[test]
fn lauf_eintrag_liefert_aktivitaet_fuer_aufgaben_und_schwarm() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000097").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "running");
    run_started_anhaengen(
        &speicher,
        &run_id,
        "claude",
        None,
        Some("claude-sonnet-4-6"),
        &cwd,
    );
    task_submitted_anhaengen(&speicher, &run_id, "Schwarm und Aufgaben pruefen", None);

    let tool_calls = [
        (
            "c1",
            "TodoWrite",
            serde_json::json!({
                "todos": [
                    { "content": "Bestand lesen", "status": "completed" },
                    { "content": "UI bauen", "activeForm": "Baue UI-Komponenten", "status": "in_progress" },
                    { "content": "Tests fahren", "status": "pending" }
                ]
            }),
        ),
        (
            "c2",
            "swarm",
            serde_json::json!({
                "action": "add",
                "name": "worker",
                "n": 2,
                "model": "sonnet",
                "brief": "Analysiere Module"
            }),
        ),
        (
            "c3",
            "send_message",
            serde_json::json!({
                "Recipient": "worker-1",
                "Message": "Bitte API-Endpunkt pruefen"
            }),
        ),
        (
            "c4",
            "swarm",
            serde_json::json!({
                "action": "kill",
                "name": "worker-2"
            }),
        ),
    ];
    for (idx, (cid, name, input)) in tool_calls.into_iter().enumerate() {
        speicher
            .anhaengen(
                &run_id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: format!("2026-11-08T10:00:{:02}.000Z", 2 + idx),
                    actor_id: "coordinator".to_owned(),
                    payload: Payload::ToolCall(WerkzeugAufruf {
                        call_id: cid.to_owned(),
                        name: name.to_owned(),
                        input,
                    }),
                },
            )
            .expect("tool_call");
    }
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let eintrag = liste
        .as_array()
        .expect("Liste")
        .iter()
        .find(|e| e["run_id"] == run_id.as_str())
        .expect("Lauf");
    let act = &eintrag["activity"];
    assert_eq!(act["tasks_done"], serde_json::json!(1));
    assert_eq!(act["tasks_total"], serde_json::json!(3));
    assert_eq!(act["active_task"], serde_json::json!("Baue UI-Komponenten"));
    assert_eq!(act["subagents_total"], serde_json::json!(2));
    assert_eq!(act["subagents_active"], serde_json::json!(1));
    assert_eq!(act["swarm_messages"], serde_json::json!(3));
    assert_eq!(
        act["working_label"],
        serde_json::json!("Baue UI-Komponenten")
    );
    server.stoppen();
}

#[test]
fn schwarm_kommunikation_und_working_task_icons_vollstaendig() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");

    for marker in [
        "id=\"i-working\"",
        "id=\"i-task\"",
        "id=\"i-swarm\"",
        "id=\"i-send-msg\"",
        "id=\"d-arbeit-leiste\"",
        "id=\"d-suche-leiste\"",
        "id=\"tab-swarm\"",
        "id=\"panel-swarm\"",
        "id=\"d-akt-nachrichten-box\"",
        "<template id=\"t-sw-roster\">",
        "<template id=\"t-sw-nachricht\">",
    ] {
        assert!(html.contains(marker), "index.html ohne {marker}");
    }
    for marker in [
        ".ico-spin",
        ".lauf-akt-chip",
        ".d-arbeit-leiste",
        ".panel-swarm",
        ".sw-eintrag",
    ] {
        assert!(css.contains(marker), "app.css ohne {marker}");
    }

    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }

    let slice_start = js.find("function erstePlanZeile(").expect("erstePlanZeile");
    let slice_end = js
        .find("function leereAktivitaet(")
        .expect("leereAktivitaet");
    let helper_js = &js[slice_start..slice_end];

    let script = format!(
        "const assert = require('assert');\n\
         function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n\
         function unbekannt(v) {{ return v === undefined || v === null || v === 'unknown'; }}\n\
         function kuerzen(s, n) {{ return String(s || '').slice(0, n); }}\n\
         function werkzeugZiel() {{ return ''; }}\n\
         {helper_js}\n\
         const events = [\n\
           {{ seq: 1, ts: '2026-12-07T10:00:00Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c1', name: 'swarm', input: {{ action: 'title', title: 'UI-Upgrade' }} }} }},\n\
           {{ seq: 2, ts: '2026-12-07T10:00:01Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c2', name: 'swarm', input: {{ action: 'add', name: 'researcher', model: 'flash', workspace: 'inherit', brief: 'Untersuche Apps' }} }} }},\n\
           {{ seq: 3, ts: '2026-12-07T10:00:02Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c3', name: 'invoke_subagent', input: {{ Role: 'Code Builder', TypeName: 'self', Prompt: 'Implementiere UI' }} }} }},\n\
           {{ seq: 4, ts: '2026-12-07T10:00:05Z', type: 'tool_result', payload: {{ call_id: 'c3', is_error: false, output: '{{\"conversation_id\":\"sub-1\",\"status\":\"ok\"}}' }} }},\n\
           {{ seq: 5, ts: '2026-12-07T10:00:06Z', actor_id: 'researcher', type: 'tool_call', payload: {{ call_id: 'c4', name: 'send_message', input: {{ Recipient: 'sub-1', Message: 'Nutze Token --signal' }} }} }},\n\
           {{ seq: 6, ts: '2026-12-07T10:00:07Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c5', name: 'TaskCreate', input: {{ subject: 'Icons bauen', activeForm: 'Baue Icons', status: 'in_progress' }} }} }},\n\
           {{ seq: 7, ts: '2026-12-07T10:00:08Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c6', name: 'TaskCreate', input: {{ subject: 'Tests pruefen', status: 'pending' }} }} }},\n\
           {{ seq: 8, ts: '2026-12-07T10:00:09Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c7', name: 'TaskUpdate', input: {{ taskId: '1', status: 'completed' }} }} }},\n\
           {{ seq: 9, ts: '2026-12-07T10:00:10Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c8', name: 'TaskUpdate', input: {{ taskId: '2', status: 'in_progress' }} }} }},\n\
           {{ seq: 10, ts: '2026-12-07T10:00:11Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c9', name: 'spawn_agent', input: {{ name: 'reviewer', agent_type: 'pro', message: 'Pruefe Diff' }} }} }},\n\
           {{ seq: 11, ts: '2026-12-07T10:00:12Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c10', name: 'send_input', input: {{ id: 'reviewer', message: 'Achte auf CSP' }} }} }},\n\
           {{ seq: 12, ts: '2026-12-07T10:00:13Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c11', name: 'swarm', input: {{ action: 'kill', name: 'researcher' }} }} }}\n\
         ];\n\
         const a = extrahierenAktivitaet(events, true);\n\
         assert.strictEqual(a.schwarmTitel, 'UI-Upgrade');\n\
         assert.strictEqual(a.schritte.length, 2);\n\
         assert.strictEqual(a.schritteErledigt, 1);\n\
         assert.strictEqual(a.aktiverSchritt, 'Tests pruefen');\n\
         assert.strictEqual(a.workingLabel, 'Tests pruefen');\n\
         assert.strictEqual(a.hatSchwarm, true);\n\
         const msg = a.nachrichten.find((n) => n.callId === 'c4');\n\
         assert(msg, 'send_message fehlt');\n\
         assert.strictEqual(msg.von, 'researcher');\n\
         assert.strictEqual(msg.an, 'Code Builder');\n\
         assert(a.nachrichten.some((n) => n.von === 'Code Builder' && n.an === 'Koordinator' && n.art === 'ergebnis'));\n\
         assert(a.nachrichten.some((n) => n.von === 'Koordinator' && n.an === 'reviewer' && n.art === 'nachricht'));\n\
         const researcher = a.teilnehmer.find((t) => t.name === 'researcher');\n\
         assert(researcher && researcher.status === 'fertig' && researcher.gesendet >= 1);\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn layout_terminal_filter_und_docks_vollstaendig() {
    let html = include_str!("../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");

    // 1. Ergebnisse einspaltig und Verlauf-Grids mit minmax(0, 1fr)
    let erg_zeile = css
        .split(".erg-zeile {")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .expect(".erg-zeile");
    assert!(erg_zeile.contains("grid-template-columns: minmax(0, 1fr);"));
    assert!(!erg_zeile.contains("minmax(0, 1fr) auto"));
    let zeitleiste = css
        .split(".zeitleiste {")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .expect(".zeitleiste");
    assert!(zeitleiste.contains("grid-template-columns: minmax(0, 1fr);"));

    // 2. Terminal-Reiter im Start-/Wissen-Modus und Filter-Klarheit
    assert!(js.contains("terminalStart:"));
    assert!(js.contains("hash === \"#/terminal\""));
    assert!(js.contains("zaehler.fehler += 1;"));
    assert!(!js.contains("zaehler.error"));
    assert!(js.contains("alleChip.dataset.b = \"\";"));

    // 3. Dock-Markup und CSS-Variable
    for id in [
        "z-unten",
        "griff-unten",
        "bereiche-unten",
        "dock-terminal-slot",
        "t-dock-ort",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "{id} fehlt in index.html"
        );
    }
    assert!(html.contains("data-bereich=\"terminal\""));
    assert!(css.contains("--hoehe-unten: 240px;"));
    assert!(css.contains("var(--hoehe-unten)"));

    // 4. Reine Dock-Layout-Logik in Node pruefen
    let logik = js
        .split("/* ---------- P1c: Fenstergerüst ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Fenstergerüst: DOM ---------- */")
                .next()
        })
        .expect("Logik des Fenstergeruests");
    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n/* {logik}\n\
         const assert = require('assert');\n\
         const std = layoutStandard(1600);\n\
         assert.strictEqual(std.docks.terminal.zone, 'arbeit');\n\
         assert.strictEqual(std.docks.aktivitaet.zone, 'details');\n\
         assert.strictEqual(std.untenHoehe, 240);\n\
         const alt = JSON.stringify({{ version: 1, desktop: {{ breiten: {{ liste: 360 }}, docks: {{ terminal: {{ zone: 'details', pos: 2 }}, kontext: {{ zone: 'unten', pos: 0 }}, laeufe: {{ zone: 'unten', pos: 0 }} }}, untenHoehe: 310 }} }});\n\
         const gelesen = layoutLesen(alt, 'desktop', 1600);\n\
         assert.strictEqual(gelesen.docks.terminal.zone, 'details');\n\
         assert.strictEqual(gelesen.docks.kontext.zone, 'unten');\n\
         assert.strictEqual(gelesen.untenHoehe, 310);\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Dock-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn befehlsliste_und_slash_vervollstaendigung() {
    let html = include_str!("../src/web/index.html");
    let js = include_str!("../src/web/app.js");

    for id in [
        "c-pop-befehl",
        "c-befehl-knopf",
        "folge-pop-befehl",
        "folge-befehl-knopf",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "{id} fehlt in index.html"
        );
    }

    let logik = js
        .split("/* ---------- Befehle & Vervollständigung: Logik ---------- */")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Befehle & Vervollständigung: Ende ---------- */")
                .next()
        })
        .expect("Befehle-Logik");
    let slash_parser = &js[js
        .find("const LOKALE_SLASH_BEFEHLE =")
        .expect("LOKALE_SLASH_BEFEHLE")
        ..js.find("async function sendeFolge(").expect("sendeFolge")];
    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n\
         {logik}\n\
         {slash_parser}\n\
         const assert = require('assert');\n\
         assert.deepStrictEqual(slashSuche('/', 1), {{ start: 0, ende: 1, query: '' }});\n\
         assert.deepStrictEqual(slashSuche('  /pl', 5), {{ start: 2, ende: 5, query: 'pl' }});\n\
         assert.strictEqual(slashSuche('siehe src/app.js', 16), null);\n\
         assert.strictEqual(slashSuche('/plan etwas', 11), null);\n\
         const codexListe = slashListeFiltern('', 'codex', [{{ name: 'crew-debug', description: 'Debug-Loop' }}]);\n\
         assert(codexListe.some((x) => x.befehl === '/diff'));\n\
         assert(codexListe.some((x) => x.befehl === '/terminal'));\n\
         assert(codexListe.some((x) => x.befehl === '/plan'));\n\
         assert(codexListe.some((x) => x.befehl === '/crew-debug'));\n\
         assert(!codexListe.some((x) => x.befehl === '/grill-me'));\n\
         const agyTreffer = slashListeFiltern('gr', 'agy', []);\n\
         assert.strictEqual(agyTreffer[0].befehl, '/grill-me');\n\
         assert.deepStrictEqual(slashErsetzen('/pl', 0, 3, '/plan', true), {{ text: '/plan ', cursor: 6 }});\n\
         assert.strictEqual(parseLokalerSlashBefehl('/terminal').aktion, 'terminal');\n\
         assert.strictEqual(parseLokalerSlashBefehl('/wissen').aktion, 'wissen');\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Befehlsliste-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn ui_modernisierung_pakete_vollstaendig() {
    let css = ALLE_CSS;
    let js = include_str!("../src/web/app.js");

    // Paket 1: Composer Focus-Glow statt hartem Outline, ruhige Queue-Zeilen, kompakte Zugriffslabels
    let (_, nach_focus) = css
        .split_once(".composer-box:has(.composer-feld:focus) {")
        .expect("composer focus");
    let (focus_block, _) = nach_focus.split_once('}').expect("ende focus");
    assert!(focus_block.contains("box-shadow:"));
    assert!(!focus_block.contains("outline: 2px"));

    assert!(js.contains("if (liste.length > 1)"));
    assert!(js.contains("function zugriffKompakt("));

    let z_fn = &js[js.find("const ZUGRIFF_TEXTE").expect("ZUGRIFF_TEXTE")
        ..js.find("function leereFehler()").expect("leereFehler")];
    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n{z_fn}\n\
         const assert = require('assert');\n\
         const b = {{ access: {{ labels: {{ full: 'Ausführen (Codex führt über Befehle aus)' }} }} }};\n\
         assert.strictEqual(zugriffKompakt('full', b), 'Ausführen');\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-ZugriffKompakt fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Paket 2 & 3: Borderless ghost buttons, einzeilige Reiter, einzeiliger Bereichskopf
    let (_, nach_ghost) = css
        .split_once(".knopf.ghost:not(.icon) {")
        .expect("ghost button");
    let (ghost_block, _) = nach_ghost.split_once('}').expect("ende ghost");
    assert!(ghost_block.contains("border-color: transparent;"));

    let (_, nach_reiter) = css
        .split_once(".arbeit-kopf .reiter {")
        .expect("arbeit reiter");
    let (reiter_block, _) = nach_reiter.split_once('}').expect("ende reiter");
    assert!(reiter_block.contains("flex-wrap: nowrap;"));
}

#[test]
fn sitzung_verlaengert_gleitend_und_anmeldekarte_parst_token() {
    let html = include_str!("../src/web/index.html");
    let js = include_str!("../src/web/app.js");

    for id in [
        "abgemeldet-form",
        "abgemeldet-token",
        "abgemeldet-kopieren",
        "abgemeldet-neu-laden",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "{id} fehlt in index.html"
        );
    }

    let fn_start = js
        .find("function loginTokenAusEingabe(")
        .expect("loginTokenAusEingabe");
    let fn_ende = fn_start + js[fn_start..].find("\n}\n").expect("ende") + 3;
    let fn_src = &js[fn_start..fn_ende];
    let script = format!(
        "{fn_src}\n\
         const assert = require('assert');\n\
         const tok = '0123456789abcdef0123456789abcdef';\n\
         assert.strictEqual(loginTokenAusEingabe('http://kalnor.localhost:8741/login?token=' + tok), tok);\n\
         assert.strictEqual(loginTokenAusEingabe('  ' + tok + '  '), tok);\n\
         assert.strictEqual(loginTokenAusEingabe('token=' + tok + '&foo=1'), tok);\n\
         assert.strictEqual(loginTokenAusEingabe('https://example.com/nope'), null);\n\
         assert.strictEqual(loginTokenAusEingabe('ungueltig'), null);\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Token-Parser fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // End-to-end: fast-abgelaufene Sitzung (< 7 Tage Rest) wird bei Request gleitend auf 14 Tage verlaengert
    let (_verz, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let port = server.port;
    let cookie = anmelden(&server);
    server.stoppen();

    let sessions_pfad = daten.join("web").join("sessions.json");
    let mut eintraege: Vec<Value> =
        serde_json::from_str(&fs::read_to_string(&sessions_pfad).expect("sessions.json lesen"))
            .expect("sessions.json parsen");
    let jetzt = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("zeit")
        .as_secs();
    eintraege[0]["expires_at"] = serde_json::json!(jetzt + 3 * 24 * 60 * 60);
    fs::write(
        &sessions_pfad,
        serde_json::to_string(&eintraege).expect("json"),
    )
    .expect("sessions.json schreiben");

    let mut server = server_starten_impl(&daten, &home, &[], port);
    let antwort = agent()
        .get(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .call()
        .expect("api/runs");
    assert_eq!(antwort.status().as_u16(), 200);
    let set_cookie = antwort
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie bei gleitender Verlaengerung");
    assert!(
        set_cookie.contains("Max-Age=1209600"),
        "Erwartetes Max-Age=1209600: {set_cookie}"
    );
    server.stoppen();

    // Cap-Test: max_expires_at in 5 Tagen begrenzt Verlaengerung und verhindert wiederholtes Set-Cookie
    let mut eintraege: Vec<Value> =
        serde_json::from_str(&fs::read_to_string(&sessions_pfad).expect("sessions.json lesen"))
            .expect("sessions.json parsen");
    let jetzt = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("zeit")
        .as_secs();
    eintraege[0]["expires_at"] = serde_json::json!(jetzt + 2 * 24 * 60 * 60);
    eintraege[0]["max_expires_at"] = serde_json::json!(jetzt + 5 * 24 * 60 * 60);
    fs::write(
        &sessions_pfad,
        serde_json::to_string(&eintraege).expect("json"),
    )
    .expect("sessions.json schreiben");

    let mut server = server_starten_impl(&daten, &home, &[], port);
    let antwort = agent()
        .get(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .call()
        .expect("api/runs cap");
    assert_eq!(antwort.status().as_u16(), 200);
    let set_cookie = antwort
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie bei Cap-Verlaengerung");
    let max_age: u64 = set_cookie
        .split(';')
        .find_map(|t| t.trim().strip_prefix("Max-Age="))
        .and_then(|v| v.parse().ok())
        .expect("Max-Age-Zahl");
    assert!(
        max_age > 4 * 24 * 60 * 60 && max_age <= 5 * 24 * 60 * 60,
        "Max-Age ausserhalb Cap-Bereich: {max_age}"
    );
    let zweiter = agent()
        .get(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .call()
        .expect("api/runs ohne zweites Set-Cookie");
    assert_eq!(zweiter.status().as_u16(), 200);
    assert!(
        zweiter.headers().get("set-cookie").is_none(),
        "Am Cap darf kein zweites Set-Cookie kommen"
    );
    server.stoppen();

    // Absolutes Limit ueberschritten -> 401
    let mut eintraege: Vec<Value> =
        serde_json::from_str(&fs::read_to_string(&sessions_pfad).expect("sessions.json lesen"))
            .expect("sessions.json parsen");
    let jetzt = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("zeit")
        .as_secs();
    eintraege[0]["expires_at"] = serde_json::json!(jetzt + 10 * 24 * 60 * 60);
    eintraege[0]["max_expires_at"] = serde_json::json!(jetzt - 1);
    fs::write(
        &sessions_pfad,
        serde_json::to_string(&eintraege).expect("json"),
    )
    .expect("sessions.json schreiben");

    let mut server = server_starten_impl(&daten, &home, &[], port);
    let abgelaufen = agent()
        .get(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .call()
        .expect("api/runs abgelaufen");
    assert_eq!(abgelaufen.status().as_u16(), 401);
    server.stoppen();
}

#[test]
fn einmal_token_laeuft_ab_und_wird_aufgeraeumt() {
    let (_verz, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let pfad = token_pfad(&daten);
    assert_eq!(modus(&pfad), 0o600);
    let eintrag: Value =
        serde_json::from_str(&fs::read_to_string(&pfad).expect("token lesen")).expect("token json");
    let jetzt = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("zeit")
        .as_secs();
    assert_eq!(eintrag["token"].as_str(), Some(server.token.as_str()));
    let exp = eintrag["expires_at"].as_u64().expect("expires_at");
    assert!(
        (jetzt + 60..=jetzt + 180).contains(&exp),
        "unerwartete Token-Ablaufzeit: {exp} vs {jetzt}"
    );

    // Abgelaufenes Token wird abgelehnt, geloescht und im Audit vermerkt
    fs::write(
        &pfad,
        serde_json::json!({"token": server.token, "expires_at": jetzt}).to_string(),
    )
    .expect("abgelaufenes token schreiben");
    let antwort = get(&server, &format!("/login?token={}", server.token));
    assert_eq!(antwort.status().as_u16(), 401);
    assert!(antwort.headers().get("set-cookie").is_none());
    assert!(!pfad.exists(), "abgelaufenes Token muss entfernt werden");
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("Token abgelaufen"), "Audit: {audit}");

    // Rohtext ohne JSON wird ebenfalls abgelehnt
    fs::write(&pfad, "rohtoken").expect("rohtoken schreiben");
    let roh_antwort = get(&server, "/login?token=rohtoken");
    assert_eq!(roh_antwort.status().as_u16(), 401);
    assert!(roh_antwort.headers().get("set-cookie").is_none());
    server.stoppen();
}

#[test]
fn partial_apply_web_dateien_hunks_undo_fehler_und_csrf_auth() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let multi_alt = (1..=20)
        .map(|i| format!("zeile-{i}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let mut multi_neu_zeilen: Vec<String> = (1..=20).map(|i| format!("zeile-{i}")).collect();
    multi_neu_zeilen[1] = "NEU-2".to_owned();
    multi_neu_zeilen[18] = "NEU-19".to_owned();
    let multi_neu = multi_neu_zeilen.join("\n") + "\n";

    fs::write(cwd.join("a.txt"), "alt-a\n").expect("a.txt");
    fs::write(cwd.join("multi.txt"), &multi_alt).expect("multi.txt");
    fs::write(cwd.join("bin.dat"), [0x00_u8, 0xff, 0xfe, 0x01]).expect("bin.dat");

    let run_id = RunId::parse("run_0000000000000000000000000000009a").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("a.txt"), "neu-a\n").expect("oben a.txt");
    fs::write(ak.oben().join("multi.txt"), &multi_neu).expect("oben multi.txt");
    fs::write(ak.oben().join("bin.dat"), [0x00_u8, 0xff, 0xaa, 0xbb]).expect("oben bin.dat");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let basis_pfad = format!("/api/runs/{}/changes", run_id.as_str());
    let apply_pfad = format!("{basis_pfad}/apply");

    // 1. GET /changes liefert hunk_count und GET /changes/diff liefert 0-basierte Hunk-Indizes.
    let liste = json_antwort(get_cookie(&server, &cookie, &basis_pfad));
    let multi_eintrag = liste["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|e| e["path"] == "multi.txt")
        .expect("multi.txt");
    assert_eq!(multi_eintrag["hunk_count"], 2);
    let stand = liste["state_hash"].as_str().expect("state_hash").to_owned();

    let diff = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("{basis_pfad}/diff?path=multi.txt"),
    ));
    assert_eq!(diff["hunks"].as_array().expect("hunks").len(), 2);
    assert_eq!(diff["hunks"][0]["index"], 0);
    assert_eq!(diff["hunks"][1]["index"], 1);

    // 2. Auth & CSRF-Schutz auf Partial-Apply-Route:
    // Ohne Cookie -> 401
    let ohne_cookie = agent()
        .post(&server.pfad_url(&apply_pfad))
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header(
            "Origin",
            &format!("http://kalnor.localhost:{}", server.port),
        )
        .header("X-Kalnor", "1")
        .header("Content-Type", "application/json")
        .send(&serde_json::json!({"state_hash": stand, "files": ["a.txt"]}).to_string())
        .expect("ohne cookie");
    assert_eq!(ohne_cookie.status().as_u16(), 401);

    // Ohne X-Kalnor-Header -> 403
    let ohne_csrf = agent()
        .post(&server.pfad_url(&apply_pfad))
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header(
            "Origin",
            &format!("http://kalnor.localhost:{}", server.port),
        )
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .send(&serde_json::json!({"state_hash": stand, "files": ["a.txt"]}).to_string())
        .expect("ohne csrf");
    assert_eq!(ohne_csrf.status().as_u16(), 403);

    // Fremder Origin -> 403
    let fremd_origin = agent()
        .post(&server.pfad_url(&apply_pfad))
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Origin", "http://evil.example")
        .header("X-Kalnor", "1")
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .send(&serde_json::json!({"state_hash": stand, "files": ["a.txt"]}).to_string())
        .expect("fremd origin");
    assert_eq!(fremd_origin.status().as_u16(), 403);

    // 3. Ungueltige Eingaben -> 400 (Path-Traversal, unbekannter Hunk-Index, Binaerdatei-Hunk, leer)
    for boese_body in [
        serde_json::json!({"state_hash": stand, "files": ["../etc/passwd"]}),
        serde_json::json!({"state_hash": stand, "files": []}),
        serde_json::json!({"state_hash": stand, "hunks": {"multi.txt": [99]}}),
        serde_json::json!({"state_hash": stand, "hunks": {"bin.dat": [0]}}),
        serde_json::json!({"state_hash": stand, "hunks": {"multi.txt": []}}),
    ] {
        let resp = post_json(&server, &cookie, &apply_pfad, boese_body.clone());
        assert_eq!(
            resp.status().as_u16(),
            400,
            "erwartet 400 fuer {boese_body}"
        );
    }
    assert_eq!(fs::read_to_string(cwd.join("a.txt")).unwrap(), "alt-a\n");

    // 4. Einzeldatei-Apply (a.txt) -> 200, partial: true, remaining: 2
    let resp_a = post_json(
        &server,
        &cookie,
        &apply_pfad,
        serde_json::json!({"state_hash": stand, "files": ["a.txt"]}),
    );
    assert_eq!(resp_a.status().as_u16(), 200);
    let bericht_a = json_antwort(resp_a);
    assert_eq!(bericht_a["changed"], 1);
    assert_eq!(bericht_a["partial"], true);
    assert_eq!(bericht_a["remaining"], 2);
    assert_eq!(fs::read_to_string(cwd.join("a.txt")).unwrap(), "neu-a\n");
    assert_eq!(
        fs::read_to_string(cwd.join("multi.txt")).unwrap(),
        multi_alt
    );

    // 5. Einzel-Hunk-Apply (multi.txt Hunk 0) mit aktualisiertem state_hash
    let liste2 = json_antwort(get_cookie(&server, &cookie, &basis_pfad));
    let stand2 = liste2["state_hash"].as_str().expect("stand2").to_owned();
    let resp_h0 = post_json(
        &server,
        &cookie,
        &apply_pfad,
        serde_json::json!({"state_hash": stand2, "hunks": {"multi.txt": [0]}}),
    );
    assert_eq!(resp_h0.status().as_u16(), 200);
    let bericht_h0 = json_antwort(resp_h0);
    assert_eq!(bericht_h0["partial"], true);
    assert_eq!(bericht_h0["undo_available"], true);
    let nach_h0 = fs::read_to_string(cwd.join("multi.txt")).unwrap();
    assert!(nach_h0.contains("NEU-2"));
    assert!(!nach_h0.contains("NEU-19"));

    // Rest-Diff fuer multi.txt hat nur noch 1 Hunk (Index 0).
    let diff_rest = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("{basis_pfad}/diff?path=multi.txt"),
    ));
    assert_eq!(diff_rest["hunks"].as_array().expect("hunks").len(), 1);
    assert_eq!(diff_rest["hunks"][0]["index"], 0);

    // 6. Undo ueber Web-API stellt multi.txt auf Vorzustand zurueck.
    let undo_resp = post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/apply/undo"),
        serde_json::json!({}),
    );
    assert_eq!(undo_resp.status().as_u16(), 200);
    assert_eq!(
        fs::read_to_string(cwd.join("multi.txt")).unwrap(),
        multi_alt
    );
    let diff_wieder = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("{basis_pfad}/diff?path=multi.txt"),
    ));
    assert_eq!(diff_wieder["hunks"].as_array().expect("hunks").len(), 2);

    // 7. Rest komplett uebernehmen (ohne files/hunks, abwaertskompatibel) -> partial: false.
    let liste3 = json_antwort(get_cookie(&server, &cookie, &basis_pfad));
    let stand3 = liste3["state_hash"].as_str().expect("stand3").to_owned();
    let resp_rest = post_json(
        &server,
        &cookie,
        &apply_pfad,
        serde_json::json!({"state_hash": stand3}),
    );
    assert_eq!(resp_rest.status().as_u16(), 200);
    let bericht_rest = json_antwort(resp_rest);
    assert_eq!(bericht_rest["partial"], false);
    assert_eq!(bericht_rest["remaining"], 0);
    assert_eq!(
        fs::read_to_string(cwd.join("multi.txt")).unwrap(),
        multi_neu
    );
    server.stoppen();
}

#[test]
fn theme_packages_http_preserve_data_and_guard_mutations() {
    let (_temp, data, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&data, &home, &[]);
    for path in [
        "/api/settings/themes",
        "/api/settings/themes/style.css",
        "/api/settings/themes/kalnor-lime-dark/export",
    ] {
        assert_eq!(get(&server, path).status().as_u16(), 401, "{path}");
    }
    let cookie = anmelden(&server);
    let catalog_path = "/api/settings/themes";
    let initial = json_antwort(get_cookie(&server, &cookie, catalog_path));
    assert_eq!(initial["themes"].as_array().unwrap().len(), 20);
    assert_eq!(initial["icons"].as_object().unwrap().len(), 64);
    assert!(!data.join("theme-packs.json").exists());

    let mut pack = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/settings/themes/kalnor-lime-dark/export",
    ));
    assert_eq!(pack["icons"].as_object().unwrap().len(), 64);
    pack["id"] = serde_json::json!("user-http-dark");
    pack["name"] = serde_json::json!("Eigene Farben <img onerror=alert(1)>");
    let import_path = "/api/settings/themes/import";
    let no_csrf = agent()
        .post(server.pfad_url(import_path).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .send(serde_json::to_string(&pack).unwrap().as_str());
    assert_eq!(no_csrf.expect("POST ohne CSRF").status().as_u16(), 403);
    assert!(!data.join("theme-packs.json").exists());
    assert_eq!(
        post_status(&server, &cookie, import_path, pack.clone()).0,
        200
    );
    let stored = fs::read(data.join("theme-packs.json")).unwrap();
    assert_eq!(
        post_status(&server, &cookie, import_path, pack.clone()).0,
        409
    );
    assert_eq!(fs::read(data.join("theme-packs.json")).unwrap(), stored);
    for (field, value) in [
        ("id", serde_json::json!("../../outside")),
        ("version", serde_json::json!(999)),
    ] {
        let mut bad = pack.clone();
        bad[field] = value;
        assert_eq!(post_status(&server, &cookie, import_path, bad).0, 400);
        assert_eq!(fs::read(data.join("theme-packs.json")).unwrap(), stored);
    }
    for color in ["url(https://attacker.invalid/)", "#000000"] {
        let mut bad = pack.clone();
        bad["id"] = serde_json::json!("user-bad");
        bad["colors"]["text"] = serde_json::json!(color);
        assert_eq!(post_status(&server, &cookie, import_path, bad).0, 400);
        assert_eq!(fs::read(data.join("theme-packs.json")).unwrap(), stored);
    }
    let mut bad_icon = pack.clone();
    bad_icon["id"] = serde_json::json!("user-svg");
    bad_icon["icons"]["i-search"] = serde_json::json!(["M0 0<script>alert(1)</script>"]);
    assert_eq!(post_status(&server, &cookie, import_path, bad_icon).0, 400);
    assert_eq!(fs::read(data.join("theme-packs.json")).unwrap(), stored);
    let prefs = serde_json::json!({"theme":"dark", "palette_light":"kalnor-lime-light", "palette_dark":"user-http-dark"});
    assert_eq!(
        post_status(&server, &cookie, "/api/settings/appearance", prefs).0,
        200
    );
    let css = koerper(get_cookie(
        &server,
        &cookie,
        "/api/settings/themes/style.css?light=kalnor-lime-light&dark=user-http-dark",
    ));
    assert!(css.contains("data-palette-dark=\"user-http-dark\""));
    assert!(!css.contains("attacker.invalid"));
    let remove = "/api/settings/themes/remove";
    let removal = |id: &str| {
        let current = json_antwort(get_cookie(&server, &cookie, catalog_path));
        let revision = current["themes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|pack| pack["id"] == id)
            .unwrap()["revision"]
            .clone();
        serde_json::json!({"id": id, "revision": revision})
    };
    assert_eq!(
        post_status(&server, &cookie, remove, removal("user-http-dark")).0,
        409
    );
    let mut wrong_slot = serde_json::json!({"theme":"light", "palette_light":"user-http-dark", "palette_dark":"kalnor-lime-dark"});
    assert_eq!(
        post_status(
            &server,
            &cookie,
            "/api/settings/appearance",
            wrong_slot.clone()
        )
        .0,
        400
    );
    wrong_slot["palette_light"] = serde_json::json!("kalnor-lime-light");
    assert_eq!(
        post_status(&server, &cookie, "/api/settings/appearance", wrong_slot).0,
        200
    );
    let exported = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/settings/themes/user-http-dark/export",
    ));
    assert_eq!(exported, pack);
    assert_eq!(
        post_status(&server, &cookie, remove, removal("user-http-dark")).0,
        200
    );
    assert_eq!(
        get_cookie(
            &server,
            &cookie,
            "/api/settings/themes/user-http-dark/export"
        )
        .status()
        .as_u16(),
        404
    );
    assert_eq!(
        post_status(&server, &cookie, remove, removal("kalnor-lime-dark")).0,
        409
    );
    assert_eq!(
        post_status(&server, &cookie, remove, removal("kalnor-ink-dark")).0,
        200
    );
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, catalog_path))["themes"]
            .as_array()
            .unwrap()
            .len(),
        19
    );
    assert_eq!(
        post_status(
            &server,
            &cookie,
            "/api/settings/themes/restore",
            serde_json::json!({})
        )
        .0,
        200
    );
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, catalog_path))["themes"]
            .as_array()
            .unwrap()
            .len(),
        20
    );
    server.stoppen();
}

#[test]
fn changes_apply_branch_http_sichert_konflikte_und_loeschungen() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::create_dir_all(&daten).expect("daten");
    let git_ok = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&cwd)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} fehlgeschlagen: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };

    git_ok(&["init", "-b", "main"]);
    git_ok(&["config", "user.name", "Test"]);
    git_ok(&["config", "user.email", "test@example.invalid"]);
    fs::write(cwd.join("konflikt.txt"), "basis\n").expect("konflikt basis");
    fs::create_dir_all(cwd.join("alt_dir")).expect("alt_dir");
    fs::write(cwd.join("alt_dir").join("weg.txt"), "alt\n").expect("weg.txt");
    git_ok(&["add", "."]);
    git_ok(&["commit", "-m", "init"]);

    let run_id = RunId::parse("run_abcdef1234567890abcdef1234567890").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);

    // Konflikt im echten Arbeitsordner erzeugen
    std::thread::sleep(Duration::from_millis(20));
    fs::write(cwd.join("konflikt.txt"), "lokal-geandert\n").expect("lokal");

    // In Arbeitskopie: Konfliktdatei aendern, neue Datei anlegen und alt_dir/weg.txt per opaque loeschen
    fs::write(ak.oben().join("konflikt.txt"), "ki-fassung\n").expect("ki");
    fs::write(ak.oben().join("neu.txt"), "neu-inhalt\n").expect("neu");
    let opaker_ordner = ak.oben().join("alt_dir");
    fs::create_dir_all(&opaker_ordner).expect("opaker ordner");
    opaque_markieren(&opaker_ordner);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    // 1. Aktuellen state_hash ueber GET /api/runs/{id}/changes holen
    let liste = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes", run_id.as_str()),
    ));
    let stand = liste["state_hash"].as_str().expect("state_hash").to_owned();
    assert_eq!(liste["git"]["repo"], true);
    assert_eq!(
        eintrag_art(&liste, "alt_dir/weg.txt").as_deref(),
        Some("deleted")
    );

    // 2. Ungueltige ID -> 400; ungueltiger state_hash -> 400; veralteter state_hash -> 409
    assert_eq!(
        post_status(
            &server,
            &cookie,
            "/api/runs/ungueltig/changes/apply-branch",
            serde_json::json!({})
        )
        .0,
        400
    );
    assert_eq!(
        post_status(
            &server,
            &cookie,
            &format!("/api/runs/{}/changes/apply-branch", run_id.as_str()),
            serde_json::json!({ "state_hash": "kurz" })
        )
        .0,
        400
    );
    let (mismatch_status, mismatch_body) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes/apply-branch", run_id.as_str()),
        serde_json::json!({ "state_hash": "0".repeat(64) }),
    );
    assert_eq!(mismatch_status, 409);
    assert_eq!(mismatch_body["reason"], "state_hash");

    // 3. Erfolgreiche Branch-Sicherung ueber HTTP
    let (ok_status, ok_body) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes/apply-branch", run_id.as_str()),
        serde_json::json!({ "state_hash": stand }),
    );
    assert_eq!(ok_status, 200, "body={ok_body}");
    assert_eq!(ok_body["ok"], true);
    let branch = ok_body["branch"].as_str().expect("branch");
    assert_eq!(branch, "kalnor/apply-abcdef12");
    assert!(!ok_body["commit"].as_str().unwrap_or("").is_empty());

    // Echter Arbeitsordner blieb unberuehrt
    assert_eq!(git_ok(&["rev-parse", "--abbrev-ref", "HEAD"]), "main");
    assert_eq!(
        fs::read_to_string(cwd.join("konflikt.txt")).expect("lesen"),
        "lokal-geandert\n"
    );
    assert!(cwd.join("alt_dir").join("weg.txt").exists());

    // Branch enthaelt Aenderungen UND Loeschung (Art::Geloescht)
    assert_eq!(
        git_ok(&["show", &format!("{branch}:konflikt.txt")]),
        "ki-fassung"
    );
    assert_eq!(
        git_ok(&["show", &format!("{branch}:neu.txt")]),
        "neu-inhalt"
    );
    let geloescht_check = std::process::Command::new("git")
        .arg("-C")
        .arg(&cwd)
        .args(["cat-file", "-e", &format!("{branch}:alt_dir/weg.txt")])
        .output()
        .expect("cat-file");
    assert!(
        !geloescht_check.status.success(),
        "alt_dir/weg.txt muss im neuen Branch geloescht sein"
    );

    server.stoppen();
}

#[test]
fn paket_b_skills_mcp_und_strict_local_http_und_ui() {
    // 1. UI-Struktur, i18n-Paritaet und JS-Hilfsfunktionen pruefen
    let html = include_str!("../src/web/index.html");
    let js = include_str!("../src/web/app.js");
    let css = include_str!("../src/web/css/views.css");
    let de: Value = serde_json::from_str(include_str!("../src/web/i18n/de.json")).expect("de.json");
    let en: Value = serde_json::from_str(include_str!("../src/web/i18n/en.json")).expect("en.json");
    let de_keys: std::collections::BTreeSet<&str> = de
        .as_object()
        .expect("de obj")
        .keys()
        .map(String::as_str)
        .collect();
    let en_keys: std::collections::BTreeSet<&str> = en
        .as_object()
        .expect("en obj")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        de_keys, en_keys,
        "de.json und en.json muessen dieselben Schluessel haben"
    );

    for id in [
        "konfig-skills",
        "c-local-only",
        "c-local-only-text",
        "d-local-lock",
        "neu-local-only-box",
        "neu-local-only",
        "dlg-local-lock",
        "ll-abbrechen",
        "ll-sperren",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "Element {id} fehlt in index.html"
        );
    }
    for cls in [
        ".privacy-badge.privacy-strict-local",
        ".cchip.cchip-local-only-aktiv",
        ".konfig-skill-editor",
        ".konfig-mcp-form",
        ".konfig-badge-warn",
    ] {
        assert!(css.contains(cls), "CSS-Regel {cls} fehlt in views.css");
    }
    assert!(
        !js.contains("innerHTML"),
        "app.js darf kein innerHTML verwenden (CSP/DOM-Regel)"
    );

    // JS-Parser fuer MCP-Env und Skills-Markdown direkt unter Node pruefen
    let extract_fn = |name: &str| -> &str {
        let sig = format!("function {name}(");
        let start = js.find(&sig).unwrap_or_else(|| panic!("{sig} fehlt"));
        let ende = start + js[start..].find("\n}\n").expect("fn ende") + 3;
        &js[start..ende]
    };
    let script = format!(
        "{}\n{}\n{}\n{}\n{}\n\
         const assert = require('assert');\n\
         assert.deepStrictEqual(parseMcpEnvEingabe('GITHUB_PERSONAL_ACCESS_TOKEN=GITHUB_TOKEN, API_KEY=${{MY_KEY}}, SOLO, PATH=env:PATH, EMPTY='), {{\n\
           GITHUB_PERSONAL_ACCESS_TOKEN: '${{GITHUB_TOKEN}}',\n\
           API_KEY: '${{MY_KEY}}',\n\
           SOLO: '${{SOLO}}',\n\
           PATH: '${{env:PATH}}',\n\
           EMPTY: ''\n\
         }});\n\
         assert.strictEqual(formatMcpEnvEingabe({{ A: '${{KEY_A}}', B: '${{env:HOME}}' }}), 'A=KEY_A, B=${{env:HOME}}');\n\
         assert.strictEqual(extrahiereAuthKey({{ Authorization: 'Bearer ${{REMOTE_TOK}}' }}), 'REMOTE_TOK');\n\
         assert.strictEqual(extrahiereAuthKey({{ Authorization: '${{RAW_KEY}}' }}), '${{RAW_KEY}}');\n\
         const md = skillFrontmatterBauen('Code Review', 'Prueft: Diffs', '# Schritte\\n1. Test');\n\
         const parsed = skillRohAufteilen(md);\n\
         assert.strictEqual(parsed.name, 'Code Review');\n\
         assert.strictEqual(parsed.description, 'Prueft: Diffs');\n\
         assert.strictEqual(parsed.body.trim(), '# Schritte\\n1. Test');\n\
         const multi = skillRohAufteilen('\\uFEFF---\\r\\nname: Multi\\r\\ndescription: |\\r\\n  Zeile eins\\r\\n  Zeile zwei\\r\\n---\\r\\n\\r\\n# Text');\n\
         assert.strictEqual(multi.name, 'Multi');\n\
         assert.strictEqual(multi.description, 'Zeile eins Zeile zwei');\n\
         assert.strictEqual(multi.body.trim(), '# Text');\n\
         assert.strictEqual(skillRohAufteilen('# Ohne Frontmatter'), null);\n",
        extract_fn("extrahiereAuthKey"),
        extract_fn("formatMcpEnvEingabe"),
        extract_fn("parseMcpEnvEingabe"),
        extract_fn("skillFrontmatterBauen"),
        extract_fn("skillRohAufteilen"),
    );
    let node_out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        node_out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&node_out.stderr)
    );

    // 2. End-to-end HTTP-Pruefung gegen laufenden Kalnor-Webserver
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let local_run_id = RunId::parse("run_22222222222222222222222222222222").expect("RunId");
    {
        let speicher = ledger_direkt(&daten);
        speicher.anlegen(&local_run_id).expect("anlegen");
        speicher
            .anhaengen(
                &local_run_id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-11-08T10:00:00.000Z".to_owned(),
                    actor_id: "runner".to_owned(),
                    payload: Payload::RunStarted(LaufGestartet {
                        server: None,
                        server_kind: None,
                        mcp: None,
                        mcp_write: None,
                        allow_risk: None,
                        skills: None,
                        reasoning: None,
                        backend: "local".to_owned(),
                        session_id: Wert::Bekannt(
                            "sess_22222222222222222222222222222222".to_owned(),
                        ),
                        model: Wert::Bekannt("ollama/qwen".to_owned()),
                        cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                        workcopy_id: None,
                        effort: None,
                    }),
                },
            )
            .expect("run_started");
        lauf_in_zustand(&speicher, &local_run_id, "succeeded");
        std::fs::create_dir_all(daten.join("sessions")).expect("sessions");
        std::fs::write(
            daten.join("sessions/sess_22222222222222222222222222222222.json"),
            "{}",
        )
        .expect("session file");
    }
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    // Skills: Liste leer -> Anlegen -> Lesen -> 409 Duplikat -> Import -> Bad Request -> Loeschen
    let skills_0 = json_antwort(get_cookie(&server, &cookie, "/api/settings/skills"));
    assert_eq!(skills_0["skills"].as_array().map(Vec::len), Some(0));

    let (st, created) = post_status(
        &server,
        &cookie,
        "/api/settings/skills",
        serde_json::json!({
            "action": "upsert",
            "slug": "review-helper",
            "name": "Review Helper",
            "description": "Prueft Diffs: sauber",
            "body": "# Schritte\n\n1. Lesen\n",
            "overwrite": false
        }),
    );
    assert_eq!(st, 200, "body={created}");
    assert_eq!(created["slug"], "review-helper");

    let detail = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/settings/skills/review-helper",
    ));
    assert_eq!(detail["name"], "Review Helper");
    assert_eq!(detail["description"], "Prueft Diffs: sauber");
    assert_eq!(detail["editable"], true);

    let (st_dup, dup_body) = post_status(
        &server,
        &cookie,
        "/api/settings/skills",
        serde_json::json!({
            "action": "upsert",
            "slug": "review-helper",
            "name": "Review Helper",
            "description": "Neu",
            "body": "Neu",
            "overwrite": false
        }),
    );
    assert_eq!(st_dup, 409, "body={dup_body}");
    assert_eq!(dup_body["code"], "exists");
    assert_eq!(dup_body["slug"], "review-helper");

    let (st_imp, imp_body) = post_status(
        &server,
        &cookie,
        "/api/settings/skills",
        serde_json::json!({
            "action": "import",
            "content": "---\nname: Security Audit\ndescription: Prueft Trust-Boundaries\n---\n\n# Audit\n",
            "overwrite": false
        }),
    );
    assert_eq!(st_imp, 200, "body={imp_body}");
    assert_eq!(imp_body["slug"], "security-audit");

    // Ungueltiges Frontmatter -> 400; Traversal-Slug -> 400
    assert_eq!(
        post_status(
            &server,
            &cookie,
            "/api/settings/skills",
            serde_json::json!({ "action": "import", "content": "# ohne frontmatter\n" })
        )
        .0,
        400
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/api/settings/skills/..%2Fetc")
            .status()
            .as_u16(),
        400
    );

    // Loeschen
    let (st_del, _) = post_status(
        &server,
        &cookie,
        "/api/settings/skills",
        serde_json::json!({ "action": "delete", "slug": "security-audit" }),
    );
    assert_eq!(st_del, 200);
    let skills_after = json_antwort(get_cookie(&server, &cookie, "/api/settings/skills"));
    assert_eq!(skills_after["skills"].as_array().map(Vec::len), Some(1));

    // MCP: neutrale Vorlagen, HTTP/SSE-Transport, Secret-Status und Klartext-Ablehnung
    let mcps_0 = json_antwort(get_cookie(&server, &cookie, "/api/settings/mcps"));
    let tpls = mcps_0["templates"].as_array().expect("templates");
    assert!(tpls.iter().any(|t| t["transport"] == "http"));
    assert!(tpls.iter().any(|t| t["transport"] == "sse"));

    let (st_sse, sse_body) = post_status(
        &server,
        &cookie,
        "/api/settings/mcps",
        serde_json::json!({
            "action": "upsert",
            "name": "remote-demo",
            "transport": "sse",
            "url": "https://mcp.example.com/sse",
            "headers": { "Authorization": "Bearer ${DEMO_SSE_TOKEN}" },
            "env": { "EXTRA_KEY": "${DEMO_EXTRA_KEY}" },
            "note": "Demo SSE",
            "enabled": true
        }),
    );
    assert_eq!(st_sse, 200, "body={sse_body}");

    // Klartext-Token in Header wird abgelehnt
    assert_eq!(
        post_status(
            &server,
            &cookie,
            "/api/settings/mcps",
            serde_json::json!({
                "action": "upsert",
                "name": "bad-auth",
                "transport": "http",
                "url": "https://mcp.example.com/mcp",
                "headers": { "Authorization": "Bearer klartext-verboten" }
            })
        )
        .0,
        400
    );

    let mcps_1 = json_antwort(get_cookie(&server, &cookie, "/api/settings/mcps"));
    assert_eq!(mcps_1["servers"][0]["transport"], "sse");
    assert_eq!(mcps_1["servers"][0]["secret_keys"][0]["set"], false);

    assert_eq!(
        post_status(
            &server,
            &cookie,
            "/api/settings/secrets",
            serde_json::json!({ "file": "mcp", "name": "DEMO_EXTRA_KEY", "value": "geheim-1" })
        )
        .0,
        200
    );
    let mcps_2 = json_antwort(get_cookie(&server, &cookie, "/api/settings/mcps"));
    let extra_sk = mcps_2["servers"][0]["secret_keys"]
        .as_array()
        .expect("secret_keys")
        .iter()
        .find(|s| s["name"] == "DEMO_EXTRA_KEY")
        .expect("DEMO_EXTRA_KEY");
    assert_eq!(extra_sk["set"], true);

    // Strikt lokal beim Start: online-Backend + local_only: true -> 400
    let (st_lo, lo_body) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "prompt": "Darf nicht starten",
            "access": "none",
            "local_only": true
        }),
    );
    assert_eq!(st_lo, 400, "body={lo_body}");

    // Nachtraegliches Sperren eines rein lokalen Gespraechs ueber HTTP + Sperr-Durchsetzung
    let rid = local_run_id.as_str();
    let (st_lock, lock_body) = post_status(
        &server,
        &cookie,
        &format!("/api/conversations/{rid}/meta"),
        serde_json::json!({ "local_only": true }),
    );
    assert_eq!(st_lock, 200, "body={lock_body}");

    let detail_locked = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{rid}")));
    assert_eq!(detail_locked["local_only"], true);

    // Entsperren wird per 409 abgelehnt
    let (st_unlock, _) = post_status(
        &server,
        &cookie,
        &format!("/api/conversations/{rid}/meta"),
        serde_json::json!({ "local_only": false }),
    );
    assert_eq!(st_unlock, 409);

    // Follow-up und Fork auf Online-Backend werden mit 409 + code=local_only_locked abgelehnt
    let (st_fu, fu_body) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/follow-up"),
        serde_json::json!({ "prompt": "Online verboten", "backend": "claude" }),
    );
    assert_eq!(st_fu, 409, "body={fu_body}");
    assert_eq!(fu_body["code"], "local_only_locked");

    let (st_fork, fork_body) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/fork"),
        serde_json::json!({ "prompt": "Fork online verboten", "backend": "claude" }),
    );
    assert_eq!(st_fork, 409, "body={fork_body}");
    assert_eq!(fork_body["code"], "local_only_locked");

    server.stoppen();
}

#[test]
fn http_error_responses_include_stable_english_codes() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    // 401 unauthorized (missing session)
    let r401 = agent()
        .get(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .call()
        .expect("GET 401");
    assert_eq!(r401.status().as_u16(), 401);
    let b401: Value = serde_json::from_str(&r401.into_body().read_to_string().unwrap()).unwrap();
    assert_eq!(b401["code"], "unauthorized");
    assert!(b401["error"].is_string());

    // 403 forbidden (missing X-Kalnor header on state-changing request)
    let r403 = agent()
        .post(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("POST 403");
    assert_eq!(r403.status().as_u16(), 403);
    let b403: Value = serde_json::from_str(&r403.into_body().read_to_string().unwrap()).unwrap();
    assert_eq!(b403["code"], "forbidden");
    assert!(b403["error"].is_string());

    // 404 not_found (unknown API route)
    let r404 = get_cookie(&server, &cookie, "/api/does-not-exist");
    assert_eq!(r404.status().as_u16(), 404);
    let b404: Value = serde_json::from_str(&r404.into_body().read_to_string().unwrap()).unwrap();
    assert_eq!(b404["code"], "not_found");
    assert!(b404["error"].is_string());

    // 421 misdirected_request (invalid Host header)
    let r421 = agent()
        .get(server.pfad_url("/api/runs").as_str())
        .header("Host", "evil.example")
        .call()
        .expect("GET 421");
    assert_eq!(r421.status().as_u16(), 421);
    let b421: Value = serde_json::from_str(&r421.into_body().read_to_string().unwrap()).unwrap();
    assert_eq!(b421["code"], "misdirected_request");
    assert!(b421["error"].is_string());

    server.stoppen();
}

#[test]
fn login_throttles_after_repeated_failures() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let url = server.pfad_url("/login?token=invalid");
    let host = format!("kalnor.localhost:{}", server.port);

    for _ in 0..10 {
        let resp = agent()
            .get(url.as_str())
            .header("Host", &host)
            .call()
            .expect("GET /login invalid");
        assert_eq!(resp.status().as_u16(), 401);
    }

    let throttled = agent()
        .get(url.as_str())
        .header("Host", &host)
        .call()
        .expect("GET /login throttled");
    assert_eq!(throttled.status().as_u16(), 429);
    assert!(throttled.headers().get("retry-after").is_some());
    let body: Value =
        serde_json::from_str(&throttled.into_body().read_to_string().unwrap()).unwrap();
    assert_eq!(body["code"], "too_many_requests");

    server.stoppen();
}

#[test]
fn boost_features_und_saison_effekt_e2e() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let _wache = LaeufeWache::neu(&daten);

    // Seed a finished conversation run with usage (80% prompt cache hit rate) and a workspace AGENTS.md.
    fs::write(
        cwd.join("AGENTS.md"),
        "# Project Rules\nKeep diffs clean and tested.\n",
    )
    .unwrap();
    let ledger = ledger_direkt(&daten);
    let run_id = RunId::parse("run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
    ledger.anlegen(&run_id).unwrap();
    let now = "2026-12-24T10:00:00Z";
    let evs = vec![
        NeuesEreignis {
            schema_version: 0,
            ts: now.to_owned(),
            actor_id: "user".to_owned(),
            payload: Payload::TaskSubmitted(AuftragEingereicht {
                prompt: "Design caching layer".to_owned(),
                access: Some(ZugriffArt::Lesen),
                parent_run_id: None,
            }),
        },
        NeuesEreignis {
            schema_version: 0,
            ts: now.to_owned(),
            actor_id: "runner".to_owned(),
            payload: Payload::RunStarted(LaufGestartet {
                backend: "claude".to_owned(),
                session_id: Wert::Bekannt("sess-boost-1".to_owned()),
                model: Wert::Bekannt("claude-sonnet".to_owned()),
                cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                server: None,
                server_kind: None,
                reasoning: None,
                mcp: Some(vec!["github".to_owned()]),
                mcp_write: None,
                allow_risk: None,
                skills: Some(serde_json::json!(["github-pr-review"])),
                workcopy_id: None,
                effort: None,
            }),
        },
        NeuesEreignis {
            schema_version: 0,
            ts: now.to_owned(),
            actor_id: "runner".to_owned(),
            payload: Payload::Usage(Nutzung {
                provider: "claude".to_owned(),
                models: vec!["claude-sonnet".to_owned()],
                provider_request_id: Wert::Unbekannt,
                input_tokens: Wert::Bekannt(200),
                output_tokens: Wert::Bekannt(120),
                cache_read_tokens: Wert::Bekannt(800),
                cache_write_tokens: Wert::Bekannt(0),
                reasoning_tokens: Wert::Unbekannt,
                cost_micro_usd: Wert::Unbekannt,
                duration_ms: Some(Wert::Bekannt(500)),
                raw: serde_json::json!({}),
            }),
        },
        NeuesEreignis {
            schema_version: 0,
            ts: now.to_owned(),
            actor_id: "runner".to_owned(),
            payload: Payload::AssistantText(AssistentText {
                text: "Here is the proposed caching architecture.".to_owned(),
                partial: Some(false),
            }),
        },
    ];
    for ev in evs {
        ledger.anhaengen(&run_id, &ev).unwrap();
    }
    let lease = ledger.lease_nehmen(&run_id, "test", 60_000).unwrap();
    ledger
        .uebergang(&run_id, "starting", 0, lease.epoche, "test")
        .unwrap();
    ledger
        .uebergang(&run_id, "running", 1, lease.epoche, "test")
        .unwrap();
    ledger
        .uebergang(&run_id, "succeeded", 2, lease.epoche, "test")
        .unwrap();
    drop(ledger);

    // Seed a pending MCP elicitation for this run.
    let elc = kalnor::elicitation::anfrage_ablegen(
        &daten,
        &run_id,
        "cloudflare",
        &kalnor_mcp::ElicitationRequest {
            message: "Choose deploy environment".to_owned(),
            requested_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "env": { "type": "string", "enum": ["staging", "prod"] },
                    "dry_run": { "type": "boolean", "default": true }
                },
                "required": ["env"]
            }),
        },
        kalnor::elicitation::jetzt_ms() + 120_000,
    )
    .expect("seed elicitation");

    // Also seed a second local conversation to verify Drag & Drop & rubber-duck local_only enforcement.
    let local_run_id = RunId::parse("run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
    {
        let ledger = ledger_direkt(&daten);
        ledger.anlegen(&local_run_id).unwrap();
        ledger
            .anhaengen(
                &local_run_id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: now.to_owned(),
                    actor_id: "user".to_owned(),
                    payload: Payload::TaskSubmitted(AuftragEingereicht {
                        prompt: "Private local notes".to_owned(),
                        access: Some(ZugriffArt::Lesen),
                        parent_run_id: None,
                    }),
                },
            )
            .unwrap();
        ledger
            .anhaengen(
                &local_run_id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: now.to_owned(),
                    actor_id: "runner".to_owned(),
                    payload: Payload::RunStarted(LaufGestartet {
                        backend: "local".to_owned(),
                        session_id: Wert::Unbekannt,
                        model: Wert::Bekannt("ollama/llama3".to_owned()),
                        cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                        server: None,
                        server_kind: None,
                        reasoning: None,
                        mcp: None,
                        mcp_write: None,
                        allow_risk: None,
                        skills: None,
                        workcopy_id: None,
                        effort: None,
                    }),
                },
            )
            .unwrap();
        let lease = ledger.lease_nehmen(&local_run_id, "test", 60_000).unwrap();
        ledger
            .uebergang(&local_run_id, "starting", 0, lease.epoche, "test")
            .unwrap();
        ledger
            .uebergang(&local_run_id, "running", 1, lease.epoche, "test")
            .unwrap();
        ledger
            .uebergang(&local_run_id, "succeeded", 2, lease.epoche, "test")
            .unwrap();
    }

    let fake_bin = fakeclaude_bin();
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_CLAUDE_BIN", fake_bin.to_str().unwrap())],
    );
    let cookie = anmelden(&server);

    // 1. Plugin & Connector Bundles: list, 1-click install, toggle, reject plaintext secret, uninstall.
    let bundles_0 = json_antwort(get_cookie(&server, &cookie, "/api/settings/bundles"));
    let list0 = bundles_0["bundles"].as_array().expect("bundles array");
    assert!(list0.iter().any(|b| b["id"] == "github"));
    assert!(list0.iter().any(|b| b["id"] == "cloudflare"));
    assert!(list0.iter().any(|b| b["id"] == "spotify"));

    let (st_inst, inst_body) = post_status(
        &server,
        &cookie,
        "/api/settings/bundles/install",
        serde_json::json!({ "id": "github" }),
    );
    assert_eq!(st_inst, 200, "body={inst_body}");
    assert_eq!(inst_body["ok"], true);
    assert_eq!(
        inst_body["missing_secrets"],
        serde_json::json!(["GITHUB_TOKEN"])
    );

    let (st_tog, tog_body) = post_status(
        &server,
        &cookie,
        "/api/settings/bundles/toggle",
        serde_json::json!({ "id": "github", "enabled": false }),
    );
    assert_eq!(st_tog, 200, "body={tog_body}");
    assert_eq!(tog_body["enabled"], false);

    // Plaintext secret in custom bundle must be rejected with 400.
    let (st_bad_bundle, _) = post_status(
        &server,
        &cookie,
        "/api/settings/bundles/install",
        serde_json::json!({
            "manifest": {
                "version": 1,
                "id": "bad-sec",
                "name": "Bad Sec",
                "description": "Plaintext secret test",
                "mcp_servers": [{
                    "name": "bad-srv",
                    "transport": "stdio",
                    "command": "npx",
                    "args": ["-y", "x"],
                    "env": { "TOKEN": "plaintext_secret_value" }
                }]
            }
        }),
    );
    assert_eq!(st_bad_bundle, 400);

    let (st_uninst, _) = post_status(
        &server,
        &cookie,
        "/api/settings/bundles/uninstall",
        serde_json::json!({ "id": "github" }),
    );
    assert_eq!(st_uninst, 200);

    // 2. MCP Elicitation: appears in detail, inbox, & list, validates schema, accepts once, rejects duplicate.
    let rid = run_id.as_str();
    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{rid}")));
    assert_eq!(detail["open_elicitations"].as_array().unwrap().len(), 1);
    let inbox_with_elc = json_antwort(get_cookie(&server, &cookie, "/api/inbox"));
    assert!(
        inbox_with_elc["items"].as_array().unwrap().iter().any(|i| {
            i["run_id"] == rid
                && i["kind"] == "waiting_input"
                && i["detail"]
                    .as_str()
                    .is_some_and(|d| d.contains("cloudflare"))
        }),
        "pending MCP elicitation missing from /api/inbox: {inbox_with_elc}"
    );
    let elc_list = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/elicitations"),
    ));
    assert_eq!(
        elc_list["elicitations"][0]["elicitation_id"],
        elc.elicitation_id
    );

    let (st_bad_elc, _) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/elicitations/{}", elc.elicitation_id),
        serde_json::json!({ "action": "accept", "content": { "env": "invalid-env" } }),
    );
    assert_eq!(st_bad_elc, 400);

    let (st_ok_elc, ok_elc) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/elicitations/{}", elc.elicitation_id),
        serde_json::json!({ "action": "accept", "content": { "env": "staging", "dry_run": false } }),
    );
    assert_eq!(st_ok_elc, 200, "body={ok_elc}");
    assert_eq!(ok_elc["action"], "accept");

    let inbox_after_elc = json_antwort(get_cookie(&server, &cookie, "/api/inbox"));
    assert!(
        !inbox_after_elc["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["run_id"] == rid && i["kind"] == "waiting_input"),
        "resolved MCP elicitation still shown in /api/inbox: {inbox_after_elc}"
    );

    let (st_dup_elc, _) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/elicitations/{}", elc.elicitation_id),
        serde_json::json!({ "action": "decline" }),
    );
    assert_eq!(st_dup_elc, 409);

    // 3. Context & Cache Doctor: exact integer hit_permille (800 = 80.0%) and breakdown.
    let doc = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/context-doctor"),
    ));
    assert_eq!(doc["conversation_cache"]["hit_permille"], 800);
    assert_eq!(doc["conversation_cache"]["status"], "good");
    assert!(doc["breakdown"]["rules"]["tokens"].as_u64().unwrap() > 0);
    assert_eq!(doc["breakdown"]["mcp"]["server_count"], 1);

    // 4. Conversation Summary (for Drag & Drop context) + /btw side-chat + /rubber-duck review.
    let summary = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/summary"),
    ));
    assert_eq!(summary["conversation_id"], rid);
    assert!(
        summary["summary_text"]
            .as_str()
            .unwrap()
            .contains("caching architecture")
    );

    let (st_btw, btw_resp) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/btw"),
        serde_json::json!({ "question": "What TTL should we pick?" }),
    );
    assert_eq!(st_btw, 202, "body={btw_resp}");
    let btw_run_id = btw_resp["run_id"].as_str().unwrap().to_owned();
    let btw_list = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/btw"),
    ));
    assert_eq!(btw_list["entries"].as_array().unwrap().len(), 1);
    // Side-chat run must NOT pollute the main sidebar list or the unified inbox!
    let main_runs = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    assert!(
        !main_runs
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["run_id"] == btw_run_id),
        "btw run leaked into main /api/runs list"
    );
    let inbox_with_btw = json_antwort(get_cookie(&server, &cookie, "/api/inbox"));
    assert!(
        !inbox_with_btw["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["run_id"] == btw_run_id),
        "btw run leaked into /api/inbox: {inbox_with_btw}"
    );

    let (st_rd, rd_resp) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/rubber-duck"),
        serde_json::json!({ "focus": "cache invalidation races", "backend": "claude" }),
    );
    assert_eq!(st_rd, 202, "body={rd_resp}");
    let rd_list = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/rubber-duck"),
    ));
    assert_eq!(rd_list["reviews"].as_array().unwrap().len(), 1);

    // Clear /btw side-chat history via DELETE.
    let del_btw = delete_cookie(&server, &cookie, &format!("/api/runs/{rid}/btw"));
    assert_eq!(del_btw.status().as_u16(), 200);
    let btw_after = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/btw"),
    ));
    assert_eq!(btw_after["entries"].as_array().unwrap().len(), 0);

    // Drag & Drop conversation reference attachment (`ref_conversations`) + local_only enforcement.
    let (st_ref_ok, ref_ok) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd.to_string_lossy(),
            "prompt": "Build on the caching design",
            "ref_conversations": [rid]
        }),
    );
    assert_eq!(st_ref_ok, 202, "body={ref_ok}");
    let ref_run_id = ref_ok["run_id"].as_str().unwrap().to_owned();
    let _ = warte_auf_zustand(
        &server,
        &cookie,
        &ref_run_id,
        &["succeeded", "failed", "cancelled"],
    );
    let ref_detail = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{ref_run_id}"),
    ));
    assert_eq!(ref_detail["task"], "Build on the caching design");
    {
        let ledger = ledger_direkt(&daten);
        let parsed_ref_id = RunId::parse(&ref_run_id).unwrap();
        let evs = ledger.ereignisse(&parsed_ref_id).unwrap();
        let raw_prompt = evs
            .iter()
            .find_map(|e| match &e.payload {
                Payload::TaskSubmitted(t) => Some(t.prompt.as_str()),
                _ => None,
            })
            .expect("raw TaskSubmitted prompt");
        assert!(
            raw_prompt.contains("[Referenced conversations]"),
            "missing referenced conversation block in raw prompt: {raw_prompt}"
        );
        assert!(
            raw_prompt.contains("Design caching layer"),
            "missing referenced conversation summary in raw prompt: {raw_prompt}"
        );
    }

    // Lock local_run_id as local_only, then verify Drag & Drop AND /rubber-duck reject online claude with 409.
    let lrid = local_run_id.as_str();
    let (st_lock, lock_body) = post_status(
        &server,
        &cookie,
        &format!("/api/conversations/{lrid}/meta"),
        serde_json::json!({ "local_only": true }),
    );
    assert_eq!(st_lock, 200, "body={lock_body}");

    let (st_ref_deny, ref_deny) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd.to_string_lossy(),
            "prompt": "Leak local notes?",
            "ref_conversations": [lrid]
        }),
    );
    assert_eq!(st_ref_deny, 409, "body={ref_deny}");
    assert_eq!(ref_deny["code"], "local_only_locked");

    let (st_rd_deny, rd_deny) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{lrid}/rubber-duck"),
        serde_json::json!({ "focus": "check", "backend": "claude" }),
    );
    assert_eq!(st_rd_deny, 409, "body={rd_deny}");
    assert_eq!(rd_deny["code"], "local_only_locked");

    // 5. Speech status endpoint.
    let speech = json_antwort(get_cookie(&server, &cookie, "/api/speech/status"));
    assert!(speech["local_whisper_available"].is_boolean());

    // 6. PWA manifest + seasonal effect persistence in appearance & HTML root.
    let manifest_resp = get_cookie(&server, &cookie, "/manifest.webmanifest");
    assert_eq!(manifest_resp.status().as_u16(), 200);
    let manifest_json = json_antwort(manifest_resp);
    assert_eq!(manifest_json["short_name"], "Kalnor");
    assert_eq!(manifest_json["display"], "standalone");

    let (st_app, _) = post_status(
        &server,
        &cookie,
        "/api/settings/appearance",
        serde_json::json!({
            "theme": "dark",
            "palette_light": "kalnor-lime-light",
            "palette_dark": "kalnor-lime-dark",
            "seasonal_effect": "winter"
        }),
    );
    assert_eq!(st_app, 200);
    let app_read = json_antwort(get_cookie(&server, &cookie, "/api/settings/appearance"));
    assert_eq!(app_read["seasonal_effect"], "winter");
    let index_html = koerper(get_cookie(&server, &cookie, "/"));
    assert!(
        index_html.contains("data-seasonal-effect=\"winter\""),
        "index HTML missing seasonal_effect attribute"
    );

    let (st_bad_season, _) = post_status(
        &server,
        &cookie,
        "/api/settings/appearance",
        serde_json::json!({
            "theme": "dark",
            "palette_light": "kalnor-lime-light",
            "palette_dark": "kalnor-lime-dark",
            "seasonal_effect": "halloween"
        }),
    );
    assert_eq!(st_bad_season, 400);

    // Wait briefly for fakeclaude side runs to settle cleanly before teardown.
    thread::sleep(Duration::from_millis(300));
    server.stoppen();
}

#[test]
fn remote_lan_tailscale_host_allowlist_und_mobile_login_link() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .arg("web")
        .arg("--port")
        .arg("0")
        .arg("--preview-port")
        .arg("0")
        .arg("--bind")
        .arg("127.0.0.1")
        .arg("--allow-host")
        .arg("100.88.12.34")
        .env("KALNOR_DATA", &daten)
        .env("HOME", &home)
        .env("KALNOR_CONFIG", home.join(".config/kalnor"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut kind = befehl.spawn().expect("web remote starten");
    let stdout = kind.stdout.take().expect("stdout");
    let mut leser = std::io::BufReader::new(stdout);
    let mut zeile = String::new();
    leser.read_line(&mut zeile).expect("login url");
    let url = zeile.trim();
    let rest = url
        .strip_prefix("http://kalnor.localhost:")
        .expect("url prefix");
    let (port_s, q) = rest.split_once('/').expect("port split");
    let port: u16 = port_s.parse().expect("port");
    let token = q.strip_prefix("login?token=").expect("token").to_owned();
    let mut server = Server { kind, port, token };

    // Login using the allowlisted Tailscale IP Host header!
    let ts_host = format!("100.88.12.34:{port}");
    let login_resp = agent()
        .get(
            server
                .pfad_url(&format!("/login?token={}", server.token))
                .as_str(),
        )
        .header("Host", &ts_host)
        .call()
        .expect("remote login");
    assert_eq!(login_resp.status().as_u16(), 303);
    let cookie = login_resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // Verify GET /api/remote/status works with Tailscale Host header.
    let status_resp = agent()
        .get(server.pfad_url("/api/remote/status").as_str())
        .header("Host", &ts_host)
        .header("Cookie", &cookie)
        .call()
        .expect("remote status");
    assert_eq!(status_resp.status().as_u16(), 200);
    let status_json = json_antwort(status_resp);
    assert_eq!(status_json["remote_enabled"], true);
    assert_eq!(
        status_json["allowed_hosts"],
        serde_json::json!(["100.88.12.34"])
    );

    // Non-allowlisted host MUST still be rejected with 421.
    let evil_resp = agent()
        .get(server.pfad_url("/api/remote/status").as_str())
        .header("Host", format!("evil.attacker:{port}").as_str())
        .header("Cookie", &cookie)
        .call()
        .expect("evil host");
    assert_eq!(evil_resp.status().as_u16(), 421);

    // Minting a one-time mobile login link for allowlisted host succeeds; unknown host returns 403.
    let ok_payload = serde_json::json!({ "host": "100.88.12.34", "https": false }).to_string();
    let link_resp = agent()
        .post(server.pfad_url("/api/remote/login-link").as_str())
        .header("Host", &ts_host)
        .header("Origin", format!("http://{ts_host}").as_str())
        .header("X-Kalnor", "1")
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .send(ok_payload.as_str())
        .expect("login link");
    assert_eq!(link_resp.status().as_u16(), 200);
    let link_json = json_antwort(link_resp);
    assert!(
        link_json["url"]
            .as_str()
            .unwrap()
            .starts_with(&format!("http://100.88.12.34:{port}/login?token="))
    );

    let bad_payload = serde_json::json!({ "host": "evil.attacker", "https": false }).to_string();
    let bad_link = agent()
        .post(server.pfad_url("/api/remote/login-link").as_str())
        .header("Host", &ts_host)
        .header("Origin", format!("http://{ts_host}").as_str())
        .header("X-Kalnor", "1")
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .send(bad_payload.as_str())
        .expect("bad login link");
    assert_eq!(bad_link.status().as_u16(), 403);

    server.stoppen();
}

#[test]
fn rubber_duck_enthaelt_gefilterten_arbeitskopie_diff_e2e() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let _wache = LaeufeWache::neu(&daten);

    // Seed an original file in the workspace and a modified version (with a synthetic secret)
    // inside the run's working copy (`Arbeitskopie`).
    fs::create_dir_all(cwd.join("src")).expect("cwd src");
    fs::write(
        cwd.join("src/cache.rs"),
        "pub fn ttl_seconds() -> u64 { 60 }\n",
    )
    .expect("orig cache.rs");
    fs::write(cwd.join("src/z_boundary.rs"), "// baseline\n").expect("orig z_boundary.rs");

    let run_id = RunId::parse("run_cccccccccccccccccccccccccccccccc").unwrap();
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::create_dir_all(ak.oben().join("src")).expect("oben src");
    let synthetic_ghp = "ghp_1234567890abcdef1234567890abcdef1234";
    let synthetic_bearer = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9_synthetic_test_token";
    let boundary_ghp = "ghp_999988887777666655554444333322221111";
    fs::write(
        ak.oben().join("src/cache.rs"),
        format!(
            "pub fn ttl_seconds() -> u64 {{ 300 }}\n\
             const TOKEN: &str = \"{synthetic_ghp}\";\n\
             const HDR: &str = \"Authorization: Bearer {synthetic_bearer}\";\n"
        ),
    )
    .expect("modified cache.rs in working copy");
    // Place a secret straddling the 6,000-char diff truncation boundary to prove
    // secret redaction runs BEFORE truncation (no partial secret prefix leak).
    let mut boundary_src = String::new();
    for idx in 0..38 {
        boundary_src.push_str(&format!(
            "pub const PAD_{idx:02}: &str = \"{}\";\n",
            "x".repeat(120)
        ));
    }
    boundary_src.push_str(&format!(
        "pub const EDGE_SECRET: &str = \"{} {boundary_ghp}\";\n",
        "y".repeat(25)
    ));
    fs::write(ak.oben().join("src/z_boundary.rs"), boundary_src)
        .expect("modified z_boundary.rs in working copy");

    let fake_bin = fakeclaude_bin();
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_CLAUDE_BIN", fake_bin.to_str().unwrap())],
    );
    let cookie = anmelden(&server);

    let (status, resp) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{}/rubber-duck", run_id.as_str()),
        serde_json::json!({
            "focus": "Check TTL change and credential hygiene",
            "backend": "claude"
        }),
    );
    assert_eq!(status, 202, "rubber-duck response={resp}");
    let rd_run_id = resp["run_id"].as_str().expect("reviewer run_id").to_owned();
    // Rubber-duck runs are hidden from main `/api/runs`, so poll `/api/runs/{rd_run_id}` directly.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let detail = json_antwort(get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{rd_run_id}"),
        ));
        if matches!(
            detail["state"].as_str(),
            Some("succeeded" | "failed" | "cancelled")
        ) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "rubber-duck reviewer run {rd_run_id} did not reach terminal state: {detail}"
        );
        thread::sleep(Duration::from_millis(50));
    }

    // Inspect the raw (unfiltered) TaskSubmitted prompt persisted for the independent reviewer.
    let ledger = ledger_direkt(&daten);
    let parsed_rd_id = RunId::parse(&rd_run_id).unwrap();
    let evs = ledger.ereignisse(&parsed_rd_id).unwrap();
    let raw_prompt = evs
        .iter()
        .find_map(|e| match &e.payload {
            Payload::TaskSubmitted(t) => Some(t.prompt.as_str()),
            _ => None,
        })
        .expect("TaskSubmitted prompt for rubber-duck reviewer");

    assert!(
        raw_prompt.contains("[Working Copy Diff Under Review]"),
        "missing working copy diff block in reviewer prompt: {raw_prompt}"
    );
    assert!(
        raw_prompt.contains("--- src/cache.rs"),
        "missing modified file header in reviewer prompt: {raw_prompt}"
    );
    assert!(
        raw_prompt.contains("-pub fn ttl_seconds() -> u64 { 60 }"),
        "missing removed line in reviewer prompt: {raw_prompt}"
    );
    assert!(
        raw_prompt.contains("+pub fn ttl_seconds() -> u64 { 300 }"),
        "missing added line in reviewer prompt: {raw_prompt}"
    );
    assert!(
        !raw_prompt.contains(synthetic_ghp),
        "raw GitHub token leaked into reviewer prompt: {raw_prompt}"
    );
    assert!(
        !raw_prompt.contains(synthetic_bearer),
        "raw Bearer token leaked into reviewer prompt: {raw_prompt}"
    );
    assert!(
        !raw_prompt.contains("ghp_99998888"),
        "boundary-crossing GitHub token prefix leaked into reviewer prompt: {raw_prompt}"
    );
    assert!(
        raw_prompt.contains("[geschwärzt:"),
        "expected secret redaction marker in reviewer prompt: {raw_prompt}"
    );

    server.stoppen();
}

#[test]
fn mcp_elicitation_vollstaendiger_e2e_rundlauf_ueber_web_api() {
    // Place daten/home/cwd under target/tmp (outside /tmp, as required by the run sandbox hull).
    let tmp = tempfile::Builder::new()
        .prefix("elc")
        .tempdir_in(tmp_basis_ausserhalb_tmp())
        .expect("target tmpdir");
    let root = fs::canonicalize(tmp.path()).expect("canonicalize tmp");
    let daten = root.join("daten");
    let home = root.join("home");
    let cwd = home.join("cwd");
    fs::create_dir_all(&daten).expect("daten");
    fs::create_dir_all(&cwd).expect("cwd");
    let _wache = LaeufeWache::neu(&daten);

    // Short 0700 runtime directory outside /tmp for the broker socket.
    let rt_basis = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from("/dev/shm"));
    let laufordner = tempfile::Builder::new()
        .prefix("el")
        .tempdir_in(rt_basis)
        .expect("runtime dir");
    fs::set_permissions(laufordner.path(), fs::Permissions::from_mode(0o700)).expect("chmod 0700");

    // Configure MCP catalog with `fakemcp` configured to emit `elicitation/create` on `tools/call`.
    let fakemcp_cfg = serde_json::json!({ "elicitation_probe": true }).to_string();
    let schreibe = |pfad: PathBuf, text: String| {
        if let Some(eltern) = pfad.parent() {
            fs::create_dir_all(eltern).expect("dir");
        }
        fs::write(pfad, text).expect("write");
    };
    schreibe(
        home.join("wissen/ai/environment.json"),
        serde_json::json!({
            "repo_basis": home.join("repos"),
            "mcp": [{
                "name": "fakemcp",
                "agents": ["native"],
                "profile": ["desktop"],
                "transport": "stdio",
                "command": gemeinsam::hilfsbinary("fakemcp"),
                "args": [fakemcp_cfg],
                "hinweis": "Elicitation E2E test server"
            }]
        })
        .to_string(),
    );
    schreibe(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({
            "registry": home.join("wissen/ai/environment.json"),
            "skills": [],
            "profile": "desktop",
            "servers": {
                "fakemcp": {
                    "provides_private": false,
                    "provides_untrusted": false,
                    "can_send": false
                }
            }
        })
        .to_string(),
    );

    // Prepare a fakeclaude MCP script that invokes `fakemcp__lesen` through the real broker + Werkzeugsatz.
    let strom = cwd.join("elc.strom.jsonl");
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/claude/claude-run.jsonl"),
        &strom,
    )
    .expect("copy claude fixture");
    let ergebnis_pfad = cwd.join("elc.ergebnis.json");
    let skript_pfad = cwd.join("elc.skript.json");
    fs::write(
        &skript_pfad,
        serde_json::json!({
            "ergebnis": ergebnis_pfad,
            "strom": strom,
            "aufrufe": [
                {"name": "fakemcp__lesen", "arguments": {"probe": "accept"}},
                {"name": "fakemcp__lesen", "arguments": {"probe": "decline"}}
            ],
            "zusatz": []
        })
        .to_string(),
    )
    .expect("write fakeclaude script");

    let fake_bin = fakeclaude_bin();
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_CLAUDE_BIN", fake_bin.to_str().unwrap()),
            (
                "KALNOR_RUNTIME_DIR",
                laufordner.path().to_str().expect("runtime dir"),
            ),
        ],
    );
    let cookie = anmelden(&server);

    // Launch a real run via POST /api/runs with `--mcp fakemcp`.
    let (st_run, run_resp) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd.to_string_lossy(),
            "access": "write",
            "mcp": ["fakemcp"],
            "prompt": format!("mcp:{}", skript_pfad.display())
        }),
    );
    assert_eq!(st_run, 202, "run launch response={run_resp}");
    let run_id = run_resp["run_id"].as_str().expect("run_id").to_owned();

    // Poll the live Web API until `fakemcp`'s `elicitation/create` surfaces via `Werkzeugsatz` + `elicitation.rs`.
    let deadline = Instant::now() + Duration::from_secs(20);
    let elc = loop {
        let liste = json_antwort(get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{run_id}/elicitations"),
        ));
        if let Some(first) = liste["elicitations"]
            .as_array()
            .and_then(|arr| arr.first())
            .cloned()
        {
            break first;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for fakemcp elicitation/create on /api/runs/{run_id}/elicitations"
        );
        thread::sleep(Duration::from_millis(50));
    };

    let elc_id = elc["elicitation_id"]
        .as_str()
        .expect("elicitation_id")
        .to_owned();
    assert_eq!(elc["server"], "fakemcp");
    assert_eq!(elc["message"], "Select deployment target");

    // Verify unified inbox also surfaces the live waiting elicitation.
    let inbox = json_antwort(get_cookie(&server, &cookie, "/api/inbox"));
    assert!(
        inbox["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|it| it["run_id"] == run_id && it["kind"] == "waiting_input"),
        "live elicitation missing from /api/inbox: {inbox}"
    );

    // Invalid schema payload must be rejected with 400 and leave the elicitation pending.
    let (st_bad, _) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run_id}/elicitations/{elc_id}"),
        serde_json::json!({
            "action": "accept",
            "content": { "target": "invalid-env" }
        }),
    );
    assert_eq!(st_bad, 400);

    // Submit the valid structured response through the real Web API to unblock `fakemcp`.
    let (st_ok, ok_body) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run_id}/elicitations/{elc_id}"),
        serde_json::json!({
            "action": "accept",
            "content": { "target": "staging" }
        }),
    );
    assert_eq!(st_ok, 200, "elicitation submit response={ok_body}");
    assert_eq!(ok_body["run_id"], run_id);
    assert_eq!(ok_body["elicitation_id"], elc_id);
    assert_eq!(ok_body["action"], "accept");

    // Second live MCP tool call triggers a fresh elicitation; submit `decline` via Web API.
    let deadline2 = Instant::now() + Duration::from_secs(20);
    let elc2 = loop {
        let liste = json_antwort(get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{run_id}/elicitations"),
        ));
        if let Some(next) = liste["elicitations"]
            .as_array()
            .and_then(|arr| arr.iter().find(|it| it["elicitation_id"] != elc_id))
            .cloned()
        {
            break next;
        }
        assert!(
            Instant::now() < deadline2,
            "timed out waiting for second fakemcp elicitation/create on /api/runs/{run_id}/elicitations"
        );
        thread::sleep(Duration::from_millis(50));
    };
    let elc2_id = elc2["elicitation_id"]
        .as_str()
        .expect("second elicitation_id")
        .to_owned();
    let (st_dec, dec_body) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run_id}/elicitations/{elc2_id}"),
        serde_json::json!({
            "action": "decline"
        }),
    );
    assert_eq!(st_dec, 200, "elicitation decline response={dec_body}");
    assert_eq!(dec_body["action"], "decline");

    // The blocked MCP tool calls must now unblock and complete the run cleanly.
    let endzustand = warte_auf_zustand(
        &server,
        &cookie,
        &run_id,
        &["succeeded", "failed", "cancelled"],
    );
    assert_eq!(
        endzustand, "succeeded",
        "run did not succeed after elicitation"
    );

    // Verify `fakemcp` actually received the submitted payload and returned it to the tool caller.
    fn finde_datei(ort: &Path, name: &std::ffi::OsStr) -> Option<PathBuf> {
        for eintrag in fs::read_dir(ort).ok()?.flatten() {
            let pfad = eintrag.path();
            let art = eintrag.file_type().ok()?;
            if art.is_dir() {
                if let Some(f) = finde_datei(&pfad, name) {
                    return Some(f);
                }
            } else if art.is_file() && pfad.file_name() == Some(name) {
                return Some(pfad);
            }
        }
        None
    }
    let erg_datei = if ergebnis_pfad.exists() {
        ergebnis_pfad
    } else {
        finde_datei(&daten, ergebnis_pfad.file_name().unwrap())
            .expect("fakeclaude result file in working copy")
    };
    let erg: Value =
        serde_json::from_str(&fs::read_to_string(&erg_datei).expect("read result")).unwrap();
    let tool_res = &erg["ergebnisse"][0];
    assert_eq!(
        tool_res["result"]["content"][0]["text"], "elicited:accept:staging",
        "unexpected fakemcp accept result: {tool_res}"
    );
    assert_eq!(tool_res["result"]["isError"], false);
    let tool_res2 = &erg["ergebnisse"][1];
    assert_eq!(
        tool_res2["result"]["content"][0]["text"], "elicited:decline:none",
        "unexpected fakemcp decline result: {tool_res2}"
    );
    assert_eq!(tool_res2["result"]["isError"], false);

    // No pending elicitations remain after completion.
    let after = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{run_id}/elicitations"),
    ));
    assert_eq!(after["elicitations"].as_array().unwrap().len(), 0);

    server.stoppen();
}

#[test]
fn ui_asset_version_header_und_auto_reload_verdrahtet() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    for pfad in ["/", "/api/runs"] {
        let antwort = get_cookie(&server, &cookie, pfad);
        let tag = antwort
            .headers()
            .get("x-kalnor-ui")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_else(|| panic!("missing x-kalnor-ui header on {pfad}"));
        assert_eq!(
            tag.len(),
            16,
            "unexpected x-kalnor-ui length on {pfad}: {tag}"
        );
        assert!(
            tag.bytes().all(|b| b.is_ascii_hexdigit()),
            "x-kalnor-ui must be hex on {pfad}: {tag}"
        );
    }
    let js = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/app.js"))
        .expect("read app.js");
    assert!(js.contains("x-kalnor-ui"));
    assert!(js.contains("window.location.reload()"));
    assert!(js.contains("ui.updated_reload_hint"));
    server.stoppen();
}

#[test]
fn gespraechslink_kopieren_in_menue_und_details_verdrahtet() {
    let html = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/index.html"))
        .expect("read index.html");
    let js = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/app.js"))
        .expect("read app.js");
    let en = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/i18n/en.json"))
        .expect("read en.json");
    let de = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/i18n/de.json"))
        .expect("read de.json");

    assert!(html.contains(r#"id="i-link""#));
    assert!(html.contains(r#"id="d-link""#));
    assert!(js.contains("function gespraechLink("));
    assert!(js.contains("async function kopiereGespraechLink("));
    assert!(js.contains(r#"window.location.origin + "/#/lauf/" + encodeURIComponent(ziel)"#));
    assert!(js.contains(r#"tr("conversation.copy_link", "Copy link")"#));
    for key in [
        "\"conversation.copy_link\"",
        "\"conversation.copy_link_title\"",
        "\"conversation.link_copied\"",
    ] {
        assert!(en.contains(key), "missing {key} in en.json");
        assert!(de.contains(key), "missing {key} in de.json");
    }
}

#[test]
fn detail_kopf_und_composer_chips_laufen_nicht_ueber() {
    let css = ALLE_CSS;
    let html = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/index.html"))
        .expect("read index.html");
    assert!(css.contains(
        ".d-leiste-zeile {\n  display: flex;\n  align-items: center;\n  flex-wrap: wrap;"
    ));
    assert!(css.contains(
        ".d-leiste-zeile > .d-titel,\n.d-leiste-zeile > .inline-name {\n  flex: 1 0 100%;"
    ));
    assert!(css.contains("z-index: calc(var(--z-sticky) - 1);"));
    assert!(html.contains(r#"data-ico="link""#));

    let chrome = ["google-chrome-stable", "google-chrome", "chromium"]
        .into_iter()
        .find(|name| {
            Command::new(name)
                .arg("--version")
                .output()
                .map(|a| a.status.success())
                .unwrap_or(false)
        });
    let Some(chrome) = chrome else {
        eprintln!("Chrome fehlt: Messung von Detail-Kopf und Composer-Chips uebersprungen");
        return;
    };
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    fs::write(verzeichnis.path().join("app.css"), css).expect("app.css");
    let test_html = r#"<!doctype html>
<html lang="de">
<head>
<meta charset="utf-8">
<title>offen</title>
<link rel="stylesheet" href="app.css">
</head>
<body>
<div class="d-leiste" id="probe-leiste" style="width:700px;max-width:none;margin:0;">
  <div class="d-leiste-zeile">
    <h2 id="d-titel" class="d-titel">Kannst Du mir die App Design Richtlinien von titanium hive raussuchen?</h2>
    <span id="d-badge" class="badge">Running</span>
    <span id="d-privacy" class="privacy-badge privacy-subscription">Online · Abo</span>
    <button id="d-suche-knopf" class="knopf icon ghost" type="button">Q</button>
    <button id="d-mehr" class="knopf icon ghost" type="button">...</button>
    <button id="d-komprimieren" class="knopf ghost klein-knopf" type="button"><span class="knopf-text">Komprimieren</span></button>
    <button id="d-export" class="knopf ghost klein-knopf" type="button"><span class="knopf-text">Export (.md)</span></button>
    <label id="d-export-voll-wrap" class="d-export-voll"><input type="checkbox"><span>Vollständig</span></label>
    <button id="d-abbrechen" class="knopf gefahr klein-knopf" type="button"><span class="knopf-text">Abbrechen</span></button>
  </div>
</div>
<div class="composer-box" id="probe-composer" style="width:620px;margin-top:24px;">
  <div class="composer-fuss">
    <div class="composer-chips">
      <span class="cwrap"><button class="cchip cchip-ikone cchip-plus" type="button">+</button></span>
      <span class="cwrap"><button id="folge-modell-knopf" class="cchip cchip-modell" type="button"><span id="folge-modell-knopf-text" class="cchip-text">Antigravity · Orchestrator (Neon)</span></button></span>
    </div>
    <div class="composer-aktionen">
      <span class="cwrap"><button id="folge-zugriff-knopf" class="cchip cchip-zugriff" type="button"><span class="ikone-slot"><svg class="ico" aria-hidden="true" width="16" height="16"></svg></span><span id="folge-zugriff-knopf-text" class="cchip-text">Lesen</span></button></span>
      <button class="cchip cchip-ikone sprache-knopf" type="button">M</button>
      <button class="knopf primaer composer-senden composer-kreis" type="button">S</button>
    </div>
  </div>
</div>
<script>
  const fehler = [];
  const leiste = document.getElementById("probe-leiste");
  const titel = document.getElementById("d-titel");
  const abbr = document.getElementById("d-abbrechen");
  const lr = leiste.getBoundingClientRect();
  const tr = titel.getBoundingClientRect();
  const ar = abbr.getBoundingClientRect();
  if (tr.width < 500) fehler.push("d-titel zu schmal: " + tr.width);
  if (tr.height > 64) fehler.push("d-titel zu hoch: " + tr.height);
  if (ar.right > lr.right + 1) fehler.push("d-abbrechen clipped: " + ar.right + " > " + lr.right);
  if (leiste.scrollWidth > leiste.clientWidth + 1) fehler.push("d-leiste overflow: " + leiste.scrollWidth + " > " + leiste.clientWidth);
  const zk = document.getElementById("folge-zugriff-knopf");
  const zt = document.getElementById("folge-zugriff-knopf-text");
  if (zt.scrollWidth > zt.clientWidth + 1) fehler.push("zugriff text truncated: " + zt.scrollWidth + " > " + zt.clientWidth);
  if (zk.getBoundingClientRect().width < 68) fehler.push("zugriff button zu schmal: " + zk.getBoundingClientRect().width);
  document.title = "ERGEBNIS" + JSON.stringify({ fehler, tr, ar, lr, zugriffW: zk.getBoundingClientRect().width }) + "ENDE";
</script>
</body>
</html>
"#;
    let seite = verzeichnis.path().join("layout_probe.html");
    fs::write(&seite, test_html).expect("Seite");
    let profil = verzeichnis.path().join("profil");
    let aus = Command::new(chrome)
        .args([
            "--headless=new",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--window-size=1360,860",
            "--virtual-time-budget=3000",
        ])
        .arg(format!("--user-data-dir={}", profil.display()))
        .arg("--dump-dom")
        .arg(format!("file://{}", seite.display()))
        .output()
        .expect("Chrome");
    let dom = String::from_utf8_lossy(&aus.stdout);
    let ergebnis = dom
        .split("<title>ERGEBNIS")
        .nth(1)
        .and_then(|t| t.split("ENDE</title>").next())
        .unwrap_or_else(|| panic!("kein Ergebnis von Chrome:\n{dom}"));
    let wert: Value = serde_json::from_str(&ergebnis.replace("&gt;", ">").replace("&lt;", "<"))
        .expect("Ergebnis-JSON");
    assert_eq!(wert["fehler"], serde_json::json!([]), "{wert}");
}

#[test]
fn lese_ordner_api_validierung_und_ui_verdrahtet() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let extra = home.join("extra-ref");
    fs::create_dir_all(&extra).expect("extra-ref");
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    // 1. read_dirs with access=none must be rejected with 400
    let (status_none, body_none) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd.to_string_lossy(),
            "prompt": "test",
            "access": "none",
            "read_dirs": [{ "path": extra.to_string_lossy(), "recursive": false }]
        }),
    );
    assert_eq!(status_none, 400);
    assert!(
        body_none["error"]
            .as_str()
            .unwrap_or("")
            .contains("read access"),
        "{body_none}"
    );

    // 2. read_dirs pointing to KALNOR_DATA or containing '..' must be rejected with 400
    let (status_data, _) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd.to_string_lossy(),
            "prompt": "test",
            "access": "read",
            "read_dirs": [{ "path": daten.to_string_lossy(), "recursive": true }]
        }),
    );
    assert_eq!(status_data, 400);

    let (status_dotdot, _) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd.to_string_lossy(),
            "prompt": "test",
            "access": "read",
            "read_dirs": [{ "path": format!("{}/../extra-ref", cwd.display()), "recursive": false }]
        }),
    );
    assert_eq!(status_dotdot, 400);

    server.stoppen();

    // 3. UI & i18n wiring
    let html = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/index.html"))
        .expect("read index.html");
    let js = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/app.js"))
        .expect("read app.js");
    let en = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/i18n/en.json"))
        .expect("read en.json");
    let de = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/i18n/de.json"))
        .expect("read de.json");
    for id in [
        r#"id="c-leseordner""#,
        r#"id="folge-leseordner""#,
        r#"id="o-rekursiv-wrap""#,
        r#"id="o-rekursiv""#,
        r#"data-f="leseordner""#,
    ] {
        assert!(html.contains(id), "missing {id} in index.html");
    }
    for needle in [
        "function oeffneLeseOrdnerDialog(",
        "function fuegeLeseOrdnerHinzu(",
        "function stufeKurzLabel(",
        "function parseLeseOrdnerEintrag(",
        "function syncFolgeLeseOrdnerAusVerlauf(",
        "function renderKontextSichtbar(",
        "body.read_dirs =",
        "leseOrdnerZeichnen(\"folge\")",
        "leseOrdnerGewaehlt: false",
    ] {
        assert!(js.contains(needle), "missing {needle} in app.js");
    }
    assert!(
        html.contains("id=\"d-kontext-sichtbar\""),
        "missing #d-kontext-sichtbar in index.html"
    );
    assert!(
        !js.contains("z.leseOrdner = [];\n    leseOrdnerZeichnen(\"folge\");"),
        "follow-up read_dirs must stay sticky across turns instead of clearing on submit"
    );
    for key in [
        "\"dialog.pick_read_dir\"",
        "\"dialog.include_subfolders\"",
        "\"composer.add_read_dir_title\"",
        "\"composer.add_read_dir_desc\"",
        "\"composer.read_dir_recursive\"",
        "\"composer.read_dir_top_only\"",
        "\"composer.read_dir_raised_access\"",
        "\"details.visible_context\"",
        "\"details.ctx_workspace\"",
        "\"details.ctx_read_dirs\"",
        "\"details.ctx_read_dirs_empty\"",
        "\"details.ctx_add_read_dir\"",
        "\"details.ctx_notes\"",
        "\"details.ctx_withheld\"",
        "\"details.ctx_attachments\"",
        "\"details.ctx_refs\"",
        "\"details.read_dir_one\"",
        "\"details.read_dirs_many\"",
        "\"details.read_dir_toggled_recursive\"",
        "\"details.read_dir_toggled_top\"",
    ] {
        assert!(en.contains(key), "missing {key} in en.json");
        assert!(de.contains(key), "missing {key} in de.json");
    }
}

#[test]
fn web_i18n_keine_deutschen_reste_im_englischen_ui() {
    let en_raw = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/i18n/en.json"))
        .expect("read en.json");
    let de_raw = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/i18n/de.json"))
        .expect("read de.json");
    let en: serde_json::Map<String, Value> = serde_json::from_str(&en_raw).expect("parse en.json");
    let de: serde_json::Map<String, Value> = serde_json::from_str(&de_raw).expect("parse de.json");
    assert_eq!(
        en.keys().collect::<std::collections::BTreeSet<_>>(),
        de.keys().collect::<std::collections::BTreeSet<_>>(),
        "en.json and de.json must have identical keys"
    );
    let verboten = [
        "Tsd.",
        "Mio.",
        "Mrd.",
        "Werkzeuge",
        "Notizen",
        "Entwurf",
        "kostenlos",
        "Startbereit",
        "Gefunden",
        "Monatsverlauf",
        "Kalnor-Protokoll",
        "Anfragen",
        "Allgemein",
        "berechnet",
        "gemeldet",
    ];
    for (k, v) in &en {
        let Some(text) = v.as_str() else { continue };
        for wort in verboten {
            assert!(
                !text.contains(wort),
                "en.json key {k} contains German UI term {wort:?}: {text:?}"
            );
        }
    }

    let js = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/app.js"))
        .expect("read app.js");
    for muster in [
        "Intl.NumberFormat(\"de-DE\"",
        "Intl.DateTimeFormat(\"de-DE\"",
        "toLocaleTimeString(\"de-DE\"",
        "toLocaleString(\"de-DE\"",
        "toLocaleDateString(\"de-DE\"",
    ] {
        assert!(
            !js.contains(muster),
            "app.js must not hardcode de-DE in {muster}"
        );
    }

    let html = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/index.html"))
        .expect("read index.html");
    for muster in [
        "data-label=\"Anfragen\"",
        "data-label=\"Berechnet\"",
        "data-label=\"Gemeldet\"",
        "data-label=\"Anteil (Kosten)\"",
        ">Auftrag",
    ] {
        assert!(
            !html.contains(muster),
            "index.html must not hardcode German UI label {muster}"
        );
    }

    let css = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/web/css/views.css"
    ))
    .expect("read views.css");
    assert!(
        css.contains(".w-filter {\n  width: 100%;\n  margin-bottom: 12px;\n}"),
        ".w-filter must leave space between search input and buttons"
    );
    assert!(
        css.contains(".k-maschinen-bereich {\n  margin-top: 24px;\n}"),
        ".k-maschinen-bereich must leave space above By Machine heading"
    );
    assert!(
        css.contains(".zone-details .d-aktionen {"),
        ".zone-details .d-aktionen layout rule missing"
    );
}

#[test]
fn chunked_body_limit_und_cross_process_geheimnis_schwaerzung_in_web() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpStream;

    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let secrets_dir = home.join(".config/kalnor/secrets");
    fs::create_dir_all(&secrets_dir).unwrap();
    let startup_secret = "customStartupNonPrefixedTok77";
    fs::write(
        secrets_dir.join("keys.env"),
        format!("CUSTOM_STARTUP_API_KEY={startup_secret}\n"),
    )
    .unwrap();

    // Simulate a previous `kalnor run` process that stored a custom non-prefixed secret
    // redacted in SQLite and unredacted in `roh-text/<run_id>.jsonl`.
    let run_id = RunId::parse("run_000000000000000000000000000000d9").unwrap();
    kalnor_security::registriere_geheimnis("CUSTOM_STARTUP_API_KEY", startup_secret);
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).unwrap();
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(&speicher, &run_id, "deepseek", None, None, &cwd);
    task_submitted_anhaengen(&speicher, &run_id, "Check token output", None);
    let live_secret = "customLiveSavedNonPrefixed88";
    ergebnis_ereignis(
        &speicher,
        &run_id,
        2,
        Payload::AssistantText(AssistentText {
            text: format!("```txt\nstartup={startup_secret}\nlive={live_secret}\n```"),
            partial: None,
        }),
    );
    drop(speicher);
    assert!(
        fs::read_to_string(daten.join("roh-text").join(format!("{run_id}.jsonl")))
            .unwrap()
            .contains(startup_secret)
    );

    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_OHNE_EXTERN_IMPORT", "1")],
    );
    let cookie = anmelden(&server);

    // Save a second custom secret dynamically via Web UI settings API (`POST /api/settings/secrets`).
    let (st_sec, _) = post_status(
        &server,
        &cookie,
        "/api/settings/secrets",
        serde_json::json!({
            "file": "mcp",
            "name": "DYNAMIC_MCP_SECRET",
            "value": live_secret
        }),
    );
    assert_eq!(st_sec, 200);

    // All display & code-block download endpoints in the separate `kalnor web` process
    // must redact BOTH the startup secret and the dynamically saved secret!
    for pfad in [
        format!("/api/runs/{run_id}"),
        format!("/api/runs/{run_id}/answer"),
        format!("/api/runs/{run_id}/answer/blocks/2/0"),
    ] {
        let r = get_cookie(&server, &cookie, &pfad);
        assert_eq!(r.status().as_u16(), 200, "{pfad}");
        let body = koerper(r);
        assert!(
            !body.contains(startup_secret),
            "{pfad} leaked startup secret: {body}"
        );
        assert!(
            !body.contains(live_secret),
            "{pfad} leaked dynamic secret: {body}"
        );
        assert!(
            body.contains("[geschwärzt:"),
            "{pfad} missing redaction marker: {body}"
        );
    }

    // P3-1: `Transfer-Encoding: chunked` request exceeding 64 KiB without `Content-Length`
    // must be rejected with HTTP 413 Payload Too Large.
    let chunk_payload = format!("{{\"prompt\":\"{}\"}}", "a".repeat(70 * 1024));
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    let req_head = format!(
        "POST /api/runs HTTP/1.1\r\n\
         Host: kalnor.localhost:{port}\r\n\
         Origin: http://kalnor.localhost:{port}\r\n\
         Cookie: {cookie}\r\n\
         X-Kalnor: 1\r\n\
         Content-Type: application/json\r\n\
         Transfer-Encoding: chunked\r\n\
         Connection: close\r\n\r\n\
         {len:x}\r\n",
        port = server.port,
        len = chunk_payload.len(),
    );
    let _ = stream.write_all(req_head.as_bytes());
    let _ = stream.write_all(chunk_payload.as_bytes());
    let _ = stream.write_all(b"\r\n0\r\n\r\n");
    let mut raw_resp = String::new();
    let _ = stream.read_to_string(&mut raw_resp);
    assert!(
        raw_resp.starts_with("HTTP/1.1 413 "),
        "expected 413 Payload Too Large for >64 KiB chunked request, got: {}",
        raw_resp.lines().next().unwrap_or_default()
    );

    server.stoppen();
}

#[test]
fn fast_submit_handoff_i18n_und_start_polling_konsistent() {
    let js = include_str!("../src/web/app.js");
    let en: Value = serde_json::from_str(include_str!("../src/web/i18n/en.json")).unwrap();
    let de: Value = serde_json::from_str(include_str!("../src/web/i18n/de.json")).unwrap();

    assert!(js.contains("const TAKT_STARTEND = 400;"));
    assert!(js.contains("const TAKT_LAUFEND = 2000;"));
    assert!(js.contains("function detailStartetGerade()"));
    assert!(js.contains("function ladeKetteSofort()"));
    assert!(js.contains("D.optimistischStart"));
    assert!(
        !js.contains("\"Angenommen · \""),
        "hardcoded German pending label must use i18n"
    );
    assert_eq!(en["composer.accepted_starting"], "Starting · ");
    assert_eq!(de["composer.accepted_starting"], "Startet · ");
    assert!(js.contains("letzt.state === \"queued\" || letzt.state === \"starting\""));
}

#[test]
fn terminal_kopier_tastenkuerzel_und_copy_event_in_node() {
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test fuer terminal.js uebersprungen");
        return;
    }
    let terminal_pfad = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/web/terminal.js")
        .display()
        .to_string();
    let skript = format!(
        r#"const assert = require("assert");
const fs = require("fs");
const vm = require("vm");
const quelle = fs.readFileSync({terminal_pfad:?}, "utf8").replace(/\bexport\s+/g, "");
const kopiert = [];
const sandbox = {{
  TextEncoder,
  console,
  setTimeout,
  clearTimeout,
  navigator: {{ clipboard: {{ writeText: async (t) => {{ kopiert.push(t); }} }} }},
  document: {{ execCommand: () => false }},
  window: {{ KalnorI18n: {{ t: (k) => k === "apply.conflict_branch_copied" ? "Copied" : k }} }},
}};
vm.runInNewContext(quelle + "\nglobalThis.api = {{ terminalTastenkuerzel, kopieEreignisBehandeln, schliessen }};", sandbox);
const {{ terminalTastenkuerzel, kopieEreignisBehandeln, schliessen }} = sandbox.api;
const status = {{ textContent: "Connected" }};
let auswahl = "echo hallo";
let geloescht = 0;
const term = {{
  hasSelection: () => auswahl.length > 0,
  getSelection: () => auswahl,
  clearSelection: () => {{ geloescht += 1; auswahl = ""; }},
}};
const taste = (props) => {{
  const ev = Object.assign({{ type: "keydown", ctrlKey: false, shiftKey: false, altKey: false, metaKey: false, prevented: false }}, props);
  ev.preventDefault = () => {{ ev.prevented = true; }};
  return ev;
}};
(async () => {{
  // Ctrl+Shift+C mit Auswahl: kopiert, verhindert Default, behaelt Auswahl, gibt false zurueck.
  let e = taste({{ ctrlKey: true, shiftKey: true, key: "C" }});
  assert.equal(terminalTastenkuerzel(e, term, status), false);
  assert.equal(e.prevented, true);
  await Promise.resolve();
  assert.equal(kopiert.at(-1), "echo hallo");
  assert.equal(geloescht, 0);
  assert.equal(status.textContent, "Copied");

  // Ctrl+Shift+C ohne Auswahl: gibt trotzdem false zurueck (kein SIGINT).
  auswahl = "";
  e = taste({{ ctrlKey: true, shiftKey: true, key: "C" }});
  assert.equal(terminalTastenkuerzel(e, term, status), false);
  assert.equal(e.prevented, true);

  // Ctrl+C ohne Auswahl: gibt true zurueck (SIGINT geht an die Shell).
  e = taste({{ ctrlKey: true, key: "c" }});
  assert.equal(terminalTastenkuerzel(e, term, status), true);
  assert.equal(e.prevented, false);

  // Ctrl+C mit Auswahl: kopiert, loescht Auswahl, gibt false zurueck.
  auswahl = "zeile 2";
  e = taste({{ ctrlKey: true, key: "c" }});
  assert.equal(terminalTastenkuerzel(e, term, status), false);
  assert.equal(e.prevented, true);
  await Promise.resolve();
  assert.equal(kopiert.at(-1), "zeile 2");
  assert.equal(geloescht, 1);

  // Zweites Ctrl+C danach geht wieder als SIGINT durch.
  e = taste({{ ctrlKey: true, key: "c" }});
  assert.equal(terminalTastenkuerzel(e, term, status), true);

  // Ctrl+Insert mit Auswahl: kopiert und gibt false zurueck.
  auswahl = "insert-text";
  e = taste({{ ctrlKey: true, key: "Insert" }});
  assert.equal(terminalTastenkuerzel(e, term, status), false);
  assert.equal(e.prevented, true);
  await Promise.resolve();
  assert.equal(kopiert.at(-1), "insert-text");

  // Ctrl+Shift+V: gibt false zurueck, OHNE preventDefault (natives Paste laeuft).
  e = taste({{ ctrlKey: true, shiftKey: true, key: "V" }});
  assert.equal(terminalTastenkuerzel(e, term, status), false);
  assert.equal(e.prevented, false);

  // Natives copy-Ereignis schreibt Auswahl nach clipboardData.
  auswahl = "native-copy";
  let gesetzterText = "";
  let kopiePrevented = false;
  kopieEreignisBehandeln({{
    clipboardData: {{ setData: (typ, wert) => {{ assert.equal(typ, "text/plain"); gesetzterText = wert; }} }},
    preventDefault: () => {{ kopiePrevented = true; }},
  }}, term);
  assert.equal(gesetzterText, "native-copy");
  assert.equal(kopiePrevented, true);

  schliessen();
}})().catch((f) => {{ console.error(f); process.exit(1); }});
"#
    );
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("terminal_copy.js");
    fs::write(&datei, skript).expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "terminal.js Kopiertest fehlgeschlagen:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

#[test]
fn verwaister_lauf_laesst_sich_aufloesen_und_gespraech_fortsetzen() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let turn1 = RunId::parse("run_11111111111111111111111111111111").expect("turn1");
    let turn2 = RunId::parse("run_22222222222222222222222222222222").expect("turn2");
    let args_log = home.join("followup-args.txt");
    let recorder = home.join("record-start.sh");
    fs::write(
        &recorder,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\necho 'run: run_33333333333333333333333333333333' >&2\ncat > /dev/null\n",
            args_log.display()
        ),
    )
    .expect("recorder");
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = fs::metadata(&recorder).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&recorder, perms).expect("chmod");
    }
    {
        let speicher = ledger_direkt(&daten);
        speicher.anlegen(&turn1).expect("anlegen turn1");
        speicher
            .anhaengen(
                &turn1,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-27T01:00:00.000Z".to_owned(),
                    actor_id: "web".to_owned(),
                    payload: Payload::TaskSubmitted(
                        kalnor_protocol::ereignis::AuftragEingereicht {
                            prompt: "Erste Frage".to_owned(),
                            parent_run_id: None,
                            access: None,
                        },
                    ),
                },
            )
            .expect("task turn1");
        speicher
            .anhaengen(
                &turn1,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-27T01:00:01.000Z".to_owned(),
                    actor_id: "runner".to_owned(),
                    payload: Payload::RunStarted(LaufGestartet {
                        server: None,
                        server_kind: None,
                        mcp: None,
                        mcp_write: None,
                        allow_risk: None,
                        skills: None,
                        reasoning: None,
                        backend: "claude".to_owned(),
                        session_id: Wert::Bekannt("sess-1".to_owned()),
                        model: Wert::Bekannt("claude-haiku-5-5".to_owned()),
                        cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                        workcopy_id: None,
                        effort: None,
                    }),
                },
            )
            .expect("start turn1");
        speicher
            .anhaengen(
                &turn1,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-27T01:00:02.000Z".to_owned(),
                    actor_id: "runner".to_owned(),
                    payload: Payload::AssistantText(kalnor_protocol::ereignis::AssistentText {
                        text: "Erste Antwort".to_owned(),
                        partial: Some(false),
                    }),
                },
            )
            .expect("text turn1");
        lauf_in_zustand(&speicher, &turn1, "succeeded");

        speicher.anlegen(&turn2).expect("anlegen turn2");
        speicher
            .anhaengen(
                &turn2,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-27T01:20:00.000Z".to_owned(),
                    actor_id: "web".to_owned(),
                    payload: Payload::TaskSubmitted(
                        kalnor_protocol::ereignis::AuftragEingereicht {
                            prompt: "Zweite Frage".to_owned(),
                            parent_run_id: Some(turn1.as_str().to_owned()),
                            access: None,
                        },
                    ),
                },
            )
            .expect("task turn2");
        speicher
            .anhaengen(
                &turn2,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-27T01:20:01.000Z".to_owned(),
                    actor_id: "runner".to_owned(),
                    payload: Payload::RunStarted(LaufGestartet {
                        server: None,
                        server_kind: None,
                        mcp: None,
                        mcp_write: None,
                        allow_risk: None,
                        skills: None,
                        reasoning: None,
                        backend: "claude".to_owned(),
                        session_id: Wert::Bekannt("sess-2-broken".to_owned()),
                        model: Wert::Bekannt("claude-haiku-5-5".to_owned()),
                        cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                        workcopy_id: None,
                        effort: None,
                    }),
                },
            )
            .expect("start turn2");
        speicher
            .anhaengen(
                &turn2,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-29T21:21:48.000Z".to_owned(),
                    actor_id: "recover".to_owned(),
                    payload: Payload::RunFinished(kalnor_protocol::ereignis::LaufBeendet {
                        status: kalnor_protocol::ereignis::LaufEndStatus::Orphaned,
                        exit_code: None,
                        signal: None,
                        detail: Wert::Unbekannt,
                        failure: None,
                        reported_cost_micro_usd: None,
                    }),
                },
            )
            .expect("orphaned turn2");
        lauf_in_zustand(&speicher, &turn2, "unknown");
        // In Produktion gibt `recover` die Lease frei, sobald der Lauf auf `unknown` steht.
        let lease_info = speicher.zustand(&turn2).expect("zustand turn2");
        speicher
            .lease_abgeben(&turn2, "web-test", lease_info.epoche)
            .expect("lease abgeben");
    }

    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_WEB_TEST_START_BIN",
            recorder.to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    let vor = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", turn2.as_str()),
    ));
    assert_eq!(vor["state"], "unknown");
    assert_eq!(vor["resumable"], false);

    // Ungueltiger Zielzustand -> 400
    let (st_bad, _) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{}/resolve", turn2.as_str()),
        serde_json::json!({"state": "succeeded", "reason": "nope"}),
    );
    assert_eq!(st_bad, 400);

    // Gueltige Aufloesung -> 200
    let (st_ok, resolved) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{}/resolve", turn2.as_str()),
        serde_json::json!({"state": "cancelled-by-operator", "reason": "test resolve"}),
    );
    assert_eq!(st_ok, 200);
    assert_eq!(resolved["state"], "cancelled-by-operator");

    // Zweites Aufloesen -> 409
    let (st_dup, _) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{}/resolve", turn2.as_str()),
        serde_json::json!({"state": "tombstoned", "reason": "again"}),
    );
    assert_eq!(st_dup, 409);

    let nach = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", turn2.as_str()),
    ));
    assert_eq!(nach["state"], "cancelled-by-operator");
    assert_eq!(nach["resumable"], true);

    // Fortsetzung nach Aufloesung nutzt Kontext-Bruecke (--prompt-stdin, kein --resume).
    let (st_fu, fu) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{}/follow-up", turn2.as_str()),
        serde_json::json!({"prompt": "Und wie geht es weiter?"}),
    );
    assert_eq!(st_fu, 202, "{fu}");
    let args = fs::read_to_string(&args_log).expect("args_log");
    assert!(args.lines().any(|z| z == "--prompt-stdin"), "{args}");
    assert!(!args.lines().any(|z| z == "--resume"), "{args}");

    // UI aktualisiert den Laufzustand direkt ohne Reload und verhindert Klick-Ueberlagerung.
    let app_js = include_str!("../src/web/app.js");
    let fn_start = app_js
        .find("async function folgeAufloesen()")
        .expect("folgeAufloesen");
    let fn_slice = &app_js[fn_start..(fn_start + 1200).min(app_js.len())];
    assert!(
        fn_slice.contains("r.fertig = false"),
        "folgeAufloesen muss r.fertig zuruecksetzen"
    );
    assert!(
        fn_slice.contains("baueAnsicht();"),
        "folgeAufloesen muss baueAnsicht() direkt aufrufen"
    );
    let views_css = include_str!("../src/web/css/views.css");
    let grund_start = views_css
        .find(".folge-grundzeile {")
        .expect(".folge-grundzeile");
    let grund_end = views_css[grund_start..].find('}').expect("ende");
    let grund_block = &views_css[grund_start..grund_start + grund_end];
    assert!(
        grund_block.contains("z-index: 5;"),
        ".folge-grundzeile muss ueber .saison-steuerung liegen: {grund_block}"
    );
    let t_start = views_css
        .find(".t-leiste .feld-info {")
        .expect(".t-leiste .feld-info");
    let t_end = views_css[t_start..].find('}').expect("ende");
    let t_block = &views_css[t_start..t_start + t_end];
    assert!(
        t_block.contains("white-space: nowrap;"),
        ".t-leiste .feld-info darf nicht mitten im Wort umbrechen: {t_block}"
    );

    server.stoppen();
}
