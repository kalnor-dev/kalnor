//! Gemeinsame Offline-Spracheingabe. CLI und Web liefern dieselben begrenzten PCM-Daten.
//! Nur die lokale Konfiguration bestimmt Modell und Programm. Die Aufnahme und die Ausgabe
//! liegen in anonymen Dateien; sie gelangen weder in den Auftragsverlauf noch ins Log.

use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// 60 Sekunden Mono, 16 kHz, je zwei Bytes little-endian PCM.
pub const MAX_PCM_BYTES: usize = 60 * 16_000 * 2;
/// RIFF/WAVE mit begrenztem Platz für optionale Metadaten.
pub const MAX_WAV_BYTES: usize = MAX_PCM_BYTES + 4096;
const MAX_TEXT: u64 = 32 * 1024;
const MODELL: &str = "ggml-base-q5_1.bin";
const FRIST: Duration = Duration::from_secs(120);
const PCM_FORMAT: [u8; 16] = [1, 0, 1, 0, 128, 62, 0, 0, 0, 125, 0, 0, 2, 0, 16, 0];
static BELEGT: AtomicBool = AtomicBool::new(false);

/// Fehler ohne Aufnahmeinhalt, Modellpfad oder Prozessausgabe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sprachfehler {
    /// Die Eingabedatei entspricht nicht 16-kHz-Mono-PCM16-WAV.
    Format,
    /// Die Aufnahme überschreitet die 60-Sekunden- oder Dateigrößengrenze.
    ZuGross,
    /// Eine andere Aufnahme wird gerade transkribiert.
    Belegt,
    /// Das lokale Sprachmodell wurde nicht gefunden.
    ModellFehlt,
    /// Das lokale Spracherkennungsprogramm wurde nicht gefunden.
    ProgrammFehlt,
    /// Die Spracherkennung hat das Zeitlimit überschritten.
    Frist,
    /// Die Spracheingabe wurde abgebrochen.
    Abbruch,
    /// Es wurde keine Sprache erkannt.
    KeineSprache,
    /// Die lokale Verarbeitung der Aufnahme ist fehlgeschlagen.
    Verarbeitung,
}

impl fmt::Display for Sprachfehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Format => "Recording must be a 16 kHz mono PCM16 WAV file.",
            Self::ZuGross => "Recording exceeds the 60-second limit or WAV file size.",
            Self::Belegt => "Another recording is currently being transcribed.",
            Self::ModellFehlt => "Local speech model is missing. Install the Kalnor package or set KALNOR_WHISPER_MODEL.",
            Self::ProgrammFehlt => "Local speech recognizer is missing. Install the Kalnor package or set KALNOR_WHISPER_BIN.",
            Self::Frist => "Local speech recognition timed out.",
            Self::Abbruch => "Voice input cancelled.",
            Self::KeineSprache => "No speech detected.",
            Self::Verarbeitung => "Local speech recognition could not process the recording.",
        })
    }
}

impl std::error::Error for Sprachfehler {}

fn pcm_pruefen(pcm: &[u8]) -> Result<(), Sprachfehler> {
    if pcm.len() > MAX_PCM_BYTES {
        return Err(Sprachfehler::ZuGross);
    }
    if pcm.is_empty() || !pcm.len().is_multiple_of(2) {
        return Err(Sprachfehler::Format);
    }
    Ok(())
}

/// Verpackt rohe Mono-Samples aus der lokalen Aufnahme als PCM16LE mit 16 kHz.
///
/// # Errors
/// Leere, ungerade oder überlange Aufnahmen werden abgelehnt.
pub fn wav_aus_pcm(pcm: &[u8]) -> Result<Vec<u8>, Sprachfehler> {
    pcm_pruefen(pcm)?;
    let len = pcm.len() as u32;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt \x10\0\0\0");
    wav.extend_from_slice(&PCM_FORMAT);
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&len.to_le_bytes());
    wav.extend_from_slice(pcm);
    Ok(wav)
}

fn laenge(feld: &[u8]) -> Result<usize, Sprachfehler> {
    let bytes = feld.try_into().map_err(|_| Sprachfehler::Format)?;
    Ok(u32::from_le_bytes(bytes) as usize)
}

/// Verifiziert RIFF-Länge, Format, Chunkgrenzen, Pad-Bytes und genau einen Samplebereich.
/// Nur die extrahierten Samples werden an den Decoder weitergereicht.
fn samples(wav: &[u8]) -> Result<&[u8], Sprachfehler> {
    if wav.len() > MAX_WAV_BYTES {
        return Err(Sprachfehler::ZuGross);
    }
    if wav.len() < 12
        || &wav[..4] != b"RIFF"
        || &wav[8..12] != b"WAVE"
        || laenge(&wav[4..8])? != wav.len() - 8
    {
        return Err(Sprachfehler::Format);
    }
    let mut rest = &wav[12..];
    let mut format = false;
    let mut pcm = None;
    while !rest.is_empty() {
        let (kopf, inhalt) = rest.split_at_checked(8).ok_or(Sprachfehler::Format)?;
        let n = laenge(&kopf[4..])?;
        let (chunk, danach) = inhalt.split_at_checked(n).ok_or(Sprachfehler::Format)?;
        match &kopf[..4] {
            b"fmt " if !format && chunk == PCM_FORMAT => format = true,
            b"data" if format && pcm.is_none() => {
                pcm_pruefen(chunk)?;
                pcm = Some(chunk);
            }
            b"fmt " | b"data" => return Err(Sprachfehler::Format),
            _ => {}
        }
        rest = danach.get((n % 2)..).ok_or(Sprachfehler::Format)?;
    }
    let pcm = pcm.ok_or(Sprachfehler::Format)?;
    if wav.len() - pcm.len() > 4096 {
        return Err(Sprachfehler::ZuGross);
    }
    Ok(pcm)
}

fn absolut_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

fn modell() -> Result<PathBuf, Sprachfehler> {
    if std::env::var_os("KALNOR_WHISPER_MODEL").is_some() {
        return absolut_env("KALNOR_WHISPER_MODEL")
            .filter(|p| p.is_file())
            .ok_or(Sprachfehler::ModellFehlt);
    }
    let nutzer = absolut_env("XDG_DATA_HOME")
        .or_else(|| absolut_env("HOME").map(|p| p.join(".local/share")));
    nutzer
        .map(|p| p.join("kalnor/models").join(MODELL))
        .filter(|p| p.is_file())
        .or_else(|| Some(Path::new("/usr/share/kalnor/voice").join(MODELL)).filter(|p| p.is_file()))
        .ok_or(Sprachfehler::ModellFehlt)
}

fn ausfuehrbar(pfad: &Path) -> bool {
    pfad.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn programm() -> Result<PathBuf, Sprachfehler> {
    if std::env::var_os("KALNOR_WHISPER_BIN").is_some() {
        return absolut_env("KALNOR_WHISPER_BIN")
            .filter(|p| ausfuehrbar(p))
            .ok_or(Sprachfehler::ProgrammFehlt);
    }
    let paket = PathBuf::from("/usr/lib/kalnor/whisper-cli");
    if ausfuehrbar(&paket) {
        return Ok(paket);
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("whisper-cli"))
        .find(|p| ausfuehrbar(p))
        .ok_or(Sprachfehler::ProgrammFehlt)
}

/// Checks whether the local `whisper.cpp` binary and speech model are available.
///
/// # Errors
/// Returns [`Sprachfehler::ProgrammFehlt`] or [`Sprachfehler::ModellFehlt`] when missing.
pub fn lokal_verfuegbar() -> Result<(), Sprachfehler> {
    programm()?;
    modell()?;
    Ok(())
}

/// Reserviert den CPU-Decoder pro Prozess. Der HTTP-Handler reserviert vor dem Einlesen
/// des Bodys, damit parallele Anfragen keine wartenden Aufnahmen ansammeln.
pub(crate) struct Diktat(());

impl Diktat {
    pub(crate) fn reservieren() -> Result<Self, Sprachfehler> {
        BELEGT
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map(|_| Self(()))
            .map_err(|_| Sprachfehler::Belegt)
    }

    pub(crate) fn lesen(
        self,
        wav: &[u8],
        abbruch: impl Fn() -> bool,
    ) -> Result<String, Sprachfehler> {
        let pcm = samples(wav)?;
        if abbruch() {
            return Err(Sprachfehler::Abbruch);
        }
        if pcm.iter().all(|&b| b == 0) {
            return Err(Sprachfehler::KeineSprache);
        }
        erkennen(pcm, &programm()?, &modell()?, FRIST, abbruch)
    }
}

impl Drop for Diktat {
    fn drop(&mut self) {
        BELEGT.store(false, Ordering::Release);
    }
}

/// Transkribiert WAV lokal zu bearbeitbarem Text.
///
/// # Errors
/// Bei ungültigem Audio, belegter CPU, fehlendem Backend oder Ablauf der Frist.
pub fn transkribieren(wav: &[u8]) -> Result<String, Sprachfehler> {
    transkribieren_mit_abbruch(wav, || false)
}

/// Wie [`transkribieren`], beendet bei Abbruch den Whisper-Prozess und verwirft den Text.
///
/// # Errors
/// Wie [`transkribieren`], zusätzlich [`Sprachfehler::Abbruch`].
pub fn transkribieren_mit_abbruch(
    wav: &[u8],
    abbruch: impl Fn() -> bool,
) -> Result<String, Sprachfehler> {
    Diktat::reservieren()?.lesen(wav, abbruch)
}

fn erkennen(
    pcm: &[u8],
    programm: &Path,
    modell: &Path,
    frist: Duration,
    abbruch: impl Fn() -> bool,
) -> Result<String, Sprachfehler> {
    let io_fehler = |_: std::io::Error| Sprachfehler::Verarbeitung;
    let mut audio = tempfile::tempfile().map_err(io_fehler)?;
    audio.write_all(&wav_aus_pcm(pcm)?).map_err(io_fehler)?;
    audio.rewind().map_err(io_fehler)?;
    let mut ausgabe = tempfile::tempfile().map_err(io_fehler)?;
    let mut cmd = crate::hilfsprozess::befehl(
        programm,
        &[
            "-ng", "-np", "-nt", "-otxt", "-of", "-", "-l", "auto", "-t", "4", "-f", "-", "-m",
        ],
        &Default::default(),
    );
    cmd.arg(modell)
        .stdin(audio)
        .stdout(ausgabe.try_clone().map_err(io_fehler)?)
        .stderr(Stdio::null());
    let mut gruppe =
        crate::hilfsprozess::Gruppe::starten(&mut cmd).map_err(|_| Sprachfehler::ProgrammFehlt)?;
    let ende = Instant::now() + frist;
    while !gruppe.ist_beendet() {
        if abbruch() {
            return Err(Sprachfehler::Abbruch);
        }
        if Instant::now() >= ende {
            return Err(Sprachfehler::Frist);
        }
        if ausgabe.metadata().map_err(io_fehler)?.len() > MAX_TEXT {
            return Err(Sprachfehler::Verarbeitung);
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    // Erst räumt Gruppe die Nachkommen auf und sammelt das Kind ein. wait() liest
    // anschließend seinen gespeicherten Exitstatus, ohne eine freigegebene PID zu signalisieren.
    gruppe.beenden();
    if !gruppe.kind().wait().map_err(io_fehler)?.success() {
        return Err(Sprachfehler::Verarbeitung);
    }
    text_lesen(&mut ausgabe)
}

fn text_lesen(ausgabe: &mut File) -> Result<String, Sprachfehler> {
    ausgabe.rewind().map_err(|_| Sprachfehler::Verarbeitung)?;
    let mut text = String::new();
    ausgabe
        .take(MAX_TEXT + 1)
        .read_to_string(&mut text)
        .map_err(|_| Sprachfehler::Verarbeitung)?;
    if text.len() as u64 > MAX_TEXT || text.chars().any(|c| c.is_control() && !c.is_whitespace()) {
        return Err(Sprachfehler::Verarbeitung);
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        Err(Sprachfehler::KeineSprache)
    } else {
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn wav_prueft_format_laengen_und_metadaten() {
        for n in [2, MAX_PCM_BYTES - 2, MAX_PCM_BYTES] {
            let pcm = vec![37; n];
            assert_eq!(samples(&wav_aus_pcm(&pcm).unwrap()).unwrap(), pcm);
        }
        assert_eq!(wav_aus_pcm(&[]), Err(Sprachfehler::Format));
        assert_eq!(wav_aus_pcm(&[1]), Err(Sprachfehler::Format));
        assert_eq!(
            wav_aus_pcm(&vec![1; MAX_PCM_BYTES + 2]),
            Err(Sprachfehler::ZuGross)
        );
        assert_eq!(
            samples(&vec![0; MAX_WAV_BYTES + 1]),
            Err(Sprachfehler::ZuGross)
        );

        let wav = wav_aus_pcm(&[23, 42]).unwrap();
        for pos in [0, 4, 8, 12, 16, 20, 22, 24, 28, 32, 34, 36, 40] {
            let mut defekt = wav.clone();
            defekt[pos] ^= 1;
            assert_eq!(samples(&defekt), Err(Sprachfehler::Format), "Byte {pos}");
        }
        for ende in 0..wav.len() {
            assert_eq!(samples(&wav[..ende]), Err(Sprachfehler::Format));
        }
        let mit_chunk = |zusatz: &[u8]| {
            let mut container = wav.clone();
            container.extend_from_slice(zusatz);
            let laenge = (container.len() - 8) as u32;
            container[4..8].copy_from_slice(&laenge.to_le_bytes());
            container
        };
        assert_eq!(
            samples(&mit_chunk(b"LIST\x03\0\0\0abc\0")),
            Ok([23, 42].as_slice())
        );
        for ende in [
            b"data\x02\0\0\0aa".as_slice(),
            b"LIST\x03\0\0\0abc",
            b"JUNK\xff\xff\xff\xff",
            &wav[12..36],
        ] {
            assert_eq!(samples(&mit_chunk(ende)), Err(Sprachfehler::Format));
        }
    }

    #[test]
    fn erkennung_begrenzt_ausgabe_und_laufzeit_und_raeumt_abbruch_auf() {
        let temp = tempfile::tempdir().unwrap();
        let programm = temp.path().join("whisper-cli");
        let erkennen_mit = |code: &str, frist, abbrechen| {
            fs::write(&programm, format!("#!/usr/bin/python3\n{code}\n")).unwrap();
            fs::set_permissions(&programm, fs::Permissions::from_mode(0o700)).unwrap();
            erkennen(
                &[23, 42],
                &programm,
                &temp.path().join("model.bin"),
                frist,
                || abbrechen,
            )
        };
        assert_eq!(erkennen_mit("import sys\nassert sys.stdin.buffer.read()[-2:] == bytes([23,42])\nprint('  Text\\n  Äpfel')", FRIST, false).unwrap(), "Text Äpfel");
        assert_eq!(
            erkennen_mit("print('x' * 32769)", FRIST, false),
            Err(Sprachfehler::Verarbeitung)
        );
        assert_eq!(
            erkennen_mit("print(chr(27))", FRIST, false),
            Err(Sprachfehler::Verarbeitung)
        );
        assert_eq!(
            erkennen_mit("print(' ')", FRIST, false),
            Err(Sprachfehler::KeineSprache)
        );
        assert_eq!(
            erkennen_mit("raise SystemExit(4)", FRIST, false),
            Err(Sprachfehler::Verarbeitung)
        );
        assert_eq!(
            erkennen_mit(
                "import time; time.sleep(20)",
                Duration::from_millis(100),
                false
            ),
            Err(Sprachfehler::Frist)
        );
        assert_eq!(
            erkennen_mit("import time; time.sleep(20)", FRIST, true),
            Err(Sprachfehler::Abbruch)
        );
    }

    #[test]
    fn nur_ein_diktat_gleichzeitig_und_stille_ohne_backend() {
        let platz = Diktat::reservieren().unwrap();
        assert_eq!(Diktat::reservieren().err(), Some(Sprachfehler::Belegt));
        assert_eq!(
            platz.lesen(&wav_aus_pcm(&[0, 0]).unwrap(), || false),
            Err(Sprachfehler::KeineSprache)
        );
        assert_eq!(
            transkribieren_mit_abbruch(&wav_aus_pcm(&[1, 2]).unwrap(), || true),
            Err(Sprachfehler::Abbruch)
        );
    }
}
