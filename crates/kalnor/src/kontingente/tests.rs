//! Unit-Tests fuer Kontingent-Abfragen und Proben.

use super::balance::*;

use super::{
    BackendKontingent, KontingenteSnapshot, LADEN_OBERGRENZE, REQUEST_TIMEOUT,
    aktualisiere_snapshot, unix_now,
};
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

#[test]
fn guthabenart_kommt_aus_der_registry() {
    assert_eq!(super::balance_art("deepseek"), Some("deepseek"));
    assert_eq!(super::balance_art("kimi"), Some("kimi"));
    // anthropic-api ist eingetragen, hat aber `balance: null`.
    assert_eq!(super::balance_art("anthropic-api"), None);
    assert_eq!(super::balance_art("codex"), None);
    assert_eq!(
        super::backend_namen(),
        ["deepseek", "kimi", "codex", "claude", "agy", "local"]
    );
}

#[test]
fn unbekannte_guthabenart_nimmt_nie_den_kimi_pfad() {
    let werte = json!({"available_balance": 5_000_000_u64});
    assert_eq!(super::balance::balance_status("kimi", &werte), "ok");
    assert_eq!(super::balance::balance_status("neu", &werte), "unknown");
    assert_eq!(super::balance::balance_status("", &werte), "unknown");
    assert!(super::fetch_balance("anthropic-api").is_err());
}

#[test]
fn laden_obergrenze_deckt_die_abfragen_nacheinander() {
    // laden fragt deepseek, kimi, fal, tripo3d, codex und agy nacheinander; jede darf ihre Frist ausreizen.
    let nacheinander = REQUEST_TIMEOUT * 4
        + crate::kontingente_codex::FRIST
        + crate::einstellungen::sonde::Sondenart::AgyUsage.frist();
    assert!(LADEN_OBERGRENZE > nacheinander, "{LADEN_OBERGRENZE:?}");
}

#[test]
fn kimi_balance_nutzt_users_me_balance_und_gibt_keinen_key_aus() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("fake listener");
    let address = listener.local_addr().expect("fake address");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("fake request");
        let mut request = [0_u8; 4096];
        let read = stream.read(&mut request).expect("request read");
        let request = String::from_utf8_lossy(&request[..read]);
        assert!(request.starts_with("GET /v1/users/me/balance HTTP/1.1"));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer fake-secret")
        );
        let body = r#"{"data":{"available_balance":2.5,"voucher_balance":1,"cash_balance":1.5}}"#;
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).expect("response");
    });
    let result = fetch_balance_at(
        "kimi",
        "kimi",
        &format!("http://{address}/v1"),
        "/users/me/balance",
        "fake-secret",
    )
    .expect("quota response");
    server.join().expect("fake server");
    assert_eq!(result.values["available_balance"], 2_500_000);
    assert_eq!(result.status, "ok");
    assert!(
        !serde_json::to_string(&result)
            .expect("serialize")
            .contains("fake-secret")
    );
}

/// Antwortet auf genau eine Anfrage mit `status` und `body`.
fn fake_einmal(status: u16, body: &'static str) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("fake listener");
    let base = format!("http://{}/v1", listener.local_addr().expect("address"));
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("fake request");
        let mut puffer = [0_u8; 4096];
        let _ = stream.read(&mut puffer);
        write!(
            stream,
            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .expect("response");
    });
    (base, handle)
}

#[test]
fn probe_unterscheidet_status_netz_und_antwort_mit_fehlerklasse() {
    use super::ProbeKategorie;
    use super::balance::{BalanceFehler, fetch_balance_typisiert};
    use super::probe::probe_aus_fehler;
    use kalnor_protocol::FehlerKlasse;
    let profil = crate::backend::Backend::anbieter("kimi")
        .expect("kimi")
        .anbieter_profil(String::new())
        .expect("Profil");
    for (status, kategorie, klasse) in [
        (401, ProbeKategorie::KeyRejected, FehlerKlasse::Auth),
        (403, ProbeKategorie::KeyRejected, FehlerKlasse::Auth),
        (429, ProbeKategorie::RateLimited, FehlerKlasse::RateLimited),
        (500, ProbeKategorie::ProviderError, FehlerKlasse::Overloaded),
        (503, ProbeKategorie::ProviderError, FehlerKlasse::Overloaded),
        (
            400,
            ProbeKategorie::ProviderError,
            FehlerKlasse::InvalidRequest,
        ),
    ] {
        let (base, server) = fake_einmal(status, "{}");
        let fehler = fetch_balance_typisiert("kimi", "kimi", &base, "/users/me/balance", "k")
            .expect_err("Fehlerstatus");
        server.join().expect("fake server");
        assert_eq!(fehler, BalanceFehler::Status(status));
        assert_eq!(
            probe_aus_fehler(&profil, fehler),
            (kategorie, Some(status), klasse),
            "{status}"
        );
    }
    // 200, aber kein JSON beziehungsweise nicht im erwarteten Aufbau.
    for body in ["kein json", "{}"] {
        let (base, server) = fake_einmal(200, body);
        let fehler = fetch_balance_typisiert("kimi", "kimi", &base, "/users/me/balance", "k")
            .expect_err("Antwort");
        server.join().expect("fake server");
        assert_eq!(
            probe_aus_fehler(&profil, fehler).0,
            ProbeKategorie::InvalidResponse
        );
    }
    // Nichts lauscht.
    let tot = TcpListener::bind("127.0.0.1:0").expect("port");
    let base = format!("http://{}/v1", tot.local_addr().expect("addr"));
    drop(tot);
    let fehler =
        fetch_balance_typisiert("kimi", "kimi", &base, "/users/me/balance", "k").expect_err("Netz");
    assert_eq!(fehler, BalanceFehler::Netz);
    assert_eq!(
        probe_aus_fehler(&profil, fehler).0,
        ProbeKategorie::NetworkError
    );
}

#[test]
fn fehlgeschlagene_probe_traegt_nur_die_kategorie_in_der_quelle() {
    use super::probe::probe_beobachtung;
    use super::{ProbeErgebnis, ProbeKategorie, probe_kategorie_aus_quelle};
    let ergebnis = ProbeErgebnis {
        backend: "kimi".to_owned(),
        kategorie: ProbeKategorie::KeyRejected,
        http_status: Some(401),
        fehlerklasse: Some(kalnor_protocol::FehlerKlasse::Auth),
    };
    let beob = probe_beobachtung("kimi", &ergebnis, "balance");
    assert_eq!(beob.values, json!({}));
    assert_eq!(
        probe_kategorie_aus_quelle(&beob.source),
        Some("key_rejected")
    );
    assert_eq!(probe_kategorie_aus_quelle("claude_statusline"), None);
    assert_eq!(probe_kategorie_aus_quelle("settings_check:"), None);
}

fn codex(values: serde_json::Value) -> KontingenteSnapshot {
    let mut snapshot = super::leer();
    snapshot.backends = vec![BackendKontingent {
        backend: "codex".to_owned(),
        status: "ok".to_owned(),
        kind: "window".to_owned(),
        values,
        source: "codex_session".to_owned(),
        observed_at: Some(unix_now()),
        age_seconds: None,
        error: None,
    }];
    snapshot
}

#[test]
fn volles_codex_fenster_ist_erschoepft_bis_zum_reset() {
    let now = unix_now();
    let voll = codex(json!({"primary": {"used_per_mille": 1000, "resets_at": now + 600}}));
    assert_eq!(aktualisiere_snapshot(voll).backends[0].status, "exhausted");
    let alt = codex(json!({"primary": {"used_per_mille": 1000, "resets_at": now - 1}}));
    assert_eq!(aktualisiere_snapshot(alt).backends[0].status, "ok");
    let knapp = codex(json!({"secondary": {"used_per_mille": 850, "resets_at": now + 600}}));
    assert_eq!(aktualisiere_snapshot(knapp).backends[0].status, "low");
    // Beim Abruf als "low" eingestuft, inzwischen ist das Fenster zurueckgesetzt.
    let mut veraltet = codex(json!({"primary": {"used_per_mille": 1000, "resets_at": now - 1}}));
    veraltet.backends[0].status = "low".to_owned();
    assert_eq!(aktualisiere_snapshot(veraltet).backends[0].status, "ok");
}

#[test]
fn statuszeile_schreibt_hoechstens_einmal_je_minute_und_scheitert_nie() {
    let dir = std::env::temp_dir().join(format!("kalnor-statusline-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let eingabe = r#"{"model":{"display_name":"Opus"},"rate_limits":{"five_hour":{"used_percentage":12.4,"resets_at":1900000000},"seven_day":{"used_percentage":40,"resets_at":1900100000}}}"#;
    assert_eq!(
        super::statuszeile(eingabe, Some(&dir)),
        "Opus | 5 h 12 % | Woche 40 %"
    );
    assert_eq!(
        super::statuszeile(eingabe, Some(&dir)),
        "Opus | 5 h 12 % | Woche 40 %"
    );
    let ledger = kalnor_ledger::SqliteLedger::oeffnen(dir.join("ledger.sqlite")).unwrap();
    let anzahl: usize = {
        use kalnor_ledger::EventStore;
        ledger
            .lauf_ids()
            .unwrap()
            .iter()
            .map(|id| ledger.ereignisse(id).unwrap().len())
            .sum()
    };
    assert_eq!(anzahl, 1);
    // Nur die Claude-Quelle: `laden` fragt auch codex, Anbieter und lokale Server ab.
    let claude = super::Kontingente::neu(dir.clone())
        .claude_snapshot(&ledger)
        .unwrap();
    assert_eq!(claude.source, "claude_statusline");
    assert_eq!(claude.values["windows"].as_array().unwrap().len(), 2);
    // Fehlendes Feld, kaputtes JSON, kein Datenverzeichnis: trotzdem eine Zeile.
    assert_eq!(
        super::statuszeile(r#"{"model":{"display_name":"Sonnet"}}"#, None),
        "Sonnet"
    );
    assert_eq!(super::statuszeile("kein json", None), "Claude");
    let _ = std::fs::remove_dir_all(&dir);
}

fn fake_service(
    expected_path: &'static str,
    expected_auth: &'static str,
    status: u16,
    body: String,
) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("fake listener");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("fake request");
        let mut puffer = [0_u8; 4096];
        let read = stream.read(&mut puffer).expect("request read");
        let req = String::from_utf8_lossy(&puffer[..read]);
        assert!(
            req.starts_with(&format!("GET {expected_path} HTTP/1.1")),
            "{req}"
        );
        assert!(
            req.to_ascii_lowercase()
                .contains(&expected_auth.to_ascii_lowercase()),
            "{req}"
        );
        write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("response");
    });
    (base, handle)
}

#[test]
fn fal_balance_faelle_und_schluesselschutz() {
    use kalnor_protocol::ereignis::QuotaArt;
    for (body, status_soll, mikro_soll, avail_soll) in [
        (
            r#"{"credits":{"current_balance":12.5,"currency":"USD"}}"#,
            "ok",
            12_500_000_u64,
            true,
        ),
        (
            r#"{"credits":{"current_balance":"0.50","currency":"USD"}}"#,
            "low",
            500_000_u64,
            true,
        ),
        (
            r#"{"credits":{"current_balance":0,"currency":"USD"}}"#,
            "empty",
            0_u64,
            false,
        ),
    ] {
        let (base, server) = fake_service(
            "/v1/account/billing?expand=credits",
            "authorization: key fal-fake-key",
            200,
            body.to_owned(),
        );
        let res =
            super::balance::fetch_service_balance_at("fal", &base, "fal-fake-key").expect("ok");
        server.join().expect("server");
        assert_eq!(res.status, status_soll);
        assert_eq!(res.values["currency"], "USD");
        assert_eq!(res.values["available_balance"], mikro_soll);
        assert_eq!(res.values["is_available"], avail_soll);
        assert_eq!(
            super::status_aus_beobachtung("fal", QuotaArt::Balance, &res.values, 1),
            status_soll
        );
        assert!(
            !serde_json::to_string(&res)
                .unwrap()
                .contains("fal-fake-key")
        );
    }

    let (base, server) = fake_service(
        "/v1/account/billing?expand=credits",
        "authorization: key fal-fake-key",
        403,
        r#"{"error":"forbidden"}"#.to_owned(),
    );
    let err = super::balance::fetch_service_balance_at("fal", &base, "fal-fake-key").unwrap_err();
    server.join().expect("server");
    assert!(
        err.contains("403") && err.contains("/v1/account/billing"),
        "{err}"
    );
    assert!(!err.contains("fal-fake-key"));
}

#[test]
fn tripo3d_balance_credits_usd_und_fehler() {
    use kalnor_protocol::ereignis::QuotaArt;
    for (balance, status_soll, balance_text, avail_soll) in [
        ("10000", "ok", "10000", true),
        ("99", "low", "99", true),
        ("0", "empty", "0", false),
    ] {
        let body = format!(r#"{{"code":0,"data":{{"balance":{balance},"frozen":0}}}}"#);
        let (base, server) = fake_service(
            "/v3/account/balance",
            "authorization: bearer tripo-fake-key",
            200,
            body,
        );
        let res = super::balance::fetch_service_balance_at("tripo3d", &base, "tripo-fake-key")
            .expect("ok");
        server.join().expect("server");
        assert_eq!(res.status, status_soll);
        assert_eq!(res.values["credits"]["balance"], balance_text);
        assert_eq!(res.values["credits"]["has_credits"], avail_soll);
        assert_eq!(res.values["is_available"], avail_soll);
        assert_eq!(
            super::status_aus_beobachtung("tripo3d", QuotaArt::Balance, &res.values, 1),
            status_soll
        );
        assert!(
            !serde_json::to_string(&res)
                .unwrap()
                .contains("tripo-fake-key")
        );
    }

    // Beispiel der Tripo-Abrechnungsseite.
    let (base, server) = fake_service(
        "/v3/account/balance",
        "authorization: bearer tripo-fake-key",
        200,
        r#"{"code":0,"data":{"balance":720,"frozen":0,"currency":"USD"}}"#.to_owned(),
    );
    let res = super::balance::fetch_service_balance_at("tripo3d", &base, "tripo-fake-key")
        .expect("Saldo");
    server.join().expect("server");
    assert_eq!(res.values["available_balance"], 7_200_000);
    assert_eq!(res.values["currency"], "USD");

    // API-Fehler code != 0
    let (base, server) = fake_service(
        "/v3/account/balance",
        "authorization: bearer tripo-fake-key",
        200,
        r#"{"code":1004,"message":"invalid"}"#.to_owned(),
    );
    let err =
        super::balance::fetch_service_balance_at("tripo3d", &base, "tripo-fake-key").unwrap_err();
    server.join().expect("server");
    assert!(err.contains("1004"), "{err}");
}

#[test]
fn uebergrosse_guthabenwerte_werden_abgelehnt() {
    let (base, server) = fake_service(
        "/v1/account/billing?expand=credits",
        "authorization: key fal-fake-key",
        200,
        r#"{"credits":{"current_balance":1e305,"currency":"USD"}}"#.to_owned(),
    );
    let err = super::balance::fetch_service_balance_at("fal", &base, "fal-fake-key").unwrap_err();
    server.join().expect("server");
    assert_eq!(err, "Balance-Antwort ungueltig");

    let (base, server) = fake_service(
        "/v3/account/balance",
        "authorization: bearer tripo-fake-key",
        200,
        r#"{"code":0,"data":{"balance":1e20,"frozen":0}}"#.to_owned(),
    );
    let err =
        super::balance::fetch_service_balance_at("tripo3d", &base, "tripo-fake-key").unwrap_err();
    server.join().expect("server");
    assert_eq!(err, "Balance-Antwort ungueltig");
}

#[test]
fn parse_agy_usage_stream_parst_reale_antigravity_ausgabe() {
    let stream = concat!(
        "noise line before json\n",
        r#"{"event":"session_start","session":"abc"}"#,
        "\n",
        r#"{"event":"command_result","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.37352970242500305,"reset_time":"2026-12-08T09:01:39Z"},{"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.7381893396377563,"reset_time":"2026-12-03T17:35:31Z"}]},{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"},{"id":"3p-5h","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}]}]}}}"#,
        "\n"
    );
    let values = super::parse_agy_usage_stream(stream).expect("valid agy usage stream");
    let buckets = values["buckets"].as_array().expect("buckets array");
    assert_eq!(buckets.len(), 2);

    assert_eq!(buckets[0]["id"], "gemini");
    assert_eq!(buckets[0]["name"], "Gemini Models");
    assert_eq!(buckets[0]["primary"]["used_per_mille"], 262);
    assert_eq!(buckets[0]["primary"]["window_minutes"], 300);
    assert!(buckets[0]["primary"]["resets_at"].is_u64());
    assert_eq!(buckets[0]["secondary"]["used_per_mille"], 626);
    assert_eq!(buckets[0]["secondary"]["window_minutes"], 10080);
    assert!(buckets[0]["secondary"]["resets_at"].is_u64());

    assert_eq!(buckets[1]["id"], "3p");
    assert_eq!(buckets[1]["name"], "Claude and GPT models");
    assert_eq!(buckets[1]["primary"]["used_per_mille"], 0);
    assert_eq!(buckets[1]["primary"]["window_minutes"], 300);
    assert!(
        buckets[1]["primary"].get("resets_at").is_none(),
        "Epoch-0 darf nicht als resets_at gespeichert werden"
    );
    assert_eq!(buckets[1]["secondary"]["used_per_mille"], 0);
    assert_eq!(buckets[1]["secondary"]["window_minutes"], 10080);
    assert!(buckets[1]["secondary"].get("resets_at").is_none());

    assert_eq!(super::agy_status_aus_werten(&values), "ok");
}

#[test]
fn parse_agy_usage_stream_lehnt_ungueltige_und_leere_eingaben_ab() {
    assert!(super::parse_agy_usage_stream("").is_none());
    assert!(super::parse_agy_usage_stream("not json\n{\"event\":\"other\"}\n").is_none());
    assert!(
        super::parse_agy_usage_stream(
            r#"{"event":"command_result","command":{"name":"usage","data":{"groups":[]}}}"#
        )
        .is_none()
    );
    assert!(
            super::parse_agy_usage_stream(
                r#"{"event":"command_result","command":{"name":"usage","data":{"groups":[{"name":"Broken","buckets":[{"id":"x-5h","window":"5h"}]}]}}}"#
            )
            .is_none()
        );

    let grenzen = r#"{"event":"command_result","command":{"name":"usage","data":{"groups":[{"name":"Bounds","buckets":[{"id":"b-5h","window":"5h","remaining_fraction":0.0},{"id":"b-weekly","window":"weekly","remaining_fraction":-0.5}]}]}}}"#;
    let parsed = super::parse_agy_usage_stream(grenzen).expect("clamped bounds");
    assert_eq!(parsed["buckets"][0]["primary"]["used_per_mille"], 1000);
    assert_eq!(parsed["buckets"][0]["secondary"]["used_per_mille"], 1000);
    assert_eq!(super::agy_status_aus_werten(&parsed), "exhausted");

    let ueber_eins = r#"{"event":"command_result","command":{"name":"usage","data":{"groups":[{"name":"Over","buckets":[{"id":"o-5h","window":"5h","remaining_fraction":1.5}]}]}}}"#;
    let parsed_over = super::parse_agy_usage_stream(ueber_eins).expect("clamped > 1");
    assert_eq!(parsed_over["buckets"][0]["primary"]["used_per_mille"], 0);
    assert_eq!(super::agy_status_aus_werten(&parsed_over), "ok");
}

#[test]
fn parse_claude_auth_status_prueft_logged_in() {
    assert_eq!(
        super::probe::parse_claude_auth_status(r#"{"loggedIn":true,"email":"a@b"}"#),
        Some(true)
    );
    assert_eq!(
        super::probe::parse_claude_auth_status(r#"{"loggedIn":false}"#),
        Some(false)
    );
    assert_eq!(super::probe::parse_claude_auth_status(""), None);
    assert_eq!(super::probe::parse_claude_auth_status("ungueltig"), None);
}

#[test]
fn claude_probe_beobachtung_ist_schema_konform() {
    let dir = tempfile::tempdir().unwrap();
    let item = BackendKontingent {
        backend: "claude".to_owned(),
        status: "ok".to_owned(),
        kind: "window".to_owned(),
        values: json!({"is_available": true}),
        source: "claude_auth_status".to_owned(),
        observed_at: Some(unix_now()),
        age_seconds: Some(0),
        error: None,
    };
    super::probe::probe_speichern(dir.path(), &item).expect("claude_auth_status schema-konform");
}
