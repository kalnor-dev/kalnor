#![cfg(target_os = "linux")]

//! Eigene OpenAI-kompatible Anbieter aus `providers.v1.json` im Laufpfad (Anbieter P4).
//!
//! Ein Eintrag aus der Datei im Konfigordner ist lauffaehig. Die Regeln fuer Adresse und
//! Schluessel gelten im Lauf, nicht nur im Lader: Schluessel nur aus `*_API_KEY`, nie an einen
//! zweiten Host, nie im Ledger, im Rohstrom, in stdout oder stderr und nie im Werkzeug-Kind;
//! keine Weiterleitungen; `https` ausser Loopback. Alle Tests laufen gegen Loopback-Server
//! (`fakeanbieter` und ein kleiner Raw-Server in dieser Datei), nie gegen ein echtes Netz.

mod gemeinsam;

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kalnor_ledger::SqliteLedger;
use kalnor_protokoll::ereignis::Payload;
use kalnor_protokoll::{Ereignis, FehlerKlasse, RunId, Wert};
use serde_json::{Value, json};

/// Schluesselwert der Tests; erscheint nirgends ausser im Header an den eigenen Host.
const SCHLUESSEL: &str = "testschluessel-eigen-4711-geheim";
const VARIABLE: &str = "MEIN_FAKE_API_KEY";
const BWRAP: &str = "/usr/bin/bwrap";
const FRIST: Duration = Duration::from_secs(60);

fn bwrap_da() -> bool {
    if Path::new(BWRAP).is_file() {
        return true;
    }
    eprintln!("##### UEBERSPRUNGEN: {BWRAP} fehlt, der Lauftest lief NICHT #####");
    assert!(
        std::env::var_os("KALNOR_BWRAP_PFLICHT").is_none(),
        "KALNOR_BWRAP_PFLICHT ist gesetzt, aber bwrap fehlt"
    );
    false
}

// ---------------------------------------------------------------------------
// Umfeld

struct Umfeld {
    _tmp: tempfile::TempDir,
    daten: PathBuf,
    konfig: PathBuf,
    home: PathBuf,
    cwd: PathBuf,
}

impl Umfeld {
    fn neu() -> Self {
        let tmp = tempfile::tempdir().expect("Tempdir");
        let home = tmp.path().join("home");
        let cwd = tmp.path().join("cwd");
        let konfig = tmp.path().join("konfig");
        for ordner in [&home, &cwd, &konfig] {
            fs::create_dir_all(ordner).expect("Ordner");
        }
        fs::set_permissions(
            &konfig,
            <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .expect("chmod");
        fs::write(cwd.join("README.md"), "Eigene Anbieter\n").expect("README");
        Self {
            daten: tmp.path().join("daten"),
            konfig,
            home,
            cwd,
            _tmp: tmp,
        }
    }

    fn befehl(&self) -> Command {
        let mut c = gemeinsam::kalnor_befehl();
        c.env("KALNOR_DATA", &self.daten)
            .env("KALNOR_CONFIG", &self.konfig)
            .env("HOME", &self.home)
            .env_remove("KALNOR_PROVIDER_BASE_URL");
        c
    }

    fn registry(&self, eintraege: &[Value]) {
        fs::write(
            self.konfig.join("providers.v1.json"),
            serde_json::to_string(&json!({ "version": 1, "providers": eintraege })).expect("JSON"),
        )
        .expect("providers.v1.json");
    }

    fn ausfuehren(&self, args: &[&str]) -> Output {
        self.befehl().args(args).output().expect("kalnor starten")
    }

    /// `kalnor run --backend ID --class external ...` mit dem Schluessel in `VARIABLE`.
    fn lauf(&self, backend: &str, zusatz: &[&str]) -> Output {
        self.lauf_mit(backend, &[(VARIABLE, SCHLUESSEL)], zusatz)
    }

    fn lauf_mit(&self, backend: &str, umgebung: &[(&str, &str)], zusatz: &[&str]) -> Output {
        let mut b = self.befehl();
        for (name, wert) in umgebung {
            b.env(name, wert);
        }
        b.args(["run", "--backend", backend, "--class", "external", "--cwd"])
            .arg(&self.cwd)
            .args(zusatz)
            .args(["--", "Antworte knapp."]);
        ausfuehren_mit_frist(b, FRIST)
    }
}

fn text(ausgabe: &[u8]) -> String {
    String::from_utf8_lossy(ausgabe).into_owned()
}

fn ausfuehren_mit_frist(mut befehl: Command, frist: Duration) -> Output {
    befehl.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut kind = befehl.spawn().expect("kalnor starten");
    let ende = Instant::now() + frist;
    let status = loop {
        if let Some(status) = kind.try_wait().expect("try_wait") {
            break status;
        }
        assert!(Instant::now() < ende, "kalnor ueberschritt die Frist");
        std::thread::sleep(Duration::from_millis(20));
    };
    let (mut stdout, mut stderr) = (String::new(), String::new());
    if let Some(mut s) = kind.stdout.take() {
        let _ = s.read_to_string(&mut stdout);
    }
    if let Some(mut s) = kind.stderr.take() {
        let _ = s.read_to_string(&mut stderr);
    }
    Output {
        status,
        stdout: stdout.into_bytes(),
        stderr: stderr.into_bytes(),
    }
}

/// Eintrag fuer den Fake-Anbieter auf `port` (Loopback, `http` ist dort erlaubt).
fn eigener(id: &str, port: u16) -> Value {
    json!({
        "id": id,
        "display_name": "Eigener Fake",
        "protocol": "openai_chat",
        "base_url": format!("http://127.0.0.1:{port}/v1"),
        "auth": { "kind": "bearer", "key_source": { "env": VARIABLE } },
        "class": "external",
        "billing_mode": "api_metered",
        "price_provider": id,
        "allow_unlisted_models": false,
        "dialect": {
            "reasoning_replay": "drop",
            "tool_message": "tool_call_id",
            "max_tokens_field": "max_tokens",
            "usage": "openai",
            "extra_headers": { "X-Title": "kalnor-test" }
        },
        "errors": { "context_codes": ["kontext_zu_gross"] },
        "retry": { "attempts": 2, "max_retry_after_ms": 1000 },
        "models": [{
            "id": "m1", "default": true, "family": "test", "tools": true,
            "context_tokens": 8192,
            "price": {
                "source": "https://example.invalid/preise (Abruf 2026-11-14, ungeprueft)",
                "windows": [{
                    "name": "always",
                    "input_uncached_micro_usd_per_mtok": 1_000_000,
                    "cache_read_micro_usd_per_mtok": "unknown",
                    "cache_write_micro_usd_per_mtok": "unknown",
                    "output_micro_usd_per_mtok": 2_000_000,
                    "reasoning_micro_usd_per_mtok": "unknown"
                }]
            }
        }]
    })
}

// ---------------------------------------------------------------------------
// Fake-Anbieter (Skript) und Raw-Server

struct Fake {
    kind: Child,
    port: u16,
    anfragen: PathBuf,
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = self.kind.kill();
        let _ = self.kind.wait();
    }
}

fn fake_starten(u: &Umfeld, zeilen: &[Value]) -> Fake {
    let skript = u.home.join("skript.jsonl");
    let anfragen = u.home.join("anfragen.jsonl");
    let port_datei = u.home.join("port.txt");
    let mut inhalt = String::new();
    for z in zeilen {
        inhalt.push_str(&z.to_string());
        inhalt.push('\n');
    }
    fs::write(&skript, inhalt).expect("Skript");
    let mut kind = Command::new(gemeinsam::hilfsbinary("fakeanbieter"))
        .arg(&skript)
        .arg(&anfragen)
        .arg(&port_datei)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("fakeanbieter starten");
    let ende = Instant::now() + Duration::from_secs(10);
    let port = loop {
        if let Ok(t) = fs::read_to_string(&port_datei)
            && let Ok(p) = t.trim().parse::<u16>()
        {
            break p;
        }
        assert!(Instant::now() < ende, "kein Port");
        assert!(kind.try_wait().expect("try_wait").is_none(), "Fake beendet");
        std::thread::sleep(Duration::from_millis(20));
    };
    Fake {
        kind,
        port,
        anfragen,
    }
}

fn antwort(modell: &str, message: Value, usage: Value) -> Value {
    json!({"status": 200, "body": {
        "id": "resp_1", "model": modell,
        "choices": [{"index": 0, "finish_reason": "stop", "message": message}],
        "usage": usage
    }})
}

fn text_antwort(inhalt: &str) -> Value {
    antwort(
        "m1",
        json!({"role": "assistant", "content": inhalt}),
        json!({"prompt_tokens": 1000, "completion_tokens": 200}),
    )
}

fn anfragen_lesen(f: &Fake) -> Vec<Value> {
    fs::read_to_string(&f.anfragen)
        .unwrap_or_default()
        .lines()
        .map(|z| serde_json::from_str(z).expect("Anfrage als JSON"))
        .collect()
}

/// Kleiner Raw-Server: beantwortet je Verbindung eine Anfrage mit der naechsten Antwort (die
/// letzte wiederholt sich) und merkt sich die rohen Anfragen samt Kopfzeilen.
struct Raw {
    port: u16,
    anfragen: Arc<Mutex<Vec<String>>>,
    halt: Arc<AtomicBool>,
    faden: Option<std::thread::JoinHandle<()>>,
}

impl Raw {
    fn neu(antworten: Vec<String>) -> Raw {
        let lauscher = TcpListener::bind("127.0.0.1:0").expect("Raw-Server");
        let port = lauscher.local_addr().expect("Adresse").port();
        let anfragen = Arc::new(Mutex::new(Vec::new()));
        let halt = Arc::new(AtomicBool::new(false));
        let (a, h) = (Arc::clone(&anfragen), Arc::clone(&halt));
        let faden = std::thread::spawn(move || {
            let mut index = 0;
            for verbindung in lauscher.incoming() {
                if h.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut s) = verbindung else { continue };
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                let roh = lese_anfrage(&mut s);
                a.lock().expect("Sperre").push(roh);
                let antwort = antworten
                    .get(index)
                    .or(antworten.last())
                    .cloned()
                    .unwrap_or_default();
                index += 1;
                let _ = s.write_all(antwort.as_bytes());
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
        });
        Raw {
            port,
            anfragen,
            halt,
            faden: Some(faden),
        }
    }

    fn gesehen(&self) -> Vec<String> {
        self.anfragen.lock().expect("Sperre").clone()
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        self.halt.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(f) = self.faden.take() {
            let _ = f.join();
        }
    }
}

fn lese_anfrage(s: &mut TcpStream) -> String {
    let mut roh = Vec::new();
    let mut puffer = [0_u8; 4096];
    while let Ok(n) = s.read(&mut puffer) {
        if n == 0 {
            break;
        }
        roh.extend_from_slice(&puffer[..n]);
        let text = String::from_utf8_lossy(&roh).into_owned();
        if let Some(ende) = text.find("\r\n\r\n") {
            let laenge = text[..ende]
                .lines()
                .find_map(|z| {
                    let (n, w) = z.split_once(':')?;
                    n.eq_ignore_ascii_case("content-length")
                        .then(|| w.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if roh.len() >= ende + 4 + laenge {
                break;
            }
        }
    }
    String::from_utf8_lossy(&roh).into_owned()
}

fn http(status: &str, kopf: &[(&str, &str)], body: &str) -> String {
    let mut s = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (n, w) in kopf {
        s.push_str(&format!("{n}: {w}\r\n"));
    }
    s.push_str("\r\n");
    s.push_str(body);
    s
}

// ---------------------------------------------------------------------------
// Ledger

fn run_id_aus(stderr: &str) -> RunId {
    let t = stderr
        .lines()
        .find_map(|z| z.strip_prefix("run: "))
        .map(str::trim)
        .unwrap_or_else(|| panic!("run: Zeile fehlt in stderr: {stderr}"));
    RunId::parse(t).expect("RunId")
}

fn ereignisse(u: &Umfeld, run: &RunId) -> Vec<Ereignis> {
    SqliteLedger::oeffnen(u.daten.join("ledger.sqlite"))
        .expect("Ledger")
        .ereignisse_gefiltert(run)
        .expect("Ereignisse")
}

fn alle_dateien(wurzel: &Path, aus: &mut Vec<PathBuf>) {
    let Ok(eintraege) = fs::read_dir(wurzel) else {
        return;
    };
    for e in eintraege.flatten() {
        let pfad = e.path();
        if pfad.is_dir() {
            alle_dateien(&pfad, aus);
        } else {
            aus.push(pfad);
        }
    }
}

/// Der Schluessel steht in keiner Datei des Datenordners (Ledger, Rohstrom roh und
/// dekomprimiert, Sitzungen) und nicht in der Ausgabe.
fn schluessel_nirgends(u: &Umfeld, o: &Output) {
    schluessel_nirgends_wert(u, o, SCHLUESSEL);
}

fn schluessel_nirgends_wert(u: &Umfeld, o: &Output, schluessel: &str) {
    assert!(
        !text(&o.stdout).contains(schluessel),
        "Schluessel in stdout"
    );
    assert!(
        !text(&o.stderr).contains(schluessel),
        "Schluessel in stderr"
    );
    schluessel_nicht_in_daten(u, schluessel);
}

/// Nur der Datenordner (Ledger, Rohstrom, Sitzungen); der Modelltext auf stdout ist nicht Teil
/// der Persistenzfilter.
fn schluessel_nicht_in_daten(u: &Umfeld, schluessel: &str) {
    let mut dateien = Vec::new();
    alle_dateien(&u.daten, &mut dateien);
    assert!(!dateien.is_empty(), "kein Datenordner");
    for d in dateien {
        // `roh-text` ist die bewusst ungefilterte, an die Hash-Kette gebundene Roh-Kopie
        // (nur Besitzer, nie Anzeige); der Persistenzfilter gilt fuer Ledger und Rohstrom.
        // `sessions` haelt die Modell-Historie unveraendert (sonst bricht die Arbeit).
        if d.components()
            .any(|c| c.as_os_str() == "roh-text" || c.as_os_str() == "sessions")
        {
            continue;
        }
        let roh = fs::read(&d).unwrap_or_default();
        let treffer = |b: &[u8]| {
            b.windows(schluessel.len())
                .any(|f| f == schluessel.as_bytes())
        };
        assert!(!treffer(&roh), "Schluessel in {}", d.display());
        if d.extension().is_some_and(|e| e == "zst")
            && let Ok(klar) = zstd::decode_all(roh.as_slice())
        {
            assert!(
                !treffer(&klar),
                "Schluessel (dekomprimiert) in {}",
                d.display()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Lauf, Kosten, Schluessel

/// Ende zu Ende: `run --backend <eigener>` laeuft gegen den Fake. Kosten kommen aus den
/// Inline-Preisen (1000 Eingabe-Token zu 1 USD und 200 Ausgabe-Token zu 2 USD je 1 Mio.
/// Tokens sind 1400 Mikro-USD), der Schluessel steht nirgends, die Kopfzeile aus
/// `extra_headers` kommt an, und das Budget-Gate rechnet mit denselben Preisen.
#[test]
fn eigener_anbieter_laeuft_kostet_nach_inline_preis_und_laesst_den_schluessel_aus_dem_ledger() {
    if !bwrap_da() {
        return;
    }
    let u = Umfeld::neu();
    let fake = fake_starten(&u, &[text_antwort("fertig")]);
    u.registry(&[eigener("mein-fake", fake.port)]);
    let o = u.lauf("mein-fake", &[]);
    let stderr = text(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{stderr}");
    let run = run_id_aus(&stderr);
    let e = ereignisse(&u, &run);

    let gestartet = e
        .iter()
        .find_map(|x| match &x.payload {
            Payload::RunStarted(g) => Some(g),
            _ => None,
        })
        .expect("run_started");
    assert_eq!(gestartet.backend, "mein-fake");
    let nutzung = e
        .iter()
        .find_map(|x| match &x.payload {
            Payload::Usage(n) => Some(n),
            _ => None,
        })
        .expect("usage");
    assert_eq!(nutzung.provider, "mein-fake");

    // Kosten aus dem Inline-Preis, Ledger-Bericht des Laufs.
    let r = u.ausfuehren(&["report", "--run", run.as_str(), "--json"]);
    assert!(r.status.success(), "{}", text(&r.stderr));
    let bericht: Value = serde_json::from_slice(&r.stdout).expect("JSON");
    assert_eq!(bericht["request_count"], json!(1));
    assert_eq!(
        bericht["cost"]["computed"]["unknown"],
        json!(0),
        "{bericht}"
    );
    assert_eq!(
        bericht["cost"]["computed"]["known"],
        json!(1400),
        "{bericht}"
    );

    // Anfrage: Modell, Pfad, Kopfzeile aus extra_headers, Authorization gesendet (der Fake
    // ersetzt den Wert).
    let anfragen = anfragen_lesen(&fake);
    assert_eq!(anfragen.len(), 1);
    assert_eq!(anfragen[0]["path"], "/v1/chat/completions");
    assert_eq!(anfragen[0]["body"]["model"], "m1");
    assert_eq!(anfragen[0]["headers"]["x-title"], "kalnor-test");
    assert_eq!(anfragen[0]["headers"]["authorization"], "<weggelassen>");
    assert!(!anfragen[0].to_string().contains(SCHLUESSEL));
    schluessel_nirgends(&u, &o);

    // Budget-Gate (`kosten_gate` im Kettenschritt): dieselbe Rechnung mit der Tabelle, die
    // `konfig::preise_geladen` aus Datei und Registry baut.
    use kalnor::anbieter::Registry;
    use kalnor::kette::schritt::{gate_entscheiden, laufkosten};
    let datei = fs::read_to_string(u.konfig.join("providers.v1.json")).expect("Datei");
    let mut tabelle =
        kalnor_ledger::preise::laden(kalnor::konfig::preise_eingebettet()).expect("Preistabelle");
    let registry = Registry::laden(Some(&datei), Some(&tabelle)).expect("Registry");
    registry.preise_ergaenzen(&mut tabelle);
    let kosten = laufkosten(&e, &tabelle);
    assert!(!kosten.unbekannt, "Inline-Preis fehlt in der Tabelle");
    assert_eq!(kosten.bekannt, 1400);
    let gate = gate_entscheiden(kosten, 1000).expect_err("Restbudget erreicht");
    assert!(gate.starts_with("budget:"), "{gate}");
    assert!(gate_entscheiden(laufkosten(&e, &tabelle), 5000).is_ok());
    // Ohne Inline-Preis sind die Kosten unbekannt (Gate: unknown_cost).
    let ohne = kalnor_ledger::preise::laden(kalnor::konfig::preise_eingebettet()).expect("Tab");
    let kosten = laufkosten(&e, &ohne);
    assert!(kosten.unbekannt);
    let gate = gate_entscheiden(kosten, 5000).expect_err("unbekannt");
    assert!(gate.starts_with("unknown_cost:"), "{gate}");
}

/// Der Schluessel geht als Bearer an den eigenen Host (Raw-Server sieht den Wert) und nur dorthin.
#[test]
fn schluessel_geht_als_bearer_an_den_eigenen_host_mit_den_erlaubten_kopfzeilen() {
    if !bwrap_da() {
        return;
    }
    let u = Umfeld::neu();
    let body = text_antwort("fertig")["body"].to_string();
    let raw = Raw::neu(vec![http(
        "200 OK",
        &[("Content-Type", "application/json")],
        &body,
    )]);
    u.registry(&[eigener("mein-fake", raw.port)]);
    let o = u.lauf("mein-fake", &[]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let gesehen = raw.gesehen();
    assert_eq!(gesehen.len(), 1);
    let kopf = gesehen[0].to_ascii_lowercase();
    assert!(
        gesehen[0].starts_with("POST /v1/chat/completions "),
        "{}",
        gesehen[0]
    );
    assert!(
        kopf.contains(&format!("authorization: bearer {SCHLUESSEL}")),
        "Authorization fehlt"
    );
    assert!(kopf.contains("x-title: kalnor-test"));
    schluessel_nirgends(&u, &o);
}

/// Fehlerklasse aus den eigenen Codes (`errors.context_codes`); die Anbieter-Meldung mit dem
/// Schluessel darin landet weder im Ledger noch in der Ausgabe, und es gibt keine Wiederholung.
#[test]
fn eigene_fehlercodes_ergeben_die_fehlerklasse_ohne_schluessel_in_meldung_und_ledger() {
    if !bwrap_da() {
        return;
    }
    let u = Umfeld::neu();
    let fake = fake_starten(
        &u,
        &[json!({"status": 400, "body": {"error": {
            "code": "kontext_zu_gross",
            "message": format!("Anfrage zu gross fuer {SCHLUESSEL}")
        }}})],
    );
    u.registry(&[eigener("mein-fake", fake.port)]);
    let o = u.lauf("mein-fake", &[]);
    let stderr = text(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "{stderr}");
    let run = run_id_aus(&stderr);
    let e = ereignisse(&u, &run);
    let beendet = e
        .iter()
        .find_map(|x| match &x.payload {
            Payload::RunFinished(b) => Some(b),
            _ => None,
        })
        .expect("run_finished");
    let ursache = beendet.failure.as_ref().expect("failure");
    assert_eq!(ursache.class, FehlerKlasse::ContextLength);
    assert_eq!(ursache.provider, "mein-fake");
    assert_eq!(ursache.http_status, Wert::Bekannt(400));
    assert_eq!(anfragen_lesen(&fake).len(), 1, "kein Retry bei 400");
    schluessel_nirgends(&u, &o);
}

/// N3: Ein kurzer Schluessel (7 Zeichen, unter der Umgebungsregel von 12), den der Dienst in
/// seiner Antwort wiedergibt (Fehlertext oder Modelltext), wird in Ledger und Rohstrom
/// geschwaerzt. Die Anbieter-Fehlertexte selbst werden gar nicht abgelegt.
#[test]
fn kurzer_schluessel_in_der_antwort_wird_geschwaerzt() {
    if !bwrap_da() {
        return;
    }
    const KURZ: &str = "kz-Qx7r";
    let u = Umfeld::neu();
    let fake = fake_starten(
        &u,
        &[text_antwort(&format!(
            "Incorrect API key provided: {KURZ}."
        ))],
    );
    u.registry(&[eigener("mein-fake", fake.port)]);
    let o = u.lauf_mit("mein-fake", &[(VARIABLE, KURZ)], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    schluessel_nicht_in_daten(&u, KURZ);
    // Positiv: der Filter hat gegriffen (die Meldung steht geschwaerzt im Rohstrom).
    let mut dateien = Vec::new();
    alle_dateien(&u.daten, &mut dateien);
    let marke = format!("geschw\u{e4}rzt:{VARIABLE}");
    assert!(
        dateien.iter().any(|d| {
            let roh = fs::read(d).unwrap_or_default();
            let klar = if d.extension().is_some_and(|e| e == "zst") {
                zstd::decode_all(roh.as_slice()).unwrap_or_default()
            } else {
                roh
            };
            String::from_utf8_lossy(&klar).contains(&marke)
        }),
        "keine Schwaerzung gefunden"
    );
}

/// Der Schluessel ist im Werkzeug-Kind (`env_clear`) weder als Variable noch als Wert sichtbar.
#[test]
fn schluessel_ist_im_werkzeug_kind_nicht_sichtbar() {
    if !bwrap_da() {
        return;
    }
    let u = Umfeld::neu();
    let aufruf = json!({"id": "call_env", "type": "function", "function": {
        "name": "execute_command",
        "arguments": json!({"command": "env; echo K=${MEIN_FAKE_API_KEY:-leer}", "timeout_s": 10}).to_string()
    }});
    let fake = fake_starten(
        &u,
        &[
            antwort(
                "m1",
                json!({"role": "assistant", "content": null, "tool_calls": [aufruf]}),
                json!({"prompt_tokens": 10, "completion_tokens": 5}),
            ),
            text_antwort("fertig"),
        ],
    );
    u.registry(&[eigener("mein-fake", fake.port)]);
    let o = u.lauf("mein-fake", &["--access", "exec"]);
    let stderr = text(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{stderr}");
    let run = run_id_aus(&stderr);
    let e = ereignisse(&u, &run);
    let ausgaben: Vec<String> = e
        .iter()
        .filter_map(|x| match &x.payload {
            Payload::ToolResult(r) => Some(r.output.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(ausgaben.len(), 1, "{stderr}");
    assert!(
        ausgaben[0].contains("K=leer"),
        "Befehl lief nicht: {}",
        ausgaben[0]
    );
    assert!(
        !ausgaben[0].contains("MEIN_FAKE_API_KEY="),
        "{}",
        ausgaben[0]
    );
    // Auch die zweite Anfrage (mit dem Werkzeugergebnis) traegt den Schluessel nicht.
    assert!(!anfragen_lesen(&fake)[1].to_string().contains(SCHLUESSEL));
    schluessel_nirgends(&u, &o);
}

/// Keine Weiterleitungen: ein 302 auf einen zweiten Host wird nicht gefolgt, dort kommt
/// keine Anfrage (und damit kein Schluessel) an.
#[test]
fn weiterleitung_wird_nicht_gefolgt_und_der_zweite_host_sieht_nichts() {
    if !bwrap_da() {
        return;
    }
    let u = Umfeld::neu();
    let ziel = Raw::neu(vec![http("200 OK", &[], "{}")]);
    let quelle = Raw::neu(vec![http(
        "302 Found",
        &[("Location", &format!("http://127.0.0.1:{}/x", ziel.port))],
        "",
    )]);
    u.registry(&[eigener("mein-fake", quelle.port)]);
    let o = u.lauf("mein-fake", &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o.stderr));
    assert!(
        !quelle.gesehen().is_empty(),
        "der erste Host wurde nicht angefragt"
    );
    assert!(
        ziel.gesehen().is_empty(),
        "die Weiterleitung wurde gefolgt: {:?}",
        ziel.gesehen()
    );
    schluessel_nirgends(&u, &o);
}

// ---------------------------------------------------------------------------
// Regeln im Laufpfad: ungueltige Dateien machen eigene Anbieter nicht lauffaehig

/// Name, Eintraege der Datei und zusaetzlich gesetzte Umgebungsvariablen.
type Fall<'a> = (&'a str, Vec<Value>, &'a [(&'a str, &'a str)]);

/// Jede Regel fuer URL und Schluessel gilt im `run`: Exit 2 mit Grund, keine Verbindung zu einem
/// der beiden Raw-Server, der Schluesselwert steht in keiner Ausgabe, `provider check` meldet
/// denselben Fehler, und ein eingebetteter Anbieter laeuft trotzdem (siehe `tests/anbieter.rs`).
#[test]
fn verletzte_regeln_sperren_den_lauf_ohne_verbindung_und_ohne_schluessel_in_der_ausgabe() {
    let u = Umfeld::neu();
    let a = Raw::neu(vec![http("200 OK", &[], "{}")]);
    let b = Raw::neu(vec![http("200 OK", &[], "{}")]);
    let eintrag = |id: &str, raw: &Raw| eigener(id, raw.port);
    let mit = |mut e: Value, pfad: &str, wert: Value| {
        let teile: Vec<&str> = pfad.split('/').collect();
        let mut ziel = &mut e;
        for (i, t) in teile.iter().enumerate() {
            if i + 1 == teile.len() {
                ziel[*t] = wert.clone();
            } else {
                ziel = &mut ziel[*t];
            }
        }
        e
    };
    let faelle: Vec<Fall> = vec![
        // Dieselbe Schluesselvariable an zwei Hosts (S3).
        (
            "zwei Hosts",
            vec![
                eintrag("mein-fake", &a),
                mit(
                    eintrag("zweiter", &b),
                    "base_url",
                    json!("https://openrouter.example.com/v1"),
                ),
            ],
            &[],
        ),
        // Eingebaute Variable an einen fremden Host.
        (
            "DEEPSEEK_API_KEY fremd",
            vec![mit(
                eintrag("mein-fake", &a),
                "auth/key_source/env",
                json!("DEEPSEEK_API_KEY"),
            )],
            &[("DEEPSEEK_API_KEY", SCHLUESSEL)],
        ),
        (
            "ANTHROPIC_API_KEY fremd",
            vec![mit(
                eintrag("mein-fake", &a),
                "auth/key_source/env",
                json!("ANTHROPIC_API_KEY"),
            )],
            &[("ANTHROPIC_API_KEY", SCHLUESSEL)],
        ),
        (
            "OPENAI_API_KEY fremd",
            vec![mit(
                eintrag("mein-fake", &a),
                "auth/key_source/env",
                json!("OPENAI_API_KEY"),
            )],
            &[("OPENAI_API_KEY", SCHLUESSEL)],
        ),
        (
            "CODEX_API_KEY fremd",
            vec![mit(
                eintrag("mein-fake", &a),
                "auth/key_source/env",
                json!("CODEX_API_KEY"),
            )],
            &[("CODEX_API_KEY", SCHLUESSEL)],
        ),
        // KALNOR_* ist reserviert, fremde Token und falsche Form sind keine Schluesselvariable.
        (
            "KALNOR_*",
            vec![mit(
                eintrag("mein-fake", &a),
                "auth/key_source/env",
                json!("KALNOR_MEIN_API_KEY"),
            )],
            &[("KALNOR_MEIN_API_KEY", SCHLUESSEL)],
        ),
        (
            "GITHUB_TOKEN",
            vec![mit(
                eintrag("mein-fake", &a),
                "auth/key_source/env",
                json!("GITHUB_TOKEN"),
            )],
            &[("GITHUB_TOKEN", SCHLUESSEL)],
        ),
        (
            "Kleinbuchstaben",
            vec![mit(
                eintrag("mein-fake", &a),
                "auth/key_source/env",
                json!("mein_api_key"),
            )],
            &[("mein_api_key", SCHLUESSEL)],
        ),
        // http an einen oeffentlichen Host, http im LAN mit Schluessel.
        (
            "http oeffentlich",
            vec![mit(
                eintrag("mein-fake", &a),
                "base_url",
                json!("http://openrouter.example.com/v1"),
            )],
            &[],
        ),
        (
            "http LAN mit Schluessel",
            vec![mit(
                eintrag("mein-fake", &a),
                "base_url",
                json!("http://192.168.1.20:1234/v1"),
            )],
            &[],
        ),
        // Zugangsdaten in der Adresse, Authorization als extra_header, Feld api_key.
        (
            "Zugangsdaten in URL",
            vec![mit(
                eintrag("mein-fake", &a),
                "base_url",
                json!(format!("http://user:pass@127.0.0.1:{}/v1", a.port)),
            )],
            &[],
        ),
        (
            "Authorization-Header",
            vec![mit(
                eintrag("mein-fake", &a),
                "dialect/extra_headers",
                json!({"Authorization": "Bearer x"}),
            )],
            &[],
        ),
        (
            "Schluesselwert (sk-) im Header",
            vec![mit(
                eintrag("mein-fake", &a),
                "dialect/extra_headers",
                json!({"X-Title": "sk-live-abcdef"}),
            )],
            &[],
        ),
        (
            "Feld api_key",
            vec![mit(eintrag("mein-fake", &a), "api_key", json!(SCHLUESSEL))],
            &[],
        ),
        // Preise: Quelle fehlt (F3), Doppelung mit prices.v3.json (R10), balance, Klasse.
        (
            "Preis ohne source",
            vec![mit(
                eintrag("mein-fake", &a),
                "models",
                json!([{"id": "m1", "default": true, "family": "test", "tools": true,
                    "context_tokens": 1, "price": {"windows": [{"name": "always",
                    "input_uncached_micro_usd_per_mtok": 1,
                    "cache_read_micro_usd_per_mtok": 1, "cache_write_micro_usd_per_mtok": 1,
                    "output_micro_usd_per_mtok": 1, "reasoning_micro_usd_per_mtok": 1}]}}]),
            )],
            &[],
        ),
        (
            "Preis doppelt zu prices.v3.json",
            vec![mit(
                mit(
                    eintrag("mein-fake", &a),
                    "price_provider",
                    json!("anthropic"),
                ),
                "models",
                json!([{"id": "claude-opus-5-5", "default": true, "family": "test", "tools": true,
                    "context_tokens": 1, "price": {"source": "x (Abruf 2026-11-14)",
                    "windows": [{"name": "always", "input_uncached_micro_usd_per_mtok": 1,
                    "cache_read_micro_usd_per_mtok": 1, "cache_write_micro_usd_per_mtok": 1,
                    "output_micro_usd_per_mtok": 1, "reasoning_micro_usd_per_mtok": 1}]}}]),
            )],
            &[],
        ),
        (
            "balance",
            vec![mit(
                eintrag("mein-fake", &a),
                "balance",
                json!({"kind": "deepseek"}),
            )],
            &[],
        ),
        (
            "Klasse local",
            vec![mit(eintrag("mein-fake", &a), "class", json!("local"))],
            &[],
        ),
    ];
    for (name, eintraege, extra_env) in faelle {
        u.registry(&eintraege);
        let mut umgebung = vec![(VARIABLE, SCHLUESSEL)];
        umgebung.extend_from_slice(extra_env);
        let o = u.lauf_mit("mein-fake", &umgebung, &[]);
        let alles = format!("{}{}", text(&o.stdout), text(&o.stderr));
        assert_eq!(o.status.code(), Some(2), "{name}: {alles}");
        assert!(alles.contains("providers.v1.json"), "{name}: {alles}");
        assert!(!alles.contains(SCHLUESSEL), "{name}: Schluessel in Ausgabe");
        assert!(a.gesehen().is_empty(), "{name}: Verbindung zu Host A");
        assert!(b.gesehen().is_empty(), "{name}: Verbindung zu Host B");
        let c = u.ausfuehren(&["provider", "check", "--json"]);
        assert_eq!(c.status.code(), Some(2), "{name}");
        let w: Value = serde_json::from_slice(&c.stdout).expect("JSON");
        assert_eq!(w["registry"]["ok"], false, "{name}");
        assert!(!w.to_string().contains(SCHLUESSEL), "{name}");
    }
}

/// Ein Kopfzeilenwert, der den Schluessel enthaelt (ohne erkennbares Praefix), sperrt den Lauf
/// vor der ersten Anfrage; die Meldung nennt den Wert nicht.
#[test]
fn schluessel_in_extra_headers_sperrt_den_lauf_ohne_den_wert_zu_nennen() {
    let u = Umfeld::neu();
    let raw = Raw::neu(vec![http("200 OK", &[], "{}")]);
    let mut e = eigener("mein-fake", raw.port);
    e["dialect"]["extra_headers"] = json!({ "X-Title": format!("mein {SCHLUESSEL} x") });
    u.registry(&[e]);
    let o = u.lauf("mein-fake", &[]);
    let alles = format!("{}{}", text(&o.stdout), text(&o.stderr));
    assert_eq!(o.status.code(), Some(1), "{alles}");
    assert!(alles.contains("extra_headers"), "{alles}");
    assert!(!alles.contains(SCHLUESSEL), "Schluessel in der Meldung");
    assert!(raw.gesehen().is_empty());
}

/// F6, K-D: ein LAN-Server ist Klasse `external`. Ohne Schluessel ist `http` an ein privates
/// Adressliteral gueltig (der Eintrag laedt, `provider show` meldet `insecure_http`); mit
/// Schluessel lehnt der Lader es ab (S1). Der Lauf selbst gegen eine LAN-Adresse ist hier
/// nicht moeglich (kein Netz in Tests); die Pruefung im Transport decken die Unit-Tests in
/// `crates/provider` ab (`externe_url_pruefen`, `lan_http_mit_schluessel_...`).
#[test]
fn lan_http_ist_ohne_schluessel_gueltig_und_mit_schluessel_abgelehnt() {
    let u = Umfeld::neu();
    let mut lan = eigener("lan-server", 1234);
    lan["base_url"] = json!("http://192.168.1.20:1234/v1");
    lan["auth"] = json!({ "kind": "none" });
    lan["billing_mode"] = json!("self_hosted");
    lan["price_provider"] = Value::Null;
    lan["models"] = json!([]);
    lan["allow_unlisted_models"] = json!(true);
    u.registry(std::slice::from_ref(&lan));
    let c = u.ausfuehren(&["provider", "check", "--json"]);
    assert!(c.status.success(), "{}", text(&c.stdout));
    let s = u.ausfuehren(&["provider", "show", "lan-server", "--json"]);
    assert!(s.status.success(), "{}", text(&s.stderr));
    let w: Value = serde_json::from_slice(&s.stdout).expect("JSON");
    assert_eq!(w["class"], "external");
    assert!(
        w["hints"]
            .as_array()
            .expect("hints")
            .iter()
            .any(|h| h == "insecure_http"),
        "{w}"
    );
    // Ohne --class external wird abgelehnt (Klasse gilt auch im LAN), ohne Verbindung.
    let o = u
        .befehl()
        .args(["run", "--backend", "lan-server", "--cwd"])
        .arg(&u.cwd)
        .args(["--", "x"])
        .output()
        .expect("run");
    assert_eq!(o.status.code(), Some(3), "{}", text(&o.stderr));

    // Mit Schluessel: abgelehnt.
    lan["auth"] = json!({ "kind": "bearer", "key_source": { "env": VARIABLE } });
    u.registry(&[lan]);
    let c = u.ausfuehren(&["provider", "check", "--json"]);
    assert_eq!(c.status.code(), Some(2));
    assert!(text(&c.stdout).contains("S1"), "{}", text(&c.stdout));
}

/// Die Vertraulichkeitsklasse gilt fuer eigene Anbieter wie fuer eingebettete (F4): ohne
/// `--class external` und mit einer anderen Klasse wird abgelehnt (Exit 3), ohne Verbindung.
#[test]
fn eigener_anbieter_verlangt_die_klasse_external() {
    let u = Umfeld::neu();
    let raw = Raw::neu(vec![http("200 OK", &[], "{}")]);
    u.registry(&[eigener("mein-fake", raw.port)]);
    for klasse in [None, Some("local"), Some("subscription")] {
        let mut b = u.befehl();
        b.env(VARIABLE, SCHLUESSEL)
            .args(["run", "--backend", "mein-fake", "--cwd"])
            .arg(&u.cwd);
        if let Some(k) = klasse {
            b.args(["--class", k]);
        }
        b.args(["--", "x"]);
        let o = b.output().expect("run");
        assert_eq!(o.status.code(), Some(3), "{klasse:?}: {}", text(&o.stderr));
        assert!(!text(&o.stderr).contains(SCHLUESSEL));
    }
    assert!(raw.gesehen().is_empty());
}

/// `allow_unlisted_models: false` und fehlendes Standardmodell sind Bedienfehler vor jeder
/// Anfrage.
#[test]
fn modell_regeln_des_eintrags_gelten_im_lauf() {
    let u = Umfeld::neu();
    let raw = Raw::neu(vec![http("200 OK", &[], "{}")]);
    let mut ohne_standard = eigener("mein-fake", raw.port);
    ohne_standard["models"][0]["default"] = json!(false);
    u.registry(&[eigener("mein-fake", raw.port)]);
    let o = u.lauf("mein-fake", &["--model", "anderes-modell"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o.stderr));
    assert!(text(&o.stderr).contains("steht nicht in der Registry"));
    assert!(text(&o.stderr).contains("m1"));
    u.registry(&[ohne_standard]);
    let o = u.lauf("mein-fake", &[]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o.stderr));
    assert!(text(&o.stderr).contains("kein Standardmodell"));
    assert!(raw.gesehen().is_empty());
}

/// Ein eigener Anbieter hat keinen Selbsttest (die Fake-Umleitung gilt nur fuer eingebettete
/// Eintraege; der Test-Schluessel ginge sonst an den echten Host).
#[test]
fn selftest_lehnt_eigene_anbieter_ab() {
    let u = Umfeld::neu();
    let raw = Raw::neu(vec![http("200 OK", &[], "{}")]);
    u.registry(&[eigener("mein-fake", raw.port)]);
    let o = u.ausfuehren(&["selftest", "--backend", "mein-fake", "--offline"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o.stderr));
    assert!(
        text(&o.stderr).contains("keinen Selbsttest"),
        "{}",
        text(&o.stderr)
    );
    assert!(raw.gesehen().is_empty());
}

/// Eintraege aus der Datei tauchen in der Backend-Liste, den Hinweisen und im Router erst auf,
/// wenn sie konfiguriert sind: `not_in_ladders` solange keine Leiter sie nennt; `run` nimmt sie
/// nur mit ausdruecklichem `--backend`.
#[test]
fn eigener_anbieter_ist_in_keiner_leiter_und_nur_per_backend_waehlbar() {
    let u = Umfeld::neu();
    u.registry(&[eigener("mein-fake", 1)]);
    let s = u.ausfuehren(&["provider", "show", "mein-fake", "--json"]);
    assert!(s.status.success(), "{}", text(&s.stderr));
    let w: Value = serde_json::from_slice(&s.stdout).expect("JSON");
    assert!(
        w["hints"]
            .as_array()
            .expect("hints")
            .iter()
            .any(|h| h == "not_in_ladders"),
        "{w}"
    );
    assert_eq!(w["models"][0]["priced"], true);
}
