//! Codex-spezifische Hilfen der CLI: Programmpfad, Lese-Sandbox und der
//! Stand der Usage-Zaehler einer Sitzung fuer die Wiederaufnahme.

use std::ffi::{OsStr, OsString};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use kalnor_ledger::EventStore;
use kalnor_protocol::{Ereignis, Payload, RunId, Wert};
use kalnor_runner::{CodexHuelle, CodexProfil, codex_args};
use kalnor_sandbox::{Haertung, LeseSandbox, SECCOMP_FD};
use serde_json::Value;

use crate::fehler::Fehler;

/// Pfad der Huelle fuer die Lese-Sandbox.
pub const BWRAP: &str = "/usr/bin/bwrap";

/// Standardprogramm im Test-Binary der Bibliothek: ein Pfad ohne Programm. Ein Unit-Test, der
/// `KALNOR_CODEX_BIN` nicht setzt, startet so nie das echte `codex` aus dem `PATH` (Netz,
/// Anmeldung des Nutzers). Integrationstests setzen die Variable je Kindprozess selbst.
#[cfg(test)]
const STANDARD_CODEX: &str = "/nonexistent/kalnor-kein-echtes-codex";
#[cfg(not(test))]
const STANDARD_CODEX: &str = "codex";

/// Pfad zum codex-Programm; `KALNOR_CODEX_BIN` ersetzt nur diesen Pfad.
pub fn codex_programm() -> PathBuf {
    std::env::var_os("KALNOR_CODEX_BIN")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(STANDARD_CODEX))
}

/// Resolves a program to an absolute canonical file path using only `path_env`.
///
/// Paths containing a separator or absolute paths are canonicalized directly without searching
/// `path_env`. Pure helper without user-directory fallbacks; see
/// [`programm_aufloesen_mit_rueckfall`] and [`programm_aufloesen_im_system`].
pub fn programm_aufloesen(programm: &Path, path_env: Option<&OsStr>) -> Option<PathBuf> {
    programm_aufloesen_mit_rueckfall(programm, path_env, None)
}

/// Resolves a program to an absolute canonical file path, checking `path_env` first and then
/// standard user binary directories under `home` for bare program names.
///
/// # Precedence and invariants
/// - Explicit paths (absolute or with path separators) are canonicalized directly and never
///   fall back to `path_env` or `home`.
/// - Bare names search `path_env` first, then `$HOME/.local/bin`, `$HOME/bin`, and
///   `$HOME/.cargo/bin` (plus `/opt/homebrew/bin` and `/usr/local/bin` on macOS).
/// - Returns only a canonicalized regular file path; dangling symlinks return `None`.
pub fn programm_aufloesen_mit_rueckfall(
    programm: &Path,
    path_env: Option<&OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let kandidat = if programm.components().count() > 1 || programm.is_absolute() {
        programm.to_path_buf()
    } else {
        let in_path = path_env.and_then(|path| {
            std::env::split_paths(path)
                .map(|verzeichnis| verzeichnis.join(programm))
                .find(|pfad| pfad.is_file())
        });
        in_path.or_else(|| {
            let home = home?;
            #[cfg(not(target_os = "macos"))]
            let rueckfall = [
                home.join(".local/bin"),
                home.join("bin"),
                home.join(".cargo/bin"),
            ];
            #[cfg(target_os = "macos")]
            let rueckfall = [
                home.join(".local/bin"),
                home.join("bin"),
                home.join(".cargo/bin"),
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
            ];
            rueckfall
                .into_iter()
                .map(|verzeichnis| verzeichnis.join(programm))
                .find(|pfad| pfad.is_file())
        })?
    };
    std::fs::canonicalize(kandidat).ok().filter(|p| p.is_file())
}

/// Resolves a program against the current process `PATH` with standard user binary fallbacks.
///
/// In library unit tests (`cfg!(test)`), `HOME` is ignored so tests never pick up developer-host
/// binaries unexpectedly.
pub fn programm_aufloesen_im_system(programm: &Path) -> Option<PathBuf> {
    let path_env = std::env::var_os("PATH");
    let home = if cfg!(test) {
        None
    } else {
        std::env::var_os("HOME")
            .filter(|w| !w.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    programm_aufloesen_mit_rueckfall(programm, path_env.as_deref(), home.as_deref())
}

/// Prueft die ganze Pfadkette vom Wurzelverzeichnis bis zur Datei (`pfad` ist kanonisch, ohne
/// Symlinks): jedes Glied gehoert root oder dem eigenen Benutzer und ist weder fuer die Gruppe
/// noch fuer alle schreibbar. Ein schreibbarer hoeherer Vorfahre (etwa `/tmp`; nie der Ordner
/// der Datei selbst) ist nur mit Sticky-Bit zulaessig und nur, wenn der naechste Eintrag root
/// oder dem eigenen Benutzer gehoert: Sticky
/// erlaubt Umbenennen und Loeschen nur dem Eigentuemer des Eintrags (und dem Verzeichnis), also
/// kann niemand sonst den Eintrag durch einen Symlink ersetzen. So kann kein anderer Benutzer
/// zwischen Pruefung und Start von bwrap (das die Quelle neu aufloest) die Quelle tauschen.
/// Fail-closed: umask-002-Installationen (g+w) und fremd besessene Pfade (etwa linuxbrew)
/// werden bewusst abgelehnt.
pub fn kette_sicher(pfad: &Path) -> bool {
    let ich = rustix::process::geteuid().as_raw();
    let eigen = |m: &std::fs::Metadata| m.uid() == 0 || m.uid() == ich;
    let mut kind: Option<std::fs::Metadata> = None;
    for (stufe, glied) in pfad.ancestors().enumerate() {
        let Ok(meta) = std::fs::symlink_metadata(glied) else {
            return false;
        };
        if meta.file_type().is_symlink() || !eigen(&meta) {
            return false;
        }
        if meta.permissions().mode() & 0o022 != 0 {
            // Nur ein hoeherer Vorfahre (nie die Datei oder ihr Ordner) mit Sticky-Bit und
            // eigenem Eintrag darunter.
            let sticky = meta.is_dir() && meta.permissions().mode() & 0o1000 != 0;
            if stufe < 2 || !sticky || !kind.as_ref().is_some_and(eigen) {
                return false;
            }
        }
        kind = Some(meta);
    }
    true
}

/// Warum die Pfade einer Codex-Huelle nicht taugen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PfadFehler {
    /// Programm oder Login nicht auffindbar/aufloesbar.
    Fehlt,
    /// Die Pfadkette ist austauschbar (Symlink, fremd besessen, schreibbar).
    Unsicher,
}

/// Prueft Programm und Login einer Codex-Huelle; Lauf und Sonde nutzen genau diese Regel.
/// `programm` ist kanonisch ([`programm_aufloesen`]) und muss [`kette_sicher`] sein.
/// `auth.json` (die einzige schreibbare Bindquelle) darf kein Symlink sein und braucht eine
/// sichere Kette ihres kanonischen Pfads. Ergibt den `CODEX_HOME`, der gebunden wird: der
/// kanonische Ordner der `auth.json`, sonst `codex_home` unveraendert.
///
/// # Errors
///
/// Gibt [`PfadFehler::Unsicher`] bei unsicherer Pfadkette oder Symlink zurück und
/// [`PfadFehler::Fehlt`], wenn `auth.json` nicht kanonisiert werden kann.
pub fn huelle_pfade_pruefen(programm: &Path, codex_home: &Path) -> Result<PathBuf, PfadFehler> {
    if !kette_sicher(programm) {
        return Err(PfadFehler::Unsicher);
    }
    let auth = codex_home.join("auth.json");
    if std::fs::symlink_metadata(&auth).is_err() {
        return Ok(codex_home.to_path_buf());
    }
    let kanonisch = std::fs::canonicalize(&auth).map_err(|_| PfadFehler::Fehlt)?;
    if std::fs::symlink_metadata(&auth).is_ok_and(|m| m.file_type().is_symlink())
        || !kette_sicher(&kanonisch)
    {
        return Err(PfadFehler::Unsicher);
    }
    kanonisch
        .parent()
        .map(Path::to_path_buf)
        .ok_or(PfadFehler::Fehlt)
}

/// Was vom Codex-Programm lesend in die Huelle kommt (ausser unter `/usr`): die Datei selbst
/// und ihre Geschwister `codex-*` (Standalone-Paket: `codex-code-mode-host`,
/// `codex-exec-server`), soweit normale Dateien desselben Eigentuemers mit sicherer Kette.
/// Nie der Ordner: ein Ordner wie `/tmp` oder `/run/user/<uid>` braechte fremde Sockets
/// (D-Bus, X11) hinein.
#[must_use]
pub fn programm_binds(programm: &Path) -> Vec<PathBuf> {
    if programm.starts_with("/usr") {
        return Vec::new();
    }
    let mut binds = vec![programm.to_path_buf()];
    let (Some(ordner), Ok(eigen)) = (programm.parent(), std::fs::symlink_metadata(programm)) else {
        return binds;
    };
    let Ok(eintraege) = std::fs::read_dir(ordner) else {
        return binds;
    };
    let mut geschwister: Vec<PathBuf> = eintraege
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("codex-"))
        .map(|e| e.path())
        .filter(|p| {
            std::fs::symlink_metadata(p)
                .is_ok_and(|m| m.is_file() && m.uid() == eigen.uid() && kette_sicher(p))
        })
        .collect();
    geschwister.sort();
    binds.extend(geschwister);
    binds
}

/// `CODEX_HOME` oder `<home>/.codex`.
pub fn codex_home(home: &Path, codex_home_env: Option<&OsStr>) -> PathBuf {
    match codex_home_env.filter(|wert| !wert.is_empty()) {
        Some(pfad) => PathBuf::from(pfad),
        None => home.join(".codex"),
    }
}

/// Die Datei aus `CODEX_HOME`, die die Huelle nur lesend (`--ro-bind`) einbindet: `auth.json`
/// (Login, wird nur durchgereicht, nie gelesen; Befehle koennen sie dank Rechteprofil nicht lesen). Alles
/// andere im Ordner (`config.toml` mit globalen MCP-Servern und deren Zugaengen, `hooks.json`,
/// `AGENTS.md`, `memories`, Plugins, Verlauf) bleibt unsichtbar: ueber dem Home liegt ein
/// tmpfs, Codex legt dort Datenbanken und Logs fluechtig neu an. Die Sitzungen liegen in einer
/// eigenen Ablage je Unterhaltung (`huelle::Projektion::codex_ablage`), nie im echten
/// `sessions/`, damit Codex keine fremden Verlaeufe sieht.
#[must_use]
pub fn codex_home_binds(codex_home: &Path) -> Vec<PathBuf> {
    [codex_home.join("auth.json")]
        .into_iter()
        .filter(|p| p.exists())
        .collect()
}

/// Pfade des Rechteprofils: Lese-Pfade (Ordner des Programms, den der Dateisystem-Helfer
/// von Codex braucht, ausser unter `/usr`) und gesperrte Pfade (das Abo-Token).
#[must_use]
pub fn rechte_pfade(programm: &Path, codex_home: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let lese = if programm.starts_with("/usr") {
        Vec::new()
    } else {
        programm
            .parent()
            .map(Path::to_path_buf)
            .into_iter()
            .collect()
    };
    (lese, vec![codex_home.join("auth.json")])
}

/// `CODEX_HOME` des Laufs aus `HOME` und der Umgebung.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn `HOME` nicht gesetzt oder leer ist.
pub fn codex_home_fuer_lauf() -> Result<PathBuf, Fehler> {
    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Fehler::Bedienung("run: HOME is not set".to_owned()))?;
    Ok(codex_home(&home, std::env::var_os("CODEX_HOME").as_deref()))
}

/// Baut die Lese-Sandbox fuer Codex.
///
/// - `home` wird verdeckt, das Arbeitsverzeichnis nur bei `workspace-write`
///   schreibbar eingeblendet.
/// - Vom Codex-Programm kommen nur die Datei und ihre `codex-*`-Geschwister lesend hinein
///   ([`programm_binds`]), nie der Ordner; unter `/usr` nichts.
/// - Von `CODEX_HOME` ist `auth.json` nur lesend (`--ro-bind`) eingeblendet; `sessions/` kommt
///   als eigene Ablage ueber die Projektion.
/// - `verboten` bleibt unsichtbar; ein Konflikt mit einem eingeblendeten Pfad
///   ist ein Fehler beim Bau der Argumente.
/// - Das Netz ist offen: Codex spricht mit dem Anbieter.
pub fn lese_sandbox(
    home: &Path,
    cwd: &Path,
    schreibbar: bool,
    codex_programm: &Path,
    codex_home: &Path,
    verboten: Vec<PathBuf>,
) -> LeseSandbox {
    let mut nur_lesen = programm_binds(codex_programm);
    nur_lesen.extend(codex_home_binds(codex_home));
    LeseSandbox {
        home: home.to_path_buf(),
        arbeitsverzeichnis: cwd.to_path_buf(),
        arbeitsverzeichnis_schreibbar: schreibbar,
        nur_lesen,
        lesen_schreiben: Vec::new(),
        verboten,
        netz: true,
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

/// Immer verbotene Pfade: das Kalnor-Datenverzeichnis (Ledger, PID- und
/// Rohstromdateien) und die absoluten, durch `:` getrennten Eintraege aus
/// `KALNOR_READ_FORBIDDEN`.
///
/// # Errors
///
/// Gibt [`Fehler::Io`] zurück, wenn `daten` nicht absolut aufgelöst werden kann,
/// oder [`Fehler::Bedienung`], wenn ein Eintrag in `KALNOR_READ_FORBIDDEN` nicht absolut ist.
pub fn verbotene_pfade(daten: &Path, extra: Option<&OsStr>) -> Result<Vec<PathBuf>, Fehler> {
    let absolut = std::path::absolute(daten).map_err(Fehler::Io)?;
    let mut ergebnis = vec![absolut];
    if let Some(liste) = extra.filter(|wert| !wert.is_empty()) {
        for teil in liste.to_string_lossy().split(':').filter(|t| !t.is_empty()) {
            let pfad = PathBuf::from(teil);
            if !pfad.is_absolute() {
                return Err(Fehler::Bedienung(format!(
                    "KALNOR_READ_FORBIDDEN: path is not absolute: {teil}"
                )));
            }
            ergebnis.push(pfad);
        }
    }
    Ok(ergebnis)
}

/// Baut die Huelle aus der Lese-Sandbox und den Codex-Argumenten.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn die `bwrap`-Argumente nicht erzeugt werden können.
pub fn huelle_bauen(
    sandbox: &LeseSandbox,
    codex_programm: &Path,
    codex_argumente: &[OsString],
) -> Result<CodexHuelle, Fehler> {
    let haertung = Haertung {
        neue_sitzung: true,
        seccomp_fd: Some(SECCOMP_FD),
        ..Haertung::default()
    };
    let argumente = sandbox
        .bwrap_argumente_mit(haertung, codex_programm, codex_argumente)
        .map_err(|fehler| Fehler::Bedienung(format!("run: read sandbox: {fehler}")))?;
    Ok(CodexHuelle {
        programm: PathBuf::from(BWRAP),
        argumente,
    })
}

/// Prueft alle Bindquellen der Huelle (Arbeitsverzeichnis, `CODEX_HOME`, Programme,
/// Socket-Ordner, Toolchain, `/usr`, `/etc`) kanonisch gegen Datenordner, Konfiguration,
/// Registry-Repo (mit `secrets/`), `~/.ssh`, `~/.gnupg` und die uebrigen geschuetzten Pfade.
///
/// - Liegt eine Quelle in einem geschuetzten Pfad oder ist gleich einem (etwa `CODEX_HOME`
///   oder `--cwd` im Registry-Repo), bricht der Start ab; ebenso, wenn sie `$HOME` enthaelt
///   (Home bleibt verdeckt).
/// - Enthaelt eine Quelle einen geschuetzten Pfad (`--cwd ~/dev` mit dem Registry-Repo darin),
///   ist das erlaubt: alle geschuetzten Pfade werden in `sandbox.ausblenden` eingetragen, und
///   die Huelle legt darueber eine leere, schreibgeschuetzte Flaeche (`kalnor_sandbox`).
///
/// Jeder Aufrufer, der eine Huelle baut, ruft dies vor [`huelle_bauen`] auf.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn geschützte Pfade nicht geladen werden können oder
/// eine Bindquelle gegen die Schutzregeln verstößt.
pub fn huelle_quellen_pruefen(sandbox: &mut LeseSandbox) -> Result<(), Fehler> {
    let mut quellen: Vec<(String, PathBuf)> = vec![(
        "wrapper working directory".to_owned(),
        sandbox.arbeitsverzeichnis.clone(),
    )];
    for p in &sandbox.lesen_schreiben {
        quellen.push((
            "writable wrapper bind (CODEX_HOME, socket)".to_owned(),
            p.clone(),
        ));
    }
    for p in sandbox.nur_lesen.iter().chain(sandbox.toolchain.iter()) {
        quellen.push(("read-only wrapper bind".to_owned(), p.clone()));
    }
    for (p, _) in &sandbox.abbildungen_ro {
        quellen.push(("read-only wrapper mount".to_owned(), p.clone()));
    }
    // Overlay-Quellen (Arbeitskopie) und beschreibbare Abbildungen (Sitzungsablage) liegen im
    // Datenordner, sind in der Huelle aber nie als Pfad sichtbar; ihre Ziele ersetzen
    // dort nur tmpfs-Pfade (z. B. `~/.claude/projects`) und gehoeren nicht zu den Quellen.
    let geschuetzt = crate::konfig::geschuetzte_pfade()?;
    crate::konfig::bindquellen_pruefen(&quellen, &geschuetzt, true, "read-wrapper bind source")?;
    // Die Huelle bindet /usr und /etc immer ein: ein geschuetzter Pfad darin (etwa secrets/
    // eines Registry-Repos unter /etc) wird ausgeblendet; /usr und /etc selbst duerfen nicht
    // in einem geschuetzten Pfad liegen.
    let system: Vec<(String, PathBuf)> = ["/usr", "/etc"]
        .map(|p| ("wrapper system bind".to_owned(), PathBuf::from(p)))
        .to_vec();
    crate::konfig::bindquellen_pruefen(&system, &geschuetzt, false, "read-wrapper bind source")?;
    sandbox
        .ausblenden
        .extend(geschuetzt.into_iter().map(|(_, pfad)| pfad));
    Ok(())
}

/// Temporaeres Verzeichnis fuer bereinigte Eingabebilder eines Codex-Laufs,
/// ausserhalb von `KALNOR_DATA` im sicheren Runtime-Ordner; wird per RAII entfernt.
pub struct BildTempOrdner {
    ordner: PathBuf,
    pfade: Vec<PathBuf>,
}

impl BildTempOrdner {
    /// Legt `img_<run_id>` im sicheren Runtime-Ordner (`0o700`) an und schreibt die
    /// Bilder mit `0o600` (`create_new`, `O_NOFOLLOW`).
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn die Runtime-Basis nicht ermittelt oder der Ordner
    /// bzw. eine Bilddatei nicht sicher angelegt und geschrieben werden kann.
    pub fn anlegen(run_id: &RunId, bilder: &[(&str, &[u8])]) -> Result<Self, Fehler> {
        use std::io::Write as _;
        let basis = crate::broker::runtime_basis()?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&basis)
            .map_err(Fehler::Io)?;
        let basis_kanon = std::fs::canonicalize(&basis).map_err(Fehler::Io)?;
        let roh_ordner = basis_kanon.join(format!("img_{}", run_id.as_str()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&roh_ordner)
            .map_err(Fehler::Io)?;
        let mut wache = BildTempOrdner {
            ordner: roh_ordner,
            pfade: Vec::with_capacity(bilder.len()),
        };
        std::fs::set_permissions(&wache.ordner, std::fs::Permissions::from_mode(0o700))
            .map_err(Fehler::Io)?;
        for (idx, (ext, daten)) in bilder.iter().enumerate() {
            let name = format!("input_{}.{ext}", idx + 1);
            let pfad = wache.ordner.join(&name);
            let mut datei = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
                .open(&pfad)
                .map_err(Fehler::Io)?;
            datei.write_all(daten).map_err(Fehler::Io)?;
            datei.sync_all().map_err(Fehler::Io)?;
            wache.pfade.push(pfad);
        }
        Ok(wache)
    }

    /// Pfad des temporären Bildordners.
    #[must_use]
    pub fn ordner(&self) -> &Path {
        &self.ordner
    }

    /// Pfade der abgelegten Eingabebilder innerhalb des temporären Ordners.
    #[must_use]
    pub fn pfade(&self) -> &[PathBuf] {
        &self.pfade
    }
}

impl Drop for BildTempOrdner {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.ordner);
    }
}

/// Alles, was `run --backend codex` vor jedem Seiteneffekt klaeren muss: baut die
/// Huelle mit der Projektion (Arbeitskopie als Overlay).
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn `bwrap` oder `HOME` fehlt, die Pfadprüfung fehlschlägt,
/// eine Bindquelle geschützt ist oder die Hülle nicht gebaut werden kann.
#[allow(clippy::too_many_arguments)]
pub fn huelle_fuer_lauf(
    profil: &CodexProfil,
    prompt: &str,
    cwd: &Path,
    programm: &Path,
    gateway: Option<&kalnor_runner::GatewayEintrag>,
    projektion: &crate::huelle::Projektion,
    sitzungsablage: &Path,
    bild_ordner: Option<&Path>,
    egress_bridge: Option<&crate::huelle::EgressBridgeSpec>,
    lese_ordner: &[crate::huelle::LeseOrdner],
) -> Result<CodexHuelle, Fehler> {
    if !Path::new(BWRAP).is_file() {
        return Err(Fehler::Bedienung(format!(
            "run: codex runs in a sandbox wrapper and requires {BWRAP}, which is missing"
        )));
    }
    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Fehler::Bedienung("run: HOME is not set".to_owned()))?;
    let codex_home = codex_home(&home, std::env::var_os("CODEX_HOME").as_deref());
    // Dieselbe Pfadkettenpruefung wie bei der Sonde (Programm, `auth.json`): sonst bindet die
    // Huelle austauschbare Pfade, die das Modell mit Befehlen ausnutzen koennte.
    let gebunden = huelle_pfade_pruefen(programm, &codex_home).map_err(|f| {
        Fehler::Bedienung(match f {
            PfadFehler::Fehlt => "run: codex binary or auth.json cannot be resolved".to_owned(),
            PfadFehler::Unsicher => format!(
                "run: path chain of {} or auth.json is not safe (symlink, owned by another user, or writable, e.g. directly under /tmp or /run/user)",
                programm.display()
            ),
        })
    })?;
    if gebunden != codex_home {
        return Err(Fehler::Bedienung(format!(
            "run: CODEX_HOME must be canonical path (got {}, expected {})",
            codex_home.display(),
            gebunden.display()
        )));
    }
    // CODEX_HOME vor allem anderen pruefen (auch bevor `sessions/` darin angelegt wird):
    // er darf nicht auf Registry-Repo, Konfiguration, Datenordner, ~/.ssh oder ~/.gnupg zeigen.
    crate::konfig::ueberschneidung_pruefen(
        &[("CODEX_HOME".to_owned(), codex_home.clone())],
        &crate::konfig::geschuetzte_pfade()?,
        "read-wrapper bind source",
    )?;
    let verboten = verbotene_pfade(
        &crate::konfig::daten_verzeichnis()?,
        std::env::var_os("KALNOR_READ_FORBIDDEN").as_deref(),
    )?;
    let mut sandbox = lese_sandbox(&home, cwd, false, programm, &codex_home, verboten);
    sandbox.nur_lesen.extend(crate::huelle::extra_lesen()?);
    if let Some(ordner) = bild_ordner {
        sandbox.nur_lesen.push(ordner.to_path_buf());
    }
    if projektion.stufe() == crate::zugriff::Stufe::Ausfuehren {
        sandbox.toolchain = crate::konfig::toolchain_pfade()?;
    }
    sandbox
        .abbildungen
        .push((sitzungsablage.to_path_buf(), codex_home.join("sessions")));
    crate::huelle::gateway_einblenden(&mut sandbox, gateway);
    projektion.anwenden(&mut sandbox);
    crate::huelle::egress_bridge_anwenden(&mut sandbox, egress_bridge);
    crate::huelle::lese_ordner_anwenden(&mut sandbox, lese_ordner, cwd)?;
    huelle_quellen_pruefen(&mut sandbox)?;
    let argumente = codex_args(profil, prompt, cwd)?;
    crate::huelle::huelle_bauen_mit_egress(&sandbox, programm, &argumente, egress_bridge)
}

/// Zaehlerfelder des Usage-Rohobjekts, die fuer den Vergleich zaehlen.
const ZAEHLER_FELDER: [&str; 5] = [
    "input_tokens",
    "cached_input_tokens",
    "cache_write_input_tokens",
    "output_tokens",
    "reasoning_output_tokens",
];

fn zaehler(roh: &Value, feld: &str) -> u64 {
    roh.get(feld).and_then(Value::as_u64).unwrap_or(0)
}

/// Hoechster bekannter kumulativer Usage-Stand einer Codex-Sitzung (das
/// Rohobjekt eines `usage`-Ereignisses), gesucht ueber alle Laeufe.
///
/// Gewaehlt wird der Eintrag, der in keinem Zaehlerfeld kleiner ist als ein
/// anderer; gibt es keinen solchen (die Staende sind nicht vergleichbar), oder
/// gibt es keinen Eintrag, ist das Ergebnis `None`. Der Zeitpunkt zaehlt nicht.
pub fn usage_stand<S: EventStore + ?Sized>(speicher: &S, session: &str) -> Option<Value> {
    let mut staende: Vec<Value> = Vec::new();
    for run_id in speicher.lauf_ids().ok()? {
        let Ok(ereignisse) = speicher.ereignisse(&run_id) else {
            continue;
        };
        staende.extend(staende_aus_ereignissen(&ereignisse, session));
    }
    hoechster_stand(staende)
}

/// Waehlt den Stand, der alle anderen komponentenweise erreicht oder uebertrifft.
fn hoechster_stand(staende: Vec<Value>) -> Option<Value> {
    staende
        .iter()
        .find(|kandidat| {
            staende.iter().all(|andere| {
                ZAEHLER_FELDER
                    .iter()
                    .all(|feld| zaehler(kandidat, feld) >= zaehler(andere, feld))
            })
        })
        .cloned()
}

/// Rohobjekte aller openai-`usage`-Ereignisse eines Laufs, wenn er zur
/// Sitzung gehoert.
fn staende_aus_ereignissen(ereignisse: &[Ereignis], session: &str) -> Vec<Value> {
    let gehoert_dazu = ereignisse.iter().any(|ereignis| {
        matches!(
            &ereignis.payload,
            Payload::RunStarted(gestartet)
                if gestartet.backend == "codex"
                    && gestartet.session_id == Wert::Bekannt(session.to_owned())
        )
    });
    if !gehoert_dazu {
        return Vec::new();
    }
    ereignisse
        .iter()
        .filter_map(|ereignis| match &ereignis.payload {
            Payload::Usage(nutzung) if nutzung.provider == "openai" => Some(nutzung.raw.clone()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::Path;

    use kalnor_protocol::ereignis::{LaufGestartet, Nutzung};
    use kalnor_protocol::{Ereignis, Payload, Wert};
    use kalnor_runner::{CodexProfil, CodexSandbox, codex_args};
    use serde_json::json;

    use super::{
        codex_home, hoechster_stand, lese_sandbox, programm_aufloesen, staende_aus_ereignissen,
        verbotene_pfade,
    };

    fn texte(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|wert| wert.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn lese_sandbox_blendet_nur_noetiges_ein() {
        let ort = tempfile::tempdir().unwrap();
        let home = ort.path().join(".codex");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("auth.json"), "x").unwrap();
        std::fs::write(home.join("config.toml"), "x").unwrap();
        let sandbox = lese_sandbox(
            Path::new("/h/user"),
            Path::new("/arbeit/x"),
            false,
            Path::new("/opt/codex/bin/codex"),
            &home,
            Vec::new(),
        );
        assert_eq!(sandbox.home, Path::new("/h/user"));
        assert_eq!(sandbox.arbeitsverzeichnis, Path::new("/arbeit/x"));
        assert!(!sandbox.arbeitsverzeichnis_schreibbar);
        assert_eq!(
            sandbox.nur_lesen,
            vec![
                Path::new("/opt/codex/bin/codex").to_path_buf(),
                home.join("auth.json")
            ]
        );
        // Nur der Login (lesend), nie `config.toml`, das echte `sessions/` oder der ganze Ordner;
        // die Sitzungen kommen aus der eigenen Ablage (Abbildung).
        assert!(sandbox.lesen_schreiben.is_empty());
        assert!(sandbox.abbildungen.is_empty());
        assert!(sandbox.netz);
    }

    #[test]
    fn programm_unter_usr_braucht_keine_eigene_einblendung() {
        let unter_usr = lese_sandbox(
            Path::new("/h/user"),
            Path::new("/arbeit/x"),
            true,
            Path::new("/usr/bin/codex"),
            Path::new("/h/user/.codex"),
            Vec::new(),
        );
        assert!(unter_usr.nur_lesen.is_empty());
        assert!(unter_usr.arbeitsverzeichnis_schreibbar);

        // Nie der Ordner des Programms, nur die Datei (hier nicht vorhanden: keine Geschwister).
        let unter_home = lese_sandbox(
            Path::new("/h/user"),
            Path::new("/arbeit/x"),
            false,
            Path::new("/h/user/.codex/packages/standalone/releases/0.1/bin/codex"),
            Path::new("/h/user/.codex"),
            Vec::new(),
        );
        assert_eq!(
            unter_home.nur_lesen,
            vec![Path::new(
                "/h/user/.codex/packages/standalone/releases/0.1/bin/codex"
            )]
        );
    }

    #[test]
    fn bwrap_argumente_enden_mit_programm_und_codex_argumenten() {
        let profil = CodexProfil {
            model: None,
            sandbox: CodexSandbox::ReadOnly,
            resume: None,
            gateway: None,
            befehle_netz: false,
            ohne_shell: false,
            lese_pfade: Vec::new(),
            gesperrte_pfade: Vec::new(),
            effort: None,
            service_tier: None,
            bild_pfade: Vec::new(),
        };
        let codex_argumente = codex_args(&profil, "lies", Path::new("/arbeit/x")).unwrap();
        let ort = tempfile::tempdir().unwrap();
        let codex_home = ort.path().join(".codex");
        std::fs::create_dir_all(&codex_home).unwrap();
        std::fs::write(codex_home.join("auth.json"), "x").unwrap();
        let sandbox = lese_sandbox(
            Path::new("/h/user"),
            Path::new("/arbeit/x"),
            false,
            Path::new("/opt/codex/bin/codex"),
            &codex_home,
            Vec::new(),
        );
        let huelle = super::huelle_bauen(
            &sandbox,
            Path::new("/opt/codex/bin/codex"),
            &codex_argumente,
        )
        .unwrap();
        assert_eq!(huelle.programm, Path::new("/usr/bin/bwrap"));
        let args_txt = texte(&huelle.argumente);
        let sep = args_txt.iter().position(|a| a == "--").unwrap();
        assert!(
            args_txt[..sep].iter().any(|a| a == "--new-session"),
            "CLI shell must isolate terminal session: {args_txt:?}"
        );
        assert!(
            args_txt[..sep]
                .windows(2)
                .any(|w| w[0] == "--seccomp" && w[1] == "3"),
            "CLI shell must apply seccomp filter on fd 3: {args_txt:?}"
        );
        let a = texte(&huelle.argumente);
        let trenner = a.iter().position(|w| w == "--").unwrap();
        let mut erwartet_hinten = vec!["/opt/codex/bin/codex".to_owned()];
        erwartet_hinten.extend(texte(&codex_argumente));
        assert_eq!(a[trenner + 1..].to_vec(), erwartet_hinten);
        // Netz offen, home verdeckt, Arbeitsverzeichnis nur lesend (read-only).
        assert!(a.contains(&"--share-net".to_owned()));
        let fenster = |flag: &str, pfad: &str| {
            a.windows(3)
                .any(|w| w[0] == flag && w[1] == pfad && w[2] == pfad)
        };
        assert!(a.windows(2).any(|w| w[0] == "--tmpfs" && w[1] == "/h/user"));
        assert!(!fenster("--ro-bind", "/arbeit/x"));
        assert!(!fenster("--bind", "/arbeit/x"));
        let ro = a.iter().position(|w| w == "--ro-overlay").unwrap();
        assert_eq!(a[ro + 1], "/arbeit/x");
        assert!(fenster(
            "--ro-bind",
            &codex_home.join("auth.json").to_string_lossy()
        ));
        assert!(!fenster(
            "--bind",
            &codex_home.join("auth.json").to_string_lossy()
        ));
        assert!(!fenster("--bind", &codex_home.to_string_lossy()));
        assert!(fenster("--ro-bind", "/opt/codex/bin/codex"));
        assert!(!fenster("--ro-bind", "/opt/codex/bin"));
        assert!(
            a.windows(2)
                .any(|w| w[0] == "--chdir" && w[1] == "/arbeit/x")
        );
    }

    #[test]
    fn workspace_write_blendet_das_arbeitsverzeichnis_schreibbar_ein() {
        let profil = CodexProfil {
            model: None,
            sandbox: CodexSandbox::WorkspaceWrite,
            resume: None,
            gateway: None,
            befehle_netz: false,
            ohne_shell: false,
            lese_pfade: Vec::new(),
            gesperrte_pfade: Vec::new(),
            effort: None,
            service_tier: None,
            bild_pfade: Vec::new(),
        };
        let codex_argumente = codex_args(&profil, "schreib", Path::new("/arbeit/x")).unwrap();
        let sandbox = lese_sandbox(
            Path::new("/h/user"),
            Path::new("/arbeit/x"),
            true,
            Path::new("/usr/bin/codex"),
            Path::new("/h/user/.codex"),
            Vec::new(),
        );
        let huelle =
            super::huelle_bauen(&sandbox, Path::new("/usr/bin/codex"), &codex_argumente).unwrap();
        let a = texte(&huelle.argumente);
        assert!(
            a.windows(3)
                .any(|w| w[0] == "--bind" && w[1] == "/arbeit/x" && w[2] == "/arbeit/x")
        );
    }

    #[test]
    fn cwd_gleich_home_wird_von_der_sandbox_abgelehnt() {
        let sandbox = lese_sandbox(
            Path::new("/h/user"),
            Path::new("/h/user"),
            false,
            Path::new("/usr/bin/codex"),
            Path::new("/h/user/.codex"),
            Vec::new(),
        );
        let fehler = super::huelle_bauen(&sandbox, Path::new("/usr/bin/codex"), &[]);
        assert!(matches!(fehler, Err(crate::fehler::Fehler::Bedienung(_))));
    }

    #[test]
    fn codex_home_folgt_der_umgebung_sonst_home() {
        assert_eq!(
            codex_home(Path::new("/h/a"), None),
            Path::new("/h/a/.codex")
        );
        assert_eq!(
            codex_home(Path::new("/h/a"), Some(std::ffi::OsStr::new(""))),
            Path::new("/h/a/.codex")
        );
        assert_eq!(
            codex_home(Path::new("/h/a"), Some(std::ffi::OsStr::new("/x/ch"))),
            Path::new("/x/ch")
        );
    }

    #[test]
    fn programm_wird_ueber_path_gesucht_und_kanonisch() {
        let verzeichnis = tempfile::tempdir().unwrap();
        let echt = verzeichnis.path().join("echt");
        std::fs::write(&echt, "x").unwrap();
        std::os::unix::fs::symlink(&echt, verzeichnis.path().join("codex")).unwrap();
        let path = std::env::join_paths([verzeichnis.path()]).unwrap();
        let gefunden = programm_aufloesen(Path::new("codex"), Some(&path)).unwrap();
        assert_eq!(gefunden, std::fs::canonicalize(&echt).unwrap());
        assert!(programm_aufloesen(Path::new("gibts-nicht"), Some(&path)).is_none());
        assert!(programm_aufloesen(&echt, None).is_some());
    }

    #[test]
    fn programm_aufloesen_mit_rueckfall_nutzt_user_bin_nach_path() {
        let basis = tempfile::tempdir().unwrap();
        let path_dir = basis.path().join("path");
        let home = basis.path().join("home");
        let local_bin = home.join(".local/bin");
        let user_bin = home.join("bin");
        let cargo_bin = home.join(".cargo/bin");
        let versions = home.join(".local/share/claude/versions/1.0");
        for dir in [&path_dir, &local_bin, &user_bin, &cargo_bin, &versions] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let path_env = std::env::join_paths([&path_dir]).unwrap();

        // Symlinked binary in ~/.local/bin resolves canonically when missing from PATH.
        let claude_real = versions.join("claude");
        std::fs::write(&claude_real, "#!/bin/sh\n").unwrap();
        std::os::unix::fs::symlink(&claude_real, local_bin.join("claude")).unwrap();
        assert_eq!(
            super::programm_aufloesen_mit_rueckfall(
                Path::new("claude"),
                Some(&path_env),
                Some(&home)
            ),
            Some(std::fs::canonicalize(&claude_real).unwrap())
        );

        // PATH takes precedence over ~/.local/bin.
        let claude_in_path = path_dir.join("claude");
        std::fs::write(&claude_in_path, "#!/bin/sh\n").unwrap();
        assert_eq!(
            super::programm_aufloesen_mit_rueckfall(
                Path::new("claude"),
                Some(&path_env),
                Some(&home)
            ),
            Some(std::fs::canonicalize(&claude_in_path).unwrap())
        );

        // ~/bin and ~/.cargo/bin fallbacks work when missing from PATH.
        let helper_bin = user_bin.join("my-bin-tool");
        std::fs::write(&helper_bin, "#!/bin/sh\n").unwrap();
        assert_eq!(
            super::programm_aufloesen_mit_rueckfall(
                Path::new("my-bin-tool"),
                Some(&path_env),
                Some(&home)
            ),
            Some(std::fs::canonicalize(&helper_bin).unwrap())
        );
        let cargo_tool = cargo_bin.join("my-cargo-tool");
        std::fs::write(&cargo_tool, "#!/bin/sh\n").unwrap();
        assert_eq!(
            super::programm_aufloesen_mit_rueckfall(
                Path::new("my-cargo-tool"),
                Some(&path_env),
                Some(&home)
            ),
            Some(std::fs::canonicalize(&cargo_tool).unwrap())
        );

        // Dangling symlink returns None.
        std::os::unix::fs::symlink(home.join("missing"), local_bin.join("dangling")).unwrap();
        assert!(
            super::programm_aufloesen_mit_rueckfall(
                Path::new("dangling"),
                Some(&path_env),
                Some(&home)
            )
            .is_none()
        );

        // Explicit path with separator does NOT fall back to ~/.local/bin.
        assert!(
            super::programm_aufloesen_mit_rueckfall(
                Path::new("./claude"),
                Some(&path_env),
                Some(&home)
            )
            .is_none()
        );
        assert!(
            super::programm_aufloesen_mit_rueckfall(
                Path::new("/nonexistent/claude"),
                Some(&path_env),
                Some(&home)
            )
            .is_none()
        );

        // home: None does not fall back.
        assert!(
            super::programm_aufloesen_mit_rueckfall(
                Path::new("my-bin-tool"),
                Some(&path_env),
                None
            )
            .is_none()
        );
    }

    fn ereignis(ts: &str, payload: Payload) -> Ereignis {
        Ereignis {
            schema_version: 0,
            run_id: "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            seq: 0,
            ts: ts.to_owned(),
            actor_id: "cli".to_owned(),
            payload,
            prev_hash: "0".to_owned(),
        }
    }

    fn start(ts: &str, backend: &str, session: &str) -> Ereignis {
        ereignis(
            ts,
            Payload::RunStarted(LaufGestartet {
                server: None,
                server_kind: None,
                mcp: None,
                mcp_write: None,
                allow_risk: None,
                skills: None,
                reasoning: None,
                backend: backend.to_owned(),
                session_id: Wert::Bekannt(session.to_owned()),
                model: Wert::Unbekannt,
                cwd: Wert::Unbekannt,
                workcopy_id: None,
                effort: None,
            }),
        )
    }

    fn nutzung(provider: &str, ausgabe: u64) -> Ereignis {
        ereignis(
            "2026-11-11T10:00:01.000Z",
            Payload::Usage(Nutzung {
                input_tokens: Wert::Unbekannt,
                output_tokens: Wert::Unbekannt,
                cache_read_tokens: Wert::Unbekannt,
                cache_write_tokens: Wert::Unbekannt,
                reasoning_tokens: Wert::Unbekannt,
                cost_micro_usd: Wert::Unbekannt,
                models: vec!["unknown".to_owned()],
                provider: provider.to_owned(),
                provider_request_id: Wert::Unbekannt,
                raw: json!({ "output_tokens": ausgabe }),
                duration_ms: None,
            }),
        )
    }

    fn roh(input: u64, cached: u64, output: u64) -> serde_json::Value {
        json!({
            "input_tokens": input,
            "cached_input_tokens": cached,
            "cache_write_input_tokens": 0,
            "output_tokens": output,
            "reasoning_output_tokens": 0
        })
    }

    fn nutzung_mit(provider: &str, raw: serde_json::Value) -> Ereignis {
        let mut e = nutzung(provider, 0);
        if let Payload::Usage(n) = &mut e.payload {
            n.raw = raw;
        }
        e
    }

    #[test]
    fn hoechster_stand_ist_komponentenweise_nicht_zeitlich() {
        // Reihenfolge ist egal; der groesste Stand gewinnt.
        let staende = vec![roh(300, 10, 30), roh(100, 5, 10), roh(200, 8, 20)];
        assert_eq!(hoechster_stand(staende), Some(roh(300, 10, 30)));
        // Gleichstaende sind kein Konflikt.
        assert_eq!(
            hoechster_stand(vec![roh(5, 1, 1), roh(5, 1, 1)]),
            Some(roh(5, 1, 1))
        );
    }

    #[test]
    fn unvergleichbare_staende_ergeben_none() {
        // Einer ist beim Input groesser, der andere beim Output.
        assert_eq!(
            hoechster_stand(vec![roh(300, 0, 10), roh(100, 0, 30)]),
            None
        );
        assert_eq!(hoechster_stand(Vec::new()), None);
    }

    #[test]
    fn staende_stammen_nur_von_passenden_codex_laeufen() {
        let ereignisse = vec![
            start("2026-11-11T10:00:00.000Z", "codex", "t1"),
            nutzung_mit("openai", roh(5, 1, 1)),
            nutzung_mit("openai", roh(9, 2, 2)),
        ];
        assert_eq!(staende_aus_ereignissen(&ereignisse, "t1").len(), 2);
        assert!(staende_aus_ereignissen(&ereignisse, "t2").is_empty());
        let claude = vec![
            start("2026-11-11T10:00:00.000Z", "claude", "t1"),
            nutzung("anthropic", 5),
        ];
        assert!(staende_aus_ereignissen(&claude, "t1").is_empty());
        let fremd = vec![
            start("2026-11-11T10:00:00.000Z", "codex", "t1"),
            nutzung("anthropic", 5),
        ];
        assert!(staende_aus_ereignissen(&fremd, "t1").is_empty());
    }

    #[test]
    fn usage_stand_nimmt_ueber_mehrere_laeufe_den_hoechsten_auch_wenn_er_frueher_liegt() {
        use kalnor_ledger::{EventStore, SqliteLedger};
        use kalnor_protocol::{NeuesEreignis, RunId};

        let verzeichnis = tempfile::tempdir().unwrap();
        let speicher = SqliteLedger::oeffnen(verzeichnis.path().join("l.sqlite")).unwrap();
        let schreibe = |run_id: &RunId, ts: &str, stand: serde_json::Value| {
            for payload in [
                start(ts, "codex", "t1").payload,
                nutzung_mit("openai", stand).payload,
            ] {
                speicher
                    .anhaengen(
                        run_id,
                        &NeuesEreignis {
                            schema_version: 0,
                            ts: ts.to_owned(),
                            actor_id: "cli".to_owned(),
                            payload,
                        },
                    )
                    .unwrap();
            }
        };
        // Der spaetere Lauf hat den kleineren Stand (z. B. Import-Altlast).
        schreibe(
            &RunId::neu().unwrap(),
            "2026-11-11T10:00:00.000Z",
            roh(200, 10, 20),
        );
        schreibe(
            &RunId::neu().unwrap(),
            "2026-11-11T12:00:00.000Z",
            roh(100, 5, 10),
        );

        assert_eq!(super::usage_stand(&speicher, "t1"), Some(roh(200, 10, 20)));
        assert_eq!(super::usage_stand(&speicher, "anderer"), None);
    }

    #[test]
    fn verbotene_pfade_enthalten_datenverzeichnis_und_umgebung() {
        let pfade = verbotene_pfade(
            Path::new("/d/kalnor"),
            Some(std::ffi::OsStr::new("/a/geheim::/b/zwei")),
        )
        .unwrap();
        assert_eq!(
            pfade,
            vec![
                Path::new("/d/kalnor"),
                Path::new("/a/geheim"),
                Path::new("/b/zwei")
            ]
        );
        let nur_daten = verbotene_pfade(Path::new("/d/kalnor"), None).unwrap();
        assert_eq!(nur_daten, vec![Path::new("/d/kalnor")]);
        assert!(verbotene_pfade(Path::new("/d"), Some(std::ffi::OsStr::new("relativ"))).is_err());
    }

    #[test]
    fn verbotene_pfade_machen_relative_datenverzeichnisse_absolut() {
        let pfade = verbotene_pfade(Path::new("rel/daten"), None).unwrap();
        assert!(pfade[0].is_absolute());
        assert!(pfade[0].ends_with("rel/daten"));
    }

    #[test]
    fn verbotene_pfade_erscheinen_nicht_in_den_bwrap_argumenten_und_kollisionen_scheitern() {
        // Datenverzeichnis liegt im Arbeitsverzeichnis: kein Fehler, es wird ausgeblendet
        // (hier nicht vorhanden, also ohne Maske; die echte Maske pruefen die bwrap-Tests).
        let sandbox = lese_sandbox(
            Path::new("/h/user"),
            Path::new("/arbeit/x"),
            false,
            Path::new("/usr/bin/codex"),
            Path::new("/h/user/.codex"),
            vec![Path::new("/arbeit/x/daten").to_path_buf()],
        );
        assert!(super::huelle_bauen(&sandbox, Path::new("/usr/bin/codex"), &[]).is_ok());
        // Das Arbeitsverzeichnis im Datenordner bleibt ein Konflikt -> Fehler.
        let sandbox = lese_sandbox(
            Path::new("/h/user"),
            Path::new("/arbeit/daten/x"),
            false,
            Path::new("/usr/bin/codex"),
            Path::new("/h/user/.codex"),
            vec![Path::new("/arbeit/daten").to_path_buf()],
        );
        assert!(super::huelle_bauen(&sandbox, Path::new("/usr/bin/codex"), &[]).is_err());
        // Daneben ist es in Ordnung und wird nicht eingeblendet.
        let sandbox = lese_sandbox(
            Path::new("/h/user"),
            Path::new("/arbeit/x"),
            false,
            Path::new("/usr/bin/codex"),
            Path::new("/h/user/.codex"),
            vec![Path::new("/arbeit/daten").to_path_buf()],
        );
        let huelle = super::huelle_bauen(&sandbox, Path::new("/usr/bin/codex"), &[]).unwrap();
        assert!(!texte(&huelle.argumente).contains(&"/arbeit/daten".to_owned()));
    }

    fn datei(pfad: &Path, modus: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(pfad, "x").unwrap();
        std::fs::set_permissions(pfad, std::fs::Permissions::from_mode(modus)).unwrap();
    }

    /// Standalone-Paket: nur `codex` und normale `codex-*`-Dateien kommen hinein; Fremdes,
    /// Symlinks und Unterordner nicht, nie der Ordner selbst.
    #[test]
    fn standalone_paket_bindet_nur_datei_und_codex_geschwister() {
        let ort = tempfile::tempdir().unwrap();
        let bin = std::fs::canonicalize(ort.path()).unwrap().join("bin");
        std::fs::create_dir(&bin).unwrap();
        for n in [
            "codex",
            "codex-code-mode-host",
            "codex-exec-server",
            "anderes",
        ] {
            datei(&bin.join(n), 0o755);
        }
        datei(&bin.join("codex-offen"), 0o777);
        std::os::unix::fs::symlink("/usr/bin/true", bin.join("codex-link")).unwrap();
        std::fs::create_dir(bin.join("codex-ordner")).unwrap();
        let sandbox = lese_sandbox(
            Path::new("/h/user"),
            Path::new("/arbeit/x"),
            false,
            &bin.join("codex"),
            Path::new("/h/user/.codex"),
            Vec::new(),
        );
        assert_eq!(
            sandbox.nur_lesen,
            vec![
                bin.join("codex"),
                bin.join("codex-code-mode-host"),
                bin.join("codex-exec-server")
            ]
        );
        let huelle = super::huelle_bauen(&sandbox, &bin.join("codex"), &[]).unwrap();
        let text = texte(&huelle.argumente);
        assert!(
            !text.contains(&bin.display().to_string()),
            "Ordner nie gebunden"
        );
        assert!(text.contains(&bin.join("codex-exec-server").display().to_string()));
        assert!(
            !text
                .iter()
                .any(|a| a.ends_with("anderes") || a.ends_with("codex-offen"))
        );
    }

    /// Programm direkt in `/tmp` wird abgelehnt, in `/run/user/<uid>` nur als Datei gebunden; ein eigener Unterordner und `auth.json` als Symlink ebenso.
    #[test]
    fn huelle_pfade_lehnen_tmp_run_user_und_auth_symlink_ab() {
        use super::{PfadFehler, huelle_pfade_pruefen};
        let heim = tempfile::tempdir().unwrap();
        let codex_home = heim.path().join(".codex");
        std::fs::create_dir(&codex_home).unwrap();
        let pid = std::process::id();
        let tmp = std::env::temp_dir().join(format!("kalnor-codex-test-{pid}"));
        datei(&tmp, 0o755);
        let uid = rustix::process::geteuid().as_raw();
        let run = std::path::PathBuf::from(format!("/run/user/{uid}/kalnor-codex-test-{pid}"));
        let run_da = run.parent().is_some_and(Path::is_dir);
        if run_da {
            datei(&run, 0o755);
        }
        let ergebnis_tmp = huelle_pfade_pruefen(&tmp, &codex_home);
        let ergebnis_run = run_da.then(|| huelle_pfade_pruefen(&run, &codex_home));
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(&run);
        assert_eq!(ergebnis_tmp, Err(PfadFehler::Unsicher));
        // `/run/user/<uid>` ist 0700 und eigen: die Kette ist sicher, aber der Ordner wird nie
        // gebunden (nur die Datei), also kommen die Sockets des Benutzers nicht hinein.
        if let Some(r) = ergebnis_run {
            assert_eq!(r, Ok(codex_home.clone()));
            let sandbox = lese_sandbox(
                Path::new("/h/user"),
                Path::new("/arbeit/x"),
                false,
                &run,
                &codex_home,
                Vec::new(),
            );
            let huelle = super::huelle_bauen(&sandbox, &run, &[]).unwrap();
            let text = texte(&huelle.argumente);
            assert!(text.contains(&run.display().to_string()));
            assert!(!text.contains(&format!("/run/user/{uid}")));
        }
        // Eigener Unterordner unter /tmp: ok; auth.json als Symlink: abgelehnt.
        let prog = std::fs::canonicalize(heim.path()).unwrap().join("codex");
        datei(&prog, 0o755);
        assert_eq!(
            huelle_pfade_pruefen(&prog, &codex_home),
            Ok(codex_home.clone())
        );
        datei(&heim.path().join("fremd.json"), 0o600);
        std::os::unix::fs::symlink(heim.path().join("fremd.json"), codex_home.join("auth.json"))
            .unwrap();
        assert_eq!(
            huelle_pfade_pruefen(&prog, &codex_home),
            Err(PfadFehler::Unsicher)
        );
    }
}
