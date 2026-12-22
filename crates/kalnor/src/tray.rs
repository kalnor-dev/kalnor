//! Aktiviert das paketierte Statussymbol für längere, interaktive CLI-Sitzungen.
//! Die Desktop-Shell und der Dienst teilen dieselbe grafische Benutzersitzung.

use std::io::{self, IsTerminal};
use std::process::{Command, Stdio};

use kalnor::cli::{Befehl, ChainBefehl, WebBefehl};

/// Die Arch-Unit ist optional für den CLI-Prozess. Ihr Startfehler oder eine
/// fehlende grafische Sitzung beeinflusst die Ausführung des Auftrags nicht.
pub(crate) fn bei_interaktivem_start(befehl: &Befehl) {
    if option_env!("KALNOR_PAKET_ELECTRON").is_none()
        || !mit_arbeitsflaeche(befehl)
        || !io::stdin().is_terminal()
        || !io::stdout().is_terminal()
        || !io::stderr().is_terminal()
        || !lokaler_desktop(|name| std::env::var_os(name).is_some_and(|wert| !wert.is_empty()))
    {
        return;
    }
    // Der Benutzermanager besitzt den Prozess unabhängig von Konsole und
    // Prozessgruppe des Chats. --no-block wartet lediglich auf das Einreihen.
    let _ = Command::new("/usr/bin/systemctl")
        .args(["--user", "--no-block", "start", "kalnor-tray.service"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn mit_arbeitsflaeche(befehl: &Befehl) -> bool {
    match befehl {
        Befehl::Chat(_) => true,
        Befehl::Run(args) => !args.explain,
        Befehl::Chain(args) => matches!(args.befehl, ChainBefehl::Run(_)),
        Befehl::Web(args) => matches!(args.befehl, None | Some(WebBefehl::Serve)),
        _ => false,
    }
}

fn lokaler_desktop(gesetzt: impl Fn(&str) -> bool) -> bool {
    // Die System-Unit benutzt das reguläre Profil. Isolierte Datenordner,
    // CI und entfernte (auch grafisch weitergeleitete) Terminals ausnehmen.
    ["DISPLAY", "WAYLAND_DISPLAY"].into_iter().any(&gesetzt)
        && ![
            "SSH_CONNECTION",
            "SSH_TTY",
            "CI",
            "KALNOR_DATA",
            "KALNOR_CONFIG",
        ]
        .into_iter()
        .any(gesetzt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use kalnor::cli::Cli;

    #[test]
    fn nur_lokale_grafische_arbeitssitzungen_aktivieren_den_tray() {
        for (variablen, soll) in [
            (&["DISPLAY"][..], true),
            (&["WAYLAND_DISPLAY"][..], true),
            (&[][..], false),
            (&["DISPLAY", "SSH_CONNECTION"][..], false),
            (&["DISPLAY", "CI"][..], false),
            (&["DISPLAY", "KALNOR_DATA"][..], false),
        ] {
            assert_eq!(lokaler_desktop(|name| variablen.contains(&name)), soll);
        }
        for (args, soll) in [
            (&["chat"][..], true),
            (&["run", "--cwd", ".", "--", "Auftrag"][..], true),
            (
                &["run", "--explain", "--cwd", ".", "--", "Auftrag"][..],
                false,
            ),
            (&["chain", "run", "--cwd", ".", "--", "Auftrag"][..], true),
            (&["web", "serve"][..], true),
            (&["web", "open", "--desktop"][..], false),
            (&["status"][..], false),
        ] {
            let cli = Cli::try_parse_from(std::iter::once("kalnor").chain(args.iter().copied()))
                .expect("Testbefehl");
            assert_eq!(mit_arbeitsflaeche(&cli.befehl), soll);
        }
    }
}
