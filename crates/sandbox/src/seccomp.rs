//! Seccomp filter for the outer sandbox (bwrap `--seccomp <fd>`).
//!
//! The program is classic BPF (`struct sock_filter`: `code: u16`, `jt: u8`,
//! `jf: u8`, `k: u32`, native byte order) generated in safe Rust. Flow: check
//! the architecture (foreign architecture: `SECCOMP_RET_KILL_PROCESS`), on
//! x86_64 reject the x32 ABI (syscall number with bit `0x40000000`), then
//! compare the syscall number against the denylist (match:
//! `SECCOMP_RET_ERRNO | EPERM`), otherwise `SECCOMP_RET_ALLOW`.
//!
//! This is a denylist, not complete confinement: anything not listed remains
//! allowed. Blocked syscalls cover the kernel keyring (otherwise the host's
//! session keyring is reachable from inside the sandbox), loading kernel code
//! and modules, eBPF, perf events, and `userfaultfd`. `clone`, `unshare`,
//! `mount`, and `pivot_root` remain allowed because the inner sandbox (second
//! bwrap) requires them; the filter is inherited across it.

use std::ffi::OsString;
use std::fmt;
#[cfg(target_os = "linux")]
use std::io::Write;
#[cfg(target_os = "linux")]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicU64, Ordering};

/// Error while building the filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeccompFehler {
    /// The host cannot apply the Linux filter.
    PlattformNichtUnterstuetzt,
    /// No syscall table exists for this architecture.
    ArchitekturUnbekannt(String),
    /// Jump offset does not fit into a BPF field (too many entries).
    ZuGross,
    /// The program file could not be created.
    Io(String),
}

impl fmt::Display for SeccompFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PlattformNichtUnterstuetzt => {
                write!(f, "seccomp is only available on Linux; launch aborted.")
            }
            Self::ArchitekturUnbekannt(arch) => write!(
                f,
                "No seccomp filter for architecture {arch} (supported: x86_64, aarch64); \
                 tool child will not start without a filter"
            ),
            Self::ZuGross => write!(f, "seccomp filter is too large for classic BPF"),
            Self::Io(text) => write!(f, "could not create seccomp program file: {text}"),
        }
    }
}

impl std::error::Error for SeccompFehler {}

/// Architectures with a syscall table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Architektur {
    /// x86_64 (`AUDIT_ARCH_X86_64`).
    X86_64,
    /// aarch64 (`AUDIT_ARCH_AARCH64`).
    Aarch64,
}

impl Architektur {
    /// Architecture of this build, if supported.
    #[must_use]
    pub fn aktuell() -> Option<Architektur> {
        match std::env::consts::ARCH {
            "x86_64" => Some(Architektur::X86_64),
            "aarch64" => Some(Architektur::Aarch64),
            _ => None,
        }
    }

    /// Value of `seccomp_data.arch` (`AUDIT_ARCH_*`, linux/audit.h):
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

    /// Blocked syscalls as `(name, number)`.
    #[must_use]
    pub fn gesperrt(self) -> &'static [(&'static str, u32)] {
        match self {
            Architektur::X86_64 => &GESPERRT_X86_64,
            Architektur::Aarch64 => &GESPERRT_AARCH64,
        }
    }
}

/// Blocked syscalls on x86_64. Source: kernel table
/// `arch/x86/entry/syscalls/syscall_64.tbl`, verified at development time
/// against `/usr/include/asm/unistd_64.h` (`__NR_*`).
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

/// Blocked syscalls on aarch64. Source: generic table
/// `include/uapi/asm-generic/unistd.h` (used unmodified by aarch64), verified
/// against `/usr/include/asm-generic/unistd.h` (`__NR_*`).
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

/// x32 ABI bit in the syscall number (x86_64, `__X32_SYSCALL_BIT`).
pub const X32_BIT: u32 = 0x4000_0000;

// BPF instruction opcodes (linux/bpf_common.h).
const BPF_LD_W_ABS: u16 = 0x20; // BPF_LD | BPF_W | BPF_ABS
const BPF_JMP_JEQ_K: u16 = 0x15; // BPF_JMP | BPF_JEQ | BPF_K
const BPF_JMP_JGE_K: u16 = 0x35; // BPF_JMP | BPF_JGE | BPF_K
const BPF_RET_K: u16 = 0x06; // BPF_RET | BPF_K

// Return values (linux/seccomp.h).
/// `SECCOMP_RET_KILL_PROCESS`.
pub const RET_KILL_PROCESS: u32 = 0x8000_0000;
/// `SECCOMP_RET_ERRNO` with `EPERM` (1).
pub const RET_EPERM: u32 = 0x0005_0000 | 1;
/// `SECCOMP_RET_ALLOW`.
pub const RET_ALLOW: u32 = 0x7fff_0000;

// Offsets within `struct seccomp_data`.
const OFFSET_NR: u32 = 0;
const OFFSET_ARCH: u32 = 4;

/// A classic BPF instruction (`struct sock_filter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Befehl {
    /// Opcode.
    pub code: u16,
    /// Jump offset when true.
    pub jt: u8,
    /// Jump offset when false.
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

/// Builds the BPF instructions for `arch`.
///
/// # Errors
///
/// Returns [`SeccompFehler::ZuGross`] if a BPF jump offset does not fit in a `u8`.
pub fn befehle(arch: Architektur) -> Result<Vec<Befehl>, SeccompFehler> {
    let liste = arch.gesperrt();
    let x32 = arch == Architektur::X86_64;
    // Layout: 0 ld arch | 1 jeq arch | 2 ld nr | [3 jge x32] | one jeq per
    // syscall | ALLOW | DENY | KILL.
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
        // Reject all numbers with the x32 bit set (>= 0x40000000).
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

/// Program for `arch` as a native byte sequence of `struct sock_filter[]`.
///
/// # Errors
///
/// Returns [`SeccompFehler::ZuGross`] if a BPF jump offset does not fit in a `u8`.
pub fn programm_fuer(arch: Architektur) -> Result<Vec<u8>, SeccompFehler> {
    Ok(befehle(arch)?.iter().flat_map(|b| b.bytes()).collect())
}

/// Program for the architecture of this build; returns an explicit error on
/// other architectures (refuses to launch without a filter).
///
/// # Errors
///
/// Returns [`SeccompFehler::PlattformNichtUnterstuetzt`] outside Linux,
/// [`SeccompFehler::ArchitekturUnbekannt`] for unsupported architectures, or
/// [`SeccompFehler::ZuGross`] if the filter program is too large.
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

/// File descriptor through which bwrap receives the program (`--seccomp 3`).
pub const SECCOMP_FD: u32 = 3;

/// Launcher shell script: opens the program file on descriptor 3 and replaces
/// itself with the target command (`$@`). Arguments are never parsed by the
/// shell; they are only passed through as `$1` and `$@`.
const STARTER: &str = "exec 3<\"$1\" || exit 70; shift; exec \"$@\"";

#[cfg(target_os = "linux")]
static ZAEHLER: AtomicU64 = AtomicU64::new(0);

/// Temporary program file for bwrap `--seccomp`.
///
/// Why a file and a shell launcher: bwrap expects an *inherited* descriptor.
/// Safe Rust cannot inherit any descriptor into a child process besides stdin,
/// stdout, and stderr (doing so would require `unsafe` via `pre_exec` or
/// `fcntl` without `CLOEXEC`), and those three belong to the tool protocol.
/// The launcher (`/usr/bin/sh`) opens the file itself on descriptor 3 and
/// runs bwrap via `exec` (preserving the PID so the trampoline's cgroup
/// placement stays intact). The file is created with mode `0600` and `O_EXCL`
/// in the private runtime directory; its content is not secret, and it is
/// removed on drop.
#[derive(Debug)]
pub struct SeccompDatei {
    pfad: PathBuf,
}

impl SeccompDatei {
    /// Creates the program file for this build's architecture in
    /// `verzeichnis`. Returns an error on unsupported platforms.
    ///
    /// # Errors
    ///
    /// Returns errors from [`programm`] or [`SeccompFehler::Io`] if the file
    /// cannot be created exclusively or written.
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

    /// Reports missing Linux isolation before creating any file.
    #[cfg(not(target_os = "linux"))]
    pub fn anlegen(_: &Path, _: &str) -> Result<SeccompDatei, SeccompFehler> {
        Err(SeccompFehler::PlattformNichtUnterstuetzt)
    }

    /// Path of the program file.
    #[must_use]
    pub fn pfad(&self) -> &Path {
        &self.pfad
    }

    /// Wraps the bwrap invocation in the launcher: returns the program and
    /// arguments to execute instead of `bwrap bwrap_argumente...`. The
    /// `bwrap_argumente` must contain `--seccomp 3` ([`SECCOMP_FD`]).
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

    /// Minimal interpreter covering exactly the instructions used here.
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
            // Non-blocked numbers, including neighbors of blocked ones, pass through.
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
            // 0x4000_0003 is AUDIT_ARCH_I386.
            for fremd in [0_u32, 0x4000_0003, andere.audit_wert()] {
                assert_eq!(lauf(&p, fremd, 0), RET_KILL_PROCESS, "{arch:?} {fremd:#x}");
            }
        }
        // The other architecture is foreign to each filter.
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
        // Neither a blocked nor a benign syscall is permitted via the x32 ABI.
        for nr in [
            X32_BIT,
            X32_BIT | 250,
            X32_BIT | 1,
            X32_BIT | 0x3ff,
            u32::MAX,
        ] {
            assert_eq!(lauf(&p, wert, nr), RET_EPERM, "{nr:#x}");
        }
        // No x32 check exists on aarch64 (syscall numbers are small there).
        assert_eq!(befehle(Architektur::Aarch64).unwrap().len(), 3 + 11 + 3);
    }

    #[test]
    fn bytes_haben_sock_filter_layout() {
        let roh = programm_fuer(Architektur::X86_64).unwrap();
        assert_eq!(roh.len() % 8, 0);
        assert_eq!(roh.len() / 8, befehle(Architektur::X86_64).unwrap().len());
        // First instruction: ld [4].
        assert_eq!(&roh[0..2], &BPF_LD_W_ABS.to_ne_bytes());
        assert_eq!(&roh[4..8], &OFFSET_ARCH.to_ne_bytes());
        assert!(roh.len() / 8 <= 4096, "BPF_MAXINSNS");
    }

    /// Reads `#define __NR_<name> <number>` from a kernel header file.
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
