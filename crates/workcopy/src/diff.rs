//! Zeilendiff (Myers) mit drei Zeilen Kontext und einer Anwendefunktion
//! fuer den Eigenschaftstest.

use serde::{Serialize, Serializer};

use crate::aenderungen::Art;

/// Hoechstgroesse je Diff-Seite in Bytes.
pub const DIFF_MAX_BYTES: usize = 4 * 1024 * 1024;
const DIFF_MAX_ZEILEN: usize = 262_144;

/// Zeilenart innerhalb eines Hunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZeilenArt {
    /// Unveraenderte Kontextzeile.
    Kontext,
    /// In der alten Fassung vorhanden, in der neuen entfernt.
    Entfernt,
    /// In der neuen Fassung hinzugekommen.
    Hinzugefuegt,
}

impl Serialize for ZeilenArt {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Self::Kontext => " ",
            Self::Entfernt => "-",
            Self::Hinzugefuegt => "+",
        })
    }
}

/// Eine einzelne Diff-Zeile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffZeile {
    /// Zeilenart (` `, `-` oder `+`).
    #[serde(rename = "kind")]
    pub art: ZeilenArt,
    /// Zeilentext ohne Zeilenumbruch.
    pub text: String,
}

/// Ein Diff-Hunk mit drei Zeilen Kontext.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hunk {
    /// 0-basierter Index des Hunks innerhalb des Datei-Diffs.
    pub index: usize,
    /// Erste Zeile der alten Fassung (1-basiert).
    #[serde(rename = "old_start")]
    pub alt_start: usize,
    /// Erste Zeile der neuen Fassung (1-basiert).
    #[serde(rename = "new_start")]
    pub neu_start: usize,
    /// Zeilen des Hunks in Anzeige-Reihenfolge.
    #[serde(rename = "lines")]
    pub zeilen: Vec<DiffZeile>,
}

/// Ergebnis der reinen `diff`-Funktion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffErgebnis {
    /// Textdiff mit Hunks.
    Hunks(Vec<Hunk>),
    /// Mindestens eine Seite ist kein gueltiges UTF-8.
    Binaer,
    /// Mindestens eine Seite ueberschreitet das Byte- oder Zeilenlimit.
    ZuGross,
}

/// Zeilendiff fuer eine Datei inklusive Art.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DateiDiff {
    /// Relativer Pfad des Eintrags.
    #[serde(rename = "path")]
    pub pfad: String,
    /// Art des Eintrags (neu, geaendert, geloescht).
    #[serde(rename = "kind")]
    pub art: Art,
    /// Geaenderte rwx-Rechte.
    #[serde(rename = "permissions")]
    pub rechte: Option<crate::aenderungen::Rechte>,
    /// Eine Seite ist kein gueltiges UTF-8.
    #[serde(rename = "binary")]
    pub binaer: bool,
    /// Eine Seite ueberschreitet das Byte- oder Zeilenlimit.
    #[serde(rename = "too_large")]
    pub zu_gross: bool,
    /// Hunks, leer bei `binaer` oder `zu_gross`.
    pub hunks: Vec<Hunk>,
}

/// Zerlegt einen Text in Zeilen. Eine leere Seite hat null Zeilen, und ein
/// abschliessender Zeilenumbruch erzeugt keine leere letzte Zeile. Zweiter
/// Rueckgabewert: true, wenn der Text mit `\n` endet.
fn zeilen(text: &str) -> (Vec<&str>, bool) {
    let endet_mit_umbruch = text.ends_with('\n');
    let ohne_umbruch = text.strip_suffix('\n').unwrap_or(text);
    let zeilen = if text.is_empty() {
        Vec::new()
    } else {
        ohne_umbruch.split('\n').collect()
    };
    (zeilen, endet_mit_umbruch)
}

/// Berechnet das Zeilendiff zwischen zwei Texten und liefert Hunks.
pub fn diff(alt: &[u8], neu: &[u8]) -> DiffErgebnis {
    if alt.len() > DIFF_MAX_BYTES || neu.len() > DIFF_MAX_BYTES {
        return DiffErgebnis::ZuGross;
    }
    let (Ok(alt_text), Ok(neu_text)) = (std::str::from_utf8(alt), std::str::from_utf8(neu)) else {
        return DiffErgebnis::Binaer;
    };
    // Vor der Allokation der Zeilenvektoren auch sehr kurze Zeilen begrenzen.
    if [alt_text, neu_text]
        .iter()
        .any(|text| text.len() > DIFF_MAX_ZEILEN && text.lines().nth(DIFF_MAX_ZEILEN).is_some())
    {
        return DiffErgebnis::ZuGross;
    }
    DiffErgebnis::Hunks(berechne_hunks(alt_text, neu_text))
}

/// Wendet Hunks auf die alte Fassung an und liefert die neue Fassung.
///
/// Die Hunks muessen in der Reihenfolge der alten Fassung sortiert und
/// ueberlappungsfrei sein; angewendet wird rueckwaerts, damit Indizes stabil
/// bleiben. `neu_endet_mit_umbruch` muss angeben, ob die neue Fassung mit
/// `\n` endet; der Diff selbst unterscheidet diese Information nicht, weil
/// Zeilen ohne abschliessenden Zeilenumbruch als eigene, leere Zeile sichtbar
/// waeren.
pub fn anwenden(alt: &str, hunks: &[Hunk], neu_endet_mit_umbruch: bool) -> String {
    let (alt_zeilen, _) = zeilen(alt);
    let mut zeilen: Vec<String> = alt_zeilen.iter().map(|zeile| (*zeile).to_owned()).collect();
    for hunk in hunks.iter().rev() {
        let alt_laenge = hunk
            .zeilen
            .iter()
            .filter(|zeile| zeile.art != ZeilenArt::Hinzugefuegt)
            .count();
        let start = hunk.alt_start.saturating_sub(1);
        let ende = (start + alt_laenge).min(zeilen.len());
        let neu: Vec<String> = hunk
            .zeilen
            .iter()
            .filter(|zeile| zeile.art != ZeilenArt::Entfernt)
            .map(|zeile| zeile.text.clone())
            .collect();
        zeilen.splice(start..ende, neu);
    }
    let mut text = zeilen.join("\n");
    if neu_endet_mit_umbruch {
        text.push('\n');
    }
    text
}

/// Wendet Hunks streng geprueft auf die alte Fassung an.
///
/// Prueft Reihenfolge, Ueberlappungsfreiheit und exakte Uebereinstimmung jeder
/// Kontext- und geloeschten Zeile gegen `alt`. Bei jeder Abweichung wird ein
/// klarer Konflikttext geliefert und nichts veraendert.
///
/// # Errors
///
/// Liefert eine Fehlermeldung, wenn ein Hunk eine ungueltige Startzeile, eine
/// Ueberlappung, eine fehlende Reihenfolge oder eine abweichende Kontext- bzw.
/// geloeschte Zeile gegenueber `alt` aufweist.
pub fn anwenden_geprueft(
    alt: &str,
    hunks: &[Hunk],
    neu_endet_mit_umbruch: bool,
) -> Result<String, String> {
    let (alt_zeilen, _) = zeilen(alt);
    let mut bereiche: Vec<(usize, usize)> = Vec::with_capacity(hunks.len());
    let mut letztes: Option<(usize, bool)> = None;

    for hunk in hunks {
        if hunk.alt_start == 0 {
            return Err(format!("Hunk {} hat ungültige Startzeile 0", hunk.index));
        }
        let erwartet: Vec<&str> = hunk
            .zeilen
            .iter()
            .filter(|zeile| zeile.art != ZeilenArt::Hinzugefuegt)
            .map(|zeile| zeile.text.as_str())
            .collect();
        let start = hunk.alt_start - 1;
        let Some(ende) = start.checked_add(erwartet.len()) else {
            return Err(format!("Hunk {} überschreitet Zeilengrenze", hunk.index));
        };
        if let Some((vorher_ende, war_leer)) = letztes
            && (start < vorher_ende || (start == vorher_ende && war_leer && erwartet.is_empty()))
        {
            return Err(format!(
                "Hunk {} überlappt oder ist nicht aufsteigend sortiert",
                hunk.index
            ));
        }
        if ende > alt_zeilen.len() {
            return Err(format!(
                "Hunk {} passt nicht zur Datei (Zeilen {}..{} außerhalb von {} Zeilen)",
                hunk.index,
                hunk.alt_start,
                ende,
                alt_zeilen.len()
            ));
        }
        if alt_zeilen[start..ende] != erwartet[..] {
            return Err(format!(
                "Kontext von Hunk {} weicht vom aktuellen Dateiinhalt ab",
                hunk.index
            ));
        }
        letztes = Some((ende, erwartet.is_empty()));
        bereiche.push((start, ende));
    }

    let mut ergebnis: Vec<String> = alt_zeilen.iter().map(|zeile| (*zeile).to_owned()).collect();
    for (hunk, (start, ende)) in hunks.iter().zip(bereiche).rev() {
        let neu: Vec<String> = hunk
            .zeilen
            .iter()
            .filter(|zeile| zeile.art != ZeilenArt::Entfernt)
            .map(|zeile| zeile.text.clone())
            .collect();
        ergebnis.splice(start..ende, neu);
    }
    let mut text = ergebnis.join("\n");
    if neu_endet_mit_umbruch && !ergebnis.is_empty() {
        text.push('\n');
    }
    Ok(text)
}

/// Bestimmt, ob das Ergebnis einer Teil-Hunk-Anwendung mit `\n` endet.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn ergebnis_endet_mit_umbruch(
    alt: &str,
    neu: &str,
    alle_hunks: &[Hunk],
    ausgewaehlt: &[usize],
) -> bool {
    let alt_umbruch = alt.ends_with('\n');
    let neu_umbruch = neu.ends_with('\n');
    if alt_umbruch == neu_umbruch {
        return alt_umbruch;
    }
    if ausgewaehlt.len() == alle_hunks.len() {
        return neu_umbruch;
    }
    let Some(letzter_index) = alle_hunks.len().checked_sub(1) else {
        return alt_umbruch;
    };
    if !ausgewaehlt.contains(&letzter_index) {
        return alt_umbruch;
    }
    let (alt_zeilen, _) = zeilen(alt);
    let letzter = &alle_hunks[letzter_index];
    let alt_laenge = letzter
        .zeilen
        .iter()
        .filter(|zeile| zeile.art != ZeilenArt::Hinzugefuegt)
        .count();
    let beruehrt_ende = letzter.alt_start.saturating_sub(1) + alt_laenge >= alt_zeilen.len();
    if beruehrt_ende {
        neu_umbruch
    } else {
        alt_umbruch
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Gleich,
    Entfernt,
    Hinzugefuegt,
}

/// Obergrenze fuer die Editierdistanz des Myers-Algorithmus; darueber wird
/// auf eine vollstaendige Ersetzung zurueckgefallen, um Speicher zu begrenzen.
/// Je Schritt `d` wird nur der Ausschnitt `2d+1` der Diagonalen gesichert, der
/// Gesamtspeicher liegt damit bei hoechstens etwa 8 MiB.
const MAX_EDIT_DISTANZ: isize = 1000;

fn myers(a: &[&str], b: &[&str]) -> Vec<Op> {
    // Gemeinsamen Anfang und gemeinsames Ende vorab abtrennen.
    let mut vorn = 0;
    while vorn < a.len() && vorn < b.len() && a[vorn] == b[vorn] {
        vorn += 1;
    }
    let mut hinten = 0;
    while hinten < a.len() - vorn
        && hinten < b.len() - vorn
        && a[a.len() - 1 - hinten] == b[b.len() - 1 - hinten]
    {
        hinten += 1;
    }
    let mut ops = vec![Op::Gleich; vorn];
    ops.extend(myers_kern(
        &a[vorn..a.len() - hinten],
        &b[vorn..b.len() - hinten],
    ));
    ops.extend(std::iter::repeat_n(Op::Gleich, hinten));
    ops
}

fn myers_kern(a: &[&str], b: &[&str]) -> Vec<Op> {
    if a.is_empty() {
        return vec![Op::Hinzugefuegt; b.len()];
    }
    if b.is_empty() {
        return vec![Op::Entfernt; a.len()];
    }
    let n = a.len() as isize;
    let m = b.len() as isize;
    let grenze = (n + m).min(MAX_EDIT_DISTANZ);
    let versatz = grenze + 1;
    let mut v = vec![0_isize; (2 * grenze + 3) as usize];
    // Je Schritt d der Ausschnitt v[-d..=d] vor dem Schritt.
    let mut spur: Vec<Vec<isize>> = Vec::new();
    let mut ende_d: Option<isize> = None;

    'suche: for d in 0..=grenze {
        let von = (versatz - d) as usize;
        let bis = (versatz + d) as usize;
        spur.push(v[von..=bis].to_vec());
        let mut k = -d;
        while k <= d {
            let index = (k + versatz) as usize;
            let mut x = if k == -d || (k != d && v[index - 1] < v[index + 1]) {
                v[index + 1]
            } else {
                v[index - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[index] = x;
            if x >= n && y >= m {
                ende_d = Some(d);
                break 'suche;
            }
            k += 2;
        }
    }
    let Some(ende_d) = ende_d else {
        return fallback_ops(a, b);
    };

    let mut ops = Vec::new();
    let mut x = n;
    let mut y = m;
    for d in (0..=ende_d).rev() {
        if d == 0 {
            while x > 0 && y > 0 {
                ops.push(Op::Gleich);
                x -= 1;
                y -= 1;
            }
            break;
        }
        let v_d = &spur[d as usize];
        let lies = |k: isize| v_d[(k + d) as usize];
        let k = x - y;
        let vor_k = if k == -d || (k != d && lies(k - 1) < lies(k + 1)) {
            k + 1
        } else {
            k - 1
        };
        let vor_x = lies(vor_k);
        let vor_y = vor_x - vor_k;
        while x > vor_x && y > vor_y {
            ops.push(Op::Gleich);
            x -= 1;
            y -= 1;
        }
        if x == vor_x {
            ops.push(Op::Hinzugefuegt);
            y -= 1;
        } else {
            ops.push(Op::Entfernt);
            x -= 1;
        }
    }
    ops.reverse();
    ops
}

fn fallback_ops(a: &[&str], b: &[&str]) -> Vec<Op> {
    let mut ops = Vec::new();
    ops.extend(std::iter::repeat_n(Op::Entfernt, a.len()));
    ops.extend(std::iter::repeat_n(Op::Hinzugefuegt, b.len()));
    ops
}

fn berechne_hunks(alt: &str, neu: &str) -> Vec<Hunk> {
    const KONTEXT: usize = 3;
    let (a, _) = zeilen(alt);
    let (b, _) = zeilen(neu);
    let ops = myers(&a, &b);

    let mut bereiche: Vec<(usize, usize)> = Vec::new();
    for (index, op) in ops.iter().enumerate() {
        if matches!(op, Op::Gleich) {
            continue;
        }
        let start = index.saturating_sub(KONTEXT);
        let ende = (index + KONTEXT).min(ops.len().saturating_sub(1));
        if let Some(letzter) = bereiche.last_mut()
            && start <= letzter.1 + 1
        {
            letzter.1 = letzter.1.max(ende);
            continue;
        }
        bereiche.push((start, ende));
    }

    let mut hunks = Vec::with_capacity(bereiche.len());
    let mut alt_zeile = 1_usize;
    let mut neu_zeile = 1_usize;
    let mut bereich_index = 0_usize;
    let mut aktuell: Option<Hunk> = None;
    for (index, op) in ops.iter().enumerate() {
        if bereich_index < bereiche.len() && index == bereiche[bereich_index].0 {
            aktuell = Some(Hunk {
                index: bereich_index,
                alt_start: alt_zeile,
                neu_start: neu_zeile,
                zeilen: Vec::new(),
            });
        }
        match op {
            Op::Gleich => {
                if let Some(hunk) = aktuell.as_mut() {
                    hunk.zeilen.push(DiffZeile {
                        art: ZeilenArt::Kontext,
                        text: a[alt_zeile - 1].to_owned(),
                    });
                }
                alt_zeile += 1;
                neu_zeile += 1;
            }
            Op::Entfernt => {
                if let Some(hunk) = aktuell.as_mut() {
                    hunk.zeilen.push(DiffZeile {
                        art: ZeilenArt::Entfernt,
                        text: a[alt_zeile - 1].to_owned(),
                    });
                }
                alt_zeile += 1;
            }
            Op::Hinzugefuegt => {
                if let Some(hunk) = aktuell.as_mut() {
                    hunk.zeilen.push(DiffZeile {
                        art: ZeilenArt::Hinzugefuegt,
                        text: b[neu_zeile - 1].to_owned(),
                    });
                }
                neu_zeile += 1;
            }
        }
        if bereich_index < bereiche.len() && index == bereiche[bereich_index].1 {
            if let Some(hunk) = aktuell.take() {
                hunks.push(hunk);
            }
            bereich_index += 1;
        }
    }
    hunks
}

#[cfg(test)]
mod tests {
    use super::{DiffErgebnis, anwenden, diff};

    #[test]
    fn anwenden_ergibt_neue_fassung() {
        let faelle: &[(&str, &str)] = &[
            ("a\nb\nc\n", "a\nx\nc\n"),
            ("", ""),
            ("", "neu"),
            ("", "neu\n"),
            ("", "\n"),
            ("alt", ""),
            ("alt\n", ""),
            ("gleich", "gleich"),
            ("gleich\n", "gleich\n"),
            ("a\nb\n", "a\nb\nc\nd\n"),
            ("a\nb", "a\nc"),
            ("x\ny\nz\n", "z\ny\nx\n"),
            ("x", "x\n"),
            ("x\n", "x"),
            ("\n", ""),
        ];
        for (alt, neu) in faelle {
            match diff(alt.as_bytes(), neu.as_bytes()) {
                DiffErgebnis::Hunks(hunks) => {
                    assert_eq!(
                        anwenden(alt, &hunks, neu.ends_with('\n')),
                        *neu,
                        "alt={alt:?} neu={neu:?}"
                    );
                }
                DiffErgebnis::Binaer | DiffErgebnis::ZuGross => {
                    panic!("unerwartetes Diff-Ergebnis fuer {alt:?} -> {neu:?}");
                }
            }
        }
    }

    #[test]
    fn binaer_und_zu_gross() {
        assert_eq!(diff(&[0xff, 0xfe], b"ok"), DiffErgebnis::Binaer);
        let gross = vec![b'a'; super::DIFF_MAX_BYTES + 1];
        assert_eq!(diff(&gross, b"ok"), DiffErgebnis::ZuGross);
    }

    #[test]
    fn grosse_quelltexte_zeigen_lokale_aenderungen() {
        let anfang = "unveraenderte Quelltextzeile\n".repeat(30_000);
        let alt = format!("{anfang}vorher\n");
        let neu = format!("{anfang}nachher\n");
        let DiffErgebnis::Hunks(hunks) = diff(alt.as_bytes(), neu.as_bytes()) else {
            panic!("Zeilendiff erwartet");
        };
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].zeilen.len(), 5);
        assert_eq!(anwenden(&alt, &hunks, true), neu);
        assert_eq!(
            diff(&vec![b'\n'; super::DIFF_MAX_ZEILEN + 1], b""),
            DiffErgebnis::ZuGross
        );
    }

    #[test]
    fn eigenschaft_mit_zufall() {
        let mut zufall = Zufall::neu(0x5eed_5eed);
        for _ in 0..200 {
            let alt = zufalls_text(&mut zufall);
            let neu = zufalls_text(&mut zufall);
            match diff(alt.as_bytes(), neu.as_bytes()) {
                DiffErgebnis::Hunks(hunks) => {
                    assert_eq!(
                        anwenden(&alt, &hunks, neu.ends_with('\n')),
                        neu,
                        "alt={alt:?} neu={neu:?}"
                    );
                }
                DiffErgebnis::Binaer | DiffErgebnis::ZuGross => {
                    panic!("unerwartetes Diff-Ergebnis");
                }
            }
        }
    }

    #[test]
    fn eigenschaft_mit_grossem_abstand() {
        let alt = "a\n".repeat(60);
        let neu = "b\n".repeat(60);
        match diff(alt.as_bytes(), neu.as_bytes()) {
            DiffErgebnis::Hunks(hunks) => {
                assert_eq!(anwenden(&alt, &hunks, neu.ends_with('\n')), neu)
            }
            _ => panic!("unerwartetes Diff-Ergebnis"),
        }
    }

    #[test]
    fn eigenschaft_faellt_auf_komplette_ersetzung_zurueck() {
        let alt = "a\n".repeat(2500);
        let neu = "b\n".repeat(2500);
        match diff(alt.as_bytes(), neu.as_bytes()) {
            DiffErgebnis::Hunks(hunks) => {
                assert_eq!(anwenden(&alt, &hunks, neu.ends_with('\n')), neu)
            }
            _ => panic!("unerwartetes Diff-Ergebnis"),
        }
    }

    #[test]
    fn leere_seite_hat_keine_leere_diff_zeile() {
        use super::ZeilenArt;

        let neu = match diff(b"", b"neu") {
            DiffErgebnis::Hunks(hunks) => hunks,
            _ => panic!("unerwartetes Diff-Ergebnis"),
        };
        assert_eq!(neu.len(), 1);
        assert_eq!(neu[0].zeilen.len(), 1);
        assert_eq!(neu[0].zeilen[0].art, ZeilenArt::Hinzugefuegt);
        assert_eq!(neu[0].zeilen[0].text, "neu");

        let geloescht = match diff(b"alt", b"") {
            DiffErgebnis::Hunks(hunks) => hunks,
            _ => panic!("unerwartetes Diff-Ergebnis"),
        };
        assert_eq!(geloescht.len(), 1);
        assert_eq!(geloescht[0].zeilen.len(), 1);
        assert_eq!(geloescht[0].zeilen[0].art, ZeilenArt::Entfernt);
        assert_eq!(geloescht[0].zeilen[0].text, "alt");
    }

    #[test]
    fn neue_datei_mit_zeilenumbruch_hat_keine_leere_zusatzzeile() {
        use super::ZeilenArt;

        let hunks = match diff(b"", b"neu\n") {
            DiffErgebnis::Hunks(hunks) => hunks,
            _ => panic!("unerwartetes Diff-Ergebnis"),
        };
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].zeilen.len(), 1);
        assert_eq!(hunks[0].zeilen[0].art, ZeilenArt::Hinzugefuegt);
        assert_eq!(hunks[0].zeilen[0].text, "neu");
    }

    struct Zufall(u64);

    impl Zufall {
        fn neu(saat: u64) -> Self {
            Self(saat)
        }

        fn naechste(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }

        fn unter(&mut self, obergrenze: usize) -> usize {
            if obergrenze == 0 {
                0
            } else {
                (self.naechste() % obergrenze as u64) as usize
            }
        }
    }

    fn zufalls_text(zufall: &mut Zufall) -> String {
        let anzahl = zufall.unter(24);
        let mut zeilen = Vec::new();
        for _ in 0..anzahl {
            let laenge = zufall.unter(10);
            let mut zeile = String::new();
            for _ in 0..laenge {
                let buchstabe = b'a' + zufall.unter(4) as u8;
                zeile.push(buchstabe as char);
            }
            zeilen.push(zeile);
        }
        let mut text = zeilen.join("\n");
        if !text.is_empty() && zufall.unter(2) == 0 {
            text.push('\n');
        }
        text
    }
}
