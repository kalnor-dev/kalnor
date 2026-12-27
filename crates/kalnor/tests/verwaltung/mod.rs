//! P2a Verwaltung: Metadaten, Projekte, Archiv, Papierkorb und endgueltiges Loeschen ueber die
//! HTTP-Schnittstelle. Untermodul von `tests/web.rs` (nutzt dessen Helfer).

use super::*;
use serde_json::json;

const A: &str = "run_000000000000000000000000000000a1";
const B: &str = "run_000000000000000000000000000000b2";
const C: &str = "run_000000000000000000000000000000c3";
const SESSION_B: &str = "sess_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn lauf_anlegen(daten: &Path, id: &str, zustand: &str, cwd: &Path, session: Option<&str>) {
    let run = RunId::parse(id).expect("RunId");
    let speicher = ledger_direkt(daten);
    speicher.anlegen(&run).expect("anlegen");
    lauf_in_zustand(&speicher, &run, zustand);
    run_started_anhaengen(&speicher, &run, "deepseek", session, None, cwd);
    task_submitted_anhaengen(&speicher, &run, &format!("Auftrag {id}"), None);
}

fn status(antwort: HttpResponse) -> u16 {
    antwort.status().as_u16()
}

fn verwaltung(server: &Server, cookie: &str) -> Value {
    json_antwort(get_cookie(server, cookie, "/api/verwaltung"))
}

fn start(daten: &Path, home: &Path) -> (Server, String) {
    let server = server_starten(daten, home, &[("KALNOR_WEB_TEST_OHNE_EXTERN_IMPORT", "1")]);
    let cookie = anmelden(&server);
    (server, cookie)
}

#[test]
fn purge_entfernt_klartext_auch_nach_frist_und_laesst_den_kontrolllauf_unberuehrt() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let schluessel = ["sk", "-", "test1234567890abcdef1234567890"].concat();
    let roh = |id: &str| daten.join("roh-text").join(format!("{id}.jsonl"));
    let download = |server: &Server, cookie: &str, id: &str| {
        let r = get_cookie(server, cookie, &format!("/api/runs/{id}/answer/blocks/2/0"));
        assert_eq!(r.status().as_u16(), 200);
        koerper(r)
    };
    for id in [A, B, C] {
        lauf_anlegen(&daten, id, "succeeded", &cwd, None);
        ergebnis_ereignis(
            &ledger_direkt(&daten),
            &RunId::parse(id).unwrap(),
            2,
            Payload::AssistantText(AssistentText {
                text: format!("```txt\n{schluessel}\n```"),
                partial: None,
            }),
        );
        assert!(fs::read_to_string(roh(id)).unwrap().contains(&schluessel));
    }
    let (mut server, cookie) = start(&daten, &home);
    for id in [B, C] {
        let block = download(&server, &cookie, id);
        assert!(block.contains("[geschwärzt:") && !block.contains(&schluessel));
        let pfad = format!("/api/conversations/{id}/trash");
        assert_eq!(status(post_json(&server, &cookie, &pfad, json!({}))), 200);
    }
    let altbestand = fs::read(roh(B)).unwrap();
    let pfad = format!("/api/conversations/{B}/purge");
    let entfernt = json_antwort(post_json(&server, &cookie, &pfad, json!({})));
    assert_eq!(entfernt["removed"]["raw_files"], 1);
    assert!(!roh(B).exists());
    assert!(download(&server, &cookie, B).contains("[geschwärzt:"));
    server.stoppen();

    // B simuliert den Altbestand mit Grabstein, C den regulaeren Fristablauf.
    fs::write(roh(B), altbestand).unwrap();
    let pfad = daten.join("gespraeche.v1.json");
    let mut meta: Value = serde_json::from_slice(&fs::read(&pfad).unwrap()).unwrap();
    meta["conversations"][B]["purged_at"] = json!("2026-11-09T00:00:00Z");
    meta["conversations"][C]["trashed_at"] = json!("2000-01-01T00:00:00Z");
    fs::write(&pfad, serde_json::to_vec(&meta).unwrap()).unwrap();
    let (mut server, cookie) = start(&daten, &home);
    // Vor dem ersten Verwaltungslauf liegt die alte Datei noch auf der Platte.
    // Kein direkter Download darf ihren Inhalt mehr ausliefern.
    assert!(roh(B).is_file());
    for weg in ["answer/blocks/2/0", "answer", "export"] {
        let r = get_cookie(&server, &cookie, &format!("/api/runs/{B}/{weg}"));
        assert_eq!(r.status().as_u16(), 200);
        let text = koerper(r);
        assert!(
            text.contains("[geschwärzt:") && !text.contains(&schluessel),
            "{weg}"
        );
    }
    assert!(roh(B).is_file());
    let block_a = download(&server, &cookie, A);
    assert!(block_a.contains("[geschwärzt:") && !block_a.contains(&schluessel));
    assert!(verwaltung(&server, &cookie)["conversations"][C]["purged_at"].is_string());
    for id in [B, C] {
        assert!(!roh(id).exists());
        let block = download(&server, &cookie, id);
        assert!(block.contains("[geschwärzt:") && !block.contains(&schluessel));
        ledger_direkt(&daten)
            .pruefe_lauf(&RunId::parse(id).unwrap())
            .unwrap();
    }
    assert!(roh(A).is_file());
    let block_a_nachher = download(&server, &cookie, A);
    assert!(block_a_nachher.contains("[geschwärzt:") && !block_a_nachher.contains(&schluessel));
    server.stoppen();
}

#[test]
fn grabstein_sperrt_rohtext_im_folgeauftrag_auch_vor_der_bereinigung() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    lauf_anlegen(&daten, B, "succeeded", &cwd, None);
    let speicher = ledger_direkt(&daten);
    let run = RunId::parse(C).unwrap();
    speicher.anlegen(&run).unwrap();
    lauf_in_zustand(&speicher, &run, "succeeded");
    run_started_anhaengen(&speicher, &run, "deepseek", None, None, &cwd);
    task_submitted_anhaengen(&speicher, &run, "Folgeauftrag", Some(B));
    let schluessel = ["sk", "-", "test1234567890abcdef1234567890"].concat();
    ergebnis_ereignis(
        &speicher,
        &run,
        2,
        Payload::AssistantText(AssistentText {
            text: format!("```txt\n{schluessel}\n```"),
            partial: None,
        }),
    );
    let (mut server, cookie) = start(&daten, &home);
    let antwort = || {
        let r = get_cookie(
            &server,
            &cookie,
            &format!("/api/runs/{C}/answer/blocks/2/0"),
        );
        assert_eq!(r.status().as_u16(), 200);
        koerper(r)
    };
    let vor_grabstein = antwort();
    assert!(vor_grabstein.contains("[geschwärzt:") && !vor_grabstein.contains(&schluessel));
    let pfad = daten.join("gespraeche.v1.json");
    let meta = json!({
        "version": 1, "baseline": "2026-11-08T00:00:00Z",
        "conversations": { (B): { "purged_at": "2026-11-09T00:00:00Z" } }
    });
    for inhalt in [meta.to_string(), "{".to_owned()] {
        fs::write(&pfad, inhalt).unwrap();
        let text = antwort();
        assert!(text.contains("[geschwärzt:") && !text.contains(&schluessel));
    }
    assert!(daten.join("roh-text").join(format!("{C}.jsonl")).is_file());
    server.stoppen();
}

#[test]
fn purge_verweigert_fremde_ablage_und_bleibt_nach_io_fehler_wiederholbar() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    lauf_anlegen(&daten, B, "succeeded", &cwd, None);
    let (mut server, cookie) = start(&daten, &home);
    let aktion = |name| {
        post_json(
            &server,
            &cookie,
            &format!("/api/conversations/{B}/{name}"),
            json!({}),
        )
    };
    assert_eq!(status(aktion("trash")), 200);
    let ordner = daten.join("roh-text");
    let name = format!("{B}.jsonl");
    fs::write(cwd.join(&name), "Kontrolle").unwrap();
    std::os::unix::fs::symlink(&cwd, &ordner).unwrap();
    assert_eq!(status(aktion("purge")), 500);
    assert_eq!(fs::read_to_string(cwd.join(&name)).unwrap(), "Kontrolle");
    fs::remove_file(&ordner).unwrap();
    fs::create_dir_all(ordner.join(&name)).unwrap();
    let fehler = aktion("purge");
    assert_eq!(fehler.status().as_u16(), 500);
    assert!(!koerper(fehler).contains(daten.to_str().unwrap()));
    assert!(
        verwaltung(&server, &cookie)["conversations"][B]
            .get("purged_at")
            .is_none()
    );
    fs::remove_dir(ordner.join(&name)).unwrap();
    fs::write(ordner.join(&name), "Test").unwrap();
    assert_eq!(status(aktion("purge")), 200);
    assert!(!ordner.join(&name).exists());
    server.stoppen();
}

#[test]
fn verwaltung_ueberlebt_neustart_und_haelt_die_regeln() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let _wache = LaeufeWache::neu(&daten);
    let proj_a = home.join("proj-a");
    let proj_b = home.join("proj-b");
    fs::create_dir_all(&proj_a).expect("proj-a");
    fs::create_dir_all(&proj_b).expect("proj-b");
    lauf_anlegen(&daten, A, "succeeded", &proj_a, None);
    lauf_anlegen(&daten, B, "succeeded", &proj_b, Some(SESSION_B));
    lauf_anlegen(&daten, C, "running", &cwd, None);
    // Rohdaten und Bilder von B: das endgueltige Loeschen muss sie entfernen, die von A nicht
    fs::create_dir_all(daten.join("roh")).expect("roh");
    for id in [A, B] {
        fs::write(daten.join("roh").join(format!("{id}.provider.zst")), b"x").expect("roh");
    }
    let bilder_b = daten.join("bilder").join(B);
    fs::create_dir_all(&bilder_b).expect("bilder");
    fs::write(bilder_b.join("1.png"), b"x").expect("bild");
    fs::create_dir_all(daten.join("sessions")).expect("sessions");
    fs::write(
        daten.join("sessions").join(format!("{SESSION_B}.json")),
        b"{}",
    )
    .expect("sitzung");
    let ereignisse_vorher = ledger_direkt(&daten)
        .ereignisse(&RunId::parse(B).expect("RunId"))
        .expect("Ereignisse")
        .len();

    let (mut server, cookie) = start(&daten, &home);
    let anfang = verwaltung(&server, &cookie);
    assert_eq!(anfang["projects"], json!([]));
    assert!(
        anfang["baseline"]
            .as_str()
            .is_some_and(|b| b.ends_with('Z'))
    );
    assert_eq!(anfang["settings"]["trash_days"], 30);

    // ---- Projekte: anlegen, Eingaben pruefen
    let neu = |name: &str, icon: &str, ordner: Value| {
        post_json(
            &server,
            &cookie,
            "/api/projects",
            json!({"name": name, "icon": icon, "folder": ordner}),
        )
    };
    assert_eq!(status(neu("", "git", Value::Null)), 400, "leerer Name");
    assert_eq!(
        status(neu("X", "kein-icon", Value::Null)),
        400,
        "Symbol nur aus dem Satz"
    );
    assert_eq!(
        status(neu("X", "git", json!("relativ/pfad"))),
        400,
        "Ordner absolut"
    );
    assert_eq!(
        status(neu("X", "git", json!(daten.to_str().expect("Pfad")))),
        400,
        "Datenordner ist als Projektordner gesperrt"
    );
    let alpha = json_antwort(neu("Alpha", "git", json!(proj_a.to_str().expect("Pfad"))));
    let alpha_id = alpha["project"]["id"].as_str().expect("id").to_owned();
    assert!(
        alpha["project"]["folder_display"]
            .as_str()
            .expect("Anzeige")
            .starts_with('~')
    );
    let tilde = json_antwort(neu("Tilde", "flag", json!("~/proj-b")));
    assert_eq!(
        tilde["project"]["folder_display"], "~/proj-b",
        "Anzeigeform ~/ wird aufgeloest"
    );
    let tilde_id = tilde["project"]["id"].as_str().expect("id").to_owned();
    assert_eq!(
        status(post_json(
            &server,
            &cookie,
            &format!("/api/projects/{tilde_id}/delete"),
            json!({})
        )),
        200
    );
    let leer = json_antwort(neu("Ohne Ordner", "eye", Value::Null));
    let leer_id = leer["project"]["id"].as_str().expect("id").to_owned();
    assert!(
        leer["project"]["folder"].is_null(),
        "Projekte ohne Ordner sind erlaubt"
    );

    // ---- Metadaten: Titel, anheften, ungelesen, manuelle Zuordnung
    let meta = |id: &str, body: Value| {
        post_json(
            &server,
            &cookie,
            &format!("/api/conversations/{id}/meta"),
            body,
        )
    };
    assert_eq!(
        status(meta(
            A,
            json!({"title": "Mein eigener Name", "pinned": true, "unread": true})
        )),
        200
    );
    assert_eq!(status(meta(A, json!({"title": ""}))), 400);
    assert_eq!(
        status(meta(A, json!({"project": "p_ffffffffff"}))),
        400,
        "unbekanntes Projekt"
    );
    assert_eq!(status(meta(B, json!({"project": &leer_id}))), 200);
    assert_eq!(
        status(meta(
            "run_0000000000000000000000000000ffff",
            json!({"pinned": true})
        )),
        404
    );
    assert_eq!(status(meta("kaputt", json!({"pinned": true}))), 400);

    // ---- Archiv, Papierkorb, laufende Laeufe
    let aktion = |id: &str, was: &str| {
        post_json(
            &server,
            &cookie,
            &format!("/api/conversations/{id}/{was}"),
            json!({}),
        )
    };
    assert_eq!(
        status(aktion(C, "archive")),
        409,
        "laufende Gespraeche nicht archivieren"
    );
    assert_eq!(
        status(aktion(C, "trash")),
        409,
        "laufende Gespraeche nicht loeschen"
    );
    assert_eq!(status(aktion(A, "archive")), 200);
    assert_eq!(
        status(aktion(B, "purge")),
        409,
        "endgueltig nur aus dem Papierkorb"
    );
    assert_eq!(status(aktion(B, "trash")), 200);

    // ---- Neustart: alles bleibt, Ledger unveraendert
    server.stoppen();
    let (mut server, cookie) = start(&daten, &home);
    let nach = verwaltung(&server, &cookie);
    assert_eq!(nach["baseline"], anfang["baseline"], "Baseline bleibt");
    assert_eq!(nach["projects"].as_array().expect("Projekte").len(), 2);
    assert_eq!(nach["projects"][0]["name"], "Alpha", "Reihenfolge bleibt");
    assert_eq!(nach["projects"][0]["icon"], "git");
    assert_eq!(nach["projects"][1]["name"], "Ohne Ordner");
    let a = &nach["conversations"][A];
    assert_eq!(a["title"], "Mein eigener Name");
    assert_eq!(a["pinned"], true);
    assert_eq!(a["unread"], true);
    assert!(a["archived_at"].is_string());
    assert_eq!(nach["conversations"][B]["project"], json!(leer_id));
    assert!(nach["conversations"][B]["trashed_at"].is_string());
    assert!(
        home.join(".config/kalnor/projects.v1.json").is_file(),
        "Registry im Konfigurationsordner"
    );
    assert!(
        daten.join("gespraeche.v1.json").is_file(),
        "Metadaten im Datenordner"
    );
    assert_eq!(
        ledger_direkt(&daten)
            .ereignisse(&RunId::parse(B).expect("RunId"))
            .expect("Ereignisse")
            .len(),
        ereignisse_vorher,
        "das Ledger bleibt unberuehrt"
    );

    // ---- Wiederherstellen (Archiv und Papierkorb), Gelesen
    let aktion = |id: &str, was: &str| {
        post_json(
            &server,
            &cookie,
            &format!("/api/conversations/{id}/{was}"),
            json!({}),
        )
    };
    assert_eq!(status(aktion(A, "restore")), 200);
    assert_eq!(status(aktion(B, "restore")), 200);
    let nach = verwaltung(&server, &cookie);
    assert!(nach["conversations"][A].get("archived_at").is_none());
    assert!(nach["conversations"][B].get("trashed_at").is_none());
    let gelesen = post_json(
        &server,
        &cookie,
        &format!("/api/conversations/{A}/meta"),
        json!({"read": true}),
    );
    assert_eq!(status(gelesen), 200);
    let nach = verwaltung(&server, &cookie);
    assert!(nach["conversations"][A].get("unread").is_none());
    assert!(nach["conversations"][A]["read_at"].is_string());

    // ---- Projekt loeschen nimmt die Zuordnung zurueck, Gespraeche bleiben; Rueckgaengig
    let weg = json_antwort(post_json(
        &server,
        &cookie,
        &format!("/api/projects/{leer_id}/delete"),
        json!({}),
    ));
    assert_eq!(weg["assigned"], json!([B]));
    let nach = verwaltung(&server, &cookie);
    assert_eq!(nach["projects"].as_array().expect("Projekte").len(), 1);
    assert!(
        nach["conversations"][B].get("project").is_none(),
        "Zuordnung zurueckgenommen"
    );
    let zurueck = post_json(
        &server,
        &cookie,
        "/api/projects/restore",
        json!({"project": weg["project"], "index": weg["index"], "assigned": weg["assigned"]}),
    );
    assert_eq!(status(zurueck), 200);
    assert_eq!(
        verwaltung(&server, &cookie)["conversations"][B]["project"],
        json!(leer_id)
    );

    // ---- Projekt bearbeiten und verschieben
    let geaendert = json_antwort(post_json(
        &server,
        &cookie,
        &format!("/api/projects/{alpha_id}"),
        json!({"name": "Alpha 2", "icon": "route", "folder": null, "move": "down"}),
    ));
    assert_eq!(geaendert["project"]["name"], "Alpha 2");
    assert!(geaendert["project"]["folder"].is_null());
    assert_eq!(
        verwaltung(&server, &cookie)["projects"][1]["name"],
        "Alpha 2",
        "nach unten verschoben"
    );

    // ---- Endgueltig loeschen: Rohdaten, Bilder, Sitzungsdatei weg; Ledger und A bleiben
    assert_eq!(status(aktion(B, "trash")), 200);
    let entfernt = json_antwort(aktion(B, "purge"));
    assert_eq!(entfernt["removed"]["raw_files"], 1);
    assert_eq!(entfernt["removed"]["image_dirs"], 1);
    assert_eq!(entfernt["removed"]["session_files"], 1);
    assert!(!daten.join("roh").join(format!("{B}.provider.zst")).exists());
    assert!(!bilder_b.exists());
    assert!(
        !daten
            .join("sessions")
            .join(format!("{SESSION_B}.json"))
            .exists()
    );
    assert!(
        daten.join("roh").join(format!("{A}.provider.zst")).exists(),
        "andere Gespraeche unberuehrt"
    );
    assert_eq!(status(aktion(B, "purge")), 409, "nur einmal");
    assert_eq!(
        status(aktion(B, "restore")),
        409,
        "endgueltig gelöscht ist nicht wiederherstellbar"
    );
    assert_eq!(
        ledger_direkt(&daten)
            .ereignisse(&RunId::parse(B).expect("RunId"))
            .expect("Ereignisse")
            .len(),
        ereignisse_vorher,
        "Ledger-Ereignisse bleiben (Hash-Kette)"
    );
    server.stoppen();
    let (mut server, cookie) = start(&daten, &home);
    assert!(
        verwaltung(&server, &cookie)["conversations"][B]["purged_at"].is_string(),
        "Grabstein bleibt"
    );
    server.stoppen();
}

#[test]
fn verwaltung_verlangt_anmeldung_und_post_schutz() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let _wache = LaeufeWache::neu(&daten);
    let (mut server, cookie) = start(&daten, &home);
    assert_eq!(
        status(get(&server, "/api/verwaltung")),
        401,
        "ohne Anmeldung"
    );
    let ohne_origin = post_json_ohne_origin(&server, &cookie, "/api/projects");
    assert_ne!(status(ohne_origin), 200, "POST ohne Origin wird abgewiesen");
    assert!(
        !daten.join("gespraeche.v1.json").exists()
            || verwaltung(&server, &cookie)["projects"] == json!([])
    );
    server.stoppen();
}

/// Struktur der Verwaltung im Client: Menue als Popover mit Rollen, Dialoge mit Beschriftung,
/// Symbole aus dem vorhandenen Satz (auch als Template fuer `ikone()`), keine Inline-Styles,
/// keine HTML-Strings, nur `textContent`; der Block der Verwaltung beruehrt weder `innerHTML`
/// noch `.style`, ausser der einen sanktionierten Stelle.
#[test]
fn verwaltung_struktur_menue_dialoge_symbole() {
    let html = include_str!("../../src/web/index.html");
    let js = include_str!("../../src/web/app.js");
    let css = concat!(
        include_str!("../../src/web/css/tokens.css"),
        "\n",
        include_str!("../../src/web/css/themes.css"),
        "\n",
        include_str!("../../src/web/css/base.css"),
        "\n",
        include_str!("../../src/web/css/layout.css"),
        "\n",
        include_str!("../../src/web/css/components.css"),
        "\n",
        include_str!("../../src/web/css/views.css"),
    );
    assert!(html.contains("id=\"ctx-menue\" class=\"menue ctx-menue\" popover role=\"menu\""));
    for dialog in ["dlg-projekt", "dlg-endgueltig"] {
        let stelle = html
            .split(&format!("<dialog id=\"{dialog}\""))
            .nth(1)
            .and_then(|t| t.split("</dialog>").next())
            .unwrap_or_else(|| panic!("{dialog} fehlt"));
        assert!(
            stelle.contains("aria-labelledby"),
            "{dialog} ohne Titelbezug"
        );
        assert!(!stelle.contains(" style="), "{dialog}: style=");
    }
    // Symbole des Servers sind Icons im Sprite und im Template der Client-Icons
    let server_symbole = include_str!("../../src/web/verwaltung/mod.rs")
        .split("pub(super) const SYMBOLE: &[&str] = &[")
        .nth(1)
        .and_then(|t| t.split("];").next())
        .expect("SYMBOLE");
    for name in server_symbole
        .split(',')
        .map(|s| s.trim().trim_matches('"'))
        .filter(|s| !s.is_empty())
    {
        assert!(html.contains(&format!("id=\"i-{name}\"")), "Sprite: {name}");
        assert!(
            html.contains(&format!("data-ico=\"{name}\"")),
            "Template t-ikonen: {name}"
        );
        assert!(
            js.contains(&format!("\"{name}\"")),
            "Client-Vorgabe: {name}"
        );
    }
    for name in [
        "pin",
        "dots",
        "chevron-right",
        "check",
        "pen",
        "plus",
        "up",
        "down",
    ] {
        assert!(
            html.contains(&format!("data-ico=\"{name}\"")),
            "Template t-ikonen: {name}"
        );
    }
    let block = js
        .split("/* ---------- Verwaltung: Projekte, Metadaten, Archiv, Papierkorb ----------")
        .nth(1)
        .and_then(|t| {
            t.split("/* ---------- Verwaltung: Ende ---------- */")
                .next()
        })
        .expect("Verwaltungsblock");
    for verboten in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "setAttribute",
        "eval(",
        "localStorage",
    ] {
        assert!(
            !block.contains(verboten),
            "Verwaltungsblock enthaelt {verboten}"
        );
    }
    assert_eq!(
        block.matches(".style").count(),
        1,
        "nur menuePlatzieren greift auf .style zu"
    );
    assert!(block.contains(".role = ") && block.contains("\"menuitem\""));
    assert!(
        block.contains("Escape") && block.contains("Enter"),
        "Eingabe im Titel: Enter und Esc"
    );
    assert!(css.contains(".menue.ctx-menue") && css.contains("--menue-x"));
    // Glossar: Gespraech statt Chat/Session/Thread in den Menuetexten des Blocks
    for verboten in ["Chat ", "Session", "Thread"] {
        assert!(
            !block.contains(&format!("text: \"{verboten}")),
            "Glossar: {verboten}"
        );
    }
}

fn patch_json(server: &Server, cookie: &str, pfad: &str, koerper: Value) -> HttpResponse {
    let text = serde_json::to_string(&koerper).expect("JSON serialisieren");
    agent()
        .patch(server.pfad_url(pfad).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", cookie)
        .header("X-Kalnor", "1")
        .header("Origin", server.origin().as_str())
        .header("Content-Type", "application/json")
        .send(text.as_str())
        .expect("PATCH")
}

fn stub_claude_schreiben(pfad: &Path) {
    let skript = r#"#!/bin/sh
echo '{"type":"system","subtype":"init","cwd":"'"$(pwd)"'","session_id":"00000000-0000-4000-8000-000000000101","model":"claude-sonnet-4-6"}'
echo '{"type":"assistant","message":{"content":[{"type":"text","text":"Antwort ok"}]}}'
echo '{"type":"result","subtype":"success","session_id":"00000000-0000-4000-8000-000000000101","is_error":false}'
"#;
    fs::write(pfad, skript).expect("Stub schreiben");
    let mut perms = fs::metadata(pfad).expect("Meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(pfad, perms).expect("chmod");
}

#[test]
fn projekt_kontext_http_crud_patch_csrf_und_altbestand() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let _wache = LaeufeWache::neu(&daten);
    let proj_dir = home.join("proj-kontext");
    fs::create_dir_all(&proj_dir).expect("proj");

    // Altbestand ohne neue Felder muss sauber laden
    let konfig_dir = home.join(".config/kalnor");
    fs::create_dir_all(&konfig_dir).expect("konfig");
    fs::write(
        konfig_dir.join("projects.v1.json"),
        serde_json::to_string_pretty(&json!({
            "version": 1,
            "projects": [{
                "id": "p_1111111111",
                "name": "Altprojekt",
                "icon": "folder",
                "folder": proj_dir.to_str().expect("pfad")
            }]
        }))
        .expect("json"),
    )
    .expect("schreiben");

    let (mut server, cookie) = start(&daten, &home);
    let anfang = verwaltung(&server, &cookie);
    assert_eq!(anfang["projects"][0]["name"], "Altprojekt");
    assert!(anfang["projects"][0]["instructions"].is_null());
    assert_eq!(anfang["projects"][0]["default_mcp"], json!([]));
    assert_eq!(anfang["projects"][0]["pinned_notes"], json!([]));

    // Neues Projekt mit Kontextfeldern + Geheimnis anlegen
    let angelegt = json_antwort(post_json(
        &server,
        &cookie,
        "/api/projects",
        json!({
            "name": "NeuKontext",
            "icon": "git",
            "folder": proj_dir.to_str().expect("pfad"),
            "instructions": "Vermeide sk-ant-api03-1234567890abcdefghijklmnopqrstuvwxyz1234567890 im Code",
            "default_backend": "claude",
            "default_model": "claude-sonnet-4-6",
            "default_access": "write",
            "default_mcp": ["filesystem"],
            "pinned_notes": ["work/wissen/dev/regeln.md"]
        }),
    ));
    let pid = angelegt["project"]["id"].as_str().expect("id").to_owned();
    assert!(
        !angelegt["project"]["instructions"]
            .as_str()
            .expect("instr")
            .contains("sk-ant-api03-")
    );
    assert_eq!(angelegt["project"]["default_backend"], "claude");
    assert_eq!(angelegt["project"]["default_access"], "write");
    assert_eq!(
        angelegt["project"]["pinned_notes"],
        json!(["work/wissen/dev/regeln.md"])
    );

    // PATCH-Update funktioniert mit CSRF-Headern
    let aktualisiert = json_antwort(patch_json(
        &server,
        &cookie,
        &format!("/api/projects/{pid}"),
        json!({"default_access": "exec", "pinned_notes": ["public/kontext/basis.md"]}),
    ));
    assert_eq!(aktualisiert["project"]["default_access"], "exec");
    assert_eq!(
        aktualisiert["project"]["pinned_notes"],
        json!(["public/kontext/basis.md"])
    );

    // PATCH ohne Origin wird per CSRF-Schutz mit 403 abgelehnt
    let ohne_origin = agent()
        .patch(server.pfad_url(&format!("/api/projects/{pid}")).as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .header("Cookie", &cookie)
        .header("X-Kalnor", "1")
        .header("Content-Type", "application/json")
        .send(r#"{"default_access":"read"}"#)
        .expect("PATCH ohne Origin");
    assert_eq!(ohne_origin.status().as_u16(), 403);

    // Ungueltige Eingaben / Traversal -> 400
    for schlecht in [
        json!({"pinned_notes": ["../geheim.md"]}),
        json!({"pinned_notes": ["/etc/passwd"]}),
        json!({"default_backend": "gibt_es_nicht"}),
        json!({"default_access": "superadmin"}),
        json!({"instructions": "x".repeat(16 * 1024 + 1)}),
        json!({"unbekannt": 1}),
    ] {
        let antwort = patch_json(&server, &cookie, &format!("/api/projects/{pid}"), schlecht);
        assert_eq!(antwort.status().as_u16(), 400);
    }

    server.stoppen();
}

#[test]
fn projekt_kontext_wird_bei_post_api_runs_angewendet() {
    fn ledger_prompt(detail: &Value) -> &str {
        detail["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["type"] == "task_submitted")
            .unwrap()["payload"]["prompt"]
            .as_str()
            .unwrap()
    }

    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let _wache = LaeufeWache::neu(&daten);
    let proj_dir = home.join("proj-run");
    fs::create_dir_all(&proj_dir).expect("proj");
    let stub = home.join("fake-claude.sh");
    stub_claude_schreiben(&stub);

    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_OHNE_EXTERN_IMPORT", "1"),
            ("KALNOR_CLAUDE_BIN", stub.to_str().expect("stub")),
        ],
    );
    let cookie = anmelden(&server);

    let angelegt = json_antwort(post_json(
        &server,
        &cookie,
        "/api/projects",
        json!({
            "name": "RunProjekt",
            "icon": "git",
            "folder": proj_dir.to_str().expect("pfad"),
            "instructions": "Immer Deutsch und kein sk-ant-api03-1234567890abcdefghijklmnopqrstuvwxyz1234567890",
            "default_backend": "claude",
            "default_access": "write"
        }),
    ));
    let pid = angelegt["project"]["id"].as_str().expect("id").to_owned();

    // 1. Aufruf mit project_id ohne backend/cwd/access: Projekt-Defaults greifen
    let start1 = post_json(
        &server,
        &cookie,
        "/api/runs",
        json!({
            "project_id": pid,
            "prompt": "Analysiere das Projekt"
        }),
    );
    assert_eq!(start1.status().as_u16(), 202);
    let id1 = json_antwort(start1)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    assert_eq!(
        warte_auf_zustand(&server, &cookie, &id1, &["succeeded", "failed"]),
        "succeeded"
    );
    let detail1 = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{id1}")));
    assert_eq!(detail1["access"], "write");
    assert_eq!(detail1["task"], "Analysiere das Projekt");
    let task1 = ledger_prompt(&detail1);
    assert!(task1.contains("Analysiere das Projekt"));
    assert!(task1.contains("--- KALNOR-PROJEKT-KONTEXT ---"));
    assert!(task1.contains("Immer Deutsch"));
    assert!(!task1.contains("sk-ant-api03-"));

    // 2. Aufruf ueber Projekt-cwd mit explizitem access-Override: Override gewinnt, Instruktionen bleiben
    let start2 = post_json(
        &server,
        &cookie,
        "/api/runs",
        json!({
            "cwd": proj_dir.to_str().expect("pfad"),
            "access": "read",
            "prompt": "Nur lesen bitte"
        }),
    );
    assert_eq!(start2.status().as_u16(), 202);
    let id2 = json_antwort(start2)["run_id"]
        .as_str()
        .expect("run_id")
        .to_owned();
    assert_eq!(
        warte_auf_zustand(&server, &cookie, &id2, &["succeeded", "failed"]),
        "succeeded"
    );
    let detail2 = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{id2}")));
    assert_eq!(detail2["access"], "read");
    assert_eq!(detail2["task"], "Nur lesen bitte");
    assert!(ledger_prompt(&detail2).contains("--- KALNOR-PROJEKT-KONTEXT ---"));

    // Unbekannte project_id -> 400
    let ungueltig = post_json(
        &server,
        &cookie,
        "/api/runs",
        json!({"project_id": "p_ffffffffff", "prompt": "hi"}),
    );
    assert_eq!(ungueltig.status().as_u16(), 400);

    server.stoppen();
}

#[test]
fn gespraechs_verzweigung_fork_und_branches_http() {
    let (_verzeichnis, daten, cwd, home) = neues_umfeld();
    let _wache = LaeufeWache::neu(&daten);
    let stub = home.join("fake-claude-fork.sh");
    stub_claude_schreiben(&stub);

    let mut server = server_starten(
        &daten,
        &home,
        &[
            ("KALNOR_WEB_TEST_OHNE_EXTERN_IMPORT", "1"),
            ("KALNOR_CLAUDE_BIN", stub.to_str().expect("stub")),
        ],
    );
    let cookie = anmelden(&server);

    // R1 starten
    let r1_resp = post_json(
        &server,
        &cookie,
        "/api/runs",
        json!({"backend": "claude", "cwd": cwd.to_str().expect("cwd"), "prompt": "Startfrage R1"}),
    );
    assert_eq!(r1_resp.status().as_u16(), 202);
    let r1 = json_antwort(r1_resp)["run_id"]
        .as_str()
        .expect("r1")
        .to_owned();
    assert_eq!(
        warte_auf_zustand(&server, &cookie, &r1, &["succeeded", "failed"]),
        "succeeded"
    );

    // R2a als normaler Folgeauftrag ab R1
    let r2a_resp = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{r1}/follow-up"),
        json!({"prompt": "Erster Zweig R2a"}),
    );
    assert_eq!(r2a_resp.status().as_u16(), 202);
    let r2a = json_antwort(r2a_resp)["run_id"]
        .as_str()
        .expect("r2a")
        .to_owned();
    assert_eq!(
        warte_auf_zustand(&server, &cookie, &r2a, &["succeeded", "failed"]),
        "succeeded"
    );

    // CSRF 403 ohne Origin auf /fork
    assert_eq!(
        post_json_ohne_origin(&server, &cookie, &format!("/api/runs/{r2a}/fork"))
            .status()
            .as_u16(),
        403
    );

    // deny_unknown_fields -> 400
    assert_eq!(
        post_json(
            &server,
            &cookie,
            &format!("/api/runs/{r2a}/fork"),
            json!({"prompt": "x", "unbekanntes_feld": true}),
        )
        .status()
        .as_u16(),
        400
    );

    // Edit & Fork ab demselben Vorgaenger (parent_run_id von R2a == R1)
    let r2b_resp = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{r2a}/fork"),
        json!({"prompt": "Zweiter Zweig R2b"}),
    );
    assert_eq!(r2b_resp.status().as_u16(), 202);
    let r2b_json = json_antwort(r2b_resp);
    assert_eq!(r2b_json["parent_run_id"], r1);
    let r2b = r2b_json["run_id"].as_str().expect("r2b").to_owned();
    assert_eq!(
        warte_auf_zustand(&server, &cookie, &r2b, &["succeeded", "failed"]),
        "succeeded"
    );

    // GET /api/runs/{r1}: standardmaessig juengster Zweig + branches-Liste
    let detail_std = json_antwort(get_cookie(&server, &cookie, &format!("/api/runs/{r1}")));
    assert_eq!(detail_std["conversation"], json!([r1, r2b]));
    let branches = detail_std["branches"].as_array().expect("branches");
    assert_eq!(branches.len(), 2);
    assert_eq!(branches[0]["parent_run_id"], r1);
    assert_eq!(branches[0]["run_id"], r2a);
    assert_eq!(branches[0]["index"], 1);
    assert_eq!(branches[0]["total"], 2);
    assert!(
        branches[0]["created_at"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert_eq!(branches[1]["run_id"], r2b);
    assert_eq!(branches[1]["index"], 2);
    assert_eq!(branches[1]["total"], 2);

    // Gezieltes Oeffnen des aelteren Zweigs via ?branch=r2a
    let detail_a = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{r1}?branch={r2a}"),
    ));
    assert_eq!(detail_a["conversation"], json!([r1, r2a]));

    // Ungueltige branch-ID -> 400
    assert_eq!(
        get_cookie(&server, &cookie, &format!("/api/runs/{r1}?branch=kaputt"))
            .status()
            .as_u16(),
        400
    );

    // Fork ab R2a selbst (from_here: true)
    let r3a_resp = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{r2a}/fork"),
        json!({"prompt": "Kind auf Zweig A", "from_here": true}),
    );
    assert_eq!(r3a_resp.status().as_u16(), 202);
    let r3a_json = json_antwort(r3a_resp);
    assert_eq!(r3a_json["parent_run_id"], r2a);
    let r3a = r3a_json["run_id"].as_str().expect("r3a").to_owned();
    assert_eq!(
        warte_auf_zustand(&server, &cookie, &r3a, &["succeeded", "failed"]),
        "succeeded"
    );

    let detail_a2 = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{r1}?branch={r2a}"),
    ));
    assert_eq!(detail_a2["conversation"], json!([r1, r2a, r3a]));
    let detail_b2 = json_antwort(get_cookie(
        &server,
        &cookie,
        &format!("/api/runs/{r1}?branch={r2b}"),
    ));
    assert_eq!(detail_b2["conversation"], json!([r1, r2b]));

    // Fork mit from_here: true auf laufendem Lauf -> 409 Conflict
    lauf_anlegen(&daten, C, "running", &cwd, None);
    let konflikt = post_json(
        &server,
        &cookie,
        &format!("/api/runs/{C}/fork"),
        json!({"prompt": "Darf nicht starten", "from_here": true}),
    );
    assert_eq!(konflikt.status().as_u16(), 409);

    server.stoppen();
}

#[test]
fn inbox_http_auth_sortierung_pending_apply_und_leerer_zustand() {
    let (_verzeichnis, daten, _cwd, home) = neues_umfeld();
    let _wache = LaeufeWache::neu(&daten);
    let proj_dir = home.join("inbox-proj");
    fs::create_dir_all(&proj_dir).expect("proj");
    fs::write(proj_dir.join("datei.txt"), "alt\n").expect("basisdatei");

    let (mut server, cookie) = start(&daten, &home);

    // 1. Ohne Cookie -> 401 Unauthorized
    let ohne_cookie = agent()
        .get(server.pfad_url("/api/inbox").as_str())
        .header("Host", &format!("kalnor.localhost:{}", server.port))
        .call()
        .expect("GET /api/inbox ohne Cookie");
    assert_eq!(ohne_cookie.status().as_u16(), 401);

    // 2. Leerer Zustand -> count 0, items []
    let leer = json_antwort(get_cookie(&server, &cookie, "/api/inbox"));
    assert_eq!(leer, json!({"count": 0, "items": []}));

    // 3. Alle 4 Handlungsbedarfe + auszuschliessende Faelle anlegen
    let r_wait = "run_000000000000000000000000000000d1";
    let r_plan = "run_000000000000000000000000000000d2";
    let r_apply = "run_000000000000000000000000000000d3";
    let r_fail = "run_000000000000000000000000000000d4";
    let r_fail_archiv = "run_000000000000000000000000000000d5";
    let sess_apply = "sess_dddddddddddddddddddddddddddddddd";

    // Arbeitskopie mit offener Aenderung anlegen
    let ak = kalnor_workcopy::Arbeitskopie::anlegen(&daten, sess_apply, &proj_dir)
        .expect("Arbeitskopie");
    fs::write(ak.oben().join("neu.txt"), "aenderung\n").expect("aenderung");

    let jetzt_ts = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .expect("ts");
    let speicher = ledger_direkt(&daten);
    for (id, zustand, session, prompt, frisch) in [
        (
            r_wait,
            "waiting_input",
            None,
            "Braucht Freigabe mit sk-ant-api03-1234567890abcdefghijklmnopqrstuvwxyz1234567890",
            false,
        ),
        (
            r_plan,
            "waiting_plan_approval",
            None,
            "Kette am Plan-Gate",
            false,
        ),
        (
            r_apply,
            "succeeded",
            Some(sess_apply),
            "Offene Arbeitskopie",
            false,
        ),
        (r_fail, "failed", None, "Kuerzlich fehlgeschlagen", true),
        (r_fail_archiv, "failed", None, "Archivierter Fehler", true),
    ] {
        let rid = RunId::parse(id).expect("RunId");
        speicher.anlegen(&rid).expect("anlegen");
        lauf_in_zustand(&speicher, &rid, zustand);
        run_started_anhaengen(&speicher, &rid, "deepseek", session, None, &proj_dir);
        if frisch {
            speicher
                .anhaengen(
                    &rid,
                    &kalnor_protocol::NeuesEreignis {
                        schema_version: 0,
                        ts: jetzt_ts.clone(),
                        actor_id: "runner".to_owned(),
                        payload: Payload::TaskSubmitted(AuftragEingereicht {
                            prompt: prompt.to_owned(),
                            parent_run_id: None,
                            access: None,
                        }),
                    },
                )
                .expect("task_submitted");
        } else {
            task_submitted_anhaengen(&speicher, &rid, prompt, None);
        }
    }
    drop(speicher);

    // Einen Fehler archivieren -> darf nicht in Inbox auftauchen
    assert_eq!(
        status(post_json(
            &server,
            &cookie,
            &format!("/api/conversations/{r_fail_archiv}/archive"),
            json!({})
        )),
        200
    );

    let gefuellt = json_antwort(get_cookie(&server, &cookie, "/api/inbox"));
    assert_eq!(gefuellt["count"], 4);
    let items = gefuellt["items"].as_array().expect("items");
    let arten: Vec<&str> = items
        .iter()
        .map(|i| i["kind"].as_str().expect("kind"))
        .collect();
    assert_eq!(
        arten,
        vec![
            "waiting_input",
            "waiting_plan_approval",
            "pending_apply",
            "failed"
        ]
    );
    assert_eq!(items[0]["run_id"], r_wait);
    assert!(
        !items[0]["title"]
            .as_str()
            .expect("title")
            .contains("sk-ant-api03-"),
        "Geheimnis muss in /api/inbox gefiltert sein"
    );
    assert_eq!(items[1]["run_id"], r_plan);
    assert_eq!(items[2]["run_id"], r_apply);
    assert!(
        items[2]["detail"]
            .as_str()
            .expect("detail")
            .contains("pending change")
    );
    assert_eq!(items[3]["run_id"], r_fail);
    assert_eq!(items[0]["project"], "inbox-proj");

    server.stoppen();
}
