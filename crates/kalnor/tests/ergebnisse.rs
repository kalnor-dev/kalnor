#![cfg(target_os = "linux")]

//! Tests der Ergebnisse einer Unterhaltung: Kernfunktion mit Fixture-Ledger,
//! Pfadangriffe, ZIP, Codebloecke und die CLI (`files`, `export`, `open`).

mod gemeinsam;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use kalnor::ergebnisse::{self, ErgebnisFehler, ErgebnisListe};
use kalnor_arbeitskopie::Arbeitskopie;
use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protokoll::ereignis::{
    AssistentText, AuftragEingereicht, LaufGestartet, WerkzeugAufruf,
};
use kalnor_protokoll::{
    AenderungenAngewandt, AenderungenVerworfen, DateiEintrag, NeuesEreignis, Payload, RunId, Wert,
};
use serde_json::{Value, json};

const SESSION: &str = "sess_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct Umfeld {
    _tmp: tempfile::TempDir,
    daten: PathBuf,
    projekt: PathBuf,
    ledger: SqliteLedger,
    zaehler: std::cell::Cell<u32>,
}

fn umfeld() -> Umfeld {
    let tmp = tempfile::tempdir().expect("tmp");
    let daten = tmp.path().join("daten");
    let projekt = tmp.path().join("home").join("proj");
    fs::create_dir_all(&daten).expect("daten");
    fs::create_dir_all(&projekt).expect("projekt");
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("ledger");
    Umfeld {
        _tmp: tmp,
        daten,
        projekt,
        ledger,
        zaehler: std::cell::Cell::new(0),
    }
}

impl Umfeld {
    fn ereignis(&self, run: &RunId, payload: Payload) {
        let n = self.zaehler.get() + 1;
        self.zaehler.set(n);
        self.ledger
            .anhaengen(
                run,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: format!("2026-11-12T10:{:02}:{:02}.000Z", n / 60, n % 60),
                    actor_id: "test".to_owned(),
                    payload,
                },
            )
            .expect("anhaengen");
    }

    fn lauf(&self, nr: u32, session: Option<&str>, prompt: &str) -> RunId {
        let run = RunId::parse(&format!("run_{nr:032x}")).expect("RunId");
        self.ledger.anlegen(&run).expect("anlegen");
        self.ereignis(
            &run,
            Payload::RunStarted(LaufGestartet {
                server: None,
                server_kind: None,
                mcp: None,
                mcp_write: None,
                allow_risk: None,
                skills: None,
                reasoning: None,
                backend: "claude".to_owned(),
                session_id: session.map_or(Wert::Unbekannt, |s| Wert::Bekannt(s.to_owned())),
                model: Wert::Unbekannt,
                cwd: Wert::Bekannt(self.projekt.to_string_lossy().into_owned()),
                workcopy_id: None,
                effort: None,
            }),
        );
        self.ereignis(
            &run,
            Payload::TaskSubmitted(AuftragEingereicht {
                prompt: prompt.to_owned(),
                parent_run_id: None,
                access: None,
            }),
        );
        run
    }

    fn werkzeug(&self, run: &RunId, name: &str, eingabe: Value) {
        let id = format!("c{}", self.zaehler.get());
        self.ereignis(
            run,
            Payload::ToolCall(WerkzeugAufruf {
                call_id: id,
                name: name.to_owned(),
                input: eingabe,
            }),
        );
    }

    fn text(&self, run: &RunId, text: &str) {
        self.ereignis(
            run,
            Payload::AssistantText(AssistentText {
                text: text.to_owned(),
                partial: None,
            }),
        );
    }

    fn uebernommen(&self, run: &RunId, dateien: Option<Vec<(&str, &str, u64)>>) {
        self.ereignis(
            run,
            Payload::ChangesApplied(AenderungenAngewandt {
                session_id: SESSION.to_owned(),
                files_new: 0,
                files_changed: 0,
                files_deleted: 0,
                bytes: 0,
                conflicts_overridden: 0,
                entries: dateien.map(eintraege),
                partial: None,
            }),
        );
    }

    fn verworfen(&self, run: &RunId, dateien: Option<Vec<(&str, &str, u64)>>) {
        self.ereignis(
            run,
            Payload::ChangesDiscarded(AenderungenVerworfen {
                session_id: SESSION.to_owned(),
                files: 1,
                entries: dateien.map(eintraege),
            }),
        );
    }

    fn liste(&self, run: &RunId) -> ErgebnisListe {
        ergebnisse::liste(&self.ledger, &self.daten, run, &|c| Ok(PathBuf::from(c))).expect("liste")
    }

    fn datei(&self, run: &RunId, pfad: &str) -> Result<Vec<u8>, ErgebnisFehler> {
        ergebnisse::datei_lesen(
            &self.ledger,
            &self.daten,
            run,
            &|c| Ok(PathBuf::from(c)),
            pfad,
        )
    }
}

fn eintraege(liste: Vec<(&str, &str, u64)>) -> Vec<DateiEintrag> {
    liste
        .into_iter()
        .map(|(path, kind, size)| DateiEintrag {
            path: path.to_owned(),
            kind: kind.to_owned(),
            size,
        })
        .collect()
}

fn finde<'a>(liste: &'a ErgebnisListe, pfad: &str) -> &'a ergebnisse::ErgebnisDatei {
    liste
        .files
        .iter()
        .find(|d| d.path == pfad)
        .unwrap_or_else(|| panic!("{pfad} fehlt in {:?}", liste.files))
}

/// Eine Unterhaltung mit allen Zustaenden; liefert den letzten Lauf.
fn vollstaendige_unterhaltung(u: &Umfeld) -> RunId {
    let p = &u.projekt;
    fs::write(p.join("ok.txt"), "uebernommen\n").unwrap();
    fs::write(p.join("legacy.txt"), "alt\n").unwrap();
    fs::write(p.join("unklar.txt"), "unklar\n").unwrap();
    fs::write(p.join("rest.txt"), "nicht gelistet\n").unwrap();
    fs::create_dir_all(p.join("sub")).unwrap();
    fs::write(p.join("sub").join("b.txt"), "b\n").unwrap();

    let a = u.lauf(1, Some(SESSION), "baue etwas");
    u.werkzeug(&a, "write_file", json!({"path": "ok.txt", "content": "x"}));
    u.werkzeug(
        &a,
        "datei_schreiben",
        json!({"pfad": "sub/b.txt", "inhalt": "b"}),
    );
    u.werkzeug(&a, "write_file", json!({"path": "weg.txt"}));
    u.werkzeug(&a, "write_file", json!({"path": "nein.txt"}));
    u.werkzeug(&a, "write_file", json!({"path": "/etc/passwd"}));
    u.werkzeug(&a, "write_file", json!({"path": "../ausserhalb.txt"}));
    u.uebernommen(
        &a,
        Some(vec![
            ("ok.txt", "new", 12),
            ("weg.txt", "new", 3),
            ("geloescht.txt", "deleted", 0),
        ]),
    );
    u.verworfen(&a, Some(vec![("nein.txt", "new", 3)]));
    // Altbestand: Ereignisse ohne Dateiliste.
    u.werkzeug(&a, "replace_file", json!({"path": "legacy.txt"}));
    u.uebernommen(&a, None);
    // Zweiter Lauf derselben Unterhaltung (claude- und codex-Namen).
    let b = u.lauf(2, Some(SESSION), "weiter");
    u.werkzeug(&b, "Write", json!({"file_path": p.join("unklar.txt")}));
    u.werkzeug(
        &b,
        "file_change",
        json!({"changes": [{"path": p.join("c.txt"), "kind": "add"}, {"path": "d.txt", "kind": "delete"}]}),
    );
    b
}

#[test]
fn liste_zeigt_offen_uebernommen_verworfen_geloescht() {
    let u = umfeld();
    let b = vollstaendige_unterhaltung(&u);
    // Arbeitskopie mit zwei offenen Dateien (eine neu, eine geaendert).
    let ak = Arbeitskopie::anlegen(&u.daten, SESSION, &u.projekt).expect("Arbeitskopie");
    fs::write(ak.oben().join("offen.txt"), "offen\n").unwrap();
    fs::create_dir_all(ak.oben().join("neu")).unwrap();
    fs::write(ak.oben().join("neu").join("tief.txt"), "tief\n").unwrap();
    fs::write(ak.oben().join("rest.txt"), "geaendert\n").unwrap();

    // Aus dem frueheren Lauf gefragt: dieselbe Unterhaltung, dieselbe Liste.
    let a = RunId::parse(&format!("run_{:032x}", 1)).unwrap();
    let liste = u.liste(&a);
    let liste_b = u.liste(&b);
    assert_eq!(liste.files, liste_b.files);
    assert!(liste.working_copy);
    assert_eq!(liste.base, u.projekt.to_string_lossy());

    let ok = finde(&liste, "ok.txt");
    assert_eq!((ok.state.as_str(), ok.kind.as_str()), ("applied", "new"));
    assert!(ok.in_project && ok.downloadable);
    assert_eq!(ok.abs_path, u.projekt.join("ok.txt").to_string_lossy());

    let weg = finde(&liste, "weg.txt");
    assert_eq!(weg.state, "applied");
    assert!(
        !weg.in_project && !weg.downloadable,
        "uebernommen, aber nicht mehr da"
    );

    let nein = finde(&liste, "nein.txt");
    assert_eq!(nein.state, "discarded");
    assert!(!nein.downloadable);

    let geloescht = finde(&liste, "geloescht.txt");
    assert_eq!((geloescht.kind.as_str(), geloescht.size), ("deleted", 0));
    assert!(!geloescht.downloadable);

    // Altbestand ohne Dateiliste: davor beruehrte Dateien gelten als uebernommen.
    assert_eq!(finde(&liste, "legacy.txt").state, "applied");
    assert_eq!(finde(&liste, "sub/b.txt").state, "applied");

    // Nur ein Werkzeugaufruf, kein Ereignis dazu: unklar, aber im Projektordner.
    let unklar = finde(&liste, "unklar.txt");
    assert_eq!(unklar.state, "unknown");
    assert!(unklar.in_project && unklar.downloadable);
    // codex file_change: neu angelegt, aber nie uebernommen und nicht im Ordner.
    let c = finde(&liste, "c.txt");
    assert_eq!((c.kind.as_str(), c.state.as_str()), ("new", "unknown"));
    assert!(!c.downloadable);
    assert_eq!(finde(&liste, "d.txt").kind, "deleted");

    // Offene Dateien der Arbeitskopie gehen vor allem anderen.
    for pfad in ["offen.txt", "neu/tief.txt", "rest.txt"] {
        let d = finde(&liste, pfad);
        assert_eq!(d.state, "open", "{pfad}");
        assert!(d.downloadable, "{pfad}");
        assert_eq!(d.source, "working_copy");
    }
    assert_eq!(finde(&liste, "offen.txt").kind, "new");
    assert!(!finde(&liste, "offen.txt").in_project);
    assert_eq!(finde(&liste, "rest.txt").kind, "changed");
    assert!(finde(&liste, "rest.txt").in_project);
    assert_eq!(liste.open, 3);

    // Pfade ausserhalb des Projektordners tauchen nie auf.
    assert!(liste.files.iter().all(|d| !d.path.contains("passwd")));
    assert!(liste.files.iter().all(|d| !d.path.contains("..")));
}

#[test]
fn offene_datei_wird_aus_der_arbeitskopie_gelesen() {
    let u = umfeld();
    let a = u.lauf(1, Some(SESSION), "x");
    fs::write(u.projekt.join("rest.txt"), "im Ordner\n").unwrap();
    let ak = Arbeitskopie::anlegen(&u.daten, SESSION, &u.projekt).unwrap();
    fs::write(ak.oben().join("rest.txt"), "in der Arbeitskopie\n").unwrap();
    assert_eq!(u.datei(&a, "rest.txt").unwrap(), b"in der Arbeitskopie\n");
    // Nach dem Verwerfen ist sie weder offen noch lesbar.
    ak.verwerfen().unwrap();
    assert!(matches!(
        u.datei(&a, "rest.txt"),
        Err(ErgebnisFehler::NichtGefunden)
    ));
}

#[test]
fn datei_lesen_weist_pfadangriffe_ab() {
    let u = umfeld();
    let a = vollstaendige_unterhaltung(&u);
    assert_eq!(u.datei(&a, "ok.txt").unwrap(), b"uebernommen\n");
    assert_eq!(u.datei(&a, "sub/b.txt").unwrap(), b"b\n");

    // Aussenwelt: Datei neben dem Projekt, Symlinks hinaus, absolute Pfade.
    let aussen = u.projekt.parent().unwrap().join("geheim.txt");
    fs::write(&aussen, "geheim\n").unwrap();
    symlink(&aussen, u.projekt.join("link.txt")).unwrap();
    let aussen_ordner = u.projekt.parent().unwrap().join("aussen");
    fs::create_dir_all(&aussen_ordner).unwrap();
    fs::write(aussen_ordner.join("s.txt"), "s\n").unwrap();
    symlink(&aussen_ordner, u.projekt.join("ld")).unwrap();
    u.werkzeug(&a, "write_file", json!({"path": "link.txt"}));
    u.werkzeug(&a, "write_file", json!({"path": "ld/s.txt"}));
    // Auch eine ausdrueckliche Uebernahme-Liste hilft einem Symlink nicht.
    u.uebernommen(
        &a,
        Some(vec![("link.txt", "new", 7), ("ld/s.txt", "new", 2)]),
    );
    let liste = u.liste(&a);
    for pfad in ["link.txt", "ld/s.txt"] {
        assert!(!finde(&liste, pfad).downloadable, "{pfad}");
        assert!(
            matches!(u.datei(&a, pfad), Err(ErgebnisFehler::NichtGefunden)),
            "{pfad}"
        );
    }
    for pfad in [
        "../geheim.txt",
        "sub/../../geheim.txt",
        aussen.to_str().unwrap(),
        "/etc/passwd",
        "rest.txt", // liegt im Ordner, ist aber kein Ergebnis
        ".git/config",
        "",
        "nein.txt", // verworfen
    ] {
        assert!(
            matches!(u.datei(&a, pfad), Err(ErgebnisFehler::NichtGefunden)),
            "{pfad:?} darf nicht lesbar sein"
        );
    }
}

#[test]
fn groessengrenzen_fuer_datei_und_zip() {
    let u = umfeld();
    let a = u.lauf(1, Some(SESSION), "x");
    let gross = fs::File::create(u.projekt.join("gross.bin")).unwrap();
    gross.set_len(ergebnisse::MAX_DATEI + 1).unwrap();
    u.werkzeug(&a, "write_file", json!({"path": "gross.bin"}));
    assert!(matches!(
        u.datei(&a, "gross.bin"),
        Err(ErgebnisFehler::ZuGross(_))
    ));
    // Genau an der Grenze geht es noch (Sparse-Datei, nur Nullen).
    let grenze = fs::File::create(u.projekt.join("grenze.bin")).unwrap();
    grenze.set_len(ergebnisse::MAX_DATEI).unwrap();
    u.werkzeug(&a, "write_file", json!({"path": "grenze.bin"}));
    assert_eq!(
        u.datei(&a, "grenze.bin").unwrap().len() as u64,
        ergebnisse::MAX_DATEI
    );

    // ZIP: zusammen ueber 200 MiB wird abgelehnt, bevor etwas gelesen wird.
    let u2 = umfeld();
    let b = u2.lauf(1, Some(SESSION), "x");
    for i in 0..5 {
        let name = format!("g{i}.bin");
        fs::File::create(u2.projekt.join(&name))
            .unwrap()
            .set_len(ergebnisse::MAX_DATEI)
            .unwrap();
        u2.werkzeug(&b, "write_file", json!({"path": name}));
    }
    let zip = ergebnisse::zip_bauen(&u2.ledger, &u2.daten, &b, &|c| Ok(PathBuf::from(c)));
    assert!(matches!(zip, Err(ErgebnisFehler::ZuGross(_))));
}

#[test]
fn zip_enthaelt_genau_die_lesbaren_dateien() {
    let u = umfeld();
    let a = vollstaendige_unterhaltung(&u);
    let ak = Arbeitskopie::anlegen(&u.daten, SESSION, &u.projekt).unwrap();
    fs::create_dir_all(ak.oben().join("neu")).unwrap();
    fs::write(ak.oben().join("neu").join("tief.txt"), "tief\n").unwrap();
    let zip = ergebnisse::zip_bauen(&u.ledger, &u.daten, &a, &|c| Ok(PathBuf::from(c))).unwrap();
    let mut eintraege = ergebnisse::zip_eintraege(&zip);
    eintraege.sort();
    let namen: Vec<&str> = eintraege.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        namen,
        vec![
            "legacy.txt",
            "neu/tief.txt",
            "ok.txt",
            "sub/b.txt",
            "unklar.txt"
        ],
        "weg/verworfen/geloescht/ungelistet gehoeren nicht hinein"
    );
    let inhalt = |n: &str| {
        eintraege
            .iter()
            .find(|(name, _)| name == n)
            .unwrap()
            .1
            .clone()
    };
    assert_eq!(inhalt("ok.txt"), b"uebernommen\n");
    assert_eq!(inhalt("neu/tief.txt"), b"tief\n");
    // Ohne lesbare Datei gibt es kein ZIP.
    let leer = umfeld();
    let r = leer.lauf(1, Some(SESSION), "x");
    assert!(matches!(
        ergebnisse::zip_bauen(&leer.ledger, &leer.daten, &r, &|c| Ok(PathBuf::from(c))),
        Err(ErgebnisFehler::NichtGefunden)
    ));
}

#[test]
fn unbekannter_lauf_und_fehlendes_cwd() {
    let u = umfeld();
    let fremd = RunId::parse(&format!("run_{:032x}", 99)).unwrap();
    assert!(matches!(
        ergebnisse::liste(&u.ledger, &u.daten, &fremd, &|c| Ok(PathBuf::from(c))),
        Err(ErgebnisFehler::Unbekannt)
    ));
    let a = u.lauf(1, None, "x");
    let r = ergebnisse::liste(&u.ledger, &u.daten, &a, &|_| Err("nein".to_owned()));
    assert!(matches!(r, Err(ErgebnisFehler::Ungueltig(_))));
    // Ohne Session: keine Arbeitskopie, leere Liste.
    assert!(u.liste(&a).files.is_empty());
}

#[test]
fn antwort_und_codebloecke() {
    let u = umfeld();
    let a = u.lauf(1, None, "x");
    u.text(
        &a,
        "Hier die Datei `rechner.html`:\n```html\n<!doctype html>\n<p>Hallo</p>\n```\nUnd ein Skript:\n```python\nprint(1)\n```\n",
    );
    u.text(
        &a,
        "Ohne Namen:\n```html\n<b>x</b>\n```\n```js:app.js\nlet a = 1;\n```\n```rust src/main.rs\nfn main() {}\n```\n```\nimport a.b\n```\nNochmal `rechner.html`:\n```html\n<i>2</i>\n```",
    );
    let md = ergebnisse::antwort_markdown(&u.ledger, &a).unwrap();
    assert!(md.starts_with("Hier die Datei"));
    assert!(md.contains("Nochmal `rechner.html`"));
    assert!(md.ends_with('\n'));

    let bloecke = ergebnisse::code_bloecke(&u.ledger, &a).unwrap();
    let namen: Vec<(&str, &str)> = bloecke
        .iter()
        .map(|b| (b.name.as_str(), b.lang.as_str()))
        .collect();
    assert_eq!(
        namen,
        vec![
            ("rechner.html", "html"),
            ("block-2.py", "python"),
            ("index.html", "html"),
            ("app.js", "js"),
            ("main.rs", "rust"),
            ("block-6.txt", ""),
            ("rechner-2.html", "html"),
        ]
    );
    assert_eq!(bloecke[0].inhalt, "<!doctype html>\n<p>Hallo</p>");
    // Keine Infozeile: die erste Zeile gehoert zum Code.
    assert_eq!(bloecke[5].inhalt, "import a.b");
    // seq/index adressieren den Block je Ereignis.
    assert_eq!((bloecke[1].seq, bloecke[1].index), (bloecke[0].seq, 1));
    assert_eq!(bloecke[2].index, 0);

    // Lauf ohne Antwort.
    let b = u.lauf(2, None, "x");
    assert!(matches!(
        ergebnisse::antwort_markdown(&u.ledger, &b),
        Err(ErgebnisFehler::NichtGefunden)
    ));
}

#[test]
fn beruehrte_dateien_zaehlt_ohne_dateizugriff() {
    let u = umfeld();
    let a = vollstaendige_unterhaltung(&u);
    let ereignisse = u
        .ledger
        .ereignisse(&RunId::parse(&format!("run_{:032x}", 1)).unwrap())
        .unwrap();
    // ok, sub/b, weg, nein (Werkzeug) + geloescht (Ereignisliste) + legacy
    let n = ergebnisse::beruehrte_dateien(&ereignisse, &u.projekt);
    assert_eq!(n, 6);
    let _ = a;
}

// ---------- CLI ----------

fn kalnor(daten: &Path) -> Command {
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl.env("KALNOR_DATA", daten);
    befehl
}

fn fremd_xdg_open(ordner: &Path) -> (PathBuf, PathBuf) {
    let bin = ordner.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let marke = ordner.join("marke.txt");
    let skript = bin.join("xdg-open");
    fs::write(
        &skript,
        // Erst in eine Nebendatei schreiben, dann umbenennen: die Marke ist nie leer sichtbar.
        format!(
            "#!/bin/sh\nprintf '%s' \"$1\" > '{m}.neu' && mv '{m}.neu' '{m}'\n",
            m = marke.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&skript, fs::Permissions::from_mode(0o755)).unwrap();
    (bin, marke)
}

#[test]
fn cli_files_export_und_open() {
    let u = umfeld();
    let a = vollstaendige_unterhaltung(&u);
    u.text(&a, "Datei `x.html`:\n```html\n<p>x</p>\n```\n");
    let ak = Arbeitskopie::anlegen(&u.daten, SESSION, &u.projekt).unwrap();
    fs::write(ak.oben().join("offen.txt"), "offen\n").unwrap();
    let id = a.as_str();

    // files --json: dieselbe Form wie die Web-Route.
    let aus = kalnor(&u.daten)
        .args(["files", id, "--json"])
        .output()
        .unwrap();
    assert!(
        aus.status.success(),
        "{}",
        String::from_utf8_lossy(&aus.stderr)
    );
    let wert: Value = serde_json::from_slice(&aus.stdout).unwrap();
    assert_eq!(wert["working_copy"], json!(true));
    assert_eq!(wert["open"], json!(1));
    let datei = |p: &str| {
        wert["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["path"] == p)
            .cloned()
            .unwrap()
    };
    assert_eq!(datei("offen.txt")["state"], json!("open"));
    assert_eq!(datei("ok.txt")["state"], json!("applied"));
    assert_eq!(datei("nein.txt")["state"], json!("discarded"));

    // files (Text) nennt Zustand, absoluten Pfad und den Hinweis auf apply.
    let aus = kalnor(&u.daten).args(["files", id]).output().unwrap();
    let text = String::from_utf8_lossy(&aus.stdout);
    assert!(text.contains("offen (Arbeitskopie)"), "{text}");
    assert!(
        text.contains(&u.projekt.join("ok.txt").to_string_lossy().into_owned()),
        "{text}"
    );
    assert!(text.contains("kalnor apply"), "{text}");

    // export: ZIP, Antwort und Codebloecke.
    let aus_dir = u.projekt.parent().unwrap().join("out");
    fs::create_dir_all(&aus_dir).unwrap();
    let zip = aus_dir.join("e.zip");
    let md = aus_dir.join("a.md");
    let code = aus_dir.join("code");
    let aus = kalnor(&u.daten)
        .args(["export", id, "--zip"])
        .arg(&zip)
        .arg("--answer")
        .arg(&md)
        .arg("--code-blocks")
        .arg(&code)
        .output()
        .unwrap();
    assert!(
        aus.status.success(),
        "{}",
        String::from_utf8_lossy(&aus.stderr)
    );
    let eintraege = ergebnisse::zip_eintraege(&fs::read(&zip).unwrap());
    assert!(
        eintraege
            .iter()
            .any(|(n, d)| n == "offen.txt" && d == b"offen\n")
    );
    assert!(eintraege.iter().any(|(n, _)| n == "ok.txt"));
    assert!(!eintraege.iter().any(|(n, _)| n == "nein.txt"));
    assert!(fs::read_to_string(&md).unwrap().contains("Datei `x.html`"));
    assert_eq!(fs::read_to_string(code.join("x.html")).unwrap(), "<p>x</p>");

    // export --file: eine einzelne Ergebnisdatei; fremde Pfade bleiben draussen.
    let einzel = aus_dir.join("ok-kopie.txt");
    let aus = kalnor(&u.daten)
        .args(["export", id, "--file", "ok.txt", "--to"])
        .arg(&einzel)
        .output()
        .unwrap();
    assert!(
        aus.status.success(),
        "{}",
        String::from_utf8_lossy(&aus.stderr)
    );
    assert_eq!(fs::read(&einzel).unwrap(), b"uebernommen\n");
    let verboten = aus_dir.join("verboten.txt");
    let aus = kalnor(&u.daten)
        .args(["export", id, "--file", "../geheim.txt", "--to"])
        .arg(&verboten)
        .output()
        .unwrap();
    assert_eq!(aus.status.code(), Some(2));
    assert!(!verboten.exists());

    // export ohne Ziel ist ein Bedienfehler (Exitcode 2).
    let aus = kalnor(&u.daten).args(["export", id]).output().unwrap();
    assert_eq!(aus.status.code(), Some(2));
    // Unbekannter Lauf und ungueltige ID.
    let aus = kalnor(&u.daten)
        .args(["files", "run_zzzz"])
        .output()
        .unwrap();
    assert_eq!(aus.status.code(), Some(2));
    let fremd = format!("run_{:032x}", 77);
    let aus = kalnor(&u.daten).args(["files", &fremd]).output().unwrap();
    assert_eq!(aus.status.code(), Some(2));

    // open: startet xdg-open mit dem absoluten Projektordner (ohne Shell).
    let (bin, marke) = fremd_xdg_open(u.projekt.parent().unwrap());
    let pfad = format!("{}:/usr/bin:/bin", bin.display());
    let aus = kalnor(&u.daten)
        .env("PATH", pfad)
        .args(["open", id])
        .output()
        .unwrap();
    assert!(
        aus.status.success(),
        "{}",
        String::from_utf8_lossy(&aus.stderr)
    );
    let ende = Instant::now() + Duration::from_secs(10);
    while !marke.exists() && Instant::now() < ende {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        fs::read_to_string(&marke).unwrap(),
        fs::canonicalize(&u.projekt).unwrap().to_string_lossy()
    );
}

#[test]
fn ordner_oeffnen_verlangt_absoluten_echten_ordner() {
    assert!(matches!(
        ergebnisse::ordner_oeffnen(Path::new("relativ")),
        Err(ErgebnisFehler::Ungueltig(_))
    ));
    assert!(matches!(
        ergebnisse::ordner_oeffnen(Path::new("/gibt/es/nicht")),
        Err(ErgebnisFehler::Ungueltig(_))
    ));
    assert!(matches!(
        ergebnisse::ordner_oeffnen(Path::new("/etc/hostname")),
        Err(ErgebnisFehler::Ungueltig(_))
    ));
}

#[test]
fn changes_applied_dateiliste_ist_schema_gueltig_und_altbestand_lesbar() {
    // Mit Liste: der Ledger nimmt das Ereignis an (Schema), `kind` ausserhalb des Satzes nicht.
    let u = umfeld();
    let a = u.lauf(1, Some(SESSION), "x");
    u.uebernommen(&a, Some(vec![("a.txt", "new", 1)]));
    let ereignisse = u.ledger.ereignisse(&a).unwrap();
    let Payload::ChangesApplied(p) = &ereignisse.last().unwrap().payload else {
        panic!("changes_applied erwartet");
    };
    assert_eq!(p.entries.as_ref().unwrap()[0].path, "a.txt");
    // Altbestand ohne `entries` bleibt lesbar und wird ohne das Feld geschrieben.
    u.uebernommen(&a, None);
    let ereignisse = u.ledger.ereignisse(&a).unwrap();
    let Payload::ChangesApplied(p) = &ereignisse.last().unwrap().payload else {
        panic!("changes_applied erwartet");
    };
    assert!(p.entries.is_none());
    assert!(
        !serde_json::to_string(&ereignisse.last().unwrap().payload)
            .unwrap()
            .contains("entries")
    );
}

// ---------- Haertung (Review-Befunde) ----------

#[test]
fn hardlink_im_projektordner_wird_nicht_ausgeliefert() {
    let u = umfeld();
    let a = u.lauf(1, Some(SESSION), "x");
    let fremd = u.projekt.parent().unwrap().join("fremd.txt");
    fs::write(&fremd, "fremd\n").unwrap();
    fs::hard_link(&fremd, u.projekt.join("hl.txt")).unwrap();
    fs::write(u.projekt.join("normal.txt"), "ok\n").unwrap();
    u.werkzeug(&a, "write_file", json!({"path": "hl.txt"}));
    u.werkzeug(&a, "write_file", json!({"path": "normal.txt"}));
    let liste = u.liste(&a);
    assert!(!finde(&liste, "hl.txt").downloadable);
    assert!(!finde(&liste, "hl.txt").in_project);
    assert!(matches!(
        u.datei(&a, "hl.txt"),
        Err(ErgebnisFehler::NichtGefunden)
    ));
    assert_eq!(u.datei(&a, "normal.txt").unwrap(), b"ok\n");
    let zip = ergebnisse::zip_bauen(&u.ledger, &u.daten, &a, &|c| Ok(PathBuf::from(c))).unwrap();
    let namen: Vec<String> = ergebnisse::zip_eintraege(&zip)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert_eq!(namen, vec!["normal.txt"]);
    // Auch in der Arbeitskopie (oben) zaehlt ein Hardlink nicht.
    let ak = Arbeitskopie::anlegen(&u.daten, SESSION, &u.projekt).unwrap();
    fs::hard_link(&fremd, ak.oben().join("hl2.txt")).unwrap();
    assert!(ak.datei_groesse(Path::new("hl2.txt")).unwrap().is_none());
}

#[test]
fn projektwurzel_mit_symlink_wird_abgelehnt() {
    let u = umfeld();
    fs::write(u.projekt.join("ok.txt"), "ok\n").unwrap();
    let link = u.projekt.parent().unwrap().join("proj-link");
    symlink(&u.projekt, &link).unwrap();
    let lies = |w: &Path| kalnor_arbeitskopie::ordner_lies_datei(w, Path::new("ok.txt"), 100);
    assert!(lies(&u.projekt).is_ok());
    assert!(lies(&link).is_err(), "Symlink als Wurzel");
    // Symlink mitten im Pfad.
    let tief = link.join("..").join("proj");
    assert!(lies(&tief).is_err());
    let mitte = u.projekt.parent().unwrap().join("proj-link").join("");
    assert!(lies(&mitte).is_err());
    assert!(kalnor_arbeitskopie::ordner_datei_groesse(&link, Path::new("ok.txt")).is_err());
    assert!(kalnor_arbeitskopie::ordner_liste_html(&link, 2, 5).is_err());
}

#[test]
fn zip_namen_werden_geprueft() {
    for ok in ["a.txt", "a/b.txt", "ä.txt", "a b/c.txt"] {
        assert!(ergebnisse::zip_name_gueltig(ok), "{ok}");
    }
    for schlecht in [
        "",
        "/abs.txt",
        "a\\b.txt",
        "C:evil.txt",
        "c:/x",
        "a/../b",
        "../b",
        "a//b",
        "./a",
        "a/./b",
        "a\nb.txt",
        "a\u{7}b",
        "a/",
    ] {
        assert!(!ergebnisse::zip_name_gueltig(schlecht), "{schlecht:?}");
    }
    // Eine Datei mit Backslash im Namen liegt im Ordner, kommt aber nie ins ZIP.
    let u = umfeld();
    let a = u.lauf(1, Some(SESSION), "x");
    fs::write(u.projekt.join("a\\b.txt"), "x").unwrap();
    fs::write(u.projekt.join("gut.txt"), "g").unwrap();
    u.werkzeug(&a, "write_file", json!({"path": "a\\b.txt"}));
    u.werkzeug(&a, "write_file", json!({"path": "gut.txt"}));
    u.uebernommen(
        &a,
        Some(vec![("C:evil.txt", "new", 1), ("x/../y.txt", "new", 1)]),
    );
    let liste = u.liste(&a);
    assert!(!finde(&liste, "a\\b.txt").downloadable);
    assert!(!finde(&liste, "C:evil.txt").downloadable);
    assert!(!finde(&liste, "x/../y.txt").downloadable);
    let zip = ergebnisse::zip_bauen(&u.ledger, &u.daten, &a, &|c| Ok(PathBuf::from(c))).unwrap();
    let namen: Vec<String> = ergebnisse::zip_eintraege(&zip)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert_eq!(namen, vec!["gut.txt"]);
}

#[test]
fn antwort_und_bloecke_haben_gesamtgrenzen() {
    let u = umfeld();
    let a = u.lauf(1, None, "x");
    let viele: String = (0..=ergebnisse::MAX_BLOECKE)
        .map(|i| format!("```\n{i}\n```\n"))
        .collect();
    u.text(&a, &viele);
    assert!(matches!(
        ergebnisse::code_bloecke(&u.ledger, &a),
        Err(ErgebnisFehler::ZuGross(_))
    ));
    // Genau an der Grenze geht es noch.
    let u2 = umfeld();
    let b = u2.lauf(1, None, "x");
    let genau: String = (0..ergebnisse::MAX_BLOECKE)
        .map(|i| format!("```\n{i}\n```\n"))
        .collect();
    u2.text(&b, &genau);
    assert_eq!(
        ergebnisse::code_bloecke(&u2.ledger, &b).unwrap().len(),
        ergebnisse::MAX_BLOECKE
    );
    // Antworttext ueber 8 MiB.
    let u3 = umfeld();
    let c = u3.lauf(1, None, "x");
    let block = "x".repeat(ergebnisse::MAX_ANTWORT / 2 + 1);
    u3.text(&c, &block);
    u3.text(&c, &block);
    assert!(matches!(
        ergebnisse::antwort_markdown(&u3.ledger, &c),
        Err(ErgebnisFehler::ZuGross(_))
    ));
    assert!(matches!(
        ergebnisse::code_bloecke(&u3.ledger, &c),
        Err(ErgebnisFehler::ZuGross(_))
    ));
}
