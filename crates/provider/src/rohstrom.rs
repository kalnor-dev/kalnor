//! Provider-Rohstrom: jede Anfrage und jede Antwort als JSON-Zeile,
//! zstd-komprimiert unter `roh/<run_id>.provider.zst`. Schluessel und
//! Authorization-Header werden nie geschrieben; Geheimnisse im Freitext
//! werden vor dem Schreiben geschwaerzt.

use std::fs::File;
use std::io::Write;
use std::path::Path;

use base64::Engine as _;
use kalnor_protocol::RunId;
use serde_json::Value;
use sha2::{Digest, Sha256};
use zstd::stream::write::Encoder;

use crate::fehler::ProviderFehler;

/// Ersetzt Base64-Daten-URIs (`data:<mime>;base64,<b64>`) rekursiv durch kompakte
/// Kennungen `[bild:<mime>,<len>B,sha256:<8hex>]`, damit Rohstrom und Sessions schlank bleiben.
pub(crate) fn maskiere_bilder_wert(wert: &Value) -> Value {
    match wert {
        Value::String(text) => {
            Value::String(maskiere_data_uri(text).unwrap_or_else(|| text.clone()))
        }
        Value::Array(liste) => Value::Array(liste.iter().map(maskiere_bilder_wert).collect()),
        Value::Object(felder) => Value::Object(
            felder
                .iter()
                .map(|(k, v)| (k.clone(), maskiere_bilder_wert(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn maskiere_data_uri(text: &str) -> Option<String> {
    let rest = text.strip_prefix("data:")?;
    let (mime, b64) = rest.split_once(";base64,")?;
    if mime.is_empty() || b64.is_empty() {
        return None;
    }
    let (len, digest) = match base64::engine::general_purpose::STANDARD.decode(b64) {
        Ok(daten) => (daten.len(), Sha256::digest(&daten)),
        Err(_) => (b64.len(), Sha256::digest(b64.as_bytes())),
    };
    let hex8 = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    Some(format!("[bild:{mime},{len}B,sha256:{hex8}]"))
}

/// Haelt den Rohstrom offen und schliesst ihn garantiert ab.
pub struct ProviderRohstrom {
    encoder: Option<Encoder<'static, File>>,
}

impl ProviderRohstrom {
    /// Oeffnet oder ersetzt die Rohstromdatei des Laufs.
    ///
    /// # Errors
    ///
    /// Liefert `ProviderFehler`, wenn Verzeichnis, Datei oder zstd-Encoder nicht
    /// angelegt werden koennen.
    pub fn oeffnen(verzeichnis: &Path, run_id: &RunId) -> Result<ProviderRohstrom, ProviderFehler> {
        std::fs::create_dir_all(verzeichnis)?;
        let pfad = verzeichnis.join(format!("{run_id}.provider.zst"));
        let datei = File::create(pfad)?;
        let encoder = Encoder::new(datei, 3)?;
        Ok(ProviderRohstrom {
            encoder: Some(encoder),
        })
    }

    /// Haengt eine JSON-Zeile an.
    ///
    /// # Errors
    ///
    /// Liefert `ProviderFehler`, wenn JSON-Serialisierung oder Schreiben
    /// fehlschlagen.
    pub fn zeile(&mut self, wert: &Value) -> Result<(), ProviderFehler> {
        // Persistenz-Filter: Der Rohstrom ist nur Protokoll, nie Modelleingabe.
        let maskiert = maskiere_bilder_wert(wert);
        let text = serde_json::to_string(&kalnor_security::filtern_wert(&maskiert))?;
        self.schreibe_zeile(&text)
    }

    fn schreibe_zeile(&mut self, text: &str) -> Result<(), ProviderFehler> {
        match &mut self.encoder {
            Some(encoder) => {
                encoder.write_all(text.as_bytes())?;
                encoder.write_all(b"\n")?;
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Schreibt den Kompressorpuffer auf die Platte (nach Diagnosezeilen eines Stroms, damit
    /// ein Absturz nicht den ganzen Strom kostet).
    ///
    /// # Errors
    ///
    /// Liefert `ProviderFehler`, wenn das Leeren des zstd-Encoders fehlschlaegt.
    pub fn leeren(&mut self) -> Result<(), ProviderFehler> {
        if let Some(encoder) = &mut self.encoder {
            encoder.flush()?;
        }
        Ok(())
    }

    /// Schliesst den Kompressor genau einmal ab.
    ///
    /// # Errors
    ///
    /// Liefert `ProviderFehler`, wenn der zstd-Encoder nicht sauber abgeschlossen
    /// werden kann.
    pub fn abschliessen(&mut self) -> Result<(), ProviderFehler> {
        match self.encoder.take() {
            Some(encoder) => {
                encoder.finish().map(|_datei| ())?;
                Ok(())
            }
            None => Ok(()),
        }
    }
}

impl Drop for ProviderRohstrom {
    fn drop(&mut self) {
        let _ = self.abschliessen();
    }
}
