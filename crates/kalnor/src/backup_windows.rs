use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, MAIN_DB};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::cli::BackupArgs;
use crate::fehler::Fehler;
use crate::wissen::windows::Wurzel;

const DB_NAMEN: [&str; 2] = ["ledger.sqlite", "extern-usage.sqlite"];
const TABELLEN: [&str; 4] = ["lauf", "ereignis", "kopf", "uebergang"];
const MAX_METADATEN: u64 = 64 * 1024;
const MAX_DB: u64 = 256 * 1024 * 1024;
const MAX_ORDNEREINTRAEGE: usize = 4096;
const SQLITE_FRIST: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
struct Manifest {
    schema_version: u32,
    databases: Vec<ManifestDb>,
}

#[derive(Deserialize)]
struct ManifestDb {
    name: String,
    size: u64,
    sha256: String,
    integrity: String,
    tables: BTreeMap<String, u64>,
}

#[derive(Debug, Serialize)]
struct VerifyBericht {
    sha256: String,
    integrity: &'static str,
    tables: BTreeMap<String, u64>,
}

fn datei_lesen(wurzel: &Wurzel, name: &str, grenze: u64) -> Result<Vec<u8>, String> {
    let mut datei = wurzel
        .oeffne_datei(Path::new(name))
        .map_err(|_| format!("{name}: keine sicher lesbare NTFS-Datei"))?;
    let groesse = datei
        .metadata()
        .map_err(|_| format!("{name}: Groesse unbekannt"))?
        .len();
    if groesse == 0 || groesse > grenze {
        return Err(format!(
            "{name}: ungueltige Dateigroesse (maximal {grenze} Bytes)"
        ));
    }
    let laenge = usize::try_from(groesse).map_err(|_| format!("{name}: Datei zu gross"))?;
    let mut daten = Vec::new();
    daten
        .try_reserve_exact(laenge)
        .map_err(|_| format!("{name}: kein Speicher verfuegbar"))?;
    daten.resize(laenge, 0);
    datei
        .read_exact(&mut daten)
        .map_err(|_| format!("{name}: Datei nicht lesbar"))?;
    if datei
        .read(&mut [0])
        .map_err(|_| format!("{name}: Datei nicht lesbar"))?
        != 0
    {
        return Err(format!(
            "{name}: Dateigroesse hat sich beim Lesen geaendert"
        ));
    }
    Ok(daten)
}

fn pruefsummen(text: &[u8]) -> Result<BTreeMap<&str, &str>, String> {
    let text = std::str::from_utf8(text).map_err(|_| "SHA256SUMS ist kein UTF-8")?;
    let mut summen = BTreeMap::new();
    for zeile in text.lines().filter(|s| !s.trim().is_empty()) {
        let (hash, name) = zeile
            .split_once("  ")
            .ok_or("Ungueltige Zeile in SHA256SUMS")?;
        if !DB_NAMEN.contains(&name)
            || hash.len() != 64
            || !hash.bytes().all(|b| b.is_ascii_hexdigit())
            || summen.insert(name, hash).is_some()
        {
            return Err("Ungueltiger oder doppelter Eintrag in SHA256SUMS".to_owned());
        }
    }
    if summen.is_empty() {
        return Err("SHA256SUMS ist leer".to_owned());
    }
    Ok(summen)
}

fn pruefe_sqlite(daten: &[u8]) -> Result<BTreeMap<String, u64>, String> {
    // VACUUM INTO liefert eine eigenstaendige Datenbank ohne WAL. Eine
    // Datei, die WAL benoetigen kann, ist kein vollstaendiges Backup.
    if !daten.starts_with(b"SQLite format 3\0") || daten.get(18..20) != Some(&[1, 1]) {
        return Err("Keine eigenstaendige SQLite-Sicherung ohne WAL".to_owned());
    }
    let pruefe = || -> rusqlite::Result<_> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA trusted_schema=OFF;")?;
        db.deserialize_read_exact(MAIN_DB, daten, daten.len(), true)?;
        db.execute_batch("PRAGMA query_only=ON;")?;
        let start = Instant::now();
        db.progress_handler(10_000, Some(move || start.elapsed() >= SQLITE_FRIST))?;
        let mut integritaet = db.prepare("PRAGMA integrity_check(1)")?;
        let mut zeilen = integritaet.query([])?;
        let ok = zeilen
            .next()?
            .is_some_and(|z| z.get::<_, String>(0).is_ok_and(|s| s == "ok"))
            && zeilen.next()?.is_none();
        if !ok {
            return Ok(None);
        }

        let mut tabellen = BTreeMap::new();
        for name in TABELLEN {
            let typ = db.query_row(
                "SELECT type FROM pragma_table_list WHERE schema = 'main' AND name = ?1",
                [name],
                |zeile| zeile.get::<_, String>(0),
            );
            match typ {
                Err(rusqlite::Error::QueryReturnedNoRows) => continue,
                Ok(typ) if typ == "table" => {}
                Ok(_) => return Ok(None),
                Err(fehler) => return Err(fehler),
            }
            let anzahl =
                db.query_row(&format!("SELECT COUNT(*) FROM main.\"{name}\""), [], |z| {
                    z.get::<_, i64>(0)
                })?;
            let Ok(anzahl) = u64::try_from(anzahl) else {
                return Ok(None);
            };
            tabellen.insert(name.to_owned(), anzahl);
        }
        Ok(Some(tabellen))
    };
    pruefe()
        .ok()
        .flatten()
        .ok_or_else(|| "SQLite-Integritaetspruefung fehlgeschlagen".to_owned())
}

fn sha256(daten: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(daten) {
        write!(&mut hex, "{byte:02x}").expect("Schreiben in String");
    }
    hex
}

fn verify(wurzel: &Wurzel) -> Result<BTreeMap<String, VerifyBericht>, String> {
    let sums = datei_lesen(wurzel, "SHA256SUMS", MAX_METADATEN)?;
    let summen = pruefsummen(&sums)?;
    let manifest: Manifest =
        serde_json::from_slice(&datei_lesen(wurzel, "manifest.json", MAX_METADATEN)?)
            .map_err(|_| "Ungueltiges manifest.json")?;
    if manifest.schema_version != 1 || manifest.databases.len() != summen.len() {
        return Err("Manifest und SHA256SUMS stimmen nicht ueberein".to_owned());
    }
    let mut eintraege = BTreeMap::new();
    for eintrag in manifest.databases {
        let hash = summen
            .get(eintrag.name.as_str())
            .ok_or("Unerwartete Datenbank im Manifest")?;
        if eintrag.integrity != "ok"
            || !hash.eq_ignore_ascii_case(&eintrag.sha256)
            || eintraege.insert(eintrag.name.clone(), eintrag).is_some()
        {
            return Err("Ungueltiger oder doppelter Datenbankeintrag im Manifest".to_owned());
        }
    }

    let mut bericht = BTreeMap::new();
    for (name, eintrag) in eintraege {
        let daten = datei_lesen(wurzel, &name, MAX_DB)?;
        let sha256 = sha256(&daten);
        if daten.len() as u64 != eintrag.size || !sha256.eq_ignore_ascii_case(&eintrag.sha256) {
            return Err(format!("{name}: Groesse oder SHA-256 weicht ab"));
        }
        let tables = pruefe_sqlite(&daten)?;
        if tables != eintrag.tables {
            return Err(format!("{name}: Tabellenzaehler weichen vom Manifest ab"));
        }
        bericht.insert(
            name,
            VerifyBericht {
                sha256,
                integrity: "ok",
                tables,
            },
        );
    }
    Ok(bericht)
}

fn sichere_wurzel(pfad: &Path) -> Result<Wurzel, String> {
    let pfad = std::path::absolute(pfad).map_err(|_| "Ungueltiger Backup-Pfad")?;
    Wurzel::oeffnen(&pfad)
        .map_err(|_| "Backup-Ordner ist kein sicherer lokaler NTFS-Pfad".to_owned())
}

fn ist_tagesordner(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

fn juengster(mut wurzel: Wurzel) -> Result<Wurzel, String> {
    let mut budget = MAX_ORDNEREINTRAEGE;
    let mut puffer = tarseer_nt::Buffer::default();
    let name = wurzel
        .liste_wurzel(&mut budget, &mut puffer, true)
        .map_err(|_| "Backup-Wurzel konnte nicht begrenzt aufgelistet werden")?
        .into_iter()
        .filter(|e| e.name.to_str().is_some_and(ist_tagesordner))
        .filter(|e| e.ordner || e.reparse)
        .map(|e| e.name)
        .max()
        .ok_or("Kein Tagesordner vorhanden")?;
    sichere_wurzel(&wurzel.pfad().join(name))
}

fn pruef_ordner(args: &BackupArgs) -> Result<Wurzel, String> {
    if let Some(dir) = &args.backup_dir {
        return sichere_wurzel(dir);
    }
    let root = args
        .backup_root
        .clone()
        .or_else(|| {
            args.state_dir
                .clone()
                .or_else(|| {
                    std::env::var_os("KALNOR_DATA")
                        .filter(|p| !p.is_empty())
                        .map(PathBuf::from)
                })
                .map(|dir| dir.join("backups"))
        })
        .ok_or("Backup-Verzeichnis angeben oder KALNOR_DATA setzen")?;
    juengster(sichere_wurzel(&root)?)
}

/// Windows-Einstieg: vorhandenes Backup pruefen. Erstellen bleibt gesperrt.
pub fn ausfuehren(args: BackupArgs) -> Result<i32, Fehler> {
    let ergebnis = if args.verify {
        pruef_ordner(&args)
            .and_then(|wurzel| verify(&wurzel).map(|dbs| (wurzel.pfad().to_path_buf(), dbs)))
    } else {
        Err("Backup-Erstellung ist unter Windows ohne abgesicherten SQLite-Dateizugriff nicht verfuegbar. Vorhandene Backups lassen sich mit --verify pruefen.".to_owned())
    };
    match ergebnis {
        Ok((dir, databases)) => {
            if args.json {
                println!(
                    "{}",
                    json!({"ok": true, "backup_dir": dir, "databases": databases})
                );
            } else {
                println!("Backup geprueft ({} DBs).", databases.len());
            }
            Ok(0)
        }
        Err(fehler) if args.json => {
            eprintln!("{}", json!({"ok": false, "error": fehler}));
            Ok(1)
        }
        Err(fehler) => Err(Fehler::Io(io::Error::other(fehler))),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn pruefbestand() -> (tempfile::TempDir, PathBuf, Vec<u8>) {
        let test = tempfile::tempdir().unwrap();
        let tag = test.path().join("2026-11-26");
        fs::create_dir(&tag).unwrap();
        let quelle = test.path().join("quelle.sqlite");
        let sqlite = Connection::open(&quelle).unwrap();
        sqlite
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE lauf(x INTEGER); INSERT INTO lauf VALUES(1), (2);",
            )
            .unwrap();
        assert!(quelle.with_extension("sqlite-wal").is_file());
        let ziel = tag.join("ledger.sqlite");
        sqlite
            .execute("VACUUM INTO ?1", [ziel.to_str().unwrap()])
            .unwrap();
        let daten = fs::read(ziel).unwrap();
        let hash = sha256(&daten);
        fs::write(tag.join("SHA256SUMS"), format!("{hash}  ledger.sqlite\n")).unwrap();
        fs::write(
            tag.join("manifest.json"),
            json!({
                "schema_version": 1, "created_utc": "2026-11-26T00:00:00Z",
                "databases": [{
                    "name": "ledger.sqlite", "size": daten.len(), "sha256": hash,
                    "integrity": "ok", "tables": {"lauf": 2}
                }]
            })
            .to_string(),
        )
        .unwrap();
        (test, tag, daten)
    }

    #[test]
    fn verify_prueft_wal_snapshot_ohne_den_bestand_zu_veraendern() {
        let (test, tag, daten) = pruefbestand();
        let wurzel = juengster(sichere_wurzel(test.path()).unwrap()).unwrap();
        let manifest = fs::read(tag.join("manifest.json")).unwrap();
        let sums = fs::read(tag.join("SHA256SUMS")).unwrap();
        let bericht = verify(&wurzel).unwrap();
        assert_eq!(bericht["ledger.sqlite"].tables["lauf"], 2);
        assert_eq!(fs::read(tag.join("ledger.sqlite")).unwrap(), daten);
        assert_eq!(fs::read(tag.join("manifest.json")).unwrap(), manifest);
        assert_eq!(fs::read(tag.join("SHA256SUMS")).unwrap(), sums);
        assert_eq!(fs::read_dir(&tag).unwrap().count(), 3);
    }

    #[test]
    fn verify_lehnt_manipulierte_metadaten_und_dateien_ab() {
        let (_test, tag, mut daten) = pruefbestand();
        let wurzel = sichere_wurzel(&tag).unwrap();
        let manifest_pfad = tag.join("manifest.json");
        let original = fs::read(&manifest_pfad).unwrap();
        let mut manifest: serde_json::Value = serde_json::from_slice(&original).unwrap();
        manifest["databases"][0]["tables"]["lauf"] = json!(3);
        fs::write(&manifest_pfad, manifest.to_string()).unwrap();
        assert!(verify(&wurzel).unwrap_err().contains("Tabellenzaehler"));
        manifest["databases"][0]["name"] = json!("ledger.sqlite:stream");
        fs::write(&manifest_pfad, manifest.to_string()).unwrap();
        assert!(
            verify(&wurzel)
                .unwrap_err()
                .contains("Unerwartete Datenbank")
        );
        fs::write(&manifest_pfad, original).unwrap();

        let sums_pfad = tag.join("SHA256SUMS");
        let sums = fs::read(&sums_pfad).unwrap();
        fs::write(&sums_pfad, [sums.as_slice(), sums.as_slice()].concat()).unwrap();
        assert!(verify(&wurzel).unwrap_err().contains("doppelter Eintrag"));
        fs::write(&sums_pfad, sums).unwrap();

        daten[0] ^= 1;
        fs::write(tag.join("ledger.sqlite"), &daten).unwrap();
        assert!(verify(&wurzel).unwrap_err().contains("SHA-256"));
        assert_eq!(fs::read(tag.join("ledger.sqlite")).unwrap(), daten);
    }

    #[test]
    fn verify_lehnt_hardlink_reparse_und_konkurrierenden_schreiber_ab() {
        let (test, tag, daten) = pruefbestand();
        let db = tag.join("ledger.sqlite");
        let alias = test.path().join("alias.sqlite");
        fs::hard_link(&db, &alias).unwrap();
        let wurzel = sichere_wurzel(&tag).unwrap();
        assert!(
            verify(&wurzel)
                .unwrap_err()
                .contains("keine sicher lesbare")
        );
        drop(wurzel);
        fs::remove_file(alias).unwrap();

        let schreiber = fs::OpenOptions::new().write(true).open(&db).unwrap();
        let wurzel = sichere_wurzel(&tag).unwrap();
        assert!(
            verify(&wurzel)
                .unwrap_err()
                .contains("keine sicher lesbare")
        );
        drop(schreiber);
        assert_eq!(verify(&wurzel).unwrap()["ledger.sqlite"].tables["lauf"], 2);
        let leser = wurzel.oeffne_datei(Path::new("ledger.sqlite")).unwrap();
        assert!(fs::OpenOptions::new().write(true).open(&db).is_err());
        assert!(fs::rename(&db, tag.join("verschoben.sqlite")).is_err());
        drop(leser);
        drop(wurzel);

        let verweis = test.path().join("2026-11-27");
        junction::create(&tag, &verweis).unwrap();
        assert!(sichere_wurzel(&verweis).is_err());
        assert!(juengster(sichere_wurzel(test.path()).unwrap()).is_err());
        junction::delete(verweis).unwrap();
        assert_eq!(fs::read(db).unwrap(), daten);
    }

    #[test]
    fn verify_dateigroesse_und_wal_header_sind_begrenzt() {
        let (_test, tag, mut daten) = pruefbestand();
        let wurzel = sichere_wurzel(&tag).unwrap();
        let name = "ledger.sqlite";
        let n = daten.len() as u64;
        assert!(datei_lesen(&wurzel, name, n - 1).is_err());
        assert_eq!(datei_lesen(&wurzel, name, n).unwrap(), daten);
        assert_eq!(datei_lesen(&wurzel, name, n + 1).unwrap(), daten);
        daten[18] = 2;
        assert!(pruefe_sqlite(&daten).unwrap_err().contains("ohne WAL"));
        fs::write(
            tag.join("manifest.json"),
            vec![b' '; MAX_METADATEN as usize + 1],
        )
        .unwrap();
        assert!(verify(&wurzel).unwrap_err().contains("Dateigroesse"));
    }
}
