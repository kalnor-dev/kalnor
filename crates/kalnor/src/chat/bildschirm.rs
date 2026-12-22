//! Gemeinsamer Bildschirm des synchronen Terminal-Chats. Der Renderer besitzt
//! alle Zeilen bis auf die drei Eingabezeilen, die während `readline` dem Editor
//! gehören. Unvertrauenswürdiger Text wird vor der Positionierung bereinigt.

use std::cell::RefCell;
use std::io::{self, Write};
use std::rc::Rc;

use super::warteliste::Warteliste;
use crate::terminal::{terminal_sicher, terminal_sicher_zeile};
use entwurf::LaufEntwurf;
use raster::Raster;
use verlauf::Verlauf;

mod entwurf;
mod raster;
mod verlauf;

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
    editieren: bool,
    rueckfrage: bool,
    lauf: bool,
    entwurf: Option<LaufEntwurf>,
    verlauf: Verlauf,
    projekt: String,
    status: String,
    titel: Vec<String>,
    begonnen: usize,
    angehalten: bool,
    serie_laeuft: bool,
    gezeichnet: Vec<String>,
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
            editieren: false,
            rueckfrage: false,
            lauf: false,
            entwurf: None,
            verlauf: Verlauf::neu(raster.verlaufbreite()),
            projekt: String::new(),
            status: "Bereit".to_owned(),
            titel: Vec::new(),
            begonnen: 0,
            angehalten: false,
            serie_laeuft: false,
            gezeichnet: Vec::new(),
        }))))
    }

    /// Betritt die alternative Terminalfläche und zeichnet sie vollständig.
    pub(super) fn starten(&self, aus: &mut impl Write) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        if !a.aktiv {
            write!(aus, "\x1b[?1049h")?;
            a.aktiv = true;
        }
        a.aufbauen(aus)
    }

    /// Gibt das ganze Terminal für mehrzeilige Rückfragen frei. Der Chattext
    /// bleibt im Renderer erhalten und ist nach `starten` wieder sichtbar.
    pub(super) fn pause(&self, aus: &mut impl Write) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        if a.aktiv {
            write!(aus, "\x1b[r\x1b[?1049l")?;
            a.aktiv = false;
            a.editieren = false;
            a.rueckfrage = false;
            a.entwurf = None;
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

    /// Bricht den Verlauf bei geänderter Terminalgröße neu um und positioniert
    /// den Editor zur erneuten Darstellung seines eigenen unveränderten Entwurfs.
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
        a.verlauf.breite(raster.verlaufbreite());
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

    /// Hängt bereinigten Text mit seinen originalen Absatzgrenzen an. Das
    /// Zeichnen schreibt nur geänderte Bildschirmzeilen mit fester Position.
    pub(super) fn verlauf(&self, aus: &mut impl Write, text: &str, stil: Stil) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        a.verlauf.anhaengen(&terminal_sicher(text), stil);
        a.zeichnen(aus)
    }

    /// Übernimmt die aktuell wartenden Titel in Ausführungsreihenfolge.
    pub(super) fn warteliste(&self, aus: &mut impl Write, liste: &Warteliste) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        a.titel = liste
            .wartend()
            .iter()
            .map(|t| terminal_sicher_zeile(&t.text).into_owned())
            .collect();
        a.begonnen = liste.begonnen();
        a.angehalten = liste.angehalten();
        a.serie_laeuft = liste.laeuft();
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

    /// Zeigt den Entwurf des Live-Editors mit seinem UTF-8-Bytecursor und einer
    /// optionalen Rückmeldung. Stromausgabe behält diesen Fokus bis zur Übergabe
    /// an den Zeileneditor, zur Ausgabe oder bis zum Ende des aktiven Laufs.
    pub(super) fn lauf_entwurf(
        &self,
        aus: &mut impl Write,
        text: &str,
        cursor: usize,
        hinweis: Option<&str>,
    ) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        if a.editieren {
            write!(aus, "\x1b[r")?;
            a.gezeichnet.clear();
        }
        a.editieren = false;
        a.rueckfrage = false;
        a.entwurf = Some(LaufEntwurf::neu(text, cursor, hinweis, a.raster));
        a.zeichnen(aus)?;
        a.entwurfsposition(aus)
    }

    /// Bewegt den sichtbaren Ausschnitt. Positive Seitenzahlen zeigen ältere Zeilen.
    pub(super) fn blaettern(&self, aus: &mut impl Write, seiten: i16) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        let hoehe = a.raster.verlaufhoehe(a.titel.len());
        a.verlauf.blaettern(seiten, hoehe);
        a.zeichnen(aus)
    }

    /// Aktualisiert den Status ohne den Cursor der aktuellen Eingabe zu verschieben.
    pub(super) fn status(&self, aus: &mut impl Write, text: &str) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        a.status = terminal_sicher_zeile(text).into_owned();
        a.zeichnen(aus)
    }

    /// Übergibt einen leeren, gegen den Verlauf abgegrenzten Bereich an `readline`.
    pub(super) fn editor(
        &self,
        aus: &mut impl Write,
        status: &str,
        auftrag: bool,
    ) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        a.status = terminal_sicher_zeile(status).into_owned();
        a.entwurf = None;
        a.editieren = true;
        a.rueckfrage = !auftrag;
        a.zeichnen(aus)?;
        a.editorbereich(aus)
    }

    /// Springt ausschließlich zum Beginn der ersten Eingabezeile.
    pub(super) fn editorposition(&self, aus: &mut impl Write) -> io::Result<()> {
        write!(aus, "\x1b[{};1H", self.0.borrow().raster.editoranfang())
    }

    /// Gibt die Editorzeilen wieder an die Ausgabefläche zurück.
    pub(super) fn ausgabe(&self, aus: &mut impl Write) -> io::Result<()> {
        let mut a = self.0.borrow_mut();
        a.entwurf = None;
        a.editieren = false;
        a.rueckfrage = false;
        write!(aus, "\x1b[r")?;
        for z in a.raster.editoranfang()..=a.raster.editorende() {
            write!(aus, "\x1b[{z};1H\x1b[2K")?;
        }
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

    fn editorbereich(&self, aus: &mut impl Write) -> io::Result<()> {
        let oben = self.raster.editoranfang();
        let unten = self.raster.editorende();
        if unten > oben {
            write!(aus, "\x1b[{oben};{unten}r")?;
        }
        for z in oben..=unten {
            write!(aus, "\x1b[{z};1H\x1b[2K")?;
        }
        write!(aus, "\x1b[{oben};1H")?;
        aus.flush()
    }

    fn aufbauen(&mut self, aus: &mut impl Write) -> io::Result<()> {
        write!(aus, "\x1b[r\x1b[2J\x1b[H")?;
        self.gezeichnet.clear();
        self.zeichnen(aus)?;
        if self.editieren {
            self.editorbereich(aus)?;
        } else {
            self.entwurfsposition(aus)?;
        }
        Ok(())
    }

    fn entwurfsposition(&self, aus: &mut impl Write) -> io::Result<()> {
        if self.aktiv
            && let Some(entwurf) = &self.entwurf
        {
            let (z, s) = entwurf.position;
            write!(aus, "\x1b[{z};{s}H")?;
            aus.flush()?;
        }
        Ok(())
    }

    fn zeichnen(&mut self, aus: &mut impl Write) -> io::Result<()> {
        if !self.aktiv {
            return Ok(());
        }
        let mut neu = self.frame();
        if let Some(entwurf) = &self.entwurf {
            let anfang = self.raster.editoranfang() - 1;
            for (ziel, zeile) in neu[anfang..].iter_mut().zip(&entwurf.zeilen) {
                ziel.clone_from(zeile);
            }
        }
        let mut daten = Vec::new();
        for (i, zeile) in neu.iter().enumerate() {
            if self.gezeichnet.get(i) == Some(zeile) {
                continue;
            }
            let z = i + 1;
            if self.editieren
                && (self.raster.editoranfang()..=self.raster.editorende()).contains(&z)
            {
                continue;
            }
            write!(daten, "\x1b[{z};1H\x1b[2K{zeile}")?;
        }
        if !daten.is_empty() {
            aus.write_all(b"\x1b7")?;
            aus.write_all(&daten)?;
            aus.write_all(b"\x1b8")?;
            aus.flush()?;
        }
        self.gezeichnet = neu;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflow_bei_109_110_111_spalten_erhaelt_auftraege_und_haelt_steuerzeichen_aus_dem_raster() {
        let bild = Bildschirm::neu(24, 80).unwrap();
        let mut aus = Vec::new();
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
            let pos = frame
                .iter()
                .position(|z| z.contains("Warteliste 2/10"))
                .unwrap();
            if breite >= 110 {
                assert_eq!(pos, 4);
                assert!(frame[pos].contains('│'));
            } else {
                assert!(pos >= 15);
                assert!(!frame[pos].contains('│'));
            }
            let gesamt = frame.concat();
            assert!(gesamt.contains("02  界é\\nzweiter"));
            assert!(gesamt.contains("Nicht gestartet"));
            assert!(!gesamt.contains("\x1b[2J"));
            assert_eq!(gesamt.matches('x').count(), 150);
        }
        bild.groesse(&mut aus, 14, 80).unwrap();
        let frame = bild.0.borrow().frame();
        assert!(
            frame
                .iter()
                .any(|z| z.contains("Warteliste 2/10") && z.contains("02  界é\\nzweiter"))
        );
    }

    #[test]
    fn live_entwurf_erhaelt_zellencursor_bei_ausgabe_umbruch_und_fokuswechsel() {
        let bild = Bildschirm::neu(20, 20).unwrap();
        let mut aus = Vec::new();
        bild.starten(&mut aus).unwrap();
        bild.lauf_aktiv(&mut aus, true).unwrap();
        let text = "eins\nzwei\ndrei\n1234567890123456界e\u{301}\x1b[2J!";
        let cursor = text.find('!').unwrap();
        aus.clear();
        bild.lauf_entwurf(&mut aus, text, cursor, Some("Warteliste voll\x1b[2J"))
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
        assert!(ausgabe.contains("Warteliste voll"));
        assert!(!ausgabe.contains("\x1b[2J"));
        assert!(ausgabe.ends_with("\x1b[18;6H"));

        aus.clear();
        bild.verlauf(&mut aus, "Stromtext", Stil::Text).unwrap();
        let update = String::from_utf8_lossy(&aus);
        assert!(update.starts_with("\x1b7") && update.ends_with("\x1b8"));
        assert!(!update.contains("123456789"));

        aus.clear();
        bild.groesse(&mut aus, 20, 60).unwrap();
        assert_eq!(ansicht().1, (18, 22));
        assert!(aus.ends_with(b"\x1b[18;22H"));
        bild.groesse(&mut aus, 1, 1).unwrap();
        assert_eq!(ansicht().1, (1, 1));
        bild.groesse(&mut aus, 20, 60).unwrap();
        bild.editor(&mut aus, "Rückfrage", false).unwrap();
        assert!(bild.0.borrow().entwurf.is_none());
        bild.lauf_entwurf(&mut aus, "Diktat", 0, None).unwrap();
        bild.ausgabe(&mut aus).unwrap();
        assert!(bild.0.borrow().entwurf.is_none());
    }

    #[test]
    fn beenden_stellt_vorherigen_bildschirm_wieder_her_und_gibt_verlauf_einmal_aus() {
        let bild = Bildschirm::neu(24, 80).unwrap();
        let mut aus = Vec::new();
        bild.starten(&mut aus).unwrap();
        bild.verlauf(&mut aus, "Hallo\nWelt", Stil::Text).unwrap();
        aus.clear();
        bild.beenden(&mut aus).unwrap();
        assert_eq!(aus, b"\x1b[r\x1b[?1049lHallo\nWelt\n");
    }
}
