//! Tasten, Kombinationen und Zeichen als X11-Keysyms (`NotifyKeyboardKeysym`).

use crate::fehler::{Ergebnis, fehler};

/// Linux evdev-Code fuer die linke Maustaste (`BTN_LEFT`).
pub const BTN_LINKS: i32 = 0x110;
/// Linux evdev-Code fuer die rechte Maustaste (`BTN_RIGHT`).
pub const BTN_RECHTS: i32 = 0x111;
/// Linux evdev-Code fuer die mittlere Maustaste (`BTN_MIDDLE`).
pub const BTN_MITTE: i32 = 0x112;

/// Hoechstlaenge einer einzelnen Texteingabe in Unicode-Zeichen.
pub const MAX_TEXT_ZEICHEN: usize = 500;

const SHIFT: i32 = 0xffe1;
const STRG: i32 = 0xffe3;
const ALT: i32 = 0xffe9;

/// Taste aus einem Zeichen. Nur Zeichen ohne Steuerwirkung ausser `\n` und `\t`.
///
/// # Errors
///
/// Liefert `Fehler` fuer Steuerzeichen ausser `\n` und `\t`.
pub fn zeichen_keysym(c: char) -> Ergebnis<i32> {
    match c {
        '\n' => Ok(0xff0d),
        '\t' => Ok(0xff09),
        c if c.is_control() => Err(fehler(format!(
            "Control character U+{:04X} is not allowed",
            c as u32
        ))),
        c if (c as u32) < 0x100 => Ok(c as i32),
        c => Ok(0x0100_0000 + c as i32),
    }
}

fn benannte_taste(name: &str) -> Option<i32> {
    Some(match name {
        "return" | "enter" => 0xff0d,
        "escape" | "esc" => 0xff1b,
        "tab" => 0xff09,
        "backspace" => 0xff08,
        "delete" | "del" => 0xffff,
        "space" => 0x20,
        "home" => 0xff50,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "pageup" | "page_up" => 0xff55,
        "pagedown" | "page_down" => 0xff56,
        "end" => 0xff57,
        "insert" => 0xff63,
        _ => return None,
    })
}

/// Zerlegte Kombination: Modifier (Strg, Alt, Shift) und genau eine Taste.
#[derive(Debug, PartialEq, Eq)]
pub struct Kombination {
    /// X11-Keysyms der gedrueckten Modifier-Tasten.
    pub modifier: Vec<i32>,
    /// X11-Keysym der eigentlichen Taste.
    pub taste: i32,
}

/// `strg+shift+s`, `ctrl+a`, `Return`, `F5`, `alt+Left`. Super/Meta/AltGr sind
/// nicht erlaubt (Compositor-Kuerzel), ebenso Strg+Alt+(Entf|Backspace|F1..F12).
///
/// # Errors
///
/// Liefert `Fehler`, wenn die Kombination leer, zu lang, unbekannt, doppelt
/// oder aus Sicherheitsgruenden gesperrt ist.
pub fn kombination(text: &str) -> Ergebnis<Kombination> {
    let text = text.trim();
    if text.is_empty() || text.len() > 40 {
        return Err(fehler("Key combination is empty or too long"));
    }
    let teile: Vec<String> = text.split('+').map(|t| t.trim().to_lowercase()).collect();
    let (tasten, mods) = teile
        .split_last()
        .ok_or_else(|| fehler("Key combination is empty"))?;
    let mut modifier = Vec::new();
    for m in mods {
        let sym = match m.as_str() {
            "ctrl" | "strg" | "control" => STRG,
            "alt" => ALT,
            "shift" | "umschalt" => SHIFT,
            "super" | "meta" | "win" | "windows" | "cmd" | "altgr" | "hyper" => {
                return Err(fehler(format!("Modifier '{m}' is blocked")));
            }
            _ => return Err(fehler(format!("Unknown modifier '{m}'"))),
        };
        if modifier.contains(&sym) {
            return Err(fehler("Duplicate modifier"));
        }
        modifier.push(sym);
    }
    let taste = if let Some(sym) = benannte_taste(tasten) {
        sym
    } else if let Some(n) = tasten.strip_prefix('f').and_then(|n| n.parse::<i32>().ok()) {
        if !(1..=12).contains(&n) {
            return Err(fehler("only F1..F12 allowed"));
        }
        0xffbd + n
    } else {
        let mut z = tasten.chars();
        match (z.next(), z.next()) {
            (Some(c), None) => zeichen_keysym(c)?,
            _ => return Err(fehler(format!("Unknown key '{tasten}'"))),
        }
    };
    if modifier.contains(&STRG)
        && modifier.contains(&ALT)
        && (taste == 0xffff || taste == 0xff08 || (0xffbe..=0xffc9).contains(&taste))
    {
        return Err(fehler("Ctrl+Alt+Delete/Backspace/F-keys are blocked"));
    }
    Ok(Kombination { modifier, taste })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zeichen() {
        assert_eq!(zeichen_keysym('a').unwrap(), 0x61);
        assert_eq!(zeichen_keysym('\n').unwrap(), 0xff0d);
        assert_eq!(zeichen_keysym('\u{e4}').unwrap(), 0xe4);
        assert_eq!(zeichen_keysym('\u{20ac}').unwrap(), 0x0100_20ac);
        assert!(zeichen_keysym('\u{1b}').is_err());
    }

    #[test]
    fn kombinationen() {
        let k = kombination("Ctrl+Shift+S").unwrap();
        assert_eq!(k.modifier, vec![STRG, SHIFT]);
        assert_eq!(k.taste, 's' as i32);
        assert_eq!(kombination("F5").unwrap().taste, 0xffc2);
        assert_eq!(kombination("Return").unwrap().taste, 0xff0d);
    }

    #[test]
    fn gesperrte_kombinationen() {
        for k in [
            "super+l",
            "meta+d",
            "ctrl+alt+delete",
            "ctrl+alt+f2",
            "ctrl+ctrl+a",
            "",
            "f13",
            "foo",
            "ctrl+",
        ] {
            assert!(kombination(k).is_err(), "{k}");
        }
    }
}
