//! Fensterdaten aus KWin.

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Fenster {
    pub uuid: String,
    /// `resourceClass` (Wayland: app_id).
    pub klasse: String,
    /// `desktopFileName`.
    #[serde(default)]
    pub desktop: String,
    pub titel: String,
    pub x: f64,
    pub y: f64,
    pub b: f64,
    pub h: f64,
    pub aktiv: bool,
    #[serde(default)]
    pub minimiert: bool,
    /// Prozesskennung des Fensters (KWin `pid`); 0 = unbekannt.
    #[serde(default)]
    pub pid: u32,
}

impl Fenster {
    /// Alle App-Kennungen des Fensters (klein geschrieben, ohne Leere).
    #[must_use]
    pub fn app_ids(&self) -> Vec<String> {
        [&self.klasse, &self.desktop]
            .into_iter()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// Hat das Fenster genau diese (kleingeschriebene) App-Kennung?
    #[must_use]
    pub fn hat_app_id(&self, id: &str) -> bool {
        self.app_ids().iter().any(|a| a == id)
    }
}

/// Fenstertitel sind nicht vertrauenswuerdig: ohne Steuerzeichen, gekuerzt.
#[must_use]
pub fn titel_bereinigt(titel: &str) -> String {
    titel
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(120)
        .collect()
}
