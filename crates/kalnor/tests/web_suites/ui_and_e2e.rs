//! Integration test suite slice: `ui_and_e2e`.

use super::*;

#[test]
fn codex_kinder_im_laufdetail_und_in_der_liste_stammen_aus_belegten_ereignissen() {
    use kalnor_protocol::ereignis::{Unbekannt, WerkzeugErgebnis};
    use serde_json::json;

    let (_ort, daten, cwd, home) = neues_umfeld();
    let run = RunId::parse("run_00000000000000000000000000000098").unwrap();
    let ledger = ledger_direkt(&daten);
    ledger.anlegen(&run).unwrap();
    lauf_in_zustand(&ledger, &run, "running");
    run_started_anhaengen(&ledger, &run, "codex", None, None, &cwd);
    let schreibe = |payload| {
        ledger
            .anhaengen(
                &run,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-11-08T10:00:02.000Z".into(),
                    actor_id: "eigener-lease-owner".into(),
                    payload,
                },
            )
            .unwrap();
    };
    let collab = |tool, status, empfaenger: Value, staende: Value| {
        json!({
            "type":"collab_tool_call", "tool":tool, "status":status,
            "sender_thread_id":"vater", "receiver_thread_ids":empfaenger, "agents_states":staende,
            "prompt":null
        })
    };
    let alt = |mut item: Value| {
        item["id"] = json!("historisch");
        Payload::Unknown(Unbekannt {
            backend: "codex".into(),
            reason: "item.completed:collab_tool_call".into(),
            raw_line: json!({"type":"item.completed", "item":item}).to_string(),
        })
    };
    // Nur ein altes item.completed; die Ursprungszeile bleibt im Ledger.
    schreibe(alt(collab(
        "spawn_agent",
        "completed",
        json!(["eins"]),
        json!({"eins":{"status":"running"}}),
    )));
    let wartet = collab(
        "wait",
        "in_progress",
        json!(["eins"]),
        json!({"zwei":{"status":"pending_init"}}),
    );
    schreibe(Payload::ToolCall(WerkzeugAufruf {
        call_id: "ordinaer".into(),
        name: "wait".into(),
        input: wartet,
    }));
    let ergebnis = |id: &str, daten: Value| {
        Payload::ToolResult(WerkzeugErgebnis {
            call_id: id.into(),
            output: daten.to_string(),
            is_error: Wert::Bekannt(false),
            exit_code: Wert::Unbekannt,
            images: vec![],
        })
    };
    schreibe(ergebnis(
        "ordinaer",
        collab(
            "wait",
            "completed",
            json!(["eins", "drei"]),
            json!({"eins":{"status":"completed"},"drei":{"status":"not_found"}}),
        ),
    ));
    // Gleiches Ausgabe-JSON eines Shellbefehls ist keine Kollaboration.
    schreibe(Payload::ToolCall(WerkzeugAufruf {
        call_id: "shell".into(),
        name: "command_execution".into(),
        input: json!({"command":"beispiel"}),
    }));
    schreibe(ergebnis(
        "shell",
        collab("spawn_agent", "completed", json!(["fremd"]), json!({})),
    ));
    schreibe(alt(json!({"type":"collab_tool_call","tool":"spawn_agent"})));
    let roh = ledger.ereignisse(&run).unwrap();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let stand = || {
        let liste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
        liste
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["run_id"] == run.as_str())
            .unwrap()["activity"]
            .clone()
    };
    assert_eq!(stand()["subagents_total"], 2);
    assert_eq!(stand()["subagents_active"], 1);
    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{run}")));
    let ev = detail["events"].as_array().unwrap();
    assert_eq!(ev.len(), roh.len());
    for (sicht, original) in ev.iter().zip(&roh) {
        assert_eq!(sicht["seq"], original.seq);
        assert_eq!(sicht["ts"], original.ts);
        assert_eq!(sicht["actor_id"], original.actor_id);
    }
    assert_eq!(ev[1]["type"], "tool_result");
    assert_eq!(
        ev[1]["codex_agents"],
        json!([{"id":"eins","status":"running"}])
    );
    assert_eq!(
        ev[2]["codex_agents"],
        json!([{"id":"zwei","status":"pending_init"}])
    );
    assert_eq!(
        ev[3]["codex_agents"],
        json!([{"id":"eins","status":"completed"}])
    );
    assert!(ev[5].get("codex_collaboration").is_none());
    assert_eq!(ev[6]["type"], "unknown");
    assert_eq!(detail["chain_check"]["ok"], true);
    assert_eq!(ledger.ereignisse(&run).unwrap(), roh);
    ledger.pruefe_lauf(&run).unwrap();

    let zustand = ledger.zustand(&run).unwrap();
    ledger
        .uebergang(
            &run,
            "succeeded",
            zustand.revision,
            zustand.epoche,
            "web-test",
        )
        .unwrap();
    assert_eq!(stand()["subagents_total"], 2);
    assert_eq!(stand()["subagents_active"], 0);
    server.stoppen();
}

#[test]
fn lauf_eintrag_liefert_aktivitaet_fuer_aufgaben_und_schwarm() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let run_id = RunId::parse("run_00000000000000000000000000000097").expect("RunId");
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).expect("anlegen");
    lauf_in_zustand(&speicher, &run_id, "running");
    run_started_anhaengen(
        &speicher,
        &run_id,
        "claude",
        None,
        Some("claude-sonnet-4-6"),
        &cwd,
    );
    task_submitted_anhaengen(&speicher, &run_id, "Schwarm und Aufgaben pruefen", None);

    let tool_calls = [
        (
            "c1",
            "TodoWrite",
            serde_json::json!({
                "todos": [
                    { "content": "Bestand lesen", "status": "completed" },
                    { "content": "UI bauen", "activeForm": "Baue UI-Komponenten", "status": "in_progress" },
                    { "content": "Tests fahren", "status": "pending" }
                ]
            }),
        ),
        (
            "c2",
            "swarm",
            serde_json::json!({
                "action": "add",
                "name": "worker",
                "n": 2,
                "model": "sonnet",
                "brief": "Analysiere Module"
            }),
        ),
        (
            "c3",
            "send_message",
            serde_json::json!({
                "Recipient": "worker-1",
                "Message": "Bitte API-Endpunkt pruefen"
            }),
        ),
        (
            "c4",
            "swarm",
            serde_json::json!({
                "action": "kill",
                "name": "worker-2"
            }),
        ),
    ];
    for (idx, (cid, name, input)) in tool_calls.into_iter().enumerate() {
        speicher
            .anhaengen(
                &run_id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: format!("2026-11-08T10:00:{:02}.000Z", 2 + idx),
                    actor_id: "coordinator".to_owned(),
                    payload: Payload::ToolCall(WerkzeugAufruf {
                        call_id: cid.to_owned(),
                        name: name.to_owned(),
                        input,
                    }),
                },
            )
            .expect("tool_call");
    }
    drop(speicher);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    let eintrag = liste
        .as_array()
        .expect("Liste")
        .iter()
        .find(|e| e["run_id"] == run_id.as_str())
        .expect("Lauf");
    let act = &eintrag["activity"];
    assert_eq!(act["tasks_done"], serde_json::json!(1));
    assert_eq!(act["tasks_total"], serde_json::json!(3));
    assert_eq!(act["active_task"], serde_json::json!("Baue UI-Komponenten"));
    assert_eq!(act["subagents_total"], serde_json::json!(2));
    assert_eq!(act["subagents_active"], serde_json::json!(1));
    assert_eq!(act["swarm_messages"], serde_json::json!(3));
    assert_eq!(
        act["working_label"],
        serde_json::json!("Baue UI-Komponenten")
    );
    server.stoppen();
}

#[test]
fn schwarm_kommunikation_und_working_task_icons_vollstaendig() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");

    for marker in [
        "id=\"i-working\"",
        "id=\"i-task\"",
        "id=\"i-swarm\"",
        "id=\"i-send-msg\"",
        "id=\"d-arbeit-leiste\"",
        "id=\"d-suche-leiste\"",
        "id=\"tab-swarm\"",
        "id=\"panel-swarm\"",
        "id=\"d-akt-nachrichten-box\"",
        "<template id=\"t-sw-roster\">",
        "<template id=\"t-sw-nachricht\">",
    ] {
        assert!(html.contains(marker), "index.html ohne {marker}");
    }
    for marker in [
        ".ico-spin",
        ".lauf-akt-chip",
        ".d-arbeit-leiste",
        ".panel-swarm",
        ".sw-eintrag",
    ] {
        assert!(css.contains(marker), "app.css ohne {marker}");
    }

    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        return;
    }

    let slice_start = js.find("function erstePlanZeile(").expect("erstePlanZeile");
    let slice_end = js
        .find("function leereAktivitaet(")
        .expect("leereAktivitaet");
    let helper_js = &js[slice_start..slice_end];

    let script = format!(
        "const assert = require('assert');\n\
         function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n\
         function unbekannt(v) {{ return v === undefined || v === null || v === 'unknown'; }}\n\
         function kuerzen(s, n) {{ return String(s || '').slice(0, n); }}\n\
         function werkzeugZiel() {{ return ''; }}\n\
         {helper_js}\n\
         const events = [\n\
           {{ seq: 1, ts: '2026-12-07T10:00:00Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c1', name: 'swarm', input: {{ action: 'title', title: 'UI-Upgrade' }} }} }},\n\
           {{ seq: 2, ts: '2026-12-07T10:00:01Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c2', name: 'swarm', input: {{ action: 'add', name: 'researcher', model: 'flash', workspace: 'inherit', brief: 'Untersuche Apps' }} }} }},\n\
           {{ seq: 3, ts: '2026-12-07T10:00:02Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c3', name: 'invoke_subagent', input: {{ Role: 'Code Builder', TypeName: 'self', Prompt: 'Implementiere UI' }} }} }},\n\
           {{ seq: 4, ts: '2026-12-07T10:00:05Z', type: 'tool_result', payload: {{ call_id: 'c3', is_error: false, output: '{{\"conversation_id\":\"sub-1\",\"status\":\"ok\"}}' }} }},\n\
           {{ seq: 5, ts: '2026-12-07T10:00:06Z', actor_id: 'researcher', type: 'tool_call', payload: {{ call_id: 'c4', name: 'send_message', input: {{ Recipient: 'sub-1', Message: 'Nutze Token --signal' }} }} }},\n\
           {{ seq: 6, ts: '2026-12-07T10:00:07Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c5', name: 'TaskCreate', input: {{ subject: 'Icons bauen', activeForm: 'Baue Icons', status: 'in_progress' }} }} }},\n\
           {{ seq: 7, ts: '2026-12-07T10:00:08Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c6', name: 'TaskCreate', input: {{ subject: 'Tests pruefen', status: 'pending' }} }} }},\n\
           {{ seq: 8, ts: '2026-12-07T10:00:09Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c7', name: 'TaskUpdate', input: {{ taskId: '1', status: 'completed' }} }} }},\n\
           {{ seq: 9, ts: '2026-12-07T10:00:10Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c8', name: 'TaskUpdate', input: {{ taskId: '2', status: 'in_progress' }} }} }},\n\
           {{ seq: 10, ts: '2026-12-07T10:00:11Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c9', name: 'spawn_agent', input: {{ name: 'reviewer', agent_type: 'pro', message: 'Pruefe Diff' }} }} }},\n\
           {{ seq: 11, ts: '2026-12-07T10:00:12Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c10', name: 'send_input', input: {{ id: 'reviewer', message: 'Achte auf CSP' }} }} }},\n\
           {{ seq: 12, ts: '2026-12-07T10:00:13Z', actor_id: 'coordinator', type: 'tool_call', payload: {{ call_id: 'c11', name: 'swarm', input: {{ action: 'kill', name: 'researcher' }} }} }}\n\
         ];\n\
         const a = extrahierenAktivitaet(events, true);\n\
         assert.strictEqual(a.schwarmTitel, 'UI-Upgrade');\n\
         assert.strictEqual(a.schritte.length, 2);\n\
         assert.strictEqual(a.schritteErledigt, 1);\n\
         assert.strictEqual(a.aktiverSchritt, 'Tests pruefen');\n\
         assert.strictEqual(a.workingLabel, 'Tests pruefen');\n\
         assert.strictEqual(a.hatSchwarm, true);\n\
         const msg = a.nachrichten.find((n) => n.callId === 'c4');\n\
         assert(msg, 'send_message fehlt');\n\
         assert.strictEqual(msg.von, 'researcher');\n\
         assert.strictEqual(msg.an, 'Code Builder');\n\
         assert(a.nachrichten.some((n) => n.von === 'Code Builder' && n.an === 'Koordinator' && n.art === 'ergebnis'));\n\
         assert(a.nachrichten.some((n) => n.von === 'Koordinator' && n.an === 'reviewer' && n.art === 'nachricht'));\n\
         const researcher = a.teilnehmer.find((t) => t.name === 'researcher');\n\
         assert(researcher && researcher.status === 'fertig' && researcher.gesendet >= 1);\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn layout_terminal_filter_und_docks_vollstaendig() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");

    // 1. Ergebnisse einspaltig und Verlauf-Grids mit minmax(0, 1fr)
    let erg_zeile = css
        .split(".erg-zeile {")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .expect(".erg-zeile");
    assert!(erg_zeile.contains("grid-template-columns: minmax(0, 1fr);"));
    assert!(!erg_zeile.contains("minmax(0, 1fr) auto"));
    let zeitleiste = css
        .split(".zeitleiste {")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .expect(".zeitleiste");
    assert!(zeitleiste.contains("grid-template-columns: minmax(0, 1fr);"));

    // 2. Terminal-Reiter im Start-/Wissen-Modus und Filter-Klarheit
    assert!(js.contains("terminalStart:"));
    assert!(js.contains("hash === \"#/terminal\""));
    assert!(js.contains("zaehler.fehler += 1;"));
    assert!(!js.contains("zaehler.error"));
    assert!(js.contains("alleChip.dataset.b = \"\";"));

    // 3. Dock-Markup und CSS-Variable
    for id in [
        "z-unten",
        "griff-unten",
        "bereiche-unten",
        "dock-terminal-slot",
        "t-dock-ort",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "{id} fehlt in index.html"
        );
    }
    assert!(html.contains("data-bereich=\"terminal\""));
    assert!(css.contains("--hoehe-unten: 240px;"));
    assert!(css.contains("var(--hoehe-unten)"));

    // 4. Reine Dock-Layout-Logik in Node pruefen
    let logik = js
        .split("/* ---------- P1c: Fenstergerüst ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Fenstergerüst: DOM ---------- */")
                .next()
        })
        .expect("Logik des Fenstergeruests");
    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n/* {logik}\n\
         const assert = require('assert');\n\
         const std = layoutStandard(1600);\n\
         assert.strictEqual(std.docks.terminal.zone, 'arbeit');\n\
         assert.strictEqual(std.docks.aktivitaet.zone, 'details');\n\
         assert.strictEqual(std.untenHoehe, 240);\n\
         const alt = JSON.stringify({{ version: 1, desktop: {{ breiten: {{ liste: 360 }}, docks: {{ terminal: {{ zone: 'details', pos: 2 }}, kontext: {{ zone: 'unten', pos: 0 }}, laeufe: {{ zone: 'unten', pos: 0 }} }}, untenHoehe: 310 }} }});\n\
         const gelesen = layoutLesen(alt, 'desktop', 1600);\n\
         assert.strictEqual(gelesen.docks.terminal.zone, 'details');\n\
         assert.strictEqual(gelesen.docks.kontext.zone, 'unten');\n\
         assert.strictEqual(gelesen.untenHoehe, 310);\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Dock-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn befehlsliste_und_slash_vervollstaendigung() {
    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");

    for id in [
        "c-pop-befehl",
        "c-befehl-knopf",
        "folge-pop-befehl",
        "folge-befehl-knopf",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "{id} fehlt in index.html"
        );
    }

    let logik = js
        .split("/* ---------- Befehle & Vervollständigung: Logik ---------- */")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Befehle & Vervollständigung: Ende ---------- */")
                .next()
        })
        .expect("Befehle-Logik");
    let slash_parser = &js[js
        .find("const LOKALE_SLASH_BEFEHLE =")
        .expect("LOKALE_SLASH_BEFEHLE")
        ..js.find("async function sendeFolge(").expect("sendeFolge")];
    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n\
         {logik}\n\
         {slash_parser}\n\
         const assert = require('assert');\n\
         assert.deepStrictEqual(slashSuche('/', 1), {{ start: 0, ende: 1, query: '' }});\n\
         assert.deepStrictEqual(slashSuche('  /pl', 5), {{ start: 2, ende: 5, query: 'pl' }});\n\
         assert.strictEqual(slashSuche('siehe src/app.js', 16), null);\n\
         assert.strictEqual(slashSuche('/plan etwas', 11), null);\n\
         const codexListe = slashListeFiltern('', 'codex', [{{ name: 'crew-debug', description: 'Debug-Loop' }}]);\n\
         assert(codexListe.some((x) => x.befehl === '/diff'));\n\
         assert(codexListe.some((x) => x.befehl === '/terminal'));\n\
         assert(codexListe.some((x) => x.befehl === '/plan'));\n\
         assert(codexListe.some((x) => x.befehl === '/crew-debug'));\n\
         assert(!codexListe.some((x) => x.befehl === '/grill-me'));\n\
         const agyTreffer = slashListeFiltern('gr', 'agy', []);\n\
         assert.strictEqual(agyTreffer[0].befehl, '/grill-me');\n\
         assert.deepStrictEqual(slashErsetzen('/pl', 0, 3, '/plan', true), {{ text: '/plan ', cursor: 6 }});\n\
         assert.strictEqual(parseLokalerSlashBefehl('/terminal').aktion, 'terminal');\n\
         assert.strictEqual(parseLokalerSlashBefehl('/wissen').aktion, 'wissen');\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Befehlsliste-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn ui_modernisierung_pakete_vollstaendig() {
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");

    // Paket 1: Composer Focus-Glow statt hartem Outline, ruhige Queue-Zeilen, kompakte Zugriffslabels
    let (_, nach_focus) = css
        .split_once(".composer-box:has(.composer-feld:focus) {")
        .expect("composer focus");
    let (focus_block, _) = nach_focus.split_once('}').expect("ende focus");
    assert!(focus_block.contains("box-shadow:"));
    assert!(!focus_block.contains("outline: 2px"));

    assert!(js.contains("if (liste.length > 1)"));
    assert!(js.contains("function zugriffKompakt("));

    let z_fn = &js[js.find("const ZUGRIFF_TEXTE").expect("ZUGRIFF_TEXTE")
        ..js.find("function leereFehler()").expect("leereFehler")];
    let script = format!(
        "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n{z_fn}\n\
         const assert = require('assert');\n\
         const b = {{ access: {{ labels: {{ full: 'Ausführen (Codex führt über Befehle aus)' }} }} }};\n\
         assert.strictEqual(zugriffKompakt('full', b), 'Ausführen');\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-ZugriffKompakt fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Paket 2 & 3: Borderless ghost buttons, einzeilige Reiter, einzeiliger Bereichskopf
    let (_, nach_ghost) = css
        .split_once(".knopf.ghost:not(.icon) {")
        .expect("ghost button");
    let (ghost_block, _) = nach_ghost.split_once('}').expect("ende ghost");
    assert!(ghost_block.contains("border-color: transparent;"));

    let (_, nach_reiter) = css
        .split_once(".arbeit-kopf .reiter {")
        .expect("arbeit reiter");
    let (reiter_block, _) = nach_reiter.split_once('}').expect("ende reiter");
    assert!(reiter_block.contains("flex-wrap: nowrap;"));
}

#[test]
fn sitzung_verlaengert_gleitend_und_anmeldekarte_parst_token() {
    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");

    for id in [
        "abgemeldet-form",
        "abgemeldet-token",
        "abgemeldet-kopieren",
        "abgemeldet-neu-laden",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "{id} fehlt in index.html"
        );
    }

    let fn_start = js
        .find("function loginTokenAusEingabe(")
        .expect("loginTokenAusEingabe");
    let fn_ende = fn_start + js[fn_start..].find("\n}\n").expect("ende") + 3;
    let fn_src = &js[fn_start..fn_ende];
    let script = format!(
        "{fn_src}\n\
         const assert = require('assert');\n\
         const tok = '0123456789abcdef0123456789abcdef';\n\
         assert.strictEqual(loginTokenAusEingabe('http://kalnor.localhost:8741/login?token=' + tok), tok);\n\
         assert.strictEqual(loginTokenAusEingabe('  ' + tok + '  '), tok);\n\
         assert.strictEqual(loginTokenAusEingabe('token=' + tok + '&foo=1'), tok);\n\
         assert.strictEqual(loginTokenAusEingabe('https://example.com/nope'), null);\n\
         assert.strictEqual(loginTokenAusEingabe('ungueltig'), null);\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "Node-Token-Parser fehlgeschlagen: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // End-to-end: fast-abgelaufene Sitzung (< 7 Tage Rest) wird bei Request gleitend auf 14 Tage verlaengert
    let (_verz, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let port = server.port;
    let cookie = anmelden(&server);
    server.stoppen();

    let sessions_pfad = daten.join("web").join("sessions.json");
    let mut eintraege: Vec<Value> =
        serde_json::from_str(&fs::read_to_string(&sessions_pfad).expect("sessions.json lesen"))
            .expect("sessions.json parsen");
    let jetzt = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("zeit")
        .as_secs();
    eintraege[0]["expires_at"] = serde_json::json!(jetzt + 3 * 24 * 60 * 60);
    fs::write(
        &sessions_pfad,
        serde_json::to_string(&eintraege).expect("json"),
    )
    .expect("sessions.json schreiben");

    let mut server = server_starten_impl(&daten, &home, &[], port);
    let antwort = agent()
        .get(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .call()
        .expect("api/runs");
    assert_eq!(antwort.status().as_u16(), 200);
    let set_cookie = antwort
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie bei gleitender Verlaengerung");
    assert!(
        set_cookie.contains("Max-Age=1209600"),
        "Erwartetes Max-Age=1209600: {set_cookie}"
    );
    server.stoppen();

    // Cap-Test: max_expires_at in 5 Tagen begrenzt Verlaengerung und verhindert wiederholtes Set-Cookie
    let mut eintraege: Vec<Value> =
        serde_json::from_str(&fs::read_to_string(&sessions_pfad).expect("sessions.json lesen"))
            .expect("sessions.json parsen");
    let jetzt = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("zeit")
        .as_secs();
    eintraege[0]["expires_at"] = serde_json::json!(jetzt + 2 * 24 * 60 * 60);
    eintraege[0]["max_expires_at"] = serde_json::json!(jetzt + 5 * 24 * 60 * 60);
    fs::write(
        &sessions_pfad,
        serde_json::to_string(&eintraege).expect("json"),
    )
    .expect("sessions.json schreiben");

    let mut server = server_starten_impl(&daten, &home, &[], port);
    let antwort = agent()
        .get(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .call()
        .expect("api/runs cap");
    assert_eq!(antwort.status().as_u16(), 200);
    let set_cookie = antwort
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie bei Cap-Verlaengerung");
    let max_age: u64 = set_cookie
        .split(';')
        .find_map(|t| t.trim().strip_prefix("Max-Age="))
        .and_then(|v| v.parse().ok())
        .expect("Max-Age-Zahl");
    assert!(
        max_age > 4 * 24 * 60 * 60 && max_age <= 5 * 24 * 60 * 60,
        "Max-Age ausserhalb Cap-Bereich: {max_age}"
    );
    let zweiter = agent()
        .get(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .call()
        .expect("api/runs ohne zweites Set-Cookie");
    assert_eq!(zweiter.status().as_u16(), 200);
    assert!(
        zweiter.headers().get("set-cookie").is_none(),
        "Am Cap darf kein zweites Set-Cookie kommen"
    );
    server.stoppen();

    // Absolutes Limit ueberschritten -> 401
    let mut eintraege: Vec<Value> =
        serde_json::from_str(&fs::read_to_string(&sessions_pfad).expect("sessions.json lesen"))
            .expect("sessions.json parsen");
    let jetzt = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("zeit")
        .as_secs();
    eintraege[0]["expires_at"] = serde_json::json!(jetzt + 10 * 24 * 60 * 60);
    eintraege[0]["max_expires_at"] = serde_json::json!(jetzt - 1);
    fs::write(
        &sessions_pfad,
        serde_json::to_string(&eintraege).expect("json"),
    )
    .expect("sessions.json schreiben");

    let mut server = server_starten_impl(&daten, &home, &[], port);
    let abgelaufen = agent()
        .get(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .call()
        .expect("api/runs abgelaufen");
    assert_eq!(abgelaufen.status().as_u16(), 401);
    server.stoppen();
}

#[test]
fn einmal_token_laeuft_ab_und_wird_aufgeraeumt() {
    let (_verz, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let pfad = token_pfad(&daten);
    assert_eq!(modus(&pfad), 0o600);
    let eintrag: Value =
        serde_json::from_str(&fs::read_to_string(&pfad).expect("token lesen")).expect("token json");
    let jetzt = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("zeit")
        .as_secs();
    assert_eq!(eintrag["token"].as_str(), Some(server.token.as_str()));
    let exp = eintrag["expires_at"].as_u64().expect("expires_at");
    assert!(
        (jetzt + 60..=jetzt + 180).contains(&exp),
        "unerwartete Token-Ablaufzeit: {exp} vs {jetzt}"
    );

    // Abgelaufenes Token wird abgelehnt, geloescht und im Audit vermerkt
    fs::write(
        &pfad,
        serde_json::json!({"token": server.token, "expires_at": jetzt}).to_string(),
    )
    .expect("abgelaufenes token schreiben");
    let antwort = get(&server, &format!("/login?token={}", server.token));
    assert_eq!(antwort.status().as_u16(), 401);
    assert!(antwort.headers().get("set-cookie").is_none());
    assert!(!pfad.exists(), "abgelaufenes Token muss entfernt werden");
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("Token abgelaufen"), "Audit: {audit}");

    // Rohtext ohne JSON wird ebenfalls abgelehnt
    fs::write(&pfad, "rohtoken").expect("rohtoken schreiben");
    let roh_antwort = get(&server, "/login?token=rohtoken");
    assert_eq!(roh_antwort.status().as_u16(), 401);
    assert!(roh_antwort.headers().get("set-cookie").is_none());
    server.stoppen();
}

#[test]
fn partial_apply_web_dateien_hunks_undo_fehler_und_csrf_auth() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let multi_alt = (1..=20)
        .map(|i| format!("zeile-{i}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let mut multi_neu_zeilen: Vec<String> = (1..=20).map(|i| format!("zeile-{i}")).collect();
    multi_neu_zeilen[1] = "NEU-2".to_owned();
    multi_neu_zeilen[18] = "NEU-19".to_owned();
    let multi_neu = multi_neu_zeilen.join("\n") + "\n";

    fs::write(cwd.join("a.txt"), "alt-a\n").expect("a.txt");
    fs::write(cwd.join("multi.txt"), &multi_alt).expect("multi.txt");
    fs::write(cwd.join("bin.dat"), [0x00_u8, 0xff, 0xfe, 0x01]).expect("bin.dat");

    let run_id = RunId::parse("run_0000000000000000000000000000009a").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("a.txt"), "neu-a\n").expect("oben a.txt");
    fs::write(ak.oben().join("multi.txt"), &multi_neu).expect("oben multi.txt");
    fs::write(ak.oben().join("bin.dat"), [0x00_u8, 0xff, 0xaa, 0xbb]).expect("oben bin.dat");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let basis_pfad = format!("/api/runs/{}/changes", run_id.as_str());
    let apply_pfad = format!("{basis_pfad}/apply");

    // 1. GET /changes liefert hunk_count und GET /changes/diff liefert 0-basierte Hunk-Indizes.
    let liste = json_antwort(get_cookie(&server, &cookie, &basis_pfad));
    let multi_eintrag = liste["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|e| e["path"] == "multi.txt")
        .expect("multi.txt");
    assert_eq!(multi_eintrag["hunk_count"], 2);
    let stand = liste["state_hash"].as_str().expect("state_hash").to_owned();

    let diff = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("{basis_pfad}/diff?path=multi.txt"),
    ));
    assert_eq!(diff["hunks"].as_array().expect("hunks").len(), 2);
    assert_eq!(diff["hunks"][0]["index"], 0);
    assert_eq!(diff["hunks"][1]["index"], 1);

    // 2. Auth & CSRF-Schutz auf Partial-Apply-Route:
    // Ohne Cookie -> 401
    let ohne_cookie = agent()
        .post(&server.pfad_url(&apply_pfad))
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header(
            "Origin",
            &format!("http://kalnor.localhost:{}", server.port),
        )
        .header("X-Kalnor", "1")
        .header("Content-Type", "application/json")
        .send(&serde_json::json!({"state_hash": stand, "files": ["a.txt"]}).to_string())
        .expect("ohne cookie");
    assert_eq!(ohne_cookie.status().as_u16(), 401);

    // Ohne X-Kalnor-Header -> 403
    let ohne_csrf = agent()
        .post(&server.pfad_url(&apply_pfad))
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header(
            "Origin",
            &format!("http://kalnor.localhost:{}", server.port),
        )
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .send(&serde_json::json!({"state_hash": stand, "files": ["a.txt"]}).to_string())
        .expect("ohne csrf");
    assert_eq!(ohne_csrf.status().as_u16(), 403);

    // Fremder Origin -> 403
    let fremd_origin = agent()
        .post(&server.pfad_url(&apply_pfad))
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Origin", "http://evil.example")
        .header("X-Kalnor", "1")
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .send(&serde_json::json!({"state_hash": stand, "files": ["a.txt"]}).to_string())
        .expect("fremd origin");
    assert_eq!(fremd_origin.status().as_u16(), 403);

    // 3. Ungueltige Eingaben -> 400 (Path-Traversal, unbekannter Hunk-Index, Binaerdatei-Hunk, leer)
    for boese_body in [
        serde_json::json!({"state_hash": stand, "files": ["../etc/passwd"]}),
        serde_json::json!({"state_hash": stand, "files": []}),
        serde_json::json!({"state_hash": stand, "hunks": {"multi.txt": [99]}}),
        serde_json::json!({"state_hash": stand, "hunks": {"bin.dat": [0]}}),
        serde_json::json!({"state_hash": stand, "hunks": {"multi.txt": []}}),
    ] {
        let resp = post_json(&server, &cookie, &apply_pfad, boese_body.clone());
        assert_eq!(
            resp.status().as_u16(),
            400,
            "erwartet 400 fuer {boese_body}"
        );
    }
    assert_eq!(fs::read_to_string(cwd.join("a.txt")).unwrap(), "alt-a\n");

    // 4. Einzeldatei-Apply (a.txt) -> 200, partial: true, remaining: 2
    let resp_a = post_json(
        &server,
        &cookie,
        &apply_pfad,
        serde_json::json!({"state_hash": stand, "files": ["a.txt"]}),
    );
    assert_eq!(resp_a.status().as_u16(), 200);
    let bericht_a = json_antwort(resp_a);
    assert_eq!(bericht_a["changed"], 1);
    assert_eq!(bericht_a["partial"], true);
    assert_eq!(bericht_a["remaining"], 2);
    assert_eq!(fs::read_to_string(cwd.join("a.txt")).unwrap(), "neu-a\n");
    assert_eq!(
        fs::read_to_string(cwd.join("multi.txt")).unwrap(),
        multi_alt
    );

    // 5. Einzel-Hunk-Apply (multi.txt Hunk 0) mit aktualisiertem state_hash
    let liste2 = json_antwort(get_cookie(&server, &cookie, &basis_pfad));
    let stand2 = liste2["state_hash"].as_str().expect("stand2").to_owned();
    let resp_h0 = post_json(
        &server,
        &cookie,
        &apply_pfad,
        serde_json::json!({"state_hash": stand2, "hunks": {"multi.txt": [0]}}),
    );
    assert_eq!(resp_h0.status().as_u16(), 200);
    let bericht_h0 = json_antwort(resp_h0);
    assert_eq!(bericht_h0["partial"], true);
    assert_eq!(bericht_h0["undo_available"], true);
    let nach_h0 = fs::read_to_string(cwd.join("multi.txt")).unwrap();
    assert!(nach_h0.contains("NEU-2"));
    assert!(!nach_h0.contains("NEU-19"));

    // Rest-Diff fuer multi.txt hat nur noch 1 Hunk (Index 0).
    let diff_rest = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("{basis_pfad}/diff?path=multi.txt"),
    ));
    assert_eq!(diff_rest["hunks"].as_array().expect("hunks").len(), 1);
    assert_eq!(diff_rest["hunks"][0]["index"], 0);

    // 6. Undo ueber Web-API stellt multi.txt auf Vorzustand zurueck.
    let undo_resp = post_json(
        &server,
        &cookie,
        &format!("{basis_pfad}/apply/undo"),
        serde_json::json!({}),
    );
    assert_eq!(undo_resp.status().as_u16(), 200);
    assert_eq!(
        fs::read_to_string(cwd.join("multi.txt")).unwrap(),
        multi_alt
    );
    let diff_wieder = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("{basis_pfad}/diff?path=multi.txt"),
    ));
    assert_eq!(diff_wieder["hunks"].as_array().expect("hunks").len(), 2);

    // 7. Rest komplett uebernehmen (ohne files/hunks, abwaertskompatibel) -> partial: false.
    let liste3 = json_antwort(get_cookie(&server, &cookie, &basis_pfad));
    let stand3 = liste3["state_hash"].as_str().expect("stand3").to_owned();
    let resp_rest = post_json(
        &server,
        &cookie,
        &apply_pfad,
        serde_json::json!({"state_hash": stand3}),
    );
    assert_eq!(resp_rest.status().as_u16(), 200);
    let bericht_rest = json_antwort(resp_rest);
    assert_eq!(bericht_rest["partial"], false);
    assert_eq!(bericht_rest["remaining"], 0);
    assert_eq!(
        fs::read_to_string(cwd.join("multi.txt")).unwrap(),
        multi_neu
    );
    server.stoppen();
}

#[test]
fn theme_packages_http_preserve_data_and_guard_mutations() {
    let (_temp, data, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&data, &home, &[]);
    for path in [
        "/api/settings/themes",
        "/api/settings/themes/style.css",
        "/api/settings/themes/kalnor-lime-dark/export",
    ] {
        assert_eq!(get(&server, path).status().as_u16(), 401, "{path}");
    }
    let cookie = anmelden(&server);
    let catalog_path = "/api/settings/themes";
    let initial = json_antwort(get_cookie(&server, &cookie, catalog_path));
    assert_eq!(initial["themes"].as_array().unwrap().len(), 20);
    assert_eq!(initial["icons"].as_object().unwrap().len(), 65);
    assert!(!data.join("theme-packs.json").exists());

    let mut pack = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/settings/themes/kalnor-lime-dark/export",
    ));
    assert_eq!(pack["icons"].as_object().unwrap().len(), 65);
    pack["id"] = serde_json::json!("user-http-dark");
    pack["name"] = serde_json::json!("Eigene Farben <img onerror=alert(1)>");
    let import_path = "/api/settings/themes/import";
    let no_csrf = agent()
        .post(server.pfad_url(import_path).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .send(serde_json::to_string(&pack).unwrap().as_str());
    assert_eq!(no_csrf.expect("POST ohne CSRF").status().as_u16(), 403);
    assert!(!data.join("theme-packs.json").exists());
    assert_eq!(
        post_status(&server, &cookie, import_path, pack.clone()).0,
        200
    );
    let stored = fs::read(data.join("theme-packs.json")).unwrap();
    assert_eq!(
        post_status(&server, &cookie, import_path, pack.clone()).0,
        409
    );
    assert_eq!(fs::read(data.join("theme-packs.json")).unwrap(), stored);
    for (field, value) in [
        ("id", serde_json::json!("../../outside")),
        ("version", serde_json::json!(999)),
    ] {
        let mut bad = pack.clone();
        bad[field] = value;
        assert_eq!(post_status(&server, &cookie, import_path, bad).0, 400);
        assert_eq!(fs::read(data.join("theme-packs.json")).unwrap(), stored);
    }
    for color in ["url(https://attacker.invalid/)", "#000000"] {
        let mut bad = pack.clone();
        bad["id"] = serde_json::json!("user-bad");
        bad["colors"]["text"] = serde_json::json!(color);
        assert_eq!(post_status(&server, &cookie, import_path, bad).0, 400);
        assert_eq!(fs::read(data.join("theme-packs.json")).unwrap(), stored);
    }
    let mut bad_icon = pack.clone();
    bad_icon["id"] = serde_json::json!("user-svg");
    bad_icon["icons"]["i-search"] = serde_json::json!(["M0 0<script>alert(1)</script>"]);
    assert_eq!(post_status(&server, &cookie, import_path, bad_icon).0, 400);
    assert_eq!(fs::read(data.join("theme-packs.json")).unwrap(), stored);
    let prefs = serde_json::json!({"theme":"dark", "palette_light":"kalnor-lime-light", "palette_dark":"user-http-dark"});
    assert_eq!(
        post_status(&server, &cookie, "/api/settings/appearance", prefs).0,
        200
    );
    let css = koerper(get_cookie(
        &server,
        &cookie,
        "/api/settings/themes/style.css?light=kalnor-lime-light&dark=user-http-dark",
    ));
    assert!(css.contains("data-palette-dark=\"user-http-dark\""));
    assert!(!css.contains("attacker.invalid"));
    let remove = "/api/settings/themes/remove";
    let removal = |id: &str| {
        let current = json_antwort(get_cookie(&server, &cookie, catalog_path));
        let revision = current["themes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|pack| pack["id"] == id)
            .unwrap()["revision"]
            .clone();
        serde_json::json!({"id": id, "revision": revision})
    };
    assert_eq!(
        post_status(&server, &cookie, remove, removal("user-http-dark")).0,
        409
    );
    let mut wrong_slot = serde_json::json!({"theme":"light", "palette_light":"user-http-dark", "palette_dark":"kalnor-lime-dark"});
    assert_eq!(
        post_status(
            &server,
            &cookie,
            "/api/settings/appearance",
            wrong_slot.clone()
        )
        .0,
        400
    );
    wrong_slot["palette_light"] = serde_json::json!("kalnor-lime-light");
    assert_eq!(
        post_status(&server, &cookie, "/api/settings/appearance", wrong_slot).0,
        200
    );
    let exported = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/settings/themes/user-http-dark/export",
    ));
    assert_eq!(exported, pack);
    assert_eq!(
        post_status(&server, &cookie, remove, removal("user-http-dark")).0,
        200
    );
    assert_eq!(
        get_cookie(
            &server,
            &cookie,
            "/api/settings/themes/user-http-dark/export"
        )
        .status()
        .as_u16(),
        404
    );
    assert_eq!(
        post_status(&server, &cookie, remove, removal("kalnor-lime-dark")).0,
        409
    );
    assert_eq!(
        post_status(&server, &cookie, remove, removal("kalnor-ink-dark")).0,
        200
    );
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, catalog_path))["themes"]
            .as_array()
            .unwrap()
            .len(),
        19
    );
    assert_eq!(
        post_status(
            &server,
            &cookie,
            "/api/settings/themes/restore",
            serde_json::json!({})
        )
        .0,
        200
    );
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, catalog_path))["themes"]
            .as_array()
            .unwrap()
            .len(),
        20
    );
    server.stoppen();
}

#[test]
fn changes_apply_branch_http_sichert_konflikte_und_loeschungen() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::create_dir_all(&daten).expect("daten");
    let git_ok = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&cwd)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} fehlgeschlagen: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };

    git_ok(&["init", "-b", "main"]);
    git_ok(&["config", "user.name", "Test"]);
    git_ok(&["config", "user.email", "test@example.invalid"]);
    fs::write(cwd.join("konflikt.txt"), "basis\n").expect("konflikt basis");
    fs::create_dir_all(cwd.join("alt_dir")).expect("alt_dir");
    fs::write(cwd.join("alt_dir").join("weg.txt"), "alt\n").expect("weg.txt");
    git_ok(&["add", "."]);
    git_ok(&["commit", "-m", "init"]);

    let run_id = RunId::parse("run_abcdef1234567890abcdef1234567890").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);

    // Konflikt im echten Arbeitsordner erzeugen
    std::thread::sleep(Duration::from_millis(20));
    fs::write(cwd.join("konflikt.txt"), "lokal-geandert\n").expect("lokal");

    // In Arbeitskopie: Konfliktdatei aendern, neue Datei anlegen und alt_dir/weg.txt per opaque loeschen
    fs::write(ak.oben().join("konflikt.txt"), "ki-fassung\n").expect("ki");
    fs::write(ak.oben().join("neu.txt"), "neu-inhalt\n").expect("neu");
    let opaker_ordner = ak.oben().join("alt_dir");
    fs::create_dir_all(&opaker_ordner).expect("opaker ordner");
    opaque_markieren(&opaker_ordner);

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    // 1. Aktuellen state_hash ueber GET /api/runs/{id}/changes holen
    let liste = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes", run_id.as_str()),
    ));
    let stand = liste["state_hash"].as_str().expect("state_hash").to_owned();
    assert_eq!(liste["git"]["repo"], true);
    assert_eq!(
        eintrag_art(&liste, "alt_dir/weg.txt").as_deref(),
        Some("deleted")
    );

    // 2. Ungueltige ID -> 400; ungueltiger state_hash -> 400; veralteter state_hash -> 409
    assert_eq!(
        post_status(
            &server,
            &cookie,
            "/api/runs/ungueltig/changes/apply-branch",
            serde_json::json!({})
        )
        .0,
        400
    );
    assert_eq!(
        post_status(
            &server,
            &cookie,
            &format!("/api/runs/{}/changes/apply-branch", run_id.as_str()),
            serde_json::json!({ "state_hash": "kurz" })
        )
        .0,
        400
    );
    let (mismatch_status, mismatch_body) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes/apply-branch", run_id.as_str()),
        serde_json::json!({ "state_hash": "0".repeat(64) }),
    );
    assert_eq!(mismatch_status, 409);
    assert_eq!(mismatch_body["reason"], "state_hash");

    // 3. Erfolgreiche Branch-Sicherung ueber HTTP
    let (ok_status, ok_body) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{}/changes/apply-branch", run_id.as_str()),
        serde_json::json!({ "state_hash": stand }),
    );
    assert_eq!(ok_status, 200, "body={ok_body}");
    assert_eq!(ok_body["ok"], true);
    let branch = ok_body["branch"].as_str().expect("branch");
    assert_eq!(branch, "kalnor/apply-abcdef12");
    assert!(!ok_body["commit"].as_str().unwrap_or("").is_empty());

    // Echter Arbeitsordner blieb unberuehrt
    assert_eq!(git_ok(&["rev-parse", "--abbrev-ref", "HEAD"]), "main");
    assert_eq!(
        fs::read_to_string(cwd.join("konflikt.txt")).expect("lesen"),
        "lokal-geandert\n"
    );
    assert!(cwd.join("alt_dir").join("weg.txt").exists());

    // Branch enthaelt Aenderungen UND Loeschung (Art::Geloescht)
    assert_eq!(
        git_ok(&["show", &format!("{branch}:konflikt.txt")]),
        "ki-fassung"
    );
    assert_eq!(
        git_ok(&["show", &format!("{branch}:neu.txt")]),
        "neu-inhalt"
    );
    let geloescht_check = std::process::Command::new("git")
        .arg("-C")
        .arg(&cwd)
        .args(["cat-file", "-e", &format!("{branch}:alt_dir/weg.txt")])
        .output()
        .expect("cat-file");
    assert!(
        !geloescht_check.status.success(),
        "alt_dir/weg.txt muss im neuen Branch geloescht sein"
    );

    server.stoppen();
}

#[test]
fn paket_b_skills_mcp_und_strict_local_http_und_ui() {
    // 1. UI-Struktur, i18n-Paritaet und JS-Hilfsfunktionen pruefen
    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");
    let css = include_str!("../../src/web/css/views.css");
    let de: Value =
        serde_json::from_str(include_str!("../../src/web/i18n/de.json")).expect("de.json");
    let en: Value =
        serde_json::from_str(include_str!("../../src/web/i18n/en.json")).expect("en.json");
    let de_keys: std::collections::BTreeSet<&str> = de
        .as_object()
        .expect("de obj")
        .keys()
        .map(String::as_str)
        .collect();
    let en_keys: std::collections::BTreeSet<&str> = en
        .as_object()
        .expect("en obj")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        de_keys, en_keys,
        "de.json und en.json muessen dieselben Schluessel haben"
    );

    for id in [
        "konfig-skills",
        "c-local-only",
        "c-local-only-text",
        "d-local-lock",
        "neu-local-only-box",
        "neu-local-only",
        "dlg-local-lock",
        "ll-abbrechen",
        "ll-sperren",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "Element {id} fehlt in index.html"
        );
    }
    for cls in [
        ".privacy-badge.privacy-strict-local",
        ".cchip.cchip-local-only-aktiv",
        ".konfig-skill-editor",
        ".konfig-mcp-form",
        ".konfig-badge-warn",
    ] {
        assert!(css.contains(cls), "CSS-Regel {cls} fehlt in views.css");
    }
    assert!(
        !js.contains("innerHTML"),
        "app.js darf kein innerHTML verwenden (CSP/DOM-Regel)"
    );

    // JS-Parser fuer MCP-Env und Skills-Markdown direkt unter Node pruefen
    let extract_fn = |name: &str| -> &str {
        let sig = format!("function {name}(");
        let start = js.find(&sig).unwrap_or_else(|| panic!("{sig} fehlt"));
        let ende = start + js[start..].find("\n}\n").expect("fn ende") + 3;
        &js[start..ende]
    };
    let script = format!(
        "{}\n{}\n{}\n{}\n{}\n\
         const assert = require('assert');\n\
         assert.deepStrictEqual(parseMcpEnvEingabe('GITHUB_PERSONAL_ACCESS_TOKEN=GITHUB_TOKEN, API_KEY=${{MY_KEY}}, SOLO, PATH=env:PATH, EMPTY='), {{\n\
           GITHUB_PERSONAL_ACCESS_TOKEN: '${{GITHUB_TOKEN}}',\n\
           API_KEY: '${{MY_KEY}}',\n\
           SOLO: '${{SOLO}}',\n\
           PATH: '${{env:PATH}}',\n\
           EMPTY: ''\n\
         }});\n\
         assert.strictEqual(formatMcpEnvEingabe({{ A: '${{KEY_A}}', B: '${{env:HOME}}' }}), 'A=KEY_A, B=${{env:HOME}}');\n\
         assert.strictEqual(extrahiereAuthKey({{ Authorization: 'Bearer ${{REMOTE_TOK}}' }}), 'REMOTE_TOK');\n\
         assert.strictEqual(extrahiereAuthKey({{ Authorization: '${{RAW_KEY}}' }}), '${{RAW_KEY}}');\n\
         const md = skillFrontmatterBauen('Code Review', 'Prueft: Diffs', '# Schritte\\n1. Test');\n\
         const parsed = skillRohAufteilen(md);\n\
         assert.strictEqual(parsed.name, 'Code Review');\n\
         assert.strictEqual(parsed.description, 'Prueft: Diffs');\n\
         assert.strictEqual(parsed.body.trim(), '# Schritte\\n1. Test');\n\
         const multi = skillRohAufteilen('\\uFEFF---\\r\\nname: Multi\\r\\ndescription: |\\r\\n  Zeile eins\\r\\n  Zeile zwei\\r\\n---\\r\\n\\r\\n# Text');\n\
         assert.strictEqual(multi.name, 'Multi');\n\
         assert.strictEqual(multi.description, 'Zeile eins Zeile zwei');\n\
         assert.strictEqual(multi.body.trim(), '# Text');\n\
         assert.strictEqual(skillRohAufteilen('# Ohne Frontmatter'), null);\n",
        extract_fn("extrahiereAuthKey"),
        extract_fn("formatMcpEnvEingabe"),
        extract_fn("parseMcpEnvEingabe"),
        extract_fn("skillFrontmatterBauen"),
        extract_fn("skillRohAufteilen"),
    );
    let node_out = Command::new("node")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("node");
    assert!(
        node_out.status.success(),
        "Node-Pruefung fehlgeschlagen: {}",
        String::from_utf8_lossy(&node_out.stderr)
    );

    // 2. End-to-end HTTP-Pruefung gegen laufenden Kalnor-Webserver
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let local_run_id = RunId::parse("run_22222222222222222222222222222222").expect("RunId");
    {
        let speicher = ledger_direkt(&daten);
        speicher.anlegen(&local_run_id).expect("anlegen");
        speicher
            .anhaengen(
                &local_run_id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-11-08T10:00:00.000Z".to_owned(),
                    actor_id: "runner".to_owned(),
                    payload: Payload::RunStarted(LaufGestartet {
                        server: None,
                        server_kind: None,
                        mcp: None,
                        mcp_write: None,
                        allow_risk: None,
                        skills: None,
                        reasoning: None,
                        backend: "local".to_owned(),
                        session_id: Wert::Bekannt(
                            "sess_22222222222222222222222222222222".to_owned(),
                        ),
                        model: Wert::Bekannt("ollama/qwen".to_owned()),
                        cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                        workcopy_id: None,
                        effort: None,
                    }),
                },
            )
            .expect("run_started");
        lauf_in_zustand(&speicher, &local_run_id, "succeeded");
        std::fs::create_dir_all(daten.join("sessions")).expect("sessions");
        std::fs::write(
            daten.join("sessions/sess_22222222222222222222222222222222.json"),
            "{}",
        )
        .expect("session file");
    }
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    // Skills: Liste leer -> Anlegen -> Lesen -> 409 Duplikat -> Import -> Bad Request -> Loeschen
    let skills_0 = json_antwort(get_cookie(&server, &cookie, "/api/settings/skills"));
    assert_eq!(skills_0["skills"].as_array().map(Vec::len), Some(0));

    let (st, created) = post_status(
        &server,
        &cookie,
        "/api/settings/skills",
        serde_json::json!({
            "action": "upsert",
            "slug": "review-helper",
            "name": "Review Helper",
            "description": "Prueft Diffs: sauber",
            "body": "# Schritte\n\n1. Lesen\n",
            "overwrite": false
        }),
    );
    assert_eq!(st, 200, "body={created}");
    assert_eq!(created["slug"], "review-helper");

    let detail = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/settings/skills/review-helper",
    ));
    assert_eq!(detail["name"], "Review Helper");
    assert_eq!(detail["description"], "Prueft Diffs: sauber");
    assert_eq!(detail["editable"], true);

    let (st_dup, dup_body) = post_status(
        &server,
        &cookie,
        "/api/settings/skills",
        serde_json::json!({
            "action": "upsert",
            "slug": "review-helper",
            "name": "Review Helper",
            "description": "Neu",
            "body": "Neu",
            "overwrite": false
        }),
    );
    assert_eq!(st_dup, 409, "body={dup_body}");
    assert_eq!(dup_body["code"], "exists");
    assert_eq!(dup_body["slug"], "review-helper");

    let (st_imp, imp_body) = post_status(
        &server,
        &cookie,
        "/api/settings/skills",
        serde_json::json!({
            "action": "import",
            "content": "---\nname: Security Audit\ndescription: Prueft Trust-Boundaries\n---\n\n# Audit\n",
            "overwrite": false
        }),
    );
    assert_eq!(st_imp, 200, "body={imp_body}");
    assert_eq!(imp_body["slug"], "security-audit");

    // Ungueltiges Frontmatter -> 400; Traversal-Slug -> 400
    assert_eq!(
        post_status(
            &server,
            &cookie,
            "/api/settings/skills",
            serde_json::json!({ "action": "import", "content": "# ohne frontmatter\n" })
        )
        .0,
        400
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/api/settings/skills/..%2Fetc")
            .status()
            .as_u16(),
        400
    );

    // Loeschen
    let (st_del, _) = post_status(
        &server,
        &cookie,
        "/api/settings/skills",
        serde_json::json!({ "action": "delete", "slug": "security-audit" }),
    );
    assert_eq!(st_del, 200);
    let skills_after = json_antwort(get_cookie(&server, &cookie, "/api/settings/skills"));
    assert_eq!(skills_after["skills"].as_array().map(Vec::len), Some(1));

    // MCP: neutrale Vorlagen, HTTP/SSE-Transport, Secret-Status und Klartext-Ablehnung
    let mcps_0 = json_antwort(get_cookie(&server, &cookie, "/api/settings/mcps"));
    let tpls = mcps_0["templates"].as_array().expect("templates");
    assert!(tpls.iter().any(|t| t["transport"] == "http"));
    assert!(tpls.iter().any(|t| t["transport"] == "sse"));

    let (st_sse, sse_body) = post_status(
        &server,
        &cookie,
        "/api/settings/mcps",
        serde_json::json!({
            "action": "upsert",
            "name": "remote-demo",
            "transport": "sse",
            "url": "https://mcp.example.com/sse",
            "headers": { "Authorization": "Bearer ${DEMO_SSE_TOKEN}" },
            "env": { "EXTRA_KEY": "${DEMO_EXTRA_KEY}" },
            "note": "Demo SSE",
            "enabled": true
        }),
    );
    assert_eq!(st_sse, 200, "body={sse_body}");

    // Klartext-Token in Header wird abgelehnt
    assert_eq!(
        post_status(
            &server,
            &cookie,
            "/api/settings/mcps",
            serde_json::json!({
                "action": "upsert",
                "name": "bad-auth",
                "transport": "http",
                "url": "https://mcp.example.com/mcp",
                "headers": { "Authorization": "Bearer klartext-verboten" }
            })
        )
        .0,
        400
    );

    let mcps_1 = json_antwort(get_cookie(&server, &cookie, "/api/settings/mcps"));
    assert_eq!(mcps_1["servers"][0]["transport"], "sse");
    assert_eq!(mcps_1["servers"][0]["secret_keys"][0]["set"], false);

    assert_eq!(
        post_status(
            &server,
            &cookie,
            "/api/settings/secrets",
            serde_json::json!({ "file": "mcp", "name": "DEMO_EXTRA_KEY", "value": "geheim-1" })
        )
        .0,
        200
    );
    let mcps_2 = json_antwort(get_cookie(&server, &cookie, "/api/settings/mcps"));
    let extra_sk = mcps_2["servers"][0]["secret_keys"]
        .as_array()
        .expect("secret_keys")
        .iter()
        .find(|s| s["name"] == "DEMO_EXTRA_KEY")
        .expect("DEMO_EXTRA_KEY");
    assert_eq!(extra_sk["set"], true);

    // Strikt lokal beim Start: online-Backend + local_only: true -> 400
    let (st_lo, lo_body) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "prompt": "Darf nicht starten",
            "access": "none",
            "local_only": true
        }),
    );
    assert_eq!(st_lo, 400, "body={lo_body}");

    // Nachtraegliches Sperren eines rein lokalen Gespraechs ueber HTTP + Sperr-Durchsetzung
    let rid = local_run_id.as_str();
    let (st_lock, lock_body) = post_status(
        &server,
        &cookie,
        &format!("/api/conversations/{rid}/meta"),
        serde_json::json!({ "local_only": true }),
    );
    assert_eq!(st_lock, 200, "body={lock_body}");

    let detail_locked = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{rid}")));
    assert_eq!(detail_locked["local_only"], true);

    // Entsperren wird per 409 abgelehnt
    let (st_unlock, _) = post_status(
        &server,
        &cookie,
        &format!("/api/conversations/{rid}/meta"),
        serde_json::json!({ "local_only": false }),
    );
    assert_eq!(st_unlock, 409);

    // Follow-up und Fork auf Online-Backend werden mit 409 + code=local_only_locked abgelehnt
    let (st_fu, fu_body) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/follow-up"),
        serde_json::json!({ "prompt": "Online verboten", "backend": "claude" }),
    );
    assert_eq!(st_fu, 409, "body={fu_body}");
    assert_eq!(fu_body["code"], "local_only_locked");

    let (st_fork, fork_body) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/fork"),
        serde_json::json!({ "prompt": "Fork online verboten", "backend": "claude" }),
    );
    assert_eq!(st_fork, 409, "body={fork_body}");
    assert_eq!(fork_body["code"], "local_only_locked");

    server.stoppen();
}

#[test]
fn http_error_responses_include_stable_english_codes() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    // 401 unauthorized (missing session)
    let r401 = agent()
        .get(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .call()
        .expect("GET 401");
    assert_eq!(r401.status().as_u16(), 401);
    let b401: Value = serde_json::from_str(&r401.into_body().read_to_string().unwrap()).unwrap();
    assert_eq!(b401["code"], "unauthorized");
    assert!(b401["error"].is_string());

    // 403 forbidden (missing X-Kalnor header on state-changing request)
    let r403 = agent()
        .post(server.pfad_url("/api/runs").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("POST 403");
    assert_eq!(r403.status().as_u16(), 403);
    let b403: Value = serde_json::from_str(&r403.into_body().read_to_string().unwrap()).unwrap();
    assert_eq!(b403["code"], "forbidden");
    assert!(b403["error"].is_string());

    // 404 not_found (unknown API route)
    let r404 = get_cookie(&server, &cookie, "/api/does-not-exist");
    assert_eq!(r404.status().as_u16(), 404);
    let b404: Value = serde_json::from_str(&r404.into_body().read_to_string().unwrap()).unwrap();
    assert_eq!(b404["code"], "not_found");
    assert!(b404["error"].is_string());

    // 421 misdirected_request (invalid Host header)
    let r421 = agent()
        .get(server.pfad_url("/api/runs").as_str())
        .header("Host", "evil.example")
        .call()
        .expect("GET 421");
    assert_eq!(r421.status().as_u16(), 421);
    let b421: Value = serde_json::from_str(&r421.into_body().read_to_string().unwrap()).unwrap();
    assert_eq!(b421["code"], "misdirected_request");
    assert!(b421["error"].is_string());

    server.stoppen();
}

#[test]
fn login_throttles_after_repeated_failures() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let url = server.pfad_url("/login?token=invalid");
    let host = format!("kalnor.localhost:{}", server.port);

    for _ in 0..10 {
        let resp = agent()
            .get(url.as_str())
            .header("Host", &host)
            .call()
            .expect("GET /login invalid");
        assert_eq!(resp.status().as_u16(), 401);
    }

    let throttled = agent()
        .get(url.as_str())
        .header("Host", &host)
        .call()
        .expect("GET /login throttled");
    assert_eq!(throttled.status().as_u16(), 429);
    assert!(throttled.headers().get("retry-after").is_some());
    let body: Value =
        serde_json::from_str(&throttled.into_body().read_to_string().unwrap()).unwrap();
    assert_eq!(body["code"], "too_many_requests");

    server.stoppen();
}

#[test]
fn boost_features_und_saison_effekt_e2e() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let _wache = LaeufeWache::neu(&daten);

    // Seed a finished conversation run with usage (80% prompt cache hit rate) and a workspace AGENTS.md.
    fs::write(
        cwd.join("AGENTS.md"),
        "# Project Rules\nKeep diffs clean and tested.\n",
    )
    .unwrap();
    let ledger = ledger_direkt(&daten);
    let run_id = RunId::parse("run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
    ledger.anlegen(&run_id).unwrap();
    let now = "2026-12-24T10:00:00Z";
    let evs = vec![
        NeuesEreignis {
            schema_version: 0,
            ts: now.to_owned(),
            actor_id: "user".to_owned(),
            payload: Payload::TaskSubmitted(AuftragEingereicht {
                prompt: "Design caching layer".to_owned(),
                access: Some(ZugriffArt::Lesen),
                parent_run_id: None,
            }),
        },
        NeuesEreignis {
            schema_version: 0,
            ts: now.to_owned(),
            actor_id: "runner".to_owned(),
            payload: Payload::RunStarted(LaufGestartet {
                backend: "claude".to_owned(),
                session_id: Wert::Bekannt("sess-boost-1".to_owned()),
                model: Wert::Bekannt("claude-sonnet".to_owned()),
                cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                server: None,
                server_kind: None,
                reasoning: None,
                mcp: Some(vec!["github".to_owned()]),
                mcp_write: None,
                allow_risk: None,
                skills: Some(serde_json::json!(["github-pr-review"])),
                workcopy_id: None,
                effort: None,
            }),
        },
        NeuesEreignis {
            schema_version: 0,
            ts: now.to_owned(),
            actor_id: "runner".to_owned(),
            payload: Payload::Usage(Nutzung {
                provider: "claude".to_owned(),
                models: vec!["claude-sonnet".to_owned()],
                provider_request_id: Wert::Unbekannt,
                input_tokens: Wert::Bekannt(200),
                output_tokens: Wert::Bekannt(120),
                cache_read_tokens: Wert::Bekannt(800),
                cache_write_tokens: Wert::Bekannt(0),
                reasoning_tokens: Wert::Unbekannt,
                cost_micro_usd: Wert::Unbekannt,
                duration_ms: Some(Wert::Bekannt(500)),
                raw: serde_json::json!({}),
            }),
        },
        NeuesEreignis {
            schema_version: 0,
            ts: now.to_owned(),
            actor_id: "runner".to_owned(),
            payload: Payload::AssistantText(AssistentText {
                text: "Here is the proposed caching architecture.".to_owned(),
                partial: Some(false),
            }),
        },
    ];
    for ev in evs {
        ledger.anhaengen(&run_id, &ev).unwrap();
    }
    let lease = ledger.lease_nehmen(&run_id, "test", 60_000).unwrap();
    ledger
        .uebergang(&run_id, "starting", 0, lease.epoche, "test")
        .unwrap();
    ledger
        .uebergang(&run_id, "running", 1, lease.epoche, "test")
        .unwrap();
    ledger
        .uebergang(&run_id, "succeeded", 2, lease.epoche, "test")
        .unwrap();
    drop(ledger);

    // Seed a pending MCP elicitation for this run.
    let elc = kalnor::elicitation::anfrage_ablegen(
        &daten,
        &run_id,
        "cloudflare",
        &kalnor_mcp::ElicitationRequest {
            message: "Choose deploy environment".to_owned(),
            requested_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "env": { "type": "string", "enum": ["staging", "prod"] },
                    "dry_run": { "type": "boolean", "default": true }
                },
                "required": ["env"]
            }),
        },
        kalnor::elicitation::jetzt_ms() + 120_000,
    )
    .expect("seed elicitation");

    // Also seed a second local conversation to verify Drag & Drop & rubber-duck local_only enforcement.
    let local_run_id = RunId::parse("run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
    {
        let ledger = ledger_direkt(&daten);
        ledger.anlegen(&local_run_id).unwrap();
        ledger
            .anhaengen(
                &local_run_id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: now.to_owned(),
                    actor_id: "user".to_owned(),
                    payload: Payload::TaskSubmitted(AuftragEingereicht {
                        prompt: "Private local notes".to_owned(),
                        access: Some(ZugriffArt::Lesen),
                        parent_run_id: None,
                    }),
                },
            )
            .unwrap();
        ledger
            .anhaengen(
                &local_run_id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: now.to_owned(),
                    actor_id: "runner".to_owned(),
                    payload: Payload::RunStarted(LaufGestartet {
                        backend: "local".to_owned(),
                        session_id: Wert::Unbekannt,
                        model: Wert::Bekannt("ollama/llama3".to_owned()),
                        cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                        server: None,
                        server_kind: None,
                        reasoning: None,
                        mcp: None,
                        mcp_write: None,
                        allow_risk: None,
                        skills: None,
                        workcopy_id: None,
                        effort: None,
                    }),
                },
            )
            .unwrap();
        let lease = ledger.lease_nehmen(&local_run_id, "test", 60_000).unwrap();
        ledger
            .uebergang(&local_run_id, "starting", 0, lease.epoche, "test")
            .unwrap();
        ledger
            .uebergang(&local_run_id, "running", 1, lease.epoche, "test")
            .unwrap();
        ledger
            .uebergang(&local_run_id, "succeeded", 2, lease.epoche, "test")
            .unwrap();
    }

    let fake_bin = fakeclaude_bin();
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_CLAUDE_BIN", fake_bin.to_str().unwrap())],
    );
    let cookie = anmelden(&server);

    // 1. Plugin & Connector Bundles: list, 1-click install, toggle, reject plaintext secret, uninstall.
    let bundles_0 = json_antwort(get_cookie(&server, &cookie, "/api/settings/bundles"));
    let list0 = bundles_0["bundles"].as_array().expect("bundles array");
    assert!(list0.iter().any(|b| b["id"] == "github"));
    assert!(list0.iter().any(|b| b["id"] == "cloudflare"));
    assert!(list0.iter().any(|b| b["id"] == "spotify"));

    let (st_inst, inst_body) = post_status(
        &server,
        &cookie,
        "/api/settings/bundles/install",
        serde_json::json!({ "id": "github" }),
    );
    assert_eq!(st_inst, 200, "body={inst_body}");
    assert_eq!(inst_body["ok"], true);
    assert_eq!(
        inst_body["missing_secrets"],
        serde_json::json!(["GITHUB_TOKEN"])
    );

    let (st_tog, tog_body) = post_status(
        &server,
        &cookie,
        "/api/settings/bundles/toggle",
        serde_json::json!({ "id": "github", "enabled": false }),
    );
    assert_eq!(st_tog, 200, "body={tog_body}");
    assert_eq!(tog_body["enabled"], false);

    // Plaintext secret in custom bundle must be rejected with 400.
    let (st_bad_bundle, _) = post_status(
        &server,
        &cookie,
        "/api/settings/bundles/install",
        serde_json::json!({
            "manifest": {
                "version": 1,
                "id": "bad-sec",
                "name": "Bad Sec",
                "description": "Plaintext secret test",
                "mcp_servers": [{
                    "name": "bad-srv",
                    "transport": "stdio",
                    "command": "npx",
                    "args": ["-y", "x"],
                    "env": { "TOKEN": "plaintext_secret_value" }
                }]
            }
        }),
    );
    assert_eq!(st_bad_bundle, 400);

    let (st_uninst, _) = post_status(
        &server,
        &cookie,
        "/api/settings/bundles/uninstall",
        serde_json::json!({ "id": "github" }),
    );
    assert_eq!(st_uninst, 200);

    // 2. MCP Elicitation: appears in detail, inbox, & list, validates schema, accepts once, rejects duplicate.
    let rid = run_id.as_str();
    let detail = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{rid}")));
    assert_eq!(detail["open_elicitations"].as_array().unwrap().len(), 1);
    let inbox_with_elc = json_antwort(get_cookie(&server, &cookie, "/api/inbox"));
    assert!(
        inbox_with_elc["items"].as_array().unwrap().iter().any(|i| {
            i["run_id"] == rid
                && i["kind"] == "waiting_input"
                && i["detail"]
                    .as_str()
                    .is_some_and(|d| d.contains("cloudflare"))
        }),
        "pending MCP elicitation missing from /api/inbox: {inbox_with_elc}"
    );
    let elc_list = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/elicitations"),
    ));
    assert_eq!(
        elc_list["elicitations"][0]["elicitation_id"],
        elc.elicitation_id
    );

    let (st_bad_elc, _) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/elicitations/{}", elc.elicitation_id),
        serde_json::json!({ "action": "accept", "content": { "env": "invalid-env" } }),
    );
    assert_eq!(st_bad_elc, 400);

    let (st_ok_elc, ok_elc) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/elicitations/{}", elc.elicitation_id),
        serde_json::json!({ "action": "accept", "content": { "env": "staging", "dry_run": false } }),
    );
    assert_eq!(st_ok_elc, 200, "body={ok_elc}");
    assert_eq!(ok_elc["action"], "accept");

    let inbox_after_elc = json_antwort(get_cookie(&server, &cookie, "/api/inbox"));
    assert!(
        !inbox_after_elc["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["run_id"] == rid && i["kind"] == "waiting_input"),
        "resolved MCP elicitation still shown in /api/inbox: {inbox_after_elc}"
    );

    let (st_dup_elc, _) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/elicitations/{}", elc.elicitation_id),
        serde_json::json!({ "action": "decline" }),
    );
    assert_eq!(st_dup_elc, 409);

    // 3. Context & Cache Doctor: exact integer hit_permille (800 = 80.0%) and breakdown.
    let doc = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/context-doctor"),
    ));
    assert_eq!(doc["conversation_cache"]["hit_permille"], 800);
    assert_eq!(doc["conversation_cache"]["status"], "good");
    assert!(doc["breakdown"]["rules"]["tokens"].as_u64().unwrap() > 0);
    assert_eq!(doc["breakdown"]["mcp"]["server_count"], 1);

    // 4. Conversation Summary (for Drag & Drop context) + /btw side-chat + /rubber-duck review.
    let summary = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/summary"),
    ));
    assert_eq!(summary["conversation_id"], rid);
    assert!(
        summary["summary_text"]
            .as_str()
            .unwrap()
            .contains("caching architecture")
    );

    let (st_btw, btw_resp) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/btw"),
        serde_json::json!({ "question": "What TTL should we pick?" }),
    );
    assert_eq!(st_btw, 202, "body={btw_resp}");
    let btw_run_id = btw_resp["run_id"].as_str().unwrap().to_owned();
    let btw_list = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/btw"),
    ));
    assert_eq!(btw_list["entries"].as_array().unwrap().len(), 1);
    // Side-chat run must NOT pollute the main sidebar list or the unified inbox!
    let main_runs = json_antwort(get_cookie(&server, &cookie, "/api/runs"));
    assert!(
        !main_runs
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["run_id"] == btw_run_id),
        "btw run leaked into main /api/runs list"
    );
    let inbox_with_btw = json_antwort(get_cookie(&server, &cookie, "/api/inbox"));
    assert!(
        !inbox_with_btw["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["run_id"] == btw_run_id),
        "btw run leaked into /api/inbox: {inbox_with_btw}"
    );

    let (st_rd, rd_resp) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/rubber-duck"),
        serde_json::json!({ "focus": "cache invalidation races", "backend": "claude" }),
    );
    assert_eq!(st_rd, 202, "body={rd_resp}");
    let rd_list = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/rubber-duck"),
    ));
    assert_eq!(rd_list["reviews"].as_array().unwrap().len(), 1);

    // Clear /btw side-chat history via DELETE.
    let del_btw = delete_cookie(&server, &cookie, &format!("/api/runs/{rid}/btw"));
    assert_eq!(del_btw.status().as_u16(), 200);
    let btw_after = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{rid}/btw"),
    ));
    assert_eq!(btw_after["entries"].as_array().unwrap().len(), 0);

    // Drag & Drop conversation reference attachment (`ref_conversations`) + local_only enforcement.
    let (st_ref_ok, ref_ok) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd.to_string_lossy(),
            "prompt": "Build on the caching design",
            "ref_conversations": [rid]
        }),
    );
    assert_eq!(st_ref_ok, 202, "body={ref_ok}");
    let ref_run_id = ref_ok["run_id"].as_str().unwrap().to_owned();
    let _ = warte_auf_zustand(
        &server,
        &cookie,
        &ref_run_id,
        &["succeeded", "failed", "cancelled"],
    );
    let ref_detail = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{ref_run_id}"),
    ));
    assert_eq!(ref_detail["task"], "Build on the caching design");
    {
        let ledger = ledger_direkt(&daten);
        let parsed_ref_id = RunId::parse(&ref_run_id).unwrap();
        let evs = ledger.ereignisse(&parsed_ref_id).unwrap();
        let raw_prompt = evs
            .iter()
            .find_map(|e| match &e.payload {
                Payload::TaskSubmitted(t) => Some(t.prompt.as_str()),
                _ => None,
            })
            .expect("raw TaskSubmitted prompt");
        assert!(
            raw_prompt.contains("[Referenced conversations]"),
            "missing referenced conversation block in raw prompt: {raw_prompt}"
        );
        assert!(
            raw_prompt.contains("Design caching layer"),
            "missing referenced conversation summary in raw prompt: {raw_prompt}"
        );
    }

    // Lock local_run_id as local_only, then verify Drag & Drop AND /rubber-duck reject online claude with 409.
    let lrid = local_run_id.as_str();
    let (st_lock, lock_body) = post_status(
        &server,
        &cookie,
        &format!("/api/conversations/{lrid}/meta"),
        serde_json::json!({ "local_only": true }),
    );
    assert_eq!(st_lock, 200, "body={lock_body}");

    let (st_ref_deny, ref_deny) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd.to_string_lossy(),
            "prompt": "Leak local notes?",
            "ref_conversations": [lrid]
        }),
    );
    assert_eq!(st_ref_deny, 409, "body={ref_deny}");
    assert_eq!(ref_deny["code"], "local_only_locked");

    let (st_rd_deny, rd_deny) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{lrid}/rubber-duck"),
        serde_json::json!({ "focus": "check", "backend": "claude" }),
    );
    assert_eq!(st_rd_deny, 409, "body={rd_deny}");
    assert_eq!(rd_deny["code"], "local_only_locked");

    // 5. Speech status endpoint.
    let speech = json_antwort(get_cookie(&server, &cookie, "/api/speech/status"));
    assert!(speech["local_whisper_available"].is_boolean());

    // 6. PWA manifest + seasonal effect persistence in appearance & HTML root.
    let manifest_resp = get_cookie(&server, &cookie, "/manifest.webmanifest");
    assert_eq!(manifest_resp.status().as_u16(), 200);
    let manifest_json = json_antwort(manifest_resp);
    assert_eq!(manifest_json["short_name"], "Kalnor");
    assert_eq!(manifest_json["display"], "standalone");

    let (st_app, _) = post_status(
        &server,
        &cookie,
        "/api/settings/appearance",
        serde_json::json!({
            "theme": "dark",
            "palette_light": "kalnor-lime-light",
            "palette_dark": "kalnor-lime-dark",
            "seasonal_effect": "winter"
        }),
    );
    assert_eq!(st_app, 200);
    let app_read = json_antwort(get_cookie(&server, &cookie, "/api/settings/appearance"));
    assert_eq!(app_read["seasonal_effect"], "winter");
    let index_html = koerper(get_cookie(&server, &cookie, "/"));
    assert!(
        index_html.contains("data-seasonal-effect=\"winter\""),
        "index HTML missing seasonal_effect attribute"
    );

    let (st_bad_season, _) = post_status(
        &server,
        &cookie,
        "/api/settings/appearance",
        serde_json::json!({
            "theme": "dark",
            "palette_light": "kalnor-lime-light",
            "palette_dark": "kalnor-lime-dark",
            "seasonal_effect": "halloween"
        }),
    );
    assert_eq!(st_bad_season, 400);

    // Wait briefly for fakeclaude side runs to settle cleanly before teardown.
    thread::sleep(Duration::from_millis(300));
    server.stoppen();
}

#[test]
fn remote_lan_tailscale_host_allowlist_und_mobile_login_link() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut befehl = gemeinsam::kalnor_befehl();
    befehl
        .arg("web")
        .arg("--port")
        .arg("0")
        .arg("--preview-port")
        .arg("0")
        .arg("--bind")
        .arg("127.0.0.1")
        .arg("--allow-host")
        .arg("100.88.12.34")
        .env("KALNOR_DATA", &daten)
        .env("HOME", &home)
        .env("KALNOR_CONFIG", home.join(".config/kalnor"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut kind = befehl.spawn().expect("web remote starten");
    let stdout = kind.stdout.take().expect("stdout");
    let mut leser = std::io::BufReader::new(stdout);
    let mut zeile = String::new();
    leser.read_line(&mut zeile).expect("login url");
    let url = zeile.trim();
    let rest = url
        .strip_prefix("http://kalnor.localhost:")
        .expect("url prefix");
    let (port_s, q) = rest.split_once('/').expect("port split");
    let port: u16 = port_s.parse().expect("port");
    let token = q.strip_prefix("login?token=").expect("token").to_owned();
    let mut server = Server { kind, port, token };

    // Login using the allowlisted Tailscale IP Host header!
    let ts_host = format!("100.88.12.34:{port}");
    let login_resp = agent()
        .get(
            server
                .pfad_url(&format!("/login?token={}", server.token))
                .as_str(),
        )
        .header("Host", &ts_host)
        .call()
        .expect("remote login");
    assert_eq!(login_resp.status().as_u16(), 303);
    let cookie = login_resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    // Verify GET /api/remote/status works with Tailscale Host header.
    let status_resp = agent()
        .get(server.pfad_url("/api/remote/status").as_str())
        .header("Host", &ts_host)
        .header("Cookie", &cookie)
        .call()
        .expect("remote status");
    assert_eq!(status_resp.status().as_u16(), 200);
    let status_json = json_antwort(status_resp);
    assert_eq!(status_json["remote_enabled"], true);
    assert_eq!(
        status_json["allowed_hosts"],
        serde_json::json!(["100.88.12.34"])
    );

    // Non-allowlisted host MUST still be rejected with 421.
    let evil_resp = agent()
        .get(server.pfad_url("/api/remote/status").as_str())
        .header("Host", format!("evil.attacker:{port}").as_str())
        .header("Cookie", &cookie)
        .call()
        .expect("evil host");
    assert_eq!(evil_resp.status().as_u16(), 421);

    // Minting a one-time mobile login link for allowlisted host succeeds; unknown host returns 403.
    let ok_payload = serde_json::json!({ "host": "100.88.12.34", "https": false }).to_string();
    let link_resp = agent()
        .post(server.pfad_url("/api/remote/login-link").as_str())
        .header("Host", &ts_host)
        .header("Origin", format!("http://{ts_host}").as_str())
        .header("X-Kalnor", "1")
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .send(ok_payload.as_str())
        .expect("login link");
    assert_eq!(link_resp.status().as_u16(), 200);
    let link_json = json_antwort(link_resp);
    assert!(
        link_json["url"]
            .as_str()
            .unwrap()
            .starts_with(&format!("http://100.88.12.34:{port}/login?token="))
    );

    let bad_payload = serde_json::json!({ "host": "evil.attacker", "https": false }).to_string();
    let bad_link = agent()
        .post(server.pfad_url("/api/remote/login-link").as_str())
        .header("Host", &ts_host)
        .header("Origin", format!("http://{ts_host}").as_str())
        .header("X-Kalnor", "1")
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .send(bad_payload.as_str())
        .expect("bad login link");
    assert_eq!(bad_link.status().as_u16(), 403);

    server.stoppen();
}

#[test]
fn rubber_duck_enthaelt_gefilterten_arbeitskopie_diff_e2e() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let _wache = LaeufeWache::neu(&daten);

    // Seed an original file in the workspace and a modified version (with a synthetic secret)
    // inside the run's working copy (`Arbeitskopie`).
    fs::create_dir_all(cwd.join("src")).expect("cwd src");
    fs::write(
        cwd.join("src/cache.rs"),
        "pub fn ttl_seconds() -> u64 { 60 }\n",
    )
    .expect("orig cache.rs");
    fs::write(cwd.join("src/z_boundary.rs"), "// baseline\n").expect("orig z_boundary.rs");

    let run_id = RunId::parse("run_cccccccccccccccccccccccccccccccc").unwrap();
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::create_dir_all(ak.oben().join("src")).expect("oben src");
    let synthetic_ghp = "ghp_1234567890abcdef1234567890abcdef1234";
    let synthetic_bearer = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9_synthetic_test_token";
    let boundary_ghp = "ghp_999988887777666655554444333322221111";
    fs::write(
        ak.oben().join("src/cache.rs"),
        format!(
            "pub fn ttl_seconds() -> u64 {{ 300 }}\n\
             const TOKEN: &str = \"{synthetic_ghp}\";\n\
             const HDR: &str = \"Authorization: Bearer {synthetic_bearer}\";\n"
        ),
    )
    .expect("modified cache.rs in working copy");
    // Place a secret straddling the 6,000-char diff truncation boundary to prove
    // secret redaction runs BEFORE truncation (no partial secret prefix leak).
    let mut boundary_src = String::new();
    for idx in 0..38 {
        boundary_src.push_str(&format!(
            "pub const PAD_{idx:02}: &str = \"{}\";\n",
            "x".repeat(120)
        ));
    }
    boundary_src.push_str(&format!(
        "pub const EDGE_SECRET: &str = \"{} {boundary_ghp}\";\n",
        "y".repeat(25)
    ));
    fs::write(ak.oben().join("src/z_boundary.rs"), boundary_src)
        .expect("modified z_boundary.rs in working copy");

    let fake_bin = fakeclaude_bin();
    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_CLAUDE_BIN", fake_bin.to_str().unwrap())],
    );
    let cookie = anmelden(&server);

    let (status, resp) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{}/rubber-duck", run_id.as_str()),
        serde_json::json!({
            "focus": "Check TTL change and credential hygiene",
            "backend": "claude"
        }),
    );
    assert_eq!(status, 202, "rubber-duck response={resp}");
    let rd_run_id = resp["run_id"].as_str().expect("reviewer run_id").to_owned();
    // Rubber-duck runs are hidden from main `/api/runs`, so poll `/api/runs/{rd_run_id}` directly.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let detail = json_antwort(get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{rd_run_id}"),
        ));
        if matches!(
            detail["state"].as_str(),
            Some("succeeded" | "failed" | "cancelled")
        ) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "rubber-duck reviewer run {rd_run_id} did not reach terminal state: {detail}"
        );
        thread::sleep(Duration::from_millis(50));
    }

    // Inspect the raw (unfiltered) TaskSubmitted prompt persisted for the independent reviewer.
    let ledger = ledger_direkt(&daten);
    let parsed_rd_id = RunId::parse(&rd_run_id).unwrap();
    let evs = ledger.ereignisse(&parsed_rd_id).unwrap();
    let raw_prompt = evs
        .iter()
        .find_map(|e| match &e.payload {
            Payload::TaskSubmitted(t) => Some(t.prompt.as_str()),
            _ => None,
        })
        .expect("TaskSubmitted prompt for rubber-duck reviewer");

    assert!(
        raw_prompt.contains("[Working Copy Diff Under Review]"),
        "missing working copy diff block in reviewer prompt: {raw_prompt}"
    );
    assert!(
        raw_prompt.contains("--- src/cache.rs"),
        "missing modified file header in reviewer prompt: {raw_prompt}"
    );
    assert!(
        raw_prompt.contains("-pub fn ttl_seconds() -> u64 { 60 }"),
        "missing removed line in reviewer prompt: {raw_prompt}"
    );
    assert!(
        raw_prompt.contains("+pub fn ttl_seconds() -> u64 { 300 }"),
        "missing added line in reviewer prompt: {raw_prompt}"
    );
    assert!(
        !raw_prompt.contains(synthetic_ghp),
        "raw GitHub token leaked into reviewer prompt: {raw_prompt}"
    );
    assert!(
        !raw_prompt.contains(synthetic_bearer),
        "raw Bearer token leaked into reviewer prompt: {raw_prompt}"
    );
    assert!(
        !raw_prompt.contains("ghp_99998888"),
        "boundary-crossing GitHub token prefix leaked into reviewer prompt: {raw_prompt}"
    );
    assert!(
        raw_prompt.contains("[geschwärzt:"),
        "expected secret redaction marker in reviewer prompt: {raw_prompt}"
    );

    server.stoppen();
}

#[test]
fn mcp_elicitation_vollstaendiger_e2e_rundlauf_ueber_web_api() {
    // Place daten/home/cwd under target/tmp (outside /tmp, as required by the run sandbox hull).
    let tmp = tempfile::Builder::new()
        .prefix("elc")
        .tempdir_in(tmp_basis_ausserhalb_tmp())
        .expect("target tmpdir");
    let root = fs::canonicalize(tmp.path()).expect("canonicalize tmp");
    let daten = root.join("daten");
    let home = root.join("home");
    let cwd = home.join("cwd");
    fs::create_dir_all(&daten).expect("daten");
    fs::create_dir_all(&cwd).expect("cwd");
    let _wache = LaeufeWache::neu(&daten);

    // Short 0700 runtime directory outside /tmp for the broker socket.
    let rt_basis = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from("/dev/shm"));
    let laufordner = tempfile::Builder::new()
        .prefix("el")
        .tempdir_in(rt_basis)
        .expect("runtime dir");
    fs::set_permissions(laufordner.path(), fs::Permissions::from_mode(0o700)).expect("chmod 0700");

    // Configure MCP catalog with `fakemcp` configured to emit `elicitation/create` on `tools/call`.
    let fakemcp_cfg = serde_json::json!({ "elicitation_probe": true }).to_string();
    let schreibe = |pfad: PathBuf, text: String| {
        if let Some(eltern) = pfad.parent() {
            fs::create_dir_all(eltern).expect("dir");
        }
        fs::write(pfad, text).expect("write");
    };
    schreibe(
        home.join("wissen/ai/environment.json"),
        serde_json::json!({
            "repo_basis": home.join("repos"),
            "mcp": [{
                "name": "fakemcp",
                "agents": ["native"],
                "profile": ["desktop"],
                "transport": "stdio",
                "command": gemeinsam::hilfsbinary("fakemcp"),
                "args": [fakemcp_cfg],
                "hinweis": "Elicitation E2E test server"
            }]
        })
        .to_string(),
    );
    schreibe(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({
            "registry": home.join("wissen/ai/environment.json"),
            "skills": [],
            "profile": "desktop",
            "servers": {
                "fakemcp": {
                    "provides_private": false,
                    "provides_untrusted": false,
                    "can_send": false
                }
            }
        })
        .to_string(),
    );

    // Prepare a fakeclaude MCP script that invokes `fakemcp__lesen` through the real broker + Werkzeugsatz.
    let strom = cwd.join("elc.strom.jsonl");
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/claude/claude-run.jsonl"),
        &strom,
    )
    .expect("copy claude fixture");
    let ergebnis_pfad = cwd.join("elc.ergebnis.json");
    let skript_pfad = cwd.join("elc.skript.json");
    fs::write(
        &skript_pfad,
        serde_json::json!({
            "ergebnis": ergebnis_pfad,
            "strom": strom,
            "aufrufe": [
                {"name": "fakemcp__lesen", "arguments": {"probe": "accept"}},
                {"name": "fakemcp__lesen", "arguments": {"probe": "decline"}}
            ],
            "zusatz": []
        })
        .to_string(),
    )
    .expect("write fakeclaude script");

    let fake_bin = fakeclaude_bin();
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_CLAUDE_BIN", fake_bin.to_str().unwrap()),
            (
                "KALNOR_RUNTIME_DIR",
                laufordner.path().to_str().expect("runtime dir"),
            ),
        ],
    );
    let cookie = anmelden(&server);

    // Launch a real run via POST /api/runs with `--mcp fakemcp`.
    let (st_run, run_resp) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd.to_string_lossy(),
            "access": "write",
            "mcp": ["fakemcp"],
            "prompt": format!("mcp:{}", skript_pfad.display())
        }),
    );
    assert_eq!(st_run, 202, "run launch response={run_resp}");
    let run_id = run_resp["run_id"].as_str().expect("run_id").to_owned();

    // Poll the live Web API until `fakemcp`'s `elicitation/create` surfaces via `Werkzeugsatz` + `elicitation.rs`.
    let deadline = Instant::now() + Duration::from_secs(20);
    let elc = loop {
        let liste = json_antwort(get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{run_id}/elicitations"),
        ));
        if let Some(first) = liste["elicitations"]
            .as_array()
            .and_then(|arr| arr.first())
            .cloned()
        {
            break first;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for fakemcp elicitation/create on /api/runs/{run_id}/elicitations"
        );
        thread::sleep(Duration::from_millis(50));
    };

    let elc_id = elc["elicitation_id"]
        .as_str()
        .expect("elicitation_id")
        .to_owned();
    assert_eq!(elc["server"], "fakemcp");
    assert_eq!(elc["message"], "Select deployment target");

    // Verify unified inbox also surfaces the live waiting elicitation.
    let inbox = json_antwort(get_cookie(&server, &cookie, "/api/inbox"));
    assert!(
        inbox["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|it| it["run_id"] == run_id && it["kind"] == "waiting_input"),
        "live elicitation missing from /api/inbox: {inbox}"
    );

    // Invalid schema payload must be rejected with 400 and leave the elicitation pending.
    let (st_bad, _) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run_id}/elicitations/{elc_id}"),
        serde_json::json!({
            "action": "accept",
            "content": { "target": "invalid-env" }
        }),
    );
    assert_eq!(st_bad, 400);

    // Submit the valid structured response through the real Web API to unblock `fakemcp`.
    let (st_ok, ok_body) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run_id}/elicitations/{elc_id}"),
        serde_json::json!({
            "action": "accept",
            "content": { "target": "staging" }
        }),
    );
    assert_eq!(st_ok, 200, "elicitation submit response={ok_body}");
    assert_eq!(ok_body["run_id"], run_id);
    assert_eq!(ok_body["elicitation_id"], elc_id);
    assert_eq!(ok_body["action"], "accept");

    // Second live MCP tool call triggers a fresh elicitation; submit `decline` via Web API.
    let deadline2 = Instant::now() + Duration::from_secs(20);
    let elc2 = loop {
        let liste = json_antwort(get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{run_id}/elicitations"),
        ));
        if let Some(next) = liste["elicitations"]
            .as_array()
            .and_then(|arr| arr.iter().find(|it| it["elicitation_id"] != elc_id))
            .cloned()
        {
            break next;
        }
        assert!(
            Instant::now() < deadline2,
            "timed out waiting for second fakemcp elicitation/create on /api/runs/{run_id}/elicitations"
        );
        thread::sleep(Duration::from_millis(50));
    };
    let elc2_id = elc2["elicitation_id"]
        .as_str()
        .expect("second elicitation_id")
        .to_owned();
    let (st_dec, dec_body) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{run_id}/elicitations/{elc2_id}"),
        serde_json::json!({
            "action": "decline"
        }),
    );
    assert_eq!(st_dec, 200, "elicitation decline response={dec_body}");
    assert_eq!(dec_body["action"], "decline");

    // The blocked MCP tool calls must now unblock and complete the run cleanly.
    let endzustand = warte_auf_zustand(
        &server,
        &cookie,
        &run_id,
        &["succeeded", "failed", "cancelled"],
    );
    assert_eq!(
        endzustand, "succeeded",
        "run did not succeed after elicitation"
    );

    // Verify `fakemcp` actually received the submitted payload and returned it to the tool caller.
    fn finde_datei(ort: &Path, name: &std::ffi::OsStr) -> Option<PathBuf> {
        for eintrag in fs::read_dir(ort).ok()?.flatten() {
            let pfad = eintrag.path();
            let art = eintrag.file_type().ok()?;
            if art.is_dir() {
                if let Some(f) = finde_datei(&pfad, name) {
                    return Some(f);
                }
            } else if art.is_file() && pfad.file_name() == Some(name) {
                return Some(pfad);
            }
        }
        None
    }
    let erg_datei = if ergebnis_pfad.exists() {
        ergebnis_pfad
    } else {
        finde_datei(&daten, ergebnis_pfad.file_name().unwrap())
            .expect("fakeclaude result file in working copy")
    };
    let erg: Value =
        serde_json::from_str(&fs::read_to_string(&erg_datei).expect("read result")).unwrap();
    let tool_res = &erg["ergebnisse"][0];
    assert_eq!(
        tool_res["result"]["content"][0]["text"], "elicited:accept:staging",
        "unexpected fakemcp accept result: {tool_res}"
    );
    assert_eq!(tool_res["result"]["isError"], false);
    let tool_res2 = &erg["ergebnisse"][1];
    assert_eq!(
        tool_res2["result"]["content"][0]["text"], "elicited:decline:none",
        "unexpected fakemcp decline result: {tool_res2}"
    );
    assert_eq!(tool_res2["result"]["isError"], false);

    // No pending elicitations remain after completion.
    let after = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{run_id}/elicitations"),
    ));
    assert_eq!(after["elicitations"].as_array().unwrap().len(), 0);

    server.stoppen();
}

#[test]
fn ui_asset_version_header_und_auto_reload_verdrahtet() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    for pfad in ["/", "/api/runs"] {
        let antwort = get_cookie(&server, &cookie, pfad);
        let tag = antwort
            .headers()
            .get("x-kalnor-ui")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_else(|| panic!("missing x-kalnor-ui header on {pfad}"));
        assert_eq!(
            tag.len(),
            16,
            "unexpected x-kalnor-ui length on {pfad}: {tag}"
        );
        assert!(
            tag.bytes().all(|b| b.is_ascii_hexdigit()),
            "x-kalnor-ui must be hex on {pfad}: {tag}"
        );
    }
    let js = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/app.js"))
        .expect("read app.js");
    assert!(js.contains("x-kalnor-ui"));
    assert!(js.contains("window.location.reload()"));
    assert!(js.contains("ui.updated_reload_hint"));
    server.stoppen();
}

#[test]
fn gespraechslink_kopieren_in_menue_und_details_verdrahtet() {
    let html = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/index.html"))
        .expect("read index.html");
    let js = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/app.js"))
        .expect("read app.js");
    let en = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/i18n/en.json"))
        .expect("read en.json");
    let de = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/i18n/de.json"))
        .expect("read de.json");

    assert!(html.contains(r#"id="i-link""#));
    assert!(html.contains(r#"id="d-link""#));
    assert!(js.contains("function gespraechLink("));
    assert!(js.contains("async function kopiereGespraechLink("));
    assert!(js.contains(r#"window.location.origin + "/#/lauf/" + encodeURIComponent(ziel)"#));
    assert!(js.contains(r#"tr("conversation.copy_link", "Copy link")"#));
    for key in [
        "\"conversation.copy_link\"",
        "\"conversation.copy_link_title\"",
        "\"conversation.link_copied\"",
    ] {
        assert!(en.contains(key), "missing {key} in en.json");
        assert!(de.contains(key), "missing {key} in de.json");
    }
}

#[test]
fn detail_kopf_und_composer_chips_laufen_nicht_ueber() {
    let css = ALLE_CSS;
    let html = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/index.html"))
        .expect("read index.html");
    assert!(css.contains(
        ".d-leiste-zeile {\n  display: flex;\n  align-items: center;\n  flex-wrap: wrap;"
    ));
    assert!(css.contains(
        ".d-leiste-zeile > .d-titel,\n.d-leiste-zeile > .inline-name {\n  flex: 1 0 100%;"
    ));
    assert!(css.contains("z-index: calc(var(--z-sticky) - 1);"));
    assert!(html.contains(r#"data-ico="link""#));

    let chrome = ["google-chrome-stable", "google-chrome", "chromium"]
        .into_iter()
        .find(|name| {
            Command::new(name)
                .arg("--version")
                .output()
                .map(|a| a.status.success())
                .unwrap_or(false)
        });
    let Some(chrome) = chrome else {
        eprintln!("Chrome fehlt: Messung von Detail-Kopf und Composer-Chips uebersprungen");
        return;
    };
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    fs::write(verzeichnis.path().join("app.css"), css).expect("app.css");
    let test_html = r#"<!doctype html>
<html lang="de">
<head>
<meta charset="utf-8">
<title>offen</title>
<link rel="stylesheet" href="app.css">
</head>
<body>
<div class="d-leiste" id="probe-leiste" style="width:700px;max-width:none;margin:0;">
  <div class="d-leiste-zeile">
    <h2 id="d-titel" class="d-titel">Kannst Du mir die App Design Richtlinien von Acme Nova raussuchen?</h2>
    <span id="d-badge" class="badge">Running</span>
    <span id="d-privacy" class="privacy-badge privacy-subscription">Online · Abo</span>
    <button id="d-suche-knopf" class="knopf icon ghost" type="button">Q</button>
    <button id="d-mehr" class="knopf icon ghost" type="button">...</button>
    <button id="d-komprimieren" class="knopf ghost klein-knopf" type="button"><span class="knopf-text">Komprimieren</span></button>
    <button id="d-export" class="knopf ghost klein-knopf" type="button"><span class="knopf-text">Export (.md)</span></button>
    <label id="d-export-voll-wrap" class="d-export-voll"><input type="checkbox"><span>Vollständig</span></label>
    <button id="d-abbrechen" class="knopf gefahr klein-knopf" type="button"><span class="knopf-text">Abbrechen</span></button>
  </div>
</div>
<div class="composer-box" id="probe-composer" style="width:620px;margin-top:24px;">
  <div class="composer-fuss">
    <div class="composer-chips">
      <span class="cwrap"><button class="cchip cchip-ikone cchip-plus" type="button">+</button></span>
      <span class="cwrap"><button id="folge-modell-knopf" class="cchip cchip-modell" type="button"><span id="folge-modell-knopf-text" class="cchip-text">Antigravity · Orchestrator (Neon)</span></button></span>
    </div>
    <div class="composer-aktionen">
      <span class="cwrap"><button id="folge-zugriff-knopf" class="cchip cchip-zugriff" type="button"><span class="ikone-slot"><svg class="ico" aria-hidden="true" width="16" height="16"></svg></span><span id="folge-zugriff-knopf-text" class="cchip-text">Lesen</span></button></span>
      <button class="cchip cchip-ikone sprache-knopf" type="button">M</button>
      <button class="knopf primaer composer-senden composer-kreis" type="button">S</button>
    </div>
  </div>
</div>
<script>
  const fehler = [];
  const leiste = document.getElementById("probe-leiste");
  const titel = document.getElementById("d-titel");
  const abbr = document.getElementById("d-abbrechen");
  const lr = leiste.getBoundingClientRect();
  const tr = titel.getBoundingClientRect();
  const ar = abbr.getBoundingClientRect();
  if (tr.width < 500) fehler.push("d-titel zu schmal: " + tr.width);
  if (tr.height > 64) fehler.push("d-titel zu hoch: " + tr.height);
  if (ar.right > lr.right + 1) fehler.push("d-abbrechen clipped: " + ar.right + " > " + lr.right);
  if (leiste.scrollWidth > leiste.clientWidth + 1) fehler.push("d-leiste overflow: " + leiste.scrollWidth + " > " + leiste.clientWidth);
  const zk = document.getElementById("folge-zugriff-knopf");
  const zt = document.getElementById("folge-zugriff-knopf-text");
  if (zt.scrollWidth > zt.clientWidth + 1) fehler.push("zugriff text truncated: " + zt.scrollWidth + " > " + zt.clientWidth);
  if (zk.getBoundingClientRect().width < 68) fehler.push("zugriff button zu schmal: " + zk.getBoundingClientRect().width);
  document.title = "ERGEBNIS" + JSON.stringify({ fehler, tr, ar, lr, zugriffW: zk.getBoundingClientRect().width }) + "ENDE";
</script>
</body>
</html>
"#;
    let seite = verzeichnis.path().join("layout_probe.html");
    fs::write(&seite, test_html).expect("Seite");
    let profil = verzeichnis.path().join("profil");
    let aus = Command::new(chrome)
        .args([
            "--headless=new",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--window-size=1360,860",
            "--virtual-time-budget=3000",
        ])
        .arg(format!("--user-data-dir={}", profil.display()))
        .arg("--dump-dom")
        .arg(format!("file://{}", seite.display()))
        .output()
        .expect("Chrome");
    let dom = String::from_utf8_lossy(&aus.stdout);
    let ergebnis = dom
        .split("<title>ERGEBNIS")
        .nth(1)
        .and_then(|t| t.split("ENDE</title>").next())
        .unwrap_or_else(|| panic!("kein Ergebnis von Chrome:\n{dom}"));
    let wert: Value = serde_json::from_str(&ergebnis.replace("&gt;", ">").replace("&lt;", "<"))
        .expect("Ergebnis-JSON");
    assert_eq!(wert["fehler"], serde_json::json!([]), "{wert}");
}

#[test]
fn lese_ordner_api_validierung_und_ui_verdrahtet() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let extra = home.join("extra-ref");
    fs::create_dir_all(&extra).expect("extra-ref");
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    // 1. read_dirs with access=none must be rejected with 400
    let (status_none, body_none) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd.to_string_lossy(),
            "prompt": "test",
            "access": "none",
            "read_dirs": [{ "path": extra.to_string_lossy(), "recursive": false }]
        }),
    );
    assert_eq!(status_none, 400);
    assert!(
        body_none["error"]
            .as_str()
            .unwrap_or("")
            .contains("read access"),
        "{body_none}"
    );

    // 2. read_dirs pointing to KALNOR_DATA or containing '..' must be rejected with 400
    let (status_data, _) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd.to_string_lossy(),
            "prompt": "test",
            "access": "read",
            "read_dirs": [{ "path": daten.to_string_lossy(), "recursive": true }]
        }),
    );
    assert_eq!(status_data, 400);

    let (status_dotdot, _) = post_status(
        &server,
        &cookie,
        "/api/runs",
        serde_json::json!({
            "backend": "claude",
            "cwd": cwd.to_string_lossy(),
            "prompt": "test",
            "access": "read",
            "read_dirs": [{ "path": format!("{}/../extra-ref", cwd.display()), "recursive": false }]
        }),
    );
    assert_eq!(status_dotdot, 400);

    server.stoppen();

    // 3. UI & i18n wiring
    let html = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/index.html"))
        .expect("read index.html");
    let js = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/app.js"))
        .expect("read app.js");
    let en = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/i18n/en.json"))
        .expect("read en.json");
    let de = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/i18n/de.json"))
        .expect("read de.json");
    for id in [
        r#"id="c-leseordner""#,
        r#"id="folge-leseordner""#,
        r#"id="o-rekursiv-wrap""#,
        r#"id="o-rekursiv""#,
        r#"data-f="leseordner""#,
    ] {
        assert!(html.contains(id), "missing {id} in index.html");
    }
    for needle in [
        "function oeffneLeseOrdnerDialog(",
        "function fuegeLeseOrdnerHinzu(",
        "function stufeKurzLabel(",
        "function parseLeseOrdnerEintrag(",
        "function syncFolgeLeseOrdnerAusVerlauf(",
        "function renderKontextSichtbar(",
        "body.read_dirs =",
        "leseOrdnerZeichnen(\"folge\")",
        "leseOrdnerGewaehlt: false",
    ] {
        assert!(js.contains(needle), "missing {needle} in app.js");
    }
    assert!(
        html.contains("id=\"d-kontext-sichtbar\""),
        "missing #d-kontext-sichtbar in index.html"
    );
    assert!(
        !js.contains("z.leseOrdner = [];\n    leseOrdnerZeichnen(\"folge\");"),
        "follow-up read_dirs must stay sticky across turns instead of clearing on submit"
    );
    for key in [
        "\"dialog.pick_read_dir\"",
        "\"dialog.include_subfolders\"",
        "\"composer.add_read_dir_title\"",
        "\"composer.add_read_dir_desc\"",
        "\"composer.read_dir_recursive\"",
        "\"composer.read_dir_top_only\"",
        "\"composer.read_dir_raised_access\"",
        "\"details.visible_context\"",
        "\"details.ctx_workspace\"",
        "\"details.ctx_read_dirs\"",
        "\"details.ctx_read_dirs_empty\"",
        "\"details.ctx_add_read_dir\"",
        "\"details.ctx_notes\"",
        "\"details.ctx_withheld\"",
        "\"details.ctx_attachments\"",
        "\"details.ctx_refs\"",
        "\"details.read_dir_one\"",
        "\"details.read_dirs_many\"",
        "\"details.read_dir_toggled_recursive\"",
        "\"details.read_dir_toggled_top\"",
    ] {
        assert!(en.contains(key), "missing {key} in en.json");
        assert!(de.contains(key), "missing {key} in de.json");
    }
}

#[test]
fn web_i18n_keine_deutschen_reste_im_englischen_ui() {
    let en_raw = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/i18n/en.json"))
        .expect("read en.json");
    let de_raw = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/i18n/de.json"))
        .expect("read de.json");
    let en: serde_json::Map<String, Value> = serde_json::from_str(&en_raw).expect("parse en.json");
    let de: serde_json::Map<String, Value> = serde_json::from_str(&de_raw).expect("parse de.json");
    assert_eq!(
        en.keys().collect::<std::collections::BTreeSet<_>>(),
        de.keys().collect::<std::collections::BTreeSet<_>>(),
        "en.json and de.json must have identical keys"
    );
    let verboten = [
        "Tsd.",
        "Mio.",
        "Mrd.",
        "Werkzeuge",
        "Notizen",
        "Entwurf",
        "kostenlos",
        "Startbereit",
        "Gefunden",
        "Monatsverlauf",
        "Kalnor-Protokoll",
        "Anfragen",
        "Allgemein",
        "berechnet",
        "gemeldet",
    ];
    for (k, v) in &en {
        let Some(text) = v.as_str() else { continue };
        for wort in verboten {
            assert!(
                !text.contains(wort),
                "en.json key {k} contains German UI term {wort:?}: {text:?}"
            );
        }
    }

    let js = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/app.js"))
        .expect("read app.js");
    for muster in [
        "Intl.NumberFormat(\"de-DE\"",
        "Intl.DateTimeFormat(\"de-DE\"",
        "toLocaleTimeString(\"de-DE\"",
        "toLocaleString(\"de-DE\"",
        "toLocaleDateString(\"de-DE\"",
    ] {
        assert!(
            !js.contains(muster),
            "app.js must not hardcode de-DE in {muster}"
        );
    }

    let html = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/index.html"))
        .expect("read index.html");
    for muster in [
        "data-label=\"Anfragen\"",
        "data-label=\"Berechnet\"",
        "data-label=\"Gemeldet\"",
        "data-label=\"Anteil (Kosten)\"",
        ">Auftrag",
    ] {
        assert!(
            !html.contains(muster),
            "index.html must not hardcode German UI label {muster}"
        );
    }

    let css = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/web/css/views.css"
    ))
    .expect("read views.css");
    assert!(
        css.contains(".w-filter {\n  width: 100%;\n  margin-bottom: 12px;\n}"),
        ".w-filter must leave space between search input and buttons"
    );
    assert!(
        css.contains(".k-maschinen-bereich {\n  margin-top: 24px;\n}"),
        ".k-maschinen-bereich must leave space above By Machine heading"
    );
    assert!(
        css.contains(".zone-details .d-aktionen {"),
        ".zone-details .d-aktionen layout rule missing"
    );
}

#[test]
fn chunked_body_limit_und_cross_process_geheimnis_schwaerzung_in_web() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpStream;

    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let secrets_dir = home.join(".config/kalnor/secrets");
    fs::create_dir_all(&secrets_dir).unwrap();
    let startup_secret = "customStartupNonPrefixedTok77";
    fs::write(
        secrets_dir.join("keys.env"),
        format!("CUSTOM_STARTUP_API_KEY={startup_secret}\n"),
    )
    .unwrap();

    // Simulate a previous `kalnor run` process that stored a custom non-prefixed secret
    // redacted in SQLite and unredacted in `roh-text/<run_id>.jsonl`.
    let run_id = RunId::parse("run_000000000000000000000000000000d9").unwrap();
    kalnor_security::registriere_geheimnis("CUSTOM_STARTUP_API_KEY", startup_secret);
    let speicher = ledger_direkt(&daten);
    speicher.anlegen(&run_id).unwrap();
    lauf_in_zustand(&speicher, &run_id, "succeeded");
    run_started_anhaengen(&speicher, &run_id, "deepseek", None, None, &cwd);
    task_submitted_anhaengen(&speicher, &run_id, "Check token output", None);
    let live_secret = "customLiveSavedNonPrefixed88";
    ergebnis_ereignis(
        &speicher,
        &run_id,
        2,
        Payload::AssistantText(AssistentText {
            text: format!("```txt\nstartup={startup_secret}\nlive={live_secret}\n```"),
            partial: None,
        }),
    );
    drop(speicher);
    assert!(
        fs::read_to_string(daten.join("roh-text").join(format!("{run_id}.jsonl")))
            .unwrap()
            .contains(startup_secret)
    );

    let mut server = server_starten(
        &daten,
        &home,
        &[("KALNOR_WEB_TEST_OHNE_EXTERN_IMPORT", "1")],
    );
    let cookie = anmelden(&server);

    // Save a second custom secret dynamically via Web UI settings API (`POST /api/settings/secrets`).
    let (st_sec, _) = post_status(
        &server,
        &cookie,
        "/api/settings/secrets",
        serde_json::json!({
            "file": "mcp",
            "name": "DYNAMIC_MCP_SECRET",
            "value": live_secret
        }),
    );
    assert_eq!(st_sec, 200);

    // All display & code-block download endpoints in the separate `kalnor web` process
    // must redact BOTH the startup secret and the dynamically saved secret!
    for pfad in [
        format!("/api/runs/{run_id}"),
        format!("/api/runs/{run_id}/answer"),
        format!("/api/runs/{run_id}/answer/blocks/2/0"),
    ] {
        let r = get_cookie(&server, &cookie, &pfad);
        assert_eq!(r.status().as_u16(), 200, "{pfad}");
        let body = koerper(r);
        assert!(
            !body.contains(startup_secret),
            "{pfad} leaked startup secret: {body}"
        );
        assert!(
            !body.contains(live_secret),
            "{pfad} leaked dynamic secret: {body}"
        );
        assert!(
            body.contains("[geschwärzt:"),
            "{pfad} missing redaction marker: {body}"
        );
    }

    // P3-1: `Transfer-Encoding: chunked` request exceeding 64 KiB without `Content-Length`
    // must be rejected with HTTP 413 Payload Too Large.
    let chunk_payload = format!("{{\"prompt\":\"{}\"}}", "a".repeat(70 * 1024));
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    let req_head = format!(
        "POST /api/runs HTTP/1.1\r\n\
         Host: kalnor.localhost:{port}\r\n\
         Origin: http://kalnor.localhost:{port}\r\n\
         Cookie: {cookie}\r\n\
         X-Kalnor: 1\r\n\
         Content-Type: application/json\r\n\
         Transfer-Encoding: chunked\r\n\
         Connection: close\r\n\r\n\
         {len:x}\r\n",
        port = server.port,
        len = chunk_payload.len(),
    );
    let _ = stream.write_all(req_head.as_bytes());
    let _ = stream.write_all(chunk_payload.as_bytes());
    let _ = stream.write_all(b"\r\n0\r\n\r\n");
    let mut raw_resp = String::new();
    let _ = stream.read_to_string(&mut raw_resp);
    assert!(
        raw_resp.starts_with("HTTP/1.1 413 "),
        "expected 413 Payload Too Large for >64 KiB chunked request, got: {}",
        raw_resp.lines().next().unwrap_or_default()
    );

    server.stoppen();
}

#[test]
fn fast_submit_handoff_i18n_und_start_polling_konsistent() {
    let js = include_str!("../../src/web/app.js");
    let en: Value = serde_json::from_str(include_str!("../../src/web/i18n/en.json")).unwrap();
    let de: Value = serde_json::from_str(include_str!("../../src/web/i18n/de.json")).unwrap();

    assert!(js.contains("const TAKT_STARTEND = 400;"));
    assert!(js.contains("const TAKT_LAUFEND = 2000;"));
    assert!(js.contains("function detailStartetGerade()"));
    assert!(js.contains("function ladeKetteSofort()"));
    assert!(js.contains("D.optimistischStart"));
    assert!(
        !js.contains("\"Angenommen · \""),
        "hardcoded German pending label must use i18n"
    );
    assert_eq!(en["composer.accepted_starting"], "Starting · ");
    assert_eq!(de["composer.accepted_starting"], "Startet · ");
    assert!(js.contains("letzt.state === \"queued\" || letzt.state === \"starting\""));
}

#[test]
fn terminal_kopier_tastenkuerzel_und_copy_event_in_node() {
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test fuer terminal.js uebersprungen");
        return;
    }
    let terminal_pfad = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/web/terminal.js")
        .display()
        .to_string();
    let skript = format!(
        r#"const assert = require("assert");
const fs = require("fs");
const vm = require("vm");
const quelle = fs.readFileSync({terminal_pfad:?}, "utf8").replace(/\bexport\s+/g, "");
const kopiert = [];
const sandbox = {{
  TextEncoder,
  console,
  setTimeout,
  clearTimeout,
  navigator: {{ clipboard: {{ writeText: async (t) => {{ kopiert.push(t); }} }} }},
  document: {{ execCommand: () => false }},
  window: {{ KalnorI18n: {{ t: (k) => k === "apply.conflict_branch_copied" ? "Copied" : k }} }},
}};
vm.runInNewContext(quelle + "\nglobalThis.api = {{ terminalTastenkuerzel, kopieEreignisBehandeln, schliessen }};", sandbox);
const {{ terminalTastenkuerzel, kopieEreignisBehandeln, schliessen }} = sandbox.api;
const status = {{ textContent: "Connected" }};
let auswahl = "echo hallo";
let geloescht = 0;
const term = {{
  hasSelection: () => auswahl.length > 0,
  getSelection: () => auswahl,
  clearSelection: () => {{ geloescht += 1; auswahl = ""; }},
}};
const taste = (props) => {{
  const ev = Object.assign({{ type: "keydown", ctrlKey: false, shiftKey: false, altKey: false, metaKey: false, prevented: false }}, props);
  ev.preventDefault = () => {{ ev.prevented = true; }};
  return ev;
}};
(async () => {{
  // Ctrl+Shift+C mit Auswahl: kopiert, verhindert Default, behaelt Auswahl, gibt false zurueck.
  let e = taste({{ ctrlKey: true, shiftKey: true, key: "C" }});
  assert.equal(terminalTastenkuerzel(e, term, status), false);
  assert.equal(e.prevented, true);
  await Promise.resolve();
  assert.equal(kopiert.at(-1), "echo hallo");
  assert.equal(geloescht, 0);
  assert.equal(status.textContent, "Copied");

  // Ctrl+Shift+C ohne Auswahl: gibt trotzdem false zurueck (kein SIGINT).
  auswahl = "";
  e = taste({{ ctrlKey: true, shiftKey: true, key: "C" }});
  assert.equal(terminalTastenkuerzel(e, term, status), false);
  assert.equal(e.prevented, true);

  // Ctrl+C ohne Auswahl: gibt true zurueck (SIGINT geht an die Shell).
  e = taste({{ ctrlKey: true, key: "c" }});
  assert.equal(terminalTastenkuerzel(e, term, status), true);
  assert.equal(e.prevented, false);

  // Ctrl+C mit Auswahl: kopiert, loescht Auswahl, gibt false zurueck.
  auswahl = "zeile 2";
  e = taste({{ ctrlKey: true, key: "c" }});
  assert.equal(terminalTastenkuerzel(e, term, status), false);
  assert.equal(e.prevented, true);
  await Promise.resolve();
  assert.equal(kopiert.at(-1), "zeile 2");
  assert.equal(geloescht, 1);

  // Zweites Ctrl+C danach geht wieder als SIGINT durch.
  e = taste({{ ctrlKey: true, key: "c" }});
  assert.equal(terminalTastenkuerzel(e, term, status), true);

  // Ctrl+Insert mit Auswahl: kopiert und gibt false zurueck.
  auswahl = "insert-text";
  e = taste({{ ctrlKey: true, key: "Insert" }});
  assert.equal(terminalTastenkuerzel(e, term, status), false);
  assert.equal(e.prevented, true);
  await Promise.resolve();
  assert.equal(kopiert.at(-1), "insert-text");

  // Ctrl+Shift+V: gibt false zurueck, OHNE preventDefault (natives Paste laeuft).
  e = taste({{ ctrlKey: true, shiftKey: true, key: "V" }});
  assert.equal(terminalTastenkuerzel(e, term, status), false);
  assert.equal(e.prevented, false);

  // Natives copy-Ereignis schreibt Auswahl nach clipboardData.
  auswahl = "native-copy";
  let gesetzterText = "";
  let kopiePrevented = false;
  kopieEreignisBehandeln({{
    clipboardData: {{ setData: (typ, wert) => {{ assert.equal(typ, "text/plain"); gesetzterText = wert; }} }},
    preventDefault: () => {{ kopiePrevented = true; }},
  }}, term);
  assert.equal(gesetzterText, "native-copy");
  assert.equal(kopiePrevented, true);

  schliessen();
}})().catch((f) => {{ console.error(f); process.exit(1); }});
"#
    );
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("terminal_copy.js");
    fs::write(&datei, skript).expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "terminal.js Kopiertest fehlgeschlagen:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

#[test]
fn verwaister_lauf_laesst_sich_aufloesen_und_gespraech_fortsetzen() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let turn1 = RunId::parse("run_11111111111111111111111111111111").expect("turn1");
    let turn2 = RunId::parse("run_22222222222222222222222222222222").expect("turn2");
    let args_log = home.join("followup-args.txt");
    let recorder = home.join("record-start.sh");
    fs::write(
        &recorder,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\necho 'run: run_33333333333333333333333333333333' >&2\ncat > /dev/null\n",
            args_log.display()
        ),
    )
    .expect("recorder");
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = fs::metadata(&recorder).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&recorder, perms).expect("chmod");
    }
    {
        let speicher = ledger_direkt(&daten);
        speicher.anlegen(&turn1).expect("anlegen turn1");
        speicher
            .anhaengen(
                &turn1,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-27T01:00:00.000Z".to_owned(),
                    actor_id: "web".to_owned(),
                    payload: Payload::TaskSubmitted(
                        kalnor_protocol::ereignis::AuftragEingereicht {
                            prompt: "Erste Frage".to_owned(),
                            parent_run_id: None,
                            access: None,
                        },
                    ),
                },
            )
            .expect("task turn1");
        speicher
            .anhaengen(
                &turn1,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-27T01:00:01.000Z".to_owned(),
                    actor_id: "runner".to_owned(),
                    payload: Payload::RunStarted(LaufGestartet {
                        server: None,
                        server_kind: None,
                        mcp: None,
                        mcp_write: None,
                        allow_risk: None,
                        skills: None,
                        reasoning: None,
                        backend: "claude".to_owned(),
                        session_id: Wert::Bekannt("sess-1".to_owned()),
                        model: Wert::Bekannt("claude-haiku-5-5".to_owned()),
                        cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                        workcopy_id: None,
                        effort: None,
                    }),
                },
            )
            .expect("start turn1");
        speicher
            .anhaengen(
                &turn1,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-27T01:00:02.000Z".to_owned(),
                    actor_id: "runner".to_owned(),
                    payload: Payload::AssistantText(kalnor_protocol::ereignis::AssistentText {
                        text: "Erste Antwort".to_owned(),
                        partial: Some(false),
                    }),
                },
            )
            .expect("text turn1");
        lauf_in_zustand(&speicher, &turn1, "succeeded");

        speicher.anlegen(&turn2).expect("anlegen turn2");
        speicher
            .anhaengen(
                &turn2,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-27T01:20:00.000Z".to_owned(),
                    actor_id: "web".to_owned(),
                    payload: Payload::TaskSubmitted(
                        kalnor_protocol::ereignis::AuftragEingereicht {
                            prompt: "Zweite Frage".to_owned(),
                            parent_run_id: Some(turn1.as_str().to_owned()),
                            access: None,
                        },
                    ),
                },
            )
            .expect("task turn2");
        speicher
            .anhaengen(
                &turn2,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-27T01:20:01.000Z".to_owned(),
                    actor_id: "runner".to_owned(),
                    payload: Payload::RunStarted(LaufGestartet {
                        server: None,
                        server_kind: None,
                        mcp: None,
                        mcp_write: None,
                        allow_risk: None,
                        skills: None,
                        reasoning: None,
                        backend: "claude".to_owned(),
                        session_id: Wert::Bekannt("sess-2-broken".to_owned()),
                        model: Wert::Bekannt("claude-haiku-5-5".to_owned()),
                        cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                        workcopy_id: None,
                        effort: None,
                    }),
                },
            )
            .expect("start turn2");
        speicher
            .anhaengen(
                &turn2,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-12-29T21:21:48.000Z".to_owned(),
                    actor_id: "recover".to_owned(),
                    payload: Payload::RunFinished(kalnor_protocol::ereignis::LaufBeendet {
                        status: kalnor_protocol::ereignis::LaufEndStatus::Orphaned,
                        exit_code: None,
                        signal: None,
                        detail: Wert::Unbekannt,
                        failure: None,
                        reported_cost_micro_usd: None,
                    }),
                },
            )
            .expect("orphaned turn2");
        lauf_in_zustand(&speicher, &turn2, "unknown");
        // In Produktion gibt `recover` die Lease frei, sobald der Lauf auf `unknown` steht.
        let lease_info = speicher.zustand(&turn2).expect("zustand turn2");
        speicher
            .lease_abgeben(&turn2, "web-test", lease_info.epoche)
            .expect("lease abgeben");
    }

    let mut server = server_starten(
        &daten,
        &home,
        &[(
            "KALNOR_WEB_TEST_START_BIN",
            recorder.to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);

    let vor = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", turn2.as_str()),
    ));
    assert_eq!(vor["state"], "unknown");
    assert_eq!(vor["resumable"], false);

    // Ungueltiger Zielzustand -> 400
    let (st_bad, _) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{}/resolve", turn2.as_str()),
        serde_json::json!({"state": "succeeded", "reason": "nope"}),
    );
    assert_eq!(st_bad, 400);

    // Gueltige Aufloesung -> 200
    let (st_ok, resolved) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{}/resolve", turn2.as_str()),
        serde_json::json!({"state": "cancelled-by-operator", "reason": "test resolve"}),
    );
    assert_eq!(st_ok, 200);
    assert_eq!(resolved["state"], "cancelled-by-operator");

    // Zweites Aufloesen -> 409
    let (st_dup, _) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{}/resolve", turn2.as_str()),
        serde_json::json!({"state": "tombstoned", "reason": "again"}),
    );
    assert_eq!(st_dup, 409);

    let nach = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}", turn2.as_str()),
    ));
    assert_eq!(nach["state"], "cancelled-by-operator");
    assert_eq!(nach["resumable"], true);

    // Fortsetzung nach Aufloesung nutzt Kontext-Bruecke (--prompt-stdin, kein --resume).
    let (st_fu, fu) = post_status(
        &server,
        &cookie,
        &format!("/api/runs/{}/follow-up", turn2.as_str()),
        serde_json::json!({"prompt": "Und wie geht es weiter?"}),
    );
    assert_eq!(st_fu, 202, "{fu}");
    let args = fs::read_to_string(&args_log).expect("args_log");
    assert!(args.lines().any(|z| z == "--prompt-stdin"), "{args}");
    assert!(!args.lines().any(|z| z == "--resume"), "{args}");

    // UI aktualisiert den Laufzustand direkt ohne Reload und verhindert Klick-Ueberlagerung.
    let app_js = include_str!("../../src/web/app.js");
    let fn_start = app_js
        .find("async function folgeAufloesen()")
        .expect("folgeAufloesen");
    let fn_slice = &app_js[fn_start..(fn_start + 1200).min(app_js.len())];
    assert!(
        fn_slice.contains("r.fertig = false"),
        "folgeAufloesen muss r.fertig zuruecksetzen"
    );
    assert!(
        fn_slice.contains("baueAnsicht();"),
        "folgeAufloesen muss baueAnsicht() direkt aufrufen"
    );
    let views_css = include_str!("../../src/web/css/views.css");
    let grund_start = views_css
        .find(".folge-grundzeile {")
        .expect(".folge-grundzeile");
    let grund_end = views_css[grund_start..].find('}').expect("ende");
    let grund_block = &views_css[grund_start..grund_start + grund_end];
    assert!(
        grund_block.contains("z-index: 5;"),
        ".folge-grundzeile muss ueber .saison-steuerung liegen: {grund_block}"
    );
    let t_start = views_css
        .find(".t-leiste .feld-info {")
        .expect(".t-leiste .feld-info");
    let t_end = views_css[t_start..].find('}').expect("ende");
    let t_block = &views_css[t_start..t_start + t_end];
    assert!(
        t_block.contains("white-space: nowrap;"),
        ".t-leiste .feld-info darf nicht mitten im Wort umbrechen: {t_block}"
    );

    server.stoppen();
}

#[test]
fn cpop_befehl_und_app_formatierung_regressionen() {
    let views_css = include_str!("../../src/web/css/views.css");
    let components_css = include_str!("../../src/web/css/components.css");
    let app_js = include_str!("../../src/web/app.js");

    let block = |css: &str, selector: &str| -> String {
        let start = css
            .find(selector)
            .unwrap_or_else(|| panic!("missing selector {selector}"));
        let end = css[start..].find('}').expect("closing brace");
        css[start..start + end].to_owned()
    };

    // Slash popover uses a single full-width column so commands never wrap char-by-char.
    let befehl_opt = block(views_css, ".cpop-befehl .cpop-opt {");
    assert!(
        befehl_opt.contains("grid-template-columns: minmax(0, 1fr);"),
        "{befehl_opt}"
    );
    let cmd = block(views_css, ".cpop-cmd {");
    assert!(cmd.contains("white-space: nowrap;"), "{cmd}");
    assert!(cmd.contains("flex-shrink: 0;"), "{cmd}");

    // Group header uppercase/bold styling must stay scoped to .cpop-befehl.
    assert!(
        !views_css.contains("\n.cpop-gruppe {"),
        "bare .cpop-gruppe rule must not leak typography to other popovers"
    );
    let befehl_gruppe = block(views_css, ".cpop-befehl .cpop-gruppe {");
    assert!(
        befehl_gruppe.contains("text-transform: uppercase;"),
        "{befehl_gruppe}"
    );

    // Add (+) menu drops the unused checkmark column.
    let plus_opt = block(views_css, ".cpop-plus .cpop-opt {");
    assert!(
        plus_opt.contains("grid-template-columns: minmax(0, 1fr);"),
        "{plus_opt}"
    );
    let plus_haken = block(views_css, ".cpop-plus .cpop-haken {");
    assert!(plus_haken.contains("display: none;"), "{plus_haken}");

    // Only the chevron icon rotates on expanded sidebar group headers.
    assert!(
        !views_css.contains(".gruppe-knopf[aria-expanded=\"true\"] .ico {"),
        "bare .gruppe-knopf .ico rotation would twist workspace icons sideways"
    );
    assert!(
        views_css.contains(".gruppe-knopf[aria-expanded=\"true\"] [data-f=\"ikone\"] .ico {"),
        "chevron slot selector missing"
    );

    // User bubble reference button aligns cleanly to the start edge.
    let verweis = block(views_css, ".nachricht.auftrag > [data-f=\"verweis\"] {");
    assert!(verweis.contains("justify-self: start;"), "{verweis}");

    // Command palette fills the full dialog width under display: flex.
    let palette = block(components_css, ".palette-rahmen {");
    assert!(palette.contains("flex: 1 1 auto;"), "{palette}");
    assert!(palette.contains("width: 100%;"), "{palette}");

    // befehlPopRender uses localized Action badge key.
    assert!(
        app_js.contains("tr(\"settings.desktop.col_action\", \"Action\")"),
        "befehlPopRender must localize Action badge"
    );
}
