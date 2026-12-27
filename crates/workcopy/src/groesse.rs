//! Groesse eines Ordners, deskriptorbasiert und ohne Symlinks zu folgen.
//!
//! Der Baum gilt als boesartig und kann sich waehrend des Durchlaufs aendern
//! (Ordner gegen Symlink getauscht). Deshalb laeuft der Durchlauf wie alle
//! Zugriffe dieses Crates ueber Verzeichnis-Deskriptoren (siehe [`crate::fd`]):
//! `openat2` mit `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS`, iterativ statt
//! rekursiv, mit Besuchsgrenze.

use std::ffi::OsString;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;

use rustix::fs::{Mode, OFlags, open};
use rustix::io::Errno;

use crate::fd::{
    Grenzen, Knoten, io_fehler, klassifiziere, lies_namen, lstat, oeffne_ordner_erzwungen, weich,
};
use crate::fehler::ArbeitskopieFehler;

/// Summe der Dateigroessen (`st_size` jedes Nicht-Ordners, Symlinks als
/// Link selbst) unter `wurzel`. Ein fehlender `wurzel`-Ordner zaehlt als leer.
/// Mehr als `max_besucht` Eintraege ergeben [`ArbeitskopieFehler::Grenze`];
/// ein Symlink als `wurzel` ist ein Fehler. Ordner ohne Rechte werden ueber
/// den Deskriptor geoeffnet (wie beim Verwerfen), damit sich darin nichts
/// verstecken kann.
///
/// # Errors
///
/// Liefert [`ArbeitskopieFehler::Grenze`], wenn mehr als `max_besucht`
/// Eintraege besucht werden, oder [`ArbeitskopieFehler::Io`] bei
/// Dateisystemfehlern (einschliesslich Symlink als `wurzel`).
pub fn ordner_groesse(wurzel: &Path, max_besucht: usize) -> Result<u64, ArbeitskopieFehler> {
    let start = match open(
        wurzel,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(0),
        Err(fehler) => return Err(io_fehler(fehler)),
    };
    let mut grenzen = Grenzen::neu(max_besucht);
    let mut summe: u64 = 0;
    let namen = lies_namen(start.as_fd(), &mut grenzen)?;
    let mut stapel: Vec<(OwnedFd, Vec<OsString>)> = vec![(start, namen)];
    while let Some((fd, namen)) = stapel.last_mut() {
        let Some(name) = namen.pop() else {
            stapel.pop();
            continue;
        };
        let Some(st) = lstat(fd.as_fd(), &name).map_err(io_fehler)? else {
            continue;
        };
        if klassifiziere(&st) != Knoten::Ordner {
            summe = summe.saturating_add(st.st_size as u64);
            continue;
        }
        match oeffne_ordner_erzwungen(fd.as_fd(), &name) {
            Ok(kind) => {
                let unter = lies_namen(kind.as_fd(), &mut grenzen)?;
                stapel.push((kind, unter));
            }
            // Zwischen lstat und open gegen einen Symlink getauscht: nicht folgen.
            Err(fehler) if weich(fehler) => {}
            Err(fehler) => return Err(io_fehler(fehler)),
        }
    }
    Ok(summe)
}
