//! Werkzeug-Kind: der versteckte kalnor-Werkzeugmodus, gestartet ueber
//! Trampolin und Lauf-cgroup in einer Lese-Sandbox ohne Netz.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kalnor_runner::{
    Abbruch, LaufCgroup, PidDatei, ProzessStat, TRAMPOLIN_HANDSCHLAG, TRAMPOLIN_MARKER,
};
use kalnor_sandbox::{Haertung, LeseSandbox, LeseSandboxFehler, SECCOMP_FD, SeccompDatei};
use kalnor_workcopy::{Arbeitskopie, SperrWache};
use serde_json::Value;

use crate::fehler::ProviderFehler;
use crate::groesse::{BESUCHS_GRENZE, groesse_pruefen};
use crate::profil::Zugriff;
use crate::schleife::ProviderLaufSpez;
use crate::werkzeug::{
    WERKZEUG_MARKER, WERKZEUG_MARKER_AUSFUEHREN, WERKZEUG_MARKER_SCHREIBEN, WerkzeugAnfrage,
    WerkzeugAntwort, ZEILE_GRENZE,
};

/// Pfad des bwrap-Programms.
const BWRAP: &str = "/usr/bin/bwrap";
/// Frist fuer den Trampolin-Beitritt.
const BEITRITT_FRIST: Duration = Duration::from_secs(5);
/// Obergrenze fuer gesammelte stderr-Bytes des Kinds.
const STDERR_GRENZE: usize = 64 * 1024;
/// Poll-Intervall fuer Warteschleifen.
const POLL_INTERVALL: Duration = Duration::from_millis(20);
/// Abstand der Groessenpruefung von `oben`, solange ein Befehl laeuft.
const GROESSEN_INTERVALL: Duration = Duration::from_secs(5);
/// Werkzeuge, nach denen `oben` gewachsen sein kann.
const SCHREIBENDE_WERKZEUGE: [&str; 3] = ["write_file", "replace_file", "execute_command"];

/// Eine Zeile vom Kind oder der Grund, warum keine mehr gelesen wird.
#[derive(Debug, Clone, PartialEq, Eq)]
enum KindZeile {
    /// Eine vollstaendige Zeile ohne Zeilenende.
    Text(String),
    /// Die Zeile ueberschritt `ZEILE_GRENZE`; das Lesen wurde abgebrochen.
    ZuLang,
    /// Die Zeile war kein gueltiges UTF-8.
    KeinUtf8,
}

/// Ergebnis einer Werkzeug-Ausfuehrung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WerkzeugErgebnis {
    /// Textausgabe des Werkzeugs bei Erfolg (leer bei Fehler).
    pub inhalt: String,
    /// Fehlermeldung, falls das Werkzeug fehlgeschlagen ist.
    pub fehler: Option<String>,
    /// Exit-Code fuer das Ledger bei einem Fehler-Ergebnis (z. B. 124 bei
    /// Fristablauf eines Befehls); ohne Angabe gilt 1.
    pub exit_code: Option<i64>,
}

fn anfrage_bauen(
    id: u64,
    name: &str,
    argumente: &Value,
    geheimnisdateien_frei: bool,
) -> WerkzeugAnfrage {
    let text_von = |schluessel: &str| {
        argumente
            .get(schluessel)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    WerkzeugAnfrage {
        id,
        werkzeug: name.to_owned(),
        pfad: text_von("path").unwrap_or_default(),
        muster: text_von("pattern"),
        offset: argumente.get("offset").and_then(Value::as_u64),
        limit: argumente.get("limit").and_then(Value::as_u64),
        inhalt: text_von("content"),
        alt: text_von("old"),
        neu: text_von("new"),
        befehl: text_von("command"),
        timeout_s: argumente.get("timeout_s").and_then(Value::as_u64),
        line_numbers: argumente.get("line_numbers").and_then(Value::as_bool),
        case_insensitive: argumente.get("case_insensitive").and_then(Value::as_bool),
        regex: argumente.get("regex").and_then(Value::as_bool),
        file_glob: text_von("file_glob"),
        max_chars: argumente.get("max_chars").and_then(Value::as_u64),
        max_depth: argumente.get("max_depth").and_then(Value::as_u64),
        geheimnisdateien_frei,
    }
}

/// Lebender Werkzeug-Kindprozess in einer eigenen Lauf-cgroup.
pub struct WerkzeugKind {
    kind: Option<Child>,
    stdin: Option<ChildStdin>,
    antworten: Option<Receiver<KindZeile>>,
    naechste_id: u64,
    oben_grenze: u64,
    schreibt: bool,
    geheimnisdateien_frei: bool,
    lese_faden: Option<JoinHandle<()>>,
    stderr_faden: Option<JoinHandle<()>>,
    stderr_puffer: Arc<Mutex<Vec<u8>>>,
    cgroup: LaufCgroup,
    pid_datei: Option<PathBuf>,
    arbeitskopie: Option<Arbeitskopie>,
    sperre: Option<SperrWache>,
    /// Programmdatei des seccomp-Filters; wird mit dem Kind entfernt.
    _seccomp: Option<SeccompDatei>,
    /// `beenden` lief schon; spaetere Aufrufe sind No-Ops.
    beendet: bool,
}

impl WerkzeugKind {
    /// Startet das Kind ueber Trampolin und bwrap in der Lese-Sandbox.
    ///
    /// # Errors
    ///
    /// Liefert `ProviderFehler`, wenn `bwrap`, `seccomp`, Arbeitskopie,
    /// Lauf-cgroup, PID-Datei oder der Kindstart fehlschlagen.
    pub fn starten(spez: &ProviderLaufSpez) -> Result<WerkzeugKind, ProviderFehler> {
        pruefe_bwrap_overlay()?;
        // Ohne Filter startet das Kind nie: auf nicht unterstuetzten
        // Architekturen scheitert schon das Anlegen mit klarer Meldung.
        let seccomp = SeccompDatei::anlegen(&laufverzeichnis(), &spez.run_id.to_string())
            .map_err(|fehler| ProviderFehler::Werkzeug(fehler.to_string()))?;
        let (arbeitskopie, sperre, bwrap_argumente) = arbeitskopie_und_argumente(spez)?;
        let cgroup = LaufCgroup::vorbereiten_mit_rueckfall(&spez.run_id, &spez.cgroup_wurzel)
            .map_err(|fehler| ProviderFehler::Werkzeug(fehler.to_string()))?;

        let supervisor_pid = std::process::id();
        let supervisor_startzeit = ProzessStat::lesen(supervisor_pid)
            .map_err(|fehler| ProviderFehler::Werkzeug(fehler.to_string()))?
            .startzeit;
        if let Some(pfad) = &spez.pid_datei {
            PidDatei::schreiben(
                pfad,
                PidDatei {
                    cgroup_pfad: cgroup.pfad().to_path_buf(),
                    supervisor_pid,
                    supervisor_startzeit,
                    kind_pid: 0,
                    kind_startzeit: 0,
                },
            )
            .map_err(|fehler| ProviderFehler::Werkzeug(fehler.to_string()))?;
        }

        let mut befehl = Command::new(&spez.programm);
        befehl.arg(TRAMPOLIN_MARKER);
        befehl.arg(cgroup.pfad());
        befehl.arg("--");
        let (starter, starter_argumente) = seccomp.aufruf(Path::new(BWRAP), &bwrap_argumente);
        befehl.arg(starter);
        befehl.args(&starter_argumente);
        befehl.current_dir(&spez.arbeitsverzeichnis);
        befehl.env_clear();
        setze_werkzeug_umgebung(&mut befehl, spez);
        befehl.process_group(0);
        befehl.stdin(Stdio::piped());
        befehl.stdout(Stdio::piped());
        befehl.stderr(Stdio::piped());
        let kind = befehl
            .spawn()
            .map_err(|fehler| ProviderFehler::Werkzeug(fehler.to_string()))?;

        let mut kind_objekt = WerkzeugKind::uebernehmen(
            kind,
            cgroup,
            spez.pid_datei.clone(),
            arbeitskopie,
            sperre,
            spez.oben_grenze,
            spez.zugriff.schreibt(),
        )?;
        kind_objekt._seccomp = Some(seccomp);
        kind_objekt.geheimnisdateien_frei = spez.geheimnisdateien_frei;
        kind_objekt.warte_auf_beitritt()?;

        let kind_pid = kind_objekt
            .kind
            .as_ref()
            .map(|kind| kind.id())
            .ok_or_else(|| ProviderFehler::Werkzeug("Kind verschwunden".to_owned()))?;
        let kind_startzeit = ProzessStat::lesen(kind_pid)
            .map_err(|fehler| ProviderFehler::Werkzeug(fehler.to_string()))?
            .startzeit;
        if let Some(pfad) = &kind_objekt.pid_datei {
            PidDatei::schreiben(
                pfad,
                PidDatei {
                    cgroup_pfad: kind_objekt.cgroup.pfad().to_path_buf(),
                    supervisor_pid,
                    supervisor_startzeit,
                    kind_pid,
                    kind_startzeit,
                },
            )
            .map_err(|fehler| ProviderFehler::Werkzeug(fehler.to_string()))?;
        }
        Ok(kind_objekt)
    }

    /// Uebernimmt einen gestarteten Kindprozess: nimmt seine Pipes und startet
    /// die Lese-Faeden.
    fn uebernehmen(
        mut kind: Child,
        cgroup: LaufCgroup,
        pid_datei: Option<PathBuf>,
        arbeitskopie: Option<Arbeitskopie>,
        sperre: Option<SperrWache>,
        oben_grenze: u64,
        schreibt: bool,
    ) -> Result<WerkzeugKind, ProviderFehler> {
        let stdout = kind
            .stdout
            .take()
            .ok_or_else(|| ProviderFehler::Werkzeug("stdout missing".to_owned()))?;
        let stderr = kind
            .stderr
            .take()
            .ok_or_else(|| ProviderFehler::Werkzeug("stderr missing".to_owned()))?;
        let stdin = kind
            .stdin
            .take()
            .ok_or_else(|| ProviderFehler::Werkzeug("stdin missing".to_owned()))?;

        let (sender, empfangen) = sync_channel::<KindZeile>(8);
        let lese_faden = thread::spawn(move || lese_stdout(stdout, sender));
        let stderr_puffer = Arc::new(Mutex::new(Vec::new()));
        let stderr_ziel = Arc::clone(&stderr_puffer);
        let stderr_faden = thread::spawn(move || lese_stderr(stderr, stderr_ziel));

        Ok(WerkzeugKind {
            kind: Some(kind),
            stdin: Some(stdin),
            antworten: Some(empfangen),
            naechste_id: 0,
            oben_grenze,
            schreibt,
            geheimnisdateien_frei: false,
            lese_faden: Some(lese_faden),
            stderr_faden: Some(stderr_faden),
            stderr_puffer,
            cgroup,
            pid_datei,
            arbeitskopie,
            sperre,
            _seccomp: None,
            beendet: false,
        })
    }

    fn warte_auf_beitritt(&mut self) -> Result<(), ProviderFehler> {
        let erste = match self
            .antworten
            .as_ref()
            .and_then(|empfang| empfang.recv_timeout(BEITRITT_FRIST).ok())
        {
            Some(KindZeile::Text(text)) => text,
            Some(_) | None => {
                return Err(ProviderFehler::Werkzeug(format!(
                    "Trampoline cgroup join missing{}",
                    self.stderr_hinweis()
                )));
            }
        };
        let erwartet = String::from_utf8_lossy(TRAMPOLIN_HANDSCHLAG)
            .trim_end_matches('\n')
            .to_owned();
        if erste != erwartet {
            return Err(ProviderFehler::Werkzeug(format!(
                "unerwarteter Trampolin-Beitritt: {erste}"
            )));
        }
        Ok(())
    }

    /// Fuehrt ein Werkzeug aus und wartet mit Frist auf die Antwort. Das
    /// Warten bricht ab, sobald `abbruch` gesetzt ist. Jede Abweichung vom
    /// Zeilenprotokoll (zu lange Zeile, ungueltiges JSON, Antwort ohne passende
    /// Anfrage) beendet das Kind und liefert einen Fehler.
    ///
    /// # Errors
    ///
    /// Liefert `ProviderFehler::Abgebrochen`, `ProviderFehler::Zeitueberschritten`
    /// oder `ProviderFehler::Werkzeug`, wenn Kommunikation, Frist, Groessengrenze
    /// oder Zeilenprotokoll verletzt werden.
    pub fn ausfuehren(
        &mut self,
        name: &str,
        argumente: &Value,
        frist: Duration,
        abbruch: &Abbruch,
    ) -> Result<WerkzeugErgebnis, ProviderFehler> {
        let ende = Instant::now() + frist;
        self.naechste_id += 1;
        let id = self.naechste_id;
        let anfrage = anfrage_bauen(id, name, argumente, self.geheimnisdateien_frei);

        // Zwischen zwei Anfragen darf das Kind nichts senden.
        match self.antworten.as_ref().map(Receiver::try_recv) {
            Some(Err(TryRecvError::Empty)) => {}
            Some(Ok(_)) => return Err(self.verletzung("Line received without request")),
            Some(Err(TryRecvError::Disconnected)) | None => return Err(self.kind_beendet()),
        }

        let mut zeile = serde_json::to_string(&anfrage)?;
        zeile.push('\n');
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| ProviderFehler::Werkzeug("Child stdin missing".to_owned()))?;
        if abbruch.ist_gesetzt() {
            return Err(ProviderFehler::Abgebrochen);
        }
        if Instant::now() >= ende {
            return Err(ProviderFehler::Zeitueberschritten);
        }
        stdin
            .write_all(zeile.as_bytes())
            .map_err(|fehler| ProviderFehler::Werkzeug(fehler.to_string()))?;
        stdin
            .flush()
            .map_err(|fehler| ProviderFehler::Werkzeug(fehler.to_string()))?;

        let antwort = self.antwort_empfangen(id, name, frist, ende, abbruch)?;
        if SCHREIBENDE_WERKZEUGE.contains(&name) {
            self.oben_pruefen()?;
        }
        let fehler = if antwort.ok {
            None
        } else {
            Some(antwort.inhalt.clone())
        };
        Ok(WerkzeugErgebnis {
            exit_code: if antwort.ok { None } else { antwort.exit_code },
            inhalt: if antwort.ok {
                antwort.inhalt
            } else {
                String::new()
            },
            fehler,
        })
    }

    fn antwort_empfangen(
        &mut self,
        id: u64,
        name: &str,
        frist: Duration,
        ende: Instant,
        abbruch: &Abbruch,
    ) -> Result<WerkzeugAntwort, ProviderFehler> {
        let mut naechste_groesse = Instant::now() + GROESSEN_INTERVALL;
        let empfangen = loop {
            if abbruch.ist_gesetzt() {
                return Err(ProviderFehler::Abgebrochen);
            }
            match self.antworten.as_ref().map(|e| {
                e.recv_timeout(POLL_INTERVALL.min(ende.saturating_duration_since(Instant::now())))
            }) {
                Some(Ok(zeile)) => break zeile,
                Some(Err(RecvTimeoutError::Timeout)) => {}
                Some(Err(RecvTimeoutError::Disconnected)) | None => {
                    return Err(self.kind_beendet());
                }
            }
            let jetzt = Instant::now();
            if jetzt >= ende {
                return Err(ProviderFehler::Werkzeug(format!(
                    "Tool response missing (timeout of {} s)",
                    frist.as_secs()
                )));
            }
            if name == "execute_command" && jetzt >= naechste_groesse {
                naechste_groesse = jetzt + GROESSEN_INTERVALL;
                self.oben_pruefen()?;
            }
        };
        let antwort_text = match empfangen {
            KindZeile::Text(text) => text,
            KindZeile::ZuLang => {
                return Err(self.verletzung(&format!(
                    "Response line longer than {} KiB",
                    ZEILE_GRENZE / 1024
                )));
            }
            KindZeile::KeinUtf8 => return Err(self.verletzung("Response line is not valid UTF-8")),
        };
        let antwort: WerkzeugAntwort = match serde_json::from_str(&antwort_text) {
            Ok(antwort) => antwort,
            Err(fehler) => {
                return Err(self.verletzung(&format!("Invalid JSON in response: {fehler}")));
            }
        };
        if antwort.id != id {
            return Err(self.verletzung(&format!(
                "Unexpected response (id {}, expected {id})",
                antwort.id
            )));
        }
        Ok(antwort)
    }

    /// Prueft die Groesse von `oben`; bei Ueberschreitung wird das Kind
    /// beendet und der Fehler geliefert.
    fn oben_pruefen(&mut self) -> Result<(), ProviderFehler> {
        if !self.schreibt {
            return Ok(());
        }
        let Some(arbeitskopie) = &self.arbeitskopie else {
            return Ok(());
        };
        match groesse_pruefen(arbeitskopie.oben(), self.oben_grenze, BESUCHS_GRENZE) {
            Ok(_) => Ok(()),
            Err(fehler) => {
                let _ = self.beenden(Duration::from_secs(5));
                Err(ProviderFehler::Werkzeug(fehler.to_string()))
            }
        }
    }

    /// Beendet das Kind nach einer Abweichung vom Protokoll.
    fn verletzung(&mut self, grund: &str) -> ProviderFehler {
        let _ = self.beenden(Duration::from_secs(5));
        ProviderFehler::Werkzeug(format!("Protocol violation in tool child: {grund}"))
    }

    /// Fehler fuer ein Kind, das ohne Antwort beendet ist.
    fn kind_beendet(&self) -> ProviderFehler {
        ProviderFehler::Werkzeug(format!("Tool child exited{}", self.stderr_hinweis()))
    }

    /// Letzte Meldung des Kinds auf stderr als Zusatz fuer Fehlertexte.
    fn stderr_hinweis(&self) -> String {
        let text = self.stderr_text();
        let text = text.trim();
        if text.is_empty() {
            return String::new();
        }
        let start = text.len().saturating_sub(300);
        let mut start = start;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        format!(" ({})", &text[start..])
    }

    /// Liefert die bisher gesammelte stderr-Ausgabe als Text.
    #[must_use]
    pub fn stderr_text(&self) -> String {
        match self.stderr_puffer.lock() {
            Ok(puffer) => String::from_utf8_lossy(&puffer).into_owned(),
            Err(_) => String::new(),
        }
    }

    /// Beendet das Kind ueber `cgroup.kill`, wartet auf Leerlaufen und
    /// entfernt die Lauf-cgroup. Idempotent.
    ///
    /// # Errors
    ///
    /// Liefert `ProviderFehler::Werkzeug`, wenn `cgroup.kill`, das Leerlaufen
    /// oder das Entfernen der Lauf-cgroup fehlschlaegt.
    pub fn beenden(&mut self, frist: Duration) -> Result<(), ProviderFehler> {
        if self.beendet {
            return Ok(());
        }
        self.beendet = true;
        let _ = (&self.arbeitskopie, &self.sperre);
        self.stdin = None;
        // Fehler von cgroup.kill und ein nicht bestaetigtes Leerlaufen werden
        // gemeldet (der Lauf endet dann als Fehler), aber erst nach dem
        // vollstaendigen Aufraeumen.
        let mut meldung: Option<String> = None;
        let kind_pgid = self.kind.as_ref().map_or(0, Child::id);
        if self.cgroup.ist_prozessgruppe() {
            if kind_pgid != 0
                && let Err(fehler) = LaufCgroup::prozessgruppe_kill(kind_pgid)
            {
                meldung = Some(format!("process-group kill failed: {fehler}"));
            }
        } else if let Err(fehler) = self.cgroup.kill()
            && self.cgroup.existiert()
        {
            meldung = Some(format!("cgroup.kill failed: {fehler}"));
        }
        if let Some(mut kind) = self.kind.take() {
            // Zusaetzlich der direkte Kill: greift auch, wenn die cgroup-Datei
            // nicht beschreibbar ist.
            let _ = kind.kill();
            let ende = Instant::now() + frist;
            loop {
                if kind.try_wait().ok().flatten().is_some() {
                    break;
                }
                if Instant::now() >= ende {
                    break;
                }
                thread::sleep(POLL_INTERVALL);
            }
        }
        if self.cgroup.ist_prozessgruppe() {
            if kind_pgid != 0 && !LaufCgroup::prozessgruppe_warte_auf_leer(kind_pgid, frist) {
                meldung.get_or_insert_with(|| {
                    "Tool child process group did not become empty".to_owned()
                });
            }
        } else {
            match self.cgroup.warte_auf_leer(frist) {
                Ok(true) => {}
                Ok(false) if !self.cgroup.existiert() => {}
                Ok(false) => {
                    meldung.get_or_insert_with(|| "Run cgroup did not become empty".to_owned());
                }
                Err(fehler) if self.cgroup.existiert() => {
                    meldung.get_or_insert_with(|| {
                        format!("Run cgroup emptiness could not be confirmed: {fehler}")
                    });
                }
                Err(_) => {}
            }
            let _ = self.cgroup.entfernen();
        }
        warte_auf_faden(self.lese_faden.take(), frist);
        warte_auf_faden(self.stderr_faden.take(), frist);
        meldung.map_or(Ok(()), |m| Err(ProviderFehler::Werkzeug(m)))
    }
}

impl Drop for WerkzeugKind {
    fn drop(&mut self) {
        let _ = self.beenden(Duration::from_secs(5));
    }
}

impl crate::schleife::WerkzeugAusfuehrer for WerkzeugKind {
    fn ausfuehren(
        &mut self,
        name: &str,
        argumente: &Value,
        frist: Duration,
        abbruch: &Abbruch,
    ) -> Result<WerkzeugErgebnis, ProviderFehler> {
        WerkzeugKind::ausfuehren(self, name, argumente, frist, abbruch)
    }

    fn beenden(&mut self, frist: Duration) -> Result<(), ProviderFehler> {
        WerkzeugKind::beenden(self, frist)
    }

    fn cgroup_pfad(&self) -> Option<PathBuf> {
        (!self.cgroup.ist_prozessgruppe()).then(|| self.cgroup.pfad().to_path_buf())
    }
}

/// Arbeitskopie, Sperre und bwrap-Argumente eines Werkzeug-Kinds.
type ArbeitskopieVorbereitung = (
    Option<Arbeitskopie>,
    Option<SperrWache>,
    Vec<std::ffi::OsString>,
);

/// Ermittelt Arbeitskopie, Sperre und bwrap-Argumente in einem Schritt.
fn arbeitskopie_und_argumente(
    spez: &ProviderLaufSpez,
) -> Result<ArbeitskopieVorbereitung, ProviderFehler> {
    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| ProviderFehler::Bedienung("HOME not set".to_owned()))?;
    // Schluessel der Arbeitskopie: zuerst workcopy_id, dann geerbte Unterhaltungs-AK,
    // sonst die Session-ID des Laufs.
    let session = match spez
        .workcopy_id
        .as_deref()
        .or(spez.arbeitskopie_schluessel.as_deref())
    {
        Some(id) => id,
        None => spez
            .session_id_aktuell
            .as_deref()
            .ok_or_else(|| ProviderFehler::Werkzeug("Session ID missing".to_owned()))?,
    };

    let (arbeitskopie, sperre) = match spez.daten_wurzel.as_deref() {
        Some(wurzel) => match spez.zugriff {
            Zugriff::Kein | Zugriff::Lesen => {
                match Arbeitskopie::oeffnen(wurzel, session, &spez.arbeitsverzeichnis) {
                    Ok(ak) => {
                        // Gemeinsame Sperre: Leser sehen nie einen halb uebernommenen Stand.
                        let wache = ak
                            .sperren_gemeinsam()
                            .map_err(|fehler| ProviderFehler::Werkzeug(fehler.to_string()))?;
                        (Some(ak), Some(wache))
                    }
                    Err(kalnor_workcopy::ArbeitskopieFehler::Fehlt(_)) => (None, None),
                    Err(fehler) => return Err(ProviderFehler::Werkzeug(fehler.to_string())),
                }
            }
            Zugriff::Schreiben | Zugriff::Ausfuehren => {
                let ak = match Arbeitskopie::oeffnen(wurzel, session, &spez.arbeitsverzeichnis) {
                    Ok(ak) => ak,
                    Err(kalnor_workcopy::ArbeitskopieFehler::Fehlt(_)) => {
                        Arbeitskopie::anlegen(wurzel, session, &spez.arbeitsverzeichnis)
                            .map_err(|fehler| ProviderFehler::Werkzeug(fehler.to_string()))?
                    }
                    Err(fehler) => return Err(ProviderFehler::Werkzeug(fehler.to_string())),
                };
                let wache = ak
                    .sperren()
                    .map_err(|fehler| ProviderFehler::Werkzeug(fehler.to_string()))?;
                (Some(ak), Some(wache))
            }
        },
        None => (None, None),
    };

    let mut sandbox = sandbox_beschreibung(
        home,
        spez.arbeitsverzeichnis.clone(),
        &spez.programm,
        spez.zugriff,
    );
    if let Some(ak) = &arbeitskopie {
        sandbox.overlay_oben = Some(ak.oben().to_path_buf());
        if spez.zugriff.schreibt() {
            sandbox.overlay_arbeit = Some(ak.arbeit().to_path_buf());
        }
    }
    sandbox.etc_schmal = spez.zugriff.fuehrt_aus();
    sandbox.toolchain = spez.toolchain.clone();
    sandbox.ausblenden = spez.ausblenden.clone();
    let basis_kanon = std::fs::canonicalize(&spez.arbeitsverzeichnis)
        .unwrap_or_else(|_| spez.arbeitsverzeichnis.clone());
    for (pfad, _) in &spez.lese_ordner {
        if *pfad != basis_kanon
            && !pfad.starts_with(&basis_kanon)
            && !sandbox.nur_lesen.contains(pfad)
        {
            sandbox.nur_lesen.push(pfad.clone());
        }
    }
    let marker = match spez.zugriff {
        Zugriff::Kein | Zugriff::Lesen => WERKZEUG_MARKER,
        Zugriff::Schreiben => WERKZEUG_MARKER_SCHREIBEN,
        Zugriff::Ausfuehren => WERKZEUG_MARKER_AUSFUEHREN,
    };
    let argumente = vec![std::ffi::OsString::from(marker)];
    let bwrap = sandbox
        .bwrap_argumente_mit(aeussere_haertung(spez.zugriff), &spez.programm, &argumente)
        .map_err(|fehler: LeseSandboxFehler| ProviderFehler::Werkzeug(fehler.to_string()))?;
    Ok((arbeitskopie, sperre, bwrap))
}

/// Haertung des aeusseren bwrap je Stufe. Lesen und Schreiben fuehren keine
/// Befehle aus: dort sind weitere User-Namespaces gesperrt. Ausfuehren braucht
/// sie im Aeusseren fuer die innere Sandbox, die sie dann im Befehl sperrt.
/// Der seccomp-Filter (Sperrliste, siehe `kalnor_sandbox::seccomp`) gilt in
/// allen Stufen und vererbt sich auf das innere bwrap und die Befehle; das
/// Programm erreicht bwrap ueber den Deskriptor [`SECCOMP_FD`].
#[must_use]
pub fn aeussere_haertung(zugriff: Zugriff) -> Haertung {
    Haertung {
        userns_sperren: !zugriff.fuehrt_aus(),
        neue_sitzung: true,
        seccomp_fd: Some(SECCOMP_FD),
    }
}

/// Privates Verzeichnis fuer die seccomp-Programmdatei: das Laufzeitverzeichnis
/// des Nutzers (`XDG_RUNTIME_DIR`, Modus 0700), sonst das Temp-Verzeichnis.
fn laufverzeichnis() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|pfad| pfad.is_absolute() && pfad.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

/// Prueft vor dem Start, dass bwrap Overlays beherrscht (Version >= 0.11).
fn pruefe_bwrap_overlay() -> Result<(), ProviderFehler> {
    let ausgabe = std::process::Command::new(BWRAP)
        .arg("--version")
        .output()
        .map_err(|fehler| ProviderFehler::Werkzeug(format!("Cannot execute bwrap: {fehler}")))?;
    if !ausgabe.status.success() {
        return Err(ProviderFehler::Werkzeug(format!(
            "bwrap --version scheiterte: {}",
            String::from_utf8_lossy(&ausgabe.stderr)
        )));
    }
    let text = String::from_utf8_lossy(&ausgabe.stdout);
    let version = text
        .split_whitespace()
        .find_map(|teil| {
            let zahlen: Vec<u64> = teil
                .split('.')
                .filter_map(|zahl| zahl.parse::<u64>().ok())
                .collect();
            if zahlen.len() >= 2 {
                Some((zahlen[0], zahlen[1]))
            } else {
                None
            }
        })
        .ok_or_else(|| ProviderFehler::Werkzeug("Cannot read bwrap version".to_owned()))?;
    if version.0 > 0 || version.1 >= 11 {
        Ok(())
    } else {
        Err(ProviderFehler::Werkzeug(format!(
            "bwrap {}.{} is too old; overlays require at least 0.11",
            version.0, version.1
        )))
    }
}

/// Setzt die bereinigte Umgebung des Werkzeug-Kinds.
fn setze_werkzeug_umgebung(befehl: &mut Command, spez: &ProviderLaufSpez) {
    if !spez.lese_ordner.is_empty() {
        let eintraege: Vec<serde_json::Value> = spez
            .lese_ordner
            .iter()
            .map(|(pfad, rekursiv)| {
                serde_json::json!({
                    "path": pfad.to_string_lossy(),
                    "recursive": rekursiv,
                })
            })
            .collect();
        if let Ok(json_text) = serde_json::to_string(&eintraege) {
            befehl.env("KALNOR_TOOL_READ_DIRS", json_text);
        }
    }
    if !spez.zugriff.fuehrt_aus() {
        return;
    }
    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from);
    if let Some(home) = home {
        befehl.env("HOME", &home);
    }
    // Toolchain-Ordner namens `bin` (z. B. ~/.cargo/bin) stehen vorn im PATH,
    // sonst findet die Shell cargo und rustc nicht.
    let mut pfad_teile: Vec<String> = spez
        .toolchain
        .iter()
        .filter(|pfad| pfad.file_name().is_some_and(|name| name == "bin"))
        .map(|pfad| pfad.to_string_lossy().into_owned())
        .collect();
    pfad_teile.push("/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_owned());
    befehl.env("PATH", pfad_teile.join(":"));
    befehl.env("LANG", "C.UTF-8");
    befehl.env("TERM", "dumb");
    if let Some(home) = std::env::var_os("HOME") {
        befehl.env("CARGO_HOME", Path::new(&home).join(".cargo"));
        befehl.env("RUSTUP_HOME", Path::new(&home).join(".rustup"));
    }
    befehl.env("CARGO_NET_OFFLINE", "true");
    befehl.env("NO_COLOR", "1");
    befehl.env("npm_config_offline", "true");
    befehl.env("PIP_NO_INDEX", "1");
    befehl.env("GIT_OPTIONAL_LOCKS", "0");
}

/// Liest Zeilen vom Kind mit fester Obergrenze: Eine Zeile ueber
/// `ZEILE_GRENZE` wird nie vollstaendig gepuffert, sondern meldet `ZuLang`
/// und beendet das Lesen.
fn lese_stdout(stdout: ChildStdout, sender: SyncSender<KindZeile>) {
    lese_zeilen(stdout, ZEILE_GRENZE, &sender);
}

fn lese_zeilen(quelle: impl Read, grenze: usize, sender: &SyncSender<KindZeile>) {
    let mut reader = BufReader::new(quelle);
    let mut zeile: Vec<u8> = Vec::new();
    loop {
        let (fertig, verbraucht) = {
            let puffer = match reader.fill_buf() {
                Ok([]) => return,
                Ok(puffer) => puffer,
                Err(fehler) if fehler.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return,
            };
            match puffer.iter().position(|byte| *byte == b'\n') {
                Some(index) => {
                    zeile.extend_from_slice(&puffer[..index]);
                    (true, index + 1)
                }
                None => {
                    zeile.extend_from_slice(puffer);
                    (false, puffer.len())
                }
            }
        };
        reader.consume(verbraucht);
        if zeile.len() > grenze {
            let _ = sender.send(KindZeile::ZuLang);
            return;
        }
        if fertig {
            while zeile.last() == Some(&b'\r') {
                zeile.pop();
            }
            let nachricht = match String::from_utf8(std::mem::take(&mut zeile)) {
                Ok(text) => KindZeile::Text(text),
                Err(_) => KindZeile::KeinUtf8,
            };
            if sender.send(nachricht).is_err() {
                return;
            }
        }
    }
}

fn lese_stderr(stderr: ChildStderr, puffer: Arc<Mutex<Vec<u8>>>) {
    let mut reader = BufReader::new(stderr);
    let mut pufferstueck = [0_u8; 8192];
    loop {
        match reader.read(&mut pufferstueck) {
            Ok(0) => break,
            Ok(anzahl) => {
                if let Ok(mut ziel) = puffer.lock()
                    && ziel.len() < STDERR_GRENZE
                {
                    let frei = STDERR_GRENZE - ziel.len();
                    ziel.extend_from_slice(&pufferstueck[..anzahl.min(frei)]);
                }
            }
            Err(_) => break,
        }
    }
}

fn warte_auf_faden(faden: Option<JoinHandle<()>>, frist: Duration) {
    let Some(faden) = faden else {
        return;
    };
    if faden.is_finished() {
        let _ = faden.join();
        return;
    }
    let ende = Instant::now() + frist;
    loop {
        if faden.is_finished() {
            let _ = faden.join();
            return;
        }
        if Instant::now() >= ende {
            return;
        }
        thread::sleep(POLL_INTERVALL);
    }
}

/// Baut die Lese-Sandbox-Beschreibung als eigene Funktion, damit sie sich
/// unabhaengig testen laesst.
#[must_use]
pub fn sandbox_beschreibung(
    home: PathBuf,
    arbeitsverzeichnis: PathBuf,
    programm: &Path,
    zugriff: Zugriff,
) -> LeseSandbox {
    let mut nur_lesen = Vec::new();
    let programm_kanonisch =
        std::fs::canonicalize(programm).unwrap_or_else(|_| programm.to_path_buf());
    if !programm_kanonisch.starts_with("/usr") {
        nur_lesen.push(programm_kanonisch);
    }
    LeseSandbox {
        home,
        arbeitsverzeichnis,
        arbeitsverzeichnis_schreibbar: zugriff.schreibt(),
        nur_lesen,
        lesen_schreiben: Vec::new(),
        verboten: Vec::new(),
        netz: false,
        overlay_oben: None,
        overlay_arbeit: None,
        etc_schmal: false,
        arbeitsverzeichnis_leer: false,
        abbildungen: Vec::new(),
        abbildungen_ro: Vec::new(),
        arbeitsverzeichnis_quelle: None,
        arbeitsverzeichnis_ro: Vec::new(),
        ausblenden: Vec::new(),
        toolchain: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::{KindZeile, lese_zeilen, sandbox_beschreibung};
    use crate::profil::Zugriff;
    use std::io::Cursor;
    use std::sync::mpsc::sync_channel;

    use super::{WerkzeugKind, aeussere_haertung};
    use crate::fehler::ProviderFehler;
    use kalnor_runner::{Abbruch, LaufCgroup};
    use serde_json::json;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// Ein Kind, das ein Shell-Skript statt des echten Werkzeugmodus ausfuehrt:
    /// so laesst sich jede Abweichung vom Protokoll nachstellen, ohne die
    /// Sandbox zu brauchen (die cgroup ist eine Attrappe).
    fn falsches_kind(skript: &str) -> (tempfile::TempDir, WerkzeugKind) {
        let dir = tempfile::tempdir().unwrap();
        // Attrappe: eine leere cgroup.
        std::fs::write(dir.path().join("cgroup.events"), "populated 0\n").unwrap();
        let kind = Command::new("/usr/bin/sh")
            .arg("-c")
            .arg(skript)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let kind = WerkzeugKind::uebernehmen(
            kind,
            LaufCgroup::aus_pfad(dir.path().to_path_buf()),
            None,
            None,
            None,
            1024,
            false,
        )
        .unwrap();
        (dir, kind)
    }

    /// Fuehrt `programm` mit der echten aeusseren Sandbox-Beschreibung und
    /// Haertung der Stufe aus (statt des Werkzeugmodus).
    fn in_aeusserer_sandbox(zugriff: Zugriff, programm: &str, args: &[&str]) -> Option<String> {
        if !std::path::Path::new("/usr/bin/bwrap").is_file() {
            eprintln!("/usr/bin/bwrap fehlt, Test uebersprungen");
            return None;
        }
        let t = tempfile::tempdir().unwrap();
        let wurzel = t.path().canonicalize().unwrap();
        let home = wurzel.join("home");
        let projekt = home.join("projekt");
        std::fs::create_dir_all(&projekt).unwrap();
        let sandbox = sandbox_beschreibung(
            home,
            projekt,
            std::path::Path::new("/usr/bin/true"),
            zugriff,
        );
        let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
        let bwrap = sandbox
            .bwrap_argumente_mit(
                aeussere_haertung(zugriff),
                std::path::Path::new(programm),
                &args,
            )
            .unwrap();
        let seccomp = kalnor_sandbox::SeccompDatei::anlegen(t.path(), "test").unwrap();
        let (starter, starter_argumente) =
            seccomp.aufruf(std::path::Path::new("/usr/bin/bwrap"), &bwrap);
        let ausgang = Command::new(starter)
            .args(starter_argumente)
            .output()
            .unwrap();
        Some(format!(
            "rc={:?} {}{}",
            ausgang.status.code(),
            String::from_utf8_lossy(&ausgang.stdout),
            String::from_utf8_lossy(&ausgang.stderr)
        ))
    }

    #[test]
    fn unshare_ur_scheitert_in_lesen_und_schreiben_aber_nicht_im_aeusseren_der_ausfuehren_stufe() {
        if !std::path::Path::new("/usr/bin/unshare").is_file() {
            return;
        }
        for zugriff in [Zugriff::Lesen, Zugriff::Schreiben] {
            let Some(ausgabe) =
                in_aeusserer_sandbox(zugriff, "/usr/bin/unshare", &["-Ur", "/usr/bin/id", "-u"])
            else {
                return;
            };
            assert!(!ausgabe.starts_with("rc=Some(0)"), "{zugriff:?}: {ausgabe}");
        }
        // Im Aeusseren der Ausfuehren-Stufe muss es gehen: die innere Sandbox
        // braucht dort User-Namespaces (und sperrt sie erst im Befehl).
        let ausgabe = in_aeusserer_sandbox(
            Zugriff::Ausfuehren,
            "/usr/bin/unshare",
            &["-Ur", "/usr/bin/id", "-u"],
        )
        .unwrap();
        assert!(ausgabe.starts_with("rc=Some(0) 0"), "{ausgabe}");
    }

    #[test]
    fn aeussere_sandbox_hat_in_jeder_stufe_den_seccomp_filter() {
        for zugriff in [Zugriff::Lesen, Zugriff::Schreiben, Zugriff::Ausfuehren] {
            let Some(ausgabe) = in_aeusserer_sandbox(
                zugriff,
                "/usr/bin/grep",
                &["^Seccomp:", "/proc/self/status"],
            ) else {
                return;
            };
            assert!(ausgabe.contains("Seccomp:\t2"), "{zugriff:?}: {ausgabe}");
        }
    }

    fn gute_antwort(id: u64) -> String {
        format!(r#"{{"id":{id},"ok":true,"content":"echt","truncated":false,"hint":null}}"#)
    }

    fn rufe(kind: &mut WerkzeugKind) -> Result<super::WerkzeugErgebnis, ProviderFehler> {
        kind.ausfuehren(
            "read_file",
            &json!({"path": "x"}),
            Duration::from_secs(10),
            &Abbruch::neu(),
        )
    }

    fn verletzung_text(ergebnis: Result<super::WerkzeugErgebnis, ProviderFehler>) -> String {
        match ergebnis {
            Err(ProviderFehler::Werkzeug(text)) => text,
            anderes => panic!("Protokollverletzung erwartet, bekam {anderes:?}"),
        }
    }

    #[test]
    fn passende_antwort_wird_angenommen() {
        let (_d, mut kind) = falsches_kind(&format!("read z; echo '{}'; read z", gute_antwort(1)));
        let ergebnis = rufe(&mut kind).unwrap();
        assert_eq!(ergebnis.inhalt, "echt");
        kind.beenden(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn zeile_ueber_300_kib_beendet_das_kind_mit_klarem_fehler() {
        let (_d, mut kind) =
            falsches_kind("read z; head -c 400000 /dev/zero | tr '\\0' 'a'; echo; sleep 30");
        let start = Instant::now();
        let text = verletzung_text(rufe(&mut kind));
        assert!(text.contains("Protocol violation"), "{text}");
        assert!(text.contains("300 KiB"), "{text}");
        assert!(kind.kind.is_none(), "Kind wurde nicht beendet");
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn grosse_zeile_unter_dem_limit_ist_erlaubt() {
        let skript = concat!(
            "read z; printf '{\"id\":1,\"ok\":true,\"content\":\"'; ",
            "head -c 296000 /dev/zero | tr '\\0' 'a'; ",
            "printf '\",\"truncated\":false,\"hint\":null}\\n'; read z"
        );
        let (_d, mut kind) = falsches_kind(skript);
        let ergebnis = rufe(&mut kind).unwrap();
        assert_eq!(ergebnis.inhalt.len(), 296_000);
        kind.beenden(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn ungueltiges_json_beendet_das_kind() {
        let (_d, mut kind) = falsches_kind("read z; echo 'das ist kein json'; sleep 30");
        let text = verletzung_text(rufe(&mut kind));
        assert!(text.contains("Protocol violation"), "{text}");
        assert!(text.contains("JSON"), "{text}");
        assert!(kind.kind.is_none());
    }

    #[test]
    fn ungueltiges_utf8_beendet_das_kind() {
        let (_d, mut kind) = falsches_kind("read z; printf '\\377\\376\\n'; sleep 30");
        let text = verletzung_text(rufe(&mut kind));
        assert!(text.contains("UTF-8"), "{text}");
        assert!(kind.kind.is_none());
    }

    #[test]
    fn antwort_mit_falscher_nummer_beendet_das_kind() {
        let (_d, mut kind) =
            falsches_kind(&format!("read z; echo '{}'; sleep 30", gute_antwort(7)));
        let text = verletzung_text(rufe(&mut kind));
        assert!(text.contains("Unexpected response"), "{text}");
        assert!(kind.kind.is_none());
    }

    #[test]
    fn zeile_ohne_anfrage_beendet_das_kind() {
        // Das Kind schreibt von sich aus, bevor irgendeine Anfrage kam.
        let (_d, mut kind) = falsches_kind(&format!("echo '{}'; sleep 30", gute_antwort(1)));
        std::thread::sleep(Duration::from_millis(300));
        let text = verletzung_text(rufe(&mut kind));
        assert!(text.contains("without request"), "{text}");
        assert!(kind.kind.is_none());
    }

    #[test]
    fn zusaetzliche_zeile_nach_der_antwort_faellt_bei_der_naechsten_anfrage_auf() {
        let (_d, mut kind) = falsches_kind(&format!(
            "read z; echo '{}'; echo '{}'; sleep 30",
            gute_antwort(1),
            gute_antwort(1)
        ));
        assert!(rufe(&mut kind).is_ok());
        std::thread::sleep(Duration::from_millis(300));
        let text = verletzung_text(rufe(&mut kind));
        assert!(text.contains("without request"), "{text}");
    }

    #[test]
    fn beendetes_kind_meldet_klaren_fehler() {
        let (_d, mut kind) = falsches_kind("read z; echo 'kaputt' >&2; exit 3");
        let text = verletzung_text(rufe(&mut kind));
        assert!(text.contains("exited"), "{text}");
    }

    #[test]
    fn abbruch_und_abgelaufene_frist_senden_dem_kind_keinen_auftrag() {
        for abgebrochen in [false, true] {
            let (_d, mut kind) = falsches_kind("if read z; then exit 31; fi; exit 0");
            let abbruch = Abbruch::neu();
            let (frist, grund) = if abgebrochen {
                abbruch.ausloesen();
                (Duration::from_secs(30), ProviderFehler::Abgebrochen)
            } else {
                (Duration::ZERO, ProviderFehler::Zeitueberschritten)
            };
            let ergebnis =
                kind.ausfuehren("write_file", &json!({"path":"marker"}), frist, &abbruch);
            assert_eq!(ergebnis.unwrap_err(), grund);
            kind.stdin = None;
            assert!(kind.kind.as_mut().unwrap().wait().unwrap().success());
        }
    }

    #[test]
    fn abbruch_unterbricht_das_warten_auf_eine_lange_antwort() {
        let (_d, mut kind) = falsches_kind("read z; sleep 30");
        let abbruch = Abbruch::neu();
        let handle = abbruch.clone();
        let faden = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            handle.ausloesen();
        });
        let start = Instant::now();
        let ergebnis = kind.ausfuehren(
            "execute_command",
            &json!({"command": "sleep 600", "timeout_s": 600}),
            Duration::from_secs(615),
            &abbruch,
        );
        faden.join().unwrap();
        assert_eq!(ergebnis.unwrap_err(), ProviderFehler::Abgebrochen);
        assert!(start.elapsed() < Duration::from_secs(3));
        kind.beenden(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn fristablauf_ist_ein_fehler() {
        let (_d, mut kind) = falsches_kind("read z; sleep 30");
        let ergebnis = kind.ausfuehren(
            "read_file",
            &json!({"path": "x"}),
            Duration::from_millis(300),
            &Abbruch::neu(),
        );
        assert!(matches!(ergebnis, Err(ProviderFehler::Werkzeug(_))));
        kind.beenden(Duration::from_secs(5)).unwrap();
    }

    fn gelesen(bytes: &[u8], grenze: usize) -> Vec<KindZeile> {
        let (sender, empfaenger) = sync_channel(1000);
        lese_zeilen(Cursor::new(bytes.to_vec()), grenze, &sender);
        drop(sender);
        empfaenger.iter().collect()
    }

    #[test]
    fn lese_zeilen_trennt_zeilen_und_entfernt_zeilenende() {
        assert_eq!(
            gelesen(b"eins\r\nzwei\n\ndrei", 100),
            vec![
                KindZeile::Text("eins".to_owned()),
                KindZeile::Text("zwei".to_owned()),
                KindZeile::Text(String::new()),
            ]
        );
    }

    #[test]
    fn lese_zeilen_bricht_ueber_der_grenze_ab_ohne_alles_zu_puffern() {
        let mut daten = vec![b'x'; 50_000];
        daten.extend_from_slice(b"\nnie gelesen\n");
        assert_eq!(gelesen(&daten, 1000), vec![KindZeile::ZuLang]);
        // Eine Zeile genau an der Grenze ist erlaubt.
        let mut genau = vec![b'y'; 1000];
        genau.push(b'\n');
        assert!(matches!(gelesen(&genau, 1000)[0], KindZeile::Text(_)));
        let mut eins_mehr = vec![b'y'; 1001];
        eins_mehr.push(b'\n');
        assert_eq!(gelesen(&eins_mehr, 1000), vec![KindZeile::ZuLang]);
    }

    #[test]
    fn lese_zeilen_meldet_ungueltiges_utf8() {
        assert_eq!(gelesen(b"ab\xff\xfecd\n", 100), vec![KindZeile::KeinUtf8]);
    }

    #[test]
    fn sandbox_beschreibung_schaltet_das_netz_ab() {
        let beschreibung = sandbox_beschreibung(
            "/nicht/da/home".into(),
            "/nicht/da/arbeit".into(),
            std::path::Path::new("/usr/bin/kalnor"),
            Zugriff::Lesen,
        );
        assert!(!beschreibung.netz);
        assert!(!beschreibung.arbeitsverzeichnis_schreibbar);
    }

    #[test]
    fn sandbox_beschreibung_schreiben_macht_arbeit_schreibbar() {
        let beschreibung = sandbox_beschreibung(
            "/nicht/da/home".into(),
            "/nicht/da/arbeit".into(),
            std::path::Path::new("/usr/bin/kalnor"),
            Zugriff::Schreiben,
        );
        assert!(!beschreibung.netz);
        assert!(beschreibung.arbeitsverzeichnis_schreibbar);
    }
}
