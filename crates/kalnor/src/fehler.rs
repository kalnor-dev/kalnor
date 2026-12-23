//! Gemeinsamer Fehler der CLI. Jede Variante kennt ihren Exitcode.

use std::fmt;

/// Fehler beim Ausfuehren eines kalnor-Befehls.
#[derive(Debug)]
pub enum Fehler {
    /// Bedienfehler (fehlende oder ungueltige Argumente): Exitcode 2.
    Bedienung(String),
    #[cfg(not(windows))]
    /// Bedienfehler der llama-Verwaltung mit fester Kategorie (Exitcode 2, Text wie Bedienung).
    Llama(crate::llama::Kategorie, String),
    #[cfg(not(windows))]
    /// Durch die Vertraulichkeitspruefung abgelehnt: Exitcode 3.
    Vertraulichkeit(String),
    #[cfg(not(windows))]
    /// Fehler des Schreibers der Einstellungen (Assistent P3); Exitcode je Kategorie.
    Schreiben(crate::einstellungen::schreiber::SchreibFehler),
    /// Dateisystemfehler.
    Io(std::io::Error),
    #[cfg(not(windows))]
    /// Fehler beim Oeffnen des Ledgers.
    Ledger(kalnor_ledger::LedgerFehler),
    #[cfg(not(windows))]
    /// Fehler im Ereignis-Speicher.
    Event(kalnor_ledger::EventStoreFehler),
    #[cfg(not(windows))]
    /// Fehler im Zustands-Speicher.
    Zustand(kalnor_ledger::ZustandsFehler),
    #[cfg(not(windows))]
    /// Fehler in einem Lebenszyklus-Ablauf.
    Lebenszyklus(kalnor_lebenszyklus::LebenszyklusFehler),
    #[cfg(not(windows))]
    /// Fehler im Claude-Lauf.
    Claude(kalnor_runner::ClaudeFehler),
    #[cfg(not(windows))]
    /// Fehler im Codex-Lauf.
    Codex(kalnor_runner::CodexFehler),
    #[cfg(not(windows))]
    /// Fehler im Agy-Lauf.
    Agy(kalnor_runner::AgyFehler),
    #[cfg(not(windows))]
    /// Fehler im Provider-Lauf.
    Provider(kalnor_provider::ProviderFehler),
    #[cfg(not(windows))]
    /// Fehler bei der Waisen-Recovery.
    Recovery(kalnor_runner::RecoveryFehler),
    #[cfg(not(windows))]
    /// Fehler beim Lesen einer PID-Datei.
    PidDatei(kalnor_runner::PidDateiFehler),
    #[cfg(not(windows))]
    /// Fehler beim Signalisieren eines Prozesses.
    Prozess(kalnor_runner::ProzessFehler),
    #[cfg(not(windows))]
    /// Fehler beim Lesen des Prozessstatus.
    Stat(kalnor_runner::StatFehler),
    #[cfg(not(windows))]
    /// Fehler beim Erzeugen oder Pruefen einer Lauf-ID.
    RunId(kalnor_protokoll::RunIdFehler),
    #[cfg(not(windows))]
    /// Fehler beim Laden der Vertraulichkeits-Konfiguration.
    Konfiguration(kalnor_sandbox::KonfigurationsFehler),
    #[cfg(not(windows))]
    /// Fehler in der Zulaessigkeitspruefung.
    Zulaessigkeit(kalnor_sandbox::ZulaessigkeitsFehler),
    #[cfg(not(windows))]
    /// Fehler beim Laden der Preistabelle.
    Preis(kalnor_ledger::preise::PreisFehler),
    #[cfg(not(windows))]
    /// Fehler in einer Arbeitskopie.
    Arbeitskopie(kalnor_arbeitskopie::ArbeitskopieFehler),
    /// Fehler in einem Git-Worktree.
    GitWorktree(crate::git_worktree::GitWorktreeFehler),
    /// Fehler beim Lesen oder Schreiben von JSON.
    Json(serde_json::Error),
    #[cfg(not(windows))]
    /// Fehler beim Lesen eines Zeitstempels.
    Zeit(time::error::Parse),
    #[cfg(not(windows))]
    /// Fehler beim Formatieren eines Zeitstempels.
    Zeitformat(time::error::Format),
}

impl Fehler {
    /// Exitcode dieser Fehlerklasse.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            Fehler::Bedienung(_) => 2,
            Fehler::Io(_) | Fehler::Json(_) => 1,
            #[cfg(not(windows))]
            Fehler::Llama(..) => 2,
            #[cfg(not(windows))]
            Fehler::Vertraulichkeit(_) => 3,
            #[cfg(not(windows))]
            Fehler::Schreiben(f) => f.kat.exit(),
            #[cfg(not(windows))]
            Fehler::Ledger(_)
            | Fehler::Event(_)
            | Fehler::Zustand(_)
            | Fehler::Lebenszyklus(_)
            | Fehler::Claude(_)
            | Fehler::Codex(_)
            | Fehler::Agy(_)
            | Fehler::Provider(_)
            | Fehler::Recovery(_)
            | Fehler::PidDatei(_)
            | Fehler::Prozess(_)
            | Fehler::Stat(_)
            | Fehler::RunId(_)
            | Fehler::Konfiguration(_)
            | Fehler::Zulaessigkeit(_)
            | Fehler::Preis(_)
            | Fehler::Arbeitskopie(_)
            | Fehler::GitWorktree(_)
            | Fehler::Zeit(_)
            | Fehler::Zeitformat(_) => 1,
        }
    }
}

impl fmt::Display for Fehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fehler::Bedienung(text) => write!(f, "{text}"),
            #[cfg(not(windows))]
            Fehler::Llama(_, text) => write!(f, "{text}"),
            #[cfg(not(windows))]
            Fehler::Vertraulichkeit(text) => write!(f, "Confidentiality: {text}"),
            #[cfg(not(windows))]
            Fehler::Schreiben(fehler) => write!(f, "{fehler}"),
            Fehler::Io(fehler) => write!(f, "Filesystem: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Ledger(fehler) => write!(f, "Ledger: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Event(fehler) => write!(f, "Event store: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Zustand(fehler) => write!(f, "State store: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Lebenszyklus(fehler) => write!(f, "Lifecycle: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Claude(fehler) => write!(f, "Claude run: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Codex(fehler) => write!(f, "Codex run: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Agy(fehler) => write!(f, "Agy run: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Provider(fehler) => write!(f, "Provider run: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Recovery(fehler) => write!(f, "Recovery: {fehler}"),
            #[cfg(not(windows))]
            Fehler::PidDatei(fehler) => write!(f, "PID file: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Prozess(fehler) => write!(f, "Process: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Stat(fehler) => write!(f, "Process status: {fehler}"),
            #[cfg(not(windows))]
            Fehler::RunId(fehler) => write!(f, "Run ID: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Konfiguration(fehler) => write!(f, "Configuration: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Zulaessigkeit(fehler) => write!(f, "Eligibility: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Preis(fehler) => write!(f, "Price table: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Arbeitskopie(fehler) => write!(f, "Workcopy: {fehler}"),
            Fehler::GitWorktree(fehler) => write!(f, "{fehler}"),
            Fehler::Json(fehler) => write!(f, "JSON: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Zeit(fehler) => write!(f, "Timestamp: {fehler}"),
            #[cfg(not(windows))]
            Fehler::Zeitformat(fehler) => write!(f, "Time format: {fehler}"),
        }
    }
}

impl std::error::Error for Fehler {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Fehler::Bedienung(_) => None,
            #[cfg(not(windows))]
            Fehler::Llama(..) | Fehler::Vertraulichkeit(_) => None,
            #[cfg(not(windows))]
            Fehler::Schreiben(fehler) => Some(fehler),
            Fehler::Io(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Ledger(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Event(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Zustand(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Lebenszyklus(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Claude(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Codex(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Agy(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Provider(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Recovery(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::PidDatei(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Prozess(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Stat(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::RunId(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Konfiguration(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Zulaessigkeit(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Preis(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Arbeitskopie(fehler) => Some(fehler),
            Fehler::GitWorktree(fehler) => Some(fehler),
            Fehler::Json(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Zeit(fehler) => Some(fehler),
            #[cfg(not(windows))]
            Fehler::Zeitformat(fehler) => Some(fehler),
        }
    }
}

impl From<std::io::Error> for Fehler {
    fn from(fehler: std::io::Error) -> Self {
        Fehler::Io(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_ledger::LedgerFehler> for Fehler {
    fn from(fehler: kalnor_ledger::LedgerFehler) -> Self {
        Fehler::Ledger(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_ledger::EventStoreFehler> for Fehler {
    fn from(fehler: kalnor_ledger::EventStoreFehler) -> Self {
        Fehler::Event(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_ledger::ZustandsFehler> for Fehler {
    fn from(fehler: kalnor_ledger::ZustandsFehler) -> Self {
        Fehler::Zustand(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_lebenszyklus::LebenszyklusFehler> for Fehler {
    fn from(fehler: kalnor_lebenszyklus::LebenszyklusFehler) -> Self {
        Fehler::Lebenszyklus(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_runner::ClaudeFehler> for Fehler {
    fn from(fehler: kalnor_runner::ClaudeFehler) -> Self {
        Fehler::Claude(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_runner::CodexFehler> for Fehler {
    fn from(fehler: kalnor_runner::CodexFehler) -> Self {
        Fehler::Codex(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_runner::AgyFehler> for Fehler {
    fn from(fehler: kalnor_runner::AgyFehler) -> Self {
        Fehler::Agy(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_provider::ProviderFehler> for Fehler {
    fn from(fehler: kalnor_provider::ProviderFehler) -> Self {
        Fehler::Provider(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_runner::RecoveryFehler> for Fehler {
    fn from(fehler: kalnor_runner::RecoveryFehler) -> Self {
        Fehler::Recovery(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_runner::PidDateiFehler> for Fehler {
    fn from(fehler: kalnor_runner::PidDateiFehler) -> Self {
        Fehler::PidDatei(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_runner::ProzessFehler> for Fehler {
    fn from(fehler: kalnor_runner::ProzessFehler) -> Self {
        Fehler::Prozess(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_runner::StatFehler> for Fehler {
    fn from(fehler: kalnor_runner::StatFehler) -> Self {
        Fehler::Stat(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_protokoll::RunIdFehler> for Fehler {
    fn from(fehler: kalnor_protokoll::RunIdFehler) -> Self {
        Fehler::RunId(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_sandbox::KonfigurationsFehler> for Fehler {
    fn from(fehler: kalnor_sandbox::KonfigurationsFehler) -> Self {
        Fehler::Konfiguration(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_sandbox::ZulaessigkeitsFehler> for Fehler {
    fn from(fehler: kalnor_sandbox::ZulaessigkeitsFehler) -> Self {
        Fehler::Zulaessigkeit(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_ledger::preise::PreisFehler> for Fehler {
    fn from(fehler: kalnor_ledger::preise::PreisFehler) -> Self {
        Fehler::Preis(fehler)
    }
}

#[cfg(not(windows))]
impl From<kalnor_arbeitskopie::ArbeitskopieFehler> for Fehler {
    fn from(fehler: kalnor_arbeitskopie::ArbeitskopieFehler) -> Self {
        Fehler::Arbeitskopie(fehler)
    }
}

impl From<crate::git_worktree::GitWorktreeFehler> for Fehler {
    fn from(fehler: crate::git_worktree::GitWorktreeFehler) -> Self {
        Fehler::GitWorktree(fehler)
    }
}

impl From<serde_json::Error> for Fehler {
    fn from(fehler: serde_json::Error) -> Self {
        Fehler::Json(fehler)
    }
}

#[cfg(not(windows))]
impl From<time::error::Parse> for Fehler {
    fn from(fehler: time::error::Parse) -> Self {
        Fehler::Zeit(fehler)
    }
}

#[cfg(not(windows))]
impl From<time::error::Format> for Fehler {
    fn from(fehler: time::error::Format) -> Self {
        Fehler::Zeitformat(fehler)
    }
}
