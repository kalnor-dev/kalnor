//! Seccomp-Filter fuer die aeussere Sandbox (bwrap `--seccomp <fd>`).
//!
//! Das Programm ist klassisches BPF (`struct sock_filter`: `code: u16`,
//! `jt: u8`, `jf: u8`, `k: u32`, native Byte-Reihenfolge) und wird in sicherem
//! Rust erzeugt. Ablauf: Architektur pruefen (fremde Architektur:
//! `SECCOMP_RET_KILL_PROCESS`), auf x86_64 die x32-ABI (Syscall-Nummer mit Bit
//! `0x40000000`) abweisen, dann die Syscall-Nummer gegen die Sperrliste
//! vergleichen (Treffer: `SECCOMP_RET_ERRNO | EPERM`), sonst
//! `SECCOMP_RET_ALLOW`.
//!
//! Das ist eine Sperrliste, kein vollstaendiger Schutz: Alles, was nicht
//! genannt ist, bleibt erlaubt. Gesperrt sind der Schluesselbund des Kernels
//! (die Sitzung des Hosts ist sonst aus der Sandbox erreichbar), das Laden von
//! Kernel-Code und Modulen, eBPF, Perf-Ereignisse und `userfaultfd`.
//! `clone`, `unshare`, `mount`, `pivot_root` bleiben erlaubt, weil die innere
//! Sandbox (zweites bwrap) sie braucht; der Filter vererbt sich auf sie.

use std::ffi::OsString;
use std::fmt;
#[cfg(target_os = "linux")]
use std::io::Write;
#[cfg(target_os = "linux")]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicU64, Ordering};

/// Fehler beim Erzeugen des Filters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeccompFehler {
    /// Der Host kann den Linux-Filter nicht anwenden.
    PlattformNichtUnterstuetzt,
    /// Fuer diese Architektur gibt es keine Syscall-Tabelle.
    ArchitekturUnbekannt(String),
    /// Die Sprungweite passt nicht in ein BPF-Feld (zu viele Eintraege).
    ZuGross,
    /// Die Programmdatei liess sich nicht anlegen.
    Io(String),
}

impl fmt::Display for SeccompFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PlattformNichtUnterstuetzt => {
                write!(
                    f,
                    "seccomp ist nur unter Linux verfuegbar. Start abgebrochen."
                )
            }
            Self::ArchitekturUnbekannt(arch) => write!(
                f,
                "Kein seccomp-Filter für die Architektur {arch} (unterstützt: x86_64, aarch64); \
                 das Werkzeug-Kind startet nicht ohne Filter"
            ),
            Self::ZuGross => write!(f, "seccomp-Filter ist zu groß für klassisches BPF"),
            Self::Io(text) => write!(f, "seccomp-Programmdatei nicht anlegbar: {text}"),
        }
    }
}

impl std::error::Error for SeccompFehler {}

/// Architekturen mit Syscall-Tabelle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Architektur {
    /// x86_64 (`AUDIT_ARCH_X86_64`).
    X86_64,
    /// aarch64 (`AUDIT_ARCH_AARCH64`).
    Aarch64,
}

impl Architektur {
    /// Architektur dieses Builds, falls unterstuetzt.
    #[must_use]
    pub fn aktuell() -> Option<Architektur> {
        match std::env::consts::ARCH {
            "x86_64" => Some(Architektur::X86_64),
            "aarch64" => Some(Architektur::Aarch64),
            _ => None,
        }
    }

    /// Wert von `seccomp_data.arch` (`AUDIT_ARCH_*`, linux/audit.h):
    /// `EM_* | __AUDIT_ARCH_64BIT (0x80000000) | __AUDIT_ARCH_LE (0x40000000)`.
    #[must_use]
    pub fn audit_wert(self) -> u32 {
        match self {
            // EM_X86_64 = 62
            Architektur::X86_64 => 0xC000_003E,
            // EM_AARCH64 = 183
            Architektur::Aarch64 => 0xC000_00B7,
        }
    }

    /// Gesperrte Syscalls als (Name, Nummer).
    #[must_use]
    pub fn gesperrt(self) -> &'static [(&'static str, u32)] {
        match self {
            Architektur::X86_64 => &GESPERRT_X86_64,
            Architektur::Aarch64 => &GESPERRT_AARCH64,
        }
    }
}

/// Gesperrte Syscalls auf x86_64. Quelle: Kernel-Tabelle
/// `arch/x86/entry/syscalls/syscall_64.tbl`, bei Entwicklung geprueft gegen
/// `/usr/include/asm/unistd_64.h` (`__NR_*`).
pub const GESPERRT_X86_64: [(&str, u32); 11] = [
    ("add_key", 248),
    ("request_key", 249),
    ("keyctl", 250),
    ("kexec_load", 246),
    ("kexec_file_load", 320),
    ("init_module", 175),
    ("finit_module", 313),
    ("delete_module", 176),
    ("bpf", 321),
    ("perf_event_open", 298),
    ("userfaultfd", 323),
];

/// Gesperrte Syscalls auf aarch64. Quelle: generische Tabelle
/// `include/uapi/asm-generic/unistd.h` (aarch64 nutzt sie ohne Aenderung),
/// geprueft gegen `/usr/include/asm-generic/unistd.h` (`__NR_*`).
pub const GESPERRT_AARCH64: [(&str, u32); 11] = [
    ("add_key", 217),
    ("request_key", 218),
    ("keyctl", 219),
    ("kexec_load", 104),
    ("kexec_file_load", 294),
    ("init_module", 105),
    ("finit_module", 273),
    ("delete_module", 106),
    ("bpf", 280),
    ("perf_event_open", 241),
    ("userfaultfd", 282),
];

/// Bit der x32-ABI in der Syscall-Nummer (x86_64, `__X32_SYSCALL_BIT`).
pub const X32_BIT: u32 = 0x4000_0000;

// BPF-Befehlscodes (linux/bpf_common.h).
const BPF_LD_W_ABS: u16 = 0x20; // BPF_LD | BPF_W | BPF_ABS
const BPF_JMP_JEQ_K: u16 = 0x15; // BPF_JMP | BPF_JEQ | BPF_K
const BPF_JMP_JGE_K: u16 = 0x35; // BPF_JMP | BPF_JGE | BPF_K
const BPF_RET_K: u16 = 0x06; // BPF_RET | BPF_K

// Rueckgabewerte (linux/seccomp.h).
/// `SECCOMP_RET_KILL_PROCESS`.
pub const RET_KILL_PROCESS: u32 = 0x8000_0000;
/// `SECCOMP_RET_ERRNO` mit `EPERM` (1).
pub const RET_EPERM: u32 = 0x0005_0000 | 1;
/// `SECCOMP_RET_ALLOW`.
pub const RET_ALLOW: u32 = 0x7fff_0000;

// Offsets in `struct seccomp_data`.
const OFFSET_NR: u32 = 0;
const OFFSET_ARCH: u32 = 4;

/// Ein klassischer BPF-Befehl (`struct sock_filter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Befehl {
    /// Befehlscode.
    pub code: u16,
    /// Sprung bei Treffer.
    pub jt: u8,
    /// Sprung bei Fehltreffer.
    pub jf: u8,
    /// Operand.
    pub k: u32,
}

impl Befehl {
    fn neu(code: u16, jt: u8, jf: u8, k: u32) -> Befehl {
        Befehl { code, jt, jf, k }
    }

    fn bytes(self) -> [u8; 8] {
        let mut roh = [0_u8; 8];
        roh[0..2].copy_from_slice(&self.code.to_ne_bytes());
        roh[2] = self.jt;
        roh[3] = self.jf;
        roh[4..8].copy_from_slice(&self.k.to_ne_bytes());
        roh
    }
}

fn sprung(von: usize, nach: usize) -> Result<u8, SeccompFehler> {
    u8::try_from(nach - von - 1).map_err(|_| SeccompFehler::ZuGross)
}

/// Baut die Befehle fuer `arch`.
///
/// # Errors
///
/// Liefert [`SeccompFehler::ZuGross`], wenn ein BPF-Sprungoffset nicht in ein
/// `u8` passt.
pub fn befehle(arch: Architektur) -> Result<Vec<Befehl>, SeccompFehler> {
    let liste = arch.gesperrt();
    let x32 = arch == Architektur::X86_64;
    // Aufbau: 0 ld arch | 1 jeq arch | 2 ld nr | [3 jge x32] | je Syscall ein
    // jeq | ALLOW | DENY | KILL.
    let kopf = if x32 { 4 } else { 3 };
    let allow = kopf + liste.len();
    let deny = allow + 1;
    let kill = allow + 2;

    let mut p = Vec::with_capacity(kill + 1);
    p.push(Befehl::neu(BPF_LD_W_ABS, 0, 0, OFFSET_ARCH));
    p.push(Befehl::neu(
        BPF_JMP_JEQ_K,
        0,
        sprung(1, kill)?,
        arch.audit_wert(),
    ));
    p.push(Befehl::neu(BPF_LD_W_ABS, 0, 0, OFFSET_NR));
    if x32 {
        // Alle Nummern mit gesetztem x32-Bit (>= 0x40000000) abweisen.
        p.push(Befehl::neu(BPF_JMP_JGE_K, sprung(3, deny)?, 0, X32_BIT));
    }
    for (index, (_, nummer)) in liste.iter().enumerate() {
        let stelle = kopf + index;
        p.push(Befehl::neu(
            BPF_JMP_JEQ_K,
            sprung(stelle, deny)?,
            0,
            *nummer,
        ));
    }
    p.push(Befehl::neu(BPF_RET_K, 0, 0, RET_ALLOW));
    p.push(Befehl::neu(BPF_RET_K, 0, 0, RET_EPERM));
    p.push(Befehl::neu(BPF_RET_K, 0, 0, RET_KILL_PROCESS));
    Ok(p)
}

/// Programm fuer `arch` als Bytefolge `struct sock_filter[]` (nativ).
///
/// # Errors
///
/// Liefert [`SeccompFehler::ZuGross`], wenn ein BPF-Sprungoffset nicht in ein
/// `u8` passt.
pub fn programm_fuer(arch: Architektur) -> Result<Vec<u8>, SeccompFehler> {
    Ok(befehle(arch)?.iter().flat_map(|b| b.bytes()).collect())
}

/// Programm fuer die Architektur dieses Builds; auf anderen Architekturen ein
/// Fehler mit klarer Meldung (kein Start ohne Filter).
///
/// # Errors
///
/// Liefert [`SeccompFehler::PlattformNichtUnterstuetzt`] ausserhalb von Linux,
/// [`SeccompFehler::ArchitekturUnbekannt`] fuer nicht abgedeckte Architekturen
/// oder [`SeccompFehler::ZuGross`] bei zu langem Filterprogramm.
pub fn programm() -> Result<Vec<u8>, SeccompFehler> {
    if !cfg!(target_os = "linux") {
        return Err(SeccompFehler::PlattformNichtUnterstuetzt);
    }
    match Architektur::aktuell() {
        Some(arch) => programm_fuer(arch),
        None => Err(SeccompFehler::ArchitekturUnbekannt(
            std::env::consts::ARCH.to_owned(),
        )),
    }
}

/// Deskriptor, ueber den bwrap das Programm erhaelt (`--seccomp 3`).
pub const SECCOMP_FD: u32 = 3;

/// Shell-Skript des Starters: oeffnet die Programmdatei auf Deskriptor 3 und
/// ersetzt sich dann durch den eigentlichen Aufruf (`$@`). Argumente gehen nie
/// durch die Shell-Auswertung, nur als `$1` und `$@`.
const STARTER: &str = "exec 3<\"$1\" || exit 70; shift; exec \"$@\"";

#[cfg(target_os = "linux")]
static ZAEHLER: AtomicU64 = AtomicU64::new(0);

/// Temporaere Programmdatei fuer bwrap `--seccomp`.
///
/// Warum eine Datei und ein Shell-Starter: bwrap braucht einen *vererbten*
/// Deskriptor. Sicheres Rust kann einem Kindprozess ausser stdin, stdout und
/// stderr keinen Deskriptor vererben (dafuer braeuchte es `unsafe`:
/// `pre_exec` oder `fcntl` ohne CLOEXEC), und diese drei gehoeren dem
/// Werkzeug-Protokoll. Der Starter (`/usr/bin/sh`) oeffnet die Datei selbst
/// auf Deskriptor 3 und startet bwrap per `exec` (gleiche PID, die
/// cgroup-Zuordnung des Trampolins bleibt). Die Datei liegt mit Modus 0600 und
/// `O_EXCL` im privaten Laufverzeichnis, ihr Inhalt ist ohnehin nicht
/// geheim; sie wird beim Freigeben entfernt.
#[derive(Debug)]
pub struct SeccompDatei {
    pfad: PathBuf,
}

impl SeccompDatei {
    /// Legt die Programmdatei fuer die Architektur dieses Builds in
    /// `verzeichnis` an. Auf nicht unterstuetzten Plattformen ein Fehler.
    ///
    /// # Errors
    ///
    /// Liefert Fehler von [`programm`] oder [`SeccompFehler::Io`], wenn die
    /// Datei nicht exklusiv angelegt oder geschrieben werden kann.
    #[cfg(target_os = "linux")]
    pub fn anlegen(verzeichnis: &Path, kennung: &str) -> Result<SeccompDatei, SeccompFehler> {
        let programm = programm()?;
        let nummer = ZAEHLER.fetch_add(1, Ordering::Relaxed);
        let kennung: String = kennung
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .take(64)
            .collect();
        let pfad = verzeichnis.join(format!(
            "kalnor-seccomp-{}-{nummer}-{kennung}.bpf",
            std::process::id()
        ));
        let mut datei = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&pfad)
            .map_err(|fehler| SeccompFehler::Io(format!("{}: {fehler}", pfad.display())))?;
        let ergebnis = datei.write_all(&programm).and_then(|()| datei.flush());
        if let Err(fehler) = ergebnis {
            let _ = std::fs::remove_file(&pfad);
            return Err(SeccompFehler::Io(fehler.to_string()));
        }
        Ok(SeccompDatei { pfad })
    }

    /// Meldet die fehlende Linux-Isolation, bevor eine Datei angelegt wird.
    #[cfg(not(target_os = "linux"))]
    pub fn anlegen(_: &Path, _: &str) -> Result<SeccompDatei, SeccompFehler> {
        Err(SeccompFehler::PlattformNichtUnterstuetzt)
    }

    /// Pfad der Programmdatei.
    #[must_use]
    pub fn pfad(&self) -> &Path {
        &self.pfad
    }

    /// Verpackt den bwrap-Aufruf in den Starter: liefert Programm und
    /// Argumente, die statt `bwrap bwrap_argumente...` auszufuehren sind. Die
    /// `bwrap_argumente` muessen `--seccomp 3` ([`SECCOMP_FD`]) enthalten.
    #[must_use]
    pub fn aufruf(&self, bwrap: &Path, bwrap_argumente: &[OsString]) -> (PathBuf, Vec<OsString>) {
        let mut a: Vec<OsString> = vec![
            "-c".into(),
            STARTER.into(),
            "sh".into(),
            self.pfad.clone().into(),
            bwrap.into(),
        ];
        a.extend(bwrap_argumente.iter().cloned());
        (PathBuf::from("/usr/bin/sh"), a)
    }
}

impl Drop for SeccompDatei {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.pfad);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimaler Interpreter fuer genau die verwendeten Befehle.
    fn lauf(programm: &[Befehl], arch: u32, nr: u32) -> u32 {
        let mut a: u32 = 0;
        let mut pc = 0;
        loop {
            let b = programm[pc];
            pc += 1;
            match b.code {
                BPF_LD_W_ABS => {
                    a = match b.k {
                        OFFSET_NR => nr,
                        OFFSET_ARCH => arch,
                        k => panic!("unerwarteter Offset {k}"),
                    };
                }
                BPF_JMP_JEQ_K => pc += usize::from(if a == b.k { b.jt } else { b.jf }),
                BPF_JMP_JGE_K => pc += usize::from(if a >= b.k { b.jt } else { b.jf }),
                BPF_RET_K => return b.k,
                code => panic!("unerwarteter Code {code:#x}"),
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn nicht_linux_legt_keinen_filter_an() {
        let verzeichnis = tempfile::tempdir().unwrap();
        assert_eq!(programm(), Err(SeccompFehler::PlattformNichtUnterstuetzt));
        assert_eq!(
            SeccompDatei::anlegen(verzeichnis.path(), "test").unwrap_err(),
            SeccompFehler::PlattformNichtUnterstuetzt
        );
        assert!(
            std::fs::read_dir(verzeichnis.path())
                .unwrap()
                .next()
                .is_none()
        );
    }

    const ARCHITEKTUREN: [Architektur; 2] = [Architektur::X86_64, Architektur::Aarch64];

    #[test]
    fn gesperrte_syscalls_ergeben_eperm_alles_andere_allow() {
        for arch in ARCHITEKTUREN {
            let p = befehle(arch).unwrap();
            for (name, nr) in arch.gesperrt() {
                assert_eq!(
                    lauf(&p, arch.audit_wert(), *nr),
                    RET_EPERM,
                    "{arch:?} {name}"
                );
            }
            // Nicht gesperrte Nummern, auch Nachbarn der gesperrten, laufen durch.
            let gesperrt: Vec<u32> = arch.gesperrt().iter().map(|(_, nr)| *nr).collect();
            for nr in 0..512_u32 {
                if !gesperrt.contains(&nr) {
                    assert_eq!(lauf(&p, arch.audit_wert(), nr), RET_ALLOW, "{arch:?} {nr}");
                }
            }
        }
    }

    #[test]
    fn pflichtliste_ist_vollstaendig() {
        for arch in ARCHITEKTUREN {
            let namen: Vec<&str> = arch.gesperrt().iter().map(|(n, _)| *n).collect();
            for pflicht in [
                "add_key",
                "request_key",
                "keyctl",
                "kexec_load",
                "kexec_file_load",
                "init_module",
                "finit_module",
                "delete_module",
                "bpf",
                "perf_event_open",
                "userfaultfd",
            ] {
                assert!(namen.contains(&pflicht), "{arch:?} ohne {pflicht}");
            }
            let mut nummern: Vec<u32> = arch.gesperrt().iter().map(|(_, n)| *n).collect();
            nummern.sort_unstable();
            nummern.dedup();
            assert_eq!(nummern.len(), arch.gesperrt().len(), "doppelte Nummer");
        }
    }

    #[test]
    fn fremde_architektur_wird_beendet() {
        for arch in ARCHITEKTUREN {
            let p = befehle(arch).unwrap();
            let andere = if arch == Architektur::X86_64 {
                Architektur::Aarch64
            } else {
                Architektur::X86_64
            };
            // 0x4000_0003 ist AUDIT_ARCH_I386.
            for fremd in [0_u32, 0x4000_0003, andere.audit_wert()] {
                assert_eq!(lauf(&p, fremd, 0), RET_KILL_PROCESS, "{arch:?} {fremd:#x}");
            }
        }
        // Die jeweils andere Architektur ist fuer jeden Filter fremd.
        let x = befehle(Architektur::X86_64).unwrap();
        assert_eq!(
            lauf(&x, Architektur::Aarch64.audit_wert(), 250),
            RET_KILL_PROCESS
        );
    }

    #[test]
    fn x32_abi_wird_auf_x86_64_abgewiesen() {
        let p = befehle(Architektur::X86_64).unwrap();
        let wert = Architektur::X86_64.audit_wert();
        // Weder ein gesperrter noch ein harmloser Syscall ueber die x32-ABI.
        for nr in [
            X32_BIT,
            X32_BIT | 250,
            X32_BIT | 1,
            X32_BIT | 0x3ff,
            u32::MAX,
        ] {
            assert_eq!(lauf(&p, wert, nr), RET_EPERM, "{nr:#x}");
        }
        // Auf aarch64 gibt es die Pruefung nicht (die Nummern sind dort klein).
        assert_eq!(befehle(Architektur::Aarch64).unwrap().len(), 3 + 11 + 3);
    }

    #[test]
    fn bytes_haben_sock_filter_layout() {
        let roh = programm_fuer(Architektur::X86_64).unwrap();
        assert_eq!(roh.len() % 8, 0);
        assert_eq!(roh.len() / 8, befehle(Architektur::X86_64).unwrap().len());
        // Erster Befehl: ld [4].
        assert_eq!(&roh[0..2], &BPF_LD_W_ABS.to_ne_bytes());
        assert_eq!(&roh[4..8], &OFFSET_ARCH.to_ne_bytes());
        assert!(roh.len() / 8 <= 4096, "BPF_MAXINSNS");
    }

    /// Liest `#define __NR_<name> <zahl>` aus einer Kernel-Header-Datei.
    #[cfg(target_os = "linux")]
    fn nr_aus_header(text: &str, name: &str) -> Option<u32> {
        let ziel = format!("__NR_{name}");
        text.lines().find_map(|zeile| {
            let mut teile = zeile.split_whitespace();
            (teile.next() == Some("#define") && teile.next() == Some(ziel.as_str()))
                .then(|| teile.next()?.parse().ok())
                .flatten()
        })
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nummern_stimmen_mit_den_kernel_headern_dieses_rechners() {
        for (arch, datei) in [
            (Architektur::X86_64, "/usr/include/asm/unistd_64.h"),
            (Architektur::Aarch64, "/usr/include/asm-generic/unistd.h"),
        ] {
            let Ok(text) = std::fs::read_to_string(datei) else {
                eprintln!("{datei} fehlt, Abgleich uebersprungen");
                continue;
            };
            for (name, nr) in arch.gesperrt() {
                assert_eq!(
                    nr_aus_header(&text, name),
                    Some(*nr),
                    "{arch:?} {name} laut {datei}"
                );
            }
        }
    }
}
