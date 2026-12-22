//! Integrationstests fuer globale SQLite-FTS5 Volltextsuche (CLI `kalnor search`
//! und Web-API `GET /api/search`).

mod gemeinsam;

use std::fs;
use std::io::{BufRead, Read};
use std::path::Path;
use std::process::{Child, Stdio};
use std::thread;
use std::time::Duration;

use kalnor_ledger::{EventStore, MAX_SUCH_LAENGE, SqliteLedger, StateStore};
use kalnor_protokoll::ereignis::{
    AssistentText, AuftragEingereicht, LaufGestartet, WerkzeugAufruf, WerkzeugErgebnis,
};
use kalnor_protokoll::kanonisch::{GENESIS_HASH, kanonisch};
use kalnor_protokoll::{NeuesEreignis, Payload, RunId, Wert};
use rusqlite::{Connection, params};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;

type HttpResponse = ureq::http::Response<ureq::Body>;

struct Server {
    kind: Child,
    port: u16,
    token: String,
}

impl Server {
    fn pfad_url(&self, pfad: &str) -> String {
        format!("http://127.0.0.1:{}{pfad}", self.port)
    }

    fn stoppen(&mut self) {
        if self.kind.try_wait().ok().flatten().is_none() {
            let _ = kill_process(
                Pid::from_raw(self.kind.id() as i32).expect("PID"),
                Signal::TERM,
            );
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

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .new_agent()
}

fn server_starten(daten: &Path, home: &Path) -> Server {
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .arg("web")
        .arg("--port")
        .arg("0")
        .arg("--preview-port")
        .arg("0")
        .env("KALNOR_DATA", daten)
        .env("HOME", home)
        .env("KALNOR_CONFIG", home.join(".config/kalnor"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut kind = befehl.spawn().expect("kalnor web starten");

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
        .expect("Praefix");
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

fn anmelden(server: &Server) -> String {
    let antwort = get(server, &format!("/login?token={}", server.token));
    assert_eq!(antwort.status().as_u16(), 303);
    antwort
        .headers()
        .get("set-cookie")
        .expect("Set-Cookie")
        .to_str()
        .expect("Cookie")
        .to_owned()
}

fn json_antwort(mut antwort: HttpResponse) -> Value {
    let text = antwort.body_mut().read_to_string().expect("Body");
    serde_json::from_str(&text).expect("JSON")
}

struct TestLauf<'a> {
    backend: &'a str,
    model: &'a str,
    cwd: &'a str,
    ts: &'a str,
    prompt: &'a str,
    answer: &'a str,
    tool_path: Option<&'a str>,
    tool_error: Option<&'a str>,
}

fn fuege_lauf_ein(ledger: &SqliteLedger, spec: TestLauf<'_>) -> RunId {
    let rid = RunId::neu().expect("RunId");
    ledger.anlegen(&rid).expect("anlegen");
    ledger
        .anhaengen(
            &rid,
            &NeuesEreignis {
                schema_version: 0,
                ts: spec.ts.to_owned(),
                actor_id: "user".to_owned(),
                payload: Payload::TaskSubmitted(AuftragEingereicht {
                    prompt: spec.prompt.to_owned(),
                    parent_run_id: None,
                    access: None,
                }),
            },
        )
        .expect("task_submitted");
    ledger
        .anhaengen(
            &rid,
            &NeuesEreignis {
                schema_version: 0,
                ts: spec.ts.to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::RunStarted(LaufGestartet {
                    backend: spec.backend.to_owned(),
                    session_id: Wert::Unbekannt,
                    model: Wert::Bekannt(spec.model.to_owned()),
                    cwd: Wert::Bekannt(spec.cwd.to_owned()),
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
        .expect("run_started");
    if let Some(pfad) = spec.tool_path {
        ledger
            .anhaengen(
                &rid,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: spec.ts.to_owned(),
                    actor_id: "assistant".to_owned(),
                    payload: Payload::ToolCall(WerkzeugAufruf {
                        call_id: "c1".to_owned(),
                        name: "read_file".to_owned(),
                        input: serde_json::json!({ "path": pfad }),
                    }),
                },
            )
            .expect("tool_call");
    }
    if let Some(fehler) = spec.tool_error {
        ledger
            .anhaengen(
                &rid,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: spec.ts.to_owned(),
                    actor_id: "tool".to_owned(),
                    payload: Payload::ToolResult(WerkzeugErgebnis {
                        call_id: "c1".to_owned(),
                        output: fehler.to_owned(),
                        is_error: Wert::Bekannt(true),
                        exit_code: Wert::Bekannt(1),
                        images: Vec::new(),
                    }),
                },
            )
            .expect("tool_result");
    }
    ledger
        .anhaengen(
            &rid,
            &NeuesEreignis {
                schema_version: 0,
                ts: spec.ts.to_owned(),
                actor_id: "assistant".to_owned(),
                payload: Payload::AssistantText(AssistentText {
                    text: spec.answer.to_owned(),
                    partial: None,
                }),
            },
        )
        .expect("assistant_text");
    rid
}

#[test]
fn cli_search_text_json_filter_unicode_und_injection() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daten = dir.path().join("daten");
    fs::create_dir_all(&daten).expect("daten");

    // Ohne Ledger: leerer Erfolg, legt keine Datenbank an
    let ohne_db = gemeinsam::kalnor_befehl()
        .args(["search", "Übersicht", "--json"])
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("kalnor search");
    assert!(ohne_db.status.success());
    let leer: Value = serde_json::from_slice(&ohne_db.stdout).expect("JSON");
    assert_eq!(leer["count"], 0);
    assert!(!daten.join("ledger.sqlite").exists());

    // Zwei Laeufe anlegen (mit Umlauten, Tool-Ziel, Fehler und Geheimnis)
    let geheimnis = "ghp_secretvalue1234567890abcdefghijklmno";
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("ledger");
    let rid_claude = fuege_lauf_ein(
        &ledger,
        TestLauf {
            backend: "claude",
            model: "claude-haiku-5-5",
            cwd: "/home/user/dev/projekt-eins",
            ts: "2026-11-20T09:00:00.000Z",
            prompt: "Übersicht der Änderungsprüfung",
            answer: &format!("Fertige Analyse mit Token {geheimnis}"),
            tool_path: Some("crates/ledger/src/suche.rs"),
            tool_error: Some("TimeoutException beim Verbinden"),
        },
    );
    let rid_codex = fuege_lauf_ein(
        &ledger,
        TestLauf {
            backend: "codex",
            model: "gpt-5",
            cwd: "/home/user/dev/projekt-zwei",
            ts: "2026-11-20T10:00:00.000Z",
            prompt: "Übersicht der Datenbanktabellen",
            answer: "Tabellen sind konsistent",
            tool_path: None,
            tool_error: None,
        },
    );
    drop(ledger);

    // JSON-Suche ueber alle Backends
    let alle = gemeinsam::kalnor_befehl()
        .args(["search", "Übersicht", "--json"])
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("kalnor search");
    assert!(alle.status.success());
    let alle_json: Value = serde_json::from_slice(&alle.stdout).expect("JSON");
    assert_eq!(alle_json["count"], 2);
    assert!(!alle_json.to_string().contains(geheimnis));

    // Backend- und Limit-Filter
    let gefiltert = gemeinsam::kalnor_befehl()
        .args([
            "search",
            "Übersicht",
            "--backend",
            "codex",
            "--limit",
            "1",
            "--json",
        ])
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("kalnor search");
    assert!(gefiltert.status.success());
    let gefiltert_json: Value = serde_json::from_slice(&gefiltert.stdout).expect("JSON");
    assert_eq!(gefiltert_json["count"], 1);
    assert_eq!(gefiltert_json["results"][0]["run_id"], rid_codex.as_str());

    // Projekt-Filter + Fehlertext-Treffer
    let fehler_suche = gemeinsam::kalnor_befehl()
        .args([
            "search",
            "TimeoutException",
            "--project",
            "projekt-eins",
            "--json",
        ])
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("kalnor search");
    assert!(fehler_suche.status.success());
    let fehler_json: Value = serde_json::from_slice(&fehler_suche.stdout).expect("JSON");
    assert_eq!(fehler_json["count"], 1);
    assert_eq!(fehler_json["results"][0]["run_id"], rid_claude.as_str());
    assert_eq!(fehler_json["results"][0]["matched_field"], "error_text");

    // Textausgabe fuer Menschen
    let text_out = gemeinsam::kalnor_befehl()
        .args(["search", "Änderungsprüfung"])
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("kalnor search");
    assert!(text_out.status.success());
    let text = String::from_utf8_lossy(&text_out.stdout);
    assert!(text.contains(rid_claude.as_str()), "{text}");
    assert!(!text.contains(geheimnis), "{text}");

    // Geheimnis selbst liefert 0 Treffer
    let secret_out = gemeinsam::kalnor_befehl()
        .args(["search", geheimnis, "--json"])
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("kalnor search");
    assert!(secret_out.status.success());
    let secret_json: Value = serde_json::from_slice(&secret_out.stdout).expect("JSON");
    assert_eq!(secret_json["count"], 0);

    // FTS5-Metazeichen, SQL-Injection, leer und ueberlang: niemals Crash oder SQL-Fehler
    let ueberlang = "wort ".repeat(500);
    for query in ["foo\" OR 1=1 --", "", "   ", "NEAR(a b)", &ueberlang] {
        let out = gemeinsam::kalnor_befehl()
            .args(["search", query, "--json"])
            .env("KALNOR_DATA", &daten)
            .output()
            .expect("kalnor search");
        assert!(out.status.success(), "Query '{query}' schlug fehl");
        let parsed: Value = serde_json::from_slice(&out.stdout).expect("JSON");
        assert_eq!(parsed["count"], 0);
    }

    // Ungueltiges --limit 0 -> Exit 2
    let bad_limit = gemeinsam::kalnor_befehl()
        .args(["search", "Übersicht", "--limit", "0"])
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("kalnor search");
    assert_eq!(bad_limit.status.code(), Some(2));
}

#[test]
fn cli_search_migriert_v1_datenbank_mit_backfill() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daten = dir.path().join("daten");
    fs::create_dir_all(&daten).expect("daten");
    let pfad = daten.join("ledger.sqlite");
    let rid = RunId::neu().expect("RunId");

    {
        let conn = Connection::open(&pfad).expect("sqlite");
        conn.execute_batch(
            "CREATE TABLE ereignis (run_id TEXT NOT NULL, seq INTEGER NOT NULL, kanonisch TEXT NOT NULL, PRIMARY KEY (run_id, seq)) WITHOUT ROWID;
             CREATE TABLE kopf (run_id TEXT PRIMARY KEY, last_seq INTEGER NOT NULL, head_hash TEXT NOT NULL, anzahl INTEGER NOT NULL) WITHOUT ROWID;
             CREATE TABLE lauf (run_id TEXT PRIMARY KEY, zustand TEXT NOT NULL, revision INTEGER NOT NULL, epoche INTEGER NOT NULL, lease_owner TEXT, lease_bis_ms INTEGER NOT NULL) WITHOUT ROWID;
             CREATE TABLE uebergang (run_id TEXT NOT NULL, revision INTEGER NOT NULL, von TEXT NOT NULL, nach TEXT NOT NULL, epoche INTEGER NOT NULL, owner TEXT NOT NULL, ts_ms INTEGER NOT NULL, PRIMARY KEY (run_id, revision)) WITHOUT ROWID;
             PRAGMA user_version = 1;",
        )
        .expect("v1 schema");
        let e0 = serde_json::json!({
            "schema_version": 0,
            "run_id": rid.as_str(),
            "seq": 0,
            "ts": "2026-10-15T12:00:00.000Z",
            "type": "task_submitted",
            "actor_id": "user",
            "payload": { "prompt": "Bestandslauf Backfilltest fuer FTS5" },
            "prev_hash": GENESIS_HASH,
        });
        conn.execute(
            "INSERT INTO ereignis (run_id, seq, kanonisch) VALUES (?1, 0, ?2)",
            params![rid.as_str(), kanonisch(&e0).expect("kanonisch")],
        )
        .expect("insert");
    }

    let out = gemeinsam::kalnor_befehl()
        .args(["search", "Backfilltest", "--json"])
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("kalnor search");
    assert!(out.status.success());
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    assert_eq!(parsed["count"], 1);
    assert_eq!(parsed["results"][0]["run_id"], rid.as_str());

    let conn = Connection::open(&pfad).expect("sqlite");
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |z| z.get(0))
        .expect("version");
    assert_eq!(version, 2);
}

#[test]
fn web_api_search_auth_filter_unicode_und_injection() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let daten = dir.path().join("daten");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&daten).expect("daten");

    let geheimnis = "sk-ant-api03-websecret1234567890abcdef123456";
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("ledger");
    let rid_claude = fuege_lauf_ein(
        &ledger,
        TestLauf {
            backend: "claude",
            model: "claude-haiku-5-5",
            cwd: "/home/user/dev/kalnor",
            ts: "2026-11-21T08:00:00.000Z",
            prompt: "Volltextsuche mit Umlauten: Änderung und Größe",
            answer: &format!("Geheimnis {geheimnis} muss geschwärzt bleiben"),
            tool_path: Some("crates/kalnor/src/web/suche.rs"),
            tool_error: None,
        },
    );
    let rid_codex = fuege_lauf_ein(
        &ledger,
        TestLauf {
            backend: "codex",
            model: "gpt-5",
            cwd: "/home/user/dev/andere",
            ts: "2026-11-21T09:00:00.000Z",
            prompt: "Volltextsuche fuer Codex",
            answer: "Erledigt",
            tool_path: None,
            tool_error: None,
        },
    );
    drop(ledger);

    let mut server = server_starten(&daten, &home);

    // 1. Ohne Cookie -> 401 Unauthorized
    let ohne_cookie = get(&server, "/api/search?q=Volltextsuche");
    assert_eq!(ohne_cookie.status().as_u16(), 401);

    // 2. Falscher Host-Header -> 421 Misdirected Request
    let falscher_host = agent()
        .get(server.pfad_url("/api/search?q=Volltextsuche").as_str())
        .header("Host", "evil.example:8741")
        .call()
        .expect("GET");
    assert_eq!(falscher_host.status().as_u16(), 421);

    // 3. Anmelden
    let cookie = anmelden(&server);

    // 4. Erfolgsfall mit Unicode/Umlauten + Sicherheitsheader
    let ok = get_cookie(&server, &cookie, "/api/search?q=%C3%84nderung");
    assert_eq!(ok.status().as_u16(), 200);
    assert_eq!(
        ok.headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        ok.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let ok_json = json_antwort(ok);
    assert_eq!(ok_json["count"], 1);
    assert_eq!(ok_json["results"][0]["run_id"], rid_claude.as_str());
    assert!(!ok_json.to_string().contains(geheimnis));

    // 5. Backend- und Limit-Filter
    let codex = get_cookie(
        &server,
        &cookie,
        "/api/search?q=Volltextsuche&backend=codex&limit=1",
    );
    assert_eq!(codex.status().as_u16(), 200);
    let codex_json = json_antwort(codex);
    assert_eq!(codex_json["count"], 1);
    assert_eq!(codex_json["results"][0]["run_id"], rid_codex.as_str());

    // 6. FTS5-Metazeichen / SQL-Injection -> 200 OK ohne Fehler
    let inj = get_cookie(&server, &cookie, "/api/search?q=foo%22%20OR%201%3D1%20--");
    assert_eq!(inj.status().as_u16(), 200);
    let inj_json = json_antwort(inj);
    assert_eq!(inj_json["count"], 0);

    // 7. Geheimnis darf nicht auffindbar sein
    let leak = get_cookie(&server, &cookie, &format!("/api/search?q={geheimnis}"));
    assert_eq!(leak.status().as_u16(), 200);
    assert_eq!(json_antwort(leak)["count"], 0);

    // 8. Leere, fehlende, ueberlange und ungueltige Parameter -> 400 Bad Request
    let ueberlang = "a".repeat(MAX_SUCH_LAENGE + 1);
    for pfad in [
        "/api/search",
        "/api/search?q=",
        "/api/search?q=%20%20",
        "/api/search?q=test&limit=0",
        "/api/search?q=test&limit=201",
        "/api/search?q=test&unknown=1",
        &format!("/api/search?q={ueberlang}"),
    ] {
        let resp = get_cookie(&server, &cookie, pfad);
        assert_eq!(resp.status().as_u16(), 400, "Pfad: {pfad}");
    }

    server.stoppen();
}
