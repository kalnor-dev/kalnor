//! Kopfdaten (Frontmatter) und Widerspruch-Bloecke einer Notiz, zeilentreu bearbeitet.
//!
//! Die Regeln spiegeln `_meta/frontmatter-schema.md` und `ai/scripts/fmlib.py` (Pflichtfelder,
//! Typen, Status, Datumsformat). Warum in Rust statt `fmlib` per Python: `fmlib.parse` ist ein
//! verlustbehafteter Flach-Parser (Werte ohne Anfuehrung, Listen und Verschachtelung fallen
//! Taugt zum Pruefen, nicht zum Schreiben; hier bleiben alle unbekannten Zeilen
//! byteidentisch erhalten. Der native INDEX-Generator liegt in `crate::wissen`.

pub(super) const PFLICHT: [&str; 5] = ["title", "type", "status", "created", "updated"];
pub(super) const TYPEN: [&str; 6] = [
    "kontext",
    "projekt",
    "bereich",
    "wissen",
    "entscheidung",
    "inbox",
];
pub(super) const STATUS: [&str; 3] = ["draft", "active", "deprecated"];

/// Eine Notizdatei in Kopfzeilen und Text. `zusammen` setzt sie byteidentisch wieder zusammen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Zerlegt {
    pub bom: bool,
    /// Zeilenende der Datei (`\n` oder `\r\n`), fuer eingefuegte Zeilen und Text.
    pub eol: &'static str,
    /// Zeilen zwischen den beiden `---`, ohne Zeilenende; `None` ohne gueltigen Kopf.
    pub kopf: Option<Vec<String>>,
    /// Schlusszeile des Kopfes samt Zeilenende (`---\n`).
    pub ende: String,
    pub text: String,
}

pub(super) fn zerlegen(gesamt: &str) -> Zerlegt {
    let (bom, rest) = match gesamt.strip_prefix('\u{feff}') {
        Some(r) => (true, r),
        None => (false, gesamt),
    };
    let eol = if rest.starts_with("---\r\n")
        || rest
            .split_once('\n')
            .is_some_and(|(z, _)| z.ends_with('\r'))
    {
        "\r\n"
    } else {
        "\n"
    };
    let ohne = Zerlegt {
        bom,
        eol,
        kopf: None,
        ende: String::new(),
        text: rest.to_owned(),
    };
    let Some(innen) = rest
        .strip_prefix("---\n")
        .or_else(|| rest.strip_prefix("---\r\n"))
    else {
        return ohne;
    };
    let mut zeilen: Vec<String> = Vec::new();
    let mut pos = 0;
    for zeile in innen.split_inclusive('\n') {
        if zeile.trim_end() == "---" {
            return Zerlegt {
                bom,
                eol,
                kopf: Some(zeilen),
                ende: zeile.to_owned(),
                text: innen[pos + zeile.len()..].to_owned(),
            };
        }
        zeilen.push(zeile.trim_end_matches(['\n', '\r']).to_owned());
        pos += zeile.len();
    }
    ohne
}

pub(super) fn zusammen(z: &Zerlegt) -> String {
    let mut aus = String::new();
    if z.bom {
        aus.push('\u{feff}');
    }
    if let Some(kopf) = &z.kopf {
        aus.push_str("---");
        aus.push_str(z.eol);
        for zeile in kopf {
            aus.push_str(zeile);
            aus.push_str(z.eol);
        }
        aus.push_str(&z.ende);
    }
    aus.push_str(&z.text);
    aus
}

fn ist_schluesselzeile(zeile: &str, schluessel: &str) -> bool {
    !zeile.starts_with([' ', '\t', '#', '-'])
        && zeile
            .split_once(':')
            .is_some_and(|(k, _)| k.trim() == schluessel)
}

fn ist_folgezeile(zeile: &str) -> bool {
    zeile.starts_with([' ', '\t']) || zeile.starts_with("- ")
}

/// Wert eines Top-Level-Schluessels ohne Anfuehrung (wie `fmlib.parse`).
pub(super) fn wert(kopf: &[String], schluessel: &str) -> Option<String> {
    kopf.iter()
        .find(|z| ist_schluesselzeile(z, schluessel))
        .and_then(|z| z.split_once(':'))
        .map(|(_, w)| w.trim().trim_matches('"').trim_matches('\'').to_owned())
}

/// Setzt einen Skalarwert: ersetzt die Zeile samt Folgezeilen oder haengt sie an.
pub(super) fn setze(kopf: &mut Vec<String>, schluessel: &str, wert: &str) {
    let neu = format!("{schluessel}: {wert}");
    if let Some(i) = kopf.iter().position(|z| ist_schluesselzeile(z, schluessel)) {
        let mut bis = i + 1;
        while bis < kopf.len() && ist_folgezeile(&kopf[bis]) {
            bis += 1;
        }
        kopf.splice(i..bis, [neu]);
    } else {
        kopf.push(neu);
    }
}

pub(super) fn entferne(kopf: &mut Vec<String>, schluessel: &str) {
    if let Some(i) = kopf.iter().position(|z| ist_schluesselzeile(z, schluessel)) {
        let mut bis = i + 1;
        while bis < kopf.len() && ist_folgezeile(&kopf[bis]) {
            bis += 1;
        }
        kopf.drain(i..bis);
    }
}

/// Zeichenfolge als YAML-Skalar in Anfuehrungszeichen (Doppelte werden zu einfachen).
pub(super) fn zitiert(text: &str) -> String {
    let sauber: String = text
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == '"' { '\'' } else { c })
        .collect();
    format!("\"{}\"", sauber.trim())
}

pub(super) fn iso_datum_gueltig(text: &str) -> bool {
    let teile: Vec<&str> = text.split('-').collect();
    if teile.len() != 3 || teile[0].len() != 4 || teile[1].len() != 2 || teile[2].len() != 2 {
        return false;
    }
    let (Ok(j), Ok(m), Ok(t)) = (
        teile[0].parse::<i32>(),
        teile[1].parse::<u8>(),
        teile[2].parse::<u8>(),
    ) else {
        return false;
    };
    time::Month::try_from(m)
        .ok()
        .and_then(|monat| time::Date::from_calendar_date(j, monat, t).ok())
        .is_some()
}

/// Verstoesse gegen das Schema (Wortlaut wie `fmlib.validate`).
pub(super) fn validieren(kopf: Option<&[String]>) -> Vec<String> {
    let Some(kopf) = kopf else {
        return vec!["missing frontmatter".into()];
    };
    let mut fehler = Vec::new();
    for feld in PFLICHT {
        if wert(kopf, feld).is_none_or(|w| w.is_empty()) {
            fehler.push(format!("required field missing: {feld}"));
        }
    }
    if let Some(t) = wert(kopf, "type").filter(|t| !t.is_empty())
        && !TYPEN.contains(&t.as_str())
    {
        fehler.push(format!("invalid type: {t}"));
    }
    if let Some(s) = wert(kopf, "status").filter(|s| !s.is_empty())
        && !STATUS.contains(&s.as_str())
    {
        fehler.push(format!("invalid status: {s}"));
    }
    for feld in ["created", "updated", "stale_after"] {
        if let Some(d) = wert(kopf, feld).filter(|d| !d.is_empty())
            && !iso_datum_gueltig(&d)
        {
            fehler.push(format!("{feld} is not a valid date: {d}"));
        }
    }
    fehler
}

// ---------- Widerspruch-Bloecke ----------

/// Eine Aussage eines Widerspruchs: Text samt Beleg (Quelle in Klammern am Ende).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Aussage {
    pub text: String,
    pub quelle: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Widerspruch {
    /// Zeilenbereich im Text (von, bis ausschliesslich), nullbasiert.
    pub von: usize,
    pub bis: usize,
    pub datum: String,
    pub a: Option<Aussage>,
    pub b: Option<Aussage>,
    /// Alle Zeilen des Blocks ohne `> `, fuer „Neu formulieren“.
    pub zeilen: Vec<String>,
}

fn block_inhalt(zeile: &str) -> Option<&str> {
    let t = zeile.trim_start();
    t.strip_prefix('>')
        .map(|r| r.strip_prefix(' ').unwrap_or(r))
}

fn ist_konflikt_beginn(zeile: &str) -> Option<&str> {
    let inhalt = block_inhalt(zeile)?.trim_start();
    let rest = inhalt.strip_prefix("KONFLIKT")?;
    (rest.is_empty() || rest.starts_with([':', ' ', '('])).then_some(rest)
}

/// `A sagt X`, `A: X`, `A) X`; liefert Seite und Rest.
fn aussage_beginn(zeile: &str) -> Option<(char, &str)> {
    let t = zeile.trim_start();
    let mut zeichen = t.chars();
    let seite = zeichen.next()?;
    if seite != 'A' && seite != 'B' {
        return None;
    }
    let rest = zeichen.as_str();
    let rest = rest
        .strip_prefix(" sagt")
        .or_else(|| rest.strip_prefix(" meint"))
        .or_else(|| rest.strip_prefix(':'))
        .or_else(|| rest.strip_prefix(')'))?;
    Some((seite, rest.trim_start_matches([':', ' ']).trim()))
}

fn quelle_trennen(text: &str) -> (String, String) {
    // „… (Quelle: X)“ am Ende: Quelle abtrennen, Aussage behaelt sie im Text.
    if let Some(i) = text.rfind("(Quelle:") {
        let rest = &text[i + "(Quelle:".len()..];
        if let Some(j) = rest.rfind(')') {
            return (text.to_owned(), rest[..j].trim().to_owned());
        }
    }
    (text.to_owned(), String::new())
}

pub(super) fn widersprueche(text: &str) -> Vec<Widerspruch> {
    let zeilen: Vec<&str> = text.split('\n').collect();
    let mut aus = Vec::new();
    let mut i = 0;
    while i < zeilen.len() {
        let Some(kopfrest) = ist_konflikt_beginn(zeilen[i].trim_end_matches('\r')) else {
            i += 1;
            continue;
        };
        let von = i;
        let mut bis = i + 1;
        while bis < zeilen.len() && block_inhalt(zeilen[bis].trim_end_matches('\r')).is_some() {
            bis += 1;
        }
        let datum = kopfrest
            .trim_start()
            .strip_prefix('(')
            .and_then(|r| r.split_once(')'))
            .map(|(d, _)| d.trim().to_owned())
            .filter(|d| iso_datum_gueltig(d))
            .unwrap_or_default();
        let inhalt: Vec<String> = zeilen[von..bis]
            .iter()
            .map(|z| {
                block_inhalt(z.trim_end_matches('\r'))
                    .unwrap_or("")
                    .to_owned()
            })
            .collect();
        let mut a: Option<String> = None;
        let mut b: Option<String> = None;
        let mut aktuell: Option<char> = None;
        for zeile in inhalt.iter().skip(1) {
            if let Some((seite, rest)) = aussage_beginn(zeile) {
                aktuell = Some(seite);
                let ziel = if seite == 'A' { &mut a } else { &mut b };
                *ziel = Some(rest.to_owned());
            } else if zeile.trim().is_empty() || zeile.trim_start().starts_with("Entscheidung") {
                aktuell = None;
            } else if let Some(seite) = aktuell {
                let ziel = if seite == 'A' { &mut a } else { &mut b };
                if let Some(t) = ziel {
                    t.push(' ');
                    t.push_str(zeile.trim());
                }
            }
        }
        let bauen = |t: Option<String>| {
            t.filter(|t| !t.is_empty()).map(|t| {
                let (text, quelle) = quelle_trennen(&t);
                Aussage { text, quelle }
            })
        };
        aus.push(Widerspruch {
            von,
            bis,
            datum,
            a: bauen(a),
            b: bauen(b),
            zeilen: inhalt,
        });
        i = bis;
    }
    aus
}

/// Ersetzt die Zeilen `von..bis` durch `neu` (leer: Block entfaellt samt einer Leerzeile davor
/// oder danach, damit keine doppelte Leerzeile bleibt).
pub(super) fn zeilen_ersetzen(text: &str, von: usize, bis: usize, neu: &str) -> String {
    let mut zeilen: Vec<&str> = text.split('\n').collect();
    if bis > zeilen.len() || von >= bis {
        return text.to_owned();
    }
    let ersatz: Vec<&str> = if neu.is_empty() {
        Vec::new()
    } else {
        neu.split('\n').collect()
    };
    zeilen.splice(von..bis, ersatz);
    zeilen.join("\n")
}

/// Aussage fuer den Text: ohne fuehrendes `A sagt`, erster Buchstabe gross.
pub(super) fn aussage_text(a: &Aussage) -> String {
    let mut zeichen = a.text.trim().chars();
    match zeichen.next() {
        Some(c) => c.to_uppercase().chain(zeichen).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTIZ: &str = "---\ntitle: \"T: x\"\ntype: wissen\nstatus: draft\ncreated: 2026-11-01\nupdated: 2026-11-02\nverified: false\ntags:\n  - a\n  - b\nsources: [\"x\"]\nfremd: [1, 2]\n---\n# Text\n";

    #[test]
    fn zerlegen_und_zusammen_sind_byteidentisch() {
        for t in [
            NOTIZ,
            "ohne Kopf\n",
            "\u{feff}---\ntitle: a\n---\nx",
            "---\r\ntitle: a\r\n---\r\nx\r\n",
            "---\ntitle: offen\n",
        ] {
            assert_eq!(zusammen(&zerlegen(t)), t);
        }
        let z = zerlegen(NOTIZ);
        assert_eq!(z.text, "# Text\n");
        assert_eq!(z.kopf.as_ref().unwrap().len(), 11);
        assert!(zerlegen("---\r\ntitle: a\r\n---\r\nx").eol == "\r\n");
    }

    #[test]
    fn setzen_erhaelt_unbekannte_felder_und_ersetzt_listen() {
        let mut k = zerlegen(NOTIZ).kopf.unwrap();
        setze(&mut k, "verified", "true");
        setze(&mut k, "status", "active");
        setze(&mut k, "tags", "[neu]");
        setze(&mut k, "projekt", "homelab");
        assert_eq!(wert(&k, "verified").as_deref(), Some("true"));
        assert_eq!(wert(&k, "tags").as_deref(), Some("[neu]"));
        assert_eq!(wert(&k, "fremd").as_deref(), Some("[1, 2]"));
        assert!(
            !k.iter().any(|z| z.contains("- a")),
            "Folgezeilen der Liste entfallen mit"
        );
        assert_eq!(k.last().unwrap(), "projekt: homelab");
        entferne(&mut k, "projekt");
        assert!(wert(&k, "projekt").is_none());
    }

    #[test]
    fn validieren_wie_fmlib() {
        let k = zerlegen(NOTIZ).kopf.unwrap();
        assert!(validieren(Some(&k)).is_empty());
        assert_eq!(validieren(None), ["missing frontmatter"]);
        let mut schlecht = k.clone();
        setze(&mut schlecht, "type", "memo");
        setze(&mut schlecht, "updated", "2026-02-30");
        entferne(&mut schlecht, "created");
        let f = validieren(Some(&schlecht));
        assert!(f.contains(&"invalid type: memo".to_owned()));
        assert!(f.contains(&"updated is not a valid date: 2026-02-30".to_owned()));
        assert!(f.contains(&"required field missing: created".to_owned()));
    }

    #[test]
    fn widerspruch_wird_zerlegt_und_ersetzt() {
        let text = "Davor\n\n> KONFLIKT (2026-11-18):\n> A sagt 30 s (Quelle: [[proxy]]).\n> B sagt 10 s\n> weiter (Quelle: Lauf 2).\n> Entscheidung offen.\n\nDanach\n";
        let w = widersprueche(text);
        assert_eq!(w.len(), 1);
        assert_eq!((w[0].von, w[0].bis), (2, 7));
        assert_eq!(w[0].datum, "2026-11-18");
        assert_eq!(w[0].a.as_ref().unwrap().quelle, "[[proxy]]");
        assert_eq!(
            w[0].b.as_ref().unwrap().text,
            "10 s weiter (Quelle: Lauf 2)."
        );
        assert_eq!(
            aussage_text(w[0].a.as_ref().unwrap()),
            "30 s (Quelle: [[proxy]])."
        );
        let neu = zeilen_ersetzen(text, w[0].von, w[0].bis, "Gilt: 30 s.");
        assert_eq!(neu, "Davor\n\nGilt: 30 s.\n\nDanach\n");
        assert!(widersprueche(&neu).is_empty());
        // Ohne A/B-Aussagen bleibt nur „Neu formulieren“.
        let frei = widersprueche("> KONFLIKT: Anleitung nennt X, Praxis Y.\n");
        assert_eq!(frei.len(), 1);
        assert!(frei[0].a.is_none() && frei[0].b.is_none());
        // Kein Block: normale Zitate.
        assert!(widersprueche("> Zitat\n> KONFLIKTfrei\n").is_empty());
    }
}
