//! Oeffentliche Typen der Speicherschicht.

use kalnor_protocol::{Ereignis, RunId};

/// Kopf eines Laufs im Ereignis-Speicher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaufKopf {
    /// Hoechste vergebene `seq`.
    pub letzte_seq: u64,
    /// Hash des letzten Ereignisses.
    pub head_hash: String,
    /// Anzahl gespeicherter Ereignisse.
    pub anzahl: u64,
}

/// Zustand eines Laufs im Zustands-Speicher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaufZustand {
    /// Kennung des Laufs.
    pub run_id: RunId,
    /// Aktueller Zustand laut Lebenszyklus-Tabelle.
    pub zustand: String,
    /// Monoton steigende Zustandsrevision.
    pub revision: u64,
    /// Aktuelle Lease-Epoche.
    pub epoche: u64,
    /// `None`, wenn der Lauf frei ist oder der Lease abgelaufen ist.
    pub lease: Option<Lease>,
}

/// Ein gehaltener Lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    /// Kennung des aktuellen Lease-Halters.
    pub owner: String,
    /// Epoche dieses Leases.
    pub epoche: u64,
    /// Ablaufzeitpunkt als Unix-Epoche in Millisekunden.
    pub bis_ms: i64,
}

/// Ein Eintrag im Uebergangsprotokoll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uebergang {
    /// Kennung des Laufs.
    pub run_id: RunId,
    /// Ausgangszustand vor dem Uebergang.
    pub von: String,
    /// Zielzustand nach dem Uebergang.
    pub nach: String,
    /// Neu vergebene Revision nach dem Uebergang.
    pub revision: u64,
    /// Epoche des schreibenden Leases.
    pub epoche: u64,
    /// Kennung des schreibenden Lease-Halters.
    pub owner: String,
    /// Zeitstempel als Unix-Epoche in Millisekunden.
    pub ts_ms: i64,
}

/// Ergebnis einer atomaren Operation aus Ereignis und Uebergang.
#[derive(Debug, Clone, PartialEq)]
pub enum LaufErgebnis {
    /// Ereignis und Uebergang wurden in derselben Transaktion geschrieben.
    Angewendet {
        /// Neu erreichte Zustandsrevision.
        revision: u64,
        /// Gespeichertes Ereignis mit vergebener `seq` und `prev_hash`.
        ereignis: Box<Ereignis>,
    },
    /// Der Zielzustand war bereits erreicht; es wurde nichts geschrieben.
    BereitsAusgefuehrt {
        /// Unveraenderte aktuelle Revision des Laufs.
        revision: u64,
    },
}
