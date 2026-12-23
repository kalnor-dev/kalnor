//! Fehler des Provider-Adapters mit handgeschriebenem `Display`.

use std::fmt;

use kalnor_ledger::{EventStoreFehler, ZustandsFehler};
use kalnor_lifecycle::LebenszyklusFehler;
use kalnor_protocol::FehlerKlasse;

/// Fehler beim Ausfuehren eines Provider-Laufs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderFehler {
    /// Ungueltige Konfiguration oder Argumente.
    Bedienung(String),
    /// Netzwerkfehler; wird wie ein 5xx wiederholt.
    Netzwerk(String),
    /// Endgueltiger HTTP-Fehler nach erschöpfter Wiederholung.
    Http {
        /// HTTP-Statuscode der Antwort.
        status: u16,
        /// Optionaler anbieterspezifischer Fehlercode.
        code: Option<String>,
        /// Redigierter Fehlertext fuer Diagnose und Anzeige.
        detail: String,
        /// Fehlerklasse der Antwort (contract 0.20.0).
        klasse: FehlerKlasse,
        /// `Retry-After` der Antwort in Sekunden.
        retry_after: Option<u64>,
    },
    /// Leeres Guthaben (DeepSeek 402, Kimi 429 `exceeded_current_quota_error`).
    Guthaben,
    /// Der lokale Dienst ist nicht erreichbar (Ollama aus).
    LokalNichtErreichbar,
    /// Das angeforderte Modell fehlt (z. B. Ollama 404).
    ModellFehlt(String),
    /// Die Adresse eines lokalen Servers ist nicht Loopback.
    NichtLoopback(String),
    /// Der Vorstart des lokalen Servers (Autostart) ist gescheitert; der Text ist
    /// fest und ohne Pfade (`llama:<category>`).
    LokalStart(String),
    /// Die Schlussantwort wurde wegen der Ausgabegrenze abgeschnitten
    /// (`finish_reason: length`, Anthropic `max_tokens`); kein erfolgreicher Lauf.
    AusgabeAbgeschnitten,
    /// Die maximale Rundenzahl wurde ueberschritten.
    MaxRunden,
    /// Das Zeitlimit des Laufs wurde ueberschritten.
    Zeitueberschritten,
    /// Das Kosten-Gate eines Kettenschritts hat den naechsten Request verweigert
    /// (Restbudget erreicht oder Kosten unbekannt). Der Text beginnt mit `budget:`
    /// oder `unknown_cost:`.
    Budget(String),
    /// Der Lauf wurde abgebrochen.
    Abgebrochen,
    /// Fehler im Antwortstrom nach dem ersten Inhalt (`leerlauf`, `verbindung`, `ungueltig`,
    /// `zu_gross`, `ohne_ende`); wird nicht wiederholt.
    Strom(String),
    /// Fehler im Werkzeug-Kind.
    Werkzeug(String),
    /// Fehler beim Schreiben des Rohstroms.
    Rohstrom(String),
    /// Fehler im Ledger.
    Ledger(String),
    /// Fehler im Lebenszyklus.
    Lebenszyklus(String),
    /// Fehler beim Lesen oder Schreiben von JSON.
    Json(String),
    /// Fehler beim Lesen oder Schreiben von Dateien.
    Io(String),
}

impl ProviderFehler {
    /// Detailtext fuer `run_finished`, bekannt und nicht leer.
    #[must_use]
    pub fn detail(&self) -> String {
        match self {
            ProviderFehler::Guthaben => "guthaben".to_owned(),
            ProviderFehler::LokalNichtErreichbar => "lokal_nicht_erreichbar".to_owned(),
            ProviderFehler::ModellFehlt(_) => "modell_fehlt".to_owned(),
            ProviderFehler::NichtLoopback(_) => "local_not_loopback".to_owned(),
            ProviderFehler::LokalStart(text) => text.clone(),
            ProviderFehler::AusgabeAbgeschnitten => "output_truncated".to_owned(),
            ProviderFehler::MaxRunden => "max_runden".to_owned(),
            ProviderFehler::Zeitueberschritten => "timeout".to_owned(),
            ProviderFehler::Abgebrochen => "abbruch".to_owned(),
            ProviderFehler::Strom(grund) => format!("stromfehler:{grund}"),
            ProviderFehler::Budget(text) => text.clone(),
            ProviderFehler::Http { status, code, .. } => match code {
                Some(code) => format!("http:{status}:{code}"),
                None => format!("http:{status}"),
            },
            ProviderFehler::Netzwerk(_) => "netzfehler".to_owned(),
            ProviderFehler::Werkzeug(text) => format!("werkzeug:{text}"),
            ProviderFehler::Rohstrom(text) => format!("rohstrom:{text}"),
            ProviderFehler::Bedienung(text)
            | ProviderFehler::Ledger(text)
            | ProviderFehler::Lebenszyklus(text)
            | ProviderFehler::Json(text)
            | ProviderFehler::Io(text) => text.clone(),
        }
    }
}

impl fmt::Display for ProviderFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderFehler::Bedienung(text) => write!(f, "Provider: {text}"),
            ProviderFehler::Netzwerk(text) => write!(f, "Provider-Netz: {text}"),
            ProviderFehler::Http {
                status,
                code,
                detail,
                ..
            } => match code {
                Some(code) => write!(f, "Provider-HTTP {status} ({code}): {detail}"),
                None => write!(f, "Provider-HTTP {status}: {detail}"),
            },
            ProviderFehler::Guthaben => write!(f, "Provider-Guthaben leer"),
            ProviderFehler::LokalNichtErreichbar => {
                write!(
                    f,
                    "Provider-lokal: Dienst nicht erreichbar (läuft der lokale Server?)"
                )
            }
            ProviderFehler::ModellFehlt(text) => {
                write!(f, "Provider-lokal: Modell fehlt: {text}")
            }
            ProviderFehler::NichtLoopback(text) => write!(f, "Provider-lokal: {text}"),
            ProviderFehler::LokalStart(text) => {
                write!(f, "Provider-lokal: Server-Start fehlgeschlagen ({text})")
            }
            ProviderFehler::AusgabeAbgeschnitten => {
                write!(f, "Provider: Antwort wegen der Ausgabegrenze abgeschnitten")
            }
            ProviderFehler::MaxRunden => write!(f, "Provider-Maximalrunden erreicht"),
            ProviderFehler::Zeitueberschritten => write!(f, "Provider-Zeitlimit erreicht"),
            ProviderFehler::Abgebrochen => write!(f, "Provider-Lauf abgebrochen"),
            ProviderFehler::Strom(grund) => {
                write!(f, "Provider-Antwortstrom abgebrochen ({grund})")
            }
            ProviderFehler::Budget(text) => write!(f, "Provider-Kostengrenze: {text}"),
            ProviderFehler::Werkzeug(text) => write!(f, "Provider-Werkzeug: {text}"),
            ProviderFehler::Rohstrom(text) => write!(f, "Provider-Rohstrom: {text}"),
            ProviderFehler::Ledger(text) => write!(f, "Provider-Ledger: {text}"),
            ProviderFehler::Lebenszyklus(text) => write!(f, "Provider-Lebenszyklus: {text}"),
            ProviderFehler::Json(text) => write!(f, "Provider-JSON: {text}"),
            ProviderFehler::Io(text) => write!(f, "Provider-Dateisystem: {text}"),
        }
    }
}

impl std::error::Error for ProviderFehler {}

impl From<EventStoreFehler> for ProviderFehler {
    fn from(fehler: EventStoreFehler) -> Self {
        ProviderFehler::Ledger(fehler.to_string())
    }
}

impl From<ZustandsFehler> for ProviderFehler {
    fn from(fehler: ZustandsFehler) -> Self {
        ProviderFehler::Ledger(fehler.to_string())
    }
}

impl From<LebenszyklusFehler> for ProviderFehler {
    fn from(fehler: LebenszyklusFehler) -> Self {
        ProviderFehler::Lebenszyklus(fehler.to_string())
    }
}

impl From<serde_json::Error> for ProviderFehler {
    fn from(fehler: serde_json::Error) -> Self {
        ProviderFehler::Json(fehler.to_string())
    }
}

impl From<std::io::Error> for ProviderFehler {
    fn from(fehler: std::io::Error) -> Self {
        ProviderFehler::Io(fehler.to_string())
    }
}
