//! Interaktiver Chat auf einem echten PTY. Start mit `cargo test -p kalnor --test
//! chat_terminal -- --ignored`; tmux rendert die Terminalsequenzen auf einem privaten Socket.
//! Für die Abnahme eines installierten Pakets denselben Test mit
//! einem absoluten Pfad wie `KALNOR_TEST_BINARY=/usr/bin/kalnor` ausführen.
//! Nur dieser Test liest die Variable.

#[path = "gemeinsam/chat_mcp.rs"]
mod chat_mcp;
mod gemeinsam;

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protocol::{FreigabeEntscheidung, Payload};
use serde_json::{Value, json};

/// 1x1-Pixel-PNG ohne Metadaten.
const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNg+M8AAAICAQB7CYF4AAAAAElFTkSuQmCC";

struct Fake(Child);

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn pixelantwort() -> Value {
    json!({"status":200, "body":{"id":"antwort", "model":"deepseek-flash",
        "choices":[{"message":{"role":"assistant", "content":"Pixel angekommen."}}],
        "usage":{"prompt_tokens":2,"completion_tokens":1}}})
}

/// Kontaktdaten und Anfragen des vorhandenen Loopback-Fakes liegen im Testordner.
fn anbieter(ort: &Path, antworten: &[Value]) -> (Fake, String) {
    let skript = ort.join("antwort.jsonl");
    let port = ort.join("port");
    let zeilen: String = antworten.iter().map(|a| format!("{a}\n")).collect();
    fs::write(&skript, zeilen).unwrap();
    let fake = Fake(
        Command::new(gemeinsam::hilfsbinary("fakeanbieter"))
            .args([skript, ort.join("anfragen.jsonl"), port.clone()])
            .spawn()
            .unwrap(),
    );
    let ende = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(inhalt) = fs::read_to_string(&port)
            && let Ok(port) = inhalt.trim().parse::<u16>()
        {
            return (fake, format!("http://127.0.0.1:{port}"));
        }
        assert!(Instant::now() < ende, "Fake-Anbieter ohne Port");
        thread::sleep(Duration::from_millis(20));
    }
}

struct Terminal(PathBuf);

impl Terminal {
    /// Auch der separate tmux-Server bekommt nur die isolierte Testumgebung.
    fn befehl(&self) -> Command {
        let mut cmd = Command::new("/usr/bin/env");
        cmd.args(["-i", "PATH=/usr/bin", "LANG=C.UTF-8", "SHELL=/bin/sh"])
            .arg(format!("HOME={}", self.0.display()))
            .args(["tmux", "-f", "/dev/null", "-S"])
            .arg(self.0.join("tmux.sock"));
        cmd
    }

    fn aktion(&self, args: &[&str]) -> String {
        let aus = self.befehl().args(args).output().unwrap();
        assert!(
            aus.status.success(),
            "tmux {args:?}: {}",
            String::from_utf8_lossy(&aus.stderr)
        );
        String::from_utf8(aus.stdout).unwrap()
    }

    #[track_caller]
    fn warte(&self, pruefen: impl Fn(&str) -> bool) -> String {
        let ende = Instant::now() + Duration::from_secs(30);
        loop {
            let bild = self.aktion(&["capture-pane", "-p"]);
            if pruefen(&bild) {
                return bild;
            }
            assert!(Instant::now() < ende, "Unerwarteter Bildschirm:\n{bild}");
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn groesse(&self, x: &str, y: &str) {
        self.aktion(&["resize-window", "-x", x, "-y", y]);
    }

    fn zeile(&self, inhalt: &str) {
        self.aktion(&["send-keys", "-l", inhalt]);
        self.aktion(&["send-keys", "Enter"]);
    }

    fn starten(&self, url: &str, cwd: &Path, clip: &Path, args: &[&str]) {
        self.starten_mit_umgebung(url, cwd, clip, args, &[]);
    }

    fn starten_mit_umgebung(
        &self,
        url: &str,
        cwd: &Path,
        clip: &Path,
        args: &[&str],
        umgebung: &[(&str, &Path)],
    ) {
        let home = self.0.join("home");
        fs::create_dir_all(&home).unwrap();
        let mut chat = gemeinsam::kalnor_befehl_leer();
        chat.env("KALNOR_DATA", self.0.join("daten"))
            .env("HOME", &home)
            .env("KALNOR_CONFIG", home.join(".config/kalnor"))
            .env("KALNOR_PROVIDER_BASE_URL", url)
            .env("DEEPSEEK_API_KEY", "synthetischer-testschluessel")
            .env("PATH", format!("{}:/usr/bin", clip.display()))
            .env("TMPDIR", self.0.join("temp"))
            .env("NO_COLOR", "1")
            .args(args);
        for (name, pfad) in umgebung {
            chat.env(name, pfad);
        }
        let mut start = self.befehl();
        start
            .args(["new-session", "-d", "-x", "140", "-y", "40", "-c"])
            .arg(cwd)
            .arg("/usr/bin/env");
        for (name, wert) in chat.get_envs() {
            if let Some(wert) = wert {
                let mut zuweisung = name.to_os_string();
                zuweisung.push("=");
                zuweisung.push(wert);
                start.arg(zuweisung);
            }
        }
        let binary = std::env::var_os("KALNOR_TEST_BINARY").map_or_else(
            || PathBuf::from(chat.get_program()),
            |pfad| {
                let pfad = PathBuf::from(pfad);
                assert!(
                    pfad.is_absolute(),
                    "KALNOR_TEST_BINARY braucht einen absoluten Pfad"
                );
                fs::canonicalize(pfad).expect("KALNOR_TEST_BINARY nicht gefunden")
            },
        );
        let aus = start.arg(binary).args(chat.get_args()).output().unwrap();
        assert!(
            aus.status.success(),
            "{}",
            String::from_utf8_lossy(&aus.stderr)
        );
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.befehl().arg("kill-server").output();
    }
}

/// Der Zaehler muss am Platz der Warteliste stehen, auch wenn der Verlauf denselben Text nennt.
fn warteliste(bild: &str, stand: usize, breit: bool) -> bool {
    bild.lines().enumerate().any(|(y, zeile)| {
        let zeile = zeile.to_lowercase();
        let Some(x) = zeile.rfind("queue ") else {
            return false;
        };
        let raster_x = zeile[..x].chars().count();
        let inhalt = zeile[x..].split_whitespace().collect::<String>();
        let richtige_position = if breit {
            raster_x >= 70 && y < 8
        } else {
            raster_x < 8 && y >= bild.lines().count().saturating_sub(9)
        };
        richtige_position && inhalt.starts_with(&format!("queue{stand}/10"))
    })
}

fn ohne_warteliste(bild: &str) -> bool {
    !bild.lines().any(|z| z.contains('│')) && !bild.lines().take(6).any(|z| z.contains("Queue "))
}

/// Inhalt der Seitenleiste im 140-Spalten-Fenster, ohne Verweise auf ältere Zustände im Verlauf.
fn seitenspalte(bild: &str) -> String {
    bild.lines()
        .filter_map(|z| z.split_once('│'))
        .map(|(_, rest)| format!("{rest}\n"))
        .collect()
}

/// tmux rekonstruiert mit -e die tatsächlich sichtbaren SGR-Attribute der Zellen.
fn farbige_zellen(terminal: &Terminal) -> bool {
    let capture = terminal.aktion(&["capture-pane", "-ep"]);
    capture.split("\x1b[").skip(1).any(|s| {
        let parameter = s.trim_start_matches(|c: char| c.is_ascii_digit() || c == ';');
        parameter.starts_with('m')
            && s[..s.len() - parameter.len()]
                .split(';')
                .filter_map(|p| p.parse::<u16>().ok())
                .any(|p| matches!(p, 30..=38 | 40..=48 | 90..=97 | 100..=107))
    })
}

fn ist_bereit(bild: &str) -> bool {
    bild.to_lowercase().contains("ready")
        && bild
            .lines()
            .rev()
            .skip(2)
            .take(4)
            .any(|z| z.starts_with("› "))
}

fn clipboard_mit_png(clipboard: &Path) -> PathBuf {
    let png = clipboard.join("auswahl.png");
    fs::write(&png, STANDARD.decode(PNG).unwrap()).unwrap();
    let lesen = clipboard.join("wl-paste");
    fs::write(&lesen, "#!/usr/bin/python3\nimport sys\nfrom pathlib import Path\nsys.stdout.buffer.write(Path(__file__).with_name('auswahl.png').read_bytes())\n").unwrap();
    fs::set_permissions(&lesen, fs::Permissions::from_mode(0o700)).unwrap();
    symlink("/usr/bin/false", clipboard.join("xclip")).unwrap();
    png
}

#[test]
#[ignore = "interaktiver Linux-Test mit tmux und bwrap"]
fn start_entwurf_abbruch_und_bildversand() {
    let ort = tempfile::tempdir().unwrap();
    let cwd = ort.path().join("arbeitsordner");
    let clipboard = ort.path().join("clipboard");
    let temp = ort.path().join("temp");
    for pfad in [&cwd, &clipboard, &temp] {
        fs::create_dir(pfad).unwrap();
    }
    let png = clipboard_mit_png(&clipboard);
    let lange_antwort = (1..=30)
        .map(|i| format!("Scrollzeile {i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (_fake, url) = anbieter(
        ort.path(),
        &[
            pixelantwort(),
            pixelantwort(),
            json!({"status":200, "body":{"id":"scroll", "model":"deepseek-flash",
                "choices":[{"message":{"role":"assistant", "content": lange_antwort}}],
                "usage":{"prompt_tokens":2,"completion_tokens":30}}}),
        ],
    );
    let anfragen = ort.path().join("anfragen.jsonl");
    {
        let standard = Terminal(ort.path().to_owned());
        standard.starten(&url, &cwd, &clipboard, &[]);
        let bild = standard.warte(|bild| ohne_warteliste(bild) && ist_bereit(bild));
        assert!(
            bild.lines().take(3).any(|z| z.contains("K  KALNOR")),
            "{bild}"
        );
        assert!(
            bild.contains("arbeitsordner")
                && bild.contains("access: read")
                && bild.contains("/clear"),
            "{bild}"
        );
        assert!(fs::read(&anfragen).unwrap().is_empty());
    }

    let terminal = Terminal(ort.path().to_owned());
    terminal.starten(
        &url,
        &cwd,
        &clipboard,
        &[
            "chat",
            "--backend",
            "deepseek",
            "--model",
            "deepseek-flash",
            "--stream=never",
        ],
    );

    let start = terminal.warte(|bild| ohne_warteliste(bild) && ist_bereit(bild));
    assert!(
        start
            .lines()
            .rev()
            .take(3)
            .any(|zeile| zeile.contains("access: read") && zeile.contains("deepseek-flash"))
    );
    terminal.aktion(&["send-keys", "C-v"]);
    terminal.warte(|bild| bild.contains("[Image #1]") && ohne_warteliste(bild));
    // First Ctrl+C clears non-empty draft in idle mode; second warns about exiting.
    terminal.aktion(&["send-keys", "C-c"]);
    terminal.warte(|bild| !bild.contains("[Image #1]") && bild.contains("Draft cleared"));
    terminal.aktion(&["send-keys", "C-c"]);
    terminal.warte(|bild| bild.contains("press Ctrl+C again"));
    assert!(fs::read(&anfragen).unwrap().is_empty());
    let ledger = SqliteLedger::oeffnen(ort.path().join("daten/ledger.sqlite")).unwrap();
    assert!(ledger.lauf_ids().unwrap().is_empty());
    assert_eq!(
        fs::read_dir(&temp).unwrap().count(),
        0,
        "abgebrochener Anhang"
    );

    // Ein kaputter Clipboard-Inhalt erhaelt den Entwurf und erlaubt einen zweiten Versuch.
    fs::write(&png, b"kein PNG").unwrap();
    terminal.aktion(&["send-keys", "-l", "Entwurf"]);
    terminal.aktion(&["send-keys", "C-v"]);
    terminal.warte(|bild| bild.contains("Entwurf") && bild.to_lowercase().contains("png"));
    assert!(fs::read_dir(&temp).unwrap().next().is_none());
    fs::write(&png, STANDARD.decode(PNG).unwrap()).unwrap();

    // Nach dem Entfernen der Marke darf ein normaler Textauftrag kein Bild mitnehmen.
    terminal.aktion(&["send-keys", "C-v"]);
    terminal.warte(|bild| bild.contains("[Image #1]"));
    terminal.aktion(&["send-keys", "C-u"]);
    terminal.aktion(&["send-keys", "-l", "Nur Beschreibung"]);
    terminal.warte(|bild| bild.contains("Nur Beschreibung") && !bild.contains("[Image #1]"));
    terminal.aktion(&["send-keys", "Enter"]);
    terminal.warte(|bild| bild.contains("Pixel angekommen.") && ist_bereit(bild));

    terminal.aktion(&["send-keys", "C-v"]);
    terminal.warte(|bild| bild.contains("[Image #1]"));
    terminal.aktion(&["send-keys", "-l", "Welche Farbe"]);
    terminal.warte(|bild| {
        bild.lines()
            .any(|z| z.contains("[Image #1]") && z.contains("Welche Farbe"))
    });
    // Rapid resize stress must preserve draft text cleanly without blanking or overlap.
    for (x, y) in [("80", "24"), ("110", "30"), ("60", "18"), ("140", "40")] {
        terminal.groesse(x, y);
        terminal.warte(|bild| {
            ohne_warteliste(bild)
                && bild.contains("K  KALNOR")
                && bild
                    .lines()
                    .any(|z| z.contains("[Image #1]") && z.contains("Welche Farbe"))
        });
    }
    // Ctrl+L forces a clean redraw while keeping draft and visible history intact.
    terminal.aktion(&["send-keys", "C-l"]);
    terminal.warte(|bild| {
        bild.contains("K  KALNOR")
            && bild.contains("Pixel angekommen.")
            && bild
                .lines()
                .any(|z| z.contains("[Image #1]") && z.contains("Welche Farbe"))
    });
    terminal.aktion(&["send-keys", "-l", " hat der Pixel?"]);
    assert_eq!(fs::read_to_string(&anfragen).unwrap().lines().count(), 1);
    terminal.aktion(&["send-keys", "Enter"]);
    terminal.warte(|bild| bild.matches("Pixel angekommen.").count() == 2 && ist_bereit(bild));

    let anfragen: Vec<Value> = fs::read_to_string(anfragen)
        .unwrap()
        .lines()
        .map(|z| serde_json::from_str(z).unwrap())
        .collect();
    assert_eq!(anfragen.len(), 2);
    assert_eq!(ledger.lauf_ids().unwrap().len(), 2);
    assert!(!anfragen[0].to_string().contains("data:image/"));
    let nachricht = anfragen[1]["body"]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    let inhalt = nachricht["content"].as_array().unwrap();
    assert_eq!(
        inhalt
            .iter()
            .filter(|teil| teil["type"] == "image_url")
            .count(),
        1
    );
    assert!(
        inhalt
            .iter()
            .any(|teil| teil["image_url"]["url"] == format!("data:image/png;base64,{PNG}"))
    );
    assert!(inhalt.iter().any(|teil| {
        teil["text"]
            .as_str()
            .is_some_and(|t| t.contains("Welche Farbe hat der Pixel?"))
    }));
    assert_eq!(fs::read_dir(&temp).unwrap().count(), 0, "gesendeter Anhang");
    terminal.zeile("/changes");
    terminal.warte(|b| ohne_warteliste(b) && b.to_lowercase().contains("no workcopy"));
    terminal.groesse("80", "24");
    terminal.warte(|b| ohne_warteliste(b) && ist_bereit(b));
    terminal.zeile("Zeige Scrolltext");
    let ende = "Scrollzeile 30";
    terminal.warte(|b| b.contains(ende) && ist_bereit(b));
    terminal.aktion(&["send-keys", "-l", "Scrollprobe"]);
    terminal.aktion(&["send-keys", "PageUp"]);
    terminal.warte(|b| ohne_warteliste(b) && b.contains("Scrollprobe") && !b.contains(ende));
    terminal.aktion(&["send-keys", "PageDown"]);
    terminal.warte(|b| ohne_warteliste(b) && b.contains("Scrollprobe") && b.contains(ende));
}

/// Verzögert jeden SSE-Rahmen. Während des ersten Texts ist der Lauf sicher noch aktiv.
fn strom(inhalt: &str, pause: u64) -> Value {
    let chunk = |delta: Value, grund: Value| {
        json!({"id":"strom", "model":"deepseek-flash",
               "choices":[{"index":0,"delta":delta,"finish_reason":grund}]})
    };
    json!({"status":200, "chunk_delay_ms":pause, "stream":[
        chunk(json!({"role":"assistant","content":inhalt}), Value::Null),
        chunk(json!({"content":" Schluss."}), Value::Null),
        chunk(json!({}), json!("stop")),
        {"id":"strom","model":"deepseek-flash","choices":[],
         "usage":{"prompt_tokens":3,"completion_tokens":2}}
    ]})
}

#[test]
#[ignore = "interaktiver Linux-Test mit tmux und bwrap"]
fn warteliste_beim_sammeln_streamen_wechseln_und_stoppen() {
    let ort = tempfile::tempdir().unwrap();
    let cwd = ort.path().join("arbeitsordner");
    fs::create_dir(&cwd).unwrap();
    fs::create_dir(ort.path().join("temp")).unwrap();
    // Der Live-Geheimnisfilter hält die letzten Wörter zurück. Die Markierungen
    // müssen schon vor Segmentende in der sichtbaren Ausgabe angekommen sein.
    let nachlauf = " Eins zwei drei vier fünf sechs sieben acht neun zehn.\n";
    let zeile = format!(
        "Live-Anfang {} \x1b[31mLive-Ende\x1b[0m\n{nachlauf}",
        "z".repeat(220)
    );
    let mut zweiter = strom(&format!("Zweiter-Liveteil.\n{nachlauf}"), 100);
    zweiter["haengen_nach"] = json!(2);
    let (_fake, url) = anbieter(ort.path(), &[strom(&zeile, 950), zweiter]);
    let anfragen = ort.path().join("anfragen.jsonl");
    let terminal = Terminal(ort.path().to_owned());
    terminal.starten(
        &url,
        &cwd,
        &cwd,
        &[
            "chat",
            "--backend",
            "deepseek",
            "--model",
            "deepseek-flash",
            "--stream=always",
        ],
    );
    terminal.warte(|b| ohne_warteliste(b) && ist_bereit(b));
    terminal.zeile("/queue");
    terminal.warte(|b| b.contains("Prompt 1"));
    let titel = format!("Zweiter 界e\u{301} {}", "Überprüfen ".repeat(15));
    for (n, auftrag) in ["Erster Auftrag", titel.as_str(), "Dritter bleibt offen"]
        .into_iter()
        .enumerate()
    {
        terminal.zeile(auftrag);
        terminal.warte(|b| warteliste(b, n + 1, true));
    }
    terminal.groesse("80", "15");
    terminal.warte(|b| {
        warteliste(b, 3, false)
            && b.lines()
                .any(|z| z.contains("Queue") && z.contains("Erster Auftrag"))
    });
    terminal.groesse("140", "40");
    terminal.warte(|b| warteliste(b, 3, true) && seitenspalte(b).contains("Dritter bleibt offen"));
    assert!(fs::read(&anfragen).unwrap().is_empty());
    terminal.aktion(&["send-keys", "Enter"]);
    let lauf = terminal
        .warte(|b| warteliste(b, 2, true) && b.contains("Live-Anfang") && b.contains("Live-Ende"));
    assert!(
        !farbige_zellen(&terminal),
        "NO_COLOR und Modelltext dürfen keine Zelle einfärben"
    );
    let rechts = seitenspalte(&lauf);
    assert!(
        rechts.contains("Zweiter 界") && rechts.contains("Dritter bleibt offen"),
        "{lauf}"
    );
    assert!(
        !rechts.contains("Erster Auftrag") && !rechts.contains("zzzz"),
        "{lauf}"
    );
    assert!(lauf.contains("1/3") && lauf.contains("Ctrl+C"), "{lauf}");
    terminal.groesse("80", "24");
    terminal.warte(|b| warteliste(b, 2, false) && b.contains("Zweiter 界"));
    terminal.warte(|b| {
        warteliste(b, 1, false)
            && b.contains("Zweiter-Liveteil")
            && b.contains("Dritter bleibt offen")
    });
    terminal.groesse("140", "40");
    terminal.warte(|b| warteliste(b, 1, true) && b.contains("2/3"));
    terminal.aktion(&["send-keys", "C-c"]);
    terminal.warte(|b| {
        warteliste(b, 1, true)
            && seitenspalte(b).to_lowercase().contains("not started")
            && b.contains("Dritter bleibt offen")
    });
    assert_eq!(fs::read_to_string(&anfragen).unwrap().lines().count(), 2);
    let ledger = SqliteLedger::oeffnen(ort.path().join("daten/ledger.sqlite")).unwrap();
    assert_eq!(ledger.lauf_ids().unwrap().len(), 2);
    terminal.zeile("/new");
    terminal.warte(|b| ohne_warteliste(b) && b.contains("New conversation."));
    // Lokaler Fehler vor dem Start eines Laufs: kein weiterer Provider-Request, Rest bleibt sichtbar.
    terminal.zeile("/queue");
    terminal.warte(|b| b.contains("Prompt 1"));
    terminal.zeile("Lies @../ausserhalb");
    terminal.warte(|b| warteliste(b, 1, true));
    terminal.zeile("Reserve nach Fehler");
    terminal.warte(|b| warteliste(b, 2, true));
    terminal.aktion(&["send-keys", "Enter"]);
    terminal.warte(|b| {
        warteliste(b, 1, true)
            && seitenspalte(b).to_lowercase().contains("not started")
            && b.contains("Reserve nach Fehler")
    });
    assert_eq!(fs::read_to_string(&anfragen).unwrap().lines().count(), 2);
    assert_eq!(ledger.lauf_ids().unwrap().len(), 2);
}

#[test]
#[ignore = "interaktiver Linux-Test mit tmux und bwrap"]
fn lange_freigabe_zeigt_alle_argumente_vor_der_entscheidung() {
    let ort = tempfile::tempdir().unwrap();
    let cwd = ort.path().join("arbeitsordner");
    fs::create_dir(&cwd).unwrap();
    fs::create_dir(ort.path().join("temp")).unwrap();
    let (_, aufrufe) = chat_mcp::vorbereiten(ort.path());
    let ziel = format!("Anfang.A {} Ende.Z", "Abschnitt ".repeat(42));
    let argumente = json!({"inhalt":ziel}).to_string();
    let werkzeug = json!({"status":200, "body":{"id":"frage","model":"deepseek-flash",
        "choices":[{"message":{"role":"assistant","content":null,"tool_calls":[
            {"id":"call_1","type":"function","function":{"name":"mcp__fakemcp__schreiben","arguments":argumente}}
        ]}}],"usage":{"prompt_tokens":3,"completion_tokens":2}}});
    let (_fake, url) = anbieter(ort.path(), &[werkzeug, pixelantwort()]);
    let terminal = Terminal(ort.path().to_owned());
    terminal.starten(
        &url,
        &cwd,
        &cwd,
        &[
            "chat",
            "--backend",
            "deepseek",
            "--model",
            "deepseek-flash",
            "--access",
            "write",
            "--stream=never",
        ],
    );
    terminal.warte(|b| ohne_warteliste(b) && ist_bereit(b));
    terminal.zeile("/mcp fakemcp");
    terminal.warte(|b| b.contains("[read]"));
    terminal.zeile("/mcp write fakemcp");
    terminal.warte(|b| b.contains("[write]"));
    terminal.zeile("/queue");
    terminal.warte(|b| b.contains("Prompt 1"));
    terminal.zeile("Stelle eine synthetische Schreibanfrage.");
    terminal.warte(|b| warteliste(b, 1, true));
    terminal.zeile("Nach unterbrochener Freigabe offenhalten");
    terminal.warte(|b| warteliste(b, 2, true));
    terminal.aktion(&["send-keys", "Enter"]);
    let frage = terminal.warte(|b| b.contains("? [y/N]"));
    assert!(frage.contains("fakemcp.schreiben"), "{frage}");
    let sichtbar: String = frage.split_whitespace().collect();
    let beweis: String = ziel.split_whitespace().collect();
    assert!(
        sichtbar.contains(&beweis),
        "Unvollständige Freigabe:\n{frage}"
    );
    terminal.aktion(&["send-keys", "C-c"]);
    terminal.warte(|b| {
        let liste = seitenspalte(b);
        warteliste(b, 1, true)
            && liste.contains("Not started")
            && liste.contains("Nach unterbrochener Freigabe")
    });
    let ledger = SqliteLedger::oeffnen(ort.path().join("daten/ledger.sqlite")).unwrap();
    assert_eq!(ledger.lauf_ids().unwrap().len(), 1);
    assert!(!aufrufe.exists() || fs::read(&aufrufe).unwrap().is_empty());
}

/// Der echte MCP-Unterprozess schreibt beim Lesen ins synthetische Protokoll.
/// Die FIFO blockiert bis zum Öffnen im Test. So liegen Tastatureingaben
/// garantiert zwischen dauerhaftem ToolCall und tatsächlichem ToolResult.
struct WerkzeugChat {
    terminal: Terminal,
    _anbieter: Fake,
    ort: tempfile::TempDir,
    protokoll: PathBuf,
    ledger: SqliteLedger,
}

fn werkzeugantwort(name: &str) -> Value {
    json!({"status":200, "body":{"id":"antwort","model":"deepseek-flash",
        "choices":[{"message":{"role":"assistant","content":null,"tool_calls":[
            {"id":name,"type":"function","function":{
                "name":format!("mcp__fakemcp__{name}"),"arguments":"{}"}}
        ]}}],"usage":{"prompt_tokens":3,"completion_tokens":2}}})
}

impl WerkzeugChat {
    fn starten(folge: &[Value]) -> Self {
        let ort = tempfile::tempdir().unwrap();
        let cwd = ort.path().join("arbeitsordner");
        fs::create_dir(&cwd).unwrap();
        fs::create_dir(ort.path().join("temp")).unwrap();
        let (_, protokoll) = chat_mcp::vorbereiten(ort.path());
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            &protokoll,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .unwrap();
        let mut antworten = vec![werkzeugantwort("lesen")];
        antworten.extend_from_slice(folge);
        let (anbieter, url) = anbieter(ort.path(), &antworten);
        let terminal = Terminal(ort.path().to_owned());
        terminal.starten(
            &url,
            &cwd,
            &cwd,
            &[
                "chat",
                "--backend",
                "deepseek",
                "--model",
                "deepseek-flash",
                "--access",
                "write",
                "--stream=never",
            ],
        );
        terminal.warte(|b| ohne_warteliste(b) && ist_bereit(b));
        terminal.zeile("/mcp fakemcp");
        terminal.warte(|b| b.contains("[read]"));
        terminal.zeile("/mcp write fakemcp");
        terminal.warte(|b| b.contains("[write]"));
        terminal.zeile("Lies das Testprotokoll.");
        terminal.warte(|_| {
            fs::metadata(ort.path().join("anfragen.jsonl"))
                .unwrap()
                .len()
                > 0
        });
        let ledger =
            SqliteLedger::oeffnen_nur_lesen(ort.path().join("daten/ledger.sqlite")).unwrap();
        terminal.warte(|_| {
            let ids = ledger.lauf_ids().unwrap();
            ids.first().is_some_and(|id| {
                let daten = ledger.ereignisse(id).unwrap();
                daten.iter().any(|e| matches!(&e.payload, Payload::ToolCall(t) if t.name == "mcp__fakemcp__lesen"))
                    && !daten.iter().any(|e| matches!(e.payload, Payload::ToolResult(_)))
            })
        });
        Self {
            terminal,
            _anbieter: anbieter,
            ort,
            protokoll,
            ledger,
        }
    }

    fn werkzeug_weiter(&self) -> fs::File {
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.protokoll)
            .unwrap()
    }

    fn nutzeranfragen(&self) -> Vec<String> {
        let cwd = self.ort.path().join("arbeitsordner");
        let kontext = format!("Arbeitsverzeichnis: {}\n\n", cwd.display());
        fs::read_to_string(self.ort.path().join("anfragen.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|zeile| {
                let r: Value = serde_json::from_str(zeile).unwrap();
                let m = r["body"]["messages"].as_array().unwrap().last().unwrap();
                (m["role"] == "user").then(|| {
                    let prompt = m["content"].as_str().unwrap();
                    prompt.strip_prefix(&kontext).unwrap_or(prompt).to_owned()
                })
            })
            .collect()
    }
}

/// Nur die editierbare Zeile prüfen. Wortgleiches im Verlauf, in der
/// Queue oder im Hilfetext reicht als Nachweis eines aktiven Entwurfs nicht aus.
fn entwurf_sichtbar(bild: &str, text: &str) -> bool {
    bild.lines().rev().skip(2).take(4).any(|z| z.contains(text))
}

#[test]
#[ignore = "interaktiver Linux-Test mit tmux und bwrap"]
fn werkzeug_prompt_editiert_live_und_startet_fifo_einmal() {
    let mut zweite_antwort = pixelantwort();
    zweite_antwort["delay_ms"] = json!(1500);
    let chat = WerkzeugChat::starten(&[
        pixelantwort(),
        zweite_antwort,
        pixelantwort(),
        pixelantwort(),
    ]);
    let t = &chat.terminal;
    t.aktion(&["send-keys", "Enter"]);
    t.aktion(&["send-keys", "-l", "Folge 13"]);
    t.warte(|b| entwurf_sichtbar(b, "Folge 13") && warteliste(b, 0, true));
    let cursor = || {
        t.aktion(&["display-message", "-p", "#{cursor_x}"])
            .trim()
            .parse::<usize>()
            .unwrap()
    };
    let x = cursor();
    t.aktion(&["send-keys", "Left"]);
    t.warte(|_| cursor() + 1 == x);
    t.aktion(&["send-keys", "-l", "2"]);
    t.warte(|b| entwurf_sichtbar(b, "Folge 123"));
    t.aktion(&["send-keys", "Enter"]);
    t.warte(|b| warteliste(b, 1, true) && seitenspalte(b).contains("Folge 123"));
    t.zeile("Folge zwei");
    t.warte(|b| warteliste(b, 2, true) && seitenspalte(b).contains("Folge zwei"));
    t.aktion(&["send-keys", "-l", "Entwurf für später"]);
    t.aktion(&["send-keys", "Left"]);
    t.warte(|b| entwurf_sichtbar(b, "Entwurf für später"));
    assert_eq!(chat.nutzeranfragen(), ["Lies das Testprotokoll."]);
    let _leser = chat.werkzeug_weiter();
    t.warte(|b| warteliste(b, 1, true) && entwurf_sichtbar(b, "Entwurf für später"));
    t.warte(|b| ohne_warteliste(b) && ist_bereit(b) && entwurf_sichtbar(b, "Entwurf für später"));
    assert_eq!(
        chat.nutzeranfragen(),
        ["Lies das Testprotokoll.", "Folge 123", "Folge zwei"]
    );
    // Position vor dem letzten Zeichen blieb beim Wechsel zurück in den Leerlauf erhalten.
    t.aktion(&["send-keys", "-l", "!"]);
    t.warte(|b| entwurf_sichtbar(b, "Entwurf für späte!r"));
    t.aktion(&["send-keys", "End"]);
    t.zeile(" senden");
    t.warte(|b| ist_bereit(b) && chat.nutzeranfragen().len() == 4);
    let ids = chat.ledger.lauf_ids().unwrap();
    assert_eq!(ids.len(), 4);
    let auftraege: std::collections::BTreeMap<_, _> = ids
        .iter()
        .map(|id| {
            let events = chat.ledger.ereignisse(id).unwrap();
            let auftrag = events
                .iter()
                .find_map(|e| match &e.payload {
                    Payload::TaskSubmitted(a) => Some(a),
                    _ => None,
                })
                .unwrap();
            (
                auftrag.prompt.clone(),
                (id.as_str(), auftrag.parent_run_id.clone()),
            )
        })
        .collect();
    let mut vorgaenger = None;
    for prompt in chat.nutzeranfragen() {
        let (id, eltern) = &auftraege[&prompt];
        assert_eq!(eltern.as_deref(), vorgaenger);
        vorgaenger = Some(*id);
    }
    assert_eq!(
        chat.nutzeranfragen(),
        [
            "Lies das Testprotokoll.",
            "Folge 123",
            "Folge zwei",
            "Entwurf für späte!r senden"
        ]
    );
}

#[test]
#[ignore = "interaktiver Linux-Test mit tmux und bwrap"]
fn werkzeug_prompt_freigabe_verbraucht_keinen_entwurf() {
    let chat = WerkzeugChat::starten(&[werkzeugantwort("schreiben"), pixelantwort()]);
    let t = &chat.terminal;
    t.aktion(&["send-keys", "-l", "j"]);
    t.warte(|b| {
        b.lines()
            .rev()
            .skip(2)
            .take(4)
            .any(|z| z.trim_end().ends_with(" j"))
    });
    let _leser = chat.werkzeug_weiter();
    t.warte(|b| b.contains("? [y/N]"));
    let id = chat.ledger.lauf_ids().unwrap().pop().unwrap();
    let entscheidungen = || {
        chat.ledger
            .ereignisse(&id)
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.payload {
                Payload::ApprovalDecided(d) => Some((d.decision, d.decided_by)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(entscheidungen().is_empty());
    // Ab jetzt zeigt die reguläre Protokolldatei jeden tatsächlichen MCP-Aufruf.
    fs::remove_file(&chat.protokoll).unwrap();
    fs::write(&chat.protokoll, b"").unwrap();
    t.aktion(&["send-keys", "Enter"]);
    t.warte(|b| ist_bereit(b) && b.contains("Approval denied"));
    t.aktion(&["send-keys", "-l", "etzt"]);
    t.warte(|b| entwurf_sichtbar(b, "jetzt"));
    assert_eq!(
        entscheidungen(),
        [(FreigabeEntscheidung::Deny, "terminal".to_owned())]
    );
    assert!(fs::read(&chat.protokoll).unwrap().is_empty());
    assert_eq!(chat.nutzeranfragen(), ["Lies das Testprotokoll."]);
}

#[test]
#[ignore = "interaktiver Linux-Test mit tmux und bwrap"]
fn werkzeug_prompt_strg_c_stoppt_aktiven_auftrag_und_haelt_folge_an() {
    let chat = WerkzeugChat::starten(&[]);
    let t = &chat.terminal;
    t.zeile("Bleibt ausstehend");
    t.warte(|b| warteliste(b, 1, true));
    t.aktion(&["send-keys", "-l", "Privater Entwurf"]);
    t.warte(|b| entwurf_sichtbar(b, "Privater Entwurf"));
    t.aktion(&["send-keys", "C-c"]);
    t.warte(|b| {
        seitenspalte(b).contains("Not started")
            && warteliste(b, 1, true)
            && entwurf_sichtbar(b, "Privater Entwurf")
    });
    let ids = chat.ledger.lauf_ids().unwrap();
    assert_eq!(ids.len(), 1);
    let events = chat.ledger.ereignisse(&ids[0]).unwrap();
    assert!(events.iter().any(|e| matches!(&e.payload, Payload::RunFinished(f) if f.status == kalnor_protocol::ereignis::LaufEndStatus::Killed)));
    assert_eq!(chat.nutzeranfragen(), ["Lies das Testprotokoll."]);
}

#[test]
#[ignore = "interaktiver Linux-Test mit tmux und bwrap"]
fn werkzeug_prompt_elftes_enter_bei_zehn_wartenden_erhaelt_entwurf_und_cursor() {
    let chat = WerkzeugChat::starten(&[]);
    let t = &chat.terminal;
    let titel: Vec<_> = (1..=10).map(|i| format!("Reserviert {i:02}")).collect();
    for (i, eintrag) in titel.iter().enumerate() {
        t.zeile(eintrag);
        t.warte(|b| warteliste(b, i + 1, true));
    }
    t.aktion(&["send-keys", "-l", "Entwuf"]);
    t.aktion(&["send-keys", "Left", "Enter"]);
    let bild = t.warte(|b| {
        warteliste(b, 10, true) && b.contains("Queue full") && entwurf_sichtbar(b, "Entwuf")
    });
    let rechts = seitenspalte(&bild);
    assert_eq!(
        rechts
            .lines()
            .filter_map(|z| z.find("Reserviert").map(|i| z[i..].trim_end()))
            .collect::<Vec<_>>(),
        titel
    );
    t.aktion(&["send-keys", "-l", "r"]);
    t.warte(|b| entwurf_sichtbar(b, "Entwurf"));
    clipboard_mit_png(&chat.ort.path().join("arbeitsordner"));
    t.aktion(&["send-keys", "C-v", "Enter"]);
    let entwurf = "Entwur[Image #1] f";
    t.warte(|b| b.contains("Queue full") && entwurf_sichtbar(b, entwurf));
    t.aktion(&["send-keys", "C-c"]);
    t.warte(|b| {
        warteliste(b, 10, true)
            && seitenspalte(b).contains("Not started")
            && entwurf_sichtbar(b, entwurf)
    });
    assert_eq!(chat.nutzeranfragen(), ["Lies das Testprotokoll."]);
    assert_eq!(chat.ledger.lauf_ids().unwrap().len(), 1);
    // Nach der Übergabe an den Ruheprompt gehört das Bild noch diesem Entwurf.
    // Die Bytefolge im tatsächlich gesendeten Request belegt die Zuordnung.
    t.aktion(&["send-keys", "Enter"]);
    t.warte(|_| {
        fs::read_to_string(chat.ort.path().join("anfragen.jsonl"))
            .unwrap()
            .lines()
            .nth(1)
            .is_some_and(|anf| {
                let r: Value = serde_json::from_str(anf).unwrap();
                r["body"]["messages"].as_array().unwrap().last().unwrap()["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|teil| teil["image_url"]["url"] == format!("data:image/png;base64,{PNG}"))
            })
    });
}

/// Start und Stopp gehen durch den regulären F4-Pfad. Zwei Testprozesse ersetzen
/// Mikrofon und Decoder, der Test gibt die Erkennung bei bekannter Cursorposition frei.
#[test]
#[ignore = "interaktiver Linux-Test mit tmux und bwrap"]
fn f4_diktiert_am_cursor_in_ruhe_und_waehrend_eines_laufs() {
    let ort = tempfile::tempdir().unwrap();
    let dir = ort.path();
    let cwd = dir.join("arbeitsordner");
    fs::create_dir(&cwd).unwrap();
    fs::create_dir(dir.join("temp")).unwrap();
    let modell = dir.join("testmodell");
    fs::write(&modell, "synthetisch").unwrap();
    let aufnahme = dir.join("pw-record");
    let decoder = dir.join("whisper-cli");
    let bereit = dir.join("aufnahme-bereit");
    let weiter = dir.join("erkennung-weiter");
    fs::write(
        &aufnahme,
        r#"#!/usr/bin/python3
import sys, time
from pathlib import Path
sys.stdout.buffer.write(bytes([25, 1]) * 16000)
sys.stdout.flush()
Path(__file__).with_name("aufnahme-bereit").touch()
time.sleep(60)
"#,
    )
    .unwrap();
    fs::write(
        &decoder,
        r#"#!/usr/bin/python3
import sys, time
from pathlib import Path
wav = sys.stdin.buffer.read()
if wav[:4] != b"RIFF" or len(wav) != 32044:
    sys.exit(1)
while not Path(__file__).with_name("erkennung-weiter").exists():
    time.sleep(0.01)
print("gesprochen")
"#,
    )
    .unwrap();
    for pfad in [&aufnahme, &decoder] {
        fs::set_permissions(pfad, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut antwort = strom("Für den zweiten Entwurf bleibt der Lauf offen.", 10);
    antwort["haengen_nach"] = json!(1);
    let (_anbieter, url) = anbieter(dir, &[antwort]);
    let anfragen = dir.join("anfragen.jsonl");
    let t = Terminal(dir.to_owned());
    t.starten_mit_umgebung(
        &url,
        &cwd,
        dir,
        &[
            "chat",
            "--backend",
            "deepseek",
            "--model",
            "deepseek-flash",
            "--stream=always",
        ],
        &[
            ("KALNOR_WHISPER_BIN", &decoder),
            ("KALNOR_WHISPER_MODEL", &modell),
        ],
    );
    t.warte(|b| ohne_warteliste(b) && ist_bereit(b));
    t.aktion(&["send-keys", "-l", "vorX"]);
    t.aktion(&["send-keys", "Left", "F4"]);
    t.warte(|b| b.contains("Mic on") && bereit.is_file());
    t.aktion(&["send-keys", "Enter", "F4"]);
    t.warte(|b| b.contains("Recognizing speech"));
    t.aktion(&["send-keys", "-l", "ü"]);
    t.warte(|b| entwurf_sichtbar(b, "vorüX"));
    fs::write(&weiter, "").unwrap();
    t.warte(|b| entwurf_sichtbar(b, "vorügesprochenX") && !b.contains("Recognizing speech"));
    t.aktion(&["send-keys", "-l", "!"]);
    t.warte(|b| entwurf_sichtbar(b, "vorügesprochen!X"));
    assert!(fs::read(&anfragen).unwrap().is_empty());
    t.aktion(&["send-keys", "Enter"]);
    t.warte(|_| {
        fs::read_to_string(&anfragen)
            .unwrap()
            .contains("vorügesprochen!X")
    });
    fs::remove_file(&bereit).unwrap();
    fs::remove_file(&weiter).unwrap();

    // Ein verworfenes Diktat verändert den wartenden Folgeentwurf nicht.
    t.aktion(&["send-keys", "-l", "FolgeX"]);
    t.aktion(&["send-keys", "Left", "F4"]);
    t.warte(|b| b.contains("Mic on") && bereit.is_file());
    t.aktion(&["send-keys", "Escape"]);
    t.warte(|b| !b.contains("Mic on") && entwurf_sichtbar(b, "FolgeX"));
    fs::remove_file(&bereit).unwrap();
    t.aktion(&["send-keys", "F4"]);
    t.warte(|b| b.contains("Mic on") && bereit.is_file());
    t.aktion(&["send-keys", "F4"]);
    t.warte(|b| b.contains("Recognizing speech") && warteliste(b, 0, true));
    fs::write(&weiter, "").unwrap();
    t.warte(|b| entwurf_sichtbar(b, "FolgegesprochenX") && warteliste(b, 0, true));
    t.aktion(&["send-keys", "Enter"]);
    t.warte(|b| warteliste(b, 1, true) && seitenspalte(b).contains("FolgegesprochenX"));
    assert_eq!(fs::read_to_string(anfragen).unwrap().lines().count(), 1);
}

#[test]
#[ignore = "interaktiver Linux-Test mit tmux und bwrap"]
fn clear_cls_ctrl_l_und_overlay_picker() {
    let ort = tempfile::tempdir().unwrap();
    let cwd = ort.path().join("arbeitsordner");
    fs::create_dir(&cwd).unwrap();
    fs::create_dir(ort.path().join("temp")).unwrap();
    let (_fake, url) = anbieter(
        ort.path(),
        &[pixelantwort(), pixelantwort(), pixelantwort()],
    );
    let anfragen = ort.path().join("anfragen.jsonl");
    let t = Terminal(ort.path().to_owned());
    t.starten(
        &url,
        &cwd,
        &cwd,
        &[
            "chat",
            "--backend",
            "deepseek",
            "--model",
            "deepseek-flash",
            "--stream=never",
        ],
    );
    t.warte(|b| ohne_warteliste(b) && ist_bereit(b));

    // Send first prompt -> visible in history.
    t.zeile("First message");
    t.warte(|b| b.contains("Pixel angekommen.") && ist_bereit(b));

    // /cls clears screen ONLY, keeps conversation (follow-up has parent_run_id).
    t.zeile("/cls");
    t.warte(|b| !b.contains("Pixel angekommen.") && b.contains("conversation preserved"));
    t.zeile("After cls");
    t.warte(|b| b.contains("Pixel angekommen.") && ist_bereit(b));
    let ledger = SqliteLedger::oeffnen_nur_lesen(ort.path().join("daten/ledger.sqlite")).unwrap();
    let by_prompt = |text: &str| {
        let ids = ledger.lauf_ids().unwrap();
        ids.into_iter()
            .find_map(|id| {
                let evs = ledger.ereignisse(&id).unwrap();
                evs.into_iter().find_map(|e| match e.payload {
                    Payload::TaskSubmitted(a) if a.prompt == text => {
                        Some((id.clone(), a.parent_run_id))
                    }
                    _ => None,
                })
            })
            .unwrap()
    };
    let (id1, parent1) = by_prompt("First message");
    let (_, parent2) = by_prompt("After cls");
    assert_eq!(parent1, None);
    assert_eq!(parent2.as_deref(), Some(id1.as_str()));

    // Ctrl+L redraws without losing visible text.
    t.aktion(&["send-keys", "C-l"]);
    t.warte(|b| b.contains("K  KALNOR") && b.contains("Pixel angekommen."));

    // /model opens interactive overlay picker without polluting history; Esc closes cleanly.
    t.zeile("/model");
    t.warte(|b| b.contains("Select model") && b.contains("Filter:"));
    t.aktion(&["send-keys", "Escape"]);
    t.warte(|b| !b.contains("Select model") && b.contains("Pixel angekommen."));

    // /backend opens overlay picker, filters and selects cleanly.
    t.zeile("/backend");
    t.warte(|b| b.contains("Select backend") && b.contains("deepseek"));
    t.aktion(&["send-keys", "Escape"]);
    t.warte(|b| !b.contains("Select backend"));

    // /clear wipes screen AND starts a fresh conversation (no parent_run_id).
    t.zeile("/clear");
    t.warte(|b| !b.contains("Pixel angekommen.") && b.contains("New conversation."));
    t.zeile("After clear");
    t.warte(|b| b.contains("Pixel angekommen.") && ist_bereit(b));
    assert_eq!(ledger.lauf_ids().unwrap().len(), 3);
    let (_, parent3) = by_prompt("After clear");
    assert_eq!(parent3, None);
    assert_eq!(fs::read_to_string(anfragen).unwrap().lines().count(), 3);
}

#[test]
#[ignore = "interaktiver Linux-Test mit tmux und bwrap"]
fn live_select_box_fuer_slash_model_und_at_dateien() {
    let ort = tempfile::tempdir().unwrap();
    let cwd = ort.path().join("arbeitsordner");
    fs::create_dir(&cwd).unwrap();
    fs::create_dir(ort.path().join("temp")).unwrap();
    fs::write(cwd.join("notes.txt"), "hello select box").unwrap();
    let (_fake, url) = anbieter(ort.path(), &[]);
    let t = Terminal(ort.path().to_owned());
    t.starten(
        &url,
        &cwd,
        &cwd,
        &[
            "chat",
            "--backend",
            "deepseek",
            "--model",
            "deepseek-flash",
            "--stream=never",
        ],
    );
    t.warte(|b| ohne_warteliste(b) && ist_bereit(b));

    // Typing "/" opens docked Commands Select-Box above composer in natural order.
    t.aktion(&["send-keys", "-l", "/"]);
    t.warte(|b| b.contains("Commands (") && b.contains("/model") && b.contains("/backend"));

    // Filter to /clear and /cls, Down -> /cls, Enter executes /cls.
    t.aktion(&["send-keys", "-l", "cl"]);
    t.warte(|b| b.contains("Commands (1/2)") && b.contains("/clear") && b.contains("/cls"));
    t.aktion(&["send-keys", "Down"]);
    t.warte(|b| b.contains("Commands (2/2)"));
    t.aktion(&["send-keys", "Enter"]);
    t.warte(|b| b.contains("conversation preserved") && !b.contains("Commands ("));

    // Typing "/ac" + Tab expands to "/access " and opens Access Select-Box.
    t.aktion(&["send-keys", "-l", "/ac"]);
    t.warte(|b| b.contains("Commands (") && b.contains("/access"));
    t.aktion(&["send-keys", "Tab"]);
    t.warte(|b| b.contains("Access (") && b.contains("write"));
    t.aktion(&["send-keys", "-l", "w"]);
    t.warte(|b| b.contains("Access (1/1)") && b.contains("write"));
    t.aktion(&["send-keys", "Enter"]);
    t.warte(|b| b.contains("access: write") && !b.contains("Access ("));

    // Typing "@no" opens Files (@) Select-Box showing notes.txt; Tab inserts; Esc closes cleanly.
    t.aktion(&["send-keys", "-l", "Check @no"]);
    t.warte(|b| b.contains("Files (@) (") && b.contains("notes.txt"));
    t.aktion(&["send-keys", "Tab"]);
    t.warte(|b| entwurf_sichtbar(b, "Check @notes.txt") && !b.contains("Files (@) ("));

    // Re-open with "/" and dismiss with Esc without losing draft text.
    t.aktion(&["send-keys", "C-u"]);
    t.aktion(&["send-keys", "-l", "/mo"]);
    t.warte(|b| b.contains("Commands (") && b.contains("/model"));
    t.aktion(&["send-keys", "Escape"]);
    t.warte(|b| !b.contains("Commands (") && entwurf_sichtbar(b, "/mo"));
}

#[test]
#[ignore = "interaktiver Linux-Test mit tmux und bwrap"]
fn hilfe_dialog_scrollt_filtert_und_schliesst_mit_esc() {
    let ort = tempfile::tempdir().unwrap();
    let cwd = ort.path().join("arbeitsordner");
    fs::create_dir(&cwd).unwrap();
    fs::create_dir(ort.path().join("temp")).unwrap();
    let (_fake, url) = anbieter(ort.path(), &[]);
    let t = Terminal(ort.path().to_owned());
    t.starten(
        &url,
        &cwd,
        &cwd,
        &[
            "chat",
            "--backend",
            "deepseek",
            "--model",
            "deepseek-flash",
            "--stream=never",
        ],
    );
    t.warte(|b| ohne_warteliste(b) && ist_bereit(b));
    t.groesse("100", "20");
    t.warte(|b| ohne_warteliste(b) && ist_bereit(b));

    // /help opens centered scrollable overlay without polluting history.
    t.zeile("/help");
    t.warte(|b| b.contains("Help — Commands & Shortcuts") && b.contains("Commands"));
    t.aktion(&["send-keys", "End"]);
    t.warte(|b| b.contains("//text") && b.contains("Attachments & syntax"));

    // Live filter narrows to voice dictation shortcut.
    t.aktion(&["send-keys", "-l", "dict"]);
    t.warte(|b| b.contains("F4") && b.contains("Toggle voice dictation"));

    // Esc closes cleanly and leaves conversation area empty.
    t.aktion(&["send-keys", "Escape"]);
    t.warte(|b| !b.contains("Help — Commands & Shortcuts") && !b.contains("//text"));

    // F1 on empty prompt opens Help; picking /access pre-fills "/access " and opens Access box.
    t.aktion(&["send-keys", "F1"]);
    t.warte(|b| b.contains("Help — Commands & Shortcuts"));
    t.aktion(&["send-keys", "-l", "/access"]);
    t.warte(|b| b.contains("Tool access level"));
    t.aktion(&["send-keys", "Enter"]);
    t.warte(|b| {
        !b.contains("Help — Commands & Shortcuts")
            && entwurf_sichtbar(b, "/access")
            && b.contains("Access (")
    });
}
