//! Verbindet Rustylines blockierende Eingabe mit dem umschaltbaren Terminalraster.
//! Nur der Editor-Thread zeichnet. Das Fenstersignal weckt seinen normalen
//! Redraw-Pfad und lässt Text, Cursor, Verlauf und Bildmarken im selben Entwurf.

use std::borrow::Cow;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI16, Ordering};
use std::thread;

use rustyline::{
    Cmd, ConditionalEventHandler, Event, EventContext, EventHandler, ExternalPrinter, KeyCode,
    KeyEvent, Modifiers, RepeatCount,
};
use signal_hook::consts::SIGWINCH;
use signal_hook::iterator::{Handle, Signals};

use super::Bildschirm;

pub(super) fn abmessungen() -> Option<(u16, u16)> {
    let mass = rustix::termios::tcgetwinsize(std::io::stderr()).ok()?;
    Some((mass.ws_row, mass.ws_col))
}

/// Teilt SIGWINCH mit Rustyline. Ein kurzer Entwurf braucht für Rustyline
/// oft keinen neuen Umbruch, für die Warteliste aber trotzdem ein neues Raster.
pub(super) struct Fensterwecker {
    aktiv: Arc<AtomicBool>,
    signale: Handle,
    thread: Option<thread::JoinHandle<()>>,
}

impl Fensterwecker {
    pub(super) fn neu(mut ausgabe: impl ExternalPrinter + Send + 'static) -> io::Result<Self> {
        let mut signale = Signals::new([SIGWINCH])?;
        let handle = signale.handle();
        let aktiv = Arc::new(AtomicBool::new(false));
        let liest = aktiv.clone();
        let thread = thread::Builder::new()
            .name("chat-fenster".into())
            .spawn(move || {
                for _ in signale.forever() {
                    if liest.load(Ordering::Acquire) && ausgabe.print(String::new()).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            aktiv,
            signale: handle,
            thread: Some(thread),
        })
    }

    pub(super) fn liest(&self, aktiv: bool) {
        self.aktiv.store(aktiv, Ordering::Release);
    }
}

impl Drop for Fensterwecker {
    fn drop(&mut self) {
        self.signale.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Eine Blättertaste meldet ihre Richtung. Beim nachfolgenden Repaint führt
/// der Editor sie am gemeinsamen (synchronen) Bildschirm aus.
struct Blaettertaste {
    seiten: Arc<AtomicI16>,
    richtung: i16,
}

impl ConditionalEventHandler for Blaettertaste {
    fn handle(&self, _: &Event, _: RepeatCount, _: bool, _: &EventContext<'_>) -> Option<Cmd> {
        self.seiten.store(self.richtung, Ordering::Relaxed);
        Some(Cmd::Repaint)
    }
}

/// Positioniert den bestehenden Zeileneditor nach Rasterwechsel und beim Blättern.
#[derive(Default)]
pub(super) struct Editorflaeche {
    bild: Option<Bildschirm>,
    seiten: Arc<AtomicI16>,
}

impl Editorflaeche {
    pub(super) fn setzen(&mut self, bild: Option<Bildschirm>) {
        self.bild = bild;
        self.seiten.store(0, Ordering::Relaxed);
    }

    pub(super) fn aktiv(&self) -> bool {
        self.bild.is_some()
    }

    pub(super) fn blaettertasten(&self) -> [(KeyEvent, EventHandler); 2] {
        [(KeyCode::PageUp, 1), (KeyCode::PageDown, -1)].map(|(taste, richtung)| {
            let bindung = Blaettertaste {
                seiten: self.seiten.clone(),
                richtung,
            };
            (
                KeyEvent(taste, Modifiers::NONE),
                EventHandler::Conditional(Box::new(bindung)),
            )
        })
    }

    pub(super) fn prompt<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let Some(bild) = &self.bild else {
            return Cow::Borrowed(text);
        };
        // Rustyline schreibt zuerst seinen bisherigen Entwurf frei, dann diesen
        // Präfix und danach Inhalt und Cursor. Auch ein leerer ExternalPrint
        // kann so weder eine Zeile verschieben noch den neuen Entwurf löschen.
        let mut aus = Vec::new();
        if let Some((hoehe, breite)) = abmessungen() {
            let _ = bild.groesse(&mut aus, hoehe, breite);
        }
        let seiten = self.seiten.swap(0, Ordering::Relaxed);
        if seiten != 0 {
            let _ = bild.blaettern(&mut aus, seiten);
        }
        let _ = bild.editorposition(&mut aus);
        aus.extend_from_slice(text.as_bytes());
        String::from_utf8(aus).map_or(Cow::Borrowed(text), Cow::Owned)
    }
}
