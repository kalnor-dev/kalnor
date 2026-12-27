#![cfg(target_os = "linux")]

//! End-to-end portability, isolated trial mode, setup/uninstall, and process-group
//! fallback tests for Package A.

mod gemeinsam;

use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protocol::ereignis::LaufGestartet;
use kalnor_protocol::{NeuesEreignis, Payload, RunId, Wert};
use kalnor_runner::cgroup::PROZESSGRUPPE_PFAD;
use kalnor_runner::{
    Abbruch, Beendigung, Grund, Kanal, PidDatei, Supervisor, SupervisorKonfiguration, Zeile,
    ZeilenZiel,
};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;

struct ZeilenSammler(Vec<Zeile>);

impl ZeilenZiel for ZeilenSammler {
    fn zeile(&mut self, zeile: Zeile) {
        self.0.push(zeile);
    }
}

fn prozess_lebt(pid: u32) -> bool {
    kalnor_runner::ProzessStat::lesen(pid)
        .map(|stat| stat.zustand != b'Z')
        .unwrap_or(false)
}

#[test]
fn supervisor_faellt_ohne_cgroup_delegation_auf_prozessgruppe_zurueck() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let fake_cg = tmp.path().join("ro-cgroup");
    fs::create_dir_all(&fake_cg).expect("mkdir");
    // Simuliert ein cgroup-v2-Dateisystem ohne Schreibrechte (z. B. SSH/TTY/WSL2/Docker).
    fs::write(fake_cg.join("cgroup.procs"), "").expect("cgroup.procs");
    fs::set_permissions(&fake_cg, fs::Permissions::from_mode(0o555)).expect("chmod 0555");

    let enkel_datei = tmp.path().join("enkel.pid");
    let pid_datei = tmp.path().join("lauf.pid");
    let skript = tmp.path().join("arbeit.sh");
    fs::write(
        &skript,
        "#!/bin/sh\necho hallo-fallback\nsleep 30 &\necho $! > \"$1\"\nwait\n",
    )
    .expect("skript");
    fs::set_permissions(&skript, fs::Permissions::from_mode(0o755)).expect("chmod 0755");

    let run_id = RunId::neu().expect("run_id");
    let kalnor_bin = gemeinsam::kalnor_pfad();
    let mut konfig = SupervisorKonfiguration::neu(skript, kalnor_bin, run_id);
    konfig.cgroup_wurzel = fake_cg.clone();
    konfig.argumente = vec![OsString::from(&enkel_datei)];
    konfig.arbeitsverzeichnis = tmp.path().to_path_buf();
    konfig.pid_datei = Some(pid_datei.clone());
    konfig.timeout = Some(Duration::from_millis(400));
    konfig.term_frist = Duration::from_millis(200);
    konfig.kill_frist = Duration::from_millis(500);

    let ziel = Arc::new(Mutex::new(ZeilenSammler(Vec::new())));
    let ergebnis = Supervisor::neu(konfig)
        .laufen(Arc::clone(&ziel), &Abbruch::neu())
        .expect("Fallback-Lauf muss ohne cgroup-Delegation gelingen");

    fs::set_permissions(&fake_cg, fs::Permissions::from_mode(0o700)).expect("chmod 0700");

    assert_eq!(ergebnis.grund, Grund::Timeout);
    assert!(ergebnis.cgroup_entfernt);
    assert!(ergebnis.ueberlebende.is_empty());

    let pid_info = PidDatei::lesen(&pid_datei).expect("PID-Datei");
    assert_eq!(pid_info.cgroup_pfad, Path::new(PROZESSGRUPPE_PFAD));
    assert!(!prozess_lebt(pid_info.kind_pid));

    let enkel_pid: u32 = fs::read_to_string(&enkel_datei)
        .expect("enkel.pid")
        .trim()
        .parse()
        .expect("enkel pid");
    assert!(
        !prozess_lebt(enkel_pid),
        "Hintergrundprozess {enkel_pid} der Prozessgruppe muss per killpg beendet sein"
    );

    let zeilen = &ziel.lock().expect("lock").0;
    assert!(
        zeilen
            .iter()
            .any(|z| z.kanal == Kanal::Stdout && z.inhalt == b"hallo-fallback"),
        "Ausgabe fehlte: {zeilen:?}"
    );
    let _ = Beendigung::ExitCode(0);
}

#[test]
fn setup_und_uninstall_nutzen_local_state_kalnor_und_englische_ausgabe() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let wissen = tmp.path().join("knowledge-repo");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&wissen).expect("wissen");
    fs::write(wissen.join("INDEX.md"), "# Knowledge\n").expect("index");

    let run_cli = |args: &[&str]| {
        let out = gemeinsam::kalnor_befehl()
            .args(args)
            .env("HOME", &home)
            .env_remove("KALNOR_CONFIG")
            .env_remove("KALNOR_DATA")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CACHE_HOME")
            .output()
            .expect("kalnor ausfuehren");
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.code().unwrap_or(-1), format!("{stdout}{stderr}"))
    };

    // 1. Fresh setup writes install-state.json in ~/.config/kalnor and speaks English.
    let (code, text) = run_cli(&["setup"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("Fresh installation"), "{text}");
    assert!(!text.contains("Neuinstallation"), "{text}");
    assert!(home.join(".config/kalnor/install-state.json").is_file());

    // 2. Populate ~/.local/state/kalnor (active), ~/.local/share/kalnor (legacy), cache, and schedule units.
    let state_dir = home.join(".local/state/kalnor");
    let legacy_dir = home.join(".local/share/kalnor");
    let cache_dir = home.join(".cache/kalnor");
    let systemd_dir = home.join(".config/systemd/user");
    for d in [&state_dir, &legacy_dir, &cache_dir, &systemd_dir] {
        fs::create_dir_all(d).expect("mkdir");
    }
    fs::write(state_dir.join("ledger.sqlite"), "state").expect("state");
    fs::write(legacy_dir.join("old.sqlite"), "legacy").expect("legacy");
    fs::write(cache_dir.join("tmp.bin"), "cache").expect("cache");
    fs::write(systemd_dir.join("kalnor-schedule.timer"), "[Timer]\n").expect("timer");
    fs::write(systemd_dir.join("kalnor-schedule.service"), "[Service]\n").expect("service");
    fs::write(
        systemd_dir.join("kalnor-schedule-nightly.timer"),
        "[Timer]\n",
    )
    .expect("timer2");

    // 3. `setup --reset` backs up ~/.local/state/kalnor (not only share) in English.
    let (code_reset, text_reset) = run_cli(&["setup", "--reset"]);
    assert_eq!(code_reset, 0, "{text_reset}");
    assert!(text_reset.contains("Backup (app data):"), "{text_reset}");
    assert!(!text_reset.contains("App-Daten"), "{text_reset}");
    assert!(
        !state_dir.exists(),
        "~/.local/state/kalnor must be moved to backup"
    );
    fs::create_dir_all(&state_dir).expect("recreate state_dir");
    fs::write(state_dir.join("ledger.sqlite"), "state2").expect("state2");

    // 4. `uninstall --yes --keep-config` keeps config & state, removes cache & schedule units.
    let (code_keep, text_keep) = run_cli(&["uninstall", "--yes", "--keep-config"]);
    assert_eq!(code_keep, 0, "{text_keep}");
    assert!(
        text_keep.contains("App data will be preserved."),
        "{text_keep}"
    );
    assert!(!text_keep.contains("bleiben erhalten"), "{text_keep}");
    assert!(!cache_dir.exists());
    assert!(!systemd_dir.join("kalnor-schedule.timer").exists());
    assert!(!systemd_dir.join("kalnor-schedule.service").exists());
    assert!(!systemd_dir.join("kalnor-schedule-nightly.timer").exists());
    assert!(state_dir.exists());
    assert!(legacy_dir.exists());
    assert!(home.join(".config/kalnor").exists());

    // 5. `uninstall --yes --purge-all` cleans BOTH ~/.local/state/kalnor and legacy ~/.local/share/kalnor.
    let (code_purge, text_purge) = run_cli(&["uninstall", "--yes", "--purge-all"]);
    assert_eq!(code_purge, 0, "{text_purge}");
    assert!(!state_dir.exists(), "~/.local/state/kalnor must be purged");
    assert!(
        !legacy_dir.exists(),
        "legacy ~/.local/share/kalnor must be purged"
    );
    assert!(!home.join(".config/kalnor").exists());
    assert!(
        wissen.join("INDEX.md").is_file(),
        "knowledge repo must remain untouched"
    );
}

struct TestWeb {
    kind: Child,
    token: String,
}

impl Drop for TestWeb {
    fn drop(&mut self) {
        if self.kind.try_wait().ok().flatten().is_none()
            && let Some(pid) = i32::try_from(self.kind.id()).ok().and_then(Pid::from_raw)
        {
            let _ = kill_process(pid, Signal::TERM);
        }
        let _ = self.kind.wait();
    }
}

#[test]
fn isolated_trial_kalnor_config_vermeidet_echtes_kalnor_allgemein() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = fs::canonicalize(tmp.path()).expect("kanon").join("home");
    let trial = home.join(".cache/kalnor-try");
    let cfg = trial.join("config");
    let daten = trial.join("data");
    fs::create_dir_all(&cfg).expect("cfg");
    fs::create_dir_all(&daten).expect("daten");
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o700)).expect("chmod cfg");
    fs::set_permissions(&daten, fs::Permissions::from_mode(0o700)).expect("chmod daten");

    let fake_run = home.join("fake-run.sh");
    let args_out = home.join("run-args.txt");
    fs::write(
        &fake_run,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nprintf 'run: run_00000000000000000000000000000091\\n' >&2\nexit 0\n",
    )
    .expect("fake-run");
    fs::set_permissions(&fake_run, fs::Permissions::from_mode(0o755)).expect("chmod");

    let mut kind = gemeinsam::kalnor_befehl()
        .args(["web", "serve", "--port", "0", "--preview-port", "0"])
        .env("HOME", &home)
        .env("KALNOR_CONFIG", &cfg)
        .env("KALNOR_DATA", &daten)
        .env("KALNOR_WEB_TEST_START_BIN", &fake_run)
        .env("FAKE_ARGS", &args_out)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("kalnor web starten");

    let stdout = kind.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);
    let mut login_line = String::new();
    reader.read_line(&mut login_line).expect("login url");
    std::thread::spawn(move || {
        let mut rest = String::new();
        let _ = reader.read_to_string(&mut rest);
    });

    let rest = login_line
        .trim()
        .strip_prefix("http://kalnor.localhost:")
        .expect("url prefix");
    let (port_str, pfad) = rest.split_once('/').expect("slash");
    let port: u16 = port_str.parse().expect("port");
    let token = pfad.strip_prefix("login?token=").expect("token").to_owned();
    let server = TestWeb { kind, token };

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let host = format!("kalnor.localhost:{port}");
    let origin = format!("http://kalnor.localhost:{port}");

    let login_resp = agent
        .get(&format!(
            "http://127.0.0.1:{port}/login?token={}",
            server.token
        ))
        .header("Host", &host)
        .call()
        .expect("login");
    assert_eq!(login_resp.status().as_u16(), 303);
    let cookie = login_resp
        .headers()
        .get("set-cookie")
        .expect("set-cookie")
        .to_str()
        .expect("str")
        .split(';')
        .next()
        .expect("cookie")
        .to_owned();

    let post_json = |pfad: &str, body: Value| {
        let payload = serde_json::to_string(&body).expect("serialize json");
        agent
            .post(&format!("http://127.0.0.1:{port}{pfad}"))
            .header("Host", &host)
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .header("X-Kalnor", "1")
            .header("Content-Type", "application/json")
            .send(payload.as_str())
            .expect("post json")
    };

    // Start a project-free conversation ("Allgemein", no cwd).
    let mut resp = post_json(
        "/api/runs",
        serde_json::json!({"backend": "claude", "prompt": "trial hello"}),
    );
    let body = resp.body_mut().read_to_string().unwrap_or_default();
    assert_eq!(resp.status().as_u16(), 202, "{body}");

    // Real ~/Kalnor/Allgemein must NEVER be created in isolated trial mode!
    assert!(
        !home.join("Kalnor").exists(),
        "~/Kalnor darf im isolierten Trial-Modus nicht angelegt werden"
    );
    let workspaces = trial.join("workspaces");
    assert!(
        workspaces.is_dir(),
        "Trial-Workspaces fehlen unter {}",
        workspaces.display()
    );
    let eintraege: Vec<PathBuf> = fs::read_dir(&workspaces)
        .expect("workspaces lesen")
        .map(|e| e.expect("eintrag").path())
        .collect();
    assert_eq!(eintraege.len(), 1);
    let ordner = fs::canonicalize(&eintraege[0]).expect("kanonisch");
    assert!(ordner.join(".kalnor-allgemein").is_file());

    // Arbitrary hidden directories under $HOME must STILL be rejected!
    fs::create_dir_all(home.join(".hidden-proj")).expect("hidden");
    let hidden_resp = post_json(
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": home.join(".hidden-proj"),
            "prompt": "forbidden hidden"
        }),
    );
    assert_eq!(hidden_resp.status().as_u16(), 400);

    // Follow-up on the isolated Allgemein conversation must also succeed cleanly.
    let run_id = RunId::parse("run_00000000000000000000000000000092").expect("run_id");
    {
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("ledger");
        ledger.anlegen(&run_id).expect("anlegen");
        let lease = ledger
            .lease_uebernehmen(&run_id, "web-test", 60_000)
            .expect("lease");
        let mut rev = 0;
        for ziel in ["starting", "running", "succeeded"] {
            rev = ledger
                .uebergang(&run_id, ziel, rev, lease.epoche, "web-test")
                .expect("uebergang");
        }
        ledger
            .anhaengen(
                &run_id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-11-10T00:00:01.000Z".to_owned(),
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
                        session_id: Wert::Bekannt(
                            "sess_11111111111111111111111111111111".to_owned(),
                        ),
                        model: Wert::Bekannt("claude-haiku-5-5".to_owned()),
                        cwd: Wert::Bekannt(ordner.to_string_lossy().into_owned()),
                        workcopy_id: None,
                        effort: None,
                    }),
                },
            )
            .expect("run_started");
    }

    let mut follow_resp = post_json(
        &format!("/api/runs/{}/follow-up", run_id.as_str()),
        serde_json::json!({"prompt": "follow up"}),
    );
    let follow_body = follow_resp.body_mut().read_to_string().unwrap_or_default();
    assert_eq!(follow_resp.status().as_u16(), 202, "{follow_body}");

    let runs_text = agent
        .get(&format!("http://127.0.0.1:{port}/api/runs"))
        .header("Host", &host)
        .header("Cookie", &cookie)
        .call()
        .expect("get runs")
        .body_mut()
        .read_to_string()
        .expect("runs body");
    let runs: Value = serde_json::from_str(&runs_text).expect("json");
    let entry = runs
        .as_array()
        .expect("array")
        .iter()
        .find(|r| r["run_id"] == run_id.as_str())
        .expect("run entry");
    assert_eq!(entry["general"], true);
}
