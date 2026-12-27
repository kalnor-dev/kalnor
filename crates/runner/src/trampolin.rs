//! Trampolin, das ein Kind in seine Lauf-cgroup eintraegt.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::cgroup::PROZESSGRUPPE_PFAD;

/// Markerargument, an dem ein Binary den Trampolin-Aufruf erkennt.
pub const TRAMPOLIN_MARKER: &str = "__kalnor_trampoline__";

/// Feste Markerzeile, die das Trampolin nach dem cgroup-Beitritt auf stdout
/// schreibt. Der Supervisor liest sie vor dem Start der Pumpen vom selben
/// stdout; sie geht weder an das Ziel noch in den Rohstrom.
pub const TRAMPOLIN_HANDSCHLAG: &[u8] = b"\x1ekalnor-beitritt\n";

/// Erwartet `[programm, MARKER, cgroup_pfad, --, ziel, argumente...]`.
///
/// Schreibt die eigene PID nach `cgroup.procs` und fuehrt dann per `exec`
/// das eigentliche Programm aus. Die Funktion kehrt nie zurueck.
pub fn trampolin_ausfuehren(args: Vec<OsString>) -> ! {
    let mut argumente = args.into_iter();
    let _eigenes = argumente.next();
    let marker = argumente.next();
    if marker
        .as_deref()
        .is_none_or(|wert| wert != TRAMPOLIN_MARKER)
    {
        eprintln!("trampolin: marker argument missing");
        std::process::exit(64);
    }
    let Some(cgroup_wert) = argumente.next() else {
        eprintln!("trampolin: cgroup path missing");
        std::process::exit(64);
    };
    if argumente.next().as_deref() != Some(std::ffi::OsStr::new("--")) {
        eprintln!("trampolin: separator -- missing");
        std::process::exit(64);
    }
    let Some(ziel) = argumente.next() else {
        eprintln!("trampolin: target program missing");
        std::process::exit(64);
    };

    let cgroup_pfad = PathBuf::from(cgroup_wert);
    if cgroup_pfad == Path::new(PROZESSGRUPPE_PFAD) {
        if let Err(fehler) =
            rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL))
        {
            eprintln!("trampolin: set_parent_process_death_signal: {fehler}");
            std::process::exit(64);
        }
        if rustix::process::getppid().is_none_or(|ppid| ppid.as_raw_nonzero().get() == 1) {
            std::process::exit(137);
        }
    } else {
        let pid = std::process::id();
        let inhalt = format!("{pid}\n");
        if let Err(fehler) = fs::write(cgroup_pfad.join("cgroup.procs"), inhalt.as_bytes()) {
            eprintln!("trampolin: write cgroup.procs: {fehler}");
            std::process::exit(64);
        }
    }

    let stdout = io::stdout();
    let mut stdout = stdout.lock();
    if let Err(fehler) = stdout
        .write_all(TRAMPOLIN_HANDSCHLAG)
        .and_then(|()| stdout.flush())
    {
        eprintln!("trampolin: write handshake: {fehler}");
        std::process::exit(64);
    }
    drop(stdout);

    let mut befehl = Command::new(ziel);
    befehl.args(argumente);
    let fehler = befehl.exec();
    eprintln!("trampolin: exec failed: {fehler}");
    std::process::exit(126);
}
