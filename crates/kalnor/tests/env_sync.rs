//! CLI-Regressionspruefungen mit leerer Prozessumgebung und eigenem HOME.

mod gemeinsam;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::json;

const MARKER: &str = "synthetic-webhook-89641";

fn env(home: &Path) -> Command {
    let mut cmd = gemeinsam::kalnor_befehl_leer();
    cmd.env("HOME", home)
        .env("PATH", home)
        .env("KALNOR_CONFIG", home.join("config"))
        .env("KALNOR_DATA", home.join("data"))
        .current_dir(home)
        .arg("env");
    cmd
}

#[test]
fn hooks_geben_bei_gemischten_scopes_nur_schreibbare_unterordner_frei() {
    let t = tempfile::tempdir().unwrap();
    let home = t.path();
    let repo = home.join("wissen");
    for d in [".codex", "config", "wissen/private", "wissen/work"] {
        fs::create_dir_all(home.join(d)).unwrap();
    }
    let toml = home.join(".codex/config.toml");
    fs::write(&toml, "[sandbox_workspace_write]\nwritable_roots = []\n").unwrap();
    for schreiben in [false, true] {
        let sources = json!({"version":1,"sources":{
            "private":{"root":repo,"read":true,"write":schreiben},
            "work":{"root":repo,"read":true,"write":false}
        }});
        fs::write(home.join("config/sources.json"), sources.to_string()).unwrap();
        let r = env(home).arg("hooks").output().unwrap();
        assert!(r.status.success(), "{r:?}");
        let text = fs::read_to_string(&toml).unwrap();
        let soll = if schreiben {
            json!([repo.join("private")])
        } else {
            json!([])
        };
        assert!(
            text.contains(&format!("writable_roots = {soll}\n")),
            "{text}"
        );
    }
}

#[test]
fn sync_registriert_nur_vermittler_ohne_zugang_in_argv_oder_dateien() {
    let t = tempfile::tempdir().unwrap();
    let home = t.path();
    for d in [".kimi-code", ".gemini/config", "config/secrets"] {
        fs::create_dir_all(home.join(d)).unwrap();
    }
    fs::write(home.join("config/profile"), "desktop").unwrap();
    fs::write(
        home.join("config/secrets/mcp.env"),
        format!("HA_MCP_URL=https://test.invalid/webhook/{MARKER}"),
    )
    .unwrap();
    let server = json!({
        "name": "home_assistant",
        "profile": ["desktop"],
        "agents": ["claude", "codex", "kimi", "agy", "native"],
        "transport": "http",
        "url": "${HA_MCP_URL}"
    });
    fs::write(
        home.join("environment.json"),
        json!({"mcp":[server]}).to_string(),
    )
    .unwrap();
    for exe in ["claude", "codex"] {
        let pfad = home.join(exe);
        fs::write(
            &pfad,
            r#"#!/usr/bin/python3 -I
import sys
if sys.argv[1:3] == ["mcp", "add"]:
    with open(sys.argv[0]+".args","w") as f:
        f.write(" ".join(sys.argv[1:]))
"#,
        )
        .unwrap();
        fs::set_permissions(pfad, fs::Permissions::from_mode(0o700)).unwrap();
    }
    for trocken in [true, false] {
        let mut cmd = env(home);
        cmd.args(["sync", "--env-dir"]).arg(home);
        if trocken {
            cmd.arg("--dry-run");
        }
        let r = cmd.output().unwrap();
        assert!(r.status.success(), "{r:?}");
        assert!(!String::from_utf8_lossy(&r.stdout).contains(MARKER));
        assert!(!String::from_utf8_lossy(&r.stderr).contains(MARKER));
        for datei in [
            ".kimi-code/mcp.json",
            ".gemini/config/mcp_config.json",
            "claude.args",
            "codex.args",
        ] {
            let pfad = home.join(datei);
            if trocken {
                assert!(!pfad.exists());
                continue;
            }
            let text = fs::read_to_string(pfad).unwrap();
            assert!(text.contains("mcp-webhook") && !text.contains(MARKER));
            assert!(!text.contains("https://test.invalid") && !text.contains("HA_MCP_URL"));
        }
    }
}

#[test]
fn webhook_nutzt_lokale_datei_erst_zur_laufzeit_und_schwaerzt_echos() {
    let t = tempfile::tempdir().unwrap();
    let home = t.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/webhook/{MARKER}", listener.local_addr().unwrap());
    assert!(
        !env(home)
            .arg("mcp-webhook")
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::create_dir_all(home.join("config/secrets")).unwrap();
    for ungueltig in [
        format!("http://test.invalid/webhook/{MARKER}"),
        "https://test.invalid/webhook/abc123".into(),
    ] {
        fs::write(
            home.join("config/secrets/mcp.env"),
            format!("HA_MCP_URL={ungueltig}"),
        )
        .unwrap();
        let unsicher = env(home).arg("mcp-webhook").output().unwrap();
        assert!(!unsicher.status.success());
        assert!(!String::from_utf8_lossy(&unsicher.stderr).contains(&ungueltig));
    }
    fs::write(
        home.join("config/secrets/mcp.env"),
        format!("HA_MCP_URL={url}"),
    )
    .unwrap();
    let server = std::thread::spawn(move || {
        for id in 1..=2 {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut headers).unwrap() > 0);
            }
            assert!(headers.starts_with(&format!("POST /webhook/{MARKER} ")));
            let headers = headers.to_ascii_lowercase();
            if id == 2 {
                assert!(headers.contains("mcp-session-id: test-session"));
                assert!(headers.contains("mcp-protocol-version: 2025-06-18"));
            }
            let len = headers
                .lines()
                .find_map(|s| s.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            reader.read_exact(&mut vec![0; len]).unwrap();
            let body = json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2025-06-18","echo":url}}).to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nMcp-Session-Id: test-session\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    let mut kind = env(home)
        .arg("mcp-webhook")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = kind.stdin.take().unwrap();
    for (id, method) in [(1, "initialize"), (2, "tools/list")] {
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method})
        )
        .unwrap();
    }
    drop(stdin);
    let r = kind.wait_with_output().unwrap();
    assert!(r.status.success(), "{r:?}");
    server.join().unwrap();
    let text = String::from_utf8(r.stdout).unwrap();
    assert_eq!(text.lines().count(), 2);
    assert!(!text.contains(MARKER));
    assert!(!String::from_utf8_lossy(&r.stderr).contains(MARKER));
}
