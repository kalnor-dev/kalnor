//! Mapper-Tests gegen die aufgezeichneten Codex-Teststroeme.

use std::fs;
use std::path::{Path, PathBuf};

use kalnor_protokoll::Payload;
use kalnor_protokoll::ereignis::{LaufEndStatus, Nutzung};
use kalnor_protokoll::kanonisch::GENESIS_HASH;
use kalnor_protokoll::vertrag::pruefe_vertrag;
use kalnor_protokoll::wert::Wert;
use kalnor_runner::{Abschlussergebnis, Beendigung, CodexBasis, CodexMapper, Grund};
use serde_json::{Value, json};

const PRUEF_RUN_ID: &str = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PRUEF_TS: &str = "1970-01-01T00:00:00.000Z";

fn testdaten() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdaten/codex")
}

fn zeilen(name: &str) -> Vec<String> {
    let pfad = testdaten().join(name);
    fs::read_to_string(&pfad)
        .unwrap_or_else(|fehler| panic!("{} nicht lesbar: {fehler}", pfad.display()))
        .lines()
        .map(str::to_owned)
        .collect()
}

fn ist_gueltig(payload: &Payload) -> bool {
    let mut umschlag = serde_json::Map::new();
    umschlag.insert("schema_version".to_owned(), json!(0));
    umschlag.insert("run_id".to_owned(), json!(PRUEF_RUN_ID));
    umschlag.insert("seq".to_owned(), json!(0));
    umschlag.insert("ts".to_owned(), json!(PRUEF_TS));
    umschlag.insert("type".to_owned(), json!(payload.typ()));
    umschlag.insert("actor_id".to_owned(), json!("pruefung"));
    umschlag.insert(
        "payload".to_owned(),
        serde_json::to_value(payload).expect("Payload serialisiert nicht"),
    );
    umschlag.insert("prev_hash".to_owned(), json!(GENESIS_HASH));
    pruefe_vertrag("event", &Value::Object(umschlag)).is_ok()
}

fn mapper(basis: &CodexBasis) -> CodexMapper {
    CodexMapper::neu(Wert::Unbekannt, Wert::Bekannt("/work/x".to_owned()), basis)
}

#[test]
fn mapper_liest_rate_limits_ohne_unbekannte_sitzungsfelder() {
    let mut mapper = mapper(&CodexBasis::Null);
    let payload = mapper.zeile(r#"{"type":"account.rate_limits.updated","timestamp":"2026-11-12T10:00:00Z","rate_limits":{"primary":{"used_percent":82.5,"window_minutes":300,"resets_at":1794480000,"token":"must-not-escape"},"secondary":{"used_percent":20}},"auth":{"access_token":"secret"}}"#);
    assert_eq!(payload.len(), 1);
    let Payload::QuotaObserved(observed) = &payload[0] else {
        panic!("quota_observed erwartet");
    };
    assert_eq!(observed.values["primary"]["used_per_mille"], json!(825));
    assert_eq!(observed.values["primary"]["window_minutes"], json!(300));
    assert!(ist_gueltig(&payload[0]));
    assert!(
        !serde_json::to_string(observed)
            .expect("serialize")
            .contains("secret")
    );
}

/// Bildet alle Zeilen ab; jede Zeile ausser `turn.started` muss mindestens
/// ein Ereignis erzeugen, jedes Ereignis muss schema-gueltig sein.
fn map_strom(name: &str, basis: &CodexBasis) -> (Vec<Payload>, CodexMapper) {
    let zeilen = zeilen(name);
    let mut mapper = mapper(basis);
    let mut ereignisse = Vec::new();
    for zeile in &zeilen {
        let ausgabe = mapper.zeile(zeile);
        let typ = serde_json::from_str::<Value>(zeile)
            .ok()
            .and_then(|wert| wert.get("type").and_then(Value::as_str).map(str::to_owned));
        if typ.as_deref() != Some("turn.started") {
            assert!(!ausgabe.is_empty(), "Zeile verliert sich: {zeile}");
        }
        ereignisse.extend(ausgabe);
    }
    for ereignis in &ereignisse {
        assert!(ist_gueltig(ereignis), "ungueltig: {ereignis:?}");
    }
    // Kein Zeilenverlust: Ereignisse plus gezaehlte redundante Zeilen.
    let redundant = zeilen
        .iter()
        .filter(|zeile| zeile.contains("\"turn.started\""))
        .count() as u64;
    assert_eq!(mapper.redundante_zeilen(), redundant);
    assert_eq!(ereignisse.len() + redundant as usize, zeilen.len());
    (ereignisse, mapper)
}

fn nutzungen(ereignisse: &[Payload]) -> Vec<&Nutzung> {
    ereignisse
        .iter()
        .filter_map(|payload| match payload {
            Payload::Usage(nutzung) => Some(nutzung),
            _ => None,
        })
        .collect()
}

fn beendigung(code: i32) -> Abschlussergebnis {
    Abschlussergebnis {
        beendigung: Some(Beendigung::ExitCode(code)),
        grund: Grund::Beendet,
        ausgabe_vollstaendig: true,
        ausgabe_detail: None,
        dauer_ms: 0,
        ueberlebende: Vec::new(),
        ziel_blockiert: false,
        aufraeum_fehler: None,
        cgroup_entfernt: true,
        rest_nach_wurzel: Vec::new(),
        nachlauf_ms: 0,
        cgroup_kill: false,
    }
}

#[test]
fn lauf_strom_wird_vollstaendig_und_schemagueltig_abgebildet() {
    let (ereignisse, mut mapper) = map_strom("codex-run.jsonl", &CodexBasis::Null);
    let typen: Vec<&str> = ereignisse
        .iter()
        .map(|payload| match payload {
            Payload::RunStarted(_) => "run_started",
            Payload::AssistantText(_) => "assistant_text",
            Payload::ToolCall(_) => "tool_call",
            Payload::ToolResult(_) => "tool_result",
            Payload::Usage(_) => "usage",
            _ => "anderes",
        })
        .collect();
    assert_eq!(
        typen,
        vec![
            "run_started",
            "assistant_text",
            "tool_call",
            "tool_result",
            "assistant_text",
            "usage"
        ]
    );

    let Payload::RunStarted(gestartet) = &ereignisse[0] else {
        panic!("run_started erwartet");
    };
    assert_eq!(gestartet.backend, "codex");
    assert_eq!(
        gestartet.session_id,
        Wert::Bekannt("01a1ca53-39c9-7810-b242-f6d77e96b851".to_owned())
    );
    assert_eq!(gestartet.model, Wert::Unbekannt);
    assert_eq!(gestartet.cwd, Wert::Bekannt("/work/x".to_owned()));

    let Payload::ToolCall(aufruf) = &ereignisse[2] else {
        panic!("tool_call erwartet");
    };
    assert_eq!(aufruf.call_id, "item_1");
    assert_eq!(aufruf.name, "command_execution");
    assert_eq!(
        aufruf.input,
        json!({"command": "/usr/bin/bash -lc 'cat README.md'"})
    );

    let Payload::ToolResult(ergebnis) = &ereignisse[3] else {
        panic!("tool_result erwartet");
    };
    assert_eq!(ergebnis.call_id, "item_1");
    assert_eq!(ergebnis.output, "Kalnor Codex Probe\n");
    assert_eq!(ergebnis.is_error, Wert::Bekannt(false));
    assert_eq!(ergebnis.exit_code, Wert::Bekannt(0));

    let (beendet, offene) = mapper.abschluss(&beendigung(0));
    assert!(offene.is_empty());
    assert_eq!(beendet.status, LaufEndStatus::Completed);
    assert_eq!(beendet.exit_code, Some(0));
    assert_eq!(beendet.reported_cost_micro_usd, None);
    match beendet.detail {
        Wert::Bekannt(text) => {
            assert_eq!(text, "redundant_lines:1; turn_completed_lines:1");
        }
        Wert::Unbekannt => panic!("detail fehlt"),
    }
}

#[test]
fn usage_eines_neuen_threads_ist_der_kumulative_stand() {
    let (ereignisse, _) = map_strom("codex-run.jsonl", &CodexBasis::Null);
    let liste = nutzungen(&ereignisse);
    assert_eq!(liste.len(), 1, "genau ein usage je turn.completed");
    let nutzung = liste[0];
    // input_tokens enthaelt die gecachten Tokens: ungecacht = 50640 - 37376.
    assert_eq!(nutzung.input_tokens, Wert::Bekannt(13_264));
    assert_eq!(nutzung.cache_read_tokens, Wert::Bekannt(37_376));
    assert_eq!(nutzung.cache_write_tokens, Wert::Bekannt(0));
    assert_eq!(nutzung.output_tokens, Wert::Bekannt(68));
    assert_eq!(nutzung.reasoning_tokens, Wert::Bekannt(0));
    assert_eq!(nutzung.cost_micro_usd, Wert::Unbekannt);
    assert_eq!(nutzung.models, vec!["unknown".to_owned()]);
    assert_eq!(nutzung.provider, "openai");
    assert_eq!(
        nutzung.provider_request_id,
        Wert::Bekannt("codex:01a1ca53-39c9-7810-b242-f6d77e96b851:50640:68".to_owned())
    );
    assert_eq!(
        nutzung.raw,
        json!({
            "input_tokens": 50640,
            "cached_input_tokens": 37376,
            "cache_write_input_tokens": 0,
            "output_tokens": 68,
            "reasoning_output_tokens": 0
        })
    );
}

#[test]
fn resume_rechnet_gegen_den_stand_des_vorlaufs_in_deltas_um() {
    let (lauf, _) = map_strom("codex-run.jsonl", &CodexBasis::Null);
    let stand = nutzungen(&lauf)[0].raw.clone();
    let (resume, _) = map_strom("codex-resume.jsonl", &CodexBasis::Stand(stand));
    let liste = nutzungen(&resume);
    assert_eq!(liste.len(), 1);
    // Resume-Strom: kumulativ 81519 input, 62592 cached, 78 output.
    assert_eq!(
        liste[0].input_tokens,
        Wert::Bekannt((81_519 - 62_592) - 13_264)
    );
    assert_eq!(liste[0].cache_read_tokens, Wert::Bekannt(62_592 - 37_376));
    assert_eq!(liste[0].output_tokens, Wert::Bekannt(10));
    assert_eq!(liste[0].reasoning_tokens, Wert::Bekannt(0));

    // Summe der Deltas ueber beide Laeufe = kumulativer Endstand.
    let (lauf_liste, resume_liste) = (nutzungen(&lauf), liste);
    let summe = |feld: fn(&Nutzung) -> &Wert<u64>| -> u64 {
        lauf_liste
            .iter()
            .chain(resume_liste.iter())
            .map(|nutzung| match feld(nutzung) {
                Wert::Bekannt(zahl) => *zahl,
                Wert::Unbekannt => panic!("unbekanntes Delta"),
            })
            .sum()
    };
    assert_eq!(summe(|n| &n.input_tokens), 81_519 - 62_592);
    assert_eq!(summe(|n| &n.cache_read_tokens), 62_592);
    assert_eq!(summe(|n| &n.output_tokens), 78);
}

#[test]
fn resume_ohne_bekannten_stand_meldet_unknown_statt_zu_raten() {
    let (ereignisse, _) = map_strom("codex-resume.jsonl", &CodexBasis::Unbekannt);
    let nutzung = nutzungen(&ereignisse)[0];
    assert_eq!(nutzung.input_tokens, Wert::Unbekannt);
    assert_eq!(nutzung.cache_read_tokens, Wert::Unbekannt);
    assert_eq!(nutzung.output_tokens, Wert::Unbekannt);
    assert_eq!(nutzung.raw["output_tokens"], json!(78));
}

#[test]
fn zaehler_der_zurueckspringt_ergibt_unknown() {
    let (ereignisse, _) = map_strom(
        "codex-run.jsonl",
        &CodexBasis::Stand(json!({
            "input_tokens": 60000,
            "cached_input_tokens": 1000,
            "cache_write_input_tokens": 0,
            "output_tokens": 10,
            "reasoning_output_tokens": 0
        })),
    );
    let nutzung = nutzungen(&ereignisse)[0];
    // 50640 < 60000 und 37376 > 1000: ungecachter Anteil sinkt (13264 < 59000).
    assert_eq!(nutzung.input_tokens, Wert::Unbekannt);
    assert_eq!(nutzung.cache_read_tokens, Wert::Bekannt(36_376));
    assert_eq!(nutzung.output_tokens, Wert::Bekannt(58));
}

#[test]
fn ungemappte_zeilen_werden_unknown_und_nie_verworfen() {
    let mut mapper = mapper(&CodexBasis::Null);
    let faelle = [
        (
            r#"{"type":"item.completed","item":{"id":"item_1","type":"reasoning","text":"..."}}"#,
            "item.completed:reasoning",
        ),
        (
            r#"{"type":"item.started","item":{"id":"i","type":"web_search"}}"#,
            "item.started:web_search",
        ),
        (
            r#"{"type":"item.updated","item":{"id":"i","type":"todo_list"}}"#,
            "item.updated:todo_list",
        ),
        (r#"{"type":"error","message":"Reconnecting 1/5"}"#, "error"),
        (
            r#"{"type":"turn.failed","error":{"message":"kaputt"}}"#,
            "turn.failed",
        ),
        (r#"{"type":"neu.und.unbekannt"}"#, "type:neu.und.unbekannt"),
        (r#"{"kein":"typ"}"#, "type:fehlt"),
        ("[1,2]", "non_object"),
        ("kein json", "non_json"),
        (
            r#"{"type":"item.started","item":{"type":"command_execution","command":"ls"}}"#,
            "item.started:command_execution/ohne_id",
        ),
        (
            r#"{"type":"item.completed","item":{"id":"a","type":"agent_message"}}"#,
            "item.completed:agent_message/ohne_text",
        ),
    ];
    for (zeile, grund) in faelle {
        let ausgabe = mapper.zeile(zeile);
        assert_eq!(ausgabe.len(), 1, "{zeile}");
        match &ausgabe[0] {
            Payload::Unknown(unbekannt) => {
                assert_eq!(unbekannt.backend, "codex");
                assert_eq!(unbekannt.reason, grund);
                assert_eq!(unbekannt.raw_line, zeile);
            }
            anderes => panic!("unknown erwartet fuer {zeile}: {anderes:?}"),
        }
        assert!(ist_gueltig(&ausgabe[0]));
    }
}

#[test]
fn zweites_thread_started_ist_unknown() {
    let mut mapper = mapper(&CodexBasis::Null);
    let zeile = r#"{"type":"thread.started","thread_id":"t1"}"#;
    assert!(matches!(mapper.zeile(zeile)[0], Payload::RunStarted(_)));
    match &mapper.zeile(zeile)[0] {
        Payload::Unknown(unbekannt) => assert_eq!(unbekannt.reason, "thread.started:doppelt"),
        anderes => panic!("unknown erwartet: {anderes:?}"),
    }
}

#[test]
fn angefordertes_modell_steht_in_run_started_und_usage() {
    let mut mapper = CodexMapper::neu(
        Wert::Bekannt("gpt-5.1-codex".to_owned()),
        Wert::Unbekannt,
        &CodexBasis::Null,
    );
    let ausgabe = mapper.zeile(r#"{"type":"thread.started","thread_id":"t1"}"#);
    let Payload::RunStarted(gestartet) = &ausgabe[0] else {
        panic!("run_started erwartet");
    };
    assert_eq!(gestartet.model, Wert::Bekannt("gpt-5.1-codex".to_owned()));
    assert_eq!(gestartet.cwd, Wert::Unbekannt);
    let ausgabe = mapper.zeile(
        r#"{"type":"turn.completed","usage":{"input_tokens":5,"cached_input_tokens":2,"cache_write_input_tokens":0,"output_tokens":1,"reasoning_output_tokens":0}}"#,
    );
    let Payload::Usage(nutzung) = &ausgabe[0] else {
        panic!("usage erwartet");
    };
    assert_eq!(nutzung.models, vec!["gpt-5.1-codex".to_owned()]);
    assert_eq!(nutzung.input_tokens, Wert::Bekannt(3));
}

#[test]
fn werkzeug_ergebnis_mit_fehlerstatus_ist_ein_fehler() {
    let mut mapper = mapper(&CodexBasis::Null);
    let ausgabe = mapper.zeile(
        r#"{"type":"item.completed","item":{"id":"item_3","type":"command_execution","command":"false","aggregated_output":"","exit_code":1,"status":"failed"}}"#,
    );
    let Payload::ToolResult(ergebnis) = &ausgabe[0] else {
        panic!("tool_result erwartet");
    };
    assert_eq!(ergebnis.is_error, Wert::Bekannt(true));
    assert_eq!(ergebnis.exit_code, Wert::Bekannt(1));
    assert!(ist_gueltig(&ausgabe[0]));
}

#[test]
fn abschluss_exit_null_ohne_turn_completed_ist_no_result() {
    let mut mapper = mapper(&CodexBasis::Null);
    mapper.zeile(r#"{"type":"thread.started","thread_id":"t1"}"#);
    let (beendet, _) = mapper.abschluss(&beendigung(0));
    assert_eq!(beendet.status, LaufEndStatus::Error);
    assert_eq!(beendet.detail, Wert::Bekannt("no_result".to_owned()));
}

#[test]
fn abschluss_turn_failed_ist_error_auch_bei_exit_null() {
    let mut mapper = mapper(&CodexBasis::Null);
    mapper.zeile(r#"{"type":"thread.started","thread_id":"t1"}"#);
    mapper.zeile(r#"{"type":"turn.failed","error":{"message":"usage limit"}}"#);
    let (beendet, _) = mapper.abschluss(&beendigung(0));
    assert_eq!(beendet.status, LaufEndStatus::Error);
    assert_eq!(
        beendet.detail,
        Wert::Bekannt("turn.failed:usage limit".to_owned())
    );
}

#[test]
fn abschluss_exit_ungleich_null_ist_error_mit_code() {
    let mut mapper = mapper(&CodexBasis::Null);
    mapper.zeile(r#"{"type":"error","message":"kein Netz"}"#);
    let (beendet, _) = mapper.abschluss(&beendigung(1));
    assert_eq!(beendet.status, LaufEndStatus::Error);
    assert_eq!(beendet.exit_code, Some(1));
    assert_eq!(
        beendet.detail,
        Wert::Bekannt("exit code 1; error:kein Netz".to_owned())
    );
}

#[test]
fn stderr_wird_gezaehlt_und_im_detail_ausgewiesen() {
    let mut mapper = mapper(&CodexBasis::Null);
    mapper.zeile(r#"{"type":"turn.completed","usage":{"input_tokens":1,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":1,"reasoning_output_tokens":0}}"#);
    mapper.stderr_zeile(10);
    mapper.stderr_zeile(5);
    assert_eq!((mapper.stderr_zeilen(), mapper.stderr_bytes()), (2, 15));
    let (beendet, _) = mapper.abschluss(&beendigung(0));
    assert_eq!(beendet.status, LaufEndStatus::Completed);
    assert_eq!(
        beendet.detail,
        Wert::Bekannt("turn_completed_lines:1; stderr_lines:2; stderr_bytes:15".to_owned())
    );
}

#[test]
fn abbruch_und_signal_bleiben_unveraendert() {
    let mut mapper = mapper(&CodexBasis::Null);
    let mut ergebnis = beendigung(0);
    ergebnis.grund = Grund::Abgebrochen;
    ergebnis.beendigung = None;
    let (beendet, _) = mapper.abschluss(&ergebnis);
    assert_eq!(beendet.status, LaufEndStatus::Killed);
    assert_eq!(beendet.signal.as_deref(), Some("SIGTERM"));

    let mut ergebnis = beendigung(0);
    ergebnis.beendigung = Some(Beendigung::Signal(9));
    let (beendet, _) = mapper.abschluss(&ergebnis);
    assert_eq!(beendet.status, LaufEndStatus::Crashed);
    assert_eq!(beendet.signal.as_deref(), Some("SIGKILL"));
}

#[cfg(target_os = "linux")]
fn turn_zeile(input: u64, output: u64) -> String {
    format!(
        r#"{{"type":"turn.completed","usage":{{"input_tokens":{input},"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":{output},"reasoning_output_tokens":0}}}}"#
    )
}

/// Bildet `thread.started` plus einen Zug ab und projiziert die Requests.
#[cfg(target_os = "linux")]
fn dedupe_schluessel(basis: &CodexBasis, input: u64, output: u64) -> (String, Wert<u64>) {
    use kalnor_ledger::projektion::{Quelle, projiziere_requests};
    let mut mapper = mapper(basis);
    let mut payloads = mapper.zeile(r#"{"type":"thread.started","thread_id":"t1"}"#);
    payloads.extend(mapper.zeile(&turn_zeile(input, output)));
    let ereignisse: Vec<kalnor_protokoll::Ereignis> = payloads
        .into_iter()
        .enumerate()
        .map(|(seq, payload)| kalnor_protokoll::Ereignis {
            schema_version: 0,
            run_id: PRUEF_RUN_ID.to_owned(),
            seq: seq as u64,
            ts: PRUEF_TS.to_owned(),
            actor_id: "t".to_owned(),
            payload,
            prev_hash: GENESIS_HASH.to_owned(),
        })
        .collect();
    let requests = projiziere_requests(&ereignisse, Quelle::Live);
    assert_eq!(requests.len(), 1);
    (
        requests[0].dedupe_key.clone(),
        requests[0].tokens_output.clone(),
    )
}

#[test]
#[cfg(target_os = "linux")]
fn zwei_resumes_mit_gleichen_deltas_haben_verschiedene_dedupe_schluessel() {
    let basis_a = CodexBasis::Stand(
        json!({"input_tokens":100,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":10,"reasoning_output_tokens":0}),
    );
    let basis_b = CodexBasis::Stand(
        json!({"input_tokens":200,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":20,"reasoning_output_tokens":0}),
    );
    // Je Delta +50 input, +5 output.
    let (a, delta_a) = dedupe_schluessel(&basis_a, 150, 15);
    let (b, delta_b) = dedupe_schluessel(&basis_b, 250, 25);
    assert_eq!(delta_a, Wert::Bekannt(5));
    assert_eq!(delta_a, delta_b);
    assert_ne!(a, b);
}

#[test]
#[cfg(target_os = "linux")]
fn zwei_resumes_mit_unknown_deltas_haben_verschiedene_dedupe_schluessel() {
    let (a, delta_a) = dedupe_schluessel(&CodexBasis::Unbekannt, 150, 15);
    let (b, delta_b) = dedupe_schluessel(&CodexBasis::Unbekannt, 250, 25);
    assert_eq!(delta_a, Wert::Unbekannt);
    assert_eq!(delta_b, Wert::Unbekannt);
    assert_ne!(a, b);
    // Derselbe Stand ergibt denselben Schluessel (Import und Live fallen zusammen).
    let (c, _) = dedupe_schluessel(&CodexBasis::Unbekannt, 150, 15);
    assert_eq!(a, c);
}

#[test]
fn file_change_wird_werkzeugaufruf_und_ergebnis() {
    let mut mapper = mapper(&CodexBasis::Null);
    let payloads: Vec<Payload> = zeilen("codex-file-change.jsonl")
        .iter()
        .flat_map(|zeile| mapper.zeile(zeile))
        .collect();
    assert!(payloads.iter().all(ist_gueltig));
    assert!(!payloads.iter().any(|p| matches!(p, Payload::Unknown(_))));
    let aufrufe: Vec<_> = payloads
        .iter()
        .filter_map(|p| match p {
            Payload::ToolCall(a) => Some(a),
            _ => None,
        })
        .collect();
    // item_1 (started) und item_2 (nur completed, Aufruf nachgezogen); kein Doppelaufruf.
    assert_eq!(aufrufe.len(), 2);
    assert!(aufrufe.iter().all(|a| a.name == "file_change"));
    assert_eq!(
        aufrufe[0].input,
        json!({"changes":[{"path":"/work/x/neu.txt","kind":"add"}]})
    );
    assert_eq!(aufrufe[1].input["changes"][1]["kind"], json!("delete"));
    let ergebnisse = payloads
        .iter()
        .filter(|p| matches!(p, Payload::ToolResult(_)))
        .count();
    assert_eq!(ergebnisse, 2);
}

#[test]
fn nutzungslimit_wird_rate_limit_rejected_und_lauf_rate_limited() {
    let mut mapper = mapper(&CodexBasis::Null);
    let payloads: Vec<Payload> = zeilen("codex-usage-limit.jsonl")
        .iter()
        .flat_map(|zeile| mapper.zeile(zeile))
        .collect();
    assert!(payloads.iter().all(ist_gueltig));
    let limits: Vec<_> = payloads
        .iter()
        .filter_map(|p| match p {
            Payload::RateLimit(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(limits.len(), 1);
    assert_eq!(
        limits[0].status,
        kalnor_protokoll::ereignis::RatenlimitStatus::Rejected
    );
    assert_eq!(limits[0].resets_at, Wert::Unbekannt);
    let (ende, _) = mapper.abschluss(&beendigung(1));
    assert_eq!(ende.status, LaufEndStatus::RateLimited);
    assert!(
        ende.detail
            .bekannt()
            .is_some_and(|d| d.starts_with("usage_limit:"))
    );
}

#[test]
fn broker_aufrufe_stehen_nicht_doppelt_im_ledger() {
    // Echte Zeilen eines Laufs mit --mcp gridcraft (Server kalnor, Werkzeug <server>__<tool>).
    let gestartet = r#"{"type":"item.started","item":{"id":"item_0","type":"mcp_tool_call","server":"kalnor","tool":"gridcraft__evaluate_formula","arguments":{"formula":"=1+1"},"result":null,"error":null,"status":"in_progress"}}"#;
    let fertig = r#"{"type":"item.completed","item":{"id":"item_0","type":"mcp_tool_call","server":"kalnor","tool":"gridcraft__evaluate_formula","arguments":{"formula":"=1+1"},"result":{"content":[{"type":"text","text":"{\"result\": 2.0}"}],"structured_content":null},"error":null,"status":"completed"}}"#;
    let mut m = mapper(&CodexBasis::Null);
    assert!(m.zeile(gestartet).is_empty());
    assert!(m.zeile(fertig).is_empty());
    assert_eq!(m.redundante_zeilen(), 2);
    // Ein anderer MCP-Server (nicht der Broker) bleibt Aufruf und Ergebnis, auch ohne `started`.
    let fremd = r#"{"type":"item.completed","item":{"id":"item_1","type":"mcp_tool_call","server":"foo","tool":"bar","arguments":{"a":1},"result":null,"error":{"message":"kaputt"},"status":"failed"}}"#;
    let c = m.zeile(fremd);
    assert_eq!(c.len(), 2);
    let (Payload::ToolCall(aufruf), Payload::ToolResult(r)) = (&c[0], &c[1]) else {
        panic!("{c:?}")
    };
    assert_eq!(aufruf.name, "mcp__foo__bar");
    assert_eq!(
        (r.output.as_str(), r.is_error.clone()),
        ("kaputt", Wert::Bekannt(true))
    );
    assert!(ist_gueltig(&c[0]) && ist_gueltig(&c[1]));
}

#[test]
fn run_started_nennt_die_gateway_auswahl() {
    let g = kalnor_runner::GatewayEintrag {
        programm: PathBuf::from("/usr/bin/kalnor"),
        socket: PathBuf::from("/run/x/broker.sock"),
        mcp: vec!["gridcraft".to_owned()],
        mcp_write: vec![],
        allow_risk: false,
        skills: None,
    };
    let mut m = mapper(&CodexBasis::Null).mit_gateway(Some(g));
    let p = m.zeile(r#"{"type":"thread.started","thread_id":"t1"}"#);
    let Payload::RunStarted(s) = &p[0] else {
        panic!("{p:?}")
    };
    assert_eq!(s.mcp, Some(vec!["gridcraft".to_owned()]));
    assert_eq!(s.skills, Some(json!("none")));
    assert_eq!(s.allow_risk, Some(false));
}

#[test]
fn nutzungslimit_ergibt_failure_quota_window_mit_reset_aus_fensterbeobachtung() {
    use kalnor_protokoll::ereignis::FehlerKlasse;
    let mut m = mapper(&CodexBasis::Null);
    m.zeile(r#"{"type":"account.rate_limits.updated","timestamp":"2026-11-12T10:00:00Z","rate_limits":{"primary":{"used_percent":100,"window_minutes":300,"resets_at":1794480000},"secondary":{"used_percent":20,"resets_at":1795000000}}}"#);
    m.zeile(r#"{"type":"error","message":"You've hit your usage limit."}"#);
    let (ende, _) = m.abschluss(&beendigung(1));
    assert_eq!(ende.status, LaufEndStatus::RateLimited);
    let failure = ende.failure.expect("failure");
    assert_eq!(failure.class, FehlerKlasse::QuotaWindow);
    assert_eq!(failure.provider, "codex");
    assert_eq!(failure.resets_at, Wert::Bekannt(1_794_480_000));
}

#[test]
fn nutzungslimit_ohne_fensterbeobachtung_hat_unbekannten_reset() {
    use kalnor_protokoll::ereignis::FehlerKlasse;
    let mut m = mapper(&CodexBasis::Null);
    for zeile in zeilen("codex-usage-limit.jsonl") {
        m.zeile(&zeile);
    }
    let (ende, _) = m.abschluss(&beendigung(1));
    let failure = ende.failure.expect("failure");
    assert_eq!(failure.class, FehlerKlasse::QuotaWindow);
    assert_eq!(failure.resets_at, Wert::Unbekannt);
}

#[test]
fn turn_failed_ohne_limit_ist_other_und_erfolg_hat_keine_failure() {
    use kalnor_protokoll::ereignis::FehlerKlasse;
    let mut m = mapper(&CodexBasis::Null);
    m.zeile(r#"{"type":"turn.failed","error":{"message":"boom"}}"#);
    let (ende, _) = m.abschluss(&beendigung(1));
    assert_eq!(ende.status, LaufEndStatus::Error);
    assert_eq!(ende.failure.expect("failure").class, FehlerKlasse::Other);
    let mut m = mapper(&CodexBasis::Null);
    for zeile in zeilen("codex-run.jsonl") {
        m.zeile(&zeile);
    }
    let (ende, _) = m.abschluss(&beendigung(0));
    assert_eq!(ende.status, LaufEndStatus::Completed);
    assert!(ende.failure.is_none());
}
