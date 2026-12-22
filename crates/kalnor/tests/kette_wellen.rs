//! Integrationstests fuer Ticket-DAG-Wellenplanung, fokussierte Ticket-Ausfuehrung,
//! parallele Git-Worktree-Wellen mit deterministischem Merge, Pfadverstoss-Cleanup
//! und Wellen-Fortschritt in `kalnor chain status`.

mod gemeinsam;

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use kalnor_protokoll::RunId;
use serde_json::{Value, json};

const BWRAP: &str = "/usr/bin/bwrap";
const FRIST: Duration = Duration::from_secs(180);

fn umgebung_ok() -> bool {
    if !Path::new(BWRAP).is_file() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return false;
    }
    let probe = RunId::neu().unwrap();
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

struct Welt {
    _wurzel: tempfile::TempDir,
    daten: PathBuf,
    cwd: PathBuf,
    cache: PathBuf,
}

fn welt(mit_git: bool) -> Welt {
    let wurzel = tempfile::tempdir().unwrap();
    let daten = wurzel.path().join("daten");
    let cwd = wurzel.path().join("projekt");
    let cache = wurzel.path().join("cache");
    for ordner in [&daten, &cwd.join("src"), &cwd.join("docs"), &cache] {
        fs::create_dir_all(ordner).unwrap();
    }
    fs::set_permissions(&daten, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(cwd.join("README.md"), "readme\n").unwrap();
    fs::write(cwd.join("src/alt.rs"), "pub fn alt() {}\n").unwrap();
    if mit_git {
        git(&cwd, &["init", "-b", "main"]);
        git(&cwd, &["config", "user.name", "Test"]);
        git(&cwd, &["config", "user.email", "test@example.com"]);
        git(&cwd, &["add", "."]);
        git(&cwd, &["commit", "-m", "init"]);
    }
    Welt {
        cwd: fs::canonicalize(&cwd).unwrap(),
        daten,
        cache,
        _wurzel: wurzel,
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Nebenlaeufiger Mock-Provider fuer parallele Wellen-Tests: wertet den Prompt-Inhalt
/// (Planer, Ticket-ID, Reviewer) aus, sodass mehrere parallele Worker gleichzeitig
/// deterministische Antworten bekommen.
struct WellenMockServer {
    port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for WellenMockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn mock_server<F>(handler: F) -> WellenMockServer
where
    F: Fn(&Value) -> Value + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let handler = Arc::new(handler);
    let handle = thread::spawn(move || {
        for stream in listener.incoming() {
            if stop_bg.load(Ordering::Relaxed) {
                break;
            }
            let Ok(mut stream) = stream else {
                continue;
            };
            let h = handler.clone();
            thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                let Ok(body) = lese_http_body(&mut stream) else {
                    return;
                };
                let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let resp = h(&req);
                let text = serde_json::to_string(&resp).unwrap();
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    text.len(),
                    text
                );
                let _ = stream.write_all(http.as_bytes());
                let _ = stream.flush();
            });
        }
    });
    WellenMockServer {
        port,
        stop,
        handle: Some(handle),
    }
}

fn lese_http_body(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    let sep = b"\r\n\r\n";
    while !buf.windows(sep.len()).any(|w| w == sep) && buf.len() <= 256 * 1024 {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let pos = buf
        .windows(sep.len())
        .position(|w| w == sep)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "header end"))?;
    let kopf = String::from_utf8_lossy(&buf[..pos]).into_owned();
    let mut rest = buf[pos + 4..].to_vec();
    let len = kopf
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while rest.len() < len {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        rest.extend_from_slice(&chunk[..n]);
    }
    rest.truncate(len);
    Ok(rest)
}

fn antwort_json(message: Value) -> Value {
    static ZAEHLER: AtomicU64 = AtomicU64::new(1);
    let nr = ZAEHLER.fetch_add(1, Ordering::Relaxed);
    json!({
        "id": format!("wave-resp-{nr}"),
        "model": "deepseek-flash",
        "choices": [{"message": message}],
        "usage": {
            "prompt_tokens": 100,
            "prompt_cache_hit_tokens": 60,
            "prompt_cache_miss_tokens": 40,
            "completion_tokens": 20,
            "completion_tokens_details": {"reasoning_tokens": 0}
        }
    })
}

fn tool_write(pfad: &str, inhalt: &str) -> Value {
    antwort_json(json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{
            "id": "call_w",
            "type": "function",
            "function": {
                "name": "write_file",
                "arguments": json!({"path": pfad, "content": inhalt}).to_string()
            }
        }]
    }))
}

fn text_msg(text: &str) -> Value {
    antwort_json(json!({"role": "assistant", "content": text}))
}

fn hat_tool_ergebnis(req: &Value) -> bool {
    req["messages"]
        .as_array()
        .is_some_and(|msgs| msgs.iter().any(|m| m["role"] == "tool"))
}

fn ausfuehren(mut befehl: Command) -> Output {
    befehl
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let mut kind = befehl.spawn().unwrap();
    let ende = Instant::now() + FRIST;
    let status = loop {
        if let Some(s) = kind.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < ende, "kalnor ueberschritt die Frist");
        thread::sleep(Duration::from_millis(20));
    };
    let (mut o, mut e) = (String::new(), String::new());
    kind.stdout.take().unwrap().read_to_string(&mut o).unwrap();
    kind.stderr.take().unwrap().read_to_string(&mut e).unwrap();
    Output {
        status,
        stdout: o.into_bytes(),
        stderr: e.into_bytes(),
    }
}

fn text(o: &Output) -> String {
    format!(
        "exit: {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn run_id(o: &Output) -> String {
    for quelle in [&o.stdout, &o.stderr] {
        for zeile in String::from_utf8_lossy(quelle).lines() {
            if let Some(id) = zeile.strip_prefix("run: ") {
                return id.trim().to_owned();
            }
        }
    }
    panic!("keine run-Zeile\n{}", text(o));
}

fn chain_befehl(w: &Welt, port: u16, zusatz: &[&str], auftrag: &str) -> Command {
    let mut b = gemeinsam::kalnor_befehl();
    b.env("KALNOR_DATA", &w.daten)
        .env("XDG_CACHE_HOME", &w.cache)
        .env(
            "KALNOR_PROVIDER_BASE_URL",
            format!("http://127.0.0.1:{port}"),
        )
        .env("DEEPSEEK_API_KEY", "testschluessel-wellen")
        .args(["chain", "run", "--cwd"])
        .arg(&w.cwd)
        .args(["--class", "external"])
        .args(["--plan", "deepseek:deepseek-flash"])
        .args(["--implement", "deepseek:deepseek-flash"])
        .args(["--review", "deepseek:deepseek-pro"])
        .args(["--route", "fixed"])
        .args(["--max-steps", "10"])
        .args(zusatz)
        .arg("--")
        .arg(auftrag);
    b
}

fn cli(w: &Welt, args: &[&str]) -> Output {
    let mut b = gemeinsam::kalnor_befehl();
    b.env("KALNOR_DATA", &w.daten)
        .env("XDG_CACHE_HOME", &w.cache)
        .args(args);
    ausfuehren(b)
}

#[test]
fn parallele_git_worktree_welle_und_folge_welle_mit_chain_status() {
    if !umgebung_ok() {
        return;
    }
    let w = welt(true);
    let plan_doc = json!({
        "schema_version": 0,
        "titel": "Drei-Ticket-Wellenplan",
        "ziel": "Zwei parallele Module und eine abschliessende Doku erstellen",
        "annahmen": [],
        "tickets": [
            {
                "id": "T1",
                "titel": "Modul A",
                "ziel": "src/a.rs anlegen",
                "kriterien": ["src/a.rs existiert"],
                "prioritaet": 1,
                "abhaengig_von": [],
                "source_ref": null,
                "evidence_requirements": [{"kind": "source", "source_paths": ["src/a.rs"]}],
                "execution": {"kind": "code_change", "write_paths": ["src/a.rs"], "existing_work_item_id": null}
            },
            {
                "id": "T2",
                "titel": "Modul B",
                "ziel": "src/b.rs anlegen",
                "kriterien": ["src/b.rs existiert"],
                "prioritaet": 1,
                "abhaengig_von": [],
                "source_ref": null,
                "evidence_requirements": [{"kind": "source", "source_paths": ["src/b.rs"]}],
                "execution": {"kind": "code_change", "write_paths": ["src/b.rs"], "existing_work_item_id": null}
            },
            {
                "id": "T3",
                "titel": "Zusammenfassung",
                "ziel": "docs/summary.md anlegen",
                "kriterien": ["docs/summary.md existiert"],
                "prioritaet": 2,
                "abhaengig_von": ["T1", "T2"],
                "source_ref": null,
                "evidence_requirements": [{"kind": "source", "source_paths": ["docs/summary.md"]}],
                "execution": {"kind": "code_change", "write_paths": ["docs"], "existing_work_item_id": null}
            }
        ]
    });
    let review_doc = json!({
        "plan_covers_request": true,
        "criteria": [
            {"ticket_id": "T1", "index": 0, "verdict": "satisfied", "reason": "a.rs da"},
            {"ticket_id": "T2", "index": 0, "verdict": "satisfied", "reason": "b.rs da"},
            {"ticket_id": "T3", "index": 0, "verdict": "satisfied", "reason": "summary.md da"}
        ],
        "findings": []
    });

    let server = mock_server(move |req| {
        let raw = req.to_string();
        if raw.contains("You are the PLANNER") {
            return text_msg(&format!("```json\n{}\n```", plan_doc));
        }
        if raw.contains("independent REVIEWER") {
            return text_msg(&review_doc.to_string());
        }
        if hat_tool_ergebnis(req) {
            return text_msg("ticket abgeschlossen");
        }
        if raw.contains("Ticket ID: T1") {
            return tool_write("src/a.rs", "pub fn a() -> u32 { 1 }\n");
        }
        if raw.contains("Ticket ID: T2") {
            return tool_write("src/b.rs", "pub fn b() -> u32 { 2 }\n");
        }
        if raw.contains("Ticket ID: T3") {
            return tool_write("docs/summary.md", "# Summary A+B\n");
        }
        text_msg("unerwartete anfrage")
    });

    let out = ausfuehren(chain_befehl(
        &w,
        server.port,
        &[
            "--check-json",
            r#"["/bin/sh","-c","test -f src/a.rs && test -f src/b.rs && test -f docs/summary.md"]"#,
        ],
        "Erstelle Modul A, Modul B und Summary",
    ));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));

    let kette = run_id(&out);

    // Basis-Repo wurde nicht direkt veraendert und keine Temp-Branches bleiben zurueck.
    assert!(!w.cwd.join("src/a.rs").exists());
    assert!(!w.cwd.join("src/b.rs").exists());
    assert!(!w.cwd.join("docs/summary.md").exists());
    let branches = git(&w.cwd, &["branch", "--list", "kalnor/*"]);
    assert!(branches.is_empty(), "Temp-Branches geblieben: {branches}");

    // `chain status --json` zeigt beide Wellen und den Ticket-Fortschritt.
    let s_json_out = cli(&w, &["chain", "status", &kette, "--json"]);
    assert_eq!(s_json_out.status.code(), Some(0), "{}", text(&s_json_out));
    let status: Value = serde_json::from_slice(&s_json_out.stdout).unwrap();
    assert_eq!(status["verdict"], "pass");
    assert_eq!(status["waves"]["mode"], "parallel_worktrees");
    assert_eq!(status["waves"]["total_waves"], 2);
    assert_eq!(status["waves"]["completed_waves"], 2);
    assert_eq!(status["waves"]["total_tickets"], 3);
    assert_eq!(status["waves"]["completed_tickets"], 3);
    assert_eq!(status["waves"]["waves"][0]["parallel"], true);
    assert_eq!(status["waves"]["waves"][0]["tickets"][0]["id"], "T1");
    assert_eq!(
        status["waves"]["waves"][0]["tickets"][0]["status"],
        "merged"
    );
    assert_eq!(status["waves"]["waves"][0]["tickets"][1]["id"], "T2");
    assert_eq!(
        status["waves"]["waves"][0]["tickets"][1]["status"],
        "merged"
    );
    assert_eq!(status["waves"]["waves"][1]["parallel"], false);
    assert_eq!(status["waves"]["waves"][1]["tickets"][0]["id"], "T3");
    assert_eq!(status["waves"]["waves"][1]["tickets"][0]["status"], "done");

    // Textausgabe von `chain status` listet Wellen und Ticket-Zustaende.
    let s_text_out = cli(&w, &["chain", "status", &kette]);
    assert_eq!(s_text_out.status.code(), Some(0), "{}", text(&s_text_out));
    let s_text = String::from_utf8_lossy(&s_text_out.stdout);
    assert!(
        s_text.contains("Wellen (parallel_worktrees, 2/2 Wellen, 3/3 Tickets):"),
        "{s_text}"
    );
    assert!(
        s_text.contains("Welle 1 (parallel, done): T1 [merged], T2 [merged]"),
        "{s_text}"
    );
    assert!(
        s_text.contains("Welle 2 (sequentiell, done): T3 [done]"),
        "{s_text}"
    );

    // `kalnor apply` uebernimmt alle 3 Dateien sauber ins Repo.
    let apply = cli(&w, &["apply", &kette]);
    assert_eq!(apply.status.code(), Some(0), "{}", text(&apply));
    assert_eq!(
        fs::read_to_string(w.cwd.join("src/a.rs")).unwrap(),
        "pub fn a() -> u32 { 1 }\n"
    );
    assert_eq!(
        fs::read_to_string(w.cwd.join("src/b.rs")).unwrap(),
        "pub fn b() -> u32 { 2 }\n"
    );
    assert_eq!(
        fs::read_to_string(w.cwd.join("docs/summary.md")).unwrap(),
        "# Summary A+B\n"
    );
}

#[test]
fn nicht_git_ordner_faellt_sauber_auf_sequentielle_wellen_zurueck() {
    if !umgebung_ok() {
        return;
    }
    let w = welt(false);
    let plan_doc = json!({
        "schema_version": 0,
        "titel": "Zwei-Ticket-Ohne-Git",
        "ziel": "Zwei Dateien ohne Git-Repo anlegen",
        "annahmen": [],
        "tickets": [
            {
                "id": "T1",
                "titel": "Datei A",
                "ziel": "src/a.rs anlegen",
                "kriterien": ["src/a.rs existiert"],
                "prioritaet": 1,
                "abhaengig_von": [],
                "source_ref": null,
                "evidence_requirements": [{"kind": "source", "source_paths": ["src/a.rs"]}],
                "execution": {"kind": "code_change", "write_paths": ["src/a.rs"], "existing_work_item_id": null}
            },
            {
                "id": "T2",
                "titel": "Datei B",
                "ziel": "src/b.rs anlegen",
                "kriterien": ["src/b.rs existiert"],
                "prioritaet": 1,
                "abhaengig_von": [],
                "source_ref": null,
                "evidence_requirements": [{"kind": "source", "source_paths": ["src/b.rs"]}],
                "execution": {"kind": "code_change", "write_paths": ["src/b.rs"], "existing_work_item_id": null}
            }
        ]
    });
    let review_doc = json!({
        "plan_covers_request": true,
        "criteria": [
            {"ticket_id": "T1", "index": 0, "verdict": "satisfied", "reason": "ok"},
            {"ticket_id": "T2", "index": 0, "verdict": "satisfied", "reason": "ok"}
        ],
        "findings": []
    });

    let server = mock_server(move |req| {
        let raw = req.to_string();
        if raw.contains("You are the PLANNER") {
            return text_msg(&format!("```json\n{}\n```", plan_doc));
        }
        if raw.contains("independent REVIEWER") {
            return text_msg(&review_doc.to_string());
        }
        if hat_tool_ergebnis(req) {
            return text_msg("ok");
        }
        if raw.contains("Ticket ID: T1") {
            return tool_write("src/a.rs", "pub fn a() {}\n");
        }
        if raw.contains("Ticket ID: T2") {
            return tool_write("src/b.rs", "pub fn b() {}\n");
        }
        text_msg("unerwartet")
    });

    let out = ausfuehren(chain_befehl(
        &w,
        server.port,
        &[
            "--check-json",
            r#"["/bin/sh","-c","test -f src/a.rs && test -f src/b.rs"]"#,
        ],
        "Zwei Dateien ohne Git",
    ));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let kette = run_id(&out);
    let s_out = cli(&w, &["chain", "status", &kette, "--json"]);
    let status: Value = serde_json::from_slice(&s_out.stdout).unwrap();
    assert_eq!(status["verdict"], "pass");
    assert_eq!(status["waves"]["mode"], "sequential");
    assert_eq!(status["waves"]["completed_tickets"], 2);
}

#[test]
fn parallele_welle_blockiert_pfadverstoss_und_raeumt_worktrees_restlos_auf() {
    if !umgebung_ok() {
        return;
    }
    let w = welt(true);
    let plan_doc = json!({
        "schema_version": 0,
        "titel": "Pfadverstoss-Test",
        "ziel": "T2 verletzt seinen engen write_paths-Scope",
        "annahmen": [],
        "tickets": [
            {
                "id": "T1",
                "titel": "Sauber A",
                "ziel": "src/a.rs anlegen",
                "kriterien": ["src/a.rs existiert"],
                "prioritaet": 1,
                "abhaengig_von": [],
                "source_ref": null,
                "evidence_requirements": [{"kind": "source", "source_paths": ["src/a.rs"]}],
                "execution": {"kind": "code_change", "write_paths": ["src/a.rs"], "existing_work_item_id": null}
            },
            {
                "id": "T2",
                "titel": "Verstoss B",
                "ziel": "src/b.rs anlegen",
                "kriterien": ["src/b.rs existiert"],
                "prioritaet": 1,
                "abhaengig_von": [],
                "source_ref": null,
                "evidence_requirements": [{"kind": "source", "source_paths": ["src/b.rs"]}],
                "execution": {"kind": "code_change", "write_paths": ["src/b.rs"], "existing_work_item_id": null}
            }
        ]
    });

    let server = mock_server(move |req| {
        let raw = req.to_string();
        if raw.contains("You are the PLANNER") {
            return text_msg(&format!("```json\n{}\n```", plan_doc));
        }
        if hat_tool_ergebnis(req) {
            return text_msg("fertig");
        }
        if raw.contains("Ticket ID: T1") {
            return tool_write("src/a.rs", "pub fn a() {}\n");
        }
        if raw.contains("Ticket ID: T2") {
            // Schreibt verbotenerweise ausserhalb von src/b.rs!
            return tool_write("README.md", "verboten\n");
        }
        text_msg("unerwartet")
    });

    let out = ausfuehren(chain_befehl(
        &w,
        server.port,
        &[],
        "Pfadverstoss in paralleler Welle",
    ));
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let kette = run_id(&out);
    let s_out = cli(&w, &["chain", "status", &kette, "--json"]);
    let status: Value = serde_json::from_slice(&s_out.stdout).unwrap();
    assert_eq!(status["status"], "error");
    assert!(
        status["detail"]
            .as_str()
            .is_some_and(|d| d.contains("path_violation")),
        "{status}"
    );
    assert_eq!(status["waves"]["waves"][0]["status"], "failed");
    assert_eq!(
        status["waves"]["waves"][0]["tickets"][1]["status"],
        "failed"
    );

    // Garantierter Cleanup: keine Temp-Branches, kein geaendertes Basis-Repo, keine Worktree-Reste.
    let branches = git(&w.cwd, &["branch", "--list", "kalnor/*"]);
    assert!(branches.is_empty(), "Temp-Branches geblieben: {branches}");
    assert_eq!(
        fs::read_to_string(w.cwd.join("README.md")).unwrap(),
        "readme\n"
    );
    let wt_dir = w.daten.join("git-worktrees");
    let wt_reste = fs::read_dir(&wt_dir).map_or(0, |d| d.count());
    assert_eq!(
        wt_reste,
        0,
        "Worktree-Reste geblieben unter {}",
        wt_dir.display()
    );
}
