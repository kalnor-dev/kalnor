//! Installierte Apps (nur lesend) fuer die Auswahl in den Einstellungen.
//!
//! Linux: `.desktop`-Dateien (unten). Windows: Startmenue-Verknuepfungen (`.lnk`, nur der Name der
//! Verknuepfung und der Dateiname des Ziels als App-ID; der Zielpfad wird nie ausgeliefert).
//! macOS: `Info.plist` der App-Pakete in `/Applications` und `~/Applications` (Name, Bundle-ID,
//! Kategorie; kein Pfad). Store-Apps (AppX/MSIX) fehlen in der Liste (Luecke, siehe Doku), sie
//! erscheinen aber in den laufenden Fenstern.
//!
//! Linux:
//!
//! Gelesen werden `Name`, `Icon` (nur als Text), `Categories`, `NoDisplay`, `Hidden`, `Type` und
//! `StartupWMClass`; die `Exec`-Zeile wird nie gelesen oder ausgeliefert. App-ID ist der Dateiname ohne
//! `.desktop` (klein geschrieben); steht eine abweichende `StartupWMClass` in der Datei, ist sie der
//! `alias` (ein Fenster meldet je nach Toolkit die eine oder die andere Kennung).

use std::path::{Path, PathBuf};

use crate::plattform::{System, exe_id};

const DATEI_MAX: u64 = 64 * 1024;
const DATEIEN_MAX: usize = 4000;
const HAUPTKATEGORIEN: &[&str] = &[
    "AudioVideo",
    "Audio",
    "Video",
    "Development",
    "Education",
    "Game",
    "Graphics",
    "Network",
    "Office",
    "Science",
    "Settings",
    "System",
    "Utility",
];

/// Beschreibung einer auf dem System gefundenen Anwendung (ohne Ausfuehrungspfad).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallierteApp {
    /// Kanonische, kleingeschriebene App-Kennung.
    pub id: String,
    /// Abweichende Fensterklasse (`StartupWMClass` unter Linux), falls vorhanden.
    pub alias: Option<String>,
    /// Bereinigter Anzeigename der Anwendung.
    pub name: String,
    /// Icon-Name laut Desktop-Eintrag (leer, falls nicht ermittelt).
    pub icon: String,
    /// Normalisierte Hauptkategorie (leer, falls unbekannt).
    pub kategorie: String,
}

/// Ordner mit Apps des laufenden Systems (Linux: `.desktop`, Windows: Startmenue, macOS: Programme).
#[must_use]
pub fn standard_ordner() -> Vec<PathBuf> {
    match System::AKTUELL {
        System::Linux => standard_ordner_linux(),
        System::Windows => standard_ordner_windows(|n| std::env::var_os(n)),
        System::MacOs => standard_ordner_macos(|n| std::env::var_os(n)),
    }
}

fn standard_ordner_windows(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Vec<PathBuf> {
    let teil = PathBuf::from("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs");
    ["ProgramData", "APPDATA"]
        .iter()
        .filter_map(|n| env(n).filter(|s| !s.is_empty()))
        .map(|w| PathBuf::from(w).join(&teil))
        .collect()
}

fn standard_ordner_macos(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Vec<PathBuf> {
    let mut aus = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
    ];
    if let Some(h) = env("HOME").filter(|s| !s.is_empty()) {
        aus.push(PathBuf::from(h).join("Applications"));
    }
    aus
}

/// Anwendungsordner Linux: `$XDG_DATA_HOME` (sonst `~/.local/share`) zuerst, dann `$XDG_DATA_DIRS`
/// (sonst `/usr/local/share:/usr/share`), je mit `/applications`.
#[must_use]
fn standard_ordner_linux() -> Vec<PathBuf> {
    let mut aus: Vec<PathBuf> = Vec::new();
    let home = std::env::var_os("XDG_DATA_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join(".local/share"))
        });
    aus.extend(home);
    let dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    aus.extend(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
    aus.into_iter().map(|d| d.join("applications")).collect()
}

fn bereinigt(t: &str, max: usize) -> String {
    t.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+' | b' '))
}

/// Liest eine `.desktop`-Datei; `None` bei ausgeblendeten oder keinen Anwendungen.
#[must_use]
pub fn eintrag_lesen(dateiname: &str, text: &str) -> Option<InstallierteApp> {
    let id = dateiname.strip_suffix(".desktop")?.trim().to_lowercase();
    if !id_ok(&id) {
        return None;
    }
    let (mut name, mut icon, mut kat, mut wm) =
        (String::new(), String::new(), String::new(), String::new());
    let (mut typ, mut versteckt) = (String::new(), false);
    let mut im_eintrag = false;
    for zeile in text.lines() {
        let z = zeile.trim();
        if z.starts_with('[') {
            im_eintrag = z == "[Desktop Entry]";
            continue;
        }
        if !im_eintrag || z.starts_with('#') {
            continue;
        }
        let Some((k, v)) = z.split_once('=') else {
            continue;
        };
        match k.trim() {
            "Type" => typ = v.trim().to_owned(),
            "Name" => name = bereinigt(v, 80),
            "Icon" => icon = bereinigt(v, 80),
            "StartupWMClass" => wm = bereinigt(v, 128).to_lowercase(),
            "NoDisplay" | "Hidden" if v.trim().eq_ignore_ascii_case("true") => versteckt = true,
            "Categories" => {
                kat = v
                    .split(';')
                    .map(str::trim)
                    .find(|c| HAUPTKATEGORIEN.contains(c))
                    .unwrap_or("")
                    .to_owned();
            }
            _ => {}
        }
    }
    if versteckt || typ != "Application" || name.is_empty() {
        return None;
    }
    let alias = (id_ok(&wm) && wm != id).then_some(wm);
    Some(InstallierteApp {
        id,
        alias,
        name,
        icon,
        kategorie: kat,
    })
}

/// Liest alle Ordner (frueherer Ordner gewinnt bei gleicher ID), sortiert nach Name.
#[must_use]
pub fn lesen(ordner: &[PathBuf]) -> Vec<InstallierteApp> {
    lesen_fuer(System::AKTUELL, ordner)
}

/// Wie `lesen` fuer ein bestimmtes System (die Formate sind auf jedem System lesbar: Tests).
#[must_use]
pub fn lesen_fuer(system: System, ordner: &[PathBuf]) -> Vec<InstallierteApp> {
    match system {
        System::Linux => lesen_linux(ordner),
        System::Windows => lesen_windows(ordner),
        System::MacOs => lesen_macos(ordner),
    }
}

fn sortiert(mut aus: Vec<InstallierteApp>) -> Vec<InstallierteApp> {
    aus.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.id.cmp(&b.id))
    });
    aus
}

fn lesen_linux(ordner: &[PathBuf]) -> Vec<InstallierteApp> {
    let mut aus: Vec<InstallierteApp> = Vec::new();
    let mut gesehen: Vec<String> = Vec::new();
    let mut zaehler = 0usize;
    for o in ordner {
        let Ok(rd) = std::fs::read_dir(o) else {
            continue;
        };
        let mut dateien: Vec<PathBuf> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
        dateien.sort();
        for pfad in dateien {
            zaehler += 1;
            if zaehler > DATEIEN_MAX {
                break;
            }
            let Some(dn) = pfad.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
                continue;
            };
            if !dn.ends_with(".desktop") || gesehen.contains(&dn.to_lowercase()) {
                continue;
            }
            gesehen.push(dn.to_lowercase());
            if let Some(a) = lesen_datei(&pfad, &dn) {
                aus.push(a);
            }
        }
    }
    sortiert(aus)
}

fn lesen_datei(pfad: &Path, dateiname: &str) -> Option<InstallierteApp> {
    let meta = std::fs::metadata(pfad).ok()?;
    if !meta.is_file() || meta.len() > DATEI_MAX {
        return None;
    }
    let text = std::fs::read_to_string(pfad).ok()?;
    eintrag_lesen(dateiname, &text)
}

// --- Windows: Startmenue-Verknuepfungen ---------------------------------------------------------

const LNK_MAX: u64 = 256 * 1024;
const REKURSION_MAX: usize = 4;

fn u16_le(b: &[u8], o: usize) -> Option<usize> {
    Some(usize::from(u16::from_le_bytes(
        b.get(o..o + 2)?.try_into().ok()?,
    )))
}

fn u32_le(b: &[u8], o: usize) -> Option<usize> {
    usize::try_from(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)).ok()
}

fn lnk_text(b: &[u8], o: usize, unicode: bool) -> Option<String> {
    let rest = b.get(o..)?;
    if unicode {
        let u: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .take_while(|w| *w != 0)
            .collect();
        Some(String::from_utf16_lossy(&u))
    } else {
        let ende = rest.iter().position(|c| *c == 0)?;
        Some(String::from_utf8_lossy(&rest[..ende]).into_owned())
    }
}

/// Zielpfad einer `.lnk`-Datei (Shell Link, LinkInfo mit lokalem Basispfad); `None`, wenn die
/// Verknuepfung keinen lokalen Pfad traegt (Store-Apps, reine IDList). Der Pfad bleibt in diesem
/// Modul: nach aussen geht nur `exe_id` davon.
fn lnk_ziel(b: &[u8]) -> Option<String> {
    if u32_le(b, 0)? != 0x4C {
        return None;
    }
    let flags = u32_le(b, 0x14)?;
    let mut pos = 0x4C;
    if flags & 1 != 0 {
        pos += 2 + u16_le(b, pos)?;
    }
    if flags & 2 == 0 {
        return None;
    }
    let li = pos;
    let kopf = u32_le(b, li + 4)?;
    if u32_le(b, li + 8)? & 1 == 0 {
        return None;
    }
    let (basis, suffix, uni) = if kopf >= 0x24 && u32_le(b, li + 28)? != 0 {
        (u32_le(b, li + 28)?, u32_le(b, li + 32)?, true)
    } else {
        (u32_le(b, li + 16)?, u32_le(b, li + 24)?, false)
    };
    let mut pfad = lnk_text(b, li + basis, uni)?;
    if suffix != 0 {
        pfad.push_str(&lnk_text(b, li + suffix, uni).unwrap_or_default());
    }
    Some(pfad)
}

/// Eintrag aus einer Startmenue-Verknuepfung: Name = Dateiname ohne `.lnk`, ID = Dateiname des Ziels
/// (`.exe`, klein geschrieben).
#[must_use]
pub fn lnk_eintrag(dateiname: &str, inhalt: &[u8]) -> Option<InstallierteApp> {
    let stamm = dateiname
        .strip_suffix(".lnk")
        .or_else(|| dateiname.strip_suffix(".LNK"))?;
    let name = bereinigt(stamm, 80);
    let klein = name.to_lowercase();
    if name.is_empty()
        || ["uninstall", "deinstall", "entfernen", "remove"]
            .iter()
            .any(|w| klein.contains(w))
    {
        return None;
    }
    let id = exe_id(&lnk_ziel(inhalt)?);
    if !id.ends_with(".exe") || !id_ok(&id) {
        return None;
    }
    Some(InstallierteApp {
        id,
        alias: None,
        name,
        icon: String::new(),
        kategorie: String::new(),
    })
}

fn lesen_windows(ordner: &[PathBuf]) -> Vec<InstallierteApp> {
    let mut aus = Vec::new();
    let mut gesehen: Vec<String> = Vec::new();
    let mut zaehler = 0usize;
    for o in ordner {
        lnk_ordner(o, 0, &mut zaehler, &mut gesehen, &mut aus);
    }
    sortiert(aus)
}

fn lnk_ordner(
    ordner: &Path,
    tiefe: usize,
    zaehler: &mut usize,
    gesehen: &mut Vec<String>,
    aus: &mut Vec<InstallierteApp>,
) {
    let Ok(rd) = std::fs::read_dir(ordner) else {
        return;
    };
    let mut pfade: Vec<PathBuf> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
    pfade.sort();
    for pfad in pfade {
        *zaehler += 1;
        if *zaehler > DATEIEN_MAX {
            return;
        }
        let Ok(meta) = std::fs::symlink_metadata(&pfad) else {
            continue;
        };
        if meta.is_dir() {
            if tiefe < REKURSION_MAX {
                lnk_ordner(&pfad, tiefe + 1, zaehler, gesehen, aus);
            }
            continue;
        }
        let Some(dn) = pfad.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !dn.to_lowercase().ends_with(".lnk") || !meta.is_file() || meta.len() > LNK_MAX {
            continue;
        }
        let Ok(inhalt) = std::fs::read(&pfad) else {
            continue;
        };
        if let Some(a) = lnk_eintrag(dn, &inhalt)
            && !gesehen.contains(&a.id)
        {
            gesehen.push(a.id.clone());
            aus.push(a);
        }
    }
}

// --- macOS: App-Pakete ----------------------------------------------------------------------------

#[cfg(any(target_os = "macos", test))]
const PLIST_MAX: u64 = 1024 * 1024;

#[cfg(any(target_os = "macos", test))]
fn mac_kategorie(roh: &str) -> &'static str {
    match roh.trim().to_lowercase().rsplit('.').next().unwrap_or("") {
        "developer-tools" => "Development",
        "productivity" | "business" | "finance" => "Office",
        "utilities" => "Utility",
        "graphics-design" | "photography" => "Graphics",
        "music" | "video" | "entertainment" => "AudioVideo",
        "games" | "action-games" | "puzzle-games" => "Game",
        "education" | "reference" => "Education",
        "social-networking" | "news" => "Network",
        "medical" | "healthcare-fitness" | "weather" => "Science",
        _ => "",
    }
}

/// Eintrag aus der `Info.plist` eines App-Pakets (XML oder binaer). `ordnername` ist der Name des
/// Pakets ohne `.app` (Rueckfall fuer den Anzeigenamen). Hintergrund-Apps (`LSUIElement`,
/// `LSBackgroundOnly`) und Pakete ohne Bundle-ID fehlen.
#[cfg(any(target_os = "macos", test))]
#[must_use]
pub fn plist_eintrag(ordnername: &str, inhalt: &[u8]) -> Option<InstallierteApp> {
    let wert = plist::Value::from_reader(std::io::Cursor::new(inhalt)).ok()?;
    let d = wert.as_dictionary()?;
    let text = |k: &str| d.get(k).and_then(plist::Value::as_string).map(str::trim);
    let flag = |k: &str| {
        d.get(k).is_some_and(|v| {
            v.as_boolean()
                .or_else(|| {
                    v.as_string()
                        .map(|s| matches!(s.trim(), "1" | "true" | "YES"))
                })
                .unwrap_or(false)
        })
    };
    if flag("LSUIElement") || flag("LSBackgroundOnly") {
        return None;
    }
    let id = text("CFBundleIdentifier")?.to_lowercase();
    if !id_ok(&id) {
        return None;
    }
    let name = bereinigt(
        text("CFBundleDisplayName")
            .filter(|n| !n.is_empty())
            .or_else(|| text("CFBundleName").filter(|n| !n.is_empty()))
            .unwrap_or(ordnername),
        80,
    );
    if name.is_empty() {
        return None;
    }
    Some(InstallierteApp {
        id,
        alias: None,
        name,
        icon: String::new(),
        kategorie: text("LSApplicationCategoryType")
            .map(mac_kategorie)
            .unwrap_or("")
            .to_owned(),
    })
}

#[cfg(not(any(target_os = "macos", test)))]
fn lesen_macos(_ordner: &[PathBuf]) -> Vec<InstallierteApp> {
    Vec::new()
}

#[cfg(any(target_os = "macos", test))]
fn lesen_macos(ordner: &[PathBuf]) -> Vec<InstallierteApp> {
    let mut aus = Vec::new();
    let mut gesehen: Vec<String> = Vec::new();
    let mut zaehler = 0usize;
    for o in ordner {
        app_ordner(o, 0, &mut zaehler, &mut gesehen, &mut aus);
    }
    sortiert(aus)
}

#[cfg(any(target_os = "macos", test))]
fn app_ordner(
    ordner: &Path,
    tiefe: usize,
    zaehler: &mut usize,
    gesehen: &mut Vec<String>,
    aus: &mut Vec<InstallierteApp>,
) {
    let Ok(rd) = std::fs::read_dir(ordner) else {
        return;
    };
    let mut pfade: Vec<PathBuf> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
    pfade.sort();
    for pfad in pfade {
        *zaehler += 1;
        if *zaehler > DATEIEN_MAX {
            return;
        }
        let Some(dn) = pfad.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        let Ok(meta) = std::fs::symlink_metadata(&pfad) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let Some(stamm) = dn.strip_suffix(".app") else {
            // Ordner wie /Applications/Utilities: eine Ebene tiefer lesen, Paketinhalt nie.
            if tiefe < 1 {
                app_ordner(&pfad, tiefe + 1, zaehler, gesehen, aus);
            }
            continue;
        };
        let plist_pfad = pfad.join("Contents").join("Info.plist");
        let Ok(pm) = std::fs::metadata(&plist_pfad) else {
            continue;
        };
        if !pm.is_file() || pm.len() > PLIST_MAX {
            continue;
        }
        let Ok(inhalt) = std::fs::read(&plist_pfad) else {
            continue;
        };
        if let Some(a) = plist_eintrag(stamm, &inhalt)
            && !gesehen.contains(&a.id)
        {
            gesehen.push(a.id.clone());
            aus.push(a);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KATE: &str = "[Desktop Entry]\nType=Application\nName=Kate\nName[de]=Kate DE\nIcon=kate\nExec=kate %U\nCategories=Qt;KDE;Utility;TextEditor;\n";

    #[test]
    fn liest_name_icon_kategorie_ohne_exec() {
        let a = eintrag_lesen("org.kde.kate.desktop", KATE).unwrap();
        assert_eq!(a.id, "org.kde.kate");
        assert_eq!(
            (a.name.as_str(), a.icon.as_str(), a.kategorie.as_str()),
            ("Kate", "kate", "Utility")
        );
        assert_eq!(a.alias, None);
    }

    #[test]
    fn blendet_nodisplay_hidden_und_keine_anwendungen_aus() {
        for extra in ["NoDisplay=true\n", "Hidden=true\n"] {
            assert!(eintrag_lesen("a.desktop", &format!("{KATE}{extra}")).is_none());
        }
        assert!(eintrag_lesen("a.desktop", "[Desktop Entry]\nType=Link\nName=x\n").is_none());
        assert!(
            eintrag_lesen("a.desktop", "[Desktop Entry]\nType=Application\n").is_none(),
            "ohne Name"
        );
        assert!(eintrag_lesen("a.txt", KATE).is_none());
        // NoDisplay in einer anderen Gruppe zaehlt nicht.
        let t = format!("{KATE}[Desktop Action neu]\nNoDisplay=true\n");
        assert!(eintrag_lesen("a.desktop", &t).is_some());
    }

    #[test]
    fn startupwmclass_wird_alias() {
        let t = "[Desktop Entry]\nType=Application\nName=Firefox\nStartupWMClass=Firefox-Esr\n";
        let a = eintrag_lesen("org.mozilla.firefox.desktop", t).unwrap();
        assert_eq!(a.id, "org.mozilla.firefox");
        assert_eq!(a.alias.as_deref(), Some("firefox-esr"));
        let gleich = "[Desktop Entry]\nType=Application\nName=X\nStartupWMClass=X\n";
        assert_eq!(eintrag_lesen("x.desktop", gleich).unwrap().alias, None);
    }

    #[test]
    fn ordner_lesen_gewinnt_der_fruehere_und_sortiert() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(
            a.join("z.desktop"),
            "[Desktop Entry]\nType=Application\nName=Zeta lokal\n",
        )
        .unwrap();
        std::fs::write(
            b.join("z.desktop"),
            "[Desktop Entry]\nType=Application\nName=Zeta system\n",
        )
        .unwrap();
        std::fs::write(
            b.join("a.desktop"),
            "[Desktop Entry]\nType=Application\nName=Alpha\nNoDisplay=true\n",
        )
        .unwrap();
        std::fs::write(
            b.join("m.desktop"),
            "[Desktop Entry]\nType=Application\nName=Mitte\n",
        )
        .unwrap();
        let l = lesen_fuer(System::Linux, &[a, b, d.path().join("fehlt")]);
        let namen: Vec<&str> = l.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(namen, vec!["Mitte", "Zeta lokal"]);
    }

    /// Minimale Shell-Link-Datei mit LinkInfo (lokaler Basispfad + Suffix).
    fn lnk(basis: &str, suffix: &str, unicode: bool) -> Vec<u8> {
        let mut b = vec![0u8; 0x4C];
        b[0] = 0x4C;
        b[0x14] = 0x02; // HasLinkInfo
        let kopf: usize = if unicode { 0x24 } else { 0x1C };
        let enc = |t: &str| -> Vec<u8> {
            if unicode {
                t.encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .chain([0, 0])
                    .collect()
            } else {
                t.bytes().chain([0]).collect()
            }
        };
        let (eb, es) = (enc(basis), enc(suffix));
        let basis_off = kopf;
        let suffix_off = kopf + eb.len();
        let mut li = Vec::new();
        li.extend(0u32.to_le_bytes()); // Groesse (unten)
        li.extend((kopf as u32).to_le_bytes());
        li.extend(1u32.to_le_bytes()); // VolumeIDAndLocalBasePath
        li.extend(0u32.to_le_bytes());
        li.extend((if unicode { 0 } else { basis_off } as u32).to_le_bytes());
        li.extend(0u32.to_le_bytes());
        li.extend((if unicode { 0 } else { suffix_off } as u32).to_le_bytes());
        if unicode {
            li.extend((basis_off as u32).to_le_bytes());
            li.extend((suffix_off as u32).to_le_bytes());
        }
        li.extend(&eb);
        li.extend(&es);
        let n = li.len() as u32;
        li[..4].copy_from_slice(&n.to_le_bytes());
        b.extend(li);
        b
    }

    #[test]
    fn lnk_liefert_name_und_exe_id_ohne_pfad() {
        for uni in [false, true] {
            let a = lnk_eintrag(
                "Google Chrome.lnk",
                &lnk(
                    r"C:\Program Files\Google\Chrome\Application\",
                    "Chrome.exe",
                    uni,
                ),
            )
            .unwrap();
            assert_eq!(a.id, "chrome.exe");
            assert_eq!(a.name, "Google Chrome");
            assert!(!format!("{a:?}").to_lowercase().contains("program files"));
        }
        // Basispfad allein tut es auch
        let a = lnk_eintrag("Editor.lnk", &lnk(r"C:\Windows\notepad.exe", "", false)).unwrap();
        assert_eq!(a.id, "notepad.exe");
    }

    #[test]
    fn lnk_ohne_exe_ziel_oder_kaputt_fehlt() {
        assert!(lnk_eintrag("Doku.lnk", &lnk(r"C:\x\readme.txt", "", false)).is_none());
        assert!(lnk_eintrag("Deinstallieren X.lnk", &lnk(r"C:\x\u.exe", "", false)).is_none());
        assert!(lnk_eintrag("Uninstall X.lnk", &lnk(r"C:\x\u.exe", "", false)).is_none());
        assert!(lnk_eintrag("x.txt", &lnk(r"C:\x\u.exe", "", false)).is_none());
        assert!(lnk_eintrag("x.lnk", b"").is_none());
        assert!(lnk_eintrag("x.lnk", &[0xFF; 200]).is_none());
        let mut abgeschnitten = lnk(r"C:\x\u.exe", "", false);
        abgeschnitten.truncate(0x4C + 10);
        assert!(lnk_eintrag("x.lnk", &abgeschnitten).is_none());
        // Zeiger ausserhalb der Datei: kein Absturz
        let mut boese = lnk(r"C:\x\u.exe", "", false);
        boese[0x4C + 16..0x4C + 20].copy_from_slice(&0xFFFF_FF00u32.to_le_bytes());
        assert!(lnk_eintrag("x.lnk", &boese).is_none());
    }

    #[test]
    fn windows_ordner_rekursiv_erste_id_gewinnt() {
        let d = tempfile::tempdir().unwrap();
        let sub = d.path().join("Zubehoer");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(d.path().join("Zeta.lnk"), lnk(r"C:\a\zeta.exe", "", false)).unwrap();
        std::fs::write(sub.join("Zeta Alt.lnk"), lnk(r"C:\b\zeta.exe", "", false)).unwrap();
        std::fs::write(sub.join("Alpha.lnk"), lnk(r"C:\a\alpha.exe", "", false)).unwrap();
        std::fs::write(sub.join("Kaputt.lnk"), b"x").unwrap();
        let l = lesen_fuer(
            System::Windows,
            &[d.path().to_path_buf(), d.path().join("fehlt")],
        );
        let ids: Vec<&str> = l.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, vec!["alpha.exe", "zeta.exe"]);
        assert_eq!(l[1].name, "Zeta");
    }

    #[test]
    fn standard_ordner_je_system() {
        let env = |n: &str| match n {
            "ProgramData" => Some("C:/PD".into()),
            "APPDATA" => Some("C:/AD".into()),
            "HOME" => Some("/Users/x".into()),
            _ => None,
        };
        let w = standard_ordner_windows(env);
        assert_eq!(w.len(), 2);
        assert!(w[0].starts_with("C:/PD") && w[0].ends_with("Programs"));
        assert!(w[1].starts_with("C:/AD"));
        assert!(standard_ordner_windows(|_| None).is_empty());
        let m = standard_ordner_macos(env);
        assert_eq!(m[0], PathBuf::from("/Applications"));
        assert_eq!(m.last().unwrap(), &PathBuf::from("/Users/x/Applications"));
    }

    const MAC_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.Apple.TextEdit</string>
<key>CFBundleName</key><string>TextEdit</string>
<key>CFBundleExecutable</key><string>TextEdit</string>
<key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
</dict></plist>"#;

    #[test]
    fn plist_xml_und_binaer() {
        let a = plist_eintrag("Ordner", MAC_PLIST.as_bytes()).unwrap();
        assert_eq!(
            (a.id.as_str(), a.name.as_str(), a.kategorie.as_str()),
            ("com.apple.textedit", "TextEdit", "Office")
        );
        let wert = plist::Value::from_reader(std::io::Cursor::new(MAC_PLIST.as_bytes())).unwrap();
        let mut bin = Vec::new();
        plist::to_writer_binary(&mut bin, &wert).unwrap();
        assert!(bin.starts_with(b"bplist"));
        assert_eq!(
            plist_eintrag("Ordner", &bin).unwrap().id,
            "com.apple.textedit"
        );
    }

    #[test]
    fn plist_blendet_hintergrund_apps_und_ohne_id_aus() {
        let mit = |extra: &str| MAC_PLIST.replace("</dict>", &format!("{extra}</dict>"));
        assert!(plist_eintrag("x", mit("<key>LSUIElement</key><true/>").as_bytes()).is_none());
        assert!(
            plist_eintrag(
                "x",
                mit("<key>LSUIElement</key><string>1</string>").as_bytes()
            )
            .is_none()
        );
        assert!(plist_eintrag("x", mit("<key>LSBackgroundOnly</key><true/>").as_bytes()).is_none());
        let ohne =
            "<plist version=\"1.0\"><dict><key>CFBundleName</key><string>X</string></dict></plist>";
        assert!(plist_eintrag("x", ohne.as_bytes()).is_none());
        assert!(plist_eintrag("x", b"kein plist").is_none());
        // Anzeigename hat Vorrang, sonst Ordnername
        let m = mit("<key>CFBundleDisplayName</key><string>Mein Editor</string>");
        assert_eq!(
            plist_eintrag("x", m.as_bytes()).unwrap().name,
            "Mein Editor"
        );
        let nur_id = "<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>a.b</string></dict></plist>";
        assert_eq!(
            plist_eintrag("Mein Ordner", nur_id.as_bytes())
                .unwrap()
                .name,
            "Mein Ordner"
        );
    }

    #[test]
    fn macos_pakete_aus_ordnern() {
        let d = tempfile::tempdir().unwrap();
        let mk = |rel: &str, plist: &str| {
            let c = d.path().join(rel).join("Contents");
            std::fs::create_dir_all(&c).unwrap();
            std::fs::write(c.join("Info.plist"), plist).unwrap();
        };
        mk("TextEdit.app", MAC_PLIST);
        mk(
            "Utilities/Terminal.app",
            &MAC_PLIST
                .replace("com.Apple.TextEdit", "com.apple.Terminal")
                .replace("TextEdit", "Terminal"),
        );
        std::fs::create_dir_all(d.path().join("Leer.app")).unwrap();
        let l = lesen_fuer(System::MacOs, &[d.path().to_path_buf()]);
        let ids: Vec<&str> = l.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, vec!["com.apple.terminal", "com.apple.textedit"]);
    }
}
