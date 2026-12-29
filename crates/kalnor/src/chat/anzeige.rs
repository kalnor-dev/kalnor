//! Ausgabe von `kalnor chat`: im TUI-Modus schreibt alles über einen einzigen
//! Ausgabekanal (`stderr`) in den atomaren Bildschirm-Renderer; ohne TUI bleiben
//! Antworttext auf `stdout` und Hinweise auf `stderr` getrennt (Skriptkompatibilität).

use std::cell::{Cell, RefCell};
use std::io::{IsTerminal as _, Write};
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::Command;

use kalnor_protocol::RunId;

use super::bildschirm::{Bildschirm, Stil};
use crate::fehler::Fehler;
use crate::terminal::terminal_sicher;

/// Laenge, bis zu der ein Rest ab einem ESC als angefangene Sequenz zurueckgehalten wird.
const SEQUENZ_HALT: usize = 128;

/// Ausgabekanal mit optionaler Farbe.
pub struct Anzeige {
    farbe: bool,
    gemeinsames_terminal: bool,
    bildschirm: Option<Bildschirm>,
    /// Auf stdout bzw. im Verlauf steht eine angefangene Zeile (Textdeltas ohne Zeilenende).
    offen: Cell<bool>,
    /// Angefangene Escape-Sequenz am Ende des letzten Deltas.
    ruhe: RefCell<String>,
}

impl Anzeige {
    /// `farbe`: nur auf einem Terminal und ohne `NO_COLOR`.
    #[must_use]
    pub fn neu(interaktiv: bool) -> Self {
        let farbe = interaktiv && std::env::var_os("NO_COLOR").is_none_or(|wert| wert.is_empty());
        Self {
            farbe,
            gemeinsames_terminal: interaktiv
                && std::io::stdout().is_terminal()
                && std::io::stderr().is_terminal(),
            bildschirm: None,
            offen: Cell::new(false),
            ruhe: RefCell::new(String::new()),
        }
    }

    /// Bindet den Bildschirm des Editors auch an den Ausgabekanal des Chats.
    pub(super) fn bildschirm_setzen(&mut self, bildschirm: Option<Bildschirm>) {
        self.bildschirm = bildschirm;
    }

    /// Bündelt mehrere Ausgaben zu einem einzigen synchronisierten Frame.
    pub(super) fn stapel_starten(&self) {
        if let Some(bild) = &self.bildschirm {
            bild.stapel_starten();
        }
    }

    /// Beendet einen Ausgabe-Stapel und rendert genau einmal, falls nötig.
    pub(super) fn stapel_beenden(&self) {
        if let Some(bild) = &self.bildschirm {
            let _ = bild.stapel_beenden(&mut std::io::stderr().lock());
        }
    }

    /// Leert nur die sichtbare Bildschirmansicht (`/cls`); Gespräch bleibt erhalten.
    pub(super) fn ansicht_leeren(&self) {
        if let Some(bild) = &self.bildschirm {
            let _ = bild.ansicht_leeren(&mut std::io::stderr().lock());
        }
    }

    /// Leert Verlauf und Bildschirmansicht vollständig (`/clear` / `/new`).
    pub(super) fn alles_leeren(&self) {
        if let Some(bild) = &self.bildschirm {
            let _ = bild.alles_leeren(&mut std::io::stderr().lock());
        }
    }

    /// Erzwingt ein vollständiges atomares Neuzeichnen (`Ctrl+L`).
    #[allow(dead_code)]
    pub(super) fn neu_zeichnen(&self) {
        if let Some(bild) = &self.bildschirm {
            let _ = bild.neu_zeichnen(&mut std::io::stderr().lock());
        }
    }

    /// Aktualisiert Projekt und Git-Branch im Kopf nach einem Auftrag.
    pub(super) fn projekt(&self, cwd: &Path) {
        if let Some(bild) = &self.bildschirm {
            let _ = bild.kopf(
                &mut std::io::stderr().lock(),
                &super::statuszeile::projekt(cwd),
            );
        }
    }

    /// Passt die laufende Ansicht auch dann an, wenn der Anbieter keine Ausgabe liefert.
    pub(super) fn groesse_pruefen(&self) {
        if let Some(bild) = &self.bildschirm
            && let Ok(groesse) = rustix::termios::tcgetwinsize(std::io::stderr())
        {
            let _ = bild.groesse(
                &mut std::io::stderr().lock(),
                groesse.ws_row,
                groesse.ws_col,
            );
        }
    }

    fn schreiben(&self, aus: &mut impl Write, stil: Stil, text: &str) {
        if let Some(bild) = &self.bildschirm {
            let _ = bild.verlauf(aus, text, stil);
        } else {
            let _ = aus.write_all(text.as_bytes());
        }
    }

    fn antwort_beginn(&self, aus: &mut impl Write, erste: bool) {
        if erste && !self.offen.get() {
            if self.bildschirm.is_some() {
                self.schreiben(aus, Stil::Akzent, "Kalnor\n");
            } else if self.farbe {
                let _ = writeln!(aus);
            }
        }
    }

    /// Ein Textdelta der laufenden Antwort.
    pub fn antwort_delta(&self, text: &str, erste: bool) {
        if self.bildschirm.is_some() {
            self.antwort_delta_in(&mut std::io::stderr().lock(), text, erste);
        } else {
            self.antwort_delta_in(&mut std::io::stdout().lock(), text, erste);
        }
    }

    fn antwort_delta_in(&self, aus: &mut impl Write, text: &str, erste: bool) {
        let mut puffer = self.ruhe.take();
        puffer.push_str(text);
        if let Some(pos) = puffer.rfind('\u{1b}')
            && puffer.len() - pos < SEQUENZ_HALT
            && !puffer[pos..].contains('\n')
        {
            *self.ruhe.borrow_mut() = puffer.split_off(pos);
        }
        let sicher = terminal_sicher(&puffer);
        if sicher.is_empty() {
            return;
        }
        self.antwort_beginn(aus, erste);
        self.schreiben(aus, Stil::Text, &sicher);
        let _ = aus.flush();
        self.offen.set(!sicher.ends_with('\n'));
    }

    /// Schliesst eine angefangene Zeile der Textdeltas.
    pub fn absatz_schliessen(&self) {
        if self.bildschirm.is_some() {
            self.absatz_schliessen_in(&mut std::io::stderr().lock());
        } else {
            self.absatz_schliessen_in(&mut std::io::stdout().lock());
        }
    }

    fn absatz_schliessen_in(&self, aus: &mut impl Write) {
        let rest = self.ruhe.take();
        let sicher = terminal_sicher(&rest);
        if !sicher.is_empty() {
            self.schreiben(aus, Stil::Text, &sicher);
            self.offen.set(!sicher.ends_with('\n'));
        }
        if self.offen.replace(false) {
            self.schreiben(aus, Stil::Text, "\n");
        }
        let _ = aus.flush();
    }

    fn stderr(&self, stil: Stil, text: &str) {
        if (self.gemeinsames_terminal || self.bildschirm.is_some())
            && (self.offen.get() || !self.ruhe.borrow().is_empty())
        {
            self.absatz_schliessen();
        }
        self.stderr_in(&mut std::io::stderr().lock(), stil, text);
    }

    fn stderr_in(&self, aus: &mut impl Write, stil: Stil, text: &str) {
        let text = terminal_sicher(text);
        if let Some(bild) = &self.bildschirm {
            let _ = bild.verlauf(aus, &format!("{text}\n"), stil);
        } else if self.farbe {
            let code = match stil {
                Stil::Text => "0",
                Stil::Leise => "2",
                Stil::Akzent => "1",
                Stil::Fehler => "31",
            };
            let _ = writeln!(aus, "\x1b[{code}m{text}\x1b[0m");
        } else {
            let _ = writeln!(aus, "{text}");
        }
    }

    /// Text der Antwort; vor der ersten Antwort eines Laufs eine Leerzeile/Kopfzeile.
    pub fn antwort(&self, text: &str, erste: bool) {
        if self.bildschirm.is_some() {
            self.antwort_in(&mut std::io::stderr().lock(), text, erste);
        } else {
            self.antwort_in(&mut std::io::stdout().lock(), text, erste);
        }
    }

    fn antwort_in(&self, aus: &mut impl Write, text: &str, erste: bool) {
        self.absatz_schliessen_in(aus);
        let text = terminal_sicher(text);
        self.antwort_beginn(aus, erste);
        if text.ends_with('\n') {
            self.schreiben(aus, Stil::Text, &text);
        } else {
            self.schreiben(aus, Stil::Text, &format!("{text}\n"));
        }
        let _ = aus.flush();
    }

    /// Eine Werkzeugzeile: Werkzeug, Ziel, Dauer.
    pub fn werkzeug(&self, name: &str, ziel: &str, dauer: &str, fehler: bool) {
        let mut zeile = format!("  > {name}");
        if !ziel.is_empty() {
            zeile.push(' ');
            zeile.push_str(ziel);
        }
        if !dauer.is_empty() {
            zeile.push_str(&format!("  ({dauer})"));
        }
        if fehler {
            zeile.push_str("  [Error]");
        }
        self.stderr(if fehler { Stil::Fehler } else { Stil::Leise }, &zeile);
    }

    /// Überschrift der interaktiven Sitzung.
    pub fn titel(&self, text: &str) {
        self.stderr(Stil::Akzent, text);
    }

    /// Kurze Fusszeile nach einem Lauf.
    pub fn fusszeile(&self, text: &str) {
        self.stderr(Stil::Leise, &format!("[{text}]"));
    }

    /// Hinweis (gedaempft).
    pub fn hinweis(&self, text: &str) {
        self.stderr(Stil::Leise, text);
    }

    /// Fehlermeldung.
    pub fn fehler(&self, text: &str) {
        self.stderr(Stil::Fehler, text);
    }

    /// Ausgabe eines Befehls (Listen, Status) nach stdout bzw. in den TUI-Verlauf.
    pub fn zeile(&self, text: &str) {
        let sicher = format!("{}\n", terminal_sicher(text));
        if self.bildschirm.is_some() {
            let mut aus = std::io::stderr().lock();
            self.schreiben(&mut aus, Stil::Text, &sicher);
            let _ = aus.flush();
        } else {
            let mut aus = std::io::stdout().lock();
            self.schreiben(&mut aus, Stil::Text, &sicher);
            let _ = aus.flush();
        }
    }

    /// Leitet die Ausgabe der Arbeitskopiebefehle in dieselbe Ansicht wie die
    /// Freigabe.
    ///
    /// # Errors
    /// Gibt Fehler beim Aufloesen oder Starten des ausfuehrbaren Programms
    /// weiter. Die regulaeren Exitcodes (etwa bei Konflikten) bleiben erhalten.
    pub(super) fn arbeitskopie(
        &self,
        run: &RunId,
        argumente: &[&'static str],
    ) -> Result<i32, Fehler> {
        let ausgabe = Command::new(std::env::current_exe()?)
            .args(argumente)
            .arg(run.as_str())
            .process_group(0)
            .output()?;
        self.stapel_starten();
        if !ausgabe.stdout.is_empty() {
            let text = String::from_utf8_lossy(&ausgabe.stdout);
            let sicher = terminal_sicher(&text);
            if self.bildschirm.is_some() {
                self.schreiben(&mut std::io::stderr().lock(), Stil::Text, &sicher);
            } else {
                self.schreiben(&mut std::io::stdout().lock(), Stil::Text, &sicher);
            }
        }
        if !ausgabe.stderr.is_empty() {
            let text = String::from_utf8_lossy(&ausgabe.stderr);
            self.fehler(text.trim_end_matches('\n'));
        }
        self.stapel_beenden();
        Ok(ausgabe.status.code().unwrap_or(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOESE: &str = "ok\x1b]52;c;ZXZpbA==\x07\x1b[2J\rUEBER\u{202E}x";

    #[test]
    fn antwort_filtert_steuerzeichen() {
        let anzeige = Anzeige::neu(false);
        let mut aus = Vec::new();
        anzeige.antwort_in(&mut aus, BOESE, true);
        assert_eq!(String::from_utf8(aus).expect("utf8"), "okUEBERx\n");
    }

    #[test]
    fn deltas_halten_zerlegte_sequenzen_zurueck_und_schliessen_die_zeile() {
        let anzeige = Anzeige::neu(false);
        let mut aus = Vec::new();
        let teile = [
            "Hallo \x1b",
            "]52;c;ZXZp",
            "bA==\x07 Welt",
            "\x1b[2",
            "J ende",
        ];
        for teil in teile {
            anzeige.antwort_delta_in(&mut aus, teil, true);
        }
        anzeige.absatz_schliessen_in(&mut aus);
        assert_eq!(String::from_utf8(aus).expect("utf8"), "Hallo  Welt ende\n");
        let mut leer = Vec::new();
        anzeige.absatz_schliessen_in(&mut leer);
        assert!(leer.is_empty());
        let mut gemischt = Vec::new();
        anzeige.antwort_delta_in(&mut gemischt, "Teil", true);
        anzeige.antwort_in(&mut gemischt, "Ganz", false);
        assert_eq!(String::from_utf8(gemischt).expect("utf8"), "Teil\nGanz\n");
    }

    #[test]
    fn stderr_zeile_filtert_und_behaelt_eigene_farbe() {
        let mut anzeige = Anzeige::neu(false);
        anzeige.farbe = true;
        let mut aus = Vec::new();
        anzeige.stderr_in(&mut aus, Stil::Fehler, BOESE);
        assert_eq!(
            String::from_utf8(aus).expect("utf8"),
            "\x1b[31mokUEBERx\x1b[0m\n"
        );
    }
}
