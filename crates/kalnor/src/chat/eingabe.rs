//! Zeileneingabe von `kalnor chat`: Terminal (rustyline) oder stdin.

use std::borrow::Cow;
use std::io::{IsTerminal as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use rustyline::completion::{Completer, Pair};
use rustyline::highlight::{CmdKind, Highlighter};
use rustyline::hint::{Hint, Hinter};
use rustyline::history::FileHistory;
use rustyline::validate::{ValidationContext, ValidationResult, Validator};
use rustyline::{
    Cmd, ColorMode, CompletionType, Config, Context, Editor, EventHandler, Helper, KeyCode,
    KeyEvent, Modifiers, error::ReadlineError,
};

use super::bildschirm::Bildschirm;
use super::slash::{BEFEHLE, argumentwerte};

mod bildmarken;
mod laufeditor;
use laufeditor::{Diktattaste, Laufeditor, Schritt};
use std::time::Duration;
mod fenster;
use bildmarken::Bildtaste;
use fenster::{Editorflaeche, Fensterwecker};

/// Was eine Leseoperation liefert.
#[derive(Debug, PartialEq, Eq)]
pub enum Lesen {
    /// Vollstaendige Eingabe (mehrzeilig bereits zusammengesetzt).
    Zeile(String),
    /// Ctrl+C am Prompt.
    Unterbrochen,
    /// Ctrl+D oder Ende von stdin.
    Ende,
}

/// Quelle der Eingaben.
pub trait Eingabe {
    /// Liest eine Eingabe.
    fn lesen(&mut self, prompt: &str) -> Lesen;
    /// Übernimmt einmalig die sichtbaren Zwischenablagebilder der zuletzt gelesenen Zeile.
    fn bildmarken(&mut self) -> Vec<tempfile::NamedTempFile> {
        Vec::new()
    }
    /// Stellt eine Rueckfrage (eine Zeile, ohne Verlauf); `None` bei Abbruch oder Ende.
    fn fragen(&mut self, frage: &str) -> Option<String>;
    /// Zeigt eine vollständige Bestätigungsfrage. Ende, Abbruch und Ausgabefehler lehnen ab.
    fn freigabe(&mut self, frage: &str) -> Option<String> {
        self.fragen(frage)
    }
    /// Merkt eine abgeschickte Eingabe im Verlauf.
    fn merken(&mut self, zeile: &str);
    /// Ob ein Mensch am Terminal sitzt.
    fn interaktiv(&self) -> bool;
    /// Aktualisiert die Statuszeile, sofern ein Terminal sie anzeigt.
    fn status(&mut self, _text: &str) {}
    /// Aktualisiert die modellabhängigen Werte für die Vervollständigung.
    fn effort_stufen(&mut self, _stufen: Vec<&'static str>) {}
    /// Aktualisiert die Titel und den Zustand der Warteliste im Terminal.
    fn warteliste(&mut self, _liste: &super::warteliste::Warteliste) {}
    /// Übernimmt bei freiem Platz höchstens eine während des Laufs bestätigte Eingabe.
    /// Bei voller Warteliste bleibt der editierbare Entwurf beim Terminal.
    fn lauf_eingabe(&mut self, _platz: bool) -> Option<String> {
        None
    }
    /// Schaltet zwischen den Tastenhilfen für Eingabe und laufenden Auftrag um.
    fn lauf_aktiv(&mut self, _aktiv: bool) {}
    /// Ob der Editor und der Verlauf eine gemeinsame Terminalansicht nutzen.
    fn getrennter_bildschirm(&self) -> bool {
        false
    }
}

/// Verbindet Zeilen, die mit `\` enden, zu einer Eingabe.
#[must_use]
pub fn fortsetzungen_aufloesen(text: &str) -> String {
    text.replace("\\\r\n", "\n").replace("\\\n", "\n")
}

/// Hilfsobjekt des Editors: Vervollstaendigung von Slash-Befehlen und
/// Zeilenfortsetzung mit `\`.
struct Helfer {
    farbe: bool,
    backends: Vec<&'static str>,
    effort_stufen: Vec<&'static str>,
    bilder: Bildtaste,
    flaeche: Editorflaeche,
}

impl Helfer {
    fn vorschlaege(&self, zeile: &str, pos: usize) -> (usize, Vec<&'static str>) {
        let Some(kopf) = zeile.get(..pos) else {
            return (pos, Vec::new());
        };
        let eingabe = kopf.trim_start_matches([' ', '\t']);
        if !eingabe.starts_with('/') || eingabe.starts_with("//") || eingabe.contains('\n') {
            return (pos, Vec::new());
        }
        // Beim Bearbeiten mitten in einem Wort den bestehenden Rest erhalten.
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
                    argumentwerte(befehl, &self.backends, &self.effort_stufen),
                )
            }
        };
        werte.retain(|wert| wert.starts_with(&zeile[start..pos]));
        werte.sort_unstable();
        (start, werte)
    }
}
impl Completer for Helfer {
    type Candidate = Pair;

    fn complete(
        &self,
        zeile: &str,
        pos: usize,
        _ctx: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        let (start, werte) = self.vorschlaege(zeile, pos);
        let treffer = werte
            .into_iter()
            .map(|wert| {
                let replacement = if pos == zeile.len()
                    && BEFEHLE
                        .iter()
                        .any(|(name, argument, _)| *name == wert && !argument.is_empty())
                {
                    format!("{wert} ")
                } else {
                    wert.to_owned()
                };
                Pair {
                    display: wert.to_owned(),
                    replacement,
                }
            })
            .collect();
        Ok((start, treffer))
    }
}

/// Hinweise sind Vorschauen, kein Text, den die Pfeiltaste übernehmen soll.
struct Vorschau(String);

impl Hint for Vorschau {
    fn display(&self) -> &str {
        &self.0
    }

    fn completion(&self) -> Option<&str> {
        None
    }
}

impl Hinter for Helfer {
    type Hint = Vorschau;

    fn hint(&self, zeile: &str, pos: usize, ctx: &Context<'_>) -> Option<Vorschau> {
        if let Some(hinweis) = self.bilder.hinweis(zeile, ctx.history_index()) {
            return Some(Vorschau(hinweis));
        }
        if pos != zeile.len() {
            return None;
        }
        let (start, werte) = self.vorschlaege(zeile, pos);
        let eingabe = &zeile[start..pos];
        if let Some((_, argument, beschreibung)) =
            BEFEHLE.iter().find(|(name, _, _)| *name == eingabe)
        {
            return Some(Vorschau(format!("  {argument}  {beschreibung}")));
        }
        if werte.is_empty() || werte.as_slice() == [eingabe] {
            return None;
        }
        Some(Vorschau(format!("  {}", werte.join(" · "))))
    }
}

impl Highlighter for Helfer {
    fn highlight<'a>(&self, zeile: &'a str, _pos: usize) -> Cow<'a, str> {
        if let Cow::Owned(sicher) = crate::terminal::terminal_sicher(zeile) {
            return Cow::Owned(sicher);
        }
        let eingabe = zeile.trim_start_matches([' ', '\t']);
        let befehl = eingabe.split_whitespace().next().unwrap_or_default();
        if !self.farbe {
            return Cow::Borrowed(zeile);
        }
        if !eingabe.starts_with('/') {
            return self
                .bilder
                .hervorheben(zeile)
                .map_or(Cow::Borrowed(zeile), Cow::Owned);
        }
        if !befehl[1..]
            .chars()
            .all(|zeichen| zeichen.is_ascii_alphabetic())
        {
            return Cow::Borrowed(zeile);
        }
        let farbe = if BEFEHLE.iter().any(|(name, _, _)| name.starts_with(befehl))
            || matches!(befehl, "/h" | "/quit" | "/effort")
        {
            "1;36"
        } else {
            "31"
        };
        let einzug = zeile.len() - eingabe.len();
        let rest = &eingabe[befehl.len()..];
        let argument = rest.trim_start();
        let vorschlaege = argumentwerte(befehl, &self.backends, &self.effort_stufen);
        let hinter_befehl = if vorschlaege.contains(&argument) {
            format!(
                "{}\x1b[33m{argument}\x1b[0m",
                &rest[..rest.len() - argument.len()]
            )
        } else {
            rest.to_owned()
        };
        Cow::Owned(format!(
            "{}\x1b[{farbe}m{befehl}\x1b[0m{hinter_befehl}",
            &zeile[..einzug]
        ))
    }

    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(
        &'s self,
        prompt: &'p str,
        _standard: bool,
    ) -> Cow<'b, str> {
        let prompt = if self.farbe && prompt == "› " {
            "\x1b[1;38;5;173m›\x1b[0m "
        } else {
            prompt
        };
        self.flaeche.prompt(prompt)
    }

    fn highlight_hint<'a>(&self, hinweis: &'a str) -> Cow<'a, str> {
        if self.farbe {
            Cow::Owned(format!("\x1b[2m{hinweis}\x1b[0m"))
        } else {
            Cow::Borrowed(hinweis)
        }
    }

    fn highlight_char(&self, _zeile: &str, _pos: usize, _kind: CmdKind) -> bool {
        self.flaeche.aktiv() || self.farbe
    }
}

impl Validator for Helfer {
    fn validate(&self, ctx: &mut ValidationContext<'_>) -> rustyline::Result<ValidationResult> {
        Ok(if ctx.input().ends_with('\\') {
            ValidationResult::Incomplete
        } else {
            ValidationResult::Valid(None)
        })
    }
}
impl Helper for Helfer {}

/// Terminal mit Zeileneditor, Verlauf und Mehrzeilen-Eingabe.
pub struct Terminal {
    editor: Editor<Helfer, FileHistory>,
    // Muss nach dem Editor fallen: dessen Empfänger kann einen Fensterwecker freigeben.
    wecker: Option<Fensterwecker>,
    live: Laufeditor,
    diktattaste: Diktattaste,
    verlauf: PathBuf,
    sigint: Arc<AtomicU32>,
    ansi: bool,
    bildschirm: Option<Bildschirm>,
    status: String,
    bilder: Bildtaste,
    gelesene_bilder: Vec<tempfile::NamedTempFile>,
}

impl Terminal {
    /// Oeffnet den Editor und laedt den Verlauf aus `verlauf` (0600).
    pub fn neu(verlauf: PathBuf, sigint: Arc<AtomicU32>) -> Result<Self, String> {
        let ansi = std::io::stdout().is_terminal()
            && std::io::stderr().is_terminal()
            && std::env::var_os("TERM").is_some_and(|term| !term.is_empty() && term != "dumb");
        let konfig = Config::builder()
            // Der Prompt-Highlighter positioniert auch den farblosen Editor. Farbe
            // und Cursorsteuerung werden getrennt ausgewertet.
            .color_mode(if ansi {
                ColorMode::Forced
            } else {
                ColorMode::Enabled
            })
            .max_history_size(1000)
            .map_err(|fehler| fehler.to_string())?
            .history_ignore_dups(true)
            .map_err(|fehler| fehler.to_string())?
            .auto_add_history(false)
            .completion_type(CompletionType::List)
            .completion_show_all_if_ambiguous(true)
            .build();
        let mut editor: Editor<Helfer, FileHistory> =
            Editor::with_config(konfig).map_err(|fehler| fehler.to_string())?;
        // Alt+Enter fuegt eine neue Zeile ein, statt abzuschicken.
        editor.bind_sequence(
            KeyEvent(KeyCode::Enter, Modifiers::ALT),
            EventHandler::Simple(Cmd::Newline),
        );
        let diktattaste = Diktattaste::default();
        editor.bind_sequence(
            KeyEvent(KeyCode::F(4), Modifiers::NONE),
            EventHandler::Conditional(Box::new(diktattaste.clone())),
        );
        let bilder = Bildtaste::default();
        editor.bind_sequence(
            KeyEvent::ctrl('V'),
            EventHandler::Conditional(Box::new(bilder.clone())),
        );
        let _ = editor.load_history(&verlauf);
        editor.set_helper(Some(Helfer {
            farbe: ansi && std::env::var_os("NO_COLOR").is_none_or(|wert| wert.is_empty()),
            backends: crate::backend::Backend::namen(),
            effort_stufen: Vec::new(),
            bilder: bilder.clone(),
            flaeche: Editorflaeche::default(),
        }));
        Ok(Self {
            editor,
            wecker: None,
            live: Laufeditor::default(),
            diktattaste,
            verlauf,
            sigint,
            ansi,
            bildschirm: None,
            status: "Bereit".to_owned(),
            bilder,
            gelesene_bilder: Vec::new(),
        })
    }

    /// Initialisiert den Ausgabebereich vor der Begrüßung.
    pub(super) fn ansicht_starten(&mut self) -> Option<Bildschirm> {
        if !self.ansi {
            return None;
        }
        let (hoehe, breite) = fenster::abmessungen()?;
        let bild = Bildschirm::neu(hoehe, breite)?;
        // Ohne Resize-Wecker und Zeileneditor bleibt der lineare Prompt nutzbar.
        self.wecker = Some(Fensterwecker::neu(self.editor.create_external_printer().ok()?).ok()?);
        self.editor
            .bind_sequence(KeyEvent::ctrl('L'), EventHandler::Simple(Cmd::Repaint));
        let seiten = self.editor.helper()?.flaeche.blaettertasten();
        for (taste, bindung) in seiten {
            self.editor.bind_sequence(taste, bindung);
        }
        self.editor.helper_mut()?.flaeche.setzen(Some(bild.clone()));
        let mut aus = std::io::stderr().lock();
        self.bildschirm = Some(bild.clone());
        let _ = bild.starten(&mut aus).and_then(|()| aus.flush());
        Some(bild)
    }

    fn zeile_lesen(&mut self, prompt: &str, auftrag: bool) -> rustyline::Result<String> {
        let prompt = crate::terminal::terminal_sicher_zeile(prompt);
        let Some(bild) = self.bildschirm.clone() else {
            return self.editor.readline(prompt.as_ref());
        };
        loop {
            if auftrag && self.live.diktiert() {
                self.diktat_editieren(&bild)?;
            }
            {
                let mut aus = std::io::stderr().lock();
                if let Some((hoehe, breite)) = fenster::abmessungen() {
                    bild.groesse(&mut aus, hoehe, breite)?;
                }
                bild.editor(&mut aus, &self.status, auftrag)?;
                aus.flush()?;
            }
            if let Some(wecker) = &self.wecker {
                wecker.liest(true);
            }
            self.diktattaste.aktivieren(auftrag);
            let ergebnis = if auftrag {
                let (entwurf, pos) = self.live.abgeben();
                let (links, rechts) = entwurf.split_at(pos);
                self.editor.readline_with_initial("› ", (links, rechts))
            } else {
                self.editor.readline(prompt.as_ref())
            };
            self.diktattaste.aktivieren(false);
            if let Some(wecker) = &self.wecker {
                wecker.liest(false);
            }
            bild.ausgabe(&mut std::io::stderr().lock())?;
            if let Some((text, cursor)) = self.diktattaste.uebernehmen() {
                self.live.setzen(text, cursor);
                self.live.diktat_umschalten();
            } else {
                return ergebnis;
            }
        }
    }

    fn entwurf_zeichnen(&self, bild: &Bildschirm) -> std::io::Result<()> {
        let mut aus = std::io::stderr().lock();
        if let Some((hoehe, breite)) = fenster::abmessungen() {
            bild.groesse(&mut aus, hoehe, breite)?;
        }
        let (text, cursor) = self.live.entwurf();
        bild.lauf_entwurf(&mut aus, text, cursor, self.live.hinweis().as_deref())
    }

    fn diktat_editieren(&mut self, bild: &Bildschirm) -> rustyline::Result<()> {
        let ergebnis = (|| {
            self.live.starten()?;
            self.entwurf_zeichnen(bild)?;
            while self.live.diktiert() {
                match self
                    .live
                    .lesen(Duration::from_millis(40), false, &self.bilder)?
                {
                    Schritt::Unterbrochen => return Err(ReadlineError::Interrupted),
                    Schritt::Blaettern(seiten) => {
                        bild.blaettern(&mut std::io::stderr().lock(), seiten)?
                    }
                    Schritt::Warten => continue,
                    Schritt::Zeichnen => {}
                    Schritt::Senden(text) => {
                        // Der Diktatdialog darf den Entwurf niemals einreichen.
                        let pos = text.len();
                        self.live.setzen(text, pos);
                    }
                }
                self.entwurf_zeichnen(bild)?;
            }
            Ok(())
        })();
        self.live.pausieren();
        let ergebnis = match ergebnis {
            Err(ReadlineError::Io(_)) => {
                self.live.lesefehler();
                Ok(())
            }
            sonst => sonst,
        };
        self.bilder.meldung(self.live.hinweis());
        ergebnis
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.live.pausieren();
        if let Some(bildschirm) = &self.bildschirm {
            let mut aus = std::io::stderr().lock();
            let _ = bildschirm.beenden(&mut aus).and_then(|()| aus.flush());
        }
    }
}

impl Eingabe for Terminal {
    fn lesen(&mut self, prompt: &str) -> Lesen {
        self.bilder.beginnen();
        let zeile = self.zeile_lesen(prompt, true);
        if zeile.is_err() {
            self.live.verwerfen();
        }
        self.gelesene_bilder = self.bilder.beenden(zeile.as_deref().ok());
        match zeile {
            Ok(text) => Lesen::Zeile(text),
            Err(ReadlineError::Interrupted) => Lesen::Unterbrochen,
            Err(_) => Lesen::Ende,
        }
    }

    fn bildmarken(&mut self) -> Vec<tempfile::NamedTempFile> {
        std::mem::take(&mut self.gelesene_bilder)
    }

    fn fragen(&mut self, frage: &str) -> Option<String> {
        self.bilder.pausieren();
        self.zeile_lesen(frage, false).ok()
    }

    fn freigabe(&mut self, frage: &str) -> Option<String> {
        // Die normale Terminalfläche bietet auch für sehr lange Argumente
        // Scrollback. Der kurze Antwortprompt bleibt davon unabhängig editierbar.
        // Zeichen, die schon vor der Frage am Terminal lagen, bleiben Teil
        // des Auftrags. Sie dürfen die neue Freigabe nicht bestätigen.
        let war_live = self.live.aktiv();
        if war_live {
            let _ = self.lauf_eingabe(false);
            self.live.vor_freigabe();
            self.live.pausieren();
        }
        self.bilder.pausieren();
        let frage = crate::terminal::terminal_sicher_zeile(frage);
        let bild = self.bildschirm.as_ref();
        {
            let mut aus = std::io::stderr().lock();
            if let Some(bild) = bild {
                bild.pause(&mut aus).ok()?;
            }
            writeln!(aus, "{frage}").and_then(|()| aus.flush()).ok()?;
        }
        self.editor.helper_mut()?.flaeche.setzen(None);
        let antwort = match self.editor.readline("> ") {
            Ok(antwort) => Some(antwort),
            Err(ReadlineError::Interrupted) => {
                // Im Raw-Modus liefert die Taste kein SIGINT an den Lauf.
                // Auch eine bereits offene Serie muss nach diesem Auftrag anhalten.
                self.sigint.fetch_max(1, Ordering::SeqCst);
                None
            }
            Err(_) => None,
        };
        self.editor.helper_mut()?.flaeche.setzen(bild.cloned());
        if let Some(bild) = bild {
            let mut aus = std::io::stderr().lock();
            bild.starten(&mut aus).and_then(|()| aus.flush()).ok()?;
        }
        if war_live {
            self.lauf_aktiv(true);
        }
        antwort
    }

    fn warteliste(&mut self, liste: &super::warteliste::Warteliste) {
        if let Some(bild) = &self.bildschirm {
            let mut aus = std::io::stderr().lock();
            let _ = bild.warteliste(&mut aus, liste).and_then(|()| aus.flush());
        }
    }

    fn lauf_aktiv(&mut self, aktiv: bool) {
        let Some(bild) = &self.bildschirm else { return };
        if !aktiv {
            self.live.pausieren();
        }
        let _ = bild.lauf_aktiv(&mut std::io::stderr().lock(), aktiv);
        if aktiv {
            self.bilder.beginnen();
            if self.live.starten().is_err() {
                self.live.lesefehler();
            }
            let _ = self.entwurf_zeichnen(bild);
        }
    }

    fn lauf_eingabe(&mut self, platz: bool) -> Option<String> {
        let bild = self.bildschirm.as_ref()?;
        if !self.live.aktiv() {
            return None;
        }
        let mut neu = false;
        loop {
            let Ok(schritt) = self.live.lesen(Duration::ZERO, platz, &self.bilder) else {
                self.live.lesefehler();
                neu = true;
                break;
            };
            match schritt {
                Schritt::Warten => break,
                Schritt::Zeichnen => neu = true,
                Schritt::Senden(text) => {
                    self.gelesene_bilder = self.bilder.beenden(Some(&text));
                    self.bilder.beginnen();
                    let _ = self.entwurf_zeichnen(bild);
                    return Some(text);
                }
                Schritt::Unterbrochen => {
                    self.sigint.fetch_add(1, Ordering::SeqCst);
                }
                Schritt::Blaettern(seiten) => {
                    let _ = bild.blaettern(&mut std::io::stderr().lock(), seiten);
                    neu = true;
                }
            }
        }
        if neu {
            let _ = self.entwurf_zeichnen(bild);
        }
        None
    }

    fn status(&mut self, text: &str) {
        self.status = text.to_owned();
        if let Some(bildschirm) = &self.bildschirm {
            let mut aus = std::io::stderr().lock();
            let _ = bildschirm.status(&mut aus, text).and_then(|()| aus.flush());
        }
    }

    fn effort_stufen(&mut self, stufen: Vec<&'static str>) {
        if let Some(helfer) = self.editor.helper_mut() {
            helfer.effort_stufen = stufen;
        }
    }
    fn getrennter_bildschirm(&self) -> bool {
        self.bildschirm.is_some()
    }

    fn merken(&mut self, zeile: &str) {
        if self.editor.add_history_entry(zeile).unwrap_or(false)
            && self.editor.append_history(&self.verlauf).is_ok()
        {
            let _ = std::fs::set_permissions(&self.verlauf, std::fs::Permissions::from_mode(0o600));
        }
    }

    fn interaktiv(&self) -> bool {
        true
    }
}

/// Zeilenweise Eingabe von stdin (kein Terminal).
pub struct Zeilen<R: std::io::BufRead> {
    quelle: R,
}

impl<R: std::io::BufRead> Zeilen<R> {
    pub fn neu(quelle: R) -> Self {
        Self { quelle }
    }

    fn zeile(&mut self) -> Option<String> {
        let mut text = String::new();
        match self.quelle.read_line(&mut text) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(text.trim_end_matches(['\n', '\r']).to_owned()),
        }
    }
}

impl<R: std::io::BufRead> Eingabe for Zeilen<R> {
    fn lesen(&mut self, _prompt: &str) -> Lesen {
        loop {
            let Some(mut text) = self.zeile() else {
                return Lesen::Ende;
            };
            while text.ends_with('\\') {
                text.push('\n');
                match self.zeile() {
                    Some(weiter) => text.push_str(&weiter),
                    None => break,
                }
            }
            if text.trim().is_empty() {
                continue;
            }
            return Lesen::Zeile(text);
        }
    }

    fn fragen(&mut self, _frage: &str) -> Option<String> {
        None
    }

    fn merken(&mut self, _zeile: &str) {}

    fn interaktiv(&self) -> bool {
        false
    }
}

/// Ob stdin ein Terminal ist.
#[must_use]
pub fn stdin_ist_terminal() -> bool {
    std::io::stdin().is_terminal()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn slash_vorschlaege_filtern_befehle_und_argumente() {
        let helfer = Helfer {
            farbe: false,
            backends: vec!["codex", "local"],
            effort_stufen: Vec::new(),
            bilder: Bildtaste::default(),
            flaeche: Editorflaeche::default(),
        };
        assert_eq!(
            helfer.vorschlaege("  /s", 4),
            (2, vec!["/skills", "/status"])
        );
        assert_eq!(helfer.vorschlaege("/access r", 9), (8, vec!["read"]));
        assert_eq!(helfer.vorschlaege("/backend c", 10), (9, vec!["codex"]));
        assert!(helfer.vorschlaege("//s", 3).1.is_empty());
        assert!(helfer.vorschlaege("/status", 2).1.is_empty());
        assert!(helfer.vorschlaege("/ä", 2).1.is_empty());
    }

    #[test]
    fn syntaxfarben_markieren_befehl_und_wert() {
        let mut helfer = Helfer {
            farbe: true,
            backends: Vec::new(),
            effort_stufen: Vec::new(),
            bilder: Bildtaste::default(),
            flaeche: Editorflaeche::default(),
        };
        assert_eq!(
            helfer.highlight(" /access read", 13),
            " \x1b[1;36m/access\x1b[0m \x1b[33mread\x1b[0m"
        );
        assert_eq!(helfer.highlight("/falsch", 7), "\x1b[31m/falsch\x1b[0m");
        assert_eq!(helfer.highlight("/tmp/datei", 10), "/tmp/datei");
        assert_eq!(helfer.highlight("\n/status", 8), "\n/status");
        helfer.farbe = false;
        assert_eq!(helfer.highlight("/access read", 12), "/access read");
    }

    #[test]
    fn editor_zeigt_eingefuegten_text_ohne_terminalbefehle() {
        let text = "vor\x1b[2J\u{202e}nach";
        for farbe in [false, true] {
            let helfer = Helfer {
                farbe,
                backends: Vec::new(),
                effort_stufen: Vec::new(),
                bilder: Bildtaste::default(),
                flaeche: Editorflaeche::default(),
            };
            assert_eq!(helfer.highlight(text, text.len()), "vornach");
        }
    }

    #[test]
    fn fortsetzung_mit_backslash() {
        assert_eq!(fortsetzungen_aufloesen("a \\\nb"), "a \nb");
        assert_eq!(fortsetzungen_aufloesen("ohne"), "ohne");
    }

    #[test]
    fn stdin_liest_zeilen_mit_fortsetzung_und_ueberspringt_leere() {
        let mut quelle = Zeilen::neu(Cursor::new("eins\n\nzwei \\\ndrei\n/status\n"));
        assert_eq!(quelle.lesen(""), Lesen::Zeile("eins".to_owned()));
        assert_eq!(quelle.lesen(""), Lesen::Zeile("zwei \\\ndrei".to_owned()));
        assert_eq!(quelle.lesen(""), Lesen::Zeile("/status".to_owned()));
        assert_eq!(quelle.lesen(""), Lesen::Ende);
    }
}
