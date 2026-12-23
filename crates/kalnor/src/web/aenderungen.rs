//! Routen der Arbeitsflaeche rund um Aenderungen einer Arbeitskopie.
//!
//! Lesende Routen nutzen die Bibliothek `kalnor-arbeitskopie` direkt;
//! Uebernehmen und Verwerfen laufen als echter Kindprozess `kalnor
//! uebernehmen|verwerfen --json`, damit Uebernahme und Ledger-Ereignis an
//! einer Stelle bleiben.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPfad, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use kalnor_arbeitskopie::aenderungen::{Art, Typ};
use kalnor_arbeitskopie::{Arbeitskopie, ArbeitskopieFehler};
use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protokoll::RunId;

use super::{
    AppState, MAX_AUDIT_PFAD, audit_abgewiesen, audit_fehler, audit_json, json_fehler, kette_ids,
    kuerzen_zeichen, lauf_start, ledger_lesen, pruefe_cwd,
};

/// Frist fuer den Kindprozess `kalnor apply|discard`.
const KIND_FRIST: Duration = Duration::from_secs(120);
/// Fuer so viele Dateien der Liste werden die Zeilenzaehler (+/-) berechnet.
const MAX_ZAEHLER: usize = 200;
/// Hoechstens so viele Bytes werden aus stdout/stderr des Kindes gelesen.
const KIND_AUSGABE_MAX: usize = 256 * 1024;

/// Hoechstzahl ausgewaehlter Pfade in einem selektiven Apply-Request.
const MAX_AUSWAHL_PFADE: usize = 5000;
/// Hoechstzahl einzelner Hunk-Indizes in einem selektiven Apply-Request.
const MAX_AUSWAHL_HUNKS: usize = 10_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UebernehmenFormular {
    #[serde(rename = "state_hash")]
    stand: String,
    #[serde(default)]
    #[serde(rename = "force_conflicts")]
    konflikte_ueberschreiben: bool,
    #[serde(default)]
    files: Option<Vec<String>>,
    #[serde(default)]
    hunks: Option<BTreeMap<String, Vec<usize>>>,
}

fn gueltiger_auswahl_pfad(pfad: &str) -> bool {
    if pfad.is_empty() || pfad.bytes().any(|b| b == 0) {
        return false;
    }
    pfad.split('/')
        .all(|teil| !teil.is_empty() && teil != "." && teil != ".." && teil != ".git")
}

pub(super) async fn liste(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let pfad = format!("/api/runs/{id}/changes");
    match tokio::task::spawn_blocking(move || match aenderungen_json(&zustand, &id, &pfad) {
        Ok(wert) => Json(wert).into_response(),
        Err(antwort) => antwort,
    })
    .await
    {
        Ok(antwort) => antwort,
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

pub(super) async fn diff(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    Query(parameter): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let pfad = format!("/api/runs/{id}/changes/diff");
    let Some(relativ) = parameter.get("path").filter(|wert| !wert.is_empty()) else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "pfad fehlt", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: pfad");
    };
    let relativ = relativ.clone();
    match tokio::task::spawn_blocking(move || diff_sync(zustand, id, pfad, relativ)).await {
        Ok(antwort) => antwort,
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

fn diff_sync(zustand: AppState, id: String, pfad: String, relativ: String) -> Response {
    let (_, session, basis) = match arbeitskopie_kontext(&zustand, &id, &pfad) {
        Ok(Some(kontext)) => kontext,
        Ok(None) => {
            return json_fehler(StatusCode::NOT_FOUND, "No workcopy");
        }
        Err(antwort) => return antwort,
    };
    let ak = match Arbeitskopie::oeffnen(&zustand.daten, &session, &basis) {
        Ok(ak) => ak,
        Err(ArbeitskopieFehler::Fehlt(_)) => {
            return json_fehler(StatusCode::NOT_FOUND, "No workcopy");
        }
        Err(fehler) => {
            audit_fehler(&zustand, "changes_diff", &fehler.to_string(), Some(&pfad));
            return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error");
        }
    };
    match ak.datei_diff(Path::new(&relativ)) {
        Ok(diff) => match serde_json::to_value(diff) {
            Ok(wert) => Json(wert).into_response(),
            Err(fehler) => {
                audit_fehler(&zustand, "changes_diff", &fehler.to_string(), Some(&pfad));
                json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error")
            }
        },
        Err(fehler) => {
            audit_fehler(&zustand, "changes_diff", &fehler.to_string(), Some(&pfad));
            json_fehler(StatusCode::NOT_FOUND, "File not found")
        }
    }
}

pub(super) async fn uebernehmen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    koerper: Result<Json<UebernehmenFormular>, JsonRejection>,
) -> Response {
    let pfad = format!("/api/runs/{id}/changes/apply");
    let Json(formular) = match koerper {
        Ok(formular) => formular,
        Err(_) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "ungültiges JSON", &pfad);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body");
        }
    };
    if RunId::parse(&id).is_err() {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Lauf-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    }
    if formular.stand.len() != 64
        || !formular
            .stand
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: stand");
    }
    let mut auswahl_args: Vec<String> = Vec::new();
    if formular.files.is_some() || formular.hunks.is_some() {
        let dateien = formular.files.unwrap_or_default();
        let hunks = formular.hunks.unwrap_or_default();
        if dateien.is_empty() && hunks.is_empty() {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "leere Auswahl", &pfad);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: selection is empty");
        }
        if dateien.len().saturating_add(hunks.len()) > MAX_AUSWAHL_PFADE {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Auswahl zu groß", &pfad);
            return json_fehler(
                StatusCode::BAD_REQUEST,
                "Invalid input: selection too large",
            );
        }
        let mut datei_menge: BTreeSet<String> = BTreeSet::new();
        for datei in &dateien {
            if !gueltiger_auswahl_pfad(datei) {
                audit_abgewiesen(
                    &zustand,
                    StatusCode::BAD_REQUEST,
                    "ungültiger Dateipfad in Auswahl",
                    &pfad,
                );
                return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: files");
            }
            datei_menge.insert(datei.clone());
        }
        let mut gesamt_hunks: usize = 0;
        for (datei, indizes) in &hunks {
            if !gueltiger_auswahl_pfad(datei) {
                audit_abgewiesen(
                    &zustand,
                    StatusCode::BAD_REQUEST,
                    "ungültiger Dateipfad in Hunk-Auswahl",
                    &pfad,
                );
                return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: hunks");
            }
            if datei_menge.contains(datei) {
                audit_abgewiesen(
                    &zustand,
                    StatusCode::BAD_REQUEST,
                    "Pfad doppelt in files und hunks",
                    &pfad,
                );
                return json_fehler(
                    StatusCode::BAD_REQUEST,
                    "Invalid input: path present in both files and hunks",
                );
            }
            if indizes.is_empty() {
                audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "leere Hunk-Liste", &pfad);
                return json_fehler(
                    StatusCode::BAD_REQUEST,
                    "Invalid input: no hunks selected for path",
                );
            }
            gesamt_hunks = gesamt_hunks.saturating_add(indizes.len());
            if gesamt_hunks > MAX_AUSWAHL_HUNKS {
                audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "zu viele Hunks", &pfad);
                return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: too many hunks");
            }
        }
        for datei in &datei_menge {
            auswahl_args.push(format!("--file={datei}"));
        }
        for (datei, indizes) in &hunks {
            let sortiert: BTreeSet<usize> = indizes.iter().copied().collect();
            for idx in sortiert {
                auswahl_args.push(format!("--hunk={datei}:{idx}"));
            }
        }
    }
    let ziel_id = ziel_lauf_fuer_aktion(&zustand, &id, &pfad).await;
    let mut argumente: Vec<&str> = vec![
        "apply",
        ziel_id.as_str(),
        "--json",
        "--state",
        formular.stand.as_str(),
    ];
    if formular.konflikte_ueberschreiben {
        argumente.push("--force-conflicts");
    }
    for arg in &auswahl_args {
        argumente.push(arg.as_str());
    }
    kind_aktion(&zustand, &ziel_id, &pfad, &argumente, Aktion::Uebernehmen).await
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApplyBranchForm {
    #[serde(default)]
    #[serde(rename = "state_hash")]
    stand: Option<String>,
}

/// Ergebnis eines isolierten Branch-Commits aus der Arbeitskopie.
struct ApplyBranchErgebnis {
    branch: String,
    commit: String,
    files: Vec<String>,
}

/// Fehlerklassen fuer `POST /api/runs/{id}/changes/apply-branch`.
enum ApplyBranchFehler {
    Status(StatusCode, &'static str, &'static str),
    Intern(String),
}

fn git_cmd(dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(["-c", "core.fsmonitor=false"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd.output()
        .map_err(|fehler| format!("git konnte nicht gestartet werden: {fehler}"))
}

fn hat_symlink_im_pfad(wurzel: &Path, relativ: &str) -> bool {
    let mut aktuell = wurzel.to_path_buf();
    for teil in relativ.split('/') {
        aktuell.push(teil);
        if let Ok(meta) = fs::symlink_metadata(&aktuell)
            && meta.file_type().is_symlink()
        {
            return true;
        }
    }
    false
}

struct WorktreeAufraeumen<'a> {
    basis: &'a Path,
    pfad: PathBuf,
    branch_loeschen: Option<String>,
    aktiv: bool,
}

impl Drop for WorktreeAufraeumen<'_> {
    fn drop(&mut self) {
        if self.aktiv {
            let pfad_str = self.pfad.to_string_lossy().into_owned();
            let _ = git_cmd(self.basis, &["worktree", "remove", "--force", &pfad_str]);
            let _ = fs::remove_dir_all(&self.pfad);
        }
        if let Some(ref branch) = self.branch_loeschen {
            let _ = git_cmd(self.basis, &["branch", "-D", branch]);
        }
    }
}

/// Wendet alle uebernehmbaren (nicht ignorierten, nicht gesperrten) Aenderungen einer
/// Arbeitskopie in einem isolierten temporaeren `git worktree` ab `HEAD` auf einen
/// neuen Branch `kalnor/apply-<kurz-id>` an und committet sie sauber, ohne den echten
/// Arbeitsordner anzufassen.
fn apply_branch_in(
    daten: &Path,
    run_id_str: &str,
    session: &str,
    basis: &Path,
    erwarteter_stand: Option<&str>,
) -> Result<ApplyBranchErgebnis, ApplyBranchFehler> {
    let ak = Arbeitskopie::oeffnen(daten, session, basis).map_err(|fehler| match fehler {
        ArbeitskopieFehler::Fehlt(_) => ApplyBranchFehler::Status(
            StatusCode::NOT_FOUND,
            "no_working_copy",
            "Keine Arbeitskopie",
        ),
        sonst => ApplyBranchFehler::Intern(sonst.to_string()),
    })?;
    let _sperre = ak.sperren().map_err(|fehler| match fehler {
        ArbeitskopieFehler::Gesperrt => ApplyBranchFehler::Status(
            StatusCode::CONFLICT,
            "run_active",
            "In dieser Unterhaltung läuft noch ein Auftrag.",
        ),
        sonst => ApplyBranchFehler::Intern(sonst.to_string()),
    })?;

    // Pruefen, ob basis ein Git-Repository mit gueltigem HEAD ist.
    let head_check =
        git_cmd(basis, &["rev-parse", "--verify", "HEAD"]).map_err(ApplyBranchFehler::Intern)?;
    if !head_check.status.success() {
        return Err(ApplyBranchFehler::Status(
            StatusCode::CONFLICT,
            "not_git_repo",
            "Arbeitsordner ist kein Git-Repository mit gültigem HEAD-Commit.",
        ));
    }

    let aenderungen = ak
        .aenderungen()
        .map_err(|fehler| ApplyBranchFehler::Intern(fehler.to_string()))?;
    if let Some(erwartet) = erwarteter_stand
        && aenderungen.stand != erwartet
    {
        return Err(ApplyBranchFehler::Status(
            StatusCode::CONFLICT,
            "state_hash",
            "Die Änderungen haben sich seit dem Ansehen geändert. Bitte neu prüfen.",
        ));
    }
    let uebernehmbar: Vec<_> = aenderungen
        .eintraege
        .iter()
        .filter(|e| !e.ignoriert && !e.gesperrt)
        .collect();
    if uebernehmbar.is_empty() {
        return Err(ApplyBranchFehler::Status(
            StatusCode::CONFLICT,
            "no_changes",
            "Keine übernehmbaren Änderungen in der Arbeitskopie.",
        ));
    }

    // Eindeutigen Branch-Namen kalnor/apply-<kurz-id> bestimmen.
    let kurz: String = run_id_str
        .strip_prefix("run_")
        .unwrap_or(run_id_str)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect();
    let basis_branch = format!(
        "kalnor/apply-{}",
        if kurz.is_empty() { "changes" } else { &kurz }
    );
    let mut branch = String::new();
    for versuch in 1_u32..=99 {
        let kandidat = if versuch == 1 {
            basis_branch.clone()
        } else {
            format!("{basis_branch}-{versuch}")
        };
        let ref_name = format!("refs/heads/{kandidat}");
        let pruef = git_cmd(basis, &["show-ref", "--verify", "--quiet", &ref_name])
            .map_err(ApplyBranchFehler::Intern)?;
        if !pruef.status.success() {
            branch = kandidat;
            break;
        }
    }
    if branch.is_empty() {
        return Err(ApplyBranchFehler::Status(
            StatusCode::CONFLICT,
            "branch_exists",
            "Kein freier Branch-Name verfügbar.",
        ));
    }

    // Unterordner-Praefix innerhalb des Git-Repos bestimmen, falls basis nicht die Repo-Wurzel ist.
    let prefix_out =
        git_cmd(basis, &["rev-parse", "--show-prefix"]).map_err(ApplyBranchFehler::Intern)?;
    let repo_prefix = if prefix_out.status.success() {
        String::from_utf8_lossy(&prefix_out.stdout)
            .trim_end_matches(['\r', '\n'])
            .trim_end_matches('/')
            .to_owned()
    } else {
        String::new()
    };

    let tmp_root = daten.join("tmp-apply-branch");
    fs::create_dir_all(&tmp_root)
        .map_err(|fehler| ApplyBranchFehler::Intern(fehler.to_string()))?;
    let _ = fs::set_permissions(&tmp_root, fs::Permissions::from_mode(0o700));
    let tmp_dir = tempfile::Builder::new()
        .prefix("wt-")
        .tempdir_in(&tmp_root)
        .map_err(|fehler| ApplyBranchFehler::Intern(fehler.to_string()))?;
    let wt_pfad = tmp_dir.path().join("tree");
    let wt_str = wt_pfad.to_string_lossy().into_owned();

    let add_out = git_cmd(basis, &["worktree", "add", "-b", &branch, &wt_str, "HEAD"])
        .map_err(ApplyBranchFehler::Intern)?;
    if !add_out.status.success() {
        let err = String::from_utf8_lossy(&add_out.stderr);
        return Err(ApplyBranchFehler::Intern(format!(
            "git worktree add fehlgeschlagen: {}",
            err.trim()
        )));
    }
    let mut aufraeumen = WorktreeAufraeumen {
        basis,
        pfad: wt_pfad.clone(),
        branch_loeschen: Some(branch.clone()),
        aktiv: true,
    };

    let wt_basis = if repo_prefix.is_empty() {
        wt_pfad.clone()
    } else {
        if hat_symlink_im_pfad(&wt_pfad, &repo_prefix) {
            return Err(ApplyBranchFehler::Status(
                StatusCode::CONFLICT,
                "symlink_target",
                "Zielpfad im Repository enthält einen Symlink.",
            ));
        }
        wt_pfad.join(&repo_prefix)
    };

    // Loeschungen vor Neuanlagen/Aenderungen anwenden, um Datei<->Ordner-Kollisionen zu vermeiden.
    let mut sortiert = uebernehmbar;
    sortiert.sort_by_key(|e| if e.art == Art::Geloescht { 0_u8 } else { 1_u8 });

    let mut dateien: Vec<String> = Vec::with_capacity(sortiert.len());
    for eintrag in &sortiert {
        if !gueltiger_auswahl_pfad(&eintrag.pfad) {
            return Err(ApplyBranchFehler::Intern(format!(
                "ungueltiger Pfad in Arbeitskopie: {}",
                eintrag.pfad
            )));
        }
        if hat_symlink_im_pfad(&wt_basis, &eintrag.pfad) {
            return Err(ApplyBranchFehler::Status(
                StatusCode::CONFLICT,
                "symlink_target",
                "Zielpfad im Repository enthält einen Symlink.",
            ));
        }
        let ziel = wt_basis.join(&eintrag.pfad);
        match eintrag.art {
            Art::Geloescht => {
                if let Ok(meta) = fs::symlink_metadata(&ziel) {
                    if meta.is_dir() {
                        fs::remove_dir_all(&ziel)
                            .map_err(|fehler| ApplyBranchFehler::Intern(fehler.to_string()))?;
                    } else {
                        fs::remove_file(&ziel)
                            .map_err(|fehler| ApplyBranchFehler::Intern(fehler.to_string()))?;
                    }
                }
                dateien.push(eintrag.pfad.clone());
            }
            Art::Neu | Art::Geaendert => {
                if eintrag.typ != Typ::Datei {
                    continue;
                }
                let quelle = ak.oben().join(&eintrag.pfad);
                if let Ok(meta) = fs::symlink_metadata(&ziel)
                    && meta.is_dir()
                {
                    fs::remove_dir_all(&ziel)
                        .map_err(|fehler| ApplyBranchFehler::Intern(fehler.to_string()))?;
                }
                if let Some(eltern) = ziel.parent() {
                    fs::create_dir_all(eltern)
                        .map_err(|fehler| ApplyBranchFehler::Intern(fehler.to_string()))?;
                }
                fs::copy(&quelle, &ziel)
                    .map_err(|fehler| ApplyBranchFehler::Intern(fehler.to_string()))?;
                if let Ok(q_meta) = fs::symlink_metadata(&quelle) {
                    let modus = q_meta.permissions().mode() & 0o777;
                    let _ = fs::set_permissions(&ziel, fs::Permissions::from_mode(modus));
                }
                dateien.push(eintrag.pfad.clone());
            }
        }
    }

    let stage_out =
        git_cmd(&wt_pfad, &["add", "-A", "--", "."]).map_err(ApplyBranchFehler::Intern)?;
    if !stage_out.status.success() {
        let err = String::from_utf8_lossy(&stage_out.stderr);
        return Err(ApplyBranchFehler::Intern(format!(
            "git add fehlgeschlagen: {}",
            err.trim()
        )));
    }

    let diff_check =
        git_cmd(&wt_pfad, &["diff", "--cached", "--quiet"]).map_err(ApplyBranchFehler::Intern)?;
    if diff_check.status.success() {
        return Err(ApplyBranchFehler::Status(
            StatusCode::CONFLICT,
            "no_changes",
            "Arbeitskopie entspricht bereits HEAD — kein neuer Commit nötig.",
        ));
    }

    let hat_name = git_cmd(&wt_pfad, &["config", "--get", "user.name"])
        .is_ok_and(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty());
    let hat_mail = git_cmd(&wt_pfad, &["config", "--get", "user.email"])
        .is_ok_and(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty());
    let commit_msg = format!(
        "kalnor: apply working copy ({})",
        if kurz.is_empty() { "changes" } else { &kurz }
    );
    let mut commit_args: Vec<&str> = Vec::new();
    if !hat_name {
        commit_args.extend(["-c", "user.name=Kalnor"]);
    }
    if !hat_mail {
        commit_args.extend(["-c", "user.email=kalnor@local"]);
    }
    commit_args.extend(["commit", "--no-verify", "--no-gpg-sign", "-m", &commit_msg]);
    let commit_out = git_cmd(&wt_pfad, &commit_args).map_err(ApplyBranchFehler::Intern)?;
    if !commit_out.status.success() {
        let err = String::from_utf8_lossy(&commit_out.stderr);
        return Err(ApplyBranchFehler::Intern(format!(
            "git commit fehlgeschlagen: {}",
            err.trim()
        )));
    }
    // Commit existiert jetzt: Branch beim Aufraeumen behalten.
    aufraeumen.branch_loeschen = None;

    let rev_out =
        git_cmd(&wt_pfad, &["rev-parse", "--short", "HEAD"]).map_err(ApplyBranchFehler::Intern)?;
    let commit = if rev_out.status.success() {
        String::from_utf8_lossy(&rev_out.stdout).trim().to_owned()
    } else {
        String::new()
    };

    let remove_out = git_cmd(basis, &["worktree", "remove", "--force", &wt_str])
        .map_err(ApplyBranchFehler::Intern)?;
    if remove_out.status.success() {
        aufraeumen.aktiv = false;
    }
    drop(aufraeumen);
    drop(tmp_dir);

    Ok(ApplyBranchErgebnis {
        branch,
        commit,
        files: dateien,
    })
}

/// `POST /api/runs/{id}/changes/apply-branch`: sichert Arbeitskopie-Aenderungen auf
/// einem neuen Git-Branch ueber einen isolierten temporaeren Worktree ab `HEAD`,
/// ohne den echten Arbeitsordner anzufassen.
pub(super) async fn uebernehmen_branch(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    koerper: Result<Json<ApplyBranchForm>, JsonRejection>,
) -> Response {
    let pfad = format!("/api/runs/{id}/changes/apply-branch");
    let formular = match koerper {
        Ok(Json(f)) => f,
        Err(_) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "ungültiges JSON", &pfad);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body");
        }
    };
    if RunId::parse(&id).is_err() {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Lauf-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    }
    if let Some(ref stand) = formular.stand
        && (stand.len() != 64
            || !stand
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
    {
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: state_hash");
    }

    let zustand_klon = zustand.clone();
    let id_klon = id.clone();
    let pfad_klon = pfad.clone();
    let start = Instant::now();
    let ergebnis =
        tokio::task::spawn_blocking(move || -> Result<ApplyBranchErgebnis, Box<Response>> {
            let kontext =
                arbeitskopie_kontext(&zustand_klon, &id_klon, &pfad_klon).map_err(Box::new)?;
            let Some((_, session, basis)) = kontext else {
                return Err(Box::new(json_fehler(StatusCode::NOT_FOUND, "No workcopy")));
            };
            match apply_branch_in(
                &zustand_klon.daten,
                &id_klon,
                &session,
                &basis,
                formular.stand.as_deref(),
            ) {
                Ok(res) => Ok(res),
                Err(ApplyBranchFehler::Status(status, grund, meldung)) => Err(Box::new(
                    (status, Json(json!({ "error": meldung, "reason": grund }))).into_response(),
                )),
                Err(ApplyBranchFehler::Intern(detail)) => {
                    audit_fehler(
                        &zustand_klon,
                        "changes_apply_branch",
                        &detail,
                        Some(&pfad_klon),
                    );
                    Err(Box::new(json_fehler(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Server error",
                    )))
                }
            }
        })
        .await;

    let dauer_ms = start.elapsed().as_millis();
    match ergebnis {
        Ok(Ok(res)) => {
            super::gitstand::zuruecksetzen();
            audit_json(
                &zustand,
                json!({
                    "ts": crate::konfig::jetzt_ts(),
                    "action": "changes_apply_branch",
                    "run_id": id,
                    "duration_ms": dauer_ms,
                    "result": "succeeded",
                    "branch": res.branch,
                    "commit": res.commit,
                    "files_count": res.files.len(),
                }),
            );
            Json(json!({
                "ok": true,
                "branch": res.branch,
                "commit": res.commit,
                "files": res.files,
            }))
            .into_response()
        }
        Ok(Err(antwort)) => *antwort,
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

pub(super) async fn verwerfen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    _koerper: Option<Json<Value>>,
) -> Response {
    let pfad = format!("/api/runs/{id}/changes/discard");
    if RunId::parse(&id).is_err() {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Lauf-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    }
    let ziel_id = ziel_lauf_fuer_aktion(&zustand, &id, &pfad).await;
    let argumente = vec!["discard", ziel_id.as_str(), "--json"];
    kind_aktion(&zustand, &ziel_id, &pfad, &argumente, Aktion::Verwerfen).await
}

pub(super) async fn uebernehmen_rueckgaengig(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    _koerper: Option<Json<Value>>,
) -> Response {
    let pfad = format!("/api/runs/{id}/changes/apply/undo");
    if RunId::parse(&id).is_err() {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Lauf-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    }
    let ziel_id = ziel_lauf_fuer_aktion(&zustand, &id, &pfad).await;
    let argumente = vec!["apply", ziel_id.as_str(), "--json", "--undo"];
    kind_aktion(
        &zustand,
        &ziel_id,
        &pfad,
        &argumente,
        Aktion::UebernehmenZurueck,
    )
    .await
}

pub(super) async fn verwerfen_rueckgaengig(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    _koerper: Option<Json<Value>>,
) -> Response {
    let pfad = format!("/api/runs/{id}/changes/discard/undo");
    if RunId::parse(&id).is_err() {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Lauf-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    }
    let ziel_id = ziel_lauf_fuer_aktion(&zustand, &id, &pfad).await;
    let argumente = vec!["discard", ziel_id.as_str(), "--json", "--undo"];
    kind_aktion(
        &zustand,
        &ziel_id,
        &pfad,
        &argumente,
        Aktion::VerwerfenZurueck,
    )
    .await
}

async fn ziel_lauf_fuer_aktion(zustand: &AppState, id: &str, pfad: &str) -> String {
    let zustand = zustand.clone();
    let id_klon = id.to_owned();
    let pfad_klon = pfad.to_owned();
    match tokio::task::spawn_blocking(move || {
        arbeitskopie_kontext(&zustand, &id_klon, &pfad_klon)
            .ok()
            .flatten()
            .map(|(ziel_id, _, _)| ziel_id)
    })
    .await
    {
        Ok(Some(ziel_id)) => ziel_id,
        _ => id.to_owned(),
    }
}

/// Welche Aktion der Kindprozess ausfuehrt.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Aktion {
    Uebernehmen,
    Verwerfen,
    UebernehmenZurueck,
    VerwerfenZurueck,
}

async fn kind_aktion(
    zustand: &AppState,
    id: &str,
    pfad: &str,
    argumente: &[&str],
    aktion_art: Aktion,
) -> Response {
    let ist_uebernehmen = aktion_art == Aktion::Uebernehmen;
    let rueckgaengig = matches!(
        aktion_art,
        Aktion::UebernehmenZurueck | Aktion::VerwerfenZurueck
    );
    let programm = match super::aktuelles_programm() {
        Ok(programm) => programm,
        Err(fehler) => {
            audit_fehler(zustand, "changes_child", &fehler, Some(pfad));
            return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error");
        }
    };
    let start = Instant::now();
    let ergebnis = match kind_ausfuehren_mit_daten(&programm, &zustand.daten, argumente).await {
        Ok(ergebnis) => ergebnis,
        Err(fehler) => {
            audit_fehler(zustand, "changes_child", &fehler, Some(pfad));
            return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error");
        }
    };
    let dauer_ms = start.elapsed().as_millis();
    let aktion = match aktion_art {
        Aktion::Uebernehmen => "changes_apply",
        Aktion::Verwerfen => "changes_discard",
        Aktion::UebernehmenZurueck => "changes_apply_undo",
        Aktion::VerwerfenZurueck => "changes_discard_undo",
    };
    let mut audit_wert = json!({
        "ts": crate::konfig::jetzt_ts(),
        "action": aktion,
        "run_id": id,
        "duration_ms": dauer_ms,
        "stdout_bytes": ergebnis.stdout.len(),
        "stderr_bytes": ergebnis.stderr.len(),
    });
    if let Some(code) = ergebnis.code {
        audit_wert["exit_code"] = json!(code);
    } else {
        audit_wert["exit_code"] = Value::Null;
    }
    if ergebnis.abgelaufen {
        audit_wert["result"] = json!("timed_out");
        audit_wert["detail"] = json!("Frist 120 s abgelaufen");
        audit_json(zustand, audit_wert);
        return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error");
    }

    let code = ergebnis.code;
    audit_wert["result"] = json!(match code {
        Some(0) => "succeeded",
        Some(2) => "invalid_selection",
        Some(4) => "conflicts",
        Some(5) => "run_active",
        Some(6) => "state_hash",
        Some(7) => "undo_unavailable",
        _ => "failed",
    });
    if !matches!(
        code,
        Some(0) | Some(2) | Some(4) | Some(5) | Some(6) | Some(7)
    ) {
        audit_wert["detail"] = json!(kuerzen_zeichen(
            &String::from_utf8_lossy(&ergebnis.stderr),
            MAX_AUDIT_PFAD
        ));
    }
    audit_json(zustand, audit_wert);

    match code {
        Some(0) => {
            let bericht: Value = match serde_json::from_slice(&ergebnis.stdout) {
                Ok(bericht) => bericht,
                Err(_) => {
                    return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error");
                }
            };
            let bericht = if ist_uebernehmen && bericht.is_object() {
                let mut bericht = bericht;
                if let Some(ziel) = bericht.get("target").cloned()
                    && let Some(objekt) = bericht.as_object_mut()
                {
                    objekt.remove("target");
                    objekt.insert("target_display".to_owned(), ziel);
                }
                bericht
            } else {
                bericht
            };
            if let Some(session) = session_aus_lauf(zustand, id) {
                zustand.aenderungen_cache.verwerfen(&session);
            }
            super::gitstand::zuruecksetzen();
            Json(bericht).into_response()
        }
        Some(2) => {
            let meldung = serde_json::from_slice::<Value>(&ergebnis.stdout)
                .ok()
                .and_then(|wert| {
                    wert.get("message")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| "Auswahl ungültig".to_owned());
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": meldung, "reason": "invalid_selection", "code": "invalid_selection"})),
            )
                .into_response()
        }
        Some(4) if rueckgaengig => {
            let konflikte = serde_json::from_slice::<Value>(&ergebnis.stdout)
                .ok()
                .and_then(|wert| wert.get("conflicts").cloned())
                .filter(Value::is_array)
                .unwrap_or_else(|| json!([]));
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "These files were modified after apply; nothing was reverted",
                    "reason": "undo_conflicts",
                    "code": "undo_conflicts",
                    "conflicts": konflikte
                })),
            )
                .into_response()
        }
        Some(7) => {
            let meldung = serde_json::from_slice::<Value>(&ergebnis.stdout)
                .ok()
                .and_then(|wert| {
                    wert.get("message")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| "Rückgängig ist nicht möglich".to_owned());
            (
                StatusCode::CONFLICT,
                Json(json!({"error": meldung, "reason": "undo_unavailable", "code": "undo_unavailable"})),
            )
                .into_response()
        }
        Some(4) => {
            let konflikte_wert = serde_json::from_slice::<Value>(&ergebnis.stdout)
                .ok()
                .and_then(|wert| wert.get("conflicts").cloned())
                .and_then(|wert| wert.as_array().cloned())
                .map(Value::Array);
            let konflikte = match konflikte_wert {
                Some(wert) => wert,
                None => json!([]),
            };
            (
                StatusCode::CONFLICT,
                Json(json!({"error": "Unconfirmed conflicts", "reason": "conflicts", "code": "conflicts", "conflicts": konflikte})),
            )
                .into_response()
        }
        Some(5) => {
            // Exit 5: Arbeitskopie gesperrt (Lauf aktiv) oder Arbeitsordner von
            // einer Kette reserviert.
            let reserviert = serde_json::from_slice::<Value>(&ergebnis.stdout)
                .ok()
                .and_then(|wert| wert.get("error").and_then(Value::as_str).map(str::to_owned))
                .is_some_and(|fehler| fehler == "chain_reserved");
            if reserviert {
                (
                    StatusCode::CONFLICT,
                    Json(json!({
                        "error": "The working directory is reserved by a chain",
                        "reason": "chain_reserved",
                        "code": "chain_reserved"
                    })),
                )
                    .into_response()
            } else {
                (
                    StatusCode::CONFLICT,
                    Json(json!({"error": "Run active", "reason": "run_active", "code": "run_active"})),
                )
                    .into_response()
            }
        }
        Some(6) => (
            StatusCode::CONFLICT,
            Json(json!({"error": "Changes have been modified", "reason": "state_hash", "code": "state_hash"})),
        )
            .into_response(),
        _ => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

pub(super) async fn kind_ausfuehren_mit_daten(
    programm: &Path,
    daten: &Path,
    argumente: &[&str],
) -> Result<KindErgebnis, String> {
    let mut befehl = tokio::process::Command::new(programm);
    befehl.env("KALNOR_DATA", daten);
    befehl
        .args(argumente)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut kind = befehl.spawn().map_err(|fehler| fehler.to_string())?;
    let stdout = kind
        .stdout
        .take()
        .ok_or_else(|| "stdout des Kindes fehlt".to_owned())?;
    let stderr = kind
        .stderr
        .take()
        .ok_or_else(|| "stderr des Kindes fehlt".to_owned())?;
    let stdout_leser = tokio::spawn(lies_kanal(stdout));
    let stderr_leser = tokio::spawn(lies_kanal(stderr));

    let status = match tokio::time::timeout(KIND_FRIST, kind.wait()).await {
        Ok(status) => status.map_err(|fehler| fehler.to_string())?,
        Err(_) => {
            let _ = kind.kill().await;
            let stdout = stdout_leser.await.map_err(|fehler| fehler.to_string())?;
            let stderr = stderr_leser.await.map_err(|fehler| fehler.to_string())?;
            return Ok(KindErgebnis {
                code: None,
                stdout,
                stderr,
                abgelaufen: true,
            });
        }
    };
    let stdout = stdout_leser.await.map_err(|fehler| fehler.to_string())?;
    let stderr = stderr_leser.await.map_err(|fehler| fehler.to_string())?;
    Ok(KindErgebnis {
        code: status.code(),
        stdout,
        stderr,
        abgelaufen: false,
    })
}

pub(super) struct KindErgebnis {
    pub(super) code: Option<i32>,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
    pub(super) abgelaufen: bool,
}

async fn lies_kanal<R>(kanal: R) -> Vec<u8>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut puffer = Vec::new();
    let mut begrenzt = kanal.take((KIND_AUSGABE_MAX as u64) + 1);
    let _ = begrenzt.read_to_end(&mut puffer).await;
    if puffer.len() > KIND_AUSGABE_MAX {
        puffer.truncate(KIND_AUSGABE_MAX);
    }
    puffer
}

#[allow(clippy::result_large_err)]
fn aenderungen_json(zustand: &AppState, id: &str, pfad: &str) -> Result<Value, Response> {
    let leer_stand = kalnor_arbeitskopie::aenderungen::stand_hash(&[])
        .map_err(|_| json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"))?;
    let (_, session, basis) = match arbeitskopie_kontext(zustand, id, pfad)? {
        Some(kontext) => kontext,
        None => {
            return Ok(json!({
                "working_copy": false,
                "state_hash": leer_stand,
                "base_display": null,
                "entries": [],
                "summary": {
                    "new": 0,
                    "changed": 0,
                    "deleted": 0,
                    "ignored": 0,
                    "blocked": 0,
                    "conflicts": 0,
                },
                "truncated": false,
            }));
        }
    };
    let ak = match Arbeitskopie::oeffnen(&zustand.daten, &session, &basis) {
        Ok(ak) => ak,
        Err(ArbeitskopieFehler::Fehlt(_)) => {
            return Ok(json!({
                "working_copy": false,
                "state_hash": leer_stand,
                "base_display": null,
                "entries": [],
                "summary": {
                    "new": 0,
                    "changed": 0,
                    "deleted": 0,
                    "ignored": 0,
                    "blocked": 0,
                    "conflicts": 0,
                },
                "truncated": false,
            }));
        }
        Err(fehler) => {
            audit_fehler(zustand, "changes", &fehler.to_string(), Some(pfad));
            return Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Server error",
            ));
        }
    };
    let aenderungen = ak.aenderungen().map_err(|fehler| {
        audit_fehler(zustand, "changes", &fehler.to_string(), Some(pfad));
        json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error")
    })?;
    let statistik = ak.diff_statistik(MAX_ZAEHLER).unwrap_or_default();
    let eintraege = aenderungen
        .eintraege
        .iter()
        .map(|eintrag| {
            let zeilen = statistik.get(&eintrag.pfad);
            let art = match serde_json::to_value(eintrag.art) {
                Ok(wert) => wert,
                Err(_) => Value::Null,
            };
            let typ = match serde_json::to_value(eintrag.typ) {
                Ok(wert) => wert,
                Err(_) => Value::Null,
            };
            json!({
                "path": eintrag.pfad,
                "kind": art,
                "type": typ,
                "size": eintrag.groesse,
                "permissions": eintrag.rechte,
                "ignored": eintrag.ignoriert,
                "blocked": eintrag.gesperrt_grund.clone(),
                "conflict": eintrag.konflikt,
                "lines_added": zeilen.map(|z| z.plus),
                "lines_removed": zeilen.map(|z| z.minus),
                "hunk_count": zeilen.map(|z| z.hunks),
            })
        })
        .collect::<Vec<_>>();
    let zusammenfassung = aenderungen.zusammenfassung;
    Ok(json!({
        "working_copy": true,
        "state_hash": aenderungen.stand,
        "base_display": basis.display().to_string(),
        "entries": eintraege,
        "summary": {
            "new": zusammenfassung.neu,
            "changed": zusammenfassung.geaendert,
            "deleted": zusammenfassung.geloescht,
            "ignored": zusammenfassung.ignoriert,
            "blocked": zusammenfassung.gesperrt,
            "conflicts": zusammenfassung.konflikte,
        },
        "truncated": aenderungen.abgeschnitten,
        "git": super::gitstand::git_stand(&basis),
        "undo": {
            "apply": ak.uebernahme_ist_gesichert(),
            "discard": ak.verworfenes_ist_gesichert(),
        },
    }))
}

pub(super) fn arbeitskopie_existiert_meta(daten: &Path, session: &str) -> bool {
    kalnor_arbeitskopie::arbeitskopie::arbeitskopien_verzeichnis(daten)
        .join(session)
        .join("meta.json")
        .is_file()
}

/// Loest eine Lauf-ID auf die Unterhaltung auf und liefert `(ziel_run_id, session, basis)`.
/// Durchsucht die Kette rueckwaerts (juengster Lauf zuerst): zuerst nach einer real
/// existierenden Arbeitskopie, sonst nach dem juengsten Lauf mit `run_started`.
/// `None` bedeutet: keine Arbeitskopie moeglich.
#[allow(clippy::result_large_err)]
fn arbeitskopie_kontext(
    zustand: &AppState,
    id: &str,
    pfad: &str,
) -> Result<Option<(String, String, PathBuf)>, Response> {
    let run_id = RunId::parse(id).map_err(|_| {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "ungültige Lauf-ID", pfad);
        json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id")
    })?;
    let Some(ledger) = ledger_lesen(&zustand.daten).map_err(|detail| {
        audit_fehler(zustand, "changes", &detail, Some(pfad));
        json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error")
    })?
    else {
        return Err(json_fehler(StatusCode::NOT_FOUND, "Unknown run"));
    };
    if ledger.zustand(&run_id).is_err() {
        return Err(json_fehler(StatusCode::NOT_FOUND, "Unknown run"));
    }
    let kette = kette_ids(&ledger, &run_id).map_err(|detail| {
        audit_fehler(zustand, "changes", &detail, Some(pfad));
        json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error")
    })?;
    if kette.is_empty() {
        audit_fehler(zustand, "changes", "Unterhaltung leer", Some(pfad));
        return Err(json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Server error",
        ));
    }
    let mut juengster_start: Option<(String, Option<String>, Option<String>)> = None;
    for lauf_str in kette.iter().rev() {
        let Ok(lauf_id) = RunId::parse(lauf_str) else {
            continue;
        };
        let ereignisse = ledger.ereignisse(&lauf_id).map_err(|detail| {
            audit_fehler(zustand, "changes", &detail.to_string(), Some(pfad));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error")
        })?;
        let Some(gestartet) = lauf_start(&ereignisse) else {
            continue;
        };
        let session = gestartet
            .arbeitskopie_schluessel()
            .filter(|s| kalnor_arbeitskopie::arbeitskopie_id_gueltig(s))
            .map(str::to_owned);
        let cwd = gestartet.cwd.bekannt().cloned();
        if let (Some(s), Some(c)) = (&session, &cwd)
            && arbeitskopie_existiert_meta(&zustand.daten, s)
        {
            let basis = gepruefte_cwd(c, zustand).map_err(|grund| {
                audit_abgewiesen(zustand, StatusCode::CONFLICT, &grund, pfad);
                json_fehler(StatusCode::CONFLICT, "Run cannot be resumed")
            })?;
            return Ok(Some((lauf_str.clone(), s.clone(), basis)));
        }
        if juengster_start.is_none() {
            juengster_start = Some((lauf_str.clone(), session, cwd));
        }
    }
    let Some((lauf_str, session, cwd)) = juengster_start else {
        audit_abgewiesen(
            zustand,
            StatusCode::CONFLICT,
            "Lauf hat kein run_started",
            pfad,
        );
        return Err(json_fehler(StatusCode::CONFLICT, "Run cannot be resumed"));
    };
    let (Some(session), Some(cwd)) = (session, cwd) else {
        return Ok(None);
    };
    let cwd = gepruefte_cwd(&cwd, zustand).map_err(|grund| {
        audit_abgewiesen(zustand, StatusCode::CONFLICT, &grund, pfad);
        json_fehler(StatusCode::CONFLICT, "Run cannot be resumed")
    })?;
    Ok(Some((lauf_str, session, cwd)))
}

pub(super) fn gepruefte_cwd(wert: &str, zustand: &AppState) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "HOME fehlt".to_owned())?;
    pruefe_cwd(wert, &home, &zustand.daten)
}

/// Anzahl uebernehmbarer Eintraege je Unterhaltung, mit Cache je Arbeitskopie.
pub(super) fn offene_aenderungen_fuer_lauf(
    zustand: &AppState,
    ledger: &SqliteLedger,
    run_id: &RunId,
) -> usize {
    let Ok(kette) = kette_ids(ledger, run_id) else {
        return 0;
    };
    let mut fallback: Option<(String, PathBuf)> = None;
    for lauf_str in kette.iter().rev() {
        let Ok(lauf_id) = RunId::parse(lauf_str) else {
            continue;
        };
        let Ok(ereignisse) = ledger.ereignisse(&lauf_id) else {
            continue;
        };
        let Some(gestartet) = lauf_start(&ereignisse) else {
            continue;
        };
        let Some(session) = gestartet
            .arbeitskopie_schluessel()
            .filter(|s| kalnor_arbeitskopie::arbeitskopie_id_gueltig(s))
        else {
            continue;
        };
        let Some(cwd) = gestartet.cwd.bekannt() else {
            continue;
        };
        let Ok(cwd) = gepruefte_cwd(cwd, zustand) else {
            continue;
        };
        if arbeitskopie_existiert_meta(&zustand.daten, session) {
            return offene_aenderungen_fuer_session(zustand, session, &cwd, false);
        }
        if fallback.is_none() {
            fallback = Some((session.to_owned(), cwd));
        }
    }
    if let Some((session, cwd)) = fallback {
        return offene_aenderungen_fuer_session(zustand, &session, &cwd, false);
    }
    0
}

pub(super) fn offene_aenderungen_fuer_session(
    zustand: &AppState,
    session: &str,
    basis: &Path,
    lauf_aktiv: bool,
) -> usize {
    let wurzel =
        kalnor_arbeitskopie::arbeitskopie::arbeitskopien_verzeichnis(&zustand.daten).join(session);
    if !wurzel.exists() {
        return 0;
    }
    let meta_mtime = std::fs::metadata(wurzel.join("meta.json"))
        .and_then(|m| m.modified())
        .ok();
    let oben_pfad = wurzel.join("oben");
    let oben_mtime = std::fs::metadata(&oben_pfad)
        .and_then(|m| m.modified())
        .ok();
    if let Some(wert) = zustand
        .aenderungen_cache
        .lesen(session, lauf_aktiv, meta_mtime, oben_mtime)
    {
        return wert;
    }
    let oben_leer = std::fs::read_dir(&oben_pfad)
        .ok()
        .and_then(|mut it| it.next().transpose().ok())
        .is_some_and(|eintrag| eintrag.is_none());
    let wert = if oben_leer {
        0
    } else {
        match Arbeitskopie::oeffnen(&zustand.daten, session, basis) {
            Ok(ak) => match ak.aenderungen() {
                Ok(aenderungen) => {
                    aenderungen.zusammenfassung.neu
                        + aenderungen.zusammenfassung.geaendert
                        + aenderungen.zusammenfassung.geloescht
                }
                Err(_) => 0,
            },
            Err(_) => 0,
        }
    };
    zustand
        .aenderungen_cache
        .setzen(session, wert, meta_mtime, oben_mtime);
    wert
}

fn session_aus_lauf(zustand: &AppState, id: &str) -> Option<String> {
    let run_id = RunId::parse(id).ok()?;
    let ledger = ledger_lesen(&zustand.daten).ok().flatten()?;
    let kette = kette_ids(&ledger, &run_id).ok()?;
    let mut fallback: Option<String> = None;
    for lauf_str in kette.iter().rev() {
        let Ok(lauf_id) = RunId::parse(lauf_str) else {
            continue;
        };
        let Ok(ereignisse) = ledger.ereignisse(&lauf_id) else {
            continue;
        };
        let Some(gestartet) = lauf_start(&ereignisse) else {
            continue;
        };
        let Some(session) = gestartet
            .arbeitskopie_schluessel()
            .filter(|s| kalnor_arbeitskopie::arbeitskopie_id_gueltig(s))
        else {
            continue;
        };
        if arbeitskopie_existiert_meta(&zustand.daten, session) {
            return Some(session.to_owned());
        }
        if fallback.is_none() {
            fallback = Some(session.to_owned());
        }
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git_test(dir: &Path, args: &[&str]) -> String {
        let out = git_cmd(dir, args).expect("git");
        assert!(
            out.status.success(),
            "git {:?} fehlgeschlagen: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn apply_branch_sichert_konflikte_in_neuem_branch_ohne_arbeitsordner_anzufassen() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let daten = tmp.path().join("daten");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&daten).expect("daten");
        fs::create_dir_all(&repo).expect("repo");

        git_test(&repo, &["init", "-b", "main"]);
        git_test(&repo, &["config", "user.name", "Test"]);
        git_test(&repo, &["config", "user.email", "test@example.invalid"]);
        fs::write(repo.join(".gitignore"), "ignored.log\n").expect("gitignore");
        fs::write(repo.join("alpha.txt"), "basis-alt\n").expect("alpha");
        fs::write(repo.join("loesch.txt"), "weg-damit\n").expect("loesch");
        git_test(&repo, &["add", "."]);
        git_test(&repo, &["commit", "-m", "init"]);

        let session = "sess_1234567890abcdef1234567890abcdef";
        let ak = Arbeitskopie::anlegen(&daten, session, &repo).expect("ak");

        // Echten Arbeitsordner nach Erstellung der Arbeitskopie aendern (Konflikt!).
        std::thread::sleep(Duration::from_millis(20));
        fs::write(repo.join("alpha.txt"), "lokale-nutzeraenderung\n").expect("alpha lokal");

        // Aenderungen in der Arbeitskopie ablegen: geaendert (Konflikt), neu, ignoriert.
        fs::write(ak.oben().join("alpha.txt"), "ki-fassung\n").expect("alpha oben");
        fs::write(ak.oben().join("neu.txt"), "ganz-neu\n").expect("neu oben");
        fs::write(ak.oben().join("ignored.log"), "nicht-committen\n").expect("ignoriert");

        let stand = ak.aenderungen().expect("aenderungen").stand;
        let run_id = "run_abcdef1234567890abcdef1234567890";
        let erg = apply_branch_in(&daten, run_id, session, &repo, Some(&stand))
            .ok()
            .expect("apply_branch ok");

        assert_eq!(erg.branch, "kalnor/apply-abcdef12");
        assert!(!erg.commit.is_empty());
        assert!(erg.files.contains(&"alpha.txt".to_owned()));
        assert!(erg.files.contains(&"neu.txt".to_owned()));
        assert!(!erg.files.contains(&"ignored.log".to_owned()));

        // Echter Arbeitsordner und aktiver Branch bleiben voellig unberuehrt!
        assert_eq!(
            git_test(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "main"
        );
        assert_eq!(
            fs::read_to_string(repo.join("alpha.txt")).expect("alpha lesen"),
            "lokale-nutzeraenderung\n"
        );
        assert!(!repo.join("neu.txt").exists());

        // Neuer Branch enthaelt die KI-Aenderungen, aber keine ignorierten Dateien.
        assert_eq!(
            git_test(&repo, &["show", &format!("{}:alpha.txt", erg.branch)]),
            "ki-fassung"
        );
        assert_eq!(
            git_test(&repo, &["show", &format!("{}:neu.txt", erg.branch)]),
            "ganz-neu"
        );
        let ignored_in_branch = git_cmd(
            &repo,
            &["cat-file", "-e", &format!("{}:ignored.log", erg.branch)],
        )
        .expect("cat-file");
        assert!(!ignored_in_branch.status.success());

        // Kein temporaerer Worktree mehr registriert.
        let wt_list = git_test(&repo, &["worktree", "list", "--porcelain"]);
        assert_eq!(wt_list.matches("worktree ").count(), 1);

        // Zweiter Aufruf erzeugt eindeutigen Branch mit Suffix -2.
        let erg2 = apply_branch_in(&daten, run_id, session, &repo, Some(&stand))
            .ok()
            .expect("zweiter apply_branch ok");
        assert_eq!(erg2.branch, "kalnor/apply-abcdef12-2");

        // Falscher state_hash wird mit 409 abgewiesen.
        let mismatch = apply_branch_in(
            &daten,
            run_id,
            session,
            &repo,
            Some("0".repeat(64).as_str()),
        );
        assert!(matches!(
            mismatch,
            Err(ApplyBranchFehler::Status(
                StatusCode::CONFLICT,
                "state_hash",
                _
            ))
        ));
    }

    #[test]
    fn apply_branch_lehnt_nicht_git_ordner_ab() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let daten = tmp.path().join("daten");
        let ordner = tmp.path().join("kein-git");
        fs::create_dir_all(&daten).expect("daten");
        fs::create_dir_all(&ordner).expect("ordner");
        let session = "sess_abcdef1234567890abcdef1234567890";
        let ak = Arbeitskopie::anlegen(&daten, session, &ordner).expect("ak");
        fs::write(ak.oben().join("a.txt"), "hallo\n").expect("a");

        let res = apply_branch_in(
            &daten,
            "run_11111111111111111111111111111111",
            session,
            &ordner,
            None,
        );
        assert!(matches!(
            res,
            Err(ApplyBranchFehler::Status(
                StatusCode::CONFLICT,
                "not_git_repo",
                _
            ))
        ));
    }

    #[test]
    fn apply_branch_trifft_unterordner_ignoriert_pre_commit_und_raeumt_bei_fehler_branch_auf() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let daten = tmp.path().join("daten");
        let repo = tmp.path().join("repo");
        let unter = repo.join("packages").join("app");
        fs::create_dir_all(&daten).expect("daten");
        fs::create_dir_all(&unter).expect("unter");

        git_test(&repo, &["init", "-b", "main"]);
        git_test(&repo, &["config", "user.name", "Test"]);
        git_test(&repo, &["config", "user.email", "test@example.invalid"]);
        fs::write(unter.join("datei.txt"), "alt\n").expect("datei");
        std::os::unix::fs::symlink("datei.txt", unter.join("verweis.txt")).expect("symlink");
        git_test(&repo, &["add", "."]);
        git_test(&repo, &["commit", "-m", "init"]);

        // Fehlender/strenger pre-commit-Hook darf die Branch-Sicherung nicht blockieren.
        let hook = repo.join(".git").join("hooks").join("pre-commit");
        fs::write(&hook, "#!/bin/sh\nexit 1\n").expect("hook");
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("hook chmod");

        let session = "sess_fedcba0987654321fedcba0987654321";
        let ak = Arbeitskopie::anlegen(&daten, session, &unter).expect("ak");
        fs::write(ak.oben().join("datei.txt"), "neu-im-unterordner\n").expect("datei neu");

        let erg = apply_branch_in(
            &daten,
            "run_22222222222222222222222222222222",
            session,
            &unter,
            None,
        )
        .ok()
        .expect("unterordner apply_branch ok");
        assert_eq!(
            git_test(
                &repo,
                &["show", &format!("{}:packages/app/datei.txt", erg.branch)]
            ),
            "neu-im-unterordner"
        );
        // Darf NICHT an der Repo-Wurzel gelandet sein.
        let wurzel_datei = git_cmd(
            &repo,
            &["cat-file", "-e", &format!("{}:datei.txt", erg.branch)],
        )
        .expect("cat-file");
        assert!(!wurzel_datei.status.success());

        // Fehler bei Symlink-Ziel in HEAD darf keinen verwaisten Branch hinterlassen:
        // In HEAD ist `verweis.txt` ein Symlink; im Arbeitsordner wird er durch eine
        // normale Datei ersetzt, sodass die Arbeitskopie ihn als normale Aenderung fuehrt,
        // der Worktree ab HEAD aber den Symlink enthaelt.
        fs::remove_file(unter.join("verweis.txt")).expect("symlink im arbeitsordner entfernen");
        fs::write(unter.join("verweis.txt"), "normale-datei\n").expect("normale datei");
        let session2 = "sess_11112222333344445555666677778888";
        let ak2 = Arbeitskopie::anlegen(&daten, session2, &unter).expect("ak2");
        fs::write(ak2.oben().join("verweis.txt"), "ueberschreibversuch\n").expect("verweis");
        let err = apply_branch_in(
            &daten,
            "run_33333333333333333333333333333333",
            session2,
            &unter,
            None,
        );
        assert!(matches!(
            err,
            Err(ApplyBranchFehler::Status(
                StatusCode::CONFLICT,
                "symlink_target",
                _
            ))
        ));
        let ref_check = git_cmd(
            &repo,
            &[
                "show-ref",
                "--verify",
                "--quiet",
                "refs/heads/kalnor/apply-33333333",
            ],
        )
        .expect("show-ref");
        assert!(
            !ref_check.status.success(),
            "verwaister Branch blieb stehen"
        );
        let wt_list = git_test(&repo, &["worktree", "list", "--porcelain"]);
        assert_eq!(wt_list.matches("worktree ").count(), 1);
    }
}
