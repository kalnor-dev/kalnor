//! Fensterdaten aus KWin.

use serde::Deserialize;

/// Metadaten eines einzelnen Desktop-Fensters.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Fenster {
    /// Eindeutige Fensterkennung des Backends.
    pub uuid: String,
    /// `resourceClass` (Wayland: app_id).
    pub klasse: String,
    /// `desktopFileName`.
    #[serde(default)]
    pub desktop: String,
    /// Roher Fenstertitel (nicht vertrauenswuerdig; vor Ausgabe bereinigen).
    pub titel: String,
    /// Linke Kante des Fensters in Bildschirmkoordinaten.
    pub x: f64,
    /// Obere Kante des Fensters in Bildschirmkoordinaten.
    pub y: f64,
    /// Breite des Fensters.
    pub b: f64,
    /// Hoehe des Fensters.
    pub h: f64,
    /// Gibt an, ob das Fenster aktuell den Fokus haelt.
    pub aktiv: bool,
    /// Gibt an, ob das Fenster minimiert ist.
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
