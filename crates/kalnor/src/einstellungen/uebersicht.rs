//! Lagebild der Einstellungen (Paket P2): welche Backends und Anbieter da sind, ob Schluessel
//! und Abos gueltig aussehen, Kontingente, lokale Server und Modelle, mit klaren Hinweisen,
//! was fehlt und wie man es behebt.
//!
//! Nur lesend. Quellen und Stufen nach Entwurf 3.4:
//! - Stufe 0: PATH-Aufloesung ohne Ausfuehren, Umgebung "gesetzt ja/nein", Ledger lesend
//!   (nie `Kontingente::laden`), `/proc/net/tcp`, Dateisystem-Metadaten.
//! - Stufe 1: Loopback-GET auf feste Ports ueber `lokal::erkennen` und `lokal::status_alle`.
//! - Stufe 2: `<programm> --version` ueber den Sondenlaeufer (`CliVersion`, Cache 60 s).
//!
//! Das JSON enthaelt nie Pfade, Schluessel, Rohantworten oder Konto-Namen; Programmpfade
//! stehen nur im Text der CLI ([`Lagebild::text`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use kalnor_ledger::SqliteLedger;
use kalnor_protocol::Payload;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::fremd;
use super::sonde::{self, Cli, Sondenart};
use crate::anbieter::{Ansicht, Herkunft};
use crate::backend::Backend;
use crate::kontingente;
use crate::terminal::terminal_sicher_zeile;

/// Lebensdauer einer Versionsabfrage im Prozess.
const VERSION_TTL: Duration = Duration::from_secs(60);

/// Debug-Haken fuer Tests: Ordner mit Ersatzdateien `tcp` und `tcp6` fuer `/proc/net`
/// (nur Debug-Build).
pub const PROC_NET_ENV: &str = "KALNOR_PROC_NET";

/// Ports der automatischen Erkennung (Text der Leerzustaende).
const ERKENNUNGSPORTS: &str = "11434, 8080, 8090 und 1234";

/// Das Lagebild: JSON fuer CLI (`--json`) und Web, dazu Programmpfade nur fuer den CLI-Text.
#[derive(Debug, Clone)]
pub struct Lagebild {
    /// Form von `GET /api/settings` und `kalnor settings --json`.
    pub json: Value,
    /// Programmpfade je Backend (`claude`, `codex`); nur in der Textausgabe.
    pfade: BTreeMap<String, String>,
    /// UID des Port-Besitzers je lokalem Server (Port); nur in der Textausgabe.
    uids: BTreeMap<u16, u32>,
}

// ---------------------------------------------------------------------------
// Hilfen

fn jetzt() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn rfc3339(sekunden: u64) -> Value {
    i64::try_from(sekunden)
        .ok()
        .and_then(|s| OffsetDateTime::from_unix_timestamp(s).ok())
        .and_then(|t| t.format(&Rfc3339).ok())
        .map_or(Value::Null, Value::String)
}

/// "gerade eben", "vor 5 Min.", "vor 2 Std.", "vor 3 Tagen".
#[must_use]
pub fn vor_text(sekunden: u64) -> String {
    match sekunden {
        0..=59 => "gerade eben".to_owned(),
        60..=3599 => format!("vor {} Min.", sekunden / 60),
        3600..=86_399 => format!("vor {} Std.", sekunden / 3600),
        _ => {
            let tage = sekunden / 86_400;
            format!("vor {tage} {}", if tage == 1 { "Tag" } else { "Tagen" })
        }
    }
}

fn debug_env(name: &str) -> Option<std::ffi::OsString> {
    if cfg!(debug_assertions) {
        std::env::var_os(name).filter(|w| !w.is_empty())
    } else {
        None
    }
}

/// Host einer URL fuer die Anzeige; nie Pfad, Port, Zugangsdaten oder Query.
fn host_anzeige(url: &str) -> String {
    crate::anbieter::host_von(url)
        .map(|h| fremd::bereinigen(&h))
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "unbekannt".to_owned())
}

fn hinweis(code: &str, stufe: &str, text: String, backend: Option<&str>) -> Value {
    let mut h = json!({"code": code, "level": stufe, "text": text});
    if let Some(backend) = backend {
        h["backend"] = json!(backend);
    }
    h
}

// ---------------------------------------------------------------------------
// Hilfe (`settings help`)

/// Anleitung zur Einrichtung eines Backends (feste deutsche Textbausteine).
struct Hilfe {
    titel: String,
    schritte: Vec<String>,
    /// (Schritt 1-basiert, Shell, Befehl); Befehle tragen nur feste Platzhalter.
    befehle: Vec<(usize, &'static str, String)>,
    datenschutz: Option<String>,
}

fn hilfe_abo(programm: &str, variable: &str, anbieter: &str) -> Hilfe {
    Hilfe {
        titel: format!("{programm} einrichten (Abo)"),
        schritte: vec![
            format!(
                "Installiere {programm} und melde dich einmal an. Kalnor prüft die Anmeldung nicht und startet dafür nichts."
            ),
            format!(
                "Kalnor sucht `{programm}` im PATH der Arbeitsfläche. Liegt das Programm woanders, setze `{variable}` auf den Pfad der Datei."
            ),
            "Starte die Arbeitsfläche neu (`kalnor web`), wenn du PATH oder die Variable änderst: eine laufende Arbeitsfläche sieht neue Umgebungsvariablen nicht.".to_owned(),
        ],
        befehle: vec![
            (2, "fish", format!("set -gx {variable} /pfad/zu/{programm}")),
            (2, "bash/zsh", format!("export {variable}=/pfad/zu/{programm}")),
        ],
        datenschutz: Some(format!("Daten gehen an {anbieter}, Abo-Bedingungen.")),
    }
}

fn hilfe_lokal() -> Hilfe {
    Hilfe {
        titel: "Lokale Server einrichten".to_owned(),
        schritte: vec![
            "Installiere und starte Ollama, LM Studio oder llama.cpp (`llama-server`) auf diesem Rechner. Starte den Dienst außerhalb von Kalnor, z. B. `systemctl start ollama`.".to_owned(),
            format!(
                "Kalnor erkennt laufende Server selbst (Ports {ERKENNUNGSPORTS}). Ohne Eintrag in `local-servers.json` gilt die automatische Erkennung."
            ),
            "Mit einem Eintrag in `local-servers.json` gilt nur noch die Datei. Trage erkannte Server mit `kalnor settings adopt` ein (Vorschau, dann Bestätigung) oder einzeln mit `kalnor local add NAME --kind ART --url URL`; fehlt die Datei, zeigt auch `local add` zuerst die Vorschau.".to_owned(),
        ],
        befehle: vec![(
            3,
            "fish",
            "kalnor local add 'NAME' --kind 'ollama' --url 'http://127.0.0.1:11434'".to_owned(),
        )],
        datenschutz: Some("Daten verlassen den Rechner nicht (Klasse `local`).".to_owned()),
    }
}

fn hilfe_anbieter(backend: Backend) -> Option<Hilfe> {
    let a = backend.eintrag()?;
    let name = fremd::bereinigen(&a.display_name);
    let host = host_anzeige(&a.base_url);
    let datenschutz = a
        .data_note
        .as_deref()
        .map(fremd::bereinigen)
        .unwrap_or_else(|| format!("Daten gehen an {name} ({host})."));
    let Some(variable) = a.schluessel_variable() else {
        return Some(Hilfe {
            titel: format!("{name} einrichten (API)"),
            schritte: vec![
                format!("Dieser Anbieter braucht keinen Schlüssel (Host {host})."),
                "Kalnor prüft nicht, ob er erreichbar ist; ein Lauf zeigt es.".to_owned(),
            ],
            befehle: Vec::new(),
            datenschutz: Some(datenschutz),
        });
    };
    let mut befehle = Vec::new();
    if fremd::schluesselvariable_gueltig(variable) {
        befehle.push((2, "fish", format!("set -gx {variable} <dein-schlüssel>")));
        befehle.push((2, "bash/zsh", format!("export {variable}=<dein-schlüssel>")));
    }
    Some(Hilfe {
        titel: format!("{name} einrichten (API)"),
        schritte: vec![
            format!("Lege einen Schlüssel in deinem {name}-Konto an."),
            format!(
                "Trage ihn in `~/.config/kalnor/secrets/keys.env` (0600) ein oder setze ihn in der Shell (Variable `{}`).",
                fremd::bereinigen(variable)
            ),
            "Starte die Arbeitsfläche neu (`kalnor web`). Eine laufende Arbeitsfläche sieht neue Umgebungsvariablen nicht.".to_owned(),
            "Prüfe den Schlüssel mit `kalnor settings check` oder dem Knopf „Schlüssel prüfen“."
                .to_owned(),
        ],
        befehle,
        datenschutz: Some(datenschutz),
    })
}

fn hilfe_fuer(backend: &str) -> Option<Hilfe> {
    match backend {
        "claude" => Some(hilfe_abo("claude", "KALNOR_CLAUDE_BIN", "Anthropic")),
        "codex" => Some(hilfe_abo("codex", "KALNOR_CODEX_BIN", "OpenAI")),
        "agy" => Some(hilfe_abo("agy", "KALNOR_AGY_BIN", "Google")),
        "local" => Some(hilfe_lokal()),
        id => Backend::anbieter(id).and_then(hilfe_anbieter),
    }
}

/// Backends, zu denen es eine Hilfe gibt (fuer die Fehlermeldung von `settings help`).
#[must_use]
pub fn hilfe_namen() -> Vec<&'static str> {
    Backend::namen()
}

fn hilfe_json_wert(backend: &str, h: &Hilfe) -> Value {
    json!({
        "backend": backend,
        "title": h.titel,
        "note": "Kalnor liest Schlüssel nur aus der Umgebung und speichert sie nie.",
        "steps": h.schritte,
        "commands": h.befehle.iter().map(|(schritt, shell, befehl)| json!({
            "step": schritt, "shell": shell, "command": befehl,
        })).collect::<Vec<_>>(),
        "privacy": h.datenschutz,
    })
}

/// `settings help BACKEND` als JSON; `None` bei unbekanntem Backend.
#[must_use]
pub fn hilfe_json(backend: &str) -> Option<Value> {
    hilfe_fuer(backend).map(|h| hilfe_json_wert(backend, &h))
}

/// `settings help BACKEND` als Text; `None` bei unbekanntem Backend.
#[must_use]
pub fn hilfe_text(backend: &str) -> Option<String> {
    let h = hilfe_fuer(backend)?;
    let mut aus = format!("{}\n", terminal_sicher_zeile(&h.titel));
    aus.push_str("Kalnor liest Schlüssel nur aus der Umgebung und speichert sie nie.\n");
    for (i, schritt) in h.schritte.iter().enumerate() {
        aus.push_str(&format!("{}. {}\n", i + 1, terminal_sicher_zeile(schritt)));
        for (_, shell, befehl) in h.befehle.iter().filter(|(s, _, _)| *s == i + 1) {
            aus.push_str(&format!(
                "   {shell:<9} {}\n",
                terminal_sicher_zeile(befehl)
            ));
        }
    }
    if let Some(datenschutz) = &h.datenschutz {
        aus.push_str(&format!(
            "Datenschutz: {}\n",
            terminal_sicher_zeile(datenschutz)
        ));
    }
    Some(aus)
}

fn next_step_hilfe(backend: &str) -> Value {
    let Some(h) = hilfe_fuer(backend) else {
        return Value::Null;
    };
    json!({
        "kind": "help",
        "cli": format!("kalnor settings help {backend}"),
        "steps": h.schritte,
        "commands": h.befehle.iter().map(|(schritt, shell, befehl)| json!({
            "step": schritt, "shell": shell, "command": befehl,
        })).collect::<Vec<_>>(),
        "privacy": h.datenschutz,
    })
}

// ---------------------------------------------------------------------------
// Ledger (nur lesend)

#[derive(Debug, Clone)]
struct Beobachtung {
    observed_at: u64,
    ts: Option<OffsetDateTime>,
    kind: kalnor_protocol::ereignis::QuotaArt,
    values: Value,
    source: String,
}

impl Beobachtung {
    fn neuer_als(&self, andere: &Beobachtung) -> bool {
        (self.observed_at, self.ts) >= (andere.observed_at, andere.ts)
    }

    /// Echt juenger (bei Gleichstand nicht).
    fn echt_neuer_als(&self, andere: &Beobachtung) -> bool {
        (self.observed_at, self.ts) > (andere.observed_at, andere.ts)
    }

    /// Kategorie einer gescheiterten Schluesselprobe (Quelle `settings_check:<kategorie>`).
    fn probe_kategorie(&self) -> Option<&str> {
        kontingente::probe_kategorie_aus_quelle(&self.source)
    }

    /// Status wie `Kontingente` ihn aus gespeicherten Werten ableitet.
    fn status(&self, backend: &str) -> String {
        if self.probe_kategorie().is_some() {
            return "unknown".to_owned();
        }
        kontingente::status_aus_beobachtung(backend, self.kind, &self.values, self.observed_at)
    }
}

/// Stand des Ledgers: je Backend die juengste und die juengste gelungene Beobachtung.
#[derive(Debug, Default)]
struct LedgerLage {
    /// Juengste Beobachtung ohne Probe-Kategorie (etwa eine fehlgeschlagene Abfrage von `laden`).
    juengste: BTreeMap<String, Beobachtung>,
    gelungen: BTreeMap<String, Beobachtung>,
    /// Juengste gescheiterte Schluesselprobe (Quelle `settings_check:<kategorie>`), getrennt
    /// gefuehrt: eine spaetere Abfrage ohne Kategorie ueberdeckt sie nicht.
    probe: BTreeMap<String, Beobachtung>,
}

fn ledger_lage(daten: &Path) -> LedgerLage {
    let mut lage = LedgerLage::default();
    let ledger = match SqliteLedger::oeffnen_nur_lesen(daten.join("ledger.sqlite")) {
        Ok(ledger) => ledger,
        // Fehlt oder nicht lesbar: keine Beobachtung, alles bleibt `unknown`.
        Err(_) => return lage,
    };
    let Ok(ereignisse) = ledger.quota_beobachtungen() else {
        return lage;
    };
    for e in ereignisse {
        let Payload::QuotaObserved(q) = e.payload else {
            continue;
        };
        let name = Backend::name_normalisiert(&q.backend).to_owned();
        let beob = Beobachtung {
            observed_at: q.observed_at,
            ts: crate::konfig::parse_ts(&e.ts).ok(),
            kind: q.kind,
            values: q.values,
            source: q.source,
        };
        if beob.status(&name) != "unknown" {
            let neuer = lage
                .gelungen
                .get(&name)
                .is_none_or(|alt| beob.neuer_als(alt));
            if neuer {
                lage.gelungen.insert(name.clone(), beob.clone());
            }
        }
        let ziel = if beob.probe_kategorie().is_some() {
            &mut lage.probe
        } else {
            &mut lage.juengste
        };
        if ziel.get(&name).is_none_or(|alt| beob.neuer_als(alt)) {
            ziel.insert(name, beob);
        }
    }
    lage
}

/// Guthaben aus den gespeicherten Werten: Waehrung und Mikro-Betrag je Eintrag.
fn guthaben_betraege(values: &Value) -> Vec<(String, u64)> {
    let mut aus = Vec::new();
    if let Some(liste) = values.get("balances").and_then(Value::as_array) {
        for b in liste {
            if let (Some(w), Some(n)) = (
                b.get("currency").and_then(Value::as_str),
                b.get("total_balance").and_then(Value::as_u64),
            ) {
                aus.push((fremd::bereinigen(w), n));
            }
        }
    } else if let Some(n) = values.get("available_balance").and_then(Value::as_u64) {
        let w = values
            .get("currency")
            .and_then(Value::as_str)
            .unwrap_or("USD");
        aus.push((fremd::bereinigen(w), n));
    }
    aus
}

fn betrag_text(micro: u64) -> String {
    let ganz = micro / 1_000_000;
    let cent = (micro % 1_000_000 + 5_000) / 10_000;
    let (ganz, cent) = if cent >= 100 {
        (ganz + 1, 0)
    } else {
        (ganz, cent)
    };
    format!("{ganz},{cent:02}")
}

// ---------------------------------------------------------------------------
// Abo-CLIs

type VersionsCache = BTreeMap<&'static str, (Instant, PathBuf, Option<String>)>;

fn versions_cache() -> &'static Mutex<VersionsCache> {
    static CACHE: Mutex<VersionsCache> = Mutex::new(BTreeMap::new());
    &CACHE
}

/// Version der CLI ueber den Sondenlaeufer, 60 s im Prozess gehalten. `None`: nicht lesbar
/// (Programm gefunden, aber ohne Version).
fn cli_version(name: &'static str, cli: Cli, pfad: &Path, refresh: bool) -> Option<String> {
    if let Ok(cache) = versions_cache().lock()
        && !refresh
        && let Some((zeit, alt_pfad, version)) = cache.get(name)
        && alt_pfad == pfad
        && zeit.elapsed() < VERSION_TTL
    {
        return version.clone();
    }
    let version = sonde::ausfuehren(Sondenart::CliVersion(cli), pfad, None, None)
        .ok()
        .and_then(|a| fremd::version_aus_ausgabe(&a.stdout));
    if let Ok(mut cache) = versions_cache().lock() {
        cache.insert(name, (Instant::now(), pfad.to_path_buf(), version.clone()));
    }
    version
}

/// Programm der Abo-CLI, wenn die PATH-Aufloesung gelingt (Stufe 0, ohne Ausfuehren).
#[must_use]
pub fn cli_programm_gefunden(backend: &str) -> Option<PathBuf> {
    let programm = match backend {
        "claude" => crate::befehle::claude_programm(),
        "codex" => crate::codex::codex_programm(),
        "agy" => crate::agy::agy_programm(),
        _ => return None,
    };
    crate::codex::programm_aufloesen(&programm, std::env::var_os("PATH").as_deref())
}

struct ZeileErgebnis {
    zeile: Value,
    startbar: bool,
}

fn abo_zeile(
    backend: &'static str,
    cli: Cli,
    bin_variable: &str,
    lage: &LedgerLage,
    refresh: bool,
    hints: &mut Vec<Value>,
    pfade: &mut BTreeMap<String, String>,
) -> ZeileErgebnis {
    let jetzt = jetzt();
    let gefunden = cli_programm_gefunden(backend);
    let aktiv = lage.gelungen.get(backend);
    let quota =
        aktiv.map(|b| json!({"status": b.status(backend), "observed_at": rfc3339(b.observed_at)}));
    let activity = json!({
        "source": if aktiv.is_some() { "ledger" } else { "unknown" },
        "seen_at": aktiv.map_or(Value::Null, |b| rfc3339(b.observed_at)),
    });
    let Some(pfad) = gefunden else {
        hints.push(hinweis(
            "cli_missing",
            "warn",
            format!(
                "Das Programm `{backend}` liegt nicht im PATH der Arbeitsfläche. Installiere es oder setze `{bin_variable}`."
            ),
            Some(backend),
        ));
        return ZeileErgebnis {
            zeile: json!({
                "backend": backend, "class": "subscription", "state": "not_found",
                "startable": false,
                "program": {"found": false, "version": null},
                "activity": activity, "quota": quota,
                "check": json!({"available": false, "reason": "program_not_found"}),
                "text": format!(
                    "Das Programm `{backend}` liegt nicht im PATH der Arbeitsfläche. Installiere es oder setze `{bin_variable}`."
                ),
                "next_step": next_step_hilfe(backend),
            }),
            startbar: false,
        };
    };
    pfade.insert(backend.to_owned(), pfad.to_string_lossy().into_owned());
    let version = cli_version(backend, cli, &pfad, refresh);
    let (zustand, name_version) = match &version {
        Some(v) => ("ready", format!("{backend} {v}")),
        None => {
            hints.push(hinweis(
                "cli_version_unknown",
                "info",
                format!(
                    "Die Version von `{backend}` ist nicht lesbar; das Programm wurde gefunden."
                ),
                Some(backend),
            ));
            ("found", backend.to_owned())
        }
    };
    let aktiv_text = match aktiv {
        Some(b) => format!(
            "zuletzt aktiv {}",
            vor_text(jetzt.saturating_sub(b.observed_at))
        ),
        None => "Aktivität unbekannt".to_owned(),
    };
    let quota_text = quota
        .as_ref()
        .and_then(|q| q["status"].as_str())
        .filter(|s| matches!(*s, "low" | "exhausted"))
        .map(|s| {
            if s == "low" {
                ", Kontingent knapp"
            } else {
                ", Kontingent erschöpft"
            }
        })
        .unwrap_or_default();
    let text = cli_status_text(&name_version, &aktiv_text, quota_text);
    ZeileErgebnis {
        zeile: json!({
            "backend": backend, "class": "subscription", "state": zustand,
            "startable": true,
            "program": {"found": true, "version": version},
            "activity": activity, "quota": quota,
            "check": json!({"available": true, "reason": null}),
            "text": text,
            "next_step": Value::Null,
        }),
        startbar: true,
    }
}

fn cli_status_text(name_version: &str, aktiv_text: &str, quota_text: &str) -> String {
    let satz = format!("{name_version} gefunden, {aktiv_text}{quota_text}");
    if satz.ends_with('.') {
        satz
    } else {
        format!("{satz}.")
    }
}

// ---------------------------------------------------------------------------
// API-Anbieter der Registry

fn anbieter_zeile(
    backend: Backend,
    ansicht: &Ansicht,
    lage: &LedgerLage,
    hints: &mut Vec<Value>,
) -> Option<ZeileErgebnis> {
    let a = backend.eintrag()?;
    let id = backend.name();
    let jetzt = jetzt();
    let herkunft = backend.herkunft();
    let eingebettet = herkunft == Some(Herkunft::Eingebettet);
    let variable = a.schluessel_variable().map(str::to_owned);
    let gesetzt = variable
        .as_deref()
        .is_none_or(|v| crate::konfig::anbieter_schluessel(v).is_some());
    let ueberschreibung = if eingebettet {
        kontingente::ueberschreibung_variable(id)
    } else {
        None
    };
    let ueberschreibung_host = ueberschreibung.as_ref().map(|v| {
        std::env::var(v)
            .map(|w| host_anzeige(&w))
            .unwrap_or_else(|_| "unbekannt".to_owned())
    });
    if let Some(host) = &ueberschreibung_host {
        hints.push(hinweis(
            "base_url_override",
            "warn",
            format!(
                "Die Basis-URL von {id} ist überschrieben (Host {host}); die Schlüsselprobe ist aus Sicherheitsgründen gesperrt."
            ),
            Some(id),
        ));
    }
    let pruefbar_art = eingebettet && a.balance.is_some();
    let gelungen = lage.gelungen.get(id);
    let guthaben = gelungen.filter(|_| pruefbar_art).map(|b| {
        let betraege: Vec<Value> = guthaben_betraege(&b.values)
            .into_iter()
            .map(|(w, n)| json!({"currency": w, "micro": n}))
            .collect();
        json!({"status": b.status(id), "observed_at": rfc3339(b.observed_at), "amounts": betraege})
    });

    let (zustand, mut text, mut startbar) = anbieter_zustand(
        id,
        &a.base_url,
        variable.as_deref(),
        gesetzt,
        pruefbar_art,
        lage,
        jetzt,
        hints,
    );
    if let Some(g) = &guthaben {
        guthaben_an_text(
            g,
            gelungen.map(|b| b.observed_at),
            jetzt,
            &mut text,
            &mut startbar,
        );
    }
    let check = pruef_status(pruefbar_art, ueberschreibung.is_some(), gesetzt);
    let provider_hinweise: Vec<&str> = ansicht
        .hinweise_von(id)
        .into_iter()
        .filter(|h| !matches!(*h, "key_missing" | "override_active"))
        .collect();
    let zeile = json!({
        "backend": id, "class": "external", "state": zustand, "startable": startbar,
        "provider": {
            "name": fremd::bereinigen(&a.display_name),
            "source": herkunft.map_or("unknown", |h| h.name()),
            "host": host_anzeige(&a.base_url),
            "models": a.models.len(),
            "hints": provider_hinweise,
        },
        "key": variable.as_ref().map(|v| json!({
            "variable": fremd::bereinigen(v),
            "set": gesetzt,
            "base_url_override": ueberschreibung_host,
        })),
        "balance": guthaben,
        "check": check,
        "text": text,
        "next_step": if zustand == "missing_key" { next_step_hilfe(id) } else { Value::Null },
    });
    Some(ZeileErgebnis { zeile, startbar })
}

fn guthaben_an_text(
    g: &Value,
    observed_at: Option<u64>,
    jetzt: u64,
    text: &mut String,
    startbar: &mut bool,
) {
    let status = g["status"].as_str().unwrap_or("unknown");
    let betraege: Vec<String> = g["amounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| {
            Some(format!(
                "{} {}",
                betrag_text(b["micro"].as_u64()?),
                b["currency"].as_str()?
            ))
        })
        .collect();
    if status == "empty" {
        text.push_str(" Guthaben leer.");
        *startbar = false;
    } else if !betraege.is_empty() {
        let vor = observed_at.map_or(0, |ts| jetzt.saturating_sub(ts));
        text.push_str(&format!(
            " Guthaben {} ({}).",
            betraege.join(", "),
            vor_text(vor)
        ));
        if status == "low" {
            text.push_str(" Guthaben knapp.");
        }
    }
}

fn pruef_status(pruefbar_art: bool, ueberschrieben: bool, gesetzt: bool) -> Value {
    if !pruefbar_art {
        json!({"available": false, "reason": "check_not_supported"})
    } else if ueberschrieben {
        json!({"available": false, "reason": "override_active"})
    } else if !gesetzt {
        json!({"available": false, "reason": "key_missing"})
    } else {
        json!({"available": true, "reason": null})
    }
}

#[allow(clippy::too_many_arguments)]
fn anbieter_zustand(
    id: &str,
    base_url: &str,
    variable: Option<&str>,
    gesetzt: bool,
    pruefbar_art: bool,
    lage: &LedgerLage,
    jetzt: u64,
    hints: &mut Vec<Value>,
) -> (&'static str, String, bool) {
    let beob = lage.juengste.get(id);
    let gelungen = lage.gelungen.get(id);
    if !gesetzt {
        let var = variable.map(fremd::bereinigen).unwrap_or_default();
        hints.push(hinweis(
            "key_missing",
            "warn",
            format!("{var} fehlt im Prozess der Arbeitsfläche."),
            Some(id),
        ));
        return (
            "missing_key",
            format!("{var} fehlt im Prozess der Arbeitsfläche."),
            false,
        );
    }
    let Some(variable) = variable else {
        return (
            "unknown",
            format!(
                "Ohne Schlüssel konfiguriert (Host {}); die Erreichbarkeit wird nicht geprüft.",
                host_anzeige(base_url)
            ),
            true,
        );
    };
    let var = fremd::bereinigen(variable);
    // Eine gescheiterte Probe gilt, solange keine gelungene Beobachtung juenger ist.
    let probe = lage
        .probe
        .get(id)
        .filter(|p| gelungen.is_none_or(|g| p.echt_neuer_als(g)));
    match probe.and_then(Beobachtung::probe_kategorie) {
        Some("key_rejected") => {
            hints.push(hinweis(
                "key_rejected",
                "warn",
                format!(
                    "Der Anbieter hat den Schlüssel in {var} bei der letzten Prüfung abgelehnt."
                ),
                Some(id),
            ));
            (
                "key_rejected",
                format!(
                    "Schlüssel abgelehnt (401 oder 403), geprüft {}.",
                    vor_text(jetzt.saturating_sub(probe.map_or(jetzt, |b| b.observed_at)))
                ),
                // Ein abgelehnter Schluessel macht das Backend nicht startbar.
                false,
            )
        }
        Some(kategorie) => (
            "unknown",
            format!(
                "{var} ist gesetzt. Letzte Prüfung: {}.",
                kategorie_text(kategorie)
            ),
            true,
        ),
        None => match beob {
            Some(b) if b.status(id) != "unknown" => ("ready", format!("{var} ist gesetzt."), true),
            Some(_) => (
                "unknown",
                format!("{var} ist gesetzt. Letzte Abfrage fehlgeschlagen."),
                true,
            ),
            None if pruefbar_art => (
                "unknown",
                format!("{var} ist gesetzt. Gültigkeit noch nicht geprüft."),
                true,
            ),
            None => (
                "unknown",
                format!(
                    "{var} ist gesetzt; die Gültigkeit lässt sich bei diesem Anbieter nicht prüfen."
                ),
                true,
            ),
        },
    }
}

fn kategorie_text(kategorie: &str) -> &'static str {
    match kategorie {
        "rate_limited" => "Anfragegrenze erreicht (429), später erneut prüfen",
        "provider_error" => "Anbieter meldet einen Fehler",
        "network_error" => "Anbieter nicht erreichbar",
        "invalid_response" => "Antwort nicht lesbar",
        "connection_failed" => "Verbindung fehlgeschlagen",
        _ => "unbekannt",
    }
}

// ---------------------------------------------------------------------------
// Port-Besitzer (`/proc/net/tcp`)

/// Wem ein lauschender Port gehoert (E17).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Besitzer {
    /// Der eigene Benutzer.
    SelbstBenutzer,
    /// Ein Systemkonto (UID unter 1000, auch root).
    System,
    /// Ein anderer Benutzer (UID ab 1000, nicht der eigene).
    AnderesKonto,
    /// Kein lauschender Socket gefunden oder `/proc` nicht lesbar.
    Unbekannt,
}

impl Besitzer {
    /// Kennung im JSON.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::SelbstBenutzer => "self",
            Self::System => "system",
            Self::AnderesKonto => "other_user",
            Self::Unbekannt => "unknown",
        }
    }
}

fn uid_klasse(uid: u32, meine: u32) -> Besitzer {
    if uid == meine {
        Besitzer::SelbstBenutzer
    } else if uid < 1000 {
        Besitzer::System
    } else {
        Besitzer::AnderesKonto
    }
}

/// Lauscht `adresse` (hex, wie in `/proc/net/tcp`) auf Loopback oder allen Adressen?
fn adresse_erreichbar(adresse: &str) -> bool {
    let nullen = adresse.chars().all(|c| c == '0');
    let v4_loopback = adresse.len() == 8 && adresse.ends_with("7F");
    let v6_loopback = adresse == "00000000000000000000000001000000";
    let v6_abgebildet = adresse.len() == 32
        && adresse.starts_with("0000000000000000FFFF0000")
        && adresse.ends_with("7F");
    nullen || v4_loopback || v6_loopback || v6_abgebildet
}

/// UIDs der Sockets in `text` (Inhalt von `/proc/net/tcp` oder `tcp6`), die auf `port`
/// lauschen und ueber Loopback erreichbar sind.
fn lauschende_uids(text: &str, port: u16) -> Vec<u32> {
    text.lines()
        .skip(1)
        .filter_map(|zeile| {
            let felder: Vec<&str> = zeile.split_whitespace().collect();
            let (adresse, p) = felder.get(1)?.rsplit_once(':')?;
            if *felder.get(3)? != "0A"
                || u16::from_str_radix(p, 16).ok()? != port
                || !adresse_erreichbar(adresse)
            {
                return None;
            }
            felder.get(7)?.parse::<u32>().ok()
        })
        .collect()
}

/// Besitzer des Ports aus den beiden Tabellen: bei mehreren Sockets zaehlt der auffaelligste
/// (anderes Konto vor Systemkonto vor eigenem Benutzer).
#[must_use]
pub fn port_besitzer_aus(
    tcp: &str,
    tcp6: &str,
    port: u16,
    meine_uid: u32,
) -> (Besitzer, Option<u32>) {
    let mut uids = lauschende_uids(tcp, port);
    uids.extend(lauschende_uids(tcp6, port));
    let rang = |b: Besitzer| match b {
        Besitzer::AnderesKonto => 3,
        Besitzer::System => 2,
        Besitzer::SelbstBenutzer => 1,
        Besitzer::Unbekannt => 0,
    };
    uids.into_iter()
        .map(|uid| (uid_klasse(uid, meine_uid), Some(uid)))
        .max_by_key(|(b, _)| rang(*b))
        .unwrap_or((Besitzer::Unbekannt, None))
}

/// Besitzer des lauschenden Sockets auf `port` (Loopback), aus `/proc/net/tcp` ohne Root.
#[must_use]
pub fn port_besitzer(port: u16) -> Besitzer {
    let meine = rustix::process::geteuid().as_raw();
    port_besitzer_aus(&proc_net("tcp"), &proc_net("tcp6"), port, meine).0
}

fn proc_net(datei: &str) -> String {
    let pfad = debug_env(PROC_NET_ENV)
        .map_or_else(|| PathBuf::from("/proc/net"), PathBuf::from)
        .join(datei);
    std::fs::read_to_string(pfad).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Lokale Server

fn art_name(kind: &str) -> &'static str {
    match kind {
        "ollama" => "Ollama",
        "lmstudio" => "LM Studio",
        "llamacpp" => "llama.cpp",
        "strata" => "Strata",
        _ => "OpenAI-kompatibler Server",
    }
}

fn port_von(url: &str) -> Option<u16> {
    let uri: ureq::http::Uri = url.parse().ok()?;
    Some(uri.port_u16().unwrap_or(80))
}

struct ServerZeile {
    name: String,
    kind: String,
    port: u16,
    konfiguriert: bool,
    in_benutzung: bool,
    erreichbar: bool,
    modelle: Vec<String>,
    verwaltet: Option<String>,
}

/// Installierte, aber nicht laufende Server (nur Namen; PATH-Suche und feste Dateien, nie
/// ausgefuehrt).
fn installierte_server() -> Vec<(&'static str, &'static str)> {
    let mut aus = Vec::new();
    let path = std::env::var_os("PATH");
    if crate::codex::programm_aufloesen(Path::new("ollama"), path.as_deref()).is_some() {
        aus.push(("ollama", "ollama"));
    }
    if std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .is_some_and(|h| PathBuf::from(h).join(".lmstudio/bin/lms").is_file())
    {
        aus.push(("lmstudio", "lmstudio"));
    }
    if Path::new("/usr/bin/llama-server").is_file() {
        aus.push(("llamacpp", "llama-server"));
    }
    if crate::codex::programm_aufloesen(Path::new("strata"), path.as_deref()).is_some() {
        aus.push(("strata", "strata"));
    }
    aus
}

fn installiert_hinweis(programm: &str) -> &'static str {
    match programm {
        "ollama" => "Starte den Dienst außerhalb von Kalnor, z. B. `systemctl start ollama`.",
        "lmstudio" => {
            "Starte den LM-Studio-Server außerhalb von Kalnor (z. B. `lms server start`)."
        }
        "strata" => {
            "Starte den 3-Tier-MoE-Server außerhalb von Kalnor und binde ihn als OpenAI-Endpunkt ein (`kalnor local add NAME --kind openai --url http://127.0.0.1:PORT`)."
        }
        _ => {
            "Starte `llama-server` selbst oder lege einen verwalteten Server an (`kalnor local add NAME --model …`)."
        }
    }
}

#[allow(clippy::too_many_lines)]
fn lokal_zeile(hints: &mut Vec<Value>, uids: &mut BTreeMap<u16, u32>) -> ZeileErgebnis {
    use crate::lokal;
    let env_url = std::env::var(kalnor_provider::profil::LOKAL_BASE_URL_VARIABLE)
        .ok()
        .filter(|w| !w.is_empty());
    let gespeichert = lokal::gespeichert();
    let (modus, datei_ungueltig) = match (&env_url, &gespeichert) {
        (Some(_), _) => ("env", false),
        (None, Ok(Some(_))) => ("file", false),
        (None, Ok(None)) => ("detected", false),
        (None, Err(_)) => ("detected", true),
    };
    // Die wirksame Liste (Datei, Umgebung oder Erkennung); ein Fehler wird nie verschluckt.
    let wirksam_ergebnis = if datei_ungueltig {
        Ok(Vec::new())
    } else {
        lokal::status_alle()
    };
    let env_ungueltig = env_url.is_some() && wirksam_ergebnis.is_err();
    let ungueltig = datei_ungueltig || env_ungueltig;
    if let Some(url) = &env_url {
        hints.push(hinweis(
            "local_base_url_override",
            "warn",
            format!(
                "KALNOR_LOCAL_BASE_URL ist gesetzt (Host {}): Datei und automatische Erkennung gelten nicht.",
                host_anzeige(url)
            ),
            Some("local"),
        ));
    }
    if env_ungueltig {
        hints.push(hinweis(
            "config_invalid",
            "error",
            "KALNOR_LOCAL_BASE_URL ist keine gültige Loopback-Adresse; lokale Server sind nicht nutzbar, bis die Variable korrigiert oder entfernt ist.".to_owned(),
            Some("local"),
        ));
    } else if datei_ungueltig {
        hints.push(hinweis(
            "config_invalid",
            "error",
            "Die Liste der lokalen Server ist ungültig. Kalnor ändert sie nicht, bis sie repariert ist; `kalnor local list` nennt den Grund.".to_owned(),
            Some("local"),
        ));
    }
    let wirksam = wirksam_ergebnis.unwrap_or_default();
    let erkannt = if modus == "detected" && !ungueltig {
        wirksam.clone()
    } else {
        lokal::erkennen()
    };
    let mut server: Vec<ServerZeile> = Vec::new();
    let zeile_aus = |s: &lokal::ServerStatus, konfiguriert: bool, in_benutzung: bool| ServerZeile {
        name: fremd::bereinigen(&s.name),
        kind: s.kind.clone(),
        port: port_von(&s.base_url).unwrap_or(0),
        konfiguriert,
        in_benutzung,
        erreichbar: s.reachable,
        modelle: s
            .models
            .iter()
            .map(|m| fremd::modellname_anzeige(&m.id))
            .collect(),
        verwaltet: s.managed_state.clone(),
    };
    for s in &wirksam {
        // In der Erkennung ist ein nicht erreichbarer Ollama nur Platzhalter.
        if modus == "detected" && !s.reachable {
            continue;
        }
        server.push(zeile_aus(s, modus != "detected", true));
    }
    let belegt: Vec<u16> = server.iter().map(|s| s.port).collect();
    if modus != "detected" {
        for s in erkannt.iter().filter(|s| s.reachable) {
            let port = port_von(&s.base_url).unwrap_or(0);
            if !belegt.contains(&port) {
                server.push(zeile_aus(s, false, false));
            }
        }
    }
    // Port-Besitzer.
    let (tcp, tcp6) = (proc_net("tcp"), proc_net("tcp6"));
    let meine = rustix::process::geteuid().as_raw();
    let besitzer: Vec<Besitzer> = server
        .iter()
        .map(|s| {
            let (b, uid) = port_besitzer_aus(&tcp, &tcp6, s.port, meine);
            if let Some(uid) = uid {
                uids.insert(s.port, uid);
            }
            b
        })
        .collect();
    let mut plan_noetig = false;
    for (s, b) in server.iter().zip(&besitzer) {
        let art = art_name(&s.kind);
        if *b == Besitzer::AnderesKonto {
            hints.push(hinweis(
                "port_owner_other",
                "warn",
                format!(
                    "Port {} ({art}) gehört einem anderen Benutzer: Prompts der Klasse `local` gingen an dessen Prozess.",
                    s.port
                ),
                Some("local"),
            ));
        }
        if modus == "file" && !s.konfiguriert && s.erreichbar {
            // Eintragen laeuft als Plan mit Vorschau (P3), nie als kopierter Befehl.
            let mut h = hinweis(
                "server_unregistered",
                "info",
                format!(
                    "{art} auf Port {} erkannt, aber nicht in local-servers.json eingetragen.",
                    s.port
                ),
                Some("local"),
            );
            h["plan"] = json!("adopt");
            h["cli"] = json!("kalnor settings adopt");
            plan_noetig = true;
            hints.push(h);
        }
        if s.konfiguriert && !s.erreichbar && s.verwaltet.as_deref() != Some("gestoppt") {
            hints.push(hinweis(
                "server_unreachable",
                "warn",
                format!(
                    "Der eingetragene Server {} ({art}, Port {}) ist nicht erreichbar.",
                    s.name, s.port
                ),
                Some("local"),
            ));
        }
    }
    let erreichbar_namen: Vec<&str> = server
        .iter()
        .filter(|s| s.erreichbar)
        .map(|s| s.kind.as_str())
        .collect();
    let installiert: Vec<&str> = installierte_server()
        .into_iter()
        .filter(|(kind, _)| !erreichbar_namen.contains(kind))
        .map(|(_, programm)| {
            hints.push(hinweis(
                "server_installed_not_running",
                "info",
                format!(
                    "{programm} ist installiert, läuft aber nicht. {}",
                    installiert_hinweis(programm)
                ),
                Some("local"),
            ));
            programm
        })
        .collect();
    // Startbar ist nur, was ein Lauf wirklich nutzt (Datei, Umgebung oder Erkennung).
    let startbar = server
        .iter()
        .any(|s| s.in_benutzung && (s.erreichbar || s.verwaltet.as_deref() == Some("gestoppt")));
    let unregistriert =
        modus != "detected" && !ungueltig && server.iter().any(|s| !s.in_benutzung && s.erreichbar);
    let zustand = if ungueltig {
        "invalid"
    } else if unregistriert {
        "improvable"
    } else if !startbar {
        "unreachable"
    } else {
        "ready"
    };
    let nutzbar: Vec<&ServerZeile> = server.iter().filter(|s| s.in_benutzung).collect();
    let erreichbar_zahl = nutzbar.iter().filter(|s| s.erreichbar).count();
    let modelle_zahl: usize = nutzbar.iter().map(|s| s.modelle.len()).sum();
    let mut text = match zustand {
        "invalid" => "Die Liste der lokalen Server ist ungültig.".to_owned(),
        "unreachable" => {
            format!("Kein lokaler Server erreichbar. Kalnor sucht auf den Ports {ERKENNUNGSPORTS}.")
        }
        "improvable" if !startbar => "Kein eingetragener Server erreichbar.".to_owned(),
        _ => format!(
            "{erreichbar_zahl} Server erreichbar, {modelle_zahl} {}.",
            if modelle_zahl == 1 {
                "Modell"
            } else {
                "Modelle"
            }
        ),
    };
    if unregistriert {
        for s in server.iter().filter(|s| !s.in_benutzung && s.erreichbar) {
            text.push_str(&format!(
                " {} auf Port {} erkannt, aber nicht eingetragen.",
                art_name(&s.kind),
                s.port
            ));
        }
    }
    let server_json: Vec<Value> = server
        .iter()
        .zip(&besitzer)
        .map(|(s, b)| {
            let mut z = json!({
                "name": s.name, "kind": s.kind, "port": s.port,
                "origin": if s.konfiguriert { "configured" } else { "detected" },
                "in_use": s.in_benutzung,
                "reachable": s.erreichbar,
                "model_count": s.modelle.len(),
                "models": s.modelle.iter().take(50).collect::<Vec<_>>(),
                "owner": b.name(),
            });
            if let Some(v) = &s.verwaltet {
                z["managed_state"] = json!(fremd::bereinigen(v));
            }
            z
        })
        .collect();
    let next_step = if zustand == "ready" {
        Value::Null
    } else if plan_noetig {
        json!({"kind": "plan", "plan_kind": "adopt", "cli": "kalnor settings adopt"})
    } else {
        next_step_hilfe("local")
    };
    let config_sha = lokal::datei_pfad()
        .filter(|p| p.is_file())
        .and_then(|p| std::fs::read(p).ok())
        .map(|bytes| {
            use sha2::{Digest, Sha256};
            Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        });
    ZeileErgebnis {
        zeile: json!({
            "backend": "local", "class": "local", "state": zustand, "startable": startbar,
            "list_mode": modus, "config_sha256": config_sha,
            "servers": server_json,
            "installed_not_running": installiert,
            "check": json!({"available": true, "reason": null}),
            "text": text,
            "next_step": next_step,
        }),
        startbar,
    }
}

// ---------------------------------------------------------------------------
// Zusammenbau

/// Rollen der Ketten, deren Backend nicht startbar ist (nur Hinweise, geschrieben wird nichts).
fn rollen_hinweise(startbar: &BTreeMap<String, bool>, hints: &mut Vec<Value>) {
    let Ok(belegung) = crate::kette::rollen::Belegung::mit_override() else {
        hints.push(hinweis(
            "config_invalid",
            "warn",
            "chains.v1.json ist ungültig; die Rollen der Ketten lassen sich nicht prüfen."
                .to_owned(),
            None,
        ));
        return;
    };
    let klassen = belegung.als_json();
    let Some(klassen) = klassen.as_object() else {
        return;
    };
    for (klasse, rollen) in klassen {
        // Je Backend die betroffenen Rollen sammeln.
        let mut je_backend: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        for (rolle, wert) in rollen.as_object().into_iter().flatten() {
            if let Some(backend) = wert.get("backend").and_then(Value::as_str)
                && startbar.get(backend) == Some(&false)
            {
                je_backend
                    .entry(backend.to_owned())
                    .or_default()
                    .push(rolle);
            }
        }
        for (backend, rollen) in je_backend {
            let mut h = hinweis(
                "role_backend_unavailable",
                "warn",
                format!(
                    "In der Klasse {klasse} nutzt die Rolle {} das Backend {backend}, das nicht startbar ist.",
                    rollen.join(", ")
                ),
                Some(&backend),
            );
            h["class"] = json!(klasse);
            h["roles"] = json!(rollen);
            hints.push(h);
        }
    }
}

/// Baut das Lagebild. Rein lesend: keine Konfiguration, kein Ledger-Schreiben, kein
/// Kontingent-Abruf. `refresh` leert nur den Versionscache.
#[must_use]
pub fn erzeugen(daten: &Path, refresh: bool) -> Lagebild {
    let lage = ledger_lage(daten);
    let mut hints: Vec<Value> = Vec::new();
    let mut pfade = BTreeMap::new();
    let mut uids = BTreeMap::new();
    let ansicht = match Ansicht::laden() {
        Ok(a) => a,
        Err(_) => {
            hints.push(hinweis(
                "config_invalid",
                "error",
                "providers.v1.json ist ungültig; nur die eingebetteten Anbieter gelten. `kalnor provider check` nennt den Grund.".to_owned(),
                None,
            ));
            Ansicht::mit(
                crate::anbieter::Registry::eingebettet_ungeprueft()
                    .unwrap_or_else(|_| crate::anbieter::Registry::leer()),
            )
        }
    };
    let mut zeilen: Vec<Value> = Vec::new();
    let mut startbar: BTreeMap<String, bool> = BTreeMap::new();
    for backend in Backend::alle() {
        let erg = match backend {
            Backend::Claude => Some(abo_zeile(
                "claude",
                Cli::Claude,
                "KALNOR_CLAUDE_BIN",
                &lage,
                refresh,
                &mut hints,
                &mut pfade,
            )),
            Backend::Codex => Some(abo_zeile(
                "codex",
                Cli::Codex,
                "KALNOR_CODEX_BIN",
                &lage,
                refresh,
                &mut hints,
                &mut pfade,
            )),
            Backend::Agy => Some(abo_zeile(
                "agy",
                Cli::Agy,
                "KALNOR_AGY_BIN",
                &lage,
                refresh,
                &mut hints,
                &mut pfade,
            )),
            Backend::Anbieter(_) => anbieter_zeile(*backend, &ansicht, &lage, &mut hints),
            Backend::Lokal => Some(lokal_zeile(&mut hints, &mut uids)),
        };
        if let Some(e) = erg {
            startbar.insert(backend.name().to_owned(), e.startbar);
            zeilen.push(e.zeile);
        }
    }
    rollen_hinweise(&startbar, &mut hints);
    let bereit = startbar.values().filter(|b| **b).count();
    if bereit == 0 {
        hints.push(hinweis(
            "no_backend_ready",
            "error",
            "Noch kein Backend startbereit. Am schnellsten geht ein lokaler Server: Ollama installieren und starten.".to_owned(),
            None,
        ));
    }
    let json = json!({
        "checked_at": crate::konfig::jetzt_ts(),
        "summary": {"startable": bereit, "total": zeilen.len(), "hints": hints.len()},
        "backends": zeilen,
        "hints": hints,
    });
    Lagebild { json, pfade, uids }
}

impl Lagebild {
    /// Menschenlesbare Ausgabe der CLI (deutsch, Fremdtext bereinigt). Nennt als einzige
    /// Ausgabe Programmpfade und die UID eines fremden Port-Besitzers.
    #[must_use]
    pub fn text(&self) -> String {
        let j = &self.json;
        let zusammen = &j["summary"];
        let mut aus = format!(
            "Einstellungen (geprüft {})\n{} von {} Backends startbereit, {} Hinweise\n\n",
            j["checked_at"].as_str().unwrap_or("unbekannt"),
            zusammen["startable"],
            zusammen["total"],
            zusammen["hints"],
        );
        for b in j["backends"].as_array().into_iter().flatten() {
            let name = b["backend"].as_str().unwrap_or("?");
            aus.push_str(&format!(
                "{:<10} {:<20} {}\n",
                terminal_sicher_zeile(name),
                zustand_text(b["state"].as_str().unwrap_or("unknown")),
                terminal_sicher_zeile(b["text"].as_str().unwrap_or(""))
            ));
            if let Some(pfad) = self.pfade.get(name) {
                aus.push_str(&format!(
                    "{:<10} {:<20} Programm: {}\n",
                    "",
                    "",
                    fremd::fish_quote(&terminal_sicher_zeile(pfad))
                ));
            }
            for s in b["servers"].as_array().into_iter().flatten() {
                let port = s["port"].as_u64().unwrap_or(0);
                let besitzer = match s["owner"].as_str() {
                    Some("self") => "gehört dir".to_owned(),
                    Some("system") => "Systemkonto".to_owned(),
                    Some("other_user") => self
                        .uids
                        .get(&u16::try_from(port).unwrap_or(0))
                        .map_or_else(
                            || "anderer Benutzer".to_owned(),
                            |uid| format!("anderer Benutzer (UID {uid}), Vorsicht"),
                        ),
                    _ => "Besitzer unbekannt".to_owned(),
                };
                aus.push_str(&format!(
                    "    {:<14} {:<9} Port {:<6} {:<15} {:>3} Modelle  {}  [{}]\n",
                    terminal_sicher_zeile(s["name"].as_str().unwrap_or("?")),
                    terminal_sicher_zeile(s["kind"].as_str().unwrap_or("?")),
                    port,
                    if s["reachable"] == true {
                        "erreichbar"
                    } else {
                        "nicht erreichbar"
                    },
                    s["model_count"],
                    besitzer,
                    if s["origin"] == "configured" {
                        "eingetragen"
                    } else if s["in_use"] == true {
                        "erkannt"
                    } else {
                        "erkannt, nicht eingetragen"
                    },
                ));
            }
        }
        let hinweise = j["hints"].as_array().cloned().unwrap_or_default();
        if !hinweise.is_empty() {
            aus.push_str("\nHinweise\n");
            for h in &hinweise {
                aus.push_str(&format!(
                    "  - {}\n",
                    terminal_sicher_zeile(h["text"].as_str().unwrap_or(""))
                ));
                if let Some(befehl) = h["command"].as_str() {
                    aus.push_str(&format!("    {}\n", terminal_sicher_zeile(befehl)));
                }
            }
        }
        let offen: Vec<&str> = j["backends"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["next_step"]["cli"].is_string())
            .filter_map(|b| b["next_step"]["cli"].as_str())
            .collect();
        if !offen.is_empty() {
            aus.push_str("\nSo behebst du es\n");
            for cli in offen {
                aus.push_str(&format!("  {}\n", terminal_sicher_zeile(cli)));
            }
        }
        aus
    }
}

fn zustand_text(zustand: &str) -> &'static str {
    match zustand {
        "ready" => "bereit",
        "found" => "gefunden",
        "not_found" => "nicht gefunden",
        "missing_key" => "Schlüssel fehlt",
        "key_rejected" => "Schlüssel abgelehnt",
        "improvable" => "verbesserbar",
        "unreachable" => "nicht erreichbar",
        "invalid" => "ungültig",
        _ => "unbekannt",
    }
}

// ---------------------------------------------------------------------------
// Schluesselprobe als JSON/Text

/// JSON einer Schluesselprobe (`POST /api/settings/backends/{backend}/check`,
/// `kalnor settings check --json`). Nie Rohantwort, Header oder Schluessel.
#[must_use]
pub fn probe_json(ergebnis: &kontingente::ProbeErgebnis) -> Value {
    let kategorie = ergebnis.kategorie;
    json!({
        "backend": ergebnis.backend,
        "checked_at": crate::konfig::jetzt_ts(),
        "category": kategorie.name(),
        "ok": kategorie == kontingente::ProbeKategorie::Ok,
        "http_status": ergebnis.http_status,
        "failure_class": ergebnis.fehlerklasse.map(|k| k.name()),
        "text": probe_text(ergebnis),
    })
}

/// Satz zum Ergebnis einer Probe.
#[must_use]
pub fn probe_text(ergebnis: &kontingente::ProbeErgebnis) -> String {
    use kontingente::ProbeKategorie::{
        ConnectionFailed, InvalidResponse, KeyRejected, NetworkError, Ok, ProviderError,
        RateLimited,
    };
    let status = ergebnis
        .http_status
        .map_or(String::new(), |s| format!(" (HTTP {s})"));
    match ergebnis.kategorie {
        Ok if matches!(ergebnis.backend.as_str(), "codex" | "claude" | "agy") => {
            format!("Verbindung zu {} in Ordnung.", ergebnis.backend)
        }
        Ok if ergebnis.backend == "local" => "Lokale Server erreichbar.".to_owned(),
        Ok => "Schlüssel in Ordnung.".to_owned(),
        KeyRejected => format!("Schlüssel abgelehnt{status}."),
        RateLimited => "Anbieter überlastet (429), später erneut prüfen.".to_owned(),
        ProviderError => format!("Der Anbieter meldet einen Fehler{status}."),
        NetworkError => "Anbieter nicht erreichbar.".to_owned(),
        InvalidResponse => "Antwort des Anbieters nicht lesbar.".to_owned(),
        ConnectionFailed if ergebnis.backend == "local" => {
            "Kein lokaler Server erreichbar.".to_owned()
        }
        ConnectionFailed => {
            format!(
                "{} antwortet nicht: Programm nicht startbar, nicht angemeldet oder Zeitlimit.",
                ergebnis.backend
            )
        }
    }
}

/// Ob `backend` ein bekanntes Backend ist (codex oder wahlbar wie bei `run`).
#[must_use]
pub fn backend_bekannt(backend: &str) -> bool {
    backend == "codex" || Backend::parsen(Some(backend)).is_ok()
}

/// Gemeinsame JSON-Form einer Probe, die nicht stattfindet (CLI `--json` und Web): `code` und
/// `category` tragen dieselbe feste Kennung, `text` und `error` denselben Satz.
#[must_use]
pub fn fehler_json(backend: &str, code: &str, text: &str) -> Value {
    json!({
        "backend": fremd::bereinigen(backend),
        "ok": false,
        "category": code,
        "code": code,
        "error": text,
        "text": text,
    })
}

/// [`fehler_json`] zu einer Ablehnung der Probe.
#[must_use]
pub fn ablehnung_json(backend: &str, a: kontingente::ProbeAblehnung) -> Value {
    fehler_json(backend, a.code(), &ablehnung_text(backend, a))
}

/// Text zu einer Ablehnung der Probe.
#[must_use]
pub fn ablehnung_text(backend: &str, a: kontingente::ProbeAblehnung) -> String {
    use kontingente::ProbeAblehnung::{
        NichtUnterstuetzt, SchluesselFehlt, Speichern, UeberschreibungAktiv,
    };
    match a {
        NichtUnterstuetzt => format!("Für {backend} gibt es keine Schlüsselprobe."),
        UeberschreibungAktiv => {
            let host = kontingente::ueberschreibung_variable(backend)
                .and_then(|v| std::env::var(v).ok())
                .map_or_else(|| "unbekannt".to_owned(), |w| host_anzeige(&w));
            format!(
                "Basis-URL überschrieben (Host {host}), Prüfung aus Sicherheitsgründen gesperrt."
            )
        }
        SchluesselFehlt => format!("Der Schlüssel für {backend} fehlt in der Umgebung."),
        Speichern => "Die Beobachtung konnte nicht gespeichert werden.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TCP: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:2CAA 00000000:0000 0A 00000000:00000000 00:00000000 00000000   968        0 12345 1 0000000000000000 100 0 0 10 0\n   1: 0100007F:04D2 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 12346 1 0000000000000000 100 0 0 10 0\n   2: 0100007F:1F90 0100007F:9999 01 00000000:00000000 00:00000000 00000000  1001        0 12347 1 0000000000000000 100 0 0 10 0\n   3: 0A00A8C0:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 12348 1 0000000000000000 100 0 0 10 0\n";
    const TCP6: &str = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 00000000000000000000000001000000:2CAA 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 22345 1 0000000000000000 100 0 0 10 0\n   1: 00000000000000000000000000000000:1234 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1002        0 22346 1 0000000000000000 100 0 0 10 0\n";

    #[test]
    fn port_besitzer_klassen() {
        // 11434 = 0x2CAA: ein Socket mit UID 968 auf 127.0.0.1.
        assert_eq!(
            port_besitzer_aus(TCP, "", 11434, 1000),
            (Besitzer::System, Some(968))
        );
        // 1234 = 0x04D2: der eigene Benutzer.
        assert_eq!(
            port_besitzer_aus(TCP, "", 1234, 1000),
            (Besitzer::SelbstBenutzer, Some(1000))
        );
        // 8080: nur ein Socket auf einer LAN-Adresse (nicht Loopback) und eine bestehende
        // Verbindung (Status 01): zaehlt nicht.
        assert_eq!(
            port_besitzer_aus(TCP, "", 8080, 1000),
            (Besitzer::Unbekannt, None)
        );
        // Mehrere Sockets je Port: das auffaelligste Konto gewinnt (968 in tcp, 1001 in tcp6).
        assert_eq!(
            port_besitzer_aus(TCP, TCP6, 11434, 1000),
            (Besitzer::AnderesKonto, Some(1001))
        );
        // 0x1234 = 4660 lauscht auf allen Adressen (tcp6) unter UID 1002.
        assert_eq!(
            port_besitzer_aus("", TCP6, 4660, 1000),
            (Besitzer::AnderesKonto, Some(1002))
        );
        // Kaputte Eingabe ergibt unbekannt, nie einen Absturz.
        assert_eq!(
            port_besitzer_aus("müll\nmüll", "", 1, 1),
            (Besitzer::Unbekannt, None)
        );
    }

    #[test]
    fn vor_text_stufen() {
        assert_eq!(vor_text(5), "gerade eben");
        assert_eq!(vor_text(300), "vor 5 Min.");
        assert_eq!(vor_text(7200), "vor 2 Std.");
        assert_eq!(vor_text(86_400), "vor 1 Tag");
        assert_eq!(vor_text(3 * 86_400), "vor 3 Tagen");
    }

    #[test]
    fn betrag_wird_deutsch_gerundet() {
        assert_eq!(betrag_text(12_400_000), "12,40");
        assert_eq!(betrag_text(999_999), "1,00");
        assert_eq!(betrag_text(0), "0,00");
    }

    #[test]
    fn hilfe_kennt_backends_und_nie_einen_echten_schluessel() {
        for b in ["claude", "codex", "local", "deepseek", "kimi"] {
            let text = hilfe_text(b).unwrap_or_else(|| panic!("{b}"));
            assert!(text.contains("speichert sie nie"), "{b}");
        }
        let ds = hilfe_text("deepseek").unwrap();
        assert!(
            ds.contains("set -gx DEEPSEEK_API_KEY <dein-schlüssel>"),
            "{ds}"
        );
        assert!(
            ds.contains("export DEEPSEEK_API_KEY=<dein-schlüssel>"),
            "{ds}"
        );
        assert!(hilfe_text("gibt-es-nicht").is_none());
    }

    #[test]
    fn cli_zeile_hat_keinen_doppelpunkt_bei_abgekuerztem_alter() {
        let mit_std = cli_status_text("claude 2.1.332", "zuletzt aktiv vor 5 Std.", "");
        assert_eq!(mit_std, "claude 2.1.332 gefunden, zuletzt aktiv vor 5 Std.");
        let gerade_eben = cli_status_text("codex 0.171.0", "zuletzt aktiv gerade eben", "");
        assert_eq!(
            gerade_eben,
            "codex 0.171.0 gefunden, zuletzt aktiv gerade eben."
        );
    }
}
