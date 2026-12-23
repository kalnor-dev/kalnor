//! Zugriffsstufen: eine Tabelle fuer alle Backends (CLI, Chat, Arbeitsflaeche).
//!
//! Alle Backends kennen dieselben vier Stufen mit derselben Bedeutung:
//!
//! | Stufe | Bedeutung |
//! |---|---|
//! | `none` | keine Werkzeuge, reines Gespraech |
//! | `read` | Dateien lesen (Arbeitskopie bzw. Projekt, nur lesend) |
//! | `write` | zusaetzlich Dateien aendern, nur in der Arbeitskopie |
//! | `exec` | zusaetzlich Befehle in der Sandbox; Befehle ohne Netz (bei codex optional mit `--allow-command-net`) |
//!
//! Schreiben landet nie direkt im Projekt, sondern in der Arbeitskopie
//! (`changes`/`apply`/`discard`).

use kalnor_runner::{AGY_AUSFUEHREN_WERKZEUGE, AGY_LESEN_WERKZEUGE, AGY_SCHREIBEN_WERKZEUGE};
use serde_json::{Value, json};

use crate::backend::Backend;

/// Eine der vier Zugriffsstufen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stufe {
    /// Keine Werkzeuge.
    Kein,
    /// Lesen.
    Lesen,
    /// Schreiben (in die Arbeitskopie).
    Schreiben,
    /// Befehle ausfuehren (in der Sandbox).
    Ausfuehren,
}

/// Alle Stufen in fester Reihenfolge.
pub const STUFEN: [Stufe; 4] = [
    Stufe::Kein,
    Stufe::Lesen,
    Stufe::Schreiben,
    Stufe::Ausfuehren,
];

/// Standardstufe aller Backends.
pub const STANDARD_STUFE: Stufe = Stufe::Lesen;

impl Stufe {
    /// Parst `none`, `read`, `write` oder `exec`.
    #[must_use]
    pub fn parsen(text: &str) -> Option<Stufe> {
        match text {
            "none" => Some(Stufe::Kein),
            "read" => Some(Stufe::Lesen),
            "write" => Some(Stufe::Schreiben),
            "exec" => Some(Stufe::Ausfuehren),
            _ => None,
        }
    }

    /// Name wie in CLI und Web-API.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Stufe::Kein => "none",
            Stufe::Lesen => "read",
            Stufe::Schreiben => "write",
            Stufe::Ausfuehren => "exec",
        }
    }

    /// Schreibt in die Arbeitskopie (`write`, `exec`).
    #[must_use]
    pub fn schreibt(self) -> bool {
        matches!(self, Stufe::Schreiben | Stufe::Ausfuehren)
    }

    /// Fuehrt Befehle aus (`exec`).
    #[must_use]
    pub fn fuehrt_aus(self) -> bool {
        self == Stufe::Ausfuehren
    }
}

/// Werkzeuge von claude je Stufe (`--tools`). `LS` kennt claude 2.1.322 nicht
/// mehr; der Name bleibt in der Liste, die CLI ignoriert ihn.
pub const CLAUDE_LESEN_WERKZEUGE: [&str; 4] = ["Read", "Grep", "Glob", "LS"];
/// Werkzeuge von claude auf Stufe `write`.
pub const CLAUDE_SCHREIBEN_WERKZEUGE: [&str; 6] = ["Read", "Grep", "Glob", "LS", "Edit", "Write"];
/// Werkzeuge von claude auf Stufe `exec`.
pub const CLAUDE_AUSFUEHREN_WERKZEUGE: [&str; 7] =
    ["Read", "Grep", "Glob", "LS", "Edit", "Write", "Bash"];

/// Werkzeuge und Erlaubnisregeln von claude je Stufe. Die Dateiregeln erzeugt
/// Kalnor selbst; `Bash` laeuft nur in der Befehls-Sandbox ohne Netz.
#[must_use]
pub fn claude_werkzeuge(stufe: Stufe) -> (Vec<String>, Vec<String>) {
    let (tools, regeln): (&[&str], &[&str]) = match stufe {
        Stufe::Kein => (&[], &[]),
        Stufe::Lesen => (&CLAUDE_LESEN_WERKZEUGE, &["Read(./**)"]),
        Stufe::Schreiben => (&CLAUDE_SCHREIBEN_WERKZEUGE, &["Read(./**)", "Edit(./**)"]),
        Stufe::Ausfuehren => (
            &CLAUDE_AUSFUEHREN_WERKZEUGE,
            &["Read(./**)", "Edit(./**)", "Bash"],
        ),
    };
    (
        tools.iter().map(|t| (*t).to_owned()).collect(),
        regeln.iter().map(|t| (*t).to_owned()).collect(),
    )
}

const PROVIDER_LESEN_WERKZEUGE: [&str; 6] = [
    "read_file",
    "list_directory",
    "find_files",
    "repo_map",
    "search",
    "update_plan",
];
const PROVIDER_SCHREIBEN_WERKZEUGE: [&str; 8] = [
    "read_file",
    "list_directory",
    "find_files",
    "repo_map",
    "search",
    "update_plan",
    "write_file",
    "replace_file",
];
const PROVIDER_AUSFUEHREN_WERKZEUGE: [&str; 9] = [
    "read_file",
    "list_directory",
    "find_files",
    "repo_map",
    "search",
    "update_plan",
    "write_file",
    "replace_file",
    "execute_command",
];

/// Eine Zeile der Stufentabelle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StufenZeile {
    /// Die Stufe.
    pub stufe: Stufe,
    /// Beschriftung fuer die Oberflaeche.
    pub label: &'static str,
    /// Werkzeuge der Stufe (Anzeigenamen).
    pub werkzeuge: Vec<&'static str>,
    /// Netz fuer Befehle: `None` ohne Befehle, sonst ob Befehle Netz haben.
    pub befehle_netz: Option<bool>,
    /// Aenderungen landen in der Arbeitskopie.
    pub arbeitskopie: bool,
    /// Ehrlicher Hinweistext (Deutsch).
    pub hinweis: &'static str,
    /// Grund, warum die Stufe nicht verfuegbar ist.
    pub gesperrt: Option<String>,
}

/// Wo bwrap liegt; ohne bwrap gibt es ausser `none` keine Stufe.
const BWRAP: &str = "/usr/bin/bwrap";

/// Grund, warum eine Stufe fuer das Backend nicht verfuegbar ist.
#[must_use]
pub fn gesperrt_grund(_backend: Backend, stufe: Stufe) -> Option<String> {
    if stufe != Stufe::Kein && !std::path::Path::new(BWRAP).is_file() {
        return Some(format!(
            "{BWRAP} fehlt: ohne Sandbox laufen keine Werkzeuge"
        ));
    }
    None
}

/// Die Stufentabelle eines Backends (alle vier Stufen, auch gesperrte).
#[must_use]
pub fn tabelle(backend: Backend) -> Vec<StufenZeile> {
    STUFEN
        .iter()
        .map(|&stufe| {
            let mut zeile = zeile_ohne_sperre(backend, stufe);
            zeile.gesperrt = gesperrt_grund(backend, stufe);
            zeile
        })
        .collect()
}

type ZeilenWerte = (&'static str, Vec<&'static str>, Option<bool>, &'static str);

fn werte_agy(stufe: Stufe) -> ZeilenWerte {
    match stufe {
        Stufe::Lesen => (
            "Lesen",
            AGY_LESEN_WERKZEUGE.to_vec(),
            None,
            "Dateien lesen und suchen, nur lesend.",
        ),
        Stufe::Schreiben => {
            let mut werkzeuge = AGY_LESEN_WERKZEUGE.to_vec();
            werkzeuge.extend(AGY_SCHREIBEN_WERKZEUGE);
            (
                "Schreiben",
                werkzeuge,
                None,
                "Zusätzlich Dateien ändern, nur in der Arbeitskopie.",
            )
        }
        Stufe::Ausfuehren => {
            let mut werkzeuge = AGY_LESEN_WERKZEUGE.to_vec();
            werkzeuge.extend(AGY_SCHREIBEN_WERKZEUGE);
            werkzeuge.extend(AGY_AUSFUEHREN_WERKZEUGE);
            (
                "Ausführen",
                werkzeuge,
                Some(false),
                "Zusätzlich Befehle in der Terminal-Sandbox, Befehle ohne Netz.",
            )
        }
        Stufe::Kein => unreachable!("Stufe::Kein wird vorher behandelt"),
    }
}

fn zeile_ohne_sperre(backend: Backend, stufe: Stufe) -> StufenZeile {
    let (label, werkzeuge, befehle_netz, hinweis): ZeilenWerte = match (backend, stufe) {
        (_, Stufe::Kein) => (
            "Kein Zugriff",
            vec![],
            None,
            "Keine Werkzeuge: reines Gespräch, nichts wird gelesen oder geändert.",
        ),
        (Backend::Claude, Stufe::Lesen) => (
            "Lesen",
            CLAUDE_LESEN_WERKZEUGE.to_vec(),
            None,
            "Dateien lesen und suchen, nur lesend.",
        ),
        (Backend::Claude, Stufe::Schreiben) => (
            "Schreiben",
            CLAUDE_SCHREIBEN_WERKZEUGE.to_vec(),
            None,
            "Zusätzlich Dateien ändern, nur in der Arbeitskopie.",
        ),
        (Backend::Claude, Stufe::Ausfuehren) => (
            "Ausführen",
            CLAUDE_AUSFUEHREN_WERKZEUGE.to_vec(),
            Some(false),
            "Zusätzlich Befehle (Bash) in der Sandbox, Befehle ohne Netz.",
        ),
        (Backend::Codex, Stufe::Lesen) => (
            "Lesen",
            vec!["Shell (nur lesen)"],
            None,
            "Codex liest über Befehle in einer Nur-Lese-Sandbox.",
        ),
        (Backend::Codex, Stufe::Schreiben) => (
            "Schreiben (Codex schreibt über Befehle)",
            vec!["Shell (Arbeitskopie, ohne Netz)"],
            Some(false),
            "Codex schreibt nur über Befehle in der Sandbox, Befehle ohne Netz; \
             Änderungen landen in der Arbeitskopie.",
        ),
        (Backend::Codex, Stufe::Ausfuehren) => (
            "Ausführen (Codex führt über Befehle aus)",
            vec!["Shell (Arbeitskopie, ohne Netz)"],
            Some(false),
            "Wie Schreiben: Befehle in der Sandbox ohne Netz (Befehlsnetz nur mit --allow-command-net).",
        ),
        (Backend::Agy, s) => werte_agy(s),
        (_, Stufe::Lesen) => (
            "Lesen",
            PROVIDER_LESEN_WERKZEUGE.to_vec(),
            None,
            "Dateien lesen und suchen, nur lesend.",
        ),
        (_, Stufe::Schreiben) => (
            "Schreiben",
            PROVIDER_SCHREIBEN_WERKZEUGE.to_vec(),
            None,
            "Zusätzlich Dateien ändern, nur in der Arbeitskopie.",
        ),
        (_, Stufe::Ausfuehren) => (
            "Ausführen",
            PROVIDER_AUSFUEHREN_WERKZEUGE.to_vec(),
            Some(false),
            "Zusätzlich Befehle in der Sandbox, Befehle ohne Netz.",
        ),
    };
    StufenZeile {
        stufe,
        label,
        werkzeuge,
        befehle_netz,
        arbeitskopie: stufe.schreibt(),
        hinweis,
        gesperrt: None,
    }
}

/// Alle vier Stufennamen (auch gesperrte), in fester Reihenfolge.
#[must_use]
pub fn stufen_namen(backend: Backend) -> Vec<&'static str> {
    tabelle(backend).iter().map(|z| z.stufe.name()).collect()
}

/// Ob die Stufe des Backends gewaehlt werden darf (bekannt und nicht gesperrt).
#[must_use]
pub fn erlaubt(backend: Backend, stufe: &str) -> bool {
    Stufe::parsen(stufe).is_some_and(|s| gesperrt_grund(backend, s).is_none())
}

/// Ob ein Lauf auf dieser Stufe Netz fuer Befehle hat (Trifecta-Regel
/// `lauf_hat_netz`). Standardmaessig haben Befehle auf keiner Stufe und bei
/// keinem Backend Netz; nur `codex` auf `exec` mit ausdruecklichem
/// `--allow-command-net` schaltet Befehlsnetz frei.
#[must_use]
pub fn lauf_hat_netz(backend: Backend, stufe: Stufe, befehle_netz_erlaubt: bool) -> bool {
    backend == Backend::Codex && stufe == Stufe::Ausfuehren && befehle_netz_erlaubt
}

/// Der `access`-Block der Backend-Liste (Web-API).
#[must_use]
pub fn access_json(backend: Backend) -> Value {
    let zeilen = tabelle(backend);
    let objekt = |f: &dyn Fn(&StufenZeile) -> Value| -> Value {
        let mut m = serde_json::Map::new();
        for z in &zeilen {
            m.insert(z.stufe.name().to_owned(), f(z));
        }
        Value::Object(m)
    };
    let mut gesperrt = serde_json::Map::new();
    for z in &zeilen {
        if let Some(grund) = &z.gesperrt {
            gesperrt.insert(z.stufe.name().to_owned(), json!(grund));
        }
    }
    json!({
        "levels": zeilen.iter().map(|z| z.stufe.name()).collect::<Vec<_>>(),
        "default": STANDARD_STUFE.name(),
        "tools": objekt(&|z| json!(z.werkzeuge)),
        "labels": objekt(&|z| json!(z.label)),
        "notes": objekt(&|z| json!(z.hinweis)),
        "commands_network": objekt(&|z| json!(z.befehle_netz)),
        "working_copy": objekt(&|z| json!(z.arbeitskopie)),
        "blocked": Value::Object(gesperrt),
        "direct": false,
    })
}

/// Text der Stufentabelle fuer `/access` im Chat und die Funktionsliste.
#[must_use]
pub fn tabelle_text(backend: Backend) -> String {
    let mut text = String::new();
    for z in tabelle(backend) {
        let netz = match z.befehle_netz {
            None => "keine Befehle",
            Some(false) => "Befehle ohne Netz",
            Some(true) => "Befehle mit Netz",
        };
        let sperre = z
            .gesperrt
            .as_ref()
            .map_or_else(String::new, |g| format!(" [gesperrt: {g}]"));
        text.push_str(&format!(
            "  {:<5} {} - {}{}\n",
            z.stufe.name(),
            z.label,
            if z.werkzeuge.is_empty() {
                "keine Werkzeuge".to_owned()
            } else {
                format!("{}; {netz}", z.werkzeuge.join(", "))
            },
            sperre
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alle_backends_haben_dieselben_vier_stufen() {
        for backend in Backend::alle().iter().copied() {
            let namen = stufen_namen(backend);
            assert_eq!(namen, vec!["none", "read", "write", "exec"], "{backend:?}");
            for stufe in ["none", "read", "write", "exec"] {
                if std::path::Path::new(BWRAP).is_file() {
                    assert!(erlaubt(backend, stufe), "{backend:?} {stufe}");
                }
            }
            assert!(!erlaubt(backend, "root"));
            assert!(!erlaubt(backend, ""));
        }
    }

    #[test]
    fn none_hat_nie_werkzeuge_und_schreiben_geht_in_die_arbeitskopie() {
        for backend in Backend::alle().iter().copied() {
            let t = tabelle(backend);
            assert!(t[0].werkzeuge.is_empty());
            assert!(!t[0].arbeitskopie && !t[1].arbeitskopie);
            assert!(t[2].arbeitskopie && t[3].arbeitskopie);
            assert_eq!(access_json(backend)["direct"], json!(false));
        }
    }

    #[test]
    fn befehle_ohne_netz_auf_allen_stufen_und_netz_nur_mit_flag_bei_codex_exec() {
        for backend in Backend::alle().iter().copied() {
            for stufe in STUFEN {
                assert!(!lauf_hat_netz(backend, stufe, false));
                assert_eq!(
                    lauf_hat_netz(backend, stufe, true),
                    backend == Backend::Codex && stufe == Stufe::Ausfuehren
                );
            }
        }
        let codex = tabelle(Backend::Codex);
        assert_eq!(codex[2].befehle_netz, Some(false));
        assert_eq!(codex[3].befehle_netz, Some(false));
        assert!(codex[2].label.contains("Codex schreibt über Befehle"));
    }

    #[test]
    fn claude_werkzeuge_je_stufe() {
        assert_eq!(claude_werkzeuge(Stufe::Kein), (vec![], vec![]));
        let (t, r) = claude_werkzeuge(Stufe::Lesen);
        assert_eq!(t, ["Read", "Grep", "Glob", "LS"]);
        assert_eq!(r, ["Read(./**)"]);
        let (t, r) = claude_werkzeuge(Stufe::Schreiben);
        assert!(t.contains(&"Edit".to_owned()) && t.contains(&"Write".to_owned()));
        assert!(!t.contains(&"Bash".to_owned()));
        assert_eq!(r, ["Read(./**)", "Edit(./**)"]);
        let (t, r) = claude_werkzeuge(Stufe::Ausfuehren);
        assert!(t.contains(&"Bash".to_owned()));
        assert_eq!(r, ["Read(./**)", "Edit(./**)", "Bash"]);
    }
}
