//! Dots/Beads-inspirierter persistenter Task-DAG unter `<cwd>/.kalnor/tasks/`.
//!
//! Jeder Task liegt als Git-freundliche Markdown-Datei mit YAML-Frontmatter unter
//! `<cwd>/.kalnor/tasks/at-<6hex>.md`. Hash-IDs vermeiden Merge-Konflikte bei
//! parallelen Agents und Branches; atomares Claiming ueber `flock` verhindert
//! Doppel-Claims.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::{FlockOperation, OFlags, flock};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cli::{
    TasksAddArgs, TasksArgs, TasksBefehl, TasksClaimArgs, TasksDoneArgs, TasksListArgs,
    TasksShowArgs,
};
use crate::fehler::Fehler;
use crate::konfig;
use crate::terminal;

/// Relativer Pfad des Task-Verzeichnisses innerhalb eines Projekts.
pub const TASKS_REL_PFAD: &str = ".kalnor/tasks";

/// Maximale Dateigroesse einer einzelnen Task-Datei (64 KiB).
pub const MAX_TASK_DATEI_BYTES: usize = 64 * 1024;

/// Maximale Zeichenlaenge eines Task-Titels.
pub const MAX_TITEL_ZEICHEN: usize = 200;

/// Maximale Byte-Laenge des Markdown-Bodys (48 KiB).
pub const MAX_BODY_BYTES: usize = 48 * 1024;

/// Maximale Anzahl Tasks in einem Store.
pub const MAX_TASKS: usize = 2_000;

/// Maximale Anzahl Abhaengigkeiten pro Task.
pub const MAX_DEPENDS_ON: usize = 64;

/// Maximale Anzahl Schreibpfade pro Task.
pub const MAX_WRITE_PATHS: usize = 64;

/// Maximale Prioritaetszahl (0 = hoechste, 9 = niedrigste, Standard 2).
pub const MAX_PRIORITY: u8 = 9;

/// Standardprioritaet neuer Tasks.
pub const STANDARD_PRIORITY: u8 = 2;

/// Wartezeit fuer die exklusive `flock`-Sperre bei Schreiboperationen.
const SPERR_FRIST: Duration = Duration::from_secs(5);

/// Status eines Tasks im DAG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Offen und noch nicht uebernommen.
    Open,
    /// Aktiv von einem Bearbeiter (`owner`) uebernommen.
    InProgress,
    /// Abgeschlossen.
    Done,
    /// Explizit blockiert.
    Blocked,
}

impl TaskStatus {
    /// Kanonischer Name fuer YAML, CLI und JSON.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Open => "open",
            TaskStatus::InProgress => "in_progress",
            TaskStatus::Done => "done",
            TaskStatus::Blocked => "blocked",
        }
    }

    /// Parst einen Statusnamen.
    ///
    /// # Errors
    ///
    /// Gibt `Err(TaskFehler::Bedienung)` zurueck, wenn `text` kein bekannter Status ist.
    pub fn parsen(text: &str) -> Result<Self, TaskFehler> {
        match text.trim() {
            "open" => Ok(TaskStatus::Open),
            "in_progress" => Ok(TaskStatus::InProgress),
            "done" => Ok(TaskStatus::Done),
            "blocked" => Ok(TaskStatus::Blocked),
            anderer => Err(TaskFehler::Bedienung(format!(
                "ungültiger Status {anderer:?} (erlaubt: open, in_progress, done, blocked)"
            ))),
        }
    }
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Ein persistierter Task mit Frontmatter-Metadaten und Markdown-Body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    /// Eindeutige Task-ID (`at-<6hex>`).
    pub id: String,
    /// Einzeiliger Aufgabentitel.
    pub title: String,
    /// Aktueller Bearbeitungsstatus.
    pub status: TaskStatus,
    /// IDs vorausgesetzter Tasks.
    pub depends_on: Vec<String>,
    /// Optionaler Bearbeiter oder Agentenname.
    pub owner: Option<String>,
    /// Prioritaet (`0..=MAX_PRIORITY`, kleiner ist dringender).
    pub priority: u8,
    /// Geplante Schreibpfade (relativ zum Repo).
    pub write_paths: Vec<String>,
    /// Erstellungszeitstempel (ISO-8601).
    pub created_at: String,
    /// Zeitstempel der letzten Aenderung (ISO-8601).
    pub updated_at: String,
    /// Markdown-Beschreibungstext des Tasks.
    pub body: String,
}

/// Eingabe zum Anlegen eines neuen Tasks.
#[derive(Debug, Clone)]
pub struct NeuerTask {
    /// Einzeiliger Aufgabentitel.
    pub title: String,
    /// Markdown-Beschreibungstext des Tasks.
    pub body: String,
    /// IDs vorausgesetzter Tasks.
    pub depends_on: Vec<String>,
    /// Optionaler Bearbeiter oder Agentenname.
    pub owner: Option<String>,
    /// Prioritaet (`0..=MAX_PRIORITY`).
    pub priority: u8,
    /// Geplante Schreibpfade (relativ zum Repo).
    pub write_paths: Vec<String>,
    /// Initialer Bearbeitungsstatus.
    pub status: TaskStatus,
}

/// Fehlerklasse der Task-Verwaltung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskFehler {
    /// Ungueltige Argumente (Exit 2).
    Bedienung(String),
    /// Doppel-Claim oder Status-/Abhaengigkeitskonflikt (Exit 1).
    Konflikt(String),
    /// Abhaengigkeitszyklus im DAG (Exit 1).
    Zyklus(String),
    /// Task oder Store nicht gefunden (Exit 1).
    NichtGefunden(String),
    /// Sicherheitsverstoss: Path-Traversal, Symlink, Groessenlimit (Exit 1).
    Sicherheit(String),
    /// Beschaedigte oder ungueltige Task-Datei (Exit 1).
    Format(String),
    /// Dateisystemfehler (Exit 1).
    Io(String),
}

impl fmt::Display for TaskFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TaskFehler::Bedienung(m)
            | TaskFehler::Konflikt(m)
            | TaskFehler::Zyklus(m)
            | TaskFehler::NichtGefunden(m)
            | TaskFehler::Sicherheit(m)
            | TaskFehler::Format(m)
            | TaskFehler::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for TaskFehler {}

/// Fuehrt `kalnor tasks <subcommand>` aus und liefert den Exitcode.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn das aktuelle Arbeitsverzeichnis nicht ermittelt werden kann.
pub fn ausfuehren(args: TasksArgs) -> Result<i32, Fehler> {
    let cwd = match args.cwd {
        Some(pfad) => pfad,
        None => std::env::current_dir()?,
    };
    let json = args.json;

    let ergebnis = match args.befehl {
        TasksBefehl::Init => {
            let ordner = init(&cwd);
            ordner.map(|pfad| {
                if json {
                    drucke_json(&serde_json::json!({
                        "initialized": true,
                        "path": pfad.display().to_string(),
                    }));
                } else {
                    println!("Task-Store bereit: {}", pfad.display());
                }
            })
        }
        TasksBefehl::Add(add_args) => befehl_add(&cwd, add_args, json),
        TasksBefehl::Ready => befehl_ready(&cwd, json),
        TasksBefehl::Claim(claim_args) => befehl_claim(&cwd, claim_args, json),
        TasksBefehl::Done(done_args) => befehl_done(&cwd, done_args, json),
        TasksBefehl::List(list_args) => befehl_list(&cwd, list_args, json),
        TasksBefehl::Show(show_args) => befehl_show(&cwd, show_args, json),
    };

    match ergebnis {
        Ok(()) => Ok(0),
        Err(TaskFehler::Bedienung(msg)) => Err(Fehler::Bedienung(format!("tasks: {msg}"))),
        Err(fehler) => {
            eprintln!("{}", terminal::meldung_sicher(&format!("tasks: {fehler}")));
            Ok(1)
        }
    }
}

fn befehl_add(cwd: &Path, args: TasksAddArgs, json: bool) -> Result<(), TaskFehler> {
    let status = match args.status.as_deref() {
        Some(s) => TaskStatus::parsen(s)?,
        None => TaskStatus::Open,
    };
    let task = add(
        cwd,
        NeuerTask {
            title: args.title,
            body: args.body.unwrap_or_default(),
            depends_on: args.depends_on,
            owner: args.owner,
            priority: args.priority.unwrap_or(STANDARD_PRIORITY),
            write_paths: args.write_path,
            status,
        },
    )?;
    if json {
        drucke_json(&task);
    } else {
        println!(
            "{} [{}] (P{}) {}",
            task.id, task.status, task.priority, task.title
        );
    }
    Ok(())
}

fn befehl_ready(cwd: &Path, json: bool) -> Result<(), TaskFehler> {
    let bereit = ready(cwd)?;
    if json {
        drucke_json(&bereit);
    } else if bereit.is_empty() {
        println!("keine bereiten Tasks");
    } else {
        for task in &bereit {
            drucke_task_zeile(task);
        }
    }
    Ok(())
}

fn befehl_claim(cwd: &Path, args: TasksClaimArgs, json: bool) -> Result<(), TaskFehler> {
    let owner = args
        .owner
        .or_else(|| std::env::var("USER").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "agent".to_owned());
    let task = claim(cwd, &args.id, &owner)?;
    if json {
        drucke_json(&task);
    } else {
        println!(
            "übernommen: {} -> {} ({})",
            task.id,
            task.owner.as_deref().unwrap_or("-"),
            task.title
        );
    }
    Ok(())
}

fn befehl_done(cwd: &Path, args: TasksDoneArgs, json: bool) -> Result<(), TaskFehler> {
    let task = done(cwd, &args.id, args.note.as_deref())?;
    if json {
        drucke_json(&task);
    } else {
        println!("erledigt: {} ({})", task.id, task.title);
    }
    Ok(())
}

fn befehl_list(cwd: &Path, args: TasksListArgs, json: bool) -> Result<(), TaskFehler> {
    let status_filter = match args.status.as_deref() {
        Some(s) => Some(TaskStatus::parsen(s)?),
        None => None,
    };
    let tasks = list(cwd, status_filter, args.owner.as_deref())?;
    if json {
        drucke_json(&tasks);
    } else if tasks.is_empty() {
        println!("keine Tasks");
    } else {
        for task in &tasks {
            drucke_task_zeile(task);
        }
    }
    Ok(())
}

fn befehl_show(cwd: &Path, args: TasksShowArgs, json: bool) -> Result<(), TaskFehler> {
    let task = show(cwd, &args.id)?;
    if json {
        drucke_json(&task);
    } else {
        println!("id:          {}", task.id);
        println!("title:       {}", task.title);
        println!("status:      {}", task.status);
        println!("priority:    {}", task.priority);
        println!("owner:       {}", task.owner.as_deref().unwrap_or("-"));
        println!(
            "depends_on:  {}",
            if task.depends_on.is_empty() {
                "-".to_owned()
            } else {
                task.depends_on.join(", ")
            }
        );
        println!(
            "write_paths: {}",
            if task.write_paths.is_empty() {
                "-".to_owned()
            } else {
                task.write_paths.join(", ")
            }
        );
        println!("created_at:  {}", task.created_at);
        println!("updated_at:  {}", task.updated_at);
        if !task.body.is_empty() {
            println!("\n{}", task.body);
        }
    }
    Ok(())
}

fn drucke_task_zeile(task: &Task) {
    let owner = task.owner.as_deref().unwrap_or("-");
    let deps = if task.depends_on.is_empty() {
        String::new()
    } else {
        format!(" deps=[{}]", task.depends_on.join(","))
    };
    println!(
        "{}  {:<11}  P{}  {:<12}  {}{}",
        task.id,
        task.status.as_str(),
        task.priority,
        owner,
        task.title,
        deps
    );
}

fn drucke_json<T: Serialize>(wert: &T) {
    if let Ok(text) = serde_json::to_string_pretty(wert) {
        println!("{text}");
    }
}

/// Initialisiert `<cwd>/.kalnor/tasks/` (idempotent, lehnt Symlinks ab).
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn `cwd` oder Unterpfade Symlinks/Nicht-Verzeichnisse sind oder
/// Dateisystemoperationen fehlschlagen.
pub fn init(cwd: &Path) -> Result<PathBuf, TaskFehler> {
    let basis = pruefe_cwd(cwd)?;
    let kalnor_dir = basis.join(".kalnor");
    pruefe_kein_symlink(&kalnor_dir)?;
    if !kalnor_dir.exists() {
        fs::create_dir(&kalnor_dir).map_err(|f| TaskFehler::Io(f.to_string()))?;
    } else if !kalnor_dir.is_dir() {
        return Err(TaskFehler::Sicherheit(
            ".kalnor ist kein Verzeichnis".to_owned(),
        ));
    }

    let tasks_dir = kalnor_dir.join("tasks");
    pruefe_kein_symlink(&tasks_dir)?;
    if !tasks_dir.exists() {
        fs::create_dir(&tasks_dir).map_err(|f| TaskFehler::Io(f.to_string()))?;
    } else if !tasks_dir.is_dir() {
        return Err(TaskFehler::Sicherheit(
            ".kalnor/tasks ist kein Verzeichnis".to_owned(),
        ));
    }

    let gitignore = tasks_dir.join(".gitignore");
    pruefe_kein_symlink(&gitignore)?;
    if !gitignore.exists() {
        let mut datei = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(&gitignore)
            .map_err(|f| TaskFehler::Io(f.to_string()))?;
        datei
            .write_all(b".lock\n*.tmp\n")
            .map_err(|f| TaskFehler::Io(f.to_string()))?;
    }
    Ok(tasks_dir)
}

/// Legt einen neuen Task mit merge-konfliktfreier Hash-ID (`at-<6hex>`) an.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn Eingaben ungueltig sind, Limits ueberschritten werden, eine
/// Abhaengigkeit fehlt oder ein Zyklus bzw. E/A-Fehler auftritt.
pub fn add(cwd: &Path, eingabe: NeuerTask) -> Result<Task, TaskFehler> {
    let tasks_dir = init(cwd)?;
    let _sperre = Sperre::exklusiv(&tasks_dir)?;

    let titel = bereinige_einzeiler(&eingabe.title, MAX_TITEL_ZEICHEN, "Titel")?;
    if titel.is_empty() {
        return Err(TaskFehler::Bedienung(
            "Titel darf nicht leer sein".to_owned(),
        ));
    }
    let body = bereinige_body(&eingabe.body)?;
    if eingabe.priority > MAX_PRIORITY {
        return Err(TaskFehler::Bedienung(format!(
            "priority muss zwischen 0 und {MAX_PRIORITY} liegen"
        )));
    }
    let owner = match eingabe.owner {
        Some(roh) => {
            let sauber = bereinige_einzeiler(&roh, 80, "owner")?;
            (!sauber.is_empty()).then_some(sauber)
        }
        None => None,
    };

    if eingabe.depends_on.len() > MAX_DEPENDS_ON {
        return Err(TaskFehler::Bedienung(format!(
            "höchstens {MAX_DEPENDS_ON} Abhängigkeiten pro Task"
        )));
    }
    let mut depends_on = BTreeSet::new();
    for dep in &eingabe.depends_on {
        pruefe_task_id(dep)?;
        depends_on.insert(dep.clone());
    }
    let depends_on: Vec<String> = depends_on.into_iter().collect();

    if eingabe.write_paths.len() > MAX_WRITE_PATHS {
        return Err(TaskFehler::Bedienung(format!(
            "höchstens {MAX_WRITE_PATHS} write_paths pro Task"
        )));
    }
    let mut write_paths = BTreeSet::new();
    for pfad in &eingabe.write_paths {
        let sauber = pruefe_schreibpfad(pfad)?;
        write_paths.insert(sauber);
    }
    let write_paths: Vec<String> = write_paths.into_iter().collect();

    let bestehende = lade_alle_tasks_gesperrt(&tasks_dir)?;
    if bestehende.len() >= MAX_TASKS {
        return Err(TaskFehler::Sicherheit(format!(
            "Task-Limit erreicht (max. {MAX_TASKS})"
        )));
    }
    let bekannte_ids: BTreeSet<&str> = bestehende.iter().map(|t| t.id.as_str()).collect();
    for dep in &depends_on {
        if !bekannte_ids.contains(dep.as_str()) {
            return Err(TaskFehler::NichtGefunden(format!(
                "Abhängigkeit {dep} existiert nicht"
            )));
        }
    }

    let jetzt = konfig::jetzt_ts();
    let id = erzeuge_eindeutige_id(&tasks_dir, &titel, &jetzt)?;
    let task = Task {
        id,
        title: titel,
        status: eingabe.status,
        depends_on,
        owner,
        priority: eingabe.priority,
        write_paths,
        created_at: jetzt.clone(),
        updated_at: jetzt,
        body,
    };

    let mut alle_mit_neu = bestehende;
    alle_mit_neu.push(task.clone());
    pruefe_zyklen(&alle_mit_neu)?;

    schreibe_task_atomar(&tasks_dir, &task)?;
    Ok(task)
}

/// Liefert deterministisch alle `open`-Tasks, deren `depends_on` vollstaendig `done` sind.
/// Erkennt Abhaengigkeitszyklen und meldet sie als klaren Fehler.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn der Task-Store fehlt/unlesbar ist oder ein Zyklus erkannt wird.
pub fn ready(cwd: &Path) -> Result<Vec<Task>, TaskFehler> {
    let tasks_dir = oeffne_tasks_dir(cwd)?;
    let tasks = lade_alle_tasks_gesperrt(&tasks_dir)?;
    pruefe_zyklen(&tasks)?;

    let status_map: BTreeMap<&str, TaskStatus> =
        tasks.iter().map(|t| (t.id.as_str(), t.status)).collect();

    let mut bereit: Vec<Task> = tasks
        .iter()
        .filter(|t| {
            t.status == TaskStatus::Open
                && t.depends_on
                    .iter()
                    .all(|dep| status_map.get(dep.as_str()) == Some(&TaskStatus::Done))
        })
        .cloned()
        .collect();

    sortiere_deterministisch(&mut bereit);
    Ok(bereit)
}

/// Uebernimmt einen Task atomar fuer `owner`. Bei Doppel-Claim, ungueltigem Status
/// oder offenen Abhaengigkeiten entsteht `TaskFehler::Konflikt` (Exit 1).
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn ID oder `owner` ungueltig sind, der Task fehlt, bereits
/// vergeben oder durch Abhaengigkeiten blockiert ist oder ein E/A-Fehler auftritt.
pub fn claim(cwd: &Path, id: &str, owner: &str) -> Result<Task, TaskFehler> {
    pruefe_task_id(id)?;
    let owner_sauber = bereinige_einzeiler(owner, 80, "owner")?;
    if owner_sauber.is_empty() {
        return Err(TaskFehler::Bedienung(
            "owner darf nicht leer sein".to_owned(),
        ));
    }
    let tasks_dir = oeffne_tasks_dir(cwd)?;
    let _sperre = Sperre::exklusiv(&tasks_dir)?;

    let tasks = lade_alle_tasks_gesperrt(&tasks_dir)?;
    pruefe_zyklen(&tasks)?;

    let status_map: BTreeMap<String, TaskStatus> =
        tasks.iter().map(|t| (t.id.clone(), t.status)).collect();
    let mut task = tasks
        .into_iter()
        .find(|t| t.id == id)
        .ok_or_else(|| TaskFehler::NichtGefunden(format!("Task {id} nicht gefunden")))?;

    if task.status != TaskStatus::Open {
        let inhaber = task.owner.as_deref().unwrap_or("unbekannt");
        return Err(TaskFehler::Konflikt(format!(
            "Task {id} kann nicht übernommen werden (status={}, owner={inhaber})",
            task.status
        )));
    }

    let offene_deps: Vec<&str> = task
        .depends_on
        .iter()
        .filter(|dep| status_map.get(dep.as_str()) != Some(&TaskStatus::Done))
        .map(String::as_str)
        .collect();
    if !offene_deps.is_empty() {
        return Err(TaskFehler::Konflikt(format!(
            "Task {id} ist durch offene Abhängigkeiten blockiert: {}",
            offene_deps.join(", ")
        )));
    }

    task.status = TaskStatus::InProgress;
    task.owner = Some(owner_sauber);
    task.updated_at = konfig::jetzt_ts();
    schreibe_task_atomar(&tasks_dir, &task)?;
    Ok(task)
}

/// Markiert einen Task als `done` (optional mit Abschlussnotiz im Body).
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn die ID ungueltig ist, der Task fehlt, das Body-Limit
/// ueberschritten wird oder das Lesen/Schreiben fehlschlaegt.
pub fn done(cwd: &Path, id: &str, notiz: Option<&str>) -> Result<Task, TaskFehler> {
    pruefe_task_id(id)?;
    let tasks_dir = oeffne_tasks_dir(cwd)?;
    let _sperre = Sperre::exklusiv(&tasks_dir)?;

    let pfad = task_dateipfad(&tasks_dir, id)?;
    if fs::symlink_metadata(&pfad).is_err() {
        return Err(TaskFehler::NichtGefunden(format!(
            "Task {id} nicht gefunden"
        )));
    }
    let mut task = lade_task_datei(&pfad, id)?;
    if let Some(text) = notiz {
        let sauber = bereinige_body(text)?;
        if !sauber.is_empty() {
            if !task.body.is_empty() {
                task.body.push_str("\n\n");
            }
            task.body.push_str(&sauber);
            if task.body.len() > MAX_BODY_BYTES {
                return Err(TaskFehler::Sicherheit(format!(
                    "Task-Body überschreitet Limit von {MAX_BODY_BYTES} Bytes"
                )));
            }
        }
    }
    task.status = TaskStatus::Done;
    task.updated_at = konfig::jetzt_ts();
    schreibe_task_atomar(&tasks_dir, &task)?;
    Ok(task)
}

/// Listet alle Tasks (optional nach Status und/oder Owner gefiltert), deterministisch sortiert.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn der Task-Store fehlt oder einzelne Task-Dateien unlesbar sind.
pub fn list(
    cwd: &Path,
    status: Option<TaskStatus>,
    owner: Option<&str>,
) -> Result<Vec<Task>, TaskFehler> {
    let tasks_dir = oeffne_tasks_dir(cwd)?;
    let mut tasks = lade_alle_tasks_gesperrt(&tasks_dir)?;
    if let Some(ziel_status) = status {
        tasks.retain(|t| t.status == ziel_status);
    }
    if let Some(ziel_owner) = owner {
        tasks.retain(|t| t.owner.as_deref() == Some(ziel_owner));
    }
    sortiere_deterministisch(&mut tasks);
    Ok(tasks)
}

/// Liest einen einzelnen Task anhand seiner ID.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn die ID ungueltig ist, der Task fehlt oder die Datei nicht
/// geparst werden kann.
pub fn show(cwd: &Path, id: &str) -> Result<Task, TaskFehler> {
    pruefe_task_id(id)?;
    let tasks_dir = oeffne_tasks_dir(cwd)?;
    let pfad = task_dateipfad(&tasks_dir, id)?;
    if fs::symlink_metadata(&pfad).is_err() {
        return Err(TaskFehler::NichtGefunden(format!(
            "Task {id} nicht gefunden"
        )));
    }
    lade_task_datei(&pfad, id)
}

/// Prueft den Aufgaben-DAG auf Abhaengigkeitszyklen (3-Farben-DFS, deterministisch).
///
/// # Errors
///
/// Gibt `Err(TaskFehler::Zyklus)` zurueck, wenn mindestens ein Zyklus vorliegt.
pub fn pruefe_zyklen(tasks: &[Task]) -> Result<(), TaskFehler> {
    let mut nach_id: BTreeMap<&str, &Task> = BTreeMap::new();
    for task in tasks {
        nach_id.insert(task.id.as_str(), task);
    }
    // 0 = unbesucht, 1 = aktiv im Pfad, 2 = abgeschlossen.
    let mut farbe: BTreeMap<&str, u8> = BTreeMap::new();
    let mut pfad: Vec<&str> = Vec::new();

    for &id in nach_id.keys() {
        if farbe.get(id).copied().unwrap_or(0) == 0 {
            dfs_zyklus(id, &nach_id, &mut farbe, &mut pfad)?;
        }
    }
    Ok(())
}

fn dfs_zyklus<'a>(
    knoten: &'a str,
    graph: &BTreeMap<&'a str, &'a Task>,
    farbe: &mut BTreeMap<&'a str, u8>,
    pfad: &mut Vec<&'a str>,
) -> Result<(), TaskFehler> {
    farbe.insert(knoten, 1);
    pfad.push(knoten);

    if let Some(task) = graph.get(knoten) {
        let mut deps: Vec<&str> = task.depends_on.iter().map(String::as_str).collect();
        deps.sort_unstable();
        for dep in deps {
            match farbe.get(dep).copied().unwrap_or(0) {
                1 => {
                    let start = pfad.iter().position(|&k| k == dep).unwrap_or(0);
                    let mut kette: Vec<&str> = pfad[start..].to_vec();
                    kette.push(dep);
                    return Err(TaskFehler::Zyklus(format!(
                        "Abhängigkeitszyklus erkannt: {}",
                        kette.join(" -> ")
                    )));
                }
                0 if graph.contains_key(dep) => {
                    dfs_zyklus(dep, graph, farbe, pfad)?;
                }
                _ => {}
            }
        }
    }

    pfad.pop();
    farbe.insert(knoten, 2);
    Ok(())
}

fn sortiere_deterministisch(tasks: &mut [Task]) {
    tasks.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// Prueft, dass eine Task-ID exakt `at-<6hex>` (Kleinbuchstaben) entspricht.
///
/// # Errors
///
/// Gibt `Err(TaskFehler::Sicherheit)` zurueck, wenn `id` nicht dem erwarteten Format entspricht.
pub fn pruefe_task_id(id: &str) -> Result<(), TaskFehler> {
    let bytes = id.as_bytes();
    if bytes.len() != 9
        || &bytes[..3] != b"at-"
        || !bytes[3..]
            .iter()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(TaskFehler::Sicherheit(format!(
            "ungültige Task-ID {id:?} (erwartet at-<6hex>)"
        )));
    }
    Ok(())
}

fn pruefe_schreibpfad(roh: &str) -> Result<String, TaskFehler> {
    let sauber = roh.trim();
    if sauber.is_empty() {
        return Err(TaskFehler::Bedienung(
            "write_path darf nicht leer sein".to_owned(),
        ));
    }
    if sauber.contains('\0') || sauber.contains('\n') || sauber.contains('\r') {
        return Err(TaskFehler::Sicherheit(
            "write_path enthält unzulässige Steuerzeichen".to_owned(),
        ));
    }
    let pfad = Path::new(sauber);
    if pfad.is_absolute() {
        return Err(TaskFehler::Sicherheit(format!(
            "write_path muss relativ sein: {sauber:?}"
        )));
    }
    let mut teile = Vec::new();
    for komp in pfad.components() {
        match komp {
            Component::Normal(s) => {
                let text = s.to_str().ok_or_else(|| {
                    TaskFehler::Sicherheit("write_path ist kein UTF-8".to_owned())
                })?;
                if text == ".git" {
                    return Err(TaskFehler::Sicherheit(
                        "write_path darf .git nicht enthalten".to_owned(),
                    ));
                }
                teile.push(text);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(TaskFehler::Sicherheit(format!(
                    "write_path darf kein '..' enthalten: {sauber:?}"
                )));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(TaskFehler::Sicherheit(format!(
                    "write_path muss relativ sein: {sauber:?}"
                )));
            }
        }
    }
    if teile.is_empty() {
        return Err(TaskFehler::Bedienung("write_path fehlt".to_owned()));
    }
    Ok(teile.join("/"))
}

fn pruefe_cwd(cwd: &Path) -> Result<PathBuf, TaskFehler> {
    if !cwd.is_dir() {
        return Err(TaskFehler::Bedienung(format!(
            "--cwd ist kein Verzeichnis: {}",
            cwd.display()
        )));
    }
    fs::canonicalize(cwd).map_err(|f| TaskFehler::Io(f.to_string()))
}

fn pruefe_kein_symlink(pfad: &Path) -> Result<(), TaskFehler> {
    match fs::symlink_metadata(pfad) {
        Ok(meta) if meta.file_type().is_symlink() => Err(TaskFehler::Sicherheit(format!(
            "Symlink nicht erlaubt: {}",
            pfad.display()
        ))),
        Ok(_) => Ok(()),
        Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(fehler) => Err(TaskFehler::Io(fehler.to_string())),
    }
}

fn oeffne_tasks_dir(cwd: &Path) -> Result<PathBuf, TaskFehler> {
    let basis = pruefe_cwd(cwd)?;
    let kalnor_dir = basis.join(".kalnor");
    pruefe_kein_symlink(&kalnor_dir)?;
    let tasks_dir = kalnor_dir.join("tasks");
    pruefe_kein_symlink(&tasks_dir)?;
    if !tasks_dir.is_dir() {
        return Err(TaskFehler::NichtGefunden(format!(
            "Task-Store nicht initialisiert ({}); starte zuerst `kalnor tasks init`",
            tasks_dir.display()
        )));
    }
    let kanonisch = fs::canonicalize(&tasks_dir).map_err(|f| TaskFehler::Io(f.to_string()))?;
    if !kanonisch.starts_with(&basis) {
        return Err(TaskFehler::Sicherheit(
            "Task-Verzeichnis verlässt das Arbeitsverzeichnis".to_owned(),
        ));
    }
    Ok(kanonisch)
}

fn task_dateipfad(tasks_dir: &Path, id: &str) -> Result<PathBuf, TaskFehler> {
    pruefe_task_id(id)?;
    let pfad = tasks_dir.join(format!("{id}.md"));
    pruefe_kein_symlink(&pfad)?;
    Ok(pfad)
}

fn bereinige_einzeiler(roh: &str, max_zeichen: usize, feld: &str) -> Result<String, TaskFehler> {
    if roh.contains('\0') {
        return Err(TaskFehler::Sicherheit(format!(
            "{feld} enthält unzulässige NUL-Bytes"
        )));
    }
    let gefiltert = kalnor_security::filtern(roh);
    let sauber: String = gefiltert
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let kompakt = sauber.split_whitespace().collect::<Vec<_>>().join(" ");
    if kompakt.chars().count() > max_zeichen {
        return Err(TaskFehler::Sicherheit(format!(
            "{feld} ist zu lang (max. {max_zeichen} Zeichen)"
        )));
    }
    Ok(kompakt)
}

fn bereinige_body(roh: &str) -> Result<String, TaskFehler> {
    if roh.contains('\0') {
        return Err(TaskFehler::Sicherheit(
            "Body enthält unzulässige NUL-Bytes".to_owned(),
        ));
    }
    let gefiltert = kalnor_security::filtern(roh);
    let sauber = gefiltert.trim_end().to_owned();
    if sauber.len() > MAX_BODY_BYTES {
        return Err(TaskFehler::Sicherheit(format!(
            "Body ist zu groß (max. {MAX_BODY_BYTES} Bytes)"
        )));
    }
    Ok(sauber)
}

fn erzeuge_eindeutige_id(
    tasks_dir: &Path,
    titel: &str,
    created_at: &str,
) -> Result<String, TaskFehler> {
    let pid = std::process::id();
    for versuch in 0_u64..1_024 {
        let mut hasher = Sha256::new();
        hasher.update(titel.as_bytes());
        hasher.update(b"\0");
        hasher.update(created_at.as_bytes());
        hasher.update(b"\0");
        hasher.update(pid.to_le_bytes());
        hasher.update(versuch.to_le_bytes());
        let digest = hasher.finalize();
        let id = format!("at-{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2]);
        let pfad = tasks_dir.join(format!("{id}.md"));
        if fs::symlink_metadata(&pfad).is_err() {
            return Ok(id);
        }
    }
    Err(TaskFehler::Io(
        "konnte keine eindeutige Task-ID erzeugen".to_owned(),
    ))
}

fn lade_alle_tasks_gesperrt(tasks_dir: &Path) -> Result<Vec<Task>, TaskFehler> {
    let mut eintraege: Vec<(String, PathBuf)> = Vec::new();
    let leser = fs::read_dir(tasks_dir).map_err(|f| TaskFehler::Io(f.to_string()))?;
    for eintrag in leser {
        let eintrag = eintrag.map_err(|f| TaskFehler::Io(f.to_string()))?;
        let name = eintrag.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".md") {
            continue;
        }
        eintraege.push((name, eintrag.path()));
    }
    eintraege.sort_by(|a, b| a.0.cmp(&b.0));

    if eintraege.len() > MAX_TASKS {
        return Err(TaskFehler::Sicherheit(format!(
            "zu viele Task-Dateien im Store (max. {MAX_TASKS})"
        )));
    }

    let mut tasks = Vec::with_capacity(eintraege.len());
    for (name, pfad) in eintraege {
        let stem = name.trim_end_matches(".md");
        pruefe_task_id(stem)?;
        pruefe_kein_symlink(&pfad)?;
        tasks.push(lade_task_datei(&pfad, stem)?);
    }
    Ok(tasks)
}

fn lade_task_datei(pfad: &Path, erwartete_id: &str) -> Result<Task, TaskFehler> {
    pruefe_kein_symlink(pfad)?;
    let meta = fs::symlink_metadata(pfad).map_err(|f| TaskFehler::Io(f.to_string()))?;
    if !meta.is_file() {
        return Err(TaskFehler::Sicherheit(format!(
            "Task-Eintrag ist keine reguläre Datei: {}",
            pfad.display()
        )));
    }
    if meta.len() > MAX_TASK_DATEI_BYTES as u64 {
        return Err(TaskFehler::Sicherheit(format!(
            "Task-Datei {} ist größer als {MAX_TASK_DATEI_BYTES} Bytes",
            pfad.display()
        )));
    }
    let mut datei = OpenOptions::new()
        .read(true)
        .custom_flags(OFlags::NOFOLLOW.bits() as i32)
        .open(pfad)
        .map_err(|f| TaskFehler::Io(f.to_string()))?;
    let mut puffer = Vec::new();
    std::io::Read::read_to_end(&mut datei, &mut puffer)
        .map_err(|f| TaskFehler::Io(f.to_string()))?;
    if puffer.len() > MAX_TASK_DATEI_BYTES {
        return Err(TaskFehler::Sicherheit(format!(
            "Task-Datei {} überschreitet {MAX_TASK_DATEI_BYTES} Bytes",
            pfad.display()
        )));
    }
    let text = String::from_utf8(puffer)
        .map_err(|_| TaskFehler::Format(format!("Task-Datei {} ist kein UTF-8", pfad.display())))?;
    parse_task_markdown(&text, erwartete_id)
}

fn schreibe_task_atomar(tasks_dir: &Path, task: &Task) -> Result<(), TaskFehler> {
    let inhalt = serialisiere_task_markdown(task);
    if inhalt.len() > MAX_TASK_DATEI_BYTES {
        return Err(TaskFehler::Sicherheit(format!(
            "serialisierter Task überschreitet {MAX_TASK_DATEI_BYTES} Bytes"
        )));
    }
    let ziel = task_dateipfad(tasks_dir, &task.id)?;
    kalnor_security::fs_atomic::atomic_write(&ziel, inhalt.as_bytes())
        .map_err(|f| TaskFehler::Io(f.to_string()))
}

/// Serialisiert einen Task deterministisch als Markdown mit YAML-Frontmatter.
pub fn serialisiere_task_markdown(task: &Task) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("id: {}\n", task.id));
    out.push_str(&format!("title: {}\n", yaml_string(&task.title)));
    out.push_str(&format!("status: {}\n", task.status.as_str()));
    out.push_str(&format!("priority: {}\n", task.priority));
    out.push_str(&format!(
        "owner: {}\n",
        yaml_string(task.owner.as_deref().unwrap_or(""))
    ));
    out.push_str(&format!(
        "depends_on: {}\n",
        yaml_string_liste(&task.depends_on)
    ));
    out.push_str(&format!(
        "write_paths: {}\n",
        yaml_string_liste(&task.write_paths)
    ));
    out.push_str(&format!("created_at: {}\n", yaml_string(&task.created_at)));
    out.push_str(&format!("updated_at: {}\n", yaml_string(&task.updated_at)));
    out.push_str("---\n");
    if !task.body.is_empty() {
        out.push('\n');
        out.push_str(&task.body);
        if !task.body.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

fn yaml_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_owned())
}

fn yaml_string_liste(liste: &[String]) -> String {
    if liste.is_empty() {
        return "[]".to_owned();
    }
    let elemente: Vec<String> = liste.iter().map(|s| yaml_string(s)).collect();
    format!("[{}]", elemente.join(", "))
}

#[derive(Default)]
struct FrontmatterEntwurf {
    id: Option<String>,
    title: Option<String>,
    status: Option<TaskStatus>,
    priority: Option<u8>,
    owner: Option<String>,
    depends_on: Vec<String>,
    write_paths: Vec<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
    aktive_liste: Option<&'static str>,
}

fn parse_frontmatter_feld(
    entwurf: &mut FrontmatterEntwurf,
    erwartete_id: &str,
    schluessel: &str,
    wert_roh: &str,
) -> Result<(), TaskFehler> {
    match schluessel {
        "id" => entwurf.id = Some(parse_yaml_skalar(wert_roh)?),
        "title" => entwurf.title = Some(parse_yaml_skalar(wert_roh)?),
        "status" => {
            let s = parse_yaml_skalar(wert_roh)?;
            entwurf.status =
                Some(TaskStatus::parsen(&s).map_err(|e| TaskFehler::Format(e.to_string()))?);
        }
        "priority" => {
            let p: u8 = wert_roh
                .parse()
                .map_err(|_| TaskFehler::Format(format!("{erwartete_id}: ungültige priority")))?;
            if p > MAX_PRIORITY {
                return Err(TaskFehler::Format(format!(
                    "{erwartete_id}: priority außerhalb 0..={MAX_PRIORITY}"
                )));
            }
            entwurf.priority = Some(p);
        }
        "owner" => {
            let o = parse_yaml_skalar(wert_roh)?;
            entwurf.owner = (!o.is_empty()).then_some(o);
        }
        "depends_on" => {
            if wert_roh.is_empty() {
                entwurf.aktive_liste = Some("depends_on");
            } else {
                entwurf.depends_on = parse_yaml_inline_liste(wert_roh)?;
            }
        }
        "write_paths" => {
            if wert_roh.is_empty() {
                entwurf.aktive_liste = Some("write_paths");
            } else {
                entwurf.write_paths = parse_yaml_inline_liste(wert_roh)?;
            }
        }
        "created_at" => entwurf.created_at = Some(parse_yaml_skalar(wert_roh)?),
        "updated_at" => entwurf.updated_at = Some(parse_yaml_skalar(wert_roh)?),
        unbekannt => {
            return Err(TaskFehler::Format(format!(
                "{erwartete_id}: unbekanntes Frontmatter-Feld {unbekannt:?}"
            )));
        }
    }
    Ok(())
}

/// Parst eine Markdown-Task-Datei mit YAML-Frontmatter streng.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn Frontmatter-Trenner fehlen, Felder unbekannt oder ungueltig
/// sind, die ID nicht zu `erwartete_id` passt oder Pfade/Abhaengigkeiten unsicher sind.
pub fn parse_task_markdown(text: &str, erwartete_id: &str) -> Result<Task, TaskFehler> {
    let norm = text.replace("\r\n", "\n");
    let rest = norm
        .strip_prefix("---\n")
        .ok_or_else(|| TaskFehler::Format(format!("{erwartete_id}: Frontmatter-Anfang fehlt")))?;
    let (kopf, body_roh) = match rest.split_once("\n---\n") {
        Some((k, b)) => (k, b),
        None => match rest.strip_suffix("\n---") {
            Some(k) => (k, ""),
            None => {
                return Err(TaskFehler::Format(format!(
                    "{erwartete_id}: Frontmatter-Ende fehlt"
                )));
            }
        },
    };

    let mut entwurf = FrontmatterEntwurf::default();
    for zeile in kopf.lines() {
        let trim = zeile.trim();
        if trim.is_empty() || trim.starts_with('#') {
            continue;
        }
        if let Some(item_roh) = trim.strip_prefix("- ") {
            let wert = parse_yaml_skalar(item_roh.trim())?;
            match entwurf.aktive_liste {
                Some("depends_on") => entwurf.depends_on.push(wert),
                Some("write_paths") => entwurf.write_paths.push(wert),
                _ => {
                    return Err(TaskFehler::Format(format!(
                        "{erwartete_id}: unerwarteter Listeneintrag im Frontmatter"
                    )));
                }
            }
            continue;
        }
        entwurf.aktive_liste = None;
        let (schluessel, wert_roh) = trim.split_once(':').ok_or_else(|| {
            TaskFehler::Format(format!(
                "{erwartete_id}: ungültige Frontmatter-Zeile: {trim:?}"
            ))
        })?;
        parse_frontmatter_feld(
            &mut entwurf,
            erwartete_id,
            schluessel.trim(),
            wert_roh.trim(),
        )?;
    }

    let id = entwurf
        .id
        .ok_or_else(|| TaskFehler::Format(format!("{erwartete_id}: Feld id fehlt")))?;
    pruefe_task_id(&id)?;
    if id != erwartete_id {
        return Err(TaskFehler::Format(format!(
            "Task-ID {id} passt nicht zum Dateinamen {erwartete_id}.md"
        )));
    }
    let title = entwurf
        .title
        .ok_or_else(|| TaskFehler::Format(format!("{erwartete_id}: Feld title fehlt")))?;
    let status = entwurf
        .status
        .ok_or_else(|| TaskFehler::Format(format!("{erwartete_id}: Feld status fehlt")))?;
    for dep in &entwurf.depends_on {
        pruefe_task_id(dep)?;
    }
    let mut gepruefte_pfade = Vec::with_capacity(entwurf.write_paths.len());
    for pfad in &entwurf.write_paths {
        gepruefte_pfade.push(pruefe_schreibpfad(pfad)?);
    }

    Ok(Task {
        id,
        title,
        status,
        depends_on: entwurf.depends_on,
        owner: entwurf.owner,
        priority: entwurf.priority.unwrap_or(STANDARD_PRIORITY),
        write_paths: gepruefte_pfade,
        created_at: entwurf.created_at.unwrap_or_default(),
        updated_at: entwurf.updated_at.unwrap_or_default(),
        body: body_roh.trim_matches('\n').to_owned(),
    })
}

fn parse_yaml_skalar(roh: &str) -> Result<String, TaskFehler> {
    if roh.is_empty() || roh == "null" || roh == "~" {
        return Ok(String::new());
    }
    if roh.starts_with('"') {
        return serde_json::from_str::<String>(roh)
            .map_err(|f| TaskFehler::Format(format!("ungültiger YAML-String: {f}")));
    }
    if let Some(innen) = roh.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return Ok(innen.replace("''", "'"));
    }
    Ok(roh.to_owned())
}

fn parse_yaml_inline_liste(roh: &str) -> Result<Vec<String>, TaskFehler> {
    if roh == "[]" {
        return Ok(Vec::new());
    }
    if let Ok(werte) = serde_json::from_str::<Vec<String>>(roh) {
        return Ok(werte);
    }
    let innen = roh
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| TaskFehler::Format(format!("ungültige YAML-Liste: {roh:?}")))?;
    let mut aus = Vec::new();
    for teil in innen.split(',') {
        let t = teil.trim();
        if !t.is_empty() {
            aus.push(parse_yaml_skalar(t)?);
        }
    }
    Ok(aus)
}

/// Exklusive `flock`-Sperre auf `<tasks_dir>/.lock` mit RAII-Freigabe.
struct Sperre(File);

impl Sperre {
    fn exklusiv(tasks_dir: &Path) -> Result<Self, TaskFehler> {
        let lock_pfad = tasks_dir.join(".lock");
        pruefe_kein_symlink(&lock_pfad)?;
        let datei = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(&lock_pfad)
            .map_err(|f| TaskFehler::Io(format!("Lock-Datei nicht öffenbar: {f}")))?;
        let frist = Instant::now() + SPERR_FRIST;
        loop {
            match flock(&datei, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return Ok(Sperre(datei)),
                Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {
                    if Instant::now() >= frist {
                        return Err(TaskFehler::Konflikt(
                            "Task-Store ist gesperrt (Timeout)".to_owned(),
                        ));
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(fehler) => {
                    return Err(TaskFehler::Io(format!("flock fehlgeschlagen: {fehler}")));
                }
            }
        }
    }
}

impl Drop for Sperre {
    fn drop(&mut self) {
        let _ = flock(&self.0, FlockOperation::Unlock);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::{Arc, Barrier};

    fn neuer_task(titel: &str, deps: &[&str], priority: u8) -> NeuerTask {
        NeuerTask {
            title: titel.to_owned(),
            body: String::new(),
            depends_on: deps.iter().map(|s| (*s).to_owned()).collect(),
            owner: None,
            priority,
            write_paths: Vec::new(),
            status: TaskStatus::Open,
        }
    }

    #[test]
    fn dag_ready_liefert_deterministisch_nur_unblockte_open_tasks_und_entsperrt_nach_done() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path()).unwrap();

        let t1 = add(dir.path(), neuer_task("Basis bauen", &[], 2)).unwrap();
        let t2 = add(dir.path(), neuer_task("Dringend unabhängig", &[], 1)).unwrap();
        let t3 = add(dir.path(), neuer_task("Nach Basis", &[&t1.id], 0)).unwrap();

        assert!(t1.id.starts_with("at-") && t1.id.len() == 9);
        assert!(
            dir.path()
                .join(format!(".kalnor/tasks/{}.md", t1.id))
                .is_file()
        );

        // t3 ist durch t1 blockiert; t2 hat hoehere Prioritaet (1 < 2) als t1.
        let bereit1 = ready(dir.path()).unwrap();
        let ids1: Vec<&str> = bereit1.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids1, vec![t2.id.as_str(), t1.id.as_str()]);

        // Nach claim von t1 ist t1 nicht mehr ready (in_progress), t3 weiter blockiert.
        let claimed = claim(dir.path(), &t1.id, "worker-a").unwrap();
        assert_eq!(claimed.status, TaskStatus::InProgress);
        assert_eq!(claimed.owner.as_deref(), Some("worker-a"));
        let bereit2 = ready(dir.path()).unwrap();
        assert_eq!(bereit2.len(), 1);
        assert_eq!(bereit2[0].id, t2.id);

        // Nach done von t1 wird t3 frei und steht wegen P0 vor t2 (P1).
        done(dir.path(), &t1.id, Some("fertig getestet")).unwrap();
        let bereit3 = ready(dir.path()).unwrap();
        let ids3: Vec<&str> = bereit3.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids3, vec![t3.id.as_str(), t2.id.as_str()]);

        let gezeigt = show(dir.path(), &t1.id).unwrap();
        assert_eq!(gezeigt.status, TaskStatus::Done);
        assert!(gezeigt.body.contains("fertig getestet"));
    }

    #[test]
    fn zyklus_erkennung_meldet_klaren_fehler_bei_ready() {
        let dir = tempfile::tempdir().unwrap();
        let tasks_dir = init(dir.path()).unwrap();

        let a = Task {
            id: "at-111111".to_owned(),
            title: "Task A".to_owned(),
            status: TaskStatus::Open,
            depends_on: vec!["at-222222".to_owned()],
            owner: None,
            priority: 2,
            write_paths: Vec::new(),
            created_at: "2026-12-09T00:00:00Z".to_owned(),
            updated_at: "2026-12-09T00:00:00Z".to_owned(),
            body: String::new(),
        };
        let b = Task {
            id: "at-222222".to_owned(),
            title: "Task B".to_owned(),
            status: TaskStatus::Open,
            depends_on: vec!["at-111111".to_owned()],
            owner: None,
            priority: 2,
            write_paths: Vec::new(),
            created_at: "2026-12-09T00:00:00Z".to_owned(),
            updated_at: "2026-12-09T00:00:00Z".to_owned(),
            body: String::new(),
        };
        schreibe_task_atomar(&tasks_dir, &a).unwrap();
        schreibe_task_atomar(&tasks_dir, &b).unwrap();

        let fehler = ready(dir.path()).unwrap_err();
        match fehler {
            TaskFehler::Zyklus(msg) => {
                assert!(
                    msg.contains("at-111111") && msg.contains("at-222222"),
                    "{msg}"
                );
            }
            anderer => panic!("erwartete TaskFehler::Zyklus, erhielt {anderer:?}"),
        }
    }

    #[test]
    fn atomares_claim_laesst_genau_einen_parallelen_agenten_gewinnen() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path()).unwrap();
        let t = add(dir.path(), neuer_task("Heiss begehrter Task", &[], 1)).unwrap();

        let n = 8_usize;
        let barriere = Arc::new(Barrier::new(n));
        let pfad = Arc::new(dir.path().to_path_buf());
        let id = Arc::new(t.id.clone());

        let mut handles = Vec::new();
        for i in 0..n {
            let b = Arc::clone(&barriere);
            let p = Arc::clone(&pfad);
            let tid = Arc::clone(&id);
            handles.push(thread::spawn(move || {
                b.wait();
                claim(&p, &tid, &format!("agent-{i}"))
            }));
        }

        let mut gewinner = 0_usize;
        let mut konflikte = 0_usize;
        for h in handles {
            match h.join().unwrap() {
                Ok(_) => gewinner += 1,
                Err(TaskFehler::Konflikt(_)) => konflikte += 1,
                Err(anderer) => panic!("unerwarteter Fehler: {anderer:?}"),
            }
        }
        assert_eq!(gewinner, 1, "genau ein Agent darf den Claim gewinnen");
        assert_eq!(
            konflikte,
            n - 1,
            "alle anderen muessen einen Konflikt erhalten"
        );
    }

    #[test]
    fn lehnt_traversal_symlinks_und_uebergrosse_dateien_ab_und_filtert_geheimnisse() {
        let dir = tempfile::tempdir().unwrap();
        let tasks_dir = init(dir.path()).unwrap();

        // Path traversal ueber IDs und write_paths.
        assert!(matches!(
            show(dir.path(), "../secret"),
            Err(TaskFehler::Sicherheit(_))
        ));
        assert!(matches!(
            claim(dir.path(), "at-123456/../../x", "a"),
            Err(TaskFehler::Sicherheit(_))
        ));
        let mut bad_wp = neuer_task("Test", &[], 2);
        bad_wp.write_paths = vec!["../escape.rs".to_owned()];
        assert!(matches!(
            add(dir.path(), bad_wp),
            Err(TaskFehler::Sicherheit(_))
        ));

        // Geheimnisfilter auf Titel und Body.
        let mut secret_task = neuer_task(
            "Token sk-ant-api03-1234567890abcdef1234567890 pruefen",
            &[],
            2,
        );
        secret_task.body = "Nutze ghp_1234567890abcdef1234567890abcdef1234 im Test".to_owned();
        let gespeichert = add(dir.path(), secret_task).unwrap();
        assert!(!gespeichert.title.contains("sk-ant-api03-1234567890"));
        assert!(!gespeichert.body.contains("ghp_1234567890abcdef"));
        assert!(gespeichert.title.contains("[geschwärzt:"));
        assert!(gespeichert.body.contains("[geschwärzt:"));

        // Symlink als Task-Datei ablehnen.
        let aussen = tempfile::tempdir().unwrap();
        let fremd = aussen.path().join("fremd.md");
        fs::write(
            &fremd,
            "---\nid: at-abcdef\ntitle: \"x\"\nstatus: open\n---\n",
        )
        .unwrap();
        symlink(&fremd, tasks_dir.join("at-abcdef.md")).unwrap();
        assert!(matches!(
            show(dir.path(), "at-abcdef"),
            Err(TaskFehler::Sicherheit(_))
        ));
        fs::remove_file(tasks_dir.join("at-abcdef.md")).unwrap();

        // Uebergrosse Task-Datei ablehnen.
        let riesig = "x".repeat(MAX_TASK_DATEI_BYTES + 128);
        fs::write(tasks_dir.join("at-999999.md"), riesig).unwrap();
        assert!(matches!(
            show(dir.path(), "at-999999"),
            Err(TaskFehler::Sicherheit(_))
        ));

        // Symlink als .kalnor/tasks-Ordner ablehnen.
        let dir_sym = tempfile::tempdir().unwrap();
        fs::create_dir(dir_sym.path().join(".kalnor")).unwrap();
        symlink(aussen.path(), dir_sym.path().join(".kalnor/tasks")).unwrap();
        assert!(matches!(
            init(dir_sym.path()),
            Err(TaskFehler::Sicherheit(_))
        ));
    }

    #[test]
    fn json_und_markdown_roundtrip_bleiben_verlustfrei() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path()).unwrap();

        let t = add(
            dir.path(),
            NeuerTask {
                title: "Titel mit: \"Anführungszeichen\" & Umlauten (äöü)".to_owned(),
                body: "## Details\n- Punkt 1\n- Punkt 2".to_owned(),
                depends_on: Vec::new(),
                owner: Some("user".to_owned()),
                priority: 1,
                write_paths: vec!["crates/kalnor/src/tasks.rs".to_owned()],
                status: TaskStatus::Open,
            },
        )
        .unwrap();

        let gelesen = show(dir.path(), &t.id).unwrap();
        assert_eq!(gelesen, t);
        let json = serde_json::to_value(&gelesen).unwrap();
        assert_eq!(json["id"], t.id);
        assert_eq!(json["status"], "open");
        assert_eq!(json["priority"], 1);
        assert_eq!(json["write_paths"][0], "crates/kalnor/src/tasks.rs");
    }
}
