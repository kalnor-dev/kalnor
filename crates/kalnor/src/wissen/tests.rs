//! Unit-Tests fuer Index-Erzeugung, Frontmatter, Geheimnisscan, Suche und Lesen.

use super::*;

fn schreibe(pfad: &Path, text: &str) {
    fs::create_dir_all(pfad.parent().unwrap()).unwrap();
    fs::write(pfad, text).unwrap();
}

fn lege_test_wissen_an(wurzel: &Path) {
    schreibe(
        &wurzel.join("private/projekte/alpha.md"),
        "---\ntitle: \"Projekt Alpha\"\ntype: projekt\nstatus: active\ncreated: 2026-10-01\nupdated: 2026-11-20\ntags: [rust, core]\n---\nSiehe [[beta#details|Beta]] und [[missing]].\n",
    );
    schreibe(
        &wurzel.join("private/wissen/beta.md"),
        "---\ntitle: Beta Wissen\ntype: wissen\nstatus: draft\ncreated: 2026-10-01\nupdated: 2026-10-10\nstale_after: 2020-01-01\n---\n> KONFLIKT: Alter Hinweis.\n\nDetails mit SECRET_WORD.\n",
    );
    schreibe(
        &wurzel.join("private/inbox/neu.md"),
        "---\ntitle: Inbox Eintrag\ntype: inbox\nstatus: draft\ncreated: 2026-11-01\nupdated: 2026-11-01\n---\nText.\n",
    );
    schreibe(
        &wurzel.join("private/profil.md"),
        "---\ntitle: Profil\ntype: kontext\nstatus: active\ncreated: 2026-11-01\nupdated: 2026-11-01\n---\nEinstieg.\n",
    );
    schreibe(
        &wurzel.join("private/daily/2026-11-25.md"),
        "# Wird im Index uebersprungen\n",
    );
    schreibe(
        &wurzel.join("private/pflege-log.md"),
        "# Wird uebersprungen\n",
    );
    schreibe(
        &wurzel.join("work/wissen/firma.md"),
        "---\ntitle: Firma\ntype: wissen\nstatus: active\ncreated: 2026-11-01\nupdated: 2026-11-01\n---\nIntern.\n",
    );
    schreibe(
        &wurzel.join("public/kontext/pub.md"),
        "---\ntitle: Oeffentlich\ntype: kontext\nstatus: active\ncreated: 2026-11-01\nupdated: 2026-11-01\n---\nHallo.\n",
    );
}

fn legacy_quellen(wurzel: &Path, work_write: bool) -> Quellen {
    let mut read = BTreeMap::new();
    let mut write = BTreeMap::new();
    for s in SCOPES {
        read.insert(s.to_owned(), wurzel.to_path_buf());
        if s != "work" || work_write {
            write.insert(s.to_owned(), wurzel.to_path_buf());
        }
    }
    Quellen {
        legacy: true,
        full_desktop: false,
        read_roots: read,
        write_roots: write,
        private_terms: Vec::new(),
    }
}

#[test]
fn frontmatter_und_wikilinks_regeln() {
    assert_eq!(
        validiere_frontmatter(&BTreeMap::new()),
        vec!["missing frontmatter"]
    );

    let schlecht = parse_frontmatter(
        "---\ntitle: T\ntype: falsch\nstatus: kaputt\ncreated: 2026-02-30\nupdated: 2026-11-01\nprojekt: Bad Space\n---\n",
    );
    let errs = validiere_frontmatter(&schlecht);
    assert!(errs.iter().any(|e| e.contains("invalid type")));
    assert!(errs.iter().any(|e| e.contains("invalid status")));
    assert!(errs.iter().any(|e| e.contains("invalid project")));
    assert!(
        errs.iter()
            .any(|e| e.contains("created is not a valid date"))
    );

    let links = wiki_links("Text [[a]], [[b#sec|Label]], [[ ]], [[c]].");
    assert_eq!(links, vec!["a", "b", "c"]);
}

#[test]
fn index_schreibt_deterministisch_und_lehnt_teil_legacy_ab() {
    let t = tempfile::tempdir().unwrap();
    let wurzel = t.path().join("wissen");
    lege_test_wissen_an(&wurzel);

    // Legacy ohne Schreibrecht fuer alle drei Scopes wird abgelehnt.
    let unvollstaendig = legacy_quellen(&wurzel, false);
    assert!(schreibe_index_dateien(&unvollstaendig).is_err());

    let q = legacy_quellen(&wurzel, true);
    let res = schreibe_index_dateien(&q).unwrap();
    assert_eq!(res.len(), 1);
    assert_eq!(res[0].notes, 6);
    let idx = fs::read_to_string(wurzel.join("INDEX.md")).unwrap();
    assert!(
        idx.contains("- [private/projekte/alpha.md](private/projekte/alpha.md) - Projekt Alpha")
    );
    assert!(
        idx.contains("- [private/wissen/beta.md](private/wissen/beta.md) - [entwurf] Beta Wissen"),
        "{idx}"
    );
    assert!(
        idx.contains("- [private/inbox/neu.md](private/inbox/neu.md) - [entwurf] Inbox Eintrag"),
        "{idx}"
    );
    assert!(!idx.contains("2026-11-25.md"));
    assert!(!idx.contains("pflege-log.md"));
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(wurzel.join("INDEX.md"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o644, "INDEX.md mode must be 0644, got {mode:o}");
}

#[test]
fn check_findet_links_stale_konflikte_geheimnisse_und_bom() {
    let t = tempfile::tempdir().unwrap();
    let wurzel = t.path().join("wissen");
    lege_test_wissen_an(&wurzel);
    let q = legacy_quellen(&wurzel, true);
    let b = pruefe_bestand(&q, false).unwrap();
    assert_eq!(b.notes_total, 6);
    assert_eq!(b.links, vec!["private/projekte/alpha.md: [[missing]]"]);
    assert_eq!(b.stale, vec!["private/wissen/beta.md (seit 2020-01-01)"]);
    assert_eq!(b.conflicts, vec!["private/wissen/beta.md (1)"]);
    // profil.md und inbox/ sind von orphans ausgenommen; alpha/firma/pub nicht verlinkt.
    assert!(
        !b.orphans
            .iter()
            .any(|o| o.ends_with("profil.md") || o.contains("inbox/"))
    );

    let mut geheim = Vec::new();
    scanne_url_passwoerter("a.md", "https://user:password@example.invalid", &mut geheim);
    assert!(geheim.is_empty(), "Platzhalter darf nicht melden");
    scanne_url_passwoerter(
        "a.md",
        "https://realuser:sUpErGeHeIm9@example.invalid",
        &mut geheim,
    );
    assert_eq!(geheim.len(), 1);

    let mut token_treffer = Vec::new();
    let sample_gh = format!("token: ghp_{}", "a1B2c3D4e5".repeat(3));
    scanne_geheimnismuster("b.md", &sample_gh, &mut token_treffer);
    assert_eq!(token_treffer.len(), 1);
}

#[test]
fn search_und_read_pruefen_scope_symlink_und_geheimnisse() {
    let t = tempfile::tempdir().unwrap();
    let wurzel = t.path().join("wissen");
    lege_test_wissen_an(&wurzel);
    schreibe(
        &wurzel.join("private/wissen/leak.md"),
        "---\ntitle: Leak Test\ntype: wissen\nstatus: active\ncreated: 2026-11-01\nupdated: 2026-11-01\n---\nBearer sehrgeheimestoken123456789 im Text.\n",
    );
    let aussen = t.path().join("aussen.md");
    schreibe(&aussen, "geheim");
    std::os::unix::fs::symlink(&aussen, wurzel.join("private/wissen/link.md")).unwrap();

    let q = legacy_quellen(&wurzel, true);
    let treffer = suche_notizen(&q, "sehrgeheimestoken123456789", Some("private"), 10).unwrap();
    assert_eq!(treffer.len(), 1);
    let snip = treffer[0].snippet.as_deref().unwrap();
    assert!(!snip.contains("sehrgeheimestoken123456789"), "{snip}");
    assert!(snip.contains("geschwärzt"), "{snip}");

    assert!(lese_notiz(&q, "private/wissen/link.md").is_err());
    assert!(lese_notiz(&q, "private/../aussen.md").is_err());
    assert!(lese_notiz(&q, "private/daily/2026-11-25.md").is_err());
    let ok = lese_notiz(&q, "private/projekte/alpha.md").unwrap();
    assert_eq!(ok.title, "Projekt Alpha");
}

#[test]
fn lauf_werkzeuge_erzwingen_vertraulichkeit_und_aktualitaet() {
    use kalnor_sandbox::Vertraulichkeitsklasse;

    let t = tempfile::tempdir().unwrap();
    let wurzel = t.path().join("wissen");
    lege_test_wissen_an(&wurzel);
    schreibe(
        &wurzel.join("public/archiv/alt.md"),
        "---\ntitle: Alte Archivnotiz\ntype: wissen\nstatus: active\ncreated: 2025-01-01\nupdated: 2025-01-01\n---\nHallo Archivinhalt GeheimwortArchiv.\n",
    );
    schreibe(
        &wurzel.join("public/wissen/veraltet.md"),
        "---\ntitle: Veraltete Notiz\ntype: wissen\nstatus: deprecated\ncreated: 2025-01-01\nupdated: 2025-01-01\n---\nHallo Deprecated GeheimwortDeprecated.\n",
    );

    let q = legacy_quellen(&wurzel, true);
    let kanon = fs::canonicalize(&wurzel).unwrap();
    assert_eq!(
        scope_mindestklasse_aus(&q, &kanon).map(|(k, _)| k),
        Some(Vertraulichkeitsklasse::AboCli)
    );
    assert_eq!(
        scope_mindestklasse_aus(&q, &kanon.join("public")).map(|(k, _)| k),
        Some(Vertraulichkeitsklasse::ApiExtern)
    );

    // Klasse external sieht nur public und blendet archiv/ + deprecated aus.
    assert!(
        suche_fuer_lauf(
            &q,
            Vertraulichkeitsklasse::ApiExtern,
            "Alpha",
            Some("private"),
            10
        )
        .is_err()
    );
    assert!(
        lese_fuer_lauf(
            &q,
            Vertraulichkeitsklasse::ApiExtern,
            "private/projekte/alpha.md"
        )
        .is_err()
    );
    let (suche_ext, privat_ext) =
        suche_fuer_lauf(&q, Vertraulichkeitsklasse::ApiExtern, "Hallo", None, 10).unwrap();
    assert!(!privat_ext);
    assert!(suche_ext.contains("public/kontext/pub.md"), "{suche_ext}");
    assert!(!suche_ext.contains("private/"), "{suche_ext}");
    assert!(!suche_ext.contains("work/"), "{suche_ext}");
    assert!(!suche_ext.contains("public/archiv/"), "{suche_ext}");
    assert!(!suche_ext.contains("alt.md"), "{suche_ext}");
    assert!(!suche_ext.contains("veraltet.md"), "{suche_ext}");

    // Direktes Lesen von archiv/ und deprecated ist ebenfalls gesperrt.
    assert!(lese_fuer_lauf(&q, Vertraulichkeitsklasse::AboCli, "public/archiv/alt.md").is_err());
    assert!(
        lese_fuer_lauf(
            &q,
            Vertraulichkeitsklasse::AboCli,
            "public/wissen/veraltet.md"
        )
        .is_err()
    );

    // Lesen einer privaten Notiz mit stale_after und KONFLIKT-Block markiert privat + Warnungen.
    let (beta_text, ist_privat) =
        lese_fuer_lauf(&q, Vertraulichkeitsklasse::AboCli, "private/wissen/beta.md").unwrap();
    assert!(ist_privat);
    assert!(beta_text.contains("[WISSENSNOTIZ private/wissen/beta.md"));
    assert!(beta_text.contains("stale_after (2020-01-01)"));
    assert!(beta_text.contains("CONFLICT block"));
    assert!(beta_text.ends_with("[ENDE WISSENSNOTIZ]"));
}

#[test]
fn index_excludes_archives_and_deprecated_and_sets_0644() {
    use std::os::unix::fs::PermissionsExt;

    let t = tempfile::tempdir().unwrap();
    let wurzel = t.path().join("wissen");
    schreibe(
        &wurzel.join("private/wissen/live.md"),
        "---\ntitle: Live Note\ntype: wissen\nstatus: active\nverified: true\ncreated: 2026-12-01\nupdated: 2026-12-01\n---\nText.\n",
    );
    schreibe(
        &wurzel.join("private/wissen/draft-note.md"),
        "---\ntitle: Draft Note\ntype: wissen\nstatus: draft\nverified: false\ncreated: 2026-12-01\nupdated: 2026-12-01\n---\nText.\n",
    );
    schreibe(
        &wurzel.join("private/archiv/old.md"),
        "---\ntitle: Old Note\ntype: wissen\nstatus: deprecated\ncreated: 2025-01-01\nupdated: 2025-01-01\n---\nOld.\n",
    );
    schreibe(
        &wurzel.join("private/legacy-archiv/old2.md"),
        "---\ntitle: Old Legacy\ntype: wissen\nstatus: deprecated\ncreated: 2025-01-01\nupdated: 2025-01-01\n---\nOld.\n",
    );
    schreibe(
        &wurzel.join("private/wissen/dep-outside.md"),
        "---\ntitle: Deprecated Outside\ntype: wissen\nstatus: deprecated\ncreated: 2025-01-01\nupdated: 2025-01-01\n---\nOld.\n",
    );

    let q = legacy_quellen(&wurzel, true);
    let res = schreibe_index_dateien(&q).unwrap();
    assert_eq!(res[0].notes, 2);

    let idx = fs::read_to_string(wurzel.join("INDEX.md")).unwrap();
    assert!(idx.contains("- [private/wissen/live.md](private/wissen/live.md) - Live Note"));
    assert!(idx.contains(
        "- [private/wissen/draft-note.md](private/wissen/draft-note.md) - [entwurf] Draft Note"
    ));
    assert!(!idx.contains("private/archiv/old.md"));
    assert!(!idx.contains("private/legacy-archiv/old2.md"));
    assert!(!idx.contains("dep-outside.md"));
    assert!(idx.contains("<!-- Archivierte Notizen ausgeblendet: 3 -->"));
    let mode = fs::metadata(wurzel.join("INDEX.md"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o644);
}

#[test]
fn check_enforces_lifecycle_drawer_allowlist_and_links() {
    let t = tempfile::tempdir().unwrap();
    let wurzel = t.path().join("wissen");
    schreibe(
        &wurzel.join("private/archiv/bad-active.md"),
        "---\ntitle: Bad Active\ntype: wissen\nstatus: active\ncreated: 2025-01-01\nupdated: 2025-01-01\nstale_after: 2020-01-01\n---\nShould not trigger stale.\n",
    );
    schreibe(
        &wurzel.join("private/wissen/bad-dep.md"),
        "---\ntitle: Bad Dep\ntype: wissen\nstatus: deprecated\ncreated: 2025-01-01\nupdated: 2025-01-01\n---\nMoved wrongly.\n",
    );
    schreibe(
        &wurzel.join("private/wissen/bad-verified.md"),
        "---\ntitle: Bad Verified\ntype: projekt\nstatus: active\nverified: false\ncreated: 2026-12-01\nupdated: 2026-12-01\nexported_from: legacy\n---\nSee `[[ignored-inline]]` and [broken](../nowhere.md) and [[only-arch]].\n```\n[[ignored-fence]]\n[also-ignored](../nope.md)\n```\n~~~\n[[ignored-tilde]]\n~~~\n",
    );
    schreibe(
        &wurzel.join("private/archiv/only-arch.md"),
        "---\ntitle: Archived Target\ntype: wissen\nstatus: deprecated\ncreated: 2025-01-01\nupdated: 2025-01-01\n---\nHistory.\n",
    );
    schreibe(
        &wurzel.join("private/archiv/dup.md"),
        "---\ntitle: Dup 1\ntype: wissen\nstatus: deprecated\ncreated: 2025-01-01\nupdated: 2025-01-01\nexported_from: allowed-in-archive\n---\nOld.\n",
    );
    schreibe(
        &wurzel.join("private/wissen/dup.md"),
        "---\ntitle: Dup 2\ntype: wissen\nstatus: active\nverified: true\ncreated: 2026-12-01\nupdated: 2026-12-01\n---\nValid [archive link](../archiv/only-arch.md) and [[bad-verified]].\n",
    );

    let q = legacy_quellen(&wurzel, true);
    let b = pruefe_bestand(&q, false).unwrap();

    assert!(
        b.frontmatter.iter().any(|e| e.contains("bad-active.md")
            && e.contains("archived note must have status: deprecated"))
    );
    assert!(
        b.frontmatter.iter().any(|e| e.contains("bad-dep.md")
            && e.contains("deprecated note must be stored under archiv/"))
    );
    assert!(
        b.frontmatter.iter().any(|e| e.contains("bad-verified.md")
            && e.contains("active note cannot have verified: false"))
    );
    assert!(
        b.frontmatter.iter().any(|e| e.contains("bad-verified.md")
            && e.contains("unknown frontmatter key: exported_from"))
    );
    assert!(b.frontmatter.iter().any(|e| e.contains("bad-verified.md")
        && e.contains("type 'projekt' does not match folder 'wissen/'")));
    assert!(
        !b.frontmatter
            .iter()
            .any(|e| e.contains("dup.md") && e.contains("unknown frontmatter key")),
        "frozen archive skips allowlist"
    );

    assert!(
        b.links
            .iter()
            .any(|e| e.contains("broken relative link") && e.contains("../nowhere.md"))
    );
    assert!(b.links.iter().any(|e| e.contains("ambiguous stem 'dup'")));
    assert!(!b.links.iter().any(|e| e.contains("ignored-inline")));
    assert!(!b.links.iter().any(|e| e.contains("ignored-fence")));
    assert!(!b.links.iter().any(|e| e.contains("ignored-tilde")));
    assert!(!b.links.iter().any(|e| e.contains("nope.md")));

    assert!(
        b.warnings
            .iter()
            .any(|w| w.contains("[[only-arch]] points only to archive"))
    );
    assert!(
        b.warnings
            .iter()
            .any(|w| w.contains("[../archiv/only-arch.md] points to archive"))
    );

    assert!(
        !b.stale.iter().any(|e| e.contains("bad-active.md")),
        "archive skips stale_after"
    );
    assert!(
        !b.orphans.iter().any(|e| e.contains("archiv/")),
        "archive skips orphan check"
    );
    assert!(b.errors_total > 0);
}

#[test]
fn check_enforces_scope_isolation_with_configurable_private_terms() {
    let t = tempfile::tempdir().unwrap();
    let wurzel = t.path().join("wissen");
    schreibe(
        &wurzel.join("private/wissen/priv.md"),
        "---\ntitle: Private\ntype: wissen\nstatus: active\nverified: true\ncreated: 2026-12-01\nupdated: 2026-12-01\n---\nHost secret-node01 and private-lab.invalid are fine here.\n",
    );
    schreibe(
        &wurzel.join("public/wissen/pub.md"),
        "---\ntitle: Public Leak\ntype: wissen\nstatus: active\nverified: true\ncreated: 2026-12-01\nupdated: 2026-12-01\n---\nOops secret-node01 leaked.\n",
    );
    schreibe(
        &wurzel.join("work/wissen/partial.md"),
        "---\ntitle: Partial Ok\ntype: wissen\nstatus: active\nverified: true\ncreated: 2026-12-01\nupdated: 2026-12-01\n---\nIdentifier mysecret-node01x should not trigger boundary match.\n",
    );
    schreibe(
        &wurzel.join(".kalnor/knowledge-check.json"),
        r#"{"private_terms": ["private-lab.invalid"]}"#,
    );
    schreibe(
        &wurzel.join("work/wissen/cfg-leak.md"),
        "---\ntitle: Repo Config Leak\ntype: wissen\nstatus: active\nverified: true\ncreated: 2026-12-01\nupdated: 2026-12-01\n---\nMentions private-lab.invalid.\n",
    );

    let mut q = legacy_quellen(&wurzel, true);
    q.private_terms = vec!["secret-node01".to_owned()];
    let b = pruefe_bestand(&q, false).unwrap();
    assert_eq!(b.scope_leaks.len(), 2, "{:?}", b.scope_leaks);
    assert!(
        b.scope_leaks
            .iter()
            .any(|e| e.contains("public/wissen/pub.md") && e.contains("secret-node01"))
    );
    assert!(
        b.scope_leaks
            .iter()
            .any(|e| e.contains("work/wissen/cfg-leak.md") && e.contains("private-lab.invalid"))
    );
    assert!(b.errors_total >= 2);
}
