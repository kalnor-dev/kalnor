//! Pfadregel (Spec "Pfadregel"): erlaubt ist die Vereinigung der `write_paths`
//! aller Tickets (Praefix auf Pfadsegmentgrenze). Geprueft wird nach jedem
//! Schrittlauf der Unterschied gegenueber dem Stand vor diesem Schritt
//! (`Arbeitskopie::unterschied_pfade`), einschliesslich Loeschungen und aller
//! betroffenen Nachfahren. `.kalnor/` ist immer verboten.

/// Immer verbotener Praefix (Pruefdefinition und Ketten-Metadaten des Projekts).
pub const VERBOTEN_PRAEFIX: &str = ".kalnor";

/// Prueft und normalisiert einen Pfad aus dem Plan (`write_paths`).
///
/// Abgelehnt werden: leere Pfade, `.`, `..`, absolute Pfade, Backslash, NUL und
/// andere Steuerzeichen, Nicht-ASCII, leere Segmente (`a//b`), `.git` als
/// beliebiger Pfadbestandteil und `.kalnor` als Praefix (ohne Beachtung der
/// Gross-/Kleinschreibung). Ein einzelner abschliessender `/` ist erlaubt und
/// faellt weg.
///
/// # Errors
///
/// Gibt einen Fehlertext zurueck, wenn `pfad` gegen eine dieser Regeln verstoesst.
pub fn plan_pfad_pruefen(pfad: &str) -> Result<String, String> {
    let fehler = |grund: &str| Err(format!("Pfad \"{}\": {grund}", anzeige(pfad)));
    if pfad.is_empty() {
        return fehler("leer");
    }
    if !pfad.is_ascii() {
        return fehler("nur ASCII erlaubt");
    }
    if pfad.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return fehler("Steuerzeichen oder NUL");
    }
    if pfad.contains('\\') {
        return fehler("Backslash");
    }
    if pfad.starts_with('/') {
        return fehler("absolut");
    }
    let ohne = pfad.strip_suffix('/').unwrap_or(pfad);
    if ohne.is_empty() {
        return fehler("leer");
    }
    let segmente: Vec<&str> = ohne.split('/').collect();
    for segment in &segmente {
        match *segment {
            "" => return fehler("leeres Segment"),
            "." => return fehler("enthält ."),
            ".." => return fehler("enthält .."),
            _ => {}
        }
        if segment.eq_ignore_ascii_case(".git") {
            return fehler(".git ist verboten");
        }
    }
    if segmente[0].eq_ignore_ascii_case(VERBOTEN_PRAEFIX) {
        return fehler(".kalnor/ ist verboten");
    }
    Ok(ohne.to_owned())
}

fn anzeige(pfad: &str) -> String {
    pfad.chars()
        .take(80)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Liegt `pfad` auf einer Segmentgrenze unter (oder gleich) `praefix`?
#[must_use]
pub fn unter_praefix(pfad: &str, praefix: &str) -> bool {
    pfad == praefix
        || pfad
            .strip_prefix(praefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Ist ein Pfad des Kandidaten erlaubt? `.kalnor/` und `.git` sind nie
/// erlaubt, auch nicht unter einem erlaubten Praefix.
#[must_use]
pub fn ist_erlaubt(erlaubt: &[String], pfad: &str) -> bool {
    let mut segmente = pfad.split('/');
    if segmente
        .next()
        .is_some_and(|erstes| erstes.eq_ignore_ascii_case(VERBOTEN_PRAEFIX))
    {
        return false;
    }
    if pfad
        .split('/')
        .any(|segment| segment.eq_ignore_ascii_case(".git"))
    {
        return false;
    }
    erlaubt.iter().any(|praefix| unter_praefix(pfad, praefix))
}

/// Pfadverstoss: die betroffenen Pfade ausserhalb der erlaubten Menge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pfadverstoss {
    /// Verstoessige Pfade, sortiert (hoechstens `MAX_GEMELDET`, `gesamt` zaehlt alle).
    pub pfade: Vec<String>,
    /// Zahl aller verstoessigen Pfade.
    pub gesamt: usize,
}

/// Hoechstzahl der in der Meldung genannten Pfade.
const MAX_GEMELDET: usize = 20;

impl std::fmt::Display for Pfadverstoss {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Pfadverstoß: {} Pfad(e) außerhalb der erlaubten Schreibpfade: {}",
            self.gesamt,
            self.pfade.join(", ")
        )?;
        if self.gesamt > self.pfade.len() {
            write!(f, ", ...")?;
        }
        Ok(())
    }
}

impl std::error::Error for Pfadverstoss {}

/// Prueft die gegenueber dem Stand vor dem Schritt betroffenen Pfade (inklusive
/// Nachfahren geloeschter oder ersetzter Ordner) gegen die erlaubten Praefixe.
///
/// # Errors
///
/// Gibt einen [`Pfadverstoss`] zurueck, wenn mindestens ein betroffener Pfad nicht erlaubt ist.
pub fn unterschied_pruefen(erlaubt: &[String], betroffen: &[String]) -> Result<(), Pfadverstoss> {
    let mut verstoesse: Vec<String> = betroffen
        .iter()
        .filter(|pfad| !ist_erlaubt(erlaubt, pfad))
        .cloned()
        .collect();
    if verstoesse.is_empty() {
        return Ok(());
    }
    verstoesse.sort();
    let gesamt = verstoesse.len();
    verstoesse.truncate(MAX_GEMELDET);
    Err(Pfadverstoss {
        pfade: verstoesse,
        gesamt,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn liste(pfade: &[&str]) -> Vec<String> {
        pfade.iter().map(|p| (*p).to_owned()).collect()
    }

    #[test]
    fn plan_pfade_werden_normalisiert_oder_abgelehnt() {
        assert_eq!(plan_pfad_pruefen("src/a.rs").unwrap(), "src/a.rs");
        assert_eq!(plan_pfad_pruefen("src/").unwrap(), "src");
        assert_eq!(plan_pfad_pruefen("docs/x-y_z.md").unwrap(), "docs/x-y_z.md");
        for schlecht in [
            "",
            "/",
            ".",
            "..",
            "./a",
            "a/./b",
            "a/../b",
            "../a",
            "/etc/passwd",
            "a\\b",
            "a\0b",
            "a\nb",
            "a//b",
            "ä/x",
            ".git",
            "a/.git/config",
            "src/.GIT/x",
            ".kalnor",
            ".kalnor/checks.json",
            ".KALNOR/x",
            "//x",
        ] {
            assert!(plan_pfad_pruefen(schlecht).is_err(), "{schlecht:?}");
        }
        // .kalnor nur als Praefix verboten: tiefer im Baum ist es ein normaler Name.
        assert!(plan_pfad_pruefen("docs/.kalnor-notes").is_ok());
        assert!(plan_pfad_pruefen("sub/.kalnor/x").is_ok());
    }

    #[test]
    fn praefix_gilt_nur_auf_segmentgrenze() {
        let erlaubt = liste(&["src/a", "docs"]);
        assert!(ist_erlaubt(&erlaubt, "src/a"));
        assert!(ist_erlaubt(&erlaubt, "src/a/b/c.rs"));
        assert!(ist_erlaubt(&erlaubt, "docs/x.md"));
        assert!(!ist_erlaubt(&erlaubt, "src/ab"));
        assert!(!ist_erlaubt(&erlaubt, "src/a.rs"));
        assert!(!ist_erlaubt(&erlaubt, "src"));
        assert!(!ist_erlaubt(&erlaubt, "docsx"));
        assert!(!ist_erlaubt(&[], "a"));
    }

    #[test]
    fn kalnor_und_git_sind_nie_erlaubt_auch_nicht_unter_erlaubtem_praefix() {
        let erlaubt = liste(&[".", "x"]);
        assert!(!ist_erlaubt(&erlaubt, ".kalnor/checks.json"));
        assert!(!ist_erlaubt(&liste(&["x"]), "x/.git/config"));
        assert!(!ist_erlaubt(&liste(&["x"]), "x/.GIT"));
        assert!(ist_erlaubt(&liste(&["x"]), "x/.kalnor/y"));
    }

    #[test]
    fn unterschied_prueft_jeden_betroffenen_pfad_samt_nachfahren() {
        let erlaubt = liste(&["lib/x", "src"]);
        // Geloeschter Ordner lib/x samt Nachfahren liegt komplett im erlaubten Bereich.
        assert!(
            unterschied_pruefen(
                &erlaubt,
                &liste(&["lib/x", "lib/x/a.rs", "lib/x/deep/b.rs", "src/n.rs"])
            )
            .is_ok()
        );
        // Geloeschter Elternordner lib reisst lib/y.rs mit: Verstoss.
        let fehler = unterschied_pruefen(
            &erlaubt,
            &liste(&["lib", "lib/x/a.rs", "lib/y.rs", "src/n.rs"]),
        )
        .unwrap_err();
        assert_eq!(fehler.pfade, ["lib", "lib/y.rs"]);
        assert_eq!(fehler.gesamt, 2);
        assert!(fehler.to_string().contains("lib/y.rs"), "{fehler}");
        // Manipulierte Pruefdefinition: immer ein Verstoss.
        let fehler = unterschied_pruefen(&liste(&["."]), &liste(&[".kalnor/checks.json"]));
        assert!(fehler.is_err());
    }

    #[test]
    fn meldung_nennt_hoechstens_zwanzig_pfade() {
        let viele: Vec<String> = (0..50).map(|i| format!("x/{i:02}")).collect();
        let fehler = unterschied_pruefen(&[], &viele).unwrap_err();
        assert_eq!(fehler.pfade.len(), 20);
        assert_eq!(fehler.gesamt, 50);
        assert!(fehler.to_string().ends_with("..."));
    }
}
