#![cfg(target_os = "linux")]

//! `kalnor run --effort`: Bedienfehler je Backend (Exit 2, deutsche Meldung, kein
//! Seiteneffekt) und Alias `--reasoning`.

mod gemeinsam;

use std::process::Output;

fn run(args: &[&str]) -> Output {
    let daten = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    gemeinsam::kalnor_befehl()
        .env("KALNOR_DATA", daten.path())
        .env("DEEPSEEK_API_KEY", "x")
        .env("KIMI_API_KEY", "x")
        .arg("run")
        .arg("--cwd")
        .arg(cwd.path())
        .args(args)
        .args(["--", "hallo"])
        .output()
        .unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn nicht_abbildbarer_effort_ist_bedienfehler() {
    for (args, teil) in [
        (
            vec![
                "--backend",
                "deepseek",
                "--class",
                "external",
                "--effort",
                "low",
            ],
            "kennt keinen Effort",
        ),
        (
            vec![
                "--backend",
                "kimi",
                "--class",
                "external",
                "--effort",
                "high",
            ],
            "kennt keinen Effort",
        ),
        (
            vec!["--backend", "codex", "--effort", "max"],
            "codex kennt den Effort max nicht",
        ),
        (
            vec!["--backend", "local", "--effort", "xhigh"],
            "local kennt den Effort xhigh nicht",
        ),
        (
            vec![
                "--backend",
                "local",
                "--effort",
                "low",
                "--reasoning",
                "high",
            ],
            "widersprechen sich",
        ),
    ] {
        let o = run(&args);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {}", stderr(&o));
        assert!(stderr(&o).contains(teil), "{args:?}: {}", stderr(&o));
    }
}

#[test]
fn ungueltige_stufe_wird_vom_parser_abgelehnt() {
    let o = run(&["--effort", "ultra"]);
    assert_eq!(o.status.code(), Some(2));
}
