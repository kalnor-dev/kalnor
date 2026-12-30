//! Windows AppContainer and Job Object policy engine.
//!
//! Translates a [`SandboxPlan`] into a deterministic [`AppContainerPlan`]
//! with NTFS ACL entries, Job Object limits (`kill_on_close`, no breakaway), and
//! minimal AppContainer capabilities. Actual Win32 execution is handled by
//! the Windows supervisor (`win-custody`).

use std::fmt;
use std::path::{Path, PathBuf};

use crate::plattform::{SandboxNetz, SandboxPlan, SandboxPlanFehler, pfad_ueberlappt};

/// Maximum length of an AppContainer profile name.
pub const MAX_PROFIL_NAME_LEN: usize = 64;
/// Mandatory name prefix for Kalnor AppContainer profiles.
pub const PROFIL_NAME_PRAEFIX: &str = "kalnor.";

/// NTFS access type for an AppContainer ACL entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AclZugriff {
    /// Read-only access.
    Read,
    /// Read and execute access.
    ReadExecute,
    /// Read and write access (without execute permission).
    ReadWrite,
    /// Explicit deny.
    Deny,
}

/// Single NTFS ACL entry in [`AppContainerPlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AclEintrag {
    /// Target path on the local NTFS drive.
    pub pfad: PathBuf,
    /// Assigned access type.
    pub zugriff: AclZugriff,
}

/// Mandatory process limits for the Windows Job Object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobGrenzen {
    /// Automatically terminates all child processes when the job handle is closed.
    pub kill_on_close: bool,
    /// Forbids breaking away from the Job Object (`false` enforced).
    pub breakaway_erlaubt: bool,
    /// Maximum number of processes in the job.
    pub max_prozesse: u32,
    /// Maximum memory limit in bytes.
    pub max_speicher_bytes: u64,
}

/// Network policy for an AppContainer run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppContainerNetz {
    /// No network access (no capabilities).
    KeinNetz,
    /// Loopback proxy only (no capabilities, targeted loopback exemption).
    NurLoopbackProxy {
        /// Port of the loopback proxy.
        port: u16,
    },
    /// Outbound internet via the `internetClient` capability.
    InternetClient,
}

/// Validated Windows isolation plan for AppContainer and Job Object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppContainerPlan {
    /// Unique profile name (`kalnor.*`, max. 64 characters).
    pub profil_name: String,
    /// Ordered ACL entries (`Deny` first, followed by minimal grants).
    pub acl: Vec<AclEintrag>,
    /// Job Object limits.
    pub job: JobGrenzen,
    /// Network policy.
    pub netz: AppContainerNetz,
    /// Minimal required AppContainer capabilities.
    pub capabilities: Vec<&'static str>,
}

/// Error returned while constructing an [`AppContainerPlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppContainerFehler {
    /// The underlying [`SandboxPlan`] is invalid.
    Plan(SandboxPlanFehler),
    /// The AppContainer profile name violates naming hygiene rules.
    ProfilNameUngueltig(String),
    /// A path is unsafe on Windows (for example UNC or `\\?\`/`\\.\` device path).
    UnsichererWindowsPfad(PathBuf),
    /// An allowed path collides (case-insensitively) with a forbidden path.
    VerbotenerPfadInFreigabe {
        /// The colliding allowed path.
        pfad: PathBuf,
        /// The affected forbidden path.
        verboten: PathBuf,
    },
    /// A mask lies inside an allowed path and cannot be safely isolated.
    MaskeInFreigabe {
        /// The affected allowed path.
        quelle: PathBuf,
        /// The subpath to be masked.
        pfad: PathBuf,
    },
}

impl From<SandboxPlanFehler> for AppContainerFehler {
    fn from(fehler: SandboxPlanFehler) -> Self {
        Self::Plan(fehler)
    }
}

impl fmt::Display for AppContainerFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plan(p) => write!(f, "AppContainer: {p}"),
            Self::ProfilNameUngueltig(name) => {
                write!(f, "AppContainer: invalid profile name `{name}`")
            }
            Self::UnsichererWindowsPfad(p) => {
                write!(f, "AppContainer: unsafe Windows path: {}", p.display())
            }
            Self::VerbotenerPfadInFreigabe { pfad, verboten } => {
                write!(
                    f,
                    "AppContainer: path {} collides (case-insensitive) with forbidden path {}",
                    pfad.display(),
                    verboten.display()
                )
            }
            Self::MaskeInFreigabe { quelle, pfad } => {
                write!(
                    f,
                    "AppContainer: mask {} inside {} rejected (fail-closed)",
                    pfad.display(),
                    quelle.display()
                )
            }
        }
    }
}

impl std::error::Error for AppContainerFehler {}

impl AppContainerPlan {
    /// Builds a fail-closed validated [`AppContainerPlan`] from a [`SandboxPlan`].
    ///
    /// # Errors
    /// Returns [`AppContainerFehler`] on invalid profile names, UNC/device paths,
    /// case-insensitive collisions with forbidden paths, or non-isolatable masks.
    pub fn bauen(profil_name: &str, plan: &SandboxPlan) -> Result<Self, AppContainerFehler> {
        pruefe_profil_name(profil_name)?;
        plan.pruefen()?;

        for pfad in plan
            .alle_freigegebenen_pfade()
            .into_iter()
            .chain(plan.verbotene_pfade.iter())
            .chain(plan.maskiert.iter())
            .chain(std::iter::once(&plan.home))
        {
            pruefe_windows_pfad(pfad)?;
        }

        let freigegeben = plan.alle_freigegebenen_pfade();
        for pfad in &freigegeben {
            for verboten in &plan.verbotene_pfade {
                if pfad_ueberlappt(pfad, verboten, true) {
                    return Err(AppContainerFehler::VerbotenerPfadInFreigabe {
                        pfad: (*pfad).clone(),
                        verboten: verboten.clone(),
                    });
                }
            }
        }

        // Fail-closed: a mask inside an NTFS grant is never silently ignored.
        for quelle in &freigegeben {
            for maske in &plan.maskiert {
                if pfad_ueberlappt(quelle, maske, true) {
                    return Err(AppContainerFehler::MaskeInFreigabe {
                        quelle: (*quelle).clone(),
                        pfad: maske.clone(),
                    });
                }
            }
        }

        let mut acl = Vec::new();
        for verboten in &plan.verbotene_pfade {
            acl.push(AclEintrag {
                pfad: verboten.clone(),
                zugriff: AclZugriff::Deny,
            });
        }
        for pfad in &plan.ausfuehrbar {
            acl.push(AclEintrag {
                pfad: pfad.clone(),
                zugriff: AclZugriff::ReadExecute,
            });
        }
        if !plan.arbeitsverzeichnis_schreibbar {
            acl.push(AclEintrag {
                pfad: plan.arbeitsverzeichnis.clone(),
                zugriff: AclZugriff::Read,
            });
        }
        for pfad in &plan.nur_lesen {
            acl.push(AclEintrag {
                pfad: pfad.clone(),
                zugriff: AclZugriff::Read,
            });
        }
        acl.push(AclEintrag {
            pfad: plan.temp_verzeichnis.clone(),
            zugriff: AclZugriff::ReadWrite,
        });
        if plan.arbeitsverzeichnis_schreibbar {
            acl.push(AclEintrag {
                pfad: plan.arbeitsverzeichnis.clone(),
                zugriff: AclZugriff::ReadWrite,
            });
        }
        for pfad in &plan.schreibbar {
            acl.push(AclEintrag {
                pfad: pfad.clone(),
                zugriff: AclZugriff::ReadWrite,
            });
        }

        let (netz, capabilities) = match plan.netz {
            SandboxNetz::Aus => (AppContainerNetz::KeinNetz, Vec::new()),
            SandboxNetz::NurLoopbackProxy { port } => {
                (AppContainerNetz::NurLoopbackProxy { port }, Vec::new())
            }
            SandboxNetz::Voll => (AppContainerNetz::InternetClient, vec!["internetClient"]),
        };

        let job = JobGrenzen {
            kill_on_close: true,
            breakaway_erlaubt: false,
            max_prozesse: plan.max_prozesse,
            max_speicher_bytes: plan.max_speicher_bytes,
        };

        Ok(Self {
            profil_name: profil_name.to_owned(),
            acl,
            job,
            netz,
            capabilities,
        })
    }
}

fn pruefe_profil_name(name: &str) -> Result<(), AppContainerFehler> {
    if name.is_empty()
        || name.len() > MAX_PROFIL_NAME_LEN
        || !name.starts_with(PROFIL_NAME_PRAEFIX)
        || name.len() == PROFIL_NAME_PRAEFIX.len()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(AppContainerFehler::ProfilNameUngueltig(name.to_owned()));
    }
    Ok(())
}

fn pruefe_windows_pfad(pfad: &Path) -> Result<(), AppContainerFehler> {
    let text = pfad.to_string_lossy();
    if text.starts_with("\\\\") || text.starts_with("//") {
        return Err(AppContainerFehler::UnsichererWindowsPfad(
            pfad.to_path_buf(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{AclZugriff, AppContainerFehler, AppContainerNetz, AppContainerPlan};
    use crate::plattform::{SandboxNetz, SandboxPlan};

    fn windows_plan() -> SandboxPlan {
        let mut plan = SandboxPlan::neu(
            PathBuf::from("C:\\Users\\Alice\\Work\\Repo"),
            PathBuf::from("C:\\Users\\Alice"),
            PathBuf::from("C:\\Users\\Alice\\AppData\\Local\\Kalnor\\Tmp\\run1"),
        );
        plan.ausfuehrbar
            .push(PathBuf::from("C:\\Program Files\\Git\\bin\\git.exe"));
        plan.verbotene_pfade
            .push(PathBuf::from("C:\\Users\\Alice\\Secrets"));
        plan
    }

    #[test]
    fn baut_minimalen_appcontainer_plan_mit_job_grenzen() {
        let plan = AppContainerPlan::bauen("kalnor.run.abc123", &windows_plan()).unwrap();
        assert_eq!(plan.profil_name, "kalnor.run.abc123");
        assert!(plan.job.kill_on_close);
        assert!(!plan.job.breakaway_erlaubt);
        assert_eq!(plan.netz, AppContainerNetz::KeinNetz);
        assert!(plan.capabilities.is_empty());
        assert_eq!(plan.acl[0].zugriff, AclZugriff::Deny);
        assert!(
            plan.acl
                .iter()
                .any(|e| e.pfad == Path::new("C:\\Users\\Alice\\Work\\Repo")
                    && e.zugriff == AclZugriff::Read)
        );
        assert!(plan.acl.iter().any(|e| e.pfad
            == Path::new("C:\\Program Files\\Git\\bin\\git.exe")
            && e.zugriff == AclZugriff::ReadExecute));
    }

    #[test]
    fn proxy_hat_keine_capabilities_und_voll_nur_internet_client() {
        let mut proxy_plan = windows_plan();
        proxy_plan.netz = SandboxNetz::NurLoopbackProxy { port: 43210 };
        let gebaut = AppContainerPlan::bauen("kalnor.run.proxy", &proxy_plan).unwrap();
        assert_eq!(
            gebaut.netz,
            AppContainerNetz::NurLoopbackProxy { port: 43210 }
        );
        assert!(gebaut.capabilities.is_empty());

        let mut voll = windows_plan();
        voll.netz = SandboxNetz::Voll;
        let gebaut_voll = AppContainerPlan::bauen("kalnor.run.voll", &voll).unwrap();
        assert_eq!(gebaut_voll.netz, AppContainerNetz::InternetClient);
        assert_eq!(gebaut_voll.capabilities, vec!["internetClient"]);
    }

    #[test]
    fn lehnt_ungueltige_profilnamen_unc_und_case_insensitive_verbot_ab() {
        let lang = format!("kalnor.{}", "a".repeat(60));
        for schlecht in ["", "kalnor.", "fremd.run.1", "kalnor.mit leer", &lang] {
            assert!(matches!(
                AppContainerPlan::bauen(schlecht, &windows_plan()),
                Err(AppContainerFehler::ProfilNameUngueltig(_))
            ));
        }

        for unsicher in [
            "\\\\server\\share\\repo",
            "\\\\?\\C:\\Users\\Alice\\Work",
            "\\\\.\\PhysicalDrive0",
        ] {
            let mut p = windows_plan();
            p.nur_lesen.push(PathBuf::from(unsicher));
            assert!(matches!(
                AppContainerPlan::bauen("kalnor.run.unc", &p),
                Err(AppContainerFehler::UnsichererWindowsPfad(_))
            ));
        }

        let mut ci = windows_plan();
        ci.nur_lesen
            .push(PathBuf::from("c:\\users\\alice\\secrets\\key.env"));
        assert!(matches!(
            AppContainerPlan::bauen("kalnor.run.ci", &ci),
            Err(AppContainerFehler::VerbotenerPfadInFreigabe { .. })
        ));

        let mut maske = windows_plan();
        maske
            .maskiert
            .push(PathBuf::from("c:\\users\\alice\\work\\repo\\.env"));
        assert!(matches!(
            AppContainerPlan::bauen("kalnor.run.maske", &maske),
            Err(AppContainerFehler::MaskeInFreigabe { .. })
        ));
    }
}
