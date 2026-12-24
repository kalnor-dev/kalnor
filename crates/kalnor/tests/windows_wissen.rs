#![cfg(windows)]

mod gemeinsam;

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

fn index_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let t = tempfile::tempdir_in(std::env::var_os("USERPROFILE").unwrap()).unwrap();
    let acl = eigene_acl("");
    acl.apply_to_tree(t.path(), true).unwrap();
    let konfig = t.path().join("konfig");
    fs::create_dir(&konfig).unwrap();
    (t, konfig)
}

fn eigene_acl(zusatz: &str) -> win_custody::SecurityDescriptor {
    let sid = win_custody::current_user_sid_string().unwrap();
    win_custody::SecurityDescriptor::from_sddl(&format!(
        "D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA){zusatz}"
    ))
    .unwrap()
}

fn index_quellen(konfig: &Path, legacy: bool, sources: Value) {
    fs::write(
        konfig.join("sources.json"),
        json!({"version": 1, "legacy": legacy, "sources": sources}).to_string(),
    )
    .unwrap();
}

#[test]
fn index_schreibt_nur_freigegebenen_scope_mit_begrenzter_notizgroesse() {
    let (t, konfig) = index_fixture();
    let public = t.path().join("pub");
    let work = t.path().join("work");
    fs::create_dir_all(public.join("public/notizen")).unwrap();
    fs::create_dir_all(public.join("private")).unwrap();
    fs::create_dir_all(work.join("work")).unwrap();
    fs::write(
        public.join("private/geheim.md"),
        "---\ntitle: Fixture-Sperre\n---\n",
    )
    .unwrap();
    fs::write(
        work.join("work/lesen.md"),
        "---\ntitle: Fixture-NurLesen\n---\n",
    )
    .unwrap();
    index_quellen(
        &konfig,
        false,
        json!({
            "public": {"root": public, "read": true, "write": true},
            "work": {"root": work, "read": true, "write": false},
            "private": {"root": t.path().join("ungueltig-und-gesperrt"), "read": false, "write": false}
        }),
    );

    let name = "public/notizen/Gr\u{00fc}n.md";
    let mut notiz = "---\ntitle: Gr\u{00fc}ner Entwurf\n---\n"
        .as_bytes()
        .to_vec();
    notiz.resize(1024 * 1024 - 1, b'x');
    fs::write(public.join(name), &notiz).unwrap();
    let berichtet = json_ausgabe(aufruf(&konfig, &["wissen", "index", "--json"]));
    assert_eq!(berichtet["written"].as_array().unwrap().len(), 1);
    assert_eq!(berichtet["written"][0]["scope"], "public");
    assert_eq!(berichtet["written"][0]["notes"], 1);
    let erzeugt = fs::read_to_string(public.join("INDEX.md")).unwrap();
    assert!(erzeugt.contains(&format!("[{name}]({name}) - Gr\u{00fc}ner Entwurf")));
    assert!(!erzeugt.contains("Fixture-"));
    assert!(!work.join("INDEX.md").exists());

    notiz.push(b'x');
    fs::write(public.join(name), &notiz).unwrap();
    assert!(aufruf(&konfig, &["wissen", "index"]).status.success());
    assert_eq!(
        fs::read_to_string(public.join("INDEX.md")).unwrap(),
        erzeugt
    );

    notiz.push(b'x');
    fs::write(public.join(name), &notiz).unwrap();
    let grenze = aufruf(&konfig, &["wissen", "index"]);
    assert!(!grenze.status.success());
    assert!(String::from_utf8_lossy(&grenze.stderr).contains("1 MiB"));
    assert_eq!(
        fs::read_to_string(public.join("INDEX.md")).unwrap(),
        erzeugt
    );
}

#[test]
fn index_lehnt_ueberlappende_wurzeln_und_verlinkte_ziele_vor_erster_aenderung_ab() {
    let (t, konfig) = index_fixture();
    let public = t.path().join("pub");
    let work = t.path().join("work");
    let privat = public.join("unterordner");
    fs::create_dir_all(&privat).unwrap();
    fs::create_dir(&work).unwrap();
    index_quellen(
        &konfig,
        false,
        json!({
            "public": {"root": public, "read": true, "write": true},
            "private": {"root": privat, "read": true, "write": false}
        }),
    );
    let ueberlappt = aufruf(&konfig, &["wissen", "index"]);
    assert!(!ueberlappt.status.success());
    assert!(String::from_utf8_lossy(&ueberlappt.stderr).contains("overlap"));
    assert!(!public.join("INDEX.md").exists());

    index_quellen(
        &konfig,
        false,
        json!({
            "public": {"root": public, "read": true, "write": true},
            "work": {"root": work, "read": true, "write": true}
        }),
    );
    let aussen = t.path().join("aussendatei.md");
    fs::write(&aussen, "Synthetischer Bestand").unwrap();
    fs::hard_link(&aussen, work.join("INDEX.md")).unwrap();
    let verlinkt = aufruf(&konfig, &["wissen", "index"]);
    assert!(!verlinkt.status.success());
    assert!(String::from_utf8_lossy(&verlinkt.stderr).contains("INDEX not safely readable"));
    assert!(!public.join("INDEX.md").exists());
    assert_eq!(fs::read_to_string(aussen).unwrap(), "Synthetischer Bestand");
}

#[test]
fn gemeinsamer_legacy_index_verlangt_drei_sichere_schreibfreigaben() {
    let (t, konfig) = index_fixture();
    let repo = t.path().join("wissen");
    let ziel = repo.join("INDEX.md");
    for scope in ["private", "public", "work"] {
        fs::create_dir_all(repo.join(scope)).unwrap();
        fs::write(repo.join(scope).join("notiz.md"), "# Test").unwrap();
    }
    fs::write(&ziel, "Legacy-Altbestand").unwrap();
    let freigaben = |private_write| {
        json!({
            "private": {"root": repo, "read": true, "write": private_write},
            "public": {"root": repo, "read": true, "write": true},
            "work": {"root": repo, "read": true, "write": true}
        })
    };
    index_quellen(&konfig, true, freigaben(false));
    let teil = aufruf(&konfig, &["wissen", "index"]);
    assert!(!teil.status.success());
    assert!(String::from_utf8_lossy(&teil.stderr).contains("drei Schreibfreigaben"));
    assert_eq!(fs::read_to_string(&ziel).unwrap(), "Legacy-Altbestand");

    index_quellen(&konfig, true, freigaben(true));
    eigene_acl("(A;;0x02;;;BU)")
        .apply_to_tree(&konfig.join("sources.json"), true)
        .unwrap();
    let fremd = aufruf(&konfig, &["wissen", "index"]);
    assert!(!fremd.status.success());
    assert!(
        String::from_utf8_lossy(&fremd.stderr).contains("Source authorization not safely readable")
    );
    assert_eq!(fs::read_to_string(&ziel).unwrap(), "Legacy-Altbestand");
    eigene_acl("")
        .apply_to_tree(&konfig.join("sources.json"), true)
        .unwrap();

    let abweichend = aufruf(&konfig, &["wissen", "index"]);
    assert!(!abweichend.status.success());
    assert!(String::from_utf8_lossy(&abweichend.stderr).contains("differs"));
    assert_eq!(fs::read_to_string(&ziel).unwrap(), "Legacy-Altbestand");
    fs::rename(&ziel, repo.join("index-alt.md")).unwrap();
    let berichtet = json_ausgabe(aufruf(&konfig, &["wissen", "index", "--json"]));
    assert_eq!(berichtet["written"].as_array().unwrap().len(), 1);
    assert_eq!(berichtet["written"][0]["scope"], "alle");
    assert_eq!(berichtet["written"][0]["notes"], 3);
    let erzeugt = fs::read_to_string(&ziel).unwrap();
    for scope in ["private", "public", "work"] {
        assert!(erzeugt.contains(&format!("{scope}/notiz.md")));
    }
}

fn aufruf(konfig: &Path, argumente: &[&str]) -> Output {
    gemeinsam::kalnor_befehl()
        .env("KALNOR_CONFIG", konfig)
        .env("USERPROFILE", konfig.parent().unwrap())
        .env("KALNOR_DATA", konfig.join("daten"))
        .args(argumente)
        .output()
        .unwrap()
}

fn quelle(t: &tempfile::TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
    let konfig = t.path().join("konfig");
    let quelle = t.path().join("quelle");
    fs::create_dir(&konfig).unwrap();
    fs::create_dir_all(quelle.join("public/notizen")).unwrap();
    fs::create_dir_all(quelle.join("private")).unwrap();
    fs::write(
        konfig.join("sources.json"),
        json!({
            "version": 1,
            "sources": {
                "public": {"root": quelle, "read": true, "write": false},
                "private": {"root": quelle, "read": false, "write": false}
            }
        })
        .to_string(),
    )
    .unwrap();
    (konfig, quelle)
}

fn json_ausgabe(ausgabe: Output) -> Value {
    assert!(
        ausgabe.status.success(),
        "{}",
        String::from_utf8_lossy(&ausgabe.stderr)
    );
    serde_json::from_slice(&ausgabe.stdout).unwrap()
}

#[test]
fn lesen_und_suche_bleiben_im_freigegebenen_baum() {
    let t = tempfile::tempdir().unwrap();
    let (konfig, quelle) = quelle(&t);
    let name = "public/notizen/Gr\u{00fc}n.md";
    let aussen = t.path().join("aussen");
    fs::create_dir(&aussen).unwrap();
    fs::write(aussen.join("fremd.md"), "SynthetischerAussentreffer").unwrap();
    fs::create_dir(quelle.join("public/SeCrEtS")).unwrap();
    fs::write(
        quelle.join("public/SeCrEtS/verborgen.md"),
        "SynthetischerAussentreffer",
    )
    .unwrap();
    fs::write(
        quelle.join("private/intern.md"),
        "SynthetischerAussentreffer",
    )
    .unwrap();
    fs::write(quelle.join(name), "Nur SynthetischerInhalt").unwrap();
    fs::hard_link(aussen.join("fremd.md"), quelle.join("public/hardlink.md")).unwrap();

    // Junctions sind auf NTFS ohne Symlink-Privileg moeglich. Der Test uebergibt
    // Pfade als Umgebungswerte, damit PowerShell sie nicht als Code parst.
    let status = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$ErrorActionPreference = 'Stop'; New-Item -ItemType Junction -Path $env:KALNOR_TEST_LINK -Target $env:KALNOR_TEST_AUSSEN | Out-Null",
        ])
        .env("KALNOR_TEST_LINK", quelle.join("public/umleitung"))
        .env("KALNOR_TEST_AUSSEN", &aussen)
        .status()
        .unwrap();
    assert!(status.success());

    let notiz = json_ausgabe(aufruf(&konfig, &["wissen", "read", name, "--json"]));
    assert_eq!(notiz["text"], "Nur SynthetischerInhalt");
    let treffer = json_ausgabe(aufruf(
        &konfig,
        &["wissen", "search", "SynthetischerInhalt", "--json"],
    ));
    assert_eq!(treffer["hits"].as_array().unwrap().len(), 1);
    assert_eq!(treffer["hits"][0]["id"], name);

    let treffer = json_ausgabe(aufruf(
        &konfig,
        &["wissen", "search", "SynthetischerAussentreffer", "--json"],
    ));
    assert_eq!(treffer["hits"], json!([]));
    for id in [
        "public/umleitung/fremd.md",
        "public/SeCrEtS/verborgen.md",
        "public/secrets/verborgen.md",
        "public/hardlink.md",
        "private/intern.md",
        "public/../aussen/fremd.md",
        "public/notizen/CON.md",
        "public/notizen/Gr\u{00fc}n.md:stream.md",
        "public/notizen./Gr\u{00fc}n.md",
    ] {
        let ausgabe = aufruf(&konfig, &["wissen", "read", id, "--json"]);
        assert_eq!(ausgabe.status.code(), Some(2), "{id}");
        assert!(ausgabe.stdout.is_empty(), "{id}");
    }
    assert_eq!(
        fs::read_to_string(aussen.join("fremd.md")).unwrap(),
        "SynthetischerAussentreffer"
    );
    assert!(!konfig.join("daten").exists());
}

#[test]
fn lesegrenze_in_utf8_bytes() {
    let t = tempfile::tempdir().unwrap();
    let (konfig, quelle) = quelle(&t);
    let id = "public/notizen/grenze.md";
    for (laenge, code) in [(1_048_575, 0), (1_048_576, 0), (1_048_577, 2)] {
        let text = "\u{00e4}".repeat(laenge / 2) + if laenge % 2 == 0 { "" } else { "x" };
        fs::write(quelle.join(id), text).unwrap();
        let ausgabe = aufruf(&konfig, &["wissen", "read", id, "--json"]);
        assert_eq!(ausgabe.status.code(), Some(code));
        if code == 0 {
            let json = json_ausgabe(ausgabe);
            assert_eq!(json["text"].as_str().unwrap().len(), laenge);
        } else {
            assert!(ausgabe.stdout.is_empty());
        }
    }
}

#[test]
fn linux_befehle_werden_vor_seiteneffekten_abgewiesen() {
    let t = tempfile::tempdir().unwrap();
    let konfig = t.path().join("fehlt");
    for argumente in [
        &["run", "--cwd", ".", "--", "Synthetisch"][..],
        &["web"],
        &["apply", "run_11111111111111111111111111111111"],
        &["wissen", "index"],
        &["env", "bootstrap"],
    ] {
        let ausgabe = aufruf(&konfig, argumente);
        assert_eq!(ausgabe.status.code(), Some(2), "{argumente:?}");
        assert!(ausgabe.stdout.is_empty());
    }
    assert!(!konfig.exists());
}

fn git(repo: &Path, args: &[&str]) {
    let ausgabe = Command::new("git")
        .arg("-C")
        .arg(repo)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(args)
        .output()
        .unwrap();
    assert!(
        ausgabe.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&ausgabe.stderr)
    );
}

fn vollstaendige_quelle(t: &tempfile::TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
    let (konfig, quelle) = quelle(t);
    fs::write(
        konfig.join("sources.json"),
        json!({
            "version": 1,
            "run": {"mode": "full-desktop", "enabled": true},
            "sources": {
                "public": {"root": quelle, "read": true, "write": false},
                "private": {"root": quelle, "read": false, "write": false}
            }
        })
        .to_string(),
    )
    .unwrap();
    (konfig, quelle)
}

#[test]
fn check_prueft_index_ohne_git_config_und_laesst_gesperrte_scopes_aus() {
    for hashart in ["sha1", "sha256"] {
        let t = tempfile::tempdir().unwrap();
        let (konfig, quelle) = vollstaendige_quelle(&t);
        fs::rename(quelle.join("private"), quelle.join("zwischen")).unwrap();
        fs::rename(quelle.join("zwischen"), quelle.join("PrIvAtE")).unwrap();
        let aussen = t.path().join("nicht-lesen.md");
        fs::write(&aussen, "\u{feff}Testinhalt").unwrap();
        fs::write(
            quelle.join("public/notizen/versioniert.txt"),
            "\u{feff}Testinhalt",
        )
        .unwrap();
        fs::write(
            quelle.join("PrIvAtE/scope-gesperrt.txt"),
            "\u{feff}Testinhalt",
        )
        .unwrap();
        git(
            &quelle,
            &["init", &format!("--object-format={hashart}"), "."],
        );
        git(&quelle, &["add", "--", "public", "PrIvAtE"]);
        git(&quelle, &["update-index", "--index-version", "4"]);

        // Waere der gesperrte Pfad geoeffnet worden, muesste die
        // Hardlink-Sperre den ganzen Check abbrechen.
        fs::remove_file(quelle.join("PrIvAtE/scope-gesperrt.txt")).unwrap();
        fs::hard_link(&aussen, quelle.join("PrIvAtE/scope-gesperrt.txt")).unwrap();

        // Ungueltige Git-Konfiguration und Include-Referenzen sind fuer die
        // Index-Pruefung irrelevant. Sie werden nie gelesen oder ausgefuehrt.
        fs::write(
            quelle.join(".git/config"),
            "[absichtlich ungueltig\n[include]\npath = ../nicht-lesen.md",
        )
        .unwrap();
        let ausgabe = gemeinsam::kalnor_befehl()
            .env("KALNOR_CONFIG", &konfig)
            .env("USERPROFILE", t.path())
            .env_remove("PATH")
            .env("GIT_INDEX_FILE", &aussen)
            .args(["wissen", "check", "--json"])
            .output()
            .unwrap();
        assert_eq!(ausgabe.status.code(), Some(1), "{hashart}");
        assert!(
            ausgabe.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&ausgabe.stderr)
        );
        let bericht: Value = serde_json::from_slice(&ausgabe.stdout).unwrap();
        assert_eq!(bericht["bom"], json!(["public/notizen/versioniert.txt"]));
        assert_eq!(bericht["errors_total"], 1);
        assert!(!String::from_utf8_lossy(&ausgabe.stdout).contains("scope-gesperrt"));
    }
}

#[test]
fn check_meldet_unpruefbaren_git_index_als_fehler() {
    let t = tempfile::tempdir().unwrap();
    let (konfig, quelle) = vollstaendige_quelle(&t);
    let pfad = quelle.join(".git/index");
    fs::write(quelle.join("public/note.txt"), b"Gueltiger Testinhalt").unwrap();
    git(&quelle, &["init", "."]);
    git(&quelle, &["add", "--", "public"]);
    let gueltig = fs::read(&pfad).unwrap();

    let mut defekt = gueltig.clone();
    let ende = defekt.len() - 1;
    defekt[ende] ^= 1;
    fs::write(&pfad, defekt).unwrap();
    let fehler = aufruf(&konfig, &["wissen", "check", "--json"]);
    assert_eq!(fehler.status.code(), Some(1));
    assert!(fehler.stdout.is_empty());
    assert!(String::from_utf8_lossy(&fehler.stderr).contains("invalid format or checksum"));

    fs::write(&pfad, &gueltig).unwrap();
    git(&quelle, &["update-index", "--split-index"]);
    let fehler = aufruf(&konfig, &["wissen", "check", "--json"]);
    assert_eq!(fehler.status.code(), Some(1));
    assert!(fehler.stdout.is_empty());
    assert!(String::from_utf8_lossy(&fehler.stderr).contains("split and sparse indexes"));

    let aussen = t.path().join("anderer-index");
    fs::write(&aussen, &gueltig).unwrap();
    fs::remove_file(&pfad).unwrap();
    fs::hard_link(&aussen, &pfad).unwrap();
    let fehler = aufruf(&konfig, &["wissen", "check", "--json"]);
    assert_eq!(fehler.status.code(), Some(1));
    assert!(fehler.stdout.is_empty());
    assert!(String::from_utf8_lossy(&fehler.stderr).contains("Git index not safely readable"));
    assert_eq!(fs::read(&aussen).unwrap(), gueltig);
}

#[test]
fn quellenfreigabe_mit_hardlink_erlaubt_keinen_fallback() {
    let t = tempfile::tempdir().unwrap();
    let (konfig, _) = quelle(&t);
    let primaer = konfig.join("sources.json");
    let legacy = t.path().join(".config/aios/sources.json");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    fs::hard_link(&primaer, &legacy).unwrap();
    let ausgabe = aufruf(&konfig, &["wissen", "search", "synthetisch", "--json"]);
    assert_eq!(ausgabe.status.code(), Some(2));
    assert!(ausgabe.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&ausgabe.stderr)
            .contains("Source authorization not safely readable")
    );
}

#[test]
fn session_start_beschraenkt_themenkarte_auf_freigegebene_scopes() {
    let t = tempfile::tempdir().unwrap();
    let (konfig, quelle) = quelle(&t);
    let sources = konfig.join("sources.json");
    let mut freigabe: Value = serde_json::from_slice(&fs::read(&sources).unwrap()).unwrap();
    fs::write(quelle.join("public/notizen/test.md"), "Public Test").unwrap();
    fs::create_dir(quelle.join("private/gesperrte-gruppe")).unwrap();
    fs::write(
        quelle.join("private/gesperrte-gruppe/verborgen.md"),
        "Private Test",
    )
    .unwrap();
    fs::write(
        quelle.join("INDEX.md"),
        "private/gesperrte-gruppe/verborgen.md",
    )
    .unwrap();

    for legacy in [true, false] {
        freigabe["legacy"] = json!(legacy);
        fs::write(&sources, freigabe.to_string()).unwrap();
        let ausgabe = aufruf(&konfig, &["hook", "session-start"]);
        assert!(ausgabe.status.success());
        let inhalt = String::from_utf8(ausgabe.stdout).unwrap();
        assert!(inhalt.contains("Themenkarte (1 Notizen"));
        assert!(inhalt.contains("public: notizen 1"));
        assert!(inhalt.contains("kalnor wissen search"));
        assert!(!inhalt.contains("gesperrte-gruppe"));
        assert!(!inhalt.contains("Full index"));
    }

    fs::create_dir(quelle.join("work")).unwrap();
    freigabe["legacy"] = json!(true);
    freigabe["sources"]["private"]["read"] = json!(true);
    freigabe["sources"]["work"] = json!({"root": quelle, "read": true});
    fs::write(&sources, freigabe.to_string()).unwrap();
    let ausgabe = aufruf(&konfig, &["hook", "session-start"]);
    assert!(ausgabe.status.success());
    assert!(
        String::from_utf8(ausgabe.stdout)
            .unwrap()
            .contains("Full index")
    );
    assert!(!konfig.join("daten").exists());
}
