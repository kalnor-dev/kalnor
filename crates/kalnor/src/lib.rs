//! Bibliothek des kalnor-Binarys: CLI-Definition und Unterbefehle.

#[cfg(not(windows))]
pub mod agy;
#[cfg(any(not(windows), test))]
#[path = "hook/agy_pre_tool_use.rs"]
mod agy_pre_tool_use;
#[cfg(not(windows))]
pub mod anbieter;
pub mod appearance;
#[cfg(not(windows))]
pub mod backend;
#[cfg_attr(windows, path = "backup_windows.rs")]
pub mod backup;
mod backup_args;
#[cfg(not(windows))]
pub mod befehle;
#[cfg(not(windows))]
pub mod bericht;
#[cfg(not(windows))]
pub mod bilder;
#[cfg(not(windows))]
pub mod broker;
#[cfg(not(windows))]
pub mod chat;
#[cfg_attr(windows, path = "cli_windows.rs")]
pub mod cli;
#[cfg(not(windows))]
pub mod codex;
#[cfg(not(windows))]
pub mod effort;
pub mod egress;
pub mod einstellungen;
#[cfg(not(windows))]
pub mod elicitation;
mod env_args;
#[cfg_attr(windows, path = "env_sync/windows.rs")]
pub mod env_sync;
#[cfg(not(windows))]
pub mod ergebnisse;
#[cfg(not(windows))]
pub mod extern_verbrauch;
pub mod fehler;
#[cfg(not(windows))]
pub mod fehlermeldung;
#[cfg(not(windows))]
pub mod geheimnis_proxy;
pub mod git_worktree;
pub mod hilfsprozess;
#[cfg(not(windows))]
pub mod hook;
#[cfg(windows)]
#[path = "hook/session_start.rs"]
pub mod hook_session_start;
#[cfg(not(windows))]
pub mod huelle;
pub mod install_state;
#[cfg(not(windows))]
pub mod katalog;
#[cfg(not(windows))]
pub mod kette;
#[cfg_attr(windows, path = "konfig_windows.rs")]
pub mod konfig;
#[cfg(not(windows))]
pub mod kontingente;
#[cfg(not(windows))]
pub mod kontingente_codex;
#[cfg(not(windows))]
pub mod llama;
#[cfg(not(windows))]
pub mod lokal;
#[cfg(not(windows))]
pub mod recherche;
#[cfg(not(windows))]
pub mod rechte;
#[cfg(not(windows))]
pub mod routing;
#[cfg(not(windows))]
pub mod selbsttest;
pub mod setup;
#[cfg(not(windows))]
pub mod skilldatei;
pub mod sprache;
pub mod standards;
pub mod statusline;
pub mod tasks;
pub mod terminal;
pub mod theme_pack;
pub mod ui_check;
pub mod uninstall;
mod unterhaltung;
mod usage_args;
pub mod usage_check;
pub mod usage_sync;
pub mod verbrauch_archiv;
#[cfg(not(windows))]
pub mod waehrung;
#[cfg(not(windows))]
pub mod web;
#[cfg(not(windows))]
pub mod werkzeugsatz;
pub mod wissen;
mod wissen_args;
pub mod zeitplan;
pub mod zugriff;
