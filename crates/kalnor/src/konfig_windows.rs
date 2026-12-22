use std::path::PathBuf;

use crate::fehler::Fehler;

pub(crate) fn daten_verzeichnis() -> Result<PathBuf, Fehler> {
    if let Some(pfad) = std::env::var_os("KALNOR_DATA").filter(|s| !s.is_empty()) {
        let pfad = PathBuf::from(pfad);
        if pfad.is_absolute() {
            return Ok(pfad);
        }
        return Err(Fehler::Bedienung(
            "KALNOR_DATA muss absolut sein".to_owned(),
        ));
    }
    home()
        .map(|pfad| pfad.join(".local/state/kalnor"))
        .ok_or_else(|| Fehler::Bedienung("USERPROFILE nicht gesetzt".to_owned()))
}

pub fn konfig_verzeichnis() -> Option<PathBuf> {
    if let Some(pfad) = std::env::var_os("KALNOR_CONFIG").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(pfad));
    }
    home().map(|pfad| pfad.join(".config").join("kalnor"))
}

pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|pfad| pfad.is_absolute())
}
