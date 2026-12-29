//! Gemeinsamer Bildschirm des synchronen Terminal-Chats. Verwendet atomaren
//! DEC-2026-Synchronized-Output ohne VT100-Scroll-Region-Hacks und ohne
//! Blank-Flash bei Größenänderungen. Alle fremden Escape-Sequenzen werden vor
//! dem Rendern entfernt.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::rc::Rc;

use super::warteliste::Warteliste;
use crate::terminal::{terminal_sicher, terminal_sicher_zeile};
use entwurf::LaufEntwurf;
use raster::Raster;
use verlauf::Verlauf;

mod auswahl_box;
pub(super) mod entwurf;
pub(super) mod overlay;
mod raster;
mod verlauf;

pub(super) use auswahl_box::AuswahlBox;
pub(super) use entwurf::EntwurfKontext;
pub(super) use overlay::AuswahlOverlay;
pub use overlay::OverlayEintrag;

/// Nur diese vier Darstellungen können Inhalt einfärben; fremdes ANSI wird entfernt.
#[derive(Clone, Copy, Default)]
pub(super) enum Stil {
    #[default]
    Text,
    Leise,
    Akzent,
    Fehler,
}

/// Gemeinsamer Zugriff von Ausgabe und Eingabe in derselben synchronen Sitzung.
#[derive(Clone)]
pub(super) struct Bildschirm(Rc<RefCell<Ansicht>>);

struct Ansicht {
    raster: Raster,
    farbe: bool,
    akzent: u8,
    aktiv: bool,
    rueckfrage: bool,
    lauf: bool,
    entwurf: Option<LaufEntwurf>,
    auswahl_box: Option<AuswahlBox>,
    overlay: Option<AuswahlOverlay>,
    verlauf: Verlauf,
    projekt: String,
    status: String,
    titel: Vec<String>,
    begonnen: usize,
    angehalten: bool,
    serie_laeuft: bool,
    gezeichnet: Vec<String>,
    letzte_position: Option<(usize, usize)>,
    stapel: usize,
    schmutzig: bool,
}

impl Bildschirm {
    /// Baut einen Renderer für ein Terminal auf. Ein unbekanntes oder schon
    /// beim Start zu kleines Terminal benutzt den regulären Zeileneditor.
    pub(super) fn neu(zeilen: u16, spalten: u16) -> Option<Self> {
        if zeilen < 9 || spalten < 20 {
            return None;
        }
        let raster = Raster::neu(zeilen, spalten);
        Some(Self(Rc::new(RefCell::new(Ansicht {
            raster,
            farbe: std::env::var_os("NO_COLOR").is_none_or(|wert| wert.is_empty()),
            akzent: crate::appearance::terminal_accent(),
            aktiv: false,
            rueckfrage: false,
            lauf: false,
            entwurf: None,
            auswahl_box: None,
            overlay: None,
            verlauf: Verlauf::neu(raster.verlaufbreite(false)),
            projekt: String::new(),
            status: "Starting…".to_owned(),
            titel: Vec::new(),
            begonnen: 0,
            angehalten: false,
            serie_laeuft: false,
            gezeichnet: Vec::new(),
            letzte_position: None,
            stapel: 0,
            schmutzig: false,
        }))))
    }

    pub(super) fn farbe(&self) -> bool {
        self.0.borrow().farbe
    }

    pub(super) fn akzent(&self) -> u8 {
        self.0.borrow().akzent
    }

    /// Betritt die alternative Terminalfläche und zeichnet sie atomar vollständig.
    pub(super) fn starten(&self, aus: &mut impl Write) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        if !a.aktiv {
            write!(aus, "\x1b[?1049h\x1b[?7l")?;
            a.aktiv = true;
        }
        a.aufbauen(aus)
    }

    /// Gibt das ganze Terminal für Rückfragen außerhalb des Alternate Screens frei.
    pub(super) fn pause(&self, aus: &mut impl Write) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        if a.aktiv {
            write!(aus, "\x1b[?25h\x1b[?7h\x1b[r\x1b[?1049l")?;
            a.aktiv = false;
            a.rueckfrage = false;
            a.entwurf = None;
            a.auswahl_box = None;
            a.overlay = None;
            aus.flush()?;
        }
        Ok(())
    }

    /// Stellt das ursprüngliche Terminal wieder her und übergibt den lesbaren
    /// Verlauf seinem regulären Scrollback, auch nach einem Größenwechsel.
    pub(super) fn beenden(&self, aus: &mut impl Write) -> io::Result<()> {
        self.pause(aus)?;
        let a = self.0.borrow();
        let mut zeilen = a.verlauf.gesamt().peekable();
        while let Some(zeile) = zeilen.next() {
            if !zeile.is_empty() || zeilen.peek().is_some() {
                writeln!(aus, "{zeile}")?;
            }
        }
        aus.flush()
    }

    /// Erzwingt ein atomares vollständiges Neuzeichnen ohne Verlaufsverlust (`Ctrl+L`).
    pub(super) fn neu_zeichnen(&self, aus: &mut impl Write) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        if a.aktiv {
            a.aufbauen(aus)?;
        }
        Ok(())
    }

    /// Leert nur die sichtbare Verlaufsansicht (`/cls`). Der Verlauf bleibt in
    /// `gesamt()` erhalten und der Gesprächskontext wird nicht verändert.
    pub(super) fn ansicht_leeren(&self, aus: &mut impl Write) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        a.verlauf.ansicht_leeren();
        if a.aktiv {
            a.aufbauen(aus)?;
        }
        Ok(())
    }

    /// Leert Verlauf und Ansicht vollständig (`/clear` / `/new`).
    pub(super) fn alles_leeren(&self, aus: &mut impl Write) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        a.verlauf.alles_leeren();
        if a.aktiv {
            a.aufbauen(aus)?;
        }
        Ok(())
    }

    /// Startet einen Zeichen-Stapel; mehrere Updates werden zu einem Frame gebündelt.
    pub(super) fn stapel_starten(&self) {
        self.0.borrow_mut().stapel += 1;
    }

    /// Beendet einen Zeichen-Stapel und rendert genau einmal, falls etwas geändert wurde.
    pub(super) fn stapel_beenden(&self, aus: &mut impl Write) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        a.stapel = a.stapel.saturating_sub(1);
        if a.stapel == 0 && a.schmutzig {
            a.zeichnen(aus)?;
        }
        Ok(())
    }

    /// Bricht den Verlauf bei geänderter Terminalgröße neu um und zeichnet atomar neu.
    pub(super) fn groesse(
        &self,
        aus: &mut impl Write,
        zeilen: u16,
        spalten: u16,
    ) -> io::Result<bool> {
        let mut a = self.0.borrow_mut();
        let raster = Raster::neu(zeilen, spalten);
        if raster == a.raster {
            return Ok(false);
        }
        a.raster = raster;
        if let Some(entwurf) = &mut a.entwurf {
            entwurf.anpassen(raster);
        }
        let vb = raster.verlaufbreite(a.hat_warteliste());
        a.verlauf.breite(vb);
        if a.aktiv {
            a.aufbauen(aus)?;
        }
        Ok(true)
    }

    /// Aktualisiert den rechten Kopf mit Projekt und Git-Branch.
    pub(super) fn kopf(&self, aus: &mut impl Write, projekt: &str) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        a.projekt = terminal_sicher_zeile(projekt).into_owned();
        a.zeichnen(aus)
    }

    /// Hängt bereinigten Text mit seinen originalen Absatzgrenzen an.
    pub(super) fn verlauf(&self, aus: &mut impl Write, text: &str, stil: Stil) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        a.verlauf.anhaengen(&terminal_sicher(text), stil);
        a.zeichnen(aus)
    }

    /// Übernimmt die aktuell wartenden Titel und klappt die Queue-Spalte bei Bedarf ein/aus.
    pub(super) fn warteliste(&self, aus: &mut impl Write, liste: &Warteliste) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        let vorher = a.hat_warteliste();
        a.titel = liste
            .wartend()
            .iter()
            .map(|t| terminal_sicher_zeile(&t.text).into_owned())
            .collect();
        a.begonnen = liste.begonnen();
        a.angehalten = liste.angehalten();
        a.serie_laeuft = liste.laeuft();
        let nachher = a.hat_warteliste();
        if vorher != nachher {
            let vb = a.raster.verlaufbreite(nachher);
            a.verlauf.breite(vb);
            if a.aktiv && a.stapel == 0 {
                return a.aufbauen(aus);
            }
            a.gezeichnet.clear();
        }
        a.zeichnen(aus)
    }

    /// Wechselt die Tastenhilfe für laufende Einzelaufträge und Serien.
    pub(super) fn lauf_aktiv(&self, aus: &mut impl Write, aktiv: bool) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        if a.lauf && !aktiv {
            a.entwurf = None;
        }
        a.lauf = aktiv;
        a.zeichnen(aus)
    }

    /// Aktualisiert den Composer-Zustand (Leerlauf, Rückfrage oder laufender Auftrag)
    /// samt optionaler angedockter Select-Box in einem atomaren Frame.
    pub(super) fn entwurf_zeichnen(
        &self,
        aus: &mut impl Write,
        ctx: EntwurfKontext<'_>,
        rueckfrage: bool,
        auswahl_box: Option<AuswahlBox>,
    ) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        a.rueckfrage = rueckfrage;
        a.entwurf = Some(LaufEntwurf::neu(ctx, a.raster));
        a.auswahl_box = auswahl_box;
        a.zeichnen(aus)
    }

    /// Setzt oder schließt das interaktive Auswahl-Overlay.
    pub(super) fn overlay_setzen(
        &self,
        aus: &mut impl Write,
        overlay: Option<AuswahlOverlay>,
    ) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        a.overlay = overlay;
        a.zeichnen(aus)
    }

    /// Verändert das aktive Overlay und zeichnet genau ein Diff-Frame.
    pub(super) fn overlay_bearbeiten<R>(
        &self,
        aus: &mut impl Write,
        f: impl FnOnce(&mut AuswahlOverlay) -> R,
    ) -> io::Result<Option<R>> {
        let mut a = self.0.borrow_mut();
        let Some(overlay) = a.overlay.as_mut() else {
            return Ok(None);
        };
        let erg = f(overlay);
        a.zeichnen(aus)?;
        Ok(Some(erg))
    }

    /// Bewegt den sichtbaren Ausschnitt. Positive Seitenzahlen zeigen ältere Zeilen.
    pub(super) fn blaettern(&self, aus: &mut impl Write, seiten: i16) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        let hoehe = a.raster.verlaufhoehe(a.titel.len(), a.hat_warteliste());
        a.verlauf.blaettern(seiten, hoehe);
        a.zeichnen(aus)
    }

    /// Aktualisiert den Status ohne den Cursor der aktuellen Eingabe zu verschieben.
    pub(super) fn status(&self, aus: &mut impl Write, text: &str) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        a.status = terminal_sicher_zeile(text).into_owned();
        a.zeichnen(aus)
    }

    /// Leert den Composer-Zustand nach Abschluss einer Eingabe.
    pub(super) fn ausgabe(&self, aus: &mut impl Write) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        a.entwurf = None;
        a.auswahl_box = None;
        a.rueckfrage = false;
        a.zeichnen(aus)
    }
}

impl Ansicht {
    fn text(&self, stil: Stil, text: &str) -> String {
        if self.farbe {
            let farbe = match stil {
                Stil::Text => return text.to_owned(),
                Stil::Leise => "2",
                Stil::Akzent => return format!("\x1b[1;38;5;{}m{text}\x1b[0m", self.akzent),
                Stil::Fehler => "1;31",
            };
            format!("\x1b[{farbe}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn aufbauen(&mut self, aus: &mut impl Write) -> io::Result<()> {
        if !self.aktiv {
            return Ok(());
        }
        self.gezeichnet.clear();
        self.letzte_position = None;
        self.schmutzig = false;
        self.rahmen_schreiben(aus, true)
    }

    fn zeichnen(&mut self, aus: &mut impl Write) -> io::Result<()> {
        if !self.aktiv {
            return Ok(());
        }
        if self.stapel > 0 {
            self.schmutzig = true;
            return Ok(());
        }
        self.schmutzig = false;
        self.rahmen_schreiben(aus, false)
    }

    fn rahmen_schreiben(&mut self, aus: &mut impl Write, voll: bool) -> io::Result<()> {
        let mut neu = self.frame();
        if let Some(entwurf) = &self.entwurf {
            let anfang = self.raster.editoranfang() - 1;
            for (ziel, zeile) in neu[anfang..].iter_mut().zip(&entwurf.zeilen) {
                ziel.clone_from(zeile);
            }
        }
        let mut daten = String::new();
        for (i, zeile) in neu.iter().enumerate() {
            if !voll && self.gezeichnet.get(i) == Some(zeile) {
                continue;
            }
            let z = i + 1;
            let _ = write!(daten, "\x1b[{z};1H\x1b[2K{zeile}");
        }
        let neue_pos = self.entwurf.as_ref().map(|e| e.position);
        let cursor_bewegt = neue_pos != self.letzte_position;
        if voll || !daten.is_empty() || cursor_bewegt {
            let mut paket = String::with_capacity(daten.len() + 64);
            // DEC 2026 Synchronized Output: kein Blank-Flash beim Resize oder Redraw.
            paket.push_str("\x1b[?2026h\x1b[?25l");
            if voll {
                paket.push_str("\x1b[r\x1b[H");
            }
            paket.push_str(&daten);
            if let Some((z, s)) = neue_pos {
                let _ = write!(paket, "\x1b[{z};{s}H\x1b[?25h");
            } else {
                let z = self.raster.editoranfang();
                let _ = write!(paket, "\x1b[{z};1H");
            }
            paket.push_str("\x1b[?2026l");
            aus.write_all(paket.as_bytes())?;
            aus.flush()?;
        }
        self.letzte_position = neue_pos;
        self.gezeichnet = neu;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx<'a>(text: &'a str, cursor: usize, hinweis: Option<&'a str>) -> EntwurfKontext<'a> {
        EntwurfKontext {
            prompt: "› ",
            text,
            cursor,
            placeholder: Some("Ask Kalnor…"),
            ghost_hint: None,
            hinweis,
            farbe: false,
            akzent: 173,
            syntax_slash: true,
            bild_marken: &[],
            gueltige_befehle: &["/help", "/clear", "/cls"],
            gueltige_args: &[],
        }
    }

    #[test]
    fn dynamische_queue_spalte_und_reflow_bei_109_110_111_spalten() {
        let bild = Bildschirm::neu(24, 140).unwrap();
        let mut aus = Vec::new();
        bild.starten(&mut aus).unwrap();
        // Leere Warteliste -> volle Breite, keine Seitenleiste.
        assert!(!bild.0.borrow().frame().concat().contains("Queue 0/10"));
        assert!(!bild.0.borrow().frame().concat().contains('│'));

        let mut liste = Warteliste::default();
        for titel in ["aktiv", "界é\x1b[2J\nzweiter", "dritter"] {
            assert!(liste.aufnehmen(titel.to_owned().into()));
        }
        liste.naechster();
        liste.anhalten();
        bild.warteliste(&mut aus, &liste).unwrap();
        bild.verlauf(&mut aus, &"x".repeat(150), Stil::Text)
            .unwrap();
        for breite in [109, 110, 111, 80] {
            bild.groesse(&mut aus, 24, breite).unwrap();
            let a = bild.0.borrow();
            let frame = a.frame();
            let pos = frame.iter().position(|z| z.contains("Queue 2/10")).unwrap();
            if breite >= 110 {
                assert_eq!(pos, 3);
                assert!(frame[pos].contains('│'));
            } else {
                assert!(pos >= 15);
                assert!(!frame[pos].contains('│'));
            }
            let gesamt = frame.concat();
            assert!(gesamt.contains("02  界é\\nzweiter"));
            assert!(gesamt.contains("Not started"));
            assert!(!gesamt.contains("\x1b[2J"));
            assert_eq!(gesamt.matches('x').count(), 150);
        }
        bild.groesse(&mut aus, 14, 80).unwrap();
        let frame = bild.0.borrow().frame();
        assert!(
            frame
                .iter()
                .any(|z| z.contains("Queue 2/10") && z.contains("02  界é\\nzweiter"))
        );
    }

    #[test]
    fn synchronized_output_batching_und_clear_operationen() {
        let bild = Bildschirm::neu(20, 40).unwrap();
        let mut aus = Vec::new();
        bild.starten(&mut aus).unwrap();
        let start_out = String::from_utf8_lossy(&aus);
        assert!(start_out.contains("\x1b[?2026h"));
        assert!(start_out.contains("\x1b[?2026l"));
        assert!(!start_out.contains("\x1b[2J"));

        // Stapel bündelt mehrere Änderungen zu genau einem Write.
        aus.clear();
        bild.stapel_starten();
        bild.verlauf(&mut aus, "One\n", Stil::Text).unwrap();
        bild.verlauf(&mut aus, "Two\n", Stil::Text).unwrap();
        assert!(aus.is_empty());
        bild.stapel_beenden(&mut aus).unwrap();
        let batched = String::from_utf8_lossy(&aus);
        assert_eq!(batched.matches("\x1b[?2026h").count(), 1);
        assert!(batched.contains("One") && batched.contains("Two"));

        // /cls leert Ansicht, bewahrt gesamt().
        aus.clear();
        bild.ansicht_leeren(&mut aus).unwrap();
        assert!(!bild.0.borrow().frame().concat().contains("One"));
        assert!(bild.0.borrow().verlauf.gesamt().any(|z| z == "One"));

        // /clear leert alles.
        bild.alles_leeren(&mut aus).unwrap();
        assert!(!bild.0.borrow().verlauf.gesamt().any(|z| z == "One"));

        // Ctrl+L zeichnet komplett neu ohne Synchronized-Output-Lücke.
        aus.clear();
        bild.neu_zeichnen(&mut aus).unwrap();
        let redraw = String::from_utf8_lossy(&aus);
        assert!(redraw.contains("\x1b[?2026h") && redraw.contains("K  KALNOR"));
    }

    #[test]
    fn live_entwurf_erhaelt_zellencursor_bei_ausgabe_und_groessenwechsel() {
        let bild = Bildschirm::neu(20, 20).unwrap();
        let mut aus = Vec::new();
        bild.starten(&mut aus).unwrap();
        bild.lauf_aktiv(&mut aus, true).unwrap();
        let text = "eins\nzwei\ndrei\n1234567890123456界e\u{301}\x1b[2J!";
        let cursor = text.find('!').unwrap();
        aus.clear();
        bild.entwurf_zeichnen(
            &mut aus,
            ctx(text, cursor, Some("Queue full\x1b[2J")),
            false,
            None,
        )
        .unwrap();
        let ansicht = || {
            let a = bild.0.borrow();
            let e = a.entwurf.as_ref().unwrap();
            (e.zeilen.clone(), e.position)
        };
        assert_eq!(
            ansicht(),
            (
                vec![
                    "  drei".to_owned(),
                    "  1234567890123456".to_owned(),
                    "  界e\u{301}!".to_owned()
                ],
                (18, 6)
            )
        );
        let ausgabe = String::from_utf8_lossy(&aus);
        assert!(ausgabe.contains("Queue full"));
        assert!(!ausgabe.contains("\x1b[2J"));
        assert!(ausgabe.ends_with("\x1b[18;6H\x1b[?25h\x1b[?2026l"));

        aus.clear();
        bild.groesse(&mut aus, 20, 60).unwrap();
        assert_eq!(ansicht().1, (18, 22));
        assert!(aus.ends_with(b"\x1b[18;22H\x1b[?25h\x1b[?2026l"));
    }

    #[test]
    fn beenden_stellt_vorherigen_bildschirm_wieder_her_und_gibt_verlauf_einmal_aus() {
        let bild = Bildschirm::neu(24, 80).unwrap();
        let mut aus = Vec::new();
        bild.starten(&mut aus).unwrap();
        bild.verlauf(&mut aus, "Hallo\nWelt", Stil::Text).unwrap();
        aus.clear();
        bild.beenden(&mut aus).unwrap();
        assert_eq!(aus, b"\x1b[?25h\x1b[?7h\x1b[r\x1b[?1049lHallo\nWelt\n");
    }
}
