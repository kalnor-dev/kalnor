//! Isolated package boundary and registry persistence checks.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Barrier};

use super::*;

fn sample() -> ThemePack {
    builtin_themes().unwrap().remove(0)
}

fn custom(id: &str) -> ThemePack {
    ThemePack {
        id: id.to_owned(),
        ..sample()
    }
}

#[test]
fn bundled_catalog_and_icons_follow_the_same_contract() {
    let packs = builtin_themes().unwrap();
    assert_eq!(
        packs
            .iter()
            .filter(|pack| pack.mode == ThemeMode::Light)
            .count(),
        10
    );
    assert_eq!(
        packs
            .iter()
            .filter(|pack| pack.mode == ThemeMode::Dark)
            .count(),
        10
    );
    assert!(packs.iter().any(|pack| pack.id == "kalnor-lime-light"));
    assert!(packs.iter().any(|pack| pack.id == "kalnor-lime-dark"));
    for pack in packs {
        assert_eq!(
            ThemePack::from_json(&pack.to_json().unwrap()).unwrap(),
            pack
        );
    }
    let icons = default_icons().unwrap();
    assert!(icons.len() >= 60);
    assert!(icons.contains_key("i-plus"));
    validate_icons(&icons).unwrap();
}

#[test]
fn schema_and_runtime_agree_on_structural_conformance_fixtures() {
    let schema: serde_json::Value =
        serde_json::from_str(include_str!("../../../../schemas/theme_pack.schema.json")).unwrap();
    let validator = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .build(&schema)
        .unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdaten/conformance/theme_pack");
    for (directory, valid) in [("valid", true), ("invalid", false)] {
        for entry in fs::read_dir(root.join(directory)).unwrap() {
            let path = entry.unwrap().path();
            let bytes = fs::read(&path).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(validator.is_valid(&value), valid, "schema {path:?}");
            assert_eq!(
                ThemePack::from_json(&bytes).is_ok(),
                valid,
                "runtime {path:?}"
            );
        }
    }
}

#[test]
fn metadata_uses_byte_bounds_and_exact_ascii_identifiers() {
    let base = sample();
    for length in [47, 48, 49] {
        let pack = ThemePack {
            id: "a".repeat(length),
            ..base.clone()
        };
        assert_eq!(pack.validate().is_ok(), length <= 48);
    }
    for id in ["", "1a", "../a", "a/b", "a\\b", "Mixed", "a\n", "ä"] {
        assert!(matches!(
            ThemePack {
                id: id.to_owned(),
                ..base.clone()
            }
            .validate(),
            Err(ThemeError::Identifier)
        ));
    }
    for (name, valid) in [
        ("a".repeat(79), true),
        ("a".repeat(80), true),
        ("a".repeat(81), false),
        ("ä".repeat(39), true),
        ("ä".repeat(40), true),
        ("ä".repeat(41), false),
        (String::new(), false),
        ("  ".to_owned(), false),
        ("line\nbreak".to_owned(), false),
        ("ansi\x1b[31m".to_owned(), false),
    ] {
        assert_eq!(
            ThemePack {
                name,
                ..base.clone()
            }
            .validate()
            .is_ok(),
            valid
        );
    }
}

#[test]
fn byte_budget_is_enforced_below_on_and_above_boundary() {
    let base = sample().to_json().unwrap();
    for length in [
        MAX_PACKAGE_BYTES - 1,
        MAX_PACKAGE_BYTES,
        MAX_PACKAGE_BYTES + 1,
    ] {
        let mut bytes = base.clone();
        bytes.resize(length, b' ');
        assert_eq!(
            ThemePack::from_json(&bytes).is_ok(),
            length <= MAX_PACKAGE_BYTES
        );
    }
    assert!(ThemePack::from_json(b"{\xff}").is_err());
}

#[test]
fn invalid_roles_colors_and_contrasts_are_rejected_without_storage_changes() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("absent");
    let mut variants = Vec::new();
    let mut pack = custom("user-invalid");
    pack.colors.remove("surface");
    variants.push(pack);
    let mut pack = custom("user-invalid");
    pack.colors
        .insert("stylesheet".to_owned(), "#000000".to_owned());
    variants.push(pack);
    for color in [
        "#fff",
        "#FFFFFF",
        "#ffffffff",
        "red",
        "url(https://example.invalid)",
        "#000000;}",
        "#gg0000",
    ] {
        let mut pack = custom("user-invalid");
        pack.colors.insert("surface".to_owned(), color.to_owned());
        variants.push(pack);
    }
    let mut pack = custom("user-invalid");
    pack.colors
        .insert("text".to_owned(), pack.colors["background"].clone());
    variants.push(pack);
    for pack in variants {
        assert!(import(&data, pack).is_err());
        assert!(!data.exists());
    }
    // Rendering names is a separate text-only UI operation, never HTML evaluation.
    let pack = ThemePack {
        name: "<script>alert(1)</script>".to_owned(),
        ..custom("user-plain-name")
    };
    assert!(pack.validate().is_ok());
}

#[test]
fn icon_paths_cannot_contain_markup_references_or_css() {
    let mut pack = custom("user-icons");
    for path in [
        "<svg onload='x'>",
        "M0 0<script>x</script>",
        "M0 0\" onload=\"x",
        "M0 0url(https://example.invalid)",
        "M0 0&#x22;",
        "M0 0javascript:x",
        "M0 0<style>x</style>",
        "M1e100 0",
        "L0 0",
        "M",
        "M....",
    ] {
        pack.icons
            .insert("i-plus".to_owned(), vec![path.to_owned()]);
        assert!(matches!(pack.validate(), Err(ThemeError::Icons)), "{path}");
    }
    for length in [4095, 4096, 4097] {
        pack.icons.insert(
            "i-plus".to_owned(),
            vec![format!("M0 0{}", " ".repeat(length - 4))],
        );
        assert_eq!(pack.validate().is_ok(), length <= 4096);
    }
    pack.icons
        .insert("i-plus".to_owned(), vec!["M0 0 L1 1".to_owned(); 9]);
    assert!(matches!(pack.validate(), Err(ThemeError::Icons)));
    pack.icons.clear();
    pack.icons
        .insert("../outside".to_owned(), vec!["M0 0".to_owned()]);
    assert!(matches!(pack.validate(), Err(ThemeError::Icons)));
    pack.icons.clear();
    for index in 0..81 {
        pack.icons
            .insert(format!("i-{index}"), vec!["M0 0 L1 1".to_owned()]);
    }
    assert!(matches!(pack.validate(), Err(ThemeError::Icons)));
    pack.icons.remove("i-80");
    validate_icons(&pack.icons).unwrap();
    assert!(matches!(pack.validate(), Err(ThemeError::Icons)));
}

#[test]
fn missing_profile_is_read_only_and_install_export_remove_round_trips() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("absent");
    assert_eq!(catalog(&data).unwrap().len(), 20);
    restore_builtins(&data).unwrap();
    assert!(matches!(
        remove(&data, "missing"),
        Err(ThemeError::NotFound)
    ));
    assert!(!data.exists());
    let pack = custom("user-my-theme");
    import(&data, pack.clone()).unwrap();
    assert_eq!(get(&data, "user-my-theme").unwrap(), Some(pack.clone()));
    assert!(is_known(&data, "user-my-theme", ThemeMode::Light).unwrap());
    assert!(!is_known(&data, "user-my-theme", ThemeMode::Dark).unwrap());
    let before = fs::read(data.join("theme-packs.json")).unwrap();
    assert!(matches!(import(&data, pack), Err(ThemeError::Conflict)));
    assert_eq!(fs::read(data.join("theme-packs.json")).unwrap(), before);
    assert!(matches!(import(&data, sample()), Err(ThemeError::Conflict)));
    assert_eq!(fs::read(data.join("theme-packs.json")).unwrap(), before);
    remove(&data, "user-my-theme").unwrap();
    assert!(get(&data, "user-my-theme").unwrap().is_none());
    assert_eq!(catalog(&data).unwrap().len(), 20);
}

#[test]
fn builtins_can_be_hidden_and_restored_without_deleting_customs() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    import(data, custom("user-my-theme")).unwrap();
    remove(data, "kalnor-ink-dark").unwrap();
    assert!(get(data, "kalnor-ink-dark").unwrap().is_none());
    assert!(get(data, "user-my-theme").unwrap().is_some());
    assert!(matches!(
        import(
            data,
            ThemePack {
                id: "kalnor-ink-dark".to_owned(),
                ..sample()
            }
        ),
        Err(ThemeError::Conflict)
    ));
    restore_builtins(data).unwrap();
    assert!(get(data, "kalnor-ink-dark").unwrap().is_some());
    assert!(get(data, "user-my-theme").unwrap().is_some());
}

#[test]
fn concurrent_imports_and_duplicate_imports_do_not_lose_updates() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let barrier = Arc::new(Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|index| {
            let data = data.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                import(&data, custom(&format!("user-custom-{index}")))
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap().unwrap();
    }
    assert_eq!(catalog(&data).unwrap().len(), 28);
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let data = data.clone();
            std::thread::spawn(move || import(&data, custom("user-same-id")))
        })
        .collect();
    let accepted = threads
        .into_iter()
        .map(|thread| thread.join().unwrap().is_ok())
        .filter(|accepted| *accepted)
        .count();
    assert_eq!(accepted, 1);
    assert_eq!(catalog(&data).unwrap().len(), 29);
}

#[test]
fn registry_count_and_corrupt_file_boundaries_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    for index in 0..64 {
        import(root.path(), custom(&format!("user-custom-{index}"))).unwrap();
    }
    let before = fs::read(root.path().join("theme-packs.json")).unwrap();
    assert!(matches!(
        import(root.path(), custom("user-one-too-many")),
        Err(ThemeError::SizeLimit)
    ));
    assert_eq!(
        fs::read(root.path().join("theme-packs.json")).unwrap(),
        before
    );
    fs::write(root.path().join("theme-packs.json"), b"not JSON").unwrap();
    assert!(catalog(root.path()).is_err());
    assert!(import(root.path(), custom("user-no-reset")).is_err());
    assert_eq!(
        fs::read(root.path().join("theme-packs.json")).unwrap(),
        b"not JSON"
    );
    fs::write(
        root.path().join("theme-packs.json"),
        vec![b' '; 4 * 1024 * 1024 + 1],
    )
    .unwrap();
    assert!(matches!(catalog(root.path()), Err(ThemeError::SizeLimit)));
}

#[cfg(unix)]
#[test]
fn symlinks_and_special_files_are_rejected_without_touching_outside() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    fs::write(&outside, b"private fixture").unwrap();
    let data = root.path().join("data");
    fs::create_dir(&data).unwrap();
    symlink(&outside, data.join("theme-packs.json")).unwrap();
    assert!(catalog(&data).is_err());
    assert!(import(&data, custom("user-no-leak")).is_err());
    assert_eq!(fs::read(&outside).unwrap(), b"private fixture");
    fs::remove_file(data.join("theme-packs.json")).unwrap();
    fs::remove_file(data.join("theme-packs.lock")).unwrap();
    symlink(&outside, data.join("theme-packs.lock")).unwrap();
    assert!(import(&data, custom("user-no-lock-link")).is_err());
    assert_eq!(fs::read(&outside).unwrap(), b"private fixture");
    fs::remove_file(data.join("theme-packs.lock")).unwrap();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        data.join("theme-packs.json"),
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR,
        0,
    )
    .unwrap();
    assert!(catalog(&data).is_err());
    let alias = root.path().join("alias");
    symlink(&data, &alias).unwrap();
    assert!(catalog(&alias).is_err());
}

#[test]
fn defaults_and_selected_slots_cannot_be_removed_and_bad_selection_fails_closed() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    for id in ["kalnor-lime-light", "kalnor-lime-dark"] {
        assert!(matches!(remove(&data, id), Err(ThemeError::InUse)));
        assert!(!data.exists());
    }
    import(&data, custom("user-selected-theme")).unwrap();
    fs::write(
        data.join("appearance.json"),
        br#"{"theme":"dark","palette_light":"user-selected-theme","palette_dark":"kalnor-ink-dark"}"#,
    )
    .unwrap();
    let before = fs::read(data.join("theme-packs.json")).unwrap();
    for id in ["user-selected-theme", "kalnor-ink-dark"] {
        assert!(matches!(remove(&data, id), Err(ThemeError::InUse)));
        assert_eq!(fs::read(data.join("theme-packs.json")).unwrap(), before);
    }
    fs::write(data.join("appearance.json"), b"malformed selection").unwrap();
    assert!(remove(&data, "user-selected-theme").is_err());
    assert_eq!(fs::read(data.join("theme-packs.json")).unwrap(), before);
}

#[test]
fn selection_guard_serializes_removal_and_rechecks_the_new_selection() {
    use std::sync::mpsc;
    use std::time::Duration;
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    import(&data, custom("user-newly-selected")).unwrap();
    let guard = registry_lock(&data).unwrap();
    let (sender, receiver) = mpsc::channel();
    let target = data.clone();
    let worker = std::thread::spawn(move || {
        sender.send(remove(&target, "user-newly-selected")).unwrap();
    });
    assert!(receiver.recv_timeout(Duration::from_millis(50)).is_err());
    fs::write(
        data.join("appearance.json"),
        br#"{"theme":"light","palette_light":"user-newly-selected","palette_dark":"kalnor-lime-dark"}"#,
    )
    .unwrap();
    drop(guard);
    assert!(matches!(
        receiver.recv_timeout(Duration::from_secs(2)).unwrap(),
        Err(ThemeError::InUse)
    ));
    worker.join().unwrap();
    assert!(get(&data, "user-newly-selected").unwrap().is_some());
}

#[test]
fn import_namespace_cannot_shadow_legacy_or_future_builtin_names() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("absent");
    for id in [
        "slate",
        "monokai",
        "werkbuch",
        "kalnor-future-dark",
        "user-",
    ] {
        let pack = ThemePack {
            id: id.to_owned(),
            ..sample()
        };
        assert!(matches!(import(&data, pack), Err(ThemeError::Identifier)));
        assert!(!data.exists());
    }
    import(&data, custom("user-personal")).unwrap();
    assert!(get(&data, "user-personal").unwrap().is_some());
}

#[test]
fn contrast_thresholds_are_not_rounded_into_acceptance() {
    let mut pack = custom("user-threshold");
    pack.colors
        .insert("background".to_owned(), "#ffffff".to_owned());
    for (foreground, minimum, accepted) in [
        ("#767676", 4.5, true),
        ("#777777", 4.5, false),
        ("#949494", 3.0, true),
        ("#959595", 3.0, false),
    ] {
        pack.colors.insert("text".to_owned(), foreground.to_owned());
        assert_eq!(
            pack.contrast_pair("text", "background", minimum).is_ok(),
            accepted
        );
    }
    let light = luminance(parse_color("#ffffff").unwrap());
    let dark = luminance(parse_color("#767676").unwrap());
    let exact = (light + 0.05) / (dark + 0.05);
    pack.colors.insert("text".to_owned(), "#767676".to_owned());
    assert!(
        pack.contrast_pair("text", "background", exact - 0.000001)
            .is_ok()
    );
    assert!(pack.contrast_pair("text", "background", exact).is_ok());
    assert!(
        pack.contrast_pair("text", "background", exact + 0.000001)
            .is_err()
    );
}

#[test]
fn on_foreground_uses_the_canonical_wcag_formula_and_rejects_non_colors() {
    assert_eq!(foreground_on("#000000").unwrap(), "#ffffff");
    assert_eq!(foreground_on("#ffffff").unwrap(), "#000000");
    assert_eq!(foreground_on("#757575").unwrap(), "#ffffff");
    assert_eq!(foreground_on("#767676").unwrap(), "#000000");
    for value in ["white", "#fff", "#FFFFFF", "url(x)", "#00000000"] {
        assert!(matches!(foreground_on(value), Err(ThemeError::Color)));
    }
    for pack in builtin_themes().unwrap() {
        for color in pack.colors.values() {
            let foreground = parse_color(foreground_on(color).unwrap()).unwrap();
            let background = parse_color(color).unwrap();
            let a = luminance(foreground);
            let b = luminance(background);
            assert!((a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5);
        }
    }
}

#[cfg(unix)]
#[test]
fn publication_failure_preserves_the_previous_registry() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::getuid().is_root() {
        return; // Root bypasses this fixture's discretionary write protection.
    }
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    import(&data, custom("user-existing")).unwrap();
    let before = fs::read(data.join("theme-packs.json")).unwrap();
    fs::set_permissions(&data, fs::Permissions::from_mode(0o500)).unwrap();
    let result = import(&data, custom("user-new"));
    let after = fs::read(data.join("theme-packs.json")).unwrap();
    fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(result, Err(ThemeError::Io(_))));
    assert_eq!(after, before);
    assert!(get(&data, "user-existing").unwrap().is_some());
    assert!(get(&data, "user-new").unwrap().is_none());
}

#[test]
fn preference_reader_is_read_only_and_bounds_the_opened_file() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("absent");
    assert_eq!(read_appearance_bytes(&data).unwrap(), None);
    assert!(!data.exists());
    fs::create_dir(&data).unwrap();
    assert_eq!(read_appearance_bytes(&data).unwrap(), None);
    assert_eq!(fs::read_dir(&data).unwrap().count(), 0);
    for size in [4095, 4096, 4097] {
        let input = vec![b' '; size];
        fs::write(data.join("appearance.json"), &input).unwrap();
        if size <= 4096 {
            assert_eq!(read_appearance_bytes(&data).unwrap(), Some(input));
        } else {
            assert!(matches!(
                read_appearance_bytes(&data),
                Err(ThemeError::SizeLimit)
            ));
        }
    }
    assert_eq!(fs::read_dir(&data).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn preference_reader_rejects_symlink_and_fifo_without_exposing_outside() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    fs::create_dir(&data).unwrap();
    let outside = root.path().join("outside");
    fs::write(&outside, b"private fixture: do not read").unwrap();
    let appearance = data.join("appearance.json");
    symlink(&outside, &appearance).unwrap();
    assert!(read_appearance_bytes(&data).is_err());
    fs::remove_file(&appearance).unwrap();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &appearance,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR,
        0,
    )
    .unwrap();
    assert!(matches!(
        read_appearance_bytes(&data),
        Err(ThemeError::InvalidFile)
    ));
    assert_eq!(fs::read(&outside).unwrap(), b"private fixture: do not read");
    assert_eq!(fs::read_dir(&data).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn preference_reader_does_not_follow_symlink_replacement_races() {
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicBool, Ordering};
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    fs::create_dir(&data).unwrap();
    let outside = root.path().join("outside");
    fs::write(&outside, b"private fixture: do not return").unwrap();
    const GOOD: &[u8] = b"regular preference fixture";
    fs::write(data.join("appearance.json"), GOOD).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = stop.clone();
    let worker_data = data.clone();
    let worker_outside = outside.clone();
    let barrier = Arc::new(Barrier::new(2));
    let worker_barrier = barrier.clone();
    let worker = std::thread::spawn(move || {
        worker_barrier.wait();
        while !worker_stop.load(Ordering::Acquire) {
            let temporary = worker_data.join("race-link");
            symlink(&worker_outside, &temporary).unwrap();
            fs::rename(&temporary, worker_data.join("appearance.json")).unwrap();
            let temporary = worker_data.join("race-file");
            fs::write(&temporary, GOOD).unwrap();
            fs::rename(&temporary, worker_data.join("appearance.json")).unwrap();
        }
    });
    barrier.wait();
    let mut leaked = false;
    for _ in 0..512 {
        if let Ok(Some(bytes)) = read_appearance_bytes(&data) {
            leaked |= bytes != GOOD;
        }
    }
    stop.store(true, Ordering::Release);
    worker.join().unwrap();
    assert!(!leaked, "a replacement symlink leaked an outside file");
    assert_eq!(
        fs::read(&outside).unwrap(),
        b"private fixture: do not return"
    );
}

#[cfg(unix)]
#[test]
fn guarded_preference_write_stays_in_the_pinned_directory_after_path_replacement() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let moved = root.path().join("original-directory");
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(
        outside.join("appearance.json"),
        b"outside remains untouched",
    )
    .unwrap();
    let guard = registry_lock(&data).unwrap();
    fs::rename(&data, &moved).unwrap();
    symlink(&outside, &data).unwrap();
    let chosen = br#"{"theme":"dark","palette_light":"kalnor-lime-light","palette_dark":"kalnor-lime-dark"}"#;
    guard.write_appearance(chosen).unwrap();
    assert_eq!(fs::read(moved.join("appearance.json")).unwrap(), chosen);
    assert_eq!(
        fs::read(outside.join("appearance.json")).unwrap(),
        b"outside remains untouched"
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&moved).unwrap().count(), 2);
    let before = fs::read(moved.join("appearance.json")).unwrap();
    assert!(matches!(
        guard.write_appearance(&vec![b' '; 4097]),
        Err(ThemeError::SizeLimit)
    ));
    assert_eq!(fs::read(moved.join("appearance.json")).unwrap(), before);
}

#[test]
fn revision_bound_removal_preserves_a_reinstalled_package_with_the_same_id() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    let original = custom("user-reviewed");
    let old_revision = revision(&original).unwrap();
    assert_eq!(old_revision.len(), 64);
    assert_eq!(
        revision(&ThemePack::from_json(&original.to_json().unwrap()).unwrap()).unwrap(),
        old_revision
    );
    import(data, original.clone()).unwrap();
    remove_checked(data, &original.id, &old_revision).unwrap();
    let changed = ThemePack {
        name: "Reinstalled package with new content".to_owned(),
        ..original
    };
    import(data, changed.clone()).unwrap();
    let before = fs::read(data.join("theme-packs.json")).unwrap();
    assert!(matches!(
        remove_checked(data, &changed.id, &old_revision),
        Err(ThemeError::Conflict)
    ));
    assert_eq!(fs::read(data.join("theme-packs.json")).unwrap(), before);
    assert_eq!(get(data, &changed.id).unwrap(), Some(changed.clone()));
    let current_revision = revision(&changed).unwrap();
    assert_ne!(current_revision, old_revision);
    for invalid in [
        "".to_owned(),
        "f".repeat(63),
        "f".repeat(65),
        "F".repeat(64),
        "../".repeat(22),
    ] {
        assert!(matches!(
            remove_checked(data, &changed.id, &invalid),
            Err(ThemeError::Revision)
        ));
        assert_eq!(fs::read(data.join("theme-packs.json")).unwrap(), before);
    }
    remove_checked(data, &changed.id, &current_revision).unwrap();
    assert!(get(data, &changed.id).unwrap().is_none());
}
