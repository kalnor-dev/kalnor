//! Huelle um den Backend-Aufruf: `bwrap` unter Linux, `sandbox-exec` unter macOS.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Einzig zulaessige Huelle unter Linux.
pub const BWRAP: &str = "/usr/bin/bwrap";
/// Einzig zulaessige Huelle unter macOS (Seatbelt).
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Huelle um den Aufruf eines Backends (`claude`, `codex`, `agy`).
///
/// Unter Linux muss `programm` `/usr/bin/bwrap` sein; unter macOS
/// `/usr/bin/sandbox-exec`. `argumente` endet mit `--`, dem Backend-Programm und
/// den Backend-Argumenten; der Lauf prueft das und lehnt jede abweichende Huelle
/// ab. Policy und Mapper sehen weiterhin nur den Backend-Aufruf.
#[derive(Debug, Clone)]
pub struct Huelle {
    /// Programm der Huelle, etwa `/usr/bin/bwrap` oder `/usr/bin/sandbox-exec`.
    pub programm: PathBuf,
    /// Argumente der Huelle inklusive Backend-Programm und Backend-Argumenten.
    pub argumente: Vec<OsString>,
}

impl Huelle {
    /// Ob die Huelle genau `programm` mit `argumente` traegt (plattformgerecht).
    #[must_use]
    pub fn traegt(&self, programm: &Path, argumente: &[OsString]) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.traegt_seatbelt(programm, argumente)
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.traegt_bwrap(programm, argumente)
        }
    }

    /// Ob die Huelle `bwrap ... -- programm argumente` traegt.
    #[must_use]
    pub fn traegt_bwrap(&self, programm: &Path, argumente: &[OsString]) -> bool {
        let mut innen = vec![programm.as_os_str().to_owned()];
        innen.extend(argumente.iter().cloned());
        let trenner = self
            .argumente
            .len()
            .checked_sub(innen.len() + 1)
            .and_then(|position| self.argumente.get(position));
        self.programm == Path::new(BWRAP)
            && trenner.is_some_and(|wert| wert == "--")
            && self.argumente.ends_with(&innen)
    }

    /// Ob die Huelle `/usr/bin/sandbox-exec -f <absolutes_profil> -- programm argumente` traegt.
    #[must_use]
    pub fn traegt_seatbelt(&self, programm: &Path, argumente: &[OsString]) -> bool {
        let mut innen = vec![programm.as_os_str().to_owned()];
        innen.extend(argumente.iter().cloned());
        if self.programm != Path::new(SANDBOX_EXEC) || self.argumente.len() != 3 + innen.len() {
            return false;
        }
        let profil_text = self.argumente[1].to_string_lossy();
        self.argumente[0] == "-f"
            && !profil_text.is_empty()
            && !profil_text.starts_with('-')
            && profil_text.starts_with('/')
            && self.argumente[2] == "--"
            && self.argumente.ends_with(&innen)
    }
}

/// Prepares a temporary seccomp BPF file and shell starter when a Linux `bwrap`
/// wrapper requests `--seccomp <SECCOMP_FD>` before `--`.
///
/// Returns `Ok(None)` if `programm` is not `bwrap` or no `--seccomp <fd>` flag is present.
/// The caller must keep the returned [`kalnor_sandbox::SeccompDatei`] alive until the
/// spawned child process has started.
///
/// # Errors
/// Returns a [`kalnor_sandbox::SeccompFehler`] if the BPF filter cannot be generated or written.
#[cfg(target_os = "linux")]
pub(crate) fn bwrap_seccomp_vorbereiten(
    programm: &Path,
    argumente: &[OsString],
    pid_datei: Option<&Path>,
    run_id: &str,
) -> Result<
    Option<(kalnor_sandbox::SeccompDatei, PathBuf, Vec<OsString>)>,
    kalnor_sandbox::SeccompFehler,
> {
    if programm != Path::new(BWRAP) {
        return Ok(None);
    }
    let sep = argumente
        .iter()
        .position(|a| a == "--")
        .unwrap_or(argumente.len());
    let fd_text = kalnor_sandbox::SECCOMP_FD.to_string();
    let needs_seccomp = argumente[..sep]
        .windows(2)
        .any(|w| w[0] == "--seccomp" && w[1] == fd_text.as_str());
    if !needs_seccomp {
        return Ok(None);
    }
    let dir = pid_datei
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let seccomp = kalnor_sandbox::SeccompDatei::anlegen(&dir, run_id)?;
    let (starter, starter_args) = seccomp.aufruf(programm, argumente);
    Ok(Some((seccomp, starter, starter_args)))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use super::{BWRAP, Huelle, SANDBOX_EXEC};

    #[test]
    fn prueft_bwrap_huelle_strikt() {
        let prog = Path::new("/usr/bin/claude");
        let args = vec![OsString::from("-p"), OsString::from("hi")];
        let huelle = Huelle {
            programm: PathBuf::from(BWRAP),
            argumente: vec![
                OsString::from("--ro-bind"),
                OsString::from("/"),
                OsString::from("/"),
                OsString::from("--"),
                prog.as_os_str().to_owned(),
                OsString::from("-p"),
                OsString::from("hi"),
            ],
        };
        assert!(huelle.traegt_bwrap(prog, &args));
        assert!(!huelle.traegt_bwrap(prog, &[OsString::from("-p"), OsString::from("anderes")]));
        let falsch = Huelle {
            programm: PathBuf::from("/usr/local/bin/bwrap"),
            argumente: huelle.argumente.clone(),
        };
        assert!(!falsch.traegt_bwrap(prog, &args));
    }

    #[test]
    fn prueft_seatbelt_huelle_strikt() {
        let prog = Path::new("/usr/local/bin/claude");
        let args = vec![OsString::from("-p"), OsString::from("hi")];
        let ok = Huelle {
            programm: PathBuf::from(SANDBOX_EXEC),
            argumente: vec![
                OsString::from("-f"),
                OsString::from("/private/tmp/run.sb"),
                OsString::from("--"),
                prog.as_os_str().to_owned(),
                OsString::from("-p"),
                OsString::from("hi"),
            ],
        };
        assert!(ok.traegt_seatbelt(prog, &args));
        assert!(!ok.traegt_seatbelt(prog, &[OsString::from("-p"), OsString::from("x")]));

        for schlecht in [
            Huelle {
                programm: PathBuf::from("/tmp/sandbox-exec"),
                argumente: ok.argumente.clone(),
            },
            Huelle {
                programm: PathBuf::from(SANDBOX_EXEC),
                argumente: vec![
                    OsString::from("-p"),
                    OsString::from("(allow default)"),
                    OsString::from("--"),
                    prog.as_os_str().to_owned(),
                    OsString::from("-p"),
                    OsString::from("hi"),
                ],
            },
            Huelle {
                programm: PathBuf::from(SANDBOX_EXEC),
                argumente: vec![
                    OsString::from("-f"),
                    OsString::from("relativ.sb"),
                    OsString::from("--"),
                    prog.as_os_str().to_owned(),
                    OsString::from("-p"),
                    OsString::from("hi"),
                ],
            },
            Huelle {
                programm: PathBuf::from(SANDBOX_EXEC),
                argumente: vec![
                    OsString::from("-f"),
                    OsString::from("/private/tmp/run.sb"),
                    OsString::from("-D"),
                    OsString::from("X=1"),
                    OsString::from("--"),
                    prog.as_os_str().to_owned(),
                    OsString::from("-p"),
                    OsString::from("hi"),
                ],
            },
        ] {
            assert!(!schlecht.traegt_seatbelt(prog, &args));
        }
    }
}
