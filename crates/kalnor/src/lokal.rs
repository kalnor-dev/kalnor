//! Lokale, OpenAI-kompatible Server (Ollama, Strata, LM Studio, llama.cpp).
//!
//! Eine Funktionsschicht fuer CLI (`kalnor local ...`, `run --backend local`)
//! und Arbeitsflaeche. Sicherheitsgrenze: die Klasse `local` geht nur an
//! Loopback; jede Adresse wird beim Laden, beim Aufloesen und vom Transport
//! vor jeder Anfrage geprueft.

use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use kalnor_provider::{
    LOKAL_BASE_URL_STANDARD, LOKAL_BASE_URL_VARIABLE, LOKAL_MODELL_STANDARD, loopback_url_pruefen,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::einstellungen::schreiber::{self, Absicht, Kat, SchreibFehler};
use crate::fehler::Fehler;
use crate::konfig;

/// Name der Konfigurationsdatei unter `~/.config/kalnor/`.
pub const DATEI: &str = "local-servers.json";
/// Frist je Anfrage an einen Server.
const FRIST: Duration = Duration::from_secs(1);
/// Obergrenze einer Antwort.
const ANTWORT_GRENZE: u64 = 4 * 1024 * 1024;
/// Zulaessige Arten.
pub const ARTEN: [&str; 5] = ["ollama", "strata", "lmstudio", "llamacpp", "openai"];
/// Arten, die `reasoning_effort` kennen.
const REASONING_ARTEN: [&str; 5] = ["ollama", "strata", "lmstudio", "llamacpp", "openai"];
/// Zulaessige Reasoning-Stufen.
pub const REASONING_STUFEN: [&str; 4] = ["off", "low", "medium", "high"];

/// Ein konfigurierter lokaler Server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    /// Kurzer eindeutiger Servername (`a-z`, `0-9`, `-`, `_`).
    pub name: String,
    /// Serverart (`ollama`, `strata`, `lmstudio`, `llamacpp` oder `openai`).
    pub kind: String,
    /// Loopback-Basis-URL des Servers.
    pub base_url: String,
    /// Verwalteter llama.cpp-Server (R22L): Kalnor startet `llama-server` selbst.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed: Option<crate::llama::Verwaltet>,
}

impl Server {
    /// Adresse ohne abschliessenden `/` und ohne `/v1`.
    #[must_use]
    pub fn origin(&self) -> String {
        let url = self.base_url.trim_end_matches('/');
        url.strip_suffix("/v1").unwrap_or(url).to_owned()
    }

    /// OpenAI-kompatible Basis-URL (`.../v1`) fuer den Provider-Adapter.
    #[must_use]
    pub fn v1_url(&self) -> String {
        format!("{}/v1", self.origin())
    }

    /// True, wenn der Server `reasoning_effort` kennt.
    #[must_use]
    pub fn kennt_reasoning(&self) -> bool {
        REASONING_ARTEN.contains(&self.kind.as_str())
    }

    /// Prueft Name, Art und Loopback-Adresse.
    ///
    /// # Errors
    ///
    /// Gibt einen Fehler zurück, wenn Name, Art, Verwaltungskonfiguration oder die
    /// Loopback-URL ungültig sind.
    pub fn pruefen(&self) -> Result<(), String> {
        let name_ok = !self.name.is_empty()
            && self.name.len() <= 32
            && self
                .name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        if !name_ok {
            return Err(format!(
                "Invalid server name {:?} (allowed: a-z, 0-9, -, and _, max 32 chars)",
                self.name
            ));
        }
        if !ARTEN.contains(&self.kind.as_str()) {
            return Err(format!(
                "Unknown kind {:?} (allowed: {})",
                self.kind,
                ARTEN.join(", ")
            ));
        }
        if let Some(verwaltet) = &self.managed {
            if self.kind != "llamacpp" {
                return Err("managed is only supported for kind llamacpp".to_owned());
            }
            crate::llama::konfig::port_aus_url(&self.base_url)?;
            verwaltet.pruefen()?;
        }
        loopback_url_pruefen(&self.base_url).map_err(|e| e.to_string())
    }
}

/// Dateiformat, Version 1.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Datei {
    version: u32,
    servers: Vec<Server>,
}

/// Ein Modell eines Servers.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ModellInfo {
    /// Name beim Server, ohne Praefix.
    pub id: String,
    /// Geladen? `None`, wenn der Server das nicht meldet.
    pub loaded: Option<bool>,
    /// Kontextlaenge in Tokens, soweit bekannt.
    pub context: Option<u64>,
    /// Vision-Faehigkeit (Ollama `capabilities`), `None`, wenn unbekannt.
    pub vision: Option<bool>,
    /// Optionale Beschreibung des Modells.
    pub description: String,
}

/// Zustand eines Servers nach einer Abfrage.
#[derive(Debug, Clone, Serialize)]
pub struct ServerStatus {
    /// Konfigurierter oder erkannter Servername.
    pub name: String,
    /// Serverart (`ollama`, `strata`, `lmstudio`, `llamacpp` oder `openai`).
    pub kind: String,
    /// Loopback-Basis-URL des Servers.
    pub base_url: String,
    /// Ob der Server bei der Abfrage erreichbar war.
    pub reachable: bool,
    /// Optionale Fehlermeldung bei nicht erreichbarem oder fehlerhaftem Server.
    pub error: Option<String>,
    /// Gemeldete Modelle des Servers.
    pub models: Vec<ModellInfo>,
    /// Zustand eines verwalteten llama.cpp-Servers (`gestoppt`, `startet`, `bereit`, `verwaist`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub managed_state: Option<String>,
}

/// Anfang der Beschreibung eines gestoppten verwalteten Servers (dann steht die Modellangabe dahinter).
const VERWALTET_BESCHREIBUNG: &str = "managed, starts on run (";

fn verwaltet_beschreibung(modell: &str) -> String {
    format!("{VERWALTET_BESCHREIBUNG}{modell})")
}

impl ServerStatus {
    /// Fuer die Web-API: Modellpfade verwalteter Server erscheinen nur als Dateiname.
    #[must_use]
    pub fn fuer_web(mut self) -> Self {
        for modell in &mut self.models {
            if let Some(angabe) = modell
                .description
                .strip_prefix(VERWALTET_BESCHREIBUNG)
                .and_then(|rest| rest.strip_suffix(')'))
            {
                modell.description =
                    verwaltet_beschreibung(crate::llama::konfig::modell_anzeigename(angabe));
            }
        }
        self
    }

    /// Ids der geladenen Modelle.
    #[must_use]
    pub fn geladen(&self) -> Vec<&str> {
        self.models
            .iter()
            .filter(|modell| modell.loaded == Some(true))
            .map(|modell| modell.id.as_str())
            .collect()
    }

    /// Modell-ID mit Serverpraefix, wie sie in `--model` steht.
    #[must_use]
    pub fn praefix_id(&self, modell: &str) -> String {
        format!("{}:{modell}", self.name)
    }
}

/// Pfad der Konfigurationsdatei.
#[must_use]
pub fn datei_pfad() -> Option<PathBuf> {
    Some(konfig::konfig_verzeichnis()?.join(DATEI))
}

pub(crate) fn parsen(text: &str) -> Result<Vec<Server>, String> {
    let datei: Datei = serde_json::from_str(text).map_err(|fehler| format!("{DATEI}: {fehler}"))?;
    if datei.version != 1 {
        return Err(format!(
            "{DATEI}: version {} not supported (expected 1)",
            datei.version
        ));
    }
    let mut namen = std::collections::BTreeSet::new();
    for server in &datei.servers {
        server
            .pruefen()
            .map_err(|fehler| format!("{DATEI}: {fehler}"))?;
        if !namen.insert(server.name.clone()) {
            return Err(format!("{DATEI}: duplicate server name {}", server.name));
        }
    }
    Ok(datei.servers)
}

/// Liest die Konfigurationsdatei; `None`, wenn es sie nicht gibt.
///
/// # Errors
///
/// Gibt [`Fehler::Llama`] bei ungültiger Konfiguration oder [`Fehler::Io`] bei
/// Lesefehlern außer `NotFound` zurück.
pub fn gespeichert() -> Result<Option<Vec<Server>>, Fehler> {
    let Some(pfad) = datei_pfad() else {
        return Ok(None);
    };
    match std::fs::read_to_string(&pfad) {
        Ok(text) => parsen(&text)
            .map(Some)
            .map_err(|t| Fehler::Llama(crate::llama::Kategorie::KonfigUngueltig, t)),
        Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(fehler) => Err(Fehler::Io(fehler)),
    }
}

fn ollama_standard() -> Server {
    Server {
        name: "ollama".to_owned(),
        kind: "ollama".to_owned(),
        base_url: LOKAL_BASE_URL_STANDARD.to_owned(),
        managed: None,
    }
}

/// Serialisiert die Serverliste so, wie sie in `local-servers.json` steht (formatiert, mit
/// abschliessendem Zeilenumbruch). Geschrieben wird nur ueber den Schreiber.
pub(crate) fn serialisieren(server: &[Server]) -> Result<String, Fehler> {
    let datei = Datei {
        version: 1,
        servers: server.to_vec(),
    };
    let mut text = serde_json::to_string_pretty(&datei)
        .map_err(|fehler| Fehler::Bedienung(fehler.to_string()))?;
    text.push('\n');
    Ok(text)
}

/// True, wenn es noch keine Serverliste gibt und `KALNOR_LOCAL_BASE_URL` sie nicht ersetzt:
/// die Datei entsteht dann nur ueber einen Plan `adopt` mit Vorschau (E4).
#[must_use]
pub fn startliste_noetig() -> bool {
    let ersetzt = std::env::var(LOKAL_BASE_URL_VARIABLE).is_ok_and(|w| !w.is_empty());
    !ersetzt && datei_pfad().is_some_and(|p| std::fs::symlink_metadata(p).is_err())
}

/// Ergebnis von [`hinzufuegen`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hinzu {
    /// Neuer Eintrag.
    Neu,
    /// Ein gleichnamiger Eintrag wurde ersetzt (nur mit `ersetzen`).
    Ersetzt,
}

/// Fehler von [`hinzufuegen`]: der Namenskonflikt ist von allen anderen Fehlern getrennt, damit
/// die Web-Route ihn auf 409 abbilden kann, ohne vorher zu pruefen (Check-then-act).
#[derive(Debug)]
pub enum HinzuFehler {
    /// Ein gleichnamiger Server steht schon in der Datei und `ersetzen` war nicht gesetzt.
    Existiert(String),
    /// Jeder andere Fehler.
    Anderer(Fehler),
}

impl From<Fehler> for HinzuFehler {
    fn from(fehler: Fehler) -> Self {
        Self::Anderer(fehler)
    }
}

impl From<HinzuFehler> for Fehler {
    fn from(fehler: HinzuFehler) -> Self {
        match fehler {
            HinzuFehler::Existiert(name) => Fehler::Bedienung(format!(
                "local add: server {} already exists; use --replace to overwrite",
                crate::terminal::terminal_sicher_zeile(&name)
            )),
            HinzuFehler::Anderer(fehler) => fehler,
        }
    }
}

/// Die Aenderung ist uebernommen; nur der Verlaufseintrag fehlt noch (Abschnitt 4.2, Schritt 9).
fn nachbereitung_melden(fehlgeschlagen: bool) {
    if fehlgeschlagen {
        eprintln!("local: saved, post-processing failed; will retry on next access.");
    }
}

fn schreib_fehler(fehler: SchreibFehler) -> HinzuFehler {
    if fehler.kat == Kat::ServerExists {
        HinzuFehler::Existiert(fehler.detail)
    } else {
        HinzuFehler::Anderer(fehler.into())
    }
}

/// Fuegt einen Server hinzu. Gibt es schon einen gleichnamigen, ist das ohne `ersetzen` ein
/// Fehler ([`HinzuFehler::Existiert`], als CLI-Fehler Exit 2, E12): kein stilles Ersetzen. Gibt
/// es die Datei noch nicht, entsteht sie nicht hier: `startlist_needed`, die Startliste
/// legt nur ein Plan `adopt` an (E4). Geschrieben wird ueber den Schreiber (Sperre, Sicherung,
/// Verlauf).
///
/// # Errors
///
/// Gibt [`HinzuFehler`] zurück, wenn der Server bereits existiert, die Startliste fehlt
/// oder das Schreiben fehlschlägt.
pub fn hinzufuegen(server: Server, ersetzen: bool) -> Result<Hinzu, HinzuFehler> {
    hinzufuegen_mit(|_| Ok(server), ersetzen).map(|(_, hinzu)| hinzu)
}

/// Wie [`hinzufuegen`], aber der Server entsteht unter der Listen-Sperre aus dem gespeicherten
/// Stand (etwa mit einem freien Port): zwei parallele Aufrufe sehen sich so nie gleichzeitig
/// dieselbe Wahl treffen.
///
/// # Errors
///
/// Gibt [`HinzuFehler`] zurück, wenn `bauen`, die Konflikterkennung oder das Schreiben fehlschlägt.
pub fn hinzufuegen_mit(
    bauen: impl FnOnce(&[Server]) -> Result<Server, Fehler>,
    ersetzen: bool,
) -> Result<(Server, Hinzu), HinzuFehler> {
    let ergebnis = schreiber::aendern(Absicht::ServerHinzu {
        bauen: Box::new(bauen),
        ersetzen,
    })
    .map_err(schreib_fehler)?;
    if ergebnis.keine_aenderung {
        eprintln!("local: no change; file left unchanged.");
    }
    nachbereitung_melden(ergebnis.followup_failed);
    let hinzu = if ergebnis.ersetzt {
        Hinzu::Ersetzt
    } else {
        Hinzu::Neu
    };
    let server = ergebnis
        .server
        .ok_or_else(|| Fehler::Bedienung("local: writer missing server".to_owned()))?;
    Ok((server, hinzu))
}

/// Entfernt einen Server aus der Datei; `false`, wenn er nicht drin steht (auch ohne Datei).
///
/// # Errors
///
/// Gibt Fehler des Schreibers zurück, außer wenn der Server nicht vorhanden ist.
pub fn entfernen(name: &str) -> Result<bool, Fehler> {
    match schreiber::aendern(Absicht::ServerWeg {
        name: name.to_owned(),
    }) {
        Ok(u) => {
            nachbereitung_melden(u.followup_failed);
            Ok(true)
        }
        Err(f) if f.kat == Kat::ServerUnknown => Ok(false),
        Err(f) => Err(f.into()),
    }
}

fn hole_json(url: &str) -> Result<Value, String> {
    loopback_url_pruefen(url).map_err(|e| e.to_string())?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(FRIST))
        .max_redirects(0)
        .build()
        .into();
    let mut antwort = agent.get(url).call().map_err(|fehler| fehler.to_string())?;
    if antwort.status().as_u16() != 200 {
        return Err(format!("HTTP {}", antwort.status().as_u16()));
    }
    let mut bytes = Vec::new();
    antwort
        .body_mut()
        .as_reader()
        .take(ANTWORT_GRENZE + 1)
        .read_to_end(&mut bytes)
        .map_err(|fehler| fehler.to_string())?;
    if bytes.len() as u64 > ANTWORT_GRENZE {
        return Err("Response too large".to_owned());
    }
    serde_json::from_slice(&bytes).map_err(|fehler| fehler.to_string())
}

fn modell_ids(antwort: &Value) -> Vec<String> {
    antwort
        .get("data")
        .and_then(Value::as_array)
        .map(|liste| {
            liste
                .iter()
                .filter_map(|eintrag| eintrag.get("id").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn ollama_modelle(origin: &str) -> Result<Vec<ModellInfo>, String> {
    let ps = hole_json(&format!("{origin}/api/ps"));
    let tags = hole_json(&format!("{origin}/api/tags"));
    // Erreichbar, wenn eine der beiden Abfragen klappt.
    if let (Err(fehler), Err(_)) = (&tags, &ps) {
        return Err(fehler.clone());
    }
    let tags = tags.unwrap_or(Value::Null);
    let ps = ps.unwrap_or(Value::Null);
    let geladen: Vec<(String, Option<u64>)> = ps
        .get("models")
        .and_then(Value::as_array)
        .map(|liste| {
            liste
                .iter()
                .filter_map(|modell| {
                    let name = modell.get("name").and_then(Value::as_str)?.to_owned();
                    Some((name, modell.get("context_length").and_then(Value::as_u64)))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut modelle = Vec::new();
    for modell in tags
        .get("models")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let Some(name) = modell.get("name").and_then(Value::as_str) else {
            continue;
        };
        let kann_text = modell
            .get("capabilities")
            .and_then(Value::as_array)
            .is_none_or(|liste| liste.iter().any(|f| f.as_str() == Some("completion")));
        if !kann_text {
            continue;
        }
        let kann_vision = modell
            .get("capabilities")
            .and_then(Value::as_array)
            .map(|liste| liste.iter().any(|f| f.as_str() == Some("vision")));
        let groesse = modell.get("size").and_then(Value::as_u64).unwrap_or(0);
        let gb = format!("{:.1} GB", groesse as f64 / 1_000_000_000.0);
        let beschreibung = match modell
            .pointer("/details/parameter_size")
            .and_then(Value::as_str)
        {
            Some(parameter) => format!("Parameters {parameter}, file size {gb}"),
            None => format!("File size {gb}"),
        };
        let im_speicher = geladen.iter().find(|(geladen, _)| geladen == name);
        modelle.push(ModellInfo {
            id: name.to_owned(),
            loaded: Some(im_speicher.is_some()),
            context: im_speicher.and_then(|(_, kontext)| *kontext),
            vision: kann_vision,
            description: beschreibung,
        });
    }
    // Geladene Modelle, die /api/tags nicht listet (z. B. nur /api/ps erreichbar).
    for (name, kontext) in &geladen {
        if !modelle.iter().any(|modell| &modell.id == name) {
            modelle.push(ModellInfo {
                id: name.clone(),
                loaded: Some(true),
                context: *kontext,
                vision: None,
                description: String::new(),
            });
        }
    }
    Ok(modelle)
}

fn strata_modelle(origin: &str) -> Result<Vec<ModellInfo>, String> {
    let gesundheit = hole_json(&format!("{origin}/health"))?;
    if gesundheit.get("service").and_then(Value::as_str) != Some("strata") {
        return Err("does not respond as Strata".to_owned());
    }
    let geladen_name = gesundheit.get("model").and_then(Value::as_str);
    let ist_geladen = gesundheit
        .get("loaded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let kontext = gesundheit.get("max_context").and_then(Value::as_u64);
    let mut ids = hole_json(&format!("{origin}/v1/models"))
        .map(|antwort| modell_ids(&antwort))
        .unwrap_or_default();
    if let Some(name) = geladen_name
        && !ids.iter().any(|id| id == name)
    {
        ids.push(name.to_owned());
    }
    Ok(ids
        .into_iter()
        .map(|id| {
            let ist_das = ist_geladen && geladen_name == Some(id.as_str());
            ModellInfo {
                loaded: Some(ist_das),
                context: if ist_das { kontext } else { None },
                vision: None,
                description: String::new(),
                id,
            }
        })
        .collect())
}

fn openai_modelle(origin: &str) -> Result<Vec<ModellInfo>, String> {
    let antwort = hole_json(&format!("{origin}/v1/models"))?;
    Ok(modell_ids(&antwort)
        .into_iter()
        .map(|id| ModellInfo {
            id,
            loaded: None,
            context: None,
            vision: None,
            description: String::new(),
        })
        .collect())
}

/// Fragt einen Server ab (Frist 1 s je Anfrage). Antwortet er nicht, ist
/// `reachable` falsch und `error` gesetzt; nie ein Panic oder Fehlerrueckgabe.
#[must_use]
pub fn abfragen(server: &Server) -> ServerStatus {
    let origin = server.origin();
    let ergebnis = match server.kind.as_str() {
        "ollama" => ollama_modelle(&origin),
        "strata" => strata_modelle(&origin),
        _ => openai_modelle(&origin),
    };
    let (reachable, error, models) = match ergebnis {
        Ok(modelle) => (true, None, modelle),
        Err(fehler) => (false, Some(fehler), Vec::new()),
    };
    let mut status = ServerStatus {
        name: server.name.clone(),
        kind: server.kind.clone(),
        base_url: server.base_url.clone(),
        reachable,
        error,
        models,
        managed_state: None,
    };
    if let Some(verwaltet) = &server.managed {
        let zustand = crate::llama::lauf::status(server).map_or("unbekannt", |z| z.state.text());
        status.managed_state = Some(zustand.to_owned());
        // Ein gestoppter verwalteter Server startet beim Lauf selbst: sein Modell ist waehlbar.
        if !status.reachable && zustand == "gestoppt" {
            status.models.push(ModellInfo {
                id: verwaltet.alias_oder(&server.name).to_owned(),
                loaded: Some(false),
                context: Some(u64::from(verwaltet.ctx)),
                vision: None,
                description: verwaltet_beschreibung(&verwaltet.model),
            });
        }
    }
    status
}

fn parallel_abfragen(server: &[Server]) -> Vec<ServerStatus> {
    std::thread::scope(|bereich| {
        let handles: Vec<_> = server
            .iter()
            .map(|eintrag| bereich.spawn(move || abfragen(eintrag)))
            .collect();
        handles
            .into_iter()
            .zip(server)
            .map(|(handle, eintrag)| {
                handle.join().unwrap_or_else(|_| ServerStatus {
                    name: eintrag.name.clone(),
                    kind: eintrag.kind.clone(),
                    base_url: eintrag.base_url.clone(),
                    reachable: false,
                    error: Some("Request cancelled".to_owned()),
                    models: Vec::new(),
                    managed_state: None,
                })
            })
            .collect()
    })
}

/// Debug-Haken fuer Tests: ersetzt die Kandidaten der Erkennung durch `NAME:ART:PORT`, durch
/// Komma getrennt; `none` heisst keine Kandidaten. Im Release-Build ohne Wirkung.
pub const ERKENNUNG_ENV: &str = "KALNOR_LOCAL_ERKENNUNG";

/// Kandidaten der Erkennung: Name, Art und Port auf 127.0.0.1.
fn erkennungskandidaten() -> Vec<(String, String, u16)> {
    if cfg!(debug_assertions)
        && let Some(wert) = std::env::var(ERKENNUNG_ENV).ok().filter(|w| !w.is_empty())
    {
        return wert
            .split(',')
            .filter_map(|teil| {
                let mut felder = teil.split(':');
                let (name, art, port) = (felder.next()?, felder.next()?, felder.next()?);
                Some((name.to_owned(), art.to_owned(), port.parse().ok()?))
            })
            .collect();
    }
    [
        ("ollama", "ollama", 11434_u16),
        ("strata", "strata", 8080),
        ("strata", "strata", 8090),
        ("llamacpp", "llamacpp", 8080),
        ("lmstudio", "lmstudio", 1234),
    ]
    .into_iter()
    .map(|(n, a, p)| (n.to_owned(), a.to_owned(), p))
    .collect()
}

/// Automatische Erkennung auf 127.0.0.1; Ollama steht immer in der Liste.
#[must_use]
pub fn erkennen() -> Vec<ServerStatus> {
    let server: Vec<Server> = erkennungskandidaten()
        .into_iter()
        .map(|(name, art, port)| Server {
            name,
            kind: art,
            base_url: format!("http://127.0.0.1:{port}/v1"),
            managed: None,
        })
        .collect();
    let stati = parallel_abfragen(&server);
    let mut ergebnis: Vec<ServerStatus> = Vec::new();
    for status in stati {
        let ist_ollama = status.kind == "ollama";
        if !status.reachable && !ist_ollama {
            continue;
        }
        // Port 8080 gehoert entweder Strata oder llama.cpp, nie beiden.
        if status.kind == "llamacpp"
            && ergebnis
                .iter()
                .any(|bekannt| bekannt.base_url == status.base_url)
        {
            continue;
        }
        let mut status = status;
        if status.kind == "strata" && ergebnis.iter().any(|b| b.name == "strata") {
            let port = status.base_url.rsplit(':').next().unwrap_or_default();
            let port = port.trim_end_matches("/v1").to_owned();
            status.name = format!("strata-{port}");
        }
        ergebnis.push(status);
    }
    ergebnis
}

/// Die wirksame Serverliste: `KALNOR_LOCAL_BASE_URL` (nur Ollama, fuer
/// Tests), sonst die Konfigurationsdatei, sonst `None` (automatische
/// Erkennung).
fn feste_liste() -> Result<Option<Vec<Server>>, Fehler> {
    if let Ok(url) = std::env::var(LOKAL_BASE_URL_VARIABLE)
        && !url.is_empty()
    {
        let server = Server {
            name: "ollama".to_owned(),
            kind: "ollama".to_owned(),
            base_url: url,
            managed: None,
        };
        server
            .pruefen()
            .map_err(|t| Fehler::Llama(crate::llama::Kategorie::KonfigUngueltig, t))?;
        return Ok(Some(vec![server]));
    }
    gespeichert()
}

/// Die Server ohne Zustandsabfrage (Konfiguration, Test-Umgebungsvariable) oder
/// die automatisch erkannten.
///
/// # Errors
///
/// Gibt Fehler aus [`feste_liste`] zurück, wenn die gespeicherte Liste ungültig oder unlesbar ist.
pub fn server_liste() -> Result<Vec<Server>, Fehler> {
    Ok(match feste_liste()? {
        Some(liste) => liste,
        None => erkennen()
            .into_iter()
            .map(|s| Server {
                name: s.name,
                kind: s.kind,
                base_url: s.base_url,
                managed: None,
            })
            .collect(),
    })
}

/// Alle Server mit Zustand (Konfiguration oder Erkennung).
///
/// # Errors
///
/// Gibt Fehler aus [`feste_liste`] zurück, wenn die gespeicherte Liste ungültig oder unlesbar ist.
pub fn status_alle() -> Result<Vec<ServerStatus>, Fehler> {
    Ok(match feste_liste()? {
        Some(liste) => parallel_abfragen(&liste),
        None => erkennen(),
    })
}

/// Wie [`status_alle`], fuer die Web-API (siehe [`ServerStatus::fuer_web`]).
///
/// # Errors
///
/// Gibt Fehler aus [`status_alle`] zurück.
pub fn status_alle_fuer_web() -> Result<Vec<ServerStatus>, Fehler> {
    Ok(status_alle()?
        .into_iter()
        .map(ServerStatus::fuer_web)
        .collect())
}

/// Zerlegt eine Modell-ID in (Server, Modell); `None` als Server heisst:
/// unpraefixiert, also Ollama.
fn zerlegen<'a>(id: &'a str, bekannt: &dyn Fn(&str) -> bool) -> (Option<&'a str>, &'a str) {
    match id.split_once(':') {
        Some((kopf, rest)) if bekannt(kopf) => (Some(kopf), rest),
        _ => (None, id),
    }
}

fn ist_standardname(name: &str) -> bool {
    let basis = name.split('-').next().unwrap_or_default();
    matches!(basis, "ollama" | "strata" | "lmstudio" | "llamacpp")
}

/// Praefixiert eine unpraefixierte Modell-ID mit `ollama:` (bisheriges
/// Verhalten), damit sie in der Modellliste gefunden wird.
///
/// # Errors
///
/// Gibt Fehler aus [`feste_liste`] zurück, wenn die gespeicherte Liste ungültig oder unlesbar ist.
pub fn id_normalisieren(id: &str) -> Result<String, Fehler> {
    let liste = feste_liste()?;
    let bekannt = |name: &str| match &liste {
        Some(liste) => liste.iter().any(|server| server.name == name),
        None => ist_standardname(name),
    };
    Ok(match zerlegen(id, &bekannt) {
        (Some(_), _) => id.to_owned(),
        (None, modell) => format!("ollama:{modell}"),
    })
}

/// Ziel eines Laufs: Server und Modellname beim Server.
#[derive(Debug, Clone)]
pub struct Ziel {
    /// Ausgewählter lokaler Server.
    pub server: Server,
    /// Modellname ohne Serverpräfix.
    pub modell: String,
}

/// Loest `--model` auf. Ohne Angabe gilt das Standardmodell auf Ollama.
/// Prueft die Loopback-Grenze, bevor irgendetwas gestartet wird.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn der Modellname fehlt, der Server nicht
/// gefunden oder nicht erreichbar ist oder die Serverprüfung fehlschlägt.
pub fn aufloesen(modell: Option<&str>) -> Result<Ziel, Fehler> {
    let id = modell.unwrap_or(LOKAL_MODELL_STANDARD);
    let liste = feste_liste()?;
    let bekannt = |name: &str| match &liste {
        Some(liste) => liste.iter().any(|server| server.name == name),
        None => ist_standardname(name),
    };
    let (kopf, rest) = zerlegen(id, &bekannt);
    if rest.is_empty() {
        return Err(Fehler::Bedienung(format!(
            "run: missing model name in {id:?}"
        )));
    }
    let server = match kopf {
        None => liste
            .as_deref()
            .and_then(|liste| {
                liste
                    .iter()
                    .find(|server| server.name == "ollama")
                    .or_else(|| liste.iter().find(|server| server.kind == "ollama"))
            })
            .cloned()
            .unwrap_or_else(ollama_standard),
        Some(name) => {
            let gefunden = match &liste {
                Some(liste) => liste.iter().find(|server| server.name == name).cloned(),
                None => erkennen()
                    .into_iter()
                    .find(|status| status.name == name && status.reachable)
                    .map(|status| Server {
                        name: status.name,
                        kind: status.kind,
                        base_url: status.base_url,
                        managed: None,
                    }),
            };
            gefunden.ok_or_else(|| {
                Fehler::Bedienung(format!(
                    "run: local server {name} not found or unreachable \
                     (see `kalnor local list`)"
                ))
            })?
        }
    };
    server
        .pruefen()
        .map_err(|fehler| Fehler::Bedienung(format!("run: {fehler}")))?;
    Ok(Ziel {
        server,
        modell: rest.to_owned(),
    })
}

/// Prueft `--reasoning` gegen Stufe und Serverart.
///
/// # Errors
///
/// Gibt [`Fehler::Bedienung`] zurück, wenn die Stufe ungültig ist oder die Serverart
/// kein `reasoning_effort` unterstützt.
pub fn reasoning_pruefen(server: &Server, stufe: &str) -> Result<(), Fehler> {
    if !REASONING_STUFEN.contains(&stufe) {
        return Err(Fehler::Bedienung(format!(
            "run: invalid reasoning level {stufe} (allowed: {})",
            REASONING_STUFEN.join(", ")
        )));
    }
    if !server.kennt_reasoning() {
        return Err(Fehler::Bedienung(format!(
            "run: server {} (kind {}) does not support reasoning_effort",
            server.name, server.kind
        )));
    }
    Ok(())
}

/// Menschenlesbare Liste fuer `kalnor local list`. Alles, was ein Server meldet
/// (Modell-IDs, Fehlertexte) oder aus der Konfiguration stammt, laeuft durch
/// `terminal_sicher_zeile`: kein Steuerzeichen, keine vorgetaeuschte Zeile.
#[must_use]
pub fn liste_text(stati: &[ServerStatus]) -> String {
    use crate::terminal::terminal_sicher_zeile as sicher;
    let mut text = String::new();
    if stati.is_empty() {
        return "No local servers found.\n".to_owned();
    }
    for status in stati {
        let zustand = if status.reachable {
            "erreichbar".to_owned()
        } else {
            format!(
                "unreachable ({})",
                sicher(status.error.as_deref().unwrap_or("unbekannt"))
            )
        };
        let verwaltet = status
            .managed_state
            .as_ref()
            .map_or(String::new(), |z| format!("  [verwaltet: {}]", sicher(z)));
        text.push_str(&format!(
            "{}  {}  {}  {}{verwaltet}\n",
            sicher(&status.name),
            sicher(&status.kind),
            sicher(&status.base_url),
            zustand
        ));
        for modell in &status.models {
            let geladen = match modell.loaded {
                Some(true) => "geladen",
                Some(false) => "not loaded",
                None => "load state unknown",
            };
            let kontext = modell
                .context
                .map_or(String::new(), |kontext| format!(", Kontext {kontext}"));
            text.push_str(&format!(
                "  {}  ({geladen}{kontext})\n",
                sicher(&status.praefix_id(&modell.id))
            ));
        }
    }
    text
}

/// JSON fuer CLI und Web-API.
#[must_use]
pub fn liste_json(stati: &[ServerStatus]) -> Value {
    json!({"servers": stati})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_beschreibung_verwalteter_modelle_ohne_pfad() {
        let eintrag = |id: &str, text: String| ModellInfo {
            id: id.to_owned(),
            loaded: Some(false),
            context: None,
            vision: None,
            description: text,
        };
        let status = ServerStatus {
            name: "llama".to_owned(),
            kind: "llamacpp".to_owned(),
            base_url: "http://127.0.0.1:8091/v1".to_owned(),
            reachable: false,
            error: None,
            models: vec![
                eintrag("a", verwaltet_beschreibung("/geheim/dir/x.gguf")),
                eintrag("b", verwaltet_beschreibung("ollama:qwen3:8b")),
                eintrag("c", "File size 1.0 GB".to_owned()),
            ],
            managed_state: Some("gestoppt".to_owned()),
        }
        .fuer_web();
        let texte: Vec<&str> = status
            .models
            .iter()
            .map(|m| m.description.as_str())
            .collect();
        assert_eq!(
            texte,
            [
                "managed, starts on run (x.gguf)",
                "managed, starts on run (ollama:qwen3:8b)",
                "File size 1.0 GB"
            ]
        );
    }

    /// Fremdtext vom Server (Modell-ID, Fehlertext) darf weder Steuerzeichen noch eine
    /// vorgetaeuschte Zeile in `kalnor local list` erzeugen.
    #[test]
    fn liste_text_filtert_servertext() {
        let boese = "m\x1b[2J\x1b]52;c;ZXZpbA==\x07\u{9b}31m\u{202e}x\nlocal  fake  http://x  erreichbar\r\u{7f}";
        let status = |erreichbar: bool| ServerStatus {
            name: "s".to_owned(),
            kind: "ollama".to_owned(),
            base_url: "http://127.0.0.1:1/v1".to_owned(),
            reachable: erreichbar,
            error: Some(boese.to_owned()),
            models: vec![ModellInfo {
                id: boese.to_owned(),
                loaded: Some(true),
                context: None,
                vision: None,
                description: boese.to_owned(),
            }],
            managed_state: Some(boese.to_owned()),
        };
        for text in [liste_text(&[status(true)]), liste_text(&[status(false)])] {
            assert!(
                !text.chars().any(|c| c != '\n' && c.is_control()),
                "Steuerzeichen: {text:?}"
            );
            assert!(!text.contains('\u{202e}'), "{text:?}");
            // Keine vorgetaeuschte Zeile: jede Zeile beginnt mit `s ` oder zwei Leerzeichen.
            for zeile in text.lines() {
                assert!(
                    zeile.starts_with("s  ") || zeile.starts_with("  "),
                    "{zeile:?}"
                );
            }
        }
    }

    fn server(name: &str, kind: &str, url: &str) -> Server {
        Server {
            name: name.to_owned(),
            kind: kind.to_owned(),
            base_url: url.to_owned(),
            managed: None,
        }
    }

    #[test]
    fn nur_loopback_wird_akzeptiert() {
        for gut in [
            "http://127.0.0.1:8090/v1",
            "http://127.1.2.3:1/v1",
            "http://localhost:11434",
            "http://[::1]:8080/v1",
        ] {
            assert!(server("a", "strata", gut).pruefen().is_ok(), "{gut}");
        }
        for schlecht in [
            "http://192.168.1.5:8090/v1",
            "http://example.com/v1",
            "http://127.0.0.1@evil.example/v1",
            "http://0.0.0.0:8080/v1",
            "https://10.0.0.1/v1",
            "ftp://127.0.0.1/v1",
            "http://127.0.0.1.evil.example/v1",
            "http://[::2]/v1",
        ] {
            assert!(
                server("a", "strata", schlecht).pruefen().is_err(),
                "{schlecht}"
            );
        }
    }

    #[test]
    fn datei_wird_beim_laden_geprueft() {
        let gut = r#"{"version":1,"servers":[{"name":"s","kind":"strata","base_url":"http://127.0.0.1:8090"}]}"#;
        assert_eq!(parsen(gut).unwrap().len(), 1);
        let fremd = gut.replace("127.0.0.1", "192.168.0.9");
        assert!(parsen(&fremd).unwrap_err().contains("loopback"));
        assert!(parsen(&gut.replace("\"version\":1", "\"version\":2")).is_err());
        assert!(parsen(&gut.replace("strata\",", "wasauchimmer\",")).is_err());
        let doppelt = r#"{"version":1,"servers":[
            {"name":"s","kind":"strata","base_url":"http://127.0.0.1:1"},
            {"name":"s","kind":"ollama","base_url":"http://127.0.0.1:2"}]}"#;
        assert!(parsen(doppelt).unwrap_err().contains("duplicate"));
    }

    #[test]
    fn origin_und_v1_url_sind_stabil() {
        let a = server("a", "strata", "http://127.0.0.1:8090/");
        let b = server("a", "strata", "http://127.0.0.1:8090/v1");
        assert_eq!(a.origin(), "http://127.0.0.1:8090");
        assert_eq!(b.origin(), a.origin());
        assert_eq!(a.v1_url(), "http://127.0.0.1:8090/v1");
    }

    #[test]
    fn praefix_trennt_nur_bekannte_server() {
        let bekannt = |name: &str| ist_standardname(name);
        assert_eq!(
            zerlegen("strata:qwen3.8-flash-next-q2_0", &bekannt),
            (Some("strata"), "qwen3.8-flash-next-q2_0")
        );
        assert_eq!(
            zerlegen("ollama:qwen3-coder:30b", &bekannt),
            (Some("ollama"), "qwen3-coder:30b")
        );
        assert_eq!(zerlegen("qwen3:8b", &bekannt), (None, "qwen3:8b"));
        assert_eq!(
            zerlegen("kalnor-qwen3-coder:30b-32k", &bekannt),
            (None, "kalnor-qwen3-coder:30b-32k")
        );
    }

    #[test]
    fn reasoning_nur_bei_bekannter_art() {
        let strata = server("s", "strata", "http://127.0.0.1:1");
        let llama = server("l", "llamacpp", "http://127.0.0.1:2");
        let unbekannt = server("u", "unknown", "http://127.0.0.1:3");
        assert!(reasoning_pruefen(&strata, "high").is_ok());
        assert!(reasoning_pruefen(&strata, "off").is_ok());
        assert!(reasoning_pruefen(&strata, "xhigh").is_err());
        assert!(reasoning_pruefen(&llama, "off").is_ok());
        assert!(reasoning_pruefen(&llama, "low").is_ok());
        assert!(reasoning_pruefen(&unbekannt, "low").is_err());
    }
}
