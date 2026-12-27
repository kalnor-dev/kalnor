//! Verbrauch ausserhalb von Kalnor: liest optional (nur nach explizitem Opt-In)
//! die Sitzungsdateien interaktiver Claude-Code- und Codex-Sitzungen inkrementell
//! in einen eigenen Index.
//!
//! Opt-In: Standardmaessig deaktiviert (`Wurzeln::aus_umgebung()` liefert keine Pfade).
//! Aktivierung ausschliesslich ueber `KALNOR_IMPORT_EXTERNAL_USAGE=1` oder
//! `"import_external_usage": true` in `<KALNOR_CONFIG>/sources.json`.
//!
//! Datenschutz: Aus den Zeilen werden nur Usage-Zaehler, Modell, Zeitstempel,
//! Sitzungs-ID und Request-ID gelesen. Texte, Pfade und Inhalte werden weder
//! geparst noch gespeichert (die Strukturen kennen diese Felder nicht).
//! Der Index speichert keine Pfade: Der Lese-Offset je Quelldatei haengt an
//! einem SHA-256 des Pfads (Projektordnernamen kodieren Arbeitsverzeichnisse).
//!
//! Dedupe-Regeln:
//! - Claude Code schreibt je Inhaltsblock eine Zeile derselben Anfrage (gleiche
//!   `requestId`, Usage waechst beim Streaming). Je `requestId` zaehlt genau
//!   EINE Anfrage; je Zaehler gilt der hoechste gesehene Stand. Der Schluessel
//!   gilt global ueber alle Dateien (fortgesetzte Sitzungen kopieren Historie).
//! - Codex meldet je API-Aufruf ein `token_count`-Event mit `last_token_usage`.
//!   Wiederholt sich der kumulative Stand (`total_token_usage`) oder
//!   Zeitstempel und Werte unveraendert, ist es ein Duplikat und zaehlt nicht.
//! - Sitzungen, die Kalnor selbst gestartet hat (`run_started.session_id`),
//!   stehen im Ledger und werden bei der Abfrage ausgeschlossen.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

/// Quellenname der Claude-Code-Sitzungen.
pub const QUELLE_CLAUDE: &str = "claude_code";
/// Quellenname der Codex-CLI-Sitzungen.
pub const QUELLE_CODEX: &str = "codex_cli";

/// Wurzelordner der Sitzungsdateien; `None` heisst nicht vorhanden.
#[derive(Debug, Clone, Default)]
pub struct Wurzeln {
    /// Ordner mit Claude-Code-Projekt-Sitzungsdateien.
    pub claude_projekte: Option<PathBuf>,
    /// Ordner mit Codex-CLI-Sitzungsdateien.
    pub codex_sitzungen: Option<PathBuf>,
}

impl Wurzeln {
    /// Ob weder Claude-Code- noch Codex-Sitzungsordner aktiviert sind.
    #[must_use]
    pub fn ist_leer(&self) -> bool {
        self.claude_projekte.is_none() && self.codex_sitzungen.is_none()
    }

    /// Liefert `$CLAUDE_CONFIG_DIR/projects` bzw. `~/.claude/projects` und
    /// `$CODEX_HOME/sessions` bzw. `~/.codex/sessions` **nur** bei aktivem Opt-In
    /// (`KALNOR_IMPORT_EXTERNAL_USAGE=1` oder `"import_external_usage": true` in
    /// `<KALNOR_CONFIG>/sources.json`). Standardmaessig deaktiviert (`None`).
    #[must_use]
    pub fn aus_umgebung() -> Self {
        let konfig = crate::konfig::konfig_verzeichnis_fuer_geheimnisse();
        Self::aus_umgebung_mit(
            |name| std::env::var_os(name).filter(|wert| !wert.is_empty()),
            konfig.as_deref(),
        )
    }

    fn aus_umgebung_mit(
        umgebung: impl Fn(&str) -> Option<std::ffi::OsString>,
        konfig_dir: Option<&Path>,
    ) -> Self {
        if !import_aktiv(
            umgebung("KALNOR_IMPORT_EXTERNAL_USAGE").as_deref(),
            konfig_dir,
        ) {
            return Self::default();
        }
        let pfad_aus = |name: &str| umgebung(name).map(PathBuf::from);
        let home = pfad_aus("HOME");
        let claude =
            pfad_aus("CLAUDE_CONFIG_DIR").or_else(|| home.as_ref().map(|h| h.join(".claude")));
        let codex = pfad_aus("CODEX_HOME").or_else(|| home.as_ref().map(|h| h.join(".codex")));
        Self {
            claude_projekte: claude.map(|pfad| pfad.join("projects")),
            codex_sitzungen: codex.map(|pfad| pfad.join("sessions")),
        }
    }
}

fn import_aktiv(env_flag: Option<&std::ffi::OsStr>, konfig_dir: Option<&Path>) -> bool {
    if let Some(roh) = env_flag
        && !roh.is_empty()
    {
        let text = roh.to_string_lossy();
        let sauber = text.trim();
        return sauber == "1"
            || sauber.eq_ignore_ascii_case("true")
            || sauber.eq_ignore_ascii_case("yes");
    }
    let Some(pfad) = konfig_dir.map(|d| d.join("sources.json")) else {
        return false;
    };
    let Ok(inhalt) = std::fs::read_to_string(pfad) else {
        return false;
    };
    let Ok(wert) = serde_json::from_str::<serde_json::Value>(&inhalt) else {
        return false;
    };
    wert.get("import_external_usage")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// Grenzen eines Importlaufs, damit `report` schnell bleibt.
#[derive(Debug, Clone, Copy)]
pub struct Grenzen {
    /// Maximale Anzahl gelesener Bytes pro Importlauf.
    pub budget_bytes: u64,
    /// Maximale Laufzeit eines Importlaufs.
    pub frist: Duration,
}

impl Grenzen {
    /// Kurze Frist fuer die CLI: lieber unvollstaendig melden als warten.
    pub const CLI: Self = Self {
        budget_bytes: 1 << 30,
        frist: Duration::from_secs(3),
    };
    /// Haeppchen fuer den Hintergrund-Import des Webservers.
    pub const HAEPPCHEN: Self = Self {
        budget_bytes: 64 << 20,
        frist: Duration::from_secs(2),
    };
}

impl Default for Grenzen {
    fn default() -> Self {
        Self {
            budget_bytes: 1 << 30,
            frist: Duration::from_secs(8),
        }
    }
}

/// Ergebnis eines Importlaufs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ImportStatus {
    /// `true`, wenn alle betrachteten Dateien vollstaendig gelesen sind.
    pub complete: bool,
    /// Dateien, die wegen Budget oder Frist noch Rest haben.
    pub pending_files: u64,
    /// Alle betrachteten Sitzungsdateien (fertige und offene).
    pub total_files: u64,
    /// Neu erfasste Anfragen in diesem Lauf.
    pub new_requests: u64,
    /// Gelesene Bytes in diesem Lauf.
    pub bytes_read: u64,
    /// Optionale Fehlermeldung, falls der Importlauf abgebrochen wurde.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Summe je Quelle und Modell (nach Ausschluss der Kalnor-Sitzungen).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternGruppe {
    /// Kennung der externen Quelle (`claude_code` oder `codex_cli`).
    pub quelle: &'static str,
    /// Normalisierter Backend-Name.
    pub backend: &'static str,
    /// Modellname.
    pub model: String,
    /// Anzahl der Anfragen.
    pub anfragen: u64,
    /// Anzahl der unterschiedlichen Sitzungen.
    pub sitzungen: u64,
    /// Nicht gecachte Eingabetokens.
    pub input_uncached: u64,
    /// Aus dem Cache gelesene Tokens.
    pub cache_read: u64,
    /// In den Cache geschriebene Tokens.
    pub cache_write: u64,
    /// Ausgabetokens.
    pub output: u64,
    /// Reasoning-Tokens (sofern vom Anbieter ausgewiesen).
    pub reasoning: u64,
}

/// Aggregierte Tageszeile fuer den Export nach `usage_sync`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternTagesGruppe {
    /// UTC-Tag (`YYYY-MM-DD`).
    pub day: String,
    /// Normalisierter Backend-Name.
    pub backend: &'static str,
    /// Modellname.
    pub model: String,
    /// Nicht gecachte Eingabetokens.
    pub inp: u64,
    /// Aus dem Cache gelesene Tokens.
    pub cr: u64,
    /// In den Cache geschriebene Tokens.
    pub cw: u64,
    /// Ausgabetokens.
    pub out: u64,
    /// Anzahl der Anfragen.
    pub requests: u64,
}

/// Gemeinsamer Stand des Hintergrund-Imports (Web).
pub type GeteilterStatus = std::sync::Arc<std::sync::Mutex<ImportStatus>>;

/// Startet den Import in einem Thread mit niedriger Prioritaet: sofort, dann
/// alle `PAUSE`. Je Lauf wird in Haeppchen gelesen, bis alles importiert ist;
/// der Stand steht im zurueckgegebenen `GeteilterStatus`.
pub fn starte_hintergrund(index: PathBuf, wurzeln: Wurzeln) -> GeteilterStatus {
    if wurzeln.ist_leer() {
        return std::sync::Arc::new(std::sync::Mutex::new(ImportStatus {
            complete: true,
            ..ImportStatus::default()
        }));
    }
    const PAUSE: Duration = Duration::from_secs(300);
    let status: GeteilterStatus = GeteilterStatus::default();
    let teilen = std::sync::Arc::clone(&status);
    let gestartet = std::thread::Builder::new()
        .name("extern-import".to_owned())
        .spawn(move || {
            // Linux: PRIO_PROCESS mit None wirkt nur auf diesen Thread.
            let _ = rustix::process::setpriority_process(None, 19);
            loop {
                match ExternIndex::oeffnen(&index) {
                    Ok(mut idx) => loop {
                        let stand = idx.importiere(&wurzeln, None, Grenzen::HAEPPCHEN);
                        let weiter =
                            !stand.complete && stand.error.is_none() && stand.bytes_read > 0;
                        if let Ok(mut offen) = teilen.lock() {
                            *offen = stand;
                        }
                        if !weiter {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    },
                    Err(fehler) => {
                        if let Ok(mut offen) = teilen.lock() {
                            *offen = ImportStatus {
                                error: Some(fehler),
                                ..ImportStatus::default()
                            };
                        }
                    }
                }
                std::thread::sleep(PAUSE);
            }
        });
    if let Err(fehler) = gestartet
        && let Ok(mut offen) = status.lock()
    {
        offen.error = Some(format!("Import thread: {fehler}"));
    }
    status
}

/// Index der importierten Anfragen (SQLite im Datenordner).
pub struct ExternIndex {
    pub(crate) conn: Connection,
}

#[derive(Default, Clone)]
struct DateiZustand {
    offset: u64,
    session: Option<String>,
    model: Option<String>,
    last_total: Option<String>,
    last_event: Option<String>,
    /// Dateikennung `dev:ino`. Aendert sie sich, ist es eine neue Datei
    /// unter altem Namen und wird von vorn gelesen.
    ident: Option<String>,
}

struct Budget {
    rest: u64,
    ende: Instant,
}

impl Budget {
    /// Die Frist wird bei jeder Zeile geprueft, damit sie auch in grossen
    /// Dateien mit langen Zeilen greift (`Instant::now` ist billig gegen das Parsen).
    fn erschoepft(&self) -> bool {
        self.rest == 0 || Instant::now() >= self.ende
    }
}

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS files(
               path TEXT PRIMARY KEY, source TEXT NOT NULL, off INTEGER NOT NULL,
               session TEXT, model TEXT, last_total TEXT, last_event TEXT, ident TEXT);
             CREATE TABLE IF NOT EXISTS requests(
               source TEXT NOT NULL, key TEXT NOT NULL, session TEXT NOT NULL,
               day TEXT NOT NULL, model TEXT NOT NULL,
               inp INTEGER NOT NULL, cr INTEGER NOT NULL, cw INTEGER NOT NULL,
               out INTEGER NOT NULL, reas INTEGER NOT NULL,
               PRIMARY KEY(source, key)) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS requests_day ON requests(day);
             CREATE TABLE IF NOT EXISTS archive_rows(
               machine TEXT NOT NULL, agent TEXT NOT NULL, day TEXT NOT NULL, model TEXT NOT NULL,
               inp INTEGER NOT NULL, cr INTEGER NOT NULL, cw INTEGER NOT NULL,
               out INTEGER NOT NULL, requests INTEGER NOT NULL,
               PRIMARY KEY(machine, agent, day, model)) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS archive_rows_day ON archive_rows(day);
             CREATE TABLE IF NOT EXISTS archive_machines(
               machine TEXT PRIMARY KEY, host TEXT NOT NULL, imported_at TEXT NOT NULL,
               source_rows INTEGER NOT NULL) WITHOUT ROWID;";

impl ExternIndex {
    /// Oeffnet den Index, legt Ordner und Tabellen bei Bedarf an.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn der Ordner oder die SQLite-Datenbank nicht
    /// angelegt, geöffnet oder migriert werden kann.
    pub fn oeffnen(pfad: &Path) -> Result<Self, String> {
        if let Some(ordner) = pfad.parent() {
            std::fs::create_dir_all(ordner).map_err(|e| format!("Index directory: {e}"))?;
        }
        let conn = Connection::open(pfad).map_err(|e| format!("Open index: {e}"))?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        conn.execute_batch(&format!("PRAGMA journal_mode=WAL;\n{SCHEMA}"))
            .map_err(|e| format!("Index anlegen: {e}"))?;
        // Index aus der Zeit vor der Dateikennung: Spalte nachruesten, Zaehlungen bleiben.
        let hat_ident: bool = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('files') WHERE name='ident'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .map_err(|e| format!("Check index: {e}"))?
            > 0;
        if !hat_ident {
            conn.execute_batch("ALTER TABLE files ADD COLUMN ident TEXT")
                .map_err(|e| format!("Index erweitern: {e}"))?;
        }
        Ok(Self { conn })
    }

    /// Wie `oeffnen`, legt aber keinen Ordner an: Fehlt der Datenordner,
    /// lebt der Index nur im Speicher (der CLI-Bericht hinterlaesst nichts).
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn der Index weder auf der Platte noch im Speicher
    /// initialisiert werden kann.
    pub fn oeffnen_ohne_anlegen(pfad: &Path) -> Result<Self, String> {
        if pfad.parent().is_none_or(Path::is_dir) {
            return Self::oeffnen(pfad);
        }
        let conn = Connection::open_in_memory().map_err(|e| format!("Open index: {e}"))?;
        conn.execute_batch(SCHEMA)
            .map_err(|e| format!("Index anlegen: {e}"))?;
        Ok(Self { conn })
    }

    /// Oeffnet einen vorhandenen Index nur lesend, ohne zu warten oder zu
    /// schreiben. `None`, wenn es ihn (noch) nicht gibt.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn die vorhandene Datenbank nicht lesend geöffnet
    /// werden kann.
    pub fn oeffnen_lesend(pfad: &Path) -> Result<Option<Self>, String> {
        if !pfad.is_file() {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(pfad, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| format!("Open index: {e}"))?;
        conn.busy_timeout(Duration::from_millis(500))
            .map_err(|e| e.to_string())?;
        Ok(Some(Self { conn }))
    }

    /// Liest nur Neues nach. `seit` begrenzt auf Dateien, die seitdem geaendert wurden.
    pub fn importiere(
        &mut self,
        wurzeln: &Wurzeln,
        seit: Option<SystemTime>,
        grenzen: Grenzen,
    ) -> ImportStatus {
        let mut status = ImportStatus::default();
        let mut kandidaten: Vec<Kandidat> = Vec::new();
        if let Some(wurzel) = &wurzeln.claude_projekte {
            sammle(wurzel, QUELLE_CLAUDE, &mut kandidaten);
        }
        if let Some(wurzel) = &wurzeln.codex_sitzungen {
            sammle(wurzel, QUELLE_CODEX, &mut kandidaten);
        }
        kandidaten.retain(|(_, _, _, mtime, _)| seit.is_none_or(|grenze| *mtime >= grenze));
        kandidaten.sort_by_key(|k| std::cmp::Reverse(k.3));
        let mut budget = Budget {
            rest: grenzen.budget_bytes,
            ende: Instant::now() + grenzen.frist,
        };
        status.total_files = kandidaten.len() as u64;
        let zustaende = match self.lade_zustaende() {
            Ok(wert) => wert,
            Err(fehler) => {
                status.error = Some(fehler);
                status.pending_files = status.total_files;
                return status;
            }
        };
        for (pfad, quelle, groesse, _, ident) in kandidaten {
            use sha2::{Digest, Sha256};
            let schluessel = Sha256::digest(pfad.to_string_lossy().as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>();
            let alt = zustaende.get(&schluessel).cloned().unwrap_or_default();
            let ersetzt = alt
                .ident
                .as_ref()
                .is_some_and(|alt_ident| *alt_ident != ident);
            let mut start = if groesse < alt.offset || ersetzt {
                DateiZustand::default()
            } else {
                alt
            };
            start.ident = Some(ident);
            if start.offset >= groesse {
                continue;
            }
            if budget.erschoepft() {
                status.pending_files += 1;
                continue;
            }
            match self.lies_datei(&pfad, &schluessel, quelle, start, groesse, &mut budget) {
                Ok((gelesen, neu, vollstaendig)) => {
                    status.bytes_read += gelesen;
                    status.new_requests += neu;
                    if !vollstaendig {
                        status.pending_files += 1;
                    }
                }
                Err(fehler) => {
                    status.error = Some(fehler);
                    status.pending_files += 1;
                }
            }
        }
        status.complete = status.pending_files == 0 && status.error.is_none();
        status
    }

    fn lade_zustaende(&self) -> Result<HashMap<String, DateiZustand>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, off, session, model, last_total, last_event, ident FROM files")
            .map_err(|e| e.to_string())?;
        let zeilen = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    DateiZustand {
                        offset: r.get::<_, i64>(1)?.max(0) as u64,
                        session: r.get(2)?,
                        model: r.get(3)?,
                        last_total: r.get(4)?,
                        last_event: r.get(5)?,
                        ident: r.get(6)?,
                    },
                ))
            })
            .map_err(|e| e.to_string())?;
        zeilen
            .collect::<Result<HashMap<_, _>, _>>()
            .map_err(|e| e.to_string())
    }

    fn lies_datei(
        &mut self,
        pfad: &Path,
        schluessel: &str,
        quelle: &'static str,
        mut zustand: DateiZustand,
        groesse: u64,
        budget: &mut Budget,
    ) -> Result<(u64, u64, bool), String> {
        let mut datei = File::open(pfad).map_err(|e| format!("Open session file: {e}"))?;
        // Zwischen Auflisten und Oeffnen ersetzt: in dieser Runde nichts lesen.
        let offen = datei.metadata().map_err(|e| e.to_string())?;
        if Some(datei_ident(&offen)) != zustand.ident {
            return Ok((0, 0, false));
        }
        datei
            .seek(SeekFrom::Start(zustand.offset))
            .map_err(|e| e.to_string())?;
        let mut leser = BufReader::with_capacity(1 << 20, datei.take(groesse - zustand.offset));
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        let mut gelesen = 0_u64;
        let mut neu = 0_u64;
        let mut puffer = Vec::new();
        {
            let mut upsert = tx.prepare_cached(UPSERT).map_err(|e| e.to_string())?;
            loop {
                if budget.erschoepft() {
                    break;
                }
                puffer.clear();
                let n = leser
                    .read_until(b'\n', &mut puffer)
                    .map_err(|e| e.to_string())?;
                if n == 0 || puffer.last() != Some(&b'\n') {
                    break; // Ende oder unvollstaendige letzte Zeile
                }
                gelesen += n as u64;
                zustand.offset += n as u64;
                budget.rest = budget.rest.saturating_sub(n as u64);
                let eingefuegt = match quelle {
                    QUELLE_CLAUDE => claude_zeile(&puffer, &mut zustand, &mut upsert),
                    _ => codex_zeile(&puffer, &mut zustand, &mut upsert),
                }
                .map_err(|e| e.to_string())?;
                neu += u64::from(eingefuegt);
            }
        }
        speichere_zustand(&tx, schluessel, quelle, &zustand).map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok((gelesen, neu, zustand.offset >= groesse))
    }

    /// Summen je Quelle und Modell ab dem UTC-Tag `ab_tag` (`YYYY-MM-DD`),
    /// ohne die Sitzungen in `ausgeschlossen`. Der Index haelt je Tag;
    /// hier wird ueber den Zeitraum gefaltet.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn die SQLite-Abfrage fehlschlägt.
    pub fn gruppen(
        &self,
        ab_tag: Option<&str>,
        ausgeschlossen: &HashSet<String>,
    ) -> Result<Vec<ExternGruppe>, String> {
        Ok(self
            .gruppen_gefaltet(ab_tag, ausgeschlossen, false)?
            .into_iter()
            .map(|(_, gruppe)| gruppe)
            .collect())
    }

    /// Wie `gruppen`, aber zusaetzlich je UTC-Monat (`YYYY-MM`).
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn die SQLite-Abfrage fehlschlägt.
    pub fn gruppen_je_monat(
        &self,
        ab_tag: Option<&str>,
        ausgeschlossen: &HashSet<String>,
    ) -> Result<Vec<(String, ExternGruppe)>, String> {
        self.gruppen_gefaltet(ab_tag, ausgeschlossen, true)
    }

    /// Aggregierte Tageszeilen je `(day, backend, model)` ohne Session-Filter,
    /// fuer den konfliktfreien Export in `usage_sync`.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn die SQLite-Abfrage fehlschlägt.
    pub fn tages_gruppen(
        &self,
        ausgeschlossen: &HashSet<String>,
    ) -> Result<Vec<ExternTagesGruppe>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT day, source, model, session, COUNT(*), SUM(inp), SUM(cr), SUM(cw), SUM(out)
                 FROM requests GROUP BY day, source, model, session",
            )
            .map_err(|e| e.to_string())?;
        let zeilen = stmt
            .query_map([], |r| {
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
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut karte: HashMap<(String, &'static str, String), ExternTagesGruppe> = HashMap::new();
        for zeile in zeilen {
            let (day, source, model, session, w) = zeile.map_err(|e| e.to_string())?;
            if ausgeschlossen.contains(&session) {
                continue;
            }
            let backend = if source == QUELLE_CLAUDE {
                "claude"
            } else {
                "codex"
            };
            let schluessel = (day.clone(), backend, model.clone());
            let ziel = karte.entry(schluessel).or_insert(ExternTagesGruppe {
                day,
                backend,
                model,
                inp: 0,
                cr: 0,
                cw: 0,
                out: 0,
                requests: 0,
            });
            ziel.requests = ziel
                .requests
                .saturating_add(u64::try_from(w[0].max(0)).unwrap_or(0));
            ziel.inp = ziel
                .inp
                .saturating_add(u64::try_from(w[1].max(0)).unwrap_or(0));
            ziel.cr = ziel
                .cr
                .saturating_add(u64::try_from(w[2].max(0)).unwrap_or(0));
            ziel.cw = ziel
                .cw
                .saturating_add(u64::try_from(w[3].max(0)).unwrap_or(0));
            ziel.out = ziel
                .out
                .saturating_add(u64::try_from(w[4].max(0)).unwrap_or(0));
        }
        Ok(karte.into_values().collect())
    }

    /// Frueheste und spaeteste Tage je Live-Quelle (alle Sitzungen, ohne
    /// Zeitfilter): `(source, von, bis)`.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn die SQLite-Abfrage fehlschlägt.
    pub fn live_abdeckung(&self) -> Result<Vec<(String, String, String)>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT source, MIN(day), MAX(day) FROM requests GROUP BY source ORDER BY source",
            )
            .map_err(|e| e.to_string())?;
        let zeilen = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| e.to_string())?;
        zeilen.map(|z| z.map_err(|e| e.to_string())).collect()
    }

    fn gruppen_gefaltet(
        &self,
        ab_tag: Option<&str>,
        ausgeschlossen: &HashSet<String>,
        monatlich: bool,
    ) -> Result<Vec<(String, ExternGruppe)>, String> {
        let monat = if monatlich { "substr(day, 1, 7)" } else { "''" };
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT source, model, session, {monat}, COUNT(*), SUM(inp), SUM(cr), SUM(cw), SUM(out), SUM(reas)
                 FROM requests WHERE day >= ?1 GROUP BY source, model, session, 4"
            ))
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
                        r.get::<_, i64>(9)?,
                    ],
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut karte: std::collections::BTreeMap<(String, &'static str, String), ExternGruppe> =
            std::collections::BTreeMap::new();
        for zeile in zeilen {
            let (quelle, model, session, monat, w) = zeile.map_err(|e| e.to_string())?;
            if ausgeschlossen.contains(&session) {
                continue;
            }
            let (quelle, backend) = if quelle == QUELLE_CLAUDE {
                (QUELLE_CLAUDE, "claude")
            } else {
                (QUELLE_CODEX, "codex")
            };
            let g = karte
                .entry((monat, quelle, model.clone()))
                .or_insert(ExternGruppe {
                    quelle,
                    backend,
                    model,
                    anfragen: 0,
                    sitzungen: 0,
                    input_uncached: 0,
                    cache_read: 0,
                    cache_write: 0,
                    output: 0,
                    reasoning: 0,
                });
            let z = |i: usize| w[i].max(0) as u64;
            g.anfragen += z(0);
            g.sitzungen += 1;
            g.input_uncached += z(1);
            g.cache_read += z(2);
            g.cache_write += z(3);
            g.output += z(4);
            g.reasoning += z(5);
        }
        Ok(karte
            .into_iter()
            .map(|((monat, _, _), gruppe)| (monat, gruppe))
            .collect())
    }

    /// Anzahl gespeicherter Anfragen (Tests, Diagnose).
    pub fn anzahl_anfragen(&self) -> u64 {
        self.conn
            .query_row("SELECT COUNT(*) FROM requests", [], |r| r.get::<_, i64>(0))
            .optional()
            .ok()
            .flatten()
            .unwrap_or(0)
            .max(0) as u64
    }
}

const UPSERT: &str = "INSERT INTO requests(source,key,session,day,model,inp,cr,cw,out,reas)
    VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
    ON CONFLICT(source,key) DO UPDATE SET
      inp=max(inp,excluded.inp), cr=max(cr,excluded.cr), cw=max(cw,excluded.cw),
      out=max(out,excluded.out), reas=max(reas,excluded.reas)";

fn speichere_zustand(
    tx: &Transaction<'_>,
    schluessel: &str,
    quelle: &str,
    z: &DateiZustand,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO files(path,source,off,session,model,last_total,last_event,ident)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
         ON CONFLICT(path) DO UPDATE SET off=excluded.off, session=excluded.session,
           model=excluded.model, last_total=excluded.last_total, last_event=excluded.last_event,
           ident=excluded.ident",
        params![
            schluessel,
            quelle,
            z.offset as i64,
            z.session,
            z.model,
            z.last_total,
            z.last_event,
            z.ident
        ],
    )?;
    Ok(())
}

/// Pfad, Quelle, Groesse, Aenderungszeit, Dateikennung.
type Kandidat = (PathBuf, &'static str, u64, SystemTime, String);

fn datei_ident(meta: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!("{}:{}", meta.dev(), meta.ino())
}

fn sammle(ordner: &Path, quelle: &'static str, aus: &mut Vec<Kandidat>) {
    let Ok(eintraege) = std::fs::read_dir(ordner) else {
        return;
    };
    for eintrag in eintraege.flatten() {
        let Ok(art) = eintrag.file_type() else {
            continue;
        };
        let pfad = eintrag.path();
        if art.is_dir() {
            sammle(&pfad, quelle, aus);
        } else if art.is_file()
            && passt(&pfad, quelle)
            && let Ok(meta) = eintrag.metadata()
        {
            let geaendert = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            aus.push((pfad, quelle, meta.len(), geaendert, datei_ident(&meta)));
        }
    }
}

fn passt(pfad: &Path, quelle: &str) -> bool {
    let Some(name) = pfad.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.ends_with(".jsonl") && (quelle == QUELLE_CLAUDE || name.starts_with("rollout-"))
}

fn tag_aus(ts: &str) -> Option<String> {
    let zeit =
        time::OffsetDateTime::parse(ts, &time::format_description::well_known::Rfc3339).ok()?;
    Some(zeit.to_offset(time::UtcOffset::UTC).date().to_string())
}

// ---------- Claude Code ----------

#[derive(Deserialize)]
struct CZeile {
    #[serde(rename = "type")]
    typ: Option<String>,
    timestamp: Option<String>,
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    message: Option<CNachricht>,
}

#[derive(Deserialize)]
struct CNachricht {
    id: Option<String>,
    model: Option<String>,
    usage: Option<CUsage>,
}

#[derive(Deserialize)]
struct CUsage {
    input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    output_tokens_details: Option<CDetails>,
}

#[derive(Deserialize)]
struct CDetails {
    thinking_tokens: Option<u64>,
}

fn claude_zeile(
    zeile: &[u8],
    _zustand: &mut DateiZustand,
    upsert: &mut rusqlite::CachedStatement<'_>,
) -> rusqlite::Result<bool> {
    if memchr::memmem::find(zeile, b"\"usage\"").is_none()
        || memchr::memmem::find(zeile, b"\"assistant\"").is_none()
    {
        return Ok(false);
    }
    let Ok(z) = serde_json::from_slice::<CZeile>(zeile) else {
        return Ok(false);
    };
    if z.typ.as_deref() != Some("assistant") {
        return Ok(false);
    }
    let (Some(nachricht), Some(session), Some(ts)) = (z.message, z.session_id, z.timestamp) else {
        return Ok(false);
    };
    let (Some(usage), Some(model)) = (nachricht.usage, nachricht.model) else {
        return Ok(false);
    };
    if model == "<synthetic>" || model.is_empty() {
        return Ok(false);
    }
    let Some(key) = z.request_id.or(nachricht.id) else {
        return Ok(false);
    };
    let Some(tag) = tag_aus(&ts) else {
        return Ok(false);
    };
    let reasoning = usage
        .output_tokens_details
        .and_then(|d| d.thinking_tokens)
        .unwrap_or(0);
    let neu = upsert.execute(params![
        QUELLE_CLAUDE,
        key,
        session,
        tag,
        model,
        usage.input_tokens.unwrap_or(0) as i64,
        usage.cache_read_input_tokens.unwrap_or(0) as i64,
        usage.cache_creation_input_tokens.unwrap_or(0) as i64,
        usage.output_tokens.unwrap_or(0) as i64,
        reasoning as i64,
    ])?;
    Ok(neu > 0)
}

// ---------- Codex ----------

#[derive(Deserialize)]
struct XZeile {
    #[serde(rename = "type")]
    typ: Option<String>,
    timestamp: Option<String>,
    payload: Option<XPayload>,
}

#[derive(Deserialize)]
struct XPayload {
    #[serde(rename = "type")]
    typ: Option<String>,
    id: Option<String>,
    model: Option<String>,
    info: Option<XInfo>,
}

#[derive(Deserialize)]
struct XInfo {
    last_token_usage: Option<XUsage>,
    total_token_usage: Option<XUsage>,
}

#[derive(Deserialize, Default, Clone, Copy)]
struct XUsage {
    input_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
    cache_write_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    reasoning_output_tokens: Option<u64>,
    total_tokens: Option<u64>,
}

impl XUsage {
    fn text(&self) -> String {
        format!(
            "{:?},{:?},{:?},{:?},{:?},{:?}",
            self.input_tokens,
            self.cached_input_tokens,
            self.cache_write_input_tokens,
            self.output_tokens,
            self.reasoning_output_tokens,
            self.total_tokens
        )
    }
}

fn codex_zeile(
    zeile: &[u8],
    zustand: &mut DateiZustand,
    upsert: &mut rusqlite::CachedStatement<'_>,
) -> rusqlite::Result<bool> {
    let relevant = ["\"token_count\"", "\"turn_context\"", "\"session_meta\""]
        .iter()
        .any(|n| memchr::memmem::find(zeile, n.as_bytes()).is_some());
    if !relevant {
        return Ok(false);
    }
    let Ok(z) = serde_json::from_slice::<XZeile>(zeile) else {
        return Ok(false);
    };
    let Some(payload) = z.payload else {
        return Ok(false);
    };
    match z.typ.as_deref() {
        Some("session_meta") => {
            if zustand.session.is_none() {
                zustand.session = payload.id;
            }
            return Ok(false);
        }
        Some("turn_context") => {
            if let Some(model) = payload.model.filter(|m| !m.is_empty()) {
                zustand.model = Some(model);
            }
            return Ok(false);
        }
        Some("event_msg") if payload.typ.as_deref() == Some("token_count") => {}
        _ => return Ok(false),
    }
    let (Some(info), Some(ts)) = (payload.info, z.timestamp) else {
        return Ok(false);
    };
    let Some(last) = info.last_token_usage else {
        return Ok(false);
    };
    let total = info.total_token_usage.map(|t| t.text());
    if total.is_some() && total == zustand.last_total {
        return Ok(false); // gleicher kumulativer Stand: wiederholtes Event
    }
    let ereignis = format!("{ts}|{}", last.text());
    if zustand.last_event.as_deref() == Some(ereignis.as_str()) {
        return Ok(false);
    }
    zustand.last_total = total;
    zustand.last_event = Some(ereignis.clone());
    let Some(tag) = tag_aus(&ts) else {
        return Ok(false);
    };
    let Some(session) = zustand.session.clone() else {
        return Ok(false);
    };
    let model = zustand
        .model
        .clone()
        .unwrap_or_else(|| "unknown".to_owned());
    let eingabe = last.input_tokens.unwrap_or(0);
    let gecacht = last.cached_input_tokens.unwrap_or(0);
    // Schluessel ohne Sitzung: Forks wiederholen Ereignisse mit gleichem Zeitstempel.
    let neu = upsert.execute(params![
        QUELLE_CODEX,
        ereignis,
        session,
        tag,
        model,
        eingabe.saturating_sub(gecacht) as i64,
        gecacht as i64,
        last.cache_write_input_tokens.unwrap_or(0) as i64,
        last.output_tokens.unwrap_or(0) as i64,
        last.reasoning_output_tokens.unwrap_or(0) as i64,
    ])?;
    Ok(neu > 0)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::io::Write;

    use super::*;

    #[test]
    fn ohne_anlegen_hinterlaesst_keinen_ordner_und_frist_gilt_je_zeile() {
        let tmp = tempfile::tempdir().unwrap();
        let fehlt = tmp.path().join("nicht-da/idx.sqlite");
        let mut index = ExternIndex::oeffnen_ohne_anlegen(&fehlt).unwrap();
        assert!(!tmp.path().join("nicht-da").exists());
        let projekte = tmp.path().join("p/x");
        std::fs::create_dir_all(&projekte).unwrap();
        let zeile = r#"{"type":"assistant","timestamp":"2026-11-10T10:00:00Z","sessionId":"s","requestId":"r","message":{"id":"m","model":"mx","usage":{"input_tokens":1,"output_tokens":2}}}"#;
        std::fs::write(projekte.join("a.jsonl"), format!("{zeile}\n").repeat(50)).unwrap();
        let wurzeln = Wurzeln {
            claude_projekte: Some(tmp.path().join("p")),
            codex_sitzungen: None,
        };
        let abgelaufen = Grenzen {
            budget_bytes: 1 << 30,
            frist: Duration::ZERO,
        };
        let status = index.importiere(&wurzeln, None, abgelaufen);
        assert!(!status.complete && status.pending_files == 1 && status.total_files == 1);
        let status = index.importiere(&wurzeln, None, Grenzen::CLI);
        assert!(status.complete && status.total_files == 1);
    }

    const GEHEIM: &str = "GEHEIMER-PROMPT-TEXT";

    fn claude(ts: &str, sitzung: &str, req: &str, modell: &str, out: u64) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"{ts}","sessionId":"{sitzung}","requestId":"{req}","cwd":"/{GEHEIM}","message":{{"id":"m-{req}","model":"{modell}","content":[{{"type":"text","text":"{GEHEIM}"}}],"usage":{{"input_tokens":2,"cache_creation_input_tokens":10,"cache_read_input_tokens":100,"output_tokens":{out},"output_tokens_details":{{"thinking_tokens":3}}}}}}}}"#
        )
    }

    fn codex_meta(id: &str) -> String {
        format!(
            r#"{{"type":"session_meta","timestamp":"2026-11-10T10:00:00Z","payload":{{"id":"{id}","base_instructions":"{GEHEIM}"}}}}"#
        )
    }

    fn codex_modell(modell: &str) -> String {
        format!(
            r#"{{"type":"turn_context","timestamp":"2026-11-10T10:00:01Z","payload":{{"model":"{modell}","cwd":"/{GEHEIM}"}}}}"#
        )
    }

    fn codex_tokens(ts: &str, last_in: u64, total: u64) -> String {
        format!(
            r#"{{"type":"event_msg","timestamp":"{ts}","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":{last_in},"cached_input_tokens":40,"cache_write_input_tokens":0,"output_tokens":7,"reasoning_output_tokens":2,"total_tokens":{}}},"total_token_usage":{{"input_tokens":{total},"cached_input_tokens":40,"cache_write_input_tokens":0,"output_tokens":7,"reasoning_output_tokens":2,"total_tokens":{total}}}}}}}}}"#,
            last_in + 7
        )
    }

    struct Umgebung {
        _tmp: tempfile::TempDir,
        claude: PathBuf,
        codex: PathBuf,
        index: ExternIndex,
    }

    impl Umgebung {
        fn neu() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let claude = tmp.path().join("projects/p1");
            let codex = tmp.path().join("sessions/2026/11/10");
            std::fs::create_dir_all(&claude).unwrap();
            std::fs::create_dir_all(&codex).unwrap();
            let index = ExternIndex::oeffnen(&tmp.path().join("daten/extern.sqlite")).unwrap();
            Self {
                _tmp: tmp,
                claude,
                codex,
                index,
            }
        }

        fn wurzeln(&self) -> Wurzeln {
            Wurzeln {
                claude_projekte: Some(self.claude.parent().unwrap().to_path_buf()),
                codex_sitzungen: Some(self.codex.ancestors().nth(3).unwrap().to_path_buf()),
            }
        }

        fn import(&mut self, grenzen: Grenzen) -> ImportStatus {
            let wurzeln = self.wurzeln();
            self.index.importiere(&wurzeln, None, grenzen)
        }
    }

    fn schreibe(pfad: &Path, zeilen: &[String]) {
        std::fs::write(pfad, zeilen.join("\n") + "\n").unwrap();
    }

    fn haenge_an(pfad: &Path, text: &str) {
        let mut datei = std::fs::OpenOptions::new().append(true).open(pfad).unwrap();
        datei.write_all(text.as_bytes()).unwrap();
    }

    fn summe(u: &Umgebung, aus: &HashSet<String>) -> Vec<ExternGruppe> {
        u.index.gruppen(None, aus).unwrap()
    }

    #[test]
    fn claude_zaehlt_je_request_id_einmal_mit_hoechstem_stand() {
        let mut u = Umgebung::neu();
        let t = "2026-11-10T09:00:00Z";
        schreibe(
            &u.claude.join("a.jsonl"),
            &[
                claude(t, "s1", "r1", "claude-x", 5),
                claude(t, "s1", "r1", "claude-x", 50),
                claude(t, "s1", "r1", "claude-x", 20),
                claude(t, "s1", "r2", "claude-x", 8),
                claude(t, "s1", "r3", "<synthetic>", 99),
            ],
        );
        // Fortgesetzte Sitzung kopiert r1 in eine zweite Datei.
        schreibe(
            &u.claude.join("b.jsonl"),
            &[claude(t, "s2", "r1", "claude-x", 50)],
        );
        u.import(Grenzen::default());
        let g = summe(&u, &HashSet::new());
        assert_eq!(g.len(), 1, "synthetic wird ignoriert");
        assert_eq!(g[0].anfragen, 2);
        assert_eq!(g[0].output, 50 + 8);
        assert_eq!(
            (g[0].input_uncached, g[0].cache_read, g[0].cache_write),
            (4, 200, 20)
        );
        assert_eq!(g[0].reasoning, 6);
        assert_eq!(u.index.anzahl_anfragen(), 2);
    }

    #[test]
    fn codex_ueberspringt_wiederholte_events_und_nimmt_modell_je_turn() {
        let mut u = Umgebung::neu();
        schreibe(
            &u.codex.join("rollout-2026-11-10T10-00-00-abc.jsonl"),
            &[
                codex_meta("t1"),
                codex_modell("gpt-a"),
                codex_tokens("2026-11-10T10:01:00Z", 100, 107),
                // gleicher kumulativer Stand, anderer Zeitstempel
                codex_tokens("2026-11-10T10:01:05Z", 100, 107),
                codex_modell("gpt-b"),
                codex_tokens("2026-11-10T10:02:00Z", 200, 314),
                // identisches Event (Zeitstempel und Werte)
                codex_tokens("2026-11-10T10:02:00Z", 200, 314),
            ],
        );
        u.import(Grenzen::default());
        let g = summe(&u, &HashSet::new());
        let je = |m: &str| g.iter().find(|x| x.model == m).unwrap().clone();
        assert_eq!(je("gpt-a").anfragen, 1);
        assert_eq!(je("gpt-a").input_uncached, 60);
        assert_eq!(je("gpt-a").cache_read, 40);
        assert_eq!(je("gpt-b").anfragen, 1);
        assert_eq!(je("gpt-b").input_uncached, 160);
        assert_eq!(je("gpt-b").backend, "codex");
    }

    #[test]
    fn kalnor_sitzungen_werden_ausgeschlossen() {
        let mut u = Umgebung::neu();
        let t = "2026-11-10T09:00:00Z";
        schreibe(
            &u.claude.join("a.jsonl"),
            &[
                claude(t, "kalnor-s", "r1", "claude-x", 5),
                claude(t, "frei-s", "r2", "claude-x", 6),
            ],
        );
        schreibe(
            &u.codex.join("rollout-1.jsonl"),
            &[
                codex_meta("kalnor-t"),
                codex_modell("gpt-a"),
                codex_tokens(t, 100, 107),
            ],
        );
        u.import(Grenzen::default());
        let aus: HashSet<String> = ["kalnor-s".to_owned(), "kalnor-t".to_owned()].into();
        let g = summe(&u, &aus);
        assert_eq!(g.len(), 1);
        assert_eq!(
            (g[0].quelle, g[0].anfragen, g[0].output),
            (QUELLE_CLAUDE, 1, 6)
        );
        assert_eq!(summe(&u, &HashSet::new()).len(), 2);
    }

    #[test]
    fn import_ist_inkrementell_und_begrenzbar() {
        let mut u = Umgebung::neu();
        let t = "2026-11-10T09:00:00Z";
        let datei = u.claude.join("a.jsonl");
        schreibe(&datei, &[claude(t, "s1", "r1", "claude-x", 5)]);
        let erst = u.import(Grenzen::default());
        assert!(erst.complete);
        assert_eq!(erst.new_requests, 1);
        let gelesen = erst.bytes_read;
        // nichts Neues: nichts gelesen
        assert_eq!(u.import(Grenzen::default()).bytes_read, 0);
        // neue Zeile plus unvollstaendige Zeile ohne Zeilenende
        haenge_an(&datei, &(claude(t, "s1", "r2", "claude-x", 6) + "\n"));
        let halb = claude(t, "s1", "r3", "claude-x", 7);
        haenge_an(&datei, &halb);
        let zweit = u.import(Grenzen::default());
        assert_eq!(zweit.new_requests, 1);
        assert!(zweit.bytes_read > 0 && zweit.bytes_read < gelesen * 2);
        assert_eq!(u.index.anzahl_anfragen(), 2);
        // Zeile wird vervollstaendigt: nur der Rest wird nachgelesen
        haenge_an(&datei, "\n");
        assert_eq!(u.import(Grenzen::default()).new_requests, 1);
        assert_eq!(u.index.anzahl_anfragen(), 3);
        // Budget: sehr kleines Budget liest nichts zu Ende, spaeter wird nachgeholt
        let mut v = Umgebung::neu();
        schreibe(
            &v.claude.join("b.jsonl"),
            &[claude(t, "s1", "r1", "m", 1), claude(t, "s1", "r2", "m", 2)],
        );
        let knapp = v.import(Grenzen {
            budget_bytes: 10,
            frist: Duration::from_secs(5),
        });
        assert!(!knapp.complete);
        assert_eq!(knapp.pending_files, 1);
        let rest = v.import(Grenzen::default());
        assert!(rest.complete);
        assert_eq!(v.index.anzahl_anfragen(), 2);
    }

    /// Der Index ist ein Archiv, kein Cache: Loescht Claude Code oder Codex
    /// seine Sitzungsdateien (Aufraeumfrist, Kuendigung, Neuinstallation),
    /// bleiben die gezaehlten Anfragen erhalten. Auch eine geschrumpfte oder
    /// neu geschriebene Datei loescht nichts, sie wird nur neu gelesen.
    #[test]
    fn geloeschte_quellen_bleiben_im_archiv() {
        let mut u = Umgebung::neu();
        let t = "2026-11-10T09:00:00Z";
        let a = u.claude.join("a.jsonl");
        let b = u.codex.join("rollout-1.jsonl");
        schreibe(&a, &[claude(t, "s1-alt", "r1", "claude-lang", 50)]);
        schreibe(
            &b,
            &[
                codex_meta("t1"),
                codex_modell("gpt-a"),
                codex_tokens(t, 100, 107),
            ],
        );
        u.import(Grenzen::default());
        assert_eq!(u.index.anzahl_anfragen(), 2);
        std::fs::remove_file(&a).unwrap();
        std::fs::remove_file(&b).unwrap();
        assert!(u.import(Grenzen::default()).complete);
        assert_eq!(u.index.anzahl_anfragen(), 2);
        // neu angelegt mit anderem, kuerzerem Inhalt: alte Zaehlung bleibt, neue kommt dazu
        schreibe(&a, &[claude(t, "s2", "r9", "claude-x", 1)]);
        u.import(Grenzen::default());
        assert_eq!(u.index.anzahl_anfragen(), 3);
    }

    #[test]
    fn alter_index_wird_ohne_verlust_erweitert() {
        let tmp = tempfile::tempdir().unwrap();
        let pfad = tmp.path().join("alt.sqlite");
        {
            let conn = Connection::open(&pfad).unwrap();
            conn.execute_batch(
                "CREATE TABLE files(path TEXT PRIMARY KEY, source TEXT NOT NULL, off INTEGER NOT NULL,
                   session TEXT, model TEXT, last_total TEXT, last_event TEXT);
                 CREATE TABLE requests(source TEXT NOT NULL, key TEXT NOT NULL, session TEXT NOT NULL,
                   day TEXT NOT NULL, model TEXT NOT NULL, inp INTEGER NOT NULL, cr INTEGER NOT NULL,
                   cw INTEGER NOT NULL, out INTEGER NOT NULL, reas INTEGER NOT NULL,
                   PRIMARY KEY(source, key)) WITHOUT ROWID;
                 INSERT INTO requests VALUES('claude_code','r1','s1','2026-07-01','m',1,2,3,4,0);",
            )
            .unwrap();
        }
        let index = ExternIndex::oeffnen(&pfad).unwrap();
        assert_eq!(index.anzahl_anfragen(), 1);
        drop(index);
        // zweites Oeffnen: Spalte ist schon da
        assert_eq!(ExternIndex::oeffnen(&pfad).unwrap().anzahl_anfragen(), 1);
    }

    #[test]
    fn index_enthaelt_keine_inhalte_oder_pfade() {
        let mut u = Umgebung::neu();
        let t = "2026-11-10T09:00:00Z";
        schreibe(
            &u.claude.join("a.jsonl"),
            &[claude(t, "s1", "r1", "claude-x", 5)],
        );
        schreibe(
            &u.codex.join("rollout-1.jsonl"),
            &[
                codex_meta("t1"),
                codex_modell("gpt-a"),
                codex_tokens(t, 100, 107),
            ],
        );
        u.import(Grenzen::default());
        let pfad = u._tmp.path().join("daten");
        for eintrag in std::fs::read_dir(pfad).unwrap().flatten() {
            let inhalt = std::fs::read(eintrag.path()).unwrap();
            assert!(memchr::memmem::find(&inhalt, GEHEIM.as_bytes()).is_none());
            assert!(memchr::memmem::find(&inhalt, b"projects/p1").is_none());
        }
    }

    #[test]
    fn aus_umgebung_ist_standardmaessig_aus_und_erfordert_explizites_opt_in() {
        use std::ffi::OsString;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let konfig = tmp.path().join("konfig");
        let claude_custom = tmp.path().join("custom-claude");
        let codex_custom = tmp.path().join("custom-codex");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&konfig).unwrap();

        let basis_env = |flag: Option<&str>, mit_custom: bool| {
            let home = home.clone();
            let claude_custom = claude_custom.clone();
            let codex_custom = codex_custom.clone();
            let flag = flag.map(OsString::from);
            move |name: &str| -> Option<OsString> {
                match name {
                    "HOME" => Some(home.clone().into_os_string()),
                    "CLAUDE_CONFIG_DIR" if mit_custom => {
                        Some(claude_custom.clone().into_os_string())
                    }
                    "CODEX_HOME" if mit_custom => Some(codex_custom.clone().into_os_string()),
                    "KALNOR_IMPORT_EXTERNAL_USAGE" => flag.clone(),
                    _ => None,
                }
            }
        };

        // 1. Default ohne Env-Flag und ohne sources.json: deaktiviert, selbst mit CLAUDE_CONFIG_DIR/CODEX_HOME.
        let standard = Wurzeln::aus_umgebung_mit(basis_env(None, true), Some(&konfig));
        assert!(standard.ist_leer(), "{standard:?}");

        // 2. Hintergrund-Start mit leeren Wurzeln legt keine SQLite-Datei an.
        let idx_pfad = tmp.path().join("unberuehrt/extern-usage.sqlite");
        let bg = starte_hintergrund(idx_pfad.clone(), standard);
        assert!(bg.lock().unwrap().complete);
        assert!(!idx_pfad.exists());

        // 3. Opt-In ueber KALNOR_IMPORT_EXTERNAL_USAGE=1.
        let per_env = Wurzeln::aus_umgebung_mit(basis_env(Some("1"), false), Some(&konfig));
        assert_eq!(per_env.claude_projekte, Some(home.join(".claude/projects")));
        assert_eq!(per_env.codex_sitzungen, Some(home.join(".codex/sessions")));

        // 4. Opt-In ueber sources.json ("import_external_usage": true) inkl. Custom-Pfaden.
        std::fs::write(
            konfig.join("sources.json"),
            r#"{"version":1,"import_external_usage":true,"sources":{}}"#,
        )
        .unwrap();
        let per_konfig = Wurzeln::aus_umgebung_mit(basis_env(None, true), Some(&konfig));
        assert_eq!(
            per_konfig.claude_projekte,
            Some(claude_custom.join("projects"))
        );
        assert_eq!(
            per_konfig.codex_sitzungen,
            Some(codex_custom.join("sessions"))
        );

        // 5. Explizites KALNOR_IMPORT_EXTERNAL_USAGE=0 schaltet trotz sources.json ab.
        let explizit_aus = Wurzeln::aus_umgebung_mit(basis_env(Some("0"), true), Some(&konfig));
        assert!(explizit_aus.ist_leer(), "{explizit_aus:?}");

        // 6. Ungueltiges JSON in sources.json bleibt fail-closed deaktiviert.
        std::fs::write(konfig.join("sources.json"), "{kaputt").unwrap();
        let kaputt = Wurzeln::aus_umgebung_mit(basis_env(None, false), Some(&konfig));
        assert!(kaputt.ist_leer(), "{kaputt:?}");
    }
}
