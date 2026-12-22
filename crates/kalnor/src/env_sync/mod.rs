//! Native Umgebungsverwaltung (`kalnor env ...`): Regeln, Skills, Hooks, MCP-Sync,
//! Git-Identitaet, Inventar, Pruefung und Bootstrap.

pub mod check;
pub mod git_identitaet;
pub mod hooks_reg;
pub mod inventory;
pub(crate) use inventory::url_host;
pub mod rules;
pub mod skills;
pub mod sync;
mod webhook;

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::cli::{EnvArgs, EnvBefehl};
use crate::fehler::Fehler;
use crate::katalog::KatalogPfade;
use crate::kette::dateien::zufall_hex;

/// Ermittelt HOME sauber ohne leere Werte.
pub(crate) fn home_dir() -> Result<PathBuf, Fehler> {
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Fehler::Bedienung("HOME nicht gesetzt".to_owned()))
}

/// Erweitert `~` / `~/...` relativ zu `home`.
#[must_use]
pub(crate) fn expand_home(text: &str, home: &Path) -> String {
    if text == "~" {
        home.to_string_lossy().into_owned()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home.join(rest).to_string_lossy().into_owned()
    } else {
        text.to_owned()
    }
}

/// Kuerzt einen Pfad unter `home` auf `~/...` fuer Ausgabe/Anzeige.
#[must_use]
pub(crate) fn mit_tilde(pfad: &Path, home: &Path) -> String {
    match pfad.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.to_string_lossy()),
        Err(_) => pfad.to_string_lossy().into_owned(),
    }
}

/// Liest ein optionales `env_dir` aus `<konfig>/sources.json` und loest `~/` auf.
/// `env_dir` aus `sources.json`; liest nie den Katalog (sonst Rekursion ueber `KatalogPfade`).
pub(crate) fn sources_env_dir(konfig_dir: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let text = fs::read_to_string(konfig_dir.join("sources.json")).ok()?;
    let wert: Value = serde_json::from_str(&text).ok()?;
    let roh = wert.get("env_dir").and_then(Value::as_str)?.trim();
    if roh.is_empty() {
        return None;
    }
    let erweitert = match home {
        Some(h) => expand_home(roh, h),
        None => roh.to_owned(),
    };
    let pfad = PathBuf::from(erweitert);
    [pfad.clone(), pfad.join("env")]
        .into_iter()
        .find(|cand| cand.join("environment.json").is_file())
}

fn finde_env_dir_mit_konfig(
    override_dir: Option<&Path>,
    konfig_dir: Option<&Path>,
    home: Option<&Path>,
) -> Result<PathBuf, Fehler> {
    if let Some(dir) = override_dir {
        let abs = std::path::absolute(dir)
            .map_err(|e| Fehler::Bedienung(format!("--env-dir ungueltig: {e}")))?;
        if abs.join("environment.json").is_file() {
            return Ok(abs);
        }
        if abs.join("env/environment.json").is_file() {
            return Ok(abs.join("env"));
        }
        if abs.join("ai/environment.json").is_file() {
            return Ok(abs.join("ai"));
        }
        return Err(Fehler::Bedienung(format!(
            "Keine environment.json unter {} gefunden",
            abs.display()
        )));
    }
    if let Some(konfig) = konfig_dir {
        if let Some(env_dir) = sources_env_dir(konfig, home) {
            return Ok(env_dir);
        }
        if konfig.join("environment.json").is_file() {
            return Ok(konfig.to_path_buf());
        }
    }
    if let Some(pfade) = KatalogPfade::laden_wenn_eingerichtet()?
        && pfade.ai.join("environment.json").is_file()
    {
        return Ok(pfade.ai);
    }
    if let Ok(cwd) = std::env::current_dir() {
        for cand in [cwd.join("env"), cwd.join("ai"), cwd.clone()] {
            if cand.join("environment.json").is_file() {
                return Ok(cand);
            }
        }
    }
    Err(Fehler::Bedienung(
        "Umgebungsordner (environment.json) nicht gefunden — in den Einstellungen unter Konfiguration einrichten oder --env-dir angeben"
            .to_owned(),
    ))
}

/// Findet das Umgebungs-Verzeichnis (`sources.json:env_dir`, `~/.config/kalnor/`, `env/` oder `ai/`).
pub fn finde_env_dir(override_dir: Option<&Path>) -> Result<PathBuf, Fehler> {
    let konfig_dir = crate::konfig::konfig_verzeichnis();
    let home = home_dir().ok();
    finde_env_dir_mit_konfig(override_dir, konfig_dir.as_deref(), home.as_deref())
}

/// Findet die zum Umgebungsordner gehoerende Repo-Wurzel.
pub(crate) fn repo_root_fuer(env_dir: &Path) -> PathBuf {
    env_dir
        .parent()
        .filter(|p| {
            p.join(".git").exists() || env_dir.file_name().is_some_and(|n| n == "env" || n == "ai")
        })
        .map(Path::to_path_buf)
        .unwrap_or_else(|| env_dir.to_path_buf())
}

/// Sucht ein ausfuehrbares Programm in `PATH`.
#[must_use]
pub(crate) fn which_programm(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.components().count() > 1 {
        return ist_ausfuehrbar(p).then(|| p.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(name);
        if ist_ausfuehrbar(&cand) {
            return Some(cand);
        }
    }
    None
}

#[must_use]
pub(crate) fn ist_ausfuehrbar(pfad: &Path) -> bool {
    fs::metadata(pfad)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

/// Schreibt eine Datei atomar (`create_new`, fsync, rename) mit explizitem Dateimodus.
pub(crate) fn atomar_schreiben_modus(
    pfad: &Path,
    inhalt: &[u8],
    modus: u32,
) -> std::io::Result<()> {
    let ordner = pfad
        .parent()
        .ok_or_else(|| std::io::Error::other("Pfad ohne Elternordner"))?;
    let name = pfad
        .file_name()
        .ok_or_else(|| std::io::Error::other("Pfad ohne Dateiname"))?
        .to_string_lossy();
    let hex = zufall_hex(6)?;
    let tmp = ordner.join(format!(".{name}.tmp.{hex}"));
    let ergebnis = (|| {
        let mut datei = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(modus)
            .open(&tmp)?;
        datei.write_all(inhalt)?;
        datei.sync_all()
    })();
    if let Err(e) = ergebnis {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, pfad) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Ok(dir) = File::open(ordner) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Liest eine bestehende JSON-Objekt-Datei; fehlt sie oder ist sie leer, liefert `Ok((Map::new(), false))`.
/// Kaputtes JSON oder Nicht-Objekte fuehren zu `Err` statt Ueberschreiben.
pub(crate) fn lese_json_objekt(
    pfad: &Path,
    erlaube_leer: bool,
) -> Result<(Map<String, Value>, bool), String> {
    if !pfad.exists() {
        return Ok((Map::new(), false));
    }
    let text =
        fs::read_to_string(pfad).map_err(|e| format!("{} nicht lesbar: {e}", pfad.display()))?;
    if erlaube_leer && text.trim().is_empty() {
        return Ok((Map::new(), true));
    }
    let val: Value = serde_json::from_str(&text).map_err(|e| {
        format!(
            "{} ist nicht parsebar ({e}) - nichts geaendert",
            pfad.display()
        )
    })?;
    match val {
        Value::Object(map) => Ok((map, true)),
        _ => Err(format!(
            "{} enthaelt kein JSON-Objekt - Abbruch",
            pfad.display()
        )),
    }
}

fn pipe_leser<R: Read + Send + 'static>(
    quelle: Option<R>,
) -> Option<std::thread::JoinHandle<Vec<u8>>> {
    quelle.map(|mut q| {
        std::thread::spawn(move || {
            let mut puffer = Vec::new();
            let _ = q.read_to_end(&mut puffer);
            puffer
        })
    })
}

fn einsammeln(leser: Option<std::thread::JoinHandle<Vec<u8>>>) -> String {
    let bytes = leser.and_then(|h| h.join().ok()).unwrap_or_default();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Fuehrt ein externes Kommando mit Zeitlimit aus (`Stdio::null()` auf stdin).
pub(crate) fn run_mit_timeout(
    prog: &Path,
    args: &[&str],
    timeout: Duration,
    extra_env: &[(&str, &str)],
) -> Result<(i32, String, String), String> {
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Start {} fehlgeschlagen: {e}", prog.display()))?;

    // Pipes waehrend des Wartens leeren: sonst blockiert ein Kind, dessen
    // Ausgabe die Pipe-Kapazitaet uebersteigt, bis zum Zeitlimit.
    let out_leser = pipe_leser(child.stdout.take());
    let err_leser = pipe_leser(child.stderr.take());

    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status.code().unwrap_or(1);
                return Ok((code, einsammeln(out_leser), einsammeln(err_leser)));
            }
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("Zeitlimit ({}s) ueberschritten", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(format!("try_wait fehlgeschlagen: {e}")),
        }
    }
}

/// Stabiler Pfad zum `kalnor`-Binary (bevorzugt `~/.local/bin/kalnor`, sonst `current_exe`).
pub(crate) fn kalnor_binary_pfad(override_bin: Option<&Path>, home: &Path) -> PathBuf {
    if let Some(p) = override_bin {
        return p.to_path_buf();
    }
    let lokal = home.join(".local/bin/kalnor");
    if lokal.is_file() {
        return lokal;
    }
    std::env::current_exe().unwrap_or(lokal)
}

/// Vollstaendiges Einrichten dieser Maschine (entspricht `bootstrap.fish`).
pub fn bootstrap(
    profil: &str,
    env_dir_override: Option<&Path>,
    binary_override: Option<&Path>,
) -> Result<i32, Fehler> {
    if !matches!(profil, "desktop" | "server") {
        return Err(Fehler::Bedienung(format!(
            "Unbekanntes Profil: {profil} (erlaubt: desktop, server)"
        )));
    }
    let home = home_dir()?;
    let env_dir = finde_env_dir(env_dir_override)?;
    let repo_root = repo_root_fuer(&env_dir);

    let konfig = crate::konfig::konfig_verzeichnis()
        .ok_or_else(|| Fehler::Bedienung("Konfigurationsordner unbekannt".to_owned()))?;
    fs::create_dir_all(&konfig)?;
    let _ = fs::set_permissions(&konfig, fs::Permissions::from_mode(0o700));
    atomar_schreiben_modus(
        &konfig.join("profile"),
        format!("{profil}\n").as_bytes(),
        0o600,
    )?;
    println!(
        "Profil:  {} = {profil}",
        mit_tilde(&konfig.join("profile"), &home)
    );

    let code_rules = rules::ausfuehren(true, Some(&env_dir))?;
    if code_rules != 0 {
        return Ok(code_rules);
    }
    let code_hooks = hooks_reg::ausfuehren(binary_override, None)?;
    if code_hooks != 0 {
        return Ok(code_hooks);
    }
    let code_skills = skills::ausfuehren(Some(&env_dir))?;
    if code_skills != 0 {
        return Ok(code_skills);
    }
    let code_sync = sync::ausfuehren(false, Some(&env_dir))?;
    if code_sync != 0 {
        return Ok(code_sync);
    }
    let gh_src = repo_root.join("scripts/gh_kontext.fish");
    if gh_src.is_file() {
        let gh_dst = home.join(".local/bin/gh");
        if let Some(p) = gh_dst.parent() {
            let _ = fs::create_dir_all(p);
        }
        if let Ok(bytes) = fs::read(&gh_src) {
            let _ = atomar_schreiben_modus(&gh_dst, &bytes, 0o755);
        }
    }
    let _ = git_identitaet::ausfuehren(false, Some(&repo_root), Some(&env_dir))?;
    let _ = inventory::ausfuehren(false, Some(&env_dir))?;
    check::ausfuehren(false, Some(&env_dir))
}

/// CLI-Dispatcher fuer `kalnor env ...`.
pub fn ausfuehren(args: EnvArgs) -> Result<i32, Fehler> {
    match args.befehl {
        EnvBefehl::McpWebhook => webhook::ausfuehren(),
        EnvBefehl::Sync(a) => sync::ausfuehren(a.dry_run, a.env_dir.as_deref()),
        EnvBefehl::Rules(a) => rules::ausfuehren(a.bootstrap, a.env_dir.as_deref()),
        EnvBefehl::Skills(a) => skills::ausfuehren(a.env_dir.as_deref()),
        EnvBefehl::Hooks(a) => hooks_reg::ausfuehren(a.binary.as_deref(), a.wissen_repo.as_deref()),
        EnvBefehl::Check(a) => check::ausfuehren(a.json, a.env_dir.as_deref()),
        EnvBefehl::Inventory(a) => inventory::ausfuehren(a.print_only, a.env_dir.as_deref()),
        EnvBefehl::GitIdentity(a) => {
            git_identitaet::ausfuehren(a.check, a.repo.as_deref(), a.env_dir.as_deref())
        }
        EnvBefehl::Bootstrap(a) => bootstrap(
            a.profil.as_deref().unwrap_or("desktop"),
            a.env_dir.as_deref(),
            None,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_mit_timeout_liest_ausgabe_ueber_pipe_kapazitaet() {
        // 2 MiB auf stdout und stderr: weit ueber jeder Pipe-Kapazitaet.
        let r = run_mit_timeout(
            Path::new("/bin/sh"),
            &[
                "-c",
                "head -c 2097152 /dev/zero; head -c 2097152 /dev/zero >&2; exit 3",
            ],
            Duration::from_secs(20),
            &[],
        );
        let (code, out, err) = r.expect("darf nicht ins Zeitlimit laufen");
        assert_eq!(code, 3);
        assert_eq!(out.len(), 2_097_152);
        assert_eq!(err.len(), 2_097_152);
    }

    #[test]
    fn run_mit_timeout_bricht_haengendes_kommando_ab() {
        let start = Instant::now();
        let r = run_mit_timeout(
            Path::new("/bin/sh"),
            &["-c", "exec sleep 30"],
            Duration::from_secs(1),
            &[],
        );
        assert!(r.is_err());
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn run_mit_timeout_meldet_fehlendes_programm() {
        let r = run_mit_timeout(
            Path::new("/nonexistent/kalnor-test-binary"),
            &[],
            Duration::from_secs(1),
            &[],
        );
        assert!(r.is_err());
    }

    #[test]
    fn finde_env_dir_bevorzugt_sources_env_dir_vor_konfig_ordner() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path();
        let konfig = home.join(".config/kalnor");
        let ext_env = home.join("mein-profil/env");
        fs::create_dir_all(&konfig).expect("konfig dir");
        fs::create_dir_all(&ext_env).expect("ext env dir");
        fs::write(konfig.join("environment.json"), "{\"mcp\":[]}").expect("konfig env");
        fs::write(ext_env.join("environment.json"), "{\"mcp\":[]}").expect("ext env");

        // Ohne env_dir in sources.json greift ~/.config/kalnor/environment.json.
        let lokal = finde_env_dir_mit_konfig(None, Some(&konfig), Some(home)).expect("lokal");
        assert_eq!(lokal, konfig);

        // Mit env_dir in sources.json gewinnt das konfigurierte Profil-Repo.
        fs::write(
            konfig.join("sources.json"),
            r#"{"version":1,"env_dir":"~/mein-profil"}"#,
        )
        .expect("sources");
        let extern_pfad =
            finde_env_dir_mit_konfig(None, Some(&konfig), Some(home)).expect("extern");
        assert_eq!(extern_pfad, ext_env);
    }
}
