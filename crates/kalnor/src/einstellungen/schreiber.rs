//! Schreiber der Einstellungen (Assistent P3): der einzige Weg, `local-servers.json` zu aendern.
//!
//! `aendern` sperrt (`flock`, 5 s), holt offene Transaktionen nach, liest den Stand, baut das
//! Ergebnis aus einer Absicht oder einem abgelegten Plan, prueft es, sichert vorher und nachher,
//! schreibt atomar (Temp-Datei, `fsync`, `rename`; das `rename` ist der Commit-Punkt) und haengt
//! eine Zeile an den Verlauf. Ein Absturz an jeder Stelle bleibt wiederherstellbar: der
//! Transaktionseintrag liegt vor dem Schreiben auf der Platte und wird beim naechsten Zugriff
//! ausgewertet. Verlauf, Sicherungen und Transaktionen enthalten Namen und Hashes, nie Werte aus
//! Umgebungsvariablen oder Schluessel; die Erlaubtliste kennt keine Datei, die welche tragen koennte.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use kalnor_protocol::kanonisch::sha256_hex;
use serde_json::{Value, json};

use super::plan::{self, Plan};
use crate::fehler::Fehler;
use crate::konfig;
use crate::lokal::{self, Server};

/// Dateien, die der Schreiber ueberhaupt anfasst (L2). Keine davon kann Schluessel tragen.
pub const ERLAUBT: [&str; 1] = [lokal::DATEI];
/// Wie viele Aenderungen zurueckgenommen werden koennen (E11).
pub const SICHERUNGEN: usize = 20;
const SPERRFRIST: Duration = Duration::from_secs(5);

/// Debug-Haken fuer Tests: `fehler:PUNKT` bricht dort mit einem Fehler ab, `absturz:PUNKT` beendet
/// den Prozess ohne Aufraeumen. Punkte: `backup`, `pending`, `temp` (vor dem Commit-Punkt),
/// `rename`, `verlauf`, `aufraeumen` (danach). Im Release-Build ohne Wirkung.
pub const HAKEN_ENV: &str = "KALNOR_SCHREIBER_HAKEN";
/// Debug-Haken: Sperrfrist in Millisekunden (Tests). Im Release-Build ohne Wirkung.
pub const FRIST_ENV: &str = "KALNOR_SCHREIBER_FRIST_MS";

// ---------------------------------------------------------------------------
// Fehler

/// Feste Fehlerkategorien (englisch, E18).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kat {
    /// Die Konfigurationsdatei wurde seit der Vorschau veraendert.
    ConfigChanged,
    /// Eine andere Schreiboperation haelt bereits die Sperre.
    LockBusy,
    /// Die angefragte Plankennung ist unbekannt.
    PlanUnknown,
    /// Der Plan ist abgelaufen.
    PlanExpired,
    /// Die Plan-Pruefsumme stimmt nicht mit dem gespeicherten Plan ueberein.
    PlanMismatch,
    /// Die Konfigurationsdatei ist inhaltlich ungueltig.
    ConfigInvalid,
    /// Die Konfigurationsdatei ist ein Symlink.
    ConfigSymlink,
    /// Der Konfigurationsordner erfuellt die Sicherheitsanforderungen nicht.
    ConfigUnsafe,
    /// Eine Aenderung verletzt eine Invariante oder Fachregel.
    RuleViolation,
    /// Die Sicherung vor dem Schreiben ist fehlgeschlagen.
    BackupFailed,
    /// Das Schreiben oder Aufraeumen der Transaktion ist fehlgeschlagen.
    WriteFailed,
    /// Die Serverliste muss erst per `adopt`-Plan angelegt werden.
    StartlistNeeded,
    /// Die Serverliste ist per Umgebungsvariable ueberschrieben.
    ConfigOverridden,
    /// Die zugehoerige Sicherung wurde bereits entfernt.
    BackupPruned,
    /// Die geplante Aenderung wuerde nichts veraendern.
    NothingToChange,
    /// Die angefragte Aenderungskennung ist nicht im Verlauf.
    ChangeUnknown,
    /// Ein Server mit diesem Namen existiert bereits.
    ServerExists,
    /// Der angefragte Server ist nicht eingetragen.
    ServerUnknown,
    /// Die Eingabe ist ungueltig.
    InputInvalid,
}

impl Kat {
    /// Stabiler Name fuer JSON und Audit.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ConfigChanged => "config_changed",
            Self::LockBusy => "lock_busy",
            Self::PlanUnknown => "plan_unknown",
            Self::PlanExpired => "plan_expired",
            Self::PlanMismatch => "plan_mismatch",
            Self::ConfigInvalid => "config_invalid",
            Self::ConfigSymlink => "config_symlink",
            Self::ConfigUnsafe => "config_unsafe",
            Self::RuleViolation => "rule_violation",
            Self::BackupFailed => "backup_failed",
            Self::WriteFailed => "write_failed",
            Self::StartlistNeeded => "startlist_needed",
            Self::ConfigOverridden => "config_overridden",
            Self::BackupPruned => "backup_pruned",
            Self::NothingToChange => "nothing_to_change",
            Self::ChangeUnknown => "change_unknown",
            Self::ServerExists => "server_exists",
            Self::ServerUnknown => "server_unknown",
            Self::InputInvalid => "input_invalid",
        }
    }

    /// HTTP-Status der Web-Antwort.
    #[must_use]
    pub const fn http(self) -> u16 {
        match self {
            Self::ConfigChanged
            | Self::LockBusy
            | Self::PlanMismatch
            | Self::ConfigSymlink
            | Self::ConfigUnsafe
            | Self::StartlistNeeded
            | Self::ConfigOverridden
            | Self::NothingToChange
            | Self::ServerExists => 409,
            Self::PlanUnknown | Self::ChangeUnknown | Self::ServerUnknown => 404,
            Self::PlanExpired | Self::BackupPruned => 410,
            Self::ConfigInvalid | Self::InputInvalid => 400,
            Self::RuleViolation | Self::BackupFailed | Self::WriteFailed => 500,
        }
    }

    /// Exitcode der CLI (`docs/cli.md`): 5 Sperre belegt, 6 Stand seit der Vorschau geaendert.
    #[must_use]
    pub const fn exit(self) -> i32 {
        match self {
            Self::ConfigChanged => 6,
            Self::LockBusy => 5,
            Self::StartlistNeeded
            | Self::ServerExists
            | Self::ServerUnknown
            | Self::InputInvalid => 2,
            _ => 1,
        }
    }

    /// Fester Kurztext ohne Pfade und Freitext.
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Self::ConfigChanged => "Die Einstellungen haben sich seit der Vorschau geändert.",
            Self::LockBusy => "Gerade speichert ein anderer Vorgang.",
            Self::PlanUnknown => "Dieser Vorschlag ist nicht mehr vorhanden.",
            Self::PlanExpired => "Der Vorschlag ist abgelaufen. Bitte neu ansehen.",
            Self::PlanMismatch => "Der Vorschlag passt nicht zur Anzeige.",
            Self::ConfigInvalid => "Die Konfiguration ist ungültig. Details in der CLI.",
            Self::ConfigSymlink => "Die Datei ist ein Verweis und wird nicht ersetzt.",
            Self::ConfigUnsafe => "Der Konfigurationsordner ist nicht sicher.",
            Self::RuleViolation => "Der Vorschlag verletzt eine Regel und wurde verworfen.",
            Self::BackupFailed => "Sicherung fehlgeschlagen, nichts geändert.",
            Self::WriteFailed => "Speichern fehlgeschlagen, nichts geändert.",
            Self::StartlistNeeded => {
                "Die Serverliste wird erst angelegt. Bitte die Vorschau ansehen."
            }
            Self::ConfigOverridden => {
                "Die Serverliste ist per Umgebungsvariable ersetzt und wird nicht geändert."
            }
            Self::BackupPruned => "Diese Änderung ist nicht mehr zurücknehmbar.",
            Self::NothingToChange => "Es gibt nichts zu ändern.",
            Self::ChangeUnknown => "Diese Änderung ist nicht im Verlauf.",
            Self::ServerExists => "Ein Server mit diesem Namen existiert bereits.",
            Self::ServerUnknown => "Server nicht in der Konfiguration.",
            Self::InputInvalid => "Eingabe ungültig.",
        }
    }
}

/// Fehler des Schreibers: feste Kategorie, Volltext nur fuer CLI und Audit.
#[derive(Debug)]
pub struct SchreibFehler {
    /// Stabile Fehlerkategorie.
    pub kat: Kat,
    /// Volltext (kann Pfade nennen); nie in Web-Antworten.
    pub detail: String,
    /// Urspruenglicher Fehler, wenn der Aufrufer ihn mit eigener Kategorie liefert.
    pub quelle: Option<Box<Fehler>>,
}

impl std::fmt::Display for SchreibFehler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.detail.is_empty() {
            write!(f, "{}", self.kat.text())
        } else {
            write!(f, "{} ({})", self.kat.text(), self.detail)
        }
    }
}

impl std::error::Error for SchreibFehler {}

impl From<SchreibFehler> for Fehler {
    fn from(f: SchreibFehler) -> Self {
        if let Some(quelle) = f.quelle {
            return *quelle;
        }
        if f.kat == Kat::InputInvalid {
            return Fehler::Llama(crate::llama::Kategorie::KonfigUngueltig, f.detail);
        }
        Fehler::Schreiben(f)
    }
}

pub(crate) fn fehler(kat: Kat, detail: impl Into<String>) -> SchreibFehler {
    SchreibFehler {
        kat,
        detail: detail.into(),
        quelle: None,
    }
}

fn io_fehler(kat: Kat, was: &str, f: &std::io::Error) -> SchreibFehler {
    fehler(kat, format!("{was}: {f}"))
}

// ---------------------------------------------------------------------------
// Herkunft, Absicht, Ergebnis

static HERKUNFT: AtomicU8 = AtomicU8::new(0);

/// Merkt, dass dieser Prozess die Arbeitsflaeche ist; Verlaufszeilen tragen dann `web`.
pub fn herkunft_web() {
    HERKUNFT.store(1, Ordering::Relaxed);
}

fn herkunft() -> &'static str {
    if HERKUNFT.load(Ordering::Relaxed) == 1 {
        "web"
    } else {
        "cli"
    }
}

/// Eine Aenderung an der Serverliste. Aufrufer uebergeben immer die Absicht, nie eine fertige
/// Liste: Lesen, Aendern und Schreiben laufen so unter derselben Sperre.
pub enum Absicht<'a> {
    /// Ein abgelegter Plan (nach Vorschau). `plan_sha256` bindet die Anfrage an die Anzeige.
    Plan {
        /// Kennung des abgelegten Plans.
        plan_id: String,
        /// Optional erwartete SHA-256-Pruefsumme des Plans.
        plan_sha256: Option<String>,
    },
    /// Einen Server hinzufuegen; er entsteht unter der Sperre aus dem gespeicherten Stand.
    #[allow(clippy::type_complexity)]
    ServerHinzu {
        /// Konstruktor, der den Server aus dem aktuellen Stand erzeugt.
        bauen: Box<dyn FnOnce(&[Server]) -> Result<Server, Fehler> + 'a>,
        /// Ob ein gleichnamiger Server ersetzt werden darf.
        ersetzen: bool,
    },
    /// Einen Server austragen.
    ServerWeg {
        /// Name des zu entfernenden Servers.
        name: String,
    },
}

/// Ergebnis eines erfolgreichen Schreibens (auch bei fehlgeschlagener Nachbereitung).
#[derive(Debug)]
pub struct Uebernommen {
    /// Zugewiesene Aenderungskennung (`c-...`), leer bei `keine_aenderung`.
    pub change_id: String,
    /// Art der Aenderung (`adopt`, `optimize`, `undo`, `direct`).
    pub kind: String,
    /// Betroffene Felder als `server` oder `server.feld.pfad`; ohne Werte.
    pub felder: Vec<String>,
    /// Die Aenderung ist uebernommen, der Verlaufseintrag kommt beim naechsten Zugriff.
    pub followup_failed: bool,
    /// Ob ein bestehender Server durch `ServerHinzu` ersetzt wurde.
    pub ersetzt: bool,
    /// Der hinzugefuegte oder ersetzte Server bei `ServerHinzu`.
    pub server: Option<Server>,
    /// Das Ergebnis haette die Datei nicht veraendert: nichts geschrieben, kein Verlauf,
    /// `change_id` leer.
    pub keine_aenderung: bool,
}

// ---------------------------------------------------------------------------
// Pfade und Dateihilfen

fn einstellungen(daten: &Path) -> PathBuf {
    daten.join("settings")
}

/// Legt eine Plan-Datei atomar ab (0600).
pub(crate) fn plan_schreiben(pfad: &Path, bytes: &[u8]) -> std::io::Result<()> {
    atomar_schreiben(pfad, bytes)
}

pub(crate) fn plaene_ordner(daten: &Path) -> PathBuf {
    einstellungen(daten).join("plans")
}

pub(crate) fn sicherungen_ordner(daten: &Path) -> PathBuf {
    einstellungen(daten).join("backups")
}

fn transaktionen_ordner(daten: &Path) -> PathBuf {
    einstellungen(daten).join("pending")
}

fn verlauf_datei(daten: &Path) -> PathBuf {
    einstellungen(daten).join("history.jsonl")
}

/// Legt den Ordner (und fehlende Eltern) mit 0700 an und sichert jeden neuen Eintrag durch
/// `fsync` des Elternordners.
pub(crate) fn ordner_anlegen(pfad: &Path) -> std::io::Result<()> {
    let mut fehlend: Vec<&Path> = pfad
        .ancestors()
        .take_while(|p| !p.as_os_str().is_empty() && !p.exists())
        .collect();
    fehlend.reverse();
    for ordner in fehlend {
        match fs::DirBuilder::new().mode(0o700).create(ordner) {
            Ok(()) => {}
            Err(f) if f.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(f) => return Err(f),
        }
        if let Some(eltern) = ordner.parent().filter(|p| !p.as_os_str().is_empty()) {
            ordner_sync(eltern)?;
        }
    }
    Ok(())
}

fn zufall() -> String {
    kalnor_security::crypto::random_hex(8).unwrap_or_else(|_| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!("{:x}{:x}", std::process::id(), nanos)
    })
}

/// Neue Datei (`create_new`, 0600), geschrieben und auf Platte gesichert.
fn neu_schreiben(pfad: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut datei = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(pfad)?;
    datei.write_all(bytes)?;
    datei.sync_all()
}

/// Atomares Schreiben einer Datei im Daten- oder Konfigordner: Temp-Datei mit Zufallsnamen im
/// selben Ordner, `fsync`, `rename`, `fsync` des Ordners.
fn atomar_schreiben(pfad: &Path, bytes: &[u8]) -> std::io::Result<()> {
    kalnor_security::fs_atomic::atomic_write(pfad, bytes)
}

fn ordner_sync(ordner: &Path) -> std::io::Result<()> {
    File::open(ordner)?.sync_all()
}

fn haken(punkt: &str) -> Result<(), SchreibFehler> {
    if !cfg!(debug_assertions) {
        return Ok(());
    }
    let Ok(wert) = std::env::var(HAKEN_ENV) else {
        return Ok(());
    };
    if wert == format!("absturz:{punkt}") {
        std::process::exit(86);
    }
    if wert == format!("fehler:{punkt}") {
        return Err(fehler(Kat::WriteFailed, format!("Testhaken {punkt}")));
    }
    Ok(())
}

/// Debug-Haken `fremd:vorrename`: aendert die Datei kurz vor dem Commit-Punkt wie ein
/// Fremdprozess (Test fuer die erneute Hash-Pruefung). Im Release-Build ohne Wirkung.
fn fremd_haken(ziel: &Path) {
    if cfg!(debug_assertions)
        && std::env::var(HAKEN_ENV).is_ok_and(|w| w == "fremd:vorrename")
        && let Ok(mut f) = OpenOptions::new().append(true).open(ziel)
    {
        let _ = f.write_all(b" ");
    }
}

pub(crate) fn jetzt() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) fn rfc3339(sekunden: u64) -> String {
    use time::format_description::well_known::Rfc3339;
    i64::try_from(sekunden)
        .ok()
        .and_then(|s| time::OffsetDateTime::from_unix_timestamp(s).ok())
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned())
}

// ---------------------------------------------------------------------------
// Ziel, Sperre, Stand

/// Pfade der Umgebung: Datenordner und Konfigordner.
pub(crate) fn ordner() -> Result<(PathBuf, PathBuf), SchreibFehler> {
    let daten = konfig::daten_verzeichnis().map_err(|f| fehler(Kat::WriteFailed, f.to_string()))?;
    let konfig = konfig::konfig_verzeichnis()
        .ok_or_else(|| fehler(Kat::WriteFailed, "kein Konfigurationsverzeichnis"))?;
    Ok((daten, konfig))
}

/// Prueft das Ziel (Schritt 2): Erlaubtliste, kein Verweis, Konfigordner gehoert dem Anwender
/// und ist nicht fuer alle schreibbar, keine Ersetzung per Umgebungsvariable.
pub(crate) fn ziel_pruefen(konfig_ordner: &Path) -> Result<(), SchreibFehler> {
    debug_assert!(ERLAUBT.contains(&lokal::DATEI));
    if std::env::var(kalnor_provider::profil::LOKAL_BASE_URL_VARIABLE).is_ok_and(|w| !w.is_empty())
    {
        return Err(fehler(
            Kat::ConfigOverridden,
            "KALNOR_LOCAL_BASE_URL gesetzt",
        ));
    }
    if let Ok(meta) = fs::metadata(konfig_ordner) {
        let meine = rustix::process::geteuid().as_raw();
        if meta.uid() != meine {
            return Err(fehler(
                Kat::ConfigUnsafe,
                "Konfigurationsordner gehört nicht dir",
            ));
        }
        if meta.mode() & 0o002 != 0 {
            return Err(fehler(
                Kat::ConfigUnsafe,
                "Konfigurationsordner ist für alle schreibbar",
            ));
        }
    }
    let ziel = konfig_ordner.join(lokal::DATEI);
    if fs::symlink_metadata(&ziel).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(fehler(
            Kat::ConfigSymlink,
            "local-servers.json ist ein Verweis",
        ));
    }
    Ok(())
}

/// Exklusive Sperre auf `local-servers.json.lock`; endet mit dem Verwerfen.
pub(crate) struct Sperre(#[allow(dead_code)] File);

pub(crate) fn sperren(konfig_ordner: &Path) -> Result<Sperre, SchreibFehler> {
    ordner_anlegen(konfig_ordner)
        .map_err(|f| io_fehler(Kat::WriteFailed, "Konfigurationsordner", &f))?;
    let pfad = konfig_ordner.join(format!("{}.lock", lokal::DATEI));
    let datei = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
        .open(&pfad)
        .map_err(|f| io_fehler(Kat::WriteFailed, "Sperrdatei", &f))?;
    let frist = if cfg!(debug_assertions) {
        std::env::var(FRIST_ENV)
            .ok()
            .and_then(|w| w.parse::<u64>().ok())
            .map_or(SPERRFRIST, Duration::from_millis)
    } else {
        SPERRFRIST
    };
    let ende = Instant::now() + frist;
    loop {
        match rustix::fs::flock(&datei, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(Sperre(datei)),
            Err(rustix::io::Errno::WOULDBLOCK) => {
                if Instant::now() >= ende {
                    return Err(fehler(Kat::LockBusy, "Sperre nach 5 s nicht erhalten"));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(f) => {
                return Err(io_fehler(
                    Kat::WriteFailed,
                    "Sperre",
                    &std::io::Error::from(f),
                ));
            }
        }
    }
}

/// Gelesener Stand der Datei.
pub struct Stand {
    /// Rohe Dateibytes, `None`, wenn die Datei fehlt.
    pub bytes: Option<Vec<u8>>,
    /// SHA-256-Pruefsumme der rohen Bytes, `None`, wenn die Datei fehlt.
    pub sha: Option<String>,
    /// `Ok(None)`: Datei fehlt. `Err`: Datei vorhanden, aber ungueltig (Volltext).
    pub server: Result<Option<Vec<Server>>, String>,
}

pub(crate) fn lies_stand(konfig_ordner: &Path) -> Result<Stand, SchreibFehler> {
    let pfad = konfig_ordner.join(lokal::DATEI);
    match fs::read(&pfad) {
        Ok(bytes) => {
            let server = std::str::from_utf8(&bytes)
                .map_err(|_| format!("{}: kein UTF-8", lokal::DATEI))
                .and_then(lokal::parsen)
                .map(Some);
            Ok(Stand {
                sha: Some(sha256_hex(&bytes)),
                bytes: Some(bytes),
                server,
            })
        }
        Err(f) if f.kind() == std::io::ErrorKind::NotFound => Ok(Stand {
            bytes: None,
            sha: None,
            server: Ok(None),
        }),
        Err(f) => Err(io_fehler(Kat::WriteFailed, "Lesen", &f)),
    }
}

fn lies_sha(konfig_ordner: &Path) -> Option<String> {
    fs::read(konfig_ordner.join(lokal::DATEI))
        .ok()
        .map(|b| sha256_hex(&b))
}

// ---------------------------------------------------------------------------
// Verlauf

/// Alle Zeilen von `history.jsonl`, aelteste zuerst; unlesbare Zeilen werden uebersprungen.
#[must_use]
pub fn verlauf_lesen(daten: &Path) -> Vec<Value> {
    fs::read_to_string(verlauf_datei(daten))
        .unwrap_or_default()
        .lines()
        .filter_map(|z| serde_json::from_str::<Value>(z).ok())
        .filter(|z| z.get("change_id").and_then(Value::as_str).is_some())
        .collect()
}

fn verlauf_anhaengen(daten: &Path, zeile: &Value) -> std::io::Result<()> {
    ordner_anlegen(&einstellungen(daten))?;
    let mut datei = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(verlauf_datei(daten))?;
    let mut text = serde_json::to_string(zeile).map_err(std::io::Error::other)?;
    text.push('\n');
    datei.write_all(text.as_bytes())?;
    datei.sync_all()
}

fn id_nummer(name: &str) -> Option<u64> {
    let rest = name.strip_prefix("c-")?;
    let ziffern: String = rest.chars().take_while(char::is_ascii_digit).collect();
    ziffern.parse().ok()
}

fn naechste_change_id(daten: &Path, verlauf: &[Value]) -> String {
    let mut hoechste = verlauf
        .iter()
        .filter_map(|z| z["change_id"].as_str().and_then(id_nummer))
        .max()
        .unwrap_or(0);
    for ordner in [sicherungen_ordner(daten), transaktionen_ordner(daten)] {
        for eintrag in fs::read_dir(ordner).into_iter().flatten().flatten() {
            if let Some(n) = eintrag.file_name().to_str().and_then(id_nummer) {
                hoechste = hoechste.max(n);
            }
        }
    }
    format!("c-{:04}", hoechste + 1)
}

/// Revision nach `schemas/revision.schema.json`: zaehlt nur Schreibvorgaenge ueber Kalnor.
/// Fehlt die Datei, beginnt die Zaehlung bei 0; ein vorhandener Stand ohne eigene Revision
/// gilt als Revision 1. Der CAS laeuft ueber `previous_sha256`, nicht ueber die Zahl.
pub(crate) fn aktuelle_revision(verlauf: &[Value], vorhanden: bool) -> u64 {
    if !vorhanden {
        return 0;
    }
    verlauf
        .last()
        .filter(|z| !z["revision"]["new_sha256"].is_null())
        .and_then(|z| z["revision"]["new_revision"].as_u64())
        .unwrap_or(1)
        .max(1)
}

/// Hat sich die Datei seit dem letzten Verlaufseintrag ausserhalb von Kalnor geaendert?
pub(crate) fn fremd_geaendert(verlauf: &[Value], aktuell: Option<&str>) -> bool {
    verlauf
        .last()
        .is_some_and(|z| z["revision"]["new_sha256"].as_str() != aktuell)
}

fn revision_dokument(verlauf: &[Value], vorher: Option<&str>, nachher: Option<&str>) -> Value {
    let erwartet = aktuelle_revision(verlauf, vorher.is_some());
    json!({
        "schema_version": 0, "entity": "config_file", "entity_id": lokal::DATEI,
        "expected_revision": erwartet, "new_revision": erwartet + 1,
        "previous_sha256": vorher, "new_sha256": nachher,
    })
}

// ---------------------------------------------------------------------------
// Wiederanlauf (4.4)

fn transaktionen_offen(daten: &Path) -> bool {
    fs::read_dir(transaktionen_ordner(daten))
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().ends_with(".json"))
}

/// Holt offene Transaktionen nach. Muss unter der Sperre laufen.
pub(crate) fn wiederanlauf(daten: &Path, konfig_ordner: &Path) -> Result<(), SchreibFehler> {
    let ordner = transaktionen_ordner(daten);
    let mut dateien: Vec<PathBuf> = fs::read_dir(&ordner)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    dateien.sort();
    let aktuell = lies_sha(konfig_ordner);
    for datei in dateien {
        let text = fs::read_to_string(&datei).unwrap_or_default();
        let Ok(mut zeile) = serde_json::from_str::<Value>(&text) else {
            // Unlesbar: nichts davon ist wiederherstellbar; der Eintrag stoert nur.
            let _ = fs::remove_file(&datei);
            continue;
        };
        let Some(id) = zeile["change_id"].as_str().map(str::to_owned) else {
            let _ = fs::remove_file(&datei);
            continue;
        };
        let neu = zeile["revision"]["new_sha256"].as_str().map(str::to_owned);
        let alt = zeile["revision"]["previous_sha256"]
            .as_str()
            .map(str::to_owned);
        let verlauf = verlauf_lesen(daten);
        let steht_im_verlauf = verlauf.iter().any(|z| z["change_id"] == id.as_str());
        if aktuell == neu {
            if !steht_im_verlauf {
                zeile["recovery"] = json!("committed");
                verlauf_anhaengen(daten, &zeile)
                    .map_err(|f| io_fehler(Kat::WriteFailed, "Verlauf", &f))?;
            }
            if let Some(plan_id) = zeile["plan_id"].as_str() {
                let _ = fs::remove_file(plaene_ordner(daten).join(format!("{plan_id}.json")));
            }
        } else if aktuell == alt {
            // Nichts uebernommen: Eintrag und Sicherungen dieser Aenderung entfernen.
            if !steht_im_verlauf {
                sicherungen_entfernen(daten, &id);
            }
        } else if !steht_im_verlauf {
            zeile["recovery"] = json!("unknown");
            verlauf_anhaengen(daten, &zeile)
                .map_err(|f| io_fehler(Kat::WriteFailed, "Verlauf", &f))?;
        }
        fs::remove_file(&datei).map_err(|f| io_fehler(Kat::WriteFailed, "Transaktion", &f))?;
    }
    Ok(())
}

/// Wie [`wiederanlauf`], aber nur wenn etwas offen ist (nimmt dann kurz die Sperre); lesende
/// Zugriffe aendern sonst nichts.
pub(crate) fn wiederanlauf_wenn_noetig(
    daten: &Path,
    konfig_ordner: &Path,
) -> Result<(), SchreibFehler> {
    if !transaktionen_offen(daten) {
        return Ok(());
    }
    let _sperre = sperren(konfig_ordner)?;
    wiederanlauf(daten, konfig_ordner)
}

fn sicherungen_entfernen(daten: &Path, id: &str) {
    for art in ["before", "after"] {
        let _ = fs::remove_file(sicherungen_ordner(daten).join(format!("{id}.{art}.json")));
    }
}

fn sicherungen_beschneiden(daten: &Path) {
    let mut ids: Vec<u64> = fs::read_dir(sicherungen_ordner(daten))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str().and_then(id_nummer))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    let zu_viel = ids.len().saturating_sub(SICHERUNGEN);
    for n in ids.into_iter().take(zu_viel) {
        sicherungen_entfernen(daten, &format!("c-{n:04}"));
    }
}

// ---------------------------------------------------------------------------
// Aendern

struct Bau {
    neu: Option<Vec<u8>>,
    kind: String,
    plan_id: Option<String>,
    felder: Vec<String>,
    undoes: Option<String>,
    ersetzt: bool,
    server: Option<Server>,
}

fn felder_aus(changes: &[plan::Aenderung]) -> Vec<String> {
    let mut felder: Vec<String> = changes
        .iter()
        .map(|c| match &c.field {
            Some(f) => format!("{}.{f}", c.server),
            None => c.server.clone(),
        })
        .collect();
    felder.dedup();
    felder
}

fn liste_serialisieren(liste: &[Server]) -> Result<Vec<u8>, SchreibFehler> {
    let text =
        lokal::serialisieren(liste).map_err(|f| fehler(Kat::RuleViolation, f.to_string()))?;
    lokal::parsen(&text).map_err(|f| fehler(Kat::RuleViolation, f))?;
    Ok(text.into_bytes())
}

fn aus_plan(
    daten: &Path,
    stand: &Stand,
    plan_id: &str,
    plan_sha256: Option<&str>,
) -> Result<Bau, SchreibFehler> {
    let p: Plan = plan::laden(daten, plan_id)?;
    if p.abgelaufen(jetzt()) {
        return Err(fehler(Kat::PlanExpired, plan_id));
    }
    if p.berechne_hash() != p.plan_sha256 || plan_sha256.is_some_and(|h| h != p.plan_sha256) {
        return Err(fehler(Kat::PlanMismatch, plan_id));
    }
    if !ERLAUBT.contains(&p.file.as_str()) {
        return Err(fehler(Kat::RuleViolation, "Datei nicht erlaubt"));
    }
    if stand.sha != p.base_sha256 {
        return Err(fehler(Kat::ConfigChanged, plan_id));
    }
    let (neu, undoes) = match p.kind.as_str() {
        "undo" => {
            let neu = match &p.backup {
                None => None,
                Some(name) => {
                    let ok = name.len() <= 40
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
                    if !ok {
                        return Err(fehler(Kat::RuleViolation, "Sicherungsname"));
                    }
                    let bytes = fs::read(sicherungen_ordner(daten).join(name))
                        .map_err(|f| io_fehler(Kat::BackupPruned, "Sicherung", &f))?;
                    Some(bytes)
                }
            };
            if neu.as_deref().map(sha256_hex) != p.target_sha256 {
                return Err(fehler(Kat::BackupPruned, "Sicherung weicht vom Plan ab"));
            }
            if let Some(bytes) = &neu {
                std::str::from_utf8(bytes)
                    .map_err(|_| "kein UTF-8".to_owned())
                    .and_then(lokal::parsen)
                    .map_err(|f| fehler(Kat::RuleViolation, f))?;
            }
            (neu, p.change_id.clone())
        }
        "adopt" | "optimize" => {
            let mut liste = match &stand.server {
                Err(f) => return Err(fehler(Kat::ConfigInvalid, f.clone())),
                Ok(l) => l.clone().unwrap_or_default(),
            };
            plan::anwenden(&mut liste, &p.changes)?;
            (Some(liste_serialisieren(&liste)?), None)
        }
        _ => return Err(fehler(Kat::RuleViolation, "Plan-Art")),
    };
    Ok(Bau {
        neu,
        kind: p.kind.clone(),
        plan_id: Some(p.plan_id.clone()),
        felder: felder_aus(&p.changes),
        undoes,
        ersetzt: false,
        server: None,
    })
}

fn einzeln(stand: &Stand, absicht: Absicht<'_>) -> Result<Bau, SchreibFehler> {
    let liste = match &stand.server {
        Err(f) => return Err(fehler(Kat::ConfigInvalid, f.clone())),
        Ok(l) => l.clone(),
    };
    match absicht {
        Absicht::ServerHinzu { bauen, ersetzen } => {
            let Some(mut liste) = liste else {
                return Err(fehler(Kat::StartlistNeeded, "local-servers.json fehlt"));
            };
            let server = bauen(&liste).map_err(|f| SchreibFehler {
                kat: Kat::InputInvalid,
                detail: f.to_string(),
                quelle: Some(Box::new(f)),
            })?;
            server.pruefen().map_err(|t| fehler(Kat::InputInvalid, t))?;
            let vorher = liste.len();
            if !ersetzen && liste.iter().any(|s| s.name == server.name) {
                return Err(fehler(Kat::ServerExists, server.name));
            }
            liste.retain(|s| s.name != server.name);
            let ersetzt = liste.len() < vorher;
            liste.push(server.clone());
            Ok(Bau {
                neu: Some(liste_serialisieren(&liste)?),
                kind: "direct".to_owned(),
                plan_id: None,
                felder: vec![server.name.clone()],
                undoes: None,
                ersetzt,
                server: Some(server),
            })
        }
        Absicht::ServerWeg { name } => {
            let Some(mut liste) = liste else {
                return Err(fehler(Kat::ServerUnknown, name));
            };
            let vorher = liste.len();
            liste.retain(|s| s.name != name);
            if liste.len() == vorher {
                return Err(fehler(Kat::ServerUnknown, name));
            }
            Ok(Bau {
                neu: Some(liste_serialisieren(&liste)?),
                kind: "direct".to_owned(),
                plan_id: None,
                felder: vec![name],
                undoes: None,
                ersetzt: false,
                server: None,
            })
        }
        Absicht::Plan { .. } => Err(fehler(Kat::RuleViolation, "Plan an falscher Stelle")),
    }
}

/// Einziger Einstieg zum Aendern von `local-servers.json` (Abschnitt 4.2).
///
/// # Errors
/// Gibt [`SchreibFehler`] zurueck, wenn der Zielordner unsicher ist, die Sperre belegt ist,
/// Plan/Stand nicht zusammenpassen, eine Regel verletzt wird oder Sicherung/Transaktion/Schreiben
/// fehlschlagen.
#[allow(clippy::too_many_lines)]
pub fn aendern(absicht: Absicht<'_>) -> Result<Uebernommen, SchreibFehler> {
    let (daten, konfig_ordner) = ordner()?;
    ziel_pruefen(&konfig_ordner)?;
    let _sperre = sperren(&konfig_ordner)?;
    wiederanlauf(&daten, &konfig_ordner)?;
    let stand = lies_stand(&konfig_ordner)?;
    let bau = match absicht {
        Absicht::Plan {
            plan_id,
            plan_sha256,
        } => aus_plan(&daten, &stand, &plan_id, plan_sha256.as_deref())?,
        andere => einzeln(&stand, andere)?,
    };
    let verlauf = verlauf_lesen(&daten);
    let id = naechste_change_id(&daten, &verlauf);
    let neu_sha = bau.neu.as_deref().map(sha256_hex);
    if neu_sha == stand.sha {
        // Ohne Wirkung: weder schreiben noch Verlauf, und alte Sicherungen bleiben.
        if let Some(plan_id) = &bau.plan_id {
            let _ = fs::remove_file(plaene_ordner(&daten).join(format!("{plan_id}.json")));
        }
        return Ok(Uebernommen {
            change_id: String::new(),
            kind: bau.kind,
            felder: Vec::new(),
            followup_failed: false,
            ersetzt: false,
            server: bau.server,
            keine_aenderung: true,
        });
    }
    let vor = ["before", "after"].map(|a| format!("{id}.{a}.json"));
    let mut zeile = json!({
        "change_id": id, "ts": rfc3339(jetzt()), "origin": herkunft(), "kind": bau.kind,
        "plan_id": bau.plan_id,
        "revision": revision_dokument(&verlauf, stand.sha.as_deref(), neu_sha.as_deref()),
        "fields": bau.felder,
        "backup_before": stand.bytes.as_ref().map(|_| vor[0].clone()),
        "backup_after": bau.neu.as_ref().map(|_| vor[1].clone()),
        "recovery": "none",
    });
    if let Some(u) = &bau.undoes {
        zeile["undoes"] = json!(u);
    }
    let sicherungen = sicherungen_ordner(&daten);
    let pending = transaktionen_ordner(&daten).join(format!("{id}.json"));
    let ziel = konfig_ordner.join(lokal::DATEI);
    let aufraeumen = |temp: Option<&Path>| {
        if let Some(t) = temp {
            let _ = fs::remove_file(t);
        }
        let _ = fs::remove_file(&pending);
        sicherungen_entfernen(&daten, &id);
    };

    // Schritt 6: Sicherungen. Scheitert das, wird nichts geschrieben.
    let sichern = || -> Result<(), SchreibFehler> {
        ordner_anlegen(&sicherungen).map_err(|f| io_fehler(Kat::BackupFailed, "Ordner", &f))?;
        if let Some(bytes) = &stand.bytes {
            neu_schreiben(&sicherungen.join(&vor[0]), bytes)
                .map_err(|f| io_fehler(Kat::BackupFailed, "vorher", &f))?;
        }
        if let Some(bytes) = &bau.neu {
            neu_schreiben(&sicherungen.join(&vor[1]), bytes)
                .map_err(|f| io_fehler(Kat::BackupFailed, "nachher", &f))?;
        }
        ordner_sync(&sicherungen).map_err(|f| io_fehler(Kat::BackupFailed, "Ordner", &f))?;
        haken("backup").map_err(|f| fehler(Kat::BackupFailed, f.detail))
    };
    if let Err(f) = sichern() {
        aufraeumen(None);
        return Err(f);
    }

    // Schritt 7: Transaktionseintrag.
    let eintragen = || -> Result<(), SchreibFehler> {
        ordner_anlegen(&transaktionen_ordner(&daten))
            .map_err(|f| io_fehler(Kat::WriteFailed, "Ordner", &f))?;
        let text =
            serde_json::to_string(&zeile).map_err(|f| fehler(Kat::WriteFailed, f.to_string()))?;
        neu_schreiben(&pending, text.as_bytes())
            .map_err(|f| io_fehler(Kat::WriteFailed, "Transaktion", &f))?;
        ordner_sync(&transaktionen_ordner(&daten))
            .map_err(|f| io_fehler(Kat::WriteFailed, "Ordner", &f))?;
        haken("pending")
    };
    if let Err(f) = eintragen() {
        aufraeumen(None);
        return Err(f);
    }

    // Schritt 8: Schreiben. Das rename (bzw. unlink) ist der Commit-Punkt.
    let temp = konfig_ordner.join(format!(".{}.{}.tmp", lokal::DATEI, zufall()));
    let schreiben = || -> Result<(), SchreibFehler> {
        // Unmittelbar vor dem Commit-Punkt: hat jemand die Datei seit dem Lesen geaendert
        // (ein Fremdprozess haelt die Sperre nicht), wird nicht ueberschrieben.
        let pruefen = || -> Result<(), SchreibFehler> {
            fremd_haken(&ziel);
            if lies_sha(&konfig_ordner) != stand.sha {
                return Err(fehler(
                    Kat::ConfigChanged,
                    "Datei vor dem Schreiben geaendert",
                ));
            }
            Ok(())
        };
        match &bau.neu {
            Some(bytes) => {
                neu_schreiben(&temp, bytes).map_err(|f| io_fehler(Kat::WriteFailed, "Temp", &f))?;
                haken("temp")?;
                pruefen()?;
                fs::rename(&temp, &ziel).map_err(|f| io_fehler(Kat::WriteFailed, "rename", &f))
            }
            None => {
                haken("temp")?;
                pruefen()?;
                fs::remove_file(&ziel).map_err(|f| io_fehler(Kat::WriteFailed, "unlink", &f))
            }
        }
    };
    if let Err(f) = schreiben() {
        aufraeumen(Some(&temp));
        return Err(f);
    }

    // Schritt 9: Nachbereitung. Ab hier ist die Aenderung uebernommen.
    let nachher = || -> Result<(), SchreibFehler> {
        haken("rename")?;
        ordner_sync(&konfig_ordner).map_err(|f| io_fehler(Kat::WriteFailed, "Ordner", &f))?;
        haken("verlauf")?;
        verlauf_anhaengen(&daten, &zeile)
            .map_err(|f| io_fehler(Kat::WriteFailed, "Verlauf", &f))?;
        haken("aufraeumen")?;
        if let Some(plan_id) = &bau.plan_id {
            let _ = fs::remove_file(plaene_ordner(&daten).join(format!("{plan_id}.json")));
        }
        fs::remove_file(&pending).map_err(|f| io_fehler(Kat::WriteFailed, "Transaktion", &f))?;
        sicherungen_beschneiden(&daten);
        Ok(())
    };
    let followup_failed = nachher().is_err();
    Ok(Uebernommen {
        change_id: id,
        kind: bau.kind,
        felder: bau.felder,
        followup_failed,
        ersetzt: bau.ersetzt,
        server: bau.server,
        keine_aenderung: false,
    })
}

// ---------------------------------------------------------------------------
// Verlauf lesen

/// Ob Ansehen und Zuruecknehmen einer Verlaufszeile moeglich sind, mit Grund.
fn sicherung_lage(daten: &Path, zeile: &Value) -> (bool, bool, Option<&'static str>) {
    let da = |feld: &str, hash: &str| {
        zeile["revision"][hash].is_null()
            || zeile[feld]
                .as_str()
                .is_some_and(|n| sicherungen_ordner(daten).join(n).is_file())
    };
    let vorher = da("backup_before", "previous_sha256");
    let nachher = da("backup_after", "new_sha256");
    let unbekannt = zeile["recovery"] == "unknown";
    let grund = if !vorher || !nachher {
        Some("backup_pruned")
    } else if unbekannt {
        Some("recovered_unknown")
    } else {
        None
    };
    (vorher && nachher, vorher && !unbekannt, grund)
}

/// Verlauf fuer `GET /api/settings/history` und `settings history --json`, neueste zuerst; ohne
/// Werte und ohne Pfade.
#[must_use]
pub fn verlauf_json(daten: &Path) -> Value {
    let zeilen: Vec<Value> = verlauf_lesen(daten)
        .iter()
        .rev()
        .map(|z| {
            let (sehen, zurueck, grund) = sicherung_lage(daten, z);
            let mut e = json!({
                "change_id": z["change_id"], "ts": z["ts"], "origin": z["origin"],
                "kind": z["kind"], "plan_id": z["plan_id"], "fields": z["fields"],
                "recovery": z["recovery"], "can_view": sehen, "can_undo": zurueck,
            });
            if let Some(g) = grund {
                e["reason"] = json!(g);
            }
            if let Some(u) = z.get("undoes") {
                e["undoes"] = u.clone();
            }
            e
        })
        .collect();
    json!({ "history": zeilen })
}

fn sicherung_lesen(daten: &Path, name: Option<&str>) -> Result<Vec<Server>, SchreibFehler> {
    let Some(name) = name else {
        return Ok(Vec::new());
    };
    let bytes = fs::read(sicherungen_ordner(daten).join(name))
        .map_err(|f| io_fehler(Kat::BackupPruned, "Sicherung", &f))?;
    std::str::from_utf8(&bytes)
        .map_err(|_| "kein UTF-8".to_owned())
        .and_then(lokal::parsen)
        .map_err(|f| fehler(Kat::RuleViolation, f))
}

/// Felder vorher und nachher einer Aenderung aus den Sicherungen (`GET /api/settings/history/{id}`).
/// Modelle erscheinen nur als Dateiname.
///
/// # Errors
/// Gibt [`SchreibFehler`] zurueck, wenn die Aenderung unbekannt ist, eine Sicherungsdatei fehlt
/// oder nicht lesbar/gueltig ist.
pub fn verlauf_zeigen(daten: &Path, change_id: &str) -> Result<Value, SchreibFehler> {
    let zeile = verlauf_lesen(daten)
        .into_iter()
        .find(|z| z["change_id"] == change_id)
        .ok_or_else(|| fehler(Kat::ChangeUnknown, change_id))?;
    let (sehen, _, _) = sicherung_lage(daten, &zeile);
    if !sehen {
        return Err(fehler(Kat::BackupPruned, change_id));
    }
    let vorher = sicherung_lesen(daten, zeile["backup_before"].as_str())?;
    let nachher = sicherung_lesen(daten, zeile["backup_after"].as_str())?;
    let changes = plan::diff_server(&vorher, &nachher, "Verlauf");
    Ok(json!({
        "change_id": zeile["change_id"], "ts": zeile["ts"], "origin": zeile["origin"],
        "kind": zeile["kind"], "recovery": zeile["recovery"],
        "changes": changes.iter().map(plan::Aenderung::ansicht).collect::<Vec<_>>(),
    }))
}

/// Eine Verlaufszeile (fuer Plaene).
pub(crate) fn verlauf_zeile(daten: &Path, change_id: &str) -> Option<Value> {
    verlauf_lesen(daten)
        .into_iter()
        .find(|z| z["change_id"] == change_id)
}

/// Sicherungsinhalt als Bytes (Plaene fuer `undo`).
pub(crate) fn sicherung_bytes(daten: &Path, name: &str) -> Option<Vec<u8>> {
    fs::read(sicherungen_ordner(daten).join(name)).ok()
}
