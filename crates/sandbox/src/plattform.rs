//! Gemeinsamer Plattformvertrag fuer die Laufzeit-Isolation unter Linux, macOS und Windows.
//!
//! Beschreibt einen plattformunabhaengigen [`SandboxPlan`] sowie verbindliche
//! Pruefregeln (fail-closed), die vor der Uebersetzung in `bwrap`, macOS Seatbelt
//! (`seatbelt`) oder Windows AppContainer (`appcontainer`) greifen.

use std::fmt;
use std::path::{Path, PathBuf};

/// Mindestwert fuer das Speicherlimit eines isolierten Laufs (16 MiB).
pub const MIN_SPEICHER_BYTES: u64 = 16 * 1024 * 1024;
/// Standardwert fuer die maximale Prozessanzahl eines isolierten Laufs.
pub const STANDARD_MAX_PROZESSE: u32 = 64;
/// Standardwert fuer das Speicherlimit eines isolierten Laufs (4 GiB).
pub const STANDARD_MAX_SPEICHER_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Unterstuetzte Betriebssystem-Isolationsmechanismen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxPlattform {
    /// Linux-Isolation mit Bubblewrap (`bwrap`), `seccomp` und `cgroup v2`.
    LinuxBwrap,
    /// macOS-Isolation mit Seatbelt (`sandbox-exec`, SBPL deny-default).
    MacosSeatbelt,
    /// Windows-Isolation mit AppContainer-Token, NTFS-ACLs und Job Objects.
    WindowsAppContainer,
}

impl SandboxPlattform {
    /// Liefert die Isolationsplattform des laufenden Betriebssystems.
    #[must_use]
    pub const fn aktuell() -> Option<Self> {
        if cfg!(target_os = "linux") {
            Some(Self::LinuxBwrap)
        } else if cfg!(target_os = "macos") {
            Some(Self::MacosSeatbelt)
        } else if cfg!(target_os = "windows") {
            Some(Self::WindowsAppContainer)
        } else {
            None
        }
    }

    /// Stabiler Bezeichner fuer Protokolle und Diagnosen.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::LinuxBwrap => "linux-bwrap",
            Self::MacosSeatbelt => "macos-seatbelt",
            Self::WindowsAppContainer => "windows-appcontainer",
        }
    }
}

/// Netzwerkmodus innerhalb der Sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxNetz {
    /// Kein Netzwerkzugriff.
    Aus,
    /// Ausschliesslich ausgehende Verbindungen zum Loopback-Egress-Proxy auf `port`.
    NurLoopbackProxy {
        /// TCP-Port des Loopback-Proxys (`1..=65535`).
        port: u16,
    },
    /// Unbeschraenkter Netzwerkzugriff (nur bei expliziter Freigabe).
    Voll,
}

/// Plattformunabhaengige Beschreibung einer Fail-Closed-Sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxPlan {
    /// Arbeitsverzeichnis des Laufs.
    pub arbeitsverzeichnis: PathBuf,
    /// `true` nur fuer eine isolierte schreibbare Staging-Kopie.
    pub arbeitsverzeichnis_schreibbar: bool,
    /// Home-Verzeichnis des Host-Benutzers (wird standardmaessig nicht freigegeben).
    pub home: PathBuf,
    /// Isoliertes, schreibbares Temp-Verzeichnis fuer diesen Lauf.
    pub temp_verzeichnis: PathBuf,
    /// Zusaetzliche nur lesbare Pfade.
    pub nur_lesen: Vec<PathBuf>,
    /// Zusaetzliche schreibbare Pfade.
    pub schreibbar: Vec<PathBuf>,
    /// Explizit ausfuehrbare Programme oder Toolchain-Wurzeln.
    pub ausfuehrbar: Vec<PathBuf>,
    /// Verbotene Pfade (Geheimnisse, Ledger, Host-Konfigurationen).
    pub verbotene_pfade: Vec<PathBuf>,
    /// Unterpfade innerhalb lesender Mounts, die gesperrt bzw. maskiert werden muessen.
    pub maskiert: Vec<PathBuf>,
    /// Gewuenschter Netzwerkmodus.
    pub netz: SandboxNetz,
    /// Maximale Anzahl gleichzeitiger Prozesse (`>= 1`).
    pub max_prozesse: u32,
    /// Maximales Speicherlimit in Bytes (`>= MIN_SPEICHER_BYTES`).
    pub max_speicher_bytes: u64,
}

/// Fehler bei der Validierung eines [`SandboxPlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxPlanFehler {
    /// Ein Pflicht- oder Listenpfad ist leer.
    PfadLeer(&'static str),
    /// Ein Pfad ist nicht absolut (weder POSIX `/...` noch Windows-Laufwerk `C:\...`).
    NichtAbsolut(&'static str, PathBuf),
    /// Ein Pfad enthaelt eine `..`-Komponente.
    ElternKomponente(&'static str, PathBuf),
    /// Ein Pfad enthaelt verbotene Steuerzeichen (`\0`, `\r`, `\n`).
    Steuerzeichen(&'static str, PathBuf),
    /// Das Arbeitsverzeichnis darf nicht die Dateisystemwurzel sein.
    ArbeitsverzeichnisWurzel,
    /// Das Arbeitsverzeichnis darf nicht das Home-Verzeichnis selbst sein.
    ArbeitsverzeichnisIstHome(PathBuf),
    /// Ein freigegebener Pfad kollidiert mit einem verbotenen Pfad.
    VerbotenerPfad {
        /// Der kollidierende freigegebene Pfad.
        pfad: PathBuf,
        /// Der betroffene verbotene Pfad.
        verboten: PathBuf,
    },
    /// Eine Maske liegt innerhalb eines direkt schreibbaren Pfades.
    MaskeInSchreibbaremPfad {
        /// Der schreibbare Quellpfad.
        quelle: PathBuf,
        /// Die maskierte Unterstruktur.
        pfad: PathBuf,
    },
    /// Der Loopback-Proxy-Port ist 0.
    UngueltigerProxyPort,
    /// Ein Ressourcenlimit unterschreitet das Sicherheitsminimum.
    UngueltigeGrenze(&'static str),
}

impl fmt::Display for SandboxPlanFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PfadLeer(feld) => write!(f, "Sandbox-Plan: Pfad in `{feld}` ist leer"),
            Self::NichtAbsolut(feld, p) => {
                write!(
                    f,
                    "Sandbox-Plan: Pfad in `{feld}` ist nicht absolut: {}",
                    p.display()
                )
            }
            Self::ElternKomponente(feld, p) => {
                write!(
                    f,
                    "Sandbox-Plan: Pfad in `{feld}` enthaelt `..`: {}",
                    p.display()
                )
            }
            Self::Steuerzeichen(feld, p) => {
                write!(
                    f,
                    "Sandbox-Plan: Pfad in `{feld}` enthaelt Steuerzeichen: {}",
                    p.display()
                )
            }
            Self::ArbeitsverzeichnisWurzel => {
                write!(
                    f,
                    "Sandbox-Plan: Arbeitsverzeichnis darf nicht die Wurzel sein"
                )
            }
            Self::ArbeitsverzeichnisIstHome(p) => {
                write!(
                    f,
                    "Sandbox-Plan: Arbeitsverzeichnis darf nicht home selbst sein: {}",
                    p.display()
                )
            }
            Self::VerbotenerPfad { pfad, verboten } => {
                write!(
                    f,
                    "Sandbox-Plan: Pfad {} kollidiert mit verbotenem Pfad {}",
                    pfad.display(),
                    verboten.display()
                )
            }
            Self::MaskeInSchreibbaremPfad { quelle, pfad } => {
                write!(
                    f,
                    "Sandbox-Plan: Maske {} liegt im schreibbaren Pfad {}",
                    pfad.display(),
                    quelle.display()
                )
            }
            Self::UngueltigerProxyPort => {
                write!(f, "Sandbox-Plan: Loopback-Proxy-Port darf nicht 0 sein")
            }
            Self::UngueltigeGrenze(feld) => {
                write!(f, "Sandbox-Plan: ungueltige Ressourcengrenze `{feld}`")
            }
        }
    }
}

impl std::error::Error for SandboxPlanFehler {}

impl SandboxPlan {
    /// Erzeugt einen restriktiven Basisplan ohne Netzwerk und mit schreibgeschuetztem Workspace.
    #[must_use]
    pub fn neu(arbeitsverzeichnis: PathBuf, home: PathBuf, temp_verzeichnis: PathBuf) -> Self {
        Self {
            arbeitsverzeichnis,
            arbeitsverzeichnis_schreibbar: false,
            home,
            temp_verzeichnis,
            nur_lesen: Vec::new(),
            schreibbar: Vec::new(),
            ausfuehrbar: Vec::new(),
            verbotene_pfade: Vec::new(),
            maskiert: Vec::new(),
            netz: SandboxNetz::Aus,
            max_prozesse: STANDARD_MAX_PROZESSE,
            max_speicher_bytes: STANDARD_MAX_SPEICHER_BYTES,
        }
    }

    /// Prueft alle Sicherheitsinvarianten des Plans (fail-closed).
    ///
    /// # Errors
    /// Gibt [`SandboxPlanFehler`] zurueck, sobald ein Pfad, eine Ueberlappung,
    /// der Proxy-Port oder ein Ressourcenlimit die Invarianten verletzt.
    pub fn pruefen(&self) -> Result<(), SandboxPlanFehler> {
        pruefe_einzelpfad("arbeitsverzeichnis", &self.arbeitsverzeichnis)?;
        pruefe_einzelpfad("home", &self.home)?;
        pruefe_einzelpfad("temp_verzeichnis", &self.temp_verzeichnis)?;

        if ist_wurzel(&self.arbeitsverzeichnis) {
            return Err(SandboxPlanFehler::ArbeitsverzeichnisWurzel);
        }
        if pfade_gleich(&self.arbeitsverzeichnis, &self.home, false) {
            return Err(SandboxPlanFehler::ArbeitsverzeichnisIstHome(
                self.arbeitsverzeichnis.clone(),
            ));
        }

        for p in &self.nur_lesen {
            pruefe_einzelpfad("nur_lesen", p)?;
        }
        for p in &self.schreibbar {
            pruefe_einzelpfad("schreibbar", p)?;
        }
        for p in &self.ausfuehrbar {
            pruefe_einzelpfad("ausfuehrbar", p)?;
        }
        for p in &self.verbotene_pfade {
            pruefe_einzelpfad("verbotene_pfade", p)?;
        }
        for p in &self.maskiert {
            pruefe_einzelpfad("maskiert", p)?;
        }

        if let SandboxNetz::NurLoopbackProxy { port: 0 } = self.netz {
            return Err(SandboxPlanFehler::UngueltigerProxyPort);
        }
        if self.max_prozesse == 0 {
            return Err(SandboxPlanFehler::UngueltigeGrenze("max_prozesse"));
        }
        if self.max_speicher_bytes < MIN_SPEICHER_BYTES {
            return Err(SandboxPlanFehler::UngueltigeGrenze("max_speicher_bytes"));
        }

        let freigegeben = self.alle_freigegebenen_pfade();
        for pfad in &freigegeben {
            for verboten in &self.verbotene_pfade {
                if pfad_ueberlappt(pfad, verboten, false) {
                    return Err(SandboxPlanFehler::VerbotenerPfad {
                        pfad: (*pfad).clone(),
                        verboten: verboten.clone(),
                    });
                }
            }
        }

        let schreibbar = self.alle_schreibbaren_pfade();
        for quelle in &schreibbar {
            for maske in &self.maskiert {
                if pfad_ueberlappt(quelle, maske, false) {
                    return Err(SandboxPlanFehler::MaskeInSchreibbaremPfad {
                        quelle: (*quelle).clone(),
                        pfad: maske.clone(),
                    });
                }
            }
        }

        Ok(())
    }

    /// Liefert alle lesend, schreibend oder ausfuehrbar freigegebenen Pfade.
    #[must_use]
    pub fn alle_freigegebenen_pfade(&self) -> Vec<&PathBuf> {
        let mut pfade = vec![&self.arbeitsverzeichnis, &self.temp_verzeichnis];
        pfade.extend(self.nur_lesen.iter());
        pfade.extend(self.schreibbar.iter());
        pfade.extend(self.ausfuehrbar.iter());
        pfade
    }

    /// Liefert alle direkt schreibbaren Pfade.
    #[must_use]
    pub fn alle_schreibbaren_pfade(&self) -> Vec<&PathBuf> {
        let mut pfade = vec![&self.temp_verzeichnis];
        if self.arbeitsverzeichnis_schreibbar {
            pfade.push(&self.arbeitsverzeichnis);
        }
        pfade.extend(self.schreibbar.iter());
        pfade
    }
}

/// Prueft, ob ein Pfad entweder POSIX-absolut (`/…`) oder Windows-Laufwerks-absolut
/// (`C:\…` bzw. `C:/…`) ist. Ermoeglicht Windows-Pfadtests auch unter Linux.
#[must_use]
pub fn ist_plausibel_absolut(pfad: &Path) -> bool {
    let text = pfad.to_string_lossy();
    let bytes = text.as_bytes();
    if bytes.starts_with(b"/") {
        return true;
    }
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return true;
    }
    // UNC-Pfade (\\server\share) gelten hier als absolut, werden von AppContainer
    // aber explizit als unsicher abgewiesen.
    bytes.starts_with(b"\\\\")
}

/// Prueft, ob `a` und `b` identisch sind oder einer der beiden ein Vorfahre des anderen ist.
///
/// Mit `case_insensitive = true` wird Gross-/Kleinschreibung ignoriert (Windows NTFS).
#[must_use]
pub fn pfad_ueberlappt(a: &Path, b: &Path, case_insensitive: bool) -> bool {
    let ka = pfad_komponenten(a, case_insensitive);
    let kb = pfad_komponenten(b, case_insensitive);
    if ka.is_empty() || kb.is_empty() {
        return false;
    }
    ka.starts_with(&kb) || kb.starts_with(&ka)
}

/// Prueft komponentenweise Pfadgleichheit (optional ohne Gross-/Kleinschreibung).
#[must_use]
pub fn pfade_gleich(a: &Path, b: &Path, case_insensitive: bool) -> bool {
    pfad_komponenten(a, case_insensitive) == pfad_komponenten(b, case_insensitive)
}

fn pruefe_einzelpfad(feld: &'static str, pfad: &Path) -> Result<(), SandboxPlanFehler> {
    let text = pfad.to_string_lossy();
    if text.is_empty() {
        return Err(SandboxPlanFehler::PfadLeer(feld));
    }
    if text.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err(SandboxPlanFehler::Steuerzeichen(feld, pfad.to_path_buf()));
    }
    if !ist_plausibel_absolut(pfad) {
        return Err(SandboxPlanFehler::NichtAbsolut(feld, pfad.to_path_buf()));
    }
    if pfad_komponenten(pfad, false).iter().any(|k| k == "..") {
        return Err(SandboxPlanFehler::ElternKomponente(
            feld,
            pfad.to_path_buf(),
        ));
    }
    Ok(())
}

fn ist_wurzel(pfad: &Path) -> bool {
    let komp = pfad_komponenten(pfad, false);
    if komp.is_empty() {
        return true;
    }
    // Windows-Laufwerkswurzel z. B. ["c:"] oder ["C:"].
    if komp.len() == 1 && komp[0].len() == 2 && komp[0].as_bytes()[1] == b':' {
        return true;
    }
    false
}

fn pfad_komponenten(pfad: &Path, case_insensitive: bool) -> Vec<String> {
    let roh = pfad.to_string_lossy();
    let mut teile = Vec::new();
    for teil in roh.split(['/', '\\']) {
        if teil.is_empty() || teil == "." {
            continue;
        }
        if case_insensitive {
            teile.push(teil.to_ascii_lowercase());
        } else {
            teile.push(teil.to_owned());
        }
    }
    teile
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        MIN_SPEICHER_BYTES, SandboxNetz, SandboxPlan, SandboxPlanFehler, SandboxPlattform,
        ist_plausibel_absolut, pfad_ueberlappt,
    };

    fn basis_plan() -> SandboxPlan {
        SandboxPlan::neu(
            PathBuf::from("/work/projekt"),
            PathBuf::from("/home/alice"),
            PathBuf::from("/tmp/kalnor-run-1"),
        )
    }

    #[test]
    fn plattform_aktuell_hat_stabilen_namen() {
        let p = SandboxPlattform::aktuell();
        if cfg!(target_os = "linux") {
            assert_eq!(p, Some(SandboxPlattform::LinuxBwrap));
            assert_eq!(p.unwrap().name(), "linux-bwrap");
        } else if cfg!(target_os = "macos") {
            assert_eq!(p, Some(SandboxPlattform::MacosSeatbelt));
        } else if cfg!(target_os = "windows") {
            assert_eq!(p, Some(SandboxPlattform::WindowsAppContainer));
        }
    }

    #[test]
    fn gueltiger_plan_passiert_pruefung() {
        let mut plan = basis_plan();
        plan.ausfuehrbar.push(PathBuf::from("/usr/bin/git"));
        plan.verbotene_pfade
            .push(PathBuf::from("/home/alice/.config/kalnor/secrets"));
        plan.maskiert.push(PathBuf::from("/work/projekt/.env"));
        plan.netz = SandboxNetz::NurLoopbackProxy { port: 43210 };
        assert!(plan.pruefen().is_ok());
    }

    #[test]
    fn lehnt_relative_pfade_eltern_steuerzeichen_wurzel_und_home_ab() {
        let mut relativ = basis_plan();
        relativ.nur_lesen.push(PathBuf::from("rel/pfad"));
        assert!(matches!(
            relativ.pruefen(),
            Err(SandboxPlanFehler::NichtAbsolut("nur_lesen", _))
        ));

        let mut eltern = basis_plan();
        eltern.nur_lesen.push(PathBuf::from("/work/../etc/passwd"));
        assert!(matches!(
            eltern.pruefen(),
            Err(SandboxPlanFehler::ElternKomponente("nur_lesen", _))
        ));

        let mut steuer = basis_plan();
        steuer.nur_lesen.push(PathBuf::from("/work/a\nb"));
        assert!(matches!(
            steuer.pruefen(),
            Err(SandboxPlanFehler::Steuerzeichen("nur_lesen", _))
        ));

        let mut wurzel = basis_plan();
        wurzel.arbeitsverzeichnis = PathBuf::from("/");
        assert_eq!(
            wurzel.pruefen(),
            Err(SandboxPlanFehler::ArbeitsverzeichnisWurzel)
        );

        let mut win_wurzel = basis_plan();
        win_wurzel.arbeitsverzeichnis = PathBuf::from("C:\\");
        assert_eq!(
            win_wurzel.pruefen(),
            Err(SandboxPlanFehler::ArbeitsverzeichnisWurzel)
        );

        let mut home = basis_plan();
        home.arbeitsverzeichnis = PathBuf::from("/home/alice");
        assert!(matches!(
            home.pruefen(),
            Err(SandboxPlanFehler::ArbeitsverzeichnisIstHome(_))
        ));
    }

    #[test]
    fn lehnt_verbotene_ueberlappung_maske_in_schreibpfad_und_grenzen_ab() {
        let mut verboten = basis_plan();
        verboten
            .nur_lesen
            .push(PathBuf::from("/home/alice/.ssh/config"));
        verboten
            .verbotene_pfade
            .push(PathBuf::from("/home/alice/.ssh"));
        assert!(matches!(
            verboten.pruefen(),
            Err(SandboxPlanFehler::VerbotenerPfad { .. })
        ));

        let mut maske = basis_plan();
        maske.arbeitsverzeichnis_schreibbar = true;
        maske.maskiert.push(PathBuf::from("/work/projekt/.env"));
        assert!(matches!(
            maske.pruefen(),
            Err(SandboxPlanFehler::MaskeInSchreibbaremPfad { .. })
        ));

        let mut port0 = basis_plan();
        port0.netz = SandboxNetz::NurLoopbackProxy { port: 0 };
        assert_eq!(
            port0.pruefen(),
            Err(SandboxPlanFehler::UngueltigerProxyPort)
        );

        let mut proc0 = basis_plan();
        proc0.max_prozesse = 0;
        assert_eq!(
            proc0.pruefen(),
            Err(SandboxPlanFehler::UngueltigeGrenze("max_prozesse"))
        );

        let mut mem_klein = basis_plan();
        mem_klein.max_speicher_bytes = MIN_SPEICHER_BYTES - 1;
        assert_eq!(
            mem_klein.pruefen(),
            Err(SandboxPlanFehler::UngueltigeGrenze("max_speicher_bytes"))
        );
    }

    #[test]
    fn erkennt_posix_und_windows_pfade_und_ueberlappung() {
        assert!(ist_plausibel_absolut(Path::new("/usr/bin")));
        assert!(ist_plausibel_absolut(Path::new("C:\\Users\\Alice")));
        assert!(ist_plausibel_absolut(Path::new("c:/work/repo")));
        assert!(!ist_plausibel_absolut(Path::new("work/repo")));

        assert!(pfad_ueberlappt(
            Path::new("/work/a"),
            Path::new("/work/a/b"),
            false
        ));
        assert!(!pfad_ueberlappt(
            Path::new("/work/ab"),
            Path::new("/work/a"),
            false
        ));
        assert!(!pfad_ueberlappt(
            Path::new("C:\\Users\\Alice\\Secrets"),
            Path::new("c:\\users\\alice\\secrets\\key.env"),
            false
        ));
        assert!(pfad_ueberlappt(
            Path::new("C:\\Users\\Alice\\Secrets"),
            Path::new("c:\\users\\alice\\secrets\\key.env"),
            true
        ));
    }
}
