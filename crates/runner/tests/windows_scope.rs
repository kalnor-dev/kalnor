//! Synthetische Ablehnungspruefung fuer Linux-Teststarter auf Windows.

#![cfg(windows)]

use std::process::Command;

#[test]
fn linux_teststarter_scheitern_ohne_dateien_oder_standardausgabe() {
    let verzeichnis = tempfile::tempdir().unwrap();
    for binary in [
        env!("CARGO_BIN_EXE_fakeclaude"),
        env!("CARGO_BIN_EXE_fakecodex"),
        env!("CARGO_BIN_EXE_testkind"),
    ] {
        let ausgabe = Command::new(binary)
            .current_dir(verzeichnis.path())
            .args(["__kalnor_trampoline__", ".", "--", "synthetic.exe"])
            .output()
            .unwrap();
        assert!(!ausgabe.status.success());
        assert!(ausgabe.stdout.is_empty());
        assert!(String::from_utf8_lossy(&ausgabe.stderr).contains("Linux-Supervisor"));
        assert!(
            std::fs::read_dir(verzeichnis.path())
                .unwrap()
                .next()
                .is_none()
        );
    }
}
