//! Konfiguration `desktop.v1.json` (im `KALNOR_CONFIG`-Ordner oder per `--config`).
//!
//! Standard ohne Datei: alles aus (`desktop_bedienen=false`).
//!
//! Eine App-Tabelle `apps` (`{app_id: "erlaubt" | "gesperrt"}`) ersetzt die frueheren getrennten Listen
//! `allowlist`, `sperrliste` und `vorgabe_freigeben`: eine App ist nie zugleich erlaubt und gesperrt.
//! Der `modus` bestimmt nur, was fuer NICHT gelistete Apps gilt: `sperrliste` (Standard) = erlaubt,
//! `allowlist` = gesperrt. Die feste Sperre (siehe `sperre.rs`) ueberschreibt alles.
//!
//! Alte Dateien werden beim Lesen in die Tabelle ueberfuehrt (`allowlist` und `vorgabe_freigeben` werden
//! `erlaubt`, `sperrliste` wird `gesperrt`). Eine App, die alt in beiden Seiten stand, gilt als `gesperrt`
//! (fail-closed) und steht in `widerspruch`. Eine Datei mit `allowlist`, aber ohne `modus`, bleibt im
//! Modus `allowlist`. Geschrieben wird nur noch das neue Format (Server der Einstellungen).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::fehler::{Ergebnis, fehler};
use crate::plattform::System;

/// Standard-Zeitlimit einer Desktop-Sitzung in Sekunden.
pub const ZEITLIMIT_STANDARD_S: u64 = 600;
/// Standard-Leerlauffrist einer Desktop-Sitzung in Sekunden.
pub const LEERLAUF_STANDARD_S: u64 = 60;
const ZEITLIMIT_MAX_S: u64 = 3600;
const LEERLAUF_MAX_S: u64 = 600;

/// Wie die Menge der bedienbaren Apps bestimmt wird.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SperrModus {
    /// Alles ausser der Sperre (fest, Vorgabe, eigene) ist bedienbar. Standard.
    Sperrliste,
    /// Nur die Apps der Allowlist (und nie die der festen Sperre).
    Allowlist,
}

impl SperrModus {
    /// Liefert den kanonischen Konfigurationsnamen (`"sperrliste"` oder `"allowlist"`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Sperrliste => "sperrliste",
            Self::Allowlist => "allowlist",
        }
    }
}

/// Zustand einer gelisteten App.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppZustand {
    /// App darf bedient werden (sofern nicht fest gesperrt).
    Erlaubt,
    /// App ist ausdruecklich gesperrt.
    Gesperrt,
}

impl AppZustand {
    /// Liefert den Konfigurationsnamen (`"erlaubt"` oder `"gesperrt"`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Erlaubt => "erlaubt",
            Self::Gesperrt => "gesperrt",
        }
    }

    /// Parst `"erlaubt"` oder `"gesperrt"`; liefert `None` fuer andere Texte.
    #[must_use]
    pub fn aus_name(name: &str) -> Option<Self> {
        match name {
            "erlaubt" => Some(Self::Erlaubt),
            "gesperrt" => Some(Self::Gesperrt),
            _ => None,
        }
    }
}

/// App-Tabelle samt Befund der Ueberfuehrung alter Felder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppTabelle {
    /// Zuordnung normalisierter App-IDs auf ihren Zustand.
    pub apps: BTreeMap<String, AppZustand>,
    /// IDs, die in der Datei widerspruechlich standen (gelten als `gesperrt`).
    pub widerspruch: Vec<String>,
    /// Alte `allowlist`-Eintraege, die frueher wirkungslos waren (feste Sperre oder nicht freigegebene
    /// Vorgabe) und deshalb nicht uebernommen wurden (kein stilles Erweitern der Rechte).
    pub verworfen: Vec<String>,
    /// Die Datei enthaelt noch alte Felder (`allowlist`, `sperrliste`, `vorgabe_freigeben`).
    pub altformat: bool,
}

/// Normalisiert einen Tabellenschluessel: klein geschrieben, ohne Muster; `None` bei ungueltigem Eintrag.
#[must_use]
pub fn app_schluessel(roh: &str) -> Option<String> {
    let e = roh.trim().to_lowercase();
    (!e.is_empty() && e.len() <= 128 && !e.contains('*')).then_some(e)
}

/// Fuehrt Eintraege zusammen; ein Widerspruch (gleiche ID, beide Zustaende) wird `gesperrt`.
#[must_use]
pub fn tabelle_zusammenfuehren(
    eintraege: impl IntoIterator<Item = (String, AppZustand)>,
) -> AppTabelle {
    let mut t = AppTabelle::default();
    for (id, z) in eintraege {
        match t.apps.get(&id) {
            Some(alt) if *alt != z => {
                t.apps.insert(id.clone(), AppZustand::Gesperrt);
                if !t.widerspruch.contains(&id) {
                    t.widerspruch.push(id);
                }
            }
            _ => {
                t.apps.insert(id, z);
            }
        }
    }
    t
}

/// Liest die Tabelle aus einem JSON-Objekt (neue Tabelle `apps` plus alte Felder). `streng`: ein
/// ungueltiger Eintrag ist ein Fehler (Server); sonst faellt er weg (Anzeige, fail-closed durch Wegfall
/// nur bei Erlaubt-Eintraegen: ein ungueltiger Sperr-Eintrag kann nichts erlauben).
///
/// # Errors
///
/// Liefert `Fehler` im strengen Modus bei ungueltigen Feldtypen, unbekannten
/// Zustaenden oder Mustern in App-IDs.
pub fn tabelle_aus_wert(wert: &serde_json::Value, streng: bool) -> Ergebnis<AppTabelle> {
    use serde_json::Value;
    let mut eintraege: Vec<(String, AppZustand)> = Vec::new();
    let mut alt = false;
    let ungueltig = |name: &str| -> Ergebnis<()> {
        if streng {
            Err(fehler(format!("{name}: exact app IDs only, no wildcards")))
        } else {
            Ok(())
        }
    };
    match wert.get("apps") {
        None | Some(Value::Null) => {}
        Some(Value::Object(m)) => {
            for (k, v) in m {
                let z = v.as_str().and_then(AppZustand::aus_name);
                match (app_schluessel(k), z) {
                    (Some(id), Some(z)) => eintraege.push((id, z)),
                    (_, None) if streng => {
                        return Err(fehler("apps: state must be 'erlaubt' or 'gesperrt'"));
                    }
                    _ => ungueltig("apps")?,
                }
            }
        }
        Some(_) if streng => return Err(fehler("apps: expected object {app_id: state}")),
        Some(_) => {}
    }
    let mut verworfen: Vec<String> = Vec::new();
    // Frueher wirkungslose Allowlist-Eintraege (Vorgabe nicht freigegeben, feste Sperre) bleiben wirkungslos.
    let freigaben: Vec<String> = wert
        .get("vorgabe_freigeben")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_str().and_then(app_schluessel))
        .collect();
    let frueher_wirkungslos = |id: &str| {
        crate::sperre::fest_gesperrt(id).is_some()
            || crate::sperre::vorgabe_treffer(id)
                .is_some_and(|(_, k)| !freigaben.iter().any(|f| f == id || f == k))
    };
    for (feld, z) in [
        ("allowlist", AppZustand::Erlaubt),
        ("vorgabe_freigeben", AppZustand::Erlaubt),
        ("sperrliste", AppZustand::Gesperrt),
    ] {
        let Some(v) = wert.get(feld) else { continue };
        alt = true;
        match v {
            Value::Array(a) => {
                for e in a {
                    match e.as_str().and_then(app_schluessel) {
                        Some(id) if feld == "allowlist" && frueher_wirkungslos(&id) => {
                            if !verworfen.contains(&id) {
                                verworfen.push(id);
                            }
                        }
                        Some(id) => eintraege.push((id, z)),
                        None => ungueltig(feld)?,
                    }
                }
            }
            Value::Null => {}
            _ if streng => return Err(fehler(format!("{feld}: expected array"))),
            _ => {}
        }
    }
    let mut t = tabelle_zusammenfuehren(eintraege);
    t.altformat = alt;
    t.verworfen = verworfen;
    Ok(t)
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Roh {
    #[serde(default)]
    desktop_bedienen: bool,
    modus: Option<String>,
    // `apps` und die alten Listen werden ueber `tabelle_aus_wert` gelesen; hier nur zugelassen.
    #[allow(dead_code)]
    apps: Option<serde_json::Value>,
    allowlist: Option<serde_json::Value>,
    #[allow(dead_code)]
    vorgabe_freigeben: Option<serde_json::Value>,
    #[allow(dead_code)]
    sperrliste: Option<serde_json::Value>,
    zeitlimit_s: Option<u64>,
    leerlauf_s: Option<u64>,
    notaus_datei: Option<PathBuf>,
    audit_datei: Option<PathBuf>,
}

/// Geladene Konfiguration fuer `kalnor-desktop-mcp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Konfig {
    /// Serverseitiger Einschalter; Standard false.
    pub desktop_bedienen: bool,
    /// Grundverhalten fuer nicht gelistete Apps.
    pub modus: SperrModus,
    /// App-Tabelle: exakte App-IDs (klein geschrieben) oder Schluessel der Vorgabeliste. `erlaubt`
    /// hebt auch eine Vorgabe-Sperre auf; die feste Sperre bleibt immer.
    pub apps: BTreeMap<String, AppZustand>,
    /// IDs, die in einer alten Datei widerspruechlich standen (gelten als `gesperrt`).
    pub widerspruch: Vec<String>,
    /// Maximale Gesamtdauer einer Sitzung.
    pub zeitlimit: Duration,
    /// Maximale Inaktivitaetsdauer bis zum automatischen Sitzungsende.
    pub leerlauf: Duration,
    /// Existiert diese Datei, endet die Sitzung sofort und bleibt gesperrt.
    pub notaus_datei: PathBuf,
    /// Optionales Protokoll (JSON-Zeilen, nur Hashes statt Inhalte).
    pub audit_datei: Option<PathBuf>,
}

impl Konfig {
    /// Alles aus; Modus `sperrliste`, App-Tabelle leer.
    #[must_use]
    pub fn standard(notaus_datei: PathBuf) -> Self {
        Self {
            desktop_bedienen: false,
            modus: SperrModus::Sperrliste,
            apps: BTreeMap::new(),
            widerspruch: Vec::new(),
            zeitlimit: Duration::from_secs(ZEITLIMIT_STANDARD_S),
            leerlauf: Duration::from_secs(LEERLAUF_STANDARD_S),
            notaus_datei,
            audit_datei: None,
        }
    }

    /// Setzt den Zustand einer App (ID wird normalisiert); fuer Tests und den Server.
    pub fn setze(&mut self, id: &str, zustand: AppZustand) {
        if let Some(id) = app_schluessel(id) {
            self.apps.insert(id, zustand);
        }
    }

    /// Parst den JSON-Text; `notaus_standard` gilt ohne eigene Angabe.
    ///
    /// # Errors
    ///
    /// Liefert `Fehler` bei ungueltigem JSON, unbekannten Feldern, unzulaessigem
    /// Modus, ungueltigen Zeitlimits oder fehlerhaften App-Tabelleneintraegen.
    pub fn aus_text(text: &str, notaus_standard: PathBuf) -> Ergebnis<Self> {
        let roh: Roh = serde_json::from_str(text)
            .map_err(|e| fehler(format!("Invalid desktop.v1.json: {e}")))?;
        let zeit = |wert: Option<u64>, std: u64, max: u64, name: &str| -> Ergebnis<Duration> {
            let s = wert.unwrap_or(std);
            if s == 0 || s > max {
                return Err(fehler(format!("{name} must be 1..={max}")));
            }
            Ok(Duration::from_secs(s))
        };
        let modus = match (roh.modus.as_deref(), &roh.allowlist) {
            (Some("sperrliste"), _) | (None, None) => SperrModus::Sperrliste,
            (Some("allowlist"), _) | (None, Some(_)) => SperrModus::Allowlist,
            (Some(_), _) => return Err(fehler("modus: must be 'sperrliste' or 'allowlist'")),
        };
        let tabelle = tabelle_aus_wert(
            &serde_json::from_str::<serde_json::Value>(text)
                .map_err(|e| fehler(format!("Invalid desktop.v1.json: {e}")))?,
            true,
        )?;
        Ok(Self {
            desktop_bedienen: roh.desktop_bedienen,
            modus,
            apps: tabelle.apps,
            widerspruch: tabelle.widerspruch,
            zeitlimit: zeit(
                roh.zeitlimit_s,
                ZEITLIMIT_STANDARD_S,
                ZEITLIMIT_MAX_S,
                "zeitlimit_s",
            )?,
            leerlauf: zeit(
                roh.leerlauf_s,
                LEERLAUF_STANDARD_S,
                LEERLAUF_MAX_S,
                "leerlauf_s",
            )?,
            notaus_datei: roh.notaus_datei.unwrap_or(notaus_standard),
            audit_datei: roh.audit_datei,
        })
    }

    /// Laedt die Datei; fehlt sie, gilt der Standard (alles aus).
    ///
    /// # Errors
    ///
    /// Liefert `Fehler`, wenn die Datei nicht lesbar ist (ausser `NotFound`)
    /// oder ihr Inhalt `aus_text` verletzt.
    pub fn laden(pfad: &Path, notaus_standard: PathBuf) -> Ergebnis<Self> {
        match std::fs::read_to_string(pfad) {
            Ok(text) => Self::aus_text(&text, notaus_standard),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(Self::standard(notaus_standard))
            }
            Err(e) => Err(fehler(format!("Cannot read {}: {e}", pfad.display()))),
        }
    }
}

/// Konfigurationspfad: `--config`, sonst `KALNOR_CONFIG`, sonst der Standardordner des Systems:
/// Linux und macOS `~/.config/kalnor`, Windows `%APPDATA%\kalnor`.
#[must_use]
pub fn konfig_pfad(arg: Option<PathBuf>) -> Option<PathBuf> {
    konfig_pfad_aus(arg, |n| std::env::var_os(n), System::AKTUELL)
}

fn konfig_pfad_aus(
    arg: Option<PathBuf>,
    umgebung: impl Fn(&str) -> Option<std::ffi::OsString>,
    system: System,
) -> Option<PathBuf> {
    if let Some(p) = arg {
        return Some(p);
    }
    let nicht_leer = |n: &str| umgebung(n).filter(|s| !s.is_empty());
    let ordner = nicht_leer("KALNOR_CONFIG")
        .map(PathBuf::from)
        .or_else(|| match system {
            System::Windows => nicht_leer("APPDATA").map(|a| PathBuf::from(a).join("kalnor")),
            System::Linux | System::MacOs => {
                umgebung("HOME").map(|h| PathBuf::from(h).join(".config").join("kalnor"))
            }
        })?;
    Some(ordner.join("desktop.v1.json"))
}

/// Standardpfad der Not-Aus-Datei (Verzeichnis nur fuer den Nutzer):
/// Linux `$XDG_RUNTIME_DIR/kalnor/desktop-notaus`, macOS `$TMPDIR/kalnor/desktop-notaus`
/// (je Nutzer, Modus 0700), Windows `%LOCALAPPDATA%\kalnor\desktop-notaus`.
#[must_use]
pub fn notaus_standard() -> Option<PathBuf> {
    notaus_aus(|n| std::env::var_os(n), System::AKTUELL)
}

fn notaus_aus(
    umgebung: impl Fn(&str) -> Option<std::ffi::OsString>,
    system: System,
) -> Option<PathBuf> {
    let wurzel = match system {
        System::Linux => "XDG_RUNTIME_DIR",
        System::MacOs => "TMPDIR",
        System::Windows => "LOCALAPPDATA",
    };
    let rt = umgebung(wurzel).filter(|s| !s.is_empty())?;
    Some(PathBuf::from(rt).join("kalnor").join("desktop-notaus"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n() -> PathBuf {
        PathBuf::from("/x/notaus")
    }

    fn umg(paare: &[(&str, &str)]) -> impl Fn(&str) -> Option<std::ffi::OsString> {
        let m: std::collections::HashMap<String, String> = paare
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |n| m.get(n).map(std::ffi::OsString::from)
    }

    #[test]
    fn pfade_je_system() {
        let datei = "desktop.v1.json";
        // --config gewinnt immer
        let arg = Some(PathBuf::from("/a/b.json"));
        for s in [System::Linux, System::Windows, System::MacOs] {
            assert_eq!(
                konfig_pfad_aus(arg.clone(), umg(&[]), s),
                Some(PathBuf::from("/a/b.json"))
            );
            assert_eq!(
                konfig_pfad_aus(None, umg(&[("KALNOR_CONFIG", "/c")]), s),
                Some(PathBuf::from("/c").join(datei))
            );
        }
        let linux = konfig_pfad_aus(None, umg(&[("HOME", "/home/x")]), System::Linux).unwrap();
        assert_eq!(linux, PathBuf::from("/home/x/.config/kalnor").join(datei));
        let mac = konfig_pfad_aus(None, umg(&[("HOME", "/Users/x")]), System::MacOs).unwrap();
        assert_eq!(mac, PathBuf::from("/Users/x/.config/kalnor").join(datei));
        let win = konfig_pfad_aus(
            None,
            umg(&[("APPDATA", "C:/Users/x/AppData/Roaming"), ("HOME", "/nein")]),
            System::Windows,
        )
        .unwrap();
        assert_eq!(
            win,
            PathBuf::from("C:/Users/x/AppData/Roaming/kalnor").join(datei)
        );
        assert_eq!(konfig_pfad_aus(None, umg(&[]), System::Windows), None);
        assert_eq!(
            konfig_pfad_aus(None, umg(&[("KALNOR_CONFIG", "")]), System::Linux),
            None
        );

        let nu = |s, name, wert| notaus_aus(umg(&[(name, wert)]), s);
        assert_eq!(
            nu(System::Linux, "XDG_RUNTIME_DIR", "/run/user/1000"),
            Some(PathBuf::from("/run/user/1000/kalnor/desktop-notaus"))
        );
        assert_eq!(
            nu(System::MacOs, "TMPDIR", "/var/folders/x/T/"),
            Some(PathBuf::from("/var/folders/x/T/kalnor/desktop-notaus"))
        );
        assert_eq!(
            nu(System::Windows, "LOCALAPPDATA", "C:/L"),
            Some(PathBuf::from("C:/L/kalnor/desktop-notaus"))
        );
        assert_eq!(notaus_aus(umg(&[]), System::Linux), None);
        assert_eq!(nu(System::Linux, "XDG_RUNTIME_DIR", ""), None);
        assert_eq!(nu(System::Windows, "XDG_RUNTIME_DIR", "/x"), None);
    }

    #[test]
    fn standard_ist_aus_und_leer() {
        let k = Konfig::aus_text("{}", n()).unwrap();
        assert!(!k.desktop_bedienen);
        assert_eq!(k.modus, SperrModus::Sperrliste);
        assert!(k.apps.is_empty() && k.widerspruch.is_empty());
        assert_eq!(k.zeitlimit, Duration::from_secs(600));
        assert_eq!(k.leerlauf, Duration::from_secs(60));
    }

    #[test]
    fn fehlende_datei_ist_aus() {
        let d = tempfile::tempdir().unwrap();
        let k = Konfig::laden(&d.path().join("nein.json"), n()).unwrap();
        assert!(!k.desktop_bedienen);
    }

    #[test]
    fn unbekannte_felder_und_muster_scheitern() {
        assert!(Konfig::aus_text(r#"{"desktop_bedienen":true,"x":1}"#, n()).is_err());
        assert!(Konfig::aus_text(r#"{"allowlist":["org.kde.*"]}"#, n()).is_err());
        assert!(Konfig::aus_text(r#"{"apps":{"org.*":"erlaubt"}}"#, n()).is_err());
        assert!(Konfig::aus_text(r#"{"apps":{"a":"vielleicht"}}"#, n()).is_err());
        assert!(Konfig::aus_text(r#"{"apps":["a"]}"#, n()).is_err());
        assert!(Konfig::aus_text(r#"{"zeitlimit_s":0}"#, n()).is_err());
        assert!(Konfig::aus_text(r#"{"leerlauf_s":99999}"#, n()).is_err());
    }

    #[test]
    fn neue_tabelle_wird_normalisiert() {
        let k = Konfig::aus_text(
            r#"{"apps":{" Org.KDE.kcalc ":"erlaubt","org.kde.kate":"gesperrt"}}"#,
            n(),
        )
        .unwrap();
        assert_eq!(k.apps["org.kde.kcalc"], AppZustand::Erlaubt);
        assert_eq!(k.apps["org.kde.kate"], AppZustand::Gesperrt);
        // Gleiche ID nach Normalisierung mit zwei Zustaenden: Widerspruch, gesperrt.
        let w = Konfig::aus_text(r#"{"apps":{"A":"erlaubt","a":"gesperrt"}}"#, n()).unwrap();
        assert_eq!(w.apps["a"], AppZustand::Gesperrt);
        assert_eq!(w.widerspruch, vec!["a"]);
    }

    #[test]
    fn alte_felder_werden_in_die_tabelle_ueberfuehrt() {
        let k = Konfig::aus_text(
            r#"{"allowlist":[" Org.KDE.kcalc "],"sperrliste":["Org.Kde.Kate"],"vorgabe_freigeben":["Firefox","firefox"]}"#,
            n(),
        )
        .unwrap();
        assert_eq!(k.apps["org.kde.kcalc"], AppZustand::Erlaubt);
        assert_eq!(k.apps["org.kde.kate"], AppZustand::Gesperrt);
        assert_eq!(k.apps["firefox"], AppZustand::Erlaubt);
        assert!(k.widerspruch.is_empty());
        assert_eq!(
            k.modus,
            SperrModus::Allowlist,
            "allowlist ohne modus bleibt"
        );
        let t = tabelle_aus_wert(&serde_json::json!({"sperrliste":["a"]}), true).unwrap();
        assert!(t.altformat);
        assert!(
            !tabelle_aus_wert(&serde_json::json!({"apps":{}}), true)
                .unwrap()
                .altformat
        );
    }

    #[test]
    fn frueher_wirkungslose_allowlist_eintraege_erweitern_keine_rechte() {
        let t = tabelle_aus_wert(
            &serde_json::json!({"allowlist":["firefox","signal-desktop","org.kde.konsole","org.kde.kcalc"],
                "vorgabe_freigeben":["signal-desktop"]}),
            true,
        )
        .unwrap();
        // firefox (Vorgabe nicht freigegeben) und konsole (fest) fallen weg; signal-desktop war freigegeben.
        assert_eq!(t.verworfen, vec!["firefox", "org.kde.konsole"]);
        assert!(!t.apps.contains_key("firefox") && !t.apps.contains_key("org.kde.konsole"));
        assert_eq!(t.apps["signal-desktop"], AppZustand::Erlaubt);
        assert_eq!(t.apps["org.kde.kcalc"], AppZustand::Erlaubt);
    }

    #[test]
    fn widerspruch_alter_dateien_ist_fail_closed() {
        let k = Konfig::aus_text(
            r#"{"allowlist":["org.kde.kate","org.kde.kcalc"],"sperrliste":["Org.Kde.Kate"],"apps":{"org.kde.kcalc":"erlaubt"}}"#,
            n(),
        )
        .unwrap();
        assert_eq!(k.apps["org.kde.kate"], AppZustand::Gesperrt);
        assert_eq!(k.apps["org.kde.kcalc"], AppZustand::Erlaubt);
        assert_eq!(k.widerspruch, vec!["org.kde.kate"]);
        // Auch zwischen neuer Tabelle und alter Liste.
        let k = Konfig::aus_text(r#"{"apps":{"x":"erlaubt"},"sperrliste":["x"]}"#, n()).unwrap();
        assert_eq!(k.apps["x"], AppZustand::Gesperrt);
        assert_eq!(k.widerspruch, vec!["x"]);
    }

    #[test]
    fn tolerantes_lesen_ueberspringt_ungueltiges() {
        let t = tabelle_aus_wert(
            &serde_json::json!({"apps":{"a":"erlaubt","b*":"erlaubt","c":"x"},"allowlist":["", 7, "d"]}),
            false,
        )
        .unwrap();
        let ids: Vec<&str> = t.apps.keys().map(String::as_str).collect();
        assert_eq!(ids, vec!["a", "d"]);
    }

    #[test]
    fn modus_ist_abwaertskompatibel() {
        let alt = Konfig::aus_text(
            r#"{"desktop_bedienen":true,"allowlist":["org.kde.kcalc"]}"#,
            n(),
        )
        .unwrap();
        assert_eq!(alt.modus, SperrModus::Allowlist);
        let leer = Konfig::aus_text(r#"{"allowlist":[]}"#, n()).unwrap();
        assert_eq!(leer.modus, SperrModus::Allowlist);
        assert_eq!(
            Konfig::aus_text(r#"{"desktop_bedienen":true}"#, n())
                .unwrap()
                .modus,
            SperrModus::Sperrliste
        );
        let neu = Konfig::aus_text(r#"{"modus":"sperrliste","allowlist":["a"]}"#, n()).unwrap();
        assert_eq!(neu.modus, SperrModus::Sperrliste);
        assert_eq!(neu.apps["a"], AppZustand::Erlaubt);
        let al = Konfig::aus_text(r#"{"modus":"allowlist"}"#, n()).unwrap();
        assert_eq!(al.modus, SperrModus::Allowlist);
        assert!(Konfig::aus_text(r#"{"modus":"alles"}"#, n()).is_err());
        // Neue Datei ohne modus: Standard sperrliste.
        assert_eq!(
            Konfig::aus_text(r#"{"apps":{"a":"erlaubt"}}"#, n())
                .unwrap()
                .modus,
            SperrModus::Sperrliste
        );
    }
}
