//! Groessenpruefung der oberen Overlay-Schicht (`oben`) einer Arbeitskopie.
//!
//! Das Werkzeug-Kind schreibt in diese Schicht; ohne Grenze koennte ein Lauf
//! die Platte des Nutzers fuellen. Der Eltern-Prozess zaehlt nach jedem Befehl
//! und nach jedem Schreibwerkzeug die Bytes. Der Durchlauf folgt keinem
//! Symlink und ist durch eine Besuchsgrenze beschraenkt. Das Modell veraendert
//! den Baum waehrend des Befehls (Ordner gegen Symlink tauschen); deshalb laeuft
//! der Durchlauf deskriptorbasiert in `kalnor_workcopy::ordner_groesse`
//! und nicht ueber Pfade.

use std::fmt;
use std::path::Path;

use kalnor_workcopy::{ArbeitskopieFehler, ordner_groesse};

/// Obergrenze fuer die Summe der Dateigroessen in `oben` (10 GiB).
pub const OBEN_GRENZE: u64 = 10 * 1024 * 1024 * 1024;

/// Obergrenze fuer die Zahl der besuchten Eintraege je Durchlauf.
pub const BESUCHS_GRENZE: usize = 1_000_000;

/// Ergebnis einer Groessenpruefung, das den Lauf beenden muss.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroessenFehler {
    /// Die Summe der Dateigroessen liegt ueber der Grenze.
    ZuGross {
        /// Bis zum Abbruch des Durchlaufs gezaehlte Bytes (mindestens die Grenze).
        bytes: u64,
        /// Die Grenze.
        grenze: u64,
    },
    /// Mehr Eintraege als die Besuchsgrenze erlaubt.
    ZuVieleEintraege {
        /// Die Besuchsgrenze.
        grenze: usize,
    },
    /// Ein Ordner liess sich nicht lesen; die Groesse waere nicht belegbar.
    NichtLesbar(String),
}

impl fmt::Display for GroessenFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZuGross { bytes, grenze } => write!(
                f,
                "Die Arbeitskopie ist zu groß geworden ({} MiB, Grenze {} MiB)",
                bytes / (1024 * 1024),
                grenze / (1024 * 1024)
            ),
            Self::ZuVieleEintraege { grenze } => write!(
                f,
                "Die Arbeitskopie enthält zu viele Dateien (Grenze {grenze} Einträge)"
            ),
            Self::NichtLesbar(grund) => {
                write!(f, "Die Größe der Arbeitskopie ist nicht prüfbar: {grund}")
            }
        }
    }
}

impl std::error::Error for GroessenFehler {}

/// Summiert die Dateigroessen unter `wurzel` ueber die Deskriptor-Schicht der
/// Arbeitskopie und meldet `ZuGross`, sobald die Summe `grenze` uebersteigt,
/// und `ZuVieleEintraege` ueber `besuche` Eintraegen. Liefert die Summe. Ein
/// fehlender `wurzel`-Ordner zaehlt als leer.
///
/// # Errors
///
/// Liefert `GroessenFehler::ZuGross`, wenn die Byte-Summe `grenze` uebersteigt,
/// `GroessenFehler::ZuVieleEintraege` bei mehr als `besuche` Eintraegen oder
/// `GroessenFehler::NichtLesbar` bei I/O-Fehlern.
pub fn groesse_pruefen(wurzel: &Path, grenze: u64, besuche: usize) -> Result<u64, GroessenFehler> {
    match ordner_groesse(wurzel, besuche) {
        Ok(summe) if summe > grenze => Err(GroessenFehler::ZuGross {
            bytes: summe,
            grenze,
        }),
        Ok(summe) => Ok(summe),
        Err(ArbeitskopieFehler::Grenze(_)) => {
            Err(GroessenFehler::ZuVieleEintraege { grenze: besuche })
        }
        Err(fehler) => Err(GroessenFehler::NichtLesbar(fehler.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::{GroessenFehler, groesse_pruefen};

    #[test]
    fn summiert_dateien_in_unterordnern() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("a/b")).unwrap();
        std::fs::write(t.path().join("x"), [0_u8; 100]).unwrap();
        std::fs::write(t.path().join("a/b/y"), [0_u8; 50]).unwrap();
        assert_eq!(groesse_pruefen(t.path(), 1000, 100), Ok(150));
    }

    #[test]
    fn fehlender_ordner_ist_leer() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(groesse_pruefen(&t.path().join("nicht-da"), 10, 10), Ok(0));
    }

    #[test]
    fn grenze_wird_erkannt() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("x"), [0_u8; 100]).unwrap();
        assert!(matches!(
            groesse_pruefen(t.path(), 99, 10),
            Err(GroessenFehler::ZuGross { grenze: 99, .. })
        ));
        assert_eq!(groesse_pruefen(t.path(), 100, 10), Ok(100));
    }

    #[test]
    fn besuchsgrenze_wird_erkannt() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..5 {
            std::fs::write(t.path().join(format!("f{i}")), "").unwrap();
        }
        assert_eq!(
            groesse_pruefen(t.path(), 1000, 4),
            Err(GroessenFehler::ZuVieleEintraege { grenze: 4 })
        );
        assert_eq!(groesse_pruefen(t.path(), 1000, 5), Ok(0));
    }

    #[test]
    fn symlink_wird_nicht_verfolgt() {
        let t = tempfile::tempdir().unwrap();
        let aussen = tempfile::tempdir().unwrap();
        std::fs::write(aussen.path().join("riesig"), vec![0_u8; 10_000]).unwrap();
        std::os::unix::fs::symlink(aussen.path(), t.path().join("ordner")).unwrap();
        std::os::unix::fs::symlink(aussen.path().join("riesig"), t.path().join("datei")).unwrap();
        let summe = groesse_pruefen(t.path(), 1000, 100).unwrap();
        assert!(summe < 1000, "Link-Ziele wurden mitgezaehlt: {summe}");
    }

    #[test]
    fn ordner_ohne_rechte_versteckt_nichts() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let zu = t.path().join("zu");
        std::fs::create_dir(&zu).unwrap();
        std::fs::write(zu.join("gross"), [0_u8; 500]).unwrap();
        std::fs::set_permissions(&zu, std::fs::Permissions::from_mode(0o000)).unwrap();
        let ergebnis = groesse_pruefen(t.path(), 1000, 100);
        std::fs::set_permissions(&zu, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(ergebnis, Ok(500));
    }

    #[test]
    fn symlink_nach_aussen_zaehlt_nicht_mit_und_wird_nicht_verfolgt() {
        let t = tempfile::tempdir().unwrap();
        let aussen = tempfile::tempdir().unwrap();
        std::fs::write(aussen.path().join("riesig"), vec![0_u8; 1_000_000]).unwrap();
        std::os::unix::fs::symlink(aussen.path(), t.path().join("ordner")).unwrap();
        // Selbst eine Grenze weit unter der Dateigroesse loest nicht aus.
        assert!(groesse_pruefen(t.path(), 10_000, 100).unwrap() < 10_000);
    }
}
