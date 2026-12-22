//! Schicht `runner`: Supervisor fuer einen Kindprozess in einer cgroup v2.
//!
//! Der Supervisor kennt weder Ledger noch Ereignisse. Er liefert Zeilen und
//! ein Abschlussergebnis an den Aufrufer; Ereignisse bauen spaetere Schichten.
//!
//! Unter Windows sind nur die portablen Bausteine verfuegbar. Start und
//! Recovery erfordern den Linux-Supervisor.
#![cfg_attr(
    not(target_os = "linux"),
    doc = r#"
```compile_fail
use kalnor_runner::{Supervisor, agy_lauf, claude_lauf, codex_lauf, recover};
```
"#
)]

pub mod agy;
#[cfg(target_os = "linux")]
pub mod cgroup;
pub mod claude;
pub mod codex;
pub mod fehler;
pub mod gateway;
mod gemeinsam;
pub mod huelle;
#[cfg(target_os = "linux")]
pub mod live;
#[cfg(target_os = "linux")]
pub mod pid_datei;
#[cfg(target_os = "linux")]
pub mod prozess;
pub mod rohstrom;
#[cfg(target_os = "linux")]
pub mod supervisor;
#[cfg(target_os = "linux")]
pub mod trampolin;
pub mod typen;

pub use agy::AgyMapper;
#[cfg(target_os = "linux")]
pub use agy::{
    AgyFehler, AgyLaufErgebnis, AgyLaufSpez, AgyProfil, agy_args, agy_env_erlaubt,
    agy_env_explizit, agy_kind_env, agy_lauf, agy_stream_eingabe_zeile, pruefe_agy_policy,
    pruefe_agy_settings_wert,
};
#[cfg(target_os = "linux")]
pub use cgroup::LaufCgroup;
#[cfg(target_os = "linux")]
pub use claude::{
    ClaudeFehler, ClaudeLaufErgebnis, ClaudeLaufSpez, ClaudeProfil, claude_args, claude_lauf,
    env_erlaubt, env_explizit, kind_env, pruefe_abo_policy, pruefe_budget as claude_pruefe_budget,
};
pub use claude::{ClaudeMapper, MAX_VERSUCHE, naechster_versuch};
pub use codex::{CodexBasis, CodexMapper};
#[cfg(target_os = "linux")]
pub use codex::{
    CodexFehler, CodexHuelle, CodexLaufErgebnis, CodexLaufSpez, CodexProfil, CodexSandbox,
    codex_args, codex_env_erlaubt, codex_env_explizit, codex_kind_env, codex_lauf,
    pruefe_codex_policy,
};
pub use fehler::{
    CgroupFehler, PidDateiFehler, ProzessFehler, RecoveryFehler, RohstromFehler, StatFehler,
    SupervisorFehler,
};
pub use gateway::{
    AGY_AUSFUEHREN_WERKZEUGE, AGY_GESPERRTE_WERKZEUGE, AGY_GESPERRTE_WERKZEUGE_ERWEITERT,
    AGY_LESEN_WERKZEUGE, AGY_MCP_WERKZEUGE, AGY_SCHREIBEN_WERKZEUGE, AgyStufe, FreigabeEmpfaenger,
    GATEWAY_PRAEFIX, GATEWAY_SERVER, GatewayEintrag, SeitenAnfrage, SeitenEreignis,
    agy_mcp_config_leer, agy_settings_json,
};
pub use gemeinsam::BildDaten;
pub use huelle::Huelle;
pub use kalnor_protokoll::{RunId, RunIdFehler};
#[cfg(target_os = "linux")]
pub use pid_datei::{PidDatei, supervisor_lebt};
#[cfg(target_os = "linux")]
pub use prozess::{ProzessStat, signalisiere_supervisor};
pub use rohstrom::{Rohstrom, rohstrom_aufraeumen};
#[cfg(target_os = "linux")]
pub use supervisor::{Supervisor, recover};
#[cfg(target_os = "linux")]
pub use trampolin::{TRAMPOLIN_HANDSCHLAG, TRAMPOLIN_MARKER, trampolin_ausfuehren};
pub use typen::{
    Abbruch, Abschlussergebnis, Beendigung, Grund, Kanal, Leben, RecoveryAktion, RestProzess,
    SupervisorKonfiguration, SupervisorSignal, Ueberlebender, Zeile, ZeilenZiel,
};
