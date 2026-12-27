//! Schicht `sandbox`: Vertraulichkeitsklassen, Trifecta-Pruefung und
//! Laden der Vertraulichkeits-Konfiguration.

pub mod appcontainer;
pub mod egress_bridge;
pub mod egress_proxy;
pub mod klasse;
pub mod konfiguration;
pub mod lese_sandbox;
pub mod plattform;
pub mod seatbelt;
pub mod seccomp;
pub mod trifecta;

pub use appcontainer::{
    AclEintrag, AclZugriff, AppContainerFehler, AppContainerNetz, AppContainerPlan, JobGrenzen,
    MAX_PROFIL_NAME_LEN, PROFIL_NAME_PRAEFIX,
};
pub use egress_bridge::{EGRESS_BRIDGE_MARKER, EGRESS_BRIDGE_ZIEL, EGRESS_SOCKET_ZIEL};
#[cfg(unix)]
pub use egress_bridge::{EgressBridge, egress_bridge_ausfuehren};
pub use egress_proxy::{
    CredentialHandler, EgressEreignis, EgressFehler, EgressPolitik, EgressProxy, ProxyAnfrage,
    ProxyAntwort, ist_privates_ziel,
};
pub use klasse::{
    Auftragsdeklaration, Entscheidung, Vertraulichkeitsklasse, ZulaessigkeitsFehler,
    backend_zulaessig,
};
pub use konfiguration::{Konfiguration, KonfigurationsFehler};
pub use lese_sandbox::{
    ETC_GROESSE, HOME_GROESSE, Haertung, LeseSandbox, LeseSandboxFehler, SHM_GROESSE, TMP_GROESSE,
};
pub use plattform::{
    MIN_SPEICHER_BYTES, STANDARD_MAX_PROZESSE, STANDARD_MAX_SPEICHER_BYTES, SandboxNetz,
    SandboxPlan, SandboxPlanFehler, SandboxPlattform, ist_plausibel_absolut, pfad_ueberlappt,
    pfade_gleich,
};
pub use seatbelt::{SANDBOX_EXEC, SeatbeltFehler, SeatbeltProfil};
pub use seccomp::{SECCOMP_FD, SeccompDatei, SeccompFehler};
pub use trifecta::{Trifecta, TrifectaFehler};
