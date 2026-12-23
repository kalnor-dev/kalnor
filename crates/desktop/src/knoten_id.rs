//! Kennungen von Elementen auf Windows und macOS (UI Automation, AXUIElement): beide Systeme
//! haben keinen AT-SPI-Objektpfad, den man wieder aufloesen kann. Eine Kennung ist deshalb der
//! Weg von einem Anker (Windows: Fenster-Handle, macOS: Prozesskennung) ueber Kindnummern zum
//! Element, dazu eine Pruefsumme aus Rolle und Name des Zielelements:
//!
//! ```text
//! <anker hex>/<nr>.<nr>.<nr>#<pruefsumme hex, 8 Stellen>      z. B.  1a2b/0.3.1#9f3c01aa
//! ```
//!
//! Beim Aufloesen laeuft das Backend denselben Weg (mit demselben Filter wie `desktop_baum`) und
//! vergleicht die Pruefsumme: hat sich der Baum seitdem verschoben, scheitert der Zugriff mit einer
//! klaren Meldung, statt ein anderes Element zu bedienen. Die Form ist streng begrenzt (Zeichen,
//! Laenge, Tiefe); nichts davon ist ein Pfad, Befehl oder Name.

use std::fmt;

/// Hoechste Tiefe eines Wegs (UIA-/AX-Baeume sind selten tiefer als 40).
pub const MAX_TIEFE: usize = 48;
const MAX_LAENGE: usize = 300;

/// Error returned when parsing a desktop accessibility node identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeIdError {
    /// Identifier does not match the format returned by `desktop_baum`.
    InvalidFormat,
}

impl fmt::Display for NodeIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid id (only identifiers from desktop_baum are accepted)")
    }
}

impl std::error::Error for NodeIdError {}

/// Geparste Elementkennung fuer UI-Automation- und AXUIElement-Backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnotenId {
    /// Fenster-Handle (Windows) oder Prozesskennung (macOS).
    pub anker: u64,
    /// Kindnummern vom Anker bis zum Element.
    pub weg: Vec<u32>,
    /// Pruefsumme aus Rolle und Name des Elements (`pruefsumme`).
    pub summe: u32,
}

/// FNV-1a ueber Rolle, ein Trennbyte und den Namen.
#[must_use]
pub fn pruefsumme(rolle: &str, name: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in rolle.bytes().chain(std::iter::once(0)).chain(name.bytes()) {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

impl KnotenId {
    /// Erzeugt eine neue Elementkennung samt FNV-1a-Pruefsumme aus Rolle und Name.
    #[must_use]
    pub fn neu(anker: u64, weg: Vec<u32>, rolle: &str, name: &str) -> Self {
        Self {
            anker,
            weg,
            summe: pruefsumme(rolle, name),
        }
    }

    /// Die Kennung fuer das Modell.
    #[must_use]
    pub fn text(&self) -> String {
        let weg: Vec<String> = self.weg.iter().map(u32::to_string).collect();
        format!("{:x}/{}#{:08x}", self.anker, weg.join("."), self.summe)
    }

    /// Strictly parses an identifier returned by `desktop_baum`.
    ///
    /// # Errors
    /// Returns [`NodeIdError::InvalidFormat`] if the string exceeds bounds or fails syntax checks.
    pub fn lesen(id: &str) -> Result<Self, NodeIdError> {
        let schlecht = || NodeIdError::InvalidFormat;
        if id.is_empty() || id.len() > MAX_LAENGE || !id.is_ascii() {
            return Err(schlecht());
        }
        let (kopf, summe) = id.split_once('#').ok_or_else(schlecht)?;
        let (anker, weg) = kopf.split_once('/').ok_or_else(schlecht)?;
        let hex = |t: &str, max: usize| {
            (!t.is_empty() && t.len() <= max && t.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| u64::from_str_radix(t, 16).ok())
                .flatten()
        };
        let anker = hex(anker, 16).ok_or_else(schlecht)?;
        let summe = hex(summe, 8)
            .and_then(|s| u32::try_from(s).ok())
            .filter(|_| summe.len() == 8)
            .ok_or_else(schlecht)?;
        let mut w = Vec::new();
        if !weg.is_empty() {
            for t in weg.split('.') {
                if t.is_empty() || t.len() > 6 || !t.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(schlecht());
                }
                w.push(t.parse::<u32>().map_err(|_| schlecht())?);
            }
        }
        if w.len() > MAX_TIEFE {
            return Err(schlecht());
        }
        Ok(Self {
            anker,
            weg: w,
            summe,
        })
    }

    /// Passt das gefundene Element zur Kennung?
    #[must_use]
    pub fn passt(&self, rolle: &str, name: &str) -> bool {
        self.summe == pruefsumme(rolle, name)
    }

    /// Kennung des Kindes `nr` (Rolle und Name des Kindes).
    #[must_use]
    pub fn kind(&self, nr: u32, rolle: &str, name: &str) -> Self {
        let mut weg = self.weg.clone();
        weg.push(nr);
        Self::neu(self.anker, weg, rolle, name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rundlauf() {
        let k = KnotenId::neu(0x1a2b, vec![0, 3, 1], "Button", "OK");
        let t = k.text();
        assert!(t.starts_with("1a2b/0.3.1#"), "{t}");
        assert_eq!(KnotenId::lesen(&t).unwrap(), k);
        assert!(k.passt("Button", "OK"));
        assert!(!k.passt("Button", "Abbrechen"));
        let wurzel = KnotenId::neu(7, vec![], "Window", "x");
        assert_eq!(KnotenId::lesen(&wurzel.text()).unwrap(), wurzel);
        assert_eq!(k.kind(4, "Edit", "q").weg, vec![0, 3, 1, 4]);
    }

    #[test]
    fn nur_die_strenge_form() {
        for schlecht in [
            "",
            "1a/0#",
            "1a/0#zz",
            "1a/0#123",
            "1a/0#123456789",
            "1a/0.#12345678",
            "1a/.0#12345678",
            "1a/0..1#12345678",
            "1a/-1#12345678",
            "1a/0#1234567g",
            "/0#12345678",
            "g/0#12345678",
            "11111111111111111/0#12345678",
            "1a0#12345678",
            "1a/1234567#12345678",
            "../x/0#12345678",
            "1a/0#12345678 ",
            "/org/a11y/atspi/accessible/1",
            "1a/0#12345678\n",
        ] {
            assert!(KnotenId::lesen(schlecht).is_err(), "{schlecht:?}");
        }
        let tief = format!("1/{}#12345678", vec!["0"; MAX_TIEFE + 1].join("."));
        assert!(KnotenId::lesen(&tief).is_err());
        let ok = format!("1/{}#12345678", vec!["0"; MAX_TIEFE].join("."));
        assert!(KnotenId::lesen(&ok).is_ok());
    }

    #[test]
    fn pruefsumme_trennt_rolle_und_name() {
        assert_ne!(pruefsumme("ab", "c"), pruefsumme("a", "bc"));
    }
}
