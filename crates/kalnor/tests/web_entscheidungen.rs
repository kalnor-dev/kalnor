//! Fuehrt die Web-Interaktionen mit synthetischen DOM- und HTTP-Antworten aus.

use std::process::Command;

#[test]
fn freigaben_und_modellwahl_in_node() {
    let ausgabe = Command::new("node")
        .arg("tests/js/web_entscheidungen.js")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output();
    if let Err(fehler) = &ausgabe
        && fehler.kind() == std::io::ErrorKind::NotFound
    {
        eprintln!("Node fehlt, Web-Interaktionen bleiben ungeprueft");
        return;
    }
    let ausgabe = ausgabe.expect("Node starten");
    assert!(
        ausgabe.status.success(),
        "{}{}",
        String::from_utf8_lossy(&ausgabe.stdout),
        String::from_utf8_lossy(&ausgabe.stderr)
    );
}
