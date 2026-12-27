//! Protokoll zwischen Kalnor-Prozess und Werkzeug-Kind.
//!
//! Beide Seiten sprechen JSON-Zeilen: eine Anfrage je Zeile auf stdin, eine
//! Antwort je Zeile auf stdout.

use serde::{Deserialize, Serialize};

/// Versteckter Modus des kalnor-Binarys; wird vor jeder anderen
/// Initialisierung erkannt.
pub const WERKZEUG_MARKER: &str = "__kalnor_tool__";

/// Versteckter Modus des kalnor-Binarys mit Schreibwerkzeugen.
pub const WERKZEUG_MARKER_SCHREIBEN: &str = "__kalnor_tool_write__";

/// Versteckter Modus des kalnor-Binarys mit Schreib- und Ausfuehr-Werkzeugen.
pub const WERKZEUG_MARKER_AUSFUEHREN: &str = "__kalnor_tool_exec__";

/// Verstecktes Diagnose-Werkzeug des Sandbox-Kinds: meldet die sichtbaren
/// Netz-Schnittstellen aus `/proc/net/dev`. Nur fuer Integrationstests, nicht
/// in den Werkzeug-Definitionen der API sichtbar.
pub const DIAGNOSE_NETZ: &str = "__kalnor_network_diagnostic__";

/// Groesse, auf die eine Werkzeug-Antwort gekuerzt wird (256 KiB).
pub const ANTWORT_GRENZE: usize = 256 * 1024;

/// Obergrenze fuer eine Antwortzeile des Kinds im Eltern-Prozess (300 KiB).
/// Laengere Zeilen, ungueltiges JSON oder eine unpassende Antwort beenden das
/// Kind und den Lauf.
pub const ZEILE_GRENZE: usize = 300 * 1024;

/// Zielgroesse der serialisierten Antwortzeile im Kind; bleibt unter
/// `ZEILE_GRENZE`, auch wenn JSON-Escapes den Inhalt aufblaehen.
pub const ZEILE_ZIEL: usize = 280 * 1024;

/// Standardfrist von `befehl_ausfuehren` in Sekunden.
pub const BEFEHL_TIMEOUT_STANDARD_S: u64 = 120;

/// Hoechste Frist von `befehl_ausfuehren` in Sekunden.
pub const BEFEHL_TIMEOUT_MAX_S: u64 = 900;

/// Reserve in Sekunden, die der Eltern-Prozess ueber die Frist des Befehls
/// hinaus auf die Antwort des Kinds wartet.
pub const ANTWORT_RESERVE_S: u64 = 15;

/// Wirksame Frist eines Befehls in Sekunden (Standard 120, 1 bis 900).
#[must_use]
pub fn befehl_timeout_s(angefordert: Option<u64>) -> u64 {
    angefordert
        .unwrap_or(BEFEHL_TIMEOUT_STANDARD_S)
        .clamp(1, BEFEHL_TIMEOUT_MAX_S)
}

/// Obergrenze fuer den Inhalt des Schreibwerkzeugs (1 MiB).
pub const INHALT_GRENZE: usize = 1024 * 1024;

/// Standard-Zeilenanzahl fuer `read_file` ohne explizites `limit`.
pub const STANDARD_LESE_ZEILEN: u64 = 250;

/// Hoechstzahl Zeilen pro `read_file`-Aufruf.
pub const MAX_LESE_ZEILEN: u64 = 2000;

/// Eine Anfrage an ein einzelnes Werkzeug.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WerkzeugAnfrage {
    /// Laufende Nummer der Anfrage; das Kind antwortet mit derselben Nummer.
    #[serde(default)]
    pub id: u64,
    /// Name des auszufuehrenden Werkzeugs.
    #[serde(rename = "tool")]
    pub werkzeug: String,
    /// Pfad relativ zum Arbeitsverzeichnis.
    #[serde(rename = "path")]
    pub pfad: String,
    /// Suchmuster fuer `suchen`.
    #[serde(default)]
    #[serde(rename = "pattern")]
    pub muster: Option<String>,
    /// Zu ueberspringende Zeilen fuer `datei_lesen`.
    #[serde(default)]
    pub offset: Option<u64>,
    /// Hoechstzahl Zeilen fuer `datei_lesen`.
    #[serde(default)]
    pub limit: Option<u64>,
    /// Neuer Dateiinhalt fuer `datei_schreiben`.
    #[serde(default)]
    #[serde(rename = "content")]
    pub inhalt: Option<String>,
    /// Alter Text fuer `datei_ersetzen`.
    #[serde(default)]
    #[serde(rename = "old")]
    pub alt: Option<String>,
    /// Neuer Text fuer `datei_ersetzen`.
    #[serde(default)]
    #[serde(rename = "new")]
    pub neu: Option<String>,
    /// Auszufuehrender Befehl fuer `befehl_ausfuehren`.
    #[serde(default)]
    #[serde(rename = "command")]
    pub befehl: Option<String>,
    /// Frist in Sekunden fuer `befehl_ausfuehren`.
    #[serde(default)]
    pub timeout_s: Option<u64>,
    /// Zeilennummern (`{nr:>4} | {zeile}`) fuer `read_file`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_numbers: Option<bool>,
    /// Gross-/Kleinschreibung ignorieren fuer `search`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_insensitive: Option<bool>,
    /// Regulaeren Ausdruck fuer `search` aktivieren (Standard false).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regex: Option<bool>,
    /// Optionaler Dateipfad-Glob fuer `search` und `find_files`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_glob: Option<String>,
    /// Maximales Zeichenbudget fuer `repo_map` (Standard 12288).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<u64>,
    /// Maximale Verzeichnistiefe fuer `repo_map` (Standard 12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u64>,
    /// Lesewerkzeuge duerfen typische Geheimnisdateien liefern
    /// (`--allow-secret-files`); gesetzt nur vom Eltern-Prozess.
    #[serde(
        default,
        rename = "allow_secret_files",
        skip_serializing_if = "is_false"
    )]
    pub geheimnisdateien_frei: bool,
}

fn is_false(wert: &bool) -> bool {
    !*wert
}

/// Antwort eines Werkzeugs; eine Zeile auf stdout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WerkzeugAntwort {
    /// Nummer der beantworteten Anfrage.
    #[serde(default)]
    pub id: u64,
    /// Ob die Werkzeugausfuehrung erfolgreich war.
    pub ok: bool,
    /// Ausgabentext oder Fehlermeldung des Werkzeugs.
    #[serde(rename = "content")]
    pub inhalt: String,
    /// `true`, wenn `inhalt` wegen der Groessengrenze gekuerzt wurde.
    #[serde(rename = "truncated")]
    pub gekuerzt: bool,
    /// Optionaler Hinweis zur Kuerzung oder Weiterbearbeitung.
    #[serde(rename = "hint")]
    pub hinweis: Option<String>,
    /// Exit-Code fuer das Ledger bei einem Fehler-Ergebnis mit eigener Zahl
    /// (Fristablauf eines Befehls: 124); sonst nicht gesetzt.
    #[serde(default)]
    pub exit_code: Option<i64>,
}

impl WerkzeugAntwort {
    /// Erfolgreiche Antwort.
    #[must_use]
    pub fn erfolg(inhalt: String) -> WerkzeugAntwort {
        WerkzeugAntwort {
            id: 0,
            ok: true,
            inhalt,
            gekuerzt: false,
            hinweis: None,
            exit_code: None,
        }
    }

    /// Fehlgeschlagene Antwort.
    #[must_use]
    pub fn fehler(text: impl Into<String>) -> WerkzeugAntwort {
        WerkzeugAntwort {
            id: 0,
            ok: false,
            inhalt: text.into(),
            gekuerzt: false,
            hinweis: None,
            exit_code: None,
        }
    }

    /// Serialisiert die Antwort als eine Zeile (ohne Zeilenumbruch) und kuerzt
    /// den Inhalt, bis die Zeile hoechstens `ZEILE_ZIEL` Bytes lang ist. JSON-
    /// Escapes koennen den Inhalt bis auf das Sechsfache aufblaehen; ohne diese
    /// Kuerzung wuerde der Eltern-Prozess eine rechtmaessige Antwort als
    /// Protokollverletzung ablehnen.
    ///
    /// # Errors
    ///
    /// Liefert `serde_json::Error`, wenn die Antwort nicht serialisiert werden
    /// kann.
    pub fn als_zeile(&mut self) -> serde_json::Result<String> {
        loop {
            let zeile = serde_json::to_string(self)?;
            if zeile.len() <= ZEILE_ZIEL || self.inhalt.is_empty() {
                return Ok(zeile);
            }
            // Verhaeltnis der Aufblaehung grob schaetzen, dann mit Sicherheitsabschlag kuerzen.
            let behalten = self.inhalt.len().saturating_mul(ZEILE_ZIEL) / zeile.len();
            let mut ende = (behalten / 10).saturating_mul(9).min(self.inhalt.len() - 1);
            while !self.inhalt.is_char_boundary(ende) {
                ende -= 1;
            }
            self.inhalt.truncate(ende);
            self.gekuerzt = true;
            self.hinweis = Some("Response was truncated".to_owned());
        }
    }

    /// Kuerzt den Inhalt auf `ANTWORT_GRENZE` Bytes und setzt einen Hinweis.
    pub fn begrenzen(&mut self) {
        if self.inhalt.len() <= ANTWORT_GRENZE {
            return;
        }
        let mut gekuerzt = self.inhalt.clone();
        let mut ende = ANTWORT_GRENZE;
        while !gekuerzt.is_char_boundary(ende) {
            ende -= 1;
        }
        gekuerzt.truncate(ende);
        self.inhalt = gekuerzt;
        self.gekuerzt = true;
        self.hinweis = Some("Response was truncated to 256 KiB".to_owned());
    }
}
