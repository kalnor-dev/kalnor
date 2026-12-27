//! Security middleware, body limits, CSP/response headers, and JSON error helpers.

use super::*;

pub(super) async fn schutz(
    State(zustand): State<AppState>,
    anfrage: Request,
    next: Next,
) -> Response {
    let pfad = anfrage.uri().path().to_owned();
    if !host_ok(&zustand, &anfrage) {
        audit_abgewiesen(
            &zustand,
            StatusCode::MISDIRECTED_REQUEST,
            "Invalid Host header",
            &pfad,
        );
        return abweisung_haupt(&zustand, StatusCode::MISDIRECTED_REQUEST, MELDUNG_HOST);
    }

    let mut erneuern: Option<(String, u64)> = None;
    if anfrage.uri().path() != "/login" {
        let sitzung = anfrage
            .headers()
            .get(header::COOKIE)
            .and_then(|wert| wert.to_str().ok())
            .and_then(|cookie| sitzung_aus_cookie(cookie, zustand.port))
            .map(str::to_owned);
        let (ok, neue_max_age) = sitzung.as_deref().map_or((false, None), |wert| {
            zustand.sitzungen.pruefen_und_verlaengern(wert)
        });
        if !ok {
            audit_abgewiesen(&zustand, StatusCode::UNAUTHORIZED, "Not signed in", &pfad);
            return abweisung_haupt(&zustand, StatusCode::UNAUTHORIZED, MELDUNG_NICHT_ANGEMELDET);
        }
        if let (Some(wert), Some(max_age)) = (sitzung, neue_max_age)
            && pfad != "/logout"
            && max_age > 0
        {
            erneuern = Some((wert, max_age));
        }
    }

    if matches!(
        anfrage.method(),
        &Method::POST | &Method::PATCH | &Method::DELETE
    ) && (!x_kalnor_ok(&anfrage) || !origin_ok(&zustand, &anfrage))
    {
        audit_abgewiesen(
            &zustand,
            StatusCode::FORBIDDEN,
            "Missing X-Kalnor header or disallowed Origin",
            &pfad,
        );
        return abweisung_haupt(&zustand, StatusCode::FORBIDDEN, MELDUNG_ABGELEHNT);
    }

    let anfrage = match pruefe_und_begrenze_body(&zustand, anfrage, &pfad).await {
        Ok(anfrage) => anfrage,
        Err(antwort) => return *antwort,
    };

    let anzeige_filtern = anfrage.method() == Method::GET && anzeige_wird_gefiltert(&pfad);
    let mut antwort = next.run(anfrage).await;
    if anzeige_filtern {
        antwort = anzeige_filtern_antwort(antwort).await;
    }
    if let Some((sitzung, max_age)) = erneuern
        && !antwort.headers().contains_key(header::SET_COOKIE)
        && let Ok(wert) = HeaderValue::from_str(&sitzungs_cookie(zustand.port, &sitzung, max_age))
    {
        antwort.headers_mut().insert(header::SET_COOKIE, wert);
    }
    setze_sicherheits_header_haupt(antwort.headers_mut(), zustand.vorschau_port);
    antwort
}

/// Pfade, deren Antworttext Modelltext oder Werkzeugausgaben zeigt und vor der
/// Anzeige durch den Geheimnisfilter laeuft (auch fuer Altbestand im Ledger).
/// Bewusst nicht dabei: Projektdateien, Diffs, Ergebnis-Downloads und
/// Codebloecke; sie bleiben bytegenau, damit Hashes und `apply` stimmen.
pub(super) fn anzeige_wird_gefiltert(pfad: &str) -> bool {
    let teile: Vec<&str> = pfad.trim_matches('/').split('/').collect();
    matches!(
        teile.as_slice(),
        ["api", "runs"]
            | ["api", "inbox"]
            | ["api", "runs", _, "answer"]
            | ["api", "runs", _, "export"]
            | ["api", "runs", _, "btw"]
            | ["api", "runs", _, "rubber-duck"]
            | ["api", "runs", _, "summary"]
            | ["api", "chains", ..]
    )
}

/// Groesste Antwort, die gefiltert wird. Das Filtern braucht den ganzen Text;
/// groessere Antworten werden bewusst nicht ungefiltert durchgereicht, sondern
/// mit klarem Fehler beantwortet (413).
pub(super) const ANZEIGE_FILTER_MAX: usize = 32 * 1024 * 1024;

pub(super) async fn anzeige_filtern_antwort(antwort: Response) -> Response {
    anzeige_filtern_antwort_mit(antwort, ANZEIGE_FILTER_MAX).await
}

pub(super) async fn anzeige_filtern_antwort_mit(antwort: Response, grenze: usize) -> Response {
    let typ = antwort
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|wert| wert.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let json = typ.starts_with("application/json");
    if !json && !typ.starts_with("text/") {
        return antwort;
    }
    let (mut teile, body) = antwort.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, grenze).await else {
        return json_fehler(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Response too large for secret filter (over 32 MiB); refusing to display unfiltered",
        );
    };
    // JSON stringweise filtern: Schluesselreihenfolge, Zahlen und Leerraum
    // bleiben bytegenau.
    let gefiltert: Vec<u8> = match std::str::from_utf8(&bytes) {
        Err(_) => bytes.to_vec(),
        Ok(text) if json => kalnor_security::filtern_json_text(text).into_bytes(),
        Ok(text) => kalnor_security::filtern(text).into_bytes(),
    };
    teile.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(teile, Body::from(gefiltert))
}

pub(super) fn body_limit_fuer_anfrage(anfrage: &Request) -> usize {
    let pfad = anfrage.uri().path();
    if pfad == "/api/usage/archive" {
        MAX_ARCHIV_BODY
    } else if pfad == "/api/speech/transcribe" {
        crate::sprache::MAX_WAV_BYTES
    } else if pfad == "/api/settings/bundles/install" {
        konfig_ui::BUNDLE_MAX_BYTES
    } else if anfrage.method() == Method::POST && pfad == "/api/settings/skills" {
        konfig_ui::SKILLS_BODY_LIMIT
    } else if pfad == "/api/attachments" {
        anhaenge::MAX_DATEI
    } else if anfrage.method() == Method::POST && pfad.starts_with("/api/knowledge/") {
        wissen::SCHREIB_LIMIT
    } else {
        MAX_REQUEST_BODY
    }
}

pub(super) fn ueberschreitet_body_limit(anfrage: &Request) -> bool {
    let grenze = body_limit_fuer_anfrage(anfrage);
    anfrage
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|wert| wert.to_str().ok())
        .and_then(|wert| wert.parse::<usize>().ok())
        .is_some_and(|laenge| laenge > grenze)
}

async fn pruefe_und_begrenze_body(
    zustand: &AppState,
    anfrage: Request,
    pfad: &str,
) -> Result<Request, Box<Response>> {
    if ueberschreitet_body_limit(&anfrage) {
        audit_abgewiesen(
            zustand,
            StatusCode::PAYLOAD_TOO_LARGE,
            "Request body exceeds limit",
            pfad,
        );
        return Err(Box::new(abweisung_haupt(
            zustand,
            StatusCode::PAYLOAD_TOO_LARGE,
            MELDUNG_ANFRAGE_ZU_GROSS,
        )));
    }
    if anfrage.headers().contains_key(header::UPGRADE) {
        return Ok(anfrage);
    }
    let grenze = body_limit_fuer_anfrage(&anfrage);
    let (teile, body) = anfrage.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, grenze).await else {
        audit_abgewiesen(
            zustand,
            StatusCode::PAYLOAD_TOO_LARGE,
            "Request body exceeds limit",
            pfad,
        );
        return Err(Box::new(abweisung_haupt(
            zustand,
            StatusCode::PAYLOAD_TOO_LARGE,
            MELDUNG_ANFRAGE_ZU_GROSS,
        )));
    };
    Ok(Request::from_parts(teile, Body::from(bytes)))
}

pub(super) fn host_ok(zustand: &AppState, anfrage: &Request) -> bool {
    auth::host_ok_allowed(zustand.port, &zustand.allowed_hosts, anfrage.headers())
}

pub(super) fn x_kalnor_ok(anfrage: &Request) -> bool {
    auth::x_kalnor_ok(anfrage.headers())
}

pub(super) fn origin_ok(zustand: &AppState, anfrage: &Request) -> bool {
    auth::origin_ok_allowed(zustand.port, &zustand.allowed_hosts, anfrage.headers())
}

pub(super) fn sitzung_aus_cookie(cookie: &str, port: u16) -> Option<&str> {
    auth::session_from_cookie(cookie, port)
}

/// Kurzer 16-Zeichen-Hex-Fingerprint der eingebetteten Web-UI-Dateien.
///
/// Ermoeglicht es geoeffneten Browser-Tabs und Electron-Fenstern, einen
/// Server-Neustart nach einem Update anhand des `x-kalnor-ui`-Headers zu
/// erkennen und die Oberflaeche sauber neu zu laden.
fn ui_asset_tag() -> &'static HeaderValue {
    use sha2::{Digest, Sha256};
    static TAG: std::sync::OnceLock<HeaderValue> = std::sync::OnceLock::new();
    TAG.get_or_init(|| {
        let mut hasher = Sha256::new();
        for (name, inhalt) in [
            ("index.html", INDEX_HTML),
            ("app.js", APP_JS),
            ("app.css", APP_CSS),
        ] {
            hasher.update(name.as_bytes());
            hasher.update(b"\0");
            hasher.update(inhalt.as_bytes());
            hasher.update(b"\0");
        }
        for liste in [
            assets::CSS_DATEIEN,
            assets::APP_JS_DATEIEN,
            assets::I18N_DATEIEN,
        ] {
            for (name, inhalt) in liste {
                hasher.update(name.as_bytes());
                hasher.update(b"\0");
                hasher.update(inhalt.as_bytes());
                hasher.update(b"\0");
            }
        }
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(16);
        for byte in &digest[..8] {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{byte:02x}");
        }
        HeaderValue::from_str(&hex).unwrap_or_else(|_| HeaderValue::from_static("0000000000000000"))
    })
}

pub(super) fn setze_sicherheits_header(kopf: &mut axum::http::HeaderMap) {
    kopf.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    kopf.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    kopf.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    kopf.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    kopf.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    kopf.insert(
        HeaderName::from_static("x-kalnor-ui"),
        ui_asset_tag().clone(),
    );
}

pub(super) fn csp_haupt(vorschau_port: u16) -> String {
    format!("{CSP}; frame-src http://*.preview.localhost:{vorschau_port}")
}

pub(super) fn setze_sicherheits_header_haupt(kopf: &mut HeaderMap, vorschau_port: u16) {
    setze_sicherheits_header(kopf);
    let csp = csp_haupt(vorschau_port);
    if let Ok(wert) = HeaderValue::from_str(&csp) {
        kopf.insert(header::CONTENT_SECURITY_POLICY, wert);
    }
}

pub(super) fn abweisung_haupt(zustand: &AppState, status: StatusCode, text: &str) -> Response {
    let mut antwort = json_fehler(status, text);
    setze_sicherheits_header_haupt(antwort.headers_mut(), zustand.vorschau_port);
    antwort
}

/// Stable English snake_case error code derived from an HTTP status code.
pub(super) fn status_error_code(status: StatusCode) -> &'static str {
    match status {
        StatusCode::BAD_REQUEST => "bad_request",
        StatusCode::UNAUTHORIZED => "unauthorized",
        StatusCode::FORBIDDEN => "forbidden",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::METHOD_NOT_ALLOWED => "method_not_allowed",
        StatusCode::CONFLICT => "conflict",
        StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
        StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported_media_type",
        StatusCode::MISDIRECTED_REQUEST => "misdirected_request",
        StatusCode::UNPROCESSABLE_ENTITY => "unprocessable_entity",
        StatusCode::LOCKED => "locked",
        StatusCode::TOO_MANY_REQUESTS => "too_many_requests",
        StatusCode::INTERNAL_SERVER_ERROR => "internal_error",
        StatusCode::BAD_GATEWAY => "bad_gateway",
        StatusCode::SERVICE_UNAVAILABLE => "service_unavailable",
        StatusCode::GATEWAY_TIMEOUT => "gateway_timeout",
        _ => "http_error",
    }
}

pub(super) fn json_fehler(status: StatusCode, text: impl Into<String>) -> Response {
    let mut antwort = (
        status,
        Json(json!({"error": text.into(), "code": status_error_code(status)})),
    )
        .into_response();
    setze_sicherheits_header(antwort.headers_mut());
    antwort
}
