//! Sondenlaeufer: der einzige Ort, an dem Kalnor ein Fremdprogramm fuer eine Abfrage startet
//! (`nvidia-smi`, `<cli> --version`, `llama-server --help`, `codex app-server`).
//!
//! - **Typisierte Arten** ([`Sondenart`]): Programm, Argumente, Profil, Frist und Ausgabegrenze
//!   stehen je Art fest. Freie Argumente gibt es nicht; dynamische Teile sind getypt (GPU-Index
//!   als `u8`, 0 bis 15).
//! - **Rechteprofile** ([`Profil`]): jeder Lauf steckt in `bwrap` (Lese-Sandbox des Codex-Laufs),
//!   mit leerer Umgebung bis auf eine kleine Erlaubtliste, Home als tmpfs, ohne Kalnor-Ordner,
//!   mit leerem Arbeitsverzeichnis und `--unshare-pid --die-with-parent`. `Isolated` hat kein
//!   Netz, `Authenticated` nur das Netz und die `auth.json` von Codex.
//! - **Eine Frist** fuer Prozess, Nachkommen und beide Ausgabestroeme. Danach endet die Huelle;
//!   weil sie die Wurzel des PID-Namespace ist, endet alles darunter, auch Nachkommen, die per
//!   `setsid` die Prozessgruppe verlassen haben.
//! - **Ausgabegrenze mit Abweisung**: je Strom hoechstens Grenze Bytes; mehr ergibt
//!   [`SondeFehler::ToolOutputInvalid`], nie eine gekuerzte Ausgabe. Nur UTF-8 gilt.
//!
//! Eine Shell gibt es nie. Scheitert die Huelle, gibt es keinen Lauf ohne Huelle.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, ChildStdin, ChildStdout, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kalnor_sandbox::{Haertung, LeseSandbox};

use crate::codex::{PfadFehler, huelle_pfade_pruefen, kette_sicher};
use crate::hilfsprozess::{
    Gelesen, Gruppe, MARKE_NAME, NACHLAUF, lies_stueck, nicht_blockierend, umgebung_codex,
    warte_lesbar,
};

/// Einzig zulaessige Huelle.
pub const BWRAP: &str = "/usr/bin/bwrap";
/// Fester Pfad von `nvidia-smi`.
pub const NVIDIA_SMI: &str = "/usr/bin/nvidia-smi";
/// Debug-Hilfe fuer Tests: Pfad eines Ersatzes fuer `nvidia-smi` (im Release-Build ohne Wirkung).
pub const NVIDIA_SMI_ENV: &str = "KALNOR_NVIDIA_SMI";
/// Debug-Hilfe fuer Tests: durch `:` getrennte absolute Pfade, die zusaetzlich lesend in die
/// Huelle kommen (etwa ein Programm, das ein Test-Skript aufruft). Im Release-Build ohne Wirkung.
pub const LESEN_ENV: &str = "KALNOR_SONDE_LESEN";
/// Arbeitsverzeichnis in der Huelle: ein frisches, leeres, nur lesbares tmpfs.
const ARBEIT: &str = "/tmp/kalnor-sonde";
/// Home in der Huelle, wenn `HOME` fehlt.
const HOME_ERSATZ: &str = "/home/kalnor-sonde";
/// Hoechster GPU-Index einer `NvidiaQuery`.
const GPU_MAX: u8 = 15;

/// Fremde Abo-CLI, deren Version abgefragt wird.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cli {
    /// Claude Code CLI.
    Claude,
    /// OpenAI Codex CLI.
    Codex,
    /// Antigravity (`agy`) CLI.
    Agy,
}

/// Rechteprofil einer Sondenart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profil {
    /// Kein Netz, Home als tmpfs, keine Kalnor-Ordner.
    Isolated,
    /// Wie die Codex-Huelle des Laufs: Netz, Home als tmpfs, nur `auth.json` eingebunden.
    Authenticated,
    /// Wie die Agy-Huelle: Netz, Home als tmpfs, isolierter D-Bus-Secret-Proxy unter `/tmp/agy-bus`.
    AgyAuthenticated,
    /// Rein lesend fuer `claude auth status`: ohne Netz, Home als tmpfs, nur `~/.claude/.credentials.json` lesend.
    ClaudeAuthenticated,
}

/// Was die Sonde ausfuehrt. Keine freien Argumente.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sondenart {
    /// `nvidia-smi --query-gpu=... --format=csv,noheader,nounits [-i N]`, N 0 bis 15.
    NvidiaQuery {
        /// Optionaler NVIDIA-GPU-Index (0..=15).
        gpu: Option<u8>,
    },
    /// `<programm> --version`.
    CliVersion(Cli),
    /// `llama-server --help`.
    LlamaHelp,
    /// `codex app-server` (interaktiv ueber stdin/stdout, siehe [`Sonde`]).
    CodexAppServer,
    /// `agy models` (mit isoliertem D-Bus-Secret-Proxy).
    AgyModels,
    /// `agy agents` (mit isoliertem D-Bus-Secret-Proxy).
    AgyAgents,
    /// `agy -p /usage --output-format stream-json` (mit isoliertem D-Bus-Secret-Proxy).
    AgyUsage,
    /// `claude auth status --json` (rein lesend mit geprueften Claude-Login-Dateien, ohne Netz).
    ClaudeAuthStatus,
}

impl Sondenart {
    /// Rechteprofil.
    #[must_use]
    pub fn profil(self) -> Profil {
        match self {
            Self::CodexAppServer => Profil::Authenticated,
            Self::AgyModels | Self::AgyAgents | Self::AgyUsage => Profil::AgyAuthenticated,
            Self::ClaudeAuthStatus => Profil::ClaudeAuthenticated,
            _ => Profil::Isolated,
        }
    }

    /// Hoechstfrist.
    #[must_use]
    pub const fn frist(self) -> Duration {
        Duration::from_secs(match self {
            Self::NvidiaQuery { .. } => 5,
            Self::CliVersion(_) => 3,
            Self::LlamaHelp => 30,
            Self::CodexAppServer | Self::AgyUsage => 10,
            Self::AgyModels | Self::AgyAgents | Self::ClaudeAuthStatus => 6,
        })
    }

    /// Ausgabegrenze je Strom in Bytes.
    #[must_use]
    pub fn grenze(self) -> usize {
        match self {
            Self::NvidiaQuery { .. } => 64 * 1024,
            Self::CliVersion(_) => 4 * 1024,
            Self::LlamaHelp => 512 * 1024,
            Self::CodexAppServer => 1024 * 1024,
            Self::AgyModels | Self::AgyAgents | Self::AgyUsage | Self::ClaudeAuthStatus => {
                64 * 1024
            }
        }
    }

    /// Wird stderr gelesen? (Sonst `/dev/null`: ein ungelesener Strom wuerde das Programm
    /// irgendwann blockieren.)
    fn stderr_lesen(self) -> bool {
        matches!(
            self,
            Self::CliVersion(_)
                | Self::LlamaHelp
                | Self::AgyModels
                | Self::AgyAgents
                | Self::AgyUsage
                | Self::ClaudeAuthStatus
        )
    }

    fn argumente(self) -> Result<Vec<String>, SondeFehler> {
        Ok(match self {
            Self::NvidiaQuery { gpu } => {
                let mut a = Vec::new();
                if let Some(index) = gpu {
                    if index > GPU_MAX {
                        return Err(SondeFehler::UngueltigeArt);
                    }
                    a.push("-i".to_owned());
                    a.push(index.to_string());
                }
                a.push(
                    "--query-gpu=index,name,memory.total,memory.used,memory.free,driver_version"
                        .to_owned(),
                );
                a.push("--format=csv,noheader,nounits".to_owned());
                a
            }
            Self::CliVersion(_) => vec!["--version".to_owned()],
            Self::LlamaHelp => vec!["--help".to_owned()],
            Self::CodexAppServer => vec!["app-server".to_owned()],
            Self::AgyModels => vec!["models".to_owned()],
            Self::AgyAgents => vec!["agents".to_owned()],
            Self::AgyUsage => vec![
                "-p".to_owned(),
                "/usage".to_owned(),
                "--output-format".to_owned(),
                "stream-json".to_owned(),
            ],
            Self::ClaudeAuthStatus => {
                vec!["auth".to_owned(), "status".to_owned(), "--json".to_owned()]
            }
        })
    }
}

/// Warum eine Sonde keine Ausgabe liefert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SondeFehler {
    /// Die Art ist ungueltig (GPU-Index ausserhalb 0 bis 15).
    UngueltigeArt,
    /// Programm oder Ordner fuer alle schreibbar: die Sonde startet nicht.
    ProbeRefused,
    /// Programm nicht gefunden, Huelle nicht baubar oder nicht startbar.
    Start,
    /// Die Frist ist abgelaufen.
    Frist,
    /// Das uebergebene Flag wurde gesetzt.
    Abbruch,
    /// Ausgabe ueber der Grenze oder kein UTF-8.
    ToolOutputInvalid,
}

impl SondeFehler {
    /// Stabile Kennung (ASCII).
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::UngueltigeArt => "probe_invalid",
            Self::ProbeRefused => "probe_refused",
            Self::Start => "probe_start_failed",
            Self::Frist => "probe_timeout",
            Self::Abbruch => "probe_aborted",
            Self::ToolOutputInvalid => "tool_output_invalid",
        }
    }
}

impl fmt::Display for SondeFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UngueltigeArt => "ungültige Sondenart",
            Self::ProbeRefused => {
                "Pfadkette des Programms ist fremd besessen oder für Gruppe oder alle schreibbar"
            }
            Self::Start => "Programm nicht startbar",
            Self::Frist => "Frist abgelaufen",
            Self::Abbruch => "abgebrochen",
            Self::ToolOutputInvalid => "Ausgabe zu groß oder kein UTF-8",
        })
    }
}

/// Ausgabe einer abgeschlossenen Sonde (beide Strome gueltiges UTF-8 unter der Grenze).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SondenAusgabe {
    /// Gesammelte Standardausgabe.
    pub stdout: String,
    /// Leer bei Arten, die stderr nicht lesen.
    pub stderr: String,
}

fn debug_env(name: &str) -> Option<OsString> {
    if cfg!(debug_assertions) {
        std::env::var_os(name).filter(|w| !w.is_empty())
    } else {
        None
    }
}

/// Programm der Art: `nvidia-smi` fest (im Debug-Build per Haken ersetzbar), sonst vom
/// Aufrufer genannt.
#[must_use]
pub fn nvidia_programm() -> PathBuf {
    debug_env(NVIDIA_SMI_ENV).map_or_else(|| PathBuf::from(NVIDIA_SMI), PathBuf::from)
}

/// Loest das Programm kanonisch auf und prueft die Pfadkette ([`kette_sicher`]). Genau der
/// kanonische Pfad geht an bwrap.
fn programm_pruefen(programm: &Path) -> Result<PathBuf, SondeFehler> {
    let pfad = crate::codex::programm_aufloesen(programm, std::env::var_os("PATH").as_deref())
        .ok_or(SondeFehler::Start)?;
    if !kette_sicher(&pfad) {
        return Err(SondeFehler::ProbeRefused);
    }
    Ok(pfad)
}

fn home_aus(umgebung: &BTreeMap<String, String>) -> PathBuf {
    umgebung
        .get("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .unwrap_or_else(|| PathBuf::from(HOME_ERSATZ))
}

/// Nur die Programmdatei kommt lesend in die Huelle (ausser unter `/usr`), nie ihr Ordner:
/// ein Ordner wie `/tmp` oder `/run/user/<uid>` brächte fremde Sockets (D-Bus, Wayland) hinein.
fn datei_des_programms(programm: &Path) -> Vec<PathBuf> {
    if programm.starts_with("/usr") {
        return Vec::new();
    }
    vec![programm.to_path_buf()]
}

fn zusatz_lesen() -> Vec<PathBuf> {
    debug_env(LESEN_ENV)
        .map(|w| {
            w.to_string_lossy()
                .split(':')
                .filter(|t| !t.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
fn huelle_bauen(
    art: Sondenart,
    programm: &Path,
    argumente: &[String],
    host: &BTreeMap<String, String>,
) -> Result<(Vec<OsString>, BTreeMap<String, String>), SondeFehler> {
    huelle_bauen_mit(art, programm, argumente, host, None)
}

fn huelle_bauen_mit(
    art: Sondenart,
    programm: &Path,
    argumente: &[String],
    host: &BTreeMap<String, String>,
    agy_socket: Option<&Path>,
) -> Result<(Vec<OsString>, BTreeMap<String, String>), SondeFehler> {
    let home = home_aus(host);
    let verboten: Vec<PathBuf> = crate::konfig::daten_verzeichnis_lesend()
        .and_then(crate::konfig::geschuetzte_pfade_mit)
        .map_err(|_| SondeFehler::Start)?
        .into_iter()
        .map(|(_, pfad)| pfad)
        .collect();
    let (mut sandbox, authenticated_home) =
        sandbox_fuer_profil(art.profil(), programm, &home, host, verboten, agy_socket)?;
    sandbox.arbeitsverzeichnis = ARBEIT.into();
    sandbox.arbeitsverzeichnis_leer = true;
    sandbox.etc_schmal = true;
    sandbox.nur_lesen.dedup();
    if matches!(art, Sondenart::NvidiaQuery { .. } | Sondenart::LlamaHelp) {
        // Dieselben lesenden Bibliothekspfade wie die Huelle der Server (`/opt/cuda`, `/sys`):
        // ein llama-server mit CUDA-Abhaengigkeiten kann sonst seine Hilfe nicht ausgeben.
        sandbox
            .nur_lesen
            .extend(crate::llama::huelle::gpu_lesepfade());
    }
    if matches!(
        art.profil(),
        Profil::Authenticated | Profil::AgyAuthenticated
    ) {
        // Namensaufloesung: ohne `resolv.conf` und `hosts` scheitert jede Anfrage von codex/agy.
        // Die schmale `/etc`-Sicht hat beides nicht; nur lesend.
        for datei in ["/etc/resolv.conf", "/etc/hosts"] {
            let datei = PathBuf::from(datei);
            if datei.exists() {
                sandbox.nur_lesen.push(datei);
            }
        }
    }
    sandbox.nur_lesen.extend(zusatz_lesen());
    let argumente: Vec<OsString> = argumente.iter().map(OsString::from).collect();
    let mut a = sandbox
        .bwrap_argumente_mit(
            Haertung {
                neue_sitzung: true,
                ..Haertung::default()
            },
            programm,
            &argumente,
        )
        .map_err(|_| SondeFehler::Start)?;
    // Die Marke bleibt am Hüllenprozess (fuer die zweite Sicherung), erreicht aber das Programm
    // in der Hülle nicht: es sieht keine `KALNOR_*`-Variable.
    a.splice(0..0, ["--unsetenv".into(), OsString::from(MARKE_NAME)]);
    if matches!(art, Sondenart::NvidiaQuery { .. }) {
        nvidia_geraete_einfuegen(&mut a)?;
    }
    let umgebung = umgebung_fuer_profil(art.profil(), &home, host, authenticated_home.as_deref());
    Ok((a, umgebung))
}

fn sandbox_fuer_profil(
    profil: Profil,
    programm: &Path,
    home: &Path,
    host: &BTreeMap<String, String>,
    verboten: Vec<PathBuf>,
    agy_socket: Option<&Path>,
) -> Result<(LeseSandbox, Option<PathBuf>), SondeFehler> {
    match profil {
        Profil::Isolated => Ok((
            LeseSandbox {
                home: home.to_path_buf(),
                arbeitsverzeichnis: ARBEIT.into(),
                arbeitsverzeichnis_schreibbar: false,
                nur_lesen: datei_des_programms(programm),
                lesen_schreiben: Vec::new(),
                verboten,
                netz: false,
                arbeitsverzeichnis_leer: false,
                overlay_oben: None,
                overlay_arbeit: None,
                etc_schmal: true,
                toolchain: Vec::new(),
                abbildungen: Vec::new(),
                abbildungen_ro: Vec::new(),
                arbeitsverzeichnis_quelle: None,
                arbeitsverzeichnis_ro: Vec::new(),
                ausblenden: Vec::new(),
            },
            None,
        )),
        Profil::Authenticated => {
            let codex_home =
                crate::codex::codex_home(home, host.get("CODEX_HOME").map(std::ffi::OsStr::new));
            // Dieselbe Pruefung wie im Lauf: Programmkette, `auth.json` kein Symlink, Kette
            // des kanonischen Pfads. Gebunden wird der kanonische Ordner.
            let codex_home = huelle_pfade_pruefen(programm, &codex_home).map_err(|f| match f {
                PfadFehler::Fehlt => SondeFehler::Start,
                PfadFehler::Unsicher => SondeFehler::ProbeRefused,
            })?;
            let sandbox = crate::codex::lese_sandbox(
                home,
                Path::new(ARBEIT),
                false,
                programm,
                &codex_home,
                verboten,
            );
            Ok((sandbox, Some(codex_home)))
        }
        Profil::AgyAuthenticated => Ok((
            LeseSandbox {
                home: home.to_path_buf(),
                arbeitsverzeichnis: ARBEIT.into(),
                arbeitsverzeichnis_schreibbar: false,
                nur_lesen: datei_des_programms(programm),
                lesen_schreiben: Vec::new(),
                verboten,
                netz: true,
                arbeitsverzeichnis_leer: false,
                overlay_oben: None,
                overlay_arbeit: None,
                etc_schmal: true,
                toolchain: Vec::new(),
                abbildungen: Vec::new(),
                abbildungen_ro: agy_socket
                    .map(|s| (s.to_path_buf(), PathBuf::from(crate::agy::AGY_BUS_ZIEL)))
                    .into_iter()
                    .collect(),
                arbeitsverzeichnis_quelle: None,
                arbeitsverzeichnis_ro: Vec::new(),
                ausblenden: Vec::new(),
            },
            None,
        )),
        Profil::ClaudeAuthenticated => {
            let mut nur_lesen = datei_des_programms(programm);
            let datei = home.join(".claude").join(".credentials.json");
            if std::fs::symlink_metadata(&datei).is_ok() {
                if !kette_sicher(&datei) {
                    return Err(SondeFehler::ProbeRefused);
                }
                if datei.is_file() {
                    nur_lesen.push(datei);
                }
            }
            Ok((
                LeseSandbox {
                    home: home.to_path_buf(),
                    arbeitsverzeichnis: ARBEIT.into(),
                    arbeitsverzeichnis_schreibbar: false,
                    nur_lesen,
                    lesen_schreiben: Vec::new(),
                    verboten,
                    netz: false,
                    arbeitsverzeichnis_leer: false,
                    overlay_oben: None,
                    overlay_arbeit: None,
                    etc_schmal: true,
                    toolchain: Vec::new(),
                    abbildungen: Vec::new(),
                    abbildungen_ro: Vec::new(),
                    arbeitsverzeichnis_quelle: None,
                    arbeitsverzeichnis_ro: Vec::new(),
                    ausblenden: Vec::new(),
                },
                None,
            ))
        }
    }
}

fn nvidia_geraete_einfuegen(a: &mut Vec<OsString>) -> Result<(), SondeFehler> {
    // Geraetedateien direkt hinter `--dev /dev` (danach ist /dev nur noch lesbar). NVML
    // braucht dazu `/sys` lesend (wie die Huelle der verwalteten Server: Hardware-Angaben,
    // keine Nutzerdaten); ohne `/sys` scheitert `nvidia-smi` mit "Failed to initialize NVML".
    let stelle = a
        .windows(2)
        .position(|w| w[0] == "--dev" && w[1] == "/dev")
        .map(|i| i + 2)
        .ok_or(SondeFehler::Start)?;
    let geraete: Vec<OsString> = crate::llama::huelle::gpu_geraete()
        .into_iter()
        .filter(|g| {
            g.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("nvidia"))
        })
        .flat_map(|g| ["--dev-bind".into(), g.clone().into(), g.into()])
        .collect();
    a.splice(stelle..stelle, geraete);
    Ok(())
}

fn umgebung_fuer_profil(
    profil: Profil,
    home: &Path,
    host: &BTreeMap<String, String>,
    codex_home: Option<&Path>,
) -> BTreeMap<String, String> {
    // Umgebung der Huelle: Erlaubtliste, `PATH` fest (innerhalb der Huelle gibt es nur /usr).
    let mut umgebung: BTreeMap<String, String> = match profil {
        Profil::Isolated | Profil::ClaudeAuthenticated => {
            BTreeMap::from([("HOME".to_owned(), home.display().to_string())])
        }
        Profil::Authenticated => host.clone(),
        Profil::AgyAuthenticated => BTreeMap::from([
            ("HOME".to_owned(), home.display().to_string()),
            (
                "DBUS_SESSION_BUS_ADDRESS".to_owned(),
                crate::agy::AGY_DBUS_ADRESSE.to_owned(),
            ),
        ]),
    };
    if let Some(codex_home) = codex_home {
        // codex findet `auth.json` am gebundenen (kanonischen) Ort.
        umgebung.insert("CODEX_HOME".to_owned(), codex_home.display().to_string());
    }
    umgebung.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
    umgebung.insert("LANG".to_owned(), "C".to_owned());
    umgebung.insert("TMPDIR".to_owned(), "/tmp".to_owned());
    umgebung
}

/// Eine gestartete Sonde. Beim Verwerfen endet die Huelle samt allen Nachkommen.
pub struct Sonde {
    gruppe: Gruppe,
    ende: Instant,
    grenze: usize,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    _agy_proxy: Option<crate::geheimnis_proxy::GeheimnisProxy>,
}

impl Sonde {
    /// Startet die Sonde mit der Umgebung des Prozesses (fuer `Authenticated` gilt die
    /// Erlaubtliste des Codex-Laufs).
    ///
    /// # Errors
    /// Gibt [`SondeFehler`] zurueck, wenn die Sondenart ungueltig ist, die Pfadkette unsicher
    /// ist, `bwrap` fehlt oder der Prozess nicht gestartet werden kann.
    pub fn starten(
        art: Sondenart,
        programm: &Path,
        frist_max: Option<Duration>,
    ) -> Result<Self, SondeFehler> {
        let host = match art.profil() {
            Profil::Isolated | Profil::AgyAuthenticated | Profil::ClaudeAuthenticated => {
                std::env::var("HOME")
                    .map(|h| BTreeMap::from([("HOME".to_owned(), h)]))
                    .unwrap_or_default()
            }
            Profil::Authenticated => umgebung_codex(),
        };
        Self::starten_mit(art, programm, frist_max, &host)
    }

    /// Wie [`Sonde::starten`] mit ausdruecklicher Host-Umgebung (`HOME`, `CODEX_HOME`).
    ///
    /// # Errors
    /// Gibt [`SondeFehler`] zurueck, wenn die Sondenart ungueltig ist, die Pfadkette unsicher
    /// ist, `bwrap` fehlt oder der Prozess nicht gestartet werden kann.
    pub fn starten_mit(
        art: Sondenart,
        programm: &Path,
        frist_max: Option<Duration>,
        host: &BTreeMap<String, String>,
    ) -> Result<Self, SondeFehler> {
        Self::mit_argumenten(art, programm, &art.argumente()?, frist_max, host)
    }

    /// Wie [`Sonde::starten_mit`] mit ausdruecklichen Argumenten; fuer Nutzer ausserhalb dieses
    /// Moduls gibt es nur die typisierten Arten.
    fn mit_argumenten(
        art: Sondenart,
        programm: &Path,
        argumente: &[String],
        frist_max: Option<Duration>,
        host: &BTreeMap<String, String>,
    ) -> Result<Self, SondeFehler> {
        let programm = programm_pruefen(programm)?;
        if !Path::new(BWRAP).is_file() {
            return Err(SondeFehler::Start);
        }
        let agy_proxy = if art.profil() == Profil::AgyAuthenticated {
            #[cfg(target_os = "linux")]
            {
                let proxy = if cfg!(test) {
                    crate::geheimnis_proxy::GeheimnisProxy::starten_mit_store(Vec::new())
                } else {
                    crate::geheimnis_proxy::GeheimnisProxy::starten_fuer_agy()
                };
                Some(proxy.map_err(|_| SondeFehler::Start)?)
            }
            #[cfg(not(target_os = "linux"))]
            {
                return Err(SondeFehler::Start);
            }
        } else {
            None
        };
        let (argumente, umgebung) = huelle_bauen_mit(
            art,
            &programm,
            argumente,
            host,
            agy_proxy.as_ref().map(|p| p.socket_pfad()),
        )?;
        let frist = frist_max.map_or(art.frist(), |m| m.min(art.frist()));
        let mut befehl = crate::hilfsprozess::befehl(Path::new(BWRAP), &[], &umgebung);
        befehl.args(&argumente).stdout(Stdio::piped());
        befehl.stderr(if art.stderr_lesen() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        if art == Sondenart::CodexAppServer {
            befehl.stdin(Stdio::piped());
        }
        Self::roh_starten(befehl, frist, art.grenze(), agy_proxy)
    }

    /// Startet einen fertigen Befehl unter derselben Frist- und Grenzenlogik (Unit-Tests ohne
    /// Huelle).
    fn roh_starten(
        mut befehl: std::process::Command,
        frist: Duration,
        grenze: usize,
        agy_proxy: Option<crate::geheimnis_proxy::GeheimnisProxy>,
    ) -> Result<Self, SondeFehler> {
        let ende = Instant::now() + frist;
        let mut gruppe = Gruppe::starten(&mut befehl).map_err(|_| SondeFehler::Start)?;
        let stdin = gruppe.kind().stdin.take();
        let stdout = gruppe.kind().stdout.take();
        let stderr = gruppe.kind().stderr.take();
        for kanal in stdout
            .iter()
            .map(AsFd::as_fd)
            .chain(stderr.iter().map(AsFd::as_fd))
        {
            nicht_blockierend(&kanal).map_err(|_| SondeFehler::Start)?;
        }
        Ok(Self {
            gruppe,
            ende,
            grenze,
            stdin,
            stdout,
            stderr,
            _agy_proxy: agy_proxy,
        })
    }

    /// Ende der einen Frist.
    #[must_use]
    pub fn ende(&self) -> Instant {
        self.ende
    }

    /// Ausgabegrenze je Strom.
    #[must_use]
    pub fn grenze(&self) -> usize {
        self.grenze
    }

    /// Nimmt stdin (nur `CodexAppServer`).
    pub fn stdin_nehmen(&mut self) -> Option<ChildStdin> {
        self.stdin.take()
    }

    /// Nimmt den nicht blockierenden stdout.
    pub fn stdout_nehmen(&mut self) -> Option<ChildStdout> {
        self.stdout.take()
    }

    /// Beendet die Huelle und alle Nachkommen.
    pub fn beenden(&mut self) {
        self.gruppe.beenden();
    }

    /// Liest beide Strome bis zum Ende, zur Frist oder zur Grenze.
    fn einsammeln(mut self, abbruch: Option<&AtomicBool>) -> Result<SondenAusgabe, SondeFehler> {
        let mut aus = self.stdout.take();
        let mut fehler = self.stderr.take();
        let (mut bytes_aus, mut bytes_fehler) = (Vec::new(), Vec::new());
        let mut nachlauf: Option<Instant> = None;
        let ausgang = loop {
            let mut neu = false;
            if let Some(kanal) = &mut aus {
                match lies_stueck(kanal, &mut bytes_aus) {
                    Gelesen::Ende => aus = None,
                    Gelesen::Daten => neu = true,
                    Gelesen::Nichts => {}
                }
            }
            if let Some(kanal) = &mut fehler {
                match lies_stueck(kanal, &mut bytes_fehler) {
                    Gelesen::Ende => fehler = None,
                    Gelesen::Daten => neu = true,
                    Gelesen::Nichts => {}
                }
            }
            if bytes_aus.len() > self.grenze || bytes_fehler.len() > self.grenze {
                break Err(SondeFehler::ToolOutputInvalid);
            }
            if aus.is_none() && fehler.is_none() {
                break Ok(());
            }
            let jetzt = Instant::now();
            if jetzt >= self.ende {
                break Err(SondeFehler::Frist);
            }
            if abbruch.is_some_and(|a| a.load(Ordering::Relaxed)) {
                break Err(SondeFehler::Abbruch);
            }
            if nachlauf.is_none() && self.gruppe.ist_beendet() {
                nachlauf = Some(jetzt + NACHLAUF);
            }
            if nachlauf.is_some_and(|n| jetzt >= n) {
                break Ok(());
            }
            if !neu {
                let kanaele: Vec<BorrowedFd<'_>> = aus
                    .iter()
                    .map(AsFd::as_fd)
                    .chain(fehler.iter().map(AsFd::as_fd))
                    .collect();
                warte_lesbar(&kanaele, nachlauf.map_or(self.ende, |n| n.min(self.ende)));
            }
        };
        // Leseenden schliessen, dann die Huelle beenden: kein Warten auf Leser.
        drop((aus, fehler));
        self.gruppe.beenden();
        ausgang?;
        let stdout = String::from_utf8(bytes_aus).map_err(|_| SondeFehler::ToolOutputInvalid)?;
        let stderr = String::from_utf8(bytes_fehler).map_err(|_| SondeFehler::ToolOutputInvalid)?;
        // Scheitert die Huelle selbst, schreibt bwrap seine Meldung auf stderr: kein Lauf.
        if stderr.starts_with("bwrap: ") {
            return Err(SondeFehler::Start);
        }
        Ok(SondenAusgabe { stdout, stderr })
    }
}

/// Fuehrt eine Sonde aus und liefert ihre Ausgabe. `frist_max` kuerzt die Frist der Art
/// (etwa auf den Rest einer Startfrist); `abbruch` beendet den Lauf wie ein Fristablauf.
///
/// Fuer `CodexAppServer` gibt es keinen Stapellauf: die Art ist interaktiv ([`Sonde`]).
///
/// # Errors
/// Gibt [`SondeFehler`] zurueck, wenn `art` interaktiv oder ungueltig ist, der Start
/// scheitert, Frist/Abbruch greifen oder die Ausgabe das Limit/UTF-8 verletzt.
pub fn ausfuehren(
    art: Sondenart,
    programm: &Path,
    frist_max: Option<Duration>,
    abbruch: Option<&AtomicBool>,
) -> Result<SondenAusgabe, SondeFehler> {
    if art == Sondenart::CodexAppServer {
        return Err(SondeFehler::UngueltigeArt);
    }
    Sonde::starten(art, programm, frist_max)?.einsammeln(abbruch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hilfsprozess::befehl;
    use crate::hilfsprozess::testhilfen::{pid_lesen, prozesse_mit, serie, warte_bis_tot};
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    const MIB: usize = 1024 * 1024;

    fn roh_umgebung() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
            ("LANG".to_owned(), "C".to_owned()),
        ])
    }

    /// Lauf ohne Huelle: prueft Frist, Gruppe und Grenze der Leseschleife allein.
    fn roh(
        programm: &Path,
        argumente: &[&str],
        frist: Duration,
        mit_stderr: bool,
        abbruch: Option<&AtomicBool>,
    ) -> Result<String, SondeFehler> {
        let mut b = befehl(programm, argumente, &roh_umgebung());
        b.stdout(Stdio::piped()).stderr(if mit_stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        Sonde::roh_starten(b, frist, MIB, None)?
            .einsammeln(abbruch)
            .map(|a| a.stdout + &a.stderr)
    }

    fn sh_grund(skript: &str, frist: Duration, mit_stderr: bool) -> Result<String, SondeFehler> {
        roh(
            Path::new("/bin/sh"),
            &["-c", skript],
            frist,
            mit_stderr,
            None,
        )
    }

    fn sh(skript: &str, frist: Duration, mit_stderr: bool) -> Option<String> {
        sh_grund(skript, frist, mit_stderr).ok()
    }

    #[test]
    fn umgebung_ist_minimal_und_das_verzeichnis_neutral() {
        let _serie = serie();
        let text = sh("env; pwd", Duration::from_secs(5), false).unwrap();
        // `sh` setzt selbst PWD, OLDPWD, SHLVL und `_`; die Marke kennzeichnet den Prozess.
        let erlaubt = [
            "PATH",
            "LANG",
            "PWD",
            "OLDPWD",
            "SHLVL",
            "_",
            "KALNOR_HILFSPROZESS",
        ];
        for zeile in text.lines().filter(|z| z.contains('=')) {
            let name = zeile.split('=').next().unwrap();
            assert!(
                erlaubt.contains(&name),
                "Variable {name} erreicht das Fremdprogramm"
            );
        }
        assert_eq!(text.lines().last(), Some("/"));
        assert!(text.contains("LANG=C"));
        // Dieselbe Erlaubtliste wie der Codex-Lauf: kein Fremdschluessel.
        let codex = umgebung_codex();
        assert!(
            codex
                .keys()
                .all(|n| kalnor_runner::codex_env_erlaubt().contains(n))
        );
        assert!(!codex.keys().any(|n| n.ends_with("_API_KEY")));
    }

    #[test]
    fn stdout_und_stderr_werden_wie_gewuenscht_gelesen() {
        let _serie = serie();
        let beide = sh("echo a; echo b >&2", Duration::from_secs(5), true).unwrap();
        assert!(beide.contains('a') && beide.contains('b'), "{beide:?}");
        let nur_aus = sh("echo a; echo b >&2", Duration::from_secs(5), false).unwrap();
        assert_eq!(nur_aus, "a\n");
        // Nicht startbar: Startfehler.
        assert_eq!(
            roh(
                Path::new("/nicht/da"),
                &[],
                Duration::from_secs(1),
                false,
                None
            ),
            Err(SondeFehler::Start)
        );
    }

    /// Haengender Anfuehrer mit Nachkomme: nach der Frist ist alles beendet.
    #[test]
    fn frist_beendet_den_anfuehrer_samt_nachkommen() {
        let _serie = serie();
        let t = tempfile::tempdir().unwrap();
        let pid_datei = t.path().join("nachkomme.pid");
        let start = Instant::now();
        let skript = format!("sleep 300 & echo $! > {}; sleep 300", pid_datei.display());
        assert_eq!(
            sh_grund(&skript, Duration::from_millis(500), false),
            Err(SondeFehler::Frist)
        );
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        let nachkomme = pid_lesen(&pid_datei);
        assert!(warte_bis_tot(nachkomme), "Nachkomme {nachkomme} lebt noch");
    }

    /// Der Anfuehrer endet, der Nachkomme haelt stdout offen: kein Haengen ueber die Frist,
    /// die Ausgabe bleibt erhalten, der Nachkomme wird beendet.
    #[test]
    fn ueberlebender_nachkomme_haelt_den_aufruf_nicht_auf() {
        let _serie = serie();
        let t = tempfile::tempdir().unwrap();
        let pid_datei = t.path().join("nachkomme.pid");
        let start = Instant::now();
        let skript = format!("sleep 300 & echo $! > {}; echo fertig", pid_datei.display());
        let text = sh(&skript, Duration::from_secs(20), false).unwrap();
        assert_eq!(text, "fertig\n");
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        let nachkomme = pid_lesen(&pid_datei);
        assert!(warte_bis_tot(nachkomme), "Nachkomme {nachkomme} lebt noch");
    }

    /// Prozesse, die TERM ignorieren, fallen nach der Gnadenfrist durch KILL.
    #[test]
    fn term_resistente_nachkommen_werden_gekillt() {
        let _serie = serie();
        let t = tempfile::tempdir().unwrap();
        let pid_datei = t.path().join("nachkomme.pid");
        let skript = format!(
            "trap '' TERM; (trap '' TERM; sleep 300) & echo $! > {}; while :; do sleep 1; done",
            pid_datei.display()
        );
        let start = Instant::now();
        assert!(sh(&skript, Duration::from_millis(300), false).is_none());
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        let nachkomme = pid_lesen(&pid_datei);
        assert!(warte_bis_tot(nachkomme), "Nachkomme {nachkomme} lebt noch");
    }

    /// Nachkommen, die mit `setsid` aus der Prozessgruppe austreten, fallen ueber die Marke:
    /// sowohl bei Fristablauf als auch nach dem normalen Ende des Anfuehrers.
    #[test]
    fn nachkommen_mit_eigener_sitzung_werden_ueber_die_marke_beendet() {
        let _serie = serie();
        if !Path::new("/usr/bin/setsid").exists() {
            eprintln!("setsid fehlt, Test uebersprungen");
            return;
        }
        let t = tempfile::tempdir().unwrap();
        // Anfuehrer haengt, der Nachkomme sitzt in eigener Sitzung und Gruppe.
        let pid_datei = t.path().join("sitzung.pid");
        let skript = format!(
            "setsid sh -c 'echo $$ > {}; exec sleep 300' </dev/null >/dev/null 2>&1 & sleep 300",
            pid_datei.display()
        );
        let start = Instant::now();
        assert!(sh(&skript, Duration::from_millis(800), false).is_none());
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        let nachkomme = pid_lesen(&pid_datei);
        assert!(
            warte_bis_tot(nachkomme),
            "Nachkomme {nachkomme} (eigene Sitzung) lebt noch"
        );
        // Anfuehrer endet regulaer, der Nachkomme (eigene Sitzung, ohne offene Kanaele) bleibt.
        let pid_datei = t.path().join("sitzung2.pid");
        let skript = format!(
            "setsid sh -c 'echo $$ > {}; exec sleep 300' </dev/null >/dev/null 2>&1 & \
             while [ ! -s {} ]; do sleep 0.05; done; echo fertig",
            pid_datei.display(),
            pid_datei.display()
        );
        let text = sh(&skript, Duration::from_secs(20), false).unwrap();
        assert_eq!(text, "fertig\n");
        let nachkomme = pid_lesen(&pid_datei);
        assert!(
            warte_bis_tot(nachkomme),
            "Nachkomme {nachkomme} (eigene Sitzung) lebt noch"
        );
    }

    /// Der gestartete Prozess tritt per `setpgid` in die Gruppe des Aufrufers: das Gruppen-KILL
    /// trifft ihn nicht, die Frist muss ihn trotzdem beenden (kein endloses `wait`).
    #[test]
    fn anfuehrer_ausserhalb_der_gruppe_wird_nach_der_frist_beendet() {
        let _serie = serie();
        if !Path::new("/usr/bin/perl").exists() {
            eprintln!("perl fehlt, Test uebersprungen");
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let pid_datei = t.path().join("anfuehrer.pid");
        let skript = format!(
            "exec perl -e 'setpgrp(0, getpgrp(getppid())) or die; \
             open(F, \">{}\"); print F $$; close(F); sleep 300'",
            pid_datei.display()
        );
        // Ein haengender Aufruf soll den Test nicht blockieren, sondern fehlschlagen.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(sh(&skript, Duration::from_millis(800), false));
        });
        let ergebnis = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("Frist beendet den Anfuehrer ausserhalb der Gruppe nicht");
        assert!(ergebnis.is_none());
        let anfuehrer = pid_lesen(&pid_datei);
        assert!(warte_bis_tot(anfuehrer), "Anfuehrer {anfuehrer} lebt noch");
    }

    /// Ein gesetzter Abbruch beendet einen haengenden Aufruf samt Nachkommen lange vor der
    /// Frist; ohne gesetztes Flag laeuft der Aufruf wie sonst.
    #[test]
    fn abbruch_beendet_den_aufruf_samt_nachkommen_vor_der_frist() {
        let _serie = serie();
        let t = tempfile::tempdir().unwrap();
        let pid_datei = t.path().join("nachkomme.pid");
        let skript = format!("sleep 300 & echo $! > {}; sleep 300", pid_datei.display());
        let flag = std::sync::Arc::new(AtomicBool::new(false));
        let setzer = {
            let flag = std::sync::Arc::clone(&flag);
            let pid_datei = pid_datei.clone();
            std::thread::spawn(move || {
                // Erst abbrechen, wenn der Nachkomme laeuft.
                pid_lesen(&pid_datei);
                flag.store(true, Ordering::Relaxed);
            })
        };
        let start = Instant::now();
        let ergebnis = roh(
            Path::new("/bin/sh"),
            &["-c", &skript],
            Duration::from_secs(120),
            false,
            Some(&flag),
        );
        setzer.join().unwrap();
        assert_eq!(ergebnis, Err(SondeFehler::Abbruch));
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        let nachkomme = pid_lesen(&pid_datei);
        assert!(warte_bis_tot(nachkomme), "Nachkomme {nachkomme} lebt noch");
        // Nicht gesetztes Flag: normaler Ablauf.
        let ruhig = AtomicBool::new(false);
        let text = roh(
            Path::new("/bin/sh"),
            &["-c", "echo ok"],
            Duration::from_secs(5),
            false,
            Some(&ruhig),
        );
        assert_eq!(text, Ok("ok\n".to_owned()));
    }

    /// Ein fremder Prozess ohne Marke wird nie getroffen.
    #[test]
    fn prozesse_ohne_marke_bleiben_unberuehrt() {
        let _serie = serie();
        let mut fremd = Command::new("sleep")
            .arg("300")
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        assert!(sh("sleep 0.1", Duration::from_secs(5), false).is_some());
        assert!(fremd.try_wait().unwrap().is_none(), "Fremdprozess beendet");
        let _ = fremd.kill();
        let _ = fremd.wait();
    }

    /// Ein relatives Programm mit Verzeichnisanteil zeigt nicht ins Leere des neutralen
    /// Arbeitsverzeichnisses `/`.
    #[test]
    fn relatives_programm_wird_gegen_das_arbeitsverzeichnis_des_aufrufers_aufgeloest() {
        use std::os::unix::fs::PermissionsExt;
        let _serie = serie();
        let t = tempfile::tempdir().unwrap();
        let skript = t.path().join("hallo.sh");
        std::fs::write(&skript, "#!/bin/sh\necho hallo\n").unwrap();
        std::fs::set_permissions(&skript, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Relativ zum Arbeitsverzeichnis des Tests: so viele `..` wie Ebenen, dann der Pfad.
        let tiefe = std::env::current_dir().unwrap().components().count() - 1;
        let relativ = PathBuf::from("../".repeat(tiefe)).join(skript.strip_prefix("/").unwrap());
        assert!(relativ.is_relative() && relativ.components().count() > 1);
        let text = roh(&relativ, &[], Duration::from_secs(5), false, None);
        assert_eq!(text, Ok("hallo\n".to_owned()));
    }

    /// Lange Hilfeausgaben unter der Grenze gehen durch, endlose werden abgewiesen.
    #[test]
    fn ausgabegrenze_weist_ab_statt_zu_kuerzen() {
        let _serie = serie();
        let lang = sh(
            "head -c 600000 /dev/zero | tr '\\0' x",
            Duration::from_secs(10),
            false,
        )
        .unwrap();
        assert_eq!(lang.len(), 600_000);
        let start = Instant::now();
        // Mehr als 1 MiB: abgewiesen (nicht gekuerzt), und zwar lange vor der Frist.
        let endlos = sh_grund(
            "while :; do printf xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx; done",
            Duration::from_secs(20),
            false,
        );
        assert_eq!(endlos, Err(SondeFehler::ToolOutputInvalid));
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            start.elapsed()
        );
        let gerade_ueber = sh_grund(
            "head -c 1100000 /dev/zero | tr '\\0' x",
            Duration::from_secs(10),
            false,
        );
        assert_eq!(gerade_ueber, Err(SondeFehler::ToolOutputInvalid));
    }

    /// Der Grund steht beim Ende der Leseschleife fest: ueberschreitet die Ausgabe die Grenze
    /// und braucht das Beenden der TERM-resistenten Gruppe danach (Gnadenfrist) die Frist
    /// auf, bleibt es bei der Ausgabegrenze und wird nicht zum Fristablauf.
    #[test]
    fn ausgabegrenze_bleibt_auch_bei_verzoegertem_aufraeumen_ausgabegrenze() {
        let _serie = serie();
        let start = Instant::now();
        let ergebnis = sh_grund(
            "trap '' TERM; sleep 0.3; head -c 1100000 /dev/zero | tr '\\0' x; \
             while :; do sleep 1; done",
            Duration::from_millis(550),
            false,
        );
        let dauer = start.elapsed();
        assert_eq!(
            ergebnis,
            Err(SondeFehler::ToolOutputInvalid),
            "nach {dauer:?}"
        );
        // Die Frist ist beim Zurueckkehren tatsaechlich verstrichen (sonst zeigt der Test den
        // Fehler nicht).
        assert!(dauer >= Duration::from_millis(550), "{dauer:?}");
    }

    // ---- Huelle (bwrap) -------------------------------------------------------------------

    fn huelle_laeuft() -> bool {
        static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *OK.get_or_init(|| {
            Path::new(BWRAP).is_file()
                && ausfuehren(
                    Sondenart::LlamaHelp,
                    Path::new("/usr/bin/true"),
                    Some(Duration::from_secs(10)),
                    None,
                )
                .is_ok()
        })
    }

    /// Schreibt ein ausfuehrbares Skript (`#!/bin/sh`, wenn der Text nicht mit `#!` beginnt).
    fn skript(ordner: &Path, name: &str, text: &str) -> PathBuf {
        let pfad = ordner.join(name);
        let inhalt = if text.starts_with("#!") {
            text.to_owned()
        } else {
            format!("#!/bin/sh\n{text}\n")
        };
        std::fs::write(&pfad, inhalt).unwrap();
        std::fs::set_permissions(&pfad, std::fs::Permissions::from_mode(0o755)).unwrap();
        pfad
    }

    fn mit_art(
        art: Sondenart,
        programm: &Path,
        frist: Duration,
        host: &BTreeMap<String, String>,
    ) -> Result<SondenAusgabe, SondeFehler> {
        Sonde::mit_argumenten(art, programm, &[], Some(frist), host)?.einsammeln(None)
    }

    fn heim_umgebung(heim: &Path) -> BTreeMap<String, String> {
        BTreeMap::from([("HOME".to_owned(), heim.display().to_string())])
    }

    #[test]
    fn isolated_sieht_weder_umgebung_noch_home_noch_kalnor_ordner() {
        if !huelle_laeuft() {
            eprintln!("bwrap nicht nutzbar, Test uebersprungen");
            return;
        }
        let _serie = serie();
        let heim = tempfile::tempdir().unwrap();
        std::fs::write(heim.path().join("marker"), "GEHEIM").unwrap();
        std::fs::create_dir_all(heim.path().join(".config/kalnor")).unwrap();
        std::fs::write(heim.path().join(".config/kalnor/x.env"), "KEY=GEHEIM").unwrap();
        let bin = tempfile::tempdir().unwrap();
        let prog = skript(
            bin.path(),
            "sonde",
            "env\necho \"PWD:$(pwd)\"\necho \"HOMEINHALT:$(ls -A \"$HOME\" | wc -l)\"\n\
             cat \"$HOME/marker\" 2>&1 || echo KEIN_MARKER\n\
             cat \"$HOME/.config/kalnor/x.env\" 2>&1 || echo KEIN_KONFIG\n\
             echo x > \"$HOME/neu\" && echo HOME_SCHREIBBAR\n\
             touch /usr/neu 2>&1 || echo USR_LESEND\ntouch ./neu 2>&1 || echo ARBEIT_LESEND\n\
             ls /proc | grep -c '^[0-9]' ",
        );
        let a = mit_art(
            Sondenart::LlamaHelp,
            &prog,
            Duration::from_secs(10),
            &heim_umgebung(heim.path()),
        )
        .unwrap();
        let text = a.stdout + &a.stderr;
        let erlaubt = [
            "PATH", "LANG", "HOME", "TMPDIR", "PWD", "OLDPWD", "SHLVL", "_",
        ];
        for zeile in text.lines().filter(|z| z.contains('=')) {
            let name = zeile.split('=').next().unwrap();
            assert!(
                erlaubt.contains(&name),
                "Variable {name} erreicht die Sonde"
            );
        }
        assert!(!text.contains("API_KEY"), "{text}");
        assert!(text.contains("PWD:/tmp/kalnor-sonde"), "{text}");
        assert!(text.contains("HOMEINHALT:0"), "{text}");
        assert!(
            text.contains("KEIN_MARKER") && !text.contains("GEHEIM"),
            "{text}"
        );
        assert!(text.contains("KEIN_KONFIG"), "{text}");
        assert!(
            text.contains("USR_LESEND") && text.contains("ARBEIT_LESEND"),
            "{text}"
        );
        // Schreiben ins tmpfs-Home bleibt in der Huelle: auf dem Host entsteht nichts.
        assert!(!heim.path().join("neu").exists());
        // Eigener PID-Namespace: nur wenige Prozesse sichtbar.
        let anzahl: usize = text.lines().last().unwrap().trim().parse().unwrap();
        assert!(anzahl < 10, "{text}");
    }

    #[test]
    fn authenticated_sieht_nur_die_auth_json() {
        if !huelle_laeuft() {
            eprintln!("bwrap nicht nutzbar, Test uebersprungen");
            return;
        }
        let _serie = serie();
        let heim = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(heim.path().join(".codex")).unwrap();
        std::fs::write(heim.path().join(".codex/auth.json"), "TOKEN").unwrap();
        std::fs::write(heim.path().join(".codex/config.toml"), "GEHEIM").unwrap();
        std::fs::write(heim.path().join("marker"), "GEHEIM").unwrap();
        let bin = tempfile::tempdir().unwrap();
        let prog = skript(
            bin.path(),
            "codex",
            "cat \"$HOME/.codex/auth.json\"; echo\n\
             cat \"$HOME/.codex/config.toml\" 2>&1 || echo KEIN_CONFIG\n\
             cat \"$HOME/marker\" 2>&1 || echo KEIN_MARKER",
        );
        let a = Sonde::mit_argumenten(
            Sondenart::CodexAppServer,
            &prog,
            &[],
            Some(Duration::from_secs(10)),
            &heim_umgebung(heim.path()),
        )
        .unwrap()
        .einsammeln(None)
        .unwrap();
        assert!(a.stdout.contains("TOKEN"), "{}", a.stdout);
        assert!(a.stdout.contains("KEIN_CONFIG"), "{}", a.stdout);
        assert!(a.stdout.contains("KEIN_MARKER"), "{}", a.stdout);
        assert!(!a.stdout.contains("GEHEIM"), "{}", a.stdout);
    }

    #[test]
    fn netz_nur_im_profil_authenticated() {
        if !huelle_laeuft() || !Path::new("/bin/bash").exists() {
            eprintln!("bwrap oder bash fehlt, Test uebersprungen");
            return;
        }
        let _serie = serie();
        let lauscher = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        lauscher.set_nonblocking(true).unwrap();
        let port = lauscher.local_addr().unwrap().port();
        let heim = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let prog = skript(
            bin.path(),
            "netz",
            &format!(
                "#!/bin/bash\nif exec 3<>/dev/tcp/127.0.0.1/{port}; then echo VERBUNDEN; else echo KEIN_NETZ; fi\n"
            ),
        );
        let host = heim_umgebung(heim.path());
        let a = mit_art(Sondenart::LlamaHelp, &prog, Duration::from_secs(10), &host).unwrap();
        assert!(a.stdout.contains("KEIN_NETZ"), "{}", a.stdout);
        assert!(
            lauscher.accept().is_err(),
            "isolated erreicht den Loopback-Listener"
        );
        let a = mit_art(
            Sondenart::CodexAppServer,
            &prog,
            Duration::from_secs(10),
            &host,
        )
        .unwrap();
        assert!(a.stdout.contains("VERBUNDEN"), "{}", a.stdout);
        assert!(
            lauscher.accept().is_ok(),
            "authenticated erreicht den Listener nicht"
        );
    }

    /// Nach der Frist leben weder Kind noch Enkel, auch nicht ein Enkel in eigener Sitzung.
    #[test]
    fn frist_beendet_in_der_huelle_alle_nachkommen_auch_mit_setsid() {
        if !huelle_laeuft() || !Path::new("/usr/bin/setsid").exists() {
            eprintln!("bwrap oder setsid fehlt, Test uebersprungen");
            return;
        }
        let _serie = serie();
        let bin = tempfile::tempdir().unwrap();
        let prog = skript(
            bin.path(),
            "haengt",
            "setsid sleep 4242.11 </dev/null >/dev/null 2>&1 &\nsleep 4242.12 &\nsleep 4242.13",
        );
        let heim = tempfile::tempdir().unwrap();
        let start = Instant::now();
        let fehler = mit_art(
            Sondenart::LlamaHelp,
            &prog,
            Duration::from_millis(800),
            &heim_umgebung(heim.path()),
        )
        .unwrap_err();
        assert_eq!(fehler, SondeFehler::Frist);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        let ende = Instant::now() + Duration::from_secs(5);
        while prozesse_mit("sleep 4242.1") > 0 && Instant::now() < ende {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            prozesse_mit("sleep 4242.1"),
            0,
            "Nachkommen der Sonde leben noch"
        );
    }

    /// Das Kind endet sofort, ein Enkel haelt stdout offen: Rueckkehr vor der Frist, Enkel tot.
    #[test]
    fn enkel_mit_offenem_stdout_haelt_die_sonde_nicht_auf() {
        if !huelle_laeuft() {
            eprintln!("bwrap nicht nutzbar, Test uebersprungen");
            return;
        }
        let _serie = serie();
        let bin = tempfile::tempdir().unwrap();
        let prog = skript(bin.path(), "enkel", "sleep 4243.22 &\necho fertig");
        let heim = tempfile::tempdir().unwrap();
        let start = Instant::now();
        let a = mit_art(
            Sondenart::LlamaHelp,
            &prog,
            Duration::from_secs(3),
            &heim_umgebung(heim.path()),
        )
        .unwrap();
        assert_eq!(a.stdout, "fertig\n");
        assert!(
            start.elapsed() < Duration::from_millis(3100),
            "{:?}",
            start.elapsed()
        );
        let ende = Instant::now() + Duration::from_secs(5);
        while prozesse_mit("sleep 4243.22") > 0 && Instant::now() < ende {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(prozesse_mit("sleep 4243.22"), 0);
    }

    #[test]
    fn ausgabegrenze_gilt_je_strom_und_weist_ab() {
        if !huelle_laeuft() {
            eprintln!("bwrap nicht nutzbar, Test uebersprungen");
            return;
        }
        let _serie = serie();
        let bin = tempfile::tempdir().unwrap();
        let heim = tempfile::tempdir().unwrap();
        let host = heim_umgebung(heim.path());
        let grenze = Sondenart::LlamaHelp.grenze();
        let lauf = |text: &str| {
            let prog = skript(bin.path(), "flut", text);
            mit_art(Sondenart::LlamaHelp, &prog, Duration::from_secs(10), &host)
        };
        let n = |zahl: usize| format!("head -c {zahl} /dev/zero | tr '\\0' x");
        // Genau an der Grenze: unveraendert und vollstaendig.
        assert_eq!(lauf(&n(grenze)).unwrap().stdout.len(), grenze);
        // Ein Byte darueber: abgewiesen, nie gekuerzt.
        assert_eq!(
            lauf(&n(grenze + 1)).unwrap_err(),
            SondeFehler::ToolOutputInvalid
        );
        assert_eq!(
            lauf(&format!("{} >&2", n(grenze + 1))).unwrap_err(),
            SondeFehler::ToolOutputInvalid
        );
        // Getrennte Grenzen: je knapp darunter ist zusammen ueber der Grenze, aber gueltig.
        let a = lauf(&format!("{}; {} >&2", n(grenze - 10), n(grenze - 10))).unwrap();
        assert_eq!((a.stdout.len(), a.stderr.len()), (grenze - 10, grenze - 10));
        // Kein UTF-8.
        assert_eq!(
            lauf("printf '\\377\\376'").unwrap_err(),
            SondeFehler::ToolOutputInvalid
        );
    }

    #[test]
    fn schreibbares_programm_oder_schreibbarer_ordner_startet_nicht() {
        let _serie = serie();
        let heim = tempfile::tempdir().unwrap();
        let host = heim_umgebung(heim.path());
        let offen = tempfile::tempdir().unwrap();
        std::fs::set_permissions(offen.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        let prog = skript(offen.path(), "p", "echo hallo");
        assert_eq!(
            mit_art(Sondenart::LlamaHelp, &prog, Duration::from_secs(5), &host).unwrap_err(),
            SondeFehler::ProbeRefused
        );
        let zu = tempfile::tempdir().unwrap();
        let prog = skript(zu.path(), "p", "echo hallo");
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o757)).unwrap();
        assert_eq!(
            mit_art(Sondenart::LlamaHelp, &prog, Duration::from_secs(5), &host).unwrap_err(),
            SondeFehler::ProbeRefused
        );
        // Nicht vorhanden: Startfehler, nicht probe_refused.
        assert_eq!(
            mit_art(
                Sondenart::LlamaHelp,
                Path::new("/nicht/da/llama"),
                Duration::from_secs(5),
                &host
            )
            .unwrap_err(),
            SondeFehler::Start
        );
    }

    #[test]
    fn nvidia_argumente_sind_typisiert_und_der_index_begrenzt() {
        assert_eq!(
            Sondenart::NvidiaQuery { gpu: Some(3) }.argumente().unwrap(),
            [
                "-i",
                "3",
                "--query-gpu=index,name,memory.total,memory.used,memory.free,driver_version",
                "--format=csv,noheader,nounits"
            ]
        );
        assert_eq!(
            Sondenart::NvidiaQuery { gpu: None }
                .argumente()
                .unwrap()
                .len(),
            2
        );
        assert!(Sondenart::NvidiaQuery { gpu: Some(15) }.argumente().is_ok());
        assert_eq!(
            Sondenart::NvidiaQuery { gpu: Some(16) }
                .argumente()
                .unwrap_err(),
            SondeFehler::UngueltigeArt
        );
        assert_eq!(
            ausfuehren(
                Sondenart::NvidiaQuery { gpu: Some(200) },
                Path::new("/usr/bin/true"),
                None,
                None
            )
            .unwrap_err(),
            SondeFehler::UngueltigeArt
        );
        assert_eq!(
            Sondenart::CliVersion(Cli::Claude).argumente().unwrap(),
            ["--version"]
        );
        assert_eq!(Sondenart::LlamaHelp.argumente().unwrap(), ["--help"]);
        assert_eq!(
            Sondenart::CodexAppServer.argumente().unwrap(),
            ["app-server"]
        );
        assert_eq!(Sondenart::CodexAppServer.profil(), Profil::Authenticated);
        assert_eq!(Sondenart::LlamaHelp.profil(), Profil::Isolated);
        // Kein Stapellauf fuer die interaktive Art.
        assert_eq!(
            ausfuehren(
                Sondenart::CodexAppServer,
                Path::new("/usr/bin/true"),
                None,
                None
            )
            .unwrap_err(),
            SondeFehler::UngueltigeArt
        );
    }

    #[test]
    fn programm_bekommt_genau_die_argumente_der_art() {
        if !huelle_laeuft() {
            eprintln!("bwrap nicht nutzbar, Test uebersprungen");
            return;
        }
        let _serie = serie();
        let bin = tempfile::tempdir().unwrap();
        let prog = skript(bin.path(), "smi", "echo \"$#:$*\"");
        let a = ausfuehren(
            Sondenart::NvidiaQuery { gpu: Some(1) },
            &prog,
            Some(Duration::from_secs(10)),
            None,
        )
        .unwrap();
        assert_eq!(
            a.stdout,
            "4:-i 1 --query-gpu=index,name,memory.total,memory.used,memory.free,driver_version --format=csv,noheader,nounits\n"
        );
    }

    /// Strukturtest: Fremdprogramme fuer Abfragen startet nur der Sondenlaeufer. Die
    /// frueheren Aufrufer (nvidia-smi, `llama-server --help`, `codex app-server`) starten selbst
    /// nichts mehr, und `ausgabe_mit_frist` gibt es nicht mehr.
    #[test]
    fn nur_der_sondenlaeufer_startet_fremdprogramme_fuer_abfragen() {
        let ohne_tests = |text: &str| {
            text.split("#[cfg(test)]")
                .next()
                .unwrap_or_default()
                .to_owned()
        };
        for (name, text) in [
            ("lokal.rs", include_str!("../lokal.rs")),
            ("llama/hardware.rs", include_str!("../llama/hardware.rs")),
            (
                "kontingente_codex.rs",
                include_str!("../kontingente_codex.rs"),
            ),
            ("einstellungen/mod.rs", include_str!("mod.rs")),
        ] {
            let code = ohne_tests(text);
            assert!(
                !code.contains("Command::new") && !code.contains("hilfsprozess::befehl"),
                "{name} startet ein Programm am Sondenlaeufer vorbei"
            );
        }
        for (name, text) in [
            ("llama/lauf.rs", include_str!("../llama/lauf.rs")),
            ("llama/hardware.rs", include_str!("../llama/hardware.rs")),
            ("hilfsprozess.rs", include_str!("../hilfsprozess.rs")),
        ] {
            assert!(
                !ohne_tests(text).contains("fn ausgabe_mit_frist")
                    && !ohne_tests(text).contains("ausgabe_mit_frist("),
                "{name}: ausgabe_mit_frist ist ersetzt"
            );
        }
    }

    /// Live: das echte `llama-server --help` laeuft in der Huelle und liefert eine lesbare Hilfe
    /// (nur wenn das Programm und bwrap da sind).
    #[test]
    fn live_llama_hilfe_laeuft_in_der_huelle() {
        let programm = Path::new("/usr/bin/llama-server");
        if !huelle_laeuft() || !programm.is_file() {
            eprintln!("llama-server oder bwrap fehlt, Live-Test uebersprungen");
            return;
        }
        let a = ausfuehren(Sondenart::LlamaHelp, programm, None, None).unwrap();
        assert!((a.stdout + &a.stderr).contains("--ctx-size"));
    }

    /// Live: laeuft `nvidia-smi` ausserhalb der Huelle, muss es die Sonde auch (NVML braucht
    /// `/sys` und die Geraetedateien in der Huelle).
    #[test]
    fn live_nvidia_smi_laeuft_in_der_huelle_wie_ausserhalb() {
        let programm = Path::new(NVIDIA_SMI);
        if !huelle_laeuft() || !programm.is_file() {
            eprintln!("nvidia-smi oder bwrap fehlt, Live-Test uebersprungen");
            return;
        }
        let draussen = Command::new(programm)
            .args([
                "-i",
                "0",
                "--query-gpu=name",
                "--format=csv,noheader,nounits",
            ])
            .output();
        let Some(draussen) = draussen.ok().filter(|o| o.status.success()) else {
            eprintln!("keine GPU, Live-Test uebersprungen");
            return;
        };
        let name = String::from_utf8_lossy(&draussen.stdout).trim().to_owned();
        let a = ausfuehren(
            Sondenart::NvidiaQuery { gpu: Some(0) },
            programm,
            None,
            None,
        )
        .unwrap();
        assert!(a.stdout.contains(&name), "{:?} statt {name}", a.stdout);
    }

    /// Loest `/usr/bin/true` kanonisch auf (auf Ubuntu 26.04 ein Symlink auf coreutils).
    fn system_true() -> PathBuf {
        std::fs::canonicalize("/usr/bin/true").unwrap()
    }

    /// Regression (Live-Befund 2026-11-14): `authenticated` braucht die Namensaufloesung, sonst
    /// scheitert `codex app-server` mit "error sending request"; `isolated` bekommt sie nicht.
    #[test]
    fn authenticated_bindet_resolv_conf_und_hosts_isolated_nicht() {
        let heim = tempfile::tempdir().unwrap();
        let host = heim_umgebung(heim.path());
        let bauen = |art| {
            huelle_bauen(art, &system_true(), &[], &host)
                .unwrap()
                .0
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        for datei in ["/etc/resolv.conf", "/etc/hosts"] {
            if !Path::new(datei).exists() {
                continue;
            }
            assert!(bauen(Sondenart::CodexAppServer).iter().any(|a| a == datei));
            assert!(!bauen(Sondenart::LlamaHelp).iter().any(|a| a == datei));
        }
    }

    /// LlamaHelp und NvidiaQuery bekommen dieselben lesenden GPU-Pfade wie die Serverhuelle,
    /// CliVersion und Codex nicht.
    #[test]
    fn gpu_lesepfade_gelten_fuer_llamahelp_und_nvidia() {
        let heim = tempfile::tempdir().unwrap();
        let host = heim_umgebung(heim.path());
        let bauen = |art| {
            huelle_bauen(art, &system_true(), &[], &host)
                .unwrap()
                .0
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        for pfad in crate::llama::huelle::gpu_lesepfade() {
            let pfad = pfad.display().to_string();
            assert!(bauen(Sondenart::LlamaHelp).contains(&pfad), "{pfad}");
            assert!(bauen(Sondenart::NvidiaQuery { gpu: None }).contains(&pfad));
            assert!(!bauen(Sondenart::CliVersion(Cli::Codex)).contains(&pfad));
        }
    }

    /// Pfadkette: Gruppenschreibrechte, schreibbare Vorfahren ohne Sticky-Bit und Symlinks im
    /// Pfad lehnen ab; ein Programm in einem eigenen 0700-Ordner unter `/tmp` (Sticky) geht.
    #[test]
    fn pfadkette_lehnt_austauschbare_glieder_ab() {
        let t = tempfile::tempdir().unwrap();
        let modus = |p: &Path, m: u32| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        };
        let ordner = t.path().join("a");
        std::fs::create_dir(&ordner).unwrap();
        let prog = skript(&ordner, "p", "echo hallo");
        let prog = std::fs::canonicalize(prog).unwrap();
        assert!(kette_sicher(&prog), "eigener Ordner unter Sticky-/tmp");
        // Gruppe darf schreiben: abgelehnt (Datei, Ordner, Vorfahre).
        modus(&prog, 0o775);
        assert!(!kette_sicher(&prog));
        modus(&prog, 0o755);
        modus(&ordner, 0o775);
        assert!(!kette_sicher(&prog));
        modus(&ordner, 0o755);
        modus(t.path(), 0o775);
        assert!(!kette_sicher(&prog), "Vorfahre ohne Sticky");
        modus(t.path(), 0o700);
        assert!(kette_sicher(&prog));
        // Sticky-Vorfahre mit fremdem (root) Eintrag darunter ist erlaubt, `/tmp` selbst
        // mit Eintrag eines anderen Benutzers nicht: hier nur der Symlink-Fall.
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&ordner, &link).unwrap();
        assert!(!kette_sicher(&link.join("p")), "Symlink im Pfad");
        // Schreibbarer Vorfahre ohne Sticky-Bit (voll offen) wird auch ohne Gruppenrecht abgelehnt.
        modus(t.path(), 0o707);
        assert!(!kette_sicher(&prog));
        modus(t.path(), 0o700);
        // Systempfad: root-eigene Kette.
        assert!(kette_sicher(&system_true()));
    }

    /// Ein Programm direkt in einem Sticky-Ordner wie `/tmp` startet nicht (Pfadkette).
    #[test]
    fn programm_direkt_in_tmp_startet_nicht() {
        let _serie = serie();
        let heim = tempfile::tempdir().unwrap();
        let host = heim_umgebung(heim.path());
        let pfad = std::env::temp_dir().join(format!("kalnor-sonde-test-{}", std::process::id()));
        std::fs::write(&pfad, "#!/bin/sh\necho x\n").unwrap();
        std::fs::set_permissions(&pfad, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _weg = scopeguard_entfernen(pfad.clone());
        for art in [Sondenart::LlamaHelp, Sondenart::CodexAppServer] {
            assert_eq!(
                mit_art(art, &pfad, Duration::from_secs(5), &host).unwrap_err(),
                SondeFehler::ProbeRefused,
                "{art:?}"
            );
        }
    }

    struct Entferner(PathBuf);
    impl Drop for Entferner {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    fn scopeguard_entfernen(p: PathBuf) -> Entferner {
        Entferner(p)
    }

    /// Die Huelle sieht nur die Programmdatei, nie ihren Ordner: weder Geschwister noch bei
    /// `/run/user/<uid>` die Sockets des Benutzers (D-Bus, Wayland). Gilt fuer beide Profile.
    #[test]
    fn nur_die_programmdatei_kommt_hinein_nie_ihr_ordner() {
        if !huelle_laeuft() {
            eprintln!("bwrap nicht nutzbar, Test uebersprungen");
            return;
        }
        let _serie = serie();
        let heim = tempfile::tempdir().unwrap();
        let host = heim_umgebung(heim.path());
        let uid = rustix::process::geteuid().as_raw();
        let mut orte = vec![tempfile::tempdir().unwrap().keep()];
        let run = PathBuf::from(format!("/run/user/{uid}"));
        if run.is_dir() {
            orte.push(run.join(format!("kalnor-sonde-test-{}", std::process::id())));
            std::fs::create_dir_all(orte.last().unwrap()).unwrap();
        }
        for ort in &orte {
            std::fs::write(ort.join("geschwister"), "GEHEIM").unwrap();
            let prog = skript(
                ort,
                "p",
                "ls -A \"$(dirname \"$0\")\" | tr '\\n' +; echo; cat \"$(dirname \"$0\")/geschwister\" 2>&1 | head -c 20",
            );
            for art in [Sondenart::LlamaHelp, Sondenart::CodexAppServer] {
                let a = mit_art(art, &prog, Duration::from_secs(10), &host).unwrap();
                let text = a.stdout + &a.stderr;
                assert!(text.starts_with("p+\n"), "{ort:?} {art:?}: {text}");
                assert!(!text.contains("GEHEIM"), "{ort:?} {art:?}: {text}");
            }
            let _ = std::fs::remove_dir_all(ort);
        }
    }

    /// `auth.json` ist die schreibbare Mountquelle: Symlink oder unsichere Kette wird abgelehnt,
    /// eine normale Datei geht und wird am kanonischen Ort gebunden.
    #[test]
    fn auth_json_wird_ueber_die_kette_geprueft() {
        let heim = tempfile::tempdir().unwrap();
        let codex = heim.path().join(".codex");
        std::fs::create_dir(&codex).unwrap();
        let host = heim_umgebung(heim.path());
        let bauen = || huelle_bauen(Sondenart::CodexAppServer, &system_true(), &[], &host);
        // Normal.
        std::fs::write(codex.join("auth.json"), "T").unwrap();
        let (argv, env) = bauen().unwrap();
        let text: Vec<String> = argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let kanon = std::fs::canonicalize(codex.join("auth.json")).unwrap();
        assert!(text.contains(&kanon.display().to_string()));
        assert_eq!(
            env["CODEX_HOME"],
            kanon.parent().unwrap().display().to_string()
        );
        // Gruppenschreibbarer Ordner.
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(bauen().unwrap_err(), SondeFehler::ProbeRefused);
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Symlink als auth.json.
        std::fs::remove_file(codex.join("auth.json")).unwrap();
        std::fs::write(heim.path().join("fremd.json"), "T").unwrap();
        std::os::unix::fs::symlink(heim.path().join("fremd.json"), codex.join("auth.json"))
            .unwrap();
        assert_eq!(bauen().unwrap_err(), SondeFehler::ProbeRefused);
    }

    #[test]
    fn agy_sonden_profil_frist_grenze_und_bus_bind() {
        assert_eq!(Sondenart::CliVersion(Cli::Agy).profil(), Profil::Isolated);
        assert_eq!(
            Sondenart::CliVersion(Cli::Agy).argumente().unwrap(),
            vec!["--version"]
        );
        assert_eq!(Sondenart::AgyModels.profil(), Profil::AgyAuthenticated);
        assert_eq!(Sondenart::AgyModels.frist(), Duration::from_secs(6));
        assert_eq!(Sondenart::AgyModels.grenze(), 64 * 1024);
        assert_eq!(Sondenart::AgyModels.argumente().unwrap(), vec!["models"]);
        assert_eq!(Sondenart::AgyUsage.profil(), Profil::AgyAuthenticated);
        assert_eq!(Sondenart::AgyUsage.frist(), Duration::from_secs(10));
        assert_eq!(Sondenart::AgyUsage.grenze(), 64 * 1024);
        assert_eq!(
            Sondenart::AgyUsage.argumente().unwrap(),
            vec!["-p", "/usage", "--output-format", "stream-json"]
        );

        let heim = tempfile::tempdir().unwrap();
        let host = heim_umgebung(heim.path());
        let socket = PathBuf::from("/run/user/1000/kalnor/agy_bus_1/bus");
        let (argv, env) = huelle_bauen_mit(
            Sondenart::AgyModels,
            Path::new("/usr/bin/true"),
            &["models".to_owned()],
            &host,
            Some(&socket),
        )
        .unwrap();
        let text: Vec<String> = argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(text.contains(&"--share-net".to_owned()), "{text:?}");
        assert!(
            text.windows(3).any(|w| w
                == [
                    "--ro-bind",
                    "/run/user/1000/kalnor/agy_bus_1/bus",
                    "/tmp/agy-bus"
                ]),
            "{text:?}"
        );
        assert_eq!(
            env.get("DBUS_SESSION_BUS_ADDRESS").map(String::as_str),
            Some("unix:path=/tmp/agy-bus")
        );
        if Path::new("/etc/resolv.conf").exists() {
            assert!(text.contains(&"/etc/resolv.conf".to_owned()), "{text:?}");
        }
    }

    #[test]
    fn claude_auth_sonde_ohne_netz_und_lehnt_unsicheren_login_ab() {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(
            Sondenart::ClaudeAuthStatus.profil(),
            Profil::ClaudeAuthenticated
        );
        assert_eq!(Sondenart::ClaudeAuthStatus.frist(), Duration::from_secs(6));
        assert_eq!(Sondenart::ClaudeAuthStatus.grenze(), 64 * 1024);
        assert_eq!(
            Sondenart::ClaudeAuthStatus.argumente().unwrap(),
            vec!["auth", "status", "--json"]
        );

        let heim = tempfile::tempdir().unwrap();
        std::fs::set_permissions(heim.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let claude_dir = heim.path().join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::set_permissions(&claude_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let creds = claude_dir.join(".credentials.json");
        std::fs::write(&creds, "{}").unwrap();
        std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600)).unwrap();
        let claude_json = heim.path().join(".claude.json");
        std::fs::write(&claude_json, "{}").unwrap();
        std::fs::set_permissions(&claude_json, std::fs::Permissions::from_mode(0o600)).unwrap();

        let host = heim_umgebung(heim.path());
        let args = Sondenart::ClaudeAuthStatus.argumente().unwrap();
        let (argv, _env) = huelle_bauen(
            Sondenart::ClaudeAuthStatus,
            Path::new("/usr/bin/true"),
            &args,
            &host,
        )
        .unwrap();
        let text: Vec<String> = argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!text.contains(&"--share-net".to_owned()), "{text:?}");
        assert!(text.contains(&creds.display().to_string()), "{text:?}");
        assert!(
            !text.contains(&claude_json.display().to_string()),
            "{text:?}"
        );

        // Gruppenbeschreibbare .credentials.json -> ProbeRefused.
        std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o660)).unwrap();
        let err = huelle_bauen(
            Sondenart::ClaudeAuthStatus,
            Path::new("/usr/bin/true"),
            &args,
            &host,
        )
        .unwrap_err();
        assert_eq!(err, SondeFehler::ProbeRefused);
    }
}
