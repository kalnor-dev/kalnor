//! Bindung an die geprueften Inhalte statt an Pfade.
//!
//! Die Huelle bindet Dateien ueber ihren Pfad; zwischen Pruefung und Bind koennte ein
//! Prozess des Nutzers die Datei austauschen. Daher:
//!
//! - Ist die Datei und jeder Elternordner bis zur Wurzel fuer den Nutzer nicht
//!   beschreibbar (typisch: der Ollama-Store, Eigentuemer `ollama`), kann ihn kein
//!   Prozess des Nutzers austauschen: der Pfad wird gebunden. Prozesse von `ollama`
//!   und root liegen ausserhalb der Vertrauensgrenze.
//! - Sonst wird aus dem GEPRUEFTEN Deskriptor ein Reflink-Klon in ein privates
//!   Verzeichnis (`KALNOR_DATA/local-managed/models/<Server>/`, 0700/0400) angelegt und
//!   nur der Klon gebunden. Ohne Reflink-Unterstuetzung wird abgelehnt.
//!
//! POSIX-ACLs: hat eine Pfadkomponente ein `system.posix_acl_access`-xattr (oder ist es
//! nicht lesbar), gilt der Pfad als veraenderlich und wird geklont.

use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use rustix::fs::{Mode, OFlags, fstat, openat};
use sha2::{Digest, Sha256};

use super::Kategorie;
use super::ollama::{Geprueft, Ident};

/// Fehler mit Kategorie (Text nur fuer CLI und Log).
pub type BindFehler = (Kategorie, String);

/// Debug-Hilfe fuer Tests: `kopie` kopiert statt zu klonen (tmpfs kennt kein Reflink),
/// `pfad` bindet immer den Pfad (Test der Nachpruefung).
pub const KLON_ENV: &str = "KALNOR_LLAMA_TEST_KLON";

const MELDUNG_OHNE_REFLINK: &str = "Modell liegt in einem beschreibbaren Ordner auf einem Dateisystem ohne Reflink; Datei in einen nur lesbaren Ordner legen oder Ollama-Modell nutzen";

/// Kann der Nutzer (uid, Gruppen) die Datei oder den Ordner veraendern? Im Zweifel ja:
/// Eigentuemer zaehlt immer (chmod), Schreibbit fuer Andere zaehlt auch mit Sticky-Bit.
#[must_use]
pub fn beschreibbar(uid: u32, gruppen: &[u32], besitzer: u32, gruppe: u32, modus: u32) -> bool {
    uid == 0
        || besitzer == uid
        || modus & 0o002 != 0
        || (modus & 0o020 != 0 && gruppen.contains(&gruppe))
}

/// Hat der Pfad eine Zugriffs-ACL? Nur ENODATA/ENOTSUP gelten als "nein"; jeder andere
/// Fehler zaehlt konservativ als "ja".
fn hat_acl(pfad: &Path) -> bool {
    match rustix::fs::getxattr(pfad, "system.posix_acl_access", &mut [0u8; 0]) {
        Ok(_) => true,
        Err(f) => !matches!(f, rustix::io::Errno::NODATA | rustix::io::Errno::NOTSUP),
    }
}

/// Wie [`hat_acl`] fuer einen (auch `O_PATH`-)Deskriptor, ueber `/proc/self/fd`.
fn fd_hat_acl(fd: &OwnedFd) -> bool {
    hat_acl(Path::new(&format!("/proc/self/fd/{}", fd.as_raw_fd())))
}

fn nutzer() -> (u32, Vec<u32>) {
    let uid = rustix::process::geteuid().as_raw();
    let mut gruppen = vec![rustix::process::getegid().as_raw()];
    if let Ok(weitere) = rustix::process::getgroups() {
        gruppen.extend(weitere.iter().map(|g| g.as_raw()));
    }
    (uid, gruppen)
}

/// Ist die Datei samt allen Elternordnern fuer den Nutzer unveraenderlich? Die Kette wird
/// per `openat` mit `O_PATH|O_NOFOLLOW` ab `/` durchlaufen (kein Pfad-Lookup, keine
/// Symlinks); das Ende muss die geprueften dev/ino haben.
///
/// # Errors
/// Gibt eine Fehlerbeschreibung zurueck, wenn der Pfad nicht absolut/kanonisch ist, eine
/// Komponente nicht oeffenbar ist oder die Datei waehrend der Pruefung ersetzt wurde.
pub fn unveraenderlich_fuer_nutzer(pfad: &Path, erwartet: &Ident) -> Result<bool, String> {
    let (uid, gruppen) = nutzer();
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut aktuell: OwnedFd = rustix::fs::open("/", flags | OFlags::DIRECTORY, Mode::empty())
        .map_err(|f| format!("Wurzel nicht oeffenbar: {f}"))?;
    let mut ergebnis = true;
    let pruefen = |fd: &OwnedFd| -> Result<bool, String> {
        let st = fstat(fd).map_err(|f| f.to_string())?;
        Ok(!beschreibbar(uid, &gruppen, st.st_uid, st.st_gid, st.st_mode) && !fd_hat_acl(fd))
    };
    ergebnis &= pruefen(&aktuell)?;
    let komponenten: Vec<_> = pfad.components().collect();
    if !matches!(komponenten.first(), Some(Component::RootDir)) {
        return Err("Pfad nicht absolut".to_owned());
    }
    for komponente in &komponenten[1..] {
        let Component::Normal(name) = komponente else {
            return Err("Pfad nicht kanonisch".to_owned());
        };
        let naechster = openat(&aktuell, *name, flags, Mode::empty())
            .map_err(|f| format!("Pfadkomponente nicht oeffenbar: {f}"))?;
        ergebnis &= pruefen(&naechster)?;
        aktuell = naechster;
    }
    let st = fstat(&aktuell).map_err(|f| f.to_string())?;
    if st.st_dev != erwartet.dev || st.st_ino != erwartet.ino {
        return Err("Modell-Datei wurde waehrend der Pruefung ersetzt".to_owned());
    }
    Ok(ergebnis)
}

/// Ordner der Klone eines Servers.
fn klon_ordner(server: &str) -> Result<PathBuf, String> {
    let wurzel = super::lauf::verzeichnis().map_err(|f| f.to_string())?;
    let ordner = wurzel.join("models").join(server);
    std::fs::create_dir_all(&ordner).map_err(|f| f.to_string())?;
    for p in [wurzel.join("models"), ordner.clone()] {
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700));
    }
    Ok(ordner)
}

fn quell_zeile(i: &Ident) -> String {
    format!("{} {} {} {}", i.dev, i.ino, i.size, i.mtime_ns)
}

/// Entfernt die Klone eines Servers (unter der Server-Sperre).
pub fn klone_entfernen(server: &str) {
    if let Ok(wurzel) = super::lauf::verzeichnis() {
        let models = wurzel.join("models");
        let ende = Instant::now() + std::time::Duration::from_secs(10);
        let _ = mit_sperre(&models, server, ende, None, || {
            let _ = std::fs::remove_dir_all(models.join(server));
        });
    }
}

/// Dateiname des Klons einer Quelle.
fn klon_name(quelle: &Geprueft) -> String {
    let hash = Sha256::digest(quelle.pfad.to_string_lossy().as_bytes());
    let kurz: String = hash.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("{kurz}-{}.gguf", quelle.ident.ino)
}

/// Loescht im Klonordner alles ausser den Klonen (und Marken) der benoetigten Namen.
fn aufraeumen_in(ordner: &Path, behalten: &[String]) {
    let Ok(eintraege) = std::fs::read_dir(ordner) else {
        return;
    };
    for e in eintraege.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        let benoetigt = behalten.iter().any(|b| n == *b || n == format!("{b}.src"));
        if !benoetigt {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Fuehrt `f` unter einer exklusiven Sperre je Server aus (`models/<server>.lock`, ausserhalb
/// des Klonordners). Gilt fuer jeden Einstiegspfad, weil sie hier und nicht beim Aufrufer liegt.
/// Wartet bis `ende` bzw. `abbruch` (Takt 50 ms, siehe `lauf::flock_frist`), sonst Fehler.
fn mit_sperre<T>(
    models: &Path,
    server: &str,
    ende: Instant,
    abbruch: Option<&AtomicBool>,
    f: impl FnOnce() -> T,
) -> Result<T, BindFehler> {
    let sperrfehler = |t: String| (Kategorie::Dateisystem, t);
    std::fs::create_dir_all(models).map_err(|e| sperrfehler(e.to_string()))?;
    let datei = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(models.join(format!("{server}.lock")))
        .map_err(|e| sperrfehler(format!("Klonsperre nicht oeffenbar: {e}")))?;
    if !super::lauf::flock_frist(&datei, ende, abbruch).map_err(|e| sperrfehler(e.to_string()))? {
        let kategorie = if abbruch.is_some_and(|a| a.load(std::sync::atomic::Ordering::Relaxed)) {
            Kategorie::Abgebrochen
        } else {
            Kategorie::KlonsperreBelegt
        };
        return Err((
            kategorie,
            "Klonsperre belegt (Frist abgelaufen oder Start abgebrochen)".to_owned(),
        ));
    }
    Ok(f()) // Sperre faellt mit `datei` am Ende
}

/// Aufraeumen und Binden aller Quellen eines Serverstarts, atomar gegenueber parallelen
/// Starts desselben Servers. Liefert je Quelle Pfad und Identitaet.
///
/// # Errors
/// Gibt [`BindFehler`] zurueck, wenn die Klonsperre belegt oder abgebrochen ist, das
/// Verzeichnis nicht verfuegbar ist oder eine Quelle nicht gebunden bzw. geklont werden kann.
pub fn binden_alle(
    server: &str,
    quellen: &[&Geprueft],
    ende: Instant,
    abbruch: Option<&AtomicBool>,
) -> Result<Vec<(PathBuf, Ident)>, BindFehler> {
    let wurzel = super::lauf::verzeichnis().map_err(|f| (Kategorie::Unbekannt, f.to_string()))?;
    let models = wurzel.join("models");
    mit_sperre(&models, server, ende, abbruch, || {
        aufraeumen(server, quellen);
        quellen.iter().map(|q| binden(server, q)).collect()
    })?
}

/// Einmal pro Serverstart: entfernt fremde und veraltete Klone, behaelt die der
/// benoetigten Quellen (Hauptmodell und Draft).
fn aufraeumen(server: &str, benoetigt: &[&Geprueft]) {
    if let Ok(wurzel) = super::lauf::verzeichnis() {
        let namen: Vec<String> = benoetigt.iter().map(|g| klon_name(g)).collect();
        aufraeumen_in(&wurzel.join("models").join(server), &namen);
    }
}

/// Prueft den KLON selbst (nicht die Quelle): regulaere Datei, Groesse, GGUF-Magic.
fn klon_pruefen(ziel: &Path, groesse: u64) -> Result<Ident, String> {
    let mut datei = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(ziel)
        .map_err(|f| format!("Klon nicht lesbar: {f}"))?;
    let meta = datei.metadata().map_err(|f| f.to_string())?;
    if !meta.is_file() {
        return Err("Klon ist keine regulaere Datei".to_owned());
    }
    if meta.size() != groesse {
        return Err("Klon hat nicht die Groesse der Quelle".to_owned());
    }
    super::ollama::gguf_magic_pruefen(&mut datei, "Klon")?;
    Ok(Ident::aus_meta(&meta))
}

/// Ordnet einen FICLONE-Fehler zu: nur "nicht unterstuetzt" (EOPNOTSUPP, EXDEV, EINVAL,
/// ENOTTY fuer aeltere Dateisysteme) heisst fehlendes Reflink, alles andere (ENOSPC, EIO ...)
/// ist ein Dateisystemfehler.
fn ficlone_fehler(f: rustix::io::Errno) -> BindFehler {
    use rustix::io::Errno;
    if matches!(
        f,
        Errno::OPNOTSUPP | Errno::XDEV | Errno::INVAL | Errno::NOTTY
    ) {
        (
            Kategorie::ReflinkFehlt,
            format!("{MELDUNG_OHNE_REFLINK} ({f})"),
        )
    } else {
        (Kategorie::Dateisystem, format!("Klon fehlgeschlagen ({f})"))
    }
}

fn klonen(server: &str, quelle: &Geprueft) -> Result<(PathBuf, Ident), BindFehler> {
    let io = |t: String| (Kategorie::ModellNichtLesbar, t);
    let ordner = klon_ordner(server).map_err(io)?;
    let name = klon_name(quelle);
    let ziel = ordner.join(&name);
    let marke = ordner.join(format!("{name}.src"));
    // Wiederverwenden, wenn die Quelle dieselbe ist und der Klon selbst noch stimmt.
    if let Ok(gespeichert) = std::fs::read_to_string(&marke)
        && gespeichert.trim() == quell_zeile(&quelle.ident)
        && let Ok(ident) = klon_pruefen(&ziel, quelle.ident.size)
    {
        return Ok((ziel, ident));
    }
    let _ = std::fs::remove_file(&ziel);
    let _ = std::fs::remove_file(&marke);
    let ziel_datei: File = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&ziel)
        .map_err(|f| io(format!("Klon nicht anlegbar: {f}")))?;
    let modus = if cfg!(debug_assertions) {
        std::env::var(KLON_ENV).ok()
    } else {
        None
    };
    let ergebnis: Result<(), BindFehler> = if modus.as_deref() == Some("kopie") {
        let mut quelle_fd = &quelle.datei;
        std::io::Seek::seek(&mut quelle_fd, std::io::SeekFrom::Start(0))
            .and_then(|_| std::io::copy(&mut quelle_fd, &mut &ziel_datei).map(|_| ()))
            .map_err(|f| (Kategorie::Dateisystem, f.to_string()))
    } else {
        rustix::fs::ioctl_ficlone(ziel_datei.as_fd(), quelle.datei.as_fd()).map_err(ficlone_fehler)
    };
    if let Err(fehler) = ergebnis {
        let _ = std::fs::remove_file(&ziel);
        return Err(fehler);
    }
    drop(ziel_datei);
    let fertig = std::fs::set_permissions(&ziel, std::fs::Permissions::from_mode(0o400))
        .map_err(|f| f.to_string())
        .and_then(|()| klon_pruefen(&ziel, quelle.ident.size));
    let ident = match fertig {
        Ok(i) => i,
        Err(f) => {
            let _ = std::fs::remove_file(&ziel);
            return Err((Kategorie::ModellUngueltig, f));
        }
    };
    std::fs::write(&marke, quell_zeile(&quelle.ident)).map_err(|f| io(f.to_string()))?;
    Ok((ziel, ident))
}

/// Liefert Pfad und Identitaet, die in die Huelle gebunden werden.
fn binden(server: &str, quelle: &Geprueft) -> Result<(PathBuf, Ident), BindFehler> {
    let modus = if cfg!(debug_assertions) {
        std::env::var(KLON_ENV).ok()
    } else {
        None
    };
    if modus.as_deref() == Some("pfad")
        || unveraenderlich_fuer_nutzer(&quelle.pfad, &quelle.ident)
            .map_err(|t| (Kategorie::ModellNichtLesbar, t))?
    {
        return Ok((quelle.pfad.clone(), quelle.ident));
    }
    klonen(server, quelle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schreibrechte_je_nutzer() {
        let g = [100u32, 200];
        assert!(!beschreibbar(1000, &g, 0, 0, 0o644));
        assert!(!beschreibbar(1000, &g, 5, 5, 0o755));
        assert!(
            beschreibbar(1000, &g, 1000, 1000, 0o444),
            "Eigentuemer kann chmod"
        );
        assert!(
            beschreibbar(1000, &g, 0, 0, 0o666),
            "Andere duerfen schreiben"
        );
        assert!(
            beschreibbar(1000, &g, 0, 0, 0o1777),
            "Sticky zaehlt konservativ"
        );
        assert!(
            beschreibbar(1000, &g, 0, 200, 0o664),
            "Gruppe mit Mitgliedschaft"
        );
        assert!(
            !beschreibbar(1000, &g, 0, 300, 0o664),
            "Gruppe ohne Mitgliedschaft"
        );
        assert!(beschreibbar(0, &g, 5, 5, 0o400), "root kann alles");
    }

    fn acl_wert() -> Vec<u8> {
        // Version 2, USER_OBJ rw, USER 12345 rw, GROUP_OBJ r, MASK rw, OTHER r.
        let mut v = 2u32.to_le_bytes().to_vec();
        for (tag, perm, id) in [
            (1u16, 6u16, u32::MAX),
            (2, 6, 12345),
            (4, 4, u32::MAX),
            (0x10, 6, u32::MAX),
            (0x20, 4, u32::MAX),
        ] {
            v.extend(tag.to_le_bytes());
            v.extend(perm.to_le_bytes());
            v.extend(id.to_le_bytes());
        }
        v
    }

    #[test]
    fn acl_macht_pfad_veraenderlich() {
        let datei = tempfile::NamedTempFile::new().unwrap();
        assert!(!hat_acl(datei.path()), "ohne ACL");
        if rustix::fs::setxattr(
            datei.path(),
            "system.posix_acl_access",
            &acl_wert(),
            rustix::fs::XattrFlags::empty(),
        )
        .is_err()
        {
            return; // Dateisystem ohne ACL-Unterstuetzung
        }
        assert!(hat_acl(datei.path()), "mit ACL");
        let fd: OwnedFd =
            rustix::fs::open(datei.path(), OFlags::PATH | OFlags::CLOEXEC, Mode::empty()).unwrap();
        assert!(fd_hat_acl(&fd), "mit ACL ueber O_PATH-fd");
        let pfad = std::fs::canonicalize(datei.path()).unwrap();
        assert!(!unveraenderlich_fuer_nutzer(&pfad, &ident_von(&pfad)).unwrap());
    }

    #[test]
    fn sperre_je_server_serialisiert_parallele_starts() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let ordner = tempfile::tempdir().unwrap();
        let innen = AtomicU32::new(0);
        let ueberlappt = AtomicU32::new(0);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let ende = Instant::now() + std::time::Duration::from_secs(30);
                    mit_sperre(ordner.path(), "llama", ende, None, || {
                        if innen.fetch_add(1, Ordering::SeqCst) != 0 {
                            ueberlappt.fetch_add(1, Ordering::SeqCst);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        innen.fetch_sub(1, Ordering::SeqCst);
                    })
                    .unwrap();
                });
            }
        });
        assert_eq!(ueberlappt.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn belegte_sperre_endet_mit_fehler_statt_zu_haengen() {
        let ordner = tempfile::tempdir().unwrap();
        let halter = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(ordner.path().join("llama.lock"))
            .unwrap();
        rustix::fs::flock(&halter, rustix::fs::FlockOperation::LockExclusive).unwrap();
        let t0 = Instant::now();
        let ende = t0 + std::time::Duration::from_millis(200);
        let f = mit_sperre(ordner.path(), "llama", ende, None, || ()).unwrap_err();
        assert!(f.1.contains("Klonsperre belegt"), "{f:?}");
        assert_eq!(f.0, Kategorie::KlonsperreBelegt);
        assert!(t0.elapsed() < std::time::Duration::from_secs(5));
        // Abbruch beendet das Warten vor der Frist.
        let abbruch = AtomicBool::new(true);
        let ende = Instant::now() + std::time::Duration::from_secs(60);
        assert!(mit_sperre(ordner.path(), "llama", ende, Some(&abbruch), || ()).is_err());
        assert!(t0.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn ficlone_fehler_nach_errno() {
        use rustix::io::Errno;
        for e in [Errno::OPNOTSUPP, Errno::XDEV, Errno::INVAL] {
            assert_eq!(ficlone_fehler(e).0, Kategorie::ReflinkFehlt);
        }
        for e in [Errno::NOSPC, Errno::IO, Errno::ACCESS] {
            assert_eq!(ficlone_fehler(e).0, Kategorie::Dateisystem);
        }
    }

    #[test]
    fn klon_wird_selbst_geprueft() {
        let ordner = tempfile::tempdir().unwrap();
        let schreibe = |n: &str, inhalt: &[u8]| {
            let p = ordner.path().join(n);
            std::fs::write(&p, inhalt).unwrap();
            p
        };
        let gut = schreibe("gut.gguf", b"GGUFxxxx");
        assert!(klon_pruefen(&gut, 8).is_ok());
        assert!(klon_pruefen(&gut, 9).unwrap_err().contains("Groesse"));
        let schlecht = schreibe("schlecht.gguf", b"XXXXxxxx");
        assert!(klon_pruefen(&schlecht, 8).unwrap_err().contains("Magic"));
        let link = ordner.path().join("link.gguf");
        std::os::unix::fs::symlink(&gut, &link).unwrap();
        assert!(
            klon_pruefen(&link, 8).is_err(),
            "Symlink wird nicht verfolgt"
        );
    }

    #[test]
    fn aufraeumen_behaelt_alle_benoetigten_klone() {
        let ordner = tempfile::tempdir().unwrap();
        for n in ["a.gguf", "a.gguf.src", "b.gguf", "b.gguf.src", "alt.gguf"] {
            std::fs::write(ordner.path().join(n), "x").unwrap();
        }
        aufraeumen_in(ordner.path(), &["a.gguf".to_owned(), "b.gguf".to_owned()]);
        let mut rest: Vec<String> = std::fs::read_dir(ordner.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        rest.sort();
        assert_eq!(rest, ["a.gguf", "a.gguf.src", "b.gguf", "b.gguf.src"]);
    }

    fn ident_von(p: &Path) -> Ident {
        Ident::aus_meta(&std::fs::metadata(p).unwrap())
    }

    #[test]
    fn kette_erkennt_system_und_eigene_dateien() {
        let eigene = tempfile::NamedTempFile::new().unwrap();
        let pfad = std::fs::canonicalize(eigene.path()).unwrap();
        assert!(!unveraenderlich_fuer_nutzer(&pfad, &ident_von(&pfad)).unwrap());
        if rustix::process::geteuid().as_raw() != 0 {
            let sys = std::fs::canonicalize("/usr/bin/env").unwrap();
            assert!(unveraenderlich_fuer_nutzer(&sys, &ident_von(&sys)).unwrap());
        }
        // Abweichende Identitaet ist ein Fehler.
        let mut falsch = ident_von(&pfad);
        falsch.ino += 1;
        assert!(
            unveraenderlich_fuer_nutzer(&pfad, &falsch)
                .unwrap_err()
                .contains("ersetzt")
        );
        assert!(unveraenderlich_fuer_nutzer(Path::new("relativ"), &falsch).is_err());
    }
}
