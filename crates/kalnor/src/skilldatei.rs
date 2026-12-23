//! Fd-basiertes Lesen von Skill-Ordnern: Discovery und `read_skill_file`
//! nutzen denselben Leser. Der Kernel verhindert Symlinks und Ausbruch
//! (`openat2` mit `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS`), gelesen werden nur
//! regulaere Dateien mit genau einem Link, hoechstens 256 KiB.

use std::io::Read;
use std::os::fd::OwnedFd;
use std::path::{Component, Path};

use rustix::fs::{Dir, Mode, OFlags, ResolveFlags, open, openat2};

/// Hoechstgroesse einer Skill-Datei in Bytes.
pub const DATEI_GRENZE: usize = 256 * 1024;

const SICHER: ResolveFlags = ResolveFlags::from_bits_truncate(
    ResolveFlags::BENEATH.bits()
        | ResolveFlags::NO_SYMLINKS.bits()
        | ResolveFlags::NO_MAGICLINKS.bits(),
);

/// Oeffnet einen absoluten Ordnerpfad komponentenweise ohne Symlinks: ein
/// einziger `openat2` ab `/` mit `RESOLVE_NO_SYMLINKS` (gilt fuer jede Komponente).
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn `ordner` nicht absolut ist, `.`/`..` enthält,
/// nicht geöffnet werden kann oder ein Symlink im Pfad liegt.
pub fn skill_wurzel_oeffnen(ordner: &Path) -> Result<OwnedFd, String> {
    let fehl = || "Skill-Ordner nicht lesbar oder Symlink im Pfad".to_owned();
    if !ordner.is_absolute()
        || ordner
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(fehl());
    }
    let relativ = ordner.strip_prefix("/").map_err(|_| fehl())?;
    let wurzel = open(
        "/",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| fehl())?;
    if relativ.as_os_str().is_empty() {
        return Ok(wurzel);
    }
    openat2(
        &wurzel,
        relativ,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        SICHER,
    )
    .map_err(|_| fehl())
}

/// Wie [`skill_datei_lesen_fd`], oeffnet die Wurzel aber selbst.
///
/// # Errors
///
/// Gibt Fehler aus [`skill_wurzel_oeffnen`] oder [`skill_datei_lesen_fd`] zurück.
pub fn skill_datei_lesen(ordner: &Path, relativ: &str) -> Result<String, String> {
    skill_datei_lesen_fd(&skill_wurzel_oeffnen(ordner)?, relativ)
}

/// Unterordner einer Wurzel (ohne Symlinks, ohne Nicht-Ordner wie FIFOs), je
/// als Deskriptor. Eintraege, die keine echten Ordner sind, fehlen.
pub fn unterordner(wurzel: &OwnedFd) -> Vec<(String, OwnedFd)> {
    let Ok(dir) = Dir::read_from(wurzel) else {
        return Vec::new();
    };
    let mut namen: Vec<String> = dir
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().to_str().ok().map(str::to_owned))
        .filter(|n| n != "." && n != "..")
        .collect();
    namen.sort();
    namen
        .into_iter()
        .filter_map(|n| {
            // DIRECTORY lehnt FIFOs und Dateien ab, ohne zu blockieren.
            let fd = openat2(
                wurzel,
                n.as_str(),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
                SICHER,
            )
            .ok()?;
            Some((n, fd))
        })
        .collect()
}

/// Liest eine Datei innerhalb eines Skill-Ordners: relativer Pfad ohne `..`,
/// keine Symlinks, keine Hardlinks (nlink == 1), nur regulaere Dateien
/// (`fstat` nach `open` mit `O_NONBLOCK`), hoechstens 256 KiB, gueltiges UTF-8.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn der Pfad ungültig ist oder die Wurzel verlässt,
/// ein Symlink/Hardlink/Nicht-Regulärdatei vorliegt, die Datei fehlt, zu groß ist
/// oder kein gültiges UTF-8 enthält.
pub fn skill_datei_lesen_fd(wurzel: &OwnedFd, relativ: &str) -> Result<String, String> {
    if relativ.is_empty() || relativ.contains('\0') {
        return Err("Pfad ungültig".to_owned());
    }
    let pfad = Path::new(relativ);
    if pfad.is_absolute() {
        return Err("absolute Pfade sind nicht erlaubt".to_owned());
    }
    if pfad
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err("Pfad verlässt den Skill-Ordner oder ist ungültig".to_owned());
    }
    let fd: OwnedFd = openat2(
        wurzel,
        pfad,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
        SICHER,
    )
    .map_err(|e| {
        use rustix::io::Errno;
        if e == Errno::NOENT {
            "Datei nicht gefunden".to_owned()
        } else if e == Errno::LOOP || e == Errno::XDEV {
            "Symlinks und Pfade außerhalb des Skill-Ordners sind nicht erlaubt".to_owned()
        } else {
            "Datei nicht lesbar".to_owned()
        }
    })?;
    let datei = std::fs::File::from(fd);
    let meta = datei
        .metadata()
        .map_err(|_| "Datei nicht lesbar".to_owned())?;
    if !meta.is_file() {
        return Err("keine reguläre Datei".to_owned());
    }
    if std::os::unix::fs::MetadataExt::nlink(&meta) > 1 {
        return Err("Dateien mit mehreren Hardlinks sind nicht erlaubt".to_owned());
    }
    if meta.len() > DATEI_GRENZE as u64 {
        return Err(format!("Datei ist größer als {} KiB", DATEI_GRENZE / 1024));
    }
    let mut bytes = Vec::new();
    datei
        .take(DATEI_GRENZE as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Datei nicht lesbar".to_owned())?;
    if bytes.len() > DATEI_GRENZE {
        return Err(format!("Datei ist größer als {} KiB", DATEI_GRENZE / 1024));
    }
    String::from_utf8(bytes).map_err(|_| "Datei ist kein UTF-8-Text".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::katalog::skills_laden;
    use std::os::unix::fs::symlink;

    fn skill(wurzel: &Path, name: &str, beschreibung: &str) -> std::path::PathBuf {
        let d = wurzel.join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {beschreibung}\n---\nInhalt"),
        )
        .unwrap();
        d
    }

    fn mkfifo(pfad: &Path) {
        let c = std::ffi::CString::new(pfad.to_str().unwrap()).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            c.as_c_str(),
            rustix::fs::FileType::Fifo,
            Mode::from_bits_truncate(0o600),
            0,
        )
        .unwrap();
    }

    #[test]
    fn discovery_ueberspringt_fifo_hardlink_symlink_ohne_zu_blockieren() {
        let ort = tempfile::tempdir().unwrap();
        let w = ort.path().join("skills");
        std::fs::create_dir(&w).unwrap();
        skill(&w, "gut", "ok");
        // SKILL.md ist eine FIFO.
        let d = w.join("fifo-skill");
        std::fs::create_dir(&d).unwrap();
        mkfifo(&d.join("SKILL.md"));
        // Ordnername ist eine FIFO.
        mkfifo(&w.join("fifo-ordner"));
        // SKILL.md ist ein Hardlink.
        let fremd = ort.path().join("fremd.md");
        std::fs::write(&fremd, "---\nname: hart\ndescription: x\n---\n").unwrap();
        let h = w.join("hart");
        std::fs::create_dir(&h).unwrap();
        std::fs::hard_link(&fremd, h.join("SKILL.md")).unwrap();
        // SKILL.md und Skill-Ordner als Symlink.
        let s = w.join("sym");
        std::fs::create_dir(&s).unwrap();
        symlink(&fremd, s.join("SKILL.md")).unwrap();
        let echt = skill(ort.path(), "echt-woanders", "x");
        symlink(&echt, w.join("ordner-link")).unwrap();
        let start = std::time::Instant::now();
        let skills = skills_laden(std::slice::from_ref(&w)).unwrap();
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "blockiert"
        );
        let namen: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(namen, ["gut"]);
    }

    #[test]
    fn wurzel_mit_symlink_im_pfad_wird_nicht_gelesen() {
        let ort = tempfile::tempdir().unwrap();
        let echt = ort.path().join("echt");
        std::fs::create_dir(&echt).unwrap();
        skill(&echt, "gut", "ok");
        let link = ort.path().join("link");
        symlink(&echt, &link).unwrap();
        // Symlink als letzte Komponente und mitten im Pfad.
        assert!(skill_wurzel_oeffnen(&link).is_err());
        assert!(skill_wurzel_oeffnen(&link.join("gut")).is_err());
        assert!(skills_laden(&[link]).unwrap().is_empty());
        assert_eq!(skills_laden(&[echt]).unwrap().len(), 1);
        assert!(skill_wurzel_oeffnen(Path::new("relativ")).is_err());
    }

    #[test]
    fn fifo_als_datei_wird_vom_leser_abgelehnt() {
        let ort = tempfile::tempdir().unwrap();
        let w = ort.path().join("s");
        std::fs::create_dir(&w).unwrap();
        mkfifo(&w.join("pipe"));
        let e = skill_datei_lesen(&w, "pipe").unwrap_err();
        assert!(e.contains("regul"), "{e}");
    }
}
