#![cfg(target_os = "linux")]

//! Schrittfreigabe und Kettenreservierung am echten `kalnor`-Binary: ein
//! Schrittlauf (Provider-Pfad gegen den Fake-Anbieter) mit eingeloester Freigabe,
//! abgelehnte Freigaben, Reservierung gegen `run`, `apply` und `discard`.

mod gemeinsam;

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use kalnor::kette::dateien::Owner;
use kalnor::kette::freigabe::{FreigabeInhalt, freigabe_ausstellen};
use kalnor::kette::reservierung::{AufraeumNachweis, Reservierung, freigeben, reservieren};
use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protokoll::ereignis::Payload;
use kalnor_protokoll::{Ereignis, RunId};
use serde_json::{Value, json};

const KETTE: &str = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SCHRITT: &str = "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const WC: &str = "wc_cccccccccccccccccccccccccccccccc";
const BWRAP: &str = "/usr/bin/bwrap";
const FRIST: Duration = Duration::from_secs(60);

struct Welt {
    _wurzel: tempfile::TempDir,
    daten: PathBuf,
    cwd: PathBuf,
}

fn welt() -> Welt {
    let wurzel = tempfile::tempdir().unwrap();
    let daten = wurzel.path().join("daten");
    let cwd = wurzel.path().join("cwd");
    fs::create_dir_all(&cwd).unwrap();
    fs::write(cwd.join("README.md"), "readme\n").unwrap();
    fs::create_dir_all(&daten).unwrap();
    Welt {
        cwd: fs::canonicalize(&cwd).unwrap(),
        daten,
        _wurzel: wurzel,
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

fn fake(skript: &[Value], ordner: &Path) -> FakeAnbieter {
    let datei = ordner.join("skript.jsonl");
    let text: String = skript.iter().map(|z| format!("{z}\n")).collect();
    fs::write(&datei, text).unwrap();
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
        .unwrap();
    let ende = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(t) = fs::read_to_string(&port_datei)
            && let Ok(port) = t.trim().parse()
        {
            return FakeAnbieter { kind, port };
        }
        assert!(Instant::now() < ende, "fakeanbieter ohne Port");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn antwort(inhalt: Value) -> Value {
    json!({"status": 200, "body": {
        "id": "resp", "model": "deepseek-flash",
        "choices": [{"message": inhalt}],
        "usage": {"prompt_tokens": 10, "prompt_cache_hit_tokens": 0,
                  "prompt_cache_miss_tokens": 10, "completion_tokens": 5,
                  "completion_tokens_details": {"reasoning_tokens": 0}}
    }})
}

fn schreib_skript() -> Vec<Value> {
    vec![
        antwort(
            json!({"role": "assistant", "content": null, "tool_calls": [{
                "id": "c1", "type": "function",
                "function": {"name": "write_file",
                             "arguments": json!({"path": "src/neu.rs", "content": "fn n() {}\n"}).to_string()}
            }]}),
        ),
        antwort(json!({"role": "assistant", "content": "fertig"})),
    ]
}

fn inhalt(w: &Welt, role: &str, access: &str) -> FreigabeInhalt {
    FreigabeInhalt {
        chain_run_id: KETTE.to_owned(),
        step_run_id: SCHRITT.to_owned(),
        role: role.to_owned(),
        workcopy_id: WC.to_owned(),
        basis: w.cwd.to_string_lossy().into_owned(),
        access: access.to_owned(),
        class: "external".to_owned(),
        backend: "deepseek".to_owned(),
        model: None,
        effort: None,
        lease_epoch: 1,
        budget_rest_micro_usd: None,
    }
}

/// Startet `kalnor run --step-grant-fd 0 ...`; stdin traegt Nonce-Zeile und Prompt.
fn schritt_befehl(w: &Welt, port: u16, access: &str, zusatz: &[&str]) -> Command {
    let mut b = gemeinsam::kalnor_befehl();
    b.env("KALNOR_DATA", &w.daten)
        .env(
            "KALNOR_PROVIDER_BASE_URL",
            format!("http://127.0.0.1:{port}"),
        )
        .env("DEEPSEEK_API_KEY", "testschluessel-kette")
        .arg("run")
        .arg("--cwd")
        .arg(&w.cwd)
        .arg("--backend")
        .arg("deepseek")
        .arg("--class")
        .arg("external")
        .arg("--access")
        .arg(access)
        .arg("--skills")
        .arg("none")
        .arg("--step-grant-fd")
        .arg("0")
        .args(zusatz)
        .arg("--prompt-stdin");
    b
}

fn ausfuehren(
    mut befehl: Command,
    stdin_text: Option<(std::os::fd::OwnedFd, std::io::PipeWriter, &str)>,
) -> Output {
    befehl.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut schreiber = None;
    match stdin_text {
        Some((fd, mut w, prompt)) => {
            befehl.stdin(Stdio::from(fd));
            writeln!(w, "{prompt}").unwrap();
            schreiber = Some(w);
        }
        None => {
            befehl.stdin(Stdio::null());
        }
    }
    let mut kind = befehl.spawn().unwrap();
    drop(schreiber); // EOF nach dem Prompt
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
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn ereignisse(daten: &Path, run: &str) -> Vec<Ereignis> {
    SqliteLedger::oeffnen(daten.join("ledger.sqlite"))
        .unwrap()
        .ereignisse(&RunId::parse(run).unwrap())
        .unwrap()
}

fn owner_schreiben(w: &Welt) {
    Owner::aktuell(1)
        .unwrap()
        .schreiben(&w.daten, KETTE)
        .unwrap();
}

fn cli(w: &Welt, args: &[&str]) -> Output {
    let mut b = gemeinsam::kalnor_befehl();
    b.env("KALNOR_DATA", &w.daten).args(args);
    ausfuehren(b, None)
}

/// Ein normaler Folgelauf darf den Stand eines Schrittes weder lesen noch
/// veraendern. Das gilt auch nach Freigabe der Verzeichnisreservierung.
fn pruefe_folgelauf_ohne_grant(w: &Welt, port: u16, reserviert: bool) {
    let anfragen = w._wurzel.path().join("anfragen.jsonl");
    let vorher = fs::read(&anfragen).unwrap();
    let ak = kalnor_arbeitskopie::Arbeitskopie::oeffnen(&w.daten, WC, &w.cwd).unwrap();
    for backend in ["deepseek", "claude"] {
        for zugriff in ["read", "write"] {
            let mut b = gemeinsam::kalnor_befehl();
            b.env("KALNOR_DATA", &w.daten)
                .env("KALNOR_CLAUDE_BIN", gemeinsam::hilfsbinary("fakeclaude"))
                .env(
                    "KALNOR_PROVIDER_BASE_URL",
                    format!("http://127.0.0.1:{port}"),
                )
                .env("DEEPSEEK_API_KEY", "testschluessel-kette")
                .args(["run", "--cwd"])
                .arg(&w.cwd)
                .args([
                    "--backend",
                    backend,
                    "--class",
                    "external",
                    "--access",
                    zugriff,
                    "--follows",
                    SCHRITT,
                    "--",
                    "src/neu.rs",
                ]);
            let o = ausfuehren(b, None);
            let grund = if reserviert && zugriff == "write" {
                "reserviert"
            } else {
                "Schrittfreigabe"
            };
            assert_eq!(
                o.status.code(),
                Some(2),
                "{backend}/{zugriff}: {}",
                text(&o)
            );
            assert!(
                text(&o).contains(grund),
                "{backend}/{zugriff}: {}",
                text(&o)
            );
            assert_eq!(fs::read(&anfragen).unwrap(), vorher);
            assert_eq!(
                fs::read_to_string(ak.oben().join("src/neu.rs")).unwrap(),
                "fn n() {}\n"
            );
            assert_eq!(ak.aenderungen().unwrap().eintraege.len(), 1);
        }
    }
}

#[test]
fn schrittlauf_mit_freigabe_nutzt_vorgegebene_ids_und_workcopy() {
    if !Path::new(BWRAP).is_file() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return;
    }
    let w = welt();
    owner_schreiben(&w);
    let server = fake(&schreib_skript(), w._wurzel.path());
    // Die Kette hat den Ordner reserviert; ihr Schrittlauf ist ausgenommen.
    let r = Reservierung::fuer_diesen_prozess(KETTE, 1).unwrap();
    reservieren(&w.daten, &w.cwd, &r).unwrap();
    let a = freigabe_ausstellen(&w.daten, inhalt(&w, "implement", "write")).unwrap();
    let sha = a.grant_sha256.clone();
    let o = ausfuehren(
        schritt_befehl(&w, server.port, "write", &[]),
        Some((a.kind_stdin, a.schreiber, "Lege src/neu.rs an.")),
    );
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    // run_id ist die vorgegebene Schritt-ID.
    assert!(
        String::from_utf8_lossy(&o.stderr).contains(&format!("run: {SCHRITT}")),
        "{}",
        text(&o)
    );
    let ev = ereignisse(&w.daten, SCHRITT);
    let gestartet = ev
        .iter()
        .find_map(|e| match &e.payload {
            Payload::RunStarted(g) => Some(g),
            _ => None,
        })
        .unwrap();
    assert_eq!(gestartet.workcopy_id.as_deref(), Some(WC));
    assert_eq!(gestartet.arbeitskopie_schluessel(), Some(WC));
    // Frische Session, nicht die Arbeitskopie-ID.
    let session = gestartet.session_id.bekannt().unwrap();
    assert!(session.starts_with("sess_"), "{session}");
    let eltern = ev
        .iter()
        .find_map(|e| match &e.payload {
            Payload::TaskSubmitted(t) => Some(t.parent_run_id.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(eltern.as_deref(), Some(KETTE));
    // Arbeitskopie heisst wc_..., nie sess_...; die Freigabe ist eingeloest.
    let worktrees = w.daten.join("worktrees");
    assert!(worktrees.join(WC).join("meta.json").exists());
    assert!(!worktrees.join(session).exists());
    let steps = w.daten.join("chains").join(KETTE).join("steps");
    assert!(steps.join(format!("{SCHRITT}.claimed")).exists());
    assert!(!steps.join(format!("{SCHRITT}.grant")).exists());
    assert_eq!(sha.len(), 64);
    assert!(
        !w.cwd.join("src/neu.rs").exists(),
        "Schrittlauf schreibt nie direkt"
    );

    // `changes` loest ueber workcopy_id auf.
    let c = cli(&w, &["changes", SCHRITT, "--json"]);
    assert_eq!(c.status.code(), Some(0), "{}", text(&c));
    let wert: Value = serde_json::from_slice(&c.stdout).unwrap();
    assert_eq!(wert["working_copy"], json!(true));
    assert_eq!(wert["entries"][0]["path"], json!("src/neu.rs"));
    // Waehrend der Reservierung: apply und discard abgelehnt (Exit 5).
    for befehl in ["apply", "discard"] {
        let o = cli(&w, &[befehl, SCHRITT, "--json"]);
        assert_eq!(o.status.code(), Some(5), "{befehl}: {}", text(&o));
        assert!(text(&o).contains("chain_reserved"), "{}", text(&o));
    }
    assert!(!w.cwd.join("src/neu.rs").exists());
    // Ein fremder Schreiblauf ohne Freigabe: abgelehnt, bevor etwas entsteht.
    let fremd = {
        let mut b = gemeinsam::kalnor_befehl();
        b.env("KALNOR_DATA", &w.daten)
            .env("DEEPSEEK_API_KEY", "x")
            .args(["run", "--cwd"])
            .arg(&w.cwd)
            .args([
                "--backend",
                "deepseek",
                "--class",
                "external",
                "--access",
                "write",
                "--",
                "x",
            ]);
        ausfuehren(b, None)
    };
    assert_eq!(fremd.status.code(), Some(2), "{}", text(&fremd));
    assert!(text(&fremd).contains("reserviert"), "{}", text(&fremd));
    pruefe_folgelauf_ohne_grant(&w, server.port, true);
    // Nach bestaetigtem Aufraeumen: Reservierung frei, apply gelingt.
    let nachweis = AufraeumNachweis::bestaetigt(true, true, true).unwrap();
    freigeben(&w.daten, &w.cwd, KETTE, &nachweis).unwrap();
    pruefe_folgelauf_ohne_grant(&w, server.port, false);
    let o = cli(&w, &["apply", SCHRITT, "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(
        fs::read_to_string(w.cwd.join("src/neu.rs")).unwrap(),
        "fn n() {}\n"
    );
}

#[test]
fn abgelehnte_freigaben_enden_mit_exit_2_und_deutscher_meldung() {
    let w = welt();
    owner_schreiben(&w);
    let port = 9; // wird nie erreicht: der Start scheitert vorher

    // Abweichendes Modell.
    let a = freigabe_ausstellen(&w.daten, inhalt(&w, "implement", "write")).unwrap();
    let o = ausfuehren(
        schritt_befehl(&w, port, "write", &["--model", "anderes-modell"]),
        Some((a.kind_stdin, a.schreiber, "x")),
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("model weicht ab"), "{}", text(&o));

    // Wiederverwendete Freigabe: dieselbe Nonce-Zeile ein zweites Mal.
    let a = freigabe_ausstellen(
        &w.daten,
        FreigabeInhalt {
            step_run_id: "run_dddddddddddddddddddddddddddddddd".to_owned(),
            ..inhalt(&w, "implement", "write")
        },
    )
    .unwrap();
    let nonce_zeile = {
        let t = fs::read_to_string(&a.pfad).unwrap();
        let n = serde_json::from_str::<Value>(&t).unwrap()["nonce"]
            .as_str()
            .unwrap()
            .to_owned();
        format!("grant {KETTE} run_dddddddddddddddddddddddddddddddd {n}")
    };
    let o = ausfuehren(
        schritt_befehl(&w, port, "write", &[]),
        Some((a.kind_stdin, a.schreiber, "x")),
    );
    // Erster Versuch scheitert erst am Server (Port 9), die Freigabe ist danach verbraucht.
    assert_ne!(o.status.code(), Some(0), "{}", text(&o));
    let (leser, mut schreiber) = std::io::pipe().unwrap();
    writeln!(schreiber, "{nonce_zeile}").unwrap();
    writeln!(schreiber, "x").unwrap();
    let o = ausfuehren(
        schritt_befehl(&w, port, "write", &[]),
        Some((leser.into(), schreiber, "x")),
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("bereits eingelöst"), "{}", text(&o));

    // Ohne Freigabe auf stdin, mit falscher Nonce, mit anderem fd.
    let o = ausfuehren(schritt_befehl(&w, port, "write", &[]), None);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("Schrittfreigabe"), "{}", text(&o));
    let (leser, mut schreiber) = std::io::pipe().unwrap();
    writeln!(schreiber, "grant {KETTE} {SCHRITT} {}", "a".repeat(64)).unwrap();
    let o = ausfuehren(
        schritt_befehl(&w, port, "write", &[]),
        Some((leser.into(), schreiber, "x")),
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let mut b = gemeinsam::kalnor_befehl();
    b.env("KALNOR_DATA", &w.daten)
        .env("DEEPSEEK_API_KEY", "x")
        .args(["run", "--cwd"])
        .arg(&w.cwd)
        .args([
            "--backend",
            "deepseek",
            "--class",
            "external",
            "--access",
            "write",
            "--skills",
            "none",
            "--step-grant-fd",
            "3",
            "--",
            "x",
        ]);
    let o = ausfuehren(b, None);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("nur 0 (stdin)"), "{}", text(&o));

    // Tote Kette (Owner-Datei fehlt), Abbruch, veraltete Epoche: je eine neue Freigabe.
    let neue = |schritt: &str, epoche: u64| FreigabeInhalt {
        step_run_id: schritt.to_owned(),
        lease_epoch: epoche,
        ..inhalt(&w, "implement", "write")
    };
    let a = freigabe_ausstellen(&w.daten, neue("run_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee", 7)).unwrap();
    let o = ausfuehren(
        schritt_befehl(&w, port, "write", &[]),
        Some((a.kind_stdin, a.schreiber, "x")),
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("veraltet"), "{}", text(&o));
    kalnor::kette::dateien::abbruch_anfordern(&w.daten, KETTE).unwrap();
    let a = freigabe_ausstellen(&w.daten, neue("run_ffffffffffffffffffffffffffffffff", 1)).unwrap();
    let o = ausfuehren(
        schritt_befehl(&w, port, "write", &[]),
        Some((a.kind_stdin, a.schreiber, "x")),
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("abgebrochen"), "{}", text(&o));
}

#[test]
fn ohne_freigabe_oeffnet_kein_lauf_eine_ketten_arbeitskopie() {
    let w = welt();
    // Eine vorhandene Ketten-Arbeitskopie.
    kalnor_arbeitskopie::Arbeitskopie::anlegen(&w.daten, WC, &w.cwd).unwrap();
    for zugriff in ["write", "read"] {
        let mut b = gemeinsam::kalnor_befehl();
        b.env("KALNOR_DATA", &w.daten)
            .env("DEEPSEEK_API_KEY", "x")
            .args(["run", "--cwd"])
            .arg(&w.cwd)
            .args([
                "--backend",
                "deepseek",
                "--class",
                "external",
                "--access",
                zugriff,
            ])
            .args(["--resume", WC, "--", "x"]);
        let o = ausfuehren(b, None);
        assert_ne!(o.status.code(), Some(0), "{zugriff}: {}", text(&o));
        assert!(
            text(&o).contains("ungültige Session-ID"),
            "{zugriff}: {}",
            text(&o)
        );
    }
    // Die vorgegebene Lauf-ID und die Arbeitskopie bleiben unberuehrt.
    assert!(
        w.daten
            .join("worktrees")
            .join(WC)
            .join("meta.json")
            .exists()
    );
}
