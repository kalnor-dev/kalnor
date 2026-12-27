//! Rate-Limit-Auswertung fuer den Claude-Adapter. Reine Funktionen, kein
//! automatischer Neustart.

/// Maximale Anzahl Versuche vor dem endgueltigen Abbruch.
pub const MAX_VERSUCHE: u32 = 3;

const RESET_ABSTAND_MS: u64 = 30_000;
const BASIS_WARTE_MS: u64 = 60_000;
const DECKEL_WARTE_MS: u64 = 3_600_000;

/// Zeitpunkt (Unix-Epoche in Millisekunden) des naechsten Versuchs.
///
/// Bekannter Reset: Reset plus 30 s. Sonst exponentiell ab 60 s mit Deckel
/// 1 h. `versuch` ist die Anzahl bereits erfolgter Versuche; nach
/// `MAX_VERSUCHE` Versuchen kommt keiner mehr (`None`).
pub fn naechster_versuch(reset_ms: Option<u64>, versuch: u32, jetzt_ms: u64) -> Option<u64> {
    if versuch >= MAX_VERSUCHE {
        return None;
    }
    if let Some(reset) = reset_ms {
        return reset.checked_add(RESET_ABSTAND_MS);
    }
    let faktor = 1_u64
        .checked_shl(versuch.saturating_sub(1))
        .unwrap_or(u64::MAX);
    let warte_ms = BASIS_WARTE_MS.saturating_mul(faktor).min(DECKEL_WARTE_MS);
    jetzt_ms.checked_add(warte_ms)
}

#[cfg(test)]
mod tests {
    use super::{MAX_VERSUCHE, naechster_versuch};

    #[test]
    fn bekannter_reset_erhaelt_dreissig_sekunden() {
        assert_eq!(
            naechster_versuch(Some(1_794_099_000_000), 1, 0),
            Some(1_794_099_030_000)
        );
    }

    #[test]
    fn unbekannter_reset_startet_bei_sechzig_sekunden() {
        assert_eq!(naechster_versuch(None, 1, 1_000), Some(61_000));
        assert_eq!(naechster_versuch(None, 2, 1_000), Some(121_000));
    }

    #[test]
    fn nach_maximalen_versuchen_kommt_keiner_mehr() {
        assert_eq!(naechster_versuch(Some(100), MAX_VERSUCHE, 0), None);
        assert_eq!(naechster_versuch(None, MAX_VERSUCHE, 0), None);
    }

    #[test]
    fn kein_versuch_ueberschreitet_den_deckel() {
        for versuch in 1..MAX_VERSUCHE {
            let zeitpunkt = naechster_versuch(None, versuch, 100_000).unwrap();
            assert!(zeitpunkt <= 100_000 + 3_600_000);
        }
    }
}
