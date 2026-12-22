//! `kalnor-desktop-mcp [--config <desktop.v1.json>]`
//!
//! Startet nur, wenn `desktop_bedienen` in der Konfiguration `true` ist
//! (Standard false: Exit 2).

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use kalnor_desktop::konfig::{Konfig, konfig_pfad, notaus_standard};
#[cfg(target_os = "macos")]
use kalnor_desktop::macos::MacOsBackend as SystemBackend;
use kalnor_desktop::mcp::{Server, laufen};
#[cfg(target_os = "linux")]
use kalnor_desktop::portal::PortalBackend as SystemBackend;
use kalnor_desktop::sitzung::{Sitzung, Vorgabe};
#[cfg(windows)]
use kalnor_desktop::windows::WindowsBackend as SystemBackend;

fn fehler_ende(text: &str) -> ExitCode {
    eprintln!("kalnor-desktop-mcp: {text}");
    ExitCode::from(2)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let mut cfg_arg: Option<PathBuf> = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--config" => match args.next() {
                Some(p) => cfg_arg = Some(PathBuf::from(p)),
                None => return fehler_ende("--config braucht einen Pfad"),
            },
            _ => return fehler_ende(&format!("unbekanntes Argument '{a}'")),
        }
    }
    let Some(pfad) = konfig_pfad(cfg_arg) else {
        return fehler_ende("Konfigurationspfad unbestimmbar (HOME/KALNOR_CONFIG)");
    };
    let Some(notaus) = notaus_standard() else {
        return fehler_ende("XDG_RUNTIME_DIR / LOCALAPPDATA / TMPDIR fehlt");
    };
    let konfig = match Konfig::laden(&pfad, notaus) {
        Ok(k) => k,
        Err(e) => return fehler_ende(&e.to_string()),
    };
    let signal = Arc::new(AtomicBool::new(false));
    let vorgabe = match Vorgabe::aus_umgebung(|n| std::env::var(n).ok()) {
        Ok(v) => v,
        Err(e) => return fehler_ende(&e.to_string()),
    };
    let sitzung = match Sitzung::neu(SystemBackend::neu(), konfig, signal.clone()) {
        Ok(s) => s,
        Err(e) => return fehler_ende(&e.to_string()),
    };
    let sitzung = match vorgabe {
        Some(v) => sitzung.mit_vorgabe(v),
        None => sitzung,
    };
    match laufen(Server::neu(sitzung), signal).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fehler_ende(&format!("E/A-Fehler: {e}")),
    }
}
