//! Deterministischer Ticket-DAG-Wellenplaner, Status-Persistenz (`waves.json`)
//! und isolierte Git-Worktree-Merge-Orchestrierung fuer Auftragsketten.
//!
//! Zerlegt `plan.tickets` anhand von `abhaengig_von`/`depends_on` und `write_paths`
//! in deterministische Ausfuehrungswellen:
//! - Zyklus-, Selbst- und unbekannte Abhaengigkeiten fuehren zu einem klaren Fehler.
//! - Tickets mit ueberlappenden `write_paths` oder ohne explizite `write_paths`
//!   landen niemals in derselben parallelen Welle, sondern werden konservativ
//!   sequentiell eingeplant.
//! - Parallele Wellen mit mehreren paarweise disjunkten Tickets koennen in einem
//!   Git-Repository in isolierten [`GitWorktree`]s parallel ausgefuehrt und danach
//!   deterministisch in stabiler Ticket-Reihenfolge in die Ketten-Arbeitskopie
//!   gemergt werden (Konflikt -> Abbruch + garantierter Cleanup via RAII-Guard).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use kalnor_workcopy::Arbeitskopie;
use rustix::fs::{CWD, FileType, Mode, OFlags, mknodat};
use serde::{Deserialize, Serialize};

use super::dateien::{atomar_schreiben, ketten_verzeichnis, ordner_anlegen, zufall_hex};
use super::pfadregel::{plan_pfad_pruefen, unter_praefix, unterschied_pruefen};
use super::plan::{Plan, Ticket};
use crate::git_worktree::GitWorktree;

/// Formatversion von `chains/<id>/waves.json`.
pub const WELLEN_ZUSTAND_VERSION: u32 = 1;
/// Maximale Dateigroesse von `waves.json` beim Lesen (256 KiB).
const WELLEN_DATEI_MAX_BYTES: u64 = 256 * 1024;

/// Fehler des Ticket-DAG-Wellenplaners und der Worktree-Merge-Orchestrierung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WellenFehler {
    /// Plan enthaelt keine Tickets.
    Leer,
    /// Ticket-ID kommt mehrfach vor.
    DoppelteId(String),
    /// Ticket haengt von sich selbst ab.
    SelbstAbhaengigkeit(String),
    /// Ticket nennt eine unbekannte Abhaengigkeit.
    UnbekannteAbhaengigkeit {
        /// Betroffenes Ticket.
        ticket: String,
        /// Nicht vorhandene Abhaengigkeits-ID.
        abhaengig_von: String,
    },
    /// Zyklus im Abhaengigkeitsgraphen.
    Zyklus {
        /// Am Zyklus beteiligte Ticket-IDs.
        beteiligt: Vec<String>,
    },
    /// Ungueltiger `write_path` in einem Ticket.
    UngueltigerPfad {
        /// Betroffenes Ticket.
        ticket: String,
        /// Ursache der Ablehnung.
        grund: String,
    },
    /// Git-Worktree- oder Git-Befehlsfehler.
    Worktree(String),
    /// Pfadverstoss gegen die erlaubten `write_paths` der Welle.
    Pfadverstoss(String),
    /// Merge-Konflikt beim deterministischen Zusammenfuehren einer parallelen Welle.
    Konflikt {
        /// Betroffenes Ticket.
        ticket: String,
        /// Fehlerdetail von `git merge`.
        detail: String,
    },
    /// Dateisystem- oder Serialisierungsfehler.
    Io(String),
}

impl fmt::Display for WellenFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Leer => f.write_str("Wellenplan ungültig: Plan enthält keine Tickets"),
            Self::DoppelteId(id) => write!(f, "Wellenplan ungültig: Ticket-ID {id} ist doppelt"),
            Self::SelbstAbhaengigkeit(id) => {
                write!(
                    f,
                    "Wellenplan ungültig: Ticket {id} hängt von sich selbst ab"
                )
            }
            Self::UnbekannteAbhaengigkeit {
                ticket,
                abhaengig_von,
            } => write!(
                f,
                "Wellenplan ungültig: Ticket {ticket} hängt von unbekanntem Ticket {abhaengig_von} ab"
            ),
            Self::Zyklus { beteiligt } => write!(
                f,
                "Wellenplan ungültig: Zyklus in Ticket-Abhängigkeiten ({})",
                beteiligt.join(", ")
            ),
            Self::UngueltigerPfad { ticket, grund } => {
                write!(f, "Wellenplan ungültig: Ticket {ticket}: {grund}")
            }
            Self::Worktree(text) => write!(f, "Wellen-Worktree: {text}"),
            Self::Pfadverstoss(text) => write!(f, "Wellen-Pfadverstoß: {text}"),
            Self::Konflikt { ticket, detail } => {
                write!(f, "Merge-Konflikt bei Ticket {ticket}: {detail}")
            }
            Self::Io(text) => write!(f, "Wellen-Synchronisation: {text}"),
        }
    }
}

impl std::error::Error for WellenFehler {}

/// Eine geplante Ausfuehrungswelle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welle {
    /// 1-basierte Wellennummer.
    pub index: usize,
    /// Deterministisch sortierte Ticket-IDs dieser Welle (Prioritaet, dann ID).
    pub tickets: Vec<String>,
    /// `true`, wenn mehrere Tickets mit expliziten, paarweise disjunkten `write_paths`
    /// parallel in isolierten Worktrees ausgefuehrt werden duerfen.
    pub parallel: bool,
}

/// Deterministischer Ausfuehrungsplan in Wellen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WellenPlan {
    /// Geordnete Liste der Ausfuehrungswellen.
    pub wellen: Vec<Welle>,
}

impl WellenPlan {
    /// Gibt es mindestens eine echte parallele Welle (`tickets.len() > 1`)?
    #[must_use]
    pub fn hat_parallele_wellen(&self) -> bool {
        self.wellen
            .iter()
            .any(|w| w.parallel && w.tickets.len() > 1)
    }

    /// Gesamtanzahl geplanter Tickets ueber alle Wellen.
    #[must_use]
    pub fn ticket_anzahl(&self) -> usize {
        self.wellen.iter().map(|w| w.tickets.len()).sum()
    }
}

/// Prueft auf Segmentgrenze (case-insensitiv fuer maximale Plattform-Sicherheit),
/// ob zwei normalisierte Pfade sich ueberlappen (gleich oder Praefix voneinander).
#[must_use]
pub fn pfade_ueberlappen(a: &str, b: &str) -> bool {
    let a_klein = a.to_ascii_lowercase();
    let b_klein = b.to_ascii_lowercase();
    unter_praefix(&a_klein, &b_klein) || unter_praefix(&b_klein, &a_klein)
}

/// Prueft, ob zwei `write_paths`-Listen sich ueberlappen.
/// Leere Listen gelten konservativ immer als ueberlappend, damit Tickets ohne
/// explizite `write_paths` niemals parallel zu anderen Tickets laufen.
#[must_use]
pub fn pfadlisten_ueberlappen(a: &[String], b: &[String]) -> bool {
    if a.is_empty() || b.is_empty() {
        return true;
    }
    a.iter()
        .any(|pa| b.iter().any(|pb| pfade_ueberlappen(pa, pb)))
}

/// Zerlegt `tickets` deterministisch anhand von `abhaengig_von`/`depends_on` und
/// `write_paths` in ausfuehrbare Wellen.
///
/// Regeln:
/// - Zyklen, Selbstreferenzen, doppelte IDs und unbekannte Abhaengigkeiten werden
///   als [`WellenFehler`] abgewiesen.
/// - Alle `write_paths` werden per [`plan_pfad_pruefen`] normalisiert und validiert.
/// - Innerhalb jeder bereiten Menge wird deterministisch nach `(prioritaet, id)` sortiert.
/// - Tickets ohne explizite `write_paths` landen immer in einer eigenen sequentiellen Welle.
/// - Tickets mit ueberlappenden `write_paths` landen niemals in derselben Welle.
///
/// # Errors
///
/// Gibt einen [`WellenFehler`] zurueck bei leerer Liste, doppelter ID, ungueltigem Pfad, Selbst-/unbekannter Abhaengigkeit oder Zyklus.
pub fn wellen_planen(tickets: &[Ticket]) -> Result<WellenPlan, WellenFehler> {
    if tickets.is_empty() {
        return Err(WellenFehler::Leer);
    }

    let mut ids: BTreeSet<&str> = BTreeSet::new();
    let mut prio: BTreeMap<&str, i64> = BTreeMap::new();
    let mut pfade: BTreeMap<&str, Vec<String>> = BTreeMap::new();

    for ticket in tickets {
        if !ids.insert(ticket.id.as_str()) {
            return Err(WellenFehler::DoppelteId(ticket.id.clone()));
        }
        prio.insert(ticket.id.as_str(), ticket.prioritaet);
        let mut normalisiert = Vec::with_capacity(ticket.write_paths.len());
        for roh in &ticket.write_paths {
            let sauber = plan_pfad_pruefen(roh).map_err(|grund| WellenFehler::UngueltigerPfad {
                ticket: ticket.id.clone(),
                grund,
            })?;
            normalisiert.push(sauber);
        }
        pfade.insert(ticket.id.as_str(), normalisiert);
    }

    let mut offen: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for ticket in tickets {
        let mut deps = BTreeSet::new();
        for dep in ticket.depends_on() {
            if dep == &ticket.id {
                return Err(WellenFehler::SelbstAbhaengigkeit(ticket.id.clone()));
            }
            if !ids.contains(dep.as_str()) {
                return Err(WellenFehler::UnbekannteAbhaengigkeit {
                    ticket: ticket.id.clone(),
                    abhaengig_von: dep.clone(),
                });
            }
            deps.insert(dep.as_str());
        }
        offen.insert(ticket.id.as_str(), deps);
    }

    let mut wellen = Vec::new();
    while !offen.is_empty() {
        let mut bereit: Vec<&str> = offen
            .iter()
            .filter(|(_, deps)| deps.is_empty())
            .map(|(id, _)| *id)
            .collect();
        if bereit.is_empty() {
            let beteiligt = offen.keys().map(|id| (*id).to_owned()).collect();
            return Err(WellenFehler::Zyklus { beteiligt });
        }
        bereit.sort_by_key(|id| (prio.get(id).copied().unwrap_or(5), *id));

        let erster = bereit[0];
        let erste_pfade = pfade.get(erster).map(Vec::as_slice).unwrap_or(&[]);
        let mut gewaehlt: Vec<&str> = vec![erster];

        if !erste_pfade.is_empty() {
            let mut belegt: Vec<String> = erste_pfade.to_vec();
            for &kandidat in &bereit[1..] {
                let k_pfade = pfade.get(kandidat).map(Vec::as_slice).unwrap_or(&[]);
                if !pfadlisten_ueberlappen(&belegt, k_pfade) {
                    gewaehlt.push(kandidat);
                    belegt.extend(k_pfade.iter().cloned());
                }
            }
        }

        let parallel = gewaehlt.len() > 1;
        for &id in &gewaehlt {
            offen.remove(id);
        }
        for deps in offen.values_mut() {
            for &id in &gewaehlt {
                deps.remove(id);
            }
        }
        wellen.push(Welle {
            index: wellen.len() + 1,
            tickets: gewaehlt.into_iter().map(str::to_owned).collect(),
            parallel,
        });
    }

    Ok(WellenPlan { wellen })
}

/// Bequeme Kurzform fuer einen geprueften [`Plan`].
///
/// # Errors
///
/// Gibt einen [`WellenFehler`] zurueck, wenn [`wellen_planen`] den Plan ablehnt.
pub fn plan_wellen(plan: &Plan) -> Result<WellenPlan, WellenFehler> {
    wellen_planen(&plan.tickets)
}

// ---------- Persistenter Wellen-Status (`chains/<id>/waves.json`) ----------

/// Status einer Welle oder eines Tickets im Ketten-Zustand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketWellenStatus {
    /// Noch nicht gestartet.
    Pending,
    /// Laeuft aktuell.
    Running,
    /// Erfolgreich in die Ketten-Arbeitskopie gemergt.
    Merged,
    /// Erfolgreich abgeschlossen.
    Done,
    /// Fehlgeschlagen.
    Failed,
    /// Merge-Konflikt aufgetreten.
    Conflict,
    /// Uebersprungen.
    Skipped,
}

impl TicketWellenStatus {
    /// Kurzer Statusname fuer Anzeige und JSON.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Merged => "merged",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Conflict => "conflict",
            Self::Skipped => "skipped",
        }
    }

    /// Gilt das Ticket bzw. die Welle als erfolgreich abgeschlossen?
    #[must_use]
    pub fn ist_fertig(self) -> bool {
        matches!(self, Self::Done | Self::Merged)
    }
}

/// Fortschritt eines einzelnen Tickets innerhalb einer Welle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketFortschritt {
    /// Ticket-ID.
    pub id: String,
    /// Kurztitel des Tickets.
    pub titel: String,
    /// Erlaubte Schreibpfade des Tickets.
    pub write_paths: Vec<String>,
    /// Aktueller Status des Tickets.
    pub status: TicketWellenStatus,
    /// Optionale Lauf-ID des zugehoerigen Schritts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_run_id: Option<String>,
    /// Optionaler temporaer genutzter Worktree-Branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    /// Optionale Zusatzmeldung oder Fehlerursache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Fortschritt einer einzelnen Welle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WellenFortschritt {
    /// 1-basierte Wellennummer.
    pub index: usize,
    /// Ob die Welle parallel in Worktrees laeuft.
    pub parallel: bool,
    /// Gesamtstatus der Welle.
    pub status: TicketWellenStatus,
    /// Fortschritt der Tickets in dieser Welle.
    pub tickets: Vec<TicketFortschritt>,
}

/// Persistierter Ticket-Wellen-Zustand unter `chains/<chain_run_id>/waves.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WellenZustand {
    /// Schema-Version (`WELLEN_ZUSTAND_VERSION`).
    pub version: u32,
    /// Ausfuehrungsmodus: `"single"`, `"sequential"` oder `"parallel_worktrees"`.
    pub mode: String,
    /// Gesamtanzahl geplanter Wellen.
    pub total_waves: usize,
    /// Anzahl abgeschlossener Wellen.
    pub completed_waves: usize,
    /// Gesamtanzahl geplanter Tickets.
    pub total_tickets: usize,
    /// Anzahl abgeschlossener Tickets.
    pub completed_tickets: usize,
    /// Fortschritt je Welle.
    pub waves: Vec<WellenFortschritt>,
}

impl WellenZustand {
    /// Initialisiert den Wellen-Zustand aus Plan und Wellenplan (alle Tickets `pending`).
    #[must_use]
    pub fn neu(plan: &Plan, wellen: &WellenPlan, mode: &str) -> Self {
        let mut by_id: BTreeMap<&str, &Ticket> = BTreeMap::new();
        for ticket in &plan.tickets {
            by_id.insert(ticket.id.as_str(), ticket);
        }
        let waves: Vec<WellenFortschritt> = wellen
            .wellen
            .iter()
            .map(|w| WellenFortschritt {
                index: w.index,
                parallel: w.parallel,
                status: TicketWellenStatus::Pending,
                tickets: w
                    .tickets
                    .iter()
                    .map(|id| {
                        let t = by_id.get(id.as_str()).copied();
                        TicketFortschritt {
                            id: id.clone(),
                            titel: t.map_or_else(String::new, |x| x.titel.clone()),
                            write_paths: t.map_or_else(Vec::new, |x| x.write_paths.clone()),
                            status: TicketWellenStatus::Pending,
                            step_run_id: None,
                            worktree_branch: None,
                            detail: None,
                        }
                    })
                    .collect(),
            })
            .collect();
        let total_waves = waves.len();
        let total_tickets = waves.iter().map(|w| w.tickets.len()).sum();
        Self {
            version: WELLEN_ZUSTAND_VERSION,
            mode: mode.to_owned(),
            total_waves,
            completed_waves: 0,
            total_tickets,
            completed_tickets: 0,
            waves,
        }
    }

    /// Aktualisiert den Status einer Welle und die Zaehler.
    pub fn setze_welle(&mut self, welle_index: usize, status: TicketWellenStatus) {
        if let Some(welle) = self.waves.iter_mut().find(|w| w.index == welle_index) {
            welle.status = status;
        }
        self.zaehler_aktualisieren();
    }

    /// Aktualisiert den Status eines Tickets innerhalb einer Welle und die Zaehler.
    pub fn setze_ticket(
        &mut self,
        welle_index: usize,
        ticket_id: &str,
        status: TicketWellenStatus,
        step_run_id: Option<String>,
        worktree_branch: Option<String>,
        detail: Option<String>,
    ) {
        if let Some(welle) = self.waves.iter_mut().find(|w| w.index == welle_index)
            && let Some(ticket) = welle.tickets.iter_mut().find(|t| t.id == ticket_id)
        {
            ticket.status = status;
            if step_run_id.is_some() {
                ticket.step_run_id = step_run_id;
            }
            if worktree_branch.is_some() {
                ticket.worktree_branch = worktree_branch;
            }
            if detail.is_some() {
                ticket.detail = detail;
            }
        }
        self.zaehler_aktualisieren();
    }

    /// Berechnet `completed_waves` und `completed_tickets` deterministisch neu.
    pub fn zaehler_aktualisieren(&mut self) {
        self.completed_waves = self.waves.iter().filter(|w| w.status.ist_fertig()).count();
        self.completed_tickets = self
            .waves
            .iter()
            .flat_map(|w| &w.tickets)
            .filter(|t| t.status.ist_fertig())
            .count();
    }
}

/// Schreibt `chains/<chain_run_id>/waves.json` atomar (0600) und geheimnisgefiltert.
///
/// # Errors
///
/// Gibt einen Fehler zurueck bei ungueltiger Ketten-ID, Serialisierungs- oder Dateisystemfehler.
pub fn wellen_zustand_schreiben(
    daten: &Path,
    chain_run_id: &str,
    zustand: &WellenZustand,
) -> Result<PathBuf, String> {
    let ordner = ketten_verzeichnis(daten, chain_run_id)?;
    ordner_anlegen(&ordner).map_err(|f| f.to_string())?;
    let roh = serde_json::to_string_pretty(zustand).map_err(|f| f.to_string())?;
    let gefiltert = kalnor_security::filtern_json_text(&roh);
    let pfad = ordner.join("waves.json");
    atomar_schreiben(&pfad, format!("{gefiltert}\n").as_bytes()).map_err(|f| f.to_string())?;
    Ok(pfad)
}

/// Liest `chains/<chain_run_id>/waves.json` sicher (ohne Symlinks zu folgen, Groessenlimit).
/// `Ok(None)`, wenn keine Datei vorhanden ist.
///
/// # Errors
///
/// Gibt einen Fehler zurueck bei ungueltiger Ketten-ID, Symlink/Sonderdatei, ueberschrittener Groesse, I/O-, JSON- oder Versionsfehler.
pub fn wellen_zustand_lesen(
    daten: &Path,
    chain_run_id: &str,
) -> Result<Option<WellenZustand>, String> {
    let pfad = ketten_verzeichnis(daten, chain_run_id)?.join("waves.json");
    let meta = match fs::symlink_metadata(&pfad) {
        Ok(m) => m,
        Err(f) if f.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(f) => return Err(f.to_string()),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err("waves.json ist keine reguläre Datei".to_owned());
    }
    if meta.len() > WELLEN_DATEI_MAX_BYTES {
        return Err("waves.json überschreitet das Größenlimit".to_owned());
    }
    let mut bytes = Vec::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(OFlags::NOFOLLOW.bits() as i32)
        .open(&pfad)
        .and_then(|f| Read::read_to_end(&mut f.take(WELLEN_DATEI_MAX_BYTES + 1), &mut bytes))
        .map_err(|f| f.to_string())?;
    let zustand: WellenZustand = serde_json::from_slice(&bytes).map_err(|f| f.to_string())?;
    if zustand.version != WELLEN_ZUSTAND_VERSION {
        return Err(format!(
            "waves.json hat Version {}, erwartet {}",
            zustand.version, WELLEN_ZUSTAND_VERSION
        ));
    }
    Ok(Some(zustand))
}

// ---------- Parallele Git-Worktree-Orchestrierung & Deterministischer Merge ----------

/// Erzeugt ein privates (`0700`) temporaeres Wurzelverzeichnis fuer die isolierten
/// `GitWorktree`s einer parallelen Welle **ausserhalb** von `KALNOR_DATA`, damit die
/// Lese-Sandbox der Schrittlaeufe das Arbeitsverzeichnis nicht als Unterpfad von
/// `KALNOR_DATA` ablehnt.
///
/// # Errors
///
/// Gibt [`WellenFehler::Io`] zurueck, wenn Zufallsname, Ordneranlage oder Kanonisierung fehlschlaegt.
pub fn wellen_worktree_wurzel_anlegen(
    daten_wurzel: &Path,
    chain_run_id: &str,
    welle_index: usize,
) -> Result<PathBuf, WellenFehler> {
    let hex = zufall_hex(8).map_err(|f| WellenFehler::Io(f.to_string()))?;
    let mut basis = std::env::temp_dir();
    let daten_kanon = fs::canonicalize(daten_wurzel).unwrap_or_else(|_| daten_wurzel.to_path_buf());
    let basis_kanon = fs::canonicalize(&basis).unwrap_or_else(|_| basis.clone());
    if basis_kanon.starts_with(&daten_kanon) || daten_kanon.starts_with(&basis_kanon) {
        basis = PathBuf::from("/tmp");
    }
    let kurz: String = chain_run_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(20)
        .collect();
    let ordner = basis.join(format!("kalnor-wave-{kurz}-w{welle_index}-{hex}"));
    ordner_anlegen(&ordner).map_err(|f| WellenFehler::Io(f.to_string()))?;
    fs::canonicalize(&ordner).map_err(|f| WellenFehler::Io(f.to_string()))
}

/// RAII-Wache ueber alle fuer eine parallele Welle angelegten temporaeren
/// [`GitWorktree`]s und temporaeren Ticket-Arbeitskopien.
///
/// Garantiert restlosen Cleanup (Worktrees, Branches und temporaere Ordner) auf
/// jedem Exit-Pfad — auch bei Fehler, Konflikt, Abbruch oder Panik.
pub struct WellenWorktreeWache {
    worktrees: Vec<GitWorktree>,
    temp_workcopies: Vec<PathBuf>,
    temp_wurzeln: Vec<PathBuf>,
}

impl Default for WellenWorktreeWache {
    fn default() -> Self {
        Self::neu()
    }
}

impl WellenWorktreeWache {
    /// Erzeugt eine leere Wache.
    #[must_use]
    pub fn neu() -> Self {
        Self {
            worktrees: Vec::new(),
            temp_workcopies: Vec::new(),
            temp_wurzeln: Vec::new(),
        }
    }

    /// Registriert einen [`GitWorktree`] fuer den automatischen Cleanup und gibt seinen Index zurueck.
    pub fn registriere_worktree(&mut self, wt: GitWorktree) -> usize {
        let idx = self.worktrees.len();
        self.worktrees.push(wt);
        idx
    }

    /// Gibt eine Referenz auf den registrierten [`GitWorktree`] an Position `idx` zurueck.
    #[must_use]
    pub fn worktree(&self, idx: usize) -> Option<&GitWorktree> {
        self.worktrees.get(idx)
    }

    /// Registriert einen temporaeren Arbeitskopie-Ordner fuer den automatischen Cleanup.
    pub fn registriere_workcopy_dir(&mut self, dir: PathBuf) {
        self.temp_workcopies.push(dir);
    }

    /// Registriert ein temporaeres Wurzelverzeichnis fuer den automatischen Cleanup.
    pub fn registriere_temp_wurzel(&mut self, dir: PathBuf) {
        self.temp_wurzeln.push(dir);
    }

    /// Raeumt alle registrierten Worktrees, Branches und temporaeren Arbeitskopien ab.
    pub fn aufraeumen(&mut self) {
        while let Some(wt) = self.worktrees.pop() {
            let _ = wt.verwerfen();
        }
        while let Some(dir) = self.temp_workcopies.pop() {
            if dir.exists() {
                let _ = fs::remove_dir_all(&dir);
            }
        }
        while let Some(dir) = self.temp_wurzeln.pop() {
            if dir.exists() {
                let _ = fs::remove_dir_all(&dir);
            }
        }
    }
}

impl Drop for WellenWorktreeWache {
    fn drop(&mut self) {
        self.aufraeumen();
    }
}

fn git_ausfuehren(dir: &Path, args: &[&str]) -> Result<std::process::Output, WellenFehler> {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|f| WellenFehler::Worktree(format!("git nicht ausführbar: {f}")))
}

fn git_stdout_trim(dir: &Path, args: &[&str]) -> Result<String, WellenFehler> {
    let out = git_ausfuehren(dir, args)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let meldung = if stderr.is_empty() {
            format!("git {} fehlgeschlagen", args.join(" "))
        } else {
            stderr
        };
        return Err(WellenFehler::Worktree(meldung));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn git_identitaet_fehlt(dir: &Path) -> bool {
    let name_ok =
        git_stdout_trim(dir, &["config", "--get", "user.name"]).is_ok_and(|v| !v.trim().is_empty());
    let mail_ok = git_stdout_trim(dir, &["config", "--get", "user.email"])
        .is_ok_and(|v| !v.trim().is_empty());
    !name_ok || !mail_ok
}

fn git_commit_alle(dir: &Path, nachricht: &str) -> Result<bool, WellenFehler> {
    let status = git_stdout_trim(dir, &["status", "--porcelain=v1"])?;
    if status.is_empty() {
        return Ok(false);
    }
    let _ = git_stdout_trim(dir, &["add", "-A"])?;
    if git_identitaet_fehlt(dir) {
        let _ = git_stdout_trim(
            dir,
            &[
                "-c",
                "user.name=Kalnor",
                "-c",
                "user.email=kalnor@local",
                "commit",
                "-m",
                nachricht,
            ],
        )?;
    } else {
        let _ = git_stdout_trim(dir, &["commit", "-m", nachricht])?;
    }
    Ok(true)
}

/// Uebertraegt bereits vorhandene Kandidaten-Aenderungen einer vorherigen Welle
/// (aus `vorherige_ak`) in einen frischen Worktree und committet sie als
/// gemeinsamen Basis-Commit der aktuellen Welle. Liefert den resultierenden `HEAD`-Hash.
///
/// # Errors
///
/// Gibt einen [`WellenFehler`] zurueck bei blockierten/ungueltigen Pfaden, Symlinks, Sonderdateien, I/O- oder Git-Fehlern.
pub fn wellen_basis_vorbereiten(
    wt_baum: &Path,
    vorherige_ak: Option<&Arbeitskopie>,
    welle_index: usize,
) -> Result<String, WellenFehler> {
    if let Some(ak) = vorherige_ak {
        let stand = ak
            .kandidat_stand()
            .map_err(|f| WellenFehler::Io(format!("Kandidatenstand nicht lesbar: {f}")))?;
        for eintrag in &stand.entries {
            if eintrag.blocked {
                return Err(WellenFehler::Pfadverstoss(format!(
                    "Blockierter Eintrag aus vorheriger Welle: {}",
                    eintrag.path
                )));
            }
            let rel = plan_pfad_pruefen(&eintrag.path).map_err(|grund| {
                WellenFehler::Pfadverstoss(format!("Ungültiger Pfad {}: {grund}", eintrag.path))
            })?;
            let ziel = wt_baum.join(&rel);
            match eintrag.kind.as_str() {
                "deleted" => {
                    if let Ok(meta) = fs::symlink_metadata(&ziel) {
                        if meta.is_dir() && !meta.file_type().is_symlink() {
                            fs::remove_dir_all(&ziel)
                                .map_err(|f| WellenFehler::Io(f.to_string()))?;
                        } else {
                            fs::remove_file(&ziel).map_err(|f| WellenFehler::Io(f.to_string()))?;
                        }
                    }
                }
                "new" | "changed" => {
                    let quelle = ak.oben().join(&rel);
                    let meta = fs::symlink_metadata(&quelle)
                        .map_err(|f| WellenFehler::Io(format!("Quelle {}: {f}", rel)))?;
                    if meta.file_type().is_symlink() {
                        return Err(WellenFehler::Pfadverstoss(format!(
                            "Symlink nicht zulässig: {rel}"
                        )));
                    }
                    if meta.is_dir() {
                        fs::create_dir_all(&ziel).map_err(|f| WellenFehler::Io(f.to_string()))?;
                        continue;
                    }
                    if !meta.is_file() {
                        return Err(WellenFehler::Pfadverstoss(format!(
                            "Sonderdatei nicht zulässig: {rel}"
                        )));
                    }
                    if let Some(eltern) = ziel.parent() {
                        fs::create_dir_all(eltern).map_err(|f| WellenFehler::Io(f.to_string()))?;
                    }
                    let _ = fs::copy(&quelle, &ziel)
                        .map_err(|f| WellenFehler::Io(format!("Kopieren {rel}: {f}")))?;
                    let mode = meta.permissions().mode() & 0o777;
                    let _ = fs::set_permissions(&ziel, fs::Permissions::from_mode(mode));
                }
                _ => {}
            }
        }
        let _ = git_commit_alle(wt_baum, &format!("kalnor: wave {welle_index} base"))?;
    }
    git_stdout_trim(wt_baum, &["rev-parse", "--verify", "HEAD"])
}

/// Committet alle Aenderungen im isolierten Ticket-Worktree auf dessen Branch.
/// Liefert `Ok(true)`, wenn ein Commit erzeugt wurde, `Ok(false)` bei unveraendertem Baum.
///
/// # Errors
///
/// Gibt [`WellenFehler::Worktree`] zurueck, wenn `git` fehlschlaegt.
pub fn ticket_worktree_committen(wt: &GitWorktree, ticket_id: &str) -> Result<bool, WellenFehler> {
    git_commit_alle(wt.baum(), &format!("kalnor: ticket {ticket_id}"))
}

/// Prueft die im Ticket-Worktree zwischen `basis_commit` und `HEAD` geaenderten Pfade
/// gegen die engen `write_paths` des Tickets (Pre-Check vor dem Merge).
///
/// # Errors
///
/// Gibt einen [`WellenFehler`] zurueck, wenn `git diff` fehlschlaegt oder ein Pfad ausserhalb von `erlaubte_pfade` liegt.
pub fn ticket_worktree_pfade_pruefen(
    wt: &GitWorktree,
    basis_commit: &str,
    erlaubte_pfade: &[String],
) -> Result<Vec<String>, WellenFehler> {
    let eintraege = git_diff_name_status(wt.baum(), basis_commit, "HEAD")?;
    let pfade: Vec<String> = eintraege.into_iter().map(|(_, p)| p).collect();
    unterschied_pruefen(erlaubte_pfade, &pfade)
        .map_err(|v| WellenFehler::Pfadverstoss(v.to_string()))?;
    Ok(pfade)
}

/// Parst `git diff --name-status -z --no-renames <von>..<bis>` sicher in `(status, path)`.
fn git_diff_name_status(
    dir: &Path,
    von: &str,
    bis: &str,
) -> Result<Vec<(String, String)>, WellenFehler> {
    let bereich = format!("{von}..{bis}");
    let out = git_ausfuehren(
        dir,
        &["diff", "--name-status", "-z", "--no-renames", &bereich],
    )?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(WellenFehler::Worktree(format!(
            "git diff fehlgeschlagen: {stderr}"
        )));
    }
    let mut ergebnis = Vec::new();
    let mut teile = out.stdout.split(|&b| b == 0).filter(|s| !s.is_empty());
    while let Some(status_bytes) = teile.next() {
        let Some(pfad_bytes) = teile.next() else {
            return Err(WellenFehler::Worktree(
                "Unerwartete git diff -z Ausgabe (Pfad fehlt)".to_owned(),
            ));
        };
        let status = String::from_utf8(status_bytes.to_vec())
            .map_err(|_| WellenFehler::Worktree("Nicht-UTF-8 Status in git diff".to_owned()))?;
        let pfad = String::from_utf8(pfad_bytes.to_vec())
            .map_err(|_| WellenFehler::Worktree("Nicht-UTF-8 Pfad in git diff".to_owned()))?;
        ergebnis.push((status, pfad));
    }
    Ok(ergebnis)
}

/// Erzeugt eine eindeutige, gueltige temporaere Worktree-ID (`sess_<32hex>`) und einen
/// sicheren Branch-Namen (`kalnor/wave-<n>-<label>-<hex>`).
///
/// # Errors
///
/// Gibt [`WellenFehler::Io`] zurueck, wenn die Zufallsquelle nicht lesbar ist.
pub fn temp_worktree_namen(
    welle_index: usize,
    label: &str,
) -> Result<(String, String), WellenFehler> {
    let id_hex = zufall_hex(16).map_err(|f| WellenFehler::Io(f.to_string()))?;
    let kurz = zufall_hex(4).map_err(|f| WellenFehler::Io(f.to_string()))?;
    let sauber_label: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(20)
        .collect::<String>()
        .to_ascii_lowercase();
    let stamm = if sauber_label.is_empty() {
        "t".to_owned()
    } else {
        sauber_label
    };
    Ok((
        format!("sess_{id_hex}"),
        format!("kalnor/wave-{welle_index}-{stamm}-{kurz}"),
    ))
}

/// Fuehrt die Branches einer parallelen Welle deterministisch (in stabiler Reihenfolge
/// von `ticket_branches`) auf `merge_wt` zusammen und synchronisiert die resultierenden
/// Aenderungen sicher in die Ketten-Arbeitskopie `ziel_ak` (ohne `basis` anzutasten!).
///
/// Bei einem Merge-Konflikt wird `git merge --abort` ausgefuehrt und
/// [`WellenFehler::Konflikt`] geliefert; `ziel_ak` und `basis` bleiben unveraendert.
///
/// # Errors
///
/// Gibt einen [`WellenFehler`] zurueck bei Merge-Konflikt, Pfadverstoss, Symlink/Sonderdatei, I/O- oder Git-Fehler.
pub fn wellen_branches_in_arbeitskopie_mergen(
    merge_wt: &GitWorktree,
    basis_commit: &str,
    ticket_branches: &[(String, String)],
    erlaubte_wellen_pfade: &[String],
    ziel_ak: &Arbeitskopie,
) -> Result<Vec<String>, WellenFehler> {
    for (ticket_id, branch) in ticket_branches {
        let out = if git_identitaet_fehlt(merge_wt.baum()) {
            git_ausfuehren(
                merge_wt.baum(),
                &[
                    "-c",
                    "user.name=Kalnor",
                    "-c",
                    "user.email=kalnor@local",
                    "merge",
                    "--no-edit",
                    branch,
                ],
            )?
        } else {
            git_ausfuehren(merge_wt.baum(), &["merge", "--no-edit", branch])?
        };
        if !out.status.success() {
            let _ = git_ausfuehren(merge_wt.baum(), &["merge", "--abort"]);
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            let detail = if !stderr.is_empty() {
                stderr
            } else if !stdout.is_empty() {
                stdout
            } else {
                format!("git merge für Branch {branch} fehlgeschlagen")
            };
            return Err(WellenFehler::Konflikt {
                ticket: ticket_id.clone(),
                detail,
            });
        }
    }

    let eintraege = git_diff_name_status(merge_wt.baum(), basis_commit, "HEAD")?;
    let pfade: Vec<String> = eintraege.iter().map(|(_, p)| p.clone()).collect();
    unterschied_pruefen(erlaubte_wellen_pfade, &pfade)
        .map_err(|v| WellenFehler::Pfadverstoss(v.to_string()))?;

    let _sperre = ziel_ak
        .sperren()
        .map_err(|f| WellenFehler::Io(format!("Ketten-Arbeitskopie gesperrt: {f}")))?;
    let basis_dir = ziel_ak.basis();
    let oben = ziel_ak.oben();

    for (status, roh_pfad) in &eintraege {
        let rel = plan_pfad_pruefen(roh_pfad).map_err(|grund| {
            WellenFehler::Pfadverstoss(format!("Ungültiger Pfad {roh_pfad}: {grund}"))
        })?;
        let ziel = oben.join(&rel);
        if status == "D" {
            if let Ok(meta) = fs::symlink_metadata(&ziel) {
                if meta.is_dir() && !meta.file_type().is_symlink() {
                    fs::remove_dir_all(&ziel).map_err(|f| WellenFehler::Io(f.to_string()))?;
                } else {
                    fs::remove_file(&ziel).map_err(|f| WellenFehler::Io(f.to_string()))?;
                }
            }
            if fs::symlink_metadata(basis_dir.join(&rel)).is_ok() {
                if let Some(eltern) = ziel.parent() {
                    fs::create_dir_all(eltern).map_err(|f| WellenFehler::Io(f.to_string()))?;
                }
                mknodat(
                    CWD,
                    &ziel,
                    FileType::CharacterDevice,
                    Mode::from_raw_mode(0o600),
                    0,
                )
                .map_err(|f| WellenFehler::Io(format!("Whiteout für {rel} fehlgeschlagen: {f}")))?;
            }
        } else {
            let quelle = merge_wt.baum().join(&rel);
            let meta = fs::symlink_metadata(&quelle)
                .map_err(|f| WellenFehler::Io(format!("Merge-Quelle {rel}: {f}")))?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(WellenFehler::Pfadverstoss(format!(
                    "Nur reguläre Dateien sind im Wellen-Merge zulässig: {rel}"
                )));
            }
            if let Some(eltern) = ziel.parent() {
                fs::create_dir_all(eltern).map_err(|f| WellenFehler::Io(f.to_string()))?;
            }
            if fs::symlink_metadata(&ziel).is_ok() {
                let _ = fs::remove_file(&ziel);
            }
            let _ = fs::copy(&quelle, &ziel)
                .map_err(|f| WellenFehler::Io(format!("Übertragen {rel}: {f}")))?;
            let mode = meta.permissions().mode() & 0o777;
            let _ = fs::set_permissions(&ziel, fs::Permissions::from_mode(mode));
        }
    }

    Ok(pfade)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn ticket(id: &str, prio: i64, deps: &[&str], pfade: &[&str]) -> Ticket {
        Ticket {
            id: id.to_owned(),
            titel: format!("Titel {id}"),
            prioritaet: prio,
            abhaengig_von: deps.iter().map(|s| (*s).to_owned()).collect(),
            kriterien: vec![format!("Kriterium {id}")],
            write_paths: pfade.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn disjunkte_write_paths_landen_in_einer_parallelen_welle() {
        let plan = wellen_planen(&[
            ticket("T1", 1, &[], &["src/a"]),
            ticket("T2", 2, &[], &["src/b"]),
            ticket("T3", 3, &[], &["docs/readme.md"]),
        ])
        .unwrap();
        assert_eq!(plan.wellen.len(), 1);
        assert_eq!(plan.wellen[0].index, 1);
        assert!(plan.wellen[0].parallel);
        assert_eq!(plan.wellen[0].tickets, ["T1", "T2", "T3"]);
        assert!(plan.hat_parallele_wellen());
        assert_eq!(plan.ticket_anzahl(), 3);
    }

    #[test]
    fn segmentgrenze_trennt_src_a_und_src_ab_sauber() {
        assert!(!pfade_ueberlappen("src/a", "src/ab"));
        assert!(!pfade_ueberlappen("src/a.rs", "src/a.rs.bak"));
        assert!(pfade_ueberlappen("src/a", "src/a/x.rs"));
        assert!(pfade_ueberlappen("src/a/x.rs", "src/a"));
        assert!(pfade_ueberlappen("Src/A", "src/a/b.rs"));

        let plan = wellen_planen(&[
            ticket("T1", 1, &[], &["src/a"]),
            ticket("T2", 1, &[], &["src/ab"]),
        ])
        .unwrap();
        assert_eq!(plan.wellen.len(), 1);
        assert!(plan.wellen[0].parallel);
    }

    #[test]
    fn ueberlappende_write_paths_werden_sequentiell_getrennt() {
        let plan = wellen_planen(&[
            ticket("T1", 1, &[], &["src"]),
            ticket("T2", 2, &[], &["src/lib.rs"]),
            ticket("T3", 3, &[], &["docs"]),
        ])
        .unwrap();
        // T1 (src) und T3 (docs) sind disjunkt -> Welle 1 parallel; T2 ueberlappt mit T1 -> Welle 2.
        assert_eq!(plan.wellen.len(), 2);
        assert_eq!(plan.wellen[0].tickets, ["T1", "T3"]);
        assert!(plan.wellen[0].parallel);
        assert_eq!(plan.wellen[1].tickets, ["T2"]);
        assert!(!plan.wellen[1].parallel);
    }

    #[test]
    fn depends_on_reihenfolge_und_diamant_dag() {
        let plan = wellen_planen(&[
            ticket("T1", 1, &[], &["src/core"]),
            ticket("T2", 2, &["T1"], &["src/a"]),
            ticket("T3", 2, &["T1"], &["src/b"]),
            ticket("T4", 1, &["T2", "T3"], &["src/main.rs"]),
        ])
        .unwrap();
        assert_eq!(plan.wellen.len(), 3);
        assert_eq!(plan.wellen[0].tickets, ["T1"]);
        assert!(!plan.wellen[0].parallel);
        assert_eq!(plan.wellen[1].tickets, ["T2", "T3"]);
        assert!(plan.wellen[1].parallel);
        assert_eq!(plan.wellen[2].tickets, ["T4"]);
        assert!(!plan.wellen[2].parallel);
    }

    #[test]
    fn zyklus_selbstreferenz_und_unbekannte_abhaengigkeit_werden_erkannt() {
        // 2er-Zyklus
        let err = wellen_planen(&[
            ticket("T1", 1, &["T2"], &["src/a"]),
            ticket("T2", 1, &["T1"], &["src/b"]),
        ])
        .unwrap_err();
        assert_eq!(
            err,
            WellenFehler::Zyklus {
                beteiligt: vec!["T1".into(), "T2".into()]
            }
        );

        // 3er-Zyklus mit unabhaengiger Wurzel T0
        let err = wellen_planen(&[
            ticket("T0", 1, &[], &["docs"]),
            ticket("T1", 1, &["T3"], &["src/a"]),
            ticket("T2", 1, &["T1"], &["src/b"]),
            ticket("T3", 1, &["T2"], &["src/c"]),
        ])
        .unwrap_err();
        assert_eq!(
            err,
            WellenFehler::Zyklus {
                beteiligt: vec!["T1".into(), "T2".into(), "T3".into()]
            }
        );

        // Selbstreferenz
        assert_eq!(
            wellen_planen(&[ticket("T1", 1, &["T1"], &["src/a"])]).unwrap_err(),
            WellenFehler::SelbstAbhaengigkeit("T1".into())
        );

        // Unbekannte Abhaengigkeit
        assert_eq!(
            wellen_planen(&[ticket("T1", 1, &["T9"], &["src/a"])]).unwrap_err(),
            WellenFehler::UnbekannteAbhaengigkeit {
                ticket: "T1".into(),
                abhaengig_von: "T9".into(),
            }
        );

        // Leer und doppelte ID
        assert_eq!(wellen_planen(&[]).unwrap_err(), WellenFehler::Leer);
        assert_eq!(
            wellen_planen(&[
                ticket("T1", 1, &[], &["src/a"]),
                ticket("T1", 2, &[], &["src/b"]),
            ])
            .unwrap_err(),
            WellenFehler::DoppelteId("T1".into())
        );
    }

    #[test]
    fn leere_write_paths_werden_konservativ_sequentiell_eingeplant() {
        let plan = wellen_planen(&[
            ticket("T1", 1, &[], &[]),
            ticket("T2", 2, &[], &["src/a"]),
            ticket("T3", 2, &[], &["src/b"]),
        ])
        .unwrap();
        // T1 ohne write_paths steht allein in Welle 1; T2 und T3 koennen in Welle 2 parallel laufen.
        assert_eq!(plan.wellen.len(), 2);
        assert_eq!(plan.wellen[0].tickets, ["T1"]);
        assert!(!plan.wellen[0].parallel);
        assert_eq!(plan.wellen[1].tickets, ["T2", "T3"]);
        assert!(plan.wellen[1].parallel);

        // Auch wenn T1 niedrigere Prioritaet hat, darf es nicht mit T2/T3 zusammenfallen.
        let plan2 = wellen_planen(&[
            ticket("T1", 5, &[], &[]),
            ticket("T2", 1, &[], &["src/a"]),
            ticket("T3", 2, &[], &["src/b"]),
        ])
        .unwrap();
        assert_eq!(plan2.wellen.len(), 2);
        assert_eq!(plan2.wellen[0].tickets, ["T2", "T3"]);
        assert!(plan2.wellen[0].parallel);
        assert_eq!(plan2.wellen[1].tickets, ["T1"]);
        assert!(!plan2.wellen[1].parallel);
    }

    #[test]
    fn deterministische_sortierung_unabhaengig_von_eingabereihenfolge() {
        let a = wellen_planen(&[
            ticket("T3", 2, &[], &["src/c"]),
            ticket("T1", 2, &[], &["src/a"]),
            ticket("T2", 1, &[], &["src/b"]),
        ])
        .unwrap();
        let b = wellen_planen(&[
            ticket("T2", 1, &[], &["src/b"]),
            ticket("T1", 2, &[], &["src/a"]),
            ticket("T3", 2, &[], &["src/c"]),
        ])
        .unwrap();
        assert_eq!(a, b);
        // Prio 1 (T2) vor Prio 2 (T1 vor T3 nach ID).
        assert_eq!(a.wellen[0].tickets, ["T2", "T1", "T3"]);
    }

    #[test]
    fn ticket_serde_unterstuetzt_depends_on_alias_und_default() {
        let mit_depends: Ticket = serde_json::from_str(
            r#"{"id":"T2","titel":"B","prioritaet":2,"depends_on":["T1"],"write_paths":["src/b"]}"#,
        )
        .unwrap();
        assert_eq!(mit_depends.depends_on(), ["T1"]);

        let ohne_deps: Ticket =
            serde_json::from_str(r#"{"id":"T1","titel":"A","prioritaet":1}"#).unwrap();
        assert!(ohne_deps.depends_on().is_empty());
        assert!(ohne_deps.write_paths.is_empty());
    }

    #[test]
    fn wellen_zustand_persistenz_0600_geheimnisfilter_und_symlink_schutz() {
        let daten = tempfile::tempdir().unwrap();
        let run = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let plan = Plan {
            json: serde_json::json!({}),
            plan_sha256: "0".repeat(64),
            tickets: vec![
                ticket("T1", 1, &[], &["src/a"]),
                ticket("T2", 1, &[], &["src/b"]),
            ],
        };
        let wp = plan_wellen(&plan).unwrap();
        let mut z = WellenZustand::neu(&plan, &wp, "parallel_worktrees");
        assert_eq!(z.total_waves, 1);
        assert_eq!(z.total_tickets, 2);
        assert_eq!(z.completed_tickets, 0);

        z.setze_welle(1, TicketWellenStatus::Running);
        z.setze_ticket(
            1,
            "T1",
            TicketWellenStatus::Merged,
            Some("run_11111111111111111111111111111111".into()),
            Some("kalnor/wave-1-t1-abcd".into()),
            Some("detail mit sk-1234567890abcdef1234567890".into()),
        );
        z.setze_ticket(
            1,
            "T2",
            TicketWellenStatus::Merged,
            Some("run_22222222222222222222222222222222".into()),
            Some("kalnor/wave-1-t2-ef01".into()),
            None,
        );
        z.setze_welle(1, TicketWellenStatus::Done);
        assert_eq!(z.completed_waves, 1);
        assert_eq!(z.completed_tickets, 2);

        let pfad = wellen_zustand_schreiben(daten.path(), run, &z).unwrap();
        let mode = fs::metadata(&pfad).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let text = fs::read_to_string(&pfad).unwrap();
        assert!(!text.contains("sk-1234567890"), "{text}");
        assert!(text.contains("[geschwärzt:"), "{text}");

        let gelesen = wellen_zustand_lesen(daten.path(), run).unwrap().unwrap();
        assert_eq!(gelesen.completed_waves, 1);
        assert_eq!(gelesen.completed_tickets, 2);
        assert_eq!(
            gelesen.waves[0].tickets[0].status,
            TicketWellenStatus::Merged
        );

        // Symlink wird abgewiesen.
        fs::remove_file(&pfad).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", &pfad).unwrap();
        assert!(wellen_zustand_lesen(daten.path(), run).is_err());
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn temp_git_repo() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let w = fs::canonicalize(t.path()).unwrap();
        let repo = w.join("repo");
        let daten = w.join("daten");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(&daten).unwrap();
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        fs::write(repo.join("src/shared.rs"), "pub fn init() {}\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);
        (t, repo, daten)
    }

    #[test]
    fn parallele_worktree_branches_mergen_deterministisch_und_konflikt_raeumt_sauber_auf() {
        let (_t, repo, daten) = temp_git_repo();
        let wc =
            Arbeitskopie::anlegen(&daten, "wc_11111111111111111111111111111111", &repo).unwrap();
        let basis_hash_vorher = kalnor_workcopy::basis_baum_sha256(&repo).unwrap();

        // 1) Disjunkte Aenderungen in 2 Worktrees -> sauberer deterministischer Merge in Arbeitskopie.
        {
            let mut wache = WellenWorktreeWache::neu();
            let (m_id, m_br) = temp_worktree_namen(1, "merge").unwrap();
            let merge_wt =
                GitWorktree::anlegen(&daten, &m_id, &repo, Some(&m_br), "run_a").unwrap();
            let base_commit = wellen_basis_vorbereiten(merge_wt.baum(), None, 1).unwrap();

            let (id1, br1) = temp_worktree_namen(1, "T1").unwrap();
            let wt1 =
                GitWorktree::anlegen_ab(&daten, &id1, &repo, Some(&br1), "run_a", &base_commit)
                    .unwrap();
            let (id2, br2) = temp_worktree_namen(1, "T2").unwrap();
            let wt2 =
                GitWorktree::anlegen_ab(&daten, &id2, &repo, Some(&br2), "run_a", &base_commit)
                    .unwrap();

            fs::write(wt1.baum().join("src/a.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();
            fs::write(wt2.baum().join("src/b.rs"), "pub fn b() -> i32 { 2 }\n").unwrap();
            assert!(ticket_worktree_committen(&wt1, "T1").unwrap());
            assert!(ticket_worktree_committen(&wt2, "T2").unwrap());
            assert_eq!(
                ticket_worktree_pfade_pruefen(&wt1, &base_commit, &["src/a.rs".into()]).unwrap(),
                ["src/a.rs"]
            );
            assert_eq!(
                ticket_worktree_pfade_pruefen(&wt2, &base_commit, &["src/b.rs".into()]).unwrap(),
                ["src/b.rs"]
            );

            let gemergt = wellen_branches_in_arbeitskopie_mergen(
                &merge_wt,
                &base_commit,
                &[
                    ("T1".into(), wt1.branch().to_owned()),
                    ("T2".into(), wt2.branch().to_owned()),
                ],
                &["src/a.rs".into(), "src/b.rs".into()],
                &wc,
            )
            .unwrap();
            assert_eq!(gemergt, ["src/a.rs", "src/b.rs"]);

            wache.registriere_worktree(merge_wt);
            wache.registriere_worktree(wt1);
            wache.registriere_worktree(wt2);
        }

        // Basis-Repo bleibt unberuehrt, Arbeitskopie enthaelt beide Dateien, alle Temp-Branches weg.
        assert_eq!(
            kalnor_workcopy::basis_baum_sha256(&repo).unwrap(),
            basis_hash_vorher
        );
        assert!(!repo.join("src/a.rs").exists());
        assert_eq!(
            fs::read_to_string(wc.oben().join("src/a.rs")).unwrap(),
            "pub fn a() -> i32 { 1 }\n"
        );
        assert_eq!(
            fs::read_to_string(wc.oben().join("src/b.rs")).unwrap(),
            "pub fn b() -> i32 { 2 }\n"
        );
        let branches = git(&repo, &["branch", "--list", "kalnor/*"]);
        assert!(branches.is_empty(), "Temp-Branches geblieben: {branches}");

        // 2) Konflikt zwischen 2 Branches -> WellenFehler::Konflikt + 100% Cleanup!
        let wc2 =
            Arbeitskopie::anlegen(&daten, "wc_22222222222222222222222222222222", &repo).unwrap();
        let konflikt = {
            let mut wache = WellenWorktreeWache::neu();
            let (m_id, m_br) = temp_worktree_namen(2, "merge").unwrap();
            let merge_wt =
                GitWorktree::anlegen(&daten, &m_id, &repo, Some(&m_br), "run_b").unwrap();
            let base_commit = wellen_basis_vorbereiten(merge_wt.baum(), None, 2).unwrap();

            let (id1, br1) = temp_worktree_namen(2, "T1").unwrap();
            let wt1 =
                GitWorktree::anlegen_ab(&daten, &id1, &repo, Some(&br1), "run_b", &base_commit)
                    .unwrap();
            let (id2, br2) = temp_worktree_namen(2, "T2").unwrap();
            let wt2 =
                GitWorktree::anlegen_ab(&daten, &id2, &repo, Some(&br2), "run_b", &base_commit)
                    .unwrap();

            fs::write(wt1.baum().join("src/shared.rs"), "pub fn init() { 1 }\n").unwrap();
            fs::write(wt2.baum().join("src/shared.rs"), "pub fn init() { 2 }\n").unwrap();
            ticket_worktree_committen(&wt1, "T1").unwrap();
            ticket_worktree_committen(&wt2, "T2").unwrap();

            let res = wellen_branches_in_arbeitskopie_mergen(
                &merge_wt,
                &base_commit,
                &[
                    ("T1".into(), wt1.branch().to_owned()),
                    ("T2".into(), wt2.branch().to_owned()),
                ],
                &["src/shared.rs".into()],
                &wc2,
            );
            wache.registriere_worktree(merge_wt);
            wache.registriere_worktree(wt1);
            wache.registriere_worktree(wt2);
            res
        };
        assert!(
            matches!(konflikt, Err(WellenFehler::Konflikt { ref ticket, .. }) if ticket == "T2")
        );
        assert!(!wc2.oben().join("src/shared.rs").exists());
        let branches_nach = git(&repo, &["branch", "--list", "kalnor/*"]);
        assert!(
            branches_nach.is_empty(),
            "Temp-Branches nach Konflikt geblieben: {branches_nach}"
        );
    }
}
