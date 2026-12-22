//! Isolierte Windows-Abnahme der Git-Identitaetsvorschau.
#![cfg(windows)]

mod gemeinsam;

use std::fs;
use std::path::PathBuf;
use std::process::Output;

use serde_json::json;

struct Fixture {
    temp: tempfile::TempDir,
    basis: PathBuf,
    repo: PathBuf,
    home: PathBuf,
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
        let basis = temp.path().join("Basis mit Leerzeichen");
        let repo = basis.join("fixture");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("env")).unwrap();
        fs::write(home.join(".gitconfig"), "# synthetisch").unwrap();
        let fixture = Self {
            temp,
            basis,
            repo,
            home,
        };
        fixture.registry(fixture.basis.to_str().unwrap());
        fixture.repo_config("[remote \"origin\"]\nurl = https://github.com/example/demo.git\n");
        fixture
    }

    fn registry(&self, basis: &str) {
        fs::write(
            self.repo.join("env/environment.json"),
            json!({"repo_basis":{"desktop":{"linux":"/synthetic/linux","windows":basis}}})
                .to_string(),
        )
        .unwrap();
    }

    fn repo_config(&self, inhalt: &str) {
        fs::write(self.repo.join(".git/config"), inhalt).unwrap();
    }

    fn aufruf(&self, args: &[&str]) -> Output {
        gemeinsam::kalnor_befehl_leer()
            .env("USERPROFILE", &self.home)
            .current_dir(self.temp.path())
            .args(["env", "git-identity", "--env-dir"])
            .arg(&self.repo)
            .args(args)
            .output()
            .unwrap()
    }
}

#[test]
fn vorschau_nutzt_nur_windows_basen_und_bleibt_lesend() {
    let f = Fixture::neu();
    let vorher = fs::read(f.repo.join(".git/config")).unwrap();
    let ausgabe = f.aufruf(&["--dry-run"]);
    assert!(
        ausgabe.status.success(),
        "{}",
        String::from_utf8_lossy(&ausgabe.stderr)
    );
    let text = String::from_utf8(ausgabe.stdout).unwrap();
    let basis = f.basis.to_string_lossy().replace('\\', "/");
    assert!(text.contains(&format!("gitdir/i:{basis}/github.com/")));
    assert!(!text.contains("/synthetic/linux"));
    assert!(text.contains("Lokales origin: GitHub"));
    assert!(text.contains("Remote-Zugriff nicht geprueft"));
    assert_eq!(f.aufruf(&["--dry-run"]).stdout, text.as_bytes());
    assert_eq!(fs::read(f.repo.join(".git/config")).unwrap(), vorher);
    assert_eq!(
        fs::read_to_string(f.home.join(".gitconfig")).unwrap(),
        "# synthetisch"
    );
    assert_eq!(fs::read_dir(f.home).unwrap().count(), 1);
}

#[test]
fn vorschau_resolviert_keine_includes_und_gibt_keine_remote_werte_aus() {
    let f = Fixture::neu();
    fs::write(
        f.repo.join(".git/fremd"),
        "[remote \"origin\"]\nurl = https://github.com/example/demo.git\n",
    )
    .unwrap();
    f.repo_config("[include]\npath = fremd\n");
    let ausgabe = f.aufruf(&["--dry-run"]);
    assert!(ausgabe.status.success());
    assert!(
        String::from_utf8(ausgabe.stdout)
            .unwrap()
            .contains("Lokales origin: fehlt")
    );

    f.repo_config(
        "[remote \"origin\"]\nurl = https://synthetic:fiction@github.com/example/demo.git\n",
    );
    let ausgabe = f.aufruf(&["--dry-run"]);
    assert!(ausgabe.status.success());
    let text = String::from_utf8(ausgabe.stdout).unwrap();
    assert!(text.contains("Lokales origin: unbekannt"));
    assert!(!text.contains("fiction"));
    assert!(!text.contains("example/demo.git"));
}

#[test]
fn vorschau_lehnt_unsichere_pfade_und_zu_grosse_config_ab() {
    let f = Fixture::neu();
    for basis in ["C:/foo[bar]", "C:/foo/../bar", "C:relative", "C:/foo\nbar"] {
        f.registry(basis);
        let output = f.aufruf(&["--dry-run"]);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
    }
    f.registry(f.basis.to_str().unwrap());
    f.repo_config(&"x".repeat(1024 * 1024 + 1));
    let output = f.aufruf(&["--dry-run"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());

    fs::remove_file(f.repo.join(".git/config")).unwrap();
    let original = f.temp.path().join("anderer-baum");
    fs::write(&original, "# synthetisch").unwrap();
    fs::hard_link(original, f.repo.join(".git/config")).unwrap();
    let output = f.aufruf(&["--dry-run"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[test]
fn standard_und_remote_probe_sind_explizit_gesperrt() {
    let f = Fixture::neu();
    let vorher = fs::read(f.repo.join(".git/config")).unwrap();
    for args in [&[][..], &["--check"][..], &["--check", "--dry-run"][..]] {
        let ausgabe = f.aufruf(args);
        assert_eq!(ausgabe.status.code(), Some(2));
        assert!(ausgabe.stdout.is_empty());
    }
    assert_eq!(fs::read(f.repo.join(".git/config")).unwrap(), vorher);
    assert_eq!(fs::read_dir(f.home).unwrap().count(), 1);
}

#[test]
fn json_vorschau_erhaelt_regelreihenfolge_und_gibt_nur_origin_kategorie_aus() {
    let f = Fixture::neu();
    let datei = f.repo.join(".git/config");
    for (url, kategorie) in [
        (Some("https://github.com/synthetic/fixture.git"), "github"),
        (
            Some("https://git.example.invalid/synthetic/fixture.git"),
            "gitea",
        ),
        (None, "missing"),
        (
            Some("https://synthetic:sentinel-value@github.com/synthetic/fixture.git"),
            "unknown",
        ),
    ] {
        let config = url.map_or_else(
            || "[include]\npath = fremd\n".to_owned(),
            |url| format!("[remote \"origin\"]\nurl = {url}\n"),
        );
        f.repo_config(&config);
        let ausgabe = f.aufruf(&["--dry-run", "--json"]);
        assert!(ausgabe.status.success());
        assert!(ausgabe.stderr.is_empty());
        let json_text = String::from_utf8(ausgabe.stdout).unwrap();
        assert!(!json_text.contains("sentinel-value"));
        assert!(!json_text.contains("synthetic/fixture.git"));
        let bericht: serde_json::Value = serde_json::from_str(&json_text).unwrap();
        assert_eq!(bericht["origin_kind"], kategorie);
        assert_eq!(bericht["remote_checked"], false);
        let regeln: Vec<_> = bericht["include_if"]
            .as_array()
            .unwrap()
            .iter()
            .map(|regel| {
                format!(
                    "  includeIf.{}.path = {}",
                    regel["condition"].as_str().unwrap(),
                    regel["path"].as_str().unwrap()
                )
            })
            .collect();
        assert!(!regeln.is_empty());
        let text = String::from_utf8(f.aufruf(&["--dry-run"]).stdout).unwrap();
        assert_eq!(
            regeln,
            text.lines()
                .filter(|zeile| zeile.starts_with("  includeIf."))
                .collect::<Vec<_>>()
        );
        assert_eq!(fs::read_to_string(&datei).unwrap(), config);
    }
    for args in [&["--json"][..], &["--check", "--json"][..]] {
        let ausgabe = f.aufruf(args);
        assert_eq!(ausgabe.status.code(), Some(2));
        assert!(ausgabe.stdout.is_empty());
    }
}
