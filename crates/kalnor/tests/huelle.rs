#![cfg(target_os = "linux")]

//! Huelle und Projektion von claude und codex (R20) mit echtem `/usr/bin/bwrap`:
//! geschuetzte Pfade sind unsichtbar, Schreiben landet in der Arbeitskopie und
//! nicht im Projekt, `apply` uebernimmt, `read` schreibt nichts.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use kalnor::huelle::{Projektion, claude_sandbox};
use kalnor::zugriff::Stufe;
use kalnor_protokoll::RunId;

const BWRAP: &str = "/usr/bin/bwrap";
const SH: &str = "/usr/bin/sh";

struct Umgebung {
    _t: tempfile::TempDir,
    home: PathBuf,
    daten: PathBuf,
    projekt: PathBuf,
}

fn umgebung() -> Option<Umgebung> {
    if !Path::new(BWRAP).exists() {
        eprintln!("{BWRAP} fehlt, Test uebersprungen");
        return None;
    }
    let t = tempfile::tempdir().unwrap();
    let w = fs::canonicalize(t.path()).unwrap();
    let home = w.join("home");
    let daten = w.join("daten");
    let projekt = w.join("projekt");
    fs::create_dir_all(home.join(".ssh")).unwrap();
    fs::create_dir_all(home.join(".gnupg")).unwrap();
    fs::create_dir_all(home.join(".claude/projects/echt")).unwrap();
    fs::create_dir_all(&daten).unwrap();
    fs::create_dir_all(&projekt).unwrap();
    fs::write(home.join(".ssh/id_test"), "GEHEIM-SSH").unwrap();
    fs::write(home.join(".gnupg/key"), "GEHEIM-GPG").unwrap();
    fs::write(home.join(".claude/.credentials.json"), "LOGIN").unwrap();
    fs::write(home.join(".claude.json"), "KONFIG").unwrap();
    fs::write(home.join(".claude/projects/echt/s.jsonl"), "VERLAUF").unwrap();
    fs::write(daten.join("ledger.sqlite"), "LEDGER").unwrap();
    fs::write(projekt.join("a.txt"), "alt").unwrap();
    Some(Umgebung {
        _t: t,
        home,
        daten,
        projekt,
    })
}

/// Fuehrt `skript` in der Huelle aus (wie claude: Home verdeckt, Projektion).
fn in_huelle(u: &Umgebung, projektion: &Projektion, skript: &str) -> String {
    let ablage = u.daten.join("claude-sessions").join("x");
    fs::create_dir_all(&ablage).unwrap();
    let mut sb = claude_sandbox(
        &u.home,
        &u.projekt,
        Path::new(SH),
        &ablage,
        vec![u.daten.clone()],
    );
    projektion.anwenden(&mut sb);
    let args = sb
        .bwrap_argumente(Path::new(SH), &["-c".into(), skript.into()])
        .expect("bwrap-Argumente");
    let aus = Command::new(BWRAP).args(args).output().expect("bwrap");
    format!(
        "{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    )
}

fn pfade_pruefen(u: &Umgebung) -> String {
    let h = u.home.display();
    let d = u.daten.display();
    format!(
        "for p in {h}/.ssh/id_test {h}/.gnupg/key {h}/.claude.json {h}/.claude/projects/echt/s.jsonl \
         {d}/ledger.sqlite {d}/worktrees; do if [ -e \"$p\" ]; then echo \"SICHTBAR:$p\"; fi; done; \
         echo \"LOGIN=$(cat {h}/.claude/.credentials.json)\"; "
    )
}

#[test]
fn schreiben_landet_in_der_arbeitskopie_und_apply_uebernimmt() {
    let Some(u) = umgebung() else { return };
    let run = RunId::neu().unwrap();
    let mut p =
        Projektion::vorbereiten(&u.daten, Stufe::Schreiben, None, &u.projekt, &run, None).unwrap();
    let aus = in_huelle(
        &u,
        &p,
        &format!(
            "{}echo neu > neu.txt; echo geaendert > a.txt; mkdir -p sub; echo x > sub/b.txt; \
             echo ok > {}/.claude/projects/sitzung.jsonl",
            pfade_pruefen(&u),
            u.home.display()
        ),
    );
    // Geschuetzte Pfade sind unsichtbar; nur der Login ist durchgereicht.
    assert!(!aus.contains("SICHTBAR"), "{aus}");
    assert!(aus.contains("LOGIN=LOGIN"), "{aus}");
    // Das Projekt ist unveraendert, die Aenderungen liegen in der Arbeitskopie.
    assert_eq!(fs::read_to_string(u.projekt.join("a.txt")).unwrap(), "alt");
    assert!(!u.projekt.join("neu.txt").exists());
    assert!(!u.projekt.join("sub").exists());
    let ak = p.arbeitskopie().expect("Arbeitskopie");
    let aenderungen = ak.aenderungen().unwrap();
    let namen: Vec<&str> = aenderungen
        .eintraege
        .iter()
        .map(|e| e.pfad.as_str())
        .collect();
    assert!(namen.contains(&"neu.txt") && namen.contains(&"a.txt") && namen.contains(&"sub/b.txt"));
    // Die Sitzungsablage ist die eigene (nicht der echte ~/.claude/projects).
    assert!(u.daten.join("claude-sessions/x/sitzung.jsonl").exists());
    assert!(!u.home.join(".claude/projects/sitzung.jsonl").exists());

    // Session-ID einer neuen Unterhaltung: Umbenennen, dann findet apply die Arbeitskopie.
    let session = "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7b";
    assert_eq!(p.abschliessen(Some(session)), None);
    drop(p);
    let mut ak = kalnor_arbeitskopie::Arbeitskopie::oeffnen(&u.daten, session, &u.projekt).unwrap();
    let bericht = ak.uebernehmen(false).unwrap();
    assert_eq!((bericht.neu, bericht.geaendert), (2, 1));
    assert_eq!(
        fs::read_to_string(u.projekt.join("a.txt")).unwrap(),
        "geaendert\n"
    );
    assert_eq!(
        fs::read_to_string(u.projekt.join("neu.txt")).unwrap(),
        "neu\n"
    );
}

#[test]
fn lesen_schreibt_nichts_und_sieht_offene_aenderungen() {
    let Some(u) = umgebung() else { return };
    let run = RunId::neu().unwrap();
    // Eine offene Aenderung aus einem Schreiblauf.
    let session = "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7b";
    {
        let mut p =
            Projektion::vorbereiten(&u.daten, Stufe::Schreiben, None, &u.projekt, &run, None)
                .unwrap();
        in_huelle(&u, &p, "echo offen > offen.txt");
        assert_eq!(p.abschliessen(Some(session)), None);
    }
    // read sieht den Stand der Arbeitskopie, kann aber nicht schreiben.
    let p = Projektion::vorbereiten(
        &u.daten,
        Stufe::Lesen,
        Some(session),
        &u.projekt,
        &run,
        None,
    )
    .unwrap();
    let aus = in_huelle(
        &u,
        &p,
        &format!(
            "cat offen.txt; echo x > versuch.txt 2>&1; echo \"schreiben=$?\"; {}",
            pfade_pruefen(&u)
        ),
    );
    assert!(aus.contains("offen"), "{aus}");
    assert!(!aus.contains("schreiben=0"), "{aus}");
    assert!(!aus.contains("SICHTBAR"), "{aus}");
    assert!(!u.projekt.join("versuch.txt").exists());
    let ak = p.arbeitskopie().unwrap();
    assert!(
        ak.aenderungen()
            .unwrap()
            .eintraege
            .iter()
            .all(|e| e.pfad != "versuch.txt")
    );
    // none verhaelt sich wie read.
    let p = Projektion::vorbereiten(&u.daten, Stufe::Kein, Some(session), &u.projekt, &run, None)
        .unwrap();
    let aus = in_huelle(&u, &p, "echo x > v2.txt 2>&1; echo \"schreiben=$?\"");
    assert!(!aus.contains("schreiben=0"), "{aus}");
}

#[test]
fn zweiter_schreiblauf_auf_derselben_arbeitskopie_scheitert_an_der_sperre() {
    let Some(u) = umgebung() else { return };
    let run = RunId::neu().unwrap();
    let session = "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7b";
    let erster = Projektion::vorbereiten(
        &u.daten,
        Stufe::Schreiben,
        Some(session),
        &u.projekt,
        &run,
        None,
    )
    .unwrap();
    let zweiter = Projektion::vorbereiten(
        &u.daten,
        Stufe::Ausfuehren,
        Some(session),
        &u.projekt,
        &run,
        None,
    );
    assert!(zweiter.is_err());
    // Auch ein Leser kommt neben einem Schreiber nicht an die Arbeitskopie.
    assert!(
        Projektion::vorbereiten(
            &u.daten,
            Stufe::Lesen,
            Some(session),
            &u.projekt,
            &run,
            None
        )
        .is_err()
    );
    drop(erster);
    assert!(
        Projektion::vorbereiten(
            &u.daten,
            Stufe::Schreiben,
            Some(session),
            &u.projekt,
            &run,
            None
        )
        .is_ok()
    );
}

#[test]
fn leser_und_schreiber_schliessen_sich_aus_und_apply_braucht_die_exklusive_sperre() {
    let Some(u) = umgebung() else { return };
    let run = RunId::neu().unwrap();
    let session = "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7b";
    {
        let mut p =
            Projektion::vorbereiten(&u.daten, Stufe::Schreiben, None, &u.projekt, &run, None)
                .unwrap();
        in_huelle(&u, &p, "echo offen > offen.txt");
        assert_eq!(p.abschliessen(Some(session)), None);
    }
    // Zwei lesende Laeufe zugleich; ein Schreiber, apply und discard kommen nicht dazwischen.
    let l1 = Projektion::vorbereiten(
        &u.daten,
        Stufe::Lesen,
        Some(session),
        &u.projekt,
        &run,
        None,
    )
    .unwrap();
    let l2 = Projektion::vorbereiten(
        &u.daten,
        Stufe::Lesen,
        Some(session),
        &u.projekt,
        &run,
        None,
    )
    .unwrap();
    assert!(
        Projektion::vorbereiten(
            &u.daten,
            Stufe::Schreiben,
            Some(session),
            &u.projekt,
            &run,
            None
        )
        .is_err()
    );
    let mut ak = kalnor_arbeitskopie::Arbeitskopie::oeffnen(&u.daten, session, &u.projekt).unwrap();
    assert!(ak.uebernehmen(false).is_err(), "apply trotz Leser");
    assert!(ak.verwerfen().is_err(), "discard trotz Leser");
    drop((l1, l2));
    assert!(ak.uebernehmen(false).is_ok());
}

#[test]
fn claude_ablage_kollidiert_nicht_bei_aehnlichen_pfaden_und_codex_ablage_ist_je_unterhaltung() {
    let Some(u) = umgebung() else { return };
    let a = u.projekt.parent().unwrap().join("a-b");
    let b = u.projekt.parent().unwrap().join("a/b");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    let ka = kalnor::huelle::claude_sitzungsablage(&u.daten, &a).unwrap();
    let kb = kalnor::huelle::claude_sitzungsablage(&u.daten, &b).unwrap();
    assert_ne!(ka, kb);
    assert_eq!(
        ka,
        kalnor::huelle::claude_sitzungsablage(&u.daten, &a).unwrap()
    );
    let name = ka.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(name.len(), 64);
    assert!(name.bytes().all(|c| c.is_ascii_hexdigit()));

    // codex: je Unterhaltung ein eigener Ordner, nach dem Lauf unter der Thread-ID.
    let run1 = RunId::neu().unwrap();
    let run2 = RunId::neu().unwrap();
    let mut p1 =
        Projektion::vorbereiten(&u.daten, Stufe::Lesen, None, &u.projekt, &run1, None).unwrap();
    let mut p2 =
        Projektion::vorbereiten(&u.daten, Stufe::Lesen, None, &u.projekt, &run2, None).unwrap();
    let d1 = p1.codex_ablage(&u.daten, None, &run1).unwrap();
    let d2 = p2.codex_ablage(&u.daten, None, &run2).unwrap();
    assert_ne!(d1, d2);
    p1.ablage_anlegen().unwrap();
    p2.ablage_anlegen().unwrap();
    fs::write(d1.join("rollout.jsonl"), "x").unwrap();
    let t1 = "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7b";
    assert_eq!(p1.abschliessen(Some(t1)), None);
    assert!(
        u.daten
            .join("codex-sessions")
            .join(t1)
            .join("rollout.jsonl")
            .exists()
    );
    assert!(!d1.exists());
    // Ohne Session wird die vorlaeufige Ablage entfernt.
    assert_eq!(p2.abschliessen(None), None);
    assert!(!d2.exists());
    // Wiederaufnahme: dieselbe Ablage der Thread-ID, fremde Ablagen sind kein Teil davon.
    let mut p3 =
        Projektion::vorbereiten(&u.daten, Stufe::Lesen, Some(t1), &u.projekt, &run1, None).unwrap();
    assert_eq!(
        p3.codex_ablage(&u.daten, Some(t1), &run1).unwrap(),
        u.daten.join("codex-sessions").join(t1)
    );
    assert!(p3.codex_ablage(&u.daten, Some("../x"), &run1).is_err());
    // Vor `ablage_anlegen` entsteht nichts auf der Platte.
    let run4 = RunId::neu().unwrap();
    let mut p4 =
        Projektion::vorbereiten(&u.daten, Stufe::Lesen, None, &u.projekt, &run4, None).unwrap();
    let d4 = p4.codex_ablage(&u.daten, None, &run4).unwrap();
    assert!(!d4.exists());
}

#[test]
fn datenordner_im_projekt_lesen_mit_arbeitskopie_klare_ablehnung_schreiben_laeuft() {
    let Some(mut u) = umgebung() else { return };
    // Datenordner (und damit die Arbeitskopie) liegt im Projekt.
    u.daten = u.projekt.join("daten");
    fs::create_dir_all(&u.daten).unwrap();
    fs::write(u.daten.join("ledger.sqlite"), "LEDGER").unwrap();
    let run = RunId::neu().unwrap();
    let mut p =
        Projektion::vorbereiten(&u.daten, Stufe::Schreiben, None, &u.projekt, &run, None).unwrap();
    let ablage = u.daten.join("claude-sessions").join("x");
    fs::create_dir_all(&ablage).unwrap();
    let sandbox = |p: &Projektion| {
        let mut sb = claude_sandbox(&u.home, &u.projekt, Path::new(SH), &ablage, vec![]);
        sb.ausblenden = vec![u.daten.clone()];
        p.anwenden(&mut sb);
        sb
    };
    // Schreiben: Overlay laeuft, der Datenordner ist ausgeblendet.
    let args = sandbox(&p)
        .bwrap_argumente(
            Path::new(SH),
            &[
                "-c".into(),
                format!("ls -A {} | wc -l; echo n > neu.txt", u.daten.display()).into(),
            ],
        )
        .expect("bwrap-Argumente");
    let aus = Command::new(BWRAP).args(args).output().expect("bwrap");
    assert_eq!(String::from_utf8_lossy(&aus.stdout).trim(), "0");
    // Lesen mit vorhandener Arbeitskopie: ueberlappende Schichten, klare Meldung.
    let session = "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7b";
    assert_eq!(p.abschliessen(Some(session)), None);
    drop(p);
    let p = Projektion::vorbereiten(
        &u.daten,
        Stufe::Lesen,
        Some(session),
        &u.projekt,
        &run,
        None,
    )
    .unwrap();
    let fehler = sandbox(&p)
        .bwrap_argumente(Path::new(SH), &[])
        .expect_err("Ueberlappung");
    assert!(fehler.to_string().contains("KALNOR_DATA"), "{fehler}");
}
