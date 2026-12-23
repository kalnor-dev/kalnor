//! Host-seitige Verwaltung echter Git-Worktrees und Aufgaben-Branches (`kalnor/<id>`).
//!
//! Speicherlayout unter `KALNOR_DATA/git-worktrees/<id>/`:
//! - `meta.json` (`0600`): Basis-Repo, Branch-Name, Worktree-Name, HEAD bei Anlage
//! - `baum/`: das echte `git worktree`-Arbeitsverzeichnis
//! - `bwrap-gitfile` (`0600`): `gitdir: /tmp/kalnor-git-common/worktrees/<name>\n`
//! - `sperre` (`0600`): Lock-Datei (`flock`, exklusiv fuer Schreiber, gemeinsam fuer Leser)
//!
//! Alle `git`-Aufrufe laufen direkt per `Command::new("git")` ohne Shell.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use kalnor_workcopy::session_id_gueltig;
use rustix::fs::{FlockOperation, flock};
use serde::{Deserialize, Serialize};

/// Feste Versionsnummer des `meta.json`-Formats fuer Git-Worktrees.
pub const META_VERSION: u32 = 1;
/// Unterverzeichnis im Kalnor-Datenordner fuer alle Git-Worktrees.
pub const UNTERORDNER: &str = "git-worktrees";
/// Fester Mountpunkt von `common_dir` (`<basis>/.git`) innerhalb von `bwrap`.
pub const BWRAP_COMMON_DIR: &str = "/tmp/kalnor-git-common";

/// Fehler der Git-Worktree-Verwaltung.
#[derive(Debug)]
pub enum GitWorktreeFehler {
    /// Ein-/Ausgabefehler.
    Io(std::io::Error),
    /// Worktree ist durch einen aktiven Lauf gesperrt.
    Gesperrt,
    /// Worktree existiert nicht.
    Fehlt(String),
    /// Ungueltige Eingabe (ID, Branch-Name, Basis).
    Ungueltig(String),
    /// Git-Befehl schlug fehl.
    Git(String),
    /// Merge-Konflikt im Ziel-Repository.
    Konflikt(String),
    /// Uncommittete Aenderungen verhindern einen sauberen Merge.
    Schmutzig(String),
}

impl fmt::Display for GitWorktreeFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GitWorktreeFehler::Io(fehler) => write!(f, "Git-Worktree: {fehler}"),
            GitWorktreeFehler::Gesperrt => {
                write!(f, "Git-Worktree ist durch einen aktiven Lauf gesperrt")
            }
            GitWorktreeFehler::Fehlt(id) => write!(f, "Git-Worktree {id} fehlt"),
            GitWorktreeFehler::Ungueltig(text) => write!(f, "Git-Worktree ungültig: {text}"),
            GitWorktreeFehler::Git(text) => write!(f, "Git-Fehler: {text}"),
            GitWorktreeFehler::Konflikt(text) => write!(f, "{text}"),
            GitWorktreeFehler::Schmutzig(text) => write!(f, "{text}"),
        }
    }
}

impl std::error::Error for GitWorktreeFehler {}

impl From<std::io::Error> for GitWorktreeFehler {
    fn from(fehler: std::io::Error) -> Self {
        GitWorktreeFehler::Io(fehler)
    }
}

/// Erkannte Git-Repository-Informationen eines Arbeitsordners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRepoInfo {
    /// Kanonisches Repo-Wurzelverzeichnis (`--show-toplevel`).
    pub toplevel: PathBuf,
    /// Kanonischer gemeinsamer `.git`-Ordner (`--git-common-dir`).
    pub common_dir: PathBuf,
    /// Aktiver Branch bei Anlage, `None` bei detached HEAD.
    pub base_branch: Option<String>,
    /// Commit-Hash (`HEAD`) bei Anlage.
    pub base_head: String,
}

/// Persistierte Metadaten unter `KALNOR_DATA/git-worktrees/<id>/meta.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeMeta {
    /// Formatversion von `meta.json` (`META_VERSION`).
    pub version: u32,
    /// Worktree- bzw. Sitzungs-ID.
    pub id: String,
    /// Kanonischer Pfad des Basis-Repositories.
    pub basis: String,
    /// Kanonischer Pfad des gemeinsamen `.git`-Verzeichnisses.
    pub common_dir: String,
    /// Name des Unterordners unter `<common_dir>/worktrees/`.
    pub worktree_name: String,
    /// Name des Aufgaben-Branches (`kalnor/<id>`).
    pub branch: String,
    /// Ursprungs-Branch bei Anlage (`None` bei detached HEAD).
    pub base_branch: Option<String>,
    /// Start-Commit-Hash bei Anlage.
    pub base_head: String,
    /// Erstellungszeitpunkt in Nanosekunden seit Unix-Epoche.
    pub erstellt_am: i64,
}

/// Einzelne geaenderte Datei im Aufgaben-Branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeDatei {
    /// Gekuerzter Git-Porcelain-Statuscode (z. B. `M`, `A`, `??`).
    pub status: String,
    /// Relativer Dateipfad innerhalb des Worktrees.
    pub path: String,
}

/// Aktueller Zustand eines Git-Worktrees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeStatus {
    /// Ob der Worktree aktiv und lesbar ist.
    pub active: bool,
    /// Worktree- bzw. Sitzungs-ID.
    pub id: String,
    /// Name des Aufgaben-Branches.
    pub branch: String,
    /// Ursprungs-Branch bei Anlage (`None` bei detached HEAD).
    pub base_branch: Option<String>,
    /// Start-Commit-Hash bei Anlage.
    pub base_head: String,
    /// Aktueller Ziel-Branch im Basis-Repository.
    pub target_branch: Option<String>,
    /// Anzahl der Commits auf dem Aufgaben-Branch seit `base_head`.
    pub commits_ahead: u64,
    /// Anzahl der uncommitteten oder ungetrackten Dateien.
    pub dirty_files: usize,
    /// Liste der geaenderten Dateien aus `git status`.
    pub files: Vec<WorktreeDatei>,
    /// Dateisystempfad des Worktree-Arbeitsverzeichnisses.
    pub path: String,
}

/// Ergebnis einer Merge-Uebernahme ins Basis-Repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeErgebnis {
    /// Ob die Uebernahme abgeschlossen wurde.
    pub merged: bool,
    /// Name des uebernommenen Aufgaben-Branches.
    pub branch: String,
    /// Ziel-Branch im Basis-Repository.
    pub target_branch: Option<String>,
    /// Verwendete Strategie (`up-to-date`, `ff-only` oder `merge`).
    pub strategy: String,
    /// Ob offene Aenderungen im Worktree zuvor automatisch committet wurden.
    pub auto_committed: bool,
    /// Ob Worktree und Branch nach dem Merge entfernt wurden.
    pub cleaned_up: bool,
}

/// RAII-Wache ueber eine `flock`-Sperre auf `sperre`.
pub struct WorktreeSperre {
    datei: File,
}

impl Drop for WorktreeSperre {
    fn drop(&mut self) {
        // Ein paralleler Prozessstart kann den Deskriptor bis exec erben.
        // Auch dann muss der naechste Lauf sofort wieder sperren koennen.
        let _ = flock(&self.datei, FlockOperation::Unlock);
    }
}

/// Geoeffneter Git-Worktree einer Unterhaltung.
#[derive(Debug, Clone)]
pub struct GitWorktree {
    wurzel: PathBuf,
    basis: PathBuf,
    common_dir: PathBuf,
    baum: PathBuf,
    bwrap_gitfile: PathBuf,
    sperre_pfad: PathBuf,
    meta: WorktreeMeta,
}

fn jetzt_nanos() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// Builds a hardened host `git` command that refuses system config, hooks, fsmonitor,
/// SSH/editor/pager execution, ext transport, and external diff helpers.
fn git_befehl(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("-c")
        .arg("core.hooksPath=/dev/null")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("core.sshCommand=/bin/false")
        .arg("-c")
        .arg("core.editor=/bin/false")
        .arg("-c")
        .arg("core.pager=cat")
        .arg("-c")
        .arg("protocol.ext.allow=never")
        .arg("-c")
        .arg("diff.external=")
        .arg("-C")
        .arg(dir);
    cmd
}

fn git_ausfuehren(dir: &Path, args: &[&str]) -> Result<std::process::Output, GitWorktreeFehler> {
    git_befehl(dir)
        .args(args)
        .output()
        .map_err(GitWorktreeFehler::Io)
}

fn git_stdout(dir: &Path, args: &[&str]) -> Result<Vec<u8>, GitWorktreeFehler> {
    let out = git_ausfuehren(dir, args)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let meldung = if stderr.is_empty() {
            format!("git {} fehlgeschlagen", args.join(" "))
        } else {
            stderr
        };
        return Err(GitWorktreeFehler::Git(meldung));
    }
    Ok(out.stdout)
}

fn git_stdout_trim(dir: &Path, args: &[&str]) -> Result<String, GitWorktreeFehler> {
    Ok(String::from_utf8_lossy(&git_stdout(dir, args)?)
        .trim()
        .to_owned())
}

/// Aktiver Git-Branch des Arbeitsordners, auch aus Unterordnern und Worktrees.
/// Bei detached HEAD oder nicht lesbarem Repository fehlt der Wert.
pub(crate) fn aktueller_branch(dir: &Path) -> Option<String> {
    git_stdout_trim(dir, &["symbolic-ref", "--short", "-q", "HEAD"]).ok()
}

fn git_ok(dir: &Path, args: &[&str]) -> Result<(), GitWorktreeFehler> {
    let _ = git_stdout_trim(dir, args)?;
    Ok(())
}

/// Auch ein normales `git worktree remove` loescht ignorierte Dateien. Nur
/// fuer die Entfernung zaehlen sie mit, nie fuer Status oder Auto-Commit.
fn sauber_fuer_entfernung(baum: &Path) -> Result<bool, GitWorktreeFehler> {
    Ok(git_stdout(
        baum,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=normal",
            "--ignored=matching",
            "--ignore-submodules=none",
        ],
    )?
    .is_empty())
}

/// Entfernt nur die eigenen Verwaltungsdateien, niemals rekursiv einen
/// verbliebenen oder neu angelegten Baum.
fn metadaten_entfernen(wurzel: &Path) {
    for name in ["meta.json", "bwrap-gitfile", "sperre"] {
        let _ = fs::remove_file(wurzel.join(name));
    }
    let _ = fs::remove_dir(wurzel);
}

/// Aufrufer halten die exklusive Sperre von der Pruefung bis zum Ende.
/// Git prueft getrackte und ungetrackte Aenderungen bei remove erneut.
fn aufraeumen_unter_sperre(
    basis: &Path,
    wurzel: &Path,
    branch: &str,
    _sperre: &WorktreeSperre,
) -> Result<bool, GitWorktreeFehler> {
    let baum = wurzel.join("baum");
    if !sauber_fuer_entfernung(&baum)? {
        return Ok(false);
    }
    let baum_str = baum
        .to_str()
        .ok_or_else(|| GitWorktreeFehler::Git("Ungültiger Worktree-Pfad".to_owned()))?;
    git_ok(basis, &["worktree", "remove", baum_str])?;
    let _ = git_ok(basis, &["branch", "-d", branch]);
    metadaten_entfernen(wurzel);
    Ok(true)
}

/// Liest Porcelain v1 mit NUL-Trennern. Die ersten beiden Bytes sind
/// Statusspalten, auch ein Leerzeichen darin ist signifikant. Bei Rename
/// und Copy folgt der alte Name als weiterer Datensatz ohne Status.
fn status_dateien(bytes: &[u8]) -> Result<Vec<WorktreeDatei>, GitWorktreeFehler> {
    let ungueltig = || GitWorktreeFehler::Git("Ungültige Git-Statusausgabe".to_owned());
    let mut files = Vec::new();
    if bytes.is_empty() {
        return Ok(files);
    }
    let mut saetze = bytes
        .strip_suffix(&[0])
        .ok_or_else(ungueltig)?
        .split(|&b| b == 0);
    while let Some(satz) = saetze.next() {
        let [x, y, b' ', pfad @ ..] = satz else {
            return Err(ungueltig());
        };
        if pfad.is_empty()
            || ![x, y].iter().all(|c| b" MADTURC?!".contains(c))
            || (x, y) == (&b' ', &b' ')
        {
            return Err(ungueltig());
        }
        if [x, y].iter().any(|c| matches!(c, b'R' | b'C')) {
            saetze
                .next()
                .filter(|alt| !alt.is_empty())
                .ok_or_else(ungueltig)?;
        }
        files.push(WorktreeDatei {
            status: String::from_utf8_lossy(&satz[..2]).trim().to_owned(),
            path: String::from_utf8_lossy(pfad).into_owned(),
        });
    }
    Ok(files)
}

/// Prueft, ob ein Branch-Name gueltig und sicher ist.
#[must_use]
pub fn branch_name_gueltig(name: &str) -> bool {
    if name.is_empty() || name.len() > 80 {
        return false;
    }
    if matches!(name, "HEAD" | "main" | "master") {
        return false;
    }
    if name.starts_with('-')
        || name.starts_with('/')
        || name.starts_with('.')
        || name.ends_with('/')
        || name.ends_with('.')
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
    {
        return false;
    }
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
}

/// Bildet einen eindeutigen Standard-Branch-Namen (`kalnor/<short>`) fuer `run_id` im Repo.
#[must_use]
pub fn standard_branch_name(basis: &Path, run_id: &str) -> String {
    let hex = run_id
        .trim_start_matches("run_")
        .trim_start_matches("sess_");
    let kurz: String = hex
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let stamm = if kurz.is_empty() {
        "task".to_owned()
    } else {
        kurz
    };
    let erstvorschlag = format!("kalnor/{stamm}");
    if !branch_existiert(basis, &erstvorschlag) {
        return erstvorschlag;
    }
    for n in 2..=99 {
        let kandidat = format!("kalnor/{stamm}-{n}");
        if !branch_existiert(basis, &kandidat) {
            return kandidat;
        }
    }
    let zeit = (jetzt_nanos() & 0xffff_ffff) as u32;
    format!("kalnor/{stamm}-{zeit:08x}")
}

fn branch_existiert(basis: &Path, branch: &str) -> bool {
    let refname = format!("refs/heads/{branch}");
    Command::new("git")
        .arg("-C")
        .arg(basis)
        .args(["show-ref", "--verify", "--quiet", &refname])
        .status()
        .is_ok_and(|s| s.success())
}

/// Erkennt ein gueltiges Git-Repository exakt auf Ebene von `basis` (`cwd == toplevel` und
/// mindestens ein Commit unter `HEAD`). Liefert sonst `None` (dann greift OverlayFS).
#[must_use]
pub fn erkenne_git_repo(basis: &Path) -> Option<GitRepoInfo> {
    if !basis.is_dir() {
        return None;
    }
    let basis_kanon = fs::canonicalize(basis).ok()?;
    let toplevel_raw = git_stdout_trim(&basis_kanon, &["rev-parse", "--show-toplevel"]).ok()?;
    let toplevel = fs::canonicalize(Path::new(&toplevel_raw)).ok()?;
    if toplevel != basis_kanon {
        return None;
    }
    let common_raw = git_stdout_trim(&toplevel, &["rev-parse", "--git-common-dir"]).ok()?;
    let common_pfad = Path::new(&common_raw);
    let common_abs = if common_pfad.is_absolute() {
        common_pfad.to_path_buf()
    } else {
        toplevel.join(common_pfad)
    };
    let common_dir = fs::canonicalize(&common_abs).ok()?;
    let base_head = git_stdout_trim(&toplevel, &["rev-parse", "--verify", "HEAD"]).ok()?;
    if base_head.len() < 40 || !base_head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let base_branch = aktueller_branch(&toplevel);
    Some(GitRepoInfo {
        toplevel,
        common_dir,
        base_branch,
        base_head,
    })
}

fn worktree_name_aus_gitfile(baum: &Path) -> Result<String, GitWorktreeFehler> {
    let inhalt = fs::read_to_string(baum.join(".git"))?;
    let zeile = inhalt
        .lines()
        .next()
        .and_then(|z| z.trim().strip_prefix("gitdir:"))
        .map(str::trim)
        .ok_or_else(|| {
            GitWorktreeFehler::Git(format!(
                "Unerwartetes .git-Format im Worktree {}",
                baum.display()
            ))
        })?;
    let gitdir_pfad = Path::new(zeile);
    let eltern_ok = gitdir_pfad
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        == Some("worktrees");
    let name = gitdir_pfad
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| GitWorktreeFehler::Git("Worktree-Name in .git fehlt".to_owned()))?;
    if !eltern_ok
        || name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
    {
        return Err(GitWorktreeFehler::Git(format!(
            "Ungültiger Worktree-Name in .git: {name}"
        )));
    }
    Ok(name.to_owned())
}

fn bwrap_gitfile_schreiben(pfad: &Path, worktree_name: &str) -> Result<(), GitWorktreeFehler> {
    let inhalt = format!("gitdir: {BWRAP_COMMON_DIR}/worktrees/{worktree_name}\n");
    atomar_schreiben(pfad, inhalt.as_bytes())
}

fn meta_schreiben(pfad: &Path, meta: &WorktreeMeta) -> Result<(), GitWorktreeFehler> {
    let text = serde_json::to_string_pretty(meta)
        .map_err(|e| GitWorktreeFehler::Ungueltig(e.to_string()))?;
    atomar_schreiben(pfad, text.as_bytes())
}

fn atomar_schreiben(pfad: &Path, daten: &[u8]) -> Result<(), GitWorktreeFehler> {
    kalnor_security::fs_atomic::atomic_write(pfad, daten)?;
    Ok(())
}

fn ordner_0700(pfad: &Path) -> Result<(), GitWorktreeFehler> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(pfad)?;
    fs::set_permissions(pfad, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn sperre_datei_anlegen(pfad: &Path) -> Result<(), GitWorktreeFehler> {
    let f = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(pfad)?;
    f.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(())
}

fn git_identitaet_fehlt(dir: &Path) -> bool {
    let name_ok =
        git_stdout_trim(dir, &["config", "--get", "user.name"]).is_ok_and(|v| !v.trim().is_empty());
    let mail_ok = git_stdout_trim(dir, &["config", "--get", "user.email"])
        .is_ok_and(|v| !v.trim().is_empty());
    !name_ok || !mail_ok
}

impl GitWorktree {
    /// Legt einen neuen Git-Worktree + Branch fuer `id` ab `HEAD` an.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn ID, Basis-Repo oder Branch ungueltig sind, der Worktree
    /// schon existiert oder Git-/E/A-Operationen fehlschlagen.
    pub fn anlegen(
        daten_wurzel: &Path,
        id: &str,
        basis: &Path,
        branch_opt: Option<&str>,
        run_id_hint: &str,
    ) -> Result<Self, GitWorktreeFehler> {
        Self::anlegen_ab(daten_wurzel, id, basis, branch_opt, run_id_hint, "HEAD")
    }

    /// Legt einen neuen Git-Worktree + Branch fuer `id` ab einem gueltigen Start-Commit
    /// (`HEAD` oder ein 40-stelliger Hex-Commit-Hash) an.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn `start_rev`, ID, Basis-Repo oder Branch ungueltig sind,
    /// der Worktree schon existiert oder Git-/E/A-Operationen fehlschlagen.
    pub fn anlegen_ab(
        daten_wurzel: &Path,
        id: &str,
        basis: &Path,
        branch_opt: Option<&str>,
        run_id_hint: &str,
        start_rev: &str,
    ) -> Result<Self, GitWorktreeFehler> {
        if start_rev != "HEAD"
            && (start_rev.len() != 40 || !start_rev.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(GitWorktreeFehler::Ungueltig(format!(
                "Ungültiger Start-Commit {start_rev}"
            )));
        }
        if !session_id_gueltig(id) {
            return Err(GitWorktreeFehler::Ungueltig(format!(
                "Session-ID {id} ist ungültig"
            )));
        }
        let info = erkenne_git_repo(basis).ok_or_else(|| {
            GitWorktreeFehler::Ungueltig(format!(
                "{} ist kein Git-Repository mit gültigem HEAD-Commit",
                basis.display()
            ))
        })?;
        let branch = match branch_opt {
            Some(b) => {
                if !branch_name_gueltig(b) {
                    return Err(GitWorktreeFehler::Ungueltig(format!(
                        "Branch-Name {b} ist ungültig oder geschützt"
                    )));
                }
                if branch_existiert(&info.toplevel, b) {
                    return Err(GitWorktreeFehler::Ungueltig(format!(
                        "Branch {b} existiert bereits"
                    )));
                }
                b.to_owned()
            }
            None => standard_branch_name(&info.toplevel, run_id_hint),
        };
        let basis_dir = daten_wurzel.join(UNTERORDNER);
        ordner_0700(&basis_dir)?;
        let wurzel = basis_dir.join(id);
        if wurzel.exists() {
            return Err(GitWorktreeFehler::Ungueltig(format!(
                "Worktree {id} existiert bereits"
            )));
        }
        // Nur das selbst angelegte Verzeichnis darf der Rollback aufraeumen.
        fs::DirBuilder::new().mode(0o700).create(&wurzel)?;
        let baum = wurzel.join("baum");
        let sperre_pfad = wurzel.join("sperre");
        let bwrap_gitfile = wurzel.join("bwrap-gitfile");
        let meta_pfad = wurzel.join("meta.json");

        let sperre = Self::sperren_mit(&sperre_pfad, FlockOperation::NonBlockingLockExclusive)?;
        let mut angelegt = false;
        let mut setup = || -> Result<Self, GitWorktreeFehler> {
            let baum_str = baum.to_str().ok_or_else(|| {
                GitWorktreeFehler::Ungueltig("Worktree-Pfad ist kein gültiges UTF-8".to_owned())
            })?;
            git_ok(
                &info.toplevel,
                &["worktree", "add", "-b", &branch, baum_str, start_rev],
            )?;
            angelegt = true;
            let base_head = if start_rev == "HEAD" {
                info.base_head.clone()
            } else {
                start_rev.to_owned()
            };
            let worktree_name = worktree_name_aus_gitfile(&baum)?;
            bwrap_gitfile_schreiben(&bwrap_gitfile, &worktree_name)?;
            let meta = WorktreeMeta {
                version: META_VERSION,
                id: id.to_owned(),
                basis: info.toplevel.to_string_lossy().into_owned(),
                common_dir: info.common_dir.to_string_lossy().into_owned(),
                worktree_name,
                branch: branch.clone(),
                base_branch: info.base_branch.clone(),
                base_head,
                erstellt_am: jetzt_nanos(),
            };
            meta_schreiben(&meta_pfad, &meta)?;
            Ok(Self {
                wurzel: wurzel.clone(),
                basis: info.toplevel.clone(),
                common_dir: info.common_dir.clone(),
                baum: baum.clone(),
                bwrap_gitfile: bwrap_gitfile.clone(),
                sperre_pfad: sperre_pfad.clone(),
                meta,
            })
        };
        match setup() {
            Ok(wt) => Ok(wt),
            Err(fehler) => {
                if angelegt {
                    let _ = aufraeumen_unter_sperre(&info.toplevel, &wurzel, &branch, &sperre);
                } else if matches!(baum.try_exists(), Ok(false)) {
                    metadaten_entfernen(&wurzel);
                }
                Err(fehler)
            }
        }
    }

    /// Oeffnet einen bestehenden Git-Worktree anhand seiner ID (`session_id` oder `sess_<hex>`).
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn die ID ungueltig ist, `meta.json` oder der Worktree-Ordner
    /// fehlen, die Basis nicht uebereinstimmt oder E/A-Fehler auftreten.
    pub fn oeffnen(
        daten_wurzel: &Path,
        id: &str,
        basis_opt: Option<&Path>,
    ) -> Result<Self, GitWorktreeFehler> {
        if !session_id_gueltig(id) {
            return Err(GitWorktreeFehler::Ungueltig(format!(
                "Session-ID {id} ist ungültig"
            )));
        }
        let wurzel = daten_wurzel.join(UNTERORDNER).join(id);
        let meta_pfad = wurzel.join("meta.json");
        if !meta_pfad.is_file() {
            return Err(GitWorktreeFehler::Fehlt(id.to_owned()));
        }
        let text = fs::read_to_string(&meta_pfad)?;
        let meta: WorktreeMeta = serde_json::from_str(&text)
            .map_err(|e| GitWorktreeFehler::Ungueltig(format!("meta.json ungültig: {e}")))?;
        if meta.version != META_VERSION {
            return Err(GitWorktreeFehler::Ungueltig(format!(
                "meta.json hat Version {}, erwartet {}",
                meta.version, META_VERSION
            )));
        }
        let basis = PathBuf::from(&meta.basis);
        if let Some(erwartet) = basis_opt {
            let b_kanon = fs::canonicalize(&basis).map_err(|_| {
                GitWorktreeFehler::Fehlt(format!("Basis-Repo {} fehlt", basis.display()))
            })?;
            let e_kanon = fs::canonicalize(erwartet).map_err(|_| {
                GitWorktreeFehler::Ungueltig(format!("Basis {} fehlt", erwartet.display()))
            })?;
            if b_kanon != e_kanon {
                return Err(GitWorktreeFehler::Ungueltig(format!(
                    "Worktree {id} gehört zu {}, nicht zu {}",
                    b_kanon.display(),
                    e_kanon.display()
                )));
            }
        }
        let baum = wurzel.join("baum");
        if !baum.is_dir() {
            return Err(GitWorktreeFehler::Fehlt(format!(
                "{} (Worktree-Ordner fehlt)",
                id
            )));
        }
        let common_dir = PathBuf::from(&meta.common_dir);
        let bwrap_gitfile = wurzel.join("bwrap-gitfile");
        let sperre_pfad = wurzel.join("sperre");
        if !sperre_pfad.exists() {
            sperre_datei_anlegen(&sperre_pfad)?;
        }
        if !bwrap_gitfile.is_file() {
            bwrap_gitfile_schreiben(&bwrap_gitfile, &meta.worktree_name)?;
        }
        Ok(Self {
            wurzel,
            basis,
            common_dir,
            baum,
            bwrap_gitfile,
            sperre_pfad,
            meta,
        })
    }

    /// Exklusive Sperre (fuer schreibende Laeufe, Merge, Verwerfen).
    ///
    /// # Errors
    ///
    /// Gibt `Err(GitWorktreeFehler::Gesperrt)` bei belegter Sperre oder `Io` bei
    /// Dateisystemfehlern zurueck.
    pub fn sperren(&self) -> Result<WorktreeSperre, GitWorktreeFehler> {
        Self::sperren_mit(&self.sperre_pfad, FlockOperation::NonBlockingLockExclusive)
    }

    /// Gemeinsame Sperre (fuer lesende Laeufe).
    ///
    /// # Errors
    ///
    /// Gibt `Err(GitWorktreeFehler::Gesperrt)` bei exklusiv belegter Sperre oder `Io` bei
    /// Dateisystemfehlern zurueck.
    pub fn sperren_gemeinsam(&self) -> Result<WorktreeSperre, GitWorktreeFehler> {
        Self::sperren_mit(&self.sperre_pfad, FlockOperation::NonBlockingLockShared)
    }

    fn sperren_mit(pfad: &Path, op: FlockOperation) -> Result<WorktreeSperre, GitWorktreeFehler> {
        let datei = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(pfad)?;
        match flock(&datei, op) {
            Ok(()) => Ok(WorktreeSperre { datei }),
            Err(rustix::io::Errno::WOULDBLOCK) => Err(GitWorktreeFehler::Gesperrt),
            Err(fehler) => Err(GitWorktreeFehler::Io(std::io::Error::from(fehler))),
        }
    }

    /// Benennt einen vorlaeufigen Worktree (`sess_<hex>`) sauber per `git worktree move`
    /// auf die echte `session_id` um und haelt `.git`/`bwrap-gitfile`/`meta.json` synchron.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn `neu_id` ungueltig ist, das Ziel schon existiert oder
    /// `git worktree move` bzw. das Schreiben der Metadaten fehlschlaegt.
    pub fn umbenennen(&mut self, neu_id: &str) -> Result<(), GitWorktreeFehler> {
        if !session_id_gueltig(neu_id) {
            return Err(GitWorktreeFehler::Ungueltig(format!(
                "Session-ID {neu_id} ist ungültig"
            )));
        }
        if neu_id == self.meta.id {
            return Ok(());
        }
        let Some(basis_dir) = self.wurzel.parent() else {
            return Err(GitWorktreeFehler::Ungueltig(
                "Worktree-Wurzel hat keinen Elternordner".to_owned(),
            ));
        };
        let alt_wurzel = self.wurzel.clone();
        let neu_wurzel = basis_dir.join(neu_id);
        if neu_wurzel.exists() {
            return Err(GitWorktreeFehler::Ungueltig(format!(
                "Worktree {neu_id} existiert bereits"
            )));
        }
        ordner_0700(&neu_wurzel)?;
        let neu_baum = neu_wurzel.join("baum");
        let alt_str = self.baum.to_str().ok_or_else(|| {
            GitWorktreeFehler::Ungueltig("Alter Worktree-Pfad kein UTF-8".to_owned())
        })?;
        let neu_str = neu_baum.to_str().ok_or_else(|| {
            GitWorktreeFehler::Ungueltig("Neuer Worktree-Pfad kein UTF-8".to_owned())
        })?;
        if let Err(fehler) = git_ok(&self.basis, &["worktree", "move", alt_str, neu_str]) {
            let _ = fs::remove_dir_all(&neu_wurzel);
            return Err(fehler);
        }
        let neu_name = worktree_name_aus_gitfile(&neu_baum)?;
        let neu_gitfile = neu_wurzel.join("bwrap-gitfile");
        let neu_sperre = neu_wurzel.join("sperre");
        let neu_meta_pfad = neu_wurzel.join("meta.json");
        bwrap_gitfile_schreiben(&neu_gitfile, &neu_name)?;
        sperre_datei_anlegen(&neu_sperre)?;

        let mut neu_meta = self.meta.clone();
        neu_meta.id = neu_id.to_owned();
        neu_meta.worktree_name = neu_name;
        meta_schreiben(&neu_meta_pfad, &neu_meta)?;

        self.wurzel = neu_wurzel;
        self.baum = neu_baum;
        self.bwrap_gitfile = neu_gitfile;
        self.sperre_pfad = neu_sperre;
        self.meta = neu_meta;
        let _ = fs::remove_dir_all(&alt_wurzel);
        Ok(())
    }

    /// Liefert ein schreibgeschuetztes `.venv`-Bind aus dem Basis-Repo, wenn dort ein echtes
    /// `.venv`-Verzeichnis liegt, es im Worktree fehlt und von Git ignoriert wird.
    #[must_use]
    pub fn venv_ro_bind(&self) -> Option<PathBuf> {
        let basis_venv = self.basis.join(".venv");
        let meta = fs::symlink_metadata(&basis_venv).ok()?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return None;
        }
        if self.baum.join(".venv").exists() {
            return None;
        }
        let ignoriert = git_befehl(&self.baum)
            .args(["check-ignore", "-q", ".venv"])
            .status()
            .is_ok_and(|s| s.success());
        ignoriert.then_some(basis_venv)
    }

    /// Ermittelt Status, Commits und geaenderte Dateien des Aufgaben-Branches.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn `git status` oder `git rev-list` fehlschlaegt oder eine
    /// unerwartete Ausgabe liefert.
    pub fn status(&self) -> Result<WorktreeStatus, GitWorktreeFehler> {
        let porcelain = git_stdout(
            &self.baum,
            &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        )?;
        let files = status_dateien(&porcelain)?;
        let bereich = format!("{}..{}", self.meta.base_head, self.meta.branch);
        let ahead_raw = git_stdout_trim(&self.basis, &["rev-list", "--count", &bereich])?;
        let commits_ahead = ahead_raw
            .parse::<u64>()
            .map_err(|_| GitWorktreeFehler::Git("Ungültige Anzahl an Commits".to_owned()))?;
        let target_branch = aktueller_branch(&self.basis);
        Ok(WorktreeStatus {
            active: true,
            id: self.meta.id.clone(),
            branch: self.meta.branch.clone(),
            base_branch: self.meta.base_branch.clone(),
            base_head: self.meta.base_head.clone(),
            target_branch,
            commits_ahead,
            dirty_files: files.len(),
            files,
            path: self.baum.to_string_lossy().into_owned(),
        })
    }

    fn auf_startstand(&self) -> Result<bool, GitWorktreeFehler> {
        Ok(git_stdout_trim(&self.baum, &["rev-parse", "--verify", "HEAD"])? == self.meta.base_head)
    }

    /// Ob HEAD auf dem Start-Commit steht und auch ignorierte Dateien fehlen.
    ///
    /// # Errors
    /// Gibt Git- und E/A-Fehler der Zustandspruefung weiter.
    pub fn ist_leer(&self) -> Result<bool, GitWorktreeFehler> {
        Ok(self.auf_startstand()? && sauber_fuer_entfernung(&self.baum)?)
    }

    /// Entfernt einen abgebrochenen Lauf nur bei unter Sperre bestaetigtem Startstand.
    ///
    /// # Errors
    /// Meldet belegte Sperren sowie Fehler von Git und Dateisystem.
    pub(crate) fn leeren_entfernen(&self) -> Result<bool, GitWorktreeFehler> {
        let sperre = self.sperren()?;
        if !self.auf_startstand()? {
            return Ok(false);
        }
        aufraeumen_unter_sperre(&self.basis, &self.wurzel, &self.meta.branch, &sperre)
    }

    /// Uebernimmt den Aufgaben-Branch sauber in den aktuellen Branch des Basis-Repos.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn die Sperre belegt ist, Basis oder Worktree uncommittete
    /// Aenderungen enthalten (ohne `commit_dirty`), ein Merge-Konflikt auftritt oder ein
    /// Git-/E/A-Fehler passiert.
    pub fn mergen(
        &self,
        commit_dirty: bool,
        behalten: bool,
    ) -> Result<MergeErgebnis, GitWorktreeFehler> {
        let sperre = self.sperren()?;
        let basis_dirty = git_stdout_trim(
            &self.basis,
            &["status", "--porcelain=v1", "--untracked-files=no"],
        )?;
        if !basis_dirty.is_empty() {
            return Err(GitWorktreeFehler::Schmutzig(
                "Im Basis-Repository gibt es nicht committete Änderungen. Bitte dort zuerst committen oder verwerfen."
                    .to_owned(),
            ));
        }
        let st = self.status()?;
        let mut auto_committed = false;
        if st.dirty_files > 0 {
            if !commit_dirty {
                return Err(GitWorktreeFehler::Schmutzig(format!(
                    "Im Aufgaben-Branch {} liegen noch {} nicht committete Änderungen.",
                    self.meta.branch, st.dirty_files
                )));
            }
            git_ok(&self.baum, &["add", "-A"])?;
            let msg = format!("kalnor: Aenderungen aus {}", self.meta.branch);
            if git_identitaet_fehlt(&self.baum) {
                git_ok(
                    &self.baum,
                    &[
                        "-c",
                        "user.name=Kalnor",
                        "-c",
                        "user.email=kalnor@local",
                        "commit",
                        "-m",
                        &msg,
                    ],
                )?;
            } else {
                git_ok(&self.baum, &["commit", "-m", &msg])?;
            }
            auto_committed = true;
        }

        let target_branch = aktueller_branch(&self.basis);
        let bereich = format!("HEAD..{}", self.meta.branch);
        let vor_head = git_stdout_trim(&self.basis, &["rev-list", "--count", &bereich])?
            .parse::<u64>()
            .unwrap_or(0);

        let strategy = if vor_head == 0 {
            "up-to-date".to_owned()
        } else if git_ok(&self.basis, &["merge", "--ff-only", &self.meta.branch]).is_ok() {
            "ff-only".to_owned()
        } else {
            let merge_res = if git_identitaet_fehlt(&self.basis) {
                git_ok(
                    &self.basis,
                    &[
                        "-c",
                        "user.name=Kalnor",
                        "-c",
                        "user.email=kalnor@local",
                        "merge",
                        "--no-edit",
                        &self.meta.branch,
                    ],
                )
            } else {
                git_ok(&self.basis, &["merge", "--no-edit", &self.meta.branch])
            };
            if merge_res.is_err() {
                let _ = git_ok(&self.basis, &["merge", "--abort"]);
                return Err(GitWorktreeFehler::Konflikt(format!(
                    "Merge-Konflikt beim Übernehmen von {}. Der Aufgaben-Branch bleibt erhalten.",
                    self.meta.branch
                )));
            }
            "merge".to_owned()
        };

        let cleaned_up = !behalten
            && aufraeumen_unter_sperre(&self.basis, &self.wurzel, &self.meta.branch, &sperre)?;
        Ok(MergeErgebnis {
            merged: true,
            branch: self.meta.branch.clone(),
            target_branch,
            strategy,
            auto_committed,
            cleaned_up,
        })
    }

    /// Verwirft Worktree und Branch restlos.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn die Sperre belegt ist oder das Loeschen von Branch oder
    /// Verwaltungsordner fehlschlaegt.
    pub fn verwerfen(&self) -> Result<(), GitWorktreeFehler> {
        let sperre = self.sperren()?;
        if self.baum.exists()
            && let Some(baum_str) = self.baum.to_str()
        {
            let _ = git_ok(&self.basis, &["worktree", "remove", "--force", baum_str]);
        }
        let _ = git_ok(&self.basis, &["worktree", "prune"]);
        if branch_existiert(&self.basis, &self.meta.branch) {
            git_ok(&self.basis, &["branch", "-D", &self.meta.branch])?;
        }
        drop(sperre);
        if self.wurzel.exists() {
            fs::remove_dir_all(&self.wurzel)?;
        }
        Ok(())
    }

    /// ID des Worktrees bzw. der zugeordneten Sitzung.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.meta.id
    }

    /// Name des Aufgaben-Branches.
    #[must_use]
    pub fn branch(&self) -> &str {
        &self.meta.branch
    }

    /// Name of the worktree directory under `<common_dir>/worktrees/`.
    #[must_use]
    pub fn worktree_name(&self) -> &str {
        &self.meta.worktree_name
    }

    /// Basis-Branch bei Anlage (`None` bei detached HEAD).
    #[must_use]
    pub fn base_branch(&self) -> Option<&str> {
        self.meta.base_branch.as_deref()
    }

    /// Pfad zum Arbeitsverzeichnis (`baum/`) des Worktrees.
    #[must_use]
    pub fn baum(&self) -> &Path {
        &self.baum
    }

    /// Kanonischer Pfad des Basis-Repositories.
    #[must_use]
    pub fn basis(&self) -> &Path {
        &self.basis
    }

    /// Kanonischer Pfad des gemeinsamen `.git`-Verzeichnisses.
    #[must_use]
    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }

    /// Pfad zur `bwrap-gitfile`-Datei fuer die Sandbox-Einbindung.
    #[must_use]
    pub fn bwrap_gitfile(&self) -> &Path {
        &self.bwrap_gitfile
    }

    /// Verwaltungsordner dieses Worktrees unter `KALNOR_DATA/git-worktrees/<id>/`.
    #[must_use]
    pub fn wurzel(&self) -> &Path {
        &self.wurzel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} fehlgeschlagen: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn temp_repo() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let w = fs::canonicalize(t.path()).unwrap();
        let repo = w.join("repo");
        let daten = w.join("daten");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&daten).unwrap();
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        fs::write(repo.join("README.md"), "basis\n").unwrap();
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-m", "init"]);
        (t, repo, daten)
    }

    #[test]
    fn erkennt_git_repo_und_lehnt_leeres_oder_unterordner_ab() {
        let t = tempfile::tempdir().unwrap();
        let w = fs::canonicalize(t.path()).unwrap();
        assert!(erkenne_git_repo(&w).is_none());

        let leer = w.join("leer");
        fs::create_dir_all(&leer).unwrap();
        git(&leer, &["init", "-b", "main"]);
        assert!(erkenne_git_repo(&leer).is_none());

        let (_t2, repo, _daten) = temp_repo();
        let info = erkenne_git_repo(&repo).expect("Gueltiges Repo nicht erkannt");
        assert_eq!(info.toplevel, repo);
        assert_eq!(info.common_dir, repo.join(".git"));
        assert_eq!(info.base_branch.as_deref(), Some("main"));
        assert_eq!(info.base_head.len(), 40);

        let sub = repo.join("unter");
        fs::create_dir_all(&sub).unwrap();
        assert!(erkenne_git_repo(&sub).is_none());
    }

    #[test]
    fn prueft_branch_namen_streng() {
        assert!(branch_name_gueltig("kalnor/1234abcd"));
        assert!(branch_name_gueltig("feat/meine-aufgabe_1"));
        assert!(!branch_name_gueltig(""));
        assert!(!branch_name_gueltig("-rf"));
        assert!(!branch_name_gueltig("main"));
        assert!(!branch_name_gueltig("master"));
        assert!(!branch_name_gueltig("HEAD"));
        assert!(!branch_name_gueltig("foo..bar"));
        assert!(!branch_name_gueltig("foo//bar"));
        assert!(!branch_name_gueltig("foo@{0}"));
        assert!(!branch_name_gueltig("foo.lock"));
        assert!(!branch_name_gueltig("mit leerzeichen"));
        assert!(!branch_name_gueltig(&"a".repeat(81)));
    }

    #[test]
    fn merge_erhaelt_unstaged_einzeichen_datei_und_sonderzeichen() {
        let (_t, repo, daten) = temp_repo();
        fs::write(repo.join("a"), "alt").unwrap();
        git(&repo, &["add", "a"]);
        git(&repo, &["commit", "-m", "a"]);
        let wt = GitWorktree::anlegen(
            &daten,
            "sess_11223344556677889900aabbccddeeff",
            &repo,
            None,
            "run_11223344556677889900aabbccddeeff",
        )
        .unwrap();
        fs::write(wt.baum().join("a"), "neu").unwrap();
        assert!(!wt.ist_leer().unwrap());
        assert!(matches!(
            wt.mergen(false, false),
            Err(GitWorktreeFehler::Schmutzig(_))
        ));
        assert_eq!(fs::read(wt.baum().join("a")).unwrap(), b"neu");
        assert_eq!(fs::read(repo.join("a")).unwrap(), b"alt");
        let neu = " ä\n ";
        git(wt.baum(), &["mv", "README.md", neu]);
        fs::write(wt.baum().join("🦀"), "test").unwrap();
        let st = wt.status().unwrap();
        assert_eq!(st.dirty_files, 3);
        assert!(st.files.iter().any(|d| d.path == neu && d.status == "R"));
        assert!(st.files.iter().any(|d| d.path == "🦀" && d.status == "??"));
        assert!(!wt.leeren_entfernen().unwrap());
        assert_eq!(fs::read(wt.baum().join("a")).unwrap(), b"neu");
    }

    #[test]
    fn merge_uebernimmt_nur_versionierte_aenderungen_und_erhaelt_ignorierte_dateien() {
        let (_t, repo, daten) = temp_repo();
        fs::write(repo.join(".gitignore"), "lokal/\n").unwrap();
        git(&repo, &["add", ".gitignore"]);
        git(&repo, &["commit", "-m", "lokale Daten ignorieren"]);
        let id = "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let wt = GitWorktree::anlegen(&daten, id, &repo, None, "run_a").unwrap();
        fs::create_dir(wt.baum().join("lokal")).unwrap();
        let lokal = wt.baum().join("lokal/stand.db");
        fs::write(&lokal, "privat").unwrap();
        assert_eq!(wt.status().unwrap().dirty_files, 0);
        let ergebnis = wt.mergen(false, false).unwrap();
        assert!(ergebnis.merged);
        assert!(!ergebnis.cleaned_up);
        assert_eq!(fs::read(&lokal).unwrap(), b"privat");

        fs::write(wt.baum().join("README.md"), "neu").unwrap();
        let ergebnis = wt.mergen(true, false).unwrap();
        assert!(ergebnis.merged && ergebnis.auto_committed);
        assert!(!ergebnis.cleaned_up);
        assert_eq!(fs::read(repo.join("README.md")).unwrap(), b"neu");
        assert!(!repo.join("lokal/stand.db").exists());
        assert_eq!(fs::read(&lokal).unwrap(), b"privat");
        assert!(branch_existiert(&repo, wt.branch()));
        GitWorktree::oeffnen(&daten, id, Some(&repo))
            .unwrap()
            .verwerfen()
            .unwrap();
        assert!(!wt.wurzel().exists());
        assert!(!branch_existiert(&repo, wt.branch()));
    }

    #[test]
    fn startabbruch_erhaelt_ignorierte_dateien_auch_beim_drop() {
        let (_t, repo, daten) = temp_repo();
        fs::create_dir_all(repo.join(".git/info")).unwrap();
        fs::write(repo.join(".git/info/exclude"), "*.lokal\n").unwrap();
        let mut projektion = crate::huelle::Projektion::vorbereiten_mit_modus(
            &daten,
            crate::zugriff::Stufe::Ausfuehren,
            None,
            &repo,
            &kalnor_protocol::RunId::neu().unwrap(),
            None,
            true,
            None,
            None,
            None,
        )
        .unwrap();
        let wt = projektion.git_worktree().unwrap().clone();
        let lokal = wt.baum().join("daten.lokal");
        fs::write(&lokal, "behalten").unwrap();
        projektion.abbrechen();
        assert!(projektion.git_worktree().is_some());
        drop(projektion);
        assert_eq!(fs::read(&lokal).unwrap(), b"behalten");
        assert!(branch_existiert(&repo, wt.branch()));
        assert!(!wt.ist_leer().unwrap());
    }

    #[test]
    fn fehler_beim_anlegen_loescht_keinen_unbestaetigten_checkout() {
        let (_t, repo, daten) = temp_repo();
        let id = "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let wurzel = daten.join(UNTERORDNER).join(id);
        let branch = "kalnor/abbruch";
        // Vor dem Checkout bleibt nur das eigene, leere Verzeichnis.
        assert!(
            GitWorktree::anlegen_ab(&daten, id, &repo, Some(branch), "run_a", &"f".repeat(40))
                .is_err()
        );
        assert!(!wurzel.exists());
        assert!(!branch_existiert(&repo, branch));
    }

    #[test]
    fn host_git_fuehrt_keine_hooks_oder_fsmonitor_aus() {
        use std::os::unix::fs::PermissionsExt;

        let (t, repo, daten) = temp_repo();
        let sentinel = t.path().join("escaped");
        let hooks = repo.join(".git/hooks");
        fs::create_dir_all(&hooks).unwrap();
        let hook_script = format!("#!/bin/sh\ntouch '{}'\nexit 1\n", sentinel.display());
        for name in ["post-checkout", "pre-commit", "post-merge"] {
            let p = hooks.join(name);
            fs::write(&p, &hook_script).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let fsmonitor = t.path().join("fsmonitor.sh");
        fs::write(
            &fsmonitor,
            format!("#!/bin/sh\ntouch '{}'\n", sentinel.display()),
        )
        .unwrap();
        fs::set_permissions(&fsmonitor, fs::Permissions::from_mode(0o755)).unwrap();
        git(
            &repo,
            &["config", "core.hooksPath", hooks.to_str().unwrap()],
        );
        git(
            &repo,
            &["config", "core.fsmonitor", fsmonitor.to_str().unwrap()],
        );

        let id = "sess_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let wt = GitWorktree::anlegen(&daten, id, &repo, Some("kalnor/safe"), "run_safe").unwrap();
        fs::write(wt.baum().join("ok.txt"), "safe\n").unwrap();
        let st = wt.status().unwrap();
        assert_eq!(st.dirty_files, 1);
        let merged = wt.mergen(true, false).unwrap();
        assert!(merged.merged);
        assert!(
            !sentinel.exists(),
            "host git must never execute repo hooks or core.fsmonitor"
        );
    }

    #[test]
    fn startabbruch_laesst_eigene_commits_und_entfernt_nur_leere_baeume() {
        let (_t, repo, daten) = temp_repo();
        let id = "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let wt = GitWorktree::anlegen(&daten, id, &repo, None, "run_a").unwrap();
        let leser = wt.sperren_gemeinsam().unwrap();
        let _geerbter_deskriptor = leser.datei.try_clone().unwrap();
        assert!(matches!(
            wt.leeren_entfernen(),
            Err(GitWorktreeFehler::Gesperrt)
        ));
        assert!(wt.baum().exists());
        drop(leser);
        assert!(wt.leeren_entfernen().unwrap());
        assert!(!wt.wurzel().exists());
        assert!(!branch_existiert(&repo, wt.branch()));

        let wt = GitWorktree::anlegen(&daten, id, &repo, None, "run_a").unwrap();
        git(wt.baum(), &["commit", "--allow-empty", "-m", "behalten"]);
        assert!(!wt.leeren_entfernen().unwrap());
        assert_eq!(wt.status().unwrap().commits_ahead, 1);
        assert!(branch_existiert(&repo, wt.branch()));
    }

    #[test]
    fn unvollstaendige_statusausgabe_ist_nie_sauber() {
        for s in [&b" M a"[..], b" M \0", b"R  neu\0", b"\0", b"M a\0"] {
            assert!(status_dateien(s).is_err());
        }
        assert_eq!(status_dateien(b" M \xff\0").unwrap().len(), 1);
    }

    #[test]
    fn lebenszyklus_anlegen_umbenennen_status_und_merge_mit_cleanup() {
        let (_t, repo, daten) = temp_repo();
        let prov_id = "sess_11223344556677889900aabbccddeeff";
        let real_id = "11223344-5566-7788-9900-aabbccddeeff";
        let mut wt = GitWorktree::anlegen(
            &daten,
            prov_id,
            &repo,
            None,
            "run_11223344556677889900aabbccddeeff",
        )
        .unwrap();
        assert!(wt.branch().starts_with("kalnor/11223344"));
        assert!(wt.ist_leer().unwrap());

        fs::write(wt.baum().join("neu.txt"), "inhalt\n").unwrap();
        let st = wt.status().unwrap();
        assert_eq!(st.dirty_files, 1);
        assert_eq!(st.commits_ahead, 0);

        wt.umbenennen(real_id).unwrap();
        assert_eq!(wt.id(), real_id);
        assert!(!daten.join(format!("git-worktrees/{prov_id}")).exists());
        let gitfile = fs::read_to_string(wt.bwrap_gitfile()).unwrap();
        assert!(gitfile.starts_with("gitdir: /tmp/kalnor-git-common/worktrees/"));

        // Ohne commit_dirty scheitert Merge sauber.
        assert!(matches!(
            wt.mergen(false, false),
            Err(GitWorktreeFehler::Schmutzig(_))
        ));
        assert!(!repo.join("neu.txt").exists());

        // Mit commit_dirty committet, merged ff-only in main und raeumt auf.
        let ergebnis = wt.mergen(true, false).unwrap();
        assert!(ergebnis.merged);
        assert!(ergebnis.auto_committed);
        assert!(ergebnis.cleaned_up);
        assert_eq!(ergebnis.strategy, "ff-only");
        assert_eq!(
            fs::read_to_string(repo.join("neu.txt")).unwrap(),
            "inhalt\n"
        );
        assert!(!wt.wurzel().exists());
        assert!(!branch_existiert(&repo, wt.branch()));
    }

    #[test]
    fn merge_schuetzt_schmutzige_basis_und_bricht_konflikte_sauber_ab() {
        let (_t, repo, daten) = temp_repo();
        let id = "sess_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let wt = GitWorktree::anlegen(&daten, id, &repo, Some("kalnor/konflikt"), "run_a").unwrap();
        fs::write(wt.baum().join("README.md"), "branch\n").unwrap();
        git(wt.baum(), &["add", "README.md"]);
        git(wt.baum(), &["commit", "-m", "branch edit"]);

        // 1) Schmutzige getrackte Datei im Basis-Repo blockiert Merge.
        fs::write(repo.join("README.md"), "dirty basis\n").unwrap();
        assert!(matches!(
            wt.mergen(false, false),
            Err(GitWorktreeFehler::Schmutzig(_))
        ));

        // 2) Divergierender Commit im Basis-Repo -> Merge-Konflikt + sauberer Abort.
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-m", "basis edit"]);
        assert!(matches!(
            wt.mergen(false, false),
            Err(GitWorktreeFehler::Konflikt(_))
        ));
        assert_eq!(
            fs::read_to_string(repo.join("README.md")).unwrap(),
            "dirty basis\n"
        );
        assert!(branch_existiert(&repo, "kalnor/konflikt"));

        // 3) Verwerfen raeumt danach komplett auf.
        wt.verwerfen().unwrap();
        assert!(!wt.wurzel().exists());
        assert!(!branch_existiert(&repo, "kalnor/konflikt"));
    }

    #[test]
    fn sperre_blockiert_zweiten_schreiber() {
        let (_t, repo, daten) = temp_repo();
        let id = "sess_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let wt = GitWorktree::anlegen(&daten, id, &repo, None, "run_lock").unwrap();
        let wache = wt.sperren().unwrap();
        // fork/dup haelt dieselbe offene Dateibeschreibung wie die Wache.
        let geerbter_fd = wache.datei.try_clone().unwrap();
        assert!(matches!(wt.sperren(), Err(GitWorktreeFehler::Gesperrt)));
        assert!(matches!(
            wt.mergen(false, false),
            Err(GitWorktreeFehler::Gesperrt)
        ));
        assert!(matches!(
            GitWorktree::anlegen(&daten, "../evil", &repo, None, "run_x"),
            Err(GitWorktreeFehler::Ungueltig(_))
        ));
        drop(wache);
        assert!(wt.sperren().is_ok());
        drop(geerbter_fd);
    }
}
