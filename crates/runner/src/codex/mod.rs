//! Backend-Adapter `codex`: Profil, Abo-Policy, Mapper und Lauf.

#[cfg(target_os = "linux")]
mod fehler;
mod kollaboration;
#[cfg(target_os = "linux")]
mod lauf;
mod mapper;
#[cfg(target_os = "linux")]
mod policy;
#[cfg(target_os = "linux")]
mod profil;

#[cfg(target_os = "linux")]
pub use fehler::CodexFehler;
pub use kollaboration::kollaboration_aus_altbestand;
#[cfg(target_os = "linux")]
pub use lauf::{CodexHuelle, CodexLaufErgebnis, CodexLaufSpez, codex_lauf};
pub use mapper::{CodexBasis, CodexMapper};
#[cfg(target_os = "linux")]
pub use policy::{codex_env_erlaubt, codex_env_explizit, codex_kind_env, pruefe_codex_policy};
#[cfg(target_os = "linux")]
pub use profil::{CodexProfil, CodexSandbox, codex_args};
