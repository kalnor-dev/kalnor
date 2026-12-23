//! Rechte der Kalnor-Ordner beim Start pruefen und reparieren.
//!
//! Datenordner (`KALNOR_DATA`, sonst `~/.local/state/kalnor`) und
//! Konfigurationsordner (`KALNOR_CONFIG`, sonst `~/.config/kalnor`) gehoeren
//! dem Benutzer und tragen keine Gruppen- oder Fremdrechte. Alte Versionen oder
//! andere Werkzeuge koennen sie lockerer angelegt haben.
//!
//! Angefasst werden nur die Wurzel und bekannte Kalnor-Eintraege
//! ([`DATEN_ORDNER`], [`DATEN_DATEIEN`]; im Konfigurationsordner nur die
//! Dateien direkt in der Wurzel), nie ein fremder Baum: zeigt `KALNOR_DATA`
//! versehentlich auf `$HOME` oder ein Projekt, bleibt alles andere unberuehrt.
//! `worktrees` (Projektinhalt) wird hoechstens selbst auf 0700 gesetzt, sein
//! Inhalt nie. Eintraege werden per `openat` mit `O_NOFOLLOW` geoeffnet und per
//! `fchmod` geaendert, es gibt keine Pfad-Rennen und keine Symlink-Folge.
//! Fehler innen werden nur gewarnt. Nur fremder Besitz der Wurzel bricht den
//! Start ab (Exit 2). Wirkt das `chmod` der Wurzel nicht (z. B. CIFS mit
//! `noperm`), wird nicht abgestiegen und nichts gemeldet.

use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::fs::{CWD, Dir, FileType, Mode, OFlags, fchmod, fstat, openat};

use crate::fehler::Fehler;
use crate::konfig;

/// Bekannte Unterordner des Datenordners, die von Kalnor selbst stammen.
pub const DATEN_ORDNER: [&str; 13] = [
    "pid",
    "roh",
    "roh-text",
    "sessions",
    "web",
    "chains",
    "approvals",
    "bilder",
    "local-managed",
    "settings",
    "backups",
    "inventory",
    "hooks",
];
/// Bekannte Dateien des Datenordners (Namensanfang, wegen `-wal`, `-shm`).
pub const DATEN_DATEIEN: [&str; 3] = ["ledger.sqlite", "extern-usage.sqlite", "statusline.stamp"];
/// Projektinhalt: nur der Ordner selbst, nie sein Inhalt.
const PROJEKT_ORDNER: [&str; 2] = ["worktrees", "arbeitskopien"];
const TIEFE_MAX: usize = 8;
const EINTRAEGE_MAX: usize = 200_000;

/// Ergebnis einer Reparatur: Anzahl angepasster Eintraege.
#[derive(Debug, PartialEq, Eq)]
pub struct Reparatur {
    /// Anzahl der auf Nur-Besitzer gesetzten Einträge.
    pub angepasst: usize,
}

#[derive(Clone, Copy)]
enum Umfang {
    Daten,
    Konfig,
}

struct Lauf {
    uid: u32,
    umfang: Umfang,
    angepasst: usize,
    gesehen: usize,
    warnungen: usize,
}

fn eigene_uid() -> u32 {
    rustix::process::getuid().as_raw()
}

fn zu_offen(modus: u32) -> bool {
    modus & 0o077 != 0
}

fn oeffnen_ordner(ordner: &Path) -> std::io::Result<OwnedFd> {
    openat(
        CWD,
        ordner,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)
}

impl Lauf {
    /// Passt einen offenen Eintrag an; `true`, wenn er ein eigener Ordner ist.
    fn eintrag(&mut self, fd: &OwnedFd, ordner: bool) -> bool {
        let Ok(st) = fstat(fd) else {
            return false;
        };
        if st.st_uid != self.uid {
            return false;
        }
        let typ = FileType::from_raw_mode(st.st_mode);
        let modus = st.st_mode & 0o7777;
        let (ist_ordner, ziel) = match typ {
            FileType::Directory if ordner => (true, 0o700),
            FileType::RegularFile if !ordner => (false, modus & 0o700),
            _ => return false,
        };
        if zu_offen(modus) {
            match fchmod(fd, Mode::from_raw_mode(ziel)) {
                Ok(()) => self.angepasst += 1,
                Err(_) => self.warnungen += 1,
            }
        }
        ist_ordner
    }

    fn absteigen(&mut self, ordner_fd: &OwnedFd, tiefe: usize, wurzel: bool) {
        let Ok(dir) = Dir::read_from(ordner_fd) else {
            self.warnungen += 1;
            return;
        };
        for eintrag in dir.flatten() {
            self.gesehen += 1;
            if self.gesehen > EINTRAEGE_MAX {
                self.warnungen += 1;
                return;
            }
            let name_c = eintrag.file_name();
            let Ok(name) = name_c.to_str() else { continue };
            if name == "." || name == ".." {
                continue;
            }
            // Was angefasst wird: Wurzel nach Liste, darunter alles Eigene.
            let (als_ordner, rekursiv) = match (self.umfang, wurzel) {
                (Umfang::Daten, true) => {
                    if DATEN_ORDNER.contains(&name) {
                        (true, true)
                    } else if PROJEKT_ORDNER.contains(&name) {
                        (true, false)
                    } else if DATEN_DATEIEN.iter().any(|d| name.starts_with(d)) {
                        (false, false)
                    } else {
                        continue;
                    }
                }
                (Umfang::Konfig, true) => {
                    if name == "secrets" {
                        (true, true)
                    } else {
                        (false, false)
                    }
                }
                (_, false) => (eintrag.file_type() == FileType::Directory, true),
            };
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
            let flags = if als_ordner {
                flags | OFlags::DIRECTORY
            } else {
                flags
            };
            let fd = match openat(ordner_fd, name_c, flags, Mode::empty()) {
                Ok(fd) => fd,
                Err(rustix::io::Errno::NOENT) => continue,
                Err(_) => {
                    // Symlinks (ELOOP) und Unlesbares werden uebergangen.
                    continue;
                }
            };
            let ist_ordner = self.eintrag(&fd, als_ordner);
            if ist_ordner && rekursiv && tiefe < TIEFE_MAX {
                self.absteigen(&fd, tiefe + 1, false);
            }
        }
    }
}

/// Sichert einen Ordner ab. `Ok(None)`: Ordner fehlt, ist kein Ordner oder
/// nicht oeffenbar. Fehler nur bei fremdem Besitz der Wurzel.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn der Wurzelordner nicht dem aktuellen
/// Benutzer gehört.
pub fn ordner_absichern(ordner: &Path, umfang_konfig: bool) -> Result<Option<Reparatur>, Fehler> {
    let Ok(fd) = oeffnen_ordner(ordner) else {
        return Ok(None);
    };
    let Ok(st) = fstat(&fd) else {
        return Ok(None);
    };
    let uid = eigene_uid();
    if st.st_uid != uid {
        return Err(Fehler::Bedienung(format!(
            "{} gehört nicht dem aktuellen Benutzer (UID {}); Abbruch. Ordner prüfen oder \
             KALNOR_DATA/KALNOR_CONFIG auf einen eigenen Ordner setzen",
            ordner.display(),
            st.st_uid
        )));
    }
    if !zu_offen(st.st_mode & 0o7777) {
        return Ok(Some(Reparatur { angepasst: 0 }));
    }
    if fchmod(&fd, Mode::from_raw_mode(0o700)).is_err() {
        eprintln!(
            "Warnung: Rechte von {} konnten nicht gesetzt werden",
            ordner.display()
        );
        return Ok(Some(Reparatur { angepasst: 0 }));
    }
    // Wirkt das chmod nicht (CIFS noperm), nicht absteigen und nicht melden.
    match fstat(&fd) {
        Ok(neu) if !zu_offen(neu.st_mode & 0o7777) => {}
        _ => return Ok(Some(Reparatur { angepasst: 0 })),
    }
    let mut lauf = Lauf {
        uid,
        umfang: if umfang_konfig {
            Umfang::Konfig
        } else {
            Umfang::Daten
        },
        angepasst: 1,
        gesehen: 0,
        warnungen: 0,
    };
    lauf.absteigen(&fd, 0, true);
    if lauf.warnungen > 0 {
        eprintln!(
            "Warnung: {} Einträge in {} konnten nicht angepasst werden",
            lauf.warnungen,
            ordner.display()
        );
    }
    Ok(Some(Reparatur {
        angepasst: lauf.angepasst,
    }))
}

/// Startpruefung beider Ordner; gibt bei einer Reparatur eine Hinweiszeile aus.
///
/// # Errors
///
/// Gibt Fehler aus [`ordner_absichern`] zurück, wenn einer der Ordner fremdem Besitz gehört.
pub fn start_pruefung() -> Result<(), Fehler> {
    let mut ordner = Vec::new();
    if let Ok(daten) = konfig::daten_verzeichnis_lesend() {
        ordner.push((daten, false));
    }
    if let Some(konfig) = konfig::konfig_verzeichnis() {
        ordner.push((konfig, true));
    }
    for (pfad, ist_konfig) in ordner {
        if let Some(Reparatur { angepasst }) = ordner_absichern(&pfad, ist_konfig)?
            && angepasst > 0
        {
            eprintln!(
                "Hinweis: Rechte von {} waren zu offen; auf Nur-Besitzer gesetzt ({angepasst} Einträge).",
                pfad.display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    fn modus(pfad: &Path) -> u32 {
        fs::metadata(pfad).unwrap().mode() & 0o7777
    }

    fn setze(pfad: &Path, m: u32) {
        fs::set_permissions(pfad, fs::Permissions::from_mode(m)).unwrap();
    }

    #[test]
    fn bekannte_eintraege_werden_repariert_fremdes_nie() {
        let temp = tempfile::tempdir().unwrap();
        let w = temp.path().join("daten");
        for d in ["roh", "sessions/a", "worktrees/s1", "fremd/projekt"] {
            fs::create_dir_all(w.join(d)).unwrap();
        }
        for f in [
            "ledger.sqlite",
            "ledger.sqlite-wal",
            "roh/a.zst",
            "sessions/a/x.json",
            "worktrees/s1/main.rs",
            "fremd/projekt/secret.txt",
            "frei.txt",
        ] {
            fs::write(w.join(f), "x").unwrap();
            setze(&w.join(f), 0o644);
        }
        for d in [
            "roh",
            "sessions",
            "sessions/a",
            "worktrees",
            "worktrees/s1",
            "fremd",
            "fremd/projekt",
        ] {
            setze(&w.join(d), 0o755);
        }
        setze(&w, 0o755);
        let ausserhalb = temp.path().join("aussen.txt");
        fs::write(&ausserhalb, "x").unwrap();
        setze(&ausserhalb, 0o644);
        // Symlinks zeigen ausserhalb des abgesicherten Baums.
        symlink(&ausserhalb, w.join("roh/link")).unwrap();
        symlink(temp.path(), w.join("sessions/dirlink")).unwrap();

        let r = ordner_absichern(&w, false).unwrap().unwrap();
        assert!(r.angepasst >= 7);
        assert_eq!(modus(&w), 0o700);
        for (pfad, erwartet) in [
            ("roh", 0o700),
            ("sessions/a", 0o700),
            ("ledger.sqlite", 0o600),
            ("ledger.sqlite-wal", 0o600),
            ("roh/a.zst", 0o600),
            ("sessions/a/x.json", 0o600),
            // Projektinhalt und fremde Baeume bleiben unberuehrt.
            ("worktrees", 0o700),
            ("worktrees/s1", 0o755),
            ("worktrees/s1/main.rs", 0o644),
            ("fremd", 0o755),
            ("fremd/projekt", 0o755),
            ("fremd/projekt/secret.txt", 0o644),
            ("frei.txt", 0o644),
        ] {
            assert_eq!(modus(&w.join(pfad)), erwartet, "{pfad}");
        }
        assert_eq!(modus(&ausserhalb), 0o644);
        assert_eq!(modus(temp.path()) & 0o700, 0o700);
        // Zweiter Lauf: nichts mehr zu tun, kein Hinweis.
        assert_eq!(
            ordner_absichern(&w, false).unwrap(),
            Some(Reparatur { angepasst: 0 })
        );
    }

    #[test]
    fn konfigordner_fasst_nur_dateien_in_der_wurzel_und_secrets_an() {
        let temp = tempfile::tempdir().unwrap();
        let k = temp.path().join("konfig");
        fs::create_dir_all(k.join("unter")).unwrap();
        fs::create_dir_all(k.join("secrets")).unwrap();
        fs::write(k.join("a.json"), "x").unwrap();
        fs::write(k.join("unter/b.json"), "x").unwrap();
        fs::write(k.join("secrets/mcp.env"), "TOKEN=1\n").unwrap();
        setze(&k, 0o755);
        setze(&k.join("a.json"), 0o644);
        setze(&k.join("unter"), 0o755);
        setze(&k.join("unter/b.json"), 0o644);
        setze(&k.join("secrets"), 0o755);
        setze(&k.join("secrets/mcp.env"), 0o644);
        ordner_absichern(&k, true).unwrap();
        assert_eq!(modus(&k), 0o700);
        assert_eq!(modus(&k.join("a.json")), 0o600);
        assert_eq!(modus(&k.join("secrets")), 0o700);
        assert_eq!(modus(&k.join("secrets/mcp.env")), 0o600);
        assert_eq!(modus(&k.join("unter")), 0o755);
        assert_eq!(modus(&k.join("unter/b.json")), 0o644);
    }

    #[test]
    fn fehlender_ordner_ist_kein_fehler() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(
            ordner_absichern(&temp.path().join("nix"), false).unwrap(),
            None
        );
    }

    #[test]
    fn unlesbarer_eintrag_ist_nur_eine_warnung() {
        let temp = tempfile::tempdir().unwrap();
        let w = temp.path().join("daten");
        fs::create_dir_all(w.join("roh/zu")).unwrap();
        fs::write(w.join("roh/a"), "x").unwrap();
        setze(&w.join("roh/a"), 0o644);
        setze(&w.join("roh/zu"), 0o000);
        setze(&w.join("roh"), 0o755);
        setze(&w, 0o755);
        let r = ordner_absichern(&w, false).unwrap().unwrap();
        assert!(r.angepasst >= 1);
        assert_eq!(modus(&w.join("roh/a")), 0o600);
        setze(&w.join("roh/zu"), 0o700);
    }

    #[test]
    fn symlink_auf_eigenen_ordner_wird_repariert() {
        let temp = tempfile::tempdir().unwrap();
        let ziel = temp.path().join("ziel");
        fs::create_dir(&ziel).unwrap();
        setze(&ziel, 0o775);
        let link = temp.path().join("link");
        symlink(&ziel, &link).unwrap();
        ordner_absichern(&link, false).unwrap();
        assert_eq!(modus(&ziel), 0o700);
    }

    #[test]
    fn fremder_besitz_der_wurzel_bricht_mit_exit_2_ab() {
        if eigene_uid() == 0 {
            return;
        }
        let fehler = ordner_absichern(Path::new("/proc/1"), false).unwrap_err();
        assert_eq!(fehler.exit_code(), 2, "{fehler}");
        assert!(fehler.to_string().contains("gehört nicht"));
        let temp = tempfile::tempdir().unwrap();
        let link = temp.path().join("fremd");
        symlink("/proc/1", &link).unwrap();
        assert_eq!(ordner_absichern(&link, false).unwrap_err().exit_code(), 2);
    }
}
