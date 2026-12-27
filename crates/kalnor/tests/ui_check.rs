//! Integrationstests fuer `kalnor ui-check` inkl. lokalem Loopback-HTTP-Server
//! und echtem Headless-Chrome/CDP-Layout-, Kontrast- und Konsistenz-Audit.

mod gemeinsam;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

fn hat_node_und_chrome() -> bool {
    let hat_node = Path::new("/usr/bin/node").is_file();
    let hat_chrome = Path::new("/usr/bin/google-chrome-stable").is_file()
        || Path::new("/usr/bin/chromium").is_file()
        || std::env::var_os("KALNOR_CHROME_BIN")
            .map(PathBuf::from)
            .is_some_and(|p| p.is_file());
    hat_node && hat_chrome
}

fn starte_test_server(
    routen: Vec<(&'static str, String)>,
) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let _ = listener.set_nonblocking(true);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);

    let handle = thread::spawn(move || {
        while !stop_srv.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buf = [0_u8; 2048];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let pfad = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let body = routen
                        .iter()
                        .find(|(p, _)| *p == pfad)
                        .map_or("<html><body><p>Unbekannt</p></body></html>", |(_, b)| {
                            b.as_str()
                        });
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
    });

    (format!("http://{addr}"), stop, handle)
}

#[test]
fn statischer_check_und_externe_url_sperre_funktionieren() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join(".kalnor")).unwrap();
    std::fs::write(
        root.join(".kalnor/ui-profile.json"),
        serde_json::json!({
            "version": 1,
            "domain": "tool-dense",
            "language": "de",
            "address_form": "du",
            "design": {
                "token_files": ["tokens.css"],
                "style_files": ["tokens.css", "seite.css", "index.html"],
                "banned_fonts": ["Inter"],
                "ban_generic_gradients": true,
                "ban_inline_styles": true,
                "control_height_tolerance_px": 2,
                "alignment_tolerance_px": 2,
                "min_contrast_percent": 450
            },
            "copy": {
                "source_files": ["index.html"],
                "max_button_chars": 30,
                "max_button_words": 4,
                "ban_emojis_in_controls": true,
                "ban_ai_cliches": true,
                "ban_dev_leakage": true,
                "allow_terms": [],
                "forbidden_terms": []
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(root.join("tokens.css"), ":root { --bg: #ffffff; }\n").unwrap();
    std::fs::write(root.join("seite.css"), ".a { color: #123456; }\n").unwrap();
    std::fs::write(
        root.join("index.html"),
        "<html><body><button type=\"button\">Speichern</button><p>Phase 2 MVP Fallback</p></body></html>",
    )
    .unwrap();

    // Externe URL muss mit Exit 2 abgelehnt werden.
    let ext = gemeinsam::kalnor_befehl()
        .args(["ui-check", "--root"])
        .arg(root)
        .args(["--url", "https://example.com"])
        .output()
        .unwrap();
    assert_eq!(ext.status.code(), Some(2));

    // Statischer Lauf muss Exit 1 wegen raw_color + dev_leakage liefern.
    let statisch = gemeinsam::kalnor_befehl()
        .args(["ui-check", "--root"])
        .arg(root)
        .args(["--no-browser", "--json"])
        .output()
        .unwrap();
    assert_eq!(statisch.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&statisch.stdout).unwrap();
    let findings = json["findings"].as_array().unwrap();
    assert!(findings.iter().any(|f| f["regel"] == "raw_color"));
    assert!(findings.iter().any(|f| f["regel"] == "dev_leakage"));
}

#[test]
fn browser_cdp_audit_erkennt_layout_konsistenz_kontrast_copy_und_erstellt_artefakte() {
    if !hat_node_und_chrome() {
        return;
    }

    let ok_html = r#"<!doctype html><html lang="de"><head><meta charset="utf-8"><style>
      body { font-family: system-ui, sans-serif; margin: 0; background: #f4f2f0; color: #1d1b1a; }
      .bar { display: flex; align-items: center; gap: 8px; padding: 12px; }
      .btn { height: 36px; border-radius: 6px; padding: 0 12px; background: #1d1b1a; color: #ffffff; border: 0; font-size: 14px; }
    </style></head><body><header class="bar"><button class="btn" type="button">Neu</button><button class="btn" type="button">Speichern</button></header></body></html>"#
        .to_owned();

    let kaputt_html = r#"<!doctype html><html lang="de"><head><meta charset="utf-8"><style>
      body { font-family: system-ui, sans-serif; margin: 0; background: #ffffff; color: #111111; }
      .bar { display: flex; align-items: flex-start; gap: 8px; padding: 12px; }
      .btn-big { height: 54px; border-radius: 18px; padding: 0 12px; background: #e5e5e5; color: #bbbbbb; border: 0; font-size: 14px; }
      .btn-shift { margin-top: 12px; height: 36px; border-radius: 6px; padding: 0 12px; background: #1d1b1a; color: #ffffff; border: 0; font-size: 14px; }
      .wide { width: 2200px; height: 20px; }
    </style></head><body>
      <header class="bar"><button class="btn-big" type="button">Start</button><button class="btn-shift" type="button">Weiter</button></header>
      <div class="wide">Breit</div>
      <p>Nahtlos in Phase 2 MVP eingebaut.</p>
    </body></html>"#
        .to_owned();

    let (base_url, stop, handle) =
        starte_test_server(vec![("/ok", ok_html.clone()), ("/kaputt", kaputt_html)]);

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join(".kalnor")).unwrap();
    let shots = root.join("shots");
    let copy_dump = root.join("copy.txt");

    // 1) Saubere Seite allein -> Exit 0, keine Fehler.
    std::fs::write(
        root.join(".kalnor/ui-profile.json"),
        serde_json::json!({
            "version": 1,
            "domain": "tool-dense",
            "language": "de",
            "address_form": "du",
            "design": {
                "token_files": [],
                "style_files": [],
                "banned_fonts": ["Inter"],
                "ban_generic_gradients": true,
                "ban_inline_styles": true,
                "control_height_tolerance_px": 2,
                "alignment_tolerance_px": 2,
                "min_contrast_percent": 450
            },
            "copy": {
                "source_files": [],
                "max_button_chars": 36,
                "max_button_words": 5,
                "ban_emojis_in_controls": true,
                "ban_ai_cliches": true,
                "ban_dev_leakage": true,
                "allow_terms": [],
                "forbidden_terms": []
            },
            "browser": {
                "viewports": [{ "name": "desktop", "width": 1280, "height": 800 }],
                "routes": [{ "name": "ok", "path": "/ok" }]
            }
        })
        .to_string(),
    )
    .unwrap();

    let sauber = gemeinsam::kalnor_befehl()
        .args(["ui-check", "--root"])
        .arg(root)
        .args(["--url", &base_url, "--json"])
        .output()
        .unwrap();
    assert_eq!(
        sauber.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&sauber.stdout),
        String::from_utf8_lossy(&sauber.stderr)
    );

    // 2) Zwei Routen (`/ok` + `/kaputt`) -> entdeckt Overflow, Alignment-Drift,
    //    seitenuebergreifende Button-Hoehe & Radius-Abweichung, Kontrast, AI-Slop, Dev-Leak.
    std::fs::write(
        root.join(".kalnor/ui-profile.json"),
        serde_json::json!({
            "version": 1,
            "domain": "tool-dense",
            "language": "de",
            "address_form": "du",
            "design": {
                "token_files": [],
                "style_files": [],
                "banned_fonts": ["Inter"],
                "ban_generic_gradients": true,
                "ban_inline_styles": true,
                "control_height_tolerance_px": 2,
                "alignment_tolerance_px": 2,
                "min_contrast_percent": 450
            },
            "copy": {
                "source_files": [],
                "max_button_chars": 36,
                "max_button_words": 5,
                "ban_emojis_in_controls": true,
                "ban_ai_cliches": true,
                "ban_dev_leakage": true,
                "allow_terms": [],
                "forbidden_terms": []
            },
            "browser": {
                "viewports": [{ "name": "desktop", "width": 1280, "height": 800 }],
                "routes": [
                    { "name": "ok", "path": "/ok" },
                    { "name": "kaputt", "path": "/kaputt" }
                ]
            }
        })
        .to_string(),
    )
    .unwrap();

    let fehlerlauf = gemeinsam::kalnor_befehl()
        .args(["ui-check", "--root"])
        .arg(root)
        .args(["--url", &base_url])
        .arg("--screenshots")
        .arg(&shots)
        .arg("--copy-dump")
        .arg(&copy_dump)
        .arg("--json")
        .output()
        .unwrap();

    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();

    assert_eq!(fehlerlauf.status.code(), Some(1));
    let bericht: serde_json::Value = serde_json::from_slice(&fehlerlauf.stdout).unwrap();
    let findings = bericht["findings"].as_array().unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f["regel"] == "page_horizontal_overflow")
    );
    assert!(findings.iter().any(|f| f["regel"] == "row_alignment_drift"));
    assert!(
        findings
            .iter()
            .any(|f| f["regel"] == "cross_page_height_drift")
    );
    assert!(
        findings
            .iter()
            .any(|f| f["regel"] == "cross_page_radius_drift")
    );
    assert!(findings.iter().any(|f| f["regel"] == "low_contrast"));
    assert!(findings.iter().any(|f| f["regel"] == "ai_cliche"));
    assert!(findings.iter().any(|f| f["regel"] == "dev_leakage"));
    assert!(shots.join("ok_desktop.png").is_file());
    assert!(shots.join("kaputt_desktop.png").is_file());
    assert!(copy_dump.is_file());
}

#[test]
fn grosse_seite_ohne_pipe_deadlock_und_raumnutzung_sowie_fliesstextbreite_geprueft() {
    if !hat_node_und_chrome() {
        return;
    }

    // 1) Grosser DOM (>400 Buttons -> >100 KiB JSON-Ausgabe) darf nicht in einen Pipe-Deadlock laufen.
    let buttons: String = (0..420)
        .map(|i| format!("<button class=\"btn\" type=\"button\">Eintrag {i}</button>"))
        .collect();
    let gross_html = format!(
        r#"<!doctype html><html lang="de"><head><meta charset="utf-8"><style>
      body {{ font-family: system-ui, sans-serif; margin: 0; background: #f4f2f0; color: #1d1b1a; }}
      .grid {{ display: flex; flex-wrap: wrap; gap: 6px; padding: 12px; width: 100%; box-sizing: border-box; }}
      .btn {{ height: 34px; border-radius: 6px; padding: 0 10px; background: #1d1b1a; color: #ffffff; border: 0; font-size: 13px; }}
      .prose {{ max-width: 65ch; font-size: 16px; }}
    </style></head><body><main class="grid">{buttons}<p class="prose">Dieser lesbare Abschnitt bleibt trotz vollbreiter Werkzeugoberfläche innen sauber auf fünfundsechzig Zeichen begrenzt, sodass lange Textzeilen das Auge nicht ermüden lassen und sauber lesbar bleiben.</p></main></body></html>"#
    );

    // 2) Zentrierte 50%-Shell (640px auf 1440px Viewport) + ueberbreiter 1380px-Absatz.
    let zentriert_html = r#"<!doctype html><html lang="de"><head><meta charset="utf-8"><style>
      body { font-family: system-ui, sans-serif; margin: 0; background: #ffffff; color: #111111; }
      main.center { width: 640px; margin: 0 auto; padding: 16px; }
      section.breit { width: 1400px; margin: 16px 0; }
      p.lang { width: 1380px; font-size: 15px; line-height: 1.5; }
    </style></head><body>
      <main class="center"><h1>Zentriert</h1></main>
    </body></html>"#
        .to_owned();

    let nur_schmal_html = zentriert_html.clone();
    let nur_breiter_text_html = r#"<!doctype html><html lang="de"><head><meta charset="utf-8"><style>
      body { font-family: system-ui, sans-serif; margin: 0; background: #ffffff; color: #111111; }
      main { width: 100%; padding: 16px; box-sizing: border-box; }
      p.lang { width: 1360px; font-size: 15px; line-height: 1.5; }
    </style></head><body>
      <main><p class="lang">Dieser extrem breite Fließtextabsatz zieht sich über fast den gesamten breiten Desktop-Bildschirm hinweg ohne jegliche Zeilenbegrenzung auf fünfundsechzig Zeichen, wodurch der Rücksprung an den linken Zeilenanfang für das Auge unnötig anstrengend wird.</p></main>
    </body></html>"#
        .to_owned();

    let (base_url, stop, handle) = starte_test_server(vec![
        ("/gross", gross_html),
        ("/schmal", nur_schmal_html),
        ("/breiter-text", nur_breiter_text_html),
    ]);

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join(".kalnor")).unwrap();

    // A) Grosse Vollbreiten-Werkzeugseite mit 65ch Fließtext -> 0 Fehler, 0 Warnungen, kein Deadlock.
    std::fs::write(
        root.join(".kalnor/ui-profile.json"),
        serde_json::json!({
            "version": 1,
            "domain": "tool-dense",
            "language": "de",
            "address_form": "du",
            "design": {
                "token_files": [],
                "style_files": [],
                "banned_fonts": ["Inter"],
                "ban_generic_gradients": true,
                "ban_inline_styles": true,
                "control_height_tolerance_px": 2,
                "alignment_tolerance_px": 2,
                "min_contrast_percent": 450,
                "layout_mode": "workspace-full",
                "min_desktop_width_usage_percent": 75,
                "max_prose_chars_per_line": 90
            },
            "copy": {
                "source_files": [],
                "max_button_chars": 36,
                "max_button_words": 5,
                "ban_emojis_in_controls": true,
                "ban_ai_cliches": true,
                "ban_dev_leakage": true,
                "allow_terms": [],
                "forbidden_terms": []
            },
            "browser": {
                "viewports": [{ "name": "desktop", "width": 1440, "height": 900 }],
                "routes": [{ "name": "gross", "path": "/gross" }]
            }
        })
        .to_string(),
    )
    .unwrap();

    let ok = gemeinsam::kalnor_befehl()
        .args(["ui-check", "--root"])
        .arg(root)
        .args(["--url", &base_url, "--json"])
        .output()
        .unwrap();
    assert_eq!(
        ok.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ok.stdout)
    );
    let ok_json: serde_json::Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(ok_json["errors"], 0);
    assert_eq!(ok_json["warnings"], 0);

    // B) Schmale zentrierte Shell + zu breiter Fliesstext -> beide Raumnutzungs-Sensoren feuern.
    std::fs::write(
        root.join(".kalnor/ui-profile.json"),
        serde_json::json!({
            "version": 1,
            "domain": "tool-dense",
            "language": "de",
            "address_form": "du",
            "design": {
                "token_files": [],
                "style_files": [],
                "banned_fonts": ["Inter"],
                "ban_generic_gradients": true,
                "ban_inline_styles": true,
                "control_height_tolerance_px": 2,
                "alignment_tolerance_px": 2,
                "min_contrast_percent": 450,
                "layout_mode": "workspace-full",
                "min_desktop_width_usage_percent": 75,
                "max_prose_chars_per_line": 90
            },
            "copy": {
                "source_files": [],
                "max_button_chars": 36,
                "max_button_words": 5,
                "ban_emojis_in_controls": true,
                "ban_ai_cliches": true,
                "ban_dev_leakage": true,
                "allow_terms": [],
                "forbidden_terms": []
            },
            "browser": {
                "viewports": [{ "name": "desktop", "width": 1440, "height": 900 }],
                "routes": [
                    { "name": "schmal", "path": "/schmal" },
                    { "name": "breiter_text", "path": "/breiter-text" }
                ]
            }
        })
        .to_string(),
    )
    .unwrap();

    let raum = gemeinsam::kalnor_befehl()
        .args(["ui-check", "--root"])
        .arg(root)
        .args(["--url", &base_url, "--json"])
        .output()
        .unwrap();
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();

    // schmal (640 / 1440 = 44% < 60%) loest Error aus -> Exit 1.
    assert_eq!(raum.status.code(), Some(1));
    let raum_json: serde_json::Value = serde_json::from_slice(&raum.stdout).unwrap();
    let findings = raum_json["findings"].as_array().unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f["regel"] == "narrow_centered_shell")
    );
    assert!(findings.iter().any(|f| f["regel"] == "prose_line_too_wide"));
}

fn starte_web_ui_server() -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
    starte_web_ui_server_mit_inbox(false)
}

fn starte_web_ui_server_mit_inbox(
    mit_inbox: bool,
) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let _ = listener.set_nonblocking(true);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let web_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/web");

    let handle = thread::spawn(move || {
        while !stop_srv.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buf = [0_u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let raw_target = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let pfad = raw_target.split('?').next().unwrap_or(raw_target);
                    let (status, ctype, body): (&str, &str, Vec<u8>) = match pfad {
                        "/" => (
                            "200 OK",
                            "text/html; charset=utf-8",
                            std::fs::read(web_dir.join("index.html")).unwrap_or_default(),
                        ),
                        "/app.css" => (
                            "200 OK",
                            "text/css; charset=utf-8",
                            std::fs::read(web_dir.join("app.css")).unwrap_or_default(),
                        ),
                        p if p.starts_with("/css/") => {
                            let name = p.trim_start_matches("/css/");
                            let p_file = web_dir.join("css").join(name);
                            if p_file.is_file() && !name.contains("..") {
                                (
                                    "200 OK",
                                    "text/css; charset=utf-8",
                                    std::fs::read(p_file).unwrap_or_default(),
                                )
                            } else {
                                ("404 Not Found", "text/plain", b"not found".to_vec())
                            }
                        }
                        p if p.starts_with("/app/") => {
                            let name = p.trim_start_matches("/app/");
                            let p_file = web_dir.join("app").join(name);
                            if p_file.is_file() && !name.contains("..") {
                                (
                                    "200 OK",
                                    "text/javascript; charset=utf-8",
                                    std::fs::read(p_file).unwrap_or_default(),
                                )
                            } else {
                                ("404 Not Found", "text/plain", b"not found".to_vec())
                            }
                        }
                        "/app.js" => (
                            "200 OK",
                            "text/javascript; charset=utf-8",
                            std::fs::read(web_dir.join("app.js")).unwrap_or_default(),
                        ),
                        "/terminal.js" => (
                            "200 OK",
                            "text/javascript; charset=utf-8",
                            std::fs::read(web_dir.join("terminal.js")).unwrap_or_default(),
                        ),
                        p if p.starts_with("/schrift/") => {
                            let name = p.trim_start_matches("/schrift/");
                            let p_file = web_dir.join("schrift").join(name);
                            if p_file.is_file() && !name.contains("..") {
                                (
                                    "200 OK",
                                    "font/woff2",
                                    std::fs::read(p_file).unwrap_or_default(),
                                )
                            } else {
                                ("404 Not Found", "text/plain", b"not found".to_vec())
                            }
                        }
                        "/api/runs" => (
                            "200 OK",
                            "application/json",
                            br#"[{"run_id":"run_00000000000000000000000000000001","backend":"claude","model":"claude-sonnet-4-6","state":"succeeded","started_at":"2026-12-03T18:00:00Z","duration_ms":4200,"tokens_total":1200,"cost_computed":null,"cost_reported":null,"last_answer":"Alles erledigt.","cwd_display":"~/dev/demo-app","general":false,"title":"Beispiellauf","predecessor":null,"chain_id":null,"resumable":true,"access":"execute","pending_changes":false,"result_files":0}]"#.to_vec(),
                        ),
                        "/api/runs/run_00000000000000000000000000000001" => (
                            "200 OK",
                            "application/json",
                            br#"{"run_id":"run_00000000000000000000000000000001","state":"succeeded","started_at":"2026-12-03T18:00:00Z","duration_ms":4200,"history":[],"events":[{"seq":0,"ts":"2026-12-03T18:00:00Z","type":"run_started","payload":{"backend":"claude","session_id":"sess_11111111111111111111111111111111","model":"claude-sonnet-4-6","cwd":"/tmp/demo-app"}},{"seq":1,"ts":"2026-12-03T18:00:03Z","type":"assistant_text","payload":{"text":"Alles erledigt."}},{"seq":2,"ts":"2026-12-03T18:00:04Z","type":"run_finished","payload":{"status":"completed"}}],"task":"Beispiellauf","attachments":[],"notes":[],"withheld_notes":[],"input_images":[],"queued":[],"queue_notice":null,"access":"execute","backend":"claude","model":"claude-sonnet-4-6","resumable":true,"chain_ids":["run_00000000000000000000000000000001"],"chain_verification":{"ok":true,"error":null}}"#.to_vec(),
                        ),
                        "/api/verwaltung" => (
                            "200 OK",
                            "application/json",
                            br#"{"projects":[],"conversations":{},"auto_archive_days":0}"#.to_vec(),
                        ),
                        "/api/backends" => (
                            "200 OK",
                            "application/json",
                            br#"[{"backend":"claude","name":"Claude","startable":true,"configured":true,"class":"subscription","models":[{"id":"claude-sonnet-4-6","name":"Sonnet 4.6"}],"effort":["low","medium","high"],"access":{"levels":[{"level":"none","available":true},{"level":"read","available":true},{"level":"execute","available":true},{"level":"write","available":true},{"level":"full","available":true}],"default":"execute"},"agents":[],"vision":true}]"#.to_vec(),
                        ),
                        "/api/settings" => (
                            "200 OK",
                            "application/json",
                            br#"{"summary":{"ready":1,"total":3},"backends":[],"hints":[]}"#.to_vec(),
                        ),
                        "/api/settings/standards" => (
                            "200 OK",
                            "application/json",
                            br#"{"config":{"clean_code":true,"conventional_commits":true,"versioning":"semver","keep_a_changelog":true,"branch_workflow":"task_branch","security_baseline":true,"edge_case_tests":true,"architecture_decisions":false,"ui_preset":"tool-dense","ui_address_form":"du"},"help":[],"has_project_override":false}"#.to_vec(),
                        ),
                        "/api/settings/currency" => (
                            "200 OK",
                            "application/json",
                            br#"{"currency":"EUR","rate":0.92,"updated_at":"2026-12-03"}"#.to_vec(),
                        ),
                        "/api/quotas" => (
                            "200 OK",
                            "application/json",
                            br#"{"backends":[{"backend":"agy","status":"ok","kind":"window","source":"agy_usage","observed_at":"2026-12-03T18:00:00Z","values":{"buckets":[{"id":"gemini","name":"Gemini Models","primary":{"used_per_mille":260,"window_minutes":300,"resets_at":1900000000},"secondary":{"used_per_mille":720,"window_minutes":10080,"resets_at":1900500000}},{"id":"3p","name":"Claude and GPT models","primary":{"used_per_mille":0,"window_minutes":300},"secondary":{"used_per_mille":0,"window_minutes":10080}}]}},{"backend":"codex","status":"ok","kind":"window","source":"codex_app_server","observed_at":"2026-12-03T18:00:00Z","values":{"plan_type":"prolite","credits":{"has_credits":false,"unlimited":false,"balance":0},"secondary":{"used_per_mille":10,"window_minutes":10080,"resets_at":1900500000}}}],"services":[]}"#.to_vec(),
                        ),
                        "/api/report" => (
                            "200 OK",
                            "application/json",
                            br#"{"rows":[],"totals":{},"months":[],"since":null}"#.to_vec(),
                        ),
                        "/api/folders/recent" => (
                            "200 OK",
                            "application/json",
                            br#"{"folders":[]}"#.to_vec(),
                        ),
                        "/api/inbox" if mit_inbox => (
                            "200 OK",
                            "application/json",
                            br#"{"count":2,"items":[{"kind":"waiting_input","run_id":"run_00000000000000000000000000000001","title":"Beispiellauf","project":"demo-app","detail":"Select deployment target","updated_at":"2026-12-03T18:01:00Z"},{"kind":"pending_apply","run_id":"run_00000000000000000000000000000001","title":"Beispiellauf Diff","project":"demo-app","detail":"2 files modified","updated_at":"2026-12-03T18:02:00Z"}]}"#.to_vec(),
                        ),
                        "/api/runs/run_00000000000000000000000000000001/changes" if mit_inbox => (
                            "200 OK",
                            "application/json",
                            br#"{"state_hash":"h1","entries":[{"path":"src/cache.rs","kind":"modified","type":"file","size":128,"conflict":false,"blocked":false,"ignored":false}]}"#.to_vec(),
                        ),
                        p if p.starts_with("/api/") => {
                            ("200 OK", "application/json", b"{}".to_vec())
                        }
                        _ => ("404 Not Found", "text/plain", b"not found".to_vec()),
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(15));
                }
                Err(_) => break,
            }
        }
    });

    (format!("http://{addr}"), stop, handle)
}

#[test]
fn kalnor_web_ui_besteht_live_cdp_audit() {
    if !hat_node_und_chrome() {
        return;
    }

    let (base_url, stop, handle) = starte_web_ui_server();
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let mut profil: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(repo_root.join(".kalnor/ui-profile.json")).unwrap(),
    )
    .unwrap();
    profil["browser"] = serde_json::json!({
        "viewports": [{ "name": "desktop", "width": 1440, "height": 900 }],
        "routes": [
            { "name": "start", "path": "/" },
            { "name": "detail", "path": "/#/lauf/run_00000000000000000000000000000001", "wait_selector": "#folge-box:not([hidden])" },
            { "name": "kosten", "path": "/#/kosten", "wait_selector": "#ansicht-kosten:not([hidden])" },
            { "name": "kontingente", "path": "/#/kontingente", "wait_selector": ".kontingente-karten .quota-card" },
            { "name": "einstellungen_backends", "path": "/", "click_selector": "#einstellungen-knopf", "wait_selector": "#ansicht-einstellungen:not([hidden])" },
            { "name": "einstellungen_standards", "path": "/", "click_selector": "button.ein-reiter[data-reiter='standards']", "wait_selector": "#ein-standards-liste" },
            { "name": "wissen", "path": "/", "click_selector": "#wissen-knopf", "wait_selector": "#ansicht-wissen:not([hidden])" }
        ]
    });

    let tmp = tempfile::tempdir().unwrap();
    let test_root = tmp.path();
    let rel_web = test_root.join("crates/kalnor/src/web");
    let rel_css = rel_web.join("css");
    std::fs::create_dir_all(&rel_css).unwrap();
    std::fs::copy(
        repo_root.join("crates/kalnor/src/web/index.html"),
        rel_web.join("index.html"),
    )
    .unwrap();
    std::fs::copy(
        repo_root.join("crates/kalnor/src/web/app.css"),
        rel_web.join("app.css"),
    )
    .unwrap();
    for css_datei in [
        "tokens.css",
        "themes.css",
        "base.css",
        "layout.css",
        "components.css",
        "views.css",
    ] {
        std::fs::copy(
            repo_root.join("crates/kalnor/src/web/css").join(css_datei),
            rel_css.join(css_datei),
        )
        .unwrap();
    }
    std::fs::create_dir_all(test_root.join(".kalnor")).unwrap();
    let profil_pfad = test_root.join(".kalnor/ui-profile.json");
    std::fs::write(&profil_pfad, profil.to_string()).unwrap();

    let out = gemeinsam::kalnor_befehl()
        .args(["ui-check", "--root"])
        .arg(test_root)
        .args(["--url", &base_url, "--json"])
        .output()
        .unwrap();

    // Verify Desktop #rail-gespraeche toggles the conversation list sidebar open/closed.
    let chrome_bin = std::env::var_os("KALNOR_CHROME_BIN")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| {
            ["/usr/bin/google-chrome-stable", "/usr/bin/chromium"]
                .into_iter()
                .map(PathBuf::from)
                .find(|p| p.is_file())
        })
        .expect("Chrome binary");
    let desktop_probe_js = r##"
import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const [chromeBin, baseUrl] = process.argv.slice(2);
const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "kalnor-desk-cdp-"));
const chrome = spawn(chromeBin, [
  "--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage",
  "--remote-debugging-port=0", `--user-data-dir=${userDataDir}`, "about:blank"
], { stdio: ["ignore", "ignore", "pipe"] });

const wsUrl = await new Promise((resolve, reject) => {
  let buf = "";
  const t = setTimeout(() => reject(new Error("Chrome timeout: " + buf)), 15000);
  chrome.stderr.on("data", (c) => {
    buf += c.toString("utf8");
    const m = buf.match(/DevTools listening on (ws:\/\/127\.0\.0\.1:\d+\/devtools\/browser\/[^\s]+)/);
    if (m) { clearTimeout(t); resolve(m[1]); }
  });
});

const ws = new WebSocket(wsUrl);
await new Promise((res, rej) => { ws.addEventListener("open", res); ws.addEventListener("error", rej); });
let seq = 1;
const pending = new Map();
ws.addEventListener("message", (ev) => {
  const m = JSON.parse(String(ev.data));
  if (typeof m.id === "number" && pending.has(m.id)) {
    const p = pending.get(m.id);
    pending.delete(m.id);
    if (m.error) p.rej(new Error(m.error.message)); else p.res(m.result);
  }
});
const send = (method, params = {}, sessionId = undefined) => new Promise((res, rej) => {
  const id = seq++;
  pending.set(id, { res, rej });
  ws.send(JSON.stringify(sessionId ? { id, method, params, sessionId } : { id, method, params }));
});

try {
  const { targetId } = await send("Target.createTarget", { url: "about:blank" });
  const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
  await send("Page.enable", {}, sessionId);
  await send("Emulation.setDeviceMetricsOverride", {
    width: 1440, height: 900, deviceScaleFactor: 1, mobile: false
  }, sessionId);
  await send("Page.navigate", { url: baseUrl + "/#/" }, sessionId);
  await new Promise((r) => setTimeout(r, 900));
  const evalJs = async (expression) => {
    const r = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }, sessionId);
    if (r.exceptionDetails) throw new Error(JSON.stringify(r.exceptionDetails));
    return r.result.value;
  };
  const state = await evalJs(`(async () => {
    const app = document.getElementById("app");
    const listBtn = document.getElementById("zone-liste-knopf");
    const railAktive = () => Array.from(document.querySelectorAll("#rail .rail-knopf.aktiv")).map((el) => el.id);
    const ort = () => (document.getElementById("kopf-ort")?.textContent || "").trim();
    const initial = {
      closed: app.classList.contains("z-liste-zu"),
      aria: listBtn.ariaPressed,
      activeRail: railAktive(),
      ort: ort(),
      detailsHiddenOnStart: document.getElementById("zone-details-knopf").hidden,
      arbeitHiddenOnStart: document.getElementById("zone-arbeit-knopf").hidden
    };
    listBtn.click();
    await new Promise((r) => setTimeout(r, 120));
    const afterClose = { closed: app.classList.contains("z-liste-zu"), aria: listBtn.ariaPressed };
    listBtn.click();
    await new Promise((r) => setTimeout(r, 120));
    const afterOpen = { closed: app.classList.contains("z-liste-zu"), aria: listBtn.ariaPressed };

    // Knowledge opens as a full-page view, never toggles back to Home on second click.
    document.getElementById("wissen-knopf").click();
    await new Promise((r) => setTimeout(r, 150));
    const wissenState = {
      hidden: document.getElementById("ansicht-wissen").hidden,
      activeRail: railAktive(),
      ort: ort()
    };
    document.getElementById("wissen-knopf").click();
    await new Promise((r) => setTimeout(r, 120));
    const wissenAfterSecondClick = !document.getElementById("ansicht-wissen").hidden;

    // Review shares the same Knowledge rail highlight.
    const reviewTab = document.querySelector('#ansicht-wissen [data-wissen-ansicht="durchsicht"]');
    reviewTab.click();
    await new Promise((r) => setTimeout(r, 150));
    const durchsichtState = {
      hidden: document.getElementById("ansicht-durchsicht").hidden,
      activeRail: railAktive(),
      ort: ort()
    };

    // Costs and Settings never toggle back to Home on second click.
    document.getElementById("kosten-knopf").click();
    await new Promise((r) => setTimeout(r, 120));
    const kostenRail = railAktive();
    document.getElementById("kosten-knopf").click();
    await new Promise((r) => setTimeout(r, 120));
    const kostenStayed = !document.getElementById("ansicht-kosten").hidden;

    document.getElementById("einstellungen-knopf").click();
    await new Promise((r) => setTimeout(r, 120));
    const einRail = railAktive();
    document.getElementById("einstellungen-knopf").click();
    await new Promise((r) => setTimeout(r, 120));
    const einStayed = !document.getElementById("ansicht-einstellungen").hidden;

    document.getElementById("rail-start").click();
    await new Promise((r) => setTimeout(r, 120));
    const griff = document.getElementById("griff-start-eingabe");
    const gr = griff.getBoundingClientRect();
    const hit = document.elementFromPoint(gr.left + gr.width / 2, gr.top + gr.height / 2);
    const griffHit = Boolean(hit && hit.id === "griff-start-eingabe");
    return {
      initial, afterClose, afterOpen,
      wissenState, wissenAfterSecondClick, durchsichtState,
      kostenRail, kostenStayed, einRail, einStayed,
      griffHit, griffHitTag: hit ? (hit.id || hit.className || hit.tagName) : "none"
    };
  })()`);
  console.log(JSON.stringify(state));
} finally {
  ws.close();
  chrome.kill("SIGTERM");
  fs.rmSync(userDataDir, { recursive: true, force: true });
}
"##;
    let probe_file = test_root.join("desktop_rail_probe.mjs");
    std::fs::write(&probe_file, desktop_probe_js).unwrap();
    let probe_out = std::process::Command::new("node")
        .arg(&probe_file)
        .arg(&chrome_bin)
        .arg(&base_url)
        .output()
        .unwrap();
    assert!(
        probe_out.status.success(),
        "Desktop rail probe failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&probe_out.stdout),
        String::from_utf8_lossy(&probe_out.stderr)
    );
    let state: serde_json::Value =
        serde_json::from_slice(&probe_out.stdout).expect("desktop rail probe JSON");
    assert_eq!(state["initial"]["closed"], false, "state={state}");
    assert_eq!(state["initial"]["aria"], "true", "state={state}");
    assert_eq!(
        state["initial"]["activeRail"],
        serde_json::json!(["rail-start"]),
        "state={state}"
    );
    assert_eq!(
        state["initial"]["detailsHiddenOnStart"], true,
        "state={state}"
    );
    assert_eq!(
        state["initial"]["arbeitHiddenOnStart"], true,
        "state={state}"
    );
    assert!(
        !state["initial"]["ort"].as_str().unwrap_or("").is_empty(),
        "state={state}"
    );
    assert_eq!(state["afterClose"]["closed"], true, "state={state}");
    assert_eq!(state["afterClose"]["aria"], "false", "state={state}");
    assert_eq!(state["afterOpen"]["closed"], false, "state={state}");
    assert_eq!(state["afterOpen"]["aria"], "true", "state={state}");
    assert_eq!(state["wissenState"]["hidden"], false, "state={state}");
    assert_eq!(
        state["wissenState"]["activeRail"],
        serde_json::json!(["wissen-knopf"]),
        "state={state}"
    );
    assert_eq!(state["wissenAfterSecondClick"], true, "state={state}");
    assert_eq!(state["durchsichtState"]["hidden"], false, "state={state}");
    assert_eq!(
        state["durchsichtState"]["activeRail"],
        serde_json::json!(["wissen-knopf"]),
        "state={state}"
    );
    assert_eq!(
        state["kostenRail"],
        serde_json::json!(["kosten-knopf"]),
        "state={state}"
    );
    assert_eq!(state["kostenStayed"], true, "state={state}");
    assert_eq!(
        state["einRail"],
        serde_json::json!(["einstellungen-knopf"]),
        "state={state}"
    );
    assert_eq!(state["einStayed"], true, "state={state}");
    assert_eq!(state["griffHit"], true, "state={state}");

    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();

    let bericht: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "ui-check JSON ungueltig ({e}): status={:?}\nstdout={}\nstderr={}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    });
    assert_eq!(
        bericht["errors"],
        0,
        "Live-CDP-Audit meldete Errors:\n{}",
        serde_json::to_string_pretty(&bericht["findings"]).unwrap()
    );
    assert_eq!(
        bericht["warnings"],
        0,
        "Live-CDP-Audit meldete Warnings:\n{}",
        serde_json::to_string_pretty(&bericht["findings"]).unwrap()
    );
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn kalnor_web_ui_mobil_390x844_besteht_live_cdp_audit() {
    if !hat_node_und_chrome() {
        return;
    }

    let (base_url, stop, handle) = starte_web_ui_server_mit_inbox(true);
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let mut profil: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(repo_root.join(".kalnor/ui-profile.json")).unwrap(),
    )
    .unwrap();
    profil["browser"] = serde_json::json!({
        "viewports": [{ "name": "mobile", "width": 390, "height": 844 }],
        "routes": [
            { "name": "start", "path": "/" },
            { "name": "detail", "path": "/#/lauf/run_00000000000000000000000000000001", "wait_selector": "#folge-box:not([hidden])" },
            { "name": "einstellungen", "path": "/#/einstellungen", "wait_selector": "#ansicht-einstellungen:not([hidden])" }
        ]
    });

    let tmp = tempfile::tempdir().unwrap();
    let test_root = tmp.path();
    let rel_web = test_root.join("crates/kalnor/src/web");
    let rel_css = rel_web.join("css");
    std::fs::create_dir_all(&rel_css).unwrap();
    std::fs::copy(
        repo_root.join("crates/kalnor/src/web/index.html"),
        rel_web.join("index.html"),
    )
    .unwrap();
    std::fs::copy(
        repo_root.join("crates/kalnor/src/web/app.css"),
        rel_web.join("app.css"),
    )
    .unwrap();
    for css_datei in [
        "tokens.css",
        "themes.css",
        "base.css",
        "layout.css",
        "components.css",
        "views.css",
    ] {
        std::fs::copy(
            repo_root.join("crates/kalnor/src/web/css").join(css_datei),
            rel_css.join(css_datei),
        )
        .unwrap();
    }
    std::fs::create_dir_all(test_root.join(".kalnor")).unwrap();
    let profil_pfad = test_root.join(".kalnor/ui-profile.json");
    std::fs::write(&profil_pfad, profil.to_string()).unwrap();

    let out = gemeinsam::kalnor_befehl()
        .args(["ui-check", "--root"])
        .arg(test_root)
        .args(["--url", &base_url, "--json"])
        .output()
        .unwrap();

    let bericht: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "ui-check Mobile JSON ungueltig ({e}): status={:?}\nstdout={}\nstderr={}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    });
    let kritische_regeln = [
        "horizontal_overflow",
        "text_overlap",
        "element_overlap",
        "dark_low_contrast",
        "low_contrast",
        "offscreen_element",
        "unlabeled_input",
        "non_semantic_clickable",
        "clipped_text",
        "toolbar_orphan_wrap",
    ];
    let kritische: Vec<&serde_json::Value> = bericht["findings"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter(|f| {
            f["regel"]
                .as_str()
                .is_some_and(|r| kritische_regeln.contains(&r))
        })
        .collect();
    assert!(
        kritische.is_empty(),
        "Mobile-CDP-Audit (390x844) meldete Overflow/Overlap/Kontrast/A11y-Findings:\n{}",
        serde_json::to_string_pretty(&kritische).unwrap()
    );

    // Direct headless Chrome CDP geometry probe at 390x844 verifying the single consolidated bottom bar.
    let chrome_bin = std::env::var_os("KALNOR_CHROME_BIN")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| {
            ["/usr/bin/google-chrome-stable", "/usr/bin/chromium"]
                .into_iter()
                .map(PathBuf::from)
                .find(|p| p.is_file())
        })
        .expect("Chrome binary");
    let probe_js = r##"
import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const [chromeBin, baseUrl] = process.argv.slice(2);
const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "kalnor-mob-cdp-"));
const chrome = spawn(chromeBin, [
  "--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage",
  "--remote-debugging-port=0", `--user-data-dir=${userDataDir}`, "about:blank"
], { stdio: ["ignore", "ignore", "pipe"] });

const wsUrl = await new Promise((resolve, reject) => {
  let buf = "";
  const t = setTimeout(() => reject(new Error("Chrome timeout: " + buf)), 15000);
  chrome.stderr.on("data", (c) => {
    buf += c.toString("utf8");
    const m = buf.match(/DevTools listening on (ws:\/\/127\.0\.0\.1:\d+\/devtools\/browser\/[^\s]+)/);
    if (m) { clearTimeout(t); resolve(m[1]); }
  });
});

const ws = new WebSocket(wsUrl);
await new Promise((res, rej) => { ws.addEventListener("open", res); ws.addEventListener("error", rej); });
let seq = 1;
const pending = new Map();
ws.addEventListener("message", (ev) => {
  const m = JSON.parse(String(ev.data));
  if (typeof m.id === "number" && pending.has(m.id)) {
    const p = pending.get(m.id);
    pending.delete(m.id);
    if (m.error) p.rej(new Error(m.error.message)); else p.res(m.result);
  }
});
const send = (method, params = {}, sessionId = undefined) => new Promise((res, rej) => {
  const id = seq++;
  pending.set(id, { res, rej });
  ws.send(JSON.stringify(sessionId ? { id, method, params, sessionId } : { id, method, params }));
});

try {
  const { targetId } = await send("Target.createTarget", { url: "about:blank" });
  const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
  await send("Page.enable", {}, sessionId);
  await send("Emulation.setDeviceMetricsOverride", {
    width: 390, height: 844, deviceScaleFactor: 2, mobile: true
  }, sessionId);
  const evalJs = async (expression) => {
    const r = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }, sessionId);
    if (r.exceptionDetails) throw new Error(JSON.stringify(r.exceptionDetails));
    return r.result.value;
  };

  await send("Page.navigate", { url: baseUrl + "/#/" }, sessionId);
  await new Promise((r) => setTimeout(r, 900));

  const clickAt = async (x, y) => {
    await send("Input.dispatchMouseEvent", { type: "mousePressed", x, y, button: "left", clickCount: 1 }, sessionId);
    await send("Input.dispatchMouseEvent", { type: "mouseReleased", x, y, button: "left", clickCount: 1 }, sessionId);
    await new Promise((r) => setTimeout(r, 150));
  };

  const homeCheck = await evalJs(`(async () => {
    const legacy = document.getElementById("mobil-nav");
    const rail = document.getElementById("rail");
    const rr = rail.getBoundingClientRect();
    const ids = [
      "rail-start", "rail-gespraeche", "mobil-nav-inbox",
      "mobil-nav-diff", "mobil-nav-status", "einstellungen-knopf", "menue-knopf"
    ];
    const btns = ids.map((id) => {
      const el = document.getElementById(id);
      const r = el.getBoundingClientRect();
      const cs = getComputedStyle(el);
      return { id, display: cs.display, x: r.x, y: r.y, w: r.width, h: r.height, right: r.right, bottom: r.bottom };
    });
    const hiddenIds = ["wissen-knopf", "kosten-knopf"];
    const hiddenStates = hiddenIds.map((id) => ({ id, display: getComputedStyle(document.getElementById(id)).display }));
    // Unread badge must be populated automatically from /api/inbox (no manual DOM mutation).
    const badge = document.getElementById("mobil-nav-inbox-n");
    const br = badge.getBoundingClientRect();
    const inboxRect = document.getElementById("mobil-nav-inbox").getBoundingClientRect();
    // Switch Home (#/) -> Chats -> Home (#/) to confirm #rail-start exits Chats even when hash is unchanged.
    document.getElementById("rail-gespraeche").click();
    await new Promise((r) => setTimeout(r, 100));
    const fabRect = document.getElementById("fab").getBoundingClientRect();
    const appModeAfterList = document.getElementById("app").dataset.mobil;
    document.getElementById("rail-start").click();
    await new Promise((r) => setTimeout(r, 120));
    const appModeAfterHomeFromList = document.getElementById("app").dataset.mobil;
    document.getElementById("menue-knopf").click();
    await new Promise((r) => setTimeout(r, 80));
    const mw = getComputedStyle(document.getElementById("menue-wissen")).display;
    const mk = getComputedStyle(document.getElementById("menue-kosten")).display;
    const menueRect = document.getElementById("menue").getBoundingClientRect();
    // Opening Knowledge via mobile menu must NOT mark Changes (#mobil-nav-diff) as active.
    document.getElementById("menue-wissen").click();
    await new Promise((r) => setTimeout(r, 150));
    const diffActiveOnWissen = document.getElementById("mobil-nav-diff").classList.contains("aktiv");
    const diffAriaOnWissen = document.getElementById("mobil-nav-diff").ariaPressed;
    document.getElementById("rail-start").click();
    await new Promise((r) => setTimeout(r, 120));
    return {
      legacyExists: Boolean(legacy),
      scrollWidth: document.documentElement.scrollWidth,
      rail: { top: rr.top, bottom: rr.bottom, left: rr.left, right: rr.right, height: rr.height },
      btns,
      hiddenStates,
      badgeText: badge.textContent,
      badgeHidden: badge.hidden,
      badgeInsideInbox: br.width > 0 && br.height > 0 && br.left >= inboxRect.left - 2 && br.right <= inboxRect.right + 2 && br.top >= inboxRect.top - 2 && br.bottom <= inboxRect.bottom + 2,
      inboxCenter: { x: inboxRect.x + inboxRect.width / 2, y: inboxRect.y + inboxRect.height / 2 },
      appModeAfterList,
      appModeAfterHomeFromList,
      fabBottom: fabRect.bottom,
      menueWissenDisplay: mw,
      menueKostenDisplay: mk,
      menueFits: menueRect.left >= 0 && menueRect.right <= 390.5 && menueRect.bottom <= rr.top + 1,
      diffActiveOnWissen,
      diffAriaOnWissen
    };
  })()`);

  // Real pointer clicks on #mobil-nav-inbox: open popover -> verify bounds & items -> toggle closed -> reopen & tap pending_apply item.
  await clickAt(homeCheck.inboxCenter.x, homeCheck.inboxCenter.y);
  const inboxOpenCheck = await evalJs(`(() => {
    const m = document.getElementById("braucht-menue");
    const r = m.getBoundingClientRect();
    const rr = document.getElementById("rail").getBoundingClientRect();
    return {
      open: m.matches(":popover-open"),
      itemCount: m.querySelectorAll(".inbox-zeile").length,
      fits: r.left >= 0 && r.right <= 390.5 && r.top >= 0 && r.bottom <= rr.top + 1,
      scrollWidth: document.documentElement.scrollWidth
    };
  })()`);
  await clickAt(homeCheck.inboxCenter.x, homeCheck.inboxCenter.y);
  const inboxClosedCheck = await evalJs(`(() => document.getElementById("braucht-menue").matches(":popover-open"))()`);
  await clickAt(homeCheck.inboxCenter.x, homeCheck.inboxCenter.y);
  const inboxNavCheck = await evalJs(`(async () => {
    const item = document.querySelector("#braucht-menue .inbox-art-pending_apply");
    item.click();
    await new Promise((r) => setTimeout(r, 250));
    return {
      popoverOpen: document.getElementById("braucht-menue").matches(":popover-open"),
      hash: location.hash,
      mobilMode: document.getElementById("app").dataset.mobil,
      diffActive: document.getElementById("mobil-nav-diff").classList.contains("aktiv"),
      scrollWidth: document.documentElement.scrollWidth
    };
  })()`);

  const detailCheck = await evalJs(`(async () => {
    // Tapping Changes again toggles back to Chat (haupt).
    document.getElementById("mobil-nav-diff").click();
    await new Promise((r) => setTimeout(r, 150));
    const modeDiffToggleBack = document.getElementById("app").dataset.mobil;
    const diffActiveAfterToggle = document.getElementById("mobil-nav-diff").classList.contains("aktiv");
    // Tapping Changes opens Changes again.
    document.getElementById("mobil-nav-diff").click();
    await new Promise((r) => setTimeout(r, 150));
    const modeDiff = document.getElementById("app").dataset.mobil;
    const swDiff = document.documentElement.scrollWidth;
    document.getElementById("mobil-nav-status").click();
    await new Promise((r) => setTimeout(r, 150));
    const modeStatus = document.getElementById("app").dataset.mobil;
    const swStatus = document.documentElement.scrollWidth;
    document.getElementById("einstellungen-knopf").click();
    await new Promise((r) => setTimeout(r, 180));
    const settingsVisible = !document.getElementById("ansicht-einstellungen").hidden;
    const swSettings = document.documentElement.scrollWidth;
    document.getElementById("rail-start").click();
    await new Promise((r) => setTimeout(r, 180));
    const homeVisible = !document.getElementById("ansicht-start").hidden;
    const swHome = document.documentElement.scrollWidth;
    return {
      modeDiffToggleBack, diffActiveAfterToggle,
      modeDiff, swDiff, modeStatus, swStatus,
      settingsVisible, swSettings, homeVisible, swHome
    };
  })()`);

  // Verify desktop 1440x900 hides mobile-only controls and shows desktop rail controls.
  await send("Emulation.setDeviceMetricsOverride", {
    width: 1440, height: 900, deviceScaleFactor: 1, mobile: false
  }, sessionId);
  await new Promise((r) => setTimeout(r, 120));
  const desktopCheck = await evalJs(`(() => {
    const show = (id) => getComputedStyle(document.getElementById(id)).display;
    return {
      inbox: show("mobil-nav-inbox"),
      diff: show("mobil-nav-diff"),
      status: show("mobil-nav-status"),
      menueWissen: show("menue-wissen"),
      menueKosten: show("menue-kosten"),
      wissen: show("wissen-knopf"),
      kosten: show("kosten-knopf")
    };
  })()`);

  console.log(JSON.stringify({ homeCheck, inboxOpenCheck, inboxClosedCheck, inboxNavCheck, detailCheck, desktopCheck }));
} finally {
  ws.close();
  chrome.kill("SIGKILL");
  fs.rmSync(userDataDir, { recursive: true, force: true });
}
"##;
    let probe_script = test_root.join("mobile_probe.mjs");
    std::fs::write(&probe_script, probe_js).unwrap();
    let probe_out = std::process::Command::new("/usr/bin/node")
        .arg(&probe_script)
        .arg(&chrome_bin)
        .arg(&base_url)
        .output()
        .expect("run mobile CDP probe");
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();

    assert!(
        probe_out.status.success(),
        "mobile CDP probe failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&probe_out.stdout),
        String::from_utf8_lossy(&probe_out.stderr)
    );
    let probe: serde_json::Value = serde_json::from_slice(&probe_out.stdout).unwrap();
    let h = &probe["homeCheck"];
    assert_eq!(
        h["legacyExists"], false,
        "legacy #mobil-nav bar still present"
    );
    assert!(
        h["scrollWidth"].as_f64().unwrap() <= 390.5,
        "horizontal overflow on mobile home: {h}"
    );
    let rail_h = h["rail"]["height"].as_f64().unwrap();
    let rail_top = h["rail"]["top"].as_f64().unwrap();
    let rail_bottom = h["rail"]["bottom"].as_f64().unwrap();
    assert!(
        (52.0..=64.5).contains(&rail_h) && (rail_bottom - 844.0).abs() <= 1.5,
        "unexpected single bottom bar geometry: {}",
        h["rail"]
    );
    let btns = h["btns"].as_array().unwrap();
    assert_eq!(btns.len(), 7);
    for b in btns {
        assert_ne!(b["display"], "none", "mobile nav button hidden: {b}");
        assert!(
            b["w"].as_f64().unwrap() >= 44.0,
            "touch target too narrow: {b}"
        );
        assert!(
            b["h"].as_f64().unwrap() >= 44.0,
            "touch target too short: {b}"
        );
        assert!(b["x"].as_f64().unwrap() >= -0.5, "button clipped left: {b}");
        assert!(
            b["right"].as_f64().unwrap() <= 390.5,
            "button clipped right: {b}"
        );
    }
    for i in 0..btns.len() {
        for j in (i + 1)..btns.len() {
            let a = &btns[i];
            let b = &btns[j];
            let overlap_x = a["x"].as_f64().unwrap() < b["right"].as_f64().unwrap() - 0.5
                && b["x"].as_f64().unwrap() < a["right"].as_f64().unwrap() - 0.5;
            let overlap_y = a["y"].as_f64().unwrap() < b["bottom"].as_f64().unwrap() - 0.5
                && b["y"].as_f64().unwrap() < a["bottom"].as_f64().unwrap() - 0.5;
            assert!(
                !(overlap_x && overlap_y),
                "mobile bottom bar buttons overlap: {a} vs {b}"
            );
        }
    }
    for hs in h["hiddenStates"].as_array().unwrap() {
        assert_eq!(
            hs["display"], "none",
            "desktop-only rail button visible on mobile: {hs}"
        );
    }
    assert_eq!(
        h["badgeText"], "2",
        "unread badge not populated from /api/inbox: {h}"
    );
    assert_eq!(h["badgeHidden"], false, "unread badge stayed hidden: {h}");
    assert_eq!(
        h["badgeInsideInbox"], true,
        "unread badge out of inbox bounds: {h}"
    );
    assert_eq!(h["appModeAfterList"], "liste");
    assert_eq!(
        h["appModeAfterHomeFromList"], "haupt",
        "Home button did not exit Chats list when hash was already #/: {h}"
    );
    assert!(
        h["fabBottom"].as_f64().unwrap() <= rail_top + 0.5,
        "FAB overlaps bottom bar: fabBottom={} railTop={rail_top}",
        h["fabBottom"]
    );
    assert_ne!(
        h["menueWissenDisplay"], "none",
        "Knowledge missing in mobile menu"
    );
    assert_ne!(
        h["menueKostenDisplay"], "none",
        "Costs missing in mobile menu"
    );
    assert_eq!(
        h["menueFits"], true,
        "Menu popover overflows on mobile: {h}"
    );
    assert_eq!(
        h["diffActiveOnWissen"], false,
        "Changes button falsely active while Knowledge is open: {h}"
    );
    assert_eq!(h["diffAriaOnWissen"], "false");

    let io = &probe["inboxOpenCheck"];
    assert_eq!(io["open"], true, "Inbox popover did not open: {io}");
    assert_eq!(io["itemCount"], 2, "Inbox items missing: {io}");
    assert_eq!(
        io["fits"], true,
        "Inbox popover overflows or overlaps rail: {io}"
    );
    assert!(io["scrollWidth"].as_f64().unwrap() <= 390.5);
    assert_eq!(
        probe["inboxClosedCheck"], false,
        "Second tap on mobile Inbox button failed to close popover"
    );

    let inav = &probe["inboxNavCheck"];
    assert_eq!(
        inav["popoverOpen"], false,
        "Inbox popover stayed open after item tap: {inav}"
    );
    assert_eq!(
        inav["mobilMode"], "arbeit",
        "pending_apply inbox tap did not open Changes: {inav}"
    );
    assert_eq!(
        inav["diffActive"], true,
        "Changes button not active after pending_apply tap: {inav}"
    );
    assert!(inav["scrollWidth"].as_f64().unwrap() <= 390.5);

    let d = &probe["detailCheck"];
    assert_eq!(
        d["modeDiffToggleBack"], "haupt",
        "Second tap on Changes did not toggle back to Chat: {d}"
    );
    assert_eq!(d["diffActiveAfterToggle"], false);
    assert_eq!(d["modeDiff"], "arbeit");
    assert!(d["swDiff"].as_f64().unwrap() <= 390.5);
    assert_eq!(d["modeStatus"], "details");
    assert!(d["swStatus"].as_f64().unwrap() <= 390.5);
    assert_eq!(
        d["settingsVisible"], true,
        "Settings view did not open: {d}"
    );
    assert!(d["swSettings"].as_f64().unwrap() <= 390.5);
    assert_eq!(d["homeVisible"], true, "Home view did not open: {d}");
    assert!(d["swHome"].as_f64().unwrap() <= 390.5);

    let desk = &probe["desktopCheck"];
    for k in ["inbox", "diff", "status", "menueWissen", "menueKosten"] {
        assert_eq!(
            desk[k], "none",
            "mobile-only control `{k}` visible on desktop: {desk}"
        );
    }
    assert_ne!(
        desk["wissen"], "none",
        "Knowledge button hidden on desktop: {desk}"
    );
    assert_ne!(
        desk["kosten"], "none",
        "Costs button hidden on desktop: {desk}"
    );
}

#[test]
fn flutter_und_wpf_end_to_end_adapter_erkennen_stil_und_copy_maengel() {
    // 1) Flutter-Projekt mit pubspec.yaml + theme.dart + home.dart + app_de.arb
    let fl = tempfile::tempdir().unwrap();
    let fl_root = fl.path();
    std::fs::create_dir_all(fl_root.join(".kalnor")).unwrap();
    std::fs::create_dir_all(fl_root.join("lib")).unwrap();
    std::fs::create_dir_all(fl_root.join("l10n")).unwrap();
    std::fs::write(fl_root.join("pubspec.yaml"), "name: demo\n").unwrap();
    std::fs::write(
        fl_root.join(".kalnor/ui-profile.json"),
        serde_json::json!({
            "version": 1,
            "adapter": "auto",
            "domain": "tool-dense",
            "language": "de",
            "address_form": "du",
            "design": {
                "token_files": ["lib/theme.dart"],
                "style_files": [],
                "banned_fonts": ["Inter", "Roboto"],
                "ban_generic_gradients": true,
                "ban_inline_styles": true,
                "control_height_tolerance_px": 2,
                "alignment_tolerance_px": 2,
                "min_contrast_percent": 450
            },
            "copy": {
                "source_files": [],
                "max_button_chars": 24,
                "max_button_words": 4,
                "ban_emojis_in_controls": true,
                "ban_ai_cliches": true,
                "ban_dev_leakage": true,
                "allow_terms": [],
                "forbidden_terms": []
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        fl_root.join("lib/theme.dart"),
        "const primaryColor = Color(0xFF1A1B1C);\n",
    )
    .unwrap();
    std::fs::write(
        fl_root.join("lib/home.dart"),
        "final t = TextStyle(fontFamily: 'Inter', color: Color(0xFF6366F1));\nfinal b = FilledButton(\n  onPressed: () {},\n  child: const Text('🚀 Jetzt alle Daten sehr lang abspeichern'),\n);\n",
    )
    .unwrap();
    std::fs::write(
        fl_root.join("l10n/app_de.arb"),
        r#"{"welcome":"Nahtlos im Phase 2 Backend","@welcome":{"description":"dev_leakage ignore in meta"}}"#,
    )
    .unwrap();
    std::fs::write(
        fl_root.join("lib/widget_test.dart"),
        "final x = Colors.red;\n",
    )
    .unwrap();

    let fl_out = gemeinsam::kalnor_befehl()
        .args(["ui-check", "--root"])
        .arg(fl_root)
        .args(["--json"])
        .output()
        .unwrap();
    assert_eq!(fl_out.status.code(), Some(1));
    let fl_json: serde_json::Value = serde_json::from_slice(&fl_out.stdout).unwrap();
    assert_eq!(fl_json["adapter"], "flutter");
    let fl_findings = fl_json["findings"].as_array().unwrap();
    assert!(fl_findings.iter().any(|f| f["regel"] == "raw_color"));
    assert!(fl_findings.iter().any(|f| f["regel"] == "banned_font"));
    assert!(fl_findings.iter().any(|f| f["regel"] == "emoji_in_control"));
    assert!(fl_findings.iter().any(|f| f["regel"] == "button_too_long"));
    assert!(fl_findings.iter().any(|f| f["regel"] == "ai_cliche"));
    assert!(fl_findings.iter().any(|f| f["regel"] == "dev_leakage"));
    assert!(
        !fl_findings
            .iter()
            .any(|f| f["ort"].as_str().unwrap_or("").contains("theme.dart"))
    );
    assert!(
        !fl_findings
            .iter()
            .any(|f| f["ort"].as_str().unwrap_or("").contains("widget_test.dart"))
    );

    // 2) WPF-Projekt mit .csproj (<UseWPF>true</UseWPF>) + Tokens.xaml + MainWindow.xaml + Strings.resx
    let wpf = tempfile::tempdir().unwrap();
    let wpf_root = wpf.path();
    std::fs::create_dir_all(wpf_root.join(".kalnor")).unwrap();
    std::fs::create_dir_all(wpf_root.join("Themes")).unwrap();
    std::fs::write(
        wpf_root.join("Demo.csproj"),
        "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><UseWPF>true</UseWPF></PropertyGroup></Project>",
    )
    .unwrap();
    std::fs::write(
        wpf_root.join(".kalnor/ui-profile.json"),
        serde_json::json!({
            "version": 1,
            "domain": "business-clean",
            "language": "de",
            "address_form": "sie",
            "design": {
                "token_files": ["Themes/Tokens.xaml"],
                "style_files": [],
                "banned_fonts": ["Roboto"],
                "ban_generic_gradients": true,
                "ban_inline_styles": true,
                "control_height_tolerance_px": 2,
                "alignment_tolerance_px": 2,
                "min_contrast_percent": 450
            },
            "copy": {
                "source_files": [],
                "max_button_chars": 24,
                "max_button_words": 4,
                "ban_emojis_in_controls": true,
                "ban_ai_cliches": true,
                "ban_dev_leakage": true,
                "allow_terms": [],
                "forbidden_terms": []
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        wpf_root.join("Themes/Tokens.xaml"),
        "<ResourceDictionary><SolidColorBrush x:Key=\"Bg\" Color=\"#FFFFFF\" /></ResourceDictionary>",
    )
    .unwrap();
    std::fs::write(
        wpf_root.join("MainWindow.xaml"),
        "<Window FontFamily=\"Roboto\">\n  <Button Background=\"#112233\" BorderBrush=\"{StaticResource Bg}\" Content=\"🚀 Überlanger Button im Hauptfenster\" />\n  <Grid.Background><LinearGradientBrush><GradientStop Color=\"#8b5cf6\" Offset=\"0\" /></LinearGradientBrush></Grid.Background>\n</Window>\n",
    )
    .unwrap();
    std::fs::write(
        wpf_root.join("Strings.resx"),
        "<root><data name=\"Intro\"><value>Nahtlos im Fallback</value></data></root>",
    )
    .unwrap();

    let wpf_out = gemeinsam::kalnor_befehl()
        .args(["ui-check", "--root"])
        .arg(wpf_root)
        .args(["--json"])
        .output()
        .unwrap();
    assert_eq!(wpf_out.status.code(), Some(1));
    let wpf_json: serde_json::Value = serde_json::from_slice(&wpf_out.stdout).unwrap();
    assert_eq!(wpf_json["adapter"], "wpf");
    let wpf_findings = wpf_json["findings"].as_array().unwrap();
    assert!(wpf_findings.iter().any(|f| f["regel"] == "raw_color"));
    assert!(wpf_findings.iter().any(|f| f["regel"] == "banned_font"));
    assert!(
        wpf_findings
            .iter()
            .any(|f| f["regel"] == "generic_gradient")
    );
    assert!(wpf_findings.iter().any(|f| f["regel"] == "button_too_long"));
    assert!(
        wpf_findings
            .iter()
            .any(|f| f["regel"] == "emoji_in_control")
    );
    assert!(wpf_findings.iter().any(|f| f["regel"] == "ai_cliche"));
    assert!(wpf_findings.iter().any(|f| f["regel"] == "dev_leakage"));
    assert!(
        !wpf_findings
            .iter()
            .any(|f| f["ort"].as_str().unwrap_or("").contains("Tokens.xaml"))
    );
}

#[test]
fn browser_cdp_audit_prueft_dark_mode_hygiene_und_barrierefreiheit() {
    if !hat_node_und_chrome() {
        return;
    }

    let html = r#"<!doctype html>
<html lang="de">
<head>
<meta charset="utf-8">
<title>Dark & A11y Probe</title>
<style>
  :root {
    --canvas: #f5f5f5;
    --ink: #111111;
  }
  @media (prefers-color-scheme: dark) {
    :root {
      --canvas: #000000;
      --ink: #ffffff;
    }
  }
  body {
    margin: 0;
    padding: 24px;
    background: var(--canvas);
    color: var(--ink);
    font-family: sans-serif;
  }
  .dim {
    color: #222222;
  }
  .crushed {
    width: 120px;
    border-collapse: collapse;
    overflow-wrap: anywhere;
  }
</style>
</head>
<body>
  <main>
    <h1>Prüfseite</h1>
    <p>Langer Fließtext im Dark Mode mit rein weißer Schrift auf tiefschwarzem Hintergrund zur Prüfung.</p>
    <p class="dim">Zu dunkler Text auf schwarzem Grund</p>
    <div onclick="void 0">Unsemantisch klickbar</div>
    <input type="text" placeholder="Ohne Label">
    <table class="crushed">
      <thead><tr><th>DemoApp</th><th>Beschreibung</th></tr></thead>
      <tbody><tr><td><strong>Vorhanden</strong></td><td>Langer Text neben einer sehr schmalen Statusspalte</td></tr></tbody>
    </table>
  </main>
</body>
</html>"#;

    let (base_url, stop, handle) = starte_test_server(vec![("/", html.to_owned())]);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join(".kalnor")).unwrap();
    std::fs::write(
        root.join(".kalnor/ui-profile.json"),
        serde_json::json!({
            "version": 1,
            "domain": "tool-dense",
            "language": "de",
            "address_form": "du",
            "design": {
                "token_files": [],
                "style_files": [],
                "banned_fonts": [],
                "ban_generic_gradients": true,
                "ban_inline_styles": true,
                "control_height_tolerance_px": 2,
                "alignment_tolerance_px": 2,
                "min_contrast_percent": 450,
                "layout_mode": "workspace-full",
                "min_desktop_width_usage_percent": 0,
                "max_prose_chars_per_line": 0
            },
            "copy": {
                "source_files": [],
                "max_button_chars": 40,
                "max_button_words": 6,
                "ban_emojis_in_controls": false,
                "ban_ai_cliches": false,
                "ban_dev_leakage": false,
                "allow_terms": [],
                "forbidden_terms": []
            },
            "browser": {
                "viewports": [{ "name": "desktop", "width": 1280, "height": 800 }],
                "routes": [{ "name": "start", "path": "/" }]
            }
        })
        .to_string(),
    )
    .unwrap();

    let out = gemeinsam::kalnor_befehl()
        .args(["ui-check", "--root"])
        .arg(root)
        .args(["--url", &base_url, "--json"])
        .output()
        .unwrap();

    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();

    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let findings = json["findings"].as_array().unwrap();
    for regel in [
        "dark_pure_black_canvas",
        "dark_pure_white_glare",
        "dark_low_contrast",
        "non_semantic_clickable",
        "unlabeled_input",
        "table_midword_break",
    ] {
        assert!(
            findings.iter().any(|f| f["regel"] == regel),
            "Regel {regel} fehlt in Findings: {findings:?}"
        );
    }
}

#[test]
fn browser_cdp_audit_erkennt_text_overlap_und_toolbar_wrap() {
    if !hat_node_und_chrome() {
        return;
    }

    let html = r#"<!doctype html>
<html lang="de">
<head>
<meta charset="utf-8">
<title>Sensorprobe</title>
<style>
  body { background: #151b24; color: #e6ecf5; margin: 0; font-family: "Noto Sans", sans-serif; }
  main { padding: 24px; }
  .kaputte-karte { display: grid; grid-template-columns: 40px 240px; width: 280px; }
  .kaputte-karte .lbl { white-space: nowrap; }
  .composer-fuss { display: flex; flex-wrap: wrap; gap: 8px; width: 820px; }
  .composer-fuss button { width: 210px; height: 32px; background: #242e40; color: #e6ecf5; border: 1px solid #44526b; }
</style>
</head>
<body>
  <main>
    <h1>Sensorprobe</h1>
    <div class="kaputte-karte">
      <span class="lbl">Wochenfenster</span>
      <span>1 % verbraucht (99 % frei)</span>
    </div>
    <div class="composer-fuss">
      <button type="button">Aktion eins</button>
      <button type="button">Aktion zwei</button>
      <button type="button">Aktion drei</button>
      <button type="button">Ausführen</button>
    </div>
  </main>
</body>
</html>"#;

    let (base_url, stop, handle) = starte_test_server(vec![("/", html.to_owned())]);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join(".kalnor")).unwrap();
    std::fs::write(
        root.join(".kalnor/ui-profile.json"),
        serde_json::json!({
            "version": 1,
            "domain": "tool-dense",
            "language": "de",
            "address_form": "du",
            "design": {
                "token_files": [],
                "style_files": [],
                "banned_fonts": [],
                "ban_generic_gradients": true,
                "ban_inline_styles": true,
                "control_height_tolerance_px": 2,
                "alignment_tolerance_px": 2,
                "min_contrast_percent": 450,
                "layout_mode": "workspace-full",
                "min_desktop_width_usage_percent": 0,
                "max_prose_chars_per_line": 0
            },
            "copy": {
                "source_files": [],
                "max_button_chars": 40,
                "max_button_words": 6,
                "ban_emojis_in_controls": false,
                "ban_ai_cliches": false,
                "ban_dev_leakage": false,
                "allow_terms": [],
                "forbidden_terms": []
            },
            "browser": {
                "viewports": [{ "name": "desktop", "width": 1440, "height": 900 }],
                "routes": [{ "name": "start", "path": "/" }]
            }
        })
        .to_string(),
    )
    .unwrap();

    let out = gemeinsam::kalnor_befehl()
        .args(["ui-check", "--root"])
        .arg(root)
        .args(["--url", &base_url, "--json"])
        .output()
        .unwrap();

    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();

    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let findings = json["findings"].as_array().unwrap();
    for regel in ["text_overlap", "toolbar_orphan_wrap"] {
        assert!(
            findings.iter().any(|f| f["regel"] == regel),
            "Regel {regel} fehlt in Findings: {findings:?}"
        );
    }
}
