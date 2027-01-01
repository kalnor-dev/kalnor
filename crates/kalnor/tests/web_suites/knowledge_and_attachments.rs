//! Integration test suite slice: `knowledge_and_attachments`.

use super::*;

// ---------- Gespraeche ohne Projekt (Allgemein) ----------

pub(super) fn allgemein_server(
    daten: &Path,
    home: &Path,
    argumente: &Path,
    extra: &[(&str, &str)],
) -> (Server, PathBuf) {
    let skript = home.join("fake-allgemein.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nprintf 'run: run_00000000000000000000000000000071\\n' >&2\nexit 0\n",
    );
    let mut env = vec![
        ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
        ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
    ];
    env.extend_from_slice(extra);
    (server_starten(daten, home, &env), skript)
}

#[test]
fn start_ohne_cwd_mit_none_legt_gespraechsordner_an() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let argumente = home.join("allgemein-argumente.txt");
    let (mut server, _skript) = allgemein_server(&daten, &home, &argumente, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","prompt":"Steuerfrage","access":"none"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let zeilen = argumente_zeilen(&argumente);
    assert!(zeilen_enthalten_paar(&zeilen, "--access", "none"));
    let wurzel = home.join("Kalnor").join("Allgemein");
    let eintraege: Vec<PathBuf> = fs::read_dir(&wurzel)
        .expect("Wurzel angelegt")
        .map(|e| e.expect("Eintrag").path())
        .collect();
    assert_eq!(eintraege.len(), 1, "{eintraege:?}");
    let ordner = fs::canonicalize(&eintraege[0]).expect("kanonisch");
    assert!(zeilen_enthalten_paar(
        &zeilen,
        "--cwd",
        &ordner.to_string_lossy()
    ));
    assert_eq!(modus(&ordner) & 0o777, 0o700);
    assert_eq!(modus(&wurzel) & 0o777, 0o700);
    let name = ordner.file_name().expect("Name").to_string_lossy();
    assert!(
        name.len() == "2026-11-22-abcdef".len() && name.as_bytes()[4] == b'-',
        "{name}"
    );
    // explizites null ist dasselbe wie fehlend
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":null,"prompt":"zweite","access":"none"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    assert_eq!(fs::read_dir(&wurzel).expect("Wurzel").count(), 2);
    server.stoppen();
}

#[test]
fn start_ohne_cwd_mit_standard_none_und_expliziten_stufen_erlaubt() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let argumente = home.join("allgemein-argumente.txt");
    let (mut server, _skript) = allgemein_server(&daten, &home, &argumente, &[]);
    let cookie = anmelden(&server);
    // Ohne access gilt sicherer Standard "none".
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","prompt":"hallo"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let zeilen = argumente_zeilen(&argumente);
    assert!(zeilen_enthalten_paar(&zeilen, "--access", "none"));
    // Explizite hoehere Stufen sind im isolierten Gespraechsordner zulaessig.
    for stufe in ["read", "write", "exec"] {
        let antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend":"claude","prompt":"hallo","access":stufe}),
        );
        assert_eq!(antwort.status().as_u16(), 202, "{stufe}");
        let zeilen = argumente_zeilen(&argumente);
        assert!(zeilen_enthalten_paar(&zeilen, "--access", stufe));
    }
    server.stoppen();
}

#[test]
fn allgemein_folgeauftrag_nutzt_denselben_ordner_und_bleibt_bei_none() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let argumente = home.join("allgemein-argumente.txt");
    let (mut server, _skript) = allgemein_server(&daten, &home, &argumente, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","prompt":"erste","access":"none"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let ordner = fs::read_dir(home.join("Kalnor").join("Allgemein"))
        .expect("Wurzel")
        .next()
        .expect("Ordner")
        .expect("Eintrag")
        .path();
    let ordner = fs::canonicalize(ordner).expect("kanonisch");

    let run_id = RunId::parse("run_00000000000000000000000000000072").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(
        &speicher,
        &run_id,
        "claude",
        Some("sess_cccccccccccccccccccccccccccccccc"),
        Some("claude-haiku-5-5"),
        &ordner,
    );
    drop(speicher);

    let liste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let eintrag = liste
        .as_array()
        .expect("Liste")
        .iter()
        .find(|e| e["run_id"] == run_id.as_str())
        .expect("Lauf in Liste");
    assert_eq!(eintrag["cwd_display"], "Allgemein");
    assert_eq!(eintrag["general"], true);
    // Der Ordner taucht nicht unter den zuletzt benutzten Arbeitsordnern auf.
    let zuletzt = json_antwort(get_cookie(&server, &cookie, "/api/folders/recent"));
    assert!(zuletzt.as_array().expect("Liste").is_empty(), "{zuletzt}");

    let folge = format!("/api/runs/{}/follow-up", run_id.as_str());
    // Explizite Stufen sind im isolierten Gespraechsordner erlaubt.
    for stufe in ["read", "write", "exec"] {
        let antwort = post_json(
            &server,
            &cookie,
            &folge,
            serde_json::json!({"prompt":"zweiter","access":stufe}),
        );
        assert_eq!(antwort.status().as_u16(), 202, "{stufe}");
        let zeilen = argumente_zeilen(&argumente);
        assert!(zeilen_enthalten_paar(&zeilen, "--access", stufe));
        assert!(zeilen_enthalten_paar(
            &zeilen,
            "--cwd",
            &ordner.to_string_lossy()
        ));
    }

    // ohne Angabe gilt none (nicht read)
    let antwort = post_json(
        &server,
        &cookie,
        &folge,
        serde_json::json!({"prompt":"zweiter"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let zeilen = argumente_zeilen(&argumente);
    assert!(zeilen_enthalten_paar(&zeilen, "--access", "none"));
    assert!(zeilen_enthalten_paar(
        &zeilen,
        "--cwd",
        &ordner.to_string_lossy()
    ));
    assert!(zeilen_enthalten_paar(&zeilen, "--follows", run_id.as_str()));
    server.stoppen();
}

#[test]
fn allgemein_ort_in_geschuetztem_pfad_wird_abgelehnt() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let konfig = home.join("konfig");
    fs::create_dir_all(&konfig).expect("konfig");
    // Wurzel liegt im Konfigurationsordner; "~/" steht fuer HOME.
    fs::write(
        konfig.join("web.v1.json"),
        r#"{"general_dir": "~/konfig/allgemein"}"#,
    )
    .expect("web.v1.json");
    let argumente = home.join("allgemein-argumente.txt");
    let konfig_text = konfig.to_string_lossy().into_owned();
    let (mut server, _skript) = allgemein_server(
        &daten,
        &home,
        &argumente,
        &[("KALNOR_CONFIG", konfig_text.as_str())],
    );
    let cookie = anmelden(&server);
    let mut antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","prompt":"hallo","access":"none"}),
    );
    assert_eq!(antwort.status().as_u16(), 400);
    let text = antwort.body_mut().read_to_string().expect("Koerper");
    assert!(text.contains("protected data"), "{text}");
    assert!(!konfig.join("allgemein").exists());
    assert!(!argumente.exists());
    server.stoppen();
}

#[test]
fn allgemein_ort_ist_ueber_web_v1_json_konfigurierbar() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let konfig = home.join(".config").join("kalnor");
    fs::create_dir_all(&konfig).expect("konfig");
    fs::write(
        konfig.join("web.v1.json"),
        r#"{"general_dir": "~/Gespraeche"}"#,
    )
    .expect("web.v1.json");
    let argumente = home.join("allgemein-argumente.txt");
    let (mut server, _skript) = allgemein_server(&daten, &home, &argumente, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","prompt":"hallo","access":"none"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    assert_eq!(
        fs::read_dir(home.join("Gespraeche"))
            .expect("Wurzel")
            .count(),
        1
    );
    assert!(!home.join("Kalnor").exists());
    server.stoppen();
}

/// Recherche im eigenen Browser ohne Projekt: Standard aus, nur ueber die Einstellung, nur
/// Allgemein mit none, nie mit Anhaengen, nie mit anderen Werkzeugen, nur claude und codex.
#[test]
fn recherche_ohne_projekt_ist_standardmaessig_aus_und_folgt_den_regeln() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let schreibe = |pfad: PathBuf, text: String| {
        fs::create_dir_all(pfad.parent().expect("Elternordner")).expect("Ordner");
        fs::write(pfad, text).expect("Datei");
    };
    schreibe(
        home.join("wissen/ai/environment.json"),
        serde_json::json!({
            "repo_basis": home.join("repos"),
            "mcp": [{"name": "playwrightIsolated", "agents": ["native"], "profile": ["desktop"],
                     "transport": "stdio", "command": "false", "hinweis": "Eigener Browser."}]
        })
        .to_string(),
    );
    schreibe(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({
            "registry": home.join("wissen/ai/environment.json"),
            "profile": "desktop",
            "servers": {"playwrightIsolated": {"provides_private": false, "provides_untrusted": true, "can_send": true}}
        })
        .to_string(),
    );
    // Vorhandene Felder der Konfiguration bleiben beim Umschalten erhalten.
    let web_konfig = home.join(".config/kalnor/web.v1.json");
    fs::write(&web_konfig, r#"{"general_dir": "~/Gespraeche"}"#).expect("web.v1.json");
    let argumente = home.join("allgemein-argumente.txt");
    let (mut server, _skript) = allgemein_server(&daten, &home, &argumente, &[]);
    let cookie = anmelden(&server);
    let start = |extra: Value| {
        let mut wert = serde_json::json!({"backend":"claude","prompt":"Was steht auf https://example.com?","access":"none","research_browser":true});
        for (k, v) in extra.as_object().expect("Objekt") {
            if v.is_null() {
                wert.as_object_mut().expect("Objekt").remove(k);
            } else {
                wert[k] = v.clone();
            }
        }
        post_json(&server, &cookie, "/api/runs", wert)
    };
    // Standard aus: abgelehnt, nichts gestartet, kein Gespraechsordner.
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, "/api/settings/research"))["enabled"],
        false
    );
    let aus = start(serde_json::json!({}));
    assert_eq!(aus.status().as_u16(), 403);
    assert!(koerper(aus).contains("disabled"));
    assert!(!argumente.exists() && !home.join("Gespraeche").exists());
    // Umschalten: nur mit X-Kalnor/Origin, strenges Formular, Audit; general_dir bleibt.
    let ohne_origin = post_json_ohne_origin(&server, &cookie, "/api/settings/research");
    assert_eq!(ohne_origin.status().as_u16(), 403);
    let fremd = post_json(
        &server,
        &cookie,
        "/api/settings/research",
        serde_json::json!({"enabled": true, "x": 1}),
    );
    assert_eq!(fremd.status().as_u16(), 400);
    let an = post_json(
        &server,
        &cookie,
        "/api/settings/research",
        serde_json::json!({"enabled": true}),
    );
    assert_eq!(an.status().as_u16(), 200);
    let gespeichert: Value =
        serde_json::from_str(&fs::read_to_string(&web_konfig).expect("lesen")).expect("JSON");
    assert_eq!(gespeichert["general_dir"], "~/Gespraeche");
    assert_eq!(gespeichert["recherche_ohne_projekt"], true);
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, "/api/settings/research"))["enabled"],
        true
    );
    let audit = warte_auf_audit(&daten, "research_without_project_set");
    assert!(audit.contains("\"enabled\":\"true\""), "{audit}");
    // An: Start mit --research-browser, none, ohne --mcp.
    let ok = start(serde_json::json!({}));
    assert_eq!(ok.status().as_u16(), 202, "{}", koerper(ok));
    let zeilen = argumente_zeilen(&argumente);
    assert!(
        zeilen.contains(&"--research-browser".to_owned()),
        "{zeilen:?}"
    );
    assert!(zeilen_enthalten_paar(&zeilen, "--access", "none"));
    assert!(!zeilen.contains(&"--mcp".to_owned()) && !zeilen.contains(&"--mcp-write".to_owned()));
    fs::remove_file(&argumente).expect("Argumente");
    // Abgelehnt: Anhaenge, Projekt, andere Werkzeuge, Backend ohne Gateway, Zugriff ueber none.
    let anhang =
        start(serde_json::json!({"attachments": ["att_00000000000000000000000000000001"]}));
    assert_eq!(anhang.status().as_u16(), 400);
    assert!(koerper(anhang).contains("Attachments and browser research"));
    let projekt = start(serde_json::json!({"cwd": cwd}));
    assert_eq!(projekt.status().as_u16(), 400);
    assert!(koerper(projekt).contains("without a project"));
    let werkzeug = start(serde_json::json!({"mcp": ["playwrightIsolated"]}));
    assert_eq!(werkzeug.status().as_u16(), 400);
    let skills = start(serde_json::json!({"skills": "all"}));
    assert_eq!(skills.status().as_u16(), 400);
    let provider = start(serde_json::json!({"backend": "deepseek"}));
    assert_eq!(provider.status().as_u16(), 400);
    assert!(koerper(provider).contains("claude and codex"));
    let lesen = start(serde_json::json!({"access": "read", "cwd": null}));
    assert_eq!(lesen.status().as_u16(), 400);
    // none bleibt ohne Recherche keine Werkzeuge, auch bei eingeschalteter Einstellung.
    let server_bei_none = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","prompt":"x","access":"none","mcp":["playwrightIsolated"]}),
    );
    assert_eq!(server_bei_none.status().as_u16(), 400);
    assert!(koerper(server_bei_none).contains("none means no tools"));
    assert!(!argumente.exists());
    // Wieder aus: abgelehnt wie zu Beginn.
    let aus_wieder = post_json(
        &server,
        &cookie,
        "/api/settings/research",
        serde_json::json!({"enabled": false}),
    );
    assert_eq!(aus_wieder.status().as_u16(), 200);
    assert_eq!(start(serde_json::json!({})).status().as_u16(), 403);
    server.stoppen();
}

/// Folgeauftraege: Recherche wird vom Vorlauf geerbt (nur wenn die Einstellung noch an ist), nie
/// mit Anhaengen, nie mitten im Gespraech eingeschaltet.
#[test]
fn recherche_folgeauftrag_erbt_nur_vom_vorlauf_und_nie_mit_anhaengen() {
    // Nicht unter /tmp: der Broker (claude) verlangt einen Datenordner ausserhalb davon.
    let verzeichnis = tempfile::Builder::new()
        .prefix("rf")
        .tempdir_in(tmp_basis_ausserhalb_tmp())
        .expect("Tempdir");
    let wurzel = fs::canonicalize(verzeichnis.path()).expect("kanonisch");
    let home = wurzel.join("home");
    let daten = wurzel.join("daten");
    fs::create_dir_all(&home).expect("home");
    let schreibe = |pfad: PathBuf, text: String| {
        fs::create_dir_all(pfad.parent().expect("Elternordner")).expect("Ordner");
        fs::write(pfad, text).expect("Datei");
    };
    schreibe(
        home.join("wissen/ai/environment.json"),
        serde_json::json!({"repo_basis": home.join("repos"), "mcp": [{"name": "playwrightIsolated",
            "agents": ["native"], "profile": ["desktop"], "transport": "stdio", "command": "false"}]})
        .to_string(),
    );
    schreibe(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({"registry": home.join("wissen/ai/environment.json"), "profile": "desktop",
            "servers": {"playwrightIsolated": {"provides_private": false, "provides_untrusted": true, "can_send": true}}})
        .to_string(),
    );
    let web_konfig = home.join(".config/kalnor/web.v1.json");
    fs::write(&web_konfig, r#"{"recherche_ohne_projekt": true}"#).expect("web.v1.json");
    let argumente = home.join("allgemein-argumente.txt");
    let (mut server, _skript) = allgemein_server(&daten, &home, &argumente, &[]);
    let cookie = anmelden(&server);
    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","prompt":"erste","access":"none"}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let ordner = fs::canonicalize(
        fs::read_dir(home.join("Kalnor").join("Allgemein"))
            .expect("Wurzel")
            .next()
            .expect("Ordner")
            .expect("Eintrag")
            .path(),
    )
    .expect("kanonisch");
    let mit = RunId::parse("run_00000000000000000000000000000081").expect("RunId");
    let ohne = RunId::parse("run_00000000000000000000000000000082").expect("RunId");
    let speicher = ledger_direkt(&daten);
    for (id, mcp) in [
        (&mit, Some(vec!["playwrightIsolated".to_owned()])),
        (&ohne, None),
    ] {
        speicher.anlegen(id).expect("anlegen");
        lauf_in_zustand(&speicher, id, "succeeded");
        run_started_mit_mcp(
            &speicher,
            id,
            "claude",
            Some("sess_dddddddddddddddddddddddddddddddd"),
            Some("claude-haiku-5-5"),
            &ordner,
            mcp,
        );
    }
    drop(speicher);
    let folge = |id: &RunId, body: Value| {
        post_json(
            &server,
            &cookie,
            &format!("/api/runs/{}/follow-up", id.as_str()),
            body,
        )
    };
    let hat_flag = || {
        let ja = argumente_zeilen(&argumente).contains(&"--research-browser".to_owned());
        fs::remove_file(&argumente).expect("Argumente");
        ja
    };
    // Geerbt (Einstellung an): ohne Angabe und mit true; mit false aus.
    let erste = folge(&mit, serde_json::json!({"prompt": "zweiter"}));
    assert_eq!(erste.status().as_u16(), 202, "{}", koerper(erste));
    assert!(hat_flag());
    assert_eq!(
        folge(
            &mit,
            serde_json::json!({"prompt": "zweiter", "research_browser": false})
        )
        .status()
        .as_u16(),
        202
    );
    assert!(!hat_flag());
    // Mit Anhang: abgelehnt, klare Meldung.
    let anhang = folge(
        &mit,
        serde_json::json!({"prompt": "z", "attachments": ["att_00000000000000000000000000000001"]}),
    );
    assert_eq!(anhang.status().as_u16(), 400);
    assert!(koerper(anhang).contains("Attachments and browser research"));
    assert!(!argumente.exists());
    // Mitten im Gespraech (Vorlauf ohne Recherche) einschalten: abgelehnt; ohne Angabe: kein Browser.
    let mitten = folge(
        &ohne,
        serde_json::json!({"prompt": "z", "research_browser": true}),
    );
    assert_eq!(mitten.status().as_u16(), 400);
    assert!(koerper(mitten).contains("when starting"));
    assert_eq!(
        folge(&ohne, serde_json::json!({"prompt": "z"}))
            .status()
            .as_u16(),
        202
    );
    assert!(!hat_flag());
    // Einstellung inzwischen aus: der Folgeauftrag bekommt keinen Browser.
    fs::write(&web_konfig, r#"{"recherche_ohne_projekt": false}"#).expect("web.v1.json");
    assert_eq!(
        folge(&mit, serde_json::json!({"prompt": "z"}))
            .status()
            .as_u16(),
        202
    );
    assert!(!hat_flag());
    server.stoppen();
}

// ---------------------------------------------------------------------------
// Anhaenge (POST /api/attachments, "attachments" am Auftrag)
// ---------------------------------------------------------------------------

pub(super) fn anhang_hochladen(
    server: &Server,
    cookie: &str,
    name: &str,
    bytes: &[u8],
) -> HttpResponse {
    let kodiert: String = name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    agent()
        .post(server.pfad_url("/api/attachments").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie)
        .header("X-Kalnor", "1")
        .header("Origin", server.origin().as_str())
        .header("X-Kalnor-Name", kodiert.as_str())
        .header("Content-Type", "application/octet-stream")
        .send(bytes)
        .expect("POST Anhang")
}

/// Kleine gueltige PDF mit einer Textzeile (Offsets der Xref-Tabelle berechnet).
fn test_pdf(text: &str) -> Vec<u8> {
    let inhalt = format!("BT /F1 18 Tf 20 100 Td ({text}) Tj ET");
    let objekte = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{inhalt}\nendstream", inhalt.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    let mut pdf = String::from("%PDF-1.4\n");
    let mut stellen = Vec::new();
    for (i, objekt) in objekte.iter().enumerate() {
        stellen.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{objekt}\nendobj\n", i + 1));
    }
    let xref = pdf.len();
    pdf.push_str(&format!(
        "xref\n0 {}\n0000000000 65535 f \n",
        objekte.len() + 1
    ));
    for stelle in &stellen {
        pdf.push_str(&format!("{stelle:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objekte.len() + 1
    ));
    pdf.into_bytes()
}

fn pdftotext_vorhanden() -> bool {
    std::env::var_os("PATH").is_some_and(|pfade| {
        std::env::split_paths(&pfade).any(|dir| dir.join("pdftotext").is_file())
    })
}

#[test]
fn anhang_upload_text_pdf_und_ablehnungen() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    // Ohne X-Kalnor-Header: 403 wie bei jedem POST.
    let ohne = agent()
        .post(server.pfad_url("/api/attachments").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .send("x")
        .expect("POST");
    assert_eq!(ohne.status().as_u16(), 403);

    // Text mit Umlaut und CRLF; Name prozentkodiert, Pfadanteile fallen weg.
    let antwort = anhang_hochladen(
        &server,
        &cookie,
        "../Kontoauszug März.csv",
        "Datum;Betrag\r\n01.03.;12,50\r\n".as_bytes(),
    );
    assert_eq!(antwort.status().as_u16(), 200);
    let meta = json_antwort(antwort);
    assert_eq!(meta["name"], "Kontoauszug März.csv");
    assert_eq!(meta["chars"], 26);
    assert!(
        meta["preview"]
            .as_str()
            .expect("Vorschau")
            .starts_with("Datum;Betrag\n01.03.;12,50")
    );
    let id = meta["id"].as_str().expect("id").to_owned();
    assert_eq!(id.len(), 32);
    let ordner = daten.join("anhaenge");
    assert_eq!(modus(&ordner.join(format!("{id}.orig"))), 0o600);
    assert_eq!(modus(&ordner.join(format!("{id}.json"))), 0o600);
    assert_eq!(modus(&ordner), 0o700);

    // Verwerfen loescht beide Dateien; ungueltige Kennung ist 400.
    let weg = post_json(
        &server,
        &cookie,
        &format!("/api/attachments/{id}/remove"),
        serde_json::json!({}),
    );
    assert_eq!(weg.status().as_u16(), 200);
    assert!(!ordner.join(format!("{id}.orig")).exists());
    assert!(!ordner.join(format!("{id}.json")).exists());
    let kaputt = post_json(
        &server,
        &cookie,
        "/api/attachments/../remove",
        serde_json::json!({}),
    );
    assert!(kaputt.status().as_u16() >= 400);

    // PDF: Text kommt ueber pdftotext.
    if pdftotext_vorhanden() {
        let antwort = anhang_hochladen(
            &server,
            &cookie,
            "Bescheid.pdf",
            &test_pdf("Erbschein Aktenzeichen 4711"),
        );
        assert_eq!(antwort.status().as_u16(), 200);
        let meta = json_antwort(antwort);
        assert!(
            meta["preview"]
                .as_str()
                .expect("Vorschau")
                .contains("Erbschein Aktenzeichen 4711"),
            "{meta}"
        );
        assert_eq!(meta["name"], "Bescheid.pdf");
        let kaputt = anhang_hochladen(&server, &cookie, "kaputt.pdf", b"das ist kein pdf");
        assert_eq!(kaputt.status().as_u16(), 415);
    } else {
        eprintln!("pdftotext fehlt: PDF-Teil uebersprungen");
    }

    // Kaputte Bilder (400), nicht unterstuetzte Formate (415), Binaerdaten, kein UTF-8, leer.
    let bild = anhang_hochladen(&server, &cookie, "foto.png", b"\x89PNG\r\n\x1a\nxxxx");
    assert_eq!(bild.status().as_u16(), 400);
    // Ein getarntes kaputtes Bild mit Textendung wird am Inhalt erkannt und abgelehnt.
    let getarnt = anhang_hochladen(&server, &cookie, "foto.txt", b"\xFF\xD8\xFF\xE0xxxx");
    assert_eq!(getarnt.status().as_u16(), 400);
    assert_eq!(
        anhang_hochladen(&server, &cookie, "vektor.svg", b"<svg></svg>")
            .status()
            .as_u16(),
        415
    );
    assert_eq!(
        anhang_hochladen(&server, &cookie, "prog.exe", b"MZ")
            .status()
            .as_u16(),
        415
    );
    assert_eq!(
        anhang_hochladen(&server, &cookie, "a.txt", b"\xFF\xFEabc")
            .status()
            .as_u16(),
        400
    );
    assert_eq!(
        anhang_hochladen(&server, &cookie, "a.txt", b"a\0b")
            .status()
            .as_u16(),
        400
    );
    assert_eq!(
        anhang_hochladen(&server, &cookie, "a.txt", b"")
            .status()
            .as_u16(),
        400
    );
    // Zu gross: 10 MB + 1 Byte (Content-Length-Pruefung der Schutzschicht).
    let roh = format!(
        "POST /api/attachments HTTP/1.1\r\nHost: kalnor.localhost:{}\r\nCookie: {cookie}\r\nX-Kalnor: 1\r\nOrigin: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        server.port,
        server.origin(),
        10 * 1024 * 1024 + 1
    );
    assert_eq!(roh_antwort(server.port, &roh).0, 413);
    // Genau 10 MB sind erlaubt, scheitern aber an der Textgrenze des Auftrags (200000 Zeichen).
    let genau = vec![b'a'; 10 * 1024 * 1024];
    let antwort = anhang_hochladen(&server, &cookie, "genau.txt", &genau);
    assert_eq!(antwort.status().as_u16(), 400);
    assert!(
        json_antwort(antwort)["error"]
            .as_str()
            .expect("Fehler")
            .contains("too long")
    );
    server.stoppen();
}

#[test]
fn auftrag_mit_anhang_geht_per_stdin_und_wird_verbraucht() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let argumente = home.join("argumente.txt");
    let eingabe = home.join("stdin.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\ncat > \"$FAKE_STDIN\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
            ("FAKE_STDIN", eingabe.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);
    let hoch = |name: &str, text: &str| {
        json_antwort(anhang_hochladen(&server, &cookie, name, text.as_bytes()))["id"]
            .as_str()
            .expect("id")
            .to_owned()
    };
    let a = hoch("bescheid.txt", "Erbschein vom 4. März");
    let b = hoch("notiz.md", "# Notiz\nGeheimzahl 8842");

    let antwort = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"Fasse zusammen","access":"none","attachments":[a, b]}),
    );
    assert_eq!(antwort.status().as_u16(), 202);
    let stdin = fs::read_to_string(&eingabe).expect("stdin");
    assert!(
        stdin.starts_with(
            "Fasse zusammen\n\n--- KALNOR-ANHAENGE [\"bescheid.txt\",\"notiz.md\"] ---"
        ),
        "{stdin}"
    );
    assert!(stdin.contains("[Anhang 1: bescheid.txt]\nErbschein vom 4. März\n[Ende Anhang 1]"));
    assert!(stdin.contains("[Anhang 2: notiz.md]\n# Notiz\nGeheimzahl 8842\n[Ende Anhang 2]"));
    assert!(stdin.ends_with("--- ENDE KALNOR-ANHAENGE ---"));
    // Der Inhalt steht nicht in der Argumentliste.
    let args = fs::read_to_string(&argumente).expect("Argumente");
    assert!(args.lines().any(|z| z == "--prompt-stdin"));
    assert!(
        !args.contains("Geheimzahl") && !args.contains("Fasse zusammen"),
        "{args}"
    );
    // Verbraucht: ein zweiter Auftrag mit derselben Kennung scheitert.
    let nochmal = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"x","access":"none","attachments":[a]}),
    );
    assert_eq!(nochmal.status().as_u16(), 400);
    assert!(
        json_antwort(nochmal)["error"]
            .as_str()
            .expect("Fehler")
            .contains("unknown or expired")
    );

    // Ohne Anhaenge bleibt der Prompt ein Argument nach "--".
    let ohne = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"nur Text","access":"none"}),
    );
    assert_eq!(ohne.status().as_u16(), 202);
    let args = fs::read_to_string(&argumente).expect("Argumente");
    assert!(args.lines().any(|z| z == "nur Text") && !args.contains("--prompt-stdin"));
    server.stoppen();
}

#[test]
fn anhaenge_grenzen_und_externe_bestaetigung() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\ncat > /dev/null\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad"))],
    );
    let cookie = anmelden(&server);
    let hoch = |name: &str, text: &str| {
        json_antwort(anhang_hochladen(&server, &cookie, name, text.as_bytes()))["id"]
            .as_str()
            .expect("id")
            .to_owned()
    };
    let fehler = |antwort: HttpResponse| {
        assert_eq!(antwort.status().as_u16(), 400);
        json_antwort(antwort)["error"]
            .as_str()
            .expect("Fehler")
            .to_owned()
    };
    // 3 x 100000 Zeichen: je Datei erlaubt, zusammen ueber 200000.
    let block = "a".repeat(100_000);
    let ids: Vec<String> = (0..3).map(|i| hoch(&format!("t{i}.txt"), &block)).collect();
    let meldung = fehler(post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"deepseek","cwd":cwd,"prompt":"x","access":"none","attachments":ids,"attachments_external_ok":true}),
    ));
    assert!(meldung.contains("total 300000 characters"), "{meldung}");
    // Zwei davon: 200000 Zeichen gehen bei Providern, nicht bei claude (Argumentgrenze).
    let zwei = &ids[..2];
    let meldung = fehler(post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"x","access":"none","attachments":zwei}),
    ));
    assert!(meldung.contains("command line"), "{meldung}");
    // Extern ohne Bestaetigung: 400; mit Bestaetigung geht es.
    let klein = hoch("k.txt", "klein");
    let meldung = fehler(post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"deepseek","cwd":cwd,"prompt":"x","access":"none","attachments":[klein]}),
    ));
    assert!(
        meldung.contains("external API") && meldung.contains("deepseek"),
        "{meldung}"
    );
    let ok = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"deepseek","cwd":cwd,"prompt":"x","access":"none","attachments":[klein],"attachments_external_ok":true}),
    );
    assert_eq!(ok.status().as_u16(), 202);
    // Doppelte und ungueltige Kennungen.
    let dopp = hoch("d.txt", "d");
    fehler(post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"x","access":"none","attachments":[dopp, dopp]}),
    ));
    fehler(post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"claude","cwd":cwd,"prompt":"x","access":"none","attachments":["../../etc/passwd"]}),
    ));
    server.stoppen();
}

pub(super) fn test_png_mit_meta() -> Vec<u8> {
    let chunk = |typ: &[u8; 4], daten: &[u8]| -> Vec<u8> {
        let mut c = Vec::with_capacity(12 + daten.len());
        c.extend_from_slice(&(daten.len() as u32).to_be_bytes());
        c.extend_from_slice(typ);
        c.extend_from_slice(daten);
        c.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
        c
    };
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend(chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]));
    png.extend(chunk(b"tEXt", b"Comment\0GeheimeMeta"));
    png.extend(chunk(b"IDAT", b"abc"));
    png.extend(chunk(b"IEND", b""));
    png
}

#[test]
fn anhang_bild_upload_preview_und_vision_pruefung() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let eingabe = home.join("stdin.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\ncat > \"$FAKE_STDIN\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_STDIN", eingabe.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);

    // 1. Upload gueltiges PNG mit tEXt-Metadaten -> 200, Metadaten entfernt.
    let png = test_png_mit_meta();
    let antwort = anhang_hochladen(&server, &cookie, "foto.png", &png);
    assert_eq!(antwort.status().as_u16(), 200);
    let meta = json_antwort(antwort);
    assert_eq!(meta["kind"], "image");
    assert_eq!(meta["mime"], "image/png");
    let id = meta["id"].as_str().expect("id").to_owned();
    let preview_url = meta["preview_url"]
        .as_str()
        .expect("preview_url")
        .to_owned();
    assert_eq!(preview_url, format!("/api/attachments/{id}/file"));

    let gespeicherte_bytes = fs::read(daten.join("anhaenge").join(format!("{id}.orig"))).unwrap();
    assert!(!gespeicherte_bytes.windows(11).any(|w| w == b"GeheimeMeta"));
    assert_eq!(
        modus(&daten.join("anhaenge").join(format!("{id}.orig"))),
        0o600
    );

    // 2. Preview-Route: unauth -> 401, invalid id -> 400, unbekannt -> 404, gueltig -> 200 + Header.
    let ohne_cookie = agent()
        .get(server.pfad_url(&preview_url).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .call()
        .expect("GET");
    assert_eq!(ohne_cookie.status().as_u16(), 401);

    let ungueltig = get_cookie(&server, &cookie, "/api/attachments/bad/file");
    assert_eq!(ungueltig.status().as_u16(), 400);

    let fehlt = get_cookie(
        &server,
        &cookie,
        "/api/attachments/00000000000000000000000000000000/file",
    );
    assert_eq!(fehlt.status().as_u16(), 404);

    let vorschau = get_cookie(&server, &cookie, &preview_url);
    assert_eq!(vorschau.status().as_u16(), 200);
    assert_eq!(antwort_kopf(&vorschau, "content-type"), "image/png");
    assert_eq!(antwort_kopf(&vorschau, "x-content-type-options"), "nosniff");
    assert_eq!(antwort_kopf(&vorschau, "content-disposition"), "inline");
    assert_eq!(antwort_kopf(&vorschau, "cache-control"), "no-store");
    assert_eq!(
        antwort_kopf(&vorschau, "cross-origin-resource-policy"),
        "same-origin"
    );
    let mut koerper = vorschau.into_body();
    assert_eq!(koerper.read_to_vec().unwrap(), gespeicherte_bytes);

    // 3. BMP und > 5 MiB Bild werden abgelehnt.
    let mut bmp = b"BM".to_vec();
    bmp.extend_from_slice(&[0u8; 20]);
    assert_eq!(
        anhang_hochladen(&server, &cookie, "bild.bmp", &bmp)
            .status()
            .as_u16(),
        415
    );
    let mut gross_png = png.clone();
    gross_png.resize(5 * 1024 * 1024 + 1, 0);
    assert_eq!(
        anhang_hochladen(&server, &cookie, "gross.png", &gross_png)
            .status()
            .as_u16(),
        413
    );

    // 4. GET /api/backends liefert vision-Flags.
    let backends = json_antwort(get_cookie(&server, &cookie, "/api/backends"));
    let ds = backends
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == "deepseek")
        .unwrap();
    let ds_flash = ds["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "deepseek-flash")
        .unwrap();
    let ds_pro = ds["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "deepseek-v4-pro")
        .unwrap();
    assert_eq!(ds_flash["vision"], true);
    assert_eq!(ds_pro["vision"], false);

    // 5. Externer Anbieter braucht auch fuer reine Bildanhaenge Bestaetigung.
    let ohne_best = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"deepseek","model":"deepseek-flash","cwd":cwd,"prompt":"Beschreibe","access":"none","attachments":[id]}),
    );
    assert_eq!(ohne_best.status().as_u16(), 400);
    assert_eq!(
        json_antwort(ohne_best)["reason"],
        "external_confirm_required"
    );

    // 6. Modell ohne Vision lehnt Bildanhang ab.
    let ohne_vision = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"deepseek","model":"deepseek-v4-pro","cwd":cwd,"prompt":"Beschreibe","access":"none","attachments":[id],"attachments_external_ok":true}),
    );
    assert_eq!(ohne_vision.status().as_u16(), 400);
    assert_eq!(
        json_antwort(ohne_vision)["error"],
        "The selected model does not support images."
    );

    // 7. Modell mit Vision + Bestaetigung -> 202, Bild nicht als Text im Prompt.
    let ok = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"deepseek","model":"deepseek-flash","cwd":cwd,"prompt":"Beschreibe","access":"none","attachments":[id],"attachments_external_ok":true}),
    );
    assert_eq!(ok.status().as_u16(), 202);
    let stdin = fs::read_to_string(&eingabe).unwrap();
    assert!(stdin.starts_with("Beschreibe\n\n--- KALNOR-ANHAENGE [\"foto.png\"] ---"));
    assert!(!stdin.contains("[Anhang 1:"));
    // Verbraucht: Preview danach 404.
    assert_eq!(
        get_cookie(&server, &cookie, &preview_url).status().as_u16(),
        404
    );

    server.stoppen();
}

// ---------- Wissen (Stufe A, nur lesend) ----------

/// Fake-Wissens-Repo unter `home/wissen` samt `catalog.v1.json`; liefert die Wurzel.
fn wissen_repo(home: &Path) -> PathBuf {
    let wurzel = home.join("wissen");
    let schreibe = |rel: &str, text: &str| {
        let pfad = wurzel.join(rel);
        fs::create_dir_all(pfad.parent().expect("Elternordner")).expect("Ordner");
        fs::write(pfad, text).expect("Datei");
    };
    schreibe("ai/environment.json", "{\"mcp\":[]}");
    schreibe(
        "private/projekte/homelab-plan.md",
        "---\ntitle: \"Homelab: Plan\"\ntype: projekt\nstatus: active\nupdated: 2026-11-18\nverified: true\ntags: [homelab, docker]\n---\n# Homelab\nSiehe [[logs-begrenzen]].\n",
    );
    schreibe(
        "private/wissen/logs-begrenzen.md",
        "---\ntitle: Logs begrenzen\ntype: wissen\nstatus: draft\nupdated: 2026-11-10\nverified: false\ntags: [homelab, logs]\n---\nSetze max-size im Compose-Dienst.\nToken ghp_abcdefghijklmnopqrstuvwxyz0123456789ABCD gehoert nie hierher.\n\n> KONFLIKT (2026-11-18):\n> A sagt 30 s.\n",
    );
    schreibe(
        "work/wissen/proxy.md",
        "---\ntitle: Proxy im Buero\ntype: wissen\nstatus: active\nupdated: 2026-10-20\nprojekt: Buero\n---\nNur Port 443.\n",
    );
    schreibe(
        "public/wissen/oeffentlich.md",
        "---\ntitle: Oeffentliche Notiz\ntype: wissen\nstatus: active\nupdated: 2026-07-02\nverified: true\n---\nLogs nennen nie Werte.\n",
    );
    schreibe(
        "private/archiv/alt.md",
        "---\ntitle: Alt\ntype: wissen\nstatus: deprecated\nupdated: 2026-09-01\n---\nLogs frueher im Archiv.\n",
    );
    schreibe("private/daily/2026-11-21.md", "# Daily\nLogs besprochen.\n");
    schreibe(
        "private/secrets/key.md",
        "---\ntitle: Geheim\n---\ngeheim-logs\n",
    );
    schreibe("private/_meta/x.md", "---\ntitle: Meta\n---\nmeta-logs\n");
    schreibe("private/INDEX.md", "# Index\nindex-logs\n");
    schreibe("private/pflege-log.md", "# Pflege\npflege-logs\n");
    schreibe("private/wissen/notiz.txt", "logs-txt");
    schreibe(
        "private/wissen/.versteckt.md",
        "---\ntitle: V\n---\nversteckt-logs\n",
    );
    std::os::unix::fs::symlink("/etc/hostname", wurzel.join("private/wissen/link.md"))
        .expect("Symlink");
    let aussen = home.join("aussen");
    fs::create_dir_all(&aussen).expect("aussen");
    fs::write(
        aussen.join("draussen.md"),
        "---\ntitle: Draussen\n---\naussen-logs\n",
    )
    .expect("aussen");
    std::os::unix::fs::symlink(&aussen, wurzel.join("private/wissen/ordnerlink")).expect("Symlink");
    fs::create_dir_all(home.join(".config/kalnor")).expect("Konfig");
    fs::write(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({"registry": wurzel.join("ai/environment.json")}).to_string(),
    )
    .expect("catalog");
    wurzel
}

#[test]
fn wissen_liste_notiz_und_suche_lesen_nur() {
    let (_verz, daten, _cwd, home) = neues_umfeld();
    wissen_repo(&home);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let liste = json_antwort(get_cookie(&server, &cookie, "/api/knowledge"));
    assert_eq!(liste["configured"], true);
    let notizen = liste["notes"].as_array().expect("notes");
    let ids: Vec<&str> = notizen.iter().map(|n| n["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        [
            "private/archiv/alt.md",
            "private/daily/2026-11-21.md",
            "private/projekte/homelab-plan.md",
            "private/wissen/logs-begrenzen.md",
            "public/wissen/oeffentlich.md",
            "work/wissen/proxy.md",
        ],
        "secrets, _meta, INDEX, pflege-log, Punktdateien, Symlinks und Nicht-md fehlen"
    );
    let je = |id: &str| notizen.iter().find(|n| n["id"] == id).expect(id);
    let plan = je("private/projekte/homelab-plan.md");
    assert_eq!(plan["title"], "Homelab: Plan");
    assert_eq!(plan["state"], "bestaetigt");
    assert_eq!(plan["visibility"], "privat");
    assert_eq!(plan["project"], "homelab");
    assert_eq!(plan["project_set"], false);
    assert_eq!(plan["updated"], "2026-11-18");
    let logs = je("private/wissen/logs-begrenzen.md");
    assert_eq!(logs["state"], "entwurf");
    assert_eq!(logs["project"], "homelab", "aus Schlagwort des Projekts");
    assert_eq!(logs["conflict"], true);
    let proxy = je("work/wissen/proxy.md");
    assert_eq!(proxy["visibility"], "firma");
    assert_eq!(proxy["project"], "buero");
    assert_eq!(proxy["project_set"], true);
    assert_eq!(
        proxy["state"], "bestaetigt",
        "ohne verified und ohne draft: handkuratiert"
    );
    assert_eq!(
        je("public/wissen/oeffentlich.md")["visibility"],
        "oeffentlich"
    );
    assert_eq!(je("private/archiv/alt.md")["readonly"], true);
    assert_eq!(je("private/archiv/alt.md")["kind"], "archiv");
    assert_eq!(je("private/daily/2026-11-21.md")["kind"], "tagesnotiz");
    assert_eq!(je("private/daily/2026-11-21.md")["title"], "Daily");
    assert!(!liste.to_string().contains("secrets"));

    // Notiz ohne Kopfdaten, mit Pruefsumme der Datei.
    let antwort = get_cookie(
        &server,
        &cookie,
        "/api/knowledge/note?id=private/projekte/homelab-plan.md",
    );
    assert_eq!(antwort.status().as_u16(), 200);
    let n = json_antwort(antwort);
    assert_eq!(n["text"], "# Homelab\nSiehe [[logs-begrenzen]].\n");
    let datei = fs::read(home.join("wissen/private/projekte/homelab-plan.md")).unwrap();
    assert_eq!(n["sha256"], sha256_hex(&datei));
    assert_eq!(n["project"], "homelab");

    // Suche: Titel und Text getrennt, alle Woerter, Gross/Klein egal, Fundsatz gefiltert.
    let s = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/search?q=LOGS"));
    let titel: Vec<&str> = s["in_title"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    let text: Vec<&str> = s["in_text"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(titel, ["private/wissen/logs-begrenzen.md"]);
    for erwartet in [
        "private/archiv/alt.md",
        "private/daily/2026-11-21.md",
        "public/wissen/oeffentlich.md",
        "private/projekte/homelab-plan.md",
    ] {
        assert!(text.contains(&erwartet), "{erwartet} in {text:?}");
    }
    let alle = s.to_string();
    for nie in [
        "geheim-logs",
        "meta-logs",
        "index-logs",
        "pflege-logs",
        "txt",
        "versteckt-logs",
        "aussen-logs",
    ] {
        assert!(!alle.contains(nie), "{nie} in Suche");
    }
    let zwei = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/knowledge/search?q=max-size+compose",
    ));
    assert_eq!(
        zwei["in_title"].as_array().unwrap().len() + zwei["in_text"].as_array().unwrap().len(),
        1
    );
    let leer = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/knowledge/search?q=gibtesnicht",
    ));
    assert!(
        leer["in_title"].as_array().unwrap().is_empty()
            && leer["in_text"].as_array().unwrap().is_empty()
    );
    // Fundsatz durch den Geheimnisfilter.
    let t = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/knowledge/search?q=gehoert",
    ));
    let satz = t["in_text"][0]["snippet"].as_str().expect("Fundsatz");
    assert!(
        satz.contains("gehoert") && satz.contains("[geschwärzt:"),
        "{satz}"
    );
    assert!(!satz.contains("ghp_abcdef"), "{satz}");
    for pfad in [
        "/api/knowledge/search?q=",
        "/api/knowledge/search?q=%20%20",
        "/api/knowledge/search",
    ] {
        assert_eq!(
            get_cookie(&server, &cookie, pfad).status().as_u16(),
            400,
            "{pfad}"
        );
    }
    let lang = "a".repeat(201);
    assert_eq!(
        get_cookie(&server, &cookie, &format!("/api/knowledge/search?q={lang}"))
            .status()
            .as_u16(),
        400
    );
    // Ohne Anmeldung nichts.
    assert_eq!(get(&server, "/api/knowledge").status().as_u16(), 401);
    server.stoppen();
}

#[test]
fn wissen_notiz_lehnt_traversal_symlinks_und_gesperrtes_ab() {
    let (_verz, daten, _cwd, home) = neues_umfeld();
    wissen_repo(&home);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let status = |id: &str| {
        let q = id
            .replace('%', "%25")
            .replace(' ', "%20")
            .replace('#', "%23")
            .replace('&', "%26");
        get_cookie(&server, &cookie, &format!("/api/knowledge/note?id={q}"))
            .status()
            .as_u16()
    };
    assert_eq!(status("private/wissen/logs-begrenzen.md"), 200);
    for boese in [
        "../ai/environment.json",
        "private/../ai/environment.json",
        "private/wissen/../../ai/environment.json",
        "private/wissen/..%2f..%2fai/x.md",
        "/etc/passwd",
        "private//wissen/logs-begrenzen.md",
        "private/wissen/./logs-begrenzen.md",
        "private\\wissen\\logs-begrenzen.md",
        "private/secrets/key.md",
        "private/_meta/x.md",
        "private/ai/environment.json",
        "private/INDEX.md",
        "private/pflege-log.md",
        "private/wissen/.versteckt.md",
        "private/wissen/notiz.txt",
        "private/wissen/link.md",
        "private/wissen/ordnerlink/draussen.md",
        "ai/environment.json",
        "private",
        "private/wissen",
        "",
        "C:/x.md",
    ] {
        let s = status(boese);
        assert!(s == 400 || s == 404, "{boese}: {s}");
    }
    assert_eq!(status("private/wissen/gibtsnicht.md"), 404);
    // Ueberlange Kennung.
    assert_eq!(status(&format!("private/{}.md", "a".repeat(600))), 400);
    // Symlink-Datei und -Ordner erscheinen nie in Liste oder Suche (oben geprueft), und die
    // Zieldatei wird nicht ausgeliefert.
    let roh = koerper(get_cookie(
        &server,
        &cookie,
        "/api/knowledge/note?id=private/wissen/link.md",
    ));
    assert!(!roh.contains("hostname") || roh.contains("error"));
    server.stoppen();
}

#[test]
fn wissen_ohne_registry_und_ohne_firmenfreigabe_sagt_es_klar() {
    let (_verz, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/knowledge"));
    assert_eq!(liste["configured"], false);
    assert!(
        liste["message"]
            .as_str()
            .unwrap()
            .contains("Registry is not configured")
    );
    for pfad in [
        "/api/knowledge/note?id=private/a.md",
        "/api/knowledge/search?q=x",
    ] {
        let a = get_cookie(&server, &cookie, pfad);
        assert_eq!(a.status().as_u16(), 409, "{pfad}");
        let w = json_antwort(a);
        assert_eq!(w["configured"], false);
        assert!(
            w["error"]
                .as_str()
                .unwrap()
                .contains("Registry is not configured")
        );
    }
    server.stoppen();

    // Freigaben aus sources.json: ohne Lesefreigabe fuer work bleibt Firmenwissen verborgen.
    let (_verz, daten, _cwd, home) = neues_umfeld();
    let wurzel = wissen_repo(&home);
    fs::create_dir_all(home.join(".config/kalnor")).unwrap();
    let w = wurzel.to_string_lossy().into_owned();
    fs::write(
        home.join(".config/kalnor/sources.json"),
        serde_json::json!({"version":1,"sources":{
            "private":{"root":w,"read":true},
            "public":{"root":w,"read":true},
            "work":{"root":w,"read":false}}})
        .to_string(),
    )
    .unwrap();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/knowledge"));
    assert_eq!(liste["denied"], serde_json::json!(["firma"]));
    assert!(
        liste["denied_text"]
            .as_str()
            .unwrap()
            .contains("not enabled")
    );
    assert!(!liste.to_string().contains("work/"));
    assert_eq!(
        get_cookie(
            &server,
            &cookie,
            "/api/knowledge/note?id=work/wissen/proxy.md"
        )
        .status()
        .as_u16(),
        403
    );
    let s = koerper(get_cookie(&server, &cookie, "/api/knowledge/search?q=port"));
    assert!(!s.contains("work/"), "{s}");
    server.stoppen();
}

#[test]
fn wissen_client_nutzt_nur_sichere_bausteine() {
    let js = include_str!("../../src/web/app.js");
    let html = include_str!("../../src/web/index.html");
    let anfang = js.find("/* ---------- Wissen (Reiter)").expect("Abschnitt");
    let ende = js[anfang..]
        .find("/* ---------- Browser (Reiter)")
        .expect("Ende")
        + anfang;
    let abschnitt = &js[anfang..ende];
    for verboten in [
        "innerHTML",
        "insertAdjacentHTML",
        "setAttribute",
        "style=",
        "eval(",
        ".href=",
        ".src=",
        "document.write",
    ] {
        assert!(
            !abschnitt.contains(verboten),
            "Wissen-Abschnitt enthaelt {verboten}"
        );
    }
    assert!(abschnitt.contains("mdBauen(") && abschnitt.contains("textContent"));
    // Stufe B: die Schreibknoepfe stehen im Client, Bestaetigen nie fuer mehrere.
    for knopf in [
        "Confirm",
        "Bearbeiten",
        "Verwerfen",
        "Record and confirm",
        "Discard my change",
        "A gilt",
        "Neu formulieren",
    ] {
        assert!(abschnitt.contains(knopf), "{knopf}");
    }
    assert!(!abschnitt.contains("{ ids"), "Bestaetigen nie mit Liste");
    let panel = &html[html.find("id=\"panel-wissen\"").unwrap()
        ..html.find("id=\"ansicht-durchsicht\"").unwrap()];
    assert!(!panel.contains("<script") && !panel.contains(" on"));
}

// ---------- Wissen (Stufe B, Schreiben) ----------

pub(super) fn git_ok(wurzel: &Path, args: &[&str]) -> String {
    let aus = Command::new("git")
        .arg("-C")
        .arg(wurzel)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git");
    assert!(
        aus.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&aus.stderr)
    );
    String::from_utf8_lossy(&aus.stdout).trim_end().to_owned()
}

fn heute_iso() -> String {
    time::OffsetDateTime::now_utc().date().to_string()
}

const FAKE_INDEX_SKRIPT: &str = r##"import os, re, sys
repo = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
out = ["# Index", ""]
for scope in ("private", "public", "work"):
    for d, _, fs in sorted(os.walk(os.path.join(repo, scope))):
        for f in sorted(fs):
            if not f.endswith(".md") or f in ("pflege-log.md", "INDEX.md"):
                continue
            rel = os.path.relpath(os.path.join(d, f), repo)
            t = open(os.path.join(repo, rel), encoding="utf-8").read()
            m = re.search(r'^title: "?(.*?)"?$', t, re.M)
            out.append("- [%s](%s) - %s" % (rel, rel, m.group(1) if m else f))
open(os.path.join(repo, "INDEX.md"), "w", encoding="utf-8").write("\n".join(out) + "\n")
"##;

/// Fake-Wissens-Repo als echtes Git-Repo auf `main` unter `home/wissen`.
pub(super) fn wissen_git_repo(home: &Path) -> PathBuf {
    let wurzel = home.join("wissen");
    let schreibe = |rel: &str, text: &str| {
        let pfad = wurzel.join(rel);
        fs::create_dir_all(pfad.parent().expect("Elternordner")).expect("Ordner");
        fs::write(pfad, text).expect("Datei");
    };
    schreibe("ai/environment.json", "{\"mcp\":[]}");
    schreibe("ai/scripts/generate_index.py", FAKE_INDEX_SKRIPT);
    schreibe("INDEX.md", "# Index\n");
    for scope in ["private", "work", "public"] {
        schreibe(
            &format!("{scope}/pflege-log.md"),
            "# Pflegeprotokoll\n\nAppend-only.\n\n2026-10-01 | alt.md | Anfang | Test\n",
        );
    }
    schreibe(
        "private/projekte/homelab-plan.md",
        "---\ntitle: \"Homelab: Plan\"\ntype: projekt\nstatus: active\ncreated: 2026-10-01\nupdated: 2026-11-18\nverified: true\ntags: [homelab, docker]\n---\n# Homelab\nSiehe [[logs-begrenzen]].\n",
    );
    schreibe(
        "private/wissen/logs-begrenzen.md",
        "---\ntitle: Logs begrenzen\ntype: wissen\nstatus: draft\ncreated: 2026-10-01\nupdated: 2026-11-10\nverified: false\ntags:\n  - homelab\n  - logs\nfremd: [1, 2]\nstale_after: 2026-10-15\n---\nSetze max-size im Compose-Dienst.\nSiehe [[gibt-es-nicht]].\n\n> KONFLIKT (2026-11-18):\n> A sagt 30 s (Quelle: [[homelab-plan]]).\n> B sagt 10 s (Quelle: Lauf 2).\n> Entscheidung offen.\n\nEnde.\n",
    );
    for i in 1..=3 {
        schreibe(
            &format!("private/inbox/alt-{i}.md"),
            &format!(
                "---\ntitle: Alt {i}\ntype: inbox\nstatus: draft\ncreated: 2026-09-0{i}\nupdated: 2026-09-0{i}\nverified: false\ntags: [homelab]\n---\nText {i}.\n"
            ),
        );
    }
    schreibe(
        "work/wissen/proxy.md",
        "---\ntitle: Proxy\ntype: wissen\nstatus: draft\ncreated: 2026-10-01\nupdated: 2026-10-20\nverified: false\n---\nNur Port 443.\n",
    );
    schreibe(
        "public/wissen/oeffentlich.md",
        "---\ntitle: Oeffentliche Notiz\ntype: wissen\nstatus: active\ncreated: 2026-07-02\nupdated: 2026-07-02\nverified: true\n---\nOeffentlich.\n",
    );
    schreibe("private/daily/2026-11-21.md", "# Daily\nLogs besprochen.\n");
    fs::create_dir_all(home.join(".config/kalnor")).expect("Konfig");
    fs::write(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({"registry": wurzel.join("ai/environment.json")}).to_string(),
    )
    .expect("catalog");
    git_ok(&wurzel, &["init", "-b", "main"]);
    git_ok(&wurzel, &["config", "user.name", "Test User"]);
    git_ok(&wurzel, &["config", "user.email", "user@example.invalid"]);
    git_ok(&wurzel, &["config", "commit.gpgsign", "false"]);
    git_ok(&wurzel, &["add", "-A"]);
    git_ok(&wurzel, &["commit", "-m", "chore: Ausgang"]);
    wurzel
}

fn schreib_umfeld() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf, Server, String) {
    let (verz, daten, _cwd, home) = neues_umfeld();
    let wurzel = wissen_git_repo(&home);
    let server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    (verz, daten, home, wurzel, server, cookie)
}

fn notiz_lesen(server: &Server, cookie: &str, id: &str) -> Value {
    let q = id.replace('/', "%2F");
    json_antwort(get_cookie(
        server,
        cookie,
        &format!("/api/knowledge/note?id={q}"),
    ))
}

pub(super) fn post_status(server: &Server, cookie: &str, pfad: &str, k: Value) -> (u16, Value) {
    let text = serde_json::to_string(&k).expect("JSON");
    let antwort = agent()
        .post(server.pfad_url(pfad).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie)
        .header("X-Kalnor", "1")
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .config()
        .http_status_as_error(false)
        .build()
        .send(text.as_str())
        .expect("POST");
    let status = antwort.status().as_u16();
    (status, json_antwort(antwort))
}

fn anzahl_commits(wurzel: &Path) -> usize {
    git_ok(wurzel, &["rev-list", "--count", "HEAD"])
        .parse()
        .expect("Zahl")
}

const LOGS: &str = "private/wissen/logs-begrenzen.md";

#[test]
fn wissen_speichern_committet_protokolliert_und_erkennt_konflikte() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    let n = notiz_lesen(&server, &cookie, LOGS);
    assert_eq!(n["writable"], true);
    let sha = n["sha256"].as_str().unwrap().to_owned();
    let vorher = anzahl_commits(&wurzel);
    let neu_text = n["text"].as_str().unwrap().replace("30 s", "10 s");
    // Speichern: 200, ein Commit, Kopf bleibt (unbekanntes Feld, Liste), updated gesetzt.
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": LOGS, "sha256": sha, "text": neu_text}),
    );
    assert_eq!(status, 200, "{a}");
    assert_eq!(anzahl_commits(&wurzel), vorher + 1);
    let datei = fs::read_to_string(wurzel.join(LOGS)).unwrap();
    assert!(datei.contains("fremd: [1, 2]") && datei.contains("  - homelab\n  - logs"));
    assert!(datei.contains(&format!("updated: {}", heute_iso())));
    assert!(datei.contains("B sagt 10 s") && !datei.contains("A sagt 30 s"));
    assert_eq!(a["sha256"], sha256_hex(datei.as_bytes()));
    assert_eq!(a["commit"], git_ok(&wurzel, &["rev-parse", "HEAD"]));
    let msg = git_ok(&wurzel, &["log", "-1", "--format=%B"]);
    assert!(
        msg.starts_with("docs(wissen): korrigiere logs-begrenzen"),
        "{msg}"
    );
    assert!(msg.is_ascii() && msg.contains("Kalnor-Werkbuch: Handlung durch Nutzer"));
    let log = fs::read_to_string(wurzel.join("private/pflege-log.md")).unwrap();
    let zeile = log.lines().last().unwrap();
    assert!(
        zeile.starts_with(&format!(
            "{} | wissen/logs-begrenzen.md | Text korrigiert",
            heute_iso()
        )),
        "{zeile}"
    );
    assert!(log.contains("2026-10-01 | alt.md"), "append-only");
    assert_eq!(
        git_ok(&wurzel, &["status", "--porcelain"]),
        "",
        "Baum sauber"
    );
    // Konflikt: alte Pruefsumme.
    let (status, k) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": LOGS, "sha256": sha, "text": "Eigener Text\n"}),
    );
    assert_eq!(status, 409);
    assert_eq!(k["error"], "Modified in the meantime");
    assert_eq!(k["code"], "changed");
    assert!(
        k["current"]["text"]
            .as_str()
            .unwrap()
            .contains("B sagt 10 s")
    );
    assert_eq!(
        fs::read_to_string(wurzel.join(LOGS)).unwrap(),
        datei,
        "nichts ueberschrieben"
    );
    // Keine Aenderung: kein Commit.
    let n2 = notiz_lesen(&server, &cookie, LOGS);
    let (status, u) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": LOGS, "sha256": n2["sha256"], "text": n2["text"]}),
    );
    assert_eq!((status, &u["unchanged"]), (200, &Value::Bool(true)));
    assert_eq!(anzahl_commits(&wurzel), vorher + 1);
    // Archiv, Tagesnotiz und Pfadtricks lassen sich nicht schreiben.
    for id in [
        "private/daily/2026-11-21.md",
        "private/../etc/x.md",
        "private/_meta/x.md",
        "private/pflege-log.md",
    ] {
        let (status, _) = post_status(
            &server,
            &cookie,
            "/api/knowledge/save",
            serde_json::json!({"id": id, "sha256": "x", "text": "x"}),
        );
        assert_eq!(status, 400, "{id}");
    }
    // Zu grosser Koerper, falsche Felder.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": LOGS, "sha256": n2["sha256"], "text": n2["text"], "extra": 1}),
    );
    assert_eq!(status, 400);
    assert_eq!(anzahl_commits(&wurzel), vorher + 1);
    server.stoppen();
}

#[test]
fn wissen_schreiben_lehnt_bei_fremdem_zweig_und_offenen_aenderungen_ab() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    let n = notiz_lesen(&server, &cookie, LOGS);
    let sha = n["sha256"].as_str().unwrap().to_owned();
    let vorher = anzahl_commits(&wurzel);
    let speichern = |text: &str| {
        post_status(
            &server,
            &cookie,
            "/api/knowledge/save",
            serde_json::json!({"id": LOGS, "sha256": sha, "text": text}),
        )
    };
    // Fremder Zweig.
    git_ok(&wurzel, &["checkout", "-b", "feat/anderes"]);
    let (status, a) = speichern("Neu\n");
    assert_eq!(status, 423, "{a}");
    assert_eq!(a["code"], "repo_branch");
    assert!(a["error"].as_str().unwrap().contains("feat/anderes"), "{a}");
    assert!(a["error"].as_str().unwrap().contains("retry later"));
    // Auch Festhalten und Bestaetigen lehnen ab.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": LOGS, "sha256": sha}),
    );
    assert_eq!(status, 423);
    git_ok(&wurzel, &["checkout", "main"]);
    // Offene Aenderung im Protokoll.
    let log = wurzel.join("private/pflege-log.md");
    let log_alt = fs::read(&log).unwrap();
    let mut fremd = log_alt.clone();
    fremd.extend_from_slice(b"fremde Zeile\n");
    fs::write(&log, &fremd).unwrap();
    let (status, a) = speichern("Neu\n");
    assert_eq!(status, 423);
    assert_eq!(a["code"], "repo_dirty");
    assert!(
        a["error"].as_str().unwrap().contains("pflege-log.md"),
        "{a}"
    );
    assert_eq!(
        fs::read(&log).unwrap(),
        fremd,
        "fremde Aenderung unangetastet"
    );
    fs::write(&log, &log_alt).unwrap();
    // Offene Aenderung in der Notiz selbst.
    let notiz = wurzel.join(LOGS);
    let alt = fs::read(&notiz).unwrap();
    let mut fremd = alt.clone();
    fremd.extend_from_slice(b"Agentenzeile\n");
    fs::write(&notiz, &fremd).unwrap();
    let (status, a) = speichern("Neu\n");
    assert_eq!(status, 423);
    assert!(a["error"].as_str().unwrap().contains("dieser Notiz"), "{a}");
    fs::write(&notiz, &alt).unwrap();
    assert_eq!(anzahl_commits(&wurzel), vorher);
    // Fremde offene Aenderung an anderer Stelle stoert nicht und wird nie mitcommittet.
    let andere = wurzel.join("private/inbox/alt-1.md");
    let mut fremd = fs::read(&andere).unwrap();
    fremd.extend_from_slice(b"offen\n");
    fs::write(&andere, &fremd).unwrap();
    fs::write(wurzel.join("private/inbox/neu-untracked.md"), "x\n").unwrap();
    let (status, a) = speichern("Neu\n");
    assert_eq!(status, 200, "{a}");
    let geaendert = git_ok(&wurzel, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(
        geaendert.lines().collect::<Vec<_>>(),
        ["private/pflege-log.md", LOGS]
    );
    assert_eq!(fs::read(&andere).unwrap(), fremd);
    let st = git_ok(&wurzel, &["status", "--porcelain"]);
    assert!(
        st.contains("alt-1.md") && st.contains("neu-untracked.md"),
        "{st}"
    );
    // Laufender Git-Vorgang.
    fs::write(
        wurzel.join(".git/MERGE_HEAD"),
        "0000000000000000000000000000000000000000\n",
    )
    .unwrap();
    let n3 = notiz_lesen(&server, &cookie, LOGS);
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": LOGS, "sha256": n3["sha256"], "text": "Zwei\n"}),
    );
    assert_eq!((status, a["code"].as_str()), (423, Some("repo_busy")));
    server.stoppen();
}

#[test]
fn wissen_schreiben_weist_geheimnisse_und_kein_repo_ab() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    let n = notiz_lesen(&server, &cookie, LOGS);
    let vorher = anzahl_commits(&wurzel);
    let alt = fs::read(wurzel.join(LOGS)).unwrap();
    let geheim = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    for text in [
        format!("Token {geheim} gehoert nie hierher.\n"),
        "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n".to_owned(),
        "id AKIAABCDEFGHIJKLMNOP ende\n".to_owned(),
    ] {
        let (status, a) = post_status(
            &server,
            &cookie,
            "/api/knowledge/save",
            serde_json::json!({"id": LOGS, "sha256": n["sha256"], "text": text}),
        );
        assert_eq!(status, 422, "{a}");
        assert_eq!(a["code"], "secret");
        assert!(
            !a.to_string().contains(geheim),
            "Wert wird nie zurueckgegeben"
        );
    }
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/create",
        serde_json::json!({"title": "T", "text": format!("x {geheim}"), "visibility": "privat"}),
    );
    assert_eq!((status, a["code"].as_str()), (422, Some("secret")));
    assert_eq!(anzahl_commits(&wurzel), vorher);
    assert_eq!(fs::read(wurzel.join(LOGS)).unwrap(), alt);
    assert_eq!(git_ok(&wurzel, &["status", "--porcelain"]), "");
    server.stoppen();
}

#[test]
fn wissen_bestaetigen_einzeln_und_seit_bestaetigung_geaendert() {
    let (_verz, daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    let id = "private/inbox/alt-1.md";
    let n = notiz_lesen(&server, &cookie, id);
    assert_eq!(n["state"], "entwurf");
    // Nie fuer mehrere: Listen werden nicht angenommen.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"ids": [id, "private/inbox/alt-2.md"], "sha256": n["sha256"]}),
    );
    assert_eq!(status, 400);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": [id, "private/inbox/alt-2.md"], "sha256": n["sha256"]}),
    );
    assert_eq!(status, 400);
    // Bestaetigen mit falscher Pruefsumme: Konflikt, nichts geschrieben.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": id, "sha256": "0000"}),
    );
    assert_eq!(status, 409);
    // Bestaetigen.
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": id, "sha256": n["sha256"]}),
    );
    assert_eq!(status, 200, "{a}");
    let datei = fs::read_to_string(wurzel.join(id)).unwrap();
    assert!(
        datei.contains("verified: true") && datei.contains("status: active"),
        "{datei}"
    );
    assert!(datei.contains(&format!("updated: {}", heute_iso())));
    let n = notiz_lesen(&server, &cookie, id);
    assert_eq!(n["state"], "bestaetigt");
    assert_eq!(n["confirmed_on"], heute_iso());
    assert_eq!(n["changed_since_confirmation"], false);
    let store = fs::read_to_string(daten.join("wissen/bestaetigt.v1.json")).unwrap();
    assert!(store.contains(&sha256_hex(datei.as_bytes())) && store.contains(id));
    assert_eq!(
        modus(&daten.join("wissen/bestaetigt.v1.json")) & 0o777,
        0o600
    );
    let log = fs::read_to_string(wurzel.join("private/pflege-log.md")).unwrap();
    assert!(log.contains("inbox/alt-1.md | Notiz bestätigt"));
    // Zweites Bestaetigen derselben Fassung: nichts zu tun.
    let (status, u) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": id, "sha256": n["sha256"]}),
    );
    assert_eq!((status, &u["unchanged"]), (200, &Value::Bool(true)));
    // Eigene Korrektur einer bestaetigten Fassung bleibt bestaetigt.
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": id, "sha256": n["sha256"], "text": "Neuer Text 1.\n"}),
    );
    assert_eq!((status, &a["confirmed"]), (200, &Value::Bool(true)), "{a}");
    let n = notiz_lesen(&server, &cookie, id);
    assert_eq!(n["state"], "bestaetigt");
    assert_eq!(n["changed_since_confirmation"], false);
    // Fremde Aenderung (Agent, Obsidian, anderer Rechner): seit Bestaetigung geaendert.
    let mut fremd = fs::read_to_string(wurzel.join(id)).unwrap();
    fremd.push_str("Agent ergaenzt.\n");
    fs::write(wurzel.join(id), fremd).unwrap();
    git_ok(&wurzel, &["commit", "-am", "chore: fremd"]);
    let n = notiz_lesen(&server, &cookie, id);
    assert_eq!(n["state"], "bestaetigt");
    assert_eq!(n["changed_since_confirmation"], true);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/knowledge"));
    let zeile = liste["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == id)
        .unwrap();
    assert_eq!(zeile["changed_since_confirmation"], true);
    // Eigene Korrektur einer Fassung mit fremder Aenderung: Bestaetigung entfaellt.
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": id, "sha256": n["sha256"], "text": "Text, neu gefasst.\n"}),
    );
    assert_eq!((status, &a["confirmed"]), (200, &Value::Bool(false)), "{a}");
    let n = notiz_lesen(&server, &cookie, id);
    assert_eq!(n["state"], "entwurf");
    // Offener Widerspruch: Bestaetigen geht nicht.
    let l = notiz_lesen(&server, &cookie, LOGS);
    assert_eq!(l["conflicts"].as_array().unwrap().len(), 1);
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": LOGS, "sha256": l["sha256"]}),
    );
    assert_eq!(status, 400, "{a}");
    assert!(a["error"].as_str().unwrap().contains("conflict"));
    server.stoppen();
}

#[test]
fn wissen_festhalten_mit_beiden_knoepfen_und_sichtbarkeit() {
    let (_verz, daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    // „Festhalten“: Entwurf in der Inbox.
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/create",
        serde_json::json!({
            "title": "Logs der Testdienste: Größe \"begrenzen\"",
            "text": "Die Logs liegen in einem eigenen Volume.",
            "visibility": "privat",
            "project": "Homelab",
            "origin": "Antwort von Claude, Lauf 3",
        }),
    );
    assert_eq!(status, 200, "{a}");
    let id = a["id"].as_str().unwrap().to_owned();
    assert_eq!(
        id,
        "private/inbox/logs-der-testdienste-groesse-begrenzen.md"
    );
    let datei = fs::read_to_string(wurzel.join(&id)).unwrap();
    assert!(datei.starts_with(
        "---\ntitle: \"Logs der Testdienste: Größe 'begrenzen'\"\ntype: inbox\nstatus: draft\n"
    ));
    assert!(datei.contains("verified: false") && datei.contains("projekt: homelab"));
    assert!(
        datei.contains("sources: [\"kalnor-werkbuch:")
            && datei.contains("Antwort von Claude, Lauf 3")
    );
    assert!(datei.ends_with("---\nDie Logs liegen in einem eigenen Volume.\n"));
    let n = notiz_lesen(&server, &cookie, &id);
    assert_eq!(n["state"], "entwurf");
    assert_eq!(n["project"], "homelab");
    assert_eq!(n["project_set"], true);
    let msg = git_ok(&wurzel, &["log", "-1", "--format=%s"]);
    assert_eq!(
        msg,
        "docs(wissen): halte fest logs-der-testdienste-groesse-begrenzen"
    );
    let log = fs::read_to_string(wurzel.join("private/pflege-log.md")).unwrap();
    assert!(log.contains(
        "inbox/logs-der-testdienste-groesse-begrenzen.md | Neue Notiz festgehalten (Entwurf)"
    ));
    assert!(!daten.join("wissen/bestaetigt.v1.json").exists());
    // „Festhalten und bestaetigen“: gleich bestaetigt, Vermerk mit Pruefsumme der Fassung.
    let (status, b) = post_status(
        &server,
        &cookie,
        "/api/knowledge/create",
        serde_json::json!({
            "title": "Logs der Testdienste: Größe \"begrenzen\"",
            "text": "Zweite Notiz.",
            "visibility": "privat",
            "confirm": true,
        }),
    );
    assert_eq!(status, 200, "{b}");
    assert_eq!(
        b["id"], "private/inbox/logs-der-testdienste-groesse-begrenzen-2.md",
        "Kollision"
    );
    let datei2 = fs::read_to_string(wurzel.join(b["id"].as_str().unwrap())).unwrap();
    assert!(datei2.contains("verified: true") && datei2.contains("status: active"));
    let n2 = notiz_lesen(&server, &cookie, b["id"].as_str().unwrap());
    assert_eq!(n2["state"], "bestaetigt");
    assert_eq!(n2["changed_since_confirmation"], false);
    assert!(
        fs::read_to_string(daten.join("wissen/bestaetigt.v1.json"))
            .unwrap()
            .contains(&sha256_hex(datei2.as_bytes()))
    );
    // Sichtbarkeit: breiter nur mit ausdruecklicher Erweiterung, im passenden Scope.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/create",
        serde_json::json!({"title": "Firma", "text": "x", "visibility": "firma"}),
    );
    assert_eq!(status, 400);
    let (status, f) = post_status(
        &server,
        &cookie,
        "/api/knowledge/create",
        serde_json::json!({"title": "Firma", "text": "x", "visibility": "firma", "expanded": true}),
    );
    assert_eq!(
        (status, f["id"].as_str()),
        (200, Some("work/inbox/firma.md"))
    );
    let (status, o) = post_status(
        &server,
        &cookie,
        "/api/knowledge/create",
        serde_json::json!({"title": "Oeffentlich", "text": "x", "visibility": "oeffentlich", "expanded": true}),
    );
    assert_eq!(
        (status, o["id"].as_str()),
        (200, Some("public/inbox/oeffentlich.md"))
    );
    assert!(
        fs::read_to_string(wurzel.join("work/pflege-log.md"))
            .unwrap()
            .contains("inbox/firma.md")
    );
    for schlecht in [
        serde_json::json!({"title": "", "text": "x", "visibility": "privat"}),
        serde_json::json!({"title": "T", "text": "  ", "visibility": "privat"}),
        serde_json::json!({"title": "T", "text": "x", "visibility": "geheim"}),
        serde_json::json!({"title": "T", "text": "x", "visibility": "privat", "project": "a b"}),
    ] {
        let (status, _) = post_status(&server, &cookie, "/api/knowledge/create", schlecht);
        assert_eq!(status, 400);
    }
    // INDEX wurde neu erzeugt (Fake-Skript, wenn python3 da ist).
    if Command::new("python3").arg("--version").output().is_ok() {
        let index = fs::read_to_string(wurzel.join("INDEX.md")).unwrap();
        assert!(
            index.contains("private/inbox/logs-der-testdienste-groesse-begrenzen.md"),
            "{index}"
        );
        let geaendert = git_ok(&wurzel, &["show", "--name-only", "--format=", "HEAD~2"]);
        assert!(geaendert.contains("INDEX.md"), "{geaendert}");
    }
    assert_eq!(git_ok(&wurzel, &["status", "--porcelain"]), "");
    server.stoppen();
}

#[test]
fn wissen_bestaetigen_setzt_updated_und_verlaengert_abgelaufenes_stale_after() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    let id = "private/wissen/ueberfaellig.md";
    let pfad = wurzel.join(id);
    fs::create_dir_all(pfad.parent().unwrap()).unwrap();
    fs::write(
        &pfad,
        "---\ntitle: Ueberfaellig\ntype: wissen\nstatus: active\nverified: true\ncreated: 2025-01-01\nupdated: 2025-01-01\nstale_after: 2025-06-01\n---\nText.\n",
    )
    .unwrap();
    git_ok(&wurzel, &["add", id]);
    git_ok(&wurzel, &["commit", "-m", "chore: overdue fixture"]);

    let n = notiz_lesen(&server, &cookie, id);
    assert_eq!(n["outdated"], true);

    // Invalid stale_days / past stale_after are rejected with 400.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": id, "sha256": n["sha256"], "stale_days": 0}),
    );
    assert_eq!(status, 400);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": id, "sha256": n["sha256"], "stale_after": "2020-01-01"}),
    );
    assert_eq!(status, 400);

    // Confirming an overdue note updates `updated` to today and rolls `stale_after` forward +90 days.
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": id, "sha256": n["sha256"]}),
    );
    assert_eq!(status, 200, "{a}");
    let rolled = a["stale_after"].as_str().expect("stale_after rolled");
    assert!(rolled > heute_iso().as_str(), "rolled={rolled}");
    let content = fs::read_to_string(&pfad).unwrap();
    assert!(
        content.contains(&format!("updated: {}", heute_iso())),
        "{content}"
    );
    assert!(
        content.contains(&format!("stale_after: {rolled}")),
        "{content}"
    );
    let n2 = notiz_lesen(&server, &cookie, id);
    assert_eq!(n2["outdated"], false);

    // Explicit stale_days override works even after confirmation.
    let (status, a2) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": id, "sha256": n2["sha256"], "stale_days": 180}),
    );
    assert_eq!(status, 200, "{a2}");
    let rolled2 = a2["stale_after"].as_str().expect("stale_after 180");
    assert!(
        rolled2 > rolled,
        "rolled2={rolled2} should exceed rolled={rolled}"
    );

    // INDEX.md written by knowledge/create has mode 0644.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/create",
        serde_json::json!({"title": "Mode Check", "text": "Body.", "visibility": "privat"}),
    );
    assert_eq!(status, 200);
    if wurzel.join("INDEX.md").exists() {
        assert_eq!(modus(&wurzel.join("INDEX.md")) & 0o777, 0o644);
    }
    server.stoppen();
}

#[test]
fn wissen_widerspruch_klaeren_und_zuordnung_setzen() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    let n = notiz_lesen(&server, &cookie, LOGS);
    let b = &n["conflicts"][0];
    assert_eq!(b["date"], "2026-11-18");
    assert_eq!(b["a"]["text"], "30 s (Quelle: [[homelab-plan]]).");
    assert_eq!(b["a"]["source"], "[[homelab-plan]]");
    assert_eq!(b["b"]["source"], "Lauf 2");
    assert_eq!(n["conflict"], true);
    // Ungueltiger Block und Auswahl.
    for k in [
        serde_json::json!({"id": LOGS, "sha256": n["sha256"], "block": 3, "choice": "a"}),
        serde_json::json!({"id": LOGS, "sha256": n["sha256"], "block": 0, "choice": "c"}),
        serde_json::json!({"id": LOGS, "sha256": n["sha256"], "block": 0, "choice": "neu"}),
    ] {
        let (status, _) = post_status(&server, &cookie, "/api/knowledge/resolve", k);
        assert_eq!(status, 400);
    }
    // B gilt: Block ersetzt, andere Aussage im Protokoll.
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/resolve",
        serde_json::json!({"id": LOGS, "sha256": n["sha256"], "block": 0, "choice": "b"}),
    );
    assert_eq!(status, 200, "{a}");
    let datei = fs::read_to_string(wurzel.join(LOGS)).unwrap();
    assert!(
        !datei.contains("KONFLIKT") && datei.contains("\n10 s (Quelle: Lauf 2).\n\nEnde."),
        "{datei}"
    );
    let n2 = notiz_lesen(&server, &cookie, LOGS);
    assert_eq!(n2["conflict"], false);
    assert_eq!(n2["conflicts"].as_array().unwrap().len(), 0);
    let log = fs::read_to_string(wurzel.join("private/pflege-log.md")).unwrap();
    let zeile = log.lines().last().unwrap();
    assert!(
        zeile.contains("Widerspruch geklärt: B gilt")
            && zeile.contains("30 s (Quelle: [[homelab-plan]])."),
        "{zeile}"
    );
    assert_eq!(
        git_ok(&wurzel, &["log", "-1", "--format=%s"]),
        "docs(wissen): klaere widerspruch in logs-begrenzen"
    );
    // Nach der Klaerung ist Bestaetigen moeglich.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": LOGS, "sha256": n2["sha256"]}),
    );
    assert_eq!(status, 200);
    // Neu formulieren (zweite Notiz mit freiem Block).
    let frei = "private/wissen/frei.md";
    fs::write(
        wurzel.join(frei),
        "---\ntitle: Frei\ntype: wissen\nstatus: draft\ncreated: 2026-10-01\nupdated: 2026-10-02\nverified: false\n---\nVor.\n> KONFLIKT: Anleitung nennt X, Praxis Y.\nNach.\n",
    )
    .unwrap();
    git_ok(&wurzel, &["add", frei]);
    git_ok(&wurzel, &["commit", "-m", "chore: frei"]);
    let f = notiz_lesen(&server, &cookie, frei);
    assert!(f["conflicts"][0]["a"].is_null());
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/resolve",
        serde_json::json!({"id": frei, "sha256": f["sha256"], "block": 0, "choice": "neu", "text": "Es gilt X, in der Praxis Y.\nZweite Zeile."}),
    );
    assert_eq!(status, 200, "{a}");
    assert!(
        fs::read_to_string(wurzel.join(frei))
            .unwrap()
            .ends_with("---\nVor.\nEs gilt X, in der Praxis Y.\nZweite Zeile.\nNach.\n")
    );
    // Gehoert zu: setzt das Feld projekt, Leerwert entfernt es.
    let f = notiz_lesen(&server, &cookie, frei);
    assert_eq!(f["project_set"], false);
    let (status, p) = post_status(
        &server,
        &cookie,
        "/api/knowledge/project",
        serde_json::json!({"id": frei, "sha256": f["sha256"], "project": "Homelab"}),
    );
    assert_eq!(status, 200, "{p}");
    assert!(
        fs::read_to_string(wurzel.join(frei))
            .unwrap()
            .contains("\nprojekt: homelab\n")
    );
    let f = notiz_lesen(&server, &cookie, frei);
    assert_eq!(
        (f["project"].as_str(), f["project_set"].as_bool()),
        (Some("homelab"), Some(true))
    );
    let (status, u) = post_status(
        &server,
        &cookie,
        "/api/knowledge/project",
        serde_json::json!({"id": frei, "sha256": f["sha256"], "project": "homelab"}),
    );
    assert_eq!((status, &u["unchanged"]), (200, &Value::Bool(true)));
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/project",
        serde_json::json!({"id": frei, "sha256": f["sha256"], "project": ""}),
    );
    assert_eq!(status, 200);
    assert!(
        !fs::read_to_string(wurzel.join(frei))
            .unwrap()
            .contains("projekt:")
    );
    server.stoppen();
}

#[test]
fn wissen_durchsicht_portion_hinweise_und_spaeter() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    // 12 weitere Entwuerfe, damit die Portion greift.
    for i in 10..22 {
        let pfad = wurzel.join(format!("private/inbox/massen-{i}.md"));
        fs::write(
            pfad,
            format!("---\ntitle: Massen {i}\ntype: inbox\nstatus: draft\ncreated: 2026-10-{i}\nupdated: 2026-10-{i}\nverified: false\n---\nText.\n"),
        )
        .unwrap();
    }
    git_ok(&wurzel, &["add", "-A"]);
    git_ok(&wurzel, &["commit", "-m", "chore: massen"]);
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(r["portion"], 10);
    assert_eq!(r["counts"]["conflicts"], 1);
    assert_eq!(r["counts"]["changed"], 0);
    // Entwuerfe: 3 alt, 12 massen, proxy, logs (Widerspruch zaehlt dort) -> Bestand ohne Widerspruch.
    assert_eq!(r["counts"]["drafts"], 3 + 12 + 1);
    let items = r["items"].as_array().unwrap();
    assert_eq!(items.len(), 1 + 10, "Widerspruch plus Portion");
    assert_eq!(items[0]["id"], LOGS, "Widerspruch zuerst");
    assert_eq!(items[0]["why"], "Open conflict");
    let hinweise = items[0]["hints"].as_array().unwrap();
    let h: Vec<&str> = hinweise.iter().map(|x| x.as_str().unwrap()).collect();
    assert!(
        h.iter().any(|x| x.starts_with("Review date overdue by ")),
        "{h:?}"
    );
    assert!(h.contains(&"1 broken link"), "{h:?}");
    assert!(h.contains(&"Open conflict"));
    assert_eq!(items[1]["why"], "Draft, never confirmed");
    // Die Reihenfolge im Rest: aelteste zuerst.
    assert_eq!(items[1]["id"], "private/inbox/alt-1.md");
    assert_eq!(r["line"]["stock"], 10);
    // Portion 25 und alle, ungueltig abgelehnt, gespeichert.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/review/settings",
        serde_json::json!({"portion": "7"}),
    );
    assert_eq!(status, 400);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/review/settings",
        serde_json::json!({"portion": "25"}),
    );
    assert_eq!(status, 200);
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(
        (r["portion"].as_u64(), r["items"].as_array().unwrap().len()),
        (Some(25), 1 + 16)
    );
    post_status(
        &server,
        &cookie,
        "/api/knowledge/review/settings",
        serde_json::json!({"portion": "alle"}),
    );
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(
        (r["portion"].as_u64(), r["items"].as_array().unwrap().len()),
        (Some(0), 1 + 16)
    );
    post_status(
        &server,
        &cookie,
        "/api/knowledge/review/settings",
        serde_json::json!({"portion": "10"}),
    );
    // Projektumfang.
    let r = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/knowledge/review?project=homelab",
    ));
    let ids: Vec<&str> = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap())
        .collect();
    assert!(
        ids.contains(&LOGS)
            && ids.contains(&"private/inbox/alt-1.md")
            && !ids.contains(&"work/wissen/proxy.md"),
        "{ids:?}"
    );
    assert_eq!(r["scope"], "homelab");
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/later",
        serde_json::json!({"id": "x"}),
    );
    assert_eq!(status, 400);
    // Spaeter: 30 Tage, verschwindet aus der Schlange, Rueckgaengig bringt sie zurueck.
    let (status, s) = post_status(
        &server,
        &cookie,
        "/api/knowledge/later",
        serde_json::json!({"id": "private/inbox/alt-1.md", "review": true}),
    );
    assert_eq!(status, 200, "{s}");
    let bis = s["until"].as_str().unwrap().to_owned();
    let erwartet = (time::OffsetDateTime::now_utc().date() + time::Duration::days(30)).to_string();
    assert_eq!(bis, erwartet);
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(r["counts"]["postponed"], 1);
    assert_eq!(r["done_today"], 1);
    assert_eq!(r["line"]["stock"], 9, "Tagesportion 10 minus 1 erledigt");
    assert!(
        !r["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["id"] == "private/inbox/alt-1.md")
    );
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/knowledge"));
    let z = liste["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == "private/inbox/alt-1.md")
        .unwrap();
    assert_eq!(z["later_until"], bis);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/later",
        serde_json::json!({"id": "private/inbox/alt-1.md", "undo": true, "review": true}),
    );
    assert_eq!(status, 200);
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(
        (r["counts"]["postponed"].as_u64(), r["done_today"].as_u64()),
        (Some(0), Some(0))
    );
    // Bestaetigen und Verwerfen mit review-Kennzeichen zaehlen die Tagesportion.
    let n = notiz_lesen(&server, &cookie, "private/inbox/alt-2.md");
    post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": "private/inbox/alt-2.md", "sha256": n["sha256"], "review": true}),
    );
    let n = notiz_lesen(&server, &cookie, "private/inbox/alt-3.md");
    post_status(
        &server,
        &cookie,
        "/api/knowledge/discard",
        serde_json::json!({"id": "private/inbox/alt-3.md", "sha256": n["sha256"], "review": true}),
    );
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(r["done_today"], 2);
    // Der Wissensstand schreibt nichts ins Wissens-Repo ausser den Handlungen: Baum sauber.
    assert_eq!(git_ok(&wurzel, &["status", "--porcelain"]), "");
    server.stoppen();
}

#[test]
fn wissen_verwerfen_archiviert_und_rueckgaengig_stellt_her() {
    let (_verz, daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    let id = "private/inbox/alt-2.md";
    let n = notiz_lesen(&server, &cookie, id);
    let vorher = fs::read(wurzel.join(id)).unwrap();
    let anfang = git_ok(&wurzel, &["rev-parse", "HEAD"]);
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/discard",
        serde_json::json!({"id": id, "sha256": n["sha256"]}),
    );
    assert_eq!(
        status,
        200,
        "{a} {}",
        fs::read_to_string(audit_pfad(&daten)).unwrap_or_default()
    );
    assert_eq!(a["archived_id"], "private/archiv/alt-2.md");
    assert!(!wurzel.join(id).exists(), "nicht mehr an alter Stelle");
    let archiv = fs::read_to_string(wurzel.join("private/archiv/alt-2.md")).unwrap();
    assert!(
        archiv.contains("status: deprecated") && archiv.contains("Text 2."),
        "nichts geloescht"
    );
    let k = notiz_lesen(&server, &cookie, "private/archiv/alt-2.md");
    assert_eq!(k["kind"], "archiv");
    assert_eq!(k["writable"], false);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": "private/archiv/alt-2.md", "sha256": k["sha256"], "text": "x"}),
    );
    assert_eq!(status, 400, "Archiv ist nur lesbar");
    if Command::new("python3").arg("--version").output().is_ok() {
        assert!(
            !fs::read_to_string(wurzel.join("INDEX.md"))
                .unwrap()
                .contains("private/inbox/alt-2.md")
        );
    }
    // Rueckgaengig per revert des eigenen Commits.
    let undo = a["commit"].as_str().unwrap();
    let (status, u) = post_status(
        &server,
        &cookie,
        "/api/knowledge/undo",
        serde_json::json!({"commit": undo}),
    );
    assert_eq!(status, 200, "{u}");
    assert_eq!(
        fs::read(wurzel.join(id)).unwrap(),
        vorher,
        "bytegleich zurueck"
    );
    assert!(!wurzel.join("private/archiv/alt-2.md").exists());
    let msg = git_ok(&wurzel, &["log", "-1", "--format=%s"]);
    assert_eq!(msg, "docs(wissen): nimm Aenderung an alt-2 zurueck");
    let log = fs::read_to_string(wurzel.join("private/pflege-log.md")).unwrap();
    assert!(
        log.contains("Notiz verworfen, archiviert")
            && log
                .lines()
                .last()
                .unwrap()
                .contains("Handlung zurückgenommen"),
        "append-only: {log}"
    );
    assert_eq!(git_ok(&wurzel, &["status", "--porcelain"]), "");
    assert_ne!(git_ok(&wurzel, &["rev-parse", "HEAD"]), anfang);
    // Rueckgaengig fuer Bestaetigen stellt den Vermerk wieder her.
    let n = notiz_lesen(&server, &cookie, id);
    let (_, b) = post_status(
        &server,
        &cookie,
        "/api/knowledge/confirm",
        serde_json::json!({"id": id, "sha256": n["sha256"]}),
    );
    assert!(
        fs::read_to_string(daten.join("wissen/bestaetigt.v1.json"))
            .unwrap()
            .contains(id)
    );
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/undo",
        serde_json::json!({"commit": b["commit"]}),
    );
    assert_eq!(status, 200);
    assert!(
        !fs::read_to_string(daten.join("wissen/bestaetigt.v1.json"))
            .unwrap()
            .contains(id)
    );
    assert_eq!(notiz_lesen(&server, &cookie, id)["state"], "entwurf");
    // Rueckgaengig, nachdem sich die Notiz seither geaendert hat: abgelehnt, nichts ueberschrieben.
    let n = notiz_lesen(&server, &cookie, id);
    let (_, s1) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": id, "sha256": n["sha256"], "text": "Eins.\n"}),
    );
    let n = notiz_lesen(&server, &cookie, id);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": id, "sha256": n["sha256"], "text": "Zwei.\n"}),
    );
    assert_eq!(status, 200);
    let (status, u) = post_status(
        &server,
        &cookie,
        "/api/knowledge/undo",
        serde_json::json!({"commit": s1["commit"]}),
    );
    assert_eq!(status, 409, "{u}");
    assert!(
        u["error"]
            .as_str()
            .unwrap()
            .starts_with("Undo is not possible")
    );
    assert!(
        fs::read_to_string(wurzel.join(id))
            .unwrap()
            .contains("Zwei.")
    );
    // Fremde Commits und unbekannte Kennungen lassen sich nie zuruecknehmen.
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/undo",
        serde_json::json!({"commit": anfang}),
    );
    assert_eq!(
        status, 400,
        "Ausgangscommit ist keine Handlung aus dem Werkbuch"
    );
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/undo",
        serde_json::json!({"commit": "abc"}),
    );
    assert_eq!(status, 400);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/undo",
        serde_json::json!({"commit": "0".repeat(40)}),
    );
    assert_eq!(status, 400);
    server.stoppen();
}

#[test]
fn wissen_schreibrouten_brauchen_anmeldung_und_begrenzen_den_koerper() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    for pfad in [
        "/api/knowledge/save",
        "/api/knowledge/confirm",
        "/api/knowledge/discard",
        "/api/knowledge/discard-batch",
        "/api/knowledge/resolve",
        "/api/knowledge/project",
        "/api/knowledge/create",
        "/api/knowledge/undo",
        "/api/knowledge/later",
        "/api/knowledge/review/settings",
    ] {
        let ohne = agent()
            .post(server.pfad_url(pfad).as_str())
            .header("Host", &format!("kalnor.localhost:{}", server.port))
            .header("X-Kalnor", "1")
            .header("Origin", server.origin().as_str())
            .header("Content-Type", "application/json")
            .config()
            .http_status_as_error(false)
            .build()
            .send("{}")
            .expect("POST ohne Cookie");
        assert_eq!(ohne.status().as_u16(), 401, "{pfad}");
        let fremd = post_json_origin(&server, &cookie, pfad, "http://boese.example");
        let _ = fremd;
    }
    let n = notiz_lesen(&server, &cookie, LOGS);
    let gross = "x".repeat(2 * 1024 * 1024);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": LOGS, "sha256": n["sha256"], "text": gross}),
    );
    assert_eq!(status, 413);
    // Knapp unter der Notizgrenze geht, darueber wird abgelehnt.
    let zu_gross = "y".repeat(1_100_000);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": LOGS, "sha256": n["sha256"], "text": zu_gross}),
    );
    assert_eq!(status, 400);
    assert_eq!(git_ok(&wurzel, &["status", "--porcelain"]), "");
    server.stoppen();
}

#[test]
fn wissen_notiz_anhaenge_datenklasse_grenzen_und_detail() {
    let (_verz, daten, cwd, home) = neues_umfeld();
    let wurzel = wissen_git_repo(&home);
    // Zusaetzlich gesperrte Dateien + Symlink fuer Sicherheitspruefungen.
    fs::create_dir_all(wurzel.join("secrets")).unwrap();
    fs::write(wurzel.join("secrets/a.md"), "---\ntitle: S\n---\nGeheim\n").unwrap();
    fs::create_dir_all(wurzel.join("_meta")).unwrap();
    fs::write(wurzel.join("_meta/x.md"), "---\ntitle: M\n---\nMeta\n").unwrap();
    std::os::unix::fs::symlink(
        wurzel.join("secrets/a.md"),
        wurzel.join("public/wissen/link.md"),
    )
    .unwrap();

    let argumente = home.join("argumente.txt");
    let eingabe = home.join("stdin.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\ncat > \"$FAKE_STDIN\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
            ("FAKE_STDIN", eingabe.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);

    // 1. Entscheidung 1a: public + deepseek -> 202, Frontmatter abgestreift, stdin genutzt.
    let (status, ok_pub) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "deepseek",
            "cwd": cwd,
            "prompt": "Fasse oeffentlich zusammen",
            "access": "none",
            "notes": ["public/wissen/oeffentlich.md"]
        }),
    );
    assert_eq!(status, 202, "{ok_pub}");
    let stdin = fs::read_to_string(&eingabe).unwrap();
    assert!(stdin.contains("Oeffentlich."), "{stdin}");
    assert!(!stdin.contains("status: active"), "{stdin}");
    let args = fs::read_to_string(&argumente).unwrap();
    assert!(args.lines().any(|z| z == "--prompt-stdin"), "{args}");
    assert!(!args.contains("Oeffentlich."), "{args}");

    // 2. work & private mit deepseek / kimi -> 403 note_class_denied (auch mit attachments_external_ok: true).
    for backend in ["deepseek", "kimi"] {
        let (status, err) = post_status(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({
                "backend": backend,
                "cwd": cwd,
                "prompt": "Frage",
                "access": "none",
                "attachments_external_ok": true,
                "notes": [
                    "public/wissen/oeffentlich.md",
                    "work/wissen/proxy.md",
                    "private/wissen/logs-begrenzen.md"
                ]
            }),
        );
        assert_eq!(status, 403, "{backend}: {err}");
        assert_eq!(err["code"], "note_class_denied", "{err}");
        assert_eq!(
            err["blocked_ids"],
            serde_json::json!(["work/wissen/proxy.md", "private/wissen/logs-begrenzen.md"])
        );
    }
    let audit = fs::read_to_string(audit_pfad(&daten)).unwrap_or_default();
    assert!(
        !audit.contains("Logs begrenzen") && !audit.contains("Compose-Dienst"),
        "Audit darf keine Notiz-Titel oder Inhalte enthalten: {audit}"
    );

    // 3. work & private mit claude, codex, local -> 202 erlaubt.
    for backend in ["claude", "codex", "local"] {
        let (status, res) = post_status(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({
                "backend": backend,
                "cwd": cwd,
                "prompt": "Frage",
                "access": "none",
                "notes": ["work/wissen/proxy.md", "private/wissen/logs-begrenzen.md"]
            }),
        );
        assert_eq!(status, 202, "{backend}: {res}");
    }

    // 4. Recherche-Modus lehnt notes und withheld_notes ab (400 Bad Request).
    fs::create_dir_all(home.join(".config/kalnor")).unwrap();
    let (status_ein, _) = post_status(
        &server,
        &cookie,
        "/api/settings/research",
        serde_json::json!({"enabled": true}),
    );
    assert_eq!(status_ein, 200);
    for feld in ["notes", "withheld_notes"] {
        let (status, _) = post_status(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({
                "backend": "claude",
                "prompt": "Suche",
                "access": "none",
                "research_browser": true,
                feld: ["public/wissen/oeffentlich.md"]
            }),
        );
        assert_eq!(status, 400, "research_browser + {feld} muss 400 liefern");
    }

    // 5. Traversal, Symlink, Duplikate, > 10 Notizen -> abgelehnt.
    for bad in ["../secrets/a.md", "secrets/a.md", "_meta/x.md"] {
        let (status, _) = post_status(
            &server,
            &cookie,
            "/api/runs",
            serde_json::json!({"backend": "claude", "cwd": cwd, "prompt": "x", "access": "none", "notes": [bad]}),
        );
        assert_eq!(status, 400, "{bad}");
    }
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend": "claude", "cwd": cwd, "prompt": "x", "access": "none", "notes": ["public/wissen/link.md"]}),
    );
    assert_eq!(status, 404);
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend": "claude", "cwd": cwd, "prompt": "x", "access": "none", "notes": ["public/wissen/oeffentlich.md", "public/wissen/oeffentlich.md"]}),
    );
    assert_eq!(status, 400);
    let elf: Vec<String> = (0..11).map(|i| format!("public/wissen/n{i}.md")).collect();
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend": "claude", "cwd": cwd, "prompt": "x", "access": "none", "notes": elf}),
    );
    assert_eq!(status, 400);

    // 6. Datei-Anhang + notes + withheld_notes auf deepseek -> withheld-Text nie im Prompt,
    //    erscheint aber verifiziert in detail_json und task bleibt sauber.
    let att_id = json_antwort(anhang_hochladen(
        &server,
        &cookie,
        "notiz.txt",
        b"Anhangtext",
    ))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, res) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "deepseek",
            "cwd": cwd,
            "prompt": "Fasse zusammen",
            "access": "none",
            "attachments": [att_id],
            "attachments_external_ok": true,
            "notes": ["public/wissen/oeffentlich.md"],
            "withheld_notes": ["private/wissen/logs-begrenzen.md"]
        }),
    );
    assert_eq!(status, 202, "{res}");
    let prompt_gesendet = fs::read_to_string(&eingabe).unwrap();
    assert!(prompt_gesendet.contains("Anhangtext"), "{prompt_gesendet}");
    assert!(
        prompt_gesendet.contains("Oeffentlich."),
        "{prompt_gesendet}"
    );
    assert!(
        !prompt_gesendet.contains("Setze max-size im Compose-Dienst."),
        "withheld_notes Text darf nie im Modell-Prompt landen: {prompt_gesendet}"
    );

    // Im Ledger als succeeded + TaskSubmitted ablegen (wie `kalnor run`), dann detail_json & follow-up pruefen.
    let session = "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    fs::create_dir_all(daten.join("sessions")).unwrap();
    fs::write(daten.join("sessions").join(format!("{session}.json")), "{}").unwrap();
    let speicher = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    let rid = RunId::parse("run_00000000000000000000000000000001").unwrap();
    speicher.anlegen(&rid).unwrap();
    lauf_in_zustand(&speicher, &rid, "succeeded");
    run_started_anhaengen(&speicher, &rid, "deepseek", Some(session), None, &cwd);
    task_submitted_anhaengen(&speicher, &rid, &prompt_gesendet, None);

    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{rid}")));
    assert_eq!(detail["task"], "Fasse zusammen");
    assert_eq!(detail["attachments"], serde_json::json!(["notiz.txt"]));
    assert_eq!(
        detail["notes"],
        serde_json::json!([{
            "id": "public/wissen/oeffentlich.md",
            "title": "Oeffentliche Notiz",
            "visibility": "oeffentlich"
        }])
    );
    assert_eq!(
        detail["withheld_notes"],
        serde_json::json!([{
            "id": "private/wissen/logs-begrenzen.md",
            "title": "Logs begrenzen",
            "visibility": "privat"
        }])
    );

    // 6b. "Ohne sie senden": nur withheld_notes auf deepseek -> 202, kein Notiztext in stdin,
    //     detail_json liefert trotzdem withheld_notes und sauberen task.
    let (status, res_only_withheld) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "deepseek",
            "cwd": cwd,
            "prompt": "Nur Frage ohne Notizen",
            "access": "none",
            "withheld_notes": ["private/wissen/logs-begrenzen.md"]
        }),
    );
    assert_eq!(status, 202, "{res_only_withheld}");
    let prompt_nur_withheld = fs::read_to_string(&eingabe).unwrap();
    assert!(!prompt_nur_withheld.contains("Setze max-size im Compose-Dienst."));
    assert!(!prompt_nur_withheld.contains("[Notiz "));
    let rid2 = RunId::parse("run_00000000000000000000000000000002").unwrap();
    speicher.anlegen(&rid2).unwrap();
    lauf_in_zustand(&speicher, &rid2, "succeeded");
    run_started_anhaengen(&speicher, &rid2, "deepseek", Some(session), None, &cwd);
    task_submitted_anhaengen(&speicher, &rid2, &prompt_nur_withheld, None);
    let detail2 = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{rid2}")));
    assert_eq!(detail2["task"], "Nur Frage ohne Notizen");
    assert!(detail2.get("notes").is_none());
    assert_eq!(
        detail2["withheld_notes"],
        serde_json::json!([{
            "id": "private/wissen/logs-begrenzen.md",
            "title": "Logs begrenzen",
            "visibility": "privat"
        }])
    );

    // 7. Follow-up auf deepseek-Lauf mit privater Notiz -> ebenfalls 403 note_class_denied; mit public -> 202.
    let (status, err) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/follow-up"),
        serde_json::json!({
            "prompt": "Nachfrage",
            "attachments_external_ok": true,
            "notes": ["private/wissen/logs-begrenzen.md"]
        }),
    );
    assert_eq!(status, 403, "{err}");
    assert_eq!(err["code"], "note_class_denied");
    let (status, ok_folge) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/follow-up"),
        serde_json::json!({
            "prompt": "Nachfrage oeffentlich",
            "notes": ["public/wissen/oeffentlich.md"]
        }),
    );
    assert_eq!(status, 202, "{ok_folge}");

    // 8. sources.json mit work.read: false -> work-Notiz abgelehnt (403).
    fs::create_dir_all(home.join(".config/kalnor")).unwrap();
    fs::write(
        home.join(".config/kalnor/sources.json"),
        serde_json::json!({
            "version": 1,
            "sources": {
                "public": {"read": true, "write": true, "root": wurzel},
                "work": {"read": false, "write": false, "root": wurzel},
                "private": {"read": true, "write": true, "root": wurzel}
            }
        })
        .to_string(),
    )
    .unwrap();
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd,
            "prompt": "x",
            "access": "none",
            "notes": ["work/wissen/proxy.md"]
        }),
    );
    assert_eq!(status, 403);

    server.stoppen();
}

#[test]
fn wissen_batch_later_und_discard_mit_undo() {
    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();

    // 1. Batch-later + undo
    let (status, a) = post_status(
        &server,
        &cookie,
        "/api/knowledge/later",
        serde_json::json!({
            "ids": ["private/inbox/alt-1.md", "private/inbox/alt-2.md"],
            "review": true
        }),
    );
    assert_eq!(status, 200, "{a}");
    assert_eq!(a["count"], 2);
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(r["counts"]["postponed"], 2);
    assert_eq!(r["done_today"], 2);

    let (status, u) = post_status(
        &server,
        &cookie,
        "/api/knowledge/later",
        serde_json::json!({
            "ids": ["private/inbox/alt-1.md", "private/inbox/alt-2.md"],
            "undo": true,
            "review": true
        }),
    );
    assert_eq!(status, 200, "{u}");
    let r = json_antwort(get_cookie(&server, &cookie, "/api/knowledge/review"));
    assert_eq!(r["counts"]["postponed"], 0);
    assert_eq!(r["done_today"], 0);

    // Ungueltige Kombination id + ids -> 400
    let (status, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/later",
        serde_json::json!({"id": "private/inbox/alt-1.md", "ids": ["private/inbox/alt-2.md"]}),
    );
    assert_eq!(status, 400);

    // 2. Batch-discard ueber zwei Scopes (private + work) -> genau ein Commit je Scope
    let id1 = "private/inbox/alt-1.md";
    let id2 = "private/inbox/alt-2.md";
    let id3 = "work/wissen/proxy.md";
    let b1 = fs::read(wurzel.join(id1)).unwrap();
    let b2 = fs::read(wurzel.join(id2)).unwrap();
    let b3 = fs::read(wurzel.join(id3)).unwrap();
    let n1 = notiz_lesen(&server, &cookie, id1);
    let n2 = notiz_lesen(&server, &cookie, id2);
    let n3 = notiz_lesen(&server, &cookie, id3);

    let commits_vorher = anzahl_commits(&wurzel);
    let (status, res) = post_status(
        &server,
        &cookie,
        "/api/knowledge/discard-batch",
        serde_json::json!({
            "items": [
                {"id": id1, "sha256": n1["sha256"]},
                {"id": id2, "sha256": n2["sha256"]},
                {"id": id3, "sha256": n3["sha256"]}
            ]
        }),
    );
    assert_eq!(status, 200, "{res}");
    assert_eq!(res["count"], 3);
    let commits = res["commits"].as_array().unwrap();
    assert_eq!(
        commits.len(),
        2,
        "genau ein Commit je betroffenem Scope: {res}"
    );
    assert_eq!(anzahl_commits(&wurzel), commits_vorher + 2);
    assert!(!wurzel.join(id1).exists());
    assert!(!wurzel.join(id2).exists());
    assert!(!wurzel.join(id3).exists());
    assert!(wurzel.join("private/archiv/alt-1.md").exists());
    assert!(wurzel.join("private/archiv/alt-2.md").exists());
    assert!(wurzel.join("work/archiv/proxy.md").exists());
    assert_eq!(git_ok(&wurzel, &["status", "--porcelain"]), "");

    // 3. Undo in umgekehrter Reihenfolge stellt alle 3 Notizen bytegleich wieder her
    for commit in commits.iter().rev() {
        let (status, u) = post_status(
            &server,
            &cookie,
            "/api/knowledge/undo",
            serde_json::json!({"commit": commit}),
        );
        assert_eq!(status, 200, "{u}");
    }
    assert_eq!(fs::read(wurzel.join(id1)).unwrap(), b1);
    assert_eq!(fs::read(wurzel.join(id2)).unwrap(), b2);
    assert_eq!(fs::read(wurzel.join(id3)).unwrap(), b3);
    assert!(!wurzel.join("private/archiv/alt-1.md").exists());
    assert!(!wurzel.join("private/archiv/alt-2.md").exists());
    assert!(!wurzel.join("work/archiv/proxy.md").exists());
    assert_eq!(git_ok(&wurzel, &["status", "--porcelain"]), "");

    server.stoppen();
}

/// Desktop-Chip, Server: `GET /api/settings/desktop` liest `desktop.v1.json` nur lesend und
/// fail-closed; der Body des Chips (desktop in mcp und mcp_write plus allow_risk) wird fuer claude
/// bei Zugriff Schreiben gestartet und als --mcp, --mcp-write, --mcp-allow-risk weitergereicht,
/// fuer die Klasse external (deepseek) abgelehnt.
#[test]
fn desktop_chip_route_liest_fail_closed_und_body_wird_geprueft_durchgereicht() {
    // claude (Broker) lehnt Datenordner unter /tmp ab: das Umfeld liegt unter target/tmp.
    let verzeichnis = tempfile::tempdir_in(tmp_basis_ausserhalb_tmp()).expect("Tempdir");
    let home = verzeichnis.path().join("home");
    let cwd = home.join("cwd");
    let daten = verzeichnis.path().join("daten");
    fs::create_dir_all(&cwd).expect("cwd anlegen");
    let schreibe = |pfad: PathBuf, text: String| {
        fs::create_dir_all(pfad.parent().expect("Elternordner")).expect("Ordner");
        fs::write(pfad, text).expect("Datei");
    };
    schreibe(
        home.join("wissen/ai/environment.json"),
        serde_json::json!({
            "repo_basis": home.join("repos"),
            "mcp": [{"name": "desktop", "agents": ["native"], "profile": ["desktop"],
                     "transport": "stdio", "command": "false", "hinweis": "Desktop."}]
        })
        .to_string(),
    );
    schreibe(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({"registry": home.join("wissen/ai/environment.json"), "profile": "desktop"})
            .to_string(),
    );
    let argumente = home.join("desktop-argumente.txt");
    let (mut server, _skript) =
        allgemein_server(&daten, &home, &argumente, &[("DEEPSEEK_API_KEY", "x")]);
    let cookie = anmelden(&server);
    // Ohne Datei: aus, leere Liste.
    let leer = json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"));
    assert_eq!(leer["enabled"], false);
    assert_eq!(leer["apps"], serde_json::json!([]));
    // Schalter aus: keine Liste. Schalter an: kleingeschriebene, exakte IDs, Muster fallen weg.
    let datei = home.join(".config/kalnor/desktop.v1.json");
    schreibe(
        datei.clone(),
        r#"{"desktop_bedienen": false, "allowlist": ["org.kde.kcalc"]}"#.to_owned(),
    );
    let aus = json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"));
    assert_eq!(aus["enabled"], false);
    schreibe(
        datei.clone(),
        r#"{"desktop_bedienen": true, "allowlist": ["org.kde.KCalc", "org.*", 7, ""]}"#.to_owned(),
    );
    let an = json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"));
    assert_eq!(an["enabled"], true);
    let ids = |w: &Value| -> Vec<String> {
        w["apps"]
            .as_array()
            .expect("apps")
            .iter()
            .filter(|a| a["state"] == "erlaubt")
            .map(|a| a["app_id"].as_str().expect("id").to_owned())
            .collect()
    };
    assert_eq!(ids(&an), ["org.kde.kcalc"], "Muster und Unsinn fallen weg");
    // Kaputte Datei: aus.
    schreibe(datei.clone(), "{kaputt".to_owned());
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"))["enabled"],
        false
    );
    // Kaputte Datei wird nie ueberschrieben: POST scheitert mit 409, Datei bleibt.
    let post = post_json(
        &server,
        &cookie,
        "/api/settings/desktop",
        serde_json::json!({"enabled": true}),
    );
    assert_eq!(post.status().as_u16(), 409);
    assert_eq!(fs::read_to_string(&datei).expect("lesen"), "{kaputt");
    // Ohne Datei bleibt die alte Allowlist-Datei im Modus allowlist (Abwaertskompatibilitaet).
    schreibe(
        datei.clone(),
        r#"{"desktop_bedienen": true, "allowlist": ["org.kde.kcalc"]}"#.to_owned(),
    );
    let alt = json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"));
    assert_eq!(alt["mode"], "allowlist");
    assert_eq!(ids(&alt), ["org.kde.kcalc"]);
    assert_eq!(alt["legacy"], true);
    // Body des Chips.
    let body = |backend: &str| {
        serde_json::json!({"backend": backend, "cwd": cwd, "prompt": "Rechne in kcalc",
            "access": "write", "mcp": ["desktop"], "mcp_write": ["desktop"], "allow_risk": true})
    };
    let ok = post_json(&server, &cookie, "/api/runs", body("claude"));
    assert_eq!(ok.status().as_u16(), 202, "{}", koerper(ok));
    let zeilen = argumente_zeilen(&argumente);
    assert!(zeilen_enthalten_paar(&zeilen, "--mcp", "desktop"));
    assert!(zeilen_enthalten_paar(&zeilen, "--mcp-write", "desktop"));
    assert!(zeilen.contains(&"--mcp-allow-risk".to_owned()));
    // Ohne allow_risk lehnt der Kern den nicht eingestuften Server ab (Chip setzt es nur mit Bestaetigung).
    let mut ohne = body("claude");
    ohne.as_object_mut().expect("Objekt").remove("allow_risk");
    assert_eq!(
        post_json(&server, &cookie, "/api/runs", ohne)
            .status()
            .as_u16(),
        400
    );
    // Klasse external bekommt den Server nie, auch nicht mit Bestaetigung.
    assert_eq!(
        post_json(&server, &cookie, "/api/runs", body("deepseek"))
            .status()
            .as_u16(),
        400
    );
    // Zustimmung je Auftrag: Dauer aus zeitlimit_s des Servers (aufgerundet), Standard 10.
    schreibe(
        datei.clone(),
        r#"{"desktop_bedienen": true, "allowlist": ["org.kde.kcalc"]}"#.to_owned(),
    );
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"))["minutes"],
        10
    );
    schreibe(
        datei.clone(),
        r#"{"desktop_bedienen": true, "allowlist": ["org.kde.kcalc"], "zeitlimit_s": 250}"#
            .to_owned(),
    );
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"))["minutes"],
        5
    );
    let mit_sitzung = |backend: &str, app: &str, minuten: u64| {
        let mut b = body(backend);
        b["desktop_session"] = serde_json::json!({"app_id": app, "minutes": minuten});
        b
    };
    let ok = post_json(
        &server,
        &cookie,
        "/api/runs",
        mit_sitzung("claude", "Org.KDE.kcalc", 5),
    );
    assert_eq!(ok.status().as_u16(), 202, "{}", koerper(ok));
    let zeilen = argumente_zeilen(&argumente);
    assert!(zeilen_enthalten_paar(
        &zeilen,
        "--desktop-session",
        "org.kde.kcalc"
    ));
    assert!(zeilen_enthalten_paar(&zeilen, "--desktop-minutes", "5"));
    // Ungueltig: Dauer, App-ID, deepseek, ohne gewaehlten schreibenden desktop-Server, unbekanntes Feld.
    for schlecht in [
        mit_sitzung("claude", "org.kde.kcalc", 0),
        mit_sitzung("claude", "org.kde.kcalc", 61),
        mit_sitzung("claude", "org.kde kcalc", 5),
        mit_sitzung("claude", "", 5),
        mit_sitzung("deepseek", "org.kde.kcalc", 5),
        {
            let mut b = mit_sitzung("claude", "org.kde.kcalc", 5);
            b["mcp_write"] = serde_json::json!([]);
            b
        },
        {
            let mut b = mit_sitzung("claude", "org.kde.kcalc", 5);
            b["desktop_session"]["alles"] = serde_json::json!(true);
            b
        },
    ] {
        let antwort = post_json(&server, &cookie, "/api/runs", schlecht.clone());
        assert!(
            antwort.status().is_client_error(),
            "{schlecht}: {}",
            antwort.status()
        );
    }
    // Stand und Stopp: ohne Desktop-Sitzung inaktiv bzw. 404; ungueltige ID 400.
    let stand = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/runs/run_00000000000000000000000000000001/desktop",
    ));
    assert_eq!(stand["active"], false);
    let stopp = post_json(
        &server,
        &cookie,
        "/api/runs/run_00000000000000000000000000000001/desktop/stop",
        serde_json::json!({}),
    );
    assert_eq!(stopp.status().as_u16(), 404);
    assert_eq!(
        post_json(
            &server,
            &cookie,
            "/api/runs/x/desktop/stop",
            serde_json::json!({})
        )
        .status()
        .as_u16(),
        400
    );
    server.stoppen();
}

/// Einstellungen Desktop-Bedienung: Modus, Listen, Vorgabe-Freigabe mit Bestaetigung, atomar 0600,
/// andere Felder bleiben, laufende Apps ueber die Fensterliste (Mock) mit Einstufung.
#[test]
fn desktop_einstellungen_post_modus_listen_und_laufende_apps() {
    use std::os::unix::fs::PermissionsExt as _;
    let verzeichnis = tempfile::tempdir_in(tmp_basis_ausserhalb_tmp()).expect("Tempdir");
    let home = verzeichnis.path().join("home");
    let daten = verzeichnis.path().join("daten");
    fs::create_dir_all(home.join(".config/kalnor")).expect("Konfig");
    let fenster = |klasse: &str, titel: &str| {
        serde_json::json!({"uuid": format!("{{{klasse}}}"), "klasse": klasse, "titel": titel,
            "x": 0.0, "y": 0.0, "b": 100.0, "h": 100.0, "aktiv": false})
    };
    let liste = home.join("fenster.json");
    fs::write(
        &liste,
        serde_json::json!([
            fenster("org.kde.kcalc", "Rechner"),
            fenster("org.kde.kate", "Notizen"),
            fenster("org.kde.kate", "Zweites"),
            fenster("firefox", "Geheime Bank"),
            fenster("org.kde.konsole", "root"),
            fenster("signal-desktop", "Chat"),
            fenster("org.kde.dolphin", "Kalnor"),
            fenster("plasmashell", "Desktop"),
            fenster("chrome-abc-default", "Web-App"),
            fenster("chatgpt", "Chat")
        ])
        .to_string(),
    )
    .expect("Fensterliste");
    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_DESKTOP_FENSTER_DATEI",
            liste.to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);
    let datei = home.join(".config/kalnor/desktop.v1.json");
    let desk = |s: &Server, c: &str| json_antwort(get_cookie(s, c, "/api/settings/desktop"));
    let setze = |s: &Server, c: &str, b: Value| post_json(s, c, "/api/settings/desktop", b);

    // Ohne Datei: aus, Standardmodus sperrliste, Gruppen sichtbar (feste Sperre nur lesend).
    let leer = desk(&server, &cookie);
    assert_eq!(leer["enabled"], false);
    assert_eq!(leer["mode"], "sperrliste");
    assert!(leer["fixed"].as_array().expect("fixed").len() >= 4);
    let namen = |w: &Value, feld: &str| -> Vec<String> {
        w[feld]
            .as_array()
            .expect("Gruppen")
            .iter()
            .map(|g| g["name"].as_str().expect("name").to_owned())
            .collect()
    };
    assert_eq!(
        namen(&leer, "preset"),
        ["browser", "mail", "messenger", "finanz", "ki", "ide"]
    );
    assert!(namen(&leer, "fixed").contains(&"shell".to_owned()));
    let fest_ids: Vec<&str> = leer["fixed"]
        .as_array()
        .expect("fixed")
        .iter()
        .flat_map(|g| g["entries"].as_array().expect("entries"))
        .map(|e| e["key"].as_str().expect("key"))
        .collect();
    for id in [
        "plasmashell",
        "krunner",
        "kwin_wayland",
        "xdg-desktop-portal",
        "org.kde.kded",
        "ksmserver-logout-greeter",
        "org.kde.ksmserver",
    ] {
        assert!(fest_ids.contains(&id), "{id} fehlt in der festen Sperre");
    }

    // CSRF: ohne Origin/X-Kalnor abgelehnt.
    let ohne = post_json_ohne_origin(&server, &cookie, "/api/settings/desktop");
    assert!(ohne.status().as_u16() == 403 || ohne.status().as_u16() == 400);
    assert!(!datei.exists());

    // Einschalten legt die Datei an (0600) und haelt den Modus ausdruecklich fest.
    assert_eq!(
        setze(&server, &cookie, serde_json::json!({"enabled": true}))
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        fs::metadata(&datei).expect("Datei").permissions().mode() & 0o777,
        0o600
    );
    let wert: Value =
        serde_json::from_str(&fs::read_to_string(&datei).expect("lesen")).expect("JSON");
    assert_eq!(wert["desktop_bedienen"], true);
    assert_eq!(wert["modus"], "sperrliste");
    assert_eq!(wert["apps"], serde_json::json!({}));
    assert_eq!(desk(&server, &cookie)["enabled"], true);

    // Fremde Felder bleiben erhalten; geschrieben wird die eine App-Tabelle.
    fs::write(
        &datei,
        r#"{"desktop_bedienen": true, "zeitlimit_s": 250, "audit_datei": "/x/audit.jsonl"}"#,
    )
    .expect("schreiben");
    let r = setze(
        &server,
        &cookie,
        serde_json::json!({"apps": [{"app_id": "Org.KDE.Kate", "state": "gesperrt"}]}),
    );
    assert_eq!(r.status().as_u16(), 200, "{}", koerper(r));
    let lies = || -> Value {
        serde_json::from_str(&fs::read_to_string(&datei).expect("lesen")).expect("JSON")
    };
    let wert = lies();
    assert_eq!(wert["zeitlimit_s"], 250);
    assert_eq!(wert["audit_datei"], "/x/audit.jsonl");
    assert_eq!(
        wert["apps"],
        serde_json::json!({"org.kde.kate": "gesperrt"})
    );

    // Laufende Apps: gruppiert, mit Einstufung; Titel gesperrter Apps fehlen.
    let apps_lesen = || json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop/apps"));
    let finde = |apps: &Value, id: &str| -> Value {
        apps["apps"]
            .as_array()
            .expect("apps")
            .iter()
            .find(|a| a["app_id"] == id)
            .unwrap_or_else(|| panic!("{id} fehlt: {apps}"))
            .clone()
    };
    let apps = apps_lesen();
    assert_eq!(apps["available"], true);
    assert_eq!(finde(&apps, "org.kde.kcalc")["blocked"], false);
    assert_eq!(finde(&apps, "org.kde.kcalc")["title"], "Rechner");
    assert_eq!(finde(&apps, "org.kde.kate")["stage"], "eigene");
    assert_eq!(finde(&apps, "org.kde.kate")["windows"], 2);
    assert_eq!(finde(&apps, "firefox")["stage"], "vorgabe");
    assert_eq!(finde(&apps, "firefox")["title"], "");
    assert_eq!(finde(&apps, "signal-desktop")["stage"], "vorgabe");
    assert_eq!(finde(&apps, "org.kde.konsole")["stage"], "fest");
    assert_eq!(
        finde(&apps, "org.kde.dolphin")["stage"],
        "fest",
        "Titel Kalnor"
    );
    assert_eq!(finde(&apps, "plasmashell")["stage"], "fest");
    assert_eq!(finde(&apps, "chrome-abc-default")["stage"], "vorgabe");
    assert_eq!(finde(&apps, "chatgpt")["stage"], "vorgabe", "KI-Gruppe");

    // Vorgabe freigeben (Zustand erlaubt) braucht die Bestaetigung.
    let tabelle = |eintraege: &[(&str, &str)]| -> Value {
        Value::Array(
            eintraege
                .iter()
                .map(|(i, z)| serde_json::json!({"app_id": i, "state": z}))
                .collect(),
        )
    };
    let ohne_ok = setze(
        &server,
        &cookie,
        serde_json::json!({"apps": tabelle(&[("firefox", "erlaubt")])}),
    );
    assert_eq!(ohne_ok.status().as_u16(), 400);
    assert!(koerper(ohne_ok).contains("confirm_release"));
    assert!(
        !fs::read_to_string(&datei)
            .expect("lesen")
            .contains("firefox")
    );
    let ok = setze(
        &server,
        &cookie,
        serde_json::json!({"apps": tabelle(&[("firefox", "erlaubt")]), "confirm_release": true}),
    );
    assert_eq!(ok.status().as_u16(), 200);
    assert_eq!(lies()["apps"], serde_json::json!({"firefox": "erlaubt"}));
    assert_eq!(
        finde(&apps_lesen(), "firefox")["blocked"],
        false,
        "freigegeben"
    );
    // Bereits Freigegebenes bleibt ohne neue Bestaetigung stehen; Rest aendern geht frei.
    let ok = setze(
        &server,
        &cookie,
        serde_json::json!({"apps": tabelle(&[("firefox", "erlaubt"), ("org.kde.kate", "gesperrt")])}),
    );
    assert_eq!(ok.status().as_u16(), 200, "{}", koerper(ok));
    // Zuruecknehmen (Eintrag weg = wieder Vorgabe) braucht keine Bestaetigung.
    assert_eq!(
        setze(&server, &cookie, serde_json::json!({"apps": []}))
            .status()
            .as_u16(),
        200
    );
    assert_eq!(finde(&apps_lesen(), "firefox")["blocked"], true);

    // Widerspruch (dieselbe App erlaubt und gesperrt) wird abgelehnt, nichts geschrieben.
    let vorher = fs::read_to_string(&datei).expect("lesen");
    for schlecht in [
        tabelle(&[("org.kde.kate", "erlaubt"), ("ORG.kde.kate", "gesperrt")]),
        tabelle(&[("a", "vielleicht")]),
        tabelle(&[("org.*", "erlaubt")]),
        tabelle(&[("", "erlaubt")]),
    ] {
        let r = setze(&server, &cookie, serde_json::json!({"apps": schlecht}));
        assert_eq!(r.status().as_u16(), 400, "{schlecht}");
    }
    let r = setze(
        &server,
        &cookie,
        serde_json::json!({"apps": tabelle(&[("kate", "erlaubt"), ("kate", "gesperrt")])}),
    );
    assert!(koerper(r).contains("widerspruch"));
    // Fest gesperrte Apps lassen sich nie eintragen, weder erlaubt noch gesperrt.
    for fest in [
        "org.kde.konsole",
        "plasmashell",
        "xdg-desktop-portal-kde",
        "Kalnor",
    ] {
        for z in ["erlaubt", "gesperrt"] {
            let r = setze(
                &server,
                &cookie,
                serde_json::json!({"apps": tabelle(&[(fest, z)]), "confirm_release": true}),
            );
            assert_eq!(r.status().as_u16(), 400, "{fest} {z}");
        }
    }
    assert_eq!(fs::read_to_string(&datei).expect("lesen"), vorher);

    // Allowlist-Modus: nicht gelistet = gesperrt; erlaubt wirkt.
    let ok = setze(
        &server,
        &cookie,
        serde_json::json!({"mode": "allowlist", "apps": tabelle(&[("org.kde.kcalc", "erlaubt"), ("org.kde.kate", "gesperrt")])}),
    );
    assert_eq!(ok.status().as_u16(), 200);
    let d = desk(&server, &cookie);
    assert_eq!(d["mode"], "allowlist");
    assert_eq!(d["apps"].as_array().expect("apps").len(), 2);
    let apps = apps_lesen();
    assert_eq!(finde(&apps, "org.kde.kate")["blocked"], true);
    assert_eq!(finde(&apps, "org.kde.kcalc")["blocked"], false);
    assert_eq!(finde(&apps, "org.kde.konsole")["stage"], "fest");
    assert_eq!(
        finde(&apps, "signal-desktop")["blocked"],
        true,
        "nicht gelistet, im Modus allowlist gesperrt"
    );

    // Ungueltige Koerper: unbekanntes Feld, leer, falscher Modus, altes Feld.
    for schlecht in [
        serde_json::json!({"x": 1}),
        serde_json::json!({}),
        serde_json::json!({"mode": "alles"}),
        serde_json::json!({"allowlist": ["a"]}),
        serde_json::json!({"apps": [{"app_id": "a"}]}),
    ] {
        assert_eq!(setze(&server, &cookie, schlecht).status().as_u16(), 400);
    }
    // Audit.
    let audit = warte_auf_audit(&daten, "desktop_settings_set");
    assert!(audit.contains("\"result\":\"ok\""));
    server.stoppen();
}

/// Einstellungen Desktop-Bedienung, Struktur: eine Tabelle mit Zustand je App, Auswahl mit Suche statt Tippen
/// (Freitext nur im Menue "Mehr" der Auswahl), keine alten Listenfelder, kein innerHTML, echte Umlaute,
/// keine Backticks in sichtbaren Texten, Route fuer installierte Apps.
#[test]
fn desktop_einstellungen_haben_eine_tabelle_auswahl_und_keine_id_wueste() {
    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");
    let mod_rs = include_str!("../../src/web/mod.rs");
    let abschnitt = html
        .split("<section id=\"ein-desktop\"")
        .nth(1)
        .and_then(|t| t.split("</section>").next())
        .expect("Abschnitt ein-desktop");
    for id in [
        "ein-desktop-an",
        "ein-desktop-m-sperrliste",
        "ein-desktop-m-allowlist",
        "ein-desktop-tabelle",
        "ein-desktop-add",
        "ein-desktop-wahl",
        "ein-desktop-suche",
        "ein-desktop-zu",
        "ein-desktop-wahlliste",
        "ein-desktop-frei",
        "ein-desktop-frage",
    ] {
        assert!(abschnitt.contains(&format!("id=\"{id}\"")), "{id} fehlt");
    }
    for weg in [
        "ein-desktop-liste",
        "ein-desktop-vorgabe",
        "ein-desktop-fest",
        "ein-desktop-app\"",
    ] {
        assert!(!abschnitt.contains(weg), "alter Block {weg} noch da");
    }
    assert!(!abschnitt.contains('`'), "Backtick im sichtbaren Text");
    for ersatz in ["ae", "oe", "ue"] {
        // ASCII-Ersatz fuer Umlaute in deutschen Woertern des Abschnitts
        for wort in abschnitt.split(|c: char| !c.is_alphabetic()) {
            let w = wort.to_lowercase();
            assert!(
                !(w.len() > 4
                    && w.contains(ersatz)
                    && [
                        "fuer",
                        "waehl",
                        "hinzufueg",
                        "pruef",
                        "aender",
                        "koenn",
                        "loesch"
                    ]
                    .iter()
                    .any(|b| w.contains(b))),
                "ASCII-Ersatz in {wort}"
            );
        }
    }
    // Freitext nur im Menue der Auswahl
    let mehr = abschnitt
        .split("<details class=\"ein-desktop-mehr\"")
        .nth(1)
        .and_then(|t| t.split("</details>").next())
        .expect("Menue Mehr");
    assert!(mehr.contains("id=\"ein-desktop-frei\""));
    assert!(
        !abschnitt
            .replace(mehr, "")
            .contains("id=\"ein-desktop-frei\"")
    );
    // JS: Render ohne innerHTML, Tabelle als Quelle, Route der installierten Apps
    let render = js
        .split("function renderDesktopEinstellung()")
        .nth(1)
        .and_then(|t| t.split("\nfunction desktopEinstellungVerdrahten()").next())
        .expect("renderDesktopEinstellung");
    assert!(!render.contains("innerHTML") && !render.contains("insertAdjacentHTML"));
    assert!(js.contains("api(\"/api/settings/desktop/installed\")"));
    assert!(js.contains("api(\"/api/settings/desktop/apps\")"));
    assert!(!js.contains("blocklist") && !js.contains("lists.release"));
    assert!(mod_rs.contains("\"/api/settings/desktop/installed\""));
    assert!(mod_rs.contains("get(werkzeuge::desktop_installiert_lesen)"));
    // Der Chip nutzt die Einstufung des Servers (laufende Apps), keine zweite Pruefung im Browser
    assert!(js.contains("desktopChipApps(apps, gelistet, config.namen)"));
}

/// Migration alt -> neu: Alte Felder werden beim Lesen in die eine App-Tabelle ueberfuehrt, ein Widerspruch
/// gilt als gesperrt (fail-closed) und wird gemeldet; geschrieben wird nur noch das neue Format, andere
/// Felder bleiben, atomar mit 0600.
#[test]
fn desktop_migration_alter_felder_widerspruch_ist_gesperrt_und_schreiben_nur_neu() {
    use std::os::unix::fs::PermissionsExt as _;
    let verzeichnis = tempfile::tempdir_in(tmp_basis_ausserhalb_tmp()).expect("Tempdir");
    let home = verzeichnis.path().join("home");
    let daten = verzeichnis.path().join("daten");
    fs::create_dir_all(home.join(".config/kalnor")).expect("Konfig");
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let datei = home.join(".config/kalnor/desktop.v1.json");
    fs::write(
        &datei,
        r#"{"desktop_bedienen": true, "zeitlimit_s": 250,
            "allowlist": ["org.kde.kcalc", "org.kde.kate", "firefox", "org.kde.konsole"],
            "sperrliste": ["Org.KDE.Kate", "org.kde.okular"],
            "vorgabe_freigeben": ["signal-desktop"]}"#,
    )
    .expect("schreiben");
    let d = json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"));
    assert_eq!(d["mode"], "allowlist", "allowlist ohne modus bleibt");
    assert_eq!(d["legacy"], true);
    let zustand = |id: &str| -> Value {
        d["apps"]
            .as_array()
            .expect("apps")
            .iter()
            .find(|a| a["app_id"] == id)
            .map_or(Value::Null, |a| a["state"].clone())
    };
    assert_eq!(zustand("org.kde.kcalc"), "erlaubt");
    assert_eq!(
        zustand("org.kde.kate"),
        "gesperrt",
        "Widerspruch: fail-closed"
    );
    assert_eq!(d["conflicts"], serde_json::json!(["org.kde.kate"]));
    assert_eq!(zustand("org.kde.okular"), "gesperrt");
    assert_eq!(zustand("signal-desktop"), "erlaubt");
    assert_eq!(
        zustand("firefox"),
        Value::Null,
        "frueher wirkungslos, nicht uebernommen"
    );
    assert_eq!(zustand("org.kde.konsole"), Value::Null, "fest");
    assert_eq!(
        d["discarded"],
        serde_json::json!(["firefox", "org.kde.konsole"])
    );
    // Schreiben (hier nur der Schalter) ueberfuehrt in das neue Format; andere Felder bleiben.
    let r = post_json(
        &server,
        &cookie,
        "/api/settings/desktop",
        serde_json::json!({"enabled": true}),
    );
    assert_eq!(r.status().as_u16(), 200);
    let wert: Value =
        serde_json::from_str(&fs::read_to_string(&datei).expect("lesen")).expect("JSON");
    for alt in ["allowlist", "sperrliste", "vorgabe_freigeben"] {
        assert!(wert.get(alt).is_none(), "{alt} geschrieben");
    }
    assert_eq!(wert["zeitlimit_s"], 250);
    assert_eq!(wert["modus"], "allowlist");
    assert_eq!(
        wert["apps"],
        serde_json::json!({"org.kde.kcalc": "erlaubt", "org.kde.kate": "gesperrt",
            "org.kde.okular": "gesperrt", "signal-desktop": "erlaubt"})
    );
    assert_eq!(
        fs::metadata(&datei).expect("Datei").permissions().mode() & 0o777,
        0o600
    );
    let d = json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"));
    assert_eq!(d["legacy"], false);
    assert_eq!(d["conflicts"], serde_json::json!([]));
    server.stoppen();
}

/// Installierte Apps: Route liest `.desktop`-Dateien (XDG_DATA_HOME und XDG_DATA_DIRS), blendet NoDisplay und
/// Hidden aus, nutzt StartupWMClass als Alias, liefert nie Exec und stuft mit der zentralen Pruefung ein.
#[test]
fn desktop_installierte_apps_aus_desktop_dateien() {
    let verzeichnis = tempfile::tempdir_in(tmp_basis_ausserhalb_tmp()).expect("Tempdir");
    let home = verzeichnis.path().join("home");
    let daten = verzeichnis.path().join("daten");
    let nutzer = home.join("daten-nutzer");
    let system = verzeichnis.path().join("system");
    for ordner in [nutzer.join("applications"), system.join("applications")] {
        fs::create_dir_all(&ordner).expect("Ordner");
    }
    fs::create_dir_all(home.join(".config/kalnor")).expect("Konfig");
    let eintrag = |extra: &str, name: &str| {
        format!(
            "[Desktop Entry]\nType=Application\nName={name}\nIcon=symbol\nExec=geheim --start\nCategories=Qt;Utility;\n{extra}"
        )
    };
    let schreibe = |ordner: &PathBuf, datei: &str, text: String| {
        fs::write(ordner.join("applications").join(datei), text).expect("Datei");
    };
    schreibe(&nutzer, "org.kde.kate.desktop", eintrag("", "Kate"));
    schreibe(
        &system,
        "org.kde.kate.desktop",
        eintrag("", "Kate (System)"),
    );
    schreibe(
        &system,
        "versteckt.desktop",
        eintrag("NoDisplay=true\n", "Versteckt"),
    );
    schreibe(&system, "weg.desktop", eintrag("Hidden=true\n", "Weg"));
    schreibe(
        &system,
        "org.mozilla.firefox.desktop",
        eintrag("StartupWMClass=Firefox\n", "Firefox"),
    );
    schreibe(&system, "org.kde.konsole.desktop", eintrag("", "Konsole"));
    schreibe(&system, "kein.txt", "x".to_owned());
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("XDG_DATA_HOME", nutzer.to_str().expect("Pfad")),
            ("XDG_DATA_DIRS", system.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);
    let roh = koerper(get_cookie(
        &server,
        &cookie,
        "/api/settings/desktop/installed",
    ));
    assert!(
        !roh.contains("geheim"),
        "keine Exec-Zeile ausliefern: {roh}"
    );
    let w: Value = serde_json::from_str(&roh).expect("JSON");
    let apps = w["apps"].as_array().expect("apps");
    let ids: Vec<&str> = apps
        .iter()
        .map(|a| a["app_id"].as_str().expect("id"))
        .collect();
    assert_eq!(
        ids,
        ["org.mozilla.firefox", "org.kde.kate", "org.kde.konsole"],
        "nach Name sortiert"
    );
    assert!(!ids.contains(&"versteckt") && !ids.contains(&"weg") && !ids.contains(&"kein"));
    let finde = |id: &str| -> &Value { apps.iter().find(|a| a["app_id"] == id).expect(id) };
    assert_eq!(
        finde("org.kde.kate")["name"],
        "Kate",
        "Nutzerordner gewinnt"
    );
    assert_eq!(finde("org.kde.kate")["icon"], "symbol");
    assert_eq!(finde("org.kde.kate")["category"], "Utility");
    assert_eq!(finde("org.kde.kate")["blocked"], false);
    assert_eq!(finde("org.mozilla.firefox")["alias"], "firefox");
    assert_eq!(finde("org.mozilla.firefox")["stage"], "vorgabe");
    assert_eq!(finde("org.kde.konsole")["stage"], "fest");
    assert!(
        apps.iter()
            .all(|a| a.get("exec").is_none() && a.get("Exec").is_none()),
        "nur Name, ID, Icon, Kategorie"
    );
    // Die Tabelle zeigt den Namen aus den installierten Apps.
    assert_eq!(
        post_json(
            &server,
            &cookie,
            "/api/settings/desktop",
            serde_json::json!({"enabled": true, "apps": [{"app_id": "org.kde.kate", "state": "gesperrt"}]})
        )
        .status()
        .as_u16(),
        200
    );
    let d = json_antwort(get_cookie(&server, &cookie, "/api/settings/desktop"));
    assert_eq!(d["apps"][0]["name"], "Kate");
    server.stoppen();
}

/// Regressionen fuer Paket A (GUI-Usability-Fixpaket): keine Funktionskollision bei Verlauf,
/// lesbare Segment-Tabs, ausgeblendete Details auf Vollflaechen, App-Picker-Schliessen und Begriffe.
#[test]
fn gui_usability_paket_a_regressionen() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");

    // 1. Einstellungen-Verlauf hat eigenen Namen und kollidiert nicht mit Monatsverlauf
    assert!(js.contains("function renderEinVerlauf()"));
    assert_eq!(js.matches("function renderVerlauf(").count(), 1);
    assert!(js.contains("renderEinVerlauf();"));

    // 2 & 3. Aktiver Tab bleibt bei Hover lesbar, Einstellungs-Reiter hat aktiven Stil
    assert!(css.contains(
        ".segment-knopf:hover:not([aria-selected=\"true\"]):not([aria-pressed=\"true\"])"
    ));
    assert!(css.contains(".ein-reiter[aria-selected=\"true\"]"));
    assert!(css.contains(".segment-knopf[aria-selected=\"true\"]"));

    // 4. Zugriffs-Chip bleibt in jedem Workspace waehlbar (auto_knowledge verfuegbar)
    assert!(css.contains(".cchip-zugriff:disabled"));
    assert!(!js.contains("locked without a project"));
    assert!(js.contains("auto_knowledge"));

    // 5. Modell-Popover mit hoeherem max-height und scrollIntoView
    assert!(css.contains("max-height: min(70dvh, 540px);"));
    assert!(js.contains("scrollIntoView({ block: \"nearest\" })"));

    // 6. Details-Zone auf Vollflaechen ausgeblendet
    for ansicht in ["kosten", "einstellungen", "durchsicht"] {
        assert!(css.contains(&format!(".app[data-ansicht=\"{ansicht}\"] .zone-details")));
        assert!(css.contains(&format!(".app[data-ansicht=\"{ansicht}\"] #griff-details")));
        assert!(css.contains(&format!(".app[data-ansicht=\"{ansicht}\"] .details-leiste")));
    }

    // 7. Desktop-Bedienung aus daempft Unterbereich; Picker hat Schliessen-Knopf
    assert!(css.contains(".ein-desktop-block:has(#ein-desktop-an:not(:checked)) .ein-unter"));
    assert!(html.contains("id=\"ein-desktop-zu\""));
    assert!(js.contains("$(\"ein-desktop-zu\")"));

    // 8. Begriffe, Kuerzelmenue, Fokusring, Ghost-Buttons
    assert!(
        html.contains("<h2 id=\"neu-titel\" data-i18n=\"dialog.new_run\">Set up conversation</h2>")
    );
    assert!(html.contains("<kbd>Enter</kbd> (Liste)"));
    assert!(html.contains("<kbd>Enter</kbd> (Eingabe)"));
    assert!(css.contains("#griff-details:focus-visible"));
    assert!(css.contains(".kontingente-karten .quota-werte > .knopf"));
}

#[test]
fn eingabebilder_route_detail_und_cli_bruecke() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::create_dir_all(&daten).expect("daten");
    let argv_datei = home.join("argv.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\ncat > /dev/null\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGV\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );

    // Zwei Laeufe im Ledger anlegen: einer mit Eingabebildern, einer ohne.
    let run_mit = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let run_ohne = "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let speicher = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("Ledger");
    for id_str in [run_mit, run_ohne] {
        let rid = RunId::parse(id_str).expect("RunId");
        speicher.anlegen(&rid).expect("anlegen");
        let lease = speicher.lease_nehmen(&rid, "t", 60_000).expect("lease");
        speicher
            .uebergang(&rid, "starting", 0, lease.epoche, "t")
            .expect("starting");
        speicher
            .uebergang(&rid, "running", 1, lease.epoche, "t")
            .expect("running");
        run_started_anhaengen(&speicher, &rid, "claude", None, None, &cwd);
        task_submitted_anhaengen(&speicher, &rid, "Analysiere Bild", None);
    }

    let bild_ordner = daten.join("bilder").join(run_mit);
    fs::create_dir_all(&bild_ordner).expect("bilder ordner");
    fs::set_permissions(&bild_ordner, fs::Permissions::from_mode(0o700)).expect("0700");
    let png = test_png_mit_meta();
    let jpg =
        b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00\xff\xd9".to_vec();
    fs::write(bild_ordner.join("input_2.jpg"), &jpg).expect("input_2.jpg");
    fs::write(bild_ordner.join("input_1.png"), &png).expect("input_1.png");
    fs::write(
        bild_ordner.join("input_4.png"),
        b"<html><script>alert(1)</script></html>",
    )
    .expect("nicht-bild");
    let fremd = daten.join("fremd_input.png");
    fs::write(&fremd, &png).expect("fremd");
    std::os::unix::fs::symlink(&fremd, bild_ordner.join("input_3.png")).expect("symlink");

    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGV", argv_datei.to_str().expect("Pfad")),
        ],
    );
    let cookie = anmelden(&server);

    // 1. Unangemeldet -> 401
    let ohne_auth = agent()
        .get(
            server
                .pfad_url(&format!("/api/runs/{run_mit}/input-images/1"))
                .as_str(),
        )
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .call()
        .expect("GET");
    assert_eq!(ohne_auth.status().as_u16(), 401);

    // 2. Gueltige Eingabebilder + Sicherheitsheader
    let mut r1 = get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{run_mit}/input-images/1"),
    );
    assert_eq!(r1.status().as_u16(), 200);
    assert_eq!(antwort_kopf(&r1, "content-type"), "image/png");
    assert_eq!(antwort_kopf(&r1, "x-content-type-options"), "nosniff");
    assert_eq!(antwort_kopf(&r1, "cache-control"), "no-store");
    assert_eq!(antwort_kopf(&r1, "content-disposition"), "inline");
    assert_eq!(
        antwort_kopf(&r1, "cross-origin-resource-policy"),
        "same-origin"
    );
    assert!(antwort_kopf(&r1, "content-security-policy").contains("img-src 'self'"));
    assert_eq!(r1.body_mut().read_to_vec().unwrap(), png);

    let mut r2 = get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{run_mit}/input-images/2"),
    );
    assert_eq!(r2.status().as_u16(), 200);
    assert_eq!(antwort_kopf(&r2, "content-type"), "image/jpeg");
    assert_eq!(r2.body_mut().read_to_vec().unwrap(), jpg);

    // 3. Symlink, Nicht-Bild, ungueltige Nummern -> 404; ungueltige Lauf-ID -> 400
    for nr in ["3", "4", "5", "0", "21", "01", "1.png", "abc"] {
        let res = get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{run_mit}/input-images/{nr}"),
        );
        assert_eq!(res.status().as_u16(), 404, "nr={nr}");
    }
    assert_eq!(
        get_cookie(&server, &cookie, "/api/runs/ungueltig/input-images/1")
            .status()
            .as_u16(),
        400
    );

    // 4. detail_json liefert task_images sortiert (und laesst es ohne Bilder weg)
    let detail_mit = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{run_mit}"),
    ));
    assert_eq!(
        detail_mit["task_images"],
        serde_json::json!([
            {"nr": 1, "url": format!("/api/runs/{run_mit}/input-images/1")},
            {"nr": 2, "url": format!("/api/runs/{run_mit}/input-images/2")},
        ])
    );
    let detail_ohne = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{run_ohne}"),
    ));
    assert!(detail_ohne.get("task_images").is_none());

    // 5. Bildanhang hochladen + Start ohne Text -> --image-attachment <id> wird an CLI uebergeben
    let up = json_antwort(anhang_hochladen(&server, &cookie, "screen.png", &png));
    let id = up["id"].as_str().expect("id").to_owned();
    let start = post_json(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({"backend":"deepseek","model":"deepseek-flash","cwd":cwd,"prompt":"","access":"none","attachments":[id],"attachments_external_ok":true}),
    );
    assert_eq!(start.status().as_u16(), 202);
    let argv = fs::read_to_string(&argv_datei).expect("argv");
    let zeilen: Vec<&str> = argv.lines().collect();
    assert!(
        zeilen
            .windows(2)
            .any(|w| w == ["--image-attachment", id.as_str()]),
        "argv ohne --image-attachment: {zeilen:?}"
    );

    server.stoppen();
}

#[test]
fn composer_bilder_ui_paste_und_csp() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");
    let mod_rs = include_str!("../../src/web/mod.rs");

    // accept-Attribute im Composer und Folgeauftrag
    for id in ["id=\"c-datei\"", "id=\"folge-datei\""] {
        let zeile = html
            .lines()
            .find(|z| z.contains(id))
            .unwrap_or_else(|| panic!("{id} fehlt"));
        for wert in [
            ".png,.jpg,.jpeg,.webp,.gif",
            "image/png,image/jpeg,image/webp,image/gif",
        ] {
            assert!(zeile.contains(wert), "{id} ohne {wert}: {zeile}");
        }
    }
    assert!(html.contains("data-f=\"bilder\" class=\"auftrag-bilder\""));

    // JS: Bildendungen, Strg+V-Paste, Thumbnails, Vision-Hinweis, keine CSP-Verstoesse
    assert!(js.contains(
        "const ANH_BILD_ENDUNGEN = [\".png\", \".jpg\", \".jpeg\", \".webp\", \".gif\"]"
    ));
    assert!(!js.contains("Bilder werden noch nicht unterstützt."));
    assert!(js.contains("addEventListener(\"paste\""));
    assert!(js.contains("clipboardData.items"));
    assert!(js.contains("getAsFile()"));
    assert!(js.contains("zwischenablage-"));
    assert!(js.contains("anhang-bild"));
    assert!(js.contains("daten.task_images"));
    assert!(js.contains("auftrag-bild-link"));
    assert!(js.contains("auftrag-bild"));
    assert!(js.contains("The selected model does not support images."));
    assert!(!js.contains("innerHTML"));
    assert!(!js.contains("blob:"));

    // CSP unveraendert strikt
    assert!(mod_rs.contains("img-src 'self'"));
    assert!(!mod_rs.contains("img-src 'self' data:"));
    assert!(!mod_rs.contains("img-src 'self' blob:"));

    // CSS fuer Thumbnails und Auftragsbilder
    assert!(css.contains(".anhang-bild {"));
    assert!(css.contains(".auftrag-bilder {"));
    assert!(css.contains(".auftrag-bild {"));
}

#[test]
fn wissen_mitgeben_logik_und_auswahlbereich() {
    let js = include_str!("../../src/web/app.js");
    let logik = js
        .split("/* ---------- Wissen mitgeben: Logik ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Wissen mitgeben: Ende ---------- */")
                .next()
        })
        .expect("Logik fuer Wissen mitgeben");
    for verboten in ["document", "window", "localStorage", "$(", "el("] {
        assert!(
            !logik.contains(verboten),
            "reine Wissen-mitgeben-Logik enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test von wissen_mitgeben.js uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!(
            "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n/* ---------- Wissen mitgeben: Logik ----------{logik}\n{}",
            include_str!("../js/wissen_mitgeben.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien in wissen_mitgeben.js schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

#[test]
fn wissen_stufe_c_und_b_reste_ui_und_csp() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");

    for id in [
        "id=\"c-notiz-knopf\"",
        "id=\"folge-notiz-knopf\"",
        "id=\"c-pop-notiz\"",
        "id=\"folge-pop-notiz\"",
        "id=\"c-notizen\"",
        "id=\"folge-notizen\"",
        "id=\"c-notiz-sperre\"",
        "id=\"folge-notiz-sperre\"",
        "id=\"w-auswahl-leiste\"",
        "id=\"w-auswahl-spaeter\"",
        "id=\"w-auswahl-verwerfen\"",
        "id=\"w-auswahl-aufheben\"",
        "data-f=\"notizen\"",
        "data-f=\"zurueckgehalten\"",
    ] {
        assert!(html.contains(id), "index.html ohne {id}");
    }
    assert!(html.contains("Confirm items individually, next to the full text."));

    // Undo-Sekundenzaehler entfernt, Hinweiszeile laeuft still per setTimeout
    assert!(!html.contains("hinweis-rest"));
    assert!(!css.contains(".hinweis-rest"));
    assert!(!js.contains("hinweis-rest"));
    assert!(js.contains("function hinweisTimerStarten()"));
    assert!(js.contains("window.setTimeout(hinweisEnde"));

    // Widerspruch-Block ent-ockert (neutrale Werkbuch-Tokens)
    let wsp = css
        .split(".w-widerspruch {")
        .nth(1)
        .and_then(|t| t.split("/* ---------- Wissen schreiben").next())
        .expect("Widerspruch-CSS");
    assert!(!wsp.contains("--warnung_vollzugriff") && !wsp.contains("--warnung_flaeche"));
    assert!(wsp.contains("--rand_bedienelement") && wsp.contains("--flaeche"));

    // Stufe C + Stufe B-Reste im Client, ohne CSP-Verstoesse
    assert!(!js.contains("whether A or B is right"));
    for muster in [
        "knowledge.atlas.attach_note",
        "knowledge.atlas.detach_note",
        "Review",
        "Review the open conflict in the attached note",
        "Check the attached note",
        "/api/knowledge/discard-batch",
        "/api/knowledge/later",
        "mitgegeben: ",
        "held back: ",
        "withheld_notes",
    ] {
        assert!(js.contains(muster), "app.js ohne {muster}");
    }
    assert!(!html.contains(" style="));
    assert!(!js.contains("innerHTML"));
    assert!(!css.contains("999px"));
}

#[test]
fn konversation_export_liefert_kette_bereinigt_gefiltert_und_prueft_eingaben() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run1 = RunId::parse("run_00000000000000000000000000000091").expect("Run1");
    let run2 = RunId::parse("run_00000000000000000000000000000092").expect("Run2");
    let unbekannt_id = "run_00000000000000000000000000000099";
    let geheim_muster = ["sk", "-", "test1234567890abcdef1234567890"].concat();
    let withheld_prompt = concat!(
        "Erste Frage\n\n",
        "--- KALNOR-NOTIZEN {\"notes\":[],\"withheld_notes\":[{\"id\":\"priv/geheim.md\",",
        "\"title\":\"Geheime Privatnotiz\",\"visibility\":\"private\"}]} ---\n",
        "--- ENDE KALNOR-NOTIZEN ---",
    );
    {
        use kalnor_protocol::ereignis::{LaufBeendet, LaufEndStatus};
        let speicher = ledger_direkt(&daten);
        speicher.anlegen(&run1).expect("anlegen 1");
        run_started_anhaengen(
            &speicher,
            &run1,
            "claude",
            Some("s1"),
            Some("claude-sonnet-4-6"),
            &cwd,
        );
        task_submitted_anhaengen(&speicher, &run1, withheld_prompt, None);
        ergebnis_ereignis(
            &speicher,
            &run1,
            2,
            Payload::AssistantText(AssistentText {
                text: format!("Erste Antwort mit Schluessel {geheim_muster}"),
                partial: None,
            }),
        );
        ergebnis_ereignis(
            &speicher,
            &run1,
            3,
            Payload::RunFinished(LaufBeendet {
                status: LaufEndStatus::Completed,
                exit_code: Some(0),
                signal: None,
                detail: Wert::Unbekannt,
                reported_cost_micro_usd: None,
                failure: None,
            }),
        );

        speicher.anlegen(&run2).expect("anlegen 2");
        run_started_anhaengen(
            &speicher,
            &run2,
            "claude",
            Some("s1"),
            Some("claude-sonnet-4-6"),
            &cwd,
        );
        task_submitted_anhaengen(&speicher, &run2, "Zweite Nachfrage", Some(run1.as_str()));
        ergebnis_ereignis(
            &speicher,
            &run2,
            2,
            Payload::AssistantText(AssistentText {
                text: "Zweite Antwort".to_owned(),
                partial: None,
            }),
        );
        ergebnis_ereignis(
            &speicher,
            &run2,
            3,
            Payload::RunFinished(LaufBeendet {
                status: LaufEndStatus::Completed,
                exit_code: Some(0),
                signal: None,
                detail: Wert::Unbekannt,
                reported_cost_micro_usd: None,
                failure: None,
            }),
        );
    }

    let mut server = server_starten(&daten, &home, &[]);
    let pfad_run2 = format!("/api/runs/{}/export?format=md", run2.as_str());

    // Ohne Session-Cookie: 401 wie bei /answer.
    assert_eq!(get(&server, &pfad_run2).status().as_u16(), 401);
    let cookie = anmelden(&server);

    // Gueltiger Export der Multi-Turn-Kette ueber run2 (Default format und ?format=md).
    let r = get_cookie(&server, &cookie, &pfad_run2);
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(
        antwort_kopf(&r, "content-type"),
        "text/markdown; charset=utf-8"
    );
    let disp = antwort_kopf(&r, "content-disposition");
    assert!(
        disp.contains(&format!(
            "attachment; filename=\"kalnor-{}.md\"",
            run2.as_str()
        )),
        "Content-Disposition unerwartet: {disp}"
    );
    let text = koerper(r);
    assert!(text.contains("Erste Frage"), "{text}");
    assert!(text.contains("Erste Antwort"), "{text}");
    assert!(text.contains("Zweite Nachfrage"), "{text}");
    assert!(text.contains("Zweite Antwort"), "{text}");
    let pos1 = text.find("Erste Frage").expect("pos1");
    let pos2 = text.find("Erste Antwort").expect("pos2");
    let pos3 = text.find("Zweite Nachfrage").expect("pos3");
    let pos4 = text.find("Zweite Antwort").expect("pos4");
    assert!(
        pos1 < pos2 && pos2 < pos3 && pos3 < pos4,
        "Reihenfolge: {text}"
    );

    // Keine withheld_notes oder Block-JSON-Header.
    assert!(!text.contains("priv/geheim.md"), "{text}");
    assert!(!text.contains("Geheime Privatnotiz"), "{text}");
    assert!(!text.contains("withheld_notes"), "{text}");
    assert!(!text.contains("KALNOR-NOTIZEN"), "{text}");

    // API-Key-Muster wird redigiert.
    assert!(!text.contains(&geheim_muster), "{text}");
    assert!(text.contains("[geschwärzt:"), "{text}");

    // Default ohne ?format-Parameter liefert ebenfalls 200.
    let r_default = get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/export", run1.as_str()),
    );
    assert_eq!(r_default.status().as_u16(), 200);

    // Ungueltiges format -> 400; unbekannter Query-Parameter -> 400; ungueltige/unbekannte ID -> 400/404.
    assert_eq!(
        get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{}/export?format=json", run1.as_str())
        )
        .status()
        .as_u16(),
        400
    );
    assert_eq!(
        get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{}/export?extra=1", run1.as_str())
        )
        .status()
        .as_u16(),
        400
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/api/runs/ungueltig/export")
            .status()
            .as_u16(),
        400
    );
    assert_eq!(
        get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{unbekannt_id}/export")
        )
        .status()
        .as_u16(),
        404
    );

    // Same-Origin SVG-Favicons (D1.7): 401 ohne Anmeldung, 200 mit image/svg+xml nach Anmeldung.
    for fav in ["/favicon.svg", "/favicon-aktiv.svg", "/favicon-wartet.svg"] {
        assert_eq!(get(&server, fav).status().as_u16(), 401, "{fav}");
        let rf = get_cookie(&server, &cookie, fav);
        assert_eq!(rf.status().as_u16(), 200, "{fav}");
        assert_eq!(
            antwort_kopf(&rf, "content-type"),
            "image/svg+xml; charset=utf-8",
            "{fav}"
        );
        let svg = koerper(rf);
        assert!(
            svg.starts_with("<svg ") && !svg.contains("<script"),
            "{fav}"
        );
    }

    server.stoppen();
}

#[test]
fn wissen_atlas_health_metadata_und_frontmatter_speichern() {
    let html = include_str!("../../src/web/index.html");
    assert!(
        html.contains("&#x1F1FA;&#x1F1F8; English"),
        "English language option should use US flag per guideline"
    );
    assert!(
        html.contains("&#x1F1E9;&#x1F1EA; Deutsch"),
        "German language option should stay intact"
    );

    let (_verz, _daten, _home, wurzel, mut server, cookie) = schreib_umfeld();
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/knowledge"));
    let health = &liste["health"];
    assert!(health["total"].as_u64().unwrap() >= 1);
    assert!(health["today"].as_str().unwrap().len() == 10);
    for key in [
        "confirmed",
        "drafts",
        "outdated",
        "due_soon",
        "conflicts",
        "recent_week",
    ] {
        assert!(health[key].is_u64(), "missing health.{key}: {health}");
    }

    let first_id = liste["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["kind"] == "aktuell" && n["conflict"] == false && n["readonly"] == false)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let first = liste["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == first_id)
        .unwrap();
    assert!(first["scope"].is_string());
    assert!(first.get("type").is_some());
    assert!(first.get("stale_after").is_some());
    assert!(first["tags"].is_array());
    assert!(first["links"].is_array());

    let detail = notiz_lesen(&server, &cookie, &first_id);
    let sha = detail["sha256"].as_str().unwrap().to_owned();
    let orig_text = detail["text"].as_str().unwrap().to_owned();
    let commits_vor = anzahl_commits(&wurzel);

    // Invalid frontmatter inputs fail closed with no commit.
    for (bad, expected) in [
        (
            serde_json::json!({"id": first_id, "sha256": sha, "text": orig_text, "stale_after": "not-a-date"}),
            400,
        ),
        (
            serde_json::json!({"id": first_id, "sha256": sha, "text": orig_text, "status": "bogus"}),
            400,
        ),
        (
            serde_json::json!({"id": first_id, "sha256": sha, "text": orig_text, "title": "DEEPSEEK_API_KEY=sk-1234567890abcdef123456"}),
            422,
        ),
    ] {
        let (st, _) = post_status(&server, &cookie, "/api/knowledge/save", bad);
        assert_eq!(st, expected);
    }
    assert_eq!(anzahl_commits(&wurzel), commits_vor);

    // Valid atomic frontmatter + body save succeeds and updates metadata.
    let updated_body = format!("{orig_text}\n\nSee [[alpha-note]].\n");
    let (st, saved) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({
            "id": first_id,
            "sha256": sha,
            "text": updated_body,
            "title": "Atlas Updated Title",
            "status": "active",
            "note_type": "wissen",
            "tags": ["atlas", "ui"],
            "stale_after": "2027-06-30"
        }),
    );
    assert_eq!(st, 200, "{saved}");
    assert_eq!(saved["ok"], true);
    assert_eq!(anzahl_commits(&wurzel), commits_vor + 1);

    let after = notiz_lesen(&server, &cookie, &first_id);
    assert_eq!(after["title"], "Atlas Updated Title");
    assert_eq!(after["state"], "bestaetigt");
    assert_eq!(after["type"], "wissen");
    assert_eq!(after["stale_after"], "2027-06-30");
    assert_eq!(after["tags"], serde_json::json!(["atlas", "ui"]));
    assert!(
        after["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l == "alpha-note")
    );

    // Stale sha256 returns 409 Conflict.
    let (st_conflict, _) = post_status(
        &server,
        &cookie,
        "/api/knowledge/save",
        serde_json::json!({"id": first_id, "sha256": sha, "text": "overwrite"}),
    );
    assert_eq!(st_conflict, 409);

    server.stoppen();
}

#[test]
fn knowledge_atlas_js_logik_und_sicherheit() {
    let src = include_str!("../../src/web/app/knowledge_atlas.js");
    for bad in [
        "innerHTML",
        "insertAdjacentHTML",
        "style=",
        "eval(",
        "document.write",
    ] {
        assert!(!src.contains(bad), "knowledge_atlas.js contains {bad}");
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/app/knowledge_atlas.js");
    let script = format!(
        r#"import assert from "node:assert/strict";
import {{
  computeHealth, daysUntil, computeBacklinks, filterAndSortNotes,
  buildMapGraph, findWikilinkQuery, buildAskPrompt, addDaysIso
}} from "file://{}";

const today = "2027-01-01";
assert.equal(addDaysIso(today, 90), "2027-04-01");
assert.equal(daysUntil("2027-01-06", today), 5);
assert.equal(daysUntil("2026-12-30", today), -2);
assert.equal(daysUntil("bad", today), null);

const notes = [
  {{ id: "public/a.md", name: "a", title: "Alpha", kind: "aktuell", scope: "public", project: "core", state: "bestaetigt", updated: "2027-01-01", stale_after: "2027-06-01", outdated: false, conflict: false, links: ["b"] }},
  {{ id: "work/b.md", name: "b", title: "Beta", kind: "aktuell", scope: "work", project: "core", state: "entwurf", updated: "2026-12-28", stale_after: "2027-01-05", outdated: false, conflict: false, links: [] }},
  {{ id: "private/c.md", name: "c", title: "Gamma", kind: "aktuell", scope: "private", project: "ops", state: "bestaetigt", updated: "2026-10-01", stale_after: "2026-12-01", outdated: true, conflict: true, links: ["a"] }},
];

const h = computeHealth(notes, today);
assert.equal(h.total, 3);
assert.equal(h.confirmed, 2);
assert.equal(h.drafts, 1);
assert.equal(h.outdated, 1);
assert.equal(h.dueSoon, 1);
assert.equal(h.conflicts, 1);
assert.equal(h.recentWeek, 2);

const bl = computeBacklinks(notes, notes[1]);
assert.equal(bl.length, 1);
assert.equal(bl[0].id, "public/a.md");

assert.equal(filterAndSortNotes(notes, {{ healthFilter: "due", today }}).length, 2);
assert.equal(filterAndSortNotes(notes, {{ healthFilter: "conflicts", today }}).length, 1);
assert.equal(filterAndSortNotes(notes, {{ scopeFilter: "work", today }}).length, 1);
assert.equal(filterAndSortNotes(notes, {{ recentOnly: true, today }}).length, 2);

const ov = buildMapGraph(notes, null, today);
assert.equal(ov.mode, "overview");
assert.equal(ov.nodes.length, 2);

const cl = buildMapGraph(notes, {{ kind: "cluster", key: "core", label: "core" }}, today);
assert.equal(cl.mode, "cluster");
assert.equal(cl.nodes.length, 2);

const nf = buildMapGraph(notes, {{ kind: "note", id: "public/a.md" }}, today);
assert.equal(nf.mode, "note");
assert.equal(nf.nodes.length, 2);

const wl = findWikilinkQuery("See [[alp", 9);
assert.deepEqual(wl, {{ start: 4, end: 9, query: "alp" }});
assert.equal(findWikilinkQuery("Closed [[alpha]] ok", 19), null);

const p = buildAskPrompt("How does caching work?", notes.slice(0, 2));
assert.ok(p.includes("public/a.md"));
assert.ok(p.includes("How does caching work?"));
"#,
        path.display()
    );
    let out = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "node test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
