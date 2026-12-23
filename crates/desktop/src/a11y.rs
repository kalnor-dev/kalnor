//! Hintergrund-Weg ueber die Barrierefreiheits-Schnittstelle des Systems: Datentypen und reine
//! Logik (Passwortfelder, Kuerzen, Aktionsnamen), fuer alle Systeme gleich. Die echte Anbindung
//! steht je System in `atspi.rs` (Linux), `windows/` (UI Automation) und `macos/` (AXUIElement), die
//! Pruefungen in `sitzung.rs`. Kein Fokuswechsel, kein Portal. Backends ausserhalb von AT-SPI setzen
//! `rolle_nr = ROLLE_PASSWORT` und liefern keinen Wert, wenn das System ein Passwortfeld meldet
//! (UIA `IsPassword`, AX-Unterrolle `AXSecureTextField`).

use serde_json::{Value, json};

/// Grenzen eines Baumabrufs (Knoten, Tiefe, Textlaenge, Kinder je Knoten).
pub const MAX_KNOTEN: usize = 300;
pub const MAX_TIEFE: usize = 12;
pub const STANDARD_TIEFE: usize = 8;
pub const MAX_KINDER: usize = 100;
pub const MAX_TEXT: usize = 200;
pub const MAX_SETZ_TEXT: usize = 2000;

/// AT-SPI-Rolle `ATSPI_ROLE_PASSWORD_TEXT`.
pub const ROLLE_PASSWORT: u32 = 40;

/// Ein Knoten des Barrierefreiheitsbaums (roh, vom Backend).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Knoten {
    /// Objektpfad am Bus der gebundenen App (`/org/a11y/atspi/accessible/..`).
    pub id: String,
    pub rolle_nr: u32,
    pub rolle: String,
    pub name: String,
    /// Text oder Zahlenwert; `None`, wenn nicht lesbar oder gesperrt.
    pub wert: Option<String>,
    pub zustaende: Vec<String>,
    pub aktionen: Vec<String>,
    /// Hat die Schnittstelle EditableText.
    pub bearbeitbar: bool,
    /// Hat die Schnittstelle Value mit Schreibrecht.
    pub wert_setzbar: bool,
    pub kinder: Vec<Knoten>,
}

/// Die gebundene App am Barrierefreiheits-Bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub name: String,
    pub pid: u32,
}

/// Grenzen fuer `Backend::a11y_baum`.
#[derive(Debug, Clone, Copy)]
pub struct Grenzen {
    pub tiefe: usize,
    pub knoten: usize,
}

/// Namen, die ein Geheimnisfeld verraten (Rolle allein reicht nicht immer).
const NAMEN_GEHEIM: &[&str] = &[
    "passwort",
    "password",
    "kennwort",
    "passphrase",
    "geheim",
    "secret",
];

/// Passwortfeld nach Rolle (Nummer oder Name) oder Bezeichnung.
#[must_use]
pub fn ist_passwort(rolle_nr: u32, rolle: &str, name: &str) -> bool {
    let r = rolle.to_lowercase();
    if rolle_nr == ROLLE_PASSWORT || r.contains("password") || r.contains("securetext") {
        return true;
    }
    let n = name.to_lowercase();
    NAMEN_GEHEIM.iter().any(|w| n.contains(w))
}

/// Text fuer das Modell: ohne Steuerzeichen, gekuerzt.
#[must_use]
pub fn bereinigt(text: &str, max: usize) -> String {
    let mut aus: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max)
        .collect();
    if text.chars().count() > max {
        aus.push('~');
    }
    aus
}

/// Returns `Ok(())` if `id` is a valid AT-SPI object path.
///
/// # Errors
/// Returns [`crate::knoten_id::NodeIdError::InvalidFormat`] for invalid paths.
pub fn id_pruefen(id: &str) -> Result<(), crate::knoten_id::NodeIdError> {
    const PRAEFIX: &str = "/org/a11y/atspi/accessible/";
    if id.len() > 200
        || !id.starts_with(PRAEFIX)
        || id.len() == PRAEFIX.len()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '/')
        || id.contains("//")
    {
        return Err(crate::knoten_id::NodeIdError::InvalidFormat);
    }
    Ok(())
}

/// Welche der Aktionen des Knotens ist gemeint? `click`/`press`/`activate` (und
/// ohne Angabe) waehlen die erste Standardaktion, sonst gilt der exakte Name.
#[must_use]
pub fn aktion_waehlen(aktionen: &[String], wunsch: Option<&str>) -> Option<usize> {
    const STANDARD: &[&str] = &[
        "press", "click", "activate", "toggle", "default", "open", "invoke",
    ];
    let w = wunsch.map(|s| s.trim().to_lowercase());
    let gleich = |i: usize, n: &str| aktionen[i].trim().eq_ignore_ascii_case(n);
    match w.as_deref() {
        None | Some("click" | "press" | "activate" | "") => {
            for n in STANDARD {
                if let Some(i) = (0..aktionen.len()).find(|&i| gleich(i, n)) {
                    return Some(i);
                }
            }
            (!aktionen.is_empty()).then_some(0)
        }
        Some(name) => (0..aktionen.len()).find(|&i| gleich(i, name)),
    }
}

/// Der Baum fuer das Modell als JSON: Passwortfelder ohne Wert, Texte gekuerzt.
/// Liefert auch die Zahl der ausgegebenen Knoten.
#[must_use]
pub fn baum_json(k: &Knoten, tiefe: usize) -> (Value, usize) {
    let mut zaehler = 0usize;
    let v = knoten_json(k, tiefe, &mut zaehler);
    (v, zaehler)
}

fn knoten_json(k: &Knoten, tiefe: usize, zaehler: &mut usize) -> Value {
    *zaehler += 1;
    let geheim = ist_passwort(k.rolle_nr, &k.rolle, &k.name);
    let mut o = serde_json::Map::new();
    o.insert("id".into(), json!(k.id));
    o.insert("rolle".into(), json!(bereinigt(&k.rolle, 40)));
    if !k.name.is_empty() {
        o.insert("name".into(), json!(bereinigt(&k.name, MAX_TEXT)));
    }
    if geheim {
        o.insert(
            "gesperrt".into(),
            json!("Passwortfeld: nie gelesen oder beschrieben"),
        );
    } else if let Some(w) = &k.wert {
        o.insert("wert".into(), json!(bereinigt(w, MAX_TEXT)));
    }
    if !k.zustaende.is_empty() {
        o.insert("zustaende".into(), json!(k.zustaende));
    }
    if !k.aktionen.is_empty() {
        o.insert(
            "aktionen".into(),
            json!(
                k.aktionen
                    .iter()
                    .map(|a| bereinigt(a, 40))
                    .collect::<Vec<_>>()
            ),
        );
    }
    if k.bearbeitbar && !geheim {
        o.insert("text_setzbar".into(), json!(true));
    }
    if k.wert_setzbar && !geheim {
        o.insert("wert_setzbar".into(), json!(true));
    }
    if !k.kinder.is_empty() {
        if tiefe == 0 {
            o.insert("kinder_gekuerzt".into(), json!(k.kinder.len()));
        } else {
            let mut kinder = Vec::new();
            for kind in k.kinder.iter().take(MAX_KINDER) {
                if *zaehler >= MAX_KNOTEN {
                    o.insert("gekuerzt".into(), json!(true));
                    break;
                }
                kinder.push(knoten_json(kind, tiefe - 1, zaehler));
            }
            o.insert("kinder".into(), Value::Array(kinder));
        }
    }
    Value::Object(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(id: &str, rolle: &str, name: &str) -> Knoten {
        Knoten {
            id: id.into(),
            rolle: rolle.into(),
            name: name.into(),
            ..Knoten::default()
        }
    }

    #[test]
    fn passwort_nach_rolle_und_name() {
        assert!(ist_passwort(40, "irgendwas", ""));
        assert!(ist_passwort(0, "password text", ""));
        assert!(ist_passwort(0, "AXSecureTextField", ""));
        assert!(ist_passwort(ROLLE_PASSWORT, "Edit", "x"));
        assert!(ist_passwort(0, "text", "Neues Passwort"));
        assert!(!ist_passwort(0, "push button", "7"));
    }

    #[test]
    fn ids_nur_aus_dem_atspi_pfadraum() {
        assert!(id_pruefen("/org/a11y/atspi/accessible/42").is_ok());
        assert!(id_pruefen("/org/a11y/atspi/accessible/root").is_ok());
        for schlecht in [
            "",
            "/org/a11y/atspi/accessible/",
            "/etc/passwd",
            "/org/a11y/atspi/accessible/../x",
            "/org/a11y/atspi/accessible/a b",
            "org/a11y/atspi/accessible/1",
        ] {
            assert!(id_pruefen(schlecht).is_err(), "{schlecht}");
        }
    }

    #[test]
    fn aktion_standard_und_exakt() {
        let a = vec!["SetFocus".to_owned(), "Press".to_owned()];
        assert_eq!(aktion_waehlen(&a, Some("click")), Some(1));
        assert_eq!(aktion_waehlen(&a, None), Some(1));
        assert_eq!(aktion_waehlen(&a, Some("setfocus")), Some(0));
        assert_eq!(aktion_waehlen(&a, Some("loeschen")), None);
        assert_eq!(aktion_waehlen(&[], Some("press")), None);
    }

    #[test]
    fn baum_json_sperrt_passwort_und_kuerzt() {
        let mut feld = k("/org/a11y/atspi/accessible/2", "password text", "PIN");
        feld.wert = Some("geheim123".into());
        feld.bearbeitbar = true;
        let mut wurzel = k("/org/a11y/atspi/accessible/1", "frame", "x\ny");
        wurzel.kinder = vec![feld];
        let (v, n) = baum_json(&wurzel, 3);
        let text = v.to_string();
        assert_eq!(n, 2);
        assert!(!text.contains("geheim123") && !text.contains("text_setzbar"));
        assert!(text.contains("gesperrt"));
        assert!(text.contains("\"name\":\"x y\""));
        let (v, _) = baum_json(&wurzel, 0);
        assert!(v.to_string().contains("kinder_gekuerzt"));
    }
}
