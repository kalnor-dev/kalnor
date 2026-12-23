//! Geplante Automationen (`kalnor schedule`): lokale zeitgesteuerte Auftraege.
//!
//! Speichert Jobs atomar (`0600`) in `<KALNOR_CONFIG>/schedules.v1.json` (Standard
//! `~/.config/kalnor/schedules.v1.json`). Jeder Job traegt Sicherheitsvorgaben:
//! validierter Slug als `id`, absoluter nicht-geschuetzter Arbeitsordner (`cwd`),
//! geheimnisgefilterter Prompt mit Laengenlimit, Intervall 5..=43200 Minuten,
//! Zugriffsstufe `none|read|write|exec` (Standard `read`) sowie Budget in ganzzahligen
//! Mikro-USD. Das Budget prueft Schaetzung und gemeldeten API-Gegenwert.
//! Bereits laufende Anfragen und verspaetete Usage koennen es ueberschreiten.
//!
//! `add`, `remove` und `run-due` halten dieselbe `flock`-Sperre vom Laden bis zum
//! letzten Speichern. So kann kein alter Stand bestaetigte Aenderungen ersetzen.
//! `run-due` verhindert damit auch Doppel-Starts,
//! startet faellige Jobs als Kindprozess `kalnor run` (ohne Shell, Prompt ueber stdin)
//! und protokolliert Ergebnis/Fehler atomar im Zustand. `systemd-unit` erzeugt
//! gehaertete User-Units fuer systemd, ohne `systemctl` blind auszufuehren.

mod budget;
pub(crate) use budget::{JobBudget, cli_mit_budget};

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kalnor_protocol::RunId;
use rustix::fs::{FlockOperation, Mode, OFlags, fchmod, flock};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};

use crate::backend::Backend;
use crate::cli::{
    ScheduleAddArgs, ScheduleArgs, ScheduleBefehl, ScheduleListArgs, ScheduleRemoveArgs,
    ScheduleRunDueArgs, ScheduleSystemdUnitArgs,
};
use crate::fehler::Fehler;
use crate::kette::dateien::{atomar_schreiben, ordner_anlegen};
use crate::kette::supervisor::budget_equiv_parsen;
use crate::konfig;
use crate::zugriff::Stufe;

/// Dateiname der Zeitplan-Konfiguration im Konfigurationsverzeichnis.
pub const DATEI_NAME: &str = "schedules.v1.json";
/// Dateiname der gemeinsamen Schreibsperre.
pub const LOCK_NAME: &str = "schedules.lock";
/// Aktuelle Schema-Version von `schedules.v1.json`.
pub const SCHEMA_VERSION: u32 = 1;
/// Kleinstes zulaessiges Intervall in Minuten (5 Minuten).
pub const INTERVAL_MIN_MINUTEN: u64 = 5;
/// Groesstes zulaessiges Intervall in Minuten (30 Tage = 43200 Minuten).
pub const INTERVAL_MAX_MINUTEN: u64 = 43_200;
/// Hoechstlaenge eines Job-Prompts in Zeichen.
pub const PROMPT_MAX_ZEICHEN: usize = 16_000;
/// Hoechstlaenge eines Job-Namens in Zeichen.
pub const NAME_MAX_ZEICHEN: usize = 120;
/// Hoechstlaenge einer Job-ID (Slug) in Zeichen.
pub const ID_MAX_ZEICHEN: usize = 64;
/// Hoechstlaenge eines Modellnamens in Zeichen.
pub const MODELL_MAX_ZEICHEN: usize = 128;
/// Hoechstzahl gespeicherter Jobs.
pub const MAX_JOBS: usize = 100;
/// Standard-Budget je Lauf in Mikro-USD ($1.00).
pub const STANDARD_BUDGET_EQUIV_USD_MICROS: u64 = 1_000_000;
/// Obergrenze fuer das Budget je Lauf in Mikro-USD ($1000.00).
pub const MAX_BUDGET_EQUIV_USD_MICROS: u64 = 1_000_000_000;
/// Maximale Dateigroesse von `schedules.v1.json` (1 MiB).
const DATEI_MAX_BYTES: u64 = 1_048_576;
/// Maximale gepufferte Ausgabe je Kindprozess-Kanal (256 KiB).
const KIND_AUSGABE_MAX_BYTES: u64 = 256 * 1024;
/// Maximale Laenge gespeicherter Fehlermeldungen in Zeichen.
const FEHLER_MAX_ZEICHEN: usize = 300;
/// Zeitlimit fuer einen einzelnen geplanten Kindprozess-Lauf (30 Minuten).
const KIND_LAUF_FRIST: Duration = Duration::from_secs(1800);
/// Nur der ganzzahlige Wert steuert die Pruefung im Kindprozess.
const JOB_BUDGET_ENV: &str = "KALNOR_SCHEDULE_BUDGET_EQUIV_USD_MICROS";

/// Dateiname der systemd User-Service-Unit.
pub const SYSTEMD_SERVICE_NAME: &str = "kalnor-schedule.service";
/// Dateiname der systemd User-Timer-Unit.
pub const SYSTEMD_TIMER_NAME: &str = "kalnor-schedule.timer";

/// Systemordner, in denen niemals ein geplanter Job laufen darf.
const VERBOTENE_SYSTEM_ORDNER: [&str; 12] = [
    "/etc", "/proc", "/sys", "/dev", "/run", "/var", "/root", "/boot", "/usr", "/bin", "/sbin",
    "/lib",
];

/// Exakte globale Ordner, die selbst kein Arbeitsverzeichnis sein duerfen.
const VERBOTENE_EXAKTE_ORDNER: [&str; 4] = ["/", "/tmp", "/var/tmp", "/dev/shm"];

/// Pfadkomponenten, die auf Geheimnisse hinweisen und in `cwd` immer verboten sind.
const VERBOTENE_KOMPONENTEN: [&str; 9] = [
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".docker",
    ".password-store",
    ".mozilla",
    "keyrings",
    "lib64",
];

/// Wurzelobjekt von `schedules.v1.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZeitplanDatei {
    /// Schemaversion (derzeit `SCHEMA_VERSION`).
    pub version: u32,
    /// Liste aller gespeicherten geplanten Jobs.
    pub jobs: Vec<ZeitplanJob>,
}

impl Default for ZeitplanDatei {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            jobs: Vec::new(),
        }
    }
}

/// Ein einzelner geplanter Auftrag mit Zugriffsstufe und Gegenwert-Budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZeitplanJob {
    /// Eindeutige Job-ID (Slug).
    pub id: String,
    /// Menschenlesbarer Name des Jobs.
    pub name: String,
    /// Kanonisches Arbeitsverzeichnis des Jobs.
    pub cwd: PathBuf,
    /// Geheimnisgefilterter Auftragstext.
    pub prompt: String,
    /// Ausfuehrungsintervall in Minuten (`5..=43200`).
    pub interval_minutes: u64,
    /// Zugriffsstufe (`none`, `read`, `write` oder `exec`).
    pub access: String,
    /// Optionales Backend aus der Registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// Optionale Modellvorgabe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Gegenwert-Budget pro Lauf in Mikro-USD.
    pub budget_equiv_usd_micros: u64,
    /// Ob der Job aktiv ist und ausgefuehrt werden soll.
    pub enabled: bool,
    /// Zeitpunkt des letzten Starts in Unix-Sekunden.
    #[serde(default)]
    pub last_run_at: Option<u64>,
    /// Run-ID des letzten Laufs, falls bekannt.
    #[serde(default)]
    pub last_run_id: Option<String>,
    /// Status des letzten Laufs (z. B. `ok` oder `error`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status: Option<String>,
    /// Gekuerzte Fehlermeldung des letzten fehlgeschlagenen Laufs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Eingabe zum Anlegen eines neuen geplanten Jobs.
#[derive(Debug, Clone)]
pub struct NeuerJob {
    /// Eindeutige Job-ID (Slug).
    pub id: String,
    /// Menschenlesbarer Name des Jobs.
    pub name: String,
    /// Arbeitsverzeichnis des Jobs.
    pub cwd: PathBuf,
    /// Auftragstext fuer `kalnor run --prompt-stdin`.
    pub prompt: String,
    /// Ausfuehrungsintervall in Minuten (`5..=43200`).
    pub interval_minutes: u64,
    /// Zugriffsstufe (`none`, `read`, `write` oder `exec`).
    pub access: String,
    /// Optionales Backend aus der Registry.
    pub backend: Option<String>,
    /// Optionale Modellvorgabe.
    pub model: Option<String>,
    /// Gegenwert-Budget pro Lauf in Mikro-USD.
    pub budget_equiv_usd_micros: u64,
    /// Ob der Job sofort aktiviert angelegt wird.
    pub enabled: bool,
}

/// Ergebnis eines einzelnen Jobs in `run-due`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobLaufErgebnis {
    /// Job-ID.
    pub id: String,
    /// Job-Name.
    pub name: String,
    /// Ob es sich um einen Trockenlauf ohne Start handelte.
    pub dry_run: bool,
    /// Ob der Job erfolgreich abgeschlossen oder vorgemerkt wurde.
    pub ok: bool,
    /// Run-ID des ausgefuehrten (oder letzten) Laufs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Geheimnisgefilterte Fehlerursache bei `ok == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fehler: Option<String>,
}

/// Generierte systemd User-Units fuer `kalnor schedule`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemdUnits {
    /// Dateiname der `.service`-Unit.
    pub service_name: String,
    /// Inhalt der `.service`-Unit.
    pub service: String,
    /// Dateiname der `.timer`-Unit.
    pub timer_name: String,
    /// Inhalt der `.timer`-Unit.
    pub timer: String,
}

/// RAII-Wache ueber das `0600`-Lockfile (`flock`).
pub struct ZeitplanSperre {
    datei: File,
}

impl Drop for ZeitplanSperre {
    fn drop(&mut self) {
        let _ = flock(&self.datei, FlockOperation::Unlock);
    }
}

/// Einstieg fuer `kalnor schedule <subcommand>`.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn der ausgewaehlte Unterbefehl fehlschlaegt.
pub fn ausfuehren(args: ScheduleArgs) -> Result<i32, Fehler> {
    match args.befehl {
        ScheduleBefehl::List(a) => befehl_list(a),
        ScheduleBefehl::Add(a) => befehl_add(a),
        ScheduleBefehl::Remove(a) => befehl_remove(a),
        ScheduleBefehl::RunDue(a) => befehl_run_due(a),
        ScheduleBefehl::SystemdUnit(a) => befehl_systemd_unit(a),
    }
}

fn konfig_ordner_pflicht() -> Result<PathBuf, Fehler> {
    konfig::konfig_verzeichnis().ok_or_else(|| {
        Fehler::Bedienung(
            "schedule: Konfigurationsverzeichnis nicht bestimmbar (KALNOR_CONFIG oder HOME setzen)"
                .to_owned(),
        )
    })
}

fn aktuelles_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

fn jetzt_unix_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn aktuelles_programm() -> Result<PathBuf, Fehler> {
    let mut pfad = std::env::current_exe()?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
        const SUFFIX: &[u8] = b" (deleted)";
        let bytes = pfad.as_os_str().as_bytes();
        if let Some(ohne) = bytes.strip_suffix(SUFFIX) {
            let kandidat = PathBuf::from(std::ffi::OsString::from_vec(ohne.to_vec()));
            if kandidat.is_file() {
                pfad = kandidat;
            }
        }
    }
    Ok(pfad)
}

fn befehl_list(args: ScheduleListArgs) -> Result<i32, Fehler> {
    let konfig_dir = konfig_ordner_pflicht()?;
    let datei = laden_aus(&konfig_dir)?;
    let jetzt = jetzt_unix_s();
    if args.json {
        let eintraege: Vec<serde_json::Value> = datei
            .jobs
            .iter()
            .map(|job| {
                serde_json::json!({
                    "id": job.id,
                    "name": job.name,
                    "cwd": job.cwd,
                    "interval_minutes": job.interval_minutes,
                    "access": job.access,
                    "backend": job.backend,
                    "model": job.model,
                    "budget_equiv_usd_micros": job.budget_equiv_usd_micros,
                    "budget_equiv_usd": micros_als_usd(job.budget_equiv_usd_micros),
                    "enabled": job.enabled,
                    "due": ist_faellig(job, jetzt),
                    "last_run_at": job.last_run_at,
                    "last_run_id": job.last_run_id,
                    "last_status": job.last_status,
                    "last_error": job.last_error,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "version": datei.version,
                "path": konfig_dir.join(DATEI_NAME),
                "jobs": eintraege,
            }))?
        );
        return Ok(0);
    }
    if datei.jobs.is_empty() {
        println!("Keine geplanten Automationen eingerichtet.");
        return Ok(0);
    }
    for job in &datei.jobs {
        let zustand = if !job.enabled {
            "deaktiviert"
        } else if ist_faellig(job, jetzt) {
            "fällig"
        } else {
            "wartend"
        };
        let status = job.last_status.as_deref().unwrap_or("-");
        let run = job.last_run_id.as_deref().unwrap_or("-");
        println!(
            "{} | {} | {} min | access={} | budget=${} | {} | letzter={} ({}) | {}",
            job.id,
            job.name,
            job.interval_minutes,
            job.access,
            micros_als_usd(job.budget_equiv_usd_micros),
            zustand,
            status,
            run,
            job.cwd.display()
        );
    }
    Ok(0)
}

fn prompt_aus_args(args: &ScheduleAddArgs) -> Result<String, Fehler> {
    if args.prompt_stdin {
        let mut puffer = String::new();
        let max_bytes = (PROMPT_MAX_ZEICHEN * 4) as u64 + 1;
        std::io::stdin()
            .take(max_bytes)
            .read_to_string(&mut puffer)?;
        return Ok(puffer);
    }
    if let Some(text) = &args.prompt_opt {
        return Ok(text.clone());
    }
    if !args.prompt.is_empty() {
        return Ok(args.prompt.join(" "));
    }
    Err(Fehler::Bedienung(
        "schedule add: Auftrag fehlt (--prompt TEXT, --prompt-stdin oder nach `--`)".to_owned(),
    ))
}

fn befehl_add(args: ScheduleAddArgs) -> Result<i32, Fehler> {
    let konfig_dir = konfig_ordner_pflicht()?;
    let geschuetzt = konfig::geschuetzte_pfade()?;
    let home = aktuelles_home();
    let prompt = prompt_aus_args(&args)?;
    let budget_micros = match &args.budget_equiv_usd {
        Some(text) => budget_equiv_parsen(text).map_err(Fehler::Bedienung)?,
        None => STANDARD_BUDGET_EQUIV_USD_MICROS,
    };
    let neu = NeuerJob {
        id: args.id,
        name: args.name,
        cwd: args.cwd,
        prompt,
        interval_minutes: args.interval,
        access: args.access.unwrap_or_else(|| "read".to_owned()),
        backend: args.backend,
        model: args.model,
        budget_equiv_usd_micros: budget_micros,
        enabled: !args.disabled,
    };
    let job = job_hinzufuegen_in(&konfig_dir, &geschuetzt, home.as_deref(), neu)?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&job)?);
    } else {
        println!(
            "Job {} ({}) gespeichert: alle {} min, access={}, budget=${}, cwd={}",
            job.id,
            job.name,
            job.interval_minutes,
            job.access,
            micros_als_usd(job.budget_equiv_usd_micros),
            job.cwd.display()
        );
    }
    Ok(0)
}

fn befehl_remove(args: ScheduleRemoveArgs) -> Result<i32, Fehler> {
    let konfig_dir = konfig_ordner_pflicht()?;
    let entfernt = job_entfernen_in(&konfig_dir, &args.id)?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "removed": true,
                "id": entfernt.id,
                "name": entfernt.name,
            }))?
        );
    } else {
        println!("Job {} ({}) entfernt.", entfernt.id, entfernt.name);
    }
    Ok(0)
}

fn befehl_run_due(args: ScheduleRunDueArgs) -> Result<i32, Fehler> {
    let konfig_dir = konfig_ordner_pflicht()?;
    let daten_dir = konfig::daten_verzeichnis()?;
    let geschuetzt = konfig::geschuetzte_pfade_mit(daten_dir.clone())?;
    let home = aktuelles_home();
    let programm = aktuelles_programm()?;
    let jetzt = jetzt_unix_s();
    let ergebnisse = run_due_in(
        &konfig_dir,
        &daten_dir,
        &geschuetzt,
        home.as_deref(),
        &programm,
        jetzt,
        args.dry_run,
    )?;
    let hat_fehler = ergebnisse.iter().any(|e| !e.ok);
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "dry_run": args.dry_run,
                "checked_at": jetzt,
                "due_count": ergebnisse.len(),
                "results": ergebnisse,
            }))?
        );
    } else if ergebnisse.is_empty() {
        println!("Keine fälligen Jobs.");
    } else {
        for e in &ergebnisse {
            if e.dry_run {
                println!("[dry-run] fällig: {} ({})", e.id, e.name);
            } else if e.ok {
                let run = e.run_id.as_deref().unwrap_or("-");
                println!("[ok] {} ({}) run={run}", e.id, e.name);
            } else {
                let grund = e.fehler.as_deref().unwrap_or("unbekannter Fehler");
                println!("[fehler] {} ({}): {grund}", e.id, e.name);
            }
        }
    }
    Ok(if hat_fehler { 1 } else { 0 })
}

fn befehl_systemd_unit(args: ScheduleSystemdUnitArgs) -> Result<i32, Fehler> {
    let programm = aktuelles_programm()?;
    let units = systemd_units_bauen(&programm, args.timer_minutes)?;
    if args.install {
        let ziel = systemd_user_ordner()?;
        let (service_pfad, timer_pfad) = systemd_units_installieren(&ziel, &units)?;
        if args.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "installed": true,
                    "service_path": service_pfad,
                    "timer_path": timer_pfad,
                    "next_steps": [
                        "systemctl --user daemon-reload",
                        "systemctl --user enable --now kalnor-schedule.timer"
                    ]
                }))?
            );
        } else {
            println!("Installiert:");
            println!("  {}", service_pfad.display());
            println!("  {}", timer_pfad.display());
            println!();
            println!("Aktivierung (bewusst manuell, nicht automatisch ausgeführt):");
            println!("  systemctl --user daemon-reload");
            println!("  systemctl --user enable --now {SYSTEMD_TIMER_NAME}");
        }
        return Ok(0);
    }
    if args.json {
        let ziel = systemd_user_ordner().ok();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "service_name": units.service_name,
                "service": units.service,
                "timer_name": units.timer_name,
                "timer": units.timer,
                "install_dir": ziel,
            }))?
        );
    } else {
        println!("# {SYSTEMD_SERVICE_NAME}");
        print!("{}", units.service);
        println!();
        println!("# {SYSTEMD_TIMER_NAME}");
        print!("{}", units.timer);
    }
    Ok(0)
}

/// Formatiert ganzzahlige Mikro-USD ohne Gleitkommazahlen als Dezimaltext (mindestens 2 Nachkommastellen).
#[must_use]
pub fn micros_als_usd(micros: u64) -> String {
    let ganz = micros / 1_000_000;
    let bruch = micros % 1_000_000;
    let voll = format!("{bruch:06}");
    let gekuerzt = voll.trim_end_matches('0');
    let nach = if gekuerzt.len() < 2 {
        &voll[..2]
    } else {
        gekuerzt
    };
    format!("{ganz}.{nach}")
}

/// Prueft eine Job-ID (Slug: `^[a-z0-9][a-z0-9_-]{0,63}$`).
///
/// # Errors
///
/// Gibt `Err(Fehler::Bedienung)` zurueck, wenn `id` leer, zu lang oder nicht slug-konform ist.
pub fn id_pruefen(id: &str) -> Result<String, Fehler> {
    if id.is_empty() || id.len() > ID_MAX_ZEICHEN {
        return Err(Fehler::Bedienung(format!(
            "schedule: ungültige id {id:?} (1..={ID_MAX_ZEICHEN} Zeichen)"
        )));
    }
    let bytes = id.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return Err(Fehler::Bedienung(format!(
            "schedule: ungültige id {id:?} (muss mit a-z oder 0-9 beginnen)"
        )));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
    {
        return Err(Fehler::Bedienung(format!(
            "schedule: ungültige id {id:?} (nur a-z, 0-9, '-' und '_' erlaubt)"
        )));
    }
    Ok(id.to_owned())
}

/// Prueft und bereinigt den menschenlesbaren Namen (ohne Steuerzeichen, geheimnisgefiltert).
///
/// # Errors
///
/// Gibt `Err(Fehler::Bedienung)` zurueck, wenn `name` Steuerzeichen enthaelt, leer oder
/// zu lang ist (auch nach Geheimnisfilterung).
pub fn name_pruefen(name: &str) -> Result<String, Fehler> {
    if name.chars().any(char::is_control) {
        return Err(Fehler::Bedienung(
            "schedule: name darf keine Steuerzeichen enthalten".to_owned(),
        ));
    }
    let getrimmt = name.trim();
    if getrimmt.is_empty() || getrimmt.chars().count() > NAME_MAX_ZEICHEN {
        return Err(Fehler::Bedienung(format!(
            "schedule: name muss 1..={NAME_MAX_ZEICHEN} Zeichen lang sein"
        )));
    }
    let gefiltert = kalnor_security::filtern(getrimmt);
    if gefiltert.trim().is_empty() {
        return Err(Fehler::Bedienung(
            "schedule: name ist nach Geheimnisfilterung leer".to_owned(),
        ));
    }
    Ok(gefiltert)
}

/// Prueft den Prompt auf NUL, Laengenlimit und schwaerzt Geheimnisse.
///
/// # Errors
///
/// Gibt `Err(Fehler::Bedienung)` zurueck, wenn `prompt` NUL enthaelt, leer oder zu lang
/// ist (auch nach Geheimnisfilterung).
pub fn prompt_pruefen(prompt: &str) -> Result<String, Fehler> {
    if prompt.contains('\0') {
        return Err(Fehler::Bedienung(
            "schedule: prompt darf kein NUL-Zeichen enthalten".to_owned(),
        ));
    }
    let getrimmt = prompt.trim();
    if getrimmt.is_empty() {
        return Err(Fehler::Bedienung(
            "schedule: prompt darf nicht leer sein".to_owned(),
        ));
    }
    if getrimmt.chars().count() > PROMPT_MAX_ZEICHEN {
        return Err(Fehler::Bedienung(format!(
            "schedule: prompt zu lang (höchstens {PROMPT_MAX_ZEICHEN} Zeichen)"
        )));
    }
    let gefiltert = kalnor_security::filtern(getrimmt);
    if gefiltert.trim().is_empty() {
        return Err(Fehler::Bedienung(
            "schedule: prompt ist nach Geheimnisfilterung leer".to_owned(),
        ));
    }
    Ok(gefiltert)
}

/// Prueft das Intervall (5..=43200 Minuten).
///
/// # Errors
///
/// Gibt `Err(Fehler::Bedienung)` zurueck, wenn `minuten` ausserhalb von
/// `INTERVAL_MIN_MINUTEN..=INTERVAL_MAX_MINUTEN` liegt.
pub fn interval_pruefen(minuten: u64) -> Result<u64, Fehler> {
    if !(INTERVAL_MIN_MINUTEN..=INTERVAL_MAX_MINUTEN).contains(&minuten) {
        return Err(Fehler::Bedienung(format!(
            "schedule: interval_minutes {minuten} außerhalb der Grenzen ({INTERVAL_MIN_MINUTEN}..={INTERVAL_MAX_MINUTEN})"
        )));
    }
    Ok(minuten)
}

/// Prueft die Zugriffsstufe (`none`, `read`, `write`, `exec`).
///
/// # Errors
///
/// Gibt `Err(Fehler::Bedienung)` zurueck, wenn `access` keine bekannte Zugriffsstufe ist.
pub fn access_pruefen(access: &str) -> Result<String, Fehler> {
    Stufe::parsen(access)
        .map(|s| s.name().to_owned())
        .ok_or_else(|| {
            Fehler::Bedienung(format!(
                "schedule: ungültiger access {access:?} (erlaubt: none, read, write, exec)"
            ))
        })
}

/// Prueft das optionale Backend ueber die Registry.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn `backend` leer ist, NUL enthaelt oder unbekannt ist.
pub fn backend_pruefen(backend: Option<&str>) -> Result<Option<String>, Fehler> {
    let Some(roh) = backend else {
        return Ok(None);
    };
    if roh.contains('\0') || roh.trim().is_empty() {
        return Err(Fehler::Bedienung(
            "schedule: backend darf nicht leer sein".to_owned(),
        ));
    }
    let geparst = Backend::parsen(Some(roh.trim()))?;
    Ok(Some(geparst.name().to_owned()))
}

/// Prueft das optionale Modell (ohne Steuerzeichen, max. 128 Zeichen).
///
/// # Errors
///
/// Gibt `Err(Fehler::Bedienung)` zurueck, wenn `model` Steuerzeichen enthaelt, leer oder
/// laenger als `MODELL_MAX_ZEICHEN` ist.
pub fn model_pruefen(model: Option<&str>) -> Result<Option<String>, Fehler> {
    let Some(roh) = model else {
        return Ok(None);
    };
    if roh.chars().any(char::is_control) {
        return Err(Fehler::Bedienung(
            "schedule: model darf keine Steuerzeichen enthalten".to_owned(),
        ));
    }
    let getrimmt = roh.trim();
    if getrimmt.is_empty() || getrimmt.chars().count() > MODELL_MAX_ZEICHEN {
        return Err(Fehler::Bedienung(format!(
            "schedule: model muss 1..={MODELL_MAX_ZEICHEN} Zeichen lang sein"
        )));
    }
    Ok(Some(getrimmt.to_owned()))
}

/// Prueft das Budget in Mikro-USD (Ganzzahl, > 0 und <= Obergrenze).
///
/// # Errors
///
/// Gibt `Err(Fehler::Bedienung)` zurueck, wenn `micros` null oder groesser als
/// `MAX_BUDGET_EQUIV_USD_MICROS` ist.
pub fn budget_pruefen(micros: u64) -> Result<u64, Fehler> {
    if micros == 0 || micros > MAX_BUDGET_EQUIV_USD_MICROS {
        return Err(Fehler::Bedienung(format!(
            "schedule: budget_equiv_usd_micros muss zwischen 1 und {MAX_BUDGET_EQUIV_USD_MICROS} liegen"
        )));
    }
    Ok(micros)
}

fn kanonisch_teilweise(pfad: &Path) -> PathBuf {
    let absolut = std::path::absolute(pfad).unwrap_or_else(|_| pfad.to_path_buf());
    let mut rest = Vec::new();
    let mut aktuell = absolut.as_path();
    loop {
        if let Ok(k) = fs::canonicalize(aktuell) {
            return rest.iter().rev().fold(k, |p, t| p.join(t));
        }
        match (aktuell.parent(), aktuell.file_name()) {
            (Some(eltern), Some(name)) => {
                rest.push(name.to_os_string());
                aktuell = eltern;
            }
            _ => return absolut,
        }
    }
}

/// Prueft ein Arbeitsverzeichnis (`cwd`): muss absolut, ohne `..`, ein bestehender Ordner
/// und ausserhalb aller geschuetzten Pfade, Systemordner und versteckten `$HOME`-Ordner sein.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn `cwd` leer, relativ, nicht vorhanden, kein Verzeichnis oder
/// innerhalb eines geschuetzten Pfads liegt.
pub fn cwd_pruefen_mit(
    cwd: &Path,
    geschuetzt: &[(String, PathBuf)],
    home: Option<&Path>,
) -> Result<PathBuf, Fehler> {
    if cwd.as_os_str().is_empty() || cwd.to_string_lossy().contains('\0') {
        return Err(Fehler::Bedienung(
            "schedule: cwd ungültig (leer oder NUL-Zeichen)".to_owned(),
        ));
    }
    if !cwd.is_absolute() {
        return Err(Fehler::Bedienung(format!(
            "schedule: cwd muss ein absoluter Pfad sein: {}",
            cwd.display()
        )));
    }
    if cwd.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(Fehler::Bedienung(format!(
            "schedule: cwd darf kein '..' enthalten: {}",
            cwd.display()
        )));
    }
    let meta = fs::metadata(cwd).map_err(|_| {
        Fehler::Bedienung(format!(
            "schedule: cwd existiert nicht oder ist nicht lesbar: {}",
            cwd.display()
        ))
    })?;
    if !meta.is_dir() {
        return Err(Fehler::Bedienung(format!(
            "schedule: cwd ist kein Verzeichnis: {}",
            cwd.display()
        )));
    }
    let kanonisch = fs::canonicalize(cwd)?;

    for verboten in VERBOTENE_EXAKTE_ORDNER {
        if kanonisch == Path::new(verboten) {
            return Err(Fehler::Bedienung(format!(
                "schedule: cwd {verboten} ist ein geschützter Systemordner"
            )));
        }
    }
    for system in VERBOTENE_SYSTEM_ORDNER {
        let sp = Path::new(system);
        if kanonisch == sp || kanonisch.starts_with(sp) {
            return Err(Fehler::Bedienung(format!(
                "schedule: cwd {} liegt in einem geschützten Systemordner ({system})",
                kanonisch.display()
            )));
        }
    }
    if kanonisch.components().any(|c| {
        matches!(c, Component::Normal(name) if VERBOTENE_KOMPONENTEN.iter().any(|v| name == *v))
    }) {
        return Err(Fehler::Bedienung(format!(
            "schedule: cwd {} enthält eine geschützte Geheimnis-Komponente",
            kanonisch.display()
        )));
    }
    if let Some(h) = home {
        let h_kan = kanonisch_teilweise(h);
        if h_kan.starts_with(&kanonisch) {
            return Err(Fehler::Bedienung(format!(
                "schedule: cwd {} darf nicht $HOME ({}) selbst oder ein Vorfahr sein",
                kanonisch.display(),
                h_kan.display()
            )));
        }
        if let Ok(rest) = kanonisch.strip_prefix(&h_kan)
            && rest
                .components()
                .any(|c| matches!(c, Component::Normal(n) if n.to_string_lossy().starts_with('.')))
        {
            return Err(Fehler::Bedienung(format!(
                "schedule: cwd {} liegt in einem versteckten Ordner unter $HOME",
                kanonisch.display()
            )));
        }
    }
    for (name, g) in geschuetzt {
        let gk = kanonisch_teilweise(g);
        if kanonisch.starts_with(&gk) || gk.starts_with(&kanonisch) {
            return Err(Fehler::Bedienung(format!(
                "schedule: cwd {} überschneidet sich mit geschütztem Pfad {name} ({})",
                kanonisch.display(),
                gk.display()
            )));
        }
    }
    Ok(kanonisch)
}

/// Liest `schedules.v1.json` defensiv (`O_NOFOLLOW`, `O_NONBLOCK`, Groessen- und Besitzpruefung).
/// Fehlt die Datei, wird eine leere Liste mit Version 1 geliefert.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn die Datei ein Symlink, fremdbesessen, zu offen berechtigt, zu
/// gross oder ungueltiges JSON ist oder Version/IDs unzulaessig sind.
pub fn laden_aus(konfig_dir: &Path) -> Result<ZeitplanDatei, Fehler> {
    let pfad = konfig_dir.join(DATEI_NAME);
    match fs::symlink_metadata(&pfad) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(Fehler::Bedienung(format!(
                    "schedule: {} ist keine reguläre Datei (Symlinks sind abgelehnt)",
                    pfad.display()
                )));
            }
        }
        Err(f) if f.kind() == std::io::ErrorKind::NotFound => return Ok(ZeitplanDatei::default()),
        Err(f) => return Err(Fehler::Io(f)),
    }
    let datei = match OpenOptions::new()
        .read(true)
        .custom_flags(
            (OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC)
                .bits()
                .cast_signed(),
        )
        .open(&pfad)
    {
        Ok(d) => d,
        Err(f) if f.kind() == std::io::ErrorKind::NotFound => return Ok(ZeitplanDatei::default()),
        Err(f) => return Err(Fehler::Io(f)),
    };
    let meta = datei.metadata()?;
    if !meta.is_file() {
        return Err(Fehler::Bedienung(format!(
            "schedule: {} ist keine reguläre Datei",
            pfad.display()
        )));
    }
    if meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(Fehler::Bedienung(format!(
            "schedule: {} gehört einem anderen Benutzer",
            pfad.display()
        )));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(Fehler::Bedienung(format!(
            "schedule: {} ist für Gruppe oder andere schreibbar (erwartet 0600)",
            pfad.display()
        )));
    }
    let mut roh = String::new();
    datei.take(DATEI_MAX_BYTES + 1).read_to_string(&mut roh)?;
    if roh.len() as u64 > DATEI_MAX_BYTES {
        return Err(Fehler::Bedienung(format!(
            "schedule: {} überschreitet 1 MiB",
            pfad.display()
        )));
    }
    let daten: ZeitplanDatei = serde_json::from_str(&roh)?;
    if daten.version != SCHEMA_VERSION {
        return Err(Fehler::Bedienung(format!(
            "schedule: unbekannte Schema-Version {} (erwartet {SCHEMA_VERSION})",
            daten.version
        )));
    }
    if daten.jobs.len() > MAX_JOBS {
        return Err(Fehler::Bedienung(format!(
            "schedule: zu viele Jobs ({}, höchstens {MAX_JOBS})",
            daten.jobs.len()
        )));
    }
    let mut gesehen = BTreeSet::new();
    for job in &daten.jobs {
        id_pruefen(&job.id)?;
        if !gesehen.insert(job.id.as_str()) {
            return Err(Fehler::Bedienung(format!(
                "schedule: doppelte Job-ID {}",
                job.id
            )));
        }
    }
    Ok(daten)
}

/// Ersetzt die gesamte Zeitplandatei unter derselben Sperre wie die CLI.
/// Aenderungen am bestehenden Stand muessen bereits vor dem Laden sperren.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn die Sperre belegt ist, Ordner/Zieldatei unsicher sind oder das
/// atomare Schreiben fehlschlaegt.
pub fn speichern_in(konfig_dir: &Path, daten: &ZeitplanDatei) -> Result<(), Fehler> {
    speichern_gesperrt(konfig_dir, daten, &sperre_nehmen(konfig_dir)?)
}

/// Schreibt den unter der gemeinsamen Sperre geladenen Stand atomar mit Rechten `0600`.
fn speichern_gesperrt(
    konfig_dir: &Path,
    daten: &ZeitplanDatei,
    _sperre: &ZeitplanSperre,
) -> Result<(), Fehler> {
    if let Ok(meta) = fs::symlink_metadata(konfig_dir)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err(Fehler::Bedienung(format!(
            "schedule: Konfigurationsordner {} ist kein reguläres Verzeichnis",
            konfig_dir.display()
        )));
    }
    ordner_anlegen(konfig_dir)?;
    let pfad = konfig_dir.join(DATEI_NAME);
    if let Ok(meta) = fs::symlink_metadata(&pfad)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(Fehler::Bedienung(format!(
            "schedule: {} ist ein Symlink oder keine reguläre Datei",
            pfad.display()
        )));
    }
    let mut text = serde_json::to_string_pretty(daten)?;
    text.push('\n');
    atomar_schreiben(&pfad, text.as_bytes())?;
    Ok(())
}

/// Legt einen validierten Job in `schedules.v1.json` an (atomar `0600`).
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn ein Feld ungueltig ist, die Sperre belegt ist, `MAX_JOBS`
/// erreicht ist, die ID schon existiert oder Lesen/Schreiben fehlschlaegt.
pub fn job_hinzufuegen_in(
    konfig_dir: &Path,
    geschuetzt: &[(String, PathBuf)],
    home: Option<&Path>,
    neu: NeuerJob,
) -> Result<ZeitplanJob, Fehler> {
    let id = id_pruefen(&neu.id)?;
    let name = name_pruefen(&neu.name)?;
    let cwd = cwd_pruefen_mit(&neu.cwd, geschuetzt, home)?;
    let prompt = prompt_pruefen(&neu.prompt)?;
    let interval_minutes = interval_pruefen(neu.interval_minutes)?;
    let access = access_pruefen(&neu.access)?;
    let backend = backend_pruefen(neu.backend.as_deref())?;
    let model = model_pruefen(neu.model.as_deref())?;
    let budget_equiv_usd_micros = budget_pruefen(neu.budget_equiv_usd_micros)?;

    let sperre = sperre_nehmen(konfig_dir)?;
    let mut datei = laden_aus(konfig_dir)?;
    if datei.jobs.len() >= MAX_JOBS {
        return Err(Fehler::Bedienung(format!(
            "schedule: höchstens {MAX_JOBS} geplante Jobs erlaubt"
        )));
    }
    if datei.jobs.iter().any(|j| j.id == id) {
        return Err(Fehler::Bedienung(format!(
            "schedule: Job mit id {id:?} existiert bereits"
        )));
    }
    let job = ZeitplanJob {
        id,
        name,
        cwd,
        prompt,
        interval_minutes,
        access,
        backend,
        model,
        budget_equiv_usd_micros,
        enabled: neu.enabled,
        last_run_at: None,
        last_run_id: None,
        last_status: None,
        last_error: None,
    };
    datei.jobs.push(job.clone());
    speichern_gesperrt(konfig_dir, &datei, &sperre)?;
    Ok(job)
}

/// Entfernt einen Job anhand seiner ID aus `schedules.v1.json`.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn die ID ungueltig ist, die Sperre belegt ist, der Job fehlt
/// oder Lesen/Schreiben fehlschlaegt.
pub fn job_entfernen_in(konfig_dir: &Path, id: &str) -> Result<ZeitplanJob, Fehler> {
    let id = id_pruefen(id)?;
    let sperre = sperre_nehmen(konfig_dir)?;
    let mut datei = laden_aus(konfig_dir)?;
    let Some(pos) = datei.jobs.iter().position(|j| j.id == id) else {
        return Err(Fehler::Bedienung(format!(
            "schedule: Job {id:?} nicht gefunden"
        )));
    };
    let entfernt = datei.jobs.remove(pos);
    speichern_gesperrt(konfig_dir, &datei, &sperre)?;
    Ok(entfernt)
}

/// Prueft, ob ein Job zum Zeitpunkt `jetzt_s` (Unix-Sekunden) faellig ist.
#[must_use]
pub fn ist_faellig(job: &ZeitplanJob, jetzt_s: u64) -> bool {
    if !job.enabled {
        return false;
    }
    match job.last_run_at {
        None => true,
        Some(letzter) => {
            let abstand_s = job.interval_minutes.saturating_mul(60);
            letzter.saturating_add(abstand_s) <= jetzt_s
        }
    }
}

/// Nimmt die nicht-blockierende `flock`-Sperre auf `<konfig_dir>/schedules.lock` (`0600`).
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn Ordner oder Lockfile unsicher sind, die Sperre bereits belegt
/// ist oder das Oeffnen/Sperren fehlschlaegt.
pub fn sperre_nehmen(konfig_dir: &Path) -> Result<ZeitplanSperre, Fehler> {
    if let Ok(meta) = fs::symlink_metadata(konfig_dir)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err(Fehler::Bedienung(format!(
            "schedule: Konfigurationsordner {} ist kein reguläres Verzeichnis",
            konfig_dir.display()
        )));
    }
    ordner_anlegen(konfig_dir)?;
    let pfad = konfig_dir.join(LOCK_NAME);
    if let Ok(meta) = fs::symlink_metadata(&pfad)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(Fehler::Bedienung(format!(
            "schedule: Lockfile {} ist kein regulärer Dateieintrag",
            pfad.display()
        )));
    }
    let datei = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags((OFlags::NOFOLLOW | OFlags::CLOEXEC).bits().cast_signed())
        .open(&pfad)?;
    let meta = datei.metadata()?;
    if !meta.is_file() {
        return Err(Fehler::Bedienung(format!(
            "schedule: Lockfile {} ist keine reguläre Datei",
            pfad.display()
        )));
    }
    if meta.mode() & 0o077 != 0 {
        fchmod(&datei, Mode::from_raw_mode(0o600)).map_err(std::io::Error::from)?;
    }
    match flock(&datei, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(ZeitplanSperre { datei }),
        Err(Errno::WOULDBLOCK) => Err(Fehler::Bedienung(
            "schedule: Zeitplan wird gerade verwendet (Lockfile ist gesperrt). Bitte erneut versuchen.".to_owned(),
        )),
        Err(fehler) => Err(Fehler::Io(std::io::Error::from(fehler))),
    }
}

fn kuerze_text(text: &str, max_zeichen: usize) -> String {
    let mut aus: String = text.chars().take(max_zeichen).collect();
    if text.chars().count() > max_zeichen {
        aus.push_str("...");
    }
    aus
}

fn extrahiere_run_id(stderr_text: &str) -> Option<String> {
    for zeile in stderr_text.lines() {
        if let Some(rest) = zeile.trim().strip_prefix("run:") {
            let kandidat = rest.trim();
            if RunId::parse(kandidat).is_ok() {
                return Some(kandidat.to_owned());
            }
        }
    }
    None
}

fn warte_auf_job_kind(
    mut kind: std::process::Child,
) -> (Result<std::process::ExitStatus, String>, String) {
    let stdout_leser = kind.stdout.take().map(|out| {
        std::thread::spawn(move || {
            let mut puffer = Vec::new();
            let _ = out.take(KIND_AUSGABE_MAX_BYTES).read_to_end(&mut puffer);
            puffer
        })
    });
    let stderr_leser = kind.stderr.take().map(|err| {
        std::thread::spawn(move || {
            let mut puffer = Vec::new();
            let _ = err.take(KIND_AUSGABE_MAX_BYTES).read_to_end(&mut puffer);
            puffer
        })
    });

    let start = Instant::now();
    let status = loop {
        match kind.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) if start.elapsed() < KIND_LAUF_FRIST => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = kind.kill();
                let _ = kind.wait();
                break Err("Zeitlimit (1800 s) überschritten".to_owned());
            }
            Err(fehler) => {
                let _ = kind.kill();
                let _ = kind.wait();
                break Err(format!("Warten auf Kindprozess fehlgeschlagen: {fehler}"));
            }
        }
    };

    let _stdout = stdout_leser.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr_bytes = stderr_leser.and_then(|h| h.join().ok()).unwrap_or_default();
    (status, String::from_utf8_lossy(&stderr_bytes).into_owned())
}

fn job_kind_ausfuehren(
    programm: &Path,
    konfig_dir: &Path,
    daten_dir: &Path,
    job: &ZeitplanJob,
    kanon_cwd: &Path,
) -> (bool, Option<String>, Option<String>) {
    let mut befehl = Command::new(programm);
    befehl
        .arg("run")
        .arg("--cwd")
        .arg(kanon_cwd)
        .arg("--access")
        .arg(&job.access);
    if let Some(backend) = &job.backend {
        befehl.arg("--backend").arg(backend);
    }
    if let Some(model) = &job.model {
        befehl.arg("--model").arg(model);
    }
    befehl
        .arg("--prompt-stdin")
        .env("KALNOR_DATA", daten_dir)
        .env("KALNOR_CONFIG", konfig_dir)
        .env("KALNOR_SCHEDULE_JOB_ID", &job.id)
        .env(JOB_BUDGET_ENV, job.budget_equiv_usd_micros.to_string())
        .env(
            "KALNOR_SCHEDULE_BUDGET_EQUIV_USD",
            micros_als_usd(job.budget_equiv_usd_micros),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut kind = match befehl.spawn() {
        Ok(k) => k,
        Err(fehler) => {
            return (
                false,
                None,
                Some(kuerze_text(
                    &kalnor_security::filtern(&format!("Kindprozess nicht startbar: {fehler}")),
                    FEHLER_MAX_ZEICHEN,
                )),
            );
        }
    };

    if let Some(mut stdin) = kind.stdin.take() {
        let prompt_bytes = job.prompt.as_bytes().to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&prompt_bytes);
            let _ = stdin.flush();
        });
    }

    let (status, stderr_text) = warte_auf_job_kind(kind);
    let run_id = extrahiere_run_id(&stderr_text);

    match status {
        Ok(st) if st.success() => (true, run_id, None),
        Ok(st) => {
            let code = st
                .code()
                .map_or_else(|| "Signal".to_owned(), |c| c.to_string());
            let zeilen = stderr_text.lines().map(str::trim);
            let detail = zeilen
                .clone()
                .find(|z| z.starts_with("budget:") || z.starts_with("unknown_cost:"))
                .or_else(|| {
                    zeilen
                        .rev()
                        .find(|z| !z.is_empty() && !z.starts_with("run:"))
                })
                .unwrap_or("");
            let meldung = if detail.is_empty() {
                format!("Kindprozess endete mit Exitcode {code}")
            } else {
                format!("Exitcode {code}: {detail}")
            };
            (
                false,
                run_id,
                Some(kuerze_text(
                    &kalnor_security::filtern(&meldung),
                    FEHLER_MAX_ZEICHEN,
                )),
            )
        }
        Err(grund) => (
            false,
            run_id,
            Some(kuerze_text(
                &kalnor_security::filtern(&grund),
                FEHLER_MAX_ZEICHEN,
            )),
        ),
    }
}

/// Fuehrt alle faelligen aktivierten Jobs aus (oder listet sie bei `dry_run = true` ohne Start).
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn die Zeitplandatei nicht geladen/gesperrt oder der
/// aktualisierte Zustand nicht gespeichert werden kann.
pub fn run_due_in(
    konfig_dir: &Path,
    daten_dir: &Path,
    geschuetzt: &[(String, PathBuf)],
    home: Option<&Path>,
    programm: &Path,
    jetzt_s: u64,
    dry_run: bool,
) -> Result<Vec<JobLaufErgebnis>, Fehler> {
    if dry_run {
        let datei = laden_aus(konfig_dir)?;
        let ergebnisse = datei
            .jobs
            .iter()
            .filter(|j| ist_faellig(j, jetzt_s))
            .map(|j| JobLaufErgebnis {
                id: j.id.clone(),
                name: j.name.clone(),
                dry_run: true,
                ok: true,
                run_id: j.last_run_id.clone(),
                fehler: None,
            })
            .collect();
        return Ok(ergebnisse);
    }

    let sperre = sperre_nehmen(konfig_dir)?;
    let mut datei = laden_aus(konfig_dir)?;
    let faellige_indizes: Vec<usize> = datei
        .jobs
        .iter()
        .enumerate()
        .filter_map(|(i, j)| ist_faellig(j, jetzt_s).then_some(i))
        .collect();

    let mut ergebnisse = Vec::with_capacity(faellige_indizes.len());
    for idx in faellige_indizes {
        let job_snapshot = datei.jobs[idx].clone();
        // Tiefenpruefung vor jedem Start (auch gegen handeditierte schedules.v1.json).
        let pruefung = (|| -> Result<PathBuf, Fehler> {
            interval_pruefen(job_snapshot.interval_minutes)?;
            access_pruefen(&job_snapshot.access)?;
            backend_pruefen(job_snapshot.backend.as_deref())?;
            model_pruefen(job_snapshot.model.as_deref())?;
            budget_pruefen(job_snapshot.budget_equiv_usd_micros)?;
            prompt_pruefen(&job_snapshot.prompt)?;
            cwd_pruefen_mit(&job_snapshot.cwd, geschuetzt, home)
        })();

        let (ok, run_id, fehler) = match pruefung {
            Ok(kanon_cwd) => {
                job_kind_ausfuehren(programm, konfig_dir, daten_dir, &job_snapshot, &kanon_cwd)
            }
            Err(err) => (
                false,
                None,
                Some(kuerze_text(
                    &kalnor_security::filtern(&err.to_string()),
                    FEHLER_MAX_ZEICHEN,
                )),
            ),
        };

        let job = &mut datei.jobs[idx];
        job.last_run_at = Some(jetzt_s);
        job.last_run_id = run_id.clone();
        job.last_status = Some(if ok { "ok" } else { "error" }.to_owned());
        job.last_error = fehler.clone();

        speichern_gesperrt(konfig_dir, &datei, &sperre)?;
        ergebnisse.push(JobLaufErgebnis {
            id: job_snapshot.id,
            name: job_snapshot.name,
            dry_run: false,
            ok,
            run_id,
            fehler,
        });
    }

    Ok(ergebnisse)
}

fn systemd_exec_pfad_escapen(programm: &Path) -> Result<String, Fehler> {
    if !programm.is_absolute() {
        return Err(Fehler::Bedienung(format!(
            "schedule systemd-unit: Binary-Pfad muss absolut sein: {}",
            programm.display()
        )));
    }
    let text = programm.to_str().ok_or_else(|| {
        Fehler::Bedienung("schedule systemd-unit: Binary-Pfad ist kein gültiges UTF-8".to_owned())
    })?;
    if text.chars().any(char::is_control) {
        return Err(Fehler::Bedienung(
            "schedule systemd-unit: Binary-Pfad enthält Steuerzeichen".to_owned(),
        ));
    }
    let escaped = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    if escaped.contains(' ') || escaped.contains('\t') {
        Ok(format!("\"{escaped}\""))
    } else {
        Ok(escaped)
    }
}

/// Erzeugt gehaertete systemd User-Units (`kalnor-schedule.service` & `kalnor-schedule.timer`).
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn `timer_minuten` ausserhalb der erlaubten Grenzen liegt oder
/// `programm` nicht sicher fuer systemd escaped werden kann.
pub fn systemd_units_bauen(programm: &Path, timer_minuten: u64) -> Result<SystemdUnits, Fehler> {
    let timer_minuten = interval_pruefen(timer_minuten)?;
    let bin = systemd_exec_pfad_escapen(programm)?;
    let service = format!(
        "\
[Unit]
Description=Kalnor geplante Automationen (fällige Jobs ausführen)
After=network-online.target

[Service]
Type=oneshot
ExecStart={bin} schedule run-due
Delegate=yes
UMask=0077
NoNewPrivileges=yes
RestrictSUIDSGID=yes
LockPersonality=yes
Nice=10
IOSchedulingClass=idle
TasksMax=256
TimeoutStartSec=1800
StandardOutput=journal
StandardError=journal
"
    );
    let timer = format!(
        "\
[Unit]
Description=Kalnor Zeitplan-Timer (prüft fällige Automationen)

[Timer]
OnBootSec=2min
OnUnitActiveSec={timer_minuten}min
RandomizedDelaySec=30s
Persistent=true
Unit={SYSTEMD_SERVICE_NAME}

[Install]
WantedBy=timers.target
"
    );
    Ok(SystemdUnits {
        service_name: SYSTEMD_SERVICE_NAME.to_owned(),
        service,
        timer_name: SYSTEMD_TIMER_NAME.to_owned(),
        timer,
    })
}

/// Zielordner fuer systemd User-Units (`$XDG_CONFIG_HOME/systemd/user` oder `~/.config/systemd/user`).
///
/// # Errors
///
/// Gibt `Err(Fehler::Bedienung)` zurueck, wenn weder `XDG_CONFIG_HOME` noch `HOME` gesetzt ist.
pub fn systemd_user_ordner() -> Result<PathBuf, Fehler> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg).join("systemd").join("user"));
    }
    if let Some(home) = aktuelles_home() {
        return Ok(home.join(".config").join("systemd").join("user"));
    }
    Err(Fehler::Bedienung(
        "schedule systemd-unit: XDG_CONFIG_HOME oder HOME nicht gesetzt".to_owned(),
    ))
}

/// Schreibt beide Units atomar (`0600`) in `ziel_ordner`, ohne `systemctl` aufzurufen.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn Zielordner oder Zieldateien Symlinks/Nicht-Typen sind oder das
/// atomare Schreiben fehlschlaegt.
pub fn systemd_units_installieren(
    ziel_ordner: &Path,
    units: &SystemdUnits,
) -> Result<(PathBuf, PathBuf), Fehler> {
    if let Ok(meta) = fs::symlink_metadata(ziel_ordner)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err(Fehler::Bedienung(format!(
            "schedule systemd-unit: Zielordner {} ist kein reguläres Verzeichnis",
            ziel_ordner.display()
        )));
    }
    ordner_anlegen(ziel_ordner)?;
    let service_pfad = ziel_ordner.join(&units.service_name);
    let timer_pfad = ziel_ordner.join(&units.timer_name);
    for pfad in [&service_pfad, &timer_pfad] {
        if let Ok(meta) = fs::symlink_metadata(pfad)
            && (meta.file_type().is_symlink() || !meta.is_file())
        {
            return Err(Fehler::Bedienung(format!(
                "schedule systemd-unit: {} ist ein Symlink oder keine reguläre Datei",
                pfad.display()
            )));
        }
    }
    atomar_schreiben(&service_pfad, units.service.as_bytes())?;
    atomar_schreiben(&timer_pfad, units.timer.as_bytes())?;
    Ok((service_pfad, timer_pfad))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct TestUmgebung {
        _temp: tempfile::TempDir,
        konfig: PathBuf,
        daten: PathBuf,
        home: PathBuf,
        projekt: PathBuf,
        geschuetzt: Vec<(String, PathBuf)>,
    }

    impl TestUmgebung {
        fn neu() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let konfig = temp.path().join("konfig");
            let daten = temp.path().join("daten");
            let home = temp.path().join("home");
            let projekt = home.join("dev/demo");
            fs::create_dir_all(&konfig).unwrap();
            fs::create_dir_all(&daten).unwrap();
            fs::create_dir_all(&projekt).unwrap();
            fs::create_dir_all(home.join(".ssh")).unwrap();
            fs::create_dir_all(home.join(".config/kalnor")).unwrap();
            let geschuetzt = vec![
                ("Datenordner (KALNOR_DATA)".to_owned(), daten.clone()),
                (
                    "Konfigurationsordner (KALNOR_CONFIG)".to_owned(),
                    konfig.clone(),
                ),
                ("~/.ssh".to_owned(), home.join(".ssh")),
                ("~/.gnupg".to_owned(), home.join(".gnupg")),
            ];
            Self {
                _temp: temp,
                konfig,
                daten,
                home,
                projekt,
                geschuetzt,
            }
        }

        fn basis_job(&self, id: &str) -> NeuerJob {
            NeuerJob {
                id: id.to_owned(),
                name: "Nacht-Prüfung".to_owned(),
                cwd: self.projekt.clone(),
                prompt: "Prüfe offene Aufgaben".to_owned(),
                interval_minutes: 60,
                access: "read".to_owned(),
                backend: Some("claude".to_owned()),
                model: Some("claude-haiku-5-5".to_owned()),
                budget_equiv_usd_micros: 500_000,
                enabled: true,
            }
        }
    }

    #[test]
    fn crud_speichert_atomar_0600_und_filtert_geheimnisse() {
        let env = TestUmgebung::neu();
        assert!(laden_aus(&env.konfig).unwrap().jobs.is_empty());

        let mut neu = env.basis_job("nightly_check-1");
        neu.prompt = "Prüfe Token sk-1234567890abcdef1234567890 im Log".to_owned();
        let gespeichert =
            job_hinzufuegen_in(&env.konfig, &env.geschuetzt, Some(&env.home), neu).unwrap();

        assert_eq!(gespeichert.id, "nightly_check-1");
        assert_eq!(gespeichert.budget_equiv_usd_micros, 500_000);
        assert!(!gespeichert.prompt.contains("sk-1234567890"));
        assert!(gespeichert.prompt.contains("[geschwärzt:"));

        let datei_pfad = env.konfig.join(DATEI_NAME);
        let modus = fs::metadata(&datei_pfad).unwrap().mode() & 0o777;
        assert_eq!(modus, 0o600);

        let geladen = laden_aus(&env.konfig).unwrap();
        assert_eq!(geladen.version, SCHEMA_VERSION);
        assert_eq!(geladen.jobs.len(), 1);
        assert_eq!(geladen.jobs[0], gespeichert);

        // Doppelte ID abgelehnt.
        let doppelt = job_hinzufuegen_in(
            &env.konfig,
            &env.geschuetzt,
            Some(&env.home),
            env.basis_job("nightly_check-1"),
        );
        assert!(doppelt.is_err());

        // Entfernen und erneutes Entfernen pruefen.
        let weg = job_entfernen_in(&env.konfig, "nightly_check-1").unwrap();
        assert_eq!(weg.id, "nightly_check-1");
        assert!(laden_aus(&env.konfig).unwrap().jobs.is_empty());
        assert!(job_entfernen_in(&env.konfig, "nightly_check-1").is_err());
    }

    #[test]
    fn validierung_setzt_alle_grenzen_durch() {
        let env = TestUmgebung::neu();

        // Ungueltige Slugs.
        for falsch in ["", "-start", "Gross", "../escape", "a b", &"a".repeat(65)] {
            assert!(id_pruefen(falsch).is_err(), "id={falsch:?}");
        }
        assert!(id_pruefen("a").is_ok());
        assert!(id_pruefen(&"a".repeat(64)).is_ok());

        // Intervall-Grenzen (4, 5, 43200, 43201).
        assert!(interval_pruefen(4).is_err());
        assert!(interval_pruefen(5).is_ok());
        assert!(interval_pruefen(43_200).is_ok());
        assert!(interval_pruefen(43_201).is_err());

        // Access-Stufen.
        for ok in ["none", "read", "write", "exec"] {
            assert_eq!(access_pruefen(ok).unwrap(), ok);
        }
        assert!(access_pruefen("root").is_err());
        assert!(access_pruefen("").is_err());

        // Budget-Grenzen (Ganzzahl Mikro-USD).
        assert!(budget_pruefen(0).is_err());
        assert!(budget_pruefen(1).is_ok());
        assert!(budget_pruefen(MAX_BUDGET_EQUIV_USD_MICROS).is_ok());
        assert!(budget_pruefen(MAX_BUDGET_EQUIV_USD_MICROS + 1).is_err());
        assert_eq!(micros_als_usd(500_000), "0.50");
        assert_eq!(micros_als_usd(1_234_567), "1.234567");
        assert_eq!(micros_als_usd(1_000_000), "1.00");

        // Prompt-Grenzen und NUL.
        assert!(prompt_pruefen("").is_err());
        assert!(prompt_pruefen("   \n\t ").is_err());
        assert!(prompt_pruefen("hallo\0welt").is_err());
        assert!(prompt_pruefen(&"x".repeat(PROMPT_MAX_ZEICHEN)).is_ok());
        assert!(prompt_pruefen(&"x".repeat(PROMPT_MAX_ZEICHEN + 1)).is_err());

        // Geschuetzte cwd-Pfade werden abgelehnt.
        let symlink_auf_ssh = env.home.join("dev/link-ssh");
        symlink(env.home.join(".ssh"), &symlink_auf_ssh).unwrap();

        for verboten in [
            PathBuf::from("relativ/pfad"),
            PathBuf::from("/"),
            PathBuf::from("/etc"),
            PathBuf::from("/tmp"),
            env.home.clone(),
            env.home.join(".ssh"),
            env.home.join(".config/kalnor"),
            env.konfig.clone(),
            env.daten.clone(),
            env.projekt.join(".."),
            symlink_auf_ssh,
        ] {
            let res = cwd_pruefen_mit(&verboten, &env.geschuetzt, Some(&env.home));
            assert!(
                res.is_err(),
                "erwartet Ablehnung fuer {}",
                verboten.display()
            );
        }
        assert!(cwd_pruefen_mit(&env.projekt, &env.geschuetzt, Some(&env.home)).is_ok());
    }

    #[test]
    fn run_due_dry_run_und_echter_kindprozess_mit_state_update() {
        let env = TestUmgebung::neu();

        let mut job_faellig = env.basis_job("due-job");
        job_faellig.interval_minutes = 10;
        job_hinzufuegen_in(&env.konfig, &env.geschuetzt, Some(&env.home), job_faellig).unwrap();

        let mut job_aus = env.basis_job("disabled-job");
        job_aus.enabled = false;
        job_hinzufuegen_in(&env.konfig, &env.geschuetzt, Some(&env.home), job_aus).unwrap();

        // Dry-Run listet nur den aktivierten faelligen Job, ohne State zu aendern.
        let dry = run_due_in(
            &env.konfig,
            &env.daten,
            &env.geschuetzt,
            Some(&env.home),
            Path::new("/bin/false"),
            1_000,
            true,
        )
        .unwrap();
        assert_eq!(dry.len(), 1);
        assert_eq!(dry[0].id, "due-job");
        assert!(dry[0].dry_run);
        assert_eq!(laden_aus(&env.konfig).unwrap().jobs[0].last_run_at, None);

        // Fake-kalnor-Binary fuer deterministischen Kindprozess-Test.
        let fake_bin = env._temp.path().join("fake-kalnor.sh");
        let log_file = env._temp.path().join("invoked.log");
        let script = format!(
            "#!/bin/sh\n\
             printf 'ARGS:%s\\n' \"$*\" > '{}'\n\
             printf 'BUDGET:%s\\n' \"$KALNOR_SCHEDULE_BUDGET_EQUIV_USD_MICROS\" >> '{}'\n\
             cat >> '{}'\n\
             echo 'run: run_0123456789abcdef0123456789abcdef' >&2\n\
             exit 0\n",
            log_file.display(),
            log_file.display(),
            log_file.display()
        );
        fs::write(&fake_bin, script).unwrap();
        fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o700)).unwrap();

        let ergebnis = run_due_in(
            &env.konfig,
            &env.daten,
            &env.geschuetzt,
            Some(&env.home),
            &fake_bin,
            1_000,
            false,
        )
        .unwrap();
        assert_eq!(ergebnis.len(), 1);
        assert!(ergebnis[0].ok);
        assert_eq!(
            ergebnis[0].run_id.as_deref(),
            Some("run_0123456789abcdef0123456789abcdef")
        );

        let log = fs::read_to_string(&log_file).unwrap();
        assert!(log.contains("ARGS:run --cwd "), "{log}");
        assert!(log.contains("--access read"), "{log}");
        assert!(log.contains("--prompt-stdin"), "{log}");
        assert!(log.contains("BUDGET:500000"), "{log}");
        assert!(log.contains("Prüfe offene Aufgaben"), "{log}");

        // State wurde aktualisiert; 599 s spaeter noch nicht faellig, 600 s spaeter wieder faellig.
        let geladen = laden_aus(&env.konfig).unwrap();
        assert_eq!(geladen.jobs[0].last_run_at, Some(1_000));
        assert_eq!(
            geladen.jobs[0].last_run_id.as_deref(),
            Some("run_0123456789abcdef0123456789abcdef")
        );
        assert_eq!(geladen.jobs[0].last_status.as_deref(), Some("ok"));
        assert!(!ist_faellig(&geladen.jobs[0], 1_599));
        assert!(ist_faellig(&geladen.jobs[0], 1_600));

        // Fehlerhafter Kindprozess protokolliert Fehler im State und schwaerzt Geheimnisse.
        let fail_bin = env._temp.path().join("fail-kalnor.sh");
        fs::write(
            &fail_bin,
            "#!/bin/sh\necho 'Fehler mit sk-9876543210abcdef9876543210' >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&fail_bin, fs::Permissions::from_mode(0o700)).unwrap();

        let fehler_erg = run_due_in(
            &env.konfig,
            &env.daten,
            &env.geschuetzt,
            Some(&env.home),
            &fail_bin,
            1_600,
            false,
        )
        .unwrap();
        assert_eq!(fehler_erg.len(), 1);
        assert!(!fehler_erg[0].ok);
        let fehler_text = fehler_erg[0].fehler.as_deref().unwrap();
        assert!(!fehler_text.contains("sk-9876543210"), "{fehler_text}");
        assert!(fehler_text.contains("[geschwärzt:"), "{fehler_text}");

        let geladen_nach_fehler = laden_aus(&env.konfig).unwrap();
        assert_eq!(geladen_nach_fehler.jobs[0].last_run_at, Some(1_600));
        assert_eq!(
            geladen_nach_fehler.jobs[0].last_status.as_deref(),
            Some("error")
        );
        assert!(
            geladen_nach_fehler.jobs[0]
                .last_error
                .as_deref()
                .unwrap()
                .contains("[geschwärzt:")
        );
    }

    #[test]
    fn doppel_lock_verhindert_gleichzeitigen_run_due() {
        let env = TestUmgebung::neu();
        job_hinzufuegen_in(
            &env.konfig,
            &env.geschuetzt,
            Some(&env.home),
            env.basis_job("lock-test"),
        )
        .unwrap();

        let sperre = sperre_nehmen(&env.konfig).unwrap();
        let lock_pfad = env.konfig.join(LOCK_NAME);
        assert_eq!(fs::metadata(&lock_pfad).unwrap().mode() & 0o777, 0o600);

        let err = run_due_in(
            &env.konfig,
            &env.daten,
            &env.geschuetzt,
            Some(&env.home),
            Path::new("/bin/true"),
            2_000,
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("Lockfile"), "{err}");

        drop(sperre);
        // Nach Freigabe ist die Sperre wieder frei.
        let _sperre2 = sperre_nehmen(&env.konfig).unwrap();
    }

    #[test]
    fn systemd_unit_erzeugt_gehaertete_units_und_installiert_ohne_systemctl() {
        let units = systemd_units_bauen(Path::new("/usr/local/bin/kalnor"), 15).unwrap();
        assert_eq!(units.service_name, SYSTEMD_SERVICE_NAME);
        assert_eq!(units.timer_name, SYSTEMD_TIMER_NAME);
        assert!(units.service.contains("Type=oneshot"));
        assert!(
            units
                .service
                .contains("ExecStart=/usr/local/bin/kalnor schedule run-due")
        );
        assert!(units.service.contains("Delegate=yes"));
        assert!(units.service.contains("UMask=0077"));
        assert!(units.service.contains("NoNewPrivileges=yes"));
        assert!(units.service.contains("RestrictSUIDSGID=yes"));
        assert!(units.timer.contains("OnUnitActiveSec=15min"));
        assert!(units.timer.contains("Persistent=true"));
        assert!(units.timer.contains("Unit=kalnor-schedule.service"));

        // Ungueltige Pfade / Intervalle werden abgelehnt.
        assert!(systemd_units_bauen(Path::new("relativ/kalnor"), 5).is_err());
        assert!(systemd_units_bauen(Path::new("/usr/bin/a\nb"), 5).is_err());
        assert!(systemd_units_bauen(Path::new("/usr/bin/kalnor"), 1).is_err());

        // Installation schreibt beide Dateien atomar 0600 ins Zielverzeichnis.
        let temp = tempfile::tempdir().unwrap();
        let ziel = temp.path().join("systemd/user");
        let (sp, tp) = systemd_units_installieren(&ziel, &units).unwrap();
        assert_eq!(fs::read_to_string(&sp).unwrap(), units.service);
        assert_eq!(fs::read_to_string(&tp).unwrap(), units.timer);
        assert_eq!(fs::metadata(&sp).unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&tp).unwrap().mode() & 0o777, 0o600);
    }
}
