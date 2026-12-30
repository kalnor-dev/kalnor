use super::*;
use kalnor_protocol::ereignis::AuftragEingereicht;

#[test]
fn anzeigefilter_greift_nur_auf_modelltext_pfaden() {
    for ja in [
        "/api/runs",
        "/api/runs",
        "/api/runs/run_abc/answer",
        "/api/runs/run_abc/export",
        "/api/chains/x/report",
    ] {
        assert!(anzeige_wird_gefiltert(ja), "{ja}");
    }
    for nein in [
        "/api/runs/run_abc",
        "/api/runs/run_abc/live",
        "/api/runs/run_abc/changes/diff",
        "/api/runs/run_abc/results/file",
        "/api/runs/run_abc/answer/blocks/1/0",
        "/api/folders",
    ] {
        assert!(!anzeige_wird_gefiltert(nein), "{nein}");
    }
}

#[test]
fn detail_filter_laesst_failure_mit_code_und_meldung_unveraendert() {
    let failure = json!({
        "class": "rate_limited", "provider": "deepseek", "model": "deepseek-flash",
        "http_status": 429, "code": "rate_limit_exceeded", "retry_after_ms": 120000,
        "resets_at": "unknown",
        "message": "Anbieter deepseek: Ratenlimit erreicht, erneut in 2 Minuten"
    });
    let aus = detail_filtern("failed", json!({"failure": failure.clone(), "events": []}));
    assert_eq!(aus["failure"], failure);
    // Ein Schluessel im Text wuerde dagegen geschwaerzt.
    let k = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
    let mut mit = failure;
    mit["message"] = json!(format!("Fehler {k}"));
    let aus = detail_filtern("failed", json!({"failure": mit, "events": []}));
    assert!(
        !aus["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("aB3xQ9zT")
    );
}

#[test]
fn freigabe_behaelt_grosse_ziel_ids_ohne_rundung_nur_bis_zur_entscheidung() {
    let mut detail = json!({"events": [
        {"type": "approval_requested", "payload": {"approval_id": "a1", "input": {"id": 9007199254740993_u64}}}
    ]});
    let offen = detail_filtern("waiting_input", detail.clone());
    assert_eq!(
        offen["open_approval_inputs"]["a1"],
        r#"{"id":9007199254740993}"#
    );
    assert!(
        detail_filtern("failed", detail.clone())
            .get("open_approval_inputs")
            .is_none()
    );
    detail["events"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type": "approval_decided", "payload": {"approval_id": "a1"}}));
    assert!(
        detail_filtern("waiting_input", detail)
            .get("open_approval_inputs")
            .is_none()
    );
}

#[test]
fn detail_filtert_alles_ausser_freigabeanfragen() {
    let k = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
    let detail = json!({
        "last_answer": format!("x {k}"),
        "events": [
            {"type": "assistant_text", "payload": {"text": format!("y {k}")}},
            {"type": "approval_requested", "payload": {"approval_id": "a1", "input": {"command": format!("DB_PASSWORD=testpass123 {k}")}}}
        ]
    });
    let aus = detail_filtern("waiting_input", detail.clone());
    let text = aus["last_answer"].as_str().unwrap();
    assert!(!text.contains("aB3xQ9zT"), "{text}");
    assert!(!aus["events"][0].to_string().contains("aB3xQ9zT"));
    // Die Freigabeanfrage zeigt den echten Befehl.
    assert!(aus["events"][1].to_string().contains("testpass123"));
    assert!(aus["events"][1].to_string().contains("aB3xQ9zT"));
    // Beendeter Lauf oder entschiedene Freigabe: geschwaerzt.
    let beendet = detail_filtern("failed", detail.clone());
    assert!(!beendet["events"][1].to_string().contains("testpass123"));
    let mut entschieden = detail;
    entschieden["events"].as_array_mut().unwrap().push(json!(
        {"type": "approval_decided", "payload": {"approval_id": "a1", "decision": "allow"}}
    ));
    let aus = detail_filtern("waiting_input", entschieden);
    assert!(!aus["events"][1].to_string().contains("testpass123"));
}

#[test]
fn anzeigefilter_erhaelt_reihenfolge_und_antwortet_bei_uebergroesse_mit_413() {
    let laufzeit = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let k = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
    let body = format!(r#"{{"z": 1.50, "a": "{k}", "m": 7}}"#);
    let antwort = Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.clone()))
        .unwrap();
    let aus = laufzeit.block_on(async {
        let r = anzeige_filtern_antwort(antwort).await;
        axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()
    });
    assert_eq!(
        String::from_utf8(aus.to_vec()).unwrap(),
        r#"{"z": 1.50, "a": "[geschwärzt:anthropic-schluessel]", "m": 7}"#
    );
    let antwort = Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    let r = laufzeit.block_on(anzeige_filtern_antwort_mit(antwort, 10));
    assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[test]
fn anzeigefilter_schwaerzt_json_und_text_aber_keine_downloads() {
    let laufzeit = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let schluessel = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
    let json_antwort = Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"text": format!("x {schluessel}")}).to_string(),
        ))
        .unwrap();
    let text_antwort = Response::builder()
        .header(header::CONTENT_TYPE, "text/markdown; charset=utf-8")
        .body(Body::from(format!("Antwort {schluessel}")))
        .unwrap();
    let datei_antwort = Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from(schluessel.clone()))
        .unwrap();
    for (antwort, gefiltert) in [
        (json_antwort, true),
        (text_antwort, true),
        (datei_antwort, false),
    ] {
        let aus = laufzeit.block_on(async {
            let r = anzeige_filtern_antwort(antwort).await;
            axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()
        });
        let text = String::from_utf8(aus.to_vec()).unwrap();
        assert_eq!(!text.contains("aB3xQ9zT"), gefiltert, "{text}");
    }
}

#[test]
fn sitzungen_obergrenze_entfernt_die_aelteste() {
    let pfad = std::env::temp_dir().join(format!(
        "kalnor-web-sitzungen-obergrenze-{}",
        std::process::id()
    ));
    let sitzungen = Sitzungen::neu(pfad, 9000);
    let erste = "a".to_owned();
    sitzungen.hinzufuegen(erste.clone());
    for index in 0..4 {
        sitzungen.hinzufuegen(format!("sitzung-{index}"));
    }
    assert!(!sitzungen.gueltig(&erste));
    assert!(sitzungen.gueltig("sitzung-1"));
    assert!(sitzungen.gueltig("sitzung-3"));
}

#[test]
fn sitzungen_laufen_ab() {
    let pfad = std::env::temp_dir().join(format!(
        "kalnor-web-sitzungen-ablauf-{}",
        std::process::id()
    ));
    let sitzungen = Sitzungen::neu(pfad, 9000);
    sitzungen.hinzufuegen("aktiv".to_owned());
    if let Ok(mut liste) = sitzungen.innere.lock() {
        liste[0].ablauf = jetzt_secs().saturating_sub(1);
    }
    assert!(!sitzungen.gueltig("aktiv"));
    let Ok(liste) = sitzungen.innere.lock() else {
        panic!("Lock verloren");
    };
    assert!(liste.is_empty());
}

#[test]
fn sitzungen_verlaengern_gleitend() {
    let pfad = std::env::temp_dir().join(format!(
        "kalnor-web-sitzungen-gleitend-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&pfad);
    let sitzungen = Sitzungen::neu(pfad.clone(), 9000);
    sitzungen.hinzufuegen("frisch".to_owned());
    assert_eq!(sitzungen.pruefen_und_verlaengern("frisch"), (true, None));

    // Unter 7 Tagen Restlaufzeit bei ausreichendem max_ablauf -> auf 14 Tage verlaengert
    let jetzt = jetzt_secs();
    if let Ok(mut liste) = sitzungen.innere.lock() {
        liste[0].ablauf = jetzt.saturating_add(5 * 24 * 60 * 60);
    }
    let (ok, age) = sitzungen.pruefen_und_verlaengern("frisch");
    assert!(ok);
    let age = age.expect("Max-Age bei Verlaengerung");
    assert!((13 * 24 * 60 * 60..=14 * 24 * 60 * 60).contains(&age));

    // Gekappt am max_ablauf: erst verlaengert bis Cap, danach kein erneutes Set-Cookie
    let jetzt = jetzt_secs();
    if let Ok(mut liste) = sitzungen.innere.lock() {
        liste[0].ablauf = jetzt.saturating_add(2 * 24 * 60 * 60);
        liste[0].max_ablauf = jetzt.saturating_add(5 * 24 * 60 * 60);
    }
    let (ok, age) = sitzungen.pruefen_und_verlaengern("frisch");
    assert!(ok);
    let age = age.expect("Max-Age bis Cap");
    assert!(age > 4 * 24 * 60 * 60 && age <= 5 * 24 * 60 * 60);
    assert_eq!(sitzungen.pruefen_und_verlaengern("frisch"), (true, None));

    // Absolutes Limit erreicht -> Sitzung ungueltig und entfernt
    let jetzt = jetzt_secs();
    if let Ok(mut liste) = sitzungen.innere.lock() {
        liste[0].ablauf = jetzt.saturating_add(10 * 24 * 60 * 60);
        liste[0].max_ablauf = jetzt;
    }
    assert_eq!(sitzungen.pruefen_und_verlaengern("frisch"), (false, None));
    assert!(sitzungen.innere.lock().expect("Lock").is_empty());

    // Rueckwaertskompatibilitaet: Altbestand ohne max_expires_at bleibt bis expires_at gueltig
    let alt_ablauf = jetzt_secs().saturating_add(5 * 24 * 60 * 60);
    std::fs::write(
        &pfad,
        serde_json::json!([{
            "hash": sha256_hex(b"altbestand"),
            "expires_at": alt_ablauf,
            "port": 9000,
        }])
        .to_string(),
    )
    .expect("Altbestand schreiben");
    let alt = Sitzungen::neu(pfad.clone(), 9000);
    assert_eq!(alt.laden().expect("laden"), 1);
    assert_eq!(alt.pruefen_und_verlaengern("altbestand"), (true, None));
    let nach_alt = alt.innere.lock().expect("Lock")[0].ablauf;
    assert_eq!(nach_alt, alt_ablauf);
    let _ = std::fs::remove_file(&pfad);
}

#[test]
fn token_pruefung_grenzwerte_und_fehlerfaelle() {
    let pfad =
        std::env::temp_dir().join(format!("kalnor-web-token-pruefung-{}", std::process::id()));
    let _ = std::fs::remove_file(&pfad);
    let jetzt = 1_700_000_000u64;
    schreibe_token_datei_mit_ablauf(&pfad, "geheim-tok", jetzt + 1).expect("schreiben");
    let daten = std::fs::read(&pfad).expect("lesen");
    assert_eq!(
        pruefe_token_inhalt(&daten, "geheim-tok", jetzt),
        TokenPruefung::Gueltig
    );
    assert_eq!(
        pruefe_token_inhalt(&daten, "falsch", jetzt),
        TokenPruefung::Ungueltig
    );
    assert_eq!(
        pruefe_token_inhalt(&daten, "geheim-tok", jetzt + 1),
        TokenPruefung::Abgelaufen
    );
    assert_eq!(
        pruefe_token_inhalt(&daten, "geheim-tok", jetzt + 2),
        TokenPruefung::Abgelaufen
    );
    assert_eq!(
        pruefe_token_inhalt(b"rohtoken-ohne-json", "rohtoken-ohne-json", jetzt),
        TokenPruefung::Ungueltig
    );
    assert_eq!(
        pruefe_token_inhalt(b"{kaputt", "x", jetzt),
        TokenPruefung::Ungueltig
    );
    assert_eq!(
        pruefe_token_inhalt(b"", "x", jetzt),
        TokenPruefung::Ungueltig
    );
    assert_eq!(
        pruefe_token_inhalt(br#"{"token":"","expires_at":9999999999}"#, "", jetzt),
        TokenPruefung::Ungueltig
    );
    let _ = std::fs::remove_file(&pfad);
}

#[test]
fn browser_befehl_waehlt_app_oder_fallback() {
    let url = "http://kalnor.localhost:8741/login?token=abc";
    let (prog, args) = waehle_browser_befehl(true, url, |b| b == "chromium");
    assert_eq!(prog, "chromium");
    assert_eq!(args, vec![format!("--app={url}")]);

    let (prog_fb, args_fb) = waehle_browser_befehl(true, url, |_| false);
    assert_eq!(args_fb, vec![url.to_owned()]);
    assert!(prog_fb == "xdg-open" || prog_fb == "open");

    let (prog_norm, args_norm) = waehle_browser_befehl(false, url, |b| b == "chromium");
    assert_eq!(args_norm, vec![url.to_owned()]);
    assert!(prog_norm == "xdg-open" || prog_norm == "open");
}

#[test]
fn paket_shell_liegt_im_prefix_oder_im_expliziten_override() {
    let tmp = tempfile::tempdir().expect("temporärer Prefix");
    let exe = tmp.path().join("bin/kalnor");
    let paket = tmp.path().join("share/kalnor/desktop-shell");
    let lokal = tmp.path().join("bin/desktop-shell");
    std::fs::create_dir_all(&lokal).expect("Entwicklungs-Shell");
    std::fs::write(lokal.join("main.js"), "").expect("main.js");
    assert_eq!(finde_desktop_shell_pfad(&exe, true, None), None);
    assert_eq!(
        finde_desktop_shell_pfad(&exe, false, None),
        Some(lokal.clone())
    );
    std::fs::create_dir_all(&paket).expect("Paket-Shell");
    std::fs::write(paket.join("main.js"), "").expect("main.js");
    assert_eq!(finde_desktop_shell_pfad(&exe, true, None), Some(paket));
    assert_eq!(
        finde_desktop_shell_pfad(&exe, true, Some(lokal.clone())),
        Some(lokal)
    );
}

#[test]
fn waehle_neuestes_electron_bevorzugt_hoechste_version() {
    let tmp = tempfile::tempdir().expect("tempdir");
    for name in ["electron39", "electron44", "electron41"] {
        let dir = tmp.path().join(name);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let bin = dir.join("electron");
        std::fs::write(&bin, b"#!/bin/sh\n").expect("write");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let dirs = vec![
        tmp.path().join("electron39"),
        tmp.path().join("electron44"),
        tmp.path().join("electron41"),
    ];
    let gewaehlt = waehle_neuestes_electron(&dirs).expect("electron44");
    assert_eq!(gewaehlt, tmp.path().join("electron44").join("electron"));
}

#[test]
fn abweisungs_drossel_erlaubt_hoechstens_sechzig_zeilen() {
    let drossel = AbweisungsDrossel::default();
    for _ in 0..MAX_ABWEISUNGEN_PRO_FENSTER {
        assert_eq!(drossel.registriere(401), (None, true));
    }
    assert_eq!(drossel.registriere(401), (None, false));
    assert_eq!(drossel.registriere(401), (None, false));
    assert_eq!(drossel.registriere(421), (None, true));
}

#[test]
fn abweisungs_drossel_flusst_sammelzeile_je_fenster() {
    let drossel = AbweisungsDrossel::default();
    for _ in 0..MAX_ABWEISUNGEN_PRO_FENSTER {
        drossel.registriere(401);
    }
    for _ in 0..5 {
        drossel.registriere(401);
    }
    if let Ok(mut karte) = drossel.innere.lock() {
        let fenster = karte.get_mut(&401).expect("Fenster");
        fenster.start = Instant::now() - Duration::from_secs(61);
    }
    let (fluss, schreibe) = drossel.registriere(401);
    assert_eq!(fluss, Some(5));
    assert!(schreibe, "erste Zeile des neuen Fensters schreiben");
}

#[test]
fn enthaelt_nul_erkennt_nullzeichen() {
    assert!(!enthaelt_nul("normal"));
    assert!(enthaelt_nul("mit\0null"));
}

#[test]
fn kuerzen_zeichen_kuerzt_auf_laenge() {
    assert_eq!(kuerzen_zeichen("abc", 3), "abc");
    assert_eq!(kuerzen_zeichen("abcdef", 4), "a...");
}

#[test]
fn fehler_json_nennt_klasse_und_deutsche_meldung() {
    use kalnor_protocol::ereignis::{LaufBeendet, LaufEndStatus};
    use kalnor_protocol::{FehlerKlasse, LaufFehler};
    let mut ursache = LaufFehler::neu(FehlerKlasse::RateLimited, "deepseek");
    ursache.http_status = Wert::Bekannt(429);
    ursache.retry_after_ms = Wert::Bekannt(120_000);
    let mut ereignis = aufgabe("x");
    ereignis.payload = Payload::RunFinished(LaufBeendet {
        status: LaufEndStatus::Error,
        exit_code: Some(1),
        signal: None,
        detail: Wert::Bekannt("http:429".to_owned()),
        reported_cost_micro_usd: None,
        failure: Some(ursache),
    });
    let wert = fehler_json(&[aufgabe("a"), ereignis]);
    assert_eq!(wert["class"], "rate_limited");
    assert_eq!(wert["retry_after_ms"], 120_000);
    assert!(
        wert["message"]
            .as_str()
            .is_some_and(|m| m.contains("Request rate limit reached") && m.contains("2 min")),
        "{wert}"
    );
    assert_eq!(fehler_json(&[aufgabe("a")]), Value::Null);
}

#[test]
fn dauer_endet_mit_run_finished_trotz_spaeterer_ereignisse() {
    use kalnor_protocol::ereignis::{AenderungenVerworfen, LaufBeendet, LaufEndStatus};
    let mit_ts = |ts: &str, payload: Payload| {
        let mut ereignis = aufgabe("x");
        ereignis.ts = ts.to_owned();
        ereignis.payload = payload;
        ereignis
    };
    let ereignisse = vec![
        mit_ts(
            "2026-11-12T10:00:00.000Z",
            aufgabe("erster Auftrag").payload,
        ),
        mit_ts(
            "2026-11-12T10:00:30.000Z",
            Payload::RunFinished(LaufBeendet {
                status: LaufEndStatus::Completed,
                exit_code: Some(0),
                signal: None,
                detail: Wert::Unbekannt,
                reported_cost_micro_usd: None,
                failure: None,
            }),
        ),
        mit_ts(
            "2026-11-12T10:07:00.000Z",
            Payload::ChangesDiscarded(AenderungenVerworfen {
                session_id: "sess_00000000000000000000000000000000".to_owned(),
                files: 1,
                entries: None,
            }),
        ),
    ];
    assert_eq!(dauer_ms(&ereignisse, "succeeded"), Some(30_000));
}

fn aufgabe(prompt: &str) -> Ereignis {
    Ereignis {
        schema_version: 0,
        run_id: "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
        seq: 0,
        ts: "2026-11-08T10:00:00.000Z".to_owned(),
        actor_id: "runner".to_owned(),
        payload: Payload::TaskSubmitted(AuftragEingereicht {
            prompt: prompt.to_owned(),
            parent_run_id: None,
            access: None,
        }),
        prev_hash: "0".repeat(64),
    }
}

#[test]
fn auftrags_titel_nimmt_erste_nicht_leere_zeile() {
    assert_eq!(
        auftrags_titel(&[aufgabe("\n  \nErste Zeile\nZweite")]),
        Some("Erste Zeile".to_owned())
    );
}

#[test]
fn auftrags_titel_ist_null_ohne_task_submitted() {
    assert_eq!(auftrags_titel(&[]), None);
}

#[test]
fn auftrags_titel_ignoriert_anhaenge_und_notizen_bei_leerem_prompt() {
    let prompt = concat!(
        "   \n\n",
        "--- KALNOR-NOTIZEN {\"notes\":[],\"withheld_notes\":[{\"id\":\"priv/geheim.md\",",
        "\"title\":\"Geheim\",\"visibility\":\"private\"}]} ---\n",
        "--- ENDE KALNOR-NOTIZEN ---",
    );
    assert_eq!(auftrags_titel(&[aufgabe(prompt)]), None);
}

#[test]
fn auftrags_titel_kuerzt_auf_120_zeichen() {
    let prompt = format!("{}\nzweite", "a".repeat(130));
    let titel = auftrags_titel(&[aufgabe(&prompt)]).expect("Titel");
    assert_eq!(titel.chars().count(), 120);
    assert!(titel.ends_with("..."));
    assert_eq!(titel, format!("{}...", "a".repeat(117)));
}

#[test]
fn auftrag_ist_der_volle_prompt_woertlich() {
    let prompt = "Zeile eins\nZeile \"zwei\" \u{00e4}\u{00f6}\u{00fc}";
    assert_eq!(auftrag(&[aufgabe(prompt)]), Some(prompt));
}

#[test]
fn zugriff_fuer_audit_nennt_schreiben_und_ausfuehren() {
    assert_eq!(zugriff_fuer_audit("read"), None);
    assert_eq!(zugriff_fuer_audit("write"), Some("write".to_owned()));
    assert_eq!(zugriff_fuer_audit("exec"), Some("exec".to_owned()));
}

#[test]
fn sitzungs_sperre_entfernt_die_lock_datei_beim_drop() {
    let pfad =
        std::env::temp_dir().join(format!("kalnor-web-sitzungs-sperre-{}", std::process::id()));
    let _ = std::fs::remove_file(&pfad);
    std::fs::write(&pfad, b"x").unwrap();
    assert!(pfad.exists());
    {
        let _guard = SitzungsSperre::neu(pfad.clone());
        assert!(pfad.exists());
    }
    assert!(!pfad.exists());
}

pub(super) fn test_app_state(daten: &Path) -> AppState {
    AppState {
        token_pfad: daten.join("web/token"),
        anmeldungs_sperre: Arc::new(Mutex::new(())),
        login_throttle: Arc::new(Mutex::new(auth::LoginThrottle::default())),
        audit_sperre: Arc::new(Mutex::new(())),
        sitzungen: Sitzungen::neu(daten.join("web/sessions.json"), 9000),
        kinder: LaufendeKinder::neu(),
        abweisungs_drossel: AbweisungsDrossel::default(),
        port: 9000,
        bind_ip: "127.0.0.1".to_owned(),
        allowed_hosts: Vec::new(),
        vorschau_port: 9001,
        vorschauen: vorschau::Vorschauen::neu(),
        aenderungen_cache: AenderungenCache::default(),
        lauf_cache: LaufCache::default(),
        daten: daten.to_path_buf(),
        audit: daten.join("web/audit.jsonl"),
        preise: kalnor_ledger::preise::laden(include_str!("../../../../config/prices.v3.json"))
            .expect("Preise"),
        kontingente: Arc::new(crate::kontingente::Kontingente::neu(daten.to_path_buf())),
        extern_import: crate::extern_verbrauch::GeteilterStatus::default(),
        terminals: shell::Terminals::default(),
        warteschlange: KettenWarteschlange::default(),
    }
}

#[allow(clippy::too_many_arguments)]
fn test_lauf_erzeugen(
    ledger: &SqliteLedger,
    run_id: &RunId,
    backend: &str,
    model: Option<&str>,
    session: Option<&str>,
    cwd: &Path,
    prompt: &str,
    answer: Option<&str>,
    parent_run_id: Option<&str>,
) {
    use kalnor_protocol::ereignis::{AssistentText, LaufBeendet, LaufEndStatus, LaufGestartet};
    ledger.anlegen(run_id).expect("anlegen");
    let mut h = 0_u64;
    let mut haenge = |payload: Payload| {
        h += 1;
        ledger
            .anhaengen(
                run_id,
                &kalnor_protocol::NeuesEreignis {
                    schema_version: 0,
                    ts: format!("2026-11-23T10:00:{h:02}.000Z"),
                    actor_id: "test".to_owned(),
                    payload,
                },
            )
            .expect("anhaengen");
    };
    haenge(Payload::TaskSubmitted(AuftragEingereicht {
        prompt: prompt.to_owned(),
        parent_run_id: parent_run_id.map(str::to_owned),
        access: Some(ZugriffArt::Lesen),
    }));
    haenge(Payload::RunStarted(LaufGestartet {
        backend: backend.to_owned(),
        model: model
            .map(|m| Wert::Bekannt(m.to_owned()))
            .unwrap_or(Wert::Unbekannt),
        session_id: session
            .map(|s| Wert::Bekannt(s.to_owned()))
            .unwrap_or(Wert::Unbekannt),
        cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
        workcopy_id: None,
        mcp: None,
        mcp_write: None,
        allow_risk: None,
        skills: None,
        reasoning: None,
        effort: None,
        server: None,
        server_kind: None,
    }));
    if let Some(a) = answer {
        haenge(Payload::AssistantText(AssistentText {
            text: a.to_owned(),
            partial: None,
        }));
    }
    haenge(Payload::RunFinished(LaufBeendet {
        status: LaufEndStatus::Completed,
        exit_code: Some(0),
        signal: None,
        detail: Wert::Unbekannt,
        reported_cost_micro_usd: None,
        failure: None,
    }));
    let lease = ledger
        .lease_uebernehmen(run_id, "owner", 60_000)
        .expect("lease");
    let r1 = ledger
        .uebergang(run_id, "starting", 0, lease.epoche, "owner")
        .expect("starting");
    let r2 = ledger
        .uebergang(run_id, "running", r1, lease.epoche, "owner")
        .expect("running");
    ledger
        .uebergang(run_id, "succeeded", r2, lease.epoche, "owner")
        .expect("succeeded");
}

#[test]
fn warteschlange_bearbeiten_und_verschieben_erhaelt_auftraege() {
    let dir = tempfile::tempdir().expect("Testverzeichnis");
    let zustand = test_app_state(dir.path());
    let chain = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned();
    let laufzeit = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("Laufzeit");
    laufzeit.block_on(async {
        let eintrag = |id| {
            let formular: FolgeFormular = serde_json::from_value(json!({
                "prompt": format!("Auftrag {id}"),
                "backend": "codex",
                "model": "gpt-6.1-sol",
                "attachments": ["bild.png"],
                "notes": ["wissen.md"]
            }))
            .expect("Formular");
            WarteschlangenEintrag {
                id,
                revision: 0,
                ansicht: WarteschlangenEintragAnsicht {
                    id,
                    target_run_id: chain.clone(),
                    prompt_preview: formular.prompt.clone(),
                    backend: "codex".to_owned(),
                    model: formular.modell.clone(),
                    effort: None,
                    access: "read".to_owned(),
                    notes_count: 1,
                    attachments_count: 1,
                },
                formular,
                naechste_vorgabe: FolgeVorgabe {
                    backend: Backend::Codex,
                    modell: Some("gpt-6.1-sol".to_owned()),
                    effort: None,
                    reasoning: None,
                    service_tier: None,
                    cwd: dir.path().to_path_buf(),
                    allgemein: false,
                    werkzeuge: werkzeuge::WerkzeugWahl::default(),
                    recherche_aktiv: false,
                    hat_sitzung: false,
                    sitzung_beschaedigt: false,
                    session_id: None,
                    letzter_lauf_id: chain.clone(),
                    worktree: false,
                    local_only: false,
                    egress_proxy: false,
                },
            }
        };
        zustand.warteschlange.innere.lock().await.insert(
            chain.clone(),
            KettenQueueZustand {
                eintraege: (1..=3).map(eintrag).collect(),
                hinweis: None,
            },
        );
        for (id, anchor_id, after, erwartete_ids) in [
            (3, 1, false, vec![3, 1, 2]),
            (3, 2, true, vec![1, 2, 3]),
            (1, 2, true, vec![2, 1, 3]),
            (1, 3, false, vec![2, 1, 3]),
        ] {
            let antwort = warteschlange_eintrag_verschieben(
                State(zustand.clone()),
                AxumPfad((chain.clone(), id)),
                Ok(Json(WarteschlangenVerschiebung { anchor_id, after })),
            )
            .await;
            assert_eq!(antwort.status(), StatusCode::OK);
            let karte = zustand.warteschlange.innere.lock().await;
            assert_eq!(
                karte[&chain]
                    .eintraege
                    .iter()
                    .map(|e| e.id)
                    .collect::<Vec<_>>(),
                erwartete_ids
            );
        }
        let antwort = warteschlange_eintrag_verschieben(
            State(zustand.clone()),
            AxumPfad((chain.clone(), 1)),
            Ok(Json(WarteschlangenVerschiebung {
                anchor_id: 99,
                after: false,
            })),
        )
        .await;
        assert_eq!(antwort.status(), StatusCode::CONFLICT);
        let antwort = warteschlange_eintrag_bearbeiten(
            State(zustand.clone()),
            AxumPfad((chain.clone(), 1)),
            Ok(Json(WarteschlangenBearbeitung {
                prompt: "Änderung\nmit Details".to_owned(),
                revision: 0,
            })),
        )
        .await;
        assert_eq!(antwort.status(), StatusCode::OK);
        // Ein zweites Fenster darf eine inzwischen gespeicherte Bearbeitung nicht überschreiben.
        let antwort = warteschlange_eintrag_bearbeiten(
            State(zustand.clone()),
            AxumPfad((chain.clone(), 1)),
            Ok(Json(WarteschlangenBearbeitung {
                prompt: "veraltet".to_owned(),
                revision: 0,
            })),
        )
        .await;
        assert_eq!(antwort.status(), StatusCode::CONFLICT);
        // Leere Prompts bleiben mit vorhandenen Anhängen zulässig.
        for prompt in ["-ungueltig", "a\0b"] {
            let antwort = warteschlange_eintrag_bearbeiten(
                State(zustand.clone()),
                AxumPfad((chain.clone(), 1)),
                Ok(Json(WarteschlangenBearbeitung {
                    prompt: prompt.to_owned(),
                    revision: 1,
                })),
            )
            .await;
            assert_eq!(antwort.status(), StatusCode::BAD_REQUEST);
        }
        let antwort =
            warteschlange_eintrag_lesen(State(zustand.clone()), AxumPfad((chain.clone(), 1))).await;
        assert_eq!(antwort.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(antwort.into_body(), 100_000)
            .await
            .expect("Antwort");
        let wert: Value = serde_json::from_slice(&bytes).expect("JSON");
        assert_eq!(wert["prompt"], "Änderung\nmit Details");
        assert_eq!(wert["revision"], 1);
        let mut karte = zustand.warteschlange.innere.lock().await;
        let q = karte.get_mut(&chain).expect("Queue");
        assert_eq!(
            q.eintraege.iter().map(|e| e.id).collect::<Vec<_>>(),
            [2, 1, 3]
        );
        let gespeichert = &q.eintraege[1];
        assert_eq!(gespeichert.formular.attachments, ["bild.png"]);
        assert_eq!(gespeichert.formular.notes, ["wissen.md"]);
        assert_eq!(gespeichert.formular.modell.as_deref(), Some("gpt-6.1-sol"));
        assert_eq!(gespeichert.ansicht.prompt_preview, "Änderung mit Details");
        q.eintraege.remove(1);
        drop(karte);
        let antwort = warteschlange_eintrag_bearbeiten(
            State(zustand.clone()),
            AxumPfad((chain.clone(), 1)),
            Ok(Json(WarteschlangenBearbeitung {
                prompt: "zu spät".to_owned(),
                revision: 1,
            })),
        )
        .await;
        assert_eq!(antwort.status(), StatusCode::NOT_FOUND);
    });
}

#[test]
fn folge_formular_parsen_und_deny_unknown_fields() {
    let ok: FolgeFormular = serde_json::from_value(json!({
        "prompt": "weiter",
        "backend": "codex",
        "model": "gpt-5",
        "effort": "high",
        "enqueue": true
    }))
    .expect("gueltiges FolgeFormular");
    assert_eq!(ok.backend.as_deref(), Some("codex"));
    assert_eq!(ok.modell.as_deref(), Some("gpt-5"));
    assert_eq!(ok.effort.as_deref(), Some("high"));
    assert!(ok.enqueue);
    assert!(!ok.interrupt);

    let interrupt_form: FolgeFormular = serde_json::from_value(json!({
        "prompt": "sofort",
        "interrupt": true
    }))
    .expect("interrupt FolgeFormular");
    assert!(interrupt_form.interrupt);
    assert!(!interrupt_form.enqueue);

    let minimal: FolgeFormular =
        serde_json::from_value(json!({"prompt": "nur text"})).expect("minimal");
    assert!(!minimal.enqueue);
    assert!(!minimal.interrupt);
    assert!(minimal.backend.is_none());
    assert!(minimal.modell.is_none());

    let unbekannt: Result<FolgeFormular, _> =
        serde_json::from_value(json!({"prompt": "x", "unbekanntes_feld": 1}));
    assert!(unbekannt.is_err(), "deny_unknown_fields muss greifen");
}

#[test]
fn folge_plan_behaelt_resume_bei_modell_und_effort_wechsel_auf_cli_backends() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cwd = home.join("projekt");
    let daten = dir.path().join("daten");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&daten).unwrap();
    let zustand = test_app_state(&daten);
    let laufzeit = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    for (backend, alt_modell, neu_modell, effort) in [
        ("claude", "claude-haiku-5-5", "claude-sonnet-5-5", "high"),
        (
            "agy",
            "gemini-pro-orchestrator-neon",
            "gemini-4-neon-high",
            "medium",
        ),
    ] {
        let rid = RunId::neu().unwrap();
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        test_lauf_erzeugen(
            &ledger,
            &rid,
            backend,
            Some(alt_modell),
            Some("sess_11111111111111111111111111111111"),
            &cwd,
            "Erste Frage",
            Some("Erste Antwort"),
            None,
        );
        drop(ledger);
        let formular: FolgeFormular = serde_json::from_value(json!({
            "prompt": "Nachfrage",
            "model": neu_modell,
            "effort": effort
        }))
        .unwrap();
        let plan = laufzeit
            .block_on(folge_plan_mit_home(
                &zustand,
                &rid,
                rid.as_str(),
                &formular,
                "/api/runs/test/follow-up",
                Some(&home),
            ))
            .expect("Plan");
        assert_eq!(plan.backend.name(), backend);
        assert_eq!(plan.modell.as_deref(), Some(neu_modell));
        assert_eq!(plan.effort.as_deref(), Some(effort));
        assert_eq!(
            plan.resume.as_deref(),
            Some("sess_11111111111111111111111111111111")
        );
        assert_eq!(plan.folgt_auf.as_deref(), Some(rid.as_str()));
        assert!(!plan.prompt_stdin);
    }

    // Codex mit effort + resume (ohne Modellliste in Temp-HOME bleibt model None oder geerbt).
    let rid = RunId::neu().unwrap();
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    test_lauf_erzeugen(
        &ledger,
        &rid,
        "codex",
        Some("gpt-5"),
        Some("sess_22222222222222222222222222222222"),
        &cwd,
        "Codex Frage",
        Some("Codex Antwort"),
        None,
    );
    drop(ledger);
    let formular: FolgeFormular = serde_json::from_value(json!({
        "prompt": "Codex weiter",
        "effort": "xhigh"
    }))
    .unwrap();
    let plan = laufzeit
        .block_on(folge_plan_mit_home(
            &zustand,
            &rid,
            rid.as_str(),
            &formular,
            "/api/runs/test/follow-up",
            Some(&home),
        ))
        .expect("Codex Plan");
    assert_eq!(plan.backend, Backend::Codex);
    assert_eq!(plan.effort.as_deref(), Some("xhigh"));
    assert_eq!(
        plan.resume.as_deref(),
        Some("sess_22222222222222222222222222222222")
    );
}

#[test]
fn folge_plan_loest_agy_basismodell_mit_effort_auf_und_lehnt_falsche_stufe_ab() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cwd = home.join("projekt");
    let daten = dir.path().join("daten");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&daten).unwrap();
    let zustand = test_app_state(&daten);
    let laufzeit = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let rid = RunId::neu().unwrap();
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    test_lauf_erzeugen(
        &ledger,
        &rid,
        "agy",
        Some("gemini-pro-orchestrator-neon"),
        Some("sess_33333333333333333333333333333333"),
        &cwd,
        "Agy Frage",
        Some("Agy Antwort"),
        None,
    );
    drop(ledger);

    let ok_form: FolgeFormular = serde_json::from_value(json!({
        "prompt": "Weiter",
        "model": "gemini-4-neon",
        "effort": "high"
    }))
    .unwrap();
    let plan = laufzeit
        .block_on(folge_plan_mit_home(
            &zustand,
            &rid,
            rid.as_str(),
            &ok_form,
            "/api/runs/test/follow-up",
            Some(&home),
        ))
        .expect("agy Basismodell Plan");
    assert_eq!(plan.backend, Backend::Agy);
    assert_eq!(plan.modell.as_deref(), Some("gemini-4-neon-high"));
    assert_eq!(plan.effort.as_deref(), Some("high"));

    let bad_form: FolgeFormular = serde_json::from_value(json!({
        "prompt": "Weiter",
        "model": "gemini-4-neon",
        "effort": "max"
    }))
    .unwrap();
    let err = laufzeit
        .block_on(folge_plan_mit_home(
            &zustand,
            &rid,
            rid.as_str(),
            &bad_form,
            "/api/runs/test/follow-up",
            Some(&home),
        ))
        .err()
        .expect("max muss fuer gemini-4-neon abgelehnt werden");
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
}

#[test]
fn folge_plan_backend_und_provider_modellwechsel_nutzen_bereinigte_kontext_bruecke() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cwd = home.join("projekt");
    let daten = dir.path().join("daten");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(daten.join("sessions")).unwrap();
    let session = "sess_33333333333333333333333333333333";
    std::fs::write(daten.join("sessions").join(format!("{session}.json")), "{}").unwrap();

    let zustand = test_app_state(&daten);
    let laufzeit = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // Vorlauf mit Anhang, work-Notiz und withheld_notes.
    let body = "[Notiz work/geheim.md]\nSTRENG_GEHEIM_WORK\n";
    let body_hash = kalnor_protocol::kanonisch::sha256_hex(body.as_bytes());
    let vorlauf_prompt = format!(
        "Analysiere das Log\n\n--- KALNOR-ANHAENGE [\"geheim.txt\"] ---\n[Anhang 1: geheim.txt]\nALTE_ANHANG_DATEN\n[Ende Anhang 1]\n--- ENDE KALNOR-ANHAENGE ---\n\n--- KALNOR-NOTIZEN {{\"notes\":[{{\"id\":\"work/geheim.md\",\"title\":\"Work\",\"visibility\":\"arbeit\"}}],\"withheld_notes\":[{{\"id\":\"private/vault.md\",\"title\":\"GEHEIMER_VAULT_TITEL\",\"visibility\":\"privat\"}}],\"body_sha256\":\"{body_hash}\"}} ---\n{body}--- ENDE KALNOR-NOTIZEN ---"
    );

    let r1 = RunId::neu().unwrap();
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    test_lauf_erzeugen(
        &ledger,
        &r1,
        "claude",
        Some("claude-haiku-5-5"),
        Some("sess_claude_1"),
        &cwd,
        &vorlauf_prompt,
        Some("Hier ist meine erste Analyse."),
        None,
    );
    drop(ledger);

    // 1. Backend-Wechsel claude -> codex, agy, deepseek
    let codex_erwartet = laufzeit.block_on(async {
        let m = modelle::modelle_fuer(Backend::Codex, &zustand.preise).await;
        modelle::standard_oder_erstes(&m)
    });
    for (ziel, erwartet_modell) in [
        ("codex", codex_erwartet.as_deref()),
        ("agy", Some("gemini-pro-orchestrator-neon")),
        ("deepseek", Some("deepseek-flash")),
    ] {
        let formular: FolgeFormular = serde_json::from_value(json!({
            "prompt": "Fuehre das weiter",
            "backend": ziel
        }))
        .unwrap();
        let plan = laufzeit
            .block_on(folge_plan_mit_home(
                &zustand,
                &r1,
                r1.as_str(),
                &formular,
                "/api/runs/test/follow-up",
                Some(&home),
            ))
            .expect("Backend-Wechsel");
        assert!(plan.resume.is_none(), "{ziel} darf kein --resume haben");
        assert_eq!(plan.folgt_auf.as_deref(), Some(r1.as_str()));
        assert!(plan.prompt_stdin, "{ziel} braucht prompt_stdin");
        assert_eq!(plan.backend.name(), ziel);
        assert_eq!(plan.modell.as_deref(), erwartet_modell);
        assert!(plan.prompt.contains("Analysiere das Log"));
        assert_eq!(
            plan.prompt.contains("Hier ist meine erste Analyse."),
            ziel != "deepseek"
        );
        assert!(plan.prompt.contains("Fuehre das weiter"));
        assert!(!plan.prompt.contains("STRENG_GEHEIM_WORK"));
        assert!(!plan.prompt.contains("GEHEIMER_VAULT_TITEL"));
        assert!(!plan.prompt.contains("private/vault.md"));
        assert!(!plan.prompt.contains("ALTE_ANHANG_DATEN"));
        assert!(!plan.prompt.contains("KALNOR-NOTIZEN"));
        assert!(!plan.prompt.contains("KALNOR-ANHAENGE"));
    }

    // Auch die naechste Antwort derselben Sitzung kann die Notiz zitieren,
    // obwohl der zugehoerige Auftrag selbst keinen Notizblock mehr hat.
    let fortsetzung = RunId::neu().unwrap();
    let r2 = RunId::neu().unwrap();
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    test_lauf_erzeugen(
        &ledger,
        &fortsetzung,
        "claude",
        Some("claude-haiku-5-5"),
        Some("sess_claude_1"),
        &cwd,
        "Bitte genauer",
        Some("ZITAT_DER_NOTIZ"),
        Some(r1.as_str()),
    );
    // 2. Provider-Lauf: gleiches Modell -> --resume; anderes Modell -> Bruecke ohne --resume
    test_lauf_erzeugen(
        &ledger,
        &r2,
        "deepseek",
        Some("deepseek-flash"),
        Some(session),
        &cwd,
        "DeepSeek Start",
        Some("DeepSeek Antwort"),
        Some(fortsetzung.as_str()),
    );
    drop(ledger);

    let gleich: FolgeFormular =
        serde_json::from_value(json!({"prompt": "gleiches Modell"})).unwrap();
    let plan_gleich = laufzeit
        .block_on(folge_plan_mit_home(
            &zustand,
            &r2,
            r2.as_str(),
            &gleich,
            "/api/runs/test/follow-up",
            Some(&home),
        ))
        .expect("Provider gleiches Modell");
    assert_eq!(plan_gleich.resume.as_deref(), Some(session));
    assert!(!plan_gleich.prompt_stdin);

    let modell_wechsel: FolgeFormular = serde_json::from_value(json!({
        "prompt": "staerkeres Modell",
        "model": "deepseek-v4-pro"
    }))
    .unwrap();
    let plan_wechsel = laufzeit
        .block_on(folge_plan_mit_home(
            &zustand,
            &r2,
            r2.as_str(),
            &modell_wechsel,
            "/api/runs/test/follow-up",
            Some(&home),
        ))
        .expect("Provider Modellwechsel");
    assert!(plan_wechsel.resume.is_none());
    assert_eq!(plan_wechsel.folgt_auf.as_deref(), Some(r2.as_str()));
    assert_eq!(plan_wechsel.modell.as_deref(), Some("deepseek-v4-pro"));
    assert!(plan_wechsel.prompt_stdin);
    assert!(plan_wechsel.prompt.contains("Analysiere das Log"));
    assert!(plan_wechsel.prompt.contains("Bitte genauer"));
    assert!(!plan_wechsel.prompt.contains("ZITAT_DER_NOTIZ"));
    assert!(plan_wechsel.prompt.contains("DeepSeek Antwort"));
    assert!(!plan_wechsel.prompt.contains("STRENG_GEHEIM_WORK"));
}

#[test]
fn folge_plan_wechselt_bei_beschaedigter_sitzung_auf_kontext_bruecke() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cwd = home.join("projekt");
    let daten = dir.path().join("daten");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&daten).unwrap();
    let zustand = test_app_state(&daten);
    let laufzeit = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let r1 = RunId::neu().unwrap();
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    ledger.anlegen(&r1).unwrap();
    for payload in [
        Payload::TaskSubmitted(kalnor_protocol::ereignis::AuftragEingereicht {
            prompt: "Analysiere den Fehler".to_owned(),
            parent_run_id: None,
            access: None,
        }),
        Payload::RunStarted(kalnor_protocol::ereignis::LaufGestartet {
            backend: "agy".to_owned(),
            session_id: kalnor_protocol::Wert::Bekannt("conv-kaputt".to_owned()),
            model: kalnor_protocol::Wert::Bekannt("claude-opus-5-5-high".to_owned()),
            cwd: kalnor_protocol::Wert::Bekannt(cwd.display().to_string()),
            server: None,
            server_kind: None,
            mcp: None,
            mcp_write: None,
            allow_risk: None,
            skills: None,
            workcopy_id: None,
            effort: Some("high".to_owned()),
            reasoning: None,
        }),
        Payload::RunFinished(kalnor_protocol::ereignis::LaufBeendet {
            status: kalnor_protocol::ereignis::LaufEndStatus::Error,
            exit_code: Some(3),
            signal: None,
            detail: kalnor_protocol::Wert::Bekannt(
                "exit code 3: context window exceeded".to_owned(),
            ),
            reported_cost_micro_usd: None,
            failure: Some(kalnor_protocol::LaufFehler::neu(
                kalnor_protocol::FehlerKlasse::ContextLength,
                "agy",
            )),
        }),
    ] {
        let e = kalnor_protocol::NeuesEreignis {
            schema_version: 0,
            ts: "2026-12-22T10:20:00Z".to_owned(),
            actor_id: "test".to_owned(),
            payload,
        };
        ledger.anhaengen(&r1, &e).unwrap();
    }
    let lease = ledger.lease_uebernehmen(&r1, "owner", 60_000).unwrap();
    let rev1 = ledger
        .uebergang(&r1, "starting", 0, lease.epoche, "owner")
        .unwrap();
    let rev2 = ledger
        .uebergang(&r1, "running", rev1, lease.epoche, "owner")
        .unwrap();
    ledger
        .uebergang(&r1, "failed", rev2, lease.epoche, "owner")
        .unwrap();
    drop(ledger);

    let formular: FolgeFormular = serde_json::from_value(json!({
        "prompt": "Versuch es sauber weiter"
    }))
    .unwrap();
    let plan = laufzeit
        .block_on(folge_plan_mit_home(
            &zustand,
            &r1,
            r1.as_str(),
            &formular,
            "/api/runs/test/follow-up",
            Some(&home),
        ))
        .expect("Folgeplan trotz beschaedigter Sitzung");
    assert!(
        plan.resume.is_none(),
        "bei beschaedigter Sitzung darf kein --resume auf die kaputte Session laufen"
    );
    assert!(
        plan.prompt_stdin,
        "Kontextbruecke muss per stdin uebergeben werden"
    );
    assert!(plan.prompt.contains("Analysiere den Fehler"));
}

#[test]
fn folge_plan_mit_compact_startet_frische_sitzung_mit_kontext_bruecke() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cwd = home.join("projekt");
    let daten = dir.path().join("daten");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&daten).unwrap();
    let zustand = test_app_state(&daten);
    let laufzeit = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let r1 = RunId::neu().unwrap();
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    test_lauf_erzeugen(
        &ledger,
        &r1,
        "claude",
        Some("claude-haiku-5-5"),
        Some("sess_claude_gesund"),
        &cwd,
        "Baue das Modul",
        Some("Modul fertig gebaut."),
        None,
    );
    drop(ledger);

    let formular: FolgeFormular = serde_json::from_value(json!({
        "prompt": "Fasse den Stand zusammen",
        "compact": true
    }))
    .unwrap();
    let plan = laufzeit
        .block_on(folge_plan_mit_home(
            &zustand,
            &r1,
            r1.as_str(),
            &formular,
            "/api/runs/test/follow-up",
            Some(&home),
        ))
        .expect("Compact-Folgeplan");
    assert!(
        plan.resume.is_none(),
        "bei compact=true darf kein --resume auf die alte Session laufen"
    );
    assert_eq!(plan.folgt_auf.as_deref(), Some(r1.as_str()));
    assert!(
        plan.prompt_stdin,
        "Kontextbruecke muss per stdin uebergeben werden"
    );
    assert!(plan.prompt.contains("Baue das Modul"));
    assert!(plan.prompt.contains("Modul fertig gebaut."));
    assert!(plan.prompt.contains("[Compaction]"));
    assert!(plan.prompt.contains("Fasse den Stand zusammen"));
}

#[test]
fn baue_gespraechskontext_startet_ab_letztem_compact_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let ledger = SqliteLedger::oeffnen(dir.path().join("ledger.sqlite")).unwrap();

    let r1 = RunId::neu().unwrap();
    let r2 = RunId::neu().unwrap();
    let r3 = RunId::neu().unwrap();
    let r4 = RunId::neu().unwrap();
    test_lauf_erzeugen(
        &ledger,
        &r1,
        "claude",
        Some("claude-haiku-5-5"),
        Some("s1"),
        &cwd,
        "ALTER_AUFTRAG_EINS",
        Some("ALTE_ANTWORT_EINS"),
        None,
    );
    let compact1_prompt = format!(
        "{KONTEXT_KOPF_PRAEFIX}neuer Abschnitt mit claude]{COMPACT_PROMPT_ANWEISUNG}\n\n{KONTEXT_ANFRAGE_MARKE}\nSession komprimieren"
    );
    test_lauf_erzeugen(
        &ledger,
        &r2,
        "claude",
        Some("claude-haiku-5-5"),
        Some("s2"),
        &cwd,
        &compact1_prompt,
        Some("ERSTE_KOMPAKTE_ZUSAMMENFASSUNG"),
        Some(r1.as_str()),
    );
    let compact2_prompt = format!(
        "{KONTEXT_KOPF_PRAEFIX}neuer Abschnitt mit claude]{COMPACT_PROMPT_ANWEISUNG}\n\n{KONTEXT_ANFRAGE_MARKE}\nSession komprimieren"
    );
    test_lauf_erzeugen(
        &ledger,
        &r3,
        "claude",
        Some("claude-haiku-5-5"),
        Some("s3"),
        &cwd,
        &compact2_prompt,
        Some("ZWEITE_AKTUELLE_ZUSAMMENFASSUNG"),
        Some(r2.as_str()),
    );
    test_lauf_erzeugen(
        &ledger,
        &r4,
        "claude",
        Some("claude-haiku-5-5"),
        Some("s3"),
        &cwd,
        "NEUER_AUFTRAG_NACH_COMPACT",
        Some("NEUE_ANTWORT_NACH_COMPACT"),
        Some(r3.as_str()),
    );

    let kette = vec![
        r1.as_str().to_owned(),
        r2.as_str().to_owned(),
        r3.as_str().to_owned(),
        r4.as_str().to_owned(),
    ];
    let kontext = baue_gespraechskontext(&ledger, &kette, Backend::Codex, Some("gpt-5")).unwrap();
    assert!(!kontext.contains("ALTER_AUFTRAG_EINS"));
    assert!(!kontext.contains("ALTE_ANTWORT_EINS"));
    assert!(!kontext.contains("ERSTE_KOMPAKTE_ZUSAMMENFASSUNG"));
    assert!(kontext.contains("ZWEITE_AKTUELLE_ZUSAMMENFASSUNG"));
    assert!(kontext.contains("NEUER_AUFTRAG_NACH_COMPACT"));
    assert!(kontext.contains("NEUE_ANTWORT_NACH_COMPACT"));
    assert!(!ist_compact_auftrag(
        "Normaler Text mit [Komprimierung] darin"
    ));
    // Ein normaler Backend-Wechsel-Prompt, dessen frueherer Verlauf den String
    // `\n\n[Komprimierung] ` enthaelt, darf NICHT faelschlich als Compact gelten.
    let gefaelschte_bruecke = format!(
        "{KONTEXT_KOPF_PRAEFIX}neuer Abschnitt mit codex]\n\nNutzer: Test\n\n[Komprimierung] bitte erklaeren\nAssistent: OK\n\n{KONTEXT_ANFRAGE_MARKE}\nNormale Frage"
    );
    assert!(!ist_compact_auftrag(&gefaelschte_bruecke));
    assert!(ist_compact_auftrag(&compact2_prompt));
}

#[test]
fn folge_plan_mit_skip_context_sendet_ohne_verlauf() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cwd = home.join("projekt");
    let daten = dir.path().join("daten");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&daten).unwrap();
    let zustand = test_app_state(&daten);
    let laufzeit = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let r1 = RunId::neu().unwrap();
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    test_lauf_erzeugen(
        &ledger,
        &r1,
        "local",
        Some("ollama/qwen"),
        Some("sess_11111111111111111111111111111111"),
        &cwd,
        "GEHEIMER_LOKALER_ENTWURF",
        Some("VERTRAULICHE_LOKALE_ANTWORT"),
        None,
    );
    drop(ledger);

    let ohne_verlauf: FolgeFormular = serde_json::from_value(json!({
        "prompt": "Frische Online-Frage",
        "backend": "claude",
        "skip_context": true
    }))
    .unwrap();
    let plan_ohne = laufzeit
        .block_on(folge_plan_mit_home(
            &zustand,
            &r1,
            r1.as_str(),
            &ohne_verlauf,
            "/api/runs/test/follow-up",
            Some(&home),
        ))
        .expect("Folgeplan mit skip_context");
    assert!(plan_ohne.resume.is_none());
    assert_eq!(plan_ohne.folgt_auf.as_deref(), Some(r1.as_str()));
    assert_eq!(plan_ohne.prompt, "Frische Online-Frage");
    assert!(!plan_ohne.prompt.contains("GEHEIMER_LOKALER_ENTWURF"));
    assert!(!plan_ohne.prompt.contains("VERTRAULICHE_LOKALE_ANTWORT"));
    assert!(!plan_ohne.prompt.contains(KONTEXT_KOPF_PRAEFIX));

    let mit_verlauf: FolgeFormular = serde_json::from_value(json!({
        "prompt": "Online-Frage mit Kontext",
        "backend": "claude",
        "skip_context": false
    }))
    .unwrap();
    let plan_mit = laufzeit
        .block_on(folge_plan_mit_home(
            &zustand,
            &r1,
            r1.as_str(),
            &mit_verlauf,
            "/api/runs/test/follow-up",
            Some(&home),
        ))
        .expect("Folgeplan ohne skip_context");
    assert!(plan_mit.prompt.contains("GEHEIMER_LOKALER_ENTWURF"));
    assert!(plan_mit.prompt.contains("VERTRAULICHE_LOKALE_ANTWORT"));

    // Auch bei einem spaeteren Backend-Wechsel (z. B. claude -> codex) nach einem
    // `skip_context`-Start darf der zurueckgehaltene lokale Verlauf nicht abfliessen.
    let r2_ohne = RunId::neu().unwrap();
    let r2_mit = RunId::neu().unwrap();
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    test_lauf_erzeugen(
        &ledger,
        &r2_ohne,
        "claude",
        Some("claude-haiku-5-5"),
        Some("sess_22222222222222222222222222222222"),
        &cwd,
        &plan_ohne.prompt,
        Some("ONLINE_ANTWORT_OHNE_VERLAUF"),
        Some(r1.as_str()),
    );
    test_lauf_erzeugen(
        &ledger,
        &r2_mit,
        "claude",
        Some("claude-haiku-5-5"),
        Some("sess_33333333333333333333333333333333"),
        &cwd,
        &plan_mit.prompt,
        Some("ONLINE_ANTWORT_MIT_VERLAUF"),
        Some(r1.as_str()),
    );

    let kontext_nach_skip = baue_gespraechskontext(
        &ledger,
        &[r1.as_str().to_owned(), r2_ohne.as_str().to_owned()],
        Backend::Codex,
        Some("gpt-5"),
    )
    .unwrap();
    assert!(!kontext_nach_skip.contains("GEHEIMER_LOKALER_ENTWURF"));
    assert!(!kontext_nach_skip.contains("VERTRAULICHE_LOKALE_ANTWORT"));
    assert!(kontext_nach_skip.contains("Frische Online-Frage"));
    assert!(kontext_nach_skip.contains("ONLINE_ANTWORT_OHNE_VERLAUF"));

    let kontext_nach_mit = baue_gespraechskontext(
        &ledger,
        &[r1.as_str().to_owned(), r2_mit.as_str().to_owned()],
        Backend::Codex,
        Some("gpt-5"),
    )
    .unwrap();
    assert!(kontext_nach_mit.contains("GEHEIMER_LOKALER_ENTWURF"));
    assert!(kontext_nach_mit.contains("ONLINE_ANTWORT_MIT_VERLAUF"));
}

#[test]
fn local_only_sperrt_folge_und_fork_auf_online_backends() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cwd = home.join("projekt");
    let daten = dir.path().join("daten");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&daten).unwrap();
    std::fs::create_dir_all(daten.join("sessions")).unwrap();
    std::fs::write(
        daten.join("sessions/sess_22222222222222222222222222222222.json"),
        "{}",
    )
    .unwrap();
    let zustand = test_app_state(&daten);
    let laufzeit = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let r1 = RunId::neu().unwrap();
    let r2 = RunId::neu().unwrap();
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    test_lauf_erzeugen(
        &ledger,
        &r1,
        "local",
        Some("ollama/qwen"),
        Some("sess_11111111111111111111111111111111"),
        &cwd,
        "VERTRAULICHER_START",
        Some("LOKALE_ANTWORT_1"),
        None,
    );
    test_lauf_erzeugen(
        &ledger,
        &r2,
        "local",
        Some("ollama/qwen"),
        Some("sess_22222222222222222222222222222222"),
        &cwd,
        "LOKALE_FOLGE",
        Some("LOKALE_ANTWORT_2"),
        Some(r1.as_str()),
    );
    verwaltung::local_only_setzen(&daten, r1.as_str()).expect("local_only setzen");
    assert!(verwaltung::ist_local_only(&ledger, &daten, &r1).unwrap());
    assert!(verwaltung::ist_local_only(&ledger, &daten, &r2).unwrap());
    drop(ledger);

    // Detail- und Listen-JSON melden `local_only: true`.
    let detail = laeufe_api::detail_json(&zustand, &r2, r2.as_str(), None).unwrap();
    assert_eq!(detail["local_only"], json!(true));
    let liste = laeufe_api::laeufe_json(&zustand).unwrap();
    let zeile = liste
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["run_id"] == r2.as_str())
        .unwrap();
    assert_eq!(zeile["local_only"], json!(true));

    // Subscription- und External-Backends (auch mit skip_context) werden mit 409 abgelehnt.
    for (backend, skip_context) in [
        ("claude", false),
        ("claude", true),
        ("codex", false),
        ("deepseek", false),
        ("deepseek", true),
    ] {
        let form: FolgeFormular = serde_json::from_value(json!({
            "prompt": "Versuch online",
            "backend": backend,
            "skip_context": skip_context
        }))
        .unwrap();
        let err = laufzeit
            .block_on(folge_plan_mit_home(
                &zustand,
                &r2,
                r2.as_str(),
                &form,
                "/api/runs/test/follow-up",
                Some(&home),
            ))
            .err()
            .expect("Online-Backend muss abgelehnt werden");
        assert_eq!(err.status(), StatusCode::CONFLICT, "backend={backend}");
        let body = laufzeit
            .block_on(axum::body::to_bytes(err.into_response().into_body(), 4096))
            .unwrap();
        let val: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(val["code"], json!("local_only_locked"));
    }

    // Auch ein Fork auf ein Online-Backend wird hart abgelehnt.
    let vorgabe_r2 = FolgeVorgabe {
        backend: Backend::Lokal,
        modell: Some("ollama/qwen".to_owned()),
        effort: None,
        reasoning: None,
        service_tier: None,
        cwd: cwd.clone(),
        allgemein: false,
        werkzeuge: werkzeuge::WerkzeugWahl::default(),
        recherche_aktiv: false,
        hat_sitzung: true,
        sitzung_beschaedigt: false,
        session_id: Some("sess_22222222222222222222222222222222".to_owned()),
        letzter_lauf_id: r2.as_str().to_owned(),
        worktree: false,
        local_only: false,
        egress_proxy: false,
    };
    let fork_online: FolgeFormular = serde_json::from_value(json!({
        "prompt": "Fork online",
        "backend": "claude"
    }))
    .unwrap();
    let err_fork = laufzeit
        .block_on(folge_plan_aus_vorgabe_mit_modus(
            &zustand,
            &vorgabe_r2,
            true,
            &fork_online,
            "/api/runs/test/fork",
            true,
            FolgeModus::Fork {
                eltern: Some(r1.as_str().to_owned()),
                vorfahren: vec![r1.as_str().to_owned()],
            },
        ))
        .err()
        .expect("Fork auf Online-Backend muss abgelehnt werden");
    assert_eq!(err_fork.status(), StatusCode::CONFLICT);

    // Lokales Backend bleibt erlaubt.
    let lokal_form: FolgeFormular = serde_json::from_value(json!({
        "prompt": "Weiter lokal",
        "backend": "local"
    }))
    .unwrap();
    let ok_plan = laufzeit
        .block_on(folge_plan_mit_home(
            &zustand,
            &r2,
            r2.as_str(),
            &lokal_form,
            "/api/runs/test/follow-up",
            Some(&home),
        ))
        .expect("Lokal muss erlaubt bleiben");
    assert_eq!(ok_plan.backend, Backend::Lokal);
}

#[test]
fn local_only_meta_sperrt_rein_lokal_und_verhindert_entsperren_oder_mischgespraech() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("projekt");
    let daten = dir.path().join("daten");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&daten).unwrap();
    let zustand = test_app_state(&daten);
    let laufzeit = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let r_lokal = RunId::neu().unwrap();
    let r_mix_1 = RunId::neu().unwrap();
    let r_mix_2 = RunId::neu().unwrap();
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    test_lauf_erzeugen(
        &ledger,
        &r_lokal,
        "local",
        Some("ollama/qwen"),
        Some("s1"),
        &cwd,
        "Nur lokal",
        Some("OK"),
        None,
    );
    test_lauf_erzeugen(
        &ledger,
        &r_mix_1,
        "local",
        Some("ollama/qwen"),
        Some("s2"),
        &cwd,
        "Erst lokal",
        Some("OK"),
        None,
    );
    test_lauf_erzeugen(
        &ledger,
        &r_mix_2,
        "claude",
        Some("claude-haiku-5-5"),
        Some("s3"),
        &cwd,
        "Dann online",
        Some("OK"),
        Some(r_mix_1.as_str()),
    );
    drop(ledger);

    // Rein lokales Gespraech laesst sich sperren.
    let resp_lock = laufzeit.block_on(verwaltung::meta(
        State(zustand.clone()),
        AxumPfad(r_lokal.as_str().to_owned()),
        Ok(Json(json!({ "local_only": true }))),
    ));
    assert_eq!(resp_lock.status(), StatusCode::OK);

    // Entsperren wird hart abgelehnt (409).
    let resp_unlock = laufzeit.block_on(verwaltung::meta(
        State(zustand.clone()),
        AxumPfad(r_lokal.as_str().to_owned()),
        Ok(Json(json!({ "local_only": false }))),
    ));
    assert_eq!(resp_unlock.status(), StatusCode::CONFLICT);

    // Gemischtes Gespraech (mit Online-Anteil) laesst sich nicht mehr sperren (409).
    let resp_mix = laufzeit.block_on(verwaltung::meta(
        State(zustand.clone()),
        AxumPfad(r_mix_1.as_str().to_owned()),
        Ok(Json(json!({ "local_only": true }))),
    ));
    assert_eq!(resp_mix.status(), StatusCode::CONFLICT);
}

#[test]
fn baue_gespraechskontext_kuerzt_aelteste_zuege_unter_limit() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let ledger = SqliteLedger::oeffnen(dir.path().join("ledger.sqlite")).unwrap();
    let r1 = RunId::neu().unwrap();
    let r2 = RunId::neu().unwrap();
    let r3 = RunId::neu().unwrap();
    let lang = "X".repeat(15_000);
    test_lauf_erzeugen(
        &ledger,
        &r1,
        "claude",
        Some("claude-haiku-5-5"),
        Some("s1"),
        &cwd,
        "ERSTER_URALT_PROMPT",
        Some(&lang),
        None,
    );
    test_lauf_erzeugen(
        &ledger,
        &r2,
        "claude",
        Some("claude-haiku-5-5"),
        Some("s1"),
        &cwd,
        "ZWEITER_PROMPT",
        Some(&lang),
        Some(r1.as_str()),
    );
    test_lauf_erzeugen(
        &ledger,
        &r3,
        "claude",
        Some("claude-haiku-5-5"),
        Some("s1"),
        &cwd,
        "NEUESTER_PROMPT",
        Some("NEUESTE_ANTWORT"),
        Some(r2.as_str()),
    );
    let kette = vec![
        r1.as_str().to_owned(),
        r2.as_str().to_owned(),
        r3.as_str().to_owned(),
    ];
    let kontext = baue_gespraechskontext(&ledger, &kette, Backend::Codex, Some("gpt-5")).unwrap();
    assert!(kontext.chars().count() <= MAX_KONTEXT_ZEICHEN);
    assert!(kontext.contains("NEUESTER_PROMPT"));
    assert!(kontext.contains("NEUESTE_ANTWORT"));
    assert!(!kontext.contains("ERSTER_URALT_PROMPT"));
    assert!(kontext.contains("older turns truncated"));
}

#[test]
fn folge_plan_ablehnt_ungueltige_backend_modell_effort_und_reasoning_felder() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cwd = home.join("projekt");
    let daten = dir.path().join("daten");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&daten).unwrap();
    let zustand = test_app_state(&daten);
    let laufzeit = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let rid = RunId::neu().unwrap();
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    test_lauf_erzeugen(
        &ledger,
        &rid,
        "claude",
        Some("claude-haiku-5-5"),
        Some("sess_44444444444444444444444444444444"),
        &cwd,
        "Start",
        Some("Antwort"),
        None,
    );
    drop(ledger);

    for fall in [
        json!({"prompt": "x", "backend": ""}),
        json!({"prompt": "x", "backend": "unbekannt"}),
        json!({"prompt": "x", "model": ""}),
        json!({"prompt": "x", "model": "gibt-es-nicht"}),
        json!({"prompt": "x", "effort": "ultra"}),
        json!({"prompt": "x", "backend": "codex", "effort": "max"}),
        json!({"prompt": "x", "backend": "deepseek", "effort": "low"}),
        json!({"prompt": "x", "reasoning": "low"}),
    ] {
        let formular: FolgeFormular = serde_json::from_value(fall.clone()).unwrap();
        let err = laufzeit
            .block_on(folge_plan_mit_home(
                &zustand,
                &rid,
                rid.as_str(),
                &formular,
                "/api/runs/test/follow-up",
                Some(&home),
            ))
            .err()
            .unwrap_or_else(|| panic!("400 erwartet fuer {fall}"));
        assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{fall}");
    }
}

#[test]
fn baue_gespraechskontext_filtert_geheimnisse_aus_nutzer_und_assistent() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let ledger = SqliteLedger::oeffnen(dir.path().join("ledger.sqlite")).unwrap();
    let r1 = RunId::neu().unwrap();
    let sk_geheim = ["sk", "-", "secret1234567890abcdef"].concat();
    let bearer_geheim = "tok_0123456789abcdefghijABCDEFGHIJ";
    let env_geheim = "ds_secret_value_12345678";
    let nutzer_text = format!(
        "Nutze {sk_geheim} und Authorization: Bearer {bearer_geheim} sowie DEEPSEEK_API_KEY={env_geheim}"
    );
    let assistent_text = format!(
        "Ergebnis mit {sk_geheim} und Bearer {bearer_geheim} sowie DEEPSEEK_API_KEY={env_geheim}"
    );
    test_lauf_erzeugen(
        &ledger,
        &r1,
        "claude",
        Some("claude-haiku-5-5"),
        Some("s1"),
        &cwd,
        &nutzer_text,
        Some(&assistent_text),
        None,
    );
    let kette = vec![r1.as_str().to_owned()];
    let kontext = baue_gespraechskontext(&ledger, &kette, Backend::Codex, Some("gpt-5")).unwrap();
    assert!(!kontext.contains(&sk_geheim), "{kontext}");
    assert!(!kontext.contains(bearer_geheim), "{kontext}");
    assert!(!kontext.contains(env_geheim), "{kontext}");
    assert!(kontext.contains("[geschwärzt:"), "{kontext}");
}

#[test]
fn sofort_senden_ergaenzt_die_eigentliche_eingabe() {
    let vorher = format!(
        "{KONTEXT_KOPF_PRAEFIX}neuer Abschnitt]\n\nAlte Antwort\n\n{KONTEXT_ANFRAGE_MARKE}\nOriginalauftrag\n\n--- KALNOR-ANHAENGE [\"alt.txt\"] ---\nAlter Anhang\n--- ENDE KALNOR-ANHAENGE ---"
    );
    assert_eq!(
        auftrag_ergaenzen(&vorher, "Zusatz"),
        "Originalauftrag\n\nSupplement:\nZusatz"
    );
    assert_eq!(auftrag_ergaenzen(&vorher, ""), "Originalauftrag");
    assert_eq!(auftrag_ergaenzen("", "Zusatz"), "Zusatz");
}

#[test]
fn sofort_senden_behaelt_bisherige_ergaenzungen() {
    let erster_ersatz = auftrag_ergaenzen("Originalauftrag", "Erste Ergänzung");
    assert_eq!(
        auftrag_ergaenzen(&erster_ersatz, "Zweite Ergänzung"),
        "Originalauftrag\n\nSupplement:\nErste Ergänzung\n\nSupplement:\nZweite Ergänzung"
    );
}

#[test]
fn bereinige_benutzer_prompt_trennt_an_letzter_anfrage_marke() {
    let prompt = format!(
        "{KONTEXT_KOPF_PRAEFIX}neuer Abschnitt mit deepseek]\n\nNutzer: Erste Frage\nAssistent: Text mit\n{KONTEXT_ANFRAGE_MARKE}\nim Verlauf\n\n{KONTEXT_ANFRAGE_MARKE}\nEigentliche neue Frage"
    );
    assert_eq!(verlaufsauftrag(&prompt).eingabe, "Eigentliche neue Frage");
}

#[test]
fn bereinige_benutzer_prompt_entfernt_projekt_kontext_block() {
    let mit_kontext = verwaltung::projekt_kontext_anhaengen(
        "Bitte baue Feature X".to_owned(),
        "Nutze immer cargo fmt",
    );
    assert_eq!(
        verlaufsauftrag(&mit_kontext).eingabe,
        "Bitte baue Feature X"
    );
}

#[test]
fn wiederholen_export_und_kontext_nutzen_nur_die_eingabe() {
    let dir = tempfile::tempdir().unwrap();
    let zustand = test_app_state(dir.path());
    let ledger = SqliteLedger::oeffnen(dir.path().join("ledger.sqlite")).unwrap();
    for kombination in 0..8 {
        let id = RunId::neu().unwrap();
        let eingabe = "  Meine Frage\nmit Umbruch  ";
        let mut roh = eingabe.to_owned();
        let mit_anhang = kombination & 1 != 0;
        let mit_projekt = kombination & 2 != 0;
        let mit_notiz = kombination & 4 != 0;
        if mit_anhang {
            roh.push_str("\n\n--- KALNOR-ANHAENGE [\"alt.txt\"] ---\nALTER_ANHANG\n--- ENDE KALNOR-ANHAENGE ---");
        }
        if mit_projekt {
            roh = verwaltung::projekt_kontext_anhaengen(
                roh,
                "ALTES_PROJEKT\n\n--- KALNOR-PROJEKT-KONTEXT ---\nWeiter",
            );
        }
        if mit_notiz {
            roh.push_str("\n\n--- KALNOR-NOTIZEN {\"notes\":[{\"id\":\"work/notiz.md\",\"title\":\"Titel\",\"visibility\":\"firma\"}]} ---\nALTE_NOTIZ\n--- ENDE KALNOR-NOTIZEN ---");
        }
        test_lauf_erzeugen(
            &ledger,
            &id,
            "claude",
            None,
            None,
            dir.path(),
            &roh,
            None,
            None,
        );
        let detail = detail_json(&zustand, &id, id.as_str(), None).unwrap();
        assert_eq!(detail["task"], eingabe, "Kombination {kombination}");
        assert_eq!(
            detail["attachments"].as_array().unwrap().len(),
            usize::from(mit_anhang)
        );
        assert_eq!(detail.get("notes").is_some(), mit_notiz);
        let kette = vec![id.to_string()];
        let kontext = baue_gespraechskontext(&ledger, &kette, Backend::Codex, None).unwrap();
        let export = crate::ergebnisse::konversation_markdown(&ledger, &kette).unwrap();
        for text in [kontext, export] {
            assert!(text.contains(eingabe.trim()), "{text}");
            for alt in ["ALTER_ANHANG", "ALTES_PROJEKT", "ALTE_NOTIZ", "KALNOR-"] {
                assert!(!text.contains(alt), "{text}");
            }
        }
    }
}

#[test]
fn kette_und_zweige_loest_branches_und_gewaehlten_zweig_auf() {
    let dir = tempfile::tempdir().expect("dir");
    let cwd = dir.path().join("cwd");
    std::fs::create_dir_all(&cwd).expect("cwd");
    let ledger = SqliteLedger::oeffnen(dir.path().join("ledger.sqlite")).expect("ledger");

    let r1 = RunId::parse("run_00000000000000000000000000000010").expect("r1");
    let r2a = RunId::parse("run_00000000000000000000000000000011").expect("r2a");
    let r3a = RunId::parse("run_00000000000000000000000000000012").expect("r3a");
    let r2b = RunId::parse("run_00000000000000000000000000000013").expect("r2b");
    let fremd = RunId::parse("run_00000000000000000000000000000099").expect("fremd");

    test_lauf_erzeugen(
        &ledger, &r1, "claude", None, None, &cwd, "Wurzel", None, None,
    );
    test_lauf_erzeugen(
        &ledger,
        &r2a,
        "claude",
        None,
        None,
        &cwd,
        "Erster Zweig mit sk-ant-api03-1234567890abcdefghijklmnopqrstuvwxyz1234567890",
        None,
        Some(r1.as_str()),
    );
    test_lauf_erzeugen(
        &ledger,
        &r3a,
        "claude",
        None,
        None,
        &cwd,
        "Weiter auf erstem Zweig",
        None,
        Some(r2a.as_str()),
    );
    test_lauf_erzeugen(
        &ledger,
        &r2b,
        "claude",
        None,
        None,
        &cwd,
        "Zweiter Zweig",
        None,
        Some(r1.as_str()),
    );
    test_lauf_erzeugen(
        &ledger,
        &fremd,
        "claude",
        None,
        None,
        &cwd,
        "Anderes Gespraech",
        None,
        None,
    );

    // Ohne ?branch: abwaertskompatibel juengster Zweig [r1, r2b]
    let (kette_standard, branches) = kette_und_zweige(&ledger, &r1, None).expect("standard");
    assert_eq!(kette_standard, vec![r1.as_str(), r2b.as_str()]);
    assert_eq!(branches.len(), 2);
    assert_eq!(branches[0].parent_run_id, r1.as_str());
    assert_eq!(branches[0].run_id, r2a.as_str());
    assert_eq!(branches[0].index, 1);
    assert_eq!(branches[0].total, 2);
    assert!(
        !branches[0].title_preview.contains("sk-ant-api03-"),
        "Geheimnis im title_preview muss gefiltert sein"
    );
    assert_eq!(branches[1].run_id, r2b.as_str());
    assert_eq!(branches[1].index, 2);
    assert_eq!(branches[1].total, 2);

    // Mit ?branch=r2a: folgt dem aelteren Zweig bis r3a
    let (kette_a, branches_a) = kette_und_zweige(&ledger, &r1, Some(&r2a)).expect("zweig a");
    assert_eq!(kette_a, vec![r1.as_str(), r2a.as_str(), r3a.as_str()]);
    assert_eq!(branches_a, branches);

    // Fremder Zweig wird mit Ungueltig abgelehnt
    assert!(matches!(
        kette_und_zweige(&ledger, &r1, Some(&fremd)),
        Err(DetailFehler::Ungueltig(_))
    ));
}

#[test]
fn inbox_route_wird_geheimnisgefiltert() {
    assert!(anzeige_wird_gefiltert("/api/inbox"));
}

#[cfg(unix)]
#[test]
fn bereinige_geloeschten_exe_pfad_nutzt_neues_binary_bei_deleted_suffix() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let binary = tmp.path().join("kalnor");
    std::fs::write(&binary, b"bin").expect("write");

    let geloescht = tmp.path().join("kalnor (deleted)");
    assert_eq!(bereinige_geloeschten_exe_pfad(geloescht), binary);

    let fehlt_geloescht = tmp.path().join("fehlt (deleted)");
    assert_eq!(
        bereinige_geloeschten_exe_pfad(fehlt_geloescht.clone()),
        fehlt_geloescht
    );

    assert_eq!(bereinige_geloeschten_exe_pfad(binary.clone()), binary);
}

#[test]
fn lauf_cache_invalidiert_bei_neuem_event_und_session_loeschung() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let daten = tmp.path().join("daten");
    let projekt = tmp.path().join("projekt");
    std::fs::create_dir_all(daten.join("sessions")).expect("sessions");
    std::fs::create_dir_all(&projekt).expect("projekt");

    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("ledger");
    let rid = RunId::parse("run_90000000000000000000000000000001").expect("rid");
    let sess = "01950000-0000-7000-8000-000000000001";
    test_lauf_erzeugen(
        &ledger,
        &rid,
        "deepseek",
        None,
        Some(sess),
        &projekt,
        "Cache Test",
        Some("erste antwort"),
        None,
    );
    let session_datei = daten.join("sessions").join(format!("{sess}.json"));
    std::fs::write(&session_datei, "{}").expect("session file");

    let zustand = test_app_state(&daten);

    // 1. Kaltstart fuellt LaufCache
    let liste1 = laeufe_json(&zustand).expect("laeufe 1");
    let arr1 = liste1.as_array().expect("array");
    assert_eq!(arr1.len(), 1);
    assert_eq!(arr1[0]["last_answer"], "erste antwort");
    assert_eq!(arr1[0]["resumable"], true);
    assert_eq!(arr1[0]["pending_changes"], 0);

    // 2. Zweiter Aufruf bedient sich aus warmem Cache und erkennt Session-Loeschung sofort
    std::fs::remove_file(&session_datei).expect("remove session");
    let liste2 = laeufe_json(&zustand).expect("laeufe 2");
    let arr2 = liste2.as_array().expect("array 2");
    assert_eq!(arr2[0]["resumable"], false);
    assert_eq!(arr2[0]["last_answer"], "erste antwort");

    // 3. Neues Event im Ledger erhoeht max_seq -> Cache erkennt Aenderung sofort
    ledger
        .anhaengen(
            &rid,
            &kalnor_protocol::NeuesEreignis {
                schema_version: 0,
                ts: "2026-10-01T10:05:00.000Z".to_owned(),
                actor_id: "claude".to_owned(),
                payload: Payload::AssistantText(kalnor_protocol::ereignis::AssistentText {
                    text: "zweite antwort".to_owned(),
                    partial: None,
                }),
            },
        )
        .expect("anhaengen");
    let liste3 = laeufe_json(&zustand).expect("laeufe 3");
    let arr3 = liste3.as_array().expect("array 3");
    assert_eq!(arr3[0]["last_answer"], "zweite antwort");
    assert_eq!(arr3[0]["last_event_at"], "2026-10-01T10:05:00.000Z");

    // 4. Inbox nutzt denselben Cache konsistent
    let ib = inbox::sammeln(&zustand, time::OffsetDateTime::now_utc()).expect("inbox");
    assert_eq!(ib.count, 0);
}

#[test]
fn port_datei_loescht_nur_eigenen_port() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pfad = dir.path().join("port");
    std::fs::write(&pfad, "8741").expect("write");

    // Fremder Guard (18741) darf die Port-Datei von 8741 nicht loeschen.
    drop(PortDatei::neu(pfad.clone(), 18741));
    assert_eq!(std::fs::read_to_string(&pfad).expect("read"), "8741");

    // Eigener Guard (8741) entfernt sie.
    drop(PortDatei::neu(pfad.clone(), 8741));
    assert!(!pfad.exists());
}

#[test]
fn egress_proxy_flag_nur_fuer_cli_backends_und_private_notizen_sperren_eskalation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daten = dir.path().join("data");
    let cwd = dir.path().join("ws");
    std::fs::create_dir_all(&daten).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    let zustand = test_app_state(&daten);

    // 1. CLI-Backend reicht --egress-proxy durch
    let plan = StartPlan {
        backend: Backend::Claude,
        klasse: "subscription",
        cwd: cwd.clone(),
        modell: None,
        zugriff: "read".to_owned(),
        timeout_s: Some(60),
        resume: None,
        folgt_auf: None,
        unterhaltung_fortsetzen: false,
        prompt: "hi".to_owned(),
        zugriff_im_audit: Some("read".to_owned()),
        reasoning: None,
        effort: None,
        agent: None,
        service_tier: None,
        fallback_model: None,
        max_budget_usd: None,
        werkzeuge: werkzeuge::WerkzeugWahl::default(),
        prompt_stdin: false,
        anhaenge: Vec::new(),
        bild_kennungen: Vec::new(),
        worktree: false,
        worktree_branch: None,
        local_only: false,
        lese_ordner: Vec::new(),
        egress_proxy: true,
    };
    let cmd = baue_befehl(Path::new("/bin/true"), &daten, &plan);
    let args: Vec<_> = cmd
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(args.iter().any(|a| a == "--egress-proxy"), "{args:?}");

    // 2. Nicht-CLI-Backends lehnen egress_proxy mit 400 ab
    let laufzeit = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let vorgabe = FolgeVorgabe {
        backend: Backend::Lokal,
        modell: Some("ollama/qwen".to_owned()),
        effort: None,
        reasoning: None,
        service_tier: None,
        cwd: cwd.clone(),
        allgemein: false,
        werkzeuge: werkzeuge::WerkzeugWahl::default(),
        recherche_aktiv: false,
        hat_sitzung: false,
        sitzung_beschaedigt: false,
        session_id: None,
        letzter_lauf_id: "run_00000000000000000000000001".to_owned(),
        worktree: false,
        local_only: false,
        egress_proxy: false,
    };
    let bad_form: FolgeFormular = serde_json::from_value(json!({
        "prompt": "test",
        "backend": "local",
        "egress_proxy": true
    }))
    .unwrap();
    let err = laufzeit
        .block_on(folge_plan_aus_vorgabe_mit_modus(
            &zustand,
            &vorgabe,
            false,
            &bad_form,
            "/api/runs/test/follow-up",
            false,
            FolgeModus::Folge,
        ))
        .err()
        .expect("egress_proxy on local must fail");
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);

    // 3. Private Wissensnotiz in der Kette sperrt Eskalation auf Online-Backend (409)
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    let rid = RunId::neu().unwrap();
    ledger.anlegen(&rid).unwrap();
    let note_prompt = "Frage\n\n--- KALNOR-NOTIZEN {\"notes\":[{\"id\":\"private/secret.md\",\"title\":\"Secret\",\"visibility\":\"privat\"}]} ---\n\n---\n--- ENDE KALNOR-NOTIZEN ---";
    ledger
        .anhaengen(
            &rid,
            &kalnor_protocol::NeuesEreignis {
                schema_version: 0,
                ts: "2026-10-01T10:00:01.000Z".to_owned(),
                actor_id: "user".to_owned(),
                payload: Payload::TaskSubmitted(kalnor_protocol::ereignis::AuftragEingereicht {
                    prompt: note_prompt.to_owned(),
                    parent_run_id: None,
                    access: None,
                }),
            },
        )
        .unwrap();
    let mut vorgabe_priv = vorgabe.clone();
    vorgabe_priv.letzter_lauf_id = rid.as_str().to_owned();
    let esc_form: FolgeFormular = serde_json::from_value(json!({
        "prompt": "Escalate",
        "backend": "claude"
    }))
    .unwrap();
    let err_priv = laufzeit
        .block_on(folge_plan_aus_vorgabe_mit_modus(
            &zustand,
            &vorgabe_priv,
            false,
            &esc_form,
            "/api/runs/test/follow-up",
            false,
            FolgeModus::Folge,
        ))
        .err()
        .expect("private note must block cloud escalation");
    assert_eq!(err_priv.status(), StatusCode::CONFLICT);
}
