//! Schicht provider: eigener Adapter fuer OpenAI-kompatible Chat-Completions-APIs.
//!
//! Das Crate spricht synchron ueber `ureq` mit DeepSeek und Kimi, fuehrt die
//! Werkzeugschleife selbst und startet die Werkzeuge in einem Sandbox-Kind.
//! Der Windows-Build stellt die Offline-Protokollbausteine bereit.
#![cfg_attr(
    windows,
    doc = r#"
Der Windows-Build stellt keinen API-Transport bereit.

```compile_fail
use kalnor_provider::HttpClient;
```

Der Laufkern und der Werkzeugmodus benoetigen Linux.

```compile_fail
use kalnor_provider::provider_lauf;
```

```compile_fail
use kalnor_provider::werkzeug_modus_ausfuehren;
```
"#
)]

pub mod anthropic;
#[cfg(target_os = "linux")]
pub mod anzeige;
#[cfg(target_os = "linux")]
pub mod client;
#[cfg(target_os = "linux")]
pub mod erweiterung;
#[cfg(target_os = "linux")]
pub mod fehler;
#[cfg(target_os = "linux")]
pub mod fehlerklasse;
#[cfg(target_os = "linux")]
pub mod freigabe;
pub mod geheimnisdatei;
#[cfg(target_os = "linux")]
pub mod groesse;
pub mod kontext;
/// Live-Datei eines Laufs; liegt in `kalnor-runner`, damit auch die CLI-Adapter
/// (`claude`) Textdeltas schreiben koennen.
#[cfg(target_os = "linux")]
pub use kalnor_runner::live;
pub mod profil;
pub mod repo_map;
#[cfg(target_os = "linux")]
pub mod rohstrom;
#[cfg(target_os = "linux")]
pub mod schleife;
#[cfg(target_os = "linux")]
pub mod sitzung;
pub mod sse;
pub mod textaufruf;
pub mod werkzeug;
#[cfg(target_os = "linux")]
pub mod werkzeug_kind;
#[cfg(target_os = "linux")]
pub mod werkzeug_modus;

#[cfg(target_os = "linux")]
pub use client::{
    ApiAntwort, ChatTransport, HttpClient, StromAbschluss, StromEnde, StromEreignis,
    TIMEOUT_STANDARD,
};
#[cfg(target_os = "linux")]
pub use erweiterung::LaufErweiterung;
#[cfg(target_os = "linux")]
pub use fehler::ProviderFehler;
#[cfg(target_os = "linux")]
pub use freigabe::{FRIST_STANDARD as FREIGABE_FRIST_STANDARD, FreigabeFehler, FreigabeModus};
#[cfg(target_os = "linux")]
pub use groesse::{BESUCHS_GRENZE, GroessenFehler, OBEN_GRENZE, groesse_pruefen};
pub use kontext::STANDARD_KONTEXT_FENSTER_TOKENS;
pub use profil::{
    AnbieterProfil, AuthArt, BASE_URL_VARIABLE, FehlerRegeln, LOKAL_BASE_URL_STANDARD,
    LOKAL_BASE_URL_VARIABLE, LOKAL_MODELL_STANDARD, NAME_LOKAL, ProfileError, Protokoll,
    QuotaFehlerRegel, ReasoningRegel, TokenGrenzFeld, ToolMessageForm, UsageArt, Zugriff,
    anfrage_endpunkt, basis_url_aufloesen, basis_url_ueberschreibung_pruefen,
    basis_url_ueberschreibung_pruefen_wert, chat_endpunkt, externe_url_pruefen,
    loopback_url_pruefen, standard_modell_fuer,
};
#[cfg(target_os = "linux")]
pub use schleife::{
    AuswahlEintrag, BildEingabe, KostenGate, MAX_RUNDEN_STANDARD, ProviderLaufErgebnis,
    ProviderLaufSpez, Vorstart, WerkzeugAusfuehrer, provider_lauf, tokenzaehler,
};
#[cfg(target_os = "linux")]
pub use sitzung::{
    SessionVerlauf, session_id_gueltig, session_id_neu, sitzung_laden, sitzung_speichern,
    sitzungs_verzeichnis,
};
pub use werkzeug::{
    ANTWORT_GRENZE, ANTWORT_RESERVE_S, DIAGNOSE_NETZ, INHALT_GRENZE, WERKZEUG_MARKER,
    WERKZEUG_MARKER_AUSFUEHREN, WERKZEUG_MARKER_SCHREIBEN, WerkzeugAnfrage, WerkzeugAntwort,
    ZEILE_GRENZE, befehl_timeout_s,
};
#[cfg(target_os = "linux")]
pub use werkzeug_kind::{WerkzeugErgebnis, WerkzeugKind};
#[cfg(target_os = "linux")]
pub use werkzeug_modus::werkzeug_modus_ausfuehren;

/// Token-Zaehler eines `usage`-Ereignisses; identisch zum Ledger-Typ, damit
/// Projektion und Provider dieselbe Struktur verwenden.
#[cfg(target_os = "linux")]
pub type TokenZaehler = kalnor_ledger::preise::TokenZaehler;

#[cfg(all(test, target_os = "linux"))]
mod tests;
