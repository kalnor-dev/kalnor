//! Synthetische CLI-Vertraege des Unix-Antigravity-Adapters.

#![cfg(not(windows))]

mod gemeinsam;

use std::fs::File;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

fn antwort(output: Output) -> Value {
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert!(output.stdout.ends_with(b"\n"));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("DO_NOT_ECHO"));
    serde_json::from_str(&text).unwrap()
}

fn aufruf_in(cwd: &Path, input: &[u8]) -> Value {
    let mut kind = gemeinsam::kalnor_befehl_leer()
        .current_dir(cwd)
        .args(["hook", "agy-adapter"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    kind.stdin.take().unwrap().write_all(input).unwrap();
    antwort(kind.wait_with_output().unwrap())
}

fn aufruf(input: &[u8]) -> Value {
    let cwd = tempfile::tempdir().unwrap();
    let antwort = aufruf_in(cwd.path(), input);
    assert_eq!(std::fs::read_dir(cwd.path()).unwrap().count(), 0);
    antwort
}

#[test]
fn agy_ungueltiges_json_und_ungueltige_schreibpfade_sperren_mit_exit_null() {
    for input in [b"{DO_NOT_ECHO".as_slice(), b"{\xff", b"null"] {
        assert_eq!(aufruf(input)["decision"], "deny");
    }
    for name in ["write_file", "edit_file"] {
        for args in [
            json!({}),
            json!({"Path": 7}),
            json!({"Path": "relativ"}),
            json!({"Path": "/synthetisch\nDO_NOT_ECHO"}),
        ] {
            let event = json!({
                "hookEventName": "PreToolUse",
                "toolCall": {"name": name, "args": args}
            });
            assert_eq!(aufruf(event.to_string().as_bytes())["decision"], "deny");
        }
    }
    // Missing/relative session cwd without args.Cwd must deny.
    let event_rel_cwd = json!({
        "hookEventName": "PreToolUse",
        "cwd": "relativ",
        "toolCall": {"name": "run_command", "args": {"CommandLine": "DO_NOT_ECHO"}}
    });
    assert_eq!(
        aufruf(event_rel_cwd.to_string().as_bytes())["decision"],
        "deny"
    );
    // Explicit invalid args.Cwd must deny even when session cwd is valid.
    let event_bad_arg_cwd = json!({
        "hookEventName": "PreToolUse",
        "cwd": "/synthetisch",
        "toolCall": {"name": "run_command", "args": {"CommandLine": "DO_NOT_ECHO", "Cwd": "relativ"}}
    });
    assert_eq!(
        aufruf(event_bad_arg_cwd.to_string().as_bytes())["decision"],
        "deny"
    );
    // Omitted args.Cwd with valid absolute session cwd falls back to session cwd -> ask.
    let event_valid_cwd = json!({
        "hookEventName": "PreToolUse",
        "cwd": "/synthetisch",
        "toolCall": {"name": "run_command", "args": {"CommandLine": "DO_NOT_ECHO"}}
    });
    assert_eq!(
        aufruf(event_valid_cwd.to_string().as_bytes())["decision"],
        "ask"
    );
}

#[test]
fn agy_antwortet_bis_zum_leselimit_und_sperrt_darueber() {
    const LIMIT: usize = 1024 * 1024;
    for groesse in [LIMIT - 1, LIMIT, LIMIT + 1] {
        let mut input = br#"{"hookEventName":"Other","fuellung":""#.to_vec();
        let ende = b"\"}";
        let frei = groesse - input.len() - ende.len();
        input.extend_from_slice("\u{fc}".repeat(frei / 2).as_bytes());
        input.extend(std::iter::repeat_n(b'x', frei % 2));
        input.extend_from_slice(ende);
        assert_eq!(input.len(), groesse);
        assert!(std::str::from_utf8(&input).unwrap().chars().count() < LIMIT - 1);
        let erwartet = if groesse <= LIMIT {
            json!({})
        } else {
            json!({"decision": "deny", "reason": "Antigravity hook input exceeds 1 MiB"})
        };
        assert_eq!(aufruf(&input), erwartet);
    }
}

#[test]
fn agy_write_und_edit_nutzen_den_archiv_guard_ohne_dateioperation() {
    let hook = tempfile::tempdir().unwrap();
    let archiv = tempfile::tempdir().unwrap();
    let marker = archiv.path().join(".archive-frozen");
    let regeln = "frei-neu.txt\nfrei-bestehend.txt\n";
    std::fs::write(&marker, regeln).unwrap();
    let freier_bestand = archiv.path().join("frei-bestehend.txt");
    let gesperrter_bestand = archiv.path().join("gesperrt-bestehend.txt");
    let freies_ziel = archiv.path().join("frei-neu.txt");
    let gesperrtes_ziel = archiv.path().join("gesperrt-neu.txt");
    for pfad in [&freier_bestand, &gesperrter_bestand] {
        std::fs::write(pfad, "synthetischer Bestand").unwrap();
    }
    for (name, pfad, soll) in [
        ("write_file", &freies_ziel, "ask"),
        ("write_file", &gesperrtes_ziel, "deny"),
        ("edit_file", &freier_bestand, "ask"),
        ("edit_file", &gesperrter_bestand, "deny"),
    ] {
        assert!(pfad.is_absolute());
        let event = json!({
            "hookEventName": "PreToolUse",
            "cwd": hook.path(),
            "toolCall": {"name": name, "args": {"Path": pfad}}
        });
        let antwort = aufruf_in(hook.path(), event.to_string().as_bytes());
        assert_eq!(antwort["decision"], soll);
        if soll == "deny" {
            let grund = antwort["reason"].as_str().unwrap();
            assert!(grund.contains(".archive-frozen"));
            assert!(grund.contains(pfad.file_name().unwrap().to_str().unwrap()));
        } else {
            assert_eq!(antwort, json!({"decision": "ask"}));
        }
    }
    assert!(!freies_ziel.exists());
    assert!(!gesperrtes_ziel.exists());
    for pfad in [freier_bestand, gesperrter_bestand] {
        assert_eq!(
            std::fs::read_to_string(pfad).unwrap(),
            "synthetischer Bestand"
        );
    }
    assert_eq!(std::fs::read_to_string(marker).unwrap(), regeln);
    assert_eq!(std::fs::read_dir(archiv.path()).unwrap().count(), 3);
    assert_eq!(std::fs::read_dir(hook.path()).unwrap().count(), 0);
}

#[test]
fn agy_misst_git_im_werkzeugordner_statt_im_hook_oder_sitzungsordner() {
    let tmp = tempfile::tempdir().unwrap();
    let hook = tmp.path().join("hook");
    let werkzeug = tmp.path().join("werkzeug");
    for repo in [&hook, &werkzeug] {
        std::fs::create_dir(repo).unwrap();
        let ausgabe = Command::new("env")
            .current_dir(repo)
            .args([
                "-i",
                "PATH=/usr/bin:/bin",
                "GIT_CONFIG_NOSYSTEM=1",
                "GIT_CONFIG_GLOBAL=/dev/null",
                "git",
                "init",
                "--quiet",
                "--template=",
            ])
            .output()
            .unwrap();
        assert!(ausgabe.status.success());
    }
    let neutral = hook.join("guide.txt");
    let geschuetzt = werkzeug.join("secrets-fixture/marker.txt");
    std::fs::create_dir(geschuetzt.parent().unwrap()).unwrap();
    std::fs::write(&neutral, "synthetisch").unwrap();
    std::fs::write(&geschuetzt, "synthetisch").unwrap();

    let mut event = json!({
        "hookEventName": "PreToolUse",
        "cwd": hook,
        "toolCall": {
            "name": "run_command",
            "args": {"CommandLine": "git add -- .", "Cwd": werkzeug}
        }
    });
    let verweigert = aufruf_in(&hook, event.to_string().as_bytes());
    assert_eq!(verweigert["decision"], "deny");
    assert!(
        verweigert["reason"]
            .as_str()
            .unwrap()
            .contains("secrets-fixture/marker.txt")
    );
    event["cwd"] = json!(werkzeug);
    event["toolCall"]["args"]["Cwd"] = json!(hook);
    assert_eq!(
        aufruf_in(&werkzeug, event.to_string().as_bytes()),
        json!({"decision": "ask"})
    );
    for repo in [&hook, &werkzeug] {
        assert!(!repo.join(".git/index").exists());
    }
    assert_eq!(std::fs::read_to_string(neutral).unwrap(), "synthetisch");
    assert_eq!(std::fs::read_to_string(geschuetzt).unwrap(), "synthetisch");
}

#[test]
fn agy_unlesbarer_stdin_sperrt_mit_exit_null() {
    let cwd = tempfile::tempdir().unwrap();
    // Ein Verzeichnis laesst sich unter Unix oeffnen, der Lesezugriff
    // auf den stdin-Dateideskriptor scheitert mit EISDIR.
    let stdin = File::open(cwd.path()).unwrap();
    let output = gemeinsam::kalnor_befehl_leer()
        .current_dir(cwd.path())
        .args(["hook", "agy-adapter"])
        .stdin(stdin)
        .output()
        .unwrap();
    assert_eq!(antwort(output)["decision"], "deny");
}
