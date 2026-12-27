//! Sichtfenster für den Folgeauftrag während eines Laufs. Nur der sichtbare
//! Text ist Terminalausgabe; der Editor behält den ursprünglichen Entwurf.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::Raster;
use crate::terminal::{terminal_sicher, terminal_sicher_zeile};

pub(super) struct LaufEntwurf {
    text: String,
    cursor: usize,
    pub(super) hinweis: Option<String>,
    pub(super) zeilen: Vec<String>,
    pub(super) position: (usize, usize),
}

impl LaufEntwurf {
    pub(super) fn neu(text: &str, cursor: usize, hinweis: Option<&str>, raster: Raster) -> Self {
        // Den Präfix ebenfalls filtern, damit entfernte Steuersequenzen den
        // UTF-8-Byteoffset des Editors nicht auf eine spätere Spalte verschieben.
        let cursor = text.floor_char_boundary(cursor.min(text.len()));
        let cursor = terminal_sicher(&text[..cursor]).replace('\t', "    ").len();
        let text = terminal_sicher(text).replace('\t', "    ");
        let mut entwurf = Self {
            cursor: cursor.min(text.len()),
            text,
            hinweis: hinweis.map(|h| terminal_sicher_zeile(h).into_owned()),
            zeilen: Vec::new(),
            position: (1, 1),
        };
        entwurf.anpassen(raster);
        entwurf
    }

    /// Erhält bei Umbruch den logischen Cursor und lässt ihn im dreizeiligen
    /// Sichtfenster. Eine freie Randspalte verhindert automatisches Weiterscrollen.
    pub(super) fn anpassen(&mut self, raster: Raster) {
        let prompt = if raster.breite >= 4 { "› " } else { "" };
        let einzug = UnicodeWidthStr::width(prompt);
        let budget = raster.breite.saturating_sub(einzug + 1).max(1);
        let hoehe = raster.editorende() - raster.editoranfang() + 1;
        let mut anfang = 0;
        let mut zeilen = vec![String::new()];
        let mut spalte = 0;
        let mut nach_umbruch = false;
        let mut cursor = None;
        // Auch bei einem langen Paste werden nur die Bildschirmzeilen gepuffert.
        // Der leere Abschluss positioniert den Cursor nach einem abschließenden LF.
        for (byte, cluster) in self
            .text
            .grapheme_indices(true)
            .chain([(self.text.len(), "")])
        {
            let breite = UnicodeWidthStr::width(cluster);
            if nach_umbruch || (cluster != "\n" && spalte > 0 && spalte + breite > budget) {
                if zeilen.len() == hoehe {
                    if cursor.is_some() {
                        break;
                    }
                    zeilen.remove(0);
                    anfang += 1;
                }
                zeilen.push(String::new());
                spalte = 0;
            }
            if cursor.is_none() && (self.cursor < byte + cluster.len() || cluster.is_empty()) {
                cursor = Some((anfang + zeilen.len() - 1, spalte));
            }
            nach_umbruch = cluster == "\n";
            if !nach_umbruch && let Some(zeile) = zeilen.last_mut() {
                if breite > budget {
                    zeile.push('…');
                    spalte += 1;
                } else {
                    zeile.push_str(cluster);
                    spalte += breite;
                }
            }
        }
        let (zeile, spalte) = cursor.unwrap_or((anfang, 0));
        self.zeilen = zeilen;
        for (i, text) in self.zeilen.iter_mut().enumerate() {
            if i + anfang == 0 {
                text.insert_str(0, prompt);
            } else if einzug > 0 {
                text.insert_str(0, "  ");
            }
        }
        self.position = (
            raster.editoranfang() + zeile - anfang,
            (einzug + spalte + 1).min(raster.breite),
        );
    }
}
