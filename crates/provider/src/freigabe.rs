//! Freigabe je Aufruf: dateibasiertes Entscheidungsprotokoll zwischen dem
//! wartenden Lauf und beliebigen Entscheidern (Terminal, `kalnor approve`,
//! Arbeitsflaeche). Es gibt genau eine Kernfunktion zum Entscheiden:
//! [`entscheiden`]. Der Lauf selbst schreibt die Ledger-Ereignisse; die
//! Entscheider schreiben nur eine Entscheidungsdatei, die der erste Entscheider
//! atomar gewinnt.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use kalnor_protocol::{FreigabeEntscheidung, RunId};

use crate::fehler::ProviderFehler;

/// Frist, nach der eine offene Freigabe als abgelehnt gilt (10 Minuten).
pub const FRIST_STANDARD: Duration = Duration::from_secs(600);

const PRAEFIX: &str = "apr_";
const HEX_LAENGE: usize = 16;

/// Bidirektionale Steuerzeichen koennen die dargestellte Reihenfolge verfaelschen.
#[must_use]
pub fn ist_bidi(zeichen: char) -> bool {
    matches!(zeichen, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Serialisiert `wert` als JSON-Zeile fuer die Terminalausgabe in CLI und Freigabe-Dialogen.
///
/// `serde_json` maskiert C0-Steuerzeichen (auch ESC und BEL) als `\u00XX`, laesst aber
/// DEL, C1 (U+0080..U+009F, darunter CSI U+009B) und Bidi-Overrides unmaskiert. Diese
/// werden hier ebenfalls als `\uXXXX` geschrieben; das gelesene JSON bleibt identisch,
/// nur die Bytes auf dem Terminal sind harmlos. Steuerzeichen koennen im JSON nur
/// innerhalb von Zeichenketten vorkommen, die Struktur bleibt gueltig.
///
/// # Errors
/// Gibt einen Serialisierungsfehler weiter, damit keine unvollstaendige Ausgabe erscheint.
pub fn json_zeile<T: serde::Serialize + ?Sized>(wert: &T) -> Result<String, serde_json::Error> {
    let text = serde_json::to_string(wert)?;
    let rest_steuer =
        |c: char| c.is_control() || ist_bidi(c) || matches!(c, '\u{2028}' | '\u{2029}');
    if !text.chars().any(rest_steuer) {
        return Ok(text);
    }
    let mut aus = String::with_capacity(text.len() + 16);
    for c in text.chars() {
        if rest_steuer(c) {
            aus.push_str(&format!("\\u{:04x}", c as u32));
        } else {
            aus.push(c);
        }
    }
    Ok(aus)
}

/// Wie eine Freigabe eingeholt wird.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreigabeModus {
    /// Abfrage im Terminal (stdin ist ein TTY); extern entscheidbar bleibt es ebenfalls.
    Terminal,
    /// Nur extern (`kalnor approve`, Arbeitsflaeche).
    Extern,
    /// Kein Entscheider erreichbar: sofort abgelehnt.
    Ablehnen,
}

/// Fehler von [`entscheiden`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FreigabeFehler {
    /// Die Freigabe-ID hat nicht das Format `apr_` plus 16 Hex-Zeichen.
    UngueltigeId,
    /// Der Entscheider ist nicht `terminal`, `cli`, `web` oder `timeout`.
    UngueltigerEntscheider,
    /// Zu dieser Lauf-ID und Freigabe-ID gibt es keine offene Anfrage.
    Unbekannt,
    /// Die Freigabe wurde bereits entschieden.
    SchonEntschieden,
    /// Die Frist der Freigabe ist abgelaufen; sie gilt als abgelehnt.
    Abgelaufen,
    /// Dateifehler.
    Io(String),
}

impl std::fmt::Display for FreigabeFehler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UngueltigeId => f.write_str("ungültige Freigabe-ID"),
            Self::UngueltigerEntscheider => f.write_str("ungültiger Entscheider"),
            Self::Unbekannt => f.write_str("keine offene Freigabe mit dieser ID"),
            Self::SchonEntschieden => f.write_str("Freigabe wurde bereits entschieden"),
            Self::Abgelaufen => f.write_str("Frist der Freigabe ist abgelaufen"),
            Self::Io(text) => write!(f, "Freigabe-Datei: {text}"),
        }
    }
}

impl std::error::Error for FreigabeFehler {}

/// Prueft das Format einer Freigabe-ID, bevor sie in einen Dateinamen fliesst.
#[must_use]
pub fn id_gueltig(wert: &str) -> bool {
    wert.strip_prefix(PRAEFIX).is_some_and(|hex| {
        hex.len() == HEX_LAENGE
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Erzeugt eine neue Freigabe-ID aus `/dev/urandom`.
///
/// # Errors
///
/// Liefert `ProviderFehler`, wenn `/dev/urandom` nicht geoeffnet oder gelesen
/// werden kann.
pub fn neue_id() -> Result<String, ProviderFehler> {
    let mut datei = File::open("/dev/urandom")?;
    let mut bytes = [0_u8; HEX_LAENGE / 2];
    datei.read_exact(&mut bytes)?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{PRAEFIX}{hex}"))
}

/// Verzeichnis der Freigaben eines Laufs.
#[must_use]
pub fn verzeichnis(daten: &Path, run_id: &RunId) -> PathBuf {
    daten.join("approvals").join(run_id.as_str())
}

/// Aktuelle Zeit in Millisekunden seit der Unix-Epoche.
#[must_use]
pub fn jetzt_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Legt die Anfrage an (der Lauf ruft das vor dem Warten auf). `ablauf_ms` ist
/// die Unix-Zeit in Millisekunden, ab der die Freigabe als abgelehnt gilt.
///
/// # Errors
///
/// Liefert `FreigabeFehler::UngueltigeId` fuer ungueltige IDs oder
/// `FreigabeFehler::Io`, wenn Verzeichnis oder Request-Datei nicht angelegt
/// werden koennen.
pub fn anfrage_ablegen(
    daten: &Path,
    run_id: &RunId,
    approval_id: &str,
    ablauf_ms: u64,
) -> Result<(), FreigabeFehler> {
    if !id_gueltig(approval_id) {
        return Err(FreigabeFehler::UngueltigeId);
    }
    let ordner = verzeichnis(daten, run_id);
    let io = |f: std::io::Error| FreigabeFehler::Io(f.to_string());
    fs::create_dir_all(&ordner).map_err(io)?;
    for pfad in [ordner.parent().unwrap_or(&ordner), ordner.as_path()] {
        let _ = fs::set_permissions(pfad, fs::Permissions::from_mode(0o700));
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(ordner.join(format!("{approval_id}.request")))
        .and_then(|mut f| {
            f.write_all(
                serde_json::json!({"expires_at_ms": ablauf_ms})
                    .to_string()
                    .as_bytes(),
            )
        })
        .map_err(io)?;
    Ok(())
}

/// Entscheidet eine offene Freigabe. Gemeinsame Kernfunktion von Terminal,
/// `kalnor approve` und Arbeitsflaeche; der erste Entscheider gewinnt.
///
/// # Errors
///
/// Liefert `FreigabeFehler::UngueltigeId`, `FreigabeFehler::UngueltigerEntscheider`,
/// `FreigabeFehler::Unbekannt`, `FreigabeFehler::Abgelaufen`,
/// `FreigabeFehler::SchonEntschieden` oder `FreigabeFehler::Io`.
pub fn entscheiden(
    daten: &Path,
    run_id: &RunId,
    approval_id: &str,
    entscheidung: FreigabeEntscheidung,
    von: &str,
) -> Result<(), FreigabeFehler> {
    if !id_gueltig(approval_id) {
        return Err(FreigabeFehler::UngueltigeId);
    }
    if !["terminal", "cli", "web", "timeout"].contains(&von) {
        return Err(FreigabeFehler::UngueltigerEntscheider);
    }
    let ordner = verzeichnis(daten, run_id);
    let anfrage = ordner.join(format!("{approval_id}.request"));
    if !anfrage.is_file() {
        return Err(FreigabeFehler::Unbekannt);
    }
    let io = |f: std::io::Error| FreigabeFehler::Io(f.to_string());
    // Nach Ablauf zaehlt nur noch die Ablehnung durch die Frist selbst.
    let ablauf = fs::read_to_string(&anfrage)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|w| w["expires_at_ms"].as_u64());
    if von != "timeout" && ablauf.is_some_and(|a| jetzt_ms() >= a) {
        return Err(FreigabeFehler::Abgelaufen);
    }
    let ziel = ordner.join(format!("{approval_id}.decision"));
    let inhalt = serde_json::json!({"decision": entscheidung, "decided_by": von, "decided_at_ms": jetzt_ms()}).to_string();
    // Erst vollstaendig in eine eindeutige Temp-Datei schreiben (Zufallsname,
    // `create_new`), dann atomar per Hardlink veroeffentlichen: der Leser sieht
    // nie eine halbe Datei, der erste Entscheider gewinnt, und zwei
    // Entscheidungen im selben Prozess teilen sich nie einen Inode.
    let mut zufall = [0_u8; 8];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut zufall))
        .map_err(io)?;
    let hex: String = zufall.iter().map(|b| format!("{b:02x}")).collect();
    let temp = ordner.join(format!("{approval_id}.{hex}.tmp"));
    let mut datei = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(io)?;
    datei.write_all(inhalt.as_bytes()).map_err(io)?;
    datei.sync_all().map_err(io)?;
    drop(datei);
    let ergebnis = fs::hard_link(&temp, &ziel);
    let _ = fs::remove_file(&temp);
    match ergebnis {
        Ok(()) => Ok(()),
        Err(f) if f.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(FreigabeFehler::SchonEntschieden)
        }
        Err(f) => Err(io(f)),
    }
}

/// Liest die Entscheidung, falls schon getroffen: Entscheidung und Entscheider.
#[must_use]
pub fn entscheidung_lesen(
    daten: &Path,
    run_id: &RunId,
    approval_id: &str,
) -> Option<(FreigabeEntscheidung, String)> {
    entscheidung_lesen_mit_zeit(daten, run_id, approval_id).map(|(e, v, _)| (e, v))
}

/// Wie [`entscheidung_lesen`], zusaetzlich mit dem Zeitstempel der Entscheidung (Unix-ms).
#[must_use]
pub fn entscheidung_lesen_mit_zeit(
    daten: &Path,
    run_id: &RunId,
    approval_id: &str,
) -> Option<(FreigabeEntscheidung, String, u64)> {
    if !id_gueltig(approval_id) {
        return None;
    }
    let text =
        fs::read_to_string(verzeichnis(daten, run_id).join(format!("{approval_id}.decision")))
            .ok()?;
    let wert: serde_json::Value = serde_json::from_str(&text).ok()?;
    let entscheidung = serde_json::from_value(wert.get("decision")?.clone()).ok()?;
    let von = wert.get("decided_by")?.as_str()?.to_owned();
    let zeit = wert.get("decided_at_ms")?.as_u64()?;
    Some((entscheidung, von, zeit))
}

/// Wartet auf die Entscheidung einer abgelegten Anfrage. Zuerst die Frist, dann
/// die Entscheidung: nach Ablauf lehnt die Frist selbst ab (ein gleichzeitiger
/// Entscheider davor gewinnt), und eine Entscheidung mit Zeitstempel nach Ablauf
/// zaehlt nicht. `zwischen` laeuft in jeder Runde (Warten, Terminal, Laufzeitgrenze)
/// und kann das Warten mit einem Fehler beenden; Abbruch beendet es mit
/// `Abgebrochen`.
///
/// # Errors
///
/// Liefert `ProviderFehler::Abgebrochen` bei gesetztem Abbruchsignal oder den
/// Fehler der `zwischen`-Pruefung.
pub fn abwarten(
    daten: &Path,
    run_id: &RunId,
    approval_id: &str,
    ablauf_ms: u64,
    abbruch: &kalnor_runner::Abbruch,
    zwischen: &mut dyn FnMut() -> Result<(), ProviderFehler>,
) -> Result<(FreigabeEntscheidung, String), ProviderFehler> {
    loop {
        if jetzt_ms() >= ablauf_ms {
            let _ = entscheiden(
                daten,
                run_id,
                approval_id,
                FreigabeEntscheidung::Deny,
                "timeout",
            );
        }
        if let Some((e, v, zeit)) = entscheidung_lesen_mit_zeit(daten, run_id, approval_id) {
            return Ok(if v != "timeout" && zeit >= ablauf_ms {
                (FreigabeEntscheidung::Deny, "timeout".to_owned())
            } else {
                (e, v)
            });
        }
        if abbruch.ist_gesetzt() {
            return Err(ProviderFehler::Abgebrochen);
        }
        zwischen()?;
    }
}

/// Raeumt die Freigaben eines Laufs auf (nach Laufende).
pub fn aufraeumen(daten: &Path, run_id: &RunId) {
    let _ = fs::remove_dir_all(verzeichnis(daten, run_id));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lauf() -> RunId {
        RunId::parse("run_11111111111111111111111111111111").unwrap()
    }

    #[test]
    fn nach_ablauf_zaehlt_keine_entscheidung_mehr() {
        let ort = tempfile::tempdir().unwrap();
        let id = neue_id().unwrap();
        anfrage_ablegen(ort.path(), &lauf(), &id, jetzt_ms() + 150).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        for e in [FreigabeEntscheidung::Allow, FreigabeEntscheidung::Deny] {
            assert_eq!(
                entscheiden(ort.path(), &lauf(), &id, e, "web"),
                Err(FreigabeFehler::Abgelaufen)
            );
        }
        assert!(entscheidung_lesen(ort.path(), &lauf(), &id).is_none());
        // Die Frist selbst darf ablehnen.
        entscheiden(
            ort.path(),
            &lauf(),
            &id,
            FreigabeEntscheidung::Deny,
            "timeout",
        )
        .unwrap();
        let (e, v, t) = entscheidung_lesen_mit_zeit(ort.path(), &lauf(), &id).unwrap();
        assert_eq!((e, v.as_str()), (FreigabeEntscheidung::Deny, "timeout"));
        assert!(t > 0);
    }

    #[test]
    fn id_format() {
        assert!(id_gueltig("apr_0123456789abcdef"));
        for schlecht in [
            "",
            "apr_",
            "apr_../etc/passwd",
            "apr_0123456789ABCDEF",
            "x_0123456789abcdef",
            "apr_0123456789abcde",
        ] {
            assert!(!id_gueltig(schlecht), "{schlecht}");
        }
        assert!(id_gueltig(&neue_id().unwrap()));
    }

    #[test]
    fn parallele_entscheidungen_der_erste_gilt() {
        let ort = tempfile::tempdir().unwrap();
        for runde in 0..40 {
            let id = neue_id().unwrap();
            let lauf = lauf();
            anfrage_ablegen(ort.path(), &lauf, &id, jetzt_ms() + 60_000).unwrap();
            let ergebnisse: Vec<_> = std::thread::scope(|s| {
                let hs: Vec<_> = [FreigabeEntscheidung::Allow, FreigabeEntscheidung::Deny]
                    .into_iter()
                    .map(|e| {
                        let (p, l, i) = (ort.path(), &lauf, &id);
                        s.spawn(move || (e, entscheiden(p, l, i, e, "web")))
                    })
                    .collect();
                hs.into_iter().map(|h| h.join().unwrap()).collect()
            });
            let gewinner: Vec<_> = ergebnisse.iter().filter(|(_, r)| r.is_ok()).collect();
            assert_eq!(gewinner.len(), 1, "runde {runde}: genau ein Gewinner");
            assert!(
                ergebnisse
                    .iter()
                    .any(|(_, r)| *r == Err(FreigabeFehler::SchonEntschieden))
            );
            // Gespeichert (und bei jedem Lesen gleich) ist die Entscheidung des Gewinners.
            for _ in 0..3 {
                assert_eq!(
                    entscheidung_lesen(ort.path(), &lauf, &id).unwrap().0,
                    gewinner[0].0
                );
            }
        }
    }

    #[test]
    fn erster_entscheider_gewinnt_und_unbekannte_werden_abgelehnt() {
        let ort = tempfile::tempdir().unwrap();
        let id = neue_id().unwrap();
        assert_eq!(
            entscheiden(ort.path(), &lauf(), &id, FreigabeEntscheidung::Allow, "cli"),
            Err(FreigabeFehler::Unbekannt)
        );
        anfrage_ablegen(ort.path(), &lauf(), &id, jetzt_ms() + 60_000).unwrap();
        assert!(entscheidung_lesen(ort.path(), &lauf(), &id).is_none());
        assert_eq!(
            entscheiden(
                ort.path(),
                &lauf(),
                &id,
                FreigabeEntscheidung::Allow,
                "boese"
            ),
            Err(FreigabeFehler::UngueltigerEntscheider)
        );
        entscheiden(ort.path(), &lauf(), &id, FreigabeEntscheidung::Deny, "web").unwrap();
        assert_eq!(
            entscheiden(ort.path(), &lauf(), &id, FreigabeEntscheidung::Allow, "cli"),
            Err(FreigabeFehler::SchonEntschieden)
        );
        assert_eq!(
            entscheidung_lesen(ort.path(), &lauf(), &id),
            Some((FreigabeEntscheidung::Deny, "web".to_owned()))
        );
        // Andere Lauf-ID kennt die Freigabe nicht.
        let anderer = RunId::parse("run_22222222222222222222222222222222").unwrap();
        assert_eq!(
            entscheiden(
                ort.path(),
                &anderer,
                &id,
                FreigabeEntscheidung::Allow,
                "cli"
            ),
            Err(FreigabeFehler::Unbekannt)
        );
    }
}
