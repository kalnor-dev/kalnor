//! Pruefdefinition und Pruef-Executor (Spec "Pruefdefinition und Pruefen").
//!
//! **Definition**: `--check-json '["cargo","test","--offline"]'` (wiederholbar) oder
//! `.kalnor/checks.json` aus dem ECHTEN Ordner, einmal beim Kettenstart vor
//! jedem Modelllauf geladen und validiert, gehasht als `check_set_sha256`.
//! Gibt es `--check-json`, gilt nur das; die Datei wird dann nicht gelesen.
//!
//! **Executor**: direkter argv-Aufruf (keine Shell) in einer eigenen Pruef-Sandbox
//! auf Basis der vorhandenen bwrap-Huelle (`kalnor-sandbox`, Trampolin und
//! Lauf-cgroup wie das Werkzeug-Kind): Overlay der Arbeitskopie nur lesend, ein
//! separates beschreibbares Build-Verzeichnis (`CARGO_TARGET_DIR`, `TMPDIR`),
//! kein Netz, Home verdeckt (keine Zugangsdaten, keine Sitzungsablagen), seccomp-
//! Sperrliste, Lauf-cgroup mit Grenzen, Zeitlimit. Prueffcode ist Projektcode und
//! bleibt fremd; die Sandbox ist die Grenze, nicht das argv-Format.
//!
//! **Ergebnis**: strukturiert (Exit-Code oder Signal, Timeout, SHA-256 des
//! vollstaendigen Ausgabestroms, Ausschnitt bis 1 MiB). Eine rote Pruefung
//! (`Ok` mit Exit ungleich 0 oder Timeout) ist ein fachlicher Befund; ein
//! Infrastrukturfehler (Sandbox oder Befehl liess sich nicht starten, Aufraeumen
//! scheiterte) ist `Err(PruefFehler::Infrastruktur)`.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::Read;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kalnor_protocol::RunId;
use kalnor_protocol::kanonisch::hash_wert;
use kalnor_runner::typen::CGROUP_WURZEL_STANDARD;
use kalnor_runner::{Abbruch, LaufCgroup, TRAMPOLIN_HANDSCHLAG, TRAMPOLIN_MARKER};
use kalnor_sandbox::{Haertung, LeseSandbox, SECCOMP_FD, SeccompDatei};
use kalnor_workcopy::Arbeitskopie;
use rustix::fs::{Mode, OFlags, ResolveFlags, fstat, open, openat2};
use rustix::io::Errno;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::codex::{huelle_quellen_pruefen, verbotene_pfade};
use crate::konfig;

/// Hoechstzahl Pruefbefehle einer Kette.
pub const MAX_PRUEFUNGEN: usize = 16;
/// Eintraege je argv.
pub const MAX_ARGV: usize = 32;
/// Laenge eines argv-Eintrags in Bytes.
pub const MAX_ARGV_EINTRAG: usize = 4096;
/// Hoechstgroesse von `.kalnor/checks.json`.
const MAX_DATEI: u64 = 64 * 1024;
/// Zeitlimit eines Pruefbefehls.
pub const ZEIT_STANDARD: Duration = Duration::from_secs(600);
/// Speichergrenze der Lauf-cgroup (`memory.max`).
pub const SPEICHER_STANDARD: u64 = 8 * 1024 * 1024 * 1024;
/// Prozessgrenze der Lauf-cgroup (`pids.max`) und `RLIMIT_NPROC`.
pub const PROZESSE_STANDARD: u64 = 4096;
/// Hoechstgroesse des gespeicherten Ausschnitts.
pub const AUSSCHNITT_MAX: usize = 1024 * 1024;
const KOPF: usize = 768 * 1024;
const SCHWANZ: usize = 255 * 1024;
/// Frist fuer das Aufraeumen der Lauf-cgroup.
const AUFRAEUM_FRIST: Duration = Duration::from_secs(5);
const BWRAP: &str = "/usr/bin/bwrap";
const PRLIMIT: &str = "/usr/bin/prlimit";

// ---------- Pruefdefinition ----------

/// Ein Pruefbefehl.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pruefung {
    /// Beschriftung (1..80 Zeichen, eindeutig).
    pub label: String,
    /// Programm und Argumente, direkt ausgefuehrt (keine Shell).
    pub argv: Vec<String>,
}

impl Pruefung {
    /// `argv_sha256`: kanonischer Hash des argv-Arrays.
    #[must_use]
    pub fn argv_sha256(&self) -> String {
        hash_wert(&json!(self.argv)).unwrap_or_default()
    }
}

/// Die geladene und validierte Pruefdefinition einer Kette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pruefdefinition {
    /// Die Pruefbefehle in Ausfuehrungsreihenfolge (kann leer sein: `pass_unchecked`).
    pub pruefungen: Vec<Pruefung>,
    /// Hash ueber Version und alle Befehle (`check_set_sha256`); unabhaengig von der Quelle.
    pub check_set_sha256: String,
}

/// Validiert ein argv: 1..32 Eintraege, je hoechstens 4 KiB, keine NUL, Programm nicht leer.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn Anzahl, Laenge, Inhalt oder `argv[0]` gegen die Grenzen verstossen.
pub fn argv_pruefen(argv: &[String]) -> Result<(), String> {
    if argv.is_empty() || argv.len() > MAX_ARGV {
        return Err(format!("argv requires 1 to {MAX_ARGV} entries"));
    }
    for eintrag in argv {
        if eintrag.len() > MAX_ARGV_EINTRAG {
            return Err("an argv entry is longer than 4 KiB".to_owned());
        }
        if eintrag.contains('\0') {
            return Err("an argv entry contains NUL".to_owned());
        }
    }
    if argv[0].is_empty() || argv[0].starts_with('-') {
        return Err("program (argv[0]) is empty or starts with '-'".to_owned());
    }
    Ok(())
}

fn label_pruefen(label: &str) -> Result<(), String> {
    let n = label.chars().count();
    if !(1..=80).contains(&n) || label.chars().any(char::is_control) {
        return Err(format!(
            "label must be 1 to 80 chars without control characters: {label:?}"
        ));
    }
    Ok(())
}

fn definition_bauen(pruefungen: Vec<Pruefung>) -> Result<Pruefdefinition, String> {
    if pruefungen.len() > MAX_PRUEFUNGEN {
        return Err(format!("at most {MAX_PRUEFUNGEN} check commands allowed"));
    }
    let mut labels = BTreeSet::new();
    for pruefung in &pruefungen {
        label_pruefen(&pruefung.label)?;
        argv_pruefen(&pruefung.argv)
            .map_err(|f| format!("Check command {:?}: {f}", pruefung.label))?;
        if !labels.insert(pruefung.label.clone()) {
            return Err(format!("duplicate label {:?}", pruefung.label));
        }
    }
    let wert = json!({
        "version": 1,
        "checks": pruefungen.iter().map(|p| json!({"label": p.label, "argv": p.argv})).collect::<Vec<_>>(),
    });
    let check_set_sha256 = hash_wert(&wert).map_err(|f| f.to_string())?;
    Ok(Pruefdefinition {
        pruefungen,
        check_set_sha256,
    })
}

/// Pruefdefinition aus `--check-json`-Argumenten (je ein JSON-Array von Texten);
/// das Label ist das gekuerzte, verbundene argv.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn ein Argument kein gueltiges JSON-String-Array ist oder die Definition gegen Grenzen verstoesst.
pub fn aus_cli(argumente: &[String]) -> Result<Pruefdefinition, String> {
    let mut pruefungen: Vec<Pruefung> = Vec::new();
    for (nr, text) in argumente.iter().enumerate() {
        let argv: Vec<String> = serde_json::from_str(text).map_err(|_| {
            format!(
                "--check-json {}: expected a JSON array of strings, e.g. [\"cargo\",\"test\"]",
                nr + 1
            )
        })?;
        argv_pruefen(&argv).map_err(|f| format!("--check-json {}: {f}", nr + 1))?;
        let basis: String = argv
            .join(" ")
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(70)
            .collect();
        let mut label = basis.clone();
        let mut zaehler = 2;
        while pruefungen.iter().any(|p| p.label == label) {
            label = format!("{basis} ({zaehler})");
            zaehler += 1;
        }
        pruefungen.push(Pruefung { label, argv });
    }
    definition_bauen(pruefungen)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DateiForm {
    version: u32,
    checks: Vec<DateiPruefung>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DateiPruefung {
    label: String,
    argv: Vec<String>,
}

/// Liest `.kalnor/checks.json` aus dem echten Ordner (ohne Symlinks: ein
/// einziger `openat2` mit `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS`). `Ok(None)`,
/// wenn die Datei fehlt.
///
/// # Errors
///
/// Gibt einen Fehler zurueck bei Symlinks, Sonderdateien, Groessenueberschreitung, unlesbarem Ordner oder ungueltigem JSON/Schema.
pub fn aus_datei(ordner: &Path) -> Result<Option<Pruefdefinition>, String> {
    let wurzel = open(
        ordner,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|f| format!("Cannot read working directory: {f}"))?;
    let fd = match openat2(
        wurzel.as_fd(),
        ".kalnor/checks.json",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT | Errno::NOTDIR) => return Ok(None),
        Err(Errno::LOOP | Errno::XDEV) => {
            return Err(".kalnor/checks.json must not be a symlink".to_owned());
        }
        Err(f) => return Err(format!("Cannot read .kalnor/checks.json: {f}")),
    };
    let st = fstat(&fd).map_err(|f| f.to_string())?;
    if rustix::fs::FileType::from_raw_mode(st.st_mode) != rustix::fs::FileType::RegularFile {
        return Err(".kalnor/checks.json is not a regular file".to_owned());
    }
    let mut text = String::new();
    std::fs::File::from(fd)
        .take(MAX_DATEI + 1)
        .read_to_string(&mut text)
        .map_err(|f| format!("Cannot read .kalnor/checks.json: {f}"))?;
    if text.len() as u64 > MAX_DATEI {
        return Err(".kalnor/checks.json is larger than 64 KiB".to_owned());
    }
    let form: DateiForm =
        serde_json::from_str(&text).map_err(|f| format!(".kalnor/checks.json is invalid: {f}"))?;
    if form.version != 1 {
        return Err(".kalnor/checks.json: version must be 1".to_owned());
    }
    definition_bauen(
        form.checks
            .into_iter()
            .map(|c| Pruefung {
                label: c.label,
                argv: c.argv,
            })
            .collect(),
    )
    .map(Some)
}

/// Laedt die Pruefdefinition einmal beim Kettenstart aus dem echten Ordner:
/// `--check-json` hat Vorrang, sonst `.kalnor/checks.json`, sonst keine Pruefbefehle.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn die CLI- oder Datei-Pruefdefinition ungueltig oder unlesbar ist.
pub fn laden(ordner: &Path, cli: &[String]) -> Result<Pruefdefinition, String> {
    if !cli.is_empty() {
        return aus_cli(cli);
    }
    match aus_datei(ordner)? {
        Some(definition) => Ok(definition),
        None => definition_bauen(Vec::new()),
    }
}

// ---------- Executor ----------

/// Grenzen eines Pruefbefehls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruefGrenzen {
    /// Zeitlimit.
    pub zeit: Duration,
    /// `memory.max` der Lauf-cgroup in Bytes.
    pub speicher: u64,
    /// `pids.max` der Lauf-cgroup und `RLIMIT_NPROC`.
    pub prozesse: u64,
}

impl Default for PruefGrenzen {
    fn default() -> Self {
        PruefGrenzen {
            zeit: ZEIT_STANDARD,
            speicher: SPEICHER_STANDARD,
            prozesse: PROZESSE_STANDARD,
        }
    }
}

/// Umgebung eines Pruefaufrufs.
pub struct PruefUmgebung<'a> {
    /// Das eigene kalnor-Binary (Trampolin fuer den cgroup-Beitritt).
    pub programm: &'a Path,
    /// Wurzel des cgroup-v2-Dateisystems (`/sys/fs/cgroup`).
    pub cgroup_wurzel: &'a Path,
    /// Lauf-ID der Kette; benennt das Build-Verzeichnis, das der Executor selbst anlegt.
    pub kette_id: &'a str,
    /// Die Ketten-Arbeitskopie (nur lesend eingehaengt).
    pub arbeitskopie: &'a Arbeitskopie,
    /// Datenordner (`KALNOR_DATA`), in der Sandbox nie sichtbar.
    pub daten: &'a Path,
    /// Grenzen.
    pub grenzen: PruefGrenzen,
    /// Abbruch der Kette.
    pub abbruch: Option<&'a Abbruch>,
    /// Ordner, in dem der Executor je Pruefbefehl eine PID-Datei (Format der Laeufe,
    /// Name = Lauf-ID der Pruef-cgroup) ablegt, solange die Pruef-cgroup lebt. So
    /// findet `recover` Pruefungen eines gestorbenen Supervisors und beendet sie.
    pub pid_verzeichnis: Option<&'a Path>,
}

impl PruefUmgebung<'_> {
    /// Standard-cgroup-Wurzel.
    #[must_use]
    pub fn standard_cgroup() -> &'static Path {
        Path::new(CGROUP_WURZEL_STANDARD)
    }
}

/// Welche Grenzen tatsaechlich wirken (nicht jeder Controller ist delegiert).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WirksameGrenzen {
    /// `memory.max` gesetzt.
    pub speicher: bool,
    /// `pids.max` gesetzt.
    pub prozesse_cgroup: bool,
    /// `RLIMIT_NPROC` ueber `prlimit` im Befehl.
    pub prozesse_rlimit: bool,
}

/// Ergebnis eines gelaufenen Pruefbefehls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruefErgebnis {
    /// Exit-Code, wie ihn die Sandbox meldet (bei Signal im Befehl `128 + n`);
    /// `None` bei Timeout oder wenn die Huelle selbst per Signal endete.
    pub exit_code: Option<i64>,
    /// Signalname, wenn die Huelle per Signal endete (nicht bei Timeout).
    pub signal: Option<String>,
    /// Das Zeitlimit wurde ueberschritten (Befehl per `cgroup.kill` beendet).
    pub timed_out: bool,
    /// SHA-256 des vollstaendigen Ausgabestroms (stdout und stderr gemischt).
    pub output_sha256: String,
    /// Gespeicherter Ausschnitt (Anfang und Ende, hoechstens 1 MiB).
    pub ausschnitt: Vec<u8>,
    /// Der Ausschnitt ist gekuerzt.
    pub truncated: bool,
    /// Gesamtgroesse des Stroms in Bytes.
    pub ausgabe_bytes: u64,
    /// Dauer in Millisekunden.
    pub duration_ms: u64,
    /// Wirksame Grenzen.
    pub grenzen: WirksameGrenzen,
}

impl PruefErgebnis {
    /// Gruen: Exit 0, kein Timeout, kein Signal.
    #[must_use]
    pub fn gruen(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out && self.signal.is_none()
    }
}

/// Fehler des Executors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PruefFehler {
    /// Technischer Fehler (Sandbox, cgroup, Start, Aufraeumen); keine rote Pruefung.
    Infrastruktur(String),
    /// Die Kette wurde abgebrochen; der Befehl ist beendet.
    Abgebrochen,
}

impl std::fmt::Display for PruefFehler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Infrastruktur(text) => write!(f, "Check infrastructure error: {text}"),
            Self::Abgebrochen => write!(f, "Check cancelled"),
        }
    }
}

impl std::error::Error for PruefFehler {}

fn infra(text: impl Into<String>) -> PruefFehler {
    PruefFehler::Infrastruktur(text.into())
}

/// Sammelt den Strom: Hash ueber alles, Ausschnitt aus Anfang und Ende.
struct Sammler {
    hasher: Sha256,
    kopf: Vec<u8>,
    rest: Vec<u8>,
    verworfen: u64,
    gesamt: u64,
}

impl Sammler {
    fn neu() -> Sammler {
        Sammler {
            hasher: Sha256::new(),
            kopf: Vec::new(),
            rest: Vec::new(),
            verworfen: 0,
            gesamt: 0,
        }
    }

    fn aufnehmen(&mut self, bytes: &[u8]) {
        self.hasher.update(bytes);
        self.gesamt += bytes.len() as u64;
        let frei = KOPF - self.kopf.len();
        let (vorn, hinten) = bytes.split_at(frei.min(bytes.len()));
        self.kopf.extend_from_slice(vorn);
        self.rest.extend_from_slice(hinten);
        if self.rest.len() > 2 * SCHWANZ {
            let weg = self.rest.len() - SCHWANZ;
            self.rest.drain(..weg);
            self.verworfen += weg as u64;
        }
    }

    /// (Hash, Ausschnitt, gekuerzt, Gesamtbytes)
    fn abschluss(mut self) -> (String, Vec<u8>, bool, u64) {
        if self.rest.len() > SCHWANZ {
            let weg = self.rest.len() - SCHWANZ;
            self.rest.drain(..weg);
            self.verworfen += weg as u64;
        }
        let mut ausschnitt = self.kopf;
        if self.verworfen > 0 {
            ausschnitt.extend_from_slice(
                format!("\n...[{} Bytes ausgelassen]...\n", self.verworfen).as_bytes(),
            );
        }
        ausschnitt.extend_from_slice(&self.rest);
        let hash = self
            .hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        (hash, ausschnitt, self.verworfen > 0, self.gesamt)
    }
}

fn signal_name(nummer: i32) -> String {
    match nummer {
        1 => "SIGHUP".to_owned(),
        2 => "SIGINT".to_owned(),
        6 => "SIGABRT".to_owned(),
        9 => "SIGKILL".to_owned(),
        11 => "SIGSEGV".to_owned(),
        15 => "SIGTERM".to_owned(),
        n => format!("SIG{n}"),
    }
}

/// Privates Verzeichnis fuer die seccomp-Programmdatei (wie das Werkzeug-Kind).
fn laufverzeichnis() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

/// PID-Datei einer Pruef-cgroup (siehe [`PruefUmgebung::pid_verzeichnis`]); faellt
/// weg, sobald die cgroup bestaetigt entfernt ist. Stirbt der Supervisor, bleibt sie.
struct PidWache {
    pfad: Option<PathBuf>,
}

impl PidWache {
    fn anlegen(
        verzeichnis: Option<&Path>,
        lauf_id: &RunId,
        cgroup: &LaufCgroup,
    ) -> Result<PidWache, PruefFehler> {
        let Some(verzeichnis) = verzeichnis else {
            return Ok(PidWache { pfad: None });
        };
        let eigene = std::process::id();
        let stat = kalnor_runner::ProzessStat::lesen(eigene)
            .map_err(|f| infra(format!("Process status: {f}")))?;
        let pfad = verzeichnis.join(lauf_id.as_str());
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(verzeichnis)
            .map_err(|f| infra(format!("Check PID directory: {f}")))?;
        let datei = kalnor_runner::PidDatei {
            cgroup_pfad: cgroup.pfad().to_path_buf(),
            supervisor_pid: eigene,
            supervisor_startzeit: stat.startzeit,
            kind_pid: 0,
            kind_startzeit: 0,
        };
        if let Err(fehler) = kalnor_runner::PidDatei::schreiben(&pfad, datei) {
            let _ = cgroup.aufraeumen(AUFRAEUM_FRIST, true);
            return Err(infra(format!("Check PID file: {fehler}")));
        }
        Ok(PidWache { pfad: Some(pfad) })
    }

    fn behalten(&mut self) {
        self.pfad = None;
    }
}

impl Drop for PidWache {
    fn drop(&mut self) {
        if let Some(pfad) = &self.pfad {
            let _ = std::fs::remove_file(pfad);
        }
    }
}

fn grenze_schreiben(cgroup: &Path, datei: &str, wert: u64) -> bool {
    std::fs::write(cgroup.join(datei), format!("{wert}\n")).is_ok()
}

/// Pfad des ctl-Verzeichnisses in der Sandbox (eigener Bind, nur dem Wrapper bekannt).
const CTL_IM_BAUM: &str = "/kalnor-ctl";

/// Hoechstzahl Bytes, die der Host aus einer Marke liest.
const MARKE_MAX: usize = 64;

/// Entfernt ein Verzeichnis beim Verlassen (Rueckfallebene bei fruehem Fehler;
/// der regulaere Weg prueft das Aufraeumen ausdruecklich, siehe
/// [`verzeichnis_entfernen`]).
struct Aufraeumer(PathBuf);

impl Drop for Aufraeumer {
    fn drop(&mut self) {
        let _ = verzeichnis_entfernen(&self.0);
    }
}

/// Entfernt einen Verzeichnisbaum, den Pruefcode beschreiben konnte. Pruefcode
/// kann Rechte entziehen (`chmod 500`), damit Eintraege liegen bleiben; der Host
/// gibt deshalb jedem Ordner im Baum zuerst wieder `0700` (nur echte Ordner,
/// Symlinks werden nie verfolgt) und entfernt dann. Ein Fehler wird gemeldet,
/// nicht verschluckt.
fn verzeichnis_entfernen(pfad: &Path) -> std::io::Result<()> {
    fn rechte_zurueck(pfad: &Path) -> std::io::Result<()> {
        let meta = std::fs::symlink_metadata(pfad)?;
        if !meta.file_type().is_dir() {
            return Ok(());
        }
        std::fs::set_permissions(
            pfad,
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )?;
        for eintrag in std::fs::read_dir(pfad)? {
            rechte_zurueck(&eintrag?.path())?;
        }
        Ok(())
    }
    match std::fs::symlink_metadata(pfad) {
        Err(f) if f.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(f) => return Err(f),
        Ok(meta) if !meta.file_type().is_dir() => return std::fs::remove_file(pfad),
        Ok(_) => {}
    }
    rechte_zurueck(pfad)?;
    std::fs::remove_dir_all(pfad)
}

/// Eine Marke des Wrappers im ctl-Verzeichnis.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Marke {
    /// Es gibt sie nicht.
    Fehlt,
    /// Reguläre Datei, Inhalt hoechstens [`MARKE_MAX`] Bytes.
    Da(Vec<u8>),
}

/// Liest eine Marke nur ueber `openat` im ctl-Verzeichnis-Deskriptor mit
/// `O_NOFOLLOW | O_NONBLOCK`, prueft per `fstat` auf reguläre Datei mit `nlink == 1`
/// und liest hoechstens [`MARKE_MAX`] Bytes. Alles andere (FIFO, Symlink, Ordner,
/// Hardlink, zu gross, unlesbar) ist ein Infrastrukturfehler: Pruefcode kann in
/// derselben Sandbox Marken faelschen, darf den Host aber nie blockieren.
fn marke_lesen(ctl: BorrowedFd<'_>, name: &str) -> Result<Marke, PruefFehler> {
    use rustix::fs::{FileType, openat};
    let fd = match openat(
        ctl,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(Marke::Fehlt),
        Err(f) => return Err(infra(format!("Cannot read marker {name}: {f}"))),
    };
    let st = fstat(&fd).map_err(|f| infra(format!("Marke {name}: {f}")))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile
        || st.st_nlink != 1
        || st.st_size as u64 > MARKE_MAX as u64
    {
        return Err(infra(format!(
            "Marker {name} is not a small regular file (tampered?)"
        )));
    }
    let mut bytes = Vec::new();
    std::fs::File::from(fd)
        .take(MARKE_MAX as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|f| infra(format!("Cannot read marker {name}: {f}")))?;
    if bytes.len() > MARKE_MAX {
        return Err(infra(format!("Marker {name} is too large")));
    }
    Ok(Marke::Da(bytes))
}

/// Startet `prlimit` und setzt das Limit wirklich? Einmal je Prozess geprueft
/// (`prlimit --nproc=N -- /usr/bin/true` mit Exit 0); nur die Datei zu finden genuegt nicht.
fn prlimit_funktioniert() -> bool {
    static ERGEBNIS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ERGEBNIS.get_or_init(|| prlimit_probe(Path::new(PRLIMIT), Path::new("/usr/bin/true")))
}

fn prlimit_probe(prlimit: &Path, ziel: &Path) -> bool {
    prlimit.is_file()
        && Command::new(prlimit)
            .arg(format!("--nproc={PROZESSE_STANDARD}"))
            .arg("--")
            .arg(ziel)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
}

/// Ohne wirksames Prozesslimit (weder `pids.max` noch `prlimit`) startet kein
/// Pruefcode: Infrastrukturfehler.
fn prozesslimit_pruefen(wirksam: &WirksameGrenzen) -> Result<(), PruefFehler> {
    if wirksam.prozesse_cgroup || wirksam.prozesse_rlimit {
        Ok(())
    } else {
        Err(infra(
            "No process limit active (neither run cgroup pids.max nor prlimit): \
             refusing to run check code",
        ))
    }
}

/// Standardort der Build-Verzeichnisse: `$XDG_CACHE_HOME/kalnor/check-build`,
/// sonst `$HOME/.cache/kalnor/check-build`.
fn standard_wurzel() -> Result<PathBuf, PruefFehler> {
    let basis = match std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        Some(xdg) => xdg,
        None => PathBuf::from(
            std::env::var_os("HOME")
                .filter(|w| !w.is_empty())
                .ok_or_else(|| infra("HOME not set"))?,
        )
        .join(".cache"),
    };
    Ok(basis.join("kalnor").join("check-build"))
}

/// Entfernt alle Build-Verzeichnisse einer Kette (`<Standardort>/<kette>`), auch
/// Reste eines gestorbenen Supervisors. Nur aufrufen, wenn keine Pruef-cgroup der
/// Kette mehr lebt.
///
/// # Errors
///
/// Gibt einen Fehler zurueck bei ungueltiger Ketten-ID, fehlendem Standard-Cache-Pfad oder Dateisystemfehler.
pub fn build_reste_entfernen(kette_id: &str) -> Result<(), String> {
    RunId::parse(kette_id).map_err(|_| "Invalid chain ID".to_owned())?;
    let wurzel = standard_wurzel().map_err(|f| f.to_string())?;
    match std::fs::remove_dir_all(wurzel.join(kette_id)) {
        Ok(()) => Ok(()),
        Err(f) if f.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(f) => Err(f.to_string()),
    }
}

/// Legt das Build-Verzeichnis `<wurzel>/<kette>/<zufall>` frisch an (0700, leer,
/// nie ein vorhandener Ordner) und prueft es gegen alle geschuetzten Pfade.
fn build_anlegen(
    wurzel: &Path,
    kette_id: &str,
    daten: &Path,
    home: &Path,
    standard: &Path,
) -> Result<PathBuf, PruefFehler> {
    RunId::parse(kette_id).map_err(|_| infra("Invalid chain ID"))?;
    if !wurzel.is_absolute() {
        return Err(infra("Build directory root is not absolute"));
    }
    // Unter dem Home-Ordner ist nur der Standardort erlaubt (nie etwa `~/.codex`).
    if wurzel.starts_with(home) && !wurzel.starts_with(standard) {
        return Err(infra(format!(
            "Build directories are only allowed under {}, not {}",
            standard.display(),
            wurzel.display()
        )));
    }
    let zufall =
        kalnor_security::crypto::random_hex(16).map_err(|f| infra(format!("Zufall: {f}")))?;
    let eltern = wurzel.join(kette_id);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&eltern)
        .map_err(|f| infra(format!("Build directory: {f}")))?;
    let ordner = eltern.join(zufall);
    // Ohne `recursive`: scheitert, wenn der Ordner schon existiert.
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&ordner)
        .map_err(|f| infra(format!("Build directory: {f}")))?;
    let build =
        std::fs::canonicalize(&ordner).map_err(|f| infra(format!("Build directory: {f}")))?;
    let geschuetzt =
        konfig::geschuetzte_pfade_mit(daten.to_path_buf()).map_err(|f| infra(f.to_string()))?;
    if let Err(fehler) = konfig::ueberschneidung_pruefen(
        &[("Check build directory".to_owned(), build.clone())],
        &geschuetzt,
        "checks must never see data directories or secrets",
    ) {
        let _ = std::fs::remove_dir_all(&ordner);
        return Err(infra(fehler.to_string()));
    }
    Ok(build)
}

/// Fuehrt einen Pruefbefehl aus (siehe Moduldoku). `ausgabe_datei` bekommt den
/// Ausschnitt atomar mit Rechten 0600 (Ergebnisdatei der Kette). Das
/// Build-Verzeichnis legt der Executor selbst frisch an (unter
/// `$XDG_CACHE_HOME/kalnor/check-build/<kette>/<zufall>`) und entfernt es danach.
///
/// # Errors
///
/// Gibt einen [`PruefFehler`] zurueck, wenn die Standard-Wurzel, das Build-Verzeichnis oder die Ausfuehrung scheitert.
pub fn pruefung_ausfuehren(
    umgebung: &PruefUmgebung<'_>,
    pruefung: &Pruefung,
    ausgabe_datei: Option<&Path>,
) -> Result<PruefErgebnis, PruefFehler> {
    let wurzel = standard_wurzel()?;
    pruefung_ausfuehren_in(umgebung, &wurzel, pruefung, ausgabe_datei)
}

/// Wie [`pruefung_ausfuehren`] mit anderer Wurzel der Build-Verzeichnisse. Nur fuer
/// Tests; unter dem Home-Ordner ist ausser dem Standardort nichts erlaubt.
#[doc(hidden)]
pub fn pruefung_ausfuehren_in(
    umgebung: &PruefUmgebung<'_>,
    wurzel: &Path,
    pruefung: &Pruefung,
    ausgabe_datei: Option<&Path>,
) -> Result<PruefErgebnis, PruefFehler> {
    argv_pruefen(&pruefung.argv).map_err(infra)?;
    if !Path::new(BWRAP).is_file() {
        return Err(infra(format!(
            "{BWRAP} missing: checks cannot run without sandbox"
        )));
    }
    let home = std::env::var_os("HOME")
        .filter(|w| !w.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| infra("HOME not set"))?;
    let build = build_anlegen(
        wurzel,
        umgebung.kette_id,
        umgebung.daten,
        &home,
        &standard_wurzel()?,
    )?;
    let ergebnis = ausfuehren_in(umgebung, pruefung, ausgabe_datei, &build, &home);
    // Aufraeumen ausdruecklich pruefen: liegen Build- oder ctl-Verzeichnis noch da,
    // ist die Pruefung nicht sauber beendet (Infrastrukturfehler, auch bei Exit 0).
    let aufraeumen = verzeichnis_entfernen(&build)
        .and_then(|()| verzeichnis_entfernen(&build.with_extension("ctl")));
    match (ergebnis, aufraeumen) {
        (Ok(_), Err(fehler)) => Err(infra(format!("Cleanup after check failed: {fehler}"))),
        (ergebnis, _) => ergebnis,
    }
}

fn ausfuehren_in(
    umgebung: &PruefUmgebung<'_>,
    pruefung: &Pruefung,
    ausgabe_datei: Option<&Path>,
    build: &Path,
    home: &Path,
) -> Result<PruefErgebnis, PruefFehler> {
    let build = build.to_path_buf();
    let ziel_dir = build.join("target");
    let tmp_dir = build.join("tmp");
    // Das ctl-Verzeichnis (Marken des Wrappers) liegt neben, nicht im Build-Verzeichnis
    // und kommt nur als eigener Bind unter `CTL_IM_BAUM` in die Sandbox: ueber `..`
    // von `CARGO_TARGET_DIR`, `TMPDIR` oder `HOME` ist es nicht erreichbar.
    let ctl_dir = build.with_extension("ctl");
    let _ctl_aufraeumen = Aufraeumer(ctl_dir.clone());
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&ctl_dir)
        .map_err(|f| infra(format!("ctl directory: {f}")))?;
    for ordner in [&ziel_dir, &tmp_dir] {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(ordner)
            .map_err(|f| infra(format!("Build directory: {f}")))?;
    }
    let home = home.to_path_buf();

    let toolchain = konfig::toolchain_pfade().map_err(|f| infra(f.to_string()))?;
    let verboten = verbotene_pfade(
        umgebung.daten,
        std::env::var_os("KALNOR_READ_FORBIDDEN").as_deref(),
    )
    .map_err(|f| infra(f.to_string()))?;
    let ak = umgebung.arbeitskopie;
    let mut sandbox = LeseSandbox {
        home: home.clone(),
        arbeitsverzeichnis: ak.basis().to_path_buf(),
        arbeitsverzeichnis_schreibbar: false,
        nur_lesen: Vec::new(),
        // Nur das Build-Verzeichnis ist beschreibbar.
        lesen_schreiben: vec![build.clone()],
        verboten,
        netz: false,
        // Overlay der Arbeitskopie nur lesend: ohne `overlay_arbeit` baut die
        // Sandbox `--ro-overlay`.
        overlay_oben: Some(ak.oben().to_path_buf()),
        overlay_arbeit: None,
        etc_schmal: true,
        arbeitsverzeichnis_leer: false,
        toolchain: toolchain.clone(),
        abbildungen: vec![(ctl_dir.clone(), PathBuf::from(CTL_IM_BAUM))],
        abbildungen_ro: Vec::new(),
        arbeitsverzeichnis_quelle: None,
        arbeitsverzeichnis_ro: Vec::new(),
        ausblenden: Vec::new(),
    };
    huelle_quellen_pruefen(&mut sandbox).map_err(|f| infra(f.to_string()))?;

    // Startwrapper (feste Skriptzeichenkette, argv kommt nur als Positionsparameter,
    // wird nie von der Shell gelesen): prueft in der Sandbox, dass das Programm
    // existiert, schreibt vor dem `exec` die Marke `started` (sonst `fail`) und setzt
    // die Prozessgrenze mit prlimit. Fehlt `started` nach dem Lauf, ist das ein
    // Infrastrukturfehler, keine rote Pruefung.
    // Das Programm wird selbst ueber PATH aufgeloest und per Pfad ausgefuehrt: nie ein
    // Builtin, eine Funktion oder ein Alias der Shell.
    const WRAPPER: &str = r#"set -f
ctl=$1; np=$2; shift 2; prog=$1; res=
case "$prog" in
  */*) if [ -f "$prog" ] && [ -x "$prog" ]; then res=$prog; fi ;;
  *) oldifs=$IFS; IFS=:
     for d in $PATH; do
       [ -n "$d" ] || d=.
       if [ -f "$d/$prog" ] && [ -x "$d/$prog" ]; then res="$d/$prog"; break; fi
     done
     IFS=$oldifs ;;
esac
if [ -z "$res" ]; then echo "Programm nicht gefunden: $prog" > "$ctl/fail"; exit 127; fi
shift; set -- "$res" "$@"
: > "$ctl/started" || exit 125
if [ "$np" != 0 ]; then exec prlimit --nproc="$np" --core=0 -- "$@"; fi
exec "$@""#;
    let mut wirksam = WirksameGrenzen {
        prozesse_rlimit: prlimit_funktioniert(),
        ..WirksameGrenzen::default()
    };
    let programm = PathBuf::from("/usr/bin/sh");
    let mut argumente: Vec<OsString> = vec![
        "-c".into(),
        WRAPPER.into(),
        "sh".into(),
        CTL_IM_BAUM.into(),
        if wirksam.prozesse_rlimit {
            (umgebung.grenzen.prozesse * 2).to_string().into()
        } else {
            "0".into()
        },
    ];
    argumente.extend(pruefung.argv.iter().map(OsString::from));
    let haertung = Haertung {
        userns_sperren: true,
        neue_sitzung: true,
        seccomp_fd: Some(SECCOMP_FD),
    };
    let bwrap_argumente = sandbox
        .bwrap_argumente_mit(haertung, &programm, &argumente)
        .map_err(|f| infra(f.to_string()))?;

    let lauf_id = RunId::neu().map_err(|f| infra(f.to_string()))?;
    let seccomp = SeccompDatei::anlegen(&laufverzeichnis(), lauf_id.as_str())
        .map_err(|f| infra(f.to_string()))?;
    let cgroup = LaufCgroup::vorbereiten_mit_rueckfall(&lauf_id, umgebung.cgroup_wurzel)
        .map_err(|f| infra(format!("Run cgroup: {f}")))?;
    let mut pid_wache = PidWache::anlegen(umgebung.pid_verzeichnis, &lauf_id, &cgroup)?;
    if !cgroup.ist_prozessgruppe() {
        wirksam.speicher = grenze_schreiben(cgroup.pfad(), "memory.max", umgebung.grenzen.speicher);
        wirksam.prozesse_cgroup =
            grenze_schreiben(cgroup.pfad(), "pids.max", umgebung.grenzen.prozesse);
    }
    if let Err(fehler) = prozesslimit_pruefen(&wirksam) {
        let _ = cgroup.aufraeumen(AUFRAEUM_FRIST, true);
        return Err(fehler);
    }

    let (leser, schreiber) = std::io::pipe().map_err(|f| infra(format!("Output pipe: {f}")))?;
    let schreiber_err = schreiber
        .try_clone()
        .map_err(|f| infra(format!("Output pipe: {f}")))?;
    let (starter, starter_argumente) = seccomp.aufruf(Path::new(BWRAP), &bwrap_argumente);
    let mut path_teile: Vec<String> = toolchain
        .iter()
        .filter(|p| p.file_name().is_some_and(|n| n == "bin"))
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    path_teile.push("/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_owned());
    let start = Instant::now();
    let kind = {
        let mut befehl = Command::new(umgebung.programm);
        befehl
            .arg(TRAMPOLIN_MARKER)
            .arg(cgroup.pfad())
            .arg("--")
            .arg(starter)
            .args(&starter_argumente)
            .current_dir(ak.basis())
            .env_clear()
            .env("HOME", &home)
            .env("PATH", path_teile.join(":"))
            .env("LANG", "C.UTF-8")
            .env("TERM", "dumb")
            .env("NO_COLOR", "1")
            .env("CARGO_HOME", home.join(".cargo"))
            .env("RUSTUP_HOME", home.join(".rustup"))
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TARGET_DIR", &ziel_dir)
            .env("TMPDIR", &tmp_dir)
            .env("npm_config_offline", "true")
            .env("PIP_NO_INDEX", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::from(schreiber))
            .stderr(Stdio::from(schreiber_err));
        let kind = befehl.spawn();
        // `befehl` (mit den Schreibenden der Pipe) faellt hier; sonst kaeme nie EOF.
        kind
    };
    let mut kind = match kind {
        Ok(kind) => kind,
        Err(f) => {
            let _ = cgroup.aufraeumen(AUFRAEUM_FRIST, true);
            return Err(infra(format!("Cannot start check: {f}")));
        }
    };

    let lese_faden = std::thread::spawn(move || -> Result<Sammler, String> {
        let mut leser = leser;
        let mut sammler = Sammler::neu();
        let mut handschlag = vec![0_u8; TRAMPOLIN_HANDSCHLAG.len()];
        leser
            .read_exact(&mut handschlag)
            .map_err(|_| "Trampoline cgroup join missing".to_owned())?;
        if handschlag != TRAMPOLIN_HANDSCHLAG {
            return Err("unerwarteter Trampolin-Beitritt".to_owned());
        }
        let mut puffer = vec![0_u8; 64 * 1024];
        loop {
            match leser.read(&mut puffer) {
                Ok(0) => break,
                Ok(n) => sammler.aufnehmen(&puffer[..n]),
                Err(f) => return Err(f.to_string()),
            }
        }
        Ok(sammler)
    });

    let kind_pgid = kind.id();
    let mut timed_out = false;
    let mut abgebrochen = false;
    let status = loop {
        match kind.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(f) => {
                if cgroup.ist_prozessgruppe() {
                    let _ = LaufCgroup::prozessgruppe_kill(kind_pgid);
                }
                let _ = kind.kill();
                let _ = cgroup.aufraeumen(AUFRAEUM_FRIST, true);
                return Err(infra(format!("Cannot read check output: {f}")));
            }
        }
        if umgebung.abbruch.is_some_and(Abbruch::ist_gesetzt) {
            abgebrochen = true;
            break None;
        }
        if start.elapsed() >= umgebung.grenzen.zeit {
            timed_out = true;
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if status.is_none() {
        // cgroup.kill bzw. Prozessgruppen-Kill beendet Huelle, Befehl und alle Enkel;
        // zusaetzlich der direkte Kill.
        if cgroup.ist_prozessgruppe() {
            let _ = LaufCgroup::prozessgruppe_kill(kind_pgid);
        } else {
            let _ = cgroup.kill();
        }
        let _ = kind.kill();
    }
    let status = match status {
        Some(status) => status,
        None => kind
            .wait()
            .map_err(|f| infra(format!("Cannot stop check: {f}")))?,
    };
    // Aufraeumen: Enkel beenden, cgroup bzw. Prozessgruppe leer bestaetigen.
    let aufraeumung = if cgroup.ist_prozessgruppe() {
        LaufCgroup::prozessgruppe_aufraeumen(kind_pgid, AUFRAEUM_FRIST, true)
    } else {
        cgroup.aufraeumen(AUFRAEUM_FRIST, true)
    };
    let sammler = lese_faden
        .join()
        .map_err(|_| infra("Check reader thread panicked"))?
        .map_err(infra);
    drop(seccomp);
    if !aufraeumung.entfernt {
        // Die PID-Datei bleibt: `recover` findet die Pruef-cgroup darueber.
        pid_wache.behalten();
        return Err(infra(format!(
            "Cleanup failed: run cgroup not empty or not removed \
             ({} survivor(s){})",
            aufraeumung.ueberlebende.len(),
            aufraeumung
                .fehler
                .map(|f| format!(", {f}"))
                .unwrap_or_default()
        )));
    }
    if abgebrochen {
        return Err(PruefFehler::Abgebrochen);
    }
    // Startfehler (bwrap scheitert, Programm fehlt) sind Infrastruktur, keine rote
    // Pruefung. Die Marken kann Pruefcode faelschen (gleiche Sandbox): das kann nur
    // eine rote Pruefung zum Infrastrukturfehler machen oder umgekehrt, nie ein Gruen
    // erzeugen. Gruen verlangt allein den Exit 0 der Huelle aus Sicht des Hosts.
    let ctl_fd = open(
        &ctl_dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|f| infra(format!("ctl directory: {f}")))?;
    if let Marke::Da(text) = marke_lesen(ctl_fd.as_fd(), "fail")? {
        return Err(infra(format!(
            "Cannot start check: {}",
            String::from_utf8_lossy(&text).trim()
        )));
    }
    let gestartet = marke_lesen(ctl_fd.as_fd(), "started")?;
    if gestartet == Marke::Fehlt {
        let hinweis = sammler
            .as_ref()
            .map(|s| {
                String::from_utf8_lossy(&s.kopf)
                    .chars()
                    .take(300)
                    .collect::<String>()
            })
            .unwrap_or_default();
        return Err(infra(format!(
            "Check did not start (sandbox or wrapper failed before command): {}",
            hinweis.trim()
        )));
    }
    let (output_sha256, ausschnitt, truncated, ausgabe_bytes) = sammler?.abschluss();
    let (exit_code, signal) = if timed_out {
        (None, None)
    } else {
        (
            status.code().map(i64::from),
            status.signal().map(signal_name),
        )
    };
    // Bewusste Entscheidung: Exit 126 oder 127 nach `started` heisst, dass auf einer
    // tieferen Ebene (prlimit, Shebang-Interpreter) nichts ausfuehrbar war. Ein
    // Pruefbefehl, der selbst 126 oder 127 liefert, gilt damit als nicht startbar.
    if matches!(exit_code, Some(126 | 127)) {
        return Err(infra(format!(
            "Check command not executable or not found (exit {}, including missing shebang interpreter)",
            exit_code.unwrap_or_default()
        )));
    }
    if exit_code.is_none() && signal.is_none() && !timed_out {
        return Err(infra("Check exited without exit code or signal"));
    }
    if let Some(datei) = ausgabe_datei {
        // Persistenz-Filter; Hash und Rueckgabe-Ausschnitt bleiben unveraendert.
        let zu_schreiben = match std::str::from_utf8(&ausschnitt) {
            Ok(text) => kalnor_security::filtern(text).into_bytes(),
            Err(_) => ausschnitt.clone(),
        };
        kalnor_security::fs_atomic::atomic_write(datei, &zu_schreiben)
            .map_err(|f| infra(format!("Ergebnisdatei: {f}")))?;
    }
    Ok(PruefErgebnis {
        exit_code,
        signal,
        timed_out,
        output_sha256,
        ausschnitt,
        truncated,
        ausgabe_bytes,
        duration_ms: start.elapsed().as_millis() as u64,
        grenzen: wirksam,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn ordner_mit(datei: Option<&str>) -> tempfile::TempDir {
        let ordner = tempfile::tempdir().unwrap();
        if let Some(inhalt) = datei {
            fs::create_dir_all(ordner.path().join(".kalnor")).unwrap();
            fs::write(ordner.path().join(".kalnor/checks.json"), inhalt).unwrap();
        }
        ordner
    }

    const DATEI: &str =
        r#"{"version":1,"checks":[{"label":"Tests","argv":["cargo","test","--offline"]}]}"#;

    #[test]
    fn marken_werden_nur_beschraenkt_und_ohne_zu_blockieren_gelesen() {
        use std::os::unix::fs::symlink;
        let ctl = tempfile::tempdir().unwrap();
        let fd = open(
            ctl.path(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap();
        let lesen = |n: &str| marke_lesen(fd.as_fd(), n);
        assert_eq!(lesen("fehlt").unwrap(), Marke::Fehlt);
        fs::write(ctl.path().join("ok"), "Programm weg\n").unwrap();
        assert_eq!(lesen("ok").unwrap(), Marke::Da(b"Programm weg\n".to_vec()));
        fs::write(ctl.path().join("leer"), "").unwrap();
        assert_eq!(lesen("leer").unwrap(), Marke::Da(Vec::new()));
        // FIFO: darf nicht blockieren, ist ein Infrastrukturfehler.
        rustix::fs::mknodat(
            rustix::fs::CWD,
            ctl.path().join("fifo"),
            rustix::fs::FileType::Fifo,
            Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        assert!(lesen("fifo").is_err());
        // Symlink (auch auf /dev/zero), Ordner, zu grosse Datei, Hardlink.
        symlink("/dev/zero", ctl.path().join("zero")).unwrap();
        assert!(lesen("zero").is_err());
        fs::create_dir(ctl.path().join("ordner")).unwrap();
        assert!(lesen("ordner").is_err());
        fs::write(ctl.path().join("gross"), vec![b'x'; 65]).unwrap();
        assert!(lesen("gross").is_err());
        fs::write(ctl.path().join("a"), "x").unwrap();
        fs::hard_link(ctl.path().join("a"), ctl.path().join("b")).unwrap();
        assert!(lesen("a").is_err() && lesen("b").is_err());
        // Genau an der Grenze ist erlaubt.
        fs::write(ctl.path().join("grenze"), vec![b'x'; 64]).unwrap();
        assert!(lesen("grenze").is_ok());
    }

    #[test]
    fn prlimit_gilt_nur_wenn_es_startet_und_das_limit_setzt() {
        assert!(!prlimit_probe(
            Path::new("/gibt/es/nicht"),
            Path::new("/usr/bin/true")
        ));
        // Ein Programm, das fehlschlaegt, ist kein funktionierendes prlimit.
        assert!(!prlimit_probe(
            Path::new("/usr/bin/false"),
            Path::new("/usr/bin/true")
        ));
        // Das Ziel scheitert: prlimit meldet einen Fehler.
        assert!(!prlimit_probe(
            Path::new(PRLIMIT),
            Path::new("/gibt/es/nicht")
        ));
        if Path::new(PRLIMIT).is_file() {
            assert!(prlimit_probe(
                Path::new(PRLIMIT),
                Path::new("/usr/bin/true")
            ));
        }
    }

    #[test]
    fn ohne_prozesslimit_startet_kein_pruefcode() {
        let keins = WirksameGrenzen::default();
        assert!(matches!(
            prozesslimit_pruefen(&keins),
            Err(PruefFehler::Infrastruktur(t)) if t.contains("process limit")
        ));
        for w in [
            WirksameGrenzen {
                prozesse_cgroup: true,
                ..keins
            },
            WirksameGrenzen {
                prozesse_rlimit: true,
                ..keins
            },
        ] {
            assert!(prozesslimit_pruefen(&w).is_ok());
        }
        // Nur der Speicher zaehlt nicht als Prozesslimit.
        assert!(
            prozesslimit_pruefen(&WirksameGrenzen {
                speicher: true,
                ..keins
            })
            .is_err()
        );
    }

    #[test]
    fn cli_definition_wird_validiert_und_gehasht() {
        let d = aus_cli(&[r#"["cargo","test","--offline"]"#.to_owned()]).unwrap();
        assert_eq!(d.pruefungen.len(), 1);
        assert_eq!(d.pruefungen[0].label, "cargo test --offline");
        assert_eq!(d.check_set_sha256.len(), 64);
        assert_eq!(d.pruefungen[0].argv_sha256().len(), 64);
        // Gleiche Befehle, gleiche Beschriftung: gleicher Hash, egal ob CLI oder Datei.
        let datei = ordner_mit(Some(&DATEI.replace("Tests", "cargo test --offline")));
        let aus_d = aus_datei(datei.path()).unwrap().unwrap();
        assert_eq!(aus_d.check_set_sha256, d.check_set_sha256);
        // Andere Befehle: anderer Hash.
        let anders = aus_cli(&[r#"["cargo","build"]"#.to_owned()]).unwrap();
        assert_ne!(anders.check_set_sha256, d.check_set_sha256);
        // Doppelte Beschriftungen werden nummeriert.
        let doppelt = aus_cli(&[r#"["a"]"#.to_owned(), r#"["a"]"#.to_owned()]).unwrap();
        assert_eq!(doppelt.pruefungen[1].label, "a (2)");
    }

    #[test]
    fn ungueltige_argv_werden_abgelehnt() {
        for schlecht in [
            "kein json",
            "[]",
            "[\"\"]",
            r#"["a",1]"#,
            r#"{"argv":["a"]}"#,
            "[\"a\\u0000b\"]",
        ] {
            assert!(aus_cli(&[schlecht.to_owned()]).is_err(), "{schlecht}");
        }
        let lang = format!("[\"{}\"]", "x".repeat(4097));
        assert!(aus_cli(&[lang]).is_err());
        let viele = format!("[{}]", vec!["\"a\""; 33].join(","));
        assert!(aus_cli(&[viele]).is_err());
        let genau = format!("[{}]", vec!["\"a\""; 32].join(","));
        assert!(aus_cli(&[genau]).is_ok());
        let zu_viele: Vec<String> = (0..17).map(|i| format!("[\"p{i}\"]")).collect();
        assert!(aus_cli(&zu_viele).is_err());
    }

    #[test]
    fn datei_wird_aus_dem_echten_ordner_geladen_und_streng_geprueft() {
        let d = ordner_mit(Some(DATEI));
        let def = laden(d.path(), &[]).unwrap();
        assert_eq!(def.pruefungen[0].label, "Tests");
        // CLI hat Vorrang vor der Datei.
        let cli = laden(d.path(), &[r#"["true"]"#.to_owned()]).unwrap();
        assert_eq!(cli.pruefungen[0].argv, ["true"]);
        // Ohne Datei: keine Pruefbefehle, aber ein stabiler Hash.
        let leer = ordner_mit(None);
        let ohne = laden(leer.path(), &[]).unwrap();
        assert!(ohne.pruefungen.is_empty());
        assert_eq!(
            ohne.check_set_sha256,
            laden(leer.path(), &[]).unwrap().check_set_sha256
        );
        assert_ne!(ohne.check_set_sha256, def.check_set_sha256);
        for kaputt in [
            "kein json",
            r#"{"version":2,"checks":[]}"#,
            r#"{"version":1,"checks":[],"extra":1}"#,
            r#"{"version":1,"checks":[{"label":"","argv":["a"]}]}"#,
            r#"{"version":1,"checks":[{"label":"a","argv":[]}]}"#,
            r#"{"version":1,"checks":[{"label":"a","argv":["a"],"x":1}]}"#,
            r#"{"version":1,"checks":[{"label":"a","argv":["a"]},{"label":"a","argv":["b"]}]}"#,
        ] {
            let o = ordner_mit(Some(kaputt));
            assert!(aus_datei(o.path()).is_err(), "{kaputt}");
        }
    }

    #[test]
    fn symlink_und_zu_grosse_datei_werden_abgelehnt() {
        let o = ordner_mit(None);
        fs::create_dir_all(o.path().join(".kalnor")).unwrap();
        fs::write(o.path().join("echt.json"), DATEI).unwrap();
        std::os::unix::fs::symlink(
            o.path().join("echt.json"),
            o.path().join(".kalnor/checks.json"),
        )
        .unwrap();
        assert!(aus_datei(o.path()).unwrap_err().contains("symlink"));
        let g = ordner_mit(Some(&format!(
            r#"{{"version":1,"checks":[],"x":"{}"}}"#,
            "a".repeat(70_000)
        )));
        assert!(aus_datei(g.path()).unwrap_err().contains("64 KiB"));
        // .kalnor als Symlink auf einen Ordner ausserhalb.
        let aussen = tempfile::tempdir().unwrap();
        fs::write(aussen.path().join("checks.json"), DATEI).unwrap();
        let o2 = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(aussen.path(), o2.path().join(".kalnor")).unwrap();
        assert!(aus_datei(o2.path()).is_err());
    }

    #[test]
    fn sammler_hasht_alles_und_kuerzt_den_ausschnitt() {
        let mut s = Sammler::neu();
        let n = 3 * 1024 * 1024;
        let daten: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();
        for stueck in daten.chunks(10_000) {
            s.aufnehmen(stueck);
        }
        let (hash, ausschnitt, gekuerzt, gesamt) = s.abschluss();
        assert_eq!(gesamt, n as u64);
        assert!(gekuerzt);
        assert!(ausschnitt.len() <= AUSSCHNITT_MAX, "{}", ausschnitt.len());
        assert!(ausschnitt.starts_with(&daten[..1000]));
        assert!(ausschnitt.ends_with(&daten[n - 1000..]));
        let erwartet: String = Sha256::digest(&daten)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(hash, erwartet, "Hash ueber den vollstaendigen Strom");
        // Kleiner Strom: nichts gekuerzt.
        let mut klein = Sammler::neu();
        klein.aufnehmen(b"abc");
        let (_, a, g, _) = klein.abschluss();
        assert_eq!((a.as_slice(), g), (&b"abc"[..], false));
        // Genau an der Grenze Kopf + Schwanz: nichts gekuerzt.
        let mut grenze = Sammler::neu();
        grenze.aufnehmen(&vec![1_u8; KOPF + SCHWANZ]);
        assert!(!grenze.abschluss().2);
    }
}
