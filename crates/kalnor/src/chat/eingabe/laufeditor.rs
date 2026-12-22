//! Nichtblockierende Eingabe für den synchronen Lauf und die Diktatansicht.
//! Text, Einfügeposition und Zwischenablage bleiben beim Entwurf. Nur ein
//! bestätigtes Enter gibt Text an den Dispatcher, Paste enthält reine Daten.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use rustyline::{Cmd, ConditionalEventHandler, EventContext, RepeatCount};
use unicode_segmentation::UnicodeSegmentation;

use super::Bildtaste;
use crate::chat::diktat::Diktat;

/// Gibt dem nächsten Leser den zuvor vorgefundenen Terminalmodus zurück.
struct Rohmodus;

impl Rohmodus {
    fn neu() -> io::Result<Self> {
        enable_raw_mode()?;
        let modus = Self;
        crossterm::execute!(io::stderr(), EnableBracketedPaste)?;
        Ok(modus)
    }
}

impl Drop for Rohmodus {
    fn drop(&mut self) {
        let _ = crossterm::execute!(io::stderr(), DisableBracketedPaste);
        let _ = disable_raw_mode();
    }
}

/// Rückgabe eines einzelnen Tasten- oder Diktatereignisses an den Terminalthread.
pub(super) enum Schritt {
    Warten,
    Zeichnen,
    Senden(String),
    Unterbrochen,
    Blaettern(i16),
}

/// Rustyline übergibt den unveränderten Entwurf nur nach F4 im Auftragsprompt.
#[derive(Clone, Default)]
pub(super) struct Diktattaste(Arc<Mutex<Tastenstand>>);

#[derive(Default)]
struct Tastenstand {
    aktiv: bool,
    uebergabe: Option<(String, usize)>,
}

impl Diktattaste {
    pub(super) fn aktivieren(&self, aktiv: bool) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .aktiv = aktiv;
    }
    pub(super) fn uebernehmen(&self) -> Option<(String, usize)> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .uebergabe
            .take()
    }
}

impl ConditionalEventHandler for Diktattaste {
    fn handle(
        &self,
        _: &rustyline::Event,
        _: RepeatCount,
        _: bool,
        ctx: &EventContext<'_>,
    ) -> Option<Cmd> {
        let mut stand = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !stand.aktiv {
            return Some(Cmd::Noop);
        }
        stand.uebergabe = Some((ctx.line().to_owned(), ctx.pos()));
        // Interner Leserwechsel, ohne Validierung, Verlauf oder Dispatch.
        Some(Cmd::Interrupt)
    }
}

#[derive(Default)]
pub(super) struct Laufeditor {
    modus: Option<Rohmodus>,
    text: String,
    cursor: usize,
    meldung: Option<String>,
    diktat: Diktat,
    // Aufnahme oder Erkennung gehört bis zur Übernahme genau diesem Entwurf.
    diktiert: bool,
}

impl Laufeditor {
    pub(super) fn starten(&mut self) -> io::Result<()> {
        if self.modus.is_none() {
            self.modus = Some(Rohmodus::neu()?);
        }
        Ok(())
    }

    pub(super) fn aktiv(&self) -> bool {
        self.modus.is_some()
    }

    pub(super) fn pausieren(&mut self) {
        self.modus = None;
    }

    pub(super) fn entwurf(&self) -> (&str, usize) {
        (&self.text, self.cursor)
    }

    pub(super) fn abgeben(&mut self) -> (String, usize) {
        self.meldung = None;
        (
            std::mem::take(&mut self.text),
            std::mem::take(&mut self.cursor),
        )
    }

    pub(super) fn setzen(&mut self, text: String, cursor: usize) {
        self.text = text;
        self.cursor = cursor;
        self.meldung = None;
    }

    pub(super) fn hinweis(&self) -> Option<String> {
        self.diktat.status().or_else(|| self.meldung.clone())
    }

    /// Auch während einer Freigabe darf das Mikrofon nicht weiter aufnehmen.
    /// Eine angefangene Erkennung gehört weiterhin dem ursprünglichen Entwurf.
    pub(super) fn vor_freigabe(&self) {
        if self.diktiert {
            self.diktat.umschalten();
        }
    }

    /// Bei einer defekten Terminalverbindung bleibt der vorhandene Entwurf
    /// für den nächsten regulären Leser erhalten. Die Aufnahme endet sofort.
    pub(super) fn lesefehler(&mut self) {
        self.pausieren();
        self.diktat.abbrechen();
        self.diktiert = false;
        self.meldung = Some("Live-Eingabe nicht verfügbar. Dein Entwurf bleibt erhalten.".into());
    }

    pub(super) fn verwerfen(&mut self) {
        self.diktat.abbrechen();
        self.diktiert = false;
        self.setzen(String::new(), 0);
    }

    pub(super) fn diktiert(&self) -> bool {
        self.diktiert
    }

    pub(super) fn diktat_umschalten(&mut self) {
        self.meldung = None;
        self.diktiert = true;
        self.diktat.umschalten();
    }

    fn einsetzen(&mut self, text: &str) {
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    fn davor(&self) -> usize {
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(pos, _)| pos)
    }

    fn danach(&self) -> usize {
        self.cursor
            + self.text[self.cursor..]
                .graphemes(true)
                .next()
                .map_or(0, str::len)
    }

    /// Liest nur fertige Ereignisse. Eine volle Warteliste weist Enter zurück,
    /// während alle Bearbeitungsoperationen weiter verfügbar bleiben.
    pub(super) fn lesen(
        &mut self,
        timeout: Duration,
        platz: bool,
        bilder: &Bildtaste,
    ) -> io::Result<Schritt> {
        if self.diktiert
            && let Some(ergebnis) = self.diktat.ergebnis()
        {
            self.diktiert = false;
            match ergebnis {
                Ok(text) => self.einsetzen(&text),
                Err(text) => self.meldung = Some(text),
            }
            return Ok(Schritt::Zeichnen);
        }
        if !event::poll(timeout)? {
            return Ok(Schritt::Warten);
        }
        let schritt = match event::read()? {
            Event::Paste(text) => {
                self.einsetzen(&text.replace("\r\n", "\n").replace('\r', "\n"));
                Schritt::Zeichnen
            }
            Event::Resize(_, _) => Schritt::Zeichnen,
            Event::Key(taste) if taste.kind != KeyEventKind::Release => {
                self.taste(taste, platz, bilder)
            }
            _ => Schritt::Zeichnen,
        };
        // Entfernte Bildmarken können durch Undo bzw. erneutes Tippen nicht
        // wieder zu einem früheren Anhang werden.
        if !matches!(schritt, Schritt::Senden(_)) {
            bilder.abgleichen(&self.text);
        }
        Ok(schritt)
    }

    fn taste(&mut self, taste: KeyEvent, platz: bool, bilder: &Bildtaste) -> Schritt {
        let ctrl = taste.modifiers.contains(KeyModifiers::CONTROL);
        let alt = taste.modifiers.contains(KeyModifiers::ALT);
        match taste.code {
            KeyCode::F(4) => self.diktat_umschalten(),
            KeyCode::Esc if self.diktiert => {
                self.diktat.abbrechen();
                self.diktiert = false;
                self.meldung = None;
            }
            KeyCode::Enter if alt || self.text.ends_with('\\') => self.einsetzen("\n"),
            KeyCode::Enter if self.diktiert => {
                self.meldung = Some("Diktat mit F4 abschließen oder mit Esc verwerfen.".into());
            }
            KeyCode::Enter if !self.text.trim().is_empty() && platz => {
                self.meldung = None;
                return Schritt::Senden(self.abgeben().0);
            }
            KeyCode::Enter if !self.text.trim().is_empty() => {
                self.meldung = Some("Warteliste voll. Dein Entwurf bleibt erhalten.".into());
            }
            KeyCode::Char('c') if ctrl => return Schritt::Unterbrochen,
            KeyCode::Char('v') if ctrl => match bilder.einfuegen(&self.text) {
                Ok(text) => self.einsetzen(&text),
                Err(text) => self.meldung = Some(text),
            },
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = self.text.len(),
            KeyCode::Char('u') if ctrl => {
                self.text.drain(..self.cursor);
                self.cursor = 0;
            }
            KeyCode::Char('k') if ctrl => self.text.truncate(self.cursor),
            KeyCode::Left => self.cursor = self.davor(),
            KeyCode::Right => self.cursor = self.danach(),
            KeyCode::PageUp => return Schritt::Blaettern(1),
            KeyCode::PageDown => return Schritt::Blaettern(-1),
            KeyCode::Backspace => {
                let von = self.davor();
                self.text.drain(von..self.cursor);
                self.cursor = von;
            }
            KeyCode::Delete => {
                self.text.drain(self.cursor..self.danach());
            }
            KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => {
                self.text.insert(self.cursor, c);
                self.cursor += c.len_utf8();
            }
            _ => {}
        }
        Schritt::Zeichnen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volle_liste_bewahrt_unicode_entwurf_und_cursor_bis_zum_bestaetigten_enter() {
        let bilder = Bildtaste::default();
        let mut editor = Laufeditor::default();
        editor.setzen("vor界e\u{301}nach".into(), "vor界e\u{301}".len());
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(matches!(
            editor.taste(key(KeyCode::Enter), false, &bilder),
            Schritt::Zeichnen
        ));
        assert_eq!(
            editor.entwurf(),
            ("vor界e\u{301}nach", "vor界e\u{301}".len())
        );
        editor.taste(key(KeyCode::Left), true, &bilder);
        editor.taste(key(KeyCode::Backspace), true, &bilder);
        editor.taste(key(KeyCode::Char('Ö')), true, &bilder);
        assert_eq!(editor.entwurf(), ("vorÖe\u{301}nach", "vorÖ".len()));
        assert!(
            matches!(editor.taste(key(KeyCode::Enter), true, &bilder), Schritt::Senden(text) if text == "vorÖe\u{301}nach")
        );
        assert_eq!(editor.entwurf(), ("", 0));
    }

    #[test]
    fn unterbrechung_und_alt_enter_senden_keinen_auftrag() {
        let bilder = Bildtaste::default();
        let mut editor = Laufeditor::default();
        editor.setzen("AB".into(), 1);
        editor.taste(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
            true,
            &bilder,
        );
        assert!(matches!(
            editor.taste(
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                true,
                &bilder
            ),
            Schritt::Unterbrochen
        ));
        assert_eq!(editor.entwurf(), ("A\nB", 2));
    }
}
