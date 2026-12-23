//! Statische Schichtgrenze fuer direkte Runtime- und HTTP-Framework-Zugriffe.
//! Auch plattformspezifische Dateien ausserhalb des aktuellen Builds pruefen.

use std::fs;
use std::path::Path;

/// Tokio ist neben der Web-Oberflaeche nur an den zwei Plattformraendern
/// freigegeben. Neue Desktop-Module erhalten die Ausnahme nicht automatisch.
fn erlaubt(pfad: &str, name: &str) -> bool {
    if pfad.starts_with("kalnor/src/web/") {
        return true;
    }
    name == "tokio"
        && matches!(
            pfad,
            "kalnor/src/geheimnis_proxy.rs"
                | "desktop/src/atspi.rs"
                | "desktop/src/kwin.rs"
                | "desktop/src/mcp.rs"
                | "desktop/src/portal.rs"
                | "desktop/src/sitzung.rs"
                | "desktop/src/bin/kalnor-desktop-mcp.rs"
        )
}

fn pruefe_quellen(basis: &Path, ordner: &Path) {
    for eintrag in fs::read_dir(ordner).unwrap() {
        let eintrag = eintrag.unwrap();
        let pfad = eintrag.path();
        if eintrag.file_type().unwrap().is_dir() {
            pruefe_quellen(basis, &pfad);
        } else if pfad.extension().is_some_and(|ext| ext == "rs") {
            let relativ = pfad
                .strip_prefix(basis)
                .unwrap()
                .to_str()
                .unwrap()
                .replace('\\', "/");
            let inhalt = fs::read_to_string(&pfad).unwrap();
            for (nr, zeile) in inhalt.lines().enumerate() {
                let code = zeile.split("//").next().unwrap();
                for name in code.split(|c: char| !c.is_alphanumeric() && c != '_') {
                    if matches!(name, "tokio" | "axum") {
                        assert!(
                            erlaubt(&relativ, name),
                            "{relativ}:{} verwendet {name} ausserhalb der erlaubten Schichten",
                            nr + 1
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn synchroner_kern_und_eng_begrenzte_plattformadapter() {
    let basis = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for krate in fs::read_dir(basis).unwrap() {
        let src = krate.unwrap().path().join("src");
        if src.is_dir() {
            pruefe_quellen(basis, &src);
        }
    }
    assert!(!erlaubt("kalnor/src/chat/mod.rs", "tokio"));
    assert!(!erlaubt("desktop/src/mcp.rs", "axum"));
    assert!(!erlaubt("desktop/src/neu.rs", "tokio"));
    assert!(!erlaubt("kalnor/src/geheimnis_proxy.rs", "axum"));
}

const SCHICHTEN: &[&str] = &[
    "kalnor-geheimnis",
    "kalnor-protokoll",
    "kalnor-sandbox",
    "kalnor-arbeitskopie",
    "kalnor-mcp",
    "kalnor-desktop",
    "kalnor-ledger",
    "kalnor-lebenszyklus",
    "kalnor-runner",
    "kalnor-provider",
    "kalnor",
];

fn schicht_index(name: &str) -> Option<usize> {
    SCHICHTEN.iter().position(|&s| s == name)
}

#[test]
fn schichten_und_abhaengigkeiten_aus_cargo_metadata() {
    let out = std::process::Command::new(env!("CARGO"))
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .output()
        .expect("cargo metadata");
    assert!(
        out.status.success(),
        "cargo metadata fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("gueltiges JSON aus cargo metadata");
    let packages = meta["packages"]
        .as_array()
        .expect("packages-Array in cargo metadata");

    assert_eq!(
        packages.len(),
        SCHICHTEN.len(),
        "Anzahl der Workspace-Crates weicht von SCHICHTEN ab"
    );

    for pkg in packages {
        let pkg_name = pkg["name"].as_str().expect("Crate-Name");
        let pkg_idx = schicht_index(pkg_name)
            .unwrap_or_else(|| panic!("undokumentiertes Workspace-Crate: {pkg_name}"));

        let manifest_path = pkg["manifest_path"].as_str().expect("manifest_path");
        let manifest = fs::read_to_string(manifest_path).expect("Cargo.toml lesbar");
        assert!(
            manifest.contains("[lints]") && manifest.contains("workspace = true"),
            "{manifest_path} muss [lints] workspace = true erben"
        );

        let deps = pkg["dependencies"].as_array().expect("dependencies-Array");
        for dep in deps {
            if !dep["kind"].is_null() {
                continue;
            }
            let dep_name = dep["name"].as_str().expect("Dependency-Name");
            if let Some(dep_idx) = schicht_index(dep_name) {
                assert!(
                    dep_idx < pkg_idx,
                    "Schichtverletzung: {pkg_name} (Schicht {pkg_idx}) darf nicht von {dep_name} (Schicht {dep_idx}) abhaengen"
                );
            }
            if dep_name == "axum" {
                assert_eq!(pkg_name, "kalnor", "axum nur in kalnor erlaubt");
            }
            if dep_name == "tokio" {
                assert!(
                    matches!(pkg_name, "kalnor" | "kalnor-desktop"),
                    "tokio nur in kalnor oder kalnor-desktop erlaubt, nicht in {pkg_name}"
                );
            }
        }
    }
}
