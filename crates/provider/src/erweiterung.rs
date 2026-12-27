//! Erweiterungspunkt der Werkzeugschleife: zusaetzliche Werkzeuge (MCP,
//! Skills), die nicht im Sandbox-Kind laufen.

use std::fmt::Debug;
use std::path::Path;

use kalnor_runner::Abbruch;
use serde_json::Value;

use crate::fehler::ProviderFehler;
use crate::werkzeug_kind::WerkzeugErgebnis;

/// Zusaetzliche Werkzeuge eines Laufs. Alle Methoden arbeiten mit `&self`;
/// Zustand liegt hinter einem Mutex der Implementierung.
pub trait LaufErweiterung: Send + Sync + Debug {
    /// Startet Dienste beim Laufstart. `cgroup` ist die Lauf-cgroup des
    /// Werkzeug-Kinds, falls vorhanden; Prozesse treten ihr bei.
    ///
    /// # Errors
    ///
    /// Liefert `ProviderFehler`, wenn der Start der Erweiterungsdienste oder
    /// deren cgroup-Beitritt fehlschlaegt.
    fn starten(&self, cgroup: Option<&Path>, abbruch: &Abbruch) -> Result<(), ProviderFehler>;

    /// Werkzeugdefinitionen im Chat-Completions-Format (`type: function`).
    fn definitionen(&self) -> Vec<Value>;

    /// Text, der an den Systemprompt angehaengt wird (leer: nichts).
    fn system_zusatz(&self) -> String;

    /// Ob der Name zu dieser Erweiterung gehoert.
    fn gehoert(&self, name: &str) -> bool;

    /// `Some((server, werkzeug))`, wenn der Aufruf eine Freigabe braucht.
    fn freigabe(&self, name: &str) -> Option<(String, String)>;

    /// Wie [`Self::freigabe`], zusaetzlich mit den Aufruf-Argumenten (z. B. fuer
    /// Meta-Werkzeuge wie `mcp_call {name, arguments}`, damit Schreib- und
    /// Kontext-Freigaben nie umgangen werden).
    fn freigabe_mit_argumenten(&self, name: &str, _argumente: &Value) -> Option<(String, String)> {
        self.freigabe(name)
    }

    /// Fuehrt das Werkzeug aus; Fehler des Werkzeugs sind ein Ergebnis mit
    /// `fehler`, kein `Err`.
    fn ausfuehren(&self, name: &str, argumente: &Value, abbruch: &Abbruch) -> WerkzeugErgebnis;

    /// Beendet alle Dienste samt Nachkommen; idempotent. Ein Fehler (z. B.
    /// `cgroup.kill` fehlgeschlagen, nicht leer) macht den Lauf zu einem Fehler.
    ///
    /// # Errors
    ///
    /// Liefert `ProviderFehler`, wenn gestartete Dienste nicht sauber beendet
    /// werden koennen.
    fn beenden(&self) -> Result<(), ProviderFehler>;
}
