//! Interaktives Auswahl-Overlay für `/model`, `/backend` und `/runs` im
//! Terminal-Chat. Keine zusätzlichen Abhängigkeiten; nutzt nur `unicode-width`
//! und `unicode-segmentation` sowie die bestehende Terminalbereinigung.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::terminal::terminal_sicher_zeile;

/// Ein einzelner auswählbarer Eintrag im Overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverlayEintrag {
    /// Eindeutiger Rückgabewert bei Bestätigung mit Enter.
    pub id: String,
    /// Hauptbeschriftung in der Zeile.
    pub label: String,
    /// Kurzer Zusatz rechts neben dem Label (Kontext, Zustand, Grund).
    pub meta: String,
    /// Optionale Gruppenüberschrift (z. B. Backend-Name oder Server).
    pub gruppe: String,
    /// Ob dieser Eintrag aktuell aktiv gewählt ist.
    pub aktiv: bool,
    /// Ob der Eintrag sofort startbar/nutzbar ist.
    pub bereit: bool,
}

/// Zustand des zentrierten Auswahlfensters innerhalb der Verlaufsfläche.
pub(in crate::chat) struct AuswahlOverlay {
    titel: String,
    eintraege: Vec<OverlayEintrag>,
    filter: String,
    auswahl: usize,
    zeige_alle: bool,
}

fn kuerzen(text: &str, platz: usize) -> String {
    let mut verbraucht = 0;
    let mut byte_ende = text.len();
    for (byte, cluster) in text.grapheme_indices(true) {
        let w = UnicodeWidthStr::width(cluster);
        if verbraucht + w > platz {
            byte_ende = byte;
            break;
        }
        verbraucht += w;
    }
    if byte_ende == text.len() {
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

fn auffuellen(text: &str, ziel_breite: usize) -> String {
    let w = UnicodeWidthStr::width(text);
    if w >= ziel_breite {
        kuerzen(text, ziel_breite)
    } else {
        format!("{text}{}", " ".repeat(ziel_breite - w))
    }
}

fn stil(text: &str, farbe: bool, code: &str) -> String {
    if farbe {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

impl AuswahlOverlay {
    /// Erstellt ein neues Auswahl-Overlay; zeigt zunächst nur bereite Einträge,
    /// sofern mindestens einer bereit ist, und wählt den aktiven Eintrag vor.
    pub(in crate::chat) fn neu(titel: &str, mut eintraege: Vec<OverlayEintrag>) -> Self {
        for e in &mut eintraege {
            e.label = terminal_sicher_zeile(&e.label).into_owned();
            e.meta = terminal_sicher_zeile(&e.meta).into_owned();
            e.gruppe = terminal_sicher_zeile(&e.gruppe).into_owned();
        }
        let hat_bereite = eintraege.iter().any(|e| e.bereit);
        let mut overlay = Self {
            titel: terminal_sicher_zeile(titel).into_owned(),
            eintraege,
            filter: String::new(),
            auswahl: 0,
            zeige_alle: !hat_bereite,
        };
        let liste = overlay.gefiltert();
        if let Some(pos) = liste.iter().position(|&idx| overlay.eintraege[idx].aktiv) {
            overlay.auswahl = pos;
        }
        overlay
    }

    /// Indizes der Einträge, die aktuellem Filter und Bereitschaftsfilter entsprechen.
    pub(super) fn gefiltert(&self) -> Vec<usize> {
        let suche = self.filter.trim().to_lowercase();
        self.eintraege
            .iter()
            .enumerate()
            .filter(|(_, e)| self.zeige_alle || e.bereit)
            .filter(|(_, e)| {
                if suche.is_empty() {
                    return true;
                }
                e.label.to_lowercase().contains(&suche)
                    || e.id.to_lowercase().contains(&suche)
                    || e.meta.to_lowercase().contains(&suche)
                    || e.gruppe.to_lowercase().contains(&suche)
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    pub(super) fn versteckte_anzahl(&self) -> usize {
        if self.zeige_alle {
            0
        } else {
            self.eintraege.iter().filter(|e| !e.bereit).count()
        }
    }

    pub(in crate::chat) fn bewegen(&mut self, delta: isize) {
        let len = self.gefiltert().len();
        if len == 0 {
            self.auswahl = 0;
            return;
        }
        let aktuell = isize::try_from(self.auswahl.min(len - 1)).unwrap_or(0);
        let gesamt = isize::try_from(len).unwrap_or(1);
        let neu = (aktuell + delta).rem_euclid(gesamt);
        self.auswahl = usize::try_from(neu).unwrap_or(0);
    }

    pub(in crate::chat) fn bewegen_anfang(&mut self) {
        self.auswahl = 0;
    }

    pub(in crate::chat) fn bewegen_ende(&mut self) {
        let len = self.gefiltert().len();
        self.auswahl = len.saturating_sub(1);
    }

    pub(in crate::chat) fn tippen(&mut self, c: char) {
        if !c.is_control() {
            self.filter.push(c);
            self.auswahl = 0;
        }
    }

    pub(in crate::chat) fn loeschen(&mut self) {
        self.filter.pop();
        self.auswahl = 0;
    }

    pub(in crate::chat) fn toggle_alle(&mut self) {
        if self.eintraege.iter().any(|e| !e.bereit) {
            self.zeige_alle = !self.zeige_alle;
            self.auswahl = 0;
        }
    }

    pub(in crate::chat) fn gewaehlt(&self) -> Option<&OverlayEintrag> {
        let liste = self.gefiltert();
        let idx = *liste.get(self.auswahl)?;
        self.eintraege.get(idx)
    }

    /// Rendert die Box-Zeilen passend zu `max_breite` und `max_hoehe`.
    pub(super) fn render(
        &self,
        max_breite: usize,
        max_hoehe: usize,
        farbe: bool,
        akzent: u8,
    ) -> Vec<String> {
        if max_breite < 16 || max_hoehe < 5 {
            return Vec::new();
        }
        let innen = max_breite.saturating_sub(4).min(120);
        let mut zeilen = Vec::new();
        let rahmen_code = "2";
        let akzent_code = format!("1;38;5;{akzent}");

        let liste = self.gefiltert();
        let kopf_zaehler = if liste.is_empty() {
            "0/0".to_owned()
        } else {
            format!("{}/{}", self.auswahl.min(liste.len() - 1) + 1, liste.len())
        };
        let titel_text = format!(" {} ({kopf_zaehler}) ", self.titel);
        let titel_gekuerzt = kuerzen(&titel_text, innen.saturating_sub(2));
        let rest_striche = innen
            .saturating_sub(UnicodeWidthStr::width(titel_gekuerzt.as_str()))
            .saturating_add(2);
        let top = format!(
            "{}{}{}",
            stil("┌─", farbe, rahmen_code),
            stil(&titel_gekuerzt, farbe, &akzent_code),
            stil(
                &format!("{}┐", "─".repeat(rest_striche.saturating_sub(1))),
                farbe,
                rahmen_code
            ),
        );
        zeilen.push(top);

        let filter_inhalt = if self.filter.is_empty() {
            "Filter: type to search".to_owned()
        } else {
            format!("Filter: {}", self.filter)
        };
        let filter_zeile = auffuellen(&filter_inhalt, innen);
        zeilen.push(format!(
            "{} {} {}",
            stil("│", farbe, rahmen_code),
            if self.filter.is_empty() {
                stil(&filter_zeile, farbe, "2")
            } else {
                filter_zeile
            },
            stil("│", farbe, rahmen_code),
        ));
        zeilen.push(stil(
            &format!("├{}┤", "─".repeat(innen + 2)),
            farbe,
            rahmen_code,
        ));

        let versteckt = self.versteckte_anzahl();
        let fuss_hoehe = usize::from(versteckt > 0 || self.eintraege.iter().any(|e| !e.bereit)) + 1;
        let listen_hoehe = max_hoehe.saturating_sub(zeilen.len() + fuss_hoehe).max(1);
        self.render_eintraege(
            &mut zeilen,
            &liste,
            innen,
            listen_hoehe,
            farbe,
            &akzent_code,
            rahmen_code,
        );

        if fuss_hoehe > 1 {
            let hinweis = if versteckt > 0 {
                format!("+ {versteckt} unavailable hidden — Tab to show")
            } else {
                "Showing all entries — Tab to hide unavailable".to_owned()
            };
            zeilen.push(format!(
                "{} {} {}",
                stil("│", farbe, rahmen_code),
                stil(&auffuellen(&hinweis, innen), farbe, "2"),
                stil("│", farbe, rahmen_code),
            ));
        }
        zeilen.push(stil(
            &format!("└{}┘", "─".repeat(innen + 2)),
            farbe,
            rahmen_code,
        ));
        zeilen
    }

    #[allow(clippy::too_many_arguments)]
    fn render_eintraege(
        &self,
        zeilen: &mut Vec<String>,
        liste: &[usize],
        innen: usize,
        listen_hoehe: usize,
        farbe: bool,
        akzent_code: &str,
        rahmen_code: &str,
    ) {
        if liste.is_empty() {
            zeilen.push(format!(
                "{} {} {}",
                stil("│", farbe, rahmen_code),
                stil(&auffuellen("No matching entries", innen), farbe, "2"),
                stil("│", farbe, rahmen_code),
            ));
            return;
        }
        let gewaehlt = self.auswahl.min(liste.len() - 1);
        let mut start = gewaehlt.saturating_sub(listen_hoehe / 2);
        if start + listen_hoehe > liste.len() {
            start = liste.len().saturating_sub(listen_hoehe);
        }
        // Stelle sicher, dass der gewählte Eintrag trotz Gruppenüberschriften sichtbar bleibt.
        let braucht_zeilen = |von: usize| -> usize {
            let mut genutzt = 0;
            let mut gruppe = "";
            for &idx in &liste[von..=gewaehlt] {
                let g = self.eintraege[idx].gruppe.as_str();
                if !g.is_empty() && g != gruppe && genutzt + 1 < listen_hoehe {
                    genutzt += 1;
                    gruppe = g;
                }
                genutzt += 1;
            }
            genutzt
        };
        while start < gewaehlt && braucht_zeilen(start) > listen_hoehe {
            start += 1;
        }
        let hat_aktiv = self.eintraege.iter().any(|e| e.aktiv);
        let max_lbl = liste
            .iter()
            .skip(start)
            .take(listen_hoehe)
            .map(|&idx| UnicodeWidthStr::width(self.eintraege[idx].label.as_str()))
            .max()
            .unwrap_or(8);
        let lbl_ober = (innen / 3).max(16).min(innen.saturating_sub(8));
        let label_col = max_lbl.clamp(8.min(lbl_ober), lbl_ober.max(1));
        let praefix_w = if hat_aktiv { 4 } else { 2 };
        let mut zeilen_verbraucht = 0;
        let mut letzte_gruppe = "";
        let hat_oben = start > 0;
        for (rendered_count, (pos, &idx)) in liste.iter().enumerate().skip(start).enumerate() {
            if zeilen_verbraucht >= listen_hoehe {
                break;
            }
            let e = &self.eintraege[idx];
            if !e.gruppe.is_empty()
                && e.gruppe != letzte_gruppe
                && zeilen_verbraucht + 1 < listen_hoehe
            {
                let g = auffuellen(&e.gruppe, innen);
                zeilen.push(format!(
                    "{} {} {}",
                    stil("│", farbe, rahmen_code),
                    stil(&g, farbe, akzent_code),
                    stil("│", farbe, rahmen_code),
                ));
                letzte_gruppe = &e.gruppe;
                zeilen_verbraucht += 1;
            }
            let ist_erste = rendered_count == 0
                && (zeilen_verbraucht == 0
                    || (zeilen_verbraucht == 1 && !letzte_gruppe.is_empty()));
            let ist_letzte = zeilen_verbraucht + 1 == listen_hoehe;
            let hat_unten = pos + 1 < liste.len();
            let scroll = if ist_erste && hat_oben {
                "▲"
            } else if ist_letzte && hat_unten {
                "▼"
            } else {
                " "
            };
            let gefaellt = self.overlay_zeile(
                e,
                pos == gewaehlt,
                hat_aktiv,
                praefix_w,
                label_col,
                scroll,
                innen,
                farbe,
                akzent_code,
            );
            zeilen.push(format!(
                "{} {gefaellt} {}",
                stil("│", farbe, rahmen_code),
                stil("│", farbe, rahmen_code),
            ));
            zeilen_verbraucht += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn overlay_zeile(
        &self,
        e: &OverlayEintrag,
        hervorgehoben: bool,
        hat_aktiv: bool,
        praefix_w: usize,
        label_col: usize,
        scroll: &str,
        innen: usize,
        farbe: bool,
        akzent_code: &str,
    ) -> String {
        let zeiger = if hervorgehoben { "›" } else { " " };
        let praefix = if hat_aktiv {
            format!("{zeiger} {} ", if e.aktiv { "*" } else { " " })
        } else {
            format!("{zeiger} ")
        };
        let label = kuerzen(&e.label, label_col);
        let label_pad =
            " ".repeat(label_col.saturating_sub(UnicodeWidthStr::width(label.as_str())));
        let meta_max = innen.saturating_sub(praefix_w + label_col + 2 + 2);
        let (gap, meta, meta_w) = if e.meta.is_empty() || meta_max == 0 {
            ("", String::new(), 0)
        } else {
            let gek = kuerzen(&e.meta, meta_max);
            let w = UnicodeWidthStr::width(gek.as_str());
            ("  ", gek, w)
        };
        let rest_pad =
            " ".repeat(innen.saturating_sub(praefix_w + label_col + gap.len() + meta_w + 2));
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

    fn eintrag(id: &str, gruppe: &str, bereit: bool, aktiv: bool) -> OverlayEintrag {
        OverlayEintrag {
            id: id.to_owned(),
            label: id.to_owned(),
            meta: if bereit { "ok" } else { "missing key" }.to_owned(),
            gruppe: gruppe.to_owned(),
            aktiv,
            bereit,
        }
    }

    #[test]
    fn filter_navigation_und_tab_toggle_funktionieren() {
        let mut o = AuswahlOverlay::neu(
            "Select model",
            vec![
                eintrag("gpt-5", "openai", false, false),
                eintrag("claude-sonnet", "claude", true, false),
                eintrag("ollama:qwen3:8b", "local", true, true),
            ],
        );
        // Unready entries are hidden by default when ready ones exist.
        assert_eq!(o.gefiltert(), vec![1, 2]);
        assert_eq!(o.gewaehlt().unwrap().id, "ollama:qwen3:8b");
        assert_eq!(o.versteckte_anzahl(), 1);

        o.bewegen(1);
        assert_eq!(o.gewaehlt().unwrap().id, "claude-sonnet");
        o.toggle_alle();
        assert_eq!(o.gefiltert().len(), 3);
        assert_eq!(o.versteckte_anzahl(), 0);

        for c in "qwen".chars() {
            o.tippen(c);
        }
        assert_eq!(o.gefiltert(), vec![2]);
        o.loeschen();
        assert_eq!(o.gefiltert(), vec![2]);
        assert!(o.render(50, 10, false, 173).len() >= 5);

        o.filter.clear();
        o.bewegen_ende();
        assert_eq!(o.gewaehlt().unwrap().id, "ollama:qwen3:8b");
        o.bewegen_anfang();
        assert_eq!(o.gewaehlt().unwrap().id, "gpt-5");
    }

    #[test]
    fn schmales_terminal_gibt_sauberes_ergebnis_ohne_steuerzeichen() {
        let o = AuswahlOverlay::neu("Title\x1b[2J", vec![eintrag("a\nb", "g", true, false)]);
        let aus = o.render(30, 8, false, 173).join("\n");
        assert!(!aus.contains("\x1b[2J"));
        assert!(o.render(10, 4, false, 173).is_empty());
    }
}
