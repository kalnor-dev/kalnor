//! Layer `protokoll`: event log, canonical form, hash chain,
//! contract validation, and lifecycle table.
//!
//! The core is deterministic: no `unsafe`, no floats in events,
//! money in integer micro-USD.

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

/// DOM anchor of a browser selection attached to the task by the user.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct BrowserAnker {
    url: String,
    selector: String,
    text_fragment: String,
    context: String,
}
