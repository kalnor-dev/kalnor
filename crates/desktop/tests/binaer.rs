//! Der echte Server als Prozess: Einschalter, MCP-Handshake, Werkzeugliste.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

fn befehl(dir: &std::path::Path, konfig: Option<&str>) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_kalnor-desktop-mcp"));
    let pfad = dir.join("desktop.v1.json");
    if let Some(k) = konfig {
        std::fs::write(&pfad, k).unwrap();
    }
    c.arg("--config").arg(&pfad);
    c.env_clear()
        .env("XDG_RUNTIME_DIR", dir)
        .env("TMPDIR", dir)
        .env("LOCALAPPDATA", dir);
    c
}

#[test]
fn ohne_konfig_oder_mit_false_startet_der_server_nicht() {
    let d = tempfile::tempdir().unwrap();
    for k in [
        None,
        Some("{}"),
        Some(r#"{"desktop_bedienen":false,"allowlist":["org.kde.kcalc"]}"#),
    ] {
        let out = befehl(d.path(), k).stdin(Stdio::null()).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{k:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("desktop_bedienen is disabled"));
    }
}

#[test]
fn eingeschaltet_spricht_mcp_und_lehnt_ohne_sitzung_ab() {
    let d = tempfile::tempdir().unwrap();
    let mut kind = befehl(
        d.path(),
        Some(r#"{"desktop_bedienen":true,"modus":"allowlist"}"#),
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    let mut ein = kind.stdin.take().unwrap();
    let mut aus = BufReader::new(kind.stdout.take().unwrap());
    let mut frage = |v: Value| -> Value {
        writeln!(ein, "{v}").unwrap();
        let mut z = String::new();
        aus.read_line(&mut z).unwrap();
        serde_json::from_str(&z).unwrap()
    };
    let init = frage(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    let liste = frage(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let tools = liste["result"]["tools"].as_array().unwrap();
    let ro = |n: &str| {
        tools.iter().find(|t| t["name"] == n).unwrap()["annotations"]["readOnlyHint"].clone()
    };
    assert_eq!(ro("desktop_screenshot"), true);
    assert_eq!(ro("desktop_window_info"), true);
    assert_eq!(ro("desktop_baum"), true);
    for n in [
        "desktop_aktion",
        "desktop_text_setzen",
        "desktop_wert_setzen",
        "desktop_click",
        "desktop_type",
        "desktop_key",
        "desktop_scroll",
        "desktop_start",
        "desktop_stop",
    ] {
        assert_eq!(ro(n), false, "{n}");
    }
    let r = frage(
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"desktop_click","arguments":{"x":1,"y":1}}}),
    );
    assert_eq!(r["result"]["isError"], true);
    assert!(
        r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("No active session")
    );
    // Start einer Nicht-Allowlist-App: abgelehnt, bevor das Portal angefragt wird
    let r = frage(
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"desktop_start","arguments":{"app_id":"org.kde.kcalc"}}}),
    );
    assert!(
        r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("allowlist")
    );
    drop(ein);
    assert!(kind.wait().unwrap().success());
}

/// Vorgabe des Kerns per Umgebung: andere App als vorgegeben wird abgelehnt, bevor
/// irgendetwas angefragt wird; App ohne gueltiges Ende startet nicht (Exit 2).
#[test]
fn vorgabe_aus_der_umgebung_bindet_die_app_und_ist_fail_closed() {
    let d = tempfile::tempdir().unwrap();
    let out = befehl(d.path(), Some(r#"{"desktop_bedienen":true}"#))
        .env("KALNOR_DESKTOP_SESSION_APP", "org.kde.kcalc")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("KALNOR_DESKTOP_SESSION_ENDE"));

    let mut kind = befehl(
        d.path(),
        Some(r#"{"desktop_bedienen":true,"allowlist":["org.kde.kcalc","org.kde.kate"]}"#),
    )
    .env("KALNOR_DESKTOP_SESSION_APP", "org.kde.kcalc")
    .env("KALNOR_DESKTOP_SESSION_ENDE", "4102444800")
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    let mut ein = kind.stdin.take().unwrap();
    let mut aus = BufReader::new(kind.stdout.take().unwrap());
    for modus in ["hintergrund", "pixel"] {
        writeln!(
            ein,
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"desktop_start",
                "arguments":{"app_id":"org.kde.kate","modus":modus}}})
        )
        .unwrap();
        let mut z = String::new();
        aus.read_line(&mut z).unwrap();
        let r: Value = serde_json::from_str(&z).unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert!(
            r["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("only control 'org.kde.kcalc'")
        );
    }
    drop(ein);
    assert!(kind.wait().unwrap().success());
}

#[cfg(windows)]
#[test]
fn pixel_modus_startet_unter_windows_keine_sitzung() {
    let d = tempfile::tempdir().unwrap();
    let mut kind = befehl(
        d.path(),
        Some(r#"{"desktop_bedienen":true,"apps":{"probe.exe":"erlaubt"},"modus":"allowlist"}"#),
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    let mut ein = kind.stdin.take().unwrap();
    let mut aus = BufReader::new(kind.stdout.take().unwrap());
    for (id, name, args, meldung) in [
        (
            1,
            "desktop_start",
            json!({"app_id":"probe.exe","modus":"pixel"}),
            "Pixel mode",
        ),
        (
            2,
            "desktop_click",
            json!({"x":1,"y":1}),
            "No active session",
        ),
    ] {
        writeln!(
            ein,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}})
        )
        .unwrap();
        let mut zeile = String::new();
        aus.read_line(&mut zeile).unwrap();
        let antwort: Value = serde_json::from_str(&zeile).unwrap();
        assert_eq!(antwort["result"]["isError"], true);
        assert!(
            antwort["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(meldung)
        );
    }
    drop(ein);
    assert!(kind.wait().unwrap().success());
}
