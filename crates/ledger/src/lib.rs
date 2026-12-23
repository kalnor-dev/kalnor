//! Schicht `ledger`: Speicher-Traits und die SQLite-Umsetzung.
//!
//! `EventStore` haelt die append-only Hash-Kette je Lauf, `StateStore` den
//! Lauf-Zustand mit Lease, Epoche und CAS. Nur das Modul `sqlite` kennt
//! rusqlite. Dazu kommen Projektion (`request`/`billing`), Preistabellen und
//! Berichte.

pub mod bericht;
mod fehler;
pub mod preise;
pub mod projektion;
pub mod sqlite;
pub mod suche;
mod typen;

pub use fehler::{EventStoreFehler, LaufFehler, LedgerFehler, ZustandsFehler};
pub use preise::{PreisEintrag, PreisFehler, PreisTabelle};
pub use projektion::{
    Billing, BillingEingaben, BillingModus, Projektion, Quelle, Request, projiziere,
    projiziere_billing, projiziere_requests,
};
pub use sqlite::SqliteLedger;
pub use suche::{
    MAX_SUCH_LAENGE, MAX_SUCH_LIMIT, STANDARD_SUCH_LIMIT, SuchAnfrage, SuchTreffer,
    sanitisiere_fts5_query,
};
pub use typen::{LaufErgebnis, LaufKopf, LaufZustand, Lease, Uebergang};

use kalnor_protocol::{Ereignis, NeuesEreignis, RunId};

/// Ereignis-Speicher mit append-only Hash-Kette je Lauf.
///
/// `seq` und `prev_hash` vergibt ausschliesslich der Speicher. Das
/// uebergebene `NeuesEreignis` traegt deshalb keine `run_id`, kein `seq` und
/// keinen `prev_hash`; der vollstaendige Umschlag wird vor dem Schreiben gegen
/// den Ereignis-Vertrag geprueft.
pub trait EventStore {
    /// Haengt ein neues Ereignis an den Lauf an und liefert das gespeicherte.
    ///
    /// # Errors
    ///
    /// Liefert `EventStoreFehler::UngueltigesEreignis`, wenn der Umschlag den
    /// Vertrag verletzt, `EventStoreFehler::Sqlite` bei Speicherfehlern,
    /// `EventStoreFehler::Serialisierung` bei JSON-/Hash-Fehlern oder
    /// `EventStoreFehler::Intern` bei Sperr- oder Ueberlauffehlern.
    fn anhaengen(
        &self,
        run_id: &RunId,
        ereignis: &NeuesEreignis,
    ) -> Result<Ereignis, EventStoreFehler>;
    /// Liefert alle Ereignisse des Laufs in `seq`-Reihenfolge.
    ///
    /// # Errors
    ///
    /// Liefert `EventStoreFehler::Sqlite` bei Speicherfehlern,
    /// `EventStoreFehler::Serialisierung` bei JSON-Fehlern oder
    /// `EventStoreFehler::Intern`, wenn der Verbindungs-Mutex vergiftet ist.
    fn ereignisse(&self, run_id: &RunId) -> Result<Vec<Ereignis>, EventStoreFehler>;
    /// Liefert den Kopf des Laufs, falls Ereignisse existieren.
    ///
    /// # Errors
    ///
    /// Liefert `EventStoreFehler::Sqlite` bei Speicherfehlern oder
    /// `EventStoreFehler::Intern` bei Sperr- oder Konvertierungsfehlern.
    fn kopf(&self, run_id: &RunId) -> Result<Option<LaufKopf>, EventStoreFehler>;
    /// Liefert alle Lauf-IDs, fuer die Ereignisse oder ein Kopf existieren.
    ///
    /// # Errors
    ///
    /// Liefert `EventStoreFehler::Sqlite` bei Speicherfehlern oder
    /// `EventStoreFehler::Intern` bei vergiftetem Mutex oder ungueltiger
    /// Lauf-ID in der Datenbank.
    fn lauf_ids(&self) -> Result<Vec<RunId>, EventStoreFehler>;
    /// Prueft die Kette auf Manipulation, Umordnung und Abschneiden am Ende.
    ///
    /// # Errors
    ///
    /// Liefert `EventStoreFehler::LaufFehlt` oder `EventStoreFehler::KopfFehlt`
    /// bei fehlenden Eintraegen, `EventStoreFehler::NichtKanonisch`,
    /// `EventStoreFehler::FremdeRunId`, `EventStoreFehler::Abschneiden`,
    /// `EventStoreFehler::Kette` oder `EventStoreFehler::KopfHashStimmtNicht`
    /// bei Integritaetsverletzungen sowie `EventStoreFehler::Sqlite`,
    /// `EventStoreFehler::Serialisierung` oder `EventStoreFehler::Intern`.
    fn pruefe_lauf(&self, run_id: &RunId) -> Result<(), EventStoreFehler>;
}

/// Zustands-Speicher fuer den Lauf-Zustand.
///
/// Uebergaenge laufen nur ueber erlaubte Kanten der Lebenszyklus-Tabelle.
/// Schreiben geht ausschliesslich per CAS auf Revision und Epoche, wobei der
/// Schreiber den Lease halten muss. Das Uebergangsprotokoll ist append-only.
pub trait StateStore {
    /// Legt einen Lauf im Ausgangszustand der Lebenszyklus-Tabelle an.
    ///
    /// # Errors
    ///
    /// Liefert `ZustandsFehler::Existiert`, wenn der Lauf bereits angelegt ist,
    /// `ZustandsFehler::Lebenszyklus`, `ZustandsFehler::Sqlite` oder
    /// `ZustandsFehler::Intern`.
    fn anlegen(&self, run_id: &RunId) -> Result<(), ZustandsFehler>;
    /// Liefert den aktuellen Zustand inklusive Lease.
    ///
    /// # Errors
    ///
    /// Liefert `ZustandsFehler::LaufFehlt`, wenn der Lauf unbekannt ist,
    /// sowie `ZustandsFehler::Sqlite` oder `ZustandsFehler::Intern`.
    fn zustand(&self, run_id: &RunId) -> Result<LaufZustand, ZustandsFehler>;
    /// Nimmt den Lease fuer `owner`; die Epoche steigt um eins.
    ///
    /// # Errors
    ///
    /// Liefert `ZustandsFehler::LaufFehlt`, `ZustandsFehler::Beendet`,
    /// `ZustandsFehler::LeaseBelegt`, `ZustandsFehler::Lebenszyklus`,
    /// `ZustandsFehler::Sqlite` oder `ZustandsFehler::Intern`.
    fn lease_nehmen(
        &self,
        run_id: &RunId,
        owner: &str,
        lease_ms: u64,
    ) -> Result<Lease, ZustandsFehler>;
    /// Verlaengert einen gehaltenen Lease.
    ///
    /// # Errors
    ///
    /// Liefert `ZustandsFehler::LaufFehlt`, `ZustandsFehler::Beendet`,
    /// `ZustandsFehler::VeralteteEpoche`, `ZustandsFehler::LeaseBelegt`,
    /// `ZustandsFehler::Lebenszyklus`, `ZustandsFehler::Sqlite` oder
    /// `ZustandsFehler::Intern`.
    fn lease_erneuern(
        &self,
        run_id: &RunId,
        owner: &str,
        epoche: u64,
        lease_ms: u64,
    ) -> Result<Lease, ZustandsFehler>;
    /// Gibt einen gehaltenen Lease ab.
    ///
    /// # Errors
    ///
    /// Liefert `ZustandsFehler::LaufFehlt`, `ZustandsFehler::VeralteteEpoche`,
    /// `ZustandsFehler::LeaseBelegt`, `ZustandsFehler::Sqlite` oder
    /// `ZustandsFehler::Intern`.
    fn lease_abgeben(&self, run_id: &RunId, owner: &str, epoche: u64)
    -> Result<(), ZustandsFehler>;
    /// Uebernimmt einen freien oder abgelaufenen Lease.
    ///
    /// # Errors
    ///
    /// Liefert `ZustandsFehler::LaufFehlt`, `ZustandsFehler::Beendet`,
    /// `ZustandsFehler::LeaseBelegt`, `ZustandsFehler::Lebenszyklus`,
    /// `ZustandsFehler::Sqlite` oder `ZustandsFehler::Intern`.
    fn lease_uebernehmen(
        &self,
        run_id: &RunId,
        owner: &str,
        lease_ms: u64,
    ) -> Result<Lease, ZustandsFehler>;
    /// Bricht einen Lease eines nachweislich toten Owners: CAS auf den alten
    /// Owner, die Epoche steigt um eins, unabhaengig vom Ablauf.
    ///
    /// # Errors
    ///
    /// Liefert `ZustandsFehler::LaufFehlt`, `ZustandsFehler::Beendet`,
    /// `ZustandsFehler::LeaseBelegt`, `ZustandsFehler::Lebenszyklus`,
    /// `ZustandsFehler::Sqlite` oder `ZustandsFehler::Intern`.
    fn lease_brechen(
        &self,
        run_id: &RunId,
        alter_owner: &str,
        neuer_owner: &str,
        lease_ms: u64,
    ) -> Result<Lease, ZustandsFehler>;
    /// Fuehrt einen erlaubten Uebergang aus und protokolliert ihn.
    ///
    /// # Errors
    ///
    /// Liefert `ZustandsFehler::LaufFehlt`, `ZustandsFehler::Beendet`,
    /// `ZustandsFehler::Revisionskonflikt`, `ZustandsFehler::VeralteteEpoche`,
    /// `ZustandsFehler::LeaseBelegt`, `ZustandsFehler::VerbotenerUebergang`,
    /// `ZustandsFehler::Lebenszyklus`, `ZustandsFehler::Sqlite` oder
    /// `ZustandsFehler::Intern`.
    fn uebergang(
        &self,
        run_id: &RunId,
        nach: &str,
        erwartete_revision: u64,
        erwartete_epoche: u64,
        owner: &str,
    ) -> Result<u64, ZustandsFehler>;
    /// Liefert das Uebergangsprotokoll des Laufs.
    ///
    /// # Errors
    ///
    /// Liefert `ZustandsFehler::Sqlite` bei Speicherfehlern oder
    /// `ZustandsFehler::Intern` bei Sperr- oder Konvertierungsfehlern.
    fn uebergaenge(&self, run_id: &RunId) -> Result<Vec<Uebergang>, ZustandsFehler>;
}

/// Gemeinsamer Lauf-Speicher: haengt ein Ereignis an und fuehrt einen
/// Uebergang in derselben Schreibtransaktion aus. Zwischen beiden Schritten
/// gibt es keinen beobachtbaren Zustand.
pub trait LaufSpeicher: EventStore + StateStore {
    /// Haengt `ereignis` an und wechselt den Zustand atomar nach `nach`.
    ///
    /// # Errors
    ///
    /// Liefert `LaufFehler::Event` bei Fehlern beim Anhaengen des Ereignisses
    /// oder `LaufFehler::Zustand` bei CAS-, Lease-, Uebergangs- oder
    /// Speicherfehlern.
    fn uebergang_mit_ereignis(
        &self,
        run_id: &RunId,
        nach: &str,
        erwartete_revision: u64,
        erwartete_epoche: u64,
        owner: &str,
        ereignis: &NeuesEreignis,
    ) -> Result<LaufErgebnis, LaufFehler>;
}
