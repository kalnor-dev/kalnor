//! Unit tests for `web::konfig_ui`.

use super::*;

#[test]
fn geheimnisse_geben_keinen_klartext_zurueck_und_wahren_kommentare() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pfad = tmp.path().join("secrets/keys.env");
    fs::create_dir_all(pfad.parent().expect("parent")).expect("mkdir");
    fs::write(&pfad, "# Kommentar\nEXISTING_KEY=alter-wert\n").expect("write");

    secret_in_datei_setzen(&pfad, "TRIPO_API_KEY", "geheim-12345").expect("set");
    let liste = geheimnis_liste_bauen(&pfad, STANDARD_KEYS);
    let json_str = serde_json::to_string(&liste).expect("json");
    assert!(!json_str.contains("geheim-12345"));
    assert!(!json_str.contains("alter-wert"));
    assert!(json_str.contains("TRIPO_API_KEY"));

    let inhalt = fs::read_to_string(&pfad).expect("read");
    assert!(inhalt.contains("# Kommentar"));
    assert!(inhalt.contains("TRIPO_API_KEY=geheim-12345"));
    let mode = fs::metadata(&pfad).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    secret_aus_datei_entfernen(&pfad, "TRIPO_API_KEY").expect("del");
    let inhalt2 = fs::read_to_string(&pfad).expect("read2");
    assert!(inhalt2.contains("# Kommentar"));
    assert!(!inhalt2.contains("TRIPO_API_KEY"));
}

#[test]
fn wissen_init_und_sources_setzen_weisen_traversal_ab() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let konfig = home.join(".config/kalnor");
    fs::create_dir_all(&konfig).expect("konfig");

    let err = wissen_init_in(&konfig, home, "~/../draussen");
    assert!(err.is_err());

    let (pfad, erstellt) = wissen_init_in(&konfig, home, "~/Dokumente/mein-wissen").expect("init");
    assert_eq!(pfad, "~/Dokumente/mein-wissen");
    assert!(erstellt.contains(&"INDEX.md".to_owned()));
    assert!(home.join("Dokumente/mein-wissen/public").is_dir());

    let ws =
        workspace_zusammenfassen(&konfig, &home.join(".local/state/kalnor"), home).expect("ws");
    assert_eq!(ws["sources"]["configured"], json!(true));
    assert_eq!(
        ws["sources"]["knowledge_root"],
        json!("~/Dokumente/mein-wissen")
    );
}

#[test]
fn mcp_upsert_toggle_und_delete_roundtrip() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let env_datei = tmp.path().join("environment.json");
    let secrets_dir = tmp.path().join("secrets");

    mcp_bearbeiten_in(
        &env_datei,
        &McpForm {
            action: "upsert".to_owned(),
            name: "sample-stdio".to_owned(),
            transport: "stdio".to_owned(),
            command: "npx".to_owned(),
            args: vec!["-y".to_owned(), "sample-mcp".to_owned()],
            url: String::new(),
            env: BTreeMap::from([("SAMPLE_TOKEN".to_owned(), "${SAMPLE_TOKEN}".to_owned())]),
            headers: BTreeMap::new(),
            note: "Sample server".to_owned(),
            enabled: Some(true),
        },
    )
    .expect("upsert");

    let sum = mcps_zusammenfassen(&env_datei, &secrets_dir, tmp.path()).expect("sum");
    assert_eq!(sum["servers"].as_array().map(Vec::len), Some(1));
    assert_eq!(sum["servers"][0]["enabled"], json!(true));
    assert_eq!(
        sum["servers"][0]["secret_keys"][0]["name"],
        json!("SAMPLE_TOKEN")
    );
    assert_eq!(sum["servers"][0]["secret_keys"][0]["set"], json!(false));

    secret_in_datei_setzen(&secrets_dir.join("mcp.env"), "SAMPLE_TOKEN", "val-1")
        .expect("secret set");
    let sum_set = mcps_zusammenfassen(&env_datei, &secrets_dir, tmp.path()).expect("sum_set");
    assert_eq!(sum_set["servers"][0]["secret_keys"][0]["set"], json!(true));

    mcp_bearbeiten_in(
        &env_datei,
        &McpForm {
            action: "toggle".to_owned(),
            name: "sample-stdio".to_owned(),
            transport: String::new(),
            command: String::new(),
            args: vec![],
            url: String::new(),
            env: BTreeMap::new(),
            headers: BTreeMap::new(),
            note: String::new(),
            enabled: None,
        },
    )
    .expect("toggle");
    let sum2 = mcps_zusammenfassen(&env_datei, &secrets_dir, tmp.path()).expect("sum2");
    assert_eq!(sum2["servers"][0]["enabled"], json!(false));

    mcp_bearbeiten_in(
        &env_datei,
        &McpForm {
            action: "delete".to_owned(),
            name: "sample-stdio".to_owned(),
            transport: String::new(),
            command: String::new(),
            args: vec![],
            url: String::new(),
            env: BTreeMap::new(),
            headers: BTreeMap::new(),
            note: String::new(),
            enabled: None,
        },
    )
    .expect("delete");
    let sum3 = mcps_zusammenfassen(&env_datei, &secrets_dir, tmp.path()).expect("sum3");
    assert_eq!(sum3["servers"].as_array().map(Vec::len), Some(0));
}

#[test]
fn mcp_http_und_sse_transport_sowie_platzhalter_schutz() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let env_datei = tmp.path().join("environment.json");
    let secrets_dir = tmp.path().join("secrets");

    // HTTP und SSE mit Platzhalter-Auth sind erlaubt.
    for (name, transport, url, token) in [
        (
            "api-http",
            "http",
            "https://mcp.example.com/mcp",
            "HTTP_TOK",
        ),
        ("api-sse", "sse", "https://mcp.example.com/sse", "SSE_TOK"),
    ] {
        mcp_bearbeiten_in(
            &env_datei,
            &McpForm {
                action: "upsert".to_owned(),
                name: name.to_owned(),
                transport: transport.to_owned(),
                command: String::new(),
                args: vec![],
                url: url.to_owned(),
                env: BTreeMap::new(),
                headers: BTreeMap::from([(
                    "Authorization".to_owned(),
                    format!("Bearer ${{{token}}}"),
                )]),
                note: String::new(),
                enabled: Some(true),
            },
        )
        .expect("upsert http/sse");
    }
    let sum = mcps_zusammenfassen(&env_datei, &secrets_dir, tmp.path()).expect("sum");
    assert_eq!(sum["servers"].as_array().map(Vec::len), Some(2));
    assert_eq!(sum["servers"][0]["transport"], json!("http"));
    assert_eq!(sum["servers"][1]["transport"], json!("sse"));

    // Klartext-Secret in env oder Authorization-Header wird abgelehnt.
    let err_env = mcp_bearbeiten_in(
        &env_datei,
        &McpForm {
            action: "upsert".to_owned(),
            name: "bad-env".to_owned(),
            transport: "stdio".to_owned(),
            command: "npx".to_owned(),
            args: vec![],
            url: String::new(),
            env: BTreeMap::from([("API_KEY".to_owned(), "klartext-123".to_owned())]),
            headers: BTreeMap::new(),
            note: String::new(),
            enabled: Some(true),
        },
    );
    assert!(err_env.is_err());

    let err_hdr = mcp_bearbeiten_in(
        &env_datei,
        &McpForm {
            action: "upsert".to_owned(),
            name: "bad-hdr".to_owned(),
            transport: "http".to_owned(),
            command: String::new(),
            args: vec![],
            url: "https://mcp.example.com/mcp".to_owned(),
            env: BTreeMap::new(),
            headers: BTreeMap::from([(
                "Authorization".to_owned(),
                "Bearer klartext-token".to_owned(),
            )]),
            note: String::new(),
            enabled: Some(true),
        },
    );
    assert!(err_hdr.is_err());

    // Ungueltiger Transport und ungueltige URL werden abgelehnt.
    let err_tr = mcp_bearbeiten_in(
        &env_datei,
        &McpForm {
            action: "upsert".to_owned(),
            name: "bad-tr".to_owned(),
            transport: "ftp".to_owned(),
            command: String::new(),
            args: vec![],
            url: "https://mcp.example.com/mcp".to_owned(),
            env: BTreeMap::new(),
            headers: BTreeMap::new(),
            note: String::new(),
            enabled: Some(true),
        },
    );
    assert!(err_tr.is_err());

    let err_url = mcp_bearbeiten_in(
        &env_datei,
        &McpForm {
            action: "upsert".to_owned(),
            name: "bad-url".to_owned(),
            transport: "sse".to_owned(),
            command: String::new(),
            args: vec![],
            url: "javascript:alert(1)".to_owned(),
            env: BTreeMap::new(),
            headers: BTreeMap::new(),
            note: String::new(),
            enabled: Some(true),
        },
    );
    assert!(err_url.is_err());
}

#[test]
fn mcp_vorlagen_sind_neutral_und_valide() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let env_datei = tmp.path().join("environment.json");
    let vorlagen = neutrale_mcp_vorlagen();
    let text = vorlagen.to_string().to_ascii_lowercase();
    for verboten in [
        "gitea",
        "home-assistant",
        "ha_mcp",
        "proxmox",
        "synology",
        "192.168.",
    ] {
        assert!(
            !text.contains(verboten),
            "Verbotener Name in Vorlagen: {verboten}"
        );
    }
    let arr = vorlagen.as_array().expect("templates array");
    assert!(arr.len() >= 5);
    assert!(arr.iter().any(|t| t["transport"] == "http"));
    assert!(arr.iter().any(|t| t["transport"] == "sse"));
    assert!(arr.iter().any(|t| t["transport"] == "stdio"));
    for t in arr {
        let args: Vec<String> = t["args"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        mcp_bearbeiten_in(
            &env_datei,
            &McpForm {
                action: "upsert".to_owned(),
                name: t["name"].as_str().expect("name").to_owned(),
                transport: t["transport"].as_str().expect("transport").to_owned(),
                command: t["command"].as_str().unwrap_or("").to_owned(),
                args,
                url: t["url"].as_str().unwrap_or("").to_owned(),
                env: json_string_map(t.get("env")),
                headers: json_string_map(t.get("headers")),
                note: t["note"].as_str().unwrap_or("").to_owned(),
                enabled: Some(true),
            },
        )
        .expect("jede Vorlage muss valide speicherbar sein");
    }
}

#[test]
fn skills_anlegen_bearbeiten_importieren_und_loeschen() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let primaer = home.join(".config/kalnor/skills");
    let extern_dir = home.join(".config/kalnor/skills-extern");
    fs::create_dir_all(extern_dir.join("ext-skill")).expect("ext");
    fs::write(
        extern_dir.join("ext-skill/SKILL.md"),
        "---\nname: ext-skill\ndescription: Extern\n---\n\nText\n",
    )
    .expect("write ext");

    // Neu anlegen (strukturiert).
    let neu = skill_bearbeiten_in(
        &primaer,
        home,
        &SkillForm {
            action: "upsert".to_owned(),
            slug: "code-review".to_owned(),
            name: "Code Review".to_owned(),
            description: "Prueft Diffs systematisch".to_owned(),
            body: "# Ablauf\n\n1. Lesen\n".to_owned(),
            content: String::new(),
            overwrite: false,
        },
    );
    assert!(neu.is_ok());

    // Doppeltes Anlegen ohne overwrite -> Existiert (409).
    let doppelt = skill_bearbeiten_in(
        &primaer,
        home,
        &SkillForm {
            action: "upsert".to_owned(),
            slug: "code-review".to_owned(),
            name: "Code Review".to_owned(),
            description: "Neu".to_owned(),
            body: "Body".to_owned(),
            content: String::new(),
            overwrite: false,
        },
    );
    assert!(matches!(doppelt, Err(SkillFehler::Existiert(ref s)) if s == "code-review"));

    // Bearbeiten mit overwrite: true.
    let edit = skill_bearbeiten_in(
        &primaer,
        home,
        &SkillForm {
            action: "upsert".to_owned(),
            slug: "code-review".to_owned(),
            name: "Code Review".to_owned(),
            description: "Aktualisiert: v2".to_owned(),
            body: "# Neu\n".to_owned(),
            content: String::new(),
            overwrite: true,
        },
    );
    assert!(edit.is_ok());

    // Import aus rohem SKILL.md (Slug automatisch aus name abgeleitet).
    let imp = skill_bearbeiten_in(
        &primaer,
        home,
        &SkillForm {
            action: "import".to_owned(),
            slug: String::new(),
            name: String::new(),
            description: String::new(),
            body: String::new(),
            content: "---\nname: Release Check\ndescription: Prueft Releases\n---\n\n## Schritte\n"
                .to_owned(),
            overwrite: false,
        },
    );
    let imp_val = imp.ok().expect("import ok");
    assert_eq!(imp_val["slug"], json!("release-check"));

    // Ungueltiger Import ohne Frontmatter wird abgelehnt.
    let bad_imp = skill_bearbeiten_in(
        &primaer,
        home,
        &SkillForm {
            action: "import".to_owned(),
            slug: String::new(),
            name: String::new(),
            description: String::new(),
            body: String::new(),
            content: "# Kein Frontmatter\n".to_owned(),
            overwrite: false,
        },
    );
    assert!(matches!(
        bad_imp,
        Err(SkillFehler::Status(StatusCode::BAD_REQUEST, _))
    ));

    // Liste zeigt editierbare + externe Skills.
    let wurzeln = vec![primaer.clone(), extern_dir];
    let liste = skills_zusammenfassen(&primaer, &wurzeln, home);
    let arr = liste["skills"].as_array().expect("skills array");
    assert_eq!(arr.len(), 3);
    let detail = skill_detail_lesen_in(&primaer, &wurzeln, "code-review", home).expect("detail");
    assert_eq!(detail["description"], json!("Aktualisiert: v2"));
    assert_eq!(detail["editable"], json!(true));
    let ext_detail =
        skill_detail_lesen_in(&primaer, &wurzeln, "ext-skill", home).expect("ext detail");
    assert_eq!(ext_detail["editable"], json!(false));

    // Traversal-Slug wird abgelehnt.
    assert!(skill_detail_lesen_in(&primaer, &wurzeln, "../etc", home).is_err());

    // Loeschen entfernt Datei und leeren Ordner.
    let del = skill_bearbeiten_in(
        &primaer,
        home,
        &SkillForm {
            action: "delete".to_owned(),
            slug: "release-check".to_owned(),
            name: String::new(),
            description: String::new(),
            body: String::new(),
            content: String::new(),
            overwrite: false,
        },
    );
    assert!(del.is_ok());
    assert!(!primaer.join("release-check").exists());
}

#[test]
fn standard_schluessel_sind_neutral_und_ohne_homelab_spezifika() {
    for verboten in ["GITEA_TOKEN", "HA_MCP_URL", "GEMINI_API_KEY"] {
        assert!(!STANDARD_KEYS.contains(&verboten), "{verboten} in KEYS");
        assert!(!STANDARD_MCPS.contains(&verboten), "{verboten} in MCPS");
    }
    for erwartet in [
        "DEEPSEEK_API_KEY",
        "KIMI_API_KEY",
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
    ] {
        assert!(STANDARD_KEYS.contains(&erwartet), "{erwartet} fehlt");
    }
    assert_eq!(STANDARD_MCPS, &["GITHUB_TOKEN"]);
}

#[test]
fn mcp_url_header_sicherheit_und_metadaten_erhalt() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let env_datei = tmp.path().join("environment.json");

    // Leerer Host oder eingebettete Zugangsdaten in URL werden abgelehnt.
    for bad_url in [
        "https://",
        "http://:8080/mcp",
        "https://user:pass@mcp.example.com/mcp",
    ] {
        assert!(
            !gueltige_mcp_url(bad_url),
            "URL muss abgelehnt werden: {bad_url}"
        );
    }
    assert!(gueltige_mcp_url("https://mcp.example.com/sse"));
    assert!(gueltige_mcp_url("${MY_MCP_URL}"));

    // Sensible Header wie Proxy-Authorization, Cookie, X-Auth lehnen Klartext ab;
    // kleingeschriebene Schemas mit Platzhalter werden akzeptiert.
    for hdr in ["Proxy-Authorization", "Cookie", "X-Auth", "X-Service-Key"] {
        assert!(header_ist_sensibel(hdr), "Header muss sensibel sein: {hdr}");
    }
    assert!(header_wert_nutzt_platzhalter("token ${MY_TOK}"));
    assert!(header_wert_nutzt_platzhalter("basic ${MY_BASIC}"));
    assert!(!header_wert_nutzt_platzhalter("token klartext"));

    // Bestehendes oauth (http) und repo_path (stdio mit {repo}) bleiben beim Editieren erhalten.
    fs::write(
        &env_datei,
        serde_json::to_string_pretty(&json!({
            "mcp": [
                {
                    "name": "oauth-srv",
                    "transport": "http",
                    "url": "https://mcp.example.com/mcp",
                    "agents": ["claude", "native"],
                    "profile": ["desktop"],
                    "oauth": { "claude": { "client_id": "cid-1" } }
                },
                {
                    "name": "repo-srv",
                    "transport": "stdio",
                    "command": "python3",
                    "args": ["{repo}/server.py"],
                    "repo_path": "owner/tool",
                    "agents": ["native"],
                    "profile": ["desktop"]
                }
            ]
        }))
        .expect("json"),
    )
    .expect("write");

    mcp_bearbeiten_in(
        &env_datei,
        &McpForm {
            action: "upsert".to_owned(),
            name: "oauth-srv".to_owned(),
            transport: "http".to_owned(),
            command: String::new(),
            args: vec![],
            url: "https://mcp.example.com/v2".to_owned(),
            env: BTreeMap::new(),
            headers: BTreeMap::from([("Authorization".to_owned(), "token ${TOK}".to_owned())]),
            note: "Updated".to_owned(),
            enabled: Some(true),
        },
    )
    .expect("edit oauth-srv");

    mcp_bearbeiten_in(
        &env_datei,
        &McpForm {
            action: "upsert".to_owned(),
            name: "repo-srv".to_owned(),
            transport: "stdio".to_owned(),
            command: "python3".to_owned(),
            args: vec!["{repo}/server.py".to_owned()],
            url: String::new(),
            env: BTreeMap::new(),
            headers: BTreeMap::new(),
            note: "Keep repo".to_owned(),
            enabled: Some(true),
        },
    )
    .expect("edit repo-srv");

    let obj = json_objekt_lesen(&env_datei).expect("read");
    let arr = obj["mcp"].as_array().expect("arr");
    assert_eq!(arr[0]["oauth"]["claude"]["client_id"], json!("cid-1"));
    assert_eq!(arr[1]["repo_path"], json!("owner/tool"));
}

#[test]
fn skills_import_behandelt_bom_und_lehnt_steuerzeichen_ab() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let primaer = home.join(".config/kalnor/skills");

    // UTF-8 BOM wird sauber entfernt.
    let bom_ok = skill_bearbeiten_in(
            &primaer,
            home,
            &SkillForm {
                action: "import".to_owned(),
                slug: String::new(),
                name: String::new(),
                description: String::new(),
                body: String::new(),
                content: "\u{feff}---\r\nname: Bom Skill\r\ndescription: Windows UTF-8\r\n---\r\n\r\n# Inhalt\r\n"
                    .to_owned(),
                overwrite: false,
            },
        );
    assert!(
        bom_ok.is_ok(),
        "BOM-Import muss gelingen: {:?}",
        bom_ok.err().map(|_| "err")
    );

    // Steuerzeichen im Frontmatter-Namen werden auch beim Roh-Import abgelehnt.
    let ctrl_err = skill_bearbeiten_in(
        &primaer,
        home,
        &SkillForm {
            action: "import".to_owned(),
            slug: "ctrl-bad".to_owned(),
            name: String::new(),
            description: String::new(),
            body: String::new(),
            content: "---\nname: \"Bad\\u0007Name\"\ndescription: ok\n---\n\nText\n".to_owned(),
            overwrite: false,
        },
    );
    assert!(matches!(
        ctrl_err,
        Err(SkillFehler::Status(StatusCode::BAD_REQUEST, _))
    ));
}

#[test]
fn env_secret_roundtrip_preserves_special_characters() {
    let t = tempfile::tempdir().unwrap();
    let pfad = t.path().join("keys.env");
    let values = [
        ("SIMPLE_KEY", "sk-123456"),
        ("QUOTED_KEY", "val with \"quotes\" and \\slash\\"),
        ("TRAIL_KEY", "end\\"),
        ("HASH_KEY", "abc#def $HOME 'single'"),
    ];
    for (k, v) in values {
        secret_in_datei_setzen(&pfad, k, v).unwrap();
    }
    let parsed = crate::konfig::lese_env_datei(&pfad);
    for (k, v) in values {
        assert_eq!(parsed.get(k).map(String::as_str), Some(v), "key {k}");
    }
    let keys = parse_env_keys(&pfad);
    assert_eq!(keys.len(), values.len());
}

#[test]
fn registriere_geheimnisse_aus_verzeichnis_und_update_schwaerzen_custom_tokens() {
    let t = tempfile::tempdir().unwrap();
    let secrets = t.path().join("secrets");
    fs::create_dir_all(&secrets).unwrap();
    fs::write(
        secrets.join("keys.env"),
        "CUSTOM_GATEWAY_KEY=gwCustomNonPrefixed987\n",
    )
    .unwrap();
    fs::write(
        secrets.join("mcp.env"),
        "INTERNAL_MCP_TOK=mcpInternalSecret654\n",
    )
    .unwrap();

    registriere_geheimnisse_aus_verzeichnis(t.path());
    let gefiltert =
        kalnor_security::filtere_anzeige("out: gwCustomNonPrefixed987 / mcpInternalSecret654");
    assert!(
        gefiltert.contains("[geschwärzt:CUSTOM_GATEWAY_KEY]")
            && gefiltert.contains("[geschwärzt:INTERNAL_MCP_TOK]")
            && !gefiltert.contains("gwCustomNonPrefixed987")
            && !gefiltert.contains("mcpInternalSecret654"),
        "{gefiltert}"
    );

    // Updating/saving via secret_in_datei_setzen immediately registers the new secret in-memory too.
    secret_in_datei_setzen(
        &secrets.join("keys.env"),
        "CUSTOM_GATEWAY_KEY",
        "gwRotatedNonPrefixed321",
    )
    .unwrap();
    let nach_update = kalnor_security::filtere_anzeige("rotated: gwRotatedNonPrefixed321");
    assert!(
        nach_update.contains("[geschwärzt:CUSTOM_GATEWAY_KEY]")
            && !nach_update.contains("gwRotatedNonPrefixed321"),
        "{nach_update}"
    );
}
