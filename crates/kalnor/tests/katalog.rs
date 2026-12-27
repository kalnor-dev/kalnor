#![cfg(target_os = "linux")]

mod gemeinsam;

use std::path::Path;
use std::process::Output;

use serde_json::{Value, json};

const GEHEIM: &str = "MARKANTES_TEST_GEHEIMNIS_R17_789";

fn schreiben(pfad: &Path, text: &str) {
    std::fs::create_dir_all(pfad.parent().unwrap()).unwrap();
    std::fs::write(pfad, text).unwrap();
}

fn vorbereiten() -> tempfile::TempDir {
    let ort = tempfile::tempdir().unwrap();
    let home = ort.path();
    schreiben(
        &home.join("wissen/ai/environment.json"),
        &json!({
            "repo_basis": home.join("repos"),
            "mcp": [
                {"name":"aktiv", "agents":["native"], "profile":["desktop"],
                 "transport":"stdio", "repo_path":"werkzeug", "command":"{repo}/server",
                 "args":["${TOKEN}", "~/daten"], "env":{"TOKEN":"${TOKEN}"}},
                {"name":"http", "agents":["native"], "profile":["desktop"],
                 "transport":"http", "url":"https://example.invalid/${TOKEN}"},
                {"name":"anderer-agent", "agents":["claude"], "profile":["desktop"],
                 "transport":"stdio", "command":"false"},
                {"name":"anderes-profil", "agents":["native"], "profile":["laptop"],
                 "transport":"stdio", "command":"false"}
            ]
        })
        .to_string(),
    );
    schreiben(
        &home.join("wissen/secrets/mcp.env"),
        &format!("TOKEN={GEHEIM}\n"),
    );
    schreiben(
        &home.join("skills/beispiel/SKILL.md"),
        "---\nname: beispiel\ndescription: Eine nützliche Beschreibung.\n---\nInhalt\n",
    );
    schreiben(
        &home.join(".config/kalnor/catalog.v1.json"),
        &json!({
            "registry": home.join("wissen/ai/environment.json"),
            "skills": [home.join("skills")],
            "profile":"desktop",
            "servers":{"aktiv":{"provides_private":false,"provides_untrusted":true,"can_send":false}}
        })
        .to_string(),
    );
    ort
}

fn aufruf(home: &Path, args: &[&str]) -> Output {
    gemeinsam::kalnor_befehl()
        .env("HOME", home)
        .env_remove("KALNOR_CONFIG")
        .env_remove("XDG_CONFIG_HOME")
        .args(["catalog", "--json"])
        .args(args)
        .output()
        .unwrap()
}

fn ausgabe(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let beide = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!beide.contains(GEHEIM));
    assert!(!beide.contains("https://"));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn katalog_filtert_registry_laesst_server_aus_und_zeigt_skills_ohne_geheimnisse() {
    let ort = vorbereiten();
    let wert = ausgabe(&aufruf(ort.path(), &[]));
    let server = wert["servers"].as_array().unwrap();
    assert_eq!(server.len(), 2);
    assert!(server.iter().any(|s| s["name"] == "aktiv"));
    assert!(server.iter().any(|s| s["name"] == "http"));
    assert_eq!(wert["skills"][0]["name"], "beispiel");
    assert!(wert.to_string().contains("nützliche Beschreibung"));
}

/// Skilltexte stehen in SKILL.md und sind Fremdtext: die Textausgabe darf weder
/// Steuerzeichen noch vorgetaeuschte Zeilen enthalten, `--json` weder C1 noch Bidi.
#[test]
fn katalog_ausgabe_filtert_steuerzeichen_aus_skilltexten() {
    let ort = vorbereiten();
    // YAML-Text in doppelten Anfuehrungszeichen: JSON-Escapes werden zu echten Zeichen.
    schreiben(
        &ort.path().join("skills/boese/SKILL.md"),
        "---\nname: \"boese\"\ndescription: \"x\\nSkill erfunden: ok\\u001b]52;c;ZXZpbA==\\u0007\\u009b31m\\u202e\\r\"\n---\nInhalt\n",
    );
    let text = gemeinsam::kalnor_befehl()
        .env("HOME", ort.path())
        .env_remove("KALNOR_CONFIG")
        .env_remove("XDG_CONFIG_HOME")
        .arg("catalog")
        .output()
        .unwrap();
    assert!(text.status.success());
    let stdout = String::from_utf8(text.stdout).unwrap();
    assert!(stdout.contains("Skill boese: x"), "{stdout:?}");
    assert!(
        !stdout
            .chars()
            .any(|c| c != '\n' && (c.is_control() || c == '\u{202e}')),
        "Steuerzeichen: {stdout:?}"
    );
    assert!(
        !stdout.lines().any(|z| z.starts_with("Skill erfunden")),
        "vorgetaeuschte Zeile: {stdout:?}"
    );
    let json = aufruf(ort.path(), &[]);
    let roh = String::from_utf8(json.stdout.clone()).unwrap();
    assert!(
        !roh.trim_end()
            .chars()
            .any(|c| c.is_control() || c == '\u{202e}'),
        "{roh:?}"
    );
    // Gleicher Inhalt nach dem Parsen: nichts wurde verfaelscht.
    let wert: Value = serde_json::from_str(&roh).unwrap();
    let beschreibung = wert["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "boese")
        .unwrap()["description"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(beschreibung.contains('\u{9b}') && beschreibung.contains('\u{202e}'));
}

#[test]
fn abgleich_liest_nur_namen_und_ignoriert_codex_unterabschnitte() {
    let ort = vorbereiten();
    schreiben(
        &ort.path().join(".claude.json"),
        &json!({"mcpServers":{
            "aktiv":{"env":{"TOKEN":GEHEIM}}, "nur-claude":{"url":GEHEIM}
        }})
        .to_string(),
    );
    schreiben(
        &ort.path().join(".codex/config.toml"),
        &format!(
            "[mcp_servers.aktiv]\ncommand = '{GEHEIM}'\n[mcp_servers.aktiv.env]\nTOKEN = '{GEHEIM}'\n[mcp_servers.aktiv.tools]\nx = true\n[mcp_servers.\"nur.codex\"]\nurl = '{GEHEIM}'\n"
        ),
    );
    let wert = ausgabe(&aufruf(ort.path(), &["--compare"]));
    let abgleich = wert["comparison"].to_string();
    assert!(abgleich.contains("nur-claude"), "{wert}");
    assert!(abgleich.contains("nur.codex"), "{wert}");
    assert!(abgleich.contains("http"), "{wert}");
    assert!(!abgleich.contains("aktiv.env"));
    assert!(!abgleich.contains("aktiv.tools"));
}

fn wissens_repo(home: &Path, name: &str) {
    schreiben(&home.join(name).join("ai/environment.json"), "{\"mcp\":[]}");
    schreiben(
        &home.join(name).join("ai/skills/test/SKILL.md"),
        "---\nname: standard\ndescription: Standardpfad\n---\n",
    );
}

#[test]
fn registry_pfad_kommt_aus_catalog_v1_json() {
    let ort = tempfile::tempdir().unwrap();
    wissens_repo(ort.path(), "repos/wissen");
    schreiben(
        &ort.path().join(".config/kalnor/catalog.v1.json"),
        "{\"registry\": \"~/repos/wissen/ai/environment.json\"}",
    );
    let wert = ausgabe(&aufruf(ort.path(), &[]));
    assert_eq!(wert["skills"][0]["name"], "standard");
}

#[test]
fn veraltete_aios_repo_datei_wird_ignoriert() {
    let ort = tempfile::tempdir().unwrap();
    wissens_repo(ort.path(), "repos/wissen");
    schreiben(&ort.path().join(".config/aios/repo"), "~/repos/wissen\n");
    let roh = aufruf(ort.path(), &[]);
    assert!(!roh.status.success());
    let stderr = String::from_utf8_lossy(&roh.stderr);
    assert!(stderr.contains("Registry not configured"), "{stderr}");
}

#[test]
fn ohne_registry_pfad_gibt_es_eine_klare_fehlermeldung() {
    let ort = tempfile::tempdir().unwrap();
    // Auch ein Repo am frueheren Standardort wird nicht mehr geraten.
    wissens_repo(ort.path(), "dev/wissen");
    let roh = aufruf(ort.path(), &[]);
    assert!(!roh.status.success());
    let stderr = String::from_utf8_lossy(&roh.stderr);
    assert!(stderr.contains("Registry not configured"), "{stderr}");
}

#[test]
fn pruefen_expandiert_startwerte_und_zaehlt_werkzeuge_ohne_geheimnisausgabe() {
    let ort = vorbereiten();
    let home = ort.path();
    let fake = gemeinsam::hilfsbinary("fakemcp");
    std::fs::create_dir_all(home.join("repos/werkzeug")).unwrap();
    std::os::unix::fs::symlink(fake, home.join("repos/werkzeug/server")).unwrap();
    schreiben(
        &home.join("server.json"),
        &json!({"pruef_env":{"TOKEN":GEHEIM},"pruef_args":[home.join("daten")],
            "stderr":true})
        .to_string(),
    );
    let registry_pfad = home.join("wissen/ai/environment.json");
    let mut registry: Value =
        serde_json::from_slice(&std::fs::read(&registry_pfad).unwrap()).unwrap();
    registry["mcp"].as_array_mut().unwrap().truncate(1);
    // Geheimnisse nur in env; in args waeren sie in der Prozessliste lesbar.
    registry["mcp"][0]["args"] = json!(["~/server.json", "~/daten"]);
    registry["mcp"][0]["env"] = json!({"TOKEN": "${TOKEN}"});
    schreiben(&registry_pfad, &registry.to_string());
    let wert = ausgabe(&aufruf(home, &["--check"]));
    assert_eq!(wert["servers"][0]["check"]["status"], "reachable");
    assert_eq!(wert["servers"][0]["check"]["tools"], 2);
    assert_eq!(wert["servers"][0]["check"]["read_only"], 1);
    // Ein Platzhalter in args macht den Server fehlerhaft, mit klarer Meldung ohne Wert.
    registry["mcp"][0]["args"] = json!(["~/server.json", "${TOKEN}", "~/daten"]);
    schreiben(&registry_pfad, &registry.to_string());
    let roh = aufruf(home, &["--check"]);
    assert_eq!(roh.status.code(), Some(1));
    let wert: Value = serde_json::from_slice(&roh.stdout).unwrap();
    assert_eq!(wert["servers"][0]["check"]["status"], "failed");
    let fehler = wert["servers"][0]["check"]["error"].as_str().unwrap();
    assert!(
        fehler.contains("placeholder") && fehler.contains("env"),
        "{fehler}"
    );
    assert!(!wert.to_string().contains(GEHEIM));
}

/// `${env:NAME}` reicht nur die drei festen Namen aus der Prozessumgebung an den Server durch; jeder
/// andere Name macht den Server fehlerhaft, ohne dass ein Wert ausgegeben wird.
#[test]
fn env_vorsatz_reicht_nur_feste_namen_an_den_server_durch() {
    const BUS: &str = "unix:path=/tmp/kalnor-test-bus";
    let ort = vorbereiten();
    let home = ort.path();
    let fake = gemeinsam::hilfsbinary("fakemcp");
    std::fs::create_dir_all(home.join("repos/werkzeug")).unwrap();
    std::os::unix::fs::symlink(fake, home.join("repos/werkzeug/server")).unwrap();
    schreiben(
        &home.join("server.json"),
        &json!({"pruef_env":{"DBUS_SESSION_BUS_ADDRESS":BUS}}).to_string(),
    );
    let registry_pfad = home.join("wissen/ai/environment.json");
    let mut registry: Value =
        serde_json::from_slice(&std::fs::read(&registry_pfad).unwrap()).unwrap();
    registry["mcp"].as_array_mut().unwrap().truncate(1);
    registry["mcp"][0]["args"] = json!(["~/server.json"]);
    registry["mcp"][0]["env"] =
        json!({"DBUS_SESSION_BUS_ADDRESS": "${env:DBUS_SESSION_BUS_ADDRESS}"});
    schreiben(&registry_pfad, &registry.to_string());
    let lauf = |home: &Path| {
        gemeinsam::kalnor_befehl()
            .env("HOME", home)
            .env("DBUS_SESSION_BUS_ADDRESS", BUS)
            .env("ANDERES_GEHEIMNIS", GEHEIM)
            .env_remove("KALNOR_CONFIG")
            .env_remove("XDG_CONFIG_HOME")
            .args(["catalog", "--json", "--check"])
            .output()
            .unwrap()
    };
    let roh = lauf(home);
    let wert = ausgabe(&roh);
    assert_eq!(wert["servers"][0]["check"]["status"], "reachable");
    // Nicht erlaubter Name: Fehler, auch wenn er in der Umgebung gesetzt ist; der Wert taucht nie auf.
    registry["mcp"][0]["env"] = json!({"X": "${env:ANDERES_GEHEIMNIS}"});
    schreiben(&registry_pfad, &registry.to_string());
    let roh = lauf(home);
    assert_eq!(roh.status.code(), Some(1));
    let wert: Value = serde_json::from_slice(&roh.stdout).unwrap();
    assert_eq!(wert["servers"][0]["check"]["status"], "failed");
    assert!(!wert.to_string().contains(GEHEIM));
    assert!(!String::from_utf8_lossy(&roh.stderr).contains(GEHEIM));
}

#[test]
fn konfig_secrets_mcp_env_hat_vorrang_vor_repo() {
    let ort = vorbereiten();
    let home = ort.path();
    let fake = gemeinsam::hilfsbinary("fakemcp");
    std::fs::create_dir_all(home.join("repos/werkzeug")).unwrap();
    std::os::unix::fs::symlink(fake, home.join("repos/werkzeug/server")).unwrap();
    let geheim_konfig = "MARKANTES_KONFIG_GEHEIMNIS_987";
    schreiben(
        &home.join(".config/kalnor/secrets/mcp.env"),
        &format!("TOKEN={geheim_konfig}\n"),
    );
    schreiben(
        &home.join("server.json"),
        &json!({"pruef_env": {"TOKEN": geheim_konfig}}).to_string(),
    );
    let registry_pfad = home.join("wissen/ai/environment.json");
    let mut registry: Value =
        serde_json::from_slice(&std::fs::read(&registry_pfad).unwrap()).unwrap();
    registry["mcp"].as_array_mut().unwrap().truncate(1);
    registry["mcp"][0]["args"] = json!(["~/server.json"]);
    registry["mcp"][0]["env"] = json!({"TOKEN": "${TOKEN}"});
    schreiben(&registry_pfad, &registry.to_string());
    let wert = ausgabe(&aufruf(home, &["--check"]));
    assert_eq!(wert["servers"][0]["check"]["status"], "reachable");
    assert!(!wert.to_string().contains(geheim_konfig));
}

#[test]
fn kalnor_umgebungsvariablen_gelangen_nie_in_stdio_mcp_kindprozesse() {
    use std::os::unix::fs::PermissionsExt as _;

    let ort = vorbereiten();
    let home = ort.path();
    let fake = gemeinsam::hilfsbinary("fakemcp");
    std::fs::create_dir_all(home.join("repos/werkzeug")).unwrap();
    let wrapper = home.join("repos/werkzeug/server");
    schreiben(
        &wrapper,
        &format!(
            "#!/bin/sh\nif env | grep -qi '^KALNOR_'; then\n  exit 99\nfi\nexec '{}' \"$@\"\n",
            fake.display()
        ),
    );
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    schreiben(
        &home.join("server.json"),
        &json!({"pruef_env": {"TOKEN": GEHEIM}}).to_string(),
    );
    let registry_pfad = home.join("wissen/ai/environment.json");
    let mut registry: Value =
        serde_json::from_slice(&std::fs::read(&registry_pfad).unwrap()).unwrap();
    registry["mcp"].as_array_mut().unwrap().truncate(1);
    registry["mcp"][0]["args"] = json!(["~/server.json"]);
    registry["mcp"][0]["env"] = json!({"TOKEN": "${TOKEN}"});
    schreiben(&registry_pfad, &registry.to_string());

    // 1. KALNOR_*-Variablen des Elternprozesses gelangen nie in das stdio-Kind.
    let roh_ok = gemeinsam::kalnor_befehl()
        .env("HOME", home)
        .env("KALNOR_INTERNAL_LEAK", "parent_leak")
        .env("KALNOR_ANTHROPIC_API_KEY", "sk-ant-parent-secret")
        .env_remove("KALNOR_CONFIG")
        .env_remove("XDG_CONFIG_HOME")
        .args(["catalog", "--json", "--check"])
        .output()
        .unwrap();
    let wert_ok = ausgabe(&roh_ok);
    assert_eq!(wert_ok["servers"][0]["check"]["status"], "reachable");

    // 2. Explizite KALNOR_*-Bindung in environment.json wird vor dem Start abgelehnt.
    registry["mcp"][0]["env"] = json!({"KALNOR_INTERNAL_LEAK": "${TOKEN}"});
    schreiben(&registry_pfad, &registry.to_string());
    let roh = gemeinsam::kalnor_befehl()
        .env("HOME", home)
        .env("KALNOR_INTERNAL_LEAK", "parent_leak")
        .env_remove("KALNOR_CONFIG")
        .env_remove("XDG_CONFIG_HOME")
        .args(["catalog", "--json", "--check"])
        .output()
        .unwrap();
    assert_eq!(roh.status.code(), Some(1));
    let wert: Value = serde_json::from_slice(&roh.stdout).unwrap();
    assert_eq!(wert["servers"][0]["check"]["status"], "failed");
    assert!(
        wert["servers"][0]["check"]["error"]
            .as_str()
            .unwrap_or_default()
            .contains("KALNOR_*"),
        "{wert}"
    );
}
