use std::process::ExitCode;

use clap::Parser;
use clap::error::ErrorKind;
use kalnor::cli::{Befehl, Cli};
use kalnor::terminal::meldung_sicher;

pub(super) fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(fehler)
            if matches!(
                fehler.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            let _ = fehler.print();
            return ExitCode::SUCCESS;
        }
        Err(fehler) => {
            eprintln!("{}", meldung_sicher(&fehler.to_string()));
            return ExitCode::from(2);
        }
    };
    let ergebnis = match cli.befehl {
        Befehl::Wissen(args) => kalnor::wissen::ausfuehren(args),
        Befehl::Env(args) => kalnor::env_sync::ausfuehren(args),
        Befehl::Backup(args) => kalnor::backup::ausfuehren(args),
        Befehl::Usage(args) => kalnor::usage_check::windows_ausfuehren(args),
        Befehl::Statusline => Ok(kalnor::statusline::ausfuehren()),
        Befehl::Setup(args) => kalnor::setup::ausfuehren(args),
        Befehl::Uninstall(args) => kalnor::uninstall::ausfuehren(args),
        Befehl::Hook(kalnor::cli::HookBefehl::SessionStart) => {
            Ok(kalnor::hook_session_start::ausfuehren())
        }
        Befehl::Hook(kalnor::cli::HookBefehl::PreToolUse) => {
            eprintln!("BLOCKIERT: Secrets- und Archiv-Guard sind unter Windows nicht verfuegbar.");
            Ok(2)
        }
        Befehl::Changes(_) | Befehl::Apply(_) | Befehl::Discard(_) => {
            eprintln!(
                "Arbeitskopien sind unter Windows nicht verfügbar. \
                 Die geschützte Overlay-Projektion erfordert den Linux-Build."
            );
            return ExitCode::from(2);
        }
    };
    match ergebnis {
        Ok(code) => ExitCode::from(code as u8),
        Err(fehler) => {
            eprintln!("{}", meldung_sicher(&fehler.to_string()));
            ExitCode::from(fehler.exit_code() as u8)
        }
    }
}
