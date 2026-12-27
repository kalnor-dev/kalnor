//! Zstd-komprimierter Rohstrom in einem eigenen Verzeichnis.
//!
//! stdout und stderr landen bytegenau in getrennten Dateien
//! `<run_id>.stdout.zst` und `<run_id>.stderr.zst`.
//!
//! Geheimnisse (Schluesselwerte, Muster) werden zeilenweise vor dem Schreiben
//! geschwaerzt; ohne Treffer und bei ungueltigem UTF-8 bleiben die Bytes
//! unveraendert (gueltige UTF-8-Abschnitte werden einzeln gefiltert). Ein
//! Privatschluessel-Block bleibt ueber Zeilen im Filterzustand. Ueberlange
//! Zeilen werden in Bloecken gefiltert.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};

use zstd::stream::write::Encoder;

use crate::fehler::RohstromFehler;
use crate::typen::Kanal;
use kalnor_protocol::RunId;

const ENDUNG_STDOUT: &str = ".stdout.zst";
const ENDUNG_STDERR: &str = ".stderr.zst";

/// Schreibt gelesene Bytes zstd-komprimiert in eine Datei.
pub struct Rohstrom {
    encoder: Encoder<'static, File>,
    /// Noch unvollstaendige letzte Zeile.
    rest: Vec<u8>,
    /// Filterzustand (offener Privatschluessel-Block) ueber alle Schreibaufrufe.
    filter: kalnor_security::StromFilter,
}

/// Laenge, ab der eine Zeile ohne Zeilenende in Bloecken gefiltert wird.
const ZEILE_MAX: usize = 1024 * 1024;

impl Rohstrom {
    /// Oeffnet oder ersetzt die Rohstromdatei fuer eine Lauf-ID und einen Kanal.
    ///
    /// # Errors
    ///
    /// Liefert `RohstromFehler`, wenn Verzeichnis, Datei oder zstd-Encoder nicht
    /// erstellt werden koennen.
    pub fn oeffnen(
        verzeichnis: &Path,
        run_id: &RunId,
        kanal: Kanal,
    ) -> Result<Rohstrom, RohstromFehler> {
        fs::create_dir_all(verzeichnis)?;
        let pfad = rohstrom_pfad(verzeichnis, run_id, kanal);
        let datei = File::create(pfad)?;
        let encoder = Encoder::new(datei, 3)?;
        Ok(Rohstrom {
            encoder,
            rest: Vec::new(),
            filter: kalnor_security::StromFilter::neu(),
        })
    }

    /// Haengt gelesene Bytes nach der Geheimnisfilterung an.
    ///
    /// # Errors
    ///
    /// Liefert `RohstromFehler`, wenn das Schreiben in den zstd-Encoder fehlschlaegt.
    pub fn schreiben(&mut self, inhalt: &[u8]) -> Result<(), RohstromFehler> {
        self.rest.extend_from_slice(inhalt);
        if let Some(ende) = self.rest.iter().rposition(|b| *b == b'\n') {
            let vollstaendig: Vec<u8> = self.rest.drain(..=ende).collect();
            self.encoder.write_all(&self.filter.bytes(&vollstaendig))?;
        }
        if self.rest.len() > ZEILE_MAX {
            self.encoder
                .write_all(&self.filter.offener_block(&mut self.rest))?;
        }
        Ok(())
    }

    /// Schliesst den Kompressor ab und leert alle Puffer.
    ///
    /// # Errors
    ///
    /// Liefert `RohstromFehler`, wenn Restbytes nicht geschrieben oder der
    /// zstd-Encoder nicht sauber abgeschlossen werden kann.
    pub fn abschliessen(mut self) -> Result<(), RohstromFehler> {
        if !self.rest.is_empty() {
            let block = std::mem::take(&mut self.rest);
            self.encoder.write_all(&self.filter.bytes(&block))?;
        }
        self.encoder.finish().map(|_datei| ())?;
        Ok(())
    }
}

/// Haelt den Rohstrom und schliesst ihn garantiert ab, auch bei Abbruch.
pub struct RohstromWache {
    inner: Option<Rohstrom>,
}

impl RohstromWache {
    /// Oeffnet den Rohstrom fuer eine Lauf-ID und einen Kanal.
    ///
    /// # Errors
    ///
    /// Liefert `RohstromFehler`, wenn der zugrundeliegende `Rohstrom` nicht
    /// geoeffnet werden kann.
    pub fn oeffnen(
        verzeichnis: &Path,
        run_id: &RunId,
        kanal: Kanal,
    ) -> Result<RohstromWache, RohstromFehler> {
        let rohstrom = Rohstrom::oeffnen(verzeichnis, run_id, kanal)?;
        Ok(RohstromWache {
            inner: Some(rohstrom),
        })
    }

    /// Schreibt gelesene Bytes, falls der Rohstrom geoeffnet ist.
    ///
    /// # Errors
    ///
    /// Liefert `RohstromFehler`, wenn das Schreiben fehlschlaegt.
    pub fn schreiben(&mut self, inhalt: &[u8]) -> Result<(), RohstromFehler> {
        match &mut self.inner {
            Some(rohstrom) => rohstrom.schreiben(inhalt),
            None => Ok(()),
        }
    }

    /// Schliesst den Rohstrom genau einmal ab.
    ///
    /// # Errors
    ///
    /// Liefert `RohstromFehler`, wenn das Abschliessen fehlschlaegt.
    pub fn abschliessen(&mut self) -> Result<(), RohstromFehler> {
        match self.inner.take() {
            Some(rohstrom) => rohstrom.abschliessen(),
            None => Ok(()),
        }
    }
}

impl Drop for RohstromWache {
    fn drop(&mut self) {
        let _ = self.abschliessen();
    }
}

fn rohstrom_pfad(verzeichnis: &Path, run_id: &RunId, kanal: Kanal) -> std::path::PathBuf {
    let endung = match kanal {
        Kanal::Stdout => ENDUNG_STDOUT,
        Kanal::Stderr => ENDUNG_STDERR,
    };
    verzeichnis.join(format!("{run_id}{endung}"))
}

/// Loescht nur eigene Rohstromdateien in `verzeichnis`, die aelter als `frist` sind.
///
/// # Errors
///
/// Liefert `RohstromFehler`, wenn das Verzeichnis nicht gelesen oder eine
/// abgelaufene Rohstromdatei nicht geloescht werden kann.
pub fn rohstrom_aufraeumen(verzeichnis: &Path, frist: Duration) -> Result<usize, RohstromFehler> {
    let grenze = SystemTime::now()
        .checked_sub(frist)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let eintraege = fs::read_dir(verzeichnis)?;
    let mut geloescht = 0usize;
    for eintrag in eintraege {
        let Ok(eintrag) = eintrag else {
            continue;
        };
        let pfad = eintrag.path();
        if !ist_eigene_datei(&pfad) {
            continue;
        }
        let Ok(metadaten) = fs::metadata(&pfad) else {
            continue;
        };
        if !metadaten.is_file() {
            continue;
        }
        let Ok(geaendert) = metadaten.modified() else {
            continue;
        };
        if geaendert < grenze {
            fs::remove_file(&pfad)?;
            geloescht += 1;
        }
    }
    Ok(geloescht)
}

fn ist_eigene_datei(pfad: &Path) -> bool {
    let Some(name) = pfad.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    for endung in [ENDUNG_STDOUT, ENDUNG_STDERR] {
        if let Some(run_id) = name.strip_suffix(endung)
            && RunId::parse(run_id).is_ok()
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn lesen(pfad: &Path) -> Vec<u8> {
        let mut aus = Vec::new();
        zstd::stream::read::Decoder::new(File::open(pfad).unwrap())
            .unwrap()
            .read_to_end(&mut aus)
            .unwrap();
        aus
    }

    #[test]
    fn rohstrom_schwaerzt_geheimnisse_auch_ueber_blockgrenzen() {
        let temp = tempfile::tempdir().unwrap();
        let run_id = RunId::parse("run_0123456789abcdef0123456789abcdef").unwrap();
        let schluessel = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
        let mut roh = Rohstrom::oeffnen(temp.path(), &run_id, Kanal::Stdout).unwrap();
        let (a, b) = schluessel.split_at(10);
        roh.schreiben(format!("eins\nzwei {a}").as_bytes()).unwrap();
        roh.schreiben(format!("{b} ende\ndrei ohne Zeilenende {schluessel}").as_bytes())
            .unwrap();
        roh.abschliessen().unwrap();
        let text =
            String::from_utf8(lesen(&rohstrom_pfad(temp.path(), &run_id, Kanal::Stdout))).unwrap();
        assert!(!text.contains("aB3xQ9zT"), "{text}");
        assert_eq!(text.matches("[geschwärzt:anthropic-schluessel]").count(), 2);
        assert!(text.starts_with("eins\nzwei "));
    }

    #[test]
    fn rohstrom_filtert_spaet_registrierte_schluessel_in_beiden_kanaelen() {
        let temp = tempfile::tempdir().unwrap();
        let run_id = RunId::neu().unwrap();
        let kanaele = [Kanal::Stdout, Kanal::Stderr];
        let mut stroeme = kanaele.map(|k| Rohstrom::oeffnen(temp.path(), &run_id, k).unwrap());
        let wert = "Qx-743";
        for roh in &mut stroeme {
            roh.schreiben(b"vorher\nQx-").unwrap();
        }
        kalnor_security::aktiven_schluessel_merken("TEST_AKTIV", wert);
        for (kanal, mut roh) in kanaele.into_iter().zip(stroeme) {
            roh.schreiben(b"743\nnachher ").unwrap();
            roh.schreiben(wert.as_bytes()).unwrap();
            roh.abschliessen().unwrap();
            let aus = lesen(&rohstrom_pfad(temp.path(), &run_id, kanal));
            assert_eq!(
                String::from_utf8(aus).unwrap(),
                "vorher\n[geschwärzt:TEST_AKTIV]\nnachher [geschwärzt:TEST_AKTIV]"
            );
        }
    }

    #[test]
    fn rohstrom_ohne_treffer_und_binaer_bleibt_bytegenau() {
        let temp = tempfile::tempdir().unwrap();
        let run_id = RunId::parse("run_0123456789abcdef0123456789abcdee").unwrap();
        let inhalt: &[u8] = b"normal\n\xff\xfe binaer\nletzte zeile";
        let mut roh = Rohstrom::oeffnen(temp.path(), &run_id, Kanal::Stderr).unwrap();
        roh.schreiben(inhalt).unwrap();
        roh.abschliessen().unwrap();
        assert_eq!(
            lesen(&rohstrom_pfad(temp.path(), &run_id, Kanal::Stderr)),
            inhalt
        );
    }

    fn roh_lesen(inhalt: &[&[u8]], id: &str) -> Vec<u8> {
        let temp = tempfile::tempdir().unwrap();
        let run_id = RunId::parse(id).unwrap();
        let mut roh = Rohstrom::oeffnen(temp.path(), &run_id, Kanal::Stdout).unwrap();
        for teil in inhalt {
            roh.schreiben(teil).unwrap();
        }
        roh.abschliessen().unwrap();
        lesen(&rohstrom_pfad(temp.path(), &run_id, Kanal::Stdout))
    }

    #[test]
    fn rohstrom_escapte_json_zeilen_pem_zustand_und_utf8() {
        let k = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
        // Escapte Zeilenenden als Wortgrenze.
        let json = format!("{{\"t\":\"zeile\\n{k}\\nende\"}}\n");
        let aus = roh_lesen(&[json.as_bytes()], "run_0123456789abcdef0123456789abcd01");
        assert!(!String::from_utf8_lossy(&aus).contains("aB3xQ9zT"));
        // PEM ueber mehrere schreiben()-Aufrufe.
        let aus = roh_lesen(
            &[
                b"-----BEGIN RSA PRIVATE KEY-----\n",
                b"MIIEowIBAAKCAQEA1234abcd\n",
                b"-----END RSA PRIVATE KEY-----\nnormal\n",
            ],
            "run_0123456789abcdef0123456789abcd02",
        );
        let text = String::from_utf8(aus).unwrap();
        assert!(
            !text.contains("MIIEow") && text.ends_with("normal\n"),
            "{text}"
        );
        // Ungueltiges UTF-8 verhindert die Filterung der gueltigen Teile nicht.
        let mut mix = format!("{k} ").into_bytes();
        mix.extend_from_slice(b"\xff");
        mix.extend_from_slice(format!(" {k}\n").as_bytes());
        let aus = roh_lesen(&[&mix], "run_0123456789abcdef0123456789abcd03");
        assert!(!String::from_utf8_lossy(&aus).contains("aB3xQ9zT"));
        assert!(aus.contains(&0xff));
    }

    #[test]
    fn ueberlange_zeile_haelt_schluesselanfang_und_halbes_utf8_zeichen() {
        let wert = "Qx-übQx-";
        kalnor_security::aktiven_schluessel_merken("TEST_GRENZE", wert);
        let mut anfang = vec![b'a'; ZEILE_MAX];
        anfang.push(0xff);
        let mut block = anfang.clone();
        block.extend_from_slice(&wert.as_bytes()[..4]);
        let aus = roh_lesen(
            &[&block, &wert.as_bytes()[4..], b"\n"],
            "run_0123456789abcdef0123456789abcd05",
        );
        anfang.extend_from_slice("[geschwärzt:TEST_GRENZE]\n".as_bytes());
        assert!(aus == anfang);
    }

    #[test]
    fn rohstrom_schnitt_bei_zeile_max_nie_mitten_im_zeichen() {
        let mut gross = "a".repeat(ZEILE_MAX - 1).into_bytes();
        gross.extend_from_slice("äöü".as_bytes());
        let aus = roh_lesen(
            &[&gross[..ZEILE_MAX], &gross[ZEILE_MAX..]],
            "run_0123456789abcdef0123456789abcd04",
        );
        assert_eq!(aus, gross);
    }
}
