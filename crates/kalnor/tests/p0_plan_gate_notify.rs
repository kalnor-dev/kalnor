//! Integrationstests fuer P0-3:
//! - Interaktives Plan-Gate in Auftragsketten (`--pause-after-plan`, `waiting_plan_approval`,
//!   `kalnor chain proceed [--note]`, `kalnor chain cancel` aus Pause, Web `POST /api/chains`
//!   + `GET /api/chains/{run}` + `POST /api/chains/{run}/proceed`, 409 bei ungueltigem Zustand).
//! - KDE/Freedesktop `.desktop`-Starter (`kalnor web install-desktop [--uninstall]`) mit
//!   ueberschriebenem `$XDG_DATA_HOME` inkl. Symlink-Abwehr.

mod gemeinsam;

use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use kalnor::kette::dateien::{Owner, plan_datei_schreiben};
use kalnor_lebenszyklus::Ablaeufe;
use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protokoll::ereignis::{
    AuftragEingereicht, KetteGestartet, KettePlanAngenommen, KettenRolle, KettenRollen,
    LaufGestartet,
};
use kalnor_protokoll::{NeuesEreignis, Payload, RunId, Wert, ZugriffArt};
use serde_json::{Value, json};

const BWRAP: &str = "/usr/bin/bwrap";
const FRIST: Duration = Duration::from_secs(120);

fn ketten_umgebung_ok() -> bool {
    if !Path::new(BWRAP).is_file() {
        eprintln!("{BWRAP} fehlt, Live-Ketten-Test uebersprungen");
        return false;
    }
    let probe = RunId::neu().unwrap();
    match kalnor_runner::LaufCgroup::vorbereiten(&probe, Path::new("/sys/fs/cgroup")) {
        Ok(cgroup) => {
            let _ = cgroup.aufraeumen(Duration::from_secs(2), true);
            true
        }
        Err(fehler) => {
            eprintln!("cgroup nicht nutzbar ({fehler}), Live-Ketten-Test uebersprungen");
            false
        }
    }
}

struct WebServer {
    kind: Child,
    port: u16,
    login_url: String,
}

impl WebServer {
    fn starten(daten: &Path, home: &Path, extra_env: &[(&str, &str)]) -> Self {
        let mut cmd = gemeinsam::kalnor_befehl();
        cmd.arg("web")
            .arg("--port")
            .arg("0")
            .arg("--preview-port")
            .arg("0")
            .env("KALNOR_DATA", daten)
            .env("HOME", home)
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut kind = cmd.spawn().expect("kalnor web starten");
        let stdout = kind.stdout.take().expect("stdout");
        let mut leser = BufReader::new(stdout);
        let mut zeile = String::new();
        leser.read_line(&mut zeile).expect("login url lesen");
        let login_url = zeile.trim().to_owned();
        let port: u16 = login_url
            .strip_prefix("http://kalnor.localhost:")
            .and_then(|rest| rest.split('/').next())
            .and_then(|p| p.parse().ok())
            .unwrap_or_else(|| panic!("unerwartete Login-URL: {login_url:?}"));
        Self {
            kind,
            port,
            login_url,
        }
    }

    fn host(&self) -> String {
        format!("kalnor.localhost:{}", self.port)
    }

    fn origin(&self) -> String {
        format!("http://kalnor.localhost:{}", self.port)
    }

    fn url(&self, pfad: &str) -> String {
        format!("http://127.0.0.1:{}{pfad}", self.port)
    }

    fn agent(&self) -> ureq::Agent {
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .new_agent()
    }

    fn anmelden(&self) -> String {
        let pfad = self
            .login_url
            .strip_prefix(&self.origin())
            .expect("login pfad");
        let antwort = self
            .agent()
            .get(&self.url(pfad))
            .header("Host", &self.host())
            .call()
            .expect("GET /login");
        assert_eq!(antwort.status().as_u16(), 303, "Login-Redirect erwartet");
        antwort
            .headers()
            .get("set-cookie")
            .and_then(|w| w.to_str().ok())
            .and_then(|c| c.split(';').next())
            .expect("Session-Cookie")
            .to_owned()
    }

    fn get(&self, cookie: &str, pfad: &str) -> ureq::http::Response<ureq::Body> {
        self.agent()
            .get(&self.url(pfad))
            .header("Host", &self.host())
            .header("Cookie", cookie)
            .call()
            .expect("GET")
    }

    fn post_json(&self, cookie: &str, pfad: &str, body: Value) -> ureq::http::Response<ureq::Body> {
        self.agent()
            .post(&self.url(pfad))
            .header("Host", &self.host())
            .header("Origin", &self.origin())
            .header("X-Kalnor", "1")
            .header("Cookie", cookie)
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .expect("POST")
    }
}

impl Drop for WebServer {
    fn drop(&mut self) {
        let _ = self.kind.kill();
        let _ = self.kind.wait();
    }
}

fn antwort_json(mut r: ureq::http::Response<ureq::Body>) -> (u16, Value) {
    let status = r.status().as_u16();
    let text = r.body_mut().read_to_string().expect("Body lesen");
    let wert = serde_json::from_str(&text)
        .unwrap_or_else(|f| panic!("kein JSON (Status {status}): {f}\n{text}"));
    (status, wert)
}

/// Legt eine synthetische Kette im Ledger an (ohne bwrap/cgroup), optional im Zustand
/// `waiting_plan_approval` mit lebendem oder totem Owner.
fn synthetische_kette_anlegen(
    daten: &Path,
    cwd: &Path,
    ziel_zustand: &str,
    owner_lebt: bool,
) -> RunId {
    fs::create_dir_all(daten).expect("daten");
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("ledger");
    let run_id = RunId::neu().expect("run_id");
    let ts = "2026-12-08T22:00:00.000Z";
    let plan_doc = json!({
        "schema_version": 0,
        "titel": "Synthetischer Plan",
        "ziel": "Datei anlegen",
        "annahmen": [],
        "tickets": [{
            "id": "T1",
            "titel": "Datei",
            "ziel": "src/neu.rs anlegen",
            "kriterien": ["src/neu.rs existiert"],
            "prioritaet": 1,
            "abhaengig_von": [],
            "source_ref": null,
            "evidence_requirements": [{"kind": "source", "source_paths": ["src/neu.rs"]}],
            "execution": {"kind": "code_change", "write_paths": ["src"], "existing_work_item_id": null}
        }]
    });
    let plan_sha = kalnor_protokoll::kanonisch::hash_wert(&plan_doc).expect("hash");

    ledger
        .anhaengen(
            &run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: ts.to_owned(),
                actor_id: "test".to_owned(),
                payload: Payload::TaskSubmitted(AuftragEingereicht {
                    prompt: "Lege src/neu.rs an.".to_owned(),
                    parent_run_id: None,
                    access: Some(ZugriffArt::Schreiben),
                }),
            },
        )
        .expect("task_submitted");
    let lease = Ablaeufe::neu(&ledger)
        .starten(
            &run_id,
            "owner-test",
            60_000,
            "test",
            ts,
            LaufGestartet {
                backend: "chain".to_owned(),
                session_id: Wert::Unbekannt,
                model: Wert::Unbekannt,
                cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                server: None,
                server_kind: None,
                reasoning: None,
                mcp: None,
                mcp_write: None,
                allow_risk: None,
                skills: None,
                workcopy_id: Some("wc_11111111111111111111111111111111".to_owned()),
                effort: None,
            },
        )
        .expect("starten");
    let rolle = KettenRolle {
        backend: "deepseek".to_owned(),
        model: Some("deepseek-flash".to_owned()),
        effort: None,
    };
    ledger
        .anhaengen(
            &run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: ts.to_owned(),
                actor_id: "test".to_owned(),
                payload: Payload::ChainStarted(KetteGestartet {
                    workcopy_id: "wc_11111111111111111111111111111111".to_owned(),
                    check_set_sha256: "a".repeat(64),
                    base_tree_sha256: "b".repeat(64),
                    roles: KettenRollen {
                        plan: rolle.clone(),
                        implement: rolle.clone(),
                        review: KettenRolle {
                            backend: "deepseek".to_owned(),
                            model: Some("deepseek-pro".to_owned()),
                            effort: None,
                        },
                    },
                    class: "external".to_owned(),
                    budget_micro_usd: None,
                    max_repairs: 1,
                    router: None,
                }),
            },
        )
        .expect("chain_started");
    ledger
        .anhaengen(
            &run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: ts.to_owned(),
                actor_id: "test".to_owned(),
                payload: Payload::ChainPlanAccepted(KettePlanAngenommen {
                    plan_sha256: plan_sha,
                    plan: plan_doc.clone(),
                }),
            },
        )
        .expect("plan_accepted");
    plan_datei_schreiben(daten, run_id.as_str(), &plan_doc).expect("plan.json");

    if ziel_zustand != "running" {
        let z = ledger.zustand(&run_id).expect("zustand");
        ledger
            .uebergang(
                &run_id,
                ziel_zustand,
                z.revision,
                lease.epoche,
                "owner-test",
            )
            .expect("uebergang");
    }
    let owner = if owner_lebt {
        Owner::aktuell(lease.epoche).expect("owner aktuell")
    } else {
        Owner {
            pid: std::process::id(),
            startzeit: Owner::aktuell(lease.epoche).expect("owner").startzeit + 999,
            lease_epoch: lease.epoche,
        }
    };
    owner
        .schreiben(daten, run_id.as_str())
        .expect("owner schreiben");
    run_id
}

#[test]
fn desktop_starter_cli_installiert_und_entfernt_unter_xdg_data_home() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let xdg = tmp.path().join("xdg-data");
    let home = tmp.path().join("home");
    let daten = tmp.path().join("daten");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&daten).expect("daten");
    fs::set_permissions(&daten, fs::Permissions::from_mode(0o700)).expect("chmod");

    let aus = gemeinsam::kalnor_befehl()
        .args(["web", "install-desktop"])
        .env("XDG_DATA_HOME", &xdg)
        .env("HOME", &home)
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("install-desktop ausfuehren");
    assert!(
        aus.status.success(),
        "install-desktop fehlgeschlagen: {}",
        String::from_utf8_lossy(&aus.stderr)
    );

    let desktop = xdg.join("applications").join("kalnor.desktop");
    assert!(desktop.is_file(), "kalnor.desktop fehlt");
    let inhalt = fs::read_to_string(&desktop).expect("desktop lesen");
    assert!(inhalt.contains("[Desktop Entry]"), "{inhalt}");
    assert!(inhalt.contains("Name=Kalnor"), "{inhalt}");
    assert!(inhalt.contains(" web open --desktop\n"), "{inhalt}");
    assert!(inhalt.contains("Icon=kalnor"), "{inhalt}");
    // StartupWMClass folgt der Fensterklasse der mit --desktop gestarteten Electron-Shell.
    let klassen: Vec<_> = inhalt
        .lines()
        .filter_map(|zeile| zeile.strip_prefix("StartupWMClass="))
        .collect();
    assert_eq!(klassen, ["kalnor"], "{inhalt}");
    let icon = xdg.join("icons/hicolor/scalable/apps/kalnor.svg");
    assert!(icon.is_file(), "Icon fehlt");

    // Deinstallation entfernt Starter und Icon.
    let aus_weg = gemeinsam::kalnor_befehl()
        .args(["web", "install-desktop", "--uninstall"])
        .env("XDG_DATA_HOME", &xdg)
        .env("HOME", &home)
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("install-desktop --uninstall");
    assert!(
        aus_weg.status.success(),
        "uninstall fehlgeschlagen: {}",
        String::from_utf8_lossy(&aus_weg.stderr)
    );
    assert!(!desktop.exists(), "kalnor.desktop nicht entfernt");
    assert!(!icon.exists(), "Icon nicht entfernt");

    // Zweites --uninstall ist idempotent.
    let aus_weg2 = gemeinsam::kalnor_befehl()
        .args(["web", "install-desktop", "--uninstall"])
        .env("XDG_DATA_HOME", &xdg)
        .env("HOME", &home)
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("zweites uninstall");
    assert!(aus_weg2.status.success());

    // Symlink am Zielpfad wird abgelehnt, ohne die Zieldatei zu veraendern.
    let sentinel = tmp.path().join("geheim.txt");
    fs::write(&sentinel, "original").expect("sentinel");
    symlink(&sentinel, &desktop).expect("symlink");
    let aus_symlink = gemeinsam::kalnor_befehl()
        .args(["web", "install-desktop"])
        .env("XDG_DATA_HOME", &xdg)
        .env("HOME", &home)
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("symlink-test");
    assert_eq!(aus_symlink.status.code(), Some(2));
    assert_eq!(
        fs::read_to_string(&sentinel).expect("sentinel lesen"),
        "original"
    );
}

#[test]
fn web_proceed_prueft_csrf_zustand_409_geheimnisfilter_und_einmaligkeit() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let cwd = home.join("projekt");
    let daten = tmp.path().join("daten");
    fs::create_dir_all(&cwd).expect("cwd");
    fs::create_dir_all(&daten).expect("daten");
    fs::set_permissions(&daten, fs::Permissions::from_mode(0o700)).expect("chmod");

    let pausiert = synthetische_kette_anlegen(&daten, &cwd, "waiting_plan_approval", true);
    let laufend = synthetische_kette_anlegen(&daten, &cwd, "running", true);
    let beendet = synthetische_kette_anlegen(&daten, &cwd, "succeeded", true);
    let tot = synthetische_kette_anlegen(&daten, &cwd, "waiting_plan_approval", false);

    let server = WebServer::starten(&daten, &home, &[]);
    let cookie = server.anmelden();

    // 1. GET /api/chains/{run} liefert waiting_plan_approval inkl. Plan-Text und Plan-Pfad.
    let (st, detail) = antwort_json(server.get(&cookie, &format!("/api/chains/{pausiert}")));
    assert_eq!(st, 200, "{detail}");
    assert_eq!(detail["state"], "waiting_plan_approval", "{detail}");
    assert_eq!(detail["plan_approval"]["waiting"], true, "{detail}");
    assert!(
        detail["plan"]["text"]
            .as_str()
            .is_some_and(|t| t.contains("Synthetischer Plan")),
        "{detail}"
    );
    assert!(
        detail["plan"]["path"]
            .as_str()
            .is_some_and(|p| p.ends_with("plan.json")),
        "{detail}"
    );

    // 2. CSRF-Schutz: ohne X-Kalnor-Header -> 403.
    let csrf_resp = server
        .agent()
        .post(&server.url(&format!("/api/chains/{pausiert}/proceed")))
        .header("Host", &server.host())
        .header("Origin", &server.origin())
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("POST ohne X-Kalnor");
    assert_eq!(csrf_resp.status().as_u16(), 403);

    // 3. Unbekannte Kette -> 404.
    let (st, _) = antwort_json(server.post_json(
        &cookie,
        "/api/chains/run_ffffffffffffffffffffffffffffffff/proceed",
        json!({}),
    ));
    assert_eq!(st, 404);

    // 4. Ungueltiger Zustand (running / succeeded) -> 409 Conflict.
    for id in [&laufend, &beendet] {
        let (st, body) = antwort_json(server.post_json(
            &cookie,
            &format!("/api/chains/{id}/proceed"),
            json!({"note": "weiter"}),
        ));
        assert_eq!(st, 409, "{body}");
        assert_eq!(body["reason"], "invalid_state", "{body}");
    }

    // 5. Toter Supervisor -> 409 Conflict (`supervisor_gone`).
    let (st, body) =
        antwort_json(server.post_json(&cookie, &format!("/api/chains/{tot}/proceed"), json!({})));
    assert_eq!(st, 409, "{body}");
    assert_eq!(body["reason"], "supervisor_gone", "{body}");

    // 6. NUL-Byte im Hinweis -> 400 Bad Request.
    let (st, _) = antwort_json(server.post_json(
        &cookie,
        &format!("/api/chains/{pausiert}/proceed"),
        json!({"note": "hallo\0welt"}),
    ));
    assert_eq!(st, 400);

    // 7. Gueltige Freigabe mit Geheimnis im Hinweis -> 200 OK, Geheimnis geschwaerzt.
    let (st, body) = antwort_json(server.post_json(
        &cookie,
        &format!("/api/chains/{pausiert}/proceed"),
        json!({"note": "Bitte Tests schreiben, Token ghp_1234567890abcdef1234567890abcdef1234"}),
    ));
    assert_eq!(st, 200, "{body}");
    let note = body["note"].as_str().expect("gefilterte note");
    assert!(note.contains("Bitte Tests schreiben"), "{note}");
    assert!(!note.contains("ghp_1234567890"), "{note}");
    assert!(note.contains("[geschwärzt:"), "{note}");

    // 8. Zweite Freigabe derselben Kette -> 409 Conflict (`already_proceeded`).
    let (st, body) = antwort_json(server.post_json(
        &cookie,
        &format!("/api/chains/{pausiert}/proceed"),
        json!({"note": "nochmal"}),
    ));
    assert_eq!(st, 409, "{body}");
    assert_eq!(body["reason"], "already_proceeded", "{body}");
}

// ---------- Live-End-to-End-Tests mit FakeAnbieter (bwrap + cgroup v2) ----------

struct FakeAnbieter {
    kind: Child,
    port: u16,
    anfragen: PathBuf,
}

impl Drop for FakeAnbieter {
    fn drop(&mut self) {
        let _ = self.kind.kill();
        let _ = self.kind.wait();
    }
}

fn starte_fake(skript: &[Value], ordner: &Path) -> FakeAnbieter {
    fs::create_dir_all(ordner).expect("fake ordner");
    let datei = ordner.join("skript.jsonl");
    let text: String = skript.iter().map(|z| format!("{z}\n")).collect();
    fs::write(&datei, text).expect("skript");
    let port_datei = ordner.join("skript.port");
    let anfragen = ordner.join("anfragen.jsonl");
    let pfad = gemeinsam::hilfsbinary("fakeanbieter");
    #[allow(clippy::zombie_processes)]
    let kind = Command::new(pfad)
        .arg(&datei)
        .arg(&anfragen)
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
            return FakeAnbieter {
                kind,
                port,
                anfragen,
            };
        }
        assert!(Instant::now() < ende, "fakeanbieter ohne Port");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn modell_antwort(inhalt: Value, modell: &str) -> Value {
    static Z: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nr = Z.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    json!({"status": 200, "body": {
        "id": format!("pg-{nr}"),
        "model": modell,
        "choices": [{"message": inhalt}],
        "usage": {
            "prompt_tokens": 10,
            "prompt_cache_hit_tokens": 0,
            "prompt_cache_miss_tokens": 10,
            "completion_tokens": 5,
            "completion_tokens_details": {"reasoning_tokens": 0}
        }
    }})
}

fn ketten_skript_erfolg() -> Vec<Value> {
    let plan = json!({
        "schema_version": 0,
        "titel": "Plan-Gate-Testplan",
        "ziel": "Datei anlegen",
        "annahmen": [],
        "tickets": [{
            "id": "T1",
            "titel": "Datei",
            "ziel": "src/neu.rs anlegen",
            "kriterien": ["src/neu.rs existiert"],
            "prioritaet": 1,
            "abhaengig_von": [],
            "source_ref": null,
            "evidence_requirements": [{"kind": "source", "source_paths": ["src/neu.rs"]}],
            "execution": {"kind": "code_change", "write_paths": ["src"], "existing_work_item_id": null}
        }]
    });
    let plan_resp = modell_antwort(
        json!({"role": "assistant", "content": format!("```json\n{plan}\n```")}),
        "deepseek-flash",
    );
    let impl_write = modell_antwort(
        json!({"role": "assistant", "content": null, "tool_calls": [{
            "id": "c1",
            "type": "function",
            "function": {
                "name": "write_file",
                "arguments": json!({"path": "src/neu.rs", "content": "pub fn neu() {}\n"}).to_string()
            }
        }]}),
        "deepseek-flash",
    );
    let impl_done = modell_antwort(
        json!({"role": "assistant", "content": "fertig"}),
        "deepseek-flash",
    );
    let review_resp = modell_antwort(
        json!({"role": "assistant", "content": json!({
            "plan_covers_request": true,
            "criteria": [{"ticket_id": "T1", "index": 0, "verdict": "satisfied", "reason": "ok"}],
            "findings": []
        }).to_string()}),
        "deepseek-pro",
    );
    vec![plan_resp, impl_write, impl_done, review_resp]
}

fn lese_run_id_aus_stderr(stderr: &mut BufReader<std::process::ChildStderr>) -> String {
    let mut zeile = String::new();
    let ende = Instant::now() + Duration::from_secs(30);
    while Instant::now() < ende {
        zeile.clear();
        let n = stderr.read_line(&mut zeile).expect("stderr lesen");
        assert!(n > 0, "chain run endete vor run:-Zeile");
        if let Some(id) = zeile.trim().strip_prefix("run: ") {
            return id.trim().to_owned();
        }
    }
    panic!("keine run:-Zeile innerhalb der Frist");
}

fn cli_chain_status(daten: &Path, run_id: &str) -> Value {
    let out = gemeinsam::kalnor_befehl()
        .args(["chain", "status", run_id, "--json"])
        .env("KALNOR_DATA", daten)
        .output()
        .expect("chain status");
    assert!(
        out.status.success(),
        "chain status fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("status json")
}

#[test]
fn cli_plan_gate_pausiert_und_fuehrt_nach_proceed_mit_note_weiter() {
    if !ketten_umgebung_ok() {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let daten = tmp.path().join("daten");
    let cwd = tmp.path().join("projekt");
    let cache = tmp.path().join("cache");
    fs::create_dir_all(&daten).expect("daten");
    fs::create_dir_all(cwd.join("src")).expect("src");
    fs::create_dir_all(&cache).expect("cache");
    fs::set_permissions(&daten, fs::Permissions::from_mode(0o700)).expect("chmod");
    fs::write(cwd.join("README.md"), "readme\n").expect("readme");
    let cwd = fs::canonicalize(&cwd).expect("canonicalize");

    let anbieter = starte_fake(&ketten_skript_erfolg(), &tmp.path().join("fake"));
    let mut kind = gemeinsam::kalnor_befehl()
        .env("KALNOR_DATA", &daten)
        .env("XDG_CACHE_HOME", &cache)
        .env(
            "KALNOR_PROVIDER_BASE_URL",
            format!("http://127.0.0.1:{}", anbieter.port),
        )
        .env("DEEPSEEK_API_KEY", "testschluessel-plangate")
        .args(["chain", "run", "--cwd"])
        .arg(&cwd)
        .args([
            "--class",
            "external",
            "--plan",
            "deepseek:deepseek-flash",
            "--implement",
            "deepseek:deepseek-flash",
            "--review",
            "deepseek:deepseek-pro",
            "--route",
            "fixed",
            "--pause-after-plan",
            "--",
            "Lege src/neu.rs an.",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("chain run starten");

    let mut stderr = BufReader::new(kind.stderr.take().expect("stderr"));
    let run_id = lese_run_id_aus_stderr(&mut stderr);
    // Drain stderr im Hintergrund, damit der Supervisor nie an einer vollen Pipe blockiert.
    let _drain = std::thread::spawn(move || {
        let mut buf = String::new();
        while stderr.read_line(&mut buf).unwrap_or(0) > 0 {
            buf.clear();
        }
    });

    // Warten bis `waiting_plan_approval`.
    let ende = Instant::now() + FRIST;
    let status = loop {
        let s = cli_chain_status(&daten, &run_id);
        if s["state"] == "waiting_plan_approval" {
            break s;
        }
        assert!(Instant::now() < ende, "Kette pausierte nicht: {s}");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status["steps"].as_array().expect("steps").len(), 1);
    assert_eq!(status["steps"][0]["step"], "plan");
    assert_eq!(status["plan_approval"]["waiting"], true);
    assert!(
        status["plan"]["path"]
            .as_str()
            .is_some_and(|p| Path::new(p).is_file()),
        "{status}"
    );
    assert!(
        status["plan"]["text"]
            .as_str()
            .is_some_and(|t| t.contains("Plan-Gate-Testplan")),
        "{status}"
    );

    // Plan mit Hinweis (inkl. Geheimnis) freigeben.
    let proceed = gemeinsam::kalnor_befehl()
        .args([
            "chain",
            "proceed",
            &run_id,
            "--note",
            "Achte auf Doku; secret=sk-1234567890abcdef1234567890",
            "--json",
        ])
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("chain proceed");
    assert!(
        proceed.status.success(),
        "chain proceed fehlgeschlagen: {}",
        String::from_utf8_lossy(&proceed.stderr)
    );
    let proceed_json: Value = serde_json::from_slice(&proceed.stdout).expect("proceed json");
    let note = proceed_json["note"].as_str().expect("note");
    assert!(note.contains("Achte auf Doku"), "{note}");
    assert!(!note.contains("sk-1234567890"), "{note}");

    // Kette laeuft nun regulaer zu Ende.
    let status_exit = kind.wait().expect("wait");
    assert!(status_exit.success(), "chain run exit: {status_exit}");
    let fertig = cli_chain_status(&daten, &run_id);
    assert_eq!(fertig["state"], "succeeded", "{fertig}");
    assert_eq!(fertig["verdict"], "pass_unchecked", "{fertig}");

    // Implement-Prompt enthaelt den gefilterten Hinweis und kein Klartext-Geheimnis.
    let anfragen = fs::read_to_string(&anbieter.anfragen).expect("anfragen lesen");
    assert!(anfragen.contains("OPERATOR_PLAN_NOTE"), "{anfragen}");
    assert!(anfragen.contains("Achte auf Doku"), "{anfragen}");
    assert!(!anfragen.contains("sk-1234567890"), "{anfragen}");
}

#[test]
fn cli_plan_gate_cancel_aus_pause_beendet_sauber_und_gibt_ordner_frei() {
    if !ketten_umgebung_ok() {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let daten = tmp.path().join("daten");
    let cwd = tmp.path().join("projekt");
    let cache = tmp.path().join("cache");
    fs::create_dir_all(&daten).expect("daten");
    fs::create_dir_all(cwd.join("src")).expect("src");
    fs::create_dir_all(&cache).expect("cache");
    fs::set_permissions(&daten, fs::Permissions::from_mode(0o700)).expect("chmod");
    fs::write(cwd.join("README.md"), "readme\n").expect("readme");
    let cwd = fs::canonicalize(&cwd).expect("canonicalize");

    let anbieter = starte_fake(&ketten_skript_erfolg(), &tmp.path().join("fake"));
    let mut kind = gemeinsam::kalnor_befehl()
        .env("KALNOR_DATA", &daten)
        .env("XDG_CACHE_HOME", &cache)
        .env(
            "KALNOR_PROVIDER_BASE_URL",
            format!("http://127.0.0.1:{}", anbieter.port),
        )
        .env("DEEPSEEK_API_KEY", "testschluessel-plangate-cancel")
        .args(["chain", "run", "--cwd"])
        .arg(&cwd)
        .args([
            "--class",
            "external",
            "--plan",
            "deepseek:deepseek-flash",
            "--implement",
            "deepseek:deepseek-flash",
            "--review",
            "deepseek:deepseek-pro",
            "--route",
            "fixed",
            "--pause-after-plan",
            "--",
            "Lege src/neu.rs an.",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("chain run starten");

    let mut stderr = BufReader::new(kind.stderr.take().expect("stderr"));
    let run_id = lese_run_id_aus_stderr(&mut stderr);
    let _drain = std::thread::spawn(move || {
        let mut buf = String::new();
        while stderr.read_line(&mut buf).unwrap_or(0) > 0 {
            buf.clear();
        }
    });

    let ende = Instant::now() + FRIST;
    loop {
        let s = cli_chain_status(&daten, &run_id);
        if s["state"] == "waiting_plan_approval" {
            break;
        }
        assert!(Instant::now() < ende, "Kette pausierte nicht: {s}");
        std::thread::sleep(Duration::from_millis(50));
    }

    // Abbrechen aus `waiting_plan_approval`.
    let cancel = gemeinsam::kalnor_befehl()
        .args(["chain", "cancel", &run_id])
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("chain cancel");
    assert!(
        cancel.status.success(),
        "chain cancel fehlgeschlagen: {}",
        String::from_utf8_lossy(&cancel.stderr)
    );

    let exit = kind.wait().expect("wait");
    assert!(!exit.success());
    let final_status = cli_chain_status(&daten, &run_id);
    assert_eq!(final_status["state"], "cancelled", "{final_status}");
    assert_eq!(final_status["status"], "killed", "{final_status}");
    assert!(
        kalnor::kette::reservierung::pruefen_frei(&daten, &cwd).is_ok(),
        "Ordner-Reservierung muss nach Cancel frei sein"
    );

    // Proceed nach Cancel muss fehlschlagen.
    let proceed = gemeinsam::kalnor_befehl()
        .args(["chain", "proceed", &run_id])
        .env("KALNOR_DATA", &daten)
        .output()
        .expect("chain proceed nach cancel");
    assert_eq!(proceed.status.code(), Some(1));
}

#[test]
fn web_chains_start_reicht_pause_after_plan_an_chain_run_weiter() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let cwd = home.join("projekt");
    let daten = tmp.path().join("daten");
    fs::create_dir_all(&cwd).expect("cwd");
    fs::create_dir_all(&daten).expect("daten");
    fs::set_permissions(&daten, fs::Permissions::from_mode(0o700)).expect("chmod");

    let args_log = tmp.path().join("args.txt");
    let stub = tmp.path().join("stub-chain.sh");
    fs::write(
        &stub,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho 'run: run_11111111111111111111111111111111' >&2\nexit 0\n",
            args_log.display()
        ),
    )
    .expect("stub");
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod stub");

    let server = WebServer::starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", stub.to_str().expect("stub"))],
    );
    let cookie = server.anmelden();
    let (st, body) = antwort_json(server.post_json(
        &cookie,
        "/api/chains",
        json!({
            "cwd": cwd.to_string_lossy(),
            "prompt": "Plan testen",
            "class": "external",
            "route": "fixed",
            "roles": {
                "plan": {"backend": "deepseek", "model": "deepseek-flash"},
                "implement": {"backend": "deepseek", "model": "deepseek-flash"},
                "review": {"backend": "deepseek", "model": "deepseek-pro"}
            },
            "pause_after_plan": true
        }),
    ));
    assert_eq!(st, 202, "{body}");
    let zeilen: Vec<String> = fs::read_to_string(&args_log)
        .expect("args lesen")
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(
        zeilen.iter().any(|z| z == "--pause-after-plan"),
        "Flag fehlt in {zeilen:?}"
    );
}
