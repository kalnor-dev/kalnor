#![cfg(windows)]

mod gemeinsam;

use std::io::Write;
use std::process::Stdio;

#[test]
fn pre_tool_use_blocks_without_running_tools_or_touching_files() {
    let home = tempfile::tempdir().unwrap();
    let sentinel = home.path().join("existing.txt");
    std::fs::write(&sentinel, b"original").unwrap();
    let payloads = [
        serde_json::json!({"tool_name": "Read", "tool_input": {"file_path": "existing.txt"}}).to_string(),
        serde_json::json!({"tool_name": "Write", "tool_input": {"file_path": "existing.txt", "content": "changed"}}).to_string(),
        serde_json::json!({"tool_name": "Bash", "tool_input": {"command": "echo changed > unexpected.txt"}}).to_string(),
        "{invalid".to_owned(),
        String::new(),
    ];

    for payload in payloads {
        let mut child = gemeinsam::kalnor_befehl_leer()
            .args(["hook", "pre-tool-use"])
            .current_dir(home.path())
            .env("USERPROFILE", home.path())
            .env("SystemRoot", std::env::var_os("SystemRoot").unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A guard that never reads stdin may exit before the pipe accepts input.
        if let Err(error) = child.stdin.take().unwrap().write_all(payload.as_bytes()) {
            assert!(matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::NotConnected
            ));
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).starts_with("BLOCKIERT:"));
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"original");
        assert_eq!(home.path().read_dir().unwrap().count(), 1);
    }
}
