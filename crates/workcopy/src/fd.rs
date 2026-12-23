//! Deskriptorbasierter Zugriff auf `basis` und `oben`.
//!
//! Jeder Zugriff unter einem der beiden Baeume laeuft relativ zu einem
//! Verzeichnis-Deskriptor mit `openat2` und
//! `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS`. Dateien
//! werden mit `O_NOFOLLOW | O_NONBLOCK` geoeffnet und per `fstat` als regulaer
//! bestaetigt. Es gibt keinen Pfad-Zugriff auf diese Baeume.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, ResolveFlags, Stat, fchmod, fgetxattr, fstat, open,
    openat, openat2, statat, unlinkat,
};
use rustix::io::Errno;
use sha2::{Digest, Sha256};

use crate::aenderungen::Identitaet;
use crate::fehler::ArbeitskopieFehler;

/// Aufloesungsregeln fuer jeden Zugriff unter einer Wurzel.
pub(crate) const AUFLOESUNG: ResolveFlags = ResolveFlags::BENEATH
    .union(ResolveFlags::NO_SYMLINKS)
    .union(ResolveFlags::NO_MAGICLINKS);

/// Hoechstgroesse einer zu uebernehmenden oder zu lesenden Datei (1 GiB).
pub(crate) const MAX_DATEIGROESSE: u64 = 1 << 30;

const PUFFER: usize = 64 * 1024;

pub(crate) fn io_fehler(fehler: Errno) -> ArbeitskopieFehler {
    ArbeitskopieFehler::Io(io::Error::from(fehler).to_string())
}

/// Fehler, die beim Lesen "nicht gefunden" bedeuten (Symlink, fehlend,
/// falscher Typ, Ausbruchsversuch).
pub(crate) fn weich(fehler: Errno) -> bool {
    matches!(
        fehler,
        Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::XDEV | Errno::ISDIR | Errno::NXIO
    )
}

/// Zaehler besuchter Eintraege mit fester Obergrenze.
pub(crate) struct Grenzen {
    besucht: usize,
    max: usize,
}

impl Grenzen {
    pub(crate) fn neu(max: usize) -> Self {
        Self { besucht: 0, max }
    }

    pub(crate) fn besuche(&mut self) -> Result<(), ArbeitskopieFehler> {
        self.besucht += 1;
        if self.besucht > self.max {
            return Err(ArbeitskopieFehler::Grenze(format!(
                "mehr als {} besuchte Einträge",
                self.max
            )));
        }
        Ok(())
    }
}

/// Art eines Eintrags laut `lstat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Knoten {
    Datei,
    Ordner,
    Symlink,
    Whiteout,
    Sonder,
}

pub(crate) fn klassifiziere(st: &Stat) -> Knoten {
    match FileType::from_raw_mode(st.st_mode) {
        FileType::RegularFile => Knoten::Datei,
        FileType::Directory => Knoten::Ordner,
        FileType::Symlink => Knoten::Symlink,
        FileType::CharacterDevice if st.st_rdev == 0 => Knoten::Whiteout,
        _ => Knoten::Sonder,
    }
}

/// Oeffnet eine Wurzel (`basis`, `oben`, `arbeit`) einmalig per Pfad.
pub(crate) fn oeffne_wurzel(pfad: &Path, nofollow: bool) -> Result<OwnedFd, ArbeitskopieFehler> {
    let mut flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    if nofollow {
        flags |= OFlags::NOFOLLOW;
    }
    open(pfad, flags, Mode::empty()).map_err(io_fehler)
}

/// Oeffnet eine absolute Wurzel ohne Symlink in irgendeiner Komponente: ein
/// einziger `openat2` ab `/` mit `RESOLVE_NO_SYMLINKS` (wie die Skill-Wurzeln).
pub(crate) fn oeffne_wurzel_sicher(pfad: &Path) -> Result<OwnedFd, ArbeitskopieFehler> {
    let ungueltig = |grund: &str| ArbeitskopieFehler::Bedienung(grund.to_owned());
    if !pfad.is_absolute()
        || pfad.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err(ungueltig(
            "Wurzel muss ein absoluter Pfad ohne . und .. sein",
        ));
    }
    let relativ = pfad
        .strip_prefix("/")
        .map_err(|_| ungueltig("Wurzel muss absolut sein"))?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let start = open("/", flags, Mode::empty()).map_err(io_fehler)?;
    if relativ.as_os_str().is_empty() {
        return Ok(start);
    }
    openat2(&start, relativ, flags, Mode::empty(), AUFLOESUNG).map_err(io_fehler)
}

/// `openat2` relativ zu `dir` mit den Aufloesungsregeln.
pub(crate) fn oeffne_unter(
    dir: BorrowedFd<'_>,
    name: &OsStr,
    flags: OFlags,
    mode: Mode,
) -> Result<OwnedFd, Errno> {
    openat2(
        dir,
        name,
        flags | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        mode,
        AUFLOESUNG,
    )
}

pub(crate) fn oeffne_ordner(dir: BorrowedFd<'_>, name: &OsStr) -> Result<OwnedFd, Errno> {
    oeffne_unter(dir, name, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())
}

/// Oeffnet eine regulaere Datei; `None`, wenn es keine ist.
pub(crate) fn oeffne_regulaer(
    dir: BorrowedFd<'_>,
    name: &OsStr,
) -> Result<Option<(File, Stat)>, Errno> {
    let fd = oeffne_unter(dir, name, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty())?;
    let st = fstat(&fd)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Ok(None);
    }
    Ok(Some((File::from(fd), st)))
}

/// Wie [`oeffne_regulaer`], lehnt aber Dateien mit mehr als einem Hardlink ab
/// (`st_nlink != 1`): ein Hardlink im Projektordner koennte auf eine fremde
/// Datei zeigen. Nur fuer reine Lesepfade (Ergebnisse, Vorschau); Aenderungsermittlung
/// und Uebernehmen nutzen bewusst [`oeffne_regulaer`], weil Projektdateien
/// legitim mehrfach verlinkt sein koennen.
pub(crate) fn oeffne_regulaer_einzeln(
    dir: BorrowedFd<'_>,
    name: &OsStr,
) -> Result<Option<(File, Stat)>, Errno> {
    Ok(oeffne_regulaer(dir, name)?.filter(|(_, st)| st.st_nlink == 1))
}

/// Zweiter Deskriptor auf denselben Ordner.
pub(crate) fn dupliziere_ordner(dir: BorrowedFd<'_>) -> Result<OwnedFd, ArbeitskopieFehler> {
    openat(
        dir,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io_fehler)
}

/// `lstat` eines einzelnen Namens; `None`, wenn er fehlt.
pub(crate) fn lstat(dir: BorrowedFd<'_>, name: &OsStr) -> Result<Option<Stat>, Errno> {
    match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => Ok(Some(st)),
        Err(Errno::NOENT | Errno::NOTDIR) => Ok(None),
        Err(fehler) => Err(fehler),
    }
}

/// Oeffnet einen Pfad Bestandteil fuer Bestandteil (jeder Schritt mit
/// `openat2`); die Pfadlaenge ist damit nicht durch `PATH_MAX` begrenzt.
pub(crate) fn oeffne_kette(
    wurzel: BorrowedFd<'_>,
    komponenten: &[OsString],
    letzte: OFlags,
) -> Result<OwnedFd, Errno> {
    let Some((letzter, vorn)) = komponenten.split_last() else {
        return openat(
            wurzel,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        );
    };
    let mut aktuell: Option<OwnedFd> = None;
    for name in vorn {
        let eltern = aktuell.as_ref().map_or(wurzel, AsFd::as_fd);
        let kind = oeffne_ordner(eltern, name)?;
        aktuell = Some(kind);
    }
    let eltern = aktuell.as_ref().map_or(wurzel, AsFd::as_fd);
    oeffne_unter(eltern, letzter, letzte, Mode::empty())
}

/// Oeffnet den Elternordner einer Kette (alle Bestandteile ausser dem letzten).
pub(crate) fn oeffne_eltern(
    wurzel: BorrowedFd<'_>,
    komponenten: &[OsString],
) -> Result<OwnedFd, Errno> {
    let vorn = &komponenten[..komponenten.len().saturating_sub(1)];
    oeffne_kette(wurzel, vorn, OFlags::RDONLY | OFlags::DIRECTORY)
}

/// Liest alle Namen eines Ordners (ohne `.` und `..`) und zaehlt sie gegen die
/// Grenze.
pub(crate) fn lies_namen(
    dir: BorrowedFd<'_>,
    grenzen: &mut Grenzen,
) -> Result<Vec<OsString>, ArbeitskopieFehler> {
    let mut leser = Dir::read_from(dir).map_err(io_fehler)?;
    let mut namen = Vec::new();
    while let Some(eintrag) = leser.read() {
        let eintrag = eintrag.map_err(io_fehler)?;
        let roh = eintrag.file_name().to_bytes();
        if roh == b"." || roh == b".." {
            continue;
        }
        grenzen.besuche()?;
        namen.push(OsStr::from_bytes(roh).to_os_string());
    }
    Ok(namen)
}

/// Ist die Overlay-Marke `user.overlay.opaque=y` gesetzt?
pub(crate) fn ist_opaque(dir: BorrowedFd<'_>) -> bool {
    let mut puffer = [0_u8; 8];
    match fgetxattr(dir, "user.overlay.opaque", &mut puffer[..]) {
        Ok(laenge) => &puffer[..laenge] == b"y",
        Err(_) => false,
    }
}

/// Zeitpunkt der juengsten Aenderung (mtime oder ctime) in Nanosekunden.
pub(crate) fn juengste_nanos(st: &Stat) -> i64 {
    let mtime = st
        .st_mtime
        .saturating_mul(1_000_000_000)
        .saturating_add(st.st_mtime_nsec as i64);
    let ctime = st
        .st_ctime
        .saturating_mul(1_000_000_000)
        .saturating_add(st.st_ctime_nsec as i64);
    mtime.max(ctime)
}

/// Namen als Text; ungueltige Bytes werden eindeutig ersetzt. Zweiter Wert:
/// true, wenn der Name gueltiges UTF-8 ist.
pub(crate) fn name_text(name: &OsStr) -> (String, bool) {
    match std::str::from_utf8(name.as_bytes()) {
        Ok(text) => (text.to_owned(), true),
        Err(_) => {
            let mut ergebnis = String::new();
            for byte in name.as_bytes() {
                if byte.is_ascii() {
                    ergebnis.push(*byte as char);
                } else {
                    ergebnis.push_str(&format!("\u{fffd}{byte:02x}"));
                }
            }
            (ergebnis, false)
        }
    }
}

fn fuelle(datei: &mut File, puffer: &mut [u8]) -> io::Result<usize> {
    let mut gelesen = 0;
    while gelesen < puffer.len() {
        let n = datei.read(&mut puffer[gelesen..])?;
        if n == 0 {
            break;
        }
        gelesen += n;
    }
    Ok(gelesen)
}

/// Gestreamter Inhaltsvergleich zweier Dateien.
pub(crate) fn inhalt_gleich(a: &mut File, b: &mut File) -> io::Result<bool> {
    let mut puffer_a = vec![0_u8; PUFFER];
    let mut puffer_b = vec![0_u8; PUFFER];
    loop {
        let na = fuelle(a, &mut puffer_a)?;
        let nb = fuelle(b, &mut puffer_b)?;
        if na != nb || puffer_a[..na] != puffer_b[..nb] {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// SHA-256 (hex) eines Byte-Ausschnitts.
pub(crate) fn sha256_bytes(daten: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(daten);
    hex(hasher.finalize().as_ref())
}

/// Groesse und SHA-256 (hex) einer Datei, gestreamt und begrenzt.
pub(crate) fn hash_datei(datei: &mut File) -> io::Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut puffer = vec![0_u8; PUFFER];
    let mut summe = 0_u64;
    loop {
        let n = datei.read(&mut puffer)?;
        if n == 0 {
            break;
        }
        summe += n as u64;
        if summe > MAX_DATEIGROESSE {
            return Err(io::Error::other("Datei überschreitet die Größengrenze"));
        }
        hasher.update(&puffer[..n]);
    }
    let digest = hasher.finalize();
    Ok((summe, hex(digest.as_ref())))
}

/// Kopiert gestreamt und liefert Groesse und SHA-256 (hex) der Kopie.
pub(crate) fn kopiere_mit_hash(
    quelle: &mut impl Read,
    ziel: &mut File,
) -> io::Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut puffer = vec![0_u8; PUFFER];
    let mut summe = 0_u64;
    loop {
        let n = quelle.read(&mut puffer)?;
        if n == 0 {
            break;
        }
        summe += n as u64;
        if summe > MAX_DATEIGROESSE {
            return Err(io::Error::other("Datei überschreitet die Größengrenze"));
        }
        hasher.update(&puffer[..n]);
        ziel.write_all(&puffer[..n])?;
    }
    let digest = hasher.finalize();
    Ok((summe, hex(digest.as_ref())))
}

/// Liest hoechstens `max_bytes`; zweiter Wert: true, wenn die Datei groesser ist.
pub(crate) fn lies_begrenzt(datei: File, max_bytes: u64) -> io::Result<(Vec<u8>, bool)> {
    let mut puffer = Vec::new();
    datei
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut puffer)?;
    let zu_gross = puffer.len() as u64 > max_bytes;
    Ok((puffer, zu_gross))
}

/// Oeffnet einen Unterordner zum Loeschen; setzt fehlende Rechte (z. B. Modus
/// 000 von overlayfs) ueber den Deskriptor zurueck.
pub(crate) fn oeffne_ordner_erzwungen(dir: BorrowedFd<'_>, name: &OsStr) -> Result<OwnedFd, Errno> {
    let fd = match oeffne_ordner(dir, name) {
        Ok(fd) => fd,
        Err(Errno::ACCESS) => {
            // O_PATH-Deskriptor und chmod ueber den Magic-Link dieses
            // Deskriptors: trifft genau den geoeffneten Ordner, nie einen Symlink.
            let pfad_fd = oeffne_unter(dir, name, OFlags::PATH | OFlags::DIRECTORY, Mode::empty())?;
            let pfad = format!("/proc/self/fd/{}", pfad_fd.as_raw_fd());
            std::fs::set_permissions(pfad, std::fs::Permissions::from_mode(0o700)).map_err(
                |fehler| {
                    fehler
                        .raw_os_error()
                        .map_or(Errno::ACCESS, Errno::from_raw_os_error)
                },
            )?;
            oeffne_ordner(dir, name)?
        }
        Err(fehler) => return Err(fehler),
    };
    let _ = fchmod(&fd, Mode::from_raw_mode(0o700));
    Ok(fd)
}

/// Loescht den gesamten Inhalt eines Ordners, iterativ und deskriptorbasiert
/// (kein Pfad, keine Rekursion; funktioniert auch bei tausenden Ebenen).
/// Liefert die Zahl der geloeschten Nicht-Ordner.
pub(crate) fn leere_ordner(wurzel: BorrowedFd<'_>) -> Result<u64, ArbeitskopieFehler> {
    struct Rahmen {
        name: OsString,
        dev: u64,
        ino: u64,
        eltern_dev: u64,
        eltern_ino: u64,
    }
    let mut anzahl = 0_u64;
    let mut aktuell: OwnedFd = openat(
        wurzel,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io_fehler)?;
    let _ = fchmod(&aktuell, Mode::from_raw_mode(0o700));
    let mut stapel: Vec<Rahmen> = Vec::new();
    loop {
        match leere_eine_ebene(aktuell.as_fd(), &mut anzahl)? {
            Some(name) => {
                let eltern_st = fstat(&aktuell).map_err(io_fehler)?;
                let kind = oeffne_ordner_erzwungen(aktuell.as_fd(), &name).map_err(io_fehler)?;
                let st = fstat(&kind).map_err(io_fehler)?;
                stapel.push(Rahmen {
                    name,
                    dev: st.st_dev as u64,
                    ino: st.st_ino as u64,
                    eltern_dev: eltern_st.st_dev as u64,
                    eltern_ino: eltern_st.st_ino as u64,
                });
                aktuell = kind;
            }
            None => {
                let Some(rahmen) = stapel.pop() else {
                    break;
                };
                let eltern = openat(
                    &aktuell,
                    "..",
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(io_fehler)?;
                let eltern_st = fstat(&eltern).map_err(io_fehler)?;
                let kind_st =
                    statat(&eltern, &rahmen.name, AtFlags::SYMLINK_NOFOLLOW).map_err(io_fehler)?;
                if eltern_st.st_dev as u64 != rahmen.eltern_dev
                    || eltern_st.st_ino as u64 != rahmen.eltern_ino
                    || kind_st.st_dev as u64 != rahmen.dev
                    || kind_st.st_ino as u64 != rahmen.ino
                {
                    return Err(ArbeitskopieFehler::Io(
                        "Ordner wurde während des Löschens ausgetauscht".to_owned(),
                    ));
                }
                unlinkat(&eltern, &rahmen.name, AtFlags::REMOVEDIR).map_err(io_fehler)?;
                aktuell = eltern;
            }
        }
    }
    Ok(anzahl)
}

/// Loescht alle Nicht-Ordner einer Ebene und liefert den ersten Unterordner.
fn leere_eine_ebene(
    dir: BorrowedFd<'_>,
    anzahl: &mut u64,
) -> Result<Option<OsString>, ArbeitskopieFehler> {
    let mut leser = Dir::read_from(dir).map_err(io_fehler)?;
    while let Some(eintrag) = leser.read() {
        let eintrag = eintrag.map_err(io_fehler)?;
        let roh = eintrag.file_name().to_bytes();
        if roh == b"." || roh == b".." {
            continue;
        }
        let name = OsStr::from_bytes(roh).to_os_string();
        let Some(st) = lstat(dir, &name).map_err(io_fehler)? else {
            continue;
        };
        if klassifiziere(&st) == Knoten::Ordner {
            return Ok(Some(name));
        }
        unlinkat(dir, &name, AtFlags::empty()).map_err(io_fehler)?;
        *anzahl += 1;
    }
    Ok(None)
}

/// Loescht einen Eintrag (Datei, Symlink, Sonderdatei oder ganzer Ordner)
/// unterhalb von `eltern`. Fehlendes ist kein Fehler.
pub(crate) fn loesche_eintrag(
    eltern: BorrowedFd<'_>,
    name: &OsStr,
) -> Result<(), ArbeitskopieFehler> {
    let Some(st) = lstat(eltern, name).map_err(io_fehler)? else {
        return Ok(());
    };
    if klassifiziere(&st) == Knoten::Ordner {
        let kind = oeffne_ordner_erzwungen(eltern, name).map_err(io_fehler)?;
        leere_ordner(kind.as_fd())?;
        drop(kind);
        unlinkat(eltern, name, AtFlags::REMOVEDIR).map_err(io_fehler)
    } else {
        unlinkat(eltern, name, AtFlags::empty()).map_err(io_fehler)
    }
}

// Die Feldtypen von `Stat` unterscheiden sich je Plattform.
#[allow(clippy::unnecessary_cast)]
pub(crate) fn identitaet(st: &Stat) -> Identitaet {
    Identitaet {
        ino: st.st_ino as u64,
        mtime: (st.st_mtime as i64, st.st_mtime_nsec as i64),
        ctime: (st.st_ctime as i64, st.st_ctime_nsec as i64),
    }
}
