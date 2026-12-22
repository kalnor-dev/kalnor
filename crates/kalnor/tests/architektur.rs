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
