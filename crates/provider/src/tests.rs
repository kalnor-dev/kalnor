//! Unit-Tests des Provider-Adapters mit einer HTTP-Transport-Attrappe ohne
//! echte Sockets oder Netz. Die Werkzeug-Ausfuehrung ist ebenfalls eine
//! Attrappe; cgroup und bwrap bleiben aussen vor.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protokoll::ereignis::{LaufEndStatus, Payload};
use kalnor_protokoll::vertrag::pruefe_vertrag;
use kalnor_protokoll::{Ereignis, RunId, Wert};
use kalnor_runner::Abbruch;
use serde_json::{Value, json};

use crate::client::{ApiAntwort, ChatTransport};
use crate::fehler::ProviderFehler;
use crate::profil::AnbieterProfil;
use crate::schleife::{ProviderLaufSpez, WerkzeugAusfuehrer};
use crate::werkzeug_kind::WerkzeugErgebnis;

struct FakeAntwort {
    status: u16,
    koerper: Value,
    retry_after: Option<u64>,
}

impl FakeAntwort {
    fn ok(koerper: Value) -> FakeAntwort {
        FakeAntwort {
            status: 200,
            koerper,
            retry_after: None,
        }
    }

    fn status(status: u16, koerper: Value) -> FakeAntwort {
        FakeAntwort {
            status,
            koerper,
            retry_after: None,
        }
    }

    fn mit_retry_after(mut self, sekunden: u64) -> FakeAntwort {
        self.retry_after = Some(sekunden);
        self
    }
}

struct FakeTransport {
    antworten: Mutex<VecDeque<FakeAntwort>>,
    anfragen: Mutex<Vec<String>>,
}

impl FakeTransport {
    fn neu(antworten: Vec<FakeAntwort>) -> Arc<FakeTransport> {
        Arc::new(FakeTransport {
            antworten: Mutex::new(VecDeque::from(antworten)),
            anfragen: Mutex::new(Vec::new()),
        })
    }

    fn anfragen(&self) -> Vec<String> {
        self.anfragen.lock().unwrap().clone()
    }
}

impl ChatTransport for FakeTransport {
    fn post_json(
        &self,
        _url: &str,
        _profil: &AnbieterProfil,
        _schluessel: &str,
        koerper: &Value,
    ) -> Result<ApiAntwort, ProviderFehler> {
        let anfrage = serde_json::to_string(koerper)?;
        self.anfragen.lock().unwrap().push(anfrage);
        let antwort = self
            .antworten
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| FakeAntwort::status(500, json!({})));
        let code = antwort
            .koerper
            .pointer("/error/code")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                antwort
                    .koerper
                    .pointer("/error/type")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
        let text = antwort
            .koerper
            .pointer("/error/message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| antwort.koerper.to_string());
        Ok(ApiAntwort {
            status: antwort.status,
            koerper: antwort.koerper,
            fehler_code: code,
            fehler_text: text,
            retry_after: antwort.retry_after,
        })
    }
}

struct MockWerkzeug;

impl WerkzeugAusfuehrer for MockWerkzeug {
    fn ausfuehren(
        &mut self,
        _name: &str,
        _argumente: &Value,
        _frist: Duration,
        _abbruch: &Abbruch,
    ) -> Result<WerkzeugErgebnis, ProviderFehler> {
        Ok(WerkzeugErgebnis {
            inhalt: "datei-inhalt".to_owned(),
            fehler: None,
            exit_code: None,
        })
    }

    fn beenden(&mut self, _frist: Duration) -> Result<(), ProviderFehler> {
        Ok(())
    }
}

/// Transport, der immer denselben Fehler liefert; zaehlt seine Aufrufe.
struct FehlerTransport {
    aufrufe: Mutex<usize>,
    fehler: ProviderFehler,
}

impl FehlerTransport {
    fn neu(fehler: ProviderFehler) -> Arc<FehlerTransport> {
        Arc::new(FehlerTransport {
            aufrufe: Mutex::new(0),
            fehler,
        })
    }

    fn aufrufe(&self) -> usize {
        *self.aufrufe.lock().unwrap()
    }
}

impl ChatTransport for FehlerTransport {
    fn post_json(
        &self,
        _url: &str,
        _profil: &AnbieterProfil,
        _schluessel: &str,
        _koerper: &Value,
    ) -> Result<ApiAntwort, ProviderFehler> {
        *self.aufrufe.lock().unwrap() += 1;
        Err(self.fehler.clone())
    }
}

fn nachricht_assistent_tool_call(id: &str, name: &str, reasoning: Option<&str>) -> Value {
    let mut nachricht = json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{
            "id": id,
            "type": "function",
            "function": {"name": name, "arguments": "{\"path\":\"README.md\"}"}
        }]
    });
    if let Some(reasoning) = reasoning {
        nachricht["reasoning_content"] = json!(reasoning);
    }
    nachricht
}

fn nachricht_assistent_text(text: &str, reasoning: Option<&str>) -> Value {
    let mut nachricht = json!({"role": "assistant", "content": text});
    if let Some(reasoning) = reasoning {
        nachricht["reasoning_content"] = json!(reasoning);
    }
    nachricht
}

fn antwort_koerper(id: &str, modell: &str, message: Value, usage: Value) -> Value {
    json!({"id": id, "model": modell, "choices": [{"message": message}], "usage": usage})
}

fn deepseek_usage() -> Value {
    json!({
        "prompt_tokens": 1000,
        "prompt_cache_hit_tokens": 400,
        "prompt_cache_miss_tokens": 600,
        "completion_tokens": 200,
        "completion_tokens_details": {"reasoning_tokens": 50}
    })
}

fn kimi_usage() -> Value {
    json!({
        "prompt_tokens": 1000,
        "prompt_tokens_details": {"cached_tokens": 400, "cache_write_tokens": 100},
        "completion_tokens": 200,
        "completion_tokens_details": {"reasoning_tokens": 50}
    })
}

fn lokal_usage() -> Value {
    json!({
        "prompt_tokens": 1000,
        "prompt_tokens_details": {"cached_tokens": 0},
        "completion_tokens": 200,
        "total_tokens": 1200
    })
}

fn lauf_spez(
    temp: &Path,
    profil: AnbieterProfil,
    schluessel: &str,
    max_runden: usize,
) -> ProviderLaufSpez {
    let mut spez = ProviderLaufSpez::neu(
        RunId::neu().unwrap(),
        std::env::current_exe().unwrap(),
        "lies README.md".to_owned(),
        profil,
        schluessel.to_owned(),
        temp.to_path_buf(),
    );
    spez.max_runden = max_runden;
    spez.rohstrom_verzeichnis = Some(temp.join("roh"));
    spez
}

fn lauf_oeffnen(temp: &Path) -> Arc<SqliteLedger> {
    Arc::new(SqliteLedger::oeffnen(temp.join("ledger.sqlite")).unwrap())
}

fn ereignisse(lauf: &SqliteLedger, run_id: &RunId) -> Vec<Ereignis> {
    lauf.ereignisse(run_id).unwrap()
}

fn assert_ereignisse_schema_gueltig(ereignisse: &[Ereignis]) {
    for ereignis in ereignisse {
        let wert = serde_json::to_value(ereignis).unwrap();
        pruefe_vertrag("event", &wert)
            .unwrap_or_else(|fehler| panic!("Ereignis verletzt den Vertrag: {fehler}: {wert}"));
    }
}

fn lauf_ausfuehren<T: ChatTransport + Send + Sync + 'static>(
    lauf: &Arc<SqliteLedger>,
    spez: &ProviderLaufSpez,
    transport: Arc<T>,
) -> crate::schleife::ProviderLaufErgebnis {
    crate::schleife::provider_lauf(lauf, spez, transport, |_| Ok(MockWerkzeug), &Abbruch::neu())
        .unwrap()
}

#[test]
fn blockierte_rohdatei_beendet_werkzeug_und_lauf_ohne_anfrage() {
    use kalnor_ledger::StateStore;

    struct Zeuge(Arc<std::sync::atomic::AtomicBool>);
    impl WerkzeugAusfuehrer for Zeuge {
        fn ausfuehren(
            &mut self,
            _: &str,
            _: &Value,
            _: Duration,
            _: &Abbruch,
        ) -> Result<WerkzeugErgebnis, ProviderFehler> {
            panic!("kein Werkzeug bei blockierter Rohdatei")
        }

        fn beenden(&mut self, _: Duration) -> Result<(), ProviderFehler> {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), AnbieterProfil::lokal("qwen".to_owned()), "", 1);
    let ziel = temp
        .path()
        .join("roh")
        .join(format!("{}.provider.zst", spez.run_id));
    std::fs::create_dir_all(&ziel).unwrap();
    let transport = FakeTransport::neu(vec![]);
    let beendet = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ergebnis = crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport.clone(),
        |_| Ok(Zeuge(beendet.clone())),
        &Abbruch::neu(),
    )
    .unwrap();
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert!(
        matches!(ergebnis.beendet.detail, Wert::Bekannt(ref text) if text.starts_with("rohstrom:"))
    );
    assert!(beendet.load(std::sync::atomic::Ordering::SeqCst));
    assert!(transport.anfragen().is_empty());
    assert!(ziel.is_dir());
    let zustand = lauf.zustand(&spez.run_id).unwrap();
    assert_eq!(zustand.zustand, "failed");
    assert!(zustand.lease.is_none());
    assert_eq!(
        ereignisse(&lauf, &spez.run_id)
            .iter()
            .filter(|e| matches!(e.payload, Payload::RunFinished(_)))
            .count(),
        1
    );
}

#[test]
fn deepseek_werkzeugrunde_gibt_reasoning_content_zurueck() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FakeTransport::neu(vec![
        FakeAntwort::ok(antwort_koerper(
            "resp_1",
            "deepseek-flash",
            nachricht_assistent_tool_call("call_1", "read_file", Some("denke-1")),
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "resp_2",
            "deepseek-flash",
            nachricht_assistent_text("fertig", None),
            deepseek_usage(),
        )),
    ]);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 20);
    let run_id = spez.run_id.clone();
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);

    let anfragen = transport.anfragen();
    assert_eq!(anfragen.len(), 2);
    let zweite: Value = serde_json::from_str(&anfragen[1]).unwrap();
    let nachrichten = zweite["messages"].as_array().unwrap();
    let assistant = nachrichten
        .iter()
        .find(|nachricht| nachricht["role"] == "assistant")
        .unwrap();
    assert_eq!(assistant["reasoning_content"], json!("denke-1"));
    let tool = nachrichten
        .iter()
        .find(|nachricht| nachricht["role"] == "tool")
        .unwrap();
    assert_eq!(tool["tool_call_id"], json!("call_1"));
    assert!(tool.get("name").is_none());

    let ereignisse = ereignisse(&lauf, &run_id);
    assert_ereignisse_schema_gueltig(&ereignisse);
    assert!(
        ereignisse
            .iter()
            .any(|ereignis| matches!(&ereignis.payload, Payload::ToolCall(_)))
    );
    assert!(
        ereignisse
            .iter()
            .any(|ereignis| matches!(&ereignis.payload, Payload::AssistantText(_)))
    );
    assert_eq!(
        ereignisse
            .iter()
            .filter(|ereignis| matches!(&ereignis.payload, Payload::Usage(_)))
            .count(),
        2
    );
}

fn ereignis_art(payload: &Payload) -> String {
    match payload {
        Payload::AssistantText(text) => format!("assistant_text:{}", text.text),
        Payload::ToolCall(_) => "tool_call".to_owned(),
        Payload::ToolResult(_) => "tool_result".to_owned(),
        _ => String::new(),
    }
}

fn text_und_werkzeug_folge(ereignisse: &[Ereignis]) -> Vec<String> {
    ereignisse
        .iter()
        .map(|e| ereignis_art(&e.payload))
        .filter(|art| !art.is_empty())
        .collect()
}

#[test]
fn begleittext_in_werkzeugrunde_landet_vor_dem_tool_call_im_ledger() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let mut runde1 = nachricht_assistent_tool_call("call_1", "read_file", None);
    runde1["content"] = json!("Ich lese jetzt die Datei.");
    let transport = FakeTransport::neu(vec![
        FakeAntwort::ok(antwort_koerper(
            "resp_1",
            "deepseek-flash",
            runde1,
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "resp_2",
            "deepseek-flash",
            nachricht_assistent_text("fertig", None),
            deepseek_usage(),
        )),
    ]);
    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "k", 20);
    let run_id = spez.run_id.clone();
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport);
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);

    let ereignisse = ereignisse(&lauf, &run_id);
    assert_ereignisse_schema_gueltig(&ereignisse);
    assert_eq!(
        text_und_werkzeug_folge(&ereignisse),
        [
            "assistant_text:Ich lese jetzt die Datei.",
            "tool_call",
            "tool_result",
            "assistant_text:fertig"
        ]
    );
}

#[test]
fn leerer_oder_whitespace_content_in_werkzeugrunde_erzeugt_kein_ereignis() {
    for inhalt in [json!(null), json!(""), json!("  \n ")] {
        let temp = tempfile::tempdir().unwrap();
        let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
        let mut runde1 = nachricht_assistent_tool_call("call_1", "read_file", None);
        runde1["content"] = inhalt;
        let transport = FakeTransport::neu(vec![
            FakeAntwort::ok(antwort_koerper(
                "resp_1",
                "deepseek-flash",
                runde1,
                deepseek_usage(),
            )),
            FakeAntwort::ok(antwort_koerper(
                "resp_2",
                "deepseek-flash",
                nachricht_assistent_text("fertig", None),
                deepseek_usage(),
            )),
        ]);
        let lauf = lauf_oeffnen(temp.path());
        let spez = lauf_spez(temp.path(), profil, "k", 20);
        let run_id = spez.run_id.clone();
        lauf_ausfuehren(&lauf, &spez, transport);
        assert_eq!(
            text_und_werkzeug_folge(&ereignisse(&lauf, &run_id)),
            ["tool_call", "tool_result", "assistant_text:fertig"]
        );
    }
}

#[test]
fn kimi_werkzeugrunde_haengt_nachricht_unveraendert_an() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::kimi("kimi-k3.1-pro".to_owned());
    let transport = FakeTransport::neu(vec![
        FakeAntwort::ok(antwort_koerper(
            "resp_1",
            "kimi-k3.1-pro",
            nachricht_assistent_tool_call("call_1", "read_file", Some("denke-kimi")),
            kimi_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "resp_2",
            "kimi-k3.1-pro",
            nachricht_assistent_text("fertig", None),
            kimi_usage(),
        )),
    ]);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 20);
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);

    let anfragen = transport.anfragen();
    assert_eq!(anfragen.len(), 2);
    let zweite: Value = serde_json::from_str(&anfragen[1]).unwrap();
    let nachrichten = zweite["messages"].as_array().unwrap();
    let assistant = nachrichten
        .iter()
        .find(|nachricht| nachricht["role"] == "assistant")
        .unwrap();
    assert_eq!(assistant["reasoning_content"], json!("denke-kimi"));
    assert_eq!(assistant["tool_calls"][0]["id"], json!("call_1"));
    let tool = nachrichten
        .iter()
        .find(|nachricht| nachricht["role"] == "tool")
        .unwrap();
    assert_eq!(tool["name"], json!("read_file"));
    assert_eq!(tool["tool_call_id"], json!("call_1"));
}

#[test]
fn antwort_ohne_werkzeuge_beendet_die_schleife() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FakeTransport::neu(vec![FakeAntwort::ok(antwort_koerper(
        "resp_1",
        "deepseek-flash",
        nachricht_assistent_text("fertig", None),
        deepseek_usage(),
    ))]);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 20);
    let run_id = spez.run_id.clone();
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    assert_eq!(transport.anfragen().len(), 1);

    let ereignisse = ereignisse(&lauf, &run_id);
    assert!(
        ereignisse
            .iter()
            .any(|ereignis| matches!(&ereignis.payload, Payload::AssistantText(_)))
    );
    assert!(
        !ereignisse
            .iter()
            .any(|ereignis| matches!(&ereignis.payload, Payload::ToolCall(_)))
    );
}

#[test]
fn zugriff_none_sendet_keine_werkzeuge_und_weist_erfundene_aufrufe_ab() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    // Das Modell erfindet trotzdem einen Aufruf; danach antwortet es mit Text.
    let transport = FakeTransport::neu(vec![
        FakeAntwort::ok(antwort_koerper(
            "resp_1",
            "deepseek-flash",
            nachricht_assistent_tool_call("call_1", "read_file", None),
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "resp_2",
            "deepseek-flash",
            nachricht_assistent_text("fertig", None),
            deepseek_usage(),
        )),
    ]);
    let lauf = lauf_oeffnen(temp.path());
    let mut spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 20);
    spez.zugriff = crate::profil::Zugriff::Kein;
    let run_id = spez.run_id.clone();
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    let anfragen = transport.anfragen();
    assert_eq!(anfragen.len(), 2);
    for anfrage in &anfragen {
        let koerper: Value = serde_json::from_str(anfrage).unwrap();
        assert!(koerper.get("tools").is_none(), "{anfrage}");
        assert!(koerper.get("tool_choice").is_none());
        let system = koerper["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("keine Werkzeuge"), "{system}");
    }
    // Der erfundene Aufruf lief nicht (MockWerkzeug antwortet sonst mit Inhalt), sondern
    // endete mit einem Fehler-Ergebnis.
    let fehler = ereignisse(&lauf, &run_id)
        .into_iter()
        .any(|e| matches!(&e.payload, Payload::ToolResult(r) if r.is_error == Wert::Bekannt(true)));
    assert!(fehler);
}

#[test]
fn zugriff_parsen_kennt_none() {
    use crate::profil::Zugriff;
    assert_eq!(Zugriff::parsen(Some("none")).unwrap(), Zugriff::Kein);
    assert_eq!(Zugriff::Kein.name(), "none");
    assert!(!Zugriff::Kein.schreibt() && !Zugriff::Kein.fuehrt_aus());
}

#[test]
fn vierhundertneunundzwanzig_wird_wiederholt() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FakeTransport::neu(vec![
        FakeAntwort::status(429, json!({"error": {"message": "rate limit"}})),
        FakeAntwort::ok(antwort_koerper(
            "resp_2",
            "deepseek-flash",
            nachricht_assistent_text("fertig", None),
            deepseek_usage(),
        )),
    ]);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 20);
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    assert_eq!(transport.anfragen().len(), 2);
}

#[test]
fn deepseek_vierhundertzwei_bricht_sofort_mit_guthaben_ab() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FakeTransport::neu(vec![FakeAntwort::status(
        402,
        json!({"error": {"message": "leer"}}),
    )]);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 20);
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert_eq!(
        ergebnis.beendet.detail,
        Wert::Bekannt("guthaben".to_owned())
    );
    assert_eq!(transport.anfragen().len(), 1);
}

#[test]
fn kimi_exceeded_current_quota_bricht_sofort_ab() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::kimi("kimi-k3.1-pro".to_owned());
    let transport = FakeTransport::neu(vec![FakeAntwort::status(
        429,
        json!({"error": {"code": "exceeded_current_quota_error", "message": "leer"}}),
    )]);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 20);
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(
        ergebnis.beendet.detail,
        Wert::Bekannt("guthaben".to_owned())
    );
    assert_eq!(transport.anfragen().len(), 1);
}

#[test]
fn dauerhafter_serverfehler_wird_dreimal_versucht() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FakeTransport::neu(vec![
        FakeAntwort::status(500, json!({"error": {"message": "kaputt"}})),
        FakeAntwort::status(500, json!({"error": {"message": "kaputt"}})),
        FakeAntwort::status(500, json!({"error": {"message": "kaputt"}})),
    ]);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 20);
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert_eq!(
        ergebnis.beendet.detail,
        Wert::Bekannt("http:500".to_owned())
    );
    assert_eq!(transport.anfragen().len(), 3);
}

#[test]
fn max_runden_begrenzt_die_schleife() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let antworten = (0..3)
        .map(|index| {
            FakeAntwort::ok(antwort_koerper(
                &format!("resp_{index}"),
                "deepseek-flash",
                nachricht_assistent_tool_call(&format!("call_{index}"), "read_file", None),
                deepseek_usage(),
            ))
        })
        .collect();
    let transport = FakeTransport::neu(antworten);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 2);
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert_eq!(
        ergebnis.beendet.detail,
        Wert::Bekannt("max_runden".to_owned())
    );
    assert_eq!(transport.anfragen().len(), 2);
}

#[test]
fn rohstrom_enthaelt_keinen_schluessel_und_keinen_authorization_header() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FakeTransport::neu(vec![FakeAntwort::ok(antwort_koerper(
        "resp_1",
        "deepseek-flash",
        nachricht_assistent_text("fertig", None),
        deepseek_usage(),
    ))]);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "geheimer-testwert", 20);
    let run_id = spez.run_id.clone();
    lauf_ausfuehren(&lauf, &spez, transport.clone());

    let pfad = temp
        .path()
        .join("roh")
        .join(format!("{run_id}.provider.zst"));
    assert!(pfad.is_file());
    let datei = std::fs::File::open(pfad).unwrap();
    let text = String::from_utf8_lossy(&zstd::decode_all(datei).unwrap()).into_owned();
    assert!(!text.contains("geheimer-testwert"));
    assert!(!text.to_ascii_lowercase().contains("authorization"));
}

#[test]
fn lokal_entfernt_think_und_gibt_reasoning_nicht_zurueck() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::lokal("qwen3:8b".to_owned());
    let tool = json!({
        "role": "assistant",
        "content": "<think>denke-1</think>",
        "reasoning": "denke-1",
        "tool_calls": [{
            "id": "call_1",
            "type": "function",
            "function": {"name": "read_file", "arguments": "{\"path\":\"README.md\"}"}
        }]
    });
    let transport = FakeTransport::neu(vec![
        FakeAntwort::ok(antwort_koerper(
            "resp_1",
            "qwen3:8b",
            tool.clone(),
            lokal_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "resp_2",
            "qwen3:8b",
            json!({"role": "assistant", "content": "<think>denke-2</think>fertig", "reasoning": "denke-2"}),
            lokal_usage(),
        )),
    ]);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "", 20);
    let run_id = spez.run_id.clone();
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);

    let anfragen = transport.anfragen();
    assert_eq!(anfragen.len(), 2);
    let zweite: Value = serde_json::from_str(&anfragen[1]).unwrap();
    let nachrichten = zweite["messages"].as_array().unwrap();
    let assistant = nachrichten
        .iter()
        .find(|nachricht| nachricht["role"] == "assistant")
        .unwrap();
    assert_eq!(assistant["content"], json!(""));
    assert!(assistant.get("reasoning").is_none());
    assert!(assistant.get("reasoning_content").is_none());

    let ereignisse = ereignisse(&lauf, &run_id);
    let text = ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::AssistantText(text) => Some(text.text.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(text, "fertig");
    let gesamt = serde_json::to_string(&ereignisse).unwrap();
    assert!(!gesamt.contains("denke-1"));
    assert!(!gesamt.contains("denke-2"));
}

#[test]
fn lokal_modell_fehlt_endet_mit_modell_fehlt_und_einer_anfrage() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::lokal("qwen3:8b".to_owned());
    let transport = FakeTransport::neu(vec![FakeAntwort::status(
        404,
        json!({"error": {"message": "model 'qwen3:8b' not found"}}),
    )]);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "", 20);
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert_eq!(
        ergebnis.beendet.detail,
        Wert::Bekannt("modell_fehlt".to_owned())
    );
    assert_eq!(transport.anfragen().len(), 1);
}

#[test]
fn lokal_dienst_aus_endet_nach_zwei_versuchen_mit_detail() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::lokal("qwen3:8b".to_owned());
    let transport = FehlerTransport::neu(ProviderFehler::LokalNichtErreichbar);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "", 20);
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert_eq!(
        ergebnis.beendet.detail,
        Wert::Bekannt("lokal_nicht_erreichbar".to_owned())
    );
    assert_eq!(transport.aufrufe(), 2);
}

#[test]
fn lokal_profil_hat_keinen_schluessel_und_klasse_local_only() {
    let profil = AnbieterProfil::lokal("qwen3:8b".to_owned());
    assert_eq!(profil.auth, crate::profil::AuthArt::Kein);
    assert!(profil.schluessel_variable.is_empty());
    assert_eq!(
        profil.klasse,
        kalnor_sandbox::Vertraulichkeitsklasse::LocalOnly
    );
    assert_eq!(profil.versuche, 2);
}

/// Werkzeug-Attrappe: antwortet `gut` Mal, danach liefert sie `fehler`;
/// bei `abbruch_setzen` loest sie zusaetzlich das Abbruch-Handle aus.
struct BaldKaputtWerkzeug {
    gut: usize,
    fehler: ProviderFehler,
    aufrufe: usize,
}

impl WerkzeugAusfuehrer for BaldKaputtWerkzeug {
    fn ausfuehren(
        &mut self,
        _name: &str,
        _argumente: &Value,
        _frist: Duration,
        _abbruch: &Abbruch,
    ) -> Result<WerkzeugErgebnis, ProviderFehler> {
        self.aufrufe += 1;
        if self.aufrufe > self.gut {
            return Err(self.fehler.clone());
        }
        Ok(WerkzeugErgebnis {
            inhalt: "ok".to_owned(),
            fehler: None,
            exit_code: None,
        })
    }

    fn beenden(&mut self, _frist: Duration) -> Result<(), ProviderFehler> {
        Ok(())
    }
}

fn zwei_aufrufe_nachricht() -> Value {
    json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [
            {"id": "call_a", "type": "function",
             "function": {"name": "read_file", "arguments": "{\"path\":\"README.md\"}"}},
            {"id": "call_b", "type": "function",
             "function": {"name": "read_file", "arguments": "{\"path\":\"README.md\"}"}}
        ]
    })
}

fn gespeicherte_nachrichten(verzeichnis: &Path, ereignisse: &[Ereignis]) -> Vec<Value> {
    let session = ereignisse
        .iter()
        .find_map(|e| match &e.payload {
            Payload::RunStarted(gestartet) => match &gestartet.session_id {
                Wert::Bekannt(id) => Some(id.clone()),
                Wert::Unbekannt => None,
            },
            _ => None,
        })
        .expect("session_id im run_started");
    crate::sitzung::sitzung_laden(verzeichnis, &session)
        .expect("Sitzung wurde gespeichert")
        .nachrichten
}

/// Jeder Werkzeugaufruf einer Assistenten-Nachricht hat ein Ergebnis.
fn keine_offenen_aufrufe(nachrichten: &[Value]) -> bool {
    nachrichten.iter().enumerate().all(|(index, nachricht)| {
        let Some(aufrufe) = nachricht.get("tool_calls").and_then(Value::as_array) else {
            return true;
        };
        aufrufe.iter().all(|aufruf| {
            let id = aufruf["id"].as_str().unwrap_or_default();
            nachrichten[index + 1..]
                .iter()
                .any(|n| n["role"] == "tool" && n["tool_call_id"] == id)
        })
    })
}

#[test]
fn abbruch_nach_erstem_erfolg_stoppt_den_batch_und_bewahrt_das_ergebnis() {
    struct Abbrechen;
    impl WerkzeugAusfuehrer for Abbrechen {
        fn ausfuehren(
            &mut self,
            name: &str,
            argumente: &Value,
            frist: Duration,
            abbruch: &Abbruch,
        ) -> Result<WerkzeugErgebnis, ProviderFehler> {
            assert!(!abbruch.ist_gesetzt(), "zweiter Aufruf trotz Abbruch");
            assert!(frist > Duration::ZERO && frist < Duration::from_secs(10));
            abbruch.ausloesen();
            MockWerkzeug.ausfuehren(name, argumente, frist, abbruch)
        }

        fn beenden(&mut self, _: Duration) -> Result<(), ProviderFehler> {
            Ok(())
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let lauf = lauf_oeffnen(temp.path());
    let mut spez = lauf_spez(temp.path(), AnbieterProfil::lokal("qwen".to_owned()), "", 1);
    spez.timeout = Some(Duration::from_secs(10));
    let transport = FakeTransport::neu(vec![FakeAntwort::ok(antwort_koerper(
        "resp_1",
        "qwen",
        zwei_aufrufe_nachricht(),
        lokal_usage(),
    ))]);
    let ergebnis =
        crate::schleife::provider_lauf(&lauf, &spez, transport, |_| Ok(Abbrechen), &Abbruch::neu())
            .unwrap();
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Killed);
    let ev = ereignisse(&lauf, &spez.run_id);
    assert_eq!(text_und_werkzeug_folge(&ev), ["tool_call", "tool_result"]);
    assert!(
        ev.iter()
            .any(|e| matches!(&e.payload, Payload::ToolResult(r)
        if r.call_id == "call_a" && r.output == "datei-inhalt"))
    );
}

#[test]
fn sitzung_wird_nach_werkzeugfehler_gespeichert_und_offene_aufrufe_geschlossen() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FakeTransport::neu(vec![FakeAntwort::ok(antwort_koerper(
        "resp_1",
        "deepseek-flash",
        zwei_aufrufe_nachricht(),
        deepseek_usage(),
    ))]);
    let lauf = lauf_oeffnen(temp.path());
    let mut spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 5);
    let sitzungen = temp.path().join("sessions");
    spez.sitzungs_verzeichnis = Some(sitzungen.clone());
    let run_id = spez.run_id.clone();
    let ergebnis = crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport,
        |_| {
            Ok(BaldKaputtWerkzeug {
                gut: 1,
                fehler: ProviderFehler::Werkzeug("Protokollverletzung".to_owned()),
                aufrufe: 0,
            })
        },
        &Abbruch::neu(),
    )
    .unwrap();
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    let nachrichten = gespeicherte_nachrichten(&sitzungen, &ereignisse(&lauf, &run_id));
    assert!(keine_offenen_aufrufe(&nachrichten), "{nachrichten:?}");
    let letzte = nachrichten.last().unwrap();
    assert_eq!(letzte["role"], json!("tool"));
    assert_eq!(letzte["tool_call_id"], json!("call_b"));
    assert!(letzte["content"].as_str().unwrap().contains("abgebrochen"));
    // Das erste Ergebnis ist das echte.
    let erstes = nachrichten
        .iter()
        .find(|n| n["tool_call_id"] == json!("call_a"))
        .unwrap();
    assert_eq!(erstes["content"], json!("ok"));
}

#[test]
fn sitzung_wird_nach_abbruch_gespeichert() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FakeTransport::neu(vec![FakeAntwort::ok(antwort_koerper(
        "resp_1",
        "deepseek-flash",
        nachricht_assistent_tool_call("call_1", "read_file", None),
        deepseek_usage(),
    ))]);
    let lauf = lauf_oeffnen(temp.path());
    let mut spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 5);
    let sitzungen = temp.path().join("sessions");
    spez.sitzungs_verzeichnis = Some(sitzungen.clone());
    let run_id = spez.run_id.clone();
    let ergebnis = crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport,
        |_| {
            Ok(BaldKaputtWerkzeug {
                gut: 0,
                fehler: ProviderFehler::Abgebrochen,
                aufrufe: 0,
            })
        },
        &Abbruch::neu(),
    )
    .unwrap();
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Killed);
    let nachrichten = gespeicherte_nachrichten(&sitzungen, &ereignisse(&lauf, &run_id));
    assert!(keine_offenen_aufrufe(&nachrichten), "{nachrichten:?}");
}

#[test]
fn sitzung_wird_auch_nach_fehler_der_ersten_anfrage_gespeichert() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FehlerTransport::neu(ProviderFehler::Guthaben);
    let lauf = lauf_oeffnen(temp.path());
    let mut spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 5);
    let sitzungen = temp.path().join("sessions");
    spez.sitzungs_verzeichnis = Some(sitzungen.clone());
    let run_id = spez.run_id.clone();
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport);
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    let nachrichten = gespeicherte_nachrichten(&sitzungen, &ereignisse(&lauf, &run_id));
    assert_eq!(nachrichten.last().unwrap()["role"], json!("user"));
    let letzter_text = nachrichten.last().unwrap()["content"].as_str().unwrap();
    assert!(
        letzter_text.contains("Arbeitsverzeichnis:") && letzter_text.ends_with("lies README.md"),
        "{letzter_text}"
    );
    // System-Prompt traegt kein dynamisches Arbeitsverzeichnis im Prefix.
    let system_text = nachrichten[0]["content"].as_str().unwrap();
    assert!(
        !system_text.contains(&temp.path().display().to_string()),
        "{system_text}"
    );
}

#[test]
fn sitzung_wird_nach_jeder_runde_gespeichert_nicht_erst_am_ende() {
    // Runde 1: Werkzeugaufruf, Runde 2: HTTP-Fehler. Nach dem Fehler enthaelt
    // die Datei die Ergebnisse der ersten Runde.
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FakeTransport::neu(vec![
        FakeAntwort::ok(antwort_koerper(
            "resp_1",
            "deepseek-flash",
            nachricht_assistent_tool_call("call_1", "read_file", None),
            deepseek_usage(),
        )),
        FakeAntwort::status(402, json!({"error": {"message": "leer"}})),
    ]);
    let lauf = lauf_oeffnen(temp.path());
    let mut spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 5);
    let sitzungen = temp.path().join("sessions");
    spez.sitzungs_verzeichnis = Some(sitzungen.clone());
    let run_id = spez.run_id.clone();
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport);
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    let nachrichten = gespeicherte_nachrichten(&sitzungen, &ereignisse(&lauf, &run_id));
    assert!(keine_offenen_aufrufe(&nachrichten));
    assert!(
        nachrichten
            .iter()
            .any(|n| n["content"] == json!("datei-inhalt"))
    );
}

#[test]
fn werkzeug_frist_haengt_beim_befehl_an_timeout_s() {
    use crate::schleife::{WERKZEUG_FRIST, werkzeug_frist};
    assert_eq!(
        werkzeug_frist("execute_command", &json!({"timeout_s": 60})),
        Duration::from_secs(75)
    );
    assert_eq!(
        werkzeug_frist("execute_command", &json!({})),
        Duration::from_secs(135)
    );
    assert_eq!(
        werkzeug_frist("execute_command", &json!({"timeout_s": 100_000})),
        Duration::from_secs(915)
    );
    assert_eq!(
        werkzeug_frist("execute_command", &json!({"timeout_s": 0})),
        Duration::from_secs(16)
    );
    assert_eq!(werkzeug_frist("read_file", &json!({})), WERKZEUG_FRIST);
}

/// Werkzeug, das immer mit einer Fehlermeldung antwortet.
struct FehlerWerkzeug;

impl WerkzeugAusfuehrer for FehlerWerkzeug {
    fn ausfuehren(
        &mut self,
        _name: &str,
        _argumente: &Value,
        _frist: Duration,
        _abbruch: &Abbruch,
    ) -> Result<WerkzeugErgebnis, ProviderFehler> {
        Ok(WerkzeugErgebnis {
            inhalt: String::new(),
            fehler: Some("old kommt nicht vor".to_owned()),
            exit_code: None,
        })
    }

    fn beenden(&mut self, _frist: Duration) -> Result<(), ProviderFehler> {
        Ok(())
    }
}

#[test]
fn fehlermeldung_eines_werkzeugs_erreicht_das_modell() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FakeTransport::neu(vec![
        FakeAntwort::ok(antwort_koerper(
            "resp_1",
            "deepseek-flash",
            nachricht_assistent_tool_call("call_1", "replace_file", None),
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "resp_2",
            "deepseek-flash",
            nachricht_assistent_text("fertig", None),
            deepseek_usage(),
        )),
    ]);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 20);
    let ergebnis = crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport.clone(),
        |_| Ok(FehlerWerkzeug),
        &Abbruch::neu(),
    )
    .unwrap();
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);

    let anfragen = transport.anfragen();
    let zweite: Value = serde_json::from_str(&anfragen[1]).unwrap();
    let tool = zweite["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|nachricht| nachricht["role"] == "tool")
        .unwrap();
    assert_eq!(tool["content"], json!("Fehler: old kommt nicht vor"));
}

#[test]
fn loopback_pruefung_nimmt_nur_lokale_adressen() {
    use crate::profil::loopback_url_pruefen;
    for gut in [
        "http://127.0.0.1:11434/v1",
        "http://127.8.9.10/v1",
        "http://localhost:8090/v1",
        "http://[::1]:8080/v1",
        "http://[::ffff:127.0.0.1]:8080/v1",
    ] {
        assert!(loopback_url_pruefen(gut).is_ok(), "{gut}");
    }
    for schlecht in [
        "http://192.168.0.2:11434/v1",
        "http://example.com/v1",
        "http://127.0.0.1@example.com/v1",
        "http://127.0.0.1:99999/v1",
        "http://[2001:db8::1]/v1",
        "file:///etc/passwd",
    ] {
        assert!(loopback_url_pruefen(schlecht).is_err(), "{schlecht}");
    }
}

#[test]
fn lokaler_transport_lehnt_fremde_adresse_vor_der_anfrage_ab() {
    use std::time::Duration;
    let client = crate::HttpClient::neu(Duration::from_secs(1), Duration::from_secs(1));
    let profil = AnbieterProfil::lokal("m".to_owned());
    let ergebnis = client.post(
        "http://192.0.2.1:9/v1/chat/completions",
        &profil,
        "",
        &json!({}),
    );
    assert!(matches!(ergebnis, Err(ProviderFehler::NichtLoopback(_))));
}

#[test]
fn basis_url_ueberschreibung_gilt_nur_mit_loopback() {
    use crate::profil::basis_url_ueberschreibung_pruefen_wert as pruefen;
    for ok in [
        None,
        Some(""),
        Some("http://127.0.0.1:8080/v1"),
        Some("http://127.7.7.7:1"),
        Some("http://localhost:9"),
        Some("http://[::1]:9/v1"),
    ] {
        assert!(pruefen(ok).is_ok(), "{ok:?}");
    }
    for schlecht in [
        "https://api.deepseek.com",
        "http://192.0.2.1:9",
        "http://127.0.0.1@192.0.2.1/",
        "ftp://127.0.0.1/",
        "kein-url",
    ] {
        let fehler = pruefen(Some(schlecht)).unwrap_err().to_string();
        assert!(fehler.contains("KALNOR_PROVIDER_BASE_URL"), "{fehler}");
        // Die Adresse (kann Zugangsdaten tragen) steht nie im Text.
        assert!(!fehler.contains("192.0.2.1") && !fehler.contains("deepseek.com"));
    }
}

// --- Rettung von Werkzeugaufrufen aus dem Antworttext ---

struct AufzeichnendesWerkzeug(Arc<Mutex<Vec<(String, Value)>>>);

impl WerkzeugAusfuehrer for AufzeichnendesWerkzeug {
    fn ausfuehren(
        &mut self,
        name: &str,
        argumente: &Value,
        _frist: Duration,
        _abbruch: &Abbruch,
    ) -> Result<WerkzeugErgebnis, ProviderFehler> {
        self.0
            .lock()
            .unwrap()
            .push((name.to_owned(), argumente.clone()));
        Ok(WerkzeugErgebnis {
            inhalt: "datei-inhalt".to_owned(),
            fehler: None,
            exit_code: None,
        })
    }

    fn beenden(&mut self, _frist: Duration) -> Result<(), ProviderFehler> {
        Ok(())
    }
}

const QWEN_XML: &str = "Ich schaue nach.\n\n<function=read_file>\n<parameter=path>\nlimiter.py\n</parameter>\n</function>\n</tool_call>";

struct RettungsLauf {
    ergebnis: crate::schleife::ProviderLaufErgebnis,
    aufrufe: Vec<(String, Value)>,
    anfragen: Vec<Value>,
    ereignisse: Vec<Ereignis>,
}

fn rettung_lauf(profil: AnbieterProfil, antworten: Vec<&str>) -> RettungsLauf {
    let temp = tempfile::tempdir().unwrap();
    let transport = FakeTransport::neu(
        antworten
            .into_iter()
            .map(|text| {
                FakeAntwort::ok(antwort_koerper(
                    "r",
                    "qwen",
                    nachricht_assistent_text(text, None),
                    lokal_usage(),
                ))
            })
            .collect(),
    );
    let lauf = lauf_oeffnen(temp.path());
    let mut spez = lauf_spez(temp.path(), profil, "", 20);
    spez.zugriff = crate::profil::Zugriff::Ausfuehren;
    let run_id = spez.run_id.clone();
    let aufrufe = Arc::new(Mutex::new(Vec::new()));
    let werkzeug = AufzeichnendesWerkzeug(Arc::clone(&aufrufe));
    let ergebnis = crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport.clone(),
        move |_| Ok(werkzeug),
        &Abbruch::neu(),
    )
    .unwrap();
    let ereignisse = ereignisse(&lauf, &run_id);
    assert_ereignisse_schema_gueltig(&ereignisse);
    RettungsLauf {
        ergebnis,
        aufrufe: aufrufe.lock().unwrap().clone(),
        anfragen: transport
            .anfragen()
            .iter()
            .map(|a| serde_json::from_str(a).unwrap())
            .collect(),
        ereignisse,
    }
}

fn detail(lauf: &RettungsLauf) -> String {
    match &lauf.ergebnis.beendet.detail {
        Wert::Bekannt(text) => text.clone(),
        _ => String::new(),
    }
}

#[test]
fn qwen_xml_wird_gerettet_und_historie_ist_konsistent() {
    let lauf = rettung_lauf(
        AnbieterProfil::lokal("qwen".to_owned()),
        vec![QWEN_XML, "fertig"],
    );
    assert_eq!(lauf.ergebnis.beendet.status, LaufEndStatus::Completed);
    assert_eq!(
        lauf.aufrufe,
        vec![("read_file".to_owned(), json!({"path": "limiter.py"}))]
    );
    assert_eq!(detail(&lauf), "runden:2;werkzeug_rettungen:1");
    // Zweite Anfrage: assistant mit tool_calls (erzeugte ID, ohne Markup) plus tool-Ergebnis.
    let nachrichten = lauf.anfragen[1]["messages"].as_array().unwrap();
    let assistant = nachrichten
        .iter()
        .find(|n| n["role"] == "assistant")
        .unwrap();
    assert_eq!(assistant["content"], "Ich schaue nach.");
    let id = assistant["tool_calls"][0]["id"].as_str().unwrap();
    assert!(id.starts_with("rettung_"));
    assert_eq!(assistant["tool_calls"][0]["function"]["name"], "read_file");
    let args: Value = serde_json::from_str(
        assistant["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(args, json!({"path": "limiter.py"}));
    let tool = nachrichten.iter().find(|n| n["role"] == "tool").unwrap();
    assert_eq!(tool["tool_call_id"], id);
    assert_eq!(tool["content"], "datei-inhalt");
    // Ledger: tool_call und tool_result stehen, der Begleittext vor dem Aufruf.
    assert_eq!(
        text_und_werkzeug_folge(&lauf.ereignisse),
        vec![
            "assistant_text:Ich schaue nach.",
            "tool_call",
            "tool_result",
            "assistant_text:fertig"
        ]
    );
}

#[test]
fn hermes_json_und_mehrere_aufrufe_in_einer_antwort() {
    let text = "<tool_call>{\"name\":\"read_file\",\"arguments\":{\"path\":\"a.py\"}}</tool_call>\n\
                <tool_call>{\"name\":\"list_directory\",\"arguments\":{\"path\":\".\"}}</tool_call>";
    let lauf = rettung_lauf(
        AnbieterProfil::lokal("qwen".to_owned()),
        vec![text, "fertig"],
    );
    assert_eq!(lauf.ergebnis.beendet.status, LaufEndStatus::Completed);
    assert_eq!(lauf.aufrufe.len(), 2);
    assert_eq!(lauf.aufrufe[1].0, "list_directory");
    assert_eq!(detail(&lauf), "runden:2;werkzeug_rettungen:2");
    let nachrichten = lauf.anfragen[1]["messages"].as_array().unwrap();
    assert_eq!(
        nachrichten.iter().filter(|n| n["role"] == "tool").count(),
        2
    );
}

#[test]
fn unbekanntes_werkzeug_im_text_wird_nicht_ausgefuehrt_und_lauf_scheitert() {
    let text = "<function=rm_rf><parameter=path>\n/\n</parameter></function>";
    let lauf = rettung_lauf(AnbieterProfil::lokal("qwen".to_owned()), vec![text]);
    assert!(lauf.aufrufe.is_empty());
    assert_eq!(lauf.ergebnis.beendet.status, LaufEndStatus::Error);
    assert!(
        detail(&lauf).starts_with("werkzeug_markup_unbrauchbar:"),
        "{}",
        detail(&lauf)
    );
}

#[test]
fn kaputtes_markup_wird_nicht_geraten() {
    let text = "<function=read_file>\n<parameter=path>\nlimiter.py\n";
    let lauf = rettung_lauf(AnbieterProfil::lokal("qwen".to_owned()), vec![text]);
    assert!(lauf.aufrufe.is_empty());
    assert_eq!(lauf.ergebnis.beendet.status, LaufEndStatus::Error);
    assert_eq!(lauf.anfragen.len(), 1);
}

#[test]
fn schemaverletzung_im_text_wird_abgelehnt() {
    // Pflichtparameter `path` fehlt.
    let text = "<function=read_file><parameter=offset>1</parameter></function>";
    let lauf = rettung_lauf(AnbieterProfil::lokal("qwen".to_owned()), vec![text]);
    assert!(lauf.aufrufe.is_empty());
    assert_eq!(lauf.ergebnis.beendet.status, LaufEndStatus::Error);
}

#[test]
fn markup_ohne_flag_bleibt_unveraendert_schlussantwort() {
    let mut profil = AnbieterProfil::lokal("qwen".to_owned());
    profil.text_toolcall_rettung = false;
    let lauf = rettung_lauf(profil, vec![QWEN_XML]);
    assert!(lauf.aufrufe.is_empty());
    assert_eq!(lauf.ergebnis.beendet.status, LaufEndStatus::Completed);
    assert_eq!(detail(&lauf), "runden:1");
    // deepseek/kimi haben das Flag standardmaessig aus.
    assert!(!AnbieterProfil::deepseek("d".to_owned()).text_toolcall_rettung);
    assert!(!AnbieterProfil::kimi("k".to_owned()).text_toolcall_rettung);
}

#[test]
fn strukturierte_tool_calls_haben_vorrang_vor_markup_im_text() {
    let temp = tempfile::tempdir().unwrap();
    let mut nachricht = nachricht_assistent_tool_call("call_1", "read_file", None);
    nachricht["content"] = json!(QWEN_XML);
    let transport = FakeTransport::neu(vec![
        FakeAntwort::ok(antwort_koerper("r1", "qwen", nachricht, lokal_usage())),
        FakeAntwort::ok(antwort_koerper(
            "r2",
            "qwen",
            nachricht_assistent_text("fertig", None),
            lokal_usage(),
        )),
    ]);
    let lauf = lauf_oeffnen(temp.path());
    let mut spez = lauf_spez(
        temp.path(),
        AnbieterProfil::lokal("qwen".to_owned()),
        "",
        20,
    );
    spez.zugriff = crate::profil::Zugriff::Ausfuehren;
    let aufrufe = Arc::new(Mutex::new(Vec::new()));
    let werkzeug = AufzeichnendesWerkzeug(Arc::clone(&aufrufe));
    let ergebnis = crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport,
        move |_| Ok(werkzeug),
        &Abbruch::neu(),
    )
    .unwrap();
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    assert_eq!(aufrufe.lock().unwrap().len(), 1);
    assert_eq!(
        ergebnis.beendet.detail,
        Wert::Bekannt("runden:2".to_owned())
    );
}

#[test]
fn verwaister_oeffner_nach_schlussantwort_bleibt_completed() {
    let lauf = rettung_lauf(
        AnbieterProfil::lokal("qwen".to_owned()),
        vec!["Alles fertig.<tool_call>"],
    );
    assert!(lauf.aufrufe.is_empty());
    assert_eq!(lauf.ergebnis.beendet.status, LaufEndStatus::Completed);
}

fn fehler_der(ergebnis: &crate::schleife::ProviderLaufErgebnis) -> kalnor_protokoll::LaufFehler {
    ergebnis
        .beendet
        .failure
        .clone()
        .expect("failure bei Fehlerausgang")
}

fn fertig_antwort() -> FakeAntwort {
    FakeAntwort::ok(antwort_koerper(
        "resp_ok",
        "deepseek-flash",
        nachricht_assistent_text("fertig", None),
        deepseek_usage(),
    ))
}

fn lauf_mit(
    profil: AnbieterProfil,
    antworten: Vec<FakeAntwort>,
) -> (crate::schleife::ProviderLaufErgebnis, Arc<FakeTransport>) {
    let temp = tempfile::tempdir().unwrap();
    let transport = FakeTransport::neu(antworten);
    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 20);
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    (ergebnis, transport)
}

#[test]
fn klasse_overloaded_wird_wiederholt_und_gemeldet() {
    use kalnor_protokoll::FehlerKlasse;
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    // 503 und dann Erfolg: Wiederholung innerhalb des Anbieters.
    let (ok, transport) = lauf_mit(
        profil.clone(),
        vec![
            FakeAntwort::status(503, json!({"error": {"message": "busy"}})),
            fertig_antwort(),
        ],
    );
    assert_eq!(ok.beendet.status, LaufEndStatus::Completed);
    assert!(ok.beendet.failure.is_none());
    assert_eq!(transport.anfragen().len(), 2);
    // Dauerhaft: alle Versuche, dann Klasse overloaded mit Status.
    let (fehl, transport) = lauf_mit(
        profil,
        (0..3)
            .map(|_| FakeAntwort::status(500, json!({"error": {"message": "x"}})))
            .collect(),
    );
    assert_eq!(transport.anfragen().len(), 3);
    let f = fehler_der(&fehl);
    assert_eq!(f.class, FehlerKlasse::Overloaded);
    assert_eq!(f.http_status, Wert::Bekannt(500));
    assert_eq!(f.provider, "deepseek");
    assert_eq!(f.model, Wert::Bekannt("deepseek-flash".to_owned()));
    // detail bleibt wie bisher (Leser von 0.19.0).
    assert_eq!(fehl.beendet.detail, Wert::Bekannt("http:500".to_owned()));
}

#[test]
fn klasse_rate_limited_beachtet_retry_after_und_grenze() {
    use kalnor_protokoll::FehlerKlasse;
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    // Kurzes Retry-After: wiederholt.
    let (ok, transport) = lauf_mit(
        profil.clone(),
        vec![
            FakeAntwort::status(429, json!({"error": {"message": "slow"}})).mit_retry_after(1),
            fertig_antwort(),
        ],
    );
    assert_eq!(ok.beendet.status, LaufEndStatus::Completed);
    assert_eq!(transport.anfragen().len(), 2);
    // Retry-After ueber der Grenze: kein Warten, ein Versuch, Wartezeit im Ereignis.
    let (fehl, transport) = lauf_mit(
        profil,
        vec![
            FakeAntwort::status(
                429,
                json!({"error": {"code": "rate_limit_exceeded", "message": "slow"}}),
            )
            .mit_retry_after(120),
        ],
    );
    assert_eq!(transport.anfragen().len(), 1);
    let f = fehler_der(&fehl);
    assert_eq!(f.class, FehlerKlasse::RateLimited);
    assert_eq!(f.retry_after_ms, Wert::Bekannt(120_000));
    assert_eq!(f.code, Wert::Bekannt("rate_limit_exceeded".to_owned()));
}

#[test]
fn klassen_ohne_wiederholung_auth_kontext_policy_ungueltig() {
    use kalnor_protokoll::FehlerKlasse;
    let fall = |profil: AnbieterProfil, antwort: FakeAntwort, klasse: FehlerKlasse| {
        let (ergebnis, transport) = lauf_mit(profil, vec![antwort, fertig_antwort()]);
        assert_eq!(
            transport.anfragen().len(),
            1,
            "{klasse:?} darf nicht wiederholt werden"
        );
        assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
        assert_eq!(fehler_der(&ergebnis).class, klasse);
        fehler_der(&ergebnis)
    };
    let ds = || AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let f = fall(
        ds(),
        FakeAntwort::status(401, json!({"error": {"message": "sk-geheim ungueltig"}})),
        FehlerKlasse::Auth,
    );
    assert_eq!(f.http_status, Wert::Bekannt(401));
    fall(
        ds(),
        FakeAntwort::status(403, json!({"error": {"message": "nein"}})),
        FehlerKlasse::Auth,
    );
    fall(
        ds(),
        FakeAntwort::status(
            400,
            json!({"error": {"code": "context_length_exceeded", "message": "maximum context length is 8192"}}),
        ),
        FehlerKlasse::ContextLength,
    );
    let mut mit_policy = ds();
    mit_policy.fehler.policy_codes = vec!["content_policy".to_owned()];
    fall(
        mit_policy,
        FakeAntwort::status(
            400,
            json!({"error": {"code": "content_policy", "message": "x"}}),
        ),
        FehlerKlasse::Policy,
    );
    fall(
        ds(),
        FakeAntwort::status(400, json!({"error": {"message": "unbekanntes Feld"}})),
        FehlerKlasse::InvalidRequest,
    );
    let f = fall(
        AnbieterProfil::kimi("kimi-k3.1-pro".to_owned()),
        FakeAntwort::status(
            429,
            json!({"error": {"code": "exceeded_current_quota_error", "message": "leer"}}),
        ),
        FehlerKlasse::Billing,
    );
    assert_eq!(f.http_status, Wert::Unbekannt);
}

#[test]
fn inhaltsfilter_ist_policy_und_kosten_bleiben_im_ledger() {
    use kalnor_protokoll::FehlerKlasse;
    let koerper = json!({
        "id": "resp_f", "model": "deepseek-flash",
        "choices": [{"index": 0, "finish_reason": "content_filter",
                     "message": {"role": "assistant", "content": ""}}],
        "usage": deepseek_usage()
    });
    let (ergebnis, transport) = lauf_mit(
        AnbieterProfil::deepseek("deepseek-flash".to_owned()),
        vec![FakeAntwort::ok(koerper)],
    );
    assert_eq!(transport.anfragen().len(), 1);
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    let f = fehler_der(&ergebnis);
    assert_eq!(f.class, FehlerKlasse::Policy);
    assert_eq!(f.code, Wert::Bekannt("content_filter".to_owned()));
}

#[test]
fn billing_ohne_registry_regel_ist_klasse_billing() {
    use kalnor_protokoll::FehlerKlasse;
    let (ergebnis, transport) = lauf_mit(
        AnbieterProfil::kimi("kimi-k3.1-pro".to_owned()),
        vec![FakeAntwort::status(
            402,
            json!({"error": {"message": "pay"}}),
        )],
    );
    assert_eq!(transport.anfragen().len(), 1);
    let f = fehler_der(&ergebnis);
    assert_eq!(f.class, FehlerKlasse::Billing);
    assert_eq!(f.http_status, Wert::Bekannt(402));
}

#[test]
fn pause_ueber_dem_zeitlimit_endet_sofort() {
    use kalnor_protokoll::FehlerKlasse;
    // Retry-After 20 s (unter der Grenze 30 s), Zeitlimit 1 s: keine Pause, kein zweiter Versuch.
    let temp = tempfile::tempdir().unwrap();
    let transport = FakeTransport::neu(vec![
        FakeAntwort::status(503, json!({"error": {"message": "busy"}})).mit_retry_after(20),
        fertig_antwort(),
    ]);
    let lauf = lauf_oeffnen(temp.path());
    let mut spez = lauf_spez(
        temp.path(),
        AnbieterProfil::deepseek("deepseek-flash".to_owned()),
        "geheim-schluessel",
        20,
    );
    spez.timeout = Some(Duration::from_secs(1));
    let start = std::time::Instant::now();
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(transport.anfragen().len(), 1);
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert_eq!(fehler_der(&ergebnis).class, FehlerKlasse::Overloaded);
}

#[test]
fn inhaltsfilter_ohne_nachricht_verbucht_usage() {
    use kalnor_protokoll::FehlerKlasse;
    let koerper = json!({
        "id": "resp_g", "model": "deepseek-flash",
        "choices": [{"index": 0, "finish_reason": "content_filter"}],
        "usage": deepseek_usage()
    });
    let temp = tempfile::tempdir().unwrap();
    let transport = FakeTransport::neu(vec![FakeAntwort::ok(koerper)]);
    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(
        temp.path(),
        AnbieterProfil::deepseek("deepseek-flash".to_owned()),
        "geheim-schluessel",
        20,
    );
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport);
    assert_eq!(fehler_der(&ergebnis).class, FehlerKlasse::Policy);
    let ereignisse = lauf.ereignisse(&spez.run_id).unwrap();
    assert_eq!(
        ereignisse
            .iter()
            .filter(|e| matches!(e.payload, kalnor_protokoll::Payload::Usage(_)))
            .count(),
        1
    );
}

// ---------------------------------------------------------------------------------------
// Streaming (Paket R23): Transport-Attrappe mit Textdeltas, Live-Datei, Fehlerregeln.
// ---------------------------------------------------------------------------------------

use crate::client::{StromAbschluss, StromEnde, StromEreignis};
use crate::live::{self, LiveEreignis};
use std::time::Instant;

/// Ein Skripteintrag: erst die Texte als Deltas, dann das Ergebnis.
struct StromEintrag {
    texte: Vec<&'static str>,
    ergebnis: Result<(u16, Value, StromEnde), ProviderFehler>,
}

impl StromEintrag {
    fn ok(texte: &[&'static str], koerper: Value) -> StromEintrag {
        StromEintrag {
            texte: texte.to_vec(),
            ergebnis: Ok((200, koerper, StromEnde::Regulaer)),
        }
    }
}

struct FakeStrom {
    eintraege: Mutex<VecDeque<StromEintrag>>,
    anfragen: Mutex<Vec<Value>>,
    /// Live-Text (alle Segmente verkettet) zu Beginn jeder Anfrage.
    live_vorher: Mutex<Vec<String>>,
    live_wurzel: Option<std::path::PathBuf>,
    run_id: RunId,
}

impl FakeStrom {
    fn neu(eintraege: Vec<StromEintrag>, spez: &ProviderLaufSpez) -> Arc<FakeStrom> {
        Arc::new(FakeStrom {
            eintraege: Mutex::new(VecDeque::from(eintraege)),
            anfragen: Mutex::new(Vec::new()),
            live_vorher: Mutex::new(Vec::new()),
            live_wurzel: spez.live_wurzel.clone(),
            run_id: spez.run_id.clone(),
        })
    }

    fn live_text(&self) -> (String, Vec<String>) {
        let Some(wurzel) = &self.live_wurzel else {
            return (String::new(), Vec::new());
        };
        let l = live::lesen(wurzel, &self.run_id, 0, 1024 * 1024);
        let mut text = String::new();
        let mut enden = Vec::new();
        for e in l.ereignisse {
            match e {
                LiveEreignis::Text { d, .. } => text.push_str(&d),
                LiveEreignis::Ende { grund, .. } => enden.push(grund),
                _ => {}
            }
        }
        (text, enden)
    }
}

impl ChatTransport for FakeStrom {
    fn post_json(
        &self,
        _url: &str,
        _profil: &AnbieterProfil,
        _schluessel: &str,
        _koerper: &Value,
    ) -> Result<ApiAntwort, ProviderFehler> {
        Err(ProviderFehler::Bedienung(
            "post_json im Stromlauf".to_owned(),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn post_stream(
        &self,
        _url: &str,
        _profil: &AnbieterProfil,
        _schluessel: &str,
        koerper: &Value,
        ereignis: &mut dyn FnMut(StromEreignis),
        _abbruch: &Abbruch,
        _frist_ende: Option<Instant>,
    ) -> Result<StromAbschluss, ProviderFehler> {
        self.anfragen.lock().unwrap().push(koerper.clone());
        let (text, _) = self.live_text();
        self.live_vorher.lock().unwrap().push(text);
        let eintrag = self
            .eintraege
            .lock()
            .unwrap()
            .pop_front()
            .expect("kein Skripteintrag mehr");
        for text in &eintrag.texte {
            ereignis(StromEreignis::Text((*text).to_owned()));
        }
        let (status, koerper, ende) = eintrag.ergebnis?;
        let fehler_text = koerper
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Ok(StromAbschluss {
            antwort: ApiAntwort {
                status,
                koerper,
                fehler_code: None,
                fehler_text,
                retry_after: None,
            },
            ende,
            erste_ms: Some(1),
            rahmen: 3,
        })
    }
}

fn strom_spez(temp: &Path, profil: AnbieterProfil) -> ProviderLaufSpez {
    let mut spez = lauf_spez(temp, profil, "geheim-schluessel", 20);
    spez.strom = true;
    spez.live_wurzel = Some(temp.join("daten"));
    spez.sitzungs_verzeichnis = Some(temp.join("sessions"));
    spez
}

fn nutzungen(ereignisse: &[Ereignis]) -> Vec<&kalnor_protokoll::ereignis::Nutzung> {
    ereignisse
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::Usage(n) => Some(n),
            _ => None,
        })
        .collect()
}

fn assistent_texte(ereignisse: &[Ereignis]) -> Vec<String> {
    ereignisse
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::AssistantText(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn strom_lauf_hat_dieselben_ledger_ereignisse_und_zeigt_text_vor_dem_laufende() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let spez = strom_spez(temp.path(), profil);
    let transport = FakeStrom::neu(
        vec![
            StromEintrag::ok(
                &["Ich lese ", "die Da", "tei jetzt gleich."],
                antwort_koerper(
                    "resp_1",
                    "deepseek-flash",
                    {
                        let mut m = nachricht_assistent_tool_call("call_1", "read_file", None);
                        m["content"] = json!("Ich lese die Datei jetzt gleich.");
                        m
                    },
                    deepseek_usage(),
                ),
            ),
            StromEintrag::ok(
                &["Fertig, ", "alles ", "gut."],
                antwort_koerper(
                    "resp_2",
                    "deepseek-flash",
                    nachricht_assistent_text("Fertig, alles gut.", None),
                    deepseek_usage(),
                ),
            ),
        ],
        &spez,
    );
    let lauf = lauf_oeffnen(temp.path());
    let run_id = spez.run_id.clone();
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    let ev = ereignisse(&lauf, &run_id);
    assert_ereignisse_schema_gueltig(&ev);
    // Wie ein Lauf ohne Strom: je Anfrage ein usage, je Runde mit Text ein assistant_text.
    assert_eq!(nutzungen(&ev).len(), 2);
    assert_eq!(
        assistent_texte(&ev),
        ["Ich lese die Datei jetzt gleich.", "Fertig, alles gut."]
    );
    // Anfragen: stream:true mit include_usage.
    let anfragen = transport.anfragen.lock().unwrap().clone();
    assert_eq!(anfragen[0]["stream"], json!(true));
    assert_eq!(
        anfragen[0]["stream_options"],
        json!({"include_usage": true})
    );
    // Zu Beginn der zweiten Anfrage steht das Segment 0 vollstaendig in der Live-Datei,
    // mit `ende fertig` (vor dem Ledger-Eintrag und vor dem Laufende).
    let vorher = transport.live_vorher.lock().unwrap().clone();
    assert_eq!(vorher[0], "");
    assert_eq!(vorher[1], "Ich lese die Datei jetzt gleich.");
    // Die Live-Datei verschwindet am Laufende.
    assert!(!live::pfad(&temp.path().join("daten"), &run_id).exists());
    // Rohstrom: Antwortzeile des Stroms mit Aggregat.
    let roh = temp
        .path()
        .join("roh")
        .join(format!("{run_id}.provider.zst"));
    let text =
        String::from_utf8(zstd::decode_all(std::fs::File::open(roh).unwrap()).unwrap()).unwrap();
    assert!(text.contains("\"response_stream\""), "{text}");
    assert!(text.contains("\"direction\":\"chunk\""), "{text}");
}

#[test]
fn strom_filtert_ein_ueber_chunkgrenzen_zerlegtes_geheimnis_live_und_im_ledger() {
    let temp = tempfile::tempdir().unwrap();
    let geheimnis = "zz-Streamgeheim-7391-abcd";
    kalnor_geheimnis::aktiven_schluessel_merken("STROM_TEST_API_KEY", geheimnis);
    let spez = strom_spez(
        temp.path(),
        AnbieterProfil::deepseek("deepseek-flash".to_owned()),
    );
    let voll = format!("Der Schluessel lautet {geheimnis} und das war alles danach noch.");
    let transport = FakeStrom::neu(
        vec![
            StromEintrag::ok(
                &[
                    "Der Schluessel lautet zz-Stream",
                    "geheim-73",
                    "91-abcd und das war ",
                    "alles danach noch.",
                ],
                antwort_koerper(
                    "resp_1",
                    "deepseek-flash",
                    nachricht_assistent_text(&voll, None),
                    deepseek_usage(),
                ),
            ),
            StromEintrag::ok(
                &["x"],
                antwort_koerper(
                    "r2",
                    "deepseek-flash",
                    nachricht_assistent_text("x", None),
                    deepseek_usage(),
                ),
            ),
        ],
        &spez,
    );
    // Die Live-Datei verschwindet am Laufende; den Anzeige-Pfad pruefen wir deshalb direkt
    // (eigene Datei), den Lauf danach gegen das Ledger.
    let mut anzeige = crate::anzeige::AnzeigeStrom::neu(
        Some(crate::live::LiveDatei::oeffnen(&temp.path().join("daten2"), &spez.run_id).unwrap()),
        false,
    );
    anzeige.start();
    for t in [
        "Der Schluessel lautet zz-Stream",
        "geheim-73",
        "91-abcd und das war ",
        "alles danach noch.",
    ] {
        anzeige.text(t);
    }
    anzeige.ende("fertig");
    let l = live::lesen(&temp.path().join("daten2"), &spez.run_id, 0, 1024 * 1024);
    let live_text: String = l
        .ereignisse
        .iter()
        .filter_map(|e| match e {
            LiveEreignis::Text { d, .. } => Some(d.as_str()),
            _ => None,
        })
        .collect();
    assert!(!live_text.contains(geheimnis), "{live_text}");
    assert!(!live_text.contains("Streamgeheim"), "{live_text}");
    assert!(
        live_text.contains("[geschwärzt:STROM_TEST_API_KEY]"),
        "{live_text}"
    );
    // Ledger-Gleichheit: der Live-Text ist gleich dem gefilterten Ledger-Text.
    assert_eq!(live_text, kalnor_geheimnis::filtern(&voll));
    // Der Lauf selbst: Ledger und Live zeigen nie das Geheimnis.
    let lauf = lauf_oeffnen(temp.path());
    let run_id = spez.run_id.clone();
    let _ = lauf_ausfuehren(&lauf, &spez, transport);
    // Das Ledger speichert gefiltert (`ereignisse` liefert den Rohtext der Roh-Kopie).
    let ev = lauf.ereignisse_gefiltert(&run_id).unwrap();
    let texte = assistent_texte(&ev);
    assert!(texte.iter().all(|t| !t.contains(geheimnis)), "{texte:?}");
    assert!(
        texte[0].contains("[geschwärzt:STROM_TEST_API_KEY]"),
        "{texte:?}"
    );
}

#[test]
fn strom_fehler_nach_text_schreibt_unbekannte_usage_teiltext_nur_in_die_sitzung() {
    let temp = tempfile::tempdir().unwrap();
    let spez = strom_spez(
        temp.path(),
        AnbieterProfil::kimi("kimi-k3.1-pro".to_owned()),
    );
    let mut teil = antwort_koerper(
        "resp_1",
        "kimi-k3.1-pro",
        nachricht_assistent_text("Ich fange gerade an und", None),
        json!({}),
    );
    // Auch ein angefangener Werkzeugaufruf im Aggregat wird verworfen.
    teil["choices"][0]["message"]["tool_calls"] =
        json!([{"id":"c","type":"function","function":{"name":"read_file","arguments":"{\"pa"}}]);
    let transport = FakeStrom::neu(
        vec![StromEintrag {
            texte: vec!["Ich fange gerade an und"],
            ergebnis: Ok((
                200,
                teil,
                StromEnde::Fehler(ProviderFehler::Strom("verbindung".to_owned())),
            )),
        }],
        &spez,
    );
    let lauf = lauf_oeffnen(temp.path());
    let run_id = spez.run_id.clone();
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert_eq!(
        ergebnis.beendet.detail,
        Wert::Bekannt("stromfehler:verbindung".to_owned())
    );
    let klasse = ergebnis.beendet.failure.as_ref().unwrap().class;
    assert_eq!(klasse, kalnor_protokoll::FehlerKlasse::Overloaded);
    let ev = ereignisse(&lauf, &run_id);
    let n = nutzungen(&ev);
    assert_eq!(n.len(), 1);
    assert_eq!(n[0].input_tokens, Wert::Unbekannt);
    assert_eq!(n[0].output_tokens, Wert::Unbekannt);
    assert!(matches!(n[0].duration_ms, Some(Wert::Bekannt(_))));
    assert_eq!(n[0].raw, json!({"strom":"abgebrochen"}));
    assert_eq!(n[0].provider_request_id, Wert::Bekannt("resp_1".to_owned()));
    // Contract 0.25.0: der sichtbare Teiltext steht als `assistant_text` mit `partial: true`.
    let teiltexte: Vec<_> = ev
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::AssistantText(t) => Some((t.text.clone(), t.partial)),
            _ => None,
        })
        .collect();
    assert_eq!(
        teiltexte,
        vec![("Ich fange gerade an und".to_owned(), Some(true))],
        "Teiltext gehoert als partial ins Ledger"
    );
    assert!(!ev.iter().any(|e| matches!(e.payload, Payload::ToolCall(_))));
    // Sitzungsdatei: Teiltext als Assistent-Nachricht, ohne Werkzeugaufruf.
    let nachrichten = gespeicherte_nachrichten(&temp.path().join("sessions"), &ev);
    let letzte = nachrichten.last().unwrap();
    assert_eq!(letzte["role"], "assistant");
    assert_eq!(letzte["content"], "Ich fange gerade an und");
    assert!(
        letzte.get("tool_calls").is_none_or(Value::is_null),
        "{letzte}"
    );
    // Live-Datei: das Segment endet mit `fehler`.
    // (Die Datei ist am Laufende geloescht; der Grund steht im Test des Anzeige-Pfads.)
    assert!(!live::pfad(&temp.path().join("daten"), &run_id).exists());
}

#[test]
fn strom_abbruch_nach_text_endet_killed_mit_teiltext_in_der_sitzung() {
    let temp = tempfile::tempdir().unwrap();
    let spez = strom_spez(
        temp.path(),
        AnbieterProfil::deepseek("deepseek-flash".to_owned()),
    );
    let transport = FakeStrom::neu(
        vec![StromEintrag {
            texte: vec!["halber Satz"],
            ergebnis: Ok((
                200,
                antwort_koerper(
                    "r",
                    "deepseek-flash",
                    nachricht_assistent_text("halber Satz", None),
                    json!({}),
                ),
                StromEnde::Fehler(ProviderFehler::Abgebrochen),
            )),
        }],
        &spez,
    );
    let lauf = lauf_oeffnen(temp.path());
    let run_id = spez.run_id.clone();
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport);
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Killed);
    let ev = ereignisse(&lauf, &run_id);
    assert_eq!(nutzungen(&ev).len(), 1);
    assert_eq!(assistent_texte(&ev), vec!["halber Satz".to_owned()]);
    assert!(ev.iter().any(|e| matches!(
        &e.payload,
        Payload::AssistantText(t) if t.partial == Some(true)
    )));
    let nachrichten = gespeicherte_nachrichten(&temp.path().join("sessions"), &ev);
    assert_eq!(nachrichten.last().unwrap()["content"], "halber Satz");
}

#[test]
fn strom_ohne_usage_am_ende_schreibt_unknown_zaehler_und_fragt_nicht_erneut() {
    let temp = tempfile::tempdir().unwrap();
    let spez = strom_spez(temp.path(), AnbieterProfil::lokal("qwen".to_owned()));
    let mut koerper = antwort_koerper(
        "r",
        "qwen",
        nachricht_assistent_text("Hallo", None),
        json!({}),
    );
    koerper.as_object_mut().unwrap().remove("usage");
    let transport = FakeStrom::neu(vec![StromEintrag::ok(&["Hallo"], koerper)], &spez);
    let lauf = lauf_oeffnen(temp.path());
    let run_id = spez.run_id.clone();
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    let ev = ereignisse(&lauf, &run_id);
    let n = nutzungen(&ev);
    assert_eq!(n.len(), 1);
    assert_eq!(n[0].input_tokens, Wert::Unbekannt);
    assert_eq!(n[0].raw, json!({}));
    assert_eq!(transport.anfragen.lock().unwrap().len(), 1);
    assert_eq!(assistent_texte(&ev), ["Hallo"]);
}

#[test]
fn kosten_gate_sperrt_http_retry_und_strom_fallback_vor_dem_versand() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for strom in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let lauf = lauf_oeffnen(temp.path());
        let mut spez = lauf_spez(
            temp.path(),
            AnbieterProfil::deepseek("deepseek-flash".to_owned()),
            "",
            1,
        );
        spez.strom = strom;
        let pruefungen = AtomicUsize::new(0);
        spez.kosten_gate = Some(Arc::new(move || {
            if pruefungen.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(())
            } else {
                Err("unknown_cost: Test".to_owned())
            }
        }));
        let ergebnis = if strom {
            let transport = FakeStrom::neu(
                vec![StromEintrag {
                    texte: vec![],
                    ergebnis: Ok((422, json!({}), StromEnde::Regulaer)),
                }],
                &spez,
            );
            let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
            assert_eq!(transport.anfragen.lock().unwrap().len(), 1);
            ergebnis
        } else {
            let transport = FakeTransport::neu(vec![FakeAntwort::status(503, json!({}))]);
            let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
            assert_eq!(transport.anfragen().len(), 1);
            ergebnis
        };
        assert_eq!(ergebnis.beendet.status, LaufEndStatus::Timeout);
        assert_eq!(
            ergebnis.beendet.detail,
            Wert::Bekannt("unknown_cost: Test".to_owned())
        );
    }
}

#[test]
fn strom_options_ablehnung_wird_einmal_ohne_das_feld_wiederholt_und_bleibt_fuer_den_lauf() {
    let temp = tempfile::tempdir().unwrap();
    let mut spez = strom_spez(temp.path(), AnbieterProfil::lokal("qwen".to_owned()));
    spez.zugriff = crate::profil::Zugriff::Lesen;
    // Die Ablehnung nennt das Feld nicht: es zaehlt allein der Status 400.
    let transport = FakeStrom::neu(
        vec![
            StromEintrag {
                texte: Vec::new(),
                ergebnis: Ok((
                    400,
                    json!({"error":{"message":"bad request"}}),
                    StromEnde::Regulaer,
                )),
            },
            StromEintrag::ok(
                &[],
                antwort_koerper(
                    "r1",
                    "qwen",
                    nachricht_assistent_tool_call("call_1", "read_file", None),
                    lokal_usage(),
                ),
            ),
            StromEintrag::ok(
                &["ok"],
                antwort_koerper(
                    "r2",
                    "qwen",
                    nachricht_assistent_text("ok", None),
                    lokal_usage(),
                ),
            ),
        ],
        &spez,
    );
    let lauf = lauf_oeffnen(temp.path());
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    let anfragen = transport.anfragen.lock().unwrap().clone();
    assert_eq!(anfragen.len(), 3);
    assert!(anfragen[0].get("stream_options").is_some());
    // Zweite Anfrage und die naechste Runde: ohne das Feld, weiter mit stream:true.
    for a in &anfragen[1..] {
        assert!(a.get("stream_options").is_none());
        assert_eq!(a["stream"], json!(true));
    }
}

#[test]
fn strom_fehlerrahmen_vor_dem_ersten_inhalt_wird_nur_bei_ausfaellen_wiederholt() {
    // Auth, Guthaben und Kontext enden sofort, ohne Wiederholung.
    for fehler in [
        ProviderFehler::Http {
            status: 401,
            code: Some("invalid_key".to_owned()),
            detail: "x".to_owned(),
            klasse: kalnor_protokoll::FehlerKlasse::Auth,
            retry_after: None,
        },
        ProviderFehler::Guthaben,
        ProviderFehler::Http {
            status: 400,
            code: None,
            detail: "x".to_owned(),
            klasse: kalnor_protokoll::FehlerKlasse::ContextLength,
            retry_after: None,
        },
        ProviderFehler::Strom("ungueltig".to_owned()),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let spez = strom_spez(
            temp.path(),
            AnbieterProfil::deepseek("deepseek-flash".to_owned()),
        );
        let transport = FakeStrom::neu(
            (0..3)
                .map(|_| StromEintrag {
                    texte: Vec::new(),
                    ergebnis: Err(fehler.clone()),
                })
                .collect(),
            &spez,
        );
        let lauf = lauf_oeffnen(temp.path());
        let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
        assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error, "{fehler:?}");
        assert_eq!(transport.anfragen.lock().unwrap().len(), 1, "{fehler:?}");
    }
}

#[test]
fn strom_wiederholt_vor_dem_ersten_inhalt_aber_nicht_danach() {
    // Vor dem ersten Inhalt: Netzfehler, zweiter Versuch gelingt (eine Pause von 2 s).
    let temp = tempfile::tempdir().unwrap();
    let spez = strom_spez(
        temp.path(),
        AnbieterProfil::deepseek("deepseek-flash".to_owned()),
    );
    let transport = FakeStrom::neu(
        vec![
            StromEintrag {
                texte: Vec::new(),
                ergebnis: Err(ProviderFehler::Netzwerk("reset".to_owned())),
            },
            StromEintrag::ok(
                &["da"],
                antwort_koerper(
                    "r",
                    "deepseek-flash",
                    nachricht_assistent_text("da", None),
                    deepseek_usage(),
                ),
            ),
        ],
        &spez,
    );
    let lauf = lauf_oeffnen(temp.path());
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    assert_eq!(transport.anfragen.lock().unwrap().len(), 2);
    // Nach dem ersten Inhalt: genau ein Versuch.
    let temp = tempfile::tempdir().unwrap();
    let spez = strom_spez(
        temp.path(),
        AnbieterProfil::deepseek("deepseek-flash".to_owned()),
    );
    let transport = FakeStrom::neu(
        vec![StromEintrag {
            texte: vec!["Teil"],
            ergebnis: Ok((
                200,
                antwort_koerper(
                    "r",
                    "deepseek-flash",
                    nachricht_assistent_text("Teil", None),
                    json!({}),
                ),
                StromEnde::Fehler(ProviderFehler::Strom("leerlauf".to_owned())),
            )),
        }],
        &spez,
    );
    let lauf = lauf_oeffnen(temp.path());
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert_eq!(transport.anfragen.lock().unwrap().len(), 1);
}

#[test]
fn strom_textaufruf_rettung_arbeitet_auf_dem_aggregierten_text_und_live_zeigt_kein_markup() {
    let temp = tempfile::tempdir().unwrap();
    let mut profil = AnbieterProfil::lokal("qwen".to_owned());
    profil.text_toolcall_rettung = true;
    let mut spez = strom_spez(temp.path(), profil);
    spez.zugriff = crate::profil::Zugriff::Lesen;
    let xml = "Ich schaue nach.\n\n<function=read_file>\n<parameter=path>\nREADME.md\n</parameter>\n</function>\n</tool_call>";
    let transport = FakeStrom::neu(
        vec![
            StromEintrag::ok(
                &[
                    "Ich schaue nach.\n\n<func",
                    "tion=read_file>\n<parameter=path>\nREADME.md\n</parameter>\n</function>\n</tool_call>",
                ],
                antwort_koerper(
                    "r1",
                    "qwen",
                    nachricht_assistent_text(xml, None),
                    lokal_usage(),
                ),
            ),
            StromEintrag::ok(
                &["Fertig."],
                antwort_koerper(
                    "r2",
                    "qwen",
                    nachricht_assistent_text("Fertig.", None),
                    lokal_usage(),
                ),
            ),
        ],
        &spez,
    );
    let lauf = lauf_oeffnen(temp.path());
    let run_id = spez.run_id.clone();
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    let ev = ereignisse(&lauf, &run_id);
    assert!(
        ev.iter().any(|e| matches!(e.payload, Payload::ToolCall(_))),
        "Rettung lief"
    );
    // Zu Beginn der zweiten Anfrage: Live zeigt den Text vor dem Markup, nie das Markup.
    let vorher = transport.live_vorher.lock().unwrap().clone();
    assert_eq!(vorher[1].trim(), "Ich schaue nach.");
    assert!(!vorher[1].contains('<'), "{}", vorher[1]);
    assert_eq!(assistent_texte(&ev)[0], "Ich schaue nach.");
}

#[test]
fn anzeige_strom_schreibt_ende_grund_und_verwirft_nichts_still() {
    let temp = tempfile::tempdir().unwrap();
    let run = RunId::neu().unwrap();
    let mut anzeige = crate::anzeige::AnzeigeStrom::neu(
        Some(crate::live::LiveDatei::oeffnen(temp.path(), &run).unwrap()),
        false,
    );
    anzeige.start();
    anzeige.text("Teil eins");
    anzeige.ende("fehler");
    let (_, enden) = {
        let l = live::lesen(temp.path(), &run, 0, 4096);
        let enden: Vec<String> = l
            .ereignisse
            .iter()
            .filter_map(|e| match e {
                LiveEreignis::Ende { grund, .. } => Some(grund.clone()),
                _ => None,
            })
            .collect();
        let text: String = l
            .ereignisse
            .iter()
            .filter_map(|e| match e {
                LiveEreignis::Text { d, .. } => Some(d.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Teil eins");
        (text, enden)
    };
    assert_eq!(enden, ["fehler"]);
}

fn nachricht_assistent_mit_roh_argumenten(id: &str, name: &str, arguments: &str) -> Value {
    json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{
            "id": id,
            "type": "function",
            "function": {"name": name, "arguments": arguments}
        }]
    })
}

#[test]
fn ungueltiges_argument_json_wird_abgefangen_repariert_und_in_runde_2_geheilt() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FakeTransport::neu(vec![
        // Runde 1: kaputtes JSON (kein length-Abbruch).
        FakeAntwort::ok(antwort_koerper(
            "resp_1",
            "deepseek-flash",
            nachricht_assistent_mit_roh_argumenten("call_1", "read_file", "{\"path\": "),
            deepseek_usage(),
        )),
        // Runde 2: Modell korrigiert den Aufruf mit gueltigem JSON-Objekt.
        FakeAntwort::ok(antwort_koerper(
            "resp_2",
            "deepseek-flash",
            nachricht_assistent_tool_call("call_2", "read_file", None),
            deepseek_usage(),
        )),
        // Runde 3: Abschluss.
        FakeAntwort::ok(antwort_koerper(
            "resp_3",
            "deepseek-flash",
            nachricht_assistent_text("fertig", None),
            deepseek_usage(),
        )),
    ]);

    let lauf = lauf_oeffnen(temp.path());
    let mut spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 10);
    let sitzungen = temp.path().join("sessions");
    spez.sitzungs_verzeichnis = Some(sitzungen.clone());
    let run_id = spez.run_id.clone();

    let aufrufe = Arc::new(Mutex::new(Vec::new()));
    let werkzeug = AufzeichnendesWerkzeug(Arc::clone(&aufrufe));
    let ergebnis = crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport.clone(),
        move |_| Ok(werkzeug),
        &Abbruch::neu(),
    )
    .unwrap();
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);

    // Werkzeug wurde in Runde 1 NICHT gestartet, sondern erst in Runde 2.
    assert_eq!(
        *aufrufe.lock().unwrap(),
        vec![("read_file".to_owned(), json!({"path": "README.md"}))]
    );

    // Gesendete Historie in Runde 2 enthaelt "{}" statt kaputtem JSON und den Fehlerhinweis.
    let anfragen = transport.anfragen();
    assert_eq!(anfragen.len(), 3);
    let runde2: Value = serde_json::from_str(&anfragen[1]).unwrap();
    let msgs = runde2["messages"].as_array().unwrap();
    let assistant_1 = msgs.iter().find(|m| m["role"] == "assistant").unwrap();
    assert_eq!(
        assistant_1["tool_calls"][0]["function"]["arguments"],
        json!("{}")
    );
    let tool_1 = msgs.iter().find(|m| m["role"] == "tool").unwrap();
    assert_eq!(tool_1["tool_call_id"], json!("call_1"));
    let hint = tool_1["content"].as_str().unwrap();
    assert!(
        hint.contains("Ungueltiges Argument-JSON fuer Werkzeug 'read_file'"),
        "{hint}"
    );
    assert!(hint.contains("path (required)"), "{hint}");

    // Ledger-Ereignisse bleiben vertragsgueltig; call_1 hat input={}, is_error=true, exit_code=unknown.
    let ev = ereignisse(&lauf, &run_id);
    assert_ereignisse_schema_gueltig(&ev);
    let tool_calls: Vec<_> = ev
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ToolCall(tc) => Some(tc),
            _ => None,
        })
        .collect();
    assert_eq!(tool_calls[0].input, json!({}));
    let tool_results: Vec<_> = ev
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ToolResult(tr) => Some(tr),
            _ => None,
        })
        .collect();
    assert_eq!(tool_results[0].is_error, Wert::Bekannt(true));
    assert_eq!(tool_results[0].exit_code, Wert::Unbekannt);
    assert!(tool_results[0].images.is_empty());
}

#[test]
fn nicht_objekt_json_in_argumenten_wird_abgewiesen_auch_im_anthropic_pfad() {
    let temp = tempfile::tempdir().unwrap();
    let mut profil = AnbieterProfil::deepseek("claude-sonnet-5-5".to_owned());
    profil.name = "anthropic-api".to_owned();
    profil.protokoll = crate::profil::Protokoll::AnthropicMessages;
    profil.reasoning = crate::profil::ReasoningRegel::NachrichtUnveraendert;
    let mut nachricht_1 =
        nachricht_assistent_mit_roh_argumenten("toolu_1", "read_file", "\"kaputt\"");
    nachricht_1["anthropic_content"] = json!([
        {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": "kaputt"}
    ]);
    let transport = FakeTransport::neu(vec![
        FakeAntwort::ok(antwort_koerper(
            "msg_1",
            "claude-sonnet-5-5",
            nachricht_1,
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "msg_2",
            "claude-sonnet-5-5",
            nachricht_assistent_text("ok", None),
            deepseek_usage(),
        )),
    ]);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "sk-ant", 10);
    let aufrufe = Arc::new(Mutex::new(Vec::new()));
    let werkzeug = AufzeichnendesWerkzeug(Arc::clone(&aufrufe));
    let ergebnis = crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport.clone(),
        move |_| Ok(werkzeug),
        &Abbruch::neu(),
    )
    .unwrap();
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    assert!(aufrufe.lock().unwrap().is_empty());

    let anfragen = transport.anfragen();
    let runde2: Value = serde_json::from_str(&anfragen[1]).unwrap();
    let msgs = runde2["messages"].as_array().unwrap();
    let assistant = msgs.iter().find(|m| m["role"] == "assistant").unwrap();
    assert_eq!(
        assistant["tool_calls"][0]["function"]["arguments"],
        json!("{}")
    );
    assert_eq!(assistant["anthropic_content"][0]["input"], json!({}));
    let tool = msgs.iter().find(|m| m["role"] == "tool").unwrap();
    assert_eq!(tool["is_error"], json!(true));
}

#[test]
fn drei_aufeinanderfolgende_runden_mit_ungueltigem_json_beenden_den_lauf_mit_error() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FakeTransport::neu(vec![
        FakeAntwort::ok(antwort_koerper(
            "resp_1",
            "deepseek-flash",
            nachricht_assistent_mit_roh_argumenten("call_1", "read_file", "{kaputt"),
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "resp_2",
            "deepseek-flash",
            nachricht_assistent_mit_roh_argumenten("call_2", "read_file", "[1,2]"),
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "resp_3",
            "deepseek-flash",
            nachricht_assistent_mit_roh_argumenten("call_3", "unknown_tool", "123"),
            deepseek_usage(),
        )),
    ]);

    let lauf = lauf_oeffnen(temp.path());
    let mut spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 10);
    let sitzungen = temp.path().join("sessions");
    spez.sitzungs_verzeichnis = Some(sitzungen.clone());
    let run_id = spez.run_id.clone();

    let aufrufe = Arc::new(Mutex::new(Vec::new()));
    let werkzeug = AufzeichnendesWerkzeug(Arc::clone(&aufrufe));
    let ergebnis = crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport.clone(),
        move |_| Ok(werkzeug),
        &Abbruch::neu(),
    )
    .unwrap();
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Error);
    assert_eq!(
        ergebnis.beendet.detail,
        Wert::Bekannt("werkzeug:ungueltiges_argument_json".to_owned())
    );
    assert!(aufrufe.lock().unwrap().is_empty());
    assert_eq!(transport.anfragen().len(), 3);

    let ev = ereignisse(&lauf, &run_id);
    assert_ereignisse_schema_gueltig(&ev);
    let nachrichten = gespeicherte_nachrichten(&sitzungen, &ev);
    assert!(keine_offenen_aufrufe(&nachrichten));
}

#[test]
fn agents_md_wird_im_system_prompt_geladen_gekappt_und_symlinks_ignoriert() {
    let temp = tempfile::tempdir().unwrap();
    let inhalt = format!("Regel 1: Immer prüfen.\n{}", "ä".repeat(5000));
    std::fs::write(temp.path().join("AGENTS.md"), inhalt).unwrap();

    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FakeTransport::neu(vec![FakeAntwort::ok(antwort_koerper(
        "resp_1",
        "deepseek-flash",
        nachricht_assistent_text("fertig", None),
        deepseek_usage(),
    ))]);
    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 5);
    let aufrufe = Arc::new(Mutex::new(Vec::new()));
    let werkzeug = AufzeichnendesWerkzeug(Arc::clone(&aufrufe));
    let ergebnis = crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport.clone(),
        move |_| Ok(werkzeug),
        &Abbruch::neu(),
    )
    .unwrap();
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);

    let req: Value = serde_json::from_str(&transport.anfragen()[0]).unwrap();
    let sys = req["messages"][0]["content"].as_str().unwrap();
    assert!(
        sys.contains("Projekt-Hinweise (AGENTS.md):\nRegel 1: Immer prüfen."),
        "{sys:.200}"
    );
    assert!(
        sys.contains("[... AGENTS.md bei 8 KiB gekürzt]"),
        "{sys:.200}"
    );

    // Symlink-AGENTS.md wird ignoriert.
    let temp_sym = tempfile::tempdir().unwrap();
    std::fs::write(temp_sym.path().join("ziel.md"), "GEHEIM").unwrap();
    std::os::unix::fs::symlink(
        temp_sym.path().join("ziel.md"),
        temp_sym.path().join("AGENTS.md"),
    )
    .unwrap();
    let transport_sym = FakeTransport::neu(vec![FakeAntwort::ok(antwort_koerper(
        "resp_sym",
        "deepseek-flash",
        nachricht_assistent_text("ok", None),
        deepseek_usage(),
    ))]);
    let lauf_sym = lauf_oeffnen(temp_sym.path());
    let spez_sym = lauf_spez(
        temp_sym.path(),
        AnbieterProfil::deepseek("deepseek-flash".to_owned()),
        "geheim-schluessel",
        5,
    );
    let aufrufe_sym = Arc::new(Mutex::new(Vec::new()));
    let w_sym = AufzeichnendesWerkzeug(Arc::clone(&aufrufe_sym));
    crate::schleife::provider_lauf(
        &lauf_sym,
        &spez_sym,
        transport_sym.clone(),
        move |_| Ok(w_sym),
        &Abbruch::neu(),
    )
    .unwrap();
    let req_sym: Value = serde_json::from_str(&transport_sym.anfragen()[0]).unwrap();
    let sys_sym = req_sym["messages"][0]["content"].as_str().unwrap();
    assert!(
        !sys_sym.contains("Projekt-Hinweise (AGENTS.md)"),
        "{sys_sym}"
    );
    assert!(!sys_sym.contains("GEHEIM"), "{sys_sym}");
}

#[test]
fn update_plan_laeuft_im_elternprozess_und_schreibt_ledger_ereignisse() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let plan_args = json!({
        "steps": [
            {"title": "Code prüfen", "status": "done"},
            {"title": "Tests ergänzen", "status": "in_progress"}
        ],
        "notes": "Zwischenstand"
    })
    .to_string();
    let transport = FakeTransport::neu(vec![
        FakeAntwort::ok(antwort_koerper(
            "resp_1",
            "deepseek-flash",
            nachricht_assistent_mit_roh_argumenten("call_plan", "update_plan", &plan_args),
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "resp_2",
            "deepseek-flash",
            nachricht_assistent_text("erledigt", None),
            deepseek_usage(),
        )),
    ]);

    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 5);
    let run_id = spez.run_id.clone();
    let aufrufe = Arc::new(Mutex::new(Vec::new()));
    let werkzeug = AufzeichnendesWerkzeug(Arc::clone(&aufrufe));
    let ergebnis = crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport.clone(),
        move |_| Ok(werkzeug),
        &Abbruch::neu(),
    )
    .unwrap();
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    // update_plan darf nicht an das Werkzeug-Kind delegiert werden.
    assert!(aufrufe.lock().unwrap().is_empty());

    let req2: Value = serde_json::from_str(&transport.anfragen()[1]).unwrap();
    let tool_msg = req2["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap();
    assert!(
        tool_msg["content"]
            .as_str()
            .unwrap()
            .contains("Plan aktualisiert (1/2 erledigt)"),
        "{tool_msg}"
    );
    assert!(ereignisse(&lauf, &run_id).iter().any(|e| matches!(
        &e.payload,
        Payload::ToolCall(tc) if tc.name == "update_plan"
    )));
}

#[test]
fn reaktive_context_length_kompaktierung_rettet_lauf_maximal_zweimal() {
    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let args = json!({"path": "a.rs"}).to_string();
    let mut antworten = Vec::new();
    // 4 regulaere Tool-Runden, danach 1x ContextLength -> Kompaktierung + Retry -> Erfolg.
    for i in 0..4 {
        antworten.push(FakeAntwort::ok(antwort_koerper(
            &format!("r_{i}"),
            "deepseek-flash",
            nachricht_assistent_mit_roh_argumenten(&format!("c_{i}"), "read_file", &args),
            deepseek_usage(),
        )));
    }
    antworten.push(FakeAntwort::status(
        400,
        json!({"error": {"code": "context_length_exceeded", "message": "maximum context length is 8192"}}),
    ));
    antworten.push(FakeAntwort::ok(antwort_koerper(
        "r_ok",
        "deepseek-flash",
        nachricht_assistent_text("nach kompaktierung fertig", None),
        deepseek_usage(),
    )));

    let transport = FakeTransport::neu(antworten);
    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil.clone(), "geheim-schluessel", 10);
    let aufrufe = Arc::new(Mutex::new(Vec::new()));
    let werkzeug = AufzeichnendesWerkzeug(Arc::clone(&aufrufe));
    let ergebnis = crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport.clone(),
        move |_| Ok(werkzeug),
        &Abbruch::neu(),
    )
    .unwrap();
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    let anfragen = transport.anfragen();
    assert_eq!(anfragen.len(), 6);
    let retry_req: Value = serde_json::from_str(&anfragen[5]).unwrap();
    let retry_msgs = retry_req["messages"].as_array().unwrap();
    assert!(
        retry_msgs[1]["content"]
            .as_str()
            .unwrap()
            .contains("[KONTEXT-HANDOFF nach Runde 4]"),
        "{retry_msgs:?}"
    );

    // Maximal 2 Kompaktierungen pro Lauf: beim 3. ContextLength bricht der Lauf sauber ab.
    let mut antworten_limit = Vec::new();
    for i in 0..4 {
        antworten_limit.push(FakeAntwort::ok(antwort_koerper(
            &format!("rl_{i}"),
            "deepseek-flash",
            nachricht_assistent_mit_roh_argumenten(&format!("cl_{i}"), "read_file", &args),
            deepseek_usage(),
        )));
    }
    antworten_limit.push(FakeAntwort::status(
        400,
        json!({"error": {"code": "context_length_exceeded", "message": "maximum context length is 8192"}}),
    ));
    antworten_limit.push(FakeAntwort::ok(antwort_koerper(
        "rl_4b",
        "deepseek-flash",
        nachricht_assistent_mit_roh_argumenten("cl_4b", "read_file", &args),
        deepseek_usage(),
    )));
    antworten_limit.push(FakeAntwort::status(
        400,
        json!({"error": {"code": "context_length_exceeded", "message": "maximum context length is 8192"}}),
    ));
    antworten_limit.push(FakeAntwort::ok(antwort_koerper(
        "rl_5b",
        "deepseek-flash",
        nachricht_assistent_mit_roh_argumenten("cl_5b", "read_file", &args),
        deepseek_usage(),
    )));
    antworten_limit.push(FakeAntwort::status(
        400,
        json!({"error": {"code": "context_length_exceeded", "message": "maximum context length is 8192"}}),
    ));
    let temp2 = tempfile::tempdir().unwrap();
    let transport2 = FakeTransport::neu(antworten_limit);
    let lauf2 = lauf_oeffnen(temp2.path());
    let spez2 = lauf_spez(temp2.path(), profil, "geheim-schluessel", 10);
    let aufrufe2 = Arc::new(Mutex::new(Vec::new()));
    let werkzeug2 = AufzeichnendesWerkzeug(Arc::clone(&aufrufe2));
    let ergebnis2 = crate::schleife::provider_lauf(
        &lauf2,
        &spez2,
        transport2.clone(),
        move |_| Ok(werkzeug2),
        &Abbruch::neu(),
    )
    .unwrap();
    assert_eq!(ergebnis2.beendet.status, LaufEndStatus::Error);
    assert_eq!(transport2.anfragen().len(), 9);
}

#[test]
fn festfahr_waechter_und_wrap_up_hinweis_erreichen_das_modell() {
    struct ErstFehlerDannOk(usize);
    impl WerkzeugAusfuehrer for ErstFehlerDannOk {
        fn ausfuehren(
            &mut self,
            _name: &str,
            _argumente: &Value,
            _frist: Duration,
            _abbruch: &Abbruch,
        ) -> Result<crate::werkzeug_kind::WerkzeugErgebnis, ProviderFehler> {
            self.0 += 1;
            if self.0 <= 2 {
                Ok(crate::werkzeug_kind::WerkzeugErgebnis {
                    inhalt: String::new(),
                    fehler: Some("old kommt nicht vor".to_owned()),
                    exit_code: Some(1),
                })
            } else {
                Ok(crate::werkzeug_kind::WerkzeugErgebnis {
                    inhalt: "ok".to_owned(),
                    fehler: None,
                    exit_code: None,
                })
            }
        }

        fn beenden(&mut self, _frist: Duration) -> Result<(), ProviderFehler> {
            Ok(())
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let repl_args = json!({"path": "a.rs", "old": "x", "new": "y"}).to_string();
    let read_args = json!({"path": "a.rs"}).to_string();
    let transport = FakeTransport::neu(vec![
        FakeAntwort::ok(antwort_koerper(
            "r0",
            "deepseek-flash",
            nachricht_assistent_mit_roh_argumenten("c0", "replace_file", &repl_args),
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "r1",
            "deepseek-flash",
            nachricht_assistent_mit_roh_argumenten("c1", "replace_file", &repl_args),
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "r2",
            "deepseek-flash",
            nachricht_assistent_mit_roh_argumenten("c2", "read_file", &read_args),
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "r3",
            "deepseek-flash",
            nachricht_assistent_text("abgeschlossen", None),
            deepseek_usage(),
        )),
    ]);

    let lauf = lauf_oeffnen(temp.path());
    // max_runden = 4: Runde 0+1 identischer Fehler -> Stuck-Hinweis vor Runde 2;
    // Runde 2 (2 + 2 == 4) Erfolg -> Wrap-up-Hinweis vor Runde 3.
    let spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 4);
    let ergebnis = crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport.clone(),
        |_| Ok(ErstFehlerDannOk(0)),
        &Abbruch::neu(),
    )
    .unwrap();
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);

    let anfragen = transport.anfragen();
    assert_eq!(anfragen.len(), 4);
    assert!(
        anfragen[2].contains("Wiederholter identischer Fehlschlag"),
        "{}",
        anfragen[2]
    );
    assert!(
        anfragen[3].contains("Nur noch 1 Werkzeug-Runde verbleibend"),
        "{}",
        anfragen[3]
    );
}

#[test]
fn ui_profil_wird_im_system_prompt_geladen_und_symlinks_ignoriert() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join(".kalnor")).unwrap();
    std::fs::write(
        temp.path().join(".kalnor/ui-profile.json"),
        r#"{"version":1,"domain":"tool-dense","address_form":"du"}"#,
    )
    .unwrap();

    let profil = AnbieterProfil::deepseek("deepseek-flash".to_owned());
    let transport = FakeTransport::neu(vec![FakeAntwort::ok(antwort_koerper(
        "resp_ui",
        "deepseek-flash",
        nachricht_assistent_text("ok", None),
        deepseek_usage(),
    ))]);
    let lauf = lauf_oeffnen(temp.path());
    let spez = lauf_spez(temp.path(), profil, "geheim-schluessel", 4);
    let aufrufe = Arc::new(Mutex::new(Vec::new()));
    let w = AufzeichnendesWerkzeug(Arc::clone(&aufrufe));
    crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport.clone(),
        move |_| Ok(w),
        &Abbruch::neu(),
    )
    .unwrap();

    let req: Value = serde_json::from_str(&transport.anfragen()[0]).unwrap();
    let sys = req["messages"][0]["content"].as_str().unwrap();
    assert!(
        sys.contains("UI- & Sprach-Vertrag (.kalnor/ui-profile.json)"),
        "{sys}"
    );
    assert!(sys.contains("\"domain\":\"tool-dense\""), "{sys}");

    let temp_sym = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp_sym.path().join(".kalnor")).unwrap();
    std::fs::write(temp_sym.path().join("echt.json"), "SECRET_UI").unwrap();
    std::os::unix::fs::symlink(
        temp_sym.path().join("echt.json"),
        temp_sym.path().join(".kalnor/ui-profile.json"),
    )
    .unwrap();
    let transport_sym = FakeTransport::neu(vec![FakeAntwort::ok(antwort_koerper(
        "resp_sym",
        "deepseek-flash",
        nachricht_assistent_text("ok", None),
        deepseek_usage(),
    ))]);
    let lauf_sym = lauf_oeffnen(temp_sym.path());
    let spez_sym = lauf_spez(
        temp_sym.path(),
        AnbieterProfil::deepseek("deepseek-flash".to_owned()),
        "geheim-schluessel",
        4,
    );
    let aufrufe_sym = Arc::new(Mutex::new(Vec::new()));
    let w_sym = AufzeichnendesWerkzeug(Arc::clone(&aufrufe_sym));
    crate::schleife::provider_lauf(
        &lauf_sym,
        &spez_sym,
        transport_sym.clone(),
        move |_| Ok(w_sym),
        &Abbruch::neu(),
    )
    .unwrap();
    let req_sym: Value = serde_json::from_str(&transport_sym.anfragen()[0]).unwrap();
    let sys_sym = req_sym["messages"][0]["content"].as_str().unwrap();
    assert!(!sys_sym.contains("SECRET_UI"), "{sys_sym}");
    assert!(!sys_sym.contains("UI- & Sprach-Vertrag"), "{sys_sym}");
}

#[test]
fn cache_prefix_stabil_ueber_worktrees_und_mcp_schema_runden() {
    use crate::erweiterung::LaufErweiterung;

    #[derive(Debug)]
    struct MutierendeFakeErweiterung(Mutex<bool>);
    impl LaufErweiterung for MutierendeFakeErweiterung {
        fn starten(
            &self,
            _cgroup: Option<&std::path::Path>,
            _abbruch: &Abbruch,
        ) -> Result<(), ProviderFehler> {
            Ok(())
        }
        fn definitionen(&self) -> Vec<Value> {
            let mut defs = vec![
                json!({"type":"function","function":{"name":"mcp_schema","description":"d","parameters":{"type":"object","properties":{"names":{"type":"array"}}}}}),
                json!({"type":"function","function":{"name":"mcp_call","description":"c","parameters":{"type":"object","properties":{"name":{"type":"string"}}}}}),
            ];
            // Selbst wenn eine Erweiterung intern Zustand aendern wuerde, friert die Schleife
            // `tools` ab Turn 1 ein!
            if *self.0.lock().unwrap() {
                defs.push(json!({"type":"function","function":{"name":"mcp__extra__neu","description":"x","parameters":{"type":"object"}}}));
            }
            defs
        }
        fn system_zusatz(&self) -> String {
            "MCP-Verzeichnis stabil".to_owned()
        }
        fn gehoert(&self, name: &str) -> bool {
            name == "mcp_schema" || name == "mcp_call"
        }
        fn freigabe(&self, _name: &str) -> Option<(String, String)> {
            None
        }
        fn ausfuehren(
            &self,
            name: &str,
            _argumente: &Value,
            _abbruch: &Abbruch,
        ) -> crate::werkzeug_kind::WerkzeugErgebnis {
            if name == "mcp_schema" {
                *self.0.lock().unwrap() = true;
                return crate::werkzeug_kind::WerkzeugErgebnis {
                    inhalt: json!({"schemas": [{"name": "mcp__srv__demo"}]}).to_string(),
                    fehler: None,
                    exit_code: None,
                };
            }
            crate::werkzeug_kind::WerkzeugErgebnis {
                inhalt: "ok".to_owned(),
                fehler: None,
                exit_code: None,
            }
        }
        fn beenden(&self) -> Result<(), ProviderFehler> {
            Ok(())
        }
    }

    // 1. Zwei Laeufe mit unterschiedlichem cwd erzeugen byte-identischen System-Prompt.
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let mut systems = Vec::new();
    for dir in [&dir_a, &dir_b] {
        let transport = FakeTransport::neu(vec![FakeAntwort::ok(antwort_koerper(
            "resp_1",
            "deepseek-flash",
            nachricht_assistent_text("ok", None),
            deepseek_usage(),
        ))]);
        let lauf = lauf_oeffnen(dir.path());
        let spez = lauf_spez(
            dir.path(),
            AnbieterProfil::deepseek("deepseek-flash".to_owned()),
            "sk-test",
            4,
        );
        lauf_ausfuehren(&lauf, &spez, transport.clone());
        let req: Value = serde_json::from_str(&transport.anfragen()[0]).unwrap();
        let sys = req["messages"][0]["content"].as_str().unwrap().to_owned();
        assert!(!sys.contains(&dir.path().display().to_string()), "{sys}");
        assert!(
            req["messages"][1]["content"]
                .as_str()
                .unwrap()
                .contains(&dir.path().display().to_string())
        );
        systems.push(sys);
    }
    assert_eq!(
        systems[0], systems[1],
        "System-Prefix muss ueber verschiedene Arbeitsverzeichnisse identisch sein"
    );

    // 2. Multi-Turn-Lauf mit `mcp_schema`: `tools` bleibt ab Turn 1 byte-identisch!
    let dir = tempfile::tempdir().unwrap();
    let transport = FakeTransport::neu(vec![
        FakeAntwort::ok(antwort_koerper(
            "resp_1",
            "deepseek-flash",
            nachricht_assistent_mit_roh_argumenten(
                "c1",
                "mcp_schema",
                r#"{"names":["mcp__srv__demo"]}"#,
            ),
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "resp_2",
            "deepseek-flash",
            nachricht_assistent_mit_roh_argumenten(
                "c2",
                "mcp_call",
                r#"{"name":"mcp__srv__demo","arguments":{}}"#,
            ),
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "resp_3",
            "deepseek-flash",
            nachricht_assistent_text("fertig", None),
            deepseek_usage(),
        )),
    ]);
    let lauf = lauf_oeffnen(dir.path());
    let mut spez = lauf_spez(
        dir.path(),
        AnbieterProfil::deepseek("deepseek-flash".to_owned()),
        "sk-test",
        6,
    );
    spez.erweiterung = Some(Arc::new(MutierendeFakeErweiterung(Mutex::new(false))));
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);
    let anfragen = transport.anfragen();
    assert_eq!(anfragen.len(), 3);
    let req1: Value = serde_json::from_str(&anfragen[0]).unwrap();
    let req2: Value = serde_json::from_str(&anfragen[1]).unwrap();
    let req3: Value = serde_json::from_str(&anfragen[2]).unwrap();
    assert_eq!(
        req1["tools"], req2["tools"],
        "tools darf nach mcp_schema nicht mutieren"
    );
    assert_eq!(
        req1["tools"], req3["tools"],
        "tools muss ueber alle Runden eingefroren bleiben"
    );
    assert_eq!(req1["messages"][0], req2["messages"][0]);
    assert_eq!(req1["messages"][0], req3["messages"][0]);
}

#[test]
fn disk_spilling_im_provider_loop_lagert_grosse_shell_ausgabe_aus_und_laesst_read_file_nachlesen() {
    struct ShellSpillWerkzeug {
        gross: String,
    }
    impl crate::schleife::WerkzeugAusfuehrer for ShellSpillWerkzeug {
        fn ausfuehren(
            &mut self,
            name: &str,
            _argumente: &Value,
            _frist: std::time::Duration,
            _abbruch: &Abbruch,
        ) -> Result<crate::werkzeug_kind::WerkzeugErgebnis, ProviderFehler> {
            assert_eq!(
                name, "execute_command",
                "read_file auf ausgelagerte Datei muss im Elternprozess bedient werden"
            );
            Ok(crate::werkzeug_kind::WerkzeugErgebnis {
                inhalt: String::new(),
                fehler: Some(self.gross.clone()),
                exit_code: Some(1),
            })
        }
        fn beenden(&mut self, _frist: std::time::Duration) -> Result<(), ProviderFehler> {
            Ok(())
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let daten = tmp.path().join("daten");
    std::fs::create_dir_all(&daten).unwrap();
    let geheim = "sk-ant-api03-secretvalue1234567890abcdef123456";
    let mut zeilen = vec!["exit=1 dauer=12ms".to_owned()];
    for i in 1..=220 {
        if i == 100 {
            zeilen.push(format!("error[E0308]: mismatched types key={geheim}"));
        } else {
            zeilen.push(format!("build-line-{i:03}: {}", "x".repeat(60)));
        }
    }
    let gross = zeilen.join("\n");
    assert!(gross.len() > crate::kontext::SPILL_SCHWELLE_BYTES);

    let run_id = RunId::parse("run_cccccccccccccccccccccccccccccccc").unwrap();
    let erwarteter_pfad = daten
        .join("spill")
        .join(run_id.as_str())
        .join("tool-001-execute_command.log");
    let pfad_str = erwarteter_pfad.to_string_lossy().into_owned();

    let transport = FakeTransport::neu(vec![
        FakeAntwort::ok(antwort_koerper(
            "resp_1",
            "deepseek-flash",
            nachricht_assistent_mit_roh_argumenten(
                "c1",
                "execute_command",
                r#"{"command":"cargo test"}"#,
            ),
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "resp_2",
            "deepseek-flash",
            nachricht_assistent_mit_roh_argumenten(
                "c2",
                "read_file",
                &json!({"path": pfad_str, "offset": 99, "limit": 3, "line_numbers": true})
                    .to_string(),
            ),
            deepseek_usage(),
        )),
        FakeAntwort::ok(antwort_koerper(
            "resp_3",
            "deepseek-flash",
            nachricht_assistent_text("fehler analysiert", None),
            deepseek_usage(),
        )),
    ]);

    let lauf = lauf_oeffnen(tmp.path());
    let mut spez = lauf_spez(
        tmp.path(),
        AnbieterProfil::deepseek("deepseek-flash".to_owned()),
        "sk-test",
        6,
    );
    spez.run_id = run_id;
    spez.zugriff = crate::profil::Zugriff::Ausfuehren;
    spez.daten_wurzel = Some(daten);
    let ergebnis = crate::schleife::provider_lauf(
        &lauf,
        &spez,
        transport.clone(),
        move |_| Ok(ShellSpillWerkzeug { gross }),
        &Abbruch::neu(),
    )
    .unwrap();
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);

    // 1. Datei liegt 0600 und geheimnisgefiltert auf Platte.
    assert!(erwarteter_pfad.is_file());
    let text_auf_platte = std::fs::read_to_string(&erwarteter_pfad).unwrap();
    assert!(!text_auf_platte.contains(geheim));
    assert!(text_auf_platte.contains("[geschwärzt:"));

    // 2. Request 2 bekam kompakte Summary + Pfad; Request 3 bekam den gelesenen Ausschnitt!
    let anfragen = transport.anfragen();
    let req2: Value = serde_json::from_str(&anfragen[1]).unwrap();
    let tool1_msg = req2["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["tool_call_id"] == "c1")
        .unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(tool1_msg.contains("error[E0308]"), "{tool1_msg}");
    assert!(tool1_msg.contains(&pfad_str), "{tool1_msg}");
    assert!(!tool1_msg.contains(geheim));

    let req3: Value = serde_json::from_str(&anfragen[2]).unwrap();
    let tool2_msg = req3["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["tool_call_id"] == "c2")
        .unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(tool2_msg.contains(" 101 | error[E0308]"), "{tool2_msg}");
    assert!(!tool2_msg.contains(geheim));
}

#[test]
fn keine_doppel_injektion_von_standards_und_ui_profil_bei_ketten_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".kalnor")).unwrap();
    std::fs::write(
        tmp.path().join(".kalnor/ui-profile.json"),
        r#"{"version":1,"domain":"tool-dense"}"#,
    )
    .unwrap();
    let transport = FakeTransport::neu(vec![FakeAntwort::ok(antwort_koerper(
        "resp_1",
        "deepseek-flash",
        nachricht_assistent_text("ok", None),
        deepseek_usage(),
    ))]);
    let lauf = lauf_oeffnen(tmp.path());
    let mut spez = lauf_spez(
        tmp.path(),
        AnbieterProfil::deepseek("deepseek-flash".to_owned()),
        "sk-test",
        4,
    );
    spez.standards_guide = Some("- Clean Code (KISS/YAGNI)".to_owned());
    spez.prompt = "Aufgabe\n<<<BEGIN UI_PROFILE abc>>>\n{\"version\":1}\n<<<END UI_PROFILE abc>>>\n<<<BEGIN STANDARDS abc>>>\n- Clean Code\n<<<END STANDARDS abc>>>".to_owned();
    let ergebnis = lauf_ausfuehren(&lauf, &spez, transport.clone());
    assert_eq!(ergebnis.beendet.status, LaufEndStatus::Completed);

    let req: Value = serde_json::from_str(&transport.anfragen()[0]).unwrap();
    let sys = req["messages"][0]["content"].as_str().unwrap();
    assert!(
        !sys.contains("Entwicklungsstandards:"),
        "Standards duerfen nicht doppelt im System-Prompt stehen: {sys}"
    );
    assert!(
        !sys.contains("UI- & Sprach-Vertrag"),
        "UI-Profil darf nicht doppelt im System-Prompt stehen: {sys}"
    );
}
