//! Bauzeit-Metadaten: Git-Commit fuer das Selbsttest-Protokoll.
//!
//! Der Hash wird ohne neue Abhaengigkeit aus dem Repository gelesen. Schlaegt
//! `git` fehl (z. B. Quellarchiv ohne Repository), bleibt der Wert unbekannt.

fn main() {
    let hash = git_hash().unwrap_or_else(|| "unbekannt".to_owned());
    println!("cargo:rustc-env=KALNOR_GIT_HASH={hash}");
}

fn git_hash() -> Option<String> {
    let ausgabe = std::process::Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        .ok()?;
    if !ausgabe.status.success() {
        return None;
    }
    let text = String::from_utf8(ausgabe.stdout).ok()?;
    Some(text.trim().to_owned())
}
