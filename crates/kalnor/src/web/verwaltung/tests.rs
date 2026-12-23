//! Unit tests for `web::verwaltung`.

use super::*;

const R: &str = "run_00000000000000000000000000000009";

fn t(text: &str) -> OffsetDateTime {
    zeit_lesen(text).expect("Zeit")
}

fn lauf(id: &str, vorg: Option<&str>, start: &str, ende: &str, terminal: bool) -> LaufInfo {
    LaufInfo {
        id: id.to_owned(),
        vorgaenger: vorg.map(str::to_owned),
        ketten_eltern: None,
        start: start.to_owned(),
        letzte: Some(t(ende)),
        terminal,
        sitzung: None,
        cwd: None,
        ist_lokal: false,
    }
}

#[test]
fn eintraege_folgen_dem_ersten_kind_und_haengen_schritte_an() {
    let mut laeufe = vec![
        lauf(
            "a",
            None,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:01:00Z",
            true,
        ),
        lauf(
            "b",
            Some("a"),
            "2026-01-02T00:00:00Z",
            "2026-01-02T00:01:00Z",
            true,
        ),
        lauf(
            "c",
            Some("a"),
            "2026-01-03T00:00:00Z",
            "2026-01-03T00:01:00Z",
            true,
        ),
        lauf(
            "s",
            None,
            "2026-01-03T00:00:10Z",
            "2026-01-03T00:00:20Z",
            true,
        ),
        lauf(
            "x",
            None,
            "2026-02-01T00:00:00Z",
            "2026-02-01T00:01:00Z",
            true,
        ),
    ];
    laeufe[3].ketten_eltern = Some("c".to_owned());
    // /api/runs liefert die jüngsten zuerst, die Verwaltung liest nach run_id.
    // Der Seitenzweig bleibt in beiden Reihenfolgen dieselbe Zeile.
    for _ in 0..2 {
        let zeilen = eintraege_bauen(&laeufe, &BTreeMap::new()).unwrap();
        let mitglieder = |id| {
            eintrag_finden(&zeilen, id)
                .expect("Zeile")
                .laeufe
                .iter()
                .map(|&i| laeufe[i].id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(mitglieder("a"), ["a", "b"]);
        assert_eq!(mitglieder("c"), ["c", "s"]);
        assert_eq!(mitglieder("x"), ["x"]);
        assert_eq!(zeilen.len(), 3);
        laeufe.reverse();
    }
}

#[test]
fn ablage_loescht_nur_die_damals_gewaehlte_zeile() {
    let a = "run_00000000000000000000000000000001";
    let b = "run_00000000000000000000000000000002";
    let c = "run_00000000000000000000000000000003";
    let d = "run_00000000000000000000000000000004";
    let session = "sess_00000000000000000000000000000001";
    let alt = "2026-01-01T10:00:00Z";
    let zweig = "2026-01-02T10:00:00Z";
    let ablage = "2026-01-03T10:00:00Z";
    let spaeter = "2026-01-04T10:00:00Z";
    let ende = t("2026-02-05T10:00:00Z");
    let mut laeufe = vec![
        lauf(a, None, alt, alt, true),
        lauf(b, Some(a), alt, alt, true),
        lauf(c, Some(a), zweig, zweig, true),
        lauf(d, Some(b), spaeter, spaeter, true),
    ];
    for l in &mut laeufe {
        l.sitzung = Some(session.to_owned());
    }
    for historisch in [false, true] {
        let ordner = tempfile::tempdir().unwrap();
        let daten = ordner.path();
        let roh = daten.join("roh");
        let sitzungen = daten.join("sessions");
        std::fs::create_dir(&roh).unwrap();
        std::fs::create_dir(&sitzungen).unwrap();
        let datei = |id: &str| roh.join(format!("{id}.provider.zst"));
        for l in &laeufe {
            std::fs::write(datei(&l.id), &l.id).unwrap();
        }
        let geteilt = sitzungen.join(format!("{session}.json"));
        std::fs::write(&geteilt, "gemeinsam").unwrap();
        gespraeche_aendern(daten, t(ablage), |g| {
            in_papierkorb(g, a, t(ablage))?;
            if !historisch {
                g.conversations.get_mut(a).unwrap().members = Some(vec![a.into(), b.into()]);
            }
            // Ein zweites Fenster darf die Frist nicht zurücksetzen.
            assert!(in_papierkorb(g, a, t(spaeter)).is_err());
            Ok(())
        })
        .unwrap();
        assert_eq!(durchgang(daten, &laeufe, ende).unwrap().geloescht, [a]);
        let (geloescht, behalten) = if historisch { (c, b) } else { (b, c) };
        assert!(!datei(a).exists() && !datei(geloescht).exists());
        assert_eq!(std::fs::read_to_string(datei(behalten)).unwrap(), behalten);
        assert_eq!(std::fs::read_to_string(datei(d)).unwrap(), d);
        assert_eq!(std::fs::read_to_string(geteilt).unwrap(), "gemeinsam");
    }
}

#[test]
fn widerspruechliche_ablage_laesst_dateien_und_metadaten_intakt() {
    let a = "run_00000000000000000000000000000001";
    let b = "run_00000000000000000000000000000002";
    let c = "run_00000000000000000000000000000003";
    let fremd = "run_00000000000000000000000000000004";
    let fehlt = "run_00000000000000000000000000000005";
    let start = "2026-01-01T00:00:00Z";
    let ablage = "2026-01-02T00:00:00Z";
    let laeufe = [
        lauf(a, None, start, start, true),
        lauf(b, Some(a), start, start, true),
        lauf(c, Some(a), start, start, true),
        lauf(fremd, None, start, start, true),
    ];
    for (wurzel, ids, ueberlappt) in [
        (a, vec![b], false),
        (a, vec![a], false),
        (a, vec![a, fehlt], false),
        (a, vec![a, b, b], false),
        (a, vec![a, fremd], false),
        (a, vec![a, c], false),
        (fehlt, vec![fehlt], false),
        (a, vec![a, b], true),
    ] {
        let ordner = tempfile::tempdir().unwrap();
        let daten = ordner.path();
        let roh = daten.join("roh");
        std::fs::create_dir(&roh).unwrap();
        for l in &laeufe {
            std::fs::write(roh.join(format!("{}.provider", l.id)), &l.id).unwrap();
        }
        gespraeche_aendern(daten, t(ablage), |g| {
            let m = g.conversations.entry(wurzel.to_owned()).or_default();
            m.trashed_at = Some(ablage.into());
            m.members = Some(ids.iter().map(|id| (*id).into()).collect());
            if ueberlappt {
                let anderes = g.conversations.entry(b.to_owned()).or_default();
                anderes.trashed_at = Some(ablage.into());
                anderes.members = Some(vec![b.into()]);
            }
            Ok(())
        })
        .unwrap();
        let vorher = std::fs::read(pfad_gespraeche(daten)).unwrap();
        assert!(durchgang(daten, &laeufe, t("2026-03-01T00:00:00Z")).is_err());
        assert_eq!(std::fs::read(pfad_gespraeche(daten)).unwrap(), vorher);
        for l in &laeufe {
            assert_eq!(
                std::fs::read_to_string(roh.join(format!("{}.provider", l.id))).unwrap(),
                l.id
            );
        }
    }
}

#[test]
fn meta_setzen_prueft_eingaben_und_projekt() {
    let mut g = Gespraeche {
        version: 1,
        baseline: "2026-01-01T00:00:00Z".to_owned(),
        settings: Einstellungen::default(),
        conversations: BTreeMap::new(),
    };
    let projekte = Projekte {
        version: 1,
        projects: vec![Projekt {
            id: "p_0123456789".to_owned(),
            name: "x".to_owned(),
            icon: "folder".to_owned(),
            folder: None,
            instructions: None,
            default_backend: None,
            default_model: None,
            default_access: None,
            default_mcp: Vec::new(),
            pinned_notes: Vec::new(),
        }],
    };
    let jetzt = t("2026-03-01T00:00:00Z");
    let b = |w: Value| w.as_object().cloned().expect("Objekt");
    meta_setzen(
        &mut g,
        &projekte,
        "r",
        &b(json!({"title": "  Mein Name ", "pinned": true})),
        jetzt,
    )
    .expect("ok");
    assert_eq!(g.conversations["r"].title.as_deref(), Some("Mein Name"));
    assert!(g.conversations["r"].pinned);
    for schlecht in [
        json!({"title": ""}),
        json!({"title": "a\nb"}),
        json!({"title": 5}),
        json!({"pinned": "ja"}),
        json!({"project": "p_ffffffffff"}),
        json!({"quatsch": true}),
    ] {
        assert!(meta_setzen(&mut g, &projekte, "r", &b(schlecht), jetzt).is_err());
    }
    meta_setzen(
        &mut g,
        &projekte,
        "r",
        &b(json!({"project": "p_0123456789"})),
        jetzt,
    )
    .expect("ok");
    meta_setzen(
        &mut g,
        &projekte,
        "r",
        &b(json!({"project": "none"})),
        jetzt,
    )
    .expect("ok");
    assert_eq!(g.conversations["r"].project.as_deref(), Some("none"));
    meta_setzen(
        &mut g,
        &projekte,
        "r",
        &b(json!({"project": null, "title": null})),
        jetzt,
    )
    .expect("ok");
    assert!(g.conversations["r"].project.is_none() && g.conversations["r"].title.is_none());
    meta_setzen(&mut g, &projekte, "r", &b(json!({"unread": true})), jetzt).expect("ok");
    meta_setzen(&mut g, &projekte, "r", &b(json!({"read": true})), jetzt).expect("ok");
    assert!(!g.conversations["r"].unread);
    assert_eq!(
        g.conversations["r"].read_at.as_deref(),
        Some("2026-03-01T00:00:00Z")
    );
}

#[test]
fn archiv_papierkorb_wiederherstellen_kehren_an_den_alten_platz_zurueck() {
    let mut g = Gespraeche {
        version: 1,
        baseline: "2026-01-01T00:00:00Z".to_owned(),
        settings: Einstellungen::default(),
        conversations: BTreeMap::new(),
    };
    let jetzt = t("2026-03-01T00:00:00Z");
    archivieren(&mut g, "r", jetzt).expect("archiv");
    assert!(g.conversations["r"].archived_at.is_some());
    in_papierkorb(&mut g, "r", jetzt).expect("papierkorb");
    assert!(
        archivieren(&mut g, "r", jetzt).is_err(),
        "aus dem Papierkorb nicht archivieren"
    );
    wiederherstellen(&mut g, "r", jetzt).expect("aus Papierkorb");
    assert!(g.conversations["r"].trashed_at.is_none());
    assert!(
        g.conversations["r"].archived_at.is_some(),
        "zurueck ins Archiv"
    );
    wiederherstellen(&mut g, "r", jetzt).expect("aus Archiv");
    assert!(g.conversations["r"].archived_at.is_none());
    assert!(g.conversations["r"].kept_at.is_some());
}

#[test]
fn durchgang_archiviert_alte_und_loescht_nach_frist_mit_fester_zeit() {
    let ordner = tempfile::tempdir().expect("Ordner");
    let daten = ordner.path();
    std::fs::create_dir_all(daten.join("roh")).expect("roh");
    let alt = "run_00000000000000000000000000000001";
    let neu = "run_00000000000000000000000000000002";
    let weg = "run_00000000000000000000000000000003";
    let laeuft = "run_00000000000000000000000000000004";
    let angeheftet = "run_00000000000000000000000000000005";
    for lauf_id in [alt, weg] {
        std::fs::write(
            daten.join("roh").join(format!("{lauf_id}.provider.zst")),
            b"x",
        )
        .expect("roh");
    }
    let bilder = daten.join("bilder").join(weg);
    std::fs::create_dir_all(&bilder).expect("bilder");
    std::fs::write(bilder.join("1.png"), b"x").expect("bild");
    let laeufe = vec![
        lauf(
            alt,
            None,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:10:00Z",
            true,
        ),
        lauf(
            neu,
            None,
            "2026-03-20T00:00:00Z",
            "2026-03-20T00:10:00Z",
            true,
        ),
        lauf(
            weg,
            None,
            "2026-01-02T00:00:00Z",
            "2026-01-02T00:10:00Z",
            true,
        ),
        lauf(
            laeuft,
            None,
            "2026-01-02T00:00:00Z",
            "2026-01-02T00:10:00Z",
            false,
        ),
        lauf(
            angeheftet,
            None,
            "2026-01-02T00:00:00Z",
            "2026-01-02T00:10:00Z",
            true,
        ),
    ];
    // Baseline weit zurueck, damit sie die Frist nicht bremst
    let start = t("2025-12-01T00:00:00Z");
    gespraeche_aendern(daten, start, |g| {
        g.conversations
            .entry(weg.to_owned())
            .or_default()
            .trashed_at = Some("2026-02-01T00:00:00Z".to_owned());
        g.conversations
            .entry(angeheftet.to_owned())
            .or_default()
            .pinned = true;
        Ok(())
    })
    .expect("vorbereiten");
    let jetzt = t("2026-03-25T00:00:00Z");
    let d = durchgang(daten, &laeufe, jetzt).expect("Durchgang");
    assert_eq!(d.archiviert, [alt]);
    assert_eq!(d.geloescht, [weg]);
    assert!(
        !daten
            .join("roh")
            .join(format!("{weg}.provider.zst"))
            .exists()
    );
    assert!(
        daten
            .join("roh")
            .join(format!("{alt}.provider.zst"))
            .exists(),
        "archiviert, nicht geloescht"
    );
    assert!(!bilder.exists());
    let g = gespraeche_laden(daten, jetzt).expect("laden");
    assert!(g.conversations[weg].purged_at.is_some());
    assert_eq!(g.conversations[alt].archived_by.as_deref(), Some("auto"));
    assert!(g.conversations[alt].notice);
    assert!(!g.conversations.contains_key(neu));
    assert!(!g.conversations.contains_key(laeuft));
    // Frist noch nicht erreicht: einen Tag frueher passiert nichts mit einem frisch Getrashten
    gespraeche_aendern(daten, jetzt, |g| {
        g.conversations
            .entry(neu.to_owned())
            .or_default()
            .trashed_at = Some("2026-03-01T00:00:00Z".to_owned());
        Ok(())
    })
    .expect("trash");
    let d2 = durchgang(daten, &laeufe, t("2026-03-30T00:00:00Z")).expect("Durchgang");
    assert!(d2.geloescht.is_empty(), "29 Tage sind noch keine 30");
    let d3 = durchgang(daten, &laeufe, t("2026-03-31T00:00:00Z")).expect("Durchgang");
    assert_eq!(d3.geloescht, [neu]);
}

#[test]
fn rohtext_eines_geschwisterzweigs_bleibt_nur_bei_belegter_zuordnung_lesbar() {
    use kalnor_ledger::StateStore;
    use kalnor_protocol::ereignis::AuftragEingereicht;
    use kalnor_protocol::{NeuesEreignis, Payload};

    let ordner = tempfile::tempdir().unwrap();
    let daten = ordner.path();
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    let a = "run_00000000000000000000000000000001";
    let b = "run_00000000000000000000000000000002";
    let c = "run_00000000000000000000000000000003";
    let ts = "2026-01-01T10:00:00Z";
    for (id, parent) in [(a, None), (b, Some(a)), (c, Some(a))] {
        let id = RunId::parse(id).unwrap();
        ledger.anlegen(&id).unwrap();
        ledger
            .anhaengen(
                &id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: ts.into(),
                    actor_id: "test".into(),
                    payload: Payload::TaskSubmitted(AuftragEingereicht {
                        prompt: "Test".into(),
                        parent_run_id: parent.map(str::to_owned),
                        access: None,
                    }),
                },
            )
            .unwrap();
    }
    let zeit = t("2026-02-01T00:00:00Z");
    let lesbar = |id| rohtext_erlaubt(&ledger, daten, &RunId::parse(id).unwrap());
    gespraeche_aendern(daten, zeit, |g| {
        let m = g.conversations.entry(a.into()).or_default();
        m.trashed_at = Some(zeit_text(zeit));
        m.members = Some(vec![a.into(), b.into()]);
        grabstein_setzen(g, a, zeit);
        Ok(())
    })
    .unwrap();
    assert!(!lesbar(a) && !lesbar(b) && lesbar(c));
    gespraeche_aendern(daten, zeit, |g| {
        g.conversations.get_mut(a).unwrap().members = Some(vec![a.into()]);
        Ok(())
    })
    .unwrap();
    assert!(!lesbar(b) && !lesbar(c));
}

#[test]
fn alter_grabstein_entfernt_keine_spaeteren_oder_laufenden_rohkopien() {
    let ordner = tempfile::tempdir().unwrap();
    let roh = ordner.path().join("roh-text");
    std::fs::create_dir(&roh).unwrap();
    let alt = "run_00000000000000000000000000000001";
    let neu = "run_00000000000000000000000000000002";
    let aktiv = "run_00000000000000000000000000000003";
    let vorher = "2026-01-01T00:00:00Z";
    let nachher = "2026-01-02T00:00:00Z";
    let laeufe = [
        lauf(alt, None, vorher, vorher, true),
        lauf(neu, Some(alt), nachher, nachher, true),
        lauf(aktiv, Some(neu), vorher, vorher, false),
    ];
    let datei = |id| roh.join(format!("{id}.jsonl"));
    for id in [alt, neu, aktiv] {
        std::fs::write(datei(id), "Kontrolle").unwrap();
    }
    gespraeche_aendern(ordner.path(), t(vorher), |g| {
        grabstein_setzen(g, alt, t(vorher));
        Ok(())
    })
    .unwrap();
    durchgang(ordner.path(), &laeufe, t(nachher)).unwrap();
    assert!(!datei(alt).exists());
    assert!(datei(neu).is_file() && datei(aktiv).is_file());
}

#[test]
fn wiederhergestellte_werden_nicht_sofort_wieder_archiviert() {
    let ordner = tempfile::tempdir().expect("Ordner");
    let daten = ordner.path();
    let alt = "run_00000000000000000000000000000001";
    let laeufe = vec![lauf(
        alt,
        None,
        "2026-01-01T00:00:00Z",
        "2026-01-01T00:10:00Z",
        true,
    )];
    let start = t("2025-12-01T00:00:00Z");
    gespraeche_aendern(daten, start, |_| Ok(())).expect("anlegen");
    let d = durchgang(daten, &laeufe, t("2026-03-01T00:00:00Z")).expect("Durchgang");
    assert_eq!(d.archiviert, [alt]);
    gespraeche_aendern(daten, start, |g| {
        wiederherstellen(g, alt, t("2026-03-01T00:00:01Z"))
    })
    .expect("restore");
    let d = durchgang(daten, &laeufe, t("2026-03-02T00:00:00Z")).expect("Durchgang");
    assert!(d.archiviert.is_empty());
    let d = durchgang(daten, &laeufe, t("2026-04-01T00:00:02Z")).expect("Durchgang");
    assert_eq!(d.archiviert, [alt], "nach der Frist wieder");
}

#[test]
fn projekt_loeschen_nimmt_zuordnungen_zurueck_und_stellt_wieder_her() {
    let ordner = tempfile::tempdir().expect("Ordner");
    let daten = ordner.path().join("daten");
    std::fs::create_dir_all(&daten).expect("daten");
    let ort = Ort {
        daten: daten.clone(),
        projekte: ordner.path().join("konfig").join(DATEI_PROJEKTE),
    };
    let p = Projekt {
        id: "p_0123456789".into(),
        name: "Alpha".into(),
        icon: "git".into(),
        folder: None,
        instructions: None,
        default_backend: None,
        default_model: None,
        default_access: None,
        default_mcp: Vec::new(),
        pinned_notes: Vec::new(),
    };
    datei_schreiben(
        &ort.projekte,
        &Projekte {
            version: 1,
            projects: vec![p.clone()],
        },
    )
    .expect("schreiben");
    gespraeche_aendern(&daten, t("2026-01-01T00:00:00Z"), |g| {
        g.conversations.entry(R.into()).or_default().project = Some(p.id.clone());
        Ok(())
    })
    .expect("zuordnen");
    let weg = projekt_loeschen(&ort, &p.id).expect("loeschen");
    let g = gespraeche_laden(&daten, t("2026-01-02T00:00:00Z")).expect("laden");
    assert!(
        !g.conversations.contains_key(R),
        "Zuordnung entfernt, Eintrag leer"
    );
    assert_eq!(weg["assigned"], json!([R]));
    projekt_wiederherstellen(&ort, weg.as_object().expect("Objekt")).expect("zurueck");
    let g = gespraeche_laden(&daten, t("2026-01-02T00:00:00Z")).expect("laden");
    assert_eq!(g.conversations[R].project.as_deref(), Some("p_0123456789"));
    assert_eq!(
        projekte_laden(&ort.projekte).expect("laden").projects,
        vec![p]
    );
}

#[test]
fn defekte_datei_wird_nie_ueberschrieben() {
    let ordner = tempfile::tempdir().expect("Ordner");
    let daten = ordner.path();
    std::fs::write(pfad_gespraeche(daten), "{kaputt").expect("schreiben");
    let r = gespraeche_aendern(daten, t("2026-01-01T00:00:00Z"), |_| Ok(()));
    assert!(r.is_err());
    assert_eq!(
        std::fs::read_to_string(pfad_gespraeche(daten)).expect("lesen"),
        "{kaputt"
    );
}

#[test]
fn symbole_sind_gueltige_icon_namen() {
    let html = include_str!("../index.html");
    for s in SYMBOLE {
        assert!(html.contains(&format!("id=\"i-{s}\"")), "Icon fehlt: {s}");
    }
}

#[test]
fn alte_projects_v1_json_laedt_abwaertskompatibel() {
    let alt = r#"{
            "version": 1,
            "projects": [
                {"id": "p_0123456789", "name": "Alt", "icon": "git", "folder": "/tmp/alt"}
            ]
        }"#;
    let geladen: Projekte = serde_json::from_str(alt).expect("altes Schema");
    assert_eq!(geladen.projects.len(), 1);
    let p = &geladen.projects[0];
    assert_eq!(p.id, "p_0123456789");
    assert_eq!(p.name, "Alt");
    assert_eq!(p.folder.as_deref(), Some("/tmp/alt"));
    assert!(p.instructions.is_none());
    assert!(p.default_backend.is_none());
    assert!(p.default_model.is_none());
    assert!(p.default_access.is_none());
    assert!(p.default_mcp.is_empty());
    assert!(p.pinned_notes.is_empty());
}

#[test]
fn projekt_kontext_crud_validierung_geheimnisfilter_und_grenzen() {
    let ordner = tempfile::tempdir().expect("Ordner");
    let daten = ordner.path().join("daten");
    let projekt_dir = ordner.path().join("workspace").join("app");
    std::fs::create_dir_all(&daten).expect("daten");
    std::fs::create_dir_all(&projekt_dir).expect("app");
    let ort = Ort {
        daten: daten.clone(),
        projekte: ordner.path().join("konfig").join(DATEI_PROJEKTE),
    };
    let b = |w: Value| w.as_object().cloned().expect("Objekt");

    // Anlegen mit allen neuen Feldern + Geheimnis in instructions
    let geheim = "Nutze sk-ant-api03-1234567890abcdefghijklmnopqrstuvwxyz1234567890 nicht";
    let angelegt = projekt_anlegen(
            &ort,
            &b(json!({
                "name": "Kontext-Projekt",
                "icon": "git",
                "folder": projekt_dir.to_str().expect("pfad"),
                "instructions": geheim,
                "default_backend": "deepseek",
                "default_model": "deepseek-chat",
                "default_access": "write",
                "default_mcp": ["filesystem", "git.tools", "filesystem"],
                "pinned_notes": ["work/wissen/arch.md", "public/kontext/index.md", "work/wissen/arch.md"]
            })),
        )
        .expect("anlegen");
    let pid = angelegt["project"]["id"].as_str().expect("id").to_owned();
    let gespeicherte_instr = angelegt["project"]["instructions"]
        .as_str()
        .expect("instructions");
    assert!(
        !gespeicherte_instr.contains("sk-ant-api03-"),
        "Geheimnis muss beim Speichern gefiltert sein"
    );
    assert_eq!(angelegt["project"]["default_backend"], "deepseek");
    assert_eq!(angelegt["project"]["default_model"], "deepseek-chat");
    assert_eq!(angelegt["project"]["default_access"], "write");
    assert_eq!(
        angelegt["project"]["default_mcp"],
        json!(["filesystem", "git.tools"])
    );
    assert_eq!(
        angelegt["project"]["pinned_notes"],
        json!(["work/wissen/arch.md", "public/kontext/index.md"])
    );

    // Exakt 16 KiB erlaubt, 16 KiB + 1 abgelehnt
    let genau_16k = "a".repeat(MAX_INSTRUCTIONS_BYTES);
    projekt_aendern(&ort, &pid, &b(json!({"instructions": genau_16k}))).expect("16 KiB ok");
    let zu_gross = "a".repeat(MAX_INSTRUCTIONS_BYTES + 1);
    assert!(projekt_aendern(&ort, &pid, &b(json!({"instructions": zu_gross}))).is_err());

    // Ungueltige Eingaben, Traversal, NUL, unbekannte Backends/Zugriffe
    for schlecht in [
        json!({"instructions": "abc\0def"}),
        json!({"instructions": "abc\x07def"}),
        json!({"instructions": 42}),
        json!({"default_backend": "unbekannt"}),
        json!({"default_backend": ""}),
        json!({"default_model": "-flag"}),
        json!({"default_model": "mit leerzeichen"}),
        json!({"default_model": "m".repeat(MAX_MODELL_ZEICHEN + 1)}),
        json!({"default_access": "admin"}),
        json!({"default_access": ""}),
        json!({"default_mcp": ["-flag"]}),
        json!({"default_mcp": ["bad;cmd"]}),
        json!({"default_mcp": "kein-array"}),
        json!({"pinned_notes": ["../secret.md"]}),
        json!({"pinned_notes": ["work/../../etc/passwd"]}),
        json!({"pinned_notes": ["/etc/passwd"]}),
        json!({"pinned_notes": ["~/secret.md"]}),
        json!({"pinned_notes": ["work/.env"]}),
        json!({"pinned_notes": ["work\\sub.md"]}),
        json!({"pinned_notes": ["work/a\0b.md"]}),
        json!({"pinned_notes": ["work//leer.md"]}),
        json!({"unbekanntes_feld": true}),
    ] {
        assert!(
            projekt_aendern(&ort, &pid, &b(schlecht.clone())).is_err(),
            "muss abgelehnt werden: {schlecht}"
        );
    }

    // Loeschen und Wiederherstellen bewahrt alle Felder
    let geloescht = projekt_loeschen(&ort, &pid).expect("loeschen");
    projekt_wiederherstellen(&ort, geloescht.as_object().expect("Objekt")).expect("restore");
    let nach = projekte_laden(&ort.projekte).expect("laden");
    assert_eq!(nach.projects.len(), 1);
    assert_eq!(
        nach.projects[0].default_backend.as_deref(),
        Some("deepseek")
    );
    assert_eq!(nach.projects[0].default_access.as_deref(), Some("write"));

    // Felder per null zuruecksetzen
    let geleert = projekt_aendern(
        &ort,
        &pid,
        &b(json!({
            "instructions": null,
            "default_backend": null,
            "default_model": null,
            "default_access": null,
            "default_mcp": [],
            "pinned_notes": []
        })),
    )
    .expect("leeren");
    assert!(geleert["project"]["instructions"].is_null());
    assert!(geleert["project"]["default_backend"].is_null());
    assert_eq!(geleert["project"]["default_mcp"], json!([]));
    assert_eq!(geleert["project"]["pinned_notes"], json!([]));
}

#[test]
fn projekt_kontext_anhaengen_grenzt_ab_und_filtert_geheimnisse() {
    let aus = projekt_kontext_anhaengen(
        "Bitte pruefe main.rs".to_owned(),
        "Nutze token sk-ant-api03-1234567890abcdefghijklmnopqrstuvwxyz1234567890 niemals",
    );
    assert!(aus.starts_with("Bitte pruefe main.rs\n\n"));
    assert!(aus.contains(PROJEKT_KONTEXT_START));
    assert!(aus.contains(PROJEKT_KONTEXT_ENDE));
    assert!(!aus.contains("sk-ant-api03-"));
}
