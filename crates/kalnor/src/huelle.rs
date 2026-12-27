//! Projektion und Huelle fuer claude und codex (R20).
//!
//! Beide Backends laufen in einer bwrap-Huelle. Das Projekt ist dort als
//! Overlay-Arbeitskopie eingehaengt (wie beim Werkzeug-Kind des Provider-Pfads),
//! Home ist verdeckt, sichtbar sind nur die noetigen CLI-Pfade. Datenordner,
//! Konfiguration, Registry/secrets, `.ssh` und `.gnupg` sind nie sichtbar.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use kalnor_protocol::RunId;
use kalnor_runner::{ClaudeProfil, GatewayEintrag, Huelle, claude_args};
use kalnor_sandbox::LeseSandbox;
use kalnor_workcopy::{Arbeitskopie, ArbeitskopieFehler, SperrWache, session_id_gueltig};

use crate::codex::{BWRAP, huelle_bauen, huelle_quellen_pruefen, verbotene_pfade};
use crate::fehler::Fehler;
use crate::git_worktree::{BWRAP_COMMON_DIR, GitWorktree, WorktreeSperre, erkenne_git_repo};
use crate::kette::freigabe::EingeloesteFreigabe;
use crate::zugriff::Stufe;

/// Zusaetzliche, nur lesend eingeblendete Pfade (absolut, durch `:` getrennt).
/// Sie durchlaufen dieselbe Pruefung gegen geschuetzte Pfade wie alle Bindquellen.
/// Gedacht fuer Tests (Hilfsbinaries); wirkt nur in Debug-Builds, im Release-Build ignoriert.
pub const EXTRA_LESEN_ENV: &str = "KALNOR_HULL_RO";

/// Hoechstzahl zusaetzlicher Leseordner pro Lauf.
pub const MAX_LESE_ORDNER: usize = 8;

/// Hoechstzahl direkter Unterordner-Masken pro nicht-rekursivem Leseordner.
pub const MAX_UNTERORDNER_MASKEN: usize = 256;

/// Ein validierter, nur lesend eingebundener Zusatzordner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeseOrdner {
    /// Kanonischer absoluter Pfad auf dem Host.
    pub pfad: PathBuf,
    /// `true`: inkl. Unterordner; `false`: direkte Unterordner werden in der Huelle maskiert.
    pub rekursiv: bool,
}

/// Validiert zusaetzliche Leseordner (Limit, Form, Existenz, echt unter `home`, nicht geschuetzt)
/// und dedupliziert nach kanonischem Pfad (`rekursiv |= neu`).
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurueck bei zu vielen Ordnern, ungueltigem/fehlendem Pfad,
/// Pfad ausserhalb von `home` oder Ueberschneidung mit geschuetzten Pfaden bzw. `daten`.
pub fn lese_ordner_validieren(
    eintraege: &[(PathBuf, bool)],
    home: &Path,
    daten: &Path,
) -> Result<Vec<LeseOrdner>, Fehler> {
    if eintraege.len() > MAX_LESE_ORDNER {
        return Err(Fehler::Bedienung(format!(
            "run: at most {MAX_LESE_ORDNER} read-only folders allowed"
        )));
    }
    if eintraege.is_empty() {
        return Ok(Vec::new());
    }
    let home_kanon = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let mut geschuetzt = crate::konfig::geschuetzte_pfade()?;
    let daten_kanon = std::fs::canonicalize(daten).unwrap_or_else(|_| daten.to_path_buf());
    if !geschuetzt.iter().any(|(_, p)| p == &daten_kanon) {
        geschuetzt.push(("data directory".to_owned(), daten_kanon));
    }

    let mut quellen: Vec<(String, PathBuf)> = Vec::with_capacity(eintraege.len());
    let mut ergebnis: Vec<LeseOrdner> = Vec::new();
    for (roh, rekursiv) in eintraege {
        let text = roh.to_string_lossy();
        if text.is_empty() || text.contains('\0') {
            return Err(Fehler::Bedienung(
                "run: invalid read-only folder path".to_owned(),
            ));
        }
        if roh
            .components()
            .any(|k| matches!(k, std::path::Component::ParentDir))
        {
            return Err(Fehler::Bedienung(format!(
                "run: read-only folder must not contain '..': {}",
                roh.display()
            )));
        }
        let kanonisch = std::fs::canonicalize(roh).map_err(|_| {
            Fehler::Bedienung(format!(
                "run: read-only folder does not exist or is not readable: {}",
                roh.display()
            ))
        })?;
        if !kanonisch.is_dir() {
            return Err(Fehler::Bedienung(format!(
                "run: read-only path is not a directory: {}",
                roh.display()
            )));
        }
        if kanonisch == Path::new("/")
            || kanonisch == home_kanon
            || !kanonisch.starts_with(&home_kanon)
        {
            return Err(Fehler::Bedienung(format!(
                "run: read-only folder must be inside home directory: {}",
                roh.display()
            )));
        }
        quellen.push(("read-only extra folder".to_owned(), kanonisch.clone()));
        if let Some(vorhanden) = ergebnis.iter_mut().find(|o| o.pfad == kanonisch) {
            vorhanden.rekursiv |= *rekursiv;
        } else {
            ergebnis.push(LeseOrdner {
                pfad: kanonisch,
                rekursiv: *rekursiv,
            });
        }
    }
    crate::konfig::bindquellen_pruefen(&quellen, &geschuetzt, true, "read-only extra folder")?;
    Ok(ergebnis)
}

/// Liefert alle direkten Unterordner von `ordner` (ohne Symlinks zu folgen), die in der Sandbox
/// ausgeblendet werden muessen, damit ein nicht-rekursiver Leseordner keine Unterordner zeigt.
/// Maskiert niemals `cwd` oder einen Vorfahren von `cwd`.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurueck bei Lesefehler oder mehr als [`MAX_UNTERORDNER_MASKEN`]
/// direkten Unterordnern.
pub fn unterordner_masken(ordner: &Path, cwd: &Path) -> Result<Vec<PathBuf>, Fehler> {
    let cwd_kanon = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut masken = Vec::new();
    let eintraege = std::fs::read_dir(ordner).map_err(|f| {
        Fehler::Bedienung(format!(
            "run: read-only folder not readable ({}): {f}",
            ordner.display()
        ))
    })?;
    for eintrag in eintraege {
        let eintrag = eintrag.map_err(|f| {
            Fehler::Bedienung(format!(
                "run: read-only folder entry not readable ({}): {f}",
                ordner.display()
            ))
        })?;
        let typ = eintrag.file_type().map_err(Fehler::Io)?;
        if !typ.is_dir() {
            continue;
        }
        let pfad = eintrag.path();
        if cwd_kanon.starts_with(&pfad) {
            continue;
        }
        masken.push(pfad);
        if masken.len() > MAX_UNTERORDNER_MASKEN {
            return Err(Fehler::Bedienung(format!(
                "run: read-only folder has more than {MAX_UNTERORDNER_MASKEN} direct subfolders ({}); enable recursive mode or pick a narrower folder",
                ordner.display()
            )));
        }
    }
    masken.sort();
    Ok(masken)
}

/// Bindet validierte Zusatzordner nur lesend in `sandbox` ein und gibt alle berechneten
/// Unterordner-Masken fuer nicht-rekursive Ordner zurueck.
///
/// # Errors
///
/// Gibt [`Fehler`] zurueck, wenn die Unterordner-Masken eines nicht-rekursiven Ordners
/// nicht ermittelt werden koennen oder das Limit ueberschritten wird.
pub fn lese_ordner_anwenden(
    sandbox: &mut LeseSandbox,
    ordner: &[LeseOrdner],
    cwd: &Path,
) -> Result<Vec<PathBuf>, Fehler> {
    let cwd_kanon = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut alle_masken = Vec::new();
    for eintrag in ordner {
        if eintrag.pfad != cwd_kanon
            && !eintrag.pfad.starts_with(&cwd_kanon)
            && !sandbox.nur_lesen.contains(&eintrag.pfad)
        {
            sandbox.nur_lesen.push(eintrag.pfad.clone());
        }
        if !eintrag.rekursiv {
            for maske in unterordner_masken(&eintrag.pfad, &cwd_kanon)? {
                if !sandbox.ausblenden.contains(&maske) {
                    sandbox.ausblenden.push(maske.clone());
                }
                if !alle_masken.contains(&maske) {
                    alle_masken.push(maske);
                }
            }
        }
    }
    Ok(alle_masken)
}

enum ProjektionZiel {
    Keine,
    Overlay(Arbeitskopie),
    GitWorktree(GitWorktree),
}

/// Die Projektion eines Laufs: Arbeitskopie (Overlay) oder Git-Worktree samt Sperre.
pub struct Projektion {
    ziel: ProjektionZiel,
    _sperre: Option<SperrWache>,
    _wt_sperre: Option<WorktreeSperre>,
    stufe: Stufe,
    /// Dieser Lauf hat die Projektion angelegt.
    neu: bool,
    /// Der Schluessel ist noch nicht die echte Session-ID.
    vorlaeufig: bool,
    /// Sitzungsablage von codex (ein Ordner je Unterhaltung).
    codex_ablage: Option<CodexAblage>,
}

/// Ablage der codex-Sitzungen einer Unterhaltung: `KALNOR_DATA/codex-sessions/<Session>`,
/// in der Huelle `CODEX_HOME/sessions`. Codex sieht nur den eigenen Verlauf.
struct CodexAblage {
    wurzel: PathBuf,
    pfad: PathBuf,
    vorlaeufig: bool,
}

impl Projektion {
    /// Bereitet die Arbeitskopie vor. `write` und `exec` oeffnen bzw. legen sie
    /// an und sperren sie fuer die Dauer des Laufs; `none` und `read` sehen eine
    /// vorhandene Arbeitskopie nur lesend, ohne sie bleibt das Projekt lesend
    /// gebunden. Eine Wiederaufnahme (`resume`) nutzt die Arbeitskopie der
    /// Sitzung; ein neuer Lauf legt sie unter einem vorlaeufigen Namen an und
    /// benennt sie nach dem Lauf auf die Session-ID um ([`Self::abschliessen`]).
    ///
    /// Mit einer eingeloesten Schrittfreigabe gehoert die Arbeitskopie der Kette
    /// (`wc_`): sie wird geoeffnet, bei `write`/`exec` auch angelegt, und nie
    /// umbenannt. Ohne Freigabe oeffnet kein Lauf eine `wc_`-Arbeitskopie:
    /// `resume` kennt nur Session-IDs.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn eine Session-ID ungültig ist oder die Arbeitskopie
    /// bzw. der Worktree nicht geöffnet, angelegt oder gesperrt werden kann.
    pub fn vorbereiten(
        daten_wurzel: &Path,
        stufe: Stufe,
        resume: Option<&str>,
        cwd: &Path,
        run_id: &RunId,
        freigabe: Option<&EingeloesteFreigabe>,
    ) -> Result<Projektion, Fehler> {
        Self::vorbereiten_mit_modus(
            daten_wurzel,
            stufe,
            resume,
            cwd,
            run_id,
            freigabe,
            false,
            None,
            None,
            None,
        )
    }

    /// Bereitet die Projektion mit optionalem Git-Worktree-Modus (`nutze_git_worktree`) vor.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn eine Session-ID ungültig ist oder Worktree bzw.
    /// Arbeitskopie nicht geöffnet, angelegt oder gesperrt werden können.
    #[allow(clippy::too_many_arguments)]
    pub fn vorbereiten_mit_modus(
        daten_wurzel: &Path,
        stufe: Stufe,
        resume: Option<&str>,
        cwd: &Path,
        run_id: &RunId,
        freigabe: Option<&EingeloesteFreigabe>,
        nutze_git_worktree: bool,
        worktree_branch: Option<&str>,
        vorhandener_worktree_id: Option<&str>,
        vorhandene_ak_id: Option<&str>,
    ) -> Result<Projektion, Fehler> {
        let resume = resume.filter(|s| !s.is_empty());
        let vorhandene_ak_id = vorhandene_ak_id.filter(|s| session_id_gueltig(s));
        if stufe == Stufe::Kein {
            // Kein Projekt in der Huelle: leeres Arbeitsverzeichnis, keine Arbeitskopie.
            return Ok(Projektion::leer(stufe));
        }
        if let Some(freigabe) = freigabe {
            return Self::fuer_kette(daten_wurzel, stufe, cwd, freigabe);
        }
        if let Some(session) = resume
            && !session_id_gueltig(session)
        {
            if stufe.schreibt() {
                return Err(Fehler::Bedienung(format!(
                    "run: session ID {session} is invalid for a workcopy"
                )));
            }
            return Ok(Projektion::leer(stufe));
        }
        if let Some(wt) = Self::versuche_git_worktree(
            daten_wurzel,
            stufe,
            resume,
            cwd,
            run_id,
            nutze_git_worktree,
            worktree_branch,
            vorhandener_worktree_id,
            vorhandene_ak_id,
        )? {
            return Ok(wt);
        }

        let (ak, neu, vorlaeufig) =
            Self::overlay_vorbereiten(daten_wurzel, stufe, resume, cwd, run_id, vorhandene_ak_id)?;
        // Schreiber exklusiv, Leser gemeinsam: kein Leser sieht einen halb uebernommenen Stand.
        let sperre = match (&ak, stufe.schreibt()) {
            (Some(ak), true) => Some(ak.sperren()?),
            (Some(ak), false) => Some(ak.sperren_gemeinsam()?),
            _ => None,
        };
        Ok(Projektion {
            ziel: ak.map_or(ProjektionZiel::Keine, ProjektionZiel::Overlay),
            _sperre: sperre,
            _wt_sperre: None,
            stufe,
            neu,
            vorlaeufig,
            codex_ablage: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn versuche_git_worktree(
        daten_wurzel: &Path,
        stufe: Stufe,
        resume: Option<&str>,
        cwd: &Path,
        run_id: &RunId,
        nutze_git_worktree: bool,
        worktree_branch: Option<&str>,
        vorhandener_worktree_id: Option<&str>,
        vorhandene_ak_id: Option<&str>,
    ) -> Result<Option<Projektion>, Fehler> {
        if let Some(wt_id) = resume.or(vorhandener_worktree_id.filter(|s| !s.is_empty())) {
            match GitWorktree::oeffnen(daten_wurzel, wt_id, Some(cwd)) {
                Ok(wt) => {
                    let wt_sperre = if stufe.schreibt() {
                        Some(wt.sperren()?)
                    } else {
                        Some(wt.sperren_gemeinsam()?)
                    };
                    return Ok(Some(Projektion {
                        ziel: ProjektionZiel::GitWorktree(wt),
                        _sperre: None,
                        _wt_sperre: wt_sperre,
                        stufe,
                        neu: false,
                        vorlaeufig: false,
                        codex_ablage: None,
                    }));
                }
                Err(crate::git_worktree::GitWorktreeFehler::Fehlt(_)) => {}
                Err(fehler) => return Err(fehler.into()),
            }
        }

        let overlay_existiert = resume
            .or(vorhandene_ak_id)
            .is_some_and(|id| Arbeitskopie::oeffnen(daten_wurzel, id, cwd).is_ok());
        if nutze_git_worktree
            && stufe.schreibt()
            && !overlay_existiert
            && erkenne_git_repo(cwd).is_some()
        {
            let (id, vorlaeufig) = match resume {
                Some(session) => (session.to_owned(), false),
                None => {
                    let hex = run_id.as_str().trim_start_matches("run_");
                    (format!("sess_{hex}"), true)
                }
            };
            let wt =
                GitWorktree::anlegen(daten_wurzel, &id, cwd, worktree_branch, run_id.as_str())?;
            let wt_sperre = Some(wt.sperren()?);
            return Ok(Some(Projektion {
                ziel: ProjektionZiel::GitWorktree(wt),
                _sperre: None,
                _wt_sperre: wt_sperre,
                stufe,
                neu: true,
                vorlaeufig,
                codex_ablage: None,
            }));
        }
        Ok(None)
    }

    fn overlay_vorbereiten(
        daten_wurzel: &Path,
        stufe: Stufe,
        resume: Option<&str>,
        cwd: &Path,
        run_id: &RunId,
        vorhandene_ak_id: Option<&str>,
    ) -> Result<(Option<Arbeitskopie>, bool, bool), Fehler> {
        let ergebnis = match (resume, stufe.schreibt()) {
            (Some(session), schreibt) => match Arbeitskopie::oeffnen(daten_wurzel, session, cwd) {
                Ok(ak) => (Some(ak), false, false),
                Err(ArbeitskopieFehler::Fehlt(_)) => {
                    if let Some(ak_id) = vorhandene_ak_id
                        && let Ok(ak) = Arbeitskopie::oeffnen(daten_wurzel, ak_id, cwd)
                    {
                        (Some(ak), false, false)
                    } else if schreibt {
                        (
                            Some(Arbeitskopie::anlegen(daten_wurzel, session, cwd)?),
                            true,
                            false,
                        )
                    } else {
                        (None, false, false)
                    }
                }
                Err(fehler) => return Err(fehler.into()),
            },
            (None, schreibt) => {
                if let Some(ak_id) = vorhandene_ak_id
                    && let Ok(ak) = Arbeitskopie::oeffnen(daten_wurzel, ak_id, cwd)
                {
                    (Some(ak), false, false)
                } else if schreibt {
                    let hex = run_id.as_str().trim_start_matches("run_");
                    let vorlaeufig = format!("sess_{hex}");
                    (
                        Some(Arbeitskopie::anlegen(daten_wurzel, &vorlaeufig, cwd)?),
                        true,
                        true,
                    )
                } else {
                    (None, false, false)
                }
            }
        };
        Ok(ergebnis)
    }

    /// Projektion eines Kettenschritts: die Arbeitskopie der Freigabe.
    fn fuer_kette(
        daten_wurzel: &Path,
        stufe: Stufe,
        cwd: &Path,
        freigabe: &EingeloesteFreigabe,
    ) -> Result<Projektion, Fehler> {
        let wc = freigabe.workcopy_id();
        let schreibt = stufe.schreibt();
        let (ak, neu) = match Arbeitskopie::oeffnen(daten_wurzel, wc, cwd) {
            Ok(ak) => (Some(ak), false),
            Err(ArbeitskopieFehler::Fehlt(_)) if schreibt => {
                (Some(Arbeitskopie::anlegen(daten_wurzel, wc, cwd)?), true)
            }
            Err(ArbeitskopieFehler::Fehlt(_)) => (None, false),
            Err(fehler) => return Err(fehler.into()),
        };
        let sperre = match (&ak, schreibt) {
            (Some(ak), true) => Some(ak.sperren()?),
            (Some(ak), false) => Some(ak.sperren_gemeinsam()?),
            _ => None,
        };
        Ok(Projektion {
            ziel: ak.map_or(ProjektionZiel::Keine, ProjektionZiel::Overlay),
            _sperre: sperre,
            _wt_sperre: None,
            stufe,
            neu,
            // Ketten-Arbeitskopien behalten ihre ID: nie umbenennen.
            vorlaeufig: false,
            codex_ablage: None,
        })
    }

    fn leer(stufe: Stufe) -> Projektion {
        Projektion {
            ziel: ProjektionZiel::Keine,
            _sperre: None,
            _wt_sperre: None,
            stufe,
            neu: false,
            vorlaeufig: false,
            codex_ablage: None,
        }
    }

    /// Bestimmt die Sitzungsablage von codex fuer diese Unterhaltung (Wiederaufnahme: die
    /// der Sitzung) und liefert ihren Pfad im Host; angelegt wird sie erst von
    /// [`Self::ablage_anlegen`], nachdem alle Pruefungen des Starts bestanden sind. Ein neuer Lauf nutzt einen vorlaeufigen
    /// Namen; [`Self::abschliessen`] benennt ihn auf die Session-ID um.
    ///
    /// # Errors
    ///
    /// Gibt [`Fehler::Bedienung`] zurück, wenn `resume` keine gültige Session-ID ist.
    pub fn codex_ablage(
        &mut self,
        daten_wurzel: &Path,
        resume: Option<&str>,
        run_id: &RunId,
    ) -> Result<PathBuf, Fehler> {
        let wurzel = daten_wurzel.join("codex-sessions");
        let (name, vorlaeufig) = match resume.filter(|s| !s.is_empty()) {
            Some(session) if session_id_gueltig(session) => (session.to_owned(), false),
            Some(session) => {
                return Err(Fehler::Bedienung(format!(
                    "run: session ID {session} is invalid"
                )));
            }
            None => (
                format!("sess_{}", run_id.as_str().trim_start_matches("run_")),
                true,
            ),
        };
        let pfad = wurzel.join(name);
        self.codex_ablage = Some(CodexAblage {
            wurzel,
            pfad: pfad.clone(),
            vorlaeufig,
        });
        Ok(pfad)
    }

    /// Die Arbeitskopie (OverlayFS), falls es eine gibt.
    #[must_use]
    pub fn arbeitskopie(&self) -> Option<&Arbeitskopie> {
        match &self.ziel {
            ProjektionZiel::Overlay(ak) => Some(ak),
            _ => None,
        }
    }

    /// Der Git-Worktree, falls aktiv.
    #[must_use]
    pub fn git_worktree(&self) -> Option<&GitWorktree> {
        match &self.ziel {
            ProjektionZiel::GitWorktree(wt) => Some(wt),
            _ => None,
        }
    }

    /// Konfigurierte Zugriffsstufe der Projektion.
    #[must_use]
    pub fn stufe(&self) -> Stufe {
        self.stufe
    }

    /// Haengt die Projektion in die Sandbox ein: mit Arbeitskopie als Overlay,
    /// mit Git-Worktree als gebundenes Arbeitsverzeichnis samt `.git`-/`.venv`-Binds,
    /// oder sonst `--ro-overlay`.
    pub fn anwenden(&self, sandbox: &mut LeseSandbox) {
        if self.stufe == Stufe::Kein {
            sandbox.arbeitsverzeichnis_leer = true;
            return;
        }
        match &self.ziel {
            ProjektionZiel::Overlay(ak) => {
                sandbox.overlay_oben = Some(ak.oben().to_path_buf());
                sandbox.overlay_arbeit = self.stufe.schreibt().then(|| ak.arbeit().to_path_buf());
            }
            ProjektionZiel::GitWorktree(wt) => {
                let common = wt.common_dir();
                let target_common = Path::new(BWRAP_COMMON_DIR);
                sandbox.arbeitsverzeichnis_quelle = Some(wt.baum().to_path_buf());
                sandbox.arbeitsverzeichnis_schreibbar = self.stufe.schreibt();
                // Always keep `.git` (config, hooks, info, other refs) read-only inside the sandbox.
                sandbox
                    .abbildungen_ro
                    .push((common.to_path_buf(), target_common.to_path_buf()));
                if self.stufe.schreibt() {
                    let mut rw_subpaths = vec![
                        PathBuf::from("worktrees").join(wt.worktree_name()),
                        PathBuf::from("objects"),
                    ];
                    if let Some((prefix, _)) = wt.branch().rsplit_once('/') {
                        rw_subpaths.push(PathBuf::from("refs/heads").join(prefix));
                        rw_subpaths.push(PathBuf::from("logs/refs/heads").join(prefix));
                    } else {
                        rw_subpaths.push(PathBuf::from("refs/heads"));
                        rw_subpaths.push(PathBuf::from("logs/refs/heads"));
                    }
                    for rel in rw_subpaths {
                        let host = common.join(&rel);
                        if host.is_dir() {
                            sandbox.abbildungen.push((host, target_common.join(rel)));
                        }
                    }
                }
                sandbox.arbeitsverzeichnis_ro.push((
                    wt.bwrap_gitfile().to_path_buf(),
                    sandbox.arbeitsverzeichnis.join(".git"),
                ));
                if let Some(venv) = wt.venv_ro_bind()
                    && (self.stufe.schreibt() || wt.baum().join(".venv").is_dir())
                {
                    sandbox
                        .arbeitsverzeichnis_ro
                        .push((venv, sandbox.arbeitsverzeichnis.join(".venv")));
                }
            }
            ProjektionZiel::Keine => sandbox.arbeitsverzeichnis_schreibbar = false,
        }
    }

    /// Legt die Sitzungsablage von codex an (Rechte 0700), erst nach allen Pruefungen des Starts.
    ///
    /// # Errors
    ///
    /// Gibt [`Fehler::Io`] zurück, wenn der Ablageordner nicht angelegt werden kann.
    pub fn ablage_anlegen(&self) -> Result<(), Fehler> {
        use std::os::unix::fs::DirBuilderExt as _;
        if let Some(ablage) = &self.codex_ablage {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&ablage.pfad)
                .map_err(Fehler::Io)?;
        }
        Ok(())
    }

    /// Nach dem Lauf: benennt eine vorlaeufig angelegte Arbeitskopie auf die
    /// Session-ID um. Ohne bekannte Session bleibt sie unter dem vorlaeufigen
    /// Namen (mit Aenderungen) oder wird entfernt (leer). Liefert eine Warnung,
    /// wenn Aenderungen nicht zuordenbar sind.
    pub fn abschliessen(&mut self, session: Option<&str>) -> Option<String> {
        let mut hinweis = self.ablage_abschliessen(session);
        if !self.vorlaeufig {
            return hinweis;
        }
        hinweis = hinweis.or_else(|| self.arbeitskopie_abschliessen(session));
        hinweis
    }

    /// Benennt die vorlaeufige codex-Ablage auf die Session-ID um; ohne Session wird sie
    /// entfernt (ein Verlauf ohne ID ist nicht fortsetzbar).
    fn ablage_abschliessen(&mut self, session: Option<&str>) -> Option<String> {
        let ablage = self.codex_ablage.as_mut()?;
        if !ablage.vorlaeufig || !ablage.pfad.exists() {
            return None;
        }
        let Some(session) = session.filter(|s| session_id_gueltig(s)) else {
            let _ = std::fs::remove_dir_all(&ablage.pfad);
            ablage.vorlaeufig = false;
            return None;
        };
        let ziel = ablage.wurzel.join(session);
        if ziel.exists() {
            return Some(format!(
                "Note: session storage for {session} already exists; history remains under {}",
                ablage.pfad.display()
            ));
        }
        match std::fs::rename(&ablage.pfad, &ziel) {
            Ok(()) => {
                ablage.pfad = ziel;
                ablage.vorlaeufig = false;
                None
            }
            Err(fehler) => Some(format!(
                "Note: could not rename session storage to {session}: {fehler}"
            )),
        }
    }

    fn arbeitskopie_abschliessen(&mut self, session: Option<&str>) -> Option<String> {
        match &mut self.ziel {
            ProjektionZiel::Overlay(ak) => {
                if let Some(session) = session.filter(|s| session_id_gueltig(s)) {
                    return match ak.umbenennen(session) {
                        Ok(()) => {
                            self.vorlaeufig = false;
                            None
                        }
                        Err(fehler) => Some(format!(
                            "Note: could not rename workcopy to session {session}: {fehler}"
                        )),
                    };
                }
                self.abbrechen();
                match &self.ziel {
                    ProjektionZiel::Overlay(ak) => Some(format!(
                        "Note: run reported no session; workcopy remains under {}",
                        ak.wurzel().display()
                    )),
                    _ => None,
                }
            }
            ProjektionZiel::GitWorktree(wt) => {
                if let Some(session) = session.filter(|s| session_id_gueltig(s)) {
                    self._wt_sperre = None;
                    return match wt.umbenennen(session) {
                        Ok(()) => {
                            self.vorlaeufig = false;
                            None
                        }
                        Err(fehler) => Some(format!(
                            "Note: could not rename git worktree to session {session}: {fehler}"
                        )),
                    };
                }
                self.abbrechen();
                match &self.ziel {
                    ProjektionZiel::GitWorktree(wt) => Some(format!(
                        "Note: run reported no session; task branch {} remains under {}",
                        wt.branch(),
                        wt.baum().display()
                    )),
                    _ => None,
                }
            }
            ProjektionZiel::Keine => None,
        }
    }
}

impl Projektion {
    /// Entfernt eine von diesem Lauf neu angelegte Arbeitskopie bzw. einen leeren Git-Worktree
    /// (Start gescheitert, keine Aenderungen).
    pub fn abbrechen(&mut self) {
        self._sperre = None;
        self._wt_sperre = None;
        match &self.ziel {
            ProjektionZiel::Overlay(ak) => {
                if !self.neu || !ak.aenderungen().is_ok_and(|a| a.eintraege.is_empty()) {
                    return;
                }
                let wurzel = ak.wurzel().to_path_buf();
                let _ = ak.verwerfen();
                let _ = std::fs::remove_dir_all(wurzel);
                self.ziel = ProjektionZiel::Keine;
            }
            ProjektionZiel::GitWorktree(wt) => {
                if !self.neu || !wt.leeren_entfernen().unwrap_or(false) {
                    return;
                }
                self.ziel = ProjektionZiel::Keine;
            }
            ProjektionZiel::Keine => {}
        }
    }
}

impl Drop for Projektion {
    fn drop(&mut self) {
        // Nie abgeschlossen (Start scheiterte): leere Arbeitskopie nicht liegen lassen.
        if self.vorlaeufig {
            self.abbrechen();
        }
        if let Some(ablage) = &self.codex_ablage
            && ablage.vorlaeufig
        {
            let _ = std::fs::remove_dir_all(&ablage.pfad);
        }
    }
}

fn home_verzeichnis() -> Result<PathBuf, Fehler> {
    std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Fehler::Bedienung("run: HOME not set".to_owned()))
}

/// Zusaetzliche Lese-Binds aus [`EXTRA_LESEN_ENV`].
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn ein Eintrag nicht absolut oder nicht
/// kanonisierbar ist.
pub fn extra_lesen() -> Result<Vec<PathBuf>, Fehler> {
    // Nur in Debug-Builds (Entwicklung und Tests); im Release-Build wirkungslos.
    if !cfg!(debug_assertions) {
        return Ok(Vec::new());
    }
    let Some(liste) = std::env::var_os(EXTRA_LESEN_ENV).filter(|w| !w.is_empty()) else {
        return Ok(Vec::new());
    };
    let mut ergebnis = Vec::new();
    for teil in liste.to_string_lossy().split(':').filter(|t| !t.is_empty()) {
        let pfad = PathBuf::from(teil);
        if !pfad.is_absolute() {
            return Err(Fehler::Bedienung(format!(
                "{EXTRA_LESEN_ENV}: path is not absolute: {teil}"
            )));
        }
        // Kanonisch: ohne `..` und ohne Symlinks, damit die Pruefung den echten Ort sieht.
        let kanonisch = std::fs::canonicalize(&pfad).map_err(|fehler| {
            Fehler::Bedienung(format!("{EXTRA_LESEN_ENV}: cannot read {teil}: {fehler}"))
        })?;
        ergebnis.push(kanonisch);
    }
    Ok(ergebnis)
}

/// Blendet Broker-Socket-Ordner und Proxy-Programm ein (nur mit Gateway).
pub fn gateway_einblenden(sandbox: &mut LeseSandbox, gateway: Option<&GatewayEintrag>) {
    if let Some(g) = gateway {
        // Nur der Ordner mit dem Socket des Brokers und der Proxy selbst kommen hinein;
        // Datenordner, Konfiguration, Registry und Geheimnisse bleiben unsichtbar.
        if let Some(ordner) = g.socket.parent() {
            sandbox.lesen_schreiben.push(ordner.to_path_buf());
        }
        if !g.programm.starts_with("/usr") && !sandbox.nur_lesen.contains(&g.programm) {
            sandbox.nur_lesen.push(g.programm.clone());
        }
    }
}

/// Ablage der claude-Sitzungen (`~/.claude/projects` in der Huelle): ein eigener
/// Ordner je Projekt im Datenordner (Schluessel: SHA-256 des kanonischen Pfads, damit
/// `/work/a-b` und `/work/a/b` nie kollidieren), nie der echte `~/.claude/projects`
/// (dort liegen die Verlaeufe der interaktiven Sitzungen des Nutzers).
///
/// # Errors
///
/// Gibt [`Fehler::Io`] zurück, wenn der Sitzungsordner nicht angelegt werden kann.
pub fn claude_sitzungsablage(daten_wurzel: &Path, cwd: &Path) -> Result<PathBuf, Fehler> {
    use sha2::{Digest as _, Sha256};
    use std::os::unix::fs::DirBuilderExt as _;
    let kanonisch = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let schluessel: String = Sha256::digest(kanonisch.as_os_str().as_encoded_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let ordner = daten_wurzel.join("claude-sessions").join(schluessel);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&ordner)
        .map_err(Fehler::Io)?;
    Ok(ordner)
}

/// Die Sandbox von claude ohne Projektion: Binary (lesend), Login
/// (`.credentials.json`, nur lesend durchgereicht) und die Sitzungsablage als
/// `~/.claude/projects`; Home ist verdeckt, das Netz offen (API der CLI).
#[must_use]
pub fn claude_sandbox(
    home: &Path,
    cwd: &Path,
    programm: &Path,
    ablage: &Path,
    verboten: Vec<PathBuf>,
) -> LeseSandbox {
    let mut nur_lesen = Vec::new();
    if !programm.starts_with("/usr") {
        nur_lesen.push(programm.to_path_buf());
    }
    // Login: nur lesend durchgereicht (`--ro-bind`), nie gelesen. Ohne die Datei
    // (anderer Speicherort) scheitert der Start der CLI mit ihrer eigenen Meldung.
    let login = home.join(".claude").join(".credentials.json");
    if login.is_file() {
        nur_lesen.push(login);
    }
    LeseSandbox {
        home: home.to_path_buf(),
        arbeitsverzeichnis: cwd.to_path_buf(),
        arbeitsverzeichnis_schreibbar: false,
        nur_lesen,
        lesen_schreiben: Vec::new(),
        verboten,
        // Die CLI braucht das Netz fuer ihre API; Befehle (Bash) laufen in
        // claudes eigener Befehls-Sandbox ohne Netz.
        netz: true,
        overlay_oben: None,
        overlay_arbeit: None,
        etc_schmal: false,
        arbeitsverzeichnis_leer: false,
        toolchain: Vec::new(),
        abbildungen: vec![(ablage.to_path_buf(), home.join(".claude").join("projects"))],
        abbildungen_ro: Vec::new(),
        arbeitsverzeichnis_quelle: None,
        arbeitsverzeichnis_ro: Vec::new(),
        ausblenden: Vec::new(),
    }
}

/// Host-side paths required to enforce `--unshare-net` via the in-sandbox TCP-to-UDS egress bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressBridgeSpec {
    /// Host Unix domain socket where the parent [`kalnor_sandbox::EgressProxy`] listens.
    pub host_socket: PathBuf,
    /// Path to the `kalnor` executable mounted read-only at
    /// [`kalnor_sandbox::EGRESS_BRIDGE_ZIEL`].
    pub bridge_exe: PathBuf,
}

/// Disables `--share-net` and bind-mounts the egress proxy socket and bridge executable read-only
/// into the sandbox when `bridge` is `Some`.
pub fn egress_bridge_anwenden(sandbox: &mut LeseSandbox, bridge: Option<&EgressBridgeSpec>) {
    if let Some(spec) = bridge {
        sandbox.netz = false;
        sandbox.abbildungen_ro.push((
            spec.host_socket.clone(),
            PathBuf::from(kalnor_sandbox::EGRESS_SOCKET_ZIEL),
        ));
        sandbox.abbildungen_ro.push((
            spec.bridge_exe.clone(),
            PathBuf::from(kalnor_sandbox::EGRESS_BRIDGE_ZIEL),
        ));
    }
}

/// Builds the sandbox [`Huelle`], wrapping `programm` with the in-sandbox egress bridge when
/// `bridge` is `Some`.
///
/// # Errors
/// Returns [`Fehler`] if `bwrap` arguments cannot be constructed from `sandbox`.
pub fn huelle_bauen_mit_egress(
    sandbox: &LeseSandbox,
    programm: &Path,
    argumente: &[OsString],
    bridge: Option<&EgressBridgeSpec>,
) -> Result<Huelle, Fehler> {
    if bridge.is_some() {
        let mut wrapped = Vec::with_capacity(argumente.len() + 4);
        wrapped.push(OsString::from(kalnor_sandbox::EGRESS_BRIDGE_MARKER));
        wrapped.push(OsString::from(kalnor_sandbox::EGRESS_SOCKET_ZIEL));
        wrapped.push(OsString::from("--"));
        wrapped.push(programm.as_os_str().to_os_string());
        wrapped.extend_from_slice(argumente);
        huelle_bauen(
            sandbox,
            Path::new(kalnor_sandbox::EGRESS_BRIDGE_ZIEL),
            &wrapped,
        )
    } else {
        huelle_bauen(sandbox, programm, argumente)
    }
}

/// Baut die Huelle fuer claude: [`claude_sandbox`], Projekt als Projektion,
/// gepruefte Bindquellen.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn `bwrap` oder `HOME` fehlt, geschützte Pfade verletzt
/// werden oder die Hülle nicht gebaut werden kann.
#[allow(clippy::too_many_arguments)]
pub fn claude_huelle(
    profil: &ClaudeProfil,
    prompt: &str,
    cwd: &Path,
    programm: &Path,
    projektion: &Projektion,
    daten_wurzel: &Path,
    egress_bridge: Option<&EgressBridgeSpec>,
    lese_ordner: &[LeseOrdner],
) -> Result<Huelle, Fehler> {
    if !Path::new(BWRAP).is_file() {
        return Err(Fehler::Bedienung(format!(
            "run: claude runs inside a sandbox and requires {BWRAP}, which is missing"
        )));
    }
    let home = home_verzeichnis()?;
    let verboten = verbotene_pfade(
        &crate::konfig::daten_verzeichnis()?,
        std::env::var_os("KALNOR_READ_FORBIDDEN").as_deref(),
    )?;
    let ablage = claude_sitzungsablage(daten_wurzel, cwd)?;
    let mut sandbox = claude_sandbox(&home, cwd, programm, &ablage, verboten);
    sandbox.nur_lesen.extend(extra_lesen()?);
    if projektion.stufe() == Stufe::Ausfuehren {
        sandbox.toolchain = crate::konfig::toolchain_pfade()?;
    }
    gateway_einblenden(&mut sandbox, profil.gateway.as_ref());
    projektion.anwenden(&mut sandbox);
    egress_bridge_anwenden(&mut sandbox, egress_bridge);
    lese_ordner_anwenden(&mut sandbox, lese_ordner, cwd)?;
    huelle_quellen_pruefen(&mut sandbox)?;
    let argumente = claude_args(profil, prompt)?;
    huelle_bauen_mit_egress(&sandbox, programm, &argumente, egress_bridge)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sandbox() -> LeseSandbox {
        LeseSandbox {
            home: "/h".into(),
            arbeitsverzeichnis: "/p".into(),
            arbeitsverzeichnis_schreibbar: true,
            nur_lesen: vec![],
            lesen_schreiben: vec![],
            verboten: vec![],
            netz: true,
            overlay_oben: None,
            overlay_arbeit: None,
            etc_schmal: false,
            arbeitsverzeichnis_leer: false,
            toolchain: vec![],
            abbildungen: vec![],
            abbildungen_ro: vec![],
            arbeitsverzeichnis_quelle: None,
            arbeitsverzeichnis_ro: vec![],
            ausblenden: vec![],
        }
    }

    #[test]
    fn egress_bridge_disables_share_net_and_wraps_target() {
        let mut s = sandbox();
        assert!(s.netz);
        let spec = EgressBridgeSpec {
            host_socket: PathBuf::from("/run/user/1000/kalnor/egress.sock"),
            bridge_exe: PathBuf::from("/usr/local/bin/kalnor"),
        };
        egress_bridge_anwenden(&mut s, Some(&spec));
        assert!(!s.netz);
        let h = huelle_bauen_mit_egress(
            &s,
            Path::new("/usr/bin/claude"),
            &[OsString::from("--version")],
            Some(&spec),
        )
        .unwrap();
        let args: Vec<String> = h
            .argumente
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!args.contains(&"--share-net".to_owned()), "{args:?}");
        assert!(
            args.contains(&kalnor_sandbox::EGRESS_SOCKET_ZIEL.to_owned()),
            "{args:?}"
        );
        assert!(
            args.contains(&kalnor_sandbox::EGRESS_BRIDGE_ZIEL.to_owned()),
            "{args:?}"
        );
        let sep = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(
            &args[sep + 1..],
            &[
                kalnor_sandbox::EGRESS_BRIDGE_ZIEL,
                kalnor_sandbox::EGRESS_BRIDGE_MARKER,
                kalnor_sandbox::EGRESS_SOCKET_ZIEL,
                "--",
                "/usr/bin/claude",
                "--version"
            ]
        );
    }

    #[test]
    fn projektion_haengt_overlay_je_stufe_ein() {
        let ort = tempfile::tempdir().unwrap();
        let basis = ort.path().join("p");
        std::fs::create_dir_all(&basis).unwrap();
        let run = RunId::neu().unwrap();
        // none/read ohne Arbeitskopie: nur lesend gebunden.
        let p =
            Projektion::vorbereiten(ort.path(), Stufe::Lesen, None, &basis, &run, None).unwrap();
        let mut sb = sandbox();
        p.anwenden(&mut sb);
        assert!(sb.overlay_oben.is_none() && !sb.arbeitsverzeichnis_schreibbar);
        // write: beschreibbares Overlay.
        let mut p = Projektion::vorbereiten(ort.path(), Stufe::Schreiben, None, &basis, &run, None)
            .unwrap();
        let mut sb = sandbox();
        p.anwenden(&mut sb);
        assert!(sb.overlay_oben.is_some() && sb.overlay_arbeit.is_some());
        // Umbenennen auf die Session-ID; danach ist sie ueber die ID zu finden, read sieht sie ro.
        let session = "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7b";
        assert_eq!(p.abschliessen(Some(session)), None);
        drop(p);
        let p =
            Projektion::vorbereiten(ort.path(), Stufe::Lesen, Some(session), &basis, &run, None)
                .unwrap();
        let mut sb = sandbox();
        p.anwenden(&mut sb);
        assert!(sb.overlay_oben.is_some() && sb.overlay_arbeit.is_none());
    }

    #[test]
    fn ungueltige_session_fuer_write_ist_fehler_fuer_read_ohne_arbeitskopie() {
        let ort = tempfile::tempdir().unwrap();
        let run = RunId::neu().unwrap();
        assert!(
            Projektion::vorbereiten(
                ort.path(),
                Stufe::Schreiben,
                Some("../x"),
                ort.path(),
                &run,
                None
            )
            .is_err()
        );
        let p = Projektion::vorbereiten(
            ort.path(),
            Stufe::Lesen,
            Some("../x"),
            ort.path(),
            &run,
            None,
        )
        .unwrap();
        assert!(p.arbeitskopie().is_none());
    }

    #[test]
    fn leere_neue_arbeitskopie_ohne_session_wird_entfernt() {
        let ort = tempfile::tempdir().unwrap();
        let basis = ort.path().join("p");
        std::fs::create_dir_all(&basis).unwrap();
        let run = RunId::neu().unwrap();
        let mut p = Projektion::vorbereiten(ort.path(), Stufe::Schreiben, None, &basis, &run, None)
            .unwrap();
        let wurzel = p.arbeitskopie().unwrap().wurzel().to_path_buf();
        assert!(wurzel.exists());
        assert_eq!(p.abschliessen(None), None);
        assert!(!wurzel.exists());
    }

    #[test]
    fn projektion_mit_git_worktree_bindet_baum_gitfile_und_common_dir() {
        let ort = tempfile::tempdir().unwrap();
        let daten = ort.path().join("daten");
        let basis = std::fs::canonicalize(ort.path()).unwrap().join("repo");
        std::fs::create_dir_all(&daten).unwrap();
        std::fs::create_dir_all(&basis).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&basis)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{:?}", out);
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "t@example.com"]);
        std::fs::write(basis.join("a.txt"), "1\n").unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-m", "init"]);

        let run = RunId::neu().unwrap();
        let mut p = Projektion::vorbereiten_mit_modus(
            &daten,
            Stufe::Ausfuehren,
            None,
            &basis,
            &run,
            None,
            true,
            Some("kalnor/proj-test"),
            None,
            None,
        )
        .unwrap();
        assert!(p.arbeitskopie().is_none());
        let wt = p.git_worktree().expect("GitWorktree erwartet");
        assert_eq!(wt.branch(), "kalnor/proj-test");

        let mut sb = sandbox();
        sb.arbeitsverzeichnis = basis.clone();
        p.anwenden(&mut sb);
        assert!(sb.arbeitsverzeichnis_schreibbar);
        assert_eq!(sb.arbeitsverzeichnis_quelle.as_deref(), Some(wt.baum()));
        assert!(
            sb.abbildungen_ro
                .iter()
                .any(|(_, z)| z == Path::new(BWRAP_COMMON_DIR)),
            "common_dir must always be mounted read-only"
        );
        assert!(
            !sb.abbildungen
                .iter()
                .any(|(_, z)| z == Path::new(BWRAP_COMMON_DIR)
                    || z.ends_with("config")
                    || z.ends_with("hooks")),
            "common_dir, config, and hooks must never be writable"
        );
        assert!(sb.abbildungen.iter().any(|(_, z)| {
            *z == Path::new(BWRAP_COMMON_DIR)
                .join("worktrees")
                .join(wt.worktree_name())
        }));
        assert!(
            sb.abbildungen
                .iter()
                .any(|(_, z)| *z == Path::new(BWRAP_COMMON_DIR).join("objects"))
        );
        assert!(
            sb.abbildungen
                .iter()
                .any(|(_, z)| *z == Path::new(BWRAP_COMMON_DIR).join("refs/heads/kalnor"))
        );
        assert!(
            sb.arbeitsverzeichnis_ro
                .iter()
                .any(|(_, z)| z == &basis.join(".git"))
        );

        let session = "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7b";
        assert_eq!(p.abschliessen(Some(session)), None);
        drop(p);

        // Wiederaufnahme im Lesemodus nutzt denselben Worktree schreibgeschuetzt.
        let p_ro = Projektion::vorbereiten_mit_modus(
            &daten,
            Stufe::Lesen,
            Some(session),
            &basis,
            &run,
            None,
            false,
            None,
            None,
            None,
        )
        .unwrap();
        let mut sb_ro = sandbox();
        sb_ro.arbeitsverzeichnis = basis.clone();
        p_ro.anwenden(&mut sb_ro);
        assert!(!sb_ro.arbeitsverzeichnis_schreibbar);
        assert!(
            sb_ro
                .abbildungen_ro
                .iter()
                .any(|(_, z)| z == Path::new(BWRAP_COMMON_DIR))
        );
    }

    #[test]
    fn vorhandene_arbeitskopie_wird_bei_wechsel_weiterverwendet() {
        let dir = tempfile::tempdir().unwrap();
        let daten = dir.path().join("daten");
        let basis = dir.path().join("projekt");
        std::fs::create_dir_all(&daten).unwrap();
        std::fs::create_dir_all(&basis).unwrap();

        let alt_session = "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7b";
        let ak = Arbeitskopie::anlegen(&daten, alt_session, &basis).unwrap();
        std::fs::write(ak.oben().join("merk.txt"), "da\n").unwrap();
        drop(ak);

        // 1. Folge ohne --resume (Backend-Wechsel): nutzt bestehende AK, legt keine neue an.
        let run1 = RunId::neu().unwrap();
        let mut p1 = Projektion::vorbereiten_mit_modus(
            &daten,
            Stufe::Ausfuehren,
            None,
            &basis,
            &run1,
            None,
            false,
            None,
            None,
            Some(alt_session),
        )
        .unwrap();
        let ak1 = p1.arbeitskopie().expect("Overlay-Arbeitskopie erwartet");
        assert!(ak1.oben().join("merk.txt").exists());
        assert_eq!(
            p1.abschliessen(Some("01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7c")),
            None
        );
        drop(p1);
        assert!(
            Arbeitskopie::oeffnen(&daten, alt_session, &basis).is_ok(),
            "bestehende Arbeitskopie darf nicht umbenannt werden"
        );

        // 2. Folge mit neuer --resume-Session ohne eigene AK: nutzt ebenfalls vorhandene_ak_id.
        let run2 = RunId::neu().unwrap();
        let neue_session = "01a1d1ce-dfc3-7eb0-bbcb-3247cc07bc7d";
        let p2 = Projektion::vorbereiten_mit_modus(
            &daten,
            Stufe::Ausfuehren,
            Some(neue_session),
            &basis,
            &run2,
            None,
            false,
            None,
            None,
            Some(alt_session),
        )
        .unwrap();
        assert!(p2.arbeitskopie().unwrap().oben().join("merk.txt").exists());
        assert!(Arbeitskopie::oeffnen(&daten, neue_session, &basis).is_err());
    }

    #[test]
    fn lese_ordner_validierung_und_bwrap_maskierung() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let daten = tmp.path().join("daten");
        let work = home.join("work");
        let extra = home.join("ref");
        let sub = extra.join("sub");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&daten).unwrap();
        std::fs::write(extra.join("top.txt"), "MARKER_TOP").unwrap();
        std::fs::write(sub.join("secret.txt"), "MARKER_SECRET").unwrap();

        let flach = lese_ordner_validieren(&[(extra.clone(), false)], &home, &daten).unwrap();
        assert_eq!(flach.len(), 1);
        assert!(!flach[0].rekursiv);

        // Deduplizierung: rekursiv=true gewinnt
        let dedup = lese_ordner_validieren(
            &[(extra.clone(), false), (extra.clone(), true)],
            &home,
            &daten,
        )
        .unwrap();
        assert_eq!(dedup.len(), 1);
        assert!(dedup[0].rekursiv);

        // Home selbst, Datenordner und Pfad ausserhalb von home abgelehnt
        assert!(lese_ordner_validieren(&[(home.clone(), false)], &home, &daten).is_err());
        assert!(lese_ordner_validieren(&[(daten.clone(), false)], &home, &daten).is_err());
        assert!(
            lese_ordner_validieren(&[(tmp.path().to_path_buf(), false)], &home, &daten).is_err()
        );

        // Echter bwrap-Test: top.txt lesbar, Schreiben verboten, sub/secret.txt nur bei rekursiv=true
        if !Path::new(BWRAP).is_file() {
            return;
        }
        let prog = PathBuf::from("/usr/bin/sh");
        let run_sh = |ordner: &[LeseOrdner], cmd: &str| {
            let mut sb = sandbox();
            sb.home = home.clone();
            sb.arbeitsverzeichnis = work.clone();
            sb.verboten = vec![daten.clone()];
            lese_ordner_anwenden(&mut sb, ordner, &work).unwrap();
            let args = sb
                .bwrap_argumente(&prog, &[OsString::from("-c"), OsString::from(cmd)])
                .unwrap();
            std::process::Command::new(BWRAP)
                .args(args)
                .output()
                .unwrap()
        };
        let top_p = extra.join("top.txt").to_string_lossy().into_owned();
        let deep_p = sub.join("secret.txt").to_string_lossy().into_owned();
        let out_flach = run_sh(
            &flach,
            &format!(
                "cat '{top_p}'; echo; cat '{deep_p}' 2>/dev/null || echo HIDDEN; touch '{extra}/w' 2>/dev/null || echo RO",
                extra = extra.display()
            ),
        );
        let stdout_flach = String::from_utf8_lossy(&out_flach.stdout);
        assert!(stdout_flach.contains("MARKER_TOP"), "{stdout_flach}");
        assert!(stdout_flach.contains("HIDDEN"), "{stdout_flach}");
        assert!(stdout_flach.contains("RO"), "{stdout_flach}");

        let out_tief = run_sh(&dedup, &format!("cat '{deep_p}'"));
        let stdout_tief = String::from_utf8_lossy(&out_tief.stdout);
        assert!(stdout_tief.contains("MARKER_SECRET"), "{stdout_tief}");
    }
}
