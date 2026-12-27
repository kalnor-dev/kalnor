//! Tests fuer `kalnor chain run --profile fast` (Umsetzung -> Pruefung ohne
//! Plan- und Review-LLM, inklusive optionalem `--write-path` und Reparaturpfad).

mod gemeinsam;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protocol::ereignis::{KettenAusgang, KettenSchritt, KettenUrteil, LaufEndStatus};
use kalnor_protocol::{Ereignis, Payload, RunId};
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

fn welt() -> Welt {
    let wurzel = tempfile::tempdir().unwrap();
    let daten = wurzel.path().join("daten");
    let cwd = wurzel.path().join("projekt");
    let cache = wurzel.path().join("cache");
    for ordner in [&daten, &cwd.join("src"), &cache] {
        fs::create_dir_all(ordner).unwrap();
    }
    fs::set_permissions(
        &daten,
        <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
    )
    .unwrap();
    fs::write(cwd.join("README.md"), "readme\n").unwrap();
    fs::write(cwd.join("src/alt.rs"), "fn alt() {}\n").unwrap();
    Welt {
        cwd: fs::canonicalize(&cwd).unwrap(),
        daten,
        cache,
        _wurzel: wurzel,
    }
}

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

fn fake(skript: &[Value], ordner: &Path) -> FakeAnbieter {
    let datei = ordner.join("skript.jsonl");
    let text: String = skript.iter().map(|z| format!("{z}\n")).collect();
    fs::write(&datei, text).unwrap();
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
        .unwrap();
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

fn modell_antwort(inhalt: Value) -> Value {
    static ZAEHLER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nr = ZAEHLER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    json!({"status": 200, "body": {
        "id": format!("resp-{nr}"), "model": "deepseek-flash",
        "choices": [{"message": inhalt}],
        "usage": {"prompt_tokens": 10, "prompt_cache_hit_tokens": 0,
                  "prompt_cache_miss_tokens": 10, "completion_tokens": 5,
                  "completion_tokens_details": {"reasoning_tokens": 0}}
    }})
}

fn schreiben(pfad: &str, inhalt: &str) -> Vec<Value> {
    vec![
        modell_antwort(json!({
            "role": "assistant",
            "content": null,
            "tool_calls": [{
                "id": "c1",
                "type": "function",
                "function": {
                    "name": "write_file",
                    "arguments": json!({"path": pfad, "content": inhalt}).to_string()
                }
            }]
        })),
        modell_antwort(json!({"role": "assistant", "content": "fertig"})),
    ]
}

fn ausfuehren(mut befehl: Command) -> Output {
    befehl.stdout(Stdio::piped()).stderr(Stdio::piped());
    befehl.stdin(Stdio::null());
    let mut kind = befehl.spawn().unwrap();
    let ende = Instant::now() + FRIST;
    let status = loop {
        if let Some(s) = kind.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < ende, "kalnor ueberschritt die Frist");
        std::thread::sleep(Duration::from_millis(20));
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

fn ereignisse(w: &Welt, run: &str) -> Vec<Ereignis> {
    SqliteLedger::oeffnen(w.daten.join("ledger.sqlite"))
        .unwrap()
        .ereignisse(&RunId::parse(run).unwrap())
        .unwrap()
}

fn chain_fast_befehl(w: &Welt, server: &FakeAnbieter, zusatz: &[&str], auftrag: &str) -> Command {
    let mut b = gemeinsam::kalnor_befehl();
    b.env("KALNOR_DATA", &w.daten)
        .env("XDG_CACHE_HOME", &w.cache)
        .env(
            "KALNOR_PROVIDER_BASE_URL",
            format!("http://127.0.0.1:{}", server.port),
        )
        .env("DEEPSEEK_API_KEY", "testschluessel-kette")
        .arg("chain")
        .arg("run")
        .arg("--cwd")
        .arg(&w.cwd)
        .arg("--class")
        .arg("external")
        .args(["--plan", "deepseek:deepseek-flash"])
        .args(["--implement", "deepseek:deepseek-flash"])
        .args(["--review", "deepseek:deepseek-pro"])
        .args(["--route", "fixed"])
        .args(zusatz)
        .arg("--")
        .arg(auftrag);
    b
}

#[test]
fn fast_profil_validiert_flags_und_pruefungen() {
    let w = welt();

    let ohne_fast = ausfuehren({
        let mut b = gemeinsam::kalnor_befehl();
        b.env("KALNOR_DATA", &w.daten)
            .env("XDG_CACHE_HOME", &w.cache)
            .args(["chain", "run", "--cwd"])
            .arg(&w.cwd)
            .args(["--write-path", "src", "--", "Auftrag"]);
        b
    });
    assert_eq!(ohne_fast.status.code(), Some(2), "{}", text(&ohne_fast));
    assert!(
        String::from_utf8_lossy(&ohne_fast.stderr).contains("--write-path"),
        "{}",
        text(&ohne_fast)
    );

    let ohne_checks = ausfuehren({
        let mut b = gemeinsam::kalnor_befehl();
        b.env("KALNOR_DATA", &w.daten)
            .env("XDG_CACHE_HOME", &w.cache)
            .args(["chain", "run", "--cwd"])
            .arg(&w.cwd)
            .args([
                "--class",
                "external",
                "--route",
                "fixed",
                "--profile",
                "fast",
                "--",
                "Auftrag",
            ]);
        b
    });
    assert_eq!(ohne_checks.status.code(), Some(2), "{}", text(&ohne_checks));
    assert!(
        String::from_utf8_lossy(&ohne_checks.stderr).contains("check command"),
        "{}",
        text(&ohne_checks)
    );

    let verbotener_pfad = ausfuehren({
        let mut b = gemeinsam::kalnor_befehl();
        b.env("KALNOR_DATA", &w.daten)
            .env("XDG_CACHE_HOME", &w.cache)
            .args(["chain", "run", "--cwd"])
            .arg(&w.cwd)
            .args([
                "--profile",
                "fast",
                "--write-path",
                ".kalnor/secret",
                "--",
                "Auftrag",
            ]);
        b
    });
    assert_eq!(
        verbotener_pfad.status.code(),
        Some(2),
        "{}",
        text(&verbotener_pfad)
    );

    let ungueltiges_profil = ausfuehren({
        let mut b = gemeinsam::kalnor_befehl();
        b.env("KALNOR_DATA", &w.daten)
            .env("XDG_CACHE_HOME", &w.cache)
            .args(["chain", "run", "--cwd"])
            .arg(&w.cwd)
            .args(["--profile", "turbo", "--", "Auftrag"]);
        b
    });
    assert_eq!(
        ungueltiges_profil.status.code(),
        Some(2),
        "{}",
        text(&ungueltiges_profil)
    );
}

#[test]
fn fast_profil_spart_plan_und_review_llm_und_besteht_direkt() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let skript = schreiben("src/neu.rs", "pub fn neu() -> i32 { 42 }\n");
    let server = fake(&skript, w.cwd.parent().unwrap());

    let out = ausfuehren(chain_fast_befehl(
        &w,
        &server,
        &[
            "--profile",
            "fast",
            "--write-path",
            "src",
            "--check-json",
            r#"["/bin/sh","-c","test -f src/neu.rs"]"#,
        ],
        "Lege src/neu.rs an",
    ));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));

    let anfragen_zeilen = fs::read_to_string(&server.anfragen)
        .unwrap()
        .lines()
        .count();
    assert_eq!(anfragen_zeilen, 2);

    let id = run_id(&out);
    let er = ereignisse(&w, &id);
    let schritte: Vec<(KettenSchritt, u64, KettenAusgang)> = er
        .iter()
        .filter_map(|x| match &x.payload {
            Payload::ChainStepFinished(s) => Some((s.step, s.attempt, s.outcome)),
            _ => None,
        })
        .collect();
    assert_eq!(
        schritte,
        vec![
            (KettenSchritt::Implement, 1, KettenAusgang::Ok),
            (KettenSchritt::Check, 1, KettenAusgang::Ok),
        ]
    );

    let review = er
        .iter()
        .find_map(|x| match &x.payload {
            Payload::ReviewRecorded(r) => Some(&r.review),
            _ => None,
        })
        .expect("ReviewRecorded fehlt");
    assert_eq!(review["reviewer"]["backend"], "host");
    assert_eq!(review["reviewer"]["profile_id"], "fast-check");
    assert!(review["reviewer"]["model"].is_null());
    assert_eq!(review["verdict"], "pass");

    let ready = er
        .iter()
        .find_map(|x| match &x.payload {
            Payload::ChainReady(r) => Some(r),
            _ => None,
        })
        .expect("ChainReady fehlt");
    assert_eq!(ready.verdict, KettenUrteil::Pass);
    assert!(!ready.changed_paths.is_empty());

    let ende = er
        .iter()
        .find_map(|x| match &x.payload {
            Payload::RunFinished(f) => Some(f.status),
            _ => None,
        })
        .expect("RunFinished fehlt");
    assert_eq!(ende, LaufEndStatus::Completed);
}

#[test]
fn fast_profil_repariert_einmal_bei_roter_pruefung() {
    if !umgebung_ok() {
        return;
    }
    let w = welt();
    let mut skript = schreiben("src/neu.rs", "pub fn erster() {}\n");
    skript.extend(schreiben("src/repariert.txt", "ok\n"));
    let server = fake(&skript, w.cwd.parent().unwrap());

    let out = ausfuehren(chain_fast_befehl(
        &w,
        &server,
        &[
            "--profile",
            "fast",
            "--max-repairs",
            "1",
            "--check-json",
            r#"["/bin/sh","-c","test -f src/repariert.txt"]"#,
        ],
        "Sorge fuer src/repariert.txt",
    ));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));

    let anfragen_zeilen = fs::read_to_string(&server.anfragen)
        .unwrap()
        .lines()
        .count();
    assert_eq!(anfragen_zeilen, 4);

    let id = run_id(&out);
    let er = ereignisse(&w, &id);
    let schritte: Vec<(KettenSchritt, u64, KettenAusgang)> = er
        .iter()
        .filter_map(|x| match &x.payload {
            Payload::ChainStepFinished(s) => Some((s.step, s.attempt, s.outcome)),
            _ => None,
        })
        .collect();
    assert_eq!(
        schritte,
        vec![
            (KettenSchritt::Implement, 1, KettenAusgang::Ok),
            (KettenSchritt::Check, 1, KettenAusgang::CheckFailed),
            (KettenSchritt::Repair, 1, KettenAusgang::Ok),
            (KettenSchritt::Check, 2, KettenAusgang::Ok),
        ]
    );

    let verdicts: Vec<String> = er
        .iter()
        .filter_map(|x| match &x.payload {
            Payload::ReviewRecorded(r) => r.review["verdict"].as_str().map(str::to_owned),
            _ => None,
        })
        .collect();
    assert_eq!(verdicts, vec!["repair", "pass"]);
}
