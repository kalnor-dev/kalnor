//! Windows-Plattform fuer die gemeinsame MCP-Synchronisation.

#[path = "check_windows.rs"]
mod check;
#[path = "git_identitaet_windows.rs"]
mod git_identitaet;
#[path = "hooks_reg_windows.rs"]
mod hooks_reg;
#[path = "inventory.rs"]
mod inventory;
#[path = "prozess_windows.rs"]
mod prozess;
#[path = "rules_windows.rs"]
mod rules;
#[path = "skills_windows.rs"]
mod skills;
#[path = "sync.rs"]
pub mod sync;
pub(crate) use prozess::run_mit_timeout;

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use win_custody::{
    MutexAcquisition, NamedMutex, ObjectSecurityDescriptor, OwnedSid, SecurityDescriptor,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

use crate::cli::{EnvArgs, EnvBefehl};
use crate::fehler::Fehler;
use crate::konfig;
use crate::wissen::windows::Wurzel;

pub(crate) const MAX_KONFIG_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy)]
enum Dateischutz {
    Normal,
    Vertrauenswuerdig,
    Privat,
}

pub(crate) fn home_dir() -> Result<PathBuf, Fehler> {
    konfig::home().ok_or_else(|| Fehler::Bedienung("USERPROFILE nicht gesetzt".to_owned()))
}

pub(crate) fn expand_home(text: &str, home: &Path) -> String {
    if text == "~" {
        home.to_string_lossy().into_owned()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home.join(rest).to_string_lossy().into_owned()
    } else {
        text.to_owned()
    }
}

pub(crate) fn mit_tilde(pfad: &Path, home: &Path) -> String {
    pfad.strip_prefix(home)
        .map(|rest| format!("~/{}", rest.display()))
        .unwrap_or_else(|_| pfad.to_string_lossy().into_owned())
}

pub(crate) fn finde_env_dir(override_dir: Option<&Path>) -> Result<PathBuf, Fehler> {
    if let Some(dir) = override_dir {
        let ordner = std::path::absolute(dir)?;
        for variant in [ordner.clone(), ordner.join("env"), ordner.join("ai")] {
            if registry_lesen(&variant.join("environment.json"))?.is_some() {
                return Ok(variant);
            }
        }
        return Err(Fehler::Bedienung(
            "environment.json fehlt unter --env-dir".to_owned(),
        ));
    }
    let home = home_dir()?;
    if let Some(konfig) = konfig::konfig_verzeichnis() {
        if let Ok(text) = fs::read_to_string(konfig.join("sources.json"))
            && let Ok(wert) = serde_json::from_str::<Value>(&text)
            && let Some(roh) = wert.get("env_dir").and_then(Value::as_str).map(str::trim)
            && !roh.is_empty()
        {
            let erweitert = expand_home(roh, &home);
            let pfad = PathBuf::from(erweitert);
            for variant in [pfad.clone(), pfad.join("env")] {
                if registry_lesen(&variant.join("environment.json"))?.is_some() {
                    return Ok(variant);
                }
            }
        }
        if registry_lesen(&konfig.join("environment.json"))?.is_some() {
            return Ok(konfig);
        }
    }
    let registry = match katalog_registry(&home)? {
        Some(registry) => registry,
        None => aios_repo(&home)?
            .map(|root| root.join("ai/environment.json"))
            .ok_or_else(|| {
                Fehler::Bedienung(
                    "Registry nicht eingerichtet: catalog.v1.json (registry) oder --env-dir setzen"
                        .to_owned(),
                )
            })?,
    };
    let ordner = registry
        .parent()
        .filter(|_| {
            registry
                .file_name()
                .is_some_and(|name| name == "environment.json")
        })
        .ok_or_else(|| {
            Fehler::Bedienung("Registry-Pfad muss auf environment.json zeigen".to_owned())
        })?;
    if registry_lesen(&registry)?.is_none() {
        return Err(Fehler::Bedienung("Konfigurierte Registry fehlt".to_owned()));
    }
    Ok(ordner.to_path_buf())
}

fn katalog_registry(home: &Path) -> Result<Option<PathBuf>, Fehler> {
    let Some(konfig) = konfig::konfig_verzeichnis() else {
        return Ok(None);
    };
    let text = match registry_lesen(&konfig.join("catalog.v1.json"))? {
        Some(text) => Some(text),
        None => registry_lesen(&konfig.join("katalog.v1.json"))?,
    };
    let obj = parse_json_objekt(text.as_deref(), false)
        .map_err(|_| Fehler::Bedienung("catalog.v1.json ist ungueltig".to_owned()))?;
    match obj.get("registry") {
        None => Ok(None),
        Some(wert) => wert
            .as_str()
            .map(|text| PathBuf::from(expand_home(text, home)))
            .filter(|pfad| pfad.is_absolute())
            .map(Some)
            .ok_or_else(|| Fehler::Bedienung("Registry-Pfad muss absolut sein".to_owned())),
    }
}

fn aios_repo(home: &Path) -> io::Result<Option<PathBuf>> {
    let Some(text) = registry_lesen(&home.join(".config/aios/repo"))? else {
        return Ok(None);
    };
    let pfad = PathBuf::from(expand_home(text.trim(), home));
    let root = Wurzel::oeffnen(&pfad)?;
    Ok(Some(root.pfad().to_path_buf()))
}

pub(crate) fn registry_lesen(pfad: &Path) -> io::Result<Option<String>> {
    lies_datei(pfad, Dateischutz::Vertrauenswuerdig)
}

pub(crate) fn private_datei_lesen(pfad: &Path) -> io::Result<Option<String>> {
    lies_datei(pfad, Dateischutz::Privat)
}

pub(crate) fn profil_lesen() -> Result<String, String> {
    let home = home_dir().map_err(|e| e.to_string())?;
    let primaer = konfig::konfig_verzeichnis().unwrap_or_else(|| home.join(".config/kalnor"));
    let profil = match registry_lesen(&primaer.join("profile")).map_err(|e| e.to_string())? {
        Some(profil) => profil,
        None => registry_lesen(&home.join(".config/aios/profile"))
            .map_err(|e| e.to_string())?
            .ok_or("Maschinenprofil fehlt")?,
    };
    match profil.trim() {
        "desktop" | "server" => Ok(profil.trim().to_owned()),
        _ => Err("Unbekanntes Maschinenprofil".to_owned()),
    }
}

pub(crate) fn mcp_geheimnisse(home: &Path) -> io::Result<Option<String>> {
    let pfad = Path::new("secrets/mcp.env");
    let konfig = konfig::konfig_verzeichnis().unwrap_or_else(|| home.join(".config/kalnor"));
    if let Some(text) = private_datei_lesen(&konfig.join(pfad))? {
        return Ok(Some(text));
    }
    let sources = match registry_lesen(&konfig.join("sources.json"))? {
        Some(text) => Some(text),
        None => registry_lesen(&home.join(".config/aios/sources.json"))?,
    };
    let repo = if let Some(sources) = sources {
        let freigabe = crate::wissen::quellen_aus_str(&sources).map_err(io::Error::other)?;
        if !freigabe.legacy {
            return Ok(None);
        }
        let mut roots = freigabe.read_roots.values();
        let Some(root) = roots.next() else {
            return Ok(None);
        };
        if roots.any(|andere| andere != root) {
            return Err(io::Error::other(
                "Wissens-Repo fuer Geheimnis-Fallback ist mehrdeutig",
            ));
        }
        Some(root.clone())
    } else {
        aios_repo(home)?
    };
    let Some(repo) = repo else {
        return Ok(None);
    };
    if registry_lesen(&repo.join("_meta/frontmatter-schema.md"))?.is_none() {
        return Err(io::Error::other(
            "Geheimnis-Fallback erwartet ein Wissens-Repo",
        ));
    }
    private_datei_lesen(&repo.join(pfad))
}

pub(crate) fn lies_optionale_datei(pfad: &Path) -> io::Result<Option<String>> {
    lies_datei(pfad, Dateischutz::Normal)
}

fn lies_datei(pfad: &Path, schutz: Dateischutz) -> io::Result<Option<String>> {
    let ordner = pfad
        .parent()
        .ok_or_else(|| io::Error::other("Datei ohne Ordner"))?;
    let name = pfad
        .file_name()
        .ok_or_else(|| io::Error::other("Datei ohne Namen"))?;
    let basis = match Wurzel::oeffnen(ordner) {
        Ok(basis) => basis,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let datei = match basis.oeffne_datei(Path::new(name)) {
        Ok(datei) => datei,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !matches!(schutz, Dateischutz::Normal) {
        let vertraut = vertraute_konten()?;
        acl_pruefen(basis.ordner_handle(), &vertraut, false)?;
        acl_pruefen(&datei, &vertraut, matches!(schutz, Dateischutz::Privat))?;
    }
    let mut bytes = Vec::new();
    datei.take(MAX_KONFIG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_KONFIG_BYTES {
        return Err(io::Error::other("Konfigurationsdatei ueberschreitet 4 MiB"));
    }
    String::from_utf8(bytes).map(Some).map_err(io::Error::other)
}

pub(crate) fn parse_json_objekt(
    text: Option<&str>,
    erlaube_leer: bool,
) -> Result<Map<String, Value>, String> {
    let Some(text) = text else {
        return Ok(Map::new());
    };
    if erlaube_leer && text.trim().is_empty() {
        return Ok(Map::new());
    }
    serde_json::from_str(text)
        .map_err(|_| "Konfigurationsdatei enthaelt kein gueltiges JSON-Objekt".to_owned())
}

pub(crate) fn lese_json_objekt(
    pfad: &Path,
    erlaube_leer: bool,
) -> Result<(Map<String, Value>, bool), String> {
    let text = lies_optionale_datei(pfad).map_err(|e| e.to_string())?;
    parse_json_objekt(text.as_deref(), erlaube_leer).map(|obj| (obj, text.is_some()))
}

pub(crate) fn privates_verzeichnis_anlegen(pfad: &Path) -> io::Result<()> {
    let vertraut = vertraute_konten()?;
    let mut fehlend = Vec::new();
    let mut vorhanden = None;
    for kandidat in pfad.ancestors() {
        match Wurzel::schreibend_oeffnen(kandidat) {
            Ok(root) => {
                vorhanden = Some(root);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fehlend.push(
                    kandidat
                        .file_name()
                        .ok_or_else(|| io::Error::other("Ungueltiger Ordnername"))?,
                );
            }
            Err(e) => return Err(e),
        }
    }
    let mut root = vorhanden.ok_or_else(|| io::Error::other("Daten-Laufwerk fehlt"))?;
    for name in fehlend.into_iter().rev() {
        acl_pruefen(root.ordner_handle(), &vertraut, false)?;
        let name = Path::new(name);
        let kind = root.pfad().join(name);
        match cap_primitives::fs::create_dir(
            root.ordner_handle(),
            name,
            &cap_primitives::fs::DirOptions::new(),
        ) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        root = Wurzel::schreibend_oeffnen(&kind)?;
    }
    acl_pruefen(root.ordner_handle(), &vertraut, true)
}

pub(crate) fn cli_bestand(
    agent: &str,
    json_pfad: &Path,
    home: &Path,
) -> Result<BTreeSet<String>, String> {
    // Die lokalen Bestandsdateien lesen, damit ein Dry-Run weder
    // konfigurierte MCP-Server startet noch OAuth-Endpunkte kontaktiert.
    if agent == "codex" {
        let Some(text) = lies_optionale_datei(&codex_konfig(home))
            .map_err(|e| format!("Codex-Konfiguration: {e}"))?
        else {
            return Ok(BTreeSet::new());
        };
        let daten = text
            .parse::<toml::Table>()
            .map_err(|_| "Ungueltige Codex-Konfiguration".to_owned())?;
        return match daten.get("mcp_servers") {
            None => Ok(BTreeSet::new()),
            Some(value) => value
                .as_table()
                .map(|map| map.keys().cloned().collect())
                .ok_or_else(|| "mcp_servers ist keine TOML-Tabelle".to_owned()),
        };
    }
    let default_claude = home.join(".claude.json");
    let pfad = if agent == "claude" {
        if std::env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|wert| !wert.is_empty()) {
            return Err(
                "CLAUDE_CONFIG_DIR wird fuer die sichere Bestandspruefung nicht unterstuetzt"
                    .to_owned(),
            );
        }
        &default_claude
    } else {
        json_pfad
    };
    let text = lies_optionale_datei(pfad).map_err(|e| format!("Client-Konfiguration: {e}"))?;
    let daten = parse_json_objekt(text.as_deref(), true)?;
    match daten.get("mcpServers") {
        None => Ok(BTreeSet::new()),
        Some(value) => value
            .as_object()
            .map(|map| map.keys().cloned().collect())
            .ok_or_else(|| "mcpServers ist kein JSON-Objekt".to_owned()),
    }
}

pub(crate) fn codex_konfig(home: &Path) -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"))
        .join("config.toml")
}

pub(crate) fn which_programm(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for ordner in std::env::split_paths(&path).filter(|p| p.is_absolute()) {
        let candidate = ordner.join(format!("{name}.exe"));
        if candidate.is_file() {
            return Some(candidate);
        }
        if name == "codex"
            && let Some(candidate) = codex_npm_binary(&ordner)
        {
            return Some(candidate);
        }
    }
    None
}

fn codex_npm_binary(ordner: &Path) -> Option<PathBuf> {
    let (paket, ziel) = match std::env::consts::ARCH {
        "x86_64" => ("codex-win32-x64", "x86_64-pc-windows-msvc"),
        "aarch64" => ("codex-win32-arm64", "aarch64-pc-windows-msvc"),
        _ => return None,
    };
    let candidate = ordner
        .join("node_modules/@openai/codex/node_modules/@openai")
        .join(paket)
        .join("vendor")
        .join(ziel)
        .join("bin/codex.exe");
    candidate.is_file().then_some(candidate)
}

pub(crate) fn sync_sperre() -> io::Result<NamedMutex> {
    let sid = win_custody::current_user_sid_string()?;
    let acl =
        SecurityDescriptor::from_sddl(&format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)(A;;GA;;;BA)"))?;
    let mutex = NamedMutex::create(&format!(r"Global\KalnorEnvSync-{sid}"), &acl)?;
    match mutex.acquire(std::time::Duration::from_secs(30))? {
        MutexAcquisition::Acquired | MutexAcquisition::Abandoned => Ok(mutex),
        MutexAcquisition::TimedOut => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Eine andere env-sync-Instanz ist noch aktiv",
        )),
    }
}

pub(crate) fn atomar_schreiben_modus(
    pfad: &Path,
    erwartet: Option<&str>,
    daten: &[u8],
) -> io::Result<()> {
    if daten.len() as u64 > MAX_KONFIG_BYTES {
        return Err(io::Error::other("Zu grosse Konfiguration"));
    }
    let parent = pfad
        .parent()
        .ok_or_else(|| io::Error::other("Datei ohne Ordner"))?;
    let name = pfad
        .file_name()
        .ok_or_else(|| io::Error::other("Datei ohne Namen"))?;
    let name = Path::new(name);
    let wurzel = Wurzel::schreibend_oeffnen(parent)?;
    let ziel = wurzel.pfad().join(name);
    let ziel = ziel
        .to_str()
        .ok_or_else(|| io::Error::other("Konfigurationspfad ist kein Unicode"))?;
    let vertraut = vertraute_konten()?;
    acl_pruefen(wurzel.ordner_handle(), &vertraut, true)
        .map_err(|err| io::Error::other(format!("Zielordner: {err}")))?;

    let id = kalnor_protokoll::RunId::neu().map_err(io::Error::other)?;
    let tmp = wurzel.pfad().join(format!(".kalnor-{}.tmp", id.as_str()));
    let tmp_text = tmp
        .to_str()
        .ok_or_else(|| io::Error::other("Temporaerpfad ist kein Unicode"))?;
    let mut datei = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&tmp)?;
    let ergebnis = (|| {
        // Prueft die tatsaechlich geerbte ACL vor dem ersten Schreiben,
        // ohne den Client-Ordner oder eine Bestandsdatei zu veraendern.
        acl_pruefen(&datei, &vertraut, true)
            .map_err(|err| io::Error::other(format!("Temporaerdatei: {err}")))?;
        datei.write_all(daten)?;
        datei.sync_all()?;
        drop(datei);

        let mut flags = winsafe::co::MOVEFILE::WRITE_THROUGH;
        if let Some(erwartet) = erwartet {
            let alt = wurzel
                .oeffne_datei(name)
                .map_err(|err| io::Error::other(format!("Zieldatei oeffnen: {err}")))?;
            acl_pruefen(&alt, &vertraut, false)
                .map_err(|err| io::Error::other(format!("Bestehende Zieldatei: {err}")))?;
            let mut bestand = Vec::new();
            alt.take(MAX_KONFIG_BYTES + 1).read_to_end(&mut bestand)?;
            if bestand != erwartet.as_bytes() {
                return Err(io::Error::other(
                    "Client-Konfiguration wurde inzwischen geaendert",
                ));
            }
            flags = winsafe::co::MOVEFILE::REPLACE_EXISTING;
        }
        // Die Pfadkette bleibt durch die von Wurzel gehaltenen Handles
        // angeheftet. Fuer eine zuvor fehlende Datei erlaubt kein Flag Ersatz.
        winsafe::MoveFileEx(tmp_text, Some(ziel), flags).map_err(|e| {
            io::Error::other(format!(
                "Konfiguration veroeffentlichen: {}",
                io::Error::from_raw_os_error(e.raw() as i32)
            ))
        })
    })();
    if ergebnis.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    ergebnis
}

fn vertraute_konten() -> io::Result<[OwnedSid; 3]> {
    Ok([
        OwnedSid::from_string(&win_custody::current_user_sid_string()?)?,
        OwnedSid::from_string("S-1-5-18")?,
        OwnedSid::from_string("S-1-5-32-544")?,
    ])
}

pub(crate) fn pruefe_vertrauen(datei: &File) -> io::Result<()> {
    acl_pruefen(datei, &vertraute_konten()?, false)
}

pub(crate) fn privaten_ordner_pruefen(basis: &Wurzel) -> io::Result<()> {
    acl_pruefen(basis.ordner_handle(), &vertraute_konten()?, true)
}

pub(crate) fn vorfahren_pruefen(ordner: &Wurzel) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY};

    // Jeder Vorfahr enthaelt die naechste geoeffnete Komponente. NTFS erlaubt
    // keine neuen Reparse Points auf nichtleeren Verzeichnissen.
    let gesperrt = SCHREIBRECHTE & !(FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY);
    let [benutzer, system, administratoren] = vertraute_konten()?;
    // Windows Resource Protection kann TrustedInstaller als Laufwerksowner setzen.
    let trusted_installer =
        OwnedSid::from_string("S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464")?;
    let vertraut = [benutzer, system, administratoren, trusted_installer];
    for vorfahr in ordner.vorfahren() {
        acl_rechte_pruefen(vorfahr, &vertraut, Some(gesperrt)).map_err(|e| {
            io::Error::new(e.kind(), format!("ACL eines Windows-Pfadvorfahren: {e}"))
        })?;
    }
    Ok(())
}

const SCHREIBRECHTE: u32 = 0x500d_0156;

fn acl_pruefen(datei: &File, vertraut: &[OwnedSid], privat: bool) -> io::Result<()> {
    // GENERIC_ALL/WRITE, WRITE_OWNER/DAC, DELETE, WRITE_ATTRIBUTES/EA,
    // DELETE_CHILD, APPEND_DATA/ADD_SUBDIRECTORY, WRITE_DATA/ADD_FILE.
    acl_rechte_pruefen(datei, vertraut, (!privat).then_some(SCHREIBRECHTE))
}

fn acl_rechte_pruefen(
    datei: &File,
    vertraut: &[OwnedSid],
    gesperrt: Option<u32>,
) -> io::Result<()> {
    const NUR_VERERBUNG: u8 = 0x08;
    let acl = ObjectSecurityDescriptor::query_kernel_object(datei)?;
    let eigentuemer = acl.owner().map_err(io::Error::other)?;
    let dacl = acl.dacl().map_err(io::Error::other)?;
    if !vertraut.iter().any(|sid| eigentuemer.matches(sid))
        || dacl.allowed_aces().any(|ace| {
            gesperrt
                .is_none_or(|rechte| ace.flags() & NUR_VERERBUNG == 0 && ace.mask() & rechte != 0)
                && !vertraut.iter().any(|sid| ace.trustee_matches(sid))
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "ACL der Client-Konfiguration kann nicht sicher verwendet werden",
        ));
    }
    Ok(())
}

pub fn ausfuehren(args: EnvArgs) -> Result<i32, Fehler> {
    match args.befehl {
        EnvBefehl::Sync(a) => sync::ausfuehren(a.dry_run, a.env_dir.as_deref()),
        EnvBefehl::Rules(a) => rules::ausfuehren(a.bootstrap, a.env_dir.as_deref()),
        EnvBefehl::Inventory(a) => inventory::ausfuehren(a.print_only, a.env_dir.as_deref()),
        EnvBefehl::Skills(a) => skills::ausfuehren(a.env_dir.as_deref()),
        EnvBefehl::GitIdentity(a) => git_identitaet::ausfuehren(a),
        EnvBefehl::Check(a) => check::ausfuehren(a.json, a.env_dir.as_deref()),
        EnvBefehl::Hooks(a) => hooks_reg::ausfuehren(a.binary.as_deref(), a.wissen_repo.as_deref()),
    }
}
