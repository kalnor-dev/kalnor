//! Ordnet sichtbare Marken eines Chat-Entwurfs privaten Zwischenablagebildern zu.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rustyline::{Cmd, ConditionalEventHandler, Event, EventContext, RepeatCount};
use tempfile::NamedTempFile;

use crate::befehle::MAX_BILD_ANHAENGE;

/// Tastaturbindung und Editorhelfer greifen auf denselben aktiven Entwurf zu.
/// Außerhalb der Auftragseingabe ist die Bindung inaktiv.
#[derive(Clone, Default)]
pub(super) struct Bildtaste(Arc<Mutex<Option<Entwurf>>>);

#[derive(Default)]
struct Entwurf {
    pausiert: bool,
    letzte_nummer: usize,
    bilder: Vec<(String, NamedTempFile)>,
    fehler: Option<String>,
    verlaufsindex: Option<usize>,
}

impl Entwurf {
    fn einfuegen(
        &mut self,
        zeile: &str,
        lesen: impl FnOnce() -> Result<NamedTempFile, String>,
    ) -> Cmd {
        if self.bilder.len() >= MAX_BILD_ANHAENGE {
            self.fehler = Some(format!(
                "Höchstens {MAX_BILD_ANHAENGE} Bildanhänge je Auftrag."
            ));
            return Cmd::Repaint;
        }
        let bild = match lesen() {
            Ok(bild) => bild,
            Err(fehler) => {
                self.fehler = Some(crate::terminal::terminal_sicher_zeile(&fehler).into_owned());
                return Cmd::Repaint;
            }
        };
        // Getippte Marken bleiben Text. Auch nach dem Löschen wird eine Nummer
        // in diesem Entwurf nicht erneut vergeben.
        let marke = loop {
            self.letzte_nummer += 1;
            let kandidat = format!("[Bild #{}]", self.letzte_nummer);
            if !zeile.contains(&kandidat) {
                break kandidat;
            }
        };
        self.fehler = None;
        let einfuegen = format!("{marke} ");
        self.bilder.push((marke, bild));
        Cmd::Insert(1, einfuegen)
    }

    fn abgleichen(&mut self, zeile: &str, verlaufsindex: usize) {
        if self
            .verlaufsindex
            .replace(verlaufsindex)
            .is_some_and(|alt| alt != verlaufsindex)
        {
            self.bilder.clear();
        }
        self.bilder.retain(|(marke, _)| zeile.contains(marke));
    }

    fn uebernehmen(self, zeile: &str) -> Vec<NamedTempFile> {
        let mut treffer: Vec<_> = self
            .bilder
            .into_iter()
            .filter_map(|(marke, bild)| zeile.find(&marke).map(|pos| (pos, bild)))
            .collect();
        treffer.sort_unstable_by_key(|(pos, _)| *pos);
        treffer.into_iter().map(|(_, bild)| bild).collect()
    }
}

impl Bildtaste {
    fn entwurf(&self) -> MutexGuard<'_, Option<Entwurf>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Aktiviert die Bildtaste für genau einen Auftragsentwurf.
    pub(super) fn beginnen(&self) {
        self.entwurf().get_or_insert_with(Entwurf::default).pausiert = false;
    }

    /// Rückfragen dürfen Dateien eines parallelen Auftragsentwurfs nicht ändern.
    pub(super) fn pausieren(&self) {
        if let Some(e) = self.entwurf().as_mut() {
            e.pausiert = true;
        }
    }

    pub(super) fn abgleichen(&self, zeile: &str) {
        if let Some(e) = self.entwurf().as_mut() {
            e.bilder.retain(|(marke, _)| zeile.contains(marke));
        }
    }

    /// Dieselbe Clipboard-Operation wie die Rustyline-Bindung, mit sichtbarem Fehler.
    pub(super) fn einfuegen(&self, zeile: &str) -> Result<String, String> {
        let mut stand = self.entwurf();
        let entwurf = stand.get_or_insert_with(Entwurf::default);
        match entwurf.einfuegen(zeile, super::super::anhang::zwischenablage) {
            Cmd::Insert(_, text) => Ok(text),
            _ => Err(entwurf
                .fehler
                .take()
                .unwrap_or_else(|| "Bild konnte nicht eingefügt werden.".into())),
        }
    }

    pub(super) fn meldung(&self, meldung: Option<String>) {
        if let Some(e) = self.entwurf().as_mut()
            && meldung.is_some()
        {
            e.fehler = meldung;
        }
    }

    /// Übernimmt nur Dateien mit vollständiger Marke. Abbruch und EOF verwerfen alle Dateien.
    pub(super) fn beenden(&self, zeile: Option<&str>) -> Vec<NamedTempFile> {
        self.entwurf()
            .take()
            .zip(zeile)
            .map_or_else(Vec::new, |(entwurf, zeile)| entwurf.uebernehmen(zeile))
    }

    /// Bei jeder Änderung entfernte Marken verwerfen, bevor gleichlautender
    /// Text aus Verlauf, Undo oder einer neuen Eingabe wieder erscheinen kann.
    pub(super) fn hinweis(&self, zeile: &str, verlaufsindex: usize) -> Option<String> {
        let mut zustand = self.entwurf();
        let entwurf = zustand.as_mut().filter(|e| !e.pausiert)?;
        entwurf.abgleichen(zeile, verlaufsindex);
        entwurf
            .fehler
            .take()
            .map(|text| format!("  {text}"))
            .or_else(|| zeile.is_empty().then(|| "Frag Kalnor …".to_owned()))
    }

    /// Markiert im Editor nur Referenzen mit einer Datei in diesem Entwurf.
    pub(super) fn hervorheben(&self, zeile: &str) -> Option<String> {
        let zustand = self.entwurf();
        let bilder = &zustand.as_ref().filter(|e| !e.pausiert)?.bilder;
        if bilder.is_empty() {
            return None;
        }
        let mut anzeige = zeile.to_owned();
        for (marke, _) in bilder {
            anzeige = anzeige.replace(marke, &format!("\x1b[38;5;173m{marke}\x1b[39m"));
        }
        Some(anzeige)
    }
}

impl ConditionalEventHandler for Bildtaste {
    fn handle(&self, _: &Event, _: RepeatCount, _: bool, ctx: &EventContext<'_>) -> Option<Cmd> {
        let mut zustand = self.entwurf();
        Some(
            zustand
                .as_mut()
                .filter(|e| !e.pausiert)?
                .einfuegen(ctx.line(), super::super::anhang::zwischenablage),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bild() -> Result<NamedTempFile, String> {
        NamedTempFile::new().map_err(|fehler| fehler.to_string())
    }

    #[test]
    fn nummern_und_dateien_sind_an_den_sichtbaren_entwurf_gebunden() {
        let mut entwurf = Entwurf::default();
        assert_eq!(
            entwurf.einfuegen("[Bild #1]", bild),
            Cmd::Insert(1, "[Bild #2] ".into())
        );
        entwurf.abgleichen("x [Bild #2]", 1);
        let geloescht = entwurf.bilder[0].1.path().to_owned();
        entwurf.abgleichen("x [Bild #2", 1);
        assert!(!geloescht.exists());
        assert_eq!(
            entwurf.einfuegen("", bild),
            Cmd::Insert(1, "[Bild #3] ".into())
        );
        assert_eq!(
            entwurf.einfuegen("[Bild #3]", bild),
            Cmd::Insert(1, "[Bild #4] ".into())
        );
        let erstes = entwurf.bilder[1].1.path().to_owned();
        let bilder = entwurf.uebernehmen("Ä [Bild #4] [Bild #2] [Bild #3] [Bild #3]");
        assert_eq!(bilder.len(), 2);
        assert_eq!(bilder[0].path(), erstes);
    }

    #[test]
    fn verlaufswechsel_leerer_zwischenspeicher_und_grenze() {
        let mut entwurf = Entwurf::default();
        assert_eq!(
            entwurf.einfuegen("Text", || Err("kein PNG".into())),
            Cmd::Repaint
        );
        assert!(entwurf.bilder.is_empty());
        let mut zeile = String::new();
        for nr in 1..=MAX_BILD_ANHAENGE {
            let Cmd::Insert(_, marke) = entwurf.einfuegen(&zeile, bild) else {
                panic!("Bild {nr}")
            };
            zeile.push_str(&marke);
            assert!(entwurf.fehler.is_none());
            entwurf.abgleichen(&zeile, 0);
        }
        assert_eq!(
            entwurf.einfuegen(&zeile, || panic!("Limit muss vor dem Lesen greifen")),
            Cmd::Repaint
        );
        entwurf.abgleichen(&zeile, 1);
        assert!(entwurf.uebernehmen(&zeile).is_empty());
    }
}
