//! Dateien einer Kette unter `KALNOR_DATA/chains/<chain_run_id>/`: Owner,
//! Abbruchmarke und Hilfen fuer atomares Schreiben.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use kalnor_protocol::RunId;
use kalnor_runner::{ProzessStat, supervisor_lebt};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};

/// Unterordner der Ketten im Datenordner.
pub const KETTEN_ORDNER: &str = "chains";

/// Ordner einer Kette; `chain_run_id` muss eine gueltige Lauf-ID sein.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn `chain_run_id` keine gueltige Lauf-ID ist.
pub fn ketten_verzeichnis(daten: &Path, chain_run_id: &str) -> Result<PathBuf, String> {
    RunId::parse(chain_run_id).map_err(|_| format!("ungültige Ketten-ID: {chain_run_id}"))?;
    Ok(daten.join(KETTEN_ORDNER).join(chain_run_id))
}

/// Legt einen Ordner mit Rechten 0700 an (samt Eltern).
///
/// # Errors
///
/// Gibt einen I/O-Fehler zurueck, wenn der Ordner nicht angelegt werden kann.
pub fn ordner_anlegen(pfad: &Path) -> std::io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(pfad)
}

/// `n` Zufallsbytes aus dem OS-CSPRNG als Hex-Text.
///
/// # Errors
///
/// Gibt einen I/O-Fehler zurueck, wenn der CSPRNG nicht lesbar ist.
pub fn zufall_hex(n: usize) -> std::io::Result<String> {
    kalnor_security::crypto::random_hex(n)
}

/// Schreibt eine Datei atomar mit Rechten 0600 (Tempdatei `create_new`, fsync,
/// `rename`, Verzeichnis-fsync, Symlink-Ablehnung).
///
/// # Errors
///
/// Gibt einen I/O-Fehler zurueck, wenn Schreiben, Synchronisieren oder Umbenennen fehlschlaegt.
pub fn atomar_schreiben(pfad: &Path, inhalt: &[u8]) -> std::io::Result<()> {
    kalnor_security::fs_atomic::atomic_write(pfad, inhalt)
}

/// Owner einer Kette (`chains/<id>/owner`): der Supervisor-Prozess.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Owner {
    /// PID des Supervisors.
    pub pid: u32,
    /// Startzeit des Supervisors (Systemticks, wie in der PID-Datei).
    pub startzeit: u64,
    /// Lease-Epoche der Kette.
    pub lease_epoch: u64,
}

/// Ergebnis der Lebendpruefung eines Owners.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerLeben {
    /// Prozess lebt (PID und Startzeit passen).
    Lebt,
    /// Prozess ist tot oder die PID wurde wiederverwendet.
    Tot,
    /// Nicht feststellbar.
    Unbekannt,
}

impl Owner {
    /// Der aktuelle Prozess als Owner.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurueck, wenn die Prozessstatistik nicht lesbar ist.
    pub fn aktuell(lease_epoch: u64) -> Result<Owner, String> {
        let pid = std::process::id();
        let stat = ProzessStat::lesen(pid).map_err(|fehler| fehler.to_string())?;
        Ok(Owner {
            pid,
            startzeit: stat.startzeit,
            lease_epoch,
        })
    }

    /// Lebt der Prozess noch (PID plus Startzeit, Zombies gelten als tot)?
    #[must_use]
    pub fn lebt(&self) -> OwnerLeben {
        match supervisor_lebt(self.pid, self.startzeit) {
            kalnor_runner::typen::Leben::Lebt => OwnerLeben::Lebt,
            kalnor_runner::typen::Leben::Tot => OwnerLeben::Tot,
            kalnor_runner::typen::Leben::Unbekannt => OwnerLeben::Unbekannt,
        }
    }

    /// Schreibt die Owner-Datei der Kette atomar.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurueck, wenn die Ketten-ID ungueltig ist oder der Ordner bzw. die Datei nicht geschrieben werden kann.
    pub fn schreiben(&self, daten: &Path, chain_run_id: &str) -> Result<(), String> {
        let ordner = ketten_verzeichnis(daten, chain_run_id)?;
        ordner_anlegen(&ordner).map_err(|fehler| fehler.to_string())?;
        let text = format!(
            "v1\n{} {}\n{}\n",
            self.pid, self.startzeit, self.lease_epoch
        );
        atomar_schreiben(&ordner.join("owner"), text.as_bytes())
            .map_err(|fehler| fehler.to_string())
    }

    /// Liest die Owner-Datei; `Ok(None)`, wenn sie fehlt.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurueck, wenn die Ketten-ID ungueltig ist, die Datei nicht lesbar ist oder ein ungueltiges Format hat.
    pub fn lesen(daten: &Path, chain_run_id: &str) -> Result<Option<Owner>, String> {
        let pfad = ketten_verzeichnis(daten, chain_run_id)?.join("owner");
        let text = match fs::read_to_string(&pfad) {
            Ok(text) => text,
            Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(fehler) => return Err(fehler.to_string()),
        };
        let kaputt = || "Owner-Datei ist ungültig".to_owned();
        let mut zeilen = text.lines();
        if zeilen.next() != Some("v1") {
            return Err(kaputt());
        }
        let mut paar = zeilen.next().ok_or_else(kaputt)?.split_whitespace();
        let pid = paar
            .next()
            .and_then(|w| w.parse::<u32>().ok())
            .ok_or_else(kaputt)?;
        let startzeit = paar
            .next()
            .and_then(|w| w.parse::<u64>().ok())
            .ok_or_else(kaputt)?;
        let lease_epoch = zeilen
            .next()
            .and_then(|w| w.parse::<u64>().ok())
            .ok_or_else(kaputt)?;
        if paar.next().is_some() || zeilen.next().is_some() || pid == 0 || startzeit == 0 {
            return Err(kaputt());
        }
        Ok(Some(Owner {
            pid,
            startzeit,
            lease_epoch,
        }))
    }
}

/// Schreibt den Ordner, unter dem die Lauf-cgroups der Schritte dieser Kette entstehen
/// (`<cgroup des Supervisors>/kalnor`), atomar nach `chains/<id>/cgroup-base`. `recover`
/// laeuft in einem anderen Prozess und kennt diese cgroup sonst nicht.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn die Ketten-ID ungueltig ist oder die Datei nicht geschrieben werden kann.
pub fn cgroup_basis_schreiben(
    daten: &Path,
    chain_run_id: &str,
    basis: &Path,
) -> Result<(), String> {
    let ordner = ketten_verzeichnis(daten, chain_run_id)?;
    ordner_anlegen(&ordner).map_err(|fehler| fehler.to_string())?;
    atomar_schreiben(
        &ordner.join("cgroup-base"),
        format!("{}\n", basis.display()).as_bytes(),
    )
    .map_err(|fehler| fehler.to_string())
}

/// Liest `chains/<id>/cgroup-base`; `None`, wenn sie fehlt oder unlesbar ist.
#[must_use]
pub fn cgroup_basis_lesen(daten: &Path, chain_run_id: &str) -> Option<PathBuf> {
    let text = fs::read_to_string(
        ketten_verzeichnis(daten, chain_run_id)
            .ok()?
            .join("cgroup-base"),
    )
    .ok()?;
    let pfad = PathBuf::from(text.trim());
    cgroup_basis_gueltig(&pfad).then_some(pfad)
}

/// Eine cgroup-Basis ist nur ein Ordner `kalnor` unter `/sys/fs/cgroup`
/// ohne `..`: so kann eine veraenderte Datei Recovery weder auf fremde
/// cgroups lenken noch einen Pfad ausserhalb der cgroup-Hierarchie als
/// Nachweis unterschieben. Ungueltig heisst: kein Nachweis.
#[must_use]
fn cgroup_basis_gueltig(pfad: &Path) -> bool {
    use std::path::Component;
    pfad.starts_with("/sys/fs/cgroup")
        && pfad.file_name().is_some_and(|name| name == "kalnor")
        && pfad
            .components()
            .all(|teil| matches!(teil, Component::RootDir | Component::Normal(_)))
}

/// Setzt die Abbruchmarke der Kette atomar (`chains/<id>/cancel_requested`).
/// Zuerst setzen, dann Schrittlauf bzw. Pruefung beenden: so startet kein
/// neuer Schritt mehr.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn die Ketten-ID ungueltig ist oder die Marke nicht geschrieben werden kann.
pub fn abbruch_anfordern(daten: &Path, chain_run_id: &str) -> Result<(), String> {
    let ordner = ketten_verzeichnis(daten, chain_run_id)?;
    ordner_anlegen(&ordner).map_err(|fehler| fehler.to_string())?;
    atomar_schreiben(&ordner.join("cancel_requested"), b"1\n").map_err(|fehler| fehler.to_string())
}

/// Ist der Abbruch der Kette angefordert?
#[must_use]
pub fn abbruch_angefordert(daten: &Path, chain_run_id: &str) -> bool {
    ketten_verzeichnis(daten, chain_run_id)
        .map(|ordner| ordner.join("cancel_requested").exists())
        .unwrap_or(true)
}

/// Hoechstlaenge eines Korrektur-Hinweises bei `chain proceed` (Zeichen).
pub const PLAN_NOTE_MAX: usize = 10_000;
/// Maximale Dateigroesse der Plan-Freigabe-Datei beim Lesen (Bytes).
const PLAN_FREIGABE_MAX_BYTES: u64 = 64 * 1024;

/// Pfad der persistierten Plan-Datei (`chains/<id>/plan.json`).
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn `chain_run_id` ungueltig ist.
pub fn plan_datei_pfad(daten: &Path, chain_run_id: &str) -> Result<PathBuf, String> {
    Ok(ketten_verzeichnis(daten, chain_run_id)?.join("plan.json"))
}

/// Schreibt das validierte Plan-Dokument geheimnisgefiltert und atomar (0600)
/// nach `chains/<id>/plan.json`, damit CLI und Web einen stabilen Plan-Pfad haben.
///
/// # Errors
///
/// Gibt einen Fehler zurueck, wenn die Ketten-ID ungueltig ist, JSON-Serialisierung fehlschlaegt oder die Datei nicht geschrieben werden kann.
pub fn plan_datei_schreiben(
    daten: &Path,
    chain_run_id: &str,
    plan_json: &serde_json::Value,
) -> Result<PathBuf, String> {
    let ordner = ketten_verzeichnis(daten, chain_run_id)?;
    ordner_anlegen(&ordner).map_err(|f| f.to_string())?;
    let roh = serde_json::to_string_pretty(plan_json).map_err(|f| f.to_string())?;
    let gefiltert = kalnor_security::filtern_json_text(&roh);
    let pfad = ordner.join("plan.json");
    atomar_schreiben(&pfad, format!("{gefiltert}\n").as_bytes()).map_err(|f| f.to_string())?;
    Ok(pfad)
}

/// Inhalt der atomaren Plan-Freigabe (`chains/<id>/plan_proceed.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanFreigabe {
    /// Optionaler Korrektur-Hinweis des Bedieners (geheimnisgefiltert).
    pub note: Option<String>,
    /// Zeitpunkt der Freigabe (RFC 3339 UTC).
    pub decided_at: String,
}

/// Fehler beim Schreiben einer Plan-Freigabe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanFreigabeFehler {
    /// Ungueltige Eingabe (NUL-Byte, zu langer Hinweis, ungueltige Ketten-ID).
    Ungueltig(String),
    /// Plan wurde bereits freigegeben (erster Aufrufer gewinnt per `RENAME_NOREPLACE`).
    BereitsFreigegeben,
    /// Dateisystemfehler.
    Io(String),
}

impl std::fmt::Display for PlanFreigabeFehler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ungueltig(t) => write!(f, "{t}"),
            Self::BereitsFreigegeben => f.write_str("Plan wurde bereits freigegeben"),
            Self::Io(t) => write!(f, "Plan-Freigabe: {t}"),
        }
    }
}

impl std::error::Error for PlanFreigabeFehler {}

/// Bereinigt und filtert einen optionalen Plan-Korrekturhinweis.
/// Lehnt NUL-Bytes und Hinweise ueber [`PLAN_NOTE_MAX`] Zeichen ab; leere
/// Hinweise werden zu `None`. Geheimnisse werden ueber `kalnor_security::filtern`
/// geschwaerzt.
///
/// # Errors
///
/// Gibt [`PlanFreigabeFehler::Ungueltig`] zurueck, wenn der Hinweis ein NUL-Zeichen enthaelt oder [`PLAN_NOTE_MAX`] ueberschreitet.
pub fn plan_hinweis_pruefen(note: Option<&str>) -> Result<Option<String>, PlanFreigabeFehler> {
    let Some(roh) = note else {
        return Ok(None);
    };
    if roh.contains('\0') {
        return Err(PlanFreigabeFehler::Ungueltig(
            "Hinweis darf kein NUL-Zeichen enthalten".to_owned(),
        ));
    }
    if roh.chars().count() > PLAN_NOTE_MAX {
        return Err(PlanFreigabeFehler::Ungueltig(format!(
            "Hinweis zu lang (höchstens {PLAN_NOTE_MAX} Zeichen)"
        )));
    }
    let getrimmt = roh.trim();
    if getrimmt.is_empty() {
        return Ok(None);
    }
    Ok(Some(kalnor_security::filtern(getrimmt)))
}

/// Schreibt die Plan-Freigabe atomar und einmalig (`renameat2(RENAME_NOREPLACE)`, 0600)
/// nach `chains/<id>/plan_proceed.json`. Der erste Aufrufer gewinnt; ein zweiter erhaelt
/// [`PlanFreigabeFehler::BereitsFreigegeben`].
///
/// # Errors
///
/// Gibt einen [`PlanFreigabeFehler`] zurueck bei ungueltiger Ketten-ID/Hinweis, bereits vorhandener Freigabe oder Dateisystemfehler.
pub fn plan_freigeben(
    daten: &Path,
    chain_run_id: &str,
    note: Option<&str>,
) -> Result<PlanFreigabe, PlanFreigabeFehler> {
    let ordner = ketten_verzeichnis(daten, chain_run_id).map_err(PlanFreigabeFehler::Ungueltig)?;
    let gefiltert = plan_hinweis_pruefen(note)?;
    ordner_anlegen(&ordner).map_err(|f| PlanFreigabeFehler::Io(f.to_string()))?;
    let freigabe = PlanFreigabe {
        note: gefiltert,
        decided_at: crate::konfig::jetzt_ts(),
    };
    let inhalt =
        serde_json::to_vec(&freigabe).map_err(|f| PlanFreigabeFehler::Io(f.to_string()))?;
    let tmp = ordner.join(format!(
        ".plan_proceed.tmp.{}",
        zufall_hex(6).map_err(|f| PlanFreigabeFehler::Io(f.to_string()))?
    ));
    let schreiben = (|| -> std::io::Result<()> {
        let mut datei = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        datei.write_all(&inhalt)?;
        datei.sync_all()
    })();
    if let Err(fehler) = schreiben {
        let _ = fs::remove_file(&tmp);
        return Err(PlanFreigabeFehler::Io(fehler.to_string()));
    }
    let ziel = ordner.join("plan_proceed.json");
    match renameat_with(CWD, &tmp, CWD, &ziel, RenameFlags::NOREPLACE) {
        Ok(()) => {
            if let Ok(d) = File::open(&ordner) {
                let _ = d.sync_all();
            }
            Ok(freigabe)
        }
        Err(Errno::EXIST) => {
            let _ = fs::remove_file(&tmp);
            Err(PlanFreigabeFehler::BereitsFreigegeben)
        }
        Err(fehler) => {
            let _ = fs::remove_file(&tmp);
            Err(PlanFreigabeFehler::Io(
                std::io::Error::from(fehler).to_string(),
            ))
        }
    }
}

/// Liest die Plan-Freigabe (`chains/<id>/plan_proceed.json`), ohne Symlinks zu folgen.
/// `Ok(None)`, wenn sie noch nicht vorliegt.
///
/// # Errors
///
/// Gibt einen Fehler zurueck bei ungueltiger Ketten-ID, Symlink/Sonderdatei, ueberschrittener Groesse, I/O- oder JSON-Fehler.
pub fn plan_freigabe_lesen(
    daten: &Path,
    chain_run_id: &str,
) -> Result<Option<PlanFreigabe>, String> {
    let pfad = ketten_verzeichnis(daten, chain_run_id)?.join("plan_proceed.json");
    let meta = match fs::symlink_metadata(&pfad) {
        Ok(m) => m,
        Err(f) if f.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(f) => return Err(f.to_string()),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err("plan_proceed.json ist keine reguläre Datei".to_owned());
    }
    if meta.len() > PLAN_FREIGABE_MAX_BYTES {
        return Err("plan_proceed.json überschreitet das Größenlimit".to_owned());
    }
    let mut bytes = Vec::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&pfad)
        .and_then(|f| Read::read_to_end(&mut f.take(PLAN_FREIGABE_MAX_BYTES + 1), &mut bytes))
        .map_err(|f| f.to_string())?;
    let freigabe: PlanFreigabe = serde_json::from_slice(&bytes).map_err(|f| f.to_string())?;
    Ok(Some(freigabe))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KETTE: &str = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn owner_roundtrip_und_lebendpruefung() {
        let daten = tempfile::tempdir().unwrap();
        assert_eq!(Owner::lesen(daten.path(), KETTE).unwrap(), None);
        let owner = Owner::aktuell(3).unwrap();
        owner.schreiben(daten.path(), KETTE).unwrap();
        assert_eq!(Owner::lesen(daten.path(), KETTE).unwrap(), Some(owner));
        assert_eq!(owner.lebt(), OwnerLeben::Lebt);
        // Falsche Startzeit: PID wiederverwendet, also tot.
        let fremd = Owner {
            startzeit: owner.startzeit + 1,
            ..owner
        };
        assert_eq!(fremd.lebt(), OwnerLeben::Tot);
    }

    #[test]
    fn kaputte_owner_datei_und_ungueltige_id_werden_abgelehnt() {
        let daten = tempfile::tempdir().unwrap();
        let ordner = ketten_verzeichnis(daten.path(), KETTE).unwrap();
        ordner_anlegen(&ordner).unwrap();
        std::fs::write(ordner.join("owner"), "x\n").unwrap();
        assert!(Owner::lesen(daten.path(), KETTE).is_err());
        assert!(ketten_verzeichnis(daten.path(), "../x").is_err());
    }

    #[test]
    fn abbruchmarke_ist_atomar_und_ungueltige_id_gilt_als_abgebrochen() {
        let daten = tempfile::tempdir().unwrap();
        assert!(!abbruch_angefordert(daten.path(), KETTE));
        abbruch_anfordern(daten.path(), KETTE).unwrap();
        assert!(abbruch_angefordert(daten.path(), KETTE));
        assert!(abbruch_angefordert(daten.path(), "kaputt"));
    }

    #[test]
    fn plan_freigabe_schwaerzt_geheimnisse_und_erzwingt_einmaligkeit() {
        let daten = tempfile::tempdir().unwrap();
        assert_eq!(plan_freigabe_lesen(daten.path(), KETTE).unwrap(), None);

        // Grenzwerte und ungueltige Eingaben.
        assert!(matches!(
            plan_hinweis_pruefen(Some("a\0b")),
            Err(PlanFreigabeFehler::Ungueltig(_))
        ));
        let genau_grenze = "x".repeat(PLAN_NOTE_MAX);
        assert!(plan_hinweis_pruefen(Some(&genau_grenze)).is_ok());
        let ueber_grenze = "x".repeat(PLAN_NOTE_MAX + 1);
        assert!(matches!(
            plan_hinweis_pruefen(Some(&ueber_grenze)),
            Err(PlanFreigabeFehler::Ungueltig(_))
        ));
        assert_eq!(plan_hinweis_pruefen(Some("   \n\t ")).unwrap(), None);

        // Geheimnis wird beim Schreiben gefiltert; zweiter Aufruf scheitert atomar.
        let erst = plan_freigeben(
            daten.path(),
            KETTE,
            Some("  Bitte Refactoring beachten; key=sk-1234567890abcdef1234567890  "),
        )
        .unwrap();
        let note = erst.note.as_deref().unwrap();
        assert!(note.contains("Bitte Refactoring beachten"), "{note}");
        assert!(!note.contains("sk-1234567890"), "{note}");
        assert!(note.contains("[geschwärzt:"), "{note}");

        assert_eq!(
            plan_freigeben(daten.path(), KETTE, None),
            Err(PlanFreigabeFehler::BereitsFreigegeben)
        );
        let gelesen = plan_freigabe_lesen(daten.path(), KETTE).unwrap().unwrap();
        assert_eq!(gelesen, erst);
    }

    #[test]
    fn plan_datei_schreiben_schwaerzt_geheimnisse() {
        let daten = tempfile::tempdir().unwrap();
        let pfad = plan_datei_schreiben(
            daten.path(),
            KETTE,
            &serde_json::json!({
                "titel": "Plan mit sk-1234567890abcdef1234567890",
                "tickets": []
            }),
        )
        .unwrap();
        let text = fs::read_to_string(&pfad).unwrap();
        assert!(!text.contains("sk-1234567890"), "{text}");
        assert!(text.contains("[geschwärzt:"), "{text}");
    }
}

#[cfg(test)]
mod cgroup_basis_tests {
    use super::cgroup_basis_gueltig;
    use std::path::Path;

    #[test]
    fn nur_kalnor_ordner_unter_sys_fs_cgroup() {
        assert!(cgroup_basis_gueltig(Path::new(
            "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/x.scope/kalnor"
        )));
        for falsch in [
            "/tmp/kalnor",
            "/sys/fs/cgroup/user.slice/fremd",
            "/sys/fs/cgroup/../tmp/kalnor",
            "sys/fs/cgroup/kalnor",
            "/sys/fs/cgroupx/kalnor",
        ] {
            assert!(!cgroup_basis_gueltig(Path::new(falsch)), "{falsch}");
        }
    }
}
