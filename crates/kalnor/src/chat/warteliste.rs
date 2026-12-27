//! Geordnete Folgeaufträge einer Eingabe. Start zählt einen Auftrag sofort
//! aus der Warteliste heraus. Bei Abbruch bleibt die Reihenfolge der übrigen
//! Aufträge für die Anzeige erhalten.

/// Maximale Anzahl an Aufträgen gleichzeitig wartender Aufträge, auch für mehrzeilige Eingaben.
pub(super) const MAX_AUFTRAEGE: usize = 10;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Sammeln,
    Laeuft,
    Angehalten,
}

/// Ein Auftrag besitzt seine Zwischenablagedateien bis zum Ende seines Laufs.
#[derive(Default)]
pub(super) struct Auftrag {
    pub text: String,
    pub bilder: Vec<tempfile::NamedTempFile>,
}

impl From<String> for Auftrag {
    fn from(text: String) -> Self {
        Self {
            text,
            bilder: Vec::new(),
        }
    }
}

/// Die Warteliste hält nur ausstehende Aufträge. Begonnene Einträge geben
/// sofort einen Platz frei. Ein Abbruch stoppt die gesamte Folge.
#[derive(Default)]
pub struct Warteliste {
    auftraege: Vec<Auftrag>,
    begonnen: usize,
    phase: Phase,
}

impl Warteliste {
    pub(super) fn wartend(&self) -> &[Auftrag] {
        &self.auftraege
    }

    pub(super) fn begonnen(&self) -> usize {
        self.begonnen
    }

    pub(super) fn anzahl(&self) -> usize {
        self.begonnen + self.auftraege.len()
    }

    pub(super) fn laeuft(&self) -> bool {
        self.phase == Phase::Laeuft
    }

    pub(super) fn angehalten(&self) -> bool {
        self.phase == Phase::Angehalten
    }

    pub(super) fn platz(&self) -> bool {
        !self.angehalten() && self.auftraege.len() < MAX_AUFTRAEGE
    }

    pub(super) fn aufnehmen(&mut self, auftrag: Auftrag) -> bool {
        if !self.platz() {
            return false;
        }
        self.auftraege.push(auftrag);
        true
    }

    fn beginnen(&mut self) {
        self.begonnen += 1;
        self.phase = Phase::Laeuft;
    }

    pub(super) fn naechster(&mut self) -> Option<Auftrag> {
        if self.angehalten() || self.auftraege.is_empty() {
            return None;
        }
        self.beginnen();
        Some(self.auftraege.remove(0))
    }

    pub(super) fn anhalten(&mut self) {
        self.phase = Phase::Angehalten;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abbruch_verhindert_folgestarts_und_erhaelt_ihre_titel() {
        let mut liste = Warteliste::default();
        for titel in ["α", "zweiter", "/new"] {
            assert!(liste.aufnehmen(titel.to_owned().into()));
        }
        assert_eq!(liste.naechster().map(|a| a.text).as_deref(), Some("α"));
        assert_eq!(liste.begonnen(), 1);
        assert!(liste.laeuft());
        assert_eq!(
            liste
                .wartend()
                .iter()
                .map(|a| a.text.as_str())
                .collect::<Vec<_>>(),
            ["zweiter", "/new"]
        );
        assert!(liste.aufnehmen("weiter".to_owned().into()));
        liste.anhalten();
        assert!(!liste.laeuft());
        assert!(liste.angehalten());
        assert!(liste.naechster().is_none());
        assert_eq!(
            liste
                .wartend()
                .iter()
                .map(|a| a.text.as_str())
                .collect::<Vec<_>>(),
            ["zweiter", "/new", "weiter"]
        );
        assert!(!liste.aufnehmen("gesperrt".to_owned().into()));
    }

    #[test]
    fn laufende_serie_nimmt_zehn_weitere_auftraege_mit_eigenen_bildern_an() {
        let mut liste = Warteliste::default();
        liste.beginnen(); // Der erste Auftrag läuft bereits.
        for nummer in 1..=MAX_AUFTRAEGE {
            let bild = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(bild.path(), nummer.to_string()).unwrap();
            assert!(liste.aufnehmen(Auftrag {
                text: format!("Auftrag {nummer} [Bild #1]"),
                bilder: vec![bild],
            }));
        }
        assert!(!liste.platz());
        assert_eq!(liste.anzahl(), MAX_AUFTRAEGE + 1);
        for nummer in 1..=MAX_AUFTRAEGE {
            let auftrag = liste.naechster().unwrap();
            assert!(liste.platz());
            assert_eq!(auftrag.text, format!("Auftrag {nummer} [Bild #1]"));
            let datei = auftrag.bilder[0].path().to_path_buf();
            assert_eq!(std::fs::read_to_string(&datei).unwrap(), nummer.to_string());
            drop(auftrag);
            assert!(!datei.exists());
        }
    }

    #[test]
    fn auch_die_interaktive_sammlung_haelt_die_obergrenze_ein() {
        let mut liste = Warteliste::default();
        assert!(liste.wartend().is_empty());
        for nummer in 1..=MAX_AUFTRAEGE {
            assert!(liste.aufnehmen(nummer.to_string().into()));
        }
        assert!(!liste.aufnehmen("überschüssig".to_owned().into()));
        for nummer in 1..=MAX_AUFTRAEGE {
            assert_eq!(liste.naechster().map(|a| a.text), Some(nummer.to_string()));
            assert_eq!(liste.wartend().len(), MAX_AUFTRAEGE - nummer);
        }
        assert!(liste.naechster().is_none());
    }
}
