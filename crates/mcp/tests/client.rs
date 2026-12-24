use kalnor_mcp::{AbbruchHandle, Client, Fehler, Optionen};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
fn optionen() -> Optionen {
    Optionen {
        frist: Duration::from_secs(2),
        beenden_frist: Duration::from_millis(20),
        handschlag: None,
        ..Optionen::default()
    }
}
fn fakemcp() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_fakemcp"));
    command.env_clear();
    #[cfg(windows)]
    if let Some(wurzel) = std::env::var_os("SystemRoot") {
        // Winsock benoetigt den Systempfad auch fuer Loopback.
        command.env("SystemRoot", wurzel);
    }
    command
}
fn skript(config: Value) -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    std::io::Write::write_all(&mut file, config.to_string().as_bytes()).unwrap();
    file
}
struct Kind(std::process::Child);
impl Drop for Kind {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct TestClient {
    client: Client,
    _skript: tempfile::NamedTempFile,
}
impl std::ops::Deref for TestClient {
    type Target = Client;
    fn deref(&self) -> &Client {
        &self.client
    }
}
impl std::ops::DerefMut for TestClient {
    fn deref_mut(&mut self) -> &mut Client {
        &mut self.client
    }
}
fn stdio(config: Value) -> TestClient {
    let file = skript(config);
    let client =
        Client::stdio(fakemcp().arg(file.path()), optionen(), AbbruchHandle::neu()).unwrap();
    TestClient {
        client,
        _skript: file,
    }
}
fn pruefe(client: &mut Client) {
    client.initialisieren().unwrap();
    let tools = client.werkzeuge().unwrap();
    assert_eq!(tools.len(), 2);
    assert!(tools[0].nur_lesen());
    assert!(!tools[1].nur_lesen());
    assert_eq!(
        client.aufrufen("lesen", &json!({})).unwrap()["content"][0]["text"],
        "fertig"
    );
}
#[test]
fn stdio_pagination_aufruf() {
    pruefe(&mut stdio(json!({})));
}
#[test]
fn fallback() {
    let mut c = stdio(json!({"version":"2025-06-18"}));
    pruefe(&mut c);
    assert_eq!(c.protokollversion(), "2025-06-18");
}
#[test]
fn zwischenversion_wird_akzeptiert_unbekannte_nicht() {
    let mut c = stdio(json!({"version":"2025-11-25"}));
    pruefe(&mut c);
    assert_eq!(c.protokollversion(), "2025-11-25");
    assert!(matches!(
        stdio(json!({"version":"2024-11-05"})).initialisieren(),
        Err(Fehler::Protokoll(_))
    ));
}
#[test]
fn json_und_groesse() {
    assert!(matches!(
        stdio(json!({"fehler":"json"})).initialisieren(),
        Err(Fehler::Json(_))
    ));
    assert!(matches!(
        stdio(json!({"fehler":"size"})).initialisieren(),
        Err(Fehler::ZuGross)
    ));
}
#[test]
fn timeout_und_abbruch() {
    let mut c = stdio(json!({"fehler":"timeout"}));
    c.beenden();
    let handle = AbbruchHandle::neu();
    let mut c = Client::stdio(
        fakemcp().arg(json!({"fehler":"timeout"}).to_string()),
        Optionen {
            frist: Duration::from_millis(40),
            ..optionen()
        },
        handle.clone(),
    )
    .unwrap();
    let start = Instant::now();
    assert!(matches!(c.initialisieren(), Err(Fehler::Frist)));
    assert!(start.elapsed() < Duration::from_secs(1));
    handle.abbrechen();
    assert!(matches!(c.initialisieren(), Err(Fehler::Abgebrochen)));
}
fn http(config: Value, opts: Optionen) -> (Client, Kind, tempfile::NamedTempFile) {
    let file = skript(config);
    let child = fakemcp()
        .arg(file.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut child = Kind(child);
    let mut url = String::new();
    BufReader::new(child.0.stdout.take().unwrap())
        .read_line(&mut url)
        .unwrap();
    assert!(!url.is_empty(), "HTTP-Testserver konnte nicht binden");
    (
        Client::http(url.trim(), opts, AbbruchHandle::neu()),
        child,
        file,
    )
}
#[test]
fn http_json_und_sse_session() {
    for sse in [false, true] {
        for version in ["2026-07-28", "2025-06-18"] {
            let (mut c, _kind, _file) = http(
                json!({"transport":"http","sse":sse,"version":version}),
                optionen(),
            );
            pruefe(&mut c);
            assert_eq!(c.protokollversion(), version);
        }
    }
}
#[test]
fn http_fehler() {
    for fehler in ["json", "size", "timeout"] {
        let (mut c, _kind, _file) = http(
            json!({"transport":"http","fehler":fehler}),
            Optionen {
                frist: Duration::from_millis(100),
                ..optionen()
            },
        );
        let result = c.initialisieren();
        match fehler {
            "json" => assert!(matches!(result, Err(Fehler::Json(_)))),
            "size" => assert!(matches!(result, Err(Fehler::ZuGross))),
            _ => assert!(matches!(result, Err(Fehler::Frist) | Err(Fehler::Http(_)))),
        }
    }
}
#[test]
fn skript_antwort_und_verzoegerung() {
    let mut c = stdio(
        json!({"verzoegerung_ms":1,"antworten":{"tools/list":{"tools":[{"name":"eigene","inputSchema":{}}]},"tools/call":{"content":[]}}}),
    );
    c.initialisieren().unwrap();
    assert_eq!(c.werkzeuge().unwrap()[0].name, "eigene");
    assert_eq!(
        c.aufrufen("eigene", &json!({})).unwrap(),
        json!({"content":[]})
    );
}

#[test]
fn stdin_schliessen_und_diagnose_begrenzen() {
    let mut c = Client::stdio(
        fakemcp().arg(json!({"stderr":true}).to_string()),
        Optionen {
            beenden_frist: Duration::from_secs(1),
            ..optionen()
        },
        AbbruchHandle::neu(),
    )
    .unwrap();
    c.initialisieren().unwrap();
    let diagnose_start = Instant::now();
    while c.diagnose().len() < 4096 && diagnose_start.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let start = Instant::now();
    c.beenden();
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(c.diagnose().len(), 4096);
    assert!(matches!(c.initialisieren(), Err(Fehler::Beendet)));
}
#[test]
fn abbruch_waehrend_anfrage() {
    let handle = AbbruchHandle::neu();
    let mut c = Client::stdio(
        fakemcp().arg(json!({"fehler":"timeout"}).to_string()),
        optionen(),
        handle.clone(),
    )
    .unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        handle.abbrechen();
    });
    let start = Instant::now();
    assert!(matches!(c.initialisieren(), Err(Fehler::Abgebrochen)));
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn handschlagzeile_wird_verworfen() {
    for handschlag in ["HANDSCHLAG", "HANDSCHLAG\r"] {
        let mut c = Client::stdio(
            fakemcp().arg(json!({"handschlag":handschlag}).to_string()),
            Optionen {
                handschlag: Some("HANDSCHLAG".into()),
                ..optionen()
            },
            AbbruchHandle::neu(),
        )
        .unwrap();
        c.initialisieren().unwrap();
        assert!(!c.werkzeuge().unwrap().is_empty());
    }
}

#[test]
fn falscher_handschlag_verhindert_initialisierung_und_werkzeugaufruf() {
    let mut c = Client::stdio(
        fakemcp().arg(json!({"handschlag":"FALSCH"}).to_string()),
        Optionen {
            handschlag: Some("HANDSCHLAG".into()),
            ..optionen()
        },
        AbbruchHandle::neu(),
    )
    .unwrap();
    assert!(matches!(c.initialisieren(), Err(Fehler::Beendet)));
    assert!(matches!(
        c.aufrufen("lesen", &json!({})),
        Err(Fehler::Protokoll(_))
    ));
}

#[test]
fn gemeinsame_startfrist_gilt_fuer_initialize_und_discovery_stdio() {
    let handle = AbbruchHandle::neu();
    let mut c = Client::stdio(
        fakemcp().arg(json!({"verzoegerung_ms":300}).to_string()),
        Optionen {
            frist: Duration::from_secs(5),
            ..optionen()
        },
        handle,
    )
    .unwrap();
    let start = Instant::now();
    let ende = Some(start + Duration::from_millis(500));
    c.initialisieren_bis(ende).unwrap();
    assert!(matches!(c.werkzeuge_bis(ende), Err(Fehler::Frist)));
    assert!(
        start.elapsed() < Duration::from_millis(900),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn gemeinsame_startfrist_gilt_auch_fuer_http() {
    let (mut c, _kind, _file) = http(
        json!({"transport":"http","verzoegerung_ms":300}),
        Optionen {
            frist: Duration::from_secs(5),
            ..optionen()
        },
    );
    let start = Instant::now();
    let ende = Some(start + Duration::from_millis(500));
    c.initialisieren_bis(ende).unwrap();
    assert!(matches!(
        c.werkzeuge_bis(ende),
        Err(Fehler::Frist | Fehler::Http(_))
    ));
    assert!(
        start.elapsed() < Duration::from_millis(900),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn zahlen_und_texte_werden_geschwaerzt() {
    let g = vec![
        ("N".to_owned(), "12345678".to_owned()),
        ("K".to_owned(), "kurz".to_owned()),
    ];
    let w = kalnor_mcp::schwaerzen_wert(
        &json!({"a": 12345678, "b": 9912345678u64, "c": 42, "d": "x12345678y", "kurz": 1234}),
        &g,
    );
    assert_eq!(w["a"], "[geschwärzt:N]");
    assert_eq!(w["b"], "[geschwärzt:N]");
    assert_eq!(w["c"], 42);
    assert_eq!(w["d"], "x[geschwärzt:N]y");
    assert_eq!(w["kurz"], 1234, "Werte unter 8 Zeichen bleiben");
}

#[test]
fn http_mit_headern_sendet_auth_und_lehnt_verbotene_header_ab() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    // Verbotene / manipulierte Header werden vor dem Netzaufruf abgewiesen.
    for (name, wert) in [
        ("Host", "evil.example"),
        ("Content-Type", "text/plain"),
        ("Content-Length", "999"),
        ("Transfer-Encoding", "chunked"),
        ("", "leer"),
        ("X-Bad\r\nInjected", "1"),
        ("Authorization", "Bearer a\r\nX-Inject: b"),
    ] {
        let err = kalnor_mcp::http_post_mit_headern(
            "http://127.0.0.1:9/mcp",
            &[(name.to_owned(), wert.to_owned())],
            None,
            "2025-03-26",
            r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
            true,
            Duration::from_millis(200),
        );
        assert!(
            matches!(err, Err(Fehler::Http(_))),
            "Header ({name:?}, {wert:?}) muss abgelehnt werden: {err:?}"
        );
    }

    // Gültige benutzerdefinierte Header (inkl. Authorization) kommen beim Server an.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).expect("read");
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        let body = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(resp.as_bytes()).expect("write");
        let _ = stream.flush();
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut drain = [0u8; 64];
        while matches!(stream.read(&mut drain), Ok(n) if n > 0) {}
        req
    });

    let (antwort, _) = kalnor_mcp::http_post_mit_headern(
        &format!("http://{addr}/mcp"),
        &[
            ("Authorization".to_owned(), "Bearer geheim-test".to_owned()),
            ("X-Custom-Tenant".to_owned(), "demo".to_owned()),
        ],
        None,
        "2025-03-26",
        r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
        true,
        Duration::from_secs(2),
    )
    .expect("http_post_mit_headern");
    assert_eq!(antwort.unwrap()["id"], 1);
    let raw_req = server.join().expect("server thread").to_ascii_lowercase();
    assert!(
        raw_req.contains("authorization: bearer geheim-test"),
        "Authorization-Header fehlt im Request: {raw_req}"
    );
    assert!(
        raw_req.contains("x-custom-tenant: demo"),
        "Custom-Header fehlt im Request: {raw_req}"
    );
}

#[test]
fn stdio_elicitation_roundtrip_mid_tool_call() {
    use kalnor_mcp::{ElicitationRequest, ElicitationResponse};
    use std::sync::Arc;

    let cfg = skript(json!({"elicitation_probe": true}));
    let mut cmd = fakemcp();
    cmd.arg(cfg.path());
    let mut opt = optionen();
    opt.elicitation = Some(Arc::new(|req: &ElicitationRequest| {
        assert_eq!(req.message, "Select deployment target");
        ElicitationResponse::accept(json!({"target": "staging"}))
    }));
    let mut client = Client::stdio(&mut cmd, opt, AbbruchHandle::neu()).expect("stdio");
    client.initialisieren().expect("init");
    let res = client.aufrufen("lesen", &json!({})).expect("tools/call");
    let text = res["content"][0]["text"].as_str().unwrap_or("");
    assert_eq!(text, "elicited:accept:staging");
}

#[test]
fn stdio_elicitation_pauses_tool_call_timeout_while_waiting_for_user() {
    use kalnor_mcp::{ElicitationRequest, ElicitationResponse};
    use std::sync::Arc;

    let cfg = skript(json!({"elicitation_probe": true}));
    let mut cmd = fakemcp();
    cmd.arg(cfg.path());
    let mut opt = optionen();
    // Elicitation handler sleeps 350ms, longer than the 180ms tool-call timeout.
    opt.elicitation = Some(Arc::new(|_req: &ElicitationRequest| {
        std::thread::sleep(Duration::from_millis(350));
        ElicitationResponse::accept(json!({"target": "prod"}))
    }));
    let mut client = Client::stdio(&mut cmd, opt, AbbruchHandle::neu()).expect("stdio");
    client.initialisieren().expect("init");
    client.frist_setzen(Duration::from_millis(180));
    let res = client
        .aufrufen("lesen", &json!({}))
        .expect("tools/call must not time out while awaiting user elicitation");
    let text = res["content"][0]["text"].as_str().unwrap_or("");
    assert_eq!(text, "elicited:accept:prod");
}
