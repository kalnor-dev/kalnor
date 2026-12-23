//! Gemeinsame Text- und JSON-Ausgabe der Umgebungspruefung.

use serde::Serialize;

use crate::fehler::Fehler;

/// Bewertungsstatus eines einzelnen Pruefpunkts der Umgebungspruefung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    /// Pruefpunkt ist erfuellt.
    Ok,
    /// Optionaler oder nicht-kritischer Hinweis.
    Hinw,
    /// Pflichtbestandteil fehlt oder ist fehlerhaft.
    Fehlt,
    /// Plattformabhaengige Pruefung ist noch offen.
    #[cfg(windows)]
    Offen,
}

/// Einzelner Eintrag im Bericht von `kalnor env check`.
#[derive(Debug, Clone, Serialize)]
pub struct CheckPunkt {
    /// Bewertungsstatus des Pruefpunkts.
    pub status: CheckStatus,
    /// Kurzer Name des Pruefpunkts.
    pub name: String,
    /// Ergaenzende Detailmeldung.
    pub detail: String,
}

impl CheckPunkt {
    pub(super) fn ok(name: &str, detail: impl Into<String>) -> Self {
        Self {
            status: CheckStatus::Ok,
            name: name.to_owned(),
            detail: detail.into(),
        }
    }
    pub(super) fn hinw(name: &str, detail: impl Into<String>) -> Self {
        Self {
            status: CheckStatus::Hinw,
            name: name.to_owned(),
            detail: detail.into(),
        }
    }
    pub(super) fn fehlt(name: &str, detail: impl Into<String>) -> Self {
        Self {
            status: CheckStatus::Fehlt,
            name: name.to_owned(),
            detail: detail.into(),
        }
    }
    #[cfg(windows)]
    pub(super) fn offen(name: &str, detail: impl Into<String>) -> Self {
        Self {
            status: CheckStatus::Offen,
            name: name.to_owned(),
            detail: detail.into(),
        }
    }
}

pub(super) fn ausgeben(json_out: bool, punkte: &[CheckPunkt]) -> Result<i32, Fehler> {
    let hat_fehler = punkte.iter().any(|p| match p.status {
        CheckStatus::Fehlt => true,
        #[cfg(windows)]
        CheckStatus::Offen => true,
        CheckStatus::Ok | CheckStatus::Hinw => false,
    });

    if json_out {
        let out = serde_json::to_string_pretty(&serde_json::json!({
            "ok": !hat_fehler,
            "checks": punkte,
        }))
        .map_err(|e| Fehler::Bedienung(format!("JSON-Ausgabe: {e}")))?;
        println!("{out}");
    } else {
        for p in punkte {
            let tag = match p.status {
                CheckStatus::Ok => "ok  ",
                CheckStatus::Hinw => "hinw",
                CheckStatus::Fehlt => "FEHLT",
                #[cfg(windows)]
                CheckStatus::Offen => "OFFEN",
            };
            println!("[{tag}] {:<24} {}", p.name, p.detail);
        }
    }
    Ok(i32::from(hat_fehler))
}
