//! Session-Dateien des Provider-Adapters.
//!
//! Eine Unterhaltung bekommt eine Session-ID (`sess_` plus 32 Hex-Zeichen)
//! und wird nach jedem Lauf unter `KALNOR_DATA/sessions/<session>.json`
//! abgelegt (0600, Ordner 0700, atomar). Die Datei enthaelt nie Schluessel,
//! sondern nur Anbieter, Modell und den Nachrichtenverlauf.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fehler::ProviderFehler;

const SESSION_PRAEFIX: &str = "sess_";
const HEX_LAENGE: usize = 32;

/// Gespeicherter Nachrichtenverlauf einer Unterhaltung.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionVerlauf {
    /// Anbietername, der den Verlauf erzeugt hat.
    #[serde(rename = "provider", alias = "anbieter")]
    pub anbieter: String,
    /// Modell, mit dem der Verlauf erzeugt wurde.
    #[serde(rename = "model", alias = "modell")]
    pub modell: String,
    /// Alle an den Anbieter gesendeten Nachrichten.
    #[serde(rename = "messages", alias = "nachrichten")]
    pub nachrichten: Vec<Value>,
}

/// Erzeugt eine neue Session-ID aus `/dev/urandom`.
///
/// # Errors
///
/// Liefert `ProviderFehler::Io`, wenn `/dev/urandom` nicht geoeffnet oder
/// gelesen werden kann.
pub fn session_id_neu() -> Result<String, ProviderFehler> {
    let mut datei =
        File::open("/dev/urandom").map_err(|fehler| ProviderFehler::Io(fehler.to_string()))?;
    let mut bytes = [0_u8; HEX_LAENGE / 2];
    datei
        .read_exact(&mut bytes)
        .map_err(|fehler| ProviderFehler::Io(fehler.to_string()))?;
    let mut hex = String::with_capacity(HEX_LAENGE);
    for byte in bytes {
        hex.push_str(&format!("{byte:02x}"));
    }
    Ok(format!("{SESSION_PRAEFIX}{hex}"))
}

/// Prueft das Session-ID-Format strikt, bevor es in einen Dateinamen fliesst.
#[must_use]
pub fn session_id_gueltig(wert: &str) -> bool {
    let Some(hex) = wert.strip_prefix(SESSION_PRAEFIX) else {
        return false;
    };
    hex.len() == HEX_LAENGE
        && hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Ordner, in dem die Session-Dateien liegen.
#[must_use]
pub fn sitzungs_verzeichnis(daten_wurzel: &Path) -> PathBuf {
    daten_wurzel.join("sessions")
}

/// Dateipfad einer Session; lehnt ungueltige IDs ab, damit nie eine
/// ungepruefte Nutzereingabe zum Pfadbestandteil wird.
fn sitzungs_datei(verzeichnis: &Path, session: &str) -> Result<PathBuf, ProviderFehler> {
    if !session_id_gueltig(session) {
        return Err(ProviderFehler::Bedienung(format!(
            "ungültige Session-ID: {session}"
        )));
    }
    Ok(verzeichnis.join(format!("{session}.json")))
}

/// Laedt eine Session-Datei; eine unbekannte Session ist ein klarer Fehler.
///
/// # Errors
///
/// Liefert `ProviderFehler::Bedienung` bei ungueltiger ID, unbekannter Session
/// oder unlesbarem JSON sowie `ProviderFehler::Io` bei Lesefehlern.
pub fn sitzung_laden(verzeichnis: &Path, session: &str) -> Result<SessionVerlauf, ProviderFehler> {
    let pfad = sitzungs_datei(verzeichnis, session)?;
    let text = match fs::read_to_string(&pfad) {
        Ok(text) => text,
        Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => {
            return Err(ProviderFehler::Bedienung(format!(
                "Session {session} unbekannt"
            )));
        }
        Err(fehler) => return Err(ProviderFehler::Io(fehler.to_string())),
    };
    serde_json::from_str(&text).map_err(|fehler| {
        ProviderFehler::Bedienung(format!("Session {session} nicht lesbar: {fehler}"))
    })
}

/// Speichert eine Session atomar: erst eine Temp-Datei, dann `rename`.
///
/// # Errors
///
/// Liefert `ProviderFehler::Bedienung` bei ungueltiger ID oder
/// `ProviderFehler::Io` beim Anlegen, Schützen, Schreiben oder Umbenennen.
pub fn sitzung_speichern(
    verzeichnis: &Path,
    session: &str,
    verlauf: &SessionVerlauf,
) -> Result<(), ProviderFehler> {
    let pfad = sitzungs_datei(verzeichnis, session)?;
    fs::create_dir_all(verzeichnis).map_err(|fehler| ProviderFehler::Io(fehler.to_string()))?;
    if let Err(fehler) = fs::set_permissions(verzeichnis, fs::Permissions::from_mode(0o700)) {
        return Err(ProviderFehler::Io(format!(
            "Rechte 0700 für {} nicht gesetzt: {fehler}",
            verzeichnis.display()
        )));
    }
    let tmp = verzeichnis.join(format!(".{session}.tmp"));
    let bereinigt = SessionVerlauf {
        anbieter: verlauf.anbieter.clone(),
        modell: verlauf.modell.clone(),
        nachrichten: verlauf
            .nachrichten
            .iter()
            .map(crate::rohstrom::maskiere_bilder_wert)
            .collect(),
    };
    let text = serde_json::to_string(&bereinigt)?;
    {
        let mut datei =
            File::create(&tmp).map_err(|fehler| ProviderFehler::Io(fehler.to_string()))?;
        datei
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|fehler| ProviderFehler::Io(fehler.to_string()))?;
        datei
            .write_all(text.as_bytes())
            .map_err(|fehler| ProviderFehler::Io(fehler.to_string()))?;
        datei
            .sync_all()
            .map_err(|fehler| ProviderFehler::Io(fehler.to_string()))?;
    }
    fs::rename(&tmp, &pfad).map_err(|fehler| ProviderFehler::Io(fehler.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::SessionVerlauf;

    #[test]
    fn alte_felder_werden_gelesen_neue_geschrieben() {
        let verlauf: SessionVerlauf =
            serde_json::from_str(r#"{"anbieter":"lokal","modell":"m","nachrichten":[]}"#).unwrap();
        let wert = serde_json::to_value(verlauf).unwrap();
        assert_eq!(wert["provider"], "lokal");
        assert_eq!(wert["model"], "m");
        assert!(wert.get("messages").is_some());
        assert!(wert.get("anbieter").is_none());
    }
}
