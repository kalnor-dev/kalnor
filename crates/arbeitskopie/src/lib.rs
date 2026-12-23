//! Bibliothek `kalnor-arbeitskopie`.
//!
//! Arbeitskopien sind die Host-Seite der Overlay-Projektion: ein Lauf
//! schreibt nie direkt in den echten Arbeitsordner, sondern in die obere
//! Schicht `oben`. Erst `uebernehmen` uebertraegt die Aenderungen in die
//! Basis, `verwerfen` legt die Schichten leer neu an.
//!
//! Ohne Mount (rein auf dem Host) ermittelt dieses Crate Aenderungen, liefert
//! Zeilendiffs und liest den Kandidatenstand.

#[cfg_attr(not(target_os = "linux"), path = "aenderungen_modell.rs")]
pub mod aenderungen;
#[cfg(target_os = "linux")]
mod aenderungen_modell;
#[cfg(target_os = "linux")]
pub mod arbeitskopie;
pub mod diff;
#[cfg(target_os = "linux")]
pub(crate) mod fd;
pub mod fehler;
#[cfg(target_os = "linux")]
pub mod groesse;
#[cfg(target_os = "linux")]
pub mod lesen;
pub mod meta;
#[cfg(target_os = "linux")]
pub mod rueckgaengig;
#[cfg(target_os = "linux")]
pub mod stand;
#[cfg(target_os = "linux")]
pub mod uebernehmen;

pub use aenderungen::{Aenderungen, Art, Eintrag, Rechte, Typ, Zusammenfassung, stand_hash};
#[cfg(target_os = "linux")]
pub use arbeitskopie::{
    Arbeitskopie, DiffStatistik, SperrWache, arbeitskopie_id_gueltig, session_id_gueltig,
    workcopy_id_gueltig, workcopy_id_neu,
};
pub use diff::{
    DIFF_MAX_BYTES, DateiDiff, DiffErgebnis, DiffZeile, Hunk, ZeilenArt, anwenden,
    anwenden_geprueft, diff,
};
pub use fehler::ArbeitskopieFehler;
#[cfg(target_os = "linux")]
pub use groesse::ordner_groesse;
#[cfg(target_os = "linux")]
pub use lesen::{LeseErgebnis, ordner_datei_groesse, ordner_lies_datei, ordner_liste_html};
pub use meta::DateiStempel;
#[cfg(target_os = "linux")]
pub use rueckgaengig::RueckgaengigBericht;
#[cfg(target_os = "linux")]
pub use stand::{
    BasisBaum, BasisDatei, BasisDateien, BasisZahlen, KandidatEintrag, KandidatStand,
    MAX_BASIS_BYTES, MAX_BASIS_DATEIEN, basis_baum, basis_baum_sha256, basis_zaehlen,
};
#[cfg(target_os = "linux")]
pub use uebernehmen::{UebernahmeAuswahl, UebernahmeBericht, UebernahmeDatei};
