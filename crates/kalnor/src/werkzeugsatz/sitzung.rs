//! Ziel- und Desktop-Sitzungsfreigaben fuer zeitlich begrenzte MCP-Nutzung.
//!
//! Beide Sitzungstypen binden eine Freigabe an genau ein Ziel (App-ID oder
//! LAN-/Systemziel), eine Laufzeit und eine Not-Aus-Datei im Lauf-Ordner.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{DESKTOP_SERVER, DESKTOP_STOPP_DATEI, TARGET_STOPP_DATEI};

/// Zielgebundene Sitzungsfreigabe (`--target-session <SERVER:TARGET>`): genau ein MCP-Server,
/// genau ein festes LAN-/Systemziel (Host, IP, Node, VM, Device) bis zum Ende von
/// `--target-minutes`. Andere Ziele oder Werkzeuge ohne Zielargument fallen auf `ASK` zurueck.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZielSitzung {
    /// Name des freigegebenen MCP-Servers.
    pub server: String,
    /// Exaktes freigegebenes Ziel (z. B. Hostname, IP oder ID).
    pub ziel: String,
    /// Gültigkeitsdauer der Freigabe in Minuten.
    pub minuten: u32,
    /// Ablaufzeitpunkt als Sekunden seit Unix-Epoche.
    pub ende_epoch_s: u64,
    /// Pfad zur Not-Aus-Datei des Laufs.
    pub stopp_datei: PathBuf,
}

impl ZielSitzung {
    /// Prueft einen MCP-Servernamen fuer eine zielgebundene Sitzungsfreigabe.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn der Server `desktop` heißt oder ungültige
    /// Zeichen bzw. Länge hat.
    pub fn server_pruefen(server: &str) -> Result<(), String> {
        let sauber = server.trim();
        if sauber.eq_ignore_ascii_case(DESKTOP_SERVER) {
            return Err(
                "run: --target-session: für den Server `desktop` bitte `--desktop-session` nutzen"
                    .to_owned(),
            );
        }
        if sauber.is_empty()
            || sauber.len() > 64
            || sauber.starts_with('-')
            || !sauber
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return Err("run: --target-session: ungültiger Servername".to_owned());
        }
        Ok(())
    }

    /// Prueft ein Ziel-Identifier (Hostname, IP, VMID, Serial) — streng ohne Wildcards/Pfade.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn das Ziel leer, zu lang, mit `-` beginnend
    /// oder außerhalb von `A-Za-z0-9._:-` ist.
    pub fn ziel_pruefen(ziel: &str) -> Result<(), String> {
        let sauber = ziel.trim();
        if sauber.is_empty()
            || sauber.len() > 128
            || sauber.starts_with('-')
            || !sauber
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
        {
            return Err(
                "run: --target-session: ungültiges Ziel (erlaubt: A-Za-z0-9._:-, keine Wildcards/Pfade)"
                    .to_owned(),
            );
        }
        Ok(())
    }

    /// Parst `<SERVER>:<TARGET>` am ersten Doppelpunkt.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn der Doppelpunkt fehlt oder Server bzw. Ziel
    /// ungültig sind.
    pub fn parsen(spec: &str) -> Result<(String, String), String> {
        let Some((srv, ziel)) = spec.split_once(':') else {
            return Err(
                "run: --target-session erwartet <SERVER>:<TARGET> (z. B. `proxmox:pve-node1`)"
                    .to_owned(),
            );
        };
        Self::server_pruefen(srv)?;
        Self::ziel_pruefen(ziel)?;
        Ok((srv.trim().to_owned(), ziel.trim().to_owned()))
    }

    /// Erzeugt die Laufzeit-Sitzung inkl. Stopp-Dateipfad im Lauf-Ordner.
    #[must_use]
    pub fn neu(server: &str, ziel: &str, minuten: u32, lauf_ordner: &Path) -> Self {
        let jetzt = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Self {
            server: server.trim().to_owned(),
            ziel: ziel.trim().to_owned(),
            minuten,
            ende_epoch_s: jetzt + u64::from(minuten) * 60,
            stopp_datei: lauf_ordner.join(TARGET_STOPP_DATEI),
        }
    }
}

/// Vergleicht genau einen skalaren Zielwert ohne URL- oder Fallnormalisierung.
/// Dies ist kein Freigabeentscheid: Der Broker muss den Argumentnamen vorher
/// an den lokalen Vertrag fuer genau diesen Server und dieses Werkzeug binden.
#[must_use]
pub fn ziel_passt(erwartetes_ziel: &str, argumente: &Value) -> bool {
    let Some(obj) = argumente.as_object() else {
        return false;
    };
    if obj.len() != 1 || ZielSitzung::ziel_pruefen(erwartetes_ziel).is_err() {
        return false;
    }
    match obj.values().next() {
        Some(Value::String(s)) => s == erwartetes_ziel,
        Some(Value::Number(n)) => n
            .as_u64()
            .is_some_and(|id| id.to_string() == erwartetes_ziel),
        _ => false,
    }
}

/// Die eine Zustimmung je Auftrag (`--desktop-session`): genau eine App, genau
/// bis zum Ende. Gilt nur fuer den Server `desktop`; der Server bekommt App und Ende
/// von Kalnor, nie vom Modell.
#[derive(Debug, Clone)]
pub struct DesktopSitzung {
    /// Kleingeschriebene App-ID.
    pub app_id: String,
    /// Gültigkeitsdauer der Zustimmung in Minuten.
    pub minuten: u32,
    /// Ende der Zustimmung, Sekunden seit Epoche (Wanduhr).
    pub ende_epoch_s: u64,
    /// Not-Aus-Datei des Laufs (Arbeitsflaeche, Knopf "Stopp").
    pub stopp_datei: PathBuf,
}

impl DesktopSitzung {
    /// Nur Zeichen einer App-ID; kein Muster, kein Pfad.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn die App-ID leer, zu lang oder außerhalb von
    /// `A-Za-z0-9._-` ist.
    pub fn app_pruefen(app: &str) -> Result<(), String> {
        if app.is_empty()
            || app.len() > 128
            || !app
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err("run: --desktop-session: ungültige App-ID".to_owned());
        }
        Ok(())
    }

    /// Zentrale Sperrpruefung der App (`kalnor_desktop::sperre`, beide Modi). Gilt die
    /// Datei `desktop.v1.json` als lesbar und gueltig, zaehlen alle Stufen und der Modus;
    /// sonst nur die feste Sperre (der Server selbst startet dann ohnehin nicht).
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn die App durch die Desktop-Sperrliste blockiert ist.
    pub fn sperre_pruefen(app: &str) -> Result<(), String> {
        use kalnor_desktop::konfig::Konfig;
        let geladen = crate::konfig::konfig_verzeichnis()
            .map(|k| k.join("desktop.v1.json"))
            .and_then(|pfad| Konfig::laden(&pfad, PathBuf::new()).ok());
        let ergebnis = match geladen {
            Some(k) => kalnor_desktop::sperre::app_pruefen(&k, app),
            None => kalnor_desktop::sperre::fest_gesperrt(app).map_or(Ok(()), Err),
        };
        ergebnis.map_err(|s| format!("App '{app}' gesperrt: {s}"))
    }

    /// Beginnt jetzt; die Not-Aus-Datei liegt im Lauf-Ordner.
    #[must_use]
    pub fn neu(app: &str, minuten: u32, lauf_ordner: &Path) -> Self {
        let jetzt = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Self {
            app_id: app.trim().to_lowercase(),
            minuten,
            ende_epoch_s: jetzt + u64::from(minuten) * 60,
            stopp_datei: lauf_ordner.join(DESKTOP_STOPP_DATEI),
        }
    }
}
