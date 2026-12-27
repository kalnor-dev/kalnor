//! Ueberwachung eines Kinds in einer eigenen cgroup v2.

use std::io::{BufReader, Read};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::Signal;

use crate::cgroup::{Aufraeumung, LaufCgroup};
use crate::fehler::{PidDateiFehler, RecoveryFehler, SupervisorFehler};
use crate::pid_datei::{PidDatei, supervisor_lebt};
use crate::prozess::{ProzessStat, kommando_name, signalisiere_cgroup_mitglied, signalisiere_pid};
use crate::rohstrom::Rohstrom;
use crate::trampolin::{TRAMPOLIN_HANDSCHLAG, TRAMPOLIN_MARKER};
use crate::typen::{
    Abbruch, Abschlussergebnis, Beendigung, Grund, Kanal, Leben, RecoveryAktion, RestProzess,
    SupervisorKonfiguration, Ueberlebender, Zeile, ZeilenZiel,
};

const KANAL_KAPAZITAET: usize = 64;
const POLL_INTERVALL: Duration = Duration::from_millis(20);
const RECOVERY_FRIST: Duration = Duration::from_secs(5);
const MAX_REST_PROZESSE: usize = 16;
/// Fehlertext, wenn das Kind vor dem vollstaendigen Beitritt-Handschlag endet.
const KIND_ENDETE_VOR_BEITRITT: &str = "Child exited before joining cgroup";

/// Supervisor, der einen Lauf in einer eigenen cgroup ueberwacht.
pub struct Supervisor {
    konfiguration: SupervisorKonfiguration,
}

impl Supervisor {
    /// Baut einen Supervisor aus einer Konfiguration.
    pub fn neu(konfiguration: SupervisorKonfiguration) -> Supervisor {
        Supervisor { konfiguration }
    }

    /// Fuehrt den Lauf synchron aus und liefert Zeilen an `ziel`.
    ///
    /// Das Ziel wird in einem eigenen Thread bedient; ein blockierendes Ziel
    /// verzoegert weder Aufraeumen noch Rueckkehr.
    ///
    /// # Errors
    ///
    /// Liefert `SupervisorFehler`, wenn die Konfiguration ungueltig ist, cgroup-,
    /// PID-Datei-, Rohstrom- oder Prozessstart fehlschlagen, der Beitritts-Handschlag
    /// scheitert oder das Kind nicht mehr verfuegbar ist.
    pub fn laufen<Z: ZeilenZiel + Send + 'static>(
        &self,
        ziel: Z,
        abbruch: &Abbruch,
    ) -> Result<Abschlussergebnis, SupervisorFehler> {
        if self.konfiguration.max_zeilenlaenge == 0 {
            return Err(SupervisorFehler::Konfiguration(
                "max_zeilenlaenge must be greater than 0".to_owned(),
            ));
        }

        let start = Instant::now();

        let (cgroup, mut lauf_wache, eigene_pid, eigene_startzeit) =
            self.cgroup_und_pid_vorbereiten()?;

        let kind = Kind::starten(&self.konfiguration, &cgroup)?;
        let kind_pgid = kind.pid;
        lauf_wache.setze_pgid(kind_pgid);
        let mut kind_wache = KindWache::neu(kind, self.konfiguration.kill_frist);

        let zustand = Arc::new(BeendenZustand::neu());
        let mut waechter_wache = WaechterWache::starten(
            cgroup.clone(),
            kind_pgid,
            Arc::clone(&zustand),
            abbruch.clone(),
            start,
            self.konfiguration.timeout,
            self.konfiguration.term_frist,
        );

        let mut stdout = kind_wache
            .kind_mut()
            .ok_or(SupervisorFehler::KindVerschwunden)?
            .child
            .stdout
            .take()
            .ok_or(SupervisorFehler::KindVerschwunden)?;
        self.handschlag_und_pid_aktualisieren(
            &mut stdout,
            &mut kind_wache,
            &cgroup,
            kind_pgid,
            &zustand,
            eigene_pid,
            eigene_startzeit,
        )?;

        let stderr = kind_wache
            .kind_mut()
            .ok_or(SupervisorFehler::KindVerschwunden)?
            .child
            .stderr
            .take()
            .ok_or(SupervisorFehler::KindVerschwunden)?;

        let (stdout_roh, stderr_roh) = self.oeffne_rohstroeme()?;

        let status = Arc::new(PumpStatus::neu());
        let ausgabe_abbrechen = Arc::new(AtomicBool::new(false));
        let (ziel_sender, ziel_empfaenger) = sync_channel::<Zeile>(KANAL_KAPAZITAET);
        let ziel_status = Arc::new(ZielStatus::neu());

        let (pump_stdout, pump_stderr, ziel_handle) = self.starte_ausgabe_threads(
            stdout,
            stderr,
            stdout_roh,
            stderr_roh,
            ziel,
            ziel_sender,
            ziel_empfaenger,
            &status,
            &ausgabe_abbrechen,
            &ziel_status,
        );

        let (stdin_stopp, pump_stdin) = self.starte_stdin_pumpe(&mut kind_wache)?;

        let ergebnis_roh = self.lauf_schleife(
            &mut kind_wache,
            &cgroup,
            kind_pgid,
            &zustand,
            &status,
            &ausgabe_abbrechen,
            start,
            abbruch,
        );

        stdin_stopp.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(handle) = pump_stdin {
            let _ = handle.join();
        }
        let mut ergebnis_roh = ergebnis_roh?;

        waechter_wache.abschliessen();

        let (ausgabe_detail, ziel_blockiert) = self.pumpen_und_ziel_abschliessen(
            ergebnis_roh.ausgabe_detail.take(),
            pump_stdout,
            pump_stderr,
            ziel_handle,
            &status,
            &ausgabe_abbrechen,
            &ziel_status,
        );

        lauf_wache.abschliessen();

        Ok(baue_abschluss(
            ergebnis_roh,
            ausgabe_detail,
            ziel_blockiert,
            start,
        ))
    }

    fn cgroup_und_pid_vorbereiten(
        &self,
    ) -> Result<(LaufCgroup, LaufWache, u32, u64), SupervisorFehler> {
        let cgroup = LaufCgroup::vorbereiten_mit_rueckfall(
            &self.konfiguration.run_id,
            &self.konfiguration.cgroup_wurzel,
        )?;
        let lauf_wache = LaufWache::neu(cgroup.clone(), self.konfiguration.kill_frist);
        let eigene_pid = std::process::id();
        let eigene_startzeit = ProzessStat::lesen(eigene_pid)?.startzeit;
        if let Some(pfad) = &self.konfiguration.pid_datei {
            let daten = PidDatei {
                cgroup_pfad: cgroup.pfad().to_path_buf(),
                supervisor_pid: eigene_pid,
                supervisor_startzeit: eigene_startzeit,
                kind_pid: 0,
                kind_startzeit: 0,
            };
            PidDatei::schreiben(pfad, daten)?;
        }
        Ok((cgroup, lauf_wache, eigene_pid, eigene_startzeit))
    }

    #[allow(clippy::too_many_arguments)]
    fn handschlag_und_pid_aktualisieren(
        &self,
        stdout: &mut std::process::ChildStdout,
        kind_wache: &mut KindWache,
        cgroup: &LaufCgroup,
        kind_pgid: u32,
        zustand: &BeendenZustand,
        eigene_pid: u32,
        eigene_startzeit: u64,
    ) -> Result<(), SupervisorFehler> {
        if let Err(fehler) = warte_auf_handschlag(stdout, self.konfiguration.beitritt_frist) {
            // Der Waechter setzt Abbruch oder Zeitlimit, bevor er SIGTERM an die cgroup
            // schickt. Endet das Kind danach vor dem Handschlag, ist das die Folge dieses
            // Signals und kein Beitrittsfehler: Der Lauf schliesst ueber den normalen
            // Beendenpfad mit dem gesetzten Grund ab (Wurzel einsammeln, cgroup leeren).
            let vom_waechter_beendet = fehler == KIND_ENDETE_VOR_BEITRITT
                && matches!(
                    zustand.grund_holen(),
                    Some(Grund::Abgebrochen | Grund::Timeout)
                );
            if !vom_waechter_beendet {
                return Err(self.beitritt_fehler(fehler, cgroup, kind_pgid));
            }
        }

        let kind_pid = kind_wache
            .kind_mut()
            .ok_or(SupervisorFehler::KindVerschwunden)?
            .pid;
        let kind_startzeit = ProzessStat::lesen(kind_pid)?.startzeit;
        kind_wache
            .kind_mut()
            .ok_or(SupervisorFehler::KindVerschwunden)?
            .startzeit = kind_startzeit;

        if let Some(pfad) = &self.konfiguration.pid_datei {
            let daten = PidDatei {
                cgroup_pfad: cgroup.pfad().to_path_buf(),
                supervisor_pid: eigene_pid,
                supervisor_startzeit: eigene_startzeit,
                kind_pid,
                kind_startzeit,
            };
            PidDatei::schreiben(pfad, daten)?;
        }
        Ok(())
    }

    fn oeffne_rohstroeme(&self) -> Result<(Option<Rohstrom>, Option<Rohstrom>), SupervisorFehler> {
        let Some(verzeichnis) = &self.konfiguration.rohstrom_verzeichnis else {
            return Ok((None, None));
        };
        let stdout_roh = Rohstrom::oeffnen(verzeichnis, &self.konfiguration.run_id, Kanal::Stdout)?;
        let stderr_roh = Rohstrom::oeffnen(verzeichnis, &self.konfiguration.run_id, Kanal::Stderr)?;
        Ok((Some(stdout_roh), Some(stderr_roh)))
    }

    #[allow(clippy::too_many_arguments)]
    fn starte_ausgabe_threads<Z: ZeilenZiel + Send + 'static>(
        &self,
        stdout: std::process::ChildStdout,
        stderr: std::process::ChildStderr,
        stdout_roh: Option<Rohstrom>,
        stderr_roh: Option<Rohstrom>,
        ziel: Z,
        ziel_sender: std::sync::mpsc::SyncSender<Zeile>,
        ziel_empfaenger: std::sync::mpsc::Receiver<Zeile>,
        status: &Arc<PumpStatus>,
        ausgabe_abbrechen: &Arc<AtomicBool>,
        ziel_status: &Arc<ZielStatus>,
    ) -> (
        thread::JoinHandle<()>,
        thread::JoinHandle<()>,
        thread::JoinHandle<()>,
    ) {
        let pump_stdout = thread::spawn({
            let sender = ziel_sender.clone();
            let status = Arc::clone(status);
            let abbrechen = Arc::clone(ausgabe_abbrechen);
            let max = self.konfiguration.max_zeilenlaenge;
            move || {
                pumpe(
                    Kanal::Stdout,
                    BufReader::new(stdout),
                    sender,
                    max,
                    status,
                    abbrechen,
                    stdout_roh,
                )
            }
        });
        let pump_stderr = thread::spawn({
            let sender = ziel_sender;
            let status = Arc::clone(status);
            let abbrechen = Arc::clone(ausgabe_abbrechen);
            let max = self.konfiguration.max_zeilenlaenge;
            move || {
                pumpe(
                    Kanal::Stderr,
                    BufReader::new(stderr),
                    sender,
                    max,
                    status,
                    abbrechen,
                    stderr_roh,
                )
            }
        });
        let ziel_handle = thread::spawn({
            let ziel_status = Arc::clone(ziel_status);
            let pumpen = [pump_stdout.thread().clone(), pump_stderr.thread().clone()];
            move || ziel_zustellen(ziel, ziel_empfaenger, ziel_status, pumpen)
        });
        (pump_stdout, pump_stderr, ziel_handle)
    }

    fn starte_stdin_pumpe(
        &self,
        kind_wache: &mut KindWache,
    ) -> Result<(Arc<AtomicBool>, Option<thread::JoinHandle<()>>), SupervisorFehler> {
        let stdin_empf = self
            .konfiguration
            .stdin_kanal
            .as_ref()
            .and_then(|s| s.lock().ok().and_then(|mut g| g.take()));
        let stdin_stopp = Arc::new(AtomicBool::new(false));
        if self.konfiguration.stdin_daten.is_none() && stdin_empf.is_none() {
            return Ok((stdin_stopp, None));
        }
        let daten = self.konfiguration.stdin_daten.clone();
        let stopp = Arc::clone(&stdin_stopp);
        let mut stdin = kind_wache
            .kind_mut()
            .ok_or(SupervisorFehler::KindVerschwunden)?
            .child
            .stdin
            .take()
            .ok_or(SupervisorFehler::KindVerschwunden)?;
        let handle = thread::spawn(move || {
            use std::io::Write as _;
            use std::sync::mpsc::RecvTimeoutError;
            if let Some(d) = daten
                && (stdin.write_all(&d).is_err() || stdin.flush().is_err())
            {
                drop(stdin);
                return;
            }
            if let Some(rx) = stdin_empf {
                while !stopp.load(Ordering::Relaxed) {
                    match rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(msg) => {
                            if stdin.write_all(&msg).is_err() || stdin.flush().is_err() {
                                break;
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            }
            drop(stdin);
        });
        Ok((stdin_stopp, Some(handle)))
    }

    #[allow(clippy::too_many_arguments)]
    fn pumpen_und_ziel_abschliessen(
        &self,
        mut ausgabe_detail: Option<String>,
        pump_stdout: thread::JoinHandle<()>,
        pump_stderr: thread::JoinHandle<()>,
        ziel_handle: thread::JoinHandle<()>,
        status: &Arc<PumpStatus>,
        ausgabe_abbrechen: &Arc<AtomicBool>,
        ziel_status: &Arc<ZielStatus>,
    ) -> (Option<String>, bool) {
        let pumpen_fertig = warte_auf_pumpen(
            &pump_stdout,
            &pump_stderr,
            self.konfiguration.ausgabe_nachlauf_frist,
        );
        if pumpen_fertig {
            let _ = pump_stdout.join();
            let _ = pump_stderr.join();
        } else {
            ausgabe_detail
                .get_or_insert_with(|| "Output remained open after process exit".to_owned());
            // Erst nach abgelaufener Nachlauffrist geben die Pumpen die
            // Zustellung auf; vorher darf keine Zeile verworfen werden.
            ausgabe_abbrechen.store(true, Ordering::Relaxed);
            drop(pump_stdout);
            drop(pump_stderr);
        }

        let stream_fehler = status.fehler_holen();
        if !stream_fehler.is_empty() {
            ausgabe_detail.get_or_insert_with(|| stream_fehler.join("; "));
        }

        let ziel_blockiert =
            !warte_auf_ziel(ziel_status, self.konfiguration.ausgabe_nachlauf_frist);
        if ziel_blockiert {
            drop(ziel_handle);
        } else {
            let _ = ziel_handle.join();
        }
        (ausgabe_detail, ziel_blockiert)
    }

    fn beitritt_fehler(
        &self,
        grund: &str,
        cgroup: &LaufCgroup,
        kind_pgid: u32,
    ) -> SupervisorFehler {
        let aufraeumung = if cgroup.ist_prozessgruppe() {
            LaufCgroup::prozessgruppe_aufraeumen(kind_pgid, self.konfiguration.kill_frist, true)
        } else {
            cgroup.aufraeumen(self.konfiguration.kill_frist, true)
        };
        let mut text = grund.to_owned();
        if let Some(fehler) = &aufraeumung.fehler {
            text.push_str(&format!("; cleanup: {fehler}"));
        }
        if !aufraeumung.entfernt {
            text.push_str("; cgroup blieb bestehen");
        }
        SupervisorFehler::KindBeitritt(text)
    }

    #[allow(clippy::too_many_arguments)]
    fn lauf_schleife(
        &self,
        kind_wache: &mut KindWache,
        cgroup: &LaufCgroup,
        kind_pgid: u32,
        zustand: &BeendenZustand,
        status: &PumpStatus,
        ausgabe_abbrechen: &AtomicBool,
        start: Instant,
        abbruch: &Abbruch,
    ) -> Result<LaufErgebnisRoh, SupervisorFehler> {
        let mut grund: Option<Grund> = None;
        let mut cgroup_abgeschlossen = false;
        let mut beendigung: Option<Beendigung> = None;
        let mut ueberlebende: Vec<Ueberlebender> = Vec::new();
        let mut aufraeum_fehler: Option<String> = None;
        let mut ausgabe_detail: Option<String> = None;
        let mut nachlauf_beginn: Option<Instant> = None;
        let mut ende_zeit: Option<Instant> = None;
        let mut rest_nach_wurzel: Vec<RestProzess> = Vec::new();
        let mut nachlauf_ms: u128 = 0;
        let mut cgroup_kill: bool = false;
        let mut wurzel_ohne_rest: bool = false;

        loop {
            if grund.is_none() {
                let kind = kind_wache
                    .kind_mut()
                    .ok_or(SupervisorFehler::KindVerschwunden)?;
                testhaken_vor_wurzelpruefung(zustand, kind);
                // Grund lesen und Wurzelende pruefen geschieht atomar zum Waechter:
                // Wer zuerst entscheidet, gewinnt. Setzt der Waechter Abbruch oder
                // Timeout vorher, gilt sein Grund (auch wenn sein SIGTERM die Wurzel
                // schon beendet hat); wird das Wurzelende vorher beobachtet, bleibt
                // es `Beendet`, auch wenn danach ein Abbruch eintrifft.
                // Der Restbestand wird unter derselben Sperre erfasst, bevor
                // `Beendet` sichtbar wird: Erst danach darf der Waechter die
                // verbliebenen Prozesse per SIGTERM beenden.
                let (geltend, wurzelende) = zustand.grund_oder_wurzelende(|| {
                    if !kind.wurzel_beendet()? {
                        return Ok::<_, SupervisorFehler>(None);
                    }
                    let (rest, ohne_rest) = rest_nach_wurzelende(cgroup, kind_pgid);
                    Ok(Some((Instant::now(), rest, ohne_rest)))
                })?;
                grund = geltend;
                if let Some((zeit, rest, ohne_rest)) = wurzelende {
                    testhaken_nach_wurzelende(
                        self.konfiguration.testhaken_nach_wurzelende.as_deref(),
                        zustand,
                        abbruch,
                    );
                    ende_zeit = Some(zeit);
                    beendigung = kind.try_reapen();
                    rest_nach_wurzel = rest;
                    wurzel_ohne_rest = ohne_rest;
                }
            }
            if grund.is_none()
                && let Some(timeout) = self.konfiguration.timeout
                && start.elapsed() >= timeout
            {
                grund = Some(zustand.grund_setzen(Grund::Timeout));
            }

            if grund.is_some() && !cgroup_abgeschlossen {
                if grund == Some(Grund::Beendet) && wurzel_ohne_rest {
                    nachlauf_ms = ende_zeit.map_or(0, |zeit| zeit.elapsed().as_millis());
                    if let Err(fehler) = cgroup.entfernen() {
                        aufraeum_fehler = Some(fehler.to_string());
                    }
                    break;
                }
                let (aufraeumung, kill_beginn) =
                    cgroup_beenden(cgroup, kind_pgid, &self.konfiguration, zustand);
                if let Some(fehler) = &aufraeumung.fehler {
                    aufraeum_fehler = Some(fehler.to_string());
                }
                if let Some(fehler) = zustand.kill_fehler_holen() {
                    aufraeum_fehler.get_or_insert(fehler);
                }
                // Eine gemeinsame Frist ab dem Kill fuer Aufraeumen und Einsammeln;
                // die Ueberlebenden erst danach, damit eine eingesammelte Wurzel
                // nicht mehr als Ueberlebender gilt.
                let einsammel_ende = kill_beginn + self.konfiguration.kill_frist;
                beendigung = kind_wache
                    .kind_mut()
                    .and_then(|kind| kind.einsammeln(einsammel_ende));
                ueberlebende = ueberlebende_aus(&aufraeumung, kind_wache);
                nachlauf_ms = ende_zeit.map_or(0, |zeit| zeit.elapsed().as_millis());
                cgroup_kill = zustand.kill_noetig_holen();
                cgroup_abgeschlossen = true;
                nachlauf_beginn = None;
            }

            if cgroup_abgeschlossen {
                if status.beide_fertig() {
                    break;
                }
                let beginn = *nachlauf_beginn.get_or_insert_with(Instant::now);
                if beginn.elapsed() >= self.konfiguration.ausgabe_nachlauf_frist {
                    ausgabe_detail.get_or_insert_with(|| {
                        "Output remained open after process exit".to_owned()
                    });
                    ausgabe_abbrechen.store(true, Ordering::Relaxed);
                    break;
                }
            }

            thread::sleep(POLL_INTERVALL);
        }

        let grund = grund.unwrap_or(Grund::Beendet);
        Ok(LaufErgebnisRoh {
            grund,
            beendigung,
            ueberlebende,
            aufraeum_fehler,
            ausgabe_detail,
            cgroup_entfernt: !cgroup.existiert(),
            rest_nach_wurzel,
            nachlauf_ms,
            cgroup_kill,
        })
    }
}

struct LaufErgebnisRoh {
    grund: Grund,
    beendigung: Option<Beendigung>,
    ueberlebende: Vec<Ueberlebender>,
    aufraeum_fehler: Option<String>,
    ausgabe_detail: Option<String>,
    cgroup_entfernt: bool,
    rest_nach_wurzel: Vec<RestProzess>,
    nachlauf_ms: u128,
    cgroup_kill: bool,
}

fn baue_abschluss(
    ergebnis_roh: LaufErgebnisRoh,
    ausgabe_detail: Option<String>,
    ziel_blockiert: bool,
    start: Instant,
) -> Abschlussergebnis {
    let ausgabe_vollstaendig = ausgabe_detail.is_none();
    let mut grund = ergebnis_roh.grund;
    if !matches!(grund, Grund::Timeout | Grund::Abgebrochen)
        && let Some(text) = ausgabe_detail.clone()
    {
        grund = Grund::Fehler(text);
    }

    Abschlussergebnis {
        beendigung: ergebnis_roh.beendigung,
        grund,
        ausgabe_vollstaendig,
        ausgabe_detail,
        dauer_ms: start.elapsed().as_millis(),
        ueberlebende: ergebnis_roh.ueberlebende,
        ziel_blockiert,
        aufraeum_fehler: ergebnis_roh.aufraeum_fehler,
        cgroup_entfernt: ergebnis_roh.cgroup_entfernt,
        rest_nach_wurzel: ergebnis_roh.rest_nach_wurzel,
        nachlauf_ms: ergebnis_roh.nachlauf_ms,
        cgroup_kill: ergebnis_roh.cgroup_kill,
    }
}

/// Fuehrt eine Waisen-Recovery anhand einer PID-Datei aus.
///
/// Die PID-Datei wird hier bewusst nie entfernt: Der Aufrufer entscheidet erst
/// nach dem erfolgreichen Ledger-Schritt, wann sie geloescht werden darf.
///
/// # Errors
///
/// Liefert `RecoveryFehler::PidDatei`, wenn die PID-Datei existiert, aber nicht
/// lesbar oder ungueltig ist, oder `RecoveryFehler::Cgroup`, wenn das Aufraeumen
/// der verwaisten Lauf-cgroup fehlschlaegt.
pub fn recover(pfad: &Path) -> Result<RecoveryAktion, RecoveryFehler> {
    let daten = match PidDatei::lesen(pfad) {
        Ok(daten) => daten,
        Err(PidDateiFehler::Io(fehler)) if fehler.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RecoveryAktion::NichtsZuTun);
        }
        Err(fehler) => return Err(RecoveryFehler::PidDatei(fehler)),
    };
    match supervisor_lebt(daten.supervisor_pid, daten.supervisor_startzeit) {
        Leben::Lebt => return Ok(RecoveryAktion::SupervisorLebt),
        Leben::Unbekannt => return Ok(RecoveryAktion::Unbekannt),
        Leben::Tot => {}
    }

    let cgroup = LaufCgroup::aus_pfad(daten.cgroup_pfad.clone());
    if cgroup.ist_prozessgruppe() {
        if daten.kind_pid != 0
            && supervisor_lebt(daten.kind_pid, daten.kind_startzeit) == Leben::Lebt
        {
            let _ = crate::prozess::signalisiere_supervisor(
                daten.kind_pid,
                daten.kind_startzeit,
                Signal::KILL,
            );
            let aufraeumung =
                LaufCgroup::prozessgruppe_aufraeumen(daten.kind_pid, RECOVERY_FRIST, true);
            if aufraeumung.entfernt {
                return Ok(RecoveryAktion::Beendet);
            }
            if !aufraeumung.ueberlebende.is_empty() {
                return Ok(RecoveryAktion::Ueberlebende {
                    anzahl: aufraeumung.ueberlebende.len(),
                });
            }
            if let Some(fehler) = aufraeumung.fehler {
                return Err(RecoveryFehler::Cgroup(fehler));
            }
        }
        return Ok(RecoveryAktion::CgroupVerschwunden);
    }
    if !cgroup.existiert() {
        return Ok(RecoveryAktion::CgroupVerschwunden);
    }

    let aufraeumung = cgroup.aufraeumen(RECOVERY_FRIST, true);
    if aufraeumung.entfernt {
        return Ok(RecoveryAktion::Beendet);
    }

    if !aufraeumung.ueberlebende.is_empty() {
        return Ok(RecoveryAktion::Ueberlebende {
            anzahl: aufraeumung.ueberlebende.len(),
        });
    }
    if let Some(fehler) = aufraeumung.fehler {
        return Err(RecoveryFehler::Cgroup(fehler));
    }
    Ok(RecoveryAktion::Rest)
}

fn startzeit_oder_null(pid: u32) -> u64 {
    ProzessStat::lesen(pid)
        .map(|stat| stat.startzeit)
        .unwrap_or(0)
}

fn rest_prozesse_aus_pids(mitglieder: Vec<u32>) -> Vec<RestProzess> {
    mitglieder
        .into_iter()
        .take(MAX_REST_PROZESSE)
        .map(|pid| RestProzess {
            pid,
            comm: kommando_name(pid).unwrap_or_default(),
        })
        .collect()
}

fn rest_prozesse(cgroup: &LaufCgroup) -> Vec<RestProzess> {
    match cgroup.mitglieder() {
        Ok(mitglieder) => rest_prozesse_aus_pids(mitglieder),
        Err(_) => Vec::new(),
    }
}

fn rest_nach_wurzelende(cgroup: &LaufCgroup, kind_pgid: u32) -> (Vec<RestProzess>, bool) {
    if cgroup.ist_prozessgruppe() {
        let mitglieder = LaufCgroup::prozessgruppe_mitglieder(kind_pgid);
        let ohne = mitglieder.is_empty();
        (rest_prozesse_aus_pids(mitglieder), ohne)
    } else {
        let rest = rest_prozesse(cgroup);
        let ohne = matches!(cgroup.mitglieder(), Ok(mitglieder) if mitglieder.is_empty());
        (rest, ohne)
    }
}

fn ueberlebende_aus(aufraeumung: &Aufraeumung, kind_wache: &mut KindWache) -> Vec<Ueberlebender> {
    let (wurzel_pid, wurzel_eingesammelt) = kind_wache.kind_mut().map_or((None, false), |kind| {
        (Some(kind.pid), kind.beendigung.is_some())
    });
    let mut ergebnis: Vec<Ueberlebender> = aufraeumung
        .ueberlebende
        .iter()
        // Eine bereits eingesammelte Wurzel ist kein Ueberlebender.
        .filter(|pid| !(wurzel_eingesammelt && Some(**pid) == wurzel_pid))
        .map(|pid| Ueberlebender {
            pid: *pid,
            startzeit: startzeit_oder_null(*pid),
            ist_wurzel: Some(*pid) == wurzel_pid,
        })
        .collect();
    if let Some(kind) = kind_wache.kind_mut()
        && kind.beendigung.is_none()
        && !aufraeumung.entfernt
        && !ergebnis.iter().any(|wert| wert.ist_wurzel)
    {
        ergebnis.push(Ueberlebender {
            pid: kind.pid,
            startzeit: kind.startzeit,
            ist_wurzel: true,
        });
    }
    ergebnis
}

fn warte_auf_handschlag(
    stdout: &mut std::process::ChildStdout,
    frist: Duration,
) -> Result<(), &'static str> {
    let ende = Instant::now() + frist;
    let mut gelesen = 0usize;
    while gelesen < TRAMPOLIN_HANDSCHLAG.len() {
        let rest = ende.saturating_duration_since(Instant::now());
        if rest.is_zero() {
            return Err("Timeout waiting for cgroup join");
        }
        let revents = {
            let mut pollfds = [PollFd::new(&*stdout, PollFlags::IN)];
            let timeout = Timespec {
                tv_sec: rest.as_secs().min(i64::MAX as u64) as i64,
                tv_nsec: rest.subsec_nanos() as i64,
            };
            match poll(&mut pollfds, Some(&timeout)) {
                Ok(_) => pollfds[0].revents(),
                // Ein Signal unterbricht poll (EINTR); das ist kein Fehler des
                // Kindes, sondern verlangt einen neuen Versuch.
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => return Err("Cgroup join handshake failed"),
            }
        };
        if revents.intersects(PollFlags::IN) {
            let mut byte = [0u8; 1];
            match stdout.read(&mut byte) {
                Ok(0) => return Err(KIND_ENDETE_VOR_BEITRITT),
                Ok(_) => {}
                Err(fehler) if fehler.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(KIND_ENDETE_VOR_BEITRITT),
            }
            if byte[0] != TRAMPOLIN_HANDSCHLAG[gelesen] {
                return Err("Unexpected output before cgroup join");
            }
            gelesen += 1;
        } else if revents.intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL) {
            return Err(KIND_ENDETE_VOR_BEITRITT);
        }
    }
    Ok(())
}

/// Testhaken (nur mit `debug_assertions`, im Release-Build wirkungslos): Mit
/// `KALNOR_TEST_SUPERVISOR_ABBRUCH_FENSTER` haelt die Laufschleife einmal
/// zwischen dem Lesen des Beendigungsgrunds und der Pruefung der Kindwurzel an,
/// bis der Waechter einen Grund gesetzt hat und die Wurzel beendet ist (je
/// hoechstens 30 s). So wird der Abbruch genau in dieses Fenster gelegt.
fn testhaken_vor_wurzelpruefung(zustand: &BeendenZustand, kind: &mut Kind) {
    if !cfg!(debug_assertions)
        || std::env::var_os("KALNOR_TEST_SUPERVISOR_ABBRUCH_FENSTER").is_none()
        || zustand.testhaken_erledigt.swap(true, Ordering::Relaxed)
    {
        return;
    }
    let ende = Instant::now() + Duration::from_secs(30);
    while zustand.grund_holen().is_none() && Instant::now() < ende {
        thread::sleep(POLL_INTERVALL);
    }
    while !matches!(kind.wurzel_beendet(), Ok(true) | Err(_)) && Instant::now() < ende {
        thread::sleep(POLL_INTERVALL);
    }
}

/// Testhaken (nur mit `debug_assertions`): Mit gesetztem
/// `testhaken_nach_wurzelende` (CLI: `KALNOR_TEST_SUPERVISOR_NACH_WURZELENDE=<ordner>`)
/// legt die Laufschleife,
/// nachdem sie das Wurzelende beobachtet und `Beendet` festgeschrieben hat,
/// `<ordner>/nach_wurzelende.reached` an und haelt an, bis ein Abbruch
/// angefordert ist und der Waechter danach zwei Runden gedreht hat (je
/// hoechstens 30 s). So trifft der Abbruch deterministisch nach dem Wurzelende ein.
fn testhaken_nach_wurzelende(ordner: Option<&Path>, zustand: &BeendenZustand, abbruch: &Abbruch) {
    if !cfg!(debug_assertions) {
        return;
    }
    let Some(ordner) = ordner else {
        return;
    };
    let _ = std::fs::write(ordner.join("nach_wurzelende.reached"), "1");
    let ende = Instant::now() + Duration::from_secs(30);
    while !abbruch.ist_gesetzt() && Instant::now() < ende {
        thread::sleep(POLL_INTERVALL);
    }
    let runden = zustand.waechter_runden.load(Ordering::Relaxed);
    while zustand.waechter_runden.load(Ordering::Relaxed) < runden + 2 && Instant::now() < ende {
        thread::sleep(POLL_INTERVALL);
    }
}

struct BeendenZustand {
    grund: Mutex<Option<Grund>>,
    term_gesendet: AtomicBool,
    kill_gesendet: AtomicBool,
    kill_noetig: AtomicBool,
    kill_fehler: Mutex<Option<String>>,
    testhaken_erledigt: AtomicBool,
    waechter_runden: AtomicU64,
}

impl BeendenZustand {
    fn neu() -> BeendenZustand {
        BeendenZustand {
            grund: Mutex::new(None),
            term_gesendet: AtomicBool::new(false),
            kill_gesendet: AtomicBool::new(false),
            kill_noetig: AtomicBool::new(false),
            kill_fehler: Mutex::new(None),
            testhaken_erledigt: AtomicBool::new(false),
            waechter_runden: AtomicU64::new(0),
        }
    }

    fn grund_holen(&self) -> Option<Grund> {
        self.grund.lock().ok().and_then(|wert| wert.clone())
    }

    /// Liefert den geltenden Grund; steht noch keiner fest, fuehrt es unter
    /// derselben Sperre `wurzelende` aus (Wurzelende pruefen und Schnappschuss
    /// erfassen) und setzt bei `Some` den Grund `Beendet`. Der zweite Wert ist
    /// der Schnappschuss, falls das Wurzelende dabei beobachtet wurde.
    fn grund_oder_wurzelende<T, E>(
        &self,
        wurzelende: impl FnOnce() -> Result<Option<T>, E>,
    ) -> Result<(Option<Grund>, Option<T>), E> {
        let Ok(mut wert) = self.grund.lock() else {
            let ende = wurzelende()?;
            return Ok((ende.is_some().then_some(Grund::Beendet), ende));
        };
        if wert.is_some() {
            return Ok((wert.clone(), None));
        }
        let ende = wurzelende()?;
        if ende.is_some() {
            *wert = Some(Grund::Beendet);
        }
        Ok((wert.clone(), ende))
    }

    /// Setzt den Grund, falls noch keiner feststeht, und liefert den
    /// geltenden Grund: den schon gesetzten oder den neuen.
    fn grund_setzen(&self, grund: Grund) -> Grund {
        match self.grund.lock() {
            Ok(mut wert) => wert.get_or_insert(grund).clone(),
            Err(_) => grund,
        }
    }

    fn kill_fehler_setzen(&self, fehler: String) {
        if let Ok(mut wert) = self.kill_fehler.lock() {
            wert.get_or_insert(fehler);
        }
    }

    fn kill_fehler_holen(&self) -> Option<String> {
        self.kill_fehler.lock().ok().and_then(|wert| wert.clone())
    }

    fn kill_noetig_setzen(&self) {
        self.kill_noetig.store(true, Ordering::Relaxed);
    }

    fn kill_noetig_holen(&self) -> bool {
        self.kill_noetig.load(Ordering::Relaxed)
    }
}

struct LaufWache {
    cgroup: LaufCgroup,
    pgid: u32,
    kill_frist: Duration,
    abgeschlossen: bool,
}

impl LaufWache {
    fn neu(cgroup: LaufCgroup, kill_frist: Duration) -> LaufWache {
        LaufWache {
            cgroup,
            pgid: 0,
            kill_frist,
            abgeschlossen: false,
        }
    }

    fn setze_pgid(&mut self, pgid: u32) {
        self.pgid = pgid;
    }

    fn abschliessen(&mut self) {
        self.abgeschlossen = true;
    }
}

impl Drop for LaufWache {
    fn drop(&mut self) {
        if self.abgeschlossen {
            return;
        }
        if self.cgroup.ist_prozessgruppe() {
            let _ = LaufCgroup::prozessgruppe_aufraeumen(self.pgid, self.kill_frist, true);
        } else {
            let _ = self.cgroup.aufraeumen(self.kill_frist, true);
        }
    }
}

struct WaechterWache {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl WaechterWache {
    fn starten(
        cgroup: LaufCgroup,
        kind_pgid: u32,
        zustand: Arc<BeendenZustand>,
        abbruch: Abbruch,
        start: Instant,
        timeout: Option<Duration>,
        term_frist: Duration,
    ) -> WaechterWache {
        let stop = Arc::new(AtomicBool::new(false));
        let handle = thread::spawn({
            let stop = Arc::clone(&stop);
            move || {
                waechter(
                    cgroup, kind_pgid, zustand, abbruch, stop, start, timeout, term_frist,
                )
            }
        });
        WaechterWache {
            stop,
            handle: Some(handle),
        }
    }

    fn abschliessen(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WaechterWache {
    fn drop(&mut self) {
        self.abschliessen();
    }
}

#[allow(clippy::too_many_arguments)]
fn waechter(
    cgroup: LaufCgroup,
    kind_pgid: u32,
    zustand: Arc<BeendenZustand>,
    abbruch: Abbruch,
    stop: Arc<AtomicBool>,
    start: Instant,
    timeout: Option<Duration>,
    term_frist: Duration,
) {
    let mut term_ende: Option<Instant> = None;
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        zustand.waechter_runden.fetch_add(1, Ordering::Relaxed);
        if zustand.grund_holen().is_none() {
            if abbruch.ist_gesetzt() {
                zustand.grund_setzen(Grund::Abgebrochen);
            } else if let Some(timeout) = timeout
                && start.elapsed() >= timeout
            {
                zustand.grund_setzen(Grund::Timeout);
            }
        }
        if zustand.grund_holen().is_some() {
            let hart = abbruch.ist_hart();
            if term_ende.is_none() {
                term_ende = Some(if hart {
                    Instant::now()
                } else {
                    Instant::now() + term_frist
                });
            }
            if !zustand.term_gesendet.swap(true, Ordering::Relaxed) && !hart {
                signalisiere_mitglieder(&cgroup, kind_pgid, Signal::TERM);
            }
            if let Some(ende) = term_ende
                && Instant::now() >= ende
                && !zustand.kill_gesendet.load(Ordering::Relaxed)
            {
                if hat_laufende_mitglieder(&cgroup, kind_pgid) {
                    zustand.kill_noetig_setzen();
                }
                let kill_ergebnis = if cgroup.ist_prozessgruppe() {
                    LaufCgroup::prozessgruppe_kill(kind_pgid).map(|_| ())
                } else {
                    cgroup.kill()
                };
                match kill_ergebnis {
                    Ok(()) => {
                        zustand.kill_gesendet.store(true, Ordering::Relaxed);
                        break;
                    }
                    Err(fehler) => {
                        zustand.kill_fehler_setzen(fehler.to_string());
                    }
                }
            }
        }
        thread::sleep(POLL_INTERVALL);
    }
}

fn hat_laufende_mitglieder(cgroup: &LaufCgroup, kind_pgid: u32) -> bool {
    if cgroup.ist_prozessgruppe() {
        LaufCgroup::prozessgruppe_hat_mitglieder(kind_pgid)
    } else {
        cgroup.hat_mitglieder()
    }
}

fn signalisiere_mitglieder(cgroup: &LaufCgroup, kind_pgid: u32, signal: Signal) {
    if cgroup.ist_prozessgruppe() {
        let _ = LaufCgroup::prozessgruppe_signalisieren(kind_pgid, signal);
        return;
    }
    if let Ok(mitglieder) = cgroup.mitglieder() {
        for pid in mitglieder {
            let _ = signalisiere_cgroup_mitglied(pid, cgroup.anzeige_pfad(), signal);
        }
    }
}

fn cgroup_beenden(
    cgroup: &LaufCgroup,
    kind_pgid: u32,
    konfiguration: &SupervisorKonfiguration,
    zustand: &BeendenZustand,
) -> (Aufraeumung, Instant) {
    if !zustand.term_gesendet.swap(true, Ordering::Relaxed) {
        signalisiere_mitglieder(cgroup, kind_pgid, Signal::TERM);
    }
    let ende = Instant::now() + konfiguration.term_frist;
    loop {
        if zustand.kill_gesendet.load(Ordering::Relaxed) {
            break;
        }
        if Instant::now() >= ende {
            break;
        }
        // Cgroup bzw. Prozessgruppe schon leer (alle Prozesse haben auf TERM geendet):
        // nicht die volle Frist abwarten.
        let leer = if cgroup.ist_prozessgruppe() {
            !LaufCgroup::prozessgruppe_hat_mitglieder(kind_pgid)
        } else {
            matches!(cgroup.populated(), Ok(0))
        };
        if leer {
            break;
        }
        thread::sleep(POLL_INTERVALL);
    }
    let kill = !zustand.kill_gesendet.load(Ordering::Relaxed);
    if kill && hat_laufende_mitglieder(cgroup, kind_pgid) {
        zustand.kill_noetig_setzen();
    }
    let kill_beginn = Instant::now();
    let aufraeumung = if cgroup.ist_prozessgruppe() {
        LaufCgroup::prozessgruppe_aufraeumen(kind_pgid, konfiguration.kill_frist, kill)
    } else {
        cgroup.aufraeumen(konfiguration.kill_frist, kill)
    };
    (aufraeumung, kill_beginn)
}

struct Kind {
    pid: u32,
    child: Child,
    startzeit: u64,
    beendigung: Option<Beendigung>,
    /// `true`, wenn `einsammeln` die Wurzel bis zur Deadline nicht einsammeln
    /// konnte (etwa D-State); `Drop` wartet dann nicht erneut die volle Frist.
    nicht_einsammelbar: bool,
}

impl Kind {
    fn starten(
        konfiguration: &SupervisorKonfiguration,
        cgroup: &LaufCgroup,
    ) -> Result<Kind, SupervisorFehler> {
        let mut befehl = Command::new(&konfiguration.trampolin);
        befehl.arg(TRAMPOLIN_MARKER);
        befehl.arg(cgroup.pfad());
        befehl.arg("--");
        befehl.arg(&konfiguration.programm);
        befehl.args(&konfiguration.argumente);
        befehl.current_dir(&konfiguration.arbeitsverzeichnis);
        befehl.env_clear();
        for name in &konfiguration.env_erlaubt {
            if let Some(wert) = std::env::var_os(name) {
                befehl.env(name, wert);
            }
        }
        for (name, wert) in &konfiguration.env_explizit {
            befehl.env(name, wert);
        }
        befehl.process_group(0);
        if konfiguration.stdin_daten.is_some() || konfiguration.stdin_kanal.is_some() {
            befehl.stdin(Stdio::piped());
        } else {
            befehl.stdin(Stdio::null());
        }
        befehl.stdout(Stdio::piped());
        befehl.stderr(Stdio::piped());
        let child = befehl.spawn().map_err(SupervisorFehler::KindStart)?;
        let pid = child.id();
        Ok(Kind {
            pid,
            child,
            startzeit: 0,
            beendigung: None,
            nicht_einsammelbar: false,
        })
    }

    /// Die Wurzel gilt erst als beendet, wenn ihr Exit-Status einsammelbar
    /// ist. Ein `Z` in /proc reicht nicht: Bei mehrthreadigen Prozessen ist
    /// der Hauptthread schon Zombie, waehrend andere Threads noch laufen und
    /// waitpid noch nichts liefert. Nur wenn waitpid selbst scheitert, gilt
    /// der Zustand aus /proc.
    fn wurzel_beendet(&mut self) -> Result<bool, SupervisorFehler> {
        if self.beendigung.is_some() {
            return Ok(true);
        }
        match self.child.try_wait() {
            Ok(Some(status)) => {
                self.beendigung = Some(beendigung_aus_status(&status));
                return Ok(true);
            }
            Ok(None) => return Ok(false),
            Err(_) => {}
        }
        match ProzessStat::lesen(self.pid) {
            Ok(stat) => Ok(stat.zustand == b'Z'),
            Err(crate::fehler::StatFehler::Io(fehler))
                if fehler.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(true)
            }
            Err(fehler) => Err(SupervisorFehler::Stat(fehler)),
        }
    }

    fn try_reapen(&mut self) -> Option<Beendigung> {
        if let Some(beendigung) = self.beendigung {
            return Some(beendigung);
        }
        match self.child.try_wait() {
            Ok(Some(status)) => {
                let beendigung = beendigung_aus_status(&status);
                self.beendigung = Some(beendigung);
                Some(beendigung)
            }
            Ok(None) | Err(_) => None,
        }
    }

    /// Sammelt den Exit-Status der Wurzel ein und wartet dafuer hoechstens
    /// `frist`: `populated 0` heisst nur, dass kein Task mehr in der cgroup
    /// steht; der Status kann erst kurz danach einsammelbar sein.
    fn einsammeln(&mut self, ende: Instant) -> Option<Beendigung> {
        loop {
            if let Some(beendigung) = self.try_reapen() {
                return Some(beendigung);
            }
            if Instant::now() >= ende {
                self.nicht_einsammelbar = true;
                return None;
            }
            thread::sleep(POLL_INTERVALL);
        }
    }

    /// Wartefrist fuer `beenden_und_warten`: `ZERO`, wenn `einsammeln` die
    /// Frist schon ausgeschoepft hat.
    fn wartefrist(&self, frist: Duration) -> Duration {
        if self.nicht_einsammelbar {
            Duration::ZERO
        } else {
            frist
        }
    }

    fn beenden_und_warten(&mut self, frist: Duration) {
        if self.beendigung.is_some() {
            return;
        }
        let _ = signalisiere_pid(self.pid, Signal::KILL);
        // Nach abgelaufener Frist in `einsammeln` nur ein letzter Versuch
        // (Zombie-Schutz), kein erneutes Warten.
        let frist = self.wartefrist(frist);
        let ende = Instant::now() + frist;
        loop {
            if self.try_reapen().is_some() {
                return;
            }
            if Instant::now() >= ende {
                return;
            }
            thread::sleep(POLL_INTERVALL);
        }
    }
}

struct KindWache {
    kind: Option<Kind>,
    kill_frist: Duration,
}

impl KindWache {
    fn neu(kind: Kind, kill_frist: Duration) -> KindWache {
        KindWache {
            kind: Some(kind),
            kill_frist,
        }
    }

    fn kind_mut(&mut self) -> Option<&mut Kind> {
        self.kind.as_mut()
    }
}

impl Drop for KindWache {
    fn drop(&mut self) {
        if let Some(mut kind) = self.kind.take() {
            kind.beenden_und_warten(self.kill_frist);
        }
    }
}

struct PumpStatus {
    stdout_offen: AtomicBool,
    stderr_offen: AtomicBool,
    fehler: Mutex<Vec<String>>,
    /// `true`, sobald eine Pumpe eine Zeile verworfen hat. Gilt fuer beide
    /// Kanaele: Danach stellt keine Pumpe mehr zu. Die Sperre umschliesst
    /// Pruefung und `try_send`, damit keine Zeile nach dem Verwerfen ankommt.
    zustellung_beendet: Mutex<bool>,
}

impl PumpStatus {
    fn neu() -> PumpStatus {
        PumpStatus {
            stdout_offen: AtomicBool::new(true),
            stderr_offen: AtomicBool::new(true),
            fehler: Mutex::new(Vec::new()),
            zustellung_beendet: Mutex::new(false),
        }
    }

    fn kanal_fertig(&self, kanal: Kanal) {
        match kanal {
            Kanal::Stdout => self.stdout_offen.store(false, Ordering::Relaxed),
            Kanal::Stderr => self.stderr_offen.store(false, Ordering::Relaxed),
        }
    }

    fn beide_fertig(&self) -> bool {
        !self.stdout_offen.load(Ordering::Relaxed) && !self.stderr_offen.load(Ordering::Relaxed)
    }

    fn merke_fehler(&self, text: String) {
        if let Ok(mut fehler) = self.fehler.lock() {
            fehler.push(text);
        }
    }

    fn fehler_holen(&self) -> Vec<String> {
        self.fehler
            .lock()
            .map(|wert| wert.clone())
            .unwrap_or_default()
    }
}

struct ZielStatus {
    beendet: AtomicBool,
}

impl ZielStatus {
    fn neu() -> ZielStatus {
        ZielStatus {
            beendet: AtomicBool::new(false),
        }
    }
}

fn warte_auf_pumpen(a: &JoinHandle<()>, b: &JoinHandle<()>, frist: Duration) -> bool {
    let ende = Instant::now() + frist;
    loop {
        if a.is_finished() && b.is_finished() {
            return true;
        }
        if Instant::now() >= ende {
            return false;
        }
        thread::sleep(POLL_INTERVALL);
    }
}

fn warte_auf_ziel(ziel_status: &Arc<ZielStatus>, frist: Duration) -> bool {
    let ende = Instant::now() + frist;
    loop {
        if ziel_status.beendet.load(Ordering::Relaxed) {
            return true;
        }
        if Instant::now() >= ende {
            return false;
        }
        thread::sleep(POLL_INTERVALL);
    }
}

fn ziel_zustellen<Z: ZeilenZiel>(
    mut ziel: Z,
    empfaenger: Receiver<Zeile>,
    status: Arc<ZielStatus>,
    pumpen: [thread::Thread; 2],
) {
    while let Ok(zeile) = empfaenger.recv() {
        // Ein Platz im Kanal ist frei: eine wartende Pumpe sofort wecken,
        // statt sie das Poll-Intervall abwarten zu lassen.
        for pumpe in &pumpen {
            pumpe.unpark();
        }
        ziel.zeile(zeile);
    }
    status.beendet.store(true, Ordering::Relaxed);
}

fn pumpe<R: Read + Send + 'static>(
    kanal: Kanal,
    mut leser: BufReader<R>,
    sender: SyncSender<Zeile>,
    max_zeilenlaenge: usize,
    status: Arc<PumpStatus>,
    ausgabe_abbrechen: Arc<AtomicBool>,
    mut rohstrom: Option<Rohstrom>,
) {
    let mut teiler = ZeilenTeiler::neu(max_zeilenlaenge);
    let mut puffer = [0u8; 8192];
    // Nach der ersten verworfenen Zeile (gleich welchen Kanals) wird nichts
    // mehr zugestellt: Das Ziel erhaelt immer ein lueckenloses Praefix der
    // Ausgabe, nie eine Luecke mitten im Strom. Gelesen (und in den Rohstrom
    // geschrieben) wird weiter.
    let mut verworfen = false;
    loop {
        match leser.read(&mut puffer) {
            Ok(0) => break,
            Ok(anzahl) => {
                if let Some(roh) = rohstrom.as_mut()
                    && let Err(fehler) = roh.schreiben(&puffer[..anzahl])
                {
                    status.merke_fehler(format!("Raw stream {kanal}: {fehler}"));
                    rohstrom = None;
                }
                if verworfen {
                    continue;
                }
                for byte in &puffer[..anzahl] {
                    teiler.fuehre_byte(*byte, &mut |inhalt, zeile_endet| {
                        if !verworfen {
                            verworfen = !sende_zeile(
                                &sender,
                                Zeile {
                                    kanal,
                                    inhalt,
                                    zeile_endet,
                                },
                                &ausgabe_abbrechen,
                                &status.zustellung_beendet,
                            );
                        }
                    });
                }
            }
            Err(fehler) => {
                status.merke_fehler(format!("Read {kanal}: {fehler}"));
                break;
            }
        }
    }
    if !verworfen {
        teiler.abschluss(&mut |inhalt, zeile_endet| {
            verworfen = !sende_zeile(
                &sender,
                Zeile {
                    kanal,
                    inhalt,
                    zeile_endet,
                },
                &ausgabe_abbrechen,
                &status.zustellung_beendet,
            );
        });
    }
    if verworfen {
        status.merke_fehler(format!("{kanal}: lines not delivered to target"));
    }
    if let Some(rohstrom) = rohstrom
        && let Err(fehler) = rohstrom.abschliessen()
    {
        status.merke_fehler(format!("Close raw stream {kanal}: {fehler}"));
    }
    status.kanal_fertig(kanal);
}

/// Stellt eine Zeile zu; `false`, wenn sie verworfen wurde (Zustellung nach
/// abgelaufener Nachlauffrist aufgegeben, Ziel verschwunden oder die andere
/// Pumpe hat schon verworfen). Ein Verwerfen beendet die Zustellung fuer beide
/// Kanaele.
fn sende_zeile(
    sender: &SyncSender<Zeile>,
    zeile: Zeile,
    abbrechen: &AtomicBool,
    zustellung_beendet: &Mutex<bool>,
) -> bool {
    let mut zeile = zeile;
    loop {
        {
            let mut beendet = zustellung_beendet
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *beendet {
                return false;
            }
            match sender.try_send(zeile) {
                Ok(()) => return true,
                Err(std::sync::mpsc::TrySendError::Full(zurueck)) => {
                    if abbrechen.load(Ordering::Relaxed) {
                        *beendet = true;
                        return false;
                    }
                    zeile = zurueck;
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                    *beendet = true;
                    return false;
                }
            }
        }
        // Das Ziel weckt nach jeder entnommenen Zeile per `unpark`; die Frist
        // haelt nur die Pruefung von `abbrechen` lebendig.
        thread::park_timeout(POLL_INTERVALL);
    }
}

struct ZeilenTeiler {
    max: usize,
    puffer: Vec<u8>,
}

impl ZeilenTeiler {
    fn neu(max: usize) -> ZeilenTeiler {
        ZeilenTeiler {
            max,
            puffer: Vec::new(),
        }
    }

    fn fuehre_byte(&mut self, byte: u8, emit: &mut dyn FnMut(Vec<u8>, bool)) {
        if byte == b'\n' {
            let inhalt = std::mem::take(&mut self.puffer);
            emit(inhalt, true);
            return;
        }
        self.puffer.push(byte);
        if self.puffer.len() > self.max {
            let inhalt: Vec<u8> = self.puffer.drain(..self.max).collect();
            emit(inhalt, false);
        }
    }

    fn abschluss(&mut self, emit: &mut dyn FnMut(Vec<u8>, bool)) {
        if !self.puffer.is_empty() {
            let inhalt = std::mem::take(&mut self.puffer);
            emit(inhalt, true);
        }
    }
}

fn beendigung_aus_status(status: &ExitStatus) -> Beendigung {
    if let Some(code) = status.code() {
        Beendigung::ExitCode(code)
    } else if let Some(signal) = status.signal() {
        Beendigung::Signal(signal)
    } else {
        Beendigung::ExitCode(-1)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn kind_aus(mut befehl: Command) -> Kind {
        let child = befehl.spawn().expect("Kind starten");
        Kind {
            pid: child.id(),
            child,
            startzeit: 0,
            beendigung: None,
            nicht_einsammelbar: false,
        }
    }

    /// Eine eingesammelte Wurzel steht nicht mehr als Ueberlebender im Ergebnis.
    #[test]
    fn eingesammelte_wurzel_ist_kein_ueberlebender() {
        let mut kind = kind_aus(Command::new("/bin/true"));
        assert!(
            kind.einsammeln(Instant::now() + Duration::from_secs(5))
                .is_some()
        );
        let pid = kind.pid;
        let mut wache = KindWache::neu(kind, Duration::from_millis(100));
        let aufraeumung = Aufraeumung {
            entfernt: false,
            ueberlebende: vec![pid],
            fehler: None,
        };
        assert!(ueberlebende_aus(&aufraeumung, &mut wache).is_empty());
    }

    /// Nach gescheitertem `einsammeln` wartet `beenden_und_warten` nicht erneut.
    #[test]
    fn wartefrist_ist_null_bei_nicht_einsammelbarer_wurzel() {
        let mut befehl = Command::new("/bin/sleep");
        befehl.arg("3600");
        let mut kind = kind_aus(befehl);
        let frist = Duration::from_secs(30);
        let vorher = kind.wartefrist(frist);
        let eingesammelt = kind.einsammeln(Instant::now() + Duration::from_millis(100));
        let nachher = kind.wartefrist(frist);
        // Erst aufraeumen (eigenes Child-Handle, PID sicher nicht gereapt),
        // damit ein fehlschlagender Assert kein `sleep` hinterlaesst.
        let _ = kind.child.kill();
        let _ = kind.child.wait();
        assert_eq!(vorher, frist);
        assert!(eingesammelt.is_none());
        assert!(kind.nicht_einsammelbar);
        assert_eq!(nachher, Duration::ZERO);
    }

    fn zeile(kanal: Kanal, text: &[u8]) -> Zeile {
        Zeile {
            kanal,
            inhalt: text.to_vec(),
            zeile_endet: true,
        }
    }

    /// Verwirft stdout nach Fristablauf eine Zeile, darf auch stderr danach
    /// nichts mehr zustellen, selbst wenn im Kanal wieder Platz ist.
    #[test]
    fn verwerfen_auf_stdout_beendet_zustellung_auch_fuer_stderr() {
        let (sender, empfaenger) = sync_channel::<Zeile>(1);
        let status = Arc::new(PumpStatus::neu());
        let abbrechen = Arc::new(AtomicBool::new(true));
        sender
            .try_send(zeile(Kanal::Stdout, b"belegt"))
            .expect("Kanal fuellen");

        pumpe(
            Kanal::Stdout,
            BufReader::new(Cursor::new(b"verworfen\n".to_vec())),
            sender.clone(),
            64,
            Arc::clone(&status),
            Arc::clone(&abbrechen),
            None,
        );
        assert_eq!(empfaenger.try_recv().expect("Fuellzeile").inhalt, b"belegt");

        pumpe(
            Kanal::Stderr,
            BufReader::new(Cursor::new(b"danach\n".to_vec())),
            sender,
            64,
            Arc::clone(&status),
            abbrechen,
            None,
        );
        let spaeter: Vec<Zeile> = empfaenger.try_iter().collect();
        assert!(
            spaeter.is_empty(),
            "nach dem Verwerfen zugestellt: {spaeter:?}"
        );
        let fehler = status.fehler_holen();
        assert!(
            fehler.iter().any(|text| text.starts_with("stdout")),
            "{fehler:?}"
        );
        assert!(
            fehler.iter().any(|text| text.starts_with("stderr")),
            "{fehler:?}"
        );
    }
}
