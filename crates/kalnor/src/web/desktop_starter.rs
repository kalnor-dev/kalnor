//! KDE-/Freedesktop-`.desktop`-Starter fuer die lokale Arbeitsflaeche
//! (`kalnor web install-desktop [--uninstall]`).
//!
//! Schreibt `~/.local/share/applications/kalnor.desktop` (bzw. unter
//! `$XDG_DATA_HOME/applications/kalnor.desktop`) sowie das passende SVG-Icon
//! atomar und ohne Symlink-Folge.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::{FAVICON_RUHIG_SVG, WebFehler, aktuelles_programm, zufalls_hex};

/// Dateiname des Desktop-Starters.
pub(crate) const DESKTOP_DATEI: &str = "kalnor.desktop";
/// Relativer Pfad des Icons unterhalb von `XDG_DATA_HOME`.
const ICON_RELATIV: &str = "icons/hicolor/scalable/apps/kalnor.svg";

/// Loest das XDG-Datenverzeichnis auf (`$XDG_DATA_HOME` falls absolut, sonst `$HOME/.local/share`).
pub(super) fn xdg_data_home() -> Result<PathBuf, WebFehler> {
    if let Some(wert) = std::env::var_os("XDG_DATA_HOME").filter(|w| !w.is_empty()) {
        let pfad = PathBuf::from(wert);
        if pfad.is_absolute() {
            return Ok(pfad);
        }
    }
    let home = std::env::var_os("HOME")
        .filter(|w| !w.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| WebFehler::Bedienung("HOME ist nicht gesetzt".to_owned()))?;
    if !home.is_absolute() {
        return Err(WebFehler::Bedienung(
            "HOME muss ein absoluter Pfad sein".to_owned(),
        ));
    }
    Ok(home.join(".local").join("share"))
}

/// Maskiert einen Programmpfad nach der Freedesktop Desktop Entry Specification (`Exec`-Feld).
pub(super) fn desktop_exec_pfad(pfad: &Path) -> Result<String, WebFehler> {
    let text = pfad.to_str().ok_or_else(|| {
        WebFehler::Bedienung("Pfad zum kalnor-Binary ist kein gültiges UTF-8".to_owned())
    })?;
    if text.is_empty() || text.contains('\0') || text.contains('\n') || text.contains('\r') {
        return Err(WebFehler::Bedienung(
            "Pfad zum kalnor-Binary enthält unzulässige Steuerzeichen".to_owned(),
        ));
    }
    let braucht_quotes = text.chars().any(|c| {
        matches!(
            c,
            ' ' | '\t'
                | '"'
                | '\''
                | '\\'
                | '>'
                | '<'
                | '~'
                | '|'
                | '&'
                | ';'
                | '$'
                | '*'
                | '?'
                | '#'
                | '('
                | ')'
                | '`'
                | '%'
        )
    });
    if !braucht_quotes {
        return Ok(text.to_owned());
    }
    let mut aus = String::with_capacity(text.len() + 8);
    aus.push('"');
    for c in text.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                aus.push('\\');
                aus.push(c);
            }
            '%' => aus.push_str("%%"),
            andere => aus.push(andere),
        }
    }
    aus.push('"');
    Ok(aus)
}

/// Erzeugt den Inhalt der `.desktop`-Datei.
pub(super) fn desktop_inhalt(programm: &Path) -> Result<String, WebFehler> {
    let exec_pfad = desktop_exec_pfad(programm)?;
    Ok(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name=Kalnor\n\
         GenericName=KI-Arbeitsfläche\n\
         Comment=Lokale Kalnor-Arbeitsfläche im App-Fenster öffnen\n\
         Exec={exec_pfad} web open --desktop\n\
         Icon=kalnor\n\
         Terminal=false\n\
         Categories=Development;Utility;\n\
         StartupNotify=true\n\
         StartupWMClass=kalnor\n"
    ))
}

/// Prueft, dass alle existierenden Zwischenordner bis `ziel` unterhalb `basis` keine Symlinks sind
/// und legt fehlende Ordner an.
fn sicheren_ordner_anlegen(basis: &Path, ziel: &Path) -> Result<(), WebFehler> {
    if let Ok(meta) = fs::symlink_metadata(basis)
        && (meta.file_type().is_symlink() || !meta.file_type().is_dir())
    {
        return Err(WebFehler::Bedienung(format!(
            "Zielbasis ist ein Symlink oder kein Ordner: {}",
            basis.display()
        )));
    }
    fs::create_dir_all(basis)?;
    let relativ = ziel.strip_prefix(basis).map_err(|_| {
        WebFehler::Bedienung("Zielpfad liegt außerhalb von XDG_DATA_HOME".to_owned())
    })?;
    let mut aktuell = basis.to_path_buf();
    for teil in relativ.components() {
        aktuell.push(teil);
        match fs::symlink_metadata(&aktuell) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(WebFehler::Bedienung(format!(
                        "Zielordner ist ein Symlink oder kein Verzeichnis: {}",
                        aktuell.display()
                    )));
                }
            }
            Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&aktuell)?;
            }
            Err(fehler) => return Err(WebFehler::Io(fehler)),
        }
    }
    Ok(())
}

/// Schreibt eine Datei atomar (`create_new`, `O_NOFOLLOW`, `sync_all`, `rename`) und lehnt
/// Symlinks am Zielpfad ab.
fn atomar_ohne_symlink_schreiben(pfad: &Path, inhalt: &[u8]) -> Result<(), WebFehler> {
    if let Ok(meta) = fs::symlink_metadata(pfad)
        && (meta.file_type().is_symlink() || !meta.file_type().is_file())
    {
        return Err(WebFehler::Bedienung(format!(
            "Zieldatei ist ein Symlink oder keine reguläre Datei: {}",
            pfad.display()
        )));
    }
    let ordner = pfad
        .parent()
        .ok_or_else(|| WebFehler::Bedienung("Zielpfad ohne Elternordner".to_owned()))?;
    let name = pfad
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| WebFehler::Bedienung("Ungültiger Dateiname".to_owned()))?;
    let suffix = zufalls_hex(6)?;
    let tmp = ordner.join(format!(".{name}.tmp.{suffix}"));
    let schreiben = (|| -> std::io::Result<()> {
        let mut datei = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&tmp)?;
        datei.write_all(inhalt)?;
        datei.sync_all()
    })();
    if let Err(fehler) = schreiben {
        let _ = fs::remove_file(&tmp);
        return Err(WebFehler::Io(fehler));
    }
    // Direkt vor dem Rename noch einmal gegen Symlink pruefen.
    if let Ok(meta) = fs::symlink_metadata(pfad)
        && (meta.file_type().is_symlink() || !meta.file_type().is_file())
    {
        let _ = fs::remove_file(&tmp);
        return Err(WebFehler::Bedienung(format!(
            "Zieldatei ist ein Symlink oder keine reguläre Datei: {}",
            pfad.display()
        )));
    }
    if let Err(fehler) = fs::rename(&tmp, pfad) {
        let _ = fs::remove_file(&tmp);
        return Err(WebFehler::Io(fehler));
    }
    if let Ok(dir) = File::open(ordner) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Entfernt eine regulaere Datei, ohne Symlinks zu folgen oder zu loeschen.
fn sicher_entfernen(pfad: &Path) -> Result<bool, WebFehler> {
    match fs::symlink_metadata(pfad) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(WebFehler::Bedienung(format!(
                    "Zieldatei ist ein Symlink oder keine reguläre Datei: {}",
                    pfad.display()
                )));
            }
            fs::remove_file(pfad)?;
            Ok(true)
        }
        Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(fehler) => Err(WebFehler::Io(fehler)),
    }
}

/// Installiert oder entfernt `kalnor.desktop` (samt SVG-Icon) unterhalb von `data_home`.
pub(super) fn installiere_oder_entferne_in(
    data_home: &Path,
    programm: &Path,
    uninstall: bool,
) -> Result<(PathBuf, bool), WebFehler> {
    let apps_ordner = data_home.join("applications");
    let desktop_pfad = apps_ordner.join(DESKTOP_DATEI);
    let icon_pfad = data_home.join(ICON_RELATIV);

    if uninstall {
        let entfernt = sicher_entfernen(&desktop_pfad)?;
        let _ = sicher_entfernen(&icon_pfad);
        return Ok((desktop_pfad, entfernt));
    }

    sicheren_ordner_anlegen(data_home, &apps_ordner)?;
    let inhalt = desktop_inhalt(programm)?;
    atomar_ohne_symlink_schreiben(&desktop_pfad, inhalt.as_bytes())?;

    if let Some(icon_ordner) = icon_pfad.parent()
        && sicheren_ordner_anlegen(data_home, icon_ordner).is_ok()
    {
        let _ = atomar_ohne_symlink_schreiben(&icon_pfad, FAVICON_RUHIG_SVG.as_bytes());
    }

    Ok((desktop_pfad, true))
}

/// Best-Effort-Aktualisierung von Desktop-, Icon- und KDE-Caches nach Installation/Entfernung.
fn desktop_caches_aktualisieren(data_home: &Path) {
    use std::process::{Command, Stdio};

    let apps_ordner = data_home.join("applications");
    let icon_thema = data_home.join("icons").join("hicolor");
    let _ = Command::new("update-desktop-database")
        .arg(&apps_ordner)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("gtk-update-icon-cache")
        .args(["-f", "-t", "--ignore-theme-index"])
        .arg(&icon_thema)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("kbuildsycoca6")
        .arg("--noincremental")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("dbus-send")
        .args([
            "--session",
            "--type=signal",
            "/KIconLoader",
            "org.kde.KIconLoader.iconChanged",
            "int32:0",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Einstieg fuer `kalnor web install-desktop [--uninstall]`.
pub fn web_install_desktop(uninstall: bool) -> Result<i32, WebFehler> {
    let data_home = xdg_data_home()?;
    let programm = aktuelles_programm().map_err(WebFehler::Sonstiges)?;
    let (pfad, geaendert) = installiere_oder_entferne_in(&data_home, &programm, uninstall)?;
    desktop_caches_aktualisieren(&data_home);
    if uninstall {
        if geaendert {
            println!("Desktop-Starter entfernt: {}", pfad.display());
        } else {
            println!("Kein Desktop-Starter installiert: {}", pfad.display());
        }
    } else {
        println!("Desktop-Starter installiert: {}", pfad.display());
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn desktop_starter_installieren_und_deinstallieren() {
        let tmp = tempfile::tempdir().unwrap();
        let data_home = tmp.path().join("xdg");
        let exe = Path::new("/usr/local/bin/kalnor");

        let (pfad, installiert) = installiere_oder_entferne_in(&data_home, exe, false).unwrap();
        assert!(installiert);
        assert_eq!(pfad, data_home.join("applications").join("kalnor.desktop"));
        let text = fs::read_to_string(&pfad).unwrap();
        assert!(text.contains("[Desktop Entry]"), "{text}");
        assert!(text.contains("Name=Kalnor"), "{text}");
        assert!(
            text.contains("Exec=/usr/local/bin/kalnor web open --desktop"),
            "{text}"
        );
        assert!(text.contains("Icon=kalnor\n"), "{text}");
        assert!(!text.contains("\\Terminal"), "{text}");
        assert!(text.contains("StartupWMClass=kalnor\n"), "{text}");
        assert!(data_home.join(ICON_RELATIV).is_file());

        // Deinstallation entfernt Starter und Icon.
        let (pfad2, entfernt) = installiere_oder_entferne_in(&data_home, exe, true).unwrap();
        assert_eq!(pfad2, pfad);
        assert!(entfernt);
        assert!(!pfad.exists());
        assert!(!data_home.join(ICON_RELATIV).exists());

        // Zweite Deinstallation ist idempotent.
        let (_, entfernt2) = installiere_oder_entferne_in(&data_home, exe, true).unwrap();
        assert!(!entfernt2);
    }

    #[test]
    fn desktop_exec_maskiert_leerzeichen_und_lehnt_steuerzeichen_ab() {
        assert_eq!(
            desktop_exec_pfad(Path::new("/opt/my apps/kalnor$1")).unwrap(),
            "\"/opt/my apps/kalnor\\$1\""
        );
        assert!(desktop_exec_pfad(Path::new("/tmp/a\nb")).is_err());
    }

    #[test]
    fn symlink_am_ziel_oder_ordner_wird_abgelehnt() {
        let tmp = tempfile::tempdir().unwrap();
        let data_home = tmp.path().join("xdg");
        let apps = data_home.join("applications");
        fs::create_dir_all(&apps).unwrap();
        let fremd = tmp.path().join("fremd.txt");
        fs::write(&fremd, "unveraendert").unwrap();
        symlink(&fremd, apps.join("kalnor.desktop")).unwrap();

        let exe = Path::new("/usr/bin/kalnor");
        assert!(installiere_oder_entferne_in(&data_home, exe, false).is_err());
        assert!(installiere_oder_entferne_in(&data_home, exe, true).is_err());
        assert_eq!(fs::read_to_string(&fremd).unwrap(), "unveraendert");
    }
}
