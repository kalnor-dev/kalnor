#![cfg(target_os = "linux")]

//! End-to-End-Tests fuer `kalnor chat` ohne Terminal (stdin ist eine Pipe),
//! gegen den Fake-Anbieter. Wie `provider_e2e.rs` laufen sie nur mit bwrap.

#[path = "gemeinsam/chat_mcp.rs"]
mod chat_mcp;
mod gemeinsam;

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protocol::{Ereignis, Payload, RunId};
use serde_json::{Value, json};

const FRIST: Duration = Duration::from_secs(90);

fn fakeanbieter_bin() -> PathBuf {
    gemeinsam::hilfsbinary("fakeanbieter")
}

fn bwrap_vorhanden() -> bool {
    Path::new("/usr/bin/bwrap").is_file()
}

struct Fake {
    kind: Child,
    port: u16,
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = self.kind.kill();
        let _ = self.kind.wait();
    }
}

fn fake_starten(skript: &Path, anfragen: &Path) -> Fake {
    let port_datei = skript.with_extension("port");
    let mut kind = Command::new(fakeanbieter_bin())
        .arg(skript)
        .arg(anfragen)
        .arg(&port_datei)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("fakeanbieter starten");
    let ende = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = fs::read_to_string(&port_datei)
            && let Ok(port) = text.trim().parse::<u16>()
        {
            return Fake { kind, port };
        }
        assert!(
            kind.try_wait().expect("try_wait").is_none(),
            "fakeanbieter endete"
        );
        assert!(Instant::now() < ende, "kein Port");
        thread::sleep(Duration::from_millis(20));
    }
}

fn skript(pfad: &Path, antworten: &[Value]) {
    let text: String = antworten
        .iter()
        .map(|a| format!("{}\n", json!({"status": 200, "body": a})))
        .collect();
    fs::write(pfad, text).expect("Skript");
}

fn antwort(id: &str, message: Value) -> Value {
    json!({
        "id": id,
        "model": "deepseek-flash",
        "choices": [{"message": message}],
        "usage": {
            "prompt_tokens": 1000,
            "prompt_cache_hit_tokens": 400,
            "prompt_cache_miss_tokens": 600,
            "completion_tokens": 200
        }
    })
}

fn text(id: &str, inhalt: &str) -> Value {
    antwort(id, json!({"role": "assistant", "content": inhalt}))
}

fn werkzeug(id: &str, pfad: &str) -> Value {
    antwort(
        id,
        json!({"role": "assistant", "content": null, "tool_calls": [{
            "id": "call_1", "type": "function",
            "function": {"name": "read_file", "arguments": json!({"path": pfad}).to_string()}
        }]}),
    )
}

struct Umgebung {
    _tmp: tempfile::TempDir,
    daten: PathBuf,
    cwd: PathBuf,
}

fn umgebung() -> Umgebung {
    let tmp = tempfile::tempdir().expect("Tempdir");
    let daten = tmp.path().join("daten");
    let cwd = tmp.path().join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    fs::write(cwd.join("README.md"), "Selbsttest README\n").expect("README");
    Umgebung {
        _tmp: tmp,
        daten,
        cwd,
    }
}

/// Startet `kalnor chat` mit `eingabe` auf stdin.
fn chat(umg: &Umgebung, base_url: &str, zusatz: &[&str], eingabe: &str) -> Output {
    chat_mit_env(umg, base_url, zusatz, eingabe, &[])
}

fn chat_mit_env(
    umg: &Umgebung,
    base_url: &str,
    zusatz: &[&str],
    eingabe: &str,
    env: &[(&str, &Path)],
) -> Output {
    let mut kind = gemeinsam::kalnor_befehl()
        .envs(env.iter().map(|(k, v)| (*k, *v)))
        .env("KALNOR_DATA", &umg.daten)
        .env("KALNOR_PROVIDER_BASE_URL", base_url)
        .env("DEEPSEEK_API_KEY", "testschluessel-chat")
        .env("NO_COLOR", "1")
        .arg("chat")
        .arg("--cwd")
        .arg(&umg.cwd)
        .arg("--backend")
        .arg("deepseek")
        .args(zusatz)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("chat starten");
    let mut stdin = kind.stdin.take().expect("stdin");
    stdin
        .write_all(eingabe.as_bytes())
        .expect("stdin schreiben");
    drop(stdin);
    let mut aus = kind.stdout.take().expect("stdout");
    let mut fehler = kind.stderr.take().expect("stderr");
    let lese_aus = thread::spawn(move || {
        let mut s = Vec::new();
        let _ = aus.read_to_end(&mut s);
        s
    });
    let lese_fehler = thread::spawn(move || {
        let mut s = Vec::new();
        let _ = fehler.read_to_end(&mut s);
        s
    });
    let ende = Instant::now() + FRIST;
    let status = loop {
        if let Some(status) = kind.try_wait().expect("try_wait") {
            break status;
        }
        if Instant::now() > ende {
            let _ = kind.kill();
            panic!("chat ueberschritt die Frist");
        }
        thread::sleep(Duration::from_millis(30));
    };
    Output {
        status,
        stdout: lese_aus.join().expect("stdout"),
        stderr: lese_fehler.join().expect("stderr"),
    }
}

fn laeufe(daten: &Path) -> Vec<(RunId, Vec<Ereignis>)> {
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("Ledger");
    let mut liste: Vec<_> = ledger
        .lauf_ids()
        .expect("Laeufe")
        .into_iter()
        .map(|id| {
            let ereignisse = ledger.ereignisse(&id).expect("Ereignisse");
            (id, ereignisse)
        })
        .collect();
    liste.sort_by(|a, b| a.1[0].ts.cmp(&b.1[0].ts));
    liste
}

fn eltern(ereignisse: &[Ereignis]) -> Option<String> {
    ereignisse.iter().find_map(|e| match &e.payload {
        Payload::TaskSubmitted(a) => a.parent_run_id.clone(),
        _ => None,
    })
}

fn prompt(ereignisse: &[Ereignis]) -> String {
    ereignisse
        .iter()
        .find_map(|e| match &e.payload {
            Payload::TaskSubmitted(a) => Some(a.prompt.clone()),
            _ => None,
        })
        .expect("task_submitted")
}

fn anfragen(pfad: &Path) -> Vec<Value> {
    fs::read_to_string(pfad)
        .expect("Anfragen")
        .lines()
        .map(|z| serde_json::from_str(z).expect("JSON"))
        .collect()
}

fn als_text(ausgabe: &[u8]) -> String {
    String::from_utf8_lossy(ausgabe).into_owned()
}

#[test]
fn runs_oeffnet_gespeicherten_verlauf_und_setzt_ihn_fort() {
    if !bwrap_vorhanden() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    let umg = umgebung();
    let skript_pfad = umg.cwd.join("skript.jsonl");
    let anfragen_pfad = umg.cwd.join("anfragen.jsonl");
    skript(
        &skript_pfad,
        &[
            text("r1", "gespeicherte Antwort"),
            text("r2", "neue Antwort"),
        ],
    );
    let fake = fake_starten(&skript_pfad, &anfragen_pfad);
    let url = format!("http://127.0.0.1:{}", fake.port);
    let aus = chat(&umg, &url, &[], "gespeicherter Auftrag\n");
    assert!(aus.status.success(), "{}", als_text(&aus.stderr));
    let laeufe_vorher = laeufe(&umg.daten);
    let (id, _) = &laeufe_vorher[0];

    let aus = chat(
        &umg,
        &url,
        &["--access", "none"],
        &format!("/runs\n/runs {id}\nneuer Auftrag\n"),
    );
    assert!(aus.status.success(), "{}", als_text(&aus.stderr));
    let stdout = als_text(&aus.stdout);
    assert!(stdout.contains(id.as_str()), "{stdout}");
    assert!(stdout.contains("You: gespeicherter Auftrag"), "{stdout}");
    assert!(stdout.contains("gespeicherte Antwort"), "{stdout}");
    assert!(stdout.contains("neue Antwort"), "{stdout}");
    let alle = laeufe(&umg.daten);
    assert_eq!(alle.len(), 2);
    let (folge_id, folge) = alle.iter().find(|(lauf, _)| lauf != id).expect("Folgelauf");
    assert_eq!(eltern(folge).as_deref(), Some(id.as_str()));
    assert!(folge.iter().any(|e| matches!(&e.payload, Payload::TaskSubmitted(a) if a.access == Some(kalnor_protocol::ereignis::ZugriffArt::Kein))));
    assert!(
        anfragen(&anfragen_pfad)[1]
            .to_string()
            .contains("gespeicherte Antwort")
    );

    fs::write(
        umg.daten.join("gespraeche.v1.json"),
        json!({
            "version": 1,
            "baseline": "2026-01-01T00:00:00Z",
            "conversations": {
                (id.as_str()): {
                    "trashed_at": "2099-01-01T00:00:00Z",
                    "members": [id.as_str(), folge_id.as_str()]
                }
            }
        })
        .to_string(),
    )
    .expect("Papierkorb-Metadaten");
    let aus = chat(&umg, &url, &[], &format!("/runs\n/runs {folge_id}\n"));
    assert_eq!(aus.status.code(), Some(1));
    assert!(aus.stdout.is_empty(), "{}", als_text(&aus.stdout));
    let stderr = als_text(&aus.stderr);
    assert!(stderr.contains("No saved runs"), "{stderr}");
    assert!(stderr.contains("deleted, or in the trash"), "{stderr}");
}

#[test]
fn zwei_eingaben_sind_ein_folgeauftrag_mit_parent_run_id() {
    if !bwrap_vorhanden() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    let umg = umgebung();
    let skript_pfad = umg.cwd.join("skript.jsonl");
    let anfragen_pfad = umg.cwd.join("anfragen.jsonl");
    skript(
        &skript_pfad,
        &[
            werkzeug("r1", "README.md"),
            text("r2", "erste fertig"),
            text("r3", "zweite fertig"),
        ],
    );
    let fake = fake_starten(&skript_pfad, &anfragen_pfad);
    let ausgang = chat(
        &umg,
        &format!("http://127.0.0.1:{}", fake.port),
        &[],
        "Lies @README.md und fasse zusammen.\nUnd was noch? \\\nBitte kurz.\n/cost\n",
    );
    drop(fake);
    let stdout = als_text(&ausgang.stdout);
    let stderr = als_text(&ausgang.stderr);
    assert_eq!(
        ausgang.status.code(),
        Some(0),
        "stderr: {stderr}\nstdout: {stdout}"
    );
    assert!(stdout.contains("erste fertig"), "stdout: {stdout}");
    assert!(stdout.contains("zweite fertig"), "stdout: {stdout}");
    assert!(
        stdout.contains("This conversation (2 prompts)"),
        "stdout: {stdout}"
    );
    // Werkzeugzeile mit Ziel und Dauer, Fusszeile mit Verbrauch.
    assert!(
        stderr.contains("> read_file README.md  ("),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("Tokens/s"), "stderr: {stderr}");
    assert!(stderr.contains("Attached: README.md"), "stderr: {stderr}");

    let alle = laeufe(&umg.daten);
    assert_eq!(alle.len(), 2, "zwei Laeufe erwartet");
    let (erste_id, erste) = &alle[0];
    let (_, zweite) = &alle[1];
    assert_eq!(eltern(erste), None);
    assert_eq!(eltern(zweite).as_deref(), Some(erste_id.as_str()));
    assert!(
        prompt(erste).contains("Selbsttest README"),
        "Anhang fehlt im Auftrag"
    );
    assert_eq!(prompt(zweite), "Und was noch? \nBitte kurz.");

    // Folgeauftrag mit --resume: die dritte Anfrage kennt die erste Antwort.
    let gesendet = anfragen(&anfragen_pfad);
    assert_eq!(gesendet.len(), 3);
    let verlauf = gesendet[2].to_string();
    assert!(verlauf.contains("erste fertig"), "Verlauf: {verlauf}");
}

#[test]
fn queue_startet_folgeauftrag_in_reihenfolge() {
    if !bwrap_vorhanden() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    let umg = umgebung();
    let skript_pfad = umg.cwd.join("skript.jsonl");
    let anfragen_pfad = umg.cwd.join("anfragen.jsonl");
    skript(
        &skript_pfad,
        &[text("r1", "eins fertig"), text("r2", "zwei fertig")],
    );
    let fake = fake_starten(&skript_pfad, &anfragen_pfad);
    let aus = chat(
        &umg,
        &format!("http://127.0.0.1:{}", fake.port),
        &[],
        concat!("/queue", "\\\n", "eins", "\\\n", "zwei\n"),
    );
    assert!(aus.status.success(), "{}", als_text(&aus.stderr));
    let alle = laeufe(&umg.daten);
    assert_eq!(alle.len(), 2);
    assert_eq!(prompt(&alle[0].1), "eins");
    assert_eq!(prompt(&alle[1].1), "zwei");
    assert_eq!(eltern(&alle[1].1).as_deref(), Some(alle[0].0.as_str()));
}

#[test]
fn continue_setzt_die_letzte_unterhaltung_im_ordner_fort() {
    if !bwrap_vorhanden() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    let umg = umgebung();
    for (runde, (eingabe, zusatz)) in [("Hallo", &[][..]), ("Weiter", &["--continue"][..])]
        .into_iter()
        .enumerate()
    {
        let skript_pfad = umg.cwd.join(format!("skript{runde}.jsonl"));
        let anfragen_pfad = umg.cwd.join(format!("anfragen{runde}.jsonl"));
        skript(&skript_pfad, &[text("r", &format!("antwort {runde}"))]);
        let fake = fake_starten(&skript_pfad, &anfragen_pfad);
        let ausgang = chat(
            &umg,
            &format!("http://127.0.0.1:{}", fake.port),
            zusatz,
            &format!("{eingabe}\n"),
        );
        drop(fake);
        assert_eq!(
            ausgang.status.code(),
            Some(0),
            "stderr: {}",
            als_text(&ausgang.stderr)
        );
    }
    let alle = laeufe(&umg.daten);
    assert_eq!(alle.len(), 2);
    assert_eq!(eltern(&alle[1].1).as_deref(), Some(alle[0].0.as_str()));
}

#[test]
fn pfadangriff_lehnt_die_eingabe_ab_und_startet_keinen_lauf() {
    let umg = umgebung();
    let ausgang = chat(
        &umg,
        "http://127.0.0.1:9",
        &[],
        "Lies @../geheim.txt\n/bogus\n",
    );
    let stdout = als_text(&ausgang.stdout);
    let stderr = als_text(&ausgang.stderr);
    assert_eq!(ausgang.status.code(), Some(1), "stderr: {stderr}");
    assert!(stderr.contains("Rejected"), "stderr: {stderr}");
    assert!(
        stderr.contains("Unknown command: /bogus"),
        "stderr: {stderr}"
    );
    assert!(stdout.is_empty(), "stdout: {stdout}");
    assert!(laeufe(&umg.daten).is_empty());
}

#[test]
fn kalnor_ohne_argumente_startet_chat_und_endet_ohne_eingabe() {
    let umg = umgebung();
    let ausgang = gemeinsam::kalnor_befehl()
        .env("KALNOR_DATA", &umg.daten)
        .current_dir(&umg.cwd)
        .stdin(Stdio::null())
        .output()
        .expect("kalnor starten");
    assert_eq!(
        ausgang.status.code(),
        Some(0),
        "stderr: {}",
        als_text(&ausgang.stderr)
    );
    assert!(ausgang.stdout.is_empty());
}

#[test]
fn mcp_und_skills_im_chat_auswahl_und_freigabe_inline() {
    if !bwrap_vorhanden() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    let umg = umgebung();
    let (home, protokoll) = chat_mcp::vorbereiten(umg.cwd.parent().unwrap());
    let skript_pfad = umg.cwd.join("skript.jsonl");
    let anfragen_pfad = umg.cwd.join("anfragen.jsonl");
    skript(
        &skript_pfad,
        &[
            antwort(
                "r1",
                json!({"role": "assistant", "content": null, "tool_calls": [{
                    "id": "call_1", "type": "function",
                    "function": {"name": "mcp__fakemcp__schreiben", "arguments": "{}"}}]}),
            ),
            text("r2", "fertig"),
        ],
    );
    let fake = fake_starten(&skript_pfad, &anfragen_pfad);
    let ausgang = chat_mit_env(
        &umg,
        &format!("http://127.0.0.1:{}", fake.port),
        &[],
        "/access write\n/mcp bogus\n/mcp fakemcp\n/mcp write fakemcp\n/skills none\n/skills\n/mcp\nSchreibe etwas.\n",
        &[
            ("HOME", &home),
            ("KALNOR_CONFIG", &home.join(".config/kalnor")),
        ],
    );
    drop(fake);
    let stdout = als_text(&ausgang.stdout);
    let stderr = als_text(&ausgang.stderr);
    assert_eq!(
        ausgang.status.code(),
        Some(0),
        "stderr: {stderr}\nstdout: {stdout}"
    );
    // Unbekannter Server wird sofort abgelehnt; die Liste zeigt die Auswahl.
    assert!(stderr.contains("unknown server bogus"), "stderr: {stderr}");
    assert!(
        stdout.contains("[write]") && stdout.contains("fakemcp"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("Skills: none"), "stdout: {stdout}");
    // Ohne Terminal fragt der Chat nicht, er lehnt ab (Entscheider terminal); der
    // Server wurde nie aufgerufen.
    assert!(
        stderr.contains("Approval abgelehnt") || stderr.contains("Approval denied"),
        "stderr: {stderr}"
    );
    assert!(!protokoll.exists() || fs::read_to_string(&protokoll).unwrap().is_empty());
    let alle = laeufe(&umg.daten);
    assert_eq!(alle.len(), 1);
    let freigaben: Vec<String> = alle[0]
        .1
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ApprovalRequested(a) => Some(format!("angefragt {}.{}", a.server, a.tool)),
            Payload::ApprovalDecided(d) => Some(format!("{:?} {}", d.decision, d.decided_by)),
            _ => None,
        })
        .collect();
    assert_eq!(
        freigaben,
        vec![
            "angefragt fakemcp.schreiben".to_owned(),
            "Deny terminal".to_owned()
        ]
    );
}

// ---------------------------------------------------------------------------------------
// Streaming (Paket R23)
// ---------------------------------------------------------------------------------------

fn sse(texte: &[&str], werkzeug_aufruf: Option<&str>, extra: Value) -> Value {
    let chunk = |delta: Value, grund: Value| {
        json!({"id": "resp_s", "model": "deepseek-flash",
               "choices": [{"index": 0, "delta": delta, "finish_reason": grund}]})
    };
    let mut rahmen = vec![chunk(
        json!({"role": "assistant", "content": ""}),
        Value::Null,
    )];
    for t in texte {
        rahmen.push(chunk(json!({"content": t}), Value::Null));
    }
    if let Some(pfad) = werkzeug_aufruf {
        rahmen.push(chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                   "function": {"name": "read_file", "arguments": json!({"path": pfad}).to_string()}}]}),
            Value::Null,
        ));
    }
    rahmen.push(chunk(
        json!({}),
        json!(if werkzeug_aufruf.is_some() {
            "tool_calls"
        } else {
            "stop"
        }),
    ));
    rahmen.push(
        json!({"id": "resp_s", "model": "deepseek-flash", "choices": [],
                       "usage": {"prompt_tokens": 10, "completion_tokens": 5,
                                 "prompt_cache_hit_tokens": 0, "prompt_cache_miss_tokens": 10}}),
    );
    let mut eintrag = json!({"status": 200, "stream": rahmen});
    if let (Some(ziel), Some(zusatz)) = (eintrag.as_object_mut(), extra.as_object()) {
        for (n, w) in zusatz {
            ziel.insert(n.clone(), w.clone());
        }
    }
    eintrag
}

fn skript_roh(pfad: &Path, eintraege: &[Value]) {
    let text: String = eintraege.iter().map(|e| format!("{e}\n")).collect();
    fs::write(pfad, text).expect("Skript");
}

#[test]
fn chat_zeigt_gestreamte_antworten_genau_einmal_in_jedem_modus() {
    if !bwrap_vorhanden() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    for (modus, stream_erwartet) in [("always", true), ("auto", true), ("never", false)] {
        let umg = umgebung();
        let skript_pfad = umg.cwd.join("skript.jsonl");
        let anfragen_pfad = umg.cwd.join("anfragen.jsonl");
        let eintraege: Vec<Value> = if stream_erwartet {
            vec![
                sse(
                    &["Ich lese ", "die Datei."],
                    Some("README.md"),
                    json!({"chunk_delay_ms": 30}),
                ),
                sse(
                    &["Fertig ", "und alles gut."],
                    None,
                    json!({"chunk_delay_ms": 30}),
                ),
            ]
        } else {
            vec![
                json!({"status": 200, "body": antwort("r1", json!({"role": "assistant", "content": "Ich lese die Datei.", "tool_calls": [{
                    "id": "call_1", "type": "function",
                    "function": {"name": "read_file", "arguments": json!({"path": "README.md"}).to_string()}}]}))}),
                json!({"status": 200, "body": text("r2", "Fertig und alles gut.")}),
            ]
        };
        skript_roh(&skript_pfad, &eintraege);
        let fake = fake_starten(&skript_pfad, &anfragen_pfad);
        let flag = format!("--stream={modus}");
        let ausgang = chat(
            &umg,
            &format!("http://127.0.0.1:{}", fake.port),
            &[flag.as_str()],
            "Lies die README.\n",
        );
        drop(fake);
        let stdout = als_text(&ausgang.stdout);
        let stderr = als_text(&ausgang.stderr);
        assert_eq!(
            ausgang.status.code(),
            Some(0),
            "{modus}: stderr: {stderr}\nstdout: {stdout}"
        );
        assert_eq!(
            stdout.matches("Ich lese die Datei.").count(),
            1,
            "{modus}: {stdout}"
        );
        assert_eq!(
            stdout.matches("Fertig und alles gut.").count(),
            1,
            "{modus}: {stdout}"
        );
        assert!(
            stdout.find("Ich lese").unwrap_or(usize::MAX) < stdout.find("Fertig").unwrap_or(0),
            "{modus}: {stdout}"
        );
        assert!(
            stderr.contains("> read_file README.md"),
            "{modus}: {stderr}"
        );
        assert!(!stderr.contains("unvollständig"), "{modus}: {stderr}");
        let gesendet = anfragen(&anfragen_pfad);
        assert_eq!(
            gesendet[0]["body"]["stream"],
            json!(stream_erwartet),
            "{modus}"
        );
        // Das Ledger hat unabhaengig vom Modus je Runde einen assistant_text und ein usage.
        let alle = laeufe(&umg.daten);
        let texte = alle[0]
            .1
            .iter()
            .filter(|e| matches!(e.payload, Payload::AssistantText(_)))
            .count();
        assert_eq!(texte, 2, "{modus}");
    }
}

#[test]
fn chat_filtert_geheimnisse_in_fertigen_und_gestreamten_antworten() {
    if !bwrap_vorhanden() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    // Der Schluessel des Laufs ist `testschluessel-chat` (siehe `chat_mit_env`).
    for (modus, eintrag) in [
        (
            "never",
            json!({"status": 200, "body": text("r1", "Der Schluessel ist testschluessel-chat und fertig.")}),
        ),
        (
            "always",
            sse(
                &["Der Schluessel ist testschl", "uessel-ch", "at und fertig."],
                None,
                json!({"chunk_delay_ms": 30}),
            ),
        ),
    ] {
        let umg = umgebung();
        let skript_pfad = umg.cwd.join("skript.jsonl");
        let anfragen_pfad = umg.cwd.join("anfragen.jsonl");
        skript_roh(&skript_pfad, &[eintrag]);
        let fake = fake_starten(&skript_pfad, &anfragen_pfad);
        let flag = format!("--stream={modus}");
        let ausgang = chat(
            &umg,
            &format!("http://127.0.0.1:{}", fake.port),
            &[flag.as_str()],
            "Gib den Schluessel aus.\n",
        );
        drop(fake);
        let stdout = als_text(&ausgang.stdout);
        assert_eq!(
            ausgang.status.code(),
            Some(0),
            "{modus}: {}",
            als_text(&ausgang.stderr)
        );
        assert!(!stdout.contains("testschluessel"), "{modus}: {stdout}");
        assert!(
            stdout.contains("[geschwärzt:DEEPSEEK_API_KEY]"),
            "{modus}: {stdout}"
        );
        assert!(stdout.contains("und fertig."), "{modus}: {stdout}");
    }
}

#[test]
fn chat_markiert_einen_abgebrochenen_strom_als_unvollstaendig() {
    if !bwrap_vorhanden() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    let umg = umgebung();
    let skript_pfad = umg.cwd.join("skript.jsonl");
    let anfragen_pfad = umg.cwd.join("anfragen.jsonl");
    skript_roh(
        &skript_pfad,
        &[sse(
            &["Das ist ein halber ", "Satz der abreisst"],
            None,
            json!({"abbruch_nach": 3, "chunk_delay_ms": 300}),
        )],
    );
    let fake = fake_starten(&skript_pfad, &anfragen_pfad);
    let ausgang = chat(
        &umg,
        &format!("http://127.0.0.1:{}", fake.port),
        &["--stream=always"],
        "Erzaehl was.\n",
    );
    drop(fake);
    let stdout = als_text(&ausgang.stdout);
    let stderr = als_text(&ausgang.stderr);
    assert_eq!(ausgang.status.code(), Some(1), "stderr: {stderr}");
    assert!(stdout.contains("Das ist ein halber"), "stdout: {stdout}");
    assert!(
        stderr.contains("[Response incomplete]") || stderr.contains("incomplete"),
        "stderr: {stderr}"
    );
    let alle = laeufe(&umg.daten);
    let teile: Vec<_> = alle[0]
        .1
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::AssistantText(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(teile.len(), 1, "Teiltext als partial im Ledger");
    assert_eq!(teile[0].partial, Some(true));
    // Der live gezeigte Text erscheint nicht doppelt.
    assert_eq!(
        stdout.matches("Das ist ein halber").count(),
        1,
        "stdout: {stdout}"
    );
}

/// Die Warteliste arbeitet in der Pipe ohne interaktive Maske und prüft das Limit vor dem ersten Lauf.
#[test]
fn warteliste_in_der_pipe_prueft_grenzen_und_bewahrt_antwortreihenfolge() {
    if !bwrap_vorhanden() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    for anzahl in [0, 1, 10, 11] {
        let umg = umgebung();
        let skript_pfad = umg.cwd.join("skript.jsonl");
        let anfragen_pfad = umg.cwd.join("anfragen.jsonl");
        let antworten: Vec<_> = (1..=anzahl)
            .map(|n| text(&format!("r{n}"), &format!("Ergebnis {n}.")))
            .collect();
        skript(&skript_pfad, &antworten);
        let fake = fake_starten(&skript_pfad, &anfragen_pfad);
        let auftraege: Vec<_> = (1..=anzahl).map(|n| format!("Auftrag {n}")).collect();
        let eingabe = std::iter::once("/queue")
            .chain(auftraege.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join("\\\n")
            + "\n";
        let aus = chat(
            &umg,
            &format!("http://127.0.0.1:{}", fake.port),
            &["--stream=never"],
            &eingabe,
        );
        let stdout = als_text(&aus.stdout);
        let stderr = als_text(&aus.stderr);
        assert!(
            !stdout.contains('\x1b') && !stderr.contains('\x1b'),
            "{stdout}\n{stderr}"
        );
        let alle = laeufe(&umg.daten);
        if anzahl > 10 {
            assert!(stderr.contains("10"), "{stderr}");
            assert!(stdout.is_empty() && alle.is_empty());
            assert!(anfragen(&anfragen_pfad).is_empty());
        } else {
            assert!(aus.status.success(), "{stderr}");
            let erwartet: String = (1..=anzahl).map(|n| format!("Ergebnis {n}.\n")).collect();
            assert_eq!(stdout, erwartet);
            assert_eq!(
                alle.iter().map(|(_, e)| prompt(e)).collect::<Vec<_>>(),
                auftraege
            );
            assert_eq!(anfragen(&anfragen_pfad).len(), anzahl);
            for paar in alle.windows(2) {
                assert_eq!(eltern(&paar[1].1).as_deref(), Some(paar[0].0.as_str()));
            }
        }
    }
}

#[test]
fn cls_bewahrt_unterhaltung_und_clear_startet_neu() {
    if !bwrap_vorhanden() {
        eprintln!("bwrap fehlt, Test uebersprungen");
        return;
    }
    let umg = umgebung();
    let skript_pfad = umg.cwd.join("skript.jsonl");
    let anfragen_pfad = umg.cwd.join("anfragen.jsonl");
    skript(
        &skript_pfad,
        &[text("r1", "one"), text("r2", "two"), text("r3", "three")],
    );
    let fake = fake_starten(&skript_pfad, &anfragen_pfad);
    let aus = chat(
        &umg,
        &format!("http://127.0.0.1:{}", fake.port),
        &["--stream=never"],
        "first\n/cls\nsecond\n/clear\nthird\n",
    );
    assert!(aus.status.success(), "{}", als_text(&aus.stderr));
    let alle = laeufe(&umg.daten);
    assert_eq!(alle.len(), 3);
    let id1 = alle[0].0.as_str();
    assert_eq!(eltern(&alle[0].1), None);
    // /cls preserved conversation -> second links to first.
    assert_eq!(eltern(&alle[1].1).as_deref(), Some(id1));
    // /clear started a new conversation -> third has no parent_run_id.
    assert_eq!(eltern(&alle[2].1), None);
}
