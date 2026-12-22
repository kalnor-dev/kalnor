#![cfg(target_os = "linux")]

//! Verwaltete llama.cpp-Server (R22L) mit dem Test-Ersatz `fakellama` in der echten
//! bwrap-Huelle und cgroup: Lebenszyklus, Autostart, Leerlauf-Stopp, `--replace`,
//! recover nach Kill, Sandbox-Sicht, bench, suggest. Live-Tests gegen das echte
//! `/usr/bin/llama-server` laufen nur, wenn es (und das Modell) vorhanden ist.

mod gemeinsam;
mod portvergabe;

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use portvergabe::freier_port;
use serde_json::Value;

const FAKE: &str = env!("CARGO_BIN_EXE_fakellama");

struct Umfeld {
    _t: tempfile::TempDir,
    daten: PathBuf,
    konfig: PathBuf,
    modell: PathBuf,
    ollama: PathBuf,
}

/// `None`, wenn bwrap oder cgroup-v2-Delegation fehlen.
fn umfeld() -> Option<Umfeld> {
    if !Path::new("/usr/bin/bwrap").exists() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return None;
    }
    let cg = fs::read_to_string("/proc/self/cgroup").ok()?;
    let eigene = cg.lines().find_map(|z| z.strip_prefix("0::"))?;
    let probe = Path::new("/sys/fs/cgroup")
        .join(eigene.trim_start_matches('/'))
        .join("kalnor");
    if fs::create_dir_all(&probe).is_err() {
        eprintln!("cgroup nicht beschreibbar, Test uebersprungen");
        return None;
    }
    let t = tempfile::tempdir().unwrap();
    let w = fs::canonicalize(t.path()).unwrap();
    let daten = w.join("daten");
    let konfig = w.join("konfig");
    let ollama = w.join("ollama");
    for d in [&daten, &konfig] {
        fs::create_dir_all(d).unwrap();
        fs::set_permissions(
            d,
            <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .unwrap();
    }
    let modell = w.join("modell.gguf");
    fs::write(&modell, b"GGUF-test").unwrap();
    // Ollama-Manifest fuer ollama:fake:1
    let hex = "ab".repeat(32);
    let mdir = ollama.join("manifests/registry.ollama.ai/library/fake");
    fs::create_dir_all(&mdir).unwrap();
    fs::create_dir_all(ollama.join("blobs")).unwrap();
    fs::write(
        ollama.join("blobs").join(format!("sha256-{hex}")),
        b"GGUF-blob",
    )
    .unwrap();
    fs::write(
        mdir.join("1"),
        format!(r#"{{"layers":[{{"mediaType":"application/vnd.ollama.image.model","digest":"sha256:{hex}","size":9}}]}}"#),
    )
    .unwrap();
    Some(Umfeld {
        _t: t,
        daten,
        konfig,
        modell,
        ollama,
    })
}

impl Umfeld {
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = gemeinsam::kalnor_befehl();
        c.args(args)
            .env("KALNOR_DATA", &self.daten)
            .env("KALNOR_CONFIG", &self.konfig)
            .env("KALNOR_LLAMA_SERVER", FAKE)
            .env("KALNOR_LLAMA_IDLE_EINHEIT_S", "1")
            // tmpfs kennt kein Reflink: die Tests kopieren statt zu klonen.
            .env("KALNOR_LLAMA_TEST_KLON", "kopie")
            .env("OLLAMA_MODELS", &self.ollama)
            .env("ANTHROPIC_API_KEY", "geheim-schluessel")
            .env("DEEPSEEK_API_KEY", "geheim-schluessel-2")
            // Keine echten Server auf dem Rechner einlesen (Startliste, Erkennung).
            .env("KALNOR_LOCAL_ERKENNUNG", "none")
            .env_remove("KALNOR_LOCAL_BASE_URL");
        c
    }

    fn lauf(&self, args: &[&str]) -> Output {
        self.cmd(args).output().expect("kalnor")
    }

    fn config(&self, eintraege: &[(&str, u16, &str)]) {
        let server: Vec<String> = eintraege
            .iter()
            .map(|(name, port, managed)| {
                format!(
                    r#"{{"name":"{name}","kind":"llamacpp","base_url":"http://127.0.0.1:{port}/v1","managed":{managed}}}"#
                )
            })
            .collect();
        fs::write(
            self.konfig.join("local-servers.json"),
            format!(r#"{{"version":1,"servers":[{}]}}"#, server.join(",")),
        )
        .unwrap();
    }

    fn managed(&self, extra: &str) -> String {
        format!(
            r#"{{"model":"{}","ctx":4096{extra}}}"#,
            self.modell.display()
        )
    }

    fn pid_datei(&self, name: &str) -> PathBuf {
        self.daten.join("local-managed").join(format!("{name}.pid"))
    }
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn http(port: u16, methode: &str, pfad: &str, koerper: &str) -> Option<(u16, String)> {
    let mut s =
        TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    write!(
        s,
        "{methode} {pfad} HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{koerper}",
        koerper.len()
    )
    .ok()?;
    let mut roh = String::new();
    s.read_to_string(&mut roh).ok()?;
    let status = roh.split_whitespace().nth(1)?.parse().ok()?;
    Some((
        status,
        roh.split("\r\n\r\n").nth(1).unwrap_or("").to_owned(),
    ))
}

fn lebt(port: u16) -> bool {
    http(port, "GET", "/health", "").is_some_and(|(s, _)| s == 200)
}

fn warte(frist: Duration, mut bedingung: impl FnMut() -> bool) -> bool {
    let ende = Instant::now() + frist;
    while Instant::now() < ende {
        if bedingung() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Raeumt beim Verlassen jeden verwalteten Server des Umfelds ab.
struct Aufraeumer<'a>(&'a Umfeld, Vec<&'static str>);
impl Drop for Aufraeumer<'_> {
    fn drop(&mut self) {
        for n in &self.1 {
            let _ = self.0.lauf(&["local", "stop", n]);
        }
    }
}

#[test]
fn lebenszyklus_start_status_stop() {
    let Some(u) = umfeld() else { return };
    let port = freier_port();
    u.config(&[("llama", port, &u.managed(""))]);
    let _a = Aufraeumer(&u, vec!["llama"]);
    let o = u.lauf(&["local", "status", "llama"]);
    assert!(text(&o).contains("gestoppt"), "{}", text(&o));
    let o = u.lauf(&["local", "start", "llama"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(lebt(port));
    assert!(u.pid_datei("llama").is_file());
    let o = u.lauf(&["local", "status", "llama", "--json"]);
    let j: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["servers"][0]["state"], "bereit");
    // zweiter Start: laeuft bereits
    assert!(text(&u.lauf(&["local", "start", "llama"])).contains("läuft bereits"));
    // Kommandozeile ist die der Spec
    let (_, sicht) = http(port, "GET", "/_sicht", "").unwrap();
    let sicht: Value = serde_json::from_str(&sicht).unwrap();
    let args: Vec<&str> = sicht["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    for erwartet in ["--jinja", "--host", "127.0.0.1", "-c", "4096", "-np", "1"] {
        assert!(args.contains(&erwartet), "{erwartet} fehlt in {args:?}");
    }
    let o = u.lauf(&["local", "stop", "llama"]);
    assert!(text(&o).contains("angehalten"), "{}", text(&o));
    assert!(warte(Duration::from_secs(5), || !lebt(port)));
    assert!(!u.pid_datei("llama").exists());
    assert!(text(&u.lauf(&["local", "stop", "llama"])).contains("läuft nicht"));
}

#[test]
fn sandbox_sieht_weder_home_noch_daten_noch_schluessel() {
    let Some(u) = umfeld() else { return };
    let port = freier_port();
    // Modell ueber das Ollama-Manifest aufloesen (Pfad im blobs-Ordner).
    u.config(&[("llama", port, r#"{"model":"ollama:fake:1","ctx":2048}"#)]);
    let _a = Aufraeumer(&u, vec!["llama"]);
    let o = u.lauf(&["local", "start", "llama"]);
    assert!(o.status.success(), "{}", text(&o));
    let (_, s) = http(port, "GET", "/_sicht", "").unwrap();
    let s: Value = serde_json::from_str(&s).unwrap();
    let env: Vec<String> = s["env"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p[0].as_str().unwrap().to_owned())
        .collect();
    for verboten in [
        "ANTHROPIC_API_KEY",
        "DEEPSEEK_API_KEY",
        "KALNOR_DATA",
        "KALNOR_CONFIG",
        "OLLAMA_MODELS",
    ] {
        assert!(
            !env.iter().any(|n| n == verboten),
            "{verboten} in der Huelle: {env:?}"
        );
    }
    assert!(!s.to_string().contains("geheim-schluessel"));
    assert_eq!(s["home"], "/home/llama");
    assert_eq!(
        s["home_inhalt"].as_array().unwrap().len(),
        0,
        "HOME muss leer sein"
    );
    // Das echte Home des Aufrufers ist nicht eingeblendet (nur der Pfad des Test-Binarys).
    let echtes_home = std::env::var("HOME").unwrap();
    for unter in [".ssh", ".config", ".local", ".claude", ".gnupg"] {
        let (_, e) = http(
            port,
            "GET",
            &format!("/_existiert?p={echtes_home}/{unter}"),
            "",
        )
        .unwrap();
        assert!(e.contains("false"), "{echtes_home}/{unter} sichtbar: {e}");
    }
    assert_eq!(s["modell_lesbar"], true);
    assert_eq!(s["modell_schreibbar"], false);
    assert_eq!(s["schreiben_usr"], false);
    // Datenordner und Konfiguration sind nicht sichtbar; vom Datenordner existiert hoechstens
    // der Pfad bis zum gebundenen Klon des Modells (Klone liegen im Datenordner).
    fs::write(u.daten.join("ledger.sqlite"), "LEDGER").unwrap();
    let pfade = [
        u.daten.join("ledger.sqlite"),
        u.daten.join("local-managed/llama.pid"),
        u.daten.join("local-managed/llama.log"),
        u.konfig.clone(),
        u.konfig.join("local-servers.json"),
    ];
    for pfad in &pfade {
        let (_, e) = http(
            port,
            "GET",
            &format!("/_existiert?p={}", pfad.display()),
            "",
        )
        .unwrap();
        assert!(e.contains("false"), "{} sichtbar: {e}", pfad.display());
    }
}

#[test]
fn autostart_beim_lauf_und_leerlauf_stopp() {
    let Some(u) = umfeld() else { return };
    let port = freier_port();
    // idle_stop_min 3 mit Einheit 1 s => 3 s Leerlauf.
    u.config(&[("llama", port, &u.managed(r#","idle_stop_min":3"#))]);
    let _a = Aufraeumer(&u, vec!["llama"]);
    // `run` mit gestopptem Server startet ihn selbst und meldet das; der Lauf selbst
    // scheitert hier am Fake (keine Werkzeugschleife), das Starten zaehlt.
    let cwd = tempfile::tempdir().unwrap();
    let o = u.lauf(&[
        "run",
        "--backend",
        "local",
        "--model",
        "llama:fake",
        "--cwd",
        cwd.path().to_str().unwrap(),
        "--timeout",
        "20",
        "--",
        "sag hallo",
    ]);
    let t = text(&o);
    assert!(
        t.contains("wird gestartet") && t.contains("bereit nach"),
        "{t}"
    );
    // Leerlauf: nach wenigen Sekunden haelt die Aufsicht den Server an.
    assert!(
        warte(Duration::from_secs(25), || !lebt(port)
            && !u.pid_datei("llama").exists()),
        "Server wurde nicht angehalten"
    );
    // Neuer Start, dann Anfrage waehrend der Verarbeitung haelt ihn wach.
    assert!(u.lauf(&["local", "start", "llama"]).status.success());
    let langsam = std::thread::spawn(move || {
        http(
            port,
            "POST",
            "/v1/chat/completions",
            r#"{"messages":[{"role":"user","content":"SLOW"}],"max_tokens":8}"#,
        )
    });
    std::thread::sleep(Duration::from_secs(1));
    let r = langsam.join().unwrap();
    assert!(r.is_some_and(|(s, _)| s == 200));
}

/// Scheitert der Autostart im Lauf, bleibt das CLI-Verhalten: Exit 2, Kategorie-Marke vor dem
/// Volltext auf stderr (Kettenschritte lesen sie), und der Lauf steht mit `status: failed` im
/// Ledger; die Lauf-ID kommt vor dem Autostart.
#[test]
fn autostart_fehler_im_lauf_behaelt_exit_2_marke_und_meldet_den_lauf() {
    let Some(u) = umfeld() else { return };
    let port = freier_port();
    let fehlt = u.modell.with_file_name("fehlt.gguf");
    u.config(&[(
        "llama",
        port,
        &format!(r#"{{"model":"{}","ctx":4096}}"#, fehlt.display()),
    )]);
    let _a = Aufraeumer(&u, vec!["llama"]);
    let cwd = tempfile::tempdir().unwrap();
    let o = u.lauf(&[
        "run",
        "--backend",
        "local",
        "--model",
        "llama:fake",
        "--cwd",
        cwd.path().to_str().unwrap(),
        "--timeout",
        "20",
        "--",
        "sag hallo",
    ]);
    let t = String::from_utf8_lossy(&o.stderr).into_owned();
    assert_eq!(o.status.code(), Some(2), "{t}");
    let zeilen: Vec<&str> = t.lines().collect();
    let pos = |muster: &str| zeilen.iter().position(|z| z.starts_with(muster));
    let (lauf, gestartet, marke, status) = (
        pos("run: run_"),
        pos("local: verwalteter Server llama ist gestoppt"),
        pos("kalnor-llama-kategorie: model_unreadable"),
        pos("status: failed"),
    );
    assert!(
        lauf < gestartet && gestartet < marke && marke < status,
        "{t}"
    );
    // Volltext der Diagnose bleibt auf stderr (CLI), nach der Marke.
    assert!(t.contains("fehlt.gguf"), "{t}");
    assert!(!lebt(port) && !u.pid_datei("llama").exists());
}

#[test]
fn ein_server_je_gpu_und_replace() {
    let Some(u) = umfeld() else { return };
    let (p1, p2) = (freier_port(), freier_port());
    u.config(&[("a", p1, &u.managed("")), ("b", p2, &u.managed(""))]);
    let _a = Aufraeumer(&u, vec!["a", "b"]);
    assert!(u.lauf(&["local", "start", "a"]).status.success());
    let o = u.lauf(&["local", "start", "b"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("--replace"), "{}", text(&o));
    assert!(!lebt(p2) && lebt(p1));
    let o = u.lauf(&["local", "start", "b", "--replace"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(lebt(p2));
    assert!(
        warte(Duration::from_secs(5), || !lebt(p1)),
        "a muss angehalten sein"
    );
}

#[test]
fn recover_raeumt_nach_kill_der_aufsicht_ab() {
    let Some(u) = umfeld() else { return };
    let port = freier_port();
    u.config(&[("llama", port, &u.managed(""))]);
    let _a = Aufraeumer(&u, vec!["llama"]);
    assert!(u.lauf(&["local", "start", "llama"]).status.success());
    let pid_text = fs::read_to_string(u.pid_datei("llama")).unwrap();
    let supervisor: u32 = pid_text
        .lines()
        .nth(2)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let k = Command::new("kill")
        .args(["-9", &supervisor.to_string()])
        .status()
        .unwrap();
    assert!(k.success());
    // Ohne Aufsicht gilt der Zustand als verwaist; die Huelle (`--die-with-parent`) nimmt
    // den Server mit, die cgroup und die PID-Datei bleiben fuer `recover` stehen.
    assert!(warte(Duration::from_secs(3), || text(
        &u.lauf(&["local", "status", "llama"])
    )
    .contains("verwaist")));
    assert!(
        warte(Duration::from_secs(5), || !lebt(port)),
        "Server muss ohne Aufsicht enden"
    );
    let o = u.lauf(&["recover"]);
    assert!(text(&o).contains("llama llama aufgeräumt"), "{}", text(&o));
    assert!(warte(Duration::from_secs(5), || !lebt(port)));
    assert!(!u.pid_datei("llama").exists());
}

// ---------- Steuerzeichen in Fremdtext (E10-Nachzug) ----------

/// Fremdtext mit CSI, OSC 52 mit BEL, C1-CSI, Bidi-Override, DEL, Zeilenumbruch und
/// einer vorgetaeuschten Zeile.
const BOESE: &str = "m\u{1b}[2J\u{1b}]52;c;ZXZpbA==\u{7}\u{9b}31m\u{202e}\u{7f}\nlocal  fake  http://x  erreichbar\r";

/// Schlichtes Umfeld ohne bwrap und cgroup: Datenordner und Konfigurationsordner.
fn schlicht() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let w = fs::canonicalize(t.path()).unwrap();
    let (daten, konfig) = (w.join("daten"), w.join("konfig"));
    fs::create_dir_all(&daten).unwrap();
    fs::create_dir_all(&konfig).unwrap();
    for d in [&daten, &konfig] {
        fs::set_permissions(
            d,
            <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .unwrap();
    }
    (t, daten, konfig)
}

fn kalnor_schlicht(daten: &Path, konfig: &Path, args: &[&str]) -> Output {
    gemeinsam::kalnor_befehl()
        .args(args)
        .env("KALNOR_DATA", daten)
        .env("KALNOR_CONFIG", konfig)
        .env("KALNOR_NVIDIA_SMI", "/nicht/da")
        .env_remove("KALNOR_LOCAL_BASE_URL")
        .output()
        .expect("kalnor")
}

/// Loopback-Server, der auf `GET` die Modell-ID `BOESE` meldet und jede andere Anfrage
/// mit `HTTP 500` und `BOESE` im Koerper beantwortet.
fn boeser_server() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            // Kopf und Koerper vollstaendig lesen, sonst setzt das Schliessen die Verbindung zurueck.
            let mut roh = Vec::new();
            let mut puffer = [0u8; 8192];
            while let Ok(n) = s.read(&mut puffer) {
                roh.extend_from_slice(&puffer[..n]);
                let text = String::from_utf8_lossy(&roh).into_owned();
                let Some((kopf, rest)) = text.split_once("\r\n\r\n") else {
                    if n == 0 {
                        break;
                    }
                    continue;
                };
                let laenge = kopf
                    .lines()
                    .find_map(|z| {
                        z.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|w| w.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if rest.len() >= laenge || n == 0 {
                    break;
                }
            }
            let anfrage = String::from_utf8_lossy(&roh).into_owned();
            let (status, koerper) = if anfrage.starts_with("GET /v1/models") {
                (
                    "200 OK",
                    serde_json::json!({"data": [{"id": BOESE}]}).to_string(),
                )
            } else if anfrage.starts_with("POST") {
                ("500 Internal Server Error", BOESE.to_owned())
            } else {
                ("404 Not Found", "{}".to_owned())
            };
            let _ = write!(
                s,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{koerper}",
                koerper.len()
            );
        }
    });
    port
}

fn pruefe_sauber(text: &str, erlaubte_anfaenge: &[&str]) {
    assert!(
        !text
            .chars()
            .any(|c| c != '\n' && (c.is_control() || c == '\u{202e}')),
        "Steuerzeichen: {text:?}"
    );
    for zeile in text.lines() {
        assert!(
            erlaubte_anfaenge.iter().any(|k| zeile.starts_with(k)),
            "vorgetaeuschte Zeile {zeile:?} in {text:?}"
        );
    }
}

#[test]
fn local_list_filtert_vom_server_gemeldete_modell_ids() {
    let (_t, daten, konfig) = schlicht();
    let port = boeser_server();
    fs::write(
        konfig.join("local-servers.json"),
        format!(
            r#"{{"version":1,"servers":[{{"name":"evil","kind":"openai","base_url":"http://127.0.0.1:{port}/v1"}}]}}"#
        ),
    )
    .unwrap();
    let o = kalnor_schlicht(&daten, &konfig, &["local", "list"]);
    assert!(o.status.success(), "{}", text(&o));
    let ausgabe = String::from_utf8(o.stdout).unwrap();
    assert!(ausgabe.contains("evil:m"), "{ausgabe:?}");
    pruefe_sauber(&ausgabe, &["evil  ", "  evil:"]);
    // `--json`: maschinenlesbar, aber ohne Steuerzeichen auf dem Terminal; gleicher Inhalt.
    let o = kalnor_schlicht(&daten, &konfig, &["local", "list", "--json"]);
    assert!(o.status.success(), "{}", text(&o));
    let roh = String::from_utf8(o.stdout).unwrap();
    assert!(
        !roh.trim_end()
            .chars()
            .any(|c| c.is_control() || c == '\u{202e}'),
        "{roh:?}"
    );
    let wert: Value = serde_json::from_str(&roh).unwrap();
    assert_eq!(wert["servers"][0]["models"][0]["id"], BOESE);
}

#[test]
fn local_bench_filtert_serverfehler_im_text() {
    let (_t, daten, konfig) = schlicht();
    let port = boeser_server();
    fs::write(
        konfig.join("local-servers.json"),
        format!(
            r#"{{"version":1,"servers":[{{"name":"evil","kind":"openai","base_url":"http://127.0.0.1:{port}/v1"}}]}}"#
        ),
    )
    .unwrap();
    let o = kalnor_schlicht(
        &daten,
        &konfig,
        &[
            "local",
            "bench",
            "--servers",
            "evil",
            "--model",
            "m",
            "--runs",
            "1",
            "--prompt-tokens",
            "1",
            "--gen-tokens",
            "1",
        ],
    );
    // Ohne gueltige Messung endet `bench` mit Exit 1, die Tabelle steht trotzdem auf stdout.
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let ausgabe = String::from_utf8(o.stdout).unwrap();
    assert!(ausgabe.contains("HTTP 500"), "{ausgabe:?}");
    pruefe_sauber(&ausgabe, &["Hardware: ", "Server ", "evil ", "    "]);
}

#[test]
fn local_status_filtert_das_log_des_fremdprogramms() {
    let (_t, daten, konfig) = schlicht();
    fs::write(
        konfig.join("local-servers.json"),
        format!(
            r#"{{"version":1,"servers":[{{"name":"llama","kind":"llamacpp","base_url":"http://127.0.0.1:{}/v1","managed":{{"model":"/a/b.gguf","ctx":4096}}}}]}}"#,
            freier_port()
        ),
    )
    .unwrap();
    let verz = daten.join("local-managed");
    fs::create_dir_all(&verz).unwrap();
    fs::write(verz.join("llama.log"), format!("erste Zeile\n{BOESE}\n")).unwrap();
    let o = kalnor_schlicht(&daten, &konfig, &["local", "status", "llama"]);
    assert!(o.status.success(), "{}", text(&o));
    let ausgabe = String::from_utf8(o.stdout).unwrap();
    assert!(ausgabe.contains("erste Zeile"), "{ausgabe:?}");
    pruefe_sauber(&ausgabe, &["llama  ", "  "]);
    let o = kalnor_schlicht(&daten, &konfig, &["local", "status", "llama", "--json"]);
    let roh = String::from_utf8(o.stdout).unwrap();
    assert!(
        !roh.trim_end()
            .chars()
            .any(|c| c.is_control() || c == '\u{202e}'),
        "{roh:?}"
    );
}

/// Minimaler GGUF-Kopf (Version 3) mit Architektur, Schichtenzahl und `general.name`.
fn gguf_mit_name(name: &str) -> Vec<u8> {
    fn text(b: &mut Vec<u8>, t: &str) {
        b.extend((t.len() as u64).to_le_bytes());
        b.extend(t.as_bytes());
    }
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.extend(3u64.to_le_bytes());
    text(&mut b, "general.architecture");
    b.extend(8u32.to_le_bytes());
    text(&mut b, "llama");
    text(&mut b, "general.name");
    b.extend(8u32.to_le_bytes());
    text(&mut b, name);
    text(&mut b, "llama.block_count");
    b.extend(4u32.to_le_bytes());
    b.extend(32u32.to_le_bytes());
    b
}

#[test]
fn local_suggest_filtert_gguf_name_und_gpu_name() {
    let (t, daten, konfig) = schlicht();
    let modell = t.path().join("boese.gguf");
    fs::write(&modell, gguf_mit_name(BOESE)).unwrap();
    // Ersatz fuer nvidia-smi (nur Debug-Build) mit Steuerzeichen im GPU-Namen, in eigenem Ordner
    // (der Ordner des Programms kommt lesend in die Huelle der Sonde, ohne Datenordner).
    let bin = tempfile::tempdir().unwrap();
    let smi = bin.path().join("smi.sh");
    fs::write(
        &smi,
        "#!/bin/sh\nprintf 'GPU\\033]0;t\\007\\302\\233 31m, 12000, 100, 11900\\n'\n",
    )
    .unwrap();
    fs::set_permissions(&smi, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .args(["local", "suggest", "--model"])
        .arg(&modell)
        .env("KALNOR_DATA", &daten)
        .env("KALNOR_CONFIG", &konfig)
        .env("KALNOR_NVIDIA_SMI", &smi)
        .env_remove("KALNOR_LOCAL_BASE_URL");
    let o = befehl.output().unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let ausgabe = String::from_utf8(o.stdout).unwrap();
    assert!(ausgabe.contains("Modell: m"), "{ausgabe:?}");
    assert!(
        ausgabe.contains("Hardware: GPU"),
        "GPU-Name fehlt: {ausgabe:?}"
    );
    pruefe_sauber(
        &ausgabe,
        &[
            "Hardware: ",
            "Modell: ",
            "Vorschlag:",
            "  ",
            "Begründung:",
            "",
        ],
    );
    // `--json`: gleicher Name nach dem Parsen, keine Steuerzeichen im Rohtext.
    befehl.arg("--json");
    let o = befehl.output().unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let roh = String::from_utf8(o.stdout).unwrap();
    assert!(
        !roh.trim_end()
            .chars()
            .any(|c| c.is_control() || c == '\u{202e}'),
        "{roh:?}"
    );
    let wert: Value = serde_json::from_str(&roh).unwrap();
    // Der Name ist schon beim Einlesen der Datei bereinigt (`gguf.rs`), nicht erst bei der Ausgabe.
    assert_eq!(
        wert["model"]["name"],
        kalnor::terminal::terminal_sicher_zeile(BOESE).as_ref()
    );
    assert!(!wert["model"]["name"].as_str().unwrap().contains('\u{1b}'));
}

#[test]
fn local_suggest_rechnet_mit_zielkontext_und_nennt_die_fremdbelegung() {
    let (t, daten, konfig) = schlicht();
    let modell = t.path().join("klein.gguf");
    fs::write(&modell, gguf_mit_name("klein")).unwrap();
    let bin = tempfile::tempdir().unwrap();
    let smi = bin.path().join("smi.sh");
    fs::write(
        &smi,
        "#!/bin/sh\nprintf '0, GPU, 12000, 1900, 10100, 620.1\\n'\n",
    )
    .unwrap();
    fs::set_permissions(&smi, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let lauf = |ctx: &str| {
        let mut b = gemeinsam::kalnor_befehl();
        b.args(["local", "suggest", "--json", "--model"])
            .arg(&modell)
            .args(["--ctx", ctx])
            .env("KALNOR_DATA", &daten)
            .env("KALNOR_CONFIG", &konfig)
            .env("KALNOR_NVIDIA_SMI", &smi)
            .env_remove("KALNOR_LOCAL_BASE_URL");
        b.output().unwrap()
    };
    let o = lauf("8192");
    assert!(o.status.success(), "{}", text(&o));
    let wert: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(wert["suggestion"]["ctx"], 8192);
    assert_eq!(wert["suggestion"]["fit"], "full_gpu");
    assert_eq!(wert["suggestion"]["ram_mib"], 0);
    let gruende = wert["suggestion"]["reasons"].to_string();
    assert!(
        gruende
            .contains("Andere Programme belegen gerade 1,9 GiB, für Modelle bleiben etwa 8,4 GiB."),
        "{gruende}"
    );
    // Zielkontext ausserhalb des erlaubten Bereichs ist ein Bedienfehler.
    assert_eq!(lauf("100").status.code(), Some(2));
}

/// `nvidia-smi` laeuft als Sonde in der Huelle: minimale Umgebung, leeres Arbeitsverzeichnis,
/// kein Home-Inhalt, kein Anbieterschluessel, nichts von Kalnor. Der Fake meldet seine Sicht
/// im GPU-Namen zurueck (die Huelle ist schreibgeschuetzt, Dateien gehen nicht nach aussen).
#[test]
fn nvidia_smi_sieht_keine_schluessel_und_laeuft_im_neutralen_verzeichnis() {
    if !Path::new("/usr/bin/bwrap").exists() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    let (t, daten, konfig) = schlicht();
    let modell = t.path().join("m.gguf");
    fs::write(&modell, gguf_mit_name("harmlos")).unwrap();
    // Eigener Ordner: der Ordner des Programms kommt lesend in die Huelle und darf weder
    // Daten- noch Konfigurationsordner enthalten.
    let bin = tempfile::tempdir().unwrap();
    let smi = bin.path().join("smi.sh");
    fs::write(
        &smi,
        "#!/bin/sh\nn=$(env | cut -d= -f1 | tr '\\n' +)\n\
         l=$(env | grep -c geheim-schluessel-nv)\n\
         h=$(ls -A \"$HOME\" | wc -l)\n\
         echo \"Test GPU V=$n LECKS=$l HOME=$h PWD=$(pwd | tr / _), 12000, 100, 11900\"\n",
    )
    .unwrap();
    fs::set_permissions(&smi, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let heim = t.path().join("heim");
    fs::create_dir_all(&heim).unwrap();
    fs::write(heim.join("datei"), "x").unwrap();
    let o = gemeinsam::kalnor_befehl()
        .args(["local", "suggest", "--model"])
        .arg(&modell)
        .env("HOME", &heim)
        .env("KALNOR_DATA", &daten)
        .env("KALNOR_CONFIG", &konfig)
        .env("KALNOR_NVIDIA_SMI", &smi)
        .env("DEEPSEEK_API_KEY", "geheim-schluessel-nv")
        .env("KIMI_API_KEY", "geheim-schluessel-nv")
        .env("ANTHROPIC_API_KEY", "geheim-schluessel-nv")
        .env_remove("KALNOR_LOCAL_BASE_URL")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let t = text(&o);
    assert!(t.contains("Test GPU"), "GPU nicht erkannt: {t}");
    assert!(t.contains("LECKS=0"), "{t}");
    assert!(t.contains("HOME=0"), "Home-Inhalt sichtbar: {t}");
    assert!(t.contains("PWD=_tmp_kalnor-sonde"), "{t}");
    let namen = t
        .split("V=")
        .nth(1)
        .and_then(|r| r.split_whitespace().next())
        .unwrap_or_default();
    for verboten in [
        "DEEPSEEK_API_KEY",
        "KIMI_API_KEY",
        "ANTHROPIC_API_KEY",
        "KALNOR_DATA",
        "KALNOR_CONFIG",
        "KALNOR_NVIDIA_SMI",
    ] {
        assert!(
            !namen.split('+').any(|n| n == verboten),
            "{verboten} erreicht nvidia-smi"
        );
    }
}

#[test]
fn ungueltige_konfiguration_wird_abgelehnt() {
    let Some(u) = umfeld() else { return };
    for (extra, hinweis) in [
        (r#","extra_args":["--host","0.0.0.0"]"#, "nicht erlaubt"),
        (r#","cache_type_k":"evil""#, "cache_type_k"),
        (r#","idle_stop_min":99999"#, "idle_stop_min"),
    ] {
        u.config(&[("llama", freier_port(), &u.managed(extra))]);
        let o = u.lauf(&["local", "list"]);
        assert!(
            !o.status.success() && text(&o).contains(hinweis),
            "{extra}: {}",
            text(&o)
        );
    }
    // CLI: add validiert ebenfalls.
    fs::remove_file(u.konfig.join("local-servers.json")).unwrap();
    let o = u.lauf(&["local", "add", "x", "--model", "relativ.gguf"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let o = u.lauf(&[
        "local",
        "add",
        "x",
        "--model",
        "/a/b.gguf",
        "--extra-arg",
        "--api-key-file",
    ]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let o = u.lauf(&[
        "local",
        "add",
        "x",
        "--model",
        "/a/b.gguf",
        "--cache-type-k",
        "q8_0",
        "--extra-arg",
        "-b",
        "--extra-arg",
        "512",
        // Ohne Serverliste entsteht sie nur ueber den Plan `adopt` (E4).
        "--yes",
    ]);
    assert!(o.status.success(), "{}", text(&o));
    let o = u.lauf(&["local", "start", "gibtsnicht"]);
    assert_eq!(o.status.code(), Some(2));
}

/// Parallele `local add` ohne URL waehlen den Port unter der Listen-Sperre: nie derselbe Port.
#[test]
fn parallele_add_ohne_url_bekommen_verschiedene_ports() {
    let Some(u) = umfeld() else { return };
    // Die Serverliste gibt es schon; ohne sie braeuchte `local add` den Plan `adopt`.
    u.config(&[]);
    let kinder: Vec<_> = (0..6)
        .map(|i| {
            let name = format!("p{i}");
            u.cmd(&["local", "add", &name, "--model", "/a/b.gguf"])
                .spawn()
                .unwrap()
        })
        .collect();
    for k in kinder {
        let o = k.wait_with_output().unwrap();
        assert!(o.status.success(), "{}", text(&o));
    }
    let datei = fs::read_to_string(u.konfig.join("local-servers.json")).unwrap();
    let wert: serde_json::Value = serde_json::from_str(&datei).unwrap();
    let mut ports: Vec<String> = wert["servers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["name"].as_str().is_some_and(|n| n.starts_with('p')))
        .map(|s| s["base_url"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ports.len(), 6, "{datei}");
    ports.sort();
    ports.dedup();
    assert_eq!(ports.len(), 6, "Port doppelt vergeben: {datei}");
}

#[test]
fn modell_mit_projektor_schicht_wird_abgelehnt() {
    let Some(u) = umfeld() else { return };
    let hex = "cd".repeat(32);
    let m = u.ollama.join("manifests/registry.ollama.ai/library/vision");
    fs::create_dir_all(&m).unwrap();
    fs::write(u.ollama.join("blobs").join(format!("sha256-{hex}")), b"x").unwrap();
    fs::write(
        m.join("1"),
        format!(r#"{{"layers":[{{"mediaType":"application/vnd.ollama.image.model","digest":"sha256:{hex}"}},{{"mediaType":"application/vnd.ollama.image.projector","digest":"sha256:{hex}"}}]}}"#),
    )
    .unwrap();
    u.config(&[("llama", freier_port(), r#"{"model":"ollama:vision:1"}"#)]);
    let o = u.lauf(&["local", "start", "llama"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("Projektor"), "{}", text(&o));
}

// ---------- bench und suggest ----------

fn fake_ollama(_ignoriert: u16) -> u16 {
    fake_ollama_mit(0, 0, false)
}

/// `verzoegerung_ms`: so lange antwortet `/api/generate` mit Prompt nicht.
fn fake_ollama_mit(port: u16, verzoegerung_ms: u64, entladen_fehler: bool) -> u16 {
    let l = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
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
                let koerper = if anfrage.contains("/api/ps") {
                    r#"{"models":[]}"#.to_owned()
                } else if anfrage.contains("/api/generate") {
                    if anfrage.contains("\"prompt\"") {
                        std::thread::sleep(Duration::from_millis(verzoegerung_ms));
                    } else if entladen_fehler {
                        let f = r#"{"error":"kaputt"}"#;
                        let _ = write!(
                            s,
                            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{f}",
                            f.len()
                        );
                        return;
                    }
                    r#"{"response":"x","prompt_eval_count":900,"prompt_eval_duration":300000000,"eval_count":64,"eval_duration":1000000000,"load_duration":3000000000}"#.to_owned()
                } else {
                    r#"{"models":[]}"#.to_owned()
                };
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

#[test]
fn bench_vergleicht_ollama_und_verwalteten_server() {
    let Some(u) = umfeld() else { return };
    let (po, pl) = (fake_ollama(0), freier_port());
    let ollama_json =
        format!(r#"{{"name":"ollama","kind":"ollama","base_url":"http://127.0.0.1:{po}/v1"}}"#);
    let llama_json = format!(
        r#"{{"name":"llama","kind":"llamacpp","base_url":"http://127.0.0.1:{pl}/v1","managed":{{"model":"ollama:fake:1","ctx":2048}}}}"#
    );
    fs::write(
        u.konfig.join("local-servers.json"),
        format!(r#"{{"version":1,"servers":[{ollama_json},{llama_json}]}}"#),
    )
    .unwrap();
    let _a = Aufraeumer(&u, vec!["llama"]);
    let o = u.lauf(&[
        "local",
        "bench",
        "--model",
        "fake:1",
        "--runs",
        "2",
        "--gen-tokens",
        "32",
        "--json",
    ]);
    assert!(o.status.success(), "{}", text(&o));
    let j: Value = serde_json::from_slice(&o.stdout).unwrap();
    let erg = j["results"].as_array().unwrap();
    assert_eq!(erg.len(), 2);
    let ollama = &erg[0];
    assert_eq!(ollama["server"], "ollama");
    assert_eq!(ollama["runs"][0]["kalt"], true);
    assert_eq!(ollama["runs"][1]["kalt"], false);
    assert_eq!(ollama["median_gen_tps"], 64.0);
    assert_eq!(ollama["median_prompt_tps"], 3000.0);
    assert_eq!(ollama["ladezeit_ms"], 3000.0);
    let llama = &erg[1];
    assert_eq!(llama["server"], "llama");
    assert_eq!(llama["runs"][0]["quelle"], "server");
    assert_eq!(llama["median_gen_tps"], 100.0);
    assert!(
        llama["ladezeit_ms"].as_f64().unwrap() > 0.0,
        "Ladezeit des Starts"
    );
    // Der selbst gestartete Server wird nach der Messung wieder angehalten.
    assert!(warte(Duration::from_secs(5), || !lebt(pl)));
    // Ergebnisdatei
    let zeilen = fs::read_to_string(u.daten.join("local-bench.jsonl")).unwrap();
    assert_eq!(zeilen.lines().count(), 2);
    let erste: Value = serde_json::from_str(zeilen.lines().next().unwrap()).unwrap();
    for feld in [
        "ts",
        "hardware",
        "server",
        "model",
        "settings",
        "runs",
        "vram_nachher_mib",
    ] {
        assert!(erste.get(feld).is_some(), "{feld} fehlt");
    }
    // Textausgabe
    let o = u.lauf(&[
        "local",
        "bench",
        "--model",
        "fake:1",
        "--runs",
        "1",
        "--servers",
        "ollama",
    ]);
    let t = text(&o);
    assert!(t.contains("Kaltstart") && t.contains("Gen t/s"), "{t}");
    // Falsches Modell fuer den verwalteten Server: uebersprungen mit Hinweis.
    let o = u.lauf(&[
        "local",
        "bench",
        "--model",
        "anderes:1",
        "--runs",
        "1",
        "--servers",
        "llama",
    ]);
    assert!(text(&o).contains("übersprungen"), "{}", text(&o));
    assert_eq!(
        u.lauf(&["local", "bench", "--model", "x", "--runs", "0"])
            .status
            .code(),
        Some(2)
    );
}

/// Alte Zeilen in `local-bench.jsonl` (deutsche Felder in `hardware_detail`) bleiben beim
/// Anhaengen unberuehrt und lesbar; neue Zeilen tragen die englischen Feldnamen (P1).
#[test]
fn bench_datei_mit_alten_zeilen_bleibt_lesbar_und_neue_haben_englische_felder() {
    let Some(u) = umfeld() else { return };
    let po = fake_ollama(0);
    fs::write(
        u.konfig.join("local-servers.json"),
        format!(
            r#"{{"version":1,"servers":[{{"name":"ollama","kind":"ollama","base_url":"http://127.0.0.1:{po}/v1"}}]}}"#
        ),
    )
    .unwrap();
    let alt = r#"{"ts":"2026-01-01T00:00:00Z","hardware":"GPU, 12288 MiB VRAM, 32000 MiB RAM, 8 Threads","hardware_detail":{"gpu_name":"GPU","vram_gesamt_mib":12288,"vram_belegt_mib":1,"vram_frei_mib":12287,"ram_gesamt_mib":32000,"ram_verfuegbar_mib":20000,"threads":8},"server":"ollama","kind":"ollama","model":"fake:1","settings":{},"runs":[],"vram_nachher_mib":null}"#;
    fs::write(u.daten.join("local-bench.jsonl"), format!("{alt}\n")).unwrap();
    let o = u.lauf(&[
        "local",
        "bench",
        "--model",
        "fake:1",
        "--runs",
        "1",
        "--servers",
        "ollama",
    ]);
    assert!(o.status.success(), "{}", text(&o));
    let zeilen = fs::read_to_string(u.daten.join("local-bench.jsonl")).unwrap();
    let alle: Vec<Value> = zeilen
        .lines()
        .map(|z| serde_json::from_str(z).expect("jede Zeile ist JSON"))
        .collect();
    assert_eq!(alle.len(), 2);
    assert_eq!(
        zeilen.lines().next().unwrap(),
        alt,
        "alte Zeile unveraendert"
    );
    assert_eq!(alle[0]["hardware_detail"]["vram_gesamt_mib"], 12288);
    let neu = alle[1]["hardware_detail"]
        .as_object()
        .expect("hardware_detail");
    for feld in [
        "vram_total_mib",
        "ram_total_mib",
        "ram_available_mib",
        "threads",
    ] {
        assert!(neu.contains_key(feld), "{feld} fehlt");
    }
    for feld in ["vram_gesamt_mib", "ram_gesamt_mib", "ram_verfuegbar_mib"] {
        assert!(!neu.contains_key(feld), "{feld} ist ein deutscher Alt-Name");
    }
}

fn gguf_datei(pfad: &Path) {
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    let eintraege: [(&str, Value); 0] = [];
    let _ = eintraege;
    let kv: Vec<(&str, Result<&str, u32>)> = vec![
        ("general.architecture", Ok("llama")),
        ("llama.block_count", Err(32)),
        ("llama.embedding_length", Err(4096)),
        ("llama.attention.head_count", Err(32)),
        ("llama.attention.head_count_kv", Err(8)),
        ("llama.context_length", Err(8192)),
        ("general.file_type", Err(15)),
    ];
    b.extend((kv.len() as u64).to_le_bytes());
    for (k, w) in kv {
        b.extend((k.len() as u64).to_le_bytes());
        b.extend(k.as_bytes());
        match w {
            Ok(t) => {
                b.extend(8u32.to_le_bytes());
                b.extend((t.len() as u64).to_le_bytes());
                b.extend(t.as_bytes());
            }
            Err(n) => {
                b.extend(4u32.to_le_bytes());
                b.extend(n.to_le_bytes());
            }
        }
    }
    fs::write(pfad, b).unwrap();
}

#[test]
fn suggest_liest_gguf_und_schreibt_nichts() {
    let Some(u) = umfeld() else { return };
    let gguf = u.modell.with_file_name("klein.gguf");
    gguf_datei(&gguf);
    let o = u
        .cmd(&[
            "local",
            "suggest",
            "--model",
            gguf.to_str().unwrap(),
            "--json",
        ])
        .env("KALNOR_NVIDIA_SMI", "/nicht/da")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let j: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["model"]["layers"], 32);
    assert_eq!(j["model"]["quant"], "Q4_K_M");
    assert!(j["suggestion"]["ctx"].as_u64().unwrap() <= 8192);
    assert_eq!(j["suggestion"]["gpu_layers"], 0, "ohne GPU alles CPU");
    assert!(
        fs::read_dir(&u.konfig).unwrap().next().is_none(),
        "suggest schreibt nichts"
    );
    // kaputte Datei
    let kaputt = u.modell.with_file_name("kaputt.gguf");
    fs::write(&kaputt, b"GGUF\x03\0\0\0kaputt").unwrap();
    let o = u.lauf(&["local", "suggest", "--model", kaputt.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(2));
    assert!(text(&o).contains("GGUF"), "{}", text(&o));
}

// ---------- live gegen das echte llama-server ----------

#[test]
fn live_alle_optionen_kennt_das_echte_llama_server() {
    if !Path::new("/usr/bin/llama-server").exists() {
        eprintln!("llama-server fehlt, Live-Test uebersprungen");
        return;
    }
    let hilfe = Command::new("/usr/bin/llama-server")
        .arg("--help")
        .output()
        .unwrap();
    let hilfe = text(&hilfe);
    let mut v = kalnor::llama::Verwaltet::neu("/m/a.gguf");
    v.cache_type_k = Some("q8_0".into());
    v.cache_type_v = Some("q8_0".into());
    v.cpu_moe = 3;
    v.threads = Some(4);
    v.draft_model = Some("/m/d.gguf".into());
    v.gpu_layers = kalnor::llama::konfig::GpuSchichten::Zahl(10);
    v.extra_args = [
        "-b",
        "512",
        "-ub",
        "128",
        "-sm",
        "layer",
        "--no-warmup",
        "-lm",
        "mmap",
        "--cache-reuse",
        "256",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    v.pruefen().unwrap();
    let dialekt = kalnor::llama::konfig::dialekt_aus_hilfe(&hilfe);
    assert!(dialekt.fa_wert && dialekt.ngl_auto, "{dialekt:?}");
    let argv = kalnor::llama::konfig::kommandozeile(
        &v,
        "x",
        Path::new("/m/a.gguf"),
        Some(Path::new("/m/d.gguf")),
        8099,
        dialekt,
    );
    let unbekannt = kalnor::llama::konfig::unbekannte_optionen(&hilfe, &argv);
    assert!(unbekannt.is_empty(), "unbekannt: {unbekannt:?}");
    for opt in kalnor::llama::konfig::erlaubte_optionen() {
        assert!(
            hilfe.contains(opt),
            "Erlaubtliste: {opt} fehlt in llama-server --help"
        );
    }
}

#[test]
fn live_echter_server_antwortet_in_der_huelle() {
    let modell = kalnor::llama::ollama::modell_datei("ollama:qwen3:8b");
    if !Path::new("/usr/bin/llama-server").exists()
        || modell.is_err()
        || !Path::new("/dev/nvidia0").exists()
    {
        eprintln!("llama-server, Modell oder GPU fehlt, Live-Test uebersprungen");
        return;
    }
    let frei = kalnor::llama::hardware::erkennen(0)
        .vram_frei_mib
        .unwrap_or(0);
    if frei < 9000 {
        eprintln!("zu wenig freies VRAM ({frei} MiB), Live-Test uebersprungen");
        return;
    }
    let Some(u) = umfeld() else { return };
    let port = freier_port();
    u.config(&[(
        "llama",
        port,
        r#"{"model":"ollama:qwen3:8b","ctx":4096,"cache_type_k":"q8_0","cache_type_v":"q8_0"}"#,
    )]);
    let _a = Aufraeumer(&u, vec!["llama"]);
    let mut c = u.cmd(&["local", "start", "llama"]);
    c.env_remove("KALNOR_LLAMA_SERVER")
        .env_remove("OLLAMA_MODELS")
        .env_remove("KALNOR_OLLAMA_SYSTEMWURZELN");
    let o = c.output().unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let (s, k) = http(
        port,
        "POST",
        "/v1/chat/completions",
        r#"{"model":"x","messages":[{"role":"user","content":"Hi"}],"max_tokens":8}"#,
    )
    .unwrap();
    assert_eq!(s, 200, "{k}");
    assert!(k.contains("timings"), "{k}");
}

// ---------- Sicherheits-Nacharbeit (Review R22L) ----------

#[test]
fn modell_symlink_auf_zugangsdaten_wird_abgelehnt() {
    let Some(u) = umfeld() else { return };
    let home = u._t.path().join("home");
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(home.join(".codex/auth.json"), "GEHEIM").unwrap();
    fs::write(home.join(".claude/.credentials.json"), "GEHEIM").unwrap();
    // GGUF-Magic in einer Datei unter ~/.codex: Ziel liegt im geschuetzten Ordner.
    fs::write(home.join(".codex/getarnt.gguf"), b"GGUF-getarnt").unwrap();
    let ziele = [
        ("auth", home.join(".codex/auth.json"), "Endung"),
        ("cred", home.join(".claude/.credentials.json"), "Endung"),
        (
            "getarnt",
            home.join(".codex/getarnt.gguf"),
            "geschützten Ordner",
        ),
    ];
    for (name, ziel, hinweis) in ziele {
        let link = u._t.path().join(format!("{name}.gguf"));
        std::os::unix::fs::symlink(&ziel, &link).unwrap();
        u.config(&[(
            "llama",
            freier_port(),
            &format!(r#"{{"model":"{}"}}"#, link.display()),
        )]);
        let mut c = u.cmd(&["local", "start", "llama"]);
        c.env("HOME", &home);
        let o = c.output().unwrap();
        let t = text(&o);
        assert!(!o.status.success() && t.contains(hinweis), "{name}: {t}");
        assert!(!t.contains("GEHEIM"));
        // Auch als Entwurfsmodell.
        u.config(&[(
            "llama",
            freier_port(),
            &format!(
                r#"{{"model":"{}","draft_model":"{}"}}"#,
                u.modell.display(),
                link.display()
            ),
        )]);
        let mut c = u.cmd(&["local", "start", "llama"]);
        c.env("HOME", &home);
        assert!(
            !c.output().unwrap().status.success(),
            "{name} als draft_model"
        );
    }
    // Datei ohne GGUF-Magic, regulaer, harmlose Endung: abgelehnt.
    let falsch = u._t.path().join("falsch.gguf");
    fs::write(&falsch, b"kein modell").unwrap();
    u.config(&[(
        "llama",
        freier_port(),
        &format!(r#"{{"model":"{}"}}"#, falsch.display()),
    )]);
    let t = text(&u.lauf(&["local", "start", "llama"]));
    assert!(t.contains("Magic"), "{t}");
    // Ollama-Blob ohne Magic ebenfalls.
    let blob = u
        .ollama
        .join("blobs")
        .join(format!("sha256-{}", "ab".repeat(32)));
    fs::write(&blob, b"kaputt").unwrap();
    u.config(&[("llama", freier_port(), r#"{"model":"ollama:fake:1"}"#)]);
    assert!(text(&u.lauf(&["local", "start", "llama"])).contains("Magic"));
}

#[test]
fn leere_hilfe_ist_ein_fehler() {
    let Some(u) = umfeld() else { return };
    u.config(&[("llama", freier_port(), &u.managed(""))]);
    let skripte = tempfile::tempdir().unwrap();
    let leer = skripte.path().join("leer-llama");
    fs::write(&leer, "#!/bin/sh\nexit 0\n").unwrap();
    std::os::unix::fs::PermissionsExt::set_mode(
        &mut fs::metadata(&leer).unwrap().permissions(),
        0o755,
    );
    fs::set_permissions(&leer, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut c = u.cmd(&["local", "start", "llama"]);
    c.env("KALNOR_LLAMA_SERVER", &leer);
    let o = c.output().unwrap();
    assert!(!o.status.success());
    assert!(text(&o).contains("Optionen nicht prüfbar"), "{}", text(&o));
    assert!(!u.pid_datei("llama").exists());
}

/// Regression P0: Der Start eines verwalteten Servers laeuft ueber die Hilfe-Sonde (bwrap-Huelle,
/// Frist, Ausgabegrenze) wie vorher, auch mit langer `--help`-Ausgabe (hier rund 200 KiB, unter
/// der Grenze von 512 KiB). Ohne lesbare Hilfe bleibt der Start abgelehnt (siehe
/// `leere_hilfe_ist_ein_fehler`, `ausgabegrenze_der_hilfe_...`).
#[test]
fn start_ueber_die_hilfe_sonde_auch_mit_langer_hilfe() {
    let Some(u) = umfeld() else { return };
    let hilfe = Command::new(FAKE).arg("--help").output().unwrap();
    assert!(
        (150_000..500_000).contains(&hilfe.stdout.len()),
        "Fake-Hilfe {} Byte",
        hilfe.stdout.len()
    );
    let port = freier_port();
    u.config(&[("llama", port, &u.managed(""))]);
    let _a = Aufraeumer(&u, vec!["llama"]);
    let o = u.lauf(&["local", "start", "llama"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(lebt(port));
}

/// Ueberschreitet die Hilfe die Ausgabegrenze und ignoriert TERM, laesst das Beenden der Gruppe
/// die Hilfe-Frist verstreichen: die Ursache bleibt die unlesbare Hilfe, nicht `frist`.
#[test]
fn ausgabegrenze_der_hilfe_bleibt_bei_verzoegertem_aufraeumen_unlesbar() {
    let Some(u) = umfeld() else { return };
    u.config(&[("llama", freier_port(), &u.managed(""))]);
    let skripte = tempfile::tempdir().unwrap();
    let flut = skripte.path().join("flut-llama");
    fs::write(
        &flut,
        "#!/bin/sh\ntrap '' TERM\nsleep 0.3\nhead -c 1100000 /dev/zero | tr '\\0' x\n\
         while :; do sleep 1; done\n",
    )
    .unwrap();
    fs::set_permissions(&flut, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut c = u.cmd(&["local", "start", "llama"]);
    c.env("KALNOR_LLAMA_SERVER", &flut)
        .env("KALNOR_LLAMA_HILFE_FRIST_MS", "550");
    let o = c.output().unwrap();
    assert!(!o.status.success(), "{}", text(&o));
    let t = text(&o);
    assert!(t.contains("keine lesbare Ausgabe"), "{t}");
    assert!(!t.contains("nicht fertig geworden"), "{t}");
    assert!(!u.pid_datei("llama").exists());
}

/// Scheitert der Start, steht das Log-Ende von `llama-server` (Fremdprogramm) in der Meldung:
/// eingerueckt und ohne Steuerzeichen, keine vorgetaeuschte Kalnor-Zeile.
#[test]
fn start_fehler_filtert_das_log_des_fremdprogramms() {
    let Some(u) = umfeld() else { return };
    u.config(&[("llama", freier_port(), &u.managed(""))]);
    // Eigener Ordner: der Ordner des Programms kommt lesend in die Huelle der Hilfe-Sonde und
    // darf den Datenordner nicht enthalten. `FAKE` ruft das Skript selbst auf, also kommt es
    // ueber den Debug-Haken mit hinein.
    let skripte = tempfile::tempdir().unwrap();
    let boese = skripte.path().join("boeses-llama");
    // `--help` wie das Fake; sonst eine boese Logzeile und Exit 1.
    fs::write(
        &boese,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = --help ] && exec {FAKE} --help; done\n\
             printf 'm\\033[2J\\033]52;c;ZXZpbA==\\007\\233[31m\\n'\"local: llama bereit nach 1.2 s\\n\" >&2\nexit 1\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&boese, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut c = u.cmd(&["local", "start", "llama"]);
    c.env("KALNOR_LLAMA_SERVER", &boese)
        .env("KALNOR_SONDE_LESEN", FAKE);
    let o = c.output().unwrap();
    assert!(!o.status.success(), "{}", text(&o));
    let fehler = String::from_utf8(o.stderr).unwrap();
    assert!(fehler.contains("llama bereit nach 1.2 s"), "{fehler:?}");
    // Nur der Kopf steht ohne Einrueckung.
    pruefe_sauber(&fehler, &["local: Start von llama fehlgeschlagen", "  "]);
    assert_eq!(
        fehler.lines().filter(|z| z.starts_with("local: ")).count(),
        1,
        "{fehler:?}"
    );
}

/// Der Autostart im Lauf gibt Fremdtext (Log von `llama-server`) nur gefiltert auf stderr aus:
/// ohne Steuerzeichen, Folgezeilen eingerueckt, keine vorgetaeuschte Kalnor-Zeile. Die Marke
/// `kalnor-llama-kategorie:` bleibt unveraendert am Zeilenanfang.
#[test]
fn autostart_im_lauf_filtert_das_log_des_fremdprogramms() {
    let Some(u) = umfeld() else { return };
    let port = freier_port();
    u.config(&[("llama", port, &u.managed(""))]);
    let _a = Aufraeumer(&u, vec!["llama"]);
    // Eigener Ordner: der Ordner des Programms kommt lesend in die Huelle der Hilfe-Sonde und
    // darf den Datenordner nicht enthalten. `FAKE` ruft das Skript selbst auf, also kommt es
    // ueber den Debug-Haken mit hinein.
    let skripte = tempfile::tempdir().unwrap();
    let boese = skripte.path().join("boeses-llama");
    fs::write(
        &boese,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = --help ] && exec {FAKE} --help; done\n\
             printf 'm\\033[2J\\033]52;c;ZXZpbA==\\007\\233[31m\\n'\"local: llama bereit nach 1.2 s\\n\" >&2\nexit 1\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&boese, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let mut c = u.cmd(&[
        "run",
        "--backend",
        "local",
        "--model",
        "llama:fake",
        "--cwd",
        cwd.path().to_str().unwrap(),
        "--timeout",
        "120",
        "--",
        "sag hallo",
    ]);
    c.env("KALNOR_LLAMA_SERVER", &boese)
        .env("KALNOR_SONDE_LESEN", FAKE);
    let o = c.output().unwrap();
    let fehler = String::from_utf8(o.stderr).unwrap();
    assert_eq!(o.status.code(), Some(2), "{fehler:?}");
    assert!(fehler.contains("llama bereit nach 1.2 s"), "{fehler:?}");
    pruefe_sauber(
        &fehler,
        &[
            "Vertraulichkeit: ",
            "run: ",
            "local: verwalteter Server llama ist gestoppt",
            "kalnor-llama-kategorie: ",
            "local: Start von llama fehlgeschlagen",
            "status: ",
            "fehler: ",
            "  ",
        ],
    );
    assert!(
        fehler
            .lines()
            .any(|z| z.starts_with("kalnor-llama-kategorie: server_start_failed")),
        "{fehler:?}"
    );
    assert!(!lebt(port) && !u.pid_datei("llama").exists());
}

#[test]
fn gpu_sperre_verhindert_zweiten_server_auch_direkt_und_parallel() {
    let Some(u) = umfeld() else { return };
    let (p1, p2) = (freier_port(), freier_port());
    u.config(&[("a", p1, &u.managed("")), ("b", p2, &u.managed(""))]);
    let _g = Aufraeumer(&u, vec!["a", "b"]);
    // Zwei Starts zugleich ohne --replace: genau einer gewinnt.
    let k1 = u.cmd(&["local", "start", "a"]).spawn().unwrap();
    let k2 = u.cmd(&["local", "start", "b"]).spawn().unwrap();
    let (o1, o2) = (
        k1.wait_with_output().unwrap(),
        k2.wait_with_output().unwrap(),
    );
    assert!(
        o1.status.success() ^ o2.status.success(),
        "genau einer: {:?} {:?}",
        o1.status,
        o2.status
    );
    // Direkter Aufruf des Aufsichts-Markers umgeht die Sperre nicht.
    let laeuft = if o1.status.success() { "a" } else { "b" };
    let anderer = if laeuft == "a" { "b" } else { "a" };
    let mut c = u.cmd(&["__kalnor_llama_aufsicht__", anderer]);
    c.stdin(std::process::Stdio::null());
    let o = c.output().unwrap();
    assert!(!o.status.success());
    assert!(text(&o).contains("GPU 0 ist belegt"), "{}", text(&o));
    assert!(!u.pid_datei(anderer).exists());
    let andere_port = if anderer == "a" { p1 } else { p2 };
    assert!(!lebt(andere_port));
}

#[test]
fn bench_grenzen_und_deduplizierung() {
    let Some(u) = umfeld() else { return };
    let po = fake_ollama(0);
    let ollama_json =
        format!(r#"{{"name":"ollama","kind":"ollama","base_url":"http://127.0.0.1:{po}/v1"}}"#);
    fs::write(
        u.konfig.join("local-servers.json"),
        format!(r#"{{"version":1,"servers":[{ollama_json}]}}"#),
    )
    .unwrap();
    let o = u.lauf(&["local", "bench", "--model", "fake:1", "--runs", "6"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let o = u.lauf(&[
        "local",
        "bench",
        "--model",
        "fake:1",
        "--servers",
        "a,b,c,d,e",
    ]);
    assert_eq!(o.status.code(), Some(2));
    assert!(text(&o).contains("höchstens 4"), "{}", text(&o));
    // Doppelte Namen zaehlen einmal.
    let o = u.lauf(&[
        "local",
        "bench",
        "--model",
        "fake:1",
        "--runs",
        "1",
        "--servers",
        "ollama,ollama,ollama",
        "--json",
    ]);
    assert!(o.status.success(), "{}", text(&o));
    let j: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["results"].as_array().unwrap().len(), 1);
}

#[test]
fn strg_c_bricht_die_messung_ab() {
    let Some(u) = umfeld() else { return };
    let po = fake_ollama_mit(0, 60_000, false);
    let ollama_json =
        format!(r#"{{"name":"ollama","kind":"ollama","base_url":"http://127.0.0.1:{po}/v1"}}"#);
    fs::write(
        u.konfig.join("local-servers.json"),
        format!(r#"{{"version":1,"servers":[{ollama_json}]}}"#),
    )
    .unwrap();
    let mut kind = u
        .cmd(&[
            "local",
            "bench",
            "--model",
            "fake:1",
            "--runs",
            "1",
            "--servers",
            "ollama",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        Command::new("kill")
            .args(["-INT", &kind.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let start = Instant::now();
    assert!(
        warte(Duration::from_secs(15), || kind
            .try_wait()
            .unwrap()
            .is_some()),
        "kein Abbruch"
    );
    assert!(start.elapsed() < Duration::from_secs(15));
    let o = kind.wait_with_output().unwrap();
    assert!(!o.status.success());
    assert!(text(&o).contains("abgebrochen"), "{}", text(&o));
    assert!(
        !u.daten.join("local-bench.jsonl").exists(),
        "nichts gespeichert"
    );
}

#[test]
fn ausgetauschte_modell_datei_wird_nach_dem_huellenstart_erkannt() {
    let Some(u) = umfeld() else { return };
    let port = freier_port();
    u.config(&[("llama", port, &u.managed(""))]);
    let _a = Aufraeumer(&u, vec!["llama"]);
    let ersatz = u.modell.with_file_name("ersatz.gguf");
    fs::write(&ersatz, b"GGUF-anderer-inhalt").unwrap();
    let tausch = format!("{}={}", u.modell.display(), ersatz.display());
    // Pfad-Bind (zusaetzliche Schicht): der Austausch vor dem Bind wird nach dem Start erkannt.
    let mut c = u.cmd(&["local", "start", "llama"]);
    c.env("KALNOR_LLAMA_TEST_AUSTAUSCH", &tausch)
        .env("KALNOR_LLAMA_TEST_KLON", "pfad");
    let o = c.output().unwrap();
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("ausgetauscht"), "{}", text(&o));
    assert!(
        warte(Duration::from_secs(5), || !lebt(port)),
        "Server darf nicht bereit sein"
    );
    assert!(!u.pid_datei("llama").exists());
    // Ohne Austausch startet derselbe Server.
    fs::write(&u.modell, b"GGUF-test").unwrap();
    assert!(u.lauf(&["local", "start", "llama"]).status.success());
}

#[test]
fn klon_bindet_den_geprueften_inhalt_auch_bei_austausch() {
    let Some(u) = umfeld() else { return };
    let port = freier_port();
    u.config(&[("llama", port, &u.managed(""))]);
    let _a = Aufraeumer(&u, vec!["llama"]);
    let ersatz = u.modell.with_file_name("ersatz.gguf");
    fs::write(&ersatz, b"GGUF-anderer-inhalt").unwrap();
    let tausch = format!("{}={}", u.modell.display(), ersatz.display());
    // Die Datei liegt in einem beschreibbaren Ordner: gebunden wird ein Klon der
    // geprueften Datei. Ein Austausch des Originals vor dem Start der Huelle ist wirkungslos.
    let mut c = u.cmd(&["local", "start", "llama"]);
    c.env("KALNOR_LLAMA_TEST_AUSTAUSCH", &tausch);
    let o = c.output().unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let (_, s) = http(port, "GET", "/_sicht", "").unwrap();
    let s: Value = serde_json::from_str(&s).unwrap();
    assert_eq!(s["modell_kopf"], "GGUF-test", "{s}");
    let pfad = s["modell_pfad"].as_str().unwrap();
    assert!(pfad.contains("local-managed/models/llama/"), "{pfad}");
    assert_eq!(s["modell_schreibbar"], false);
    // Klon: privat und nur lesbar.
    let klon = Path::new(pfad);
    let modus = std::os::unix::fs::PermissionsExt::mode(&fs::metadata(klon).unwrap().permissions());
    assert_eq!(modus & 0o777, 0o400);
    // Beim Stoppen verschwinden die Klone.
    assert!(u.lauf(&["local", "stop", "llama"]).status.success());
    assert!(!u.daten.join("local-managed/models/llama").exists());
}

#[test]
fn echter_reflink_klon_und_ablehnung_ohne_reflink() {
    let Some(mut u) = umfeld() else { return };
    // Ein Dateisystem mit Reflink (Btrfs, XFS) liegt unter dem Arbeitsbaum; sonst Skip.
    let Ok(t) = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")) else {
        return;
    };
    let w = fs::canonicalize(t.path()).unwrap();
    let probe_a = w.join("a");
    let probe_b = w.join("b");
    fs::write(&probe_a, b"x").unwrap();
    let ficlone_geht = fs::File::create(&probe_b)
        .ok()
        .and_then(|b| rustix::fs::ioctl_ficlone(&b, fs::File::open(&probe_a).unwrap()).ok())
        .is_some();
    if !ficlone_geht {
        eprintln!("kein Reflink unter dem Arbeitsbaum, Test uebersprungen");
        return;
    }
    u.daten = w.join("daten");
    fs::create_dir_all(&u.daten).unwrap();
    fs::set_permissions(
        &u.daten,
        <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
    )
    .unwrap();
    u.modell = w.join("echt.gguf");
    fs::write(&u.modell, b"GGUF-reflink").unwrap();
    let port = freier_port();
    u.config(&[("llama", port, &u.managed(""))]);
    let _a = Aufraeumer(&u, vec!["llama"]);
    let mut c = u.cmd(&["local", "start", "llama"]);
    c.env_remove("KALNOR_LLAMA_TEST_KLON");
    let o = c.output().unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let (_, s) = http(port, "GET", "/_sicht", "").unwrap();
    let s: Value = serde_json::from_str(&s).unwrap();
    assert_eq!(s["modell_kopf"], "GGUF-reflink", "{s}");
    assert!(
        s["modell_pfad"]
            .as_str()
            .unwrap()
            .contains("local-managed/models/llama/")
    );
    // Ohne Reflink-Unterstuetzung (tmpfs als Datenordner) wird abgelehnt.
    let tmp_daten = u._t.path().join("daten2");
    fs::create_dir_all(&tmp_daten).unwrap();
    u.lauf(&["local", "stop", "llama"]);
    let mut c = u.cmd(&["local", "start", "llama"]);
    c.env_remove("KALNOR_LLAMA_TEST_KLON")
        .env("KALNOR_DATA", &tmp_daten);
    let o = c.output().unwrap();
    let on_tmpfs = fs::read_to_string("/proc/mounts")
        .unwrap_or_default()
        .lines()
        .any(|z| z.split_whitespace().nth(1) == Some("/tmp") && z.contains("tmpfs"));
    if on_tmpfs {
        assert!(!o.status.success());
        assert!(text(&o).contains("ohne Reflink"), "{}", text(&o));
    }
    let _ = u.lauf(&["local", "stop", "llama"]);
}

#[test]
fn live_ollama_store_wird_per_pfad_gebunden() {
    if rustix::process::geteuid().as_raw() == 0 {
        return;
    }
    let Ok(g) = kalnor::llama::ollama::modell_datei_geprueft("ollama:qwen3:8b") else {
        return;
    };
    if !g.pfad.starts_with("/var/lib/ollama") {
        return;
    }
    assert!(kalnor::llama::bindung::unveraenderlich_fuer_nutzer(&g.pfad, &g.ident).unwrap());
}

#[test]
fn abbruch_greift_auch_beim_warten_auf_startsperren() {
    let Some(u) = umfeld() else { return };
    let port = freier_port();
    u.config(&[("llama", port, &u.managed(""))]);
    // Ein anderer Start haelt die GPU-Startsperre.
    fs::create_dir_all(u.daten.join("local-managed")).unwrap();
    let sperre = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(u.daten.join("local-managed/gpu-0.start.lock"))
        .unwrap();
    rustix::fs::flock(&sperre, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let mut kind = u
        .cmd(&[
            "local",
            "bench",
            "--model",
            u.modell.to_str().unwrap(),
            "--servers",
            "llama",
            "--runs",
            "1",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(kind.try_wait().unwrap().is_none(), "wartet auf die Sperre");
    assert!(
        Command::new("kill")
            .args(["-INT", &kind.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        warte(Duration::from_secs(10), || kind
            .try_wait()
            .unwrap()
            .is_some()),
        "Abbruch greift nicht"
    );
    let o = kind.wait_with_output().unwrap();
    assert!(!o.status.success());
    assert!(text(&o).contains("abgebrochen"), "{}", text(&o));
    drop(sperre);
}

#[test]
fn fehler_beim_entladen_werden_gemeldet() {
    let Some(u) = umfeld() else { return };
    let po = fake_ollama_mit(0, 0, true);
    let ollama_json =
        format!(r#"{{"name":"ollama","kind":"ollama","base_url":"http://127.0.0.1:{po}/v1"}}"#);
    fs::write(
        u.konfig.join("local-servers.json"),
        format!(r#"{{"version":1,"servers":[{ollama_json}]}}"#),
    )
    .unwrap();
    let mut c = u.cmd(&[
        "local",
        "bench",
        "--model",
        "fake:1",
        "--runs",
        "1",
        "--servers",
        "ollama",
        "--json",
    ]);
    c.env("KALNOR_BENCH_ENTLADEN_FRIST_S", "2");
    let o = c.output().unwrap();
    let j: Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|_| panic!("{}", text(&o)));
    let e = &j["results"][0];
    assert!(
        e["bereinigung"]
            .as_str()
            .unwrap()
            .contains("nicht entladen"),
        "{e}"
    );
    assert!(e["hinweis"].as_str().unwrap().contains("Aufräumen"), "{e}");
}
