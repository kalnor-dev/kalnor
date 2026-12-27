//! Sicherer Werkzeugkatalog. Nur die ausdrueckliche Pruefung startet Server.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::fehler::Fehler;

/// Einstufung eines Servers nach der Trifecta-Regel.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Einstufung {
    /// Ob keine explizite Einstufung vorlag (dann gelten alle drei Risiken als gesetzt).
    #[serde(skip)]
    pub unbekannt: bool,
    /// Ob der Server private oder vertrauliche Daten liefern kann.
    #[serde(rename = "provides_private")]
    pub liefert_privates: bool,
    /// Ob der Server nicht vertrauenswuerdige Fremddaten liefern kann.
    #[serde(rename = "provides_untrusted")]
    pub liefert_fremdes: bool,
    /// Ob der Server Daten nach aussen senden oder Seiteneffekte ausloesen kann.
    #[serde(rename = "can_send")]
    pub kann_senden: bool,
}

impl Einstufung {
    /// Fehlende Einstufung: der Server gilt als alles drei.
    #[must_use]
    pub fn unbekannt() -> Self {
        Self {
            unbekannt: true,
            liefert_privates: true,
            liefert_fremdes: true,
            kann_senden: true,
        }
    }

    /// Bekannte Einstufung.
    #[must_use]
    pub fn bekannt(privat: bool, fremd: bool, senden: bool) -> Self {
        Self {
            unbekannt: false,
            liefert_privates: privat,
            liefert_fremdes: fremd,
            kann_senden: senden,
        }
    }

    fn aus_konfig(eintrag: Option<&Value>) -> Self {
        let Some(e) = eintrag else {
            return Self::unbekannt();
        };
        let wert = |key| e.get(key).and_then(Value::as_bool);
        match (
            wert("provides_private"),
            wert("provides_untrusted"),
            wert("can_send"),
        ) {
            (Some(p), Some(u), Some(s)) => Self::bekannt(p, u, s),
            _ => Self::unbekannt(),
        }
    }
}

#[derive(Serialize)]
struct Server {
    name: String,
    transport: String,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "note_kurz")]
    note: Option<String>,
    #[serde(serialize_with = "einstufung_serialisieren")]
    #[serde(rename = "classification")]
    einstufung: Einstufung,
    #[serde(rename = "check")]
    pruefung: Pruefung,
}

fn note_kurz<S: serde::Serializer>(note: &Option<String>, s: S) -> Result<S::Ok, S::Error> {
    match note {
        Some(text) => {
            let eins: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut kurz: String = eins.chars().take(200).collect();
            if eins.chars().count() > 200 {
                kurz.push('…');
            }
            s.serialize_str(&kurz)
        }
        None => s.serialize_none(),
    }
}

fn einstufung_serialisieren<S: serde::Serializer>(
    e: &Einstufung,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if e.unbekannt {
        serializer.serialize_str("unknown")
    } else {
        e.serialize(serializer)
    }
}

#[derive(Serialize, Default)]
struct Pruefung {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "tools")]
    werkzeuge: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "read_only")]
    lesend: Option<usize>,
    /// Konfigurationsfehler des Servers (nie Werte aus Geheimnissen).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "error")]
    fehler: Option<String>,
}

/// Ein Skill mit Name, Beschreibung und Ordner.
#[derive(Serialize, Clone, Debug)]
pub struct Skill {
    /// Name des Skills aus dem Frontmatter.
    pub name: String,
    /// Kurzbeschreibung aus dem Frontmatter.
    #[serde(rename = "description")]
    pub beschreibung: String,
    /// Pfad zum Verzeichnis dieses Skills.
    #[serde(skip)]
    pub ordner: PathBuf,
}

#[derive(Serialize)]
struct Abgleich {
    registry: BTreeSet<String>,
    claude: BTreeSet<String>,
    codex: BTreeSet<String>,
    #[serde(rename = "only_claude")]
    nur_claude: BTreeSet<String>,
    #[serde(rename = "only_codex")]
    nur_codex: BTreeSet<String>,
    #[serde(rename = "missing_claude")]
    fehlt_claude: BTreeSet<String>,
    #[serde(rename = "missing_codex")]
    fehlt_codex: BTreeSet<String>,
}

#[derive(Serialize)]
struct Ausgabe {
    #[serde(rename = "servers")]
    server: Vec<Server>,
    skills: Vec<Skill>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "comparison")]
    abgleich: Option<Abgleich>,
}

fn fehler(text: &str) -> Fehler {
    Fehler::Bedienung(text.to_owned())
}

fn json_datei(pfad: &Path, meldung: &str) -> Result<Value, Fehler> {
    let text = std::fs::read_to_string(pfad).map_err(|_| fehler(meldung))?;
    serde_json::from_str(&text).map_err(|_| fehler(meldung))
}

fn expand_home(text: &str, home: &Path) -> String {
    if text == "~" {
        home.to_string_lossy().into_owned()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home.join(rest).to_string_lossy().into_owned()
    } else {
        text.to_owned()
    }
}

fn enthaelt(wert: Option<&Value>, gesucht: &str) -> bool {
    wert.is_some_and(|wert| {
        wert.as_str() == Some(gesucht)
            || wert
                .as_array()
                .is_some_and(|liste| liste.iter().any(|e| e.as_str() == Some(gesucht)))
    })
}

/// Pfade und Konfiguration des Katalogs, ohne die Registry zu lesen.
#[derive(Debug)]
pub struct KatalogPfade {
    /// Home-Verzeichnis des aktuellen Nutzers.
    pub home: PathBuf,
    /// Geladener Inhalt von `catalog.v1.json` (oder `Value::Null`).
    pub konfig: Value,
    /// Aufgeloester Pfad zur `environment.json`-Registry.
    pub registry_pfad: PathBuf,
    /// Woher der Registry-Pfad stammt.
    pub registry_quelle: RegistryQuelle,
    /// Verzeichnis der `environment.json` (`env/` oder `ai/`).
    pub ai: PathBuf,
    /// Elternverzeichnis des Umgebungsordners (typisch das Repo).
    pub repo: PathBuf,
}

/// Quelle des Registry-Pfads: `catalog.v1.json` (`konfig`), `~/.config/aios/repo` (`aios`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryQuelle {
    /// Aus `catalog.v1.json`, `sources.json:env_dir` oder dem Konfigurationsordner.
    Konfig,
    /// Aus dem Uebergangsverweis `~/.config/aios/repo`.
    Aios,
}

impl RegistryQuelle {
    /// Kurzname fuer JSON und Anzeige: `konfig` oder `aios` (ohne Registry: `keine`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Konfig => "konfig",
            Self::Aios => "aios",
        }
    }
}

/// Meldung, wenn weder `catalog.v1.json` noch `~/.config/aios/repo` die Registry nennt.
pub const MELDUNG_REGISTRY_FEHLT: &str =
    "Registry not configured: set the path in settings or in catalog.v1.json (registry)";

/// Ermittelt die aktive `environment.json` eines Repos: bevorzugt `env/environment.json`,
/// sonst `ai/environment.json`.
fn repo_environment_pfad(repo: &Path) -> PathBuf {
    let env_pfad = repo.join("env/environment.json");
    if env_pfad.is_file() {
        env_pfad
    } else {
        repo.join("ai/environment.json")
    }
}

/// Normalisiert einen expliziten `registry`-Pfad aus `catalog.v1.json`:
/// Ordner werden auf `env/environment.json` (bzw. `ai/environment.json`) aufgeloest;
/// ein fehlendes `ai/environment.json` faellt auf ein vorhandenes Geschwister-`env/environment.json` zurueck.
fn normalisiere_registry_pfad(pfad: PathBuf) -> PathBuf {
    if pfad.is_dir() {
        return repo_environment_pfad(&pfad);
    }
    if !pfad.is_file()
        && pfad.file_name().is_some_and(|n| n == "environment.json")
        && let Some(eltern) = pfad.parent()
        && eltern.file_name().is_some_and(|n| n == "ai")
        && let Some(repo) = eltern.parent()
    {
        let env_pfad = repo.join("env/environment.json");
        if env_pfad.is_file() {
            return env_pfad;
        }
    }
    pfad
}

impl KatalogPfade {
    /// Wie [`Self::laden`], aber ohne eingerichtete Registry `Ok(None)` (ungueltige oder
    /// unlesbare Konfiguration bleibt ein Fehler).
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn `HOME` fehlt oder die Katalogkonfiguration unlesbar bzw.
    /// ungueltig ist.
    pub fn laden_wenn_eingerichtet() -> Result<Option<Self>, Fehler> {
        match Self::laden() {
            Ok(pfade) => Ok(Some(pfade)),
            Err(Fehler::Bedienung(t)) if t == MELDUNG_REGISTRY_FEHLT => Ok(None),
            Err(f) => Err(f),
        }
    }

    /// Liest `catalog.v1.json` (fehlt sie, gelten `sources.json:env_dir` und
    /// `<konfig_dir>/environment.json`; ohne Quelle Fehler).
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn `HOME` fehlt, `catalog.v1.json` unlesbar oder ungueltig ist
    /// oder keine Registry-Quelle gefunden wird.
    pub fn laden() -> Result<Self, Fehler> {
        let home = std::env::var_os("HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| fehler("HOME not set"))?;
        let konfig_dir = crate::konfig::konfig_verzeichnis();
        let konfig_pfad =
            crate::konfig::konfig_pfad_mit_rueckfall("catalog.v1.json", "katalog.v1.json")
                .unwrap_or_else(|| home.join(".config/kalnor/catalog.v1.json"));
        // Nur `sources.json:env_dir`, nicht `finde_env_dir`: das fragt selbst den Katalog ab
        // und liefe ohne eingerichtete Registry endlos im Kreis.
        let env_dir = konfig_dir
            .as_deref()
            .and_then(|k| crate::env_sync::sources_env_dir(k, Some(&home)));
        Self::laden_mit(
            &home,
            &konfig_pfad,
            konfig_dir.as_deref(),
            env_dir.as_deref(),
        )
    }

    fn laden_mit(
        home: &Path,
        konfig_pfad: &Path,
        konfig_dir: Option<&Path>,
        env_dir: Option<&Path>,
    ) -> Result<Self, Fehler> {
        let konfig = match std::fs::read_to_string(konfig_pfad) {
            Ok(text) => {
                let text = if konfig_pfad
                    .file_name()
                    .is_some_and(|name| name == "katalog.v1.json")
                {
                    crate::konfig::normalisiere_alte_konfig(&text, "catalog.v1.json")
                        .map_err(|_| fehler("katalog.v1.json is invalid"))?
                } else {
                    text
                };
                serde_json::from_str::<Value>(&text)
                    .map_err(|_| fehler("catalog.v1.json is invalid"))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Null,
            Err(_) => return Err(fehler("Cannot read catalog.v1.json")),
        };
        let (registry_pfad, registry_quelle) =
            if let Some(wert) = konfig.get("registry").and_then(Value::as_str) {
                (
                    normalisiere_registry_pfad(PathBuf::from(expand_home(wert, home))),
                    RegistryQuelle::Konfig,
                )
            } else if let Some(datei) = env_dir
                .map(|dir| dir.join("environment.json"))
                .filter(|p| p.is_file())
            {
                (datei, RegistryQuelle::Konfig)
            } else if let Some(datei) = konfig_dir
                .map(|dir| dir.join("environment.json"))
                .filter(|p| p.is_file())
            {
                (datei, RegistryQuelle::Konfig)
            } else {
                return Err(fehler(MELDUNG_REGISTRY_FEHLT));
            };
        let ai = registry_pfad
            .parent()
            .ok_or_else(|| fehler("Invalid registry path"))?
            .to_path_buf();
        let repo = ai
            .parent()
            .ok_or_else(|| fehler("Invalid registry path"))?
            .to_path_buf();
        Ok(Self {
            home: home.to_path_buf(),
            konfig,
            registry_pfad,
            registry_quelle,
            ai,
            repo,
        })
    }

    /// Ordner, in denen Skills liegen.
    #[must_use]
    pub fn skill_ordner(&self) -> Vec<PathBuf> {
        if let Some(liste) = self.konfig.get("skills").and_then(Value::as_array) {
            liste
                .iter()
                .filter_map(Value::as_str)
                .map(|s| {
                    let p = PathBuf::from(expand_home(s, &self.home));
                    if p.is_absolute() {
                        p
                    } else {
                        self.repo.join(p)
                    }
                })
                .collect()
        } else {
            ["skills", "skills-extern", "skills-claude"]
                .iter()
                .map(|s| self.ai.join(s))
                .collect()
        }
    }

    /// Alle Skills (Name und Beschreibung, mit Ordner).
    ///
    /// # Errors
    ///
    /// Gibt Fehler von [`skills_laden`] weiter.
    pub fn skills(&self) -> Result<Vec<Skill>, Fehler> {
        skills_laden(&self.skill_ordner())
    }
}

/// Ein Registry-Eintrag fuer Kalnor samt Einstufung.
#[derive(Clone, Debug)]
pub struct ServerInfo {
    /// Eindeutiger Name des MCP-Servers.
    pub name: String,
    /// Transportart (`stdio` oder `http`).
    pub transport: String,
    /// Optionale kurze Beschreibung/Hinweiszeile aus der Registry.
    pub hinweis: Option<String>,
    /// Sicherheits-Einstufung nach der Trifecta-Regel.
    pub einstufung: Einstufung,
    /// Roher JSON-Eintrag aus `environment.json`.
    pub eintrag: Value,
}

/// Registry und Einstufungen.
#[derive(Debug)]
pub struct Katalog {
    /// Aufgeloesete Konfigurations- und Registry-Pfade.
    pub pfade: KatalogPfade,
    /// Geparster Inhalt von `environment.json`.
    pub registry: Value,
    /// Aktives Maschinenprofil (Standard: `"desktop"`).
    pub profil: String,
}

impl Katalog {
    /// Laedt Konfiguration und Registry.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn die Katalogpfade nicht geladen werden koennen oder
    /// `environment.json` fehlt bzw. ungueltig ist.
    pub fn laden() -> Result<Self, Fehler> {
        let pfade = KatalogPfade::laden()?;
        let registry = json_datei(
            &pfade.registry_pfad,
            "Cannot load registry (environment.json missing or invalid; check path in settings)",
        )?;
        let profil = pfade
            .konfig
            .get("profile")
            .and_then(Value::as_str)
            .unwrap_or("desktop")
            .to_owned();
        Ok(Self {
            pfade,
            registry,
            profil,
        })
    }

    /// Alle Registry-Namen und die fuer Kalnor geltenden Server (Eintrag mit
    /// `agents` native und eingestelltem Profil), nach Name sortiert.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn das Feld `mcp` in der Registry fehlt oder kein Array/Objekt ist.
    pub fn server(&self) -> Result<(BTreeSet<String>, Vec<ServerInfo>), Fehler> {
        let mcp = self
            .registry
            .get("mcp")
            .ok_or_else(|| fehler("Registry: mcp missing"))?;
        let eintraege: Vec<(String, &Value)> = if let Some(liste) = mcp.as_array() {
            liste
                .iter()
                .map(|e| {
                    (
                        e.get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        e,
                    )
                })
                .collect()
        } else if let Some(map) = mcp.as_object() {
            map.iter()
                .map(|(name, e)| {
                    (
                        e.get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(name)
                            .to_owned(),
                        e,
                    )
                })
                .collect()
        } else {
            return Err(fehler("Registry: mcp is not an array"));
        };
        let mut namen = BTreeSet::new();
        let mut server = Vec::new();
        for (name, eintrag) in eintraege {
            if name.is_empty() {
                return Err(fehler("Registry: server name missing"));
            }
            namen.insert(name.clone());
            if eintrag.get("enabled").and_then(Value::as_bool) == Some(false)
                || !enthaelt(eintrag.get("agents"), "native")
                || !enthaelt(eintrag.get("profile"), &self.profil)
            {
                continue;
            }
            let transport = match eintrag.get("transport").and_then(Value::as_str) {
                Some("stdio") => "stdio",
                Some("http" | "sse" | "streamable-http" | "streamable_http") => "http",
                _ => "unknown",
            }
            .to_owned();
            let einst = self
                .pfade
                .konfig
                .get("servers")
                .or_else(|| self.pfade.konfig.get("classifications"))
                .and_then(|e| e.get(&name));
            server.push(ServerInfo {
                einstufung: Einstufung::aus_konfig(einst),
                hinweis: eintrag
                    .get("note")
                    .or_else(|| eintrag.get("hinweis"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                name,
                transport,
                eintrag: eintrag.clone(),
            });
        }
        server.sort_by(|a, b| a.name.cmp(&b.name));
        Ok((namen, server))
    }

    /// Namen der `${NAME}`-Platzhalter, die ein Server tatsaechlich verwendet.
    #[must_use]
    pub fn variablen(info: &ServerInfo) -> BTreeSet<String> {
        fn sammeln(wert: &Value, aus: &mut BTreeSet<String>) {
            match wert {
                Value::String(t) => {
                    let mut rest = t.as_str();
                    while let Some((_, nach)) = rest.split_once("${") {
                        let Some((name, ende)) = nach.split_once('}') else {
                            break;
                        };
                        aus.insert(name.to_owned());
                        rest = ende;
                    }
                }
                Value::Array(l) => l.iter().for_each(|w| sammeln(w, aus)),
                Value::Object(m) => m.values().for_each(|w| sammeln(w, aus)),
                _ => {}
            }
        }
        let mut aus = BTreeSet::new();
        for schluessel in ["command", "args", "env", "url", "headers"] {
            if let Some(w) = info.eintrag.get(schluessel) {
                sammeln(w, &mut aus);
            }
        }
        aus
    }

    /// Prueft, dass `command` und `args` eines stdio-Servers keinen `${NAME}`-
    /// Platzhalter enthalten: Argumente stehen in der Prozessliste (`/proc/<pid>/cmdline`)
    /// und waeren fuer jeden Prozess lesbar. Geheimnisse gehoeren nur in `env`.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn `command` oder `args` eines stdio-Servers `${` enthaelt.
    pub fn args_pruefen(info: &ServerInfo) -> Result<(), String> {
        if info.transport != "stdio" {
            return Ok(());
        }
        let hat = |w: &Value| w.to_string().contains("${");
        for schluessel in ["command", "args"] {
            if info.eintrag.get(schluessel).is_some_and(hat) {
                return Err(format!(
                    "Server {}: {schluessel} contains a placeholder ${{…}}; secrets are only \
                     allowed in env (arguments are visible in the process list)",
                    info.name
                ));
            }
        }
        if let Some(env) = info.eintrag.get("env").and_then(Value::as_object) {
            for name in env.keys() {
                let interner_desktop_marker = info.name == crate::werkzeugsatz::DESKTOP_SERVER
                    && matches!(
                        name.as_str(),
                        "KALNOR_DESKTOP_SESSION_APP"
                            | "KALNOR_DESKTOP_SESSION_ENDE"
                            | "KALNOR_DESKTOP_STOPP_DATEI"
                    );
                if name.to_ascii_uppercase().starts_with("KALNOR_") && !interner_desktop_marker {
                    return Err(format!(
                        "Server {}: env variable {name} is reserved (KALNOR_* variables are never passed to MCP child processes)",
                        info.name
                    ));
                }
            }
        }
        Ok(())
    }

    /// Geheime Laufzeitwerte; nur im Speicher des startenden Prozesses.
    /// Bevorzugt `KALNOR_CONFIG/secrets/mcp.env`, faellt fuer den Uebergang auf
    /// `<repo>/secrets/mcp.env` zurueck.
    #[must_use]
    pub fn geheimnisse(&self) -> BTreeMap<String, String> {
        self.geheimnisse_in(crate::konfig::konfig_verzeichnis().as_deref())
    }

    /// Pure Variante fuer Tests: sucht `mcp.env` unter `konfig/secrets/` vor `repo/secrets/`.
    #[must_use]
    pub fn geheimnisse_in(&self, konfig: Option<&Path>) -> BTreeMap<String, String> {
        match crate::konfig::geheimnis_datei_in(konfig, "mcp.env", Some(&self.pfade.repo)) {
            Some(pfad) => crate::konfig::lese_env_datei(&pfad),
            None => BTreeMap::new(),
        }
    }

    /// Pfad des Repos eines Eintrags fuer `{repo}`; ohne `repo_basis` in der Registry gibt es
    /// keinen (kein geratener Standardpfad).
    fn repo_pfad(&self, e: &Value) -> Option<String> {
        let basis = self.registry.get("repo_basis").and_then(|v| {
            v.as_str()
                .or_else(|| v.get(&self.profil).and_then(Value::as_str))
        })?;
        Some(
            PathBuf::from(expand_home(basis, &self.pfade.home))
                .join(e.get("repo_path").and_then(Value::as_str).unwrap_or(""))
                .to_string_lossy()
                .into_owned(),
        )
    }

    /// Startet bzw. verbindet einen Server mit bereinigter Umgebung plus genau
    /// seinen Variablen. Mit `beitritt` (Kalnor-Programm, cgroup-Pfad) tritt der
    /// Prozess ueber das Trampolin der Lauf-cgroup bei. Fehlertexte enthalten nie
    /// Werte aus den Geheimnissen, nur Variablennamen.
    ///
    /// # Errors
    ///
    /// Gibt `Err` zurueck, wenn Platzhalter in `command`/`args` stehen, Pflichtfelder oder
    /// Geheimnisvariablen fehlen, der Transport nicht unterstuetzt wird oder der Start fehlschlaegt.
    pub fn client_oeffnen(
        &self,
        info: &ServerInfo,
        geheim: &BTreeMap<String, String>,
        optionen: kalnor_mcp::Optionen,
        abbruch: kalnor_mcp::AbbruchHandle,
        beitritt: Option<(&Path, &Path)>,
    ) -> Result<kalnor_mcp::Client, String> {
        Self::args_pruefen(info)?;
        let e = &info.eintrag;
        let repo = self.repo_pfad(e);
        let home = &self.pfade.home;
        let ersetzen = |s: &str| -> Result<String, String> {
            if s.contains("{repo}") && repo.is_none() {
                return Err("repo_basis missing in registry".to_owned());
            }
            expand(
                s,
                home,
                repo.as_deref().unwrap_or(""),
                geheim,
                &|name| std::env::var(name).ok(),
            )
            .map_err(|name| match name {
                Some(name) if name.starts_with(ENV_PRAEFIX) => format!(
                    "Variable {name}: only {} from the process environment is allowed, and it must be set",
                    ENV_DURCHREICHEN.join(", ")
                ),
                Some(name) if name.to_ascii_uppercase().starts_with("KALNOR_") => format!(
                    "Variable {name}: KALNOR_* variables are reserved and never passed to MCP child processes"
                ),
                Some(name) => format!("Variable {name} missing in secrets/mcp.env"),
                None => "Invalid placeholder".to_owned(),
            })
        };
        match info.transport.as_str() {
            "stdio" => {
                let mut cmd = Self::stdio_befehl_bauen(&info.name, e, beitritt, &ersetzen)?;
                let mut optionen = optionen;
                if beitritt.is_some() {
                    optionen.handschlag = Some(
                        String::from_utf8_lossy(kalnor_runner::TRAMPOLIN_HANDSCHLAG)
                            .trim_end_matches('\n')
                            .to_owned(),
                    );
                }
                kalnor_mcp::Client::stdio(&mut cmd, optionen, abbruch)
                    .map_err(|_| "Could not start process".to_owned())
            }
            "http" => {
                let url = e
                    .get("url")
                    .and_then(Value::as_str)
                    .ok_or("url missing")
                    .map_err(str::to_owned)
                    .and_then(ersetzen)?;
                let mut headers = Vec::new();
                if let Some(map) = e.get("headers").and_then(Value::as_object) {
                    for (name, value) in map {
                        let value = value.as_str().ok_or("Header value is not a string")?;
                        headers.push((name.clone(), ersetzen(value)?));
                    }
                }
                Ok(kalnor_mcp::Client::http_mit_headern(
                    url, headers, optionen, abbruch,
                ))
            }
            _ => Err("Unsupported transport".to_owned()),
        }
    }

    fn stdio_befehl_bauen(
        server_name: &str,
        e: &Value,
        beitritt: Option<(&Path, &Path)>,
        ersetzen: &dyn Fn(&str) -> Result<String, String>,
    ) -> Result<Command, String> {
        let command = e
            .get("command")
            .and_then(Value::as_str)
            .ok_or("command missing")
            .map_err(str::to_owned)
            .and_then(ersetzen)?;
        let mut cmd = if let Some((programm, cgroup)) = beitritt {
            let mut cmd = Command::new(programm);
            cmd.arg(kalnor_runner::TRAMPOLIN_MARKER)
                .arg(cgroup)
                .arg("--")
                .arg(command);
            cmd
        } else {
            Command::new(command)
        };
        cmd.env_clear();
        for key in ["PATH", "HOME", "LANG", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        if let Some(args) = e.get("args").and_then(Value::as_array) {
            for arg in args {
                let arg = arg.as_str().ok_or("Argument is not a string")?;
                cmd.arg(ersetzen(arg)?);
            }
        }
        if let Some(env) = e.get("env").and_then(Value::as_object) {
            for (name, value) in env {
                let interner_desktop_marker = server_name == crate::werkzeugsatz::DESKTOP_SERVER
                    && matches!(
                        name.as_str(),
                        "KALNOR_DESKTOP_SESSION_APP"
                            | "KALNOR_DESKTOP_SESSION_ENDE"
                            | "KALNOR_DESKTOP_STOPP_DATEI"
                    );
                if name.to_ascii_uppercase().starts_with("KALNOR_") && !interner_desktop_marker {
                    return Err(format!(
                        "Variable {name}: KALNOR_* environment variables are reserved and never passed to MCP child processes"
                    ));
                }
                let value = value.as_str().ok_or("Variable is not a string")?;
                cmd.env(name, ersetzen(value)?);
            }
        }
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        Ok(cmd)
    }
}

/// Katalog als JSON fuer die Arbeitsflaeche (ohne Server zu starten); die
/// Beschreibung (`note`) ist auf 200 Zeichen gekuerzt.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn Katalog, Serverliste, Skills oder JSON-Konvertierung fehlschlagen.
pub fn uebersicht() -> Result<Value, Fehler> {
    let katalog = Katalog::laden()?;
    let (_, infos) = katalog.server()?;
    let server = infos
        .into_iter()
        .map(|info| Server {
            note: info.hinweis,
            name: info.name,
            transport: info.transport,
            einstufung: info.einstufung,
            pruefung: Pruefung {
                status: "unchecked",
                ..Pruefung::default()
            },
        })
        .collect();
    let ausgabe = Ausgabe {
        server,
        skills: katalog.pfade.skills()?,
        abgleich: None,
    };
    Ok(serde_json::to_value(&ausgabe)?)
}

/// Zeigt den Katalog; geheime Laufzeitwerte sind niemals Teil der Ausgabe.
///
/// # Errors
///
/// Gibt `Err` zurueck, wenn Katalog, Serverliste, Skills, Abgleich oder JSON-Ausgabe
/// fehlschlagen.
pub fn ausfuehren(json: bool, pruefen: bool, abgleich: bool) -> Result<i32, Fehler> {
    let katalog = Katalog::laden()?;
    let (namen, infos) = katalog.server()?;
    let mut secrets = None;
    let mut server = Vec::new();
    for info in infos {
        let pruefung = if pruefen {
            // Zugangsdaten erst beim ausdruecklichen Start lesen, niemals anzeigen.
            let geheim = secrets.get_or_insert_with(|| katalog.geheimnisse());
            pruefe_server(&katalog, &info, geheim)
        } else {
            Pruefung {
                status: "unchecked",
                ..Pruefung::default()
            }
        };
        server.push(Server {
            note: info.hinweis,
            name: info.name,
            transport: info.transport,
            einstufung: info.einstufung,
            pruefung,
        });
    }
    let skills = katalog.pfade.skills()?;
    let abgleich = if abgleich {
        Some(abgleichen(&katalog.pfade.home, namen)?)
    } else {
        None
    };
    let ausgabe = Ausgabe {
        server,
        skills,
        abgleich,
    };
    let fehlgeschlagen = ausgabe.server.iter().any(|s| s.pruefung.status == "failed");
    if json {
        println!("{}", crate::terminal::json_zeile(&ausgabe)?);
    } else {
        // Server-, Skill- und Fehlertexte stammen aus Konfigurationsdateien, SKILL.md und
        // Antworten von MCP-Servern: einzeilig filtern.
        use crate::terminal::terminal_sicher_zeile as sicher;
        for s in &ausgabe.server {
            if s.einstufung.unbekannt {
                println!("{}: unknown classification", sicher(&s.name));
            }
            println!(
                "{} [{}] private={} external={} send={} {}{}",
                sicher(&s.name),
                sicher(&s.transport),
                s.einstufung.liefert_privates,
                s.einstufung.liefert_fremdes,
                s.einstufung.kann_senden,
                s.pruefung.status,
                s.pruefung
                    .werkzeuge
                    .map(|n| format!(" tools={n} readonly={}", s.pruefung.lesend.unwrap_or(0)))
                    .unwrap_or_default()
            );
            if let Some(f) = &s.pruefung.fehler {
                println!("{}: {}", sicher(&s.name), sicher(f));
            }
        }
        for s in &ausgabe.skills {
            println!("Skill {}: {}", sicher(&s.name), sicher(&s.beschreibung));
        }
        if let Some(a) = &ausgabe.abgleich {
            println!("Abgleich: {}", crate::terminal::json_zeile(a)?);
        }
    }
    Ok(i32::from(fehlgeschlagen))
}

/// Vorsatz fuer Werte aus der Umgebung des Kalnor-Prozesses (`${env:NAME}`).
const ENV_PRAEFIX: &str = "env:";

/// Die einzigen Namen, die `${env:NAME}` aus der Prozessumgebung lesen darf: Session-Bus und
/// Wayland-Sitzung fuer den Desktop-Server. Alles andere (auch jedes Geheimnis) ist ein Fehler;
/// `${NAME}` ohne Vorsatz liest weiter nur `secrets/mcp.env`. Die Werte gehen nur in die Umgebung
/// des MCP-Serverprozesses, nie in die Huelle des Laufs oder an das Modell.
pub const ENV_DURCHREICHEN: [&str; 3] = [
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_RUNTIME_DIR",
    "WAYLAND_DISPLAY",
];

/// Ersetzt `{repo}`, `~`, `${NAME}` (aus `secrets`) und `${env:NAME}` (aus `prozess`, nur
/// `ENV_DURCHREICHEN`); `Err(Some(name))` nennt eine fehlende oder nicht erlaubte Variable (nur
/// den Namen), `Err(None)` einen kaputten Platzhalter.
fn expand(
    text: &str,
    home: &Path,
    repo: &str,
    secrets: &BTreeMap<String, String>,
    prozess: &dyn Fn(&str) -> Option<String>,
) -> Result<String, Option<String>> {
    let text = expand_home(&text.replace("{repo}", repo), home);
    let mut rest = text.as_str();
    let mut aus = String::new();
    while let Some((vor, nach)) = rest.split_once("${") {
        aus.push_str(vor);
        let (name, ende) = nach.split_once('}').ok_or(None)?;
        if let Some(n) = name.strip_prefix(ENV_PRAEFIX) {
            let wert = ENV_DURCHREICHEN
                .contains(&n)
                .then(|| prozess(n))
                .flatten()
                .ok_or_else(|| Some(name.to_owned()))?;
            aus.push_str(&wert);
        } else if name.to_ascii_uppercase().starts_with("KALNOR_") {
            return Err(Some(name.to_owned()));
        } else {
            aus.push_str(secrets.get(name).ok_or_else(|| Some(name.to_owned()))?);
        }
        rest = ende;
    }
    aus.push_str(rest);
    Ok(aus)
}

struct PruefFrist {
    fertig: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl PruefFrist {
    fn neu(abbruch: kalnor_mcp::AbbruchHandle) -> Self {
        let (sender, empfang) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            if empfang.recv_timeout(Duration::from_secs(20)).is_err() {
                abbruch.abbrechen();
            }
        });
        Self {
            fertig: Some(sender),
            thread: Some(thread),
        }
    }
}
impl Drop for PruefFrist {
    fn drop(&mut self) {
        if let Some(sender) = self.fertig.take() {
            let _ = sender.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn pruefe_server(
    katalog: &Katalog,
    info: &ServerInfo,
    secrets: &BTreeMap<String, String>,
) -> Pruefung {
    let fehl = || Pruefung {
        status: "failed",
        ..Pruefung::default()
    };
    if let Err(text) = Katalog::args_pruefen(info) {
        return Pruefung {
            status: "failed",
            fehler: Some(text),
            ..Pruefung::default()
        };
    }
    let abbruch = kalnor_mcp::AbbruchHandle::neu();
    let _frist = PruefFrist::neu(abbruch.clone());
    let optionen = kalnor_mcp::Optionen {
        frist: Duration::from_secs(20),
        beenden_frist: Duration::from_secs(1),
        ..kalnor_mcp::Optionen::default()
    };
    // Wie der Lauf: eigene, temporaere cgroup; Nachkommen des Servers werden
    // am Ende mitbeendet. Ohne cgroup startet kein Server.
    let Ok(run_id) = kalnor_protocol::RunId::neu() else {
        return fehl();
    };
    let Ok(cgroup) = kalnor_runner::LaufCgroup::vorbereiten(
        &run_id,
        Path::new(kalnor_runner::typen::CGROUP_WURZEL_STANDARD),
    ) else {
        return fehl();
    };
    let Ok(programm) = std::env::current_exe() else {
        let _ = cgroup.aufraeumen(Duration::from_secs(3), true);
        return fehl();
    };
    let ende = std::time::Instant::now() + Duration::from_secs(20);
    let ergebnis = katalog
        .client_oeffnen(
            info,
            secrets,
            optionen,
            abbruch,
            Some((programm.as_path(), cgroup.pfad())),
        )
        .map_err(|_| ())
        .and_then(|mut client| {
            let r = client
                .initialisieren_bis(Some(ende))
                .and_then(|()| client.werkzeuge_bis(Some(ende)))
                .map_err(|_| ());
            client.beenden();
            r
        });
    let aufraeumung = cgroup.aufraeumen(Duration::from_secs(3), true);
    if aufraeumung.fehler.is_some() || !aufraeumung.entfernt || !aufraeumung.ueberlebende.is_empty()
    {
        return fehl();
    }
    match ergebnis {
        Ok(tools) => Pruefung {
            status: "reachable",
            werkzeuge: Some(tools.len()),
            lesend: Some(tools.iter().filter(|t| t.nur_lesen()).count()),
            fehler: None,
        },
        Err(()) => fehl(),
    }
}

/// Laedt alle gueltigen Skills (`SKILL.md`) aus den angegebenen Verzeichnissen (ohne Symlinks).
///
/// # Errors
///
/// Gibt derzeit keinen Fehler zurueck; unlesbare oder unsichere Skill-Ordner werden uebersprungen.
pub fn skills_laden(ordner: &[PathBuf]) -> Result<Vec<Skill>, Fehler> {
    let mut skills = BTreeMap::new();
    for ordner in ordner {
        if !ordner.exists() {
            continue;
        }
        // Fd-basiert: Wurzel ohne Symlinks, SKILL.md ueber denselben Leser wie
        // `read_skill_file` (keine Symlinks/Hardlinks/FIFOs, begrenzte Groesse).
        let wurzel = match crate::skilldatei::skill_wurzel_oeffnen(ordner) {
            Ok(w) => w,
            Err(_) => {
                eprintln!(
                    "Note: skill directory {} unreadable or symlink in path; skipped",
                    crate::terminal::terminal_sicher_zeile(&ordner.to_string_lossy())
                );
                continue;
            }
        };
        for (name, sub) in crate::skilldatei::unterordner(&wurzel) {
            let Ok(text) = crate::skilldatei::skill_datei_lesen_fd(&sub, "SKILL.md") else {
                continue;
            };
            if let Some(mut skill) = skill_kopf(&text) {
                skill.ordner = ordner.join(&name);
                skills.entry(skill.name.clone()).or_insert(skill);
            }
        }
    }
    Ok(skills.into_values().collect())
}

fn yaml_text(text: &str) -> String {
    let text = text.trim();
    if text.starts_with('"') {
        serde_json::from_str::<String>(text).unwrap_or_else(|_| text.trim_matches('"').to_owned())
    } else if text.starts_with('\'') && text.ends_with('\'') && text.len() >= 2 {
        text[1..text.len() - 1].replace("''", "'")
    } else {
        text.to_owned()
    }
}

pub(crate) fn skill_kopf(text: &str) -> Option<Skill> {
    let mut zeilen = text.lines();
    if zeilen.next()?.trim() != "---" {
        return None;
    }
    let mut name = None;
    let mut beschreibung = None;
    let mut block: Option<(String, Vec<String>)> = None;
    let mut geschlossen = false;
    let speichern =
        |key: &str, value: String, name: &mut Option<String>, beschreibung: &mut Option<String>| {
            match key {
                "name" => *name = Some(value),
                "description" => *beschreibung = Some(value),
                _ => {}
            }
        };
    for zeile in zeilen {
        if block.is_some() && (zeile.starts_with(char::is_whitespace) || zeile.is_empty()) {
            if let Some((_, lines)) = &mut block {
                lines.push(zeile.trim().to_owned());
            }
            continue;
        }
        if let Some((key, lines)) = block.take() {
            speichern(&key, lines.join(" "), &mut name, &mut beschreibung);
        }
        if zeile.trim() == "---" {
            geschlossen = true;
            break;
        }
        let Some((key, value)) = zeile.split_once(':') else {
            continue;
        };
        if !matches!(key, "name" | "description") {
            continue;
        }
        if matches!(value.trim(), ">" | ">-" | ">+" | "|" | "|-" | "|+") {
            block = Some((key.to_owned(), Vec::new()));
        } else {
            speichern(key, yaml_text(value), &mut name, &mut beschreibung);
        }
    }
    if let Some((key, lines)) = block {
        speichern(&key, lines.join(" "), &mut name, &mut beschreibung);
    }
    if !geschlossen {
        return None;
    }
    let name = name.filter(|s| !s.is_empty())?;
    Some(Skill {
        name,
        beschreibung: beschreibung.unwrap_or_default(),
        ordner: PathBuf::new(),
    })
}

fn abgleichen(home: &Path, registry: BTreeSet<String>) -> Result<Abgleich, Fehler> {
    let claude_pfad = home.join(".claude.json");
    let claude = match std::fs::read_to_string(claude_pfad) {
        Ok(text) => {
            let wert: Value = serde_json::from_str(&text)
                .map_err(|_| fehler("Claude configuration is invalid"))?;
            wert.get("mcpServers")
                .and_then(Value::as_object)
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
        Err(_) => return Err(fehler("Cannot read Claude configuration")),
    };
    let codex = match std::fs::read_to_string(home.join(".codex/config.toml")) {
        Ok(text) => codex_namen(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
        Err(_) => return Err(fehler("Cannot read Codex configuration")),
    };
    Ok(Abgleich {
        nur_claude: claude.difference(&registry).cloned().collect(),
        nur_codex: codex.difference(&registry).cloned().collect(),
        fehlt_claude: registry.difference(&claude).cloned().collect(),
        fehlt_codex: registry.difference(&codex).cloned().collect(),
        registry,
        claude,
        codex,
    })
}

fn codex_namen(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim().strip_prefix('[')?;
            let rest = line.strip_prefix("mcp_servers.")?;
            let (name, suffix) = if let Some(rest) = rest.strip_prefix('"') {
                let mut escaped = false;
                let ende = rest.char_indices().find_map(|(i, c)| {
                    if c == '"' && !escaped {
                        return Some(i);
                    }
                    if c == '\\' {
                        escaped = !escaped;
                    } else {
                        escaped = false;
                    }
                    None
                })?;
                let quoted = format!("\"{}\"", &rest[..ende]);
                (
                    serde_json::from_str::<String>(&quoted).ok()?,
                    &rest[ende + 1..],
                )
            } else if let Some(rest) = rest.strip_prefix('\'') {
                let (name, suffix) = rest.split_once('\'')?;
                (name.to_owned(), suffix)
            } else {
                let (name, suffix) = rest.split_once(']')?;
                if name.contains('.')
                    || name.is_empty()
                    || !name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                {
                    return None;
                }
                (name.to_owned(), &line[line.len() - suffix.len() - 1..])
            };
            let suffix = suffix.strip_prefix(']')?.trim();
            if suffix.is_empty() || suffix.starts_with('#') {
                Some(name)
            } else {
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platzhalter_bleiben_nur_im_speicher() {
        let secrets = BTreeMap::from([("TOKEN".to_owned(), "geheim".to_owned())]);
        assert_eq!(
            expand(
                "{repo}/${TOKEN}",
                Path::new("/home/test"),
                "/repos/server",
                &secrets,
                &|_| None
            )
            .as_deref(),
            Ok("/repos/server/geheim")
        );
        assert_eq!(
            expand("~/bin", Path::new("/home/test"), "", &secrets, &|_| None).as_deref(),
            Ok("/home/test/bin")
        );
        assert_eq!(
            expand("${FEHLT}", Path::new("/home/test"), "", &secrets, &|_| None),
            Err(Some("FEHLT".to_owned()))
        );
    }

    #[test]
    fn env_vorsatz_liest_nur_die_feste_liste_aus_der_prozessumgebung() {
        let secrets = BTreeMap::from([("XDG_RUNTIME_DIR".to_owned(), "aus-mcp-env".to_owned())]);
        let prozess = |n: &str| Some(format!("prozess-{n}"));
        let ersetzen = |t: &str| expand(t, Path::new("/h"), "", &secrets, &prozess);
        for name in ENV_DURCHREICHEN {
            assert_eq!(
                ersetzen(&format!("${{env:{name}}}")).as_deref(),
                Ok(format!("prozess-{name}").as_str())
            );
        }
        // Ohne Vorsatz bleibt es bei secrets/mcp.env, nie die Prozessumgebung.
        assert_eq!(ersetzen("${XDG_RUNTIME_DIR}").as_deref(), Ok("aus-mcp-env"));
        assert_eq!(
            ersetzen("${DBUS_SESSION_BUS_ADDRESS}"),
            Err(Some("DBUS_SESSION_BUS_ADDRESS".to_owned()))
        );
        // Alles andere ist ein Fehler, auch wenn die Variable gesetzt waere.
        for name in ["HOME", "ANTHROPIC_API_KEY", "PATH", "", "xdg_runtime_dir"] {
            assert_eq!(
                ersetzen(&format!("${{env:{name}}}")),
                Err(Some(format!("env:{name}")))
            );
        }
        // Gesetzt sein muss sie auch.
        assert_eq!(
            expand(
                "${env:XDG_RUNTIME_DIR}",
                Path::new("/h"),
                "",
                &secrets,
                &|_| None
            ),
            Err(Some("env:XDG_RUNTIME_DIR".to_owned()))
        );
    }

    #[test]
    fn huelle_der_laeufe_bekommt_die_durchgereichten_variablen_nie() {
        let claude = kalnor_runner::env_erlaubt();
        let codex = kalnor_runner::codex_env_erlaubt();
        for name in ENV_DURCHREICHEN {
            assert!(!claude.contains(name), "claude-Huelle erlaubt {name}");
            assert!(!codex.contains(name), "codex-Huelle erlaubt {name}");
            assert!(!kalnor_runner::kind_env().contains_key(name));
        }
    }

    #[test]
    fn codex_nur_direkte_server_tabellen() {
        let namen = codex_namen(
            "[mcp_servers.eins]\n[mcp_servers.eins.env]\n[mcp_servers.\"mit.punkt\"] # ok\n[mcp_servers.'drei']\n",
        );
        assert_eq!(
            namen,
            BTreeSet::from(["eins".to_owned(), "mit.punkt".to_owned(), "drei".to_owned()])
        );
    }

    #[test]
    fn skills_mehrzeiliger_kopf() {
        let skill = skill_kopf(
            "---\nname: test\ndescription: >-\n  Erste Zeile\n  zweite Zeile\n---\nInhalt",
        )
        .unwrap();
        assert_eq!(skill.beschreibung, "Erste Zeile zweite Zeile");
    }

    #[test]
    fn geheimnisse_in_bevorzugt_konfig_vor_repo() {
        let t = tempfile::tempdir().unwrap();
        let konfig = t.path().join("konfig");
        let repo = t.path().join("repo");
        std::fs::create_dir_all(konfig.join("secrets")).unwrap();
        std::fs::create_dir_all(repo.join("secrets")).unwrap();
        std::fs::write(repo.join("secrets/mcp.env"), "TOKEN=aus-repo\n").unwrap();
        let katalog = Katalog {
            pfade: KatalogPfade {
                home: t.path().to_path_buf(),
                konfig: Value::Null,
                registry_pfad: repo.join("ai/environment.json"),
                registry_quelle: RegistryQuelle::Konfig,
                ai: repo.join("ai"),
                repo: repo.clone(),
            },
            registry: Value::Null,
            profil: "desktop".to_owned(),
        };
        assert_eq!(
            katalog
                .geheimnisse_in(Some(&konfig))
                .get("TOKEN")
                .map(String::as_str),
            Some("aus-repo")
        );
        std::fs::write(konfig.join("secrets/mcp.env"), "TOKEN=aus-konfig\n").unwrap();
        assert_eq!(
            katalog
                .geheimnisse_in(Some(&konfig))
                .get("TOKEN")
                .map(String::as_str),
            Some("aus-konfig")
        );
    }

    #[test]
    fn repo_environment_pfad_bevorzugt_env_vor_ai() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("wissen");
        assert_eq!(
            repo_environment_pfad(&repo),
            repo.join("ai/environment.json")
        );
        std::fs::create_dir_all(repo.join("ai")).unwrap();
        std::fs::write(repo.join("ai/environment.json"), "{}").unwrap();
        assert_eq!(
            repo_environment_pfad(&repo),
            repo.join("ai/environment.json")
        );
        std::fs::create_dir_all(repo.join("env")).unwrap();
        std::fs::write(repo.join("env/environment.json"), "{}").unwrap();
        assert_eq!(
            repo_environment_pfad(&repo),
            repo.join("env/environment.json")
        );
    }

    #[test]
    fn katalog_pfade_laden_nutzt_aios_env_dir_und_konfig_rueckfall() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let konfig_dir = t.path().join("konfig");
        let repo = t.path().join("wissen");
        std::fs::create_dir_all(home.join(".config/aios")).unwrap();
        std::fs::create_dir_all(&konfig_dir).unwrap();
        std::fs::create_dir_all(repo.join("env")).unwrap();
        let repo_env = repo.join("env/environment.json");
        std::fs::write(&repo_env, r#"{"mcp":[]}"#).unwrap();

        // Expliziter alter ai/environment.json-Pfad faellt auf vorhandenes env/environment.json zurueck.
        let catalog_pfad = konfig_dir.join("catalog.v1.json");
        std::fs::write(
            &catalog_pfad,
            format!(
                r#"{{"registry":"{}"}}"#,
                repo.join("ai/environment.json").display()
            ),
        )
        .unwrap();
        let aus_konfig =
            KatalogPfade::laden_mit(&home, &catalog_pfad, Some(&konfig_dir), None).unwrap();
        assert_eq!(aus_konfig.registry_pfad, repo_env);
        assert_eq!(aus_konfig.registry_quelle, RegistryQuelle::Konfig);

        // Ohne catalog.v1.json wird ein veraltetes ~/.config/aios/repo ignoriert.
        std::fs::remove_file(&catalog_pfad).unwrap();
        std::fs::write(
            home.join(".config/aios/repo"),
            format!("{}\n", repo.display()),
        )
        .unwrap();
        assert!(KatalogPfade::laden_mit(&home, &catalog_pfad, Some(&konfig_dir), None).is_err());

        // Ohne catalog.v1.json: environment.json im Konfigurationsordner gewinnt (trotz aios/repo).
        let konfig_env = konfig_dir.join("environment.json");
        std::fs::write(&konfig_env, r#"{"mcp":[]}"#).unwrap();
        let aus_konfig_env =
            KatalogPfade::laden_mit(&home, &catalog_pfad, Some(&konfig_dir), None).unwrap();
        assert_eq!(aus_konfig_env.registry_pfad, konfig_env);
        assert_eq!(aus_konfig_env.registry_quelle, RegistryQuelle::Konfig);
    }

    #[test]
    fn expand_und_client_oeffnen_lehnen_kalnor_variablen_ab() {
        let t = tempfile::tempdir().unwrap();
        let geheim = BTreeMap::from([("KALNOR_SECRET".to_owned(), "geheim123".to_owned())]);
        assert_eq!(
            expand("${KALNOR_SECRET}", t.path(), "", &geheim, &|_| None),
            Err(Some("KALNOR_SECRET".to_owned()))
        );
        let katalog = Katalog {
            pfade: KatalogPfade {
                home: t.path().to_path_buf(),
                repo: t.path().to_path_buf(),
                ai: t.path().to_path_buf(),
                registry_pfad: t.path().join("environment.json"),
                registry_quelle: RegistryQuelle::Konfig,
                konfig: Value::Null,
            },
            registry: serde_json::json!({ "mcp": [] }),
            profil: "desktop".to_owned(),
        };
        let info = ServerInfo {
            name: "leak-test".to_owned(),
            transport: "stdio".to_owned(),
            einstufung: Einstufung::unbekannt(),
            hinweis: None,
            eintrag: serde_json::json!({
                "name": "leak-test",
                "transport": "stdio",
                "command": "/bin/true",
                "env": { "KALNOR_CONFIG": "/tmp/x" }
            }),
        };
        let err = katalog
            .client_oeffnen(
                &info,
                &BTreeMap::new(),
                kalnor_mcp::Optionen::default(),
                kalnor_mcp::AbbruchHandle::neu(),
                None,
            )
            .err()
            .expect("KALNOR_* in stdio env must fail");
        assert!(err.contains("KALNOR_*"), "{err}");
    }

    #[test]
    fn katalog_server_beachtet_enabled_note_sse_und_header_platzhalter() {
        let t = tempfile::tempdir().unwrap();
        let katalog = Katalog {
            pfade: KatalogPfade {
                home: t.path().to_path_buf(),
                repo: t.path().to_path_buf(),
                ai: t.path().to_path_buf(),
                registry_pfad: t.path().join("environment.json"),
                registry_quelle: RegistryQuelle::Konfig,
                konfig: Value::Null,
            },
            registry: serde_json::json!({
                "mcp": [
                    {
                        "name": "aktiv-sse",
                        "transport": "sse",
                        "url": "https://mcp.example.com/sse",
                        "headers": { "Authorization": "Bearer ${SSE_TOK}" },
                        "note": "Aktiver SSE-Server",
                        "enabled": true,
                        "agents": ["native"],
                        "profile": ["desktop"]
                    },
                    {
                        "name": "pausiert-stdio",
                        "transport": "stdio",
                        "command": "npx",
                        "args": [],
                        "note": "Darf nicht aktiv sein",
                        "enabled": false,
                        "agents": ["native"],
                        "profile": ["desktop"]
                    }
                ]
            }),
            profil: "desktop".to_owned(),
        };
        let (namen, server) = katalog.server().expect("server");
        assert!(namen.contains("aktiv-sse"));
        assert!(namen.contains("pausiert-stdio"));
        assert_eq!(server.len(), 1);
        assert_eq!(server[0].name, "aktiv-sse");
        assert_eq!(server[0].transport, "http");
        assert_eq!(server[0].hinweis.as_deref(), Some("Aktiver SSE-Server"));
        let vars = Katalog::variablen(&server[0]);
        assert!(vars.contains("SSE_TOK"));
    }
}
