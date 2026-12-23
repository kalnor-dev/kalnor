//! Verbrauchsarchiv: importiert die Altdaten des frueheren Python-Dashboards
//! (`format_version` 2, minutengenaue Zeilen je Agent) in den Verbrauchsindex.
//!
//! Datenschutz: Gespeichert werden nur Zaehler je (Maschine, Agent, UTC-Tag,
//! Modell). Projektpfade, Branches und Effort-Angaben der Datei werden beim
//! Lesen verworfen und nie geschrieben.
//!
//! Semantik der Spalten (belegt in `ai/dashboard/collect.py` des Dashboards):
//! `input` ist bei allen Agenten die UNGECACHTE Eingabe (Codex: Eingabe minus
//! Cache, Claude: `input_tokens`, Kimi: `inputOther`), `cache_read` und
//! `cache_write` stehen daneben, `messages` ist die Anzahl Anfragen. Das
//! entspricht `inp`, `cr`, `cw`, `out` des Live-Index.
//!
//! Doppelzaehlung: Fuer die Maschine, auf der Kalnor laeuft, zaehlen
//! Archivzeilen von Claude und Codex nur an Tagen ohne Zeilen der jeweiligen
//! Live-Quelle im Index. Ueberlappende Tage bleiben als unvollstaendig markiert.

use std::collections::BTreeMap;
#[cfg(not(windows))]
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

#[cfg(not(windows))]
use rusqlite::params;
#[cfg(not(windows))]
use serde::Serialize;
use serde::de::IgnoredAny;

#[cfg(not(windows))]
use crate::extern_verbrauch::{ExternIndex, QUELLE_CLAUDE, QUELLE_CODEX};

/// Groesstes erlaubtes Archiv (Datei und Web-Upload).
pub const MAX_BYTES: u64 = 64 << 20;
/// Hoechste Zeilenzahl einer Archivdatei.
pub const MAX_ZEILEN: usize = 1_000_000;
/// Zahlen muessen kleiner sein als diese Grenze.
const ZAHLEN_GRENZE: f64 = 1e12;

const SPALTEN: [&str; 14] = [
    "ts",
    "agent",
    "project",
    "model",
    "branch",
    "effort",
    "sidechain",
    "input",
    "output",
    "cache_read",
    "cache_write",
    "cache_write_1h",
    "messages",
    "duration_minutes",
];

/// Zulaessige Agenten mit ihrem Backend-Namen im Bericht.
const AGENTEN: [&str; 3] = ["claude", "codex", "kimi"];

#[derive(serde::Deserialize)]
struct Roh {
    format_version: Option<u64>,
    maschine: Option<String>,
    host: Option<String>,
    spalten: Option<Vec<String>>,
    #[serde(default, deserialize_with = "zeilen_begrenzt")]
    zeilen: Option<Vec<RohZeile>>,
}

/// Liest `zeilen` und bricht ab, sobald mehr als `MAX_ZEILEN` kommen,
/// damit eine uebergrosse Liste nicht erst ganz im Speicher landet.
fn zeilen_begrenzt<'de, D>(d: D) -> Result<Option<Vec<RohZeile>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Besucher;
    impl<'de> serde::de::Visitor<'de> for Besucher {
        type Value = Option<Vec<RohZeile>>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("eine Liste von Zeilen")
        }
        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D2: serde::Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
            d.deserialize_seq(self)
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut aus = Vec::new();
            while let Some(zeile) = seq.next_element::<RohZeile>()? {
                if aus.len() == MAX_ZEILEN {
                    return Err(serde::de::Error::custom(ZU_VIELE));
                }
                aus.push(zeile);
            }
            Ok(Some(aus))
        }
    }
    d.deserialize_option(Besucher)
}

const ZU_VIELE: &str = "zu viele Zeilen";

/// Eine Rohzeile; Pfad, Branch und Effort werden ohne Kopie uebersprungen.
#[derive(serde::Deserialize)]
struct RohZeile(
    String,
    String,
    IgnoredAny,
    String,
    IgnoredAny,
    IgnoredAny,
    f64,
    f64,
    f64,
    f64,
    f64,
    f64,
    f64,
    f64,
);

/// Aggregierte Archivzeile je (Agent, Tag, Modell).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivZeile {
    /// Agentenname (`claude`, `codex` oder `kimi`).
    pub agent: &'static str,
    /// UTC-Tag im Format `YYYY-MM-DD`.
    pub day: String,
    /// Modellname (oder `"unknown"` bei leerem Wert).
    pub model: String,
    /// Ungecachte Eingabe-Tokens.
    pub inp: u64,
    /// Aus dem Cache gelesene Tokens.
    pub cr: u64,
    /// In den Cache geschriebene Tokens.
    pub cw: u64,
    /// Ausgabe-Tokens.
    pub out: u64,
    /// Anzahl der Nachrichten bzw. Anfragen.
    pub requests: u64,
}

/// Geprueftes und aggregiertes Archiv.
#[derive(Debug, Clone)]
pub struct Archiv {
    /// Validierter Maschinenname aus dem Archiv.
    pub machine: String,
    /// Kleingeschriebener Hostname der Quellmaschine.
    pub host: String,
    /// Anzahl der eingelesenen Rohzeilen.
    pub source_rows: u64,
    /// Aggregierte Tageszeilen je `(agent, day, model)`.
    pub rows: Vec<ArchivZeile>,
}

/// Anfragen je Agent.
#[cfg(not(windows))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AgentSumme {
    /// Summe der Anfragen dieses Agenten.
    pub requests: u64,
}

/// Ergebnis eines Imports (CLI `--json` und Web-Antwort).
#[cfg(not(windows))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportErgebnis {
    /// Name der importierten Maschine.
    pub machine: String,
    /// Hostname der importierten Maschine.
    pub host: String,
    /// Zeilen der Archivdatei.
    pub rows: u64,
    /// Gespeicherte Aggregatzeilen (je Agent, Tag und Modell).
    pub stored_rows: u64,
    /// Fruehester UTC-Tag im Archiv.
    pub from: String,
    /// Spaetester UTC-Tag im Archiv.
    pub to: String,
    /// Aufsummierte Anfragen je Agent.
    pub agents: BTreeMap<String, AgentSumme>,
}

/// Eine importierte Maschine.
#[cfg(not(windows))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArchivMaschine {
    /// Name der importierten Maschine.
    pub machine: String,
    /// Hostname der importierten Maschine.
    pub host: String,
    /// RFC-3339-Zeitstempel des letzten Imports.
    pub imported_at: String,
    /// Anzahl der Rohzeilen der zuletzt importierten Datei.
    pub rows: u64,
    /// Anzahl der gespeicherten Aggregatzeilen.
    pub stored_rows: u64,
    /// Fruehester UTC-Tag im Bestand dieser Maschine.
    pub from: String,
    /// Spaetester UTC-Tag im Bestand dieser Maschine.
    pub to: String,
    /// Aufsummierte Anfragen je Agent.
    pub agents: BTreeMap<String, AgentSumme>,
}

/// Archivzeilen je Maschine, Agent und Modell fuer den Bericht.
#[cfg(not(windows))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivGruppe {
    /// Name der Maschine.
    pub machine: String,
    /// Agentenname (`claude`, `codex`, `kimi`, ...).
    pub agent: &'static str,
    /// Modellname.
    pub model: String,
    /// Summe der Anfragen.
    pub anfragen: u64,
    /// Summe ungecachter Eingabe-Tokens.
    pub input_uncached: u64,
    /// Summe aus dem Cache gelesener Tokens.
    pub cache_read: u64,
    /// Summe in den Cache geschriebener Tokens.
    pub cache_write: u64,
    /// Summe der Ausgabe-Tokens.
    pub output: u64,
}

/// Archivanteile, die wegen nicht exakt aufloesbarer Ueberlappung fehlen koennen.
#[cfg(not(windows))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArchivUeberlappung {
    /// Anzahl eindeutiger Paare aus Agent und UTC-Tag im Berichtszeitraum.
    pub affected_agent_days: usize,
    /// Ohne Host wurden auch moeglicherweise fremde Archive konservativ gefiltert.
    pub local_host_known: bool,
}

#[cfg(not(windows))]
#[derive(Default)]
pub(crate) struct ArchivBericht {
    pub(crate) gruppen: Vec<ArchivGruppe>,
    pub(crate) monate: Vec<(String, ArchivGruppe)>,
    pub(crate) maschinen: Vec<(String, ArchivGruppe)>,
    pub(crate) ueberlappung: Option<ArchivUeberlappung>,
}

#[cfg(not(windows))]
struct GefalteteArchivGruppen {
    gruppen: Vec<(String, ArchivGruppe)>,
    ueberlappung: Option<ArchivUeberlappung>,
}

/// Maschinenname: `^[a-z0-9][a-z0-9._-]{0,63}$`.
#[must_use]
pub fn maschinenname_gueltig(name: &str) -> bool {
    let b = name.as_bytes();
    let zeichen = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    !b.is_empty()
        && b.len() <= 64
        && zeichen(b[0])
        && b.iter()
            .all(|c| zeichen(*c) || matches!(c, b'.' | b'_' | b'-'))
}

fn host_gueltig(host: &str) -> bool {
    host.len() <= 253
        && host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn normalisiere_lokalen_host(host: &str) -> Option<String> {
    (host_gueltig(host) && host.bytes().any(|c| c.is_ascii_alphanumeric()))
        .then(|| host.to_ascii_lowercase())
}

/// Hostname dieses Rechners (Kleinschreibung); `None`, wenn nicht ermittelbar.
#[must_use]
#[cfg(windows)]
pub fn lokaler_host() -> Option<String> {
    // Windows schreibt den aktiven Computernamen beim Start. Die Umgebung
    // ist pro Prozess aenderbar und taugt nicht fuer die Quellenabgrenzung.
    let wert = winsafe::HKEY::LOCAL_MACHINE
        .RegGetValue(
            Some(r"SYSTEM\CurrentControlSet\Control\ComputerName\ActiveComputerName"),
            Some("ComputerName"),
            winsafe::co::RRF::RT_REG_SZ,
        )
        .ok()?;
    if let winsafe::RegistryValue::Sz(name) = wert {
        normalisiere_lokalen_host(&name)
    } else {
        None
    }
}

/// Hostname dieses Rechners (Kleinschreibung); `None`, wenn nicht ermittelbar.
#[must_use]
#[cfg(not(windows))]
pub fn lokaler_host() -> Option<String> {
    let aus_datei = |pfad: &str| {
        std::fs::read_to_string(pfad)
            .ok()
            .and_then(|t| normalisiere_lokalen_host(t.trim()))
    };
    aus_datei("/proc/sys/kernel/hostname")
        .or_else(|| aus_datei("/etc/hostname"))
        .or_else(|| {
            std::env::var("HOSTNAME")
                .ok()
                .and_then(|t| normalisiere_lokalen_host(t.trim()))
        })
}

/// `YYYY-MM-DDTHH:MM` (UTC) streng pruefen; liefert den Tag.
fn tag_aus_minute(ts: &str) -> Option<&str> {
    let b = ts.as_bytes();
    if b.len() != 16 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' {
        return None;
    }
    let zahl = |von: usize, bis: usize| -> Option<u32> {
        let teil = &ts[von..bis];
        if teil.bytes().all(|c| c.is_ascii_digit()) {
            teil.parse().ok()
        } else {
            None
        }
    };
    let (jahr, monat, tag) = (zahl(0, 4)?, zahl(5, 7)?, zahl(8, 10)?);
    let (stunde, minute) = (zahl(11, 13)?, zahl(14, 16)?);
    let monat = time::Month::try_from(u8::try_from(monat).ok()?).ok()?;
    time::Date::from_calendar_date(i32::try_from(jahr).ok()?, monat, u8::try_from(tag).ok()?)
        .ok()?;
    (stunde < 24 && minute < 60).then(|| &ts[..10])
}

fn zaehler(wert: f64, spalte: &str, nr: usize) -> Result<u64, String> {
    if (0.0..ZAHLEN_GRENZE).contains(&wert) && wert.fract() == 0.0 {
        Ok(wert as u64)
    } else {
        Err(format!(
            "Zeile {nr}: Spalte {spalte} ist keine ganze Zahl zwischen 0 und 10^12"
        ))
    }
}

fn aggregiere_zeilen(zeilen: &[RohZeile]) -> Result<Vec<ArchivZeile>, String> {
    let mut summen: BTreeMap<(&'static str, String, String), [u64; 5]> = BTreeMap::new();
    for (i, z) in zeilen.iter().enumerate() {
        let nr = i + 1;
        let tag = tag_aus_minute(&z.0)
            .ok_or_else(|| format!("Zeile {nr}: ts muss das Format JJJJ-MM-TTThh:mm haben"))?;
        let agent = AGENTEN
            .iter()
            .copied()
            .find(|a| *a == z.1)
            .ok_or_else(|| format!("Zeile {nr}: agent muss claude, codex oder kimi sein"))?;
        if z.3.chars().count() > 200 || z.3.chars().any(char::is_control) {
            return Err(format!(
                "Zeile {nr}: model ist zu lang (höchstens 200 Zeichen) oder enthält Steuerzeichen"
            ));
        }
        zaehler(z.6, "sidechain", nr)?;
        let input = zaehler(z.7, "input", nr)?;
        let output = zaehler(z.8, "output", nr)?;
        let cache_read = zaehler(z.9, "cache_read", nr)?;
        let cache_write = zaehler(z.10, "cache_write", nr)?;
        zaehler(z.11, "cache_write_1h", nr)?;
        let messages = zaehler(z.12, "messages", nr)?;
        zaehler(z.13, "duration_minutes", nr)?;
        let modell = if z.3.is_empty() {
            "unknown"
        } else {
            z.3.as_str()
        };
        let eintrag = summen
            .entry((agent, tag.to_owned(), modell.to_owned()))
            .or_insert([0; 5]);
        for (summe, wert) in
            eintrag
                .iter_mut()
                .zip([input, cache_read, cache_write, output, messages])
        {
            // 10^12 mal 10^6 Zeilen bleibt unter i64::MAX; Pruefung gegen Fehler.
            *summe = summe
                .checked_add(wert)
                .filter(|s| i64::try_from(*s).is_ok())
                .ok_or_else(|| format!("Zeile {nr}: Summe läuft über"))?;
        }
    }
    Ok(summen
        .into_iter()
        .map(|((agent, day, model), w)| ArchivZeile {
            agent,
            day,
            model,
            inp: w[0],
            cr: w[1],
            cw: w[2],
            out: w[3],
            requests: w[4],
        })
        .collect())
}

/// Prueft eine Archivdatei an der Vertrauensgrenze und aggregiert sie.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn Dateigroesse, JSON-Syntax, Formatversion, Maschinenname, Host,
/// Spaltenkoepfe, Zeilenanzahl oder einzelne Feldwerte ungueltig sind oder Summen ueberlaufen.
pub fn pruefe(bytes: &[u8]) -> Result<Archiv, String> {
    if bytes.len() as u64 > MAX_BYTES {
        return Err("Archivdatei ist größer als 64 MiB".to_owned());
    }
    let roh: Roh = serde_json::from_slice(bytes).map_err(|fehler| {
        if fehler.to_string().starts_with(ZU_VIELE) {
            return format!("Archivdatei hat mehr als {MAX_ZEILEN} Zeilen");
        }
        let was = match fehler.classify() {
            serde_json::error::Category::Eof => "Datei ist abgeschnitten",
            serde_json::error::Category::Syntax => "kein gültiges JSON",
            _ => "Felder oder Zeilen haben nicht das erwartete Format",
        };
        format!(
            "Archivdatei ungültig: {was} (Zeile {}, Spalte {})",
            fehler.line(),
            fehler.column()
        )
    })?;
    if roh.format_version != Some(2) {
        return Err("Archivdatei ungültig: format_version muss 2 sein".to_owned());
    }
    let machine = roh.maschine.unwrap_or_default();
    if !maschinenname_gueltig(&machine) {
        return Err(
            "Archivdatei ungültig: maschine muss aus a-z, 0-9, ., _ und - bestehen (1 bis 64 Zeichen, Start mit Buchstabe oder Ziffer)"
                .to_owned(),
        );
    }
    let host = roh.host.unwrap_or_default().to_ascii_lowercase();
    if host.is_empty() {
        // Ohne Host laesst sich die eigene Maschine nicht erkennen, und
        // Archiv und Live-Erfassung wuerden doppelt zaehlen.
        return Err("Archivdatei ungültig: host fehlt".to_owned());
    }
    if !host_gueltig(&host) {
        return Err("Archivdatei ungültig: host enthält unzulässige Zeichen".to_owned());
    }
    if roh.spalten.as_deref() != Some(&SPALTEN.map(str::to_owned)[..]) {
        return Err(format!(
            "Archivdatei ungültig: spalten müssen genau {} lauten",
            SPALTEN.join(", ")
        ));
    }
    let zeilen = roh.zeilen.unwrap_or_default();
    if zeilen.is_empty() {
        return Err("Archivdatei enthält keine Zeilen".to_owned());
    }
    if zeilen.len() > MAX_ZEILEN {
        return Err(format!("Archivdatei hat mehr als {MAX_ZEILEN} Zeilen"));
    }
    let rows = aggregiere_zeilen(&zeilen)?;
    Ok(Archiv {
        machine,
        host,
        source_rows: zeilen.len() as u64,
        rows,
    })
}

/// Liest eine Archivdatei (nur regulaere Datei, hoechstens 64 MiB).
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn die Datei nicht sicher geoeffnet oder gelesen werden kann,
/// keine regulaere Datei ist oder `MAX_BYTES` ueberschreitet.
pub fn lies_datei(pfad: &Path) -> Result<Vec<u8>, String> {
    #[cfg(not(windows))]
    let datei = std::fs::File::open(pfad)
        .map_err(|e| format!("Archivdatei {} nicht lesbar: {e}", pfad.display()))?;
    #[cfg(windows)]
    let datei = {
        let pfad =
            std::path::absolute(pfad).map_err(|_| "Archivpfad nicht aufloesbar".to_owned())?;
        let (ordner, name) = pfad
            .parent()
            .zip(pfad.file_name())
            .ok_or("Archivpfad ist keine Datei")?;
        crate::wissen::windows::Wurzel::oeffnen(ordner)
            .and_then(|wurzel| wurzel.oeffne_datei(Path::new(name)))
            .map_err(|_| "Archivdatei ist keine sicher lesbare lokale NTFS-Datei".to_owned())?
    };
    let meta = datei.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("{} ist keine Datei", pfad.display()));
    }
    if meta.len() > MAX_BYTES {
        return Err("Archivdatei ist größer als 64 MiB".to_owned());
    }
    let mut puffer = Vec::new();
    puffer
        .try_reserve_exact(meta.len() as usize)
        .map_err(|_| "Nicht genug Speicher fuer die Archivdatei".to_owned())?;
    datei
        .take(MAX_BYTES + 1)
        .read_to_end(&mut puffer)
        .map_err(|e| format!("Archivdatei nicht lesbar: {e}"))?;
    if puffer.len() as u64 > MAX_BYTES {
        return Err("Archivdatei ist größer als 64 MiB".to_owned());
    }
    Ok(puffer)
}

/// Pruefen und in den Index am Pfad `index` uebernehmen (CLI und Web).
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn die Archivdatei ungueltig ist oder der SQLite-Index nicht
/// geoeffnet bzw. aktualisiert werden kann.
#[cfg(not(windows))]
pub fn importiere_bytes(index: &Path, bytes: &[u8]) -> Result<ImportErgebnis, String> {
    let archiv = pruefe(bytes)?;
    ExternIndex::oeffnen(index)?.archiv_ersetzen(&archiv)
}

pub(crate) fn backend_von(agent: &str) -> &'static str {
    match agent {
        "claude" => "claude",
        "codex" => "codex",
        "kimi" => "kimi",
        "agy" => "agy",
        "deepseek" => "deepseek",
        "local" => "local",
        _ => "claude",
    }
}

#[cfg(not(windows))]
impl ExternIndex {
    fn hat_tabelle(&self, name: &str) -> bool {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                [name],
                |r| r.get::<_, i64>(0),
            )
            .is_ok_and(|n| n > 0)
    }

    /// Ersetzt alle Archivzeilen dieser Maschine in einer Transaktion.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn Zeitstempelformatierung oder SQLite-Transaktion fehlschlagen.
    pub fn archiv_ersetzen(&mut self, archiv: &Archiv) -> Result<ImportErgebnis, String> {
        let jetzt = time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|e| e.to_string())?;
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM archive_rows WHERE machine=?1",
            [&archiv.machine],
        )
        .map_err(|e| e.to_string())?;
        {
            let mut ein = tx
                .prepare(
                    "INSERT INTO archive_rows(machine,agent,day,model,inp,cr,cw,out,requests)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                )
                .map_err(|e| e.to_string())?;
            for z in &archiv.rows {
                ein.execute(params![
                    archiv.machine,
                    z.agent,
                    z.day,
                    z.model,
                    z.inp as i64,
                    z.cr as i64,
                    z.cw as i64,
                    z.out as i64,
                    z.requests as i64
                ])
                .map_err(|e| e.to_string())?;
            }
        }
        tx.execute(
            "INSERT INTO archive_machines(machine,host,imported_at,source_rows) VALUES(?1,?2,?3,?4)
             ON CONFLICT(machine) DO UPDATE SET host=excluded.host,
               imported_at=excluded.imported_at, source_rows=excluded.source_rows",
            params![
                archiv.machine,
                archiv.host,
                jetzt,
                archiv.source_rows as i64
            ],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        self.archiv_liste()?
            .into_iter()
            .find(|m| m.machine == archiv.machine)
            .map(|m| ImportErgebnis {
                machine: m.machine,
                host: m.host,
                rows: m.rows,
                stored_rows: m.stored_rows,
                from: m.from,
                to: m.to,
                agents: m.agents,
            })
            .ok_or_else(|| "Archiv nicht gespeichert".to_owned())
    }

    /// Importierte Maschinen, alphabetisch.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn eine SQLite-Abfrage fehlschlaegt.
    pub fn archiv_liste(&self) -> Result<Vec<ArchivMaschine>, String> {
        if !self.hat_tabelle("archive_machines") || !self.hat_tabelle("archive_rows") {
            return Ok(Vec::new());
        }
        let mut karte: BTreeMap<String, ArchivMaschine> = BTreeMap::new();
        let mut stmt = self
            .conn
            .prepare(
                "SELECT machine, host, imported_at, source_rows FROM archive_machines ORDER BY machine",
            )
            .map_err(|e| e.to_string())?;
        let zeilen = stmt
            .query_map([], |r| {
                Ok(ArchivMaschine {
                    machine: r.get(0)?,
                    host: r.get(1)?,
                    imported_at: r.get(2)?,
                    rows: r.get::<_, i64>(3)?.max(0) as u64,
                    stored_rows: 0,
                    from: String::new(),
                    to: String::new(),
                    agents: BTreeMap::new(),
                })
            })
            .map_err(|e| e.to_string())?;
        for zeile in zeilen {
            let m = zeile.map_err(|e| e.to_string())?;
            karte.insert(m.machine.clone(), m);
        }
        let mut stmt = self
            .conn
            .prepare(
                "SELECT machine, agent, MIN(day), MAX(day), COUNT(*), SUM(requests)
                 FROM archive_rows GROUP BY machine, agent",
            )
            .map_err(|e| e.to_string())?;
        let zeilen = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for zeile in zeilen {
            let (machine, agent, von, bis, n, anfragen) = zeile.map_err(|e| e.to_string())?;
            let Some(m) = karte.get_mut(&machine) else {
                continue;
            };
            if m.from.is_empty() || von < m.from {
                m.from = von;
            }
            if bis > m.to {
                m.to = bis;
            }
            m.stored_rows += n.max(0) as u64;
            m.agents.insert(
                agent,
                AgentSumme {
                    requests: anfragen.max(0) as u64,
                },
            );
        }
        Ok(karte.into_values().collect())
    }

    /// Entfernt genau die Archivzeilen einer Maschine; liefert die Zahl der
    /// entfernten Aggregatzeilen (0 = Maschine unbekannt).
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn die SQLite-Transaktion fehlschlaegt.
    pub fn archiv_entfernen(&mut self, machine: &str) -> Result<u64, String> {
        if !self.hat_tabelle("archive_machines") {
            return Ok(0);
        }
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        let zeilen = tx
            .execute("DELETE FROM archive_rows WHERE machine=?1", [machine])
            .map_err(|e| e.to_string())?;
        let kopf = tx
            .execute("DELETE FROM archive_machines WHERE machine=?1", [machine])
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(if kopf == 0 { 0 } else { zeilen.max(1) as u64 })
    }

    /// Tage, fuer die die Live-Quelle Anfragen hat.
    fn live_tage(&self, quelle: &str) -> Result<std::collections::HashSet<String>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT day FROM requests WHERE source=?1")
            .map_err(|e| e.to_string())?;
        let tage: Result<std::collections::HashSet<String>, _> = stmt
            .query_map([quelle], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .collect();
        tage.map_err(|e| e.to_string())
    }

    /// Archivsummen ab dem UTC-Tag `ab_tag`. Fuer die Maschine, deren `host`
    /// `lokaler_host` entspricht, zaehlt ein Claude- oder Codex-Tag nur, wenn
    /// die Live-Quelle fuer diesen Tag nichts hat (Doppelzaehlung). Tage, die
    /// die Live-Erfassung nicht kennt, fuellt das Archiv; Kimi und fremde
    /// Maschinen zaehlen immer.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn eine SQLite-Abfrage fehlschlaegt.
    pub fn archiv_gruppen(
        &self,
        ab_tag: Option<&str>,
        lokaler_host: Option<&str>,
    ) -> Result<Vec<ArchivGruppe>, String> {
        Ok(self
            .archiv_gruppen_gefaltet(ab_tag, lokaler_host, false, false)?
            .gruppen
            .into_iter()
            .map(|(_, gruppe)| gruppe)
            .collect())
    }

    /// Wie `archiv_gruppen`, aber zusaetzlich je UTC-Monat (`YYYY-MM`);
    /// die Entdoppelung je Tag bleibt dieselbe.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn eine SQLite-Abfrage fehlschlaegt.
    pub fn archiv_gruppen_je_monat(
        &self,
        ab_tag: Option<&str>,
        lokaler_host: Option<&str>,
    ) -> Result<Vec<(String, ArchivGruppe)>, String> {
        self.archiv_gruppen_gefaltet(ab_tag, lokaler_host, true, false)
            .map(|ergebnis| ergebnis.gruppen)
    }

    /// Wie `archiv_gruppen`, aber je importierter/synchronisierter Maschine (`machine`).
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn eine SQLite-Abfrage fehlschlaegt.
    pub fn archiv_gruppen_je_maschine(
        &self,
        ab_tag: Option<&str>,
        lokaler_host: Option<&str>,
    ) -> Result<Vec<(String, ArchivGruppe)>, String> {
        self.archiv_gruppen_gefaltet(ab_tag, lokaler_host, false, true)
            .map(|ergebnis| ergebnis.gruppen)
    }

    pub(crate) fn archiv_bericht(
        &self,
        ab_tag: Option<&str>,
        lokaler_host: Option<&str>,
    ) -> Result<ArchivBericht, String> {
        let gefaltet = self.archiv_gruppen_gefaltet(ab_tag, lokaler_host, false, false)?;
        let monate = self
            .archiv_gruppen_gefaltet(ab_tag, lokaler_host, true, false)?
            .gruppen;
        let maschinen = self
            .archiv_gruppen_gefaltet(ab_tag, lokaler_host, false, true)?
            .gruppen;
        Ok(ArchivBericht {
            gruppen: gefaltet
                .gruppen
                .into_iter()
                .map(|(_, gruppe)| gruppe)
                .collect(),
            monate,
            maschinen,
            ueberlappung: gefaltet.ueberlappung,
        })
    }

    fn archiv_gruppen_gefaltet(
        &self,
        ab_tag: Option<&str>,
        lokaler_host: Option<&str>,
        monatlich: bool,
        je_maschine: bool,
    ) -> Result<GefalteteArchivGruppen, String> {
        if !self.hat_tabelle("archive_machines") || !self.hat_tabelle("archive_rows") {
            return Ok(GefalteteArchivGruppen {
                gruppen: Vec::new(),
                ueberlappung: None,
            });
        }
        let lokaler_host = lokaler_host.and_then(normalisiere_lokalen_host);
        let live_claude = self.live_tage(QUELLE_CLAUDE)?;
        let live_codex = self.live_tage(QUELLE_CODEX)?;
        let mut stmt = self
            .conn
            .prepare(
                "SELECT a.machine, a.agent, a.day, a.model, a.inp, a.cr, a.cw, a.out, a.requests, m.host
                 FROM archive_rows a JOIN archive_machines m ON m.machine = a.machine
                 WHERE a.day >= ?1",
            )
            .map_err(|e| e.to_string())?;
        let zeilen = stmt
            .query_map(params![ab_tag.unwrap_or("")], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    [
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, i64>(7)?,
                        r.get::<_, i64>(8)?,
                    ],
                    r.get::<_, String>(9)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut karte: BTreeMap<(String, String, &'static str, String), ArchivGruppe> =
            BTreeMap::new();
        let mut ueberlappende_tage = BTreeSet::new();
        for zeile in zeilen {
            let (machine, agent, day, model, w, host) = zeile.map_err(|e| e.to_string())?;
            let schluessel_prefix = if je_maschine {
                machine.clone()
            } else if monatlich {
                day.chars().take(7).collect()
            } else {
                String::new()
            };
            let agent = backend_von(&agent);
            let moeglicherweise_eigene = lokaler_host
                .as_deref()
                .is_none_or(|name| host.is_empty() || host.eq_ignore_ascii_case(name));
            let live = match agent {
                "claude" => Some(&live_claude),
                "codex" => Some(&live_codex),
                _ => None,
            };
            if moeglicherweise_eigene && live.is_some_and(|tage| tage.contains(&day)) {
                ueberlappende_tage.insert((agent, day));
                continue;
            }
            let g = karte
                .entry((schluessel_prefix, machine.clone(), agent, model.clone()))
                .or_insert(ArchivGruppe {
                    machine,
                    agent,
                    model,
                    anfragen: 0,
                    input_uncached: 0,
                    cache_read: 0,
                    cache_write: 0,
                    output: 0,
                });
            let z = |i: usize| w[i].max(0) as u64;
            g.input_uncached += z(0);
            g.cache_read += z(1);
            g.cache_write += z(2);
            g.output += z(3);
            g.anfragen += z(4);
        }
        let ueberlappung = (!ueberlappende_tage.is_empty()).then_some(ArchivUeberlappung {
            affected_agent_days: ueberlappende_tage.len(),
            local_host_known: lokaler_host.is_some(),
        });
        let gruppen = karte
            .into_iter()
            .map(|((prefix, ..), gruppe)| (prefix, gruppe))
            .collect();
        Ok(GefalteteArchivGruppen {
            gruppen,
            ueberlappung,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GEHEIM: &str = "GEHEIMES-PROJEKT";

    fn datei(zeilen: &str) -> String {
        format!(
            r#"{{"format_version":2,"maschine":"host-win","host":"Host-Win","profil":"desktop","erzeugt":"2026-11-12T00:00:00Z","granularitaet":"minute","hinweis":"x",
            "spalten":["ts","agent","project","model","branch","effort","sidechain","input","output","cache_read","cache_write","cache_write_1h","messages","duration_minutes"],
            "zeilen":[{zeilen}]}}"#
        )
    }

    fn zeile(ts: &str, agent: &str, modell: &str, w: [u64; 7]) -> String {
        format!(
            r#"["{ts}","{agent}","/home/{GEHEIM}","{modell}","{GEHEIM}-branch","high",{},{},{},{},{},{},{},{}]"#,
            w[0], w[1], w[2], w[3], w[4], w[5], w[6], 1
        )
    }

    fn beispiel() -> String {
        datei(
            &[
                // sidechain, input, output, cache_read, cache_write, cw1h, messages
                zeile(
                    "2026-10-01T10:00",
                    "claude",
                    "m1",
                    [0, 10, 5, 100, 20, 0, 2],
                ),
                zeile("2026-10-01T10:01", "claude", "m1", [1, 1, 1, 1, 1, 0, 1]),
                zeile("2026-10-02T23:59", "codex", "g1", [0, 7, 3, 70, 0, 0, 4]),
                zeile("2026-10-02T00:00", "kimi", "k3", [0, 2, 1, 9, 0, 0, 1]),
            ]
            .join(","),
        )
    }

    #[test]
    fn pruefe_aggregiert_je_agent_tag_modell_ohne_pfade() {
        let a = pruefe(beispiel().as_bytes()).unwrap();
        assert_eq!(
            (a.machine.as_str(), a.host.as_str(), a.source_rows),
            ("host-win", "host-win", 4)
        );
        assert_eq!(a.rows.len(), 3);
        let claude = a.rows.iter().find(|z| z.agent == "claude").unwrap();
        assert_eq!(
            (
                claude.inp,
                claude.out,
                claude.cr,
                claude.cw,
                claude.requests
            ),
            (11, 6, 101, 21, 3)
        );
        assert!(!format!("{a:?}").contains(GEHEIM));
    }

    #[test]
    fn validierung_lehnt_ab_mit_deutscher_meldung() {
        let ok = beispiel();
        let fehler = |s: String| pruefe(s.as_bytes()).unwrap_err();
        assert!(
            fehler(ok.replace("\"format_version\":2", "\"format_version\":1"))
                .contains("format_version")
        );
        assert!(fehler(ok.replace("host-win\",\"host", "Host Win\",\"host")).contains("maschine"));
        assert!(fehler(ok.replace("\"cache_write_1h\"", "\"cw1h\"")).contains("spalten"));
        assert!(fehler(ok.replace("\"claude\"", "\"gemini\"")).contains("agent"));
        assert!(fehler(ok.replace("2026-10-01T10:00", "2026-13-01T10:00")).contains("ts"));
        assert!(fehler(ok.replace("2026-10-01T10:00", "2026-10-01 10:00")).contains("ts"));
        let negativ = zeile("2026-10-01T10:00", "claude", "m", [0, 0, 0, 0, 0, 0, 1])
            .replace(",0,0,0,0,0,0,1,1]", ",0,-5,0,0,0,0,1,1]");
        assert!(fehler(datei(&negativ)).contains("input"));
        let gross = zeile(
            "2026-10-01T10:00",
            "claude",
            "m",
            [0, 1_000_000_000_000, 0, 0, 0, 0, 1],
        );
        assert!(fehler(datei(&gross)).contains("input"));
        let lang = zeile("2026-10-01T10:00", "claude", &"x".repeat(201), [0; 7]);
        assert!(fehler(datei(&lang)).contains("model"));
        assert!(fehler(datei("")).contains("keine Zeilen"));
        assert!(fehler("{".to_owned()).contains("Archivdatei ungültig"));
    }

    #[test]
    fn host_ist_pflicht_und_format_version_numerisch() {
        let ohne_host = beispiel().replace(r#""host":"Host-Win","#, "");
        assert!(
            pruefe(ohne_host.as_bytes())
                .unwrap_err()
                .contains("host fehlt")
        );
        let leer = beispiel().replace(r#""host":"Host-Win""#, r#""host":"""#);
        assert!(pruefe(leer.as_bytes()).unwrap_err().contains("host fehlt"));
        let baum = beispiel().replace(r#""format_version":2"#, r#""format_version":[0,0,0]"#);
        assert!(pruefe(baum.as_bytes()).is_err());
    }

    #[test]
    fn zeilenlimit_gilt() {
        let z = r#"["2026-10-01T10:00","claude",0,"m",0,0,0,0,0,0,0,0,0,0]"#.to_owned();
        let viele = vec![z; MAX_ZEILEN + 1].join(",");
        assert!(
            pruefe(datei(&viele).as_bytes())
                .unwrap_err()
                .contains("mehr als")
        );
    }

    #[test]
    fn maschinenname_regel() {
        assert!(maschinenname_gueltig("host-win"));
        assert!(maschinenname_gueltig("a"));
        assert!(maschinenname_gueltig(&"a".repeat(64)));
        assert!(!maschinenname_gueltig(&"a".repeat(65)));
        for schlecht in ["", "-a", ".a", "A", "a b", "a/b", "ä", "a\n"] {
            assert!(!maschinenname_gueltig(schlecht), "{schlecht:?}");
        }
    }

    #[test]
    fn lokaler_hostname_wird_validiert_und_kanonisiert() {
        assert_eq!(
            normalisiere_lokalen_host("PILOT-WIN"),
            Some("pilot-win".into())
        );
        assert!(normalisiere_lokalen_host(&"a".repeat(253)).is_some());
        assert!(normalisiere_lokalen_host(&"a".repeat(254)).is_none());
        for falsch in ["", "...", "host\n", " HOST ", "host/privat", "höst"] {
            assert!(normalisiere_lokalen_host(falsch).is_none());
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_host_ignoriert_manipulierte_umgebung() {
        const TEST: &str = "verbrauch_archiv::tests::windows_host_ignoriert_manipulierte_umgebung";
        const MARKER: &str = "KALNOR_USAGE_HOST_TEST_CHILD";
        if let Ok(erwartet) = std::env::var(MARKER) {
            assert!(
                lokaler_host().as_deref() == Some(erwartet.as_str()),
                "Windows host must be independent of the child environment"
            );
            return;
        }
        let echt = lokaler_host().expect("Windows active computer name required");
        let falsch = if echt == "spoofed-host-1" {
            "spoofed-host-2"
        } else {
            "spoofed-host-1"
        };
        let kind = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST])
            .env(MARKER, echt)
            .env("COMPUTERNAME", falsch)
            .env("HOSTNAME", falsch)
            .output()
            .unwrap();
        assert!(
            kind.status.success() && String::from_utf8_lossy(&kind.stdout).contains("1 passed")
        );
    }

    #[cfg(not(windows))]
    fn index() -> (tempfile::TempDir, ExternIndex) {
        let tmp = tempfile::tempdir().unwrap();
        let idx = ExternIndex::oeffnen(&tmp.path().join("d/idx.sqlite")).unwrap();
        (tmp, idx)
    }

    #[test]
    #[cfg(not(windows))]
    fn import_ist_idempotent_und_ersetzt_nur_diese_maschine() {
        let (_t, mut idx) = index();
        let a = pruefe(beispiel().as_bytes()).unwrap();
        let erst = idx.archiv_ersetzen(&a).unwrap();
        assert_eq!((erst.rows, erst.stored_rows), (4, 3));
        assert_eq!(
            (erst.from.as_str(), erst.to.as_str()),
            ("2026-10-01", "2026-10-02")
        );
        assert_eq!(erst.agents["claude"].requests, 3);
        let mut b = a.clone();
        b.machine = "andere".to_owned();
        idx.archiv_ersetzen(&b).unwrap();
        // zweimal derselbe Import: keine Doppelzaehlung
        idx.archiv_ersetzen(&a).unwrap();
        let g = idx.archiv_gruppen(None, None).unwrap();
        let summe = |m: &str| -> u64 {
            g.iter()
                .filter(|x| x.machine == m)
                .map(|x| x.anfragen)
                .sum()
        };
        assert_eq!((summe("host-win"), summe("andere")), (8, 8));
        // kleinere Datei ersetzt die alte vollstaendig
        let klein = pruefe(
            datei(&zeile(
                "2026-10-05T10:00",
                "claude",
                "m1",
                [0, 1, 1, 1, 1, 0, 1],
            ))
            .as_bytes(),
        )
        .unwrap();
        idx.archiv_ersetzen(&klein).unwrap();
        let liste = idx.archiv_liste().unwrap();
        assert_eq!(liste.len(), 2);
        let win = liste.iter().find(|m| m.machine == "host-win").unwrap();
        assert_eq!((win.stored_rows, win.from.as_str()), (1, "2026-10-05"));
        // entfernen trifft nur die eine Maschine
        assert_eq!(idx.archiv_entfernen("host-win").unwrap(), 1);
        assert_eq!(idx.archiv_entfernen("host-win").unwrap(), 0);
        let rest = idx.archiv_liste().unwrap();
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].machine, "andere");
    }

    #[cfg(not(windows))]
    fn live(idx: &ExternIndex, quelle: &str, key: &str, tag: &str) {
        idx.conn
            .execute(
                "INSERT INTO requests VALUES(?1,?2,'s',?3,'m',1,1,1,1,0)",
                params![quelle, key, tag],
            )
            .unwrap();
    }

    #[test]
    #[cfg(not(windows))]
    fn grenze_zum_live_index_gilt_nur_fuer_die_eigene_maschine() {
        let (_t, mut idx) = index();
        idx.archiv_ersetzen(&pruefe(beispiel().as_bytes()).unwrap())
            .unwrap();
        let tage = |g: &[ArchivGruppe], agent: &str| -> u64 {
            g.iter()
                .filter(|x| x.agent == agent)
                .map(|x| x.anfragen)
                .sum()
        };
        // ohne Live-Daten zaehlt alles, auch auf der eigenen Maschine
        let g = idx.archiv_gruppen(None, Some("host-win")).unwrap();
        assert_eq!(
            (tage(&g, "claude"), tage(&g, "codex"), tage(&g, "kimi")),
            (3, 4, 1)
        );
        // Live-Claude beginnt am 2026-10-02, Live-Codex am 2026-10-02
        live(&idx, QUELLE_CLAUDE, "r1", "2026-10-02");
        live(&idx, QUELLE_CODEX, "r2", "2026-10-02");
        let ArchivBericht {
            gruppen: eigene,
            ueberlappung: ueberlappt,
            ..
        } = idx.archiv_bericht(None, Some("HOST-WIN")).unwrap();
        // Claude-Archivtag 10-01 zaehlt; Codex-Tag 10-02 faellt weg; Kimi bleibt immer
        assert_eq!(
            (
                tage(&eigene, "claude"),
                tage(&eigene, "codex"),
                tage(&eigene, "kimi")
            ),
            (3, 0, 1)
        );
        assert_eq!(
            ueberlappt,
            Some(ArchivUeberlappung {
                affected_agent_days: 1,
                local_host_known: true,
            })
        );
        let fremd = idx.archiv_gruppen(None, Some("anderer-rechner")).unwrap();
        assert_eq!(
            (
                tage(&fremd, "claude"),
                tage(&fremd, "codex"),
                tage(&fremd, "kimi")
            ),
            (3, 4, 1)
        );
        // Ein frueher Live-Eintrag blendet keine Archivtage aus, fuer die
        // die Live-Erfassung nichts hat (Archiv-Claude liegt am 10-01)
        live(&idx, QUELLE_CLAUDE, "r0", "2026-09-01");
        let eigene = idx.archiv_gruppen(None, Some("host-win")).unwrap();
        assert_eq!(tage(&eigene, "claude"), 3);
        // Live hat den Archivtag selbst: dann zaehlt nur Live
        live(&idx, QUELLE_CLAUDE, "r3", "2026-10-01");
        let eigene = idx.archiv_gruppen(None, Some("host-win")).unwrap();
        assert_eq!(tage(&eigene, "claude"), 0);
        // Zeitraumfilter wirkt
        let ab = idx
            .archiv_gruppen(Some("2026-10-02"), Some("fremd"))
            .unwrap();
        assert_eq!((tage(&ab, "claude"), tage(&ab, "codex")), (0, 4));
    }

    #[test]
    #[cfg(not(windows))]
    fn teiltag_ist_unvollstaendig_auch_wenn_archiv_mehr_modelle_hat() {
        let (_t, mut idx) = index();
        let roh = [
            zeile("2026-09-30T10:00", "codex", "m", [0, 1, 1, 0, 0, 0, 1]),
            zeile("2026-10-01T10:00", "codex", "m", [0, 4, 4, 0, 0, 0, 4]),
            zeile("2026-10-01T11:00", "codex", "alt", [0, 3, 3, 0, 0, 0, 3]),
            zeile("2026-10-01T11:00", "kimi", "alt", [0, 3, 3, 0, 0, 0, 3]),
        ];
        let archiv = pruefe(datei(&roh.join(",")).as_bytes()).unwrap();
        idx.archiv_ersetzen(&archiv).unwrap();
        let mut fremd = archiv;
        fremd.machine = "fremd".into();
        fremd.host = "fremd".into();
        idx.archiv_ersetzen(&fremd).unwrap();
        live(&idx, QUELLE_CODEX, "ein-live-request", "2026-10-01");

        let filter = Some("2026-10-01");
        let ArchivBericht {
            gruppen,
            ueberlappung: status,
            ..
        } = idx.archiv_bericht(filter, Some("host-win")).unwrap();
        assert_eq!(status.unwrap().affected_agent_days, 1);
        assert_eq!(
            gruppen
                .iter()
                .filter(|g| g.agent == "codex")
                .map(|g| g.anfragen)
                .sum::<u64>(),
            7
        );
        let monate = idx
            .archiv_gruppen_je_monat(filter, Some("host-win"))
            .unwrap();
        assert_eq!(
            monate.into_iter().map(|(_, g)| g).collect::<Vec<_>>(),
            gruppen
        );
        for host in [None, Some("ungueltig/host")] {
            let ArchivBericht {
                gruppen,
                ueberlappung: status,
                ..
            } = idx.archiv_bericht(filter, host).unwrap();
            assert_eq!(
                status,
                Some(ArchivUeberlappung {
                    affected_agent_days: 1,
                    local_host_known: false
                })
            );
            assert!(gruppen.iter().all(|g| g.agent == "kimi"));
        }
        let status = idx
            .archiv_bericht(Some("2026-10-02"), None)
            .unwrap()
            .ueberlappung;
        assert!(status.is_none());
        assert_eq!(
            idx.archiv_liste()
                .unwrap()
                .iter()
                .map(|m| m.rows)
                .sum::<u64>(),
            8
        );
    }

    #[test]
    #[cfg(not(windows))]
    fn alter_index_ohne_archivtabellen_liefert_leer() {
        let tmp = tempfile::tempdir().unwrap();
        let pfad = tmp.path().join("alt.sqlite");
        {
            let conn = rusqlite::Connection::open(&pfad).unwrap();
            conn.execute_batch(
                "CREATE TABLE requests(source TEXT NOT NULL, key TEXT NOT NULL, session TEXT NOT NULL,
                   day TEXT NOT NULL, model TEXT NOT NULL, inp INTEGER NOT NULL, cr INTEGER NOT NULL,
                   cw INTEGER NOT NULL, out INTEGER NOT NULL, reas INTEGER NOT NULL,
                   PRIMARY KEY(source, key)) WITHOUT ROWID;",
            )
            .unwrap();
        }
        let lesend = ExternIndex::oeffnen_lesend(&pfad).unwrap().unwrap();
        assert!(lesend.archiv_liste().unwrap().is_empty());
        assert!(lesend.archiv_gruppen(None, None).unwrap().is_empty());
        // Normales Oeffnen legt die Tabellen an, Bestand bleibt.
        let mut idx = ExternIndex::oeffnen(&pfad).unwrap();
        idx.archiv_ersetzen(&pruefe(beispiel().as_bytes()).unwrap())
            .unwrap();
        assert_eq!(idx.archiv_liste().unwrap().len(), 1);
    }

    #[test]
    #[cfg(not(windows))]
    fn datenbank_enthaelt_keine_pfade() {
        let (tmp, mut idx) = index();
        idx.archiv_ersetzen(&pruefe(beispiel().as_bytes()).unwrap())
            .unwrap();
        drop(idx);
        for eintrag in std::fs::read_dir(tmp.path().join("d")).unwrap().flatten() {
            let inhalt = std::fs::read(eintrag.path()).unwrap();
            assert!(memchr::memmem::find(&inhalt, GEHEIM.as_bytes()).is_none());
            assert!(memchr::memmem::find(&inhalt, b"/home/").is_none());
        }
    }
}
