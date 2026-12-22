//! Integrationstests fuer `kalnor tasks` (Dots/Beads-DAG) und
//! `kalnor run --route auto` (`--explain`, `--max-tier`, `--budget-equiv-usd`).

mod gemeinsam;

use std::fs;
use std::process::Command;

fn kalnor_cmd(data: &std::path::Path, config: &std::path::Path) -> Command {
    let mut cmd = gemeinsam::kalnor_befehl();
    cmd.env("KALNOR_DATA", data)
        .env("KALNOR_CONFIG", config)
        .env_remove("KALNOR_CHAIN_MODE");
    cmd
}

#[test]
fn cli_tasks_dag_ready_claim_konflikt_zyklus_traversal_und_json() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();

    // 1. init --json
    let out = kalnor_cmd(data.path(), cfg.path())
        .args(["tasks", "--cwd"])
        .arg(ws.path())
        .args(["--json", "init"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "init fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let init_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(init_json["initialized"], true);

    // 2. add t1 (mit Geheimnis im Body -> muss geschwaerzt werden) und t2 abhaengig von t1
    let out1 = kalnor_cmd(data.path(), cfg.path())
        .args(["tasks", "--cwd"])
        .arg(ws.path())
        .args([
            "--json",
            "add",
            "Erster Schritt",
            "--priority",
            "1",
            "--body",
            "Schluessel sk-ant-api03-1234567890abcdef1234567890 testen",
            "--write-path",
            "crates/kalnor/src/tasks.rs",
        ])
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "{}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let t1: serde_json::Value = serde_json::from_slice(&out1.stdout).unwrap();
    let t1_id = t1["id"].as_str().unwrap().to_owned();
    assert!(t1_id.starts_with("at-") && t1_id.len() == 9);
    assert!(
        !t1["body"]
            .as_str()
            .unwrap()
            .contains("sk-ant-api03-1234567890")
    );

    let out2 = kalnor_cmd(data.path(), cfg.path())
        .args(["tasks", "--cwd"])
        .arg(ws.path())
        .args([
            "--json",
            "add",
            "Folgeschritt",
            "--depends-on",
            &t1_id,
            "--priority",
            "0",
        ])
        .output()
        .unwrap();
    assert!(
        out2.status.success(),
        "{}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let t2: serde_json::Value = serde_json::from_slice(&out2.stdout).unwrap();
    let t2_id = t2["id"].as_str().unwrap().to_owned();

    // 3. ready liefert nur t1 (t2 wartet auf t1)
    let out_ready = kalnor_cmd(data.path(), cfg.path())
        .args(["tasks", "--cwd"])
        .arg(ws.path())
        .args(["--json", "ready"])
        .output()
        .unwrap();
    assert!(out_ready.status.success());
    let bereit: Vec<serde_json::Value> = serde_json::from_slice(&out_ready.stdout).unwrap();
    assert_eq!(bereit.len(), 1);
    assert_eq!(bereit[0]["id"], t1_id);

    // 4. claim t1 -> Erfolg; zweiter claim auf t1 -> Konflikt (Exit 1)
    let claim1 = kalnor_cmd(data.path(), cfg.path())
        .args(["tasks", "--cwd"])
        .arg(ws.path())
        .args(["--json", "claim", &t1_id, "--owner", "agent-1"])
        .output()
        .unwrap();
    assert!(claim1.status.success());
    let c1_json: serde_json::Value = serde_json::from_slice(&claim1.stdout).unwrap();
    assert_eq!(c1_json["status"], "in_progress");
    assert_eq!(c1_json["owner"], "agent-1");

    let claim2 = kalnor_cmd(data.path(), cfg.path())
        .args(["tasks", "--cwd"])
        .arg(ws.path())
        .args(["claim", &t1_id, "--owner", "agent-2"])
        .output()
        .unwrap();
    assert_eq!(
        claim2.status.code(),
        Some(1),
        "Doppel-Claim muss Exit 1 liefern"
    );

    // 5. done t1 -> entsperrt t2 fuer ready
    let done1 = kalnor_cmd(data.path(), cfg.path())
        .args(["tasks", "--cwd"])
        .arg(ws.path())
        .args(["--json", "done", &t1_id, "--note", "Verifiziert"])
        .output()
        .unwrap();
    assert!(done1.status.success());

    let out_ready2 = kalnor_cmd(data.path(), cfg.path())
        .args(["tasks", "--cwd"])
        .arg(ws.path())
        .args(["--json", "ready"])
        .output()
        .unwrap();
    assert!(out_ready2.status.success());
    let bereit2: Vec<serde_json::Value> = serde_json::from_slice(&out_ready2.stdout).unwrap();
    assert_eq!(bereit2.len(), 1);
    assert_eq!(bereit2[0]["id"], t2_id);

    // 6. list & show
    let out_list = kalnor_cmd(data.path(), cfg.path())
        .args(["tasks", "--cwd"])
        .arg(ws.path())
        .args(["--json", "list", "--status", "done"])
        .output()
        .unwrap();
    assert!(out_list.status.success());
    let erledigte: Vec<serde_json::Value> = serde_json::from_slice(&out_list.stdout).unwrap();
    assert_eq!(erledigte.len(), 1);
    assert_eq!(erledigte[0]["id"], t1_id);

    let out_show = kalnor_cmd(data.path(), cfg.path())
        .args(["tasks", "--cwd"])
        .arg(ws.path())
        .args(["--json", "show", &t1_id])
        .output()
        .unwrap();
    assert!(out_show.status.success());
    let gezeigt: serde_json::Value = serde_json::from_slice(&out_show.stdout).unwrap();
    assert_eq!(gezeigt["status"], "done");

    // 7. Traversal-Versuch ueber ID -> Exit 1
    let trav = kalnor_cmd(data.path(), cfg.path())
        .args(["tasks", "--cwd"])
        .arg(ws.path())
        .args(["show", "../etc/passwd"])
        .output()
        .unwrap();
    assert_eq!(trav.status.code(), Some(1));

    // 8. Zyklus im Store -> ready meldet klaren Fehler mit Exit 1
    let tasks_dir = ws.path().join(".kalnor/tasks");
    fs::write(
        tasks_dir.join("at-aaaaaa.md"),
        "---\nid: at-aaaaaa\ntitle: \"A\"\nstatus: open\npriority: 2\nowner: \"\"\ndepends_on: [\"at-bbbbbb\"]\nwrite_paths: []\ncreated_at: \"2026-12-09T00:00:00Z\"\nupdated_at: \"2026-12-09T00:00:00Z\"\n---\n",
    )
    .unwrap();
    fs::write(
        tasks_dir.join("at-bbbbbb.md"),
        "---\nid: at-bbbbbb\ntitle: \"B\"\nstatus: open\npriority: 2\nowner: \"\"\ndepends_on: [\"at-aaaaaa\"]\nwrite_paths: []\ncreated_at: \"2026-12-09T00:00:00Z\"\nupdated_at: \"2026-12-09T00:00:00Z\"\n---\n",
    )
    .unwrap();
    let cyc = kalnor_cmd(data.path(), cfg.path())
        .args(["tasks", "--cwd"])
        .arg(ws.path())
        .args(["ready"])
        .output()
        .unwrap();
    assert_eq!(cyc.status.code(), Some(1));
    let cyc_err = String::from_utf8_lossy(&cyc.stderr);
    assert!(cyc_err.contains("Abhängigkeitszyklus"), "{cyc_err}");
}

#[test]
fn cli_run_route_auto_explain_und_flag_pruefungen() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    fs::write(ws.path().join("README.md"), "# Test\n").unwrap();

    // 1. --route auto --explain --max-tier light --class subscription liefert deterministische Wahl
    let run1 = kalnor_cmd(data.path(), cfg.path())
        .args(["run", "--cwd"])
        .arg(ws.path())
        .args([
            "--route",
            "auto",
            "--max-tier",
            "light",
            "--class",
            "subscription",
            "--explain",
        ])
        .output()
        .unwrap();
    assert!(
        run1.status.success(),
        "explain fehlgeschlagen: {}",
        String::from_utf8_lossy(&run1.stderr)
    );
    let out1 = String::from_utf8_lossy(&run1.stdout);
    assert!(out1.contains("route: auto"), "{out1}");
    assert!(out1.contains("chosen: codex:gpt-6-luna"), "{out1}");
    assert!(out1.contains("sidestep_preview:"), "{out1}");
    assert!(
        out1.contains("overloaded -> claude:claude-haiku-5-5"),
        "{out1}"
    );

    // Determinismus: zweiter Aufruf liefert exakt dasselbe Ergebnis.
    let run2 = kalnor_cmd(data.path(), cfg.path())
        .args(["run", "--cwd"])
        .arg(ws.path())
        .args([
            "--route",
            "auto",
            "--max-tier",
            "light",
            "--class",
            "subscription",
            "--explain",
        ])
        .output()
        .unwrap();
    assert_eq!(run1.stdout, run2.stdout);

    // 2. Sehr kleines --budget-equiv-usd blockiert sauber (Exit 1)
    let blocked = kalnor_cmd(data.path(), cfg.path())
        .args(["run", "--cwd"])
        .arg(ws.path())
        .args([
            "--route",
            "auto",
            "--budget-equiv-usd",
            "0.000001",
            "--explain",
        ])
        .output()
        .unwrap();
    assert_eq!(blocked.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&blocked.stdout).contains("blocked:"));

    // 3. Ohne --route auto werden --explain / --max-tier / --budget-equiv-usd mit Exit 2 abgelehnt
    for flag_args in [
        vec!["--explain"],
        vec!["--max-tier", "light", "--", "hallo"],
        vec!["--budget-equiv-usd", "1.0", "--", "hallo"],
    ] {
        let out = kalnor_cmd(data.path(), cfg.path())
            .args(["run", "--cwd"])
            .arg(ws.path())
            .args(&flag_args)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "erwartete Exit 2 fuer {flag_args:?}, stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 4. --route auto zusammen mit --backend -> Exit 2
    let konflikt = kalnor_cmd(data.path(), cfg.path())
        .args(["run", "--cwd"])
        .arg(ws.path())
        .args(["--route", "auto", "--backend", "claude", "--explain"])
        .output()
        .unwrap();
    assert_eq!(konflikt.status.code(), Some(2));
}
