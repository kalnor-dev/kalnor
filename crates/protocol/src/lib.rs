//! Schicht `protokoll`: Ereignisprotokoll, kanonische Form, Hash-Kette,
//! Vertragspruefung und Lebenszyklus-Tabelle.
//!
//! Der Kern ist deterministisch: Kein `unsafe`, keine Floats in Ereignissen,
//! Geld in ganzzahligen Mikro-USD.

pub mod ereignis;
pub mod kanonisch;
pub mod kette;
pub mod lebenszyklus;
pub mod run_id;
pub mod vertrag;
pub mod wert;

pub use ereignis::{
    AenderungenAngewandt, AenderungenVerworfen, AuftragEingereicht, BildVerweis, DateiEintrag,
    Ereignis, EreignisTyp, FehlerKlasse, FreigabeAngefragt, FreigabeEntscheidung,
    FreigabeEntschieden, LaufFehler, NachAusfall, NeuesEreignis, Payload, QuotaArt,
    QuotaBeobachtet, RoutingAnlass, ZugriffArt,
};
pub use run_id::{RunId, RunIdFehler};
pub use wert::Wert;

/// DOM-Anker einer vom Nutzer in den Auftrag übernommenen Browserauswahl.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct BrowserAnker {
    url: String,
    selector: String,
    text_fragment: String,
    context: String,
}
