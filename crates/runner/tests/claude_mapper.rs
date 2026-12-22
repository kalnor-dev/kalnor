//! Mapper-Tests gegen die aufgezeichneten Teststroeme.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use kalnor_protokoll::Payload;
use kalnor_protokoll::ereignis::{LaufEndStatus, Nutzung};
use kalnor_protokoll::kanonisch::GENESIS_HASH;
use kalnor_protokoll::vertrag::pruefe_vertrag;
use kalnor_protokoll::wert::Wert;
use kalnor_runner::{Abschlussergebnis, Beendigung, ClaudeMapper, Grund};
use serde_json::{Value, json};

const PRUEF_RUN_ID: &str = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PRUEF_TS: &str = "1970-01-01T00:00:00.000Z";

fn testdaten() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdaten/claude")
}

fn zeilen(pfad: &Path) -> Vec<String> {
    let text = fs::read_to_string(pfad).unwrap_or_else(|fehler| {
        panic!("{} nicht lesbar: {fehler}", pfad.display());
    });
    text.lines().map(str::to_owned).collect()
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

/// Eine bekannte `stream_event`-Teilzeile, die der Mapper als redundant zaehlt.
fn ist_redundant(zeile: &str) -> bool {
    let Ok(wert) = serde_json::from_str::<Value>(zeile) else {
        return false;
    };
    if wert.get("type").and_then(Value::as_str) != Some("stream_event") {
        return false;
    }
    matches!(
        wert.get("event")
            .and_then(|event| event.get("type"))
            .and_then(Value::as_str),
        Some(
            "message_start"
                | "content_block_start"
                | "content_block_delta"
                | "content_block_stop"
                | "message_delta"
                | "message_stop"
        )
    )
}

/// Eine verarbeitete `result`-Zeile mit eigenem Zaehler.
fn ist_result(zeile: &str) -> bool {
    serde_json::from_str::<Value>(zeile)
        .ok()
        .and_then(|wert| wert.get("type").and_then(Value::as_str).map(str::to_owned))
        .is_some_and(|typ| typ == "result")
}

/// Eine Zeile, die der Mapper als bekannt-redundant verarbeitet und die damit
/// kein Ereignis erzeugt (system/status, system/thinking_tokens, assistant mit
/// ausschliesslich thinking-Bloecken sowie stream_event-Teilzeilen).
fn ist_bekannt_redundant(zeile: &str) -> bool {
    if ist_redundant(zeile) {
        return true;
    }
    let Ok(wert) = serde_json::from_str::<Value>(zeile) else {
        return false;
    };
    match wert.get("type").and_then(Value::as_str) {
        Some("system") => matches!(
            wert.get("subtype").and_then(Value::as_str),
            Some("status" | "thinking_tokens")
        ),
        Some("assistant") => {
            let Some(content) = wert
                .get("message")
                .and_then(|nachricht| nachricht.get("content"))
                .and_then(Value::as_array)
            else {
                return false;
            };
            !content.is_empty()
                && content
                    .iter()
                    .all(|block| block.get("type").and_then(Value::as_str) == Some("thinking"))
        }
        _ => false,
    }
}

fn map_strom(name: &str) -> (Vec<Payload>, u64, u64) {
    let zeilen = zeilen(&testdaten().join(name));
    let erwartet = zeilen.iter().filter(|zeile| ist_redundant(zeile)).count();
    let erwartete_results = zeilen.iter().filter(|zeile| ist_result(zeile)).count();
    let mut mapper = ClaudeMapper::neu();
    let mut ereignisse = Vec::new();
    for zeile in &zeilen {
        let ausgabe = mapper.zeile(zeile);
        if !ist_bekannt_redundant(zeile) && !ist_result(zeile) {
            assert!(!ausgabe.is_empty(), "Zeile verliert sich: {zeile}");
        }
        ereignisse.extend(ausgabe);
    }
    assert_eq!(
        mapper.redundante_zeilen(),
        erwartet as u64,
        "Anzahl redundanter Teilzeilen in {name}"
    );
    assert_eq!(
        mapper.result_zeilen(),
        erwartete_results as u64,
        "Anzahl verarbeiteter result-Zeilen in {name}"
    );
    (ereignisse, erwartet as u64, erwartete_results as u64)
}

fn nutzungen(ereignisse: &[Payload]) -> Vec<Nutzung> {
    ereignisse
        .iter()
        .filter_map(|ereignis| match ereignis {
            Payload::Usage(nutzung) => Some(nutzung.clone()),
            _ => None,
        })
        .collect()
}

fn result_usage(name: &str) -> Value {
    for zeile in zeilen(&testdaten().join(name)) {
        let Ok(wert) = serde_json::from_str::<Value>(&zeile) else {
            continue;
        };
        if wert.get("type").and_then(Value::as_str) == Some("result") {
            return wert.get("usage").cloned().unwrap_or(Value::Null);
        }
    }
    panic!("{name}: kein result mit usage");
}

fn bekannte_summe<'a>(werte: impl Iterator<Item = &'a Wert<u64>>) -> u64 {
    werte
        .map(|wert| match wert {
            Wert::Bekannt(zahl) => *zahl,
            Wert::Unbekannt => 0,
        })
        .sum()
}

#[test]
fn claude_partial_nutzt_message_delta_als_endwert() {
    let (ereignisse, redundante, result_zeilen) = map_strom("claude-partial.jsonl");
    assert_eq!(redundante, 6);
    assert_eq!(result_zeilen, 1);

    for ereignis in &ereignisse {
        assert!(
            ist_gueltig(ereignis),
            "Ereignis verletzt den Vertrag: {ereignis:?}"
        );
    }

    let nutzungen = nutzungen(&ereignisse);
    assert_eq!(nutzungen.len(), 1, "genau ein usage je message.id");
    let nutzung = &nutzungen[0];
    assert_eq!(
        nutzung.provider_request_id,
        Wert::Bekannt("msg_011CguoQq1odCZ1X9NqLRspM".to_owned())
    );
    assert_eq!(nutzung.models, vec!["claude-haiku-5-5".to_owned()]);
    assert_eq!(nutzung.input_tokens, Wert::Bekannt(2));
    assert_eq!(nutzung.output_tokens, Wert::Bekannt(5));
    assert_eq!(nutzung.cache_read_tokens, Wert::Bekannt(649));
    assert_eq!(nutzung.cache_write_tokens, Wert::Bekannt(3012));
    assert_eq!(nutzung.reasoning_tokens, Wert::Bekannt(0));
    assert_eq!(nutzung.raw["output_tokens"], json!(5));
    assert_eq!(
        nutzung.raw["output_tokens_details"]["thinking_tokens"],
        json!(0)
    );

    let erwartet = result_usage("claude-partial.jsonl");
    let output_summe = bekannte_summe(nutzungen.iter().map(|nutzung| &nutzung.output_tokens));
    assert_eq!(output_summe, erwartet["output_tokens"].as_u64().unwrap());
    let input_summe = bekannte_summe(nutzungen.iter().map(|nutzung| &nutzung.input_tokens));
    assert_eq!(input_summe, erwartet["input_tokens"].as_u64().unwrap());
    let cache_read_summe =
        bekannte_summe(nutzungen.iter().map(|nutzung| &nutzung.cache_read_tokens));
    assert_eq!(
        cache_read_summe,
        erwartet["cache_read_input_tokens"].as_u64().unwrap()
    );
    let cache_write_summe =
        bekannte_summe(nutzungen.iter().map(|nutzung| &nutzung.cache_write_tokens));
    assert_eq!(
        cache_write_summe,
        erwartet["cache_creation_input_tokens"].as_u64().unwrap()
    );
    let reasoning_summe: u64 = nutzungen
        .iter()
        .map(|nutzung| match nutzung.reasoning_tokens {
            Wert::Bekannt(zahl) => zahl,
            Wert::Unbekannt => 0,
        })
        .sum();
    assert_eq!(
        reasoning_summe,
        erwartet["output_tokens_details"]["thinking_tokens"]
            .as_u64()
            .unwrap()
    );
}

#[test]
fn alte_stroeme_melden_output_und_reasoning_unknown() {
    let faelle = [
        ("claude-run.jsonl", 2),
        ("claude-resume.jsonl", 1),
        ("claude-ratelimit.jsonl", 1),
    ];
    for (name, erwartete_verbraeuche) in faelle {
        let (ereignisse, redundante, result_zeilen) = map_strom(name);
        assert_eq!(redundante, 0, "{name} hat keine Partial-Zeilen");
        assert_eq!(result_zeilen, 1, "{name} hat genau eine result-Zeile");

        for ereignis in &ereignisse {
            assert!(
                ist_gueltig(ereignis),
                "Ereignis verletzt den Vertrag: {ereignis:?}"
            );
        }

        let nutzungen = nutzungen(&ereignisse);
        assert_eq!(
            nutzungen.len(),
            erwartete_verbraeuche,
            "{name}: Anzahl physischer Anfragen"
        );

        let mut je_id: BTreeMap<String, usize> = BTreeMap::new();
        for nutzung in &nutzungen {
            let id = match &nutzung.provider_request_id {
                Wert::Bekannt(wert) => wert.clone(),
                Wert::Unbekannt => "unknown".to_owned(),
            };
            *je_id.entry(id).or_insert(0) += 1;
        }
        for (id, anzahl) in &je_id {
            assert_eq!(*anzahl, 1, "message.id {id} hat {anzahl} usage-Ereignisse");
        }

        for nutzung in &nutzungen {
            assert_eq!(nutzung.reasoning_tokens, Wert::Unbekannt);
            if nutzung.models == vec!["<synthetic>".to_owned()] {
                assert_eq!(nutzung.output_tokens, Wert::Bekannt(0));
            } else {
                assert_eq!(nutzung.output_tokens, Wert::Unbekannt);
            }
        }
    }
}

fn beendet_ergebnis() -> Abschlussergebnis {
    Abschlussergebnis {
        beendigung: Some(Beendigung::ExitCode(0)),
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

fn abschluss_nach(mapper: &mut ClaudeMapper) -> (LaufEndStatus, Option<Wert<u64>>, Vec<Payload>) {
    let (beendet, offene) = mapper.abschluss(&beendet_ergebnis());
    (beendet.status, beendet.reported_cost_micro_usd, offene)
}

#[test]
fn message_start_dann_eof_ergibt_fallback_usage() {
    let mut mapper = ClaudeMapper::neu();
    let start = json!({
        "type": "stream_event",
        "event": {
            "type": "message_start",
            "message": {
                "id": "msg_1",
                "model": "claude-haiku-5-5",
                "usage": {"input_tokens": 7, "cache_read_input_tokens": 3}
            }
        },
        "api_message_id": "msg_1"
    });
    let payloads = mapper.zeile(&start.to_string());
    assert!(payloads.is_empty(), "message_start erzeugt kein Ereignis");

    let (_status, _kosten, offene) = abschluss_nach(&mut mapper);
    assert_eq!(offene.len(), 1, "offene Nachricht wird finalisiert");
    let Payload::Usage(nutzung) = &offene[0] else {
        panic!("erwartet usage, bekam {:?}", offene[0]);
    };
    assert_eq!(nutzung.input_tokens, Wert::Bekannt(7));
    assert_eq!(nutzung.cache_read_tokens, Wert::Bekannt(3));
    assert_eq!(nutzung.output_tokens, Wert::Unbekannt);
    assert_eq!(nutzung.reasoning_tokens, Wert::Unbekannt);
}

#[test]
fn defektes_message_start_wird_unknown() {
    let mut mapper = ClaudeMapper::neu();
    let start = json!({"type": "stream_event", "event": {"type": "message_start"}});
    let payloads = mapper.zeile(&start.to_string());
    assert_eq!(payloads.len(), 1);
    assert!(matches!(
        &payloads[0],
        Payload::Unknown(unknown) if unknown.reason == "stream_event:message_start/keine_nachricht"
    ));
}

#[test]
fn defektes_message_delta_wird_unknown() {
    let mut mapper = ClaudeMapper::neu();
    let delta = json!({
        "type": "stream_event",
        "event": {"type": "message_delta", "usage": {"output_tokens": 1}}
    });
    let payloads = mapper.zeile(&delta.to_string());
    assert_eq!(payloads.len(), 1);
    assert!(matches!(
        &payloads[0],
        Payload::Unknown(unknown) if unknown.reason == "stream_event:message_delta/keine_id"
    ));
}

#[test]
fn result_wird_verarbeitet_nicht_unknown() {
    let (ereignisse, _, result_zeilen) = map_strom("claude-partial.jsonl");
    assert_eq!(result_zeilen, 1);
    assert!(
        ereignisse
            .iter()
            .all(|payload| !matches!(payload, Payload::Unknown(unknown) if unknown.reason == "type:result")),
        "result darf kein unknown erzeugen"
    );
}

#[test]
fn kosten_grenzfaelle_werden_unknown() {
    for (kosten, erwartet) in [
        (json!(0.009256), Some(Wert::Bekannt(9256_u64))),
        (json!(-0.5), Some(Wert::Unbekannt)),
        (json!(1e308), Some(Wert::Unbekannt)),
        (Value::Null, Some(Wert::Unbekannt)),
    ] {
        let mut mapper = ClaudeMapper::neu();
        let zeile = json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "total_cost_usd": kosten
        });
        mapper.zeile(&zeile.to_string());
        let (_status, gemeldet, _offene) = abschluss_nach(&mut mapper);
        assert_eq!(gemeldet, erwartet);
    }
}

#[test]
fn stderr_wird_gezaehlt_und_erzeugt_keine_ereignisse() {
    let mut mapper = ClaudeMapper::neu();
    mapper.stderr_zeile(5);
    mapper.stderr_zeile(3);
    assert_eq!(mapper.stderr_zeilen(), 2);
    assert_eq!(mapper.stderr_bytes(), 8);
    let (status, _kosten, offene) = abschluss_nach(&mut mapper);
    assert!(offene.is_empty());
    assert_eq!(status, LaufEndStatus::Error);
}

#[test]
fn werkzeug_runde_erzeugt_tool_call_und_tool_result() {
    let (ereignisse, _, _) = map_strom("claude-run.jsonl");

    let tool_call = ereignisse.iter().find_map(|payload| match payload {
        Payload::ToolCall(aufruf) => Some(aufruf),
        _ => None,
    });
    let tool_call = tool_call.expect("tool_call fehlt");
    assert_eq!(tool_call.call_id, "toolu_012dcWYauXmrJu1sCDCMGTKv");
    assert_eq!(tool_call.name, "Bash");
    assert_eq!(tool_call.input["command"], json!("echo ping"));
    assert_eq!(tool_call.input["description"], json!("Run echo ping"));

    let tool_result = ereignisse.iter().find_map(|payload| match payload {
        Payload::ToolResult(ergebnis) => Some(ergebnis),
        _ => None,
    });
    let tool_result = tool_result.expect("tool_result fehlt");
    assert_eq!(tool_result.call_id, "toolu_012dcWYauXmrJu1sCDCMGTKv");
    assert_eq!(tool_result.output, "ping");
    assert_eq!(tool_result.is_error, Wert::Bekannt(false));
    assert_eq!(tool_result.exit_code, Wert::Unbekannt);
}

#[test]
fn synthetisch_zwei_nachrichten_werden_korrekt_zugeordnet() {
    let mut mapper = ClaudeMapper::neu();
    let mut ereignisse = Vec::new();
    for zeile in zeilen(&testdaten().join("claude-synthetisch-zwei-nachrichten.jsonl")) {
        ereignisse.extend(mapper.zeile(&zeile));
    }

    // Die synthetische Markierungszeile wird als unknown gezaehlt.
    assert_eq!(
        ereignisse
            .iter()
            .filter(|payload| matches!(payload, Payload::Unknown(unknown) if unknown.reason == "non_json"))
            .count(),
        1,
        "genau eine synthetische Markierungszeile wird unknown"
    );

    let nutzungen = nutzungen(&ereignisse);
    assert_eq!(nutzungen.len(), 2, "zwei Nachrichten ergeben zwei usage");
    let ids: Vec<String> = nutzungen
        .iter()
        .map(|nutzung| match &nutzung.provider_request_id {
            Wert::Bekannt(id) => id.clone(),
            Wert::Unbekannt => "unknown".to_owned(),
        })
        .collect();
    assert_eq!(
        ids,
        vec!["msg_synth_2".to_owned(), "msg_synth_1".to_owned()],
        "verschraenkte Deltas werden ueber api_message_id korrekt zugeordnet"
    );

    assert_eq!(nutzungen[0].input_tokens, Wert::Bekannt(20));
    assert_eq!(nutzungen[0].output_tokens, Wert::Bekannt(2));
    assert_eq!(nutzungen[0].reasoning_tokens, Wert::Bekannt(1));
    assert_eq!(nutzungen[1].input_tokens, Wert::Bekannt(10));
    assert_eq!(nutzungen[1].output_tokens, Wert::Bekannt(5));
    assert_eq!(nutzungen[1].reasoning_tokens, Wert::Bekannt(0));
}

#[test]
fn system_status_und_thinking_tokens_sind_bekannt_redundant() {
    let mut mapper = ClaudeMapper::neu();
    let init =
        json!({"type": "system", "subtype": "init", "session_id": "s", "model": "m", "cwd": "/"});
    let status = json!({"type": "system", "subtype": "status", "status": "requesting"});
    let thinking = json!({"type": "system", "subtype": "thinking_tokens", "amount": 7});

    let mut ereignisse = Vec::new();
    ereignisse.extend(mapper.zeile(&init.to_string()));
    ereignisse.extend(mapper.zeile(&status.to_string()));
    ereignisse.extend(mapper.zeile(&thinking.to_string()));

    assert_eq!(ereignisse.len(), 1, "nur run_started ist ein Ereignis");
    assert!(matches!(&ereignisse[0], Payload::RunStarted(_)));
    assert_eq!(mapper.system_status_zeilen(), 1);
    assert_eq!(mapper.system_thinking_tokens_zeilen(), 1);

    let (beendet, offene) = mapper.abschluss(&beendet_ergebnis());
    assert!(offene.is_empty());
    let detail = match &beendet.detail {
        Wert::Bekannt(text) => text.clone(),
        _ => panic!("detail fehlt"),
    };
    assert!(detail.contains("system_status_lines:1"), "{detail}");
    assert!(
        detail.contains("system_thinking_tokens_lines:1"),
        "{detail}"
    );
}

#[test]
fn unbekannte_system_subtypen_bleiben_unknown() {
    let mut mapper = ClaudeMapper::neu();
    let hook = json!({"type": "system", "subtype": "hook_started", "hook_name": "x"});
    let payloads = mapper.zeile(&hook.to_string());
    assert_eq!(payloads.len(), 1);
    assert!(matches!(
        &payloads[0],
        Payload::Unknown(unknown) if unknown.reason == "system:hook_started"
    ));
}

#[test]
fn assistant_thinking_block_ist_bekannt_redundant() {
    let mut mapper = ClaudeMapper::neu();
    let zeile = json!({
        "type": "assistant",
        "message": {
            "id": "msg_1",
            "model": "claude-haiku-5-5",
            "content": [{"type": "thinking", "thinking": "kurz"}]
        }
    });
    let payloads = mapper.zeile(&zeile.to_string());
    assert!(payloads.is_empty(), "thinking-Block erzeugt kein Ereignis");
    assert_eq!(mapper.assistant_thinking_bloecke(), 1);

    let (beendet, _offene) = mapper.abschluss(&beendet_ergebnis());
    let detail = match &beendet.detail {
        Wert::Bekannt(text) => text.clone(),
        _ => panic!("detail fehlt"),
    };
    assert!(detail.contains("assistant_thinking_blocks:1"), "{detail}");
}

#[test]
fn unified_windows_ergeben_je_fenster_ein_rate_limit() {
    let mut mapper = ClaudeMapper::neu();
    let zeile = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1794373200,"rateLimitType":"seven_day","unifiedWindows":{"five_hour":{"utilization":0.04,"resetsAt":1794352800,"status":"allowed"},"seven_day":{"utilization":0.76,"resetsAt":1794373200,"status":"allowed_warning"},"seven_day_opus":{"utilization":0.5,"resetsAt":1794373300,"status":"allowed"}}}}"#;
    let fenster: Vec<(String, u64)> = mapper
        .zeile(zeile)
        .into_iter()
        .filter_map(|payload| match payload {
            Payload::RateLimit(rate) => Some((
                rate.window.bekannt().cloned().unwrap_or_default(),
                rate.utilization.bekannt().copied().unwrap_or(0),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(fenster.len(), 3);
    assert!(fenster.contains(&("five_hour".to_owned(), 40)));
    assert!(fenster.contains(&("seven_day_opus".to_owned(), 500)));
}

#[test]
fn broker_aufrufe_stehen_nicht_doppelt_im_ledger() {
    let aufruf = |id: &str, name: &str| {
        json!({"type": "assistant", "message": {"id": "m1", "model": "x", "role": "assistant",
            "content": [{"type": "tool_use", "id": id, "name": name,
                         "input": {"formula": "=1"}}]}})
        .to_string()
    };
    let ergebnis = |id: &str| {
        json!({"type": "user", "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": id, "content": "x"}]}})
        .to_string()
    };
    let mut m = ClaudeMapper::neu();
    // Broker-Aufruf und sein Ergebnis: keine eigenen Ereignisse (schreibt der Broker).
    assert!(
        m.zeile(&aufruf("toolu_1", "mcp__kalnor__gridcraft__x"))
            .is_empty()
    );
    assert!(
        m.zeile(&aufruf("toolu_2", "mcp__kalnor__load_skill"))
            .is_empty()
    );
    assert!(m.zeile(&ergebnis("toolu_1")).is_empty());
    assert!(m.zeile(&ergebnis("toolu_2")).is_empty());
    assert_eq!(m.redundante_zeilen(), 2);
    // Eigene Werkzeuge von claude bleiben unveraendert.
    let p = m.zeile(&aufruf("toolu_3", "Read"));
    let Payload::ToolCall(a) = &p[0] else {
        panic!("{p:?}")
    };
    assert_eq!(a.name, "Read");
    let p = m.zeile(&ergebnis("toolu_3"));
    assert!(matches!(p[0], Payload::ToolResult(_)));
}

#[test]
fn tool_progress_ist_redundant_und_nicht_unknown() {
    let mut m = ClaudeMapper::neu();
    let p = m.zeile(
        r#"{"type":"tool_progress","tool_use_id":"toolu_1-heartbeat-0","tool_name":"mcp__kalnor__x__y","elapsed_time_seconds":3}"#,
    );
    assert!(p.is_empty());
    assert_eq!(m.redundante_zeilen(), 1);
}

#[test]
fn fenster_erschoepft_ergibt_failure_quota_window_mit_reset() {
    use kalnor_protokoll::ereignis::FehlerKlasse;
    let mut mapper = ClaudeMapper::neu();
    for zeile in zeilen(&testdaten().join("claude-ratelimit.jsonl")) {
        mapper.zeile(&zeile);
    }
    let (beendet, _) = mapper.abschluss(&beendet_ergebnis());
    assert_eq!(beendet.status, LaufEndStatus::RateLimited);
    let failure = beendet.failure.expect("failure bei rate_limited");
    assert_eq!(failure.class, FehlerKlasse::QuotaWindow);
    assert_eq!(failure.provider, "claude");
    assert_eq!(failure.resets_at, Wert::Bekannt(1_794_099_000));
    assert_eq!(failure.http_status, Wert::Unbekannt);
}

#[test]
fn erfolg_und_fehler_ohne_zuordnung_failure() {
    use kalnor_protokoll::ereignis::FehlerKlasse;
    // Erfolg: keine failure.
    let mut mapper = ClaudeMapper::neu();
    for zeile in zeilen(&testdaten().join("claude-run.jsonl")) {
        mapper.zeile(&zeile);
    }
    let (beendet, _) = mapper.abschluss(&beendet_ergebnis());
    assert_eq!(beendet.status, LaufEndStatus::Completed);
    assert!(beendet.failure.is_none());
    // Fehler ohne Strom: other.
    let (beendet, _) = ClaudeMapper::neu().abschluss(&beendet_ergebnis());
    assert_eq!(beendet.status, LaufEndStatus::Error);
    assert_eq!(beendet.failure.expect("failure").class, FehlerKlasse::Other);
}
