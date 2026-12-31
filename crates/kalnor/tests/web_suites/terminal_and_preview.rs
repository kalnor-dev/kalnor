//! Integration test suite slice: `terminal_and_preview`.

use super::*;

// ---------- Terminal in der App ----------

/// Rohe WebSocket-Verbindung (ohne Client-Bibliothek): Handshake, maskierte Rahmen senden,
/// Server-Rahmen lesen. Liefert Status und, bei 101, den Strom.
fn ws_verbinden(
    server: &Server,
    cookie: Option<&str>,
    origin: Option<&str>,
    query: &str,
) -> (u16, Option<std::net::TcpStream>) {
    use std::net::TcpStream;
    let mut strom = TcpStream::connect(("127.0.0.1", server.port)).expect("verbinden");
    strom
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("Timeout");
    let mut anfrage = format!(
        "GET /api/terminal{query} HTTP/1.1\r\nHost: kalnor.localhost:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n",
        server.port
    );
    if let Some(cookie) = cookie {
        anfrage.push_str(&format!("Cookie: {cookie}\r\n"));
    }
    if let Some(origin) = origin {
        anfrage.push_str(&format!("Origin: {origin}\r\n"));
    }
    anfrage.push_str("\r\n");
    strom
        .write_all(anfrage.as_bytes())
        .expect("Handshake senden");
    let mut kopf = Vec::new();
    let ende = Instant::now() + Duration::from_secs(10);
    while !kopf.windows(4).any(|f| f == b"\r\n\r\n") {
        assert!(Instant::now() < ende, "Handshake-Antwort fehlt");
        let mut b = [0_u8; 1];
        match strom.read(&mut b) {
            Ok(0) => break,
            Ok(_) => kopf.push(b[0]),
            Err(_) => {}
        }
    }
    let text = String::from_utf8_lossy(&kopf).into_owned();
    let status: u16 = text
        .split_whitespace()
        .nth(1)
        .and_then(|z| z.parse().ok())
        .expect("Status");
    if status == 101 {
        (status, Some(strom))
    } else {
        (status, None)
    }
}

fn ws_senden(strom: &mut std::net::TcpStream, opcode: u8, nutzlast: &[u8]) {
    let maske = [0x12_u8, 0x34, 0x56, 0x78];
    let mut rahmen = vec![0x80 | opcode];
    if nutzlast.len() < 126 {
        rahmen.push(0x80 | nutzlast.len() as u8);
    } else {
        rahmen.push(0x80 | 126);
        rahmen.extend_from_slice(&(nutzlast.len() as u16).to_be_bytes());
    }
    rahmen.extend_from_slice(&maske);
    rahmen.extend(nutzlast.iter().enumerate().map(|(i, b)| b ^ maske[i % 4]));
    strom.write_all(&rahmen).expect("Rahmen senden");
}

/// Liest Rahmen, bis `nadel` in der gesammelten Ausgabe steht (true) oder die Frist ablaeuft
/// beziehungsweise die Verbindung endet (false).
fn ws_lesen_bis(strom: &mut std::net::TcpStream, nadel: &str, frist: Duration) -> bool {
    let ende = Instant::now() + frist;
    let mut gesamt = Vec::new();
    while Instant::now() < ende {
        match ws_rahmen(strom) {
            Rahmen::Daten(d) => {
                gesamt.extend_from_slice(&d);
                if String::from_utf8_lossy(&gesamt).contains(nadel) {
                    return true;
                }
            }
            Rahmen::Nichts => {}
            Rahmen::Ende => return false,
        }
    }
    false
}

/// Wartet, bis der Server die Verbindung beendet (Close-Rahmen oder EOF).
fn ws_ende_abwarten(strom: &mut std::net::TcpStream, frist: Duration) -> bool {
    let ende = Instant::now() + frist;
    while Instant::now() < ende {
        if matches!(ws_rahmen(strom), Rahmen::Ende) {
            return true;
        }
    }
    false
}

pub(super) enum Rahmen {
    Daten(Vec<u8>),
    Nichts,
    Ende,
}

fn ws_rahmen(strom: &mut std::net::TcpStream) -> Rahmen {
    let mut kopf = [0_u8; 2];
    match strom.read(&mut kopf[..1]) {
        Ok(0) => return Rahmen::Ende,
        Ok(_) => {}
        Err(f)
            if matches!(
                f.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            return Rahmen::Nichts;
        }
        Err(_) => return Rahmen::Ende,
    }
    let voll = |strom: &mut std::net::TcpStream, ziel: &mut [u8]| -> bool {
        let mut fertig = 0;
        let ende = Instant::now() + Duration::from_secs(5);
        while fertig < ziel.len() && Instant::now() < ende {
            match strom.read(&mut ziel[fertig..]) {
                Ok(0) => return false,
                Ok(n) => fertig += n,
                Err(_) => {}
            }
        }
        fertig == ziel.len()
    };
    if !voll(strom, &mut kopf[1..2]) {
        return Rahmen::Ende;
    }
    let opcode = kopf[0] & 0x0f;
    let mut laenge = usize::from(kopf[1] & 0x7f);
    if laenge == 126 {
        let mut b = [0_u8; 2];
        if !voll(strom, &mut b) {
            return Rahmen::Ende;
        }
        laenge = usize::from(u16::from_be_bytes(b));
    } else if laenge == 127 {
        let mut b = [0_u8; 8];
        if !voll(strom, &mut b) {
            return Rahmen::Ende;
        }
        laenge = usize::try_from(u64::from_be_bytes(b)).expect("Laenge");
    }
    let mut nutzlast = vec![0_u8; laenge];
    if !voll(strom, &mut nutzlast) {
        return Rahmen::Ende;
    }
    if opcode == 8 {
        Rahmen::Ende
    } else if opcode == 2 {
        Rahmen::Daten(nutzlast)
    } else {
        Rahmen::Nichts
    }
}

fn setsid_da() -> bool {
    std::env::var_os("PATH")
        .is_some_and(|pfade| std::env::split_paths(&pfade).any(|p| p.join("setsid").is_file()))
}

fn terminal_umgebung() -> [(&'static str, &'static str); 3] {
    [
        ("SHELL", "/bin/sh"),
        ("DEEPSEEK_API_KEY", "geheim123456789abc"),
        ("MEIN_DIENST_TOKEN", "geheim123456789abc"),
    ]
}

fn terminal_erlauben(server: &Server, cookie: &str, an: bool) {
    let antwort = post_json(
        server,
        cookie,
        "/api/terminal/settings",
        serde_json::json!({"enabled": an}),
    );
    assert_eq!(antwort.status().as_u16(), 200);
}

#[test]
fn terminal_ist_standardmaessig_aus_und_der_server_lehnt_ab() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &terminal_umgebung());
    let cookie = anmelden(&server);
    let einstellung = json_antwort(get_cookie(&server, &cookie, "/api/terminal/settings"));
    assert_eq!(einstellung["enabled"], false);
    let (status, _) = ws_verbinden(&server, Some(&cookie), Some(&server.origin()), "");
    assert_eq!(status, 403, "aus: Verbindung abgelehnt");

    // Schalter nur per POST mit X-Kalnor und Origin.
    assert_eq!(
        post_json_ohne_origin(&server, &cookie, "/api/terminal/settings")
            .status()
            .as_u16(),
        403
    );
    let (status, _) = ws_verbinden(&server, Some(&cookie), Some(&server.origin()), "");
    assert_eq!(status, 403, "weiter aus nach abgelehntem POST");

    // Ein / ist serverseitig gespeichert, andere Felder bleiben erhalten.
    let konfig = home.join(".config/kalnor/web.v1.json");
    fs::create_dir_all(konfig.parent().expect("Ordner")).expect("Konfigordner");
    fs::write(&konfig, r#"{"general_dir": "~/Kalnor/Allgemein"}"#).expect("Konfig");
    terminal_erlauben(&server, &cookie, true);
    let gespeichert: Value =
        serde_json::from_str(&fs::read_to_string(&konfig).expect("lesen")).expect("JSON");
    assert_eq!(gespeichert["terminal_enabled"], true);
    assert_eq!(gespeichert["general_dir"], "~/Kalnor/Allgemein");
    assert_eq!(
        fs::metadata(&konfig).expect("Meta").permissions().mode() & 0o777,
        0o600
    );
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("\"terminal_setting\""), "{audit}");
    terminal_erlauben(&server, &cookie, false);
    let (status, _) = ws_verbinden(&server, Some(&cookie), Some(&server.origin()), "");
    assert_eq!(status, 403);
    server.stoppen();
}

#[test]
fn terminal_verlangt_sitzung_und_exakten_origin() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &terminal_umgebung());
    let cookie = anmelden(&server);
    terminal_erlauben(&server, &cookie, true);
    let (status, _) = ws_verbinden(&server, None, Some(&server.origin()), "");
    assert_eq!(status, 401, "ohne Cookie");
    let (status, _) = ws_verbinden(
        &server,
        Some("kalnor_session_1=falsch"),
        Some(&server.origin()),
        "",
    );
    assert_eq!(status, 401, "falsches Cookie");
    let (status, _) = ws_verbinden(&server, Some(&cookie), None, "");
    assert_eq!(status, 403, "ohne Origin");
    for origin in [
        "http://evil.example",
        "http://127.0.0.1:1",
        format!("http://kalnor.localhost:{}", server.port + 1).as_str(),
        format!("https://kalnor.localhost:{}", server.port).as_str(),
    ] {
        let (status, _) = ws_verbinden(&server, Some(&cookie), Some(origin), "");
        assert_eq!(status, 403, "Origin {origin}");
    }
    server.stoppen();
}

#[test]
fn terminal_echo_umgebung_limit_und_ende() {
    if !setsid_da() {
        eprintln!("setsid fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &terminal_umgebung());
    let cookie = anmelden(&server);
    terminal_erlauben(&server, &cookie, true);
    let origin = server.origin();

    let (status, strom) = ws_verbinden(&server, Some(&cookie), Some(&origin), "?cols=100&rows=30");
    assert_eq!(status, 101);
    let mut erstes = strom.expect("Strom");
    ws_senden(&mut erstes, 2, b"echo kalnor-$((1+1))\n");
    assert!(
        ws_lesen_bis(&mut erstes, "kalnor-2", Duration::from_secs(10)),
        "Echo des Befehls"
    );
    // Keine Schluessel in der Umgebung; Groesse stammt aus der Abfrage und aus resize.
    ws_senden(
        &mut erstes,
        2,
        b"echo K=$(env | grep -c -E '_API_KEY|_TOKEN|_SECRET')\n",
    );
    assert!(
        ws_lesen_bis(&mut erstes, "K=0", Duration::from_secs(10)),
        "Umgebung ohne Schluessel"
    );
    ws_senden(&mut erstes, 2, b"echo S=$(stty size | tr ' ' x)\n");
    assert!(ws_lesen_bis(
        &mut erstes,
        "S=30x100",
        Duration::from_secs(10)
    ));
    ws_senden(&mut erstes, 1, br#"{"resize":[90,20]}"#);
    ws_senden(&mut erstes, 2, b"echo R=$(stty size | tr ' ' x)\n");
    assert!(
        ws_lesen_bis(&mut erstes, "R=20x90", Duration::from_secs(10)),
        "resize"
    );

    // Limit 4.
    let mut weitere = Vec::new();
    for _ in 0..3 {
        let (status, strom) = ws_verbinden(&server, Some(&cookie), Some(&origin), "");
        assert_eq!(status, 101);
        weitere.push(strom.expect("Strom"));
    }
    let (status, _) = ws_verbinden(&server, Some(&cookie), Some(&origin), "");
    assert_eq!(status, 429, "fuenftes Terminal");

    // Die Shell endet mit `exit`; danach ist wieder Platz.
    ws_senden(&mut erstes, 2, b"exit\n");
    assert!(
        ws_ende_abwarten(&mut erstes, Duration::from_secs(10)),
        "Ende nach exit"
    );
    let ende = Instant::now() + Duration::from_secs(10);
    let mut sechstes = loop {
        let (status, strom) = ws_verbinden(&server, Some(&cookie), Some(&origin), "");
        if status == 101 {
            break strom.expect("Strom");
        }
        assert!(Instant::now() < ende, "Platz wird nicht frei: {status}");
        thread::sleep(Duration::from_millis(200));
    };

    // Abmelden beendet alle Terminals.
    let antwort = agent()
        .post(server.pfad_url("/logout").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie.as_str())
        .header("X-Kalnor", "1")
        .header("Origin", origin.as_str())
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("POST /logout");
    assert_eq!(antwort.status().as_u16(), 200);
    assert!(
        ws_ende_abwarten(&mut sechstes, Duration::from_secs(10)),
        "Ende beim Abmelden"
    );
    for strom in &mut weitere {
        assert!(
            ws_ende_abwarten(strom, Duration::from_secs(10)),
            "Ende beim Abmelden"
        );
    }
    let audit = fs::read_to_string(audit_pfad(&daten)).expect("Audit");
    assert!(audit.contains("\"terminal_open\""), "{audit}");
    assert!(audit.contains("\"terminal_close\""), "{audit}");
    assert!(!audit.contains("kalnor-2"), "kein Inhalt im Audit");
    server.stoppen();
}

#[test]
fn terminal_endet_wenn_der_schalter_ausgeschaltet_wird() {
    if !setsid_da() {
        eprintln!("setsid fehlt, Test uebersprungen");
        return;
    }
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &terminal_umgebung());
    let cookie = anmelden(&server);
    terminal_erlauben(&server, &cookie, true);
    let (status, strom) = ws_verbinden(&server, Some(&cookie), Some(&server.origin()), "");
    assert_eq!(status, 101);
    let mut strom = strom.expect("Strom");
    terminal_erlauben(&server, &cookie, false);
    assert!(ws_ende_abwarten(&mut strom, Duration::from_secs(10)));
    server.stoppen();
}

/// Strukturregeln fuer den Terminal-Client und das eingebettete xterm.js: terminal.js folgt den
/// Regeln des eigenen Client-Codes, xterm.mjs ist als Fremdcode ausgenommen (eigene Datei,
/// Patch fuer die CSP), die CSP bleibt unveraendert.
#[test]
fn terminal_struktur_csp_unveraendert_und_xterm_gepatcht() {
    let js = include_str!("../../src/web/terminal.js");
    for muster in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "eval(",
        "new Function",
        "document.write",
        "setAttribute",
        ".href=",
        ".src=",
        "srcdoc",
        "javascript:",
        "DOMParser",
        "style=",
        "createElement",
    ] {
        assert!(!js.contains(muster), "terminal.js enthaelt {muster}");
    }
    assert!(
        !js.contains("window.addEventListener"),
        "keine Fensternachrichten"
    );
    assert_eq!(js.matches("new WebSocket(").count(), 1);
    assert!(
        js.contains("\"ws://\" + window.location.host"),
        "nur der eigene Origin"
    );
    let xterm = include_str!("../../src/web/vendor/xterm/xterm.mjs");
    assert!(
        !xterm.contains("createElement(\"style\")"),
        "kein <style>-Element"
    );
    assert!(
        !xterm.contains("setAttribute(\"style\""),
        "kein style-Attribut"
    );
    assert!(!xterm.contains("eval(") && !xterm.contains("new Function"));
    assert!(xterm.contains("adoptedStyleSheets"));
    let readme = include_str!("../../src/web/vendor/xterm/README.md");
    assert!(
        readme.contains("sha512-TQwDdQGtwwDt"),
        "Pruefsumme dokumentiert"
    );
    assert!(
        include_str!("../../src/web/vendor/xterm/LICENSE").contains("Permission is hereby granted")
    );
    assert!(include_str!("../../../../docs/lizenzen.md").contains("xterm.js"));
    // Die CSP bleibt wie sie war: kein unsafe-inline, kein ws:, connect-src 'self'.
    let server = include_str!("../../src/web/mod.rs");
    assert!(server.contains(
        "default-src 'none'; font-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; media-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
    ));
    assert!(!server.contains("unsafe-inline"));
}

/// P1c-Struktur: Schrift-Regeln im Strukturtest. Nur `font-src 'self'` kommt zur CSP dazu, jede
/// `url(` im CSS zeigt auf eine eingebundene Schriftdatei, kein `@import`, keine fremde Adresse,
/// der Schriftstapel nennt IBM Plex mit Rueckfall und ohne Inter, der OFL-Text liegt bei.
#[test]
fn schrift_regeln_im_strukturtest() {
    let css = ALLE_CSS;
    let html = include_str!("../../src/web/index.html");
    let server = include_str!("../../src/web/mod.rs");
    assert_eq!(
        server.matches("font-src").count(),
        1,
        "genau eine font-src-Angabe"
    );
    assert!(server.contains("default-src 'none'; font-src 'self'; script-src 'self';"));
    for (name, text) in EINGEBETTETE_CSS
        .iter()
        .chain(EINGEBETTETE_JS.iter())
        .chain(std::iter::once(&("index.html", html)))
    {
        assert!(!text.contains("@import"), "{name}: kein @import");
        assert!(
            !text.contains("fonts.googleapis"),
            "{name}: keine fremde Schrift"
        );
    }
    for (name, text) in EINGEBETTETE_CSS
        .iter()
        .chain(std::iter::once(&("index.html", html)))
    {
        assert!(
            !text.contains("http://") && !text.contains("https://"),
            "{name}: keine absolute Adresse im Markup oder CSS"
        );
    }
    assert_eq!(css.matches("@font-face").count(), 4, "vier Schnitte");
    for (i, _) in css.match_indices("url(") {
        let rest = &css[i..];
        assert!(
            rest.starts_with("url(\"/schrift/kalnor-"),
            "url( nur fuer eingebundene Schriften: {}",
            &rest[..rest.len().min(60)]
        );
        let datei = rest
            .trim_start_matches("url(\"/schrift/")
            .split('"')
            .next()
            .expect("Dateiname");
        assert!(
            server.contains(&format!("include_bytes!(\"schrift/{datei}\")")),
            "{datei} ist nicht eingebunden"
        );
    }
    assert!(css.contains("\"IBM Plex Sans\", system-ui, \"Segoe UI\", sans-serif"));
    assert!(css.contains("\"IBM Plex Mono\", \"Noto Sans Mono\", ui-monospace, monospace"));
    assert!(
        !css.contains("Inter,") && !css.contains("Inter\""),
        "Inter ist gestrichen"
    );
    let ofl = include_str!("../../src/web/schrift/OFL.txt");
    assert!(ofl.contains("SIL OPEN FONT LICENSE Version 1.1"));
    assert!(ofl.contains("Copyright © 2017 IBM Corp."));
}

/// P1c-Struktur: Strukturregeln des Fenstergeruests. Breiten schreibt nur `layoutCssSetzen`
/// (CSSOM), sonst greift kein Code auf `.style` zu; jede Zone hat ihren Griff als Separator mit
/// Tastaturfokus; die Reiterleiste des Arbeitsbereichs folgt dem APG-Muster; es gibt eine
/// Live-Region; jeder Bereich der Registry hat seinen Inhalt im Markup.
#[test]
fn fenstergeruest_strukturregeln() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");

    // Zwei sanktionierte Stellen: die Breiten (`layoutCssSetzen`) und die Position des
    // Aktionsmenues (`menuePlatzieren`, Variablen --menue-x/-y am Popover).
    assert_eq!(
        js.matches(".style.setProperty").count(),
        2,
        "genau zwei Stellen setzen CSS-Variablen"
    );
    assert_eq!(
        js.matches(".style").count(),
        2,
        "kein weiterer Zugriff auf .style"
    );
    let menue_stelle = js
        .split("function menuePlatzieren(x, y, rechtsbuendig) {")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("menuePlatzieren");
    assert!(menue_stelle.contains("--menue-x") && menue_stelle.contains("--menue-y"));
    let stelle = js
        .split("function layoutCssSetzen(breiten) {")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("layoutCssSetzen");
    assert!(stelle.contains("document.documentElement"));
    assert!(stelle.contains(".style.setProperty"));
    for variable in [
        "--breite-links",
        "--breite-arbeitsbereich",
        "--breite-details",
        "--hoehe-eingabe",
    ] {
        assert!(
            css.contains(&format!("{variable}: ")),
            "{variable} fehlt auf :root"
        );
        assert!(
            css.contains(&format!("var({variable})")),
            "{variable} wird nicht benutzt"
        );
        assert!(
            js.contains(&format!("\"{variable}\"")),
            "{variable} im Client"
        );
    }

    for (zone, ziel) in [
        ("liste", "spalte"),
        ("arbeit", "z-arbeit"),
        ("details", "z-details"),
    ] {
        let anfang = html
            .find(&format!("id=\"griff-{zone}\""))
            .unwrap_or_else(|| panic!("Griff {zone} fehlt"));
        let tag_anfang = html[..anfang].rfind('<').expect("Tag-Anfang");
        let tag_ende = anfang + html[anfang..].find('>').expect("Tag-Ende");
        let tag = &html[tag_anfang..=tag_ende];
        for teil in [
            "role=\"separator\"",
            "tabindex=\"0\"",
            "aria-orientation=\"vertical\"",
            "aria-label=\"",
        ] {
            assert!(tag.contains(teil), "Griff {zone} ohne {teil}: {tag}");
        }
        assert!(
            tag.contains(&format!("aria-controls=\"{ziel}\"")),
            "Griff {zone}: {tag}"
        );
    }
    for (id, ziel) in [
        ("griff-start-eingabe", "c-prompt"),
        ("griff-folge-eingabe", "folge-prompt"),
    ] {
        let anfang = html
            .find(&format!("id=\"{id}\""))
            .unwrap_or_else(|| panic!("Griff {id} fehlt"));
        let tag_anfang = html[..anfang].rfind('<').expect("Tag-Anfang");
        let tag_ende = anfang + html[anfang..].find('>').expect("Tag-Ende");
        let tag = &html[tag_anfang..=tag_ende];
        for teil in [
            "role=\"separator\"",
            "tabindex=\"0\"",
            "aria-orientation=\"horizontal\"",
            "aria-label=\"",
        ] {
            assert!(tag.contains(teil), "Griff {id} ohne {teil}: {tag}");
        }
        assert!(
            tag.contains(&format!("aria-controls=\"{ziel}\"")),
            "Griff {id}: {tag}"
        );
    }
    assert!(
        js.contains(
            "details: { variable: \"--breite-details\", min: 260, max: 640, standard: 320, richtung: -1, name: \"Details\" }"
        ),
        "Rechte Detailsspalte muss bis 640 px verbreiterbar sein wie die linke Liste"
    );

    for teil in [
        "setPointerCapture",
        "\"dblclick\"",
        "ariaValueNow",
        "ariaValueMax",
    ] {
        assert!(js.contains(teil), "Griffe ohne {teil}");
    }

    // Reiter nach ARIA-APG: tablist, Pfeile, Pos1/Ende, Roving-Tabindex, aria-controls
    let reiter = html
        .split("id=\"d-reiter\"")
        .nth(1)
        .and_then(|t| t.split("</div>").next())
        .expect("Reiterleiste");
    assert!(
        !reiter.contains("tab-verlauf"),
        "der Verlauf ist kein Reiter mehr"
    );
    assert_eq!(reiter.matches("role=\"tab\"").count(), 7);
    assert_eq!(reiter.matches("aria-controls=\"panel-").count(), 7);
    let tasten = js
        .split("function reiterTasten(ereignis) {")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("reiterTasten");
    for taste in ["ArrowRight", "ArrowLeft", "Home", "End"] {
        assert!(tasten.contains(taste), "Reiter ohne {taste}");
    }
    assert!(js.contains("k.tabIndex = k === gewaehlt ? 0 : -1;"));

    assert!(html.contains(
        "<div id=\"live\" class=\"sr-only\" aria-live=\"polite\" aria-atomic=\"true\"></div>"
    ));
    let registry = js
        .split("const BEREICHE = [")
        .nth(1)
        .and_then(|t| t.split("\n];").next())
        .expect("Registry");
    let mut anzahl = 0;
    for zeile in registry.lines().filter(|z| z.contains("id: \"")) {
        let id = zeile
            .split("id: \"")
            .nth(1)
            .and_then(|t| t.split('"').next())
            .expect("id");
        assert!(
            html.contains(&format!("data-bereich=\"{id}\"")),
            "Bereich {id} ohne Markup"
        );
        anzahl += 1;
    }
    assert!(anzahl >= 3, "Registry mit {anzahl} Bereichen");
    assert!(html.contains("<template id=\"t-bereich-kopf\">"));
    let startlink = html
        .split("<nav id=\"rail\"")
        .nth(1)
        .and_then(|rail| rail.split("<a ").nth(1))
        .and_then(|link| link.split("</a>").next())
        .expect("Link zur Startseite");
    for merkmal in [
        "href=\"#/\"",
        "data-i18n-aria-label=\"nav.home\"",
        "data-i18n-title=\"nav.home\"",
        "<use href=\"#i-home\"",
    ] {
        assert!(startlink.contains(merkmal), "{merkmal} fehlt im Startlink");
    }
    assert!(!startlink.contains("<span"));
    assert!(html.contains("<symbol id=\"i-home\""));
    assert!(css.contains("width: var(--breite-rail);") && css.contains("--breite-rail: 56px;"));
    // Speicher nur in try/catch
    let speicher = js
        .split("function layoutRoh() {")
        .nth(1)
        .and_then(|t| t.split("function layoutLaden()").next())
        .expect("Speicher");
    assert_eq!(
        speicher.matches("localStorage").count(),
        speicher.matches("try {").count(),
        "jeder Zugriff auf localStorage in try"
    );
}

/// P1c-Struktur: Fuehrt die reinen Funktionen des Fenstergeruests (app.js, „P1c: Fenstergerüst“
/// bis „Fenstergerüst: DOM“) in Node aus: Breiten und Grenzen, Verdraengung, Verlauf >= 520 px,
/// Tastatur am Griff, Lesen, Neuladen und Zuruecksetzen des gespeicherten Zustands.
#[test]
fn fenstergeruest_breite_reset_und_tastatur() {
    let js = include_str!("../../src/web/app.js");
    let logik = js
        .split("/* ---------- P1c: Fenstergerüst ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Fenstergerüst: DOM ---------- */")
                .next()
        })
        .expect("Logik des Fenstergeruests");
    for verboten in ["document", "window", "localStorage", "$("] {
        assert!(
            !logik.contains(verboten),
            "reine Layout-Logik enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test des Fenstergeruests uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    const TR_STUB: &str = "function tr(_k, f, p) { if (typeof f === 'string' && p) { let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{' + k + '}').join(String(v)); return t; } return f; }\n";
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!(
            "{TR_STUB}/* ---------- P1c: Fenstergerüst ----------{logik}\n{}",
            include_str!("../js/layout_geruest.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Fuehrt den Originalcode des Markdown-Renderers (app.js, „Markdown: Logik“ bis „Markdown: Ende“) in Node
/// aus: Antworttext wird zu DOM-Knoten (nur textContent), boesartige Eingaben (Skript-Tags, javascript:-
/// Links, HTML im Text) werden nie ausfuehrbar; Unbekanntes bleibt Text.
#[test]
fn markdown_renderer_macht_aus_boesartigem_text_nichts_ausfuehrbares() {
    let js = include_str!("../../src/web/app.js");
    let logik = js
        .split("/* ---------- Markdown: Logik ----------")
        .nth(1)
        .and_then(|t| t.split("/* ---------- Markdown: Ende ---------- */").next())
        .expect("Logik des Markdown-Renderers");
    for verboten in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "setAttribute",
        "window",
        "localStorage",
        "$(",
    ] {
        assert!(
            !logik.contains(verboten),
            "Markdown-Code enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test des Markdown-Renderers uebersprungen");
        return;
    }
    let vorlage = include_str!("../js/markdown_render.js");
    let (kopf, szenarien) = vorlage
        .split_once("// ---- Szenarien ----")
        .expect("Szenarien");
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!("{kopf}\n/* ---------- Markdown: Logik ----------{logik}\n// ---- Szenarien ----{szenarien}"),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Listenlogik (app.js, „Liste nach Projekt: Logik“ bis „Liste nach Projekt: Ende“) in Node: Gruppierung
/// nach Projekt (jedes Gespraech genau einmal, Allgemein zuletzt), gemerkte Werte, Fenstertitel.
#[test]
fn liste_nach_projekt_gruppiert_jedes_gespraech_einmal() {
    let js = include_str!("../../src/web/app.js");
    let logik = js
        .split("/* ---------- Liste nach Projekt: Logik ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Liste nach Projekt: Ende ---------- */")
                .next()
        })
        .expect("Listenlogik");
    for verboten in ["document", "window", "localStorage", "$("] {
        assert!(
            !logik.contains(verboten),
            "reine Listenlogik enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test der Listenlogik uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    let s_tr = "function tr(_k, f, p) { if (typeof f === 'string' && p) { let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{' + k + '}').join(String(v)); return t; } return f; }\n";
    fs::write(
        &datei,
        format!(
            "{s_tr}/* ---------- Liste nach Projekt: Logik ----------{logik}\n{}",
            include_str!("../js/liste_projekte.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Struktur der Liste links, Stilreste nach Werkbuch: keine Pillen, kein Gruen ausser im Diff, keine
/// Seitenstreifen am Du-Block und am Ketten-Urteil, Icons aus Templates, Braucht-dich-Zaehler.
#[test]
fn arbeitsbereich_aenderungen_struktur_rueckgaengig_statt_bestaetigung() {
    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");
    let css = ALLE_CSS;
    // Verwerfen fragt nicht mehr; nur der Konflikt-Dialog beim Uebernehmen bleibt.
    assert!(
        !html.contains("dlg-verwerfen"),
        "Verwerfen-Dialog ist entfallen"
    );
    assert!(html.contains("id=\"dlg-uebernehmen\""));
    for id in [
        "id=\"a-git\"",
        "data-f=\"uebernehmen\"",
        "data-f=\"verwerfen\"",
        "data-f=\"zaehler\"",
    ] {
        assert!(html.contains(id), "index.html ohne {id}");
    }
    for muster in [
        "/changes/apply/undo",
        "/changes/discard/undo",
        "hinweisZeigen(",
        "function verwerfenSofort",
        "function uebernehmenSofort",
        "lines_added",
    ] {
        assert!(js.contains(muster), "app.js ohne {muster}");
    }
    // Diff: Plus gruen, Minus blau (Konzept 21.11.), nie Farbe allein (Zeichen im Text).
    assert!(css.contains(".minus-zahl { color: var(--diff_minus); }"));
    assert!(css.contains(".dz-minus .dzeichen { color: var(--diff_minus); }"));
    // Nur Text ueber textContent/Knoten, kein HTML aus Antworten.
    assert!(!js.contains("innerHTML"));
}

#[test]
fn liste_nach_projekt_struktur_und_stilreste() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");
    assert!(!css.contains("999px"), "Pille (border-radius 999px) im CSS");
    assert!(!html.contains(" style="), "style= im HTML");
    for id in [
        "id=\"braucht-knopf\"",
        "id=\"braucht-menue\"",
        "data-liste-ansicht=\"projekte\"",
        "data-liste-ansicht=\"zuletzt\"",
        "<template id=\"t-gruppe\">",
    ] {
        assert!(html.contains(id), "index.html ohne {id}");
    }
    assert!(js.contains("document.title = fensterTitel("));
    assert!(!js.contains("innerHTML"));
    // Gruen nur im Diff: --ok ist neutral, die Diff-Regeln nutzen --diff_plus direkt
    assert!(css.contains("--ok: var(--text_2);"));
    assert!(!css.contains("--ok: var(--diff_plus)"));
    {
        let block = ".k-urteil {";
        let rumpf = css
            .split(block)
            .nth(1)
            .and_then(|t| t.split('}').next())
            .expect(block);
        assert!(!rumpf.contains("border-left"), "Seitenstreifen in {block}");
    }
    // Du-Block: kompakte rechtsbuendige Bubble ohne vollen Rahmen
    let du = css
        .split(".nachricht.auftrag {")
        .nth(1)
        .and_then(|t| t.split('}').next())
        .expect("Du-Block");
    assert!(du.contains("margin-left: auto;") && du.contains("border-radius: 14px;"));
    assert!(!du.contains("border: 1px"), "voller Rahmen am Du-Block");
    assert!(
        !css.contains(".k-urteil.z-ok"),
        "Urteilsstreifen in Zustandsfarbe"
    );
    assert!(
        !css.contains(".lauf.gewaehlt::before"),
        "Randstreifen an der gewaehlten Zeile"
    );
    // Kennzahlkarten im Details-Bereich: Wertezeile statt Karten
    let zahlen = css
        .split(".d-zahlen div {")
        .nth(1)
        .and_then(|t| t.split('}').next())
        .expect("d-zahlen");
    assert!(!zahlen.contains("background") && !zahlen.contains("border-radius"));
    // Markdown-Listen: Marker sichtbar
    assert!(css.contains("list-style: disc outside;"));
    assert!(css.contains(".md-liste > li {\n  display: list-item;"));
}

/// Fuehrt den Originalcode der Tastenregel (app.js, „Sendetaste: Logik“ bis „Sendetaste: Ende“) in
/// Node aus: Enter sendet, Umschalt+Enter bricht um, Strg+Enter reiht waehrend eines Laufs ein (sonst
/// sendet es), alte Belegung, IME-Komposition sendet nie.
#[test]
fn sendetaste_regel_enter_umschalt_strg_und_komposition() {
    let js = include_str!("../../src/web/app.js");
    let logik = js
        .split("/* ---------- Sendetaste: Logik ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Sendetaste: Ende ---------- */")
                .next()
        })
        .expect("Logik der Sendetaste");
    for verboten in ["document", "window", "localStorage", "$("] {
        assert!(
            !logik.contains(verboten),
            "reine Tastenregel enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test der Sendetaste uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!(
            "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n/* ---------- Sendetaste: Logik ----------{logik}\n{}",
            include_str!("../js/sendetaste.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Zentrale Geldformatierung (app.js, „Waehrung: Logik“ bis „Waehrung: Ende“) in Node: zwei
/// Nachkommastellen, EUR/USD, Kreuzkurs, fehlender Kurs, Titel mit Original und Kursdatum.
#[test]
fn waehrung_formatierung_zwei_nachkommastellen_und_umrechnung() {
    let js = include_str!("../../src/web/app.js");
    let logik = js
        .split("/* ---------- Waehrung: Logik ----------")
        .nth(1)
        .and_then(|t| t.split("/* ---------- Waehrung: Ende ---------- */").next())
        .expect("Logik der Waehrung");
    for verboten in ["document", "window", "localStorage", "$("] {
        assert!(
            !logik.contains(verboten),
            "reine Waehrungslogik enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test der Waehrung uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    let s_tr = "function tr(_k, f, p) { if (typeof f === 'string' && p) { let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{' + k + '}').join(String(v)); return t; } return f; }\nfunction _nf(_k, opts) { return new Intl.NumberFormat('de-DE', opts); }\n";
    fs::write(
        &datei,
        format!(
            "{s_tr}/* ---------- Waehrung: Logik ----------{logik}\n{}",
            include_str!("../js/waehrung.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Fake-EZB: liefert `antworten` der Reihe nach (Status, Koerper) und zaehlt die Abrufe; danach 500.
fn fake_ezb(
    antworten: Vec<(u16, String)>,
) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!(
        "http://{}/eurofxref-daily.xml",
        listener.local_addr().expect("addr")
    );
    let zaehler = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let z = zaehler.clone();
    thread::spawn(move || {
        for (i, strom) in listener.incoming().enumerate() {
            let Ok(mut strom) = strom else { break };
            let mut puffer = [0_u8; 2048];
            let _ = strom.read(&mut puffer);
            z.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (status, text) = antworten.get(i).cloned().unwrap_or((500, String::new()));
            let _ = write!(
                strom,
                "HTTP/1.1 {status} X\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    (url, zaehler)
}

/// Anzeigewaehrung: Standard EUR, Kurs vom Server (EZB-Fake) mit Cache im Datenordner, Einstellung
/// nur mit X-Kalnor/Origin und strengem Formular, Audit, fremde Felder bleiben, kein Netz -> Cache.
#[test]
fn anzeigewaehrung_einstellung_kurs_cache_und_route() {
    let xml = include_str!("../fixtures/eurofxref-daily.xml").to_owned();
    let (url, zaehler) = fake_ezb(vec![(200, xml)]);
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let web_konfig = home.join(".config/kalnor/web.v1.json");
    fs::create_dir_all(web_konfig.parent().expect("Ordner")).expect("Konfigordner");
    fs::write(&web_konfig, r#"{"general_dir": "~/Gespraeche"}"#).expect("web.v1.json");
    let mut server = server_starten(&daten, &home, &[("KALNOR_EZB_URL", url.as_str())]);
    let cookie = anmelden(&server);
    let a = json_antwort(get_cookie(&server, &cookie, "/api/settings/currency"));
    assert_eq!(a["currency"], "EUR", "Standard EUR");
    assert_eq!(a["date"], "2026-11-21");
    assert_eq!(a["source"], "EZB");
    assert!((a["rate_usd_eur"].as_f64().expect("Kurs") - 1.0 / 1.1632).abs() < 1e-9);
    assert_eq!(a["rates"]["CNY"], 8.2744);
    assert_eq!(a["options"], serde_json::json!(["EUR", "USD"]));
    assert!(
        daten.join("waehrung-ezb.v1.json").is_file(),
        "Cache im Datenordner"
    );
    // Zweiter Aufruf: aus dem Cache, kein weiterer Abruf.
    let _ = json_antwort(get_cookie(&server, &cookie, "/api/settings/currency"));
    assert_eq!(zaehler.load(std::sync::atomic::Ordering::SeqCst), 1);
    // Schreiben: Origin Pflicht, strenges Formular, nur EUR/USD.
    let ohne_origin = post_json_ohne_origin(&server, &cookie, "/api/settings/currency");
    assert_eq!(ohne_origin.status().as_u16(), 403);
    for falsch in [
        serde_json::json!({"currency": "EUR", "x": 1}),
        serde_json::json!({"currency": "GBP"}),
        serde_json::json!({}),
    ] {
        let r = post_json(&server, &cookie, "/api/settings/currency", falsch);
        assert_eq!(r.status().as_u16(), 400);
    }
    let usd = post_json(
        &server,
        &cookie,
        "/api/settings/currency",
        serde_json::json!({"currency": "USD"}),
    );
    assert_eq!(usd.status().as_u16(), 200);
    assert_eq!(json_antwort(usd)["currency"], "USD");
    let gespeichert: Value =
        serde_json::from_str(&fs::read_to_string(&web_konfig).expect("lesen")).expect("JSON");
    assert_eq!(gespeichert["general_dir"], "~/Gespraeche");
    assert_eq!(gespeichert["anzeige_waehrung"], "USD");
    let audit = warte_auf_audit(&daten, "display_currency_set");
    assert!(audit.contains("\"currency\":\"USD\""), "{audit}");
    server.stoppen();
    // Neustart ohne erreichbare Quelle: der Cache bleibt, die Einstellung auch.
    let mut zweiter = server_starten(
        &daten,
        &home,
        &[("KALNOR_EZB_URL", "http://127.0.0.1:9/x.xml")],
    );
    let cookie = anmelden(&zweiter);
    let b = json_antwort(get_cookie(&zweiter, &cookie, "/api/settings/currency"));
    assert_eq!(b["currency"], "USD");
    assert_eq!(b["date"], "2026-11-21");
    zweiter.stoppen();
    // Ohne Cache und ohne Netz: kein Kurs, Standard bleibt gueltig.
    fs::remove_file(daten.join("waehrung-ezb.v1.json")).expect("Cache weg");
    let mut dritter = server_starten(
        &daten,
        &home,
        &[("KALNOR_EZB_URL", "http://127.0.0.1:9/x.xml")],
    );
    let cookie = anmelden(&dritter);
    let c = json_antwort(get_cookie(&dritter, &cookie, "/api/settings/currency"));
    assert!(c["rate_usd_eur"].is_null() && c["date"].is_null());
    dritter.stoppen();
}

/// Browser-Chip, reine Logik (app.js, „Browser-Chip: Logik“ bis „Browser-Chip: Ende“) in Node: der
/// Chip setzt dieselbe MCP-Auswahl wie der Dialog (eigener Browser = playwrightIsolated, mit
/// Anmeldungen = playwright), die Bestaetigung kommt nur bei „mit Anmeldungen“, die Trifecta-Regel
/// sperrt, Kein Zugriff, Backend ohne MCP, fehlender Katalog und fehlender Server sperren mit Grund,
/// Browser-Schritte werden lesbar („Oeffnet example.com“).
#[test]
fn browser_chip_logik_waehlt_mcp_bestaetigt_und_sperrt_mit_grund() {
    let js = include_str!("../../src/web/app.js");
    let logik = js
        .split("/* ---------- Browser-Chip: Logik ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Browser-Chip: Ende ---------- */")
                .next()
        })
        .expect("Logik des Browser-Chips");
    for verboten in ["document", "window", "localStorage", "$(", "el("] {
        assert!(
            !logik.contains(verboten),
            "reine Browser-Logik enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test des Browser-Chips uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!(
            "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n/* ---------- Browser-Chip: Logik ----------{logik}\n{}",
            include_str!("../js/browser_chip.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Desktop-Chip, reine Logik (app.js, „Desktop-Chip: Logik“) in Node: Auswahl wie im Dialog (Server
/// `desktop` mit mcp_write), Optionen je App der Allowlist, nur claude/codex ab Zugriff Schreiben,
/// Sperre mit Grund (aus, leere Liste, Katalog, weitere Server, Trifecta), Bestaetigung je App, Auftragshinweis.
#[test]
fn desktop_chip_logik_waehlt_mcp_bestaetigt_und_sperrt_mit_grund() {
    let js = include_str!("../../src/web/app.js");
    let teil = |von: &str, bis: &str| {
        js.split(von)
            .nth(1)
            .and_then(|t| t.split(bis).next())
            .unwrap_or_else(|| panic!("Abschnitt {von}"))
            .to_owned()
    };
    let browser = teil(
        "/* ---------- Browser-Chip: Logik ----------",
        "/* ---------- Browser-Chip: Ende ---------- */",
    );
    let desktop = teil(
        "/* ---------- Desktop-Chip: Logik ----------",
        "/* ---------- Desktop-Chip: Ende ---------- */",
    );
    for verboten in ["document", "window", "localStorage", "$(", "el("] {
        assert!(
            !desktop.contains(verboten),
            "reine Desktop-Logik enthaelt {verboten}"
        );
    }
    let probe = Command::new("node").arg("--version").output();
    if probe.map(|a| !a.status.success()).unwrap_or(true) {
        eprintln!("node fehlt: ausfuehrbarer Test des Desktop-Chips uebersprungen");
        return;
    }
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    let datei = verzeichnis.path().join("lauf.js");
    fs::write(
        &datei,
        format!(
            "function tr(_k, f, p) {{ if (typeof f === 'string' && p) {{ let t = f; for (const [k, v] of Object.entries(p)) t = t.split('{{' + k + '}}').join(String(v)); return t; }} return f; }}\n/* ---------- Browser-Chip: Logik ----------{browser}\n/* ---------- Desktop-Chip: Logik ----------{desktop}\n{}",
            include_str!("../js/desktop_chip.js")
        ),
    )
    .expect("Skript");
    let aus = Command::new("node").arg(&datei).output().expect("node");
    assert!(
        aus.status.success(),
        "Szenarien schlagen fehl:\n{}{}",
        String::from_utf8_lossy(&aus.stdout),
        String::from_utf8_lossy(&aus.stderr)
    );
}

/// Desktop-Chip, Struktur: Chip, Popover und Bestaetigungszeile im Composer, Body nur ueber
/// werkzeugBody (der Chip schreibt die Haken des Dialogs, keine zweite MCP-Logik), Risiko-Freigabe
/// ueber den vorhandenen Haken, Frage im Wortlaut, keine Browser-Dialoge, CSP unveraendert.
#[test]
fn desktop_chip_hat_chip_bestaetigung_und_keine_zweite_mcp_logik() {
    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");
    let mod_rs = include_str!("../../src/web/mod.rs");
    for id in [
        "id=\"c-desktop\"",
        "id=\"c-desktop-text\"",
        "id=\"c-pop-desktop\"",
        "id=\"c-desktop-frage\"",
        "id=\"c-desktop-frage-text\"",
        "id=\"c-desktop-ja\"",
        "id=\"c-desktop-nein\"",
    ] {
        assert!(html.contains(id), "index.html ohne {id}");
    }
    assert!(html.contains("Yes, just this once"));
    assert!(js.contains("Der Lauf darf \" + name + \" \" + n + (n === 1 ? \" Minute\" : \" Minuten\") + tr(\"app.s_2d2bb11c17\"") || js.contains("const DESKTOP_FRAGE") || js.contains("Allow for this task only?"));
    assert!(js.contains("api(\"/api/settings/desktop\")"));
    assert!(!js.contains("window.confirm(") && !js.contains("confirm(\""));
    // Keine zweite Auswahl: der Chip setzt die Haken des Dialogs und ruft aktualisiereMcp
    let waehle = js
        .split("function desktopWaehle(")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("desktopWaehle");
    assert!(
        waehle.contains("desktopAuswahl(mcpGewaehlt(), wert)")
            && waehle.contains("desktopSchreiben(mcpSchreiben(), wert)")
            && waehle.contains("aktualisiereMcp();")
            && !waehle.contains("body")
            && !waehle.contains("allow_risk")
            && !waehle.contains("neu-mcp-risiko")
    );
    // Der Body entsteht nur in werkzeugBody; allow_risk nur dort, aus dem Haken des Dialogs
    assert_eq!(js.matches("body.allow_risk").count(), 1);
    assert_eq!(js.matches("body.mcp_write").count(), 1);
    assert_eq!(js.matches("body.mcp = ").count(), 1);
    // Der Haken wird erst mit "Ja, nur dieses Mal" gesetzt, nie beim Waehlen
    let bestaetigt = js
        .split("function desktopBestaetigt(")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("desktopBestaetigt");
    assert!(bestaetigt.contains("neu-mcp-risiko\").checked = true"));
    // Senden: Frage vor dem Senden, Hinweis auf die App-ID im Auftrag
    let senden = js
        .split("async function composerSenden(")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("composerSenden");
    assert!(
        senden.contains("desktopBestaetigungNoetig(desktopEffektiv(), C.desktopOkFuer)")
            && senden.contains("body.prompt = desktopAuftrag(body.prompt, desktopEffektiv())")
    );
    // Lesen, Schreiben (Einstellungen) und die Liste der laufenden Apps; die CSP ist unveraendert
    assert!(mod_rs.contains("get(werkzeuge::desktop_lesen).post(werkzeuge::desktop_setzen)"));
    assert!(mod_rs.contains("get(werkzeuge::desktop_apps_lesen)"));
}

/// Desktop-Reiter, Struktur: Reiter, Liste und Stopp-Knopf im Arbeitsbereich, Schritte nur aus dem Ledger (Text,
/// nie innerHTML, nie Bild), Stopp nur ueber die Route `/api/runs/<id>/desktop/stop`, die Zustimmung je Auftrag
/// (`desktop_session`) entsteht nur in composerSenden aus der bestaetigten App, CSP unveraendert.
#[test]
fn desktop_reiter_hat_liste_stopp_und_zustimmung_je_auftrag() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");
    let mod_rs = include_str!("../../src/web/mod.rs");
    for id in [
        "id=\"tab-desktop\"",
        "id=\"panel-desktop\"",
        "id=\"dt-liste\"",
        "id=\"dt-status\"",
        "id=\"dt-stopp\"",
    ] {
        assert!(html.contains(id), "index.html ohne {id}");
    }
    let panel = html
        .split("<div id=\"panel-desktop\"")
        .nth(1)
        .and_then(|t| t.split("<div id=\"panel-ergebnisse\"").next())
        .expect("Panel Desktop");
    assert!(
        !panel.contains("<img") && !panel.contains("data:") && !panel.contains("<iframe"),
        "Panel zeigt nie Bilder"
    );
    assert!(panel.contains("Stop") && panel.contains("class=\"knopf gefahr-voll\""));
    let render = js
        .split("function renderDesktopReiter()")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("renderDesktopReiter");
    assert!(
        !render.contains("innerHTML")
            && !render.contains("data:")
            && !render.contains("createElement(\"img\")")
    );
    // Stopp: genau diese Route, danach kein eigener Abbruchweg im Frontend
    let stopp = js
        .split("async function desktopStoppen()")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("desktopStoppen");
    assert!(stopp.contains("\"/desktop/stop\"") && stopp.contains("post("));
    assert!(js.contains("$(\"dt-stopp\").addEventListener(\"click\", desktopStoppen);"));
    assert!(
        js.contains("\"/desktop\")")
            && js.contains("api(\"/api/runs/\" + encodeURIComponent(id) + \"/desktop\")")
    );
    // Routen: Stand nur lesend, Stopp nur POST (Leerraum des Formatierers egal)
    let kompakt = mod_rs.split_whitespace().collect::<Vec<_>>().join("");
    assert!(kompakt.contains("\"/api/runs/{id}/desktop\",get(werkzeuge::desktop_stand_lesen)"));
    assert!(kompakt.contains("\"/api/runs/{id}/desktop/stop\",post(werkzeuge::desktop_stoppen)"));
    // Zustimmung je Auftrag: nur in composerSenden, nur ueber die reine Funktion
    assert_eq!(js.matches("body.desktop_session").count(), 1);
    let senden = js
        .split("async function composerSenden(")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("composerSenden");
    assert!(senden.contains("desktopSitzungBody(desktopEffektiv(), N.desktop)"));
    assert!(js.contains("aenderungen|vorschau|ergebnisse|browser|desktop|swarm|terminal|wissen"));
    // CSP unveraendert
    assert!(mod_rs.contains("img-src 'self'") && !mod_rs.contains("img-src 'self' data:"));
    // Werkbuch: neue Regeln ohne Pillen, Seitenstreifen, Farbwerte
    let neu_css = css
        .split(".dt-kopf {")
        .nth(1)
        .and_then(|t| t.split(".cpop {").next())
        .expect("CSS des Desktop-Reiters");
    assert!(
        !neu_css.contains("999px")
            && !neu_css.contains("border-left")
            && !neu_css.contains("border-right")
            && !neu_css.contains('#')
    );
}

/// Desktop-Sitzung ueber den Lauf-Ordner des Brokers: Stand nur lesend (Restzeit), Stopp legt die
/// Stopp-Datei fuer den Server an (0600, kein Ueberschreiben fremder Pfade) und bricht den Lauf ab;
/// ohne Sitzungsdatei gibt es weder Stand noch Stopp.
#[test]
fn desktop_stand_und_stopp_laufen_ueber_den_lauf_ordner() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let basis = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from("/dev/shm"));
    let laufbasis = tempfile::Builder::new()
        .prefix("at")
        .tempdir_in(basis)
        .expect("kurzer Ordner");
    let argumente = home.join("desktop-stopp-argumente.txt");
    let (mut server, _skript) = allgemein_server(
        &daten,
        &home,
        &argumente,
        &[(
            "KALNOR_RUNTIME_DIR",
            laufbasis.path().to_str().expect("Pfad"),
        )],
    );
    let cookie = anmelden(&server);
    let run = "run_00000000000000000000000000000072";
    let url = format!("/api/runs/{run}/desktop");
    // Ohne Lauf-Ordner: inaktiv, Stopp 404.
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, &url))["active"],
        false
    );
    let stopp_url = format!("{url}/stop");
    assert_eq!(
        post_json(&server, &cookie, &stopp_url, serde_json::json!({}))
            .status()
            .as_u16(),
        404
    );
    // Lauf-Ordner mit Sitzungsdatei (so legt ihn der Broker an).
    let ordner = laufbasis.path().join(run);
    fs::create_dir_all(&ordner).expect("Lauf-Ordner");
    let ende = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("Zeit")
        .as_secs()
        + 300;
    fs::write(
        ordner.join("desktop-sitzung.json"),
        serde_json::json!({"app": "org.kde.kcalc", "minuten": 5, "ende_epoch_s": ende}).to_string(),
    )
    .expect("Sitzungsdatei");
    let stand = json_antwort(get_cookie(&server, &cookie, &url));
    assert_eq!(stand["active"], true);
    assert_eq!(stand["app"], "org.kde.kcalc");
    assert_eq!(stand["stopped"], false);
    let rest = stand["remaining_s"].as_u64().expect("Restzeit");
    assert!((200..=300).contains(&rest), "{rest}");
    // Abgelaufen: nicht mehr aktiv.
    fs::write(
        ordner.join("desktop-sitzung.json"),
        serde_json::json!({"app": "org.kde.kcalc", "minuten": 5, "ende_epoch_s": 1}).to_string(),
    )
    .expect("Sitzungsdatei");
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, &url))["active"],
        false
    );
    // Stopp: legt die Datei an; der Abbruch des (hier nicht vorhandenen) Laufs ist kein Hindernis.
    let antwort = post_json(&server, &cookie, &stopp_url, serde_json::json!({}));
    assert_eq!(antwort.status().as_u16(), 200);
    let datei = ordner.join("desktop-stopp");
    assert!(datei.is_file());
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(
            &fs::metadata(&datei).expect("Metadaten").permissions()
        ) & 0o777,
        0o600
    );
    let stand = json_antwort(get_cookie(&server, &cookie, &url));
    assert_eq!(stand["stopped"], true);
    assert_eq!(stand["active"], false);
    // Ein Symlink statt der Stopp-Datei wird nie verfolgt.
    fs::remove_file(&datei).expect("entfernen");
    let ziel = laufbasis.path().join("fremd.txt");
    fs::write(&ziel, "unberuehrt").expect("Ziel");
    std::os::unix::fs::symlink(&ziel, &datei).expect("Symlink");
    let antwort = post_json(&server, &cookie, &stopp_url, serde_json::json!({}));
    assert_eq!(antwort.status().as_u16(), 500);
    assert_eq!(fs::read_to_string(&ziel).expect("lesen"), "unberuehrt");
    server.stoppen();
}

/// Browser-Chip, Struktur: Chip mit Popover und Bestaetigungszeile im Composer, Reiter „Browser“ im
/// Arbeitsbereich mit Bildern nur ueber die Route /api/runs/<id>/bilder/<n> und ohne data:-URLs (CSP bleibt unveraendert), keine zweite
/// MCP-Logik (der Body entsteht nur in werkzeugBody), Werkbuch-Regeln im neuen CSS.
#[test]
fn browser_chip_hat_chip_bestaetigung_reiter_und_keine_zweite_mcp_logik() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");
    let mod_rs = include_str!("../../src/web/mod.rs");

    for id in [
        "id=\"c-browser\"",
        "id=\"c-browser-text\"",
        "id=\"c-pop-browser\"",
        "id=\"c-browser-frage\"",
        "id=\"c-browser-ja\"",
        "id=\"c-browser-nein\"",
        "id=\"tab-browser\"",
        "id=\"panel-browser\"",
        "id=\"b-liste\"",
    ] {
        assert!(html.contains(id), "index.html ohne {id}");
    }
    // Bestaetigung ist eine Zeile im Composer, kein Browser-Dialog
    let ohne_kommentare = js;
    for verboten in ["window.confirm(", "confirm(\"", "alert(\""] {
        assert!(
            !ohne_kommentare.contains(verboten),
            "Browser-Dialog {verboten}"
        );
    }
    assert!(js.contains("const BROWSER_FRAGE = tr(") && js.contains("This run can use your logged-in browser accounts and send data. Allow for this task only?"));
    // Panel: nur Liste, nie Bild oder data:-URL
    let panel = html
        .split("<div id=\"panel-browser\"")
        .nth(1)
        .and_then(|t| t.split("<div id=\"panel-ergebnisse\"").next())
        .expect("Panel Browser");
    assert!(!panel.contains("<img") && !panel.contains("data:") && !panel.contains("<iframe"));
    let render = js
        .split("function renderBrowserReiter()")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("renderBrowserReiter");
    assert!(
        !render.contains("data:")
            && !render.contains("createElement(\"img\")")
            && !render.contains("innerHTML")
            && !render.contains("style")
    );
    // Bilder: Adresse nur aus Lauf-ID und Nummer, <img src> per DOM (img-src 'self' reicht)
    let adresse = js
        .split("function bildAdresse(")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("bildAdresse");
    assert!(
        adresse.contains("\"/api/runs/\" + runId + \"/bilder/\" + n")
            && adresse.contains("run_[0-9a-f]{32}")
            && !adresse.contains("data:")
    );
    let knoten = js
        .split("function bildKnoten(")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("bildKnoten");
    assert!(
        knoten.contains("el(\"img\", klasse)")
            && knoten.contains("bild.src = adresse;")
            && !knoten.contains("data:")
            && !knoten.contains("innerHTML")
    );
    assert!(render.contains("bildAdresse(s.run, n)") && render.contains("b-letztes"));
    assert!(!html.contains("Bildschirmfotos des Browsers zeigt Kalnor noch nicht"));
    // Keine zweite Auswahl: der Chip schreibt die Haken des Dialogs, den Body baut nur werkzeugBody
    let waehle = js
        .split("function browserWaehle(")
        .nth(1)
        .and_then(|t| t.split("\n}\n").next())
        .expect("browserWaehle");
    assert!(
        waehle.contains("browserAuswahl(mcpGewaehlt(), wert)")
            && waehle.contains("browserSchreiben(mcpSchreiben(), wert)")
            && waehle.contains("aktualisiereMcp();")
    );
    assert!(!waehle.contains("body"));
    assert_eq!(
        js.matches("body.mcp =").count(),
        1,
        "MCP-Body nur in werkzeugBody"
    );
    assert!(js.contains("function werkzeugBody(body) {"));
    // Sperren und Vorgabe
    assert!(js.contains("access: N.access"));
    assert!(js.contains("browserBestaetigungNoetig(browserEffektiv(), C.browserOk)"));
    assert!(js.contains("/* \"mit deinen Anmeldungen\" gilt nur für diesen Auftrag */"));
    // Verlauf: lesbare Zeile statt Werkzeugname, Reiter in der Adresse
    assert!(js.contains("browser ? browser.text"));
    assert!(js.contains("aenderungen|vorschau|ergebnisse|browser"));
    // CSP unveraendert: img-src nur 'self', kein data:
    assert!(
        mod_rs.contains("img-src 'self'") && !mod_rs.contains("img-src 'self' data:"),
        "CSP img-src veraendert"
    );
    // Werkbuch: keine Pillen, keine Seitenstreifen, keine Farbwerte im neuen CSS
    let neu_css = css
        .split(".b-liste {")
        .nth(1)
        .and_then(|t| t.split(".auftrag-anhaenge {").next())
        .expect("CSS des Browser-Reiters");
    assert!(
        !neu_css.contains("999px")
            && !neu_css.contains("border-left")
            && !neu_css.contains("border-right")
    );
    assert!(!neu_css.contains('#') && !neu_css.contains("style="));
}

/// Browser ueber die Arbeitsflaeche: der Body des Chips (`mcp` und `mcp_write` mit `playwrightIsolated`, Zugriff
/// write) wird geprueft und als `--mcp`/`--mcp-write` an `kalnor run` gereicht; Lesen hat keine schreibenden
/// Werkzeuge (400); „Kein Zugriff“ heisst keine Werkzeuge (400, deshalb sperrt der Chip
/// dort), der Server `playwright` (privat, fremd, sendend) scheitert an der Trifecta-Regel auch mit
/// `allow_risk`.
#[test]
fn browser_ueber_den_web_body_folgt_den_regeln_des_kerns() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let schreibe = |pfad: PathBuf, text: String| {
        fs::create_dir_all(pfad.parent().expect("Elternordner")).expect("Ordner");
        fs::write(pfad, text).expect("Datei");
    };
    schreibe(
        home.join("wissen/ai/environment.json"),
        serde_json::json!({
            "repo_basis": home.join("repos"),
            "mcp": [
                {"name": "playwrightIsolated", "agents": ["native"], "profile": ["desktop"],
                 "transport": "stdio", "command": "false", "hinweis": "Eigener Browser."},
                {"name": "playwright", "agents": ["native"], "profile": ["desktop"],
                 "transport": "stdio", "command": "false", "hinweis": "Profil mit Anmeldungen."}
            ]
        })
        .to_string(),
    );
    schreibe(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({
            "registry": home.join("wissen/ai/environment.json"),
            "profile": "desktop",
            "servers": {
                "playwrightIsolated": {"provides_private": false, "provides_untrusted": true, "can_send": true},
                "playwright": {"provides_private": true, "provides_untrusted": true, "can_send": true}
            }
        })
        .to_string(),
    );
    let argumente = home.join("argumente.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
            ("DEEPSEEK_API_KEY", "x"),
        ],
    );
    let cookie = anmelden(&server);
    let katalog = json_antwort(get_cookie(&server, &cookie, "/api/catalog"));
    let namen: Vec<&str> = katalog["servers"]
        .as_array()
        .expect("servers")
        .iter()
        .map(|s| s["name"].as_str().expect("name"))
        .collect();
    assert_eq!(namen, ["playwright", "playwrightIsolated"]);
    let basis = |backend: &str, extra: Value| {
        let mut wert =
            serde_json::json!({"backend":backend,"cwd":cwd,"prompt":"Oeffne https://example.com"});
        for (k, v) in extra.as_object().expect("Objekt") {
            wert[k] = v.clone();
        }
        wert
    };
    // Body des Chips „eigener Browser“: Server und schreibende Werkzeuge (navigate, click: Freigabe je
    // Schritt) bei Zugriff Schreiben; geprueft, gestartet, als --mcp und --mcp-write weitergereicht.
    let ok = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(
            "deepseek",
            serde_json::json!({"mcp":["playwrightIsolated"],"mcp_write":["playwrightIsolated"],"access":"write"}),
        ),
    );
    assert_eq!(ok.status().as_u16(), 202, "{}", koerper(ok));
    let text = fs::read_to_string(&argumente).expect("Argumente");
    let zeilen: Vec<&str> = text.lines().collect();
    for flag in ["--mcp", "--mcp-write"] {
        assert!(
            zeilen
                .windows(2)
                .any(|p| p[0] == flag && p[1] == "playwrightIsolated"),
            "{flag} playwrightIsolated fehlt: {zeilen:?}"
        );
    }
    assert!(zeilen.contains(&"--approval-external") && !zeilen.contains(&"--mcp-allow-risk"));
    // Bei Zugriff Lesen gibt es keine schreibenden Werkzeuge: der Chip sperrt dort mit Grund.
    let lesen = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(
            "deepseek",
            serde_json::json!({"mcp":["playwrightIsolated"],"mcp_write":["playwrightIsolated"],"access":"read"}),
        ),
    );
    assert_eq!(lesen.status().as_u16(), 400);
    assert!(koerper(lesen).contains("write or exec"));
    // Kein Zugriff heisst keine Werkzeuge: auch kein Browser (der Chip sperrt dort mit Grund).
    let keiner = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(
            "deepseek",
            serde_json::json!({"mcp":["playwrightIsolated"],"access":"none"}),
        ),
    );
    assert_eq!(keiner.status().as_u16(), 400);
    assert!(koerper(keiner).contains("none means no tools"));
    // Mit deinen Anmeldungen: der Kern lehnt ab (Trifecta), auch mit allow_risk; claude und die Klasse external.
    for formular in [
        basis("claude", serde_json::json!({"mcp":["playwright"]})),
        basis(
            "claude",
            serde_json::json!({"mcp":["playwright"],"allow_risk":true}),
        ),
    ] {
        let mut antwort = post_json(&server, &cookie, "/api/runs", formular.clone());
        assert_eq!(antwort.status().as_u16(), 400, "{formular}");
        let text = antwort.body_mut().read_to_string().unwrap_or_default();
        assert!(text.contains("Trifecta"), "{formular}: {text}");
    }
    let fremd = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis("deepseek", serde_json::json!({"mcp":["playwright"]})),
    );
    assert_eq!(fremd.status().as_u16(), 400);
    assert!(koerper(fremd).contains("external"));
    server.stoppen();
}

/// P1c-Startansicht: Arbeitsstand ohne Kennzahlkarten, Composer unten mit Chips (Ordner, Backend und
/// Modell, Denktiefe, Zugriff, Weitere Optionen, Senden), Popover per Listbox, der Dialog bleibt fuer
/// Ketten erreichbar; Folgeauftrag und Dialog nutzen dieselbe Tastenregel; die Einstellung fuer die
/// alte Belegung steht in den Einstellungen; keine Pillen und keine Seitenstreifen im neuen CSS.
#[test]
fn startansicht_hat_composer_mit_chips_und_gemeinsamer_tastenregel() {
    let html = include_str!("../../src/web/index.html");
    let css = ALLE_CSS;
    let js = include_str!("../../src/web/app.js");

    let start = html
        .split("<section id=\"ansicht-start\"")
        .nth(1)
        .and_then(|t| t.split("<section id=\"ansicht-detail\"").next())
        .expect("Startansicht");
    for id in [
        "id=\"start-braucht\"",
        "id=\"start-laeuft\"",
        "id=\"start-zuletzt\"",
        "id=\"composer\"",
        "id=\"c-prompt\"",
        "id=\"c-projekt\"",
        "id=\"c-backend\"",
        "id=\"c-effort\"",
        "id=\"c-tier\"",
        "id=\"c-zugriff\"",
        "id=\"c-browser\"",
        "id=\"c-desktop\"",
        "id=\"c-mehr\"",
        "id=\"c-senden\"",
        "id=\"c-fehler\"",
    ] {
        assert!(start.contains(id), "Startansicht ohne {id}");
    }
    for weg in ["kachel", "start-modelle", "Bereit f"] {
        assert!(!start.contains(weg), "Startansicht enthaelt noch {weg}");
    }
    assert_eq!(start.matches("aria-haspopup=\"listbox\"").count(), 9);
    assert!(start.contains("placeholder=\"Ask anything — @ for notes, / for actions\""));
    // Icons aus Templates/Symbolen, nie als Text eingebettet
    assert!(!start.contains("<img"));

    // Dialog „Neuer Lauf“ bleibt (Ketten, Zeitlimit, Werkzeuge), Denktiefe statt Effort
    assert!(html.contains("<dialog id=\"dlg-neu\""));
    assert!(
        html.contains("for=\"neu-reasoning\" data-i18n=\"ui.reasoning_depth\">Reasoning depth<")
    );
    // Einstellung fuer die alte Belegung
    assert!(html.contains("id=\"ein-senden-strg\""));
    assert!(html.contains("Send with Ctrl+Enter (legacy layout)"));
    assert!(js.contains("sendenStrg"));

    // Eine Tastenregel fuer alle drei Felder
    for feld in [
        "$(\"c-prompt\")",
        "$(\"folge-prompt\")",
        "$(\"neu-prompt\")",
    ] {
        assert!(
            js.contains(&format!("sendeTasteVerdrahten({feld}")),
            "Tastenregel fehlt fuer {feld}"
        );
    }
    assert!(
        !js.contains("ereignis.key === \"Enter\" && (ereignis.ctrlKey || ereignis.metaKey)"),
        "alte Strg+Enter-Pruefung im Handler"
    );
    // Gemeinsame Logik statt Duplikat: Composer sendet ueber neuBody und neuFehlerFeld
    for muster in [
        "function neuBody(",
        "function neuFehlerFeld(",
        "function neuAbgeschickt(",
        "neuBody(prompt)",
    ] {
        assert!(js.contains(muster), "app.js ohne {muster}");
    }
    // Zugriff: Ocker und Dreieck nur fuer die hoechste Stufe
    assert!(js.contains("const voll = stufe === \"exec\";"));
    // Esc schliesst nur das Popover
    assert!(js.contains("ereignis.key === \"Escape\" && C.offen === name"));

    // CSS: keine neuen Pillen, keine Seitenstreifen im Composer- und Startblock
    let neu_css = css
        .split("/* Arbeitsstand: ruhige Zeilen mit Haarlinien, keine Karten */")
        .nth(1)
        .and_then(|t| t.split(".kacheln {").next())
        .expect("CSS der Startansicht");
    assert!(!neu_css.contains("999px"), "Pille im neuen CSS");
    assert!(
        !neu_css.contains("border-left"),
        "Seitenstreifen im neuen CSS"
    );
    assert!(
        !neu_css.contains("border-right"),
        "Seitenstreifen im neuen CSS"
    );
    assert!(!neu_css.contains("style="));
    assert!(!neu_css.contains("#"), "Farbwerte gehoeren in die Tokens");
}

/// P1c-Struktur: Titel brechen um und werden nie abgeschnitten. Laedt `tests/js/titelumbruch.html`
/// mit dem echten app.css in Chrome headless und misst langes Kompositum und Pfad ohne Leerzeichen
/// in Liste, Kopf und Bereichskopf. Ohne Chrome wird der Test uebersprungen.
#[test]
fn titel_brechen_um_und_werden_nie_abgeschnitten() {
    let css = ALLE_CSS;
    let regel = css
        .split("/* Titel brechen um und werden nie abgeschnitten")
        .nth(1)
        .and_then(|t| t.split('}').next())
        .expect("Regel Titelumbruch");
    assert!(regel.contains(".d-titel") && regel.contains(".lauf-titel"));
    assert!(regel.contains("min-width: 0;") && regel.contains("overflow-wrap: anywhere;"));
    let d_titel = css
        .split("\n.d-titel {")
        .nth(1)
        .and_then(|t| t.split('}').next())
        .expect(".d-titel");
    assert!(!d_titel.contains("ellipsis") && !d_titel.contains("nowrap"));
    let lauf_titel = css
        .split("\n.lauf-titel {")
        .nth(1)
        .and_then(|t| t.split('}').next())
        .expect(".lauf-titel");
    assert!(
        lauf_titel.contains("line-clamp: 2;"),
        "Liste bequem: zwei Zeilen"
    );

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
        eprintln!("Chrome fehlt: Messung des Titelumbruchs uebersprungen");
        return;
    };
    let verzeichnis = tempfile::tempdir().expect("Tempdir");
    fs::write(verzeichnis.path().join("app.css"), css).expect("app.css");
    let seite = verzeichnis.path().join("seite.html");
    fs::write(&seite, include_str!("../js/titelumbruch.html")).expect("Seite");
    let profil = verzeichnis.path().join("profil");
    let aus = Command::new(chrome)
        .args([
            "--headless=new",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--window-size=1200,900",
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
    assert_eq!(wert["zeilen"]["bequemListe"], 2, "{wert}");
    assert_eq!(wert["zeilen"]["kompaktListe"], 1, "{wert}");
}

#[test]
fn on_attribut_detektor_erkennt_attribute_und_ignoriert_woerter() {
    assert!(hat_on_attribute("<button onclick=\"x()\">"));
    assert!(hat_on_attribute("<img\nonerror=x>"));
    assert!(!hat_on_attribute(
        "<meta name=\"viewport\" content=\"width=device-width\">"
    ));
    assert!(!hat_on_attribute("<p>Version=1</p>"));
}

// ---------- Vorschau ----------

const VORSCHAU_PERMISSIONS_ERWARTET: &str = "camera=(), microphone=(), geolocation=(), usb=(), serial=(), bluetooth=(), hid=(), payment=(), display-capture=(), clipboard-read=()";

fn vorschau_csp_erwartet(hauptport: u16) -> String {
    format!(
        "default-src 'self' data: blob:; script-src 'none'; style-src 'self' 'unsafe-inline'; connect-src 'self'; form-action 'self'; base-uri 'self'; object-src 'none'; webrtc 'block'; frame-ancestors 'self' http://kalnor.localhost:{hauptport}"
    )
}

fn vorschau_port_aus_url(url: &str) -> u16 {
    let rest = url.strip_prefix("http://v-").expect("Vorschau-Praefix");
    let rest = rest
        .split_once(".preview.localhost:")
        .expect("Vorschau-Host")
        .1;
    let port_text = rest.split('/').next().expect("Port");
    port_text.parse().expect("Port")
}

fn vorschau_grund(cwd: &Path) {
    fs::create_dir_all(cwd.join("unter")).expect("unter");
    fs::write(
        cwd.join("index.html"),
        "<!doctype html><title>Vorschau</title><p>Inhalt</p>",
    )
    .expect("index.html");
    fs::write(cwd.join("style.css"), "body{color:black}").expect("style.css");
    fs::write(cwd.join("unter").join("seite.html"), "<h1>Unter</h1>").expect("seite.html");
    fs::write(cwd.join("notiz.txt"), "text").expect("notiz.txt");
    fs::write(cwd.join("seite.php"), "<?php").expect("seite.php");
}

fn vorschau_run_anlegen(daten: &Path, cwd: &Path, run_id: &RunId) {
    let speicher = ledger_direkt(daten);
    speicher.anlegen(run_id).expect("anlegen");
    lauf_in_zustand(&speicher, run_id, "succeeded");
    run_started_anhaengen(
        &speicher,
        run_id,
        "claude",
        Some("sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        None,
        cwd,
    );
    drop(speicher);
}

fn vorschau_starten(server: &Server, cookie: &str, id: &str, datei: &str) -> (u16, String) {
    let antwort = post_json(
        server,
        cookie,
        &format!("/api/runs/{id}/preview"),
        serde_json::json!({"file": datei}),
    );
    assert_eq!(antwort.status().as_u16(), 200, "POST Vorschau");
    let wert = json_antwort(antwort);
    let url = wert["url"].as_str().expect("url").to_owned();
    let port = vorschau_port_aus_url(&url);
    (port, url)
}

fn vorschau_host_aus_url(url: &str) -> String {
    let rest = url.strip_prefix("http://").expect("http");
    rest.split('/').next().expect("Host").to_owned()
}

fn roh_post(port: u16, host: &str, pfad: &str) -> (u16, HashMap<String, String>, String) {
    let anfrage = format!(
        "POST {pfad} HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    roh_antwort(port, &anfrage)
}

#[test]
fn vorschau_liste_und_start_liefern_url_und_dateien() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000010").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let liste = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/preview", run_id.as_str()),
    ));
    let dateien = liste["files"]
        .as_array()
        .expect("files")
        .iter()
        .map(|wert| wert.as_str().expect("Pfad"))
        .collect::<Vec<_>>();
    assert_eq!(liste["scripts"], false);
    assert_eq!(dateien[0], "index.html");
    assert!(dateien.contains(&"unter/seite.html"));

    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    assert!(port > 0);
    let token = url
        .strip_prefix("http://v-")
        .unwrap()
        .split_once(".preview.localhost:")
        .unwrap()
        .0;
    assert_eq!(token.len(), 32);
    assert!(
        token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
    assert!(url.ends_with("/index.html"));
    server.stoppen();
}

#[test]
fn vorschau_liefert_datei_mit_exakten_headern_und_ohne_cookie() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000011").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let host = vorschau_host_aus_url(&url);

    let (status, kopf, koerper) = roh_get(
        port,
        &host,
        "/index.html",
        &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Mode", "navigate")],
    );
    assert_eq!(status, 200);
    assert!(koerper.contains("Inhalt"));
    assert_eq!(
        kopf.get("content-type").map(String::as_str),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        kopf.get("content-security-policy").map(String::as_str),
        Some(vorschau_csp_erwartet(server.port).as_str())
    );
    assert_eq!(
        kopf.get("x-content-type-options").map(String::as_str),
        Some("nosniff")
    );
    assert_eq!(
        kopf.get("referrer-policy").map(String::as_str),
        Some("no-referrer")
    );
    assert_eq!(
        kopf.get("cache-control").map(String::as_str),
        Some("no-store")
    );
    assert_eq!(
        kopf.get("cross-origin-resource-policy").map(String::as_str),
        Some("same-origin")
    );
    assert_eq!(
        kopf.get("x-dns-prefetch-control").map(String::as_str),
        Some("off")
    );
    assert_eq!(
        kopf.get("permissions-policy").map(String::as_str),
        Some(VORSCHAU_PERMISSIONS_ERWARTET)
    );
    assert!(!kopf.contains_key("set-cookie"), "kein Cookie");
    assert!(
        !kopf.contains_key("access-control-allow-origin"),
        "kein CORS-Origin"
    );
    assert!(
        !kopf.contains_key("access-control-allow-methods"),
        "kein CORS-Methods"
    );
    server.stoppen();
}

#[test]
fn vorschau_skripte_sind_bewusste_wahl_je_unterhaltung() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000019").unwrap();
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let route = format!("/api/runs/{}/preview", run_id.as_str());
    let antwort = json_antwort(post_json(
        &server,
        &cookie,
        &route,
        serde_json::json!({"file": "index.html", "scripts": true}),
    ));
    assert_eq!(antwort["scripts"], true);
    let url = antwort["url"].as_str().unwrap();
    let (status, header, _) = roh_get(
        vorschau_port_aus_url(url),
        &vorschau_host_aus_url(url),
        "/index.html",
        &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Mode", "navigate")],
    );
    assert_eq!(status, 200);
    let csp = header.get("content-security-policy").unwrap();
    assert!(!csp.contains("script-src 'none'"));
    assert!(csp.contains("webrtc 'block'"));
    assert_eq!(
        json_antwort(get_cookie(&server, &cookie, &route))["scripts"],
        true
    );
    let antwort = json_antwort(post_json(
        &server,
        &cookie,
        &route,
        serde_json::json!({"file": "index.html", "scripts": false}),
    ));
    assert_eq!(antwort["scripts"], false);
    server.stoppen();
}

#[test]
fn vorschau_skripte_nach_klasse_des_ersten_laufs() {
    for backend in ["local", "deepseek", "claude"] {
        let (_verzeichnis, daten, cwd, home) = neues_umfeld();
        vorschau_grund(&cwd);
        let id = RunId::parse("run_00000000000000000000000000000019").unwrap();
        let speicher = ledger_direkt(&daten);
        speicher.anlegen(&id).unwrap();
        lauf_in_zustand(&speicher, &id, "succeeded");
        run_started_anhaengen(&speicher, &id, backend, None, None, &cwd);
        drop(speicher);
        let mut server = server_starten(&daten, &home, &[]);
        let cookie = anmelden(&server);
        let route = format!("/api/runs/{}/preview", id.as_str());
        let liste = json_antwort(get_cookie(&server, &cookie, &route));
        assert_eq!(liste["scripts_blocked"].is_string(), backend == "local");
        let antwort = post_json(
            &server,
            &cookie,
            &route,
            serde_json::json!({"file": "index.html", "scripts": true}),
        );
        if backend == "local" {
            assert_eq!(antwort.status(), 409);
            assert_eq!(json_antwort(antwort)["reason"], "scripts_blocked");
            let (port, url) = vorschau_starten(&server, &cookie, id.as_str(), "index.html");
            let (status, header, _) = roh_get(
                port,
                &vorschau_host_aus_url(&url),
                "/index.html",
                &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Mode", "navigate")],
            );
            assert_eq!(status, 200);
            assert!(header["content-security-policy"].contains("script-src 'none'"));
            assert!(warte_auf_audit(&daten, "scripts_blocked").contains("scripts_blocked"));
        } else {
            assert_eq!(json_antwort(antwort)["scripts"], true);
            assert!(liste["scripts_blocked"].is_null());
        }
        server.stoppen();
    }
}

#[test]
fn vorschau_host_und_token_pruefung() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000012").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (port, _url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");

    let (status, _, _) = roh_get(port, "boese.example", "/index.html", &[]);
    assert_eq!(status, 421);

    let host = format!("v-00000000000000000000000000000000.preview.localhost:{port}");
    let (status, _, _) = roh_get(port, &host, "/index.html", &[]);
    assert_eq!(status, 404);
    server.stoppen();
}

#[test]
fn vorschau_liest_den_kandidatenstand_der_arbeitskopie() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("index.html"), "<p>echt</p>").expect("echte index.html");
    fs::write(cwd.join("style.css"), "body{color:black}").expect("style.css");
    let run_id = RunId::parse("run_00000000000000000000000000000019").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("index.html"), "<p>kandidat</p>").expect("Kandidat");

    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let liste = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{}/preview", run_id.as_str()),
    ));
    assert!(
        liste["files"]
            .as_array()
            .is_some_and(|dateien| dateien.contains(&serde_json::json!("index.html")))
    );
    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let host = vorschau_host_aus_url(&url);
    let (status, _, koerper) = roh_get(
        port,
        &host,
        "/index.html",
        &[("Sec-Fetch-Mode", "navigate"), ("Sec-Fetch-Dest", "iframe")],
    );
    assert_eq!(status, 200);
    assert_eq!(koerper, "<p>kandidat</p>");
    server.stoppen();
}

#[test]
fn vorschau_html_nur_im_rahmen() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000013").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let host = vorschau_host_aus_url(&url);

    let (status, _, _) = roh_get(port, &host, "/index.html", &[]);
    assert_eq!(status, 403, "ohne Sec-Fetch-Dest");
    let (status, _, _) = roh_get(port, &host, "/index.html", &[("Sec-Fetch-Dest", "iframe")]);
    assert_eq!(status, 403, "ohne Sec-Fetch-Mode");
    for endung in ["htm", "svg", "xml"] {
        fs::write(cwd.join(format!("dokument.{endung}")), "<svg/>").unwrap();
        let (status, _, _) = roh_get(port, &host, &format!("/dokument.{endung}"), &[]);
        assert_eq!(status, 403, "{endung} braucht einen Rahmen");
        let (status, _, _) = roh_get(
            port,
            &host,
            &format!("/dokument.{endung}"),
            &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Mode", "navigate")],
        );
        assert_eq!(status, 200);
    }
    let (status, _, _) = roh_get(port, &host, "/style.css", &[]);
    assert_eq!(status, 200, "CSS braucht keinen Rahmen");
    server.stoppen();
}

#[test]
fn vorschau_pfade_endungen_und_symlink() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    fs::write(cwd.join(".versteckt.html"), "x").expect("versteckt");
    let _ = std::os::unix::fs::symlink("/etc/hostname", cwd.join("aussen.html"));
    let run_id = RunId::parse("run_00000000000000000000000000000014").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let host = vorschau_host_aus_url(&url);

    for pfad in ["/../etc/passwd", "/%2e%2e/etc/passwd", "/.versteckt.html"] {
        let (status, _, _) = roh_get(
            port,
            &host,
            pfad,
            &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Mode", "navigate")],
        );
        assert_ne!(status, 200, "Pfad {pfad}");
    }
    let (status, _, _) = roh_get(port, &host, "/seite.php", &[]);
    assert_eq!(status, 403, "nicht erlaubte Endung");
    let (status, _, _) = roh_get(
        port,
        &host,
        "/aussen.html",
        &[("Sec-Fetch-Dest", "iframe"), ("Sec-Fetch-Mode", "navigate")],
    );
    assert_ne!(status, 200, "Symlink nach aussen");
    let (status, _, _) = roh_get(port, &host, "/style.css", &[]);
    assert_eq!(status, 200);
    server.stoppen();
}

#[test]
fn vorschau_lehnt_zu_grosse_datei_ab() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let gross = cwd.join("gross.mp4");
    let datei = fs::File::create(&gross).expect("anlegen");
    datei.set_len(33 * 1024 * 1024).expect("set_len");
    drop(datei);
    let run_id = RunId::parse("run_00000000000000000000000000000015").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let host = vorschau_host_aus_url(&url);

    let (status, _, _) = roh_get(port, &host, "/gross.mp4", &[]);
    assert_eq!(status, 413);
    server.stoppen();
}

#[test]
fn vorschau_port_lehnt_post_ab() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000016").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let host = vorschau_host_aus_url(&url);

    let (status, _, _) = roh_post(port, &host, "/index.html");
    assert!(status >= 400, "POST auf dem Vorschau-Port");
    server.stoppen();
}

#[test]
fn vorschau_und_haupt_port_getrennt() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000017").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (port, url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let host = vorschau_host_aus_url(&url);

    let (status, _, _) = roh_get(port, &host, "/api/runs", &[]);
    assert_eq!(status, 404, "keine API auf dem Vorschau-Port");

    let antwort = get_cookie(&server, &cookie, "/index.html");
    assert_eq!(
        antwort.status().as_u16(),
        404,
        "keine Vorschau auf dem Haupt-Port"
    );
    server.stoppen();
}

#[test]
fn vorschau_haupt_csp_exakt_und_corp() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    vorschau_grund(&cwd);
    let run_id = RunId::parse("run_00000000000000000000000000000018").expect("RunId");
    vorschau_run_anlegen(&daten, &cwd, &run_id);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let (vorschau_port, _url) = vorschau_starten(&server, &cookie, run_id.as_str(), "index.html");
    let csp = csp_haupt_erwartet(vorschau_port);

    let faelle: Vec<(u16, HttpResponse)> = vec![
        (200, get_cookie(&server, &cookie, "/")),
        (401, get(&server, "/")),
        (404, get_cookie(&server, &cookie, "/api/gibt-es-nicht")),
    ];
    for (erwartet, antwort) in faelle {
        assert_eq!(antwort.status().as_u16(), erwartet);
        let kopf = antwort.headers();
        assert_eq!(
            kopf.get("content-security-policy")
                .and_then(|wert| wert.to_str().ok()),
            Some(csp.as_str()),
            "CSP exakt bei {erwartet}"
        );
        assert_eq!(
            kopf.get("cross-origin-resource-policy")
                .and_then(|wert| wert.to_str().ok()),
            Some("same-origin"),
            "CORP bei {erwartet}"
        );
    }

    let roh = "GET / HTTP/1.1\r\nHost: boese.example\r\nConnection: close\r\n\r\n";
    let (status, kopf) = roh_anfrage(server.port, roh);
    assert_eq!(status, 421);
    assert_eq!(
        kopf.get("content-security-policy").map(String::as_str),
        Some(csp.as_str())
    );
    assert_eq!(
        kopf.get("cross-origin-resource-policy").map(String::as_str),
        Some("same-origin")
    );
    server.stoppen();
}

#[test]
fn vorschau_struktur_ein_iframe_und_elementnavigation() {
    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");

    let anzahl = html.matches("<iframe").count();
    assert_eq!(anzahl, 1, "genau ein iframe");
    if anzahl > 0 {
        let anfang = html.find("<iframe").expect("iframe");
        let ende = html[anfang..]
            .find('>')
            .map(|relativ| anfang + relativ)
            .expect("iframe-Ende");
        let tag = &html[anfang..=ende];
        assert!(
            tag.contains("sandbox=\"allow-scripts allow-same-origin allow-forms allow-modals\""),
            "iframe sandbox: {tag}"
        );
        assert!(
            tag.contains("referrerpolicy=\"no-referrer\""),
            "iframe referrerpolicy: {tag}"
        );
        assert!(!tag.contains("src="), "iframe ohne src: {tag}");
        assert!(!tag.contains("srcdoc"), "iframe ohne srcdoc: {tag}");
    }
    let alt =
        js.matches("window.open(").count() == 1 && js.matches("location.replace(").count() == 0;
    let neu = !js.contains("window.open") && js.matches("location.replace(").count() == 1;
    assert!(
        alt || neu,
        "genau eine Vorschau-Navigation (Uebergang oder Zielzustand)"
    );
    assert!(
        !js.contains("addEventListener(\"message\""),
        "app.js darf keine Nachrichten aus dem Vorschau-Rahmen annehmen"
    );
    assert!(
        !js.contains("onmessage"),
        "app.js darf keinen onmessage-Handler setzen"
    );
}

fn registry_fuer_web(home: &Path) {
    let schreibe = |pfad: PathBuf, text: String| {
        fs::create_dir_all(pfad.parent().expect("Elternordner")).expect("Ordner");
        fs::write(pfad, text).expect("Datei");
    };
    schreibe(
        home.join("wissen/ai/environment.json"),
        serde_json::json!({
            "repo_basis": home.join("repos"),
            "mcp": [
                {"name": "harmlos", "agents": ["native"], "profile": ["desktop"],
                 "transport": "stdio", "command": "false",
                 "hinweis": format!("Lokaler Server. {}", "Sehr lange Beschreibung. ".repeat(30))},
                {"name": "privat", "agents": ["native"], "profile": ["desktop"],
                 "transport": "stdio", "command": "false"},
                {"name": "ohne", "agents": ["native"], "profile": ["desktop"],
                 "transport": "stdio", "command": "false"},
                {"name": "nur-claude", "agents": ["claude"], "profile": ["desktop"],
                 "transport": "stdio", "command": "false"}
            ]
        })
        .to_string(),
    );
    schreibe(
        home.join("skills/beispiel/SKILL.md"),
        "---\nname: beispiel\ndescription: Ein Beispiel-Skill.\n---\nInhalt\n".to_owned(),
    );
    schreibe(
        home.join(".config/kalnor/catalog.v1.json"),
        serde_json::json!({
            "registry": home.join("wissen/ai/environment.json"),
            "skills": [home.join("skills")],
            "profile": "desktop",
            "servers": {
                "harmlos": {"provides_private": false, "provides_untrusted": false, "can_send": false},
                "privat": {"provides_private": true, "provides_untrusted": false, "can_send": false}
            }
        })
        .to_string(),
    );
}

#[test]
fn katalog_route_liefert_server_mit_einstufung_und_skills() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    registry_fuer_web(&home);
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let antwort = get_cookie(&server, &cookie, "/api/catalog");
    assert_eq!(antwort.status().as_u16(), 200);
    let wert = json_antwort(antwort);
    let liste = wert["servers"].as_array().expect("servers");
    let namen: Vec<&str> = liste
        .iter()
        .map(|s| s["name"].as_str().expect("name"))
        .collect();
    assert_eq!(
        namen,
        ["harmlos", "ohne", "privat"],
        "nur Eintraege fuer native"
    );
    let harmlos = &liste[0];
    assert_eq!(harmlos["classification"]["provides_private"], false);
    assert!(
        harmlos["note"].as_str().expect("note").chars().count() <= 201,
        "note gekuerzt"
    );
    assert_eq!(liste[1]["classification"], "unknown");
    assert_eq!(liste[2]["classification"]["provides_private"], true);
    assert_eq!(wert["skills"][0]["name"], "beispiel");
    server.stoppen();
}

#[test]
fn start_mit_mcp_wird_geprueft_und_an_kalnor_run_weitergereicht() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    registry_fuer_web(&home);
    let argumente = home.join("argumente.txt");
    let skript = home.join("fake-start.sh");
    skript_schreiben(
        &skript,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_ARGS\"\nprintf 'run: run_00000000000000000000000000000000\\n' >&2\nexit 0\n",
    );
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_START_BIN", skript.to_str().expect("Pfad")),
            ("FAKE_ARGS", argumente.to_str().expect("Pfad")),
            ("DEEPSEEK_API_KEY", "x"),
        ],
    );
    let cookie = anmelden(&server);
    let basis = |extra: Value| {
        let mut wert = serde_json::json!({"backend":"deepseek","cwd":cwd,"prompt":"test"});
        for (k, v) in extra.as_object().expect("Objekt") {
            wert[k] = v.clone();
        }
        wert
    };
    let ok = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(
            serde_json::json!({"mcp":["harmlos"],"mcp_write":["harmlos"],"skills":["beispiel"],"access":"write"}),
        ),
    );
    assert_eq!(ok.status().as_u16(), 202, "{}", koerper(ok));
    let text = fs::read_to_string(&argumente).expect("Argumente");
    let zeilen: Vec<&str> = text.lines().collect();
    for (flag, wert) in [
        ("--mcp", "harmlos"),
        ("--mcp-write", "harmlos"),
        ("--skills", "beispiel"),
    ] {
        assert!(
            zeilen.windows(2).any(|p| p[0] == flag && p[1] == wert),
            "{flag} fehlt: {zeilen:?}"
        );
    }
    assert!(zeilen.contains(&"--approval-external"));
    assert!(!zeilen.contains(&"--mcp-allow-risk"));

    // read ist eine Schreibobergrenze: schreibende Server gehen dort nicht.
    let read_schreiben = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(serde_json::json!({"mcp":["harmlos"],"mcp_write":["harmlos"],"access":"read"})),
    );
    assert_eq!(read_schreiben.status().as_u16(), 400);
    assert!(koerper(read_schreiben).contains("write or exec"));

    // Klasse external bekommt keinen privaten Server; der Grund steht in der Antwort.
    let privat = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(serde_json::json!({"mcp":["privat"]})),
    );
    assert_eq!(privat.status().as_u16(), 400);
    assert!(koerper(privat).contains("external"));
    // Nicht eingestuft: braucht allow_risk, und external lehnt es auch dann ab.
    let ohne = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(serde_json::json!({"mcp":["ohne"]})),
    );
    assert_eq!(ohne.status().as_u16(), 400);
    let ohne = post_json(
        &server,
        &cookie,
        "/api/runs",
        basis(serde_json::json!({"mcp":["ohne"],"allow_risk":true})),
    );
    assert_eq!(ohne.status().as_u16(), 400);
    // Unbekannt, falscher Name, mcp_write ohne mcp, Broker mit Datenordner unter /tmp.
    for formular in [
        basis(serde_json::json!({"mcp":["gibtsnicht"]})),
        basis(serde_json::json!({"mcp":["-x"]})),
        basis(serde_json::json!({"mcp_write":["harmlos"]})),
        // claude mit MCP bekommt den Broker; der Datenordner dieser Tests liegt unter /tmp,
        // wo das Modell schreiben koennte: abgelehnt (gilt auch fuer die Arbeitsflaeche).
        basis(serde_json::json!({"mcp":["harmlos"],"backend":"claude"})),
        basis(serde_json::json!({"mcp":["harmlos"],"backend":"codex"})),
        basis(serde_json::json!({"skills":"gibtsnicht"})),
        basis(serde_json::json!({"skills":["gibtsnicht"]})),
    ] {
        let antwort = post_json(&server, &cookie, "/api/runs", formular.clone());
        assert_eq!(antwort.status().as_u16(), 400, "{formular}");
    }
    // Die Ablehnung fuer claude und codex nennt die Ueberschneidung.
    for backend in ["claude", "codex"] {
        let mut antwort = post_json(
            &server,
            &cookie,
            "/api/runs",
            basis(serde_json::json!({"mcp":["harmlos"],"backend":backend})),
        );
        assert_eq!(antwort.status().as_u16(), 400);
        let text = antwort.body_mut().read_to_string().unwrap_or_default();
        assert!(text.contains("overlaps"), "{backend}: {text}");
    }
    server.stoppen();
}

#[test]
fn freigabe_route_entscheidet_einmal() {
    use kalnor_protocol::FreigabeEntscheidung;
    use kalnor_provider::freigabe;
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    fs::create_dir_all(&daten).expect("Daten");
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let id = RunId::parse("run_11111111111111111111111111111111").expect("RunId");
    let aid = freigabe::neue_id().expect("ID");
    let pfad = format!("/api/runs/{}/approvals/{aid}", id.as_str());
    // Unbekannte Freigabe.
    let r = post_json(
        &server,
        &cookie,
        &pfad,
        serde_json::json!({"decision":"allow"}),
    );
    assert_eq!(r.status().as_u16(), 404);
    freigabe::anfrage_ablegen(&daten, &id, &aid, freigabe::jetzt_ms() + 60_000).expect("Anfrage");
    // Ungueltige Eingaben.
    for (p, k) in [
        (pfad.clone(), serde_json::json!({"decision":"vielleicht"})),
        (pfad.clone(), serde_json::json!({})),
        (
            pfad.clone(),
            serde_json::json!({"decision":"allow","extra":1}),
        ),
        (
            format!("/api/runs/{}/approvals/apr_zzzz", id.as_str()),
            serde_json::json!({"decision":"allow"}),
        ),
        (
            format!("/api/runs/{}/approvals/..%2F..", id.as_str()),
            serde_json::json!({"decision":"allow"}),
        ),
    ] {
        let r = post_json(&server, &cookie, &p, k);
        assert!(matches!(r.status().as_u16(), 400 | 404), "{p}");
    }
    assert!(freigabe::entscheidung_lesen(&daten, &id, &aid).is_none());
    let r = post_json(
        &server,
        &cookie,
        &pfad,
        serde_json::json!({"decision":"deny"}),
    );
    assert_eq!(r.status().as_u16(), 200);
    let wert = json_antwort(r);
    assert_eq!(wert["decision"], "deny");
    assert_eq!(
        freigabe::entscheidung_lesen(&daten, &id, &aid),
        Some((FreigabeEntscheidung::Deny, "web".to_owned()))
    );
    let r = post_json(
        &server,
        &cookie,
        &pfad,
        serde_json::json!({"decision":"allow"}),
    );
    assert_eq!(r.status().as_u16(), 409);
    // Ohne Anmeldung und ohne X-Kalnor greift der Schutz wie bei jeder POST-Route.
    let r = post_json_ohne_origin(&server, &cookie, &pfad);
    assert_eq!(r.status().as_u16(), 403);
    server.stoppen();
}

// ---------- Ergebnisse ----------

pub(super) fn ergebnis_ereignis(speicher: &SqliteLedger, run_id: &RunId, n: u32, payload: Payload) {
    speicher
        .anhaengen(
            run_id,
            &NeuesEreignis {
                schema_version: 0,
                ts: format!("2026-11-08T10:00:{n:02}.000Z"),
                actor_id: "runner".to_owned(),
                payload,
            },
        )
        .expect("Ereignis");
}

pub(super) fn antwort_kopf(antwort: &HttpResponse, name: &str) -> String {
    antwort
        .headers()
        .get(name)
        .map(|wert| wert.to_str().expect("Kopf").to_owned())
        .unwrap_or_default()
}

fn bytes_antwort(mut antwort: HttpResponse) -> Vec<u8> {
    antwort.body_mut().read_to_vec().expect("Koerper")
}

#[test]
fn ergebnis_routen_liste_download_zip_antwort_und_ordner() {
    let (verzeichnis, daten, cwd, home) = neues_umfeld();
    fs::write(cwd.join("rechner.html"), "<script>alert(1)</script>\n").expect("html");
    fs::write(cwd.join("notiz.txt"), "Hallo\n").expect("txt");
    fs::write(cwd.join("bild.png"), [0x89, b'P', b'N', b'G']).expect("png");
    fs::write(cwd.join("daten.bin"), [0xff, 0xfe, 0x00]).expect("bin");
    fs::write(cwd.join("rest.txt"), "kein Ergebnis\n").expect("rest");
    let aussen = verzeichnis.path().join("geheim.txt");
    fs::write(&aussen, "geheim\n").expect("geheim");
    std::os::unix::fs::symlink(&aussen, cwd.join("link.txt")).expect("Symlink");

    let run_id = RunId::parse("run_00000000000000000000000000000030").expect("RunId");
    let ak = arbeitskopie_run_anlegen(&daten, &cwd, &run_id);
    fs::write(ak.oben().join("offen.txt"), "offen\n").expect("offen");
    {
        let speicher = ledger_direkt(&daten);
        let schreiben = |n: u32, pfad: &str| {
            ergebnis_ereignis(
                &speicher,
                &run_id,
                n,
                Payload::ToolCall(WerkzeugAufruf {
                    call_id: format!("c{n}"),
                    name: "write_file".to_owned(),
                    input: serde_json::json!({"path": pfad}),
                }),
            );
        };
        for (n, pfad) in [
            "rechner.html",
            "notiz.txt",
            "bild.png",
            "daten.bin",
            "link.txt",
        ]
        .iter()
        .enumerate()
        {
            schreiben(10 + n as u32, pfad);
        }
        ergebnis_ereignis(
            &speicher,
            &run_id,
            20,
            Payload::ChangesApplied(AenderungenAngewandt {
                session_id: "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
                files_new: 1,
                files_changed: 0,
                files_deleted: 0,
                bytes: 1,
                conflicts_overridden: 0,
                entries: Some(vec![DateiEintrag {
                    path: "rechner.html".to_owned(),
                    kind: "new".to_owned(),
                    size: 26,
                }]),
                partial: None,
            }),
        );
        ergebnis_ereignis(
            &speicher,
            &run_id,
            21,
            Payload::AssistantText(AssistentText {
                text: "Hier `rechner.html`:\n```html\n<p>x</p>\n```\n".to_owned(),
                partial: None,
            }),
        );
    }
    let id = run_id.as_str();

    // fake xdg-open: kein echtes Fenster im Test.
    let bin = verzeichnis.path().join("bin");
    fs::create_dir_all(&bin).expect("bin");
    let marke = verzeichnis.path().join("marke.txt");
    let skript = bin.join("xdg-open");
    fs::write(
        &skript,
        // Erst in eine Nebendatei schreiben, dann umbenennen: die Marke ist nie leer sichtbar.
        format!(
            "#!/bin/sh\nprintf '%s' \"$1\" > '{m}.neu' && mv '{m}.neu' '{m}'\n",
            m = marke.display()
        ),
    )
    .expect("Skript");
    fs::set_permissions(&skript, fs::Permissions::from_mode(0o755)).expect("chmod");
    let pfad_env = format!("{}:/usr/bin:/bin", bin.display());
    let mut server = server_starten(&daten, &home, &[("PATH", &pfad_env), ("DISPLAY", ":0")]);
    let rohe_liste = format!("/api/runs/{id}/results");

    // Ohne Anmeldung: 401 auf jeder Ergebnisroute.
    for pfad in [
        rohe_liste.clone(),
        format!("{rohe_liste}/file?path=notiz.txt"),
        format!("{rohe_liste}/zip"),
        format!("/api/runs/{id}/answer"),
        format!("/api/runs/{id}/answer/blocks/1/0"),
    ] {
        assert_eq!(get(&server, &pfad).status().as_u16(), 401, "{pfad}");
    }
    let cookie = anmelden(&server);

    // Liste.
    let liste = json_antwort(get_cookie(&server, &cookie, &rohe_liste));
    assert_eq!(liste["working_copy"], serde_json::json!(true));
    assert_eq!(liste["open"], serde_json::json!(1));
    let datei = |p: &str| {
        liste["files"]
            .as_array()
            .expect("files")
            .iter()
            .find(|d| d["path"] == p)
            .cloned()
            .unwrap_or_else(|| panic!("{p} fehlt"))
    };
    assert_eq!(datei("offen.txt")["state"], serde_json::json!("open"));
    assert_eq!(datei("rechner.html")["state"], serde_json::json!("applied"));
    assert_eq!(
        datei("notiz.txt")["abs_path"],
        serde_json::json!(cwd.join("notiz.txt").to_string_lossy())
    );
    assert_eq!(datei("link.txt")["downloadable"], serde_json::json!(false));

    // Download: immer attachment und nosniff; Inhalt bleibt unveraendert.
    let r = get_cookie(
        &server,
        &cookie,
        &format!("{rohe_liste}/file?path=rechner.html"),
    );
    assert_eq!(r.status().as_u16(), 200);
    assert!(antwort_kopf(&r, "content-disposition").starts_with("attachment;"));
    assert_eq!(antwort_kopf(&r, "x-content-type-options"), "nosniff");
    assert_eq!(antwort_kopf(&r, "content-type"), "application/octet-stream");
    assert_eq!(bytes_antwort(r), b"<script>alert(1)</script>\n");
    // Offene Datei kommt aus der Arbeitskopie.
    let r = get_cookie(
        &server,
        &cookie,
        &format!("{rohe_liste}/file?path=offen.txt"),
    );
    assert_eq!(bytes_antwort(r), b"offen\n");

    // Inline: HTML wird nie als HTML ausgeliefert, Text als text/plain, Bild als Bild.
    let r = get_cookie(
        &server,
        &cookie,
        &format!("{rohe_liste}/file?path=rechner.html&disposition=inline"),
    );
    assert_eq!(
        antwort_kopf(&r, "content-type"),
        "text/plain; charset=utf-8"
    );
    assert_eq!(antwort_kopf(&r, "x-content-type-options"), "nosniff");
    let r = get_cookie(
        &server,
        &cookie,
        &format!("{rohe_liste}/file?path=bild.png&disposition=inline"),
    );
    assert_eq!(antwort_kopf(&r, "content-type"), "image/png");
    let r = get_cookie(
        &server,
        &cookie,
        &format!("{rohe_liste}/file?path=daten.bin&disposition=inline"),
    );
    assert!(antwort_kopf(&r, "content-disposition").starts_with("attachment;"));

    // Pfadangriffe: 404, nie Inhalt.
    for pfad in [
        "../geheim.txt",
        "%2e%2e/geheim.txt",
        "/etc/passwd",
        "link.txt",
        "rest.txt",
        "fehlt.txt",
    ] {
        let r = get_cookie(&server, &cookie, &format!("{rohe_liste}/file?path={pfad}"));
        assert_eq!(r.status().as_u16(), 404, "{pfad}");
    }
    assert_eq!(
        get_cookie(&server, &cookie, &format!("{rohe_liste}/file"))
            .status()
            .as_u16(),
        400
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/api/runs/run_zzzz/results")
            .status()
            .as_u16(),
        400
    );

    // ZIP.
    let r = get_cookie(&server, &cookie, &format!("{rohe_liste}/zip"));
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(antwort_kopf(&r, "content-type"), "application/zip");
    assert!(antwort_kopf(&r, "content-disposition").starts_with("attachment;"));
    let zip = bytes_antwort(r);
    let mut namen: Vec<String> = kalnor::ergebnisse::zip_eintraege(&zip)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    namen.sort();
    assert_eq!(
        namen,
        vec![
            "bild.png",
            "daten.bin",
            "notiz.txt",
            "offen.txt",
            "rechner.html"
        ]
    );

    // Antwort und Codeblock.
    let r = get_cookie(&server, &cookie, &format!("/api/runs/{id}/answer"));
    assert!(antwort_kopf(&r, "content-type").starts_with("text/markdown"));
    assert!(antwort_kopf(&r, "content-disposition").starts_with("attachment;"));
    assert!(koerper(r).contains("```html"));
    let ereignisse = ledger_direkt(&daten)
        .ereignisse(&run_id)
        .expect("Ereignisse");
    let seq = ereignisse
        .iter()
        .find(|e| matches!(e.payload, Payload::AssistantText(_)))
        .expect("Text")
        .seq;
    let r = get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{id}/answer/blocks/{seq}/0"),
    );
    assert_eq!(r.status().as_u16(), 200);
    assert!(antwort_kopf(&r, "content-disposition").contains("filename=\"rechner.html\""));
    assert_eq!(koerper(r), "<p>x</p>");
    let r = get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{id}/answer/blocks/{seq}/7"),
    );
    assert_eq!(r.status().as_u16(), 404);

    // Ordner oeffnen: wie jede POST-Route mit X-Kalnor und Origin.
    let pfad = format!("{rohe_liste}/open-folder");
    assert_eq!(
        post_json_ohne_origin(&server, &cookie, &pfad)
            .status()
            .as_u16(),
        403
    );
    let r = post_json(&server, &cookie, &pfad, serde_json::json!({}));
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(
        json_antwort(r)["opened"],
        serde_json::json!(cwd.to_string_lossy())
    );
    let ende = Instant::now() + FRIST;
    while !marke.exists() && Instant::now() < ende {
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        fs::read_to_string(&marke).expect("Marke"),
        fs::canonicalize(&cwd).expect("kanonisch").to_string_lossy()
    );
    server.stoppen();

    // Ohne Desktop (kein DISPLAY/WAYLAND_DISPLAY) wird nichts geoeffnet.
    let _ = fs::remove_file(&marke);
    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("PATH", &pfad_env),
            ("DISPLAY", ""),
            ("WAYLAND_DISPLAY", ""),
        ],
    );
    let cookie = anmelden(&server);
    let r = post_json(&server, &cookie, &pfad, serde_json::json!({}));
    assert_eq!(r.status().as_u16(), 409);
    assert!(!marke.exists());
    server.stoppen();
}

// ---------- Verbrauchsarchiv ----------

fn archiv_json(maschine: &str, zeilen: usize) -> String {
    let mut text = format!(
        r#"{{"format_version":2,"maschine":"{maschine}","host":"fremder-rechner","profil":"p","erzeugt":"x","granularitaet":"minute","hinweis":"","spalten":["ts","agent","project","model","branch","effort","sidechain","input","output","cache_read","cache_write","cache_write_1h","messages","duration_minutes"],"zeilen":["#
    );
    for i in 0..zeilen {
        if i > 0 {
            text.push(',');
        }
        text.push_str(&format!(
            r#"["2026-10-{:02}T10:{:02}","claude","/home/GEHEIM-PFAD-{i}","claude-opus-5","GEHEIMER-BRANCH","",0,1,2,3,4,0,1,1]"#,
            1 + (i % 28),
            i % 60
        ));
    }
    text.push_str("]}");
    text
}

fn post_roh(server: &Server, cookie: &str, pfad: &str, typ: &str, text: &str) -> HttpResponse {
    agent()
        .post(server.pfad_url(pfad).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie)
        .header("X-Kalnor", "1")
        .header("Origin", server.origin().as_str())
        .header("Content-Type", typ)
        .send(text)
        .expect("POST")
}

#[test]
fn archiv_api_importiert_listet_berichtet_und_entfernt() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let leer = json_antwort(get_cookie(&server, &cookie, "/api/usage/archive"));
    assert_eq!(leer["machines"].as_array().expect("Liste").len(), 0);

    // Groesser als das normale 64-KiB-Limit, aber unter dem Archivlimit.
    let archiv = archiv_json("host-win", 3000);
    assert!(archiv.len() > 200 * 1024);
    let antwort = post_roh(
        &server,
        &cookie,
        "/api/usage/archive",
        "application/json",
        &archiv,
    );
    assert_eq!(antwort.status().as_u16(), 200);
    let wert = json_antwort(antwort);
    assert_eq!(wert["machine"], "host-win");
    assert_eq!(wert["rows"], 3000);
    // zweiter Import derselben Datei: gleiche Summen
    let wert = json_antwort(post_roh(
        &server,
        &cookie,
        "/api/usage/archive",
        "application/json; charset=utf-8",
        &archiv,
    ));
    assert_eq!(wert["agents"]["claude"]["requests"], 3000);

    let liste = json_antwort(get_cookie(&server, &cookie, "/api/usage/archive"));
    assert_eq!(liste["machines"].as_array().expect("Liste").len(), 1);
    assert_eq!(liste["machines"][0]["machine"], "host-win");

    let bericht = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/report?group=model&period=all&origin=external",
    ));
    assert_eq!(bericht["total"]["request_count"], 3000);
    let zeile = &bericht["by_model"][0];
    assert_eq!(zeile["source"], "archive");
    assert_eq!(zeile["machine"], "host-win");
    assert_eq!(zeile["origin"], "external");
    // Gesamtansicht: je System, Monatsverlauf und Daten seit
    let bericht = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/report?group=system&period=all&origin=all",
    ));
    assert_eq!(bericht["by_backend"]["claude"]["request_count"], 3000);
    assert!(
        bericht["by_month"]
            .as_array()
            .expect("by_month")
            .iter()
            .all(|z| {
                z["month"].as_str().is_some_and(|m| m.len() == 7) && z["backend"] == "claude"
            })
    );
    assert!(!bericht["by_month"].as_array().expect("by_month").is_empty());
    assert!(
        bericht["coverage"]
            .as_array()
            .expect("coverage")
            .iter()
            .any(|a| a["source"] == "archive" && a["machine"] == "host-win")
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/api/report?group=month")
            .status()
            .as_u16(),
        200
    );
    // nur Kalnor: ohne Archiv
    let bericht = json_antwort(get_cookie(
        &server,
        &cookie,
        "/api/report?group=model&period=all&origin=kalnor",
    ));
    assert_eq!(bericht["total"]["request_count"], 0);

    // Entfernen: ungueltiger Name 400, unbekannt 404, vorhanden 200
    let leer = serde_json::json!({});
    let r = post_json(
        &server,
        &cookie,
        "/api/usage/archive/A%20B/remove",
        leer.clone(),
    );
    assert_eq!(r.status().as_u16(), 400);
    let r = post_json(
        &server,
        &cookie,
        "/api/usage/archive/unbekannt/remove",
        leer.clone(),
    );
    assert_eq!(r.status().as_u16(), 404);
    let r = post_json(&server, &cookie, "/api/usage/archive/host-win/remove", leer);
    assert_eq!(r.status().as_u16(), 200);
    let liste = json_antwort(get_cookie(&server, &cookie, "/api/usage/archive"));
    assert_eq!(liste["machines"].as_array().expect("Liste").len(), 0);
    server.stoppen();
}

#[test]
fn archiv_api_prueft_content_type_validierung_und_csrf() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);
    let gut = archiv_json("host-win", 2);
    let r = post_roh(&server, &cookie, "/api/usage/archive", "text/plain", &gut);
    assert_eq!(r.status().as_u16(), 415);
    let r = post_roh(
        &server,
        &cookie,
        "/api/usage/archive",
        "application/json",
        "{kaputt",
    );
    assert_eq!(r.status().as_u16(), 400);
    let fehler = json_antwort(r)["error"].as_str().expect("Text").to_owned();
    assert!(fehler.contains("Invalid archive file"), "{fehler}");
    let r = post_roh(
        &server,
        &cookie,
        "/api/usage/archive",
        "application/json",
        &gut.replace("\"format_version\":2", "\"format_version\":3"),
    );
    assert_eq!(r.status().as_u16(), 400);
    // Schutz wie bei anderen POST: ohne Origin 403, ohne Anmeldung 401
    let r = post_json_ohne_origin(&server, &cookie, "/api/usage/archive");
    assert_eq!(r.status().as_u16(), 403);
    let r = agent()
        .get(server.pfad_url("/api/usage/archive").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .call()
        .expect("GET");
    assert_eq!(r.status().as_u16(), 401);
    server.stoppen();
}

#[test]
fn license_routes_serve_embedded_texts_and_reject_traversal() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let mut server = server_starten(&daten, &home, &[]);
    let cookie = anmelden(&server);

    let r = get_cookie(&server, &cookie, "/licenses/LICENSE");
    assert_eq!(r.status().as_u16(), 200);
    assert!(
        r.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/plain"))
    );
    let body = r.into_body().read_to_string().expect("body");
    assert!(body.contains("GNU AFFERO GENERAL PUBLIC LICENSE"));

    let r = get_cookie(&server, &cookie, "/licenses/THIRD-PARTY-LICENSES");
    assert_eq!(r.status().as_u16(), 200);
    let body = r.into_body().read_to_string().expect("body");
    assert!(body.contains("External Rust Crates"));
    assert!(body.contains("serde "));

    assert_eq!(
        get_cookie(&server, &cookie, "/licenses/OFL.txt")
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/licenses/xterm-LICENSE")
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/licenses/nonexistent")
            .status()
            .as_u16(),
        404
    );
    assert_eq!(
        get_cookie(&server, &cookie, "/licenses/..%2FREADME.md")
            .status()
            .as_u16(),
        404
    );

    let r = get_cookie(&server, &cookie, "/licenses/SOURCE");
    assert_eq!(r.status().as_u16(), 200);
    let body = r.into_body().read_to_string().expect("body");
    assert!(body.contains("https://github.com/kalnor-dev/kalnor"));

    let html = include_str!("../../src/web/index.html");
    assert!(html.contains("/licenses/SOURCE"));
    assert!(html.contains("/licenses/LICENSE"));
    assert!(html.contains("/licenses/THIRD-PARTY-LICENSES"));
    server.stoppen();
}
