//! Parser der Slash-Befehle von `kalnor chat`.

/// Ein erkannter Slash-Befehl.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slash {
    /// Zeigt die Hilfe zu den verfügbaren Slash-Befehlen.
    Help,
    /// Fügt ein Bild aus der Zwischenablage an den nächsten Auftrag an.
    Image,
    /// Vorbelegte Folgeaufträge oder eine leere interaktive Sammlung.
    Queue(Vec<String>),
    /// Startet eine neue Unterhaltung und leert die Ansicht (`/clear`, `/new`).
    New,
    /// Leert nur die sichtbare Bildschirmansicht; Gespräch bleibt erhalten (`/cls`, `/clean`).
    Cls,
    /// Zeigt die letzten Läufe (optional gefiltert nach Anzahl oder Suchbegriff).
    Runs(Option<String>),
    /// Zeigt den aktuellen Status der Unterhaltung und Sitzung.
    Status,
    /// Zeigt die bisher angefallenen Kosten.
    Cost,
    /// Beendet den interaktiven Chat.
    Quit,
    /// Wählt ein Modell oder listet verfügbare Modelle auf.
    Model(Option<String>),
    /// Wählt ein Backend oder listet verfügbare Backends auf.
    Backend(Option<String>),
    /// Wählt die Zugriffsstufe oder zeigt die aktuelle Stufe.
    Access(Option<String>),
    /// `None` zeigt die Stufe, `Some("off")` schaltet sie ab.
    Reasoning(Option<String>),
    /// Zeigt die ausstehenden Änderungen der Arbeitskopie.
    Changes,
    /// Mit `yes` entfaellt die Rueckfrage.
    Apply {
        /// Überspringt die interaktive Bestätigungsfrage.
        ja: bool,
    },
    /// Verwirft ausstehende Änderungen der Arbeitskopie.
    Discard {
        /// Überspringt die interaktive Bestätigungsfrage.
        ja: bool,
    },
    /// Ohne Argument: Liste und Auswahl; sonst `NAMEN`, `none` oder `write NAMEN|none`.
    Mcp(Vec<String>),
    /// Ohne Argument: Liste und Auswahl; sonst `all`, `none` oder Namen.
    Skills(Vec<String>),
}

/// Name, Argument-Hinweis und Kurzbeschreibung fuer `/help` und die Vervollstaendigung.
pub const BEFEHLE: &[(&str, &str, &str)] = &[
    (
        "/model",
        "[id]",
        "Select model (no arg: interactive picker)",
    ),
    (
        "/backend",
        "[name]",
        "Select backend (no arg: interactive picker)",
    ),
    ("/access", "none|read|write|exec", "Tool access level"),
    (
        "/reasoning",
        "[level|off]",
        "Show or set reasoning effort (alias /effort)",
    ),
    ("/changes", "", "Show open workcopy changes"),
    ("/apply", "[yes]", "Apply changes to working directory"),
    ("/discard", "[yes]", "Discard changes"),
    ("/cost", "", "Usage for this conversation and today"),
    ("/status", "", "Backend, model, access, directory, quota"),
    (
        "/clear",
        "",
        "Start a new conversation and clear screen (alias /new)",
    ),
    (
        "/cls",
        "",
        "Clear screen only; keep current conversation (aliases /clean, /redraw)",
    ),
    ("/runs", "[run-id]", "List and open saved runs"),
    (
        "/mcp",
        "[NAMES|none|write NAMES]",
        "Select MCP servers (no arg: list)",
    ),
    (
        "/skills",
        "[all|none|NAMES]",
        "Select skills (no arg: list)",
    ),
    ("/image", "", "Attach PNG from clipboard"),
    (
        "/queue",
        "[one prompt per line]",
        "Queue and run up to ten follow-up prompts",
    ),
    ("/help", "", "Show this overview"),
    ("/exit", "", "Exit session (alias /quit)"),
];

const ZUGRIFFE: &[&str] = &["none", "read", "write", "exec"];
const REASONING: &[&str] = &["low", "medium", "high", "xhigh", "max", "off"];

pub(super) fn argumentwerte(
    befehl: &str,
    backends: &[&'static str],
    effort_stufen: &[&'static str],
) -> Vec<&'static str> {
    match befehl {
        "/backend" => backends.to_vec(),
        "/access" => ZUGRIFFE.to_vec(),
        "/reasoning" | "/effort" => effort_stufen.iter().copied().chain(["off"]).collect(),
        "/apply" | "/discard" => vec!["yes"],
        "/mcp" => vec!["none", "write"],
        "/skills" => vec!["all", "none"],
        _ => Vec::new(),
    }
}

/// Ergebnis der Eingabe-Analyse.
#[derive(Debug, PartialEq, Eq)]
pub enum Analyse {
    /// Normaler Auftrag (auch `//text` fuer einen Auftrag mit fuehrendem `/`).
    Auftrag(String),
    /// Erkannter Slash-Befehl.
    Befehl(Slash),
    /// Fehlerhafter Slash-Befehl mit Meldung fuer den Menschen.
    Fehler(String),
}

/// Zerlegt eine Eingabezeile.
///
/// Ein Slash-Befehl ist `/name` als erstes Wort aus Buchstaben. Pfade wie
/// `/etc/hosts read this` und `//text` bleiben Auftraege.
#[must_use]
pub fn analysieren(zeile: &str) -> Analyse {
    let text = zeile.trim();
    if let Some(rest) = text.strip_prefix("//") {
        return Analyse::Auftrag(format!("/{rest}"));
    }
    let Some(ohne) = text.strip_prefix('/') else {
        return Analyse::Auftrag(zeile.to_owned());
    };
    let (name, rest) = match ohne.split_once(char::is_whitespace) {
        Some((name, rest)) => (name, rest.trim()),
        None => (ohne, ""),
    };
    if name.is_empty() || !name.chars().all(|zeichen| zeichen.is_ascii_alphabetic()) {
        return Analyse::Auftrag(zeile.to_owned());
    }
    if name == "queue" {
        use super::warteliste::MAX_AUFTRAEGE;
        let mut auftraege = Vec::new();
        for auftrag in rest.lines().map(str::trim).filter(|text| !text.is_empty()) {
            if auftraege.len() == MAX_AUFTRAEGE {
                return Analyse::Fehler(format!(
                    "/queue accepts at most {MAX_AUFTRAEGE} prompts, one per line."
                ));
            }
            auftraege.push(auftrag.to_owned());
        }
        return Analyse::Befehl(Slash::Queue(auftraege));
    }
    let args: Vec<&str> = rest.split_whitespace().collect();
    let keine = |befehl: Slash| -> Analyse {
        if args.is_empty() {
            Analyse::Befehl(befehl)
        } else {
            Analyse::Fehler(format!("/{name} does not accept arguments"))
        }
    };
    let eines = |stufen: &[&str], bauen: fn(Option<String>) -> Slash| -> Analyse {
        match args.as_slice() {
            [] => Analyse::Befehl(bauen(None)),
            [wert] if stufen.is_empty() || stufen.contains(wert) => {
                Analyse::Befehl(bauen(Some((*wert).to_owned())))
            }
            [wert] => Analyse::Fehler(format!(
                "/{name}: invalid value `{wert}` (allowed: {})",
                stufen.join(", ")
            )),
            _ => Analyse::Fehler(format!("/{name} accepts at most one argument")),
        }
    };
    let bestaetigung = |bauen: fn(bool) -> Slash| -> Analyse {
        match args.as_slice() {
            [] => Analyse::Befehl(bauen(false)),
            ["yes"] => Analyse::Befehl(bauen(true)),
            _ => Analyse::Fehler(format!("/{name}: only `yes` is allowed")),
        }
    };
    match name {
        "help" | "h" => keine(Slash::Help),
        "image" => keine(Slash::Image),
        "clear" | "new" => keine(Slash::New),
        "cls" | "clean" | "redraw" => keine(Slash::Cls),
        "runs" => eines(&[], Slash::Runs),
        "status" => keine(Slash::Status),
        "cost" => keine(Slash::Cost),
        "exit" | "quit" => keine(Slash::Quit),
        "changes" => keine(Slash::Changes),
        "mcp" => Analyse::Befehl(Slash::Mcp(args.iter().map(|a| (*a).to_owned()).collect())),
        "skills" => Analyse::Befehl(Slash::Skills(
            args.iter().map(|a| (*a).to_owned()).collect(),
        )),
        "model" => eines(&[], Slash::Model),
        "backend" => eines(&crate::backend::Backend::namen(), Slash::Backend),
        "access" => eines(ZUGRIFFE, Slash::Access),
        "reasoning" | "effort" => eines(REASONING, Slash::Reasoning),
        "apply" => bestaetigung(|ja| Slash::Apply { ja }),
        "discard" => bestaetigung(|ja| Slash::Discard { ja }),
        _ => Analyse::Fehler(format!("Unknown command: /{name} (see /help)")),
    }
}

/// Tastaturkürzel für `/help` und den interaktiven Hilfe-Dialog.
pub(super) const TASTEN_HILFE: &[(&str, &str)] = &[
    ("F1", "Open interactive help dialog"),
    ("Tab", "Complete command or argument"),
    ("Up/Down", "Browse input history (or pick in overlays)"),
    ("PgUp/PgDn", "Scroll conversation or dialog"),
    ("Alt+Enter", "New line"),
    ("Ctrl+L", "Force atomic screen redraw"),
    ("Ctrl+V", "Paste image at cursor"),
    ("Ctrl+W", "Delete word left"),
    ("Ctrl+C", "Clear draft / cancel run"),
    ("Ctrl+D", "Exit session"),
    ("F4", "Toggle voice dictation"),
];

/// Anhänge und Eingabesyntax für `/help` und den interaktiven Hilfe-Dialog.
pub(super) const SYNTAX_HILFE: &[(&str, &str)] = &[
    ("@path", "Attach file or folder"),
    ("//text", "Send prompt with leading /"),
];

/// Text von `/help`.
#[must_use]
pub fn hilfe_text() -> String {
    let mut text = String::from("Slash commands\n\n");
    for (name, argument, beschreibung) in BEFEHLE {
        text.push_str(&format!("  {name:<11} {beschreibung}\n"));
        if !argument.is_empty() {
            text.push_str(&format!("              {argument}\n"));
        }
    }
    text.push_str("\nKeys\n\n");
    for (taste, beschreibung) in TASTEN_HILFE {
        text.push_str(&format!("  {taste:<11} {beschreibung}\n"));
    }
    text.push_str("\nAttachments and text\n\n");
    for (syntax, beschreibung) in SYNTAX_HILFE {
        text.push_str(&format!("  {syntax:<11} {beschreibung}\n"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn befehl(zeile: &str) -> Slash {
        match analysieren(zeile) {
            Analyse::Befehl(slash) => slash,
            anderes => panic!("{zeile}: {anderes:?}"),
        }
    }

    #[test]
    fn einfache_befehle() {
        assert_eq!(befehl("/help"), Slash::Help);
        assert_eq!(befehl("  /new  "), Slash::New);
        assert_eq!(befehl("/clear"), Slash::New);
        assert_eq!(befehl("/cls"), Slash::Cls);
        assert_eq!(befehl("/clean"), Slash::Cls);
        assert_eq!(befehl("/redraw"), Slash::Cls);
        assert_eq!(befehl("/quit"), Slash::Quit);
        assert_eq!(befehl("/changes"), Slash::Changes);
        assert_eq!(befehl("/cost"), Slash::Cost);
        assert_eq!(befehl("/status"), Slash::Status);
        assert_eq!(befehl("/mcp"), Slash::Mcp(vec![]));
        assert_eq!(befehl("/skills"), Slash::Skills(vec![]));
        assert_eq!(
            befehl("/mcp write gridcraft"),
            Slash::Mcp(vec!["write".to_owned(), "gridcraft".to_owned()])
        );
        assert_eq!(befehl("/skills all"), Slash::Skills(vec!["all".to_owned()]));
    }

    #[test]
    fn befehle_mit_argument() {
        assert_eq!(befehl("/model"), Slash::Model(None));
        assert_eq!(
            befehl("/model ollama:qwen3:8b"),
            Slash::Model(Some("ollama:qwen3:8b".to_owned()))
        );
        assert_eq!(
            befehl("/backend local"),
            Slash::Backend(Some("local".to_owned()))
        );
        assert_eq!(
            befehl("/access write"),
            Slash::Access(Some("write".to_owned()))
        );
        assert_eq!(
            befehl("/reasoning off"),
            Slash::Reasoning(Some("off".to_owned()))
        );
        assert_eq!(befehl("/apply"), Slash::Apply { ja: false });
        assert_eq!(befehl("/apply yes"), Slash::Apply { ja: true });
        assert_eq!(befehl("/discard yes"), Slash::Discard { ja: true });
    }

    #[test]
    fn queue_erhaelt_reihenfolge_und_setzt_ein_limit() {
        assert_eq!(befehl("/queue"), Slash::Queue(vec![]));
        assert_eq!(
            befehl("/queue first prompt\n\n /new "),
            Slash::Queue(vec!["first prompt".into(), "/new".into()])
        );
        for anzahl in [9, 10] {
            let zeile = format!("/queue{}", "\nα".repeat(anzahl));
            assert_eq!(befehl(&zeile), Slash::Queue(vec!["α".into(); anzahl]));
        }
        assert!(matches!(
            analysieren(&format!("/queue{}", "\nα".repeat(11))),
            Analyse::Fehler(_)
        ));
    }

    #[test]
    fn fehlerhafte_befehle() {
        for zeile in [
            "/access root",
            "/backend gpt",
            "/reasoning ultra",
            "/new now",
            "/clear now",
            "/cls extra",
            "/model a b",
            "/apply sure",
            "/bogus",
        ] {
            assert!(matches!(analysieren(zeile), Analyse::Fehler(_)), "{zeile}");
        }
    }

    #[test]
    fn pfade_und_text_bleiben_auftraege() {
        for zeile in ["read this file", "/etc/hosts explain", "/ alone", "/1", "/"] {
            assert_eq!(
                analysieren(zeile),
                Analyse::Auftrag(zeile.to_owned()),
                "{zeile}"
            );
        }
        assert_eq!(
            analysieren("//help me"),
            Analyse::Auftrag("/help me".to_owned())
        );
    }

    #[test]
    fn alle_befehle_der_hilfe_sind_parsebar() {
        for (name, _, _) in BEFEHLE {
            assert!(matches!(analysieren(name), Analyse::Befehl(_)), "{name}");
        }
    }
}
