//! Recherche-Modus: Gespraeche ohne Projekt (Zugriff `none`) duerfen auf Wunsch den eigenen,
//! leeren Browser (`playwrightIsolated`) zum Lesen und Navigieren benutzen, ohne Freigabe je
//! Schritt. Das ist keine Aufweichung von `none` fuer andere Server: der Modus kennt genau einen
//! Server und eine feste Werkzeugliste mit je festen Argumenten; alles andere wird nicht
//! angeboten und beim Aufruf hart abgelehnt (`aufruf_pruefen`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};

use serde_json::Value;

/// Der einzige Server des Modus.
pub const SERVER: &str = "playwrightIsolated";

/// Werkzeug und die Argumente, die es haben darf. Kein click/type/fill/press_key/evaluate/
/// run_code/file_upload/drag/select_option/handle_dialog; keine Argumente, die Dateien schreiben
/// (`filename` bei Bildschirmfoto und Snapshot).
const ERLAUBT: &[(&str, &[&str])] = &[
    ("browser_navigate", &["url"]),
    ("browser_navigate_back", &[]),
    ("browser_snapshot", &["target", "depth", "boxes"]),
    (
        "browser_take_screenshot",
        &["element", "target", "type", "fullPage"],
    ),
    ("browser_wait_for", &["time", "text", "textGone"]),
    ("browser_tabs", &["action", "index"]),
    ("browser_close", &[]),
];

/// Ob der Modus dieses Werkzeug des Servers anbietet.
#[must_use]
pub fn erlaubt(werkzeug: &str) -> bool {
    ERLAUBT.iter().any(|(n, _)| *n == werkzeug)
}

/// Prueft einen Aufruf hart; `Err` ist der Ablehnungsgrund (geht als Fehlerergebnis zum Modell).
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn das Werkzeug nicht freigegeben ist, Argumente
/// kein JSON-Objekt sind, unbekannte Schlüssel enthalten oder eine URL abgelehnt wird.
pub fn aufruf_pruefen(werkzeug: &str, argumente: &Value) -> Result<(), String> {
    let Some((_, schluessel)) = ERLAUBT.iter().find(|(n, _)| *n == werkzeug) else {
        return Err(format!(
            "Recherche-Modus: {werkzeug} ist nicht erlaubt (nur Lesen und Navigieren)"
        ));
    };
    let leer = serde_json::Map::new();
    let objekt = match argumente {
        Value::Null => &leer,
        Value::Object(o) => o,
        _ => return Err("Recherche-Modus: Argumente müssen ein Objekt sein".to_owned()),
    };
    if let Some(fremd) = objekt.keys().find(|k| !schluessel.contains(&k.as_str())) {
        return Err(format!(
            "Recherche-Modus: Argument {fremd} ist bei {werkzeug} nicht erlaubt"
        ));
    }
    match werkzeug {
        "browser_navigate" => {
            let url = objekt
                .get("url")
                .and_then(Value::as_str)
                .ok_or("Recherche-Modus: url fehlt")?;
            url_pruefen(url)?;
        }
        "browser_tabs" => match objekt.get("action").and_then(Value::as_str) {
            Some("list") => {
                if objekt.contains_key("index") {
                    return Err("Recherche-Modus: browser_tabs list hat keinen index".to_owned());
                }
            }
            Some("select") => {
                if !objekt.get("index").is_some_and(Value::is_u64) {
                    return Err("Recherche-Modus: browser_tabs select braucht index".to_owned());
                }
            }
            _ => {
                return Err("Recherche-Modus: browser_tabs erlaubt nur list und select".to_owned());
            }
        },
        "browser_wait_for" => {
            if let Some(zeit) = objekt.get("time")
                && !zeit.as_f64().is_some_and(|z| (0.0..=30.0).contains(&z))
            {
                return Err("Recherche-Modus: time nur 0 bis 30 Sekunden".to_owned());
            }
        }
        _ => {}
    }
    Ok(())
}

/// Nur `http(s)` mit Name oder oeffentlicher Adresse: keine Dateien, keine Zugangsdaten in der
/// Adresse, keine Loopback-, Privat-, Link-Local-Adressen und keine einteiligen oder lokalen
/// Namen. Namen werden aufgeloest und gegen dieselbe Regel geprueft (Best-Effort: Umleitungen und
/// DNS-Rebinding fangen das nicht ab).
fn url_pruefen(url: &str) -> Result<(), String> {
    let fehl = |t: &str| Err(format!("Recherche-Modus: Adresse nicht erlaubt: {t}"));
    if url.len() > 2048 || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return fehl("Zeichen oder Länge");
    }
    let lower = url.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        r
    } else if let Some(r) = lower.strip_prefix("http://") {
        r
    } else {
        return fehl("nur http:// und https://");
    };
    let autoritaet = rest.split(['/', '?', '#']).next().unwrap_or("");
    if autoritaet.contains('@') {
        return fehl("keine Zugangsdaten in der Adresse");
    }
    let host = host_aus(autoritaet).ok_or("Recherche-Modus: Adresse nicht erlaubt: Host")?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        return if oeffentlich(ip) {
            Ok(())
        } else {
            fehl("nicht öffentliche Adresse")
        };
    }
    let name = host.trim_end_matches('.');
    if name.is_empty()
        || !name.contains('.')
        || name == "localhost"
        || [
            ".localhost",
            ".local",
            ".internal",
            ".lan",
            ".home.arpa",
            ".intranet",
        ]
        .iter()
        .any(|s| name.ends_with(s))
    {
        return fehl("lokaler oder einteiliger Name");
    }
    let Ok(adressen) = (name, 443).to_socket_addrs() else {
        return fehl("Name nicht auflösbar");
    };
    let adressen: Vec<_> = adressen.collect();
    if adressen.is_empty() || adressen.iter().any(|a| !oeffentlich(a.ip())) {
        return fehl("Name zeigt auf eine nicht öffentliche Adresse");
    }
    Ok(())
}

fn host_aus(autoritaet: &str) -> Option<&str> {
    if let Some(rest) = autoritaet.strip_prefix('[') {
        let (ip, _) = rest.split_once(']')?;
        return Some(ip);
    }
    let host = autoritaet.rsplit_once(':').map_or(autoritaet, |(h, _)| h);
    (!host.is_empty()).then_some(host)
}

fn oeffentlich(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => oeffentlich_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return oeffentlich_v4(v4);
            }
            let erste = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6 == Ipv6Addr::LOCALHOST
                || erste & 0xfe00 == 0xfc00
                || erste & 0xffc0 == 0xfe80)
        }
    }
}

fn oeffentlich_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || o[0] == 0
        || (o[0] == 100 && (64..128).contains(&o[1])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nur_die_feste_liste() {
        for n in [
            "browser_navigate",
            "browser_navigate_back",
            "browser_snapshot",
            "browser_take_screenshot",
            "browser_wait_for",
            "browser_tabs",
            "browser_close",
        ] {
            assert!(erlaubt(n), "{n}");
        }
        for n in [
            "browser_click",
            "browser_type",
            "browser_fill_form",
            "browser_press_key",
            "browser_evaluate",
            "browser_run_code_unsafe",
            "browser_file_upload",
            "browser_drag",
            "browser_select_option",
            "browser_handle_dialog",
            "browser_pdf_save",
            "browser_network_requests",
        ] {
            assert!(!erlaubt(n), "{n}");
            assert!(aufruf_pruefen(n, &json!({})).is_err(), "{n}");
        }
    }

    #[test]
    fn argumente_sind_streng() {
        assert!(aufruf_pruefen("browser_take_screenshot", &json!({"type": "png"})).is_ok());
        assert!(aufruf_pruefen("browser_take_screenshot", &json!({"filename": "x.png"})).is_err());
        assert!(aufruf_pruefen("browser_snapshot", &json!({"filename": "x.md"})).is_err());
        assert!(aufruf_pruefen("browser_snapshot", &json!({})).is_ok());
        assert!(aufruf_pruefen("browser_tabs", &json!({"action": "list"})).is_ok());
        assert!(aufruf_pruefen("browser_tabs", &json!({"action": "select", "index": 0})).is_ok());
        for a in ["new", "close"] {
            assert!(aufruf_pruefen("browser_tabs", &json!({"action": a})).is_err());
        }
        assert!(aufruf_pruefen("browser_tabs", &json!({"action": "select"})).is_err());
        assert!(aufruf_pruefen("browser_wait_for", &json!({"time": 5})).is_ok());
        assert!(aufruf_pruefen("browser_wait_for", &json!({"time": 500})).is_err());
        assert!(aufruf_pruefen("browser_close", &json!({"x": 1})).is_err());
    }

    #[test]
    fn adressen() {
        for ok in ["https://1.1.1.1/x?q=1", "http://[2606:4700::1111]/"] {
            assert!(url_pruefen(ok).is_ok(), "{ok}");
        }
        for schlecht in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "example.com",
            "https://user:pw@example.com/",
            "http://localhost:8080/",
            "http://127.0.0.1/",
            "http://10.0.0.5/",
            "http://192.168.1.1/",
            "http://169.254.169.254/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://nas/",
            "http://drucker.lan/",
            "https://a b.example.com/",
            "http://2130706433/",
        ] {
            assert!(url_pruefen(schlecht).is_err(), "{schlecht}");
        }
    }
}
