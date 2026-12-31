//! End-to-End-CLI-Tests fuer `kalnor schedule {list, add, remove, run-due, systemd-unit}`.

mod gemeinsam;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kalnor_ledger::{SqliteLedger, StateStore};
use kalnor_protocol::RunId;

fn cli(konfig: &Path, daten: &Path, home: &Path, xdg: &Path) -> Command {
    let mut cmd = gemeinsam::kalnor_befehl();
    cmd.env("KALNOR_CONFIG", konfig)
        .env("KALNOR_DATA", daten)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", xdg);
    cmd
}

#[test]
fn zeitplan_prueft_schaetzung_und_gemeldeten_verbrauch_im_echten_run() {
    let temp = tempfile::tempdir().unwrap();
    let konfig = temp.path().join("konfig");
    let daten = temp.path().join("daten");
    let home = temp.path().join("home");
    let xdg = temp.path().join("xdg");
    let projekt = home.join("dev/repo");
    fs::create_dir_all(&projekt).unwrap();
    let fake = gemeinsam::hilfsbinary("fakeclaude");
    let befehl = || {
        let mut b = cli(&konfig, &daten, &home, &xdg);
        b.env("KALNOR_CLAUDE_BIN", &fake);
        b
    };
    let strom = include_str!("../../../testdata/claude/claude-synthetisch-zwei-nachrichten.jsonl")
        .lines()
        .skip(1)
        .collect::<Vec<_>>()
        .join("\n");
    let ohne_usage = strom
        .lines()
        .filter(|z| !z.contains("stream_event"))
        .collect::<Vec<_>>()
        .join("\n");
    let teuer = strom.replace(r#""output_tokens":2,"#, r#""output_tokens":300000,"#);
    // Implement-Profil mit dem teuersten Haiku-Fenster ergibt genau 100000 Mikro-USD.
    let modell = "claude-haiku-5-5";
    let faelle = [
        ("passend", "0.100000", modell, &strom, true, ""),
        ("reserve", "0.100001", modell, &strom, true, ""),
        ("knapp", "0.099999", modell, &strom, false, "budget:"),
        (
            "ohne-preis",
            "1",
            "preislos",
            &strom,
            false,
            "unknown_cost:",
        ),
        (
            "ohne-usage",
            "1",
            modell,
            &ohne_usage,
            true,
            "unknown_cost:",
        ),
        ("zu-teuer", "0.100001", modell, &teuer, true, "budget:"),
        ("abbruch", "0.100001", modell, &teuer, true, "budget:"),
    ];
    for (id, budget, modell, inhalt, _, _) in faelle {
        let pfad = projekt.join(id);
        fs::write(&pfad, inhalt).unwrap();
        let out = befehl()
            .args(["schedule", "add", "--id", id, "--name", id, "--cwd"])
            .arg(&projekt)
            .args([
                "--interval",
                "10",
                "--backend",
                "claude",
                "--model",
                modell,
                "--budget-equiv-usd",
                budget,
                "--prompt",
            ])
            .arg(if id == "abbruch" {
                format!("langsam:500:{}", pfad.display())
            } else {
                pfad.display().to_string()
            })
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    // Der erste Run wartet am echten Start-Gate. Waehrenddessen darf weder
    // die Loeschung des zweiten Jobs noch das Hinzufuegen bestaetigt werden.
    let tor = temp.path().join("start");
    let kind = befehl()
        .args(["schedule", "run-due", "--json"])
        .env("KALNOR_WEB_TEST_START_GATE", &tor)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let db = daten.join("ledger.sqlite");
    let frist = Instant::now() + Duration::from_secs(30);
    while !db.exists() && Instant::now() < frist {
        std::thread::sleep(Duration::from_millis(10));
    }
    let loeschen = befehl()
        .args(["schedule", "remove", "reserve"])
        .output()
        .unwrap();
    let anlegen = befehl()
        .args([
            "schedule",
            "add",
            "--id",
            "parallel",
            "--name",
            "Parallel",
            "--interval",
            "10",
            "--prompt",
            "Test",
            "--cwd",
        ])
        .arg(&projekt)
        .output()
        .unwrap();
    fs::write(tor, "").unwrap();
    let out = kind.wait_with_output().unwrap();
    for konflikt in [loeschen, anlegen] {
        assert_eq!(konflikt.status.code(), Some(2), "{konflikt:?}");
        assert!(
            String::from_utf8_lossy(&konflikt.stderr).contains("lockfile"),
            "{konflikt:?}"
        );
    }
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let antwort: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let stand = kalnor::zeitplan::laden_aus(&konfig).unwrap();
    assert_eq!(stand.jobs.len(), faelle.len());
    for (id, _, _, _, gestartet, fehler) in faelle {
        let job = stand.jobs.iter().find(|job| job.id == id).unwrap();
        assert_eq!(job.last_run_id.is_some(), gestartet, "{id}: {antwort}");
        if id == "abbruch" {
            let ledger = SqliteLedger::oeffnen_nur_lesen(&db).unwrap();
            let run = RunId::parse(job.last_run_id.as_deref().unwrap()).unwrap();
            assert_eq!(ledger.zustand(&run).unwrap().zustand, "cancelled");
        }
        assert_eq!(
            job.last_status.as_deref(),
            Some(if fehler.is_empty() { "ok" } else { "error" }),
            "{id}: {antwort}"
        );
        assert!(
            job.last_error.as_deref().unwrap_or("").contains(fehler),
            "{id}: {antwort}"
        );
    }
}

#[test]
fn schedule_cli_crud_dry_run_und_schutzpruefungen() {
    let temp = tempfile::tempdir().unwrap();
    let konfig = temp.path().join("konfig");
    let daten = temp.path().join("daten");
    let home = temp.path().join("home");
    let xdg = temp.path().join("xdg");
    let projekt = home.join("dev/repo");
    fs::create_dir_all(&konfig).unwrap();
    fs::create_dir_all(&daten).unwrap();
    fs::create_dir_all(&projekt).unwrap();
    fs::create_dir_all(home.join(".ssh")).unwrap();

    // 1. Anfangs leer
    let out = cli(&konfig, &daten, &home, &xdg)
        .args(["schedule", "list", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["jobs"].as_array().unwrap().len(), 0);

    // 2. Geschuetzter Ordner (~/.ssh) wird mit Exit 2 abgelehnt
    let ssh_out = cli(&konfig, &daten, &home, &xdg)
        .args([
            "schedule",
            "add",
            "--id",
            "bad-ssh",
            "--name",
            "Verboten",
            "--cwd",
            home.join(".ssh").to_str().unwrap(),
            "--interval",
            "15",
            "--prompt",
            "darf nicht",
        ])
        .output()
        .unwrap();
    assert_eq!(ssh_out.status.code(), Some(2));

    // 3. Intervall unter 5 Minuten wird mit Exit 2 abgelehnt
    let int_out = cli(&konfig, &daten, &home, &xdg)
        .args([
            "schedule",
            "add",
            "--id",
            "too-fast",
            "--name",
            "Zu schnell",
            "--cwd",
            projekt.to_str().unwrap(),
            "--interval",
            "4",
            "--prompt",
            "darf nicht",
        ])
        .output()
        .unwrap();
    assert_eq!(int_out.status.code(), Some(2));

    // 4. Validen Job anlegen (inkl. Geheimnisfilterung im Prompt & Budget in Mikro-USD)
    let add_out = cli(&konfig, &daten, &home, &xdg)
        .args([
            "schedule",
            "add",
            "--id",
            "daily-check",
            "--name",
            "Täglicher Check",
            "--cwd",
            projekt.to_str().unwrap(),
            "--interval",
            "60",
            "--access",
            "read",
            "--budget-equiv-usd",
            "0.25",
            "--json",
            "--",
            "Prüfe Status mit sk-1234567890abcdef1234567890",
        ])
        .output()
        .unwrap();
    assert!(
        add_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&add_out.stderr)
    );
    let added: serde_json::Value = serde_json::from_slice(&add_out.stdout).unwrap();
    assert_eq!(added["id"], "daily-check");
    assert_eq!(added["budget_equiv_usd_micros"], 250_000);
    assert_eq!(added["access"], "read");
    assert!(!added["prompt"].as_str().unwrap().contains("sk-1234567890"));
    assert!(added["prompt"].as_str().unwrap().contains("[geschwärzt:"));

    let datei = konfig.join("schedules.v1.json");
    assert_eq!(
        fs::metadata(&datei).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // 5. run-due --dry-run listet den faelligen Job ohne ihn zu starten
    let dry_out = cli(&konfig, &daten, &home, &xdg)
        .args(["schedule", "run-due", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(dry_out.status.success());
    let dry: serde_json::Value = serde_json::from_slice(&dry_out.stdout).unwrap();
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["due_count"], 1);
    assert_eq!(dry["results"][0]["id"], "daily-check");

    // 6. systemd-unit Output & --install (ohne systemctl auszufuehren)
    let unit_out = cli(&konfig, &daten, &home, &xdg)
        .args(["schedule", "systemd-unit", "--json"])
        .output()
        .unwrap();
    assert!(unit_out.status.success());
    let unit_json: serde_json::Value = serde_json::from_slice(&unit_out.stdout).unwrap();
    assert!(
        unit_json["service"]
            .as_str()
            .unwrap()
            .contains("schedule run-due")
    );
    assert!(
        unit_json["timer"]
            .as_str()
            .unwrap()
            .contains("OnUnitActiveSec=5min")
    );

    let inst_out = cli(&konfig, &daten, &home, &xdg)
        .args([
            "schedule",
            "systemd-unit",
            "--install",
            "--timer-minutes",
            "10",
        ])
        .output()
        .unwrap();
    assert!(inst_out.status.success());
    let svc_pfad = xdg.join("systemd/user/kalnor-schedule.service");
    let tmr_pfad = xdg.join("systemd/user/kalnor-schedule.timer");
    assert!(svc_pfad.is_file());
    assert!(tmr_pfad.is_file());
    assert!(
        fs::read_to_string(&tmr_pfad)
            .unwrap()
            .contains("OnUnitActiveSec=10min")
    );

    // 7. Job entfernen
    let rm_out = cli(&konfig, &daten, &home, &xdg)
        .args(["schedule", "remove", "daily-check", "--json"])
        .output()
        .unwrap();
    assert!(rm_out.status.success());
    let list_after = cli(&konfig, &daten, &home, &xdg)
        .args(["schedule", "list", "--json"])
        .output()
        .unwrap();
    let json_after: serde_json::Value = serde_json::from_slice(&list_after.stdout).unwrap();
    assert_eq!(json_after["jobs"].as_array().unwrap().len(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn schedule_enforces_budget_and_cost_resolution_for_agy_models() {
    let temp = tempfile::tempdir().unwrap();
    let konfig = temp.path().join("konfig");
    let daten = temp.path().join("daten");
    let home = temp.path().join("home");
    let xdg = temp.path().join("xdg");
    let repo = home.join("dev/my-repo");
    fs::create_dir_all(&repo).unwrap();

    // Fake agy binary emitting step_update events with input/output tokens only
    // (no cache_read_tokens or cache_write_tokens), matching real agy output.
    let fake_agy = temp.path().join("fake-agy");
    let script = r#"#!/bin/sh
echo '{"event":"init","conversation_id":"conv-sched-1","init":{"cwd":"'"$PWD"'","tools":[]}}'
echo '{"event":"step_update","step_update":{"conversation_id":"conv-sched-1","step_index":1,"state":"DONE","step_type":"agent_response","model":"gemini-4-neon-medium","text_delta":"Plan ready. ","duration_seconds":0.1,"usage":{"input_tokens":13941,"output_tokens":759}}}'
echo '{"event":"step_update","step_update":{"conversation_id":"conv-sched-1","step_index":2,"state":"DONE","step_type":"agent_response","model":"gemini-helium-medium","text_delta":"Done.","duration_seconds":0.1,"usage":{"input_tokens":1000,"output_tokens":200}}}'
echo '{"event":"result","result":{"conversation_id":"conv-sched-1","status":"SUCCESS","response":"Plan ready. Done.","duration_seconds":0.2,"num_turns":2}}'
"#;
    fs::write(&fake_agy, script).unwrap();
    fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let agy_cli = || {
        let mut cmd = cli(&konfig, &daten, &home, &xdg);
        cmd.env("KALNOR_AGY_BIN", &fake_agy);
        cmd
    };

    let cases = [
        ("agy-helium-ok", "gemini-helium", "1", true, ""),
        ("agy-neon-ok", "gemini-4-neon", "1", true, ""),
        ("agy-orch-ok", "gemini-pro-orchestrator-neon", "1", true, ""),
        (
            "agy-helium-tight",
            "gemini-helium",
            "0.0001",
            false,
            "budget:",
        ),
        (
            "agy-unknown",
            "gemini-unknown-model",
            "1",
            false,
            "unknown_cost:",
        ),
    ];

    for (id, model, budget, expect_ok, expected_err) in cases {
        let add_out = agy_cli()
            .args(["schedule", "add", "--id", id, "--name", id, "--cwd"])
            .arg(&repo)
            .args([
                "--interval",
                "10",
                "--backend",
                "agy",
                "--model",
                model,
                "--budget-equiv-usd",
                budget,
                "--prompt",
                "Check status",
            ])
            .output()
            .unwrap();
        assert!(add_out.status.success(), "add {id}: {add_out:?}");

        let run_out = agy_cli()
            .args(["schedule", "run-due", "--json"])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&run_out.stdout);
        let stderr = String::from_utf8_lossy(&run_out.stderr);
        if expect_ok {
            assert!(
                run_out.status.success(),
                "{id} expected success: stdout={stdout}\nstderr={stderr}"
            );
            let parsed: serde_json::Value = serde_json::from_slice(&run_out.stdout).unwrap();
            let results = parsed["results"].as_array().expect("results array");
            assert_eq!(results.len(), 1, "{id}: {parsed}");
            assert_eq!(results[0]["ok"], true, "{id}: {parsed}");
        } else {
            assert!(
                stdout.contains(expected_err) || stderr.contains(expected_err),
                "{id} expected '{expected_err}': stdout={stdout}\nstderr={stderr}"
            );
        }

        let rm_out = agy_cli()
            .args(["schedule", "remove", id, "--json"])
            .output()
            .unwrap();
        assert!(rm_out.status.success(), "remove {id}: {rm_out:?}");
    }
}
