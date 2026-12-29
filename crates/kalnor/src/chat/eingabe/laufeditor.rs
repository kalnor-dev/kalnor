//! Einheitlicher nichtblockierender `crossterm`-Editor für Leerlauf,
//! Rückfragen, laufende Aufträge und Diktat. Ersetzt die kämpfenden
//! `rustyline`-Scroll-Regions im TUI-Modus.

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use unicode_segmentation::UnicodeSegmentation;

use super::Bildtaste;
use super::verlauf_speicher::VerlaufSpeicher;
use crate::chat::diktat::Diktat;
use crate::chat::slash::{BEFEHLE, argumentwerte};

/// Gibt dem nächsten Leser den zuvor vorgefundenen Terminalmodus zurück.
pub(super) struct Rohmodus;

impl Rohmodus {
    pub(super) fn neu() -> io::Result<Self> {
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

/// Rückgabe eines einzelnen Tasten-, Resize- oder Diktatereignisses.
pub(super) enum Schritt {
    Warten,
    Zeichnen,
    Groesse,
    NeuZeichnen,
    Senden(String),
    Unterbrochen,
    Ende,
    Blaettern(i16),
}

/// Modus des Editors für Tastenbelegung und Vervollständigung.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Modus {
    Leerlauf,
    Laufend,
    Frage,
}

/// Vollständiger Editorzustand für beide Betriebsarten (Leerlauf & Lauf).
#[derive(Default)]
pub(super) struct Laufeditor {
    modus: Option<Rohmodus>,
    text: String,
    cursor: usize,
    meldung: Option<String>,
    diktat: Diktat,
    diktiert: bool,
    verlauf: Option<VerlaufSpeicher>,
    tab_index: usize,
    tab_basis: Option<(usize, String)>,
}

impl Laufeditor {
    /// Lädt den persistenten Eingabeverlauf aus `pfad`.
    pub(super) fn mit_verlauf(mut self, pfad: PathBuf) -> Self {
        self.verlauf = Some(VerlaufSpeicher::laden(pfad));
        self
    }

    pub(super) fn merken(&mut self, zeile: &str) {
        if let Some(v) = &mut self.verlauf {
            v.merken(zeile);
        }
    }

    pub(super) fn reset_navigation(&mut self) {
        if let Some(v) = &mut self.verlauf {
            v.reset_navigation();
        }
    }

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
        self.tab_basis = None;
        self.reset_navigation();
        (
            std::mem::take(&mut self.text),
            std::mem::take(&mut self.cursor),
        )
    }

    pub(super) fn setzen(&mut self, text: String, cursor: usize) {
        self.text = text;
        self.cursor = cursor.min(self.text.len());
        self.meldung = None;
        self.tab_basis = None;
    }

    pub(super) fn hinweis(&self) -> Option<String> {
        self.diktat.status().or_else(|| self.meldung.clone())
    }

    pub(super) fn vor_freigabe(&self) {
        if self.diktiert {
            self.diktat.umschalten();
        }
    }

    pub(super) fn lesefehler(&mut self) {
        self.pausieren();
        self.diktat.abbrechen();
        self.diktiert = false;
        self.meldung = Some("Live input unavailable. Your draft is preserved.".into());
    }

    pub(super) fn verwerfen(&mut self) {
        self.diktat.abbrechen();
        self.diktiert = false;
        self.setzen(String::new(), 0);
    }

    pub(super) fn diktat_umschalten(&mut self) {
        self.meldung = None;
        self.diktiert = true;
        self.diktat.umschalten();
    }

    /// Berechnet Slash-Vorschläge vor `self.cursor`.
    pub(super) fn vorschlaege(
        zeile: &str,
        pos: usize,
        backends: &[&'static str],
        effort_stufen: &[&'static str],
    ) -> (usize, Vec<&'static str>) {
        let Some(kopf) = zeile.get(..pos) else {
            return (pos, Vec::new());
        };
        let eingabe = kopf.trim_start_matches([' ', '\t']);
        if !eingabe.starts_with('/') || eingabe.starts_with("//") || eingabe.contains('\n') {
            return (pos, Vec::new());
        }
        if zeile[pos..].starts_with(|zeichen: char| !zeichen.is_whitespace()) {
            return (pos, Vec::new());
        }
        let (start, mut werte) = match eingabe.split_once(char::is_whitespace) {
            None => (
                pos - eingabe.len(),
                BEFEHLE.iter().map(|(name, _, _)| *name).collect::<Vec<_>>(),
            ),
            Some((befehl, rest)) => {
                let argument = rest.trim_start();
                if argument.contains(char::is_whitespace) {
                    return (pos, Vec::new());
                }
                (
                    pos - argument.len(),
                    argumentwerte(befehl, backends, effort_stufen),
                )
            }
        };
        werte.retain(|wert| wert.starts_with(&zeile[start..pos]));
        werte.sort_unstable();
        (start, werte)
    }

    /// Inline-Geisterhinweis hinter dem Cursor (wie im modernen CLI).
    pub(super) fn ghost_hint(
        &self,
        backends: &[&'static str],
        effort_stufen: &[&'static str],
    ) -> Option<String> {
        if self.cursor != self.text.len() || self.text.is_empty() {
            return None;
        }
        let (start, werte) = Self::vorschlaege(&self.text, self.cursor, backends, effort_stufen);
        let eingabe = &self.text[start..self.cursor];
        if let Some((_, argument, beschreibung)) =
            BEFEHLE.iter().find(|(name, _, _)| *name == eingabe)
        {
            return Some(if argument.is_empty() {
                format!("  {beschreibung}")
            } else {
                format!("  {argument}  {beschreibung}")
            });
        }
        if werte.is_empty() || werte.as_slice() == [eingabe] {
            return None;
        }
        Some(format!("  {}", werte.join(" · ")))
    }

    fn einsetzen(&mut self, text: &str) {
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.tab_basis = None;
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

    fn wort_links(&self) -> usize {
        let mut p = self.cursor;
        let bytes = self.text.as_bytes();
        while p > 0 && bytes[p - 1].is_ascii_whitespace() {
            p -= 1;
        }
        while p > 0 && !bytes[p - 1].is_ascii_whitespace() {
            p -= 1;
        }
        self.text.floor_char_boundary(p)
    }

    fn wort_rechts(&self) -> usize {
        let mut p = self.cursor;
        let bytes = self.text.as_bytes();
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        while p < bytes.len() && !bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        self.text.ceil_char_boundary(p)
    }

    fn tab_vervollstaendigen(
        &mut self,
        rueckwaerts: bool,
        backends: &[&'static str],
        effort_stufen: &[&'static str],
    ) {
        let (start, basis) = match &self.tab_basis {
            Some(b) => b.clone(),
            None => {
                let (s, _) = Self::vorschlaege(&self.text, self.cursor, backends, effort_stufen);
                self.tab_index = 0;
                (s, self.text[s..self.cursor].to_owned())
            }
        };
        let probe = format!("{}{}", &self.text[..start], basis);
        let (_, werte) = Self::vorschlaege(&probe, probe.len(), backends, effort_stufen);
        if werte.is_empty() {
            return;
        }
        if self.tab_basis.is_none() {
            self.tab_basis = Some((start, basis));
        } else if rueckwaerts {
            self.tab_index = self.tab_index.checked_sub(1).unwrap_or(werte.len() - 1);
        } else {
            self.tab_index = (self.tab_index + 1) % werte.len();
        }
        let gewaehlt = werte[self.tab_index];
        let mut replacement = gewaehlt.to_owned();
        if werte.len() == 1
            && BEFEHLE
                .iter()
                .any(|(name, arg, _)| *name == gewaehlt && !arg.is_empty())
        {
            replacement.push(' ');
            self.tab_basis = None;
        }
        self.text.replace_range(start..self.cursor, &replacement);
        self.cursor = start + replacement.len();
    }

    /// Liest ein Ereignis; mehrere aufeinanderfolgende `Resize`-Events werden
    /// sofort zusammengefasst (Resize-Coalescing).
    pub(super) fn lesen(
        &mut self,
        timeout: Duration,
        platz: bool,
        modus: Modus,
        bilder: &Bildtaste,
        backends: &[&'static str],
        effort_stufen: &[&'static str],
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
            Event::Resize(_, _) => {
                // Coalesce burst resize events while dragging window edges.
                while event::poll(Duration::ZERO)? {
                    match event::read()? {
                        Event::Resize(_, _) => continue,
                        Event::Key(t) if t.kind != KeyEventKind::Release => {
                            let s = self.taste(t, platz, modus, bilder, backends, effort_stufen);
                            if !matches!(s, Schritt::Zeichnen) {
                                return Ok(s);
                            }
                        }
                        _ => {}
                    }
                }
                Schritt::Groesse
            }
            Event::Key(taste) if taste.kind != KeyEventKind::Release => {
                self.taste(taste, platz, modus, bilder, backends, effort_stufen)
            }
            _ => Schritt::Zeichnen,
        };
        if !matches!(schritt, Schritt::Senden(_)) {
            bilder.abgleichen(&self.text);
        }
        Ok(schritt)
    }

    fn taste(
        &mut self,
        taste: KeyEvent,
        platz: bool,
        modus: Modus,
        bilder: &Bildtaste,
        backends: &[&'static str],
        effort_stufen: &[&'static str],
    ) -> Schritt {
        let ctrl = taste.modifiers.contains(KeyModifiers::CONTROL);
        let alt = taste.modifiers.contains(KeyModifiers::ALT);
        match taste.code {
            KeyCode::Char('l') if ctrl => return Schritt::NeuZeichnen,
            KeyCode::Char('d') if ctrl && self.text.is_empty() && modus != Modus::Laufend => {
                return Schritt::Ende;
            }
            KeyCode::Char('c') if ctrl => {
                if modus == Modus::Leerlauf && !self.text.is_empty() {
                    self.verwerfen();
                    bilder.leeren();
                    self.meldung = Some("Draft cleared.".into());
                    return Schritt::Zeichnen;
                }
                return Schritt::Unterbrochen;
            }
            KeyCode::F(4) if modus != Modus::Frage => self.diktat_umschalten(),
            KeyCode::Esc if self.diktiert => {
                self.diktat.abbrechen();
                self.diktiert = false;
                self.meldung = None;
            }
            KeyCode::Esc if modus == Modus::Frage => return Schritt::Unterbrochen,
            KeyCode::Tab if modus == Modus::Leerlauf => {
                self.tab_vervollstaendigen(false, backends, effort_stufen);
            }
            KeyCode::BackTab if modus == Modus::Leerlauf => {
                self.tab_vervollstaendigen(true, backends, effort_stufen);
            }
            KeyCode::Enter if modus != Modus::Frage && (alt || self.text.ends_with('\\')) => {
                if self.text.ends_with('\\') {
                    self.text.pop();
                    self.cursor = self.cursor.min(self.text.len());
                }
                self.einsetzen("\n");
            }
            KeyCode::Enter if self.diktiert => {
                self.meldung = Some("Press F4 to finish dictation or Esc to discard.".into());
            }
            KeyCode::Enter if modus == Modus::Frage => {
                return Schritt::Senden(self.abgeben().0);
            }
            KeyCode::Enter if modus == Modus::Leerlauf => {
                return Schritt::Senden(self.abgeben().0);
            }
            KeyCode::Enter if !self.text.trim().is_empty() && platz => {
                return Schritt::Senden(self.abgeben().0);
            }
            KeyCode::Enter if !self.text.trim().is_empty() => {
                self.meldung = Some("Queue full. Your draft is preserved.".into());
            }
            _ => return self.edit_taste(taste, ctrl, alt, modus, bilder),
        }
        Schritt::Zeichnen
    }

    fn edit_taste(
        &mut self,
        taste: KeyEvent,
        ctrl: bool,
        alt: bool,
        modus: Modus,
        bilder: &Bildtaste,
    ) -> Schritt {
        match taste.code {
            KeyCode::Char('v') if ctrl && modus != Modus::Frage => {
                match bilder.einfuegen(&self.text) {
                    Ok(text) => self.einsetzen(&text),
                    Err(text) => self.meldung = Some(text),
                }
            }
            KeyCode::Up if modus == Modus::Leerlauf && !self.text[..self.cursor].contains('\n') => {
                if let Some(alt_text) = self.verlauf.as_mut().and_then(|v| v.zurueck(&self.text)) {
                    self.text = alt_text;
                    self.cursor = self.text.len();
                    self.tab_basis = None;
                }
            }
            KeyCode::Down
                if modus == Modus::Leerlauf && !self.text[self.cursor..].contains('\n') =>
            {
                if let Some(neu) = self.verlauf.as_mut().and_then(VerlaufSpeicher::vor) {
                    self.text = neu;
                    self.cursor = self.text.len();
                    self.tab_basis = None;
                }
            }
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = self.text.len(),
            KeyCode::Char('u') if ctrl => {
                self.text.drain(..self.cursor);
                self.cursor = 0;
                self.tab_basis = None;
            }
            KeyCode::Char('k') if ctrl => {
                self.text.truncate(self.cursor);
                self.tab_basis = None;
            }
            KeyCode::Char('w') if ctrl => {
                let von = self.wort_links();
                self.text.drain(von..self.cursor);
                self.cursor = von;
                self.tab_basis = None;
            }
            KeyCode::Left if ctrl || alt => self.cursor = self.wort_links(),
            KeyCode::Right if ctrl || alt => self.cursor = self.wort_rechts(),
            KeyCode::Left => self.cursor = self.davor(),
            KeyCode::Right => self.cursor = self.danach(),
            KeyCode::PageUp => return Schritt::Blaettern(1),
            KeyCode::PageDown => return Schritt::Blaettern(-1),
            KeyCode::Backspace => {
                let von = self.davor();
                self.text.drain(von..self.cursor);
                self.cursor = von;
                self.tab_basis = None;
            }
            KeyCode::Delete => {
                self.text.drain(self.cursor..self.danach());
                self.tab_basis = None;
            }
            KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => {
                self.text.insert(self.cursor, c);
                self.cursor += c.len_utf8();
                self.tab_basis = None;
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
            editor.taste(
                key(KeyCode::Enter),
                false,
                Modus::Laufend,
                &bilder,
                &[],
                &[]
            ),
            Schritt::Zeichnen
        ));
        assert_eq!(
            editor.entwurf(),
            ("vor界e\u{301}nach", "vor界e\u{301}".len())
        );
        editor.taste(key(KeyCode::Left), true, Modus::Laufend, &bilder, &[], &[]);
        editor.taste(
            key(KeyCode::Backspace),
            true,
            Modus::Laufend,
            &bilder,
            &[],
            &[],
        );
        editor.taste(
            key(KeyCode::Char('Ö')),
            true,
            Modus::Laufend,
            &bilder,
            &[],
            &[],
        );
        assert_eq!(editor.entwurf(), ("vorÖe\u{301}nach", "vorÖ".len()));
        assert!(matches!(
            editor.taste(key(KeyCode::Enter), true, Modus::Laufend, &bilder, &[], &[]),
            Schritt::Senden(text) if text == "vorÖe\u{301}nach"
        ));
        assert_eq!(editor.entwurf(), ("", 0));
    }

    #[test]
    fn tab_completion_ctrl_l_ctrl_c_und_alt_enter() {
        let bilder = Bildtaste::default();
        let mut editor = Laufeditor::default();
        editor.setzen("/cl".into(), 3);
        let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
        editor.taste(tab, true, Modus::Leerlauf, &bilder, &["codex"], &[]);
        assert_eq!(editor.entwurf().0, "/clear");
        editor.taste(tab, true, Modus::Leerlauf, &bilder, &["codex"], &[]);
        assert_eq!(editor.entwurf().0, "/cls");

        let ctrl_l = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL);
        assert!(matches!(
            editor.taste(ctrl_l, true, Modus::Leerlauf, &bilder, &[], &[]),
            Schritt::NeuZeichnen
        ));
        // Ctrl+C clears non-empty draft in idle mode first.
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(matches!(
            editor.taste(ctrl_c, true, Modus::Leerlauf, &bilder, &[], &[]),
            Schritt::Zeichnen
        ));
        assert_eq!(editor.entwurf().0, "");
        assert!(matches!(
            editor.taste(ctrl_c, true, Modus::Leerlauf, &bilder, &[], &[]),
            Schritt::Unterbrochen
        ));

        editor.setzen("AB".into(), 1);
        editor.taste(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
            true,
            Modus::Leerlauf,
            &bilder,
            &[],
            &[],
        );
        assert_eq!(editor.entwurf(), ("A\nB", 2));
    }
}
