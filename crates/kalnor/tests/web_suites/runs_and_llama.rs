//! Integration test suite slice: `runs_and_llama`.

use super::*;

/// Sucht eine Datei namens `name` unterhalb von `ort` (Arbeitskopien im Datenordner).
fn suche_datei(ort: &Path, name: &str) -> Option<PathBuf> {
    for eintrag in fs::read_dir(ort).ok()?.flatten() {
        let pfad = eintrag.path();
        let art = eintrag.file_type().ok()?;
        if art.is_dir() {
            if let Some(f) = suche_datei(&pfad, name) {
                return Some(f);
            }
        } else if art.is_file() && pfad.file_name().is_some_and(|n| n == name) {
            return Some(pfad);
        }
    }
    None
}

#[test]
fn shell_metazeichen_kommen_woertlich_an() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let skript = home.join("fakeclaude-echo.sh");
    fs::write(
        &skript,
        // Die Huelle schreibt nie ins Projekt: `argv.txt` landet in der Arbeitskopie.
        "#!/bin/sh\nprintf '%s\\0' \"$@\" > argv.txt\n",
    )
    .expect("Skript schreiben");
    let mut rechte = fs::metadata(&skript)
        .expect("Skript-Metadaten")
        .permissions();
    rechte.set_mode(0o755);
    fs::set_permissions(&skript, rechte).expect("Skript ausfuehrbar");

    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_CLAUDE_BIN", skript.to_str().expect("Skript-Pfad"))],
    );
    let cookie = anmelden(&server);

    for prompt in ["; rm -rf ~", "$(id)"] {
        while let Some(alt) = suche_datei(&daten, "argv.txt") {
            let _ = fs::remove_file(alt);
        }
        let antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt": prompt,"access":"write"}),
        );
        assert_eq!(antwort.status().as_u16(), 202, "Prompt {prompt}");

        let ende = Instant::now() + FRIST;
        let ziel = loop {
            if let Some(ziel) = suche_datei(&daten, "argv.txt") {
                break ziel;
            }
            assert!(Instant::now() < ende, "argv.txt fehlt fuer {prompt}");
            thread::sleep(Duration::from_millis(50));
        };
        thread::sleep(Duration::from_millis(100));
        let inhalt = fs::read(&ziel).expect("argv.txt lesen");
        let eintraege: Vec<String> = inhalt
            .split(|byte| *byte == 0)
            .filter(|teil| !teil.is_empty())
            .map(|teil| String::from_utf8_lossy(teil).into_owned())
            .collect();
        assert!(
            eintraege.contains(&prompt.to_owned()),
            "Prompt {prompt} nicht woertlich in {eintraege:?}"
        );
    }
    server.stoppen();
}

// ---------- Funktion ----------

#[test]
fn start_mit_fakeclaude_und_bericht() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);
    let prompt = stream_pfad("claude/claude-partial.jsonl");
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt": prompt}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let id = json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    let zustand = warte_auf_zustand(&server, &cookie, &id, &["succeeded", "failed", "cancelled"]);
    assert_eq!(zustand, "succeeded");

    let bericht = json_antwort(get_cookie(&server, &cookie, "/api/report"));
    assert!(bericht["total"]["run_count"].as_u64().unwrap() >= 1);
    assert!(
        bericht["by_backend"]["claude"]["run_count"]
            .as_u64()
            .unwrap()
            >= 1
    );

    let ledger = ledger_direkt(&daten);
    let preise = preise_laden(include_str!("../../../../config/prices.v3.json")).expect("Preise");
    let mut projektionen = Vec::new();
    for run_id in ledger.lauf_ids().expect("Lauf-IDs") {
        let ereignisse = ledger.ereignisse(&run_id).expect("Ereignisse");
        if ereignisse.is_empty() {
            continue;
        }
        projektionen.push(projiziere(
            &ereignisse,
            Quelle::Live,
            BillingModus::SubscriptionSeat,
            &preise,
            &BillingEingaben::default(),
        ));
    }
    let gesamt = bericht_zeitraum(&projektionen);
    assert_eq!(
        bericht["total"]["run_count"].as_u64().unwrap(),
        gesamt.anzahl_laeufe
    );
    assert_eq!(
        bericht["total"]["request_count"].as_u64().unwrap(),
        gesamt.anzahl_requests
    );
    server.stoppen();
}

#[test]
fn zuletzt_sortiert_ordner_und_laufliste_zeigt_cwd_und_titel() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let zweites_cwd = home.join("zweites-projekt");
    fs::create_dir_all(&zweites_cwd).expect("Zweites Projekt");
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    // fakeclaude spielt den Strom ab; dessen init-Zeile meldet den cwd, den
    // das Ledger in run_started uebernimmt. Daher je Ordner eine Kopie mit
    // passendem cwd.
    let vorlage = fs::read_to_string(stream_pfad("claude/claude-partial.jsonl")).expect("Vorlage");
    let mut erwartete_titel = Vec::new();
    for (nummer, ziel) in [&cwd, &zweites_cwd].into_iter().enumerate() {
        // Der Fake sieht in der Huelle nur das Projekt: Strom dorthin legen.
        let strom = ziel.join(format!("strom-{nummer}.jsonl"));
        erwartete_titel.push(strom.to_string_lossy().into_owned());
        let cwd_json = serde_json::to_string(&ziel.to_string_lossy()).expect("cwd als JSON");
        fs::write(
            &strom,
            vorlage.replace(
                "\"cwd\":\"/tmp/kalnor-fixture\"",
                &format!("\"cwd\":{cwd_json}"),
            ),
        )
        .expect("Strom schreiben");
        let antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({
                "backend":"claude",
                "cwd":ziel.to_string_lossy(),
                "prompt":strom.to_string_lossy()
            }),
        );
        assert_eq!(antwort.status().as_u16(), 202);
        let id = json_antwort(antwort)["run_id"]
            .as_str()
            .expect("run_id")
            .to_owned();
        assert_eq!(
            warte_auf_zustand(&server, &cookie, &id, &["succeeded"]),
            "succeeded"
        );
        thread::sleep(Duration::from_millis(20));
    }

    let zuletzt = json_antwort(get_cookie(&server, &cookie, "/api/folders/recent"));
    let ordner = zuletzt.as_array().expect("Zuletzt-Liste");
    assert_eq!(ordner.len(), 2);
    assert_eq!(
        ordner[0]["path"],
        serde_json::json!(zweites_cwd.to_string_lossy())
    );
    assert_eq!(ordner[0]["display"], "~/zweites-projekt");
    assert_eq!(ordner[1]["path"], serde_json::json!(cwd.to_string_lossy()));
    assert!(ordner.iter().all(|eintrag| eintrag["recent"].is_string()));

    let laeufe = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let laufliste = laeufe.as_array().expect("Laufliste");
    assert_eq!(laufliste.len(), erwartete_titel.len());
    for lauf in laufliste {
        assert!(
            lauf["cwd_display"]
                .as_str()
                .expect("cwd_display")
                .starts_with("~/")
        );
        assert!(
            erwartete_titel
                .iter()
                .any(|titel| lauf["title"] == titel.as_str())
        );
    }

    fs::remove_dir_all(&zweites_cwd).expect("Zweites Projekt entfernen");
    let zuletzt = json_antwort(get_cookie(&server, &cookie, "/api/folders/recent"));
    let ordner = zuletzt.as_array().expect("Zuletzt nach Entfernen");
    assert_eq!(ordner.len(), 1);
    assert_eq!(ordner[0]["path"], serde_json::json!(cwd.to_string_lossy()));
    server.stoppen();
}

#[test]
fn laufliste_und_detail_zeigen_titel_und_auftrag_aus_dem_ledger() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);
    let prompt = "antwort.jsonl";
    fs::copy(stream_pfad("claude/claude-partial.jsonl"), cwd.join(prompt)).expect("Teststrom");
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt": prompt}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let id = json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    assert_eq!(
        warte_auf_zustand(&server, &cookie, &id, &["succeeded"]),
        "succeeded"
    );

    let laeufe = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let lauf = laeufe
        .as_array()
        .expect("Laufliste")
        .iter()
        .find(|lauf| lauf["run_id"] == id.as_str())
        .expect("Lauf");
    assert_eq!(lauf["title"], serde_json::json!(prompt));
    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{id}")));
    assert_eq!(detail["task"], serde_json::json!(prompt));
    server.stoppen();
}

#[test]
fn laufliste_und_detail_ohne_task_submitted_zeigen_null() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000000").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    speicher
        .anhaengen(
            &run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-08T10:00:00.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::RunStarted(LaufGestartet {
                    server: None,
                    server_kind: None,
                    mcp: None,
                    mcp_write: None,
                    allow_risk: None,
                    skills: None,
                    reasoning: None,
                    backend: "claude".to_owned(),
                    session_id: Wert::Unbekannt,
                    model: Wert::Unbekannt,
                    cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                    workcopy_id: None,
                    effort: None,
                }),
            },
        )
        .expect("run_started");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let laeufe = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let lauf = laeufe
        .as_array()
        .expect("Laufliste")
        .iter()
        .find(|lauf| lauf["run_id"] == run_id.as_str())
        .expect("Lauf");
    assert_eq!(lauf["title"], Value::Null);
    assert_eq!(lauf["last_event_at"], "2026-11-08T10:00:00.000Z");
    let detail = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", run_id.as_str()),
    ));
    assert_eq!(detail["task"], Value::Null);
    server.stoppen();
}

#[test]
fn lokaler_lauf_hat_bekannte_nullkosten_in_laufliste_und_bericht() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_11111111111111111111111111111111").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    speicher
        .anhaengen(
            &run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-08T10:00:00.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::RunStarted(LaufGestartet {
                    server: None,
                    server_kind: None,
                    mcp: None,
                    mcp_write: None,
                    allow_risk: None,
                    skills: None,
                    reasoning: None,
                    backend: "lokal".to_owned(),
                    session_id: Wert::Unbekannt,
                    model: Wert::Bekannt("qwen3-coder".to_owned()),
                    cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                    workcopy_id: None,
                    effort: None,
                }),
            },
        )
        .expect("run_started");
    speicher
        .anhaengen(
            &run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-08T10:00:01.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::Usage(Nutzung {
                    input_tokens: Wert::Bekannt(100),
                    output_tokens: Wert::Bekannt(50),
                    cache_read_tokens: Wert::Unbekannt,
                    cache_write_tokens: Wert::Unbekannt,
                    reasoning_tokens: Wert::Unbekannt,
                    cost_micro_usd: Wert::Unbekannt,
                    models: vec!["qwen3-coder".to_owned()],
                    provider: "lokal".to_owned(),
                    provider_request_id: Wert::Unbekannt,
                    raw: serde_json::json!({"prompt_eval_count": 100}),
                    duration_ms: None,
                }),
            },
        )
        .expect("usage");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let laeufe = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let lauf = laeufe
        .as_array()
        .expect("Laufliste")
        .iter()
        .find(|lauf| lauf["run_id"] == run_id.as_str())
        .expect("Lauf");
    assert_eq!(
        lauf["cost_computed"],
        serde_json::json!({"known": 0, "unknown": 0})
    );

    let bericht = json_antwort(get_cookie(&server, &cookie, "/api/report"));
    assert_eq!(
        bericht["total"]["cost"]["computed"],
        serde_json::json!({"known": 0, "unknown": 0})
    );
    assert_eq!(
        bericht["by_backend"]["local"]["cost"]["computed"],
        serde_json::json!({"known": 0, "unknown": 0})
    );
    server.stoppen();
}

#[test]
fn abbrechen_haengenden_lauf() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"haengt"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let id = json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    warte_auf_zustand(&server, &cookie, &id, &["running"]);

    let abbrechen = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{id}/cancel"),
        serde_json::json!({}),
    );
    assert_eq!(abbrechen.status().as_u16(), 200);
    let zustand = warte_auf_zustand(&server, &cookie, &id, &["cancelled"]);
    assert_eq!(zustand, "cancelled");
    server.stoppen();
}

#[test]
fn hoechstens_vier_gleichzeitige_kinder() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);
    let mut ids = Vec::new();

    for _ in 0..4 {
        let antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"haengt"}),
        );
        assert_eq!(antwort.status().as_u16(), 202);
        ids.push(
            json_antwort(antwort)["run_id"]
                .as_str()
                .expect("run_id")
                .to_owned(),
        );
    }

    let fuenfter = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"haengt"}),
    );
    assert_eq!(fuenfter.status().as_u16(), 429);

    let _ = ids;
    alle_laufenden_abbrechen(&server, &cookie);
    server.stoppen();
}

// ---------- Abbruch, Fristablauf, neue Anmeldung ----------

#[test]
fn client_abbruch_waehrend_start_zaehlt_und_gibt_platz_frei() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let tor = home.join("start-tor");
    let mut server = server_starten(
        &daten,
        &home,
        &[
            (
                "KALNOR_CLAUDE_BIN",
                fakeclaude_bin().to_str().expect("Pfad"),
            ),
            ("KALNOR_WEB_TEST_START_GATE", tor.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);
    let koerper = serde_json::json!({
        "backend": "claude",
        "cwd": cwd.to_string_lossy(),
        "prompt": "haengt"
    })
    .to_string();
    let strom = roh_post_ohne_antwort(server.port, "/api/runs", &cookie, &koerper);
    // Erst trennen, wenn der Server den Start angenommen hat: Dann steht das Kind mit seinen
    // ersten Ereignissen im Ledger am Tor vor der Lauf-ID-Zeile, und der Server wartet auf
    // sie. Ein frueher getrennter Client kann die Anfrage unbearbeitet verwerfen lassen (kein
    // Lauf, kein Platz); dann pruefte der Test nichts und wartete vergeblich auf den Lauf.
    let id = warte_auf_lauf_vor_dem_anlegen(&daten).as_str().to_owned();
    drop(strom);
    // Das Tor erst oeffnen, wenn der Server den Abbruch bemerkt und den Handler verworfen hat
    // (Audit `client_closed` ohne Lauf-ID): Dann liegt der Abbruch auch serverseitig sicher
    // vor der Lauf-ID, und die ID trifft auf einen Startpfad ohne Abnehmer.
    let audit = warte_auf_audit(&daten, "\"action\":\"client_closed\"");
    let getrennt: Vec<Value> = audit
        .lines()
        .filter_map(|zeile| serde_json::from_str::<Value>(zeile).ok())
        .filter(|zeile| zeile["action"] == "client_closed")
        .collect();
    assert_eq!(getrennt.len(), 1, "{audit}");
    assert!(getrennt[0].get("run_id").is_none(), "{audit}");
    fs::write(&tor, "").expect("Tor oeffnen");

    warte_auf_anzahl(&server, &cookie, 1);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    assert_eq!(liste[0]["run_id"], id.as_str());
    // Kein zweites `client_closed` mit Lauf-ID: Der Abbruch steht genau einmal im Audit.
    let audit = warte_auf_audit(&daten, &format!("\"run_id\":\"{id}\""));
    assert_eq!(audit.matches("\"action\":\"client_closed\"").count(), 1);

    for _ in 0..3 {
        let antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"haengt"}),
        );
        assert_eq!(antwort.status().as_u16(), 202);
    }

    let fuenfter = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"haengt"}),
    );
    assert_eq!(fuenfter.status().as_u16(), 429);

    let abbrechen = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{id}/cancel"),
        serde_json::json!({}),
    );
    assert_eq!(abbrechen.status().as_u16(), 200);
    let zustand = warte_auf_zustand(&server, &cookie, &id, &["cancelled"]);
    assert_eq!(zustand, "cancelled");
    // Der Platz wird erst frei, wenn der Server das Kind eingesammelt hat; das kann
    // nach dem Endzustand im Ledger sein.
    warte_auf_kind_ende(&daten, &id);

    let sechster = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"haengt"}),
    );
    assert_eq!(sechster.status().as_u16(), 202);
    alle_laufenden_abbrechen(&server, &cookie);
    server.stoppen();
}

/// Panikprobe fuer `LaeufeWache`: Der Test bricht ab, waehrend `kalnor run` seinen Lauf
/// noch nicht angelegt hat (Ereignisse im Ledger, aber noch kein Laufzustand). Der
/// Testhaken `KALNOR_WEB_TEST_START_HOLD` haelt den Start genau dort an, bis der
/// Waechter ihn abbricht; ohne Server, damit keine Startfrist den Halt vorher beendet.
/// Der Waechter muss auch diesen Prozess beenden und auf sein Ende warten, bevor der
/// Testordner verschwindet.
#[test]
fn laeufe_wache_beendet_lauf_vor_dem_anlegen() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut kind = None;
    let mut lauf = None;
    let probe = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _laeufe = LaeufeWache::neu(&daten);
        kind = Some(lauf_direkt_starten(
            &daten,
            &cwd,
            &home,
            &[("KALNOR_WEB_TEST_START_HOLD", "1")],
        ));
        lauf = Some(warte_auf_lauf_vor_dem_anlegen(&daten));
        panic!("Probe: Testpanik vor dem Anlegen des Laufs");
    }));
    assert!(probe.is_err(), "Probe ohne Panik");
    let status = kind
        .expect("Lauf gestartet")
        .wait()
        .expect("kalnor run einsammeln");
    let lauf = lauf.expect("Lauf vor dem Anlegen gesehen");
    let uebrig = prozesse_des_datenordners(&daten);
    assert!(
        uebrig.is_empty(),
        "Prozesse des Testordners ueberleben den Waechter: {uebrig:?}"
    );
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("Ledger");
    let zustand = ledger.zustand(&lauf).expect("Laufzustand").zustand;
    assert_eq!(zustand, "cancelled", "Lauf {lauf}, {status}");
}

/// Der Waechter signalisiert nur Prozesse, deren Umgebung zum Datenordner gehoert; die
/// Pruefung gilt dem Prozess hinter dem schon geoeffneten pidfd. Ein fremder Prozess (hier
/// einer ohne `KALNOR_DATA`, wie ein Nachfolger mit wiederverwendeter PID) bleibt unberuehrt.
#[test]
fn laeufe_wache_signalisiert_keine_fremden_prozesse() {
    let (_verzeichnis, daten, _cwd, _home) = neues_umfeld();
    let mut fremd = Command::new("sleep")
        .arg("30")
        .env_remove("KALNOR_DATA")
        .env("KALNOR_TEST_FREMD", "1")
        .spawn()
        .expect("fremden Prozess starten");
    let mut eigen = Command::new("sleep")
        .arg("30")
        .env("KALNOR_DATA", &daten)
        .spawn()
        .expect("eigenen Prozess starten");
    let fremd_pid = i32::try_from(fremd.id()).expect("PID");
    let eigen_pid = i32::try_from(eigen.id()).expect("PID");
    // Erst wenn das exec fertig ist, traegt /proc/<pid>/environ die Umgebung des Kindes;
    // davor die des Testprozesses oder nichts. Deshalb auf die eigene Umgebung jedes Kindes
    // warten.
    let ende = Instant::now() + FRIST;
    while !laeuft_im_datenordner(fremd_pid, &[b"KALNOR_TEST_FREMD=1".to_vec()])
        || !laeuft_im_datenordner(eigen_pid, &datenordner_eintraege(&daten))
    {
        assert!(Instant::now() < ende, "sleep startete nicht");
        thread::sleep(Duration::from_millis(10));
    }
    signalisiere_wenn_im_datenordner(fremd_pid, &daten, Signal::KILL);
    signalisiere_wenn_im_datenordner(eigen_pid, &daten, Signal::KILL);
    let status = eigen.wait().expect("eigenen Prozess einsammeln");
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(9)
    );
    assert!(
        fremd.try_wait().expect("fremden Prozess pruefen").is_none(),
        "fremder Prozess wurde signalisiert"
    );
    fremd.kill().expect("fremden Prozess beenden");
    fremd.wait().expect("fremden Prozess einsammeln");
}

/// Haengt ein Supervisor ueber die Frist hinaus, beendet der Waechter ihn per SIGKILL.
/// Dessen Lauf-cgroup bleibt dann ohne Aufraeumen zurueck; der Waechter muss sie per
/// `kalnor recover` entfernen, solange die PID-Datei noch da ist. Frist null: Der
/// Waechter sendet sofort SIGKILL, unabhaengig davon, wie schnell der Supervisor waere.
#[test]
fn laeufe_wache_raeumt_lauf_cgroup_nach_sigkill() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    // Netz fuer eine Panik vor dem eigentlichen Waechter; danach findet es nichts mehr.
    let _laeufe = LaeufeWache::neu(&daten);
    let mut kind = lauf_direkt_starten(&daten, &cwd, &home, &[]);
    let (lauf, pid) = warte_auf_laufendes_kind(&daten);
    assert!(pid.cgroup_pfad.exists(), "Lauf-cgroup fehlt");
    drop(LaeufeWache {
        daten: daten.clone(),
        frist: Duration::ZERO,
    });
    let status = kind.wait().expect("kalnor run einsammeln");
    assert!(!status.success(), "kalnor run endete regulaer: {status}");
    let uebrig = prozesse_des_datenordners(&daten);
    assert!(
        uebrig.is_empty(),
        "Prozesse des Testordners ueberleben den Waechter: {uebrig:?}"
    );
    assert!(
        !pid.cgroup_pfad.exists(),
        "Lauf-cgroup bleibt nach SIGKILL zurueck: {}",
        pid.cgroup_pfad.display()
    );
    assert!(
        !daten.join("pid").join(lauf.as_str()).exists(),
        "PID-Datei nach recover noch da"
    );
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("Ledger");
    assert_eq!(
        ledger.zustand(&lauf).expect("Laufzustand").zustand,
        "unknown"
    );
}

/// Startet `kalnor run` mit dem Claude-Fake direkt, ohne Server.
fn lauf_direkt_starten(daten: &Path, cwd: &Path, home: &Path, extra_env: &[(&str, &str)]) -> Child {
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .arg("run")
        .arg("--backend")
        .arg("claude")
        .arg("--cwd")
        .arg(cwd)
        .arg("--")
        .arg("haengt")
        .env("KALNOR_DATA", daten)
        .env("HOME", home)
        .env(
            "KALNOR_CONFIG",
            std::path::Path::new(home).join(".config/kalnor"),
        )
        .env("KALNOR_CLAUDE_BIN", fakeclaude_bin())
        .env(
            "KALNOR_HULL_RO",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata"),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (name, wert) in extra_env {
        befehl.env(name, wert);
    }
    befehl.spawn().expect("kalnor run starten")
}

/// Wartet, bis ein Lauf sein Kind gestartet hat (PID-Datei mit Kind), und liefert Lauf
/// und PID-Datei.
fn warte_auf_laufendes_kind(daten: &Path) -> (RunId, kalnor_runner::PidDatei) {
    let ende = Instant::now() + FRIST;
    loop {
        let gefunden = fs::read_dir(daten.join("pid"))
            .into_iter()
            .flatten()
            .flatten()
            .find_map(|eintrag| {
                let lauf = RunId::parse(eintrag.file_name().to_str()?).ok()?;
                let pid = kalnor_runner::PidDatei::lesen(&eintrag.path()).ok()?;
                (pid.kind_pid != 0).then_some((lauf, pid))
            });
        if let Some(gefunden) = gefunden {
            return gefunden;
        }
        assert!(Instant::now() < ende, "kein Lauf mit gestartetem Kind");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Wartet, bis ein Lauf Ereignisse im Ledger hat, und prueft, dass er noch keinen
/// Laufzustand hat (also vor `lauf.anlegen` steht).
fn warte_auf_lauf_vor_dem_anlegen(daten: &Path) -> RunId {
    let pfad = daten.join("ledger.sqlite");
    let ende = Instant::now() + FRIST;
    loop {
        if pfad.exists()
            && let Ok(ledger) = SqliteLedger::oeffnen(&pfad)
            && let Some(id) = ledger.lauf_ids().unwrap_or_default().into_iter().next()
        {
            assert!(
                ledger.zustand(&id).is_err(),
                "Lauf {id} ist schon angelegt; die Probe kam zu spaet"
            );
            return id;
        }
        assert!(Instant::now() < ende, "kein Lauf im Ledger");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Wartet auf die Audit-Zeile `child_exit` des Laufs; danach ist der Platz seines Kindes
/// im Laufzaehler frei.
pub(super) fn warte_auf_kind_ende(daten: &Path, id: &str) {
    let ende = Instant::now() + FRIST;
    loop {
        let eingesammelt = fs::read_to_string(audit_pfad(daten))
            .unwrap_or_default()
            .lines()
            .filter_map(|zeile| serde_json::from_str::<Value>(zeile).ok())
            .any(|zeile| {
                zeile["action"] == "child_exit"
                    && zeile["result"] == "eingesammelt"
                    && zeile["run_id"] == id
            });
        if eingesammelt {
            return;
        }
        assert!(
            Instant::now() < ende,
            "Kind von {id} wurde nicht eingesammelt"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// Wartet, bis mindestens `anzahl` Kinder eingesammelt sind (Audit-Zeilen `child_exit`),
/// fuer Tests, deren Fake-Kinder alle dieselbe Lauf-ID melden.
fn warte_auf_eingesammelte(daten: &Path, anzahl: usize) {
    let ende = Instant::now() + FRIST;
    loop {
        let eingesammelt = fs::read_to_string(audit_pfad(daten))
            .unwrap_or_default()
            .lines()
            .filter_map(|zeile| serde_json::from_str::<Value>(zeile).ok())
            .filter(|zeile| zeile["action"] == "child_exit" && zeile["result"] == "eingesammelt")
            .count();
        if eingesammelt >= anzahl {
            return;
        }
        assert!(
            Instant::now() < ende,
            "nur {eingesammelt} von {anzahl} Kindern eingesammelt"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// Bricht alle noch aktiven Laeufe ab; Laeufe ueberleben den Server bewusst,
/// ein Test darf deshalb keine haengenden Laeufe zuruecklassen.
fn alle_laufenden_abbrechen(server: &Server, cookie: &str) {
    let liste = json_antwort(get_cookie(server, cookie, "/api/runs"));
    let aktiv: Vec<String> = liste
        .as_array()
        .map(|laeufe| {
            laeufe
                .iter()
                .filter(|lauf| {
                    matches!(
                        lauf.get("state").and_then(Value::as_str),
                        Some("queued" | "starting" | "running" | "waiting_input")
                    )
                })
                .filter_map(|lauf| {
                    lauf.get("run_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    for id in &aktiv {
        let antwort = post_json(
            server,
            cookie,
            &format!("/api/runs/{id}/cancel"),
            serde_json::json!({}),
        );
        assert_eq!(antwort.status().as_u16(), 200, "Abbrechen von {id}");
    }
    for id in &aktiv {
        warte_auf_zustand(
            server,
            cookie,
            id,
            &["cancelled", "failed", "succeeded", "unknown"],
        );
    }
}

#[test]
fn fristablauf_beendet_kind_per_sigterm_ohne_prozessrest() {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let daten = verzeichnis.path().join("daten");
    let home = verzeichnis.path().join("home");
    let cwd = home.join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    let marker = verzeichnis.path().join("marker");
    let pid_datei = verzeichnis.path().join("pid");
    let skript = verzeichnis.path().join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s' \"$$\" > \"$FAKE_PID_FILE\"\nprintf START > \"$FAKE_MARKER\"\ntrap 'printf TERM > \"$FAKE_MARKER\"; exit 0' TERM\nwhile :; do sleep 1; done\n",
    );

    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_MARKER", marker.to_str().expect("Marker")),
            ("FAKE_PID_FILE", pid_datei.to_str().expect("PID")),
        ],
    );
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"test"}),
    );
    assert_eq!(antwort.status().as_u16(), 500);

    let ende = Instant::now() + FRIST;
    // Das Kind schreibt zuerst START und erst beim SIGTERM TERM.
    loop {
        if fs::read_to_string(&marker).is_ok_and(|inhalt| inhalt == "TERM") {
            break;
        }
        assert!(
            Instant::now() < ende,
            "Kind bekam kein SIGTERM (Marker: {:?})",
            fs::read_to_string(&marker).ok()
        );
        thread::sleep(Duration::from_millis(100));
    }

    let pid: i32 = fs::read_to_string(&pid_datei)
        .expect("PID-Datei")
        .trim()
        .parse()
        .expect("PID");
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let ende = Instant::now() + FRIST;
    while proc.exists() {
        assert!(Instant::now() < ende, "Prozess {pid} blieb bestehen");
        thread::sleep(Duration::from_millis(100));
    }
    server.stoppen();
}

#[test]
fn web_anmeldung_erzeugt_neues_token() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let _cookie = anmelden(&server);

    let url = web_anmeldung(&daten, &home);
    let rest = url
        .strip_prefix("http://kalnor.localhost:")
        .expect("URL-Praefix");
    let (_port, query) = rest.split_once('/').expect("Schraegstrich");
    let neues_token = query
        .strip_prefix("login?token=")
        .expect("Token-Praefix")
        .to_owned();

    let alt = get(&server, &format!("/login?token={}", server.token));
    assert_eq!(alt.status().as_u16(), 401);

    let erste = get(&server, &format!("/login?token={neues_token}"));
    assert_eq!(erste.status().as_u16(), 303);
    let zweite = get(&server, &format!("/login?token={neues_token}"));
    assert_eq!(zweite.status().as_u16(), 401);
    server.stoppen();
}

#[test]
fn web_anmeldung_ohne_server_endet_mit_exit_1() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let (code, stderr) = web_anmeldung_ergebnis(&daten, &home);
    assert_eq!(code, 1);
    assert!(stderr.contains("kalnor web"), "Meldung: {stderr}");
}

#[test]
fn nul_in_feldern_ergibt_400() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let faelle = vec![
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"a\u{0}b"}),
        serde_json::json!({"backend":"claude","cwd": format!("{}\u{0}", cwd.display()),"prompt":"hallo"}),
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"hallo","model":"m\u{0}"}),
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"hallo","access":"lesen\u{0}"}),
    ];
    for formular in faelle {
        let antwort = post_json(&server, &cookie, "/api/runs", formular);
        assert_eq!(antwort.status().as_u16(), 400);
    }
    server.stoppen();
}

#[test]
fn chunked_body_ueber_limit_ergibt_413() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let koerper = serde_json::json!({
        "backend": "claude",
        "cwd": cwd.to_string_lossy(),
        "prompt": "x".repeat(70_000)
    })
    .to_string();
    let roh = format!(
        "POST /api/runs HTTP/1.1\r\nHost: kalnor.localhost:{}\r\nCookie: {}\r\n\
         X-Kalnor: 1\r\nOrigin: http://kalnor.localhost:{}\r\n\
         Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n\
         Connection: close\r\n\r\n{:X}\r\n{}\r\n0\r\n\r\n",
        server.port,
        cookie,
        server.port,
        koerper.len(),
        koerper
    );
    let (status, _kopf) = roh_anfrage(server.port, &roh);
    assert_eq!(status, 413);
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("\"status\":413"));
    server.stoppen();
}

#[test]
fn audit_enthaelt_nie_den_prompt_bei_fehlstart() {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let daten = verzeichnis.path().join("daten");
    let home = verzeichnis.path().join("home");
    let cwd = home.join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    let skript = verzeichnis.path().join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprompt=\"\"\nfor arg in \"$@\"; do\n  prompt=\"$arg\"\ndone\nprintf '%s\\n' \"$prompt\" >&2\nexit 1\n",
    );

    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad"))],
    );
    let cookie = anmelden(&server);
    let markant = "MARKANT-PROMPT-0c2b7a9f";
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt": markant}),
    );
    assert_eq!(antwort.status().as_u16(), 500);

    let audit = warte_auf_audit(&daten, "unerwartete Ausgabe");
    assert!(!audit.contains(markant), "Prompt im Audit");
    server.stoppen();
}

#[test]
fn audit_enthaelt_nie_den_prompt_nach_start() {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let daten = verzeichnis.path().join("daten");
    let home = verzeichnis.path().join("home");
    let cwd = home.join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    let skript = verzeichnis.path().join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nprompt=\"\"\nfor arg in \"$@\"; do\n  prompt=\"$arg\"\ndone\nprintf '%s\\n' \"$prompt\" >&2\nexit 0\n",
    );

    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad"))],
    );
    let cookie = anmelden(&server);
    let markant = "MARKANT-PROMPT-8f1e2d04";
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt": markant}),
    );
    assert_eq!(antwort.status().as_u16(), 202);

    let audit = warte_auf_audit(&daten, "\"action\":\"started_at\"");
    assert!(!audit.contains(markant), "Prompt im Audit");
    server.stoppen();
}

#[test]
fn drosselung_der_401_audits() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    for _ in 0..70 {
        let antwort = get(&server, "/");
        assert_eq!(antwort.status().as_u16(), 401);
    }
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    let zeilen = audit
        .lines()
        .filter(|zeile| zeile.contains("\"reason\":\"Not signed in\""))
        .count();
    assert_eq!(zeilen, 60, "zu viele oder zu wenige 401-Zeilen");
    assert!(!audit.contains("unterdrueckt"));
    server.stoppen();
}

// ---------- R15: Schreiben, Folgeaufträge, Kennzahlen ----------

pub(super) fn argumente_zeilen(pfad: &Path) -> Vec<String> {
    fs::read_to_string(pfad)
        .expect("Argumente")
        .lines()
        .map(str::to_owned)
        .collect()
}

pub(super) fn zeilen_enthalten_paar(zeilen: &[String], links: &str, rechts: &str) -> bool {
    zeilen
        .windows(2)
        .any(|paar| paar[0] == links && paar[1] == rechts)
}

pub(super) fn lauf_in_zustand(speicher: &SqliteLedger, run_id: &RunId, ziel: &str) {
    let lease = speicher
        .lease_uebernehmen(run_id, "web-test", 60_000)
        .expect("Lease");
    let epoche = lease.epoche;
    let mut revision = 0;
    let schritte: &[&str] = if ziel == "running" {
        &["starting", "running"]
    } else {
        &["starting", "running", ziel]
    };
    for nach in schritte {
        revision = speicher
            .uebergang(run_id, nach, revision, epoche, "web-test")
            .expect("uebergang");
    }
    let zustand = speicher.zustand(run_id).expect("state");
    assert_eq!(zustand.zustand, ziel);
}

pub(super) fn run_started_anhaengen(
    speicher: &SqliteLedger,
    run_id: &RunId,
    backend: &str,
    session: Option<&str>,
    modell: Option<&str>,
    cwd: &Path,
) {
    run_started_mit_mcp(speicher, run_id, backend, session, modell, cwd, None);
}

pub(super) fn run_started_mit_mcp(
    speicher: &SqliteLedger,
    run_id: &RunId,
    backend: &str,
    session: Option<&str>,
    modell: Option<&str>,
    cwd: &Path,
    mcp: Option<Vec<String>>,
) {
    speicher
        .anhaengen(
            run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-08T10:00:00.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::RunStarted(LaufGestartet {
                    server: None,
                    server_kind: None,
                    mcp,
                    mcp_write: None,
                    allow_risk: None,
                    skills: None,
                    reasoning: None,
                    backend: backend.to_owned(),
                    session_id: session
                        .map_or(Wert::Unbekannt, |wert| Wert::Bekannt(wert.to_owned())),
                    model: modell.map_or(Wert::Unbekannt, |wert| Wert::Bekannt(wert.to_owned())),
                    cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                    workcopy_id: None,
                    effort: None,
                }),
            },
        )
        .expect("run_started");
}

pub(super) fn task_submitted_anhaengen(
    speicher: &SqliteLedger,
    run_id: &RunId,
    prompt: &str,
    vorgaenger: Option<&str>,
) {
    speicher
        .anhaengen(
            run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-08T10:00:01.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::TaskSubmitted(AuftragEingereicht {
                    prompt: prompt.to_owned(),
                    parent_run_id: vorgaenger.map(str::to_owned),
                    access: None,
                }),
            },
        )
        .expect("task_submitted");
}

fn task_submitted_anhaengen_mit_zugriff(
    speicher: &SqliteLedger,
    run_id: &RunId,
    prompt: &str,
    zugriff: Option<ZugriffArt>,
) {
    speicher
        .anhaengen(
            run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-08T10:00:01.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::TaskSubmitted(AuftragEingereicht {
                    prompt: prompt.to_owned(),
                    parent_run_id: None,
                    access: zugriff,
                }),
            },
        )
        .expect("task_submitted");
}

fn whiteout_anlegen(pfad: &Path) {
    if let Some(eltern) = pfad.parent() {
        fs::create_dir_all(eltern).expect("Whiteout-Eltern");
    }
    mknodat(
        CWD,
        pfad,
        FileType::CharacterDevice,
        Mode::from_raw_mode(0o600),
        0,
    )
    .expect("Whiteout mknod");
}

pub(super) fn opaque_markieren(pfad: &Path) {
    setxattr(pfad, "user.overlay.opaque", b"y", XattrFlags::empty()).expect("opaque");
}

pub(super) fn arbeitskopie_run_anlegen(daten: &Path, cwd: &Path, run_id: &RunId) -> Arbeitskopie {
    let session = "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let ak = Arbeitskopie::anlegen(daten, session, cwd).expect("Arbeitskopie");
    let speicher = ledger_direkt(daten);
    speicher.anlegen(run_id).expect("anlegen");
    lauf_in_zustand(&speicher, run_id, "succeeded");
    run_started_anhaengen(&speicher, run_id, "deepseek", Some(session), None, cwd);
    task_submitted_anhaengen(&speicher, run_id, "test", None);
    drop(speicher);
    ak
}

pub(super) fn eintrag_art(wert: &Value, pfad: &str) -> Option<String> {
    wert["entries"]
        .as_array()?
        .iter()
        .find(|eintrag| eintrag["path"] == pfad)
        .and_then(|eintrag| eintrag["kind"].as_str())
        .map(str::to_owned)
}

fn eintrag_typ(wert: &Value, pfad: &str) -> Option<String> {
    wert["entries"]
        .as_array()?
        .iter()
        .find(|eintrag| eintrag["path"] == pfad)
        .and_then(|eintrag| eintrag["type"].as_str())
        .map(str::to_owned)
}

fn usage_anhaengen(
    speicher: &SqliteLedger,
    run_id: &RunId,
    input: u64,
    output: u64,
    cache_read: u64,
    reasoning: u64,
    duration_ms: Option<u64>,
) {
    speicher
        .anhaengen(
            run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-08T10:00:02.000Z".to_owned(),
                actor_id: "runner".to_owned(),
                payload: Payload::Usage(Nutzung {
                    input_tokens: Wert::Bekannt(input),
                    output_tokens: Wert::Bekannt(output),
                    cache_read_tokens: Wert::Bekannt(cache_read),
                    cache_write_tokens: Wert::Unbekannt,
                    reasoning_tokens: Wert::Bekannt(reasoning),
                    cost_micro_usd: Wert::Unbekannt,
                    models: vec!["testmodell".to_owned()],
                    provider: "local".to_owned(),
                    provider_request_id: Wert::Unbekannt,
                    raw: serde_json::json!({}),
                    duration_ms: duration_ms.map(Wert::Bekannt),
                }),
            },
        )
        .expect("usage");
}

#[test]
fn zugriffsstufen_werden_je_backend_auf_argumente_abgebildet() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let argumente = home.join("argumente.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);

    // Alle Backends bekommen dieselbe Stufe als `--access`; die Projektion auf
    // Werkzeuge macht `kalnor run`, nicht der Web-Server.
    let mut gestartet = 0;
    for backend in ["claude", "codex", "deepseek", "kimi", "local"] {
        for stufe in ["none", "read", "write", "exec"] {
            // Der Platz des vorigen Kindes wird erst frei, wenn der Server es eingesammelt
            // hat; ohne dieses Warten liefen unter Last bis zu vier Plaetze voll (429).
            warte_auf_eingesammelte(&daten, gestartet);
            let antwort = post_json(
                &server,
                &cookie,
                "/api/runs",
                serde_json::json!({"backend": backend, "cwd": cwd.to_string_lossy(), "prompt": "test", "access": stufe}),
            );
            assert_eq!(antwort.status().as_u16(), 202, "{backend} {stufe}");
            gestartet += 1;
            let zeilen = argumente_zeilen(&argumente);
            assert!(
                zeilen_enthalten_paar(&zeilen, "--access", stufe),
                "{backend} {stufe}: {zeilen:?}"
            );
            for alt in ["--tools", "--allow", "--sandbox", "--read-sandbox"] {
                assert!(
                    !zeilen.iter().any(|zeile| zeile == alt),
                    "{backend} {stufe}: {alt}"
                );
            }
        }
    }
    server.stoppen();
}

#[test]
fn folge_lehnt_unbekannte_stufe_ab() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000001").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(
        &speicher,
        &run_id,
        "claude",
        Some("sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        None,
        &cwd,
    );
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/follow-up", run_id.as_str()),
        serde_json::json!({"prompt": "test", "access": "unknown"}),
    );
    assert_eq!(antwort.status().as_u16(), 400);
    server.stoppen();
}

#[test]
fn folge_mit_ungueltiger_oder_unbekannter_id() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let ungueltig = post_json(
        &server,
        &cookie,
        "/api/runs/nicht-gueltig/follow-up",
        serde_json::json!({"prompt": "test"}),
    );
    assert_eq!(ungueltig.status().as_u16(), 400);

    let unbekannt = post_json(
        &server,
        &cookie,
        "/api/runs/run_00000000000000000000000000000009/follow-up",
        serde_json::json!({"prompt": "test"}),
    );
    assert_eq!(unbekannt.status().as_u16(), 404);
    server.stoppen();
}

#[test]
fn folge_ohne_x_kalnor_403() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = agent()
        .post(
            server
                .pfad_url("/api/runs/run_00000000000000000000000000000009/follow-up")
                .as_str(),
        )
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .send("{\"prompt\":\"test\"}")
        .expect("POST ohne X-Kalnor");
    assert_eq!(antwort.status().as_u16(), 403);
    server.stoppen();
}

#[test]
fn folge_auf_laufenden_lauf_409() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000002").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "running");
    run_started_anhaengen(
        &speicher,
        &run_id,
        "claude",
        Some("sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        None,
        &cwd,
    );
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/follow-up", run_id.as_str()),
        serde_json::json!({"prompt": "test"}),
    );
    assert_eq!(antwort.status().as_u16(), 409);
    server.stoppen();
}

#[test]
fn folge_ohne_session_409() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000003").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(&speicher, &run_id, "claude", None, None, &cwd);
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/follow-up", run_id.as_str()),
        serde_json::json!({"prompt": "test"}),
    );
    assert_eq!(antwort.status().as_u16(), 409);
    server.stoppen();
}

#[test]
fn provider_folge_braucht_sitzungsdatei_und_kind_exit_2_ist_konflikt() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_000000000000000000000000000000ab").expect("RunId");
    let session = "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(&speicher, &run_id, "deepseek", Some(session), None, &cwd);
    drop(speicher);
    let skript = home.join("nicht-fortsetzbar.sh");
    fs::write(&skript, "#!/bin/sh\necho Sitzung fehlt >&2\nexit 2\n").expect("Skript");
    fs::set_permissions(&skript, fs::Permissions::from_mode(0o700)).expect("Rechte");
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad"))],
    );
    let cookie = anmelden(&server);
    let detail_pfad = format!("/api/runs/{run_id}");
    let folge_pfad = format!("{detail_pfad}/follow-up");
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, &detail_pfad))["resumable"],
        false
    );
    let antwort = post_json(
        &server,
        &cookie,
        &folge_pfad,
        serde_json::json!({"prompt": "weiter"}),
    );
    assert_eq!(antwort.status().as_u16(), 409);
    assert_eq!(json_antwort(antwort)["reason"], "not_resumable");
    fs::create_dir_all(daten.join("sessions")).expect("Sitzungen");
    fs::write(daten.join("sessions").join(format!("{session}.json")), "{}").expect("Sitzung");
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, &detail_pfad))["resumable"],
        true
    );
    let antwort = post_json(
        &server,
        &cookie,
        &folge_pfad,
        serde_json::json!({"prompt": "weiter"}),
    );
    assert_eq!(antwort.status().as_u16(), 409);
    assert_eq!(json_antwort(antwort)["reason"], "not_resumable");
    server.stoppen();
}

#[test]
fn folge_startet_mit_resume_und_folgt_auf() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000004").expect("RunId");
    let session = "sess_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(
        &speicher,
        &run_id,
        "claude",
        Some(session),
        Some("claude-haiku-5-5"),
        &cwd,
    );
    drop(speicher);

    let argumente = home.join("folge-argumente.txt");
    let skript = home.join("fake-folge.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nprintf 'run: run_00000000000000000000000000000005\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/follow-up", run_id.as_str()),
        serde_json::json!({"prompt": "zweiter auftrag", "access": "write"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let neue_id = json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    assert_ne!(neue_id, run_id.as_str());

    let zeilen = argumente_zeilen(&argumente);
    assert!(zeilen_enthalten_paar(&zeilen, "--resume", session));
    assert!(zeilen_enthalten_paar(&zeilen, "--follows", run_id.as_str()));
    assert!(zeilen_enthalten_paar(&zeilen, "--backend", "claude"));
    assert!(zeilen_enthalten_paar(
        &zeilen,
        "--model",
        "claude-haiku-5-5"
    ));
    assert!(zeilen_enthalten_paar(&zeilen, "--access", "write"));
    assert!(!zeilen.iter().any(|zeile| zeile == "--allow"));
    server.stoppen();
}

#[test]
fn folge_und_warteschlange_bleiben_im_adressierten_zweig() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let wurzel = RunId::parse("run_000000000000000000000000000000a0").unwrap();
    let a = RunId::parse("run_000000000000000000000000000000a1").unwrap();
    let b = RunId::parse("run_000000000000000000000000000000a2").unwrap();
    let a2 = RunId::parse("run_000000000000000000000000000000a3").unwrap();
    let session_a = "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let session_b = "sess_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let speicher = ledger_direkt(&daten);
    for (id, session, prompt, eltern) in [
        (
            &wurzel,
            "sess_cccccccccccccccccccccccccccccccc",
            "WURZEL",
            None,
        ),
        (&a, session_a, "ZWEIG_A", Some(wurzel.as_str())),
        (&b, session_b, "ZWEIG_B", Some(wurzel.as_str())),
    ] {
        speicher.anlegen(id).unwrap();
        lauf_in_zustand(&speicher, id, "succeeded");
        run_started_anhaengen(
            &speicher,
            id,
            "claude",
            Some(session),
            Some("claude-haiku-5-5"),
            &cwd,
        );
        task_submitted_anhaengen(&speicher, id, prompt, eltern);
    }
    let (mut server, argumente, eingabe) = folge_testserver(&daten, &home);
    let cookie = anmelden(&server);
    let posten = |id: &RunId, auftrag| {
        post_status(
            &server,
            &cookie,
            &format!("/api/runs/{id}/follow-up"),
            auftrag,
        )
    };
    let zweig = |id: &RunId| {
        json_antwort(get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{wurzel}?branch={id}"),
        ))
    };
    for (id, session) in [(&a, session_a), (&b, session_b)] {
        assert_eq!(
            zweig(id)["conversation"],
            serde_json::json!([wurzel.as_str(), id.as_str()])
        );
        let (status, antwort) = posten(id, serde_json::json!({"prompt":"Weiter"}));
        assert_eq!(status, 202, "{antwort}");
        let args = argumente_zeilen(&argumente);
        assert!(
            zeilen_enthalten_paar(&args, "--resume", session),
            "{args:?}"
        );
        assert!(
            zeilen_enthalten_paar(&args, "--follows", id.as_str()),
            "{args:?}"
        );
    }
    let (status, antwort) = posten(
        &a,
        serde_json::json!({"prompt":"Wechsel","backend":"deepseek"}),
    );
    assert_eq!(status, 202, "{antwort}");
    let args = argumente_zeilen(&argumente);
    assert!(!args.iter().any(|arg| arg == "--resume"));
    assert!(zeilen_enthalten_paar(&args, "--follows", a.as_str()));
    let stdin = fs::read_to_string(&eingabe).unwrap();
    assert!(
        stdin.contains("WURZEL") && stdin.contains("ZWEIG_A") && !stdin.contains("ZWEIG_B"),
        "{stdin}"
    );

    // Beim Wiederholen bleibt nur der Vorgaenger im Kontext.
    let (status, antwort) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{a}/fork"),
        serde_json::json!({"prompt":"Erneut"}),
    );
    assert_eq!(status, 202, "{antwort}");
    assert_eq!(antwort["parent_run_id"], wurzel.as_str());
    let stdin = fs::read_to_string(&eingabe).unwrap();
    assert!(
        stdin.contains("WURZEL") && !stdin.contains("ZWEIG_"),
        "{stdin}"
    );

    speicher.anlegen(&a2).unwrap();
    lauf_in_zustand(&speicher, &a2, "running");
    run_started_anhaengen(
        &speicher,
        &a2,
        "claude",
        Some(session_a),
        Some("claude-haiku-5-5"),
        &cwd,
    );
    task_submitted_anhaengen(&speicher, &a2, "LAUF_A2", Some(a.as_str()));
    let (status, queue) = posten(&a, serde_json::json!({"prompt":"Weiter A2","enqueue":true}));
    assert_eq!(status, 202, "{queue}");
    assert_eq!(queue["queued_items"][0]["target_run_id"], a2.as_str());
    for formular in [
        serde_json::json!({"prompt":"Weiter B","enqueue":true}),
        serde_json::json!({"prompt":"Sofort B","interrupt":true}),
    ] {
        let (status, antwort) = posten(&b, formular);
        assert_eq!(status, 409, "{antwort}");
        assert_eq!(antwort["reason"], "queue_other_branch");
    }
    assert_eq!(zweig(&b)["queued"], serde_json::json!([]));
    assert_eq!(zweig(&a)["queued"], queue["queued_items"]);
    let stand = speicher.zustand(&a2).unwrap();
    speicher
        .uebergang(&a2, "succeeded", stand.revision, stand.epoche, "web-test")
        .unwrap();
    let eintrag = &queue["queue_id"];
    let pfad = format!("/api/chains/{wurzel}/queue/{eintrag}/now");
    // Ein fehlgeschlagener Start darf den eingereihten Auftrag nicht verlieren.
    let skript = home.join("fake-folge-wechsel.sh");
    let pausiert = home.join("pausiert");
    fs::rename(&skript, &pausiert).unwrap();
    assert_eq!(
        post_status(&server, &cookie, &pfad, serde_json::json!({})).0,
        500
    );
    fs::rename(&pausiert, &skript).unwrap();
    assert_eq!(zweig(&a)["queued"], queue["queued_items"]);

    // Ein Fork nach dem Einreihen hat eine eigene Session und darf weder
    // der Vorgaenger noch das Resume-Ziel des wartenden Auftrags werden.
    let fork = RunId::parse("run_000000000000000000000000000000a4").unwrap();
    speicher.anlegen(&fork).unwrap();
    lauf_in_zustand(&speicher, &fork, "succeeded");
    run_started_anhaengen(
        &speicher,
        &fork,
        "claude",
        Some(session_b),
        Some("claude-haiku-5-5"),
        &cwd,
    );
    task_submitted_anhaengen(&speicher, &fork, "SPAETER_FORK", Some(a2.as_str()));
    let (status, antwort) = post_status(&server, &cookie, &pfad, serde_json::json!({}));
    assert_eq!(status, 202, "{antwort}");
    let args = argumente_zeilen(&argumente);
    assert!(
        zeilen_enthalten_paar(&args, "--follows", a2.as_str()),
        "{args:?}"
    );
    assert!(
        zeilen_enthalten_paar(&args, "--resume", session_a),
        "{args:?}"
    );
    server.stoppen();
}

#[test]
fn laeufe_und_detail_zeigen_vorgaenger_fortsetzbar_und_kette() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let wurzel = RunId::parse("run_00000000000000000000000000000006").expect("Wurzel");
    let kind = RunId::parse("run_00000000000000000000000000000007").expect("Kind");
    let enkel = RunId::parse("run_00000000000000000000000000000008").expect("Enkel");
    let session = "sess_cccccccccccccccccccccccccccccccc";
    let speicher = ledger_direkt(&daten);
    for run_id in [&wurzel, &kind, &enkel] {
        speicher.anlegen(run_id).expect("anlegen");
        lauf_in_zustand(&speicher, run_id, "succeeded");
        run_started_anhaengen(&speicher, run_id, "claude", Some(session), None, &cwd);
    }
    task_submitted_anhaengen(&speicher, &wurzel, "wurzel", None);
    task_submitted_anhaengen(&speicher, &kind, "kind", Some(wurzel.as_str()));
    task_submitted_anhaengen(&speicher, &enkel, "enkel", Some(kind.as_str()));
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let detail = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", enkel.as_str()),
    ));
    assert_eq!(detail["predecessor"], serde_json::json!(kind.as_str()));
    assert_eq!(detail["resumable"], true);
    assert_eq!(
        detail["conversation"],
        serde_json::json!([wurzel.as_str(), kind.as_str(), enkel.as_str()])
    );

    for id in [&wurzel, &kind] {
        let anderer = json_antwort(get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{}", id.as_str()),
        ));
        assert_eq!(anderer["conversation"], detail["conversation"]);
    }
    let zweig = RunId::parse("run_00000000000000000000000000000009").unwrap();
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&zweig).unwrap();
    lauf_in_zustand(&speicher, &zweig, "succeeded");
    run_started_anhaengen(&speicher, &zweig, "claude", Some(session), None, &cwd);
    task_submitted_anhaengen(&speicher, &zweig, "zweig", Some(kind.as_str()));
    drop(speicher);
    for id in [&wurzel, &kind, &enkel, &zweig] {
        let anderer = json_antwort(get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{}", id.as_str()),
        ));
        // Ein direkt adressiertes Blatt bleibt auch nach einem Fork sichtbar.
        let ziel = if id == &enkel { &enkel } else { &zweig };
        assert_eq!(
            anderer["conversation"],
            serde_json::json!([wurzel.as_str(), kind.as_str(), ziel.as_str()])
        );
    }

    let liste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let eintrag = liste
        .as_array()
        .expect("Laufliste")
        .iter()
        .find(|lauf| lauf["run_id"] == enkel.as_str())
        .expect("Enkel-Eintrag");
    assert_eq!(eintrag["predecessor"], serde_json::json!(kind.as_str()));
    assert_eq!(eintrag["resumable"], true);
    server.stoppen();
}

#[test]
fn tokens_kennzahlen_mit_und_ohne_dauer() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mit_dauer = RunId::parse("run_0000000000000000000000000000000a").expect("Mit Dauer");
    let ohne_dauer = RunId::parse("run_0000000000000000000000000000000b").expect("Ohne Dauer");
    let speicher = ledger_direkt(&daten);
    for run_id in [&mit_dauer, &ohne_dauer] {
        speicher.anlegen(run_id).expect("anlegen");
        lauf_in_zustand(&speicher, run_id, "succeeded");
        run_started_anhaengen(
            &speicher,
            run_id,
            "local",
            Some("sess_dddddddddddddddddddddddddddddddd"),
            Some("qwen3-coder"),
            &cwd,
        );
    }
    usage_anhaengen(&speicher, &mit_dauer, 10, 40, 5, 3, Some(2000));
    usage_anhaengen(&speicher, &mit_dauer, 20, 60, 7, 4, Some(2000));
    usage_anhaengen(&speicher, &ohne_dauer, 10, 30, 0, 0, None);
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let detail = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", mit_dauer.as_str()),
    ));
    assert_eq!(
        detail["tokens"]["input"],
        serde_json::json!({"known": 30, "unknown": 0})
    );
    assert_eq!(
        detail["tokens"]["cache_read"],
        serde_json::json!({"known": 12, "unknown": 0})
    );
    assert_eq!(
        detail["tokens"]["output"],
        serde_json::json!({"known": 100, "unknown": 0})
    );
    assert_eq!(
        detail["tokens"]["reasoning"],
        serde_json::json!({"known": 7, "unknown": 0})
    );
    assert_eq!(detail["tokens"]["requests"], serde_json::json!(2));
    assert_eq!(detail["tokens"]["output_per_s"], serde_json::json!(25.0));

    let ohne = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", ohne_dauer.as_str()),
    ));
    assert_eq!(ohne["tokens"]["requests"], serde_json::json!(1));
    assert_eq!(ohne["tokens"]["output_per_s"], Value::Null);
    server.stoppen();
}

#[test]
fn folge_audit_enthaelt_vorgaenger_und_zugriff_ohne_prompt() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_0000000000000000000000000000000c").expect("RunId");
    let session = "sess_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(&speicher, &run_id, "claude", Some(session), None, &cwd);
    drop(speicher);

    let skript = home.join("fake-folge-audit.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf 'run: run_0000000000000000000000000000000d\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad"))],
    );
    let cookie = anmelden(&server);
    let markant = "FOLGE-PROMPT-GEHEIM-4a1c";
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/follow-up", run_id.as_str()),
        serde_json::json!({"prompt": markant, "access": "write"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);

    let audit = warte_auf_audit(&daten, "\"predecessor\"");
    assert!(audit.contains("\"predecessor\""));
    assert!(audit.contains(run_id.as_str()));
    assert!(audit.contains("\"access\":\"write\""));
    assert!(!audit.contains(markant), "Prompt im Audit");
    server.stoppen();
}

#[test]
fn schreibstart_steht_mit_zugriff_im_audit() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let skript = home.join("fake-schreibstart.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf 'run: run_0000000000000000000000000000000e\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad"))],
    );
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend": "claude", "cwd": cwd.to_string_lossy(), "prompt": "schreibe", "access": "write"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);

    let audit = warte_auf_audit(&daten, "\"access\":\"write\"");
    assert!(audit.contains("\"action\":\"started_at\""));
    assert!(audit.contains("\"access\":\"write\""));
    server.stoppen();
}

// ---------- R16: Aenderungen der Arbeitsflaeche ----------

#[test]
fn aenderungen_liste_und_diff_folgen_den_festgelegten_formen() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::create_dir_all(cwd.join("unter")).expect("unter");
    fs::write(cwd.join("index.html"), "<p>alt</p>\n").expect("index.html");
    fs::write(cwd.join("unter").join("alt.txt"), "alt\n").expect("alt.txt");
    let run_id = RunId::parse("run_00000000000000000000000000000020").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);

    fs::create_dir_all(ak.oben().join("unter")).expect("oben/unter");
    fs::write(ak.oben().join("neu.txt"), "neu\n").expect("neu.txt");
    fs::write(ak.oben().join("index.html"), "<p>neu</p>\n").expect("index.html");
    whiteout_anlegen(&ak.oben().join("unter").join("alt.txt"));

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let wert = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes", run_id.as_str()),
    ));
    assert_eq!(wert["working_copy"], serde_json::json!(true));
    assert_eq!(
        wert["base_display"],
        serde_json::json!(cwd.to_string_lossy())
    );
    assert_eq!(wert["truncated"], serde_json::json!(false));
    assert_eq!(eintrag_art(&wert, "neu.txt"), Some("new".to_owned()));
    assert_eq!(eintrag_typ(&wert, "neu.txt"), Some("file".to_owned()));
    assert_eq!(eintrag_art(&wert, "index.html"), Some("changed".to_owned()));
    assert_eq!(
        eintrag_art(&wert, "unter/alt.txt"),
        Some("deleted".to_owned())
    );
    assert_eq!(wert["summary"]["new"], serde_json::json!(1));
    assert_eq!(wert["summary"]["changed"], serde_json::json!(1));
    assert_eq!(wert["summary"]["deleted"], serde_json::json!(1));

    let diff = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes/diff?path=index.html", run_id.as_str()),
    ));
    assert_eq!(diff["path"], serde_json::json!("index.html"));
    assert_eq!(diff["kind"], serde_json::json!("changed"));
    assert_eq!(diff["binary"], serde_json::json!(false));
    assert_eq!(diff["too_large"], serde_json::json!(false));
    let zeilen = diff["hunks"][0]["lines"].as_array().expect("Zeilen");
    assert!(
        zeilen
            .iter()
            .any(|zeile| zeile["kind"] == "-" && zeile["text"] == "<p>alt</p>")
    );
    assert!(
        zeilen
            .iter()
            .any(|zeile| zeile["kind"] == "+" && zeile["text"] == "<p>neu</p>")
    );
    server.stoppen();
}

#[test]
fn rechteaenderung_steht_in_liste_und_diff() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("start.sh"), "echo test\n").expect("Basis");
    fs::set_permissions(cwd.join("start.sh"), fs::Permissions::from_mode(0o644))
        .expect("Basisrechte");
    let run_id = RunId::parse("run_000000000000000000000000000000ac").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("start.sh"), "echo test\n").expect("Oben");
    fs::set_permissions(
        ak.oben().join("start.sh"),
        fs::Permissions::from_mode(0o755),
    )
    .expect("Rechte");
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let pfad = format!("/api/runs/{run_id}/changes");
    let liste = json_antwort(get_cookie(&server, &cookie, &pfad));
    let rechte = serde_json::json!({"old": "644", "new": "755"});
    assert_eq!(liste["entries"][0]["kind"], "changed");
    assert_eq!(liste["entries"][0]["permissions"], rechte);
    assert_eq!(liste["state_hash"].as_str().expect("Stand").len(), 64);
    let diff = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("{pfad}/diff?path=start.sh"),
    ));
    assert_eq!(diff["permissions"], rechte);
    server.stoppen();
}

#[test]
fn aenderungen_ohne_arbeitskopie_melden_false() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000021").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(
        &speicher,
        &run_id,
        "claude",
        Some("sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        None,
        &cwd,
    );
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let wert = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes", run_id.as_str()),
    ));
    assert_eq!(wert["working_copy"], serde_json::json!(false));
    assert_eq!(wert["base_display"], serde_json::Value::Null);
    assert_eq!(wert["entries"], serde_json::json!([]));
    server.stoppen();
}

#[test]
fn aenderungen_erkennen_opaque_ordner() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::create_dir_all(cwd.join("opak")).expect("opak");
    fs::write(cwd.join("opak").join("alt.txt"), "alt\n").expect("old");
    let run_id = RunId::parse("run_00000000000000000000000000000024").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::create_dir_all(ak.oben().join("opak")).expect("oben/opak");
    opaque_markieren(&ak.oben().join("opak"));
    fs::write(ak.oben().join("opak").join("neu.txt"), "neu\n").expect("new");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let wert = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes", run_id.as_str()),
    ));
    assert_eq!(
        eintrag_art(&wert, "opak/alt.txt"),
        Some("deleted".to_owned())
    );
    assert_eq!(eintrag_art(&wert, "opak/neu.txt"), Some("new".to_owned()));
    server.stoppen();
}

#[test]
fn uebernehmen_und_verwerfen_laufen_als_echter_kindprozess() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("basis.txt"), "basis\n").expect("basis.txt");
    let run_id = RunId::parse("run_00000000000000000000000000000022").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("neu.txt"), "neu\n").expect("neu.txt");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let aenderungen_pfad = format!("/api/runs/{}/changes", run_id.as_str());
    let stand = json_antwort(get_cookie(&server, &cookie, &aenderungen_pfad))["state_hash"].clone();
    let ohne_stand = post_json(
        &server,
        &cookie,
        &format!("{aenderungen_pfad}/apply"),
        serde_json::json!({}),
    );
    assert_eq!(ohne_stand.status().as_u16(), 400);
    let veraltet = post_json(
        &server,
        &cookie,
        &format!("{aenderungen_pfad}/apply"),
        serde_json::json!({"state_hash": "0".repeat(64)}),
    );
    assert_eq!(veraltet.status().as_u16(), 409);
    assert_eq!(json_antwort(veraltet)["reason"], "state_hash");
    assert!(!cwd.join("neu.txt").exists());
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes/apply", run_id.as_str()),
        serde_json::json!({"state_hash": stand}),
    );
    assert_eq!(antwort.status().as_u16(), 200);
    let bericht = json_antwort(antwort);
    assert_eq!(bericht["new"], serde_json::json!(1));
    assert_eq!(
        bericht["target_display"],
        serde_json::json!(cwd.to_string_lossy())
    );
    assert_eq!(
        fs::read_to_string(cwd.join("neu.txt")).expect("uebernommen"),
        "neu\n"
    );
    assert!(!ak.oben().join("neu.txt").exists());

    fs::write(ak.oben().join("weg.txt"), "weg\n").expect("weg.txt");
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes/discard", run_id.as_str()),
        serde_json::json!({}),
    );
    assert_eq!(antwort.status().as_u16(), 200);
    let bericht = json_antwort(antwort);
    assert!(bericht["discarded"].is_number());
    assert_eq!(fs::read_dir(ak.oben()).expect("oben").count(), 0);
    server.stoppen();
}

#[test]
fn aenderungen_und_uebernehmen_nach_backend_wechsel_konsistent() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("basis.txt"), "basis\n").expect("basis.txt");
    let run1 = RunId::parse("run_00000000000000000000000000000023").expect("RunId 1");
    let run2 = RunId::parse("run_00000000000000000000000000000024").expect("RunId 2");
    let sess1 = "sess_11111111111111111111111111111111";
    let sess2 = "sess_22222222222222222222222222222222";
    let ak1 = Arbeitskopie::anlegen(&daten, sess1, &cwd).expect("AK 1");
    let ak2 = Arbeitskopie::anlegen(&daten, sess2, &cwd).expect("AK 2");
    fs::write(ak1.oben().join("alt.txt"), "alt\n").expect("alt.txt");
    fs::write(ak2.oben().join("neu.txt"), "neu\n").expect("neu.txt");

    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run1).expect("anlegen 1");
    lauf_in_zustand(&speicher, &run1, "succeeded");
    run_started_anhaengen(&speicher, &run1, "agy", Some(sess1), None, &cwd);
    task_submitted_anhaengen(&speicher, &run1, "erster", None);

    speicher.anlegen(&run2).expect("anlegen 2");
    lauf_in_zustand(&speicher, &run2, "succeeded");
    run_started_anhaengen(&speicher, &run2, "codex", Some(sess2), None, &cwd);
    task_submitted_anhaengen(&speicher, &run2, "zweiter", Some(run1.as_str()));

    // Fall 2: Kette ohne eigene AK im zweiten Lauf (nach Fix), uebernimmt AK des Vorlaufs.
    let run3 = RunId::parse("run_00000000000000000000000000000025").expect("RunId 3");
    let run4 = RunId::parse("run_00000000000000000000000000000026").expect("RunId 4");
    let sess3 = "sess_33333333333333333333333333333333";
    let sess4 = "sess_44444444444444444444444444444444";
    let ak3 = Arbeitskopie::anlegen(&daten, sess3, &cwd).expect("AK 3");
    fs::write(ak3.oben().join("geteilte.txt"), "geteilt\n").expect("geteilte.txt");
    speicher.anlegen(&run3).expect("anlegen 3");
    lauf_in_zustand(&speicher, &run3, "succeeded");
    run_started_anhaengen(&speicher, &run3, "agy", Some(sess3), None, &cwd);
    task_submitted_anhaengen(&speicher, &run3, "dritter", None);
    speicher.anlegen(&run4).expect("anlegen 4");
    lauf_in_zustand(&speicher, &run4, "succeeded");
    run_started_anhaengen(&speicher, &run4, "codex", Some(sess4), None, &cwd);
    task_submitted_anhaengen(&speicher, &run4, "vierter", Some(run3.as_str()));
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    // 1. Lauf2 hat eigene AK -> GET und apply muessen auf ak2 zeigen (kein 409 state_hash).
    let aend2 = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes", run2.as_str()),
    ));
    assert_eq!(eintrag_art(&aend2, "neu.txt").as_deref(), Some("new"));
    assert_eq!(eintrag_art(&aend2, "alt.txt"), None);
    let apply2 = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes/apply", run2.as_str()),
        serde_json::json!({"state_hash": aend2["state_hash"]}),
    );
    assert_eq!(apply2.status().as_u16(), 200);
    assert!(cwd.join("neu.txt").exists());
    assert!(!cwd.join("alt.txt").exists());

    // 2. Lauf4 hat keine eigene AK -> GET und apply muessen konsistent ak3 finden.
    let aend4 = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes", run4.as_str()),
    ));
    assert_eq!(eintrag_art(&aend4, "geteilte.txt").as_deref(), Some("new"));
    let apply4 = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes/apply", run4.as_str()),
        serde_json::json!({"state_hash": aend4["state_hash"]}),
    );
    assert_eq!(apply4.status().as_u16(), 200);
    assert!(cwd.join("geteilte.txt").exists());

    server.stoppen();
}

#[test]
fn verwerfen_laesst_sich_ueber_die_route_rueckgaengig_machen() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("basis.txt"), "basis\n").expect("basis.txt");
    let run_id = RunId::parse("run_00000000000000000000000000000031").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("neu.txt"), "neu\n").expect("neu.txt");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let basis_pfad = format!("/api/runs/{}/changes", run_id.as_str());
    // Ohne vorheriges Verwerfen gibt es nichts zurueckzunehmen.
    let leer = post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/discard/undo"),
        serde_json::json!({}),
    );
    assert_eq!(leer.status().as_u16(), 409);
    assert_eq!(json_antwort(leer)["reason"], "undo_unavailable");

    let verworfen = post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/discard"),
        serde_json::json!({}),
    );
    assert_eq!(verworfen.status().as_u16(), 200);
    assert!(!ak.oben().join("neu.txt").exists());
    let liste = json_antwort(get_cookie(&server, &cookie, &basis_pfad));
    assert_eq!(liste["entries"], serde_json::json!([]));
    assert_eq!(liste["undo"]["discard"], true);

    let zurueck = post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/discard/undo"),
        serde_json::json!({}),
    );
    assert_eq!(zurueck.status().as_u16(), 200);
    assert_eq!(
        fs::read_to_string(ak.oben().join("neu.txt")).expect("zurueck"),
        "neu\n"
    );
    let liste = json_antwort(get_cookie(&server, &cookie, &basis_pfad));
    assert_eq!(liste["entries"][0]["path"], "neu.txt");
    assert_eq!(liste["undo"]["discard"], false);
    server.stoppen();
}

#[test]
fn uebernehmen_laesst_sich_rueckgaengig_machen_und_verweigert_bei_aenderung() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("alt.txt"), "alt\n").expect("alt.txt");
    let run_id = RunId::parse("run_00000000000000000000000000000032").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("alt.txt"), "alt\nneu\n").expect("alt.txt oben");
    fs::write(ak.oben().join("neu.txt"), "neu\n").expect("neu.txt");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let basis_pfad = format!("/api/runs/{}/changes", run_id.as_str());
    let liste = json_antwort(get_cookie(&server, &cookie, &basis_pfad));
    let eintrag = |name: &str| {
        liste["entries"]
            .as_array()
            .expect("Eintraege")
            .iter()
            .find(|e| e["path"] == name)
            .expect("Eintrag")
            .clone()
    };
    assert_eq!(eintrag("alt.txt")["lines_added"], 1);
    assert_eq!(eintrag("alt.txt")["lines_removed"], 0);
    assert_eq!(eintrag("neu.txt")["lines_added"], 1);
    let stand = liste["state_hash"].clone();

    let bericht = json_antwort(post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/apply"),
        serde_json::json!({"state_hash": stand}),
    ));
    assert_eq!(bericht["undo_available"], true);
    assert_eq!(
        fs::read_to_string(cwd.join("alt.txt")).expect("alt"),
        "alt\nneu\n"
    );

    let zurueck = post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/apply/undo"),
        serde_json::json!({}),
    );
    assert_eq!(zurueck.status().as_u16(), 200);
    assert_eq!(
        fs::read_to_string(cwd.join("alt.txt")).expect("alt"),
        "alt\n"
    );
    assert!(!cwd.join("neu.txt").exists());
    assert_eq!(
        fs::read_to_string(ak.oben().join("neu.txt")).expect("wieder offen"),
        "neu\n"
    );

    // Erneut uebernehmen, dann von Hand weiterbearbeiten: Rueckgaengig verweigert.
    let liste = json_antwort(get_cookie(&server, &cookie, &basis_pfad));
    assert!(liste["entries"][0]["conflict"] == false);
    let erneut = post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/apply"),
        serde_json::json!({"state_hash": liste["state_hash"]}),
    );
    assert_eq!(erneut.status().as_u16(), 200);
    fs::write(cwd.join("neu.txt"), "von Hand\n").expect("Handarbeit");
    let verweigert = post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/apply/undo"),
        serde_json::json!({}),
    );
    assert_eq!(verweigert.status().as_u16(), 409);
    let wert = json_antwort(verweigert);
    assert_eq!(wert["reason"], "undo_conflicts");
    assert_eq!(wert["conflicts"], serde_json::json!(["neu.txt"]));
    assert_eq!(
        fs::read_to_string(cwd.join("neu.txt")).expect("neu"),
        "von Hand\n"
    );
    assert_eq!(
        fs::read_to_string(cwd.join("alt.txt")).expect("alt"),
        "alt\nneu\n"
    );
    server.stoppen();
}

#[test]
fn aenderungsliste_nennt_git_stand_des_zielordners() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let git = |argumente: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&cwd)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(argumente)
            .output()
    };
    if git(&["--version"]).is_err() {
        return;
    }
    assert!(
        git(&["init", "-b", "haupt"])
            .expect("init")
            .status
            .success()
    );
    fs::write(cwd.join("a.txt"), "a\n").expect("a.txt");
    assert!(git(&["add", "a.txt"]).expect("add").status.success());
    assert!(
        git(&["commit", "-m", "start"])
            .expect("commit")
            .status
            .success()
    );
    let run_id = RunId::parse("run_00000000000000000000000000000033").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("b.txt"), "b\n").expect("b.txt");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let pfad = format!("/api/runs/{}/changes", run_id.as_str());
    let liste = json_antwort(get_cookie(&server, &cookie, &pfad));
    assert_eq!(liste["git"]["repo"], true);
    assert_eq!(liste["git"]["branch"], "haupt");
    assert_eq!(liste["git"]["clean"], true);
    assert_eq!(liste["git"]["changed"], 0);
    server.stoppen();
}

#[test]
fn laufliste_und_detail_zeigen_zugriff_und_aenderungen_offen() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000023").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("eins.txt"), "eins\n").expect("eins");
    fs::write(ak.oben().join("zwei.txt"), "zwei\n").expect("zwei");
    let speicher = ledger_direkt(&daten);
    task_submitted_anhaengen_mit_zugriff(&speicher, &run_id, "test", Some(ZugriffArt::Ausfuehren));
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let eintrag = liste
        .as_array()
        .expect("Liste")
        .iter()
        .find(|eintrag| eintrag["run_id"] == run_id.as_str())
        .expect("Lauf");
    assert_eq!(eintrag["access"], serde_json::json!("exec"));
    assert_eq!(eintrag["pending_changes"], serde_json::json!(2));

    let detail = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", run_id.as_str()),
    ));
    assert_eq!(detail["access"], serde_json::json!("exec"));
    assert_eq!(detail["pending_changes"], serde_json::json!(2));
    server.stoppen();
}

// ---------- R16: Sitzungen ueberleben Neustarts ----------

fn sitzungen_pfad(daten: &Path) -> PathBuf {
    daten.join("web").join("sessions.json")
}

#[test]
fn sitzung_gilt_nach_neustart_weiter_und_datei_ist_sicher() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    // Fester Port aus der Portvergabe: ein Port-0-Port waere nach dem Stoppen frei fuer
    // jeden anderen Port-0-Bind, bevor der zweite Server ihn wieder bindet.
    let port = portvergabe::freier_port();
    let mut erster = server_starten_mit_port(&daten, &home, &[], port);
    let cookie = anmelden(&erster);
    let sitzung = sitzung_aus_cookie(&cookie);
    erster.stoppen();

    let mut zweiter = server_starten_mit_port(&daten, &home, &[], port);
    let antwort = get_cookie(
        &zweiter,
        &format!("kalnor_session_{port}={sitzung}"),
        "/api/runs",
    );
    assert_eq!(antwort.status().as_u16(), 200, "Sitzung gilt nach Neustart");
    assert_eq!(modus(&sitzungen_pfad(&daten)), 0o600);
    let inhalt = fs::read_to_string(sitzungen_pfad(&daten)).expect("Sitzungsdatei");
    assert!(!inhalt.contains(&sitzung), "Datei enthaelt die Sitzungs-ID");
    zweiter.stoppen();
}

#[test]
fn logout_sperrt_alten_stand_bei_schreibfehler_auch_nach_neustart() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let port = portvergabe::freier_port();
    let mut server = server_starten_mit_port(&daten, &home, &[], port);
    let cookie = anmelden(&server);
    let sperre = sitzungen_pfad(&daten).with_extension("json.lock");
    fs::remove_file(&sperre).unwrap();
    fs::create_dir(&sperre).unwrap();
    let antwort = post_json(&server, &cookie, "/logout", serde_json::json!({}));
    assert_eq!(antwort.status().as_u16(), 500);
    assert!(
        antwort.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    let audit = fs::read_to_string(audit_pfad(&daten)).unwrap();
    assert!(audit.lines().any(|text| {
        let zeile: Value = serde_json::from_str(text).unwrap();
        zeile["action"] == "logout" && zeile["result"] == "failed"
    }));
    assert_eq!(
        get_cookie(&server, &cookie, "/api/runs").status().as_u16(),
        401
    );
    server.stoppen();
    fs::remove_dir(&sperre).unwrap();

    let mut neu = server_starten_mit_port(&daten, &home, &[], port);
    assert_eq!(
        get_cookie(&neu, &cookie, "/api/runs").status().as_u16(),
        401
    );
    let frisch = anmelden(&neu);
    neu.stoppen();
    let mut danach = server_starten_mit_port(&daten, &home, &[], port);
    assert_eq!(
        get_cookie(&danach, &cookie, "/api/runs").status().as_u16(),
        401
    );
    assert_eq!(
        get_cookie(&danach, &frisch, "/api/runs").status().as_u16(),
        200
    );
    danach.stoppen();
}

#[test]
fn abgelaufene_sitzung_gilt_nach_neustart_nicht() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let port = portvergabe::freier_port();
    let sitzung = "sitzung-abgelaufen".to_owned();
    let ablauf = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("Uhr")
        .as_secs()
        - 10;
    fs::create_dir_all(daten.join("web")).expect("web");
    fs::write(
        sitzungen_pfad(&daten),
        serde_json::json!([{
            "hash": sha256_hex(sitzung.as_bytes()),
            "expires_at": ablauf,
            "port": port,
        }])
        .to_string(),
    )
    .expect("Sitzungsdatei");

    let mut server = server_starten_mit_port(&daten, &home, &[], port);
    let antwort = get_cookie(
        &server,
        &format!("kalnor_session_{port}={sitzung}"),
        "/api/runs",
    );
    assert_eq!(antwort.status().as_u16(), 401);
    server.stoppen();
}

#[test]
fn kaputte_sitzungsdatei_startet_ohne_sitzungen_mit_audit() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    fs::create_dir_all(daten.join("web")).expect("web");
    fs::write(sitzungen_pfad(&daten), "{kaputt").expect("kaputte Datei");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = get_cookie(&server, &cookie, "/api/runs");
    assert_eq!(antwort.status().as_u16(), 200);
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("\"action\":\"sessions\""), "Audit: {audit}");
    assert!(audit.contains("\"result\":\"failed\""), "Audit: {audit}");
    server.stoppen();
}

// ---------- verwaltete llama.cpp-Server (R22L) ----------

fn llama_voraussetzungen() -> bool {
    if !Path::new("/usr/bin/bwrap").exists() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return false;
    }
    let eigene = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let Some(eigene) = eigene.lines().find_map(|z| z.strip_prefix("0::")) else {
        return false;
    };
    let ok = fs::create_dir_all(
        Path::new("/sys/fs/cgroup")
            .join(eigene.trim_start_matches('/'))
            .join("kalnor"),
    )
    .is_ok();
    if !ok {
        eprintln!("cgroup nicht beschreibbar, Test uebersprungen");
    }
    ok
}

/// Legt eine leere Serverliste an: ohne Datei entsteht sie nur ueber den Plan `adopt` (E4), und
/// die Formularrouten antworten mit `startlist_needed`.
pub(super) fn leere_serverliste(konfig: &Path) {
    fs::create_dir_all(konfig).unwrap();
    fs::write(
        konfig.join("local-servers.json"),
        r#"{"version":1,"servers":[]}"#,
    )
    .unwrap();
}

/// Audit-Zeilen der Arbeitsflaeche als JSON, in Schreibreihenfolge.
pub(super) fn audit_zeilen(daten: &Path) -> Vec<Value> {
    fs::read_to_string(audit_pfad(daten))
        .unwrap_or_default()
        .lines()
        .map(|z| serde_json::from_str(z).expect("Audit-Zeile ist JSON"))
        .collect()
}

pub(super) fn audit_lokal_zeile<'a>(
    zeilen: &'a [Value],
    aktion: &str,
    ergebnis: &str,
    name: &str,
) -> Option<&'a Value> {
    zeilen
        .iter()
        .find(|z| z["action"] == aktion && z["result"] == ergebnis && z["name"] == name)
}

/// Anlegen und Entfernen lokaler Server schreiben je eine Audit-Zeile mit Aktion, Ergebnis
/// und Name, auch bei Abweisung und Fehler; nie Adresse, Pfade oder Steuerzeichen.
#[test]
fn lokale_server_anlegen_und_entfernen_stehen_im_audit() {
    let (verz, daten, _cwd, home) = neues_umfeld();
    let konfig = verz.path().join("konfig");
    fs::create_dir_all(&konfig).unwrap();
    let konfig_text = konfig.to_string_lossy().into_owned();
    leere_serverliste(&konfig);
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_CONFIG", konfig_text.as_str()),
            KONFIG_STATT_STANDARD_SERVER,
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
        ],
    );
    let cookie = anmelden(&server);
    let neu = |name: &str, url: &str| {
        post_json(
            &server,
            &cookie,
            "/api/local/servers",
            serde_json::json!({"name": name, "kind": "strata", "base_url": url}),
        )
        .status()
        .as_u16()
    };
    let weg = |name: &str| {
        post_json(
            &server,
            &cookie,
            &format!("/api/local/servers/{name}/remove"),
            serde_json::json!({}),
        )
        .status()
        .as_u16()
    };
    // Anlegen.
    assert_eq!(neu("s1", "http://127.0.0.1:9"), 200);
    let zeilen = audit_zeilen(&daten);
    let z = audit_lokal_zeile(&zeilen, "local_add", "ok", "s1").expect("Audit zum Anlegen");
    assert!(z["ts"].is_string());
    // E12: derselbe Name noch einmal ist eine Rueckfrage (409) mit Audit, kein Ersetzen; mit
    // `replace` wird ersetzt.
    assert_eq!(neu("s1", "http://127.0.0.1:10"), 409);
    let zeilen = audit_zeilen(&daten);
    let z = audit_lokal_zeile(&zeilen, "local_add", "rejected", "s1").expect("Audit zum 409");
    assert_eq!(z["reason"], "Server existiert bereits");
    let liste = fs::read_to_string(konfig.join("local-servers.json")).unwrap();
    assert!(
        liste.contains("127.0.0.1:9") && !liste.contains("127.0.0.1:10"),
        "{liste}"
    );
    let ersetzt = post_json(
        &server,
        &cookie,
        "/api/local/servers",
        serde_json::json!({"name": "s1", "kind": "strata", "base_url": "http://127.0.0.1:10", "replace": true}),
    );
    assert_eq!(ersetzt.status().as_u16(), 200);
    let liste = fs::read_to_string(konfig.join("local-servers.json")).unwrap();
    assert!(
        liste.contains("127.0.0.1:10") && !liste.contains("127.0.0.1:9\""),
        "{liste}"
    );
    // Abweisung: Adresse ausserhalb von Loopback. Der Name steht im Audit, die Adresse nicht.
    assert_eq!(neu("s2", "http://192.168.1.5:1"), 400);
    let zeilen = audit_zeilen(&daten);
    let z = audit_lokal_zeile(&zeilen, "local_add", "rejected", "s2").expect("Audit zur Abweisung");
    assert!(z["reason"].is_string());
    assert!(!z.to_string().contains("192.168"), "{z}");
    // Abweisung mit Steuerzeichen im Namen: im Audit maskiert, nie roh.
    assert_eq!(neu("x\u{1b}[31m\u{9b}\u{202e}", "http://127.0.0.1:9"), 400);
    let roh = fs::read_to_string(audit_pfad(&daten)).unwrap();
    assert!(
        !roh.chars()
            .any(|c| c != '\n' && (c.is_control() || c == '\u{202e}')),
        "{roh:?}"
    );
    // Entfernen und Entfernen eines unbekannten Servers.
    assert_eq!(weg("s1"), 200);
    assert_eq!(weg("nix"), 404);
    let zeilen = audit_zeilen(&daten);
    assert!(audit_lokal_zeile(&zeilen, "local_remove", "ok", "s1").is_some());
    let z = audit_lokal_zeile(&zeilen, "local_remove", "rejected", "nix").expect("Audit 404");
    assert_eq!(z["reason"], "Server not in configuration");
    // Fehlerfall: unlesbare Konfigurationsdatei.
    fs::write(konfig.join("local-servers.json"), "kaputt").unwrap();
    // Eine ungueltige Datei wird nie ueberschrieben: 400 `config_invalid` (Abschnitt 4.4).
    assert_eq!(neu("s3", "http://127.0.0.1:9"), 400);
    assert_eq!(weg("s3"), 400);
    assert_eq!(
        fs::read_to_string(konfig.join("local-servers.json")).unwrap(),
        "kaputt"
    );
    let zeilen = audit_zeilen(&daten);
    let z = audit_lokal_zeile(&zeilen, "local_add", "failed", "s3").expect("Audit Fehler Anlegen");
    assert_eq!(z["reason"], "config_invalid");
    assert!(audit_lokal_zeile(&zeilen, "local_remove", "failed", "s3").is_some());
    // Bestandskonfiguration mit Zugangsdaten in der Adresse: der Fehlertext (der sie
    // wiedergeben kann) gelangt nie ins Audit, nur der feste Kategoriename.
    fs::write(
        konfig.join("local-servers.json"),
        r#"{"version":1,"servers":[{"name":"a","kind":"strata","base_url":"http://benutzer:geheim123@127.0.0.1:9/v1"}]}"#,
    )
    .unwrap();
    assert_eq!(neu("s4", "http://127.0.0.1:9"), 400);
    assert_eq!(weg("s4"), 400);
    let roh = fs::read_to_string(audit_pfad(&daten)).unwrap();
    assert!(
        !roh.contains("geheim123") && !roh.contains("benutzer"),
        "{roh}"
    );
    let zeilen = audit_zeilen(&daten);
    assert!(audit_lokal_zeile(&zeilen, "local_add", "failed", "s4").is_some());
    // Kein Geheimnis und kein Token im Audit.
    let roh = fs::read_to_string(audit_pfad(&daten)).unwrap();
    assert!(!roh.contains(&server.token), "Token im Audit");
    server.stoppen();
}

#[test]
fn llama_verwaltung_ueber_die_web_api() {
    if !llama_voraussetzungen() {
        return;
    }
    let (verz, daten, _cwd, home) = neues_umfeld();
    let ollama = verz.path().join("ollama");
    let hex = "ef".repeat(32);
    let mdir = ollama.join("manifests/registry.ollama.ai/library/fake");
    fs::create_dir_all(&mdir).unwrap();
    fs::create_dir_all(ollama.join("blobs")).unwrap();
    fs::write(
        ollama.join("blobs").join(format!("sha256-{hex}")),
        b"GGUF kaputt",
    )
    .unwrap();
    fs::write(
        mdir.join("1"),
        format!(r#"{{"layers":[{{"mediaType":"application/vnd.ollama.image.model","digest":"sha256:{hex}"}}]}}"#),
    )
    .unwrap();
    let fake = kalnor_bin().parent().unwrap().join("fakellama");
    let ollama_text = ollama.to_string_lossy().into_owned();
    let fake_text = fake.to_string_lossy().into_owned();
    let port = portvergabe::freier_port();
    leere_serverliste(&home.join(".config/kalnor"));
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_LLAMA_SERVER", fake_text.as_str()),
            KONFIG_STATT_STANDARD_SERVER,
            ("OLLAMA_MODELS", ollama_text.as_str()),
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
            ("KALNOR_LLAMA_IDLE_EINHEIT_S", "1"),
            ("KALNOR_LLAMA_TEST_KLON", "kopie"),
        ],
    );
    // Ohne Anmeldung kein Zugriff.
    assert_eq!(get(&server, "/api/local/managed").status().as_u16(), 401);
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/local/managed"));
    assert_eq!(liste["servers"].as_array().unwrap().len(), 0);
    assert!(
        liste["ollama_models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "fake:1")
    );
    assert!(!liste["allowed_options"].as_array().unwrap().is_empty());
    // Ungueltige Eingaben.
    let schlecht = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "managed": {"model": "ollama:fake:1", "extra_args": ["--host", "0.0.0.0"]}}),
    );
    assert_eq!(schlecht.status().as_u16(), 400);
    let schlecht = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "managed": {"model": "ollama:fake:1", "unbekannt": 1}}),
    );
    assert_eq!(schlecht.status().as_u16(), 400);
    let schlecht = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "base_url": "http://192.168.1.2:8091/v1", "managed": {"model": "ollama:fake:1"}}),
    );
    assert_eq!(schlecht.status().as_u16(), 400);
    // Anlegen.
    let ok = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "base_url": format!("http://127.0.0.1:{port}/v1"),
               "managed": {"model": "ollama:fake:1", "ctx": 2048, "idle_stop_min": 600}}),
    );
    assert_eq!(ok.status().as_u16(), 200);
    // E12: derselbe Name noch einmal ist 409 (Audit `rejected`), Ersetzen nur mit `replace`.
    let doppelt = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "base_url": format!("http://127.0.0.1:{port}/v1"),
               "managed": {"model": "ollama:fake:1", "ctx": 4096, "idle_stop_min": 600}}),
    );
    assert_eq!(doppelt.status().as_u16(), 409);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/local/managed"));
    assert_eq!(liste["servers"][0]["config"]["ctx"], 2048);
    let ersetzt = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "replace": true, "base_url": format!("http://127.0.0.1:{port}/v1"),
               "managed": {"model": "ollama:fake:1", "ctx": 2048, "idle_stop_min": 600}}),
    );
    assert_eq!(ersetzt.status().as_u16(), 200);
    let zeilen = audit_zeilen(&daten);
    assert!(audit_lokal_zeile(&zeilen, "local_add", "rejected", "llama").is_some());
    assert!(audit_lokal_zeile(&zeilen, "local_add", "ok", "llama").is_some());
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/local/managed"));
    assert_eq!(liste["servers"][0]["name"], "llama");
    assert_eq!(liste["servers"][0]["state"], "gestoppt");
    assert_eq!(liste["servers"][0]["config"]["ctx"], 2048);
    // Gestoppt: Modell trotzdem waehlbar, Zustand sichtbar.
    let server_liste = json_antwort(get_cookie(&server, &cookie, "/api/local/servers"));
    let eintrag = server_liste["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "llama")
        .unwrap();
    assert_eq!(eintrag["managed_state"], "gestoppt");
    assert_eq!(eintrag["models"][0]["id"], "llama");
    // Start, zweiter Start, Zustand.
    let start = json_antwort(post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/start",
        serde_json::json!({}),
    ));
    assert_eq!(start["started"], true, "{start}");
    let start = json_antwort(post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/start",
        serde_json::json!({}),
    ));
    assert_eq!(start["started"], false);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/local/managed"));
    assert_eq!(liste["servers"][0]["state"], "bereit");
    // Stopp.
    let stopp = json_antwort(post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/stop",
        serde_json::json!({}),
    ));
    assert_eq!(stopp["was_running"], true);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/local/managed"));
    assert_eq!(liste["servers"][0]["state"], "gestoppt");
    // Unbekannter Server, Vorschlag mit kaputter Datei, falsche Eingaben.
    assert_eq!(
        post_json(
            &server,
            &cookie,
            "/api/local/servers/nix/start",
            serde_json::json!({})
        )
        .status()
        .as_u16(),
        409
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/api/local/suggest?model=ollama:fake:1")
            .status()
            .as_u16(),
        409
    );
    assert_eq!(
        get_cookie(
            &server,
            &cookie,
            "/api/local/suggest?model=x&cache_type=evil"
        )
        .status()
        .as_u16(),
        400
    );
    assert_eq!(
        post_json(
            &server,
            &cookie,
            "/api/local/bench",
            serde_json::json!({"nope": 1})
        )
        .status()
        .as_u16(),
        400
    );
    // Entfernen raeumt auf.
    let weg = post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/remove",
        serde_json::json!({}),
    );
    assert_eq!(weg.status().as_u16(), 200);
    assert!(
        audit_lokal_zeile(&audit_zeilen(&daten), "local_remove", "ok", "llama").is_some(),
        "Entfernen eines verwalteten Servers steht im Audit"
    );
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/local/managed"));
    assert_eq!(liste["servers"].as_array().unwrap().len(), 0);
    server.stoppen();
}

/// Umfeld fuer Web-Laeufe gegen einen verwalteten `fakellama`: Ollama-Store mit dem Modell
/// `fake:1`, Konfigurationsdatei mit dem Server `llama` (gestoppt), Web-Server mit Anmeldung.
/// Der Drop haelt den Server an, auch wenn der Test vorher scheitert.
struct LlamaWeb {
    server: Server,
    cookie: String,
    cwd: PathBuf,
    ollama: PathBuf,
    daten: PathBuf,
    home: PathBuf,
    fake: PathBuf,
    port: u16,
    _verz: tempfile::TempDir,
}

impl LlamaWeb {
    /// `blob`: Inhalt des Ollama-Modells `fake:1` (mit "langsam" im Kopf laedt der Fake 6 s).
    /// `fehlende_datei`: Dateiname einer nicht vorhandenen Modell-Datei in `Kunden-Geheim-Ablage`;
    /// dann zeigt die Konfiguration auf sie statt auf das Ollama-Modell.
    fn neu(blob: &[u8], fehlende_datei: Option<&str>, extra_env: &[(&str, &str)]) -> LlamaWeb {
        let (verz, daten, cwd, home) = neues_umfeld();
        let ollama = verz.path().join("ollama");
        let hex = "ef".repeat(32);
        let mdir = ollama.join("manifests/registry.ollama.ai/library/fake");
        fs::create_dir_all(&mdir).unwrap();
        fs::create_dir_all(ollama.join("blobs")).unwrap();
        fs::write(ollama.join("blobs").join(format!("sha256-{hex}")), blob).unwrap();
        fs::write(
            mdir.join("1"),
            format!(r#"{{"layers":[{{"mediaType":"application/vnd.ollama.image.model","digest":"sha256:{hex}"}}]}}"#),
        )
        .unwrap();
        let port = portvergabe::freier_port();
        let modell = fehlende_datei.map_or_else(
            || "ollama:fake:1".to_owned(),
            |name| {
                verz.path()
                    .join("Kunden-Geheim-Ablage")
                    .join(name)
                    .to_string_lossy()
                    .into_owned()
            },
        );
        fs::create_dir_all(home.join(".config/kalnor")).unwrap();
        fs::write(
            home.join(".config/kalnor/local-servers.json"),
            serde_json::json!({"version": 1, "servers": [{
                "name": "llama", "kind": "llamacpp",
                "base_url": format!("http://127.0.0.1:{port}/v1"),
                "managed": {"model": modell, "ctx": 2048, "idle_stop_min": 600}}]})
            .to_string(),
        )
        .unwrap();
        let fake = kalnor_bin().parent().unwrap().join("fakellama");
        let ollama_text = ollama.to_string_lossy().into_owned();
        let fake_text = fake.to_string_lossy().into_owned();
        let mut env: Vec<(&str, &str)> = vec![
            ("KALNOR_LLAMA_SERVER", fake_text.as_str()),
            KONFIG_STATT_STANDARD_SERVER,
            ("OLLAMA_MODELS", ollama_text.as_str()),
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
            ("KALNOR_LLAMA_IDLE_EINHEIT_S", "1"),
            ("KALNOR_LLAMA_TEST_KLON", "kopie"),
        ];
        env.extend_from_slice(extra_env);
        let server = server_starten(&daten, &home, &env);
        let cookie = anmelden(&server);
        LlamaWeb {
            server,
            cookie,
            cwd,
            ollama,
            daten,
            home,
            fake,
            port,
            _verz: verz,
        }
    }

    /// Modell-ID des gestoppten Servers, wie die Oberflaeche sie anbietet.
    fn modell_id(&self) -> String {
        let liste = json_antwort(get_cookie(&self.server, &self.cookie, "/api/backends"));
        let id = liste
            .as_array()
            .or_else(|| liste["backends"].as_array())
            .expect("Backend-Liste")
            .iter()
            .find(|b| b["backend"] == "local")
            .and_then(|b| b["models"].as_array())
            .and_then(|m| m.first())
            .and_then(|m| m["id"].as_str())
            .expect("Modell des gestoppten Servers in der Backend-Liste");
        id.to_owned()
    }

    /// Server- und GPU-Startsperre sind frei: beide lassen sich ohne Warten selbst nehmen
    /// (nicht blockierendes `flock`), sonst haelt noch jemand eine Sperre.
    fn startsperren_frei(&self) -> bool {
        use rustix::fs::{FlockOperation::NonBlockingLockExclusive, flock};
        let ordner = self.daten.join("local-managed");
        ["llama.lock", "gpu-0.start.lock"].iter().all(|name| {
            let datei = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(ordner.join(name))
                .unwrap();
            flock(&datei, NonBlockingLockExclusive).is_ok()
        })
    }

    fn server_laeuft(&self) -> bool {
        let Ok(mut s) = std::net::TcpStream::connect_timeout(
            &([127, 0, 0, 1], self.port).into(),
            Duration::from_secs(1),
        ) else {
            return false;
        };
        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = s.write_all(b"GET /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
        let mut roh = String::new();
        let _ = s.read_to_string(&mut roh);
        roh.starts_with("HTTP/1.1 200")
    }

    fn lauf_starten(&self, modell: &str) -> HttpResponse {
        post_json(
            &self.server,
            &self.cookie,
            "/api/runs",
            serde_json::json!({"backend": "local", "cwd": self.cwd, "model": modell,
                "prompt": "sag hallo", "access": "read"}),
        )
    }

    /// Alle Ereignisse eines Laufs als JSON (aus dem Ledger).
    fn ereignisse(&self, id: &str) -> Vec<Value> {
        let ledger = SqliteLedger::oeffnen(self.daten.join("ledger.sqlite")).expect("Ledger");
        let run = RunId::parse(id).expect("Lauf-ID");
        ledger
            .ereignisse(&run)
            .expect("Ereignisse")
            .iter()
            .map(|e| serde_json::to_value(e).expect("JSON"))
            .collect()
    }

    /// Ereignisfolge eines Laufs ohne Modellanfrage: Typen in fester Reihenfolge, `seq` lueckenlos.
    /// Liefert das Ende (`run_finished`).
    fn ende_ohne_modellanfrage(&self, id: &str) -> Value {
        let ereignisse = self.ereignisse(id);
        let typen: Vec<&str> = ereignisse
            .iter()
            .map(|e| e["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            typen,
            [
                "routing_decision",
                "task_submitted",
                "run_started",
                "run_finished"
            ],
            "{ereignisse:?}"
        );
        let seq: Vec<u64> = ereignisse
            .iter()
            .map(|e| e["seq"].as_u64().unwrap())
            .collect();
        assert!(seq.windows(2).all(|p| p[1] == p[0] + 1), "{seq:?}");
        ereignisse[3]["payload"].clone()
    }

    /// Lauf starten und die Lauf-ID aus der 202-Antwort nehmen.
    fn lauf_id(&self, antwort: HttpResponse) -> String {
        let status = antwort.status().as_u16();
        let text = koerper(antwort);
        assert_eq!(status, 202, "{text}");
        serde_json::from_str::<Value>(&text).unwrap()["run_id"]
            .as_str()
            .expect("run_id")
            .to_owned()
    }

    /// Zustand des verwalteten Servers laut `kalnor local status` (JSON).
    fn server_zustand(&self) -> String {
        let o = gemeinsam::kalnor_befehl()
            .args(["local", "status", "llama", "--json"])
            .env("KALNOR_DATA", &self.daten)
            .env("HOME", &self.home)
            .env(
                "KALNOR_CONFIG",
                std::path::Path::new(&self.home).join(".config/kalnor"),
            )
            .env("KALNOR_LLAMA_SERVER", &self.fake)
            .env("OLLAMA_MODELS", &self.ollama)
            .output()
            .expect("local status");
        let j: Value = serde_json::from_slice(&o.stdout).expect("JSON");
        j["servers"][0]["state"].as_str().unwrap().to_owned()
    }
}

impl Drop for LlamaWeb {
    fn drop(&mut self) {
        let _ = gemeinsam::kalnor_befehl()
            .args(["local", "stop", "llama"])
            .env("KALNOR_DATA", &self.daten)
            .env("HOME", &self.home)
            .env(
                "KALNOR_CONFIG",
                std::path::Path::new(&self.home).join(".config/kalnor"),
            )
            .env("KALNOR_LLAMA_SERVER", &self.fake)
            .env("OLLAMA_MODELS", &self.ollama)
            .output();
    }
}

/// Ein Lauf aus der Arbeitsflaeche gegen einen gestoppten verwalteten Server: die Antwort
/// kommt mit Lauf-ID, der Autostart ist Teil des Laufs, der Lauf endet erfolgreich.
#[test]
fn web_lauf_gegen_gestoppten_verwalteten_server_startet_ihn_und_endet_erfolgreich() {
    if !llama_voraussetzungen() {
        return;
    }
    let mut w = LlamaWeb::neu(b"GGUF kaputt", None, &[]);
    assert!(!w.server_laeuft());
    let modell = w.modell_id();
    let id = w.lauf_id(w.lauf_starten(&modell));
    let zustand = warte_auf_zustand(&w.server, &w.cookie, &id, &["succeeded", "failed"]);
    assert_eq!(zustand, "succeeded", "{:?}", w.ereignisse(&id));
    assert!(
        w.server_laeuft(),
        "der Autostart muss den Server gestartet haben"
    );
    // Ledger: Anfrage und Antwort kamen vom gestarteten Server, der Lauf endet abgeschlossen.
    let typen: Vec<String> = w
        .ereignisse(&id)
        .iter()
        .map(|e| e["type"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(typen.first().map(String::as_str), Some("routing_decision"));
    assert!(typen.contains(&"usage".to_owned()), "{typen:?}");
    assert_eq!(typen.last().map(String::as_str), Some("run_finished"));
    // Zweiter Lauf: der Server laeuft schon, kein erneuter Start.
    let modell2 = w.modell_id();
    let id2 = w.lauf_id(w.lauf_starten(&modell2));
    assert_eq!(
        warte_auf_zustand(&w.server, &w.cookie, &id2, &["succeeded", "failed"]),
        "succeeded"
    );
    w.server.stoppen();
}

/// Scheitert der Autostart (Modell-Datei fehlt), antwortet die Arbeitsflaeche trotzdem mit einer
/// Lauf-ID; der Lauf endet `failed` mit fester Kategorie, ohne Modellanfrage, und keine Antwort
/// der Arbeitsflaeche enthaelt den Modellpfad.
#[test]
fn web_lauf_mit_gescheitertem_autostart_endet_failed_mit_kategorie_ohne_pfad() {
    if !llama_voraussetzungen() {
        return;
    }
    let mut w = LlamaWeb::neu(b"GGUF kaputt", Some("fehlt-modell.gguf"), &[]);
    let modell = w.modell_id();
    let antwort = w.lauf_starten(&modell);
    let status = antwort.status().as_u16();
    let start_text = koerper(antwort);
    assert_eq!(status, 202, "{start_text}");
    let id = serde_json::from_str::<Value>(&start_text).unwrap()["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    assert_eq!(
        warte_auf_zustand(&w.server, &w.cookie, &id, &["succeeded", "failed"]),
        "failed"
    );
    let ende = w.ende_ohne_modellanfrage(&id);
    assert_eq!(ende["status"], "error", "{ende}");
    assert_eq!(ende["detail"], "llama:model_unreadable", "{ende}");
    // Keine Kosten, keine Tokens.
    let laeufe = koerper(get_cookie(&w.server, &w.cookie, "/api/runs"));
    let lauf = koerper(get_cookie(&w.server, &w.cookie, &format!("/api/runs/{id}")));
    let backends = koerper(get_cookie(&w.server, &w.cookie, "/api/backends"));
    let server_liste = koerper(get_cookie(&w.server, &w.cookie, "/api/local/servers"));
    for (was, text) in [
        ("start", &start_text),
        ("laeufe", &laeufe),
        ("lauf", &lauf),
        ("backends", &backends),
        ("servers", &server_liste),
    ] {
        // Der Ordner kommt nirgends vor; der Dateiname nur dort, wo die Oberflaeche ihn
        // ausdruecklich zeigt (Backend- und Serverliste), nie in Laeufen.
        let lauf_text = matches!(was, "start" | "laeufe" | "lauf");
        for muster in ["Kunden-Geheim", "fehlt-modell", ".gguf"] {
            assert!(
                !text.contains(muster) || (!lauf_text && muster != "Kunden-Geheim"),
                "{was}: {muster} in {text}"
            );
        }
    }
    assert!(lauf.contains("llama:model_unreadable"), "{lauf}");
    // Die Hash-Kette des Laufs ist in Ordnung.
    let lauf_json: Value = serde_json::from_str(&lauf).unwrap();
    assert_eq!(lauf_json["chain_check"]["ok"], true, "{lauf}");
    let eintrag: Value = serde_json::from_str(&laeufe).unwrap();
    assert_eq!(eintrag[0]["tokens"]["requests"], 0, "{laeufe}");
    assert_eq!(w.server_zustand(), "gestoppt");
    w.server.stoppen();
}

/// Abbrechen in der Arbeitsflaeche waehrend des Autostarts: der Lauf endet `cancelled`, der
/// selbst gestartete Server ist weg (kein Waise, keine Sperre), es gab keine Modellanfrage.
#[test]
fn web_abbruch_waehrend_des_autostarts_beendet_lauf_und_server() {
    if !llama_voraussetzungen() {
        return;
    }
    let mut w = LlamaWeb::neu(b"GGUF langsam", None, &[]);
    let modell = w.modell_id();
    let id = w.lauf_id(w.lauf_starten(&modell));
    // Der Fake laedt 6 s: der Lauf laeuft, der Server steht (noch) nicht.
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        zustand_von(&w.server, &w.cookie, &id).as_deref(),
        Some("running")
    );
    assert!(!w.server_laeuft());
    let t0 = Instant::now();
    let r = post_json(
        &w.server,
        &w.cookie,
        &format!("/api/runs/{id}/cancel"),
        serde_json::json!({}),
    );
    assert_eq!(r.status().as_u16(), 200, "{}", koerper(r));
    assert_eq!(
        warte_auf_zustand(
            &w.server,
            &w.cookie,
            &id,
            &["cancelled", "failed", "succeeded"]
        ),
        "cancelled"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "Abbruch dauerte {:?}",
        t0.elapsed()
    );
    let ende = w.ende_ohne_modellanfrage(&id);
    assert_eq!(ende["status"], "killed", "{ende}");
    // Kein Waise: Server und Aufsicht sind weg, auch nach dem Ende der Ladezeit des Fakes.
    assert_eq!(w.server_zustand(), "gestoppt");
    thread::sleep(Duration::from_secs(6));
    assert!(!w.server_laeuft());
    assert_eq!(w.server_zustand(), "gestoppt");
    w.server.stoppen();
}

/// Zeitlimit waehrend des Autostarts: der Lauf endet mit `run_finished.status: timeout`, der
/// Server wird angehalten.
#[test]
fn web_zeitlimit_waehrend_des_autostarts_beendet_lauf_als_timeout() {
    if !llama_voraussetzungen() {
        return;
    }
    let mut w = LlamaWeb::neu(b"GGUF langsam", None, &[]);
    let modell = w.modell_id();
    let id = w.lauf_id(post_json(
        &w.server,
        &w.cookie,
        "/api/runs",
        serde_json::json!({"backend": "local", "cwd": w.cwd, "model": modell,
            "prompt": "sag hallo", "access": "read", "timeout_s": 2}),
    ));
    // Der Zustand `failed` ist der des Ledgers fuer `run_finished.status: timeout`.
    assert_eq!(
        warte_auf_zustand(&w.server, &w.cookie, &id, &["failed", "succeeded"]),
        "failed"
    );
    let ende = w.ende_ohne_modellanfrage(&id);
    assert_eq!(ende["status"], "timeout", "{ende}");
    assert_eq!(ende["detail"], "timeout", "{ende}");
    assert_eq!(w.server_zustand(), "gestoppt");
    thread::sleep(Duration::from_secs(6));
    assert!(!w.server_laeuft());
    w.server.stoppen();
}

/// Ein `llama-server`-Ersatz, dessen `--help` haengt (haelt Server- und GPU-Startsperre, bis
/// Frist oder Abbruch greifen).
fn haengende_hilfe(ordner: &Path) -> PathBuf {
    let skript = ordner.join("haengende-hilfe-llama");
    fs::write(&skript, "#!/bin/sh\nexec sleep 60\n").unwrap();
    fs::set_permissions(&skript, fs::Permissions::from_mode(0o755)).unwrap();
    skript
}

/// Haengendes `llama-server --help` waehrend des Autostarts: das Zeitlimit des Laufs greift
/// (nicht erst nach 30 s Hilfe-Frist), der Lauf endet `timeout` statt `llama:config_invalid`,
/// ohne Modellanfrage und ohne haengende Sperre.
#[test]
fn web_zeitlimit_greift_waehrend_haengender_server_hilfe() {
    if !llama_voraussetzungen() {
        return;
    }
    let skripte = tempfile::tempdir().unwrap();
    let hilfe = haengende_hilfe(skripte.path());
    let mut w = LlamaWeb::neu(
        b"GGUF kaputt",
        None,
        &[("KALNOR_LLAMA_SERVER", hilfe.to_str().unwrap())],
    );
    let modell = w.modell_id();
    let t0 = Instant::now();
    let id = w.lauf_id(post_json(
        &w.server,
        &w.cookie,
        "/api/runs",
        serde_json::json!({"backend": "local", "cwd": w.cwd, "model": modell,
            "prompt": "sag hallo", "access": "read", "timeout_s": 2}),
    ));
    assert_eq!(
        warte_auf_zustand(&w.server, &w.cookie, &id, &["failed", "succeeded"]),
        "failed"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(12),
        "Zeitlimit dauerte {:?}",
        t0.elapsed()
    );
    let ende = w.ende_ohne_modellanfrage(&id);
    assert_eq!(ende["status"], "timeout", "{ende}");
    assert_eq!(ende["detail"], "timeout", "{ende}");
    assert_eq!(w.server_zustand(), "gestoppt");
    // Die Startsperren sind frei: unmittelbar selbst nehmbar (sonst wuerde der Folgelauf nur
    // wegen einer haengenden Sperre in sein eigenes Zeitlimit laufen und trotzdem bestehen).
    assert!(
        w.startsperren_frei(),
        "Server- oder GPU-Startsperre nach dem Zeitlimit noch belegt"
    );
    // Ein weiterer Lauf endet ebenfalls mit Zeitlimit.
    let id2 = w.lauf_id(post_json(
        &w.server,
        &w.cookie,
        "/api/runs",
        serde_json::json!({"backend": "local", "cwd": w.cwd, "model": w.modell_id(),
            "prompt": "sag hallo", "access": "read", "timeout_s": 2}),
    ));
    assert_eq!(
        warte_auf_zustand(&w.server, &w.cookie, &id2, &["failed", "succeeded"]),
        "failed"
    );
    assert_eq!(w.ende_ohne_modellanfrage(&id2)["status"], "timeout");
    w.server.stoppen();
}

/// Haengendes `llama-server --help` bei reichlich Restzeit des Laufs: nach Ablauf der Hilfe-Frist
/// (hier per Testhaken auf 1,5 s gekuerzt, sonst 30 s) endet der Start als `llama:timeout`, nicht als
/// `llama:config_invalid`; die Startsperren sind danach frei.
#[test]
fn web_ablauf_der_hilfe_frist_endet_als_frist_nicht_als_konfigurationsfehler() {
    if !llama_voraussetzungen() {
        return;
    }
    let skripte = tempfile::tempdir().unwrap();
    let hilfe = haengende_hilfe(skripte.path());
    let mut w = LlamaWeb::neu(
        b"GGUF kaputt",
        None,
        &[
            ("KALNOR_LLAMA_SERVER", hilfe.to_str().unwrap()),
            ("KALNOR_LLAMA_HILFE_FRIST_MS", "1500"),
        ],
    );
    let modell = w.modell_id();
    let id = w.lauf_id(w.lauf_starten(&modell));
    assert_eq!(
        warte_auf_zustand(&w.server, &w.cookie, &id, &["failed", "succeeded"]),
        "failed"
    );
    let ende = w.ende_ohne_modellanfrage(&id);
    assert_eq!(ende["status"], "error", "{ende}");
    assert_eq!(ende["detail"], "llama:timeout", "{ende}");
    assert_eq!(w.server_zustand(), "gestoppt");
    assert!(
        w.startsperren_frei(),
        "Startsperre nach der Hilfe-Frist belegt"
    );
    w.server.stoppen();
}

/// Abbrechen in der Arbeitsflaeche waehrend eines haengenden `llama-server --help`: der Lauf
/// endet sofort `cancelled` (`killed`), nicht erst nach der Hilfe-Frist als Konfigurationsfehler.
#[test]
fn web_abbruch_greift_waehrend_haengender_server_hilfe() {
    if !llama_voraussetzungen() {
        return;
    }
    let skripte = tempfile::tempdir().unwrap();
    let hilfe = haengende_hilfe(skripte.path());
    let mut w = LlamaWeb::neu(
        b"GGUF kaputt",
        None,
        &[("KALNOR_LLAMA_SERVER", hilfe.to_str().unwrap())],
    );
    let modell = w.modell_id();
    let id = w.lauf_id(w.lauf_starten(&modell));
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        zustand_von(&w.server, &w.cookie, &id).as_deref(),
        Some("running")
    );
    let t0 = Instant::now();
    let r = post_json(
        &w.server,
        &w.cookie,
        &format!("/api/runs/{id}/cancel"),
        serde_json::json!({}),
    );
    assert_eq!(r.status().as_u16(), 200, "{}", koerper(r));
    assert_eq!(
        warte_auf_zustand(
            &w.server,
            &w.cookie,
            &id,
            &["cancelled", "failed", "succeeded"]
        ),
        "cancelled"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "Abbruch dauerte {:?}",
        t0.elapsed()
    );
    let ende = w.ende_ohne_modellanfrage(&id);
    assert_eq!(ende["status"], "killed", "{ende}");
    assert_eq!(w.server_zustand(), "gestoppt");
    w.server.stoppen();
}

/// Haelt ein anderer Prozess die Klonsperre laenger als das Zeitlimit, endet der Lauf `timeout`
/// (nicht `llama:clone_lock_busy`): das Zeitlimit zaehlt unabhaengig von der Sperrkategorie.
#[test]
fn web_zeitlimit_an_belegter_klonsperre_endet_als_timeout() {
    if !llama_voraussetzungen() {
        return;
    }
    let mut w = LlamaWeb::neu(b"GGUF kaputt", None, &[]);
    let modelle = w.daten.join("local-managed/models");
    fs::create_dir_all(&modelle).unwrap();
    let sperre = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(modelle.join("llama.lock"))
        .unwrap();
    rustix::fs::flock(&sperre, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let modell = w.modell_id();
    let id = w.lauf_id(post_json(
        &w.server,
        &w.cookie,
        "/api/runs",
        serde_json::json!({"backend": "local", "cwd": w.cwd, "model": modell,
            "prompt": "sag hallo", "access": "read", "timeout_s": 2}),
    ));
    assert_eq!(
        warte_auf_zustand(&w.server, &w.cookie, &id, &["failed", "succeeded"]),
        "failed"
    );
    let ende = w.ende_ohne_modellanfrage(&id);
    assert_eq!(ende["status"], "timeout", "{ende}");
    assert_eq!(ende["detail"], "timeout", "{ende}");
    assert_eq!(w.server_zustand(), "gestoppt");
    drop(sperre);
    w.server.stoppen();
}

#[test]
fn llama_web_zeigt_von_dateimodellen_nur_den_dateinamen() {
    if !llama_voraussetzungen() {
        return;
    }
    let (verz, daten, _cwd, home) = neues_umfeld();
    let modelle = verz.path().join("Kunden-Geheim-Ablage");
    fs::create_dir_all(&modelle).unwrap();
    let haupt = modelle.join("haupt-modell.gguf");
    let entwurf = modelle.join("entwurf-modell.gguf");
    let fehlt = modelle.join("fehlt-modell.gguf");
    fs::write(&haupt, b"GGUF kaputt").unwrap();
    fs::write(&entwurf, b"GGUF kaputt").unwrap();
    // Alles, woran sich der Verzeichnispfad erkennen laesst.
    let ordner = modelle.to_string_lossy().into_owned();
    let fake = kalnor_bin().parent().unwrap().join("fakellama");
    let fake_text = fake.to_string_lossy().into_owned();
    leere_serverliste(&home.join(".config/kalnor"));
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_LLAMA_SERVER", fake_text.as_str()),
            KONFIG_STATT_STANDARD_SERVER,
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
            ("KALNOR_LLAMA_IDLE_EINHEIT_S", "1"),
            ("KALNOR_LLAMA_TEST_KLON", "kopie"),
        ],
    );
    let cookie = anmelden(&server);
    let sauber = |was: &str, text: &str| {
        for muster in [ordner.as_str(), "Kunden-Geheim", "Geheim-Ablage"] {
            assert!(!text.contains(muster), "{was}: {muster} in {text}");
        }
    };
    // Anlegen (die Eingabe enthaelt den Pfad, die Antwort nicht).
    let r = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "base_url": format!("http://127.0.0.1:{}/v1", portvergabe::freier_port()),
            "managed": {"model": haupt, "draft_model": entwurf, "idle_stop_min": 600}}),
    );
    assert_eq!(r.status().as_u16(), 200);
    sauber("anlegen", &koerper(r));
    let r = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "fehlt", "base_url": format!("http://127.0.0.1:{}/v1", portvergabe::freier_port()),
            "managed": {"model": fehlt}}),
    );
    assert_eq!(r.status().as_u16(), 200);
    // Der volle Pfad bleibt in der Konfigurationsdatei.
    let datei = fs::read_to_string(home.join(".config/kalnor/local-servers.json")).unwrap();
    assert!(datei.contains(&ordner), "{datei}");
    // Liste: nur Dateinamen, keine Pfadfelder.
    let text = koerper(get_cookie(&server, &cookie, "/api/local/managed"));
    sauber("liste", &text);
    let liste: Value = serde_json::from_str(&text).unwrap();
    let konfig = &liste["servers"][0]["config"];
    assert_eq!(konfig["model_name"], "haupt-modell.gguf", "{text}");
    assert_eq!(konfig["draft_model_name"], "entwurf-modell.gguf", "{text}");
    assert!(konfig.get("model").is_none() && konfig.get("draft_model").is_none());
    assert_eq!(konfig["model_source"], "file", "{text}");
    assert_eq!(konfig["draft_model_source"], "file", "{text}");
    assert_eq!(konfig["idle_stop_min"], 600);
    // Serverliste und Backend-Liste (Modelltext des gestoppten Servers).
    let text = koerper(get_cookie(&server, &cookie, "/api/local/servers"));
    sauber("servers", &text);
    assert!(text.contains("starts on run (haupt-modell.gguf)"), "{text}");
    let text = koerper(get_cookie(&server, &cookie, "/api/backends"));
    sauber("backends", &text);
    assert!(text.contains("starts on run (haupt-modell.gguf)"), "{text}");
    // Vorschlag mit dem Pfad als Eingabe: Fehlerantwort ohne Pfad.
    let r = get_cookie(
        &server,
        &cookie,
        &format!(
            "/api/local/suggest?model={}",
            ordner.replace('/', "%2F") + "%2Fhaupt-modell.gguf"
        ),
    );
    assert_eq!(r.status().as_u16(), 409);
    sauber("suggest", &koerper(r));
    // Start einer fehlenden Datei: Fehlerantwort ohne Pfad, Diagnose im Audit-Log.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/servers/fehlt/start",
        serde_json::json!({}),
    );
    assert_eq!(r.status().as_u16(), 409);
    sauber("start-fehlt", &koerper(r));
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("Kunden-Geheim-Ablage"), "Audit: {audit}");
    // Start, Messen ohne model (der Server loest das Modell aus der Konfiguration auf), Stopp.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/start",
        serde_json::json!({}),
    );
    let (status, text) = (r.status().as_u16(), koerper(r));
    assert_eq!(status, 200, "{text}");
    sauber("start", &text);
    let text = koerper(get_cookie(&server, &cookie, "/api/local/servers"));
    sauber("servers-laufend", &text);
    let r = post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/stop",
        serde_json::json!({}),
    );
    sauber("stop", &koerper(r));
    // Messen ohne `model`: genau ein Server noetig, sonst 400; unbekannter Server 409.
    for body in [
        serde_json::json!({}),
        serde_json::json!({"servers": ["llama", "fehlt"]}),
    ] {
        let r = post_json(&server, &cookie, "/api/local/bench", body);
        assert_eq!(r.status().as_u16(), 400);
        sauber("bench-ohne-modell", &koerper(r));
    }
    let r = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"servers": ["nix"]}),
    );
    assert_eq!(r.status().as_u16(), 409);
    assert!(koerper(r).contains("server_unknown"));
    for body in [
        serde_json::json!({"servers": ["llama"], "runs": 1, "prompt_tokens": 16, "gen_tokens": 8}),
        // Ein Aufrufer mit dem vollen Pfad (wie die CLI) bekommt trotzdem nur den Namen zurueck.
        serde_json::json!({"model": haupt, "servers": ["llama"], "runs": 1, "prompt_tokens": 16, "gen_tokens": 8}),
    ] {
        let r = post_json(&server, &cookie, "/api/local/bench", body);
        assert_eq!(r.status().as_u16(), 202);
        let z = auf_zustand_warten(&server, &cookie, "done");
        let text = z.to_string();
        sauber("bench", &text);
        let e = &z["result"]["results"][0];
        // Die Messung lief wirklich (Fake-Werte), ohne Hinweis und ohne Aufraeum-Problem.
        assert_eq!(e["runs"].as_array().map(Vec::len), Some(1), "{text}");
        assert_eq!(e["median_gen_tps"], 100.0, "{text}");
        assert_eq!(e["median_prompt_tps"], 2000.0, "{text}");
        assert!(
            e["hinweis"].is_null() && e["bereinigung"].is_null(),
            "{text}"
        );
        assert_eq!(e["server"], "llama", "{text}");
        assert_eq!(e["model"], "haupt-modell.gguf", "{text}");
        assert_eq!(e["settings"]["model_name"], "haupt-modell.gguf", "{text}");
        assert_eq!(
            e["settings"]["draft_model_name"], "entwurf-modell.gguf",
            "{text}"
        );
        assert!(e["settings"].get("model").is_none(), "{text}");
        assert_eq!(e["settings"]["model_source"], "file", "{text}");
        sauber(
            "bench-status",
            &koerper(get_cookie(&server, &cookie, "/api/local/bench")),
        );
    }
    // Fremdes Server-Praefix vor dem Pfad (der Server `fehlt` ist anders konfiguriert und wird
    // uebersprungen): das Ergebnis traegt trotzdem keinen Pfad.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"model": format!("llama:{}", haupt.display()), "servers": ["fehlt"], "runs": 1}),
    );
    assert_eq!(r.status().as_u16(), 202);
    let z = auf_zustand_warten(&server, &cookie, "done");
    let text = z.to_string();
    sauber("bench-praefix", &text);
    assert_eq!(
        z["result"]["results"][0]["model"], "haupt-modell.gguf",
        "{text}"
    );
    assert!(z["result"]["results"][0]["hinweis"].is_string(), "{text}");
    sauber(
        "bench-praefix-status",
        &koerper(get_cookie(&server, &cookie, "/api/local/bench")),
    );
    // Entfernen.
    for name in ["llama", "fehlt"] {
        let r = post_json(
            &server,
            &cookie,
            &format!("/api/local/servers/{name}/remove"),
            serde_json::json!({}),
        );
        assert_eq!(r.status().as_u16(), 200);
        sauber("remove", &koerper(r));
    }
    server.stoppen();
}

fn langsames_fake_ollama() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    thread::spawn(move || {
        for s in l.incoming().flatten() {
            thread::spawn(move || {
                use std::io::{Read, Write};
                let mut s = s;
                let mut roh: Vec<u8> = Vec::new();
                let mut puffer = vec![0u8; 65536];
                loop {
                    let n = s.read(&mut puffer).unwrap_or(0);
                    roh.extend_from_slice(&puffer[..n]);
                    let text = String::from_utf8_lossy(&roh).into_owned();
                    let fertig = text.split_once("\r\n\r\n").is_some_and(|(kopf, rest)| {
                        let laenge = kopf
                            .to_ascii_lowercase()
                            .split("content-length:")
                            .nth(1)
                            .and_then(|r| {
                                r.split_whitespace()
                                    .next()
                                    .and_then(|z| z.parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        rest.len() >= laenge
                    });
                    if n == 0 || fertig {
                        break;
                    }
                }
                let anfrage = String::from_utf8_lossy(&roh).into_owned();
                if anfrage.contains("\"prompt\"") {
                    thread::sleep(Duration::from_secs(60));
                }
                let koerper = r#"{"models":[]}"#;
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{koerper}",
                    koerper.len()
                );
            });
        }
    });
    port
}

fn bench_zustand(server: &Server, cookie: &str) -> Value {
    json_antwort(get_cookie(server, cookie, "/api/local/bench"))
}

fn auf_zustand_warten(server: &Server, cookie: &str, ziel: &str) -> Value {
    let ende = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let z = bench_zustand(server, cookie);
        if z["state"] == ziel {
            return z;
        }
        assert!(
            std::time::Instant::now() < ende,
            "Zustand {ziel} nicht erreicht: {z}"
        );
        thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn bench_laeuft_im_hintergrund_und_laesst_sich_abbrechen() {
    let (_verz, daten, _cwd, home) = neues_umfeld();
    let po = langsames_fake_ollama();
    let url = format!("http://127.0.0.1:{po}/v1");
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_LOCAL_BASE_URL", url.as_str()),
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
        ],
    );
    let cookie = anmelden(&server);
    assert_eq!(bench_zustand(&server, &cookie)["state"], "idle");
    assert_eq!(
        post_json(
            &server,
            &cookie,
            "/api/local/bench/cancel",
            serde_json::json!({})
        )
        .status()
        .as_u16(),
        409
    );
    // Ungueltige Parameter: der Auftrag scheitert mit kurzer Meldung.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"model": "fake:1", "runs": 6}),
    );
    assert_eq!(r.status().as_u16(), 202);
    let z = auf_zustand_warten(&server, &cookie, "failed");
    assert_eq!(z["category"], "config_invalid", "{z}");
    // Langer Auftrag: laeuft, zweiter wird abgewiesen, Abbruch gibt alles frei.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"model": "fake:1", "runs": 1, "servers": ["ollama"]}),
    );
    assert_eq!(r.status().as_u16(), 202);
    assert_eq!(bench_zustand(&server, &cookie)["state"], "running");
    let zweiter = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"model": "fake:1"}),
    );
    assert_eq!(zweiter.status().as_u16(), 409);
    thread::sleep(Duration::from_millis(800));
    let c = post_json(
        &server,
        &cookie,
        "/api/local/bench/cancel",
        serde_json::json!({}),
    );
    assert_eq!(c.status().as_u16(), 200);
    let z = auf_zustand_warten(&server, &cookie, "cancelled");
    assert_eq!(z["category"], "aborted", "{z}");
    // Danach ist die Sperre frei.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"model": "fake:1", "runs": 1, "servers": ["ollama"]}),
    );
    assert_eq!(r.status().as_u16(), 202);
    post_json(
        &server,
        &cookie,
        "/api/local/bench/cancel",
        serde_json::json!({}),
    );
    auf_zustand_warten(&server, &cookie, "cancelled");
    server.stoppen();
}

#[test]
fn llama_web_antworten_enthalten_keine_pfade_oder_freitexte() {
    if !llama_voraussetzungen() {
        return;
    }
    const PFAD: &str = "/home/u/Kunde Geheim.gguf";
    let (_verz, daten, _cwd, home) = neues_umfeld();
    let fake = kalnor_bin().parent().unwrap().join("fakellama");
    let fake_text = fake.to_string_lossy().into_owned();
    leere_serverliste(&home.join(".config/kalnor"));
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_LLAMA_SERVER", fake_text.as_str()),
            KONFIG_STATT_STANDARD_SERVER,
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
        ],
    );
    let cookie = anmelden(&server);
    let port = portvergabe::freier_port();
    let sauber = |was: &str, text: &str| {
        for muster in ["Kunde", "Geheim", "/home", "<Pfad>"] {
            assert!(!text.contains(muster), "{was}: {muster} in {text}");
        }
    };
    // Anlegen mit ungueltiger Konfiguration (Pfad in der Eingabe): 400 mit Kategorie.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "base_url": "http://192.168.1.2:8091/v1",
                           "managed": {"model": PFAD}}),
    );
    assert_eq!(r.status().as_u16(), 400);
    let t = koerper(r);
    sauber("anlegen", &t);
    assert!(t.contains("config_invalid"), "{t}");
    // Anlegen mit Pfad-Modell, das nicht existiert.
    let ok = post_json(
        &server,
        &cookie,
        "/api/local/managed",
        serde_json::json!({"name": "llama", "base_url": format!("http://127.0.0.1:{port}/v1"),
                           "managed": {"model": PFAD}}),
    );
    assert_eq!(ok.status().as_u16(), 200);
    // Liste: kein Log-Ende, Hinweis auf die CLI; die eigene Konfiguration bleibt ausgenommen.
    let mut liste = json_antwort(get_cookie(&server, &cookie, "/api/local/managed"));
    assert!(liste["servers"][0].get("log_tail").is_none(), "{liste}");
    assert_eq!(
        liste["servers"][0]["logs_hint"],
        "Logs: kalnor local status llama"
    );
    liste["servers"][0]["config"] = Value::Null;
    sauber("liste", &liste.to_string());
    // Start: Modell-Datei fehlt.
    let start = post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/start",
        serde_json::json!({}),
    );
    assert_eq!(start.status().as_u16(), 409);
    let t = koerper(start);
    sauber("start", &t);
    assert!(t.contains("model_unreadable"), "{t}");
    // Stopp (nichts laeuft) und unbekannter Server.
    let stopp = post_json(
        &server,
        &cookie,
        "/api/local/servers/llama/stop",
        serde_json::json!({}),
    );
    sauber("stop", &koerper(stopp));
    let nix = post_json(
        &server,
        &cookie,
        "/api/local/servers/Kunde-Geheim/stop",
        serde_json::json!({}),
    );
    assert_eq!(nix.status().as_u16(), 409);
    let t = koerper(nix);
    assert!(t.contains("server_unknown"), "{t}");
    // Suggest mit Pfad.
    let r = get_cookie(
        &server,
        &cookie,
        "/api/local/suggest?model=%2Fhome%2Fu%2FKunde%20Geheim.gguf",
    );
    assert_eq!(r.status().as_u16(), 409);
    sauber("suggest", &koerper(r));
    // Bench: scheitert je Server; Freitexte werden durch feste Hinweise ersetzt.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"model": PFAD, "servers": ["llama"], "runs": 1}),
    );
    assert_eq!(r.status().as_u16(), 202);
    let z = auf_zustand_warten(&server, &cookie, "done");
    let t = z["result"]["results"].to_string();
    assert!(t.contains("Measurement incomplete"), "{t}");
    let mut z2 = z.clone();
    z2["result"]["results"][0]["model"] = Value::Null;
    z2["result"]["results"][0]["settings"] = Value::Null;
    sauber("bench", &z2.to_string());
    // Bench-Fehlerauftrag (ungueltige Parameter): Kategorie statt Freitext.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/bench",
        serde_json::json!({"model": PFAD, "runs": 6}),
    );
    assert_eq!(r.status().as_u16(), 202);
    let z = auf_zustand_warten(&server, &cookie, "failed");
    sauber("bench-fehler", &z.to_string());
    assert_eq!(z["category"], "config_invalid", "{z}");
    // Die Diagnose steht im Audit-Log.
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("Geheim"), "Audit: {audit}");
    // Kaputte Konfigurationsdatei (Pfad im serde-Fehler): Serverliste und Backend-Grund
    // zeigen nur Kategorie und festen Kurztext.
    let konfig = home.join(".config/kalnor");
    fs::create_dir_all(&konfig).unwrap();
    fs::write(
        konfig.join("local-servers.json"),
        format!(
            r#"{{"version":1,"servers":[{{"name":"a","kind":"llamacpp","base_url":"http://127.0.0.1:1/v1","managed":{{"model":"{PFAD}","/home/u/Kunde Geheim":1}}}}]}}"#
        ),
    )
    .unwrap();
    let r = get_cookie(&server, &cookie, "/api/local/servers");
    assert_eq!(r.status().as_u16(), 409);
    let t = koerper(r);
    sauber("servers", &t);
    assert!(t.contains("config_invalid"), "{t}");
    let t = koerper(get_cookie(&server, &cookie, "/api/backends"));
    sauber("backends", &t);
    assert!(t.contains("config_invalid"), "{t}");
    server.stoppen();
}

// ---------- Struktur ----------

pub(super) const EINGEBETTETE_CSS: &[(&str, &str)] = &[
    (
        "css/tokens.css",
        include_str!("../../src/web/css/tokens.css"),
    ),
    (
        "css/themes.css",
        include_str!("../../src/web/css/themes.css"),
    ),
    ("css/base.css", include_str!("../../src/web/css/base.css")),
    (
        "css/layout.css",
        include_str!("../../src/web/css/layout.css"),
    ),
    (
        "css/components.css",
        include_str!("../../src/web/css/components.css"),
    ),
    ("css/views.css", include_str!("../../src/web/css/views.css")),
    ("app.css", include_str!("../../src/web/app.css")),
];

pub(super) const EINGEBETTETE_JS: &[(&str, &str)] = &[
    ("app.js", include_str!("../../src/web/app.js")),
    ("app/main.js", include_str!("../../src/web/app/main.js")),
    (
        "app/cockpit.js",
        include_str!("../../src/web/app/cockpit.js"),
    ),
    ("app/dom.js", include_str!("../../src/web/app/dom.js")),
    (
        "app/palette.js",
        include_str!("../../src/web/app/palette.js"),
    ),
    (
        "app/diff_select.js",
        include_str!("../../src/web/app/diff_select.js"),
    ),
    (
        "app/plan_gate.js",
        include_str!("../../src/web/app/plan_gate.js"),
    ),
    (
        "app/branches.js",
        include_str!("../../src/web/app/branches.js"),
    ),
    ("app/inbox.js", include_str!("../../src/web/app/inbox.js")),
    (
        "app/hardware.js",
        include_str!("../../src/web/app/hardware.js"),
    ),
    (
        "app/project_context.js",
        include_str!("../../src/web/app/project_context.js"),
    ),
    (
        "app/seasonal.js",
        include_str!("../../src/web/app/seasonal.js"),
    ),
    (
        "app/side_chat.js",
        include_str!("../../src/web/app/side_chat.js"),
    ),
    (
        "app/context_doctor.js",
        include_str!("../../src/web/app/context_doctor.js"),
    ),
    (
        "app/bundles.js",
        include_str!("../../src/web/app/bundles.js"),
    ),
    (
        "app/elicitation.js",
        include_str!("../../src/web/app/elicitation.js"),
    ),
    (
        "app/glossary.js",
        include_str!("../../src/web/app/glossary.js"),
    ),
    (
        "app/chain_usage.js",
        include_str!("../../src/web/app/chain_usage.js"),
    ),
    ("terminal.js", include_str!("../../src/web/terminal.js")),
];

pub(super) const ALLE_CSS: &str = concat!(
    include_str!("../../src/web/css/tokens.css"),
    "\n",
    include_str!("../../src/web/css/themes.css"),
    "\n",
    include_str!("../../src/web/css/base.css"),
    "\n",
    include_str!("../../src/web/css/layout.css"),
    "\n",
    include_str!("../../src/web/css/components.css"),
    "\n",
    include_str!("../../src/web/css/views.css"),
);

#[test]
fn eingebettete_dateien_sind_frei_von_gefaehrlichen_konstrukten() {
    let html = include_str!("../../src/web/index.html");

    let verboten = [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "eval(",
        "new Function",
        "document.write",
        "setAttribute",
        ".href=",
        ".src=",
        "srcdoc",
        "javascript:",
        "DOMParser",
    ];
    let mut alle: Vec<(&str, &str)> = vec![("index.html", html)];
    alle.extend_from_slice(EINGEBETTETE_CSS);
    alle.extend_from_slice(EINGEBETTETE_JS);
    for (name, text) in alle {
        for muster in verboten {
            assert!(!text.contains(muster), "{name} enthaelt {muster}");
        }
        assert!(!hat_on_attribute(text), "{name} enthaelt on*-Attribut");
        assert!(!text.contains("style="), "{name} enthaelt style=-Attribut");
    }

    assert!(!html.contains("<script>"), "kein Inline-Script erlaubt");
    assert!(html.contains("<script src=\"/app.js\" defer></script>"));
    assert!(html.contains(
        "<link id=\"app-favicon\" rel=\"icon\" type=\"image/svg+xml\" href=\"/favicon.svg\">"
    ));
    let css_links = [
        "<link rel=\"stylesheet\" href=\"/css/tokens.css\">",
        "<link rel=\"stylesheet\" href=\"/css/themes.css\">",
        "<link rel=\"stylesheet\" href=\"/css/base.css\">",
        "<link rel=\"stylesheet\" href=\"/css/layout.css\">",
        "<link rel=\"stylesheet\" href=\"/css/components.css\">",
        "<link rel=\"stylesheet\" href=\"/css/views.css\">",
    ];
    let mut letzte_pos = 0;
    for link in css_links {
        let pos = html
            .find(link)
            .unwrap_or_else(|| panic!("index.html ohne {link}"));
        assert!(
            pos >= letzte_pos,
            "CSS-Layer-Reihenfolge verletzt bei {link}"
        );
        letzte_pos = pos;
    }
    assert_eq!(
        html.matches("<script").count(),
        2,
        "nur Bootstrap und /app.js einbinden"
    );
    assert!(html.contains("<script src=\"/app/theme-bootstrap.js\"></script>"));
    assert!(html.contains(
        "<link rel=\"manifest\" href=\"/manifest.webmanifest\" crossorigin=\"use-credentials\">"
    ));
    assert_eq!(
        html.matches("<link").count(),
        3 + css_links.len(),
        "nur Favicon, PWA-Manifest, sechs CSS-Assets und die validierte Paket-CSS einbinden"
    );
}

#[test]
fn modulare_asset_routen_mit_allowlist_und_schutz() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);

    // Ohne Sitzung muessen alle Asset-Routen mit 401 abgewiesen werden.
    for pfad in ["/css/tokens.css", "/css/views.css", "/app/main.js"] {
        assert_eq!(
            get(&server, pfad).status().as_u16(),
            401,
            "{pfad} nur mit Sitzung"
        );
    }

    let cookie = anmelden(&server);
    for datei in [
        "tokens.css",
        "themes.css",
        "base.css",
        "layout.css",
        "components.css",
        "views.css",
    ] {
        let mut antwort = get_cookie(&server, &cookie, &format!("/css/{datei}"));
        assert_eq!(antwort.status().as_u16(), 200, "/css/{datei}");
        assert_eq!(
            antwort
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("text/css; charset=utf-8"),
            "Content-Type /css/{datei}"
        );
        assert!(
            antwort.headers().get("content-security-policy").is_some(),
            "CSP-Header fehlt bei /css/{datei}"
        );
        let text = antwort.body_mut().read_to_string().expect("CSS-Body");
        assert!(text.contains("@layer"), "/css/{datei} ohne @layer");
    }

    for js_datei in [
        "main.js",
        "cockpit.js",
        "dom.js",
        "palette.js",
        "diff_select.js",
        "plan_gate.js",
        "branches.js",
        "inbox.js",
        "project_context.js",
    ] {
        let mut js_antwort = get_cookie(&server, &cookie, &format!("/app/{js_datei}"));
        assert_eq!(js_antwort.status().as_u16(), 200, "/app/{js_datei}");
        assert_eq!(
            js_antwort
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("text/javascript; charset=utf-8"),
            "Content-Type /app/{js_datei}"
        );
        assert!(
            js_antwort
                .headers()
                .get("content-security-policy")
                .is_some(),
            "CSP-Header fehlt bei /app/{js_datei}"
        );
        let js_text = js_antwort.body_mut().read_to_string().expect("JS-Body");
        if js_datei == "main.js" {
            assert!(
                js_text.contains("UI_STRANGLER_PHASE"),
                "/app/main.js Inhalt unerwartet"
            );
        } else {
            assert!(!js_text.is_empty(), "/app/{js_datei} darf nicht leer sein");
        }
    }

    // Unbekannte Namen und Pfad-Traversal liefern immer 404.
    for ungueltig in [
        "/css/unbekannt.css",
        "/css/..%2Fmod.rs",
        "/app/unbekannt.js",
        "/app/..%2Fmod.rs",
    ] {
        assert_eq!(
            get_cookie(&server, &cookie, ungueltig).status().as_u16(),
            404,
            "{ungueltig} muss 404 liefern"
        );
    }
    server.stoppen();
}

#[test]
fn cockpit_phase2_und_3_struktur_und_es_module_tests() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    for marker in [
        "id=\"palette-knopf\"",
        "id=\"dlg-palette\"",
        "id=\"palette-eingabe\"",
        "id=\"palette-backend\"",
        "id=\"palette-liste\"",
        "id=\"k-plan-gate\"",
        "id=\"k-plan-inhalt\"",
        "id=\"k-plan-hinweis\"",
        "id=\"k-plan-freigeben\"",
        "id=\"k-plan-abbrechen\"",
        "id=\"nk-pause-after-plan\"",
        "id=\"a-auswahl-uebernehmen\"",
        "id=\"a-auswahl-leiste\"",
        "id=\"a-auswahl-zaehler\"",
        "id=\"a-auswahl-alle\"",
        "id=\"projekt-instruktionen\"",
        "id=\"projekt-backend\"",
        "id=\"projekt-modell\"",
        "id=\"projekt-zugriff\"",
        "id=\"projekt-mcp\"",
        "id=\"projekt-notizen\"",
    ] {
        assert!(html.contains(marker), "index.html ohne {marker}");
    }
    assert!(!css.contains("999px"), "keine 999px-Pille im CSS");
    for (name, text) in EINGEBETTETE_JS {
        if name.starts_with("app/") {
            assert!(!text.contains(".style"), "{name} darf kein .style nutzen");
        }
    }

    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("node fehlt: cockpit_modules.mjs übersprungen");
        return;
    }
    let aus = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/js/cockpit_modules.mjs"
        ))
        .output()
        .expect("node");
    assert!(
        aus.status.success(),
        "cockpit_modules.mjs fehlgeschlagen: {}",
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// P1c-Struktur: Die Schrift kommt nur aus dem Binary ueber `/schrift/…` desselben Origins.
#[test]
fn schrift_route_liefert_woff2_und_ofl_text() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    assert_eq!(
        get(&server, "/schrift/kalnor-sans-400.woff2")
            .status()
            .as_u16(),
        401,
        "Schrift nur mit Sitzung"
    );
    let cookie = anmelden(&server);
    for name in [
        "kalnor-sans-400.woff2",
        "kalnor-sans-500.woff2",
        "kalnor-sans-600.woff2",
        "kalnor-mono-400.woff2",
    ] {
        let mut antwort = get_cookie(&server, &cookie, &format!("/schrift/{name}"));
        assert_eq!(antwort.status().as_u16(), 200, "{name}");
        assert_eq!(
            antwort
                .headers()
                .get("content-type")
                .and_then(|wert| wert.to_str().ok()),
            Some("font/woff2"),
            "{name}"
        );
        let csp = antwort
            .headers()
            .get("content-security-policy")
            .and_then(|wert| wert.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        assert!(csp.starts_with(CSP_HAUPT_BASIS), "CSP bei {name}: {csp}");
        let bytes = antwort.body_mut().read_to_vec().expect("Schriftdaten");
        assert!(bytes.starts_with(b"wOF2"), "{name} ist kein woff2");
        assert!(
            bytes.len() > 4000 && bytes.len() < 120_000,
            "{name}: {} Byte",
            bytes.len()
        );
    }
    let lizenz = get_cookie(&server, &cookie, "/schrift/OFL.txt");
    assert_eq!(lizenz.status().as_u16(), 200);
    let text = koerper(lizenz);
    assert!(text.contains("SIL OPEN FONT LICENSE Version 1.1"));
    assert!(text.contains("Reserved Font Name"));
    for pfad in [
        "/schrift/unbekannt.woff2",
        "/schrift/..%2Fmod.rs",
        "/schrift/kalnor-sans-700.woff2",
    ] {
        assert_eq!(
            get_cookie(&server, &cookie, pfad).status().as_u16(),
            404,
            "{pfad}"
        );
    }
    server.stoppen();
}
