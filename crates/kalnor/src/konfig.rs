//! Datenorte und eingebettete Standardkonfiguration.

use std::path::{Component, Path, PathBuf};

use kalnor_runner::ProzessStat;
use kalnor_sandbox::Vertraulichkeitsklasse;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::fehler::Fehler;

/// Eingebettete Standardkonfiguration aus `config/`, als Rueckfall.
const ROUTING_EINGEBETTET: &str = include_str!("../../../config/routing.start.json");
const VERTRAULICHKEIT_EINGEBETTET: &str = include_str!("../../../config/confidentiality.json");
const PREISE_EINGEBETTET: &str = include_str!("../../../config/prices.v3.json");
const SANDBOX_EINGEBETTET: &str = include_str!("../../../config/sandbox.v1.json");
const KETTEN_EINGEBETTET: &str = include_str!("../../../config/chains.v1.json");
const ROUTER_EINGEBETTET: &str = include_str!("../../../config/router.v1.json");
const PROVIDERS_EINGEBETTET: &str = include_str!("../../../config/providers.v1.json");

/// Datenverzeichnis aus `KALNOR_DATA` oder `~/.local/state/kalnor`. Migriert dabei alte
/// Unterordner (`sitzungen`, `arbeitskopien`); rein lesende Befehle nutzen
/// `daten_verzeichnis_lesend`.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn `HOME` fehlt oder die Migration des Datenordners fehlschlägt.
pub fn daten_verzeichnis() -> Result<PathBuf, Fehler> {
    let pfad = daten_verzeichnis_lesend()?;
    migriere_datenordner(&pfad)?;
    Ok(pfad)
}

/// Wie `daten_verzeichnis`, aber ohne Migration: aendert nichts im Datenordner.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn weder `KALNOR_DATA` noch `HOME` gesetzt ist.
pub fn daten_verzeichnis_lesend() -> Result<PathBuf, Fehler> {
    if let Some(pfad) = std::env::var_os("KALNOR_DATA")
        && !pfad.is_empty()
    {
        return Ok(PathBuf::from(pfad));
    }
    Ok(home_verzeichnis()?
        .join(".local")
        .join("state")
        .join("kalnor"))
}

/// Konfigurationsverzeichnis aus `KALNOR_CONFIG`, `$XDG_CONFIG_HOME/kalnor` (falls absolut)
/// oder `~/.config/kalnor`.
pub fn konfig_verzeichnis() -> Option<PathBuf> {
    konfig_verzeichnis_aus(
        std::env::var_os("KALNOR_CONFIG").as_deref(),
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

fn konfig_verzeichnis_aus(
    kalnor_config: Option<&std::ffi::OsStr>,
    xdg_config_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if let Some(pfad) = kalnor_config
        && !pfad.is_empty()
    {
        return Some(PathBuf::from(pfad));
    }
    if let Some(xdg) = xdg_config_home
        && !xdg.is_empty()
    {
        let basis = PathBuf::from(xdg);
        if basis.is_absolute() {
            return Some(basis.join("kalnor"));
        }
    }
    home.filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".config").join("kalnor"))
}

/// Sucht eine lokale Geheimnisdatei (`keys.env`, `mcp.env`): bevorzugt
/// `KALNOR_CONFIG/secrets/<name>` (bzw. `~/.config/kalnor/secrets/<name>`),
/// faellt waehrend der Uebergangszeit auf `<repo_rueckfall>/secrets/<name>` zurueck.
#[must_use]
pub fn geheimnis_datei(name: &str, repo_rueckfall: Option<&Path>) -> Option<PathBuf> {
    geheimnis_datei_in(konfig_verzeichnis().as_deref(), name, repo_rueckfall)
}

/// Pure Variante von [`geheimnis_datei`] fuer Tests ohne Umgebungsvariablen.
#[must_use]
pub fn geheimnis_datei_in(
    konfig: Option<&Path>,
    name: &str,
    repo_rueckfall: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(pfad) = konfig.map(|k| k.join("secrets").join(name))
        && pfad.is_file()
    {
        return Some(pfad);
    }
    if let Some(pfad) = repo_rueckfall.map(|r| r.join("secrets").join(name))
        && pfad.is_file()
    {
        return Some(pfad);
    }
    None
}

/// Konfigurationsverzeichnis fuer Geheimnisdateien (`keys.env`, `mcp.env`):
/// `KALNOR_CONFIG` hat Vorrang; in Unit-Tests der Bibliothek (`cfg!(test)`) wird
/// ohne gesetztes `KALNOR_CONFIG` nie das echte `~/.config/kalnor` des Entwicklers gelesen.
#[must_use]
pub fn konfig_verzeichnis_fuer_geheimnisse() -> Option<PathBuf> {
    if let Some(pfad) = std::env::var_os("KALNOR_CONFIG")
        && !pfad.is_empty()
    {
        return Some(PathBuf::from(pfad));
    }
    if cfg!(test) {
        return None;
    }
    konfig_verzeichnis_aus(
        None,
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

/// Liest eine `.env`-Datei (`KEY=WERT`, optional `export `, `#`-Kommentare, einfache/doppelte
/// Anfuehrungszeichen). Lehnt Symlinks ab (`symlink_metadata` muss regulaere Datei sein).
#[must_use]
pub fn lese_env_datei(pfad: &Path) -> std::collections::BTreeMap<String, String> {
    kalnor_security::env_codec::read_env_file(pfad)
}

/// Pure Variante von [`anbieter_schluessel`] fuer isolierte Tests:
/// Prozesswert (nicht leer) gewinnt vor `konfig/secrets/keys.env`.
#[must_use]
pub fn anbieter_schluessel_in(
    konfig: Option<&Path>,
    prozess_wert: Option<&str>,
    variable: &str,
) -> Option<String> {
    if let Some(wert) = prozess_wert.filter(|w| !w.is_empty()) {
        return Some(wert.to_owned());
    }
    let pfad = konfig?.join("secrets").join("keys.env");
    lese_env_datei(&pfad)
        .remove(variable)
        .filter(|w| !w.is_empty())
}

/// Liest den Wert einer Anbieter-Schluesselvariable im Elternprozess:
/// zuerst aus der Prozessumgebung, sonst aus `KALNOR_CONFIG/secrets/keys.env`
/// (bzw. `~/.config/kalnor/secrets/keys.env`), ohne `std::env` zu veraendern.
#[must_use]
pub fn anbieter_schluessel(variable: &str) -> Option<String> {
    anbieter_schluessel_in(
        konfig_verzeichnis_fuer_geheimnisse().as_deref(),
        std::env::var(variable).ok().as_deref(),
        variable,
    )
}

/// Liest einen Dienstschluessel (z. B. `FAL_AI`, `BLENDERMCP_TRIPO_API_KEY`):
/// zuerst ueber [`anbieter_schluessel`] (`keys.env`), danach aus `secrets/mcp.env`.
#[must_use]
pub fn dienst_schluessel(variable: &str) -> Option<String> {
    if let Some(wert) = anbieter_schluessel(variable) {
        return Some(wert);
    }
    let pfad = konfig_verzeichnis_fuer_geheimnisse()?
        .join("secrets")
        .join("mcp.env");
    lese_env_datei(&pfad)
        .remove(variable)
        .filter(|w| !w.is_empty())
}

/// Kanonischer Pfad; existiert er nicht, wird der laengste vorhandene Vorfahre
/// aufgeloest und der Rest unveraendert angehaengt.
fn kanonisch_teilweise(pfad: &Path) -> PathBuf {
    let absolut = std::path::absolute(pfad).unwrap_or_else(|_| pfad.to_path_buf());
    let mut rest = Vec::new();
    let mut aktuell = absolut.as_path();
    loop {
        if let Ok(k) = std::fs::canonicalize(aktuell) {
            return rest.iter().rev().fold(k, |p, t| p.join(t));
        }
        match (aktuell.parent(), aktuell.file_name()) {
            (Some(eltern), Some(name)) => {
                rest.push(name.to_os_string());
                aktuell = eltern;
            }
            _ => return absolut,
        }
    }
}

/// Ob einer der Pfade im anderen liegt (oder beide gleich sind).
fn pfade_ueberschneiden(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Geschuetzte Pfade: Datenordner (Ledger, Freigaben), Konfigurationsordner, Repo der
/// Registry (mit `secrets/`) sowie `~/.ssh` und `~/.gnupg`. Weder schreibbar noch
/// lesbar fuer das Modell; sie duerfen in keine Huelle und in kein Schreibverzeichnis.
///
/// # Errors
///
/// Gibt Fehler aus [`daten_verzeichnis`] oder [`geschuetzte_pfade_mit`] zurück.
pub fn geschuetzte_pfade() -> Result<Vec<(String, PathBuf)>, Fehler> {
    geschuetzte_pfade_mit(daten_verzeichnis()?)
}

/// Wie [`geschuetzte_pfade`] mit ausdruecklich genanntem Datenordner.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn eine eingerichtete `catalog.v1.json` ungültig oder unlesbar ist.
pub fn geschuetzte_pfade_mit(daten: PathBuf) -> Result<Vec<(String, PathBuf)>, Fehler> {
    let mut g: Vec<(String, PathBuf)> = vec![("Datenordner (KALNOR_DATA)".to_owned(), daten)];
    if let Some(k) = konfig_verzeichnis() {
        g.push(("Configuration directory (KALNOR_CONFIG)".to_owned(), k));
    }
    // Fail-closed: eine vorhandene, aber ungueltige oder unlesbare `catalog.v1.json` ist ein
    // Fehler (die Registry koennte sonst unbemerkt ungeschuetzt bleiben); nur "nicht
    // eingerichtet" laesst sie weg. Geschuetzt wird gezielt `secrets/` statt des gesamten
    // Code-Repos, damit `kalnor` selbst als Arbeitsordner waehlbar bleibt.
    if std::env::var_os("HOME").is_some_and(|h| !h.is_empty())
        && let Some(p) = crate::katalog::KatalogPfade::laden_wenn_eingerichtet()?
    {
        g.push((
            "Registry secrets directory (secrets/)".to_owned(),
            p.repo.join("secrets"),
        ));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        let home = PathBuf::from(home);
        g.push(("~/.ssh".to_owned(), home.join(".ssh")));
        g.push(("~/.gnupg".to_owned(), home.join(".gnupg")));
        // Verlaeufe und Konfiguration von claude: in der Huelle von claude liegt dort nur
        // die eigene Sitzungsablage; der echte Verlauf der interaktiven Sitzungen nie.
        g.push((
            "~/.claude/projects".to_owned(),
            home.join(".claude").join("projects"),
        ));
        g.push(("~/.claude.json".to_owned(), home.join(".claude.json")));
        // Verlaeufe und Konfiguration von agy: in der Huelle liegen dort nur die eigene
        // Sitzungsablage und die ephemere mcp_config.json.
        g.push((
            "~/.gemini/antigravity-cli".to_owned(),
            home.join(".gemini").join("antigravity-cli"),
        ));
        g.push((
            "~/.gemini/config".to_owned(),
            home.join(".gemini").join("config"),
        ));
    }
    Ok(g)
}

/// Prueft, dass sich keiner der Pfade mit etwas Geschuetztem ueberschneidet (kanonisch,
/// in beide Richtungen: gleich, darin oder darueber).
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn sich ein Pfad mit einem geschützten Pfad überschneidet.
pub fn ueberschneidung_pruefen(
    pfade: &[(String, PathBuf)],
    geschuetzt: &[(String, PathBuf)],
    was: &str,
) -> Result<(), Fehler> {
    for (name, g) in geschuetzt {
        let g = kanonisch_teilweise(g);
        for (pname, p) in pfade {
            let p = kanonisch_teilweise(p);
            if pfade_ueberschneiden(&g, &p) {
                return Err(Fehler::Bedienung(format!(
                    "run: {name} {} overlaps with {pname} {} ({was}). Data directories, \
                     configuration, and secrets must reside outside (KALNOR_DATA, \
                     KALNOR_CONFIG, CODEX_HOME, --cwd)",
                    g.display(),
                    p.display()
                )));
            }
        }
    }
    Ok(())
}

/// Geheimnis-Ordner unter den geschuetzten Pfaden: `secrets/` von
/// `KALNOR_CONFIG` und Registry-Repo, `~/.ssh`, `~/.gnupg` (nicht das ganze
/// Repo: git legt dort legitime Hardlinks an).
fn geheimnis_ordner(geschuetzt: &[(String, PathBuf)]) -> Vec<PathBuf> {
    geschuetzt
        .iter()
        .filter_map(|(name, pfad)| {
            if name.starts_with("Registry repository")
                || name.starts_with("Configuration directory")
            {
                Some(pfad.join("secrets"))
            } else if name.contains("secrets directory") || name == "~/.ssh" || name == "~/.gnupg" {
                Some(pfad.clone())
            } else {
                None
            }
        })
        .collect()
}

/// Lehnt eine Quelle ab, unter der ein Geheimnis-Ordner eine regulaere Datei mit `st_nlink > 1`
/// enthaelt: ein Hardlink an anderer Stelle der Quelle liesse sich nach dem Ausblenden des
/// Ordners weiter lesen (und die Maske kennt ihn nicht).
fn hardlinks_pruefen(
    pname: &str,
    quelle: &Path,
    geschuetzt: &[(String, PathBuf)],
) -> Result<(), Fehler> {
    use std::os::unix::fs::MetadataExt as _;
    for ordner in geheimnis_ordner(geschuetzt) {
        let ordner = kanonisch_teilweise(&ordner);
        if ordner == quelle || !ordner.starts_with(quelle) {
            continue;
        }
        let mut offen = vec![ordner];
        while let Some(dir) = offen.pop() {
            let Ok(eintraege) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in eintraege.flatten() {
                let Ok(meta) = e.path().symlink_metadata() else {
                    continue;
                };
                if meta.is_dir() {
                    offen.push(e.path());
                } else if meta.is_file() && meta.nlink() > 1 {
                    return Err(Fehler::Bedienung(format!(
                        "run: {pname} {} contains {}, a file in a secrets directory with \
                         multiple hard links (st_nlink {}); it would remain readable under the other name. \
                         Remove the hard link or choose a different directory",
                        quelle.display(),
                        e.path().display(),
                        meta.nlink()
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Prueft Quellen, die in die Huelle gebunden werden (Arbeitsverzeichnis, Binds, Programme,
/// Systempfade). Abgelehnt wird nur, was geschuetzt oder darin liegt (kanonisch): so bliebe
/// etwa das Registry-Repo selbst der Kern des Ordners. Enthaelt eine Quelle dagegen einen
/// geschuetzten Pfad (etwa `~/dev` das Registry-Repo mit `secrets/`), ist das erlaubt: die
/// Huelle blendet ihn aus (`LeseSandbox::ausblenden`, siehe `codex::huelle_quellen_pruefen`).
/// Mit `home_ausschliessen` wird zusaetzlich eine Quelle abgelehnt, die `$HOME` selbst
/// oder einen Vorfahren davon darstellt: Home wird in der Huelle verdeckt, der Bind der Quelle
/// kaeme aber danach und machte alles darin sichtbar, was nicht ausdruecklich geschuetzt ist.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn eine Quelle in einem geschützten Pfad liegt
/// oder (bei `home_ausschliessen`) `$HOME` umfasst.
pub fn bindquellen_pruefen(
    quellen: &[(String, PathBuf)],
    geschuetzt: &[(String, PathBuf)],
    home_ausschliessen: bool,
    was: &str,
) -> Result<(), Fehler> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| kanonisch_teilweise(Path::new(&h)));
    for (pname, p) in quellen {
        let pk = kanonisch_teilweise(p);
        for (name, g) in geschuetzt {
            let gk = kanonisch_teilweise(g);
            if pk.starts_with(&gk) {
                return Err(Fehler::Bedienung(format!(
                    "run: {pname} {} overlaps with {name} {}: it lies inside or equals it \
                     ({was}). A directory may only contain protected paths (which are hidden), \
                     never reside inside them (KALNOR_DATA, KALNOR_CONFIG, CODEX_HOME, --cwd)",
                    pk.display(),
                    gk.display()
                )));
            }
        }
        // Quellen mit verstecktem Teil unter HOME (`~/.claude`, `~/.config`) sind Konfigurations-
        // orte: dort gilt weiter die strikte Regel, auch das blosse Enthalten ist abgelehnt.
        if let Some(h) = home.as_ref()
            && let Ok(rest) = pk.strip_prefix(h)
            && rest
                .components()
                .any(|c| matches!(c, Component::Normal(n) if n.to_string_lossy().starts_with('.')))
        {
            for (name, g) in geschuetzt {
                let gk = kanonisch_teilweise(g);
                if gk.starts_with(&pk) {
                    return Err(Fehler::Bedienung(format!(
                        "run: {pname} {} overlaps with {name} {}: the source lies inside a \
                         hidden directory under $HOME and contains protected paths; masking does not \
                         apply there ({was})",
                        pk.display(),
                        gk.display()
                    )));
                }
            }
        }
        hardlinks_pruefen(pname, &pk, geschuetzt)?;
        if let Some(h) = home.as_ref().filter(|_| home_ausschliessen)
            && h.starts_with(&pk)
        {
            return Err(Fehler::Bedienung(format!(
                "run: {pname} {} overlaps with $HOME {}: it is Home itself or contains \
                 it ({was}). Home remains hidden inside the sandbox; choose a subdirectory beneath it",
                pk.display(),
                h.display()
            )));
        }
    }
    Ok(())
}

/// Prueft, dass sich nichts Geschuetztes mit dem ueberschneidet, was das Modell
/// schreiben kann: Arbeitsverzeichnis, `/tmp`, `/var/tmp`, `/dev/shm`, `$TMPDIR`.
/// Gilt fuer jeden Start mit MCP-Broker (CLI, Chat und Arbeitsflaeche starten alle
/// ueber `kalnor run`; die Arbeitsflaeche prueft zusaetzlich vorab).
///
/// Das Arbeitsverzeichnis darf Geschuetztes enthalten (die Huelle blendet es aus, es ist nie
/// schreibbar), aber nicht darin liegen. Die Temp-Ordner gelten weiter in beide Richtungen.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn geschützte Pfade nicht ermittelt werden können oder
/// eine Schreibwurzel gegen die Schutzregeln verstößt.
pub fn schreibwurzeln_pruefen(cwd: &Path) -> Result<(), Fehler> {
    let geschuetzt = geschuetzte_pfade()?;
    bindquellen_pruefen(
        &[("Arbeitsverzeichnis".to_owned(), cwd.to_path_buf())],
        &geschuetzt,
        true,
        "the model could forge approvals or read secrets there",
    )?;
    let mut schreibbar: Vec<(String, PathBuf)> = vec![
        ("/tmp".to_owned(), PathBuf::from("/tmp")),
        ("/var/tmp".to_owned(), PathBuf::from("/var/tmp")),
        ("/dev/shm".to_owned(), PathBuf::from("/dev/shm")),
    ];
    if let Some(t) = std::env::var_os("TMPDIR").filter(|t| !t.is_empty()) {
        schreibbar.push(("$TMPDIR".to_owned(), PathBuf::from(t)));
    }
    ueberschneidung_pruefen(
        &schreibbar,
        &geschuetzt,
        "the model could forge approvals or read secrets there",
    )
}

/// Liefert `config/routing.start.json`, bevorzugt aus dem Konfigurationsverzeichnis.
pub fn routing_start() -> String {
    lies_konfig("routing.start.json").unwrap_or_else(|| ROUTING_EINGEBETTET.to_owned())
}

/// Liefert die Vertraulichkeits-Konfiguration, bevorzugt aus dem Konfigurationsverzeichnis.
pub fn vertraulichkeit() -> String {
    lies_konfig_mit_rueckfall("confidentiality.json", "vertraulichkeit.json")
        .unwrap_or_else(|| VERTRAULICHKEIT_EINGEBETTET.to_owned())
}

/// Liefert die Preistabelle, bevorzugt aus dem Konfigurationsverzeichnis.
pub fn preise() -> String {
    lies_konfig_mit_rueckfall("prices.v3.json", "preise.v3.json")
        .unwrap_or_else(|| PREISE_EINGEBETTET.to_owned())
}

/// Geladene Preistabelle der Konfiguration, ergaenzt um die Inline-Preise eigener Anbieter
/// aus `providers.v1.json` (Anbieter P4). Alle Kosten-, Gate- und Berichtspfade laden die
/// Tabelle hierueber, damit Preise eigener Anbieter ueberall gelten.
///
/// # Errors
///
/// Gibt [`kalnor_ledger::preise::PreisFehler`] zurück, wenn die Preistabelle ungültig ist.
pub fn preise_geladen()
-> Result<kalnor_ledger::preise::PreisTabelle, kalnor_ledger::preise::PreisFehler> {
    let mut tabelle = kalnor_ledger::preise::laden(&preise())?;
    crate::backend::eigene_preise_ergaenzen(&mut tabelle);
    Ok(tabelle)
}

/// Eingebettete Rollenbelegung der Auftragsketten (`config/chains.v1.json`).
#[must_use]
pub fn ketten_eingebettet() -> &'static str {
    KETTEN_EINGEBETTET
}

/// Liest eine Datei aus dem Konfigurationsverzeichnis; `None`, wenn sie fehlt.
/// Anders als die uebrigen Konfigurationen faellt ein vorhandener, aber nicht
/// lesbarer Override nicht still auf den Standard zurueck.
///
/// # Errors
///
/// Gibt I/O-Fehler außer `NotFound` beim Lesen von `chains.v1.json` zurück.
pub fn ketten_override() -> Result<Option<String>, std::io::Error> {
    let Some(ordner) = konfig_verzeichnis_fuer_geheimnisse() else {
        return Ok(None);
    };
    match std::fs::read_to_string(ordner.join("chains.v1.json")) {
        Ok(text) => Ok(Some(text)),
        Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(fehler) => Err(fehler),
    }
}

/// Eingebettete Router-Politik der Auftragsketten (`config/router.v1.json`).
#[must_use]
pub fn router_eingebettet() -> &'static str {
    ROUTER_EINGEBETTET
}

/// Liest `router.v1.json` aus dem Konfigurationsverzeichnis; `None`, wenn sie fehlt.
/// Wie [`ketten_override`] faellt ein vorhandener, aber nicht lesbarer Override
/// nicht still auf den Standard zurueck.
///
/// # Errors
///
/// Gibt I/O-Fehler außer `NotFound` beim Lesen von `router.v1.json` zurück.
pub fn router_override() -> Result<Option<String>, std::io::Error> {
    router_override_in(konfig_verzeichnis_fuer_geheimnisse().as_deref())
}

fn router_override_in(ordner: Option<&Path>) -> Result<Option<String>, std::io::Error> {
    let Some(ordner) = ordner else {
        return Ok(None);
    };
    match std::fs::read_to_string(ordner.join("router.v1.json")) {
        Ok(text) => Ok(Some(text)),
        Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(fehler) => Err(fehler),
    }
}

/// Eingebettete Anbieter-Registry (`config/providers.v1.json`).
#[must_use]
pub fn providers_eingebettet() -> &'static str {
    PROVIDERS_EINGEBETTET
}

/// Liest `providers.v1.json` aus dem Konfigurationsordner; `None`, wenn sie fehlt. Die Datei
/// ergaenzt die eingebettete Registry je `id`. Ein vorhandener, aber nicht lesbarer Override
/// faellt nicht still auf den Standard zurueck.
///
/// # Errors
///
/// Gibt I/O-Fehler außer `NotFound` zurück, wenn die Datei unsicher, zu groß oder unlesbar ist.
pub fn providers_override() -> Result<Option<String>, std::io::Error> {
    let Some(ordner) = konfig_verzeichnis_fuer_geheimnisse() else {
        return Ok(None);
    };
    providers_datei_lesen(&ordner.join("providers.v1.json"))
}

/// Groesse, ab der eine Registry-Datei abgelehnt wird.
const PROVIDERS_MAX_BYTES: u64 = 1_048_576;

/// Liest die Registry-Datei defensiv: nur eine normale Datei (Symlinks auf normale Dateien
/// sind erlaubt; FIFO, Geraete und Verzeichnisse nicht, vor dem Oeffnen und danach erneut
/// geprueft), hoechstens 1 MiB (gelesen mit Grenze, nicht nach der Metadatengroesse), im
/// Besitz des aufrufenden Nutzers und nicht fuer Gruppe oder andere schreibbar. `None`, wenn
/// sie fehlt.
fn providers_datei_lesen(pfad: &Path) -> Result<Option<String>, std::io::Error> {
    use std::io::{Error, ErrorKind, Read};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    match std::fs::metadata(pfad) {
        Ok(meta) if !meta.is_file() => {
            return Err(Error::new(ErrorKind::InvalidData, "not a regular file"));
        }
        Ok(_) => {}
        Err(f) if f.kind() == ErrorKind::NotFound => return Ok(None),
        Err(f) => return Err(f),
    }
    // O_NONBLOCK: ein zwischenzeitlich untergeschobenes FIFO blockiert das Oeffnen nicht.
    let datei = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
        .open(pfad)
    {
        Ok(d) => d,
        Err(f) if f.kind() == ErrorKind::NotFound => return Ok(None),
        Err(f) => return Err(f),
    };
    let meta = datei.metadata()?;
    if !meta.is_file() {
        return Err(Error::new(ErrorKind::InvalidData, "not a regular file"));
    }
    if meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            "file is owned by another user",
        ));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            "file is writable by group or others",
        ));
    }
    let mut text = String::new();
    datei
        .take(PROVIDERS_MAX_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > PROVIDERS_MAX_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "file is larger than 1 MiB",
        ));
    }
    Ok(Some(text))
}

/// Eingebettete Preistabelle als Text (ohne Override), fuer Pruefungen und Tests.
#[must_use]
pub fn preise_eingebettet() -> &'static str {
    PREISE_EINGEBETTET
}

/// Liefert die Sandbox-Konfiguration, bevorzugt aus dem Konfigurationsverzeichnis.
pub fn sandbox_konfiguration() -> String {
    lies_konfig("sandbox.v1.json").unwrap_or_else(|| SANDBOX_EINGEBETTET.to_owned())
}

/// Parst die Toolchain-Pfade aus `sandbox.v1.json`, kanonisiert sie, verwirft
/// nicht vorhandene und lehnt Geheimnis-Orte sowie Home selbst/Vorfahren ab.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn `sandbox.v1.json` ungültig ist, `HOME` fehlt oder
/// ein Toolchain-Pfad gegen die Schutzregeln verstößt.
pub fn toolchain_pfade() -> Result<Vec<PathBuf>, Fehler> {
    let text = sandbox_konfiguration();
    let wert: serde_json::Value = serde_json::from_str(&text)?;
    let roh = wert
        .get("toolchain")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| Fehler::Bedienung("sandbox.v1.json: toolchain missing".to_owned()))?;
    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Fehler::Bedienung("HOME not set".to_owned()))?;
    let daten = daten_verzeichnis().ok();

    let mut eintraege = Vec::new();
    for eintrag in roh {
        let Some(text) = eintrag.as_str() else {
            return Err(Fehler::Bedienung(
                "sandbox.v1.json: toolchain entry is not a string".to_owned(),
            ));
        };
        eintraege.push(text.to_owned());
    }
    pruefe_toolchain(&eintraege, &home, daten.as_deref())
}

/// Prueft Skill-Ordner wie Toolchain-Pfade (kein Home, keine Geheimnis-Orte,
/// keine Kollision mit `KALNOR_DATA`) und liefert die kanonischen Pfade der
/// vorhandenen, die nicht ohnehin im Arbeitsverzeichnis liegen.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn `HOME` fehlt oder ein Skill-Pfad gegen die
/// Schutzregeln verstößt.
pub fn skill_pfade_pruefen(ordner: &[PathBuf], cwd: &Path) -> Result<Vec<PathBuf>, Fehler> {
    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Fehler::Bedienung("HOME not set".to_owned()))?;
    let daten = daten_verzeichnis().ok();
    let cwd_kanonisch = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let eintraege: Vec<String> = ordner
        .iter()
        .map(|pfad| pfad.to_string_lossy().into_owned())
        .collect();
    Ok(pruefe_toolchain(&eintraege, &home, daten.as_deref())?
        .into_iter()
        .filter(|pfad| !pfad.starts_with(&cwd_kanonisch))
        .collect())
}

/// Prueft Toolchain-Eintraege (`~/...` oder absolut) gegen Home und die
/// Datenwurzel und liefert die kanonischen Pfade der vorhandenen.
fn pruefe_toolchain(
    eintraege: &[String],
    home: &Path,
    daten: Option<&Path>,
) -> Result<Vec<PathBuf>, Fehler> {
    let home_kanonisch = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let daten_kanonisch =
        daten.map(|pfad| std::fs::canonicalize(pfad).unwrap_or(pfad.to_path_buf()));
    // Geheimnis-Orte unter Home, jeweils in der Schreibweise des Nutzers und
    // kanonisch (Home kann ein Symlink sein).
    let geheimnisse: Vec<PathBuf> = GEHEIMNIS_ORTE
        .iter()
        .flat_map(|ort| [home.join(ort), home_kanonisch.join(ort)])
        .collect();

    let mut pfade = Vec::new();
    for text in eintraege {
        let expandiert = if let Some(rest) = text.strip_prefix("~/") {
            home.join(rest)
        } else if text == "~" {
            home.to_path_buf()
        } else {
            PathBuf::from(text)
        };
        let kanonisch = match std::fs::canonicalize(&expandiert) {
            Ok(pfad) => pfad,
            Err(_) => continue,
        };
        if let Some(ordner) = SYSTEM_ORDNER
            .iter()
            .find(|ordner| kanonisch.starts_with(ordner) || expandiert.starts_with(ordner))
        {
            return Err(Fehler::Bedienung(format!(
                "sandbox.v1.json: toolchain path is under system directory {ordner}: {text}"
            )));
        }
        // ~/.cargo enthaelt Zugangsdaten (credentials.toml): nur die Ordner
        // bin, registry und git sind einblendbar, nie ~/.cargo selbst.
        for cargo in [home.join(".cargo"), home_kanonisch.join(".cargo")]
            .into_iter()
            .chain(std::fs::canonicalize(home.join(".cargo")))
        {
            if kanonisch == cargo || expandiert == cargo {
                return Err(Fehler::Bedienung(format!(
                    "sandbox.v1.json: toolchain path is ~/.cargo itself: {text}"
                )));
            }
            let unter = kanonisch
                .strip_prefix(&cargo)
                .or_else(|_| expandiert.strip_prefix(&cargo));
            if let Ok(rest) = unter
                && !rest
                    .components()
                    .next()
                    .is_some_and(|teil| CARGO_ERLAUBT.iter().any(|name| teil.as_os_str() == *name))
            {
                return Err(Fehler::Bedienung(format!(
                    "sandbox.v1.json: under ~/.cargo only bin, registry, and git are allowed: {text}"
                )));
            }
        }
        if kanonisch == home_kanonisch || kanonisch == home {
            return Err(Fehler::Bedienung(format!(
                "sandbox.v1.json: toolchain path is Home itself: {text}"
            )));
        }
        if home_kanonisch.starts_with(&kanonisch) || home.starts_with(&kanonisch) {
            return Err(Fehler::Bedienung(format!(
                "sandbox.v1.json: toolchain path is an ancestor of Home: {text}"
            )));
        }
        for daten in daten.iter().copied().chain(daten_kanonisch.as_deref()) {
            if kanonisch.starts_with(daten) || daten.starts_with(&kanonisch) {
                return Err(Fehler::Bedienung(format!(
                    "sandbox.v1.json: toolchain path collides with KALNOR_DATA: {text}"
                )));
            }
        }
        if enthaelt_geheimnis_komponente(&kanonisch) {
            return Err(Fehler::Bedienung(format!(
                "sandbox.v1.json: toolchain path contains a secrets location: {text}"
            )));
        }
        // Liegt ein Geheimnis-Ort UNTER dem Pfad (z. B. ~/.local wegen
        // ~/.local/share/keyrings) oder ist der Pfad selbst einer, scheitert
        // er auch dann, wenn der Ort nicht existiert.
        if let Some(ort) = geheimnisse
            .iter()
            .find(|ort| ort.starts_with(&kanonisch) || kanonisch.starts_with(ort))
        {
            return Err(Fehler::Bedienung(format!(
                "sandbox.v1.json: toolchain path {text} covers secrets location {}",
                ort.display()
            )));
        }
        pfade.push(kanonisch);
    }
    Ok(pfade)
}

/// Systemordner, unter denen nie ein Toolchain-Pfad liegen darf (Laufzeit-,
/// Kernel-, Geraete-, Konfigurations- und Zustandsdaten, Root-Home).
const SYSTEM_ORDNER: [&str; 7] = ["/run", "/proc", "/sys", "/dev", "/etc", "/var", "/root"];

/// Die einzigen zulaessigen Unterordner von `~/.cargo`.
const CARGO_ERLAUBT: [&str; 3] = ["bin", "registry", "git"];

/// Geheimnis-Orte relativ zu Home; ein Toolchain-Pfad darf keinen davon
/// enthalten, in einem liegen oder ihm gleichen.
const GEHEIMNIS_ORTE: [&str; 11] = [
    ".ssh",
    ".gnupg",
    ".config",
    ".claude",
    ".codex",
    ".aws",
    ".kube",
    ".docker",
    ".password-store",
    ".mozilla",
    ".local/share/keyrings",
];

/// Geheimnis-Bestandteile, die ein Toolchain-Pfad an keiner Stelle haben darf.
const GEHEIMNIS_KOMPONENTEN: [&str; 12] = [
    ".ssh",
    ".gnupg",
    ".config",
    ".claude",
    ".codex",
    ".aws",
    ".kube",
    ".docker",
    ".password-store",
    ".mozilla",
    "keyrings",
    "secrets",
];

fn enthaelt_geheimnis_komponente(pfad: &Path) -> bool {
    pfad.components().any(|komponente| {
        matches!(komponente, Component::Normal(name) if GEHEIMNIS_KOMPONENTEN.iter().any(|geheimnis| name == *geheimnis))
    })
}

/// Liest eine Datei aus dem Konfigurationsverzeichnis, falls vorhanden.
fn lies_konfig(dateiname: &str) -> Option<String> {
    std::fs::read_to_string(konfig_verzeichnis_fuer_geheimnisse()?.join(dateiname)).ok()
}

/// Liest den alten Dateinamen nur, wenn der neue noch nicht existiert.
pub fn konfig_pfad_mit_rueckfall(neu: &str, alt: &str) -> Option<PathBuf> {
    Some(konfig_pfad_in(
        &konfig_verzeichnis_fuer_geheimnisse()?,
        neu,
        alt,
    ))
}

fn konfig_pfad_in(ordner: &Path, neu: &str, alt: &str) -> PathBuf {
    let neuer = ordner.join(neu);
    if !neuer.exists() && ordner.join(alt).exists() {
        eprintln!("Note: deprecated config file {alt}; please rename to {neu}.");
        ordner.join(alt)
    } else {
        neuer
    }
}

/// Liest eine Konfigurationsdatei mit Übergangs-Rückfall auf einen veralteten Dateinamen
/// und normalisiert dabei bekannte alte Schlüsselnamen.
pub fn lies_konfig_mit_rueckfall(neu: &str, alt: &str) -> Option<String> {
    let pfad = konfig_pfad_mit_rueckfall(neu, alt)?;
    let text = std::fs::read_to_string(&pfad).ok()?;
    if pfad.file_name().is_some_and(|name| name == alt) {
        normalisiere_alte_konfig(&text, neu).ok()
    } else {
        Some(text)
    }
}

pub(crate) fn normalisiere_alte_konfig(text: &str, neu: &str) -> Result<String, serde_json::Error> {
    fn umbenennen(wert: serde_json::Value, datei: &str) -> serde_json::Value {
        match wert {
            serde_json::Value::Object(map) => serde_json::Value::Object(
                map.into_iter()
                    .map(|(key, wert)| {
                        let name = match (datei, key.as_str()) {
                            ("confidentiality.json", "standard_klasse") => "default_class",
                            ("confidentiality.json", "projekte") => "projects",
                            ("confidentiality.json", "auftraege") => "tasks",
                            ("prices.v3.json", "quelle") => "source",
                            ("prices.v3.json", "eintraege") => "entries",
                            ("prices.v3.json", "fenster") => "windows",
                            ("catalog.v1.json", "profil") => "profile",
                            ("catalog.v1.json", "server" | "einstufungen") => "servers",
                            ("catalog.v1.json", "liefert_privates") => "provides_private",
                            ("catalog.v1.json", "liefert_fremdes") => "provides_untrusted",
                            ("catalog.v1.json", "kann_senden") => "can_send",
                            _ => &key,
                        }
                        .to_owned();
                        (name, umbenennen(wert, datei))
                    })
                    .collect(),
            ),
            serde_json::Value::Array(liste) => {
                serde_json::Value::Array(liste.into_iter().map(|v| umbenennen(v, datei)).collect())
            }
            serde_json::Value::String(text) => {
                serde_json::Value::String(match (datei, text.as_str()) {
                    ("confidentiality.json", "local-only") => "local".to_owned(),
                    ("confidentiality.json", "abo-cli") => "subscription".to_owned(),
                    ("confidentiality.json", "api-extern") => "external".to_owned(),
                    ("prices.v3.json", "immer") => "always".to_owned(),
                    _ => text,
                })
            }
            anderer => anderer,
        }
    }
    serde_json::to_string(&umbenennen(serde_json::from_str(text)?, neu))
}

/// Migriert alte Datenordner ohne vorhandene neue Ordner zu überschreiben.
fn migriere_datenordner(wurzel: &Path) -> Result<(), Fehler> {
    for (alt, neu) in [("sitzungen", "sessions"), ("arbeitskopien", "worktrees")] {
        let alter = wurzel.join(alt);
        let neuer = wurzel.join(neu);
        if alter.exists() && !neuer.exists() {
            std::fs::rename(&alter, &neuer)?;
        }
    }
    Ok(())
}

/// Aktueller Zeitstempel als RFC 3339 UTC.
#[must_use]
pub fn jetzt_ts() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".to_owned())
}

/// Lease-Owner des CLI-Prozesses: `cli-<pid>-<starttime>`.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn die Prozess-Startzeit nicht gelesen werden kann.
pub fn lease_owner() -> Result<String, Fehler> {
    let pid = std::process::id();
    let startzeit = ProzessStat::lesen(pid)?.startzeit;
    Ok(lease_owner_fuer(pid, startzeit))
}

/// Baut den Lease-Owner-Text `cli-<pid>-<starttime>`.
#[must_use]
pub fn lease_owner_fuer(pid: u32, startzeit: u64) -> String {
    format!("cli-{pid}-{startzeit}")
}

/// Teilt eine kommagetrennte Liste und entfernt leere Eintraege.
#[must_use]
pub fn komma_liste(wert: Option<&str>) -> Vec<String> {
    wert.unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|teil| !teil.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Parst eine Vertraulichkeitsklasse aus ihrem CLI-Namen.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn `wert` keiner bekannten Klasse entspricht.
pub fn klasse_parsen(wert: &str) -> Result<Vertraulichkeitsklasse, Fehler> {
    match wert {
        "local" => Ok(Vertraulichkeitsklasse::LocalOnly),
        "subscription" => Ok(Vertraulichkeitsklasse::AboCli),
        "external" => Ok(Vertraulichkeitsklasse::ApiExtern),
        _ => Err(Fehler::Bedienung(format!(
            "Unknown confidentiality class: {wert}"
        ))),
    }
}

/// Kanonischer CLI-Name einer Vertraulichkeitsklasse (`local`, `subscription`, `external`).
#[must_use]
pub fn klasse_name(klasse: Vertraulichkeitsklasse) -> &'static str {
    match klasse {
        Vertraulichkeitsklasse::LocalOnly => "local",
        Vertraulichkeitsklasse::AboCli => "subscription",
        Vertraulichkeitsklasse::ApiExtern => "external",
    }
}

/// Aufgeloeste Vertraulichkeitsvorgaben fuer einen Arbeitsordner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjektVertraulichkeit {
    /// Verbindliche Untergrenze aus Projekt-/Auftragseintrag oder `sources.json` samt Quelle.
    pub mindest_klasse: Option<(Vertraulichkeitsklasse, String)>,
    /// Optionale Standardklasse (`default_class` in `confidentiality.json`).
    pub standard_klasse: Option<Vertraulichkeitsklasse>,
}

/// Bestimmt die verbindliche Mindestklasse und optionale Standardklasse fuer `cwd_kanonisch`.
/// Prueft zuerst `confidentiality.json` (Auftrag, `<parent>/<name>`, Projektname inkl. Vorfahren),
/// danach die Wissens-Scopes aus `sources.json`.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn die Vertraulichkeitskonfiguration ungültig ist.
pub fn projekt_vertraulichkeit(cwd_kanonisch: &Path) -> Result<ProjektVertraulichkeit, Fehler> {
    let konfiguration = kalnor_sandbox::Konfiguration::laden(&vertraulichkeit())
        .map_err(|fehler| Fehler::Bedienung(format!("Corrupted confidentiality file: {fehler}")))?;
    let mindest_klasse = konfiguration.klasse_fuer_pfad(cwd_kanonisch).or_else(|| {
        crate::wissen::quellen_laden_optional()
            .and_then(|quellen| crate::wissen::scope_mindestklasse_aus(&quellen, cwd_kanonisch))
    });
    Ok(ProjektVertraulichkeit {
        mindest_klasse,
        standard_klasse: konfiguration.standard_klasse,
    })
}

/// Parst einen RFC-3339-Zeitstempel.
///
/// # Errors
///
/// Gibt einen Fehler zurück, wenn `wert` kein gültiger RFC-3339-Zeitstempel ist.
pub fn parse_ts(wert: &str) -> Result<OffsetDateTime, Fehler> {
    OffsetDateTime::parse(wert, &Rfc3339).map_err(Fehler::from)
}

fn home_verzeichnis() -> Result<PathBuf, Fehler> {
    std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Fehler::Bedienung("HOME is not set; specify KALNOR_DATA".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::{
        jetzt_ts, kanonisch_teilweise, klasse_parsen, komma_liste, pfade_ueberschneiden,
        pruefe_toolchain,
    };
    use std::path::Path;

    fn eintraege(liste: &[&str]) -> Vec<String> {
        liste.iter().map(|e| (*e).to_owned()).collect()
    }

    #[test]
    fn router_override_fehlend_gelesen_und_unlesbar() {
        // Kein Konfigurationsordner und fehlende Datei: kein Override.
        assert!(super::router_override_in(None).unwrap().is_none());
        let temp = tempfile::tempdir().unwrap();
        assert!(
            super::router_override_in(Some(temp.path()))
                .unwrap()
                .is_none()
        );
        // Vorhandene Datei: Text unveraendert.
        std::fs::write(temp.path().join("router.v1.json"), "{}").unwrap();
        assert_eq!(
            super::router_override_in(Some(temp.path()))
                .unwrap()
                .as_deref(),
            Some("{}")
        );
        // Vorhanden, aber nicht lesbar (hier: ein Ordner): Fehler, kein Rueckfall.
        let temp2 = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp2.path().join("router.v1.json")).unwrap();
        assert!(super::router_override_in(Some(temp2.path())).is_err());
    }

    #[test]
    fn router_eingebettet_ist_die_datei_der_config() {
        assert_eq!(
            super::router_eingebettet(),
            include_str!("../../../config/router.v1.json")
        );
    }

    #[test]
    fn neuer_konfigurationsname_hat_auch_bei_ungueltigem_inhalt_vorrang() {
        let temp = tempfile::tempdir().unwrap();
        let alt = temp.path().join("vertraulichkeit.json");
        let neu = temp.path().join("confidentiality.json");
        std::fs::write(&alt, r#"{"projekte":{},"auftraege":{}}"#).unwrap();
        assert_eq!(
            super::konfig_pfad_in(temp.path(), "confidentiality.json", "vertraulichkeit.json"),
            alt
        );
        std::fs::write(&neu, "ungueltig").unwrap();
        assert_eq!(
            super::konfig_pfad_in(temp.path(), "confidentiality.json", "vertraulichkeit.json"),
            neu
        );
    }

    #[test]
    fn alte_konfiguration_wird_nur_beim_rueckfall_normalisiert() {
        let alt = r#"{"projekte":{"beispiel":"abo-cli"},"auftraege":{}}"#;
        let neu = super::normalisiere_alte_konfig(alt, "confidentiality.json").unwrap();
        let konfig = kalnor_sandbox::Konfiguration::laden(&neu).unwrap();
        assert_eq!(
            konfig.klasse_fuer_projekt("beispiel"),
            Some(kalnor_sandbox::Vertraulichkeitsklasse::AboCli)
        );
        let alt = include_str!("../../../config/prices.v3.json")
            .replace("\"source\"", "\"quelle\"")
            .replace("\"entries\"", "\"eintraege\"")
            .replace("\"windows\"", "\"fenster\"")
            .replace("\"always\"", "\"immer\"");
        assert!(
            kalnor_ledger::preise::laden(
                &super::normalisiere_alte_konfig(&alt, "prices.v3.json").unwrap()
            )
            .is_ok()
        );
        let alt = r#"{"profil":"desktop","server":{"x":{"liefert_privates":false,"liefert_fremdes":true,"kann_senden":false}}}"#;
        let neu: serde_json::Value =
            serde_json::from_str(&super::normalisiere_alte_konfig(alt, "catalog.v1.json").unwrap())
                .unwrap();
        assert_eq!(neu["servers"]["x"]["provides_private"], false);
    }

    #[test]
    fn alte_datenordner_werden_einmalig_migriert() {
        let temp = tempfile::tempdir().unwrap();
        for (alt, neu) in [("sitzungen", "sessions"), ("arbeitskopien", "worktrees")] {
            std::fs::create_dir(temp.path().join(alt)).unwrap();
            std::fs::write(temp.path().join(alt).join("inhalt"), "erhalten").unwrap();
            super::migriere_datenordner(temp.path()).unwrap();
            assert_eq!(
                std::fs::read_to_string(temp.path().join(neu).join("inhalt")).unwrap(),
                "erhalten"
            );
            std::fs::create_dir(temp.path().join(alt)).unwrap();
            super::migriere_datenordner(temp.path()).unwrap();
            assert!(temp.path().join(alt).exists());
        }
    }

    #[test]
    fn toolchain_lehnt_pfad_ab_unter_dem_ein_geheimnis_ort_liegt() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join(".local/share/keyrings")).unwrap();
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        let fehler = pruefe_toolchain(&eintraege(&["~/.local"]), &home, None).unwrap_err();
        assert!(fehler.to_string().contains("secrets location"), "{fehler}");
        // Auch wenn der Ort (noch) nicht existiert.
        let t2 = tempfile::tempdir().unwrap();
        let home2 = t2.path().canonicalize().unwrap();
        std::fs::create_dir_all(home2.join(".local/bin")).unwrap();
        std::fs::create_dir_all(home2.join(".local/share")).unwrap();
        assert!(pruefe_toolchain(&eintraege(&["~/.local"]), &home2, None).is_err());
        assert!(pruefe_toolchain(&eintraege(&["~/.local/share"]), &home2, None).is_err());
        // Ein Geschwisterordner ohne Geheimnis darunter bleibt erlaubt.
        assert_eq!(
            pruefe_toolchain(&eintraege(&["~/.local/bin"]), &home2, None).unwrap(),
            vec![home2.join(".local/bin")]
        );
    }

    #[test]
    fn toolchain_lehnt_jeden_festen_geheimnis_ort_und_darunter_ab() {
        for ort in [
            ".ssh",
            ".gnupg",
            ".config",
            ".claude",
            ".codex",
            ".aws",
            ".kube",
            ".docker",
            ".password-store",
            ".mozilla",
            ".local/share/keyrings",
        ] {
            let t = tempfile::tempdir().unwrap();
            let home = t.path().canonicalize().unwrap();
            std::fs::create_dir_all(home.join(ort).join("unter")).unwrap();
            for eintrag in [format!("~/{ort}"), format!("~/{ort}/unter")] {
                assert!(
                    pruefe_toolchain(std::slice::from_ref(&eintrag), &home, None).is_err(),
                    "{eintrag} wurde nicht abgelehnt"
                );
            }
        }
    }

    #[test]
    fn toolchain_lehnt_home_vorfahren_und_datenwurzel_ab() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap().join("home");
        let daten = home.join(".local/state/kalnor");
        std::fs::create_dir_all(&daten).unwrap();
        std::fs::create_dir_all(home.join(".cargo/bin")).unwrap();
        assert!(pruefe_toolchain(&eintraege(&["~"]), &home, None).is_err());
        let vorfahr = home.parent().unwrap().display().to_string();
        assert!(pruefe_toolchain(&[vorfahr], &home, None).is_err());
        assert!(pruefe_toolchain(&eintraege(&["~/.cargo/bin"]), &home, Some(&daten)).is_ok());
        let fehler = pruefe_toolchain(&eintraege(&["~/.local/state/kalnor"]), &home, Some(&daten))
            .unwrap_err();
        assert!(fehler.to_string().contains("KALNOR_DATA"), "{fehler}");
        // Ein Pfad, unter dem die Datenwurzel liegt, scheitert ebenfalls
        // (bevor die Geheimnis-Liste greift: andere Datenwurzel).
        let daten2 = home.join("projekte/daten");
        std::fs::create_dir_all(&daten2).unwrap();
        assert!(pruefe_toolchain(&eintraege(&["~/projekte"]), &home, Some(&daten2)).is_err());
    }

    #[test]
    fn toolchain_standard_eintraege_sind_erlaubt_und_fehlende_werden_uebersprungen() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join(".rustup")).unwrap();
        std::fs::create_dir_all(home.join(".cargo/bin")).unwrap();
        let pfade = pruefe_toolchain(
            &eintraege(&["~/.rustup", "~/.cargo/bin", "~/.cargo/registry"]),
            &home,
            None,
        )
        .unwrap();
        assert_eq!(pfade, vec![home.join(".rustup"), home.join(".cargo/bin")]);
    }

    #[test]
    fn toolchain_lehnt_systemordner_ab() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        for ordner in [
            "/run",
            "/proc",
            "/sys",
            "/dev",
            "/etc",
            "/var",
            "/root",
            "/proc/self",
            "/sys/kernel",
            "/dev/shm",
            "/var/tmp",
            "/run/user",
        ] {
            if !std::path::Path::new(ordner).exists() {
                continue;
            }
            let fehler = pruefe_toolchain(&eintraege(&[ordner]), &home, None);
            assert!(fehler.is_err(), "{ordner} wurde nicht abgelehnt");
        }
        // /usr bleibt erlaubt (liegt ohnehin immer in der Sicht).
        assert!(pruefe_toolchain(&eintraege(&["/usr/lib"]), &home, None).is_ok());
    }

    #[test]
    fn toolchain_cargo_nur_bin_registry_git() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        for unter in ["bin", "registry", "git", "bin/unter", "registry/src"] {
            std::fs::create_dir_all(home.join(".cargo").join(unter)).unwrap();
        }
        std::fs::create_dir_all(home.join(".cargo/anderes")).unwrap();
        for ok in [
            "~/.cargo/bin",
            "~/.cargo/registry",
            "~/.cargo/git",
            "~/.cargo/bin/unter",
        ] {
            assert!(
                pruefe_toolchain(&eintraege(&[ok]), &home, None).is_ok(),
                "{ok} sollte erlaubt sein"
            );
        }
        for schlecht in ["~/.cargo", "~/.cargo/anderes"] {
            let fehler = pruefe_toolchain(&eintraege(&[schlecht]), &home, None).unwrap_err();
            assert!(
                fehler.to_string().contains(".cargo"),
                "{schlecht}: {fehler}"
            );
        }
        // Auch ueber einen Symlink auf ~/.cargo.
        std::os::unix::fs::symlink(home.join(".cargo"), home.join("cargo-link")).unwrap();
        assert!(pruefe_toolchain(&eintraege(&["~/cargo-link"]), &home, None).is_err());
    }

    #[test]
    fn ueberschneidung_mit_schreibbaren_wurzeln() {
        assert!(pfade_ueberschneiden(Path::new("/a/b"), Path::new("/a")));
        assert!(pfade_ueberschneiden(Path::new("/a"), Path::new("/a/b")));
        assert!(!pfade_ueberschneiden(Path::new("/ab"), Path::new("/a")));
        // Nicht vorhandene Pfade werden ueber den vorhandenen Vorfahren aufgeloest.
        let ort = tempfile::tempdir().unwrap();
        let tief = ort.path().join("gibt/es/nicht");
        let k = kanonisch_teilweise(&tief);
        assert!(k.ends_with("gibt/es/nicht"));
        assert!(k.starts_with(std::fs::canonicalize(ort.path()).unwrap()));
    }

    #[test]
    fn komma_liste_entfernt_leere_teile() {
        assert_eq!(komma_liste(Some("a,b")), vec!["a", "b"]);
        assert_eq!(komma_liste(Some("a,, b, ")), vec!["a", "b"]);
        assert_eq!(komma_liste(None), Vec::<String>::new());
    }

    #[test]
    fn klasse_parsen_kennt_drei_klassen() {
        assert!(klasse_parsen("subscription").is_ok());
        assert!(klasse_parsen("local").is_ok());
        assert!(klasse_parsen("external").is_ok());
        assert!(klasse_parsen("falsch").is_err());
    }

    #[test]
    fn jetzt_ts_ist_rfc3339_mit_z() {
        let ts = jetzt_ts();
        assert!(ts.ends_with('Z'));
        assert!(super::parse_ts(&ts).is_ok());
    }

    #[test]
    fn providers_datei_wird_defensiv_gelesen() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().unwrap();
        let d = temp.path();
        let pfad = d.join("providers.v1.json");
        // fehlt
        assert!(super::providers_datei_lesen(&pfad).unwrap().is_none());
        // normale eigene Datei
        std::fs::write(&pfad, "{}").unwrap();
        std::fs::set_permissions(&pfad, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            super::providers_datei_lesen(&pfad).unwrap().as_deref(),
            Some("{}")
        );
        // Symlink auf normale eigene Datei erlaubt
        let link = d.join("link.json");
        symlink(&pfad, &link).unwrap();
        assert!(super::providers_datei_lesen(&link).unwrap().is_some());
        // g+w und o+w abgelehnt
        for modus in [0o664, 0o646] {
            std::fs::set_permissions(&pfad, std::fs::Permissions::from_mode(modus)).unwrap();
            assert!(super::providers_datei_lesen(&pfad).is_err(), "{modus:o}");
        }
        std::fs::set_permissions(&pfad, std::fs::Permissions::from_mode(0o644)).unwrap();
        // zu gross
        std::fs::write(&pfad, vec![b' '; 1_048_577]).unwrap();
        assert!(super::providers_datei_lesen(&pfad).is_err());
        // Verzeichnis
        let ordner = d.join("ordner.json");
        std::fs::create_dir(&ordner).unwrap();
        assert!(super::providers_datei_lesen(&ordner).is_err());
        // Symlink auf /dev/zero und FIFO blockieren nicht und werden abgelehnt
        let zero = d.join("zero.json");
        symlink("/dev/zero", &zero).unwrap();
        assert!(super::providers_datei_lesen(&zero).is_err());
        let fifo = d.join("fifo.json");
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &fifo,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        assert!(super::providers_datei_lesen(&fifo).is_err());
    }

    #[test]
    fn bindquellen_enthaltenes_geschuetztes_ist_erlaubt_darin_oder_gleich_nicht() {
        let t = tempfile::tempdir().unwrap();
        let w = std::fs::canonicalize(t.path()).unwrap();
        let repo = w.join("dev/host/registry");
        std::fs::create_dir_all(repo.join("secrets")).unwrap();
        std::os::unix::fs::symlink(&repo, w.join("link")).unwrap();
        let geschuetzt = vec![("Registry".to_owned(), repo.clone())];
        let pruefen = |p: std::path::PathBuf| {
            super::bindquellen_pruefen(&[("Quelle".to_owned(), p)], &geschuetzt, false, "Test")
        };
        // Elternordner enthalten das Repo: erlaubt (die Huelle blendet es aus).
        assert!(pruefen(w.join("dev")).is_ok());
        assert!(pruefen(w.join("dev/host")).is_ok());
        // Gleich, darin, oder ueber einen Symlink dorthin: abgelehnt.
        for p in [
            repo.clone(),
            repo.join("secrets"),
            w.join("link"),
            w.join("link/secrets"),
            repo.join("nicht/da"),
        ] {
            let fehler = pruefen(p.clone()).expect_err(&p.display().to_string());
            assert!(fehler.to_string().contains("overlaps"), "{fehler}");
        }
    }

    #[test]
    fn hardlink_in_geheimnis_ordner_lehnt_quelle_ab() {
        let t = tempfile::tempdir().unwrap();
        let w = std::fs::canonicalize(t.path()).unwrap();
        let repo = w.join("dev/registry");
        std::fs::create_dir_all(repo.join("secrets")).unwrap();
        std::fs::create_dir_all(w.join("dev/projekt")).unwrap();
        std::fs::write(repo.join("secrets/keys.env"), "x").unwrap();
        // Ein git-Hardlink ausserhalb von secrets/ ist kein Befund.
        std::fs::write(repo.join("a"), "y").unwrap();
        std::fs::hard_link(repo.join("a"), w.join("dev/projekt/a")).unwrap();
        let geschuetzt = vec![("Registry repository with secrets/".to_owned(), repo.clone())];
        let pruefen = || {
            super::bindquellen_pruefen(
                &[("Quelle".to_owned(), w.join("dev"))],
                &geschuetzt,
                false,
                "Test",
            )
        };
        assert!(pruefen().is_ok());
        std::fs::hard_link(repo.join("secrets/keys.env"), w.join("dev/projekt/k")).unwrap();
        let fehler = pruefen().expect_err("Hardlink");
        assert!(fehler.to_string().contains("hard links"), "{fehler}");
    }

    #[test]
    fn geheimnis_datei_bevorzugt_konfig_vor_repo_rueckfall() {
        let t = tempfile::tempdir().unwrap();
        let konfig = t.path().join("konfig");
        let repo = t.path().join("repo");
        std::fs::create_dir_all(konfig.join("secrets")).unwrap();
        std::fs::create_dir_all(repo.join("secrets")).unwrap();
        assert_eq!(
            super::geheimnis_datei_in(Some(&konfig), "mcp.env", Some(&repo)),
            None
        );
        let alt = repo.join("secrets/mcp.env");
        std::fs::write(&alt, "A=1\n").unwrap();
        assert_eq!(
            super::geheimnis_datei_in(Some(&konfig), "mcp.env", Some(&repo)).as_deref(),
            Some(alt.as_path())
        );
        let neu = konfig.join("secrets/mcp.env");
        std::fs::write(&neu, "A=2\n").unwrap();
        assert_eq!(
            super::geheimnis_datei_in(Some(&konfig), "mcp.env", Some(&repo)).as_deref(),
            Some(neu.as_path())
        );
    }

    #[test]
    fn hardlink_aus_konfig_secrets_lehnt_quelle_ab() {
        let t = tempfile::tempdir().unwrap();
        let w = std::fs::canonicalize(t.path()).unwrap();
        let konfig = w.join("dev/konfig");
        std::fs::create_dir_all(konfig.join("secrets")).unwrap();
        std::fs::create_dir_all(w.join("dev/projekt")).unwrap();
        std::fs::write(konfig.join("secrets/keys.env"), "x").unwrap();
        let geschuetzt = vec![(
            "Configuration directory (KALNOR_CONFIG)".to_owned(),
            konfig.clone(),
        )];
        std::fs::hard_link(konfig.join("secrets/keys.env"), w.join("dev/projekt/k")).unwrap();
        let fehler = super::bindquellen_pruefen(
            &[("Quelle".to_owned(), w.join("dev"))],
            &geschuetzt,
            false,
            "Test",
        )
        .expect_err("Hardlink");
        assert!(fehler.to_string().contains("hard links"), "{fehler}");
    }

    #[test]
    fn anbieter_schluessel_nutzt_keys_env_mit_umgebungsvorrang_und_lehnt_symlink_ab() {
        let t = tempfile::tempdir().unwrap();
        let konfig = t.path().join("konfig");
        std::fs::create_dir_all(konfig.join("secrets")).unwrap();
        let keys = konfig.join("secrets/keys.env");
        std::fs::write(
            &keys,
            "# Kommentar\nDEEPSEEK_API_KEY=\"ds-aus-datei\"\nexport KIMI_API_KEY='km-datei'\nLEER=\n",
        )
        .unwrap();

        // Aus Datei gelesen, wenn Prozessumgebung leer oder ungesetzt.
        assert_eq!(
            super::anbieter_schluessel_in(Some(&konfig), None, "DEEPSEEK_API_KEY").as_deref(),
            Some("ds-aus-datei")
        );
        assert_eq!(
            super::anbieter_schluessel_in(Some(&konfig), Some(""), "KIMI_API_KEY").as_deref(),
            Some("km-datei")
        );
        assert_eq!(
            super::anbieter_schluessel_in(Some(&konfig), None, "LEER"),
            None
        );
        // Nicht-leerer Prozesswert ueberschreibt die Datei.
        assert_eq!(
            super::anbieter_schluessel_in(Some(&konfig), Some("ds-env"), "DEEPSEEK_API_KEY")
                .as_deref(),
            Some("ds-env")
        );

        // Symlink auf keys.env wird abgelehnt (kein Folgen fremder Ziele).
        let ziel = t.path().join("fremd.env");
        std::fs::write(&ziel, "DEEPSEEK_API_KEY=boese\n").unwrap();
        std::fs::remove_file(&keys).unwrap();
        std::os::unix::fs::symlink(&ziel, &keys).unwrap();
        assert_eq!(
            super::anbieter_schluessel_in(Some(&konfig), None, "DEEPSEEK_API_KEY"),
            None
        );
    }

    #[test]
    fn geheimnisordner_der_registry_schuetzt_secrets_aber_erlaubt_code_repo() {
        let t = tempfile::tempdir().unwrap();
        let w = std::fs::canonicalize(t.path()).unwrap();
        let repo = w.join("dev/kalnor");
        let secrets = repo.join("secrets");
        std::fs::create_dir_all(&secrets).unwrap();
        std::fs::write(secrets.join("keys.env"), "x").unwrap();
        std::fs::create_dir_all(repo.join("crates")).unwrap();

        let geschuetzt = vec![(
            "Registry secrets directory (secrets/)".to_owned(),
            secrets.clone(),
        )];
        let pruefen = |p: std::path::PathBuf| {
            super::bindquellen_pruefen(
                &[("Arbeitsverzeichnis".to_owned(), p)],
                &geschuetzt,
                false,
                "Bindquelle",
            )
        };
        assert!(pruefen(repo.clone()).is_ok());
        assert!(pruefen(repo.join("crates")).is_ok());
        assert!(pruefen(secrets.clone()).is_err());

        std::fs::hard_link(secrets.join("keys.env"), repo.join("leak.env")).unwrap();
        let err = pruefen(repo).expect_err("Hardlink auf secrets/ muss abgelehnt werden");
        assert!(err.to_string().contains("hard links"), "{err}");
    }

    #[test]
    fn lese_env_datei_ent_escapt_doppelte_anfuehrungszeichen_und_lehnt_symlinks_ab() {
        let t = tempfile::tempdir().unwrap();
        let env_path = t.path().join("keys.env");
        std::fs::write(
            &env_path,
            concat!(
                "PLAIN=abc123\n",
                "QUOTED=\"a \\\"b\\\" c\\\\d \\\\# $VAR\"\n",
                "SINGLE='lit \\\" \\\\ value'\n",
                "export EXPORTED=\"hello world\"\n",
            ),
        )
        .unwrap();
        let parsed = super::lese_env_datei(&env_path);
        assert_eq!(parsed.get("PLAIN").map(String::as_str), Some("abc123"));
        assert_eq!(
            parsed.get("QUOTED").map(String::as_str),
            Some("a \"b\" c\\d \\# $VAR")
        );
        assert_eq!(
            parsed.get("SINGLE").map(String::as_str),
            Some("lit \\\" \\\\ value")
        );
        assert_eq!(
            parsed.get("EXPORTED").map(String::as_str),
            Some("hello world")
        );

        #[cfg(unix)]
        {
            let link = t.path().join("link.env");
            std::os::unix::fs::symlink(&env_path, &link).unwrap();
            assert!(super::lese_env_datei(&link).is_empty());
        }
    }

    #[test]
    fn konfig_verzeichnis_respektiert_kalnor_config_xdg_und_home() {
        use std::ffi::OsStr;
        use std::path::PathBuf;

        // 1. KALNOR_CONFIG gewinnt vor XDG_CONFIG_HOME und HOME.
        assert_eq!(
            super::konfig_verzeichnis_aus(
                Some(OsStr::new("/custom/kalnor-cfg")),
                Some(OsStr::new("/xdg")),
                Some(OsStr::new("/home/u")),
            ),
            Some(PathBuf::from("/custom/kalnor-cfg"))
        );
        // 2. Absolutes XDG_CONFIG_HOME gewinnt vor HOME.
        assert_eq!(
            super::konfig_verzeichnis_aus(
                Some(OsStr::new("")),
                Some(OsStr::new("/xdg/cfg")),
                Some(OsStr::new("/home/u")),
            ),
            Some(PathBuf::from("/xdg/cfg/kalnor"))
        );
        // 3. Relatives oder leeres XDG_CONFIG_HOME wird laut XDG-Spezifikation ignoriert.
        assert_eq!(
            super::konfig_verzeichnis_aus(
                None,
                Some(OsStr::new("relativ/cfg")),
                Some(OsStr::new("/home/u")),
            ),
            Some(PathBuf::from("/home/u/.config/kalnor"))
        );
        assert_eq!(
            super::konfig_verzeichnis_aus(None, None, Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/kalnor"))
        );
        assert_eq!(super::konfig_verzeichnis_aus(None, None, None), None);
    }
}
