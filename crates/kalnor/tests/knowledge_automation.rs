//! Integration and non-destructiveness tests for `kalnor knowledge`
//! (SQLite FTS5 search, compact index, portable POSIX sh hook installer,
//! optional `daily_dir`, and read-only `drift-check`).

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_kalnor")
}

fn write_file(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut map = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read_dir").flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                let rel = p.strip_prefix(root).expect("strip").to_path_buf();
                map.insert(rel, fs::read(&p).expect("read"));
            }
        }
    }
    map
}

fn setup_neutral_vault(base: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let vault = base.join("my-vault");
    let cfg = base.join("cfg");
    let data = base.join("data");
    fs::create_dir_all(&cfg).expect("cfg");
    fs::create_dir_all(&data).expect("data");

    write_file(
        &vault.join("public/notes/overview.md"),
        "---\ntitle: \"System \u{00dc}bersicht\"\ntype: knowledge\nstatus: active\ncreated: 2026-10-01\nupdated: 2026-12-01\ntags: [architecture, search]\n---\n# Overview\n\nThis note explains the public layout.\n\n## Details\n\nFast diacritic search works for \u{00dc}bersicht and token sk-testsecretvalue1234567890abcdef.\n",
    );
    write_file(
        &vault.join("public/projects/example-app.md"),
        "---\ntitle: \"Example App\"\ntype: project\nstatus: active\ncreated: 2026-10-01\nupdated: 2026-12-01\n---\n# Example App\n\nService guide for example-app.\n",
    );
    write_file(
        &vault.join("public/areas/ops.md"),
        "---\ntitle: \"Operations Area\"\ntype: area\nstatus: active\ncreated: 2026-10-01\nupdated: 2026-12-01\n---\n# Operations\n\nOngoing operations area.\n",
    );
    write_file(
        &vault.join("public/notes/draft-item.md"),
        "---\ntitle: \"Draft Item\"\ntype: knowledge\nstatus: draft\ncreated: 2026-11-01\nupdated: 2026-11-01\nstale_after: 2026-12-31\n---\n# Draft\n\n> KONFLIKT: Open contradiction.\n\nDiacritic query \u{00dc}bersicht in draft body.\n",
    );
    write_file(
        &vault.join("public/notes/flagged.md"),
        "---\ntitle: \"Flagged Note\"\ntype: knowledge\nstatus: active\ncompact: true\ncreated: 2026-11-01\nupdated: 2026-11-01\n---\n# Flagged\n\nIncluded in compact mode via frontmatter flag.\n",
    );
    write_file(
        &vault.join("public/archive/old-note.md"),
        "---\ntitle: \"Old Archived Note\"\ntype: knowledge\nstatus: deprecated\ncreated: 2025-01-01\nupdated: 2025-01-01\n---\n# Archived\n\nLegacy \u{00dc}bersicht content in archive.\n",
    );
    write_file(
        &vault.join("private/notes/secret-host.md"),
        "---\ntitle: \"Private Host Note\"\ntype: knowledge\nstatus: active\ncreated: 2026-11-01\nupdated: 2026-11-01\n---\n# Private\n\nInternal \u{00dc}bersicht note for secret-host.\n",
    );

    let sources = serde_json::json!({
        "version": 1,
        "legacy": true,
        "sources": {
            "private": {"root": vault, "read": true, "write": true},
            "work": {"root": vault, "read": true, "write": true},
            "public": {"root": vault, "read": true, "write": true}
        }
    });
    fs::write(cfg.join("sources.json"), sources.to_string()).expect("sources.json");
    (vault, cfg, data)
}

#[test]
fn fts5_search_supports_diacritics_ranking_filters_redaction_and_incremental_sync() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (vault, cfg, data) = setup_neutral_vault(tmp.path());
    let before = snapshot_tree(&vault);

    // Search without umlaut matches "Übersicht", excludes archive by default,
    // ranks active title match before draft body match, and writes 0600 cache DB outside vault.
    let out = Command::new(bin())
        .args(["knowledge", "search", "ubersicht", "--json"])
        .env("KALNOR_CONFIG", &cfg)
        .env("KALNOR_DATA", &data)
        .output()
        .expect("run search");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let hits = parsed["hits"].as_array().expect("hits array");
    assert!(!hits.is_empty(), "expected hits: {parsed}");
    assert_eq!(hits[0]["id"], "public/notes/overview.md");
    assert_eq!(hits[0]["heading"], "Details");
    assert!(hits[0]["line_start"].as_u64().is_some());
    assert!(
        !hits.iter().any(|h| h["id"] == "public/archive/old-note.md"),
        "archive should be excluded by default: {hits:?}"
    );
    // Secret scanner must redact tokens in snippets.
    let snippet = hits[0]["snippet"].as_str().unwrap_or("");
    assert!(
        !snippet.contains("sk-testsecretvalue1234567890abcdef"),
        "secret leaked in snippet: {snippet}"
    );

    // Cache file lives strictly under KALNOR_DATA with mode 0600.
    let db_path = data.join("knowledge.sqlite");
    assert!(db_path.is_file(), "knowledge.sqlite missing");
    let mode = fs::metadata(&db_path).expect("meta").permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o600,
        "knowledge.sqlite mode must be 0600, got {mode:o}"
    );

    // Vault contents are completely untouched by search.
    assert_eq!(
        snapshot_tree(&vault),
        before,
        "search must not write into vault"
    );

    // --include-archive returns archived/deprecated notes.
    let out_arch = Command::new(bin())
        .args([
            "knowledge",
            "search",
            "ubersicht",
            "--include-archive",
            "--json",
        ])
        .env("KALNOR_CONFIG", &cfg)
        .env("KALNOR_DATA", &data)
        .output()
        .expect("run search archive");
    assert!(out_arch.status.success());
    let arch_json: serde_json::Value = serde_json::from_slice(&out_arch.stdout).expect("json");
    assert!(
        arch_json["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .any(|h| h["id"] == "public/archive/old-note.md")
    );

    // --scope and --status filters work cleanly.
    let out_scope = Command::new(bin())
        .args([
            "knowledge",
            "search",
            "ubersicht",
            "--scope",
            "private",
            "--status",
            "active",
            "--json",
        ])
        .env("KALNOR_CONFIG", &cfg)
        .env("KALNOR_DATA", &data)
        .output()
        .expect("run scoped search");
    assert!(out_scope.status.success());
    let scope_json: serde_json::Value = serde_json::from_slice(&out_scope.stdout).expect("json");
    assert_eq!(scope_json["hits"].as_array().expect("hits").len(), 1);
    assert_eq!(scope_json["hits"][0]["id"], "private/notes/secret-host.md");

    // Incremental update: edit and delete notes, verify search reflects changes.
    write_file(
        &vault.join("public/notes/overview.md"),
        "---\ntitle: \"System Overview\"\ntype: knowledge\nstatus: active\ncreated: 2026-10-01\nupdated: 2026-12-30\n---\n# Overview\n\nUpdated uniquemarker42 text.\n",
    );
    fs::remove_file(vault.join("private/notes/secret-host.md")).expect("remove");

    let out_upd = Command::new(bin())
        .args(["knowledge", "search", "uniquemarker42", "--json"])
        .env("KALNOR_CONFIG", &cfg)
        .env("KALNOR_DATA", &data)
        .output()
        .expect("search updated");
    assert!(out_upd.status.success());
    let upd_json: serde_json::Value = serde_json::from_slice(&out_upd.stdout).expect("json");
    assert_eq!(upd_json["hits"][0]["id"], "public/notes/overview.md");

    let out_del = Command::new(bin())
        .args([
            "knowledge",
            "search",
            "secret-host",
            "--scope",
            "private",
            "--json",
        ])
        .env("KALNOR_CONFIG", &cfg)
        .env("KALNOR_DATA", &data)
        .output()
        .expect("search deleted");
    assert!(out_del.status.success());
    let del_json: serde_json::Value = serde_json::from_slice(&out_del.stdout).expect("json");
    assert!(del_json["hits"].as_array().expect("hits").is_empty());
}

#[test]
fn compact_index_filters_by_types_and_frontmatter_flag() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (vault, cfg, data) = setup_neutral_vault(tmp.path());

    let out = Command::new(bin())
        .args(["knowledge", "index", "--compact", "--json"])
        .env("KALNOR_CONFIG", &cfg)
        .env("KALNOR_DATA", &data)
        .output()
        .expect("compact index");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let idx = fs::read_to_string(vault.join("INDEX.md")).expect("read INDEX.md");
    assert!(idx.contains("# Index (compact)"), "{idx}");
    assert!(idx.contains("kalnor knowledge search"), "{idx}");
    assert!(idx.contains("public/projects/example-app.md"), "{idx}");
    assert!(idx.contains("public/areas/ops.md"), "{idx}");
    assert!(idx.contains("public/notes/flagged.md"), "{idx}");
    assert!(!idx.contains("public/notes/overview.md"), "{idx}");
    assert!(!idx.contains("public/archive/old-note.md"), "{idx}");
    assert!(
        idx.contains("Additional live notes omitted in compact mode"),
        "{idx}"
    );

    let mode = fs::metadata(vault.join("INDEX.md"))
        .expect("meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o644);
}

#[test]
fn install_hook_preserves_custom_hook_and_fails_closed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("my-vault");
    fs::create_dir_all(&repo).expect("mkdir");
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .expect("git init");
    assert!(init.success());

    // Write a custom unmanaged pre-commit hook first.
    let hook_path = repo.join(".git/hooks/pre-commit");
    let custom_bytes = b"#!/bin/sh\necho custom-hook-keep-me\nexit 0\n";
    fs::write(&hook_path, custom_bytes).expect("write custom hook");
    fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).expect("chmod");

    // Must refuse to overwrite unmanaged hook and preserve exact bytes.
    let refuse = Command::new(bin())
        .args(["knowledge", "install-hook", "--repo"])
        .arg(&repo)
        .output()
        .expect("install-hook refuse");
    assert!(!refuse.status.success(), "expected refusal");
    assert_eq!(
        fs::read(&hook_path).expect("read after refuse"),
        custom_bytes,
        "existing custom hook must remain byte-for-byte unchanged"
    );

    // Explicit --force installs managed POSIX sh hook.
    let forced = Command::new(bin())
        .args(["knowledge", "install-hook", "--force", "--repo"])
        .arg(&repo)
        .output()
        .expect("install-hook force");
    assert!(
        forced.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&forced.stderr)
    );
    let content = fs::read_to_string(&hook_path).expect("read hook");
    assert!(content.starts_with("#!/bin/sh\n"));
    assert!(content.contains("# kalnor-managed-hook"));
    let mode = fs::metadata(&hook_path).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);

    // Updating an already managed hook succeeds without --force.
    let update = Command::new(bin())
        .args(["knowledge", "install-hook", "--repo"])
        .arg(&repo)
        .output()
        .expect("install-hook update");
    assert!(update.status.success());

    // Hook fails closed when `kalnor` is missing from PATH.
    let missing_bin = Command::new("/bin/sh")
        .arg(&hook_path)
        .env("PATH", "/nonexistent")
        .output()
        .expect("run hook without kalnor");
    assert!(
        !missing_bin.status.success(),
        "hook must fail closed when kalnor is missing"
    );

    // Hook propagates exit code from fake `kalnor` on PATH.
    let fake_bin_dir = tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin_dir).expect("fake-bin");
    let fake_kalnor = fake_bin_dir.join("kalnor");
    fs::write(&fake_kalnor, "#!/bin/sh\nexit 1\n").expect("write fake fail");
    fs::set_permissions(&fake_kalnor, fs::Permissions::from_mode(0o755)).expect("chmod");
    let fail_res = Command::new("/bin/sh")
        .arg(&hook_path)
        .env("PATH", &fake_bin_dir)
        .output()
        .expect("run hook fail");
    assert!(!fail_res.status.success());

    fs::write(&fake_kalnor, "#!/bin/sh\nexit 0\n").expect("write fake ok");
    let ok_res = Command::new("/bin/sh")
        .arg(&hook_path)
        .env("PATH", &fake_bin_dir)
        .output()
        .expect("run hook ok");
    assert!(ok_res.status.success());

    // --print-ci outputs GitHub and Gitea YAML templates cleanly.
    for provider in ["github", "gitea"] {
        let tpl = Command::new(bin())
            .args(["knowledge", "install-hook", "--print-ci", provider])
            .output()
            .expect("print-ci");
        assert!(tpl.status.success());
        let text = String::from_utf8_lossy(&tpl.stdout);
        assert!(
            text.contains("kalnor knowledge check"),
            "{provider}: {text}"
        );
    }
}

#[test]
fn drift_check_is_read_only_and_detects_tracked_repo_drift() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (vault, cfg, data) = setup_neutral_vault(tmp.path());

    // Baseline neutral vault without tracks: produces 0 tracked_drift findings and writes 0 files.
    let before = snapshot_tree(&vault);
    let out = Command::new(bin())
        .args(["knowledge", "drift-check", "--stale-days", "30", "--json"])
        .env("KALNOR_CONFIG", &cfg)
        .env("KALNOR_DATA", &data)
        .output()
        .expect("drift-check");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(report["summary"]["tracked_drift"], 0);
    assert_eq!(report["summary"]["open_drafts"], 1);
    assert_eq!(report["summary"]["open_conflicts"], 1);
    assert_eq!(
        snapshot_tree(&vault),
        before,
        "drift-check must be strictly read-only"
    );

    // Create a local example-app git repo with VERSION 2.0.0 and wire tracks_repos.
    let app_repo = tmp.path().join("example-app");
    fs::create_dir_all(&app_repo).expect("mkdir");
    fs::write(app_repo.join("VERSION"), "2.0.0\n").expect("VERSION");
    let _ = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&app_repo)
        .status()
        .expect("git init");
    let _ = Command::new("git")
        .args(["config", "user.email", "test@example.invalid"])
        .current_dir(&app_repo)
        .status()
        .expect("git email");
    let _ = Command::new("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(&app_repo)
        .status()
        .expect("git name");
    let _ = Command::new("git")
        .args(["add", "VERSION"])
        .current_dir(&app_repo)
        .status()
        .expect("git add");
    let commit = Command::new("git")
        .args(["commit", "-q", "-m", "chore: bump version"])
        .current_dir(&app_repo)
        .status()
        .expect("git commit");
    assert!(commit.success());

    write_file(
        &vault.join("public/projects/example-app.md"),
        "---\ntitle: \"Example App\"\ntype: project\nstatus: active\ncreated: 2026-01-01\nupdated: 2026-01-01\ntracks:\n  - repo:example-app@1.0.0\n---\n# Example App\n\nTracks example-app.\n",
    );
    let sources = serde_json::json!({
        "version": 1,
        "legacy": true,
        "tracks_repos": {
            "example-app": app_repo
        },
        "sources": {
            "private": {"root": vault, "read": true, "write": true},
            "work": {"root": vault, "read": true, "write": true},
            "public": {"root": vault, "read": true, "write": true}
        }
    });
    fs::write(cfg.join("sources.json"), sources.to_string()).expect("sources.json");

    let out2 = Command::new(bin())
        .args(["knowledge", "drift-check", "--json"])
        .env("KALNOR_CONFIG", &cfg)
        .env("KALNOR_DATA", &data)
        .output()
        .expect("drift-check tracked");
    assert!(out2.status.success());
    let report2: serde_json::Value = serde_json::from_slice(&out2.stdout).expect("json");
    let drift = report2["tracked_drift"].as_array().expect("tracked_drift");
    assert!(
        drift.iter().any(|d| d["reason"] == "version_mismatch"
            && d["documented"] == "1.0.0"
            && d["actual"] == "2.0.0"),
        "expected version_mismatch: {drift:?}"
    );
    assert!(
        drift.iter().any(|d| d["reason"] == "commit_newer"),
        "expected commit_newer: {drift:?}"
    );
}
