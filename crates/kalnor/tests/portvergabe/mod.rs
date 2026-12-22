//! Gemeinsame Testhilfe: freie TCP-Ports fuer Server, die der Test nicht selbst bindet
//! (verwaltete llama.cpp-Server, Neustart der Arbeitsflaeche auf demselben Port).
//!
//! Das Muster "Port 0 binden, Port merken, Socket schliessen" ist ein Rennen: der Kernel
//! vergibt den eben freigegebenen Port an den naechsten Prozess, der Port 0 bindet, etwa an
//! `kalnor web --port 0` eines parallelen Tests. Der spaetere Start findet den Port dann
//! belegt (`llama:busy`). Deshalb kommen die Ports aus einem Fenster unterhalb von
//! `ip_local_port_range`: dort vergibt der Kernel weder fuer Port 0 noch fuer ausgehende
//! Verbindungen. Tests und parallele Testprozesse desselben Benutzers stimmen sich ueber eine
//! Sperrdatei je Port ab (`flock`); die Sperre haelt bis zum Ende des Testprozesses.
//!
//! Der Sperrordner gehoert dem Benutzer allein (`kalnor-test-ports-<uid>`, Modus 0700, per
//! `O_NOFOLLOW` geoeffnet und per `fstat` geprueft); die Sperrdateien entstehen relativ zu
//! diesem Deskriptor. Fremde Benutzer koennen ihn weder sperren noch Dateien darin tauschen.
//! Tests verschiedener Benutzer stimmen sich nicht ab; einen bereits lauschenden Port erkennt
//! die Bind-Probe in [`freier_port`].

use std::io::ErrorKind;
use std::net::TcpListener;
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::sync::Mutex;

use rustix::fs::{
    FlockOperation::NonBlockingLockExclusive, Mode, OFlags, flock, fstat, open, openat,
};

/// Gehaltene Portsperren; der Kernel gibt sie mit dem Ende des Testprozesses frei.
static GEHALTEN: Mutex<Vec<OwnedFd>> = Mutex::new(Vec::new());

/// Breite des Fensters unterhalb des ephemeren Bereichs.
const FENSTER: u16 = 8192;

/// Untergrenze des ephemeren Bereichs (Port 0 und ausgehende Verbindungen).
fn ephemer_untergrenze() -> u16 {
    std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .ok()
        .and_then(|text| text.split_whitespace().next()?.parse().ok())
        .unwrap_or(32768)
}

/// Ein Port, den kein anderer Test und kein Port-0-Bind bekommt, solange der Testprozess lebt.
pub fn freier_port() -> u16 {
    let oben = ephemer_untergrenze();
    let unten = oben.saturating_sub(FENSTER).max(1024);
    assert!(
        unten < oben,
        "kein Portfenster unterhalb von ip_local_port_range ({oben})"
    );
    let uid = rustix::process::geteuid().as_raw();
    let pfad = std::env::temp_dir().join(format!("kalnor-test-ports-{uid}"));
    let ordner = eigener_ordner(&pfad, uid)
        .unwrap_or_else(|f| panic!("Sperrordner für Testports {}: {f}", pfad.display()));
    let mut gehalten = GEHALTEN.lock().unwrap_or_else(|e| e.into_inner());
    let anzahl = u32::from(oben - unten);
    // Verschiedene Prozesse beginnen an verschiedenen Stellen: weniger Sperrversuche.
    let start = std::process::id()
        .wrapping_mul(7919)
        .wrapping_add(u32::try_from(gehalten.len()).unwrap_or(0));
    for schritt in 0..anzahl {
        let port = unten + u16::try_from(start.wrapping_add(schritt) % anzahl).unwrap();
        let datei = openat(
            &ordner,
            format!("{port}.lock"),
            OFlags::CREATE | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .expect("Sperrdatei für Testport");
        if flock(&datei, NonBlockingLockExclusive).is_err() {
            continue;
        }
        // Ein Dienst ausserhalb der Tests kann den Port fest belegen.
        if TcpListener::bind(("127.0.0.1", port)).is_err() {
            continue;
        }
        gehalten.push(datei);
        return port;
    }
    panic!("kein freier Testport zwischen {unten} und {oben}");
}

/// Legt `pfad` mit Modus 0700 an oder nimmt den vorhandenen Ordner, wenn er ein echtes
/// Verzeichnis (kein Link) ist, `uid` gehoert und genau Modus 0700 hat.
fn eigener_ordner(pfad: &Path, uid: u32) -> Result<OwnedFd, String> {
    match std::fs::DirBuilder::new().mode(0o700).create(pfad) {
        Err(f) if f.kind() != ErrorKind::AlreadyExists => return Err(f.to_string()),
        _ => {}
    }
    let fd = open(
        pfad,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|f| format!("nicht als Verzeichnis ohne Link zu öffnen: {f}"))?;
    let st = fstat(&fd).map_err(|f| f.to_string())?;
    if st.st_uid != uid || st.st_mode & 0o777 != 0o700 {
        return Err(format!(
            "gehört UID {} mit Modus {:o}, erwartet UID {uid} mit Modus 700",
            st.st_uid,
            st.st_mode & 0o777
        ));
    }
    Ok(fd)
}

#[test]
fn portvergabe_nimmt_nur_den_eigenen_sperrordner() {
    use std::os::unix::fs::PermissionsExt;
    let uid = rustix::process::geteuid().as_raw();
    let basis = tempfile::tempdir().unwrap();
    // Neu angelegt: 0700 und angenommen.
    let neu = basis.path().join("neu");
    eigener_ordner(&neu, uid).unwrap();
    let modus = std::fs::metadata(&neu).unwrap().permissions().mode();
    assert_eq!(modus & 0o777, 0o700);
    // Ein fremder Besitzer wird abgelehnt (anderer Benutzer als Besitzer simuliert).
    let fremd = eigener_ordner(&neu, uid.wrapping_add(1)).unwrap_err();
    assert!(fremd.contains("gehört UID"), "{fremd}");
    // Vorhanden, aber fuer Gruppe und andere offen (umask 022): abgelehnt.
    let offen = basis.path().join("offen");
    std::fs::create_dir(&offen).unwrap();
    std::fs::set_permissions(&offen, std::fs::Permissions::from_mode(0o755)).unwrap();
    let f = eigener_ordner(&offen, uid).unwrap_err();
    assert!(f.contains("Modus 755"), "{f}");
    // Ein Link auf einen passenden Ordner wird nicht verfolgt.
    let link = basis.path().join("link");
    std::os::unix::fs::symlink(&neu, &link).unwrap();
    let f = eigener_ordner(&link, uid).unwrap_err();
    assert!(f.contains("ohne Link"), "{f}");
}
