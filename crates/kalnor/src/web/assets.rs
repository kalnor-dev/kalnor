//! Statische Frontend-Assets (`/css/{file}` und `/app/{*file}`).
//!
//! Ausschliesslich feste, zur Kompilierzeit ueber `include_str!` eingebundene
//! Dateien (explizite Allowlist). Kein Dateisystemzugriff, 404 bei unbekannten
//! Namen; laeuft hinter der bestehenden `schutz`-Middleware und Sicherheitsheadern.

use axum::Router;
use axum::extract::Path as AxumPfad;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;

use super::{AppState, json_fehler, text_antwort};

/// Modulare CSS-Schichten in verbindlicher `@layer`-Reihenfolge.
pub(crate) const CSS_DATEIEN: &[(&str, &str)] = &[
    ("tokens.css", include_str!("css/tokens.css")),
    ("themes.css", include_str!("css/themes.css")),
    ("base.css", include_str!("css/base.css")),
    ("layout.css", include_str!("css/layout.css")),
    ("components.css", include_str!("css/components.css")),
    (
        "views.css",
        concat!(
            include_str!("css/views.css"),
            "\n",
            include_str!("css/themes-manager.css")
        ),
    ),
];

/// Modulare ES-Module unter `/app/*` (UI-Strangler).
pub(crate) const APP_JS_DATEIEN: &[(&str, &str)] = &[
    ("main.js", include_str!("app/main.js")),
    ("themes.js", include_str!("app/themes.js")),
    ("theme-bootstrap.js", include_str!("app/theme-bootstrap.js")),
    ("cockpit.js", include_str!("app/cockpit.js")),
    ("sprache.js", include_str!("app/sprache.js")),
    ("sprache-pcm.js", include_str!("app/sprache-pcm.js")),
    ("dom.js", include_str!("app/dom.js")),
    ("palette.js", include_str!("app/palette.js")),
    ("diff_select.js", include_str!("app/diff_select.js")),
    ("plan_gate.js", include_str!("app/plan_gate.js")),
    ("branches.js", include_str!("app/branches.js")),
    ("inbox.js", include_str!("app/inbox.js")),
    ("project_context.js", include_str!("app/project_context.js")),
    ("hardware.js", include_str!("app/hardware.js")),
    ("seasonal.js", include_str!("app/seasonal.js")),
    ("side_chat.js", include_str!("app/side_chat.js")),
    ("context_doctor.js", include_str!("app/context_doctor.js")),
    ("bundles.js", include_str!("app/bundles.js")),
    ("elicitation.js", include_str!("app/elicitation.js")),
    ("glossary.js", include_str!("app/glossary.js")),
    ("chain_usage.js", include_str!("app/chain_usage.js")),
    ("knowledge_atlas.js", include_str!("app/knowledge_atlas.js")),
];

/// Eingebettete i18n-Sprachdateien unter `/i18n/{file}`.
pub(crate) const I18N_DATEIEN: &[(&str, &str)] = &[
    ("de.json", include_str!("i18n/de.json")),
    ("en.json", include_str!("i18n/en.json")),
];

/// Eingebettete Benutzerhandbuecher unter `/i18n/guide/{lang}`.
pub(crate) const GUIDE_DATEIEN: &[(&str, &str)] = &[
    ("de", include_str!("../../../../docs/benutzerhandbuch.md")),
    ("en", include_str!("../../../../docs/user-guide.md")),
];

pub(super) fn routen() -> Router<AppState> {
    Router::new()
        .route("/css/{file}", get(css_datei))
        .route("/app/{*file}", get(app_js_datei))
        .route("/i18n/{file}", get(i18n_datei))
        .route("/i18n/guide/{lang}", get(guide_datei))
}

fn finde_asset(liste: &[(&'static str, &'static str)], name: &str) -> Option<&'static str> {
    liste
        .iter()
        .find(|(eintrag, _)| *eintrag == name)
        .map(|(_, inhalt)| *inhalt)
}

async fn css_datei(AxumPfad(file): AxumPfad<String>) -> Response {
    let Some(inhalt) = finde_asset(CSS_DATEIEN, &file) else {
        return json_fehler(StatusCode::NOT_FOUND, "not found");
    };
    text_antwort("text/css; charset=utf-8", inhalt)
}

async fn app_js_datei(AxumPfad(file): AxumPfad<String>) -> Response {
    let Some(inhalt) = finde_asset(APP_JS_DATEIEN, &file) else {
        return json_fehler(StatusCode::NOT_FOUND, "not found");
    };
    text_antwort("text/javascript; charset=utf-8", inhalt)
}

async fn i18n_datei(AxumPfad(file): AxumPfad<String>) -> Response {
    let Some(inhalt) = finde_asset(I18N_DATEIEN, &file) else {
        return json_fehler(StatusCode::NOT_FOUND, "not found");
    };
    text_antwort("application/json; charset=utf-8", inhalt)
}

async fn guide_datei(AxumPfad(lang): AxumPfad<String>) -> Response {
    let Some(inhalt) = finde_asset(GUIDE_DATEIEN, &lang) else {
        return json_fehler(StatusCode::NOT_FOUND, "not found");
    };
    text_antwort("text/markdown; charset=utf-8", inhalt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_liefert_bekannte_css_und_js_dateien() {
        for name in [
            "tokens.css",
            "themes.css",
            "base.css",
            "layout.css",
            "components.css",
            "views.css",
        ] {
            assert!(
                finde_asset(CSS_DATEIEN, name).is_some(),
                "CSS-Datei fehlt in Allowlist: {name}"
            );
        }
        for name in [
            "main.js",
            "cockpit.js",
            "dom.js",
            "palette.js",
            "diff_select.js",
            "plan_gate.js",
            "branches.js",
            "inbox.js",
            "project_context.js",
            "hardware.js",
            "seasonal.js",
            "side_chat.js",
            "context_doctor.js",
            "bundles.js",
            "elicitation.js",
            "glossary.js",
            "chain_usage.js",
            "knowledge_atlas.js",
        ] {
            assert!(
                finde_asset(APP_JS_DATEIEN, name).is_some(),
                "JS-Datei fehlt in Allowlist: {name}"
            );
        }
        for name in ["de.json", "en.json"] {
            assert!(
                finde_asset(I18N_DATEIEN, name).is_some(),
                "i18n-Datei fehlt in Allowlist: {name}"
            );
        }
        for lang in ["de", "en"] {
            let text = finde_asset(GUIDE_DATEIEN, lang)
                .unwrap_or_else(|| panic!("Benutzerhandbuch fehlt fuer {lang}"));
            assert!(!text.trim().is_empty(), "Handbuch fuer {lang} ist leer");
        }
    }

    #[test]
    fn i18n_kataloge_haben_identische_schluessel_und_gueltige_werte() {
        use std::collections::{BTreeMap, BTreeSet};

        fn platzhalter(text: &str) -> BTreeSet<&str> {
            let mut set = BTreeSet::new();
            let mut rest = text;
            while let Some(start) = rest.find('{') {
                rest = &rest[start + 1..];
                if let Some(end) = rest.find('}') {
                    let name = &rest[..end];
                    if !name.is_empty()
                        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    {
                        set.insert(name);
                    }
                    rest = &rest[end + 1..];
                } else {
                    break;
                }
            }
            set
        }

        let de_raw = finde_asset(I18N_DATEIEN, "de.json").expect("de.json");
        let en_raw = finde_asset(I18N_DATEIEN, "en.json").expect("en.json");
        let de: BTreeMap<String, String> = serde_json::from_str(de_raw).expect("de.json gueltig");
        let en: BTreeMap<String, String> = serde_json::from_str(en_raw).expect("en.json gueltig");

        for (k, v) in &de {
            assert!(!v.trim().is_empty(), "de.json hat leeren Wert fuer {k}");
            let en_v = en
                .get(k)
                .unwrap_or_else(|| panic!("Schluessel {k} fehlt in en.json"));
            assert_eq!(
                platzhalter(v),
                platzhalter(en_v),
                "Platzhalter unterscheiden sich fuer {k}"
            );
            for verboten in ["Ledger", "Rohdaten", "Workcopy", "State-Hash"] {
                assert!(
                    !v.contains(verboten),
                    "de.json enthaelt verbotenen Begriff {verboten} in {k}"
                );
            }
        }
        for (k, v) in &en {
            assert!(!v.trim().is_empty(), "en.json hat leeren Wert fuer {k}");
            assert!(de.contains_key(k), "Schluessel {k} fehlt in de.json");
            assert!(
                !v.chars()
                    .any(|c| matches!(c, 'ä' | 'ö' | 'ü' | 'Ä' | 'Ö' | 'Ü' | 'ß')),
                "en.json enthaelt deutschen Umlaut in {k}: {v}"
            );
        }

        let html = include_str!("index.html");
        assert!(
            html.contains("<html lang=\"en\""),
            "index.html muss standardmaessig lang=\"en\" setzen"
        );
        // Strip HTML comments before asserting no German umlauts remain in visible HTML.
        let mut html_no_comments = String::with_capacity(html.len());
        let mut scan = html;
        while let Some(start) = scan.find("<!--") {
            html_no_comments.push_str(&scan[..start]);
            let after = &scan[start + 4..];
            if let Some(end) = after.find("-->") {
                scan = &after[end + 3..];
            } else {
                scan = "";
                break;
            }
        }
        html_no_comments.push_str(scan);
        assert!(
            !html_no_comments
                .chars()
                .any(|c| matches!(c, 'ä' | 'ö' | 'ü' | 'Ä' | 'Ö' | 'Ü' | 'ß')),
            "index.html enthaelt noch deutsche Umlaute ausserhalb von Kommentaren"
        );
        for attr in [
            "data-i18n=\"",
            "data-i18n-placeholder=\"",
            "data-i18n-title=\"",
            "data-i18n-aria-label=\"",
        ] {
            let mut rest = html;
            while let Some(pos) = rest.find(attr) {
                rest = &rest[pos + attr.len()..];
                let ende = rest.find('"').expect("schliessendes Anfuehrungszeichen");
                let key = &rest[..ende];
                assert!(
                    de.contains_key(key),
                    "index.html nutzt unbekannten i18n-Schluessel {key}"
                );
                rest = &rest[ende + 1..];
            }
        }

        let mut js_sources: Vec<(&str, &str)> = vec![
            ("app.js", include_str!("app.js")),
            ("terminal.js", include_str!("terminal.js")),
        ];
        js_sources.extend_from_slice(APP_JS_DATEIEN);
        for (name, src) in js_sources {
            for call in ["tr(\"", "KalnorI18n.t(\""] {
                let mut rest = src;
                while let Some(pos) = rest.find(call) {
                    if pos > 0 {
                        let prev = rest.as_bytes()[pos - 1];
                        if prev.is_ascii_alphanumeric() || prev == b'_' {
                            rest = &rest[pos + call.len()..];
                            continue;
                        }
                    }
                    rest = &rest[pos + call.len()..];
                    let Some(ende) = rest.find('"') else {
                        break;
                    };
                    let key = &rest[..ende];
                    if !key.is_empty() && !key.ends_with('.') {
                        assert!(
                            de.contains_key(key) && en.contains_key(key),
                            "{name} nutzt unbekannten i18n-Schluessel {key}"
                        );
                    }
                    rest = &rest[ende + 1..];
                }
            }
        }
    }

    #[test]
    fn http_fehlerantworten_enthalten_keine_deutschen_umlaute() {
        fn sammle_rs(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("read_dir").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    sammle_rs(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }

        let web_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web");
        let mut files = Vec::new();
        sammle_rs(&web_dir, &mut files);
        assert!(files.len() >= 30, "erwartete web/*.rs Dateien");

        for path in files {
            let content = std::fs::read_to_string(&path).expect("read rs");
            let prod = content.split("#[cfg(test)]").next().unwrap_or("");
            for helper in [
                "json_fehler(",
                "fehler_antwort(",
                "fehler_mit_code(",
                "audit_abgewiesen(",
                "audit_fehler(",
                "Fehl::eingabe(",
                "Fehl::nicht_gefunden(",
                "Fehl::konflikt(",
                "Fehl::intern(",
                "Fehler::Ungueltig(",
                "DetailFehler::",
            ] {
                let mut rest = prod;
                while let Some(pos) = rest.find(helper) {
                    let after = &rest[pos + helper.len() - 1..];
                    let mut depth = 0usize;
                    let mut end = after.len();
                    for (idx, ch) in after.char_indices() {
                        match ch {
                            '(' => depth += 1,
                            ')' => {
                                depth = depth.saturating_sub(1);
                                if depth == 0 {
                                    end = idx + 1;
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    let call = &after[..end];
                    assert!(
                        !call
                            .chars()
                            .any(|c| matches!(c, 'ä' | 'ö' | 'ü' | 'Ä' | 'Ö' | 'Ü' | 'ß')),
                        "Deutscher Umlaut in {helper} gefunden in {}: {call}",
                        path.display()
                    );
                    rest = &after[end..];
                }
            }
        }
    }

    #[test]
    fn index_html_enthaelt_keine_unuebersetzten_deutschen_ui_begriffe() {
        let html = include_str!("index.html");
        let mut no_comments = String::with_capacity(html.len());
        let mut scan = html;
        while let Some(start) = scan.find("<!--") {
            no_comments.push_str(&scan[..start]);
            let after = &scan[start + 4..];
            if let Some(end) = after.find("-->") {
                scan = &after[end + 3..];
            } else {
                scan = "";
                break;
            }
        }
        no_comments.push_str(scan);

        let forbidden = [
            "Abbrechen",
            "Speichern",
            "Papierkorb",
            "Zur Liste",
            "Archiv",
            "Warteschlange",
            "Freigabe",
            "Verwerfen",
            "Auftrag",
            "Spracheingabe",
            "Vorschau",
            "Auswahl",
            "Kette",
        ];
        for line in no_comments.lines() {
            if line.contains("data-i18n") {
                continue;
            }
            for attr in ["title=\"", "aria-label=\"", "placeholder=\""] {
                let mut rest = line;
                while let Some(pos) = rest.find(attr) {
                    rest = &rest[pos + attr.len()..];
                    let Some(end) = rest.find('"') else {
                        break;
                    };
                    let val = &rest[..end];
                    for word in forbidden {
                        assert!(
                            !val.contains(word),
                            "index.html attribute {attr} contains untranslated German word {word:?}: {val}"
                        );
                    }
                    rest = &rest[end + 1..];
                }
            }
            let mut rest = line;
            while let Some(start) = rest.find('>') {
                rest = &rest[start + 1..];
                let Some(end) = rest.find('<') else {
                    break;
                };
                let text = rest[..end].trim();
                for word in forbidden {
                    assert!(
                        !text.contains(word),
                        "index.html text node contains untranslated German word {word:?}: {text}"
                    );
                }
                rest = &rest[end..];
            }
        }
    }

    #[test]
    fn tr_fallbacks_enthalten_keine_deutschen_umlaute() {
        let mut js_sources: Vec<(&str, &str)> = vec![
            ("app.js", include_str!("app.js")),
            ("terminal.js", include_str!("terminal.js")),
        ];
        js_sources.extend_from_slice(APP_JS_DATEIEN);
        for (name, src) in js_sources {
            let mut rest = src;
            while let Some(pos) = rest.find("tr(\"") {
                if pos > 0 {
                    let prev = rest.as_bytes()[pos - 1];
                    if prev.is_ascii_alphanumeric() || prev == b'_' {
                        rest = &rest[pos + 4..];
                        continue;
                    }
                }
                rest = &rest[pos + 4..];
                let Some(key_end) = rest.find('"') else {
                    break;
                };
                let key = &rest[..key_end];
                rest = &rest[key_end + 1..];
                let trimmed = rest.trim_start();
                let Some(after_comma) = trimmed.strip_prefix(',') else {
                    continue;
                };
                let after_ws = after_comma.trim_start();
                let Some(quote) = after_ws.chars().next().filter(|c| *c == '"' || *c == '\'')
                else {
                    continue;
                };
                let inner = &after_ws[quote.len_utf8()..];
                let mut escaped = false;
                let mut end = None;
                for (idx, ch) in inner.char_indices() {
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == quote {
                        end = Some(idx);
                        break;
                    }
                }
                let Some(end) = end else {
                    break;
                };
                let fallback = &inner[..end];
                assert!(
                    !fallback
                        .chars()
                        .any(|c| matches!(c, 'ä' | 'ö' | 'ü' | 'Ä' | 'Ö' | 'Ü' | 'ß')),
                    "{name} has German umlaut in tr({key:?}) fallback: {fallback}"
                );
                rest = &inner[end + quote.len_utf8()..];
            }
        }
    }

    #[test]
    fn unbekannte_und_traversal_pfade_werden_abgelehnt() {
        for ungueltig in [
            "",
            "unbekannt.css",
            "../mod.rs",
            "tokens.css/extra",
            "/tokens.css",
            "..%2Fmod.rs",
        ] {
            assert!(
                finde_asset(CSS_DATEIEN, ungueltig).is_none(),
                "CSS-Allowlist muss {ungueltig:?} ablehnen"
            );
            assert!(
                finde_asset(APP_JS_DATEIEN, ungueltig).is_none(),
                "JS-Allowlist muss {ungueltig:?} ablehnen"
            );
        }
    }
}
