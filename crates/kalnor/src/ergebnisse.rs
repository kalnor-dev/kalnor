//! Ergebnisse einer Unterhaltung: welche Dateien sind entstanden, wo liegen sie
//! und was ist mit ihnen geschehen.
//!
//! Eine Kernfunktion fuer CLI (`files`, `export`, `open`) und Arbeitsflaeche
//! (`/api/runs/{id}/results...`). Quellen der Liste, in dieser Rangfolge:
//!
//! 1. die offenen Aenderungen der Arbeitskopie (Ist-Stand, Zustand `open`),
//! 2. `changes_applied`/`changes_discarded` mit Dateiliste (ab contract 0.17.0),
//! 3. Werkzeugaufrufe `write_file`/`replace_file` (auch die deutschen Altnamen),
//!    claude `Write`/`Edit`/`MultiEdit`/`NotebookEdit` und codex `file_change`.
//!    Ohne Dateiliste an `changes_applied`/`changes_discarded` (Altbestand)
//!    gelten die davor beruehrten Dateien als uebernommen bzw. verworfen.
//!
//! Alle Dateizugriffe laufen ueber die deskriptorbasierten Helfer der
//! Bibliothek `kalnor-workcopy` (keine Symlinks, kein Ausbruch).

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protocol::{Ereignis, Payload, RunId};
use kalnor_workcopy::{
    Arbeitskopie, ArbeitskopieFehler, Art, LeseErgebnis, arbeitskopie_id_gueltig,
    ordner_datei_groesse, ordner_lies_datei,
};
use serde::Serialize;
use serde_json::Value;

/// Hoechstzahl der Dateien, die ein Ledger-Ereignis nennt.
pub const MAX_EREIGNIS_DATEIEN: usize = 1000;
/// Hoechstmenge Antworttext, die ausgewertet wird (8 MiB).
pub const MAX_ANTWORT: usize = 8 * 1024 * 1024;
/// Hoechstzahl Codebloecke je Auswertung.
pub const MAX_BLOECKE: usize = 500;
/// Groesste einzelne Datei fuer Download und ZIP (50 MiB).
pub const MAX_DATEI: u64 = 50 * 1024 * 1024;
/// Gesamtgroesse eines ZIP (200 MiB).
pub const MAX_ZIP: u64 = 200 * 1024 * 1024;

/// Fehler der Ergebnisfunktionen.
#[derive(Debug)]
pub enum ErgebnisFehler {
    /// Lauf nicht im Ledger.
    Unbekannt,
    /// Lauf hat kein brauchbares Arbeitsverzeichnis o. ae.
    Ungueltig(String),
    /// Datei nicht in der Ergebnisliste oder nicht lesbar.
    NichtGefunden,
    /// Groessengrenze ueberschritten.
    ZuGross(String),
    /// Sonstiger Fehler (Ledger, Dateisystem, Prozess).
    Intern(String),
}

impl fmt::Display for ErgebnisFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unbekannt => write!(f, "Lauf unbekannt"),
            Self::Ungueltig(grund) | Self::ZuGross(grund) | Self::Intern(grund) => {
                write!(f, "{grund}")
            }
            Self::NichtGefunden => write!(f, "Datei nicht gefunden"),
        }
    }
}

impl std::error::Error for ErgebnisFehler {}

/// Darf der Pfad als ZIP-Name verwendet werden? Abgelehnt: leer, absolut,
/// Backslash, Laufwerkspraefix, Steuerzeichen und `.`/`..`/leere Komponenten.
#[must_use]
pub fn zip_name_gueltig(name: &str) -> bool {
    let b = name.as_bytes();
    let laufwerk = b.first().is_some_and(u8::is_ascii_alphabetic) && b.get(1) == Some(&b':');
    if name.is_empty() || name.len() > 512 || laufwerk {
        return false;
    }
    !name.starts_with('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
        && name.split('/').all(|k| !matches!(k, "" | "." | ".."))
}

fn intern(fehler: impl fmt::Display) -> ErgebnisFehler {
    ErgebnisFehler::Intern(fehler.to_string())
}

/// Prueft ein `cwd` aus dem Ledger und liefert den kanonischen Pfad.
pub type CwdPruefer<'a> = &'a dyn Fn(&str) -> Result<PathBuf, String>;

/// Eine Ergebnisdatei.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErgebnisDatei {
    /// Pfad relativ zum Projektordner (`/` als Trenner).
    pub path: String,
    /// Absoluter Pfad im Projektordner (dort liegt die Datei nach `apply`).
    pub abs_path: String,
    /// Groesse in Bytes (0 bei geloeschten).
    pub size: u64,
    /// `new`, `changed` oder `deleted`.
    pub kind: String,
    /// `open` (in der Arbeitskopie), `applied`, `discarded` oder `unknown`
    /// (beruehrt, aber weder offen noch ein Ereignis zur Uebernahme).
    pub state: String,
    /// Die Datei liegt jetzt im Projektordner.
    pub in_project: bool,
    /// Inhalt kann gelesen werden (Download, Vorschau, ZIP).
    pub downloadable: bool,
    /// Herkunft: `working_copy`, `ledger` oder `tool_call`.
    pub source: String,
    /// Lauf, der die Datei zuletzt beruehrt hat.
    pub run_id: String,
}

/// Ergebnis der Kernfunktion.
#[derive(Debug, Clone, Serialize)]
pub struct ErgebnisListe {
    /// Lauf-ID, für die die Ergebnisliste erzeugt wurde.
    pub run_id: String,
    /// Projektordner (absolut).
    pub base: String,
    /// Es gibt eine Arbeitskopie zur Unterhaltung.
    pub working_copy: bool,
    /// Anzahl der Dateien im Zustand `open`.
    pub open: usize,
    /// Enthaltene Ergebnisdateien mit Status- und Download-Metadaten.
    pub files: Vec<ErgebnisDatei>,
}

struct Kontext {
    ids: Vec<RunId>,
    session: Option<String>,
    basis: PathBuf,
}

fn lauf_start(ereignisse: &[Ereignis]) -> Option<&kalnor_protocol::ereignis::LaufGestartet> {
    ereignisse.iter().find_map(|e| match &e.payload {
        Payload::RunStarted(gestartet) => Some(gestartet),
        _ => None,
    })
}

fn kontext(
    ledger: &SqliteLedger,
    run_id: &RunId,
    pruefer: CwdPruefer<'_>,
) -> Result<Kontext, ErgebnisFehler> {
    ledger
        .zustand(run_id)
        .map_err(|_| ErgebnisFehler::Unbekannt)?;
    let ereignisse = ledger.ereignisse(run_id).map_err(intern)?;
    let gestartet = lauf_start(&ereignisse)
        .ok_or_else(|| ErgebnisFehler::Ungueltig("Lauf hat kein run_started".to_owned()))?;
    let cwd = gestartet.cwd.bekannt().ok_or_else(|| {
        ErgebnisFehler::Ungueltig("Lauf hat kein bekanntes Arbeitsverzeichnis".to_owned())
    })?;
    let basis = pruefer(cwd).map_err(ErgebnisFehler::Ungueltig)?;
    let session = gestartet
        .arbeitskopie_schluessel()
        .filter(|s| arbeitskopie_id_gueltig(s))
        .map(str::to_owned);
    let erster_ts = |e: &[Ereignis]| e.first().map(|e| e.ts.clone()).unwrap_or_default();
    let mut gefunden = vec![(erster_ts(&ereignisse), run_id.clone())];
    if let Some(session) = &session {
        for lauf in ledger.lauf_ids().map_err(intern)? {
            if &lauf == run_id {
                continue;
            }
            let andere = ledger.ereignisse(&lauf).map_err(intern)?;
            let gleiche = lauf_start(&andere)
                .and_then(|g| g.arbeitskopie_schluessel())
                .is_some_and(|s| s == session);
            if gleiche {
                gefunden.push((erster_ts(&andere), lauf));
            }
        }
    }
    // Aelteste zuerst; der letzte Lauf ist der juengste der Unterhaltung.
    gefunden.sort();
    let ids = gefunden.into_iter().map(|(_, id)| id).collect();
    Ok(Kontext {
        ids,
        session,
        basis,
    })
}

/// Zustand und Art einer Datei waehrend der Auswertung.
#[derive(Clone)]
struct Eintrag {
    kind: &'static str,
    size: u64,
    state: &'static str,
    source: &'static str,
    run_id: String,
}

fn kind_name(art: &str) -> &'static str {
    match art {
        "new" => "new",
        "deleted" => "deleted",
        _ => "changed",
    }
}

/// Normalisiert einen Pfad aus einem Werkzeugaufruf auf einen Pfad relativ zum
/// Projektordner; `None` fuer alles ausserhalb, mit `..` oder in `.git`.
fn relativ_zu(basis: &Path, roh: &str) -> Option<String> {
    if roh.is_empty() || roh.contains('\0') {
        return None;
    }
    let pfad = Path::new(roh);
    let rel = if pfad.is_absolute() {
        pfad.strip_prefix(basis).ok()?.to_path_buf()
    } else {
        pfad.to_path_buf()
    };
    let mut teile = Vec::new();
    for komponente in rel.components() {
        match komponente {
            std::path::Component::Normal(name) => {
                let name = name.to_str()?;
                if name == ".git" {
                    return None;
                }
                teile.push(name.to_owned());
            }
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    if teile.is_empty() {
        None
    } else {
        Some(teile.join("/"))
    }
}

/// Dateien, die ein Werkzeugaufruf beruehrt: `(roher Pfad, kind)`.
fn werkzeug_dateien(name: &str, eingabe: &Value) -> Vec<(String, &'static str)> {
    let text = |schluessel: &[&str]| -> Option<String> {
        schluessel
            .iter()
            .find_map(|k| eingabe.get(*k).and_then(Value::as_str))
            .map(str::to_owned)
    };
    match name {
        "write_file" | "write_to_file" | "datei_schreiben" | "Write" => {
            text(&["path", "pfad", "file_path", "Path", "TargetFile"])
                .map(|p| vec![(p, "new")])
                .unwrap_or_default()
        }
        "replace_file"
        | "datei_ersetzen"
        | "edit_file"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "Edit"
        | "MultiEdit"
        | "NotebookEdit" => text(&[
            "path",
            "pfad",
            "file_path",
            "notebook_path",
            "Path",
            "TargetFile",
        ])
        .map(|p| vec![(p, "changed")])
        .unwrap_or_default(),
        "file_change" => eingabe
            .get("changes")
            .and_then(Value::as_array)
            .map(|aenderungen| {
                aenderungen
                    .iter()
                    .filter_map(|a| {
                        let pfad = a.get("path")?.as_str()?.to_owned();
                        let kind = match a.get("kind").and_then(Value::as_str) {
                            Some("add") => "new",
                            Some("delete") => "deleted",
                            _ => "changed",
                        };
                        Some((pfad, kind))
                    })
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Wendet die Ledger-Ereignisse der Unterhaltung in zeitlicher Reihenfolge an.
fn aus_ledger(
    ledger: &SqliteLedger,
    ids: &[RunId],
    basis: &Path,
) -> Result<BTreeMap<String, Eintrag>, ErgebnisFehler> {
    let mut alle: Vec<(String, usize, Ereignis)> = Vec::new();
    for (lauf_index, id) in ids.iter().enumerate() {
        for ereignis in ledger.ereignisse(id).map_err(intern)? {
            alle.push((ereignis.ts.clone(), lauf_index, ereignis));
        }
    }
    alle.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.cmp(&b.1))
            .then(a.2.seq.cmp(&b.2.seq))
    });
    let mut karte: BTreeMap<String, Eintrag> = BTreeMap::new();
    for (_, _, ereignis) in &alle {
        let lauf = ereignis.run_id.clone();
        match &ereignis.payload {
            Payload::ToolCall(aufruf) => {
                for (roh, kind) in werkzeug_dateien(&aufruf.name, &aufruf.input) {
                    let Some(pfad) = relativ_zu(basis, &roh) else {
                        continue;
                    };
                    let vorher = karte.get(&pfad).map(|e| e.kind);
                    // Ein `Edit` nach `Write` desselben Laufs macht aus einer neuen Datei keine geaenderte.
                    let kind = match (vorher, kind) {
                        (Some("new"), "changed") => "new",
                        _ => kind,
                    };
                    karte.insert(
                        pfad,
                        Eintrag {
                            kind,
                            size: 0,
                            state: "unknown",
                            source: "tool_call",
                            run_id: lauf.clone(),
                        },
                    );
                }
            }
            Payload::ChangesApplied(angewandt) => {
                zustand_setzen(&mut karte, angewandt.entries.as_deref(), "applied", &lauf);
            }
            Payload::ChangesDiscarded(verworfen) => {
                zustand_setzen(&mut karte, verworfen.entries.as_deref(), "discarded", &lauf);
            }
            _ => {}
        }
    }
    Ok(karte)
}

/// Mit Dateiliste: genau diese Dateien. Ohne (Altbestand): alle Dateien, die
/// noch `unknown` sind (also seit dem letzten Ereignis dieser Art beruehrt).
fn zustand_setzen(
    karte: &mut BTreeMap<String, Eintrag>,
    liste: Option<&[kalnor_protocol::DateiEintrag]>,
    zustand: &'static str,
    lauf: &str,
) {
    if let Some(liste) = liste {
        for datei in liste {
            let eintrag = karte.entry(datei.path.clone()).or_insert_with(|| Eintrag {
                kind: "changed",
                size: 0,
                state: "unknown",
                source: "ledger",
                run_id: lauf.to_owned(),
            });
            eintrag.kind = kind_name(&datei.kind);
            eintrag.size = datei.size;
            eintrag.state = zustand;
            eintrag.source = "ledger";
            eintrag.run_id = lauf.to_owned();
        }
    } else {
        for eintrag in karte.values_mut().filter(|e| e.state == "unknown") {
            eintrag.state = zustand;
        }
    }
}

fn groesse_im_ordner(basis: &Path, relativ: &str) -> Option<u64> {
    ordner_datei_groesse(basis, Path::new(relativ))
        .ok()
        .flatten()
}

fn arbeitskopie(daten: &Path, kontext: &Kontext) -> Result<Option<Arbeitskopie>, ErgebnisFehler> {
    let Some(session) = &kontext.session else {
        return Ok(None);
    };
    match Arbeitskopie::oeffnen(daten, session, &kontext.basis) {
        Ok(ak) => Ok(Some(ak)),
        Err(ArbeitskopieFehler::Fehlt(_)) => Ok(None),
        Err(fehler) => Err(intern(fehler)),
    }
}

/// Die Ergebnisse der Unterhaltung, zu der `run_id` gehoert.
///
/// # Errors
///
/// Gibt [`ErgebnisFehler`] zurück, wenn Laufkontext, Ledger oder Arbeitskopie nicht
/// geladen werden können.
pub fn liste(
    ledger: &SqliteLedger,
    daten: &Path,
    run_id: &RunId,
    pruefer: CwdPruefer<'_>,
) -> Result<ErgebnisListe, ErgebnisFehler> {
    let kontext = kontext(ledger, run_id, pruefer)?;
    let mut karte = aus_ledger(ledger, &kontext.ids, &kontext.basis)?;
    let letzter = kontext
        .ids
        .last()
        .map_or_else(|| run_id.as_str().to_owned(), |id| id.as_str().to_owned());
    let ak = arbeitskopie(daten, &kontext)?;
    if let Some(ak) = &ak {
        let aenderungen = ak.aenderungen().map_err(intern)?;
        for e in aenderungen
            .eintraege
            .iter()
            .filter(|e| !e.ignoriert && e.typ == kalnor_workcopy::Typ::Datei)
        {
            let kind = match e.art {
                Art::Neu => "new",
                Art::Geaendert => "changed",
                Art::Geloescht => "deleted",
            };
            let lauf = karte
                .get(&e.pfad)
                .map_or_else(|| letzter.clone(), |alt| alt.run_id.clone());
            karte.insert(
                e.pfad.clone(),
                Eintrag {
                    kind,
                    size: e.groesse,
                    state: "open",
                    source: "working_copy",
                    run_id: lauf,
                },
            );
        }
    }
    let mut dateien = Vec::new();
    for (pfad, eintrag) in karte {
        let in_project = groesse_im_ordner(&kontext.basis, &pfad);
        let (size, downloadable) = match eintrag.state {
            "open" => {
                let lesbar = eintrag.kind != "deleted"
                    && ak.as_ref().is_some_and(|ak| {
                        matches!(ak.datei_groesse(Path::new(&pfad)), Ok(Some(_)))
                    });
                (eintrag.size, lesbar)
            }
            "discarded" => (eintrag.size, false),
            _ => {
                let groesse = in_project.unwrap_or(eintrag.size);
                (
                    if eintrag.kind == "deleted" {
                        0
                    } else {
                        groesse
                    },
                    in_project.is_some() && eintrag.kind != "deleted",
                )
            }
        };
        // Namen, die in einem ZIP gefaehrlich waeren, sind nie lesbar/exportierbar.
        let downloadable = downloadable && zip_name_gueltig(&pfad);
        dateien.push(ErgebnisDatei {
            abs_path: kontext.basis.join(&pfad).display().to_string(),
            path: pfad,
            size,
            kind: eintrag.kind.to_owned(),
            state: eintrag.state.to_owned(),
            in_project: in_project.is_some(),
            downloadable,
            source: eintrag.source.to_owned(),
            run_id: eintrag.run_id,
        });
    }
    Ok(ErgebnisListe {
        run_id: run_id.as_str().to_owned(),
        base: kontext.basis.display().to_string(),
        working_copy: ak.is_some(),
        open: dateien.iter().filter(|d| d.state == "open").count(),
        files: dateien,
    })
}

/// Inhalt einer Ergebnisdatei. Nur Dateien der Ergebnisliste sind lesbar; der
/// Pfad wird nie zusammengesetzt, sondern deskriptorbasiert aufgeloest.
///
/// # Errors
///
/// Gibt [`ErgebnisFehler`] zurück, wenn die Datei nicht in der Ergebnisliste liegt,
/// nicht herunterladbar ist, zu groß ist oder nicht gelesen werden kann.
pub fn datei_lesen(
    ledger: &SqliteLedger,
    daten: &Path,
    run_id: &RunId,
    pruefer: CwdPruefer<'_>,
    relativ: &str,
) -> Result<Vec<u8>, ErgebnisFehler> {
    let kontext = kontext(ledger, run_id, pruefer)?;
    let liste = liste(ledger, daten, run_id, pruefer)?;
    let datei = liste
        .files
        .iter()
        .find(|d| d.path == relativ && d.downloadable)
        .ok_or(ErgebnisFehler::NichtGefunden)?;
    inhalt(daten, &kontext, datei, MAX_DATEI)
}

fn inhalt(
    daten: &Path,
    kontext: &Kontext,
    datei: &ErgebnisDatei,
    max: u64,
) -> Result<Vec<u8>, ErgebnisFehler> {
    let pfad = Path::new(&datei.path);
    let ergebnis = if datei.state == "open" {
        let ak = arbeitskopie(daten, kontext)?.ok_or(ErgebnisFehler::NichtGefunden)?;
        ak.lies_datei(pfad, max).map_err(intern)?
    } else {
        ordner_lies_datei(&kontext.basis, pfad, max).map_err(intern)?
    };
    match ergebnis {
        LeseErgebnis::Gefunden(bytes) => Ok(bytes),
        LeseErgebnis::ZuGross => Err(ErgebnisFehler::ZuGross(format!(
            "{} ist größer als {} MiB",
            datei.path,
            max / (1024 * 1024)
        ))),
        _ => Err(ErgebnisFehler::NichtGefunden),
    }
}

/// Alle lesbaren Ergebnisdateien als ZIP (Methode stored, ohne Kompression).
///
/// # Errors
///
/// Gibt [`ErgebnisFehler`] zurück, wenn keine lesbaren Dateien vorliegen, das
/// Größenlimit überschritten wird oder eine Datei nicht gelesen werden kann.
pub fn zip_bauen(
    ledger: &SqliteLedger,
    daten: &Path,
    run_id: &RunId,
    pruefer: CwdPruefer<'_>,
) -> Result<Vec<u8>, ErgebnisFehler> {
    let kontext = kontext(ledger, run_id, pruefer)?;
    let liste = liste(ledger, daten, run_id, pruefer)?;
    let lesbar: Vec<&ErgebnisDatei> = liste.files.iter().filter(|d| d.downloadable).collect();
    if lesbar.is_empty() {
        return Err(ErgebnisFehler::NichtGefunden);
    }
    let summe: u64 = lesbar.iter().map(|d| d.size).sum();
    if summe > MAX_ZIP {
        return Err(ErgebnisFehler::ZuGross(format!(
            "Die Ergebnisse sind zusammen größer als {} MiB",
            MAX_ZIP / (1024 * 1024)
        )));
    }
    let mut zip = ZipSchreiber::neu();
    let mut gesamt = 0_u64;
    for datei in lesbar {
        let bytes = inhalt(daten, &kontext, datei, MAX_DATEI)?;
        gesamt += bytes.len() as u64;
        if gesamt > MAX_ZIP {
            return Err(ErgebnisFehler::ZuGross(format!(
                "Die Ergebnisse sind zusammen größer als {} MiB",
                MAX_ZIP / (1024 * 1024)
            )));
        }
        zip.datei(&datei.path, &bytes)?;
    }
    zip.fertig()
}

/// Anzahl verschiedener Dateien, die ein Lauf laut Ereignissen beruehrt hat
/// (Werkzeugaufrufe und Dateilisten von `changes_applied`); ohne Dateizugriff.
#[must_use]
pub fn beruehrte_dateien(ereignisse: &[Ereignis], basis: &Path) -> usize {
    let mut pfade = std::collections::BTreeSet::new();
    for ereignis in ereignisse {
        match &ereignis.payload {
            Payload::ToolCall(aufruf) => {
                for (roh, _) in werkzeug_dateien(&aufruf.name, &aufruf.input) {
                    if let Some(pfad) = relativ_zu(basis, &roh) {
                        pfade.insert(pfad);
                    }
                }
            }
            Payload::ChangesApplied(angewandt) => {
                for datei in angewandt.entries.iter().flatten() {
                    pfade.insert(datei.path.clone());
                }
            }
            _ => {}
        }
    }
    pfade.len()
}

// ---------- Antwort sichern ----------

/// Text eines Laufs: alle `assistant_text`, durch Leerzeilen getrennt.
fn antwort_texte(
    ledger: &SqliteLedger,
    run_id: &RunId,
    rohtext_erlaubt: bool,
) -> Result<Vec<(u64, String)>, ErgebnisFehler> {
    ledger
        .zustand(run_id)
        .map_err(|_| ErgebnisFehler::Unbekannt)?;
    let mut summe = 0_usize;
    let mut aus = Vec::new();
    let ereignisse = if rohtext_erlaubt {
        ledger.ereignisse(run_id)
    } else {
        ledger.ereignisse_gefiltert(run_id)
    };
    for e in ereignisse.map_err(intern)? {
        if let Payload::AssistantText(text) = e.payload
            && !text.text.trim().is_empty()
        {
            summe += text.text.len();
            if summe > MAX_ANTWORT {
                return Err(ErgebnisFehler::ZuGross(format!(
                    "Die Antwort ist größer als {} MiB",
                    MAX_ANTWORT / (1024 * 1024)
                )));
            }
            aus.push((e.seq, text.text));
        }
    }
    Ok(aus)
}

/// Die Antwort eines Laufs als Markdown-Text; `NichtGefunden`, wenn es keine gibt.
///
/// # Errors
///
/// Gibt [`ErgebnisFehler`] zurück, wenn Lauf oder Antwort fehlen, ein Lesefehler
/// auftritt oder das Größenlimit überschritten wird.
pub fn antwort_markdown(ledger: &SqliteLedger, run_id: &RunId) -> Result<String, ErgebnisFehler> {
    antwort_markdown_mit_sicht(ledger, run_id, true)
}

/// Der Web-Download verwendet die gefilterte Sicht, damit auch fruehere
/// Schwaerzungen bei geaenderten Filterregeln erhalten bleiben.
///
/// # Errors
/// Bei fehlendem Lauf, fehlender Antwort, Lesefehler oder ueberschrittenem Limit.
pub(crate) fn antwort_markdown_mit_sicht(
    ledger: &SqliteLedger,
    run_id: &RunId,
    rohtext_erlaubt: bool,
) -> Result<String, ErgebnisFehler> {
    let texte = antwort_texte(ledger, run_id, rohtext_erlaubt)?;
    if texte.is_empty() {
        return Err(ErgebnisFehler::NichtGefunden);
    }
    let mut aus = texte
        .iter()
        .map(|(_, text)| text.trim_end())
        .collect::<Vec<_>>()
        .join("\n\n");
    aus.push('\n');
    Ok(aus)
}

/// Gesamtes Gespraech (chronologische Kette von Laeufen) als Markdown-Text.
/// Bewahrt bereits gespeicherte Schwaerzungen auch bei geaenderten Filtern.
/// Exportiert wie die Detailansicht nur die Nutzereingabe ohne Anhaenge,
/// Projekt- und Notizbloecke oder erneut eingebettete Gespraechsabschnitte.
///
/// # Errors
///
/// Gibt [`ErgebnisFehler`] zurück, wenn die Kette leer ist, eine Lauf-ID ungültig ist
/// oder fehlt, ein Ledger-Fehler auftritt oder das Größenlimit überschritten wird.
pub fn konversation_markdown(
    ledger: &SqliteLedger,
    kette_ids: &[String],
) -> Result<String, ErgebnisFehler> {
    const MAX_EXPORT: usize = MAX_ANTWORT * 4;
    if kette_ids.is_empty() {
        return Err(ErgebnisFehler::NichtGefunden);
    }
    let mut abschnitte = Vec::with_capacity(kette_ids.len());
    let mut gesamt = 0usize;
    for (idx, id) in kette_ids.iter().enumerate() {
        let run_id = RunId::parse(id)
            .map_err(|_| ErgebnisFehler::Ungueltig(format!("ungueltige Lauf-ID: {id}")))?;
        if ledger.zustand(&run_id).is_err() {
            return Err(ErgebnisFehler::NichtGefunden);
        }
        let ereignisse = ledger.ereignisse_gefiltert(&run_id).map_err(intern)?;
        let auftrag = ereignisse.iter().find_map(|e| match &e.payload {
            Payload::TaskSubmitted(a) => Some(crate::web::verlaufsauftrag(&a.prompt).eingabe),
            _ => None,
        });
        let (backend, modell) = ereignisse
            .iter()
            .find_map(|e| match &e.payload {
                Payload::RunStarted(s) => Some((
                    Some(s.backend.as_str()),
                    s.model.bekannt().filter(|m| !m.is_empty()),
                )),
                _ => None,
            })
            .unwrap_or((None, None));
        let zeit = ereignisse
            .first()
            .map(|e| e.ts.as_str())
            .filter(|t| !t.is_empty());
        let antworten: Vec<&str> = ereignisse
            .iter()
            .filter_map(|e| match &e.payload {
                Payload::AssistantText(t) if !t.text.trim().is_empty() => Some(t.text.trim_end()),
                _ => None,
            })
            .collect();

        let mut meta = Vec::new();
        if let Some(b) = backend {
            meta.push(b);
        }
        if let Some(m) = modell {
            meta.push(m);
        }
        if let Some(z) = zeit {
            meta.push(z);
        }
        let mut teil = String::new();
        if meta.is_empty() {
            teil.push_str(&format!("## Auftrag {}", idx + 1));
        } else {
            teil.push_str(&format!("## Auftrag {} ({})", idx + 1, meta.join(" · ")));
        }
        if let Some(prompt) = auftrag.map(str::trim_end)
            && !prompt.is_empty()
        {
            teil.push_str("\n\n### Nutzer\n\n");
            teil.push_str(prompt);
        }
        if !antworten.is_empty() {
            teil.push_str("\n\n### Antwort\n\n");
            teil.push_str(&antworten.join("\n\n"));
        }
        gesamt += teil.len();
        if gesamt > MAX_EXPORT {
            return Err(ErgebnisFehler::ZuGross(format!(
                "Der Gesprächsexport ist größer als {} MiB",
                MAX_EXPORT / (1024 * 1024)
            )));
        }
        abschnitte.push(teil);
    }
    if abschnitte.is_empty() {
        return Err(ErgebnisFehler::NichtGefunden);
    }
    let mut aus = String::from("# Unterhaltung\n\n");
    aus.push_str(&abschnitte.join("\n\n---\n\n"));
    aus.push('\n');
    Ok(aus)
}

fn markdown_codeblock(sprache: &str, inhalt: &str) -> String {
    let mut max_tilde = 0_usize;
    let mut aktuell = 0_usize;
    for byte in inhalt.bytes() {
        if byte == b'~' {
            aktuell += 1;
            if aktuell > max_tilde {
                max_tilde = aktuell;
            }
        } else {
            aktuell = 0;
        }
    }
    let zaun = "~".repeat(max_tilde.max(2) + 1);
    let text = inhalt.trim_end_matches('\n');
    format!("{zaun}{sprache}\n{text}\n{zaun}")
}

fn wert_text(wert: &kalnor_protocol::Wert<String>) -> Option<&str> {
    wert.bekannt().map(String::as_str).filter(|s| !s.is_empty())
}

fn json_kompakt(wert: &serde_json::Value) -> String {
    serde_json::to_string_pretty(wert).unwrap_or_else(|_| wert.to_string())
}

fn schliesse_laenge_pruefen(
    gesamt: &mut usize,
    neu: usize,
    max: usize,
) -> Result<(), ErgebnisFehler> {
    *gesamt = gesamt.saturating_add(neu);
    if *gesamt > max {
        return Err(ErgebnisFehler::ZuGross(format!(
            "Der erweiterte Gesprächsexport ist größer als {} MiB",
            max / (1024 * 1024)
        )));
    }
    Ok(())
}

fn schreibe_voll_metadaten(
    teil: &mut String,
    ereignisse: &[kalnor_protocol::Ereignis],
    gestartet: Option<&kalnor_protocol::ereignis::LaufGestartet>,
    eingereicht: Option<&kalnor_protocol::ereignis::AuftragEingereicht>,
    beendet: Option<&kalnor_protocol::ereignis::LaufBeendet>,
) {
    let mut meta_zeilen = Vec::new();
    if let Some(a) = eingereicht
        && let Some(zugriff) = a.access
    {
        meta_zeilen.push(format!("- **Zugriff:** `{zugriff:?}`"));
    }
    if let Some(s) = gestartet {
        if let Some(cwd) = wert_text(&s.cwd) {
            meta_zeilen.push(format!("- **Arbeitsordner:** `{cwd}`"));
        }
        if let Some(sid) = wert_text(&s.session_id) {
            meta_zeilen.push(format!("- **Sitzung:** `{sid}`"));
        }
        if let Some(wc) = s.workcopy_id.as_deref().filter(|w| !w.is_empty()) {
            meta_zeilen.push(format!("- **Arbeitskopie:** `{wc}`"));
        }
        if let Some(mcp) = &s.mcp
            && !mcp.is_empty()
        {
            meta_zeilen.push(format!("- **MCP:** `{}`", mcp.join(", ")));
        }
    }
    if let Some(b) = beendet {
        let mut status_text = format!("{:?}", b.status);
        if let Some(code) = b.exit_code {
            status_text.push_str(&format!(" (exit_code: {code})"));
        }
        if let Some(sig) = b.signal.as_deref().filter(|s| !s.is_empty()) {
            status_text.push_str(&format!(" (signal: {sig})"));
        }
        meta_zeilen.push(format!("- **Abschluss:** {status_text}"));
        if let Some(f) = &b.failure {
            let meldung = crate::fehlermeldung::meldung_jetzt(f);
            meta_zeilen.push(format!(
                "- **Fehlerursache:** {meldung} (`{:?}` · `{}`)",
                f.class, f.provider
            ));
        }
    }

    let mut in_tok = 0_u64;
    let mut out_tok = 0_u64;
    let mut cache_tok = 0_u64;
    let mut cost_micro = 0_u64;
    for e in ereignisse {
        if let Payload::Usage(u) = &e.payload {
            in_tok = in_tok.saturating_add(u.input_tokens.bekannt().copied().unwrap_or(0));
            out_tok = out_tok.saturating_add(u.output_tokens.bekannt().copied().unwrap_or(0));
            cache_tok =
                cache_tok.saturating_add(u.cache_read_tokens.bekannt().copied().unwrap_or(0));
            cost_micro =
                cost_micro.saturating_add(u.cost_micro_usd.bekannt().copied().unwrap_or(0));
        }
    }
    if in_tok > 0 || out_tok > 0 || cache_tok > 0 || cost_micro > 0 {
        meta_zeilen.push(format!(
            "- **Verbrauch:** Eingabe {in_tok} (Cache {cache_tok}) · Ausgabe {out_tok} · Kosten {cost_micro} µUSD"
        ));
    }

    if !meta_zeilen.is_empty() {
        teil.push_str("### Metadaten\n\n");
        teil.push_str(&meta_zeilen.join("\n"));
        teil.push_str("\n\n");
    }
}

fn schreibe_voll_ereignis(teil: &mut String, e: &kalnor_protocol::Ereignis) {
    match &e.payload {
        Payload::TaskSubmitted(a) => {
            let auftrag = crate::web::verlaufsauftrag(&a.prompt);
            teil.push_str(&format!("#### [seq {} · {}] Nutzer\n\n", e.seq, e.ts));
            let eingabe = auftrag.eingabe.trim_end();
            if !eingabe.is_empty() {
                teil.push_str(eingabe);
                teil.push_str("\n\n");
            }
            if !auftrag.anhaenge.is_empty() {
                teil.push_str(&format!("*Anhänge:* {}\n\n", auftrag.anhaenge.join(", ")));
            }
        }
        Payload::AssistantText(t) => {
            let hinweis = if t.partial == Some(true) {
                " *(Antwort unvollständig)*"
            } else {
                ""
            };
            teil.push_str(&format!(
                "#### [seq {} · {}] Antwort{}\n\n{}\n\n",
                e.seq,
                e.ts,
                hinweis,
                t.text.trim_end()
            ));
        }
        Payload::ToolCall(tc) => {
            teil.push_str(&format!(
                "#### [seq {} · {}] Werkzeugaufruf `{}` (`{}`)\n\n{}\n\n",
                e.seq,
                e.ts,
                tc.name,
                tc.call_id,
                markdown_codeblock("json", &json_kompakt(&tc.input))
            ));
        }
        Payload::ToolResult(tr) => {
            let fehler_tag = match tr.is_error.bekannt() {
                Some(true) => " · **FEHLER**",
                Some(false) => " · OK",
                None => "",
            };
            let exit_tag = match tr.exit_code.bekannt() {
                Some(c) => format!(" · exit_code={c}"),
                None => String::new(),
            };
            teil.push_str(&format!(
                "#### [seq {} · {}] Werkzeugergebnis (`{}`{}{})\n\n{}\n\n",
                e.seq,
                e.ts,
                tr.call_id,
                fehler_tag,
                exit_tag,
                markdown_codeblock("text", &tr.output)
            ));
        }
        Payload::RunFinished(b) => {
            teil.push_str(&format!(
                "#### [seq {} · {}] Lauf beendet (`{:?}`)\n\n",
                e.seq, e.ts, b.status
            ));
            if let Some(detail) = wert_text(&b.detail) {
                teil.push_str(&format!(
                    "**Detail:**\n\n{}\n\n",
                    markdown_codeblock("text", detail)
                ));
            }
            if let Some(f) = &b.failure {
                let meldung = crate::fehlermeldung::meldung_jetzt(f);
                let raw = serde_json::to_value(f).unwrap_or(serde_json::Value::Null);
                teil.push_str(&format!(
                    "**Fehler ({meldung}):**\n\n{}\n\n",
                    markdown_codeblock("json", &json_kompakt(&raw))
                ));
            }
        }
        andere => {
            let typ = format!("{:?}", andere.typ());
            let raw = serde_json::to_value(andere).unwrap_or(serde_json::Value::Null);
            teil.push_str(&format!(
                "#### [seq {} · {}] {typ}\n\n{}\n\n",
                e.seq,
                e.ts,
                markdown_codeblock("json", &json_kompakt(&raw))
            ));
        }
    }
}

/// Vollstaendiger Export eines Gespraechs als Markdown: Nutzer, Antworten, saemtliche
/// Werkzeugaufrufe mit Ein- und Ausgaben, Fehlerursachen, Limits, Usage und Metadaten.
/// Nutzt `ereignisse_gefiltert`, damit geschwaerzte Geheimnisse nie im Klartext erscheinen.
///
/// # Errors
///
/// Gibt [`ErgebnisFehler`] zurück, wenn die Kette leer ist, eine Lauf-ID ungültig ist
/// oder fehlt, ein Ledger-Fehler auftritt oder das Größenlimit überschritten wird.
pub fn konversation_markdown_voll(
    ledger: &SqliteLedger,
    kette_ids: &[String],
) -> Result<String, ErgebnisFehler> {
    const MAX_EXPORT_VOLL: usize = 64 * 1024 * 1024;
    if kette_ids.is_empty() {
        return Err(ErgebnisFehler::NichtGefunden);
    }
    let mut abschnitte = Vec::with_capacity(kette_ids.len());
    let mut gesamt = 0usize;

    for (idx, id) in kette_ids.iter().enumerate() {
        let run_id = RunId::parse(id)
            .map_err(|_| ErgebnisFehler::Ungueltig(format!("ungueltige Lauf-ID: {id}")))?;
        if ledger.zustand(&run_id).is_err() {
            return Err(ErgebnisFehler::NichtGefunden);
        }
        let ereignisse = ledger.ereignisse_gefiltert(&run_id).map_err(intern)?;

        let gestartet = ereignisse.iter().find_map(|e| match &e.payload {
            Payload::RunStarted(s) => Some(s),
            _ => None,
        });
        let eingereicht = ereignisse.iter().find_map(|e| match &e.payload {
            Payload::TaskSubmitted(a) => Some(a),
            _ => None,
        });
        let beendet = ereignisse.iter().rev().find_map(|e| match &e.payload {
            Payload::RunFinished(b) => Some(b),
            _ => None,
        });

        let mut kopf_meta = Vec::new();
        if let Some(s) = gestartet {
            kopf_meta.push(s.backend.as_str());
            if let Some(m) = wert_text(&s.model) {
                kopf_meta.push(m);
            }
            if let Some(e) = s.effort.as_deref().filter(|v| !v.is_empty()) {
                kopf_meta.push(e);
            }
        }
        if let Some(z) = ereignisse
            .first()
            .map(|e| e.ts.as_str())
            .filter(|t| !t.is_empty())
        {
            kopf_meta.push(z);
        }

        let mut teil = String::new();
        if kopf_meta.is_empty() {
            teil.push_str(&format!(
                "## Auftrag {} — `{}`\n\n",
                idx + 1,
                run_id.as_str()
            ));
        } else {
            teil.push_str(&format!(
                "## Auftrag {} ({}) — `{}`\n\n",
                idx + 1,
                kopf_meta.join(" · "),
                run_id.as_str()
            ));
        }

        schreibe_voll_metadaten(&mut teil, &ereignisse, gestartet, eingereicht, beendet);

        // Chronologisches Vollprotokoll
        teil.push_str("### Ereignisprotokoll\n\n");
        for e in &ereignisse {
            schreibe_voll_ereignis(&mut teil, e);
        }

        schliesse_laenge_pruefen(&mut gesamt, teil.len(), MAX_EXPORT_VOLL)?;
        abschnitte.push(teil);
    }

    if abschnitte.is_empty() {
        return Err(ErgebnisFehler::NichtGefunden);
    }
    let mut aus = String::from("# Unterhaltung (Vollständiger Export)\n\n");
    aus.push_str(&abschnitte.join("\n---\n\n"));
    aus.push('\n');
    Ok(aus)
}

/// Ein Codeblock der Antwort samt Dateiname fuer den Download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodeBlock {
    /// `seq` des `assistant_text`-Ereignisses.
    pub seq: u64,
    /// Nummer des Blocks in diesem Ereignis (ab 0).
    pub index: usize,
    /// Sprach-Tag, leer wenn keiner da ist.
    pub lang: String,
    /// Dateiname (nur Name, ohne Ordner).
    pub name: String,
    /// Roher Inhalt des Codeblocks (nicht in JSON serialisiert).
    #[serde(skip)]
    pub inhalt: String,
}

/// Zerlegt einen Antworttext wie die Arbeitsflaeche: Zeilen, die mit drei
/// Backticks beginnen, trennen Text und Code; ungerade Teile sind Code.
fn zerlege(text: &str) -> Vec<(String, bool)> {
    let mut teile = vec![String::new()];
    let mut zeile_anfang = true;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if zeile_anfang && text[i..].starts_with("```") {
            teile.push(String::new());
            i += 3;
            zeile_anfang = false;
            continue;
        }
        let zeichen = text[i..].chars().next().unwrap_or('\n');
        if let Some(letzter) = teile.last_mut() {
            letzter.push(zeichen);
        }
        zeile_anfang = zeichen == '\n';
        i += zeichen.len_utf8();
    }
    teile
        .into_iter()
        .enumerate()
        .map(|(index, teil)| (teil, index % 2 == 1))
        .collect()
}

fn lang_zeichen(text: &str) -> bool {
    text.chars().count() <= 20
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '#' | '.' | '-'))
}

/// Infozeile hinter den drei Backticks: nur ein Sprach-Tag (wie in der
/// Arbeitsflaeche) oder Sprach-Tag mit Dateiname (`js:app.js`,
/// `python app.py`, `html title="a.html"`). Alles andere ist schon Code.
fn ist_infozeile(erste: &str) -> bool {
    let erste = erste.trim();
    if lang_zeichen(erste) {
        return true;
    }
    if erste.chars().count() > 80 {
        return false;
    }
    let (lang, rest) = match erste.find(|c: char| c.is_whitespace() || c == ':') {
        Some(i) => (&erste[..i], erste[i..].trim_start_matches(':').trim()),
        None => return false,
    };
    if !lang_zeichen(lang) || rest.is_empty() {
        return false;
    }
    let direkt = erste[lang.len()..].starts_with(':');
    let markiert = ["title=", "file=", "filename="]
        .iter()
        .any(|m| rest.contains(m));
    let bekannt = endung_fuer(lang) != "txt" || matches!(lang, "text" | "txt");
    (direkt || markiert || bekannt) && dateiname_im_text(rest).is_some()
}

fn endung_fuer(sprache: &str) -> &'static str {
    match sprache.to_ascii_lowercase().as_str() {
        "html" | "htm" => "html",
        "js" | "javascript" | "mjs" => "js",
        "ts" | "typescript" => "ts",
        "tsx" => "tsx",
        "jsx" => "jsx",
        "py" | "python" => "py",
        "rs" | "rust" => "rs",
        "css" => "css",
        "json" => "json",
        "sh" | "bash" | "shell" | "zsh" => "sh",
        "fish" => "fish",
        "c" => "c",
        "cpp" | "c++" | "cc" => "cpp",
        "cs" | "csharp" | "c#" => "cs",
        "go" => "go",
        "java" => "java",
        "kt" | "kotlin" => "kt",
        "md" | "markdown" => "md",
        "yaml" | "yml" => "yml",
        "toml" => "toml",
        "sql" => "sql",
        "xml" => "xml",
        "svg" => "svg",
        "dart" => "dart",
        "rb" | "ruby" => "rb",
        "php" => "php",
        "ini" => "ini",
        "csv" => "csv",
        _ => "txt",
    }
}

/// Erstes Wort, das wie ein Dateiname aussieht (`name.ext`, optional mit
/// Ordnern), aus einem Textstueck; das letzte gewinnt.
fn dateiname_im_text(text: &str) -> Option<String> {
    text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '`' | '*' | '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';' | '<' | '>' | ':' | '='
            )
    })
    .map(|wort| wort.trim_matches('.'))
    .rfind(|wort| gueltiger_dateiname(wort))
    .map(|wort| wort.rsplit('/').next().unwrap_or(wort).to_owned())
}

fn gueltiger_dateiname(wort: &str) -> bool {
    if wort.is_empty()
        || wort.len() > 80
        || wort.starts_with('/')
        || wort.contains("..")
        || wort.contains("//")
        || wort.contains("://")
        || !wort
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '/'))
    {
        return false;
    }
    let name = wort.rsplit('/').next().unwrap_or(wort);
    let Some((stamm, endung)) = name.rsplit_once('.') else {
        return false;
    };
    !stamm.is_empty()
        && (1..=8).contains(&endung.len())
        && endung.chars().all(|c| c.is_ascii_alphanumeric())
        && endung.chars().any(|c| c.is_ascii_alphabetic())
}

/// Alle Codeblocks der Antwort eines Laufs mit Dateinamen. Name: Dateiname in
/// der Infozeile des Blocks oder in der letzten Textzeile davor, sonst aus dem
/// Sprach-Tag (`index.html` fuer HTML, sonst `block-N.ext`); doppelte Namen
/// bekommen ein Suffix.
///
/// # Errors
///
/// Gibt [`ErgebnisFehler`] zurück, wenn Lauf oder Antwort fehlen, ein Lesefehler
/// auftritt oder das Größenlimit überschritten wird.
pub fn code_bloecke(
    ledger: &SqliteLedger,
    run_id: &RunId,
) -> Result<Vec<CodeBlock>, ErgebnisFehler> {
    code_bloecke_mit_sicht(ledger, run_id, true)
}

/// Bei gesperrtem Rohtext ausschliesslich die gefilterten Ledger-Ereignisse
/// lesen, auch wenn neben der Datenbank noch eine Rohkopie liegt.
///
/// # Errors
/// Wie `code_bloecke` bei fehlendem Lauf, Lesefehler oder ueberschrittenem Limit.
pub(crate) fn code_bloecke_mit_sicht(
    ledger: &SqliteLedger,
    run_id: &RunId,
    rohtext_erlaubt: bool,
) -> Result<Vec<CodeBlock>, ErgebnisFehler> {
    let mut bloecke: Vec<CodeBlock> = Vec::new();
    for (seq, text) in antwort_texte(ledger, run_id, rohtext_erlaubt)? {
        let teile = zerlege(&text);
        let mut index = 0;
        for (nr, (teil, ist_code)) in teile.iter().enumerate() {
            if !*ist_code {
                continue;
            }
            let (info, inhalt) = match teil.split_once('\n') {
                Some((erste, rest)) if ist_infozeile(erste) => {
                    (erste.trim().to_owned(), rest.to_owned())
                }
                _ => (String::new(), teil.clone()),
            };
            let lang = info
                .split(|c: char| c.is_whitespace() || c == ':')
                .next()
                .unwrap_or("")
                .to_owned();
            let davor = teile
                .get(nr.wrapping_sub(1))
                .map(|t| t.0.trim_end().lines().last().unwrap_or("").to_owned())
                .unwrap_or_default();
            let name = dateiname_im_text(&info)
                .filter(|n| n != &lang)
                .or_else(|| dateiname_im_text(&davor))
                .unwrap_or_else(|| {
                    if endung_fuer(&lang) == "html" {
                        "index.html".to_owned()
                    } else {
                        format!("block-{}.{}", bloecke.len() + 1, endung_fuer(&lang))
                    }
                });
            if bloecke.len() >= MAX_BLOECKE {
                return Err(ErgebnisFehler::ZuGross(format!(
                    "Die Antwort hat mehr als {MAX_BLOECKE} Codeblöcke"
                )));
            }
            bloecke.push(CodeBlock {
                seq,
                index,
                lang,
                name,
                inhalt: inhalt.trim_end_matches('\n').to_owned(),
            });
            index += 1;
        }
    }
    // Doppelte Namen eindeutig machen: a.txt, a-2.txt, ...
    let mut gesehen: BTreeMap<String, usize> = BTreeMap::new();
    for block in &mut bloecke {
        let zaehler = gesehen.entry(block.name.clone()).or_insert(0);
        *zaehler += 1;
        if *zaehler > 1 {
            block.name = match block.name.rsplit_once('.') {
                Some((stamm, endung)) => format!("{stamm}-{zaehler}.{endung}"),
                None => format!("{}-{zaehler}", block.name),
            };
        }
    }
    Ok(bloecke)
}

/// Oeffnet einen validierten, absoluten Ordner mit `xdg-open` (eigener Prozess,
/// keine Shell). Der Ordner muss ein echtes Verzeichnis sein.
///
/// # Errors
///
/// Gibt [`ErgebnisFehler`] zurück, wenn der Pfad nicht absolut, nicht vorhanden oder
/// kein Verzeichnis ist oder `xdg-open` fehlschlägt.
pub fn ordner_oeffnen(ordner: &Path) -> Result<(), ErgebnisFehler> {
    if !ordner.is_absolute() {
        return Err(ErgebnisFehler::Ungueltig(
            "Der Ordner muss ein absoluter Pfad sein".to_owned(),
        ));
    }
    let kanonisch = std::fs::canonicalize(ordner)
        .map_err(|_| ErgebnisFehler::Ungueltig("Der Ordner existiert nicht".to_owned()))?;
    if !kanonisch.is_dir() {
        return Err(ErgebnisFehler::Ungueltig(
            "Der Pfad ist kein Ordner".to_owned(),
        ));
    }
    let mut kind = std::process::Command::new("xdg-open")
        .arg(&kanonisch)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|fehler| intern(format!("xdg-open ließ sich nicht starten: {fehler}")))?;
    // xdg-open kehrt meist sofort zurueck; im Hintergrund einsammeln.
    std::thread::spawn(move || {
        let _ = kind.wait();
    });
    Ok(())
}

// ---------- ZIP (stored) ----------

/// CRC-32 (IEEE) nach ZIP.
fn crc32(daten: &[u8]) -> u32 {
    let mut tabelle = [0_u32; 256];
    for (i, eintrag) in tabelle.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 == 1 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *eintrag = c;
    }
    !daten.iter().fold(0xFFFF_FFFF_u32, |c, b| {
        tabelle[((c ^ u32::from(*b)) & 0xFF) as usize] ^ (c >> 8)
    })
}

struct ZipSchreiber {
    aus: Vec<u8>,
    zentral: Vec<u8>,
    anzahl: u16,
}

impl ZipSchreiber {
    fn neu() -> Self {
        Self {
            aus: Vec::new(),
            zentral: Vec::new(),
            anzahl: 0,
        }
    }

    fn datei(&mut self, name: &str, bytes: &[u8]) -> Result<(), ErgebnisFehler> {
        if !zip_name_gueltig(name) {
            return Err(ErgebnisFehler::Ungueltig(format!(
                "Ungültiger Dateiname für ZIP: {name:?}"
            )));
        }
        // Kein ZIP64: Grenzen sind weit darunter (Datei 50 MiB, Summe 200 MiB).
        let laenge = u32::try_from(bytes.len()).map_err(|_| intern("Datei zu groß für ZIP"))?;
        let versatz = u32::try_from(self.aus.len()).map_err(|_| intern("ZIP zu groß"))?;
        let name_bytes = name.as_bytes();
        let name_laenge = u16::try_from(name_bytes.len()).map_err(|_| intern("Name zu lang"))?;
        let crc = crc32(bytes);
        // 1980-01-01 00:00: reproduzierbar, ohne Uhrzeit-Abhaengigkeit.
        let (zeit, datum) = (0_u16, 0x0021_u16);
        let allgemein = 0x0800_u16; // Bit 11: Name ist UTF-8
        let mut kopf = Vec::new();
        kopf.extend_from_slice(&0x0403_4B50_u32.to_le_bytes());
        kopf.extend_from_slice(&20_u16.to_le_bytes());
        kopf.extend_from_slice(&allgemein.to_le_bytes());
        kopf.extend_from_slice(&0_u16.to_le_bytes()); // stored
        kopf.extend_from_slice(&zeit.to_le_bytes());
        kopf.extend_from_slice(&datum.to_le_bytes());
        kopf.extend_from_slice(&crc.to_le_bytes());
        kopf.extend_from_slice(&laenge.to_le_bytes());
        kopf.extend_from_slice(&laenge.to_le_bytes());
        kopf.extend_from_slice(&name_laenge.to_le_bytes());
        kopf.extend_from_slice(&0_u16.to_le_bytes());
        self.aus.write_all(&kopf).map_err(intern)?;
        self.aus.extend_from_slice(name_bytes);
        self.aus.extend_from_slice(bytes);

        let z = &mut self.zentral;
        z.extend_from_slice(&0x0201_4B50_u32.to_le_bytes());
        z.extend_from_slice(&0x031E_u16.to_le_bytes()); // Unix, Version 3.0
        z.extend_from_slice(&20_u16.to_le_bytes());
        z.extend_from_slice(&allgemein.to_le_bytes());
        z.extend_from_slice(&0_u16.to_le_bytes());
        z.extend_from_slice(&zeit.to_le_bytes());
        z.extend_from_slice(&datum.to_le_bytes());
        z.extend_from_slice(&crc.to_le_bytes());
        z.extend_from_slice(&laenge.to_le_bytes());
        z.extend_from_slice(&laenge.to_le_bytes());
        z.extend_from_slice(&name_laenge.to_le_bytes());
        z.extend_from_slice(&0_u16.to_le_bytes()); // Extra
        z.extend_from_slice(&0_u16.to_le_bytes()); // Kommentar
        z.extend_from_slice(&0_u16.to_le_bytes()); // Disk
        z.extend_from_slice(&0_u16.to_le_bytes()); // intern
        z.extend_from_slice(&(0o100_644_u32 << 16).to_le_bytes()); // extern: 0644
        z.extend_from_slice(&versatz.to_le_bytes());
        z.extend_from_slice(name_bytes);
        self.anzahl = self
            .anzahl
            .checked_add(1)
            .ok_or_else(|| intern("zu viele Dateien für ZIP"))?;
        Ok(())
    }

    fn fertig(mut self) -> Result<Vec<u8>, ErgebnisFehler> {
        let beginn = u32::try_from(self.aus.len()).map_err(|_| intern("ZIP zu groß"))?;
        let groesse = u32::try_from(self.zentral.len()).map_err(|_| intern("ZIP zu groß"))?;
        self.aus.extend_from_slice(&self.zentral);
        self.aus.extend_from_slice(&0x0605_4B50_u32.to_le_bytes());
        self.aus.extend_from_slice(&0_u16.to_le_bytes());
        self.aus.extend_from_slice(&0_u16.to_le_bytes());
        self.aus.extend_from_slice(&self.anzahl.to_le_bytes());
        self.aus.extend_from_slice(&self.anzahl.to_le_bytes());
        self.aus.extend_from_slice(&groesse.to_le_bytes());
        self.aus.extend_from_slice(&beginn.to_le_bytes());
        self.aus.extend_from_slice(&0_u16.to_le_bytes());
        Ok(self.aus)
    }
}

/// Liest ein ZIP aus [`ZipSchreiber`] zurueck und prueft dabei die CRC-32
/// (fuer Tests und Selbstpruefung; kein allgemeiner ZIP-Leser).
#[doc(hidden)]
#[must_use]
pub fn zip_eintraege(zip: &[u8]) -> Vec<(String, Vec<u8>)> {
    let u16_at = |o: usize| u16::from_le_bytes([zip[o], zip[o + 1]]) as usize;
    let u32_at = |o: usize| u32::from_le_bytes([zip[o], zip[o + 1], zip[o + 2], zip[o + 3]]);
    let ende = zip.len() - 22;
    assert_eq!(u32_at(ende), 0x0605_4B50);
    let anzahl = u16_at(ende + 10);
    let mut zeiger = u32_at(ende + 16) as usize;
    let mut aus = Vec::new();
    for _ in 0..anzahl {
        assert_eq!(u32_at(zeiger), 0x0201_4B50);
        let crc = u32_at(zeiger + 16);
        let groesse = u32_at(zeiger + 24) as usize;
        let name_len = u16_at(zeiger + 28);
        let extra = u16_at(zeiger + 30) + u16_at(zeiger + 32);
        let lokal = u32_at(zeiger + 42) as usize;
        let name = String::from_utf8_lossy(&zip[zeiger + 46..zeiger + 46 + name_len]).into_owned();
        assert_eq!(u32_at(lokal), 0x0403_4B50);
        let lokal_name = u16_at(lokal + 26);
        let lokal_extra = u16_at(lokal + 28);
        let beginn = lokal + 30 + lokal_name + lokal_extra;
        let daten = zip[beginn..beginn + groesse].to_vec();
        assert_eq!(crc32(&daten), crc);
        aus.push((name, daten));
        zeiger += 46 + name_len + extra;
    }
    aus
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_pruefwert() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn zip_roundtrip_mit_umlaut_und_leerer_datei() {
        let mut zip = ZipSchreiber::neu();
        zip.datei("a/b.txt", b"hallo").unwrap();
        zip.datei("ä.txt", b"").unwrap();
        let bytes = zip.fertig().unwrap();
        let inhalt = zip_eintraege(&bytes);
        assert_eq!(
            inhalt,
            vec![
                ("a/b.txt".to_owned(), b"hallo".to_vec()),
                ("ä.txt".to_owned(), Vec::new())
            ]
        );
    }

    #[test]
    fn relativ_zu_lehnt_ausbrueche_ab() {
        let basis = Path::new("/home/x/proj");
        assert_eq!(relativ_zu(basis, "a/b.txt").as_deref(), Some("a/b.txt"));
        assert_eq!(relativ_zu(basis, "./a.txt").as_deref(), Some("a.txt"));
        assert_eq!(
            relativ_zu(basis, "/home/x/proj/d/e.txt").as_deref(),
            Some("d/e.txt")
        );
        assert_eq!(relativ_zu(basis, "../a.txt"), None);
        assert_eq!(relativ_zu(basis, "/etc/passwd"), None);
        assert_eq!(relativ_zu(basis, ".git/config"), None);
        assert_eq!(relativ_zu(basis, "a/../../b"), None);
        assert_eq!(relativ_zu(basis, ""), None);
    }

    #[test]
    fn werkzeug_dateien_erkennt_auch_agy_schreibwerkzeuge() {
        assert_eq!(
            werkzeug_dateien(
                "write_to_file",
                &serde_json::json!({"TargetFile": "src/app.js"})
            ),
            vec![("src/app.js".to_owned(), "new")]
        );
        assert_eq!(
            werkzeug_dateien("write_file", &serde_json::json!({"Path": "out/bild.png"})),
            vec![("out/bild.png".to_owned(), "new")]
        );
        assert_eq!(
            werkzeug_dateien("edit_file", &serde_json::json!({"Path": "src/lib.rs"})),
            vec![("src/lib.rs".to_owned(), "changed")]
        );
        assert_eq!(
            werkzeug_dateien(
                "replace_file_content",
                &serde_json::json!({"TargetFile": "index.html"})
            ),
            vec![("index.html".to_owned(), "changed")]
        );
    }

    #[test]
    fn konversation_markdown_voll_enthaelt_tools_ausgaben_fehler_und_filtert_geheimnisse() {
        use kalnor_protocol::ereignis::{
            AssistentText, AuftragEingereicht, LaufBeendet, LaufEndStatus, LaufGestartet,
            WerkzeugAufruf, WerkzeugErgebnis,
        };
        use kalnor_protocol::{FehlerKlasse, LaufFehler, NeuesEreignis, Wert};

        let dir = tempfile::tempdir().unwrap();
        let ledger = SqliteLedger::oeffnen(dir.path().join("ledger.sqlite")).unwrap();
        let r1 = RunId::neu().unwrap();
        ledger.anlegen(&r1).unwrap();
        for payload in [
            Payload::TaskSubmitted(AuftragEingereicht {
                prompt: "Prüfe Datei".to_owned(),
                parent_run_id: None,
                access: None,
            }),
            Payload::RunStarted(LaufGestartet {
                backend: "claude".to_owned(),
                session_id: Wert::Bekannt("sess_1".to_owned()),
                model: Wert::Bekannt("claude-sonnet-5-5".to_owned()),
                cwd: Wert::Bekannt("/tmp/proj".to_owned()),
                server: None,
                server_kind: None,
                mcp: None,
                mcp_write: None,
                allow_risk: None,
                skills: None,
                workcopy_id: None,
                effort: Some("high".to_owned()),
                reasoning: None,
            }),
            Payload::ToolCall(WerkzeugAufruf {
                call_id: "call_1".to_owned(),
                name: "read_file".to_owned(),
                input: serde_json::json!({"path": "src/main.rs"}),
            }),
            Payload::ToolResult(WerkzeugErgebnis {
                call_id: "call_1".to_owned(),
                output: "~~~rust\nfn main() {}\n~~~".to_owned(),
                is_error: Wert::Bekannt(false),
                exit_code: Wert::Bekannt(0),
                images: Vec::new(),
            }),
            Payload::AssistantText(AssistentText {
                text: "Teilantwort".to_owned(),
                partial: Some(true),
            }),
            Payload::RunFinished(LaufBeendet {
                status: LaufEndStatus::Error,
                exit_code: Some(3),
                signal: None,
                detail: Wert::Bekannt("5-hour usage limit reached".to_owned()),
                reported_cost_micro_usd: None,
                failure: Some(LaufFehler::neu(FehlerKlasse::QuotaWindow, "claude")),
            }),
        ] {
            ledger
                .anhaengen(
                    &r1,
                    &NeuesEreignis {
                        schema_version: 0,
                        ts: "2026-12-22T12:00:00Z".to_owned(),
                        actor_id: "test".to_owned(),
                        payload,
                    },
                )
                .unwrap();
        }
        let md = konversation_markdown_voll(&ledger, &[r1.as_str().to_owned()]).unwrap();
        assert!(md.contains("Unterhaltung (Vollständiger Export)"));
        assert!(md.contains("Werkzeugaufruf `read_file` (`call_1`)"));
        assert!(md.contains("~~~~text\n~~~rust\nfn main() {}\n~~~\n~~~~"));
        assert!(md.contains("*(Antwort unvollständig)*"));
        assert!(md.contains("5-hour usage limit reached"));
        assert!(md.contains("QuotaWindow"));
    }
}
