//! Persistenter Eingabeverlauf für den vereinheitlichten `crossterm`-Composer
//! (0600, max. 1000 Einträge, ohne doppelte aufeinanderfolgende Zeilen).

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

const MAX_EINTRAEGE: usize = 1000;

/// Verwaltet Verlaufseinträge sowie die aktuelle Navigationsposition.
pub(super) struct VerlaufSpeicher {
    pfad: PathBuf,
    eintraege: Vec<String>,
    index: Option<usize>,
    entwurf_sicherung: String,
}

impl VerlaufSpeicher {
    pub(super) fn laden(pfad: PathBuf) -> Self {
        let mut eintraege = Vec::new();
        if let Ok(inhalt) = fs::read_to_string(&pfad) {
            for zeile in inhalt.lines() {
                // Skip rustyline header line (`#V2`) if present.
                if zeile == "#V2" || zeile.is_empty() {
                    continue;
                }
                let text = zeile.replace("\\n", "\n");
                if eintraege.last().map(String::as_str) != Some(text.as_str()) {
                    eintraege.push(text);
                }
            }
        }
        if eintraege.len() > MAX_EINTRAEGE {
            let ab = eintraege.len() - MAX_EINTRAEGE;
            eintraege.drain(..ab);
        }
        Self {
            pfad,
            eintraege,
            index: None,
            entwurf_sicherung: String::new(),
        }
    }

    pub(super) fn merken(&mut self, zeile: &str) {
        let text = zeile.trim_end_matches(['\r', '\n']);
        if text.trim().is_empty() {
            return;
        }
        if self.eintraege.last().map(String::as_str) != Some(text) {
            self.eintraege.push(text.to_owned());
            if self.eintraege.len() > MAX_EINTRAEGE {
                self.eintraege.remove(0);
            }
            let _ = self.speichern();
        }
        self.reset_navigation();
    }

    pub(super) fn reset_navigation(&mut self) {
        self.index = None;
        self.entwurf_sicherung.clear();
    }

    pub(super) fn zurueck(&mut self, aktuell: &str) -> Option<String> {
        if self.eintraege.is_empty() {
            return None;
        }
        let neu = match self.index {
            None => {
                self.entwurf_sicherung = aktuell.to_owned();
                self.eintraege.len() - 1
            }
            Some(0) => return None,
            Some(i) => i - 1,
        };
        self.index = Some(neu);
        self.eintraege.get(neu).cloned()
    }

    pub(super) fn vor(&mut self) -> Option<String> {
        let aktuell = self.index?;
        if aktuell + 1 < self.eintraege.len() {
            let neu = aktuell + 1;
            self.index = Some(neu);
            self.eintraege.get(neu).cloned()
        } else {
            self.index = None;
            Some(std::mem::take(&mut self.entwurf_sicherung))
        }
    }

    fn speichern(&self) -> std::io::Result<()> {
        if let Some(eltern) = Path::new(&self.pfad).parent() {
            let _ = fs::create_dir_all(eltern);
        }
        let mut datei = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.pfad)?;
        let _ = fs::set_permissions(&self.pfad, fs::Permissions::from_mode(0o600));
        for eintrag in &self.eintraege {
            let kodiert = eintrag.replace('\n', "\\n");
            writeln!(datei, "{kodiert}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_bewahrt_entwurf_und_dedupliziert() {
        let tmp = tempfile::tempdir().unwrap();
        let pfad = tmp.path().join("chat-history.txt");
        let mut sp = VerlaufSpeicher::laden(pfad.clone());
        sp.merken("first");
        sp.merken("first");
        sp.merken("second");
        assert_eq!(sp.zurueck("draft").as_deref(), Some("second"));
        assert_eq!(sp.zurueck("second").as_deref(), Some("first"));
        assert_eq!(sp.zurueck("first"), None);
        assert_eq!(sp.vor().as_deref(), Some("second"));
        assert_eq!(sp.vor().as_deref(), Some("draft"));
        assert_eq!(sp.vor(), None);

        let neu = VerlaufSpeicher::laden(pfad);
        assert_eq!(neu.eintraege, vec!["first", "second"]);
    }
}
