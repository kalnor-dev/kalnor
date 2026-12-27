//! `meta.json` der Arbeitskopie: lesen und atomar schreiben.

use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::fs::{self, File};
#[cfg(target_os = "linux")]
use std::io::Write;
#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
use crate::fehler::{ArbeitskopieFehler, io};

/// Feste Versionsnummer des `meta.json`-Formats.
pub const META_VERSION: u32 = 1;

/// Gespeicherte Metadaten einer Arbeitskopie.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Meta {
    /// Formatversion, derzeit immer `1`.
    pub version: u32,
    /// Session-ID der Unterhaltung.
    pub session_id: String,
    /// Kanonischer Arbeitsordner (Basis).
    #[serde(rename = "base", alias = "basis")]
    pub basis: String,
    /// Anlagezeitpunkt in Nanosekunden seit der UNIX-Epoche.
    #[serde(rename = "created_at", alias = "erstellt")]
    pub erstellt: i64,
    /// Zeitpunkt der letzten Uebernahme in Nanosekunden, oder `None`.
    #[serde(rename = "last_applied", alias = "letzte_uebernahme")]
    pub letzte_uebernahme: Option<i64>,
    /// Groesse und Inhalts-Hash der zuletzt uebernommenen Dateien (relativer
    /// Pfad -> Stempel); dient der Konflikterkennung zusaetzlich zur mtime.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[serde(rename = "files", alias = "dateien")]
    pub dateien: BTreeMap<String, DateiStempel>,
}

/// Groesse und SHA-256 einer zuletzt uebernommenen Datei.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DateiStempel {
    /// Groesse in Bytes.
    #[serde(rename = "size", alias = "groesse")]
    pub groesse: u64,
    /// SHA-256 des Inhalts, hexadezimal.
    pub sha256: String,
}

/// Obergrenze gemerkter Dateien in `meta.json`.
pub const MAX_STEMPEL: usize = 100_000;

/// Aktuelle Zeit in Nanosekunden seit der UNIX-Epoche.
pub fn jetzt_nanos() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|dauer| dauer.as_nanos() as i64)
        .unwrap_or(0)
}

/// Liest und prueft eine `meta.json`-Datei.
///
/// # Errors
///
/// Liefert [`ArbeitskopieFehler::Io`] bei Lesefehlern,
/// [`ArbeitskopieFehler::Json`] bei ungueltigem JSON oder
/// [`ArbeitskopieFehler::Bedienung`] bei abweichender `meta.json`-Version.
#[cfg(target_os = "linux")]
pub fn meta_laden(pfad: &Path) -> Result<Meta, ArbeitskopieFehler> {
    let text = fs::read_to_string(pfad).map_err(io)?;
    let meta: Meta = serde_json::from_str(&text)?;
    if meta.version != META_VERSION {
        return Err(ArbeitskopieFehler::Bedienung(format!(
            "meta.json has version {}, expected {}",
            meta.version, META_VERSION
        )));
    }
    Ok(meta)
}

/// Schreibt `meta.json` atomar mit Rechten 0600.
///
/// # Errors
///
/// Liefert [`ArbeitskopieFehler::Bedienung`], wenn `pfad` keinen Elternordner
/// hat, [`ArbeitskopieFehler::Json`] bei Serialisierungsfehlern oder
/// [`ArbeitskopieFehler::Io`] bei Datei- oder Umbenennungsfehlern.
#[cfg(target_os = "linux")]
pub fn meta_schreiben(pfad: &Path, meta: &Meta) -> Result<(), ArbeitskopieFehler> {
    let ordner = pfad.parent().ok_or_else(|| {
        ArbeitskopieFehler::Bedienung("meta.json has no parent directory".to_owned())
    })?;
    let tmp: PathBuf = ordner.join(".meta.json.tmp");
    let text = serde_json::to_string(meta)?;
    {
        let mut datei = File::create(&tmp).map_err(io)?;
        datei
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(io)?;
        datei.write_all(text.as_bytes()).map_err(io)?;
        datei.sync_all().map_err(io)?;
    }
    fs::rename(&tmp, pfad).map_err(io)
}

#[cfg(test)]
mod tests {
    use super::Meta;

    #[test]
    fn alte_felder_werden_gelesen_neue_geschrieben() {
        let meta: Meta = serde_json::from_str(
            r#"{"version":1,"session_id":"sess_a","basis":"/project","erstellt":1,"letzte_uebernahme":null,"dateien":{"a":{"groesse":2,"sha256":"abc"}}}"#,
        ).unwrap();
        let wert = serde_json::to_value(meta).unwrap();
        assert_eq!(wert["base"], "/project");
        assert_eq!(wert["files"]["a"]["size"], 2);
        assert!(wert.get("basis").is_none());
    }
}
