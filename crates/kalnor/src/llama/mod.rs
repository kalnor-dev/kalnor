//! Verwaltete llama.cpp-Server (R22L): Konfiguration, Ollama-Aufloesung, Lebenszyklus,
//! Huelle, Messen und Empfehlung. Spezifikation: `docs/lokale-server-spec.md`.

pub mod befehl;
pub mod bindung;
pub mod gguf;
pub mod hardware;
pub mod huelle;
pub mod konfig;
pub mod lauf;
pub mod messen;
pub mod ollama;
pub mod vorschlag;

pub use konfig::Verwaltet;

/// Feste Fehlerkategorie der llama-Verwaltung. Die Web-Schicht liefert nur Name und festen
/// Kurztext aus; der Volltext (mit Pfaden) bleibt in CLI, stderr und Audit-Log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kategorie {
    /// Modell-Datei existiert nicht, ist nicht lesbar oder nicht bindbar.
    ModellNichtLesbar,
    /// Modell-Datei ist keine gepruefte, gueltige GGUF-Datei.
    ModellUngueltig,
    /// Die Klonsperre wird gerade von einem anderen Start gehalten.
    KlonsperreBelegt,
    /// Das Dateisystem unterstuetzt keine Reflinks fuer den benoetigten Klon.
    ReflinkFehlt,
    /// Allgemeiner Dateisystemfehler beim Binden oder Klonen.
    Dateisystem,
    /// Der verwaltete `llama-server` konnte nicht gestartet werden.
    ServerStartfehler,
    /// Eine Frist (Start, Sperre oder Anfrage) ist abgelaufen.
    Frist,
    /// Der Vorgang wurde ausdruecklich abgebrochen.
    Abgebrochen,
    /// Konfiguration oder Eingabeparameter sind ungueltig.
    KonfigUngueltig,
    /// Der genannte Server ist unbekannt oder nicht von Kalnor verwaltet.
    ServerUnbekannt,
    /// Port, GPU oder Auswertungslimit ist bereits belegt.
    Belegt,
    /// Nicht naeher zugeordneter Fehler.
    Unbekannt,
}

impl Kategorie {
    const ALLE: [Self; 12] = [
        Self::ModellNichtLesbar,
        Self::ModellUngueltig,
        Self::KlonsperreBelegt,
        Self::ReflinkFehlt,
        Self::Dateisystem,
        Self::ServerStartfehler,
        Self::Frist,
        Self::Abgebrochen,
        Self::KonfigUngueltig,
        Self::ServerUnbekannt,
        Self::Belegt,
        Self::Unbekannt,
    ];

    /// Kategorie zu einem stabilen Namen; unbekannte Namen ergeben `None`.
    #[must_use]
    pub fn aus_name(name: &str) -> Option<Self> {
        Self::ALLE.into_iter().find(|k| k.name() == name)
    }

    /// Stabiler Name fuer die Web-API.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::ModellNichtLesbar => "model_unreadable",
            Self::ModellUngueltig => "model_invalid",
            Self::KlonsperreBelegt => "clone_lock_busy",
            Self::ReflinkFehlt => "reflink_missing",
            Self::Dateisystem => "filesystem",
            Self::ServerStartfehler => "server_start_failed",
            Self::Frist => "timeout",
            Self::Abgebrochen => "aborted",
            Self::KonfigUngueltig => "config_invalid",
            Self::ServerUnbekannt => "server_unknown",
            Self::Belegt => "busy",
            Self::Unbekannt => "unknown",
        }
    }

    /// Fixed English short message without paths or file names.
    #[must_use]
    pub fn meldung(self) -> &'static str {
        match self {
            Self::ModellNichtLesbar => "Model file unreadable or cannot be mounted",
            Self::ModellUngueltig => "Invalid model file (not a verified GGUF file)",
            Self::KlonsperreBelegt => "Model clone is currently managed by another start",
            Self::ReflinkFehlt => "Model resides in a writable directory without reflink support",
            Self::Dateisystem => "Filesystem error during model binding or clone",
            Self::ServerStartfehler => "Server start failed",
            Self::Frist => "Timed out",
            Self::Abgebrochen => "Canceled",
            Self::KonfigUngueltig => "Invalid configuration or input",
            Self::ServerUnbekannt => "Server unknown or not managed",
            Self::Belegt => "Port or GPU is busy",
            Self::Unbekannt => "Action failed",
        }
    }
}

/// Kategorie eines Fehlers; ohne Zuordnung an der Quelle `Unbekannt`.
#[must_use]
pub fn kategorie(fehler: &crate::fehler::Fehler) -> Kategorie {
    match fehler {
        crate::fehler::Fehler::Llama(k, _) => *k,
        _ => Kategorie::Unbekannt,
    }
}

#[cfg(test)]
mod tests {
    use super::Kategorie;

    /// Die Arbeitsflaeche zeigt `llama:<category>` mit dem festen Kurztext; die Tabelle in
    /// `app.js` darf nicht von `Kategorie::meldung` abweichen.
    #[test]
    fn app_js_kennt_jede_kategorie_mit_ihrem_kurztext() {
        let js = include_str!("../web/app.js");
        for k in Kategorie::ALLE {
            let zeile = format!("{}: \"{}\"", k.name(), k.meldung());
            assert!(js.contains(&zeile), "app.js ohne {zeile}");
        }
    }
}
