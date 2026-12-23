#![cfg(target_os = "linux")]

//! `kalnor settings` (Einstellungs-Assistent, Paket P2): Lagebild, Hilfe und Schluesselprobe.
//!
//! Alles gegen Fakes: Fake-HTTP-Server auf Loopback statt Anbieter und lokaler Server, ein
//! Skript statt `claude`, temporaere Konfigurations- und Datenordner. Nichts erreicht echte
//! Anbieter, echte lokale Server oder die Anmeldung des Nutzers.

mod gemeinsam;
mod portvergabe;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use gemeinsam::FakeHttp;
use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protokoll::ereignis::{NeuesEreignis, QuotaArt, QuotaBeobachtet};
use kalnor_protokoll::{Payload, RunId};
use serde_json::{Value, json};

const GEHEIM: &str = "kalnor-test-geheim-7f3a";

struct Umfeld {
    _t: tempfile::TempDir,
    daten: PathBuf,
    konfig: PathBuf,
    home: PathBuf,
}

fn umfeld() -> Umfeld {
    let t = tempfile::tempdir().expect("Tempdir");
    let w = fs::canonicalize(t.path()).expect("kanonisch");
    let home = w.join("home");
    let konfig = w.join("konfig");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&konfig).unwrap();
    // Eine unbekannte Datei im Konfigordner: sie darf weder gelesen noch veraendert werden.
    fs::write(konfig.join("fremd.env"), "NICHT_ANFASSEN=1\n").unwrap();
    Umfeld {
        daten: w.join("daten"),
        konfig,
        home,
        _t: t,
    }
}

impl Umfeld {
    fn befehl(&self) -> Command {
        let mut b = gemeinsam::kalnor_befehl();
        b.env("KALNOR_DATA", &self.daten)
            .env("KALNOR_CONFIG", &self.konfig)
            .env("HOME", &self.home)
            // KALNOR_CLAUDE_BIN zeigt ohne Test-Skript ins Leere.
            .env("KALNOR_CLAUDE_BIN", "/nonexistent/kalnor-kein-claude");
        b
    }

    fn settings(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut b = self.befehl();
        b.arg("settings").args(args);
        for (k, v) in env {
            b.env(k, v);
        }
        b.output().expect("kalnor settings")
    }

    fn json(&self, args: &[&str], env: &[(&str, &str)]) -> Value {
        let mut a = vec!["--json"];
        a.extend_from_slice(args);
        let aus = self.settings(&a, env);
        assert!(
            aus.status.success(),
            "{}",
            String::from_utf8_lossy(&aus.stderr)
        );
        serde_json::from_slice(&aus.stdout).expect("JSON")
    }

    /// Schreibt ein ausfuehrbares Skript und gibt seinen Pfad zurueck.
    fn skript(&self, name: &str, text: &str) -> PathBuf {
        let ordner = self.home.join("bin");
        fs::create_dir_all(&ordner).unwrap();
        fs::set_permissions(&ordner, fs::Permissions::from_mode(0o755)).unwrap();
        let pfad = ordner.join(name);
        fs::write(&pfad, text).unwrap();
        fs::set_permissions(&pfad, fs::Permissions::from_mode(0o755)).unwrap();
        pfad
    }
}

/// Alle Dateien unter `wurzel` mit Inhalt (relativ), fuer den Bytegleich-Vergleich.
fn abbild(wurzel: &Path) -> BTreeMap<String, Vec<u8>> {
    fn gehe(w: &Path, d: &Path, aus: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(liste) = fs::read_dir(d) else { return };
        for e in liste.flatten() {
            let p = e.path();
            if p.is_dir() {
                gehe(w, &p, aus);
            } else {
                aus.insert(
                    p.strip_prefix(w).unwrap().to_string_lossy().into_owned(),
                    fs::read(&p).unwrap_or_default(),
                );
            }
        }
    }
    let mut aus = BTreeMap::new();
    gehe(wurzel, wurzel, &mut aus);
    aus
}

fn backend<'a>(j: &'a Value, name: &str) -> &'a Value {
    j["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["backend"] == name)
        .unwrap_or_else(|| panic!("Backend {name} fehlt: {j}"))
}

fn hat_hinweis(j: &Value, code: &str) -> bool {
    j["hints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["code"] == code)
}

fn quota_schreiben(daten: &Path, backend: &str, kind: QuotaArt, values: Value, at: u64) {
    quota_quelle(daten, backend, kind, values, at, "test");
}

fn quota_quelle(daten: &Path, backend: &str, kind: QuotaArt, values: Value, at: u64, quelle: &str) {
    fs::create_dir_all(daten).unwrap();
    let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
    let ereignis = NeuesEreignis {
        schema_version: 0,
        ts: "2026-11-14T12:00:00Z".to_owned(),
        actor_id: "kalnor-quota".to_owned(),
        payload: Payload::QuotaObserved(QuotaBeobachtet {
            backend: backend.to_owned(),
            kind,
            values,
            source: quelle.to_owned(),
            observed_at: at,
        }),
    };
    ledger.anhaengen(&RunId::neu().unwrap(), &ereignis).unwrap();
}

fn jetzt() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

// ---------------------------------------------------------------------------
// Lagebild

#[test]
fn lagebild_ohne_alles_schreibt_nichts_und_nennt_den_weg() {
    let u = umfeld();
    let konfig_vorher = abbild(&u.konfig);
    let j = u.json(&[], &[]);
    let namen: Vec<&str> = j["backends"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["backend"].as_str().unwrap())
        .collect();
    assert_eq!(
        namen,
        ["claude", "codex", "agy", "deepseek", "kimi", "local"]
    );
    assert_eq!(backend(&j, "claude")["state"], "not_found");
    assert_eq!(backend(&j, "claude")["startable"], false);
    assert_eq!(backend(&j, "deepseek")["state"], "missing_key");
    assert_eq!(backend(&j, "deepseek")["key"]["set"], false);
    assert_eq!(
        backend(&j, "deepseek")["next_step"]["cli"],
        "kalnor settings help deepseek"
    );
    let local = backend(&j, "local");
    assert_eq!(local["list_mode"], "env");
    assert_eq!(local["state"], "unreachable");
    for code in [
        "cli_missing",
        "key_missing",
        "local_base_url_override",
        "role_backend_unavailable",
        "no_backend_ready",
    ] {
        assert!(hat_hinweis(&j, code), "{code} fehlt: {j}");
    }
    assert_eq!(j["summary"]["startable"], 0);
    // Rein lesend: weder Datenordner noch Ledger noch Konfiguration veraendert.
    assert!(!u.daten.exists(), "Datenordner wurde angelegt");
    assert_eq!(abbild(&u.konfig), konfig_vorher);
}

#[test]
fn cli_version_wird_gelesen_und_feindlicher_text_bereinigt() {
    let u = umfeld();
    let gut = u.skript("claude", "#!/bin/sh\necho '2.4.1 (Claude Code)'\n");
    let pfad = gut.to_str().unwrap();
    let j = u.json(&["--refresh"], &[("KALNOR_CLAUDE_BIN", pfad)]);
    let claude = backend(&j, "claude");
    assert_eq!(claude["state"], "ready", "{claude}");
    assert_eq!(claude["program"]["version"], "2.4.1");
    assert_eq!(claude["startable"], true);
    assert!(
        claude["text"]
            .as_str()
            .unwrap()
            .contains("claude 2.4.1 gefunden")
    );
    // Weder der Pfad noch das Home stehen im JSON.
    let roh = j.to_string();
    assert!(
        !roh.contains(pfad) && !roh.contains(u.home.to_str().unwrap()),
        "{roh}"
    );
    // Die Textausgabe nennt den Pfad (nur dort).
    let text = String::from_utf8(u.settings(&[], &[("KALNOR_CLAUDE_BIN", pfad)]).stdout).unwrap();
    assert!(text.contains(pfad), "{text}");

    // Feindliche Ausgabe: Escape-Folgen, 10.000 Zeichen. Keine lesbare Version.
    let boese = u.skript(
        "claude",
        "#!/bin/sh\nprintf '\\033]52;c;ZXZpbA==\\007 \\033[2J 1.2.3\\n'\n",
    );
    let j = u.json(
        &["--refresh"],
        &[("KALNOR_CLAUDE_BIN", boese.to_str().unwrap())],
    );
    let claude = backend(&j, "claude");
    assert_eq!(claude["program"]["version"], "1.2.3", "{claude}");
    let aus = u.settings(
        &["--refresh"],
        &[("KALNOR_CLAUDE_BIN", boese.to_str().unwrap())],
    );
    let text = String::from_utf8(aus.stdout).unwrap();
    assert!(
        !text.contains('\u{1b}') && !text.contains('\u{7}'),
        "{text:?}"
    );

    // Eine Ausgabeflut ueber der Grenze wird abgewiesen: gefunden, ohne Version.
    let flut = u.skript(
        "claude",
        "#!/bin/sh\nprintf 'x%.0s' $(seq 1 10000)\necho ' 9.9.9'\n",
    );
    let j = u.json(
        &["--refresh"],
        &[("KALNOR_CLAUDE_BIN", flut.to_str().unwrap())],
    );
    assert_eq!(backend(&j, "claude")["state"], "found", "{j}");
    assert!(backend(&j, "claude")["program"]["version"].is_null());

    // Ausgabe ohne Versionswort: gefunden, ohne Version (nie freier Text).
    let stumm = u.skript("claude", "#!/bin/sh\necho 'Hallo Welt'\n");
    let j = u.json(
        &["--refresh"],
        &[("KALNOR_CLAUDE_BIN", stumm.to_str().unwrap())],
    );
    let claude = backend(&j, "claude");
    assert_eq!(claude["state"], "found");
    assert!(claude["program"]["version"].is_null());
    assert!(hat_hinweis(&j, "cli_version_unknown"));
    assert!(!claude.to_string().contains("Hallo"));
}

#[test]
fn schluessel_erscheint_nirgends_und_der_zustand_kommt_aus_dem_ledger() {
    let u = umfeld();
    let env = [("DEEPSEEK_API_KEY", GEHEIM), ("KIMI_API_KEY", GEHEIM)];
    // Ohne Beobachtung: Schluessel gesetzt, Gueltigkeit unbekannt.
    let j = u.json(&[], &env);
    assert_eq!(backend(&j, "deepseek")["state"], "unknown");
    assert_eq!(backend(&j, "deepseek")["key"]["set"], true);
    assert_eq!(
        backend(&j, "deepseek")["key"]["variable"],
        "DEEPSEEK_API_KEY"
    );
    assert_eq!(backend(&j, "deepseek")["startable"], true);
    // Mit einer gelungenen Guthabenbeobachtung: bereit, Guthaben sichtbar.
    quota_schreiben(
        &u.daten,
        "kimi",
        QuotaArt::Balance,
        json!({"currency": "USD", "available_balance": 12_400_000_u64}),
        jetzt() - 180,
    );
    let j = u.json(&[], &env);
    let kimi = backend(&j, "kimi");
    assert_eq!(kimi["state"], "ready", "{kimi}");
    assert_eq!(kimi["balance"]["amounts"][0]["micro"], 12_400_000_u64);
    let text = kimi["text"].as_str().unwrap();
    assert!(text.contains("Guthaben 12,40 USD"), "{text}");
    // Aktivitaet eines Abo-Backends: spaetere gelungene Beobachtung.
    quota_schreiben(
        &u.daten,
        "claude",
        QuotaArt::Window,
        json!({"windows": [{"window": "five_hour", "status": "allowed", "utilization": 120,
                            "resets_at": jetzt() + 3600, "observed_at": jetzt() - 7200}]}),
        jetzt() - 7200,
    );
    let ledger_vorher = fs::read(u.daten.join("ledger.sqlite")).unwrap();
    let j = u.json(&[], &env);
    assert_eq!(backend(&j, "claude")["activity"]["source"], "ledger");
    assert!(backend(&j, "claude")["activity"]["seen_at"].is_string());
    // Ledger bleibt bytegleich (nur lesend, WAL-frei).
    assert_eq!(
        fs::read(u.daten.join("ledger.sqlite")).unwrap(),
        ledger_vorher
    );

    // Der Testschluessel steht in keiner Ausgabe.
    let mut alle = vec![j.to_string()];
    for args in [
        vec![],
        vec!["help", "deepseek"],
        vec!["help", "deepseek", "--json"],
        vec!["help", "local"],
        vec!["check", "deepseek"],
        vec!["check", "kimi", "--json"],
    ] {
        let aus = u.settings(&args, &env);
        alle.push(String::from_utf8_lossy(&aus.stdout).into_owned());
        alle.push(String::from_utf8_lossy(&aus.stderr).into_owned());
    }
    for text in alle {
        assert!(!text.contains(GEHEIM), "Schluessel in der Ausgabe: {text}");
    }
}

#[test]
fn uebersicht_fragt_nie_einen_anbieter_ab() {
    let u = umfeld();
    let anbieter = FakeHttp::starten(vec![("/", 200, "{}")]);
    let aus = u.settings(
        &["--json"],
        &[
            ("DEEPSEEK_API_KEY", GEHEIM),
            ("KIMI_API_KEY", GEHEIM),
            ("KALNOR_PROVIDER_BASE_URL", &anbieter.url()),
        ],
    );
    assert!(aus.status.success());
    assert!(anbieter.anfragen().is_empty(), "{:?}", anbieter.anfragen());
    assert!(!u.daten.exists());
}

#[test]
fn abgelehnter_schluessel_haelt_bis_zur_gelungenen_beobachtung() {
    let u = umfeld();
    let env = [("DEEPSEEK_API_KEY", GEHEIM)];
    let t = jetzt();
    quota_quelle(
        &u.daten,
        "deepseek",
        QuotaArt::Balance,
        json!({}),
        t - 300,
        "settings_check:key_rejected",
    );
    let j = u.json(&[], &env);
    let ds = backend(&j, "deepseek");
    assert_eq!(ds["state"], "key_rejected", "{ds}");
    // Nicht startbar: nicht in der Zusammenfassung, Rollenhinweis folgt.
    assert_eq!(ds["startable"], false);
    assert!(
        j["hints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| { h["code"] == "role_backend_unavailable" && h["backend"] == "deepseek" }),
        "{j}"
    );
    // Eine juengere fehlgeschlagene Abfrage ohne Kategorie (wie von `laden`) ueberdeckt sie nicht.
    quota_quelle(
        &u.daten,
        "deepseek",
        QuotaArt::Balance,
        json!({}),
        t - 100,
        "unknown",
    );
    let j = u.json(&[], &env);
    assert_eq!(backend(&j, "deepseek")["state"], "key_rejected", "{j}");
    // Eine juengere gelungene Beobachtung hebt sie auf.
    quota_quelle(
        &u.daten,
        "deepseek",
        QuotaArt::Balance,
        json!({"is_available": true, "balances": [{"currency": "USD", "total_balance": 5_000_000_u64,
               "granted_balance": 0, "topped_up_balance": 5_000_000_u64}]}),
        t - 10,
        "/user/balance",
    );
    let j = u.json(&[], &env);
    assert_eq!(backend(&j, "deepseek")["state"], "ready", "{j}");
    assert_eq!(backend(&j, "deepseek")["startable"], true);
    // Eine Probe, die juenger ist als die gelungene Beobachtung, gilt wieder.
    quota_quelle(
        &u.daten,
        "deepseek",
        QuotaArt::Balance,
        json!({}),
        t - 1,
        "settings_check:key_rejected",
    );
    let j = u.json(&[], &env);
    assert_eq!(backend(&j, "deepseek")["state"], "key_rejected", "{j}");
}

#[test]
fn ungueltige_lokale_basis_url_wird_gemeldet() {
    let u = umfeld();
    let j = u.json(
        &[],
        &[("KALNOR_LOCAL_BASE_URL", "http://example.com:11434")],
    );
    let local = backend(&j, "local");
    assert_eq!(local["state"], "invalid", "{local}");
    assert!(hat_hinweis(&j, "config_invalid"));
    assert!(hat_hinweis(&j, "local_base_url_override"));
}

#[test]
fn programmpfad_im_text_ist_fish_quotiert_und_json_form_der_ablehnung_gleich() {
    let u = umfeld();
    let skript = u.skript("claude", "#!/bin/sh\necho '2.4.1'\n");
    let pfad = skript.to_str().unwrap();
    let text = String::from_utf8(u.settings(&[], &[("KALNOR_CLAUDE_BIN", pfad)]).stdout).unwrap();
    assert!(text.contains(&format!("Programm: '{pfad}'")), "{text}");
    // Gemeinsame Form: `code` und `text`; unbekanntes Backend mit eigenem Text.
    let aus = u.settings(&["check", "kimi", "--json"], &[]);
    let j: Value = serde_json::from_slice(&aus.stdout).unwrap();
    assert_eq!(j["code"], "key_missing");
    assert_eq!(j["category"], "key_missing");
    assert!(j["text"].is_string() && j["error"] == j["text"]);
    let aus = u.settings(&["check", "anthropic-api", "--json"], &[]);
    assert_eq!(aus.status.code(), Some(2));
    let j: Value = serde_json::from_slice(&aus.stdout).unwrap();
    assert_eq!(j["code"], "check_not_supported");
    let aus = u.settings(&["check", "nope"], &[]);
    assert_eq!(aus.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&aus.stderr).contains("unbekanntes Backend"));
}

// ---------------------------------------------------------------------------
// Lokale Server

#[test]
fn erkannt_aber_nicht_eingetragen_mit_besitzer_und_plan() {
    let u = umfeld();
    let fake = FakeHttp::starten(vec![(
        "/v1/models",
        200,
        r#"{"data":[{"id":"/home/x/modelle/q.gguf"},{"id":"m\u001b]52;c;ZXZpbA==\u0007x"}]}"#,
    )]);
    let port = fake.port;
    let tote = portvergabe::freier_port();
    fs::write(
        u.konfig.join("local-servers.json"),
        format!(
            r#"{{"version":1,"servers":[{{"name":"ollama","kind":"ollama","base_url":"http://127.0.0.1:{tote}/v1"}}]}}"#
        ),
    )
    .unwrap();
    // Port-Besitzer: ein anderes Konto (UID 1999) lauscht auf dem Fake-Port.
    let proc = u.home.join("proc");
    fs::create_dir_all(&proc).unwrap();
    fs::write(
        proc.join("tcp"),
        format!(
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:{port:04X} 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1999        0 1 1 0 100 0 0 10 0\n"
        ),
    )
    .unwrap();
    fs::write(proc.join("tcp6"), "header\n").unwrap();
    let konfig_vorher = abbild(&u.konfig);
    let env = [
        ("KALNOR_LOCAL_BASE_URL", ""),
        (
            "KALNOR_LOCAL_ERKENNUNG",
            &format!("lmstudio:lmstudio:{port}"),
        ),
        ("KALNOR_PROC_NET", proc.to_str().unwrap()),
    ];
    let j = u.json(&[], &env);
    let local = backend(&j, "local");
    assert_eq!(local["list_mode"], "file");
    // Nichts Genutztes erreichbar, aber ein erkannter Server: Verbesserung, nicht startbar.
    assert_eq!(local["state"], "improvable", "{local}");
    assert_eq!(local["startable"], false);
    let server = local["servers"].as_array().unwrap();
    let erkannt = server
        .iter()
        .find(|s| s["kind"] == "lmstudio")
        .expect("lmstudio");
    assert_eq!(erkannt["origin"], "detected");
    assert_eq!(erkannt["in_use"], false);
    assert_eq!(erkannt["reachable"], true);
    assert_eq!(erkannt["owner"], "other_user");
    assert_eq!(erkannt["port"], port);
    // Modelle nur als Name; kein Pfad, keine Steuerzeichen.
    let modelle = erkannt["models"].as_array().unwrap();
    assert_eq!(modelle[0], "q.gguf");
    assert!(!j.to_string().contains("/home/x"), "{j}");
    assert!(!modelle[1].as_str().unwrap().chars().any(char::is_control));
    for code in [
        "server_unregistered",
        "server_unreachable",
        "port_owner_other",
    ] {
        assert!(hat_hinweis(&j, code), "{code}: {j}");
    }
    let h = j["hints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["code"] == "server_unregistered")
        .unwrap();
    // Eintragen ist ein Plan mit Vorschau, kein kopierter Befehl (P3).
    assert_eq!(h["plan"], "adopt");
    assert_eq!(h["cli"], "kalnor settings adopt");
    assert!(h.get("command").is_none(), "{h}");
    assert_eq!(local["next_step"]["kind"], "plan", "{local}");
    assert_eq!(local["next_step"]["plan_kind"], "adopt");
    // Nur lesend: Datei und Konfigordner bleiben bytegleich, Datenordner entsteht nicht.
    assert_eq!(abbild(&u.konfig), konfig_vorher);
    assert!(!u.daten.exists());
    // Die Textausgabe nennt die UID des fremden Besitzers, das JSON nie.
    let text = String::from_utf8(u.settings(&[], &env).stdout).unwrap();
    assert!(text.contains("UID 1999"), "{text}");
    assert!(!j.to_string().contains("1999"));
}

#[test]
fn ohne_datei_gilt_die_erkennung_und_nichts_ist_nicht_eingetragen() {
    let u = umfeld();
    let fake = FakeHttp::starten(vec![(
        "/api/tags",
        200,
        r#"{"models":[{"name":"qwen3:8b\u001b[2J"},{"name":"llama3:8b"}]}"#,
    )]);
    let port = fake.port;
    let env = [
        ("KALNOR_LOCAL_BASE_URL", ""),
        ("KALNOR_LOCAL_ERKENNUNG", &format!("ollama:ollama:{port}")),
    ];
    let j = u.json(&[], &env);
    let local = backend(&j, "local");
    assert_eq!(local["list_mode"], "detected");
    assert_eq!(local["state"], "ready", "{local}");
    assert_eq!(local["startable"], true);
    let s = &local["servers"][0];
    assert_eq!(s["origin"], "detected");
    assert_eq!(s["in_use"], true);
    assert_eq!(s["model_count"], 2);
    assert!(!hat_hinweis(&j, "server_unregistered"));
    let text = String::from_utf8(u.settings(&[], &env).stdout).unwrap();
    assert!(!text.contains('\u{1b}'), "{text:?}");
}

#[test]
fn ungueltige_serverliste_wird_gemeldet_und_nicht_angefasst() {
    let u = umfeld();
    fs::write(u.konfig.join("local-servers.json"), "{ kaputt").unwrap();
    let vorher = abbild(&u.konfig);
    let j = u.json(&[], &[("KALNOR_LOCAL_BASE_URL", "")]);
    assert_eq!(backend(&j, "local")["state"], "invalid");
    assert!(hat_hinweis(&j, "config_invalid"));
    assert_eq!(abbild(&u.konfig), vorher);
}

// ---------------------------------------------------------------------------
// Hilfe

#[test]
fn hilfe_nennt_schritte_mit_platzhalter_und_lehnt_unbekanntes_ab() {
    let u = umfeld();
    let aus = u.settings(&["help", "deepseek"], &[]);
    assert!(aus.status.success());
    let text = String::from_utf8(aus.stdout).unwrap();
    assert!(
        text.contains("set -gx DEEPSEEK_API_KEY <dein-schlüssel>"),
        "{text}"
    );
    assert!(
        text.contains("export DEEPSEEK_API_KEY=<dein-schlüssel>"),
        "{text}"
    );
    assert!(text.contains("Starte die Arbeitsfläche neu"), "{text}");
    for b in ["claude", "codex", "local", "kimi"] {
        assert!(u.settings(&["help", b], &[]).status.success(), "{b}");
    }
    let j: Value =
        serde_json::from_slice(&u.settings(&["help", "kimi", "--json"], &[]).stdout).expect("JSON");
    assert_eq!(j["backend"], "kimi");
    assert!(j["commands"].as_array().unwrap().len() >= 2);
    let aus = u.settings(&["help", "gibt-es-nicht"], &[]);
    assert_eq!(aus.status.code(), Some(2));
    assert!(!u.daten.exists());
}

// ---------------------------------------------------------------------------
// Schluesselprobe

fn probe(u: &Umfeld, backend: &str, antwort: &FakeHttp, extra: &[(&str, &str)]) -> (i32, Value) {
    let base = format!("{}/v1", antwort.url());
    let mut env = vec![
        ("DEEPSEEK_API_KEY", GEHEIM),
        ("KIMI_API_KEY", GEHEIM),
        ("KALNOR_SETTINGS_CHECK_BASE_URL", base.as_str()),
    ];
    env.extend_from_slice(extra);
    let aus = u.settings(&["check", backend, "--json"], &env);
    let text = String::from_utf8_lossy(&aus.stdout).into_owned();
    assert!(!text.contains(GEHEIM));
    (
        aus.status.code().unwrap(),
        serde_json::from_str(&text).unwrap_or_else(|_| panic!("kein JSON: {text}")),
    )
}

#[test]
fn probe_typisiert_jeden_ausgang_mit_fehlerklasse() {
    let u = umfeld();
    let faelle = [
        (401, "{}", "key_rejected", "auth", 1),
        (403, "{}", "key_rejected", "auth", 1),
        (429, "{}", "rate_limited", "rate_limited", 1),
        (500, "{}", "provider_error", "overloaded", 1),
        (402, "{}", "provider_error", "billing", 1),
    ];
    for (status, body, kategorie, klasse, exit) in faelle {
        let fake = FakeHttp::starten(vec![("/v1/users/me/balance", status, body)]);
        let (code, j) = probe(&u, "kimi", &fake, &[]);
        assert_eq!(j["category"], kategorie, "{status}: {j}");
        assert_eq!(j["failure_class"], klasse, "{status}: {j}");
        assert_eq!(j["http_status"], status);
        assert_eq!(j["ok"], false);
        assert_eq!(code, exit);
        // Genau eine Anfrage, nur an Kimi, mit dem Schluessel nur im Header.
        let anfragen = fake.anfragen();
        assert_eq!(anfragen.len(), 1);
        assert!(anfragen[0].starts_with("GET /v1/users/me/balance "));
    }
    // 200 mit unlesbarer Antwort.
    let fake = FakeHttp::starten(vec![("/v1/users/me/balance", 200, "kein json")]);
    let (code, j) = probe(&u, "kimi", &fake, &[]);
    assert_eq!(
        (j["category"].as_str().unwrap(), code),
        ("invalid_response", 1)
    );
    // Netzfehler: nichts lauscht.
    let tot = portvergabe::freier_port();
    let leer = FakeHttp::starten(vec![]);
    let aus = u.settings(
        &["check", "kimi", "--json"],
        &[
            ("KIMI_API_KEY", GEHEIM),
            (
                "KALNOR_SETTINGS_CHECK_BASE_URL",
                &format!("http://127.0.0.1:{tot}/v1"),
            ),
        ],
    );
    let j: Value = serde_json::from_slice(&aus.stdout).unwrap();
    assert_eq!(j["category"], "network_error");
    assert_eq!(j["failure_class"], "overloaded");
    assert_eq!(aus.status.code(), Some(1));
    assert!(leer.anfragen().is_empty());
    // Erfolg: Exit 0, Guthaben landet im Ledger und danach im Lagebild.
    let fake = FakeHttp::starten(vec![(
        "/v1/users/me/balance",
        200,
        r#"{"data":{"available_balance":2.5,"voucher_balance":1,"cash_balance":1.5}}"#,
    )]);
    let (code, j) = probe(&u, "kimi", &fake, &[]);
    assert_eq!((j["category"].as_str().unwrap(), code), ("ok", 0));
    assert!(j["failure_class"].is_null());
    let lage = u.json(&[], &[("KIMI_API_KEY", GEHEIM)]);
    assert_eq!(backend(&lage, "kimi")["state"], "ready", "{lage}");
    assert_eq!(
        backend(&lage, "kimi")["balance"]["amounts"][0]["micro"],
        2_500_000
    );
    // Ein abgelehnter Schluessel steht danach als key_rejected im Lagebild.
    let fake = FakeHttp::starten(vec![("/v1", 401, "{}")]);
    probe(&u, "kimi", &fake, &[]);
    let lage = u.json(&[], &[("KIMI_API_KEY", GEHEIM)]);
    assert_eq!(backend(&lage, "kimi")["state"], "key_rejected", "{lage}");
    assert!(hat_hinweis(&lage, "key_rejected"));
}

#[test]
fn probe_fragt_genau_ein_backend_ab() {
    let u = umfeld();
    let fake = FakeHttp::starten(vec![(
        "/v1/user/balance",
        200,
        r#"{"is_available":true,"balance_infos":[{"currency":"USD","total_balance":"5.00","granted_balance":"0","topped_up_balance":"5.00"}]}"#,
    )]);
    let (code, j) = probe(&u, "deepseek", &fake, &[]);
    assert_eq!((j["category"].as_str().unwrap(), code), ("ok", 0), "{j}");
    let anfragen = fake.anfragen();
    assert_eq!(anfragen.len(), 1, "{anfragen:?}");
    assert!(
        anfragen[0].starts_with("GET /v1/user/balance "),
        "{anfragen:?}"
    );
}

#[test]
fn probe_ist_bei_jeder_ueberschreibung_gesperrt_und_fragt_nichts_ab() {
    let u = umfeld();
    for (variable, backend, wert) in [
        ("KALNOR_PROVIDER_BASE_URL", "deepseek", None),
        (
            "KALNOR_PROVIDER_BASE_URL",
            "deepseek",
            Some("http://example.invalid"),
        ),
        ("DEEPSEEK_BASE_URL", "deepseek", None),
        ("KIMI_BASE_URL", "kimi", None),
    ] {
        let fake = FakeHttp::starten(vec![("/", 200, "{}")]);
        let url = wert.map_or_else(|| fake.url(), str::to_owned);
        let (code, j) = probe(&u, backend, &fake, &[(variable, &url)]);
        assert_eq!(j["category"], "override_active", "{variable}: {j}");
        assert_eq!(code, 1);
        assert!(
            fake.anfragen().is_empty(),
            "{variable}: {:?}",
            fake.anfragen()
        );
        assert!(
            j["text"].as_str().unwrap().contains("gesperrt"),
            "{variable}: {j}"
        );
    }
    // Das Lagebild nennt nur den Host der Ueberschreibung.
    let fake = FakeHttp::starten(vec![("/", 200, "{}")]);
    let j = u.json(
        &[],
        &[
            ("DEEPSEEK_API_KEY", GEHEIM),
            (
                "DEEPSEEK_BASE_URL",
                "https://nutzer:pw@Fremd.example:8443/geheimer/pfad?x=1",
            ),
        ],
    );
    let ds = backend(&j, "deepseek");
    assert_eq!(ds["key"]["base_url_override"], "fremd.example");
    assert_eq!(ds["check"]["available"], false);
    assert_eq!(ds["check"]["reason"], "override_active");
    assert!(hat_hinweis(&j, "base_url_override"));
    let roh = j.to_string();
    for geheim in ["nutzer", "pw@", "geheimer", ":8443", "x=1"] {
        assert!(!roh.contains(geheim), "{geheim}: {roh}");
    }
    assert!(!ds.to_string().contains("8443"), "8443: {ds}");
    drop(fake);
}

#[test]
fn probe_ohne_schluessel_ohne_unterstuetzung_und_codex() {
    let u = umfeld();
    let aus = u.settings(&["check", "kimi", "--json"], &[]);
    let j: Value = serde_json::from_slice(&aus.stdout).unwrap();
    assert_eq!(
        (j["category"].as_str().unwrap(), aus.status.code()),
        ("key_missing", Some(1))
    );
    // Nicht pruefbare Backends und unbekannte Backends: Bedienfehler (Exit 2).
    assert_eq!(
        u.settings(&["check", "anthropic-api"], &[]).status.code(),
        Some(2)
    );
    assert_eq!(u.settings(&["check", "nope"], &[]).status.code(), Some(2));
    // codex, claude, agy, local: ohne Programm/Server scheitert die Verbindung (Exit 1).
    for backend in ["codex", "claude", "agy", "local"] {
        let aus = u.settings(&["check", backend, "--json"], &[]);
        let j: Value = serde_json::from_slice(&aus.stdout).unwrap();
        assert_eq!(j["category"], "connection_failed", "{backend}: {j}");
        assert_eq!(aus.status.code(), Some(1), "{backend}");
    }
}

// ---------------------------------------------------------------------------
// P4: Hardware

fn hardware_json(u: &Umfeld, args: &[&str], env: &[(&str, &str)]) -> Value {
    let mut a = vec!["hardware", "--json"];
    a.extend_from_slice(args);
    let aus = u.settings(&a, env);
    assert!(
        aus.status.success(),
        "{}",
        String::from_utf8_lossy(&aus.stderr)
    );
    serde_json::from_slice(&aus.stdout).expect("JSON")
}

fn drm_wurzel(u: &Umfeld, karten: &[(&str, &str)]) -> PathBuf {
    let wurzel = u.home.join("drm");
    for (karte, vendor) in karten {
        let d = wurzel.join(karte).join("device");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("vendor"), vendor).unwrap();
    }
    fs::create_dir_all(&wurzel).unwrap();
    wurzel
}

#[test]
fn hardware_zeigt_alle_gpus_mit_treiber_budget_und_ohne_pfade() {
    let u = umfeld();
    let smi = u.skript(
        "nvidia-smi",
        "#!/bin/sh\nprintf '0, NVIDIA GeForce RTX 4070, 12282, 1971, 10311, 620.70.06\\n1, NVIDIA A, B 4000, 20000, 100, 19900, 620.70.06\\n'\n",
    );
    let drm = drm_wurzel(&u, &[("card0", "0x10de\n"), ("card1", "0x10de\n")]);
    let modelle = u.home.join("modelle");
    fs::create_dir_all(modelle.join("manifests")).unwrap();
    let env = [
        ("KALNOR_NVIDIA_SMI", smi.to_str().unwrap()),
        ("KALNOR_DRM_ROOT", drm.to_str().unwrap()),
        ("OLLAMA_MODELS", modelle.to_str().unwrap()),
    ];
    let vorher = (abbild(&u.daten), abbild(&u.konfig));
    let j = hardware_json(&u, &[], &env);
    assert_eq!(j["gpu_status"], "ok");
    let gpus = j["gpus"].as_array().unwrap();
    assert_eq!(gpus.len(), 2, "{j}");
    assert_eq!(gpus[0]["index"], 0);
    assert_eq!(gpus[1]["name"], "NVIDIA A, B 4000");
    assert_eq!(gpus[1]["vram_free_mib"], 19900);
    assert_eq!(gpus[0]["driver"], "620.70.06");
    assert_eq!(gpus[0]["managed_server_running"], false);
    assert!(j["cpu"]["threads"].as_u64().unwrap() >= 1);
    assert!(j["cpu"]["cores"].as_u64().unwrap() >= 1);
    assert!(j["ram"]["total_mib"].as_u64().unwrap() > 0);
    assert_eq!(j["budget"]["gpu"], 0);
    assert_eq!(j["budget"]["vram_for_models_mib"], 10311 - 1536);
    assert_eq!(j["budget"]["buffer_mib"], 1536);
    assert_eq!(j["budget"]["basis"], "free");
    assert!(
        j["budget"]["notes"][0]
            .as_str()
            .unwrap()
            .starts_with("Andere Programme belegen gerade 1,9 GiB")
    );
    assert_eq!(j["storage"][0]["store"], "ollama");
    // JSON ohne Pfade (Ablage nur als Kennung).
    let roh = j.to_string();
    assert!(
        !roh.contains(u.home.to_str().unwrap()) && !roh.contains("modelle"),
        "{roh}"
    );
    // Zweite GPU als Budget.
    let zwei = hardware_json(&u, &["--gpu", "1"], &env);
    assert_eq!(zwei["budget"]["vram_for_models_mib"], 19900 - 1536);
    // Text nennt die Ablage mit Pfad, das JSON nie.
    let text = String::from_utf8(u.settings(&["hardware"], &env).stdout).unwrap();
    assert!(text.contains("GPU 0: NVIDIA GeForce RTX 4070"), "{text}");
    assert!(text.contains("Treiber 620.70.06") && text.contains("Andere Programme"));
    assert!(text.contains(modelle.to_str().unwrap()), "{text}");
    // Nur lesend: Konfig- und Datenordner bleiben unberuehrt.
    assert_eq!((abbild(&u.daten), abbild(&u.konfig)), vorher);
    assert!(!u.daten.exists());
    // Ungueltiger GPU-Index: Bedienfehler.
    assert_eq!(
        u.settings(&["hardware", "--gpu", "16"], &env).status.code(),
        Some(2)
    );
}

#[test]
fn hardware_gpu_status_je_lage() {
    let u = umfeld();
    let nicht_da = "/nicht/da";
    let lage = |karten: &[(&str, &str)], smi: &str| -> Value {
        let drm = drm_wurzel(&u, karten);
        let j = hardware_json(
            &u,
            &[],
            &[
                ("KALNOR_NVIDIA_SMI", smi),
                ("KALNOR_DRM_ROOT", drm.to_str().unwrap()),
            ],
        );
        fs::remove_dir_all(&drm).unwrap();
        j
    };
    let keine = lage(&[], nicht_da);
    assert_eq!(keine["gpu_status"], "none");
    assert!(keine["gpus"].as_array().unwrap().is_empty() && keine["budget"].is_null());
    let ohne_tool = lage(&[("card0", "0x10de\n")], nicht_da);
    assert_eq!(ohne_tool["gpu_status"], "tool_missing");
    let amd = lage(&[("card0", "0x1002\n")], nicht_da);
    assert_eq!(amd["gpu_status"], "unsupported");
    assert_eq!(amd["gpus"][0]["vendor"], "amd");
    assert!(amd["gpus"][0]["index"].is_null() && amd["gpus"][0]["vram_free_mib"].is_null());
    let intel = lage(&[("card0", "0x8086\n")], nicht_da);
    assert_eq!(intel["gpu_status"], "unsupported");
    // Ausgabe ohne GPU-Zeile (Muell) zaehlt wie fehlendes Werkzeug.
    let muell = u.skript("nvidia-smi", "#!/bin/sh\necho 'No devices were found'\n");
    let j = lage(&[("card0", "0x10de\n")], muell.to_str().unwrap());
    assert_eq!(j["gpu_status"], "tool_missing");
    // Text sagt es im Klartext.
    let drm = drm_wurzel(&u, &[("card0", "0x1002\n")]);
    let text = String::from_utf8(
        u.settings(
            &["hardware"],
            &[
                ("KALNOR_NVIDIA_SMI", nicht_da),
                ("KALNOR_DRM_ROOT", drm.to_str().unwrap()),
            ],
        )
        .stdout,
    )
    .unwrap();
    assert!(text.contains("nur AMD oder Intel erkannt"), "{text}");
}
