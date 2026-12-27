//! Gespraeche ohne Projekt ("Allgemein"): der Server legt je Gespraech einen leeren
//! Ordner an. Zugriff ist dort immer `none`; der Ordner dient nur als Arbeitsverzeichnis
//! des Kindprozesses und als Anker fuer Folgeauftraege.
//!
//! Ort: `web.v1.json` im Konfigurationsordner (`{"general_dir": "~/..."}`), Vorgabe
//! `~/Kalnor/Allgemein`. Je Gespraech ein Unterordner `JJJJ-MM-TT-<hex>` (0700).

use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{pruefe_cwd, zufalls_hex};

/// Neutrale Vorgabe unter `$HOME`.
const VORGABE: &str = "Kalnor/Allgemein";
const DATEI: &str = "web.v1.json";
/// Markierung im Gespraechsordner: sie macht ein Gespraech unabhaengig von spaeteren
/// Konfigurationsaenderungen als "Allgemein" erkennbar.
const MARKE: &str = ".kalnor-allgemein";
/// Name, den die Oberflaeche statt des Pfads zeigt.
pub(super) const ANZEIGE: &str = "Allgemein";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Konfig {
    general_dir: Option<String>,
    /// Recherche im eigenen Browser in Gespraechen ohne Projekt (Standard aus).
    recherche_ohne_projekt: Option<bool>,
    /// Terminal in der App erlaubt (Vorgabe: aus).
    terminal_enabled: Option<bool>,
    /// Anzeigewaehrung fuer Geldbetraege: "EUR" (Standard) oder "USD".
    anzeige_waehrung: Option<String>,
}

/// Waehlbare Anzeigewaehrungen; die erste ist der Standard.
pub(super) const WAEHRUNGEN: [&str; 2] = ["EUR", "USD"];

/// Ob der Ordner ein Allgemein-Gespraech ist (Markierungsdatei vorhanden).
pub(super) fn ist_allgemein(cwd: &Path) -> bool {
    cwd.join(MARKE).is_file()
}

/// Ob `kanonisch_cwd` ein vom Server angelegter Allgemein-Gespraechsordner direkt unter der
/// aktuell aufgeloesten [`wurzel`] ist (erlaubt isolierte Trial-Wurzeln unter `~/.cache/...`).
pub(super) fn ist_isolierter_gespraechsordner(
    kanonisch_cwd: &Path,
    home: &Path,
    daten: &Path,
) -> bool {
    if !ist_allgemein(kanonisch_cwd) {
        return false;
    }
    let Ok(w) = wurzel(home, daten) else {
        return false;
    };
    let Ok(w_kanon) = std::fs::canonicalize(&w) else {
        return false;
    };
    kanonisch_cwd.parent() == Some(w_kanon.as_path())
}

fn normalisiere_pfad(pfad: &Path) -> PathBuf {
    std::fs::canonicalize(pfad)
        .unwrap_or_else(|_| std::path::absolute(pfad).unwrap_or_else(|_| pfad.to_path_buf()))
}

/// Bestimmt die Standard-Wurzel fuer projektfreie Gespraeche, wenn `web.v1.json` kein
/// `general_dir` vorgibt. Im normalen Betrieb (`KALNOR_CONFIG` ungesetzt oder gleich dem
/// Standardort `~/.config/kalnor` bzw. `$XDG_CONFIG_HOME/kalnor`) bleibt es `~/Kalnor/Allgemein`.
/// Im isolierten Trial-Modus (explizites abweichendes `KALNOR_CONFIG`) wird ein benachbarter
/// `workspaces`-Ordner bzw. `$XDG_CACHE_HOME/kalnor/workspaces` unter `$HOME` gewaehlt, damit
/// `~/Kalnor/Allgemein` unberuehrt bleibt.
fn standard_wurzel_pfad(
    home: &Path,
    daten: &Path,
    kalnor_config: Option<&std::ffi::OsStr>,
    xdg_config_home: Option<&std::ffi::OsStr>,
    xdg_cache_home: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    let standard = home.join(VORGABE);
    let Some(cfg_os) = kalnor_config.filter(|v| !v.is_empty()) else {
        return wurzel_pruefen(&standard, home, daten);
    };
    let home_norm = normalisiere_pfad(home);
    let cfg_norm = normalisiere_pfad(Path::new(cfg_os));
    let std_home_cfg = normalisiere_pfad(&home.join(".config").join("kalnor"));
    let xdg_cfg_root = xdg_config_home
        .filter(|v| !v.is_empty())
        .map(|p| normalisiere_pfad(Path::new(p)));
    let ist_standard_konfig = cfg_norm == std_home_cfg
        || xdg_cfg_root
            .as_ref()
            .is_some_and(|xdg| cfg_norm == normalisiere_pfad(&xdg.join("kalnor")));
    if ist_standard_konfig {
        return wurzel_pruefen(&standard, home, daten);
    }

    let mut kandidaten = Vec::new();
    if cfg_norm.starts_with(&home_norm)
        && cfg_norm != home_norm
        && let (Some(eltern), Some(name)) = (
            cfg_norm.parent(),
            cfg_norm.file_name().and_then(|n| n.to_str()),
        )
    {
        let ist_konfig_unterordner = matches!(name, "config" | "cfg" | "konfig")
            && eltern != home_norm
            && eltern != normalisiere_pfad(&home.join(".config"))
            && xdg_cfg_root.as_deref() != Some(eltern);
        if ist_konfig_unterordner {
            kandidaten.push(eltern.join("workspaces"));
        } else {
            kandidaten.push(eltern.join(format!("{name}-workspaces")));
        }
    }
    if let Some(cache) = xdg_cache_home.filter(|v| !v.is_empty()) {
        kandidaten.push(PathBuf::from(cache).join("kalnor").join("workspaces"));
    }
    kandidaten.push(home.join(".cache").join("kalnor").join("workspaces"));

    for kandidat in kandidaten {
        if let Ok(geprueft) = wurzel_pruefen(&kandidat, home, daten) {
            return Ok(geprueft);
        }
    }
    wurzel_pruefen(&standard, home, daten)
}

/// Konfigurierte Wurzel (noch nicht angelegt), geprueft gegen Home und geschuetzte Pfade.
pub(super) fn wurzel(home: &Path, daten: &Path) -> Result<PathBuf, String> {
    let roh = match crate::konfig::konfig_verzeichnis().map(|k| k.join(DATEI)) {
        Some(datei) if datei.exists() => {
            let text = std::fs::read_to_string(&datei)
                .map_err(|fehler| format!("{DATEI} could not be read: {fehler}"))?;
            let konfig: Konfig = serde_json::from_str(&text)
                .map_err(|fehler| format!("{DATEI} is invalid: {fehler}"))?;
            konfig.general_dir
        }
        _ => None,
    };
    let Some(roh) = roh else {
        return standard_wurzel_pfad(
            home,
            daten,
            std::env::var_os("KALNOR_CONFIG").as_deref(),
            std::env::var_os("XDG_CONFIG_HOME").as_deref(),
            std::env::var_os("XDG_CACHE_HOME").as_deref(),
        );
    };
    // "~/x" und relative Angaben meinen Pfade unter HOME.
    let pfad = match roh.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if Path::new(&roh).is_absolute() => PathBuf::from(&roh),
        None => home.join(&roh),
    };
    wurzel_pruefen(&pfad, home, daten)
}

fn wurzel_pruefen(pfad: &Path, home: &Path, daten: &Path) -> Result<PathBuf, String> {
    if pfad
        .components()
        .any(|teil| matches!(teil, std::path::Component::ParentDir))
    {
        return Err("Conversation folder must not contain ..".to_owned());
    }
    let home_kanonisch = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    if !pfad.starts_with(home) && !pfad.starts_with(&home_kanonisch) {
        return Err("Conversation folder must be under $HOME".to_owned());
    }
    // Vor dem Anlegen: nichts erzeugen, das Geschuetztes (Datenordner, Konfiguration,
    // Registry, Schluessel) enthaelt oder darin liegt.
    let geschuetzt = crate::konfig::geschuetzte_pfade_mit(daten.to_path_buf())
        .map_err(|_| "protected paths could not be determined".to_owned())?;
    crate::konfig::ueberschneidung_pruefen(
        &[("Conversation folder".to_owned(), pfad.to_path_buf())],
        &geschuetzt,
        "Conversations without project",
    )
    .map_err(|fehler| format!("{}: {fehler}", super::CWD_GESCHUETZT_PRAEFIX))?;
    Ok(pfad.to_path_buf())
}

/// Legt den Ordner eines neuen Gespraechs an (0700, Markierungsdatei) und prueft ihn
/// mit derselben `pruefe_cwd` wie jeden Arbeitsordner.
pub(super) fn gespraech_anlegen(
    wurzel: &Path,
    home: &Path,
    daten: &Path,
) -> Result<PathBuf, String> {
    let mut baum = std::fs::DirBuilder::new();
    baum.recursive(true).mode(0o700);
    baum.create(wurzel)
        .map_err(|fehler| format!("Could not create conversation folder: {fehler}"))?;
    let tag = tag_text();
    let mut einzeln = std::fs::DirBuilder::new();
    einzeln.mode(0o700);
    for _ in 0..5 {
        let kennung = zufalls_hex(3).map_err(|fehler| fehler.to_string())?;
        let ordner = wurzel.join(format!("{tag}-{kennung}"));
        match einzeln.create(&ordner) {
            Ok(()) => {
                std::fs::write(ordner.join(MARKE), b"")
                    .map_err(|fehler| format!("Could not create conversation folder: {fehler}"))?;
                let kanonisch = pruefe_cwd(&ordner.to_string_lossy(), home, daten)?;
                return Ok(kanonisch);
            }
            Err(fehler) if fehler.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(fehler) => return Err(format!("Could not create conversation folder: {fehler}")),
        }
    }
    Err("Could not create conversation folder: identifier already in use".to_owned())
}

fn tag_text() -> String {
    let jetzt = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}",
        jetzt.year(),
        u8::from(jetzt.month()),
        jetzt.day()
    )
}

/// Ob Gespraeche ohne Projekt den Recherche-Browser bekommen duerfen (Standard aus). Fail-closed:
/// eine fehlende, nicht lesbare oder ungueltige Datei heisst aus.
pub(super) fn recherche_erlaubt() -> bool {
    let Some(datei) = crate::konfig::konfig_verzeichnis().map(|k| k.join(DATEI)) else {
        return false;
    };
    std::fs::read_to_string(datei)
        .ok()
        .and_then(|text| serde_json::from_str::<Konfig>(&text).ok())
        .and_then(|konfig| konfig.recherche_ohne_projekt)
        .unwrap_or(false)
}

/// Setzt `recherche_ohne_projekt` in `web.v1.json` (atomar; alle anderen Felder bleiben). Eine
/// vorhandene, aber ungueltige Datei wird nie ueberschrieben. Fehler sind feste Texte.
pub(super) fn recherche_setzen(an: bool) -> Result<(), &'static str> {
    feld_setzen("recherche_ohne_projekt", serde_json::json!(an))
}

/// Anzeigewaehrung (Standard EUR); fehlende, unlesbare oder unbekannte Angaben heissen EUR.
pub(super) fn waehrung_lesen() -> &'static str {
    let Some(datei) = crate::konfig::konfig_verzeichnis().map(|k| k.join(DATEI)) else {
        return WAEHRUNGEN[0];
    };
    std::fs::read_to_string(datei)
        .ok()
        .and_then(|text| serde_json::from_str::<Konfig>(&text).ok())
        .and_then(|konfig| konfig.anzeige_waehrung)
        .and_then(|w| WAEHRUNGEN.iter().copied().find(|k| *k == w))
        .unwrap_or(WAEHRUNGEN[0])
}

/// Setzt `anzeige_waehrung` (nur aus `WAEHRUNGEN`); alle anderen Felder bleiben.
pub(super) fn waehrung_setzen(waehrung: &str) -> Result<(), &'static str> {
    if !WAEHRUNGEN.contains(&waehrung) {
        return Err("Unknown currency");
    }
    feld_setzen("anzeige_waehrung", serde_json::json!(waehrung))
}

fn feld_setzen(feld: &str, neu: serde_json::Value) -> Result<(), &'static str> {
    let ordner = crate::konfig::konfig_verzeichnis().ok_or("Configuration directory unknown")?;
    let ziel = ordner.join(DATEI);
    let mut wert = if ziel.exists() {
        let text = std::fs::read_to_string(&ziel).map_err(|_| "web.v1.json not readable")?;
        serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .filter(serde_json::Value::is_object)
            .ok_or("web.v1.json is invalid; nothing written")?
    } else {
        serde_json::json!({})
    };
    wert[feld] = neu;
    let mut text = serde_json::to_string_pretty(&wert).map_err(|_| "Invalid configuration")?;
    text.push('\n');
    std::fs::create_dir_all(&ordner).map_err(|_| "Configuration directory not writable")?;
    crate::kette::dateien::atomar_schreiben(&ziel, text.as_bytes())
        .map_err(|_| "web.v1.json could not be written")
}

/// Ob das Terminal in der App erlaubt ist. Jeder Fehler (Datei fehlt, unlesbar, ungueltig)
/// heisst "aus": Das Terminal ist Codeausfuehrung und braucht eine ausdrueckliche Freigabe.
pub(super) fn terminal_erlaubt() -> bool {
    let Some(datei) = crate::konfig::konfig_verzeichnis().map(|k| k.join(DATEI)) else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(datei) else {
        return false;
    };
    serde_json::from_str::<Konfig>(&text)
        .ok()
        .and_then(|konfig| konfig.terminal_enabled)
        .unwrap_or(false)
}

/// Schreibt `terminal_enabled` in `web.v1.json` (0600, atomar ueber eine Nachbardatei) und
/// laesst alle anderen Felder unveraendert.
pub(super) fn terminal_setzen(an: bool) -> Result<(), String> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let ordner = crate::konfig::konfig_verzeichnis()
        .ok_or_else(|| "Cannot determine configuration directory".to_owned())?;
    std::fs::create_dir_all(&ordner).map_err(|fehler| format!("{DATEI} not writable: {fehler}"))?;
    let datei = ordner.join(DATEI);
    let mut wert = if datei.exists() {
        let text = std::fs::read_to_string(&datei)
            .map_err(|fehler| format!("{DATEI} not readable: {fehler}"))?;
        serde_json::from_str::<serde_json::Value>(&text)
            .map_err(|fehler| format!("{DATEI} invalid: {fehler}"))?
    } else {
        serde_json::json!({})
    };
    let Some(objekt) = wert.as_object_mut() else {
        return Err(format!("Invalid {DATEI}: expected an object"));
    };
    objekt.insert("terminal_enabled".to_owned(), serde_json::Value::Bool(an));
    let neu = ordner.join(format!("{DATEI}.neu"));
    let _ = std::fs::remove_file(&neu);
    let mut ziel = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&neu)
        .map_err(|fehler| format!("{DATEI} not writable: {fehler}"))?;
    let text = serde_json::to_string_pretty(&wert).map_err(|fehler| fehler.to_string())?;
    ziel.write_all(text.as_bytes())
        .and_then(|()| ziel.write_all(b"\n"))
        .and_then(|()| ziel.sync_all())
        .map_err(|fehler| format!("{DATEI} not writable: {fehler}"))?;
    std::fs::rename(&neu, &datei).map_err(|fehler| format!("{DATEI} not writable: {fehler}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn standard_wurzel_nutzt_kalnor_allgemein_bei_standard_konfig() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let daten = tmp.path().join("daten");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&daten).expect("daten");

        let ohne_env = standard_wurzel_pfad(&home, &daten, None, None, None).expect("ohne env");
        assert_eq!(ohne_env, home.join("Kalnor/Allgemein"));

        let std_cfg = home.join(".config/kalnor");
        let mit_std_env =
            standard_wurzel_pfad(&home, &daten, Some(std_cfg.as_os_str()), None, None)
                .expect("std env");
        assert_eq!(mit_std_env, home.join("Kalnor/Allgemein"));
    }

    #[test]
    fn isolierter_kalnor_config_vermeidet_kalnor_allgemein() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let trial = home.join(".cache/kalnor-try");
        let cfg = trial.join("config");
        let daten = trial.join("data");
        std::fs::create_dir_all(&cfg).expect("cfg");
        std::fs::create_dir_all(&daten).expect("daten");

        // In Unit-Tests ohne prozessweites KALNOR_CONFIG prueft wurzel_pruefen gegen `daten`;
        // der gewaehlte Ordner liegt als Geschwister `workspaces` neben `config` und `data`.
        let isoliert =
            standard_wurzel_pfad(&home, &daten, Some(cfg.as_os_str()), None, None).expect("trial");
        assert_eq!(
            normalisiere_pfad(&isoliert),
            normalisiere_pfad(&trial.join("workspaces"))
        );
        assert!(!home.join("Kalnor").exists());

        // Liegt KALNOR_CONFIG ausserhalb von $HOME, weicht der Trial-Modus nach ~/.cache/kalnor/workspaces aus.
        let extern_cfg = tmp.path().join("extern-cfg");
        std::fs::create_dir_all(&extern_cfg).expect("extern");
        let ausweich = standard_wurzel_pfad(
            &home,
            &daten,
            Some(extern_cfg.as_os_str()),
            None,
            Some(OsStr::new(&home.join(".cache"))),
        )
        .expect("extern trial");
        assert_eq!(ausweich, home.join(".cache/kalnor/workspaces"));
    }
}
