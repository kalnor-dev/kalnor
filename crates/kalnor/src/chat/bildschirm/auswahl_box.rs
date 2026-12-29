//! Kompakte angedockte Select-Box direkt über dem Composer für Live-IntelliSense
//! (`/`-Befehle, Argumente, Modelle, Backends, MCP-Server, Skills, Läufe und `@`-Dateien).

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::OverlayEintrag;
use crate::terminal::terminal_sicher_zeile;

/// Maximale Anzahl sichtbarer Auswahlzeilen innerhalb der Box.
const MAX_SICHTBAR: usize = 8;

/// Datenmodell der angedockten Select-Box über dem Composer.
pub(in crate::chat) struct AuswahlBox {
    /// Kurzer Titel in der oberen Rahmenzeile (z. B. `Commands`, `Models`, `Files (@)`).
    pub(in crate::chat) titel: String,
    /// Bereits gefilterte und sortierte Vorschläge.
    pub(in crate::chat) eintraege: Vec<OverlayEintrag>,
    /// Index des aktuell hervorgehobenen Eintrags.
    pub(in crate::chat) auswahl: usize,
}

fn kuerzen(text: &str, platz: usize) -> String {
    if UnicodeWidthStr::width(text) <= platz {
        return text.to_owned();
    }
    if platz == 0 {
        return String::new();
    }
    let mut kurz = String::new();
    let mut genutzt = 0;
    for cluster in text.graphemes(true) {
        let w = UnicodeWidthStr::width(cluster);
        if genutzt + w > platz.saturating_sub(1) {
            break;
        }
        kurz.push_str(cluster);
        genutzt += w;
    }
    kurz.push('…');
    kurz
}

fn stil(text: &str, farbe: bool, code: &str) -> String {
    if farbe {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

impl AuswahlBox {
    /// Rendert die Box als gerahmte Zeilen passend zu `max_breite` und `max_hoehe`.
    pub(super) fn render(
        &self,
        max_breite: usize,
        max_hoehe: usize,
        farbe: bool,
        akzent: u8,
    ) -> Vec<String> {
        if self.eintraege.is_empty() || max_breite < 20 || max_hoehe < 3 {
            return Vec::new();
        }
        let listen_hoehe = max_hoehe
            .saturating_sub(2)
            .min(MAX_SICHTBAR)
            .min(self.eintraege.len());
        if listen_hoehe == 0 {
            return Vec::new();
        }
        let innen = max_breite.saturating_sub(4).min(96);
        let rahmen = "2";
        let akzent_code = format!("1;38;5;{akzent}");
        let gesamt = self.eintraege.len();
        let gewaehlt = self.auswahl.min(gesamt - 1);
        let mut start = gewaehlt.saturating_sub(listen_hoehe / 2);
        if start + listen_hoehe > gesamt {
            start = gesamt.saturating_sub(listen_hoehe);
        }

        let titel_sicher = terminal_sicher_zeile(&self.titel);
        let titel_text = format!(" {titel_sicher} ({}/{gesamt}) ", gewaehlt + 1);
        let titel_gekuerzt = kuerzen(&titel_text, innen);
        let striche = innen
            .saturating_sub(UnicodeWidthStr::width(titel_gekuerzt.as_str()))
            .saturating_add(1);
        let mut zeilen = Vec::with_capacity(listen_hoehe + 2);
        zeilen.push(format!(
            "{}{}{}",
            stil("╭─", farbe, rahmen),
            stil(&titel_gekuerzt, farbe, &akzent_code),
            stil(&format!("{}╮", "─".repeat(striche)), farbe, rahmen),
        ));

        for (offset, eintrag) in self
            .eintraege
            .iter()
            .skip(start)
            .take(listen_hoehe)
            .enumerate()
        {
            let pos = start + offset;
            let scroll = if offset == 0 && start > 0 {
                "▲"
            } else if offset + 1 == listen_hoehe && start + listen_hoehe < gesamt {
                "▼"
            } else {
                " "
            };
            let zeile =
                self.eintrag_zeile(eintrag, pos == gewaehlt, scroll, innen, farbe, &akzent_code);
            zeilen.push(format!(
                "{} {zeile} {}",
                stil("│", farbe, rahmen),
                stil("│", farbe, rahmen),
            ));
        }

        zeilen.push(stil(&format!("╰{}╯", "─".repeat(innen + 2)), farbe, rahmen));
        zeilen
    }

    fn eintrag_zeile(
        &self,
        e: &OverlayEintrag,
        hervorgehoben: bool,
        scroll: &str,
        innen: usize,
        farbe: bool,
        akzent_code: &str,
    ) -> String {
        let zeiger = if hervorgehoben { "›" } else { " " };
        let stern = if e.aktiv { "*" } else { " " };
        let label_roh = terminal_sicher_zeile(&e.label);
        let meta_roh = terminal_sicher_zeile(&e.meta);
        // Reserve: "› * " (4) + " ▲" (2) = 6 cells minimum overhead.
        let nutzbar = innen.saturating_sub(6);
        let meta_max = nutzbar / 2;
        let meta = if meta_roh.is_empty() {
            String::new()
        } else {
            kuerzen(&meta_roh, meta_max)
        };
        let meta_w = UnicodeWidthStr::width(meta.as_str());
        let label_max = nutzbar.saturating_sub(meta_w + usize::from(meta_w > 0));
        let label = kuerzen(&label_roh, label_max);
        let label_w = UnicodeWidthStr::width(label.as_str());
        let luecke = innen.saturating_sub(4 + label_w + meta_w + 2);
        let roh = format!(
            "{zeiger} {stern} {label}{}{meta} {scroll}",
            " ".repeat(luecke)
        );
        if hervorgehoben {
            if farbe {
                format!("\x1b[7m{roh}\x1b[0m")
            } else {
                roh
            }
        } else if !e.bereit {
            stil(&roh, farbe, "2")
        } else if e.aktiv {
            let kopf = format!("{zeiger} {stern} {label}");
            let rest = format!("{}{meta} {scroll}", " ".repeat(luecke));
            format!(
                "{}{}",
                stil(&kopf, farbe, akzent_code),
                stil(&rest, farbe, "2")
            )
        } else if meta_w > 0 {
            let kopf = format!("{zeiger} {stern} {label}{}", " ".repeat(luecke));
            let schwanz = format!("{meta} {scroll}");
            format!("{kopf}{}", stil(&schwanz, farbe, "2"))
        } else {
            roh
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eintrag(label: &str, meta: &str, aktiv: bool, bereit: bool) -> OverlayEintrag {
        OverlayEintrag {
            id: label.to_owned(),
            label: label.to_owned(),
            meta: meta.to_owned(),
            gruppe: String::new(),
            aktiv,
            bereit,
        }
    }

    #[test]
    fn rendert_kompakte_box_mit_scrollindikatoren_und_bereinigung() {
        let mut eintraege = Vec::new();
        for i in 0..12 {
            eintraege.push(eintrag(
                &format!("/cmd{i}\x1b[2J"),
                &format!("desc {i}"),
                i == 5,
                i != 11,
            ));
        }
        let b = AuswahlBox {
            titel: "Commands".to_owned(),
            eintraege,
            auswahl: 6,
        };
        let zeilen = b.render(60, 12, false, 173);
        assert_eq!(zeilen.len(), MAX_SICHTBAR + 2);
        let gesamt = zeilen.join("\n");
        assert!(gesamt.contains("Commands (7/12)"));
        assert!(gesamt.contains("▲"));
        assert!(gesamt.contains("▼"));
        assert!(gesamt.contains("›"));
        assert!(gesamt.contains("* /cmd5"));
        assert!(!gesamt.contains("\x1b[2J"));
    }

    #[test]
    fn zu_kleine_flaeche_oder_leer_liefert_nichts() {
        let leer = AuswahlBox {
            titel: "Empty".to_owned(),
            eintraege: Vec::new(),
            auswahl: 0,
        };
        assert!(leer.render(60, 10, false, 173).is_empty());
        let ein = AuswahlBox {
            titel: "X".to_owned(),
            eintraege: vec![eintrag("a", "b", false, true)],
            auswahl: 0,
        };
        assert!(ein.render(15, 5, false, 173).is_empty());
        assert!(ein.render(40, 2, false, 173).is_empty());
    }
}
