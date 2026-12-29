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
use super::vorschlag::{self, VorschlagDaten, VorschlagKontext};
use crate::chat::bildschirm::AuswahlBox;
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
    Hilfe,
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
    box_index: usize,
    box_ausgeblendet: Option<(usize, String)>,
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
        self.box_reset();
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
        self.box_reset();
    }

    fn box_reset(&mut self) {
        self.box_index = 0;
        self.box_ausgeblendet = None;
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

    /// Ermittelt den aktiven Select-Box-Kontext (nur im Leerlauf und wenn nicht per Esc ausgeblendet).
    pub(super) fn vorschlag_kontext(
        &self,
        modus: Modus,
        daten: &VorschlagDaten,
    ) -> Option<VorschlagKontext> {
        if modus != Modus::Leerlauf {
            return None;
        }
        let ctx = vorschlag::ermitteln(&self.text, self.cursor, daten)?;
        if ctx.eintraege.is_empty() {
            return None;
        }
        if let Some((start, ref tok)) = self.box_ausgeblendet
            && start == ctx.start
            && self.text.get(ctx.start..ctx.ende) == Some(tok.as_str())
        {
            return None;
        }
        Some(ctx)
    }

    /// Baut das renderbare `AuswahlBox`-Modell für den aktuellen Eingabepuffer.
    pub(super) fn auswahl_box(&self, modus: Modus, daten: &VorschlagDaten) -> Option<AuswahlBox> {
        let ctx = self.vorschlag_kontext(modus, daten)?;
        let auswahl = self.box_index.min(ctx.eintraege.len() - 1);
        Some(AuswahlBox {
            titel: ctx.titel.to_owned(),
            eintraege: ctx.eintraege.iter().map(|e| e.zu_overlay()).collect(),
            auswahl,
        })
    }

    fn vorschlag_einsetzen(&mut self, ctx: &VorschlagKontext, idx: usize) {
        let gew = &ctx.eintraege[idx.min(ctx.eintraege.len() - 1)];
        let mut ersatz = gew.einfuegen.clone();
        if gew.weiter && !ersatz.ends_with('/') {
            ersatz.push(' ');
        }
        self.text.replace_range(ctx.start..ctx.ende, &ersatz);
        self.cursor = ctx.start + ersatz.len();
        self.box_reset();
    }

    fn einsetzen(&mut self, text: &str) {
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.box_reset();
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

    /// Liest ein Ereignis; mehrere aufeinanderfolgende `Resize`-Events werden
    /// sofort zusammengefasst (Resize-Coalescing).
    pub(super) fn lesen(
        &mut self,
        timeout: Duration,
        platz: bool,
        modus: Modus,
        bilder: &Bildtaste,
        daten: &VorschlagDaten,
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
                            let s = self.taste(t, platz, modus, bilder, daten);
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
                self.taste(taste, platz, modus, bilder, daten)
            }
            _ => Schritt::Zeichnen,
        };
        if !matches!(schritt, Schritt::Senden(_)) {
            bilder.abgleichen(&self.text);
        }
        Ok(schritt)
    }

    fn box_taste(&mut self, taste: KeyEvent, ctx: &VorschlagKontext, alt: bool) -> Option<Schritt> {
        let len = ctx.eintraege.len();
        let idx = self.box_index.min(len - 1);
        match taste.code {
            KeyCode::Up | KeyCode::BackTab => {
                self.box_index = idx.checked_sub(1).unwrap_or(len - 1);
                Some(Schritt::Zeichnen)
            }
            KeyCode::Down => {
                self.box_index = (idx + 1) % len;
                Some(Schritt::Zeichnen)
            }
            KeyCode::PageUp => {
                self.box_index = idx.saturating_sub(5);
                Some(Schritt::Zeichnen)
            }
            KeyCode::PageDown => {
                self.box_index = (idx + 5).min(len - 1);
                Some(Schritt::Zeichnen)
            }
            KeyCode::Esc if !self.diktiert => {
                if let Some(tok) = self.text.get(ctx.start..ctx.ende) {
                    self.box_ausgeblendet = Some((ctx.start, tok.to_owned()));
                }
                Some(Schritt::Zeichnen)
            }
            KeyCode::Tab => {
                self.vorschlag_einsetzen(ctx, idx);
                Some(Schritt::Zeichnen)
            }
            KeyCode::Enter if !self.diktiert && !alt && !self.text.ends_with('\\') => {
                if ctx.exakt {
                    return Some(Schritt::Senden(self.abgeben().0));
                }
                let direkt = ctx.eintraege[idx].direkt_senden;
                self.vorschlag_einsetzen(ctx, idx);
                if direkt {
                    Some(Schritt::Senden(self.abgeben().0))
                } else {
                    Some(Schritt::Zeichnen)
                }
            }
            _ => None,
        }
    }

    fn taste(
        &mut self,
        taste: KeyEvent,
        platz: bool,
        modus: Modus,
        bilder: &Bildtaste,
        daten: &VorschlagDaten,
    ) -> Schritt {
        let ctrl = taste.modifiers.contains(KeyModifiers::CONTROL);
        let alt = taste.modifiers.contains(KeyModifiers::ALT);
        if !ctrl
            && let Some(ctx) = self.vorschlag_kontext(modus, daten)
            && let Some(schritt) = self.box_taste(taste, &ctx, alt)
        {
            return schritt;
        }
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
            KeyCode::F(1) if modus == Modus::Leerlauf => return Schritt::Hilfe,
            KeyCode::F(4) if modus != Modus::Frage => self.diktat_umschalten(),
            KeyCode::Esc if self.diktiert => {
                self.diktat.abbrechen();
                self.diktiert = false;
                self.meldung = None;
            }
            KeyCode::Esc if modus == Modus::Frage => return Schritt::Unterbrochen,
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
                    self.box_reset();
                }
            }
            KeyCode::Down
                if modus == Modus::Leerlauf && !self.text[self.cursor..].contains('\n') =>
            {
                if let Some(neu) = self.verlauf.as_mut().and_then(VerlaufSpeicher::vor) {
                    self.text = neu;
                    self.cursor = self.text.len();
                    self.box_reset();
                }
            }
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = self.text.len(),
            KeyCode::Char('u') if ctrl => {
                self.text.drain(..self.cursor);
                self.cursor = 0;
                self.box_reset();
            }
            KeyCode::Char('k') if ctrl => {
                self.text.truncate(self.cursor);
                self.box_reset();
            }
            KeyCode::Char('w') if ctrl => {
                let von = self.wort_links();
                self.text.drain(von..self.cursor);
                self.cursor = von;
                self.box_reset();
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
                self.box_reset();
            }
            KeyCode::Delete => {
                self.text.drain(self.cursor..self.danach());
                self.box_reset();
            }
            KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => {
                self.text.insert(self.cursor, c);
                self.cursor += c.len_utf8();
                self.box_reset();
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
        let daten = VorschlagDaten::default();
        let mut editor = Laufeditor::default();
        editor.setzen("vor界e\u{301}nach".into(), "vor界e\u{301}".len());
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(matches!(
            editor.taste(key(KeyCode::Enter), false, Modus::Laufend, &bilder, &daten),
            Schritt::Zeichnen
        ));
        assert_eq!(
            editor.entwurf(),
            ("vor界e\u{301}nach", "vor界e\u{301}".len())
        );
        editor.taste(key(KeyCode::Left), true, Modus::Laufend, &bilder, &daten);
        editor.taste(
            key(KeyCode::Backspace),
            true,
            Modus::Laufend,
            &bilder,
            &daten,
        );
        editor.taste(
            key(KeyCode::Char('Ö')),
            true,
            Modus::Laufend,
            &bilder,
            &daten,
        );
        assert_eq!(editor.entwurf(), ("vorÖe\u{301}nach", "vorÖ".len()));
        assert!(matches!(
            editor.taste(key(KeyCode::Enter), true, Modus::Laufend, &bilder, &daten),
            Schritt::Senden(text) if text == "vorÖe\u{301}nach"
        ));
        assert_eq!(editor.entwurf(), ("", 0));
    }

    #[test]
    fn select_box_navigation_tab_enter_esc_und_alt_enter() {
        let bilder = Bildtaste::default();
        let daten = VorschlagDaten::default();
        let mut editor = Laufeditor::default();
        editor.setzen("/cl".into(), 3);

        // Box öffnet sich mit /clear und /cls; Down wählt /cls, Tab setzt ein.
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);

        assert!(matches!(
            editor.taste(down, true, Modus::Leerlauf, &bilder, &daten),
            Schritt::Zeichnen
        ));
        editor.taste(tab, true, Modus::Leerlauf, &bilder, &daten);
        assert_eq!(editor.entwurf().0, "/cls");

        // Esc schließt die Box ohne Text zu verlieren.
        assert!(editor.auswahl_box(Modus::Leerlauf, &daten).is_some());
        editor.taste(esc, true, Modus::Leerlauf, &bilder, &daten);
        assert!(editor.auswahl_box(Modus::Leerlauf, &daten).is_none());
        assert_eq!(editor.entwurf().0, "/cls");

        // Nach weiterer Änderung öffnet sie sich wieder; Enter auf /cl + Down sendet /cls.
        editor.setzen("/cl".into(), 3);
        editor.taste(down, true, Modus::Leerlauf, &bilder, &daten);
        assert!(matches!(
            editor.taste(enter, true, Modus::Leerlauf, &bilder, &daten),
            Schritt::Senden(s) if s == "/cls"
        ));

        let ctrl_l = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL);
        assert!(matches!(
            editor.taste(ctrl_l, true, Modus::Leerlauf, &bilder, &daten),
            Schritt::NeuZeichnen
        ));
        // Ctrl+C clears non-empty draft in idle mode first.
        editor.setzen("abc".into(), 3);
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(matches!(
            editor.taste(ctrl_c, true, Modus::Leerlauf, &bilder, &daten),
            Schritt::Zeichnen
        ));
        assert_eq!(editor.entwurf().0, "");
        assert!(matches!(
            editor.taste(ctrl_c, true, Modus::Leerlauf, &bilder, &daten),
            Schritt::Unterbrochen
        ));

        editor.setzen("AB".into(), 1);
        editor.taste(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
            true,
            Modus::Leerlauf,
            &bilder,
            &daten,
        );
        assert_eq!(editor.entwurf(), ("A\nB", 2));
    }
}
