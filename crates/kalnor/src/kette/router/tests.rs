//! Unit-Tests fuer Politik-Parsing, Schema-Validierung und Failover-Regeln.

use serde_json::{Value, json};

use super::*;
use crate::kette::rollen::Rolle;

fn standard_wert() -> Value {
    serde_json::from_str(konfig::router_eingebettet()).unwrap()
}

fn laden_wert(wert: &Value) -> Result<Politik, String> {
    Politik::laden(&serde_json::to_string(wert).unwrap())
}

/// Wendet `aendern` auf die Startwerte an und laedt das Ergebnis.
fn mit(aendern: impl FnOnce(&mut Value)) -> Result<Politik, String> {
    let mut wert = standard_wert();
    aendern(&mut wert);
    laden_wert(&wert)
}

fn setze(wert: &mut Value, zeiger: &str, neu: Value) {
    *wert
        .pointer_mut(zeiger)
        .unwrap_or_else(|| panic!("Zeiger {zeiger} fehlt")) = neu;
}

fn entferne(wert: &mut Value, zeiger: &str) {
    let (eltern, schluessel) = zeiger.rsplit_once('/').unwrap();
    let eltern = wert.pointer_mut(eltern).unwrap();
    match eltern {
        Value::Object(o) => {
            o.remove(schluessel).unwrap();
        }
        Value::Array(a) => {
            a.remove(schluessel.parse().unwrap());
        }
        _ => panic!("kein Container"),
    }
}

fn eintrag(tier: u8, backend: &str, model: &str, effort: Value, auto: bool, rank: u32) -> Value {
    json!({"tier": tier, "backend": backend, "model": model, "effort": effort,
           "auto": auto, "rank": rank})
}

fn haenge_an(wert: &mut Value, zeiger: &str, neu: Value) {
    wert.pointer_mut(zeiger)
        .unwrap()
        .as_array_mut()
        .unwrap()
        .push(neu);
}

// --- Schema -----------------------------------------------------------

#[test]
fn schema_ist_gueltiges_2020_12_und_offline_baubar() {
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    assert_eq!(
        schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    jsonschema::meta::validate(&schema).expect("Meta-Schema 2020-12");
    jsonschema::options()
        .offline()
        .build(&schema)
        .expect("offline baubar");
}

#[test]
fn eingebettete_politik_besteht_das_schema() {
    let wert = standard_wert();
    let ergebnis = validierer().unwrap().validate(&wert);
    assert!(ergebnis.is_ok(), "{ergebnis:?}");
}

/// C8: ein Backend, das das Namensmuster erfuellt, aber weder fest noch in der Registry
/// steht, scheitert im Lader (Leiter und `never_auto`), nicht am Schema.
#[test]
fn c8_unbekanntes_backend_scheitert_im_lader() {
    let f = mit(|w| {
        w["ladders"]["plan"]["small"]["entries"][0]["backend"] = json!("gemini");
    })
    .unwrap_err();
    assert!(
        f.contains("C8") && f.contains("unknown backend gemini"),
        "{f}"
    );
    assert!(!f.contains("schema violation"), "{f}");
    let f = mit(|w| {
        w["never_auto"][0] = json!("gemini:x");
    })
    .unwrap_err();
    assert!(
        f.contains("C8") && f.contains("never_auto") && f.contains("gemini"),
        "{f}"
    );
    // Ein bekannter Registry-Anbieter ist als never_auto-Eintrag zulaessig.
    assert!(mit(|w| w["never_auto"] = json!(["local", "kimi"])).is_ok());
}

/// Mutationen, die schon am Schema scheitern (Test 2 der Spec, strukturell).
#[test]
fn strukturelle_mutationen_scheitern_am_schema() {
    let eintrag0 = "/ladders/plan/small/entries/0";
    let lang = "m".repeat(201);
    let stufen: Vec<Value> = (1..=10)
        .map(|n| json!({"tier": n, "name": format!("s{n}")}))
        .collect();
    let setzen: Vec<(&str, String, Value)> = vec![
        ("version 2", "/version".into(), json!(2)),
        (
            "unbekannter Schluessel im Eintrag",
            format!("{eintrag0}/x"),
            json!(1),
        ),
        ("unbekannter Schluessel oben", "/extra".into(), json!(1)),
        (
            "leere Leiter",
            "/ladders/plan/small/entries".into(),
            json!([]),
        ),
        (
            "Backend verletzt das Namensmuster",
            format!("{eintrag0}/backend"),
            json!("Gemini"),
        ),
        ("Modell leer", format!("{eintrag0}/model"), json!("")),
        (
            "Modell mit Leerzeichen",
            format!("{eintrag0}/model"),
            json!("a b"),
        ),
        (
            "Modell mit fuehrendem Minus",
            format!("{eintrag0}/model"),
            json!("-x"),
        ),
        ("Modell zu lang", format!("{eintrag0}/model"), json!(lang)),
        (
            "unbekannter Effort",
            format!("{eintrag0}/effort"),
            json!("ultra"),
        ),
        ("Stufe 0", format!("{eintrag0}/tier"), json!(0)),
        ("Stufe 10", format!("{eintrag0}/tier"), json!(10)),
        ("Rang 0", format!("{eintrag0}/rank"), json!(0)),
        ("Rang 1000", format!("{eintrag0}/rank"), json!(1000)),
        (
            "auto kein Wahrheitswert",
            format!("{eintrag0}/auto"),
            json!("ja"),
        ),
        (
            "source mit Umlaut",
            format!("{eintrag0}/source"),
            json!("Größe"),
        ),
        ("note mit Umlaut", "/note".into(), json!("Größe")),
        ("tiers leer", "/tiers".into(), json!([])),
        ("zehn Stufen", "/tiers".into(), json!(stufen)),
        (
            "Stufenname mit Grossbuchstaben",
            "/tiers/0/name".into(),
            json!("Light"),
        ),
        (
            "Schwelle 0",
            "/task_classes/plan/large_if_any/repo_files".into(),
            json!(0),
        ),
        (
            "when_unknown falsch",
            "/task_classes/plan/when_unknown".into(),
            json!("hard"),
        ),
        (
            "never_auto verletzt das Namensmuster",
            "/never_auto/0".into(),
            json!("Gemini"),
        ),
        (
            "never_auto doppelt",
            "/never_auto".into(),
            json!(["local", "local"]),
        ),
        (
            "unbekannter block_status",
            "/quota/block_status/0".into(),
            json!("ok"),
        ),
        (
            "block_status doppelt",
            "/quota/block_status".into(),
            json!(["empty", "empty"]),
        ),
        ("min_samples 0", "/measurement/min_samples".into(), json!(0)),
        ("last_chains 0", "/measurement/last_chains".into(), json!(0)),
        (
            "last_chains 101",
            "/measurement/last_chains".into(),
            json!(101),
        ),
        (
            "reviewer.other_backend false",
            "/reviewer/other_backend".into(),
            json!(false),
        ),
        (
            "reviewer.min_builder_tier false",
            "/reviewer/min_builder_tier".into(),
            json!(false),
        ),
        (
            "Tokenmenge negativ",
            "/static_estimate_tokens/plan/input".into(),
            json!(-1),
        ),
        (
            "Tokenmenge zu gross",
            "/static_estimate_tokens/plan/output".into(),
            json!(100_000_001_u64),
        ),
    ];
    for (name, zeiger, neu) in setzen {
        // Neue Schluessel entstehen ueber `einfuegen`, vorhandene werden ersetzt.
        let ergebnis = mit(|w| match w.pointer_mut(&zeiger) {
            Some(ziel) => *ziel = neu,
            None => {
                let (eltern, schluessel) = zeiger.rsplit_once('/').unwrap();
                w.pointer_mut(if eltern.is_empty() { "" } else { eltern })
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .insert(schluessel.to_owned(), neu);
            }
        });
        let fehler = ergebnis.expect_err(name);
        assert!(
            fehler.starts_with("router.v1.json: schema violation"),
            "{name}: {fehler}"
        );
    }
    // Fehlende Pflichtfelder, Klassen und Rollen.
    for zeiger in [
        "/version",
        "/ladders/plan/large",
        "/ladders/review",
        "/ladders/plan/small/entries/0/effort",
        "/task_classes/work/hard_if_any/criteria",
        "/quota/block_status",
        "/reviewer",
        "/never_auto",
    ] {
        let fehler = mit(|w| entferne(w, zeiger)).expect_err(zeiger);
        assert!(
            fehler.starts_with("router.v1.json: schema violation"),
            "{zeiger}: {fehler}"
        );
    }
    // 33 Eintraege.
    let fehler = mit(|w| {
        let e = w["ladders"]["plan"]["small"]["entries"][0].clone();
        w["ladders"]["plan"]["small"]["entries"] = json!(vec![e; 33]);
    })
    .unwrap_err();
    assert!(fehler.starts_with("router.v1.json: schema violation"));
}

#[test]
fn kein_json_ist_ein_fehler_mit_praefix() {
    let fehler = Politik::laden("{nicht json").unwrap_err();
    assert!(
        fehler.starts_with("router.v1.json: invalid JSON"),
        "{fehler}"
    );
    let fehler = Politik::laden("").unwrap_err();
    assert!(fehler.starts_with("router.v1.json: "), "{fehler}");
}

#[test]
fn schemafehler_geben_keine_dateiinhalte_wieder() {
    let fehler = mit(|w| {
        setze(
            w,
            "/ladders/plan/small/entries/0/backend",
            json!("GEHEIMER-WERT-4711"),
        );
    })
    .unwrap_err();
    assert!(!fehler.contains("GEHEIMER-WERT-4711"), "{fehler}");
    let fehler = mit(|w| w["GEHEIMER-SCHLUESSEL-4711"] = json!(1)).unwrap_err();
    assert!(!fehler.contains("GEHEIMER-SCHLUESSEL-4711"), "{fehler}");
}

// --- Startwerte -------------------------------------------------------

type Zeile<'a> = (u8, &'a str, &'a str, Option<&'a str>, bool, u32);

fn pruefe_leiter(p: &Politik, rolle: LeiterRolle, klasse: &str, start: u8, soll: &[Zeile<'_>]) {
    let leiter = p.leiter(rolle, klasse).unwrap();
    assert_eq!(leiter.start_tier, start, "{} {klasse}", rolle.name());
    let ist: Vec<Zeile<'_>> = leiter
        .eintraege
        .iter()
        .map(|e| {
            (
                e.tier,
                e.backend.name(),
                e.model.as_str(),
                e.effort.as_deref(),
                e.auto,
                e.rank,
            )
        })
        .collect();
    assert_eq!(ist, soll, "{} {klasse}", rolle.name());
}

#[test]
fn startwerte_sind_gueltig_und_entsprechen_der_spec() {
    use LeiterRolle::{Implement, Plan, Review};
    let p = Politik::standard().unwrap();
    assert_eq!(p.quelle(), PolitikQuelle::Eingebettet);
    let stufen: Vec<(u8, &str)> = p
        .stufen()
        .iter()
        .map(|s| (s.tier, s.name.as_str()))
        .collect();
    assert_eq!(
        stufen,
        [
            (1, "light"),
            (2, "standard"),
            (3, "strong"),
            (4, "frontier")
        ]
    );
    let sonnet = "claude-sonnet-5-5";
    let opus = "claude-opus-5-5";
    let haiku = "claude-haiku-5-5";
    let fable = "claude-fable-5-1";
    let luna = "gpt-6-luna";
    let sol = "gpt-6.1-sol";
    let flash = "deepseek-flash";
    let pro = "deepseek-v4-pro";
    pruefe_leiter(
        &p,
        Plan,
        "small",
        2,
        &[
            (2, "claude", sonnet, None, true, 1),
            (1, "deepseek", flash, None, true, 2),
            (1, "claude", haiku, None, true, 3),
            (3, "claude", opus, Some("high"), true, 4),
        ],
    );
    pruefe_leiter(
        &p,
        Plan,
        "large",
        3,
        &[
            (3, "claude", opus, Some("high"), true, 1),
            (2, "codex", sol, None, true, 2),
            (4, "claude", fable, None, false, 3),
        ],
    );
    pruefe_leiter(
        &p,
        Implement,
        "routine",
        1,
        &[
            (1, "codex", luna, None, true, 1),
            (2, "deepseek", pro, None, true, 2),
            (2, "claude", sonnet, Some("medium"), true, 3),
            (1, "claude", haiku, None, true, 4),
            (1, "deepseek", flash, None, true, 5),
        ],
    );
    pruefe_leiter(
        &p,
        Implement,
        "hard",
        2,
        &[
            (2, "deepseek", pro, None, true, 1),
            (2, "claude", sonnet, Some("high"), true, 2),
            (2, "codex", sol, None, true, 3),
            (3, "claude", opus, None, true, 4),
            (4, "claude", fable, None, false, 5),
        ],
    );
    pruefe_leiter(
        &p,
        Review,
        "routine",
        2,
        &[
            (2, "claude", sonnet, None, true, 1),
            (1, "codex", luna, None, true, 2),
            (1, "deepseek", flash, None, true, 3),
            (1, "claude", haiku, None, true, 4),
            (2, "codex", sol, Some("high"), true, 5),
        ],
    );
    pruefe_leiter(
        &p,
        Review,
        "hard",
        3,
        &[
            (3, "claude", opus, None, true, 1),
            (2, "codex", sol, Some("high"), true, 2),
            (4, "claude", fable, None, false, 3),
        ],
    );

    let k = p.aufgabenklassen();
    assert_eq!(k.plan.large_if_any.repo_files, Some(100));
    assert_eq!(k.plan.large_if_any.repo_bytes, Some(2_097_152));
    assert_eq!(k.plan.when_unknown, "large");
    assert_eq!(k.work.hard_if_any.tickets, Some(4));
    assert_eq!(k.work.hard_if_any.criteria, Some(20));
    assert_eq!(k.work.hard_if_any.write_paths, Some(8));
    assert_eq!(k.work.when_unknown, "hard");
    assert_eq!(p.block_status(), ["exhausted", "empty"]);
    assert_eq!(p.messung().min_samples, 5);
    assert_eq!(p.messung().last_chains, 50);
    let s = p.schaetzprofil();
    assert_eq!(
        (s.plan.input, s.plan.cache_read, s.plan.output),
        (20_000, 60_000, 8_000)
    );
    assert_eq!(
        (
            s.implement.input,
            s.implement.cache_read,
            s.implement.output
        ),
        (40_000, 400_000, 24_000)
    );
    assert_eq!(
        (s.review.input, s.review.cache_read, s.review.output),
        (30_000, 120_000, 6_000)
    );
    // never_auto: lokal und Fable, in Gaenze.
    assert!(p.nie_auto(Backend::Lokal, "irgendeins"));
    assert!(p.nie_auto(Backend::Claude, "claude-fable-5-1"));
    assert!(p.nie_auto(Backend::Claude, "claude-fable-5"));
    assert!(p.nie_auto(Backend::Claude, "claude-fable-5-2"));
    assert!(!p.nie_auto(Backend::Claude, sonnet));
    assert!(!p.nie_auto(Backend::Codex, "claude-fable-5-1"));
}

#[test]
fn startwerte_weichen_nicht_von_der_spec_ab() {
    // Der Beispielblock der Spec ist der Quelltext von config/router.v1.json.
    let spec = include_str!("../../../../../docs/router-spec.md");
    let beginn = spec.find("### Startwerte").unwrap();
    let rest = &spec[beginn..];
    let von = rest.find("```json\n").unwrap() + "```json\n".len();
    let bis = von + rest[von..].find("\n```").unwrap();
    let aus_spec: Value = serde_json::from_str(&rest[von..bis]).unwrap();
    assert_eq!(aus_spec, standard_wert());
}

#[test]
fn abfragen_stufe_von_und_stufe_nach_name_und_leiter() {
    let p = Politik::standard().unwrap();
    assert_eq!(p.stufe_von(Backend::Claude, "claude-haiku-5-5"), Some(1));
    assert_eq!(p.stufe_von(Backend::Codex, "gpt-6.1-sol"), Some(2));
    assert_eq!(p.stufe_von(Backend::Claude, "claude-opus-5-5"), Some(3));
    assert_eq!(p.stufe_von(Backend::Claude, "claude-fable-5-1"), Some(4));
    // Backend und Modell zusammen: derselbe Name unter anderem Backend zaehlt nicht.
    assert_eq!(p.stufe_von(Backend::Codex, "claude-opus-5-5"), None);
    assert_eq!(p.stufe_von(Backend::Claude, "unbekannt"), None);
    assert_eq!(p.stufe_nach_name("light"), Some(1));
    assert_eq!(p.stufe_nach_name("frontier"), Some(4));
    assert_eq!(p.stufe_nach_name("Light"), None);
    assert!(p.leiter(LeiterRolle::Plan, "small").is_some());
    assert!(p.leiter(LeiterRolle::Plan, "routine").is_none());
    assert!(p.leiter(LeiterRolle::Review, "large").is_none());
}

#[test]
fn eintrags_id_hat_das_format_von_rolle_parsen() {
    let p = Politik::standard().unwrap();
    for rolle in LeiterRolle::ALLE {
        for klasse in rolle.klassen() {
            for e in &p.leiter(rolle, klasse).unwrap().eintraege {
                let r = Rolle::parsen(&e.id()).unwrap();
                assert_eq!(r.backend, e.backend);
                assert_eq!(r.modell.as_deref(), Some(e.model.as_str()));
                assert_eq!(r.effort, e.effort);
            }
        }
    }
    let opus = &p.leiter(LeiterRolle::Plan, "large").unwrap().eintraege[0];
    assert_eq!(opus.id(), "claude:claude-opus-5-5@high");
}

// --- Override ---------------------------------------------------------

#[test]
fn override_ersetzt_die_politik_vollstaendig() {
    let standard = Politik::standard().unwrap();
    let mut wert = standard_wert();
    setze(&mut wert, "/ladders/plan/small/start_tier", json!(1));
    setze(&mut wert, "/measurement/min_samples", json!(9));
    let p = laden_wert(&wert).unwrap();
    assert_eq!(p.quelle(), PolitikQuelle::Override);
    assert_ne!(p.sha256(), standard.sha256());
    assert_eq!(p.leiter(LeiterRolle::Plan, "small").unwrap().start_tier, 1);
    assert_eq!(p.messung().min_samples, 9);
    // Nichts wird gemischt: der Standardwert ist weg.
    assert_ne!(p, standard);
}

/// Startwerte als Text, `"min_samples": 5` durch `ersatz` ersetzt.
fn text_mit_min_samples(ersatz: &str) -> String {
    let text = serde_json::to_string(&standard_wert()).unwrap();
    let alt = format!(
        "\"min_samples\":{}",
        standard_wert()["measurement"]["min_samples"]
    );
    assert!(text.contains(&alt), "{alt}");
    text.replace(&alt, &format!("\"min_samples\":{ersatz}"))
}

#[test]
fn ganzzahlige_gleitkommaschreibweise_gilt_wie_im_schema() {
    let standard = Politik::standard().unwrap();
    let soll = standard.messung().min_samples;
    let ersatz = [
        format!("{soll}.0"),
        format!("{soll}e0"),
        format!("{soll}.00"),
    ];
    for schreibweise in ersatz {
        let p = Politik::laden(&text_mit_min_samples(&schreibweise))
            .unwrap_or_else(|f| panic!("{schreibweise}: {f}"));
        assert_eq!(p.messung().min_samples, soll, "{schreibweise}");
        // Gleicher Wert, gleicher Hash, wie die Ganzzahl.
        assert_eq!(p.sha256(), standard.sha256(), "{schreibweise}");
    }
    // Echte Bruchwerte scheitern weiter am Schema.
    for bruch in ["5.5", "4.9999", "1e-1"] {
        let fehler = Politik::laden(&text_mit_min_samples(bruch)).unwrap_err();
        assert!(fehler.contains("schema violation"), "{bruch}: {fehler}");
    }
}

#[test]
fn gerundete_gleitkommawerte_werden_nicht_als_ganzzahl_durchgewunken() {
    // Die f64-Rundung macht diese Werte ganzzahlig und im sicheren Bereich;
    // exakt gelesen sind sie es nicht.
    for zahl in [
        "1000.00000000000001",
        "5.000000000000000001",
        "4.9999999999999999999",
        "1e-400",
        "9007199254740993.0",
        "9007199254740992.5",
        "9007199254740993e0",
        "90071992547409.93e2",
        "1e17",
        "18446744073709551616",
    ] {
        let fehler = Politik::laden(&text_mit_min_samples(zahl)).unwrap_err();
        assert!(
            fehler.contains("cannot be represented losslessly"),
            "{zahl}: {fehler}"
        );
        assert!(!fehler.contains(zahl), "{zahl}: Wert in der Meldung");
    }
    // Gleicher Fall an einem Feld mit grossem Wertebereich (repo_bytes).
    let text = serde_json::to_string(&standard_wert()).unwrap();
    assert!(text.contains("\"repo_bytes\":2097152"));
    let text = text.replace(
        "\"repo_bytes\":2097152",
        "\"repo_bytes\":9007199254740993.0",
    );
    assert!(
        Politik::laden(&text)
            .unwrap_err()
            .contains("cannot be represented losslessly")
    );
    // Exakt ganzzahlige Schreibweisen bleiben gueltig, auch mit Exponent
    // und Nullen an den Raendern.
    let soll = Politik::standard().unwrap().messung().min_samples;
    assert_eq!(soll, 5);
    for zahl in ["5.0", "5e0", "0.5e1", "50e-1", "0.05E2", "500.00e-2"] {
        let p =
            Politik::laden(&text_mit_min_samples(zahl)).unwrap_or_else(|f| panic!("{zahl}: {f}"));
        assert_eq!(p.messung().min_samples, soll, "{zahl}");
    }
    // Nullmantisse mit riesigem Exponenten ist exakt 0 und bleibt zulaessig;
    // eine Mantisse ungleich 0 mit solchem Exponenten wird abgelehnt.
    for zahl in [
        "0e9223372036854775808",
        "0.0E-9223372036854775809",
        "-0e99999999999999999999",
    ] {
        assert!(
            zahlen_exakt_pruefen(&text_mit_min_samples(zahl)).is_ok(),
            "{zahl}"
        );
    }
    for zahl in ["1e9223372036854775808", "1e-9223372036854775809"] {
        let fehler = zahlen_exakt_pruefen(&text_mit_min_samples(zahl)).unwrap_err();
        assert!(
            fehler.contains("cannot be represented losslessly"),
            "{zahl}: {fehler}"
        );
    }
    // Zeichenketten mit Ziffern und Anfuehrungszeichen stoeren den Scan nicht.
    let mut wert = standard_wert();
    wert["note"] = json!("a \\\" 1.00000000000000001 b");
    assert!(zahlen_exakt_pruefen(&wert.to_string()).is_ok());
}

#[test]
fn gleicher_text_als_override_hat_gleichen_hash_aber_andere_quelle() {
    let standard = Politik::standard().unwrap();
    let override_ = Politik::laden(konfig::router_eingebettet()).unwrap();
    assert_eq!(override_.sha256(), standard.sha256());
    assert_eq!(override_.quelle(), PolitikQuelle::Override);
    assert_eq!(standard.quelle(), PolitikQuelle::Eingebettet);
    assert_eq!(standard.sha256().len(), 64);
    assert!(standard.sha256().bytes().all(|b| b.is_ascii_hexdigit()));
}

#[test]
fn hash_haengt_nicht_von_schluesselreihenfolge_und_leerraum_ab() {
    let standard = Politik::standard().unwrap();
    let wert = standard_wert();
    // Kompakt statt eingerueckt, umgekehrte Schluesselreihenfolge im Text.
    let Value::Object(objekt) = &wert else {
        panic!("kein Objekt")
    };
    let teile: Vec<String> = objekt
        .iter()
        .rev()
        .map(|(k, v)| format!("{}:{}", serde_json::to_string(k).unwrap(), v))
        .collect();
    let text = format!("{{{}}}", teile.join(","));
    assert_eq!(Politik::laden(&text).unwrap().sha256(), standard.sha256());
}

#[test]
fn eintraege_sind_nach_rang_geordnet_unabhaengig_von_der_dateireihenfolge() {
    let standard = Politik::standard().unwrap();
    let mut wert = standard_wert();
    wert["ladders"]["review"]["routine"]["entries"]
        .as_array_mut()
        .unwrap()
        .reverse();
    wert["tiers"].as_array_mut().unwrap().reverse();
    let p = laden_wert(&wert).unwrap();
    for rolle in LeiterRolle::ALLE {
        for klasse in rolle.klassen() {
            assert_eq!(p.leiter(rolle, klasse), standard.leiter(rolle, klasse));
        }
    }
    assert_eq!(p.stufen(), standard.stufen());
}

// --- Pruefungen C1 bis C7 ---------------------------------------------

fn muss_scheitern(regel: &str, aendern: impl FnOnce(&mut Value)) {
    let fehler = mit(aendern).expect_err(regel);
    assert!(
        fehler.starts_with("router.v1.json: Regel "),
        "{regel}: {fehler}"
    );
    assert!(
        fehler.starts_with(&format!("router.v1.json: Regel {regel},")),
        "{regel}: {fehler}"
    );
}

fn muss_gelingen(was: &str, aendern: impl FnOnce(&mut Value)) {
    if let Err(fehler) = mit(aendern) {
        panic!("{was}: {fehler}");
    }
}

#[test]
fn c1_tiers_lueckenlos_und_eindeutig() {
    muss_gelingen("Reihenfolge frei", |w| {
        w["tiers"].as_array_mut().unwrap().reverse();
    });
    muss_gelingen("ungenutzte Stufe 5", |w| {
        haenge_an(w, "/tiers", json!({"tier": 5, "name": "ultra"}));
    });
    // Luecke: 1, 2, 3, 5.
    muss_scheitern("C1", |w| setze(w, "/tiers/3/tier", json!(5)));
    // Beginnt nicht bei 1: 2, 3, 4, 5.
    muss_scheitern("C1", |w| {
        for (i, n) in (2..=5).enumerate() {
            w["tiers"][i]["tier"] = json!(n);
        }
    });
    // Doppelter Wert.
    muss_scheitern("C1", |w| setze(w, "/tiers/1/tier", json!(1)));
    // Doppelter Name.
    muss_scheitern("C1", |w| setze(w, "/tiers/1/name", json!("light")));
}

#[test]
fn c2_eintrag_hat_stufe_aus_tiers() {
    // Stufe 5 ist deklariert und darf benutzt werden (Leiter bleibt lueckenlos: 3..5).
    muss_gelingen("Stufe deklariert", |w| {
        haenge_an(w, "/tiers", json!({"tier": 5, "name": "ultra"}));
        haenge_an(
            w,
            "/ladders/plan/large/entries",
            eintrag(5, "claude", "claude-fable-6", json!(null), false, 4),
        );
    });
    // Stufe 5 ist nicht deklariert.
    muss_scheitern("C2", |w| {
        haenge_an(
            w,
            "/ladders/plan/large/entries",
            eintrag(5, "claude", "claude-fable-6", json!(null), false, 4),
        );
    });
}

#[test]
fn c3_leiter_eindeutig_lueckenlos_mit_start_tier() {
    muss_gelingen("Eintraege umgeordnet", |w| {
        w["ladders"]["plan"]["small"]["entries"]
            .as_array_mut()
            .unwrap()
            .reverse();
    });
    muss_gelingen("start_tier an der oberen Grenze", |w| {
        setze(w, "/ladders/implement/hard/start_tier", json!(4));
    });
    muss_gelingen("start_tier an der unteren Grenze", |w| {
        setze(w, "/ladders/implement/hard/start_tier", json!(2));
    });
    muss_gelingen("derselbe Rang in verschiedenen Leitern", |w| {
        setze(w, "/ladders/plan/large/entries/0/rank", json!(1));
    });
    // Doppeltes (backend, model), auch mit anderem Effort und Rang.
    muss_scheitern("C3", |w| {
        haenge_an(
            w,
            "/ladders/plan/small/entries",
            eintrag(2, "claude", "claude-sonnet-5-5", json!("low"), true, 9),
        );
    });
    // Doppelter Rang.
    muss_scheitern("C3", |w| {
        setze(w, "/ladders/plan/small/entries/1/rank", json!(1));
    });
    // Stufenluecke in der Leiter: plan.large hat 2, 3, 4; Stufe 3 faellt weg.
    muss_scheitern("C3", |w| entferne(w, "/ladders/plan/large/entries/0"));
    // start_tier nicht in der Leiter: plan.large reicht von 2 bis 4.
    muss_scheitern("C3", |w| {
        setze(w, "/ladders/plan/large/start_tier", json!(1));
    });
    muss_scheitern("C3", |w| {
        setze(w, "/ladders/implement/routine/start_tier", json!(3));
    });
}

#[test]
fn c4_gleiches_modell_hat_ueberall_dieselbe_stufe() {
    muss_gelingen("gleiche Stufe in anderer Leiter", |w| {
        haenge_an(
            w,
            "/ladders/plan/large/entries",
            eintrag(2, "claude", "claude-sonnet-5-5", json!("high"), true, 9),
        );
    });
    muss_gelingen("gleicher Name, anderes Backend, andere Stufe", |w| {
        haenge_an(
            w,
            "/ladders/plan/large/entries",
            eintrag(2, "kimi", "claude-opus-5-5", json!(null), true, 9),
        );
    });
    // Sonnet in plan.large auf Stufe 3 statt 2 (Leiter bleibt lueckenlos).
    muss_scheitern("C4", |w| {
        haenge_an(
            w,
            "/ladders/plan/large/entries",
            eintrag(3, "claude", "claude-sonnet-5-5", json!(null), true, 9),
        );
    });
}

#[test]
fn c5_effort_passt_zum_backend() {
    muss_gelingen("claude@max", |w| {
        setze(w, "/ladders/plan/small/entries/0/effort", json!("max"));
    });
    muss_gelingen("codex@xhigh", |w| {
        setze(w, "/ladders/plan/large/entries/1/effort", json!("xhigh"));
    });
    muss_gelingen("local@high", |w| {
        haenge_an(
            w,
            "/ladders/implement/routine/entries",
            eintrag(1, "local", "qwen3", json!("high"), false, 9),
        );
    });
    muss_scheitern("C5", |w| {
        setze(w, "/ladders/plan/small/entries/1/effort", json!("low"));
    });
    muss_scheitern("C5", |w| {
        setze(w, "/ladders/plan/large/entries/1/effort", json!("max"));
    });
    muss_scheitern("C5", |w| {
        haenge_an(
            w,
            "/ladders/implement/routine/entries",
            eintrag(1, "local", "qwen3", json!("xhigh"), false, 9),
        );
    });
    muss_scheitern("C5", |w| {
        haenge_an(
            w,
            "/ladders/implement/routine/entries",
            eintrag(1, "kimi", "kimi-k3", json!("low"), true, 9),
        );
    });
}

#[test]
fn c6_rollenangabe_ist_parsbar() {
    // Doppelpunkt im Modell ist erlaubt (wie `qwen3:8b`).
    muss_gelingen("Modell mit Doppelpunkt", |w| {
        haenge_an(
            w,
            "/ladders/implement/routine/entries",
            eintrag(1, "local", "qwen3:8b", json!(null), false, 9),
        );
    });
    // NUL besteht das Schema, nicht aber Rolle::parsen.
    muss_scheitern("C6", |w| {
        haenge_an(
            w,
            "/ladders/implement/routine/entries",
            eintrag(1, "local", "qwen3\u{0}8b", json!(null), false, 9),
        );
    });
    // `@` im Modell erzeugt einen Effort-Rest, den Rolle::parsen ablehnt.
    muss_scheitern("C6", |w| {
        haenge_an(
            w,
            "/ladders/implement/routine/entries",
            eintrag(1, "local", "qwen3@8b", json!(null), false, 9),
        );
    });
    // `@` mit gueltigem Effort: Rolle::parsen gelingt, bindet aber Modell
    // `claude-fable-5-1` mit Effort `high` statt des Eintrags (Roundtrip),
    // und never_auto (C7) trifft den Rohnamen nicht.
    muss_scheitern("C6", |w| {
        haenge_an(
            w,
            "/ladders/implement/routine/entries",
            eintrag(1, "claude", "claude-fable-5-1@high", json!(null), true, 9),
        );
    });
    // Gleiche ID `claude:claude-sonnet-5-5@high` wie Modell + Effort high.
    muss_scheitern("C6", |w| {
        haenge_an(
            w,
            "/ladders/plan/large/entries",
            eintrag(2, "claude", "claude-sonnet-5-5@high", json!(null), true, 9),
        );
    });
}

#[test]
fn c7_never_auto_und_lokal_sind_nicht_auto() {
    muss_gelingen("never_auto ohne Treffer", |w| {
        haenge_an(w, "/never_auto", json!("kimi"));
    });
    muss_gelingen("never_auto trifft ein auto-false-Modell", |w| {
        haenge_an(w, "/never_auto", json!("codex:gpt-nicht-in-der-politik"));
    });
    muss_gelingen("lokal mit auto false", |w| {
        haenge_an(
            w,
            "/ladders/implement/routine/entries",
            eintrag(1, "local", "qwen3", json!(null), false, 9),
        );
    });
    // Modellgenau.
    muss_scheitern("C7", |w| {
        haenge_an(w, "/never_auto", json!("claude:claude-haiku-5-5"));
    });
    // Ganzes Backend.
    muss_scheitern("C7", |w| haenge_an(w, "/never_auto", json!("codex")));
    // Lokal mit auto true, auch wenn never_auto `local` nicht nennt.
    muss_scheitern("C7", |w| {
        setze(w, "/never_auto", json!(["claude:claude-fable-5-1"]));
        haenge_an(
            w,
            "/ladders/implement/routine/entries",
            eintrag(1, "local", "qwen3", json!(null), true, 9),
        );
    });
    // Fable auf auto true.
    muss_scheitern("C7", |w| {
        setze(w, "/ladders/plan/large/entries/2/auto", json!(true));
    });
}

#[test]
fn regelfehler_nennen_keine_modellnamen_aus_der_datei() {
    let fehler = mit(|w| {
        haenge_an(
            w,
            "/ladders/implement/routine/entries",
            eintrag(1, "local", "GEHEIM-4711", json!(null), true, 9),
        );
    })
    .unwrap_err();
    assert!(fehler.contains("Regel C7"), "{fehler}");
    assert!(!fehler.contains("GEHEIM-4711"), "{fehler}");
    let fehler = mit(|w| {
        haenge_an(
            w,
            "/ladders/plan/small/entries",
            eintrag(2, "claude", "claude-sonnet-5-5", json!("low"), true, 9),
        );
    })
    .unwrap_err();
    assert!(fehler.contains("Regel C3"), "{fehler}");
    assert!(!fehler.contains("claude-sonnet"), "{fehler}");
}
