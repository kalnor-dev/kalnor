//! Backend-Adapter `claude`: Profil, Abo-Policy, Mapper, Limit und Lauf.

#[cfg(target_os = "linux")]
mod fehler;
#[cfg(target_os = "linux")]
mod lauf;
mod limit;
mod mapper;
#[cfg(target_os = "linux")]
mod policy;
#[cfg(target_os = "linux")]
mod profil;

#[cfg(target_os = "linux")]
pub use fehler::ClaudeFehler;
#[cfg(target_os = "linux")]
pub use lauf::{ClaudeLaufErgebnis, ClaudeLaufSpez, claude_lauf};
pub use limit::{MAX_VERSUCHE, naechster_versuch};
pub use mapper::ClaudeMapper;
#[cfg(target_os = "linux")]
pub use policy::{env_erlaubt, env_explizit, kind_env, pruefe_abo_policy};
#[cfg(target_os = "linux")]
pub use profil::{BEFEHLS_SANDBOX_EINSTELLUNGEN, ClaudeProfil, claude_args, pruefe_budget};
