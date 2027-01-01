use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use kalnor_ledger::preise::PreisTabelle;
use kalnor_protocol::Wert;

use crate::backend::Backend;
use crate::einstellungen::{fremd, sonde, uebersicht};
use crate::lokal;

#[derive(Debug, Clone, Serialize)]
pub(super) struct Modell {
    id: String,
    name: String,
    #[serde(rename = "description")]
    beschreibung: String,
    #[serde(rename = "default")]
    standard: bool,
    /// Nur Backend local: Name des Servers (Praefix der ID).
    #[serde(skip_serializing_if = "Option::is_none")]
    server: Option<String>,
    /// Nur Backend local: Art des Servers.
    #[serde(skip_serializing_if = "Option::is_none")]
    server_kind: Option<String>,
    /// Nur Backend local: geladen (None = unbekannt).
    #[serde(skip_serializing_if = "Option::is_none")]
    loaded: Option<bool>,
    /// Nur Backend local: Kontext in Tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<u64>,
    /// Vision-Unterstuetzung (`Some(true)`/`Some(false)` oder `None`, falls unbekannt).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) vision: Option<bool>,
    /// Vom Modell unterstuetzte Effort-Stufen (z. B. `anthropic-api`, `agy`).
    #[serde(skip_serializing_if = "Option::is_none")]
    effort_levels: Option<Vec<String>>,
    /// Stufe, die ohne Wahl gilt, sofern Kalnor sie selbst festlegt (gruppierte `agy`-Modelle);
    /// sonst unbekannt und nicht gesetzt.
    #[serde(skip_serializing_if = "Option::is_none")]
    effort_default: Option<String>,
    /// Konkrete `agy`-CLI-Slugs je Effort-Stufe `(stufe, slug)` fuer gruppierte Modelle.
    #[serde(skip)]
    agy_varianten: Vec<(String, String)>,
}

impl Modell {
    fn neu(id: String, name: String, beschreibung: String) -> Self {
        Self {
            id,
            name,
            beschreibung,
            standard: false,
            server: None,
            server_kind: None,
            loaded: None,
            context: None,
            vision: None,
            effort_levels: None,
            effort_default: None,
            agy_varianten: Vec::new(),
        }
    }

    pub(super) fn enthaelt(&self, id: &str) -> bool {
        self.id == id || self.agy_varianten.iter().any(|(_, slug)| slug == id)
    }

    pub(super) fn effort_erlaubt(&self, stufe: &str) -> bool {
        self.effort_levels
            .as_ref()
            .is_none_or(|levels| levels.iter().any(|l| l == stufe))
    }
}

/// Ob das gewaehlte (oder Standard-)Modell Bilder unterstuetzt (`None` bei unbekannten
/// lokalen Servern wie llama.cpp/Strata wird nicht pauschal gesperrt; explizites
/// `Some(false)` wird abgelehnt).
pub(super) fn vision_unterstuetzt(modelle: &[Modell], gewaehlt: Option<&str>) -> bool {
    let ziel = gewaehlt.and_then(|id| modelle.iter().find(|m| m.id == id));
    let modell = ziel
        .or_else(|| modelle.iter().find(|m| m.standard))
        .or_else(|| modelle.first());
    modell.is_none_or(|m| m.vision != Some(false))
}

#[derive(Deserialize)]
struct CodexCache {
    models: Vec<CodexModell>,
}

#[derive(Deserialize)]
struct CodexModell {
    slug: String,
    display_name: String,
    #[serde(default)]
    description: String,
    visibility: String,
}

pub(crate) fn klasse_name(backend: Backend) -> &'static str {
    match backend {
        Backend::Claude | Backend::Codex | Backend::Agy => "subscription",
        Backend::Anbieter(_) => "external",
        Backend::Lokal => "local",
    }
}

/// Schluessel in der Preistabelle (`price_provider` des Registry-Eintrags, sonst die `id`).
fn preis_schluessel(backend: Backend) -> &'static str {
    backend
        .eintrag()
        .and_then(|a| a.price_provider.as_deref())
        .unwrap_or_else(|| backend.name())
}

/// Anzeigename und Datenschutzhinweis eines Registry-Anbieters (`display_name`, `data_note`;
/// ohne Hinweis ein allgemeiner mit dem Host).
fn anbieter_texte(backend: Backend) -> (String, String) {
    let Some(a) = backend.eintrag() else {
        return (
            "External provider (API)".to_owned(),
            "Data is sent to the provider".to_owned(),
        );
    };
    let hinweis = a
        .data_note
        .clone()
        .unwrap_or_else(|| format!("Daten gehen an {} ({})", a.display_name, a.host()));
    (format!("{} (API)", a.display_name), hinweis)
}

/// Alle vier Stufen (auch gesperrte); Quelle ist `crate::zugriff`.
pub(crate) fn zugriff_stufen(backend: Backend) -> Vec<&'static str> {
    crate::zugriff::stufen_namen(backend)
}

/// Ob die Stufe gewaehlt werden darf (bekannt und nicht gesperrt).
pub(crate) fn zugriff_erlaubt(backend: Backend, stufe: &str) -> bool {
    crate::zugriff::erlaubt(backend, stufe)
}

pub(super) fn zugriff_json(backend: Backend) -> Value {
    crate::zugriff::access_json(backend)
}

/// Synchroner Einstieg fuer den Terminal-Chat ausserhalb einer Runtime.
///
/// # Errors
/// Gibt den I/O-Fehler beim Einrichten der lokalen Runtime zurueck.
pub(crate) fn backend_liste_sync(
    preise: &PreisTabelle,
    filter: Option<Backend>,
) -> std::io::Result<Vec<Value>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    Ok(runtime.block_on(backend_liste_gefiltert(preise, filter, false)))
}

/// Schnelle synchrone Backend- und Modellliste ohne Subprozesse oder Netzabfragen.
/// Nutzt fuer `agy` ausschliesslich den RAM-/Festplatten-Cache bzw. Fallback und liest
/// fuer `local` nur die gespeicherte Serverkonfiguration.
pub(crate) fn backend_liste_schnell(preise: &PreisTabelle) -> Vec<Value> {
    let gespeicherte_server = crate::lokal::gespeichert()
        .ok()
        .flatten()
        .unwrap_or_default();
    let lokal_erreichbar = !gespeicherte_server.is_empty();
    let lokal_grund = if lokal_erreichbar {
        ""
    } else {
        "No local server configured"
    };
    let mut eintraege = Vec::new();
    for &backend in Backend::alle() {
        let modelle = match backend {
            Backend::Claude => claude_modelle(),
            Backend::Codex => codex_modelle(),
            Backend::Agy => agy_modelle_aus_gruppen(crate::agy::agy_modelle_sofort()),
            Backend::Anbieter(_) => anbieter_modelle(preise, backend),
            Backend::Lokal => Vec::new(),
        };
        let standardmodell = standardmodell(&modelle);
        let (anbieter, klasse_text, startbar, grund) =
            backend_meta(backend, lokal_erreichbar, lokal_grund);
        eintraege.push(json!({
            "backend": backend.name(),
            "servers": None::<Value>,
            "agents": None::<Value>,
            "class": klasse_name(backend),
            "provider": anbieter,
            "class_text": klasse_text,
            "default_model": standardmodell,
            "models": modelle,
            "access": zugriff_json(backend),
            "startable": startbar,
            "reason": grund,
        }));
    }
    eintraege
}

/// Gemeinsame Backend- und Modellauswahl fuer Web und Terminal-Chat.
pub(super) async fn backend_liste(preise: &PreisTabelle) -> Vec<Value> {
    backend_liste_gefiltert(preise, None, true).await
}

fn backend_meta(
    backend: Backend,
    lokal_erreichbar: bool,
    lokal_grund: &str,
) -> (String, String, bool, Option<String>) {
    match backend {
        Backend::Claude | Backend::Codex | Backend::Agy => {
            // Startbar heisst: das Programm liegt im PATH (Aufloesung, kein Start).
            let name = backend.name();
            let gefunden = uebersicht::cli_programm_gefunden(name).is_some();
            let (anbieter, klasse_text) = match backend {
                Backend::Claude => (
                    "Anthropic (Abo)",
                    "Daten gehen an Anthropic, Abo-Bedingungen",
                ),
                Backend::Codex => ("OpenAI (Abo)", "Daten gehen an OpenAI, Abo-Bedingungen"),
                Backend::Agy => ("Google (Abo)", "Daten gehen an Google, Abo-Bedingungen"),
                _ => unreachable!(),
            };
            (
                anbieter.to_owned(),
                klasse_text.to_owned(),
                gefunden,
                (!gefunden).then(|| format!("{name} program not found")),
            )
        }
        Backend::Anbieter(_) => {
            let (anbieter, klasse_text) = anbieter_texte(backend);
            let eintrag = backend.eintrag();
            let herkunft = backend
                .herkunft()
                .unwrap_or(crate::anbieter::Herkunft::Konfig);
            let variable = eintrag
                .and_then(|a| a.schluessel_variable())
                .unwrap_or_default();
            let startbar = match eintrag {
                Some(a) if a.schluessel_variable().is_some() => {
                    a.schluessel_aufloesen(herkunft).is_some()
                }
                _ => true,
            };
            (
                anbieter,
                klasse_text,
                startbar,
                (!startbar).then(|| format!("{variable} missing")),
            )
        }
        Backend::Lokal => (
            "Lokale Server auf diesem Rechner".to_owned(),
            "Data stays on this machine".to_owned(),
            lokal_erreichbar,
            (!lokal_erreichbar).then(|| lokal_grund.to_owned()),
        ),
    }
}

async fn backend_liste_gefiltert(
    preise: &PreisTabelle,
    filter: Option<Backend>,
    mit_agents: bool,
) -> Vec<Value> {
    let braucht_lokal = filter.is_none_or(|backend| backend == Backend::Lokal);
    let braucht_agy = filter.is_none_or(|backend| backend == Backend::Agy);
    let (lokal_ergebnis, agy_ergebnis, agy_agents_ergebnis) = tokio::join!(
        async {
            if braucht_lokal {
                lokal_modelle().await
            } else {
                (Ok(Vec::new()), Vec::new())
            }
        },
        async {
            if braucht_agy {
                tokio::task::spawn_blocking(agy_modelle)
                    .await
                    .unwrap_or_else(|_| agy_fallback_modelle())
            } else {
                Vec::new()
            }
        },
        async {
            if braucht_agy && mit_agents {
                Some(
                    tokio::task::spawn_blocking(agy_agents)
                        .await
                        .unwrap_or_default(),
                )
            } else {
                None
            }
        },
    );
    let (lokal_stati, lokal_modelle) = lokal_ergebnis;
    let lokal_erreichbar = lokal_stati.as_ref().is_ok_and(|stati| {
        stati
            .iter()
            .any(|status| status.reachable || status.managed_state.as_deref() == Some("gestoppt"))
    });
    let lokal_grund = match &lokal_stati {
        Ok(_) => "No local server reachable".to_owned(),
        Err(fehler) => fehler.clone(),
    };
    let mut eintraege = Vec::new();
    for backend in Backend::alle()
        .iter()
        .copied()
        .filter(|backend| filter.is_none_or(|wahl| wahl == *backend))
    {
        let modelle = match backend {
            Backend::Claude => claude_modelle(),
            Backend::Codex => codex_modelle(),
            Backend::Agy => agy_ergebnis.clone(),
            Backend::Anbieter(_) => anbieter_modelle(preise, backend),
            Backend::Lokal => lokal_modelle.clone(),
        };
        let standardmodell = standardmodell(&modelle);
        let (anbieter, klasse_text, startbar, grund) =
            backend_meta(backend, lokal_erreichbar, &lokal_grund);
        let server = match (backend, &lokal_stati) {
            (Backend::Lokal, Ok(stati)) => Some(stati.clone()),
            _ => None,
        };
        let agents = match backend {
            Backend::Agy => agy_agents_ergebnis.clone(),
            _ => None,
        };
        eintraege.push(json!({
            "backend": backend.name(),
            "servers": server,
            "agents": agents,
            "class": klasse_name(backend),
            "provider": anbieter,
            "class_text": klasse_text,
            "default_model": standardmodell,
            "models": modelle,
            "access": zugriff_json(backend),
            "startable": startbar,
            "reason": grund,
        }));
    }
    eintraege
}

pub(super) async fn modelle_fuer(backend: Backend, preise: &PreisTabelle) -> Vec<Modell> {
    match backend {
        Backend::Claude => claude_modelle(),
        Backend::Codex => codex_modelle(),
        Backend::Agy => {
            tokio::task::spawn_blocking(
                || agy_modelle_aus_gruppen(crate::agy::agy_modelle_sofort()),
            )
            .await
            .unwrap_or_else(|_| agy_fallback_modelle())
        }
        Backend::Anbieter(_) => anbieter_modelle(preise, backend),
        Backend::Lokal => lokal_modelle_gecached().await,
    }
}

/// Wie [`modelle_fuer`], prueft fuer `local` bei einem Cache-Miss des gewaehlten Modells
/// einmalig live gegen die Serverliste nach.
pub(super) async fn modelle_fuer_start(
    backend: Backend,
    preise: &PreisTabelle,
    gewaehlt: Option<&str>,
) -> Vec<Modell> {
    let modelle = modelle_fuer(backend, preise).await;
    if backend == Backend::Lokal
        && !cfg!(test)
        && let Some(id) = gewaehlt
        && !modelle.iter().any(|eintrag| eintrag.enthaelt(id))
    {
        return lokal_modelle().await.1;
    }
    modelle
}

fn standardmodell(modelle: &[Modell]) -> Option<String> {
    modelle
        .iter()
        .find(|modell| modell.standard)
        .map(|modell| modell.id.clone())
}

pub(super) fn standard_oder_erstes(modelle: &[Modell]) -> Option<String> {
    standardmodell(modelle).or_else(|| modelle.first().map(|modell| modell.id.clone()))
}

fn setze_standard(modelle: &mut [Modell], standard: Option<&str>) {
    let standard_index = standard
        .and_then(|id| modelle.iter().position(|modell| modell.id == id))
        .unwrap_or(0);
    for (index, modell) in modelle.iter_mut().enumerate() {
        modell.standard = index == standard_index;
    }
}

fn claude_modelle() -> Vec<Modell> {
    let mut modelle = vec![
        Modell::neu(
            "claude-fable-5-2".to_owned(),
            "Fable 5.2".to_owned(),
            "Strongest model".to_owned(),
        ),
        Modell::neu(
            "claude-opus-5-5".to_owned(),
            "Opus 5.5".to_owned(),
            "Sehr stark".to_owned(),
        ),
        Modell::neu(
            "claude-sonnet-5-5".to_owned(),
            "Sonnet 5.5".to_owned(),
            "Ausgewogen".to_owned(),
        ),
        Modell::neu(
            "claude-haiku-5-5".to_owned(),
            "Haiku 5.5".to_owned(),
            "Fast and affordable".to_owned(),
        ),
    ];
    for modell in &mut modelle {
        modell.vision = Some(true);
    }
    setze_standard(&mut modelle, Some("claude-haiku-5-5"));
    modelle
}

fn codex_modelle() -> Vec<Modell> {
    let Some(home) = std::env::var_os("HOME").filter(|wert| !wert.is_empty()) else {
        return Vec::new();
    };
    let codex = PathBuf::from(home).join(".codex");
    let Ok(text) = std::fs::read_to_string(codex.join("models_cache.json")) else {
        return Vec::new();
    };
    let Ok(cache) = serde_json::from_str::<CodexCache>(&text) else {
        return Vec::new();
    };
    let mut modelle: Vec<Modell> = cache
        .models
        .into_iter()
        .filter(|modell| modell.visibility == "list")
        .map(|modell| {
            let mut m = Modell::neu(modell.slug, modell.display_name, modell.description);
            m.vision = Some(true);
            m
        })
        .collect();
    let standard = std::fs::read_to_string(codex.join("config.toml"))
        .ok()
        .and_then(|text| codex_standardmodell(&text));
    setze_standard(&mut modelle, standard.as_deref());
    modelle
}

const AGY_MODELLE_TTL: Duration = Duration::from_secs(60);

type AgyAgentsCache = Option<(Instant, PathBuf, Vec<String>)>;

fn agy_agents_cache() -> &'static Mutex<AgyAgentsCache> {
    static CACHE: Mutex<AgyAgentsCache> = Mutex::new(None);
    &CACHE
}

fn agy_agents() -> Vec<String> {
    if cfg!(test) {
        return Vec::new();
    }
    let Some(pfad) = uebersicht::cli_programm_gefunden("agy") else {
        return Vec::new();
    };
    if let Ok(cache) = agy_agents_cache().lock()
        && let Some((zeit, alt_pfad, liste)) = cache.as_ref()
        && alt_pfad == &pfad
        && zeit.elapsed() < AGY_MODELLE_TTL
    {
        return liste.clone();
    }
    let ergebnis = sonde::ausfuehren(sonde::Sondenart::AgyAgents, &pfad, None, None)
        .ok()
        .map(|aus| agy_agents_aus_ausgabe(&aus.stdout))
        .unwrap_or_default();
    if let Ok(mut cache) = agy_agents_cache().lock() {
        *cache = Some((Instant::now(), pfad, ergebnis.clone()));
    }
    ergebnis
}

fn agy_agent_gueltig(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.ends_with(':')
        && !matches!(
            name.to_ascii_lowercase().as_str(),
            "available" | "agents" | "error" | "none" | "no"
        )
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn agy_agents_aus_ausgabe(ausgabe: &str) -> Vec<String> {
    let mut liste = Vec::new();
    for zeile in ausgabe.lines() {
        let segment = zeile
            .trim_end_matches('\r')
            .rsplit('\r')
            .next()
            .unwrap_or("");
        let sauber = fremd::bereinigen(&segment.replace('\t', " "));
        let trimmed = sauber.trim();
        let token = trimmed
            .split_once(|c: char| c.is_ascii_whitespace())
            .map_or(trimmed, |(erstes, _)| erstes);
        if agy_agent_gueltig(token) && !liste.iter().any(|e| e == token) {
            liste.push(token.to_owned());
        }
    }
    liste
}

fn agy_modelle_aus_gruppen(gruppen: Vec<crate::agy::AgyModellGruppe>) -> Vec<Modell> {
    gruppen
        .into_iter()
        .map(|g| Modell {
            id: g.id,
            name: g.name,
            beschreibung: String::new(),
            standard: g.standard,
            server: None,
            server_kind: None,
            loaded: None,
            context: None,
            vision: Some(g.vision),
            effort_levels: (!g.effort_levels.is_empty()).then_some(g.effort_levels),
            effort_default: g.effort_default,
            agy_varianten: g.varianten,
        })
        .collect()
}

fn agy_modelle() -> Vec<Modell> {
    agy_modelle_aus_gruppen(crate::agy::agy_modelle())
}

fn agy_fallback_modelle() -> Vec<Modell> {
    agy_modelle_aus_gruppen(crate::agy::agy_fallback_modelle())
}

/// Loest eine gruppierte `agy`-Basismodell-ID samt optionaler Effort-Stufe auf den
/// konkreten CLI-Slug auf. Ungruppierte Modelle und bereits konkrete Slugs bleiben unveraendert.
pub(super) fn agy_modell_aufloesen(
    modelle: &[Modell],
    modell: Option<&str>,
    effort: Option<&str>,
) -> Option<String> {
    let id = modell?;
    if let Some(eintrag) = modelle
        .iter()
        .find(|m| m.id == id && !m.agy_varianten.is_empty())
        && let Some(slug) = crate::agy::variante_aufloesen(&eintrag.agy_varianten, effort)
    {
        return Some(slug);
    }
    Some(id.to_owned())
}

#[cfg(test)]
fn agy_modelle_aus_ausgabe(ausgabe: &str) -> Vec<Modell> {
    agy_modelle_aus_gruppen(crate::agy::agy_modelle_aus_ausgabe(ausgabe))
}

fn codex_standardmodell(config: &str) -> Option<String> {
    let mut oberste_ebene = true;
    for zeile in config.lines() {
        let zeile = zeile.trim();
        if zeile.starts_with('[') {
            oberste_ebene = false;
            continue;
        }
        if !oberste_ebene || zeile.starts_with('#') {
            continue;
        }
        let Some((schluessel, wert)) = zeile.split_once('=') else {
            continue;
        };
        if schluessel.trim() != "model" {
            continue;
        }
        let wert = wert.trim();
        if let Some(Ok(text)) = serde_json::Deserializer::from_str(wert)
            .into_iter::<String>()
            .next()
        {
            return Some(text);
        }
        if let Some(rest) = wert.strip_prefix('\'')
            && let Some(ende) = rest.find('\'')
        {
            return Some(rest[..ende].to_owned());
        }
    }
    None
}

/// Modelle eines Registry-Anbieters: die bepreisten der Tabelle und die Modelle des Eintrags
/// (`models`), die dort ohne Preis stehen.
fn anbieter_modelle(preise: &PreisTabelle, backend: Backend) -> Vec<Modell> {
    let mut modelle = preis_modelle(preise, preis_schluessel(backend), backend.standard_modell());
    if let Some(eintrag) = backend.eintrag() {
        for m in &eintrag.models {
            if let Some(vorhanden) = modelle.iter_mut().find(|vorhanden| vorhanden.id == m.id) {
                vorhanden.vision = Some(m.vision);
            } else {
                let mut neu = Modell::neu(m.id.clone(), m.id.clone(), "Pricing unknown".to_owned());
                neu.vision = Some(m.vision);
                modelle.push(neu);
            }
        }
        for vorhanden in &mut modelle {
            if vorhanden.vision.is_none() {
                vorhanden.vision = Some(false);
            }
            let stufen = crate::effort::stufen_fuer_modell(backend, Some(&vorhanden.id));
            vorhanden.effort_levels =
                (!stufen.is_empty()).then(|| stufen.into_iter().map(str::to_owned).collect());
        }
        setze_standard(&mut modelle, backend.standard_modell().as_deref());
    }
    modelle
}

/// Modelle eines Preis-Providers; `standard` ist das Standardmodell des Backends (nicht vom
/// Preis-Schluessel abgeleitet, der von der `id` abweichen darf).
fn preis_modelle(preise: &PreisTabelle, anbieter: &str, standard: Option<String>) -> Vec<Modell> {
    let mut modelle: Vec<Modell> = preise
        .eintraege
        .iter()
        .filter(|eintrag| eintrag.provider == anbieter)
        .map(|eintrag| {
            let beschreibung = eintrag
                .fenster
                .iter()
                .map(|fenster| {
                    format!(
                        "Eingabe {} USD, Ausgabe {} USD je 1 Mio. Tokens ({})",
                        usd(&fenster.input_uncached_micro_usd_per_mtok),
                        usd(&fenster.output_micro_usd_per_mtok),
                        fenster.name
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            Modell::neu(eintrag.model.clone(), eintrag.model.clone(), beschreibung)
        })
        .collect();
    setze_standard(&mut modelle, standard.as_deref());
    modelle
}

fn usd(wert: &Wert<u64>) -> String {
    let Wert::Bekannt(mikro) = wert else {
        return "unbekannter Preis in".to_owned();
    };
    let mut text = format!("{}.{:06}", mikro / 1_000_000, mikro % 1_000_000);
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    text
}

const LOKAL_MODELLE_TTL: Duration = Duration::from_secs(30);

type LokalModelleCache = Option<(Instant, Vec<Modell>)>;

fn lokal_modelle_cache() -> &'static Mutex<LokalModelleCache> {
    static CACHE: Mutex<LokalModelleCache> = Mutex::new(None);
    &CACHE
}

/// Verwift den kurzen Zwischenspeicher der lokalen Modellliste (z. B. nach Server-Start/-Stopp
/// oder Konfigurationsaenderungen).
pub(super) fn lokal_modelle_cache_leeren() {
    if let Ok(mut cache) = lokal_modelle_cache().lock() {
        *cache = None;
    }
}

async fn lokal_modelle_gecached() -> Vec<Modell> {
    if !cfg!(test)
        && let Ok(cache) = lokal_modelle_cache().lock()
        && let Some((zeit, liste)) = cache.as_ref()
        && zeit.elapsed() < LOKAL_MODELLE_TTL
    {
        return liste.clone();
    }
    lokal_modelle().await.1
}

/// Zustand und Modelle aller lokalen Server (Abfrage im Blocking-Pool,
/// Frist 1 s je Server). Bei ungueltiger Konfiguration kommt Kategorie und fester Kurztext.
async fn lokal_modelle() -> (Result<Vec<lokal::ServerStatus>, String>, Vec<Modell>) {
    let stati = match tokio::task::spawn_blocking(lokal::status_alle_fuer_web).await {
        Ok(Ok(stati)) => stati,
        Ok(Err(fehler)) => {
            let k = crate::llama::kategorie(&fehler);
            return (
                Err(format!("Local servers: {} ({})", k.meldung(), k.name())),
                Vec::new(),
            );
        }
        Err(_) => return (Err("Query canceled".to_owned()), Vec::new()),
    };
    let mut modelle = Vec::new();
    for status in &stati {
        for modell in &status.models {
            let id = status.praefix_id(&modell.id);
            let mut text = format!("{} ({})", status.name, status.kind);
            if !modell.description.is_empty() {
                text.push_str(", ");
                text.push_str(&modell.description);
            }
            if let Some(kontext) = modell.context {
                text.push_str(&format!(", Kontext {kontext}"));
            }
            let mut eintrag = Modell::neu(id.clone(), id, text);
            eintrag.server = Some(status.name.clone());
            eintrag.server_kind = Some(status.kind.clone());
            eintrag.loaded = modell.loaded;
            eintrag.context = modell.context;
            eintrag.vision = modell.vision;
            modelle.push(eintrag);
        }
    }
    let standard = modelle
        .iter()
        .find(|modell| modell.loaded == Some(true))
        .or_else(|| modelle.iter().find(|modell| modell.id == "ollama:qwen3:8b"))
        .map(|modell| modell.id.clone());
    setze_standard(&mut modelle, standard.as_deref());
    if !cfg!(test)
        && let Ok(mut cache) = lokal_modelle_cache().lock()
    {
        *cache = Some((Instant::now(), modelle.clone()));
    }
    (Ok(stati), modelle)
}

#[cfg(test)]
mod tests {
    use super::{claude_modelle, codex_standardmodell, preis_modelle, usd};
    use kalnor_ledger::preise::laden;
    use kalnor_protocol::Wert;

    #[test]
    fn claude_hat_vier_modelle_und_einen_standard() {
        let modelle = claude_modelle();
        assert_eq!(modelle.len(), 4);
        assert_eq!(modelle.iter().filter(|modell| modell.standard).count(), 1);
        assert!(modelle[3].standard);
    }

    #[test]
    fn codex_config_liest_nur_oberstes_modell() {
        assert_eq!(
            codex_standardmodell("model = \"gpt-test\"").as_deref(),
            Some("gpt-test")
        );
        assert_eq!(
            codex_standardmodell("model = 'gpt-test'").as_deref(),
            Some("gpt-test")
        );
        assert_eq!(
            codex_standardmodell("model = \"gpt-test\" # Standard").as_deref(),
            Some("gpt-test")
        );
        assert_eq!(codex_standardmodell("[profil]\nmodel = \"gpt-test\""), None);
    }

    #[test]
    fn preismodelle_kommen_aus_der_tabelle() {
        let preise = laden(include_str!("../../../../config/prices.v3.json")).expect("Preise");
        let deepseek = preis_modelle(&preise, "deepseek", Some("deepseek-flash".to_owned()));
        let kimi = preis_modelle(&preise, "kimi", None);
        assert_eq!(deepseek.len(), 2);
        assert_eq!(kimi.len(), 2);
        assert!(deepseek.iter().any(|modell| modell.standard));
        assert!(deepseek[0].beschreibung.contains("USD"));
    }

    #[test]
    fn usd_formatiert_mikro_dezimal() {
        assert_eq!(usd(&Wert::Bekannt(300_000)), "0.3");
        assert_eq!(usd(&Wert::Bekannt(1_320_000)), "1.32");
    }

    #[test]
    fn vision_flags_fuer_claude_und_registry_anbieter() {
        assert!(claude_modelle().iter().all(|m| m.vision == Some(true)));
        let preise = laden(include_str!("../../../../config/prices.v3.json")).expect("Preise");
        let deepseek = super::anbieter_modelle(
            &preise,
            crate::backend::Backend::anbieter("deepseek").unwrap(),
        );
        assert!(super::vision_unterstuetzt(
            &deepseek,
            Some("deepseek-flash")
        ));
        assert!(!super::vision_unterstuetzt(
            &deepseek,
            Some("deepseek-v4-pro")
        ));
    }

    #[test]
    fn agy_fallback_gruppiert_modelle_und_trennt_effort() {
        let modelle = super::agy_modelle_aus_gruppen(crate::agy::agy_fallback_modelle());
        assert_eq!(modelle.len(), 11);
        assert_eq!(modelle.iter().filter(|m| m.standard).count(), 1);
        assert_eq!(modelle[0].id, "gemini-pro-orchestrator-neon");
        assert!(modelle[0].standard);
        assert_eq!(modelle[0].name, "Orchestrator (Neon)");
        assert_eq!(modelle[0].vision, Some(true));
        assert_eq!(
            modelle[0].effort_levels.as_deref(),
            Some(
                &[
                    "low".to_owned(),
                    "medium".to_owned(),
                    "high".to_owned(),
                    "xhigh".to_owned(),
                    "max".to_owned()
                ][..]
            )
        );

        let neon = modelle.iter().find(|m| m.id == "gemini-4-neon").unwrap();
        assert_eq!(neon.name, "Gemini 4 Neon");
        assert_eq!(
            neon.effort_levels.as_deref(),
            Some(
                &[
                    "low".to_owned(),
                    "medium".to_owned(),
                    "high".to_owned(),
                    "xhigh".to_owned()
                ][..]
            )
        );
        assert!(neon.enthaelt("gemini-4-neon"));
        assert!(neon.enthaelt("gemini-4-neon-high"));
        assert!(neon.effort_erlaubt("xhigh"));
        assert!(!neon.effort_erlaubt("max"));
        assert_eq!(neon.effort_default.as_deref(), Some("medium"));
        assert_eq!(
            serde_json::to_value(neon).unwrap()["effort_default"],
            "medium"
        );
        // Ungruppiert: Standard legt die agy-CLI fest, Kalnor kennt ihn nicht.
        assert_eq!(modelle[0].effort_default, None);
        assert!(
            serde_json::to_value(&modelle[0])
                .unwrap()
                .get("effort_default")
                .is_none()
        );

        let opus = modelle.iter().find(|m| m.id == "claude-opus-5-5").unwrap();
        assert_eq!(
            opus.effort_levels.as_deref(),
            Some(&["low".to_owned(), "medium".to_owned(), "high".to_owned()][..])
        );

        let gpt = &modelle[10];
        assert_eq!(gpt.id, "gpt-oss-120b");
        assert_eq!(gpt.vision, Some(false));
        assert_eq!(
            gpt.effort_levels.as_deref(),
            Some(&["medium".to_owned()][..])
        );

        assert_eq!(
            super::agy_modell_aufloesen(&modelle, Some("gemini-4-neon"), Some("high")).as_deref(),
            Some("gemini-4-neon-high")
        );
        assert_eq!(
            super::agy_modell_aufloesen(&modelle, Some("gemini-4-neon"), None).as_deref(),
            Some("gemini-4-neon-medium")
        );
        assert_eq!(
            super::agy_modell_aufloesen(&modelle, Some("gpt-oss-120b"), None).as_deref(),
            Some("gpt-oss-120b-medium")
        );
        assert_eq!(
            super::agy_modell_aufloesen(
                &modelle,
                Some("gemini-pro-orchestrator-neon"),
                Some("high")
            )
            .as_deref(),
            Some("gemini-pro-orchestrator-neon")
        );
        assert_eq!(
            super::agy_modell_aufloesen(&modelle, Some("gemini-4-neon-high"), Some("medium"))
                .as_deref(),
            Some("gemini-4-neon-high")
        );
        assert_eq!(super::agy_modelle().len(), 11);
    }

    #[test]
    fn agy_parser_bereinigt_spinner_und_steuerzeichen_und_faellt_bei_leer_zurueck() {
        let roh = "\
⠙ Loading models...\r\x1b[2Kgemini-4-neon-high    Gemini 4 Neon (High)\r
⠋ Loading...\r\x1b[32mgemini-pro-orchestrator-neon\x1b[0m   Orchestrator (Neon)\u{202e}
Available models:
Error: not authenticated
\x1b]52;c;ZXZpbA==\x07
gpt-oss-120b-medium   GPT OSS 120B (Medium)
";
        let modelle = super::agy_modelle_aus_ausgabe(roh);
        assert_eq!(modelle.len(), 3);
        assert_eq!(modelle[0].id, "gemini-4-neon");
        assert_eq!(modelle[0].name, "Gemini 4 Neon");
        assert!(!modelle[0].standard);
        assert_eq!(modelle[0].vision, Some(true));
        assert_eq!(
            modelle[0].effort_levels.as_deref(),
            Some(&["high".to_owned()][..])
        );
        assert_eq!(modelle[1].id, "gemini-pro-orchestrator-neon");
        assert_eq!(modelle[1].name, "Orchestrator (Neon)");
        assert!(modelle[1].standard);
        assert_eq!(modelle[1].vision, Some(true));
        assert_eq!(modelle[2].id, "gpt-oss-120b");
        assert_eq!(modelle[2].vision, Some(false));
        assert_eq!(
            modelle[2].effort_levels.as_deref(),
            Some(&["medium".to_owned()][..])
        );
        assert!(
            modelle
                .iter()
                .all(|m| !m.name.chars().any(char::is_control) && !m.name.contains('\u{202e}'))
        );

        assert!(super::agy_modelle_aus_ausgabe("Loading...\r\x1b[2K\nError: login").is_empty());
    }

    #[test]
    fn agy_agents_parser_bereinigt_ausgabe_und_filtert_ungueltiges() {
        let roh = "Available agents:\ncode-reviewer  Code Review Specialist\nreviewer\tCode review agent\nplanner_v2\n-bad\nmit leerzeichen extra\n";
        let agents = super::agy_agents_aus_ausgabe(roh);
        assert_eq!(
            agents,
            vec!["code-reviewer", "reviewer", "planner_v2", "mit"]
        );
    }

    #[test]
    fn anbieter_modelle_serialisieren_effort_levels_nur_wenn_vorhanden() {
        let preise = laden(include_str!("../../../../config/prices.v3.json")).expect("Preise");
        let anthropic = super::anbieter_modelle(
            &preise,
            crate::backend::Backend::anbieter("anthropic-api").unwrap(),
        );
        assert!(!anthropic.is_empty());
        assert!(
            anthropic
                .iter()
                .all(|m| m.effort_levels.as_ref().is_some_and(|l| !l.is_empty()))
        );
        let wert = serde_json::to_value(&anthropic[0]).unwrap();
        assert!(
            wert.get("effort_levels")
                .and_then(|v| v.as_array())
                .is_some()
        );

        let deepseek = super::anbieter_modelle(
            &preise,
            crate::backend::Backend::anbieter("deepseek").unwrap(),
        );
        assert!(!deepseek.is_empty());
        assert!(deepseek.iter().all(|m| m.effort_levels.is_none()));
        let ds_wert = serde_json::to_value(&deepseek[0]).unwrap();
        assert!(ds_wert.get("effort_levels").is_none());
    }
}
