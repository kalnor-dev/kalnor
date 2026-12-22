//! Zellengenaues Raster für Verlauf, Warteliste und die drei Zeilen des Editors.
//! Positionsbefehle und Farben entstehen erst nach der Textbereinigung.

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

    fn trennspalte(self) -> Option<usize> {
        (self.breite >= 110).then(|| self.breite - (self.breite / 3).min(46))
    }

    fn verlaufanfang(self) -> usize {
        if self.hoehe >= 20 { 5 } else { 3 }
    }

    pub(super) fn verlaufbreite(self) -> usize {
        self.trennspalte()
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

    fn bandhoehe(self, wartend: usize) -> usize {
        if self.trennspalte().is_some() {
            0
        } else if self.hoehe < 20 {
            1
        } else {
            1 + wartend.min(2)
        }
    }

    pub(super) fn verlaufhoehe(self, wartend: usize) -> usize {
        self.editoranfang()
            .saturating_sub(1 + self.bandhoehe(wartend) + self.verlaufanfang())
    }
}

impl Ansicht {
    /// Baut einen Frame ohne Editorinhalt. Der Editor besitzt seine Cursorzeilen exklusiv.
    pub(super) fn frame(&self) -> Vec<String> {
        let raster = self.raster;
        let mut zeilen = vec![String::new(); raster.hoehe];
        let gesamt = raster.breite;
        if raster.hoehe < 9 || gesamt < 20 {
            // Auch nach einer Verkleinerung unter die Startgröße darf die Eingabe
            // zurück in das reguläre Raster wachsen. Nutze die Zeile darüber.
            if raster.editoranfang() > 1 {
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
        // Keep the CLI mark legible in a terminal font: the custom logo uses a
        // geometric A, so the text fallback carries that same unmistakable mark.
        let marke = "A  KALNOR";
        let kopf = 0;
        zeilen[kopf] = format!("  {}", self.text(Stil::Akzent, marke));
        let rest = gesamt.saturating_sub(UnicodeWidthStr::width(marke) + 7);
        let projekt = vorschau(&self.projekt, rest);
        if !projekt.is_empty() {
            let rechts = gesamt - 1 - UnicodeWidthStr::width(projekt.as_str());
            let _ = write!(zeilen[kopf], "\x1b[{rechts}G{projekt}");
        }

        let anfang = raster.verlaufanfang() - 1;
        let hoehe = raster.verlaufhoehe(self.titel.len());
        let trennung = raster.trennspalte();
        zeilen[anfang - 1] = self.linie(trennung, '┬');
        for (zeile, (stil, text)) in zeilen[anfang..anfang + hoehe]
            .iter_mut()
            .zip(self.verlauf.sichtbar(hoehe))
        {
            *zeile = format!("  {}", self.text(stil, text));
        }
        // Der Scrollbereich hat nur vertikale Grenzen. Deshalb stehen auch die
        // Verlaufzeilen an absoluten Positionen und enthalten keine rohen LF.
        if let Some(spalte) = trennung {
            let sidebar = self.liste(gesamt - spalte - 3, hoehe, true);
            let rand = self.text(Stil::Leise, "│");
            for (i, zeile) in zeilen[anfang..anfang + hoehe].iter_mut().enumerate() {
                let _ = write!(zeile, "\x1b[{spalte}G{rand}");
                if let Some(text) = sidebar.get(i) {
                    zeile.push_str("  ");
                    zeile.push_str(text);
                }
            }
        } else {
            let h = raster.bandhoehe(self.titel.len());
            for (zeile, text) in zeilen
                .iter_mut()
                .skip(anfang + hoehe)
                .take(h)
                .zip(self.liste(gesamt - 4, h, false))
            {
                *zeile = format!("  {text}");
            }
        }
        let editor = raster.editoranfang() - 1;
        zeilen[editor - 1] = self.linie(trennung, '┴');
        let laeuft = self.lauf || self.serie_laeuft;
        if !self.editieren && self.entwurf.is_none() && laeuft {
            let text = if self.serie_laeuft {
                format!(
                    "Auftrag {}/{} · Folgeauftrag eingeben",
                    self.begonnen,
                    self.begonnen + self.titel.len()
                )
            } else {
                "Folgeauftrag eingeben".to_owned()
            };
            zeilen[editor + 1] = format!(
                "  {}",
                self.text(Stil::Akzent, &vorschau(&text, gesamt - 4))
            );
        }
        zeilen[raster.hoehe - 2] = format!(
            "  {}",
            self.text(Stil::Akzent, &vorschau(&self.status, gesamt - 4))
        );
        zeilen[raster.hoehe - 1] = format!(
            "  {}",
            self.text(Stil::Leise, &vorschau(self.hilfe(), gesamt - 4))
        );
        zeilen
    }

    fn hilfe(&self) -> &str {
        if let Some(hinweis) = self.entwurf.as_ref().and_then(|e| e.hinweis.as_deref()) {
            hinweis
        } else if self.rueckfrage {
            "Enter bestätigen  ·  Strg+C abbrechen"
        } else if (self.lauf || self.serie_laeuft) && !self.editieren {
            "Enter einreihen  ·  F4 Diktat  ·  Strg+C abbrechen"
        } else if self.entwurf.is_some() {
            "F4 Diktat beenden  ·  Esc verwerfen"
        } else {
            "Strg+V Bild  ·  Tab ergänzen  ·  F4 Diktat  ·  /queue  ·  /help  ·  Bild↑↓ Verlauf"
        }
    }

    fn linie(&self, teilung: Option<usize>, knoten: char) -> String {
        let breite = self.raster.breite;
        let linie = match teilung {
            Some(spalte) => format!(
                "{}{knoten}{}",
                "─".repeat(spalte - 1),
                "─".repeat(breite - spalte)
            ),
            None => "─".repeat(breite),
        };
        self.text(Stil::Leise, &linie)
    }

    fn liste(&self, breite: usize, hoehe: usize, rechts: bool) -> Vec<String> {
        if hoehe == 0 {
            return Vec::new();
        }
        let kopf = format!("Warteliste {}/{MAX_AUFTRAEGE}", self.titel.len());
        let zusatz = if self.angehalten && !self.titel.is_empty() {
            "Nicht gestartet"
        } else if self.titel.is_empty() && !self.serie_laeuft {
            "/queue"
        } else {
            ""
        };
        let erste = if hoehe == 1 && !self.titel.is_empty() {
            let markierung = if self.angehalten {
                "Nicht gestartet · "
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
            let hinweis = if zusatz == "/queue" {
                "/queue  Aufträge sammeln"
            } else {
                zusatz
            };
            zeilen.push(self.text(Stil::Leise, &vorschau(hinweis, breite)));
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
