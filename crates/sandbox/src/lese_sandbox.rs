//! Lese-Sandbox: baut aus einer Beschreibung die `bwrap`-Argumentliste,
//! damit ein Kindprozess nur sieht, was er sehen darf.

use std::ffi::OsString;
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// Fehler beim Bau der `bwrap`-Argumente.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeseSandboxFehler {
    /// Der Host unterstuetzt die Linux-Isolation mit bwrap nicht.
    PlattformNichtUnterstuetzt,
    /// Ein Pfad ist nicht absolut.
    NichtAbsolut(PathBuf),
    /// Ein Pfad enthaelt eine `..`-Komponente.
    ElternKomponente(PathBuf),
    /// Das Arbeitsverzeichnis ist `/`.
    ArbeitsverzeichnisWurzel,
    /// Das Arbeitsverzeichnis ist `home` selbst.
    ArbeitsverzeichnisIstHome(PathBuf),
    /// Ein eingeblendeter Pfad liegt in einem verbotenen Pfad oder enthaelt einen.
    VerbotenerPfad {
        /// Der eingeblendete Pfad.
        pfad: PathBuf,
        /// Der verbotene Pfad, der getroffen wurde.
        verboten: PathBuf,
    },
    /// Ein auszublendender Pfad liegt in einer schreibbar und direkt gebundenen Quelle (kein
    /// Overlay): ein Lauf koennte den Elternordner der Maske umbenennen und an seiner Stelle
    /// einen eigenen Baum anlegen.
    MaskeInSchreibbarerQuelle {
        /// Die schreibbar gebundene Quelle.
        quelle: PathBuf,
        /// Der auszublendende Pfad darin.
        pfad: PathBuf,
    },
    /// Die obere Schicht des lesenden Overlays liegt im Arbeitsverzeichnis (Datenordner im
    /// Arbeitsordner): das Overlay wuerde ueberlappen (`Overlay directories may not overlap`).
    OverlayImArbeitsverzeichnis {
        /// Die obere Schicht der Arbeitskopie.
        oben: PathBuf,
        /// Das Arbeitsverzeichnis.
        arbeitsverzeichnis: PathBuf,
    },
    /// Es konnte kein sicheres, leeres Verzeichnis fuer die zweite untere Overlay-Schicht
    /// bereitgestellt werden.
    LeereSchicht(String),
}

impl fmt::Display for LeseSandboxFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PlattformNichtUnterstuetzt => {
                write!(
                    f,
                    "bwrap sandbox is only available on Linux; launch aborted."
                )
            }
            Self::NichtAbsolut(p) => write!(f, "path is not absolute: {}", p.display()),
            Self::ElternKomponente(p) => {
                write!(f, "path contains a .. component: {}", p.display())
            }
            Self::ArbeitsverzeichnisWurzel => write!(f, "working directory must not be /"),
            Self::ArbeitsverzeichnisIstHome(p) => {
                write!(
                    f,
                    "working directory must not be home itself: {}",
                    p.display()
                )
            }
            Self::VerbotenerPfad { pfad, verboten } => write!(
                f,
                "path {} collides with forbidden path {}",
                pfad.display(),
                verboten.display()
            ),
            Self::MaskeInSchreibbarerQuelle { quelle, pfad } => write!(
                f,
                "protected path {} is inside writable bind source {}: without an overlay \
                 it cannot be hidden safely (its parent directory could be renamed); \
                 mount the source read-only or as an overlay",
                pfad.display(),
                quelle.display()
            ),
            Self::OverlayImArbeitsverzeichnis {
                oben,
                arbeitsverzeichnis,
            } => write!(
                f,
                "working copy {} is inside working directory {} (data directory inside workspace): \
                 read-only view of an existing working copy is not possible (overlay layers overlap); \
                 move KALNOR_DATA outside the workspace or use --access write",
                oben.display(),
                arbeitsverzeichnis.display()
            ),
            Self::LeereSchicht(grund) => write!(
                f,
                "could not prepare empty read-only overlay directory: {grund}"
            ),
        }
    }
}

impl std::error::Error for LeseSandboxFehler {}

/// Groesse des `/tmp`-tmpfs (1 GiB).
pub const TMP_GROESSE: u64 = 1024 * 1024 * 1024;
/// Groesse des Home-tmpfs (2 GiB).
pub const HOME_GROESSE: u64 = 2 * 1024 * 1024 * 1024;
/// Groesse von `/dev/shm` (256 MiB); `/dev` selbst ist danach nur lesbar.
pub const SHM_GROESSE: u64 = 256 * 1024 * 1024;
/// Groesse des `/etc`-tmpfs der schmalen Sicht (1 MiB; es traegt nur Mountpunkte).
pub const ETC_GROESSE: u64 = 1024 * 1024;
/// Groesse einer ausblendenden Flaeche (sie ist leer und wird sofort schreibgeschuetzt).
pub const MASKE_GROESSE: u64 = 1024 * 1024;

/// Zusaetzliche Haertung des aeusseren `bwrap`-Aufrufs. Der Standard (alles
/// aus) entspricht dem bisherigen Verhalten und gilt fuer Backends, die
/// selbst Namespaces brauchen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Haertung {
    /// `--unshare-user --disable-userns`: im Kind sind keine weiteren
    /// User-Namespaces moeglich.
    pub userns_sperren: bool,
    /// `--new-session`: eigene Terminal-Sitzung (kein Zugriff auf das
    /// steuernde Terminal).
    pub neue_sitzung: bool,
    /// `--seccomp <fd>`: Deskriptor, ueber den bwrap das seccomp-Programm
    /// liest (siehe [`crate::seccomp`]). Der Filter gilt fuer das Kind und
    /// vererbt sich auf alles darunter, auch auf ein inneres bwrap.
    pub seccomp_fd: Option<u32>,
}

/// Beschreibung einer Lese-Sandbox auf Basis von `bwrap`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeseSandbox {
    /// Home-Verzeichnis; wird per tmpfs verdeckt.
    pub home: PathBuf,
    /// Arbeitsverzeichnis des Kindes.
    pub arbeitsverzeichnis: PathBuf,
    /// Ob das Arbeitsverzeichnis schreibbar eingeblendet wird.
    pub arbeitsverzeichnis_schreibbar: bool,
    /// Zusaetzlich nur lesend eingeblendete Pfade.
    pub nur_lesen: Vec<PathBuf>,
    /// Zusaetzlich schreibbar eingeblendete Pfade.
    pub lesen_schreiben: Vec<PathBuf>,
    /// Pfade, die nie sichtbar sein duerfen (`~/.ssh`, `~/.gnupg` immer dabei).
    pub verboten: Vec<PathBuf>,
    /// Ob das Netz geteilt wird.
    pub netz: bool,
    /// Statt des Projekts ein leeres tmpfs am Arbeitsverzeichnis (Stufe `none`:
    /// das Modell bekommt weder Dateien noch Projektdoku wie `AGENTS.md` zu sehen).
    pub arbeitsverzeichnis_leer: bool,
    /// Obere Schicht einer Overlay-Projektion; `arbeitsverzeichnis` ist die Basis.
    pub overlay_oben: Option<PathBuf>,
    /// Overlay-Arbeitsverzeichnis; `Some` macht die Projektion schreibbar,
    /// `None` bei gesetzter oberer Schicht nur lesend (`--ro-overlay`).
    pub overlay_arbeit: Option<PathBuf>,
    /// Nur die feste `/etc`-Auswahlliste einblenden statt ganz `/etc`.
    pub etc_schmal: bool,
    /// Zusaetzlich nur lesend eingeblendete Toolchain-Pfade (Ausfuehren-Stufe).
    pub toolchain: Vec<PathBuf>,
    /// Schreibbare Binds mit anderem Ziel: (Quelle im Host, Ziel in der Huelle).
    /// Fuer die Sitzungsablage von claude (`~/.claude/projects`).
    pub abbildungen: Vec<(PathBuf, PathBuf)>,
    /// Nur lesende Binds mit anderem Ziel: (Quelle im Host, Ziel in der Huelle).
    /// Erzeugt `--ro-bind <Quelle> <Ziel>`.
    pub abbildungen_ro: Vec<(PathBuf, PathBuf)>,
    /// Alternative Host-Quelle fuer das Arbeitsverzeichnis (z. B. ein Git-Worktree unter
    /// `KALNOR_DATA/git-worktrees/<id>/baum`). Wirksam ohne Overlay und wenn
    /// `!arbeitsverzeichnis_leer`.
    pub arbeitsverzeichnis_quelle: Option<PathBuf>,
    /// Nur-lesende Binds im Arbeitsverzeichnis: (Quelle im Host, Ziel im Kind unter
    /// `arbeitsverzeichnis`). Werden NACH dem Arbeitsverzeichnis-Mount und VOR den Masken
    /// eingehaengt (z. B. `bwrap-gitfile` -> `<cwd>/.git`).
    pub arbeitsverzeichnis_ro: Vec<(PathBuf, PathBuf)>,
    /// Geschuetzte Pfade (Datenordner, Konfiguration, Registry-Repo mit `secrets/`, ...), die in
    /// der Huelle nie sichtbar sein duerfen. Liegt einer davon in einer eingeblendeten Quelle
    /// (Arbeitsverzeichnis, Binds, Toolchain, `/usr`, `/etc`), wird er dort per leerer,
    /// schreibgeschuetzter Flaeche ausgeblendet (Verzeichnis: leeres `tmpfs` nur lesend; Datei:
    /// `/dev/null`). Anders als bei [`Self::verboten`] ist das hier nie ein Fehler; ob eine Quelle
    /// selbst in einem geschuetzten Pfad liegt, prueft der Aufrufer.
    pub ausblenden: Vec<PathBuf>,
}

/// Bevorzugtes leeres Host-Verzeichnis als zweite untere Overlay-Schicht (bwrap verlangt
/// mindestens zwei Quellen; dieselbe Quelle doppelt ist als Ueberlappung verboten).
/// Fehlt `/var/empty` (etwa unter Debian/Ubuntu), wird zur Laufzeit ein verifiziertes
/// leeres `0555`-Verzeichnis im Besitz des aktuellen Nutzers bereitgestellt.
const LEERE_SCHICHT: &str = "/var/empty";

/// Feste Auswahl an `/etc`-Pfaden fuer die Ausfuehren-Stufe.
const ETC_AUSWAHL: [&str; 11] = [
    "passwd",
    "group",
    "ld.so.cache",
    "ld.so.conf",
    "ld.so.conf.d",
    "ssl",
    "ca-certificates",
    "localtime",
    "nsswitch.conf",
    "os-release",
    "gitconfig",
];

fn pruefe_form(pfad: &Path) -> Result<(), LeseSandboxFehler> {
    if !pfad.is_absolute() {
        return Err(LeseSandboxFehler::NichtAbsolut(pfad.to_path_buf()));
    }
    if pfad.components().any(|c| c == Component::ParentDir) {
        return Err(LeseSandboxFehler::ElternKomponente(pfad.to_path_buf()));
    }
    Ok(())
}

/// Kanonischer Pfad, wenn er existiert, sonst der gegebene.
fn kanonisch(pfad: &Path) -> PathBuf {
    std::fs::canonicalize(pfad).unwrap_or_else(|_| pfad.to_path_buf())
}

/// Ob `pfad` und `verboten` sich beruehren: `pfad` liegt in `verboten` oder ist gleich (roh oder
/// kanonisch); mit `auch_umgekehrt` auch, wenn `verboten` in `pfad` liegt.
fn beruehrt(pfad: &Path, verboten: &Path, auch_umgekehrt: bool) -> bool {
    let (p_kanon, v_kanon) = (kanonisch(pfad), kanonisch(verboten));
    [pfad, p_kanon.as_path()].iter().any(|p| {
        [verboten, v_kanon.as_path()]
            .iter()
            .any(|v| p.starts_with(v) || (auch_umgekehrt && v.starts_with(p)))
    })
}

/// Pfade in der Huelle, die auszublenden sind: je eingeblendeter Quelle jeder vorhandene
/// geschuetzte Pfad, der (kanonisch) echt darin liegt. Das Ziel ist die Quelle plus der
/// kanonische Rest: So liegt die Maske dort, wo der Pfad im gebundenen Baum erscheint, auch
/// wenn die Quelle selbst ueber einen Symlink genannt ist, und Symlinks im Baum, die auf den
/// geschuetzten Pfad zeigen, laufen in der Huelle auf die Maske. Ein nicht vorhandener Pfad
/// braucht keine Maske (bwrap koennte sie auch nicht anlegen, ohne in die Quelle zu schreiben).
/// Rueckgabe: (Ziel, ist Ordner); enthaltene Ziele eines bereits ausgeblendeten Ordners entfallen.
fn masken_berechnen(
    quellen: &[PathBuf],
    geschuetzt: &[&PathBuf],
) -> Result<Vec<(PathBuf, bool)>, LeseSandboxFehler> {
    let mut masken: Vec<(PathBuf, bool)> = Vec::new();
    for q in quellen {
        let q_kanon = kanonisch(q);
        for g in geschuetzt {
            let g_kanon = kanonisch(g);
            if g_kanon == q_kanon {
                // Die Quelle selbst ist geschuetzt: nichts zum Ausblenden, sondern ein Fehler.
                return Err(LeseSandboxFehler::VerbotenerPfad {
                    pfad: q.clone(),
                    verboten: (*g).clone(),
                });
            }
            let Ok(rest) = g_kanon.strip_prefix(&q_kanon) else {
                continue;
            };
            let Ok(meta) = std::fs::symlink_metadata(&g_kanon) else {
                continue;
            };
            let ziel = q.join(rest);
            if !masken.iter().any(|(m, _)| *m == ziel) {
                masken.push((ziel, meta.is_dir()));
            }
        }
    }
    masken.sort_by_key(|(p, _)| p.components().count());
    let mut ergebnis: Vec<(PathBuf, bool)> = Vec::new();
    for (pfad, ordner) in masken {
        if !ergebnis.iter().any(|(m, o)| *o && pfad.starts_with(m)) {
            ergebnis.push((pfad, ordner));
        }
    }
    Ok(ergebnis)
}

/// Haengt ein tmpfs mit fester Obergrenze an.
fn tmpfs(args: &mut Vec<OsString>, groesse: u64, pfad: &Path) {
    args.push("--size".into());
    args.push(groesse.to_string().into());
    args.push("--tmpfs".into());
    args.push(pfad.into());
}

fn bind(args: &mut Vec<OsString>, flag: &str, pfad: &Path) {
    args.push(flag.into());
    args.push(pfad.into());
    args.push(pfad.into());
}

impl LeseSandbox {
    /// Baut die `bwrap`-Argumente inklusive `--` und dem Zielprogramm, ohne
    /// zusaetzliche Haertung.
    ///
    /// # Errors
    ///
    /// Liefert alle Fehler von [`LeseSandbox::bwrap_argumente_mit`].
    pub fn bwrap_argumente(
        &self,
        programm: &Path,
        argumente: &[OsString],
    ) -> Result<Vec<OsString>, LeseSandboxFehler> {
        self.bwrap_argumente_mit(Haertung::default(), programm, argumente)
    }

    /// Baut die `bwrap`-Argumente inklusive `--` und dem Zielprogramm mit der
    /// gewaehlten Haertung.
    ///
    /// # Errors
    ///
    /// Liefert [`LeseSandboxFehler::PlattformNichtUnterstuetzt`] ausserhalb von
    /// Linux, [`LeseSandboxFehler::ArbeitsverzeichnisWurzel`] oder
    /// [`LeseSandboxFehler::ArbeitsverzeichnisIstHome`] bei unzulaessigem
    /// Arbeitsverzeichnis, [`LeseSandboxFehler::VerbotenerPfad`] bei
    /// Pfadverletzungen, [`LeseSandboxFehler::MaskeInSchreibbarerQuelle`] oder
    /// [`LeseSandboxFehler::OverlayImArbeitsverzeichnis`] bei unsicheren
    /// Ueberlappungen, [`LeseSandboxFehler::LeereSchicht`] falls keine leere
    /// Overlay-Schicht bereitgestellt werden kann sowie Pfadform-Fehler aus der Validierung.
    pub fn bwrap_argumente_mit(
        &self,
        haertung: Haertung,
        programm: &Path,
        argumente: &[OsString],
    ) -> Result<Vec<OsString>, LeseSandboxFehler> {
        if !cfg!(target_os = "linux") {
            return Err(LeseSandboxFehler::PlattformNichtUnterstuetzt);
        }
        let masken = self.validiere_pfade_und_masken()?;
        let mut a: Vec<OsString> = vec!["--die-with-parent".into(), "--unshare-all".into()];
        haertung_anhaengen(&mut a, haertung, self.netz);
        self.basis_mounts_anhaengen(&mut a);
        self.arbeitsverzeichnis_anhaengen(&mut a)?;
        for (pfad, ist_ordner) in &masken {
            if *ist_ordner {
                tmpfs(&mut a, MASKE_GROESSE, pfad);
                a.push("--remount-ro".into());
                a.push(pfad.into());
            } else {
                a.push("--ro-bind".into());
                a.push("/dev/null".into());
                a.push(pfad.into());
            }
        }
        a.push("--chdir".into());
        a.push(self.arbeitsverzeichnis.clone().into());
        a.push("--".into());
        a.push(programm.into());
        a.extend(argumente.iter().cloned());
        Ok(a)
    }

    fn validiere_pfade_und_masken(&self) -> Result<Vec<(PathBuf, bool)>, LeseSandboxFehler> {
        let mut verboten = self.verboten.clone();
        verboten.push(self.home.join(".ssh"));
        verboten.push(self.home.join(".gnupg"));

        self.pruefe_alle_pfadformen(&verboten)?;
        let arbeit_kanon = kanonisch(&self.arbeitsverzeichnis);
        if arbeit_kanon == Path::new("/") {
            return Err(LeseSandboxFehler::ArbeitsverzeichnisWurzel);
        }
        if arbeit_kanon == kanonisch(&self.home) {
            return Err(LeseSandboxFehler::ArbeitsverzeichnisIstHome(
                self.arbeitsverzeichnis.clone(),
            ));
        }

        self.pruefe_quellen_und_abbildungen(&verboten)?;
        let quellen = self.eingeblendete_quellen(&verboten)?;
        let alle_geschuetzt: Vec<&PathBuf> = verboten.iter().chain(&self.ausblenden).collect();
        let masken = masken_berechnen(&quellen, &alle_geschuetzt)?;
        self.pruefe_schreibbare_masken(&alle_geschuetzt)?;
        // Lesendes Overlay mit der Arbeitskopie im Arbeitsverzeichnis ueberlappt.
        if let (Some(oben), None) = (&self.overlay_oben, &self.overlay_arbeit)
            && !self.arbeitsverzeichnis_leer
            && kanonisch(oben).starts_with(&arbeit_kanon)
        {
            return Err(LeseSandboxFehler::OverlayImArbeitsverzeichnis {
                oben: oben.clone(),
                arbeitsverzeichnis: self.arbeitsverzeichnis.clone(),
            });
        }
        Ok(masken)
    }

    fn pruefe_alle_pfadformen(&self, verboten: &[PathBuf]) -> Result<(), LeseSandboxFehler> {
        pruefe_form(&self.home)?;
        pruefe_form(&self.arbeitsverzeichnis)?;
        for p in self
            .nur_lesen
            .iter()
            .chain(&self.lesen_schreiben)
            .chain(verboten)
            .chain(self.overlay_oben.iter())
            .chain(self.overlay_arbeit.iter())
            .chain(self.arbeitsverzeichnis_quelle.iter())
            .chain(&self.toolchain)
        {
            pruefe_form(p)?;
        }
        for (quelle, ziel) in self
            .abbildungen
            .iter()
            .chain(&self.abbildungen_ro)
            .chain(&self.arbeitsverzeichnis_ro)
        {
            pruefe_form(quelle)?;
            pruefe_form(ziel)?;
        }
        Ok(())
    }

    fn pruefe_quellen_und_abbildungen(
        &self,
        verboten: &[PathBuf],
    ) -> Result<(), LeseSandboxFehler> {
        let quellen_nur_geheimnisse: Vec<&PathBuf> = self
            .overlay_oben
            .iter()
            .chain(self.overlay_arbeit.iter())
            .chain(self.arbeitsverzeichnis_quelle.iter())
            .chain(self.abbildungen.iter().map(|(q, _)| q))
            .chain(self.arbeitsverzeichnis_ro.iter().map(|(q, _)| q))
            .collect();
        let geheimnisse = [self.home.join(".ssh"), self.home.join(".gnupg")];
        for pfad in quellen_nur_geheimnisse {
            for v in &geheimnisse {
                if beruehrt(pfad, v, true) {
                    return Err(LeseSandboxFehler::VerbotenerPfad {
                        pfad: pfad.clone(),
                        verboten: v.clone(),
                    });
                }
            }
        }
        for (_, ziel) in &self.arbeitsverzeichnis_ro {
            if !ziel.starts_with(&self.arbeitsverzeichnis) || ziel == &self.arbeitsverzeichnis {
                return Err(LeseSandboxFehler::VerbotenerPfad {
                    pfad: ziel.clone(),
                    verboten: self.arbeitsverzeichnis.clone(),
                });
            }
            for v in verboten {
                if beruehrt(ziel, v, true) {
                    return Err(LeseSandboxFehler::VerbotenerPfad {
                        pfad: ziel.clone(),
                        verboten: v.clone(),
                    });
                }
            }
        }
        for (quelle, ziel) in &self.abbildungen_ro {
            for v in verboten {
                if beruehrt(quelle, v, true) {
                    return Err(LeseSandboxFehler::VerbotenerPfad {
                        pfad: quelle.clone(),
                        verboten: v.clone(),
                    });
                }
            }
            let in_home = ziel.starts_with(&self.home) && ziel != &self.home;
            let in_tmp = ziel.starts_with(Path::new("/tmp")) && ziel != Path::new("/tmp");
            if !in_home && !in_tmp {
                return Err(LeseSandboxFehler::VerbotenerPfad {
                    pfad: ziel.clone(),
                    verboten: PathBuf::from("/"),
                });
            }
        }
        for pfad in self
            .abbildungen
            .iter()
            .chain(&self.abbildungen_ro)
            .map(|(_, z)| z)
        {
            for v in verboten {
                if beruehrt(pfad, v, true) {
                    return Err(LeseSandboxFehler::VerbotenerPfad {
                        pfad: pfad.clone(),
                        verboten: v.clone(),
                    });
                }
            }
        }
        Ok(())
    }

    fn eingeblendete_quellen(
        &self,
        verboten: &[PathBuf],
    ) -> Result<Vec<PathBuf>, LeseSandboxFehler> {
        let home_kanon = kanonisch(&self.home);
        let mut quellen: Vec<PathBuf> = self
            .nur_lesen
            .iter()
            .chain(&self.lesen_schreiben)
            .chain(std::iter::once(&self.arbeitsverzeichnis))
            .cloned()
            .collect();
        if self.arbeitsverzeichnis_leer {
            quellen.pop();
        }
        quellen.extend(self.toolchain.iter().cloned());
        for q in &quellen {
            let q_kanon = kanonisch(q);
            if home_kanon.starts_with(&q_kanon) {
                return Err(LeseSandboxFehler::VerbotenerPfad {
                    pfad: q.clone(),
                    verboten: self.home.clone(),
                });
            }
            for v in verboten {
                if beruehrt(q, v, false) {
                    return Err(LeseSandboxFehler::VerbotenerPfad {
                        pfad: q.clone(),
                        verboten: v.clone(),
                    });
                }
            }
        }
        let mut system: Vec<PathBuf> = vec![PathBuf::from("/usr")];
        if !self.etc_schmal {
            system.push(PathBuf::from("/etc"));
        }
        for name in ["bin", "lib", "lib64", "sbin"] {
            let host = PathBuf::from(format!("/{name}"));
            if std::fs::symlink_metadata(&host).is_ok_and(|m| m.is_dir()) {
                system.push(host);
            }
        }
        quellen.extend(system);
        Ok(quellen)
    }

    fn pruefe_schreibbare_masken(
        &self,
        alle_geschuetzt: &[&PathBuf],
    ) -> Result<(), LeseSandboxFehler> {
        let mut schreibbar: Vec<PathBuf> = self.lesen_schreiben.clone();
        if self.arbeitsverzeichnis_schreibbar
            && self.overlay_oben.is_none()
            && self.overlay_arbeit.is_none()
            && !self.arbeitsverzeichnis_leer
        {
            schreibbar.push(
                self.arbeitsverzeichnis_quelle
                    .as_ref()
                    .unwrap_or(&self.arbeitsverzeichnis)
                    .clone(),
            );
        }
        for q in &schreibbar {
            if let Some((pfad, _)) = masken_berechnen(std::slice::from_ref(q), alle_geschuetzt)?
                .into_iter()
                .next()
            {
                return Err(LeseSandboxFehler::MaskeInSchreibbarerQuelle {
                    quelle: q.clone(),
                    pfad,
                });
            }
        }
        Ok(())
    }

    fn basis_mounts_anhaengen(&self, a: &mut Vec<OsString>) {
        bind(a, "--ro-bind", Path::new("/usr"));
        for name in ["bin", "lib", "lib64", "sbin"] {
            let host = PathBuf::from(format!("/{name}"));
            match std::fs::symlink_metadata(&host) {
                Ok(m) if m.file_type().is_symlink() => {
                    let ziel = std::fs::read_link(&host)
                        .unwrap_or_else(|_| PathBuf::from(format!("usr/{name}")));
                    a.push("--symlink".into());
                    a.push(ziel.into());
                    a.push(host.into());
                }
                Ok(_) => bind(a, "--ro-bind", &host),
                Err(_) => {}
            }
        }
        if self.etc_schmal {
            tmpfs(a, ETC_GROESSE, Path::new("/etc"));
            for name in ETC_AUSWAHL {
                let host = PathBuf::from("/etc").join(name);
                if std::fs::symlink_metadata(&host).is_ok() {
                    bind(a, "--ro-bind", &host);
                }
            }
        } else {
            bind(a, "--ro-bind", Path::new("/etc"));
        }
        a.extend(["--proc", "/proc", "--dev", "/dev"].map(OsString::from));
        tmpfs(a, SHM_GROESSE, Path::new("/dev/shm"));
        a.push("--remount-ro".into());
        a.push("/dev".into());
        tmpfs(a, TMP_GROESSE, Path::new("/tmp"));
        tmpfs(a, HOME_GROESSE, &self.home);
        for p in &self.nur_lesen {
            bind(a, "--ro-bind", p);
        }
        for p in &self.toolchain {
            bind(a, "--ro-bind", p);
        }
        for p in &self.lesen_schreiben {
            bind(a, "--bind", p);
        }
        for (quelle, ziel) in &self.abbildungen_ro {
            a.push("--ro-bind".into());
            a.push(quelle.into());
            a.push(ziel.into());
        }
        for (quelle, ziel) in &self.abbildungen {
            a.push("--bind".into());
            a.push(quelle.into());
            a.push(ziel.into());
        }
    }

    fn arbeitsverzeichnis_anhaengen(&self, a: &mut Vec<OsString>) -> Result<(), LeseSandboxFehler> {
        match (&self.overlay_oben, &self.overlay_arbeit) {
            _ if self.arbeitsverzeichnis_leer => {
                tmpfs(a, TMP_GROESSE, &self.arbeitsverzeichnis);
                a.push("--remount-ro".into());
                a.push(self.arbeitsverzeichnis.clone().into());
            }
            (Some(oben), Some(arbeit)) => {
                a.push("--overlay-src".into());
                a.push(self.arbeitsverzeichnis.clone().into());
                a.push("--overlay".into());
                a.push(oben.clone().into());
                a.push(arbeit.clone().into());
                a.push(self.arbeitsverzeichnis.clone().into());
            }
            (Some(oben), None) => {
                a.push("--overlay-src".into());
                a.push(self.arbeitsverzeichnis.clone().into());
                a.push("--overlay-src".into());
                a.push(oben.clone().into());
                a.push("--ro-overlay".into());
                a.push(self.arbeitsverzeichnis.clone().into());
            }
            (_, _) if !self.arbeitsverzeichnis_schreibbar => {
                let quelle = self
                    .arbeitsverzeichnis_quelle
                    .as_ref()
                    .unwrap_or(&self.arbeitsverzeichnis);
                let leere_schicht = self.leere_overlay_schicht(quelle)?;
                a.push("--overlay-src".into());
                a.push(quelle.clone().into());
                a.push("--overlay-src".into());
                a.push(leere_schicht.into());
                a.push("--ro-overlay".into());
                a.push(self.arbeitsverzeichnis.clone().into());
            }
            (None, _) => match &self.arbeitsverzeichnis_quelle {
                Some(quelle) => {
                    a.push("--bind".into());
                    a.push(quelle.into());
                    a.push(self.arbeitsverzeichnis.clone().into());
                }
                None => bind(a, "--bind", &self.arbeitsverzeichnis),
            },
        }
        if !self.arbeitsverzeichnis_leer {
            for (quelle, ziel) in &self.arbeitsverzeichnis_ro {
                a.push("--ro-bind".into());
                a.push(quelle.into());
                a.push(ziel.into());
            }
        }
        Ok(())
    }

    fn leere_overlay_schicht(&self, quelle: &Path) -> Result<PathBuf, LeseSandboxFehler> {
        let mut gesperrt: Vec<&Path> = vec![quelle, &self.arbeitsverzeichnis, &self.home];
        gesperrt.extend(self.nur_lesen.iter().map(PathBuf::as_path));
        gesperrt.extend(self.lesen_schreiben.iter().map(PathBuf::as_path));
        gesperrt.extend(self.toolchain.iter().map(PathBuf::as_path));
        let xdg_runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        leere_schicht_aufloesen(Path::new(LEERE_SCHICHT), xdg_runtime.as_deref(), &gesperrt)
    }
}

#[cfg(not(target_os = "linux"))]
fn leere_schicht_aufloesen(
    _var_empty: &Path,
    _xdg_runtime: Option<&Path>,
    _vermeide: &[&Path],
) -> Result<PathBuf, LeseSandboxFehler> {
    Err(LeseSandboxFehler::PlattformNichtUnterstuetzt)
}

#[cfg(target_os = "linux")]
fn ueberlappt_quellen(kandidat: &Path, vermeide: &[&Path]) -> bool {
    let k = kanonisch(kandidat);
    vermeide.iter().any(|q| {
        let qk = kanonisch(q);
        k.starts_with(&qk)
            || qk.starts_with(&k)
            || kandidat.starts_with(q)
            || q.starts_with(kandidat)
    })
}

#[cfg(target_os = "linux")]
fn aktuelle_euid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for zeile in status.lines() {
            if let Some(rest) = zeile.strip_prefix("Uid:") {
                let mut spalten = rest.split_whitespace();
                let _ruid = spalten.next();
                if let Some(euid) = spalten.next().and_then(|w| w.parse::<u32>().ok()) {
                    return Some(euid);
                }
            }
        }
    }
    std::fs::metadata("/proc/self").ok().map(|m| m.uid())
}

#[cfg(target_os = "linux")]
fn ist_nutzbares_var_empty(pfad: &Path, vermeide: &[&Path]) -> bool {
    use std::os::unix::fs::MetadataExt;
    if !pfad.is_absolute() || ueberlappt_quellen(pfad, vermeide) {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(pfad) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() || (meta.mode() & 0o022 != 0) {
        return false;
    }
    std::fs::read_dir(pfad).is_ok_and(|mut eintraege| eintraege.next().is_none())
}

#[cfg(target_os = "linux")]
fn ist_eigener_privater_ordner(pfad: &Path, euid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(pfad).is_ok_and(|m| {
        !m.file_type().is_symlink() && m.is_dir() && m.uid() == euid && (m.mode() & 0o077 == 0)
    })
}

#[cfg(target_os = "linux")]
fn bereite_leere_schicht_vor(container: &Path, euid: u32, vermeide: &[&Path]) -> Option<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    let leere = container.join("empty");
    if !container.is_absolute() || ueberlappt_quellen(&leere, vermeide) {
        return None;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(container) {
        Ok(()) => {}
        Err(f) if f.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    let cmeta = std::fs::symlink_metadata(container).ok()?;
    if cmeta.file_type().is_symlink() || !cmeta.is_dir() || cmeta.uid() != euid {
        return None;
    }
    if cmeta.mode() & 0o777 != 0o700 {
        std::fs::set_permissions(container, std::fs::Permissions::from_mode(0o700)).ok()?;
    }
    if !ist_eigener_privater_ordner(container, euid) {
        return None;
    }

    match std::fs::DirBuilder::new().mode(0o555).create(&leere) {
        Ok(()) => {}
        Err(f) if f.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    let lmeta = std::fs::symlink_metadata(&leere).ok()?;
    if lmeta.file_type().is_symlink() || !lmeta.is_dir() || lmeta.uid() != euid {
        return None;
    }
    if std::fs::read_dir(&leere).ok()?.next().is_some() {
        std::fs::set_permissions(&leere, std::fs::Permissions::from_mode(0o700)).ok()?;
        for eintrag in std::fs::read_dir(&leere).ok()? {
            let pfad = eintrag.ok()?.path();
            let emeta = std::fs::symlink_metadata(&pfad).ok()?;
            if emeta.file_type().is_dir() {
                std::fs::remove_dir_all(&pfad).ok()?;
            } else {
                std::fs::remove_file(&pfad).ok()?;
            }
        }
    }
    if lmeta.mode() & 0o777 != 0o555
        || std::fs::symlink_metadata(&leere).ok()?.mode() & 0o777 != 0o555
    {
        std::fs::set_permissions(&leere, std::fs::Permissions::from_mode(0o555)).ok()?;
    }
    let geprueft = std::fs::symlink_metadata(&leere).ok()?;
    if geprueft.file_type().is_symlink()
        || !geprueft.is_dir()
        || geprueft.uid() != euid
        || (geprueft.mode() & 0o777 != 0o555)
        || std::fs::read_dir(&leere).ok()?.next().is_some()
        || ueberlappt_quellen(&leere, vermeide)
    {
        return None;
    }
    Some(leere)
}

#[cfg(target_os = "linux")]
fn leere_schicht_aufloesen(
    var_empty: &Path,
    xdg_runtime: Option<&Path>,
    vermeide: &[&Path],
) -> Result<PathBuf, LeseSandboxFehler> {
    if ist_nutzbares_var_empty(var_empty, vermeide) {
        return Ok(var_empty.to_path_buf());
    }
    let euid = aktuelle_euid().ok_or_else(|| {
        LeseSandboxFehler::LeereSchicht("cannot determine effective UID".to_owned())
    })?;
    if let Some(rt) = xdg_runtime
        && rt.is_absolute()
        && ist_eigener_privater_ordner(rt, euid)
        && let Some(pfad) = bereite_leere_schicht_vor(&rt.join("kalnor"), euid, vermeide)
    {
        return Ok(pfad);
    }
    let mut wurzeln = vec![
        PathBuf::from("/dev/shm"),
        std::env::temp_dir(),
        PathBuf::from("/tmp"),
        PathBuf::from("/var/tmp"),
    ];
    wurzeln.dedup();
    for wurzel in wurzeln {
        if !wurzel.is_absolute() || !std::fs::metadata(&wurzel).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let container = wurzel.join(format!("kalnor-empty-{euid}"));
        if let Some(pfad) = bereite_leere_schicht_vor(&container, euid, vermeide) {
            return Ok(pfad);
        }
    }
    Err(LeseSandboxFehler::LeereSchicht(
        "no usable owner-only runtime or temp directory available".to_owned(),
    ))
}

fn haertung_anhaengen(a: &mut Vec<OsString>, haertung: Haertung, netz: bool) {
    if haertung.userns_sperren {
        a.push("--unshare-user".into());
        a.push("--disable-userns".into());
    }
    if haertung.neue_sitzung {
        a.push("--new-session".into());
    }
    if let Some(fd) = haertung.seccomp_fd {
        a.push("--seccomp".into());
        a.push(fd.to_string().into());
    }
    if netz {
        a.push("--share-net".into());
    }
}

#[cfg(test)]
#[cfg(not(target_os = "linux"))]
fn basis() -> LeseSandbox {
    LeseSandbox {
        home: "/nicht/da/home".into(),
        arbeitsverzeichnis: "/nicht/da/arbeit".into(),
        arbeitsverzeichnis_schreibbar: false,
        nur_lesen: vec![],
        lesen_schreiben: vec![],
        verboten: vec![],
        netz: false,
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

#[cfg(test)]
#[cfg(not(target_os = "linux"))]
#[test]
fn nicht_linux_lehnt_bwrap_auch_mit_gueltigen_hostpfaden_ab() {
    let verzeichnis = tempfile::tempdir().unwrap();
    let mut sandbox = basis();
    sandbox.home = verzeichnis.path().join("home");
    sandbox.arbeitsverzeichnis = verzeichnis.path().join("arbeit");
    sandbox.arbeitsverzeichnis_schreibbar = true;
    sandbox.netz = true;
    let programm = verzeichnis.path().join("werkzeug.exe");
    let argumente = ["& untrusted".into()];

    assert_eq!(
        sandbox.bwrap_argumente(&programm, &argumente),
        Err(LeseSandboxFehler::PlattformNichtUnterstuetzt)
    );
    assert_eq!(
        sandbox.bwrap_argumente_mit(Haertung::default(), &programm, &argumente),
        Err(LeseSandboxFehler::PlattformNichtUnterstuetzt)
    );
    assert!(
        std::fs::read_dir(verzeichnis.path())
            .unwrap()
            .next()
            .is_none()
    );
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn basis() -> LeseSandbox {
        LeseSandbox {
            home: "/nicht/da/home".into(),
            arbeitsverzeichnis: "/nicht/da/arbeit".into(),
            arbeitsverzeichnis_schreibbar: false,
            nur_lesen: vec![],
            lesen_schreiben: vec![],
            verboten: vec![],
            netz: false,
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

    fn s(a: &[OsString]) -> Vec<String> {
        a.iter().map(|x| x.to_string_lossy().into_owned()).collect()
    }

    fn sys_args() -> Vec<String> {
        let mut v = vec!["--ro-bind", "/usr", "/usr"]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
        for n in ["bin", "lib", "lib64", "sbin"] {
            match std::fs::symlink_metadata(format!("/{n}")) {
                Ok(m) if m.file_type().is_symlink() => {
                    let ziel = std::fs::read_link(format!("/{n}")).unwrap();
                    v.extend([
                        "--symlink".into(),
                        ziel.to_string_lossy().into_owned(),
                        format!("/{n}"),
                    ]);
                }
                Ok(_) => v.extend(["--ro-bind".into(), format!("/{n}"), format!("/{n}")]),
                Err(_) => {}
            }
        }
        v
    }

    #[test]
    fn feste_argumentliste() {
        let mut sb = basis();
        sb.netz = true;
        sb.nur_lesen = vec!["/nicht/da/ro".into()];
        sb.lesen_schreiben = vec!["/nicht/da/rw".into()];
        sb.arbeitsverzeichnis_schreibbar = true;
        let a = sb
            .bwrap_argumente(Path::new("/usr/bin/cat"), &["datei".into()])
            .unwrap();
        let mut erwartet: Vec<String> = ["--die-with-parent", "--unshare-all", "--share-net"]
            .map(String::from)
            .to_vec();
        erwartet.extend(sys_args());
        erwartet.extend(
            [
                "--ro-bind",
                "/etc",
                "/etc",
                "--proc",
                "/proc",
                "--dev",
                "/dev",
                "--size",
                "268435456",
                "--tmpfs",
                "/dev/shm",
                "--remount-ro",
                "/dev",
                "--size",
                "1073741824",
                "--tmpfs",
                "/tmp",
                "--size",
                "2147483648",
                "--tmpfs",
                "/nicht/da/home",
                "--ro-bind",
                "/nicht/da/ro",
                "/nicht/da/ro",
                "--bind",
                "/nicht/da/rw",
                "/nicht/da/rw",
                "--bind",
                "/nicht/da/arbeit",
                "/nicht/da/arbeit",
                "--chdir",
                "/nicht/da/arbeit",
                "--",
                "/usr/bin/cat",
                "datei",
            ]
            .map(String::from),
        );
        assert_eq!(s(&a), erwartet);
    }

    #[test]
    fn haertung_setzt_userns_sperre_und_neue_sitzung() {
        let a = s(&basis()
            .bwrap_argumente_mit(
                Haertung {
                    userns_sperren: true,
                    neue_sitzung: true,
                    seccomp_fd: None,
                },
                Path::new("/x"),
                &[],
            )
            .unwrap());
        assert_eq!(
            a[..5],
            [
                "--die-with-parent",
                "--unshare-all",
                "--unshare-user",
                "--disable-userns",
                "--new-session"
            ]
        );
        let mit_filter = s(&basis()
            .bwrap_argumente_mit(
                Haertung {
                    seccomp_fd: Some(3),
                    ..Haertung::default()
                },
                Path::new("/x"),
                &[],
            )
            .unwrap());
        let i = mit_filter.iter().position(|x| x == "--seccomp").unwrap();
        assert_eq!(mit_filter[i + 1], "3");
        let ohne = s(&basis().bwrap_argumente(Path::new("/x"), &[]).unwrap());
        assert!(!ohne.contains(&"--seccomp".to_string()));
        assert!(!ohne.contains(&"--disable-userns".to_string()));
        assert!(!ohne.contains(&"--new-session".to_string()));
    }

    #[test]
    fn jedes_tmpfs_hat_eine_groesse() {
        let mut sb = basis();
        sb.etc_schmal = true;
        let a = s(&sb.bwrap_argumente(Path::new("/x"), &[]).unwrap());
        for (i, x) in a.iter().enumerate() {
            if x == "--tmpfs" {
                assert_eq!(a[i - 2], "--size", "tmpfs {} ohne Groesse", a[i + 1]);
            }
        }
        assert_eq!(a.iter().filter(|x| *x == "--tmpfs").count(), 4);
    }

    #[test]
    fn ohne_netz_und_nur_lesen_arbeit() {
        let a = s(&basis().bwrap_argumente(Path::new("/x"), &[]).unwrap());
        assert!(!a.contains(&"--share-net".to_string()));
        let i = a.iter().position(|x| x == "--ro-overlay").unwrap();
        assert_eq!(a[i + 1], "/nicht/da/arbeit");
        if ist_nutzbares_var_empty(Path::new(LEERE_SCHICHT), &[Path::new("/nicht/da/arbeit")]) {
            assert_eq!(a[i - 1], LEERE_SCHICHT);
        } else {
            let leere = Path::new(&a[i - 1]);
            assert!(leere.is_dir(), "leere Schicht fehlt: {}", leere.display());
            assert!(std::fs::read_dir(leere).unwrap().next().is_none());
        }
        assert!(
            !a.windows(3)
                .any(|w| w[0] == "--ro-bind" && w[1] == "/nicht/da/arbeit")
        );
    }

    #[test]
    fn leere_schicht_ohne_var_empty_erzeugt_verifiziertes_0555_verzeichnis() {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        let tmp = tempfile::tempdir().unwrap();
        let rt = tmp.path().join("runtime");
        std::fs::DirBuilder::new().mode(0o700).create(&rt).unwrap();
        let arbeit = tmp.path().join("projekt");
        std::fs::create_dir_all(&arbeit).unwrap();

        let pfad = leere_schicht_aufloesen(
            Path::new("/nicht/da/var/empty"),
            Some(&rt),
            &[arbeit.as_path()],
        )
        .unwrap();
        assert_eq!(pfad, rt.join("kalnor").join("empty"));
        let meta = std::fs::symlink_metadata(&pfad).unwrap();
        assert!(meta.is_dir() && !meta.file_type().is_symlink());
        assert_eq!(meta.mode() & 0o777, 0o555);
        assert!(std::fs::read_dir(&pfad).unwrap().next().is_none());

        // Wenn eine Datei hineingelegt wurde, raeumt die Aufloesung sie ab und setzt wieder 0555.
        std::fs::set_permissions(&pfad, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(pfad.join("fremd.txt"), "x").unwrap();
        let erneut = leere_schicht_aufloesen(
            Path::new("/nicht/da/var/empty"),
            Some(&rt),
            &[arbeit.as_path()],
        )
        .unwrap();
        assert_eq!(erneut, pfad);
        assert!(std::fs::read_dir(&pfad).unwrap().next().is_none());
        assert_eq!(
            std::fs::symlink_metadata(&pfad).unwrap().mode() & 0o777,
            0o555
        );

        // Ueberlappung mit der Quelle weicht auf den naechsten sicheren Kandidaten aus.
        let ausweich =
            leere_schicht_aufloesen(Path::new("/nicht/da/var/empty"), Some(&rt), &[rt.as_path()])
                .unwrap();
        assert_ne!(ausweich, pfad);
        assert!(!ausweich.starts_with(&rt));
        assert_eq!(
            std::fs::symlink_metadata(&ausweich).unwrap().mode() & 0o777,
            0o555
        );

        // Symlink als Container-Ordner wird abgewiesen.
        let ziel = tmp.path().join("symlink-ziel");
        std::fs::create_dir_all(&ziel).unwrap();
        let link_container = tmp.path().join("link-kalnor");
        std::os::unix::fs::symlink(&ziel, &link_container).unwrap();
        assert!(
            bereite_leere_schicht_vor(&link_container, aktuelle_euid().unwrap(), &[]).is_none()
        );
    }

    #[test]
    fn relative_pfade_werden_abgelehnt() {
        let mut sb = basis();
        sb.nur_lesen = vec!["rel/pfad".into()];
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/x"), &[]),
            Err(LeseSandboxFehler::NichtAbsolut(_))
        ));
        let mut sb = basis();
        sb.home = "home".into();
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/x"), &[]),
            Err(LeseSandboxFehler::NichtAbsolut(_))
        ));
    }

    #[test]
    fn eltern_komponente_wird_abgelehnt() {
        let mut sb = basis();
        sb.lesen_schreiben = vec!["/a/../etc".into()];
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/x"), &[]),
            Err(LeseSandboxFehler::ElternKomponente(_))
        ));
    }

    #[test]
    fn arbeitsverzeichnis_wurzel_und_home() {
        let mut sb = basis();
        sb.arbeitsverzeichnis = "/".into();
        assert_eq!(
            sb.bwrap_argumente(Path::new("/x"), &[]),
            Err(LeseSandboxFehler::ArbeitsverzeichnisWurzel)
        );
        let mut sb = basis();
        sb.arbeitsverzeichnis = sb.home.clone();
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/x"), &[]),
            Err(LeseSandboxFehler::ArbeitsverzeichnisIstHome(_))
        ));
    }

    #[test]
    fn standard_verbote_immer_aktiv() {
        for unter in ["/nicht/da/home/.ssh", "/nicht/da/home/.gnupg/x"] {
            let mut sb = basis();
            sb.nur_lesen = vec![unter.into()];
            assert!(matches!(
                sb.bwrap_argumente(Path::new("/x"), &[]),
                Err(LeseSandboxFehler::VerbotenerPfad { .. })
            ));
        }
    }

    #[test]
    fn eingeblendeter_pfad_enthaelt_verbotenen() {
        let mut sb = basis();
        sb.lesen_schreiben = vec!["/nicht/da/home".into()];
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/x"), &[]),
            Err(LeseSandboxFehler::VerbotenerPfad { .. })
        ));
        let mut sb = basis();
        sb.verboten = vec!["/nicht/da/geheim".into()];
        sb.arbeitsverzeichnis = "/nicht/da/geheim/sub".into();
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/x"), &[]),
            Err(LeseSandboxFehler::VerbotenerPfad { .. })
        ));
    }

    #[test]
    fn praefix_ist_komponentenweise() {
        let mut sb = basis();
        sb.verboten = vec!["/nicht/da/geheim".into()];
        sb.nur_lesen = vec!["/nicht/da/geheimnis".into()];
        assert!(sb.bwrap_argumente(Path::new("/x"), &[]).is_ok());
    }

    #[test]
    fn ro_overlay_legt_basis_unten_und_oben_darueber() {
        let mut sb = basis();
        sb.overlay_oben = Some("/nicht/da/oben".into());
        let a = s(&sb.bwrap_argumente(Path::new("/x"), &[]).unwrap());
        let quelle = a.iter().position(|x| x == "--overlay-src").unwrap();
        assert_eq!(a[quelle + 1], "/nicht/da/arbeit");
        assert_eq!(a[quelle + 2], "--overlay-src");
        assert_eq!(a[quelle + 3], "/nicht/da/oben");
        let ro = a.iter().position(|x| x == "--ro-overlay").unwrap();
        assert_eq!(a[ro + 1], "/nicht/da/arbeit");
        assert!(!a.contains(&"--bind".to_string()) || a.iter().all(|x| x != "--bind"));
    }

    #[test]
    fn overlay_schreibbar_nutzt_oben_und_arbeit() {
        let mut sb = basis();
        sb.overlay_oben = Some("/nicht/da/oben".into());
        sb.overlay_arbeit = Some("/nicht/da/arbeit".into());
        let a = s(&sb.bwrap_argumente(Path::new("/x"), &[]).unwrap());
        assert_eq!(
            a.iter().filter(|x| *x == "--overlay-src").count(),
            1,
            "die obere Schicht darf nicht zusaetzlich als untere Schicht auftauchen"
        );
        let quelle = a.iter().position(|x| x == "--overlay-src").unwrap();
        assert_eq!(a[quelle + 1], "/nicht/da/arbeit");
        let overlay = a.iter().position(|x| x == "--overlay").unwrap();
        assert_eq!(a[overlay + 1], "/nicht/da/oben");
        assert_eq!(a[overlay + 2], "/nicht/da/arbeit");
        assert_eq!(a[overlay + 3], "/nicht/da/arbeit");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_auf_ssh_wird_abgelehnt() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let link = t.path().join("harmlos");
        std::os::unix::fs::symlink(home.join(".ssh"), &link).unwrap();
        let mut sb = basis();
        sb.home = home;
        sb.nur_lesen = vec![link];
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/x"), &[]),
            Err(LeseSandboxFehler::VerbotenerPfad { .. })
        ));
    }

    #[test]
    fn abbildung_bindet_quelle_auf_anderes_ziel_und_overlay_quellen_duerfen_im_verbotenen_ordner_liegen()
     {
        let mut sb = basis();
        sb.verboten = vec!["/nicht/da/daten".into()];
        // Overlay-Quellen und die Quelle einer Abbildung liegen im verbotenen Datenordner,
        // sind in der Huelle aber nie als Pfad sichtbar.
        sb.overlay_oben = Some("/nicht/da/daten/worktrees/s/oben".into());
        sb.overlay_arbeit = Some("/nicht/da/daten/worktrees/s/arbeit".into());
        sb.abbildungen = vec![(
            "/nicht/da/daten/claude-sessions/x".into(),
            "/nicht/da/home/.claude/projects".into(),
        )];
        let a = s(&sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]).unwrap());
        let i = a
            .windows(3)
            .position(|w| {
                w == [
                    "--bind",
                    "/nicht/da/daten/claude-sessions/x",
                    "/nicht/da/home/.claude/projects",
                ]
            })
            .expect("Abbildung fehlt");
        // Die Abbildung kommt nach dem Verdecken von home.
        let home = a
            .windows(2)
            .position(|w| w == ["--tmpfs", "/nicht/da/home"])
            .unwrap();
        assert!(i > home);
        // Ein Ziel im verbotenen Pfad bleibt verboten, ebenso eine Quelle unter ~/.ssh.
        sb.abbildungen = vec![("/nicht/da/x".into(), "/nicht/da/daten/ziel".into())];
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]),
            Err(LeseSandboxFehler::VerbotenerPfad { .. })
        ));
        sb.abbildungen = vec![("/nicht/da/home/.ssh/x".into(), "/nicht/da/home/y".into())];
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]),
            Err(LeseSandboxFehler::VerbotenerPfad { .. })
        ));
    }

    #[test]
    fn geschuetzte_pfade_in_quellen_werden_nach_dem_bind_ausgeblendet() {
        let t = tempfile::tempdir().unwrap();
        let w = std::fs::canonicalize(t.path()).unwrap();
        let (geheim, datei) = (w.join("repo/secrets"), w.join("repo/k.json"));
        std::fs::create_dir_all(&geheim).unwrap();
        std::fs::write(&datei, "x").unwrap();
        let mut sb = basis();
        sb.arbeitsverzeichnis = w.clone();
        sb.ausblenden = vec![w.join("repo"), geheim.clone(), datei, w.join("fehlt")];
        let a = s(&sb.bwrap_argumente(Path::new("/x"), &[]).unwrap());
        let repo = w.join("repo").to_string_lossy().into_owned();
        // Nur die Wurzel des Repos wird maskiert (Unterpfade stecken darin), erst nach dem Overlay.
        assert_eq!(a.iter().filter(|x| **x == repo).count(), 2, "{a:?}");
        let tmpfs_pos = a.windows(2).position(|x| x == ["--tmpfs", &repo]).unwrap();
        let overlay = a.iter().position(|x| x == "--ro-overlay").unwrap();
        assert!(tmpfs_pos > overlay);
        assert_eq!(a[tmpfs_pos + 2..tmpfs_pos + 4], ["--remount-ro", &repo]);
        assert!(
            !a.iter()
                .any(|x| x.contains("secrets") || x.contains("fehlt"))
        );
        // Arbeitsverzeichnis im geschuetzten Pfad bleibt abgelehnt.
        sb.arbeitsverzeichnis = geheim.clone();
        sb.verboten = vec![w.join("repo")];
        assert!(sb.bwrap_argumente(Path::new("/x"), &[]).is_err());
    }

    #[test]
    fn abbildungen_ro_bindet_streng_nur_lesend_und_prueft_geheimnisse() {
        let mut sb = basis();
        sb.verboten = vec!["/nicht/da/daten".into()];
        sb.abbildungen_ro = vec![
            (
                "/nicht/da/runtime/mcp_config.json".into(),
                "/nicht/da/home/.gemini/config/mcp_config.json".into(),
            ),
            ("/nicht/da/runtime/bus".into(), "/tmp/agy-bus".into()),
        ];
        let a = s(&sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]).unwrap());
        let i_mcp = a
            .windows(3)
            .position(|w| {
                w == [
                    "--ro-bind",
                    "/nicht/da/runtime/mcp_config.json",
                    "/nicht/da/home/.gemini/config/mcp_config.json",
                ]
            })
            .expect("abbildungen_ro mcp_config fehlt");
        let i_bus = a
            .windows(3)
            .position(|w| w == ["--ro-bind", "/nicht/da/runtime/bus", "/tmp/agy-bus"])
            .expect("abbildungen_ro bus fehlt");
        let home = a
            .windows(2)
            .position(|w| w == ["--tmpfs", "/nicht/da/home"])
            .unwrap();
        let tmp = a.windows(2).position(|w| w == ["--tmpfs", "/tmp"]).unwrap();
        assert!(i_mcp > home);
        assert!(i_bus > tmp);

        // Relativer Pfad oder Elternkomponente werden abgelehnt.
        sb.abbildungen_ro = vec![("relativ/mcp.json".into(), "/tmp/x".into())];
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]),
            Err(LeseSandboxFehler::NichtAbsolut(_))
        ));
        sb.abbildungen_ro = vec![("/nicht/da/../x".into(), "/tmp/x".into())];
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]),
            Err(LeseSandboxFehler::ElternKomponente(_))
        ));
        // Ziel im verbotenen Pfad und Quelle in ~/.ssh / ~/.gnupg bleiben verboten.
        sb.abbildungen_ro = vec![("/nicht/da/x".into(), "/nicht/da/daten/ziel".into())];
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]),
            Err(LeseSandboxFehler::VerbotenerPfad { .. })
        ));
        sb.abbildungen_ro = vec![("/nicht/da/home/.ssh/id_rsa".into(), "/tmp/x".into())];
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]),
            Err(LeseSandboxFehler::VerbotenerPfad { .. })
        ));
        sb.abbildungen_ro = vec![("/nicht/da/home/.gnupg/key".into(), "/tmp/x".into())];
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]),
            Err(LeseSandboxFehler::VerbotenerPfad { .. })
        ));
        // Quelle im allgemeinen verbotenen Pfad wird ebenfalls abgelehnt.
        sb.abbildungen_ro = vec![("/nicht/da/daten/geheim".into(), "/tmp/x".into())];
        assert!(matches!(
            sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]),
            Err(LeseSandboxFehler::VerbotenerPfad { .. })
        ));
        // Ziel ausserhalb von home und /tmp (inkl. /tmp_evil, /etc, /tmp selbst, home selbst)
        // wird hart abgelehnt.
        for verbotenes_ziel in ["/etc/passwd", "/tmp_evil/bus", "/tmp", "/nicht/da/home"] {
            sb.abbildungen_ro = vec![("/nicht/da/runtime/bus".into(), verbotenes_ziel.into())];
            assert!(
                matches!(
                    sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]),
                    Err(LeseSandboxFehler::VerbotenerPfad { .. })
                ),
                "Ziel {verbotenes_ziel} muss abgelehnt werden"
            );
        }
    }

    #[test]
    fn arbeitsverzeichnis_quelle_und_ro_reihenfolge_und_pruefung() {
        let mut sb = basis();
        sb.arbeitsverzeichnis_schreibbar = true;
        sb.verboten = vec!["/nicht/da/daten".into()];
        sb.arbeitsverzeichnis_quelle = Some("/nicht/da/daten/git-worktrees/s/baum".into());
        sb.arbeitsverzeichnis_ro = vec![
            (
                "/nicht/da/daten/git-worktrees/s/bwrap-gitfile".into(),
                "/nicht/da/arbeit/.git".into(),
            ),
            (
                "/nicht/da/basis/.venv".into(),
                "/nicht/da/arbeit/.venv".into(),
            ),
        ];
        let a = s(&sb.bwrap_argumente(Path::new("/usr/bin/true"), &[]).unwrap());
        let bind_wt = a
            .windows(3)
            .position(|w| {
                w == [
                    "--bind",
                    "/nicht/da/daten/git-worktrees/s/baum",
                    "/nicht/da/arbeit",
                ]
            })
            .expect("Worktree-Bind fehlt");
        let ro_git = a
            .windows(3)
            .position(|w| {
                w == [
                    "--ro-bind",
                    "/nicht/da/daten/git-worktrees/s/bwrap-gitfile",
                    "/nicht/da/arbeit/.git",
                ]
            })
            .expect("gitfile-Bind fehlt");
        let ro_venv = a
            .windows(3)
            .position(|w| {
                w == [
                    "--ro-bind",
                    "/nicht/da/basis/.venv",
                    "/nicht/da/arbeit/.venv",
                ]
            })
            .expect("venv-Bind fehlt");
        assert!(ro_git > bind_wt && ro_venv > bind_wt, "{a:?}");

        // Relativer Pfad in arbeitsverzeichnis_quelle abgelehnt.
        let mut bad = sb.clone();
        bad.arbeitsverzeichnis_quelle = Some("relativ/baum".into());
        assert!(matches!(
            bad.bwrap_argumente(Path::new("/usr/bin/true"), &[]),
            Err(LeseSandboxFehler::NichtAbsolut(_))
        ));

        // Quelle unter ~/.ssh abgelehnt.
        let mut ssh_q = sb.clone();
        ssh_q.arbeitsverzeichnis_quelle = Some("/nicht/da/home/.ssh/wt".into());
        assert!(matches!(
            ssh_q.bwrap_argumente(Path::new("/usr/bin/true"), &[]),
            Err(LeseSandboxFehler::VerbotenerPfad { .. })
        ));

        // Ziel ausserhalb arbeitsverzeichnis abgelehnt.
        for ziel in ["/etc/passwd", "/nicht/da/arbeit", "/tmp/git"] {
            let mut bad_ziel = sb.clone();
            bad_ziel.arbeitsverzeichnis_ro = vec![("/nicht/da/x".into(), ziel.into())];
            assert!(
                matches!(
                    bad_ziel.bwrap_argumente(Path::new("/usr/bin/true"), &[]),
                    Err(LeseSandboxFehler::VerbotenerPfad { .. })
                ),
                "Ziel {ziel} muss abgelehnt werden"
            );
        }
    }
}
