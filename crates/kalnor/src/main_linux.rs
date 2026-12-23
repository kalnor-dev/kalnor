//! Einstieg des kalnor-Binarys: Trampolin, Signale, Unterbefehle.

use std::ffi::OsString;
use std::process::ExitCode;
use std::thread;

use clap::Parser;
use clap::error::ErrorKind;
use kalnor_provider::{
    WERKZEUG_MARKER, WERKZEUG_MARKER_AUSFUEHREN, WERKZEUG_MARKER_SCHREIBEN, Zugriff,
    werkzeug_modus_ausfuehren,
};
use kalnor_runner::{Abbruch, TRAMPOLIN_MARKER, trampolin_ausfuehren};
use signal_hook::consts::{SIGINT, SIGTERM};

use kalnor::befehle;
use kalnor::cli::{Befehl, Cli};
use kalnor::fehler::Fehler;
use kalnor::selbsttest;
use kalnor::web;
use rustix::fs::Mode;

#[cfg(target_os = "linux")]
#[path = "tray.rs"]
mod tray;

pub(super) fn main() -> ExitCode {
    let argumente: Vec<OsString> = std::env::args_os().collect();
    if argumente
        .get(1)
        .is_some_and(|wert| wert == TRAMPOLIN_MARKER)
    {
        trampolin_ausfuehren(argumente);
    }

    if argumente
        .get(1)
        .is_some_and(|wert| wert == kalnor_sandbox::EGRESS_BRIDGE_MARKER)
    {
        kalnor_sandbox::egress_bridge_ausfuehren(argumente);
    }

    if argumente
        .get(1)
        .is_some_and(|wert| wert == kalnor::llama::lauf::AUFSICHT_MARKER)
    {
        let Some(name) = argumente.get(2).and_then(|n| n.to_str()) else {
            eprintln!("aufsicht: Servername fehlt");
            return ExitCode::from(64);
        };
        return match kalnor::llama::lauf::aufsicht(name) {
            Ok(code) => ExitCode::from(code as u8),
            Err(fehler) => {
                melde(&fehler);
                ExitCode::from(1)
            }
        };
    }

    if argumente.get(1).is_some_and(|wert| wert == WERKZEUG_MARKER) {
        match werkzeug_modus_ausfuehren(Zugriff::Lesen) {
            Ok(()) => return ExitCode::SUCCESS,
            Err(fehler) => {
                melde(format!("Werkzeug: {fehler}"));
                return ExitCode::from(1);
            }
        }
    }

    if argumente
        .get(1)
        .is_some_and(|wert| wert == WERKZEUG_MARKER_SCHREIBEN)
    {
        match werkzeug_modus_ausfuehren(Zugriff::Schreiben) {
            Ok(()) => return ExitCode::SUCCESS,
            Err(fehler) => {
                melde(format!("Werkzeug: {fehler}"));
                return ExitCode::from(1);
            }
        }
    }

    if argumente
        .get(1)
        .is_some_and(|wert| wert == WERKZEUG_MARKER_AUSFUEHREN)
    {
        match werkzeug_modus_ausfuehren(Zugriff::Ausfuehren) {
            Ok(()) => return ExitCode::SUCCESS,
            Err(fehler) => {
                melde(format!("Werkzeug: {fehler}"));
                return ExitCode::from(1);
            }
        }
    }

    // Eigene Daten (Ledger, PID-, Rohstromdateien) unabhaengig vom Aufruf
    // mit Nur-Owner-Rechten anlegen.
    rustix::process::umask(Mode::from_bits_truncate(0o077));

    // Ohne Befehl startet die interaktive Unterhaltung (`kalnor` = `kalnor chat`).
    let mut aufruf = argumente;
    if aufruf.len() == 1 {
        aufruf.push(OsString::from("chat"));
    }
    let cli = match Cli::try_parse_from(aufruf) {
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
        Err(fehler) if fehler.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            let _ = fehler.print();
            return ExitCode::from(2);
        }
        Err(fehler) => {
            melde(clap_fehler_text(&fehler));
            return ExitCode::from(2);
        }
    };

    // Rechte der Kalnor-Ordner pruefen und bei Bedarf reparieren.
    if let Err(fehler) = kalnor::rechte::start_pruefung() {
        melde(&fehler);
        return ExitCode::from(fehler.exit_code() as u8);
    }

    #[cfg(target_os = "linux")]
    tray::bei_interaktivem_start(&cli.befehl);

    let ergebnis = match cli.befehl {
        Befehl::Katalog(args) => befehle::katalog(args),
        Befehl::Run(args) => {
            if args.explain {
                let abbruch = Abbruch::neu();
                befehle::run(args, &abbruch)
            } else {
                let abbruch = Abbruch::neu();
                let signale = match Signale::installieren(abbruch.clone()) {
                    Ok(signale) => signale,
                    Err(fehler) => {
                        melde(&fehler);
                        return ExitCode::from(fehler.exit_code() as u8);
                    }
                };
                let ergebnis = befehle::run(args, &abbruch);
                drop(signale);
                ergebnis
            }
        }
        Befehl::Chat(args) => kalnor::chat::chat(args),
        Befehl::Models(args) => befehle::modelle(args),
        Befehl::Chain(args) => match args.befehl {
            kalnor::cli::ChainBefehl::Run(args) => {
                let abbruch = Abbruch::neu();
                let signale = match Signale::installieren(abbruch.clone()) {
                    Ok(signale) => signale,
                    Err(fehler) => {
                        melde(&fehler);
                        return ExitCode::from(fehler.exit_code() as u8);
                    }
                };
                let ergebnis = kalnor::kette::befehl::run(args, &abbruch);
                drop(signale);
                ergebnis
            }
            kalnor::cli::ChainBefehl::Status(args) => kalnor::kette::befehl::status(args),
            kalnor::cli::ChainBefehl::Cancel(args) => kalnor::kette::befehl::cancel(args),
            kalnor::cli::ChainBefehl::Proceed(args) => kalnor::kette::befehl::proceed(args),
            kalnor::cli::ChainBefehl::Report(args) => kalnor::kette::befehl::report(args),
            kalnor::cli::ChainBefehl::Route(args) => kalnor::kette::befehl::route(args),
        },
        Befehl::Web(args) => match match args.befehl {
            Some(kalnor::cli::WebBefehl::Login) => web::web_anmeldung(),
            Some(kalnor::cli::WebBefehl::Open { app, desktop }) => web::web_oeffnen(app, desktop),
            Some(kalnor::cli::WebBefehl::InstallDesktop { uninstall }) => {
                web::web_install_desktop(uninstall)
            }
            None | Some(kalnor::cli::WebBefehl::Serve) => web::web(args),
        } {
            Ok(code) => return ExitCode::from(code as u8),
            Err(fehler) => {
                melde(&fehler);
                return ExitCode::from(fehler.exit_code() as u8);
            }
        },
        Befehl::Status(args) => befehle::status(args),
        Befehl::Events(args) => befehle::events(args),
        Befehl::Search(args) => befehle::search(args),
        Befehl::Kill(args) => befehle::kill(args),
        Befehl::Recover(args) => befehle::recover(args),
        Befehl::Resolve(args) => befehle::resolve(args),
        Befehl::Report(args) => befehle::report(args),
        Befehl::Quota(args) => befehle::quota(args),
        Befehl::Wissen(args) => kalnor::wissen::ausfuehren(args),
        Befehl::Backup(args) => kalnor::backup::ausfuehren(args),
        Befehl::Hook(args) => kalnor::hook::ausfuehren(args),
        Befehl::Env(args) => kalnor::env_sync::ausfuehren(args),
        Befehl::Usage(args) => befehle::usage(args),
        Befehl::Provider(args) => befehle::provider(args),
        Befehl::Settings(args) => befehle::settings(args),
        Befehl::Local(args) => befehle::local(args),
        Befehl::Statusline => befehle::statusline(),
        Befehl::Aenderungen(args) => befehle::aenderungen(args),
        Befehl::Uebernehmen(args) => befehle::uebernehmen(args),
        Befehl::Verwerfen(args) => befehle::verwerfen(args),
        Befehl::Worktree(args) => befehle::worktree(args),
        Befehl::Files(args) => befehle::dateien(args),
        Befehl::Export(args) => befehle::exportieren(args),
        Befehl::Open(args) => befehle::ordner_oeffnen(args),
        Befehl::Approve(args) => befehle::approve(args),
        Befehl::McpProxy(args) => kalnor::broker::proxy(&args.socket),
        Befehl::Selbsttest(args) => selbsttest::selbsttest(args),
        Befehl::UiCheck(args) => kalnor::ui_check::ausfuehren(args),
        Befehl::Standards(args) => kalnor::standards::ausfuehren(args),
        Befehl::Schedule(args) => kalnor::zeitplan::ausfuehren(args),
        Befehl::Tasks(args) => kalnor::tasks::ausfuehren(args),
        Befehl::Setup(args) => kalnor::setup::ausfuehren(args),
        Befehl::Uninstall(args) => kalnor::uninstall::ausfuehren(args),
    };

    match ergebnis {
        Ok(code) => ExitCode::from(code as u8),
        Err(fehler) => {
            melde(&fehler);
            ExitCode::from(fehler.exit_code() as u8)
        }
    }
}

/// Fehlermeldung auf stderr. Fehlertexte enthalten Fremdtext (Dateinamen, Servermeldungen,
/// Programmausgaben): Steuerzeichen und Escape-Sequenzen werden entfernt, Folgezeilen
/// mehrzeiliger Meldungen eingerueckt.
fn melde(text: impl std::fmt::Display) {
    eprintln!("{}", kalnor::terminal::meldung_sicher(&text.to_string()));
}

/// Uebersetzt eine clap-Fehlermeldung in deutsches ASCII.
fn clap_fehler_text(fehler: &clap::Error) -> String {
    use clap::error::{ContextKind, ErrorKind as Kind};

    let wert = |art: ContextKind| fehler.get(art).map(|text| text.to_string());

    match fehler.kind() {
        Kind::UnknownArgument => {
            format!(
                "unbekanntes Argument: {}",
                wert(ContextKind::InvalidArg).unwrap_or_default()
            )
        }
        Kind::InvalidSubcommand => format!(
            "unbekannter Unterbefehl: {}",
            wert(ContextKind::InvalidSubcommand).unwrap_or_default()
        ),
        Kind::MissingSubcommand => "Unterbefehl fehlt".to_owned(),
        Kind::MissingRequiredArgument => format!(
            "fehlendes Argument: {}",
            wert(ContextKind::InvalidArg).unwrap_or_default()
        ),
        Kind::InvalidValue | Kind::ValueValidation => {
            let text = format!(
                "ungültiger Wert: {}",
                wert(ContextKind::InvalidValue)
                    .or_else(|| wert(ContextKind::InvalidArg))
                    .unwrap_or_default()
            );
            // `--backend` prueft die Registry; deren Meldung nennt die erlaubten Namen und, bei
            // einer unbrauchbaren eigenen Anbieterdatei, den Grund.
            match std::error::Error::source(fehler) {
                Some(grund)
                    if wert(ContextKind::InvalidArg).is_some_and(|a| a.contains("--backend")) =>
                {
                    format!("{text}: {grund}")
                }
                _ => text,
            }
        }
        Kind::TooManyValues | Kind::TooFewValues | Kind::WrongNumberOfValues => format!(
            "falsche Anzahl Werte: {}",
            wert(ContextKind::InvalidArg).unwrap_or_default()
        ),
        _ => "ungültige Argumente".to_owned(),
    }
}

/// Signal-Handler fuer die Lebenszeit des Prozesses.
///
/// Das erste SIGINT oder SIGTERM loest das Abbruch-Handle aus; der
/// Supervisor beendet die Lauf-cgroup ueber SIGTERM und dann cgroup.kill.
/// Ein zweites SIGINT loest den harten Abbruch aus: der Supervisor ueberspringt
/// den SIGTERM-Vorlauf und sendet sofort `cgroup.kill`; danach schliesst der
/// Lauf regulaer ab. Es wird kein `process::exit` verwendet.
struct Signale {
    _faden: thread::JoinHandle<()>,
}

impl Signale {
    fn installieren(abbruch: Abbruch) -> Result<Signale, Fehler> {
        let mut signale = signal_hook::iterator::Signals::new([SIGINT, SIGTERM])?;
        let faden = thread::spawn(move || {
            let mut int_zaehler = 0_u32;
            for signal in signale.forever() {
                if signal == SIGINT {
                    int_zaehler = int_zaehler.saturating_add(1);
                    if int_zaehler >= 2 {
                        abbruch.ausloesen_hart();
                        continue;
                    }
                }
                abbruch.ausloesen();
            }
        });
        Ok(Signale { _faden: faden })
    }
}
