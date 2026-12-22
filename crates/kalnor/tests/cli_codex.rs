#![cfg(target_os = "linux")]

//! Integrationstests fuer `kalnor run --backend codex` mit Fake-codex.
//!
//! Diese Tests laufen ausserhalb der Codex-Sandbox (Kindprozesse, cgroups,
//! bwrap); in der Sandbox werden sie nur kompiliert (`cargo test --no-run`).

mod gemeinsam;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protokoll::ereignis::LaufEndStatus;
use kalnor_protokoll::{Ereignis, Payload, RunId, Wert};
use serde_json::Value;

const THREAD_ID: &str = "01a1ca53-39c9-7810-b242-f6d77e96b851";

fn fakecodex_bin() -> PathBuf {
    gemeinsam::hilfsbinary("fakecodex")
}

fn stream_pfad(name: &str) -> String {
    std::fs::canonicalize(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdaten/codex")
            .join(name),
    )
    .expect("Testdaten")
    .to_string_lossy()
    .into_owned()
}

fn neues_verzeichnis() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let daten = verzeichnis.path().join("daten");
    let cwd = verzeichnis.path().join("cwd");
    fs::create_dir_all(&cwd).expect("cwd anlegen");
    (verzeichnis, daten, cwd)
}

fn kalnor_befehl(daten: &Path) -> Command {
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .env("KALNOR_DATA", daten)
        .env("KALNOR_CODEX_BIN", fakecodex_bin())
        .env(
            "KALNOR_HULL_RO",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdaten"),
        );
    befehl
}

fn run_codex(daten: &Path, cwd: &Path, zusatz: &[&str], prompt: &str) -> Output {
    kalnor_befehl(daten)
        .arg("run")
        .arg("--backend")
        .arg("codex")
        .arg("--cwd")
        .arg(cwd)
        .args(zusatz)
        .arg("--")
        .arg(prompt)
        .output()
        .expect("kalnor run starten")
}

fn run_id_aus_stderr(stderr: &str) -> RunId {
    let text = stderr
        .lines()
        .find_map(|zeile| zeile.strip_prefix("run: "))
        .map(str::trim)
        .expect("run: Zeile fehlt in stderr");
    RunId::parse(text).expect("RunId parsen")
}

fn ledger(daten: &Path) -> SqliteLedger {
    SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("Ledger oeffnen")
}

fn text(ausgang: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&ausgang.stdout).into_owned(),
        String::from_utf8_lossy(&ausgang.stderr).into_owned(),
    )
}

/// Argumente, die der Fake-codex bei einem `argv:`-Prompt ausgegeben hat.
fn gesehene_argumente(ereignisse: &[Ereignis]) -> Vec<String> {
    ereignisse
        .iter()
        .filter_map(|ereignis| match &ereignis.payload {
            Payload::Unknown(unbekannt) if unbekannt.reason == "type:fake.argv" => {
                let wert: Value = serde_json::from_str(&unbekannt.raw_line).ok()?;
                wert.get("arg").and_then(Value::as_str).map(str::to_owned)
            }
            _ => None,
        })
        .collect()
}

fn kein_seiteneffekt(daten: &Path) {
    assert!(
        !daten.exists(),
        "Datenverzeichnis darf bei Bedienfehlern nicht entstehen: {}",
        daten.display()
    );
}

#[test]
fn run_codex_ende_zu_ende_mit_fake() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();

    let ausgang = run_codex(&daten, &cwd, &[], &stream_pfad("codex-run.jsonl"));

    let (stdout, stderr) = text(&ausgang);
    assert!(ausgang.status.success(), "stderr: {stderr}");
    assert!(stderr.contains("status: succeeded"), "stderr: {stderr}");
    assert_eq!(
        stdout.trim(),
        "Die README.md enthält lediglich den Titel „Kalnor Codex Probe“."
    );

    let run_id = run_id_aus_stderr(&stderr);
    let speicher = ledger(&daten);
    assert_eq!(speicher.zustand(&run_id).unwrap().zustand, "succeeded");
    speicher.pruefe_lauf(&run_id).expect("Kette intakt");
    let ereignisse = speicher.ereignisse(&run_id).unwrap();

    // routing_decision: gewaehltes Backend als chosen, alle konfigurierten als candidates.
    let Payload::RoutingDecision(routing) = &ereignisse[0].payload else {
        panic!("routing_decision muss das erste Ereignis sein");
    };
    assert_eq!(routing.chosen.as_deref(), Some("codex"));
    assert_eq!(
        routing.candidates,
        vec!["claude", "codex", "agy", "deepseek", "kimi", "local"]
    );

    assert!(matches!(&ereignisse[1].payload, Payload::TaskSubmitted(_)));
    assert!(matches!(
        &ereignisse[2].payload,
        Payload::RunStarted(gestartet)
            if gestartet.backend == "codex"
                && gestartet.session_id == Wert::Bekannt(THREAD_ID.to_owned())
                && gestartet.model == Wert::Unbekannt
    ));
    let Some(Payload::RunFinished(beendet)) = ereignisse.last().map(|e| &e.payload) else {
        panic!("run_finished muss das letzte Ereignis sein");
    };
    assert_eq!(beendet.status, LaufEndStatus::Completed);

    let bericht = kalnor_befehl(&daten)
        .args(["report", "--run", run_id.as_str(), "--json"])
        .output()
        .expect("report");
    assert!(bericht.status.success());
    let bericht: Value = serde_json::from_slice(&bericht.stdout).expect("report JSON");
    assert_eq!(bericht["request_count"], 1);
    assert_eq!(bericht["tokens"]["input_uncached"]["known"], 13_264);
    assert_eq!(bericht["tokens"]["cache_read"]["known"], 37_376);
    assert_eq!(bericht["tokens"]["output"]["known"], 68);
    assert_eq!(bericht["cost"]["reported"]["known"], 0);
}

#[test]
fn resume_rechnet_gegen_den_stand_der_sitzung_im_ledger() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let erster = run_codex(&daten, &cwd, &[], &stream_pfad("codex-run.jsonl"));
    assert!(erster.status.success());

    let zweiter = run_codex(
        &daten,
        &cwd,
        &["--resume", THREAD_ID],
        &stream_pfad("codex-resume.jsonl"),
    );

    let (_stdout, stderr) = text(&zweiter);
    assert!(zweiter.status.success(), "stderr: {stderr}");
    assert!(
        !stderr.contains("Hinweis"),
        "Stand muss gefunden werden: {stderr}"
    );
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ledger(&daten).ereignisse(&run_id).unwrap();
    let nutzung = ereignisse
        .iter()
        .find_map(|e| match &e.payload {
            Payload::Usage(nutzung) => Some(nutzung.clone()),
            _ => None,
        })
        .expect("usage fehlt");
    assert_eq!(nutzung.output_tokens, Wert::Bekannt(10));
    assert_eq!(nutzung.cache_read_tokens, Wert::Bekannt(25_216));
    assert_eq!(nutzung.input_tokens, Wert::Bekannt(5_663));
    // Das Rohobjekt bleibt der kumulative Stand der Sitzung.
    assert_eq!(nutzung.raw["output_tokens"], 78);
}

#[test]
fn resumes_mit_gleichen_deltas_ergeben_je_einen_eintrag_im_bericht() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    assert!(
        run_codex(&daten, &cwd, &[], &stream_pfad("codex-run.jsonl"))
            .status
            .success()
    );
    // Zwei Resumes mit je +1000 Input und +10 Output gegenueber dem Vorlauf.
    for (nr, (input, output)) in [(51_640_u64, 78_u64), (52_640, 88)].into_iter().enumerate() {
        let strom = cwd.join(format!("resume-{nr}.jsonl"));
        fs::write(
            &strom,
            format!(
                "{{\"type\":\"thread.started\",\"thread_id\":\"{THREAD_ID}\"}}\n\
                 {{\"type\":\"turn.completed\",\"usage\":{{\"input_tokens\":{input},\"cached_input_tokens\":37376,\"cache_write_input_tokens\":0,\"output_tokens\":{output},\"reasoning_output_tokens\":0}}}}\n"
            ),
        )
        .unwrap();
        let ausgang = run_codex(
            &daten,
            &cwd,
            &["--resume", THREAD_ID],
            &strom.to_string_lossy(),
        );
        assert!(ausgang.status.success(), "{}", text(&ausgang).1);
    }

    let bericht = kalnor_befehl(&daten)
        .args(["report", "--json"])
        .output()
        .expect("report");
    let bericht: Value = serde_json::from_slice(&bericht.stdout).expect("report JSON");
    assert_eq!(bericht["request_count"], 3);
    assert_eq!(bericht["duplicates_discarded"], 0);
    assert_eq!(bericht["tokens"]["output"]["known"], 88);
}

#[test]
fn resume_ohne_bekannte_sitzung_meldet_hinweis_und_unknown() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();

    let ausgang = run_codex(
        &daten,
        &cwd,
        &["--resume", THREAD_ID],
        &stream_pfad("codex-resume.jsonl"),
    );

    let (_stdout, stderr) = text(&ausgang);
    assert!(ausgang.status.success(), "stderr: {stderr}");
    assert!(
        stderr.contains("Hinweis: kein bekannter Usage-Stand"),
        "{stderr}"
    );
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ledger(&daten).ereignisse(&run_id).unwrap();
    assert!(ereignisse.iter().any(|e| matches!(
        &e.payload,
        Payload::Usage(nutzung) if nutzung.output_tokens == Wert::Unbekannt
    )));
}

#[test]
fn sandbox_modell_und_cwd_kommen_beim_codex_an() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();

    let ausgang = run_codex(
        &daten,
        &cwd,
        &["--access", "write", "--model", "gpt-5.1-codex"],
        "argv:",
    );

    let (_stdout, stderr) = text(&ausgang);
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ledger(&daten).ereignisse(&run_id).unwrap();
    let kanonisch = fs::canonicalize(&cwd).unwrap();
    let a = gesehene_argumente(&ereignisse);
    assert_eq!(
        &a[..5],
        [
            "exec",
            "--json",
            "--ignore-user-config",
            "--skip-git-repo-check",
            "-C"
        ]
    );
    assert_eq!(a[5], kanonisch.to_str().unwrap());
    // Rechteprofil statt `-s`: schreibend im Projekt, ohne Netz, Token unlesbar.
    assert!(!a.iter().any(|w| w == "-s" || w.starts_with("sandbox_")));
    assert!(a.contains(&"default_permissions=\"kalnor\"".to_owned()));
    let tabelle = a
        .iter()
        .find(|w| w.starts_with("permissions.kalnor.filesystem="))
        .unwrap();
    assert!(
        tabelle.contains("\":project_roots\"={\".\"=\"write\"}"),
        "{tabelle}"
    );
    assert!(tabelle.contains("auth.json\"=\"none\""), "{tabelle}");
    assert!(a.contains(&"permissions.kalnor.network.enabled=false".to_owned()));
    assert!(a.contains(&"web_search=\"disabled\"".to_owned()));
    let n = a.len();
    assert_eq!(&a[n - 3..], ["-m", "gpt-5.1-codex", "argv:"]);
}

#[test]
fn relativer_cwd_wird_fuer_codex_absolut_gemacht() {
    let (verzeichnis, daten, cwd) = neues_verzeichnis();

    let ausgang = kalnor_befehl(&daten)
        .current_dir(verzeichnis.path())
        .args(["run", "--backend", "codex", "--cwd", "cwd", "--", "argv:"])
        .output()
        .expect("kalnor run");

    let (_stdout, stderr) = text(&ausgang);
    let run_id = run_id_aus_stderr(&stderr);
    let argumente = gesehene_argumente(&ledger(&daten).ereignisse(&run_id).unwrap());
    let position = argumente.iter().position(|a| a == "-C").expect("-C");
    assert_eq!(
        argumente[position + 1],
        fs::canonicalize(&cwd).unwrap().to_str().unwrap()
    );
}

#[test]
fn resume_nutzt_exec_resume_mit_config_statt_sandbox_flag() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();

    let ausgang = run_codex(&daten, &cwd, &["--resume", THREAD_ID], "argv:");

    let (_stdout, stderr) = text(&ausgang);
    let run_id = run_id_aus_stderr(&stderr);
    let argumente = gesehene_argumente(&ledger(&daten).ereignisse(&run_id).unwrap());
    assert_eq!(&argumente[..3], ["exec", "resume", "--json"]);
    assert!(
        !argumente
            .iter()
            .any(|w| w == "-C" || w == "-s" || w.starts_with("sandbox_"))
    );
    assert!(argumente.contains(&"default_permissions=\"kalnor\"".to_owned()));
    let tabelle = argumente
        .iter()
        .find(|w| w.starts_with("permissions.kalnor.filesystem="))
        .unwrap();
    assert!(
        tabelle.contains("\":project_roots\"={\".\"=\"read\"}"),
        "{tabelle}"
    );
    let n = argumente.len();
    assert_eq!(&argumente[n - 2..], [THREAD_ID, "argv:"]);
}

#[test]
fn bedienfehler_der_backend_optionen_haben_exit_2_ohne_seiteneffekt() {
    let faelle: [(&[&str], &str); 8] = [
        (&["--backend", "gpt"], "ungültiger Wert: gpt"),
        (&["--access", "bogus"], "ungültiger Wert: bogus"),
        (
            &["--backend", "codex", "--sandbox", "read-only"],
            "unbekanntes Argument: --sandbox",
        ),
        (
            &["--backend", "codex", "--read-sandbox"],
            "unbekanntes Argument: --read-sandbox",
        ),
        (
            &["--backend", "codex", "--tools", "Read"],
            "unbekanntes Argument: --tools",
        ),
        (
            &["--backend", "codex", "--allow", "Bash(ls)"],
            "unbekanntes Argument: --allow",
        ),
        (
            &["--backend", "codex", "--access", "danger-full-access"],
            "ungültiger Wert: danger-full-access",
        ),
        (
            &["--backend", "codex", "--model=-x"],
            "Modell darf nicht mit '-' beginnen",
        ),
    ];
    for (zusatz, meldung) in faelle {
        let (_verzeichnis, daten, cwd) = neues_verzeichnis();
        let ausgang = kalnor_befehl(&daten)
            .arg("run")
            .arg("--cwd")
            .arg(&cwd)
            .args(zusatz)
            .args(["--", "prompt"])
            .output()
            .expect("kalnor run");
        let (_stdout, stderr) = text(&ausgang);
        assert_eq!(ausgang.status.code(), Some(2), "{zusatz:?}: {stderr}");
        assert!(stderr.contains(meldung), "{zusatz:?}: {stderr}");
        kein_seiteneffekt(&daten);
    }
}

#[test]
fn codex_fehlerstrom_ergibt_failed() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    // Der Fake laeuft in der Huelle und sieht nur das Projekt (cwd).
    let strom = cwd.join("fehler.jsonl");
    fs::write(
        &strom,
        "{\"type\":\"thread.started\",\"thread_id\":\"t9\"}\n\
         {\"type\":\"turn.started\"}\n\
         {\"type\":\"turn.failed\",\"error\":{\"message\":\"kaputt\"}}\n",
    )
    .unwrap();

    let ausgang = run_codex(
        &daten,
        &cwd,
        &[],
        &format!("exit:1:{}", strom.to_string_lossy()),
    );

    let (_stdout, stderr) = text(&ausgang);
    assert_eq!(ausgang.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("status: failed"), "{stderr}");
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ledger(&daten).ereignisse(&run_id).unwrap();
    let Some(Payload::RunFinished(beendet)) = ereignisse.last().map(|e| &e.payload) else {
        panic!("run_finished fehlt");
    };
    assert_eq!(beendet.status, LaufEndStatus::Error);
    match &beendet.detail {
        Wert::Bekannt(detail) => assert!(detail.starts_with("turn.failed:kaputt"), "{detail}"),
        Wert::Unbekannt => panic!("detail fehlt"),
    }
}

#[test]
fn lese_sandbox_startet_codex_ueber_bwrap() {
    let (verzeichnis, daten, cwd) = neues_verzeichnis();
    // Der Fake liegt unter dem Home des Entwicklers; ohne Einblendung waere er
    // in der Sandbox unsichtbar. CODEX_HOME zeigt auf ein leeres Testverzeichnis.
    let codex_home = verzeichnis.path().join("codex-home");
    fs::create_dir_all(&codex_home).unwrap();
    let strom = cwd.join("strom.jsonl");
    fs::copy(stream_pfad("codex-run.jsonl"), &strom).unwrap();

    let ausgang = kalnor_befehl(&daten)
        .env("CODEX_HOME", &codex_home)
        .arg("run")
        .args(["--backend", "codex", "--access", "read", "--cwd"])
        .arg(&cwd)
        .arg("--")
        .arg(&strom)
        .output()
        .expect("kalnor run");

    let (stdout, stderr) = text(&ausgang);
    assert!(ausgang.status.success(), "stderr: {stderr}");
    assert!(stdout.contains("Kalnor Codex Probe"), "stdout: {stdout}");

    // Zweiter Lauf: die Argumente zeigen die Huelle.
    let argv = kalnor_befehl(&daten)
        .env("CODEX_HOME", &codex_home)
        .arg("run")
        .args(["--backend", "codex", "--access", "read", "--cwd"])
        .arg(&cwd)
        .arg("--")
        .arg("argv:")
        .output()
        .expect("kalnor run");
    let (_stdout, stderr) = text(&argv);
    let run_id = run_id_aus_stderr(&stderr);
    let argumente = gesehene_argumente(&ledger(&daten).ereignisse(&run_id).unwrap());
    // Der Fake laeuft innerhalb von bwrap und sieht nur die Codex-Argumente.
    assert_eq!(argumente.first().map(String::as_str), Some("exec"));
    assert!(argumente.contains(&"default_permissions=\"kalnor\"".to_owned()));

    // Dritter Lauf: in der PID-Namespace-Sandbox ist die eigene PID klein.
    let pid = kalnor_befehl(&daten)
        .env("CODEX_HOME", &codex_home)
        .arg("run")
        .args(["--backend", "codex", "--access", "read", "--cwd"])
        .arg(&cwd)
        .arg("--")
        .arg("pid:")
        .output()
        .expect("kalnor run");
    let (_stdout, stderr) = text(&pid);
    let run_id = run_id_aus_stderr(&stderr);
    let ereignisse = ledger(&daten).ereignisse(&run_id).unwrap();
    let pid = ereignisse
        .iter()
        .find_map(|e| match &e.payload {
            Payload::Unknown(u) if u.reason == "type:fake.pid" => {
                serde_json::from_str::<Value>(&u.raw_line)
                    .ok()
                    .and_then(|w| w["pid"].as_u64())
            }
            _ => None,
        })
        .expect("fake.pid fehlt");
    assert!(
        pid < 50,
        "Fake lief nicht in der PID-Namespace-Sandbox: {pid}"
    );
}

#[test]
fn codex_direkt_in_tmp_wird_vor_dem_start_abgelehnt() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    // Direkt in /tmp (sticky, fuer alle schreibbar): austauschbare Pfadkette.
    let ziel = std::env::temp_dir().join(format!("kalnor-fakecodex-{}", std::process::id()));
    fs::copy(fakecodex_bin(), &ziel).unwrap();
    let ausgang = kalnor_befehl(&daten)
        .env("KALNOR_CODEX_BIN", &ziel)
        .args(["run", "--backend", "codex", "--access", "read", "--cwd"])
        .arg(&cwd)
        .args(["--", "prompt"])
        .output()
        .expect("kalnor run");
    let _ = fs::remove_file(&ziel);
    let (_stdout, stderr) = text(&ausgang);
    assert_eq!(ausgang.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("Pfadkette"), "{stderr}");
    kein_seiteneffekt(&daten);
}

#[test]
fn lese_sandbox_verweigert_cwd_gleich_home() {
    let (_verzeichnis, daten, _cwd) = neues_verzeichnis();
    let home = std::env::var("HOME").expect("HOME");

    let ausgang = kalnor_befehl(&daten)
        .arg("run")
        .args(["--backend", "codex", "--access", "read", "--cwd"])
        .arg(&home)
        .args(["--", "prompt"])
        .output()
        .expect("kalnor run");

    let (_stdout, stderr) = text(&ausgang);
    assert_eq!(ausgang.status.code(), Some(2), "{stderr}");
    // cwd gleich Home enthaelt Konfiguration, ~/.ssh und ~/.gnupg: Ueberschneidung der Bindquellen.
    assert!(
        stderr.contains("Lese-Sandbox") || stderr.contains("überschneidet"),
        "{stderr}"
    );
    kein_seiteneffekt(&daten);
}

#[test]
fn lese_verboten_aus_der_umgebung_wird_beachtet() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    // Ein verbotener Pfad, der das Arbeitsverzeichnis enthaelt oder ihm gleich ist, ist ein
    // Konflikt: der Ordner liegt im Verbotenen.
    let ausgang = kalnor_befehl(&daten)
        .env("KALNOR_READ_FORBIDDEN", &cwd)
        .args(["run", "--backend", "codex", "--access", "read", "--cwd"])
        .arg(&cwd)
        .args(["--", "prompt"])
        .output()
        .expect("kalnor run");
    let (_stdout, stderr) = text(&ausgang);
    assert_eq!(ausgang.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("verbotenem Pfad") || stderr.contains("überschneidet"),
        "{stderr}"
    );
    kein_seiteneffekt(&daten);

    // Ein verbotener Pfad, der im Arbeitsverzeichnis liegt, wird nur ausgeblendet: der Lauf geht.
    fs::create_dir_all(cwd.join("geheim")).expect("geheim");
    let ausgang = kalnor_befehl(&daten)
        .env("KALNOR_READ_FORBIDDEN", cwd.join("geheim"))
        .args(["run", "--backend", "codex", "--access", "read", "--cwd"])
        .arg(&cwd)
        .args(["--", &stream_pfad("codex-run.jsonl")])
        .output()
        .expect("kalnor run");
    let (_stdout, stderr) = text(&ausgang);
    assert!(ausgang.status.success(), "{stderr}");
    let _ = fs::remove_dir_all(&daten);

    // Relative Eintraege sind ein Bedienfehler.
    let ausgang = kalnor_befehl(&daten)
        .env("KALNOR_READ_FORBIDDEN", "relativ")
        .args(["run", "--backend", "codex", "--access", "read", "--cwd"])
        .arg(&cwd)
        .args(["--", "prompt"])
        .output()
        .expect("kalnor run");
    assert_eq!(ausgang.status.code(), Some(2));
    kein_seiteneffekt(&daten);
}

#[test]
fn datenverzeichnis_im_arbeitsverzeichnis_wird_ausgeblendet_darin_abgelehnt() {
    let (_verzeichnis, _daten, cwd) = neues_verzeichnis();
    // Der Datenordner liegt im Arbeitsverzeichnis: er wird ausgeblendet, der Lauf geht.
    let daten = cwd.join("daten");
    let ausgang = run_codex(
        &daten,
        &cwd,
        &["--access", "read"],
        &stream_pfad("codex-run.jsonl"),
    );
    let (_stdout, stderr) = text(&ausgang);
    assert!(ausgang.status.success(), "{stderr}");

    // Das Arbeitsverzeichnis im Datenordner bleibt abgelehnt.
    let daten = cwd.join("daten2");
    let innen = daten.join("projekt");
    fs::create_dir_all(&innen).expect("innen");
    let ausgang = run_codex(&daten, &innen, &["--access", "read"], "prompt");
    let (_stdout, stderr) = text(&ausgang);
    assert_eq!(ausgang.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("verbotenem Pfad") || stderr.contains("überschneidet"),
        "{stderr}"
    );
}

#[test]
fn versteckter_ordner_unter_home_mit_geschuetztem_wird_abgelehnt() {
    // `--cwd ~/.claude` enthaelt `projects/` (geschuetzt) und `.credentials.json`: kein
    // Ausblenden, sondern wie vorher Ablehnung (Konfigurationsort).
    let (verzeichnis, daten, _cwd) = neues_verzeichnis();
    let home = verzeichnis.path().join("home");
    fs::create_dir_all(home.join(".claude/projects")).expect("projects");
    fs::write(home.join(".claude/.credentials.json"), "LOGIN").expect("login");
    for backend in ["codex", "claude"] {
        let ausgang = kalnor_befehl(&daten)
            .env("HOME", &home)
            .args(["run", "--backend", backend, "--access", "read", "--cwd"])
            .arg(home.join(".claude"))
            .args(["--", "prompt"])
            .output()
            .expect("kalnor run");
        let (_stdout, stderr) = text(&ausgang);
        assert_eq!(ausgang.status.code(), Some(2), "{backend}: {stderr}");
        assert!(stderr.contains("überschneidet"), "{backend}: {stderr}");
        assert!(stderr.contains("versteckten Ordner"), "{backend}: {stderr}");
    }
}

#[test]
fn provider_backend_lehnt_cwd_in_geschuetztem_pfad_ab() {
    let (_verzeichnis, daten, cwd) = neues_verzeichnis();
    let innen = daten.join("projekt");
    fs::create_dir_all(&innen).expect("innen");
    for ziel in [daten.clone(), innen] {
        let ausgang = kalnor_befehl(&daten)
            .env("DEEPSEEK_API_KEY", "sk-test")
            .args([
                "run",
                "--backend",
                "deepseek",
                "--class",
                "external",
                "--access",
                "read",
                "--cwd",
            ])
            .arg(&ziel)
            .args(["--", "prompt"])
            .output()
            .expect("kalnor run");
        let (_stdout, stderr) = text(&ausgang);
        assert_eq!(ausgang.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains("überschneidet"), "{stderr}");
    }
    let _ = cwd;
}

#[test]
fn ungueltiger_katalog_ist_fail_closed_nicht_eingerichtet_nicht() {
    let (verzeichnis, daten, cwd) = neues_verzeichnis();
    let home = verzeichnis.path().join("home");
    let konfig = home.join(".config/kalnor");
    fs::create_dir_all(&konfig).expect("konfig");
    fs::set_permissions(
        &konfig,
        <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
    )
    .expect("chmod");
    let lauf = |daten: &Path| {
        kalnor_befehl(daten)
            .env("HOME", &home)
            .env("KALNOR_CONFIG", &konfig)
            .args(["run", "--backend", "codex", "--access", "read", "--cwd"])
            .arg(&cwd)
            .args(["--", &stream_pfad("codex-run.jsonl")])
            .output()
            .expect("kalnor run")
    };
    // Vorhanden, aber ungueltig: kein Lauf (die Registry bliebe sonst ungeschuetzt).
    fs::write(konfig.join("catalog.v1.json"), "{ kaputt").expect("katalog");
    let ausgang = lauf(&daten);
    let (_stdout, stderr) = text(&ausgang);
    assert!(!ausgang.status.success(), "{stderr}");
    assert!(stderr.contains("catalog.v1.json"), "{stderr}");
    let _ = fs::remove_dir_all(&daten);
    // Nicht eingerichtet (Datei fehlt): der Lauf geht.
    fs::remove_file(konfig.join("catalog.v1.json")).expect("entfernen");
    let ausgang = lauf(&daten);
    let (_stdout, stderr) = text(&ausgang);
    assert!(ausgang.status.success(), "{stderr}");
}

#[test]
fn selbsttest_ohne_live_mit_codex_besteht() {
    let (verzeichnis, daten, _cwd) = neues_verzeichnis();
    let protokoll = verzeichnis.path().join("protokoll.md");

    let ausgang = kalnor_befehl(&daten)
        .args(["selftest", "--offline", "--backend", "codex", "--log"])
        .arg(&protokoll)
        .output()
        .expect("selftest");

    let (stdout, stderr) = text(&ausgang);
    assert_eq!(
        ausgang.status.code(),
        Some(0),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stdout.contains("Schritt B: codex-Kind lebt"), "{stdout}");
    assert!(
        stdout.contains("Selbsttest codex: bestanden") && !stdout.contains("Abnahme 1a"),
        "{stdout}"
    );
    let inhalt = fs::read_to_string(&protokoll).expect("Protokoll");
    assert!(inhalt.contains("- Backend: codex"), "{inhalt}");
}

#[test]
fn selbsttest_mit_unbekanntem_backend_ist_bedienfehler() {
    let (_verzeichnis, daten, _cwd) = neues_verzeichnis();

    let ausgang = kalnor_befehl(&daten)
        .args(["selftest", "--offline", "--backend", "gpt"])
        .output()
        .expect("selftest");

    assert_eq!(ausgang.status.code(), Some(2));
}
