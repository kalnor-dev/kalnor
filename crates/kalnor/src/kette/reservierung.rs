//! Kettenreservierung je Arbeitsordner (Spec "Sperren", Punkt 1), persistent:
//! `chains/locks/<sha256(kanonischer Ordner)>.json` mit
//! `{chain_run_id, owner_pid, owner_start, lease_epoch}`.
//!
//! Angelegt und geprueft wird unter einer `flock`-Sperre auf `<...>.lock` (wie die
//! Arbeitskopiesperre, `rustix::fs::flock`, ohne `unsafe`). **Jeder** Einstieg
//! (`chain run`, `apply`, `discard`, Laeufe mit `write`/`exec`) nimmt kurz
//! dieselbe Sperre und lehnt ab, solange die Reservierungsdatei existiert, auch
//! wenn ihr Owner tot ist. Entfernt wird sie nur nach bestaetigtem Aufraeumen
//! ([`AufraeumNachweis`]): vom Supervisor am Ende oder von `recover`.

use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kalnor_protocol::RunId;
use kalnor_protocol::kanonisch::sha256_hex;
use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};

use super::dateien::{KETTEN_ORDNER, Owner, OwnerLeben, atomar_schreiben, ordner_anlegen};

/// So lange wartet ein Einstieg auf die kurze flock-Sperre.
const SPERR_FRIST: Duration = Duration::from_secs(5);

/// Inhalt der Reservierungsdatei.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reservierung {
    /// Reservierende Kette.
    pub chain_run_id: String,
    /// PID des Supervisors.
    pub owner_pid: u32,
    /// Startzeit des Supervisors.
    pub owner_start: u64,
    /// Lease-Epoche.
    pub lease_epoch: u64,
}

impl Reservierung {
    /// Reservierung der Kette `chain_run_id` durch den aktuellen Prozess.
    ///
    /// # Errors
    ///
    /// Gibt [`ReservierungFehler::Io`] zurueck, wenn der aktuelle Owner nicht ermittelt werden kann.
    pub fn fuer_diesen_prozess(
        chain_run_id: &str,
        lease_epoch: u64,
    ) -> Result<Reservierung, ReservierungFehler> {
        let owner = Owner::aktuell(lease_epoch).map_err(ReservierungFehler::Io)?;
        Ok(Reservierung {
            chain_run_id: chain_run_id.to_owned(),
            owner_pid: owner.pid,
            owner_start: owner.startzeit,
            lease_epoch,
        })
    }

    /// Lebt der Owner der Reservierung?
    #[must_use]
    pub fn owner_lebt(&self) -> OwnerLeben {
        Owner {
            pid: self.owner_pid,
            startzeit: self.owner_start,
            lease_epoch: self.lease_epoch,
        }
        .lebt()
    }
}

/// Fehler der Reservierung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReservierungFehler {
    /// Der Ordner ist reserviert (Datei existiert); `lesbar` ist die Reservierung,
    /// wenn die Datei sich lesen liess.
    Reserviert {
        /// Reservierung, falls lesbar.
        reservierung: Option<Reservierung>,
        /// Ob der Owner lebt.
        owner: OwnerLeben,
    },
    /// Laeufe oder Uebernahmen halten den Ordner (geteilte Sperre): jetzt keine Reservierung.
    InBenutzung,
    /// Der Ordner ist nicht kanonisierbar.
    Ordner(String),
    /// Es gibt keine Reservierung dieser Kette.
    Nicht(String),
    /// Aufraeumen ist nicht bestaetigt.
    NichtBestaetigt,
    /// Dateisystemfehler.
    Io(String),
}

impl std::fmt::Display for ReservierungFehler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Reserviert {
                reservierung: Some(r),
                owner,
            } => {
                let zustand = match owner {
                    OwnerLeben::Lebt => "läuft noch",
                    OwnerLeben::Tot => "ist beendet; `kalnor recover` räumt auf",
                    OwnerLeben::Unbekannt => "ist nicht feststellbar",
                };
                write!(
                    f,
                    "Der Arbeitsordner ist von der Kette {} reserviert (Supervisor {zustand})",
                    r.chain_run_id
                )
            }
            Self::Reserviert {
                reservierung: None, ..
            } => write!(
                f,
                "Der Arbeitsordner ist reserviert (Reservierungsdatei nicht lesbar); \
                 `kalnor recover` räumt auf"
            ),
            Self::InBenutzung => write!(
                f,
                "Arbeitsordner wird gerade von einem Lauf oder einer Übernahme genutzt"
            ),
            Self::Ordner(text) => write!(f, "Arbeitsordner nicht kanonisierbar: {text}"),
            Self::Nicht(kette) => write!(f, "Keine Reservierung der Kette {kette}"),
            Self::NichtBestaetigt => {
                write!(f, "Reservierung bleibt: das Aufräumen ist nicht bestätigt")
            }
            Self::Io(text) => write!(f, "Reservierung: {text}"),
        }
    }
}

impl std::error::Error for ReservierungFehler {}

impl From<std::io::Error> for ReservierungFehler {
    fn from(fehler: std::io::Error) -> Self {
        Self::Io(fehler.to_string())
    }
}

/// Nachweis, dass das Aufraeumen einer Kette bestaetigt ist: nur dann darf die
/// Reservierung freigegeben werden.
#[derive(Debug, Clone, Copy)]
pub struct AufraeumNachweis(());

impl AufraeumNachweis {
    /// `Some`, wenn alles bestaetigt ist: Lauf-cgroup leer, Mount weg,
    /// Arbeitskopiesperre frei. Sonst `None`.
    #[must_use]
    pub fn bestaetigt(cgroup_leer: bool, mount_weg: bool, sperre_frei: bool) -> Option<Self> {
        (cgroup_leer && mount_weg && sperre_frei).then_some(AufraeumNachweis(()))
    }
}

/// Eine gehaltene flock-Sperre; faellt beim Verwerfen.
#[derive(Debug)]
struct Sperre(File);

impl Drop for Sperre {
    fn drop(&mut self) {
        let _ = flock(&self.0, FlockOperation::Unlock);
    }
}

fn locks_ordner(daten: &Path) -> PathBuf {
    daten.join(KETTEN_ORDNER).join("locks")
}

/// Schluessel einer Reservierung: SHA-256 des kanonischen Ordners.
///
/// # Errors
///
/// Gibt [`ReservierungFehler::Ordner`] zurueck, wenn der Ordner nicht kanonisiert werden kann.
pub fn ordner_schluessel(ordner: &Path) -> Result<String, ReservierungFehler> {
    let kanonisch = fs::canonicalize(ordner)
        .map_err(|fehler| ReservierungFehler::Ordner(fehler.to_string()))?;
    Ok(sha256_hex(kanonisch.as_os_str().as_encoded_bytes()))
}

fn pfade(daten: &Path, ordner: &Path) -> Result<(PathBuf, PathBuf), ReservierungFehler> {
    let schluessel = ordner_schluessel(ordner)?;
    let locks = locks_ordner(daten);
    Ok((
        locks.join(format!("{schluessel}.json")),
        locks.join(format!("{schluessel}.lock")),
    ))
}

fn lock_oeffnen(lock: &Path) -> Result<File, ReservierungFehler> {
    if let Some(eltern) = lock.parent() {
        ordner_anlegen(eltern)?;
    }
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(lock)?)
}

/// Nimmt eine flock-Sperre, wartet aber hoechstens [`SPERR_FRIST`], damit kein
/// Einstieg haengt.
fn sperre_mit_frist(lock: &Path, op: FlockOperation) -> Result<Sperre, ReservierungFehler> {
    let datei = lock_oeffnen(lock)?;
    let ende = Instant::now() + SPERR_FRIST;
    loop {
        match flock(&datei, op) {
            Ok(()) => return Ok(Sperre(datei)),
            Err(Errno::WOULDBLOCK) if Instant::now() < ende => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(fehler) => return Err(ReservierungFehler::Io(fehler.to_string())),
        }
    }
}

/// Kurze exklusive Sperre (nur fuer `freigeben`).
fn sperren(lock: &Path) -> Result<Sperre, ReservierungFehler> {
    sperre_mit_frist(lock, FlockOperation::NonBlockingLockExclusive)
}

/// Geteilte Sperre eines mutierenden Einstiegs auf einen Arbeitsordner: sie
/// gilt, solange die Wache lebt (die Dauer der Uebernahme bzw. des ganzen
/// Laufs). Waehrenddessen scheitert [`reservieren`]; und der Einstieg hat die
/// Reservierungsdatei unter dieser Sperre geprueft: zwischen Pruefen und
/// Schreiben gibt es kein Fenster.
#[derive(Debug)]
pub struct Nutzungssperre(#[allow(dead_code)] Sperre);

/// Beginnt eine Nutzung des Arbeitsordners (`apply`, `discard`, Lauf mit
/// `write`/`exec`): nimmt die geteilte flock-Sperre auf `<...>.lock` und lehnt
/// ab, solange die Reservierungsdatei existiert, auch wenn ihr Owner tot ist.
/// Ein Schrittlauf der reservierenden Kette (`ausnahme` = deren `chain_run_id`)
/// ist ausgenommen; er braucht dennoch die geteilte Sperre, die nie gegen die
/// kurze exklusive Sperre der eigenen Kette kollidiert: die Kette haelt sie nur
/// waehrend `reservieren`, vor dem ersten Schritt.
///
/// # Errors
///
/// Gibt einen [`ReservierungFehler`] zurueck, wenn der Ordner nicht kanonisiert werden kann, die Sperre nicht verfuegbar ist oder eine andere Kette reserviert hat.
pub fn nutzung_beginnen(
    daten: &Path,
    ordner: &Path,
    ausnahme: Option<&str>,
) -> Result<Nutzungssperre, ReservierungFehler> {
    let (datei, lock) = pfade(daten, ordner)?;
    let sperre = sperre_mit_frist(&lock, FlockOperation::NonBlockingLockShared)?;
    if datei.exists() {
        if let (Some(ausnahme), Ok(Some(r))) = (ausnahme, lesen(&datei))
            && r.chain_run_id == ausnahme
        {
            return Ok(Nutzungssperre(sperre));
        }
        return Err(reserviert_fehler(&datei));
    }
    Ok(Nutzungssperre(sperre))
}

fn lesen(datei: &Path) -> Result<Option<Reservierung>, ReservierungFehler> {
    match fs::read_to_string(datei) {
        Ok(text) => Ok(serde_json::from_str(&text).ok()),
        Err(fehler) if fehler.kind() == ErrorKind::NotFound => Ok(None),
        Err(fehler) => Err(fehler.into()),
    }
}

fn reserviert_fehler(datei: &Path) -> ReservierungFehler {
    let reservierung = lesen(datei).ok().flatten();
    let owner = reservierung
        .as_ref()
        .map_or(OwnerLeben::Unbekannt, Reservierung::owner_lebt);
    ReservierungFehler::Reserviert {
        reservierung,
        owner,
    }
}

/// Reserviert den Arbeitsordner fuer eine Kette (unter der flock-Sperre). Ist er
/// schon reserviert, auch von einem toten Owner, ist das ein Fehler.
///
/// # Errors
///
/// Gibt einen [`ReservierungFehler`] zurueck bei ungueltiger Ketten-ID, bestehender Reservierung, laufender Nutzung oder I/O-Fehler.
pub fn reservieren(
    daten: &Path,
    ordner: &Path,
    reservierung: &Reservierung,
) -> Result<(), ReservierungFehler> {
    RunId::parse(&reservierung.chain_run_id)
        .map_err(|_| ReservierungFehler::Io("ungültige Ketten-ID".to_owned()))?;
    let (datei, lock) = pfade(daten, ordner)?;
    // Exklusiv und nicht blockierend: solange ein Lauf oder eine Uebernahme die
    // geteilte Sperre haelt, gibt es keine Reservierung.
    let lock_datei = lock_oeffnen(&lock)?;
    match flock(&lock_datei, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(Errno::WOULDBLOCK) => {
            // Ist der Ordner schon reserviert (etwa von einer Kette, deren Schrittlauf noch
            // laeuft), ist das die aussagekraeftigere Meldung.
            return Err(if datei.exists() {
                reserviert_fehler(&datei)
            } else {
                ReservierungFehler::InBenutzung
            });
        }
        Err(fehler) => return Err(ReservierungFehler::Io(fehler.to_string())),
    }
    let _sperre = Sperre(lock_datei);
    if datei.exists() {
        return Err(reserviert_fehler(&datei));
    }
    let text = serde_json::to_vec(reservierung)
        .map_err(|fehler| ReservierungFehler::Io(fehler.to_string()))?;
    atomar_schreiben(&datei, &text)?;
    Ok(())
}

/// Ratgebende Pruefung (etwa fuer die Antwort der Arbeitsfläche): nimmt die geteilte
/// Sperre kurz und gibt sie wieder frei. Mutierende Einstiege nutzen
/// [`nutzung_beginnen`] und halten die Wache.
///
/// # Errors
///
/// Gibt einen [`ReservierungFehler`] zurueck, wenn der Ordner reserviert, nicht kanonisierbar oder gesperrt ist.
pub fn pruefen_frei(daten: &Path, ordner: &Path) -> Result<(), ReservierungFehler> {
    nutzung_beginnen(daten, ordner, None).map(drop)
}

/// Liest die Reservierung eines Ordners (ohne Sperre; fuer Anzeige und `recover`).
///
/// # Errors
///
/// Gibt einen [`ReservierungFehler`] zurueck, wenn der Ordner nicht kanonisiert oder die Datei nicht gelesen werden kann.
pub fn lesen_fuer(daten: &Path, ordner: &Path) -> Result<Option<Reservierung>, ReservierungFehler> {
    let (datei, _) = pfade(daten, ordner)?;
    lesen(&datei)
}

/// Alle Reservierungsdateien, die zu `chain_run_id` gehoeren (Suche in `chains/locks/`),
/// unabhaengig vom Ledger: eine Kette, die vor `run_started` starb, hat nur diese Datei.
#[must_use]
pub fn dateien_der_kette(daten: &Path, chain_run_id: &str) -> Vec<PathBuf> {
    let Ok(eintraege) = fs::read_dir(locks_ordner(daten)) else {
        return Vec::new();
    };
    eintraege
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .filter(|p| matches!(lesen(p), Ok(Some(r)) if r.chain_run_id == chain_run_id))
        .collect()
}

/// Wie [`freigeben`], aber ueber die Reservierungsdatei selbst (aus [`dateien_der_kette`]).
///
/// # Errors
///
/// Gibt einen [`ReservierungFehler`] zurueck, wenn der Pfad ungueltig ist, die Sperre fehlschlaegt, die Reservierung nicht zur Kette gehoert oder das Entfernen scheitert.
pub fn freigeben_datei(
    daten: &Path,
    datei: &Path,
    chain_run_id: &str,
    _nachweis: &AufraeumNachweis,
) -> Result<(), ReservierungFehler> {
    if datei.parent() != Some(locks_ordner(daten).as_path()) {
        return Err(ReservierungFehler::Io(
            "Reservierungsdatei liegt nicht unter chains/locks".to_owned(),
        ));
    }
    let _sperre = sperren(&datei.with_extension("lock"))?;
    match lesen(datei)? {
        Some(r) if r.chain_run_id == chain_run_id => {
            fs::remove_file(datei)?;
            Ok(())
        }
        _ => Err(ReservierungFehler::Nicht(chain_run_id.to_owned())),
    }
}

/// Gibt die Reservierung der Kette frei, nur mit [`AufraeumNachweis`] und nur
/// wenn die Reservierung zu dieser Kette gehoert (unter der flock-Sperre).
///
/// # Errors
///
/// Gibt einen [`ReservierungFehler`] zurueck, wenn der Ordner nicht kanonisiert werden kann, die Sperre fehlschlaegt, die Reservierung nicht zur Kette gehoert oder das Entfernen scheitert.
pub fn freigeben(
    daten: &Path,
    ordner: &Path,
    chain_run_id: &str,
    _nachweis: &AufraeumNachweis,
) -> Result<(), ReservierungFehler> {
    let (datei, lock) = pfade(daten, ordner)?;
    let _sperre = sperren(&lock)?;
    match lesen(&datei)? {
        Some(r) if r.chain_run_id == chain_run_id => {
            fs::remove_file(&datei)?;
            Ok(())
        }
        _ => Err(ReservierungFehler::Nicht(chain_run_id.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KETTE: &str = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const ANDERE: &str = "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn nachweis() -> AufraeumNachweis {
        AufraeumNachweis::bestaetigt(true, true, true).unwrap()
    }

    #[test]
    fn reservieren_pruefen_freigeben() {
        let daten = tempfile::tempdir().unwrap();
        let ordner = tempfile::tempdir().unwrap();
        pruefen_frei(daten.path(), ordner.path()).unwrap();
        let r = Reservierung::fuer_diesen_prozess(KETTE, 1).unwrap();
        reservieren(daten.path(), ordner.path(), &r).unwrap();
        assert_eq!(
            lesen_fuer(daten.path(), ordner.path()).unwrap(),
            Some(r.clone())
        );
        // Zweite Kette, apply/discard und Schreiblauf: abgelehnt.
        let zweite = Reservierung::fuer_diesen_prozess(ANDERE, 1).unwrap();
        assert!(matches!(
            reservieren(daten.path(), ordner.path(), &zweite),
            Err(ReservierungFehler::Reserviert { .. })
        ));
        let fehler = pruefen_frei(daten.path(), ordner.path()).unwrap_err();
        assert!(fehler.to_string().contains(KETTE), "{fehler}");
        // Ausnahme nur fuer die reservierende Kette.
        nutzung_beginnen(daten.path(), ordner.path(), Some(KETTE)).unwrap();
        assert!(nutzung_beginnen(daten.path(), ordner.path(), Some(ANDERE)).is_err());
        // Freigeben: nur die eigene Kette.
        assert!(matches!(
            freigeben(daten.path(), ordner.path(), ANDERE, &nachweis()),
            Err(ReservierungFehler::Nicht(_))
        ));
        freigeben(daten.path(), ordner.path(), KETTE, &nachweis()).unwrap();
        pruefen_frei(daten.path(), ordner.path()).unwrap();
        reservieren(daten.path(), ordner.path(), &zweite).unwrap();
    }

    #[test]
    fn toter_owner_haelt_die_reservierung_bis_zur_freigabe() {
        let daten = tempfile::tempdir().unwrap();
        let ordner = tempfile::tempdir().unwrap();
        let mut r = Reservierung::fuer_diesen_prozess(KETTE, 1).unwrap();
        r.owner_start += 1; // PID wiederverwendet, also tot
        reservieren(daten.path(), ordner.path(), &r).unwrap();
        let fehler = pruefen_frei(daten.path(), ordner.path()).unwrap_err();
        assert!(matches!(
            fehler,
            ReservierungFehler::Reserviert {
                owner: OwnerLeben::Tot,
                ..
            }
        ));
        assert!(fehler.to_string().contains("recover"), "{fehler}");
    }

    #[test]
    fn geteilte_sperre_haelt_reservierungen_fern_bis_zum_ende_der_nutzung() {
        let daten = tempfile::tempdir().unwrap();
        let ordner = tempfile::tempdir().unwrap();
        let r = Reservierung::fuer_diesen_prozess(KETTE, 1).unwrap();
        // Zwei Laeufe halten den Ordner (geteilt, nebeneinander moeglich).
        let a = nutzung_beginnen(daten.path(), ordner.path(), None).unwrap();
        let b = nutzung_beginnen(daten.path(), ordner.path(), None).unwrap();
        let f = reservieren(daten.path(), ordner.path(), &r).unwrap_err();
        assert_eq!(f, ReservierungFehler::InBenutzung);
        assert_eq!(
            f.to_string(),
            "Arbeitsordner wird gerade von einem Lauf oder einer Übernahme genutzt"
        );
        assert_eq!(lesen_fuer(daten.path(), ordner.path()).unwrap(), None);
        drop(a);
        assert_eq!(
            reservieren(daten.path(), ordner.path(), &r),
            Err(ReservierungFehler::InBenutzung)
        );
        drop(b);
        reservieren(daten.path(), ordner.path(), &r).unwrap();
        // Danach lehnen alle Einstiege ab, ausser der Schrittlauf der Kette; der haelt
        // die geteilte Sperre und die Kette kann (nach dem Ende der Schritte) freigeben.
        assert!(matches!(
            nutzung_beginnen(daten.path(), ordner.path(), None),
            Err(ReservierungFehler::Reserviert { .. })
        ));
        let schritt = nutzung_beginnen(daten.path(), ordner.path(), Some(KETTE)).unwrap();
        drop(schritt);
        freigeben(daten.path(), ordner.path(), KETTE, &nachweis()).unwrap();
        nutzung_beginnen(daten.path(), ordner.path(), None).unwrap();
    }

    #[test]
    fn kein_fenster_zwischen_pruefen_und_mutieren() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let daten = tempfile::tempdir().unwrap();
        let ordner = tempfile::tempdir().unwrap();
        let fertig = AtomicBool::new(false);
        let verletzt = AtomicBool::new(false);
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| {
                    while !fertig.load(Ordering::Relaxed) {
                        // Wer die Wache hat, darf nie eine Reservierung sehen.
                        if let Ok(wache) = nutzung_beginnen(daten.path(), ordner.path(), None) {
                            for _ in 0..5 {
                                if lesen_fuer(daten.path(), ordner.path()).unwrap().is_some() {
                                    verletzt.store(true, Ordering::Relaxed);
                                }
                                std::thread::sleep(Duration::from_millis(1));
                            }
                            drop(wache);
                        }
                        std::thread::sleep(Duration::from_millis(4));
                    }
                });
            }
            let r = Reservierung::fuer_diesen_prozess(KETTE, 1).unwrap();
            let ende = Instant::now() + Duration::from_secs(10);
            // Die Kette versucht es, bis es gelingt (nach dem Ende aller Nutzer).
            while reservieren(daten.path(), ordner.path(), &r).is_err() {
                if Instant::now() >= ende {
                    fertig.store(true, Ordering::Relaxed);
                    panic!("Reservierung gelang nie");
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(50));
            fertig.store(true, Ordering::Relaxed);
        });
        assert!(
            !verletzt.load(Ordering::Relaxed),
            "Reservierung erschien unter einer Nutzungswache"
        );
    }

    #[test]
    fn nachweis_nur_bei_bestaetigtem_aufraeumen() {
        assert!(AufraeumNachweis::bestaetigt(true, true, true).is_some());
        assert!(AufraeumNachweis::bestaetigt(false, true, true).is_none());
        assert!(AufraeumNachweis::bestaetigt(true, false, true).is_none());
        assert!(AufraeumNachweis::bestaetigt(true, true, false).is_none());
    }

    #[test]
    fn kaputte_reservierungsdatei_blockiert_weiter() {
        let daten = tempfile::tempdir().unwrap();
        let ordner = tempfile::tempdir().unwrap();
        let (datei, _) = pfade(daten.path(), ordner.path()).unwrap();
        ordner_anlegen(datei.parent().unwrap()).unwrap();
        fs::write(&datei, "kaputt").unwrap();
        assert!(matches!(
            pruefen_frei(daten.path(), ordner.path()),
            Err(ReservierungFehler::Reserviert {
                reservierung: None,
                ..
            })
        ));
    }

    #[test]
    fn verschiedene_ordner_sind_unabhaengig_und_pfade_werden_kanonisiert() {
        let daten = tempfile::tempdir().unwrap();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let r = Reservierung::fuer_diesen_prozess(KETTE, 1).unwrap();
        reservieren(daten.path(), a.path(), &r).unwrap();
        pruefen_frei(daten.path(), b.path()).unwrap();
        let umweg = a
            .path()
            .join(".")
            .join("..")
            .join(a.path().file_name().unwrap());
        assert!(pruefen_frei(daten.path(), &umweg).is_err());
    }

    #[test]
    fn gleichzeitiges_reservieren_hat_genau_einen_gewinner() {
        let daten = tempfile::tempdir().unwrap();
        let ordner = tempfile::tempdir().unwrap();
        let gewinner: usize = std::thread::scope(|s| {
            (0..8)
                .map(|i| {
                    let daten = daten.path().to_path_buf();
                    let ordner = ordner.path().to_path_buf();
                    s.spawn(move || {
                        let r = Reservierung {
                            chain_run_id: format!("run_{i:032x}"),
                            owner_pid: std::process::id(),
                            owner_start: 1,
                            lease_epoch: 1,
                        };
                        usize::from(reservieren(&daten, &ordner, &r).is_ok())
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|h| h.join().unwrap())
                .sum()
        });
        assert_eq!(gewinner, 1);
    }
}
