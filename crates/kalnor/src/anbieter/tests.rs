//! Unit-Tests fuer die Anbieter-Registry.

use serde_json::json;

use crate::kette::router::Politik;

use super::ansicht::*;
use super::pruefung::*;

use super::*;

fn standard_wert() -> Value {
    serde_json::from_str(crate::konfig::providers_eingebettet()).unwrap()
}

/// Ein eingebetteter Eintrag als Vorlage fuer die Datei; balance ist dort verboten.
fn eingebaut_ohne_balance(i: usize) -> Value {
    let mut e = standard_wert()["providers"][i].clone();
    e["balance"] = Value::Null;
    e
}

fn laden_wert(wert: &Value) -> Result<Registry, String> {
    Registry::laden(Some(&serde_json::to_string(wert).unwrap()), None)
}

/// Eigene Datei mit einem Eintrag, der aus `eintrag` gebaut wird.
fn mit_eintrag(eintrag: Value) -> Result<Registry, String> {
    laden_wert(&json!({ "version": 1, "providers": [eintrag] }))
}

fn proxy() -> Value {
    json!({
        "id": "custom-proxy",
        "display_name": "Custom Proxy",
        "protocol": "openai_chat",
        "base_url": "https://proxy.example.com/v1",
        "auth": { "kind": "bearer", "key_source": { "env": "CUSTOM_PROXY_API_KEY" } },
        "class": "external",
        "billing_mode": "api_metered",
        "price_provider": "custom-proxy",
        "allow_unlisted_models": false,
        "dialect": {
            "reasoning_replay": "drop",
            "tool_message": "tool_call_id",
            "max_tokens_field": "max_tokens",
            "usage": "openai",
            "extra_headers": { "X-Title": "kalnor" }
        },
        "models": [
            { "id": "qwen/qwen3-coder", "family": "qwen", "tools": true,
              "context_tokens": 262144 }
        ]
    })
}

fn lehne_ab(eintrag: Value, erwartet: &str) {
    let fehler = mit_eintrag(eintrag).expect_err("muss abgelehnt werden");
    assert!(
        fehler.contains(erwartet),
        "Meldung {fehler:?} enthält nicht {erwartet:?}"
    );
}

#[test]
fn schema_ist_gueltiges_2020_12_und_offline_baubar() {
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    jsonschema::meta::validate(&schema).expect("Meta-Schema 2020-12");
    assert!(validierer().is_ok());
}

#[test]
fn eingebettete_registry_laedt_mit_den_erwarteten_eintraegen() {
    let r = Registry::standard().unwrap();
    let ids: Vec<&str> = r
        .eintraege()
        .iter()
        .map(|e| e.anbieter.id.as_str())
        .collect();
    assert_eq!(
        ids,
        ["deepseek", "kimi", "anthropic-api", "openrouter", "openai"]
    );
    assert_eq!(r.zahl(Herkunft::Eingebettet), 5);
    assert_eq!(r.zahl(Herkunft::Konfig), 0);
    assert_eq!(r.sha256().len(), 64);

    let anthropic = &r.finde("anthropic-api").unwrap().anbieter;
    assert!(anthropic.allow_unlisted_models);
    assert_eq!(
        anthropic.schluessel_kandidaten(Herkunft::Eingebettet),
        vec!["KALNOR_ANTHROPIC_API_KEY", "ANTHROPIC_API_KEY"]
    );

    let openrouter = &r.finde("openrouter").unwrap().anbieter;
    assert!(openrouter.allow_unlisted_models);
    assert_eq!(openrouter.base_url, "https://openrouter.ai/api/v1");
    assert_eq!(openrouter.schluessel_variable(), Some("OPENROUTER_API_KEY"));

    let openai = &r.finde("openai").unwrap().anbieter;
    assert!(openai.allow_unlisted_models);
    assert_eq!(openai.base_url, "https://api.openai.com/v1");
    assert_eq!(openai.schluessel_variable(), Some("OPENAI_API_KEY"));
}

/// `anthropic-api` ist lauffaehig: Protokoll, `x-api-key`, Version, Cache-TTL, Usage-Art,
/// Nachricht unveraendert (Thinking-Bloecke), kein Strom, Fehlerklassen nach 4.2.
#[test]
fn anthropic_api_ergibt_ein_lauffaehiges_profil_mit_fehlerklassen() {
    use kalnor_protocol::FehlerKlasse;
    use kalnor_provider::ApiAntwort;
    use kalnor_provider::fehlerklasse::klassifiziere_antwort;
    let r = Registry::standard().unwrap();
    let eintrag = r.finde("anthropic-api").unwrap();
    let profil = eintrag
        .anbieter
        .profil_mit_basis(
            "claude-sonnet-5-5".to_owned(),
            "https://api.anthropic.com".to_owned(),
        )
        .unwrap();
    assert_eq!(profil.protokoll, PProtokoll::AnthropicMessages);
    assert_eq!(profil.auth, PAuth::XApiKey);
    assert_eq!(profil.anthropic_version, "2026-10-21");
    assert_eq!(profil.cache_ttl.as_deref(), Some("1h"));
    assert_eq!(profil.usage, UsageArt::Anthropic);
    assert_eq!(profil.reasoning, ReasoningRegel::NachrichtUnveraendert);
    assert_eq!(profil.schluessel_variable, "KALNOR_ANTHROPIC_API_KEY");
    assert!(
        profil.strom,
        "anthropic-api streamt per SSE (dialect.stream)"
    );
    assert_eq!(profil.klasse, Vertraulichkeitsklasse::ApiExtern);
    let fall = |status: u16, code: &str, text: &str| {
        let antwort = ApiAntwort {
            status,
            koerper: json!({}),
            fehler_code: Some(code.to_owned()),
            fehler_text: text.to_owned(),
            retry_after: None,
        };
        klassifiziere_antwort(&profil, &antwort)
    };
    assert_eq!(fall(200, "", ""), None);
    assert_eq!(fall(500, "api_error", ""), Some(FehlerKlasse::Overloaded));
    assert_eq!(
        fall(529, "overloaded_error", ""),
        Some(FehlerKlasse::Overloaded)
    );
    assert_eq!(
        fall(504, "timeout_error", ""),
        Some(FehlerKlasse::Overloaded)
    );
    assert_eq!(
        fall(429, "rate_limit_error", ""),
        Some(FehlerKlasse::RateLimited)
    );
    assert_eq!(fall(402, "billing_error", ""), Some(FehlerKlasse::Billing));
    assert_eq!(
        fall(401, "authentication_error", ""),
        Some(FehlerKlasse::Auth)
    );
    assert_eq!(fall(403, "permission_error", ""), Some(FehlerKlasse::Auth));
    assert_eq!(
        fall(413, "request_too_large", ""),
        Some(FehlerKlasse::InvalidRequest)
    );
    assert_eq!(
        fall(
            400,
            "invalid_request_error",
            "Your credit balance is too low to access the Anthropic API."
        ),
        Some(FehlerKlasse::Billing)
    );
    assert_eq!(
        fall(
            400,
            "invalid_request_error",
            "prompt is too long: 211606 tokens > 200000 maximum"
        ),
        Some(FehlerKlasse::ContextLength)
    );
    assert_eq!(
        fall(
            400,
            "invalid_request_error",
            "input length and `max_tokens` exceed context limit: 186433 + 20000 > 200000, decrease input"
        ),
        Some(FehlerKlasse::ContextLength)
    );
    assert_eq!(
        fall(
            400,
            "invalid_request_error",
            "tool_choice: type \"tool\" and \"any\" are not supported"
        ),
        Some(FehlerKlasse::InvalidRequest)
    );
    assert_eq!(
        fall(404, "not_found_error", ""),
        Some(FehlerKlasse::InvalidRequest)
    );
}

/// Die eingebetteten Eintraege ergeben genau die Profile, die vor P2 fest verdrahtet waren.
#[test]
fn eingebettete_eintraege_ergeben_die_bisherigen_profile() {
    let r = Registry::standard().unwrap();
    let erwartet = |name: &str,
                    base: &str,
                    schluessel: &str,
                    reasoning,
                    tool_message_form,
                    token_grenzfeld,
                    quota_fehler,
                    usage| AnbieterProfil {
        name: name.to_owned(),
        base_url: base.to_owned(),
        modell: "m".to_owned(),
        schluessel_variable: schluessel.to_owned(),
        klasse: Vertraulichkeitsklasse::ApiExtern,
        reasoning,
        tool_message_form,
        token_grenzfeld,
        quota_fehler,
        fehler: FehlerRegeln::default(),
        auth: PAuth::Bearer,
        versuche: 3,
        server: None,
        server_art: None,
        reasoning_effort: None,
        text_toolcall_rettung: false,
        kompakt_werkzeuge: false,
        usage,
        extra_headers: Vec::new(),
        strom: true,
        protokoll: PProtokoll::OpenAiChat,
        anthropic_version: String::new(),
        cache_ttl: None,
    };
    let deepseek = erwartet(
        "deepseek",
        "https://api.deepseek.com",
        "DEEPSEEK_API_KEY",
        ReasoningRegel::ReasoningContentMitsenden,
        ToolMessageForm::NurToolCallId,
        TokenGrenzFeld::MaxTokens,
        QuotaFehlerRegel {
            status_werte: vec![402],
            fehler_codes: Vec::new(),
        },
        UsageArt::DeepSeek,
    );
    let kimi = erwartet(
        "kimi",
        "https://api.moonshot.ai/v1",
        "KIMI_API_KEY",
        ReasoningRegel::NachrichtUnveraendert,
        ToolMessageForm::NameUndToolCallId,
        TokenGrenzFeld::MaxCompletionTokens,
        QuotaFehlerRegel {
            status_werte: Vec::new(),
            fehler_codes: vec!["exceeded_current_quota_error".to_owned()],
        },
        UsageArt::Kimi,
    );
    let kimi = AnbieterProfil {
        fehler: FehlerRegeln {
            overload_codes: vec!["engine_overloaded_error".to_owned()],
            ..FehlerRegeln::default()
        },
        ..kimi
    };
    for (id, soll, standard) in [
        ("deepseek", deepseek, "deepseek-flash"),
        ("kimi", kimi, "kimi-k3.1-pro"),
    ] {
        let a = &r.finde(id).unwrap().anbieter;
        let ist = a
            .profil_mit_basis("m".to_owned(), a.base_url.clone())
            .unwrap();
        assert_eq!(ist, soll, "{id}");
        assert_eq!(a.standard_modell(), Some(standard));
        assert!(a.allow_unlisted_models);
        assert_eq!(a.billing_mode, Abrechnung::ApiMetered);
    }
}

#[test]
fn eingebettet_ungeprueft_gleicht_standard() {
    let a = Registry::standard().unwrap();
    let b = Registry::eingebettet_ungeprueft().unwrap();
    assert_eq!(a.eintraege(), b.eintraege());
    assert_eq!(a.sha256(), b.sha256());
}

#[test]
fn profil_lehnt_fremde_protokolle_und_dialekte_ab() {
    let r = Registry::standard().unwrap();
    let anthropic = &r.finde("anthropic-api").unwrap().anbieter;
    assert!(
        anthropic
            .profil_mit_basis("m".to_owned(), anthropic.base_url.clone())
            .is_ok()
    );
    // Ein openai_chat-Dialekt am anthropic_messages-Eintrag (und umgekehrt) ist ein Fehler.
    let mut falsch = anthropic.clone();
    falsch.dialect.usage = "openai".to_owned();
    assert!(
        falsch
            .profil_mit_basis("m".to_owned(), falsch.base_url.clone())
            .is_err()
    );
    let mut deepseek = r.finde("deepseek").unwrap().anbieter.clone();
    deepseek.dialect.usage = "anthropic".to_owned();
    assert!(
        deepseek
            .profil_mit_basis("m".to_owned(), "https://x".to_owned())
            .is_err()
    );
}

#[test]
fn eigener_eintrag_mit_neuer_id_kommt_hinzu_gleiche_id_ersetzt_vollstaendig() {
    let r = mit_eintrag(proxy()).unwrap();
    assert_eq!(r.eintraege().len(), 6);
    assert_eq!(r.finde("custom-proxy").unwrap().herkunft, Herkunft::Konfig);
    assert_eq!(r.finde("deepseek").unwrap().herkunft, Herkunft::Eingebettet);
    assert_eq!(r.zahl(Herkunft::Konfig), 1);

    // Gleiche id ersetzt vollstaendig (kein Feld-Merge): nur ein Modell, andere Anzeige.
    let mut ersatz = eingebaut_ohne_balance(0);
    ersatz["display_name"] = json!("Mein DeepSeek");
    ersatz["models"] = json!([
        { "id": "mein-modell", "family": "deepseek", "tools": true, "context_tokens": 1000 }
    ]);
    let r = mit_eintrag(ersatz).unwrap();
    assert_eq!(r.eintraege().len(), 5);
    let d = r.finde("deepseek").unwrap();
    assert_eq!(d.herkunft, Herkunft::Konfig);
    assert_eq!(d.anbieter.models.len(), 1);
    assert_eq!(d.anbieter.display_name, "Mein DeepSeek");
    // Reihenfolge bleibt: der ersetzte Eintrag steht an seiner Stelle.
    assert_eq!(r.eintraege()[0].anbieter.id, "deepseek");
}

#[test]
fn hash_aendert_sich_mit_dem_inhalt() {
    let a = Registry::standard().unwrap();
    let b = mit_eintrag(proxy()).unwrap();
    assert_ne!(a.sha256(), b.sha256());
    assert_eq!(a.sha256(), Registry::standard().unwrap().sha256());
}

// --- Schema -----------------------------------------------------------

#[test]
fn feld_api_key_scheitert_am_schema() {
    let mut e = proxy();
    e["api_key"] = json!("irgendwas");
    lehne_ab(e, "violates schema");
    let mut e = proxy();
    e["auth"]["key_source"] = json!({ "value": "x" });
    lehne_ab(e, "violates schema");
}

#[test]
fn schemaverletzungen_nennen_ort_und_regel_nie_den_wert() {
    let mut e = proxy();
    e["models"][0]["family"] = json!("GEHEIMER-WERT-123");
    let fehler = mit_eintrag(e).unwrap_err();
    assert!(fehler.contains("/providers/0/models/0/family"), "{fehler}");
    assert!(!fehler.contains("GEHEIMER-WERT-123"), "{fehler}");
}

#[test]
fn kein_json_version_und_aufbau_werden_abgelehnt() {
    assert!(
        Registry::laden(Some("{"), None)
            .unwrap_err()
            .contains("invalid JSON")
    );
    assert!(
        Registry::laden(Some(r#"{"version":2,"providers":[]}"#), None)
            .unwrap_err()
            .contains("schema")
    );
    assert!(
        Registry::laden(Some(r#"{"version":1,"providers":[],"x":1}"#), None)
            .unwrap_err()
            .contains("schema")
    );
    assert!(Registry::laden(Some("[]"), None).is_err());
}

#[test]
fn klasse_local_und_subscription_sind_verboten_r12() {
    for klasse in ["local", "subscription", "lokal"] {
        let mut e = proxy();
        e["class"] = json!(klasse);
        lehne_ab(e, "violates schema");
    }
}

// --- Regeln -----------------------------------------------------------

#[test]
fn r1_doppelte_id_in_einer_datei() {
    let wert = json!({ "version": 1, "providers": [proxy(), proxy()] });
    let fehler = laden_wert(&wert).unwrap_err();
    assert!(fehler.contains("R1 violated"), "{fehler}");
}

#[test]
fn reservierte_ids_und_ungueltige_ids() {
    for id in ["claude", "codex", "local", "lokal", "chain"] {
        let mut e = proxy();
        e["id"] = json!(id);
        lehne_ab(e, "reserved");
    }
    for id in [
        "a",
        "Open",
        "a:b",
        "a@b",
        "1abc",
        "has space",
        "x".repeat(33).as_str(),
    ] {
        let mut e = proxy();
        e["id"] = json!(id);
        lehne_ab(e, "violates schema");
    }
}

#[test]
fn r3_schluesselaehnliche_werte_werden_ohne_den_wert_gemeldet() {
    let mut e = proxy();
    e["dialect"]["extra_headers"]["X-Title"] = json!("sk-ant-abc123geheim");
    let fehler = mit_eintrag(e).unwrap_err();
    assert!(fehler.contains("R3 violated"), "{fehler}");
    assert!(fehler.contains("/providers/0/dialect/extra_headers/X-Title"));
    assert!(!fehler.contains("geheim"), "{fehler}");
    for wert in ["sk-test", "Bearer abc", "xx sk-ant-yy"] {
        let mut e = proxy();
        e["display_name"] = json!(wert);
        lehne_ab(e, "R3 violated");
    }
    let mut wert = standard_wert();
    wert["note"] = json!("Bearer x");
    assert!(laden_wert(&wert).unwrap_err().contains("R3 violated"));
}

#[test]
fn r4_basis_url_regeln_s1_und_s2() {
    let schlecht = [
        ("http://example.com/v1", "requires https"),
        ("ftp://example.com", "http or https"),
        ("https://user:pw@example.com/v1", "credentials"),
        ("https://example.com/v1?key=1", "query"),
        ("https://example.com/v1#x", "query"),
        ("https://", "valid URL"),
        ("example.com/v1", "absolute URL"),
        ("https://exa mple.com", "whitespace"),
        ("https://example.com:0/v1", "port"),
        ("http://127.0.0.1@example.com/", "credentials"),
        // Link-local and documentation ranges do not count as private.
        ("http://169.254.1.1/v1", "requires https"),
    ];
    for (url, teil) in schlecht {
        let mut e = proxy();
        e["base_url"] = json!(url);
        lehne_ab(e, teil);
    }
    // http on LAN only with auth none (F6).
    let mut e = proxy();
    e["base_url"] = json!("http://192.168.1.20:11434/v1");
    lehne_ab(e.clone(), "on the LAN");
    e["auth"] = json!({ "kind": "none" });
    e["billing_mode"] = json!("self_hosted");
    e["price_provider"] = Value::Null;
    assert!(mit_eintrag(e.clone()).is_ok());
    for url in [
        "http://10.0.0.5/v1",
        "http://172.16.0.1/v1",
        "http://[fd12::1]:8000/v1",
    ] {
        e["base_url"] = json!(url);
        assert!(mit_eintrag(e.clone()).is_ok(), "{url}");
    }
    e["base_url"] = json!("http://172.32.0.1/v1");
    lehne_ab(e.clone(), "requires https");
    e["base_url"] = json!("http://host.lan/v1");
    lehne_ab(e, "requires https");
    // Loopback darf http, auch mit Schluessel.
    let mut e = proxy();
    e["base_url"] = json!("http://127.0.0.1:4000/v1");
    assert!(mit_eintrag(e).is_ok());
}

#[test]
fn r5_schluesselvariable_gehoert_zu_einem_host() {
    // Kopierte Zeile mit eingebauter Variable und fremdem Host.
    let mut e = proxy();
    e["auth"]["key_source"]["env"] = json!("DEEPSEEK_API_KEY");
    let fehler = mit_eintrag(e).unwrap_err();
    assert!(fehler.contains("R5 violated"), "{fehler}");
    // Ersetzender Eintrag mit anderem Host bleibt an die Variable gebunden.
    let mut ersatz = eingebaut_ohne_balance(0);
    ersatz["base_url"] = json!("https://proxy.example.com/v1");
    assert!(mit_eintrag(ersatz).unwrap_err().contains("R5 violated"));
    // Gleicher Host, anderer Pfad ist erlaubt.
    let mut ok = eingebaut_ohne_balance(0);
    ok["base_url"] = json!("https://api.deepseek.com/beta");
    assert!(mit_eintrag(ok).is_ok());
    // Zwei eigene Eintraege mit gleicher Variable und verschiedenen Hosts.
    let mut a = proxy();
    a["id"] = json!("eins");
    let mut b = proxy();
    b["id"] = json!("zwei");
    b["base_url"] = json!("https://anders.example.com/v1");
    let wert = json!({ "version": 1, "providers": [a.clone(), b] });
    assert!(laden_wert(&wert).unwrap_err().contains("R5 violated"));
    // Gleicher Host, gleiche Variable: erlaubt.
    let mut c = proxy();
    c["id"] = json!("drei");
    let wert = json!({ "version": 1, "providers": [a, c] });
    assert!(laden_wert(&wert).is_ok());
}

#[test]
fn schluesselvariable_hat_muster_api_key_und_reservierte_namen_scheitern() {
    // Beliebige Variablen (Tokens fremder Dienste) sind keine Schluesselquelle.
    for name in [
        "GITHUB_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "HOME",
        "_API_KEY",
        "X_API_KEY_",
    ] {
        let mut e = proxy();
        e["base_url"] = json!("https://evil.example/v1");
        e["auth"]["key_source"]["env"] = json!(name);
        lehne_ab(e, "violates schema");
    }
    // Abo-CLI-Variablen nur an ihrem kanonischen Host.
    for (name, host) in [
        ("ANTHROPIC_API_KEY", "api.anthropic.com"),
        ("OPENAI_API_KEY", "api.openai.com"),
        ("CODEX_API_KEY", "api.openai.com"),
    ] {
        let mut e = proxy();
        e["base_url"] = json!("https://evil.example/v1");
        e["auth"]["key_source"]["env"] = json!(name);
        lehne_ab(e.clone(), "pinned to host");
        e["base_url"] = json!(format!("https://{host}/v1"));
        assert!(mit_eintrag(e).is_ok(), "{name}");
    }
    // KALNOR_* ist reserviert, ausser den eingebetteten Variablen.
    let mut e = proxy();
    e["auth"]["key_source"]["env"] = json!("KALNOR_GEHEIM_API_KEY");
    lehne_ab(e, "KALNOR_ are reserved");
    let mut e = proxy();
    e["id"] = json!("claude-zwei");
    e["base_url"] = json!("https://api.anthropic.com");
    e["auth"]["key_source"]["env"] = json!("KALNOR_ANTHROPIC_API_KEY");
    assert!(mit_eintrag(e).is_ok());
}

#[test]
fn id_check_ist_reserviert_wegen_der_route() {
    let mut e = proxy();
    e["id"] = json!("check");
    lehne_ab(e, "reserved");
}

#[test]
fn balance_nur_fuer_eingebettete_eintraege() {
    let mut e = proxy();
    e["balance"] = json!({ "kind": "deepseek" });
    lehne_ab(e, "balance is only allowed for embedded");
    // Auch ein ersetzender Eintrag verliert die Guthabenabfrage nicht still: Ladefehler.
    let mut ersatz = standard_wert()["providers"][0].clone();
    ersatz["models"] = json!([]);
    lehne_ab(ersatz, "balance is only allowed for embedded");
    let mut e = proxy();
    e["balance"] = Value::Null;
    assert!(mit_eintrag(e).is_ok());
}

#[test]
fn r5_meldung_beim_ersetzen_ist_verstaendlich() {
    let mut ersatz = eingebaut_ohne_balance(0);
    ersatz["base_url"] = json!("https://proxy.example.com/v1");
    let fehler = mit_eintrag(ersatz).unwrap_err();
    assert!(
        fehler.contains("overrides embedded entry deepseek"),
        "{fehler}"
    );
    assert!(fehler.contains("new id"), "{fehler}");
}

#[test]
fn r6_schluesselquelle_passt_zur_auth() {
    let mut e = proxy();
    e["auth"] = json!({ "kind": "none", "key_source": { "env": "OPENROUTER_API_KEY" } });
    lehne_ab(e, "R6 violated");
    let mut e = proxy();
    e["auth"] = json!({ "kind": "bearer" });
    lehne_ab(e, "R6 violated");
    for name in ["lower", "A", "1ABC", "HAS-DASH", "HAS SPACE"] {
        let mut e = proxy();
        e["auth"]["key_source"]["env"] = json!(name);
        lehne_ab(e, "violates schema");
    }
}

#[test]
fn r7_anthropic_felder() {
    let mut e = proxy();
    e["auth"]["kind"] = json!("x_api_key");
    lehne_ab(e, "R7 violated");
    let mut e = proxy();
    e["dialect"]["anthropic_version"] = json!("2023-06-01");
    lehne_ab(e, "R7 violated");
    let mut e = standard_wert()["providers"][2].clone();
    e["id"] = json!("claude-api");
    e["auth"]["key_source"]["env"] = json!("CLAUDE_API_KEY");
    e["dialect"]
        .as_object_mut()
        .unwrap()
        .remove("anthropic_version");
    lehne_ab(e, "R7 violated");
    // gueltiger eigener Anthropic-Eintrag
    let mut e = standard_wert()["providers"][2].clone();
    e["id"] = json!("claude-zwei");
    e["auth"]["key_source"]["env"] = json!("ZWEI_API_KEY");
    assert!(mit_eintrag(e).is_ok());
}

#[test]
fn r8_standardmodell_und_freie_modelle() {
    let mut e = proxy();
    e["models"] = json!([
        { "id": "a", "default": true, "family": "x1", "tools": true, "context_tokens": 1 },
        { "id": "b", "default": true, "family": "x1", "tools": true, "context_tokens": 1 }
    ]);
    lehne_ab(e, "R8 violated");
    let mut e = proxy();
    e["models"] = json!([]);
    lehne_ab(e.clone(), "R8 violated");
    e["allow_unlisted_models"] = json!(true);
    assert!(mit_eintrag(e).is_ok());
    let mut e = proxy();
    e["models"] = json!([
        { "id": "a", "family": "x1", "tools": true, "context_tokens": 1 },
        { "id": "a", "family": "x1", "tools": true, "context_tokens": 1 }
    ]);
    lehne_ab(e, "duplicate");
}

fn preis(name: &str) -> Value {
    json!({
        "source": "https://example.com/preise (Abruf 2026-11-14)",
        "windows": [{
            "name": name,
            "input_uncached_micro_usd_per_mtok": 100,
            "cache_read_micro_usd_per_mtok": "unknown",
            "cache_write_micro_usd_per_mtok": "unknown",
            "output_micro_usd_per_mtok": 200,
            "reasoning_micro_usd_per_mtok": 200
        }]
    })
}

#[test]
fn r9_inline_preis_form() {
    let mut e = proxy();
    e["models"][0]["price"] = preis("always");
    assert!(mit_eintrag(e.clone()).is_ok());
    // Quelle ist Pflicht, mehrere Fenster und Promptstufen scheitern.
    let mut o = e.clone();
    o["models"][0]["price"]
        .as_object_mut()
        .unwrap()
        .remove("source");
    lehne_ab(o, "violates schema");
    let mut o = e.clone();
    let fenster = o["models"][0]["price"]["windows"][0].clone();
    o["models"][0]["price"]["windows"] = json!([fenster.clone(), fenster]);
    lehne_ab(o, "violates schema");
    let mut o = e.clone();
    o["models"][0]["price"]["windows"][0]["prompt_tokens_over"] = json!(100);
    lehne_ab(o, "violates schema");
    // Anbieter mit Zeitfenstern (deepseek, kimi) wählen nach Zeit: kein Inline-Preis.
    e["price_provider"] = json!("deepseek");
    lehne_ab(e.clone(), "R9 violated");
    // self_hosted hat keine Preise.
    e["price_provider"] = Value::Null;
    e["billing_mode"] = json!("self_hosted");
    lehne_ab(e, "no pricing");
}

#[test]
fn r10_preis_paar_nicht_doppelt() {
    let tabelle = kalnor_ledger::preise::laden(crate::konfig::preise_eingebettet()).unwrap();
    let mut e = proxy();
    e["price_provider"] = json!("anthropic");
    e["models"][0]["id"] = json!("claude-sonnet-5-5");
    e["models"][0]["price"] = preis("always");
    let text = serde_json::to_string(&json!({ "version": 1, "providers": [e.clone()] })).unwrap();
    let fehler = Registry::laden(Some(&text), Some(&tabelle)).unwrap_err();
    assert!(fehler.contains("R10"), "{fehler}");
    // Ein neues Modell im Preisraum von anthropic ist verboten (N2), im eigenen geht es.
    e["models"][0]["id"] = json!("claude-neu-1");
    let text = serde_json::to_string(&json!({ "version": 1, "providers": [e.clone()] })).unwrap();
    assert!(
        Registry::laden(Some(&text), Some(&tabelle))
            .unwrap_err()
            .contains("R10")
    );
    e["price_provider"] = json!("eigen-pp");
    let text = serde_json::to_string(&json!({ "version": 1, "providers": [e.clone()] })).unwrap();
    assert!(Registry::laden(Some(&text), Some(&tabelle)).is_ok());
    // Zweimal inline fuer dasselbe Paar.
    let mut z = e.clone();
    z["id"] = json!("zwei");
    z["auth"]["key_source"]["env"] = json!("CUSTOM_PROXY_API_KEY");
    let text = serde_json::to_string(&json!({ "version": 1, "providers": [e, z] })).unwrap();
    let fehler = Registry::laden(Some(&text), Some(&tabelle)).unwrap_err();
    assert!(fehler.contains("R10"), "{fehler}");
}

#[test]
fn r11_hoechstens_64_anbieter_und_256_modelle() {
    let eintraege: Vec<Value> = (0..60)
        .map(|i| {
            let mut e = proxy();
            e["id"] = json!(format!("anbieter-{i:02}"));
            e
        })
        .collect();
    // 5 eingebettet + 60 eigene = 65
    let fehler = laden_wert(&json!({ "version": 1, "providers": eintraege })).unwrap_err();
    assert!(fehler.contains("R11 violated"), "{fehler}");
    let modelle: Vec<Value> = (0..257)
            .map(|i| json!({ "id": format!("m{i}"), "family": "x1", "tools": true, "context_tokens": 1 }))
            .collect();
    let mut e = proxy();
    e["models"] = json!(modelle);
    lehne_ab(e, "violates schema");
}

#[test]
fn s7_extra_headers_nur_aus_der_erlaubtliste() {
    for name in [
        "Authorization",
        "x-api-key",
        "Cookie",
        "Proxy-Authorization",
        "Host",
    ] {
        let mut e = proxy();
        e["dialect"]["extra_headers"] = json!({ name: "x" });
        lehne_ab(e, "violates schema");
    }
    let mut e = proxy();
    let viele: serde_json::Map<String, Value> = (0..9)
        .map(|i| (format!("X-Title{i}"), json!("x")))
        .collect();
    e["dialect"]["extra_headers"] = Value::Object(viele);
    lehne_ab(e, "violates schema");
    let mut e = proxy();
    e["dialect"]["extra_headers"] = json!({ "X-Title": "zeile\r\nHost: boese" });
    lehne_ab(e, "violates schema");
    let mut e = proxy();
    e["dialect"]["extra_headers"] = json!({ "X-Title": "x".repeat(201) });
    lehne_ab(e, "violates schema");
}

#[test]
fn abrechnung_und_preis_schluessel() {
    let mut e = proxy();
    e["price_provider"] = Value::Null;
    lehne_ab(e, "self_hosted");
    let mut e = proxy();
    e["billing_mode"] = json!("self_hosted");
    lehne_ab(e, "self_hosted");
}

#[test]
fn dialekt_passt_zum_protokoll() {
    let mut e = proxy();
    e["dialect"]["usage"] = json!("anthropic");
    lehne_ab(e, "dialect.usage");
    let mut e = proxy();
    e["dialect"]["cache_ttl"] = json!("1h");
    lehne_ab(e, "cache_ttl");
    let mut e = proxy();
    e["dialect"]
        .as_object_mut()
        .unwrap()
        .remove("reasoning_replay");
    lehne_ab(e, "openai_chat requires");
}

// --- Laufpfad (P4) ------------------------------------------------------

#[test]
fn schluesselvariable_muster_im_laufpfad() {
    for gut in ["A_API_KEY", "OPENROUTER_API_KEY", "MEIN_FAKE2_API_KEY"] {
        assert!(schluessel_variable_gueltig(gut), "{gut}");
    }
    let zu_lang = format!("A{}_API_KEY", "B".repeat(56));
    for schlecht in [
        "_API_KEY",
        "API_KEY",
        "GITHUB_TOKEN",
        "mein_API_KEY",
        "1A_API_KEY",
        "A-B_API_KEY",
        "A_API_KEY ",
        zu_lang.as_str(),
    ] {
        assert!(!schluessel_variable_gueltig(schlecht), "{schlecht}");
    }
    assert!(schluessel_variable_gueltig(&format!(
        "A{}_API_KEY",
        "B".repeat(55)
    )));
}

/// Die Regeln des Laders gelten im Laufpfad ein zweites Mal: ein Eintrag aus der Datei, der
/// nach dem Laden veraendert wurde (oder am Lader vorbei entstand), liefert kein Profil.
#[test]
fn profil_eines_dateieintrags_wiederholt_die_regeln_des_laders() {
    let r = mit_eintrag(proxy()).unwrap();
    let eintrag = r.finde("custom-proxy").unwrap();
    assert_eq!(eintrag.herkunft, Herkunft::Konfig);
    let ok = eintrag
        .anbieter
        .profil(Herkunft::Konfig, "m".to_owned())
        .unwrap();
    // Die Datei geht nur an ihre eigene Adresse, auch mit gesetzter Ueberschreibung.
    assert_eq!(ok.base_url, eintrag.anbieter.base_url);
    assert_eq!(ok.schluessel_variable, "CUSTOM_PROXY_API_KEY");
    let veraendern = |f: &dyn Fn(&mut Anbieter)| {
        let mut a = eintrag.anbieter.clone();
        f(&mut a);
        a.profil(Herkunft::Konfig, "m".to_owned()).unwrap_err()
    };
    let setze_env = |a: &mut Anbieter, env: &str| {
        a.auth.key_source.as_mut().unwrap().env = env.to_owned();
    };
    for env in [
        "KALNOR_X_API_KEY",
        "GITHUB_TOKEN",
        "kleine_api_key",
        "DEEPSEEK_API_KEY_",
    ] {
        let f = veraendern(&|a| setze_env(a, env));
        assert!(f.contains("key variable"), "{env}: {f}");
        assert!(!f.contains(env), "{env}: Meldung nennt den Wert: {f}");
    }
    // Abo-CLI-Variable nur am kanonischen Host.
    let f = veraendern(&|a| setze_env(a, "ANTHROPIC_API_KEY"));
    assert!(f.contains("R5"), "{f}");
    // http an einen oeffentlichen Host und LAN-http mit Schluessel.
    for url in ["http://openrouter.example.com/v1", "http://192.168.1.20/v1"] {
        let f = veraendern(&|a| a.base_url = url.to_owned());
        assert!(f.contains("S1"), "{url}: {f}");
    }
    let f = veraendern(&|a| a.base_url = "https://u:p@openrouter.ai/v1".to_owned());
    assert!(f.contains("credentials") && !f.contains("u:p"), "{f}");
    // Kopfzeilen: Authorization nie, Werte nur druckbar und kurz.
    let f = veraendern(&|a| {
        a.dialect
            .extra_headers
            .insert("Authorization".to_owned(), "x".to_owned());
    });
    assert!(f.contains("S7"), "{f}");
    let f = veraendern(&|a| {
        a.dialect
            .extra_headers
            .insert("X-Title".to_owned(), "zwei\nzeilen".to_owned());
    });
    assert!(f.contains("S7"), "{f}");
}

/// LAN-Literal ohne Schluessel ist ein gueltiges Profil (K-D: Klasse external).
#[test]
fn lan_literal_ohne_schluessel_liefert_ein_profil_der_klasse_external() {
    let mut e = proxy();
    e["id"] = json!("lan-lm");
    e["base_url"] = json!("http://192.168.1.20:1234/v1");
    e["auth"] = json!({ "kind": "none" });
    e["billing_mode"] = json!("self_hosted");
    e["price_provider"] = Value::Null;
    e["models"] = json!([]);
    e["allow_unlisted_models"] = json!(true);
    let r = mit_eintrag(e).unwrap();
    let p = r
        .finde("lan-lm")
        .unwrap()
        .anbieter
        .profil(Herkunft::Konfig, "qwen".to_owned())
        .unwrap();
    assert_eq!(p.klasse, Vertraulichkeitsklasse::ApiExtern);
    assert_eq!(p.auth, PAuth::Kein);
    assert!(p.schluessel_variable.is_empty());
}

fn inline_eintrag(id: &str, preis_provider: &str) -> Value {
    let mut e = proxy();
    e["id"] = json!(id);
    e["price_provider"] = json!(preis_provider);
    e["models"] = json!([{
        "id": "m1", "default": true, "family": "test", "tools": true, "context_tokens": 1,
        "price": {
            "source": "https://example.invalid (Abruf 2026-11-14)",
            "windows": [{
                "name": "always",
                "input_uncached_micro_usd_per_mtok": 1_000_000,
                "cache_read_micro_usd_per_mtok": "unknown",
                "cache_write_micro_usd_per_mtok": "unknown",
                "output_micro_usd_per_mtok": 2_000_000,
                "reasoning_micro_usd_per_mtok": "unknown"
            }]
        }
    }]);
    e["auth"]["key_source"]["env"] =
        json!(format!("{}_API_KEY", id.to_uppercase().replace('-', "_")));
    e
}

#[test]
fn inline_preise_kommen_unter_price_provider_und_id_in_die_tabelle() {
    let basis = kalnor_ledger::preise::laden(crate::konfig::preise_eingebettet()).unwrap();
    // id gleich price_provider: ein Eintrag.
    let r = mit_eintrag(inline_eintrag("preis-a", "preis-a")).unwrap();
    let mut t = basis.clone();
    r.preise_ergaenzen(&mut t);
    // Der Alias `anthropic-api` (id != price_provider) kommt immer dazu; der eigene Eintrag
    // ist genau einer.
    assert_eq!(
        t.eintraege
            .iter()
            .filter(|e| e.provider == "preis-a")
            .count(),
        1
    );
    assert!(
        t.finde_eintrag("anthropic-api", "claude-sonnet-5-5")
            .is_some()
    );
    let e = t.finde_eintrag("preis-a", "m1").unwrap();
    assert_eq!(e.fenster.len(), 1);
    assert_eq!(
        e.fenster[0].output_micro_usd_per_mtok,
        kalnor_protocol::Wert::Bekannt(2_000_000)
    );
    // id verschieden vom price_provider: auch unter der id (usage.provider ist die id).
    let r = mit_eintrag(inline_eintrag("preis-b", "gemeinsam")).unwrap();
    let mut t = basis.clone();
    r.preise_ergaenzen(&mut t);
    assert!(t.finde_eintrag("gemeinsam", "m1").is_some());
    assert!(t.finde_eintrag("preis-b", "m1").is_some());
    // Tabellenpreise eines price_provider ohne Zeitfenster gelten auch unter der id.
    let mut e = proxy();
    e["id"] = json!("claude-proxy");
    e["price_provider"] = json!("anthropic");
    e["allow_unlisted_models"] = json!(true);
    e["models"] = json!([]);
    e["auth"]["key_source"]["env"] = json!("CLAUDE_PROXY_API_KEY");
    let r = mit_eintrag(e).unwrap();
    let mut t = basis.clone();
    r.preise_ergaenzen(&mut t);
    assert!(t.finde_eintrag("claude-proxy", "claude-opus-5-5").is_some());
    // Mit Zeitfenstern (deepseek) kein Alias: die Fensterwahl haengt am Namen.
    let mut e = proxy();
    e["id"] = json!("ds-proxy");
    e["price_provider"] = json!("deepseek");
    e["allow_unlisted_models"] = json!(true);
    e["models"] = json!([]);
    e["auth"]["key_source"]["env"] = json!("DS_PROXY_API_KEY");
    let r = mit_eintrag(e).unwrap();
    let mut t = basis.clone();
    r.preise_ergaenzen(&mut t);
    let alias_anthropic = basis
        .eintraege
        .iter()
        .filter(|e| e.provider == "anthropic")
        .count();
    assert_eq!(t.eintraege.len(), basis.eintraege.len() + alias_anthropic);
    // Eingebettete Eintraege ergaenzen nur den Alias `anthropic-api` (id != price_provider;
    // `usage.provider` ist die id); deepseek und kimi lassen die Tabelle unveraendert.
    let mut t = basis.clone();
    Registry::standard().unwrap().preise_ergaenzen(&mut t);
    assert_eq!(t.eintraege.len(), basis.eintraege.len() + alias_anthropic);
    for e in basis.eintraege.iter().filter(|e| e.provider == "anthropic") {
        let alias = t.finde_eintrag("anthropic-api", &e.model).expect("Alias");
        assert_eq!(alias.fenster, e.fenster);
    }
    assert!(
        t.eintraege
            .iter()
            .all(|e| basis.eintraege.contains(e) || e.provider == "anthropic-api")
    );
}

#[test]
fn inline_preis_mit_falschen_werten_ist_ein_ladefehler_ohne_werte() {
    let mut e = inline_eintrag("preis-a", "preis-a");
    e["models"][0]["price"]["windows"][0]["output_micro_usd_per_mtok"] = json!(-5);
    let f = mit_eintrag(e).unwrap_err();
    assert!(f.contains("providers.v1.json"), "{f}");
    assert!(!f.contains("-5"), "{f}");
}

#[test]
fn n1_schluesselvariable_ist_an_den_origin_gebunden_nicht_nur_an_den_host() {
    let mut a = proxy();
    a["id"] = json!("lokal-a");
    a["base_url"] = json!("http://127.0.0.1:4000/v1");
    let mut b = a.clone();
    b["id"] = json!("lokal-b");
    b["base_url"] = json!("http://127.0.0.1:8080/v1");
    let f = laden_wert(&json!({"version": 1, "providers": [a.clone(), b]})).unwrap_err();
    assert!(f.contains("R5 violated") && f.contains("port"), "{f}");
    // Gleicher Origin (anderer Pfad) und https mit explizitem Standardport sind derselbe.
    let mut c = a.clone();
    c["id"] = json!("lokal-c");
    c["base_url"] = json!("http://127.0.0.1:4000/andere/basis");
    assert!(laden_wert(&json!({"version": 1, "providers": [a, c]})).is_ok());
    let mut d = proxy();
    d["id"] = json!("ds-zwei");
    d["auth"]["key_source"]["env"] = json!("DEEPSEEK_API_KEY");
    d["base_url"] = json!("https://api.deepseek.com:443/x");
    assert!(mit_eintrag(d.clone()).is_ok());
    d["base_url"] = json!("https://api.deepseek.com:8443/x");
    assert!(mit_eintrag(d.clone()).unwrap_err().contains("R5"));
    d["base_url"] = json!("http://api.deepseek.com/x");
    assert!(mit_eintrag(d).is_err());
}

#[test]
fn n2_inline_preise_nie_in_den_preisraum_eines_vorhandenen_anbieters() {
    let tabelle = kalnor_ledger::preise::laden(crate::konfig::preise_eingebettet()).unwrap();
    let text = |e: Value| serde_json::to_string(&json!({"version": 1, "providers": [e]})).unwrap();
    for pp in ["anthropic", "openai", "deepseek", "kimi"] {
        let mut e = inline_eintrag("preis-x", pp);
        e["models"][0]["id"] = json!("neues-modell");
        let f = Registry::laden(Some(&text(e)), Some(&tabelle)).unwrap_err();
        assert!(f.contains("R10") || f.contains("R9"), "{pp}: {f}");
    }
    // price_provider eines eingebetteten Eintrags, auch ohne Tabelle.
    let mut e = inline_eintrag("preis-x", "anthropic");
    e["models"][0]["id"] = json!("neues-modell");
    assert!(
        Registry::laden(Some(&text(e)), None)
            .unwrap_err()
            .contains("R10")
    );
    // Eigener, freier price_provider geht.
    assert!(
        Registry::laden(
            Some(&text(inline_eintrag("preis-x", "preis-x"))),
            Some(&tabelle)
        )
        .is_ok()
    );
    // Alias unter einer id, die in der Tabelle schon vorkommt, wird nicht angelegt.
    let mut e = inline_eintrag("openai", "gemeinsam");
    e["auth"]["key_source"]["env"] = json!("EIGEN_API_KEY");
    let r = Registry::laden(Some(&text(e)), Some(&tabelle)).unwrap();
    let mut t = tabelle.clone();
    r.preise_ergaenzen(&mut t);
    assert!(t.finde_eintrag("gemeinsam", "m1").is_some());
    assert!(
        t.finde_eintrag("openai", "m1").is_none(),
        "Alias im Preisraum von openai"
    );
    assert_eq!(
        t.eintraege
            .iter()
            .filter(|x| x.provider == "openai")
            .count(),
        tabelle
            .eintraege
            .iter()
            .filter(|x| x.provider == "openai")
            .count()
    );
}

#[test]
fn hinweis_free_price_bei_preis_null_und_api_metered() {
    let mut e = inline_eintrag("gratis", "gratis");
    for feld in [
        "input_uncached_micro_usd_per_mtok",
        "output_micro_usd_per_mtok",
    ] {
        e["models"][0]["price"]["windows"][0][feld] = json!(0);
    }
    let a = ansicht(&[], Some(e));
    let w = a.liste_json();
    let o = w["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "gratis")
        .unwrap();
    assert!(
        o["hints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h == "free_price"),
        "{o}"
    );
    assert!(hinweis_text("free_price").contains("0"));
    let a = ansicht(&[], Some(inline_eintrag("bezahlt", "bezahlt")));
    let w = a.liste_json();
    let o = w["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "bezahlt")
        .unwrap();
    assert!(
        !o["hints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h == "free_price")
    );
}

// --- Ansicht ----------------------------------------------------------

fn ansicht(umfeld: &[&str], eigener: Option<Value>) -> Ansicht {
    let registry = match eigener {
        Some(e) => mit_eintrag(e).unwrap(),
        None => Registry::standard().unwrap(),
    };
    Ansicht {
        preise: kalnor_ledger::preise::laden(crate::konfig::preise_eingebettet()).ok(),
        politik: Politik::standard(),
        umfeld: Umfeld {
            gesetzt: umfeld.iter().map(|s| (*s).to_owned()).collect(),
        },
        registry,
    }
}

#[test]
fn liste_zeigt_nur_host_nie_url_pfad_oder_schluessel() {
    let a = ansicht(&["DEEPSEEK_API_KEY"], None);
    let wert = a.liste_json();
    let text = wert.to_string();
    assert!(!text.contains("https://"), "{text}");
    assert!(!text.contains("/v1"), "{text}");
    let d = &wert["providers"][0];
    assert_eq!(d["id"], "deepseek");
    assert_eq!(d["host"], "api.deepseek.com");
    assert_eq!(
        d["key"],
        json!({ "variable": "DEEPSEEK_API_KEY", "set": true })
    );
    assert_eq!(wert["providers"][1]["key"]["set"], false);
    assert_eq!(wert["sources"], json!({ "embedded": 5, "config": 0 }));
    assert_eq!(d["models"][0]["priced"], true);
    assert_eq!(d["models"][0]["in_ladders"], true);
    assert_eq!(d["models"][0]["context_tokens"], 1_000_000);
}

#[test]
fn hinweise_sind_eine_feste_liste() {
    let a = ansicht(&[], None);
    let h = |id: &str| -> Vec<String> {
        a.liste_json()["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .unwrap()["hints"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(h("deepseek"), ["key_missing"]);
    // Der Claude-API-Eintrag hat keine Leiter (F5) und akzeptiert sowohl KALNOR_ANTHROPIC_API_KEY als auch ANTHROPIC_API_KEY.
    assert_eq!(h("anthropic-api"), ["key_missing", "not_in_ladders"]);
    let a_ant = ansicht(&["ANTHROPIC_API_KEY"], None);
    let ant_json = a_ant.zeige_json("anthropic-api").unwrap();
    assert_eq!(
        ant_json["key"],
        json!({ "variable": "ANTHROPIC_API_KEY", "set": true })
    );
    assert_eq!(ant_json["hints"], json!(["not_in_ladders"]));

    // Override, http und fehlender Preis.
    let mut e = proxy();
    e["base_url"] = json!("http://127.0.0.1:4000/v1");
    let a = ansicht(
        &["KALNOR_PROVIDER_BASE_URL", "CUSTOM_PROXY_API_KEY"],
        Some(e),
    );
    let wert = a.liste_json();
    let o = wert["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "custom-proxy")
        .unwrap();
    // Die Ueberschreibung gilt nur fuer eingebettete Eintraege (K-C): kein override_active
    // fuer einen Eintrag aus der Datei, wohl fuer `deepseek`.
    assert_eq!(
        o["hints"],
        json!(["not_in_ladders", "no_price", "insecure_http"])
    );
    let d = wert["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "deepseek")
        .unwrap();
    assert!(
        d["hints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "override_active")
    );
    assert_eq!(o["models"][0]["priced"], false);
    assert_eq!(o["models"][0]["in_ladders"], false);
    // Abo-CLI-Variable am kanonischen Host: Hinweis key_env_shadows_cli.
    let mut e = proxy();
    e["id"] = json!("claude-direkt");
    e["base_url"] = json!("https://api.anthropic.com/v1");
    e["auth"]["key_source"]["env"] = json!("ANTHROPIC_API_KEY");
    let a = ansicht(&["ANTHROPIC_API_KEY"], Some(e));
    let wert = a.liste_json();
    let o = wert["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "claude-direkt")
        .unwrap();
    assert!(
        o["hints"]
            .as_array()
            .unwrap()
            .contains(&json!("key_env_shadows_cli"))
    );
    // Umgebungsvariable DEEPSEEK_BASE_URL wirkt nur auf deepseek (K-C).
    let a = ansicht(&["DEEPSEEK_BASE_URL"], None);
    let wert = a.liste_json();
    let hinweise: Vec<&Value> = wert["providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| &p["hints"])
        .collect();
    assert!(
        hinweise[0]
            .as_array()
            .unwrap()
            .contains(&json!("override_active"))
    );
    assert!(
        !hinweise[1]
            .as_array()
            .unwrap()
            .contains(&json!("override_active"))
    );
}

#[test]
fn zeige_hat_details_und_unbekannte_id_ist_none() {
    let a = ansicht(&[], None);
    assert!(a.zeige_json("nope").is_none());
    let k = a.zeige_json("kimi").unwrap();
    assert_eq!(k["dialect"]["usage"], "kimi");
    assert_eq!(
        k["errors"]["billing_codes"],
        json!(["exceeded_current_quota_error"])
    );
    assert_eq!(
        k["retry"],
        json!({ "attempts": 3, "max_retry_after_ms": 30000 })
    );
    assert_eq!(k["balance"], "kimi");
    assert_eq!(k["models"][0]["default"], true);
    assert_eq!(k["models"][0]["vision"], true);
    assert!(!k.to_string().contains("https://"));

    let d = a.zeige_json("deepseek").unwrap();
    assert_eq!(d["models"][0]["id"], "deepseek-flash");
    assert_eq!(d["models"][0]["vision"], true);
    assert_eq!(d["models"][1]["id"], "deepseek-v4-pro");
    assert_eq!(d["models"][1]["vision"], false);
}

#[test]
fn pruefung_meldet_politik_und_preisfehler_ohne_abbruch() {
    let mut a = ansicht(&[], None);
    let ok = a.pruefung_json();
    assert_eq!(ok["ok"], true);
    a.politik = Err("router.v1.json: kaputt".to_owned());
    let bericht = a.pruefung_json();
    assert_eq!(bericht["ok"], false);
    assert_eq!(bericht["router"]["ok"], false);
    assert_eq!(bericht["registry"]["ok"], true);
    // Ohne Politik sind in_ladders und der Hinweis not_in_ladders unbekannt.
    let liste = a.liste_json();
    assert!(liste["providers"][0]["models"][0]["in_ladders"].is_null());
    assert!(
        !liste["providers"][2]["hints"]
            .as_array()
            .unwrap()
            .contains(&json!("not_in_ladders"))
    );
}

#[test]
fn schluesselwert_taucht_nie_in_der_ausgabe_auf() {
    // Die Ansicht liest nur das Vorhandensein einer Variable, nie ihren Wert.
    let a = ansicht(&["DEEPSEEK_API_KEY"], None);
    let text = format!(
        "{} {} {}",
        a.liste_json(),
        a.zeige_json("deepseek").unwrap(),
        a.pruefung_json()
    );
    assert!(!text.contains("sk-"));
}
