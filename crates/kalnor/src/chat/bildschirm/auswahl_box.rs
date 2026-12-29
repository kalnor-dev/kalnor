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
    /// Rendert die Box über die volle verfügbare Breite mit kompakter Label-Spalte
    /// und linksbündig anschließender Beschreibung (wie ein moderner Command-Picker).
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
        let innen = max_breite.saturating_sub(4);
        let rahmen = "2";
        let akzent_code = format!("1;38;5;{akzent}");
        let gesamt = self.eintraege.len();
        let gewaehlt = self.auswahl.min(gesamt - 1);
        let mut start = gewaehlt.saturating_sub(listen_hoehe / 2);
        if start + listen_hoehe > gesamt {
            start = gesamt.saturating_sub(listen_hoehe);
        }

        let sichtbar = &self.eintraege[start..start + listen_hoehe];
        let hat_aktiv = self.eintraege.iter().any(|e| e.aktiv);
        let max_lbl = sichtbar
            .iter()
            .map(|e| UnicodeWidthStr::width(terminal_sicher_zeile(&e.label).as_ref()))
            .max()
            .unwrap_or(8);
        let lbl_ober = (innen / 3).max(16).min(innen.saturating_sub(8));
        let label_col = max_lbl.clamp(8.min(lbl_ober), lbl_ober.max(1));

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

        for (offset, eintrag) in sichtbar.iter().enumerate() {
            let pos = start + offset;
            let scroll = if offset == 0 && start > 0 {
                "▲"
            } else if offset + 1 == listen_hoehe && start + listen_hoehe < gesamt {
                "▼"
            } else {
                " "
            };
            let zeile = self.eintrag_zeile(
                eintrag,
                pos == gewaehlt,
                hat_aktiv,
                label_col,
                scroll,
                innen,
                farbe,
                &akzent_code,
            );
            zeilen.push(format!(
                "{} {zeile} {}",
                stil("│", farbe, rahmen),
                stil("│", farbe, rahmen),
            ));
        }

        zeilen.push(stil(&format!("╰{}╯", "─".repeat(innen + 2)), farbe, rahmen));
        zeilen
    }

    #[allow(clippy::too_many_arguments)]
    fn eintrag_zeile(
        &self,
        e: &OverlayEintrag,
        hervorgehoben: bool,
        hat_aktiv: bool,
        label_col: usize,
        scroll: &str,
        innen: usize,
        farbe: bool,
        akzent_code: &str,
    ) -> String {
        let zeiger = if hervorgehoben { "›" } else { " " };
        let praefix = if hat_aktiv {
            let stern = if e.aktiv { "*" } else { " " };
            format!("{zeiger} {stern} ")
        } else {
            format!("{zeiger} ")
        };
        let praefix_w = if hat_aktiv { 4 } else { 2 };
        let label_roh = terminal_sicher_zeile(&e.label);
        let label = kuerzen(&label_roh, label_col);
        let label_w = UnicodeWidthStr::width(label.as_str());
        let label_pad = " ".repeat(label_col.saturating_sub(label_w));

        let meta_roh = terminal_sicher_zeile(&e.meta);
        // Reserve: prefix + label_col + gap (2) + trailing " ▲" (2)
        let meta_max = innen.saturating_sub(praefix_w + label_col + 2 + 2);
        let (gap, meta, meta_w) = if meta_roh.is_empty() || meta_max == 0 {
            ("", String::new(), 0)
        } else {
            let gek = kuerzen(&meta_roh, meta_max);
            let w = UnicodeWidthStr::width(gek.as_str());
            ("  ", gek, w)
        };
        let verbraucht = praefix_w + label_col + gap.len() + meta_w + 2;
        let rest_pad = " ".repeat(innen.saturating_sub(verbraucht));
        let roh = format!("{praefix}{label}{label_pad}{gap}{meta}{rest_pad} {scroll}");

        if hervorgehoben {
            if farbe {
                format!("\x1b[7m{roh}\x1b[0m")
            } else {
                roh
            }
        } else if !e.bereit {
            stil(&roh, farbe, "2")
        } else if e.aktiv {
            let kopf = format!("{praefix}{label}{label_pad}");
            let schwanz = format!("{gap}{meta}{rest_pad} {scroll}");
            format!(
                "{}{}",
                stil(&kopf, farbe, akzent_code),
                stil(&schwanz, farbe, "2")
            )
        } else if meta_w > 0 {
            let kopf = format!("{praefix}{label}{label_pad}");
            let schwanz = format!("{gap}{meta}{rest_pad} {scroll}");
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
        let zeilen = b.render(120, 12, false, 173);
        assert_eq!(zeilen.len(), MAX_SICHTBAR + 2);
        let gesamt = zeilen.join("\n");
        assert!(gesamt.contains("Commands (7/12)"));
        assert!(gesamt.contains("▲"));
        assert!(gesamt.contains("▼"));
        assert!(gesamt.contains("›"));
        assert!(gesamt.contains("* /cmd5"));
        assert!(gesamt.contains("/cmd5     desc 5"));
        assert!(!gesamt.contains("\x1b[2J"));
        // Spans full width (no 96-col cap).
        assert!(UnicodeWidthStr::width(zeilen[0].as_str()) >= 116);
    }

    #[test]
    fn ohne_aktiven_eintrag_entfaellt_stern_spalte() {
        let b = AuswahlBox {
            titel: "Commands".to_owned(),
            eintraege: vec![eintrag("/help", "Show interactive help", false, true)],
            auswahl: 0,
        };
        let zeilen = b.render(80, 5, false, 173);
        assert!(zeilen[1].contains("│ › /help"));
        assert!(zeilen[1].contains("/help     Show interactive help"));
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
