//! Integration test suite slice: `chains`.

use super::*;

// ---------- Auftragsketten (R21c) ----------

const KETTE_BWRAP: &str = "/usr/bin/bwrap";

/// Ketten brauchen bwrap und eine delegierte cgroup-v2; sonst werden die Tests uebersprungen.
fn ketten_umgebung_ok() -> bool {
    if !Path::new(KETTE_BWRAP).is_file() {
        eprintln!("{KETTE_BWRAP} fehlt, Test uebersprungen");
        return false;
    }
    let probe = RunId::neu().expect("Probe-ID");
    match kalnor_runner::LaufCgroup::vorbereiten(&probe, Path::new("/sys/fs/cgroup")) {
        Ok(cgroup) => {
            let _ = cgroup.aufraeumen(Duration::from_secs(2), true);
            true
        }
        Err(fehler) => {
            eprintln!("cgroup nicht nutzbar ({fehler}), Test uebersprungen");
            false
        }
    }
}

pub(super) struct FakeAnbieter {
    kind: Child,
    port: u16,
}

impl Drop for FakeAnbieter {
    fn drop(&mut self) {
        let _ = self.kind.kill();
        let _ = self.kind.wait();
    }
}

pub(super) fn fake_anbieter(skript: &[Value], ordner: &Path) -> FakeAnbieter {
    fs::create_dir_all(ordner).expect("Skriptordner");
    let datei = ordner.join("skript.jsonl");
    let text: String = skript.iter().map(|z| format!("{z}\n")).collect();
    fs::write(&datei, text).expect("Skript");
    let port_datei = ordner.join("skript.port");
    let pfad = gemeinsam::hilfsbinary("fakeanbieter");
    #[allow(clippy::zombie_processes)]
    let kind = Command::new(pfad)
        .arg(&datei)
        .arg(ordner.join("anfragen.jsonl"))
        .arg(&port_datei)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("fakeanbieter starten");
    let ende = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(t) = fs::read_to_string(&port_datei)
            && let Ok(port) = t.trim().parse()
        {
            return FakeAnbieter { kind, port };
        }
        assert!(Instant::now() < ende, "fakeanbieter ohne Port");
        thread::sleep(Duration::from_millis(20));
    }
}

fn kette_antwort(inhalt: Value) -> Value {
    static ZAEHLER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nr = ZAEHLER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    serde_json::json!({"status": 200, "body": {
        "id": format!("web-resp-{nr}"), "model": "deepseek-flash",
        "choices": [{"message": inhalt}],
        "usage": {"prompt_tokens": 10, "prompt_cache_hit_tokens": 0,
                  "prompt_cache_miss_tokens": 10, "completion_tokens": 5,
                  "completion_tokens_details": {"reasoning_tokens": 0}}
    }})
}

pub(super) fn kette_text(text: &str) -> Value {
    kette_antwort(serde_json::json!({"role": "assistant", "content": text}))
}

fn kette_skript(verzoegerung_ms: u64) -> Vec<Value> {
    let plan = serde_json::json!({
        "schema_version": 0, "titel": "Webplan", "ziel": "Datei anlegen", "annahmen": [],
        "tickets": [{
            "id": "T1", "titel": "Datei", "ziel": "Die Datei anlegen",
            "kriterien": ["src/neu.rs existiert"], "prioritaet": 1, "abhaengig_von": [],
            "source_ref": null,
            "evidence_requirements": [{"kind": "source", "source_paths": ["src/neu.rs"]}],
            "execution": {"kind": "code_change", "write_paths": ["src"], "existing_work_item_id": null}
        }]
    });
    let mut plan_antwort = kette_text(&format!("Plan:\n```json\n{plan}\n```"));
    if verzoegerung_ms > 0 {
        plan_antwort["delay_ms"] = serde_json::json!(verzoegerung_ms);
    }
    let schreiben = kette_antwort(serde_json::json!({"role": "assistant", "content": null,
        "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "write_file",
            "arguments": serde_json::json!({"path": "src/neu.rs", "content": "fn neu() {}\n"}).to_string()}}]}));
    let review = kette_text(
        &serde_json::json!({
            "plan_covers_request": true,
            "criteria": [{"ticket_id": "T1", "index": 0, "verdict": "satisfied", "reason": "geprueft"}],
            "findings": []
        })
        .to_string(),
    );
    vec![plan_antwort, schreiben, kette_text("fertig"), review]
}

/// Server mit Fake-Anbieter fuer Ketten (alle Rollen ueber deepseek).
fn ketten_server(daten: &Path, home: &Path, anbieter: &FakeAnbieter) -> Server {
    ketten_server_mit(daten, home, anbieter, &[])
}

pub(super) fn ketten_server_mit(
    daten: &Path,
    home: &Path,
    anbieter: &FakeAnbieter,
    extra_env: &[(&str, &str)],
) -> Server {
    let cache = daten.parent().expect("Elternordner").join("cache");
    fs::create_dir_all(&cache).expect("Cache");
    let basis = format!("http://127.0.0.1:{}", anbieter.port);
    let mut env = vec![
        ("KALNOR_PROVIDER_BASE_URL", basis.as_str()),
        ("DEEPSEEK_API_KEY", "testschluessel-web-kette"),
        ("XDG_CACHE_HOME", cache.to_str().expect("Pfad")),
    ];
    env.extend_from_slice(extra_env);
    server_starten(daten, home, &env)
}

fn kette_body(cwd: &Path, prompt: &str) -> Value {
    serde_json::json!({
        "cwd": cwd.to_string_lossy(),
        "prompt": prompt,
        "class": "external",
        // Seit R23 P5 ist `auto` der Standard von `route`; diese Tests prueften R21 (feste
        // Rollen aus den Angaben), also ausdruecklich `fixed`.
        "route": "fixed",
        "roles": {
            "plan": {"backend": "deepseek", "model": "deepseek-flash"},
            "implement": {"backend": "deepseek", "model": "deepseek-flash"},
            "review": {"backend": "deepseek", "model": "deepseek-pro"}
        },
        "checks": [["test", "-f", "src/neu.rs"]]
    })
}

fn kette_status(server: &Server, cookie: &str, id: &str) -> Value {
    json_antwort(get_cookie(server, cookie, &format!("/api/chains/{id}")))
}

fn warte_auf_kette(server: &Server, cookie: &str, id: &str) -> Value {
    let ende = Instant::now() + Duration::from_secs(120);
    loop {
        let antwort = get_cookie(server, cookie, &format!("/api/chains/{id}"));
        if antwort.status().as_u16() == 200 {
            let status = json_antwort(antwort);
            let zustand = status["state"].as_str().unwrap_or("").to_owned();
            if ["succeeded", "failed", "cancelled", "unknown"].contains(&zustand.as_str()) {
                return status;
            }
        }
        assert!(Instant::now() < ende, "Kette {id} endete nicht");
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn ketten_defaults_zeigen_rollen_und_pruefbefehle_des_ordners() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    fs::create_dir_all(cwd.join(".kalnor")).expect("Ordner");
    fs::write(
        cwd.join(".kalnor/checks.json"),
        r#"{"version":1,"checks":[{"label":"Test","argv":["cargo","test","--offline"]}]}"#,
    )
    .expect("checks.json");
    let d = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/chains/defaults?cwd={}", cwd.to_string_lossy()),
    ));
    let abo = &d["classes"]["subscription"];
    assert_eq!(abo["plan"]["backend"], "claude");
    assert_eq!(abo["review"]["backend"], "codex");
    assert!(d["classes"]["local"]["implement"].is_null());
    assert_eq!(d["checks"]["source"], ".kalnor/checks.json");
    assert_eq!(d["checks"]["commands"][0]["label"], "Test");
    assert_eq!(d["checks"]["commands"][0]["argv"][0], "cargo");
    // Ohne Ordner keine Pruefbefehle; ein unzulaessiger Ordner ist 400.
    let ohne = json_antwort(get_cookie(&server, &cookie, "/api/chains/defaults"));
    assert!(ohne["checks"].is_null());
    let schlecht = get_cookie(&server, &cookie, "/api/chains/defaults?cwd=/etc");
    assert_eq!(schlecht.status().as_u16(), 400);
    server.stoppen();
}

#[test]
fn ketten_start_validiert_wie_die_cli_und_legt_nichts_an() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let gut = kette_body(&cwd, "Lege src/neu.rs an.");
    let faelle: Vec<(&str, Value, &str)> = vec![
        (
            "leerer Auftrag",
            {
                let mut b = gut.clone();
                b["prompt"] = "".into();
                b
            },
            "prompt",
        ),
        (
            "Bindestrich",
            {
                let mut b = gut.clone();
                b["prompt"] = "--evil".into();
                b
            },
            "prompt",
        ),
        (
            "fremder Ordner",
            {
                let mut b = gut.clone();
                b["cwd"] = "/etc".into();
                b
            },
            "cwd",
        ),
        (
            "unbekannte Klasse",
            {
                let mut b = gut.clone();
                b["class"] = "geheim".into();
                b
            },
            "class",
        ),
        (
            "Zugriff",
            {
                let mut b = gut.clone();
                b["access"] = "read".into();
                b
            },
            "access",
        ),
        (
            "Reviewer nicht unabhaengig",
            {
                let mut b = gut.clone();
                b["roles"]["review"] =
                    serde_json::json!({"backend": "deepseek", "model": "deepseek-flash"});
                b
            },
            "independent",
        ),
        (
            "Backend nicht in der Klasse",
            {
                let mut b = gut.clone();
                b["class"] = "local".into();
                b
            },
            "roles",
        ),
        (
            "Effort ohne Unterstuetzung",
            {
                let mut b = gut.clone();
                b["roles"]["plan"]["effort"] = "high".into();
                b
            },
            "effort",
        ),
        (
            "Effort unbekannt",
            {
                let mut b = gut.clone();
                b["roles"]["plan"]["effort"] = "enorm".into();
                b
            },
            "effort",
        ),
        (
            "Pruefbefehl leer",
            {
                let mut b = gut.clone();
                b["checks"] = serde_json::json!([[]]);
                b
            },
            "checks",
        ),
        (
            "Pruefbefehl mit Bindestrich",
            {
                let mut b = gut.clone();
                b["checks"] = serde_json::json!([["-x"]]);
                b
            },
            "checks",
        ),
        (
            "Reparaturen",
            {
                let mut b = gut.clone();
                b["max_repairs"] = 2.into();
                b
            },
            "max_repairs",
        ),
        (
            "Budget",
            {
                let mut b = gut.clone();
                b["budget_usd"] = "viel".into();
                b
            },
            "budget_usd",
        ),
        (
            "Schritte",
            {
                let mut b = gut.clone();
                b["max_steps"] = 0.into();
                b
            },
            "max_steps",
        ),
        (
            "Zeit",
            {
                let mut b = gut.clone();
                b["timeout"] = 0.into();
                b
            },
            "timeout",
        ),
        (
            "unbekanntes Feld",
            {
                let mut b = gut.clone();
                b["zusatz"] = 1.into();
                b
            },
            "body",
        ),
    ];
    for (name, body, enthaelt) in faelle {
        let antwort = post_json(&server, &cookie, "/api/chains", body);
        assert_eq!(antwort.status().as_u16(), 400, "{name}");
        let fehler = json_antwort(antwort)["error"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        assert!(fehler.starts_with("Invalid input"), "{name}: {fehler}");
        assert!(fehler.contains(enthaelt), "{name}: {fehler}");
    }
    // Nichts wurde gestartet.
    assert_eq!(laeufe_anzahl(&server, &cookie), 0);
    // CSRF: ohne Origin und ohne X-Kalnor kein Start.
    assert_eq!(
        post_json_ohne_origin(&server, &cookie, "/api/chains")
            .status()
            .as_u16(),
        403
    );
    assert_eq!(
        post_json_origin(
            &server,
            &cookie,
            "/api/chains/run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/cancel",
            "http://boese.example"
        )
        .status()
        .as_u16(),
        403
    );
    // Ohne Anmeldung 401.
    let roh = agent()
        .get(server.pfad_url("/api/chains").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .call()
        .expect("GET");
    assert_eq!(roh.status().as_u16(), 401);
    // Ungueltige und unbekannte IDs.
    assert_eq!(
        get_cookie(&server, &cookie, "/api/chains/kaputt")
            .status()
            .as_u16(),
        400
    );
    assert_eq!(
        get_cookie(
            &server,
            &cookie,
            "/api/chains/run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        )
        .status()
        .as_u16(),
        404
    );
    assert_eq!(
        post_json(
            &server,
            &cookie,
            "/api/chains/run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/cancel",
            serde_json::json!({})
        )
        .status()
        .as_u16(),
        404
    );
    server.stoppen();
}

#[test]
fn ketten_start_auf_reserviertem_ordner_ist_409_chain_reserved() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let kette = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let ordner = fs::canonicalize(&cwd).expect("cwd");
    let r = kalnor::kette::reservierung::Reservierung::fuer_diesen_prozess(kette, 1)
        .expect("Reservierung");
    kalnor::kette::reservierung::reservieren(&daten, &ordner, &r).expect("reservieren");
    let antwort = post_json(
        &server,
        &cookie,
        "/api/chains",
        kette_body(&cwd, "Lege src/neu.rs an."),
    );
    assert_eq!(antwort.status().as_u16(), 409);
    let wert = json_antwort(antwort);
    assert_eq!(wert["reason"], "chain_reserved");
    assert_eq!(wert["chain_run_id"], kette);
    assert!(wert["error"].as_str().unwrap_or("").contains("chain"));
    // Auch ein Schreiblauf wird abgelehnt (bestehendes Verhalten), ein Lauf nur lesend nicht geprueft.
    server.stoppen();
}

/// Das Test-Startprogramm ersetzt `kalnor chain run`: schreibt die Argumente
/// und antwortet wie die CLI.
fn fake_start(ordner: &Path, skript: &str) -> PathBuf {
    let pfad = ordner.join("fake-kalnor");
    skript_schreiben(&pfad, skript);
    pfad
}

#[test]
fn ketten_start_reicht_die_validierten_argumente_an_chain_run_weiter() {
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    let args = verzeichnis.path().join("args.txt");
    let bin = fake_start(
        verzeichnis.path(),
        &format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > {}\necho 'run: run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' >&2\nsleep 1\n",
            args.display()
        ),
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", bin.to_str().expect("Pfad")),
            ("DEEPSEEK_API_KEY", "testschluessel"),
        ],
    );
    let cookie = anmelden(&server);
    let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
    body["budget_usd"] = "2.5".into();
    body["max_repairs"] = 0.into();
    body["access"] = "exec".into();
    body["roles"]["plan"]["effort"] = serde_json::Value::Null;
    let antwort = post_json(&server, &cookie, "/api/chains", body);
    assert_eq!(antwort.status().as_u16(), 202, "Start");
    assert_eq!(
        json_antwort(antwort)["run_id"],
        "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    );
    let zeilen = argumente_zeilen(&args);
    assert_eq!(&zeilen[..2], ["chain", "run"]);
    assert!(zeilen_enthalten_paar(&zeilen, "--route", "fixed"));
    assert!(zeilen_enthalten_paar(&zeilen, "--class", "external"));
    assert!(zeilen_enthalten_paar(&zeilen, "--access", "exec"));
    assert!(zeilen_enthalten_paar(&zeilen, "--max-repairs", "0"));
    assert!(zeilen_enthalten_paar(&zeilen, "--budget-usd", "2.5"));
    assert!(zeilen_enthalten_paar(
        &zeilen,
        "--plan",
        "deepseek:deepseek-flash"
    ));
    assert!(zeilen_enthalten_paar(
        &zeilen,
        "--review",
        "deepseek:deepseek-pro"
    ));
    assert!(zeilen_enthalten_paar(
        &zeilen,
        "--check-json",
        r#"["test","-f","src/neu.rs"]"#
    ));
    // Der Auftrag steht nach `--`, nie als Option.
    let n = zeilen.len();
    assert_eq!(zeilen[n - 2], "--");
    assert_eq!(zeilen[n - 1], "Lege src/neu.rs an.");
    // Audit: Start mit Backend chain, ohne Auftragstext.
    let audit = warte_auf_audit(&daten, "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    assert!(audit.contains("\"backend\":\"chain\""), "{audit}");
    assert!(!audit.contains("src/neu.rs an"), "Auftrag im Audit");
    // Auch das Kind einer Kette gibt seinen Platz im Laufzaehler frei und meldet das.
    warte_auf_kind_ende(&daten, "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    server.stoppen();
}

#[test]
fn ketten_start_nimmt_route_an_wie_die_cli() {
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    let args = verzeichnis.path().join("args.txt");
    let bin = fake_start(
        verzeichnis.path(),
        &format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > {}\necho 'run: run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' >&2\nsleep 1\n",
            args.display()
        ),
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", bin.to_str().expect("Pfad"))],
    );
    let cookie = anmelden(&server);
    // Ohne `route` gilt der Standard auto (wie die CLI), mit `fixed` und `auto` steht die Wahl
    // ausdruecklich im Befehl: `--route` ist immer da.
    for (route, erwartet) in [
        (None, "auto"),
        (Some("fixed"), "fixed"),
        (Some("auto"), "auto"),
    ] {
        let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
        body.as_object_mut().unwrap().remove("route");
        if let Some(r) = route {
            body["route"] = r.into();
        }
        let antwort = post_json(&server, &cookie, "/api/chains", body);
        assert_eq!(antwort.status().as_u16(), 202, "{route:?}");
        assert!(
            zeilen_enthalten_paar(&argumente_zeilen(&args), "--route", erwartet),
            "{route:?}: {:?}",
            argumente_zeilen(&args)
        );
        std::thread::sleep(std::time::Duration::from_millis(1200));
    }
    // Modus auto mit gleichem Backend und Modell fuer Umsetzer und Reviewer: nur die festen
    // Rollen werden hier geprueft, die Paarung prueft der Router beim Start der Kette.
    let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
    body["route"] = "auto".into();
    body["roles"]["review"] = serde_json::json!({"backend": "deepseek", "model": "deepseek-flash"});
    let antwort = post_json(&server, &cookie, "/api/chains", body.clone());
    assert_eq!(antwort.status().as_u16(), 202, "auto");
    std::thread::sleep(std::time::Duration::from_millis(1200));
    // Dieselben Rollen im Modus fixed: nicht unabhaengig (400 wie die CLI).
    body["route"] = "fixed".into();
    let antwort = post_json(&server, &cookie, "/api/chains", body);
    assert_eq!(antwort.status().as_u16(), 400);
    // Ungueltige Werte und eine fuer die Klasse unzulaessige Rolle im Modus auto sind Bedienfehler
    // (codex mit exec ist dagegen seit der Vereinheitlichung erlaubt).
    let mut falsch = kette_body(&cwd, "Lege src/neu.rs an.");
    falsch["route"] = "router".into();
    let antwort = post_json(&server, &cookie, "/api/chains", falsch);
    assert_eq!(antwort.status().as_u16(), 400);
    assert!(
        json_antwort(antwort)["error"]
            .as_str()
            .unwrap_or("")
            .contains("route")
    );
    let mut ungueltige_klasse = kette_body(&cwd, "Lege src/neu.rs an.");
    ungueltige_klasse["route"] = "auto".into();
    ungueltige_klasse["class"] = "subscription".into();
    ungueltige_klasse["access"] = "exec".into();
    ungueltige_klasse["roles"] =
        serde_json::json!({"implement": {"backend": "deepseek", "model": "deepseek-v4-pro"}});
    let antwort = post_json(&server, &cookie, "/api/chains", ungueltige_klasse);
    assert_eq!(antwort.status().as_u16(), 400);
    assert!(
        json_antwort(antwort)["error"]
            .as_str()
            .unwrap_or("")
            .contains("subscription")
    );
    server.stoppen();
}

#[test]
fn ketten_start_nimmt_die_router_felder_an_und_prueft_sie_wie_die_cli() {
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    let args = verzeichnis.path().join("args.txt");
    let bin = fake_start(
        verzeichnis.path(),
        &format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > {}\necho 'run: run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' >&2\nsleep 1\n",
            args.display()
        ),
    );
    // Server und CLI-Kind laufen isoliert: eigener Konfigurationsordner (kein Router-Override
    // der Entwicklermaschine, Stufennamen der eingebetteten Politik), eigener Datenordner und
    // der Testhaken statt der Kontingentabfrage (kein Netz, kein Schreiben ins echte Ledger).
    let konfig = verzeichnis.path().join("konfig");
    let konfig_text = konfig.to_str().expect("Pfad");
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", bin.to_str().expect("Pfad")),
            ("KALNOR_CONFIG", konfig_text),
            ("KALNOR_CHAIN_TEST_QUOTA", "{}"),
        ],
    );
    let cookie = anmelden(&server);
    // Gueltig, auch ohne `route` (Standard auto); `max_tier` als Name oder Nummer.
    for (stufe, erwartet) in [
        (serde_json::json!("standard"), "standard"),
        (serde_json::json!(2), "2"),
    ] {
        let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
        body.as_object_mut().unwrap().remove("route");
        body["max_tier"] = stufe;
        body["allow_escalation"] = serde_json::json!(["claude-fable-5-1", "codex:gpt-6.1-sol"]);
        body["budget_equiv_usd"] = "2.5".into();
        let antwort = post_json(&server, &cookie, "/api/chains", body);
        assert_eq!(antwort.status().as_u16(), 202, "{erwartet}");
        let zeilen = argumente_zeilen(&args);
        assert!(zeilen_enthalten_paar(&zeilen, "--route", "auto"));
        assert!(zeilen_enthalten_paar(&zeilen, "--max-tier", erwartet));
        assert!(zeilen_enthalten_paar(
            &zeilen,
            "--allow-escalation",
            "claude-fable-5-1,codex:gpt-6.1-sol"
        ));
        assert!(zeilen_enthalten_paar(&zeilen, "--budget-equiv-usd", "2.5"));
        std::thread::sleep(std::time::Duration::from_millis(1200));
    }
    // Leere Angaben gelten als nicht gesetzt: der Befehl bleibt ohne die Flags.
    let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
    body.as_object_mut().unwrap().remove("route");
    body["max_tier"] = "".into();
    body["allow_escalation"] = serde_json::json!([]);
    body["budget_equiv_usd"] = serde_json::Value::Null;
    assert_eq!(
        post_json(&server, &cookie, "/api/chains", body)
            .status()
            .as_u16(),
        202
    );
    let zeilen = argumente_zeilen(&args);
    for flag in ["--max-tier", "--allow-escalation", "--budget-equiv-usd"] {
        assert!(!zeilen.iter().any(|z| z == flag), "{flag}");
    }
    std::thread::sleep(std::time::Duration::from_millis(1200));
    // Mit fixed sind die Flags ein Bedienfehler (400), wie in der CLI.
    for (feld, wert) in [
        ("max_tier", serde_json::json!("light")),
        ("allow_escalation", serde_json::json!(["claude-fable-5-1"])),
        ("budget_equiv_usd", serde_json::json!("1")),
    ] {
        let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
        body[feld] = wert;
        let antwort = post_json(&server, &cookie, "/api/chains", body);
        assert_eq!(antwort.status().as_u16(), 400, "{feld}");
        let text = json_antwort(antwort)["error"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        assert!(
            text.starts_with(&format!("Invalid input: {feld}: "))
                && text.contains("only valid with --route auto"),
            "{text}"
        );
    }
    // Ungueltige Werte: dieselbe Meldung wie die CLI (hinter dem Praefix), 400 vs. Exit 2.
    let cli_meldung = |flags: &[&str]| -> String {
        let aus = gemeinsam::kalnor_befehl()
            .env("KALNOR_DATA", &daten)
            .env("HOME", &home)
            .env("KALNOR_CONFIG", &konfig)
            .env("KALNOR_CHAIN_TEST_QUOTA", "{}")
            .args(["chain", "run", "--cwd"])
            .arg(&cwd)
            .args(flags)
            .args(["--", "A"])
            .output()
            .expect("kalnor");
        assert_eq!(aus.status.code(), Some(2), "{flags:?}");
        String::from_utf8_lossy(&aus.stderr)
            .trim()
            .trim_start_matches("chain run: ")
            .to_owned()
    };
    for (feld, wert, flags) in [
        (
            "max_tier",
            serde_json::json!("gibts-nicht"),
            vec!["--max-tier", "gibts-nicht"],
        ),
        ("max_tier", serde_json::json!(9), vec!["--max-tier", "9"]),
        (
            "allow_escalation",
            serde_json::json!(["gibts-nicht"]),
            vec!["--allow-escalation", "gibts-nicht"],
        ),
        (
            "allow_escalation",
            serde_json::json!(["claude-opus-5-5@high"]),
            vec!["--allow-escalation", "claude-opus-5-5@high"],
        ),
        (
            "allow_escalation",
            serde_json::json!(["claude:gpt-6.1-sol"]),
            vec!["--allow-escalation", "claude:gpt-6.1-sol"],
        ),
        (
            "budget_equiv_usd",
            serde_json::json!("abc"),
            vec!["--budget-equiv-usd", "abc"],
        ),
    ] {
        let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
        body["route"] = "auto".into();
        body[feld] = wert;
        let antwort = post_json(&server, &cookie, "/api/chains", body);
        assert_eq!(antwort.status().as_u16(), 400, "{feld}");
        let web = json_antwort(antwort)["error"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let cli = cli_meldung(&flags);
        // CLI: `--flag: Text`; Web: `Invalid input: feld: Text`.
        let text_cli = cli.split_once(": ").map_or(cli.as_str(), |(_, t)| t);
        assert!(
            web.starts_with(&format!("Invalid input: {feld}: ")) && web.ends_with(text_cli),
            "{feld}: web {web:?} cli {cli:?}"
        );
    }
    // Falsche Typen sind ein ungueltiger Body.
    for (feld, wert) in [
        ("max_tier", serde_json::json!(true)),
        ("max_tier", serde_json::json!(-1)),
        ("allow_escalation", serde_json::json!("claude-fable-5-1")),
        ("budget_equiv_usd", serde_json::json!(true)),
    ] {
        let mut body = kette_body(&cwd, "Lege src/neu.rs an.");
        body["route"] = "auto".into();
        body[feld] = wert;
        let antwort = post_json(&server, &cookie, "/api/chains", body);
        assert_eq!(antwort.status().as_u16(), 400, "{feld}");
    }
    server.stoppen();
}

#[test]
fn ketten_start_uebersetzt_exit_codes_des_kindes_in_antworten() {
    for (code, status, grund, enthaelt) in [
        (5, 409, "chain_reserved", ""),
        (2, 400, "", "Invalid input"),
        (1, 500, "", "Start failed"),
    ] {
        let (verzeichnis, daten, cwd, home) = neues_umfeld();
        let bin = fake_start(
            verzeichnis.path(),
            &format!(
                "#!/bin/sh\necho 'chain run: Der Arbeitsordner ist von der Kette X reserviert' >&2\nexit {code}\n"
            ),
        );
        let mut server = server_starten(
            &daten,
            &home,
            &[
                ("KALNOR_WEB_TEST_START_BIN", bin.to_str().expect("Pfad")),
                ("DEEPSEEK_API_KEY", "testschluessel"),
            ],
        );
        let cookie = anmelden(&server);
        let antwort = post_json(
            &server,
            &cookie,
            "/api/chains",
            kette_body(&cwd, "Lege src/neu.rs an."),
        );
        assert_eq!(antwort.status().as_u16(), status, "Exit {code}");
        let wert = json_antwort(antwort);
        if !grund.is_empty() {
            assert_eq!(wert["reason"], grund);
        }
        assert!(
            wert["error"].as_str().unwrap_or("").contains(enthaelt),
            "{wert}"
        );
        server.stoppen();
    }
}

/// `folder_reserved` meldet nur einen Rest. Zwischen `run_finished` und der Freigabe haelt
/// der noch lebende Supervisor die Reservierung (Pause `finish.after`); die Antwort meldet
/// dort schon den Endzustand, aber keinen Rest, dafuer `folder_release_pending`. Stirbt der
/// Supervisor an dieser Stelle, bleibt die Reservierung stehen, und erst dann meldet die
/// Antwort `true` (und keine ausstehende Freigabe mehr).
#[test]
fn kette_meldet_reservierung_erst_nach_totem_supervisor_als_rest() {
    if !ketten_umgebung_ok() {
        return;
    }
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    let _laeufe = LaeufeWache::neu(&daten);
    fs::create_dir_all(cwd.join("src")).expect("src");
    fs::write(cwd.join("README.md"), "readme\n").expect("README");
    let pause = verzeichnis.path().join("pause");
    fs::create_dir_all(&pause).expect("Pausenordner");
    let anbieter = fake_anbieter(&kette_skript(0), &verzeichnis.path().join("fake"));
    let mut server = ketten_server_mit(
        &daten,
        &home,
        &anbieter,
        &[
            ("KALNOR_CHAIN_TEST_PAUSE", "finish.after"),
            ("KALNOR_CHAIN_TEST_PAUSE_DIR", pause.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/chains",
        kette_body(&cwd, "Lege src/neu.rs an."),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let id = json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    let ende = Instant::now() + Duration::from_secs(120);
    while !pause.join("finish.after.reached").exists() {
        assert!(
            Instant::now() < ende,
            "Kette {id} erreichte finish.after nicht"
        );
        thread::sleep(Duration::from_millis(50));
    }
    let pfad = format!("/api/chains/{id}");
    let status = json_antwort(get_cookie(&server, &cookie, &pfad));
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["folder_reserved"], false, "{status}");
    // Die Antwort meldet den Zwischenzustand ausdruecklich; die Oberflaeche fragt deshalb weiter.
    assert_eq!(status["folder_release_pending"], true, "{status}");

    let owner =
        fs::read_to_string(daten.join("chains").join(&id).join("owner")).expect("Owner-Datei");
    let pid: i32 = owner
        .lines()
        .nth(1)
        .and_then(|zeile| zeile.split_whitespace().next())
        .and_then(|pid| pid.parse().ok())
        .expect("Supervisor-PID");
    kill_process(Pid::from_raw(pid).expect("PID"), Signal::KILL).expect("SIGKILL");
    warte_auf_kind_ende(&daten, &id);
    let status = json_antwort(get_cookie(&server, &cookie, &pfad));
    assert_eq!(status["folder_reserved"], true, "{status}");
    assert_eq!(status["folder_release_pending"], false, "{status}");
    server.stoppen();
}

#[test]
fn kette_laeuft_ueber_die_arbeitsflaeche_bis_zur_bereitschaft() {
    if !ketten_umgebung_ok() {
        return;
    }
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::create_dir_all(cwd.join("src")).expect("src");
    fs::write(cwd.join("README.md"), "readme\n").expect("README");
    let anbieter = fake_anbieter(&kette_skript(0), &verzeichnis.path().join("fake"));
    let mut server = ketten_server(&daten, &home, &anbieter);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/chains",
        kette_body(&cwd, "Lege src/neu.rs an."),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let id = json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    let status = warte_auf_kette(&server, &cookie, &id);
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["verdict"], "pass");
    assert_eq!(status["steps"].as_array().expect("Schritte").len(), 4);
    assert_eq!(status["plan"]["document"]["tickets"][0]["id"], "T1");
    assert_eq!(
        status["reviews"][0]["criteria"][0]["criterion"],
        "src/neu.rs existiert"
    );
    assert_eq!(status["checks"][0]["green"], true);
    assert_eq!(status["checks"][0]["index"], 1);
    assert_eq!(status["checks"][0]["output_available"], true);
    assert_eq!(status["cancel_requested"], false);
    assert_eq!(status["folder_reserved"], false);
    assert!(
        status["cwd_display"]
            .as_str()
            .unwrap_or("")
            .starts_with('~')
    );
    // Kosten: DeepSeek ist ein API-Lauf, kein Abo.
    assert_eq!(status["steps"][0]["cost"]["billing"], "api");
    assert!(status["cost"]["known_micro_usd"].as_u64().is_some());
    // Pruefausgabe als Ergebnisdatei.
    let ausgabe = get_cookie(
        &server,
        &cookie,
        &format!("/api/chains/{id}/checks/1/1/output"),
    );
    assert_eq!(ausgabe.status().as_u16(), 200);
    assert!(antwort_kopf(&ausgabe, "content-type").starts_with("text/plain"));
    assert!(antwort_kopf(&ausgabe, "content-disposition").starts_with("attachment"));
    let nein = get_cookie(
        &server,
        &cookie,
        &format!("/api/chains/{id}/checks/9/9/output"),
    );
    assert_eq!(nein.status().as_u16(), 404);
    // Liste.
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/chains"));
    assert_eq!(liste["chains"][0]["run_id"], id.as_str());
    assert_eq!(liste["chains"][0]["verdict"], "pass");
    // Laufliste: Kette erkennbar, Schrittlaeufe tragen chain_id und sind keine Folgeauftraege.
    let laeufe = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let laeufe = laeufe.as_array().expect("Laeufe");
    let kette = laeufe
        .iter()
        .find(|l| l["run_id"] == id.as_str())
        .expect("Kette in der Laufliste");
    assert_eq!(kette["backend"], "chain");
    assert!(kette["chain_id"].is_null());
    let schritte: Vec<&Value> = laeufe
        .iter()
        .filter(|l| l["chain_id"] == id.as_str())
        .collect();
    assert_eq!(schritte.len(), 3, "Plan, Umsetzen, Review");
    for s in &schritte {
        assert!(s["predecessor"].is_null(), "Schrittlauf ohne predecessor");
    }
    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{id}")));
    assert_eq!(detail["conversation"], serde_json::json!([id]));
    // Aenderungen ueber die Ketten-run_id; Uebernehmen legt die Datei im echten Ordner an.
    assert!(!cwd.join("src/neu.rs").exists());
    let aend = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{id}/changes"),
    ));
    assert!(aend["working_copy"].as_bool().unwrap_or(false), "{aend}");
    // Abbruch einer beendeten Kette ist unschaedlich.
    let ab = post_json(
        &server,
        &cookie,
        &format!("/api/chains/{id}/cancel"),
        serde_json::json!({}),
    );
    assert_eq!(ab.status().as_u16(), 200);
    // Zweite Kette im selben Ordner startet wieder (Reservierung frei).
    server.stoppen();
}

/// `kalnor ... --json` gegen denselben Datenordner wie der Server (nur lesende Befehle).
fn cli_json(daten: &Path, home: &Path, argumente: &[&str]) -> Value {
    let aus = gemeinsam::kalnor_befehl()
        .args(argumente)
        .env("KALNOR_DATA", daten)
        .env("HOME", home)
        .env(
            "KALNOR_CONFIG",
            std::path::Path::new(home).join(".config/kalnor"),
        )
        .output()
        .expect("kalnor starten");
    assert!(
        aus.status.success(),
        "{argumente:?}: {}",
        String::from_utf8_lossy(&aus.stderr)
    );
    serde_json::from_slice(&aus.stdout).expect("CLI-JSON")
}

fn kette_starten(server: &Server, cookie: &str, cwd: &Path) -> String {
    let antwort = post_json(
        server,
        cookie,
        "/api/chains",
        kette_body(cwd, "Lege src/neu.rs an."),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned()
}

#[test]
fn kettenbericht_und_uebernahme_im_web_gleichen_der_cli() {
    if !ketten_umgebung_ok() {
        return;
    }
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    let cwd2 = home.join("cwd2");
    for ordner in [&cwd, &cwd2] {
        fs::create_dir_all(ordner.join("src")).expect("src");
        fs::write(ordner.join("README.md"), "readme\n").expect("README");
    }
    let skript: Vec<Value> = [kette_skript(0), kette_skript(0)].concat();
    let anbieter = fake_anbieter(&skript, &verzeichnis.path().join("fake"));
    let mut server = ketten_server(&daten, &home, &anbieter);
    let cookie = anmelden(&server);
    let uebernommen = kette_starten(&server, &cookie, &cwd);
    let status = warte_auf_kette(&server, &cookie, &uebernommen);
    assert_eq!(status["verdict"], "pass", "{status}");
    assert_eq!(status["disposition"], "open");
    let verworfen = kette_starten(&server, &cookie, &cwd2);
    let status = warte_auf_kette(&server, &cookie, &verworfen);
    assert_eq!(status["verdict"], "pass", "{status}");
    assert_eq!(status["disposition"], "open");

    // Uebernehmen (Kette 1) und Verwerfen (Kette 2) ueber die Ketten-run_id.
    let aend = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{uebernommen}/changes"),
    ));
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{uebernommen}/changes/apply"),
        serde_json::json!({"state_hash": aend["state_hash"]}),
    );
    assert_eq!(antwort.status().as_u16(), 200);
    let antwort = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{verworfen}/changes/discard"),
        serde_json::json!({}),
    );
    assert_eq!(antwort.status().as_u16(), 200);

    // Der Web-Status traegt dieselbe Disposition wie `chain status --json`.
    for (id, erwartet) in [(&uebernommen, "applied"), (&verworfen, "discarded")] {
        let web = kette_status(&server, &cookie, id);
        assert_eq!(web["disposition"], erwartet, "{web}");
        let cli = cli_json(&daten, &home, &["chain", "status", id, "--json"]);
        assert_eq!(cli["disposition"], erwartet);
    }
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/chains"));
    for (id, erwartet) in [(&uebernommen, "applied"), (&verworfen, "discarded")] {
        let zeile = liste["chains"]
            .as_array()
            .expect("Ketten")
            .iter()
            .find(|z| z["run_id"] == id.as_str())
            .expect("Zeile");
        assert_eq!(zeile["disposition"], erwartet);
        assert_eq!(zeile["verdict"], "pass");
    }

    // Bericht einer Kette: gleiches JSON wie `chain report RUN --json`.
    for id in [&uebernommen, &verworfen] {
        let antwort = get_cookie(&server, &cookie, &format!("/api/chains/{id}/report"));
        assert_eq!(antwort.status().as_u16(), 200);
        assert_eq!(antwort_kopf(&antwort, "x-content-type-options"), "nosniff");
        assert_eq!(antwort_kopf(&antwort, "cache-control"), "no-store");
        let web = json_antwort(antwort);
        let cli = cli_json(&daten, &home, &["chain", "report", id, "--json"]);
        assert_eq!(web, cli, "Bericht von {id}");
        let kette = &web["chains"][0];
        assert_eq!(kette["run_id"], id.as_str());
        assert!(web["by"].is_null());
        assert_eq!(
            kette["disposition"],
            if id == &uebernommen {
                "applied"
            } else {
                "discarded"
            }
        );
        let schritte = kette["steps"].as_array().expect("Schritte");
        assert_eq!(schritte.len(), 4);
        let plan = schritte.iter().find(|s| s["step"] == "plan").expect("plan");
        assert_eq!(plan["requests_kind"], "request");
        assert!(plan["requests"].as_u64().is_some_and(|n| n > 0));
        assert_eq!(plan["cost_basis"], "computed");
        // Host-Schritt: keine Modellwerte, nie 0 statt unbekannt.
        let check = schritte
            .iter()
            .find(|s| s["step"] == "check")
            .expect("check");
        assert!(check["requests"].is_null());
        assert!(check["cost_micro_usd"].is_null());
        // Datenschutz: der Auftrag steht hoechstens gekuerzt im Bericht.
        assert!(kette["task"].as_str().expect("Auftrag").len() <= 103);
    }
    // by=role fuer eine Kette.
    let web = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/chains/{uebernommen}/report?by=role"),
    ));
    let cli = cli_json(
        &daten,
        &home,
        &["chain", "report", &uebernommen, "--json", "--by", "role"],
    );
    assert_eq!(web, cli);
    assert_eq!(web["by"], "role");

    // Aggregat ohne RUN: gleiche Voreinstellungen und Filter wie die CLI.
    let faelle: [(&str, Vec<&str>); 6] = [
        ("", vec![]),
        ("?by=role", vec!["--by", "role"]),
        ("?by=model", vec!["--by", "model"]),
        ("?by=verdict", vec!["--by", "verdict"]),
        ("?last=1&by=role", vec!["--last", "1", "--by", "role"]),
        (
            "?since=2020-01-01&by=model",
            vec!["--since", "2020-01-01", "--by", "model"],
        ),
    ];
    for (query, args) in faelle {
        let web = json_antwort(get_cookie(
            &server,
            &cookie,
            &format!("/api/chains/report{query}"),
        ));
        let mut cli_args = vec!["chain", "report", "--json"];
        cli_args.extend(args);
        let cli = cli_json(&daten, &home, &cli_args);
        assert_eq!(web, cli, "Aggregat {query}");
    }
    let alle = json_antwort(get_cookie(&server, &cookie, "/api/chains/report?by=role"));
    assert_eq!(alle["chains"].as_array().expect("Ketten").len(), 2);
    assert_eq!(alle["totals"]["n_chains"], 2);
    let rollen: Vec<&str> = alle["groups"]
        .as_array()
        .expect("Gruppen")
        .iter()
        .filter_map(|g| g["key"].as_str())
        .collect();
    for rolle in ["plan", "implement", "check", "review"] {
        assert!(rollen.contains(&rolle), "{rolle} fehlt: {rollen:?}");
    }
    let zukunft = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/chains/report?since=2999-01-01",
    ));
    assert_eq!(zukunft["chains"], serde_json::json!([]));
    assert_eq!(zukunft["totals"]["n_chains"], 0);
    server.stoppen();
}

#[test]
fn kettenbericht_im_web_schuetzt_und_validiert_wie_die_ketten_endpunkte() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    // Ein Lauf, der keine Kette ist, im Ledger.
    let einzel = RunId::parse("run_00000000000000000000000000000031").expect("RunId");
    let speicher = ledger_direkt(&daten);
    task_submitted_anhaengen(&speicher, &einzel, "Kein Kettenlauf", None);
    drop(speicher);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let unbekannt = "run_00000000000000000000000000000099";

    // 401 ohne Anmeldung, auch fuer die statische Route.
    for pfad in [
        format!("/api/chains/{unbekannt}/report"),
        "/api/chains/report".to_owned(),
        "/api/chains/report?by=role".to_owned(),
    ] {
        let antwort = get(&server, &pfad);
        assert_eq!(antwort.status().as_u16(), 401, "{pfad}");
    }

    // `report` wird nie als Lauf-ID gelesen: 200 mit leerem Aggregat.
    let leer = get_cookie(&server, &cookie, "/api/chains/report");
    assert_eq!(leer.status().as_u16(), 200);
    assert_eq!(antwort_kopf(&leer, "x-content-type-options"), "nosniff");
    let leer = json_antwort(leer);
    assert_eq!(leer["chains"], serde_json::json!([]));
    assert_eq!(leer["totals"]["n_chains"], 0);

    // 404: unbekannter Lauf und Lauf ohne Kette; keine Pfade, keine Rohtexte.
    for id in [unbekannt, einzel.as_str()] {
        let antwort = get_cookie(&server, &cookie, &format!("/api/chains/{id}/report"));
        assert_eq!(antwort.status().as_u16(), 404, "{id}");
        assert_eq!(antwort_kopf(&antwort, "x-content-type-options"), "nosniff");
        assert_eq!(antwort_kopf(&antwort, "cache-control"), "no-store");
        assert_eq!(json_antwort(antwort)["error"], "Unknown chain");
    }

    // 400: ungueltige Lauf-ID und ungueltige Parameter.
    let schlecht = [
        "/api/chains/keinlauf/report".to_owned(),
        format!("/api/chains/{unbekannt}/report?by=farbe"),
        format!("/api/chains/{unbekannt}/report?last=3"),
        format!("/api/chains/{unbekannt}/report?since=2020-01-01"),
        "/api/chains/report?since=gestern".to_owned(),
        "/api/chains/report?since=".to_owned(),
        "/api/chains/report?last=abc".to_owned(),
        "/api/chains/report?last=-1".to_owned(),
        "/api/chains/report?last=101".to_owned(),
        "/api/chains/report?by=farbe".to_owned(),
        "/api/chains/report?by=".to_owned(),
        "/api/chains/report?cwd=/etc".to_owned(),
        "/api/chains/report?class=external".to_owned(),
    ];
    for pfad in &schlecht {
        let antwort = get_cookie(&server, &cookie, pfad);
        assert_eq!(antwort.status().as_u16(), 400, "{pfad}");
        assert_eq!(antwort_kopf(&antwort, "x-content-type-options"), "nosniff");
        let text = json_antwort(antwort)["error"]
            .as_str()
            .expect("Meldung")
            .to_owned();
        assert!(text.starts_with("Invalid input: "), "{pfad}: {text}");
        for roh in ["gestern", "farbe", "abc", "/etc", "external"] {
            assert!(
                !text.contains(roh),
                "{pfad}: Rohtext in der Meldung: {text}"
            );
        }
        assert!(!text.contains(cwd.to_str().expect("Pfad")), "{text}");
    }
    // Obergrenze und Voreinstellung: last=100 ist erlaubt.
    let ok = get_cookie(
        &server,
        &cookie,
        "/api/chains/report?last=100&since=2020-01-01T00:00:00Z",
    );
    assert_eq!(ok.status().as_u16(), 200);
    server.stoppen();
}

#[test]
fn laufende_kette_laesst_sich_abbrechen_und_sperrt_den_ordner_bis_dahin() {
    if !ketten_umgebung_ok() {
        return;
    }
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::create_dir_all(cwd.join("src")).expect("src");
    // Der Planer antwortet erst nach 60 s: genug Zeit zum Abbrechen.
    let anbieter = fake_anbieter(&kette_skript(60_000), &verzeichnis.path().join("fake"));
    let mut server = ketten_server(&daten, &home, &anbieter);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/chains",
        kette_body(&cwd, "Lege src/neu.rs an."),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let id = json_antwort(antwort)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    // Warten, bis der Planer laeuft.
    let ende = Instant::now() + FRIST;
    loop {
        let s = kette_status(&server, &cookie, &id);
        if s["steps"]
            .as_array()
            .is_some_and(|l| !l.is_empty() && l[0]["state"] == "running")
        {
            break;
        }
        assert!(Instant::now() < ende, "Planer startete nicht: {s}");
        thread::sleep(Duration::from_millis(100));
    }
    // Zweite Kette auf demselben Ordner: 409 chain_reserved.
    let zweite = post_json(
        &server,
        &cookie,
        "/api/chains",
        kette_body(&cwd, "Noch ein Auftrag."),
    );
    assert_eq!(zweite.status().as_u16(), 409);
    assert_eq!(json_antwort(zweite)["reason"], "chain_reserved");
    // Abbrechen.
    let ab = post_json(
        &server,
        &cookie,
        &format!("/api/chains/{id}/cancel"),
        serde_json::json!({}),
    );
    assert_eq!(ab.status().as_u16(), 200, "Abbruch");
    let status = warte_auf_kette(&server, &cookie, &id);
    assert!(
        ["cancelled", "failed"].contains(&status["state"].as_str().unwrap_or("")),
        "{status}"
    );
    assert!(status["verdict"].is_null());
    assert_eq!(status["folder_reserved"], false);
    server.stoppen();
}

#[test]
fn ketten_oberflaeche_und_paritaet_mit_funktionen_md() {
    use clap::CommandFactory;
    let vertrag = include_str!("../../../../docs/funktionen.md");
    let web_doku = include_str!("../../../../docs/web.md");
    let router = include_str!("../../src/web/ketten.rs");
    let js = include_str!("../../src/web/app.js");
    let html = include_str!("../../src/web/index.html");
    for (kennung, cli, route) in [
        ("chain.run", "kalnor chain run", "POST /api/chains"),
        (
            "chain.status",
            "kalnor chain status",
            "GET /api/chains/{run}",
        ),
        (
            "chain.cancel",
            "kalnor chain cancel",
            "POST /api/chains/{run}/cancel",
        ),
        (
            "chain.report",
            "kalnor chain report",
            "GET /api/chains/{run}/report",
        ),
        ("chain.route", "kalnor chain route", "GET /api/chains/route"),
    ] {
        let zeile = vertrag
            .lines()
            .find(|z| z.contains(&format!("`{kennung}`")))
            .unwrap_or_else(|| panic!("{kennung} fehlt in funktionen.md"));
        assert!(zeile.contains(cli), "CLI fehlt: {kennung}");
        assert!(zeile.contains(route), "Web fehlt: {kennung}");
        assert!(
            !zeile.contains("R21c"),
            "{kennung} noch als geplant markiert"
        );
    }
    let cli = kalnor::cli::Cli::command();
    let kette = cli.find_subcommand("chain").expect("chain");
    for name in ["run", "status", "cancel", "report", "route"] {
        assert!(kette.find_subcommand(name).is_some(), "chain {name} fehlt");
    }
    for pfad in [
        "/api/chains",
        "/api/chains/defaults",
        "/api/chains/{id}",
        "/api/chains/{id}/cancel",
        "/api/chains/{id}/report",
        "/api/chains/report",
        "/api/chains/route",
        "/api/chains/{id}/checks/{runde}/{index}/output",
    ] {
        assert!(
            router.contains(&format!("\"{pfad}\"")),
            "Router kennt {pfad} nicht"
        );
    }
    for stueck in [
        "/api/chains",
        "/api/chains/defaults",
        "/api/chains/route",
        "/checks/",
        "Ready to apply",
        "Ready (unverified)",
        "Issues open",
        "API-Gegenwert",
        "chain_reserved",
    ] {
        assert!(js.contains(stueck), "App nutzt {stueck} nicht");
    }
    for id in [
        "neu-modus",
        "neu-kette",
        "nk-rollen",
        "nk-checks",
        "nk-repair",
        "nk-budget",
        "nk-zugriff",
        "k-ansicht",
        "k-urteil",
        "k-leiste",
        "k-schritte",
        "k-auswertung",
        "k-auswertung-koerper",
        "nk-router",
        "nk-router-laden",
        "nk-router-meldung",
        "nk-router-koerper",
        "verbrauch-quelle",
        "verbrauch-ketten",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "index.html ohne {id}"
        );
    }
    assert!(web_doku.contains("POST /api/chains"));
    assert!(web_doku.contains("GET /api/chains/{run}"));
    assert!(web_doku.contains("POST /api/chains/{run}/cancel"));
    assert!(web_doku.contains("GET /api/chains/{run}/report"));
    assert!(web_doku.contains("GET /api/chains/report"));
    assert!(web_doku.contains("GET /api/chains/route"));
    assert!(
        !vertrag
            .lines()
            .any(|z| z.contains("`chain.report`") && z.contains("Web folgt")),
        "chain.report noch als geplant markiert"
    );
}

#[test]
fn router_vorschau_ist_nur_lesend_setzt_texte_nur_als_text_und_kennt_alle_filtercodes() {
    let js = include_str!("../../src/web/app.js");
    let code = js
        .split("/* ---------- R23 P3: Router-Vorschau")
        .nth(1)
        .and_then(|t| t.split("/* ---------- R23: Verbrauch, Quelle").next())
        .expect("Code der Router-Vorschau");
    // Nur eine lesende Anfrage an die Route, mit Ordner und Klasse des Dialogs und (im
    // Router-Modus) den Angaben des Dialogs: dieselben Namen wie die Flags von `chain route`.
    assert!(code.contains("/api/chains/route?"));
    assert!(code.contains("class=") && code.contains("cwd="));
    for parameter in [
        "_effort=",
        "access=",
        "max_tier=",
        "allow_escalation=",
        "budget_usd=",
        "budget_equiv_usd=",
    ] {
        assert!(
            code.contains(parameter),
            "Parameter {parameter} fehlt in der Vorschau"
        );
    }
    assert!(!code.contains("post(") && !code.contains("method:"));
    // Texte aus der Antwort (IDs aus der Politik) nur ueber textContent.
    assert!(code.contains("textContent"));
    for verboten in [
        "innerHTML",
        "insertAdjacentHTML",
        "outerHTML",
        "setAttribute",
        "document.write",
        "style=",
    ] {
        assert!(
            !code.contains(verboten),
            "Router-Vorschau enthaelt {verboten}"
        );
    }
    // Jeder Filtercode und Blockgrund der Spec hat einen deutschen Text (Gegenstueck:
    // `router_kontext::tests::jeder_filtercode_der_spec_hat_einen_deutschen_text`).
    for code_name in [
        "not_target_tier",
        "not_previous",
        "needs_allow_escalation",
        "not_auto",
        "above_max_tier",
        "class_not_allowed",
        "codex_exec",
        "effort_unsupported",
        "same_backend_as_builder",
        "below_builder_tier",
        "pinned_reviewer_conflict",
        "no_price",
        "quota_exhausted",
        "quota_empty",
        "quota_low",
        "no_reviewer",
        "over_budget_usd",
        "over_budget_equiv",
        "no_reviewer_in_budget",
        "no_candidate",
        "top_tier",
        "unknown_cost_usd",
        "unknown_cost_equiv",
        "previous_not_in_ladder",
    ] {
        assert!(
            code.contains(&format!("{code_name}: \""))
                || code.contains(&format!("{code_name}: tr(\"")),
            "Text fuer {code_name} fehlt in der Router-Vorschau"
        );
    }
    // Der Knopf ist der einzige Ausloeser: kein Laden beim Oeffnen oder bei jeder Eingabe.
    assert!(js.contains("$(\"nk-router-laden\").addEventListener(\"click\", routerVorschauLaden)"));
    assert_eq!(
        js.matches("routerVorschauLaden(").count(),
        1,
        "nur die Definition, kein weiterer Aufruf"
    );
    let html = include_str!("../../src/web/index.html");
    assert!(html.contains("Router preview") && html.contains("Load preview"));
    assert!(html.contains("The preview starts nothing and does not change the run"));
}

/// R23 P5: Der Dialog „Neuer Lauf“ kennt die Wahl „Rollen: Router / Fest“ samt Obergrenze,
/// Freigaben und Gegenwert-Budget und schickt sie mit `route`, `max_tier`, `allow_escalation` und
/// `budget_equiv_usd` an `POST /api/chains`; die Schrittleiste kennzeichnet eskalierte Schritte.
/// Alle Texte aus Status und Antworten gehen nur ueber textContent.
#[test]
fn dialog_kennt_router_wahl_und_schrittleiste_zeigt_eskaliert_nur_als_text() {
    let html = include_str!("../../src/web/index.html");
    for id in [
        "nk-route",
        "nk-route-info",
        "nk-router-grenzen",
        "nk-max-tier",
        "nk-allow",
        "nk-budget-equiv",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "{id} fehlt im Dialog"
        );
    }
    assert!(html.contains("data-route=\"auto\"") && html.contains("data-route=\"fixed\""));
    assert!(
        html.contains("data-fehler=\"max_tier\"") && html.contains("data-fehler=\"budget_equiv\"")
    );
    let js = include_str!("../../src/web/app.js");
    let senden = js
        .split("async function sendeNeuKette")
        .nth(1)
        .and_then(|t| t.split("/* ---------- Laufliste").next())
        .expect("sendeNeuKette");
    for stueck in [
        "route: K.route",
        "body.max_tier",
        "body.allow_escalation",
        "body.budget_equiv_usd",
    ] {
        assert!(senden.contains(stueck), "sendeNeuKette ohne {stueck}");
    }
    // Die Router-Angaben gehen nur im Router-Modus mit.
    assert!(senden.contains("if (auto) {"));
    // Fehler der Server-Pruefung stehen am Feld.
    for feld in ["max_tier", "allow_escalation", "budget_equiv_usd"] {
        assert!(
            js.contains(&format!("{feld}: ")),
            "Fehlerzuordnung fuer {feld}"
        );
    }
    // Die Schrittleiste: Kennzeichen „eskaliert“ mit Grund und Ausloeser, nur als Text.
    let eskalation = js
        .split("/* ---------- R23 P5: Eskalation in der Schrittleiste")
        .nth(1)
        .and_then(|t| t.split("/* ---------- Ende Eskalation ----------").next())
        .expect("Code der Eskalation");
    for stueck in [
        "eskaliert",
        "Eskaliert von",
        "Grund: ",
        "Trigger: ",
        "Quality gate failed",
        "Check failed",
    ] {
        assert!(eskalation.contains(stueck), "Eskalation ohne {stueck}");
    }
    let leiste = js
        .split("function renderKetteLeiste")
        .nth(1)
        .and_then(|t| t.split("function ketteSchrittKopf").next())
        .expect("renderKetteLeiste");
    assert!(leiste.contains("k-chip-marke") && leiste.contains("x.marke"));
    for verboten in [
        "innerHTML",
        "insertAdjacentHTML",
        "outerHTML",
        "setAttribute",
        "document.write",
        "style=",
    ] {
        assert!(
            !eskalation.contains(verboten)
                && !leiste.contains(verboten)
                && !senden.contains(verboten),
            "Eskalation, Leiste oder Senden enthaelt {verboten}"
        );
    }
    assert!(js.contains("ketteEskalationText(schritt.escalation)"));
    assert!(ALLE_CSS.contains(".k-chip-marke"));
}

/// Fuehrt den Originalcode der Router-Vorschau (app.js, `const RV` und `routerVorschauVeraltet`
/// bis `routerVorschauLaden`) in Node aus: Die Vorschau gilt nur fuer Ordner und Klasse, mit denen
/// sie geladen wurde. Dazu prueft er, dass jeder Weg, der den Ordner aendern kann, die Pruefung
/// aufruft: Auswahl (`ketteOrdnerGeaendert`) sowie Moduswechsel und Oeffnen (`ketteSetzeModus`,
/// ueber `ketteBeiOeffnen` auch von `oeffneNeu` mit „Zuletzt“-Vorgabe).
#[test]
fn router_vorschau_verschwindet_bei_jedem_ordner_und_klassenwechsel() {
    let js = include_str!("../../src/web/app.js");
    let rv = js
        .split("const RV = {")
        .nth(1)
        .and_then(|t| t.split('\n').next())
        .expect("RV");
    let logik = js
        .split("function routerVorschauVeraltet() {")
        .nth(1)
        .and_then(|t| t.split("/* ---------- R23: Verbrauch, Quelle").next())
        .expect("Logik der Router-Vorschau");
    let modus = js
        .split("function ketteSetzeModus")
        .nth(1)
        .and_then(|t| t.split("function ketteBeiOeffnen").next())
        .expect("ketteSetzeModus");
    assert!(modus.contains("routerVorschauPruefen()"));
    let ordner = js
        .split("function ketteOrdnerGeaendert")
        .nth(1)
        .and_then(|t| t.split("function ketteRollenAusDefaults").next())
        .expect("ketteOrdnerGeaendert");
    assert!(ordner.contains("routerVorschauPruefen()"));
    assert!(js.contains("function ketteBeiOeffnen() {\n  ketteSetzeModus(K.modus);"));
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test der Router-Vorschau uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let vorlage = include_str!("../js/router_vorschau_ordner.js");
    let (kopf, lauf) = vorlage.split_once("(async () => {").expect("Szenarien");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!("function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n{kopf}\nconst RV = {{{rv}\nfunction routerVorschauVeraltet() {{{logik}\n(async () => {{{lauf}"),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Fuehrt den Originalcode der Schrittleiste (app.js, „R23 P5: Eskalation in der Schrittleiste“ bis
/// `ketteUrteilInfo` und `renderKetteLeiste`) in Node aus: eskalierte Schritte tragen das Kennzeichen
/// „eskaliert“ mit Grund und Ausloeser, blockierte „Eskalation blockiert“; Texte nur als textContent.
#[test]
fn schrittleiste_zeigt_eskalierte_schritte_mit_grund_und_ausloeser() {
    let js = include_str!("../../src/web/app.js");
    let stufen = js
        .split("/* ---------- R23 P5: Eskalation in der Schrittleiste")
        .nth(1)
        .and_then(|t| t.split("function ketteUrteilInfo").next())
        .expect("Code der Stufen");
    let leiste = js
        .split("function renderKetteLeiste")
        .nth(1)
        .and_then(|t| t.split("function ketteSchrittKopf").next())
        .expect("renderKetteLeiste");
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test der Schrittleiste uebersprungen");
        return;
    }
    let vorlage = include_str!("../js/ketten_eskalation_leiste.js");
    let (kopf, lauf) = vorlage.split_once("(async () => {").expect("Szenarien");
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!(
            "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n{kopf}\n/* ---------- R23 P5: Eskalation in der Schrittleiste{stufen}\nfunction renderKetteLeiste{leiste}\n(async () => {{{lauf}"
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Fuehrt den Originalcode des Nachladens (app.js, `const KB` bis `function kbZahl`) in Node aus:
/// Kettenwechsel bei laufender Anfrage und gescheitertes Nachladen mit vorhandenen Daten.
#[test]
fn ketten_auswertung_laedt_bei_kettenwechsel_und_nach_fehler_richtig() {
    let js = include_str!("../../src/web/app.js");
    let code = js
        .split("const KB = {")
        .nth(1)
        .and_then(|t| t.split("/* Zahl oder, wenn der Wert fehlt").next())
        .expect("Ladecode der Auswertung");
    // Der Fehlerfall zeigt die alten Daten samt Hinweis und Retry.
    let render = js
        .split("function renderKetteBericht")
        .nth(1)
        .and_then(|t| t.split("/* ---------- R23: Verbrauch").next())
        .expect("renderKetteBericht");
    assert!(
        render.contains("Refresh failed") && render.contains("veraltet"),
        "Fehler bei vorhandenen Daten wird nicht angezeigt"
    );
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test der Auswertungslogik uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let skript = format!(
        "{}\nconst KB = {{{}",
        include_str!("../js/ketten_bericht_laden.js")
            .split("(async () => {")
            .next()
            .expect("Stubs"),
        code
    );
    let lauf = include_str!("../js/ketten_bericht_laden.js")
        .split("(async () => {")
        .nth(1)
        .expect("Szenarien");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(&datei, format!("{skript}\n(async () => {{{lauf}")).expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Fuehrt `ketteHoleStatus` aus app.js in Node aus: Meldet der Status einer beendeten Kette
/// `folder_release_pending`, fragt die Oberflaeche weiter, bis das Feld `false` ist, und zeigt
/// dann einen gebliebenen Rest (`folder_reserved`). Ohne das Nachfragen bliebe der Hinweis auf
/// `kalnor recover` bis zum Neuladen der Seite aus.
#[test]
fn ketten_oberflaeche_fragt_status_bis_zur_freigabe_weiter() {
    let js = include_str!("../../src/web/app.js");
    let code = js
        .split("async function ketteHoleStatus(gen) {")
        .nth(1)
        .and_then(|t| t.split("function ketteStufenZustand").next())
        .expect("ketteHoleStatus");
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test des Status-Nachfragens uebersprungen");
        return;
    }
    let skript = format!(
        r#"const assert = require("assert");
const TAKT_LAUFEND = 2000;
const laeuft = (z) => ["queued", "starting", "running", "waiting_input"].includes(z);
const D = {{ id: "K", gen: 1, runs: new Map([["K", {{ state: "succeeded" }}]]) }};
const K = {{ status: null, statusLaedt: false, statusNochmal: false }};
const antworten = [];
function api() {{ return Promise.resolve(antworten.shift()); }}
const gerendert = [];
function renderKette() {{ gerendert.push(K.status); }}
const timer = [];
const window = {{ setTimeout: (f, ms) => timer.push({{ f, ms }}) }};
function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}
async function ketteHoleStatus(gen) {{{code}
(async () => {{
  antworten.push({{ state: "succeeded", folder_reserved: false, folder_release_pending: true }});
  await ketteHoleStatus(1);
  assert.equal(timer.length, 1, "beendete Kette mit ausstehender Freigabe: weiter fragen");
  antworten.push({{ state: "succeeded", folder_reserved: true, folder_release_pending: false }});
  const naechster = timer.shift();
  assert.equal(naechster.ms, TAKT_LAUFEND);
  naechster.f();
  await new Promise((r) => setImmediate(r));
  assert.equal(K.status.folder_reserved, true, "Rest wird nach dem Ende des Supervisors gezeigt");
  assert.equal(timer.length, 0, "ohne ausstehende Freigabe kein weiteres Fragen");
  assert.equal(gerendert.length, 2);
}})().catch((f) => {{ console.error(f); process.exit(1); }});
"#
    );
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("status.js");
    fs::write(&datei, skript).expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenario schlaegt fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

#[test]
fn ketten_oberflaeche_wertet_disposition_aus_und_setzt_berichtsdaten_nur_als_text() {
    let js = include_str!("../../src/web/app.js");
    // Teil 1: Uebernahme-Zustand und kein Einstieg zum Uebernehmen danach.
    let urteil = js
        .split("function ketteUrteilInfo")
        .nth(1)
        .and_then(|t| t.split("function renderKetteUrteil").next())
        .expect("ketteUrteilInfo");
    for stueck in [
        "s.disposition",
        "\"applied\"",
        "\"discarded\"",
        "Übernommen",
        "Discarded",
    ] {
        assert!(urteil.contains(stueck), "ketteUrteilInfo ohne {stueck}");
    }
    let render = js
        .split("function renderKetteUrteil")
        .nth(1)
        .and_then(|t| t.split("function ketteDauerText").next())
        .expect("renderKetteUrteil");
    assert!(
        render.contains("!info.erledigt"),
        "Einstieg ohne Pruefung der Disposition"
    );
    // Teil 2: Bericht nur ueber die Route, nur als Text.
    let bericht = js
        .split("function ketteBerichtZuruecksetzen")
        .nth(1)
        .and_then(|t| t.split("function ketteAbbruchText").next())
        .expect("Berichtscode");
    let chain_usage_js = include_str!("../../src/web/app/chain_usage.js");
    assert!(bericht.contains("/api/chains/\" + encodeURIComponent(id) + \"/report"));
    assert!(chain_usage_js.contains("/api/chains/report?"));
    assert!(bericht.contains("textContent"));
    assert!(chain_usage_js.contains("textContent"));
    for verboten in [
        "innerHTML",
        "insertAdjacentHTML",
        "outerHTML",
        "setAttribute",
        "style=",
    ] {
        assert!(
            !bericht.contains(verboten),
            "Berichtscode enthaelt {verboten}"
        );
        assert!(
            !chain_usage_js.contains(verboten),
            "chain_usage.js enthaelt {verboten}"
        );
    }
    // Fehlende Werte nie als 0: unbekannt oder Strich.
    assert!(bericht.contains("\"unbekannt\"") && bericht.contains("\"–\""));
}

/// `GET /api/runs/{id}/live` (Paket R23): Anmeldung, Eingabepruefung, Offsets, `done`,
/// Begrenzung der Antwortgroesse und kein Folgen von Symlinks.
#[test]
fn live_route_prueft_anmeldung_ids_und_offsets_und_liest_begrenzt() {
    use kalnor_provider::live::{LiveDatei, pfad as live_pfad};
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let wache = LaeufeWache::neu(&daten);
    let mut server = server_starten(&daten, &home, &[]);
    let run = RunId::parse("run_44444444444444444444444444444444").expect("RunId");

    // Ohne Anmeldung 401.
    let antwort = get(&server, &format!("/api/runs/{}/live", run.as_str()));
    assert_eq!(antwort.status().as_u16(), 401);
    let cookie = anmelden(&server);

    // Ungueltige Lauf-IDs (auch Pfadtricks) und Offsets: 400 bzw. 404 der Route, nie ein
    // Dateizugriff ausserhalb des Live-Ordners.
    for id in [
        "run_xyz",
        "..",
        "run_44444444444444444444444444444444x",
        "%2e%2e%2f%2e%2e%2fetc",
    ] {
        let antwort = get_cookie(&server, &cookie, &format!("/api/runs/{id}/live"));
        let status = antwort.status().as_u16();
        assert!(status == 400 || status == 404, "{id}: {status}");
    }
    for offset in ["abc", "-1", "1.5", ""] {
        let antwort = get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{}/live?offset={offset}", run.as_str()),
        );
        assert_eq!(antwort.status().as_u16(), 400, "offset={offset:?}");
    }

    // Ohne Datei: leer und done.
    let leer = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/live", run.as_str()),
    ));
    assert_eq!(leer["done"], true);
    assert_eq!(leer["offset"], 0);
    assert_eq!(leer["events"].as_array().expect("events").len(), 0);

    // Mit Datei: Ereignisse, Offset, done false; Weiterlesen ab dem Offset liefert nichts.
    let mut live = LiveDatei::oeffnen(&daten, &run).expect("Live-Datei");
    live.start(0);
    live.text(0, "Hallo <b>fett</b> & Welt");
    live.ende(0, "fertig");
    let a = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/live", run.as_str()),
    ));
    assert_eq!(a["done"], false);
    let events = a["events"].as_array().expect("events");
    assert_eq!(events[0]["t"], "kopf");
    assert_eq!(events[2]["t"], "text");
    assert_eq!(events[2]["d"], "Hallo <b>fett</b> & Welt");
    assert_eq!(events[3]["grund"], "fertig");
    let offset = a["offset"].as_u64().expect("offset");
    let b = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/live?offset={offset}", run.as_str()),
    ));
    assert_eq!(b["events"].as_array().expect("events").len(), 0);
    assert_eq!(b["offset"], offset);

    // Grosse Datei: jede Antwort bleibt unter 64 KiB (plus Rahmen), insgesamt kommt alles an.
    let stueck = "x".repeat(4000);
    for _ in 0..60 {
        live.text(0, &stueck);
    }
    live.ende(0, "fertig");
    drop(live);
    let mut gelesen = 0_usize;
    let mut offset = offset;
    for _ in 0..20 {
        let roh = koerper(get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{}/live?offset={offset}", run.as_str()),
        ));
        assert!(roh.len() < 100 * 1024, "{} Bytes", roh.len());
        let wert: Value = serde_json::from_str(&roh).expect("JSON");
        let liste = wert["events"].as_array().expect("events");
        if liste.is_empty() {
            break;
        }
        for e in liste {
            if e["t"] == "text" {
                gelesen += e["d"].as_str().expect("d").len();
            }
        }
        offset = wert["offset"].as_u64().expect("offset");
    }
    assert_eq!(gelesen, 60 * 4000);

    // Ein Symlink statt der Datei wird nicht gelesen.
    let andere = RunId::parse("run_55555555555555555555555555555555").expect("RunId");
    let ziel = daten.join("ziel.txt");
    fs::write(&ziel, "{\"t\":\"gekappt\"}\n").expect("ziel");
    std::os::unix::fs::symlink(&ziel, live_pfad(&daten, &andere)).expect("symlink");
    let s = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/live", andere.as_str()),
    ));
    assert_eq!(s["done"], true);
    assert_eq!(s["events"].as_array().expect("events").len(), 0);
    server.stoppen();
    drop(wache);
}

/// Fuehrt den Originalcode des Live-Texts (app.js, `/* ---------- Live-Text (R23)` bis
/// `function verarbeiteLauf`) in Node aus: Nachfuehrregel (ein `assistant_text` des Ledgers
/// ersetzt das zugehoerige Segment der Reihe nach), abgebrochene Segmente bleiben
/// "unvollstaendig", und aller Text kommt nur ueber `textContent` in den Baum.
#[test]
fn live_text_oberflaeche_folgt_der_nachfuehrregel_und_setzt_nur_textcontent() {
    let js = include_str!("../../src/web/app.js");
    let code = js
        .split("/* ---------- Live-Text (R23)")
        .nth(1)
        .and_then(|t| t.split("function verarbeiteLauf").next())
        .expect("Live-Code");
    assert!(!code.contains("innerHTML") && !code.contains("insertAdjacentHTML"));
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test des Live-Texts uebersprungen");
        return;
    }
    let skript = format!(
        r#"const assert = require("assert");
const TAKT_LAUFEND = 2000;
const laeuft = (z) => z === "running";
const S = {{ ansicht: "detail", sitzungEnde: false }};
const events = {{ kinder: [], appendChild(k) {{ this.kinder = this.kinder.filter((x) => x !== k); this.kinder.push(k); }} }};
const D = {{ letzter: "R", runs: new Map([["R", {{ state: "running", daten: {{ events: [] }}, events }}]]) }};
const window = {{ setTimeout: () => 1, clearTimeout: () => {{}} }};
function api() {{ return Promise.reject(new Error("kein Netz im Test")); }}
function knoten(tag) {{
  return {{ tag, className: "", textContent: "", kinder: [],
    appendChild(k) {{ this.kinder.push(k); }},
    replaceChildren(...k) {{ this.kinder = k; }},
    remove() {{ this.entfernt = true; }} }};
}}
const document = {{ createElement: knoten }};
function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}
/*{code}
const lauf = D.runs.get("R");
const ledger = (...texte) => {{ lauf.daten.events = texte.map((t) => ({{ type: "assistant_text", payload: {{ text: t }} }})); }};
const sichtbar = () => (LIVE.knoten && !LIVE.knoten.entfernt ? LIVE.knoten.kinder.map((k) => k.kinder.map((c) => c.textContent).join("|")) : []);
LIVE.run = "R";

// Segment 0 fertig (Werkzeugrunde mit Begleittext), Segment 1 noch im Gang.
[{{ t: "start", seg: 0 }}, {{ t: "text", seg: 0, d: "Ich lese <img src=x onerror=alert(1)>" }}, {{ t: "ende", seg: 0, grund: "fertig" }},
 {{ t: "start", seg: 1 }}, {{ t: "text", seg: 1, d: "Antwort teil" }}].forEach(liveEreignis);
liveZeichnen(lauf);
assert.deepStrictEqual(sichtbar(), ["Ich lese <img src=x onerror=alert(1)>|Generating reply ...", "Antwort teil|Generating reply ..."]);
assert.strictEqual(events.kinder[events.kinder.length - 1], LIVE.knoten, "Live-Block ist das letzte Kind");

// Der erste assistant_text des Ledgers ersetzt Segment 0; Segment 1 bleibt sichtbar.
ledger("Ich lese <img src=x onerror=alert(1)>");
liveNachfuehren(lauf);
liveZeichnen(lauf);
assert.deepStrictEqual(sichtbar(), ["Antwort teil|Generating reply ..."]);
assert.strictEqual(LIVE.gesetzt, 1);

// Der zweite Ledger-Text ersetzt Segment 1 erst, wenn dessen Ende gelesen wurde.
ledger("Ich lese <img src=x onerror=alert(1)>", "Antwort teil ganz");
liveNachfuehren(lauf);
assert.strictEqual(LIVE.gesetzt, 1, "Segment 1 ist noch nicht zu Ende");
liveEreignis({{ t: "ende", seg: 1, grund: "fertig" }});
liveNachfuehren(lauf);
liveZeichnen(lauf);
assert.strictEqual(LIVE.gesetzt, 2);
assert.deepStrictEqual(sichtbar(), []);

// Abgebrochenes Segment: bleibt als unvollstaendig sichtbar, auch nach dem Laufende.
[{{ t: "start", seg: 2 }}, {{ t: "text", seg: 2, d: "halber Satz" }}, {{ t: "ende", seg: 2, grund: "fehler" }}].forEach(liveEreignis);
lauf.state = "failed";
liveNachfuehren(lauf);
liveZeichnen(lauf);
assert.deepStrictEqual(sichtbar(), ["halber Satz|incomplete"]);

// Teiltext im Ledger (partial, contract 0.25.0): ersetzt das abgebrochene Segment, kein Doppeltext.
lauf.daten.events.push({{ type: "assistant_text", payload: {{ text: "halber Satz", partial: true }} }});
liveNachfuehren(lauf);
liveZeichnen(lauf);
assert.strictEqual(LIVE.gesetzt, 3);
assert.deepStrictEqual(sichtbar(), []);

// Leeres Segment einer Werkzeugrunde ohne Begleittext wird nicht von einem Text verbraucht.
LIVE.segs = [];
LIVE.gesetzt = 0;
lauf.state = "running";
[{{ t: "start", seg: 0 }}, {{ t: "ende", seg: 0, grund: "fertig" }}, {{ t: "start", seg: 1 }}, {{ t: "text", seg: 1, d: "Ziel" }}, {{ t: "ende", seg: 1, grund: "fertig" }}].forEach(liveEreignis);
ledger("Ziel");
liveNachfuehren(lauf);
assert.strictEqual(LIVE.segs[1].verbraucht, true);
assert.strictEqual(LIVE.segs[0].verbraucht, false);
console.log("ok");
"#
    );
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("live.js");
    fs::write(&datei, skript).expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

// ---------- Einstellungen (Lagebild und Schluesselprobe) ----------

const WEB_GEHEIM: &str = "kalnor-test-geheim-7f3a";

/// Jede Zeichenkette im JSON: nie ein Pfad (kein fuehrendes `/`, kein Home, kein Tempordner).
fn keine_pfade(wert: &Value, ausgeschlossen: &[&str], stelle: &str) {
    match wert {
        Value::String(text) => {
            assert!(
                !text.starts_with('/') && ausgeschlossen.iter().all(|a| !text.contains(a)),
                "Pfad oder Geheimnis in {stelle}: {text}"
            );
        }
        Value::Array(liste) => {
            for (i, w) in liste.iter().enumerate() {
                keine_pfade(w, ausgeschlossen, &format!("{stelle}[{i}]"));
            }
        }
        Value::Object(objekt) => {
            for (k, w) in objekt {
                keine_pfade(w, ausgeschlossen, &format!("{stelle}.{k}"));
            }
        }
        _ => {}
    }
}

fn versions_skript(home: &Path) -> PathBuf {
    let ordner = home.join("bin");
    fs::create_dir_all(&ordner).expect("bin");
    fs::set_permissions(&ordner, fs::Permissions::from_mode(0o755)).expect("Rechte");
    let pfad = ordner.join("claude");
    fs::write(&pfad, "#!/bin/sh\necho '2.4.1 (Claude Code)'\n").expect("Skript");
    fs::set_permissions(&pfad, fs::Permissions::from_mode(0o755)).expect("Rechte");
    pfad
}

/// Fake-`nvidia-smi` mit zwei GPUs (neue Spaltenform mit Index und Treiber) in eigenem Ordner.
fn smi_skript(home: &Path) -> PathBuf {
    let ordner = home.join("smibin");
    fs::create_dir_all(&ordner).expect("smibin");
    fs::set_permissions(&ordner, fs::Permissions::from_mode(0o755)).expect("Rechte");
    let pfad = ordner.join("nvidia-smi");
    fs::write(
        &pfad,
        "#!/bin/sh\nprintf '0, NVIDIA GeForce RTX 4070, 12282, 1971, 10311, 620.70.06\\n1, NVIDIA Test, Zwei, 8000, 100, 7900, 620.70.06\\n'\n",
    )
    .expect("Skript");
    fs::set_permissions(&pfad, fs::Permissions::from_mode(0o755)).expect("Rechte");
    pfad
}

#[test]
fn hardware_route_ist_lesend_pfadfrei_und_gleich_der_cli() {
    let (verzeichnis, daten, _cwd, home) = neues_umfeld();
    let smi = smi_skript(&home);
    let drm = verzeichnis.path().join("drm");
    for (karte, vendor) in [("card0", "0x10de\n"), ("card1", "0x1002\n")] {
        let d = drm.join(karte).join("device");
        fs::create_dir_all(&d).expect("drm");
        fs::write(d.join("vendor"), vendor).expect("vendor");
    }
    let modelle = verzeichnis.path().join("ollama-modelle");
    fs::create_dir_all(modelle.join("manifests")).expect("manifests");
    let env = [
        ("KALNOR_NVIDIA_SMI", smi.to_str().unwrap()),
        ("KALNOR_DRM_ROOT", drm.to_str().unwrap()),
        ("OLLAMA_MODELS", modelle.to_str().unwrap()),
    ];
    let mut server = server_starten(&daten, &home, &env);
    let cookie = anmelden(&server);
    let antwort = get_cookie(&server, &cookie, "/api/settings/hardware");
    assert_eq!(antwort.status().as_u16(), 200);
    let text = koerper(antwort);
    let j: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(j["gpu_status"], "ok");
    assert_eq!(j["gpus"].as_array().unwrap().len(), 3, "{j}");
    assert_eq!(j["gpus"][1]["name"], "NVIDIA Test, Zwei");
    assert_eq!(j["gpus"][0]["driver"], "620.70.06");
    assert_eq!(j["gpus"][2]["vendor"], "amd");
    assert!(j["gpus"][2]["vram_total_mib"].is_null());
    assert_eq!(j["budget"]["gpu"], 0);
    assert_eq!(j["budget"]["vram_for_models_mib"], 10311 - 1536);
    assert_eq!(j["storage"][0]["store"], "ollama");
    assert!(j["storage"][0]["free_bytes"].as_u64().unwrap() > 0);
    keine_pfade(
        &j,
        &[
            verzeichnis.path().to_str().unwrap(),
            home.to_str().unwrap(),
            "ollama-modelle",
        ],
        "hardware",
    );
    // Die GPU des Budgets ist waehlbar; eine unbekannte ergibt kein Budget.
    let zweite = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/settings/hardware?gpu=1&refresh=1",
    ));
    assert_eq!(zweite["budget"]["vram_for_models_mib"], 7900 - 1536);
    let keine = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/settings/hardware?gpu=9&refresh=1",
    ));
    assert!(keine["budget"].is_null());
    for schlecht in [
        "/api/settings/hardware?gpu=16",
        "/api/settings/hardware?gpu=x",
        "/api/settings/hardware?refresh=2",
        "/api/settings/hardware?unbekannt=1",
    ] {
        assert_eq!(
            get_cookie(&server, &cookie, schlecht).status().as_u16(),
            400,
            "{schlecht}"
        );
    }
    // Dieselben Fakes ueber die CLI: gleiche Antwort (ohne Zwischenspeicher-Unterschied).
    let cli = gemeinsam::kalnor_befehl()
        .args(["settings", "hardware", "--json"])
        .env("KALNOR_DATA", &daten)
        .env("KALNOR_CONFIG", verzeichnis.path().join("konfig"))
        .env("HOME", &home)
        .env("KALNOR_NVIDIA_SMI", &smi)
        .env("KALNOR_DRM_ROOT", &drm)
        .env("OLLAMA_MODELS", &modelle)
        .output()
        .expect("settings hardware");
    assert!(cli.status.success());
    let cli_json: Value = serde_json::from_slice(&cli.stdout).expect("CLI-JSON");
    let web_json = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/settings/hardware?refresh=1",
    ));
    // RAM- und Platzwerte schwanken zwischen zwei Aufrufen; alles andere ist gleich.
    let ohne_ram = |mut w: Value| {
        w.as_object_mut().unwrap().remove("ram");
        w.as_object_mut().unwrap().remove("storage");
        w
    };
    assert_eq!(ohne_ram(web_json), ohne_ram(cli_json));
    assert!(!daten.join("ledger.sqlite").exists());
    server.stoppen();
}

#[test]
fn einstellungen_route_ist_lesend_pfadfrei_und_gleich_der_cli() {
    let (verzeichnis, daten, _cwd, home) = neues_umfeld();
    let claude = versions_skript(&home);
    let anbieter = gemeinsam::FakeHttp::starten(vec![("/", 200, "{}")]);
    let env = [
        ("KALNOR_CLAUDE_BIN", claude.to_str().unwrap()),
        ("DEEPSEEK_API_KEY", WEB_GEHEIM),
        ("KALNOR_PROVIDER_BASE_URL", &anbieter.url()),
    ];
    let mut server = server_starten(&daten, &home, &env);
    let cookie = anmelden(&server);
    let antwort = get_cookie(&server, &cookie, "/api/settings");
    assert_eq!(antwort.status().as_u16(), 200);
    let text = koerper(antwort);
    let j: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(
        get_cookie(&server, &cookie, "/api/settings?refresh=2")
            .status()
            .as_u16(),
        400
    );
    // Kein Schluessel, kein Pfad, kein Tempordner, kein Home.
    assert!(!text.contains(WEB_GEHEIM));
    keine_pfade(
        &j,
        &[
            verzeichnis.path().to_str().unwrap(),
            home.to_str().unwrap(),
            "bin/claude",
        ],
        "settings",
    );
    let backend = |name: &str| {
        j["backends"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["backend"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(backend("claude")["state"], "ready");
    assert_eq!(backend("claude")["program"]["version"], "2.4.1");
    assert_eq!(backend("deepseek")["key"]["set"], true);
    assert_eq!(backend("kimi")["state"], "missing_key");
    // Rein lesend: kein Anbieter wurde abgefragt, kein Ledger entstand.
    assert!(anbieter.anfragen().is_empty(), "{:?}", anbieter.anfragen());
    assert!(!daten.join("ledger.sqlite").exists());
    // Parität: dieselbe Antwort wie `kalnor settings --json` (ohne Zeitstempel).
    let cli = gemeinsam::kalnor_befehl()
        .args(["settings", "--json"])
        .env("KALNOR_DATA", &daten)
        .env("HOME", &home)
        .env("KALNOR_CONFIG", home.join(".config/kalnor"))
        .envs(env)
        .output()
        .expect("settings");
    let mut aus_cli: Value = serde_json::from_slice(&cli.stdout).expect("CLI-JSON");
    let mut aus_web = j.clone();
    for w in [&mut aus_cli, &mut aus_web] {
        w.as_object_mut().unwrap().remove("checked_at");
    }
    assert_eq!(aus_cli, aus_web);
    server.stoppen();
}

#[test]
fn einstellungen_pruefung_typisiert_sperrt_und_protokolliert_ohne_werte() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let abgelehnt = gemeinsam::FakeHttp::starten(vec![("/v1/users/me/balance", 401, "{}")]);
    let basis = format!("{}/v1", abgelehnt.url());
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KIMI_API_KEY", WEB_GEHEIM),
            ("KALNOR_SETTINGS_CHECK_BASE_URL", &basis),
        ],
    );
    let cookie = anmelden(&server);
    // Ohne X-Kalnor und mit fremdem Origin wird abgewiesen, ohne Abfrage.
    let ohne = agent()
        .post(
            server
                .pfad_url("/api/settings/backends/kimi/check")
                .as_str(),
        )
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("POST");
    assert_eq!(ohne.status().as_u16(), 403);
    let fremd = post_json_origin(
        &server,
        &cookie,
        "/api/settings/backends/kimi/check",
        "http://boese.example",
    );
    assert_eq!(fremd.status().as_u16(), 403);
    assert!(abgelehnt.anfragen().is_empty());

    // Die Probe: 401 ergibt key_rejected, Fehlerklasse auth, genau eine Anfrage.
    let antwort = post_json(
        &server,
        &cookie,
        "/api/settings/backends/kimi/check",
        serde_json::json!({}),
    );
    assert_eq!(antwort.status().as_u16(), 200);
    let text = koerper(antwort);
    let j: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(j["category"], "key_rejected", "{j}");
    assert_eq!(j["failure_class"], "auth");
    assert_eq!(j["http_status"], 401);
    assert_eq!(j["ok"], false);
    assert!(!text.contains(WEB_GEHEIM));
    assert_eq!(abgelehnt.anfragen().len(), 1);
    // Das Lagebild kennt den Zustand danach aus dem Ledger.
    let lage = json_antwort(get_cookie(&server, &cookie, "/api/settings"));
    let kimi = lage["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == "kimi")
        .unwrap();
    assert_eq!(kimi["state"], "key_rejected", "{kimi}");
    // Audit: eine Zeile mit Ergebnis, nie ein Wert.
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(!audit.contains(WEB_GEHEIM));
    let zeilen = audit_zeilen(&daten);
    assert!(
        audit_lokal_zeile(&zeilen, "settings_check", "key_rejected", "kimi").is_some(),
        "{zeilen:?}"
    );

    // Kein Schluessel, keine Probe, unbekanntes Backend.
    let kein = post_json(
        &server,
        &cookie,
        "/api/settings/backends/deepseek/check",
        serde_json::json!({}),
    );
    assert_eq!(kein.status().as_u16(), 409);
    assert_eq!(json_antwort(kein)["code"], "key_missing");
    let ungestuetzt = post_json(
        &server,
        &cookie,
        "/api/settings/backends/anthropic-api/check",
        serde_json::json!({}),
    );
    assert_eq!(ungestuetzt.status().as_u16(), 422);
    assert_eq!(json_antwort(ungestuetzt)["code"], "check_not_supported");
    let nope = post_json(
        &server,
        &cookie,
        "/api/settings/backends/gibt-es-nicht/check",
        serde_json::json!({}),
    );
    assert_eq!(nope.status().as_u16(), 404);
    server.stoppen();
}

#[test]
fn einstellungen_pruefung_ist_bei_ueberschreibung_gesperrt() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let fremd = gemeinsam::FakeHttp::starten(vec![("/", 200, "{}")]);
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KIMI_API_KEY", WEB_GEHEIM),
            ("KIMI_BASE_URL", &fremd.url()),
        ],
    );
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/settings/backends/kimi/check",
        serde_json::json!({}),
    );
    assert_eq!(antwort.status().as_u16(), 409);
    let j = json_antwort(antwort);
    assert_eq!(j["code"], "override_active");
    assert!(j["error"].as_str().unwrap().contains("blocked"), "{j}");
    assert!(fremd.anfragen().is_empty(), "{:?}", fremd.anfragen());
    assert!(!daten.join("ledger.sqlite").exists());
    let lage = json_antwort(get_cookie(&server, &cookie, "/api/settings"));
    let kimi = lage["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == "kimi")
        .unwrap();
    assert_eq!(kimi["key"]["base_url_override"], "127.0.0.1");
    assert_eq!(kimi["check"]["reason"], "override_active");
    server.stoppen();
}

#[test]
fn backends_startable_folgt_bei_claude_und_codex_der_pfad_aufloesung() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let claude = versions_skript(&home);
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_CLAUDE_BIN", claude.to_str().unwrap())],
    );
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/backends"));
    let finde = |name: &str| {
        liste
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["backend"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(finde("claude")["startable"], true);
    // codex zeigt im Test auf einen Pfad ohne Programm.
    assert_eq!(finde("codex")["startable"], false);
    assert_eq!(finde("codex")["reason"], "codex program not found");
    server.stoppen();
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_CLAUDE_BIN", "/nonexistent/kalnor-kein-claude")],
    );
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/backends"));
    let claude = liste
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == "claude")
        .unwrap();
    assert_eq!(claude["startable"], false);
    assert_eq!(claude["reason"], "claude program not found");
    server.stoppen();
}

#[test]
fn backends_startable_liest_keys_env_und_local_bin_rueckfall() {
    use std::os::unix::fs::PermissionsExt;

    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let secrets_dir = home.join(".config/kalnor/secrets");
    std::fs::create_dir_all(&secrets_dir).unwrap();
    let keys_env = secrets_dir.join("keys.env");
    std::fs::write(
        &keys_env,
        "DEEPSEEK_API_KEY=ds-test-key\nOPENROUTER_API_KEY=or-test-key\n",
    )
    .unwrap();
    std::fs::set_permissions(&keys_env, std::fs::Permissions::from_mode(0o600)).unwrap();

    // Place claude as a symlink in ~/.local/bin, excluded from PATH, without KALNOR_CLAUDE_BIN.
    let versions_dir = home.join(".local/share/claude/versions/1.0");
    let local_bin = home.join(".local/bin");
    let empty_path = home.join("empty-path");
    std::fs::create_dir_all(&versions_dir).unwrap();
    std::fs::create_dir_all(&local_bin).unwrap();
    std::fs::create_dir_all(&empty_path).unwrap();
    let claude_real = versions_dir.join("claude");
    std::fs::write(&claude_real, "#!/bin/sh\necho 'claude 1.0.0'\n").unwrap();
    std::fs::set_permissions(&claude_real, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&claude_real, local_bin.join("claude")).unwrap();

    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("PATH", empty_path.to_str().unwrap()),
            ("KALNOR_CLAUDE_BIN", ""),
        ],
    );
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/backends"));
    let finde = |name: &str| {
        liste
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["backend"] == name)
            .cloned()
    };
    assert_eq!(finde("deepseek").unwrap()["startable"], true);
    assert_eq!(finde("openrouter").unwrap()["startable"], true);
    assert_eq!(finde("claude").unwrap()["startable"], true);
    assert_eq!(finde("kimi").unwrap()["startable"], false);
    assert_eq!(finde("kimi").unwrap()["reason"], "KIMI_API_KEY missing");
    assert!(finde("openai").is_none());
    server.stoppen();
}

#[test]
fn einstellungen_pruefung_hat_mindestabstand_je_backend() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let fake = gemeinsam::FakeHttp::starten(vec![(
        "/v1/users/me/balance",
        200,
        r#"{"data":{"available_balance":2.5,"voucher_balance":1,"cash_balance":1.5}}"#,
    )]);
    let basis = format!("{}/v1", fake.url());
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KIMI_API_KEY", WEB_GEHEIM),
            ("DEEPSEEK_API_KEY", WEB_GEHEIM),
            ("KALNOR_SETTINGS_CHECK_BASE_URL", &basis),
        ],
    );
    let cookie = anmelden(&server);
    let erste = post_json(
        &server,
        &cookie,
        "/api/settings/backends/kimi/check",
        serde_json::json!({}),
    );
    assert_eq!(erste.status().as_u16(), 200);
    let zweite = post_json(
        &server,
        &cookie,
        "/api/settings/backends/kimi/check",
        serde_json::json!({}),
    );
    assert_eq!(zweite.status().as_u16(), 429);
    let warte: u64 = zweite
        .headers()
        .get("retry-after")
        .expect("Retry-After")
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=15).contains(&warte), "{warte}");
    let j = json_antwort(zweite);
    assert_eq!(j["code"], "check_busy");
    assert_eq!(j["ok"], false);
    // Nur eine Anfrage erreichte den Anbieter; ein anderes Backend ist nicht gesperrt.
    assert_eq!(fake.anfragen().len(), 1);
    let andere = post_json(
        &server,
        &cookie,
        "/api/settings/backends/deepseek/check",
        serde_json::json!({}),
    );
    assert_ne!(andere.status().as_u16(), 429);
    server.stoppen();
}

// ---------- Einstellungs-Assistent P3: Plaene, Uebernehmen, Verlauf ----------

/// Plan, Uebernehmen, Verlauf und Zuruecknehmen ueber die Web-API: Vorschau ohne Pfade, Bindung
/// an `plan_sha256`, Audit ohne Werte, Formularroute `startlist_needed`, Plan nur einmal gueltig.
#[test]
fn einstellungen_plan_uebernehmen_verlauf_ueber_die_web_api() {
    let (verz, daten, _cwd, home) = neues_umfeld();
    let konfig = home.join(".config/kalnor");
    let ollama =
        gemeinsam::FakeHttp::starten(vec![("/api/tags", 200, r#"{"models":[{"name":"m:1"}]}"#)]);
    let lm = gemeinsam::FakeHttp::starten(vec![(
        "/v1/models",
        200,
        r#"{"data":[{"id":"/home/geheim/x.gguf"}]}"#,
    )]);
    let erkennung = format!(
        "ollama:ollama:{},lmstudio:lmstudio:{}",
        ollama.port, lm.port
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            KONFIG_STATT_STANDARD_SERVER,
            ("KALNOR_LOCAL_ERKENNUNG", erkennung.as_str()),
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
        ],
    );
    let cookie = anmelden(&server);
    // POST ohne X-Kalnor/Origin wird abgewiesen und protokolliert.
    let r = post_json_ohne_origin(&server, &cookie, "/api/settings/plans");
    assert!(r.status().as_u16() >= 400, "{}", r.status());
    assert!(!konfig.join("local-servers.json").exists());
    // Eingaben: unbekannte Felder und noch nicht freigegebene Arten.
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "adopt", "extra": 1}),
    );
    assert_eq!(r.status().as_u16(), 400);
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "optimize"}),
    );
    assert_eq!(r.status().as_u16(), 400);
    // Plan erzeugen: 201, nichts geschrieben, keine Pfade.
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "adopt"}),
    );
    assert_eq!(r.status().as_u16(), 201);
    let plan = json_antwort(r);
    assert_eq!(plan["changes"].as_array().unwrap().len(), 2, "{plan}");
    assert!(!konfig.join("local-servers.json").exists());
    let roh = plan.to_string();
    for muster in [
        verz.path().to_str().unwrap(),
        "/home/geheim",
        "local-servers.json.lock",
    ] {
        assert!(!roh.contains(muster), "{muster} in {roh}");
    }
    let id = plan["plan_id"].as_str().unwrap().to_owned();
    let hash = plan["plan_sha256"].as_str().unwrap().to_owned();
    // Lesen des Plans.
    let r = get_cookie(&server, &cookie, &format!("/api/settings/plans/{id}"));
    assert_eq!(r.status().as_u16(), 200);
    // Uebernehmen mit falschem Hash: 409 plan_mismatch, Datei unveraendert, Audit.
    let pfad = format!("/api/settings/plans/{id}/apply");
    let r = post_json(
        &server,
        &cookie,
        &pfad,
        serde_json::json!({"plan_sha256": "0".repeat(64)}),
    );
    assert_eq!(r.status().as_u16(), 409);
    let j = json_antwort(r);
    assert_eq!(j["category"], "plan_mismatch");
    assert!(!konfig.join("local-servers.json").exists());
    let zeilen = audit_zeilen(&daten);
    assert!(
        zeilen
            .iter()
            .any(|z| z["action"] == "settings_apply" && z["reason"] == "plan_mismatch")
    );
    // Mit dem Hash: 200, change_id, Audit ohne Werte.
    let r = post_json(
        &server,
        &cookie,
        &pfad,
        serde_json::json!({"plan_sha256": hash}),
    );
    assert_eq!(r.status().as_u16(), 200);
    let j = json_antwort(r);
    assert_eq!(j["change_id"], "c-0001");
    assert_eq!(j["followup"], "ok");
    assert!(konfig.join("local-servers.json").is_file());
    let zeilen = audit_zeilen(&daten);
    let z = zeilen
        .iter()
        .find(|z| z["action"] == "settings_apply" && z["result"] == "ok")
        .expect("Audit zum Uebernehmen");
    assert_eq!(z["plan_id"], id.as_str());
    assert_eq!(z["change_id"], "c-0001");
    assert!(
        !z.to_string().contains("127.0.0.1"),
        "keine Werte im Audit: {z}"
    );
    // Der Plan ist verbraucht.
    let r = post_json(
        &server,
        &cookie,
        &pfad,
        serde_json::json!({"plan_sha256": hash}),
    );
    assert_eq!(r.status().as_u16(), 404);
    assert_eq!(json_antwort(r)["category"], "plan_unknown");
    let r = get_cookie(&server, &cookie, &format!("/api/settings/plans/{id}"));
    assert_eq!(r.status().as_u16(), 404);
    // Verlauf und Detail.
    let v = json_antwort(get_cookie(&server, &cookie, "/api/settings/history"));
    let h = v["history"].as_array().unwrap();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0]["origin"], "web");
    assert_eq!(h[0]["can_undo"], true);
    let d = json_antwort(get_cookie(&server, &cookie, "/api/settings/history/c-0001"));
    assert_eq!(d["changes"].as_array().unwrap().len(), 2);
    assert!(!d.to_string().contains(verz.path().to_str().unwrap()));
    assert_eq!(
        get_cookie(&server, &cookie, "/api/settings/history/c-9999")
            .status()
            .as_u16(),
        404
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/api/settings/history/..")
            .status()
            .as_u16(),
        404
    );
    // Zuruecknehmen auf „Datei fehlt“.
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "undo", "change_id": "c-0001"}),
    );
    assert_eq!(r.status().as_u16(), 201);
    let plan = json_antwort(r);
    assert!(plan["target_sha256"].is_null());
    let r = post_json(
        &server,
        &cookie,
        &format!(
            "/api/settings/plans/{}/apply",
            plan["plan_id"].as_str().unwrap()
        ),
        serde_json::json!({"plan_sha256": plan["plan_sha256"]}),
    );
    assert_eq!(r.status().as_u16(), 200);
    assert!(!konfig.join("local-servers.json").exists());
    // Formularroute ohne Datei: 409 startlist_needed, nichts geschrieben.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/servers",
        serde_json::json!({"name": "neu", "kind": "ollama", "base_url": "http://127.0.0.1:9"}),
    );
    assert_eq!(r.status().as_u16(), 409);
    assert_eq!(json_antwort(r)["category"], "startlist_needed");
    assert!(!konfig.join("local-servers.json").exists());
    // Dasselbe als Plan `adopt` mit dem neuen Server.
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "adopt",
            "add": {"name": "neu", "kind": "ollama", "base_url": "http://127.0.0.1:9"}}),
    );
    assert_eq!(r.status().as_u16(), 201);
    let plan = json_antwort(r);
    assert!(
        plan["flags"]
            .as_array()
            .unwrap()
            .contains(&"ends_autodetect".into())
    );
    let r = post_json(
        &server,
        &cookie,
        &format!(
            "/api/settings/plans/{}/apply",
            plan["plan_id"].as_str().unwrap()
        ),
        serde_json::json!({"plan_sha256": plan["plan_sha256"]}),
    );
    assert_eq!(r.status().as_u16(), 200);
    let datei = fs::read_to_string(konfig.join("local-servers.json")).unwrap();
    for name in ["ollama", "lmstudio", "neu"] {
        assert!(datei.contains(&format!("\"{name}\"")), "{name}: {datei}");
    }
    // Direkte Aenderung ueber die Formularroute: ab jetzt mit Verlauf und Sicherung.
    let r = post_json(
        &server,
        &cookie,
        "/api/local/servers/neu/remove",
        serde_json::json!({}),
    );
    assert_eq!(r.status().as_u16(), 200);
    let v = json_antwort(get_cookie(&server, &cookie, "/api/settings/history"));
    assert_eq!(v["history"][0]["kind"], "direct");
    assert_eq!(v["history"][0]["can_undo"], true);
    // Abgelaufener Plan: 410.
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "undo"}),
    );
    let plan = json_antwort(r);
    let id = plan["plan_id"].as_str().unwrap();
    let ablage = daten.join(format!("settings/plans/{id}.json"));
    let mut w: Value = serde_json::from_str(&fs::read_to_string(&ablage).unwrap()).unwrap();
    w["expires"] = 1.into();
    fs::write(&ablage, w.to_string()).unwrap();
    let r = get_cookie(&server, &cookie, &format!("/api/settings/plans/{id}"));
    assert_eq!(r.status().as_u16(), 410);
    let r = post_json(
        &server,
        &cookie,
        &format!("/api/settings/plans/{id}/apply"),
        serde_json::json!({"plan_sha256": plan["plan_sha256"]}),
    );
    assert_eq!(r.status().as_u16(), 410);
    assert_eq!(json_antwort(r)["category"], "plan_expired");
    server.stoppen();
}

/// Modellpfade erscheinen bei Feldaenderungen nie im Verlauf oder Plan; ein verwalteter Server
/// ohne Adresse bekommt im Plan einen Port, den die eingetragenen Server nicht belegen.
#[test]
fn einstellungen_plan_zeigt_keine_modellpfade_und_waehlt_freie_ports() {
    let (_verz, daten, _cwd, home) = neues_umfeld();
    leere_serverliste(&home.join(".config/kalnor"));
    let mut server = server_starten(
        &daten,
        &home,
        &[
            KONFIG_STATT_STANDARD_SERVER,
            ("KALNOR_LOCAL_ERKENNUNG", "none"),
            ("KALNOR_NVIDIA_SMI", "/nicht/da"),
        ],
    );
    let cookie = anmelden(&server);
    let anlegen = |modell: &str, replace: bool| {
        post_json(
            &server,
            &cookie,
            "/api/local/managed",
            serde_json::json!({"name": "m", "base_url": "http://127.0.0.1:8091/v1",
                "managed": {"model": modell}, "replace": replace}),
        )
        .status()
        .as_u16()
    };
    assert_eq!(anlegen("/home/u/geheim/a.gguf", false), 200);
    assert_eq!(anlegen("/home/u/geheim/b.gguf", true), 200);
    let d = koerper(get_cookie(&server, &cookie, "/api/settings/history/c-0002"));
    assert!(!d.contains("/home/u") && d.contains("b.gguf"), "{d}");
    let plan = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "undo"}),
    );
    assert_eq!(plan.status().as_u16(), 201);
    let t = koerper(plan);
    assert!(!t.contains("/home/u") && t.contains("a.gguf"), "{t}");
    // Port: 8091 ist schon eingetragen.
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/plans",
        serde_json::json!({"kind": "adopt", "add": {"name": "n", "managed": {"model": "/x/y.gguf"}}}),
    );
    assert_eq!(r.status().as_u16(), 201);
    let p = json_antwort(r);
    let url = p["changes"][0]["new"]["base_url"].as_str().unwrap();
    assert!(!url.contains(":8091/"), "{url}");
    server.stoppen();
}

// ---------- Einstellungs-Assistent P6: Optimieren ----------

/// `kind: "optimize"` ueber die Web-API: Plan mit Begruendung ohne Pfade, 200 ohne Plan wenn alles
/// passt oder nichts bewertbar ist, Uebernehmen nur ueber den Plan, Zuruecknehmen ueber `undo`.
#[test]
fn einstellungen_optimieren_ueber_die_web_api() {
    let (verz, daten, _cwd, home) = neues_umfeld();
    let konfig = home.join(".config/kalnor");
    fs::create_dir_all(&konfig).unwrap();
    fs::set_permissions(&konfig, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let bin = verz.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let smi = bin.join("nvidia-smi");
    fs::write(
        &smi,
        "#!/bin/sh\nprintf '0, NVIDIA GeForce RTX 4070, 12282, 1971, 10311, 620.70.06\\n'\n",
    )
    .unwrap();
    fs::set_permissions(&smi, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let modell = verz.path().join("qwen30.gguf");
    gemeinsam::schreibe_moe_modell(&modell, 18);
    let datei = konfig.join("local-servers.json");
    let eintrag = |managed: &str| {
        format!(
            r#"{{"version":1,"servers":[{{"name":"q30","kind":"llamacpp","base_url":"http://127.0.0.1:8099/v1","managed":{{"model":{},{managed}}}}},{{"name":"fremd","kind":"ollama","base_url":"http://127.0.0.1:11999/v1"}}]}}"#,
            serde_json::to_string(modell.to_str().unwrap()).unwrap()
        )
    };
    fs::write(
        &datei,
        eintrag(r#""ctx":131072,"gpu_layers":99,"cpu_moe":0"#),
    )
    .unwrap();
    let original = fs::read(&datei).unwrap();
    let mut server = server_starten(
        &daten,
        &home,
        &[
            KONFIG_STATT_STANDARD_SERVER,
            ("KALNOR_LOCAL_ERKENNUNG", "none"),
            ("KALNOR_NVIDIA_SMI", smi.to_str().unwrap()),
        ],
    );
    let cookie = anmelden(&server);
    let plaene = "/api/settings/plans";
    // Eingaben: Server fehlt, unbekanntes Ziel, fremde Felder, ungueltiger Name, nicht verwaltet.
    for body in [
        serde_json::json!({"kind": "optimize"}),
        serde_json::json!({"kind": "optimize", "server": "q30", "target": "turbo"}),
        serde_json::json!({"kind": "optimize", "server": "../x"}),
        serde_json::json!({"kind": "optimize", "server": "q30", "change_id": "c-0001"}),
        serde_json::json!({"kind": "optimize", "server": "fremd"}),
        serde_json::json!({"kind": "adopt", "server": "q30"}),
        serde_json::json!({"kind": "undo", "target": "speed"}),
    ] {
        let r = post_json(&server, &cookie, plaene, body.clone());
        assert_eq!(r.status().as_u16(), 400, "{body}");
    }
    let r = post_json(
        &server,
        &cookie,
        plaene,
        serde_json::json!({"kind": "optimize", "server": "gibtsnicht"}),
    );
    assert_eq!(r.status().as_u16(), 404);
    assert_eq!(fs::read(&datei).unwrap(), original);
    // Plan: 201, Ziel und Server, geschaetzt, keine Pfade, Datei unveraendert.
    let r = post_json(
        &server,
        &cookie,
        plaene,
        serde_json::json!({"kind": "optimize", "server": "q30", "target": "speed"}),
    );
    assert_eq!(r.status().as_u16(), 201);
    let plan = json_antwort(r);
    assert_eq!(plan["kind"], "optimize");
    assert_eq!(plan["goal"], "speed");
    assert_eq!(plan["server"], "q30");
    assert!(
        plan["flags"]
            .as_array()
            .unwrap()
            .contains(&"estimate_only".into())
    );
    let felder: Vec<&str> = plan["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["field"].as_str().unwrap())
        .collect();
    assert!(
        felder.contains(&"managed.ctx") && felder.contains(&"managed.cpu_moe"),
        "{plan}"
    );
    let roh = plan.to_string();
    for muster in [modell.to_str().unwrap(), verz.path().to_str().unwrap()] {
        assert!(!roh.contains(muster), "{muster} in {roh}");
    }
    assert_eq!(fs::read(&datei).unwrap(), original);
    // Uebernehmen: genau der gezeigte Plan, Audit ohne Werte.
    let id = plan["plan_id"].as_str().unwrap().to_owned();
    let r = post_json(
        &server,
        &cookie,
        &format!("/api/settings/plans/{id}/apply"),
        serde_json::json!({"plan_sha256": plan["plan_sha256"]}),
    );
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(json_antwort(r)["change_id"], "c-0001");
    let neu: Value = serde_json::from_slice(&fs::read(&datei).unwrap()).unwrap();
    assert_eq!(neu["servers"][0]["managed"]["ctx"], 16384);
    let audit = audit_zeilen(&daten);
    assert!(
        audit
            .iter()
            .any(|z| z["action"] == "settings_plan" && z["result"] == "ok")
    );
    assert!(!audit.iter().any(|z| z.to_string().contains("qwen30")));
    // Gleiches Ziel nochmal: 200 ohne Plan, nichts abgelegt.
    let r = post_json(
        &server,
        &cookie,
        plaene,
        serde_json::json!({"kind": "optimize", "server": "q30", "target": "speed"}),
    );
    assert_eq!(r.status().as_u16(), 200);
    let j = json_antwort(r);
    assert_eq!(j["status"], "nothing_to_change");
    assert!(j["plan_id"].is_null());
    assert!(
        !daten
            .join("settings/plans")
            .read_dir()
            .unwrap()
            .any(|e| { e.unwrap().file_name().to_string_lossy().starts_with("p-") })
    );
    // Zuruecknehmen ueber den vorhandenen undo-Plan stellt die Bytes her.
    let r = post_json(
        &server,
        &cookie,
        plaene,
        serde_json::json!({"kind": "undo", "change_id": "c-0001"}),
    );
    let undo = json_antwort(r);
    let r = post_json(
        &server,
        &cookie,
        &format!(
            "/api/settings/plans/{}/apply",
            undo["plan_id"].as_str().unwrap()
        ),
        serde_json::json!({"plan_sha256": undo["plan_sha256"]}),
    );
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(fs::read(&datei).unwrap(), original);
    // Nicht bewertbar (speicherwirksames extra_args): 200 mit Code, kein Plan.
    fs::write(
        &datei,
        eintrag(r#""ctx":131072,"extra_args":["--no-kv-offload"]"#),
    )
    .unwrap();
    let j = json_antwort(post_json(
        &server,
        &cookie,
        plaene,
        serde_json::json!({"kind": "optimize", "server": "q30"}),
    ));
    assert_eq!(j["status"], "not_rated");
    assert_eq!(j["code"], "extra_args_unrated");
    server.stoppen();
}

#[test]
fn registry_pfad_setzen_schreibt_nur_den_eintrag_und_lehnt_ungueltiges_ab() {
    let (verz, daten, _cwd, home) = neues_umfeld();
    let konfig = verz.path().join("konfig");
    fs::create_dir_all(&konfig).unwrap();
    let konfig_text = konfig.to_string_lossy().into_owned();
    // Vorhandene Konfiguration mit weiteren Eintraegen.
    fs::write(
        konfig.join("catalog.v1.json"),
        r#"{"profile":"desktop","skills":["~/s"]}"#,
    )
    .unwrap();
    let repo = home.join("repos/wissen");
    fs::create_dir_all(repo.join("ai")).unwrap();
    fs::write(repo.join("ai/environment.json"), r#"{"mcp":[]}"#).unwrap();
    // Repo ohne ai/environment.json und ein Repo ausserhalb von HOME.
    fs::create_dir_all(home.join("repos/leer")).unwrap();
    let aussen = verz.path().join("aussen");
    fs::create_dir_all(aussen.join("ai")).unwrap();
    fs::write(aussen.join("ai/environment.json"), "{}").unwrap();
    let mut server = server_starten(&daten, &home, &[("KALNOR_CONFIG", konfig_text.as_str())]);
    let cookie = anmelden(&server);

    // Ohne Eintrag: nicht eingerichtet.
    let lage = json_antwort(get_cookie(&server, &cookie, "/api/settings/registry"));
    assert_eq!(lage["configured"], false);
    assert_eq!(lage["source"], "none");

    let senden = |pfad: &str| {
        post_json(
            &server,
            &cookie,
            "/api/settings/registry",
            serde_json::json!({ "path": pfad }),
        )
        .status()
        .as_u16()
    };
    assert_eq!(senden("~/repos/leer"), 400);
    assert_eq!(senden("~/repos/gibtsnicht"), 400);
    assert_eq!(senden(&aussen.to_string_lossy()), 400);
    assert_eq!(senden("~/repos/../repos/wissen"), 400);
    assert_eq!(senden("repos/wissen"), 400);
    assert_eq!(senden("~"), 400);
    let unveraendert: Value =
        serde_json::from_str(&fs::read_to_string(konfig.join("catalog.v1.json")).unwrap()).unwrap();
    assert!(unveraendert.get("registry").is_none());

    assert_eq!(senden("~/repos/wissen"), 200);
    let wert: Value =
        serde_json::from_str(&fs::read_to_string(konfig.join("catalog.v1.json")).unwrap()).unwrap();
    assert_eq!(wert["registry"], "~/repos/wissen/ai/environment.json");
    assert_eq!(wert["profile"], "desktop");
    assert_eq!(wert["skills"][0], "~/s");
    let lage = json_antwort(get_cookie(&server, &cookie, "/api/settings/registry"));
    assert_eq!(lage["configured"], true);
    assert_eq!(lage["source"], "config");
    assert_eq!(lage["path"], "~/repos/wissen");
    let zeilen = audit_zeilen(&daten);
    assert!(
        audit_lokal_zeile(&zeilen, "registry_set", "ok", "registry").is_some(),
        "Audit-Zeile fehlt"
    );
    assert!(audit_lokal_zeile(&zeilen, "registry_set", "rejected", "registry").is_some());

    // Ohne X-Kalnor: 403.
    let antwort = agent()
        .post(server.pfad_url("/api/settings/registry").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .send(r#"{"path":"~/repos/wissen"}"#)
        .expect("POST");
    assert_eq!(antwort.status().as_u16(), 403);
    server.stoppen();
}
