//! Oeffentliche Typen der Speicherschicht.

use kalnor_protokoll::{Ereignis, RunId};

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
    pub run_id: RunId,
    pub zustand: String,
    pub revision: u64,
    pub epoche: u64,
    /// `None`, wenn der Lauf frei ist oder der Lease abgelaufen ist.
    pub lease: Option<Lease>,
}

/// Ein gehaltener Lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub owner: String,
    pub epoche: u64,
    /// Ablaufzeitpunkt als Unix-Epoche in Millisekunden.
    pub bis_ms: i64,
}

/// Ein Eintrag im Uebergangsprotokoll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uebergang {
    pub run_id: RunId,
    pub von: String,
    pub nach: String,
    pub revision: u64,
    pub epoche: u64,
    pub owner: String,
    pub ts_ms: i64,
}

/// Ergebnis einer atomaren Operation aus Ereignis und Uebergang.
#[derive(Debug, Clone, PartialEq)]
pub enum LaufErgebnis {
    /// Ereignis und Uebergang wurden in derselben Transaktion geschrieben.
    Angewendet {
        revision: u64,
        ereignis: Box<Ereignis>,
    },
    /// Der Zielzustand war bereits erreicht; es wurde nichts geschrieben.
    BereitsAusgefuehrt { revision: u64 },
}
