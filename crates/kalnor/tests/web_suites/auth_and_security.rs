//! Integration test suite slice: `auth_and_security`.

use super::*;

#[test]
fn ohne_cookie_antwortet_401() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    for pfad in [
        "/",
        "/api/runs",
        "/api/report",
        "/api/backends",
        "/api/folders",
        "/api/folders/recent",
        "/app.js",
    ] {
        let antwort = get(&server, pfad);
        assert_eq!(antwort.status().as_u16(), 401, "Pfad {pfad}");
    }
    server.stoppen();
}

#[test]
fn falsches_token_401_und_audit() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let antwort = get(&server, "/login?token=falsch");
    assert_eq!(antwort.status().as_u16(), 401);
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("\"action\":\"login\""));
    assert!(audit.contains("\"result\":\"failed\""));
    server.stoppen();
}

#[test]
fn richtiges_token_setzt_cookie_und_redirect_ohne_token() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    assert!(!cookie.is_empty());
    let sitzung = sitzung_aus_cookie(&cookie);
    assert_eq!(sitzung.len(), 64, "Sitzungs-ID muss 32 Byte hex sein");
    server.stoppen();
}

#[test]
fn falscher_host_header_421() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let roh = "GET / HTTP/1.1\r\nHost: boese.example\r\nConnection: close\r\n\r\n".to_string();
    let (status, kopf) = roh_anfrage(server.port, &roh);
    assert_eq!(status, 421);
    assert!(kopf.contains_key("content-security-policy"));
    server.stoppen();
}

#[test]
fn host_varianten_werden_abgelehnt() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let faelle = [
        format!(
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            server.port
        ),
        format!(
            "GET / HTTP/1.1\r\nHost: localhost:{}\r\nConnection: close\r\n\r\n",
            server.port
        ),
        "GET / HTTP/1.1\r\nConnection: close\r\n\r\n".to_string(),
        format!(
            "GET / HTTP/1.1\r\nHost: localhost.:{}\r\nConnection: close\r\n\r\n",
            server.port
        ),
        format!(
            "GET / HTTP/1.1\r\nHost: LOCALHOST:{}\r\nConnection: close\r\n\r\n",
            server.port
        ),
        format!(
            "GET / HTTP/1.1\r\nHost: kalnor.localhost:{}\r\nConnection: close\r\n\r\n",
            server.port.wrapping_add(1)
        ),
        format!(
            "GET / HTTP/1.1\r\nHost: [::1]:{}\r\nConnection: close\r\n\r\n",
            server.port
        ),
    ];
    for roh in faelle {
        let (status, kopf) = roh_anfrage(server.port, &roh);
        assert_eq!(status, 421, "Host-Fall: {roh}");
        let csp = kopf.get("content-security-policy").map(String::as_str);
        assert!(
            csp.is_some_and(|wert| wert.starts_with(CSP_HAUPT_BASIS)),
            "CSP-Basis bei Host-Fall {roh}"
        );
        assert!(
            csp.is_some_and(|wert| wert.contains("frame-src http://*.preview.localhost:")),
            "frame-src bei Host-Fall {roh}"
        );
        assert_eq!(
            kopf.get("cross-origin-resource-policy").map(String::as_str),
            Some("same-origin")
        );
    }
    server.stoppen();
}

#[test]
fn post_ohne_x_kalnor_403() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = agent()
        .post(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("POST");
    assert_eq!(antwort.status().as_u16(), 403);
    server.stoppen();
}

#[test]
fn post_mit_fremdem_origin_403() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json_origin(&server, &cookie, "/api/runs", "http://boese.example");
    assert_eq!(antwort.status().as_u16(), 403);
    server.stoppen();
}

#[test]
fn origin_varianten_werden_abgelehnt() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let ohne = post_json_ohne_origin(&server, &cookie, "/api/runs");
    assert_eq!(ohne.status().as_u16(), 403, "fehlender Origin");

    for origin in [
        "null".to_string(),
        format!("http://127.0.0.1:{}", server.port.wrapping_add(1)),
        format!("http://localhost:{}", server.port.wrapping_add(1)),
    ] {
        let antwort = post_json_origin(&server, &cookie, "/api/runs", &origin);
        assert_eq!(antwort.status().as_u16(), 403, "Origin {origin}");
    }
    server.stoppen();
}

#[test]
fn get_routen_aendern_nichts() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let erste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let zweite = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    assert_eq!(erste, zweite, "GET /api/runs muss idempotent sein");
    assert!(
        !daten.join("ledger.sqlite").exists(),
        "GET darf kein Ledger anlegen"
    );
    for pfad in [
        "/api/backends",
        "/api/folders",
        "/api/folders/recent",
        "/api/settings",
        "/api/settings?refresh=1",
        "/api/settings/hardware",
        "/api/settings/hardware?gpu=1&refresh=1",
    ] {
        let antwort = get_cookie(&server, &cookie, pfad);
        assert_eq!(antwort.status().as_u16(), 200, "GET {pfad}");
    }
    assert!(
        !daten.join("ledger.sqlite").exists(),
        "neue GET-Routen duerfen kein Ledger anlegen"
    );

    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(!audit.contains("\"action\":\"started_at\""));
    assert!(!audit.contains("\"action\":\"cancel\""));
    server.stoppen();
}

#[test]
fn head_put_options_aendern_nichts() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let vorher = json_antwort(get_cookie(&server, &cookie, "/api/runs"));

    let head = agent()
        .head(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .call()
        .expect("HEAD");
    assert_ne!(head.status().as_u16(), 0);

    for methode in ["PUT", "OPTIONS"] {
        let roh = format!(
            "{methode} /api/runs HTTP/1.1\r\nHost: kalnor.localhost:{}\r\nCookie: {}\r\nConnection: close\r\n\r\n",
            server.port, cookie
        );
        let (status, _kopf) = roh_anfrage(server.port, &roh);
        let _ = status;
    }

    let nachher = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    assert_eq!(vorher, nachher, "HEAD/PUT/OPTIONS duerfen nichts aendern");
    assert!(!daten.join("ledger.sqlite").exists(), "kein Ledger anlegen");
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(!audit.contains("\"action\":\"started_at\""));
    assert!(!audit.contains("\"action\":\"cancel\""));
    server.stoppen();
}

#[test]
fn sicherheitsheader_auf_antworten() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let faelle: Vec<(u16, HttpResponse)> = vec![
        (200, get_cookie(&server, &cookie, "/")),
        (401, get(&server, "/")),
        (
            403,
            agent()
                .post(server.pfad_url("/api/runs").as_str())
                .header("Host", &format!("kalnor.localhost:{}", server.port))
                .header("Cookie", cookie.as_str())
                .header("Origin", server.origin().as_str())
                .header("Content-Type", "application/json")
                .send("{}")
                .expect("POST"),
        ),
        (404, get_cookie(&server, &cookie, "/api/gibt-es-nicht")),
    ];
    for (erwartet, antwort) in faelle {
        assert_eq!(antwort.status().as_u16(), erwartet);
        let kopf = antwort.headers();
        let csp = kopf
            .get("content-security-policy")
            .and_then(|wert| wert.to_str().ok());
        assert!(csp.is_some(), "CSP fehlt bei {erwartet}");
        assert!(
            csp.is_some_and(|wert| wert.starts_with(CSP_HAUPT_BASIS)),
            "CSP-Basis bei {erwartet}"
        );
        assert!(
            csp.is_some_and(|wert| wert.contains("frame-src http://*.preview.localhost:")),
            "frame-src bei {erwartet}"
        );
        assert_eq!(
            kopf.get("cross-origin-resource-policy")
                .and_then(|wert| wert.to_str().ok()),
            Some("same-origin"),
            "CORP bei {erwartet}"
        );
        assert_eq!(
            kopf.get("x-content-type-options")
                .and_then(|wert| wert.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            kopf.get("referrer-policy")
                .and_then(|wert| wert.to_str().ok()),
            Some("no-referrer")
        );
        assert_eq!(
            kopf.get("cache-control")
                .and_then(|wert| wert.to_str().ok()),
            Some("no-store")
        );
    }

    let roh = "GET / HTTP/1.1\r\nHost: boese.example\r\nConnection: close\r\n\r\n".to_string();
    let (status, kopf) = roh_anfrage(server.port, &roh);
    assert_eq!(status, 421);
    let csp = kopf.get("content-security-policy").map(String::as_str);
    assert!(csp.is_some_and(|wert| wert.starts_with(CSP_HAUPT_BASIS)));
    assert!(csp.is_some_and(|wert| wert.contains("frame-src http://*.preview.localhost:")));
    assert_eq!(
        kopf.get("cross-origin-resource-policy").map(String::as_str),
        Some("same-origin")
    );
    server.stoppen();
}

#[test]
fn keine_access_control_header() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = get_cookie(&server, &cookie, "/");
    assert!(
        antwort
            .headers()
            .get("access-control-allow-origin")
            .is_none()
    );
    assert!(
        antwort
            .headers()
            .get("access-control-allow-methods")
            .is_none()
    );
    server.stoppen();
}

#[test]
fn bind_adresse_und_token_datei() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    assert!(server.pfad_url("/").starts_with("http://127.0.0.1:"));
    assert_eq!(modus(&daten.join("web")), 0o700, "web-Verzeichnis 0700");
    assert_eq!(modus(&token_pfad(&daten)), 0o600, "Token 0600");
    server.stoppen();
    assert!(!token_pfad(&daten).exists(), "Token nach SIGTERM geloescht");
}

#[test]
fn token_ist_nur_einmal_gueltig() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    assert!(!cookie.is_empty());
    assert!(
        !token_pfad(&daten).exists(),
        "Token-Datei nach Anmeldung geloescht"
    );

    let zweite = get(&server, &format!("/login?token={}", server.token));
    assert_eq!(zweite.status().as_u16(), 401);
    server.stoppen();
}

#[test]
fn abmelden_beendet_die_sitzung() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let antwort = agent()
        .post(server.pfad_url("/logout").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .header("X-Kalnor", "1")
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("POST /logout");
    assert_eq!(antwort.status().as_u16(), 200);

    let danach = get_cookie(&server, &cookie, "/api/runs");
    assert_eq!(danach.status().as_u16(), 401);
    server.stoppen();
}

#[test]
fn token_und_sitzung_nicht_in_antworten_oder_audit() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let sitzung = sitzung_aus_cookie(&cookie);

    let antworten = [
        koerper(get_cookie(&server, &cookie, "/")),
        koerper(get_cookie(&server, &cookie, "/api/runs")),
        koerper(get_cookie(&server, &cookie, "/api/report")),
        koerper(get_cookie(&server, &cookie, "/api/backends")),
        koerper(get(&server, "/login?token=falsch")),
    ];
    for inhalt in antworten {
        assert!(!inhalt.contains(&server.token), "Token in Antwort");
        assert!(!inhalt.contains(&sitzung), "Sitzung in Antwort");
    }

    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(!audit.contains(&server.token), "Token im Audit");
    assert!(!audit.contains(&sitzung), "Sitzung im Audit");
    server.stoppen();
}

// ---------- Eingaben ----------

#[test]
fn backends_liefern_modelle_aus_den_festgelegten_quellen() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let codex = home.join(".codex");
    fs::create_dir_all(&codex).expect("Codex-Verzeichnis");
    fs::write(
        codex.join("models_cache.json"),
        serde_json::json!({
            "models": [
                {"slug":"gpt-erst","display_name":"GPT Erst","description":"Erstes Modell","visibility":"list"},
                {"slug":"gpt-versteckt","display_name":"GPT Versteckt","description":"Unsichtbar","visibility":"hidden"},
                {"slug":"gpt-zweit","display_name":"GPT Zweit","description":"Zweites Modell","visibility":"list"}
            ]
        })
        .to_string(),
    )
    .expect("Codex-Modelle");
    fs::write(codex.join("config.toml"), "model = \"gpt-zweit\"\n").expect("Codex-Konfiguration");
    fs::write(codex.join("auth.json"), "GEHEIM-NICHT-LESEN").expect("Schein-Auth");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/backends"));
    assert!(!liste.to_string().contains("GEHEIM-NICHT-LESEN"));
    let eintraege = liste.as_array().expect("Backend-Liste");
    let backend = |name: &str| {
        eintraege
            .iter()
            .find(|eintrag| eintrag["backend"] == name)
            .expect("Backend")
    };

    let claude = backend("claude");
    let claude_modelle = claude["models"].as_array().expect("Claude-Modelle");
    assert_eq!(claude_modelle.len(), 4);
    assert_eq!(
        claude_modelle
            .iter()
            .filter(|modell| modell["default"] == true)
            .count(),
        1
    );
    assert!(
        claude_modelle
            .iter()
            .any(|modell| { modell["id"] == "claude-haiku-5-5" && modell["default"] == true })
    );
    assert_eq!(claude["provider"], "Anthropic (Abo)");
    assert!(
        claude["class_text"]
            .as_str()
            .expect("Klassentext")
            .contains("Anthropic")
    );
    assert_eq!(
        claude["access"]["levels"],
        serde_json::json!(["none", "read", "write", "exec"])
    );
    assert_eq!(claude["access"]["default"], serde_json::json!("read"));
    assert_eq!(
        claude["access"]["tools"]["read"],
        serde_json::json!(["Read", "Grep", "Glob", "LS"])
    );
    assert_eq!(
        claude["access"]["tools"]["write"],
        serde_json::json!(["Read", "Grep", "Glob", "LS", "Edit", "Write"])
    );
    assert_eq!(claude["access"]["tools"]["none"], serde_json::json!([]));
    assert_eq!(
        claude["access"]["tools"]["exec"],
        serde_json::json!(["Read", "Grep", "Glob", "LS", "Edit", "Write", "Bash"])
    );
    assert_eq!(claude["access"]["blocked"], serde_json::json!({}));
    assert_eq!(claude["access"]["direct"], serde_json::json!(false));

    let codex_modelle = backend("codex")["models"]
        .as_array()
        .expect("Codex-Modelle")
        .clone();
    let codex_ids: Vec<&str> = codex_modelle
        .iter()
        .map(|modell| modell["id"].as_str().expect("Codex-ID"))
        .collect();
    assert_eq!(codex_ids, vec!["gpt-erst", "gpt-zweit"]);
    assert_eq!(codex_modelle[0]["name"], "GPT Erst");
    assert_eq!(codex_modelle[0]["description"], "Erstes Modell");
    assert!(!codex_modelle[0]["default"].as_bool().expect("Standard"));
    assert!(codex_modelle[1]["default"].as_bool().expect("Standard"));
    assert_eq!(
        backend("codex")["access"]["levels"],
        serde_json::json!(["none", "read", "write", "exec"])
    );
    assert_eq!(
        backend("codex")["access"]["direct"],
        serde_json::json!(false)
    );
    assert_eq!(
        backend("codex")["access"]["tools"]["none"],
        serde_json::json!([])
    );
    assert_eq!(
        backend("codex")["access"]["tools"]["read"],
        serde_json::json!(["Shell (read-only)"])
    );
    assert_eq!(
        backend("codex")["access"]["tools"]["write"],
        serde_json::json!(["Shell (workcopy, no network)"])
    );
    assert_eq!(
        backend("codex")["access"]["tools"]["exec"],
        serde_json::json!(["Shell (workcopy, no network)"])
    );
    assert_eq!(
        backend("codex")["access"]["commands_network"]["exec"],
        serde_json::json!(false)
    );

    let preise = preise_laden(include_str!("../../../../config/prices.v3.json")).expect("Preise");
    for name in ["deepseek", "kimi"] {
        let modelle = backend(name)["models"].as_array().expect("Preismodelle");
        let erwartet = preise
            .eintraege
            .iter()
            .filter(|eintrag| eintrag.provider == name)
            .count();
        assert_eq!(modelle.len(), erwartet, "Modelle fuer {name}");
        assert_eq!(
            modelle
                .iter()
                .filter(|modell| modell["default"] == true)
                .count(),
            1
        );
        assert!(modelle.iter().all(|modell| {
            modell["description"]
                .as_str()
                .is_some_and(|text| text.contains("USD") && text.contains("1 Mio. Tokens"))
        }));
        assert_eq!(
            backend(name)["access"]["levels"],
            serde_json::json!(["none", "read", "write", "exec"])
        );
        assert_eq!(backend(name)["access"]["direct"], serde_json::json!(false));
        assert_eq!(backend(name)["access"]["blocked"], serde_json::json!({}));
    }
    for name in ["deepseek", "kimi", "local"] {
        assert_eq!(
            backend(name)["access"]["levels"],
            serde_json::json!(["none", "read", "write", "exec"])
        );
        assert_eq!(backend(name)["access"]["direct"], serde_json::json!(false));
        assert_eq!(backend(name)["access"]["blocked"], serde_json::json!({}));
    }
    server.stoppen();
}

#[test]
fn zugriff_modell_und_unbekannte_felder_werden_geprueft() {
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

    let keiner = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","access":"none"}),
    );
    assert_eq!(keiner.status().as_u16(), 202);
    let argumente_text = fs::read_to_string(&argumente).expect("Argumente keiner");
    let zeilen: Vec<&str> = argumente_text.lines().collect();
    assert!(!zeilen.contains(&"--tools"));
    assert!(!zeilen.contains(&"--allow"));
    assert!(
        zeilen
            .windows(2)
            .any(|paar| { paar[0] == "--access" && paar[1] == "none" })
    );
    assert!(
        zeilen
            .windows(2)
            .any(|paar| { paar[0] == "--class" && paar[1] == "subscription" })
    );

    let lesen = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","access":"read","model":"claude-haiku-5-5"}),
    );
    assert_eq!(lesen.status().as_u16(), 202);
    let argumente_text = fs::read_to_string(&argumente).expect("Argumente lesen");
    let zeilen: Vec<&str> = argumente_text.lines().collect();
    assert!(
        zeilen
            .windows(2)
            .any(|paar| { paar[0] == "--access" && paar[1] == "read" })
    );
    // Die Projektion der Stufe auf Werkzeuge macht `run`, nicht der Web-Server.
    assert!(!zeilen.contains(&"--tools"));
    assert!(!zeilen.contains(&"--allow"));

    // Alle Stufen gehen fuer alle Backends.
    for backend in ["claude", "codex", "deepseek", "kimi", "local"] {
        for stufe in ["none", "read", "write", "exec"] {
            let antwort = post_json(
                &server,
                &cookie,
                "/api/runs",
                serde_json::json!({"backend":backend,"cwd":cwd,"prompt":"test","access":stufe}),
            );
            assert_eq!(antwort.status().as_u16(), 202, "{backend} {stufe}");
            let text = fs::read_to_string(&argumente).expect("Argumente");
            let zeilen: Vec<&str> = text.lines().collect();
            assert!(
                zeilen
                    .windows(2)
                    .any(|paar| { paar[0] == "--access" && paar[1] == stufe }),
                "{backend} {stufe}: {zeilen:?}"
            );
        }
    }

    let ungueltig = [
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","access":"unknown"}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","access":"none","mcp":["x"]}),
        serde_json::json!({"backend":"codex","cwd":cwd,"prompt":"test","access":"none","skills":"all"}),
        // read ist eine Schreibobergrenze: schreibende MCP-Werkzeuge gehen nur mit write oder exec.
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","access":"read","mcp":["x"],"mcp_write":["x"]}),
        serde_json::json!({"backend":"deepseek","cwd":cwd,"prompt":"test","access":"none","mcp":["x"],"mcp_write":["x"]}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","model":"nicht-in-der-liste"}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","tools":"Read"}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","class":"subscription"}),
        // Effort: nur die Stufen, die das Backend abbildet.
        serde_json::json!({"backend":"deepseek","cwd":cwd,"prompt":"test","effort":"low"}),
        serde_json::json!({"backend":"codex","cwd":cwd,"prompt":"test","effort":"max"}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","effort":"ultra"}),
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"test","reasoning":"low"}),
    ];
    for formular in ungueltig {
        let antwort = post_json(&server, &cookie, "/api/runs", formular);
        assert_eq!(antwort.status().as_u16(), 400);
    }
    server.stoppen();
}

#[test]
fn eingaben_werden_serverseitig_abgelehnt() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let ausserhalb = std::env::temp_dir();
    let nicht_existent = home.join("gibt-es-nicht");
    let mit_punkten = format!("{}/../cwd", cwd.display());
    let faelle = vec![
        serde_json::json!({"backend":"claude","cwd": ausserhalb.to_string_lossy(),"prompt":"hallo"}),
        serde_json::json!({"backend":"claude","cwd": home.to_string_lossy(),"prompt":"hallo"}),
        serde_json::json!({"backend":"claude","cwd": nicht_existent.to_string_lossy(),"prompt":"hallo"}),
        serde_json::json!({"backend":"claude","cwd": mit_punkten,"prompt":"hallo"}),
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"-hallo"}),
        serde_json::json!({"backend":"gpt","cwd": cwd.to_string_lossy(),"prompt":"hallo"}),
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"hallo","model":"-foo"}),
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"hallo","timeout_s":0}),
        serde_json::json!({"backend":"claude","cwd": cwd.to_string_lossy(),"prompt":"hallo","timeout_s":86401}),
    ];
    for formular in faelle {
        let antwort = post_json(&server, &cookie, "/api/runs", formular);
        assert_eq!(antwort.status().as_u16(), 400);
    }
    server.stoppen();
}

#[test]
fn cwd_symlinks_dot_verzeichnisse_und_daten_werden_abgelehnt() {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let home = verzeichnis.path().join("home");
    let projekt = home.join("projekt");
    let daten = projekt.join("daten");
    let cwd = home.join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    fs::create_dir_all(&projekt).expect("projekt");

    let aussen = verzeichnis.path().join("aussen");
    fs::create_dir_all(&aussen).expect("aussen");
    fs::create_dir_all(home.join(".ssh")).expect(".ssh");
    std::os::unix::fs::symlink(&home, home.join("link-nach-home")).expect("Symlink home");
    std::os::unix::fs::symlink(&aussen, home.join("link-nach-aussen")).expect("Symlink aussen");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let faelle = [
        home.join("link-nach-home").to_string_lossy().into_owned(),
        home.join("link-nach-aussen").to_string_lossy().into_owned(),
        home.join(".ssh").to_string_lossy().into_owned(),
        daten.to_string_lossy().into_owned(),
        // Der Datenordner liegt IN diesem Ordner: kein Grund zur Ablehnung mehr (ausgeblendet),
        // aber der Ordner im Datenordner bleibt abgelehnt.
        daten.join("projekt").to_string_lossy().into_owned(),
    ];
    fs::create_dir_all(daten.join("projekt")).expect("Ordner im Datenordner");
    for cwd_wert in faelle {
        let antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend":"claude","cwd": cwd_wert,"prompt":"hallo"}),
        );
        assert_eq!(antwort.status().as_u16(), 400, "cwd {cwd_wert}");
    }
    server.stoppen();
}

#[test]
fn cwd_mit_geschuetztem_pfad_wird_mit_grund_abgelehnt() {
    // Ein Ordner IN der Konfiguration scheitert sonst erst in `kalnor run` und der Dialog
    // zeigte nur "Start fehlgeschlagen". Ein Ordner, der sie nur ENTHAELT, geht: die Huelle
    // blendet sie aus.
    let (verzeichnis, daten, _cwd, home) = neues_umfeld();
    let werk = home.join("werk");
    let konfig = werk.join("konfig");
    fs::create_dir_all(konfig.join("unter")).expect("konfig");
    let konfig_text = konfig.to_string_lossy().into_owned();
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_CONFIG", konfig_text.as_str()),
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);
    // Elternordner: erlaubt.
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd": werk.to_string_lossy(),"prompt":"hallo"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    // Die Konfiguration selbst und Ordner darin: abgelehnt, mit Grund.
    for ziel in [konfig.clone(), konfig.join("unter")] {
        let mut antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend":"claude","cwd": ziel.to_string_lossy(),"prompt":"hallo"}),
        );
        assert_eq!(antwort.status().as_u16(), 400, "{}", ziel.display());
        let text = antwort.body_mut().read_to_string().expect("Koerper");
        assert!(text.contains("protected data"), "{text}");
        assert!(
            text.contains("cwd"),
            "das Feld cwd wird im Dialog markiert: {text}"
        );
    }
    drop(verzeichnis);
    server.stoppen();
}

#[test]
fn verzeichnisse_filtern_markieren_und_pruefen_die_auswahl() {
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let home = verzeichnis.path().join("home");
    let projekt = home.join("Projekt");
    let ziel = home.join("target");
    let daten = home.join("daten");
    let aussen = verzeichnis.path().join("aussen");
    fs::create_dir_all(projekt.join(".git")).expect("Projekt und Git");
    fs::create_dir_all(&ziel).expect("Symlink-Ziel");
    fs::create_dir_all(home.join(".privat")).expect("Punkt-Ordner");
    fs::create_dir_all(&aussen).expect("Aussen");
    fs::write(home.join("datei.txt"), "keine Auswahl").expect("Datei");
    std::os::unix::fs::symlink(&ziel, home.join("verlinkt")).expect("Symlink innen");
    std::os::unix::fs::symlink(&aussen, home.join("nach-aussen")).expect("Symlink aussen");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = json_antwort(get_cookie(&server, &cookie, "/api/folders"));
    assert_eq!(antwort["display"], "~");
    assert_eq!(antwort["parent"], Value::Null);
    assert_eq!(antwort["selectable"], false);
    assert!(
        antwort["reason"].as_str().is_some_and(|r| !r.is_empty()),
        "{antwort:?}"
    );
    assert_eq!(antwort["truncated"], false);
    let eintraege = antwort["entries"].as_array().expect("Eintraege");
    let namen: Vec<&str> = eintraege
        .iter()
        .map(|eintrag| eintrag["name"].as_str().expect("Name"))
        .collect();
    assert!(namen.contains(&"Projekt"));
    assert!(namen.contains(&"target"));
    assert!(namen.contains(&"verlinkt"));
    assert!(!namen.contains(&".privat"));
    assert!(!namen.contains(&"daten"));
    assert!(!namen.contains(&"nach-aussen"));
    assert!(!namen.contains(&"datei.txt"));
    let sortiert = {
        let mut namen_sortiert = namen.clone();
        namen_sortiert.sort_by_key(|name| name.to_lowercase());
        namen_sortiert == namen
    };
    assert!(sortiert, "Eintraege nicht alphabetisch: {namen:?}");
    let projekt_eintrag = eintraege
        .iter()
        .find(|eintrag| eintrag["name"] == "Projekt")
        .expect("Projekt-Eintrag");
    assert_eq!(projekt_eintrag["git"], true);
    let verlinkt = eintraege
        .iter()
        .find(|eintrag| eintrag["name"] == "verlinkt")
        .expect("Symlink-Eintrag");
    assert_eq!(verlinkt["path"], serde_json::json!(ziel.to_string_lossy()));

    let projekt_url = format!("/api/folders?path={}", projekt.display());
    let projekt_antwort = json_antwort(get_cookie(&server, &cookie, &projekt_url));
    assert_eq!(projekt_antwort["display"], "~/Projekt");
    assert_eq!(
        projekt_antwort["parent"],
        serde_json::json!(home.to_string_lossy())
    );
    assert_eq!(projekt_antwort["selectable"], true);
    assert_eq!(projekt_antwort["reason"], Value::Null);

    let datei = home.join("datei.txt");
    let mit_parent = format!("{}/Projekt/../Projekt", home.display());
    for pfad in [
        aussen.to_string_lossy().into_owned(),
        home.join(".privat").to_string_lossy().into_owned(),
        home.join("fehlt").to_string_lossy().into_owned(),
        daten.to_string_lossy().into_owned(),
        datei.to_string_lossy().into_owned(),
        mit_parent,
    ] {
        let url = format!("/api/folders?path={pfad}");
        let antwort = get_cookie(&server, &cookie, &url);
        assert_eq!(antwort.status().as_u16(), 400, "Pfad {pfad}");
        assert_eq!(json_antwort(antwort)["error"], "Invalid directory");
    }
    server.stoppen();
}

#[test]
fn verzeichnisse_schneiden_bei_tausend_eintraegen_ab() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let viele = home.join("viele");
    fs::create_dir_all(&viele).expect("Viele");
    for index in 0..1001 {
        fs::create_dir(viele.join(format!("ordner-{index:04}"))).expect("Ordner");
    }
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/folders?path={}", viele.display()),
    ));
    assert_eq!(
        antwort["entries"].as_array().expect("Eintraege").len(),
        1000
    );
    assert_eq!(antwort["truncated"], true);
    server.stoppen();
}

/// Echtes HTTP mit einem isolierten Offline-Decoder. Ablehnungen dürfen weder den Decoder
/// ausführen noch Läufe erzeugen. Das Audit darf den erkannten Satz nicht enthalten.
#[test]
fn sprache_als_entwurf_prueft_sitzung_format_und_groessen() {
    let (temp, daten, _, home) = neues_umfeld();
    let modell = temp.path().join("modell.bin");
    fs::write(&modell, b"synthetisch").unwrap();
    let bin = temp.path().join("diktat");
    fs::write(
        &bin,
        r#"#!/usr/bin/python3
import pathlib, sys
pathlib.Path(sys.argv[sys.argv.index("-m") + 1]).with_suffix(".start").touch()
assert "-otxt" in sys.argv and sys.argv[sys.argv.index("-of") + 1] == "-"
samples = sys.stdin.buffer.read()
assert samples[:4] == b"RIFF" and len(samples) == 44 + 1920000
print("Sieben Kreidestifte")
"#,
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WHISPER_BIN", bin.to_str().unwrap()),
            ("KALNOR_WHISPER_MODEL", modell.to_str().unwrap()),
        ],
    );
    let cookie = anmelden(&server);
    let route = "/api/speech/transcribe";
    let senden = |cookie: &str, origin: &str, typ: &str, audio: &[u8]| {
        agent()
            .post(server.pfad_url(route))
            .header("Host", format!("kalnor.localhost:{}", server.port))
            .header("Cookie", cookie)
            .header("Origin", origin)
            .header("X-Kalnor", "1")
            .header("Content-Type", typ)
            .send(audio)
            .unwrap()
    };
    let origin = server.origin();
    let wav = kalnor::sprache::wav_aus_pcm(&[1, 2]).unwrap();
    for (cookie, ort, typ, bytes, status) in [
        ("", origin.as_str(), "audio/wav", wav.as_slice(), 401),
        (
            cookie.as_str(),
            "http://example.invalid",
            "audio/wav",
            wav.as_slice(),
            403,
        ),
        (
            &cookie,
            &origin,
            "application/json",
            br#"{"path":"/synthetisch"}"#.as_slice(),
            415,
        ),
        (
            &cookie,
            &origin,
            "audio/wav",
            b"/synthetisch".as_slice(),
            400,
        ),
    ] {
        let antwort = senden(cookie, ort, typ, bytes);
        assert_eq!(antwort.status().as_u16(), status);
        assert!(json_antwort(antwort)["error"].is_string());
    }
    let zu_lang = format!(
        "POST {route} HTTP/1.1\r\nHost: kalnor.localhost:{}\r\nCookie: {cookie}\r\nOrigin: {origin}\r\nX-Kalnor: 1\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        server.port,
        kalnor::sprache::MAX_WAV_BYTES + 1
    );
    assert_eq!(roh_anfrage(server.port, &zu_lang).0, 413);
    assert!(!modell.with_extension("start").exists());

    let max = kalnor::sprache::wav_aus_pcm(&vec![1; kalnor::sprache::MAX_PCM_BYTES]).unwrap();
    let antwort = senden(&cookie, &origin, "audio/wav", &max);
    assert_eq!(antwort.status().as_u16(), 200);
    assert_eq!(
        json_antwort(antwort),
        serde_json::json!({"text":"Sieben Kreidestifte"})
    );
    assert!(modell.with_extension("start").is_file());
    fs::remove_file(&modell).unwrap();
    let fehlt = senden(&cookie, &origin, "audio/wav", &wav);
    assert_eq!(fehlt.status().as_u16(), 503);
    assert!(!koerper(fehlt).contains(temp.path().to_str().unwrap()));
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, "/api/runs")),
        serde_json::json!([])
    );
    let audit = fs::read_to_string(audit_pfad(&daten)).unwrap();
    assert!(audit.contains("speech_transcribe"));
    assert!(!audit.contains("Sieben Kreidestifte"));
}

#[test]
fn request_body_ueber_64_kib_wird_abgelehnt() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let prompt = "x".repeat(70_000);
    let koerper_text = serde_json::json!({
        "backend": "claude",
        "cwd": cwd.to_string_lossy(),
        "prompt": prompt
    })
    .to_string();
    assert!(koerper_text.len() > 64 * 1024);
    let antwort = agent()
        .post(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .header("X-Kalnor", "1")
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .send(koerper_text.as_str())
        .expect("POST gross");
    assert_eq!(antwort.status().as_u16(), 413);
    server.stoppen();
}

#[test]
fn ungueltige_lauf_id_ergibt_400() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let detail = get_cookie(&server, &cookie, "/api/runs/ungueltig");
    assert_eq!(detail.status().as_u16(), 400, "GET Detail");

    let abbrechen = post_json(
        &server,
        &cookie,
        "/api/runs/ungueltig/cancel",
        serde_json::json!({}),
    );
    assert_eq!(abbrechen.status().as_u16(), 400, "POST abbrechen");
    server.stoppen();
}

/// `GET /api/runs/{id}/bilder/{n}`: nur mit Anmeldung, nur Nummern 1 bis 20 ohne Zusaetze, der
/// Content-Type folgt dem Inhalt der Datei (nie dem Namen), `nosniff` und CSP stehen dran; ein
/// Symlink, eine Datei ohne Bildinhalt und ein fehlendes Bild sind 404, eine ungueltige Lauf-ID 400.
#[test]
fn bildroute_liefert_nur_angemeldet_und_nur_gueltige_nummern() {
    use std::os::unix::fs::PermissionsExt;
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let run = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let ordner = daten.join("bilder").join(run);
    fs::create_dir_all(&ordner).expect("Ordner");
    fs::set_permissions(&ordner, fs::Permissions::from_mode(0o700)).expect("0700");
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(b"inhalt");
    fs::write(ordner.join("1.png"), &png).expect("Bild 1");
    // Name sagt png, Inhalt ist HTML: wird nie als Bild geliefert.
    fs::write(
        ordner.join("2.png"),
        "<html><script>alert(1)</script></html>",
    )
    .expect("Bild 2");
    // JPEG unter der Endung jpg: der Typ kommt aus dem Inhalt.
    fs::write(ordner.join("4.jpg"), b"\xff\xd8\xff\xe0jpeg").expect("Bild 4");
    let fremd = daten.join("fremd.png");
    fs::write(&fremd, &png).expect("fremd");
    std::os::unix::fs::symlink(&fremd, ordner.join("3.png")).expect("Symlink");
    let mut server = server_starten(&daten, &home, &[]);
    let pfad = |n: &str| format!("/api/runs/{run}/bilder/{n}");

    // Ohne Anmeldung nichts, auch nicht fuer eine vorhandene Datei.
    assert_eq!(get(&server, &pfad("1")).status().as_u16(), 401);

    let cookie = anmelden(&server);
    let mut antwort = get_cookie(&server, &cookie, &pfad("1"));
    assert_eq!(antwort.status().as_u16(), 200);
    let kopf = antwort.headers().clone();
    assert_eq!(kopf["content-type"], "image/png");
    assert_eq!(kopf["x-content-type-options"], "nosniff");
    assert_eq!(kopf["cache-control"], "no-store");
    assert!(
        kopf["content-security-policy"]
            .to_str()
            .expect("CSP")
            .contains("img-src 'self'")
    );
    assert_eq!(
        antwort.body_mut().read_to_vec().expect("Koerper"),
        png,
        "Bytes unveraendert"
    );
    let jpeg = get_cookie(&server, &cookie, &pfad("4"));
    assert_eq!(jpeg.status().as_u16(), 200);
    assert_eq!(jpeg.headers()["content-type"], "image/jpeg");

    // Kein Bildinhalt, Symlink, fehlend, Nummern ausserhalb und mit Zusaetzen: 404.
    for n in [
        "2", "3", "5", "0", "21", "01", "1.png", "-1", "%2e%2e", "..%2f1", "abc", "1%2f", "100",
    ] {
        let a = get_cookie(&server, &cookie, &pfad(n));
        assert_eq!(a.status().as_u16(), 404, "Nummer {n}");
        assert_ne!(
            a.headers()
                .get("content-type")
                .and_then(|w| w.to_str().ok()),
            Some("image/png"),
            "Nummer {n}"
        );
    }
    // Lauf-ID ungueltig: 400; fremder Lauf ohne Bilder: 404.
    let a = get_cookie(&server, &cookie, "/api/runs/ungueltig/bilder/1");
    assert_eq!(a.status().as_u16(), 400);
    let a = get_cookie(
        &server,
        &cookie,
        "/api/runs/run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/bilder/1",
    );
    assert_eq!(a.status().as_u16(), 404);
    // Nur lesend: POST auf die Route aendert nichts (405).
    let a = post_json(&server, &cookie, &pfad("1"), serde_json::json!({}));
    assert_eq!(a.status().as_u16(), 405);
    server.stoppen();
}
