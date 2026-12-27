#![cfg(target_os = "linux")]

//! Integrationstests der Anbieter-Registry (`kalnor provider list|show|check` und
//! `GET /api/providers`, `/api/providers/{id}`, `/api/providers/check`): echtes Binary,
//! eigener Daten- und Konfigurationsordner je Test. Nur lesend, ohne Netz und ohne Modelle.
//! Paket P1: die Registry aendert kein Laufverhalten.

mod gemeinsam;

use std::fs;
use std::io::{BufRead, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};

use serde_json::{Value, json};

type HttpResponse = ureq::http::Response<ureq::Body>;

/// Ein Schluessel, der nirgends auftauchen darf.
const GEHEIMER_WERT: &str = "sk-testwert-nie-ausgeben-4711";

struct Umfeld {
    _tmp: tempfile::TempDir,
    daten: PathBuf,
    konfig: PathBuf,
    home: PathBuf,
}

impl Umfeld {
    fn neu() -> Self {
        let tmp = tempfile::tempdir().expect("Tempdir");
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).expect("Home");
        // Konfigurationsordner wie bei einer echten Installation nur fuer den Besitzer
        // (sonst meldet die Rechte-Reparatur beim ersten Start eine Hinweiszeile).
        let konfig = tmp.path().join("konfig");
        fs::create_dir_all(&konfig).expect("Konfig");
        fs::set_permissions(
            &konfig,
            <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .expect("chmod");
        Self {
            daten: tmp.path().join("daten"),
            konfig,
            _tmp: tmp,
            home,
        }
    }

    fn befehl(&self) -> Command {
        let mut c = gemeinsam::kalnor_befehl();
        c.env("KALNOR_DATA", &self.daten)
            .env("KALNOR_CONFIG", &self.konfig)
            .env("HOME", &self.home);
        for name in [
            "KALNOR_ANTHROPIC_API_KEY",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "CODEX_API_KEY",
            "KALNOR_PROVIDER_BASE_URL",
            "DEEPSEEK_BASE_URL",
            "KIMI_BASE_URL",
            "OPENROUTER_API_KEY",
        ] {
            c.env_remove(name);
        }
        c
    }

    fn registry_schreiben(&self, wert: &Value) {
        fs::create_dir_all(&self.konfig).expect("Konfigordner");
        fs::write(
            self.konfig.join("providers.v1.json"),
            serde_json::to_string(wert).expect("JSON"),
        )
        .expect("providers.v1.json");
    }

    fn ausfuehren(&self, args: &[&str]) -> Output {
        self.befehl().args(args).output().expect("kalnor starten")
    }
}

fn text(ausgabe: &[u8]) -> String {
    String::from_utf8_lossy(ausgabe).into_owned()
}

fn custom_proxy() -> Value {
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
            { "id": "qwen/qwen3-coder", "family": "qwen", "tools": true, "context_tokens": 262144 }
        ]
    })
}

fn datei(eintraege: &[Value]) -> Value {
    json!({ "version": 1, "providers": eintraege })
}

fn json_aus(o: &Output) -> Value {
    assert!(
        o.status.success(),
        "Exit {:?}: {}",
        o.status.code(),
        text(&o.stderr)
    );
    serde_json::from_slice(&o.stdout).expect("JSON auf stdout")
}

// ---------------------------------------------------------------------------
// CLI

#[test]
fn list_zeigt_die_eingebetteten_anbieter_ohne_datei() {
    let u = Umfeld::neu();
    let w = json_aus(&u.ausfuehren(&["provider", "list", "--json"]));
    let ids: Vec<&str> = w["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .map(|p| p["id"].as_str().expect("id"))
        .collect();
    assert_eq!(
        ids,
        ["deepseek", "kimi", "anthropic-api", "openrouter", "openai"]
    );
    assert_eq!(w["sources"], json!({ "embedded": 5, "config": 0 }));
    assert_eq!(w["providers"][0]["host"], "api.deepseek.com");
    // Nie die volle URL im JSON.
    assert!(!w.to_string().contains("https://"));
    // Der Text zeigt die volle URL.
    let o = u.ausfuehren(&["provider", "list"]);
    assert!(o.status.success());
    let t = text(&o.stdout);
    assert!(t.contains("https://api.deepseek.com"), "{t}");
    assert!(t.contains("DEEPSEEK_API_KEY (not set)"), "{t}");
}

#[test]
fn eigene_datei_ergaenzt_und_ersetzt_je_id() {
    let u = Umfeld::neu();
    let mut ersatz = custom_proxy();
    ersatz["id"] = json!("kimi");
    ersatz["auth"]["key_source"]["env"] = json!("KIMI_API_KEY");
    ersatz["base_url"] = json!("https://api.moonshot.ai/v1");
    u.registry_schreiben(&datei(&[custom_proxy(), ersatz]));
    let w = json_aus(&u.ausfuehren(&["provider", "list", "--json"]));
    assert_eq!(w["sources"], json!({ "embedded": 4, "config": 2 }));
    let origin = |id: &str| {
        w["providers"]
            .as_array()
            .expect("providers")
            .iter()
            .find(|p| p["id"] == id)
            .map(|p| p["origin"].clone())
    };
    assert_eq!(origin("custom-proxy"), Some(json!("config")));
    assert_eq!(origin("kimi"), Some(json!("config")));
    assert_eq!(origin("deepseek"), Some(json!("embedded")));
    assert_eq!(origin("openrouter"), Some(json!("embedded")));
    assert_eq!(origin("openai"), Some(json!("embedded")));
}

#[test]
fn show_zeigt_details_und_lehnt_unbekannte_id_ab() {
    let u = Umfeld::neu();
    let w = json_aus(&u.ausfuehren(&["provider", "show", "kimi", "--json"]));
    assert_eq!(w["id"], "kimi");
    assert_eq!(w["dialect"]["usage"], "kimi");
    assert_eq!(w["retry"]["attempts"], 3);
    let o = u.ausfuehren(&["provider", "show", "kimi"]);
    assert!(o.status.success());
    assert!(text(&o.stdout).contains("https://api.moonshot.ai/v1"));
    let o = u.ausfuehren(&["provider", "show", "gibt-es-nicht"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(text(&o.stderr).contains("unknown provider"));
}

#[test]
fn ungueltige_dateien_werden_abgelehnt_ohne_rueckfall_und_ohne_werte() {
    let u = Umfeld::neu();
    // Schluesselwert in der Datei, fremder Host mit eingebauter Variable, http, Feld api_key.
    let mut mit_schluessel = custom_proxy();
    mit_schluessel["dialect"]["extra_headers"]["X-Title"] = json!(GEHEIMER_WERT);
    let mut fremder_host = custom_proxy();
    fremder_host["id"] = json!("deepseek");
    fremder_host["auth"]["key_source"]["env"] = json!("DEEPSEEK_API_KEY");
    let mut http = custom_proxy();
    http["base_url"] = json!("http://proxy.example.com/v1");
    let mut api_key = custom_proxy();
    api_key["api_key"] = json!(GEHEIMER_WERT);
    for (name, wert) in [
        ("schluessel", datei(&[mit_schluessel])),
        ("host", datei(&[fremder_host])),
        ("http", datei(&[http])),
        ("api_key", datei(&[api_key])),
    ] {
        u.registry_schreiben(&wert);
        for args in [
            &["provider", "list"][..],
            &["provider", "show", "deepseek"],
            &["provider", "list", "--json"],
        ] {
            let o = u.ausfuehren(args);
            assert_eq!(o.status.code(), Some(2), "{name}: {args:?}");
            let meldung = text(&o.stderr);
            assert!(meldung.contains("providers.v1.json"), "{name}: {meldung}");
            assert!(!meldung.contains(GEHEIMER_WERT), "{name}: {meldung}");
            assert!(
                o.stdout.is_empty(),
                "{name}: kein Rueckfall auf die Standardliste"
            );
        }
        let o = u.ausfuehren(&["provider", "check", "--json"]);
        assert_eq!(o.status.code(), Some(2), "{name}");
        let w: Value = serde_json::from_slice(&o.stdout).expect("JSON");
        assert_eq!(w["ok"], false);
        assert_eq!(w["registry"]["ok"], false);
        assert!(!w.to_string().contains(GEHEIMER_WERT));
    }
    // Kein JSON.
    fs::write(u.konfig.join("providers.v1.json"), "{ nicht json").expect("schreiben");
    let o = u.ausfuehren(&["provider", "check"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(text(&o.stdout).contains("invalid JSON"));
}

#[test]
fn check_ist_in_ordnung_und_meldet_hinweise() {
    let u = Umfeld::neu();
    let w = json_aus(&u.ausfuehren(&["provider", "check", "--json"]));
    assert_eq!(w["ok"], true);
    assert_eq!(w["registry"]["providers"], 5);
    assert_eq!(w["router"]["ok"], true);
    assert_eq!(w["prices"]["ok"], true);
    let hinweise = w["hints"].as_array().expect("hints");
    assert!(hinweise.contains(&json!({ "id": "deepseek", "hint": "key_missing" })));
    assert!(hinweise.contains(&json!({ "id": "anthropic-api", "hint": "not_in_ladders" })));
    let o = u.ausfuehren(&["provider", "check"]);
    assert!(o.status.success());
    assert!(text(&o.stdout).contains("Registry: ok"));
}

#[test]
fn schluesselwert_aus_der_umgebung_erscheint_nie_in_der_ausgabe() {
    let u = Umfeld::neu();
    u.registry_schreiben(&datei(&[custom_proxy()]));
    for args in [
        &["provider", "list", "--json"][..],
        &["provider", "list"],
        &["provider", "show", "custom-proxy"],
        &["provider", "show", "openrouter"],
        &["provider", "show", "openai"],
        &["provider", "show", "deepseek", "--json"],
        &["provider", "check", "--json"],
        &["provider", "check"],
    ] {
        let o = u
            .befehl()
            .env("DEEPSEEK_API_KEY", GEHEIMER_WERT)
            .env("OPENROUTER_API_KEY", GEHEIMER_WERT)
            .env("OPENAI_API_KEY", GEHEIMER_WERT)
            .env("CUSTOM_PROXY_API_KEY", GEHEIMER_WERT)
            .args(args)
            .output()
            .expect("start");
        assert!(o.status.success(), "{args:?}: {}", text(&o.stderr));
        let alles = format!("{}{}", text(&o.stdout), text(&o.stderr));
        assert!(!alles.contains(GEHEIMER_WERT), "{args:?}");
    }
    // Gesetzt wird nur gemeldet.
    let o = u
        .befehl()
        .env("DEEPSEEK_API_KEY", GEHEIMER_WERT)
        .args(["provider", "list", "--json"])
        .output()
        .expect("start");
    let w = json_aus(&o);
    assert_eq!(w["providers"][0]["key"]["set"], true);
}

/// Fake-Anbieter fuer den Golden-Vergleich.
struct FakeAnbieter {
    kind: Child,
    port: u16,
    anfragen: PathBuf,
}

impl Drop for FakeAnbieter {
    fn drop(&mut self) {
        let _ = self.kind.kill();
        let _ = self.kind.wait();
    }
}

fn fakeanbieter_starten(ordner: &std::path::Path, modell: &str, strom: bool) -> FakeAnbieter {
    let skript = ordner.join("skript.jsonl");
    let anfragen = ordner.join("anfragen.jsonl");
    let port_datei = ordner.join("port.txt");
    let antwort = if strom {
        // Dieselbe Antwort als SSE-Strom (`fertig` in zwei Deltas, Usage am Ende).
        let chunk = |delta: Value, grund: Value| {
            json!({"id": "resp_1", "model": modell,
                   "choices": [{"index": 0, "delta": delta, "finish_reason": grund}]})
        };
        json!({"status": 200, "stream": [
            chunk(json!({"role": "assistant", "content": ""}), Value::Null),
            chunk(json!({"content": "fer"}), Value::Null),
            chunk(json!({"content": "tig"}), Value::Null),
            chunk(json!({}), json!("stop")),
            {"id": "resp_1", "model": modell, "choices": [],
             "usage": {"prompt_tokens": 10, "completion_tokens": 2,
                       "prompt_cache_hit_tokens": 0, "prompt_cache_miss_tokens": 10}}
        ]})
    } else {
        json!({"status": 200, "body": {
            "id": "resp_1", "model": modell,
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": "fertig"}}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 2,
                      "prompt_cache_hit_tokens": 0, "prompt_cache_miss_tokens": 10}
        }})
    };
    fs::write(&skript, format!("{antwort}\n")).expect("Skript");
    let mut kind = Command::new(gemeinsam::hilfsbinary("fakeanbieter"))
        .arg(&skript)
        .arg(&anfragen)
        .arg(&port_datei)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("fakeanbieter starten");
    let ende = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let port = loop {
        if let Ok(t) = fs::read_to_string(&port_datei)
            && let Ok(p) = t.trim().parse::<u16>()
        {
            break p;
        }
        assert!(std::time::Instant::now() < ende, "kein Port");
        assert!(kind.try_wait().expect("try_wait").is_none(), "Fake beendet");
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    FakeAnbieter {
        kind,
        port,
        anfragen,
    }
}

/// Ein Lauf gegen den Fake: Exitcode, stdout, stderr (Lauf-ID und Ordner normalisiert) und
/// die Anfragen an den Fake (ohne Authorization-Wert, Port, Laenge und Programmversion).
fn golden_lauf(u: &Umfeld, backend: &str, schluessel_variable: &str) -> Value {
    golden_lauf_modus(u, backend, schluessel_variable, false)
}

/// `strom`: Lauf mit Streaming (Standard von deepseek und kimi) gegen einen SSE-Fake;
/// sonst mit `--stream=off` (der eingefrorene Stand vor R23).
fn golden_lauf_modus(u: &Umfeld, backend: &str, schluessel_variable: &str, strom: bool) -> Value {
    let ordner = u.home.join(format!(
        "golden-{backend}{}",
        if strom { "-strom" } else { "" }
    ));
    let _ = fs::remove_dir_all(&ordner);
    let cwd = ordner.join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    fs::write(cwd.join("README.md"), "Golden\n").expect("README");
    let modell = if backend == "kimi" {
        "kimi-k3.1-pro"
    } else {
        "deepseek-flash"
    };
    let fake = fakeanbieter_starten(&ordner, modell, strom);
    let mut befehl = u.befehl();
    befehl
        .env("KALNOR_DATA", ordner.join("daten"))
        .env(
            "KALNOR_PROVIDER_BASE_URL",
            format!("http://127.0.0.1:{}", fake.port),
        )
        .env(schluessel_variable, "testschluessel-golden")
        .args(["run", "--backend", backend, "--class", "external", "--cwd"])
        .arg(&cwd);
    if !strom {
        // Der eingefrorene Stand vor R23: fertige Antworten, `stream:false`.
        befehl.arg("--stream=off");
    }
    let o = befehl
        .args(["--", "Antworte knapp."])
        .output()
        .expect("run");
    let stderr = text(&o.stderr);
    let run_id = stderr
        .lines()
        .find_map(|z| z.strip_prefix("run: "))
        .map(|z| z.split_whitespace().next().unwrap_or_default().to_owned())
        .unwrap_or_default();
    let normal = |t: String| {
        let t = if run_id.is_empty() {
            t
        } else {
            t.replace(&run_id, "RUN")
        };
        t.replace(ordner.to_string_lossy().as_ref(), "ORDNER")
            .replace("testschluessel-golden", "SCHLUESSEL")
    };
    let anfragen: Vec<Value> = fs::read_to_string(&fake.anfragen)
        .unwrap_or_default()
        .lines()
        .filter_map(|z| serde_json::from_str::<Value>(z).ok())
        .map(|mut a| {
            if let Some(kopf) = a["headers"].as_object_mut() {
                for name in ["host", "content-length", "user-agent"] {
                    kopf.remove(name);
                }
            }
            serde_json::from_str(&normal(a.to_string())).expect("JSON")
        })
        .collect();
    json!({
        "exit": o.status.code(),
        "stdout": normal(text(&o.stdout)),
        "stderr": normal(stderr),
        "requests": anfragen,
    })
}

const GOLDEN_DATEI: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/anbieter_golden.json"
);

fn bwrap_da() -> bool {
    if std::path::Path::new("/usr/bin/bwrap").is_file() {
        return true;
    }
    eprintln!("##### UEBERSPRUNGEN: /usr/bin/bwrap fehlt, der Golden-Vergleich lief NICHT #####");
    assert!(
        std::env::var_os("KALNOR_BWRAP_PFLICHT").is_none(),
        "KALNOR_BWRAP_PFLICHT ist gesetzt, aber bwrap fehlt"
    );
    false
}

/// Eingefrorener Golden-Stand des heutigen Laufverhaltens fuer `run --backend deepseek|kimi`
/// gegen `fakeanbieter` (Fixture `tests/fixtures/anbieter_golden.json`, aufgenommen aus
/// diesem Binary vor dem Umbau des Kerns). Paket P2 muss ihn unveraendert bestehen. Neu
/// aufnehmen nur bewusst: `KALNOR_GOLDEN_AUFNEHMEN=1 cargo test -p kalnor --test anbieter golden`.
#[test]
fn golden_run_deepseek_und_kimi_gleicht_dem_eingefrorenen_stand() {
    if !bwrap_da() {
        return;
    }
    let u = Umfeld::neu();
    let ist = json!({
        "deepseek": golden_lauf(&u, "deepseek", "DEEPSEEK_API_KEY"),
        "kimi": golden_lauf(&u, "kimi", "KIMI_API_KEY"),
    });
    if std::env::var_os("KALNOR_GOLDEN_AUFNEHMEN").is_some() {
        fs::create_dir_all(std::path::Path::new(GOLDEN_DATEI).parent().expect("Ordner"))
            .expect("fixtures");
        fs::write(
            GOLDEN_DATEI,
            serde_json::to_string_pretty(&ist).expect("JSON") + "\n",
        )
        .expect("Fixture schreiben");
        return;
    }
    let soll: Value = serde_json::from_str(&fs::read_to_string(GOLDEN_DATEI).expect("Fixture"))
        .expect("Fixture ist JSON");
    for backend in ["deepseek", "kimi"] {
        assert_eq!(
            soll[backend]["exit"], 0,
            "{backend}: Fixture ist ein Erfolgslauf"
        );
        assert!(
            soll[backend] == ist[backend],
            "{backend}: Lauf weicht vom eingefrorenen Stand ab.\nsoll: {}\nist:  {}",
            soll[backend],
            ist[backend]
        );
    }
}

const GOLDEN_STROM_DATEI: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/anbieter_golden_strom.json"
);

/// Zweites Golden fuer Streaming (R23): deepseek und kimi laufen standardmaessig als Strom
/// (`stream:true`, `stream_options.include_usage`) gegen einen SSE-Fake. Das erste Golden
/// (`--stream=off`) bleibt unveraendert. Neu aufnehmen nur bewusst:
/// `KALNOR_GOLDEN_STROM_AUFNEHMEN=1 cargo test -p kalnor --test anbieter golden_strom`.
#[test]
fn golden_strom_run_deepseek_und_kimi_gleicht_dem_eingefrorenen_stand() {
    if !bwrap_da() {
        return;
    }
    let u = Umfeld::neu();
    let ist = json!({
        "deepseek": golden_lauf_modus(&u, "deepseek", "DEEPSEEK_API_KEY", true),
        "kimi": golden_lauf_modus(&u, "kimi", "KIMI_API_KEY", true),
    });
    if std::env::var_os("KALNOR_GOLDEN_STROM_AUFNEHMEN").is_some() {
        fs::write(
            GOLDEN_STROM_DATEI,
            serde_json::to_string_pretty(&ist).expect("JSON") + "\n",
        )
        .expect("Fixture schreiben");
        return;
    }
    let soll: Value =
        serde_json::from_str(&fs::read_to_string(GOLDEN_STROM_DATEI).expect("Fixture"))
            .expect("Fixture ist JSON");
    for backend in ["deepseek", "kimi"] {
        assert_eq!(soll[backend]["exit"], 0, "{backend}: Erfolgslauf");
        assert_eq!(
            soll[backend]["requests"][0]["body"]["stream"], true,
            "{backend}: Anfrage streamt"
        );
        assert!(
            soll[backend] == ist[backend],
            "{backend}: Lauf weicht vom eingefrorenen Stand ab.\nsoll: {}\nist:  {}",
            soll[backend],
            ist[backend]
        );
    }
}

/// Eingebettete Laeufe bleiben von der eigenen Datei unberuehrt: dieselben Laeufe mit einer
/// zusaetzlichen eigenen Datei oder mit einer ungueltigen Datei sind gleich dem Lauf ohne Datei
/// (der Golden-Stand bleibt unveraendert). Dass ein *ersetzender* Eintrag wirkt, prueft
/// `tests/eigene_anbieter.rs`.
#[test]
fn eigene_datei_aendert_eingebettete_laeufe_nicht() {
    if !bwrap_da() {
        return;
    }
    let u = Umfeld::neu();
    let lauf = |u: &Umfeld| {
        (
            golden_lauf(u, "deepseek", "DEEPSEEK_API_KEY"),
            golden_lauf(u, "kimi", "KIMI_API_KEY"),
        )
    };
    let vorher = lauf(&u);
    assert_eq!(vorher.0["exit"], 0, "deepseek: {}", vorher.0["stderr"]);
    assert_eq!(vorher.1["exit"], 0, "kimi: {}", vorher.1["stderr"]);
    assert!(
        !vorher.0["requests"]
            .as_array()
            .expect("Anfragen")
            .is_empty(),
        "der Fake hat keine Anfrage gesehen"
    );
    u.registry_schreiben(&datei(&[custom_proxy()]));
    assert!(vorher == lauf(&u), "Lauf mit zusaetzlicher Datei weicht ab");
    // Ungueltige Datei (Schluesselwert, fremder Host mit eingebauter Variable, kaputtes
    // JSON): eingebettete Anbieter laufen unveraendert weiter (Entscheidung P4).
    let mut fremd = custom_proxy();
    fremd["id"] = json!("deepseek");
    fremd["auth"]["key_source"]["env"] = json!("DEEPSEEK_API_KEY");
    u.registry_schreiben(&datei(&[fremd]));
    assert!(vorher == lauf(&u), "Lauf mit ungueltiger Datei weicht ab");
    fs::write(u.konfig.join("providers.v1.json"), "{ kaputt").expect("schreiben");
    assert!(vorher == lauf(&u), "Lauf mit kaputtem JSON weicht ab");
}

/// Eine ungueltige Datei macht eigene Anbieter nicht lauffaehig: `run` meldet den Grund (Exit 2),
/// ohne Netzverbindung und ohne den Schluesselwert oder Werte aus der Datei auszugeben.
#[test]
fn eigener_anbieter_aus_ungueltiger_datei_ist_nicht_lauffaehig_und_sendet_nichts() {
    let u = Umfeld::neu();
    let mut kaputt = custom_proxy();
    kaputt["base_url"] = json!("http://proxy.example.com/v1");
    kaputt["dialect"]["extra_headers"]["X-Title"] = json!(GEHEIMER_WERT);
    u.registry_schreiben(&datei(&[kaputt]));
    let lauscher = std::net::TcpListener::bind("127.0.0.1:0").expect("Lauscher");
    lauscher.set_nonblocking(true).expect("nonblocking");
    let port = lauscher.local_addr().expect("Adresse").port();
    let cwd = u.home.join("cwd");
    fs::create_dir_all(&cwd).expect("cwd");
    let o = u
        .befehl()
        .env("CUSTOM_PROXY_API_KEY", GEHEIMER_WERT)
        .env(
            "KALNOR_PROVIDER_BASE_URL",
            format!("http://127.0.0.1:{port}"),
        )
        .args([
            "run",
            "--backend",
            "custom-proxy",
            "--class",
            "external",
            "--cwd",
        ])
        .arg(&cwd)
        .args(["--", "Hallo"])
        .output()
        .expect("run");
    assert_eq!(o.status.code(), Some(2), "{}", text(&o.stderr));
    let alles = format!("{}{}", text(&o.stdout), text(&o.stderr));
    assert!(alles.contains("custom-proxy"), "{alles}");
    assert!(alles.contains("providers.v1.json"), "{alles}");
    assert!(!alles.contains(GEHEIMER_WERT), "{alles}");
    assert!(
        matches!(lauscher.accept(), Err(ref f) if f.kind() == std::io::ErrorKind::WouldBlock),
        "es gab eine Verbindung"
    );
}

// ---------------------------------------------------------------------------
// Web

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
    let mut kind = u
        .befehl()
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
        "keine Adresse"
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
    fn get(&self, pfad: &str, anmelden: bool) -> HttpResponse {
        let mut anfrage = agent()
            .get(format!("http://127.0.0.1:{}{pfad}", self.port).as_str())
            .header("Host", &format!("kalnor.localhost:{}", self.port));
        if anmelden {
            anfrage = anfrage.header("Cookie", &self.cookie);
        }
        anfrage.call().expect("GET")
    }

    fn json(&self, pfad: &str) -> (u16, Value) {
        let mut antwort = self.get(pfad, true);
        let status = antwort.status().as_u16();
        let text = antwort.body_mut().read_to_string().expect("Koerper");
        (status, serde_json::from_str(&text).expect("JSON"))
    }
}

#[test]
fn web_und_cli_liefern_dasselbe_json() {
    let u = Umfeld::neu();
    u.registry_schreiben(&datei(&[custom_proxy()]));
    let web = web_starten(&u);
    let (status, liste) = web.json("/api/providers");
    assert_eq!(status, 200);
    assert_eq!(
        liste,
        json_aus(&u.ausfuehren(&["provider", "list", "--json"]))
    );
    let (status, zeige) = web.json("/api/providers/custom-proxy");
    assert_eq!(status, 200);
    assert_eq!(
        zeige,
        json_aus(&u.ausfuehren(&["provider", "show", "custom-proxy", "--json"]))
    );
    let (status, zeige_openai) = web.json("/api/providers/openai");
    assert_eq!(status, 200);
    assert_eq!(
        zeige_openai,
        json_aus(&u.ausfuehren(&["provider", "show", "openai", "--json"]))
    );
    let (status, pruefung) = web.json("/api/providers/check");
    assert_eq!(status, 200);
    assert_eq!(
        pruefung,
        json_aus(&u.ausfuehren(&["provider", "check", "--json"]))
    );
    assert_eq!(web.json("/api/providers/gibt-es-nicht").0, 404);
    // Nie die volle URL im Web.
    assert!(!liste.to_string().contains("https://"));
    assert!(!zeige.to_string().contains("https://"));
    // Anmeldung ist Pflicht.
    for pfad in [
        "/api/providers",
        "/api/providers/check",
        "/api/providers/kimi",
    ] {
        assert_eq!(web.get(pfad, false).status().as_u16(), 401, "{pfad}");
    }
}

#[test]
fn web_meldet_eine_ungueltige_datei_als_fehler_und_check_als_ergebnis() {
    let u = Umfeld::neu();
    let mut schlecht = custom_proxy();
    schlecht["dialect"]["extra_headers"]["X-Title"] = json!(GEHEIMER_WERT);
    u.registry_schreiben(&datei(&[schlecht]));
    let web = web_starten(&u);
    let (status, w) = web.json("/api/providers");
    assert_eq!(status, 500);
    assert!(w["error"].as_str().expect("error").contains("R3 violated"));
    assert!(!w.to_string().contains(GEHEIMER_WERT));
    assert_eq!(web.json("/api/providers/kimi").0, 500);
    let (status, w) = web.json("/api/providers/check");
    assert_eq!(status, 200);
    assert_eq!(w["ok"], false);
    assert_eq!(w["registry"]["ok"], false);
}
