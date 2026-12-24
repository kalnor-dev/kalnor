#![cfg(windows)]

mod gemeinsam;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

#[test]
fn hooks_registriert_session_start_mit_abgesichertem_binary() {
    let profil = std::env::var_os("USERPROFILE").unwrap();
    let t = tempfile::Builder::new()
        .prefix("kalnor-hook-test-")
        .tempdir_in(profil)
        .unwrap();
    let (home, konfig, _) = quelle(&t);
    let installation = t.path().join("installation");
    let binary = installation.join("bin/kalnor.exe");
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::copy(gemeinsam::kalnor_pfad(), &binary).unwrap();
    let claude = home.join(".claude/settings.json");
    let codex = home.join(".codex/hooks.json");
    let bestand = json!({"hooks": {
        "PreToolUse": [{"hooks": [{"type": "command", "command": "fixture-guard"}]}],
        "Stop": [{"hooks": [{"type": "command", "command": "fixture-flush"}]}]
    }});
    for pfad in [&claude, &codex] {
        fs::create_dir(pfad.parent().unwrap()).unwrap();
        fs::write(pfad, bestand.to_string()).unwrap();
    }

    let start = |args: &[&str]| {
        let mut cmd = gemeinsam::kalnor_befehl_leer();
        cmd.env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("LOCALAPPDATA", home.join("appdata"))
            .env("APPDATA", home.join("appdata"))
            .env("CODEX_HOME", home.join(".codex"))
            .env("KALNOR_CONFIG", &konfig)
            .env("KALNOR_DATA", home.join("data"))
            .current_dir(&home)
            .args(args);
        if let Some(systemroot) = std::env::var_os("SYSTEMROOT") {
            cmd.env("SYSTEMROOT", systemroot);
        }
        cmd
    };
    let registrieren = || {
        start(&["env", "hooks", "--binary"])
            .arg(&binary)
            .output()
            .unwrap()
    };
    let sid = win_custody::current_user_sid_string().unwrap();
    let acl = |rechte| {
        win_custody::SecurityDescriptor::from_sddl(&format!(
            "D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA){rechte}"
        ))
        .unwrap()
    };
    // FILE_DELETE_CHILD am Vorfahren reicht trotz privater ACL am Binary
    // und seines direkten Elternordners, um den Bin-Ordner auszutauschen.
    acl("(A;;0x40;;;BU)")
        .apply_to_tree(&installation, true)
        .unwrap();
    let fehlgeschlagen = registrieren();
    assert!(!fehlgeschlagen.status.success());
    assert!(
        String::from_utf8_lossy(&fehlgeschlagen.stderr).contains("Windows path ancestor"),
        "{}",
        String::from_utf8_lossy(&fehlgeschlagen.stderr)
    );
    for pfad in [&claude, &codex] {
        assert_eq!(fs::read_to_string(pfad).unwrap(), bestand.to_string());
    }

    // Das Anlegen benachbarter Ordner aendert die bereits vorhandene Kette nicht.
    acl("(A;;0x04;;;BU)")
        .apply_to_tree(&installation, true)
        .unwrap();
    let registriert = registrieren();
    let stderr = String::from_utf8_lossy(&registriert.stderr);
    let stdout = String::from_utf8_lossy(&registriert.stdout);
    assert_eq!(registriert.status.code(), Some(1), "{stderr}");
    assert!(
        stdout.contains("Claude-SessionStart: registered"),
        "{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("Codex-SessionStart: registered"),
        "{stdout}\n{stderr}"
    );
    assert!(stdout.contains("PreToolUse guards"));
    let claude_neu = fs::read(&claude).unwrap();
    let codex_neu = fs::read(&codex).unwrap();
    let c: Value = serde_json::from_slice(&claude_neu).unwrap();
    let k: Value = serde_json::from_slice(&codex_neu).unwrap();
    let pfad = binary.to_str().unwrap().replace('/', "\\");
    let handler = &c["hooks"]["SessionStart"][0]["hooks"][0];
    assert_eq!(handler["command"], pfad);
    assert_eq!(handler["args"], json!(["hook", "session-start"]));
    assert_eq!(
        k["hooks"]["SessionStart"][0]["hooks"][0]["commandWindows"],
        format!("{pfad} hook session-start")
    );
    for klient in [&c, &k] {
        for event in ["PreToolUse", "Stop"] {
            assert_eq!(klient["hooks"][event], bestand["hooks"][event]);
        }
    }
    let wiederholt = registrieren();
    assert_eq!(wiederholt.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&wiederholt.stdout)
            .contains("Codex-SessionStart: already up to date")
    );
    assert_eq!(fs::read(&claude).unwrap(), claude_neu);
    assert_eq!(fs::read(&codex).unwrap(), codex_neu);

    let pruefen = || {
        let ergebnis = start(&["env", "check", "--json"]).output().unwrap();
        assert_eq!(ergebnis.status.code(), Some(1));
        let bericht: Value = serde_json::from_slice(&ergebnis.stdout).unwrap();
        assert_eq!(bericht["ok"], false);
        bericht["checks"].as_array().unwrap().clone()
    };
    let status = |punkte: &[Value], name: &str| {
        punkte.iter().find(|punkt| punkt["name"] == name).unwrap()["status"].clone()
    };
    let zustand = pruefen();
    assert_eq!(status(&zustand, "SessionStart (Claude)"), "ok");
    assert_eq!(status(&zustand, "SessionStart (Codex)"), "ok");
    assert_eq!(status(&zustand, "Hooks (Claude/Codex/agy)"), "offen");

    let mut fremd = k;
    fremd["hooks"]["SessionStart"][0]["hooks"][0]["commandWindows"] = json!(format!(
        "{pfad} & echo FIXTURE-SHELL-EINGABE hook session-start"
    ));
    let fremd = serde_json::to_vec(&fremd).unwrap();
    fs::write(&codex, &fremd).unwrap();
    let zustand = pruefen();
    assert_eq!(status(&zustand, "SessionStart (Claude)"), "ok");
    assert_eq!(status(&zustand, "SessionStart (Codex)"), "fehlt");
    assert!(
        !serde_json::to_string(&zustand)
            .unwrap()
            .contains("FIXTURE-SHELL-EINGABE")
    );
    assert_eq!(fs::read(&codex).unwrap(), fremd);

    let wissen = t.path().join("wissen");
    fs::create_dir_all(wissen.join("public/hookprobe")).unwrap();
    fs::write(wissen.join("public/hookprobe/notiz.md"), "# Synthetic").unwrap();
    fs::write(
        konfig.join("sources.json"),
        json!({"version": 1, "sources": {
            "public": {"root": wissen, "read": true, "write": false}
        }})
        .to_string(),
    )
    .unwrap();
    let ausgabe = start(&["hook", "session-start"]).output().unwrap();
    assert!(ausgabe.status.success());
    assert!(String::from_utf8_lossy(&ausgabe.stdout).contains("public: hookprobe 1"));
}

fn aufruf(home: &Path, konfig: &Path, repo: &Path, dry_run: bool) -> Output {
    sync_aufruf(home, konfig, repo, Some(repo), dry_run)
}

fn sync_aufruf(
    home: &Path,
    konfig: &Path,
    cwd: &Path,
    env_dir: Option<&Path>,
    dry_run: bool,
) -> Output {
    let mut cmd = gemeinsam::kalnor_befehl();
    cmd.env("USERPROFILE", home)
        .env("KALNOR_CONFIG", konfig)
        .env_remove("PATH")
        .current_dir(cwd)
        .args(["env", "sync"]);
    if let Some(env_dir) = env_dir {
        cmd.arg("--env-dir").arg(env_dir);
    }
    if dry_run {
        cmd.arg("--dry-run");
    }
    cmd.output().unwrap()
}

fn quelle(t: &tempfile::TempDir) -> (PathBuf, PathBuf, PathBuf) {
    let sid = win_custody::current_user_sid_string().unwrap();
    let acl = win_custody::SecurityDescriptor::from_sddl(&format!(
        "D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
    ))
    .unwrap();
    acl.apply_to_tree(t.path(), true).unwrap();
    let home = t.path().join("home");
    let konf = t.path().join("konfig");
    let repo = t.path().join("repos");
    fs::create_dir_all(home.join(".kimi-code")).unwrap();
    fs::create_dir_all(repo.join("env")).unwrap();
    fs::create_dir_all(&konf).unwrap();
    fs::write(konf.join("profile"), "desktop\n").unwrap();
    (home, konf, repo)
}

#[test]
fn windows_varianten_und_idempotentes_json() {
    let t = tempfile::tempdir().unwrap();
    let (home, konf, repo) = quelle(&t);
    let basis = t.path().join("ws");
    let definition = json!({
        "repo_basis": {"desktop": {"linux": "/opt/test", "windows": basis}},
        "mcp": [
            {
                "name": "test",
                "profile": ["desktop"],
                "platforms": ["windows"],
                "transport": "stdio",
                "agents": ["kimi"],
                "repo_path": "host/owner/repo",
                "command": "/bin/bash",
                "args": ["--linux"],
                "command_windows": "python",
                "args_windows": ["{repo}/launch.py", "--test"]
            },
            {
                "name": "linux",
                "profile": ["desktop"],
                "platforms": ["linux"],
                "transport": "stdio",
                "agents": ["kimi"],
                "command": "/bin/false",
                "args": []
            }
        ]
    });
    fs::write(repo.join("env/environment.json"), definition.to_string()).unwrap();

    let ziel = home.join(".kimi-code/mcp.json");
    fs::write(
        &ziel,
        r#"{"eigen":{"behalten":true},"mcpServers":{"fremd":{"command":"anderes"}}}"#,
    )
    .unwrap();

    let ausgabe = aufruf(&home, &konf, &repo, true);
    assert!(
        ausgabe.status.success(),
        "{}",
        String::from_utf8_lossy(&ausgabe.stderr)
    );
    let stdout = String::from_utf8_lossy(&ausgabe.stdout);
    assert!(stdout.contains("python"));
    assert!(!stdout.contains("/bin/bash"));
    assert!(!stdout.contains("added: test"));
    let alt: Value = serde_json::from_slice(&fs::read(&ziel).unwrap()).unwrap();
    assert!(alt["mcpServers"].get("test").is_none());

    let ausgabe = aufruf(&home, &konf, &repo, false);
    assert!(
        ausgabe.status.success(),
        "{}",
        String::from_utf8_lossy(&ausgabe.stderr)
    );
    let daten = fs::read(&ziel).unwrap();
    let neu: Value = serde_json::from_slice(&daten).unwrap();
    assert_eq!(neu["eigen"], json!({"behalten": true}));
    assert_eq!(neu["mcpServers"]["fremd"], json!({"command": "anderes"}));
    assert_eq!(neu["mcpServers"]["test"]["command"], "python");
    assert_eq!(
        neu["mcpServers"]["test"]["args"][0],
        format!("{}/host/owner/repo/launch.py", basis.display()),
    );
    assert!(neu["mcpServers"].get("linux").is_none());

    let wiederholung = aufruf(&home, &konf, &repo, false);
    assert!(wiederholung.status.success());
    assert_eq!(fs::read(ziel).unwrap(), daten);
}

#[test]
fn ungueltige_windows_args_veraendern_die_konfiguration_nicht() {
    let t = tempfile::tempdir().unwrap();
    let (home, konf, repo) = quelle(&t);
    let definition = json!({
        "mcp": [{
            "name": "test",
            "profile": ["desktop"],
            "transport": "stdio",
            "agents": ["kimi"],
            "command_windows": "python",
            "args_windows": [true]
        }]
    });
    fs::write(repo.join("env/environment.json"), definition.to_string()).unwrap();
    let ziel = home.join(".kimi-code/mcp.json");
    let alt = b"{}";
    fs::write(&ziel, alt).unwrap();
    let ausgabe = aufruf(&home, &konf, &repo, false);
    assert_eq!(ausgabe.status.code(), Some(1));
    assert_eq!(fs::read(ziel).unwrap(), alt);
}

fn definiere_test_mcp(repo: &Path, name: &str) {
    let definition = json!({
        "mcp": [{
            "name": name,
            "profile": ["desktop"],
            "transport": "http",
            "agents": ["kimi"],
            "url": "https://example.invalid/api"
        }]
    });
    fs::write(repo.join("env/environment.json"), definition.to_string()).unwrap();
}

#[test]
fn defekter_oder_geoeffneter_client_bestand_bleibt_unveraendert() {
    let t = tempfile::tempdir().unwrap();
    let (home, konf, repo) = quelle(&t);
    definiere_test_mcp(&repo, "test");
    let ziel = home.join(".kimi-code/mcp.json");
    for ungueltig in [b"{".as_slice(), br#"{"mcpServers":[]}"#] {
        fs::write(&ziel, ungueltig).unwrap();
        for dry_run in [true, false] {
            let ausgabe = aufruf(&home, &konf, &repo, dry_run);
            assert_eq!(ausgabe.status.code(), Some(1));
            assert_eq!(fs::read(&ziel).unwrap(), ungueltig);
        }
    }
    fs::write(&ziel, b"{}").unwrap();
    let _schreiber = fs::OpenOptions::new().write(true).open(&ziel).unwrap();
    let ausgabe = aufruf(&home, &konf, &repo, false);
    assert_eq!(ausgabe.status.code(), Some(1));
    assert_eq!(fs::read(&ziel).unwrap(), b"{}");
}

#[test]
fn mcp_hardlink_und_fremde_ordnerrechte_werden_abgewiesen() {
    let t = tempfile::tempdir().unwrap();
    let (home, konf, repo) = quelle(&t);
    definiere_test_mcp(&repo, "test");
    let ordner = home.join(".kimi-code");
    let ziel = ordner.join("mcp.json");
    let fremd = t.path().join("fremd.json");
    fs::write(&fremd, b"{}").unwrap();
    fs::hard_link(&fremd, &ziel).unwrap();
    let ausgabe = aufruf(&home, &konf, &repo, false);
    assert_eq!(ausgabe.status.code(), Some(1));
    assert_eq!(fs::read(&fremd).unwrap(), b"{}");
    fs::remove_file(&ziel).unwrap();

    let acl = win_custody::SecurityDescriptor::from_sddl("D:P(A;OICI;FA;;;WD)").unwrap();
    acl.apply_to_tree(&ordner, true).unwrap();
    let ausgabe = aufruf(&home, &konf, &repo, false);
    assert_eq!(ausgabe.status.code(), Some(1));
    assert_eq!(fs::read_dir(&ordner).unwrap().count(), 0);
}

#[test]
fn paralleler_sync_verliert_keine_eintraege() {
    let t = tempfile::tempdir().unwrap();
    let (home, konf, repo) = quelle(&t);
    definiere_test_mcp(&repo, "test");
    let zweiter = t.path().join("zweiter");
    fs::create_dir_all(zweiter.join("env")).unwrap();
    definiere_test_mcp(&zweiter, "zweiter");
    std::thread::scope(|scope| {
        let erster = scope.spawn(|| aufruf(&home, &konf, &repo, false));
        let zweiter = aufruf(&home, &konf, &zweiter, false);
        assert!(erster.join().unwrap().status.success());
        assert!(
            zweiter.status.success(),
            "{}",
            String::from_utf8_lossy(&zweiter.stderr)
        );
    });
    let bestand: Value =
        serde_json::from_slice(&fs::read(home.join(".kimi-code/mcp.json")).unwrap()).unwrap();
    assert!(bestand["mcpServers"].get("test").is_some());
    assert!(bestand["mcpServers"].get("zweiter").is_some());
}

#[test]
fn registry_kommt_aus_dem_katalog_und_nicht_dem_arbeitsordner() {
    let t = tempfile::tempdir().unwrap();
    let (home, konf, repo) = quelle(&t);
    definiere_test_mcp(&repo, "katalog_server");
    let cwd = t.path().join("arbeitsordner");
    fs::create_dir_all(cwd.join("env")).unwrap();
    definiere_test_mcp(&cwd, "fremder_server");

    let ausgabe = sync_aufruf(&home, &konf, &cwd, None, true);
    assert!(!ausgabe.status.success());
    assert!(ausgabe.stdout.is_empty());
    let legacy = konf.join("katalog.v1.json");
    let primary = konf.join("catalog.v1.json");
    fs::write(
        &legacy,
        json!({"registry": repo.join("env/environment.json")}).to_string(),
    )
    .unwrap();
    let ausgabe = sync_aufruf(&home, &konf, &cwd, None, true);
    assert!(
        ausgabe.status.success(),
        "{}",
        String::from_utf8_lossy(&ausgabe.stderr)
    );
    let stdout = String::from_utf8_lossy(&ausgabe.stdout);
    assert!(stdout.contains("katalog_server"));
    assert!(!stdout.contains("fremder_server"));

    fs::write(
        &primary,
        json!({"registry": repo.join("env/environment.json")}).to_string(),
    )
    .unwrap();
    fs::write(&legacy, b"{").unwrap();
    assert!(sync_aufruf(&home, &konf, &cwd, None, true).status.success());

    fs::write(&primary, r#"{"registry":"env/environment.json"}"#).unwrap();
    let ausgabe = sync_aufruf(&home, &konf, &cwd, None, true);
    assert!(!ausgabe.status.success());
    assert!(ausgabe.stdout.is_empty());

    fs::remove_file(&primary).unwrap();
    fs::hard_link(&legacy, &primary).unwrap();
    let ausgabe = sync_aufruf(&home, &konf, &cwd, None, true);
    assert!(!ausgabe.status.success());
    assert!(ausgabe.stdout.is_empty());
}

#[test]
fn legacy_geheimnis_gehoert_zur_freigegebenen_wissensquelle() {
    let t = tempfile::tempdir().unwrap();
    let (home, konf, repo) = quelle(&t);
    let definition = json!({
        "mcp": [{
            "name": "test",
            "profile": ["desktop"],
            "transport": "http",
            "agents": ["kimi"],
            "url": "${KALNOR_FIXTURE_MCP_URL}"
        }]
    });
    fs::write(repo.join("env/environment.json"), definition.to_string()).unwrap();
    fs::create_dir(repo.join("secrets")).unwrap();
    fs::write(
        repo.join("secrets/mcp.env"),
        "KALNOR_FIXTURE_MCP_URL=https://harness-falsch.invalid\n",
    )
    .unwrap();
    let ausgabe = aufruf(&home, &konf, &repo, true);
    assert!(!ausgabe.status.success());
    assert!(!String::from_utf8_lossy(&ausgabe.stdout).contains("harness-falsch"));

    let wissen = t.path().join("wissen");
    fs::create_dir_all(wissen.join("_meta")).unwrap();
    fs::create_dir_all(wissen.join("secrets")).unwrap();
    fs::write(wissen.join("_meta/frontmatter-schema.md"), "# Schema").unwrap();
    fs::write(
        wissen.join("secrets/mcp.env"),
        "KALNOR_FIXTURE_MCP_URL=https://wissen-richtig.invalid\n",
    )
    .unwrap();
    let sources = konf.join("sources.json");
    let freigabe = json!({
        "version": 1,
        "legacy": true,
        "sources": {"public": {"root": wissen, "read": true, "write": false}}
    });
    fs::write(&sources, freigabe.to_string()).unwrap();
    let ausgabe = aufruf(&home, &konf, &repo, true);
    assert!(
        ausgabe.status.success(),
        "{}",
        String::from_utf8_lossy(&ausgabe.stderr)
    );
    assert!(!String::from_utf8_lossy(&ausgabe.stdout).contains("wissen-richtig"));
    let ausgabe = aufruf(&home, &konf, &repo, false);
    assert!(
        ausgabe.status.success(),
        "{}",
        String::from_utf8_lossy(&ausgabe.stderr)
    );
    let ziel = home.join(".kimi-code/mcp.json");
    let bestand: Value = serde_json::from_slice(&fs::read(&ziel).unwrap()).unwrap();
    assert_eq!(
        bestand["mcpServers"]["test"]["url"],
        "https://wissen-richtig.invalid"
    );

    fs::remove_file(&ziel).unwrap();
    let mut gesperrt = freigabe;
    gesperrt["sources"]["public"]["read"] = json!(false);
    fs::write(&sources, gesperrt.to_string()).unwrap();
    assert!(!aufruf(&home, &konf, &repo, false).status.success());
    assert!(!ziel.exists());

    fs::remove_file(&sources).unwrap();
    let aios = home.join(".config/aios");
    fs::create_dir_all(&aios).unwrap();
    fs::write(aios.join("repo"), wissen.to_str().unwrap()).unwrap();
    fs::create_dir(wissen.join("ai")).unwrap();
    fs::write(wissen.join("ai/environment.json"), definition.to_string()).unwrap();
    let ausgabe = sync_aufruf(&home, &konf, &repo, None, true);
    assert!(
        ausgabe.status.success(),
        "{}",
        String::from_utf8_lossy(&ausgabe.stderr)
    );
    assert!(!String::from_utf8_lossy(&ausgabe.stdout).contains("wissen-richtig"));
    assert!(!ziel.exists());
}

#[test]
fn windows_inventar_speichert_nur_metadaten_ohne_git_includes() {
    let t = tempfile::tempdir().unwrap();
    let (home, konf, checkout) = quelle(&t);
    let basis = t.path().join("basis");
    let repo = basis.join("host/owner/project");
    let einschluss = basis.join("host/owner/include");
    let include_file = t.path().join("include.cfg");
    let daten = t.path().join("neue/lokale/daten");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(einschluss.join(".git")).unwrap();
    let definition = json!({
        "repo_basis": {"desktop": {"windows": basis, "linux": "/nicht-verwenden"}},
        "mcp": [{"name": "test", "profile": ["desktop"], "agents": ["kimi"], "transport": "http"}]
    });
    fs::write(
        checkout.join("env/environment.json"),
        definition.to_string(),
    )
    .unwrap();
    fs::write(
        repo.join(".git/config"),
        "[remote \"origin\"]\nurl = git@github.com:owner/project.git",
    )
    .unwrap();
    fs::write(
        &include_file,
        "[remote \"origin\"]\nurl = git@github.com:owner/fremd.git",
    )
    .unwrap();
    fs::write(
        einschluss.join(".git/config"),
        format!("[include]\npath = {}", include_file.display()),
    )
    .unwrap();
    fs::write(
        home.join(".kimi-code/mcp.json"),
        json!({"mcpServers": {"test": {"url": "https://person:geheim@tools.invalid/api?key=geheim"}}}).to_string(),
    ).unwrap();
    fs::create_dir_all(checkout.join("env/skills/test-skill")).unwrap();

    let inventar = |print_only: bool| {
        let mut cmd = gemeinsam::kalnor_befehl();
        cmd.env("USERPROFILE", &home)
            .env("KALNOR_CONFIG", &konf)
            .env("KALNOR_DATA", &daten)
            .env_remove("PATH")
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .args(["env", "inventory", "--env-dir"])
            .arg(&checkout);
        if print_only {
            cmd.arg("--print");
        }
        cmd.output().unwrap()
    };
    let ausgabe = inventar(true);
    assert!(
        ausgabe.status.success(),
        "{}",
        String::from_utf8_lossy(&ausgabe.stderr)
    );
    assert!(!daten.exists());
    let txt = String::from_utf8(ausgabe.stdout).unwrap();
    assert!(!txt.contains("geheim"));
    assert!(!txt.contains("owner/fremd"));
    assert!(!txt.contains("include.cfg"));
    let wert: Value = serde_json::from_str(&txt).unwrap();
    assert_eq!(wert["maschine"]["plattform"], "windows");
    assert_eq!(wert["mcp"]["kimi"][0]["host"], "tools.invalid");
    assert!(wert["mcp"]["kimi"][0]["metadata_id"].is_string());
    assert_eq!(wert["skills"]["vault"], json!(["test-skill"]));
    assert_eq!(wert["repos"].as_array().unwrap().len(), 2);
    assert_eq!(wert["repos"][0]["remote"], Value::Null);
    assert_eq!(wert["repos"][1]["remote"], "owner/project");
    assert!(wert["wsl"]["status"].is_string());
    assert_eq!(wert["tools"]["git"], Value::Null);

    let gespeichert = inventar(false);
    assert!(
        gespeichert.status.success(),
        "{}",
        String::from_utf8_lossy(&gespeichert.stderr)
    );
    let pfade: Vec<_> = fs::read_dir(daten.join("inventory")).unwrap().collect();
    assert_eq!(pfade.len(), 1);
    let pfad = pfade.into_iter().next().unwrap().unwrap().path();
    let gespeichertes_json: Value = serde_json::from_slice(&fs::read(pfad).unwrap()).unwrap();
    assert_eq!(gespeichertes_json["repos"], wert["repos"]);
}

fn skill_aufruf(home: &Path, konfig: &Path, checkout: &Path) -> Output {
    gemeinsam::kalnor_befehl()
        .env("USERPROFILE", home)
        .env("KALNOR_CONFIG", konfig)
        .env_remove("PATH")
        .args(["env", "skills", "--env-dir"])
        .arg(checkout)
        .output()
        .unwrap()
}

fn skill_anlegen(pfad: &Path, inhalt: &str) {
    fs::create_dir_all(pfad).unwrap();
    fs::write(pfad.join("SKILL.md"), inhalt).unwrap();
}

#[test]
fn windows_skills_aktualisiert_eigene_links_und_erhaelt_fremden_bestand() {
    let t = tempfile::tempdir().unwrap();
    let (home, konf, checkout) = quelle(&t);
    definiere_test_mcp(&checkout, "test");
    let env_dir = checkout.join("env");
    let alte_quelle = checkout.join("ai/skills/gleich");
    let stale = checkout.join("ai/skills/alt");
    let fremd = t.path().join("fremd");
    skill_anlegen(&env_dir.join("skills-extern/gleich"), "extern");
    skill_anlegen(&env_dir.join("skills/gleich"), "eigene");
    skill_anlegen(&env_dir.join("skills/echt"), "neue eigene");
    skill_anlegen(&env_dir.join("skills-claude/nur-claude"), "claude");
    skill_anlegen(&alte_quelle, "alt");
    skill_anlegen(&stale, "stale");
    skill_anlegen(&fremd, "fremd");

    let claude = home.join(".claude/skills");
    let codex = home.join(".codex/skills");
    skill_anlegen(&claude.join("echt"), "fremdes Verzeichnis");
    fs::create_dir_all(&codex).unwrap();
    junction::create(&alte_quelle, claude.join("gleich")).unwrap();
    junction::create(&stale, claude.join("alt")).unwrap();
    junction::create(&stale, claude.join("eigener-alias")).unwrap();
    junction::create(&fremd, claude.join("fremd")).unwrap();

    for _ in 0..2 {
        let ausgabe = skill_aufruf(&home, &konf, &checkout);
        assert!(
            ausgabe.status.success(),
            "{}",
            String::from_utf8_lossy(&ausgabe.stderr)
        );
        assert_eq!(
            fs::read_to_string(claude.join("gleich/SKILL.md")).unwrap(),
            "eigene"
        );
        assert_eq!(
            fs::read_to_string(codex.join("gleich/SKILL.md")).unwrap(),
            "eigene"
        );
        assert_eq!(
            fs::read_to_string(claude.join("nur-claude/SKILL.md")).unwrap(),
            "claude"
        );
        assert!(!codex.join("nur-claude").exists());
        assert!(!claude.join("alt").exists());
        assert_eq!(fs::read_to_string(stale.join("SKILL.md")).unwrap(), "stale");
        assert_eq!(
            fs::read_to_string(claude.join("eigener-alias/SKILL.md")).unwrap(),
            "stale"
        );
        assert_eq!(
            fs::read_to_string(claude.join("fremd/SKILL.md")).unwrap(),
            "fremd"
        );
        assert_eq!(
            fs::read_to_string(claude.join("echt/SKILL.md")).unwrap(),
            "fremdes Verzeichnis"
        );
    }
}

#[test]
fn windows_skills_folgt_keinem_umgeleiteten_client_ordner() {
    let t = tempfile::tempdir().unwrap();
    let (home, konf, checkout) = quelle(&t);
    definiere_test_mcp(&checkout, "test");
    skill_anlegen(&checkout.join("env/skills/test"), "test");
    let fremd = t.path().join("fremde-daten");
    fs::create_dir(&fremd).unwrap();
    junction::create(&fremd, home.join(".claude")).unwrap();

    let ausgabe = skill_aufruf(&home, &konf, &checkout);
    assert!(!ausgabe.status.success());
    assert_eq!(fs::read_dir(fremd).unwrap().count(), 0);
}

fn regeln(home: &Path, repo: &Path, bootstrap: bool) -> Command {
    let mut cmd = gemeinsam::kalnor_befehl();
    cmd.env("USERPROFILE", home)
        .env_remove("PATH")
        .args(["env", "rules", "--env-dir"])
        .arg(repo);
    if bootstrap {
        cmd.arg("--bootstrap");
    }
    cmd
}

fn regel_fixture(repo: &Path) -> PathBuf {
    fs::write(repo.join("env/environment.json"), "{}").unwrap();
    let quelle = repo.join("env/AGENTS.md");
    fs::write(&quelle, "# Regeln für den Test\r\n").unwrap();
    quelle
}

#[test]
fn windows_regeln_bootstrap_legt_echte_dateien_an_und_bleibt_idempotent() {
    let test = tempfile::tempdir().unwrap();
    let (home, _, repo) = quelle(&test);
    let mdf = regel_fixture(&repo);
    let inhalt = fs::read(mdf).unwrap();
    let ohne_bootstrap = regeln(&home, &repo, false).output().unwrap();
    assert!(
        ohne_bootstrap.status.success(),
        "{:?}",
        ohne_bootstrap.stderr
    );
    assert!(!home.join(".claude").exists());
    assert_eq!(fs::read(home.join(".kimi-code/AGENTS.md")).unwrap(), inhalt);

    let mut a = regeln(&home, &repo, true).spawn().unwrap();
    let mut b = regeln(&home, &repo, true).spawn().unwrap();
    assert!(a.wait().unwrap().success());
    assert!(b.wait().unwrap().success());

    for rel in [
        ".claude/CLAUDE.md",
        ".codex/AGENTS.md",
        ".gemini/AGENTS.md",
        ".kimi-code/AGENTS.md",
    ] {
        let ziel = home.join(rel);
        assert_eq!(fs::read(&ziel).unwrap(), inhalt);
        assert!(!fs::symlink_metadata(&ziel).unwrap().is_symlink());
        assert_eq!(fs::read_dir(ziel.parent().unwrap()).unwrap().count(), 1);
    }
}

#[test]
fn windows_regeln_erhalten_fremde_datei_und_vorhandenes_backup() {
    let test = tempfile::tempdir().unwrap();
    let (home, _, repo) = quelle(&test);
    regel_fixture(&repo);
    let codex = home.join(".codex");
    fs::create_dir(&codex).unwrap();
    fs::write(codex.join("AGENTS.md"), "Fremde Regeln").unwrap();
    fs::write(codex.join("AGENTS.md.pre-aios"), "Vorhandenes Backup").unwrap();

    let ausgabe = regeln(&home, &repo, true).output().unwrap();
    assert!(!ausgabe.status.success());
    assert!(String::from_utf8_lossy(&ausgabe.stderr).contains("differs"));
    assert_eq!(fs::read(codex.join("AGENTS.md")).unwrap(), b"Fremde Regeln");
    assert_eq!(
        fs::read(codex.join("AGENTS.md.pre-aios")).unwrap(),
        b"Vorhandenes Backup"
    );
    assert!(!home.join(".claude").exists());
    assert!(!home.join(".kimi-code/AGENTS.md").exists());
}

#[test]
fn windows_regeln_folgen_keiner_junction_und_keinem_hardlink() {
    let test = tempfile::tempdir().unwrap();
    let (home, _, repo) = quelle(&test);
    let quelle = regel_fixture(&repo);
    let fremd = test.path().join("fremd");
    fs::create_dir(&fremd).unwrap();
    fs::write(fremd.join("AGENTS.md"), b"Bestand").unwrap();
    let codex = home.join(".codex");
    junction::create(&fremd, &codex).unwrap();

    let mit_junction = regeln(&home, &repo, true).output().unwrap();
    assert!(!mit_junction.status.success());
    assert_eq!(fs::read(fremd.join("AGENTS.md")).unwrap(), b"Bestand");
    assert!(!home.join(".claude").exists());
    junction::delete(&codex).unwrap();
    fs::create_dir_all(&codex).unwrap();

    fs::hard_link(&quelle, codex.join("AGENTS.md")).unwrap();
    let mit_hardlink = regeln(&home, &repo, true).output().unwrap();
    assert!(!mit_hardlink.status.success());
    assert_eq!(
        fs::read(codex.join("AGENTS.md")).unwrap(),
        fs::read(&quelle).unwrap()
    );
    assert!(!home.join(".claude").exists());

    fs::remove_file(codex.join("AGENTS.md")).unwrap();
    fs::hard_link(fremd.join("AGENTS.md"), codex.join("AGENTS.md")).unwrap();
    let mit_hardlink = regeln(&home, &repo, true).output().unwrap();
    assert!(!mit_hardlink.status.success());
    assert_eq!(fs::read(fremd.join("AGENTS.md")).unwrap(), b"Bestand");
    assert!(!home.join(".claude").exists());
}

#[test]
fn windows_regeln_lehnen_nicht_private_zielordner_vor_der_anlage_ab() {
    let test = tempfile::tempdir().unwrap();
    let (home, _, repo) = quelle(&test);
    regel_fixture(&repo);
    let gemini = home.join(".gemini");
    fs::create_dir(&gemini).unwrap();
    let sid = win_custody::current_user_sid_string().unwrap();
    let acl = win_custody::SecurityDescriptor::from_sddl(&format!(
        "D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GR;;;WD)"
    ))
    .unwrap();
    acl.apply_to_tree(&gemini, true).unwrap();

    let ausgabe = regeln(&home, &repo, true).output().unwrap();
    assert!(!ausgabe.status.success());
    assert!(String::from_utf8_lossy(&ausgabe.stderr).contains("ACL"));
    assert!(!home.join(".claude").exists());
    assert!(!home.join(".kimi-code/AGENTS.md").exists());
    assert!(fs::read_dir(gemini).unwrap().next().is_none());
}
