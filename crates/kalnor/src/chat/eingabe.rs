//! Zeileneingabe von `kalnor chat`: einheitlicher `crossterm`-Raw-Mode-Editor im
//! TUI-Modus; `rustyline` nur noch als Fallback ohne Alternate Screen und für
//! Freigaben im normalen Scrollback; `Zeilen` für stdin-Pipes.

use std::borrow::Cow;
use std::io::{IsTerminal as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use rustyline::completion::{Completer, Pair};
use rustyline::highlight::{CmdKind, Highlighter};
use rustyline::hint::{Hint, Hinter};
use rustyline::history::FileHistory;
use rustyline::validate::{ValidationContext, ValidationResult, Validator};
use rustyline::{
    Cmd, ColorMode, CompletionType, Config, Context, Editor, EventHandler, Helper, KeyEvent,
    Modifiers, error::ReadlineError,
};

use super::bildschirm::{AuswahlOverlay, Bildschirm, EntwurfKontext, OverlayEintrag};
use super::slash::{BEFEHLE, argumentwerte};

mod bildmarken;
mod fenster;
mod laufeditor;
mod verlauf_speicher;
pub(super) mod vorschlag;
use bildmarken::Bildtaste;
use laufeditor::{Laufeditor, Modus, Rohmodus, Schritt};
pub(super) use vorschlag::VorschlagSpeicher;

/// Was eine Leseoperation liefert.
#[derive(Debug, PartialEq, Eq)]
pub enum Lesen {
    /// Vollstaendige Eingabe (mehrzeilig bereits zusammengesetzt).
    Zeile(String),
    /// Ctrl+C am leeren Prompt.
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
    /// Öffnet im TUI-Modus ein interaktives Auswahl-Overlay.
    /// `None`: kein TUI (Aufrufer nutzt Textliste). `Some(None)`: abgebrochen.
    fn auswaehlen(
        &mut self,
        _titel: &str,
        _eintraege: Vec<OverlayEintrag>,
    ) -> Option<Option<String>> {
        None
    }
    /// Merkt eine abgeschickte Eingabe im Verlauf.
    fn merken(&mut self, zeile: &str);
    /// Ob ein Mensch am Terminal sitzt.
    fn interaktiv(&self) -> bool;
    /// Setzt Text für die nächste Eingabe im Composer (z. B. nach Auswahl in `/help`).
    fn vorbelegen(&mut self, _text: &str) {}
    /// Aktualisiert die Statuszeile, sofern ein Terminal sie anzeigt.
    fn status(&mut self, _text: &str) {}
    /// Aktualisiert die modellabhängigen Werte für die Vervollständigung.
    fn effort_stufen(&mut self, _stufen: Vec<&'static str>) {}
    /// Aktualisiert die Titel und den Zustand der Warteliste im Terminal.
    fn warteliste(&mut self, _liste: &super::warteliste::Warteliste) {}
    /// Übernimmt bei freiem Platz höchstens eine während des Laufs bestätigte Eingabe.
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

/// Hilfsobjekt für den nicht-TUI `rustyline`-Fallback.
struct Helfer {
    farbe: bool,
    backends: Vec<&'static str>,
    effort_stufen: Vec<&'static str>,
    bilder: Bildtaste,
}

impl Helfer {
    fn vorschlaege(&self, zeile: &str, pos: usize) -> (usize, Vec<&'static str>) {
        Laufeditor::vorschlaege(zeile, pos, &self.backends, &self.effort_stufen)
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
            || matches!(
                befehl,
                "/h" | "/quit" | "/effort" | "/new" | "/clean" | "/redraw"
            ) {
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

    fn highlight_hint<'a>(&self, hinweis: &'a str) -> Cow<'a, str> {
        if self.farbe {
            Cow::Owned(format!("\x1b[2m{hinweis}\x1b[0m"))
        } else {
            Cow::Borrowed(hinweis)
        }
    }

    fn highlight_char(&self, _zeile: &str, _pos: usize, _kind: CmdKind) -> bool {
        self.farbe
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

/// Terminal mit einheitlichem `crossterm`-TUI-Editor und `rustyline`-Fallback.
pub struct Terminal {
    editor: Editor<Helfer, FileHistory>,
    live: Laufeditor,
    verlauf: PathBuf,
    sigint: Arc<AtomicU32>,
    ansi: bool,
    bildschirm: Option<Bildschirm>,
    status: String,
    bilder: Bildtaste,
    gelesene_bilder: Vec<tempfile::NamedTempFile>,
    backends: Vec<&'static str>,
    effort_stufen: Vec<&'static str>,
    vorschlaege: Arc<VorschlagSpeicher>,
}

impl Terminal {
    /// Oeffnet den Editor und laedt den Verlauf aus `verlauf` (0600).
    pub fn neu(verlauf: PathBuf, sigint: Arc<AtomicU32>) -> Result<Self, String> {
        let ansi = std::io::stdout().is_terminal()
            && std::io::stderr().is_terminal()
            && std::env::var_os("TERM").is_some_and(|term| !term.is_empty() && term != "dumb");
        let konfig = Config::builder()
            .color_mode(ColorMode::Enabled)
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
        editor.bind_sequence(
            rustyline::KeyEvent(rustyline::KeyCode::Enter, Modifiers::ALT),
            EventHandler::Simple(Cmd::Newline),
        );
        let bilder = Bildtaste::default();
        editor.bind_sequence(
            KeyEvent::ctrl('V'),
            EventHandler::Conditional(Box::new(bilder.clone())),
        );
        let _ = editor.load_history(&verlauf);
        let backends = crate::backend::Backend::namen();
        editor.set_helper(Some(Helfer {
            farbe: ansi && std::env::var_os("NO_COLOR").is_none_or(|wert| wert.is_empty()),
            backends: backends.clone(),
            effort_stufen: Vec::new(),
            bilder: bilder.clone(),
        }));
        let live = Laufeditor::default().mit_verlauf(verlauf.clone());
        Ok(Self {
            editor,
            live,
            verlauf,
            sigint,
            ansi,
            bildschirm: None,
            status: "Starting…".to_owned(),
            bilder,
            gelesene_bilder: Vec::new(),
            backends,
            effort_stufen: Vec::new(),
            vorschlaege: Arc::new(VorschlagSpeicher::default()),
        })
    }

    /// Bindet den gemeinsamen Vorschlagsspeicher für die Live-Select-Box.
    pub(super) fn vorschlag_speicher(&mut self, speicher: Arc<VorschlagSpeicher>) {
        self.vorschlaege = speicher;
    }

    /// Initialisiert die alternative Terminalfläche vor der Begrüßung.
    pub(super) fn ansicht_starten(&mut self) -> Option<Bildschirm> {
        if !self.ansi {
            return None;
        }
        let (hoehe, breite) = fenster::abmessungen()?;
        let bild = Bildschirm::neu(hoehe, breite)?;
        let mut aus = std::io::stderr().lock();
        self.bildschirm = Some(bild.clone());
        let _ = bild.starten(&mut aus).and_then(|()| aus.flush());
        Some(bild)
    }

    fn entwurf_zeichnen(
        &self,
        bild: &Bildschirm,
        prompt: &str,
        modus: Modus,
    ) -> std::io::Result<()> {
        let mut aus = std::io::stderr().lock();
        let (text, cursor) = self.live.entwurf();
        let mut befehle: Vec<&str> = BEFEHLE.iter().map(|(n, _, _)| *n).collect();
        befehle.extend(["/h", "/quit", "/effort", "/new", "/clean", "/redraw"]);
        let args = if modus == Modus::Leerlauf {
            let cmd = text.split_whitespace().next().unwrap_or("");
            argumentwerte(cmd, &self.backends, &self.effort_stufen)
        } else {
            Vec::new()
        };
        let auswahl_box = if modus == Modus::Leerlauf {
            let daten = self.vorschlaege.snapshot();
            self.live.auswahl_box(modus, &daten)
        } else {
            None
        };
        let marken = self.bilder.marken();
        let placeholder = (modus != Modus::Frage).then_some("Ask Kalnor… (/ commands, @ files)");
        let hinweis = self.live.hinweis();
        let ctx = EntwurfKontext {
            prompt,
            text,
            cursor,
            placeholder,
            ghost_hint: None,
            hinweis: hinweis.as_deref(),
            farbe: bild.farbe(),
            akzent: bild.akzent(),
            syntax_slash: modus == Modus::Leerlauf,
            bild_marken: &marken,
            gueltige_befehle: &befehle,
            gueltige_args: &args,
        };
        bild.entwurf_zeichnen(&mut aus, ctx, modus == Modus::Frage, auswahl_box)
    }

    fn tastensturm_leeren(
        &mut self,
        bild: &Bildschirm,
        modus: Modus,
        daten: &vorschlag::VorschlagDaten,
    ) -> Option<Lesen> {
        for _ in 0..31 {
            if !event::poll(Duration::ZERO).unwrap_or(false) {
                break;
            }
            match self
                .live
                .lesen(Duration::ZERO, true, modus, &self.bilder, daten)
            {
                Ok(Schritt::Zeichnen) => {}
                Ok(Schritt::Groesse) => {
                    let mut aus = std::io::stderr().lock();
                    if let Some((h, b)) = fenster::abmessungen() {
                        let _ = bild.groesse(&mut aus, h, b);
                    }
                }
                Ok(Schritt::NeuZeichnen) => {
                    let _ = bild.neu_zeichnen(&mut std::io::stderr().lock());
                }
                Ok(Schritt::Hilfe) if self.live.entwurf().0.is_empty() => {
                    return Some(Lesen::Zeile("/help".to_owned()));
                }
                Ok(Schritt::Hilfe) => {}
                Ok(Schritt::Blaettern(seiten)) => {
                    let _ = bild.blaettern(&mut std::io::stderr().lock(), seiten);
                }
                Ok(Schritt::Senden(text)) => return Some(Lesen::Zeile(text)),
                Ok(Schritt::Unterbrochen) => return Some(Lesen::Unterbrochen),
                Ok(Schritt::Ende) | Err(_) => return Some(Lesen::Ende),
                Ok(Schritt::Warten) => break,
            }
        }
        None
    }

    fn zeile_lesen_tui(&mut self, bild: &Bildschirm, prompt: &str, modus: Modus) -> Lesen {
        let saved = if modus == Modus::Frage {
            Some(self.live.abgeben())
        } else {
            None
        };
        if self.live.starten().is_err() {
            self.live.lesefehler();
            return Lesen::Ende;
        }
        let mut letzte_version = self.vorschlaege.version();
        let ergebnis;
        let _ = self.entwurf_zeichnen(bild, prompt, modus);
        loop {
            let daten = self.vorschlaege.snapshot();
            match self
                .live
                .lesen(Duration::from_millis(80), true, modus, &self.bilder, &daten)
            {
                Ok(Schritt::Warten) => {
                    let neue_version = self.vorschlaege.version();
                    let vorschlag_update = neue_version != letzte_version;
                    if vorschlag_update {
                        letzte_version = neue_version;
                    }
                    let mut aus = std::io::stderr().lock();
                    let resized = fenster::abmessungen()
                        .is_some_and(|(h, b)| bild.groesse(&mut aus, h, b).unwrap_or(false));
                    drop(aus);
                    if resized || (vorschlag_update && !self.live.entwurf().0.is_empty()) {
                        let _ = self.entwurf_zeichnen(bild, prompt, modus);
                    }
                    continue;
                }
                Ok(Schritt::Zeichnen) => {
                    if let Some(wert) = self.tastensturm_leeren(bild, modus, &daten) {
                        ergebnis = wert;
                        break;
                    }
                }
                Ok(Schritt::Groesse) => {
                    let mut aus = std::io::stderr().lock();
                    if let Some((h, b)) = fenster::abmessungen() {
                        let _ = bild.groesse(&mut aus, h, b);
                    }
                }
                Ok(Schritt::NeuZeichnen) => {
                    let _ = bild.neu_zeichnen(&mut std::io::stderr().lock());
                }
                Ok(Schritt::Hilfe) if self.live.entwurf().0.is_empty() => {
                    ergebnis = Lesen::Zeile("/help".to_owned());
                    break;
                }
                Ok(Schritt::Hilfe) => {}
                Ok(Schritt::Blaettern(seiten)) => {
                    let _ = bild.blaettern(&mut std::io::stderr().lock(), seiten);
                }
                Ok(Schritt::Senden(text)) => {
                    ergebnis = Lesen::Zeile(text);
                    break;
                }
                Ok(Schritt::Unterbrochen) => {
                    ergebnis = Lesen::Unterbrochen;
                    break;
                }
                Ok(Schritt::Ende) | Err(_) => {
                    ergebnis = Lesen::Ende;
                    break;
                }
            }
            let _ = self.entwurf_zeichnen(bild, prompt, modus);
        }
        self.live.pausieren();
        let _ = bild.ausgabe(&mut std::io::stderr().lock());
        if let Some((text, cursor)) = saved {
            self.live.setzen(text, cursor);
        }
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
        let ergebnis = if let Some(bild) = self.bildschirm.clone() {
            let erg = self.zeile_lesen_tui(&bild, "› ", Modus::Leerlauf);
            if !matches!(erg, Lesen::Zeile(_)) {
                self.live.verwerfen();
            }
            erg
        } else {
            let prompt = crate::terminal::terminal_sicher_zeile(prompt);
            match self.editor.readline(prompt.as_ref()) {
                Ok(text) => Lesen::Zeile(text),
                Err(ReadlineError::Interrupted) => Lesen::Unterbrochen,
                Err(_) => Lesen::Ende,
            }
        };
        let zeile_ref = match &ergebnis {
            Lesen::Zeile(t) => Some(t.as_str()),
            _ => None,
        };
        self.gelesene_bilder = self.bilder.beenden(zeile_ref);
        ergebnis
    }

    fn bildmarken(&mut self) -> Vec<tempfile::NamedTempFile> {
        std::mem::take(&mut self.gelesene_bilder)
    }

    fn fragen(&mut self, frage: &str) -> Option<String> {
        self.bilder.pausieren();
        let frage = crate::terminal::terminal_sicher_zeile(frage);
        if let Some(bild) = self.bildschirm.clone() {
            match self.zeile_lesen_tui(&bild, frage.as_ref(), Modus::Frage) {
                Lesen::Zeile(text) => Some(text),
                _ => None,
            }
        } else {
            self.editor.readline(frage.as_ref()).ok()
        }
    }

    fn auswaehlen(
        &mut self,
        titel: &str,
        eintraege: Vec<OverlayEintrag>,
    ) -> Option<Option<String>> {
        let bild = self.bildschirm.clone()?;
        let _roh = Rohmodus::neu().ok()?;
        let overlay = AuswahlOverlay::neu(titel, eintraege);
        let _ = bild.overlay_setzen(&mut std::io::stderr().lock(), Some(overlay));
        let wahl = overlay_loop(&bild);
        let _ = bild.overlay_setzen(&mut std::io::stderr().lock(), None);
        Some(wahl)
    }

    fn freigabe(&mut self, frage: &str) -> Option<String> {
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
        let antwort = match self.editor.readline("> ") {
            Ok(antwort) => Some(antwort),
            Err(ReadlineError::Interrupted) => {
                self.sigint.fetch_max(1, Ordering::SeqCst);
                None
            }
            Err(_) => None,
        };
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
        let Some(bild) = self.bildschirm.clone() else {
            return;
        };
        if !aktiv {
            self.live.pausieren();
        }
        let _ = bild.lauf_aktiv(&mut std::io::stderr().lock(), aktiv);
        if aktiv {
            self.bilder.beginnen();
            if self.live.starten().is_err() {
                self.live.lesefehler();
            }
            let _ = self.entwurf_zeichnen(&bild, "› ", Modus::Laufend);
        }
    }

    fn lauf_eingabe(&mut self, platz: bool) -> Option<String> {
        let bild = self.bildschirm.clone()?;
        if !self.live.aktiv() {
            return None;
        }
        let mut neu = false;
        let daten = self.vorschlaege.snapshot();
        loop {
            let Ok(schritt) =
                self.live
                    .lesen(Duration::ZERO, platz, Modus::Laufend, &self.bilder, &daten)
            else {
                self.live.lesefehler();
                neu = true;
                break;
            };
            match schritt {
                Schritt::Warten => break,
                Schritt::Zeichnen => neu = true,
                Schritt::Groesse => {
                    if let Some((h, b)) = fenster::abmessungen() {
                        let _ = bild.groesse(&mut std::io::stderr().lock(), h, b);
                    }
                    neu = true;
                }
                Schritt::NeuZeichnen => {
                    let _ = bild.neu_zeichnen(&mut std::io::stderr().lock());
                    neu = true;
                }
                Schritt::Hilfe => {}
                Schritt::Senden(text) => {
                    self.gelesene_bilder = self.bilder.beenden(Some(&text));
                    self.bilder.beginnen();
                    let _ = self.entwurf_zeichnen(&bild, "› ", Modus::Laufend);
                    return Some(text);
                }
                Schritt::Unterbrochen => {
                    self.sigint.fetch_add(1, Ordering::SeqCst);
                }
                Schritt::Ende => {}
                Schritt::Blaettern(seiten) => {
                    let _ = bild.blaettern(&mut std::io::stderr().lock(), seiten);
                    neu = true;
                }
            }
        }
        if neu {
            let _ = self.entwurf_zeichnen(&bild, "› ", Modus::Laufend);
        }
        None
    }

    fn vorbelegen(&mut self, text: &str) {
        self.live.setzen(text.to_owned(), text.len());
    }

    fn status(&mut self, text: &str) {
        self.status = text.to_owned();
        if let Some(bildschirm) = &self.bildschirm {
            let mut aus = std::io::stderr().lock();
            let _ = bildschirm.status(&mut aus, text).and_then(|()| aus.flush());
        }
    }

    fn effort_stufen(&mut self, stufen: Vec<&'static str>) {
        self.effort_stufen = stufen.clone();
        if let Some(helfer) = self.editor.helper_mut() {
            helfer.effort_stufen = stufen;
        }
    }

    fn getrennter_bildschirm(&self) -> bool {
        self.bildschirm.is_some()
    }

    fn merken(&mut self, zeile: &str) {
        self.live.merken(zeile);
        if self.bildschirm.is_none()
            && self.editor.add_history_entry(zeile).unwrap_or(false)
            && self.editor.append_history(&self.verlauf).is_ok()
        {
            let _ = std::fs::set_permissions(&self.verlauf, std::fs::Permissions::from_mode(0o600));
        }
    }

    fn interaktiv(&self) -> bool {
        true
    }
}

fn overlay_loop(bild: &Bildschirm) -> Option<String> {
    loop {
        match event::poll(Duration::from_millis(50)) {
            Ok(false) => {
                if let Some((h, b)) = fenster::abmessungen() {
                    let _ = bild.groesse(&mut std::io::stderr().lock(), h, b);
                }
                continue;
            }
            Err(_) => return None,
            Ok(true) => {}
        }
        let Ok(ev) = event::read() else {
            return None;
        };
        let mut aus = std::io::stderr().lock();
        match ev {
            Event::Resize(_, _) => {
                while event::poll(Duration::ZERO).unwrap_or(false) {
                    let _ = event::read();
                }
                if let Some((h, b)) = fenster::abmessungen() {
                    let _ = bild.groesse(&mut aus, h, b);
                }
            }
            Event::Key(taste) if taste.kind != KeyEventKind::Release => {
                let ctrl = taste.modifiers.contains(KeyModifiers::CONTROL);
                match taste.code {
                    KeyCode::Esc => return None,
                    KeyCode::Char('c') if ctrl => return None,
                    KeyCode::Char('l') if ctrl => {
                        let _ = bild.neu_zeichnen(&mut aus);
                    }
                    KeyCode::Enter => {
                        return bild
                            .overlay_bearbeiten(&mut aus, |o| o.gewaehlt().map(|e| e.id.clone()))
                            .ok()
                            .flatten()
                            .flatten();
                    }
                    KeyCode::Up => {
                        let _ = bild.overlay_bearbeiten(&mut aus, |o| o.bewegen(-1));
                    }
                    KeyCode::Down => {
                        let _ = bild.overlay_bearbeiten(&mut aus, |o| o.bewegen(1));
                    }
                    KeyCode::Home => {
                        let _ = bild.overlay_bearbeiten(&mut aus, AuswahlOverlay::bewegen_anfang);
                    }
                    KeyCode::End => {
                        let _ = bild.overlay_bearbeiten(&mut aus, AuswahlOverlay::bewegen_ende);
                    }
                    KeyCode::PageUp => {
                        let _ = bild.overlay_bearbeiten(&mut aus, |o| o.bewegen(-5));
                    }
                    KeyCode::PageDown => {
                        let _ = bild.overlay_bearbeiten(&mut aus, |o| o.bewegen(5));
                    }
                    KeyCode::Tab => {
                        let _ = bild.overlay_bearbeiten(&mut aus, |o| o.toggle_alle());
                    }
                    KeyCode::Backspace => {
                        let _ = bild.overlay_bearbeiten(&mut aus, |o| o.loeschen());
                    }
                    KeyCode::Char(c) if !ctrl && !c.is_control() => {
                        let _ = bild.overlay_bearbeiten(&mut aus, |o| o.tippen(c));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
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
