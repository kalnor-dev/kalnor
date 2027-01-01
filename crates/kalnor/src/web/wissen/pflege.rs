//! Wissen (Stufe B): Bearbeiten, Festhalten, Bestaetigen, Widerspruch klaeren, Verwerfen und
//! Rueckgaengig. Alles Schreibende laeuft ueber `durchfuehren`: Pruefsumme der gelesenen
//! Fassung, Geheimnispruefung, atomares Schreiben, Zeile in `<scope>/pflege-log.md`, INDEX neu
//! (nativ ueber `crate::wissen`), ein Commit je Handlung auf `main`. Nie ein Push.
//!
//! Das Wissens-Repo wird nur angefasst, wenn es auf `main` steht und in den betroffenen Dateien
//! nichts Fremdes offen ist; sonst lehnt der Server mit einer klaren Meldung ab.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use super::durchsicht::{self, Zustand};
use super::git::Git;
use super::kopf;
use super::{
    AppState, MAX_NOTIZ, Notiz, SCOPES, WissenFehler, Wurzeln, aufloesen, datei_lesen,
    kennung_pruefen, notiz_bauen, wurzeln,
};
use crate::konfig;

const BESTAETIGT_DATEI: &str = "bestaetigt.v1.json";
const MAX_TITEL: usize = 160;
const MAX_TEXT: usize = (MAX_NOTIZ as usize) - 8 * 1024;
/// Groesster Anfragekoerper der Schreibrouten (1 MiB Text, JSON-maskiert).
pub(in crate::web) const SCHREIB_LIMIT: usize = 1536 * 1024;
const TRAILER: &str = "Kalnor-Werkbuch: Handlung durch Nutzer";
const RING: usize = 20;
const MAX_BATCH: usize = 50;

// ---------- Fehler ----------

#[derive(Debug)]
pub(in crate::web) enum Fehler {
    Ungueltig(String),
    NichtGefunden,
    Verweigert(String),
    Geheimnis,
    /// Wissens-Repo gerade nicht beschreibbar (Zweig, offene Aenderungen, laufender Vorgang).
    Repo(&'static str, String),
    /// Pruefsumme passt nicht mehr: aktuelle Fassung der Notiz.
    Geaendert(Value),
    /// Rueckgaengig nicht moeglich, weil sich seither etwas geaendert hat.
    Seither(String),
    NichtEingerichtet,
    Intern(String),
}

impl From<WissenFehler> for Fehler {
    fn from(f: WissenFehler) -> Self {
        match f {
            WissenFehler::NichtEingerichtet => Fehler::NichtEingerichtet,
            WissenFehler::Ungueltig(t) => Fehler::Ungueltig(t),
            WissenFehler::NichtGefunden => Fehler::NichtGefunden,
            WissenFehler::Verweigert => Fehler::Verweigert(
                "This knowledge base is not enabled for edits on this machine.".into(),
            ),
            WissenFehler::ZuGross => Fehler::Ungueltig("Note is too large to edit".into()),
            WissenFehler::Intern(t) => Fehler::Intern(t),
        }
    }
}

fn fehler_code(f: &Fehler) -> &'static str {
    match f {
        Fehler::Ungueltig(_) => "invalid",
        Fehler::NichtGefunden => "not_found",
        Fehler::Verweigert(_) => "denied",
        Fehler::Geheimnis => "secret",
        Fehler::Repo(code, _) => code,
        Fehler::Geaendert(_) | Fehler::Seither(_) => "changed",
        Fehler::NichtEingerichtet => "not_configured",
        Fehler::Intern(_) => "failed",
    }
}

pub(in crate::web) fn antwort(zustand: &AppState, aktion: &str, f: Fehler) -> Response {
    use super::super::{audit_json, json_fehler_code};
    let code = fehler_code(&f);
    let (status, koerper) = match &f {
        Fehler::Ungueltig(t) => (StatusCode::BAD_REQUEST, json!({"error": t, "code": code})),
        Fehler::NichtGefunden => (
            StatusCode::NOT_FOUND,
            json!({"error": "This note no longer exists.", "code": code}),
        ),
        Fehler::Verweigert(t) => (StatusCode::FORBIDDEN, json!({"error": t, "code": code})),
        Fehler::Geheimnis => (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "error": "The text contains something that looks like a key or credentials. Nothing was saved. Remove it and try again.",
                "code": code,
            }),
        ),
        Fehler::Repo(_, t) => (StatusCode::LOCKED, json!({"error": t, "code": code})),
        Fehler::Geaendert(aktuell) => (
            StatusCode::CONFLICT,
            json!({"error": "Modified in the meantime", "code": code, "current": aktuell}),
        ),
        Fehler::Seither(t) => (StatusCode::CONFLICT, json!({"error": t, "code": code})),
        Fehler::NichtEingerichtet => (
            StatusCode::CONFLICT,
            json!({"error": super::MELDUNG_FEHLT, "configured": false, "code": code}),
        ),
        Fehler::Intern(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "Write failed. Nothing was changed.", "code": code}),
        ),
    };
    let ergebnis = if status == StatusCode::INTERNAL_SERVER_ERROR {
        "failed"
    } else {
        "rejected"
    };
    audit_json(
        zustand,
        json!({"ts": konfig::jetzt_ts(), "action": aktion, "result": ergebnis, "code": code}),
    );
    if let Fehler::Intern(detail) = &f {
        super::super::audit_fehler(zustand, "knowledge", detail, None);
    }
    json_fehler_code(status, koerper)
}

/// Fuehrt eine schreibende Handlung im Hintergrund aus und schreibt die Audit-Zeile (ohne Pfade
/// und Texte).
pub(in crate::web) async fn mutieren<F>(
    zustand: &AppState,
    aktion: &'static str,
    arbeit: F,
) -> Response
where
    F: FnOnce() -> Result<Value, Fehler> + Send + 'static,
{
    match tokio::task::spawn_blocking(arbeit).await {
        Ok(Ok(wert)) => {
            super::super::audit_json(
                zustand,
                json!({"ts": konfig::jetzt_ts(), "action": aktion, "result": "ok"}),
            );
            let mut a = Json(wert).into_response();
            super::super::setze_sicherheits_header(a.headers_mut());
            a
        }
        Ok(Err(f)) => antwort(zustand, aktion, f),
        Err(e) => antwort(zustand, aktion, Fehler::Intern(e.to_string())),
    }
}

// ---------- Sperre und Hilfen ----------

static SPERRE: Mutex<()> = Mutex::new(());

/// Serialisiert alle Schreibhandlungen dieses Servers.
pub(super) fn sperre() -> MutexGuard<'static, ()> {
    SPERRE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn heute() -> String {
    durchsicht::heute()
}

pub(super) fn daten_wissen() -> Option<PathBuf> {
    konfig::daten_verzeichnis_lesend()
        .ok()
        .map(|d| d.join("wissen"))
}

pub(super) fn ordner_anlegen(pfad: &Path) -> Result<(), String> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(pfad)
        .map_err(|e| e.to_string())
}

fn sha(bytes: &[u8]) -> String {
    kalnor_protocol::kanonisch::sha256_hex(bytes)
}

/// Ersetzt `|` und Zeilenumbrueche, damit eine Protokollzeile eine Zeile bleibt.
fn log_sauber(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c == '|' {
                '/'
            } else if c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn kuerzen(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut k: String = text.chars().take(max.saturating_sub(1)).collect();
    k.push('…');
    k
}

/// ASCII-Kennung fuer Dateinamen und Commit-Titel.
fn ascii_slug(text: &str, max: usize) -> String {
    let mut aus = String::new();
    let mut strich = true;
    for c in text.chars() {
        let ersatz = match c {
            'ä' | 'Ä' => "ae",
            'ö' | 'Ö' => "oe",
            'ü' | 'Ü' => "ue",
            'ß' => "ss",
            _ => "",
        };
        if !ersatz.is_empty() {
            aus.push_str(ersatz);
            strich = false;
            continue;
        }
        let k = c.to_ascii_lowercase();
        if k.is_ascii_alphanumeric() {
            aus.push(k);
            strich = false;
        } else if !strich {
            aus.push('-');
            strich = true;
        }
    }
    let mut aus = aus.trim_matches('-').to_owned();
    aus.truncate(max);
    aus.trim_matches('-').to_owned()
}

fn stamm(id: &str) -> String {
    let name = id.rsplit('/').next().unwrap_or(id);
    let name = name.strip_suffix(".md").unwrap_or(name);
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    s.chars().take(60).collect()
}

/// Text fuer die Datei: LF-Eingabe, Endzeile, Zeilenende der Datei.
fn normalisieren(roh: &str, eol: &str) -> String {
    let mut t = roh.replace("\r\n", "\n").replace('\r', "\n");
    if !t.is_empty() && !t.ends_with('\n') {
        t.push('\n');
    }
    if eol == "\r\n" {
        t.replace('\n', "\r\n")
    } else {
        t
    }
}

fn geheimnis_in(text: &str) -> bool {
    kalnor_security::filtern(text) != text
}

fn text_pruefen(text: &str) -> Result<(), Fehler> {
    if text.len() > MAX_TEXT {
        return Err(Fehler::Ungueltig("Text is too large".into()));
    }
    if text.contains('\0') {
        return Err(Fehler::Ungueltig(
            "Text contains a disallowed character".into(),
        ));
    }
    if geheimnis_in(text) {
        return Err(Fehler::Geheimnis);
    }
    Ok(())
}

fn projekt_pruefen(roh: &str) -> Result<Option<String>, Fehler> {
    let p = roh.trim().to_lowercase();
    if p.is_empty() {
        return Ok(None);
    }
    if p.len() > 64
        || !p
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(Fehler::Ungueltig(
            "Project name: only a-z, digits, dot, hyphen, and underscore".into(),
        ));
    }
    Ok(Some(p))
}

// ---------- Bestaetigungen und Zusatzdaten ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Bestaetigung {
    pub sha256: String,
    pub datum: Option<String>,
}

pub(super) fn bestaetigungen_laden() -> BTreeMap<String, Bestaetigung> {
    let mut aus = BTreeMap::new();
    let Some(text) =
        daten_wissen().and_then(|d| std::fs::read_to_string(d.join(BESTAETIGT_DATEI)).ok())
    else {
        return aus;
    };
    let Some(m) = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|w| w.get("eintraege").and_then(Value::as_object).cloned())
    else {
        return aus;
    };
    for (id, e) in m {
        if let Some(s) = e.get("sha256").and_then(Value::as_str) {
            aus.insert(
                id,
                Bestaetigung {
                    sha256: s.to_owned(),
                    datum: e.get("datum").and_then(Value::as_str).map(str::to_owned),
                },
            );
        }
    }
    aus
}

fn bestaetigungen_speichern(m: &BTreeMap<String, Bestaetigung>) -> Result<(), String> {
    let ordner = daten_wissen().ok_or("Data directory unknown")?;
    ordner_anlegen(&ordner)?;
    let eintraege: serde_json::Map<String, Value> = m
        .iter()
        .map(|(id, e)| (id.clone(), json!({"sha256": e.sha256, "datum": e.datum})))
        .collect();
    let text = serde_json::to_string_pretty(&json!({"version": 1, "eintraege": eintraege}))
        .map_err(|e| e.to_string())?;
    kalnor_security::fs_atomic::atomic_write(&ordner.join(BESTAETIGT_DATEI), text.as_bytes())
        .map_err(|e| e.to_string())
}

/// Bestaetigungseintraege und Durchsicht-Stand fuer die Anzeige.
pub(super) struct Zusatz {
    bestaetigt: BTreeMap<String, Bestaetigung>,
    pub durchsicht: Zustand,
    heute: String,
}

impl Zusatz {
    pub fn laden() -> Zusatz {
        Zusatz {
            bestaetigt: bestaetigungen_laden(),
            durchsicht: Zustand::laden(),
            heute: heute(),
        }
    }

    pub fn bestaetigt_am(&self, n: &Notiz) -> Option<String> {
        self.bestaetigt.get(&n.id).and_then(|e| e.datum.clone())
    }

    /// Bestaetigt, aber seit der Bestaetigung hat sich die Datei geaendert.
    pub fn seit_bestaetigung_geaendert(&self, n: &Notiz) -> bool {
        !n.entwurf
            && !n.zu_gross
            && self
                .bestaetigt
                .get(&n.id)
                .is_some_and(|e| e.sha256 != n.sha256)
    }

    pub fn zurueckgestellt(&self, n: &Notiz) -> bool {
        self.durchsicht
            .spaeter
            .get(&n.id)
            .is_some_and(|d| d.as_str() > self.heute.as_str())
    }

    pub fn anreichern(&self, n: &Notiz, z: &mut Value) {
        let e = self.bestaetigt.get(&n.id);
        z["confirmed_on"] = json!(e.and_then(|e| e.datum.clone()));
        z["confirmed_known"] = json!(e.is_some());
        z["changed_since_confirmation"] = json!(self.seit_bestaetigung_geaendert(n));
        z["later_until"] = json!(
            self.durchsicht
                .spaeter
                .get(&n.id)
                .filter(|d| d.as_str() > self.heute.as_str())
        );
    }
}

// ---------- Git-Vorpruefung und Schreiben ----------

fn git_fuer(w: &Wurzeln, scope: usize) -> Result<Git, Fehler> {
    let ordner = SCOPES[scope].0;
    w.lesbar
        .iter()
        .find(|(o, _, _)| *o == ordner)
        .map(|(_, _, wurzel)| Git::neu(wurzel))
        .ok_or_else(|| Fehler::Verweigert("This knowledge repository is not approved.".into()))
}

fn log_pfad(scope: usize) -> String {
    format!("{}/pflege-log.md", SCOPES[scope].0)
}

fn index_pfade(scope: usize) -> Vec<String> {
    vec![
        "INDEX.md".to_owned(),
        format!("{}/INDEX.md", SCOPES[scope].0),
    ]
}

fn offen_text(namen: &[String], note_pfade: &[String]) -> String {
    let mut teile: Vec<String> = Vec::new();
    for n in namen {
        let t = if note_pfade.contains(n)
            && !n.ends_with("pflege-log.md")
            && !n.ends_with("INDEX.md")
        {
            "dieser Notiz".to_owned()
        } else {
            n.rsplit('/').next().unwrap_or(n).to_owned()
        };
        if !teile.contains(&t) {
            teile.push(t);
        }
    }
    teile.join(", ")
}

/// Repo-Regel fuer Wissensnotizen: direkt auf `main`, aber nur, wenn das Repo ein eigenes Git-Repo
/// ist, nichts mitten im Vorgang steckt und die betroffenen Dateien keine fremden offenen
/// Aenderungen haben. Sonst Ablehnung mit klarer Meldung.
fn vorpruefung(git: &Git, pfade: &[String]) -> Result<(), Fehler> {
    let kanonisch = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let oberste = git.text(&["rev-parse", "--show-toplevel"]);
    if oberste.as_deref().map(|o| kanonisch(Path::new(o))) != Some(kanonisch(&git.wurzel)) {
        return Err(Fehler::Repo(
            "repo_missing",
            "The knowledge repository is not its own Git repository. Nothing was written.".into(),
        ));
    }
    match git.zweig() {
        Some(z) if z == "main" => {}
        Some(z) => {
            return Err(Fehler::Repo(
                "repo_branch",
                format!(
                    "The knowledge repository is currently on branch \"{z}\". Writes are only allowed on main. Please retry later."
                ),
            ));
        }
        None => {
            return Err(Fehler::Repo(
                "repo_branch",
                "The knowledge repository is in detached HEAD state. Please retry later.".into(),
            ));
        }
    }
    if git.mitten_in_vorgang() {
        return Err(Fehler::Repo(
            "repo_busy",
            "A Git operation (merge, rebase, ...) or lock is active in the knowledge repository. Please retry later.".into(),
        ));
    }
    let offen = git
        .offen(pfade)
        .map_err(|e| Fehler::Intern(format!("git status: {e}")))?;
    if !offen.is_empty() {
        return Err(Fehler::Repo(
            "repo_dirty",
            format!(
                "The knowledge repository has uncommitted changes in {}. Please retry later.",
                offen_text(&offen, pfade)
            ),
        ));
    }
    Ok(())
}

/// Schreibt atomar: Tempdatei im selben Ordner, fsync, rename, Ordner-fsync; behaelt die Rechte
/// einer vorhandenen Datei (sonst 0644).
fn atomar(pfad: &Path, inhalt: &[u8]) -> std::io::Result<()> {
    let modus = std::fs::metadata(pfad).map_or(0o644, |m| m.permissions().mode() & 0o777);
    kalnor_security::fs_atomic::atomic_write_mode(pfad, inhalt, modus)
}

struct Datei {
    rel: String,
    neu: Option<Vec<u8>>,
}

struct Handlung {
    scope: usize,
    git: Git,
    dateien: Vec<Datei>,
    log_zeile: String,
    betreff: String,
    index: bool,
    /// Neue Bestaetigungseintraege (None: Eintrag entfaellt) je Notizkennung.
    bestaetigung: Vec<(String, Option<Bestaetigung>)>,
}

struct Ausgang {
    commit: String,
    warnungen: Vec<String>,
}

type Schnappschuss = Vec<(String, Option<Vec<u8>>)>;

fn schnappschuss(wurzel: &Path, pfade: &[String]) -> Schnappschuss {
    pfade
        .iter()
        .map(|p| (p.clone(), std::fs::read(wurzel.join(p)).ok()))
        .collect()
}

fn wiederherstellen(wurzel: &Path, s: &Schnappschuss) {
    for (rel, inhalt) in s {
        let pfad = wurzel.join(rel);
        match inhalt {
            Some(b) => {
                if let Some(o) = pfad.parent() {
                    let _ = std::fs::create_dir_all(o);
                }
                let _ = atomar(&pfad, b);
            }
            None => {
                let _ = std::fs::remove_file(&pfad);
            }
        }
    }
}

fn log_anhaengen(vorher: Option<&[u8]>, zeile: &str, scope: usize) -> Vec<u8> {
    let mut aus: Vec<u8> = match vorher {
        Some(b) => b.to_vec(),
        None => format!(
            "# Pflegeprotokoll ({})\n\nAppend-only.\n\n",
            SCOPES[scope].0
        )
        .into_bytes(),
    };
    if !aus.is_empty() && !aus.ends_with(b"\n") {
        aus.push(b'\n');
    }
    aus.extend_from_slice(zeile.as_bytes());
    aus
}

fn commit_args(betreff: &str, pfade: &[String]) -> Vec<String> {
    let mut a: Vec<String> = ["commit", "-m", betreff, "-m", TRAILER, "--"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    a.extend(pfade.iter().cloned());
    a
}

fn lauf_ok(git: &Git, args: &[String], was: &str) -> Result<(), Fehler> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let e = git
        .lauf(&refs)
        .map_err(|e| Fehler::Intern(format!("{was}: {e}")))?;
    if e.ok {
        Ok(())
    } else {
        Err(Fehler::Intern(format!("{was}: {}", e.fehler.trim())))
    }
}

/// INDEX nativ neu erzeugen; bei Fehler nur eine Warnung (INDEX ist abgeleitet).
fn index_erzeugen(wurzel: &Path) -> Option<String> {
    crate::wissen::index_erzeugen_fuer_pflege(wurzel)
        .err()
        .map(|e| format!("INDEX not regenerated ({e})."))
}

fn durchfuehren(h: Handlung) -> Result<Ausgang, Fehler> {
    let wurzel = h.git.wurzel.clone();
    let log_rel = log_pfad(h.scope);
    let mut rels: Vec<String> = h.dateien.iter().map(|d| d.rel.clone()).collect();
    rels.push(log_rel.clone());
    let index_kandidaten = if h.index {
        index_pfade(h.scope)
    } else {
        Vec::new()
    };
    let mut alle = rels.clone();
    alle.extend(index_kandidaten.iter().cloned());
    let vorher = schnappschuss(&wurzel, &alle);
    let store_vorher = bestaetigungen_laden();
    let mut warnungen: Vec<String> = Vec::new();

    let mut schreiben = || -> Result<(), Fehler> {
        for d in &h.dateien {
            let pfad = wurzel.join(&d.rel);
            match &d.neu {
                Some(b) => {
                    if let Some(o) = pfad.parent() {
                        std::fs::create_dir_all(o)
                            .map_err(|e| Fehler::Intern(format!("Directory: {e}")))?;
                    }
                    atomar(&pfad, b).map_err(|e| Fehler::Intern(format!("Schreiben: {e}")))?;
                }
                None => std::fs::remove_file(&pfad)
                    .map_err(|e| Fehler::Intern(format!("Entfernen: {e}")))?,
            }
        }
        let alt_log = vorher
            .iter()
            .find(|(p, _)| *p == log_rel)
            .and_then(|(_, b)| b.as_deref());
        atomar(
            &wurzel.join(&log_rel),
            &log_anhaengen(alt_log, &h.log_zeile, h.scope),
        )
        .map_err(|e| Fehler::Intern(format!("Protokoll: {e}")))?;
        let mut pfade = rels.clone();
        if h.index {
            if let Some(w) = index_erzeugen(&wurzel) {
                warnungen.push(w);
            }
            for p in &index_kandidaten {
                let jetzt = std::fs::read(wurzel.join(p)).ok();
                let davor = vorher
                    .iter()
                    .find(|(q, _)| q == p)
                    .and_then(|(_, b)| b.clone());
                if jetzt != davor {
                    pfade.push(p.clone());
                }
            }
        }
        let mut add: Vec<String> = ["add", "-A", "--"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        add.extend(pfade.iter().cloned());
        lauf_ok(&h.git, &add, "git add")?;
        lauf_ok(&h.git, &commit_args(&h.betreff, &pfade), "git commit")
    };
    if let Err(f) = schreiben() {
        let mut reset: Vec<String> = ["reset", "--"].iter().map(|s| (*s).to_owned()).collect();
        reset.extend(alle.iter().cloned());
        let _ = lauf_ok(&h.git, &reset, "git reset");
        wiederherstellen(&wurzel, &vorher);
        return Err(f);
    }
    let commit = h
        .git
        .text(&["rev-parse", "HEAD"])
        .ok_or_else(|| Fehler::Intern("HEAD unknown".into()))?;

    // Bestaetigungseintraege erst nach dem Commit; fehlt das Schreiben, bleibt eine Warnung.
    let mut neu = store_vorher.clone();
    for (id, e) in &h.bestaetigung {
        match e {
            Some(e) => {
                neu.insert(id.clone(), e.clone());
            }
            None => {
                neu.remove(id);
            }
        }
    }
    if neu != store_vorher && bestaetigungen_speichern(&neu).is_err() {
        warnungen.push("The confirmation marker could not be saved.".into());
    }
    ring_merken(UndoEintrag {
        commit: commit.clone(),
        store_vorher: h
            .bestaetigung
            .iter()
            .map(|(id, _)| (id.clone(), store_vorher.get(id).cloned()))
            .collect(),
    });
    Ok(Ausgang { commit, warnungen })
}

// ---------- Rueckgaengig-Ring ----------

#[derive(Clone)]
struct UndoEintrag {
    commit: String,
    store_vorher: Vec<(String, Option<Bestaetigung>)>,
}

static UNDO: Mutex<Vec<UndoEintrag>> = Mutex::new(Vec::new());

fn ring_merken(e: UndoEintrag) {
    let mut r = UNDO
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    r.push(e);
    if r.len() > RING {
        r.remove(0);
    }
}

fn ring_finden(commit: &str) -> Option<UndoEintrag> {
    UNDO.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .rev()
        .find(|e| e.commit == commit)
        .cloned()
}

// ---------- Lesen einer Notiz zum Schreiben ----------

struct Gelesen {
    id: String,
    sha: String,
    z: kopf::Zerlegt,
    n: Notiz,
}

fn gelesen(w: &Wurzeln, id: &str) -> Result<Gelesen, Fehler> {
    let (scope, teile, pfad) = aufloesen(w, id, true)?;
    let bytes = match datei_lesen(&pfad, MAX_NOTIZ) {
        Ok(Some(b)) => b,
        Ok(None) => return Err(Fehler::Ungueltig("Note is too large to edit".into())),
        Err(_) => return Err(Fehler::NichtGefunden),
    };
    let text = String::from_utf8(bytes.clone()).map_err(|_| {
        Fehler::Ungueltig("Note is not valid UTF-8 and will not be modified.".into())
    })?;
    let teile_ref: Vec<&str> = teile.iter().map(String::as_str).collect();
    let n = notiz_bauen(scope, &teile_ref, Some(bytes.clone()), &heute());
    Ok(Gelesen {
        id: id.to_owned(),
        sha: sha(&bytes),
        z: kopf::zerlegen(&text),
        n,
    })
}

fn sha_pruefen(g: &Gelesen, erwartet: &str) -> Result<(), Fehler> {
    if g.sha == erwartet {
        return Ok(());
    }
    Err(Fehler::Geaendert(json!({
        "sha256": g.sha,
        "text": g.n.text,
        "updated": g.n.stand,
    })))
}

/// Bleibt eine Bestaetigung bei einer eigenen Aenderung erhalten? Ja, wenn die Notiz
/// bestaetigt war und die gelesene Fassung genau der bestaetigten entspricht (oder fuer eine
/// aeltere Bestaetigung kein Vermerk existiert).
fn bestaetigung_bleibt(g: &Gelesen, store: &BTreeMap<String, Bestaetigung>) -> (bool, bool) {
    let war = !g.n.entwurf;
    let bleibt = war
        && match store.get(&g.id) {
            Some(e) => e.sha256 == g.sha,
            None => true,
        };
    (war, bleibt)
}

/// Kopfdaten nach einer eigenen Aenderung: `updated`, bei fremder Aenderung entfaellt
/// `verified`. Ohne Kopf bleibt die Datei, wie sie ist. Liefert den neuen Vermerk.
fn eigene_aenderung(
    z: &mut kopf::Zerlegt,
    g: &Gelesen,
    store: &BTreeMap<String, Bestaetigung>,
) -> Option<Bestaetigung> {
    let (war, bleibt) = bestaetigung_bleibt(g, store);
    if let Some(k) = z.kopf.as_mut() {
        kopf::setze(k, "updated", &heute());
        if war && !bleibt {
            kopf::setze(k, "verified", "false");
        }
    }
    // Der Vermerk wird nach dem Zusammensetzen mit der Pruefsumme der neuen Fassung belegt.
    bleibt.then(|| Bestaetigung {
        sha256: String::new(),
        datum: store.get(&g.id).and_then(|e| e.datum.clone()),
    })
}

fn vermerk_belegen(
    id: &str,
    vermerk: Option<Bestaetigung>,
    bytes: &[u8],
    war_bestaetigt: bool,
) -> Vec<(String, Option<Bestaetigung>)> {
    match vermerk {
        Some(mut v) => {
            v.sha256 = sha(bytes);
            vec![(id.to_owned(), Some(v))]
        }
        None if war_bestaetigt => vec![(id.to_owned(), None)],
        None => Vec::new(),
    }
}

fn zeilen_aenderung(alt: &str, neu: &str) -> (usize, usize) {
    let a: Vec<&str> = alt.lines().collect();
    let n: Vec<&str> = neu.lines().collect();
    let mut anfang = 0;
    while anfang < a.len() && anfang < n.len() && a[anfang] == n[anfang] {
        anfang += 1;
    }
    let mut ende = 0;
    while ende < a.len() - anfang
        && ende < n.len() - anfang
        && a[a.len() - 1 - ende] == n[n.len() - 1 - ende]
    {
        ende += 1;
    }
    (n.len() - anfang - ende, a.len() - anfang - ende)
}

fn ohne_scope(id: &str) -> String {
    id.split_once('/').map_or(id, |(_, r)| r).to_owned()
}

fn log_zeile(id: &str, was: &str, warum: &str) -> String {
    format!(
        "{} | {} | {} | {}\n",
        heute(),
        log_sauber(&ohne_scope(id)),
        log_sauber(was),
        log_sauber(warum)
    )
}

fn antwort_ok(id: &str, bytes: &[u8], a: &Ausgang, extra: Value) -> Value {
    let mut w = json!({
        "ok": true,
        "id": id,
        "sha256": sha(bytes),
        "commit": a.commit,
        "warnings": a.warnungen,
    });
    if let Some(o) = extra.as_object() {
        for (k, v) in o {
            w[k] = v.clone();
        }
    }
    w
}

fn bereit(w_id: &str) -> Result<(Wurzeln, usize, Git), Fehler> {
    let w = wurzeln()?;
    let (scope, _) = kennung_pruefen(w_id)?;
    let git = git_fuer(&w, scope)?;
    Ok((w, scope, git))
}

fn kommentar_betreff(verb: &str, id: &str) -> String {
    format!("docs(wissen): {verb} {}", stamm(id))
}

// ---------- Speichern ----------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct SpeichernAnfrage {
    id: String,
    sha256: String,
    text: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    note_type: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    stale_after: Option<String>,
}

fn tag_liste_pruefen(roh: &[String]) -> Result<Vec<String>, Fehler> {
    if roh.len() > 20 {
        return Err(Fehler::Ungueltig("At most 20 tags are allowed.".into()));
    }
    let mut out = Vec::new();
    for item in roh {
        let t = item.trim().to_lowercase();
        if t.is_empty() {
            continue;
        }
        let ok = t.len() <= 40
            && t.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && t.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
            });
        if !ok {
            return Err(Fehler::Ungueltig(
                "Tags: lowercase a-z, digits, dot, hyphen, underscore (max 40 chars).".into(),
            ));
        }
        if geheimnis_in(&t) {
            return Err(Fehler::Geheimnis);
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    Ok(out)
}

fn titel_pruefen(roh: &str) -> Result<String, Fehler> {
    let t = roh.trim();
    if t.is_empty() || t.chars().count() > 160 || t.chars().any(char::is_control) {
        return Err(Fehler::Ungueltig(
            "Title must be 1 to 160 characters without control characters.".into(),
        ));
    }
    if geheimnis_in(t) {
        return Err(Fehler::Geheimnis);
    }
    Ok(t.to_owned())
}

fn typ_pruefen(roh: &str) -> Result<String, Fehler> {
    let t = roh.trim().to_lowercase();
    let ok = !t.is_empty()
        && t.len() <= 32
        && t.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && t.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
    if !ok {
        return Err(Fehler::Ungueltig(
            "Type must be a lowercase slug (a-z, digits, underscore, hyphen).".into(),
        ));
    }
    Ok(t)
}

/// Applies optional frontmatter updates onto `z` after strict validation.
/// Returns `(changed, explicit_status)` where `explicit_status` is `Some(true)` for active
/// and `Some(false)` for draft.
fn frontmatter_anwenden(
    z: &mut kopf::Zerlegt,
    g: &Gelesen,
    a: &SpeichernAnfrage,
) -> Result<(bool, Option<bool>), Fehler> {
    let hat_fm = a.title.is_some()
        || a.status.is_some()
        || a.note_type.is_some()
        || a.tags.is_some()
        || a.stale_after.is_some();
    if !hat_fm {
        return Ok((false, None));
    }
    let Some(k) = z.kopf.as_mut() else {
        return Err(Fehler::Ungueltig("Note has no frontmatter header.".into()));
    };
    let mut geaendert = false;
    let mut explizit_status = None;
    if let Some(ref roh) = a.title {
        let titel = titel_pruefen(roh)?;
        let neu_val = kopf::zitiert(&titel);
        if kopf::wert(k, "title").as_deref() != Some(titel.as_str()) {
            kopf::setze(k, "title", &neu_val);
            geaendert = true;
        }
    }
    if let Some(ref roh) = a.note_type {
        let typ = typ_pruefen(roh)?;
        if kopf::wert(k, "type").as_deref() != Some(typ.as_str()) {
            kopf::setze(k, "type", &typ);
            geaendert = true;
        }
    }
    if let Some(ref roh) = a.status {
        let s = roh.trim().to_lowercase();
        match s.as_str() {
            "active" => {
                if g.n.widerspruch {
                    return Err(Fehler::Ungueltig(
                        "Cannot activate note while an open conflict exists.".into(),
                    ));
                }
                if kopf::wert(k, "status").as_deref() != Some("active")
                    || kopf::wert(k, "verified").as_deref() != Some("true")
                {
                    kopf::setze(k, "status", "active");
                    kopf::setze(k, "verified", "true");
                    geaendert = true;
                }
                explizit_status = Some(true);
            }
            "draft" => {
                if kopf::wert(k, "status").as_deref() != Some("draft")
                    || kopf::wert(k, "verified").as_deref() != Some("false")
                {
                    kopf::setze(k, "status", "draft");
                    kopf::setze(k, "verified", "false");
                    geaendert = true;
                }
                explizit_status = Some(false);
            }
            _ => {
                return Err(Fehler::Ungueltig(
                    "Status must be `active` or `draft`.".into(),
                ));
            }
        }
    }
    if let Some(ref roh) = a.tags {
        let tags = tag_liste_pruefen(roh)?;
        let neu_fmt = format!("[{}]", tags.join(", "));
        if g.n.tags != tags {
            if tags.is_empty() {
                kopf::entferne(k, "tags");
            } else {
                kopf::setze(k, "tags", &neu_fmt);
            }
            geaendert = true;
        }
    }
    if let Some(ref roh) = a.stale_after {
        let s = roh.trim();
        if s.is_empty() {
            if kopf::wert(k, "stale_after").is_some() {
                kopf::entferne(k, "stale_after");
                geaendert = true;
            }
        } else if !kopf::iso_datum_gueltig(s) {
            return Err(Fehler::Ungueltig(
                "stale_after must be an ISO date (YYYY-MM-DD) or empty.".into(),
            ));
        } else if kopf::wert(k, "stale_after").as_deref() != Some(s) {
            kopf::setze(k, "stale_after", s);
            geaendert = true;
        }
    }
    Ok((geaendert, explizit_status))
}

fn op_speichern(a: SpeichernAnfrage) -> Result<Value, Fehler> {
    text_pruefen(&a.text)?;
    let _s = sperre();
    let (w, scope, git) = bereit(&a.id)?;
    vorpruefung(&git, &[a.id.clone(), log_pfad(scope)])?;
    let g = gelesen(&w, &a.id)?;
    sha_pruefen(&g, &a.sha256)?;
    let neu_text = normalisieren(&a.text, g.z.eol);
    let text_geaendert = neu_text != normalisieren(&g.z.text, g.z.eol);
    let mut z = g.z.clone();
    z.text = neu_text;
    let (fm_geaendert, explizit_status) = frontmatter_anwenden(&mut z, &g, &a)?;
    if !text_geaendert && !fm_geaendert {
        return Ok(json!({"ok": true, "unchanged": true, "id": a.id, "sha256": g.sha}));
    }
    let store = bestaetigungen_laden();
    let heute_tag = heute();
    let (vermerk, behalten) = match explizit_status {
        Some(true) => {
            if let Some(k) = z.kopf.as_mut() {
                kopf::setze(k, "updated", &heute_tag);
            }
            (
                Some(Bestaetigung {
                    sha256: String::new(),
                    datum: Some(heute_tag.clone()),
                }),
                true,
            )
        }
        Some(false) => {
            if let Some(k) = z.kopf.as_mut() {
                kopf::setze(k, "updated", &heute_tag);
            }
            (None, false)
        }
        None => {
            let v = eigene_aenderung(&mut z, &g, &store);
            let beh = v.is_some();
            (v, beh)
        }
    };
    let war = !g.n.entwurf;
    let bytes = kopf::zusammen(&z).into_bytes();
    let (plus, minus) = zeilen_aenderung(&g.n.text, &z.text);
    let was = if fm_geaendert && !text_geaendert {
        "Metadaten aktualisiert".to_owned()
    } else if war && !behalten {
        format!("Text korrigiert (+{plus} -{minus} Zeilen), Bestätigung entfällt (fremde Änderung)")
    } else {
        format!("Text korrigiert (+{plus} -{minus} Zeilen)")
    };
    let h = Handlung {
        scope,
        git,
        dateien: vec![Datei {
            rel: a.id.clone(),
            neu: Some(bytes.clone()),
        }],
        log_zeile: log_zeile(&a.id, &was, "Korrektur durch Nutzer im Kalnor-Werkbuch"),
        betreff: kommentar_betreff("korrigiere", &a.id),
        index: false,
        bestaetigung: vermerk_belegen(&a.id, vermerk, &bytes, war),
    };
    let aus = durchfuehren(h)?;
    Ok(antwort_ok(
        &a.id,
        &bytes,
        &aus,
        json!({"confirmed": behalten, "updated": heute_tag}),
    ))
}

pub(in crate::web) async fn speichern(
    State(zustand): State<AppState>,
    koerper: Result<Json<SpeichernAnfrage>, JsonRejection>,
) -> Response {
    let Ok(Json(a)) = koerper else {
        return antwort(
            &zustand,
            "knowledge_save",
            Fehler::Ungueltig("Invalid input".into()),
        );
    };
    mutieren(&zustand, "knowledge_save", move || op_speichern(a)).await
}

// ---------- Bestaetigen ----------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct EntscheidungAnfrage {
    id: String,
    sha256: String,
    #[serde(default)]
    review: bool,
    #[serde(default)]
    stale_days: Option<u16>,
    #[serde(default)]
    stale_after: Option<String>,
}

const STANDARD_STALE_TAGE: i64 = 90;
const MAX_STALE_TAGE: u16 = 3650;

/// Compute an ISO date (`YYYY-MM-DD`) offset by `days` from `iso`.
fn datum_plus_tage(iso: &str, days: i64) -> Option<String> {
    let mut parts = iso.split('-');
    let year: i32 = parts.next()?.parse().ok()?;
    let month: u8 = parts.next()?.parse().ok()?;
    let day: u8 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let date =
        time::Date::from_calendar_date(year, time::Month::try_from(month).ok()?, day).ok()?;
    let next = date.checked_add(time::Duration::days(days))?;
    Some(format!(
        "{:04}-{:02}-{:02}",
        next.year(),
        next.month() as u8,
        next.day()
    ))
}

fn berechne_neues_stale_after(
    kopf: &[String],
    heute_tag: &str,
    stale_days: Option<u16>,
    stale_after: Option<&str>,
) -> Result<Option<String>, Fehler> {
    if let Some(date) = stale_after {
        if !kopf::iso_datum_gueltig(date) || date <= heute_tag {
            return Err(Fehler::Ungueltig(
                "stale_after must be a future ISO date (YYYY-MM-DD).".into(),
            ));
        }
        return Ok(Some(date.to_owned()));
    }
    if let Some(days) = stale_days {
        if !(1..=MAX_STALE_TAGE).contains(&days) {
            return Err(Fehler::Ungueltig(
                "stale_days must be between 1 and 3650.".into(),
            ));
        }
        return datum_plus_tage(heute_tag, i64::from(days))
            .map(Some)
            .ok_or_else(|| Fehler::Ungueltig("Could not compute stale_after date.".into()));
    }
    let ist_abgelaufen = kopf::wert(kopf, "stale_after")
        .is_some_and(|d| kopf::iso_datum_gueltig(&d) && d.as_str() <= heute_tag);
    if ist_abgelaufen {
        return Ok(datum_plus_tage(heute_tag, STANDARD_STALE_TAGE));
    }
    Ok(None)
}

fn op_bestaetigen(a: EntscheidungAnfrage) -> Result<Value, Fehler> {
    let _s = sperre();
    let (w, scope, git) = bereit(&a.id)?;
    vorpruefung(&git, &[a.id.clone(), log_pfad(scope)])?;
    let g = gelesen(&w, &a.id)?;
    sha_pruefen(&g, &a.sha256)?;
    if g.n.widerspruch {
        return Err(Fehler::Ungueltig(
            "Confirmation is only possible after the conflict is resolved.".into(),
        ));
    }
    let heute_tag = heute();
    let neues_stale_after = match g.z.kopf.as_deref() {
        Some(k) => {
            berechne_neues_stale_after(k, &heute_tag, a.stale_days, a.stale_after.as_deref())?
        }
        None => None,
    };
    let store = bestaetigungen_laden();
    let schon = neues_stale_after.is_none()
        && !g.n.entwurf
        && store.get(&g.id).is_some_and(|e| e.sha256 == g.sha);
    if schon || g.z.kopf.is_none() {
        return Ok(json!({"ok": true, "unchanged": true, "id": a.id, "sha256": g.sha}));
    }
    let mut z = g.z.clone();
    if let Some(k) = z.kopf.as_mut() {
        kopf::setze(k, "verified", "true");
        if kopf::wert(k, "status").as_deref() == Some("draft") {
            kopf::setze(k, "status", "active");
        }
        kopf::setze(k, "updated", &heute_tag);
        if let Some(ref sa) = neues_stale_after {
            kopf::setze(k, "stale_after", sa);
        }
    }
    let bytes = kopf::zusammen(&z).into_bytes();
    let h = Handlung {
        scope,
        git,
        dateien: vec![Datei {
            rel: a.id.clone(),
            neu: Some(bytes.clone()),
        }],
        log_zeile: log_zeile(
            &a.id,
            "Notiz bestätigt",
            "Bestätigung durch Nutzer im Kalnor-Werkbuch",
        ),
        betreff: kommentar_betreff("bestaetige", &a.id),
        index: false,
        bestaetigung: vec![(
            a.id.clone(),
            Some(Bestaetigung {
                sha256: sha(&bytes),
                datum: Some(heute_tag),
            }),
        )],
    };
    let aus = durchfuehren(h)?;
    if a.review {
        durchsicht::entscheidung_zaehlen();
    }
    Ok(antwort_ok(
        &a.id,
        &bytes,
        &aus,
        json!({"stale_after": neues_stale_after}),
    ))
}

pub(in crate::web) async fn bestaetigen(
    State(zustand): State<AppState>,
    koerper: Result<Json<EntscheidungAnfrage>, JsonRejection>,
) -> Response {
    let Ok(Json(a)) = koerper else {
        return antwort(
            &zustand,
            "knowledge_confirm",
            Fehler::Ungueltig("Invalid input".into()),
        );
    };
    mutieren(&zustand, "knowledge_confirm", move || op_bestaetigen(a)).await
}

// ---------- Verwerfen (archivieren) ----------

struct VerwerfenVorbereitet {
    id: String,
    ziel: String,
    bytes: Vec<u8>,
    log: String,
}

fn verwerfen_vorbereiten(
    g: &Gelesen,
    scope: usize,
    wurzel: &Path,
    vergebene_ziele: &mut BTreeSet<String>,
) -> Result<VerwerfenVorbereitet, Fehler> {
    let ordner = SCOPES[scope].0;
    let name = g.id.rsplit('/').next().unwrap_or("notiz.md").to_owned();
    let basis = name.strip_suffix(".md").unwrap_or(&name).to_owned();
    let mut ziel = format!("{ordner}/archiv/{name}");
    let mut n = 2;
    while wurzel.join(&ziel).symlink_metadata().is_ok() || vergebene_ziele.contains(&ziel) {
        ziel = format!("{ordner}/archiv/{basis}-{n}.md");
        n += 1;
        if n > 99 {
            return Err(Fehler::Intern("Archive name not assigned".into()));
        }
    }
    vergebene_ziele.insert(ziel.clone());
    let mut z = g.z.clone();
    if let Some(k) = z.kopf.as_mut() {
        kopf::setze(k, "status", "deprecated");
        kopf::setze(k, "updated", &heute());
    }
    let bytes = kopf::zusammen(&z).into_bytes();
    let log = log_zeile(
        &g.id,
        &format!("Notiz verworfen, archiviert nach {}", ohne_scope(&ziel)),
        "Verworfen durch Nutzer im Kalnor-Werkbuch; nichts gelöscht",
    );
    Ok(VerwerfenVorbereitet {
        id: g.id.clone(),
        ziel,
        bytes,
        log,
    })
}

fn op_verwerfen(a: EntscheidungAnfrage) -> Result<Value, Fehler> {
    let _s = sperre();
    let (w, scope, git) = bereit(&a.id)?;
    let g = gelesen(&w, &a.id)?;
    let mut vergebene = BTreeSet::new();
    let vorb = verwerfen_vorbereiten(&g, scope, &git.wurzel, &mut vergebene)?;
    let mut pfade = vec![a.id.clone(), log_pfad(scope), vorb.ziel.clone()];
    pfade.extend(index_pfade(scope));
    vorpruefung(&git, &pfade)?;
    sha_pruefen(&g, &a.sha256)?;
    let h = Handlung {
        scope,
        git,
        dateien: vec![
            Datei {
                rel: vorb.ziel.clone(),
                neu: Some(vorb.bytes.clone()),
            },
            Datei {
                rel: a.id.clone(),
                neu: None,
            },
        ],
        log_zeile: vorb.log,
        betreff: kommentar_betreff("archiviere", &a.id),
        index: true,
        bestaetigung: vec![(a.id.clone(), None)],
    };
    let aus = durchfuehren(h)?;
    if a.review {
        durchsicht::entscheidung_zaehlen();
    }
    Ok(antwort_ok(
        &vorb.ziel,
        &vorb.bytes,
        &aus,
        json!({"archived_id": vorb.ziel}),
    ))
}

pub(in crate::web) async fn verwerfen(
    State(zustand): State<AppState>,
    koerper: Result<Json<EntscheidungAnfrage>, JsonRejection>,
) -> Response {
    let Ok(Json(a)) = koerper else {
        return antwort(
            &zustand,
            "knowledge_discard",
            Fehler::Ungueltig("Invalid input".into()),
        );
    };
    mutieren(&zustand, "knowledge_discard", move || op_verwerfen(a)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct BatchEintrag {
    id: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct VerwerfenBatchAnfrage {
    items: Vec<BatchEintrag>,
    #[serde(default)]
    review: bool,
}

fn op_verwerfen_batch(a: VerwerfenBatchAnfrage) -> Result<Value, Fehler> {
    if a.items.is_empty() {
        return Err(Fehler::Ungueltig("No note specified.".into()));
    }
    if a.items.len() > MAX_BATCH {
        return Err(Fehler::Ungueltig(format!(
            "At most {MAX_BATCH} notes at once."
        )));
    }
    let mut gesehen = BTreeSet::new();
    for item in &a.items {
        if !gesehen.insert(item.id.as_str()) {
            return Err(Fehler::Ungueltig("Duplicate note ID.".into()));
        }
    }
    let _s = sperre();
    let w = wurzeln()?;
    let mut vergebene = BTreeSet::new();
    let mut gruppen: BTreeMap<usize, (Git, Vec<VerwerfenVorbereitet>)> = BTreeMap::new();
    for item in &a.items {
        let (scope, _) = kennung_pruefen(&item.id)?;
        let git = git_fuer(&w, scope)?;
        let g = gelesen(&w, &item.id)?;
        sha_pruefen(&g, &item.sha256)?;
        let vorb = verwerfen_vorbereiten(&g, scope, &git.wurzel, &mut vergebene)?;
        gruppen
            .entry(scope)
            .or_insert_with(|| (git, Vec::new()))
            .1
            .push(vorb);
    }
    for (scope, (git, liste)) in &gruppen {
        let mut pfade = vec![log_pfad(*scope)];
        pfade.extend(index_pfade(*scope));
        for it in liste {
            pfade.push(it.id.clone());
            pfade.push(it.ziel.clone());
        }
        vorpruefung(git, &pfade)?;
    }
    let count = a.items.len().min(MAX_BATCH);
    let mut commits = Vec::with_capacity(gruppen.len());
    let mut archived_ids = Vec::with_capacity(count);
    let mut warnungen = Vec::new();
    for (scope, (git, liste)) in gruppen {
        let mut dateien = Vec::with_capacity(liste.len() * 2);
        let mut log_gesamt = String::new();
        let mut bestaetigung = Vec::with_capacity(liste.len());
        let betreff = if liste.len() == 1 {
            kommentar_betreff("archiviere", &liste[0].id)
        } else {
            format!(
                "docs(wissen): archiviere {} Notizen in {}",
                liste.len(),
                SCOPES[scope].0
            )
        };
        for it in liste {
            archived_ids.push(it.ziel.clone());
            dateien.push(Datei {
                rel: it.ziel,
                neu: Some(it.bytes),
            });
            dateien.push(Datei {
                rel: it.id.clone(),
                neu: None,
            });
            log_gesamt.push_str(&it.log);
            bestaetigung.push((it.id, None));
        }
        let aus = durchfuehren(Handlung {
            scope,
            git,
            dateien,
            log_zeile: log_gesamt,
            betreff,
            index: true,
            bestaetigung,
        })?;
        commits.push(aus.commit);
        warnungen.extend(aus.warnungen);
    }
    if a.review {
        for _ in 0..count {
            durchsicht::entscheidung_zaehlen();
        }
    }
    Ok(json!({
        "ok": true,
        "commits": commits,
        "count": count,
        "archived_ids": archived_ids,
        "warnings": warnungen,
    }))
}

pub(in crate::web) async fn verwerfen_batch(
    State(zustand): State<AppState>,
    koerper: Result<Json<VerwerfenBatchAnfrage>, JsonRejection>,
) -> Response {
    let Ok(Json(a)) = koerper else {
        return antwort(
            &zustand,
            "knowledge_discard_batch",
            Fehler::Ungueltig("Invalid input".into()),
        );
    };
    mutieren(&zustand, "knowledge_discard_batch", move || {
        op_verwerfen_batch(a)
    })
    .await
}

// ---------- Widerspruch klaeren ----------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct KlaerenAnfrage {
    id: String,
    sha256: String,
    block: usize,
    choice: String,
    #[serde(default)]
    text: Option<String>,
}

fn op_klaeren(a: KlaerenAnfrage) -> Result<Value, Fehler> {
    if let Some(t) = &a.text {
        text_pruefen(t)?;
    }
    let _s = sperre();
    let (w, scope, git) = bereit(&a.id)?;
    vorpruefung(&git, &[a.id.clone(), log_pfad(scope)])?;
    let g = gelesen(&w, &a.id)?;
    sha_pruefen(&g, &a.sha256)?;
    let bloecke = kopf::widersprueche(&g.z.text);
    let Some(block) = bloecke.get(a.block) else {
        return Err(Fehler::Ungueltig(
            "This contradiction no longer exists.".into(),
        ));
    };
    let (ersatz, verworfen, was) = match a.choice.as_str() {
        "a" | "b" => {
            let (gilt, andere) = if a.choice == "a" {
                (&block.a, &block.b)
            } else {
                (&block.b, &block.a)
            };
            let Some(gilt) = gilt else {
                return Err(Fehler::Ungueltig(
                    "Could not parse this statement. Please rephrase it.".into(),
                ));
            };
            (
                kopf::aussage_text(gilt),
                andere.as_ref().map(|x| x.text.clone()).unwrap_or_default(),
                format!("Widerspruch geklärt: {} gilt", a.choice.to_uppercase()),
            )
        }
        "neu" => {
            let t = a.text.clone().unwrap_or_default();
            if t.trim().is_empty() {
                return Err(Fehler::Ungueltig("Rephrasing requires text.".into()));
            }
            (
                t.trim().to_owned(),
                block.zeilen.join(" / "),
                "Widerspruch geklärt: neu formuliert".to_owned(),
            )
        }
        _ => return Err(Fehler::Ungueltig("Invalid selection".into())),
    };
    let ersatz = normalisieren(&ersatz, "\n");
    let ersatz = ersatz.trim_end_matches('\n');
    let mut z = g.z.clone();
    let eol_text = g.z.text.replace("\r\n", "\n");
    let neu_lf = kopf::zeilen_ersetzen(&eol_text, block.von, block.bis, ersatz);
    z.text = normalisieren(&neu_lf, g.z.eol);
    let store = bestaetigungen_laden();
    let vermerk = eigene_aenderung(&mut z, &g, &store);
    let war = !g.n.entwurf;
    let bytes = kopf::zusammen(&z).into_bytes();
    let warum = format!(
        "Geklärt durch Nutzer im Kalnor-Werkbuch; verworfene Aussage: {}",
        kuerzen(&verworfen, 300)
    );
    let h = Handlung {
        scope,
        git,
        dateien: vec![Datei {
            rel: a.id.clone(),
            neu: Some(bytes.clone()),
        }],
        log_zeile: log_zeile(&a.id, &was, &warum),
        betreff: kommentar_betreff("klaere widerspruch in", &a.id),
        index: false,
        bestaetigung: vermerk_belegen(&a.id, vermerk, &bytes, war),
    };
    let aus = durchfuehren(h)?;
    Ok(antwort_ok(
        &a.id,
        &bytes,
        &aus,
        json!({"rejected": verworfen}),
    ))
}

pub(in crate::web) async fn klaeren(
    State(zustand): State<AppState>,
    koerper: Result<Json<KlaerenAnfrage>, JsonRejection>,
) -> Response {
    let Ok(Json(a)) = koerper else {
        return antwort(
            &zustand,
            "knowledge_resolve",
            Fehler::Ungueltig("Invalid input".into()),
        );
    };
    mutieren(&zustand, "knowledge_resolve", move || op_klaeren(a)).await
}

// ---------- Gehoert zu ----------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct ZuordnungAnfrage {
    id: String,
    sha256: String,
    project: String,
}

fn op_zuordnen(a: ZuordnungAnfrage) -> Result<Value, Fehler> {
    let projekt = projekt_pruefen(&a.project)?;
    let _s = sperre();
    let (w, scope, git) = bereit(&a.id)?;
    vorpruefung(&git, &[a.id.clone(), log_pfad(scope)])?;
    let g = gelesen(&w, &a.id)?;
    sha_pruefen(&g, &a.sha256)?;
    if g.z.kopf.is_none() {
        return Err(Fehler::Ungueltig(
            "This note has no frontmatter; its assignment remains derived.".into(),
        ));
    }
    let alt_projekt = g.z.kopf.as_deref().and_then(|k| kopf::wert(k, "projekt"));
    if alt_projekt.as_deref().map(str::to_lowercase) == projekt {
        return Ok(json!({"ok": true, "unchanged": true, "id": a.id, "sha256": g.sha}));
    }
    let store = bestaetigungen_laden();
    let mut z = g.z.clone();
    let vermerk = eigene_aenderung(&mut z, &g, &store);
    if let Some(k) = z.kopf.as_mut() {
        match &projekt {
            Some(p) => kopf::setze(k, "projekt", p),
            None => kopf::entferne(k, "projekt"),
        }
    }
    let war = !g.n.entwurf;
    let bytes = kopf::zusammen(&z).into_bytes();
    let was = match &projekt {
        Some(p) => format!("Zuordnung gesetzt: gehört zu {p}"),
        None => "Zuordnung entfernt (wieder abgeleitet)".to_owned(),
    };
    let h = Handlung {
        scope,
        git,
        dateien: vec![Datei {
            rel: a.id.clone(),
            neu: Some(bytes.clone()),
        }],
        log_zeile: log_zeile(&a.id, &was, "Zuordnung durch Nutzer im Kalnor-Werkbuch"),
        betreff: kommentar_betreff("ordne zu", &a.id),
        index: false,
        bestaetigung: vermerk_belegen(&a.id, vermerk, &bytes, war),
    };
    let aus = durchfuehren(h)?;
    Ok(antwort_ok(&a.id, &bytes, &aus, json!({"project": projekt})))
}

pub(in crate::web) async fn gehoert_zu(
    State(zustand): State<AppState>,
    koerper: Result<Json<ZuordnungAnfrage>, JsonRejection>,
) -> Response {
    let Ok(Json(a)) = koerper else {
        return antwort(
            &zustand,
            "knowledge_project",
            Fehler::Ungueltig("Invalid input".into()),
        );
    };
    mutieren(&zustand, "knowledge_project", move || op_zuordnen(a)).await
}

// ---------- Festhalten (neue Notiz) ----------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct FesthaltenAnfrage {
    title: String,
    text: String,
    visibility: String,
    #[serde(default)]
    project: String,
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    expanded: bool,
    #[serde(default)]
    origin: String,
}

fn festhalten_eingabe_pruefen(
    a: &FesthaltenAnfrage,
) -> Result<(String, String, usize, Option<String>), Fehler> {
    let titel: String = a.title.split_whitespace().collect::<Vec<_>>().join(" ");
    let titel = titel.replace('"', "'");
    if titel.is_empty() || titel.chars().count() > MAX_TITEL || titel.chars().any(char::is_control)
    {
        return Err(Fehler::Ungueltig("Title is missing or too long.".into()));
    }
    if a.text.trim().is_empty() {
        return Err(Fehler::Ungueltig("Text is required.".into()));
    }
    text_pruefen(&a.text)?;
    text_pruefen(&titel)?;
    let herkunft: String = a
        .origin
        .chars()
        .filter(|c| !c.is_control() && *c != '"')
        .take(120)
        .collect();
    text_pruefen(&herkunft)?;
    let (scope, sichtbar) = match a.visibility.as_str() {
        "privat" => (2, false),
        "firma" => (1, true),
        "oeffentlich" => (0, true),
        _ => {
            return Err(Fehler::Ungueltig(
                "Visibility: private, work, or public".into(),
            ));
        }
    };
    if sichtbar && !a.expanded {
        return Err(Fehler::Ungueltig(
            "Broader visibility requires your explicit confirmation.".into(),
        ));
    }
    let projekt = projekt_pruefen(&a.project)?;
    Ok((titel, herkunft, scope, projekt))
}

fn festhalten_rel_pfad(wurzel: &Path, ordner: &str, titel: &str) -> Result<String, Fehler> {
    // Ablage: <scope>/inbox/ (Repo-Regel: im Zweifel inbox, Triage nur auf Zuruf).
    let inbox = wurzel.join(ordner).join("inbox");
    if let Ok(m) = std::fs::symlink_metadata(&inbox)
        && (m.file_type().is_symlink() || !m.is_dir())
    {
        return Err(Fehler::Intern("inbox is not a directory".into()));
    }
    let slug = {
        let s = ascii_slug(titel, 60);
        if s.is_empty() { "notiz".to_owned() } else { s }
    };
    let mut rel = format!("{ordner}/inbox/{slug}.md");
    let mut n = 2;
    while wurzel.join(&rel).symlink_metadata().is_ok() {
        rel = format!("{ordner}/inbox/{slug}-{n}.md");
        n += 1;
        if n > 99 {
            return Err(Fehler::Intern("Filename not assigned".into()));
        }
    }
    Ok(rel)
}

fn op_festhalten(a: FesthaltenAnfrage) -> Result<Value, Fehler> {
    let (titel, herkunft, scope, projekt) = festhalten_eingabe_pruefen(&a)?;
    let _s = sperre();
    let w = wurzeln()?;
    let ordner = SCOPES[scope].0;
    if !w.schreiben.contains(&ordner) {
        return Err(Fehler::Verweigert(
            "Writing to this knowledge repository is not allowed on this machine.".into(),
        ));
    }
    let git = git_fuer(&w, scope)?;
    let rel = festhalten_rel_pfad(&git.wurzel, ordner, &titel)?;
    let mut pfade = vec![rel.clone(), log_pfad(scope)];
    pfade.extend(index_pfade(scope));
    vorpruefung(&git, &pfade)?;
    let heute = heute();
    let mut k: Vec<String> = vec![
        format!("title: {}", kopf::zitiert(&titel)),
        "type: inbox".to_owned(),
        format!("status: {}", if a.confirm { "active" } else { "draft" }),
        format!("created: {heute}"),
        format!("updated: {heute}"),
        format!("verified: {}", a.confirm),
    ];
    if let Some(p) = &projekt {
        k.push(format!("projekt: {p}"));
    }
    let mut quellen = format!("sources: [\"kalnor-werkbuch:{heute}\"");
    if !herkunft.trim().is_empty() {
        quellen.push_str(&format!(", \"{}\"", herkunft.trim()));
    }
    quellen.push(']');
    k.push(quellen);
    let fehler = kopf::validieren(Some(&k));
    if !fehler.is_empty() {
        return Err(Fehler::Intern(format!(
            "Invalid frontmatter: {}",
            fehler.join("; ")
        )));
    }
    let z = kopf::Zerlegt {
        bom: false,
        eol: "\n",
        kopf: Some(k),
        ende: "---\n".to_owned(),
        text: normalisieren(&a.text, "\n"),
    };
    let bytes = kopf::zusammen(&z).into_bytes();
    let was = if a.confirm {
        "Neue Notiz festgehalten und bestätigt"
    } else {
        "Neue Notiz festgehalten (Entwurf)"
    };
    let h = Handlung {
        scope,
        git,
        dateien: vec![Datei {
            rel: rel.clone(),
            neu: Some(bytes.clone()),
        }],
        log_zeile: log_zeile(&rel, was, "Festgehalten durch Nutzer im Kalnor-Werkbuch"),
        betreff: kommentar_betreff("halte fest", &rel),
        index: true,
        bestaetigung: if a.confirm {
            vec![(
                rel.clone(),
                Some(Bestaetigung {
                    sha256: sha(&bytes),
                    datum: Some(heute.clone()),
                }),
            )]
        } else {
            Vec::new()
        },
    };
    let aus = durchfuehren(h)?;
    Ok(antwort_ok(
        &rel,
        &bytes,
        &aus,
        json!({"confirmed": a.confirm}),
    ))
}

pub(in crate::web) async fn festhalten(
    State(zustand): State<AppState>,
    koerper: Result<Json<FesthaltenAnfrage>, JsonRejection>,
) -> Response {
    let Ok(Json(a)) = koerper else {
        return antwort(
            &zustand,
            "knowledge_create",
            Fehler::Ungueltig("Invalid input".into()),
        );
    };
    mutieren(&zustand, "knowledge_create", move || op_festhalten(a)).await
}

// ---------- Rueckgaengig ----------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct RueckgaengigAnfrage {
    commit: String,
}

fn ist_buchhaltung(p: &str) -> bool {
    p.ends_with("pflege-log.md") || p.ends_with("INDEX.md")
}

fn rueckgaengig_repo_finden(w: &Wurzeln, commit: &str) -> Result<Git, Fehler> {
    let mut gefunden: Option<(usize, Git)> = None;
    for (scope, (ordner, _)) in SCOPES.iter().enumerate() {
        if !w.schreiben.contains(ordner) {
            continue;
        }
        let git = git_fuer(w, scope)?;
        if gefunden
            .as_ref()
            .is_some_and(|(_, g)| g.wurzel == git.wurzel)
        {
            continue;
        }
        let rev = format!("{commit}^{{commit}}");
        if git.lauf(&["cat-file", "-e", &rev]).is_ok_and(|e| e.ok) {
            gefunden = Some((scope, git));
            break;
        }
    }
    gefunden
        .map(|(_, git)| git)
        .ok_or_else(|| Fehler::Ungueltig("This action can no longer be found.".into()))
}

fn rueckgaengig_commit_pruefen(
    git: &Git,
    commit: &str,
) -> Result<(usize, Vec<String>, Vec<String>), Fehler> {
    let seither = |t: &str| {
        Fehler::Seither(format!(
            "Undo is not possible: {t} Nothing was overwritten."
        ))
    };
    let nachricht = git
        .text(&["log", "-1", "--format=%B", commit])
        .unwrap_or_default();
    if !nachricht.contains(TRAILER) || !nachricht.starts_with("docs(wissen):") {
        return Err(Fehler::Ungueltig("Not an action from the journal.".into()));
    }
    if !git
        .lauf(&["merge-base", "--is-ancestor", commit, "HEAD"])
        .is_ok_and(|e| e.ok)
    {
        return Err(seither("This action no longer matches the current state."));
    }
    let e = git
        .lauf(&[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            "--no-renames",
            "-z",
            "--root",
            commit,
        ])
        .map_err(|e| Fehler::Intern(format!("diff-tree: {e}")))?;
    let pfade: Vec<String> = e
        .aus
        .split(|b| *b == 0)
        .filter(|t| !t.is_empty())
        .map(|t| String::from_utf8_lossy(t).into_owned())
        .collect();
    if pfade.is_empty() {
        return Err(Fehler::Ungueltig("The action changed nothing.".into()));
    }
    // Scope aus den Pfaden der Handlung (bei einem gemeinsamen Repo teilen sich alle Scopes
    // dieselbe Wurzel, der Fundort sagt dann nichts).
    let Some(scope) = pfade.iter().find_map(|p| {
        SCOPES
            .iter()
            .position(|(o, _)| p.starts_with(&format!("{o}/")))
    }) else {
        return Err(Fehler::Ungueltig("Not an action from the journal.".into()));
    };
    vorpruefung(git, &pfade)?;
    let notiz_pfade: Vec<String> = pfade
        .iter()
        .filter(|p| !ist_buchhaltung(p))
        .cloned()
        .collect();
    let bereich = format!("{commit}..HEAD");
    let mut args: Vec<&str> = vec!["log", "--format=%H", &bereich, "--"];
    args.extend(notiz_pfade.iter().map(String::as_str));
    let spaeter = git
        .text(&args)
        .ok_or_else(|| Fehler::Intern("git log".into()))?;
    if !spaeter.is_empty() {
        return Err(seither("This note has been modified since then."));
    }
    Ok((scope, pfade, notiz_pfade))
}

fn rueckgaengig_bestaetigungen(wurzel: &Path, commit: &str, notiz_pfade: &[String]) -> Vec<String> {
    let mut store = bestaetigungen_laden();
    match ring_finden(commit) {
        Some(e) => {
            for (id, alt) in e.store_vorher {
                match alt {
                    Some(v) => {
                        store.insert(id, v);
                    }
                    None => {
                        store.remove(&id);
                    }
                }
            }
        }
        None => {
            for p in notiz_pfade {
                let id = p.clone();
                let aktuell = std::fs::read(wurzel.join(p)).ok().map(|b| sha(&b));
                if store.get(&id).map(|e| &e.sha256) != aktuell.as_ref() {
                    store.remove(&id);
                }
            }
        }
    }
    let mut warnungen: Vec<String> = Vec::new();
    if bestaetigungen_speichern(&store).is_err() {
        warnungen.push("The confirmation marker could not be reset.".into());
    }
    warnungen
}

fn rueckgaengig_abschliessen(
    w: &Wurzeln,
    git: &Git,
    scope: usize,
    pfade: &[String],
    notiz_pfade: &[String],
) -> Result<(), Fehler> {
    let wurzel = &git.wurzel;
    // Protokoll bleibt append-only: Stand von HEAD plus eine Zeile.
    let log_rel = log_pfad(scope);
    let alt_log = git
        .lauf(&["show", &format!("HEAD:{log_rel}")])
        .ok()
        .filter(|e| e.ok)
        .map(|e| e.aus);
    if pfade.contains(&log_rel) {
        let id = notiz_pfade.first().cloned().unwrap_or_default();
        let zeile = log_zeile(
            &id,
            "Handlung zurückgenommen",
            "Rückgängig durch Nutzer im Kalnor-Werkbuch",
        );
        atomar(
            &wurzel.join(&log_rel),
            &log_anhaengen(alt_log.as_deref(), &zeile, scope),
        )
        .map_err(|e| Fehler::Intern(format!("Protokoll: {e}")))?;
    }
    let mut commit_pfade = pfade.to_vec();
    let index_war = pfade.iter().any(|p| p.ends_with("INDEX.md"));
    if index_war {
        for p in pfade.iter().filter(|p| p.ends_with("INDEX.md")) {
            lauf_ok(
                git,
                &["checkout".into(), "HEAD".into(), "--".into(), p.clone()],
                "git checkout",
            )?;
        }
        let _ = index_erzeugen(&w.repo);
        for p in index_pfade(scope) {
            if !commit_pfade.contains(&p) && wurzel.join(&p).exists() {
                let geaendert = git
                    .offen(std::slice::from_ref(&p))
                    .is_ok_and(|o| !o.is_empty());
                if geaendert {
                    commit_pfade.push(p);
                }
            }
        }
    }
    // `revert --no-commit` hat die Notizen schon vorgemerkt; nur vorhandene Dateien
    // (Protokoll, INDEX) werden neu hinzugefuegt.
    let mut add: Vec<String> = ["add", "-A", "--"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    add.extend(
        commit_pfade
            .iter()
            .filter(|p| wurzel.join(p).exists())
            .cloned(),
    );
    lauf_ok(git, &add, "git add")?;
    let betreff = format!(
        "docs(wissen): nimm Aenderung an {} zurueck",
        notiz_pfade.first().map(|p| stamm(p)).unwrap_or_default()
    );
    let mut c: Vec<String> = [
        "commit",
        "-m",
        &betreff,
        "-m",
        &format!("{TRAILER} (rueckgaengig)"),
        "--",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    c.extend(commit_pfade.iter().cloned());
    lauf_ok(git, &c, "git commit")
}

fn op_rueckgaengig(a: RueckgaengigAnfrage) -> Result<Value, Fehler> {
    if a.commit.len() != 40 || !a.commit.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(Fehler::Ungueltig("Invalid commit".into()));
    }
    let seither = |t: &str| {
        Fehler::Seither(format!(
            "Undo is not possible: {t} Nothing was overwritten."
        ))
    };
    let _s = sperre();
    let w = wurzeln()?;
    let git = rueckgaengig_repo_finden(&w, &a.commit)?;
    let (scope, pfade, notiz_pfade) = rueckgaengig_commit_pruefen(&git, &a.commit)?;
    let wurzel = git.wurzel.clone();
    let vorher = schnappschuss(&wurzel, &pfade);
    let zuruecksetzen = |git: &Git| {
        let mut reset: Vec<String> = ["reset", "--"].iter().map(|s| (*s).to_owned()).collect();
        reset.extend(pfade.iter().cloned());
        let _ = lauf_ok(git, &reset, "git reset");
        let _ = git.lauf(&["revert", "--quit"]);
        wiederherstellen(&wurzel, &vorher);
    };
    let rev = git
        .lauf(&["revert", "--no-commit", &a.commit])
        .map_err(|e| Fehler::Intern(format!("git revert: {e}")))?;
    if !rev.ok {
        // Nur Buchhaltungsdateien (Protokoll, INDEX) duerfen kollidieren: dort gilt der
        // aktuelle Stand; die Notiz selbst nie.
        let st = git
            .lauf(&["status", "--porcelain=v1", "-z"])
            .map_err(|e| Fehler::Intern(format!("git status: {e}")))?;
        let unmerged: Vec<String> = st
            .aus
            .split(|b| *b == 0)
            .filter(|t| {
                t.len() > 3
                    && (t[0] == b'U'
                        || t[1] == b'U'
                        || (t[0] == b'A' && t[1] == b'A')
                        || (t[0] == b'D' && t[1] == b'D'))
            })
            .map(|t| String::from_utf8_lossy(&t[3..]).into_owned())
            .collect();
        if unmerged.is_empty() || unmerged.iter().any(|p| !ist_buchhaltung(p)) {
            zuruecksetzen(&git);
            return Err(seither("Could not cleanly reset the note."));
        }
        for p in &unmerged {
            let r = lauf_ok(
                &git,
                &["checkout".into(), "HEAD".into(), "--".into(), p.clone()],
                "git checkout",
            );
            if let Err(f) = r {
                zuruecksetzen(&git);
                return Err(f);
            }
        }
    }
    if let Err(f) = rueckgaengig_abschliessen(&w, &git, scope, &pfade, &notiz_pfade) {
        zuruecksetzen(&git);
        return Err(f);
    }
    let warnungen = rueckgaengig_bestaetigungen(&wurzel, &a.commit, &notiz_pfade);
    let neu = git.text(&["rev-parse", "HEAD"]).unwrap_or_default();
    Ok(
        json!({"ok": true, "commit": neu, "reverted": a.commit, "ids": notiz_pfade, "warnings": warnungen}),
    )
}

pub(in crate::web) async fn rueckgaengig(
    State(zustand): State<AppState>,
    koerper: Result<Json<RueckgaengigAnfrage>, JsonRejection>,
) -> Response {
    let Ok(Json(a)) = koerper else {
        return antwort(
            &zustand,
            "knowledge_undo",
            Fehler::Ungueltig("Invalid input".into()),
        );
    };
    mutieren(&zustand, "knowledge_undo", move || op_rueckgaengig(a)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_ist_ascii() {
        assert_eq!(
            ascii_slug("Größe: Über Äpfel & Öl!", 60),
            "groesse-ueber-aepfel-oel"
        );
        assert_eq!(ascii_slug("  --  ", 60), "");
        assert_eq!(ascii_slug(&"a".repeat(100), 10), "aaaaaaaaaa");
    }

    #[test]
    fn normalisieren_haengt_zeilenende_an() {
        assert_eq!(normalisieren("a\r\nb", "\n"), "a\nb\n");
        assert_eq!(normalisieren("a\nb\n", "\r\n"), "a\r\nb\r\n");
        assert_eq!(normalisieren("", "\n"), "");
    }

    #[test]
    fn protokollzeile_bleibt_eine_zeile() {
        let z = log_zeile("private/inbox/x.md", "a | b\nc", "d");
        assert_eq!(z.matches('\n').count(), 1);
        assert!(z.contains("| inbox/x.md | a / b c | d"));
    }

    #[test]
    fn zeilenaenderung_zaehlt_mitte() {
        assert_eq!(zeilen_aenderung("a\nb\nc\n", "a\nX\nY\nc\n"), (2, 1));
        assert_eq!(zeilen_aenderung("a\n", "a\n"), (0, 0));
    }

    #[test]
    fn projektname_wird_geprueft() {
        assert_eq!(
            projekt_pruefen(" Homelab ").unwrap().as_deref(),
            Some("homelab")
        );
        assert!(projekt_pruefen("").unwrap().is_none());
        assert!(projekt_pruefen("a b").is_err());
        assert!(projekt_pruefen("../x").is_err());
    }
}
