//! Native Verwaltung und Pruefung der Wissensquelle (`kalnor wissen`).
//!
//! Loest schrittweise `generate_index.py`, `wartung.py` und `fmlib.py` im Rust-Core ab:
//! `index` (INDEX.md erzeugen), `check` (Frontmatter-, Link-, Stale-, Konflikt-,
//! Geheimnis- und BOM-Pruefung), `search` (gefilterte Volltextsuche) und `read`.

use std::collections::BTreeMap;
#[cfg(not(windows))]
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value, json};

use crate::cli::{WissenArgs, WissenBefehl};
use crate::fehler::Fehler;
#[cfg(not(windows))]
use crate::kette::dateien::atomar_schreiben;
use crate::konfig::konfig_verzeichnis;

#[cfg(windows)]
mod index_windows;
#[cfg(windows)]
pub(crate) mod windows;

mod check;
mod frontmatter;
mod suche;
#[cfg(all(test, not(windows)))]
mod tests;

pub use check::{CheckBericht, pruefe_bestand};
#[cfg(all(test, not(windows)))]
use check::{scanne_geheimnismuster, scanne_url_passwoerter};
pub use frontmatter::{offene_konflikte, parse_frontmatter, validiere_frontmatter, wiki_links};
use frontmatter::{ohne_frontmatter, parse_tags};
pub use suche::{
    GeleseneNotiz, SuchTreffer, lese_fuer_lauf, lese_notiz, suche_fuer_lauf, suche_notizen,
};

const SCOPES: [&str; 3] = ["private", "work", "public"];
const SKIP_DIRS: [&str; 4] = ["_meta", "ai", "secrets", "daily"];
const SKIP_ROOT_FILES: [&str; 6] = [
    "INDEX.md",
    "README.md",
    "CLAUDE.md",
    "AGENTS.md",
    "log.md",
    "pflege-log.md",
];

const PFLICHTFELDER: [&str; 5] = ["title", "type", "status", "created", "updated"];
const ERLAUBTE_TYPEN: [&str; 6] = [
    "kontext",
    "projekt",
    "bereich",
    "wissen",
    "entscheidung",
    "inbox",
];
const ERLAUBTE_STATUS: [&str; 3] = ["draft", "active", "deprecated"];

const MAX_TIEFE: usize = 10;
const MAX_DATEIEN: usize = 5000;
const MAX_DATEI_BYTES: u64 = 1024 * 1024;
const MAX_SUCHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_WOERTER: usize = 8;
const MAX_FUNDSATZ: usize = 180;
const BINAER_ENDUNGEN: [&str; 10] = [
    "png", "jpg", "jpeg", "gif", "pdf", "zip", "db", "woff", "woff2", "ico",
];

/// Freigegebene Scopes laut `sources.json`.
#[derive(Debug, Clone)]
pub struct Quellen {
    /// Ob die aeltere Ein-Repo-Konfiguration aktiv ist.
    pub legacy: bool,
    /// Ob `run.mode = "full-desktop"` aktiviert ist.
    pub full_desktop: bool,
    /// Lese-Wurzelverzeichnisse je Scope-Name.
    pub read_roots: BTreeMap<String, PathBuf>,
    /// Schreib-Wurzelverzeichnisse je Scope-Name.
    pub write_roots: BTreeMap<String, PathBuf>,
}

/// Liest die primaere `sources.json` aus `KALNOR_CONFIG` (bzw. `~/.config/kalnor/sources.json`),
/// mit Uebergangs-Rueckfall auf `~/.config/aios/sources.json` nur bei `NotFound`.
#[cfg(not(windows))]
fn lese_sources_datei(konfig: Option<&Path>, home: &Path) -> Result<String, String> {
    if let Some(primaer) = konfig.map(|k| k.join("sources.json")) {
        match fs::read_to_string(&primaer) {
            Ok(text) => return Ok(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "Quellenfreigabe {} unlesbar: {e}",
                    primaer.display()
                ));
            }
        }
    }
    let aios = home.join(".config/aios/sources.json");
    fs::read_to_string(&aios).map_err(|_| {
        "Wissensquellen nicht freigegeben (`sources.json` fehlt oder ist unlesbar)".to_owned()
    })
}

#[cfg(windows)]
fn lese_sources_datei(konfig: Option<&Path>, home: &Path) -> Result<String, String> {
    lese_sources_datei_windows(konfig, home, false)
}

#[cfg(windows)]
fn lese_sources_datei_windows(
    konfig: Option<&Path>,
    home: &Path,
    schreibfreigabe: bool,
) -> Result<String, String> {
    const MAX_QUELLEN_BYTES: u64 = 256 * 1024;
    let pfad = Path::new("sources.json");
    let laden = |ordner: &Path| {
        let basis = windows::Wurzel::oeffnen(ordner)?;
        if schreibfreigabe {
            crate::env_sync::vorfahren_pruefen(&basis)?;
            crate::env_sync::pruefe_vertrauen(basis.ordner_handle())?;
        }
        let datei = basis.oeffne_datei(pfad)?;
        if schreibfreigabe {
            crate::env_sync::pruefe_vertrauen(&datei)?;
        }
        let mut inhalt = Vec::new();
        datei.take(MAX_QUELLEN_BYTES + 1).read_to_end(&mut inhalt)?;
        if inhalt.len() as u64 > MAX_QUELLEN_BYTES {
            return Err(std::io::Error::other(
                "Quellenfreigabe ueberschreitet 256 KiB",
            ));
        }
        String::from_utf8(inhalt).map_err(std::io::Error::other)
    };
    if let Some(ordner) = konfig {
        match laden(ordner) {
            Ok(text) => return Ok(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Quellenfreigabe nicht sicher lesbar: {e}")),
        }
    }
    laden(&home.join(".config/aios")).map_err(|e| format!("Wissensquellen nicht freigegeben: {e}"))
}

/// Parst einen Quellenvertrag (`version: 1`, `sources.{private,work,public}`).
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn der Text kein gueltiges JSON-Objekt mit `version: 1` ist,
/// `sources` fehlt oder ein Scope unbekannt bzw. unvollstaendig ist.
pub fn quellen_aus_str(text: &str) -> Result<Quellen, String> {
    let wert: Value = serde_json::from_str(text)
        .map_err(|e| format!("sources.json ist kein gueltiges JSON: {e}"))?;
    let obj = wert
        .as_object()
        .ok_or_else(|| "sources.json muss ein Objekt sein".to_owned())?;
    if obj.get("version").and_then(Value::as_u64) != Some(1) {
        return Err("sources.json: version muss 1 sein".to_owned());
    }
    let legacy = obj.get("legacy").and_then(Value::as_bool).unwrap_or(false);
    let full_desktop = obj.get("run").and_then(Value::as_object).is_some_and(|r| {
        r.get("mode").and_then(Value::as_str) == Some("full-desktop")
            && r.get("enabled").and_then(Value::as_bool) == Some(true)
    });
    let sources = obj
        .get("sources")
        .and_then(Value::as_object)
        .ok_or_else(|| "sources.json: Feld sources fehlt".to_owned())?;

    let mut read_roots = BTreeMap::new();
    let mut write_roots = BTreeMap::new();
    for (scope, eintrag) in sources {
        if !SCOPES.contains(&scope.as_str()) {
            return Err(format!("sources.json: unbekannter Scope {scope}"));
        }
        let Some(eobj) = eintrag.as_object() else {
            return Err(format!("sources.json: Scope {scope} ist kein Objekt"));
        };
        let Some(root_str) = eobj.get("root").and_then(Value::as_str) else {
            return Err(format!("sources.json: root fehlt fuer {scope}"));
        };
        let root = PathBuf::from(root_str);
        if !root.is_absolute() {
            continue;
        }
        #[cfg(not(windows))]
        if !root.is_dir() {
            continue;
        }
        let lesen = eobj.get("read").and_then(Value::as_bool) == Some(true);
        let schreiben = eobj.get("write").and_then(Value::as_bool) == Some(true);
        if lesen {
            read_roots.insert(scope.clone(), root.clone());
        }
        if schreiben && lesen {
            write_roots.insert(scope.clone(), root);
        }
    }
    Ok(Quellen {
        legacy,
        full_desktop,
        read_roots,
        write_roots,
    })
}

/// Laedt `Quellen` ueber `KALNOR_CONFIG` / `HOME`.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn `HOME`/`USERPROFILE` fehlt, `sources.json` nicht lesbar ist
/// oder der Quellenvertrag ungueltig ist.
pub fn quellen_laden() -> Result<Quellen, String> {
    quellen_laden_mit(lese_sources_datei)
}

fn quellen_laden_mit(
    lesen: impl FnOnce(Option<&Path>, &Path) -> Result<String, String>,
) -> Result<Quellen, String> {
    #[cfg(windows)]
    let home = crate::konfig::home().ok_or_else(|| "USERPROFILE nicht gesetzt".to_owned())?;
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "HOME nicht gesetzt".to_owned())?;
    let konfig = konfig_verzeichnis();
    let text = lesen(konfig.as_deref(), &home)?;
    quellen_aus_str(&text)
}

/// Hermetische optionale Variante von [`quellen_laden`] fuer Laufzeit-Pruefungen und
/// Broker-Werkzeuge:
/// - In Bibliotheks-Unit-Tests (`cfg!(test)`) ohne gesetztes `KALNOR_CONFIG` immer `None`.
/// - Ist `KALNOR_CONFIG` ausdruecklich gesetzt, zaehlt ausschliesslich `<KALNOR_CONFIG>/sources.json`
///   (kein Rueckfall auf `~/.config/aios/sources.json`).
/// - Sonst wie [`quellen_laden`] ueber `~/.config/kalnor/sources.json` bzw. `~/.config/aios/sources.json`.
#[must_use]
pub fn quellen_laden_optional() -> Option<Quellen> {
    if let Some(pfad) = std::env::var_os("KALNOR_CONFIG").filter(|w| !w.is_empty()) {
        let text = fs::read_to_string(Path::new(&pfad).join("sources.json")).ok()?;
        return quellen_aus_str(&text).ok();
    }
    if cfg!(test) {
        return None;
    }
    let home = PathBuf::from(std::env::var_os("HOME").filter(|w| !w.is_empty())?);
    let konfig = konfig_verzeichnis();
    let text = lese_sources_datei(konfig.as_deref(), &home).ok()?;
    quellen_aus_str(&text).ok()
}

/// Bestimmt die verbindliche Mindest-Vertraulichkeitsklasse fuer `cwd_kanonisch`, wenn der
/// Ordner in oder auf einer Wissensquelle aus `sources.json` liegt:
/// - Unter `<root>/private` oder `<root>/work`: `AboCli` (`subscription`).
/// - Unter `<root>/public`: `ApiExtern` (`external`).
/// - Direkt auf `<root>` (z. B. Multi-Scope-Checkout `kalnor-wissen`): `AboCli`, sobald `private`
///   oder `work` diese Wurzel nutzt, sonst `ApiExtern`.
#[must_use]
pub fn scope_mindestklasse_aus(
    quellen: &Quellen,
    cwd_kanonisch: &Path,
) -> Option<(kalnor_sandbox::Vertraulichkeitsklasse, String)> {
    use kalnor_sandbox::Vertraulichkeitsklasse;

    let mut alle_wurzeln: BTreeMap<&str, PathBuf> = BTreeMap::new();
    for scope in SCOPES {
        if let Some(r) = quellen
            .read_roots
            .get(scope)
            .or_else(|| quellen.write_roots.get(scope))
        {
            let kanon = fs::canonicalize(r).unwrap_or_else(|_| r.clone());
            alle_wurzeln.insert(scope, kanon);
        }
    }
    // 1. Spezifischer Scope-Unterordner (`<root>/private`, `<root>/work`, `<root>/public`).
    for (scope, klasse) in [
        ("private", Vertraulichkeitsklasse::AboCli),
        ("work", Vertraulichkeitsklasse::AboCli),
        ("public", Vertraulichkeitsklasse::ApiExtern),
    ] {
        if let Some(wurzel) = alle_wurzeln.get(scope)
            && cwd_kanonisch.starts_with(wurzel.join(scope))
        {
            return Some((klasse, format!("sources.json ({scope})")));
        }
    }
    // 2. Gemeinsame Wurzel selbst (oder Verwaltungsordner wie `_meta/`): strengster enthaltener Scope.
    let mut strengste: Option<(Vertraulichkeitsklasse, &str)> = None;
    for (scope, klasse) in [
        ("private", Vertraulichkeitsklasse::AboCli),
        ("work", Vertraulichkeitsklasse::AboCli),
        ("public", Vertraulichkeitsklasse::ApiExtern),
    ] {
        if let Some(wurzel) = alle_wurzeln.get(scope)
            && cwd_kanonisch.starts_with(wurzel)
            && strengste.is_none_or(|(bisher, _)| klasse > bisher)
        {
            strengste = Some((klasse, scope));
        }
    }
    strengste.map(|(k, s)| (k, format!("sources.json ({s})")))
}

fn kein_symlink_ordner(pfad: &Path) -> bool {
    fs::symlink_metadata(pfad).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

fn teil_zulaessig(teil: &str) -> bool {
    !teil.is_empty()
        && !teil.starts_with('.')
        && !teil.contains(['/', '\\', ':', '\0'])
        && !teil.chars().any(char::is_control)
}

fn ordner_gesperrt(name: &str) -> bool {
    #[cfg(windows)]
    return SKIP_DIRS.iter().any(|teil| teil.eq_ignore_ascii_case(name));
    #[cfg(not(windows))]
    SKIP_DIRS.contains(&name)
}

#[cfg(not(windows))]
fn lese_regulaer_begrenzt(pfad: &Path, grenze: u64) -> Result<Option<String>, String> {
    let meta =
        fs::symlink_metadata(pfad).map_err(|e| format!("{} nicht lesbar: {e}", pfad.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("{} ist keine regulaere Datei", pfad.display()));
    }
    if meta.len() > grenze {
        return Ok(None);
    }
    let mut datei = File::open(pfad).map_err(|e| format!("{} oeffnen: {e}", pfad.display()))?;
    let mut puffer = Vec::new();
    datei
        .by_ref()
        .take(grenze + 1)
        .read_to_end(&mut puffer)
        .map_err(|e| format!("{} lesen: {e}", pfad.display()))?;
    if puffer.len() as u64 > grenze {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&puffer).into_owned()))
}

/// Sammelt alle Notizen der angegebenen `scopes` unter `wurzel` als `(rel_posix, abs_path)`,
/// strikt case-sensitiv nach POSIX-Pfad sortiert (ohne Symlinks).
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn ein Ordner nicht lesbar ist oder das Limit `MAX_DATEIEN`
/// ueberschritten wird.
#[cfg(not(windows))]
pub fn sammle_notizen(wurzel: &Path, scopes: &[&str]) -> Result<Vec<(String, PathBuf)>, String> {
    let mut ergebnis = Vec::new();
    for scope in scopes {
        let scope_dir = wurzel.join(scope);
        if !kein_symlink_ordner(&scope_dir) {
            continue;
        }
        let mut stapel = vec![(scope_dir, vec![(*scope).to_owned()])];
        while let Some((ordner, teile)) = stapel.pop() {
            let eintraege = fs::read_dir(&ordner)
                .map_err(|e| format!("Ordner {} lesen: {e}", ordner.display()))?;
            for eintrag in eintraege.flatten() {
                let pfad = eintrag.path();
                let Ok(meta) = fs::symlink_metadata(&pfad) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    continue;
                }
                let name_os = eintrag.file_name();
                let Some(name) = name_os.to_str() else {
                    continue;
                };
                if !teil_zulaessig(name) {
                    continue;
                }
                let mut neu = teile.clone();
                neu.push(name.to_owned());
                if meta.is_dir() {
                    if SKIP_DIRS.contains(&name) || neu.len() > MAX_TIEFE {
                        continue;
                    }
                    stapel.push((pfad, neu));
                } else if meta.is_file() && name.ends_with(".md") && name.len() > 3 {
                    if neu.len() == 2 && name.eq_ignore_ascii_case("pflege-log.md") {
                        continue;
                    }
                    ergebnis.push((neu.join("/"), pfad));
                    if ergebnis.len() > MAX_DATEIEN {
                        return Err("zu viele Notizen".to_owned());
                    }
                }
            }
        }
    }
    // Wurzeldateien bleiben durch Scope-Start ausgeschlossen; Liste pruefen fuer Sicherheit.
    ergebnis.retain(|(rel, _)| !SKIP_ROOT_FILES.contains(&rel.as_str()));
    ergebnis.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(ergebnis)
}

fn sammle_aus_quellen(
    quellen: &Quellen,
    schreibend: bool,
) -> Result<Vec<(String, PathBuf)>, String> {
    let mut nach_wurzel: BTreeMap<PathBuf, Vec<&str>> = BTreeMap::new();
    let quelle = if schreibend {
        &quellen.write_roots
    } else {
        &quellen.read_roots
    };
    for scope in SCOPES {
        if let Some(root) = quelle.get(scope) {
            nach_wurzel.entry(root.clone()).or_default().push(scope);
        }
    }
    let mut gesamt = Vec::new();
    for (root, scopes) in nach_wurzel {
        gesamt.extend(sammle_notizen(&root, &scopes)?);
    }
    gesamt.sort_by(|a, b| a.0.cmp(&b.0));
    if gesamt.len() > MAX_DATEIEN {
        return Err("zu viele Notizen".to_owned());
    }
    Ok(gesamt)
}

/// Rendert `INDEX.md` deterministisch aus den gesammelten Notizen.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn eine Notizdatei nicht sicher oder nicht als regulaere Datei
/// gelesen werden kann.
#[cfg(not(windows))]
pub fn rendere_index(notizen: &[(String, PathBuf)]) -> Result<(String, usize), String> {
    rendere_index_eintraege(notizen.iter().map(|(rel, pfad)| {
        let text = lese_regulaer_begrenzt(pfad, MAX_DATEI_BYTES)?.unwrap_or_default();
        Ok((rel.clone(), index_titel(rel, &text)))
    }))
}

fn index_titel(rel: &str, text: &str) -> String {
    let fm = parse_frontmatter(text);
    let stem = Path::new(rel)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("notiz");
    fm.get("title")
        .filter(|t| !t.is_empty())
        .cloned()
        .unwrap_or_else(|| stem.to_owned())
}

fn rendere_index_eintraege(
    eintraege: impl Iterator<Item = Result<(String, String), String>>,
) -> Result<(String, usize), String> {
    let mut gruppen: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut anzahl = 0usize;
    for eintrag in eintraege {
        let (rel, titel) = eintrag?;
        let gruppe = Path::new(&rel)
            .parent()
            .and_then(|p| p.to_str())
            .filter(|p| !p.is_empty())
            .unwrap_or(".")
            .to_owned();
        gruppen.entry(gruppe).or_default().push((rel, titel));
        anzahl += 1;
    }

    let mut out = String::from(
        "# Index\n\nGeneriert aus Frontmatter (kalnor wissen index). Nicht manuell bearbeiten.\n\n",
    );
    for (gruppe, mut eintraege) in gruppen {
        out.push_str(&format!("## {gruppe}\n\n"));
        eintraege.sort_by(|a, b| a.0.cmp(&b.0));
        for (rel, titel) in eintraege {
            out.push_str(&format!("- [{rel}]({rel}) - {titel}\n"));
        }
        out.push('\n');
    }
    Ok((out, anzahl))
}

#[derive(Serialize)]
struct IndexZiel {
    path: PathBuf,
    scope: String,
    notes: usize,
}

#[cfg(not(windows))]
struct IndexGruppe {
    scope: String,
    root: PathBuf,
    notizen: Vec<(String, PathBuf)>,
}

#[cfg(not(windows))]
fn schreibe_index_dateien(quellen: &Quellen) -> Result<Vec<IndexZiel>, String> {
    if quellen.write_roots.is_empty() {
        return Err("INDEX-Generierung mangels Schreibfreigabe abgebrochen".to_owned());
    }
    if quellen.legacy && quellen.write_roots.len() != SCOPES.len() {
        return Err(
            "INDEX-Generierung: legacy-Checkout verlangt Schreibfreigabe fuer alle drei Scopes"
                .to_owned(),
        );
    }
    let gruppen: Vec<IndexGruppe> = if quellen.legacy {
        let wurzel = quellen
            .write_roots
            .values()
            .next()
            .ok_or_else(|| "Keine Schreibwurzel".to_owned())?
            .clone();
        let notizen = sammle_notizen(&wurzel, &SCOPES)?;
        vec![IndexGruppe {
            scope: "alle".to_owned(),
            root: wurzel,
            notizen,
        }]
    } else {
        let mut liste = Vec::new();
        for scope in SCOPES {
            if let Some(root) = quellen.write_roots.get(scope) {
                let notizen = sammle_notizen(root, &[scope])?;
                liste.push(IndexGruppe {
                    scope: scope.to_owned(),
                    root: root.clone(),
                    notizen,
                });
            }
        }
        liste
    };

    let mut geschrieben = Vec::new();
    for g in gruppen {
        let ziel = g.root.join("INDEX.md");
        if fs::symlink_metadata(&ziel).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!("INDEX-Ziel {} ist ein Symlink", ziel.display()));
        }
        let (inhalt, count) = rendere_index(&g.notizen)?;
        atomar_schreiben(&ziel, inhalt.as_bytes())
            .map_err(|e| format!("INDEX {} schreiben: {e}", ziel.display()))?;
        geschrieben.push(IndexZiel {
            path: ziel,
            scope: g.scope,
            notes: count,
        });
    }
    Ok(geschrieben)
}

/// Erzeugt `INDEX.md` fuer den Web-Schreibweg (`web/wissen/pflege.rs`) ohne Python-Skript.
/// Nutzt vorhandene `sources.json` oder faellt fuer lokale Test-Repos auf die in `wurzel`
/// existierenden Scopes zurueck.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn das Sammeln der Notizen, das Lesen oder das atomare Schreiben
/// von `INDEX.md` fehlschlaegt.
#[cfg(not(windows))]
pub fn index_erzeugen_fuer_pflege(wurzel: &Path) -> Result<(), String> {
    let kanon_wurzel = fs::canonicalize(wurzel).unwrap_or_else(|_| wurzel.to_path_buf());
    if let Ok(quellen) = quellen_laden() {
        let passende_scopes: Vec<&str> = SCOPES
            .iter()
            .copied()
            .filter(|s| {
                quellen.write_roots.get(*s).is_some_and(|r| {
                    fs::canonicalize(r).unwrap_or_else(|_| r.clone()) == kanon_wurzel
                })
            })
            .collect();
        if !passende_scopes.is_empty() {
            let scopes = if quellen.legacy {
                &SCOPES[..]
            } else {
                &passende_scopes[..]
            };
            let notizen = sammle_notizen(wurzel, scopes)?;
            let (inhalt, _) = rendere_index(&notizen)?;
            return atomar_schreiben(&wurzel.join("INDEX.md"), inhalt.as_bytes())
                .map_err(|e| format!("INDEX schreiben: {e}"));
        }
    }
    let notizen = sammle_notizen(wurzel, &SCOPES)?;
    let (inhalt, _) = rendere_index(&notizen)?;
    atomar_schreiben(&wurzel.join("INDEX.md"), inhalt.as_bytes())
        .map_err(|e| format!("INDEX schreiben: {e}"))
}

// ---------- Wartungspruefungen (`kalnor wissen check`) ----------

fn drucke_check_bericht(b: &CheckBericht, als_json: bool) -> Result<i32, Fehler> {
    if als_json {
        let _ =
            crate::terminal::stdout_zeile(serde_json::to_string_pretty(b).map_err(Fehler::Json)?)?;
    } else {
        let mut aus = format!("# Wartungsreport ({} Notizen)\n\n", b.notes_total);
        for (titel, liste) in [
            ("Frontmatter-Verstoesse", &b.frontmatter),
            ("Kaputte oder mehrdeutige Wiki-Links", &b.links),
            ("stale_after ueberschritten", &b.stale),
            ("Drafts (Review ausstehend)", &b.drafts),
            ("Offene KONFLIKT-Bloecke", &b.conflicts),
            ("Klartext-Geheimnisse (versioniert)", &b.secrets),
            ("UTF-8-BOM in Textdateien", &b.bom),
            ("Verwaiste Notizen (unverlinkt)", &b.orphans),
        ] {
            aus.push_str(&format!("## {titel}: {}\n", liste.len()));
            for e in liste {
                aus.push_str(&format!("- {e}\n"));
            }
            aus.push('\n');
        }
        aus.push_str(&format!(
            "Summe pruefwuerdiger Befunde: {}\n",
            b.errors_total
        ));
        let _ = crate::terminal::stdout_text(&aus)?;
    }
    Ok(if b.errors_total == 0 { 0 } else { 1 })
}

/// CLI-Dispatcher fuer `kalnor wissen ...`.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn die Quellenfreigabe fehlt oder ungueltig ist, der ausgewaehlte
/// Unterbefehl fehlschlaegt oder die Ausgabe nicht geschrieben werden kann.
pub fn ausfuehren(args: WissenArgs) -> Result<i32, Fehler> {
    #[cfg(windows)]
    let quellen = if matches!(args.befehl, WissenBefehl::Index { .. }) {
        quellen_laden_mit(|konfig, home| lese_sources_datei_windows(konfig, home, true))
    } else {
        quellen_laden()
    }
    .map_err(Fehler::Bedienung)?;
    #[cfg(not(windows))]
    let quellen = quellen_laden().map_err(Fehler::Bedienung)?;
    match args.befehl {
        WissenBefehl::Index { json: als_json } => {
            #[cfg(not(windows))]
            let ziele = schreibe_index_dateien(&quellen).map_err(Fehler::Bedienung)?;
            #[cfg(windows)]
            let ziele =
                index_windows::schreibe_index_dateien(&quellen).map_err(Fehler::Bedienung)?;
            if als_json {
                println!("{}", json!({"ok": true, "written": ziele}));
            } else {
                for z in ziele {
                    println!("{} ({}): {} Notizen", z.path.display(), z.scope, z.notes);
                }
            }
            Ok(0)
        }
        WissenBefehl::Check {
            include_drafts,
            json: als_json,
        } => {
            let b = pruefe_bestand(&quellen, include_drafts)
                .map_err(|e| Fehler::Io(std::io::Error::other(e)))?;
            drucke_check_bericht(&b, als_json)
        }
        WissenBefehl::Search {
            query,
            scope,
            limit,
            json: als_json,
        } => {
            let treffer = suche_notizen(&quellen, &query, scope.as_deref(), limit)
                .map_err(Fehler::Bedienung)?;
            if als_json {
                let _ = crate::terminal::stdout_zeile(json!({"query": query, "hits": treffer}))?;
            } else if treffer.is_empty() {
                let _ = crate::terminal::stdout_zeile("Keine Treffer.")?;
            } else {
                for t in treffer {
                    if !crate::terminal::stdout_zeile(format_args!("{}  ({})", t.id, t.title))? {
                        return Ok(0);
                    }
                    if let Some(s) = t.snippet
                        && !crate::terminal::stdout_zeile(format_args!("  {s}"))?
                    {
                        return Ok(0);
                    }
                }
            }
            Ok(0)
        }
        WissenBefehl::Read { id, json: als_json } => {
            let notiz = lese_notiz(&quellen, &id).map_err(Fehler::Bedienung)?;
            if als_json {
                let _ = crate::terminal::stdout_zeile(
                    serde_json::to_string_pretty(&notiz).map_err(Fehler::Json)?,
                )?;
            } else {
                let _ = crate::terminal::stdout_text(&notiz.text)?;
                if !notiz.text.ends_with('\n') {
                    let _ = crate::terminal::stdout_zeile("")?;
                }
            }
            Ok(0)
        }
    }
}
