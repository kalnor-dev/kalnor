//! Conformance-Tests: jeder Fall in `testdaten/conformance` wird gleich beurteilt.
//! Der Generator-Test schreibt die Ketten-Faelle neu (mit `#[ignore]`).

use std::fs;
use std::path::{Path, PathBuf};

use kalnor_protokoll::ereignis::Ereignis;
use kalnor_protokoll::kanonisch::GENESIS_HASH;
use kalnor_protokoll::kanonisch::hash_wert;
use kalnor_protokoll::kette::{KettenFehler, pruefe_kette};
use kalnor_protokoll::vertrag::pruefe_vertrag;
use serde_json::Value;

const VERTRAEGE: &[&str] = &[
    "billing",
    "browser_anchor",
    "candidate",
    "chain_review",
    "event",
    "lifecycle",
    "plan_ticket",
    "profile",
    "receipt",
    "request",
    "review",
    "revision",
];

fn testdaten() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdaten/conformance")
}

fn dokument(pfad: &Path) -> Value {
    let text = fs::read_to_string(pfad).unwrap_or_else(|fehler| {
        panic!("{} nicht lesbar: {fehler}", pfad.display());
    });
    let wert: Value = serde_json::from_str(&text).unwrap_or_else(|fehler| {
        panic!("{} kein JSON: {fehler}", pfad.display());
    });
    wert.get("document")
        .cloned()
        .unwrap_or_else(|| panic!("{} ohne document", pfad.display()))
}

fn faelle(ordner: &str) -> Vec<PathBuf> {
    let mut pfade: Vec<PathBuf> = fs::read_dir(testdaten().join(ordner))
        .unwrap_or_else(|fehler| panic!("{ordner} nicht lesbar: {fehler}"))
        .map(|eintrag| eintrag.expect("Eintrag").path())
        .collect();
    pfade.sort();
    pfade
}

fn erwarteter_fehler(pfad: &Path) -> Option<String> {
    let text = fs::read_to_string(pfad).unwrap_or_else(|fehler| {
        panic!("{} nicht lesbar: {fehler}", pfad.display());
    });
    let wert: Value = serde_json::from_str(&text)
        .unwrap_or_else(|fehler| panic!("{} kein JSON: {fehler}", pfad.display()));
    wert.get("expect_error")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

#[test]
fn conformance_schemata() {
    for vertrag in VERTRAEGE {
        for (ordner, soll_gueltig) in [("valid", true), ("invalid", false)] {
            for pfad in faelle(&format!("{vertrag}/{ordner}")) {
                let ergebnis = pruefe_vertrag(vertrag, &dokument(&pfad));
                if soll_gueltig {
                    assert!(
                        ergebnis.is_ok(),
                        "{} muss gueltig sein, ist aber: {ergebnis:?}",
                        pfad.display()
                    );
                } else {
                    let fehler =
                        ergebnis.expect_err(&format!("{} muss ungueltig sein", pfad.display()));
                    let erwartet = erwarteter_fehler(&pfad)
                        .unwrap_or_else(|| panic!("{} ohne expect_error", pfad.display()));
                    assert!(
                        fehler.to_string().contains(&erwartet),
                        "{}: Fehler \"{}\" enthaelt nicht \"{}\"",
                        pfad.display(),
                        fehler,
                        erwartet
                    );
                }
            }
        }
    }
}

#[test]
fn browser_anker_rundtrip() {
    for pfad in faelle("browser_anchor/valid") {
        let wert = dokument(&pfad);
        let anker: kalnor_protokoll::BrowserAnker =
            serde_json::from_value(wert.clone()).expect("Anker");
        assert_eq!(
            serde_json::to_value(anker).expect("Anker serialisieren"),
            wert
        );
    }
    for pfad in faelle("browser_anchor/invalid") {
        assert!(serde_json::from_value::<kalnor_protokoll::BrowserAnker>(dokument(&pfad)).is_err());
    }
}

#[test]
fn ereignisse_rundtrip_validiert_gegen_schema() {
    for pfad in faelle("event/valid") {
        let dokument = dokument(&pfad);
        pruefe_vertrag("event", &dokument).unwrap_or_else(|fehler| {
            panic!("{} ist kein gueltiges Ereignis: {fehler}", pfad.display())
        });
        let ereignis: Ereignis = serde_json::from_value(dokument.clone())
            .unwrap_or_else(|fehler| panic!("{} kein Ereignis: {fehler}", pfad.display()));
        let zurueck = serde_json::to_value(&ereignis).expect("Ereignis serialisiert nicht");
        assert_eq!(
            zurueck,
            dokument,
            "Roundtrip von {} aendert den Wert",
            pfad.display()
        );
        pruefe_vertrag("event", &zurueck).unwrap_or_else(|fehler| {
            panic!("Roundtrip von {} ungueltig: {fehler}", pfad.display())
        });
    }
}

#[test]
fn conformance_kette() {
    for (ordner, soll_gueltig) in [("valid", true), ("invalid", false)] {
        for pfad in faelle(&format!("chain/{ordner}")) {
            let liste: Vec<Value> = serde_json::from_value(dokument(&pfad))
                .unwrap_or_else(|fehler| panic!("{} keine Kette: {fehler}", pfad.display()));
            let ergebnis = pruefe_kette(&liste);
            if soll_gueltig {
                assert!(
                    ergebnis.is_ok(),
                    "{} muss gueltig sein: {ergebnis:?}",
                    pfad.display()
                );
            } else {
                let fehler =
                    ergebnis.expect_err(&format!("{} muss ungueltig sein", pfad.display()));
                let erwartet = erwarteter_fehler(&pfad)
                    .unwrap_or_else(|| panic!("{} ohne expect_error", pfad.display()));
                assert!(
                    ketten_variante_passt(&fehler, &erwartet),
                    "{}: Variante {fehler:?} passt nicht zu {erwartet}",
                    pfad.display()
                );
            }
        }
    }
}

fn ketten_variante_passt(fehler: &KettenFehler, erwartet: &str) -> bool {
    match fehler {
        KettenFehler::Sequenz { .. } => erwartet.contains("seq"),
        KettenFehler::RunIdWechsel { .. } => erwartet.contains("run_id"),
        KettenFehler::FalschesGenesis { .. } => erwartet.contains("genesis"),
        KettenFehler::HashStimmtNicht { .. } => erwartet.contains("hash"),
        KettenFehler::Vertrag { .. } => erwartet.contains("vertrag"),
        KettenFehler::Leer | KettenFehler::Kanonisch(_) => false,
    }
}

// Generator fuer die Ketten-Faelle. Laedt die validen Ereignisse, verknuepft
// sie neu und faelscht die invalid-Faelle gezielt.
#[test]
#[ignore]
fn erzeuge_kette_testfaelle() {
    let claude = verketten(&[
        "claude-0-run_started",
        "claude-1-assistant_text",
        "claude-2-tool_call",
        "claude-3-tool_result",
        "claude-4-rate_limit",
        "claude-5-usage",
        "claude-6-run_finished",
    ]);
    let codex = verketten(&[
        "codex-0-run_started",
        "codex-1-tool_call",
        "codex-2-tool_result",
        "codex-3-unknown",
        "codex-4-assistant_text",
        "codex-5-usage",
        "codex-6-run_finished",
    ]);

    let ziel = testdaten().join("chain");
    fs::create_dir_all(ziel.join("valid")).expect("valid");
    fs::create_dir_all(ziel.join("invalid")).expect("invalid");

    schreibe(
        &ziel.join("valid/claude-run.json"),
        "claude-shaped run, seq 0..6, genesis prev_hash",
        None,
        &Value::Array(claude.clone()),
    );
    schreibe(
        &ziel.join("valid/codex-run.json"),
        "codex-shaped run, codex model/cost unknown, thread_cumulative usage",
        None,
        &Value::Array(codex),
    );

    let mut umgeordnet = claude.clone();
    umgeordnet.swap(1, 2);
    hashes_neu(&mut umgeordnet);
    schreibe(
        &ziel.join("invalid/reordered.json"),
        "events 1 and 2 swapped",
        Some("seq"),
        &Value::Array(umgeordnet),
    );

    let mut run_wechsel = claude.clone();
    run_wechsel[3]["run_id"] = Value::String("run_cccccccccccccccccccccccccccccccc".to_owned());
    hashes_neu(&mut run_wechsel);
    schreibe(
        &ziel.join("invalid/run-id-switch.json"),
        "event of another run spliced in",
        Some("run_id"),
        &Value::Array(run_wechsel),
    );

    let mut luecke = claude.clone();
    luecke.remove(3);
    hashes_neu(&mut luecke);
    schreibe(
        &ziel.join("invalid/seq-gap.json"),
        "event seq 3 removed: seq jumps 2 -> 4",
        Some("seq"),
        &Value::Array(luecke),
    );

    let mut start_bei_eins = claude[0].clone();
    start_bei_eins["seq"] = serde_json::json!(1);
    schreibe(
        &ziel.join("invalid/starts-at-one.json"),
        "seq must start at 0",
        Some("seq"),
        &Value::Array(vec![start_bei_eins]),
    );

    let mut gefaelscht = claude.clone();
    gefaelscht[2]["payload"]["input"]["command"] = Value::String("rm -rf /".to_owned());
    schreibe(
        &ziel.join("invalid/tampered-payload.json"),
        "payload of seq 2 changed after the fact; seq 3 prev_hash no longer matches",
        Some("hash"),
        &Value::Array(gefaelscht),
    );

    let mut falsches_genesis = claude.clone();
    falsches_genesis[0]["prev_hash"] = Value::String("1".repeat(64));
    schreibe(
        &ziel.join("invalid/wrong-genesis.json"),
        "first event does not carry the genesis prev_hash",
        Some("genesis"),
        &Value::Array(falsches_genesis),
    );

    let mut extra_feld = claude.clone();
    extra_feld[1]["payload"]["extra"] = serde_json::json!(1);
    schreibe(
        &ziel.join("invalid/extra-field-stale-hash.json"),
        "extra payload field at seq 1; seq 2 prev_hash stays unchanged",
        Some("vertrag"),
        &Value::Array(extra_feld),
    );
}

fn verketten(namen: &[&str]) -> Vec<Value> {
    let mut ereignisse = Vec::new();
    let mut vor_hash = GENESIS_HASH.to_owned();
    for name in namen {
        let pfad = testdaten().join("event/valid").join(format!("{name}.json"));
        let mut ereignis = dokument(&pfad);
        ereignis["prev_hash"] = Value::String(vor_hash.clone());
        vor_hash = hash_wert(&ereignis).expect("Hash");
        ereignisse.push(ereignis);
    }
    ereignisse
}

/// Setzt alle `prev_hash` neu, sodass nach einer Zielmutation nur die
/// Zielverletzung uebrig bleibt (ausser bei gezielt stale gehaltenen Hashes).
fn hashes_neu(ereignisse: &mut [Value]) {
    for position in 0..ereignisse.len() {
        let vor_hash = if position == 0 {
            GENESIS_HASH.to_owned()
        } else {
            hash_wert(&ereignisse[position - 1]).expect("Hash")
        };
        ereignisse[position]["prev_hash"] = Value::String(vor_hash);
    }
}

fn schreibe(pfad: &Path, reason: &str, expect_error: Option<&str>, dokument: &Value) {
    let mut objekt = serde_json::Map::new();
    objekt.insert("reason".to_owned(), Value::String(reason.to_owned()));
    if let Some(text) = expect_error {
        objekt.insert("expect_error".to_owned(), Value::String(text.to_owned()));
    }
    objekt.insert("document".to_owned(), dokument.clone());
    let text = serde_json::to_string_pretty(&Value::Object(objekt)).expect("pretty");
    fs::write(pfad, format!("{text}\n")).expect("schreiben");
}
