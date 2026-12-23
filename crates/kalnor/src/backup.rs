//! Konsistente SQLite-Sicherung (`VACUUM INTO`) und Restore-/Integritaetsprobe.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::cli::BackupArgs;
use crate::fehler::Fehler;
use crate::kette::dateien::{atomar_schreiben, ordner_anlegen, zufall_hex};
use crate::konfig::daten_verzeichnis_lesend;

const DB_NAMEN: [&str; 2] = ["ledger.sqlite", "extern-usage.sqlite"];
const TABELLEN: [&str; 4] = ["lauf", "ereignis", "kopf", "uebergang"];
const BUSY_TIMEOUT: Duration = Duration::from_secs(30);

/// Vertrag der Sicherung. Unbekannte Versionen oder Felder sind keine
/// Freigabe zum automatischen Ersetzen bzw. Loeschen eines Verzeichnisses.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    created_utc: String,
    state_dir: PathBuf,
    databases: Vec<DbEintrag>,
}

impl Manifest {
    /// Eine Teilsicherung darf den letzten Stand einer anderen Datenbank
    /// oder einer verschwundenen Ledger-Tabelle nicht verdraengen.
    fn deckt_ab(&self, alt: &Self) -> bool {
        alt.databases.iter().all(|db| {
            self.databases.iter().any(|neu| {
                neu.name == db.name && db.tables.keys().all(|name| neu.tables.contains_key(name))
            })
        })
    }
}

/// Metadaten einer gesicherten Datenbank.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DbEintrag {
    /// Dateiname der gesicherten Datenbank.
    pub name: String,
    /// Dateigröße in Bytes.
    pub size: u64,
    /// Hex-kodierter SHA-256-Hash der gesicherten Datei.
    pub sha256: String,
    /// Ergebnis von `PRAGMA integrity_check`.
    pub integrity: String,
    /// Zeilenzahlen je Tabelle.
    pub tables: BTreeMap<String, u64>,
}

/// Ergebnis eines Verifikationslaufs.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct VerifyBericht {
    /// Hex-kodierter SHA-256-Hash der geprüften Datenbankdatei.
    pub sha256: String,
    /// Ergebnis von `PRAGMA integrity_check`.
    pub integrity: String,
    /// Zeilenzahlen je Tabelle.
    pub tables: BTreeMap<String, u64>,
}

/// Prueft, ob ein Ordnername exakt `YYYY-MM-DD` entspricht.
fn ist_tagesordner(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

fn heutiger_tag_utc() -> String {
    let d = OffsetDateTime::now_utc().date();
    format!("{:04}-{:02}-{:02}", d.year(), d.month() as u8, d.day())
}

fn dir_0700(pfad: &Path) -> Result<(), String> {
    if !pfad.exists() {
        ordner_anlegen(pfad).map_err(|e| format!("Ordner {} anlegen: {e}", pfad.display()))?;
    }
    let meta = fs::symlink_metadata(pfad)
        .map_err(|e| format!("Ordner {} pruefen: {e}", pfad.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!("{} ist kein regulaerer Ordner", pfad.display()));
    }
    // Eine frei waehlbare, bestehende Wurzel kann auch fremde Daten enthalten.
    Ok(())
}

fn sha256_datei(pfad: &Path) -> Result<String, String> {
    let mut datei = File::open(pfad).map_err(|e| format!("{} oeffnen: {e}", pfad.display()))?;
    let mut hasher = Sha256::new();
    let mut puffer = [0_u8; 65_536];
    loop {
        let n = datei
            .read(&mut puffer)
            .map_err(|e| format!("{} lesen: {e}", pfad.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&puffer[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

fn oeffne_ro(pfad: &Path) -> Result<Connection, String> {
    let con = Connection::open_with_flags(
        pfad,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("SQLite {} oeffnen: {e}", pfad.display()))?;
    con.busy_timeout(BUSY_TIMEOUT)
        .map_err(|e| format!("SQLite busy_timeout: {e}"))?;
    Ok(con)
}

fn integrity_pruefen(pfad: &Path) -> Result<(), String> {
    let con = oeffne_ro(pfad)?;
    let mut stmt = con
        .prepare("PRAGMA integrity_check")
        .map_err(|e| format!("PRAGMA integrity_check: {e}"))?;
    let zeilen: Vec<String> = stmt
        .query_map([], |row| row.get(0))
        .map_err(|e| format!("PRAGMA integrity_check lesen: {e}"))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("PRAGMA integrity_check Zeile: {e}"))?;
    if zeilen.as_slice() != ["ok"] {
        return Err(format!(
            "PRAGMA integrity_check fehlgeschlagen fuer {}: {}",
            pfad.display(),
            zeilen.join("; ")
        ));
    }
    Ok(())
}

fn tabellen_zaehlen(pfad: &Path) -> Result<BTreeMap<String, u64>, String> {
    let con = oeffne_ro(pfad)?;
    let mut stmt = con
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .map_err(|e| format!("sqlite_master lesen: {e}"))?;
    let vorhanden: BTreeSet<String> = stmt
        .query_map([], |row| row.get(0))
        .map_err(|e| format!("Tabellenliste lesen: {e}"))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("Tabellenname lesen: {e}"))?;
    let mut counts = BTreeMap::new();
    for name in TABELLEN {
        if vorhanden.contains(name) {
            let sql = format!("SELECT COUNT(*) FROM \"{name}\"");
            let anzahl: i64 = con
                .query_row(&sql, [], |row| row.get(0))
                .map_err(|e| format!("Tabelle {name} zaehlen: {e}"))?;
            counts.insert(name.to_owned(), u64::try_from(anzahl).unwrap_or(0));
        }
    }
    Ok(counts)
}

fn regulare_datei_ohne_symlink(pfad: &Path) -> bool {
    fs::symlink_metadata(pfad).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
}

fn sicherer_basisname(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

struct TempOrdner {
    pfad: PathBuf,
    privat: bool,
}

impl Drop for TempOrdner {
    fn drop(&mut self) {
        if self.privat {
            let _ = fs::remove_dir_all(&self.pfad);
        }
    }
}

fn temp_ordner(root: &Path) -> Result<TempOrdner, String> {
    let zufall = zufall_hex(8).map_err(|e| format!("Temp-Ordner Name: {e}"))?;
    let pfad = root.join(format!(".kalnor-{}-{zufall}", std::process::id()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&pfad)
        .map_err(|e| format!("Temp-Ordner anlegen: {e}"))?;
    Ok(TempOrdner { pfad, privat: true })
}

fn sichere_datenbanken_in(
    state_dir: &Path,
    day_dir: &Path,
) -> Result<(Vec<DbEintrag>, String), String> {
    let mut entries = Vec::new();
    let mut sum_lines = String::new();

    for name in DB_NAMEN {
        let src = state_dir.join(name);
        match fs::symlink_metadata(&src) {
            Ok(m) if m.is_file() && m.len() > 0 => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            _ => return Err(format!("Ungueltige Datenbankquelle: {}", src.display())),
        }
        let dst = day_dir.join(name);
        let ziel_pfad = dst
            .to_str()
            .ok_or_else(|| format!("Pfad nicht UTF-8: {}", dst.display()))?;
        oeffne_ro(&src)?
            .execute("VACUUM INTO ?1", [ziel_pfad])
            .map_err(|e| format!("VACUUM INTO {}: {e}", src.display()))?;
        fs::set_permissions(&dst, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("Rechte {}: {e}", dst.display()))?;
        File::open(&dst)
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("Sicherung synchronisieren: {e}"))?;
        integrity_pruefen(&dst)?;
        let digest = sha256_datei(&dst)?;
        let size = fs::metadata(&dst)
            .map_err(|e| format!("Groesse {}: {e}", dst.display()))?
            .len();
        let tables = tabellen_zaehlen(&dst)?;
        sum_lines.push_str(&format!("{digest}  {name}\n"));
        entries.push(DbEintrag {
            name: name.to_owned(),
            size,
            sha256: digest,
            integrity: "ok".to_owned(),
            tables,
        });
    }

    if entries.is_empty() {
        return Err(format!(
            "Keine der erwarteten DBs in {} gefunden",
            state_dir.display()
        ));
    }
    Ok((entries, sum_lines))
}

/// Erstellt konsistente `VACUUM INTO`-Kopien inklusive `SHA256SUMS`, `manifest.json`
/// und Retention (`keep` neueste eigene Tagesordner).
///
/// # Errors
/// Bricht vor dem atomaren Austausch bei fremdem Ziel oder unvollstaendiger
/// Sicherung ab. Fehler nach der Publikation werden separat ausgewiesen.
pub fn backup_databases(
    state_dir: &Path,
    backup_root: Option<&Path>,
    keep: usize,
    stamp: Option<&str>,
) -> Result<PathBuf, String> {
    let root = backup_root
        .map(Path::to_path_buf)
        .unwrap_or_else(|| state_dir.join("backups"));
    let tag = match stamp {
        Some(s) => s.to_owned(),
        None => heutiger_tag_utc(),
    };
    if !ist_tagesordner(&tag) {
        return Err(format!("Ungueltiger Tagesordner: {tag}"));
    }

    dir_0700(&root)?;
    let wurzel = File::open(&root).map_err(|e| format!("Backup-Wurzel oeffnen: {e}"))?;
    wurzel
        .lock()
        .map_err(|e| format!("Backup-Wurzel sperren: {e}"))?;
    let ziel = root.join(&tag);
    let quelle = state_dir
        .canonicalize()
        .map_err(|e| format!("Quellordner: {e}"))?;
    let bisher = match fs::symlink_metadata(&ziel) {
        Ok(_) => Some(eigene_sicherung(&ziel, &quelle)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("Sicherungsziel pruefen: {e}")),
    };
    let mut staging = temp_ordner(&root)?;
    let day_dir = &staging.pfad;

    let (entries, sum_lines) = sichere_datenbanken_in(state_dir, day_dir)?;

    atomar_schreiben(&day_dir.join("SHA256SUMS"), sum_lines.as_bytes())
        .map_err(|e| format!("SHA256SUMS schreiben: {e}"))?;

    let created_utc = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|e| format!("Zeitstempel: {e}"))?;
    let manifest = Manifest {
        schema_version: 1,
        created_utc,
        state_dir: quelle.clone(),
        databases: entries,
    };
    let mut manifest_bytes =
        serde_json::to_vec_pretty(&manifest).map_err(|e| format!("Manifest JSON: {e}"))?;
    manifest_bytes.push(b'\n');
    atomar_schreiben(&day_dir.join("manifest.json"), &manifest_bytes)
        .map_err(|e| format!("manifest.json schreiben: {e}"))?;

    manifest_pruefen(day_dir)?;
    if let Some(alt) = &bisher {
        if !manifest.deckt_ab(alt) {
            return Err("Neue Sicherung ist unvollstaendig".to_owned());
        }
        if &eigene_sicherung(&ziel, &quelle)? != alt {
            return Err("Sicherungsziel wurde zwischenzeitlich geaendert".to_owned());
        }
    }
    publizieren(day_dir, &ziel, bisher.is_some())?;
    // Nach EXCHANGE zeigt der Temp-Name auf das alte, von aussen
    // erreichbare Ziel. Ab hier darf Drop niemals rekursiv loeschen.
    staging.privat = false;
    wurzel
        .sync_all()
        .map_err(|e| format!("Backup publiziert, Verzeichnis-Sync fehlgeschlagen: {e}"))?;
    if let Some(alt) = bisher {
        generation_entfernen(day_dir, &alt)?;
    }
    if keep > 0 {
        let staende = tagesordner(&root)?.into_iter().filter_map(|pfad| {
            let stand = eigene_sicherung(&pfad, &quelle).ok()?;
            Some((pfad, stand))
        });
        for (alt, bestand) in staende.skip(keep) {
            if alt != ziel && manifest.deckt_ab(&bestand) {
                generation_entfernen(&alt, &bestand)?;
            }
        }
    }
    Ok(ziel)
}

/// Ausschliesslich die Dateien der geprueften Generation entfernen. Auch
/// ein nach der Pruefung neu hinzugekommener Eintrag bleibt erhalten.
fn generation_entfernen(dir: &Path, bestand: &Manifest) -> Result<(), String> {
    use rustix::fs::{AtFlags, Mode, OFlags, open, unlinkat};
    let ordner = open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| format!("Alte Sicherung oeffnen: {e}"))?;
    if &manifest_pruefen(dir)? != bestand {
        return Err(format!(
            "Geaenderte Sicherung bleibt erhalten: {}",
            dir.display()
        ));
    }
    for name in bestand
        .databases
        .iter()
        .map(|db| db.name.as_str())
        .chain(["manifest.json", "SHA256SUMS"])
    {
        unlinkat(&ordner, name, AtFlags::empty())
            .map_err(|e| format!("Alte Sicherung bereinigen: {e}"))?;
    }
    fs::remove_dir(dir).map_err(|e| format!("Alten Sicherungsordner entfernen: {e}"))
}

/// Nur eine ganze Generation sichtbar machen. Kein Fallback ueber zwei
/// renames: Ein Abbruch dazwischen wuerde den letzten Tagesstand verbergen.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn publizieren(von: &Path, nach: &Path, ersetzen: bool) -> Result<(), String> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    let flags = if ersetzen {
        RenameFlags::EXCHANGE
    } else {
        RenameFlags::NOREPLACE
    };
    renameat_with(CWD, von, CWD, nach, flags)
        .map_err(|e| format!("Sicherung atomar publizieren: {e}"))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn publizieren(_: &Path, _: &Path, _: bool) -> Result<(), String> {
    Err("Atomarer Verzeichnistausch nicht unterstuetzt".to_owned())
}

fn eigene_sicherung(dir: &Path, quelle: &Path) -> Result<Manifest, String> {
    let manifest = manifest_pruefen(dir)?;
    if manifest.state_dir != quelle {
        return Err("Sicherung einer anderen Quelle bleibt erhalten".to_owned());
    }
    Ok(manifest)
}

fn tagesordner(root: &Path) -> Result<Vec<PathBuf>, String> {
    if !root.is_dir() {
        return Err(format!("Kein Backup-Ordner in {}", root.display()));
    }
    let mut kandidaten: Vec<PathBuf> = fs::read_dir(root)
        .map_err(|e| format!("Backup-Ordner lesen: {e}"))?
        .flatten()
        .filter_map(|e| {
            let pfad = e.path();
            let name = e.file_name();
            let name_str = name.to_str()?;
            if !ist_tagesordner(name_str) {
                return None;
            }
            let meta = fs::symlink_metadata(&pfad).ok()?;
            (meta.is_dir() && !meta.file_type().is_symlink()).then_some(pfad)
        })
        .collect();
    kandidaten.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    Ok(kandidaten)
}

/// Begrenzt Metadaten vor der Deserialisierung auch bei fremden Datumsordnern.
fn metadaten(pfad: &Path) -> Result<String, String> {
    const MAX: u64 = 64 * 1024;
    let mut text = String::new();
    File::open(pfad)
        .and_then(|f| f.take(MAX + 1).read_to_string(&mut text))
        .map_err(|e| format!("Metadaten lesen: {e}"))?;
    if text.len() as u64 > MAX {
        return Err("Zu grosse Sicherungsmetadaten".to_owned());
    }
    Ok(text)
}

/// Gleiche geschlossene Dateiliste fuer Restore, Tageswechsel und Retention.
fn manifest_pruefen(dir: &Path) -> Result<Manifest, String> {
    let dir_meta =
        fs::symlink_metadata(dir).map_err(|e| format!("Backup-Ordner {}: {e}", dir.display()))?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(format!(
            "Backup-Ordner {} ist kein regulaeres Verzeichnis",
            dir.display()
        ));
    }

    let sums_path = dir.join("SHA256SUMS");
    let manifest_path = dir.join("manifest.json");
    if !regulare_datei_ohne_symlink(&sums_path) || !regulare_datei_ohne_symlink(&manifest_path) {
        return Err(format!(
            "SHA256SUMS oder manifest.json fehlt in {}",
            dir.display()
        ));
    }

    let manifest: Manifest = serde_json::from_str(&metadaten(&manifest_path)?)
        .map_err(|e| format!("manifest.json ungueltig: {e}"))?;
    if manifest.schema_version != 1
        || manifest.state_dir.as_os_str().is_empty()
        || OffsetDateTime::parse(&manifest.created_utc, &Rfc3339).is_err()
    {
        return Err("Ungueltiges Sicherungsmanifest".to_owned());
    }
    let sums_text = metadaten(&sums_path)?;
    let mut erwartet: BTreeMap<String, String> = BTreeMap::new();
    for zeile in sums_text.lines() {
        if zeile.trim().is_empty() {
            continue;
        }
        let Some((digest, fname)) = zeile.split_once("  ") else {
            return Err("Ungueltige Zeile in SHA256SUMS".to_owned());
        };
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("Ungueltige SHA-256-Pruefsumme fuer {fname}"));
        }
        if !sicherer_basisname(fname) {
            return Err(format!("Ungueltiger Dateiname in SHA256SUMS: {fname}"));
        }
        if erwartet
            .insert(fname.to_owned(), digest.to_ascii_lowercase())
            .is_some()
        {
            return Err(format!("Doppelter Eintrag in SHA256SUMS: {fname}"));
        }
    }
    if erwartet.is_empty() {
        return Err("SHA256SUMS ist leer".to_owned());
    }

    for db in &manifest.databases {
        if !DB_NAMEN.contains(&db.name.as_str())
            || db.integrity != "ok"
            || erwartet.remove(&db.name).as_ref() != Some(&db.sha256)
        {
            return Err("Manifest und SHA256SUMS widersprechen sich".to_owned());
        }
        let src = dir.join(&db.name);
        let meta = fs::symlink_metadata(&src).map_err(|e| format!("Sicherungsdatei fehlt: {e}"))?;
        if !meta.is_file() || meta.len() != db.size || db.size == 0 {
            return Err(format!("Ungueltige Sicherungsdatei: {}", src.display()));
        }
    }
    if !erwartet.is_empty()
        || fs::read_dir(dir).map_err(|e| e.to_string())?.count() != manifest.databases.len() + 2
    {
        return Err("Dateibestand weicht vom Manifest ab".to_owned());
    }
    Ok(manifest)
}

/// Prueft Manifest, Pruefsummen und SQLite-Inhalt auf einer isolierten Kopie.
///
/// # Errors
/// Lehnt unvollstaendige, mehrdeutige oder beschaedigte Sicherungen ab.
pub fn verify_backup(
    backup_dir: Option<&Path>,
    backup_root: &Path,
) -> Result<(PathBuf, BTreeMap<String, VerifyBericht>), String> {
    let dir = match backup_dir {
        Some(p) => p.to_path_buf(),
        None => tagesordner(backup_root)?
            .into_iter()
            .find(|p| {
                ["manifest.json", "SHA256SUMS", DB_NAMEN[0], DB_NAMEN[1]]
                    .iter()
                    .any(|name| fs::symlink_metadata(p.join(name)).is_ok())
            })
            .ok_or_else(|| format!("Kein Backup-Ordner in {}", backup_root.display()))?,
    };
    let manifest = manifest_pruefen(&dir)?;
    let tmp = temp_ordner(&std::env::temp_dir())?;
    let mut verified = BTreeMap::new();
    for db in manifest.databases {
        let fname = db.name;
        let soll_hash = db.sha256;
        let src = dir.join(&fname);
        let restored = tmp.pfad.join(&fname);
        fs::copy(&src, &restored).map_err(|e| format!("{} kopieren: {e}", src.display()))?;
        let ist_hash = sha256_datei(&restored)?;
        if ist_hash != soll_hash {
            return Err(format!(
                "SHA-256-Abweichung fuer {fname}: {ist_hash} != {soll_hash}"
            ));
        }
        integrity_pruefen(&restored)?;
        let tables = tabellen_zaehlen(&restored)?;
        if tables != db.tables {
            return Err(format!("Tabellenstand weicht vom Manifest ab: {fname}"));
        }
        verified.insert(
            fname,
            VerifyBericht {
                sha256: ist_hash,
                integrity: "ok".to_owned(),
                tables,
            },
        );
    }

    Ok((dir, verified))
}

/// CLI-Einstieg fuer `kalnor backup`.
///
/// # Errors
///
/// Gibt Fehler beim Ermitteln des Datenordners oder beim Ausführen von Backup bzw.
/// Verifikation zurück.
pub fn ausfuehren(args: BackupArgs) -> Result<i32, Fehler> {
    let state_dir = match args.state_dir {
        Some(p) => p,
        None => daten_verzeichnis_lesend()?,
    };
    let backup_root = args
        .backup_root
        .unwrap_or_else(|| state_dir.join("backups"));

    if args.verify {
        match verify_backup(args.backup_dir.as_deref(), &backup_root) {
            Ok((dir, databases)) => {
                if args.json {
                    println!(
                        "{}",
                        json!({"ok": true, "backup_dir": dir, "databases": databases})
                    );
                } else {
                    println!(
                        "backup verify ok: {} ({} DBs geprueft)",
                        dir.display(),
                        databases.len()
                    );
                }
                return Ok(0);
            }
            Err(fehler) => {
                if args.json {
                    eprintln!("{}", json!({"ok": false, "error": fehler}));
                    return Ok(1);
                }
                return Err(Fehler::Io(std::io::Error::other(fehler)));
            }
        }
    }

    match backup_databases(&state_dir, Some(&backup_root), args.keep, None) {
        Ok(dir) => {
            if args.json {
                println!("{}", json!({"ok": true, "backup_dir": dir}));
            } else {
                println!("backup ok: {}", dir.display());
            }
            Ok(0)
        }
        Err(fehler) => {
            if args.json {
                eprintln!("{}", json!({"ok": false, "error": fehler}));
                return Ok(1);
            }
            Err(Fehler::Io(std::io::Error::other(fehler)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modus(pfad: &Path) -> u32 {
        fs::metadata(pfad).unwrap().permissions().mode() & 0o7777
    }

    fn lege_test_dbs_an(state: &Path) {
        fs::create_dir_all(state).unwrap();
        let ledger = state.join("ledger.sqlite");
        let con = Connection::open(&ledger).unwrap();
        con.execute_batch(
            "CREATE TABLE lauf (id TEXT PRIMARY KEY);
             CREATE TABLE ereignis (id INTEGER PRIMARY KEY);
             CREATE TABLE kopf (id TEXT PRIMARY KEY);
             CREATE TABLE uebergang (id INTEGER PRIMARY KEY);
             INSERT INTO lauf (id) VALUES ('r1'), ('r2');
             INSERT INTO ereignis (id) VALUES (1), (2), (3);",
        )
        .unwrap();

        let ext = state.join("extern-usage.sqlite");
        let con2 = Connection::open(&ext).unwrap();
        con2.execute_batch(
            "CREATE TABLE archive_rows (maschine TEXT); INSERT INTO archive_rows VALUES ('m1');",
        )
        .unwrap();
    }

    #[test]
    fn backup_und_verify_erzeugen_sichere_kopien() {
        let t = tempfile::tempdir().unwrap();
        let state = t.path().join("state");
        lege_test_dbs_an(&state);

        let dir = backup_databases(&state, None, 7, Some("2026-11-25")).unwrap();
        assert_eq!(dir, state.join("backups/2026-11-25"));
        assert_eq!(modus(&state.join("backups")), 0o700);
        assert_eq!(modus(&dir), 0o700);
        assert_eq!(modus(&dir.join("ledger.sqlite")), 0o600);
        assert_eq!(modus(&dir.join("extern-usage.sqlite")), 0o600);
        assert_eq!(modus(&dir.join("SHA256SUMS")), 0o600);
        assert_eq!(modus(&dir.join("manifest.json")), 0o600);

        let (geprueft, dbs) = verify_backup(Some(&dir), &state.join("backups")).unwrap();
        assert_eq!(geprueft, dir);
        assert_eq!(dbs["ledger.sqlite"].integrity, "ok");
        assert_eq!(dbs["ledger.sqlite"].tables.get("lauf"), Some(&2));
        assert_eq!(dbs["ledger.sqlite"].tables.get("ereignis"), Some(&3));
        assert_eq!(dbs["extern-usage.sqlite"].integrity, "ok");
    }

    #[test]
    fn verify_meldet_ein_byte_korruption() {
        let t = tempfile::tempdir().unwrap();
        let state = t.path().join("state");
        lege_test_dbs_an(&state);
        let dir = backup_databases(&state, None, 7, Some("2026-11-25")).unwrap();
        let db = dir.join("extern-usage.sqlite");
        let mut bytes = fs::read(&db).unwrap();
        bytes[100] ^= 0xff;
        fs::write(&db, bytes).unwrap();
        let err = verify_backup(Some(&dir), &state.join("backups")).unwrap_err();
        assert!(err.contains("SHA-256-Abweichung"), "{err}");
    }

    #[test]
    fn verify_lehnt_pfadtraversal_in_sha256sums_ab() {
        let t = tempfile::tempdir().unwrap();
        let state = t.path().join("state");
        lege_test_dbs_an(&state);
        let dir = backup_databases(&state, None, 7, Some("2026-11-25")).unwrap();
        let null_hash = "0".repeat(64);
        fs::write(
            dir.join("SHA256SUMS"),
            format!("{null_hash}  ../evil.sqlite\n"),
        )
        .unwrap();
        let err = verify_backup(Some(&dir), &state.join("backups")).unwrap_err();
        assert!(err.contains("Dateiname"), "{err}");
    }

    #[test]
    fn retention_loescht_nur_aelteste_tagesordner() {
        let t = tempfile::tempdir().unwrap();
        let state = t.path().join("state");
        lege_test_dbs_an(&state);
        let root = state.join("backups");
        fs::create_dir_all(root.join("fremd-ordner")).unwrap();
        backup_databases(&state, None, 2, Some("2026-11-20")).unwrap();
        backup_databases(&state, None, 2, Some("2026-11-21")).unwrap();
        backup_databases(&state, None, 2, Some("2026-11-22")).unwrap();

        assert!(!root.join("2026-11-20").exists());
        assert!(root.join("2026-11-21").is_dir());
        assert!(root.join("2026-11-22").is_dir());
        assert!(root.join("fremd-ordner").is_dir());
    }

    #[test]
    fn retention_und_ersatz_schuetzen_fremde_und_gemischte_tagesordner() {
        let t = tempfile::tempdir().unwrap();
        let state = t.path().join("state");
        let andere = t.path().join("andere");
        let root = t.path().join("geteilt");
        lege_test_dbs_an(&state);
        lege_test_dbs_an(&andere);
        let fremd = root.join("2026-11-18");
        fs::create_dir_all(&fremd).unwrap();
        fs::write(fremd.join("wichtig"), b"bleibt").unwrap();
        let fremde_db = backup_databases(&andere, Some(&root), 0, Some("2026-11-19")).unwrap();
        let gemischt = backup_databases(&state, Some(&root), 0, Some("2026-11-20")).unwrap();
        fs::write(gemischt.join("privat"), b"bleibt").unwrap();
        let eigenes = backup_databases(&state, Some(&root), 0, Some("2026-11-21")).unwrap();
        let link = root.join("2026-11-22");
        std::os::unix::fs::symlink(&fremd, &link).unwrap();
        for tag in ["2026-11-18", "2026-11-19", "2026-11-20", "2026-11-22"] {
            assert!(backup_databases(&state, Some(&root), 1, Some(tag)).is_err());
        }
        backup_databases(&state, Some(&root), 1, Some("2026-11-23")).unwrap();
        assert!(!eigenes.exists());
        assert_eq!(fs::read(fremd.join("wichtig")).unwrap(), b"bleibt");
        assert_eq!(fs::read(gemischt.join("privat")).unwrap(), b"bleibt");
        assert!(link.is_symlink());
        verify_backup(Some(&fremde_db), &root).unwrap();
    }

    #[test]
    fn defekte_zweite_quelle_laesst_die_gesamte_generation_unveraendert() {
        let t = tempfile::tempdir().unwrap();
        let state = t.path().join("state");
        lege_test_dbs_an(&state);
        let root = state.join("backups");
        let sichern = || backup_databases(&state, None, 1, Some("2026-11-25"));
        let dir = sichern().unwrap();
        let inhalt = || {
            ["manifest.json", "SHA256SUMS", DB_NAMEN[0], DB_NAMEN[1]]
                .map(|name| fs::read(dir.join(name)).unwrap())
        };
        let vorher = inhalt();
        Connection::open(state.join(DB_NAMEN[0]))
            .unwrap()
            .execute("DELETE FROM lauf", [])
            .unwrap();
        let zweite = state.join(DB_NAMEN[1]);
        let original = fs::read(&zweite).unwrap();
        fs::write(&zweite, b"keine SQLite-Datenbank").unwrap();
        assert!(sichern().is_err());
        assert!(backup_databases(&state, None, 1, Some("2026-11-26")).is_err());
        assert_eq!(inhalt(), vorher);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert_eq!(
            verify_backup(None, &root).unwrap().1[DB_NAMEN[0]].tables["lauf"],
            2
        );
        fs::remove_file(&zweite).unwrap();
        assert!(sichern().is_err());
        assert_eq!(inhalt(), vorher);
        fs::write(&zweite, original).unwrap();
        assert_eq!(sichern().unwrap(), dir);
        assert_eq!(
            verify_backup(None, &root).unwrap().1[DB_NAMEN[0]].tables["lauf"],
            0
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    }

    #[test]
    fn restore_bindet_datenbanken_und_metadaten_an_das_manifest() {
        let t = tempfile::tempdir().unwrap();
        let state = t.path().join("state");
        lege_test_dbs_an(&state);
        let root = state.join("backups");
        let dir = backup_databases(&state, None, 0, Some("2026-11-25")).unwrap();
        let pfad = dir.join("manifest.json");
        let m: serde_json::Value = serde_json::from_slice(&fs::read(&pfad).unwrap()).unwrap();
        for (feld, neu) in [
            ("/schema_version", json!(2)),
            ("/databases/0/name", json!("../x")),
            ("/databases/0/size", json!(42)),
            ("/databases/0/tables/lauf", json!(17)),
            ("/databases/0/sha256", json!("0".repeat(64))),
            ("/databases/1", m["databases"][0].clone()),
        ] {
            let mut defekt = m.clone();
            *defekt.pointer_mut(feld).unwrap() = neu;
            fs::write(&pfad, serde_json::to_vec(&defekt).unwrap()).unwrap();
            assert!(verify_backup(None, &root).is_err(), "{feld}");
        }
        fs::write(&pfad, serde_json::to_vec(&m).unwrap()).unwrap();
        let sums = dir.join("SHA256SUMS");
        let zeilen = fs::read_to_string(&sums).unwrap();
        fs::remove_file(dir.join(DB_NAMEN[0])).unwrap();
        fs::write(sums, zeilen.lines().nth(1).unwrap()).unwrap();
        assert!(verify_backup(None, &root).is_err());
        fs::remove_file(state.join(DB_NAMEN[1])).unwrap();
        let einzeln = backup_databases(&state, None, 0, Some("2026-11-26")).unwrap();
        assert_eq!(verify_backup(Some(&einzeln), &root).unwrap().1.len(), 1);
    }

    #[test]
    fn teilstand_und_geaenderter_altordner_verdraengen_keine_daten() {
        let t = tempfile::tempdir().unwrap();
        let state = t.path().join("state");
        lege_test_dbs_an(&state);
        let tag = Some("2026-11-25");
        let alt = backup_databases(&state, None, 1, tag).unwrap();
        let bestand = manifest_pruefen(&alt).unwrap();
        let ledger = state.join(DB_NAMEN[0]);
        fs::write(&ledger, []).unwrap();
        assert!(backup_databases(&state, None, 1, tag).is_err());
        Connection::open(&ledger)
            .unwrap()
            .execute("CREATE TABLE sonstiges(x)", [])
            .unwrap();
        assert!(backup_databases(&state, None, 1, tag).is_err());
        fs::remove_file(ledger).unwrap();
        backup_databases(&state, None, 1, Some("2026-11-26")).unwrap();
        verify_backup(Some(&alt), &state.join("backups")).unwrap();
        fs::write(alt.join("fremd"), "bleibt").unwrap();
        assert!(generation_entfernen(&alt, &bestand).is_err());
        assert_eq!(fs::read(alt.join("fremd")).unwrap(), b"bleibt");
        assert!(alt.join(DB_NAMEN[0]).exists());
    }

    #[test]
    fn fehlende_quell_dbs_ergeben_fehler() {
        let t = tempfile::tempdir().unwrap();
        let leer = t.path().join("leer");
        fs::create_dir_all(&leer).unwrap();
        let err = backup_databases(&leer, None, 7, Some("2026-11-25")).unwrap_err();
        assert!(err.contains("Keine der erwarteten DBs"), "{err}");
    }
}
