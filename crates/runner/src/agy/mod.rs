//! Backend-Adapter `agy`: Profil, Abo-Policy, Mapper und Lauf fuer Antigravity CLI.

#[cfg(target_os = "linux")]
mod fehler;
#[cfg(target_os = "linux")]
mod lauf;
mod mapper;
#[cfg(target_os = "linux")]
mod policy;
#[cfg(target_os = "linux")]
mod profil;

#[cfg(target_os = "linux")]
pub use fehler::AgyFehler;
#[cfg(target_os = "linux")]
pub use lauf::{AgyLaufErgebnis, AgyLaufSpez, agy_lauf};
pub use mapper::AgyMapper;
#[cfg(target_os = "linux")]
pub use policy::{
    agy_env_erlaubt, agy_env_explizit, agy_kind_env, pruefe_agy_policy, pruefe_agy_settings_wert,
};
#[cfg(target_os = "linux")]
pub use profil::{AgyProfil, agy_args, agy_stream_eingabe_zeile};
