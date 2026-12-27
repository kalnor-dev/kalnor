//! Lebenszyklus verwalteter llama.cpp-Server: start, stop, status, Aufsicht,
//! Autostart, Leerlauf-Stopp, Aufraeumen.
//!
//! Der Server ueberlebt den startenden Befehl. Dafuer startet `local start` eine
//! kleine Aufsicht (`kalnor __kalnor_llama_aufsicht__ NAME`), die `llama-server`
//! in einer eigenen cgroup und der bwrap-Huelle ausfuehrt, die PID-Datei schreibt
//! (Aufsicht als Supervisor, bwrap als Kind) und den Leerlauf beobachtet. Stirbt die
//! Aufsicht, raeumt `kalnor recover` wie bei Laeufen die cgroup ab.

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use kalnor_provider::ProviderFehler;
use kalnor_runner::{
    Abbruch, LaufCgroup, Leben, PidDatei, ProzessStat, RecoveryAktion, SupervisorSignal,
    TRAMPOLIN_MARKER, recover as runner_recover, signalisiere_supervisor, supervisor_lebt,
};
use rustix::process::Signal;
use serde::Serialize;

use super::Kategorie;
use super::bindung;
use super::huelle::{BWRAP, bwrap_argumente, bwrap_seccomp_vorbereiten, gpu_geraete};
use super::konfig::{
    Verwaltet, dialekt_aus_hilfe, kommandozeile, port_aus_url, unbekannte_optionen,
};
use super::ollama::{Ident, modell_datei_kategorisiert};
use crate::einstellungen::sonde::{self, SondeFehler, Sondenart};
use crate::fehler::Fehler;
use crate::konfig;
use crate::lokal::{self, Server};

/// Markerargument der Aufsicht (erstes Argument des kalnor-Binarys).
pub const AUFSICHT_MARKER: &str = "__kalnor_llama_aufsicht__";
/// Debug-Hilfe fuer Tests: anderes `llama-server`-Programm (im Release-Build ohne Wirkung).
pub const PROGRAMM_ENV: &str = "KALNOR_LLAMA_SERVER";
/// Debug-Hilfe fuer Tests: Sekunden je `idle_stop_min` statt 60.
pub const IDLE_EINHEIT_ENV: &str = "KALNOR_LLAMA_IDLE_EINHEIT_S";
/// Debug-Hilfe fuer Tests: `PFAD=ERSATZ` ersetzt PFAD nach der Pruefung durch ERSATZ.
pub const AUSTAUSCH_ENV: &str = "KALNOR_LLAMA_TEST_AUSTAUSCH";
/// Debug-Hilfe fuer Tests: Hoechstfrist von `llama-server --help` in Millisekunden statt 30 s.
pub const HILFE_FRIST_ENV: &str = "KALNOR_LLAMA_HILFE_FRIST_MS";
/// Frist bis `/health` ok meldet.
pub const START_FRIST: Duration = Duration::from_secs(180);
/// Standardprogramm.
pub const PROGRAMM: &str = "/usr/bin/llama-server";
const LOG_GRENZE: u64 = 64 * 1024 * 1024;

fn debug_env(name: &str) -> Option<OsString> {
    if cfg!(debug_assertions) {
        std::env::var_os(name).filter(|w| !w.is_empty())
    } else {
        None
    }
}

/// Hoechstfrist von `llama-server --help` (30 s; im Debug-Build per Testhaken kuerzbar).
fn hilfe_frist_max() -> Duration {
    debug_env(HILFE_FRIST_ENV)
        .and_then(|w| w.to_string_lossy().parse::<u64>().ok())
        .map_or(Duration::from_secs(30), Duration::from_millis)
}

fn basis() -> Result<PathBuf, Fehler> {
    Ok(konfig::daten_verzeichnis()?.join("local-managed"))
}

/// Ordner der Zustandsdateien (`KALNOR_DATA/local-managed`), wird angelegt.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn das Datenverzeichnis nicht ermittelt oder angelegt werden kann.
pub fn verzeichnis() -> Result<PathBuf, Fehler> {
    let pfad = basis()?;
    std::fs::create_dir_all(&pfad)?;
    let _ = std::fs::set_permissions(&pfad, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    Ok(pfad)
}

fn pid_pfad(name: &str) -> Result<PathBuf, Fehler> {
    Ok(basis()?.join(format!("{name}.pid")))
}

fn log_pfad(name: &str) -> Result<PathBuf, Fehler> {
    Ok(basis()?.join(format!("{name}.log")))
}

fn kat(kategorie: Kategorie, text: impl Into<String>) -> Fehler {
    Fehler::Llama(kategorie, text.into())
}

/// Das `llama-server`-Programm.
///
/// # Errors
/// Gibt `Fehler::Llama(Kategorie::ServerStartfehler, ...)` zurueck, wenn `llama-server` fehlt.
pub fn llama_programm() -> Result<PathBuf, Fehler> {
    let pfad = debug_env(PROGRAMM_ENV).map_or_else(|| PathBuf::from(PROGRAMM), PathBuf::from);
    if !pfad.is_file() {
        return Err(kat(
            Kategorie::ServerStartfehler,
            format!(
                "local: llama-server missing ({}); install package llama-cpp",
                pfad.display()
            ),
        ));
    }
    Ok(pfad)
}

/// Alles, was zum Start noetig ist.
#[derive(Debug)]
pub struct Plan {
    /// Konfigurierter Servername.
    pub name: String,
    /// Lokaler TCP-Port des Servers.
    pub port: u16,
    /// Zugewiesener NVIDIA-GPU-Index.
    pub gpu: u32,
    /// Argumentliste fuer `llama-server` ohne Programmname.
    pub llama_argv: Vec<OsString>,
    /// Argumentliste fuer `bubblewrap` (`bwrap`).
    pub bwrap_argv: Vec<OsString>,
    /// Optionales Leerlauf-Zeitlimit bis zum automatischen Anhalten.
    pub idle: Option<Duration>,
    /// Gebundener Pfad der Hauptmodell-Datei.
    pub modell_datei: PathBuf,
    /// Gebundene Modell-Dateien mit der Identitaet zum Zeitpunkt der Pruefung.
    pub bindquellen: Vec<(PathBuf, Ident)>,
}

/// Baut den Startplan; prueft Konfiguration, Modell-Dateien, geschuetzte Pfade und Optionen.
///
/// # Errors
/// Gibt `Fehler::Llama` oder einen Konfigurationsfehler zurueck, wenn der Server nicht
/// verwaltet oder ungueltig ist, `bwrap`/`llama-server` fehlen, Modell-Dateien nicht bindbar
/// oder in geschuetzten Pfaden liegen, `--help` scheitert oder unbekannte Optionen vorliegen.
pub fn plan_bauen(
    server: &Server,
    ende: Instant,
    abbruch: Option<&AtomicBool>,
) -> Result<Plan, Fehler> {
    let verwaltet = server.managed.as_ref().ok_or_else(|| {
        kat(
            Kategorie::ServerUnbekannt,
            format!("local: server {} is not managed", server.name),
        )
    })?;
    server
        .pruefen()
        .map_err(|f| kat(Kategorie::KonfigUngueltig, format!("local: {f}")))?;
    let port = port_aus_url(&server.base_url).map_err(|f| kat(Kategorie::KonfigUngueltig, f))?;
    let programm = llama_programm()?;
    if !Path::new(BWRAP).is_file() {
        return Err(kat(
            Kategorie::ServerStartfehler,
            format!("local: sandbox wrapper requires {BWRAP}, which is missing"),
        ));
    }
    let (modell, draft, mut lesen, bindquellen) =
        modelle_binden_und_pruefen(&server.name, verwaltet, &programm, ende, abbruch)?;
    let hilfe = llama_hilfe_lesen(&programm, ende, abbruch)?;
    let dialekt = dialekt_aus_hilfe(&hilfe);
    let llama_argv = kommandozeile(
        verwaltet,
        &server.name,
        &modell,
        draft.as_deref(),
        port,
        dialekt,
    );
    let unbekannt = unbekannte_optionen(&hilfe, &llama_argv);
    if !unbekannt.is_empty() {
        return Err(kat(
            Kategorie::KonfigUngueltig,
            format!(
                "local: this llama-server version does not support {} (`llama-server --help`)",
                unbekannt.join(", ")
            ),
        ));
    }
    lesen.dedup();
    let bwrap_argv = bwrap_argumente(
        &programm,
        &lesen,
        &gpu_geraete(),
        verwaltet.gpu,
        &llama_argv,
    );
    let einheit = debug_env(IDLE_EINHEIT_ENV)
        .and_then(|w| w.to_string_lossy().parse::<u64>().ok())
        .unwrap_or(60);
    Ok(Plan {
        name: server.name.clone(),
        port,
        gpu: verwaltet.gpu,
        llama_argv,
        bwrap_argv,
        idle: (verwaltet.idle_stop_min > 0)
            .then(|| Duration::from_secs(u64::from(verwaltet.idle_stop_min) * einheit)),
        modell_datei: modell,
        bindquellen,
    })
}

#[allow(clippy::type_complexity)]
fn modelle_binden_und_pruefen(
    name: &str,
    verwaltet: &Verwaltet,
    programm: &Path,
    ende: Instant,
    abbruch: Option<&AtomicBool>,
) -> Result<
    (
        PathBuf,
        Option<PathBuf>,
        Vec<PathBuf>,
        Vec<(PathBuf, Ident)>,
    ),
    Fehler,
> {
    let g_modell = modell_datei_kategorisiert(&verwaltet.model)
        .map_err(|(k, f)| kat(k, format!("local: {f}")))?;
    let g_draft = match &verwaltet.draft_model {
        Some(d) => {
            Some(modell_datei_kategorisiert(d).map_err(|(k, f)| kat(k, format!("local: {f}")))?)
        }
        None => None,
    };
    // Gebunden wird der Pfad (unveraenderlicher Ort) oder ein Klon des geprueften Inhalts;
    // Aufraeumen und Klonen laufen unter der Sperre je Server.
    let mut quellen = vec![&g_modell];
    quellen.extend(g_draft.as_ref());
    let mut gebunden = bindung::binden_alle(name, &quellen, ende, abbruch)
        .map_err(|(k, f)| kat(k, format!("local: {f}")))?
        .into_iter();
    let Some((modell, modell_ident)) = gebunden.next() else {
        return Err(kat(
            Kategorie::Dateisystem,
            "local: main model missing after bind mount".to_owned(),
        ));
    };
    let draft = gebunden.next();
    let mut bindquellen = vec![(modell.clone(), modell_ident)];
    bindquellen.extend(draft.clone());
    let draft = draft.map(|(pfad, _)| pfad);
    let mut lesen = vec![modell.clone()];
    lesen.extend(draft.clone());
    // Geschuetzte Pfade: die Quellen (Klone liegen bewusst im Datenordner) und das Programm.
    let mut pruefpfade: Vec<PathBuf> = vec![g_modell.pfad.clone()];
    pruefpfade.extend(g_draft.as_ref().map(|g| g.pfad.clone()));
    if !programm.starts_with("/usr") {
        lesen.push(programm.to_path_buf());
        pruefpfade.push(programm.to_path_buf());
    }
    let pfade: Vec<(String, PathBuf)> = pruefpfade
        .iter()
        .map(|p| ("llama.cpp wrapper bind source".to_owned(), p.clone()))
        .collect();
    konfig::ueberschneidung_pruefen(&pfade, &konfig::geschuetzte_pfade()?, "llama.cpp wrapper")?;
    Ok((modell, draft, lesen, bindquellen))
}

fn llama_hilfe_lesen(
    programm: &Path,
    ende: Instant,
    abbruch: Option<&AtomicBool>,
) -> Result<String, Fehler> {
    // Die Hilfe zaehlt gegen die Startfrist und weicht dem Abbruch: ein haengendes
    // `--help` haelt Server- und GPU-Startsperre nie laenger als Frist oder Lauf.
    let hilfe_frist = ende
        .saturating_duration_since(Instant::now())
        .min(hilfe_frist_max());
    let hilfe = sonde::ausfuehren(Sondenart::LlamaHelp, programm, Some(hilfe_frist), abbruch)
        .map(|a| a.stdout + &a.stderr);
    if abbruch.is_some_and(|a| a.load(Ordering::Relaxed)) {
        return Err(kat(Kategorie::Abgebrochen, "local: start cancelled"));
    }
    // Der Grund kommt aus dem Hilfsprozess selbst, nicht aus einer Zeitmessung danach: die
    // Ausgabegrenze bleibt eine unlesbare Hilfe, auch wenn das Beenden der Gruppe die Frist
    // verstreichen laesst. Nur der Ablauf der Frist (30 s oder Rest der Startfrist) ist `frist`.
    let hilfe = match hilfe {
        Ok(hilfe) => hilfe,
        Err(SondeFehler::Frist) => {
            return Err(kat(
                Kategorie::Frist,
                if Instant::now() >= ende {
                    "local: `llama-server --help` did not finish within startup timeout"
                } else {
                    "local: `llama-server --help` did not finish within help timeout"
                },
            ));
        }
        Err(SondeFehler::ProbeRefused) => {
            return Err(kat(
                Kategorie::KonfigUngueltig,
                "local: llama-server rejected (probe_refused): a path component is not owned by root or you, or is writable by group/others; start aborted",
            ));
        }
        // Ein Abbruch ohne gesetztes Flag gibt es nicht; vorsichtshalber wie unlesbar.
        Err(
            SondeFehler::Start
            | SondeFehler::UngueltigeArt
            | SondeFehler::ToolOutputInvalid
            | SondeFehler::Abbruch,
        ) => {
            return Err(kat(
                Kategorie::KonfigUngueltig,
                "local: `llama-server --help` returned unreadable output; cannot verify options, start aborted",
            ));
        }
    };
    // Fail closed: ohne lesbare Hilfe gibt es keine Kompatibilitaetspruefung, also keinen Start.
    // (Die Pruefung ist keine Sicherheitsgrenze; die ist die Erlaubtliste fuer extra_args.)
    if hilfe.trim().is_empty() {
        return Err(kat(
            Kategorie::KonfigUngueltig,
            "local: `llama-server --help` returned unreadable output; cannot verify options, start aborted",
        ));
    }
    Ok(hilfe)
}

// ---------- Zustand ----------

/// Zustand eines verwalteten Servers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Art {
    /// Kein Prozess.
    Gestoppt,
    /// Prozess laeuft, `/health` meldet noch nicht ok.
    Startet,
    /// `/health` ok.
    Bereit,
    /// PID-Datei vorhanden, Aufsicht tot: `kalnor recover` oder `local stop`.
    Verwaist,
}

impl Art {
    /// Kurzer deutscher Anzeigename des Serverzustands.
    #[must_use]
    pub fn text(&self) -> &'static str {
        match self {
            Art::Gestoppt => "gestoppt",
            Art::Startet => "startet",
            Art::Bereit => "bereit",
            Art::Verwaist => "verwaist",
        }
    }
}

/// Zustand mit Angaben fuer Anzeige und JSON.
#[derive(Debug, Clone, Serialize)]
pub struct Zustand {
    /// Konfigurierter Servername.
    pub name: String,
    /// Aktueller Laufzeitzustand.
    pub state: Art,
    /// Prozess-ID des laufenden Servers, falls vorhanden.
    pub pid: Option<u32>,
    /// Lokaler TCP-Port des Servers.
    pub port: Option<u16>,
    /// Konfigurierte Modellangabe.
    pub model: Option<String>,
    /// Letzte bereinigte Zeilen der Server-Ausgabe.
    pub log_tail: Vec<String>,
}

fn gesund(port: u16) -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(1)))
        .max_redirects(0)
        .build()
        .into();
    agent
        .get(&format!("http://127.0.0.1:{port}/health"))
        .call()
        .is_ok_and(|a| a.status().as_u16() == 200)
}

fn log_ende(name: &str) -> Vec<String> {
    let Ok(pfad) = log_pfad(name) else {
        return Vec::new();
    };
    let Ok(mut datei) = std::fs::File::open(pfad) else {
        return Vec::new();
    };
    let laenge = datei.metadata().map_or(0, |m| m.len());
    let _ = std::io::Seek::seek(
        &mut datei,
        std::io::SeekFrom::Start(laenge.saturating_sub(8192)),
    );
    let mut text = String::new();
    let mut bytes = Vec::new();
    let _ = datei.take(8192).read_to_end(&mut bytes);
    text.push_str(&String::from_utf8_lossy(&bytes));
    let zeilen: Vec<String> = text
        .lines()
        .filter(|z| !z.trim().is_empty() && !z.contains("kalnor-beitritt"))
        .map(|z| z.chars().take(300).collect())
        .collect();
    let von = zeilen.len().saturating_sub(15);
    zeilen[von..].to_vec()
}

/// Zustand eines Servers (liest PID-Datei und fragt `/health`).
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn der Pfad zur PID-Datei nicht ermittelt werden kann.
pub fn status(server: &Server) -> Result<Zustand, Fehler> {
    let port = server
        .managed
        .as_ref()
        .and_then(|_| port_aus_url(&server.base_url).ok());
    let model = server.managed.as_ref().map(|m| m.model.clone());
    let pid = pid_pfad(&server.name)?;
    let (art, kind_pid) = match PidDatei::lesen(&pid) {
        Err(_) => (Art::Gestoppt, None),
        Ok(d) => match supervisor_lebt(d.supervisor_pid, d.supervisor_startzeit) {
            Leben::Lebt | Leben::Unbekannt => {
                let bereit = port.is_some_and(gesund);
                (
                    if bereit { Art::Bereit } else { Art::Startet },
                    Some(d.kind_pid).filter(|p| *p != 0),
                )
            }
            Leben::Tot => (Art::Verwaist, Some(d.kind_pid).filter(|p| *p != 0)),
        },
    };
    Ok(Zustand {
        name: server.name.clone(),
        state: art,
        pid: kind_pid,
        port,
        model,
        log_tail: log_ende(&server.name),
    })
}

/// Vermerkt eine Nutzung (setzt den Leerlauf-Zaehler zurueck).
pub fn beruehren(name: &str) {
    if let Ok(pfad) = verzeichnis().map(|d| d.join(format!("{name}.use"))) {
        let datei = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(pfad);
        if let Ok(datei) = datei {
            let _ = datei.set_modified(SystemTime::now());
        }
    }
}

// ---------- cgroup ----------

fn cgroup_anlegen(name: &str) -> Result<LaufCgroup, Fehler> {
    match cgroup_strikt_anlegen(name) {
        Ok(cg) => Ok(cg),
        Err(Fehler::Llama(Kategorie::Belegt, text)) => Err(Fehler::Llama(Kategorie::Belegt, text)),
        Err(_) if !LaufCgroup::cgroup_pflicht_aktiv() => Ok(LaufCgroup::prozessgruppe()),
        Err(fehler) => Err(fehler),
    }
}

fn cgroup_strikt_anlegen(name: &str) -> Result<LaufCgroup, Fehler> {
    let wurzel = Path::new("/sys/fs/cgroup");
    if !wurzel.join("cgroup.procs").is_file() {
        return Err(kat(
            Kategorie::ServerStartfehler,
            "local: no cgroup v2 filesystem under /sys/fs/cgroup",
        ));
    }
    let text = std::fs::read_to_string("/proc/self/cgroup")?;
    let eigene = text
        .lines()
        .find_map(|z| z.strip_prefix("0::"))
        .ok_or_else(|| {
            kat(
                Kategorie::ServerStartfehler,
                "local: cannot determine own cgroup",
            )
        })?;
    let relativ = eigene.trim_start_matches('/');
    let kalnor = wurzel.join(relativ).join("kalnor");
    // Der Datenordner geht in den Namen ein: getrennte Datenordner (Tests, zweite
    // Instanz) teilen sich keine cgroup.
    let kennung: String = {
        use sha2::{Digest, Sha256};
        let daten = konfig::daten_verzeichnis()?;
        let hash = Sha256::digest(daten.to_string_lossy().as_bytes());
        hash.iter().take(4).map(|b| format!("{b:02x}")).collect()
    };
    let lauf = kalnor.join(format!("llama-{name}-{kennung}"));
    std::fs::create_dir_all(&kalnor)?;
    match std::fs::create_dir(&lauf) {
        Ok(()) => {}
        Err(f) if f.kind() == std::io::ErrorKind::AlreadyExists => {
            let cg = LaufCgroup::aus_pfad(lauf.clone());
            if cg.hat_mitglieder() {
                return Err(kat(
                    Kategorie::Belegt,
                    format!("local: cgroup {} is busy", lauf.display()),
                ));
            }
        }
        Err(f) => return Err(Fehler::Io(f)),
    }
    if OpenOptions::new()
        .write(true)
        .open(lauf.join("cgroup.kill"))
        .is_err()
    {
        let _ = std::fs::remove_dir(&lauf);
        return Err(kat(
            Kategorie::ServerStartfehler,
            "local: cgroup.kill is not writable (requires cgroup v2 with delegation)",
        ));
    }
    Ok(LaufCgroup::aus_pfad(lauf))
}

// ---------- Aufsicht ----------

fn slots_aktiv(port: u16) -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(1)))
        .max_redirects(0)
        .build()
        .into();
    let Ok(mut antwort) = agent.get(&format!("http://127.0.0.1:{port}/slots")).call() else {
        return false;
    };
    if antwort.status().as_u16() != 200 {
        return false;
    }
    let mut bytes = Vec::new();
    let _ = antwort
        .body_mut()
        .as_reader()
        .take(1024 * 1024)
        .read_to_end(&mut bytes);
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|w| w.as_array().cloned())
        .is_some_and(|slots| {
            slots
                .iter()
                .any(|s| s.get("is_processing").and_then(serde_json::Value::as_bool) == Some(true))
        })
}

fn pid_entfernen_wenn_meine(pfad: &Path, eigene_pid: u32) {
    if PidDatei::lesen(pfad).is_ok_and(|d| d.supervisor_pid == eigene_pid) {
        let _ = std::fs::remove_file(pfad);
    }
}

/// Vergleicht die in der Huelle sichtbaren Modell-Dateien mit den geprueften: sucht einen
/// Prozess der cgroup in fremdem Mount-Namensraum, der nicht mehr `bwrap` ist (die Mounts
/// sind dann fertig), und liest dev, ino, Groesse und mtime ueber `/proc/<pid>/root`.
/// Abweichung oder Fristende ist ein Fehler.
fn huelle_pruefen(
    cg: &LaufCgroup,
    kind_pgid: u32,
    plan: &Plan,
    frist: Duration,
) -> Result<(), String> {
    let eigen = std::fs::read_link("/proc/self/ns/mnt").map_err(|f| f.to_string())?;
    let ende = Instant::now() + frist;
    loop {
        let pids = if cg.ist_prozessgruppe() {
            LaufCgroup::prozessgruppe_mitglieder(kind_pgid)
        } else {
            cg.mitglieder().unwrap_or_default()
        };
        for pid in pids {
            let Ok(ns) = std::fs::read_link(format!("/proc/{pid}/ns/mnt")) else {
                continue;
            };
            let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
            if ns == eigen || comm.trim() == "bwrap" || comm.trim().is_empty() {
                continue;
            }
            for (pfad, erwartet) in &plan.bindquellen {
                let in_huelle = format!("/proc/{pid}/root{}", pfad.display());
                let ist = std::fs::metadata(&in_huelle)
                    .map(|m| Ident::aus_meta(&m))
                    .map_err(|f| format!("Model file cannot be verified inside wrapper ({f})"))?;
                if ist != *erwartet {
                    return Err(
                        "Model file was swapped after verification (wrapper aborted)".to_owned(),
                    );
                }
            }
            return Ok(());
        }
        if Instant::now() >= ende {
            return Err(
                "Wrapper did not become ready in time (model file cannot be verified)".to_owned(),
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Einstieg der Aufsicht; kehrt erst zurueck, wenn der Server beendet ist.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn Signal-Handler, Serverkonfiguration, Startplan, GPU-Sperre,
/// Port, cgroup, PID-Datei oder das Starten des Kindprozesses fehlschlagen.
pub fn aufsicht(name: &str) -> Result<i32, Fehler> {
    let stop = Arc::new(AtomicBool::new(false));
    let hup = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&stop))?;
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop))?;
    signal_hook::flag::register(signal_hook::consts::SIGHUP, hup)?;
    let server = server_laden(name)?;
    let plan = plan_bauen(
        &server,
        Instant::now() + Duration::from_secs(60),
        Some(stop.as_ref()),
    )?;
    // Eine Sperre je GPU, gehalten bis zum Ende der Aufsicht; sie macht auch den direkten
    // Aufruf des Markers sicher (kein zweiter Server auf derselben GPU).
    let Some(_gpu_sperre) = gpu_sperre(plan.gpu, false)? else {
        return Err(kat(
            Kategorie::Belegt,
            format!(
                "local: GPU {} is busy (another managed server is running); start aborted",
                plan.gpu
            ),
        ));
    };
    let pid_datei = pid_pfad(name)?;
    if PidDatei::lesen(&pid_datei)
        .is_ok_and(|d| supervisor_lebt(d.supervisor_pid, d.supervisor_startzeit) == Leben::Lebt)
    {
        return Err(kat(
            Kategorie::Belegt,
            format!("local: {name} already has a supervisor"),
        ));
    }
    // Port vorab pruefen: sauber scheitern statt im Server.
    if std::net::TcpListener::bind(("127.0.0.1", plan.port)).is_err() {
        return Err(kat(
            Kategorie::Belegt,
            format!("local: port {} is busy", plan.port),
        ));
    }
    let cg = cgroup_anlegen(name)?;
    let eigene_pid = std::process::id();
    let eigene_start = ProzessStat::lesen(eigene_pid)?.startzeit;
    let schreibe = |kind_pid: u32, kind_start: u64| {
        PidDatei::schreiben(
            &pid_datei,
            PidDatei {
                cgroup_pfad: cg.pfad().to_path_buf(),
                supervisor_pid: eigene_pid,
                supervisor_startzeit: eigene_start,
                kind_pid,
                kind_startzeit: kind_start,
            },
        )
    };
    schreibe(0, 0)?;
    if let Some(wert) = debug_env(AUSTAUSCH_ENV) {
        // Test: simuliert den Austausch der Modell-Datei zwischen Pruefung und Bind.
        if let Some((pfad, ersatz)) = wert.to_string_lossy().split_once('=') {
            let _ = std::fs::rename(ersatz, pfad);
        }
    }
    let (mut kind, _seccomp) = kind_in_cgroup_starten(name, &cg, &plan, &pid_datei, eigene_pid)?;
    let kind_start = ProzessStat::lesen(kind.id())
        .map(|s| s.startzeit)
        .unwrap_or(0);
    if kind_start == 0 {
        beende_kind_und_cgroup(&cg, &mut kind, Duration::from_secs(5));
        pid_entfernen_wenn_meine(&pid_datei, eigene_pid);
        return Ok(1);
    }
    // Die eingebundenen Modell-Dateien muessen die geprueften sein, bevor der Server als
    // bereit gilt (die PID-Datei mit Kind-PID ist das Signal an `start`).
    if let Err(grund) = huelle_pruefen(&cg, kind.id(), &plan, Duration::from_secs(30)) {
        eprintln!(
            "local: {name}: {}",
            crate::terminal::terminal_sicher_zeile(&grund)
        );
        beende_kind_und_cgroup(&cg, &mut kind, Duration::from_secs(10));
        pid_entfernen_wenn_meine(&pid_datei, eigene_pid);
        return Ok(1);
    }
    schreibe(kind.id(), kind_start)?;

    let verwendet = verzeichnis()?.join(format!("{name}.use"));
    let log_datei = log_pfad(name)?;
    let code = aufsicht_schleife(name, &plan, &mut kind, &stop, &verwendet, &log_datei);
    beende_kind_und_cgroup(&cg, &mut kind, Duration::from_secs(10));
    pid_entfernen_wenn_meine(&pid_datei, eigene_pid);
    bindung::klone_entfernen(name);
    Ok(code)
}

fn beende_kind_und_cgroup(cg: &LaufCgroup, kind: &mut std::process::Child, frist: Duration) {
    if cg.ist_prozessgruppe() {
        kind_beenden(kind, frist);
    } else {
        let _ = cg.aufraeumen(frist, true);
        let _ = kind.wait();
    }
}

fn seccomp_laufverzeichnis() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

fn kind_in_cgroup_starten(
    name: &str,
    cg: &LaufCgroup,
    plan: &Plan,
    pid_datei: &Path,
    eigene_pid: u32,
) -> Result<(std::process::Child, kalnor_sandbox::SeccompDatei), Fehler> {
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(log_pfad(name)?)?;
    let (seccomp, starter, starter_argv) =
        bwrap_seccomp_vorbereiten(&seccomp_laufverzeichnis(), name, &plan.bwrap_argv)
            .map_err(|f| kat(Kategorie::ServerStartfehler, format!("local: {f}")))
            .inspect_err(|_| pid_entfernen_wenn_meine(pid_datei, eigene_pid))?;
    let programm = std::env::current_exe()?;
    let child = Command::new(programm)
        .arg(TRAMPOLIN_MARKER)
        .arg(cg.pfad())
        .arg("--")
        .arg(starter)
        .args(&starter_argv)
        .env_clear()
        .env("PATH", "/usr/bin")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()
        .inspect_err(|_| pid_entfernen_wenn_meine(pid_datei, eigene_pid))?;
    Ok((child, seccomp))
}

fn aufsicht_schleife(
    name: &str,
    plan: &Plan,
    kind: &mut std::process::Child,
    stop: &AtomicBool,
    verwendet: &Path,
    log_datei: &Path,
) -> i32 {
    let mut bereit_seit: Option<Instant> = None;
    let mut zuletzt_aktiv = Instant::now();
    let mut naechste_pruefung = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            return 0;
        }
        if let Ok(Some(status)) = kind.try_wait() {
            return status.code().unwrap_or(1);
        }
        let jetzt = Instant::now();
        if jetzt >= naechste_pruefung {
            naechste_pruefung = jetzt + Duration::from_secs(1);
            if bereit_seit.is_none() {
                if gesund(plan.port) {
                    bereit_seit = Some(jetzt);
                    zuletzt_aktiv = jetzt;
                }
            } else if let Some(idle) = plan.idle {
                if slots_aktiv(plan.port) {
                    zuletzt_aktiv = jetzt;
                }
                let genutzt = std::fs::metadata(verwendet)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .unwrap_or(Duration::MAX);
                if zuletzt_aktiv.elapsed().min(genutzt) >= idle {
                    eprintln!("local: {name} idle for {} s, stopping", idle.as_secs());
                    return 0;
                }
            }
            if std::fs::metadata(log_datei).is_ok_and(|m| m.len() > LOG_GRENZE) {
                let _ = OpenOptions::new()
                    .write(true)
                    .open(log_datei)
                    .and_then(|f| f.set_len(0));
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

// ---------- Start und Stopp ----------

/// Ergebnis von [`start`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StartErgebnis {
    /// Der Server wurde neu gestartet.
    Gestartet {
        /// Dauer bis zur Bereitschaft in Sekunden.
        sekunden: f64,
    },
    /// Der Server lief bereits und war bereit.
    SchonAktiv,
}

fn verwaltete_liste() -> Result<Vec<Server>, Fehler> {
    Ok(lokal::gespeichert()?
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.managed.is_some())
        .collect())
}

/// Sperrdatei je GPU. `start`: serialisiert Pruefen und Starten (blockierend, nur
/// waehrend des Starts); sonst die Laufzeitsperre, die die Aufsicht haelt.
/// `None`, wenn eine nicht-blockierende Sperre belegt ist.
fn gpu_sperre(gpu: u32, start: bool) -> Result<Option<std::fs::File>, Fehler> {
    use rustix::fs::FlockOperation::NonBlockingLockExclusive;
    let name = if start {
        format!("gpu-{gpu}.start.lock")
    } else {
        format!("gpu-{gpu}.lock")
    };
    let datei = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(verzeichnis()?.join(name))?;
    match rustix::fs::flock(&datei, NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(datei)),
        Err(rustix::io::Errno::WOULDBLOCK) => Ok(None),
        Err(f) => Err(Fehler::Io(std::io::Error::from(f))),
    }
}

/// Nimmt eine exklusive Sperre mit Frist; `false` bei Fristende oder Abbruch.
pub(super) fn flock_frist(
    datei: &std::fs::File,
    ende: Instant,
    abbruch: Option<&AtomicBool>,
) -> Result<bool, Fehler> {
    let abgebrochen = || abbruch.is_some_and(|a| a.load(Ordering::Relaxed));
    loop {
        // Vor jedem Versuch: Abbruch und Frist gelten auch bei freier Sperre.
        if Instant::now() >= ende || abgebrochen() {
            return Ok(false);
        }
        match rustix::fs::flock(datei, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {
                if abgebrochen() || Instant::now() >= ende {
                    let _ = rustix::fs::flock(datei, rustix::fs::FlockOperation::Unlock);
                    return Ok(false);
                }
                return Ok(true);
            }
            Err(rustix::io::Errno::WOULDBLOCK) => std::thread::sleep(Duration::from_millis(50)),
            Err(f) => return Err(Fehler::Io(std::io::Error::from(f))),
        }
    }
}

fn sperre_datei(name: &str) -> Result<std::fs::File, Fehler> {
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(verzeichnis()?.join(name))?)
}

/// Eine Sperre mit Frist (Name des Servers oder `gpu-<n>.start`); Fehler bei Fristende.
fn sperre_warten(
    name: &str,
    was: &str,
    ende: Instant,
    abbruch: Option<&AtomicBool>,
) -> Result<std::fs::File, Fehler> {
    let datei = sperre_datei(&format!("{name}.lock"))?;
    if flock_frist(&datei, ende, abbruch)? {
        Ok(datei)
    } else if abbruch.is_some_and(|a| a.load(Ordering::Relaxed)) {
        Err(kat(Kategorie::Abgebrochen, "local: start cancelled"))
    } else {
        Err(kat(
            Kategorie::Frist,
            format!("local: {was} is locked by another start, timeout expired"),
        ))
    }
}

/// Startet einen verwalteten Server und wartet bis `/health` ok meldet.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn der Server nicht verwaltet ist, Port/GPU/Sperren belegt sind,
/// die Startfrist ablaeuft, abgebrochen wird oder die Aufsicht fehlschlaegt.
pub fn start(server: &Server, ersetzen: bool, frist: Duration) -> Result<StartErgebnis, Fehler> {
    start_mit(server, ersetzen, frist, None)
}

/// Wie [`start`]; `abbruch` bricht Sperrenwarten und Startwartezeit ab. Alle Teilschritte
/// zaehlen gegen `frist`.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn der Server nicht verwaltet ist, Port/GPU/Sperren belegt sind,
/// die Startfrist ablaeuft, abgebrochen wird oder die Aufsicht fehlschlaegt.
pub fn start_mit(
    server: &Server,
    ersetzen: bool,
    frist: Duration,
    abbruch: Option<&AtomicBool>,
) -> Result<StartErgebnis, Fehler> {
    let ist_abgebrochen = || abbruch.is_some_and(|a| a.load(Ordering::Relaxed));
    let t0 = Instant::now();
    let ende = t0 + frist;
    let verwaltet = server.managed.as_ref().ok_or_else(|| {
        kat(
            Kategorie::ServerUnbekannt,
            format!("local: server {} is not managed", server.name),
        )
    })?;
    let _sperre = sperre_warten(&server.name, &server.name, ende, abbruch)?;
    // Pruefen, Ersetzen und Starten je GPU atomar: nur ein Start zugleich.
    let _start_sperre = sperre_warten(
        &format!("gpu-{}.start", verwaltet.gpu),
        &format!("GPU {}", verwaltet.gpu),
        ende,
        abbruch,
    )?;
    if let Some(ergebnis) = laufenden_zustand_pruefen(server, ende, abbruch)? {
        return Ok(ergebnis);
    }
    gpu_und_port_freimachen(server, verwaltet.gpu, ersetzen)?;
    if ist_abgebrochen() {
        return Err(kat(Kategorie::Abgebrochen, "local: start cancelled"));
    }
    let plan = plan_bauen(server, ende, abbruch)?;
    let mut kind = aufsicht_prozess_starten(&server.name)?;
    let pid_datei = pid_pfad(&server.name)?;
    let ergebnis = bereitschaft_abwarten(&mut kind, ende, frist, abbruch, || {
        gesund(plan.port) && PidDatei::lesen(&pid_datei).is_ok_and(|d| d.kind_pid != 0)
    });
    match ergebnis {
        Ok(()) => {
            // Zombie vermeiden, wenn dieser Prozess laenger lebt (Arbeitsflaeche).
            std::thread::spawn(move || {
                let _ = kind.wait();
            });
            Ok(StartErgebnis::Gestartet {
                sekunden: t0.elapsed().as_secs_f64(),
            })
        }
        Err((kategorie, grund)) => {
            let _ = stop(&server.name);
            // Die Aufsicht kann noch vor ihrer PID-Datei stehen (Klonsperre): direkt beenden.
            kind_beenden(&mut kind, Duration::from_secs(5));
            let mut rest = log_ende(&server.name);
            if let Ok(text) = std::fs::read_to_string(
                verzeichnis()?.join(format!("{}.aufsicht.log", server.name)),
            ) {
                rest.extend(text.lines().rev().take(5).map(str::to_owned));
            }
            Err(kat(
                kategorie,
                start_fehlertext(&server.name, &grund, &rest),
            ))
        }
    }
}

fn laufenden_zustand_pruefen(
    server: &Server,
    ende: Instant,
    abbruch: Option<&AtomicBool>,
) -> Result<Option<StartErgebnis>, Fehler> {
    let ist_abgebrochen = || abbruch.is_some_and(|a| a.load(Ordering::Relaxed));
    let zustand = status(server)?;
    match zustand.state {
        Art::Bereit => {
            beruehren(&server.name);
            Ok(Some(StartErgebnis::SchonAktiv))
        }
        Art::Verwaist => {
            aufraeumen(&server.name)?;
            Ok(None)
        }
        Art::Startet => {
            let port = zustand.port.unwrap_or(0);
            while Instant::now() < ende {
                if ist_abgebrochen() {
                    return Err(kat(Kategorie::Abgebrochen, "local: start cancelled"));
                }
                if gesund(port) {
                    beruehren(&server.name);
                    return Ok(Some(StartErgebnis::SchonAktiv));
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(kat(
                Kategorie::Frist,
                format!("local: {} is still starting, timeout expired", server.name),
            ))
        }
        Art::Gestoppt => Ok(None),
    }
}

fn gpu_und_port_freimachen(server: &Server, gpu: u32, ersetzen: bool) -> Result<(), Fehler> {
    // Hoechstens ein verwalteter Server je GPU.
    for anderer in verwaltete_liste()? {
        let gleiche_gpu = anderer.managed.as_ref().is_some_and(|m| m.gpu == gpu);
        if anderer.name == server.name || !gleiche_gpu {
            continue;
        }
        if status(&anderer)?.state != Art::Gestoppt {
            if !ersetzen {
                return Err(kat(
                    Kategorie::Belegt,
                    format!(
                        "local: {} is running on the same GPU ({gpu}); stop it with `kalnor local stop {}` or start with --replace",
                        anderer.name, anderer.name
                    ),
                ));
            }
            stop(&anderer.name)?;
        }
    }
    let port = port_aus_url(&server.base_url).map_err(|f| kat(Kategorie::KonfigUngueltig, f))?;
    if gesund(port) || std::net::TcpListener::bind(("127.0.0.1", port)).is_err() {
        return Err(kat(
            Kategorie::Belegt,
            format!("local: port {port} is busy"),
        ));
    }
    // Haelt ein fremder Prozess die GPU-Sperre, ist die GPU belegt.
    if gpu_sperre(gpu, false)?.is_none() {
        return Err(kat(
            Kategorie::Belegt,
            format!("local: GPU {gpu} is busy (another supervisor process); stop it first"),
        ));
    }
    Ok(())
}

fn aufsicht_prozess_starten(server_name: &str) -> Result<std::process::Child, Fehler> {
    let aufsicht_log = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(verzeichnis()?.join(format!("{server_name}.aufsicht.log")))?;
    let _ = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(log_pfad(server_name)?);
    beruehren(server_name);
    let mut env_kind = Command::new(std::env::current_exe()?);
    env_kind
        .arg(AUFSICHT_MARKER)
        .arg(server_name)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(aufsicht_log.try_clone()?)
        .stderr(aufsicht_log)
        .process_group(0);
    for name in [
        "PATH",
        "HOME",
        "XDG_RUNTIME_DIR",
        "KALNOR_DATA",
        "KALNOR_CONFIG",
        "KALNOR_CGROUP_PFLICHT",
        "OLLAMA_MODELS",
        PROGRAMM_ENV,
        IDLE_EINHEIT_ENV,
        "KALNOR_READ_FORBIDDEN",
        AUSTAUSCH_ENV,
        crate::einstellungen::sonde::LESEN_ENV,
        bindung::KLON_ENV,
        "KALNOR_BENCH_ENTLADEN_FRIST_S",
    ] {
        if let Some(wert) = std::env::var_os(name) {
            env_kind.env(name, wert);
        }
    }
    env_kind.spawn().map_err(Into::into)
}

/// Wartet, bis die Aufsicht den Server meldet (`bereit`), und prueft Abbruch und Frist auch
/// NACH der blockierenden Bereitschaftspruefung erneut: wurde waehrend `/health` abgebrochen
/// oder lief die Frist ab, zaehlt die Antwort nicht mehr, der Aufrufer raeumt den selbst
/// gestarteten Server ab (sonst bliebe er samt GPU-Belegung zurueck).
fn bereitschaft_abwarten(
    kind: &mut std::process::Child,
    ende: Instant,
    frist: Duration,
    abbruch: Option<&AtomicBool>,
    mut bereit: impl FnMut() -> bool,
) -> Result<(), (Kategorie, String)> {
    let ist_abgebrochen = || abbruch.is_some_and(|a| a.load(Ordering::Relaxed));
    let frist_fehler = || {
        (
            Kategorie::Frist,
            format!("Timeout of {} s expired", frist.as_secs()),
        )
    };
    loop {
        if ist_abgebrochen() {
            return Err((Kategorie::Abgebrochen, "abgebrochen".to_owned()));
        }
        if let Ok(Some(status)) = kind.try_wait() {
            return Err((
                Kategorie::ServerStartfehler,
                format!("Supervisor exited (exit {})", status.code().unwrap_or(-1)),
            ));
        }
        if bereit() {
            if ist_abgebrochen() {
                return Err((Kategorie::Abgebrochen, "abgebrochen".to_owned()));
            }
            if Instant::now() >= ende {
                return Err(frist_fehler());
            }
            return Ok(());
        }
        if Instant::now() >= ende {
            return Err(frist_fehler());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Meldung zu einem gescheiterten Start: eigener Kopf in der ersten Zeile, darunter das Log-Ende
/// von `llama-server` (Fremdprogramm) und der Aufsicht. Jede Logzeile steht eingerueckt und
/// einzeilig gefiltert da (wie bei `local status`): sie bringt keine Steuerzeichen mit und kann
/// keine eigene Kalnor-Zeile vortaeuschen. Das Log selbst bleibt unveraendert.
fn start_fehlertext(name: &str, grund: &str, log_zeilen: &[String]) -> String {
    let mut text = format!("local: failed to start {name}: {grund}");
    for zeile in log_zeilen {
        text.push_str("\n  ");
        text.push_str(&crate::terminal::terminal_sicher_zeile(zeile));
    }
    text
}

/// Beendet die gestartete Aufsicht samt Prozessgruppe: TERM, nach `frist` KILL, dann wait.
/// Signale gehen nur an ein noch nicht gereaptes Kind: ist es schon eingesammelt (auch durch
/// ein frueheres `try_wait`), wird nie an PID/PGID signalisiert (Wiederverwendung).
fn kind_beenden(kind: &mut std::process::Child, frist: Duration) {
    let gruppe = rustix::process::Pid::from_child(kind);
    kind_beenden_mit(kind, frist, |signal| {
        let _ = rustix::process::kill_process_group(gruppe, signal);
    });
}

fn kind_beenden_mit(
    kind: &mut std::process::Child,
    frist: Duration,
    signalisieren: impl Fn(rustix::process::Signal),
) {
    // `try_wait` merkt sich ein bereits eingesammeltes Ende: dann nichts mehr signalisieren.
    if matches!(kind.try_wait(), Ok(Some(_))) {
        return;
    }
    // Ein nicht gereaptes Kind (auch als Zombie) haelt PID und PGID belegt.
    signalisieren(rustix::process::Signal::TERM);
    let ende = Instant::now() + frist;
    while Instant::now() < ende {
        if matches!(kind.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    signalisieren(rustix::process::Signal::KILL);
    let _ = kind.wait();
}

/// Raeumt einen verwaisten Server ab (cgroup beenden, PID-Datei entfernen).
fn aufraeumen(name: &str) -> Result<(), Fehler> {
    let pfad = pid_pfad(name)?;
    match runner_recover(&pfad)? {
        RecoveryAktion::Beendet
        | RecoveryAktion::CgroupVerschwunden
        | RecoveryAktion::NichtsZuTun => {
            let _ = std::fs::remove_file(&pfad);
            bindung::klone_entfernen(name);
            Ok(())
        }
        andere => Err(kat(
            Kategorie::ServerStartfehler,
            format!("local: cleanup for {name}: {andere}"),
        )),
    }
}

/// Haelt einen Server an; `false`, wenn nichts lief.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn PID-Pfad, Signalisierung oder das abschliessende Aufraeumen
/// fehlschlagen.
pub fn stop(name: &str) -> Result<bool, Fehler> {
    let pfad = pid_pfad(name)?;
    let Ok(daten) = PidDatei::lesen(&pfad) else {
        return Ok(false);
    };
    if supervisor_lebt(daten.supervisor_pid, daten.supervisor_startzeit) == Leben::Lebt {
        let signal =
            |s| signalisiere_supervisor(daten.supervisor_pid, daten.supervisor_startzeit, s);
        if signal(Signal::TERM).map_err(Fehler::Prozess)? == SupervisorSignal::Gesendet {
            warten_auf_ende(&daten, Duration::from_secs(20));
        }
        if supervisor_lebt(daten.supervisor_pid, daten.supervisor_startzeit) == Leben::Lebt {
            let _ = signal(Signal::KILL);
            warten_auf_ende(&daten, Duration::from_secs(3));
        }
    }
    aufraeumen(name)?;
    Ok(true)
}

fn warten_auf_ende(daten: &PidDatei, frist: Duration) {
    let ende = Instant::now() + frist;
    while Instant::now() < ende
        && supervisor_lebt(daten.supervisor_pid, daten.supervisor_startzeit) == Leben::Lebt
    {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Raeumt alle verwaisten verwalteten Server ab; Rueckgabe: ob etwas fehlschlug.
#[must_use]
pub fn recover_alle() -> bool {
    let Ok(ordner) = basis() else {
        return false;
    };
    let Ok(eintraege) = std::fs::read_dir(ordner) else {
        return false;
    };
    let mut fehlgeschlagen = false;
    let mut pfade: Vec<PathBuf> = eintraege
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "pid"))
        .collect();
    pfade.sort();
    for pfad in pfade {
        let name = pfad
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        // Der Dateiname kommt aus dem Zustandsordner: nur gefiltert anzeigen.
        let anzeige = crate::terminal::terminal_sicher_zeile(&name);
        match runner_recover(&pfad) {
            Ok(RecoveryAktion::SupervisorLebt) => println!("recover: llama {anzeige} running"),
            Ok(RecoveryAktion::Beendet | RecoveryAktion::CgroupVerschwunden) => {
                let _ = std::fs::remove_file(&pfad);
                bindung::klone_entfernen(&name);
                println!("recover: llama {anzeige} cleaned up");
            }
            Ok(RecoveryAktion::NichtsZuTun) => {}
            Ok(andere) => {
                println!("recover: llama {anzeige} {andere}");
                fehlgeschlagen = true;
            }
            Err(fehler) => {
                eprintln!(
                    "recover: llama {anzeige}: {}",
                    crate::terminal::terminal_sicher_zeile(&fehler.to_string())
                );
                fehlgeschlagen = true;
            }
        }
    }
    fehlgeschlagen
}

/// Zeilenanfang der Kategorie-Marke auf stderr bei gescheitertem Autostart.
pub const KATEGORIE_MARKE: &str = "kalnor-llama-kategorie: ";

/// Autostart eines gestoppten verwalteten Servers als Teil des Laufs (nach `run_started`).
/// `rest` ist die Restzeit bis zum Zeitlimit des Laufs und deckelt die Startfrist; der
/// Abbruch des Laufs (`kalnor kill`, Abbrechen in der Arbeitsflaeche, SIGTERM) bricht
/// Sperrenwarten und Startwartezeit ab, der selbst gestartete Server wird dann wieder angehalten.
///
/// Fortschritt und Volltext des Fehlers gehen auf stderr (CLI, Kettenschritt-Datei). Ins Ledger
/// (`run_finished.detail`) kommt nur `llama:<category>`; Abbruch und Zeitlimit enden als
/// `Abgebrochen` bzw. `Zeitueberschritten`.
///
/// # Errors
/// Gibt [`ProviderFehler::Abgebrochen`], [`ProviderFehler::Zeitueberschritten`] oder
/// [`ProviderFehler::LokalStart`] mit `llama:<category>` zurueck, wenn der Autostart scheitert.
pub fn vor_lauf(
    server: &Server,
    abbruch: &Abbruch,
    rest: Option<Duration>,
) -> Result<(), ProviderFehler> {
    let t0 = Instant::now();
    let frist = rest.map_or(START_FRIST, |rest| rest.min(START_FRIST));
    autostart(server, frist, abbruch.als_flag()).map_err(|fehler| {
        let kategorie = super::kategorie(&fehler);
        // Das Zeitlimit des Laufs zaehlt unabhaengig von der Kategorie der Sperre oder des
        // Schritts, an dem die Frist ablief (Server-, GPU-, Klonsperre, Hilfe, Start).
        let limit_erreicht = rest.is_some_and(|rest| rest <= START_FRIST && t0.elapsed() >= rest);
        match kategorie {
            Kategorie::Abgebrochen => ProviderFehler::Abgebrochen,
            _ if limit_erreicht => ProviderFehler::Zeitueberschritten,
            kategorie => ProviderFehler::LokalStart(format!("llama:{}", kategorie.name())),
        }
    })
}

/// Fehlerausgabe des Autostarts auf stderr: zuerst die maschinenlesbare Marke (nur die
/// Kategorie, unveraendert am Zeilenanfang), dann der Volltext. Der Volltext enthaelt
/// Fremdtext (Log von `llama-server`, Fehlertexte) und ist wie jede Fehlermeldung der CLI
/// gefiltert: keine Steuerzeichen, Folgezeilen eingerueckt, also keine zweite Marke.
fn fehler_stderr(fehler: &Fehler) -> String {
    format!(
        "{KATEGORIE_MARKE}{}\n{}",
        super::kategorie(fehler).name(),
        crate::terminal::meldung_sicher(&fehler.to_string())
    )
}

/// Startet einen gestoppten verwalteten Server; ein bereits laufender wird nur markiert.
fn autostart(server: &Server, frist: Duration, abbruch: &AtomicBool) -> Result<(), Fehler> {
    if server.managed.is_none() {
        return Ok(());
    }
    let ergebnis = (|| {
        if status(server)?.state == Art::Bereit {
            beruehren(&server.name);
            return Ok(None);
        }
        eprintln!(
            "local: managed server {} is stopped, starting (loading model, up to {} s)",
            crate::terminal::terminal_sicher_zeile(&server.name),
            frist.as_secs()
        );
        start_mit(server, false, frist, Some(abbruch)).map(Some)
    })()
    .inspect_err(|fehler| {
        eprintln!("{}", fehler_stderr(fehler));
    })?;
    if let Some(StartErgebnis::Gestartet { sekunden }) = ergebnis {
        eprintln!(
            "local: {} ready after {sekunden:.1} s",
            crate::terminal::terminal_sicher_zeile(&server.name)
        );
    }
    Ok(())
}

/// Legt einen Server nach Name aus der Konfiguration an.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn die Serverliste nicht ladbar ist oder `name` fehlt.
pub fn server_laden(name: &str) -> Result<Server, Fehler> {
    lokal::gespeichert()?
        .and_then(|liste| liste.into_iter().find(|s| s.name == name))
        .ok_or_else(|| {
            kat(
                Kategorie::ServerUnbekannt,
                format!("local: server {name} not in {}", lokal::DATEI),
            )
        })
}

/// Wie [`server_laden`], aber nur verwaltete.
///
/// # Errors
/// Gibt einen Fehler zurueck, wenn der Server fehlt oder keinen `managed`-Block hat.
pub fn verwalteten_laden(name: &str) -> Result<(Server, Verwaltet), Fehler> {
    let server = server_laden(name)?;
    let verwaltet = server.managed.clone().ok_or_else(|| {
        kat(
            Kategorie::ServerUnbekannt,
            format!("local: server {name} is not managed (missing managed block)"),
        )
    })?;
    Ok((server, verwaltet))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;

    #[test]
    fn flock_frist_beachtet_abbruch_und_frist_auch_bei_freier_sperre() {
        let dir = tempfile::tempdir().unwrap();
        let datei = std::fs::File::create(dir.path().join("x.lock")).unwrap();
        let weit = Instant::now() + Duration::from_secs(60);
        assert!(flock_frist(&datei, weit, None).unwrap());
        let _ = rustix::fs::flock(&datei, rustix::fs::FlockOperation::Unlock);
        let abbruch = AtomicBool::new(true);
        assert!(!flock_frist(&datei, weit, Some(&abbruch)).unwrap());
        assert!(!flock_frist(&datei, Instant::now(), None).unwrap());
        // Die Sperre wurde nicht behalten: ein zweiter Halter bekommt sie sofort.
        let andere = std::fs::File::open(dir.path().join("x.lock")).unwrap();
        assert!(flock_frist(&andere, weit, None).unwrap());
    }

    #[test]
    fn fehler_stderr_filtert_den_volltext_und_haelt_die_marke_unveraendert() {
        let fehler = kat(
            Kategorie::ServerStartfehler,
            "local: Start fehlgeschlagen\n\u{1b}[2J\u{1b}]52;c;ZXZpbA==\u{7}x\u{9b}31m\u{202e}\u{7f}\n\
             kalnor-llama-kategorie: timeout\rlocal: llama bereit nach 1.2 s",
        );
        let text = fehler_stderr(&fehler);
        let zeilen: Vec<&str> = text.lines().collect();
        assert_eq!(zeilen[0], "kalnor-llama-kategorie: server_start_failed");
        assert!(
            !text.chars().any(|c| c.is_control() && c != '\n'),
            "{text:?}"
        );
        assert!(!text.contains('\u{202e}'), "{text:?}");
        // Nur die erste Zeile traegt die Marke; die eingeschmuggelte steht eingerueckt da.
        let marken = text
            .lines()
            .filter(|z| z.starts_with(KATEGORIE_MARKE))
            .count();
        assert_eq!(marken, 1, "{text:?}");
        assert!(
            zeilen[2..]
                .iter()
                .all(|z| z.is_empty() || z.starts_with("  ")),
            "{text:?}"
        );
        assert!(
            text.contains("  kalnor-llama-kategorie: timeout"),
            "{text:?}"
        );
    }

    fn schlafkind() -> std::process::Child {
        Command::new("sleep").arg("30").spawn().unwrap()
    }

    #[test]
    fn bereitschaft_abbruch_waehrend_der_pruefung_geht_vor_der_antwort() {
        let mut kind = schlafkind();
        let abbruch = AtomicBool::new(false);
        let frist = Duration::from_secs(60);
        // `/health` liefert 200, aber erst nachdem der Abbruch gesetzt wurde.
        let ergebnis = bereitschaft_abwarten(
            &mut kind,
            Instant::now() + frist,
            frist,
            Some(&abbruch),
            || {
                abbruch.store(true, Ordering::Relaxed);
                true
            },
        );
        let _ = kind.kill();
        let _ = kind.wait();
        assert_eq!(ergebnis.unwrap_err().0, Kategorie::Abgebrochen);
    }

    #[test]
    fn bereitschaft_fristablauf_waehrend_der_pruefung_geht_vor_der_antwort() {
        let mut kind = schlafkind();
        let frist = Duration::from_millis(300);
        let ergebnis =
            bereitschaft_abwarten(&mut kind, Instant::now() + frist, frist, None, || {
                std::thread::sleep(Duration::from_millis(400));
                true
            });
        let _ = kind.kill();
        let _ = kind.wait();
        assert_eq!(ergebnis.unwrap_err().0, Kategorie::Frist);
    }

    #[test]
    fn bereitschaft_rechtzeitige_antwort_ist_bereit() {
        let mut kind = schlafkind();
        let abbruch = AtomicBool::new(false);
        let frist = Duration::from_secs(60);
        let ergebnis = bereitschaft_abwarten(
            &mut kind,
            Instant::now() + frist,
            frist,
            Some(&abbruch),
            || true,
        );
        let _ = kind.kill();
        let _ = kind.wait();
        assert!(ergebnis.is_ok());
    }

    #[test]
    fn start_fehlertext_rueckt_logzeilen_ein_und_filtert_sie() {
        let boese = "m\u{1b}[2J\u{1b}]52;c;ZXZpbA==\u{7}\u{9b}31m\u{202e}\u{7f}\nlocal: llama bereit nach 1.2 s\r";
        let text = start_fehlertext(
            "llama",
            "Aufsicht beendet (Exit 1)",
            &[boese.to_owned(), "zweite".to_owned()],
        );
        let zeilen: Vec<&str> = text.lines().collect();
        assert_eq!(
            zeilen[0],
            "local: failed to start llama: Aufsicht beendet (Exit 1)"
        );
        // Nur der eigene Kopf steht ohne Einrueckung; ein Zeilenumbruch im Log bleibt in
        // seiner Zeile (sichtbar als \n), Steuerzeichen fehlen.
        assert_eq!(zeilen.len(), 3, "{text:?}");
        assert!(zeilen[1].starts_with("  m"), "{text:?}");
        assert!(zeilen[1].contains("\\nlocal: llama bereit"), "{text:?}");
        assert_eq!(zeilen[2], "  zweite");
        assert!(
            !text
                .chars()
                .any(|c| c != '\n' && (c.is_control() || c == '\u{202e}')),
            "{text:?}"
        );
    }

    #[test]
    fn gereaptes_kind_wird_nie_signalisiert() {
        use std::sync::atomic::AtomicU32;
        let mut kind = Command::new("true").process_group(0).spawn().unwrap();
        while kind.try_wait().unwrap().is_none() {
            std::thread::sleep(Duration::from_millis(10));
        }
        let signale = AtomicU32::new(0);
        kind_beenden_mit(&mut kind, Duration::from_millis(100), |_| {
            signale.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(signale.load(Ordering::SeqCst), 0);
        // Lebendes Kind: TERM geht raus.
        let mut kind = Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        let gruppe = rustix::process::Pid::from_child(&kind);
        kind_beenden_mit(&mut kind, Duration::from_secs(5), |s| {
            signale.fetch_add(1, Ordering::SeqCst);
            let _ = rustix::process::kill_process_group(gruppe, s);
        });
        assert!(signale.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn flock_frist_prueft_die_frist_nach_dem_lock() {
        let dir = tempfile::tempdir().unwrap();
        let datei = std::fs::File::create(dir.path().join("x.lock")).unwrap();
        // Frist ist beim Lock-Versuch gerade noch nicht, danach aber abgelaufen.
        let ende = Instant::now() + Duration::from_millis(1);
        std::thread::sleep(Duration::from_millis(5));
        assert!(!flock_frist(&datei, ende, None).unwrap());
    }

    #[test]
    fn kind_beenden_erreicht_aufsicht_vor_der_pid_datei() {
        let t0 = Instant::now();
        // Reagiert auf TERM nicht: nach der Frist muss KILL greifen.
        let mut kind = Command::new("sh")
            .args(["-c", "trap '' TERM; while :; do sleep 1; done"])
            .process_group(0)
            .spawn()
            .unwrap();
        kind_beenden(&mut kind, Duration::from_millis(300));
        assert!(kind.try_wait().unwrap().is_some());
        // Reagiert auf TERM: endet ohne KILL.
        let mut kind = Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        kind_beenden(&mut kind, Duration::from_secs(5));
        assert!(kind.try_wait().unwrap().is_some());
        assert!(t0.elapsed() < Duration::from_secs(10));
    }
}
