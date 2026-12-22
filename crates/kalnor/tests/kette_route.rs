#![cfg(target_os = "linux")]

//! Integrationstests von `kalnor chain route --explain` und `GET /api/chains/route`
//! (`docs/router-spec.md`, Abschnitt "Erklaerbefehl ohne Seiteneffekte"): echtes
//! Binary, Ledger mit nachgebauten Ketten (Muster `kette_bericht.rs`), eigener
//! Daten- und Konfigurationsordner je Test. Es laufen weder Backends noch Modelle;
//! gefaelschte `claude`- und `codex`-Programme im `PATH` beweisen das.

mod gemeinsam;

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protokoll::ereignis::{
    AuftragEingereicht, KetteGestartet, KetteSchrittBeendet, KetteSchrittGestartet, KettenAusgang,
    KettenRolle, KettenRollen, KettenSchritt, LaufBeendet, LaufEndStatus, LaufGestartet, Nutzung,
    QuotaArt, QuotaBeobachtet, ZugriffArt,
};
use kalnor_protokoll::kanonisch::sha256_hex;
use kalnor_protokoll::{NeuesEreignis, Payload, RunId, Wert};
use serde_json::{Value, json};

type HttpResponse = ureq::http::Response<ureq::Body>;

const WC: &str = "wc_b00410ba000000000000000000000000";

// ---------------------------------------------------------------------------
// Umfeld

struct Umfeld {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    daten: PathBuf,
    konfig: PathBuf,
    fakebin: PathBuf,
    marken: PathBuf,
}

impl Umfeld {
    /// Daten- und Konfigurationsordner existieren zunaechst nicht.
    fn neu() -> Self {
        let tmp = tempfile::tempdir().expect("Tempdir");
        let home = tmp.path().join("home");
        let fakebin = tmp.path().join("fakebin");
        let marken = tmp.path().join("marken");
        for ordner in [&home, &fakebin, &marken] {
            fs::create_dir_all(ordner).expect("Ordner");
        }
        // Gefaelschte Backends: jeder Start hinterlaesst eine Marke.
        for name in ["claude", "codex"] {
            let datei = fakebin.join(name);
            fs::write(
                &datei,
                format!("#!/bin/sh\necho gestartet > \"$ROUTE_MARKEN/{name}.marke\"\nexit 0\n"),
            )
            .expect("Fake");
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&datei, fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        Self {
            daten: tmp.path().join("daten"),
            konfig: tmp.path().join("konfig"),
            _tmp: tmp,
            home,
            fakebin,
            marken,
        }
    }

    fn befehl(&self) -> Command {
        let mut c = gemeinsam::kalnor_befehl();
        c.env("KALNOR_DATA", &self.daten)
            .env("KALNOR_CONFIG", &self.konfig)
            .env("HOME", &self.home)
            .env("ROUTE_MARKEN", &self.marken)
            // Das gefaelschte `codex` im PATH soll greifen, nicht der Sperrpfad des Helfers
            // (Ausnahme in `kein_echter_codex.rs`).
            .env_remove("KALNOR_CODEX_BIN")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.fakebin.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            );
        c
    }

    fn cli(&self, args: &[&str]) -> Output {
        self.befehl().args(args).output().expect("kalnor starten")
    }

    fn cli_json(&self, args: &[&str]) -> Value {
        let aus = self.cli(args);
        assert!(
            aus.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&aus.stderr)
        );
        serde_json::from_slice(&aus.stdout).expect("JSON")
    }

    fn route_json(&self, extra: &[&str]) -> Value {
        let mut args = vec!["chain", "route", "--explain", "--json"];
        args.extend_from_slice(extra);
        self.cli_json(&args)
    }

    fn marken(&self) -> Vec<String> {
        let mut namen: Vec<String> = fs::read_dir(&self.marken)
            .expect("Marken")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        namen.sort();
        namen
    }

    /// Arbeitsordner unter `home` (zaehlt fuer die Ordnermerkmale).
    fn arbeitsordner(&self, dateien: &[(&str, &str)]) -> PathBuf {
        let cwd = self.home.join("projekt");
        for (name, inhalt) in dateien {
            let pfad = cwd.join(name);
            fs::create_dir_all(pfad.parent().expect("Eltern")).expect("Ordner");
            fs::write(pfad, inhalt).expect("Datei");
        }
        cwd
    }

    fn ledger(&self) -> SqliteLedger {
        fs::create_dir_all(&self.daten).expect("Datenordner");
        SqliteLedger::oeffnen(self.daten.join("ledger.sqlite")).expect("Ledger")
    }
}

/// Dateiliste mit Groessen und SHA-256 (leer, wenn der Ordner fehlt).
fn schnappschuss(wurzel: &Path) -> BTreeMap<String, String> {
    fn gehe(wurzel: &Path, ordner: &Path, aus: &mut BTreeMap<String, String>) {
        let Ok(liste) = fs::read_dir(ordner) else {
            return;
        };
        for eintrag in liste.filter_map(Result::ok) {
            let pfad = eintrag.path();
            let rel = pfad
                .strip_prefix(wurzel)
                .expect("relativ")
                .to_string_lossy()
                .into_owned();
            if pfad.is_dir() {
                aus.insert(rel, "ordner".to_owned());
                gehe(wurzel, &pfad, aus);
            } else {
                let inhalt = fs::read(&pfad).expect("lesen");
                aus.insert(rel, format!("{} {}", inhalt.len(), sha256_hex(&inhalt)));
            }
        }
    }
    let mut aus = BTreeMap::new();
    gehe(wurzel, wurzel, &mut aus);
    aus
}

/// Prueft, dass sich der Ordner seit `vorher` nur in den Hilfsdateien `-wal` und `-shm`
/// des Ledgers geaendert hat. `chain route` oeffnet das Ledger wie `chain report` lesend
/// (`SqliteLedger::oeffnen_nur_lesen`); SQLite verwaltet dabei im WAL-Modus diese beiden
/// Dateien selbst. Nur sie sind erlaubt und fallen aus dem Vergleich; ein neu angelegtes
/// `-wal` muss leer sein. Alles andere, vor allem `ledger.sqlite`, bleibt byte-gleich.
fn assert_nur_hilfsdateien_geaendert(
    nachher: &BTreeMap<String, String>,
    vorher: &BTreeMap<String, String>,
    meldung: &str,
) {
    const HILFSDATEIEN: [&str; 2] = ["ledger.sqlite-wal", "ledger.sqlite-shm"];
    if !vorher.contains_key("ledger.sqlite-wal")
        && let Some(wert) = nachher.get("ledger.sqlite-wal")
    {
        assert!(wert.starts_with("0 "), "{meldung}: WAL nicht leer: {wert}");
    }
    let ohne = |karte: &BTreeMap<String, String>| -> BTreeMap<String, String> {
        karte
            .iter()
            .filter(|(name, _)| !HILFSDATEIEN.contains(&name.as_str()))
            .map(|(name, wert)| (name.clone(), wert.clone()))
            .collect()
    };
    assert_eq!(ohne(nachher), ohne(vorher), "{meldung}");
}

/// (Zahl aller Ereignisse, Zahl der `quota_observed`) des Ledgers.
fn ereignis_zahlen(daten: &Path) -> (i64, i64) {
    // `immutable=1`: das Zaehlen selbst legt keine Hilfsdateien an und verfaelscht den
    // Dateivergleich nicht (die Hilfsdateien sind hier hoechstens leer). Sieht bei einem
    // offenen Schreiber nur die Hauptdatei, dafuer gibt es `ereignis_zahlen_offen`.
    let verbindung = rusqlite::Connection::open_with_flags(
        format!("file:{}?immutable=1", daten.join("ledger.sqlite").display()),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .expect("Ledger lesen");
    zaehlen(&verbindung)
}

/// Wie `ereignis_zahlen`, liest aber ueber -wal und -shm (nur bei offenem Schreiber
/// verwenden: dann existieren beide Dateien schon, das Zaehlen legt nichts an).
fn ereignis_zahlen_offen(daten: &Path) -> (i64, i64) {
    let verbindung = rusqlite::Connection::open_with_flags(
        daten.join("ledger.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("Ledger lesen");
    zaehlen(&verbindung)
}

fn zaehlen(verbindung: &rusqlite::Connection) -> (i64, i64) {
    let zahl = |sql: &str| -> i64 {
        verbindung
            .query_row(sql, [], |z| z.get(0))
            .expect("Abfrage")
    };
    (
        zahl("SELECT COUNT(*) FROM ereignis"),
        zahl("SELECT COUNT(*) FROM ereignis WHERE kanonisch LIKE '%quota_observed%'"),
    )
}

// ---------------------------------------------------------------------------
// Ledger-Fixture: Ketten mit Schrittlaeufen

fn ts(sekunden: u64) -> String {
    format!(
        "2026-11-13T{:02}:{:02}:{:02}.000Z",
        sekunden / 3600,
        (sekunden / 60) % 60,
        sekunden % 60
    )
}

fn rid(nr: u64) -> String {
    format!("run_{nr:032x}")
}

fn ev(ledger: &SqliteLedger, run: &str, sek: u64, payload: Payload) {
    ledger
        .anhaengen(
            &RunId::parse(run).expect("run id"),
            &NeuesEreignis {
                schema_version: 0,
                ts: ts(sek),
                actor_id: "test".to_owned(),
                payload,
            },
        )
        .expect("anhaengen");
}

fn gestartet(backend: &str, model: Option<&str>, effort: Option<&str>) -> LaufGestartet {
    LaufGestartet {
        server: None,
        server_kind: None,
        mcp: None,
        mcp_write: None,
        allow_risk: None,
        skills: None,
        reasoning: None,
        backend: backend.to_owned(),
        session_id: Wert::Unbekannt,
        model: model.map_or(Wert::Unbekannt, |m| Wert::Bekannt(m.to_owned())),
        cwd: Wert::Bekannt("/home/test/projekt".to_owned()),
        workcopy_id: Some(WC.to_owned()),
        effort: effort.map(str::to_owned),
    }
}

/// Ein Modellschritt einer Kette mit einem Request.
#[derive(Clone, Copy)]
struct Modellschritt {
    step: KettenSchritt,
    backend: &'static str,
    model: &'static str,
    effort: Option<&'static str>,
    /// Ungecachte Eingabe-Tokens; bestimmt die Kosten (Output ist fest).
    input: u64,
}

const PLAN_SONNET: Modellschritt = Modellschritt {
    step: KettenSchritt::Plan,
    backend: "claude",
    model: "claude-sonnet-5-5",
    effort: None,
    input: 10_000,
};

/// Baut Kette `nr` (Startzeit wachsend mit `nr`) mit den Schritten in Reihenfolge.
fn kette(ledger: &SqliteLedger, nr: u64, klasse: &str, schritte: &[Modellschritt]) -> String {
    let kette = rid(nr * 16);
    let t0 = nr * 60;
    ev(
        ledger,
        &kette,
        t0,
        Payload::RunStarted(gestartet("chain", None, None)),
    );
    ev(
        ledger,
        &kette,
        t0 + 1,
        Payload::TaskSubmitted(AuftragEingereicht {
            prompt: "Auftrag".to_owned(),
            parent_run_id: None,
            access: Some(ZugriffArt::Schreiben),
        }),
    );
    let rolle = |b: &str, m: &str| KettenRolle {
        backend: b.to_owned(),
        model: Some(m.to_owned()),
        effort: None,
    };
    ev(
        ledger,
        &kette,
        t0 + 2,
        Payload::ChainStarted(KetteGestartet {
            workcopy_id: WC.to_owned(),
            check_set_sha256: "c".repeat(64),
            base_tree_sha256: "b".repeat(64),
            roles: KettenRollen {
                plan: rolle("claude", "claude-sonnet-5-5"),
                implement: rolle("claude", "claude-sonnet-5-5"),
                review: rolle("codex", "gpt-6.1-sol"),
            },
            class: klasse.to_owned(),
            budget_micro_usd: None,
            max_repairs: 1,
            router: None,
        }),
    );
    for (i, s) in schritte.iter().enumerate() {
        let lauf = rid(nr * 16 + 1 + i as u64);
        let von = t0 + 10 + i as u64 * 10;
        ev(
            ledger,
            &lauf,
            von,
            Payload::TaskSubmitted(AuftragEingereicht {
                prompt: "schritt".to_owned(),
                parent_run_id: Some(kette.clone()),
                access: Some(ZugriffArt::Lesen),
            }),
        );
        ev(
            ledger,
            &lauf,
            von + 1,
            Payload::RunStarted(gestartet(s.backend, Some(s.model), s.effort)),
        );
        let provider = if s.backend == "codex" {
            "openai"
        } else {
            "anthropic"
        };
        ev(
            ledger,
            &lauf,
            von + 2,
            Payload::Usage(Nutzung {
                input_tokens: Wert::Bekannt(s.input),
                output_tokens: Wert::Bekannt(500),
                cache_read_tokens: Wert::Bekannt(0),
                cache_write_tokens: Wert::Bekannt(0),
                reasoning_tokens: Wert::Bekannt(0),
                cost_micro_usd: Wert::Unbekannt,
                models: vec![s.model.to_owned()],
                provider: provider.to_owned(),
                provider_request_id: Wert::Bekannt(format!("req_{nr}_{i}")),
                raw: json!({}),
                duration_ms: Some(Wert::Bekannt(1000)),
            }),
        );
        ev(
            ledger,
            &lauf,
            von + 3,
            Payload::RunFinished(LaufBeendet {
                status: LaufEndStatus::Completed,
                exit_code: Some(0),
                signal: None,
                detail: Wert::Unbekannt,
                reported_cost_micro_usd: None,
                failure: None,
            }),
        );
        ev(
            ledger,
            &kette,
            von,
            Payload::ChainStepStarted(KetteSchrittGestartet {
                step: s.step,
                attempt: 1,
                step_run_id: Some(lauf.clone()),
                grant_sha256: Some("9".repeat(64)),
                role_spec: None,
            }),
        );
        ev(
            ledger,
            &kette,
            von + 4,
            Payload::ChainStepFinished(KetteSchrittBeendet {
                step: s.step,
                attempt: 1,
                step_run_id: Some(lauf),
                grant_sha256: Some("9".repeat(64)),
                outcome: KettenAusgang::Ok,
                candidate_sha256: None,
                ignored_removed: None,
                role_spec: None,
                failure_class: None,
            }),
        );
    }
    ev(
        ledger,
        &kette,
        t0 + 55,
        Payload::RunFinished(LaufBeendet {
            status: LaufEndStatus::Completed,
            exit_code: Some(0),
            signal: None,
            detail: Wert::Unbekannt,
            reported_cost_micro_usd: None,
            failure: None,
        }),
    );
    kette
}

/// Schreibt ein nicht lesbares Ereignis (kein gueltiges JSON) direkt in die Tabelle.
fn defektes_ereignis(daten: &Path, run: &str) {
    let verbindung = rusqlite::Connection::open(daten.join("ledger.sqlite")).expect("Ledger");
    verbindung
        .execute(
            "INSERT INTO ereignis (run_id, seq, kanonisch) VALUES (?1, 9999, '{kein json')",
            [run],
        )
        .expect("einfuegen");
}

fn entscheidung<'a>(w: &'a Value, schritt: &str, anlass: &str, klasse: &str) -> &'a Value {
    w["decisions"]
        .as_array()
        .expect("Entscheidungen")
        .iter()
        .find(|d| d["step"] == schritt && d["reason"] == anlass && d["task_class"] == klasse)
        .unwrap_or_else(|| panic!("{schritt}/{anlass}/{klasse} fehlt"))
}

fn kandidat<'a>(d: &'a Value, id: &str) -> &'a Value {
    d["candidates"]
        .as_array()
        .expect("Kandidaten")
        .iter()
        .find(|k| k["id"] == id)
        .unwrap_or_else(|| panic!("{id} fehlt"))
}

// ---------------------------------------------------------------------------
// Web-Server

struct Web {
    kind: Child,
    port: u16,
    cookie: String,
}

impl Drop for Web {
    fn drop(&mut self) {
        let _ = self.kind.kill();
        let _ = self.kind.wait();
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into()
}

fn web_starten(u: &Umfeld) -> Web {
    web_starten_mit(u, false)
}

/// Wie `web_starten`, aber ohne Hintergrund-Import der externen Sitzungen (Debug-Haken
/// `KALNOR_WEB_TEST_OHNE_EXTERN_IMPORT`): der Server schreibt von sich aus nichts in den
/// Datenordner, den ein Test vergleicht.
fn web_starten_ohne_import(u: &Umfeld) -> Web {
    web_starten_mit(u, true)
}

fn web_starten_mit(u: &Umfeld, ohne_import: bool) -> Web {
    let mut befehl = u.befehl();
    if ohne_import {
        befehl.env("KALNOR_WEB_TEST_OHNE_EXTERN_IMPORT", "1");
    }
    let mut kind = befehl
        .args(["web", "--port", "0", "--preview-port", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("web starten");
    let stdout = kind.stdout.take().expect("stdout");
    let mut leser = std::io::BufReader::new(stdout);
    let mut zeile = String::new();
    assert!(
        leser.read_line(&mut zeile).expect("URL-Zeile") > 0,
        "keine Anmelde-Adresse"
    );
    std::thread::spawn(move || {
        let mut rest = String::new();
        let _ = leser.read_to_string(&mut rest);
    });
    if let Some(stderr) = kind.stderr.take() {
        std::thread::spawn(move || {
            let mut rest = String::new();
            let _ = std::io::BufReader::new(stderr).read_to_string(&mut rest);
        });
    }
    let rest = zeile
        .trim()
        .strip_prefix("http://kalnor.localhost:")
        .expect("Praefix")
        .to_owned();
    let (port, query) = rest.split_once('/').expect("Schraegstrich");
    let port: u16 = port.parse().expect("Port");
    let token = query.strip_prefix("login?token=").expect("Token");
    let antwort = agent()
        .get(format!("http://127.0.0.1:{port}/login?token={token}").as_str())
        .header("Host", &format!("kalnor.localhost:{port}"))
        .call()
        .expect("Anmeldung");
    assert_eq!(antwort.status().as_u16(), 303);
    let cookie = antwort
        .headers()
        .get("set-cookie")
        .expect("Set-Cookie")
        .to_str()
        .expect("Text")
        .split(';')
        .next()
        .expect("Cookie")
        .to_owned();
    Web { kind, port, cookie }
}

impl Web {
    /// Der Server fuellt beim Start im Hintergrund `extern-usage.sqlite` (Import externer
    /// Sitzungen). Schnappschuesse des Datenordners entstehen erst danach, sonst haelt ein Test
    /// diesen Import unter Last fuer eine Schreibaktion von `chain route`. Nur fuer Tests, deren
    /// Vergleich `ledger.sqlite-wal` zulaesst: `/api/report` oeffnet das Ledger.
    fn warte_auf_externen_import(&self) {
        let ende = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let mut antwort = self.get("/api/report?group=model&origin=all");
            assert_eq!(antwort.status().as_u16(), 200, "Bericht");
            let text = antwort.body_mut().read_to_string().expect("Antwort");
            let bericht: Value = serde_json::from_str(&text).expect("JSON");
            if bericht["external_import"]["complete"] == Value::Bool(true) {
                return;
            }
            assert!(
                std::time::Instant::now() < ende,
                "externer Import nach 30 s nicht fertig: {}",
                bericht["external_import"]
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn get(&self, pfad: &str) -> HttpResponse {
        agent()
            .get(format!("http://127.0.0.1:{}{pfad}", self.port).as_str())
            .header("Host", &format!("kalnor.localhost:{}", self.port))
            .header("Cookie", &self.cookie)
            .call()
            .expect("GET")
    }

    fn get_ohne_anmeldung(&self, pfad: &str) -> HttpResponse {
        agent()
            .get(format!("http://127.0.0.1:{}{pfad}", self.port).as_str())
            .header("Host", &format!("kalnor.localhost:{}", self.port))
            .call()
            .expect("GET")
    }

    /// (Statuscode, Koerper als JSON)
    fn json(&self, pfad: &str) -> (u16, Value) {
        let mut antwort = self.get(pfad);
        let status = antwort.status().as_u16();
        let text = antwort.body_mut().read_to_string().expect("Koerper");
        (status, serde_json::from_str(&text).expect("JSON"))
    }
}

fn url_kodiert(pfad: &Path) -> String {
    pfad.to_string_lossy()
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Tests

#[test]
fn ohne_ledger_und_ohne_datenordner_gibt_es_eine_erklaerung_und_keine_neue_datei() {
    let u = Umfeld::neu();
    let w = u.route_json(&[]);
    assert_eq!(w["measurements"]["source"], "no_ledger");
    assert_eq!(w["measurements"]["chains"], 0);
    assert_eq!(w["policy"]["source"], "embedded");
    assert_eq!(w["quota"]["source"], "not_queried");
    assert_eq!(w["class"], "subscription");
    assert_eq!(w["access"], "write");
    assert_eq!(w["features"]["repo_files"], Value::Null);
    // 9 Entscheidungen der Rollen und, seit P8 (F13), je gewaehlter Rolle ein Ausweichen
    // nach `overloaded` (die eingebettete Politik hat den Abschnitt `failover`).
    let entscheidungen = w["decisions"].as_array().unwrap();
    assert_eq!(entscheidungen.len(), 14);
    assert_eq!(
        entscheidungen
            .iter()
            .filter(|d| d["reason"] == "sidestep")
            .count(),
        5
    );
    assert!(w["failover"].is_object(), "{w}");
    assert!(!u.daten.exists(), "der Datenordner wurde angelegt");
    assert!(
        !u.konfig.exists(),
        "der Konfigurationsordner wurde angelegt"
    );
    // Textausgabe: Exit 0, deutscher Text, ebenfalls ohne Datei.
    let aus = u.cli(&["chain", "route", "--explain"]);
    assert_eq!(aus.status.code(), Some(0));
    let text = String::from_utf8(aus.stdout).unwrap();
    assert!(
        text.starts_with("Router-Erklärung: Politik eingebettet ("),
        "{text}"
    );
    assert!(text.contains("Messwerte: kein Ledger"), "{text}");
    assert!(!u.daten.exists());
    assert!(u.marken().is_empty());
}

#[test]
fn mit_ledger_und_ordner_stehen_messwerte_und_merkmale_im_json_und_nichts_aendert_sich() {
    let u = Umfeld::neu();
    let ledger = u.ledger();
    for nr in 1..=5 {
        kette(&ledger, nr, "subscription", &[PLAN_SONNET]);
    }
    drop(ledger);
    fs::create_dir_all(&u.konfig).unwrap();
    fs::write(u.konfig.join("ungenutzt.txt"), "bleibt").unwrap();
    let cwd = u.arbeitsordner(&[("a.txt", "12345"), ("src/b.rs", "fn b() {}\n")]);

    let daten_vorher = schnappschuss(&u.daten);
    let konfig_vorher = schnappschuss(&u.konfig);
    let zahlen_vorher = ereignis_zahlen(&u.daten);

    let w = u.route_json(&["--cwd", cwd.to_str().unwrap()]);

    assert_eq!(w["features"]["repo_files"], 2);
    assert_eq!(w["features"]["repo_bytes"], 15);
    assert_eq!(w["measurements"]["source"], "chain_report");
    assert_eq!(w["measurements"]["chains"], 5);
    assert_eq!(w["measurements"]["min_samples"], 5);
    let plan = entscheidung(&w, "plan", "initial", "small");
    assert_eq!(plan["task_class_source"], "features");
    assert_eq!(plan["basis"], "measured");
    let sonnet = kandidat(plan, "claude:claude-sonnet-5-5");
    assert_eq!(sonnet["estimate_basis"], "measured_p80");
    assert_eq!(sonnet["measured"]["n"], 5);
    assert_eq!(sonnet["measured"]["unknown"], 0);
    let median = sonnet["measured"]["median_micro_usd"].as_u64().unwrap();
    assert!(median > 0);
    assert_eq!(
        sonnet["measured"]["p80_micro_usd"].as_u64().unwrap(),
        median
    );
    assert_eq!(sonnet["estimate_equiv_micro_usd"].as_u64().unwrap(), median);

    // Keine Seiteneffekte: Dateien, Ledger, Ereignisse, Verzeichnisse, Backends.
    assert_nur_hilfsdateien_geaendert(&schnappschuss(&u.daten), &daten_vorher, "Datenordner");
    assert_eq!(
        schnappschuss(&u.konfig),
        konfig_vorher,
        "Konfiguration geaendert"
    );
    assert_eq!(ereignis_zahlen(&u.daten), zahlen_vorher);
    assert_eq!(zahlen_vorher.1, 0, "kein quota_observed");
    for name in ["chains", "pid", "worktrees", "roh", "sessions", "web"] {
        assert!(!u.daten.join(name).exists(), "{name} angelegt");
    }
    assert!(u.marken().is_empty(), "Backend gestartet: {:?}", u.marken());
    // Wiederholung: byte-gleiche Antwort.
    assert_eq!(u.route_json(&["--cwd", cwd.to_str().unwrap()]), w);
}

#[test]
fn deepseek_v4_pro_ist_in_external_stufe_2_und_in_subscription_ausgefiltert() {
    const PRO: &str = "deepseek:deepseek-v4-pro";
    let u = Umfeld::neu();

    // external: hard waehlt v4-pro (Stufe 2, Rang 1, statisch 165.440), Reviewer Opus.
    let w = u.route_json(&["--class", "external"]);
    let hart = entscheidung(&w, "implement", "initial", "hard");
    assert_eq!(hart["chosen"]["id"], PRO);
    assert_eq!(hart["chosen"]["tier"], 2);
    let pro = kandidat(hart, PRO);
    assert_eq!(pro["rank"], 1);
    assert_eq!(pro["estimate_equiv_micro_usd"], 165_440);
    assert_eq!(pro["filtered"], Value::Null);
    let review = entscheidung(&w, "review", "initial", "hard");
    assert_eq!(review["builder"]["id"], PRO);
    assert_eq!(review["chosen"]["id"], "claude:claude-opus-5-5");
    // routine: Luna bleibt erste Wahl, die Eskalation auf Stufe 2 nimmt v4-pro.
    let routine = entscheidung(&w, "implement", "initial", "routine");
    assert_eq!(routine["chosen"]["id"], "codex:gpt-6-luna");
    assert_eq!(kandidat(routine, PRO)["filtered"], Value::Null);
    let repair = entscheidung(&w, "repair", "escalation", "routine");
    assert_eq!(repair["chosen"]["id"], PRO);

    // subscription: dieselben Wahlen wie vor O7, v4-pro ist als Backend gefiltert.
    let w = u.route_json(&[]);
    let hart = entscheidung(&w, "implement", "initial", "hard");
    assert_eq!(hart["chosen"]["id"], "claude:claude-sonnet-5-5@high");
    assert_eq!(kandidat(hart, PRO)["filtered"], "class_not_allowed");
    let routine = entscheidung(&w, "implement", "initial", "routine");
    assert_eq!(routine["chosen"]["id"], "codex:gpt-6-luna");
    assert_eq!(kandidat(routine, PRO)["filtered"], "class_not_allowed");
    let repair = entscheidung(&w, "repair", "escalation", "routine");
    assert_eq!(repair["chosen"]["id"], "claude:claude-sonnet-5-5@medium");
    assert!(!u.daten.exists());
    assert!(u.marken().is_empty());
}

#[test]
fn vier_schritte_sind_noch_ungemessen() {
    let u = Umfeld::neu();
    let ledger = u.ledger();
    for nr in 1..=4 {
        kette(&ledger, nr, "subscription", &[PLAN_SONNET]);
    }
    drop(ledger);
    let cwd = u.arbeitsordner(&[("a.txt", "x")]);
    let w = u.route_json(&["--cwd", cwd.to_str().unwrap()]);
    let plan = entscheidung(&w, "plan", "initial", "small");
    let sonnet = kandidat(plan, "claude:claude-sonnet-5-5");
    assert_eq!(sonnet["measured"]["n"], 4);
    assert_eq!(sonnet["estimate_basis"], "static");
    assert_eq!(w["measurements"]["chains"], 4);
}

#[test]
fn messfenster_nimmt_nur_die_neuesten_50_ketten_gemischter_klassen() {
    let u = Umfeld::neu();
    let ledger = u.ledger();
    // 10 alte teure Ketten, danach 50 neuere, Klassen im Wechsel.
    let teuer = Modellschritt {
        input: 1_000_000,
        ..PLAN_SONNET
    };
    for nr in 1..=60 {
        let klasse = if nr % 2 == 0 {
            "subscription"
        } else {
            "external"
        };
        let schritt = if nr <= 10 { teuer } else { PLAN_SONNET };
        kette(&ledger, nr, klasse, &[schritt]);
    }
    drop(ledger);
    let cwd = u.arbeitsordner(&[("a.txt", "x")]);
    let w = u.route_json(&["--cwd", cwd.to_str().unwrap()]);
    assert_eq!(w["measurements"]["chains"], 50);
    assert_eq!(w["measurements"]["last_chains"], 50);
    let plan = entscheidung(&w, "plan", "initial", "small");
    let sonnet = kandidat(plan, "claude:claude-sonnet-5-5");
    assert_eq!(sonnet["measured"]["n"], 50, "nur die neuesten 50 Ketten");
    // Gegenprobe: das teure Dutzend taucht in den neuesten 50 nicht auf.
    let preis_neu = sonnet["measured"]["p80_micro_usd"].as_u64().unwrap();
    assert!(preis_neu < 100_000, "{preis_neu}");
}

#[test]
fn strenger_ladepfad_bricht_ab_waehrend_report_tolerant_bleibt() {
    // Fall 1: ein Ereignis der Kette selbst ist nicht lesbar.
    // Fall 2: ein Ereignis eines verknuepften Schrittlaufs ist nicht lesbar.
    for (name, defekt_im_schrittlauf) in [("kette", false), ("schrittlauf", true)] {
        let u = Umfeld::neu();
        let ledger = u.ledger();
        let heil = kette(&ledger, 1, "subscription", &[PLAN_SONNET]);
        let kaputt = kette(&ledger, 2, "subscription", &[PLAN_SONNET]);
        drop(ledger);
        let ziel = if defekt_im_schrittlauf {
            rid(2 * 16 + 1)
        } else {
            kaputt.clone()
        };
        defektes_ereignis(&u.daten, &ziel);

        // `chain report` bleibt tolerant (Exit 0).
        let bericht = u.cli_json(&["chain", "report", "--json"]);
        let ids: Vec<&str> = bericht["chains"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|k| k["run_id"].as_str())
            .collect();
        assert!(ids.contains(&heil.as_str()), "{name}: {ids:?}");
        assert_eq!(
            ids.contains(&kaputt.as_str()),
            defekt_im_schrittlauf,
            "{name}: tolerant uebergeht die Kette nur, wenn sie selbst defekt ist"
        );
        // `chain route --explain` bricht ab: Exit 1, keine Erklaerung.
        let aus = u.cli(&["chain", "route", "--explain", "--json"]);
        assert_eq!(aus.status.code(), Some(1), "{name}");
        assert!(aus.stdout.is_empty(), "{name}: Ausgabe trotz Fehler");
        let fehler = String::from_utf8_lossy(&aus.stderr);
        assert!(
            fehler.contains("Messwerte nicht lesbar"),
            "{name}: {fehler}"
        );
        // Web: Bericht 200, Route 500 ohne Einzelheiten.
        let web = web_starten(&u);
        assert_eq!(web.get("/api/chains/report").status().as_u16(), 200);
        let (status, wert) = web.json("/api/chains/route");
        assert_eq!(status, 500, "{name}");
        assert_eq!(wert["error"], "Serverfehler", "{name}");
        let text = wert.to_string();
        assert!(!text.contains(&ziel), "{name}: Lauf-ID in der Antwort");
        assert!(!text.contains(u.daten.to_str().unwrap()));
    }
}

#[test]
fn report_nimmt_role_model_nicht_an() {
    let u = Umfeld::neu();
    u.ledger();
    let aus = u.cli(&["chain", "report", "--by", "role_model"]);
    assert_eq!(aus.status.code(), Some(2));
    let web = web_starten(&u);
    let (status, wert) = web.json("/api/chains/report?by=role_model");
    assert_eq!(status, 400);
    assert_eq!(wert["error"], "Eingabe ungültig: by");
}

#[test]
fn override_der_politik_ueber_kalnor_config_gilt_oder_scheitert_ohne_rueckfall() {
    let u = Umfeld::neu();
    let cwd = u.arbeitsordner(&[("a.txt", "x")]);
    let cwd_text = cwd.to_str().unwrap().to_owned();
    let abfrage = format!("/api/chains/route?cwd={}", url_kodiert(&cwd));
    let standard = u.route_json(&["--cwd", &cwd_text]);
    assert_eq!(standard["policy"]["source"], "embedded");
    let sha_standard = standard["policy"]["sha256"].as_str().unwrap().to_owned();

    // Gueltiger Override: ersetzt die Datei vollstaendig (hier: Planer `small` startet auf Stufe 3).
    fs::create_dir_all(&u.konfig).unwrap();
    let mut wert: Value = serde_json::from_str(include_str!("../../../config/router.v1.json"))
        .expect("eingebettete Politik");
    wert["ladders"]["plan"]["small"]["start_tier"] = json!(3);
    fs::write(u.konfig.join("router.v1.json"), wert.to_string()).unwrap();
    let w = u.route_json(&["--cwd", &cwd_text]);
    assert_eq!(w["policy"]["source"], "override");
    assert_ne!(w["policy"]["sha256"].as_str().unwrap(), sha_standard);
    let plan = entscheidung(&w, "plan", "initial", "small");
    assert_eq!(plan["chosen"]["id"], "claude:claude-opus-5-5@high");
    assert_eq!(plan["chosen"]["tier"], 3);
    // Der Web-Server liest den Override je Anfrage.
    let web = web_starten(&u);
    let (status, web_json) = web.json(&abfrage);
    assert_eq!(status, 200);
    assert_eq!(web_json, w);

    // Ungueltiger Override: Exit 2 mit Dateiname, Web 500 mit deutscher Meldung, kein Rueckfall.
    fs::write(u.konfig.join("router.v1.json"), "{\"version\": 2}").unwrap();
    let aus = u.cli(&["chain", "route", "--explain", "--json"]);
    assert_eq!(aus.status.code(), Some(2));
    assert!(aus.stdout.is_empty());
    let fehler = String::from_utf8_lossy(&aus.stderr);
    assert!(fehler.contains("router.v1.json"), "{fehler}");
    let (status, wert) = web.json(&abfrage);
    assert_eq!(status, 500);
    let meldung = wert["error"].as_str().unwrap();
    assert!(meldung.contains("router.v1.json"), "{meldung}");
    assert!(!meldung.contains(u.konfig.to_str().unwrap()), "{meldung}");

    // Unlesbarer Override (ein Ordner an der Stelle der Datei): ebenfalls Exit 2.
    fs::remove_file(u.konfig.join("router.v1.json")).unwrap();
    fs::create_dir(u.konfig.join("router.v1.json")).unwrap();
    let aus = u.cli(&["chain", "route", "--explain", "--json"]);
    assert_eq!(aus.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&aus.stderr).contains("router.v1.json"));
    assert_eq!(web.json(&abfrage).0, 500);

    // `chain run --route fixed` liest die Politik nicht: ein kaputter Override aendert dort
    // nichts. (Der Start scheitert hier an --cwd, nicht an router.v1.json.)
    let aus = u.cli(&[
        "chain",
        "run",
        "--route",
        "fixed",
        "--cwd",
        "/nicht/vorhanden",
        "--",
        "x",
    ]);
    assert!(!String::from_utf8_lossy(&aus.stderr).contains("router.v1.json"));

    // Standard ist auto: `chain run` laedt die Politik, ein unlesbarer Override ist ein
    // Startfehler (Exit 2, Hinweis auf router.v1.json, keine Reservierung). Der Testhaken
    // ersetzt die Kontingentabfrage (kein Netz, kein Schreiben ins Ledger).
    let aus = u
        .befehl()
        .env("KALNOR_CHAIN_TEST_QUOTA", "{}")
        .args(["chain", "run", "--cwd", &cwd_text, "--", "x"])
        .output()
        .expect("kalnor starten");
    assert_eq!(aus.status.code(), Some(2), "{aus:?}");
    assert!(
        String::from_utf8_lossy(&aus.stderr).contains("router.v1.json"),
        "{aus:?}"
    );
    assert!(
        kalnor::kette::reservierung::lesen_fuer(&u.daten, &cwd)
            .unwrap()
            .is_none(),
        "Reservierung trotz Startfehler"
    );
}

#[test]
fn alte_unterordner_des_datenordners_werden_nicht_migriert() {
    let u = Umfeld::neu();
    for alt in ["sitzungen", "arbeitskopien"] {
        fs::create_dir_all(u.daten.join(alt)).unwrap();
        fs::write(u.daten.join(alt).join("marke.txt"), alt).unwrap();
    }
    let vorher = schnappschuss(&u.daten);
    let w = u.route_json(&[]);
    assert_eq!(w["measurements"]["source"], "no_ledger");
    assert_eq!(schnappschuss(&u.daten), vorher, "Datenordner geaendert");
    for neu in ["sessions", "worktrees"] {
        assert!(
            !u.daten.join(neu).exists(),
            "{neu} durch Migration angelegt"
        );
    }
    assert!(u.daten.join("sitzungen/marke.txt").is_file());
    assert!(u.daten.join("arbeitskopien/marke.txt").is_file());
}

#[test]
fn ledger_zugriffsfehler_sind_kein_fehlendes_ledger() {
    use std::os::unix::fs::PermissionsExt;
    // Fall 1: `ledger.sqlite` ist ein Verzeichnis.
    // Fall 2: der Datenordner ist nicht zugreifbar (entfaellt als root).
    for (name, gesperrt) in [("ordner_statt_datei", false), ("ohne_rechte", true)] {
        let u = Umfeld::neu();
        fs::create_dir_all(u.daten.join("ledger.sqlite")).unwrap();
        // Der Server startet vor der Sperre und liest das Ledger je Anfrage.
        let web = web_starten(&u);
        if gesperrt {
            fs::remove_dir(u.daten.join("ledger.sqlite")).unwrap();
            fs::write(u.daten.join("ledger.sqlite"), "x").unwrap();
            fs::set_permissions(&u.daten, fs::Permissions::from_mode(0o000)).unwrap();
            if fs::read_dir(&u.daten).is_ok() {
                fs::set_permissions(&u.daten, fs::Permissions::from_mode(0o700)).unwrap();
                continue;
            }
        }
        let aus = u.cli(&["chain", "route", "--explain", "--json"]);
        let (status, wert) = web.json("/api/chains/route");
        if gesperrt {
            fs::set_permissions(&u.daten, fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert_eq!(aus.status.code(), Some(1), "{name}");
        assert!(aus.stdout.is_empty(), "{name}: Ausgabe trotz Fehler");
        assert_eq!(status, 500, "{name}");
        assert_eq!(wert["error"], "Serverfehler", "{name}");
        assert!(!wert.to_string().contains(u.daten.to_str().unwrap()));
    }
}

#[test]
fn ungueltige_preistabelle_ist_exit_1_und_web_500_ohne_pfad() {
    let u = Umfeld::neu();
    let web = web_starten(&u);
    assert_eq!(web.json("/api/chains/route").0, 200);
    fs::create_dir_all(&u.konfig).unwrap();
    fs::write(u.konfig.join("prices.v3.json"), "{kein json").unwrap();
    let aus = u.cli(&["chain", "route", "--explain", "--json"]);
    assert_eq!(
        aus.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&aus.stderr)
    );
    assert!(aus.stdout.is_empty());
    let (status, wert) = web.json("/api/chains/route");
    assert_eq!(status, 500);
    assert_eq!(wert["error"], "Serverfehler");
    assert!(!wert.to_string().contains(u.konfig.to_str().unwrap()));
}

#[test]
fn bedienfehler_der_cli_enden_mit_exit_2() {
    let u = Umfeld::neu();
    let datei = u.home.join("datei.txt");
    fs::write(&datei, "x").unwrap();
    let nicht_da = u.home.join("fehlt");
    for args in [
        vec!["chain", "route"],
        vec!["chain", "route", "--json"],
        vec!["chain", "route", "--explain", "--class", "geheim"],
        vec![
            "chain",
            "route",
            "--explain",
            "--cwd",
            datei.to_str().unwrap(),
        ],
        vec![
            "chain",
            "route",
            "--explain",
            "--cwd",
            nicht_da.to_str().unwrap(),
        ],
    ] {
        let aus = u.cli(&args);
        assert_eq!(aus.status.code(), Some(2), "{args:?}");
        assert!(aus.stdout.is_empty(), "{args:?}");
    }
    let aus = u.cli(&["chain", "route"]);
    assert!(String::from_utf8_lossy(&aus.stderr).contains("--explain"));
    // Die anderen Klassen sind gueltig und werden uebernommen.
    for klasse in ["local", "subscription", "external"] {
        let w = u.route_json(&["--class", klasse]);
        assert_eq!(w["class"], klasse);
    }
    // Nichts angelegt, nichts gestartet.
    assert!(!u.daten.exists());
    assert!(u.marken().is_empty());
}

#[test]
fn ordnerlauf_mit_zu_grosser_datei_ist_ein_bedienfehler_in_cli_und_web() {
    let u = Umfeld::neu();
    let cwd = u.arbeitsordner(&[("a.txt", "x")]);
    // Sparse-Datei ueber der Grenze von 2 GiB: scheitert, ohne Inhalte zu lesen.
    let gross = fs::File::create(cwd.join("gross.bin")).unwrap();
    gross.set_len(2 * 1024 * 1024 * 1024 + 1).unwrap();
    let aus = u.cli(&[
        "chain",
        "route",
        "--explain",
        "--cwd",
        cwd.to_str().unwrap(),
    ]);
    assert_eq!(aus.status.code(), Some(2));
    assert!(aus.stdout.is_empty());
    let web = web_starten(&u);
    let (status, wert) = web.json(&format!("/api/chains/route?cwd={}", url_kodiert(&cwd)));
    assert_eq!(status, 400);
    let meldung = wert["error"].as_str().unwrap();
    assert!(meldung.starts_with("Eingabe ungültig: cwd"), "{meldung}");
    assert!(!meldung.contains(cwd.to_str().unwrap()), "{meldung}");
}

#[test]
fn web_prueft_anmeldung_und_parameter() {
    let u = Umfeld::neu();
    let cwd = u.arbeitsordner(&[("a.txt", "x")]);
    let web = web_starten(&u);
    assert_eq!(
        web.get_ohne_anmeldung("/api/chains/route")
            .status()
            .as_u16(),
        401
    );
    // `route` wird nie als Lauf-ID gelesen.
    let (status, wert) = web.json("/api/chains/route");
    assert_eq!(status, 200);
    assert!(wert["decisions"].is_array());
    let (status, wert) = web.json(&format!(
        "/api/chains/route?cwd={}&class=external",
        url_kodiert(&cwd)
    ));
    assert_eq!(status, 200);
    assert_eq!(wert["class"], "external");
    assert_eq!(wert["features"]["repo_files"], 1);

    let aussen = std::env::temp_dir();
    let schlecht = [
        "/api/chains/route?by=role".to_owned(),
        "/api/chains/route?since=2020-01-01".to_owned(),
        "/api/chains/route?class=".to_owned(),
        "/api/chains/route?class=geheim".to_owned(),
        "/api/chains/route?cwd=".to_owned(),
        "/api/chains/route?cwd=relativ".to_owned(),
        format!("/api/chains/route?cwd={}", url_kodiert(&aussen)),
        format!("/api/chains/route?cwd={}", url_kodiert(&u.home)),
        format!("/api/chains/route?cwd={}", url_kodiert(&u.daten)),
        format!("/api/chains/route?cwd={}/fehlt", url_kodiert(&u.home)),
        "/api/chains/route?cwd=%00".to_owned(),
    ];
    for pfad in &schlecht {
        let (status, wert) = web.json(pfad);
        assert_eq!(status, 400, "{pfad}");
        let text = wert["error"].as_str().unwrap();
        assert!(text.starts_with("Eingabe ungültig: "), "{pfad}: {text}");
        for roh in ["geheim", "relativ", "2020", "fehlt"] {
            assert!(!text.contains(roh), "{pfad}: Rohtext {roh} in {text}");
        }
        assert!(!text.contains(aussen.to_str().unwrap()), "{pfad}: {text}");
    }
}

#[test]
fn cli_und_web_liefern_dasselbe_json_auch_nach_einem_preis_override_nach_dem_serverstart() {
    let u = Umfeld::neu();
    let ledger = u.ledger();
    for nr in 1..=6 {
        kette(&ledger, nr, "subscription", &[PLAN_SONNET]);
    }
    drop(ledger);
    let cwd = u.arbeitsordner(&[("a.txt", "12345"), ("src/b.rs", "fn b() {}\n")]);
    let abfrage = format!("/api/chains/route?cwd={}&class=external", url_kodiert(&cwd));
    let cli_args = ["--cwd", cwd.to_str().unwrap(), "--class", "external"];
    let web = web_starten(&u);

    let vorher_cli = u.route_json(&cli_args);
    let (status, vorher_web) = web.json(&abfrage);
    assert_eq!(status, 200);
    assert_eq!(vorher_web, vorher_cli);

    // Nach dem Serverstart aendert sich die Preistabelle (Override in KALNOR_CONFIG):
    // CLI und Web lesen sie je Aufruf frisch und liefern weiter dasselbe JSON.
    let mut preise: Value =
        serde_json::from_str(include_str!("../../../config/prices.v3.json")).expect("Preise");
    for e in preise["entries"].as_array_mut().unwrap() {
        if e["model"] == "claude-haiku-5-5" {
            e["windows"][0]["output_micro_usd_per_mtok"] = json!(5_000_000);
        }
    }
    fs::create_dir_all(&u.konfig).unwrap();
    fs::write(u.konfig.join("prices.v3.json"), preise.to_string()).unwrap();
    let nachher_cli = u.route_json(&cli_args);
    let (status, nachher_web) = web.json(&abfrage);
    assert_eq!(status, 200);
    assert_eq!(nachher_web, nachher_cli);
    assert_ne!(nachher_cli, vorher_cli, "der Preis-Override wirkt nicht");
    let plan = entscheidung(&nachher_cli, "plan", "initial", "small");
    let haiku = kandidat(plan, "claude:claude-haiku-5-5");
    let vorher_plan = entscheidung(&vorher_cli, "plan", "initial", "small");
    assert_ne!(
        haiku["estimate_equiv_micro_usd"],
        kandidat(vorher_plan, "claude:claude-haiku-5-5")["estimate_equiv_micro_usd"]
    );
}

#[test]
fn offener_schreiber_wird_gelesen_und_die_hauptdatei_bleibt_byte_gleich() {
    let u = Umfeld::neu();
    // Der Schreiber bleibt offen: -wal und -shm gehoeren ihm, die Ketten stehen im WAL.
    let ledger = u.ledger();
    for nr in 1..=5 {
        kette(&ledger, nr, "subscription", &[PLAN_SONNET]);
    }
    let vorher = schnappschuss(&u.daten);
    assert!(vorher.contains_key("ledger.sqlite-wal"));
    assert!(vorher.contains_key("ledger.sqlite-shm"));
    let konfig_vorher = schnappschuss(&u.konfig);
    let zahlen = ereignis_zahlen_offen(&u.daten);
    assert!(zahlen.0 > 0, "Ketten stehen im Ledger");
    let w = u.route_json(&[]);
    assert_eq!(w["measurements"]["chains"], 5);
    assert_nur_hilfsdateien_geaendert(&schnappschuss(&u.daten), &vorher, "Datenordner");
    assert_eq!(
        schnappschuss(&u.konfig),
        konfig_vorher,
        "Konfiguration geaendert"
    );
    assert_eq!(ereignis_zahlen_offen(&u.daten), zahlen);
    assert_eq!(zahlen.1, 0, "kein quota_observed");
    assert!(u.marken().is_empty());
    drop(ledger);
}

#[test]
fn web_route_schreibt_nichts_in_den_datenordner() {
    let u = Umfeld::neu();
    let ledger = u.ledger();
    kette(&ledger, 1, "subscription", &[PLAN_SONNET]);
    drop(ledger);
    let cwd = u.arbeitsordner(&[("a.txt", "x")]);
    // Ohne Hintergrund-Import: er fuellt `extern-usage.sqlite` nebenlaeufig zum Vergleich
    // (Warten auf `external_import.complete` ginge nur ueber `/api/report`, das das Ledger
    // oeffnet und ein -wal anlegt). Der Server legt beim Start und bei der Anmeldung
    // eigene Dateien an (`web/`); der Schnappschuss entsteht danach, aber vor dem ersten Routenaufruf: schon dieser darf
    // ledger.sqlite nicht aendern, ein neu angelegtes -wal ist leer.
    let web = web_starten_ohne_import(&u);
    let vorher = schnappschuss(&u.daten);
    assert!(!vorher.contains_key("ledger.sqlite-wal"));
    let konfig_vorher = schnappschuss(&u.konfig);
    let zahlen = ereignis_zahlen(&u.daten);
    assert_eq!(web.json("/api/chains/route").0, 200);
    let abfrage = format!("/api/chains/route?cwd={}", url_kodiert(&cwd));
    for _ in 0..2 {
        assert_eq!(web.json(&abfrage).0, 200);
    }
    assert_nur_hilfsdateien_geaendert(&schnappschuss(&u.daten), &vorher, "Datenordner");
    assert_eq!(
        schnappschuss(&u.konfig),
        konfig_vorher,
        "Konfiguration geaendert"
    );
    assert_eq!(ereignis_zahlen(&u.daten), zahlen);
    assert_eq!(zahlen.1, 0, "kein quota_observed");
    assert!(u.marken().is_empty());
}

// ---------------------------------------------------------------------------
// R23 P5: Kontingente aus dem Ledger, Flags des Probelaufs

/// Schreibt eine `quota_observed`-Beobachtung (eigener Lauf je Beobachtung wie bei `quota`).
fn beobachtung(
    ledger: &SqliteLedger,
    nr: u64,
    backend: &str,
    art: QuotaArt,
    values: Value,
    at: u64,
) {
    ev(
        ledger,
        &rid(0x9000 + nr),
        at,
        Payload::QuotaObserved(QuotaBeobachtet {
            backend: backend.to_owned(),
            kind: art,
            values,
            source: "test".to_owned(),
            observed_at: at,
        }),
    );
}

#[test]
fn kontingente_kommen_aus_dem_ledger_ohne_netz_ohne_schreiben_und_gleich_in_cli_und_web() {
    let u = Umfeld::neu();
    let ledger = u.ledger();
    kette(&ledger, 1, "subscription", &[PLAN_SONNET]);
    let zukunft = 4_102_444_800_u64;
    beobachtung(
        &ledger,
        1,
        "deepseek",
        QuotaArt::Balance,
        json!({"is_available": false}),
        100,
    );
    beobachtung(
        &ledger,
        2,
        "codex",
        QuotaArt::Window,
        json!({"primary": {"used_per_mille": 1000, "resets_at": zukunft}}),
        200,
    );
    // Die juengste Beobachtung gewinnt: kimi war leer, ist wieder gefuellt.
    beobachtung(
        &ledger,
        3,
        "kimi",
        QuotaArt::Balance,
        json!({"currency": "USD", "available_balance": 0}),
        300,
    );
    beobachtung(
        &ledger,
        4,
        "kimi",
        QuotaArt::Balance,
        json!({"currency": "USD", "available_balance": 50_000_000}),
        400,
    );
    drop(ledger);
    let cwd = u.arbeitsordner(&[("a.txt", "x")]);
    // Der Server legt beim Start eigene Dateien an: der Schnappschuss entsteht danach, auch nach
    // dem Hintergrund-Import externer Sitzungen (`extern-usage.sqlite`).
    let web = web_starten(&u);
    web.warte_auf_externen_import();
    let daten_vorher = schnappschuss(&u.daten);
    let zahlen_vorher = ereignis_zahlen(&u.daten);
    assert_eq!(zahlen_vorher.1, 4);

    let w = u.route_json(&["--class", "external", "--cwd", cwd.to_str().unwrap()]);
    assert_eq!(w["quota"]["source"], "ledger");
    assert_eq!(w["quota"]["status"]["deepseek"], "empty");
    assert_eq!(w["quota"]["status"]["codex"], "exhausted");
    assert_eq!(w["quota"]["status"]["kimi"], "ok");
    assert_eq!(
        w["quota"]["status"]["claude"], "unknown",
        "keine Beobachtung"
    );
    assert_eq!(w["quota"]["status"]["local"], "unknown");
    // Wirkung auf die Entscheidungen: deepseek leer, codex erschoepft.
    let routine = entscheidung(&w, "implement", "initial", "routine");
    assert_eq!(
        kandidat(routine, "codex:gpt-6-luna")["filtered"],
        "quota_exhausted"
    );
    assert_eq!(
        kandidat(routine, "deepseek:deepseek-flash")["filtered"],
        "quota_empty"
    );
    assert_ne!(routine["chosen"]["id"], "codex:gpt-6-luna");
    let text = String::from_utf8(
        u.cli(&["chain", "route", "--explain", "--class", "external"])
            .stdout,
    )
    .unwrap();
    assert!(
        text.contains("Kontingente: Ledger (letzte Beobachtungen)"),
        "{text}"
    );

    // Web: dasselbe JSON.
    let (status, wert) = web.json(&format!(
        "/api/chains/route?cwd={}&class=external",
        url_kodiert(&cwd)
    ));
    assert_eq!(status, 200);
    assert_eq!(wert, w);

    // Kein Schreiben, keine Netzabfrage, kein Backend (`codex app-server` setzt eine Marke).
    assert_nur_hilfsdateien_geaendert(&schnappschuss(&u.daten), &daten_vorher, "Datenordner");
    assert_eq!(ereignis_zahlen(&u.daten), zahlen_vorher);
    assert!(u.marken().is_empty(), "Backend gestartet: {:?}", u.marken());
}

#[test]
fn ohne_beobachtung_bleibt_der_kontingentstatus_unknown() {
    let u = Umfeld::neu();
    // Ledger mit einer Kette, aber ohne quota_observed.
    let ledger = u.ledger();
    kette(&ledger, 1, "subscription", &[PLAN_SONNET]);
    drop(ledger);
    let w = u.route_json(&[]);
    assert_eq!(w["quota"]["source"], "ledger");
    for backend in ["claude", "codex", "deepseek", "kimi", "local"] {
        assert_eq!(w["quota"]["status"][backend], "unknown", "{backend}");
    }
    // Eine fehlgeschlagene Abfrage (leere Werte) ist keine Beobachtung eines gesunden Backends.
    let ledger = u.ledger();
    beobachtung(&ledger, 1, "codex", QuotaArt::Window, json!({}), 100);
    beobachtung(&ledger, 2, "deepseek", QuotaArt::Balance, json!({}), 100);
    drop(ledger);
    let w = u.route_json(&[]);
    assert_eq!(w["quota"]["status"]["codex"], "unknown");
    assert_eq!(w["quota"]["status"]["deepseek"], "unknown");
    assert!(u.marken().is_empty());
}

/// Gleiche Vorgaben als CLI-Flags und als Web-Parameter.
const PROBE_CLI: [&str; 22] = [
    "--class",
    "external",
    "--plan",
    "claude:claude-opus-5-5",
    "--plan-effort",
    "high",
    "--implement-effort",
    "low",
    "--review",
    "codex:gpt-6.1-sol",
    "--access",
    "exec",
    "--max-tier",
    "standard",
    "--allow-escalation",
    "claude-fable-5-1,codex:gpt-6.1-sol",
    "--budget-usd",
    "1.5",
    "--budget-equiv-usd",
    "5",
    "--review-effort",
    "high",
];
const PROBE_WEB: &str = "class=external&plan=claude%3Aclaude-opus-5-5&plan_effort=high&implement_effort=low&review=codex%3Agpt-6.1-sol&access=exec&max_tier=standard&allow_escalation=claude-fable-5-1%2Ccodex%3Agpt-6.1-sol&budget_usd=1.5&budget_equiv_usd=5&review_effort=high";

#[test]
fn route_explain_nimmt_die_flags_des_laufs_und_cli_und_web_stimmen_ueberein() {
    let u = Umfeld::neu();
    let ledger = u.ledger();
    kette(&ledger, 1, "subscription", &[PLAN_SONNET]);
    drop(ledger);
    // Der Server legt beim Start eigene Dateien an: der Schnappschuss entsteht danach, auch nach
    // dem Hintergrund-Import externer Sitzungen (`extern-usage.sqlite`).
    let web = web_starten(&u);
    web.warte_auf_externen_import();
    let daten_vorher = schnappschuss(&u.daten);
    let konfig_vorher = schnappschuss(&u.konfig);
    let w = u.route_json(&PROBE_CLI);
    assert_eq!(w["class"], "external");
    assert_eq!(w["access"], "exec");
    assert_eq!(w["pins"]["plan"], "claude:claude-opus-5-5@high");
    assert_eq!(w["pins"]["implement"], Value::Null);
    assert_eq!(w["pins"]["review"], "codex:gpt-6.1-sol@high");
    assert_eq!(w["effort_overrides"]["plan"], "high");
    assert_eq!(w["effort_overrides"]["implement"], "low");
    assert_eq!(w["effort_overrides"]["review"], "high");
    assert_eq!(w["limits"]["max_tier"], 2);
    assert_eq!(
        w["limits"]["allow_escalation"],
        json!(["claude:claude-fable-5-1", "codex:gpt-6.1-sol"])
    );
    assert_eq!(w["limits"]["budget_micro_usd"], 1_500_000);
    assert_eq!(w["limits"]["budget_equiv_micro_usd"], 5_000_000);
    // Der feste Planer steht als `pinned`.
    assert_eq!(
        entscheidung(&w, "plan", "initial", "large")["outcome"],
        "pinned"
    );
    // Die Obergrenze wirkt: die Eskalation von Stufe 2 auf 3 ist ueber `--max-tier standard`.
    let hart = entscheidung(&w, "repair", "escalation", "hard");
    assert_eq!(hart["outcome"], "blocked", "{hart}");
    assert_eq!(hart["blocked_reason"], "above_max_tier");
    let text = String::from_utf8(
        u.cli(&[&["chain", "route", "--explain"][..], &PROBE_CLI[..]].concat())
            .stdout,
    )
    .unwrap();
    assert!(
        text.contains("Vorgaben: Planer fest claude:claude-opus-5-5@high"),
        "{text}"
    );
    assert!(text.contains("Obergrenze Stufe 2"), "{text}");

    let (status, wert) = web.json(&format!("/api/chains/route?{PROBE_WEB}"));
    assert_eq!(status, 200, "{wert}");
    assert_eq!(wert, w, "CLI und Web liefern dasselbe JSON");

    // Ohne Seiteneffekte, auch mit den neuen Flags.
    assert_nur_hilfsdateien_geaendert(&schnappschuss(&u.daten), &daten_vorher, "Datenordner");
    assert_eq!(schnappschuss(&u.konfig), konfig_vorher);
    assert_eq!(ereignis_zahlen(&u.daten).1, 0);
    assert!(u.marken().is_empty());
}

#[test]
fn route_explain_lehnt_ungueltige_flags_in_cli_und_web_gleich_ab() {
    let u = Umfeld::neu();
    let web = web_starten(&u);
    // (CLI-Flags, Web-Parameter, erwartetes Feld, Teil der Meldung)
    let faelle: [(&[&str], &str, &str, &str); 12] = [
        (
            &["--max-tier", "gibts-nicht"],
            "max_tier=gibts-nicht",
            "max_tier",
            "unbekannte Stufe",
        ),
        (
            &["--max-tier", "9"],
            "max_tier=9",
            "max_tier",
            "unbekannte Stufe",
        ),
        (
            &["--allow-escalation", "gibts-nicht"],
            "allow_escalation=gibts-nicht",
            "allow_escalation",
            "keiner Leiter",
        ),
        (
            &["--allow-escalation", "claude:gpt-6.1-sol"],
            "allow_escalation=claude%3Agpt-6.1-sol",
            "allow_escalation",
            "keiner Leiter",
        ),
        (
            &["--allow-escalation", "claude-opus-5-5@high"],
            "allow_escalation=claude-opus-5-5%40high",
            "allow_escalation",
            "kein „@“",
        ),
        (
            &["--budget-usd", "abc"],
            "budget_usd=abc",
            "budget_usd",
            "ungültiger Betrag",
        ),
        (
            &["--budget-equiv-usd", "1.1234567"],
            "budget_equiv_usd=1.1234567",
            "budget_equiv_usd",
            "ungültiger Betrag",
        ),
        (
            &["--plan", "deepseek:deepseek-flash"],
            "plan=deepseek%3Adeepseek-flash",
            "roles",
            "nicht zulässig",
        ),
        (
            &[
                "--implement",
                "deepseek:deepseek-v4-pro",
                "--class",
                "subscription",
            ],
            "implement=deepseek%3Adeepseek-v4-pro&class=subscription",
            "roles",
            "nicht zulässig",
        ),
        (
            &["--review", "codex:gpt-6.1-sol", "--review-effort", "max"],
            "review=codex%3Agpt-6.1-sol&review_effort=max",
            "roles.review.effort",
            "",
        ),
        (&["--plan", "unbekannt:x"], "plan=unbekannt%3Ax", "plan", ""),
        (
            &["--plan-effort", "extrem"],
            "plan_effort=extrem",
            "plan_effort",
            "",
        ),
    ];
    for (cli, query, feld, teil) in faelle {
        // CLI: Exit 2 (Bedienfehler) und eine Meldung auf stderr; clap-Fehler (ungueltiger
        // Effort) enden ebenfalls mit 2.
        let aus = u.cli(&[&["chain", "route", "--explain"][..], cli].concat());
        assert_eq!(aus.status.code(), Some(2), "{cli:?}");
        assert!(aus.stdout.is_empty(), "{cli:?}");
        let stderr = String::from_utf8_lossy(&aus.stderr).into_owned();
        assert!(stderr.contains(teil), "{cli:?}: {stderr}");
        // Web: 400 mit dem Feld der Schnittstelle.
        let (status, wert) = web.json(&format!("/api/chains/route?{query}"));
        assert_eq!(status, 400, "{query}: {wert}");
        let text = wert["error"].as_str().unwrap();
        assert!(
            text.starts_with(&format!("Eingabe ungültig: {feld}")),
            "{query}: {text}"
        );
        assert!(text.contains(teil), "{query}: {text}");
    }
    // Unbekannte und leere Parameter, NUL.
    for query in ["route=auto", "max_tier=", "allow_escalation=", "plan=%00"] {
        assert_eq!(
            web.json(&format!("/api/chains/route?{query}")).0,
            400,
            "{query}"
        );
    }
    assert!(u.marken().is_empty());
}

/// M3: Ein Eintrag `anthropic-api` in einer Leiter (Override) ist ohne gesetzte Schluesselvariable
/// `not_configured` und in `--explain` sichtbar; mit Schluessel ist er ein normaler Kandidat. Die
/// eingebauten Leitern nennen ihn nicht.
#[test]
fn anthropic_api_in_der_leiter_braucht_den_schluessel() {
    const ID: &str = "anthropic-api:claude-sonnet-5-5";
    let u = Umfeld::neu();
    let standard = u.route_json(&["--class", "external"]);
    let hart = entscheidung(&standard, "implement", "initial", "hard");
    assert!(
        hart["candidates"]
            .as_array()
            .expect("candidates")
            .iter()
            .all(|c| c["id"] != ID),
        "eingebaute Leiter nennt anthropic-api"
    );

    fs::create_dir_all(&u.konfig).unwrap();
    let mut wert: Value = serde_json::from_str(include_str!("../../../config/router.v1.json"))
        .expect("eingebettete Politik");
    wert["ladders"]["implement"]["hard"]["entries"]
        .as_array_mut()
        .unwrap()
        .push(
            json!({"tier": 2, "backend": "anthropic-api", "model": "claude-sonnet-5-5",
            "effort": null, "auto": true, "rank": 9, "source": "Test"}),
        );
    fs::write(u.konfig.join("router.v1.json"), wert.to_string()).unwrap();

    let ohne = u.route_json(&["--class", "external"]);
    let hart = entscheidung(&ohne, "implement", "initial", "hard");
    assert_eq!(kandidat(hart, ID)["filtered"], "not_configured");
    assert_ne!(hart["chosen"]["id"], ID);

    let aus = u
        .befehl()
        .env("KALNOR_ANTHROPIC_API_KEY", "sk-ant-nur-fuer-den-test")
        .args([
            "chain",
            "route",
            "--explain",
            "--json",
            "--class",
            "external",
        ])
        .output()
        .expect("kalnor starten");
    assert!(
        aus.status.success(),
        "{}",
        String::from_utf8_lossy(&aus.stderr)
    );
    assert!(!String::from_utf8_lossy(&aus.stdout).contains("sk-ant-nur-fuer-den-test"));
    let mit: Value = serde_json::from_slice(&aus.stdout).expect("JSON");
    let hart = entscheidung(&mit, "implement", "initial", "hard");
    assert_eq!(kandidat(hart, ID)["filtered"], Value::Null);
}
