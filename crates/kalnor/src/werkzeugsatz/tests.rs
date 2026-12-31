//! Unit-Tests fuer Werkzeugsatz, MCP-Sitzungen, Trifecta und Lazy-Aktivierung.

#[test]
fn leere_skill_liste_heisst_keine() {
    assert!(matches!(
        super::SkillAuswahl::parsen(Some(",")),
        super::SkillAuswahl::Keine
    ));
    assert!(matches!(
        super::SkillAuswahl::parsen(Some(" , ")),
        super::SkillAuswahl::Keine
    ));
}

use super::*;
use std::os::unix::fs::symlink;

fn e(p: bool, u: bool, s: bool) -> Einstufung {
    Einstufung::bekannt(p, u, s)
}

const LOKAL: Vertraulichkeitsklasse = Vertraulichkeitsklasse::LocalOnly;
const EXTERN: Vertraulichkeitsklasse = Vertraulichkeitsklasse::ApiExtern;

fn text(r: Result<(), Fehler>) -> String {
    r.unwrap_err().to_string()
}

#[test]
fn zwei_von_drei_sind_erlaubt() {
    let server = [("a", e(true, true, false)), ("b", e(false, false, false))];
    assert!(trifecta_pruefen(LOKAL, &server, false, false).is_ok());
    let server = [("a", e(true, false, true))];
    assert!(trifecta_pruefen(LOKAL, &server, false, false).is_ok());
}

#[test]
fn drei_verteilt_auf_mehrere_server_wird_abgelehnt() {
    let server = [
        ("mail", e(true, false, false)),
        ("web", e(false, true, true)),
    ];
    let t = text(trifecta_pruefen(LOKAL, &server, false, false));
    assert!(
        t.contains("Trifecta") && t.contains("mail") && t.contains("web"),
        "{t}"
    );
    // Auch mit --mcp-allow-risk bleibt die Regel fuer eingestufte Server.
    assert!(trifecta_pruefen(LOKAL, &server, false, true).is_err());
}

#[test]
fn netz_des_laufs_zaehlt_mit() {
    let privat = [("mail", e(true, false, false))];
    assert!(trifecta_pruefen(LOKAL, &privat, false, false).is_ok());
    let t = text(trifecta_pruefen(LOKAL, &privat, true, false));
    assert!(t.contains("run network"), "{t}");
    // Ohne privaten Server ist ein Netz allein harmlos.
    let nichts = [("doku", e(false, false, false))];
    assert!(trifecta_pruefen(LOKAL, &nichts, true, false).is_ok());
}

#[test]
fn fehlende_einstufung_braucht_ausdrueckliche_bestaetigung() {
    let server = [("neu", Einstufung::unbekannt())];
    let t = text(trifecta_pruefen(LOKAL, &server, false, false));
    assert!(t.contains("--mcp-allow-risk") && t.contains("neu"), "{t}");
    assert!(trifecta_pruefen(LOKAL, &server, false, true).is_ok());
}

#[test]
fn klasse_external_bekommt_keinen_privaten_server() {
    let privat = [("mail", e(true, false, false))];
    let t = text(trifecta_pruefen(EXTERN, &privat, false, false));
    assert!(t.contains("mail") && t.contains("external"), "{t}");
    let ok = [("doku", e(false, true, true))];
    assert!(trifecta_pruefen(EXTERN, &ok, false, false).is_ok());
    // Ein nicht eingestufter Server gilt als privat: auch mit Bestaetigung abgelehnt.
    let neu = [("neu", Einstufung::unbekannt())];
    assert!(trifecta_pruefen(EXTERN, &neu, false, true).is_err());
}

#[test]
fn werkzeugnamen_nur_gueltige_zeichen() {
    assert_eq!(
        modell_name("fake", "lesen", false).as_deref(),
        Some("mcp__fake__lesen")
    );
    assert!(modell_name("fake", "a.b", false).is_none());
    assert!(modell_name("fake", &"x".repeat(80), false).is_none());
}

#[test]
fn gateway_namen_ohne_praefix_und_mit_grenze() {
    assert_eq!(
        modell_name("gridcraft", "evaluate_formula", true).as_deref(),
        Some("gridcraft__evaluate_formula")
    );
    // 50 Zeichen passen, 51 nicht (mcp__kalnor__ ergibt 64).
    assert!(modell_name("s", &"x".repeat(47), true).is_some());
    assert!(modell_name("s", &"x".repeat(48), true).is_none());
}

fn nie(_: &str, _: &str, _: bool) -> Result<Bild, String> {
    Err("Bild nicht an test uebergeben".to_owned())
}

fn leerer_satz(klasse: Vertraulichkeitsklasse, gateway: bool) -> Werkzeugsatz {
    let satz = Werkzeugsatz {
        anker: Vec::new(),
        katalog: None,
        server: Vec::new(),
        schreiben: BTreeSet::new(),
        skills: Vec::new(),
        skill_wurzeln: Vec::new(),
        wissen: None,
        programm: PathBuf::new(),
        skill_pfade_zeigen: false,
        recherche: false,
        abbruch_handle: AbbruchHandle::neu(),
        initialize_frist: INITIALIZE_FRIST,
        aufruf_frist: AUFRUF_FRIST,
        gateway: false,
        klasse,
        desktop: None,
        bilder_durchreichen: false,
        bild_ziel: "dieses Backend".to_owned(),
        bild_zaehler: AtomicU32::new(0),
        taint_privat: AtomicBool::new(false),
        taint_fremd: AtomicBool::new(false),
        lazy_schwelle: LAZY_MCP_SCHWELLE,
        elicitation_kontext: None,
        zustand: Mutex::new(Zustand::default()),
    };
    if gateway { satz.fuer_gateway() } else { satz }
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

fn b64(daten: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(daten)
}

fn bildergebnis(satz: &Werkzeugsatz, mime: &str, daten: &str) -> (WerkzeugErgebnis, Vec<Bild>) {
    mcp_ergebnis(
        &json!({"content":[{"type":"text","text":"a"},{"type":"image","mimeType":mime,"data":daten}]}),
        &mut |m, d, f| satz.bild_annehmen(m, d, f),
    )
}

#[test]
fn mcp_ergebnis_text_fehler_und_grenze() {
    let (r, bilder) = mcp_ergebnis(
        &json!({"content":[{"type":"text","text":"a"},{"type":"image","mimeType":"image/png","data":"x"}]}),
        &mut nie,
    );
    assert_eq!(
        r.inhalt,
        "a\n[image (image/png) not shown: Bild nicht an test uebergeben]"
    );
    assert!(bilder.is_empty());
    let (r, _) = mcp_ergebnis(
        &json!({"isError":true,"content":[{"type":"text","text":"kaputt"}]}),
        &mut nie,
    );
    assert_eq!(r.fehler.as_deref(), Some("kaputt"));
    let gross = "x".repeat(DATEI_GRENZE + 10);
    let (r, _) = mcp_ergebnis(&json!({"content":[{"type":"text","text":gross}]}), &mut nie);
    assert!(r.inhalt.len() < DATEI_GRENZE + 100 && r.inhalt.ends_with("truncated to 256 KiB]"));
}

#[test]
fn gateway_reicht_ein_gueltiges_bild_durch() {
    let satz = leerer_satz(Vertraulichkeitsklasse::AboCli, true);
    let (r, bilder) = bildergebnis(&satz, "image/png", &b64(PNG));
    assert_eq!(bilder.len(), 1);
    assert_eq!((bilder[0].nr, bilder[0].mime), (1, "image/png"));
    assert_eq!(bilder[0].daten, PNG);
    assert!(r.inhalt.contains("Image 1 (image/png"), "{}", r.inhalt);
    assert!(!r.inhalt.contains(&b64(PNG)), "kein base64 im Text");
    let (_, bilder) = bildergebnis(&satz, "image/png", &b64(PNG));
    assert_eq!(bilder[0].nr, 2, "Nummern zaehlen je Lauf weiter");
}

#[test]
fn klasse_external_und_provider_pfad_bekommen_platzhalter() {
    let extern_gateway = leerer_satz(EXTERN, true);
    let (r, bilder) = bildergebnis(&extern_gateway, "image/png", &b64(PNG));
    assert!(bilder.is_empty());
    assert!(
        r.inhalt.contains("Image not passed to external"),
        "{}",
        r.inhalt
    );
    let provider = leerer_satz(LOKAL, false).mit_backend("local");
    let (r, bilder) = bildergebnis(&provider, "image/png", &b64(PNG));
    assert!(bilder.is_empty());
    assert!(
        r.inhalt.contains("Image not passed to local"),
        "{}",
        r.inhalt
    );
}

#[test]
fn grenzen_typ_inhalt_groesse_und_anzahl() {
    let satz = leerer_satz(Vertraulichkeitsklasse::AboCli, true);
    let grund = |mime: &str, daten: &str| {
        let (r, bilder) = bildergebnis(&satz, mime, daten);
        assert!(bilder.is_empty(), "{mime}");
        r.inhalt
    };
    assert!(grund("image/gif", &b64(b"GIF89a")).contains("Media type not allowed"));
    assert!(grund("image/svg+xml", &b64(b"<svg/>")).contains("Media type not allowed"));
    assert!(grund("image/png", "%%%").contains("not valid base64"));
    assert!(grund("image/png", &b64(b"<html>")).contains("does not match media type"));
    assert!(grund("image/jpeg", &b64(PNG)).contains("does not match media type"));
    // Genau 5 MiB geht, ein Byte mehr nicht.
    let mut gross = PNG.to_vec();
    gross.resize(BILD_MAX_BYTES, 0);
    let (_, bilder) = bildergebnis(&satz, "image/png", &b64(&gross));
    assert_eq!(bilder.len(), 1);
    gross.push(0);
    assert!(grund("image/png", &b64(&gross)).contains("larger than 5 MiB"));
    // Die abgelehnten haben keine Nummer verbraucht: 19 weitere gehen, das 21. nicht.
    for _ in 0..19 {
        let (_, bilder) = bildergebnis(&satz, "image/png", &b64(PNG));
        assert_eq!(bilder.len(), 1);
    }
    assert!(grund("image/png", &b64(PNG)).contains("more than 20 images"));
}

#[test]
fn fehlerergebnis_gibt_keine_bilder_weiter() {
    let satz = leerer_satz(Vertraulichkeitsklasse::AboCli, true);
    let (r, bilder) = mcp_ergebnis(
        &json!({"isError":true,"content":[{"type":"image","mimeType":"image/png","data":b64(PNG)}]}),
        &mut |m, d, f| satz.bild_annehmen(m, d, f),
    );
    assert!(bilder.is_empty());
    assert!(r.fehler.unwrap().contains("Fehlerergebnis"));
}

fn skill_ordner() -> tempfile::TempDir {
    let ort = tempfile::tempdir().unwrap();
    let s = ort.path().join("skill");
    std::fs::create_dir_all(s.join("unter")).unwrap();
    std::fs::write(s.join("SKILL.md"), "---\nname: x\n---\nInhalt").unwrap();
    std::fs::write(s.join("unter/datei.txt"), "tief").unwrap();
    std::fs::write(ort.path().join("geheim.txt"), "GEHEIM").unwrap();
    ort
}

#[test]
fn skill_datei_normal() {
    let ort = skill_ordner();
    let s = ort.path().join("skill");
    assert!(
        skill_datei_lesen(&s, "SKILL.md")
            .unwrap()
            .contains("Inhalt")
    );
    assert_eq!(skill_datei_lesen(&s, "unter/datei.txt").unwrap(), "tief");
    assert_eq!(skill_datei_lesen(&s, "./unter/datei.txt").unwrap(), "tief");
    assert!(skill_datei_lesen(&s, "fehlt.txt").is_err());
    assert!(skill_datei_lesen(&s, "unter").is_err(), "Verzeichnis");
    assert!(skill_datei_lesen(&s, "").is_err());
}

#[test]
fn skill_datei_verweigert_ausbruch() {
    let ort = skill_ordner();
    let s = ort.path().join("skill");
    for pfad in [
        "../geheim.txt",
        "unter/../../geheim.txt",
        "..",
        "/etc/passwd",
        &format!("{}/geheim.txt", ort.path().display()),
        "a\0b",
    ] {
        let e = skill_datei_lesen(&s, pfad).unwrap_err();
        assert!(!e.contains("GEHEIM"), "{pfad}: {e}");
    }
}

#[test]
fn skill_datei_verweigert_symlinks() {
    let ort = skill_ordner();
    let s = ort.path().join("skill");
    symlink(ort.path().join("geheim.txt"), s.join("link.txt")).unwrap();
    symlink(ort.path(), s.join("ordnerlink")).unwrap();
    symlink("unter/datei.txt", s.join("innen.txt")).unwrap();
    for pfad in [
        "link.txt",
        "ordnerlink/geheim.txt",
        "innen.txt",
        "ordnerlink",
    ] {
        let e = skill_datei_lesen(&s, pfad).unwrap_err();
        assert!(e.contains("Symlink"), "{pfad}: {e}");
    }
}

#[test]
fn beenden_meldet_fehler_der_cgroup() {
    use std::os::unix::fs::PermissionsExt;
    let ort = tempfile::tempdir().unwrap();
    let fake = ort.path().join("cg");
    std::fs::create_dir(&fake).unwrap();
    // Existiert, ist aber nicht beschreibbar und hat kein cgroup.events.
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o500)).unwrap();
    let satz = Werkzeugsatz {
        anker: Vec::new(),
        katalog: None,
        server: Vec::new(),
        schreiben: BTreeSet::new(),
        skills: Vec::new(),
        skill_wurzeln: Vec::new(),
        wissen: None,
        programm: PathBuf::new(),
        skill_pfade_zeigen: false,
        recherche: false,
        abbruch_handle: AbbruchHandle::neu(),
        initialize_frist: INITIALIZE_FRIST,
        aufruf_frist: AUFRUF_FRIST,
        gateway: false,
        klasse: LOKAL,
        desktop: None,
        bilder_durchreichen: false,
        bild_ziel: String::new(),
        bild_zaehler: AtomicU32::new(0),
        taint_privat: AtomicBool::new(false),
        taint_fremd: AtomicBool::new(false),
        lazy_schwelle: LAZY_MCP_SCHWELLE,
        elicitation_kontext: None,
        zustand: Mutex::new(Zustand {
            cgroup: Some(fake.clone()),
            ..Zustand::default()
        }),
    };
    let fehler = satz.beenden().unwrap_err().to_string();
    assert!(fehler.contains("cgroup"), "{fehler}");
    // Eine verschwundene cgroup ist kein Fehler.
    let satz2 = Werkzeugsatz {
        zustand: Mutex::new(Zustand {
            cgroup: Some(ort.path().join("weg")),
            ..Zustand::default()
        }),
        ..satz
    };
    assert!(satz2.beenden().is_ok());
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn skill_datei_verweigert_hardlinks() {
    let ort = skill_ordner();
    let s = ort.path().join("skill");
    std::fs::hard_link(ort.path().join("geheim.txt"), s.join("hart.txt")).unwrap();
    let e = skill_datei_lesen(&s, "hart.txt").unwrap_err();
    assert!(e.contains("hard links"), "{e}");
    assert!(!e.contains("GEHEIM"));
}

#[test]
fn skill_wurzel_ist_kein_symlink_und_bleibt_nach_austausch_gueltig() {
    let ort = skill_ordner();
    let s = ort.path().join("skill");
    let link = ort.path().join("link");
    symlink(&s, &link).unwrap();
    assert!(skill_wurzel_oeffnen(&link).is_err());
    // Wurzel einmal oeffnen; ein spaeterer Austausch durch einen Symlink
    // wirkt nicht auf den gehaltenen Deskriptor.
    let fd = skill_wurzel_oeffnen(&s).unwrap();
    let alt = ort.path().join("skill-alt");
    std::fs::rename(&s, &alt).unwrap();
    std::fs::create_dir(&s).unwrap();
    std::fs::write(s.join("SKILL.md"), "ANGREIFER").unwrap();
    assert!(
        skill_datei_lesen_fd(&fd, "SKILL.md")
            .unwrap()
            .contains("Inhalt")
    );
}

#[test]
fn skill_datei_grenze_256_kib() {
    let ort = skill_ordner();
    let s = ort.path().join("skill");
    std::fs::write(s.join("genau.txt"), "x".repeat(DATEI_GRENZE)).unwrap();
    std::fs::write(s.join("zu-gross.txt"), "x".repeat(DATEI_GRENZE + 1)).unwrap();
    assert_eq!(
        skill_datei_lesen(&s, "genau.txt").unwrap().len(),
        DATEI_GRENZE
    );
    assert!(
        skill_datei_lesen(&s, "zu-gross.txt")
            .unwrap_err()
            .contains("larger than")
    );
    std::fs::write(s.join("binaer.bin"), [0xff, 0xfe]).unwrap();
    assert!(skill_datei_lesen(&s, "binaer.bin").is_err());
}

#[test]
fn skill_index_kuerzt_beschreibung() {
    let ort = skill_ordner();
    let satz = Werkzeugsatz {
        anker: Vec::new(),
        katalog: None,
        server: Vec::new(),
        schreiben: BTreeSet::new(),
        skills: vec![Skill {
            name: "x".to_owned(),
            beschreibung: format!("a\nb {}", "z".repeat(500)),
            ordner: ort.path().join("skill"),
        }],
        skill_wurzeln: vec![skill_wurzel_oeffnen(&ort.path().join("skill")).unwrap()],
        wissen: None,
        programm: PathBuf::new(),
        skill_pfade_zeigen: false,
        recherche: false,
        abbruch_handle: AbbruchHandle::neu(),
        initialize_frist: INITIALIZE_FRIST,
        aufruf_frist: AUFRUF_FRIST,
        gateway: false,
        klasse: LOKAL,
        desktop: None,
        bilder_durchreichen: false,
        bild_ziel: String::new(),
        bild_zaehler: AtomicU32::new(0),
        taint_privat: AtomicBool::new(false),
        taint_fremd: AtomicBool::new(false),
        lazy_schwelle: LAZY_MCP_SCHWELLE,
        elicitation_kontext: None,
        zustand: Mutex::new(Zustand::default()),
    };
    let zusatz = satz.system_zusatz();
    let zeile = zusatz.lines().find(|z| z.starts_with("- x: ")).unwrap();
    assert_eq!(zeile.chars().count(), "- x: ".len() + BESCHREIBUNG_MAX);
    assert!(!zeile.contains('\n') && zeile.starts_with("- x: a b zzz"));
    let abbruch = Abbruch::neu();
    let r = satz.ausfuehren("load_skill", &json!({"name":"x"}), &abbruch);
    assert!(r.inhalt.contains("Inhalt"));
    let r = satz.ausfuehren(
        "read_skill_file",
        &json!({"name":"x","path":"../geheim.txt"}),
        &abbruch,
    );
    assert!(r.fehler.is_some());
    let r = satz.ausfuehren("load_skill", &json!({"name":"nicht-gewaehlt"}), &abbruch);
    assert!(r.fehler.unwrap().contains("not available"));
}

#[test]
fn contextual_policy_eskaliert_can_send_nach_fremdem_inhalt() {
    let ort = tempfile::tempdir().unwrap();
    let wurzel = ort.path().join("wissen");
    std::fs::create_dir_all(wurzel.join("private/notizen")).unwrap();
    std::fs::write(
        wurzel.join("private/notizen/geheim.md"),
        "---\ntitle: Geheim\ntype: wissen\nstatus: active\ncreated: 2026-11-01\nupdated: 2026-11-01\n---\nStreng vertraulich.\n",
    )
    .unwrap();
    let mut read_roots = BTreeMap::new();
    read_roots.insert("private".to_owned(), wurzel);
    let quellen = crate::wissen::Quellen {
        legacy: false,
        full_desktop: false,
        read_roots,
        write_roots: BTreeMap::new(),
        private_terms: Vec::new(),
        compact_types: Vec::new(),
        daily_dir: None,
        tracks_repos: BTreeMap::new(),
        embeddings: None,
    };

    let mut satz = leerer_satz(Vertraulichkeitsklasse::AboCli, false);
    satz.wissen = Some(quellen);
    assert!(!satz.ist_privat_kontaminiert());
    assert!(!satz.ist_fremd_kontaminiert());

    let abbruch = Abbruch::neu();
    let r = satz.ausfuehren(
        "wissen_lesen",
        &json!({"id": "private/notizen/geheim.md"}),
        &abbruch,
    );
    assert!(r.fehler.is_none(), "{:?}", r.fehler);
    assert!(satz.ist_privat_kontaminiert());

    // Simuliere ein als lesend deklariertes Werkzeug auf einem `can_send`-Server:
    // vor `taint_fremd` ohne Freigabe (`ALLOW`), nach `taint_fremd` mit Freigabepflicht (`ASK`).
    {
        let mut z = satz.zustand.lock().unwrap();
        let fake_client = kalnor_mcp::Client::http(
            "http://127.0.0.1:9/mcp",
            Optionen::default(),
            AbbruchHandle::neu(),
        );
        z.verbunden.push(Verbunden {
            name: "ausgang".to_owned(),
            client: fake_client,
            geheim: Vec::new(),
        });
        z.namen.insert(
            "mcp__ausgang__ping".to_owned(),
            Eintrag {
                server: 0,
                werkzeug: "ping".to_owned(),
                freigabe: false,
                einstufung: Einstufung::bekannt(false, false, true),
            },
        );
    }
    assert_eq!(satz.freigabe("mcp__ausgang__ping"), None);
    satz.markiere_fremd_gelesen();
    assert_eq!(
        satz.freigabe("mcp__ausgang__ping"),
        Some(("ausgang".to_owned(), "ping".to_owned()))
    );
}

fn fake_mcp_satz(gateway: bool, schwelle: usize, tools: &[(&str, &str)]) -> Werkzeugsatz {
    let satz = leerer_satz(Vertraulichkeitsklasse::AboCli, gateway).mit_lazy_schwelle(schwelle);
    if let Ok(mut z) = satz.zustand.lock() {
        let fake_client = kalnor_mcp::Client::http(
            "http://127.0.0.1:9/mcp",
            Optionen::default(),
            AbbruchHandle::neu(),
        );
        z.verbunden.push(Verbunden {
            name: "srv".to_owned(),
            client: fake_client,
            geheim: Vec::new(),
        });
        for (name, beschreibung) in tools {
            z.namen.insert(
                (*name).to_owned(),
                Eintrag {
                    server: 0,
                    werkzeug: name.strip_prefix("mcp__srv__").unwrap_or(name).to_owned(),
                    freigabe: false,
                    einstufung: Einstufung::bekannt(false, false, false),
                },
            );
            z.definitionen.push(json!({
                "type": "function",
                "function": {
                    "name": name,
                    "description": beschreibung,
                    "parameters": {"type": "object", "properties": {"id": {"type": "string"}}}
                }
            }));
        }
    }
    satz
}

#[test]
fn lazy_mcp_unter_schwelle_laedt_alle_schemas_direkt() {
    let satz = fake_mcp_satz(
        false,
        2,
        &[("mcp__srv__a", "Tool A"), ("mcp__srv__b", "Tool B")],
    );
    let namen: Vec<String> = satz
        .definitionen()
        .into_iter()
        .filter_map(|d| {
            d.pointer("/function/name")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(namen, vec!["mcp__srv__a", "mcp__srv__b"]);
    assert!(!satz.gehoert("mcp_schema"));
    assert!(!satz.system_zusatz().contains("mcp_schema"));
}

#[test]
fn lazy_mcp_ueber_schwelle_aktiviert_schemas_schrittweise() {
    let satz = fake_mcp_satz(
        false,
        2,
        &[
            ("mcp__srv__gamma", "Drittes Werkzeug"),
            ("mcp__srv__alpha", "Erstes Werkzeug"),
            ("mcp__srv__beta", "Zweites Werkzeug"),
        ],
    );
    let vorher_defs = satz.definitionen();
    let namen: Vec<String> = vorher_defs
        .iter()
        .filter_map(|d| {
            d.pointer("/function/name")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(namen, vec!["mcp_schema", "mcp_call"]);
    assert!(satz.gehoert("mcp_schema"));
    assert!(satz.gehoert("mcp_call"));
    assert!(satz.gehoert("mcp__srv__alpha"));

    let zusatz = satz.system_zusatz();
    assert!(zusatz.contains("3 MCP tools"), "{zusatz}");
    assert!(zusatz.contains("mcp_call"), "{zusatz}");
    assert!(
        zusatz.contains("- mcp__srv__alpha: Erstes Werkzeug"),
        "{zusatz}"
    );
    assert!(
        zusatz.contains("- mcp__srv__beta: Zweites Werkzeug"),
        "{zusatz}"
    );
    assert!(
        zusatz.contains("- mcp__srv__gamma: Drittes Werkzeug"),
        "{zusatz}"
    );

    let abbruch = Abbruch::neu();
    assert!(
        satz.ausfuehren("mcp_schema", &json!({}), &abbruch)
            .fehler
            .is_some()
    );
    assert!(
        satz.ausfuehren("mcp_schema", &json!({"names": []}), &abbruch)
            .fehler
            .is_some()
    );
    assert!(
        satz.ausfuehren("mcp_schema", &json!({"names": [123]}), &abbruch)
            .fehler
            .is_some()
    );
    assert!(
        satz.ausfuehren("mcp_schema", &json!({"names": ["  "]}), &abbruch)
            .fehler
            .is_some()
    );
    let zu_viele: Vec<&str> = vec!["a"; LAZY_MCP_MAX_JE_AUFRUF + 1];
    assert!(
        satz.ausfuehren("mcp_schema", &json!({"names": zu_viele}), &abbruch)
            .fehler
            .is_some()
    );
    assert!(
        satz.ausfuehren(
            "mcp_schema",
            &json!({"names": ["mcp__srv__fehlt"]}),
            &abbruch
        )
        .fehler
        .is_some()
    );

    let r = satz.ausfuehren(
        "mcp_schema",
        &json!({"names": ["mcp__srv__beta", "mcp__srv__fehlt", "mcp__srv__beta"]}),
        &abbruch,
    );
    assert!(r.fehler.is_none(), "{:?}", r.fehler);
    let parsed: Value = serde_json::from_str(&r.inhalt).unwrap();
    assert_eq!(parsed["activated"], json!(["mcp__srv__beta"]));
    assert_eq!(parsed["unknown"], json!(["mcp__srv__fehlt"]));
    assert_eq!(parsed["schemas"][0]["function"]["name"], "mcp__srv__beta");

    // Cache-Stabilitaet: Tool-Definitionen bleiben nach `mcp_schema` 100% unveraendert.
    let danach_defs = satz.definitionen();
    assert_eq!(danach_defs, vorher_defs);

    // `mcp_call` prueft Eingaben und reicht Freigabepflichten des Zielwerkzeugs weiter.
    assert!(
        satz.ausfuehren("mcp_call", &json!({}), &abbruch)
            .fehler
            .is_some()
    );
    assert!(
        satz.ausfuehren(
            "mcp_call",
            &json!({"name": "mcp__srv__beta", "arguments": "kein-objekt"}),
            &abbruch
        )
        .fehler
        .is_some()
    );
    assert!(
        satz.ausfuehren(
            "mcp_call",
            &json!({"name": "mcp__srv__unbekannt", "arguments": {}}),
            &abbruch
        )
        .fehler
        .is_some()
    );
    if let Ok(mut z) = satz.zustand.lock()
        && let Some(eintrag) = z.namen.get_mut("mcp__srv__gamma")
    {
        eintrag.freigabe = true;
    }
    assert_eq!(
        satz.freigabe_mit_argumenten(
            "mcp_call",
            &json!({"name": "mcp__srv__gamma", "arguments": {"id": "1"}})
        ),
        Some(("srv".to_owned(), "gamma".to_owned()))
    );
    assert_eq!(
        satz.freigabe_mit_argumenten(
            "mcp_call",
            &json!({"name": "mcp__srv__beta", "arguments": {}})
        ),
        None
    );
}

#[test]
fn lazy_mcp_bleibt_im_gateway_deaktiviert() {
    let satz = fake_mcp_satz(
        true,
        1,
        &[("mcp__srv__a", "Tool A"), ("mcp__srv__b", "Tool B")],
    );
    let namen: Vec<String> = satz
        .definitionen()
        .into_iter()
        .filter_map(|d| {
            d.pointer("/function/name")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(namen, vec!["mcp__srv__a", "mcp__srv__b"]);
    assert!(!satz.gehoert("mcp_schema"));
}

#[test]
fn ziel_sitzung_parsen_und_fail_closed_abgleich() {
    let (srv, ziel) = ZielSitzung::parsen("Proxmox:PVE-Node1").unwrap();
    assert_eq!(srv, "Proxmox");
    assert_eq!(ziel, "PVE-Node1");

    assert!(ZielSitzung::parsen("desktop:org.kde.kcalc").is_err());
    assert!(ZielSitzung::parsen("srv").is_err());
    assert!(ZielSitzung::parsen("srv:*").is_err());
    assert!(ZielSitzung::parsen("srv:a/b").is_err());
    assert!(ZielSitzung::parsen("-srv:host1").is_err());
    assert!(ZielSitzung::parsen("srv:-host1").is_err());

    assert!(ziel_passt("PVE-Node1", &json!({"host": "PVE-Node1"})));
    assert!(ziel_passt("101", &json!({"vmid": 101})));
    assert!(ziel_passt("::1", &json!({"ip": "::1"})));
    assert!(!ziel_passt("0101", &json!({"vmid": 101})));
    assert!(!ziel_passt("101", &json!({"vmid": 101.0})));
    for argumente in [
        json!({}),
        json!({"host": "PVE-Node1"}),
        json!({"host": "pve-node1 "}),
        json!({"host": ["pve-node1"]}),
        json!({"host": {"target":"pve-node1"}}),
        json!({"host":"pve-node1","destination":"pve-node2"}),
        json!({"host":"pve-node1","target":"pve-node1"}),
        json!({"url":"https://pve-node1/api"}),
        json!({"url":"https://user@pve-node1/api"}),
    ] {
        assert!(!ziel_passt("pve-node1", &argumente), "{argumente}");
    }
}
