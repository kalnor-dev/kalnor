//! Integrationstests fuer `kalnor standards` (`show`, `help`, `check`) und
//! das `.kalnor/standards.json`-Override-Verhalten am echten Binary.

mod gemeinsam;

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} fehlgeschlagen: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn standards_help_und_show_liefern_vollstaendigen_katalog_und_defaults() {
    let ort = tempfile::tempdir().unwrap();
    let cfg = ort.path().join("cfg");
    let proj = ort.path().join("proj");
    fs::create_dir_all(&cfg).unwrap();
    fs::create_dir_all(&proj).unwrap();

    let help = gemeinsam::kalnor_befehl()
        .env("KALNOR_CONFIG", &cfg)
        .args(["standards", "help", "--json"])
        .output()
        .unwrap();
    assert!(help.status.success());
    let kat: Value = serde_json::from_slice(&help.stdout).unwrap();
    let liste = kat.as_array().unwrap();
    assert!(liste.iter().any(|e| e["key"] == "clean_code"));
    assert!(liste.iter().any(|e| e["key"] == "versioning"));

    let show = gemeinsam::kalnor_befehl()
        .env("KALNOR_CONFIG", &cfg)
        .args(["standards", "show", "--cwd"])
        .arg(&proj)
        .arg("--json")
        .output()
        .unwrap();
    assert!(show.status.success());
    let daten: Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(daten["standards"]["commit_style"], "conventional");
    assert_eq!(daten["standards"]["versioning"], "semver");
    assert_eq!(daten["quelle_global"], false);
    assert_eq!(daten["quelle_projekt"], false);
    assert!(
        daten["guide"]
            .as_str()
            .unwrap()
            .contains("Conventional Commits")
    );
}

#[test]
fn standards_check_prueft_commits_semver_und_projekt_override() {
    let ort = tempfile::tempdir().unwrap();
    let cfg = ort.path().join("cfg");
    let proj = ort.path().join("proj");
    fs::create_dir_all(&cfg).unwrap();
    fs::create_dir_all(&proj).unwrap();

    git(&proj, &["init", "-b", "feat/standards-probe"]);
    git(&proj, &["config", "user.name", "Test"]);
    git(&proj, &["config", "user.email", "test@example.invalid"]);
    fs::write(proj.join("VERSION"), "0.2.0\n").unwrap();
    git(&proj, &["add", "VERSION"]);
    git(&proj, &["commit", "-m", "feat(core): ersten Stand anlegen"]);

    let gut = gemeinsam::kalnor_befehl()
        .env("KALNOR_CONFIG", &cfg)
        .args(["standards", "check", "--root"])
        .arg(&proj)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(
        gut.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&gut.stderr)
    );
    let bericht: Value = serde_json::from_slice(&gut.stdout).unwrap();
    assert_eq!(bericht["errors"], 0);

    // Schlechter Commit-Betreff + ungueltige SemVer -> Exit 1 mit Error-Befunden.
    fs::write(proj.join("VERSION"), "kaputt\n").unwrap();
    git(&proj, &["add", "VERSION"]);
    git(&proj, &["commit", "-m", "schnelle Aenderung ohne Typ"]);

    let schlecht = gemeinsam::kalnor_befehl()
        .env("KALNOR_CONFIG", &cfg)
        .args(["standards", "check", "--root"])
        .arg(&proj)
        .args(["--commits", "2", "--json"])
        .output()
        .unwrap();
    assert_eq!(schlecht.status.code(), Some(1));
    let bericht_rot: Value = serde_json::from_slice(&schlecht.stdout).unwrap();
    assert!(bericht_rot["errors"].as_u64().unwrap() >= 2);

    // Projekt-Override schaltet Commit- und Versionspruefung ab -> wieder Exit 0.
    fs::create_dir_all(proj.join(".kalnor")).unwrap();
    fs::write(
        proj.join(".kalnor/standards.json"),
        r#"{"commit_style":"off","versioning":"off"}"#,
    )
    .unwrap();
    let ueberschrieben = gemeinsam::kalnor_befehl()
        .env("KALNOR_CONFIG", &cfg)
        .args(["standards", "check", "--root"])
        .arg(&proj)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(ueberschrieben.status.code(), Some(0));

    // Kaputte Projekt-Override-Datei -> Exit 2 (Bedien-/Konfigfehler).
    fs::write(proj.join(".kalnor/standards.json"), r#"{"unbekannt":1}"#).unwrap();
    let kaputt = gemeinsam::kalnor_befehl()
        .env("KALNOR_CONFIG", &cfg)
        .args(["standards", "check", "--root"])
        .arg(&proj)
        .output()
        .unwrap();
    assert_eq!(kaputt.status.code(), Some(2));
}
