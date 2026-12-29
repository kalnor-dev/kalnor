//! Zellengenaues Raster für Verlauf, dynamische Warteliste, Auswahl-Overlay und
//! die drei Zeilen des vereinheitlichten Composers.

use std::fmt::Write as _;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::{Ansicht, Stil};
use crate::chat::warteliste::MAX_AUFTRAEGE;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Raster {
    pub(super) hoehe: usize,
    pub(super) breite: usize,
}

/// Ermittelt den längsten Präfix aus vollständigen Graphemen im Zellenbudget.
fn kuerzen(text: &str, platz: usize) -> &str {
    let mut verbraucht = 0;
    for (byte, cluster) in text.grapheme_indices(true) {
        verbraucht += UnicodeWidthStr::width(cluster);
        if verbraucht > platz {
            return &text[..byte];
        }
    }
    text
}

fn vorschau(text: &str, platz: usize) -> String {
    let aus = kuerzen(text, platz);
    if aus.len() == text.len() || platz == 0 {
        return aus.to_owned();
    }
    format!("{}…", kuerzen(aus, platz - 1))
}

impl Raster {
    pub(super) fn neu(zeilen: u16, spalten: u16) -> Self {
        Self {
            hoehe: usize::from(zeilen.max(1)),
            breite: usize::from(spalten.max(1)),
        }
    }

    fn trennspalte(self, hat_warteliste: bool) -> Option<usize> {
        if !hat_warteliste {
            return None;
        }
        (self.breite >= 110).then(|| self.breite - (self.breite / 3).min(46))
    }

    fn verlaufanfang(self) -> usize {
        if self.hoehe >= 20 { 4 } else { 3 }
    }

    pub(super) fn verlaufbreite(self, hat_warteliste: bool) -> usize {
        self.trennspalte(hat_warteliste)
            .unwrap_or(self.breite)
            .saturating_sub(4)
            .max(1)
    }

    pub(super) fn editoranfang(self) -> usize {
        self.hoehe.saturating_sub(4).max(1)
    }

    pub(super) fn editorende(self) -> usize {
        self.hoehe.saturating_sub(2).max(1)
    }

    fn bandhoehe(self, wartend: usize, hat_warteliste: bool) -> usize {
        if !hat_warteliste || self.trennspalte(hat_warteliste).is_some() {
            0
        } else if self.hoehe < 20 {
            1
        } else {
            1 + wartend.min(2)
        }
    }

    pub(super) fn verlaufhoehe(self, wartend: usize, hat_warteliste: bool) -> usize {
        self.editoranfang()
            .saturating_sub(1 + self.bandhoehe(wartend, hat_warteliste) + self.verlaufanfang())
    }
}

impl Ansicht {
    pub(super) fn hat_warteliste(&self) -> bool {
        !self.titel.is_empty() || self.serie_laeuft
    }

    /// Baut einen kompletten Frame inklusive Composer-Zeilen und optionalem Overlay.
    pub(super) fn frame(&self) -> Vec<String> {
        let raster = self.raster;
        let mut zeilen = vec![String::new(); raster.hoehe];
        let gesamt = raster.breite;
        let hat_wl = self.hat_warteliste();
        if raster.hoehe < 9 || gesamt < 20 {
            if raster.editoranfang() > 1 && hat_wl {
                let kurz = self.liste(gesamt, 1, false);
                if let Some(kopf) = kurz.into_iter().next() {
                    zeilen[raster.editoranfang() - 2] = kopf;
                }
            }
            if self.entwurf.is_some() && raster.editorende() < raster.hoehe {
                zeilen[raster.hoehe - 1] = vorschau(self.hilfe(), gesamt.saturating_sub(1));
            }
            return zeilen;
        }
        let marke = "K  KALNOR";
        let kopf = 0;
        zeilen[kopf] = format!("  {}", self.text(Stil::Akzent, marke));
        let rest = gesamt.saturating_sub(UnicodeWidthStr::width(marke) + 7);
        let projekt = vorschau(&self.projekt, rest);
        if !projekt.is_empty() {
            let rechts = gesamt.saturating_sub(1 + UnicodeWidthStr::width(projekt.as_str()));
            let _ = write!(zeilen[kopf], "\x1b[{rechts}G{projekt}");
        }

        let anfang = raster.verlaufanfang() - 1;
        let hoehe = raster.verlaufhoehe(self.titel.len(), hat_wl);
        let trennung = raster.trennspalte(hat_wl);
        zeilen[anfang - 1] = self.linie(trennung, '┬');
        for (zeile, (stil, text)) in zeilen[anfang..anfang + hoehe]
            .iter_mut()
            .zip(self.verlauf.sichtbar(hoehe))
        {
            *zeile = format!("  {}", self.text(stil, text));
        }
        if let Some(spalte) = trennung {
            let sidebar = self.liste(gesamt.saturating_sub(spalte + 3), hoehe, true);
            let rand = self.text(Stil::Leise, "│");
            for (i, zeile) in zeilen[anfang..anfang + hoehe].iter_mut().enumerate() {
                let _ = write!(zeile, "\x1b[{spalte}G{rand}");
                if let Some(text) = sidebar.get(i) {
                    zeile.push_str("  ");
                    zeile.push_str(text);
                }
            }
        } else if hat_wl {
            let h = raster.bandhoehe(self.titel.len(), hat_wl);
            for (zeile, text) in zeilen
                .iter_mut()
                .skip(anfang + hoehe)
                .take(h)
                .zip(self.liste(gesamt.saturating_sub(4), h, false))
            {
                *zeile = format!("  {text}");
            }
        }
        self.auswahl_box_einblenden(&mut zeilen, anfang, hoehe, hat_wl);
        self.overlay_einblenden(&mut zeilen, anfang, hoehe, hat_wl);
        let editor = raster.editoranfang() - 1;
        zeilen[editor - 1] = self.linie(trennung, '┴');
        let laeuft = self.lauf || self.serie_laeuft;
        if self.entwurf.is_none() && laeuft {
            let text = if self.serie_laeuft {
                format!(
                    "Prompt {}/{} · Enter follow-up",
                    self.begonnen,
                    self.begonnen + self.titel.len()
                )
            } else {
                "Type follow-up prompt…".to_owned()
            };
            zeilen[editor + 1] = format!(
                "  {}",
                self.text(Stil::Akzent, &vorschau(&text, gesamt.saturating_sub(4)))
            );
        }
        zeilen[raster.hoehe - 2] = format!(
            "  {}",
            self.text(
                Stil::Akzent,
                &vorschau(&self.status, gesamt.saturating_sub(4))
            )
        );
        zeilen[raster.hoehe - 1] = format!(
            "  {}",
            self.text(
                Stil::Leise,
                &vorschau(self.hilfe(), gesamt.saturating_sub(4))
            )
        );
        zeilen
    }

    fn auswahl_box_einblenden(
        &self,
        zeilen: &mut [String],
        anfang: usize,
        hoehe: usize,
        hat_wl: bool,
    ) {
        if self.overlay.is_some() {
            return;
        }
        let Some(auswahl_box) = &self.auswahl_box else {
            return;
        };
        let verlauf_breite = self.raster.verlaufbreite(hat_wl);
        let box_zeilen = auswahl_box.render(
            verlauf_breite.min(self.raster.breite.saturating_sub(4)),
            hoehe,
            self.farbe,
            self.akzent,
        );
        if box_zeilen.is_empty() {
            return;
        }
        let box_oben = (anfang + hoehe).saturating_sub(box_zeilen.len());
        for (i, text) in box_zeilen.into_iter().enumerate() {
            let idx = box_oben + i;
            if idx >= anfang && idx < anfang + hoehe {
                zeilen[idx] = format!("  {text}");
            }
        }
    }

    fn overlay_einblenden(&self, zeilen: &mut [String], anfang: usize, hoehe: usize, hat_wl: bool) {
        let Some(overlay) = &self.overlay else {
            return;
        };
        let verlauf_breite = self.raster.verlaufbreite(hat_wl);
        let box_zeilen = overlay.render(
            verlauf_breite.min(self.raster.breite.saturating_sub(4)),
            hoehe.saturating_sub(2).max(5),
            self.farbe,
            self.akzent,
        );
        let box_oben = anfang + hoehe.saturating_sub(box_zeilen.len()) / 2;
        for (i, text) in box_zeilen.into_iter().enumerate() {
            let idx = box_oben + i;
            if idx < anfang + hoehe {
                zeilen[idx] = format!("  {text}");
            }
        }
    }

    fn hilfe(&self) -> &str {
        if self.overlay.is_some() {
            "Up/Down select  ·  type filter  ·  Tab show all  ·  Enter confirm  ·  Esc cancel"
        } else if self.auswahl_box.is_some() {
            "Up/Down select  ·  Tab insert  ·  Enter confirm  ·  Esc close"
        } else if let Some(hinweis) = self.entwurf.as_ref().and_then(|e| e.hinweis.as_deref()) {
            hinweis
        } else if self.rueckfrage {
            "Enter confirm  ·  Ctrl+C cancel"
        } else if self.lauf || self.serie_laeuft {
            "Enter queue follow-up  ·  Ctrl+L redraw  ·  F4 dictate  ·  Ctrl+C stop"
        } else {
            "Tab complete  ·  Alt+Enter newline  ·  Ctrl+L redraw  ·  /clear new  ·  /cls clean  ·  /help"
        }
    }

    fn linie(&self, teilung: Option<usize>, knoten: char) -> String {
        let breite = self.raster.breite;
        let linie = match teilung {
            Some(spalte) => format!(
                "{}{knoten}{}",
                "─".repeat(spalte.saturating_sub(1)),
                "─".repeat(breite.saturating_sub(spalte))
            ),
            None => "─".repeat(breite),
        };
        self.text(Stil::Leise, &linie)
    }

    fn liste(&self, breite: usize, hoehe: usize, rechts: bool) -> Vec<String> {
        if hoehe == 0 {
            return Vec::new();
        }
        let kopf = format!("Queue {}/{MAX_AUFTRAEGE}", self.titel.len());
        let zusatz = if self.angehalten && !self.titel.is_empty() {
            "Not started"
        } else {
            ""
        };
        let erste = if hoehe == 1 && !self.titel.is_empty() {
            let markierung = if self.angehalten {
                "Not started · "
            } else {
                ""
            };
            format!(
                "{kopf}  ·  {markierung}{:02}  {}",
                self.begonnen + 1,
                vorschau(&self.titel[0], breite)
            )
        } else if !rechts && !zusatz.is_empty() {
            format!("{kopf}  ·  {zusatz}")
        } else {
            kopf
        };
        let mut zeilen = vec![self.text(Stil::Akzent, &vorschau(&erste, breite))];
        if rechts && !zusatz.is_empty() {
            zeilen.push(self.text(Stil::Leise, &vorschau(zusatz, breite)));
        }
        if rechts && hoehe > zeilen.len() + self.titel.len() && !self.titel.is_empty() {
            zeilen.push(String::new());
        }
        for (i, titel) in self
            .titel
            .iter()
            .enumerate()
            .take(hoehe.saturating_sub(zeilen.len()))
        {
            let platz = breite.saturating_sub(4);
            zeilen.push(format!(
                "{:02}  {}",
                self.begonnen + i + 1,
                vorschau(titel, platz)
            ));
        }
        zeilen
    }
}
