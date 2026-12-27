//! Datenmodell und Stand-Hash der Arbeitskopie.

use std::collections::BTreeMap;

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::fehler::ArbeitskopieFehler;

/// Hoechstzahl gemeldeter Eintraege.
pub const MAX_EINTRAEGE: usize = 5000;

/// Hoechstzahl besuchter Eintraege beim Ermitteln.
pub const MAX_BESUCHT: usize = 200_000;

/// Hoechste Verzeichnistiefe beim Ermitteln.
pub const MAX_TIEFE: usize = 64;

/// Art einer Aenderung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Art {
    /// Neu angelegter Eintrag.
    #[serde(rename = "new")]
    Neu,
    /// Vorhandener Eintrag mit anderem Inhalt oder rwx-Rechten.
    #[serde(rename = "changed")]
    Geaendert,
    /// In der Basis geloeschter Eintrag.
    #[serde(rename = "deleted")]
    Geloescht,
}

/// Typ eines Eintrags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Typ {
    /// Regulaere Datei.
    #[serde(rename = "file")]
    Datei,
    /// Symbolischer Link (wird nie uebernommen).
    Symlink,
    /// Ordner (nur als geloeschter oder ersetzter Ordner der Basis).
    #[serde(rename = "directory")]
    Ordner,
    /// FIFO, Socket oder Geraet (wird nie uebernommen).
    #[serde(rename = "special")]
    Sonderdatei,
}

/// Geaenderte rwx-Rechte als Oktaltext.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rechte {
    /// Vorherige Rechte, bei neuen Dateien nicht vorhanden.
    #[serde(rename = "old")]
    pub alt: Option<String>,
    /// Neue Rechte.
    #[serde(rename = "new")]
    pub neu: String,
}

/// Ein einzelner Eintrag der Aenderungsermittlung.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Eintrag {
    /// Relativer Pfad mit `/` als Trenner.
    #[serde(rename = "path")]
    pub pfad: String,
    /// Art der Aenderung.
    #[serde(rename = "kind")]
    pub art: Art,
    /// Typ des Eintrags.
    #[serde(rename = "type")]
    pub typ: Typ,
    /// Groesse in Bytes (0 bei Symlinks, Ordnern und Sonderdateien).
    #[serde(rename = "size")]
    pub groesse: u64,
    /// Geaenderte rwx-Rechte.
    #[serde(rename = "permissions")]
    pub rechte: Option<Rechte>,
    /// Wird wegen Git-Ignore nicht uebernommen.
    #[serde(rename = "ignored")]
    pub ignoriert: bool,
    /// Wird nie uebernommen.
    #[serde(rename = "blocked")]
    pub gesperrt: bool,
    /// Grund der Sperrung, falls gesperrt.
    #[serde(rename = "blocked_reason")]
    pub gesperrt_grund: Option<String>,
    /// Datei in der Basis wurde parallel geaendert (mtime/ctime-Regel oder
    /// abweichender Inhalt gegenueber der letzten Uebernahme).
    #[serde(rename = "conflict")]
    pub konflikt: bool,
    /// Bei geloeschten oder durch eine Datei ersetzten Ordnern der Basis: die
    /// Zahl der darin liegenden Dateien.
    #[serde(rename = "files")]
    pub dateien: Option<u64>,
}

/// Zusammenfassung der Aenderungen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Zusammenfassung {
    /// Uebernehmbare neue Eintraege.
    #[serde(rename = "new")]
    pub neu: usize,
    /// Uebernehmbare geaenderte Eintraege.
    #[serde(rename = "changed")]
    pub geaendert: usize,
    /// Uebernehmbare geloeschte Eintraege.
    #[serde(rename = "deleted")]
    pub geloescht: usize,
    /// Ignorierte Eintraege.
    #[serde(rename = "ignored")]
    pub ignoriert: usize,
    /// Gesperrte Eintraege.
    #[serde(rename = "blocked")]
    pub gesperrt: usize,
    /// Konflikte unter den uebernehmbaren Eintraegen.
    #[serde(rename = "conflicts")]
    pub konflikte: usize,
}

/// Ergebnis der Aenderungsermittlung.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Aenderungen {
    /// Eintraege, deterministisch nach Pfad sortiert.
    #[serde(rename = "entries")]
    pub eintraege: Vec<Eintrag>,
    /// SHA-256 der vollstaendigen sortierten Eintragsliste.
    #[serde(rename = "state_hash")]
    pub stand: String,
    /// Zusammenfassung ueber alle Eintraege (auch ausserhalb der Liste).
    #[serde(rename = "summary")]
    pub zusammenfassung: Zusammenfassung,
    /// True, wenn nicht ignorierte Eintraege nicht in der Liste stehen
    /// (mehr als [`MAX_EINTRAEGE`]); Uebernehmen verweigert dann.
    #[serde(rename = "truncated")]
    pub abgeschnitten: bool,
    /// Gesamtzahl aller Eintraege (auch ignorierter ausserhalb der Liste).
    #[serde(rename = "total")]
    pub gesamt: usize,
}

/// Identitaet einer Datei in `oben` fuer den Stand: Inode sowie mtime und
/// ctime in Sekunden und Nanosekunden. Ein Austausch des Inhalts bei gleicher
/// Groesse aendert mindestens mtime und ctime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Identitaet {
    pub ino: u64,
    pub mtime: (i64, i64),
    pub ctime: (i64, i64),
}

/// Hasht die vollstaendige Liste in deterministischer Pfadreihenfolge.
///
/// Dieser Hash kennt nur die Eintraege. Der Stand, den `aenderungen()` liefert
/// und `uebernehmen_mit_stand` prueft, enthaelt zusaetzlich Inode, mtime und
/// ctime der Dateien in `oben`; nur dieser wird angezeigt und verglichen.
///
/// # Errors
///
/// Liefert [`ArbeitskopieFehler::Json`], wenn sich die Eintragsliste nicht
/// serialisieren laesst.
pub fn stand_hash(eintraege: &[Eintrag]) -> Result<String, ArbeitskopieFehler> {
    // Keep the established portable format stable: it includes an optional
    // identity slot, while hunk bases belong only to the internal snapshot.
    let identitaeten = BTreeMap::<String, Identitaet>::new();
    let mut sortiert: Vec<&Eintrag> = eintraege.iter().collect();
    sortiert.sort_by(|a, b| a.pfad.cmp(&b.pfad));
    let daten: Vec<_> = sortiert
        .iter()
        .map(|e| {
            (
                &e.pfad,
                e.art,
                e.typ,
                e.groesse,
                &e.rechte,
                e.ignoriert,
                e.gesperrt,
                e.dateien,
                identitaeten.get(&e.pfad),
            )
        })
        .collect();
    let hash = Sha256::digest(serde_json::to_vec(&daten)?);
    Ok(hash.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Stand mit Inhaltsmerkmalen: je Eintrag Pfad, Art, Typ, Groesse, Rechte,
/// `ignoriert`, `gesperrt`, `dateien`, Identitaet in `oben` und Hunk-Basis.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn stand_hash_mit(
    eintraege: &[Eintrag],
    identitaeten: &BTreeMap<String, Identitaet>,
    basis_hashes: &BTreeMap<String, String>,
) -> Result<String, ArbeitskopieFehler> {
    let mut sortiert: Vec<&Eintrag> = eintraege.iter().collect();
    sortiert.sort_by(|a, b| a.pfad.cmp(&b.pfad));
    let daten: Vec<_> = sortiert
        .iter()
        .map(|e| {
            (
                &e.pfad,
                e.art,
                e.typ,
                e.groesse,
                &e.rechte,
                e.ignoriert,
                e.gesperrt,
                e.dateien,
                identitaeten.get(&e.pfad),
                basis_hashes.get(&e.pfad),
            )
        })
        .collect();
    let hash = Sha256::digest(serde_json::to_vec(&daten)?);
    Ok(hash.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stand_hash_behaelt_das_portable_format_und_sortiert_nach_pfad() {
        let b = Eintrag {
            pfad: "b".to_owned(),
            art: Art::Neu,
            typ: Typ::Datei,
            groesse: 3,
            rechte: None,
            ignoriert: false,
            gesperrt: false,
            gesperrt_grund: None,
            konflikt: false,
            dateien: None,
        };
        let a = Eintrag {
            pfad: "a".to_owned(),
            art: Art::Geloescht,
            typ: Typ::Ordner,
            groesse: 0,
            dateien: Some(2),
            ..b.clone()
        };
        let erwartet = "a3451bdd0e71eb52f6bea5b1936bd3ea964ba8ea77fdd0aacef77865a0f54afa";
        assert_eq!(stand_hash(&[a.clone(), b.clone()]).unwrap(), erwartet);
        assert_eq!(stand_hash(&[b, a]).unwrap(), erwartet);
    }
}
