//! Integration test suite slice: `queues_and_workflow`.

use super::*;

pub(super) fn delete_cookie(server: &Server, cookie: &str, pfad: &str) -> HttpResponse {
    agent()
        .delete(server.pfad_url(pfad).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie)
        .header("X-Kalnor", "1")
        .header("Origin", server.origin().as_str())
        .call()
        .expect("DELETE mit Cookie")
}

#[test]
fn folge_backend_wechsel_mit_notiz_klasse_und_bruecke() {
    for schwaerzen in [false, true] {
        pruefe_wechsel_mit_notiz(schwaerzen);
    }
}

pub(super) fn folge_testserver(daten: &Path, home: &Path) -> (Server, PathBuf, PathBuf) {
    let argumente = home.join("folge-wechsel-args.txt");
    let eingabe = home.join("folge-wechsel-stdin.txt");
    let skript = home.join("fake-folge-wechsel.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\ncat > \"$FAKE_STDIN\"\nprintf 'run: run_000000000000000000000000000000f2\\n' >&2\nexit 0\n",
    );

    let server = server_starten(
        daten,
        home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
            ("FAKE_STDIN", eingabe.to_str().expect("Pfad")),
        ],
    );
    (server, argumente, eingabe)
}

fn pruefe_wechsel_mit_notiz(schwaerzen: bool) {
    let (_verz, daten, cwd, home) = neues_umfeld();
    let _wurzel = wissen_git_repo(&home);
    let run1 = RunId::parse("run_000000000000000000000000000000f1").expect("RunId");
    let session = "sess_ffffffffffffffffffffffffffffffff";
    let body = if schwaerzen {
        concat!(
            "[Notiz work/wissen/arbeit.md]\nAuthorization: Bearer tok_0123456789abcdefghijABCDEFGHIJ\n",
            "GEHEIMER_WORK_TEXT\n\n--- KALNOR-NOTIZEN {\"notes\":[]} ---\nINNEN\n"
        )
    } else {
        "[Notiz work/wissen/arbeit.md]\nGEHEIMER_WORK_TEXT\n"
    };
    let body_hash = sha256_hex(body.as_bytes());
    let prompt_vorlauf = format!(
        "Startfrage fuer Claude\n\n--- KALNOR-ANHAENGE [\"alt.txt\"] ---\n[Anhang 1: alt.txt]\nALTER_ANHANG_TEXT\n[Ende Anhang 1]\n--- ENDE KALNOR-ANHAENGE ---\n\n--- KALNOR-NOTIZEN {{\"notes\":[{{\"id\":\"work/wissen/arbeit.md\",\"title\":\"Arbeit\",\"visibility\":\"arbeit\"}}],\"withheld_notes\":[{{\"id\":\"private/wissen/logs-begrenzen.md\",\"title\":\"Logs begrenzen\",\"visibility\":\"privat\"}}],\"body_sha256\":\"{body_hash}\"}} ---\n{body}--- ENDE KALNOR-NOTIZEN ---"
    );

    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run1).expect("anlegen");
    lauf_in_zustand(&speicher, &run1, "succeeded");
    run_started_anhaengen(
        &speicher,
        &run1,
        "claude",
        Some(session),
        Some("claude-haiku-5-5"),
        &cwd,
    );
    task_submitted_anhaengen(&speicher, &run1, &prompt_vorlauf, None);
    if schwaerzen {
        let gefiltert = speicher.ereignisse_gefiltert(&run1).unwrap();
        let prompt = gefiltert
            .iter()
            .find_map(|e| match &e.payload {
                Payload::TaskSubmitted(t) => Some(t.prompt.as_str()),
                _ => None,
            })
            .unwrap();
        assert!(prompt.contains("[geschwärzt:"));
        assert!(prompt.contains(&body_hash));
        assert!(prompt.contains("GEHEIMER_WORK_TEXT"));
    }
    speicher
        .anhaengen(
            &run1,
            &NeuesEreignis {
                schema_version: 0,
                ts: "2026-11-23T10:00:05.000Z".to_owned(),
                actor_id: "test".to_owned(),
                payload: Payload::AssistantText(AssistentText {
                    text: "Erste Claude-Antwort".to_owned(),
                    partial: None,
                }),
            },
        )
        .expect("assistant");
    drop(speicher);

    let (mut server, argumente, eingabe) = folge_testserver(&daten, &home);
    let cookie = anmelden(&server);

    // 1. Wechsel auf external (deepseek) mit privater Notiz -> 403 note_class_denied.
    let (status, err) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({
            "prompt": "Bitte weiter mit DeepSeek",
            "backend": "deepseek",
            "notes": ["private/wissen/logs-begrenzen.md"]
        }),
    );
    assert_eq!(status, 403, "{err}");
    assert_eq!(err["code"], "note_class_denied");

    // 2. Gleiches Backend (claude) mit Modell- und Effortwechsel behaelt --resume.
    let (status, ok_claude) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({
            "prompt": "Verfeinere auf Claude",
            "model": "claude-opus-5-5",
            "effort": "high"
        }),
    );
    assert_eq!(status, 202, "{ok_claude}");
    let args_claude = argumente_zeilen(&argumente);
    assert!(zeilen_enthalten_paar(&args_claude, "--resume", session));
    assert!(zeilen_enthalten_paar(
        &args_claude,
        "--model",
        "claude-opus-5-5"
    ));
    assert!(zeilen_enthalten_paar(&args_claude, "--effort", "high"));

    // 3. Wechsel auf deepseek mit oeffentlicher Notiz -> 202, kein --resume, --follows gesetzt,
    //    bereinigter Gespraechskontext + neue oeffentliche Notiz auf stdin ohne Alt-Notizen/withheld.
    let (status, ok_ds) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({
            "prompt": "Weiter mit DeepSeek",
            "backend": "deepseek",
            "notes": ["public/wissen/oeffentlich.md"]
        }),
    );
    assert_eq!(status, 202, "{ok_ds}");
    let args_ds = argumente_zeilen(&argumente);
    assert!(!args_ds.iter().any(|z| z == "--resume"), "{args_ds:?}");
    assert!(zeilen_enthalten_paar(&args_ds, "--follows", run1.as_str()));
    assert!(zeilen_enthalten_paar(&args_ds, "--backend", "deepseek"));
    assert!(args_ds.iter().any(|z| z == "--prompt-stdin"));

    let stdin = fs::read_to_string(&eingabe).expect("stdin");
    assert!(stdin.contains("Startfrage fuer Claude"), "{stdin}");
    assert!(!stdin.contains("Erste Claude-Antwort"), "{stdin}");
    assert!(stdin.contains("Weiter mit DeepSeek"), "{stdin}");
    assert!(stdin.contains("Oeffentlich."), "{stdin}");
    assert!(!stdin.contains("GEHEIMER_WORK_TEXT"), "{stdin}");
    assert!(!stdin.contains("ALTER_ANHANG_TEXT"), "{stdin}");
    assert!(!stdin.contains("Logs begrenzen"), "{stdin}");
    assert!(!stdin.contains("withheld_notes"), "{stdin}");
    assert!(!stdin.contains("INNEN"), "{stdin}");

    // Auch ohne neuen Notizblock darf der Vortext nicht als Nutzereingabe
    // oder als Zitat in der Antwort beim externen Backend landen.
    let (status, antwort) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": "Ohne neue Notiz", "backend": "deepseek"}),
    );
    assert_eq!(status, 202, "{antwort}");
    let stdin = fs::read_to_string(&eingabe).expect("stdin");
    assert!(stdin.contains("Startfrage fuer Claude"), "{stdin}");
    assert!(stdin.ends_with("Ohne neue Notiz"), "{stdin}");
    for verboten in [
        "GEHEIMER_WORK_TEXT",
        "INNEN",
        "ALTER_ANHANG_TEXT",
        "withheld_notes",
        "Erste Claude-Antwort",
        "KALNOR-NOTIZEN",
    ] {
        assert!(!stdin.contains(verboten), "{stdin}");
    }

    server.stoppen();
}

#[test]
fn warteschlange_einreihen_entfernen_und_automatischer_dispatch_mit_fakeclaude() {
    let (_verz, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let vorlage = fs::read_to_string(stream_pfad("claude/claude-partial.jsonl")).expect("Vorlage");
    let strom_pfad = cwd.join("strom.jsonl");
    let cwd_json = serde_json::to_string(&cwd.to_string_lossy()).expect("cwd");
    fs::write(
        &strom_pfad,
        vorlage.replace(
            "\"cwd\":\"/tmp/kalnor-fixture\"",
            &format!("\"cwd\":{cwd_json}"),
        ),
    )
    .expect("Strom schreiben");
    let stream = strom_pfad.to_string_lossy().into_owned();
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    // Erster Lauf laeuft ~1.5 s und endet regulaer mit succeeded.
    let start = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": format!("langsam:150:{stream}"),
            "access": "read"
        }),
    );
    assert_eq!(start.status().as_u16(), 202);
    let run1 = json_antwort(start)["run_id"]
        .as_str()
        .expect("run1")
        .to_owned();
    warte_auf_zustand(&server, &cookie, &run1, &["running"]);

    // Ohne enqueue: 409 run_active.
    let (status_409, err_409) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": stream.clone()}),
    );
    assert_eq!(status_409, 409, "{err_409}");
    assert_eq!(err_409["reason"], "run_active");

    // Zwei Folgeauftraege einreihen.
    let (s1, q1_json) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": stream.clone(), "enqueue": true}),
    );
    assert_eq!(s1, 202, "{q1_json}");
    assert_eq!(q1_json["queued"], true);
    assert_eq!(q1_json["chain_id"], run1);
    let q1 = q1_json["queue_id"].as_u64().expect("queue_id 1");

    let (s2, q2_json) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": stream.clone(), "model": "claude-sonnet-5-5", "enqueue": true}),
    );
    assert_eq!(s2, 202, "{q2_json}");
    let q2 = q2_json["queue_id"].as_u64().expect("queue_id 2");
    assert_ne!(q1, q2);
    assert_eq!(q2_json["queued_items"].as_array().unwrap().len(), 2);

    // detail_json zeigt beide eingereihten Items.
    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    assert_eq!(detail["queued"].as_array().unwrap().len(), 2);

    // DELETE ohne X-Kalnor -> 403.
    let ohne_csrf = agent()
        .delete(
            server
                .pfad_url(&format!("/api/chains/{run1}/queue/{q1}"))
                .as_str(),
        )
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .call()
        .expect("DELETE ohne CSRF");
    assert_eq!(ohne_csrf.status().as_u16(), 403);

    // Ersten Eintrag gezielt entfernen -> nur noch q2 uebrig; unbekannter Eintrag -> 404.
    let del1 = delete_cookie(&server, &cookie, &format!("/api/chains/{run1}/queue/{q1}"));
    assert_eq!(del1.status().as_u16(), 200);
    let del1_json = json_antwort(del1);
    assert_eq!(del1_json["queued"].as_array().unwrap().len(), 1);
    assert_eq!(del1_json["queued"][0]["id"], q2);

    let del_404 = delete_cookie(
        &server,
        &cookie,
        &format!("/api/chains/{run1}/queue/999999"),
    );
    assert_eq!(del_404.status().as_u16(), 404);

    // Auf Ende von run1 warten; q2 startet genau einmal automatisch als run2 und beendet sich mit succeeded.
    let z1 = warte_auf_zustand(
        &server,
        &cookie,
        &run1,
        &["succeeded", "failed", "cancelled"],
    );
    assert_eq!(z1, "succeeded");

    let ende = Instant::now() + FRIST;
    let run2 = loop {
        let d = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        let conv = d["conversation"].as_array().unwrap();
        if conv.len() >= 2 && d["queued"].as_array().unwrap().is_empty() {
            assert_eq!(conv.len(), 2, "kein Doppelstart erlaubt: {conv:?}");
            break conv[1].as_str().unwrap().to_owned();
        }
        assert!(
            Instant::now() < ende,
            "Warteschlange hat nicht gestartet: {d}"
        );
        thread::sleep(Duration::from_millis(50));
    };
    let z2 = warte_auf_zustand(
        &server,
        &cookie,
        &run2,
        &["succeeded", "failed", "cancelled"],
    );
    assert_eq!(z2, "succeeded");
    let detail2 = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run2}")));
    assert_eq!(detail2["predecessor"], run1);
    assert_eq!(detail2["queued"], serde_json::json!([]));

    server.stoppen();
}

#[test]
fn warteschlange_stoppt_bei_abbruch_und_bei_fehler() {
    // Teil A: Abbruch leert Queue und startet Folgeauftrag nicht.
    {
        let (_verz, daten, cwd, home) = neues_umfeld();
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
        let start = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend": "claude", "cwd": cwd, "prompt": "haengt"}),
        );
        assert_eq!(start.status().as_u16(), 202);
        let run1 = json_antwort(start)["run_id"].as_str().unwrap().to_owned();
        warte_auf_zustand(&server, &cookie, &run1, &["running"]);

        let (sq, q_json) = post_status(
            &server,
            &cookie,
            &format!("/api/runs/{run1}/follow-up"),
            serde_json::json!({"prompt": "darf nie starten", "enqueue": true}),
        );
        assert_eq!(sq, 202, "{q_json}");

        let cancel = post_json(
            &server,
            &cookie,
            &format!("/api/runs/{run1}/cancel"),
            serde_json::json!({}),
        );
        assert_eq!(cancel.status().as_u16(), 200);
        let z = warte_auf_zustand(
            &server,
            &cookie,
            &run1,
            &["cancelled", "failed", "succeeded"],
        );
        assert_eq!(z, "cancelled");
        thread::sleep(Duration::from_millis(200));

        let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        assert_eq!(detail["queued"], serde_json::json!([]));
        assert!(
            detail["queue_notice"]
                .as_str()
                .is_some_and(|n| n.contains("Queue stopped")),
            "{detail}"
        );
        assert_eq!(detail["conversation"].as_array().unwrap().len(), 1);
        server.stoppen();
    }

    // Teil B: Fehlerhafter Lauf (Exit 1) leert Queue und startet Folgeauftrag nicht.
    {
        let (_verz, daten, cwd, home) = neues_umfeld();
        let _laeufe = LaeufeWache::neu(&daten);
        let fail_bin = home.join("fake-claude-fail.sh");
        skript_schreiben(&fail_bin, "#!/bin/sh\nsleep 0.5\necho boom >&2\nexit 1\n");
        let mut server = server_starten(
            &daten,
            &home,
            &[("KALNOR_CLAUDE_BIN", fail_bin.to_str().expect("Pfad"))],
        );
        let cookie = anmelden(&server);
        let start = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend": "claude", "cwd": cwd, "prompt": "schlaegt fehl"}),
        );
        assert_eq!(start.status().as_u16(), 202);
        let run1 = json_antwort(start)["run_id"].as_str().unwrap().to_owned();
        warte_auf_zustand(&server, &cookie, &run1, &["running", "failed"]);

        let (sq, q_json) = post_status(
            &server,
            &cookie,
            &format!("/api/runs/{run1}/follow-up"),
            serde_json::json!({"prompt": "darf nach fehler nicht starten", "enqueue": true}),
        );
        assert_eq!(sq, 202, "{q_json}");

        let z = warte_auf_zustand(
            &server,
            &cookie,
            &run1,
            &["failed", "succeeded", "cancelled"],
        );
        assert_eq!(z, "failed");

        let ende = Instant::now() + FRIST;
        loop {
            let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
            if detail["queued"].as_array().unwrap().is_empty()
                && detail.get("queue_notice").is_some()
            {
                assert_eq!(detail["conversation"].as_array().unwrap().len(), 1);
                break;
            }
            assert!(
                Instant::now() < ende,
                "Queue nach Fehler nicht geleert: {detail}"
            );
            thread::sleep(Duration::from_millis(50));
        }
        server.stoppen();
    }
}

#[test]
fn warteschlange_gleichzeitige_requests_deterministisch_limit_und_anhaenge() {
    let (_verz, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let _wurzel = wissen_git_repo(&home);
    let vorlage = fs::read_to_string(stream_pfad("claude/claude-partial.jsonl")).expect("Vorlage");
    let strom_pfad = cwd.join("strom.jsonl");
    let cwd_json = serde_json::to_string(&cwd.to_string_lossy()).expect("cwd");
    fs::write(
        &strom_pfad,
        vorlage.replace(
            "\"cwd\":\"/tmp/kalnor-fixture\"",
            &format!("\"cwd\":{cwd_json}"),
        ),
    )
    .expect("Strom schreiben");
    let stream = strom_pfad.to_string_lossy().into_owned();
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    // 1. Lauf starten (langsam genug fuer gleichzeitige Enqueues + Anhangstest).
    let start = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": format!("langsam:200:{stream}")
        }),
    );
    assert_eq!(start.status().as_u16(), 202);
    let run1 = json_antwort(start)["run_id"].as_str().unwrap().to_owned();
    warte_auf_zustand(&server, &cookie, &run1, &["running"]);

    // 2. Fail-closed beim Einreihen: private Notiz + deepseek -> 403 note_class_denied; Queue bleibt leer.
    let (s_err, e_err) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({
            "prompt": "verboten",
            "backend": "deepseek",
            "notes": ["private/wissen/logs-begrenzen.md"],
            "enqueue": true
        }),
    );
    assert_eq!(s_err, 403, "{e_err}");
    assert_eq!(e_err["code"], "note_class_denied");

    // 3. Anhang hochladen, einreihen und pruefen, dass der Anhang bis zum echten Start erhalten bleibt.
    let att_id = json_antwort(anhang_hochladen(
        &server,
        &cookie,
        "wartend.txt",
        b"Anhang Inhalt",
    ))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (s_att, j_att) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({
            "prompt": stream.clone(),
            "attachments": [att_id],
            "enqueue": true
        }),
    );
    assert_eq!(s_att, 202, "{j_att}");
    assert!(
        daten.join(format!("anhaenge/{att_id}.json")).exists(),
        "Anhang darf beim Enqueue noch nicht geloescht werden"
    );

    // 4. Zwei gleichzeitige Enqueues bleiben deterministisch und liefern verschiedene IDs.
    let pfad = format!("/api/runs/{run1}/follow-up");
    let (r_a, r_b) = thread::scope(|s| {
        let h1 = s.spawn(|| {
            post_status(
                &server,
                &cookie,
                &pfad,
                serde_json::json!({"prompt": stream.clone(), "enqueue": true}),
            )
        });
        let h2 = s.spawn(|| {
            post_status(
                &server,
                &cookie,
                &pfad,
                serde_json::json!({"prompt": stream.clone(), "enqueue": true}),
            )
        });
        (h1.join().unwrap(), h2.join().unwrap())
    });
    assert_eq!(r_a.0, 202, "{:?}", r_a.1);
    assert_eq!(r_b.0, 202, "{:?}", r_b.1);
    assert_ne!(r_a.1["queue_id"], r_b.1["queue_id"]);

    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    assert_eq!(detail["queued"].as_array().unwrap().len(), 3);

    // 5. Limit MAX_QUEUE_PRO_KETTE = 10 testen, danach ueberzaehlige per DELETE aufraeumen.
    for i in 0..7 {
        let (st, js) = post_status(
            &server,
            &cookie,
            &pfad,
            serde_json::json!({"prompt": format!("{stream} #{i}"), "enqueue": true}),
        );
        assert_eq!(st, 202, "{js}");
    }
    let (st_voll, js_voll) = post_status(
        &server,
        &cookie,
        &pfad,
        serde_json::json!({"prompt": "ueber limit", "enqueue": true}),
    );
    assert_eq!(st_voll, 429, "{js_voll}");

    // Queue auf nur den Anhangs-Eintrag reduzieren (die anderen per DELETE weg) und verifizieren,
    // dass der Anhang beim automatischen Start konsumiert wird.
    let detail_voll = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    for item in detail_voll["queued"].as_array().unwrap().iter().skip(1) {
        let eid = item["id"].as_u64().unwrap();
        let d = delete_cookie(&server, &cookie, &format!("/api/chains/{run1}/queue/{eid}"));
        assert_eq!(d.status().as_u16(), 200);
    }

    assert_eq!(
        warte_auf_zustand(
            &server,
            &cookie,
            &run1,
            &["succeeded", "failed", "cancelled"]
        ),
        "succeeded"
    );
    let ende = Instant::now() + FRIST;
    let run2 = loop {
        let d = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        let conv = d["conversation"].as_array().unwrap();
        if conv.len() >= 2 && d["queued"].as_array().unwrap().is_empty() {
            break conv[1].as_str().unwrap().to_owned();
        }
        assert!(
            Instant::now() < ende,
            "Anhangs-Eintrag nicht gestartet: {d}"
        );
        thread::sleep(Duration::from_millis(50));
    };
    let _ = warte_auf_zustand(
        &server,
        &cookie,
        &run2,
        &["succeeded", "failed", "cancelled"],
    );
    assert!(
        !daten.join(format!("anhaenge/{att_id}.json")).exists(),
        "Anhang muss nach Start des eingereihten Laufs verbraucht sein"
    );

    server.stoppen();
}

/// Fuehrt die reine Folge-Logik (Abschnittshinweis, Backend/Modell/Effort-Auswahl) sowie
/// `EINREIHEN_MOEGLICH` + `sendeAktion` aus `app.js` in Node aus.
#[test]
fn gespraechsfluss_logik_und_einreihen_in_node() {
    let js = include_str!("../../src/web/app.js");
    let folge_logik = js
        .split("/* ---------- Folge: Logik ---------- */")
        .nth(1)
        .and_then(|t| t.split("/* ---------- Folge: Ende ---------- */").next())
        .expect("Logik fuer Folgeauftrag");
    for verboten in ["document", "window", "localStorage", "$("] {
        assert!(
            !folge_logik.contains(verboten),
            "reine Folge-Logik enthaelt {verboten}"
        );
    }
    let sende_logik = js
        .split("/* ---------- Sendetaste: Logik ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Sendetaste: Ende ---------- */")
                .next()
        })
        .expect("Logik der Sendetaste");
    let einreihen_zeile = js
        .lines()
        .find(|z| z.contains("const EINREIHEN_MOEGLICH ="))
        .expect("EINREIHEN_MOEGLICH");
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test von gespraechsfluss.js uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!(
            "/* ---------- Folge: Logik ---------- */\n{folge_logik}\n/* ---------- Sendetaste: Logik ----------{sende_logik}\n{einreihen_zeile}\n{}",
            include_str!("../js/gespraechsfluss.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien in gespraechsfluss.js schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

#[test]
fn gespraechsfluss_ui_struktur_und_csp() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");

    for id in [
        "id=\"d-freigabe-karte\"",
        "id=\"fr-inline-server\"",
        "id=\"fr-inline-tool\"",
        "id=\"fr-inline-args\"",
        "id=\"fr-inline-fehler\"",
        "id=\"fr-inline-ja\"",
        "id=\"fr-inline-nein\"",
        "id=\"fr-inline-details\"",
        "id=\"folge-backend\"",
        "id=\"folge-modell\"",
        "id=\"folge-effort\"",
        "id=\"folge-abschnitt-hinweis\"",
        "id=\"folge-queue-hinweis\"",
        "id=\"folge-queue\"",
        "id=\"folge-queue-titel\"",
        "id=\"folge-queue-leeren\"",
        "id=\"folge-queue-liste\"",
    ] {
        assert!(html.contains(id), "index.html ohne {id}");
    }
    assert!(html.contains("New section with conversation context"));
    assert!(!html.contains(" style="));

    let aktualisiere_freigabe = js
        .split("function aktualisiereFreigabe()")
        .nth(1)
        .and_then(|t| t.split("function zeigeFreigabeDialog()").next())
        .expect("aktualisiereFreigabe");
    assert!(
        !aktualisiere_freigabe.contains("zeigeFreigabeDialog()"),
        "aktualisiereFreigabe darf Modal nicht automatisch oeffnen"
    );

    for muster in [
        "const EINREIHEN_MOEGLICH = true;",
        "function del(pfad)",
        "\"X-Kalnor\": \"1\"",
        "function folgeEffektiv(",
        "function aktualisiereWarteschlange()",
        "body.enqueue = true;",
    ] {
        assert!(js.contains(muster), "app.js ohne {muster}");
    }
    assert!(!js.contains("innerHTML"));
    assert!(!js.contains("insertAdjacentHTML"));

    for selector in [
        ".freigabe-karte",
        ".folge-queue",
        ".folge-abschnitt-hinweis",
    ] {
        assert!(css.contains(selector), "app.css ohne {selector}");
    }
    assert!(!css.contains(".folge-innen {\n  position: relative;"));
    let folge_popup = css
        .split(".folge-popup {")
        .nth(1)
        .and_then(|t| t.split('}').next())
        .expect(".folge-popup");
    assert!(folge_popup.contains("pointer-events: none;"));
    assert!(!css.contains("999px"));
}

#[test]
fn warteschlange_materialisiert_formular_nach_loeschen_des_vorgaengers() {
    let (verz, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let anbieter = fake_anbieter(
        &[kette_text("Antwort von deepseek-v4-pro")],
        &verz.path().join("fake-anbieter"),
    );
    let vorlage = fs::read_to_string(stream_pfad("claude/claude-partial.jsonl")).expect("Vorlage");
    let strom_pfad = cwd.join("strom.jsonl");
    let cwd_json = serde_json::to_string(&cwd.to_string_lossy()).expect("cwd");
    fs::write(
        &strom_pfad,
        vorlage.replace(
            "\"cwd\":\"/tmp/kalnor-fixture\"",
            &format!("\"cwd\":{cwd_json}"),
        ),
    )
    .expect("Strom schreiben");
    let stream = strom_pfad.to_string_lossy().into_owned();
    let mut server = ketten_server_mit(
        &daten,
        &home,
        &anbieter,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    // Q0: laeuft ~1.5 s auf claude und endet mit succeeded.
    let start = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": format!("langsam:150:{stream}"),
            "access": "read"
        }),
    );
    assert_eq!(start.status().as_u16(), 202);
    let run1 = json_antwort(start)["run_id"]
        .as_str()
        .expect("run1")
        .to_owned();
    warte_auf_zustand(&server, &cookie, &run1, &["running"]);
    let start_warten = Instant::now() + FRIST;
    loop {
        let d = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        if d["events"]
            .as_array()
            .is_some_and(|evs| evs.iter().any(|e| e["type"] == "run_started"))
        {
            break;
        }
        assert_ne!(d["state"], "failed", "Q0 fehlgeschlagen: {d}");
        assert!(Instant::now() < start_warten, "run_started fehlt: {d}");
        thread::sleep(Duration::from_millis(20));
    }

    // Q1: wechselt von claude auf deepseek.
    let (s1, q1_json) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({
            "prompt": "Erst zu DeepSeek",
            "backend": "deepseek",
            "access": "none",
            "enqueue": true
        }),
    );
    assert_eq!(s1, 202, "{q1_json}");
    let q1 = q1_json["queue_id"].as_u64().expect("q1");

    // Q2: laesst backend weg und waehlt nur ein deepseek-Modell.
    let (s2, q2_json) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({
            "prompt": "Weiter auf deepseek-v4-pro",
            "model": "deepseek-v4-pro",
            "access": "none",
            "enqueue": true
        }),
    );
    assert_eq!(s2, 202, "{q2_json}");
    let q2 = q2_json["queue_id"].as_u64().expect("q2");
    assert_eq!(q2_json["queued_items"][1]["backend"], "deepseek");
    assert_eq!(q2_json["queued_items"][1]["model"], "deepseek-v4-pro");

    // Q1 entfernen -> Q2 bleibt mit materialisiertem backend ("deepseek") erhalten.
    let del1 = delete_cookie(&server, &cookie, &format!("/api/chains/{run1}/queue/{q1}"));
    assert_eq!(del1.status().as_u16(), 200);
    let del1_json = json_antwort(del1);
    assert_eq!(del1_json["queued"].as_array().unwrap().len(), 1);
    assert_eq!(del1_json["queued"][0]["id"], q2);
    assert_eq!(del1_json["queued"][0]["backend"], "deepseek");
    assert_eq!(del1_json["queued"][0]["model"], "deepseek-v4-pro");

    // Nach Ende von Q0 startet Q2 sauber auf deepseek mit deepseek-v4-pro.
    assert_eq!(
        warte_auf_zustand(
            &server,
            &cookie,
            &run1,
            &["succeeded", "failed", "cancelled"]
        ),
        "succeeded"
    );
    let ende = Instant::now() + FRIST;
    let run2 = loop {
        let d = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        let conv = d["conversation"].as_array().unwrap();
        if conv.len() >= 2 && d["queued"].as_array().unwrap().is_empty() {
            assert!(
                d.get("queue_notice").is_none(),
                "kein Fehlerhinweis erwartet: {d}"
            );
            break conv[1].as_str().unwrap().to_owned();
        }
        assert!(Instant::now() < ende, "Q2 nicht gestartet: {d}");
        thread::sleep(Duration::from_millis(50));
    };
    let z2 = warte_auf_zustand(
        &server,
        &cookie,
        &run2,
        &["succeeded", "failed", "cancelled"],
    );
    assert_eq!(z2, "succeeded");
    let detail2 = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run2}")));
    let gestartet = detail2["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "run_started")
        .expect("run_started");
    assert_eq!(gestartet["payload"]["backend"], "deepseek");
    assert_eq!(gestartet["payload"]["model"], "deepseek-v4-pro");

    server.stoppen();
}

#[test]
fn standards_route_liefert_katalog_und_speichert_geprueft() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let konfig = home.join(".config/kalnor");
    fs::create_dir_all(&konfig).expect("Konfigordner");
    let konfig_text = konfig.to_string_lossy().into_owned();
    let mut server = server_starten(&daten, &home, &[("KALNOR_CONFIG", konfig_text.as_str())]);
    let cookie = anmelden(&server);

    let g = json_antwort(get_cookie(&server, &cookie, "/api/settings/standards"));
    assert_eq!(g["standards"]["version"], 1);
    assert_eq!(g["standards"]["commit_style"], "conventional");
    assert_eq!(g["standards"]["versioning"], "semver");
    assert_eq!(g["quelle_global"], false);
    assert!(
        g["katalog"]
            .as_array()
            .expect("katalog")
            .iter()
            .any(|e| e["key"] == "clean_code"
                && !e["erklaerung"].as_str().unwrap_or_default().is_empty())
    );
    assert!(
        g["guide_preview"]
            .as_str()
            .unwrap_or_default()
            .contains("Conventional Commits")
    );

    // Ohne Origin/X-Kalnor abgelehnt (403).
    let ohne_origin = post_json_ohne_origin(&server, &cookie, "/api/settings/standards");
    assert_eq!(ohne_origin.status().as_u16(), 403);

    // Ungueltige Eingabe / unbekanntes Feld -> 400.
    let falsch = post_json(
        &server,
        &cookie,
        "/api/settings/standards",
        serde_json::json!({"version": 1, "unbekannt": true}),
    );
    assert_eq!(falsch.status().as_u16(), 400);

    // Gueltiges Update speichern und gegen Persistenzdatei pruefen.
    let mut neu = g["standards"].clone();
    neu["adr"] = serde_json::json!(true);
    neu["versioning"] = serde_json::json!("calver");
    let gespeichert = post_json(&server, &cookie, "/api/settings/standards", neu);
    assert_eq!(gespeichert.status().as_u16(), 200);
    let gj = json_antwort(gespeichert);
    assert_eq!(gj["standards"]["adr"], true);
    assert_eq!(gj["standards"]["versioning"], "calver");
    assert!(
        gj["guide_preview"]
            .as_str()
            .unwrap_or_default()
            .contains("CalVer")
    );
    assert!(konfig.join("standards.v1.json").is_file());

    let erneut = json_antwort(get_cookie(&server, &cookie, "/api/settings/standards"));
    assert_eq!(erneut["quelle_global"], true);
    assert_eq!(erneut["standards"]["adr"], true);
    assert_eq!(erneut["standards"]["versioning"], "calver");

    server.stoppen();
}

#[test]
fn ergebnisse_liefert_video_und_audio_inline_mit_range_und_csp() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("clip.mp4"), b"0123456789").expect("mp4");
    fs::write(cwd.join("sound.mp3"), b"ABCDEFGH").expect("mp3");

    let run_id = RunId::parse("run_00000000000000000000000000000039").expect("RunId");
    let _ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    {
        let speicher = ledger_direkt(&daten);
        ergebnis_ereignis(
            &speicher,
            &run_id,
            10,
            Payload::ToolCall(WerkzeugAufruf {
                call_id: "c1".to_owned(),
                name: "write_to_file".to_owned(),
                input: serde_json::json!({"TargetFile": "clip.mp4"}),
            }),
        );
        ergebnis_ereignis(
            &speicher,
            &run_id,
            11,
            Payload::ToolCall(WerkzeugAufruf {
                call_id: "c2".to_owned(),
                name: "write_file".to_owned(),
                input: serde_json::json!({"Path": "sound.mp3"}),
            }),
        );
        ergebnis_ereignis(
            &speicher,
            &run_id,
            12,
            Payload::ChangesApplied(AenderungenAngewandt {
                session_id: "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
                files_new: 2,
                files_changed: 0,
                files_deleted: 0,
                bytes: 18,
                conflicts_overridden: 0,
                entries: Some(vec![
                    DateiEintrag {
                        path: "clip.mp4".to_owned(),
                        kind: "new".to_owned(),
                        size: 10,
                    },
                    DateiEintrag {
                        path: "sound.mp3".to_owned(),
                        kind: "new".to_owned(),
                        size: 8,
                    },
                ]),
                partial: None,
            }),
        );
    }

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let inline_mp4 = format!(
        "/api/runs/{}/results/file?disposition=inline&path=clip.mp4",
        run_id.as_str()
    );

    let mut voll = get_cookie(&server, &cookie, &inline_mp4);
    assert_eq!(voll.status().as_u16(), 200);
    assert_eq!(antwort_kopf(&voll, "content-type"), "video/mp4");
    assert_eq!(antwort_kopf(&voll, "accept-ranges"), "bytes");
    assert!(antwort_kopf(&voll, "content-disposition").starts_with("inline;"));
    assert!(antwort_kopf(&voll, "content-security-policy").contains("media-src 'self'"));
    assert_eq!(voll.body_mut().read_to_vec().unwrap(), b"0123456789");

    let mut teil = agent()
        .get(server.pfad_url(&inline_mp4).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .header("Range", "bytes=0-3")
        .call()
        .expect("GET range");
    assert_eq!(teil.status().as_u16(), 206);
    assert_eq!(antwort_kopf(&teil, "content-type"), "video/mp4");
    assert_eq!(antwort_kopf(&teil, "content-range"), "bytes 0-3/10");
    assert_eq!(teil.body_mut().read_to_vec().unwrap(), b"0123");

    let ungueltig = agent()
        .get(server.pfad_url(&inline_mp4).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .header("Range", "bytes=99-100")
        .call()
        .expect("GET invalid range");
    assert_eq!(ungueltig.status().as_u16(), 416);
    assert_eq!(antwort_kopf(&ungueltig, "content-range"), "bytes */10");

    let inline_mp3 = format!(
        "/api/runs/{}/results/file?disposition=inline&path=sound.mp3",
        run_id.as_str()
    );
    let mut audio = get_cookie(&server, &cookie, &inline_mp3);
    assert_eq!(audio.status().as_u16(), 200);
    assert_eq!(antwort_kopf(&audio, "content-type"), "audio/mpeg");
    assert_eq!(antwort_kopf(&audio, "accept-ranges"), "bytes");
    assert_eq!(audio.body_mut().read_to_vec().unwrap(), b"ABCDEFGH");

    let dl_mp4 = format!("/api/runs/{}/results/file?path=clip.mp4", run_id.as_str());
    let dl = get_cookie(&server, &cookie, &dl_mp4);
    assert_eq!(dl.status().as_u16(), 200);
    assert_eq!(
        antwort_kopf(&dl, "content-type"),
        "application/octet-stream"
    );
    assert!(antwort_kopf(&dl, "content-disposition").starts_with("attachment;"));

    server.stoppen();
}

#[test]
fn start_lauf_prueft_agent_und_agy_vision_bei_access_none() {
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    let bin = verzeichnis.path().join("bin");
    fs::create_dir_all(&bin).expect("bin");
    for prog in ["claude", "agy"] {
        let p = bin.join(prog);
        fs::write(&p, "#!/bin/sh\nexit 0\n").expect("stub");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let start_skript = bin.join("fake-start.sh");
    let argv_datei = verzeichnis.path().join("argv.txt");
    fs::write(
        &start_skript,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 0\n",
            argv_datei.display()
        ),
    )
    .expect("start_skript");
    fs::set_permissions(&start_skript, fs::Permissions::from_mode(0o755)).expect("chmod");
    let path_env = format!("{}:/usr/bin:/bin", bin.display());

    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("PATH", path_env.as_str()),
            ("KALNOR_WEB_TEST_START_BIN", start_skript.to_str().unwrap()),
        ],
    );
    let cookie = anmelden(&server);

    // 1. agent auf anderem Backend (claude) -> 400
    let claude_agent = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": "Hallo",
            "access": "read",
            "agent": "planner"
        }),
    );
    assert_eq!(claude_agent.status().as_u16(), 400);

    // 2. ungueltiger agent auf agy -> 400
    for bad in ["-x", "a/b", "mit leerzeichen", "a\0b"] {
        let r = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({
                "backend": "agy",
                "cwd": cwd,
                "prompt": "Hallo",
                "access": "read",
                "agent": bad
            }),
        );
        assert_eq!(r.status().as_u16(), 400, "bad={bad:?}");
    }

    // 3. Bildanhang bei agy mit access=none -> 400
    let png = test_png_mit_meta();
    let up = json_antwort(anhang_hochladen(&server, &cookie, "screen.png", &png));
    let bild_id = up["id"].as_str().expect("id").to_owned();
    let agy_none = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "agy",
            "cwd": cwd,
            "prompt": "Pruefe Bild",
            "access": "none",
            "attachments": [bild_id]
        }),
    );
    assert_eq!(agy_none.status().as_u16(), 400);

    server.stoppen();
}

#[test]
fn target_session_wird_geprueft_und_stopp_route_erstellt_not_aus() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let basis = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from("/dev/shm"));
    let laufbasis = tempfile::Builder::new()
        .prefix("ats")
        .tempdir_in(basis)
        .expect("kurzer Ordner");
    let argumente = home.join("target-args.txt");
    let (mut server, _skript) = allgemein_server(
        &daten,
        &home,
        &argumente,
        &[(
            "KALNOR_RUNTIME_DIR",
            laufbasis.path().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    // 1. target_session ohne mcp_write/mcp oder mit Wildcard/Minuten=0 -> 400
    for payload in [
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": "Check Proxmox",
            "access": "write",
            "target_session": {"server": "proxmox", "target": "pve-node1", "minutes": 10}
        }),
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": "Check Proxmox",
            "access": "write",
            "mcp": ["proxmox"],
            "mcp_write": ["proxmox"],
            "target_session": {"server": "proxmox", "target": "*", "minutes": 10}
        }),
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": "Check Proxmox",
            "access": "write",
            "mcp": ["proxmox"],
            "mcp_write": ["proxmox"],
            "target_session": {"server": "proxmox", "target": "pve-node1", "minutes": 0}
        }),
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": "Check Desktop",
            "access": "write",
            "mcp": ["desktop"],
            "mcp_write": ["desktop"],
            "target_session": {"server": "desktop", "target": "org.kde.kcalc", "minutes": 5}
        }),
    ] {
        let resp = post_json(&server, &cookie, "/api/runs", payload);
        assert_eq!(resp.status().as_u16(), 400);
    }

    // 2. target-stop ohne Sitzung -> 404
    let run = "run_00000000000000000000000000000073";
    let stopp_route = format!("/api/runs/{run}/target-stop");
    assert_eq!(
        post_json(&server, &cookie, &stopp_route, serde_json::json!({}))
            .status()
            .as_u16(),
        404
    );

    // 3. Mit target-sitzung.json im Lauf-Ordner legt target-stop die Stopp-Datei an.
    let run_dir = laufbasis.path().join(run);
    fs::create_dir_all(&run_dir).unwrap();
    fs::write(
        run_dir.join("target-sitzung.json"),
        r#"{"server":"proxmox","target":"pve-node1","minuten":10,"ende_epoch_s":4102444800}"#,
    )
    .unwrap();
    let stopp_resp = post_json(&server, &cookie, &stopp_route, serde_json::json!({}));
    assert_eq!(stopp_resp.status().as_u16(), 200);
    let stopp_json = json_antwort(stopp_resp);
    assert_eq!(stopp_json["stopped"], true);
    assert!(run_dir.join("target-stopp").is_file());

    server.stoppen();
}

#[test]
fn arbeitsraum_sichtbarkeit_und_antigravity_bezeichnung() {
    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");
    for marker in [
        "id=\"kopf-arbeitsraum\"",
        "id=\"d-arbeitsraum-zeile\"",
        "id=\"d-ordner-wechsel\"",
        "id=\"folge-arbeitsraum\"",
        "class=\"gruppe-neu klein-knopf\"",
    ] {
        assert!(html.contains(marker), "index.html ohne {marker}");
    }
    assert!(js.contains("agy: \"Antigravity\""));
    assert!(js.contains("function aktualisiereKopfArbeitsraum()"));
    assert!(js.contains("function gruppeNeuerLauf(g)"));
    assert!(js.contains("Create new project ..."));

    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let argumente = home.join("backends-args.txt");
    let (mut server, _skript) = allgemein_server(&daten, &home, &argumente, &[]);
    let cookie = anmelden(&server);
    let resp = get_cookie(&server, &cookie, "/api/backends");
    assert_eq!(resp.status().as_u16(), 200);
    let body = json_antwort(resp);
    let agy = body
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == "agy")
        .expect("agy in /api/backends");
    assert_eq!(agy["class_text"], "Daten gehen an Google, Abo-Bedingungen");
    server.stoppen();
}

#[test]
fn dark_mode_nutzt_cool_slate_tokens_und_auswahl_tokens_in_beiden_bloecken() {
    let themes = include_str!("../../src/web/css/themes.css");
    let css = ALLE_CSS;
    let (_, nach_theme) = themes
        .split_once(":root[data-theme=\"dark\"],")
        .expect("dark theme block");
    let (theme_block, nach_media) = nach_theme
        .split_once("@media (prefers-color-scheme: dark) {")
        .expect("prefers-color-scheme dark block");
    let (media_block, _) = nach_media
        .split_once("/* Auswaehlbare Light-Paletten")
        .expect("end of base dark token blocks");

    for marker in [
        "--bg: #101320;",
        "--flaeche: #171c2c;",
        "--rand_bedienelement: #7884a2;",
        "--akzent: #c6adff;",
        "--wahl-bg: #30304f;",
        "--wahl-text: #eef1fb;",
        "--wahl-rand: #7884a2;",
        "--signal: #c6adff;",
    ] {
        assert!(theme_block.contains(marker), "theme block ohne {marker}");
        assert!(media_block.contains(marker), "media block ohne {marker}");
    }
    assert!(css.contains("background: var(--wahl-bg);"));
    assert!(css.contains("color: var(--wahl-text);"));
    assert!(css.contains("border-color: var(--wahl-rand);"));
}

#[test]
fn md_tabelle_verhindert_worttrennung_mitten_im_wort() {
    let css = ALLE_CSS;
    let (_, rest) = css
        .split_once(".md-tabelle table {")
        .expect(".md-tabelle table Regel");
    let (table_block, rest) = rest.split_once('}').expect("Ende .md-tabelle table");
    let (_, rest) = rest
        .split_once(".md-tabelle th {")
        .expect(".md-tabelle th Regel");
    let (th_block, rest) = rest.split_once('}').expect("Ende .md-tabelle th");
    let (_, rest) = rest
        .split_once(".md-tabelle td {")
        .expect(".md-tabelle td Regel");
    let (td_block, _) = rest.split_once('}').expect("Ende .md-tabelle td");

    assert!(table_block.contains("overflow-wrap: normal;"));
    assert!(table_block.contains("word-break: normal;"));
    assert!(table_block.contains("font-variant-numeric: tabular-nums;"));
    assert!(th_block.contains("white-space: nowrap;"));
    assert!(th_block.contains("overflow-wrap: normal;"));
    assert!(th_block.contains("word-break: normal;"));
    assert!(td_block.contains("overflow-wrap: normal;"));
    assert!(td_block.contains("word-break: normal;"));
}

#[test]
fn composer_sichtbarkeit_und_folge_popup_ohne_ueberdeckung() {
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");

    let (_, nach_disabled) = css
        .split_once(".knopf.primaer:disabled {")
        .expect(".knopf.primaer:disabled");
    let (disabled_block, _) = nach_disabled.split_once('}').expect("Ende disabled");
    assert!(disabled_block.contains("opacity: 1;"));
    assert!(disabled_block.contains("color: var(--text-2);"));

    let (_, nach_popup) = css.split_once(".folge-popup {").expect(".folge-popup");
    let (popup_block, _) = nach_popup.split_once('}').expect("Ende .folge-popup");
    assert!(!popup_block.contains("position: absolute;"));
    assert!(popup_block.contains("pointer-events: none;"));

    assert!(css.contains(".composer-box:has(.composer-feld:focus)"));
    assert!(!css.contains(".composer-box:focus-within"));

    let (_, nach_hinweis) = css
        .split_once(".composer-hinweis {")
        .expect(".composer-hinweis");
    let (hinweis_block, _) = nach_hinweis
        .split_once('}')
        .expect("Ende .composer-hinweis");
    assert!(hinweis_block.contains("margin-left: auto;"));

    assert!(js.contains("$(\"folge-senden\").title = laeuftKette"));
    assert!(js.contains("w.hidden = sel.value !== \"full\";"));
    assert!(js.contains("sel.title = beschreibung.trim();"));
    assert!(js.contains("eSel.title = \"Denktiefe\";"));
}

#[test]
fn folge_interrupt_bricht_lauf_ab_und_startet_sofort_ohne_queue_stoerung() {
    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");
    for marker in ["id=\"folge-unterbrechen\"", "id=\"i-stop\""] {
        assert!(html.contains(marker), "index.html ohne {marker}");
    }
    for marker in [
        "body.interrupt = true;",
        "starteWarteschlangenEintragSofort",
        "/now",
    ] {
        assert!(js.contains(marker), "app.js ohne {marker}");
    }

    let (_verz, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let vorlage = fs::read_to_string(stream_pfad("claude/claude-partial.jsonl")).expect("Vorlage");
    let strom_pfad = cwd.join("interrupt-strom.jsonl");
    let cwd_json = serde_json::to_string(&cwd.to_string_lossy()).expect("cwd");
    fs::write(
        &strom_pfad,
        vorlage.replace(
            "\"cwd\":\"/tmp/kalnor-fixture\"",
            &format!("\"cwd\":{cwd_json}"),
        ),
    )
    .expect("Strom schreiben");
    let stream = strom_pfad.to_string_lossy().into_owned();

    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    let start = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": format!("langsam:1000:{stream}")
        }),
    );
    assert_eq!(start.status().as_u16(), 202);
    let run1 = json_antwort(start)["run_id"].as_str().unwrap().to_owned();
    warte_auf_zustand(&server, &cookie, &run1, &["running"]);
    let ses_ende = Instant::now() + FRIST;
    let mut ses_ok = false;
    while Instant::now() < ses_ende {
        let d = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        let hat_ses = d["events"].as_array().is_some_and(|ev| {
            ev.iter().any(|e| {
                e["type"] == "run_started"
                    && e["payload"]["session_id"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && s != "unknown")
            })
        });
        if hat_ses {
            ses_ok = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(ses_ok, "run1 hat keine session_id gemeldet");

    // 1. enqueue + interrupt zusammen werden mit 400 abgelehnt; Lauf bleibt aktiv.
    let (s_both, j_both) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": stream.clone(), "enqueue": true, "interrupt": true}),
    );
    assert_eq!(s_both, 400, "{j_both}");

    // 2. Ungueltiges Backend darf den laufenden Job NICHT abbrechen.
    let (s_bad, j_bad) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": stream.clone(), "backend": "unbekannt", "interrupt": true}),
    );
    assert_eq!(s_bad, 400, "{j_bad}");

    // Einreihen funktioniert weiter -> laufender Job ist noch aktiv.
    let (s_enq, j_enq) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": "wird durch interrupt verworfen", "enqueue": true}),
    );
    assert_eq!(s_enq, 202, "{j_enq}");

    // 3. Sofort unterbrechen und neu starten.
    let (s_int, j_int) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": "Bitte auch die Tests prüfen.", "interrupt": true}),
    );
    assert_eq!(s_int, 202, "{j_int}");
    let run2 = j_int["run_id"].as_str().unwrap().to_owned();
    assert_ne!(run2, run1);

    assert_eq!(
        warte_auf_zustand(
            &server,
            &cookie,
            &run1,
            &["cancelled", "failed", "succeeded"]
        ),
        "cancelled"
    );
    assert_eq!(
        warte_auf_zustand(
            &server,
            &cookie,
            &run2,
            &["succeeded", "failed", "cancelled"]
        ),
        "succeeded"
    );
    let ersatz = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run2}")));
    assert_eq!(
        ersatz["task"],
        format!("langsam:1000:{stream}\n\nSupplement:\nBitte auch die Tests prüfen.")
    );
    thread::sleep(Duration::from_millis(200));

    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    assert_eq!(detail["queued"], serde_json::json!([]));
    assert!(
        detail["queue_notice"].is_null(),
        "kein fehlerhaftes 'Warteschlange gestoppt' nach gewolltem Interrupt: {detail}"
    );
    assert_eq!(
        detail["conversation"],
        serde_json::json!([run1, run2]),
        "{detail}"
    );
    server.stoppen();
}

#[test]
fn appearance_api_is_shared_and_rejects_unknown_palettes() {
    let (_temp, data, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&data, &home, &[]);
    let cookie = anmelden(&server);
    let path = "/api/settings/appearance";

    let initial = json_antwort(get_cookie(&server, &cookie, path));
    assert_eq!(initial["configured"], false);
    assert_eq!(initial["theme"], "dark");
    assert_eq!(initial["palette_dark"], "kalnor-lime-dark");

    let chosen = serde_json::json!({
        "theme": "dark",
        "palette_light": "solarized-light",
        "palette_dark": "dracula"
    });
    let (saved_status, _) = post_status(&server, &cookie, path, chosen.clone());
    assert_eq!(saved_status, 200);
    let current = json_antwort(get_cookie(&server, &cookie, path));
    assert_eq!(current["configured"], true);
    assert_eq!(current["theme"], chosen["theme"]);
    assert_eq!(current["palette_dark"], chosen["palette_dark"]);

    let (invalid_status, _) = post_status(
        &server,
        &cookie,
        path,
        serde_json::json!({
            "theme": "dark",
            "palette_light": "unknown",
            "palette_dark": "dracula"
        }),
    );
    assert_eq!(invalid_status, 400);
    let after_rejection = json_antwort(get_cookie(&server, &cookie, path));
    assert_eq!(after_rejection["palette_light"], chosen["palette_light"]);
    server.stoppen();
}

#[test]
fn warteschlange_eintrag_sofort_starten_unterbricht_lauf_und_behaelt_rest() {
    let (_verz, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    let vorlage = fs::read_to_string(stream_pfad("claude/claude-partial.jsonl")).expect("Vorlage");
    let strom_pfad = cwd.join("queue-now-strom.jsonl");
    let cwd_json = serde_json::to_string(&cwd.to_string_lossy()).expect("cwd");
    fs::write(
        &strom_pfad,
        vorlage.replace(
            "\"cwd\":\"/tmp/kalnor-fixture\"",
            &format!("\"cwd\":{cwd_json}"),
        ),
    )
    .expect("Strom schreiben");
    let stream = strom_pfad.to_string_lossy().into_owned();

    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    // Fehlerfaelle der Route.
    assert_eq!(
        post_status(
            &server,
            &cookie,
            "/api/chains/nicht-gueltig/queue/1/now",
            serde_json::json!({})
        )
        .0,
        400
    );

    let start = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": format!("langsam:1000:{stream}")
        }),
    );
    assert_eq!(start.status().as_u16(), 202);
    let run1 = json_antwort(start)["run_id"].as_str().unwrap().to_owned();
    warte_auf_zustand(&server, &cookie, &run1, &["running"]);
    let ses_ende = Instant::now() + FRIST;
    let mut ses_ok = false;
    while Instant::now() < ses_ende {
        let d = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        let hat_ses = d["events"].as_array().is_some_and(|ev| {
            ev.iter().any(|e| {
                e["type"] == "run_started"
                    && e["payload"]["session_id"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && s != "unknown")
            })
        });
        if hat_ses {
            ses_ok = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(ses_ok, "run1 hat keine session_id gemeldet");

    assert_eq!(
        post_status(
            &server,
            &cookie,
            &format!("/api/chains/{run1}/queue/keine-zahl/now"),
            serde_json::json!({})
        )
        .0,
        400
    );
    assert_eq!(
        post_status(
            &server,
            &cookie,
            &format!("/api/chains/{run1}/queue/999999/now"),
            serde_json::json!({})
        )
        .0,
        404
    );

    // Zwei Eintraege einreihen (#1 und #2).
    let (s1, q1) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": stream.clone(), "enqueue": true}),
    );
    assert_eq!(s1, 202, "{q1}");
    let qid1 = q1["queue_id"].as_u64().unwrap();

    let (s2, q2) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/follow-up"),
        serde_json::json!({"prompt": stream, "enqueue": true}),
    );
    assert_eq!(s2, 202, "{q2}");

    // Eintrag #1 sofort starten -> run1 abbrechen, run2 (#1) startet sofort, #2 bleibt danach automatisch in der Queue und startet nach run2!
    let (snow, jnow) = post_status(
        &server,
        &cookie,
        &format!("/api/chains/{run1}/queue/{qid1}/now"),
        serde_json::json!({}),
    );
    assert_eq!(snow, 202, "{jnow}");
    let run2 = jnow["run_id"].as_str().unwrap().to_owned();
    assert_ne!(run2, run1);

    assert_eq!(
        warte_auf_zustand(
            &server,
            &cookie,
            &run1,
            &["cancelled", "failed", "succeeded"]
        ),
        "cancelled"
    );
    assert_eq!(
        warte_auf_zustand(
            &server,
            &cookie,
            &run2,
            &["succeeded", "failed", "cancelled"]
        ),
        "succeeded"
    );

    let ende = Instant::now() + FRIST;
    let run3 = loop {
        let d = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
        let conv = d["conversation"].as_array().unwrap();
        if conv.len() >= 3 && d["queued"].as_array().unwrap().is_empty() {
            break conv[2].as_str().unwrap().to_owned();
        }
        assert!(
            Instant::now() < ende,
            "Zweiter Queue-Eintrag wurde nicht automatisch nach run2 gestartet: {d}"
        );
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(
        warte_auf_zustand(
            &server,
            &cookie,
            &run3,
            &["succeeded", "failed", "cancelled"]
        ),
        "succeeded"
    );
    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    assert!(detail["queue_notice"].is_null(), "{detail}");
    assert!(
        detail["conversation"] == serde_json::json!([run1, run2, run3]),
        "{detail}"
    );
    server.stoppen();
}

#[test]
fn detail_json_liefert_git_stand_und_ui_hat_branch_und_arbeitskopie_status() {
    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");
    for marker in ["id=\"d-arbeitsraum-git\"", "id=\"d-arbeitsraum-ak\""] {
        assert!(html.contains(marker), "index.html ohne {marker}");
    }
    assert!(js.contains("git.branch"));
    assert!(js.contains("Working copy: 0 changes"));

    let (_verz, daten, cwd, home) = neues_umfeld();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-b", "feat/demo-app-probe"])
            .current_dir(&cwd)
            .status()
            .expect("git init")
            .success()
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);
    let start = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend": "claude", "cwd": cwd, "prompt": "haengt"}),
    );
    assert_eq!(start.status().as_u16(), 202);
    let run1 = json_antwort(start)["run_id"].as_str().unwrap().to_owned();
    warte_auf_zustand(&server, &cookie, &run1, &["running"]);

    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    assert_eq!(detail["git"]["repo"], true, "{detail}");
    assert_eq!(detail["git"]["branch"], "feat/demo-app-probe", "{detail}");
    assert_eq!(detail["pending_changes"], 0, "{detail}");

    let _ = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/cancel"),
        serde_json::json!({}),
    );
    server.stoppen();
}

#[test]
fn worktree_parameter_und_validierung() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let argumente = home.join("argumente.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nprintf 'run: run_00000000000000000000000000000077\\n' >&2\nexit 0\n",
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

    // Ungueltige Branch-Namen oder worktree_branch ohne worktree -> 400.
    for body in [
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"t","access":"write","worktree":true,"worktree_branch":"-bad"}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"t","access":"write","worktree":true,"worktree_branch":"main"}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"t","access":"write","worktree":false,"worktree_branch":"kalnor/ok"}),
    ] {
        let antwort = post_json(&server, &cookie, "/api/runs", body);
        assert_eq!(antwort.status().as_u16(), 400);
    }

    // Gueltiges worktree + worktree_branch reicht --worktree und --worktree-branch an CLI weiter.
    let ok = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"t","access":"write","worktree":true,"worktree_branch":"kalnor/demo-web"}),
    );
    assert_eq!(ok.status().as_u16(), 202);
    let text = fs::read_to_string(&argumente).expect("Args lesen");
    let zeilen: Vec<&str> = text.lines().collect();
    assert!(zeilen.contains(&"--worktree"), "{text}");
    assert!(
        zeilen
            .windows(2)
            .any(|p| p == ["--worktree-branch", "kalnor/demo-web"]),
        "{text}"
    );
    server.stoppen();
}

#[test]
fn worktree_detail_merge_konflikt_und_discard() {
    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");
    for marker in [
        "id=\"c-worktree\"",
        "id=\"d-arbeitsraum-wt\"",
        "id=\"d-wt-mergen\"",
        "id=\"d-wt-verwerfen\"",
    ] {
        assert!(html.contains(marker), "index.html ohne {marker}");
    }
    assert!(js.contains("/worktree/merge"));
    assert!(js.contains("/worktree/discard"));

    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&cwd, &["init", "-b", "main"]);
    git(&cwd, &["config", "user.name", "Test"]);
    git(&cwd, &["config", "user.email", "test@example.com"]);
    fs::write(cwd.join("README.md"), "basis\n").expect("README");
    git(&cwd, &["add", "README.md"]);
    git(&cwd, &["commit", "-m", "init"]);

    // Lauf 1 mit GitWorktree (uncommittete Aenderung -> commit_dirty testen + merge).
    let run1 = RunId::parse("run_00000000000000000000000000000081").expect("RunId");
    let sess1 = "sess_11111111111111111111111111111181";
    let wt1 = kalnor::git_worktree::GitWorktree::anlegen(
        &daten,
        sess1,
        &cwd,
        Some("kalnor/web-merge"),
        run1.as_str(),
    )
    .expect("wt1");
    fs::write(wt1.baum().join("feature.txt"), "fertig\n").expect("feature");

    // Lauf 2 mit GitWorktree zum Testen von Discard.
    let run2 = RunId::parse("run_00000000000000000000000000000082").expect("RunId");
    let sess2 = "sess_22222222222222222222222222222282";
    let wt2 = kalnor::git_worktree::GitWorktree::anlegen(
        &daten,
        sess2,
        &cwd,
        Some("kalnor/web-discard"),
        run2.as_str(),
    )
    .expect("wt2");
    fs::write(wt2.baum().join("weg.txt"), "weg\n").expect("weg");

    let speicher = ledger_direkt(&daten);
    for (run_id, sess) in [(&run1, sess1), (&run2, sess2)] {
        speicher.anlegen(run_id).expect("anlegen");
        lauf_in_zustand(&speicher, run_id, "succeeded");
        run_started_anhaengen(&speicher, run_id, "claude", Some(sess), None, &cwd);
    }
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    // GET /api/runs/{run1} zeigt aktiven Worktree mit 1 dirty File.
    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    assert_eq!(detail["worktree"]["active"], true, "{detail}");
    assert_eq!(detail["worktree"]["branch"], "kalnor/web-merge", "{detail}");
    assert_eq!(detail["worktree"]["dirty_files"], 1, "{detail}");

    // Merge ohne commit_dirty schlaegt mit 409 dirty fehl.
    let (st_dirty, j_dirty) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/worktree/merge"),
        serde_json::json!({"commit_dirty": false, "keep": false}),
    );
    assert_eq!(st_dirty, 409, "{j_dirty}");
    assert_eq!(j_dirty["reason"], "dirty", "{j_dirty}");
    assert!(!cwd.join("feature.txt").exists());

    // Merge mit commit_dirty committet, merged und raeumt auf.
    let (st_ok, j_ok) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run1}/worktree/merge"),
        serde_json::json!({"commit_dirty": true, "keep": false}),
    );
    assert_eq!(st_ok, 200, "{j_ok}");
    assert_eq!(j_ok["merged"], true, "{j_ok}");
    assert_eq!(j_ok["auto_committed"], true, "{j_ok}");
    assert_eq!(j_ok["cleaned_up"], true, "{j_ok}");
    assert_eq!(
        fs::read_to_string(cwd.join("feature.txt")).expect("merged"),
        "fertig\n"
    );

    let detail_nachher = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run1}")));
    assert!(detail_nachher["worktree"].is_null(), "{detail_nachher}");

    // Discard fuer run2 -> 200, danach 404.
    let (st_disc, j_disc) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run2}/worktree/discard"),
        serde_json::json!({}),
    );
    assert_eq!(st_disc, 200, "{j_disc}");
    assert_eq!(j_disc["discarded"], true, "{j_disc}");
    assert!(!cwd.join("weg.txt").exists());

    let (st_404, _) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run2}/worktree/discard"),
        serde_json::json!({}),
    );
    assert_eq!(st_404, 404);

    server.stoppen();
}

#[test]
fn verlaufsschritte_und_schwarmnachrichten() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("node fehlt: Verlaufsschritte und Schwarmnachrichten übersprungen");
        return;
    }
    let aus = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/js/verlaufsschritte.js"
        ))
        .output()
        .expect("node");
    assert!(
        aus.status.success(),
        "Verlaufsschritte und Schwarmnachrichten: {}",
        String::from_utf8_lossy(&aus.stderr)
    );
    let css = ALLE_CSS;
    for marker in [
        ".schritt-marke::after",
        "rotate(45deg)",
        ".schritt-marke[data-art=\"antwort\"]::before",
        "border: 2.5px solid currentColor",
        ".schritt-gruppe-zahl",
        "data-art=\"gruppe\"",
    ] {
        assert!(
            css.contains(marker),
            "app.css ohne Stationen-Spur: {marker}"
        );
    }
    let marke_block = css
        .split(".schritt-marke::before {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .expect(".schritt-marke::before-Block");
    assert!(
        !marke_block.contains("height: 2px;"),
        "Alte horizontale Strich-Marke noch vorhanden"
    );
}

#[test]
fn details_aktivitaet_bereich_und_subagenten_erkennung() {
    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");
    for marker in [
        "data-bereich=\"aktivitaet\"",
        "id=\"d-akt-phase\"",
        "id=\"d-akt-schritte\"",
        "id=\"d-akt-sub\"",
        "id=\"d-akt-sub-meta\"",
    ] {
        assert!(html.contains(marker), "index.html ohne {marker}");
    }
    for marker in [
        "id: \"aktivitaet\"",
        "istSubagentWerkzeug",
        "extrahierenAktivitaet",
    ] {
        assert!(js.contains(marker), "app.js ohne {marker}");
    }

    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }
    let slice_start = js.find("function erstePlanZeile(").expect("erstePlanZeile");
    let slice_end = js
        .find("function leereAktivitaet(")
        .expect("leereAktivitaet");
    let helper_js = &js[slice_start..slice_end];
    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n\
         function unbekannt(v) {{ return v === undefined || v === null || v === 'unknown'; }}\n\
         function kuerzen(s, n) {{ return String(s || '').slice(0, n); }}\n\
         function werkzeugZiel() {{ return ''; }}\n\
         {helper_js}\n\
         const events = [\n\
           {{ type: 'tool_call', payload: {{ call_id: 'c1', name: 'enter_plan_mode', input: {{}} }} }},\n\
           {{ type: 'tool_call', payload: {{ call_id: 'c2', name: 'exit_plan_mode', input: {{ plan: '# Plan' }} }} }},\n\
           {{ type: 'tool_call', payload: {{ call_id: 'c3', name: 'update_steps', input: {{ steps: [{{ status: 'done', title: 'A' }}, {{ status: 'in_progress', title: 'B' }}] }} }} }},\n\
           {{ type: 'tool_call', payload: {{ call_id: 'c4', name: 'invoke_subagent', input: {{ Role: 'Builder', TypeName: 'builder' }} }} }},\n\
           {{ type: 'tool_result', payload: {{ call_id: 'c4', is_error: false }} }},\n\
           {{ type: 'tool_call', payload: {{ call_id: 'c5', name: 'Agent', input: {{ description: 'Recherche', subagent_type: 'Explore' }} }} }}\n\
         ];\n\
         const a = extrahierenAktivitaet(events, true);\n\
         if (a.phase !== 'Umsetzung' || a.planWechsel !== 2) throw new Error('phase');\n\
         if (a.werkzeugAnzahl !== 5 || a.schritte.length !== 2 || a.schritteErledigt !== 1) throw new Error('steps');\n\
         if (a.subagenten.length !== 2 || a.subAktiv !== 1) throw new Error('subagents: ' + JSON.stringify(a));\n\
         if (a.subagenten[0].status !== 'fertig' || a.subagenten[1].status !== 'laeuft') throw new Error('status');\n\
         if (a.subagenten[1].typ !== 'Explore') throw new Error('claude type');\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn folge_basis_behalt_backend_und_modell_vor_run_started() {
    let js = include_str!("../../src/web/app.js");
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }
    let slice_start = js.find("const CLI_BACKENDS =").expect("CLI_BACKENDS");
    let slice_end = js.find("function folgeEffektiv(").expect("folgeEffektiv");
    let folge_logic = &js[slice_start..slice_end];
    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n\
         const D = {{ id: 'run_1', wurzel: 'run_1', ids: ['run_1', 'run_2'], runs: new Map(), queued: [], extra: [] }};\n\
         const listen = new Map();\n\
         function unbekannt(v) {{ return v === undefined || v === null || v === 'unknown'; }}\n\
         function listenLauf(id) {{ return listen.get(id) || {{}}; }}\n\
         function startPayload(d) {{\n\
           const ev = d && Array.isArray(d.events) ? d.events.find((e) => e && e.type === 'run_started') : null;\n\
           return ev && ev.payload ? ev.payload : {{}};\n\
         }}\n\
         let fakeZ = {{ backend: '', model: '', effort: '', backendGewaehlt: false, modelGewaehlt: false, effortGewaehlt: false, letztesGesendet: null }};\n\
         function folgeZ() {{ return fakeZ; }}\n\
         {folge_logic}\n\
         const backends = [\n\
           {{ backend: 'claude', models: [{{ id: 'claude-haiku-5-5', default: true }}] }},\n\
           {{ backend: 'agy', models: [{{ id: 'gemini-pro-orchestrator-neon', default: true }}, {{ id: 'gemini-pro-high' }}] }}\n\
         ];\n\
         // 0) agy und anthropic-api effort_levels liefern ihre Effort-Stufen.\n\
         const agyStufen = effortStufen({{ backend: 'agy' }}, null);\n\
         if (JSON.stringify(agyStufen) !== JSON.stringify(['low', 'medium', 'high', 'xhigh', 'max'])) {{\n\
           throw new Error('agy effortStufen falsch: ' + JSON.stringify(agyStufen));\n\
         }}\n\
         const apiStufen = effortStufen({{ backend: 'anthropic-api' }}, {{ id: 'claude-sonnet', effort_levels: ['low', 'medium', 'high'] }});\n\
         if (JSON.stringify(apiStufen) !== JSON.stringify(['low', 'medium', 'high'])) {{\n\
           throw new Error('anthropic-api effortStufen falsch: ' + JSON.stringify(apiStufen));\n\
         }}\n\
         const agyNeonStufen = effortStufen({{ backend: 'agy' }}, {{ id: 'gemini-4-neon', effort_levels: ['low', 'medium', 'high', 'xhigh'] }});\n\
         if (JSON.stringify(agyNeonStufen) !== JSON.stringify(['low', 'medium', 'high', 'xhigh'])) {{\n\
           throw new Error('agy modellbezogene effortStufen falsch: ' + JSON.stringify(agyNeonStufen));\n\
         }}\n\
         if (effortStandardText({{ id: 'gemini-4-neon', effort_default: 'medium' }}) !== 'Model default (Mittel)') {{\n\
           throw new Error('Standardstufe fehlt in der Beschriftung');\n\
         }}\n\
         if (effortStandardText({{ id: 'claude-haiku-5-5' }}) !== 'Model default' || effortStandardText(null) !== 'Model default') {{\n\
           throw new Error('unbekannte Standardstufe darf nicht erfunden werden');\n\
         }}\n\
         // 0b) Konkreter agy-Slug aus run_started wird auf Basismodell + Effort normalisiert.\n\
         const normAgy = folgeEffektivLogik(\n\
           {{ backend: 'agy', model: 'gemini-4-neon-high', effort: '' }},\n\
           {{ backend: '', model: '', effort: '', backendGewaehlt: false, modelGewaehlt: false, effortGewaehlt: false }},\n\
           [{{ backend: 'agy', models: [{{ id: 'gemini-4-neon', effort_levels: ['low', 'medium', 'high', 'xhigh'] }}] }}]\n\
         );\n\
         if (normAgy.modell !== 'gemini-4-neon' || normAgy.effort !== 'high') {{\n\
           throw new Error('agy Slug-Normalisierung fehlgeschlagen: ' + JSON.stringify(normAgy));\n\
         }}\n\
         // 1) Vorgaenger hat run_started=agy, neuer Lauf (run_2) ist noch starting ohne run_started -> bleibt auf agy!\n\
         listen.set('run_1', {{ backend: 'agy', model: 'gemini-pro-orchestrator-neon' }});\n\
         listen.set('run_2', {{}});\n\
         D.runs.set('run_1', {{ id: 'run_1', daten: {{ events: [{{ type: 'run_started', payload: {{ backend: 'agy', model: 'gemini-pro-orchestrator-neon' }} }}] }} }});\n\
         D.runs.set('run_2', {{ id: 'run_2', daten: {{ events: [] }} }});\n\
         let eff = folgeEffektivLogik(folgeBasis(D.runs.get('run_2')), fakeZ, backends);\n\
         if (eff.backend !== 'agy' || eff.modell !== 'gemini-pro-orchestrator-neon') {{\n\
           throw new Error('Fallback auf Vorgaenger fehlgeschlagen: ' + JSON.stringify(eff));\n\
         }}\n\
         // 2) Mit letztesGesendet fuer run_2 (z.B. Modellwechsel) gewinnt dieses vor Vorgaenger.\n\
         fakeZ.letztesGesendet = {{ runId: 'run_2', backend: 'agy', model: 'gemini-pro-high', effort: 'high' }};\n\
         eff = folgeEffektivLogik(folgeBasis(D.runs.get('run_2')), fakeZ, backends);\n\
         if (eff.backend !== 'agy' || eff.modell !== 'gemini-pro-high' || eff.prevEffort !== 'high' || eff.effort !== 'high') {{\n\
           throw new Error('letztesGesendet nicht genutzt: ' + JSON.stringify(eff));\n\
         }}\n\
         // 3) Mit Backend claude (hat effortStufen) wird auch eff.effort uebernommen.\n\
         fakeZ.letztesGesendet = {{ runId: 'run_2', backend: 'claude', model: 'claude-haiku-5-5', effort: 'high' }};\n\
         eff = folgeEffektivLogik(folgeBasis(D.runs.get('run_2')), fakeZ, backends);\n\
         if (eff.backend !== 'claude' || eff.modell !== 'claude-haiku-5-5' || eff.effort !== 'high') {{\n\
           throw new Error('claude letztesGesendet nicht genutzt: ' + JSON.stringify(eff));\n\
         }}\n\
         // 4) Vorgaenger nur in listenLauf (D.runs noch nicht geladen) -> trotzdem agy!\n\
         fakeZ.letztesGesendet = null;\n\
         D.runs.delete('run_1');\n\
         eff = folgeEffektivLogik(folgeBasis(D.runs.get('run_2')), fakeZ, backends);\n\
         if (eff.backend !== 'agy' || eff.modell !== 'gemini-pro-orchestrator-neon') {{\n\
           throw new Error('listenLauf Vorgaenger-Fallback fehlgeschlagen: ' + JSON.stringify(eff));\n\
         }}\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn quota_darstellung_und_usage_befehl() {
    let js = include_str!("../../src/web/app.js");

    // Statische Pruefung: /usage wird in beiden Sendepfaden abgefangen, bevor ein API-Request gesendet wird.
    let sf_start = js.find("async function sendeFolge(").expect("sendeFolge");
    let sf_sub = &js[sf_start..sf_start + 1200];
    let sf_usage = sf_sub
        .find("fuehreLokalenSlashBefehlAus(prompt, \"folge\")")
        .expect("sendeFolge fuehreLokalenSlashBefehlAus");
    let sf_under = sf_sub
        .find("prompt.trim().startsWith")
        .expect("sendeFolge startsWith");
    assert!(
        sf_usage < sf_under,
        "sendeFolge muss /usage vor dem Senden abfangen"
    );

    let cs_start = js
        .find("async function composerSenden(")
        .expect("composerSenden");
    let cs_sub = &js[cs_start..cs_start + 3000];
    let cs_usage = cs_sub
        .find("fuehreLokalenSlashBefehlAus(prompt, \"composer\")")
        .expect("composerSenden fuehreLokalenSlashBefehlAus");
    let cs_post = cs_sub
        .find("post(\"/api/runs\"")
        .expect("composerSenden post");
    assert!(
        cs_usage < cs_post,
        "composerSenden muss /usage vor /api/runs abfangen"
    );

    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }

    let s_prozent = &js[js.find("function prozentKlasse(").expect("prozentKlasse")
        ..js.find("/* Arbeitsstand:").expect("Arbeitsstand")];
    let s_reset = &js[js.find("const RESET_ZEIT =").expect("RESET_ZEIT")
        ..js.find("function quotaBetrag(").expect("quotaBetrag")];
    let s_wert = &js[js.find("function quotaWert(").expect("quotaWert")
        ..js.find("function lokalServerText(")
            .expect("lokalServerText")];
    let s_fuellen = &js[js
        .find("function quotaWerteFuellen(")
        .expect("quotaWerteFuellen")
        ..js.find("/* ---------- Einstellungen:")
            .expect("Einstellungen")];
    let s_usage = &js[js
        .find("const LOKALE_SLASH_BEFEHLE =")
        .expect("LOKALE_SLASH_BEFEHLE")
        ..js.find("async function sendeFolge(").expect("sendeFolge")];

    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n\
         function mkNode(cls) {{\n\
           const classes = new Set(cls ? cls.split(/\\s+/).filter(Boolean) : []);\n\
           return {{\n\
             children: [],\n\
             textContent: '',\n\
             title: '',\n\
             hidden: false,\n\
             parentElement: null,\n\
             dataset: {{}},\n\
             classList: {{ add: (c) => classes.add(c), has: (c) => classes.has(c), toString: () => Array.from(classes).join(' ') }},\n\
             appendChild(ch) {{ ch.parentElement = this; this.children.push(ch); return ch; }},\n\
             get childElementCount() {{ return this.children.length; }}\n\
           }};\n\
         }}\n\
         const document = {{ createElement: () => mkNode('') }};\n\
         function vorlage(id) {{\n\
           if (id !== 't-quota-wert') throw new Error('unexpected template ' + id);\n\
           const root = mkNode('quota-wert');\n\
           for (const name of ['name', 'wert', 'reset']) {{ const n = mkNode(); n.dataset.f = name; root.appendChild(n); }}\n\
           const balken = mkNode('quota-balken');\n\
           const fuell = mkNode(); fuell.dataset.f = 'fuellung';\n\
           balken.appendChild(fuell);\n\
           root.appendChild(balken);\n\
           return root;\n\
         }}\n\
         function feld(root, name) {{\n\
           for (const ch of root.children) {{\n\
             if (ch.dataset && ch.dataset.f === name) return ch;\n\
             const hit = feld(ch, name);\n\
             if (hit) return hit;\n\
           }}\n\
           return null;\n\
         }}\n\
         function setzeText(root, name, text) {{ const n = feld(root, name); n.textContent = text; return n; }}\n\
         function backendName(b) {{ return b === 'agy' ? 'Antigravity' : b; }}\n\
         function statusText(s) {{ return s; }}\n\
         function quotaBetrag() {{ return {{ text: '', title: '' }}; }}\n\
         {s_prozent}\n\
         {s_reset}\n\
         {s_wert}\n\
         {s_fuellen}\n\
         {s_usage}\n\
         if (!parseLokalerSlashBefehl('/usage') || !parseLokalerSlashBefehl('  /USAGE  ') || parseLokalerSlashBefehl('/usage extra') || parseLokalerSlashBefehl('usage')) {{\n\
           throw new Error('parseLokalerSlashBefehl fehlgeschlagen');\n\
         }}\n\
         const jetztSek = Math.floor(Date.now() / 1000);\n\
         if (relativReset(jetztSek + 4 * 86400 + 14 * 3600 + 49 * 60 + 10) !== 'in 4 Tagen, 14 Std.') {{\n\
           throw new Error('relativReset Tage+Std unerwartet: ' + relativReset(jetztSek + 4 * 86400 + 14 * 3600 + 49 * 60 + 10));\n\
         }}\n\
         if (relativReset(jetztSek + 4 * 3600 + 23 * 60 + 10) !== 'in 4 Std., 23 Min.') {{\n\
           throw new Error('relativReset Std+Min unerwartet: ' + relativReset(jetztSek + 4 * 3600 + 23 * 60 + 10));\n\
         }}\n\
         const zukunft = Math.floor(Date.now() / 1000) + 7200;\n\
         const qAgy = {{\n\
           backend: 'agy',\n\
           status: 'ok',\n\
           kind: 'window',\n\
           values: {{\n\
             buckets: [\n\
               {{\n\
                 id: 'gemini',\n\
                 name: 'Gemini Models',\n\
                 primary: {{ used_per_mille: 262, window_minutes: 300, resets_at: zukunft }},\n\
                 secondary: {{ used_per_mille: 626, window_minutes: 10080, resets_at: zukunft + 86400 }}\n\
               }},\n\
               {{\n\
                 id: '3p',\n\
                 name: 'Claude and GPT models',\n\
                 primary: {{ used_per_mille: 0, window_minutes: 300 }},\n\
                 secondary: {{ used_per_mille: 1000, window_minutes: 10080 }}\n\
               }},\n\
               {{\n\
                 id: 'round',\n\
                 name: 'Rundungsprobe',\n\
                 primary: {{ used_per_mille: 505, window_minutes: 300, resets_at: zukunft }}\n\
               }},\n\
               {{\n\
                 id: 'warn',\n\
                 name: 'Warnschwelle',\n\
                 primary: {{ used_per_mille: 720, window_minutes: 300, resets_at: zukunft }}\n\
               }}\n\
             ]\n\
           }}\n\
         }};\n\
         const werte = mkNode();\n\
         quotaWerteFuellen(qAgy, werte);\n\
         if (werte.children.length !== 6) throw new Error('expected 6 rows, got ' + werte.children.length);\n\
         if (!feld(werte.children[0], 'wert').textContent.includes('74 % frei')) {{\n\
           throw new Error('unerwarteter Werttext: ' + feld(werte.children[0], 'wert').textContent);\n\
         }}\n\
         if (!feld(werte.children[0], 'fuellung').classList.has('b75') || feld(werte.children[0], 'fuellung').classList.has('stufe-warn') || feld(werte.children[0], 'fuellung').classList.has('stufe-kritisch')) {{\n\
           throw new Error('Balkenklasse b75 / ohne Warnstufe erwartet');\n\
         }}\n\
         if (feld(werte.children[2], 'reset').textContent !== 'Reset unknown') {{\n\
           throw new Error('erwartet Reset unknown, war: ' + feld(werte.children[2], 'reset').textContent);\n\
         }}\n\
         if (!feld(werte.children[2], 'wert').textContent.includes('100 % frei')) {{\n\
           throw new Error('0%-Grenzfall unerwartet: ' + feld(werte.children[2], 'wert').textContent);\n\
         }}\n\
         if (!feld(werte.children[3], 'wert').textContent.includes('0 % free') || !feld(werte.children[3], 'fuellung').classList.has('stufe-kritisch')) {{\n\
           throw new Error('100%-Grenzfall / stufe-kritisch unerwartet: ' + feld(werte.children[3], 'wert').textContent);\n\
         }}\n\
         if (!feld(werte.children[4], 'wert').textContent.includes('49 % frei')) {{\n\
           throw new Error('Rundung verletzt 100%-Summe: ' + feld(werte.children[4], 'wert').textContent);\n\
         }}\n\
         if (!feld(werte.children[5], 'fuellung').classList.has('stufe-warn') || feld(werte.children[5], 'fuellung').classList.has('stufe-kritisch')) {{\n\
           throw new Error('72% muss stufe-warn (nicht stufe-kritisch) tragen');\n\
         }}\n\
         const tip = JSON.stringify(quotaUeberblick([qAgy]));\n\
         if (!tip.includes('Gemini Models · 5 Std.') || !tip.includes('Gemini Models · Week')) {{\n\
           throw new Error('Topfname im Tooltip verloren: ' + tip);\n\
         }}\n\
         if (!tip.includes('74 % frei') || !tip.includes('Reset unknown')) {{\n\
           throw new Error('falscher Reset-Zusatz im Tooltip: ' + tip);\n\
         }}\n"
    );

    let css = ALLE_CSS;
    assert!(
        css.contains(".quota-wert {\n  display: flex;\n  flex-wrap: wrap;"),
        "Quota-Zeile muss Flexbox mit Wrap verwenden, um Ueberlappungen auszuschliessen"
    );
    assert!(
        css.contains(".quota-reset {\n  flex: 1 0 100%;"),
        "Reset-Zeile muss volle Breite erhalten statt wortweise umzubrechen"
    );
    assert!(
        css.contains(".quota-balken > span.stufe-warn")
            && css.contains(".quota-balken > span.stufe-kritisch"),
        "Warn- und Kritisch-Stufen fuer Quota-Balken fehlen"
    );

    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn kette_bleibt_fortsetzbar_nach_lauf_ohne_run_started() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let basis = RunId::parse("run_00000000000000000000000000000071").expect("Basis");
    let ohne_start = RunId::parse("run_00000000000000000000000000000072").expect("OhneStart");
    let session = "sess_eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&basis).expect("anlegen basis");
    lauf_in_zustand(&speicher, &basis, "cancelled");
    run_started_anhaengen(
        &speicher,
        &basis,
        "claude",
        Some(session),
        Some("claude-sonnet-4-5"),
        &cwd,
    );
    task_submitted_anhaengen(&speicher, &basis, "hauptauftrag", None);

    speicher.anlegen(&ohne_start).expect("anlegen ohne_start");
    lauf_in_zustand(&speicher, &ohne_start, "succeeded");
    task_submitted_anhaengen(&speicher, &ohne_start, "/usage", Some(basis.as_str()));
    drop(speicher);

    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_CLAUDE_BIN",
            fakeclaude_bin().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    let detail = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", ohne_start.as_str()),
    ));
    assert_eq!(detail["resumable"], true, "{detail}");

    let liste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let eintrag = liste
        .as_array()
        .expect("Laufliste")
        .iter()
        .find(|lauf| lauf["run_id"] == ohne_start.as_str())
        .expect("Eintrag ohne_start");
    assert_eq!(eintrag["resumable"], true, "{eintrag}");
    assert_eq!(eintrag["backend"], "claude", "{eintrag}");
    assert_eq!(eintrag["model"], "claude-sonnet-4-5", "{eintrag}");

    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{}/follow-up", ohne_start.as_str()),
        serde_json::json!({"prompt": "mach weiter"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    server.stoppen();
}

#[test]
fn hdpi_skalierung_und_rem_umstellung() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");

    for wert in ["auto", "100", "115", "130", "145"] {
        assert!(
            html.contains(&format!("data-skalierung-wahl=\"{wert}\"")),
            "index.html ohne Skalierungs-Knopf {wert}"
        );
    }
    assert!(css.contains("font-size: 16px;"));
    assert!(css.contains("data-skalierung=\"130\""));
    assert!(
        !css.contains("@media (min-width: 1920px)"),
        "HiDPI-Auto-Zoom-Falle 1920px darf nicht mehr existieren"
    );
    assert!(
        !css.contains("@media (min-width: 2560px)"),
        "HiDPI-Auto-Zoom-Falle 2560px darf nicht mehr existieren"
    );
    assert!(!css.contains("font-size: 12px"));
    assert!(!css.contains("font-size: 14px"));
    assert!(js.contains("skalierungAnwenden"));
}

#[test]
fn hauptbereich_nutzt_volle_breite_bei_begrenztem_fliesstext() {
    let css = ALLE_CSS;
    for (selector, verboten) in [
        (".start-spur {", "max-width: 960px"),
        (".composer-innen {", "max-width: 1120px"),
        (".folge-innen.composer-innen {", "max-width: 1120px"),
        (".kosten {", "max-width: 980px"),
        (".einstellungen {\n  --e-gruppe:", "max-width: 860px"),
        (
            ".d-leiste,\n.d-kopf,\n.zeitleiste,\n.warnband {",
            "max-width: 920px",
        ),
        (".panel {", "max-width: 920px"),
        (".sc-drawer {", "max-width: var(--spur, 820px)"),
    ] {
        let start = css
            .find(selector)
            .unwrap_or_else(|| panic!("missing {selector}"));
        let block = &css[start..css[start..].find('}').map(|i| start + i).unwrap()];
        assert!(
            !block.contains(verboten),
            "{selector} should not contain {verboten}:\n{block}"
        );
        assert!(
            block.contains("max-width: none"),
            "{selector} should explicitly set max-width: none:\n{block}"
        );
    }
    assert!(
        css.contains(".nachricht-text > p,") && css.contains("max-width: 76ch;"),
        "Prose lines must stay capped at 76ch for readability"
    );
}

#[test]
fn lokale_slash_befehle_und_ui_profil_generator() {
    let js = include_str!("../../src/web/app.js");
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }

    let s_slash = &js[js
        .find("const LOKALE_SLASH_BEFEHLE =")
        .expect("LOKALE_SLASH_BEFEHLE")
        ..js.find("async function sendeFolge(").expect("sendeFolge")];
    let s_profil = &js[js.find("function kommaliste(").expect("kommaliste")
        ..js.find("const EIN_UI_PROFIL =").expect("EIN_UI_PROFIL")];

    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n\
         {s_slash}\n\
         {s_profil}\n\
         const erwartet = [\n\
           ['/usage', 'kontingente'], ['/quota', 'kontingente'], ['/cost', 'kosten'],\n\
           ['/status', 'status'], ['/diff', 'diff'], ['/changes', 'diff'],\n\
           ['/model', 'modell'], ['/models', 'modell'], ['/mcp', 'einstellungen'],\n\
           ['/settings', 'einstellungen'], ['/config', 'einstellungen'],\n\
           ['/clear', 'neu'], ['/new', 'neu'], ['/help', 'hilfe'],\n\
           ['/exit', 'hinweis'], ['/quit', 'hinweis'],\n\
           ['/login', 'hinweis'], ['/logout', 'hinweis'], ['/schedule', 'hinweis']\n\
         ];\n\
         for (const [b, akt] of erwartet) {{\n\
           const res = parseLokalerSlashBefehl('  ' + b.toUpperCase() + ' ');\n\
           if (!res || res.aktion !== akt) throw new Error('Befehl ' + b + ': ' + JSON.stringify(res));\n\
         }}\n\
         const cp = parseLokalerSlashBefehl('/compact fokus');\n\
         if (!cp || cp.aktion !== 'compact' || cp.argument !== 'fokus') throw new Error('compact: ' + JSON.stringify(cp));\n\
         for (const pass of ['/plan', '/review', '/swarm', '/crew-debug', '/usage extra', 'normale frage']) {{\n\
           if (parseLokalerSlashBefehl(pass) !== null) throw new Error('Darf nicht abgefangen werden: ' + pass);\n\
         }}\n\
         const jsonObj = baueUiProfilJson({{\n\
           domain: 'business-clean',\n\
           language: 'de',\n\
           address_form: 'sie',\n\
           layout_mode: 'reading-centered',\n\
           max_button_chars: '42',\n\
           banned_fonts_text: 'Inter, Roboto',\n\
           allow_terms_text: 'API, JSON',\n\
           forbidden_terms_text: 'Phase 1',\n\
           token_files_text: 'src/app.css',\n\
           stildateien_text: 'src/app.css',\n\
           source_files_text: 'src/index.html'\n\
         }});\n\
         process.stdout.write(JSON.stringify(jsonObj));\n"
    );

    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let tmp = tempfile::tempdir().unwrap();
    let profil_dir = tmp.path().join(".kalnor");
    std::fs::create_dir_all(&profil_dir).unwrap();
    std::fs::write(profil_dir.join("ui-profile.json"), &out.stdout).unwrap();
    let geladen = kalnor::ui_check::lade_profil(tmp.path(), None, None)
        .expect("Erzeugte ui-profile.json muss Schema-valide sein");
    assert_eq!(geladen.address_form, "sie");
    assert_eq!(geladen.copy.max_button_chars, 42);
}

#[test]
fn farbfamilien_und_darstellungsmodus_sind_verbunden() {
    let css = include_str!("../../src/web/css/themes.css");
    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");

    for light in ["github-light", "solarized-light", "catppuccin-latte"] {
        assert!(
            css.contains(&format!(
                ":root[data-resolved-theme=\"light\"][data-palette-light=\"{light}\"]"
            )),
            "themes.css ohne Light-Palette {light}"
        );
        assert!(
            !css.contains(&format!(
                ":root:not([data-theme=\"dark\"])[data-palette-light=\"{light}\"]"
            )),
            "themes.css darf keine doppelte @media-Light-Palette {light} enthalten"
        );
    }
    for dark in ["monokai", "catppuccin-mocha", "dracula"] {
        assert!(
            css.contains(&format!(
                ":root[data-resolved-theme=\"dark\"][data-palette-dark=\"{dark}\"]"
            )),
            "themes.css ohne Dark-Palette {dark}"
        );
        assert!(
            !css.contains(&format!(
                ":root:not([data-theme=\"light\"])[data-palette-dark=\"{dark}\"]"
            )),
            "themes.css darf keine doppelte @media-Dark-Palette {dark} enthalten"
        );
    }
    assert!(js.contains("resolvedThemeAktualisieren"));
    for id in ["am-palette-family", "ein-palette-family"] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "index.html ohne {id}"
        );
    }
    for id in ["am-theme-cycle", "ein-theme-cycle"] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "index.html ohne {id}"
        );
    }
    for family in [
        "lime", "ink", "coast", "sand", "forest", "copper", "berry", "lavender", "graphite",
        "cocoa",
    ] {
        assert!(
            html.contains(&format!("value=\"{family}\"")),
            "Farbfamilie {family} fehlt"
        );
    }
    assert!(!html.contains("id=\"am-palette-light\""));
    assert!(!html.contains("id=\"ein-palette-dark\""));
    assert!(js.contains("const THEME_FAMILIEN"));
    assert!(js.contains("themeCycleKnopfSynchronisieren"));

    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }
    let slice = &js[js.find("const PALETTEN_LIGHT =").expect("PALETTEN_LIGHT")
        ..js.find("function themeAnwenden(").expect("themeAnwenden")];
    let script = format!(
        "{slice}\n\
         if (paletteLightAnwenden('github-light') !== 'github-light') throw new Error('light valid');\n\
         if (paletteLightAnwenden('ungueltig') !== 'kalnor-lime-light') throw new Error('light fallback');\n\
         if (paletteDarkAnwenden('monokai') !== 'monokai') throw new Error('dark valid');\n\
         if (paletteDarkAnwenden('ungueltig') !== 'kalnor-lime-dark') throw new Error('dark fallback');\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn sprung_zum_anfang_der_letzten_antwort() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");

    for erwartet in [
        "id=\"d-sprung\"",
        "id=\"d-antwort-anfang\"",
        "id=\"d-unten\"",
        "Last reply",
        "Jump to end",
    ] {
        assert!(html.contains(erwartet), "index.html ohne {erwartet}");
    }
    assert!(
        css.contains(".sprung-leiste {\n  position: absolute;")
            && css.contains("display: inline-flex;"),
        ".sprung-leiste fehlt im CSS"
    );

    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }

    let start = js.find("function nahAmEnde()").expect("nahAmEnde");
    let ende = js
        .find("function haengeEreignisseAn(")
        .expect("haengeEreignisseAn");
    let slice = &js[start..ende];

    let script = format!(
        "const S = {{ ansicht: 'detail' }};\n\
         const D = {{ reiter: 'verlauf', folgen: true }};\n\
         let zielTopWert = 1000;\n\
         let zeigeAntwortKnoten = true;\n\
         const scrolled = [];\n\
         const haupt = {{\n\
           scrollHeight: 2000,\n\
           clientHeight: 800,\n\
           scrollTop: 1200,\n\
           getBoundingClientRect: () => ({{ top: 100 }}),\n\
           scrollTo: (opts) => {{ scrolled.push(opts); haupt.scrollTop = opts.top; }}\n\
         }};\n\
         const antwortKnoten = {{\n\
           getBoundingClientRect: () => ({{ top: zielTopWert }})\n\
         }};\n\
         const untenKnopf = {{ hidden: true }};\n\
         const antwortKnopf = {{ hidden: true }};\n\
         const zeitleiste = {{\n\
           querySelectorAll: (sel) => {{\n\
             if (!sel.includes('article.nachricht') || !sel.includes('.live-segment')) {{\n\
               throw new Error('unerwarteter Selektor: ' + sel);\n\
             }}\n\
             return zeigeAntwortKnoten ? [antwortKnoten] : [];\n\
           }}\n\
         }};\n\
         const $ = (id) => ({{\n\
           haupt,\n\
           zeitleiste,\n\
           'd-unten': untenKnopf,\n\
           'd-antwort-anfang': antwortKnopf\n\
         }})[id] || null;\n\
         {slice}\n\
         // 1. Ganz unten in langer Antwort (diff = -600, nahAmEnde = true)\n\
         haupt.scrollTop = 1200;\n\
         zielTopWert = -500;\n\
         aktualisiereUntenKnopf();\n\
         if (untenKnopf.hidden !== true) throw new Error('Fall 1: d-unten sollte hidden sein');\n\
         if (antwortKnopf.hidden !== false) throw new Error('Fall 1: d-antwort-anfang sollte sichtbar sein');\n\
         // 2. Klick auf Letzte Antwort setzt D.folgen = false und scrollt zum Anfang (-16px Abstand)\n\
         zurLetztenAntwort(true);\n\
         if (D.folgen !== false) throw new Error('Fall 2: D.folgen sollte false sein');\n\
         if (haupt.scrollTop !== 584) throw new Error('Fall 2: scrollTop erwartet 584, war ' + haupt.scrollTop);\n\
         if (!scrolled.length || scrolled[scrolled.length - 1].behavior !== 'smooth') throw new Error('Fall 2: smooth fehlt');\n\
         // Klemmung bei >= 0 testen\n\
         haupt.scrollTop = 10;\n\
         zielTopWert = 105;\n\
         zurLetztenAntwort(false);\n\
         if (haupt.scrollTop !== 0) throw new Error('Fall 2b: scrollTop sollte auf 0 geklemmt sein, war ' + haupt.scrollTop);\n\
         // 3. Direkt am Anfang der letzten Antwort (diff = 16)\n\
         zielTopWert = 116;\n\
         aktualisiereUntenKnopf();\n\
         if (antwortKnopf.hidden !== true) throw new Error('Fall 3: direkt am Anfang sollte Knopf hidden sein');\n\
         // 4. Ganz oben in langem Verlauf (diff = 900, nahAmEnde = false)\n\
         haupt.scrollTop = 0;\n\
         zielTopWert = 1000;\n\
         aktualisiereUntenKnopf();\n\
         if (untenKnopf.hidden !== false || antwortKnopf.hidden !== false) throw new Error('Fall 4: beide Knoepfe muessen sichtbar sein');\n\
         // 5. Anderer Reiter oder ohne Antwortknoten\n\
         D.reiter = 'aenderungen';\n\
         aktualisiereUntenKnopf();\n\
         if (untenKnopf.hidden !== true || antwortKnopf.hidden !== true) throw new Error('Fall 5a: anderer Reiter muss verstecken');\n\
         D.reiter = 'verlauf';\n\
         zeigeAntwortKnoten = false;\n\
         aktualisiereUntenKnopf();\n\
         if (antwortKnopf.hidden !== true) throw new Error('Fall 5b: ohne Antwort muss d-antwort-anfang hidden sein');\n"
    );

    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn mehrfachauswahl_und_sammel_papierkorb() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");

    for erwartet in [
        "id=\"liste-auswahl-knopf\"",
        "id=\"liste-auswahl-leiste\"",
        "id=\"liste-auswahl-zahl\"",
        "id=\"liste-auswahl-alle\"",
        "id=\"liste-auswahl-papierkorb\"",
        "id=\"liste-auswahl-endgueltig\"",
        "id=\"liste-auswahl-abbrechen\"",
        "id=\"liste-papierkorb-leeren\"",
        "class=\"lauf-wahl\"",
    ] {
        assert!(html.contains(erwartet), "index.html ohne {erwartet}");
    }
    assert!(
        css.contains(".spalte.auswahl-aktiv .lauf-wahl") && css.contains(".lauf-li.markiert"),
        "Auswahl-Regeln fehlen in app.css"
    );
    for fn_name in [
        "function verwPapierkorbMehrere(",
        "function verwEndgueltigFragenListe(",
        "function verwEndgueltigMehrere(",
        "function verwPapierkorbLeeren(",
    ] {
        assert!(js.contains(fn_name), "{fn_name} fehlt in app.js");
    }
    for werkzeug in [
        "\"file_change\"",
        "\"command_execution\"",
        "\"apply_patch\"",
        "\"Bash\"",
    ] {
        assert!(js.contains(werkzeug), "SCHREIB_WERKZEUGE ohne {werkzeug}");
    }
    assert!(
        !js.contains("bleiben im Ledger"),
        "Papierkorb-Hinweis soll ohne Fachwort 'Ledger' auskommen"
    );

    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }

    let start = js
        .find("function auswahlBereichIds(")
        .expect("auswahlBereichIds");
    let ende = js
        .find("function auswahlGesperrtSet(")
        .expect("auswahlGesperrtSet");
    let slice = &js[start..ende];

    let script = format!(
        "{slice}\n\
         const assert = require('assert');\n\
         const sichtbar = ['a', 'b', 'c', 'd', 'e'];\n\
         const gesperrt = new Set(['c']);\n\
         assert.deepStrictEqual(auswahlBereichIds(sichtbar, 'a', 'd', gesperrt), ['a', 'b', 'd']);\n\
         assert.deepStrictEqual(auswahlBereichIds(sichtbar, 'd', 'a', gesperrt), ['a', 'b', 'd']);\n\
         assert.deepStrictEqual(auswahlBereichIds(sichtbar, 'fehlt', 'b', gesperrt), ['b']);\n\
         assert.deepStrictEqual(auswahlBereichIds(sichtbar, 'fehlt', 'c', gesperrt), []);\n\
         const sel = new Set(['a', 'c', 'z']);\n\
         auswahlBereinigen(sel, sichtbar, gesperrt);\n\
         assert.deepStrictEqual(Array.from(sel), ['a']);\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let race = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/js/laufliste_aktualisierung.cjs"
        ))
        .output()
        .expect("node");
    assert!(
        race.status.success(),
        "{}{}",
        String::from_utf8_lossy(&race.stdout),
        String::from_utf8_lossy(&race.stderr)
    );
}

#[test]
fn glossar_und_wort_erklaeren_sowie_harness_woerter_verbot() {
    let profil: Value = serde_json::from_str(include_str!("../../../../.kalnor/ui-profile.json"))
        .expect("ui-profile");
    let allow = profil["copy"]["allow_terms"]
        .as_array()
        .expect("allow_terms");
    let forbidden = profil["copy"]["forbidden_terms"]
        .as_array()
        .expect("forbidden_terms");
    assert!(
        !allow.iter().any(|w| w.as_str() == Some("Ledger")),
        "Ledger darf nicht in allow_terms stehen"
    );
    for wort in ["Ledger", "Rohdaten", "Workcopy", "State-Hash"] {
        assert!(
            forbidden.iter().any(|w| w.as_str() == Some(wort)),
            "{wort} fehlt in forbidden_terms"
        );
    }

    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");
    for erwartet in [
        "id=\"dlg-glossar\"",
        "id=\"glossar-suche\"",
        "id=\"glossar-kategorien\"",
        "id=\"glossar-liste\"",
        "id=\"glossar-knopf\"",
        "id=\"d-git-hilfe\"",
        "id=\"wort-erklaeren-leiste\"",
        "id=\"wort-erklaeren-ki\"",
    ] {
        assert!(html.contains(erwartet), "index.html ohne {erwartet}");
    }
    assert!(!html.contains("Ledger"), "index.html enthaelt noch Ledger");
    assert!(
        !html.contains("Rohdaten"),
        "index.html enthaelt noch Rohdaten"
    );

    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }

    let s_start = js
        .find("const LOKALE_SLASH_BEFEHLE = {")
        .expect("LOKALE_SLASH_BEFEHLE");
    let s_ende = js
        .find("function fuehreLokalenSlashBefehlAus(")
        .expect("fuehreLokalenSlashBefehlAus");
    let s_slice = &js[s_start..s_ende];
    let glossary_url = format!(
        "file://{}/src/web/app/glossary.js",
        env!("CARGO_MANIFEST_DIR")
    );

    let script = format!(
        "import assert from 'node:assert';\n\
         import {{ glossarNormalisiere, glossarFindeBegriff, glossarSuche }} from '{glossary_url}';\n\
         globalThis.window = {{ KalnorI18n: {{ lang: () => 'de' }} }};\n\
         function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n\
         {s_slice}\n\
         assert.strictEqual(glossarNormalisiere('  „Sandbox“! '), 'Sandbox');\n\
         assert.strictEqual(glossarNormalisiere('<script>'), 'script');\n\
         assert.strictEqual(glossarNormalisiere('a'), '');\n\
         assert.strictEqual(glossarNormalisiere('eins zwei drei vier'), '');\n\
         assert.strictEqual(glossarNormalisiere('x'.repeat(41)), '');\n\
         assert.strictEqual(glossarFindeBegriff('ledger').begriff, 'Verlaufsprotokoll');\n\
         assert.strictEqual(glossarFindeBegriff('SANDBOX').begriff, 'Sandbox');\n\
         assert.strictEqual(glossarFindeBegriff('branch').begriff, 'Branch');\n\
         assert.strictEqual(glossarFindeBegriff('commit').begriff, 'Commit');\n\
         assert.strictEqual(glossarFindeBegriff('merge').begriff, 'Merge');\n\
         assert.strictEqual(glossarFindeBegriff('pr').begriff, 'Pull Request');\n\
         assert.strictEqual(glossarFindeBegriff('repo').begriff, 'Repository');\n\
         assert.strictEqual(glossarFindeBegriff('push').begriff, 'Push');\n\
         assert.strictEqual(glossarFindeBegriff('pull').begriff, 'Pull');\n\
         assert.strictEqual(glossarFindeBegriff('Quantencomputer'), null);\n\
         assert.ok(glossarSuche('').length >= 20);\n\
         assert.ok(glossarSuche('', 'Git').length >= 10);\n\
         assert.strictEqual(glossarSuche('worktree')[0].begriff, 'Worktree');\n\
         assert.deepStrictEqual(parseLokalerSlashBefehl('/glossar'), {{ befehl: '/glossar', aktion: 'glossar', argument: '' }});\n\
         assert.deepStrictEqual(parseLokalerSlashBefehl('/glossar Sandbox'), {{ befehl: '/glossar', aktion: 'glossar', argument: 'Sandbox' }});\n\
         assert.deepStrictEqual(parseLokalerSlashBefehl('/erklaere MCP'), {{ befehl: '/erklaere', aktion: 'glossar', argument: 'MCP' }});\n\
         assert.deepStrictEqual(parseLokalerSlashBefehl('/erkläre Worktree'), {{ befehl: '/erkläre', aktion: 'glossar', argument: 'Worktree' }});\n"
    );
    let out = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
