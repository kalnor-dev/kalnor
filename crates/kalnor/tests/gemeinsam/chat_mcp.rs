//! Synthetischer MCP-Katalog für Chat-Abnahmetests mit und ohne Terminal.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::json;

/// Registry mit `fakemcp`, Einstufung und Skills in einem eigenen HOME.
pub(super) fn vorbereiten(wurzel: &Path) -> (PathBuf, PathBuf) {
    let home = wurzel.join("home");
    let protokoll = wurzel.join("aufrufe.jsonl");
    let fakemcp = super::gemeinsam::hilfsbinary("fakemcp");
    let schreibe = |pfad: PathBuf, text: String| {
        fs::create_dir_all(pfad.parent().unwrap()).unwrap();
        fs::write(pfad, text).unwrap();
    };
    schreibe(
        home.join("wissen/ai/environment.json"),
        json!({"repo_basis": home.join("repos"), "mcp": [{
            "name": "fakemcp", "agents": ["native"], "profile": ["desktop"],
            "transport": "stdio", "command": fakemcp,
            "args": [json!({"protokoll_datei": protokoll}).to_string()],
            "hinweis": "Lokaler Testserver"}]})
        .to_string(),
    );
    schreibe(home.join("wissen/secrets/mcp.env"), String::new());
    schreibe(
        home.join("skills/beispiel/SKILL.md"),
        "---\nname: beispiel\ndescription: Ein Beispiel-Skill.\n---\nInhalt\n".to_owned(),
    );
    schreibe(
        home.join(".config/kalnor/catalog.v1.json"),
        json!({"registry": home.join("wissen/ai/environment.json"),
               "skills": [home.join("skills")], "profile": "desktop",
               "servers": {"fakemcp": {"provides_private": false,
                   "provides_untrusted": false, "can_send": false}}})
        .to_string(),
    );
    (home, protokoll)
}
