//! Antigravity-spezifische Hilfen der CLI: Programmpfad, ephemere Laufzeitdateien,
//! D-Bus-Secret-Service-Proxy und Lese-Sandbox (`bwrap`).

use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kalnor_protocol::RunId;
use kalnor_runner::{
    AgyProfil, AgyStufe, GatewayEintrag, Huelle, agy_args, agy_mcp_config_leer, agy_settings_json,
};
use kalnor_sandbox::LeseSandbox;

use crate::codex::{BWRAP, huelle_quellen_pruefen, verbotene_pfade};
pub use crate::codex::{kette_sicher, programm_aufloesen};
use crate::einstellungen::{fremd, sonde, uebersicht};
use crate::fehler::Fehler;
use crate::geheimnis_proxy::GeheimnisProxy;
use crate::huelle::Projektion;
use crate::zugriff::Stufe;

/// D-Bus-Zielpfad des isolierten Secret-Service-Sockets in der Sandbox.
pub const AGY_BUS_ZIEL: &str = "/tmp/agy-bus";

/// `DBUS_SESSION_BUS_ADDRESS`-Wert fuer `agy` in der Sandbox.
pub const AGY_DBUS_ADRESSE: &str = "unix:path=/tmp/agy-bus";

/// Standardprogramm im Test-Binary der Bibliothek: ein Pfad ohne Programm. Ein Unit-Test, der
/// `KALNOR_AGY_BIN` nicht setzt, startet so nie das echte `agy` aus dem `PATH` (Netz,
/// Anmeldung des Nutzers). Integrationstests setzen die Variable je Kindprozess selbst.
#[cfg(test)]
const STANDARD_AGY: &str = "/nonexistent/kalnor-kein-echtes-agy";
#[cfg(not(test))]
const STANDARD_AGY: &str = "agy";

/// Pfad zum `agy`-Programm; `KALNOR_AGY_BIN` ersetzt nur diesen Pfad.
#[must_use]
pub fn agy_programm() -> PathBuf {
    std::env::var_os("KALNOR_AGY_BIN")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(STANDARD_AGY))
}

/// Bildet die Zugriffsstufe von `kalnor` auf [`AgyStufe`] ab.
#[must_use]
pub fn agy_stufe(stufe: Stufe) -> AgyStufe {
    match stufe {
        Stufe::Kein => AgyStufe::Kein,
        Stufe::Lesen => AgyStufe::Lesen,
        Stufe::Schreiben => AgyStufe::Schreiben,
        Stufe::Ausfuehren => AgyStufe::Ausfuehren,
    }
}

/// Ablage der `agy`-Sitzungen (`~/.gemini/antigravity-cli/conversations` in der Huelle):
/// ein eigener Ordner je Projekt im Datenordner (Schluessel: SHA-256 des kanonischen Pfads),
/// nie der echte `~/.gemini/antigravity-cli`-Ordner.
///
/// # Errors
///
/// Gibt [`Fehler::Io`] zurück, wenn der Sitzungsordner nicht angelegt werden kann.
pub fn agy_sitzungsablage(daten_wurzel: &Path, cwd: &Path) -> Result<PathBuf, Fehler> {
    use sha2::{Digest as _, Sha256};
    let kanonisch = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let schluessel: String = Sha256::digest(kanonisch.as_os_str().as_encoded_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let ordner = daten_wurzel.join("agy-sessions").join(schluessel);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&ordner)
        .map_err(Fehler::Io)?;
    Ok(ordner)
}

/// RAII-Guard fuer die Laufzeit-Ressourcen eines `agy`-Laufs: haelt den isolierten
/// D-Bus-Secret-Service-Proxy und den `0o700`-Runtime-Ordner mit ephemerer
/// `settings.json` und `mcp_config.json` und raeumt beim `Drop` auf.
pub struct AgyLaufLaufzeit {
    proxy: GeheimnisProxy,
    ordner: PathBuf,
    settings_pfad: PathBuf,
    mcp_config_pfad: PathBuf,
}

impl AgyLaufLaufzeit {
    /// Legt den `0o700`-Runtime-Ordner unter `crate::broker::runtime_basis()` an, schreibt
    /// `settings.json` und `mcp_config.json` (`0o600`, `create_new`, `O_NOFOLLOW`) und bindet
    /// einen bereits gestarteten `GeheimnisProxy`.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn die Runtime-Basis nicht ermittelt oder der Ordner
    /// bzw. die Konfigurationsdateien nicht sicher angelegt werden können.
    pub fn anlegen_mit_proxy(
        run_id: &RunId,
        stufe: AgyStufe,
        gateway: Option<&GatewayEintrag>,
        proxy: GeheimnisProxy,
    ) -> Result<Self, Fehler> {
        let basis = crate::broker::runtime_basis()?;
        Self::anlegen_in(&basis, run_id, stufe, gateway, proxy)
    }

    /// Wie [`Self::anlegen_mit_proxy`], aber mit explizitem Basisordner.
    ///
    /// # Errors
    ///
    /// Gibt [`Fehler::Bedienung`] zurück, wenn `basis` hinter einem Symlink liegt, oder
    /// [`Fehler::Io`] bei Ordner- bzw. Dateifehlern.
    pub fn anlegen_in(
        basis: &Path,
        run_id: &RunId,
        stufe: AgyStufe,
        gateway: Option<&GatewayEintrag>,
        proxy: GeheimnisProxy,
    ) -> Result<Self, Fehler> {
        let basis_abs = std::path::absolute(basis).map_err(Fehler::Io)?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&basis_abs)
            .map_err(Fehler::Io)?;
        let basis_kanon = std::fs::canonicalize(&basis_abs).map_err(Fehler::Io)?;
        if basis_kanon != basis_abs {
            return Err(Fehler::Bedienung(format!(
                "run: agy runtime directory is or sits behind a symlink: {}",
                basis_abs.display()
            )));
        }
        let basis_fd = rustix::fs::openat(
            rustix::fs::CWD,
            &basis_abs,
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(|f| Fehler::Io(std::io::Error::from(f)))?;
        let st = rustix::fs::fstat(&basis_fd).map_err(|f| Fehler::Io(std::io::Error::from(f)))?;
        if st.st_uid != rustix::process::getuid().as_raw() || st.st_mode & 0o777 != 0o700 {
            return Err(Fehler::Bedienung(format!(
                "run: agy runtime directory is not owned by current UID or not mode 0700: {}",
                basis_abs.display()
            )));
        }
        let ordner_name = format!("agy_{}", run_id.as_str());
        rustix::fs::mkdirat(
            &basis_fd,
            ordner_name.as_str(),
            rustix::fs::Mode::from_raw_mode(0o700),
        )
        .map_err(|f| Fehler::Io(std::io::Error::from(f)))?;
        let ordner_fd = rustix::fs::openat(
            &basis_fd,
            ordner_name.as_str(),
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(|f| Fehler::Io(std::io::Error::from(f)))?;
        rustix::fs::fchmod(&ordner_fd, rustix::fs::Mode::from_raw_mode(0o700))
            .map_err(|f| Fehler::Io(std::io::Error::from(f)))?;
        let ordner = basis_kanon.join(&ordner_name);

        let settings_pfad = ordner.join("settings.json");
        let mcp_config_pfad = ordner.join("mcp_config.json");
        let wache = Self {
            proxy,
            ordner,
            settings_pfad,
            mcp_config_pfad,
        };

        let settings_inhalt = match gateway {
            Some(g) => g.agy_settings(stufe, true),
            None => agy_settings_json(stufe, false, true),
        };
        let mcp_inhalt = match gateway {
            Some(g) => g.mcp_config_agy(),
            None => agy_mcp_config_leer(),
        };
        schreibe_datei_0600(&wache.settings_pfad, &settings_inhalt)?;
        schreibe_datei_0600(&wache.mcp_config_pfad, &mcp_inhalt)?;
        Ok(wache)
    }

    /// Absoluter Host-Pfad der ephemeren `settings.json` (in `bwrap` unter demselben Pfad
    /// eingebunden, damit Host-Policy-Pruefung und Kindprozess dieselbe Datei lesen).
    #[must_use]
    pub fn settings_pfad(&self) -> &Path {
        &self.settings_pfad
    }

    /// Absoluter Host-Pfad der ephemeren `mcp_config.json`.
    #[must_use]
    pub fn mcp_config_pfad(&self) -> &Path {
        &self.mcp_config_pfad
    }

    /// Absoluter Host-Pfad des isolierten D-Bus-Sockets.
    #[must_use]
    pub fn socket_pfad(&self) -> &Path {
        self.proxy.socket_pfad()
    }

    /// `DBUS_SESSION_BUS_ADDRESS` fuer den Kindprozess in der Sandbox.
    #[must_use]
    pub fn dbus_adresse(&self) -> &'static str {
        AGY_DBUS_ADRESSE
    }
}

impl Drop for AgyLaufLaufzeit {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.ordner);
    }
}

fn schreibe_datei_0600(pfad: &Path, inhalt: &str) -> Result<(), Fehler> {
    use std::io::Write as _;
    let mut datei = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(pfad)
        .map_err(Fehler::Io)?;
    datei.write_all(inhalt.as_bytes()).map_err(Fehler::Io)?;
    datei.sync_all().map_err(Fehler::Io)?;
    Ok(())
}

/// Baut die Lese-Sandbox fuer `agy`:
/// - `home` ist durch tmpfs verdeckt (globales `~/.gemini/antigravity-cli/settings.json` bleibt unsichtbar).
/// - `programm` (ausser unter `/usr`) und `settings_pfad` werden exakt am Host-Pfad `--ro-bind`et.
/// - `mcp_config_pfad` wird per `--ro-bind` nach `$HOME/.gemini/config/mcp_config.json` abgebildet.
/// - `socket_pfad` wird per `--ro-bind` nach `/tmp/agy-bus` abgebildet.
/// - `ablage` wird per `--bind` nach `$HOME/.gemini/antigravity-cli/conversations` abgebildet.
/// - `netz` ist offen (Abo-API von Google; Befehle laufen in `agy`s Terminal-Sandbox).
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn lese_sandbox(
    home: &Path,
    cwd: &Path,
    programm: &Path,
    ablage: &Path,
    settings_pfad: &Path,
    mcp_config_pfad: &Path,
    socket_pfad: &Path,
    verboten: Vec<PathBuf>,
) -> LeseSandbox {
    let mut nur_lesen = Vec::new();
    if !programm.starts_with("/usr") {
        nur_lesen.push(programm.to_path_buf());
    }
    nur_lesen.push(settings_pfad.to_path_buf());
    LeseSandbox {
        home: home.to_path_buf(),
        arbeitsverzeichnis: cwd.to_path_buf(),
        arbeitsverzeichnis_schreibbar: false,
        nur_lesen,
        lesen_schreiben: Vec::new(),
        verboten,
        netz: true,
        overlay_oben: None,
        overlay_arbeit: None,
        etc_schmal: false,
        arbeitsverzeichnis_leer: false,
        toolchain: Vec::new(),
        abbildungen: vec![(
            ablage.to_path_buf(),
            home.join(".gemini")
                .join("antigravity-cli")
                .join("conversations"),
        )],
        abbildungen_ro: vec![
            (
                mcp_config_pfad.to_path_buf(),
                home.join(".gemini").join("config").join("mcp_config.json"),
            ),
            (socket_pfad.to_path_buf(), PathBuf::from(AGY_BUS_ZIEL)),
        ],
        arbeitsverzeichnis_quelle: None,
        arbeitsverzeichnis_ro: Vec::new(),
        ausblenden: Vec::new(),
    }
}

fn home_verzeichnis() -> Result<PathBuf, Fehler> {
    std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Fehler::Bedienung("run: HOME is not set".to_owned()))
}

/// Baut die `agy`-Huelle samt `AgyProfil` und `AgyLaufLaufzeit` (mit Host-Keyring-Preflight im
/// Produktivbetrieb, bzw. synthetischem leerem Store in Unit-Tests).
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn der Geheimnis-Proxy, die Laufzeitdateien oder die
/// `bwrap`-Hülle nicht erstellt werden können.
#[allow(clippy::too_many_arguments)]
pub fn huelle_fuer_lauf(
    run_id: &RunId,
    stufe: Stufe,
    model: Option<String>,
    effort: Option<String>,
    agent: Option<String>,
    conversation: Option<String>,
    stream_input: bool,
    prompt: &str,
    cwd: &Path,
    programm: &Path,
    gateway: Option<&GatewayEintrag>,
    projektion: &Projektion,
    daten_wurzel: &Path,
    bild_ordner: Option<&Path>,
    egress_bridge: Option<&crate::huelle::EgressBridgeSpec>,
    lese_ordner: &[crate::huelle::LeseOrdner],
) -> Result<(Huelle, AgyProfil, AgyLaufLaufzeit), Fehler> {
    let proxy = if cfg!(test) {
        GeheimnisProxy::starten_mit_store(Vec::new())?
    } else {
        GeheimnisProxy::starten_fuer_agy()?
    };
    huelle_fuer_lauf_mit_proxy(
        run_id,
        stufe,
        model,
        effort,
        agent,
        conversation,
        stream_input,
        prompt,
        cwd,
        programm,
        gateway,
        projektion,
        daten_wurzel,
        bild_ordner,
        egress_bridge,
        lese_ordner,
        proxy,
    )
}

#[allow(clippy::too_many_arguments)]
fn huelle_fuer_lauf_mit_proxy(
    run_id: &RunId,
    stufe: Stufe,
    model: Option<String>,
    effort: Option<String>,
    agent: Option<String>,
    conversation: Option<String>,
    stream_input: bool,
    prompt: &str,
    cwd: &Path,
    programm: &Path,
    gateway: Option<&GatewayEintrag>,
    projektion: &Projektion,
    daten_wurzel: &Path,
    bild_ordner: Option<&Path>,
    egress_bridge: Option<&crate::huelle::EgressBridgeSpec>,
    lese_ordner: &[crate::huelle::LeseOrdner],
    proxy: GeheimnisProxy,
) -> Result<(Huelle, AgyProfil, AgyLaufLaufzeit), Fehler> {
    if !Path::new(BWRAP).is_file() {
        return Err(Fehler::Bedienung(format!(
            "run: agy runs in a sandbox wrapper and requires {BWRAP}, which is missing"
        )));
    }
    if !kette_sicher(programm) {
        return Err(Fehler::Bedienung(format!(
            "run: path chain of {} is not safe (symlink, owned by another user, or writable, e.g. directly under /tmp or /run/user)",
            programm.display()
        )));
    }
    let home = home_verzeichnis()?;
    let verboten = verbotene_pfade(
        &crate::konfig::daten_verzeichnis()?,
        std::env::var_os("KALNOR_READ_FORBIDDEN").as_deref(),
    )?;
    let laufzeit = AgyLaufLaufzeit::anlegen_mit_proxy(run_id, agy_stufe(stufe), gateway, proxy)?;
    let ablage = agy_sitzungsablage(daten_wurzel, cwd)?;
    let mut sandbox = lese_sandbox(
        &home,
        cwd,
        programm,
        &ablage,
        laufzeit.settings_pfad(),
        laufzeit.mcp_config_pfad(),
        laufzeit.socket_pfad(),
        verboten,
    );
    sandbox.nur_lesen.extend(crate::huelle::extra_lesen()?);
    if let Some(ordner) = bild_ordner {
        sandbox.nur_lesen.push(ordner.to_path_buf());
    }
    if stufe == Stufe::Ausfuehren {
        sandbox.toolchain = crate::konfig::toolchain_pfade()?;
    }
    crate::huelle::gateway_einblenden(&mut sandbox, gateway);
    projektion.anwenden(&mut sandbox);
    crate::huelle::egress_bridge_anwenden(&mut sandbox, egress_bridge);
    crate::huelle::lese_ordner_anwenden(&mut sandbox, lese_ordner, cwd)?;
    huelle_quellen_pruefen(&mut sandbox)?;
    let profil = AgyProfil {
        stufe: agy_stufe(stufe),
        model,
        effort,
        agent,
        conversation,
        settings_pfad: laufzeit.settings_pfad().to_path_buf(),
        sandbox: true,
        stream_input,
        gateway: gateway.cloned(),
        lese_ordner: lese_ordner.iter().map(|o| o.pfad.clone()).collect(),
    };
    let argumente = agy_args(&profil, prompt)?;
    let huelle =
        crate::huelle::huelle_bauen_mit_egress(&sandbox, programm, &argumente, egress_bridge)?;
    Ok((huelle, profil, laufzeit))
}

/// Standard-Modell-ID fuer `agy`.
pub const AGY_STANDARD_MODELL: &str = "gemini-pro-orchestrator-neon";

const AGY_MODELLE_TTL: Duration = Duration::from_secs(60);
const AGY_DISK_CACHE_DATEI: &str = "agy-models-cache.json";
const AGY_DISK_CACHE_TTL_SECS: u64 = 15 * 60;

/// Gruppiertes `agy`-Modell (Basis-ID samt optionaler Effort-Varianten `(stufe, slug)`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgyModellGruppe {
    /// Basis-Modell-ID ohne Effort-Suffix.
    pub id: String,
    /// Anzeigename des Modells.
    pub name: String,
    /// Ob es sich um das Standardmodell handelt.
    pub standard: bool,
    /// Ob das Modell Bildeingaben unterstützt.
    pub vision: bool,
    /// Verfügbare Effort-Stufen dieser Modellgruppe.
    pub effort_levels: Vec<String>,
    /// Optionale voreingestellte Effort-Stufe.
    pub effort_default: Option<String>,
    /// Zugeordnete Varianten als `(stufe, slug)`-Paare.
    pub varianten: Vec<(String, String)>,
}

type AgyModelleCache = Option<(Instant, PathBuf, Vec<AgyModellGruppe>)>;

fn agy_modelle_cache() -> &'static Mutex<AgyModelleCache> {
    static CACHE: Mutex<AgyModelleCache> = Mutex::new(None);
    &CACHE
}

fn agy_modell_vision(slug: &str) -> bool {
    let klein = slug.trim().to_ascii_lowercase();
    klein.starts_with("gemini-") || klein.starts_with("claude-")
}

fn agy_slug_gueltig(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 128
        && !slug.starts_with('-')
        && slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.' | '_'))
        && (slug.contains('-') || slug.contains('.'))
}

fn agy_basis_und_effort<'a>(
    slug: &'a str,
    label: &'a str,
) -> Option<(&'a str, &'static str, String)> {
    const SUFFIXE: [(&str, &str, &str); 5] = [
        ("-low", "low", "(low)"),
        ("-medium", "medium", "(medium)"),
        ("-high", "high", "(high)"),
        ("-xhigh", "xhigh", "(xhigh)"),
        ("-max", "max", "(max)"),
    ];
    let label_trim = label.trim_end();
    let label_klein = label_trim.to_ascii_lowercase();
    for (slug_suffix, stufe, label_suffix) in SUFFIXE {
        if let Some(basis_slug) = slug.strip_suffix(slug_suffix)
            && !basis_slug.is_empty()
            && label_klein.ends_with(label_suffix)
        {
            let rest_len = label_trim.len() - label_suffix.len();
            let basis_label = label_trim[..rest_len].trim_end();
            if !basis_label.is_empty() {
                return Some((basis_slug, stufe, basis_label.to_owned()));
            }
        }
    }
    None
}

fn agy_standard_variante(varianten: &[(String, String)]) -> Option<&(String, String)> {
    varianten
        .iter()
        .find(|(s, _)| s == "medium")
        .or_else(|| varianten.iter().find(|(s, _)| s == "high"))
        .or_else(|| varianten.first())
}

/// Gruppiert rohe `(slug, label)`-Paare von `agy models` nach Basismodell + Effort-Stufe.
#[must_use]
pub fn agy_modelle_gruppieren(roh: Vec<(String, String)>) -> Vec<AgyModellGruppe> {
    let mut modelle: Vec<AgyModellGruppe> = Vec::new();
    for (slug, label) in roh {
        if let Some((basis_id, stufe, basis_label)) = agy_basis_und_effort(&slug, &label) {
            if let Some(vorhanden) = modelle.iter_mut().find(|m| m.id == basis_id) {
                if !vorhanden.varianten.iter().any(|(s, _)| s == stufe) {
                    vorhanden.varianten.push((stufe.to_owned(), slug));
                }
            } else {
                modelle.push(AgyModellGruppe {
                    id: basis_id.to_owned(),
                    name: basis_label,
                    standard: basis_id == AGY_STANDARD_MODELL,
                    vision: agy_modell_vision(basis_id),
                    effort_levels: Vec::new(),
                    effort_default: None,
                    varianten: vec![(stufe.to_owned(), slug)],
                });
            }
        } else if !modelle.iter().any(|m| m.id == slug) {
            modelle.push(AgyModellGruppe {
                id: slug.clone(),
                name: label,
                standard: slug == AGY_STANDARD_MODELL,
                vision: agy_modell_vision(&slug),
                effort_levels: crate::effort::STUFEN
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect(),
                effort_default: None,
                varianten: Vec::new(),
            });
        }
    }
    for modell in &mut modelle {
        if !modell.varianten.is_empty() {
            let stufen: Vec<String> = crate::effort::STUFEN
                .iter()
                .filter(|stufe| modell.varianten.iter().any(|(s, _)| s == *stufe))
                .map(|s| (*s).to_owned())
                .collect();
            modell.effort_levels = stufen;
            modell.effort_default =
                agy_standard_variante(&modell.varianten).map(|(stufe, _)| stufe.clone());
        }
    }
    if !modelle.is_empty() && !modelle.iter().any(|m| m.standard) {
        modelle[0].standard = true;
    }
    modelle
}

/// Parst die Ausgabe von `agy models` in gruppierte Modelle.
#[must_use]
pub fn agy_modelle_aus_ausgabe(ausgabe: &str) -> Vec<AgyModellGruppe> {
    let mut roh: Vec<(String, String)> = Vec::new();
    for zeile in ausgabe.lines() {
        let segment = zeile
            .trim_end_matches('\r')
            .rsplit('\r')
            .next()
            .unwrap_or("");
        let sauber = fremd::bereinigen(&segment.replace('\t', " "));
        let trimmed = sauber.trim();
        let Some((slug, rest)) = trimmed.split_once(|c: char| c.is_ascii_whitespace()) else {
            continue;
        };
        if !agy_slug_gueltig(slug) {
            continue;
        }
        let label = rest.trim();
        if label.is_empty() || roh.iter().any(|(s, _)| s == slug) {
            continue;
        }
        roh.push((slug.to_owned(), label.to_owned()));
    }
    agy_modelle_gruppieren(roh)
}

/// Statische Rueckfall-Liste fuer `agy`, falls die Sonde nicht verfuegbar ist oder im Test laeuft.
#[must_use]
pub fn agy_fallback_modelle() -> Vec<AgyModellGruppe> {
    const FALLBACK: [(&str, &str); 27] = [
        ("gemini-pro-orchestrator-neon", "Orchestrator (Neon)"),
        ("gemini-pro-orchestrator", "Orchestrator (Carbon)"),
        ("gemini-pro-orchestrator-argon", "Orchestrator (Argon)"),
        ("gemini-4-neon-low", "Gemini 4 Neon (Low)"),
        ("gemini-4-neon-medium", "Gemini 4 Neon (Medium)"),
        ("gemini-4-neon-high", "Gemini 4 Neon (High)"),
        ("gemini-4-neon-xhigh", "Gemini 4 Neon (XHigh)"),
        ("gemini-4-carbon-low", "Gemini 4 Carbon (Low)"),
        ("gemini-4-carbon-medium", "Gemini 4 Carbon (Medium)"),
        ("gemini-4-carbon-high", "Gemini 4 Carbon (High)"),
        ("gemini-4-argon-low", "Gemini 4 Argon (Low)"),
        ("gemini-4-argon-medium", "Gemini 4 Argon (Medium)"),
        ("gemini-4-argon-high", "Gemini 4 Argon (High)"),
        ("gemini-4-hydrogen-low", "Gemini 4 Hydrogen (Low)"),
        ("gemini-4-hydrogen-medium", "Gemini 4 Hydrogen (Medium)"),
        ("gemini-4-hydrogen-high", "Gemini 4 Hydrogen (High)"),
        ("gemini-4-hydrogen-xhigh", "Gemini 4 Hydrogen (XHigh)"),
        ("gemini-3.8-flash-low", "Gemini 3.8 Flash (Low)"),
        ("gemini-3.8-flash-medium", "Gemini 3.8 Flash (Medium)"),
        ("gemini-3.8-flash-high", "Gemini 3.8 Flash (High)"),
        ("claude-opus-5-5-low", "Claude Opus 5.5 (Low)"),
        ("claude-opus-5-5-medium", "Claude Opus 5.5 (Medium)"),
        ("claude-opus-5-5-high", "Claude Opus 5.5 (High)"),
        ("claude-sonnet-5-5-low", "Claude Sonnet 5.5 (Low)"),
        ("claude-sonnet-5-5-medium", "Claude Sonnet 5.5 (Medium)"),
        ("claude-sonnet-5-5-high", "Claude Sonnet 5.5 (High)"),
        ("gpt-oss-120b-medium", "GPT OSS 120B (Medium)"),
    ];
    let roh = FALLBACK
        .into_iter()
        .map(|(id, label)| (id.to_owned(), label.to_owned()))
        .collect();
    agy_modelle_gruppieren(roh)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct AgyDiskCache {
    bin_pfad: String,
    bin_mtime_secs: u64,
    gespeichert_unix: u64,
    gruppen: Vec<AgyModellGruppe>,
}

static AGY_REFRESH_LAEUFT: AtomicBool = AtomicBool::new(false);

struct RefreshWache;

impl Drop for RefreshWache {
    fn drop(&mut self) {
        AGY_REFRESH_LAEUFT.store(false, Ordering::Release);
    }
}

fn jetzt_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn bin_mtime_secs(pfad: &Path) -> u64 {
    std::fs::metadata(pfad)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

fn disk_cache_lesen_in(
    daten: &Path,
    pfad: &Path,
    jetzt_unix: u64,
) -> Option<(Vec<AgyModellGruppe>, bool)> {
    let datei = daten.join(AGY_DISK_CACHE_DATEI);
    let meta = std::fs::symlink_metadata(&datei).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&datei).ok()?;
    let eintrag: AgyDiskCache = serde_json::from_str(&text).ok()?;
    if eintrag.bin_pfad != pfad.display().to_string()
        || eintrag.bin_mtime_secs != bin_mtime_secs(pfad)
        || eintrag.gruppen.is_empty()
    {
        return None;
    }
    let frisch = jetzt_unix.saturating_sub(eintrag.gespeichert_unix) < AGY_DISK_CACHE_TTL_SECS;
    Some((eintrag.gruppen, frisch))
}

fn disk_cache_schreiben_in(
    daten: &Path,
    pfad: &Path,
    gruppen: &[AgyModellGruppe],
    jetzt_unix: u64,
) {
    use std::io::Write as _;
    if gruppen.is_empty() {
        return;
    }
    let eintrag = AgyDiskCache {
        bin_pfad: pfad.display().to_string(),
        bin_mtime_secs: bin_mtime_secs(pfad),
        gespeichert_unix: jetzt_unix,
        gruppen: gruppen.to_vec(),
    };
    let Ok(json) = serde_json::to_vec(&eintrag) else {
        return;
    };
    let _ = std::fs::create_dir_all(daten);
    let tmp = daten.join(format!(
        ".{AGY_DISK_CACHE_DATEI}.tmp-{}",
        std::process::id()
    ));
    let Ok(mut datei) = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
    else {
        return;
    };
    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    if datei.write_all(&json).is_ok() {
        let _ = std::fs::rename(&tmp, daten.join(AGY_DISK_CACHE_DATEI));
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn agy_modelle_hintergrund_aktualisieren(pfad: PathBuf) {
    if AGY_REFRESH_LAEUFT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let spawn = std::thread::Builder::new()
        .name("agy-models-refresh".to_owned())
        .spawn(move || {
            let _wache = RefreshWache;
            let geparst = sonde::ausfuehren(sonde::Sondenart::AgyModels, &pfad, None, None)
                .ok()
                .map(|aus| agy_modelle_aus_ausgabe(&aus.stdout))
                .filter(|liste| !liste.is_empty());
            if let Some(liste) = geparst {
                if let Ok(daten) = crate::konfig::daten_verzeichnis_lesend() {
                    disk_cache_schreiben_in(&daten, &pfad, &liste, jetzt_unix_secs());
                }
                if let Ok(mut cache) = agy_modelle_cache().lock() {
                    *cache = Some((Instant::now(), pfad, liste));
                }
            }
        });
    if spawn.is_err() {
        AGY_REFRESH_LAEUFT.store(false, Ordering::Release);
    }
}

/// Liefert die verfuegbaren `agy`-Modellgruppen sofort ohne Netz- oder Prozessblockade.
/// Bei abgelaufenem oder fehlendem Cache startet im Hintergrund hoechstens ein Refresh.
#[must_use]
pub fn agy_modelle_sofort() -> Vec<AgyModellGruppe> {
    if cfg!(test) {
        return agy_fallback_modelle();
    }
    let Some(pfad) = uebersicht::cli_programm_gefunden("agy") else {
        return agy_fallback_modelle();
    };
    if let Ok(cache) = agy_modelle_cache().lock()
        && let Some((zeit, alt_pfad, liste)) = cache.as_ref()
        && alt_pfad == &pfad
    {
        let ergebnis = liste.clone();
        let abgelaufen = zeit.elapsed() >= AGY_MODELLE_TTL;
        drop(cache);
        if abgelaufen {
            agy_modelle_hintergrund_aktualisieren(pfad);
        }
        return ergebnis;
    }
    if let Ok(daten) = crate::konfig::daten_verzeichnis_lesend()
        && let Some((liste, frisch)) = disk_cache_lesen_in(&daten, &pfad, jetzt_unix_secs())
    {
        if let Ok(mut cache) = agy_modelle_cache().lock() {
            *cache = Some((Instant::now(), pfad.clone(), liste.clone()));
        }
        if !frisch {
            agy_modelle_hintergrund_aktualisieren(pfad);
        }
        return liste;
    }
    agy_modelle_hintergrund_aktualisieren(pfad);
    agy_fallback_modelle()
}

/// Liefert die verfuegbaren `agy`-Modellgruppen (RAM- und Festplatten-Cache, mit Fallback).
#[must_use]
pub fn agy_modelle() -> Vec<AgyModellGruppe> {
    if cfg!(test) {
        return agy_fallback_modelle();
    }
    let Some(pfad) = uebersicht::cli_programm_gefunden("agy") else {
        return agy_fallback_modelle();
    };
    if let Ok(cache) = agy_modelle_cache().lock()
        && let Some((zeit, alt_pfad, liste)) = cache.as_ref()
        && alt_pfad == &pfad
        && zeit.elapsed() < AGY_MODELLE_TTL
    {
        return liste.clone();
    }
    if let Ok(daten) = crate::konfig::daten_verzeichnis_lesend()
        && let Some((liste, true)) = disk_cache_lesen_in(&daten, &pfad, jetzt_unix_secs())
    {
        if let Ok(mut cache) = agy_modelle_cache().lock() {
            *cache = Some((Instant::now(), pfad, liste.clone()));
        }
        return liste;
    }
    let geparst = sonde::ausfuehren(sonde::Sondenart::AgyModels, &pfad, None, None)
        .ok()
        .map(|aus| agy_modelle_aus_ausgabe(&aus.stdout))
        .filter(|liste| !liste.is_empty());
    if let Some(liste) = &geparst
        && let Ok(daten) = crate::konfig::daten_verzeichnis_lesend()
    {
        disk_cache_schreiben_in(&daten, &pfad, liste, jetzt_unix_secs());
    }
    let ergebnis = geparst.unwrap_or_else(agy_fallback_modelle);
    if let Ok(mut cache) = agy_modelle_cache().lock() {
        *cache = Some((Instant::now(), pfad, ergebnis.clone()));
    }
    ergebnis
}

/// Selects the concrete CLI slug from the effort variants `(level, slug)` of a
/// grouped `agy` model (exact match or default `medium -> high -> first`).
#[must_use]
pub fn variante_aufloesen(varianten: &[(String, String)], effort: Option<&str>) -> Option<String> {
    if varianten.is_empty() {
        return None;
    }
    if let Some(gewuenscht) = effort
        && let Some((_, slug)) = varianten.iter().find(|(s, _)| s == gewuenscht)
    {
        return Some(slug.clone());
    }
    agy_standard_variante(varianten).map(|(_, slug)| slug.clone())
}

/// Returns the allowed effort levels for a known `agy` model (base ID or
/// concrete variant slug); `None` for unknown model names.
#[must_use]
pub fn stufen_fuer_modell(gruppen: &[AgyModellGruppe], modell: &str) -> Option<Vec<&'static str>> {
    let eintrag = gruppen
        .iter()
        .find(|m| m.id == modell || m.varianten.iter().any(|(_, slug)| slug == modell))?;
    let stufen: Vec<&'static str> = crate::effort::STUFEN
        .iter()
        .copied()
        .filter(|stufe| eintrag.effort_levels.iter().any(|l| l == stufe))
        .collect();
    (!stufen.is_empty()).then_some(stufen)
}

/// Convenience wrapper for CLI, terminal chat, and chains: checks against [`agy_modelle_sofort`].
#[must_use]
pub fn stufen_fuer_modell_standard(modell: &str) -> Option<Vec<&'static str>> {
    let gruppen = agy_modelle_sofort();
    stufen_fuer_modell(&gruppen, modell)
}

/// Loest eine gruppierte `agy`-Basismodell-ID samt optionaler Effort-Stufe auf den
/// konkreten CLI-Slug auf. Ungruppierte Modelle und bereits konkrete Slugs bleiben unveraendert.
#[must_use]
pub fn modell_aufloesen(
    gruppen: &[AgyModellGruppe],
    modell: Option<&str>,
    effort: Option<&str>,
) -> Option<String> {
    let id = modell?;
    if let Some(eintrag) = gruppen
        .iter()
        .find(|m| m.id == id && !m.varianten.is_empty())
        && let Some(slug) = variante_aufloesen(&eintrag.varianten, effort)
    {
        return Some(slug);
    }
    Some(id.to_owned())
}

/// Komfort-Wrapper fuer CLI, Terminal-Chat und Ketten: loest gegen [`agy_modelle_sofort`] auf,
/// ohne beim Start synchron `agy models` auszufuehren.
#[must_use]
pub fn modell_aufloesen_standard(modell: Option<&str>, effort: Option<&str>) -> Option<String> {
    modell?;
    let gruppen = agy_modelle_sofort();
    modell_aufloesen(&gruppen, modell, effort)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use kalnor_protocol::RunId;
    use kalnor_runner::{AgyProfil, GatewayEintrag, agy_args, pruefe_agy_policy};

    use super::{
        AGY_BUS_ZIEL, AGY_DBUS_ADRESSE, AgyLaufLaufzeit, agy_programm, agy_sitzungsablage,
        agy_stufe, kette_sicher, lese_sandbox,
    };
    use crate::codex::huelle_bauen;
    use crate::geheimnis_proxy::{GeheimnisEintrag, GeheimnisProxy};
    use crate::huelle::Projektion;
    use crate::zugriff::Stufe;

    fn texte(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|w| w.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn agy_programm_nutzt_test_sentinel_ohne_env() {
        if std::env::var_os("KALNOR_AGY_BIN").is_none() {
            assert_eq!(
                agy_programm(),
                Path::new("/nonexistent/kalnor-kein-echtes-agy")
            );
        }
    }

    #[test]
    fn lese_sandbox_bindet_settings_mcp_config_bus_und_sitzungen() {
        let sandbox = lese_sandbox(
            Path::new("/h/user"),
            Path::new("/arbeit/projekt"),
            Path::new("/opt/agy/agy"),
            Path::new("/daten/agy-sessions/abc"),
            Path::new("/run/user/1000/kalnor/agy_run_1/settings.json"),
            Path::new("/run/user/1000/kalnor/agy_run_1/mcp_config.json"),
            Path::new("/run/user/1000/kalnor/agy_bus_1/bus"),
            vec![Path::new("/daten").to_path_buf()],
        );
        assert_eq!(
            sandbox.nur_lesen,
            vec![
                Path::new("/opt/agy/agy"),
                Path::new("/run/user/1000/kalnor/agy_run_1/settings.json"),
            ]
        );
        assert_eq!(
            sandbox.abbildungen,
            vec![(
                Path::new("/daten/agy-sessions/abc").to_path_buf(),
                Path::new("/h/user/.gemini/antigravity-cli/conversations").to_path_buf(),
            )]
        );
        assert_eq!(
            sandbox.abbildungen_ro,
            vec![
                (
                    Path::new("/run/user/1000/kalnor/agy_run_1/mcp_config.json").to_path_buf(),
                    Path::new("/h/user/.gemini/config/mcp_config.json").to_path_buf(),
                ),
                (
                    Path::new("/run/user/1000/kalnor/agy_bus_1/bus").to_path_buf(),
                    Path::new(AGY_BUS_ZIEL).to_path_buf(),
                ),
            ]
        );
        let args = texte(
            &sandbox
                .bwrap_argumente(Path::new("/opt/agy/agy"), &[])
                .unwrap(),
        );
        assert!(args.windows(3).any(|w| {
            w == [
                "--ro-bind",
                "/run/user/1000/kalnor/agy_run_1/settings.json",
                "/run/user/1000/kalnor/agy_run_1/settings.json",
            ]
        }));
        assert!(args.windows(3).any(|w| {
            w == [
                "--ro-bind",
                "/run/user/1000/kalnor/agy_run_1/mcp_config.json",
                "/h/user/.gemini/config/mcp_config.json",
            ]
        }));
        assert!(args.windows(3).any(|w| {
            w == [
                "--ro-bind",
                "/run/user/1000/kalnor/agy_bus_1/bus",
                "/tmp/agy-bus",
            ]
        }));
        assert!(args.windows(3).any(|w| {
            w == [
                "--bind",
                "/daten/agy-sessions/abc",
                "/h/user/.gemini/antigravity-cli/conversations",
            ]
        }));
        // Home und globales ~/.gemini bleiben durch tmpfs verdeckt.
        assert!(args.windows(2).any(|w| w == ["--tmpfs", "/h/user"]));
    }

    #[test]
    fn kette_sicher_lehnt_weltbeschreibbares_verzeichnis_ab() {
        let t = tempfile::tempdir().unwrap();
        let ordner = t.path().join("offen");
        std::fs::create_dir(&ordner).unwrap();
        std::fs::set_permissions(&ordner, std::fs::Permissions::from_mode(0o777)).unwrap();
        let prog = ordner.join("agy");
        std::fs::write(&prog, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!kette_sicher(&std::fs::canonicalize(&prog).unwrap()));
        std::fs::set_permissions(&ordner, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn laufzeit_erstellt_ephemere_dateien_prueft_policy_und_raeumt_bei_drop_auf() {
        if !Path::new("/usr/bin/dbus-daemon").is_file() {
            return;
        }
        let basis = tempfile::tempdir().unwrap();
        let basis_pfad = std::fs::canonicalize(basis.path()).unwrap();
        let home = basis_pfad.join("home");
        let daten = basis_pfad.join("daten");
        let rt = basis_pfad.join("rt");
        let cwd = basis_pfad.join("cwd");
        let bin_dir = basis_pfad.join("bin");
        for d in [&home, &daten, &rt, &cwd, &bin_dir] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let prog = bin_dir.join("agy");
        std::fs::write(&prog, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(kette_sicher(&prog));

        let run_id = RunId::neu().unwrap();
        let proxy = GeheimnisProxy::starten_mit_store_in(
            &rt,
            vec![GeheimnisEintrag::fuer_agy(
                b"synthetischer-test-token".to_vec(),
            )],
        )
        .unwrap();
        let gateway = GatewayEintrag {
            programm: Path::new("/usr/bin/kalnor").to_path_buf(),
            socket: rt.join("broker.sock"),
            mcp: vec!["gridcraft".to_owned()],
            mcp_write: vec![],
            allow_risk: false,
            skills: None,
        };
        let laufzeit = AgyLaufLaufzeit::anlegen_in(
            &rt,
            &run_id,
            agy_stufe(Stufe::Lesen),
            Some(&gateway),
            proxy,
        )
        .unwrap();
        let settings_pfad = laufzeit.settings_pfad().to_path_buf();
        let mcp_pfad = laufzeit.mcp_config_pfad().to_path_buf();
        let socket_pfad = laufzeit.socket_pfad().to_path_buf();
        assert!(settings_pfad.is_file());
        assert!(mcp_pfad.is_file());
        assert!(socket_pfad.exists());
        assert_eq!(laufzeit.dbus_adresse(), AGY_DBUS_ADRESSE);

        let settings_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&settings_pfad).unwrap()).unwrap();
        assert_eq!(settings_json["enableTerminalSandbox"], true);
        let mcp_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&mcp_pfad).unwrap()).unwrap();
        assert!(mcp_json["mcpServers"].get("kalnor").is_some());

        let ablage = agy_sitzungsablage(&daten, &cwd).unwrap();
        let projektion =
            Projektion::vorbereiten(&daten, Stufe::Lesen, None, &cwd, &run_id, None).unwrap();
        let mut sandbox = lese_sandbox(
            &home,
            &cwd,
            &prog,
            &ablage,
            &settings_pfad,
            &mcp_pfad,
            &socket_pfad,
            vec![daten.clone()],
        );
        crate::huelle::gateway_einblenden(&mut sandbox, Some(&gateway));
        projektion.anwenden(&mut sandbox);

        let profil = AgyProfil {
            stufe: agy_stufe(Stufe::Lesen),
            model: Some("gemini-pro-orchestrator-neon".to_owned()),
            effort: None,
            agent: None,
            conversation: None,
            settings_pfad: settings_pfad.clone(),
            sandbox: true,
            stream_input: false,
            gateway: Some(gateway),
            lese_ordner: Vec::new(),
        };
        let args = agy_args(&profil, "lies datei").unwrap();
        assert!(pruefe_agy_policy(&args, &kalnor_runner::agy_kind_env()).is_empty());
        let huelle = huelle_bauen(&sandbox, &prog, &args).unwrap();
        assert!(huelle.traegt(&prog, &args));

        let ordner = settings_pfad.parent().unwrap().to_path_buf();
        drop(laufzeit);
        assert!(!ordner.exists());
        assert!(!settings_pfad.exists());
        assert!(!mcp_pfad.exists());
        assert!(!socket_pfad.exists());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn laufzeit_lehnt_symlink_und_falsche_rechte_fuer_basis_ab() {
        if !Path::new("/usr/bin/dbus-daemon").is_file() {
            return;
        }
        let basis = tempfile::tempdir().unwrap();
        let basis_pfad = std::fs::canonicalize(basis.path()).unwrap();
        let echt = basis_pfad.join("echt");
        let link = basis_pfad.join("link");
        let offen = basis_pfad.join("offen");
        std::fs::create_dir(&echt).unwrap();
        std::fs::set_permissions(&echt, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&echt, &link).unwrap();
        std::fs::create_dir(&offen).unwrap();
        std::fs::set_permissions(&offen, std::fs::Permissions::from_mode(0o777)).unwrap();

        let proxy_link = GeheimnisProxy::starten_mit_store_in(&echt, Vec::new()).unwrap();
        let run_id = RunId::neu().unwrap();
        let err_link =
            AgyLaufLaufzeit::anlegen_in(&link, &run_id, agy_stufe(Stufe::Lesen), None, proxy_link)
                .err()
                .expect("Symlink-Basis muss abgelehnt werden");
        assert!(err_link.to_string().contains("symlink"), "{err_link}");

        let proxy_offen = GeheimnisProxy::starten_mit_store_in(&echt, Vec::new()).unwrap();
        let err_offen = AgyLaufLaufzeit::anlegen_in(
            &offen,
            &run_id,
            agy_stufe(Stufe::Lesen),
            None,
            proxy_offen,
        )
        .err()
        .expect("0o777-Basis muss abgelehnt werden");
        assert!(err_offen.to_string().contains("0700"), "{err_offen}");
    }

    #[test]
    fn modell_aufloesen_standard_uebersetzt_basismodell_mit_effort() {
        assert_eq!(
            super::modell_aufloesen_standard(Some("gemini-4-neon"), Some("high")).as_deref(),
            Some("gemini-4-neon-high")
        );
        assert_eq!(
            super::modell_aufloesen_standard(Some("gemini-4-neon"), None).as_deref(),
            Some("gemini-4-neon-medium")
        );
        assert_eq!(
            super::modell_aufloesen_standard(Some("gemini-pro-orchestrator-neon"), Some("high"))
                .as_deref(),
            Some("gemini-pro-orchestrator-neon")
        );
        assert_eq!(
            super::stufen_fuer_modell_standard("claude-opus-5-5").as_deref(),
            Some(&["low", "medium", "high"][..])
        );
        assert_eq!(
            super::stufen_fuer_modell_standard("claude-opus-5-5-high").as_deref(),
            Some(&["low", "medium", "high"][..])
        );
        assert_eq!(
            super::stufen_fuer_modell_standard("gpt-oss-120b").as_deref(),
            Some(&["medium"][..])
        );
        assert_eq!(
            super::stufen_fuer_modell_standard("gemini-pro-orchestrator-neon").as_deref(),
            Some(&["low", "medium", "high", "xhigh", "max"][..])
        );
        assert_eq!(
            super::stufen_fuer_modell_standard("unbekanntes-modell"),
            None
        );
    }

    #[test]
    fn disk_cache_roundtrip_rechte_ttl_und_mtime_pruefung() {
        let temp = tempfile::tempdir().unwrap();
        let daten = temp.path().join("daten");
        let bin = temp.path().join("agy");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        let gruppen = super::agy_fallback_modelle();

        super::disk_cache_schreiben_in(&daten, &bin, &gruppen, 1_000);
        let cache_datei = daten.join(super::AGY_DISK_CACHE_DATEI);
        let mode = std::fs::metadata(&cache_datei)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        let (gelesen, frisch) = super::disk_cache_lesen_in(&daten, &bin, 1_060).unwrap();
        assert!(frisch);
        assert_eq!(gelesen, gruppen);

        let (_, abgelaufen) =
            super::disk_cache_lesen_in(&daten, &bin, 1_000 + super::AGY_DISK_CACHE_TTL_SECS)
                .unwrap();
        assert!(!abgelaufen);

        // Anderer Binary-Pfad entwertet den Cache.
        assert!(super::disk_cache_lesen_in(&daten, &temp.path().join("anderes"), 1_060).is_none());
    }

    #[test]
    fn agy_modelle_aus_ausgabe_parst_echte_tsv_zeilen() {
        let roh = "Fetching available models...\n\
                   gemini-4-neon-high\tGemini Neon (High)\n\
                   gemini-4-neon-low\tGemini Neon (Low)\n\
                   gemini-helium-low\tGemini Helium (Low)\n";
        let gruppen = super::agy_modelle_aus_ausgabe(roh);
        let ids: Vec<&str> = gruppen.iter().map(|g| g.id.as_str()).collect();
        assert_eq!(ids, vec!["gemini-4-neon", "gemini-helium"]);
        assert_eq!(gruppen[0].effort_levels, vec!["low", "high"]);
    }

    #[test]
    fn modell_aufloesen_standard_liefert_sofort_none_ohne_modell_und_loest_gruppe() {
        assert_eq!(super::modell_aufloesen_standard(None, None), None);
        assert_eq!(
            super::modell_aufloesen_standard(Some("gemini-4-neon"), Some("high")).as_deref(),
            Some("gemini-4-neon-high")
        );
    }
}
