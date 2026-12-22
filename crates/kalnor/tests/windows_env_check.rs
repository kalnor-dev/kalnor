//! Synthetische Windows-Fixtures fuer die lesende Umgebungspruefung.

#![cfg(windows)]

mod gemeinsam;

use std::fs;
use std::path::PathBuf;
use std::process::Output;

use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

struct Fixture {
    temp: tempfile::TempDir,
    home: PathBuf,
    konfig: PathBuf,
    env: PathBuf,
    daten: PathBuf,
}

impl Fixture {
    fn neu() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let sid = win_custody::current_user_sid_string().unwrap();
        let acl = win_custody::SecurityDescriptor::from_sddl(&format!(
            "D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
        ))
        .unwrap();
        acl.apply_to_tree(temp.path(), true).unwrap();
        let home = temp.path().join("home");
        let konfig = temp.path().join("konfig");
        let env = temp.path().join("env");
        let daten = temp.path().join("daten");
        for pfad in [
            home.join(".claude/skills"),
            home.join(".codex/skills"),
            home.join(".gemini/config/skills"),
            env.join("skills/test"),
            env.join("skills-claude/test-claude"),
            daten.join("inventory"),
            konfig.clone(),
        ] {
            fs::create_dir_all(pfad).unwrap();
        }
        fs::write(konfig.join("profile"), "desktop").unwrap();
        fs::write(env.join("environment.json"), "{}").unwrap();
        fs::write(env.join("AGENTS.md"), "# Synthetisch").unwrap();
        for rel in [".claude/CLAUDE.md", ".codex/AGENTS.md", ".gemini/AGENTS.md"] {
            fs::write(home.join(rel), "# Synthetisch").unwrap();
        }
        fs::write(env.join("skills/test/SKILL.md"), "# Test").unwrap();
        fs::write(env.join("skills-claude/test-claude/SKILL.md"), "# Claude").unwrap();
        for rel in [".claude/skills", ".codex/skills", ".gemini/config/skills"] {
            junction::create(env.join("skills/test"), home.join(rel).join("test")).unwrap();
        }
        junction::create(
            env.join("skills-claude/test-claude"),
            home.join(".claude/skills/test-claude"),
        )
        .unwrap();
        fs::write(
            home.join(".claude/settings.json"),
            json!({
                "cleanupPeriodDays": 90,
                "autoMemoryEnabled": false,
                "env": {"CLAUDE_CODE_SUBAGENT_MODEL":"sonnet", "SYNTHETIC_PRIVATE": "sentinel-value"}
            }).to_string(),
        )
        .unwrap();
        let f = Self {
            temp,
            home,
            konfig,
            env,
            daten,
        };
        f.inventar("windows", OffsetDateTime::now_utc());
        f
    }

    fn inventar(&self, plattform: &str, zeit: OffsetDateTime) {
        let host = winsafe::GetComputerName().unwrap();
        let datei = format!("desktop-{}.json", host.to_ascii_lowercase());
        fs::write(
            self.daten.join("inventory").join(datei),
            json!({"maschine": {
                "host": host, "profil": "desktop", "plattform": plattform,
                "erfasst": zeit.format(&Rfc3339).unwrap()
            }})
            .to_string(),
        )
        .unwrap();
    }

    fn aufruf(&self, args: &[&str]) -> Output {
        gemeinsam::kalnor_befehl_leer()
            .env("USERPROFILE", &self.home)
            .env("KALNOR_CONFIG", &self.konfig)
            .env("KALNOR_DATA", &self.daten)
            .current_dir(self.temp.path())
            .args(["env", "check", "--env-dir"])
            .arg(&self.env)
            .args(args)
            .output()
            .unwrap()
    }

    fn bericht(&self) -> Value {
        let ausgabe = self.aufruf(&["--json"]);
        assert_eq!(
            ausgabe.status.code(),
            Some(1),
            "{}",
            String::from_utf8_lossy(&ausgabe.stderr)
        );
        assert!(ausgabe.stderr.is_empty());
        assert!(!String::from_utf8_lossy(&ausgabe.stdout).contains("sentinel-value"));
        let bericht: Value = serde_json::from_slice(&ausgabe.stdout).unwrap();
        assert_eq!(bericht["ok"], false);
        bericht
    }
}

fn status<'a>(bericht: &'a Value, name: &str) -> &'a str {
    bericht["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|punkt| punkt["name"] == name)
        .unwrap()["status"]
        .as_str()
        .unwrap()
}

#[test]
fn lokale_git_regeln_pruefen_reihenfolge_ohne_includes_zu_oeffnen() {
    const PUNKT: &str = "Lokale Git-Identitaetsregeln";
    let f = Fixture::neu();
    let repo = f.temp.path().join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::write(
        repo.join(".git/config"),
        "[core]\n\trepositoryformatversion = 0\n",
    )
    .unwrap();
    fs::write(
        f.env.join("environment.json"),
        json!({"repo_basis":{"desktop":{"windows": f.temp.path()}}}).to_string(),
    )
    .unwrap();
    let ausgabe = gemeinsam::kalnor_befehl_leer()
        .env("USERPROFILE", &f.home)
        .args(["env", "git-identity", "--dry-run", "--json", "--env-dir"])
        .arg(&f.env)
        .arg("--repo")
        .arg(&repo)
        .output()
        .unwrap();
    assert_eq!(ausgabe.status.code(), Some(0), "{ausgabe:?}");
    let soll: Value = serde_json::from_slice(&ausgabe.stdout).unwrap();
    let regeln: Vec<_> = soll["include_if"]
        .as_array()
        .unwrap()
        .iter()
        .map(|regel| {
            format!(
                "[IncludeIf \"{}\"]\n\tPATH = {}\n",
                regel["condition"].as_str().unwrap(),
                regel["path"].as_str().unwrap()
            )
        })
        .collect();
    let gitconfig = f.home.join(".gitconfig");
    assert_eq!(status(&f.bericht(), PUNKT), "fehlt");
    let fremd = "[include]\n\tpath = sentinel-value\n";
    let korrekt = format!("{fremd}{}", regeln.concat());
    fs::write(&gitconfig, &korrekt).unwrap();
    let bericht = f.bericht();
    assert_eq!(status(&bericht, PUNKT), "ok", "{bericht}");
    assert_eq!(status(&bericht, "Git-Zugriff"), "offen");
    assert_eq!(fs::read_to_string(&gitconfig).unwrap(), korrekt);

    let mut umsortiert = regeln.clone();
    umsortiert.swap(0, 1);
    for falsch in [
        umsortiert.concat(),
        format!("{korrekt}{}", regeln[0]),
        korrekt.replace("~/.gitconfig-work", "sentinel-value"),
        format!("[include\n{korrekt}"),
        "x".repeat(4 * 1024 * 1024 + 1),
    ] {
        fs::write(&gitconfig, &falsch).unwrap();
        assert_eq!(status(&f.bericht(), PUNKT), "fehlt");
        assert_eq!(fs::read_to_string(&gitconfig).unwrap(), falsch);
    }

    fs::remove_file(&gitconfig).unwrap();
    let externes_ziel = f.temp.path().join("fremde-gitconfig");
    fs::write(&externes_ziel, &korrekt).unwrap();
    fs::hard_link(&externes_ziel, &gitconfig).unwrap();
    assert_eq!(status(&f.bericht(), PUNKT), "fehlt");
    assert_eq!(fs::read_to_string(externes_ziel).unwrap(), korrekt);
}

#[test]
fn lokaler_erfolg_ueberdeckt_keinen_offenen_pruefpunkt() {
    let f = Fixture::neu();
    let vor = fs::read(f.home.join(".claude/settings.json")).unwrap();
    let bericht = f.bericht();
    for name in [
        "Maschinenprofil",
        "Registry",
        "Globale Anweisung",
        "Skill-Verlinkung",
        "Log-Aufbewahrung",
        "Claude-Baseline",
        "Bootstrap-Alter",
    ] {
        assert_eq!(status(&bericht, name), "ok", "{name}: {bericht}");
    }
    for name in [
        "Hooks (Claude/Codex/agy)",
        "MCP-Sperren",
        "MCP-Live-Zugriff",
        "Git-Zugriff",
        "Default-Branch",
        "Resolver",
    ] {
        assert_eq!(status(&bericht, name), "offen", "{name}");
    }
    let ausgabe = f.aufruf(&[]);
    let text = String::from_utf8(ausgabe.stdout).unwrap();
    assert_eq!(ausgabe.status.code(), Some(1));
    assert!(text.contains("[OFFEN] Git-Zugriff"));
    assert!(text.contains("[ok  ] Maschinenprofil"));
    assert_eq!(fs::read(f.home.join(".claude/settings.json")).unwrap(), vor);
}

#[test]
fn lokale_abweichungen_und_fremde_skill_ziele_sind_fehler() {
    let f = Fixture::neu();
    fs::write(f.konfig.join("profile"), "anderes").unwrap();
    fs::write(f.home.join(".codex/AGENTS.md"), "# Abweichend").unwrap();
    fs::write(
        f.home.join(".claude/settings.json"),
        r#"{"cleanupPeriodDays":89,"autoMemoryEnabled":true}"#,
    )
    .unwrap();
    let link = f.home.join(".codex/skills/test");
    junction::delete(&link).unwrap();
    fs::remove_dir(&link).unwrap();
    let fremd = f.temp.path().join("fremd");
    fs::create_dir(&fremd).unwrap();
    fs::write(fremd.join("SKILL.md"), "# Fremd").unwrap();
    junction::create(&fremd, &link).unwrap();
    let bericht = f.bericht();
    for name in [
        "Maschinenprofil",
        "Globale Anweisung",
        "Skill-Verlinkung",
        "Claude-Baseline",
    ] {
        assert_eq!(status(&bericht, name), "fehlt", "{name}: {bericht}");
    }
    assert_eq!(status(&bericht, "Log-Aufbewahrung"), "hinw");
    assert_eq!(status(&bericht, "Bootstrap-Alter"), "offen");
    assert!(junction::exists(&link).unwrap());
    assert_eq!(
        fs::read_to_string(fremd.join("SKILL.md")).unwrap(),
        "# Fremd"
    );
}

#[test]
fn kaputte_registry_und_unplausibles_inventar_bleiben_sichtbar() {
    let f = Fixture::neu();
    fs::write(f.env.join("environment.json"), "{").unwrap();
    f.inventar(
        "windows",
        OffsetDateTime::now_utc() + time::Duration::days(1),
    );
    let bericht = f.bericht();
    assert_eq!(status(&bericht, "Registry"), "fehlt");
    assert_eq!(status(&bericht, "Globale Anweisung"), "offen");
    assert_eq!(status(&bericht, "Skill-Verlinkung"), "offen");
    assert_eq!(status(&bericht, "Bootstrap-Alter"), "fehlt");

    f.inventar("linux", OffsetDateTime::now_utc());
    assert_eq!(status(&f.bericht(), "Bootstrap-Alter"), "fehlt");
    f.inventar(
        "windows",
        OffsetDateTime::now_utc() - time::Duration::days(8),
    );
    assert_eq!(status(&f.bericht(), "Bootstrap-Alter"), "hinw");
}

#[test]
fn statusline_ist_optional_und_kommando_bleibt_unveraendert() {
    let f = Fixture::neu();
    assert_eq!(status(&f.bericht(), "Claude-Statusline"), "hinw");

    let datei = f.home.join(".claude/settings.json");
    for (statusline, erwartet) in [
        (
            json!({"type": "command", "command": "kalnor statusline"}),
            "ok",
        ),
        (
            json!({"type": "command", "command": "kalnor.exe statusline"}),
            "ok",
        ),
        (json!({"type": "command", "command": " \t"}), "hinw"),
        (json!(null), "hinw"),
        (
            json!({"type": "command", "command": "kalnor statusline & echo sentinel-value > statusline-ran"}),
            "hinw",
        ),
    ] {
        let bytes = json!({"statusLine": statusline}).to_string();
        fs::write(&datei, &bytes).unwrap();
        assert_eq!(status(&f.bericht(), "Claude-Statusline"), erwartet);
        assert_eq!(fs::read_to_string(&datei).unwrap(), bytes);
        assert!(!f.temp.path().join("statusline-ran").exists());
    }
}

#[test]
fn abweichendes_claude_profil_wird_nicht_als_standardprofil_geprueft() {
    let f = Fixture::neu();
    let ausgabe = gemeinsam::kalnor_befehl_leer()
        .env("USERPROFILE", &f.home)
        .env("KALNOR_CONFIG", &f.konfig)
        .env("KALNOR_DATA", &f.daten)
        .env("CLAUDE_CONFIG_DIR", f.temp.path().join("anderes-profil"))
        .current_dir(f.temp.path())
        .args(["env", "check", "--json", "--env-dir"])
        .arg(&f.env)
        .output()
        .unwrap();
    assert_eq!(ausgabe.status.code(), Some(1));
    let bericht: Value = serde_json::from_slice(&ausgabe.stdout).unwrap();
    assert_eq!(status(&bericht, "Log-Aufbewahrung"), "offen");
    assert_eq!(status(&bericht, "Claude-Baseline"), "offen");
    assert_eq!(status(&bericht, "Claude-Statusline"), "hinw");
}
