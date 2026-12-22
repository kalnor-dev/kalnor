//! Fehler der Arbeitskopie mit handgeschriebenem `Display`.

use std::fmt;
use std::path::PathBuf;

/// Fehler beim Anlegen, Oeffnen oder Bearbeiten einer Arbeitskopie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArbeitskopieFehler {
    /// Ungueltige oder missbrauchte Argumente (Session-ID, relative Pfade).
    Bedienung(String),
    /// Die Arbeitskopie existiert bereits.
    ExistiertBereits(PathBuf),
    /// Die Arbeitskopie existiert nicht.
    Fehlt(PathBuf),
    /// Die gespeicherte Basis passt nicht zum uebergebenen Arbeitsordner.
    BasisWeichtAb {
        /// Die in `meta.json` gespeicherte Basis.
        erwartet: PathBuf,
        /// Die kanonisierte uebergebene Basis.
        gefunden: PathBuf,
    },
    /// Die Arbeitskopie ist durch einen laufenden Lauf gesperrt.
    Gesperrt,
    /// Die betrachtete Eintragsliste hat sich geaendert.
    StandAbweichend,
    /// Unbestaetigte Konflikte mit den betroffenen relativen Pfaden.
    Konflikte(Vec<String>),
    /// Ein Zielpfad im echten Baum ist oder enthaelt einen Symlink.
    SymlinkImZielpfad(PathBuf),
    /// Die Liste der Aenderungen ist abgeschnitten; es wird nichts
    /// Ungesehenes uebernommen.
    Abgeschnitten {
        /// Anzahl der nicht ignorierten Eintraege.
        eintraege: usize,
    },
    /// Eine Ueberlastgrenze (Eintraege, Tiefe) wurde ueberschritten.
    Grenze(String),
    /// Die Git-Ignorierpruefung ist innerhalb eines Arbeitsbaums gescheitert.
    GitPruefung(String),
    /// Rueckgaengig ist nicht (mehr) moeglich; nichts wurde veraendert.
    KeinRueckgaengig(String),
    /// Rueckgaengig der Uebernahme verweigert, weil diese Dateien seit der Uebernahme
    /// im echten Ordner veraendert wurden (Pruefsumme weicht ab); nichts wurde veraendert.
    RueckgaengigKonflikte(Vec<String>),
    /// Fehler beim Lesen oder Schreiben von JSON.
    Json(String),
    /// Fehler beim Lesen oder Schreiben von Dateien.
    Io(String),
}

impl fmt::Display for ArbeitskopieFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bedienung(text) => write!(f, "Arbeitskopie: {text}"),
            Self::ExistiertBereits(pfad) => {
                write!(f, "Arbeitskopie existiert bereits: {}", pfad.display())
            }
            Self::Fehlt(pfad) => write!(f, "Arbeitskopie fehlt: {}", pfad.display()),
            Self::BasisWeichtAb { erwartet, gefunden } => write!(
                f,
                "Arbeitskopie gehört zu einem anderen Arbeitsordner: erwartet {}, gefunden {}",
                erwartet.display(),
                gefunden.display()
            ),
            Self::StandAbweichend => write!(f, "Änderungen haben sich geändert"),
            Self::Gesperrt => write!(f, "Arbeitskopie ist durch einen laufenden Lauf gesperrt"),
            Self::Konflikte(pfade) => write!(
                f,
                "Arbeitskopie hat {} unbestätigte Konflikte: {}",
                pfade.len(),
                pfade.join(", ")
            ),
            Self::SymlinkImZielpfad(pfad) => {
                write!(f, "Arbeitskopie: Symlink im Zielpfad {}", pfad.display())
            }
            Self::Abgeschnitten { eintraege } => write!(
                f,
                "Arbeitskopie: Die Änderungsliste ist abgeschnitten ({eintraege} Einträge); \
                 es wird nichts Ungesehenes übernommen"
            ),
            Self::Grenze(text) => write!(f, "Arbeitskopie: Grenze überschritten: {text}"),
            Self::GitPruefung(text) => {
                write!(f, "Arbeitskopie: Git-Ignorierprüfung gescheitert: {text}")
            }
            Self::KeinRueckgaengig(text) => write!(f, "Rückgängig nicht möglich: {text}"),
            Self::RueckgaengigKonflikte(pfade) => write!(
                f,
                "Rückgängig nicht möglich: {} Dateien wurden seit der Übernahme verändert: {}",
                pfade.len(),
                pfade.join(", ")
            ),
            Self::Json(text) => write!(f, "Arbeitskopie-JSON: {text}"),
            Self::Io(text) => write!(f, "Arbeitskopie-Dateisystem: {text}"),
        }
    }
}

impl std::error::Error for ArbeitskopieFehler {}

impl From<serde_json::Error> for ArbeitskopieFehler {
    fn from(fehler: serde_json::Error) -> Self {
        Self::Json(fehler.to_string())
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn io(fehler: std::io::Error) -> ArbeitskopieFehler {
    ArbeitskopieFehler::Io(fehler.to_string())
}
