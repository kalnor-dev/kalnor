//! macOS Seatbelt (`sandbox-exec`) SBPL profile generator and argument validator.
//!
//! Generates strict `deny-default` profiles for
//! `sandbox-exec -f <profile> -- <program> ...`.
//! Because the last matching rule wins in SBPL, all `deny` entries for
//! `verbotene_pfade`, `maskiert`, and sensitive home subdirectories are
//! explicitly placed at the end.

use std::ffi::OsString;
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};

use crate::plattform::{SandboxNetz, SandboxPlan, SandboxPlanFehler, pfade_gleich};

/// The only permitted wrapper binary for macOS Seatbelt.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Error while generating a macOS Seatbelt profile or its invocation arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeatbeltFehler {
    /// The underlying [`SandboxPlan`] is invalid.
    Plan(SandboxPlanFehler),
    /// A path contains characters that cannot be encoded safely in SBPL.
    UngueltigerPfad(String),
    /// The profile or program path is not absolute or starts with `-`.
    ProfilPfadUngueltig(PathBuf),
    /// Seatbelt execution is only available on macOS.
    PlattformNichtUnterstuetzt,
}

impl From<SandboxPlanFehler> for SeatbeltFehler {
    fn from(fehler: SandboxPlanFehler) -> Self {
        Self::Plan(fehler)
    }
}

impl fmt::Display for SeatbeltFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plan(p) => write!(f, "Seatbelt: {p}"),
            Self::UngueltigerPfad(p) => write!(f, "Seatbelt: unsafe path in SBPL: {p}"),
            Self::ProfilPfadUngueltig(p) => {
                write!(
                    f,
                    "Seatbelt: invalid profile or program path: {}",
                    p.display()
                )
            }
            Self::PlattformNichtUnterstuetzt => {
                write!(f, "Seatbelt isolation is only available on macOS")
            }
        }
    }
}

impl std::error::Error for SeatbeltFehler {}

/// Generated, fail-closed validated SBPL profile for `sandbox-exec`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatbeltProfil {
    sbpl: String,
}

const SYSTEM_READ_SUBPATHS: [&str; 5] = [
    "/System/Library",
    "/usr/lib",
    "/usr/share",
    "/Library/Apple",
    "/private/var/db/timezone",
];

const SYSTEM_READ_LITERALS: [&str; 5] = [
    "/dev/null",
    "/dev/urandom",
    "/dev/random",
    "/dev/zero",
    "/dev/dtracehelper",
];

const SENSITIVE_HOME_ORDNER: [&str; 4] = ["Library/Keychains", ".ssh", ".aws", ".gnupg"];

impl SeatbeltProfil {
    /// Builds a strict `deny-default` SBPL profile from a [`SandboxPlan`].
    ///
    /// # Errors
    /// Returns [`SeatbeltFehler`] if `plan.pruefen()` fails or a path contains
    /// control characters.
    pub fn bauen(plan: &SandboxPlan) -> Result<Self, SeatbeltFehler> {
        plan.pruefen()?;

        let mut sbpl = String::new();
        let _ = writeln!(sbpl, "(version 1)");
        let _ = writeln!(sbpl, "(deny default)");
        let _ = writeln!(sbpl, "(allow process-fork)");
        let _ = writeln!(sbpl, "(allow signal (target same-sandbox))");
        let _ = writeln!(sbpl, "(allow sysctl-read)");

        for pfad in SYSTEM_READ_SUBPATHS {
            let _ = writeln!(
                sbpl,
                "(allow file-read* (subpath \"{}\"))",
                sbpl_escape(pfad)?
            );
        }
        for pfad in SYSTEM_READ_LITERALS {
            let _ = writeln!(
                sbpl,
                "(allow file-read* (literal \"{}\"))",
                sbpl_escape(pfad)?
            );
        }
        let _ = writeln!(sbpl, "(allow file-write* (literal \"/dev/null\"))");

        // Read permissions for explicitly exposed paths.
        for pfad in plan.alle_freigegebenen_pfade() {
            let _ = writeln!(
                sbpl,
                "(allow file-read* (subpath \"{}\"))",
                sbpl_literal(pfad)?
            );
        }

        // Write permissions solely for temp, `schreibbar`, and optional staging workspace.
        for pfad in plan.alle_schreibbaren_pfade() {
            let _ = writeln!(
                sbpl,
                "(allow file-write* (subpath \"{}\"))",
                sbpl_literal(pfad)?
            );
        }

        // Execute permissions solely for explicit programs/toolchains.
        for pfad in &plan.ausfuehrbar {
            let lit = sbpl_literal(pfad)?;
            let _ = writeln!(sbpl, "(allow process-exec (literal \"{lit}\"))");
            let _ = writeln!(sbpl, "(allow process-exec (subpath \"{lit}\"))");
        }

        // Network policy.
        match plan.netz {
            SandboxNetz::Aus => {
                let _ = writeln!(sbpl, "(deny network*)");
            }
            SandboxNetz::NurLoopbackProxy { port } => {
                let _ = writeln!(sbpl, "(deny network*)");
                let _ = writeln!(
                    sbpl,
                    "(allow network-outbound (remote ip \"localhost:{port}\"))"
                );
            }
            SandboxNetz::Voll => {
                let _ = writeln!(sbpl, "(allow network*)");
            }
        }

        // Trailing denials (in SBPL, the last matching rule wins).
        let home_freigegeben = plan
            .alle_freigegebenen_pfade()
            .into_iter()
            .any(|p| pfade_gleich(p, &plan.home, false));
        if !home_freigegeben {
            let _ = writeln!(
                sbpl,
                "(deny file-read* file-write* (subpath \"{}\"))",
                sbpl_literal(&plan.home)?
            );
        }
        let home_basis = plan.home.to_string_lossy();
        let home_sauber = home_basis.trim_end_matches('/');
        for unter in SENSITIVE_HOME_ORDNER {
            let voll = format!("{home_sauber}/{unter}");
            let _ = writeln!(
                sbpl,
                "(deny file-read* file-write* (subpath \"{}\"))",
                sbpl_escape(&voll)?
            );
        }
        for pfad in &plan.verbotene_pfade {
            let _ = writeln!(
                sbpl,
                "(deny file-read* file-write* (subpath \"{}\"))",
                sbpl_literal(pfad)?
            );
        }
        for pfad in &plan.maskiert {
            let _ = writeln!(
                sbpl,
                "(deny file-read* file-write* (subpath \"{}\"))",
                sbpl_literal(pfad)?
            );
        }

        Ok(Self { sbpl })
    }

    /// The generated SBPL profile text.
    #[must_use]
    pub fn sbpl(&self) -> &str {
        &self.sbpl
    }

    /// Builds the fixed argument list for `/usr/bin/sandbox-exec`:
    /// `["-f", profil_pfad, "--", programm, ...programm_args]`.
    ///
    /// # Errors
    /// Returns [`SeatbeltFehler::ProfilPfadUngueltig`] if `profil_pfad` or
    /// `programm` is empty, relative, or starts with `-`.
    pub fn argumente(
        profil_pfad: &Path,
        programm: &Path,
        programm_args: &[OsString],
    ) -> Result<Vec<OsString>, SeatbeltFehler> {
        pruefe_aufruf_pfad(profil_pfad)?;
        pruefe_aufruf_pfad(programm)?;
        let mut args = Vec::with_capacity(4 + programm_args.len());
        args.push(OsString::from("-f"));
        args.push(profil_pfad.as_os_str().to_owned());
        args.push(OsString::from("--"));
        args.push(programm.as_os_str().to_owned());
        args.extend(programm_args.iter().cloned());
        Ok(args)
    }
}

fn pruefe_aufruf_pfad(pfad: &Path) -> Result<(), SeatbeltFehler> {
    let text = pfad.to_string_lossy();
    if text.is_empty()
        || text.starts_with('-')
        || !text.starts_with('/')
        || text.chars().any(char::is_control)
    {
        return Err(SeatbeltFehler::ProfilPfadUngueltig(pfad.to_path_buf()));
    }
    Ok(())
}

fn sbpl_literal(pfad: &Path) -> Result<String, SeatbeltFehler> {
    let text = pfad
        .to_str()
        .ok_or_else(|| SeatbeltFehler::UngueltigerPfad(pfad.to_string_lossy().into_owned()))?;
    sbpl_escape(text)
}

fn sbpl_escape(text: &str) -> Result<String, SeatbeltFehler> {
    if text.chars().any(char::is_control) {
        return Err(SeatbeltFehler::UngueltigerPfad(text.to_owned()));
    }
    let mut aus = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => aus.push_str("\\\\"),
            '"' => aus.push_str("\\\""),
            andere => aus.push(andere),
        }
    }
    Ok(aus)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use super::{SeatbeltFehler, SeatbeltProfil};
    use crate::plattform::{SandboxNetz, SandboxPlan};

    fn test_plan() -> SandboxPlan {
        let mut plan = SandboxPlan::neu(
            PathBuf::from("/Users/alice/work/repo"),
            PathBuf::from("/Users/alice"),
            PathBuf::from("/private/tmp/kalnor-run-1"),
        );
        plan.ausfuehrbar.push(PathBuf::from("/usr/bin/git"));
        plan.verbotene_pfade
            .push(PathBuf::from("/Users/alice/.config/kalnor/secrets"));
        plan.maskiert
            .push(PathBuf::from("/Users/alice/work/repo/.env"));
        plan
    }

    #[test]
    fn lesender_workspace_erhaelt_deny_default_und_kein_schreibrecht() {
        let profil = SeatbeltProfil::bauen(&test_plan()).unwrap();
        let sbpl = profil.sbpl();
        assert!(sbpl.contains("(version 1)"));
        assert!(sbpl.contains("(deny default)"));
        assert!(sbpl.contains("(allow file-read* (subpath \"/Users/alice/work/repo\"))"));
        assert!(!sbpl.contains("(allow file-write* (subpath \"/Users/alice/work/repo\"))"));
        assert!(sbpl.contains("(allow file-write* (subpath \"/private/tmp/kalnor-run-1\"))"));
        assert!(sbpl.contains("(allow process-exec (literal \"/usr/bin/git\"))"));
        assert!(sbpl.contains("(deny network*)"));
        assert!(!sbpl.contains("(allow network"));

        // All deny rules appear AFTER the last allow (SBPL last-match-wins).
        let letztes_allow = sbpl.rfind("(allow ").unwrap();
        for muster in [
            "(deny file-read* file-write* (subpath \"/Users/alice\"))",
            "(deny file-read* file-write* (subpath \"/Users/alice/Library/Keychains\"))",
            "(deny file-read* file-write* (subpath \"/Users/alice/.ssh\"))",
            "(deny file-read* file-write* (subpath \"/Users/alice/.config/kalnor/secrets\"))",
            "(deny file-read* file-write* (subpath \"/Users/alice/work/repo/.env\"))",
        ] {
            let pos = sbpl.find(muster).expect(muster);
            assert!(pos > letztes_allow, "Deny muss nach Allow stehen: {muster}");
        }
    }

    #[test]
    fn schreibbarer_workspace_und_loopback_proxy_werden_korrekt_erzeugt() {
        let mut plan = test_plan();
        plan.arbeitsverzeichnis_schreibbar = true;
        plan.maskiert.clear();
        plan.netz = SandboxNetz::NurLoopbackProxy { port: 43210 };
        let profil = SeatbeltProfil::bauen(&plan).unwrap();
        let sbpl = profil.sbpl();
        assert!(sbpl.contains("(allow file-write* (subpath \"/Users/alice/work/repo\"))"));
        assert!(sbpl.contains("(deny network*)"));
        assert!(sbpl.contains("(allow network-outbound (remote ip \"localhost:43210\"))"));
    }

    #[test]
    fn escapet_anfuehrungszeichen_und_lehnt_steuerzeichen_ab() {
        let mut plan = test_plan();
        plan.nur_lesen
            .push(PathBuf::from("/Users/alice/work/a\"b\\c"));
        let profil = SeatbeltProfil::bauen(&plan).unwrap();
        assert!(
            profil
                .sbpl()
                .contains("(allow file-read* (subpath \"/Users/alice/work/a\\\"b\\\\c\"))")
        );

        let mut bad = test_plan();
        bad.nur_lesen.push(PathBuf::from("/Users/alice/work/a\nb"));
        assert!(matches!(
            SeatbeltProfil::bauen(&bad),
            Err(SeatbeltFehler::Plan(_))
        ));

        let mut bad_ctrl = test_plan();
        bad_ctrl
            .nur_lesen
            .push(PathBuf::from("/Users/alice/work/a\x1bb"));
        assert!(matches!(
            SeatbeltProfil::bauen(&bad_ctrl),
            Err(SeatbeltFehler::UngueltigerPfad(_))
        ));
    }

    #[test]
    fn argumente_haben_festes_sandbox_exec_layout() {
        let args = SeatbeltProfil::argumente(
            Path::new("/private/tmp/run.sb"),
            Path::new("/usr/bin/git"),
            &[OsString::from("status")],
        )
        .unwrap();
        assert_eq!(
            args,
            vec![
                OsString::from("-f"),
                OsString::from("/private/tmp/run.sb"),
                OsString::from("--"),
                OsString::from("/usr/bin/git"),
                OsString::from("status"),
            ]
        );
        assert!(matches!(
            SeatbeltProfil::argumente(Path::new("rel.sb"), Path::new("/usr/bin/git"), &[]),
            Err(SeatbeltFehler::ProfilPfadUngueltig(_))
        ));
        assert!(matches!(
            SeatbeltProfil::argumente(Path::new("/tmp/a.sb"), Path::new("-flag"), &[]),
            Err(SeatbeltFehler::ProfilPfadUngueltig(_))
        ));
    }
}
