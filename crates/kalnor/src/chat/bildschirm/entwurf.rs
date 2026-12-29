//! Sichtfenster für den vereinheitlichten Composer im Terminal-Chat (Leerlauf
//! und laufender Auftrag). Cursorposition wird ausschließlich aus sichtbaren
//! Zellbreiten berechnet; ANSI-Farben entstehen erst beim Rendern der Zeilen.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::Raster;
use crate::terminal::{terminal_sicher, terminal_sicher_zeile};

/// Eingabedaten zum Rendern des aktiven Composers.
pub(in crate::chat) struct EntwurfKontext<'a> {
    pub(in crate::chat) prompt: &'a str,
    pub(in crate::chat) text: &'a str,
    pub(in crate::chat) cursor: usize,
    pub(in crate::chat) placeholder: Option<&'a str>,
    pub(in crate::chat) ghost_hint: Option<&'a str>,
    pub(in crate::chat) hinweis: Option<&'a str>,
    pub(in crate::chat) farbe: bool,
    pub(in crate::chat) akzent: u8,
    pub(in crate::chat) syntax_slash: bool,
    pub(in crate::chat) bild_marken: &'a [String],
    pub(in crate::chat) gueltige_befehle: &'a [&'a str],
    pub(in crate::chat) gueltige_args: &'a [&'a str],
}

pub(super) struct LaufEntwurf {
    prompt: String,
    text: String,
    cursor: usize,
    placeholder: Option<String>,
    ghost_hint: Option<String>,
    pub(super) hinweis: Option<String>,
    farbe: bool,
    akzent: u8,
    syntax_slash: bool,
    bild_marken: Vec<String>,
    gueltige_befehle: Vec<String>,
    gueltige_args: Vec<String>,
    pub(super) zeilen: Vec<String>,
    pub(super) position: (usize, usize),
}

fn kuerzen_zellen(text: &str, max: usize) -> &str {
    let mut genutzt = 0;
    for (byte, cluster) in text.grapheme_indices(true) {
        let w = UnicodeWidthStr::width(cluster);
        if genutzt + w > max {
            return &text[..byte];
        }
        genutzt += w;
    }
    text
}

impl LaufEntwurf {
    pub(super) fn neu(ctx: EntwurfKontext<'_>, raster: Raster) -> Self {
        let cursor = ctx.text.floor_char_boundary(ctx.cursor.min(ctx.text.len()));
        let cursor = terminal_sicher(&ctx.text[..cursor])
            .replace('\t', "    ")
            .len();
        let text = terminal_sicher(ctx.text).replace('\t', "    ");
        let prompt = terminal_sicher_zeile(ctx.prompt).into_owned();
        let mut entwurf = Self {
            prompt,
            cursor: cursor.min(text.len()),
            text,
            placeholder: ctx
                .placeholder
                .map(|p| terminal_sicher_zeile(p).into_owned()),
            ghost_hint: ctx
                .ghost_hint
                .map(|h| terminal_sicher_zeile(h).into_owned()),
            hinweis: ctx.hinweis.map(|h| terminal_sicher_zeile(h).into_owned()),
            farbe: ctx.farbe,
            akzent: ctx.akzent,
            syntax_slash: ctx.syntax_slash,
            bild_marken: ctx.bild_marken.to_vec(),
            gueltige_befehle: ctx
                .gueltige_befehle
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            gueltige_args: ctx.gueltige_args.iter().map(|s| (*s).to_owned()).collect(),
            zeilen: Vec::new(),
            position: (1, 1),
        };
        entwurf.anpassen(raster);
        entwurf
    }

    /// Erhält bei Umbruch den logischen Cursor im dreizeiligen Sichtfenster.
    /// Eine freie Randspalte verhindert automatisches Weiterscrollen des Terminals.
    pub(super) fn anpassen(&mut self, raster: Raster) {
        let prompt = if raster.breite >= 4 {
            self.prompt.as_str()
        } else {
            ""
        };
        let einzug = UnicodeWidthStr::width(prompt);
        let budget = raster.breite.saturating_sub(einzug + 1).max(1);
        let hoehe = raster.editorende() - raster.editoranfang() + 1;
        let (anfang, mut rohzeilen, cur_zeile, cur_spalte) = self.umbrechen(budget, hoehe);

        self.zeilen = Vec::with_capacity(rohzeilen.len());
        for (i, roh) in rohzeilen.drain(..).enumerate() {
            let praefix = if i + anfang == 0 {
                if self.farbe && !prompt.is_empty() {
                    format!("\x1b[1;38;5;{}m{prompt}\x1b[0m", self.akzent)
                } else {
                    prompt.to_owned()
                }
            } else if einzug > 0 {
                " ".repeat(einzug)
            } else {
                String::new()
            };
            let mut stil_zeile = self.zeile_faerben(&roh, i + anfang == 0);
            if i + anfang == 0
                && self.text.is_empty()
                && let Some(ph) = &self.placeholder
            {
                let gek = kuerzen_zellen(ph, budget);
                stil_zeile = if self.farbe {
                    format!("\x1b[2m{gek}\x1b[0m")
                } else {
                    gek.to_owned()
                };
            } else if i + anfang == cur_zeile
                && self.cursor == self.text.len()
                && let Some(ghost) = &self.ghost_hint
            {
                let platz = budget.saturating_sub(UnicodeWidthStr::width(roh.as_str()));
                let gek = kuerzen_zellen(ghost, platz);
                if !gek.is_empty() {
                    if self.farbe {
                        stil_zeile.push_str(&format!("\x1b[2m{gek}\x1b[0m"));
                    } else {
                        stil_zeile.push_str(gek);
                    }
                }
            }
            self.zeilen.push(format!("{praefix}{stil_zeile}"));
        }
        self.position = (
            raster.editoranfang() + cur_zeile.saturating_sub(anfang),
            (einzug + cur_spalte + 1).min(raster.breite),
        );
    }

    fn umbrechen(&self, budget: usize, hoehe: usize) -> (usize, Vec<String>, usize, usize) {
        let mut anfang = 0;
        let mut zeilen = vec![String::new()];
        let mut spalte = 0;
        let mut nach_umbruch = false;
        let mut cursor = None;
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
        let (cz, cs) = cursor.unwrap_or((anfang, 0));
        (anfang, zeilen, cz, cs)
    }

    fn zeile_faerben(&self, roh: &str, erste_zeile: bool) -> String {
        if !self.farbe {
            return roh.to_owned();
        }
        if erste_zeile && self.syntax_slash {
            let trimmed = roh.trim_start_matches(' ');
            if trimmed.starts_with('/') && !trimmed.starts_with("//") {
                let befehl = trimmed.split_whitespace().next().unwrap_or_default();
                if befehl.len() > 1 && befehl[1..].chars().all(|c| c.is_ascii_alphabetic()) {
                    let einzug = roh.len() - trimmed.len();
                    let ok = self.gueltige_befehle.iter().any(|b| b.starts_with(befehl));
                    let code = if ok { "1;36" } else { "31" };
                    let rest = &trimmed[befehl.len()..];
                    let arg = rest.trim_start();
                    let rest_gef = if !arg.is_empty() && self.gueltige_args.iter().any(|a| a == arg)
                    {
                        format!("{}\x1b[33m{arg}\x1b[0m", &rest[..rest.len() - arg.len()])
                    } else {
                        rest.to_owned()
                    };
                    return format!("{}\x1b[{code}m{befehl}\x1b[0m{rest_gef}", &roh[..einzug]);
                }
            }
        }
        if self.bild_marken.is_empty() {
            return roh.to_owned();
        }
        let mut out = roh.to_owned();
        for marke in &self.bild_marken {
            if !marke.is_empty() {
                out = out.replace(marke, &format!("\x1b[38;5;{}m{marke}\x1b[39m", self.akzent));
            }
        }
        out
    }
}
