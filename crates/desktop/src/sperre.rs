//! Zentrale Pruefung einer App in dieser Reihenfolge (eindeutig, kein Konflikt moeglich):
//!
//! 1. FEST (im Code, nicht aenderbar): Kalnor-Fenster, Terminals, Polkit/UAC, Schluesselbund,
//!    Passwortmanager, pinentry, kdesu, Sperr- und Abmeldedialoge, Shell, Launcher, Portale,
//!    Systemeinstellungen. Ueberschreibt alles.
//! 2. App-Tabelle `apps` der Konfiguration: die ID selbst, sonst der Schluessel der Vorgabe-Gruppe;
//!    `erlaubt` hebt auch eine Vorgabe-Sperre auf, `gesperrt` sperrt.
//! 3. VORGABE (nicht gelistet): Browser, Mail, Messenger, Banking und Finanz, KI-Apps: gesperrt.
//! 4. Nicht gelistet und keine Vorgabe: der Modus (`sperrliste` = erlaubt, `allowlist` = gesperrt).
//!
//! Die Listen gibt es je System (Linux hier, Windows und macOS in `listen.rs`); geprueft wird immer
//! gegen die Listen ALLER Systeme (Wine-Fenster unter Linux tragen den Namen der Programmdatei,
//! `cmd.exe` ist dort genauso gesperrt; eine geteilte Konfiguration bleibt gueltig). Die Konstanten
//! `FEST` und `VORGABE` (Anzeige in den Einstellungen) sind die Listen des laufenden Systems.
//!
//! Ein gesperrtes Fenster wird nie bedient. Passwortfelder bleiben unabhaengig davon immer gesperrt
//! (`a11y.rs`).

use std::fmt;

use crate::fenster::Fenster;
use crate::konfig::{AppZustand, Konfig, SperrModus};
use crate::plattform::System;

mod listen;
pub use listen::{FEST_MACOS, FEST_WINDOWS, VORGABE_MACOS, VORGABE_WINDOWS};

/// Eine Gruppe von Apps: exakte App-IDs und Praefixe (klein geschrieben).
pub struct Gruppe {
    /// Kurzer Konfigurationsschluessel der Gruppe.
    pub name: &'static str,
    /// Menschenlesbarer Titel fuer Meldungen und Einstellungen.
    pub titel: &'static str,
    /// Exakt abzugleichende, kleingeschriebene App-IDs.
    pub exakt: &'static [&'static str],
    /// Kleingeschriebene Praefixe fuer App-IDs dieser Gruppe.
    pub praefix: &'static [&'static str],
}

impl Gruppe {
    /// Schluessel des Treffers (exakter Name oder Praefix), falls `id` zur Gruppe gehoert.
    #[must_use]
    pub fn treffer(&self, id: &str) -> Option<&'static str> {
        self.exakt
            .iter()
            .find(|e| **e == id)
            .or_else(|| self.praefix.iter().find(|p| id.starts_with(**p)))
            .copied()
    }
}

/// Feste Sperre (Linux): nicht aenderbar.
pub const FEST_LINUX: &[Gruppe] = &[
    Gruppe {
        name: "kalnor",
        titel: "Kalnor selbst",
        exakt: &["kalnor"],
        praefix: &[],
    },
    Gruppe {
        name: "geheimnisse",
        titel: "Passwörter, Schlüsselbund, Anmeldedialoge",
        exakt: &[
            "kwalletd",
            "kwalletd5",
            "kwalletd6",
            "kwalletmanager5",
            "org.kde.kwalletmanager",
            "org.kde.kwalletmanager5",
            "org.kde.ksecretd",
            "ksecretd",
            "polkit-kde-authentication-agent-1",
            "org.kde.polkit-kde-authentication-agent-1",
            "polkit-gnome-authentication-agent-1",
            "kdesu",
            "ksshaskpass",
            "gcr-prompter",
            "org.gnome.seahorse.application",
            "org.keepassxc.keepassxc",
            "keepassxc",
        ],
        praefix: &["pinentry", "bitwarden", "1password"],
    },
    Gruppe {
        name: "system",
        titel: "Sperrbildschirm und Systemeinstellungen",
        exakt: &[
            "kscreenlocker_greet",
            "org.kde.systemsettings",
            "systemsettings",
        ],
        praefix: &[],
    },
    Gruppe {
        name: "shell",
        titel: "Desktop-Shell, Launcher, Portale, Abmeldedialoge",
        exakt: &[
            "plasmashell",
            "org.kde.plasmashell",
            "krunner",
            "org.kde.krunner",
            "kwin",
            "kwin_wayland",
            "kwin_x11",
            "ksmserver-logout-greeter",
            "ksmserver",
        ],
        praefix: &[
            "org.kde.krunner",
            "kwin_",
            "org.kde.kwin",
            "xdg-desktop-portal",
            "org.freedesktop.impl.portal",
            "org.kde.kded",
            "org.kde.ksmserver",
            "ksmserver-",
        ],
    },
    Gruppe {
        name: "terminal",
        titel: "Terminals",
        exakt: &[
            "org.kde.konsole",
            "konsole",
            "yakuake",
            "org.kde.yakuake",
            "kitty",
            "alacritty",
            "foot",
            "footclient",
            "wezterm",
            "org.wezfurlong.wezterm",
            "xterm",
            "gnome-terminal-server",
            "org.gnome.terminal",
            "org.gnome.ptyxis",
            "tilix",
            "terminator",
            "ghostty",
            "com.mitchellh.ghostty",
        ],
        praefix: &[],
    },
];

/// Vorgabe (Linux): je Eintrag ueber die App-Tabelle freigebbar (`erlaubt` mit exakter App-ID oder dem
/// Schluessel des Eintrags, bei Praefixen der Praefix selbst).
pub const VORGABE_LINUX: &[Gruppe] = &[
    Gruppe {
        name: "browser",
        titel: "Browser",
        exakt: &[
            "org.mozilla.firefox",
            "firefox",
            "librewolf",
            "org.kde.falkon",
            "falkon",
            "vivaldi-stable",
            "brave-browser",
            "org.gnome.epiphany",
            "zen",
            "zen-browser",
            "tor browser",
            "chrome",
            "msedge",
            "brave",
        ],
        praefix: &[
            "chromium",
            "google-chrome",
            "microsoft-edge",
            "opera",
            "org.chromium",
            "com.google.chrome",
            "io.github.ungoogled_software",
            // Chrome-/Edge-/Brave-App-Fenster heissen z. B. "chrome-<id>-default"
            "chrome-",
            "chromium-",
            "msedge-",
            "brave-",
        ],
    },
    Gruppe {
        name: "mail",
        titel: "Mail",
        exakt: &[
            "org.mozilla.thunderbird",
            "thunderbird",
            "betterbird",
            "org.kde.kmail2",
            "kmail",
            "kmail2",
            "org.gnome.evolution",
            "evolution",
            "org.gnome.geary",
            "geary",
            "mailspring",
            "claws-mail",
        ],
        praefix: &[],
    },
    Gruppe {
        name: "messenger",
        titel: "Messenger",
        exakt: &[
            "signal",
            "signal-desktop",
            "org.signal.signal",
            "org.telegram.desktop",
            "telegramdesktop",
            "telegram-desktop",
            "discord",
            "com.discordapp.discord",
            "vesktop",
            "dev.vencord.vesktop",
            "element",
            "element-desktop",
            "im.riot.riot",
            "io.element.element",
            "slack",
            "com.slack.slack",
            "teams-for-linux",
            "skype",
            "zoom",
            "pidgin",
            "im.nheko.nheko",
            "org.gnome.fractal",
            "org.kde.neochat",
            "org.kde.kaidan",
        ],
        praefix: &["whatsapp", "zapzap", "com.rtosta.zapzap", "org.telegram"],
    },
    Gruppe {
        name: "finanz",
        titel: "Banking und Finanz",
        exakt: &[
            "org.kde.kmymoney",
            "kmymoney",
            "org.gnucash.gnucash",
            "org.gnome.gnucash",
            "gnucash",
            "org.kde.skrooge",
            "skrooge",
            "hibiscus",
            "jameica",
            "electrum",
            "sparrow",
            "bisq",
            "exodus",
            "monero-wallet-gui",
        ],
        praefix: &[
            "homebank",
            "aqbanking",
            "ledger-live",
            "org.electrum",
            "trezor-suite",
        ],
    },
    Gruppe {
        name: "ki",
        titel: "KI-Apps",
        exakt: &[
            "chatgpt",
            "com.openai.chatgpt",
            "com.anthropic.claude",
            "claude",
            "claude-desktop",
            "cursor",
            "code",
            "code-oss",
            "codium",
            "vscodium",
            "windsurf",
            "zed",
            "zeditor",
            "dev.zed.zed",
        ],
        praefix: &[
            "com.openai.",
            "com.anthropic.",
            "com.visualstudio.code",
            "com.vscodium.",
            "com.exafunction.windsurf",
        ],
    },
    Gruppe {
        name: "ide",
        titel: "IDEs mit Terminal",
        exakt: &[
            "idea",
            "pycharm",
            "clion",
            "rustrover",
            "webstorm",
            "goland",
            "rider",
            "phpstorm",
            "rubymine",
            "datagrip",
        ],
        praefix: &["jetbrains-", "com.jetbrains."],
    },
];

/// Feste Sperre des Systems.
#[must_use]
pub const fn fest_liste(system: System) -> &'static [Gruppe] {
    match system {
        System::Linux => FEST_LINUX,
        System::Windows => FEST_WINDOWS,
        System::MacOs => FEST_MACOS,
    }
}

/// Vorgabe-Sperre des Systems.
#[must_use]
pub const fn vorgabe_liste(system: System) -> &'static [Gruppe] {
    match system {
        System::Linux => VORGABE_LINUX,
        System::Windows => VORGABE_WINDOWS,
        System::MacOs => VORGABE_MACOS,
    }
}

/// Feste Sperre des laufenden Systems (Anzeige).
pub const FEST: &[Gruppe] = fest_liste(System::AKTUELL);
/// Vorgabe-Sperre des laufenden Systems (Anzeige).
pub const VORGABE: &[Gruppe] = vorgabe_liste(System::AKTUELL);

const ALLE_SYSTEME: [System; 3] = [System::Linux, System::Windows, System::MacOs];

/// Welche Stufe gesperrt hat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stufe {
    /// Im Code fest hinterlegte, nicht aufhebbare Sperre.
    Fest,
    /// Standardmaessig gesperrte Gruppe (per App-Tabelle freigebbar).
    Vorgabe,
    /// Ausdruecklich `gesperrt` in der App-Tabelle.
    Eigene,
    /// Modus `allowlist`: App ist nicht als `erlaubt` gelistet.
    Allowlist,
}

impl Stufe {
    /// Liefert den stabilen Namen der Sperrstufe.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Fest => "fest",
            Self::Vorgabe => "vorgabe",
            Self::Eigene => "eigene",
            Self::Allowlist => "allowlist",
        }
    }
}

/// Eine Sperre mit lesbarem Grund.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sperre {
    /// Stufe, die die Sperre ausgeloest hat.
    pub stufe: Stufe,
    /// Menschenlesbare Begruendung.
    pub grund: String,
}

impl fmt::Display for Sperre {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.grund)
    }
}

fn sperre(stufe: Stufe, grund: impl Into<String>) -> Sperre {
    Sperre {
        stufe,
        grund: grund.into(),
    }
}

/// Feste Sperre fuer eine App-ID (unabhaengig von der Konfiguration).
#[must_use]
pub fn fest_gesperrt(id: &str) -> Option<Sperre> {
    let id = id.trim().to_lowercase();
    if id.is_empty() {
        return Some(sperre(Stufe::Fest, "leere App-ID"));
    }
    if id.contains("kalnor") {
        return Some(sperre(Stufe::Fest, "Kalnor-Fenster"));
    }
    ALLE_SYSTEME
        .iter()
        .flat_map(|s| fest_liste(*s))
        .find(|g| g.treffer(&id).is_some())
        .map(|g| sperre(Stufe::Fest, format!("fest gesperrt: {}", g.titel)))
}

/// Vorgabe-Sperre: Gruppe und Schluessel des Treffers, unabhaengig von der Freigabe.
#[must_use]
pub fn vorgabe_treffer(id: &str) -> Option<(&'static Gruppe, &'static str)> {
    let id = id.trim().to_lowercase();
    ALLE_SYSTEME
        .iter()
        .flat_map(|s| vorgabe_liste(*s))
        .find_map(|g| g.treffer(&id).map(|schluessel| (g, schluessel)))
}

/// Ergebnis der Einzelpruefung einer App-ID ohne Modus.
enum Entscheid {
    /// Ausdruecklich erlaubt (App-Tabelle).
    Erlaubt,
    Gesperrt(Sperre),
    /// Weder fest noch gelistet noch Vorgabe: der Modus entscheidet.
    Offen,
}

fn entscheiden(k: &Konfig, id: &str) -> Entscheid {
    if let Some(s) = fest_gesperrt(id) {
        return Entscheid::Gesperrt(s);
    }
    let id = id.trim().to_lowercase();
    let treffer = vorgabe_treffer(&id);
    let eintrag = k
        .apps
        .get(&id)
        .or_else(|| treffer.and_then(|(_, schluessel)| k.apps.get(schluessel)));
    match eintrag {
        Some(AppZustand::Erlaubt) => Entscheid::Erlaubt,
        Some(AppZustand::Gesperrt) => {
            Entscheid::Gesperrt(sperre(Stufe::Eigene, "von dir gesperrt"))
        }
        None => match treffer {
            Some((g, _)) => Entscheid::Gesperrt(sperre(
                Stufe::Vorgabe,
                format!("Vorgabe-Sperre: {} (freigebbar)", g.titel),
            )),
            None => Entscheid::Offen,
        },
    }
}

/// Sperre ohne Modus: fest, ausdruecklich gesperrt, Vorgabe (soweit nicht erlaubt).
/// Gilt in beiden Modi und auch fuer jedes einzelne Fenster.
#[must_use]
pub fn app_blockiert(k: &Konfig, id: &str) -> Option<Sperre> {
    match entscheiden(k, id) {
        Entscheid::Gesperrt(s) => Some(s),
        _ => None,
    }
}

/// Ist die App ausdruecklich erlaubt (App-Tabelle, nicht fest gesperrt)?
#[must_use]
pub fn ausdruecklich_erlaubt(k: &Konfig, id: &str) -> bool {
    matches!(entscheiden(k, id), Entscheid::Erlaubt)
}

/// Zentrale Pruefung fuer den Start einer Sitzung, die Auftragsfreigabe, die Einstellungen und den
/// Chip: Sperre und, bei nicht gelisteten Apps, der Modus.
///
/// # Errors
///
/// Liefert `Err(Sperre)`, wenn die App fest, per Vorgabe, per eigener Regel
/// oder im Allowlist-Modus gesperrt ist.
pub fn app_pruefen(k: &Konfig, id: &str) -> Result<(), Sperre> {
    match entscheiden(k, id) {
        Entscheid::Gesperrt(s) => Err(s),
        Entscheid::Erlaubt => Ok(()),
        Entscheid::Offen => match k.modus {
            SperrModus::Sperrliste => Ok(()),
            SperrModus::Allowlist => Err(sperre(Stufe::Allowlist, "nicht als erlaubt eingetragen")),
        },
    }
}

/// Sperre fuer ein Fenster (alle App-Kennungen und Titel). Der Modus gilt nur
/// beim Start fuer die angeforderte App, nicht fuer jedes Fenster.
#[must_use]
pub fn fenster_blockiert(k: &Konfig, f: &Fenster) -> Option<Sperre> {
    let ids = f.app_ids();
    if ids.is_empty() {
        return Some(sperre(Stufe::Fest, "Fenster ohne App-ID"));
    }
    if let Some(s) = ids.iter().find_map(|i| app_blockiert(k, i)) {
        return Some(s);
    }
    if f.titel.to_lowercase().contains("kalnor") {
        return Some(sperre(Stufe::Fest, "Titel enthaelt Kalnor"));
    }
    None
}

/// Einstufung eines Fensters fuer die Anzeige der laufenden Apps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Einstufung {
    /// App-ID, mit der `desktop_start` gerufen wird (leer bei Fenstern ohne Kennung).
    pub app_id: String,
    /// Aktive Sperre dieses Fensters, oder `None`, wenn bedienbar.
    pub sperre: Option<Sperre>,
}

/// Wie `app_pruefen` fuer ein Fenster: im Modus `allowlist` ist die App-ID die
/// Kennung des Fensters, die ausdruecklich erlaubt ist.
#[must_use]
pub fn fenster_einstufen(k: &Konfig, f: &Fenster) -> Einstufung {
    let ids = f.app_ids();
    let erste = ids.first().cloned().unwrap_or_default();
    if let Some(s) = fenster_blockiert(k, f) {
        return Einstufung {
            app_id: erste,
            sperre: Some(s),
        };
    }
    if k.modus == SperrModus::Allowlist {
        return match ids.iter().find(|i| ausdruecklich_erlaubt(k, i)) {
            Some(i) => Einstufung {
                app_id: i.clone(),
                sperre: None,
            },
            None => Einstufung {
                app_id: erste,
                sperre: Some(sperre(Stufe::Allowlist, "nicht als erlaubt eingetragen")),
            },
        };
    }
    Einstufung {
        app_id: erste,
        sperre: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn f(klasse: &str, titel: &str) -> Fenster {
        Fenster {
            uuid: "u".into(),
            klasse: klasse.into(),
            desktop: String::new(),
            titel: titel.into(),
            x: 0.0,
            y: 0.0,
            b: 10.0,
            h: 10.0,
            aktiv: true,
            minimiert: false,
            pid: 0,
        }
    }

    fn k() -> Konfig {
        let mut k = Konfig::standard(PathBuf::from("/x/n"));
        k.desktop_bedienen = true;
        k
    }

    const FEST_IDS: [&str; 20] = [
        "kalnor",
        "Kalnor",
        "kwalletd6",
        "polkit-kde-authentication-agent-1",
        "org.kde.ksecretd",
        "pinentry-qt",
        "org.keepassxc.keepassxc",
        "org.kde.systemsettings",
        "org.kde.konsole",
        "kscreenlocker_greet",
        "plasmashell",
        "krunner",
        "org.kde.krunner",
        "kwin_wayland",
        "kwin",
        "xdg-desktop-portal-kde",
        "org.kde.kded6",
        "ksmserver-logout-greeter",
        "org.kde.ksmserver-logout-greeter",
        "org.freedesktop.impl.portal.desktop.kde",
    ];
    const VORGABE_IDS: [&str; 14] = [
        "firefox",
        "chromium-browser",
        "org.mozilla.Thunderbird",
        "org.kde.kmail2",
        "signal-desktop",
        "org.telegram.desktop",
        "discord",
        "org.kde.kmymoney",
        "chrome-abcdefghijklmnop-default",
        "msedge-xyz-default",
        "brave-abc-default",
        "chatgpt",
        "com.anthropic.claude",
        "code",
    ];

    #[test]
    fn feste_sperre_ist_nicht_aenderbar() {
        let mut cfg = k();
        for id in FEST_IDS {
            // weder Tabelle noch Modus heben sie auf
            cfg.setze(id, AppZustand::Erlaubt);
            cfg.setze("konsole", AppZustand::Erlaubt);
            cfg.setze("kalnor", AppZustand::Erlaubt);
            for modus in [SperrModus::Sperrliste, SperrModus::Allowlist] {
                cfg.modus = modus;
                let e = app_pruefen(&cfg, id).unwrap_err();
                assert_eq!(e.stufe, Stufe::Fest, "{id}");
            }
        }
    }

    #[test]
    fn feste_sperre_trifft_nicht_zu_viel() {
        let cfg = k();
        for id in [
            "org.kde.kate",
            "org.kde.kcalc",
            "org.kde.dolphin",
            "kwrite",
            "codeblocks",
        ] {
            assert!(app_pruefen(&cfg, id).is_ok(), "{id}");
        }
    }

    #[test]
    fn vorgabe_sperrt_und_ist_per_tabelle_freigebbar() {
        let mut cfg = k();
        for id in VORGABE_IDS {
            assert_eq!(
                app_pruefen(&cfg, id).unwrap_err().stufe,
                Stufe::Vorgabe,
                "{id}"
            );
        }
        assert!(
            app_pruefen(&cfg, "codeblocks").is_ok(),
            "code ist exakt, kein Praefix"
        );
        cfg.setze("firefox", AppZustand::Erlaubt);
        assert!(app_pruefen(&cfg, "firefox").is_ok());
        assert!(app_pruefen(&cfg, "librewolf").is_err(), "nur diese App");
        // Freigabe per Praefix-Schluessel; ein ausdruecklich gesperrter Treffer gewinnt
        cfg.setze("chromium", AppZustand::Erlaubt);
        assert!(app_pruefen(&cfg, "chromium-browser").is_ok());
        cfg.setze("chromium-browser", AppZustand::Gesperrt);
        assert_eq!(
            app_pruefen(&cfg, "chromium-browser").unwrap_err().stufe,
            Stufe::Eigene
        );
        // Chrome-App-Fenster: Praefix-Schluessel "chrome-"
        cfg.setze("chrome-", AppZustand::Erlaubt);
        assert!(app_pruefen(&cfg, "chrome-abc-default").is_ok());
        // Alle Vorgaben freigegeben
        for g in VORGABE_LINUX {
            for key in g.exakt.iter().chain(g.praefix.iter()) {
                cfg.setze(key, AppZustand::Erlaubt);
            }
        }
        for id in VORGABE_IDS {
            let sp = app_pruefen(&cfg, id);
            assert!(sp.is_ok() || id == "chromium-browser", "{id}");
        }
        // Die feste Sperre bleibt trotzdem
        assert!(app_pruefen(&cfg, "org.kde.konsole").is_err());
    }

    #[test]
    fn ki_gruppe_und_chrome_praefix_sind_vorgabe() {
        let g = VORGABE_LINUX.iter().find(|g| g.name == "ki").unwrap();
        for id in [
            "chatgpt",
            "com.openai.chatgpt",
            "com.anthropic.claude",
            "claude",
            "cursor",
            "code",
            "codium",
            "windsurf",
            "zed",
        ] {
            assert!(g.treffer(id).is_some(), "{id}");
        }
        let b = VORGABE_LINUX.iter().find(|g| g.name == "browser").unwrap();
        for id in ["chrome-x-default", "chromium-x", "msedge-x", "brave-x"] {
            assert!(b.treffer(id).is_some(), "{id}");
        }
    }

    #[test]
    fn ide_gruppe_ist_auf_allen_systemen_vorgabe() {
        let mut cfg = k();
        for id in [
            "jetbrains-rustrover",
            "idea",
            "devenv.exe",
            "rustrover64.exe",
            "com.jetbrains.rustrover",
            "com.apple.dt.xcode",
        ] {
            assert_eq!(
                app_pruefen(&cfg, id).unwrap_err().stufe,
                Stufe::Vorgabe,
                "{id}"
            );
        }
        cfg.setze("jetbrains-", AppZustand::Erlaubt);
        cfg.setze("idea", AppZustand::Erlaubt);
        cfg.setze("devenv.exe", AppZustand::Erlaubt);
        cfg.setze("rustrover64.exe", AppZustand::Erlaubt);
        cfg.setze("com.jetbrains.", AppZustand::Erlaubt);
        cfg.setze("com.apple.dt.xcode", AppZustand::Erlaubt);
        for id in [
            "jetbrains-rustrover",
            "idea",
            "devenv.exe",
            "rustrover64.exe",
            "com.jetbrains.rustrover",
            "com.apple.dt.xcode",
        ] {
            assert!(app_pruefen(&cfg, id).is_ok(), "{id}");
        }
    }

    #[test]
    fn eigene_sperre_gilt_in_beiden_modi() {
        let mut cfg = k();
        cfg.setze("org.kde.kate", AppZustand::Gesperrt);
        assert_eq!(
            app_pruefen(&cfg, "org.kde.kate").unwrap_err().stufe,
            Stufe::Eigene
        );
        assert!(app_pruefen(&cfg, "org.kde.kcalc").is_ok());
        cfg.modus = SperrModus::Allowlist;
        cfg.setze("org.kde.kcalc", AppZustand::Erlaubt);
        assert_eq!(
            app_pruefen(&cfg, "org.kde.kate").unwrap_err().stufe,
            Stufe::Eigene
        );
        assert!(app_pruefen(&cfg, "org.kde.kcalc").is_ok());
    }

    #[test]
    fn modi_sperrliste_und_allowlist() {
        let mut cfg = k();
        // Sperrliste: jede harmlose App, auch ohne Eintrag
        for id in [
            "org.kde.kcalc",
            "org.kde.kate",
            "org.kde.dolphin",
            "irgendwas",
        ] {
            assert!(app_pruefen(&cfg, id).is_ok(), "{id}");
        }
        // Allowlist: nicht gelistet = gesperrt
        cfg.modus = SperrModus::Allowlist;
        cfg.setze("org.kde.kcalc", AppZustand::Erlaubt);
        assert!(app_pruefen(&cfg, "ORG.kde.kcalc").is_ok());
        assert_eq!(
            app_pruefen(&cfg, "org.kde.kate").unwrap_err().stufe,
            Stufe::Allowlist
        );
        cfg.apps.clear();
        assert!(
            app_pruefen(&cfg, "org.kde.kcalc").is_err(),
            "leer = alles gesperrt"
        );
    }

    const FEST_IDS_WINDOWS: [&str; 24] = [
        "kalnor.exe",
        "cmd.exe",
        "CMD.EXE",
        "powershell.exe",
        "pwsh.exe",
        "WindowsTerminal.exe",
        "consent.exe",
        "CredentialUIBroker.exe",
        "LogonUI.exe",
        "regedit.exe",
        "mmc.exe",
        "SystemSettings.exe",
        "Taskmgr.exe",
        "explorer.exe",
        "StartMenuExperienceHost.exe",
        "SearchHost.exe",
        "ApplicationFrameHost.exe",
        "conhost.exe",
        "wsl.exe",
        "KeePassXC.exe",
        "1Password.exe",
        "conemu64.exe",
        "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
        "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App",
    ];
    const VORGABE_IDS_WINDOWS: [&str; 16] = [
        "chrome.exe",
        "msedge.exe",
        "firefox.exe",
        "brave.exe",
        "outlook.exe",
        "olk.exe",
        "thunderbird.exe",
        "discord.exe",
        "slack.exe",
        "ms-teams.exe",
        "whatsapp.exe",
        "signal.exe",
        "chatgpt.exe",
        "claude.exe",
        "code.exe",
        "microsoft.windowscommunicationsapps_8wekyb3d8bbwe!microsoft.windowslive.mail",
    ];
    const FEST_IDS_MACOS: [&str; 17] = [
        "com.apple.Terminal",
        "com.googlecode.iterm2",
        "com.apple.keychainaccess",
        "com.apple.systempreferences",
        "com.apple.Settings",
        "com.apple.SecurityAgent",
        "com.apple.loginwindow",
        "com.apple.dock",
        "com.apple.systemuiserver",
        "com.apple.controlcenter",
        "com.apple.Passwords",
        "com.apple.ScriptEditor2",
        "com.apple.ActivityMonitor",
        "com.1password.1password",
        "com.kalnor.app",
        "com.apple.coreservices.uiagent",
        "com.apple.notificationcenterui",
    ];
    const VORGABE_IDS_MACOS: [&str; 13] = [
        "com.apple.Safari",
        "com.apple.mail",
        "com.apple.MobileSMS",
        "com.google.Chrome",
        "com.google.Chrome.canary",
        "com.microsoft.edgemac",
        "org.mozilla.firefox",
        "net.whatsapp.WhatsApp",
        "com.tinyspeck.slackmacgap",
        "com.microsoft.VSCode",
        "com.openai.chat",
        "com.anthropic.claudefordesktop",
        "com.apple.finder",
    ];

    #[test]
    fn feste_sperre_je_system() {
        let mut cfg = k();
        for id in FEST_IDS_WINDOWS.iter().chain(&FEST_IDS_MACOS) {
            cfg.setze(id, AppZustand::Erlaubt);
            for modus in [SperrModus::Sperrliste, SperrModus::Allowlist] {
                cfg.modus = modus;
                let e = app_pruefen(&cfg, id).unwrap_err();
                assert_eq!(e.stufe, Stufe::Fest, "{id}");
            }
        }
        // je Liste des eigenen Systems (nicht nur ueber die Vereinigung)
        for id in FEST_IDS_WINDOWS.iter().take(8) {
            let id = id.to_lowercase();
            assert!(
                fest_liste(System::Windows)
                    .iter()
                    .any(|g| g.treffer(&id).is_some()),
                "{id}"
            );
        }
        for id in [
            "com.apple.terminal",
            "com.apple.dock",
            "com.apple.loginwindow",
        ] {
            assert!(
                fest_liste(System::MacOs)
                    .iter()
                    .any(|g| g.treffer(id).is_some()),
                "{id}"
            );
        }
    }

    #[test]
    fn feste_sperre_je_system_trifft_nicht_zu_viel() {
        let cfg = k();
        for id in [
            "notepad.exe",
            "calc.exe",
            "calculatorapp.exe",
            "mspaint.exe",
            "winword.exe",
            "excel.exe",
            "codeblocks.exe",
            "com.apple.calculator",
            "com.apple.textedit",
            "com.apple.preview",
            "com.apple.notes",
            "com.apple.dockutil.x",
        ] {
            assert!(app_pruefen(&cfg, id).is_ok(), "{id}");
        }
    }

    #[test]
    fn vorgabe_je_system_sperrt_und_ist_freigebbar() {
        let mut cfg = k();
        for id in VORGABE_IDS_WINDOWS.iter().chain(&VORGABE_IDS_MACOS) {
            assert_eq!(
                app_pruefen(&cfg, id).unwrap_err().stufe,
                Stufe::Vorgabe,
                "{id}"
            );
        }
        cfg.setze("chrome.exe", AppZustand::Erlaubt);
        assert!(app_pruefen(&cfg, "chrome.exe").is_ok());
        assert!(app_pruefen(&cfg, "msedge.exe").is_err(), "nur diese App");
        cfg.setze("com.apple.safari", AppZustand::Erlaubt);
        assert!(app_pruefen(&cfg, "com.apple.Safari").is_ok());
        cfg.setze("com.google.chrome", AppZustand::Erlaubt);
        assert!(app_pruefen(&cfg, "com.google.Chrome.canary").is_ok());
        cfg.setze("com.apple.finder", AppZustand::Erlaubt);
        assert!(app_pruefen(&cfg, "com.apple.finder").is_ok());
        // Alle Vorgaben freigegeben: nur die feste Sperre bleibt
        for sys in ALLE_SYSTEME {
            for g in vorgabe_liste(sys) {
                for key in g.exakt.iter().chain(g.praefix.iter()) {
                    cfg.setze(key, AppZustand::Erlaubt);
                }
            }
        }
        for id in VORGABE_IDS_WINDOWS.iter().chain(&VORGABE_IDS_MACOS) {
            assert!(app_pruefen(&cfg, id).is_ok(), "{id}");
        }
        assert!(app_pruefen(&cfg, "cmd.exe").is_err());
        assert!(app_pruefen(&cfg, "com.apple.Terminal").is_err());
    }

    #[test]
    fn listen_sind_klein_geschrieben_und_ohne_ueberschneidung() {
        for sys in ALLE_SYSTEME {
            for g in fest_liste(sys).iter().chain(vorgabe_liste(sys)) {
                for e in g.exakt.iter().chain(g.praefix.iter()) {
                    assert_eq!(*e, e.to_lowercase(), "{} ({})", e, sys.name());
                    assert!(!e.trim().is_empty() && e.trim() == *e, "{e:?}");
                }
            }
            // Eine feste Sperre steht nie zugleich in der Vorgabe (die Vorgabe waere sinnlos).
            for g in vorgabe_liste(sys) {
                for e in g.exakt {
                    assert!(
                        fest_gesperrt(e).is_none(),
                        "{e} ist Vorgabe und fest ({})",
                        sys.name()
                    );
                }
            }
        }
        assert_eq!(FEST.len(), fest_liste(System::AKTUELL).len());
        for sys in ALLE_SYSTEME {
            assert!(
                fest_liste(sys).iter().any(|g| g.name == "terminal"),
                "{}",
                sys.name()
            );
            assert!(fest_liste(sys).iter().any(|g| g.name == "kalnor"));
        }
    }

    #[test]
    fn titel_kalnor_sperrt_jedes_fenster() {
        let cfg = k();
        assert!(fenster_blockiert(&cfg, &f("org.kde.kate", "Kalnor")).is_some());
        assert!(fenster_blockiert(&cfg, &f("org.kde.kate", "Notizen - Kate")).is_none());
    }

    #[test]
    fn zweite_kennung_zaehlt_mit() {
        let mut w = f("harmlos", "x");
        w.desktop = "org.mozilla.firefox".into();
        assert!(fenster_blockiert(&k(), &w).is_some());
    }

    #[test]
    fn leere_klasse_ist_gesperrt() {
        assert!(fenster_blockiert(&k(), &f("", "x")).is_some());
    }

    #[test]
    fn einstufung_nennt_app_und_grund() {
        let mut cfg = k();
        let e = fenster_einstufen(&cfg, &f("org.kde.kate", "x"));
        assert_eq!((e.app_id.as_str(), e.sperre), ("org.kde.kate", None));
        let e = fenster_einstufen(&cfg, &f("firefox", "x"));
        assert_eq!(e.sperre.unwrap().stufe, Stufe::Vorgabe);
        cfg.modus = SperrModus::Allowlist;
        cfg.setze("org.kde.kcalc", AppZustand::Erlaubt);
        let mut w = f("kcalc", "x");
        w.desktop = "org.kde.kcalc".into();
        let e = fenster_einstufen(&cfg, &w);
        assert_eq!((e.app_id.as_str(), e.sperre), ("org.kde.kcalc", None));
        let e = fenster_einstufen(&cfg, &f("org.kde.kate", "x"));
        assert_eq!(e.sperre.unwrap().stufe, Stufe::Allowlist);
    }
}
