//! EZB-Referenzkurse fuer die Anzeige von Geldbetraegen (`docs/web.md`, "Anzeigewaehrung").
//!
//! Der SERVER holt `eurofxref-daily.xml` hoechstens alle 12 Stunden (Timeout 5 s, Groessengrenze,
//! keine Cookies, keine Nutzerdaten, keine Weiterleitungen) und legt Kurs und Datum als Cache im
//! Datenordner ab. Der Browser ruft nie einen fremden Server auf. Gespeicherte Kosten bleiben USD;
//! umgerechnet wird nur die Anzeige. Ohne Netz gilt der letzte Cache, ohne Cache gibt es keinen Kurs.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Standard-URL des täglichen EZB-Referenzkurs-Feeds (`eurofxref-daily.xml`).
pub const EZB_URL: &str = "https://www.ecb.europa.eu/stats/eurofxref/eurofxref-daily.xml";
/// Nur fuer Tests und Offline-Betrieb: ersetzt die Quelle (z. B. ein lokaler Fake-Server).
pub const URL_ENV: &str = "KALNOR_EZB_URL";
const CACHE_DATEI: &str = "waehrung-ezb.v1.json";
/// Hoechstens ein Abruf je 12 Stunden bei Erfolg.
pub const MAX_ALTER_S: u64 = 12 * 3600;
/// Nach einem Fehler fruehestens nach einer Stunde erneut versuchen (nur im Speicher).
const NEUVERSUCH_S: u64 = 3600;
const MAX_BYTES: u64 = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);

/// Referenzkurse: `raten[W]` = Einheiten der Waehrung W je 1 EUR.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Kurse {
    /// Kursdatum der EZB (JJJJ-MM-TT).
    pub datum: String,
    /// Wechselkurse je 1 EUR, indiziert nach dreistelligem ISO-Währungscode.
    pub raten: BTreeMap<String, f64>,
    /// Unix-Sekunden des erfolgreichen Abrufs.
    pub geholt_at: u64,
}

impl Kurse {
    /// EUR je 1 USD.
    pub fn usd_eur(&self) -> Option<f64> {
        self.raten.get("USD").filter(|r| **r > 0.0).map(|r| 1.0 / r)
    }
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let muster = format!("{name}=");
    let mut ab = 0;
    while let Some(p) = tag[ab..].find(&muster) {
        let start = ab + p;
        let davor_ok = start == 0 || tag.as_bytes()[start - 1].is_ascii_whitespace();
        let rest = &tag[start + muster.len()..];
        let quote = rest.chars().next()?;
        if davor_ok && (quote == '\'' || quote == '"') {
            let inhalt = &rest[1..];
            return inhalt.find(quote).map(|e| &inhalt[..e]);
        }
        ab = start + muster.len();
    }
    None
}

fn datum_gueltig(t: &str) -> bool {
    let b = t.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

/// Liest das EZB-XML (`<Cube time='..'><Cube currency='USD' rate='..'/>..`). Ohne Datum, ohne
/// brauchbaren Kurs oder mit mehr als 100 Eintraegen ist die Antwort ungueltig.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn Datum oder Kurse fehlen, ungültig formatiert sind
/// oder mehr als 100 Kurseinträge enthalten sind.
pub fn ezb_parsen(xml: &str) -> Result<(String, BTreeMap<String, f64>), &'static str> {
    let mut datum: Option<String> = None;
    let mut raten = BTreeMap::new();
    for teil in xml.split('<').skip(1) {
        let Some(tag) = teil.strip_prefix("Cube") else {
            continue;
        };
        let tag = tag.split('>').next().unwrap_or("");
        if let Some(t) = attr(tag, "time") {
            if !datum_gueltig(t) {
                return Err("Invalid exchange rate date");
            }
            if datum.is_none() {
                datum = Some(t.to_owned());
            }
        }
        if let (Some(w), Some(r)) = (attr(tag, "currency"), attr(tag, "rate")) {
            let rate: f64 = r.parse().map_err(|_| "Invalid exchange rate")?;
            let name_ok = w.len() == 3 && w.bytes().all(|c| c.is_ascii_uppercase());
            if !name_ok || !rate.is_finite() || rate <= 0.0 {
                return Err("Invalid exchange rate");
            }
            raten.insert(w.to_owned(), rate);
        }
    }
    if raten.is_empty() || raten.len() > 100 {
        return Err("No exchange rates");
    }
    Ok((datum.ok_or("Missing exchange rate date")?, raten))
}

/// Echter Abruf: GET, 5 s Gesamt-Timeout, keine Weiterleitung, kein Cookie-Speicher, Antwort
/// hoechstens 256 KiB.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn die Quelle nicht erreichbar ist, keinen Status 200
/// liefert, die Antwort zu groß, nicht lesbar oder kein gültiges UTF-8 ist.
pub fn holen_http(url: &str) -> Result<String, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(TIMEOUT))
        .max_redirects(0)
        .build()
        .into();
    let mut antwort = agent
        .get(url)
        .call()
        .map_err(|_| "Exchange rate source unreachable".to_owned())?;
    if antwort.status().as_u16() != 200 {
        return Err("Exchange rate source did not return HTTP 200".to_owned());
    }
    let mut bytes = Vec::new();
    antwort
        .body_mut()
        .as_reader()
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read exchange rate response".to_owned())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("Exchange rate response too large".to_owned());
    }
    String::from_utf8(bytes).map_err(|_| "Exchange rate response is not valid UTF-8".to_owned())
}

fn cache_lesen(daten: &Path) -> Option<Kurse> {
    let text = std::fs::read_to_string(daten.join(CACHE_DATEI)).ok()?;
    let k: Kurse = serde_json::from_str(&text).ok()?;
    (datum_gueltig(&k.datum) && k.usd_eur().is_some()).then_some(k)
}

fn cache_schreiben(daten: &Path, k: &Kurse) {
    if let Ok(text) = serde_json::to_vec_pretty(k) {
        let _ = std::fs::create_dir_all(daten);
        let _ = kalnor_security::fs_atomic::atomic_write(&daten.join(CACHE_DATEI), &text);
    }
}

/// Letzter Fehlversuch je Datenordner (nur Speicher), gegen Dauerbeschuss bei Netzausfall.
static FEHLVERSUCH: Mutex<BTreeMap<PathBuf, u64>> = Mutex::new(BTreeMap::new());

/// Aktuelle Kurse: frischer Cache (unter 12 h) ohne Abruf, sonst ein Abruf ueber `hole`; bei
/// Fehler der letzte Cache (auch alt), ohne Cache `None`. Aufrufe sind serialisiert.
pub fn kurse_mit(
    daten: &Path,
    jetzt: u64,
    hole: impl FnOnce() -> Result<String, String>,
) -> Option<Kurse> {
    let mut sperre = FEHLVERSUCH.lock().unwrap_or_else(|e| e.into_inner());
    let cache = cache_lesen(daten);
    if let Some(c) = &cache
        && jetzt.saturating_sub(c.geholt_at) < MAX_ALTER_S
    {
        return cache;
    }
    if let Some(t) = sperre.get(daten)
        && jetzt.saturating_sub(*t) < NEUVERSUCH_S
    {
        return cache;
    }
    match hole().and_then(|xml| ezb_parsen(&xml).map_err(str::to_owned)) {
        Ok((datum, raten)) => {
            let k = Kurse {
                datum,
                raten,
                geholt_at: jetzt,
            };
            if k.usd_eur().is_none() {
                sperre.insert(daten.to_path_buf(), jetzt);
                return cache;
            }
            cache_schreiben(daten, &k);
            sperre.remove(daten);
            Some(k)
        }
        Err(_) => {
            sperre.insert(daten.to_path_buf(), jetzt);
            cache
        }
    }
}

/// Wie `kurse_mit` mit dem echten Abruf (URL aus `KALNOR_EZB_URL`, sonst die EZB).
pub fn kurse(daten: &Path) -> Option<Kurse> {
    let jetzt = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let url = std::env::var(URL_ENV)
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| EZB_URL.to_owned());
    kurse_mit(daten, jetzt, || holen_http(&url))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const XML: &str = include_str!("../tests/fixtures/eurofxref-daily.xml");

    #[test]
    fn parser_liest_datum_und_kurse() {
        let (datum, raten) = ezb_parsen(XML).expect("parsen");
        assert_eq!(datum, "2026-11-21");
        assert_eq!(raten["USD"], 1.1632);
        assert_eq!(raten["CNY"], 8.2744);
        assert!(raten.len() >= 5);
        let k = Kurse {
            datum,
            raten,
            geholt_at: 0,
        };
        assert!((k.usd_eur().unwrap() - 1.0 / 1.1632).abs() < 1e-12);
    }

    #[test]
    fn parser_lehnt_ungueltiges_ab() {
        assert!(ezb_parsen("").is_err());
        assert!(ezb_parsen("<Cube time='x'><Cube currency='USD' rate='1.1'/>").is_err());
        assert!(ezb_parsen("<Cube time='2026-11-21'><Cube currency='USD' rate='0'/>").is_err());
        assert!(ezb_parsen("<Cube time='2026-11-21'><Cube currency='USD' rate='abc'/>").is_err());
        assert!(ezb_parsen("<Cube time='2026-11-21'>").is_err());
        assert!(ezb_parsen("<Cube currency='USD' rate='1.1'/>").is_err());
    }

    #[test]
    fn cache_verhalten_zwoelf_stunden_fehler_und_neustart() {
        let t = tempfile::tempdir().unwrap();
        let aufrufe = Cell::new(0);
        let ok = || {
            aufrufe.set(aufrufe.get() + 1);
            Ok(XML.to_owned())
        };
        // Erster Abruf schreibt den Cache.
        let k = kurse_mit(t.path(), 1_000, ok).expect("Kurs");
        assert_eq!(k.datum, "2026-11-21");
        assert_eq!(aufrufe.get(), 1);
        // Innerhalb von 12 h: kein Abruf.
        let _ = kurse_mit(t.path(), 1_000 + MAX_ALTER_S - 1, || {
            aufrufe.set(aufrufe.get() + 1);
            Err("darf nicht".to_owned())
        })
        .expect("Cache");
        assert_eq!(aufrufe.get(), 1);
        // Nach 12 h mit Fehler: alter Cache bleibt, Neuversuch erst nach einer Stunde.
        let spaet = 1_000 + MAX_ALTER_S + 5;
        let alt = kurse_mit(t.path(), spaet, || {
            aufrufe.set(aufrufe.get() + 1);
            Err("Netz".to_owned())
        })
        .expect("Cache trotz Fehler");
        assert_eq!(alt.geholt_at, 1_000);
        assert_eq!(aufrufe.get(), 2);
        let _ = kurse_mit(t.path(), spaet + 60, || {
            aufrufe.set(aufrufe.get() + 1);
            Ok(XML.to_owned())
        });
        assert_eq!(aufrufe.get(), 2, "kein Abruf innerhalb der Sperrzeit");
        // Danach klappt der Abruf, der Cache bekommt den neuen Zeitpunkt (ueberlebt Neustart: Datei).
        let neu = kurse_mit(t.path(), spaet + NEUVERSUCH_S, || {
            aufrufe.set(aufrufe.get() + 1);
            Ok(XML.to_owned())
        })
        .expect("neu");
        assert_eq!(neu.geholt_at, spaet + NEUVERSUCH_S);
        assert_eq!(cache_lesen(t.path()).unwrap(), neu);
    }

    #[test]
    fn ohne_netz_und_ohne_cache_gibt_es_keinen_kurs() {
        let t = tempfile::tempdir().unwrap();
        assert!(kurse_mit(t.path(), 5, || Err("Netz".to_owned())).is_none());
        // Muell als Antwort zaehlt als Fehler und schreibt keinen Cache.
        let t2 = tempfile::tempdir().unwrap();
        assert!(kurse_mit(t2.path(), 5, || Ok("<html/>".to_owned())).is_none());
        assert!(!t2.path().join(CACHE_DATEI).exists());
    }
}
