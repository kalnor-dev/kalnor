//! Diktat für den Terminalentwurf. Erst die Taste öffnet die lokale PipeWire-Quelle.
//! Audio bleibt im Speicher. Aufnahme und Erkennung liefern ausschließlich Text
//! an den zugehörigen Entwurf und können keinen Auftrag oder Dialog bestätigen.

use crate::sprache::{MAX_PCM_BYTES, transkribieren_mit_abbruch, wav_aus_pcm};
use std::io::{self, Read};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(60);

/// Teilt die Aufnahme zwischen den Editoren. Beim Entwurfswechsel verwirft
/// `abbrechen` auch ein später eintreffendes Ergebnis der alten Erkennung.
#[derive(Clone, Default)]
pub(super) struct Diktat(Arc<Mutex<Phase>>);

#[derive(Default)]
enum Phase {
    #[default]
    Bereit,
    Aufnahme(PcmAufnahme),
    Erkennung(Erkennung),
    Fertig(Result<String, String>),
}

struct PcmAufnahme {
    kind: Child,
    leser: Option<JoinHandle<io::Result<Vec<u8>>>>,
    start: Instant,
}

impl PcmAufnahme {
    fn starten(mut befehl: Command) -> io::Result<Self> {
        let kind = befehl
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        let mut aufnahme = Self {
            kind,
            leser: None,
            start: Instant::now(),
        };
        let strom = aufnahme
            .kind
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("Aufnahmekanal fehlt"))?;
        aufnahme.leser = Some(
            thread::Builder::new()
                .name("diktat-aufnahme".into())
                .spawn(move || {
                    let mut bytes = Vec::new();
                    strom.take(MAX_PCM_BYTES as u64).read_to_end(&mut bytes)?;
                    Ok(bytes)
                })?,
        );
        Ok(aufnahme)
    }

    fn zustand(&mut self) -> io::Result<Option<ExitStatus>> {
        self.kind.try_wait()
    }

    fn am_limit(&self) -> bool {
        self.start.elapsed() >= LIMIT || self.leser.as_ref().is_some_and(|l| l.is_finished())
    }

    fn stoppen(&mut self) {
        let _ = self.kind.kill();
        let _ = self.kind.wait();
    }

    fn pcm(mut self, status: Option<ExitStatus>) -> Result<Vec<u8>, String> {
        self.stoppen();
        let daten = self
            .leser
            .take()
            .and_then(|l| l.join().ok())
            .and_then(Result::ok)
            .ok_or("Das Mikrofonsignal konnte nicht gelesen werden.")?;
        if status.is_some_and(|s| !s.success()) && daten.len() < MAX_PCM_BYTES {
            return Err(
                "PipeWire konnte das Mikrofon nicht aufnehmen. Prüfe Quelle und Berechtigung."
                    .into(),
            );
        }
        Ok(daten)
    }
}

impl Drop for PcmAufnahme {
    fn drop(&mut self) {
        self.stoppen();
    }
}

struct Erkennung {
    ergebnis: mpsc::Receiver<Result<String, String>>,
    abbruch: Arc<AtomicBool>,
}

impl Drop for Erkennung {
    fn drop(&mut self) {
        self.abbruch.store(true, Ordering::Release);
    }
}

impl Phase {
    fn erkennen(&mut self, status: Option<ExitStatus>) {
        let Phase::Aufnahme(aufnahme) = std::mem::take(self) else {
            return;
        };
        // Vor dem Decoderstart ist die Mikrofonquelle bereits geschlossen.
        let daten = match aufnahme
            .pcm(status)
            .and_then(|pcm| wav_aus_pcm(&pcm).map_err(|e| e.to_string()))
        {
            Ok(daten) => daten,
            Err(meldung) => {
                *self = Self::Fertig(Err(meldung));
                return;
            }
        };
        let (aus, ergebnis) = mpsc::channel();
        let abbruch = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&abbruch);
        *self = match thread::Builder::new()
            .name("diktat-erkennung".into())
            .spawn(move || {
                let text = transkribieren_mit_abbruch(&daten, || signal.load(Ordering::Acquire))
                    .map_err(|e| e.to_string());
                let _ = aus.send(text);
            }) {
            Ok(_) => Self::Erkennung(Erkennung { ergebnis, abbruch }),
            Err(_) => Self::Fertig(Err("Die Spracherkennung konnte nicht starten.".into())),
        };
    }

    fn abholen(&mut self) {
        match self {
            Self::Aufnahme(aufnahme) => match aufnahme.zustand() {
                Ok(status) if status.is_some() || aufnahme.am_limit() => self.erkennen(status),
                Err(_) => {
                    *self = Self::Fertig(Err("Die Mikrofonaufnahme wurde unterbrochen.".into()))
                }
                Ok(_) => {}
            },
            Self::Erkennung(lauf) => match lauf.ergebnis.try_recv() {
                Ok(text) => *self = Self::Fertig(text),
                Err(mpsc::TryRecvError::Disconnected) => {
                    *self = Self::Fertig(Err("Die Spracherkennung wurde unterbrochen.".into()));
                }
                Err(mpsc::TryRecvError::Empty) => {}
            },
            _ => {}
        }
    }
}

impl Diktat {
    /// Startet die Quelle oder beendet die Aufnahme und stößt die Erkennung an.
    pub(super) fn umschalten(&self) {
        let mut phase = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match *phase {
            Phase::Bereit => {
                let mut cmd = Command::new("pw-record");
                cmd.args(["--rate", "16000", "--channels", "1", "--format", "s16", "-"]);
                *phase = match PcmAufnahme::starten(cmd) {
                    Ok(aufnahme) => Phase::Aufnahme(aufnahme),
                    Err(_) => Phase::Fertig(Err("Mikrofon nicht verfügbar. Für die Terminalaufnahme wird pw-record benötigt.".into())),
                };
            }
            Phase::Aufnahme(ref mut aufnahme) => {
                let status = aufnahme.zustand().ok().flatten();
                phase.erkennen(status);
            }
            _ => {}
        }
    }

    /// Die Aufnahme ist sichtbar, solange die Quelle geöffnet ist.
    pub(super) fn status(&self) -> Option<String> {
        match *self.0.lock().unwrap_or_else(|e| e.into_inner()) {
            Phase::Aufnahme(_) => Some("Mikrofon an · F4 beenden · Esc verwerfen".into()),
            Phase::Erkennung(_) => Some("Sprache wird erkannt …".into()),
            _ => None,
        }
    }

    /// Liefert einen Abschluss höchstens einmal. Ohne explizites Stoppen endet
    /// die Aufnahme spätestens am Zeit- oder Stichprobenlimit des Editors.
    pub(super) fn ergebnis(&self) -> Option<Result<String, String>> {
        let mut phase = self.0.lock().unwrap_or_else(|e| e.into_inner());
        phase.abholen();
        if matches!(*phase, Phase::Fertig(_))
            && let Phase::Fertig(text) = std::mem::take(&mut *phase)
        {
            Some(text)
        } else {
            None
        }
    }

    /// Schließt die Mikrofonquelle und trennt den Editor von alten Ergebnissen.
    pub(super) fn abbrechen(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Phase::Bereit;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn abbruch_trennt_ergebnis_und_schliesst_aufnahmeprozess() {
        let d = Diktat::default();
        let (tx, rx) = mpsc::channel();
        let abbruch = Arc::new(AtomicBool::new(false));
        *d.0.lock().unwrap() = Phase::Erkennung(Erkennung {
            ergebnis: rx,
            abbruch: abbruch.clone(),
        });
        d.abbrechen();
        assert!(abbruch.load(Ordering::Acquire));
        assert!(tx.send(Ok("alter Entwurf".into())).is_err());
        assert!(d.ergebnis().is_none());
        let mut schlaf = Command::new("sleep");
        schlaf.arg("60");
        let aufnahme = PcmAufnahme::starten(schlaf).unwrap();
        let id = aufnahme.kind.id();
        *d.0.lock().unwrap() = Phase::Aufnahme(aufnahme);
        d.abbrechen();
        assert!(!std::path::Path::new(&format!("/proc/{id}")).exists());
    }
}
