//! Schutz der Terminalausgabe vor Steuersequenzen in fremdem Text.
//!
//! Modell-, Werkzeug- und Anbietertext ist nicht vertrauenswuerdig: ANSI-Sequenzen
//! (OSC 52 Zwischenablage, OSC 8 Links, CSI Cursor/Loeschen, Titel) koennen die
//! Anzeige faelschen oder Daten schreiben. Gilt nur fuer die Terminalausgabe;
//! Ledger und Sitzung bleiben unveraendert.

use std::borrow::Cow;

use kalnor_provider::freigabe::ist_bidi;
pub use kalnor_provider::freigabe::json_zeile;

/// Zeichen, die allein (ohne Sequenz) verworfen werden.
fn ist_steuer(zeichen: char) -> bool {
    (zeichen.is_control() && zeichen != '\n' && zeichen != '\t') || ist_bidi(zeichen)
}

/// Zustand der Sequenzerkennung (iterativ, keine Rekursion).
#[derive(Clone, Copy)]
enum Zustand {
    Normal,
    /// Nach ESC.
    Esc,
    /// In CSI-Parametern.
    Csi,
    /// In OSC (`bel_beendet`) oder DCS/SOS/PM/APC bis ST.
    Zeichenkette {
        bel_beendet: bool,
    },
    /// In einer Zeichenkette nach ESC (`\` ergibt ST).
    ZeichenketteEsc,
}

/// Entfernt Steuerzeichen und komplette Escape-Sequenzen. Erlaubt bleiben `\n` und `\t`.
///
/// Entfernt: C0 (ausser `\n`, `\t`; auch `\r`, ESC, BEL), DEL, C1 (U+0080..U+009F),
/// komplette CSI-/OSC-/DCS-/SOS-/PM-/APC-Sequenzen samt Inhalt sowie Bidi-Overrides.
/// Eine Sequenz ohne Ende verwirft den Rest; ein Steuerzeichen bricht CSI und ESC-Folgen ab.
#[must_use]
pub fn terminal_sicher(text: &str) -> Cow<'_, str> {
    bereinigen(text, false)
}

/// Wie [`terminal_sicher`], fuer einzeilige Kontexte (Dateinamen, Pfade, Prompts):
/// `\n`, `\r` und `\t` werden zusaetzlich sichtbar als Literal `\n`, `\r`, `\t`
/// ausgegeben, damit fremder Text keine Zeilen vortaeuschen kann.
#[must_use]
pub fn terminal_sicher_zeile(text: &str) -> Cow<'_, str> {
    bereinigen(text, true)
}

/// Wie [`terminal_sicher`], fuer mehrzeilige Fehlermeldungen: jede Folgezeile steht
/// eingerueckt (mindestens zwei Leerzeichen, leere Zeilen bleiben leer). Nur die erste Zeile
/// beginnt am Zeilenanfang; fremder Text, der in eine Meldung gelangt (Antwort eines
/// Servers, Log eines Fremdprogramms), kann so keine eigene Kalnor-Zeile vortaeuschen.
#[must_use]
pub fn meldung_sicher(text: &str) -> String {
    let gefiltert = terminal_sicher(text);
    let mut zeilen = gefiltert.split('\n');
    let mut aus = String::with_capacity(gefiltert.len() + 8);
    aus.push_str(zeilen.next().unwrap_or_default());
    for zeile in zeilen {
        aus.push('\n');
        if !zeile.is_empty() && !zeile.starts_with("  ") {
            aus.push_str("  ");
        }
        aus.push_str(zeile);
    }
    aus
}

/// Schreibt eine Zeile auf `stdout` ohne Panic bei geschlossenem Pipe-Leser (`EPIPE`).
/// Liefert `Ok(false)`, wenn die Gegenseite geschlossen hat (`BrokenPipe`), sonst `Ok(true)`.
///
/// # Errors
///
/// Gibt I/O-Fehler beim Schreiben auf `stdout` zurück, außer `BrokenPipe`.
pub fn stdout_zeile(zeile: impl std::fmt::Display) -> std::io::Result<bool> {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    match writeln!(out, "{zeile}") {
        Ok(()) => Ok(true),
        Err(fehler) if fehler.kind() == std::io::ErrorKind::BrokenPipe => Ok(false),
        Err(fehler) => Err(fehler),
    }
}

/// Schreibt einen Textblock auf `stdout` ohne Panic bei geschlossenem Pipe-Leser (`EPIPE`).
/// Liefert `Ok(false)`, wenn die Gegenseite geschlossen hat (`BrokenPipe`), sonst `Ok(true)`.
///
/// # Errors
///
/// Gibt I/O-Fehler beim Schreiben auf `stdout` zurück, außer `BrokenPipe`.
pub fn stdout_text(text: &str) -> std::io::Result<bool> {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()) {
        Ok(()) => Ok(true),
        Err(fehler) if fehler.kind() == std::io::ErrorKind::BrokenPipe => Ok(false),
        Err(fehler) => Err(fehler),
    }
}

fn bereinigen(text: &str, einzeilig: bool) -> Cow<'_, str> {
    if !text
        .chars()
        .any(|c| ist_steuer(c) || (einzeilig && matches!(c, '\n' | '\t')))
    {
        return Cow::Borrowed(text);
    }
    let mut aus = String::with_capacity(text.len());
    let mut zustand = Zustand::Normal;
    let mut zeichen = text.chars().peekable();
    while let Some(&c) = zeichen.peek() {
        // `verbrauchen`: false = Zeichen im neuen Zustand erneut auswerten.
        let mut verbrauchen = true;
        zustand = match zustand {
            Zustand::Normal => match c {
                '\u{1b}' => Zustand::Esc,
                '\u{9b}' => Zustand::Csi,
                '\u{9d}' => Zustand::Zeichenkette { bel_beendet: true },
                '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => {
                    Zustand::Zeichenkette { bel_beendet: false }
                }
                '\n' | '\r' | '\t' if einzeilig => {
                    aus.push_str(match c {
                        '\n' => "\\n",
                        '\r' => "\\r",
                        _ => "\\t",
                    });
                    Zustand::Normal
                }
                c if ist_steuer(c) => Zustand::Normal,
                c => {
                    aus.push(c);
                    Zustand::Normal
                }
            },
            Zustand::Esc => match c {
                '[' => Zustand::Csi,
                ']' => Zustand::Zeichenkette { bel_beendet: true },
                'P' | 'X' | '^' | '_' => Zustand::Zeichenkette { bel_beendet: false },
                // Zwischenzeichen: Folge geht weiter.
                '\u{20}'..='\u{2f}' => Zustand::Esc,
                // Endzeichen einer kurzen Sequenz.
                '\u{30}'..='\u{7e}' => Zustand::Normal,
                _ => {
                    verbrauchen = false;
                    Zustand::Normal
                }
            },
            Zustand::Csi => match c {
                '\u{20}'..='\u{3f}' => Zustand::Csi,
                '\u{40}'..='\u{7e}' => Zustand::Normal,
                _ => {
                    verbrauchen = false;
                    Zustand::Normal
                }
            },
            Zustand::Zeichenkette { bel_beendet } => match c {
                '\u{7}' if bel_beendet => Zustand::Normal,
                '\u{9c}' | '\u{18}' | '\u{1a}' => Zustand::Normal,
                '\u{1b}' => Zustand::ZeichenketteEsc,
                _ => Zustand::Zeichenkette { bel_beendet },
            },
            Zustand::ZeichenketteEsc => {
                if c == '\\' {
                    Zustand::Normal
                } else {
                    // Anderes ESC beendet die Zeichenkette und beginnt eine neue Sequenz.
                    verbrauchen = false;
                    Zustand::Esc
                }
            }
        };
        if verbrauchen {
            zeichen.next();
        }
    }
    Cow::Owned(aus)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csi_farbe_verschwindet_ganz() {
        assert_eq!(terminal_sicher("a\x1b[31mrot\x1b[0mb"), "arotb");
        assert_eq!(terminal_sicher("\x1b[2J\x1b[Hx\x1b[1;32;4m"), "x");
    }

    #[test]
    fn osc52_mit_bel_und_st() {
        assert_eq!(terminal_sicher("a\x1b]52;c;ZXZpbA==\x07b"), "ab");
        assert_eq!(terminal_sicher("a\x1b]52;c;ZXZpbA==\x1b\\b"), "ab");
        assert_eq!(terminal_sicher("a\u{9d}52;c;ZXZpbA==\u{9c}b"), "ab");
    }

    #[test]
    fn osc8_link_wird_zu_klartext() {
        assert_eq!(
            terminal_sicher("\x1b]8;;https://boese.example\x1b\\harmlos\x1b]8;;\x1b\\"),
            "harmlos"
        );
    }

    #[test]
    fn titel_und_dcs_apc_verschwinden() {
        assert_eq!(terminal_sicher("\x1b]0;Titel\x07x"), "x");
        assert_eq!(terminal_sicher("\x1bPq#0;2\x1b\\x"), "x");
        assert_eq!(terminal_sicher("\x1b_Gf=100;AAAA\x1b\\x"), "x");
        assert_eq!(terminal_sicher("\x1b^privat\x1b\\x\x1bXsos\x1b\\y"), "xy");
    }

    #[test]
    fn c1_csi_und_c1_steuerzeichen() {
        assert_eq!(terminal_sicher("a\u{9b}31mb"), "ab");
        assert_eq!(terminal_sicher("a\u{85}\u{80}\u{8f}b"), "ab");
    }

    #[test]
    fn wagenruecklauf_und_c0_werden_entfernt() {
        assert_eq!(terminal_sicher("sicher\rBOESE"), "sicherBOESE");
        assert_eq!(terminal_sicher("a\x07b\x08c\x7fd\0e\x1b"), "abcde");
        assert_eq!(terminal_sicher("a\x1bcb"), "ab");
    }

    #[test]
    fn bidi_overrides_werden_entfernt() {
        assert_eq!(
            terminal_sicher("a\u{202E}b\u{202A}c\u{2066}d\u{2069}e"),
            "abcde"
        );
    }

    #[test]
    fn osc_mit_folgendem_esc_ohne_st() {
        assert_eq!(terminal_sicher("\x1b]0;t\x1b[31mrest"), "rest");
    }

    #[test]
    fn wiederholte_osc_beginne_ueberlaufen_den_stack_nicht() {
        let text = "\x1b]x".repeat(200_000);
        assert_eq!(terminal_sicher(&text), "");
        let text = format!("{}\n", "\x1b]x\x1b[".repeat(200_000));
        assert_eq!(terminal_sicher(&text), "\n");
    }

    #[test]
    fn zeile_macht_umbrueche_sichtbar() {
        assert_eq!(
            terminal_sicher_zeile("a\nM  fake.rs\r\tb\x1b[31m"),
            "a\\nM  fake.rs\\r\\tb"
        );
        assert!(matches!(terminal_sicher_zeile("glatt"), Cow::Borrowed(_)));
        assert_eq!(terminal_sicher("a\nb\t"), "a\nb\t");
    }

    #[test]
    fn meldung_rueckt_folgezeilen_ein() {
        assert_eq!(meldung_sicher("Kopf"), "Kopf");
        assert_eq!(
            meldung_sicher("Kopf\nlocal: erfunden\x1b[31m\n  schon\n\nrest\r"),
            "Kopf\n  local: erfunden\n  schon\n\n  rest"
        );
        // Ein Zeilenende am Schluss bleibt, ohne eine Scheinzeile zu erzeugen.
        assert_eq!(meldung_sicher("a\nb\n"), "a\n  b\n");
    }

    #[test]
    fn unterbrochene_csi_frisst_text_nicht() {
        assert_eq!(terminal_sicher("a\x1b[31\nb"), "a\nb");
        assert_eq!(terminal_sicher("a\x1b[31"), "a");
    }

    #[test]
    fn json_zeile_maskiert_auch_del_c1_und_bidi() {
        let wert = serde_json::json!({"n": "a\x1b[31m\x07\u{7f}\u{9b}31m\u{202e}b\nc", "z": 1});
        let zeile = json_zeile(&wert).unwrap();
        assert!(
            !zeile.chars().any(|c| c.is_control() || ist_bidi(c)),
            "{zeile:?}"
        );
        // Dasselbe JSON nach dem Lesen.
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&zeile).unwrap(),
            wert
        );
        assert_eq!(
            json_zeile(&serde_json::json!({"a": "ß 日本"})).unwrap(),
            r#"{"a":"ß 日本"}"#
        );
    }

    #[test]
    fn normaler_text_bleibt_unveraendert() {
        let text = "Grüße, Größe ß 日本語 🦀 \ttab\nzeile [31m ] 100%\n";
        assert!(matches!(terminal_sicher(text), Cow::Borrowed(_)));
        assert_eq!(terminal_sicher(text), text);
    }
}
