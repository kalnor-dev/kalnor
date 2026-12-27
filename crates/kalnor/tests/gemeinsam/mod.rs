//! Gemeinsame Testhilfe: Hilfsbinaries aus anderen Crates des Workspace und der Start des
//! kalnor-Binarys.
//!
//! Jeder Test startet kalnor ueber `kalnor_befehl()`: das setzt die Umgebung so, dass kein
//! Kindprozess das echte `codex`, echte Anbieter-Schluessel, echte Anbieter-Netze oder echte lokale
//! Server erreicht (`kein_echter_codex.rs` prueft, dass kein Test das Binary am Helfer vorbei
//! startet oder dessen Sperren mit `env_clear()` loescht; bei leerer Umgebung
//! `kalnor_befehl_leer` nutzen).
//!
//! `CARGO_BIN_EXE_<name>` gilt nur fuer Binaries des eigenen Pakets. Die Fakes
//! (`fakeanbieter`, `fakeclaude`, `fakecodex`, `fakemcp`) liegen in anderen
//! Crates und werden von `cargo test -p kalnor` nicht gebaut. Fehlt eines,
//! baut `hilfsbinary` ALLE fehlenden Fakes in einem einzigen
//! `cargo build` beim ersten Aufruf. Ein Nachbau mitten im Test wuerde sonst
//! laufende Tests stoeren (Timeouts, z.B. Freigabe-Fristen, waehrend sie auf den
//! Mutex warten).

// Jede Testdatei bindet das Modul ein und nutzt nur einen Teil.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

/// Serialisiert den Nachbau innerhalb eines Test-Prozesses; zwischen Prozessen
/// serialisiert das Build-Lock von Cargo.
static BAUEN: Mutex<()> = Mutex::new(());

/// Wert fuer `KALNOR_CODEX_BIN` in Tests: ein Pfad ohne Programm. Die Kontingentabfrage
/// scheitert dann sofort, statt das echte `codex app-server` aus dem `PATH` mit der
/// Anmeldung des Nutzers zu starten.
pub const KEIN_CODEX: &str = "/nonexistent/kalnor-kein-echtes-codex";

/// Wert fuer `KALNOR_AGY_BIN` in Tests: ein Pfad ohne Programm, damit kein Test das echte
/// `agy` aus dem `PATH` mit Host-Keyring startet.
pub const KEIN_AGY: &str = "/nonexistent/kalnor-kein-echtes-agy";

/// Wert fuer `DBUS_SESSION_BUS_ADDRESS` in Tests: verhindert den Fallback von `zbus`/`libdbus`
/// auf `$XDG_RUNTIME_DIR/bus` bzw. `/run/user/<uid>/bus` (kein Zugriff auf den Host-Keyring).
pub const KEIN_DBUS: &str = "unix:path=/nonexistent/kalnor-kein-dbus";

/// Pfad des kalnor-Binarys (nur zum Ableiten von Nachbarpfaden; gestartet wird ueber
/// [`kalnor_befehl`]).
pub fn kalnor_pfad() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_kalnor"))
}

/// Wert fuer `KALNOR_CONFIG` in Tests: ein Pfad, den es nicht gibt (keine Konfiguration).
pub const KEINE_KONFIG: &str = "/nonexistent/kalnor-keine-echte-konfig";

/// Wert fuer `KALNOR_LOCAL_BASE_URL` in Tests: eine tote Loopback-Adresse (Port 9, Discard).
/// Ohne diese Variable suchen `kalnor quota`, `web` und die Modellliste automatisch nach
/// echten lokalen Servern auf den Standardports (Ollama, llama.cpp, LM Studio). Ein Test mit
/// Fake-Server setzt die Variable danach selbst neu.
pub const KEIN_LOKALER_SERVER: &str = "http://127.0.0.1:9/v1";

/// Umgebungsvariablen, die der Starter nicht vererbt: die Anbieter-Schluessel der
/// Entwicklerumgebung (ohne Schluessel fragt die Guthabenabfrage kein Netz ab) und die
/// Proxy-Variablen (ureq liest sie selbst; ohne `NO_PROXY`-Ausnahme gingen sonst auch die
/// Abfragen an die tote Loopback-Adresse ueber den echten Proxy), jeweils auch klein
/// geschrieben.
pub const NICHT_VERERBT: [&str; 9] = [
    "DEEPSEEK_API_KEY",
    "KIMI_API_KEY",
    "KALNOR_ANTHROPIC_API_KEY",
    "ALL_PROXY",
    "all_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
];

/// Ob `name` eine Schluesselvariable eines Anbieters ist. Die Registry erzwingt `*_API_KEY`
/// (S3); Eintraege aus der Datei im Konfigordner (P4) koennen beliebige solche Namen tragen.
pub fn ist_schluesselvariable(name: &str) -> bool {
    if cfg!(windows) {
        name.to_ascii_uppercase().ends_with("_API_KEY")
    } else {
        name.ends_with("_API_KEY")
    }
}

/// Setzt die Sperren auf `befehl`: `KALNOR_CODEX_BIN` zeigt auf [`KEIN_CODEX`],
/// `KALNOR_LOCAL_BASE_URL` auf [`KEIN_LOKALER_SERVER`], die Variablen aus [`NICHT_VERERBT`]
/// werden nicht vererbt.
fn sperren(befehl: &mut Command) {
    befehl
        .env("KALNOR_CODEX_BIN", KEIN_CODEX)
        .env("KALNOR_AGY_BIN", KEIN_AGY)
        .env("DBUS_SESSION_BUS_ADDRESS", KEIN_DBUS)
        .env("KALNOR_NO_NOTIFY", "1")
        .env("KALNOR_LOCAL_BASE_URL", KEIN_LOKALER_SERVER)
        // Die Erkennung sucht in Tests nie auf den echten Ports (11434, 8080, 8090, 1234).
        .env("KALNOR_LOCAL_ERKENNUNG", "none")
        // Keine echten Ollama-Systemordner (/var/lib/ollama ...) in Tests.
        .env("KALNOR_OLLAMA_SYSTEMWURZELN", "none")
        // Die Rechte-Reparatur beim Start darf nie den echten Konfigurationsordner
        // des Nutzers anfassen. Tests, die HOME umlenken, setzen KALNOR_CONFIG selbst.
        .env("KALNOR_CONFIG", KEINE_KONFIG);
    for name in NICHT_VERERBT {
        befehl.env_remove(name);
    }
    // Generisch: jede `*_API_KEY` der Entwicklerumgebung (S9), auch fuer Anbieter, die erst
    // spaeter in die Registry kommen.
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(ist_schluesselvariable) {
            befehl.env_remove(name);
        }
    }
}

/// Befehl fuer das kalnor-Binary mit abgesicherter Umgebung (siehe [`sperren`]). Ein Test, der
/// einen Fake braucht, setzt die Variablen danach selbst neu.
pub fn kalnor_befehl() -> Command {
    let mut befehl = Command::new(kalnor_pfad());
    sperren(&mut befehl);
    befehl
}

/// Wie [`kalnor_befehl`], aber mit leerer Umgebung (statt `env_clear()` am Starter, das die
/// Sperren wieder entfernen wuerde): nur die Sperren sind gesetzt, `PATH`, `HOME` usw. setzt der
/// Test selbst.
pub fn kalnor_befehl_leer() -> Command {
    let mut befehl = Command::new(kalnor_pfad());
    befehl.env_clear();
    sperren(&mut befehl);
    befehl
}

/// Alle Hilfsbinaries ausserhalb des kalnor-Pakets: (Paket, Binary).
const HILFSBINARIES: [(&str, &str); 4] = [
    ("kalnor-provider", "fakeanbieter"),
    ("kalnor-runner", "fakeclaude"),
    ("kalnor-runner", "fakecodex"),
    ("kalnor-mcp", "fakemcp"),
];

/// Einmal je Testprozess gebaut: auch ein vorhandenes, aber veraltetes Hilfsbinary (anderes
/// Paket, das `cargo test -p kalnor` nicht neu baut) wird so aktualisiert. `cargo build` ist
/// inkrementell und bei aktuellem Stand ein kurzer Leerlauf.
static GEBAUT: std::sync::OnceLock<()> = std::sync::OnceLock::new();

/// Pfad des Hilfsbinaries neben dem kalnor-Binary; beim ersten Aufruf je Testprozess werden
/// alle Hilfsbinaries gebaut bzw. aktualisiert.
pub fn hilfsbinary(name: &str) -> PathBuf {
    let bindir = PathBuf::from(env!("CARGO_BIN_EXE_kalnor"))
        .parent()
        .expect("Bindir des kalnor-Binarys")
        .to_path_buf();
    let pfad = bindir.join(name);
    assert!(
        HILFSBINARIES.iter().any(|(_, bin)| *bin == name),
        "unbekanntes Hilfsbinary {name}"
    );
    let _sperre = BAUEN.lock().unwrap_or_else(|e| e.into_inner());
    if GEBAUT.get().is_some() {
        return pfad;
    }
    // bindir = <target-dir>/<profil>
    let profil = bindir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("debug");
    let mut cmd = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cmd.args(["build", "--quiet"]);
    for (paket, bin) in HILFSBINARIES {
        cmd.args(["-p", paket, "--bin", bin]);
    }
    if let Some(ziel) = bindir.parent() {
        cmd.arg("--target-dir").arg(ziel);
    }
    // Profilordner `debug` gehoert zum Profil `dev`, sonst heisst der Ordner wie
    // das Profil (auch eigene Profile). Cross-Builds (`--target`/`build.target`)
    // legen eine Triple-Ebene dazwischen; die nutzt dieses Repo nicht.
    let profil = if profil == "debug" { "dev" } else { profil };
    cmd.arg("--profile").arg(profil);
    let status = cmd.status().expect("cargo build starten");
    assert!(
        status.success(),
        "Hilfsbinaries liessen sich nicht bauen ({status})"
    );
    assert!(
        pfad.exists(),
        "{name} fehlt nach dem Bauen unter {}",
        pfad.display()
    );
    let _ = GEBAUT.set(());
    pfad
}

/// Ein Fake-HTTP-Server auf 127.0.0.1 (ein Thread): antwortet je Pfadpraefix mit festem Status
/// und Text, merkt sich jede Anfrage (Kopf als Text) und endet beim Verlassen des Gueltigkeits-
/// bereichs. Fuer Tests, die einen Anbieter oder lokalen Server ersetzen, ohne Netz.
pub struct FakeHttp {
    pub port: u16,
    anfragen: std::sync::Arc<Mutex<Vec<String>>>,
    halt: std::sync::Arc<std::sync::atomic::AtomicBool>,
    faden: Option<std::thread::JoinHandle<()>>,
}

impl FakeHttp {
    /// `antworten`: (Pfadpraefix, Status, Text); der erste passende Eintrag gewinnt, sonst 404.
    pub fn starten(antworten: Vec<(&str, u16, &str)>) -> FakeHttp {
        use std::io::{Read, Write};
        use std::sync::atomic::Ordering;
        let antworten: Vec<(String, u16, String)> = antworten
            .into_iter()
            .map(|(p, s, t)| (p.to_owned(), s, t.to_owned()))
            .collect();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("Fake-Port");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("Adresse").port();
        let anfragen = std::sync::Arc::new(Mutex::new(Vec::new()));
        let halt = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (a, h) = (anfragen.clone(), halt.clone());
        let faden = std::thread::spawn(move || {
            while !h.load(Ordering::SeqCst) {
                let Ok((mut strom, _)) = listener.accept() else {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                };
                let _ = strom.set_nonblocking(false);
                let _ = strom.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut puffer = [0_u8; 8192];
                let gelesen = strom.read(&mut puffer).unwrap_or(0);
                let kopf = String::from_utf8_lossy(&puffer[..gelesen]).into_owned();
                let pfad = kopf
                    .lines()
                    .next()
                    .and_then(|z| z.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_owned();
                let (status, text) = antworten
                    .iter()
                    .find(|(p, _, _)| pfad.starts_with(p.as_str()))
                    .map_or((404, "{}".to_owned()), |(_, s, t)| (*s, t.clone()));
                a.lock().unwrap_or_else(|e| e.into_inner()).push(kopf);
                let _ = write!(
                    strom,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
            }
        });
        FakeHttp {
            port,
            anfragen,
            halt,
            faden: Some(faden),
        }
    }

    /// Alle bisherigen Anfragen (Kopf als Text).
    pub fn anfragen(&self) -> Vec<String> {
        self.anfragen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// `http://127.0.0.1:PORT`.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for FakeHttp {
    fn drop(&mut self) {
        self.halt.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(faden) = self.faden.take() {
            let _ = faden.join();
        }
    }
}

fn gguf_text(b: &mut Vec<u8>, t: &str) {
    b.extend((t.len() as u64).to_le_bytes());
    b.extend(t.as_bytes());
}

fn gguf_eintrag(b: &mut Vec<u8>, schluessel: &str, wert: Result<u32, &str>) {
    gguf_text(b, schluessel);
    match wert {
        Ok(n) => {
            b.extend(4u32.to_le_bytes());
            b.extend(n.to_le_bytes());
        }
        Err(t) => {
            b.extend(8u32.to_le_bytes());
            gguf_text(b, t);
        }
    }
}

/// Test-GGUF: MoE-Kopf wie qwen3-coder:30b (48 Schichten, 128 Experten) und eine Datei von `gib` GiB.
pub fn schreibe_moe_modell(pfad: &Path, gib: u64) {
    let eintraege: [(&str, Result<u32, &str>); 10] = [
        ("general.architecture", Err("qwen3moe")),
        ("general.file_type", Ok(15)),
        ("qwen3moe.block_count", Ok(48)),
        ("qwen3moe.expert_count", Ok(128)),
        ("qwen3moe.expert_used_count", Ok(8)),
        ("qwen3moe.context_length", Ok(262_144)),
        ("qwen3moe.embedding_length", Ok(2048)),
        ("qwen3moe.attention.head_count", Ok(32)),
        ("qwen3moe.attention.head_count_kv", Ok(4)),
        ("qwen3moe.attention.key_length", Ok(128)),
    ];
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.extend((eintraege.len() as u64).to_le_bytes());
    for (k, w) in eintraege {
        gguf_eintrag(&mut b, k, w);
    }
    fs::write(pfad, &b).unwrap();
    // Duenn besetzt: die Dateigroesse zaehlt als Gewicht, belegt wird kaum Platz.
    let f = fs::OpenOptions::new().write(true).open(pfad).unwrap();
    f.set_len(gib << 30).unwrap();
}
