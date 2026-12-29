//! Sitzungstext und seine sichtbaren Zeilen. Beim Streamen wird nur das Ende
//! der aktuellen Zeile neu umbrochen, bei einer Breitenänderung der Verlauf ab
//! der sichtbaren Startmarke (`/cls` blendet frühere Zeilen dauerhaft aus).

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::Stil;

#[derive(Default)]
struct Zeile {
    text: String,
    stil: Stil,
}

struct Abschnitt {
    zeile: usize,
    bereich: Range<usize>,
}

pub(super) struct Verlauf {
    zeilen: Vec<Zeile>,
    abschnitte: Vec<Abschnitt>,
    sichtbar_ab_zeile: usize,
    breite: usize,
    abstand: usize,
}

impl Verlauf {
    pub(super) fn neu(breite: usize) -> Self {
        Self {
            zeilen: vec![Zeile::default()],
            abschnitte: Vec::new(),
            sichtbar_ab_zeile: 0,
            breite: breite.max(1),
            abstand: 0,
        }
    }

    pub(super) fn anhaengen(&mut self, text: &str, stil: Stil) {
        let zuletzt = self.zeilen.len() - 1;
        let alte_anzahl = self.abschnitte.len();
        let mut start = 0;
        // Das letzte Graphem kann mit dem nächsten Delta verschmelzen. Auch
        // den vorherigen Umbruch neu prüfen, falls dieses Graphem breiter wird.
        for _ in 0..2 {
            if self.abschnitte.last().is_some_and(|a| a.zeile == zuletzt)
                && let Some(letzter) = self.abschnitte.pop()
            {
                start = letzter.bereich.start;
            }
        }
        for (i, teil) in text.split('\n').enumerate() {
            if i > 0 {
                self.zeilen.push(Zeile::default());
            }
            if let Some(letzte) = self.zeilen.last_mut() {
                if letzte.text.is_empty() {
                    letzte.stil = stil;
                }
                // Der Terminal-Tabulator kennt die Spaltengrenze der Ansicht nicht.
                if teil.contains('\t') {
                    letzte.text.push_str(&teil.replace('\t', "    "));
                } else {
                    letzte.text.push_str(teil);
                }
            }
        }
        let ab = zuletzt.max(self.sichtbar_ab_zeile);
        let von = if ab == zuletzt { start } else { 0 };
        self.umbrechen_ab(ab, von);
        if self.abstand > 0 {
            self.abstand += self.abschnitte.len().saturating_sub(alte_anzahl);
        }
    }

    /// Blendet alle bisherigen Zeilen aus der Bildschirmansicht aus, behält sie
    /// aber in `gesamt()` für den Sitzungs-Scrollback beim Beenden.
    pub(super) fn ansicht_leeren(&mut self) {
        if self.zeilen.last().is_some_and(|z| !z.text.is_empty()) {
            self.zeilen.push(Zeile::default());
        }
        self.sichtbar_ab_zeile = self.zeilen.len().saturating_sub(1);
        self.abschnitte.clear();
        self.abstand = 0;
    }

    /// Löscht den gesamten Verlauf inklusive `gesamt()`.
    pub(super) fn alles_leeren(&mut self) {
        self.zeilen = vec![Zeile::default()];
        self.sichtbar_ab_zeile = 0;
        self.abschnitte.clear();
        self.abstand = 0;
    }

    pub(super) fn breite(&mut self, breite: usize) {
        let breite = breite.max(1);
        if self.breite != breite {
            self.breite = breite;
            self.abschnitte.clear();
            self.umbrechen_ab(self.sichtbar_ab_zeile, 0);
        }
    }

    fn umbrechen_ab(&mut self, ab: usize, start: usize) {
        let ab = ab.max(self.sichtbar_ab_zeile);
        for (i, zeile) in self.zeilen.iter().enumerate().skip(ab) {
            let von = if i == ab { start } else { 0 };
            let teil = &zeile.text[von..];
            let mut anfang = von;
            let mut breite = 0;
            for (byte, cluster) in teil.grapheme_indices(true) {
                let zellen = UnicodeWidthStr::width(cluster);
                if breite > 0 && breite + zellen > self.breite {
                    let ende = von + byte;
                    self.abschnitte.push(Abschnitt {
                        zeile: i,
                        bereich: anfang..ende,
                    });
                    anfang = ende;
                    breite = 0;
                }
                breite += zellen;
            }
            self.abschnitte.push(Abschnitt {
                zeile: i,
                bereich: anfang..zeile.text.len(),
            });
        }
    }

    pub(super) fn sichtbar(&self, hoehe: usize) -> impl Iterator<Item = (Stil, &str)> {
        let ende = self.abschnitte.len().saturating_sub(
            self.abstand
                .min(self.abschnitte.len().saturating_sub(hoehe)),
        );
        self.abschnitte[ende.saturating_sub(hoehe)..ende]
            .iter()
            .map(|abschnitt| {
                let zeile = &self.zeilen[abschnitt.zeile];
                (zeile.stil, &zeile.text[abschnitt.bereich.clone()])
            })
    }

    pub(super) fn blaettern(&mut self, seiten: i16, hoehe: usize) {
        let schritt = hoehe.saturating_sub(1).max(1) * usize::from(seiten.unsigned_abs());
        self.abstand = if seiten > 0 {
            (self.abstand + schritt).min(self.abschnitte.len().saturating_sub(hoehe))
        } else {
            self.abstand.saturating_sub(schritt)
        };
    }

    pub(super) fn gesamt(&self) -> impl Iterator<Item = &str> {
        self.zeilen.iter().map(|z| z.text.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflow_erhaelt_zeichen_und_zusammengesetzte_grapheme_an_deltagrenzen() {
        let mut verlauf = Verlauf::neu(4);
        for stueck in ["ac", "e", "\u{301}界", "👩", "\u{200d}💻", "b\n", "ende"] {
            verlauf.anhaengen(stueck, Stil::Text);
        }
        let lese = |v: &Verlauf| {
            v.sichtbar(50)
                .map(|(_, t)| t.to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(lese(&verlauf), ["acé", "界👩‍💻", "b", "ende"]);
        verlauf.breite(16);
        assert_eq!(lese(&verlauf), ["acé界👩‍💻b", "ende"]);
        verlauf.breite(4);
        verlauf.blaettern(1, 2);
        assert_eq!(verlauf.sichtbar(2).next().unwrap().1, "界👩‍💻");
    }

    #[test]
    fn ansicht_leeren_versteckt_vorheriges_ueber_reflow_und_alles_leeren_loescht() {
        let mut verlauf = Verlauf::neu(20);
        verlauf.anhaengen("Before clear\n", Stil::Text);
        verlauf.ansicht_leeren();
        verlauf.anhaengen("After clear", Stil::Text);
        let sichtbar = |v: &Verlauf| {
            v.sichtbar(10)
                .map(|(_, t)| t.to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(sichtbar(&verlauf), ["After clear"]);
        verlauf.breite(10);
        assert_eq!(sichtbar(&verlauf), ["After clea", "r"]);
        let gesamt: Vec<_> = verlauf.gesamt().collect();
        assert!(gesamt.contains(&"Before clear"));
        assert!(gesamt.contains(&"After clear"));

        verlauf.alles_leeren();
        assert_eq!(verlauf.gesamt().collect::<Vec<_>>(), [""]);
        assert!(verlauf.sichtbar(10).all(|(_, t)| t.is_empty()));
    }
}
