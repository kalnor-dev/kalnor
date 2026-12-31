//! Arbeitsflaeche (`kalnor web`): schlanke, lokale HTTP-Oberflaeche.
//!
//! `axum` und `tokio` stecken ausschliesslich in diesem Modul; der Kern
//! bleibt synchron. Der Server bindet nur an 127.0.0.1 und fuehrt alle
//! Pflichtpruefungen aus `docs/architektur.md` (Abschnitt "Arbeitsflaeche
//! (Web)") aus: Host-Pruefung, Sitzung, POST-Schutz, Sicherheitsheader,
//! Audit und Aktionen ueber `kalnor run`/`kalnor kill` als Kindprozess.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use axum::body::Body;
use axum::extract::rejection::{BytesRejection, FailedToBufferBody, JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path as AxumPfad, Query, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self as axum_middleware, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use rustix::fs::{FlockOperation, flock};
use rustix::process::{Pid, Signal, kill_process};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::backend::Backend;
use crate::befehle::{
    billing_modus, feld_summe, gemeldete_laufkosten, ist_terminal_zustand, letzter_assistent_text,
};
use crate::cli::WebArgs;
use crate::fehler::Fehler;
use crate::konfig;
use crate::lokal;
use kalnor_ledger::bericht::{FeldSumme, TokenSummen, ZeitraumBericht, bericht_zeitraum};
use kalnor_ledger::preise::PreisTabelle;
use kalnor_ledger::projektion::{BillingEingaben, Projektion, Quelle, projiziere};
use kalnor_ledger::{EventStore, LaufZustand, LedgerFehler, SqliteLedger, StateStore};
use kalnor_protocol::{Ereignis, Payload, RunId, Wert, ZugriffArt};

mod aenderungen;
mod allgemein;
mod api_error;
use api_error::ApiError;
pub(crate) mod anhaenge;
mod appearance;
mod archiv;
mod assets;
mod auth;
mod benachrichtigung;
mod bilder;
mod btw;
mod codex_kollaboration;
mod context_doctor;
mod desktop_starter;
mod elicitation;
mod ergebnisse;
mod gitstand;
mod inbox;
mod ketten;
mod konfig_ui;
mod laeufe_api;
use laeufe_api::*;
mod einstellungen_api;
use einstellungen_api::*;
mod warteschlange;
use warteschlange::*;
mod audit_log;
use audit_log::*;
mod middleware;
use middleware::*;
mod prompt_context;
pub(crate) use prompt_context::verlaufsauftrag;
use prompt_context::{
    baue_gespraechskontext, ist_compact_auftrag, notizen_fuer_auftrag, recherche_folge_status,
    recherche_start_pruefen, recherche_vorlauf_aktiv,
};
mod run_flow;
use run_flow::*;
mod run_process;
use run_process::*;
mod live;
mod llama;
pub(crate) mod modelle;
mod registry;
mod schreiben;
mod shell;
mod sprache;
mod standards;
mod suche;
mod themes;
mod verwaltung;
pub(crate) use verwaltung::chat_laufziele;
mod verzeichnisse;
mod vorschau;
mod waehrung;
mod werkzeuge;
pub(crate) mod wissen;
mod worktree;

pub use desktop_starter::web_install_desktop;
pub(crate) use modelle::{backend_liste_schnell, backend_liste_sync};

/// Standard-Port der Arbeitsflaeche.
const STANDARD_PORT: u16 = 8741;
/// Content-Security-Policy laut Architektur.
const CSP: &str = "default-src 'none'; font-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; media-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";
/// Maximale Groesse eines Request-Bodys in Bytes.
const MAX_REQUEST_BODY: usize = 64 * 1024;
/// Groesster Body des Archiv-Imports (`POST /api/usage/archive`).
const MAX_ARCHIV_BODY: usize = 64 * 1024 * 1024;
/// Maximale Anzahl gleichzeitig laufender Kinder.
const MAX_AKTIVE_KINDER: usize = 4;
/// Gueltigkeitsdauer einer Sitzung (14 Tage ab letzter Aktivitaet).
const SITZUNGS_DAUER: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// Restlaufzeit, ab der eine aktive Sitzung gleitend verlaengert wird.
const SITZUNGS_VERLAENGERN_AB: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Absolutes Hoechstalter einer Sitzung ab Anmeldung (30 Tage).
const SITZUNGS_MAX_DAUER: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Gueltigkeitsdauer des Einmal-Tokens in `web/token` (2 Minuten).
const TOKEN_DAUER: Duration = Duration::from_secs(2 * 60);
/// Frist für die Lauf-ID-Zeile eines Kindes.
const START_FRIST: Duration = Duration::from_secs(15);
/// Wartefrist nach SIGTERM, bevor das Kind per SIGKILL beendet wird.
const BEENDEN_WARTEFRIST: Duration = Duration::from_secs(15);
/// Hoechstens so viele 401/421-Zeilen je Minute ins Audit.
const MAX_ABWEISUNGEN_PRO_FENSTER: u64 = 60;
/// Fenster der Abweisungs-Drossel.
const ABWEISUNGS_FENSTER: Duration = Duration::from_secs(60);
/// Laenge, auf die Pfade in Abweisungs-Audits gekuerzt werden.
const MAX_AUDIT_PFAD: usize = 200;
/// Laengste Servername und laengstes Detail in Audit-Zeilen lokaler Server.
const MAX_AUDIT_NAME: usize = 64;
const MAX_AUDIT_DETAIL: usize = 200;
/// Laenge, auf die stderr/stdout von `kalnor kill` gekuerzt wird.
const MAX_KILL_AUSGABE: usize = 200;
/// Hoechstzahl ausstehender Folgeauftraege je Unterhaltung.
const MAX_QUEUE_PRO_KETTE: usize = 10;
/// Hoechstlaenge des bereinigten Gespraechskontexts bei Backend-/Modellwechsel (Zeichen).
const MAX_KONTEXT_ZEICHEN: usize = 24_000;
/// Praefix des Brueckentextes fuer den neuen Abschnitt.
const KONTEXT_KOPF_PRAEFIX: &str = "[Previous conversation history — ";
/// Trennmarke vor dem neuen Auftrag im Brueckentext.
const KONTEXT_ANFRAGE_MARKE: &str = "[Aktuelle Anfrage]";
/// Anweisung fuer Komprimierungs-Auftraege (`/compact`) unmittelbar vor `KONTEXT_ANFRAGE_MARKE`.
const COMPACT_PROMPT_ANWEISUNG: &str = "\n\n[Compaction] Summarize the conversation so far concisely to continue in this fresh session (1. Goal & constraints, 2. Decisions made, 3. Modified files & state, 4. Open next steps).";
/// Hinweis, wenn eine Warteschlange nach Abbruch/Fehler gestoppt wurde.
const MELDUNG_QUEUE_GESTOPPT: &str =
    "Queue stopped because the running prompt did not finish normally.";

const MELDUNG_NICHT_ANGEMELDET: &str = "Not signed in";
const MELDUNG_HOST: &str = "invalid Host header";
const MELDUNG_ABGELEHNT: &str = "Action rejected";
const MELDUNG_START_FEHLGESCHLAGEN: &str = "Start failed";
const CWD_GESCHUETZT_PRAEFIX: &str = "cwd is inside protected data";
const MELDUNG_CWD_GESCHUETZT: &str = "Invalid input: cwd is inside or equals protected data (Kalnor data, config, registry repo with secrets/, or keys). Choose a different folder; parent folders that merely contain them are allowed (the wrapper hides them).";
const MELDUNG_ALLGEMEIN_GESCHUETZT: &str = "Invalid input: cwd — the folder for conversations without a project (web.v1.json, general_dir) is inside protected data (Kalnor data, config, registry repo with secrets/, or keys). Choose a different location.";
const MELDUNG_ALLGEMEIN_UNGUELTIG: &str = "Invalid input: cwd — the folder for conversations without a project is not usable (web.v1.json, general_dir: absolute path under $HOME).";
const MELDUNG_AKTION_FEHLGESCHLAGEN: &str = "Action failed";
const MELDUNG_SERVERFEHLER: &str = "Internal server error";
const MELDUNG_ZU_VIELE_KINDER: &str = "Too many concurrent runs";
const MELDUNG_ANFRAGE_ZU_GROSS: &str = "Request too large";
const MELDUNG_ABGEMELDET: &str = "signed out";

const INDEX_HTML: &str = include_str!("index.html");
const APP_CSS: &str = include_str!("app.css");
const APP_JS: &str = include_str!("app.js");
/// Gebuendelte Schrift (Subset von IBM Plex, OFL-1.1, umbenannt), siehe `docs/lizenzen.md`.
const SCHRIFTEN: [(&str, &[u8]); 4] = [
    (
        "kalnor-sans-400.woff2",
        include_bytes!("schrift/kalnor-sans-400.woff2"),
    ),
    (
        "kalnor-sans-500.woff2",
        include_bytes!("schrift/kalnor-sans-500.woff2"),
    ),
    (
        "kalnor-sans-600.woff2",
        include_bytes!("schrift/kalnor-sans-600.woff2"),
    ),
    (
        "kalnor-mono-400.woff2",
        include_bytes!("schrift/kalnor-mono-400.woff2"),
    ),
];
const SCHRIFT_LIZENZ: &str = include_str!("schrift/OFL.txt");
const KALNOR_LIZENZ: &str = include_str!("../../../../LICENSE");
const DRITT_LIZENZEN: &str = include_str!("../../../../THIRD-PARTY-LICENSES");
const KALNOR_QUELLE_HINWEIS: &str = "\
Kalnor - Source Code & Licensing Notice
=======================================

Kalnor is free software licensed under the GNU Affero General Public License
v3.0 or later (AGPL-3.0-or-later).
Copyright (c) 2026 Andreas Hafner and Kalnor Contributors.

Corresponding Source Code:
  https://github.com/kalnor-dev/kalnor

Project Homepage:
  https://kalnor.dev

Local License & Attribution Documents:
  /licenses/LICENSE               Kalnor license (AGPL-3.0-or-later)
  /licenses/THIRD-PARTY-LICENSES  Third-party crates, notices, and assets
  /licenses/OFL.txt               Font license (SIL OFL 1.1)
  /licenses/xterm-LICENSE         Terminal emulator license (MIT)
";

/// Fehler der Arbeitsflaeche.
#[derive(Debug)]
pub enum WebFehler {
    /// Dateisystemfehler.
    Io(std::io::Error),
    /// Bedienfehler (z. B. fehlende Umgebung): Exitcode 2.
    Bedienung(String),
    /// Sonstiger Laufzeitfehler: Exitcode 1.
    Sonstiges(String),
}

impl WebFehler {
    /// Exitcode für `kalnor web`.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            WebFehler::Bedienung(_) => 2,
            WebFehler::Io(_) | WebFehler::Sonstiges(_) => 1,
        }
    }
}

impl fmt::Display for WebFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WebFehler::Io(fehler) => write!(f, "Arbeitsflaeche: {fehler}"),
            WebFehler::Bedienung(text) => write!(f, "Arbeitsflaeche: {text}"),
            WebFehler::Sonstiges(text) => write!(f, "Arbeitsflaeche: {text}"),
        }
    }
}

impl std::error::Error for WebFehler {}

impl From<std::io::Error> for WebFehler {
    fn from(fehler: std::io::Error) -> Self {
        WebFehler::Io(fehler)
    }
}

/// Gemeinsamer Zustand aller Routen.
#[derive(Clone)]
pub(super) struct AppState {
    token_pfad: PathBuf,
    anmeldungs_sperre: Arc<Mutex<()>>,
    login_throttle: Arc<Mutex<auth::LoginThrottle>>,
    audit_sperre: Arc<Mutex<()>>,
    sitzungen: Sitzungen,
    kinder: LaufendeKinder,
    abweisungs_drossel: AbweisungsDrossel,
    port: u16,
    bind_ip: String,
    allowed_hosts: Vec<String>,
    vorschau_port: u16,
    vorschauen: vorschau::Vorschauen,
    aenderungen_cache: AenderungenCache,
    lauf_cache: LaufCache,
    daten: PathBuf,
    audit: PathBuf,
    preise: PreisTabelle,
    kontingente: Arc<crate::kontingente::Kontingente>,
    /// Stand des Hintergrund-Imports externer Sitzungen.
    extern_import: crate::extern_verbrauch::GeteilterStatus,
    /// Offene Terminals in der App (`shell`).
    terminals: shell::Terminals,
    /// Serverseitige Warteschlange je Gespraechskette (`D2.2`).
    warteschlange: KettenWarteschlange,
}

/// Sitzungen: im Speicher nur als SHA-256-Hash, in der Datei zusaetzlich mit
/// Ablaufzeit und Port. Der Vergleich bleibt konstantzeitig ueber den Hash.
#[derive(Clone)]
struct Sitzungen {
    innere: Arc<Mutex<Vec<Sitzung>>>,
    pfad: PathBuf,
    port: u16,
    idle_timeout_secs: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Sitzung {
    hash: String,
    #[serde(rename = "expires_at")]
    ablauf: u64,
    #[serde(rename = "max_expires_at", default)]
    max_ablauf: u64,
    #[serde(default)]
    last_seen: u64,
    port: u16,
}

impl Sitzung {
    fn normalisiere_altbestand(&mut self, jetzt: u64) -> bool {
        let mut changed = false;
        if self.max_ablauf == 0 {
            self.max_ablauf = self
                .ablauf
                .min(jetzt.saturating_add(SITZUNGS_MAX_DAUER.as_secs()));
            changed = true;
        }
        if self.last_seen == 0 {
            self.last_seen = jetzt;
            changed = true;
        }
        changed
    }

    fn ist_aktiv(&self, jetzt: u64, idle_timeout_secs: u64) -> bool {
        let within_idle = idle_timeout_secs == 0
            || self.last_seen == 0
            || jetzt.saturating_sub(self.last_seen) < idle_timeout_secs;
        self.ablauf > jetzt && self.max_ablauf > jetzt && within_idle
    }
}

impl Sitzungen {
    #[cfg(test)]
    fn neu(pfad: PathBuf, port: u16) -> Self {
        Self::neu_with_idle(pfad, port, 0)
    }

    fn neu_with_idle(pfad: PathBuf, port: u16, idle_timeout_secs: u64) -> Self {
        Self {
            innere: Arc::new(Mutex::new(Vec::new())),
            pfad,
            port,
            idle_timeout_secs,
        }
    }

    /// Laedt nicht abgelaufene Sitzungen des eigenen Ports. Bei einer
    /// kaputten Datei bleibt der Speicher leer und der Aufruf liefert Err.
    fn laden(&self) -> Result<usize, String> {
        // Nach einem fehlgeschlagenen Logout ist der alte Stand dieses Ports
        // nicht vertrauenswuerdig. Auch ein unlesbarer Marker sperrt ihn.
        if self
            .widerruf_pfad()
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            return Err("Session file locked after failed revocation".to_owned());
        }
        let mut eintraege = match self.datei_eintraege() {
            Ok(eintraege) => eintraege,
            Err(fehler) => {
                let Ok(mut liste) = self.innere.lock() else {
                    return Err(fehler);
                };
                liste.clear();
                return Err(fehler);
            }
        };
        let jetzt = jetzt_secs();
        let mut normalisiert = false;
        for eintrag in &mut eintraege {
            if eintrag.normalisiere_altbestand(jetzt) {
                normalisiert = true;
            }
        }
        let mut eigen: Vec<Sitzung> = eintraege
            .into_iter()
            .filter(|eintrag| {
                eintrag.port == self.port && eintrag.ist_aktiv(jetzt, self.idle_timeout_secs)
            })
            .collect();
        eigen.sort_by_key(|eintrag| eintrag.ablauf);
        let anzahl = eigen.len();
        if anzahl > 4 {
            let entfernen = anzahl - 4;
            eigen.drain(..entfernen);
        }
        let gekuerzt = anzahl != eigen.len();
        if let Ok(mut liste) = self.innere.lock() {
            *liste = eigen;
        }
        if gekuerzt || normalisiert {
            let _ = self.pflegen_gesperrt();
        }
        Ok(anzahl)
    }

    fn hinzufuegen(&self, sitzung: String) {
        let hash = sha256_hex(sitzung.as_bytes());
        let jetzt = jetzt_secs();
        let ablauf = jetzt.saturating_add(SITZUNGS_DAUER.as_secs());
        let max_ablauf = jetzt.saturating_add(SITZUNGS_MAX_DAUER.as_secs());
        {
            let Ok(mut liste) = self.innere.lock() else {
                return;
            };
            liste.retain(|eintrag| eintrag.ist_aktiv(jetzt, self.idle_timeout_secs));
            if !liste.iter().any(|eintrag| eintrag.hash == hash) {
                liste.push(Sitzung {
                    hash,
                    ablauf,
                    max_ablauf,
                    last_seen: jetzt,
                    port: self.port,
                });
            }
            liste.sort_by_key(|eintrag| eintrag.ablauf);
            let anzahl = liste.len();
            if anzahl > 4 {
                liste.drain(..(anzahl - 4));
            }
        }
        let _ = self.pflegen_gesperrt();
    }

    fn pruefen_und_verlaengern(&self, kandidat: &str) -> (bool, Option<u64>) {
        let hash = sha256_hex(kandidat.as_bytes());
        let mut gefunden = false;
        let mut neue_max_age = None;
        let abgelaufen;
        {
            let Ok(mut liste) = self.innere.lock() else {
                return (false, None);
            };
            let jetzt = jetzt_secs();
            let vorher = liste.len();
            liste.retain(|eintrag| eintrag.ist_aktiv(jetzt, self.idle_timeout_secs));
            abgelaufen = liste.len() != vorher;
            let schwelle = jetzt.saturating_add(SITZUNGS_VERLAENGERN_AB.as_secs());
            for eintrag in liste.iter_mut() {
                if kalnor_security::crypto::constant_time_eq(
                    eintrag.hash.as_bytes(),
                    hash.as_bytes(),
                ) {
                    gefunden = true;
                    eintrag.last_seen = jetzt;
                    let ziel_ablauf = jetzt
                        .saturating_add(SITZUNGS_DAUER.as_secs())
                        .min(eintrag.max_ablauf);
                    if eintrag.ablauf <= schwelle && ziel_ablauf > eintrag.ablauf {
                        eintrag.ablauf = ziel_ablauf;
                        neue_max_age = Some(ziel_ablauf.saturating_sub(jetzt));
                    }
                }
            }
        }
        if abgelaufen || neue_max_age.is_some() {
            let _ = self.pflegen_gesperrt();
        }
        (gefunden, neue_max_age)
    }

    fn gueltig(&self, kandidat: &str) -> bool {
        self.pruefen_und_verlaengern(kandidat).0
    }

    /// Widerruft zuerst im Speicher, dann dauerhaft. Bei einem Schreibfehler
    /// sperrt der Marker das Laden alter Sitzungen ausschliesslich dieses Ports.
    fn entfernen(&self, kandidat: &str) -> Result<(), String> {
        let hash = sha256_hex(kandidat.as_bytes());
        let jetzt = jetzt_secs();
        {
            let mut liste = self.innere.lock().map_err(|_| "Session store locked")?;
            liste.retain(|sitzung| {
                !kalnor_security::crypto::constant_time_eq(sitzung.hash.as_bytes(), hash.as_bytes())
                    && sitzung.ist_aktiv(jetzt, self.idle_timeout_secs)
            });
        }
        if let Err(fehler) = self.pflegen_gesperrt() {
            let marker = self.widerruf_pfad();
            if !marker.try_exists().map_err(|e| e.to_string())? {
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&marker)
                    .and_then(|datei| datei.sync_all())
                    .map_err(|e| e.to_string())?;
                self.ordner_sichern()?;
            }
            return Err(fehler);
        }
        Ok(())
    }

    fn widerruf_pfad(&self) -> PathBuf {
        self.pfad.with_extension(format!("{}.revoked", self.port))
    }

    fn ordner_sichern(&self) -> Result<(), String> {
        let ordner = self.pfad.parent().ok_or("Session directory missing")?;
        File::open(ordner)
            .and_then(|datei| datei.sync_all())
            .map_err(|e| e.to_string())
    }

    fn datei_eintraege(&self) -> Result<Vec<Sitzung>, String> {
        let text = match std::fs::read_to_string(&self.pfad) {
            Ok(text) => text,
            Err(fehler) if fehler.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Vec::new());
            }
            Err(fehler) => return Err(fehler.to_string()),
        };
        serde_json::from_str::<Vec<Sitzung>>(&text).map_err(|fehler| fehler.to_string())
    }

    /// Pflegt die Datei, ohne die In-Memory-Liste zu veraendern: Abgelaufene
    /// Eintraege entfernen, die eigenen vier erhalten, andere Ports bewahren.
    fn pflegen_gesperrt(&self) -> Result<(), String> {
        let sperre = self.sperr_pfad();
        let datei = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&sperre)
            .map_err(|fehler| fehler.to_string())?;
        flock(&datei, FlockOperation::LockExclusive).map_err(|fehler| fehler.to_string())?;

        let mut alle = self.datei_eintraege().unwrap_or_default();
        let jetzt = jetzt_secs();
        for eintrag in &mut alle {
            let _ = eintrag.normalisiere_altbestand(jetzt);
        }
        alle.retain(|eintrag| eintrag.ist_aktiv(jetzt, self.idle_timeout_secs));
        alle.retain(|eintrag| eintrag.port != self.port);
        if let Ok(liste) = self.innere.lock() {
            alle.extend(
                liste
                    .iter()
                    .filter(|eintrag| eintrag.ist_aktiv(jetzt, self.idle_timeout_secs))
                    .cloned(),
            );
        }
        alle.sort_by_key(|eintrag| (eintrag.port, eintrag.ablauf));
        self.schreibe_atomar(&alle)?;
        self.ordner_sichern()?;
        match std::fs::remove_file(self.widerruf_pfad()) {
            Ok(()) => self.ordner_sichern(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn sperr_pfad(&self) -> PathBuf {
        let mut wert = self.pfad.as_os_str().to_owned();
        wert.push(".lock");
        PathBuf::from(wert)
    }

    fn schreibe_atomar(&self, eintraege: &[Sitzung]) -> Result<(), String> {
        let text = serde_json::to_string(eintraege).map_err(|fehler| fehler.to_string())?;
        kalnor_security::fs_atomic::atomic_write(&self.pfad, text.as_bytes())
            .map_err(|fehler| fehler.to_string())
    }
}

fn jetzt_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|dauer| dauer.as_secs())
        .unwrap_or(0)
}

fn sha256_hex(bytes: &[u8]) -> String {
    kalnor_security::crypto::sha256_hex(bytes)
}

/// Cache für `aenderungen_offen`: je Arbeitskopie mit `mtime`-Fingerabdruck
/// auf `meta.json` und `oben/` (5 s bei aktivem Lauf, 60 s bei beendetem Lauf);
/// nach Uebernehmen/Verwerfen sofort verwerfen.
#[derive(Clone, Default)]
pub(super) struct AenderungenCache {
    innere: Arc<Mutex<HashMap<String, AenderungenCacheEintrag>>>,
}

struct AenderungenCacheEintrag {
    wert: usize,
    zeit: Instant,
    meta_mtime: Option<SystemTime>,
    oben_mtime: Option<SystemTime>,
}

impl AenderungenCache {
    pub(super) fn lesen(
        &self,
        schluessel: &str,
        lauf_aktiv: bool,
        meta_mtime: Option<SystemTime>,
        oben_mtime: Option<SystemTime>,
    ) -> Option<usize> {
        let Ok(liste) = self.innere.lock() else {
            return None;
        };
        let eintrag = liste.get(schluessel)?;
        let ttl = if lauf_aktiv {
            Duration::from_secs(5)
        } else {
            Duration::from_secs(60)
        };
        if eintrag.zeit.elapsed() > ttl
            || eintrag.meta_mtime != meta_mtime
            || eintrag.oben_mtime != oben_mtime
        {
            return None;
        }
        Some(eintrag.wert)
    }

    pub(super) fn setzen(
        &self,
        schluessel: &str,
        wert: usize,
        meta_mtime: Option<SystemTime>,
        oben_mtime: Option<SystemTime>,
    ) {
        if let Ok(mut liste) = self.innere.lock() {
            liste.insert(
                schluessel.to_owned(),
                AenderungenCacheEintrag {
                    wert,
                    zeit: Instant::now(),
                    meta_mtime,
                    oben_mtime,
                },
            );
        }
    }

    fn verwerfen(&self, schluessel: &str) {
        if let Ok(mut liste) = self.innere.lock() {
            liste.remove(schluessel);
        }
    }
}

/// In-Memory-Cache fuer abgeleitete Lauf-Zusammenfassungen.
/// Schluessel je `run_id`: `(zustand, revision, max_seq)` aus dem append-only Ledger.
#[derive(Clone, Default)]
pub(super) struct LaufCache {
    innere: Arc<Mutex<HashMap<String, Arc<LaufCacheEintrag>>>>,
    refresh_sperre: Arc<Mutex<()>>,
}

pub(super) struct LaufCacheEintrag {
    pub(super) zustand: String,
    pub(super) revision: u64,
    pub(super) max_seq: Option<u64>,
    pub(super) started_at: Option<String>,
    pub(super) last_event_at: String,
    pub(super) updated_at: String,
    pub(super) duration_ms: Option<i64>,
    pub(super) has_run_started: bool,
    pub(super) ist_kette: bool,
    pub(super) raw_parent_run_id: Option<String>,
    pub(super) backend: String,
    pub(super) model: Wert<String>,
    pub(super) cwd: Wert<String>,
    pub(super) session_id: Option<String>,
    pub(super) arbeitskopie_schluessel: Option<String>,
    pub(super) tokens_total: Value,
    pub(super) tokens: Value,
    pub(super) cost_computed: Value,
    pub(super) cost_reported: Value,
    pub(super) last_answer: Option<String>,
    pub(super) title: Option<String>,
    pub(super) access: Value,
    pub(super) activity: Value,
    pub(super) result_files_eigen: usize,
    pub(super) hat_beruehrte_kandidaten: bool,
    pub(super) offene_freigabe_detail: Option<String>,
    pub(super) fehler_detail: Option<String>,
}

fn lauf_cache_eintrag_bauen(
    zustand: &AppState,
    lauf: &LaufZustand,
    max_seq: Option<u64>,
    ereignisse: &[Ereignis],
) -> Result<LaufCacheEintrag, String> {
    let gestartet = lauf_start(ereignisse);
    let (backend, model, cwd) = lauf_meta(ereignisse);
    let started_at = ereignisse.first().map(|e| e.ts.clone());
    let last_event_at = ereignisse
        .last()
        .map_or("unknown", |e| e.ts.as_str())
        .to_owned();
    let updated_at = ereignisse
        .last()
        .or_else(|| ereignisse.first())
        .map(|e| e.ts.clone())
        .unwrap_or_default();
    let duration_ms = dauer_ms(ereignisse, &lauf.zustand);
    let projektion = projiziere(
        ereignisse,
        Quelle::Live,
        billing_modus(ereignisse),
        &zustand.preise,
        &BillingEingaben::default(),
    );
    let bericht = projektion.bericht();
    let lauf_aktiv = matches!(
        lauf.zustand.as_str(),
        "queued" | "running" | "waiting_input" | "waiting_plan_approval"
    );
    let result_files_eigen = match &cwd {
        Wert::Bekannt(cwd) => crate::ergebnisse::beruehrte_dateien(ereignisse, Path::new(cwd)),
        Wert::Unbekannt => 0,
    };
    let hat_beruehrte_kandidaten = ereignisse
        .iter()
        .any(|e| matches!(e.payload, Payload::ToolCall(_) | Payload::ChangesApplied(_)));
    let offene_freigabe_detail = if lauf.zustand == "waiting_input" {
        Some(inbox::offene_freigabe_detail(ereignisse))
    } else {
        None
    };
    let fehler_detail = if lauf.zustand == "failed" {
        Some(inbox::fehler_detail(ereignisse))
    } else {
        None
    };
    Ok(LaufCacheEintrag {
        zustand: lauf.zustand.clone(),
        revision: lauf.revision,
        max_seq,
        started_at,
        last_event_at,
        updated_at,
        duration_ms,
        has_run_started: gestartet.is_some(),
        ist_kette: crate::kette::anzeige::ist_kette(ereignisse),
        raw_parent_run_id: vorgaenger_id(ereignisse),
        backend,
        model,
        cwd,
        session_id: gestartet.and_then(|s| s.session_id.bekannt()).cloned(),
        arbeitskopie_schluessel: gestartet
            .and_then(|s| s.arbeitskopie_schluessel())
            .map(str::to_owned),
        tokens_total: token_gesamt(&bericht.tokens),
        tokens: token_kennzahlen(ereignisse, &bericht.tokens)?,
        cost_computed: json!(bericht.kosten.computed),
        cost_reported: json!(bericht.kosten.reported),
        last_answer: letzter_assistent_text(ereignisse).map(|text| kuerzen_zeichen(&text, 200)),
        title: auftrags_titel(ereignisse),
        access: auftrags_zugriff(ereignisse),
        activity: aktivitaets_kurzstand(ereignisse, lauf_aktiv),
        result_files_eigen,
        hat_beruehrte_kandidaten,
        offene_freigabe_detail,
        fehler_detail,
    })
}

/// Aktualisiert den `LaufCache` delta-basiert nur fuer neue/geaenderte Laeufe.
/// Serialisiert parallele Kaltstarts (z.B. `/api/runs` + `/api/inbox`) ueber `refresh_sperre`.
pub(super) fn lauf_cache_aktualisieren(
    zustand: &AppState,
    ledger: &SqliteLedger,
    zustaende: &[LaufZustand],
) -> Result<HashMap<String, Arc<LaufCacheEintrag>>, String> {
    let _refresh_guard = zustand
        .lauf_cache
        .refresh_sperre
        .lock()
        .map_err(|_| "Run cache lock poisoned".to_owned())?;
    let max_seqs = ledger
        .lauf_max_seqs()
        .map_err(|fehler| fehler.to_string())?;

    let mut fehlend: Vec<(&LaufZustand, Option<u64>)> = Vec::new();
    let mut snapshot: HashMap<String, Arc<LaufCacheEintrag>> =
        HashMap::with_capacity(zustaende.len());
    {
        let cache = zustand
            .lauf_cache
            .innere
            .lock()
            .map_err(|_| "Run cache poisoned".to_owned())?;
        for lauf in zustaende {
            let id = lauf.run_id.as_str();
            let max_seq = max_seqs.get(id).copied();
            if let Some(alt) = cache.get(id)
                && alt.zustand == lauf.zustand
                && alt.revision == lauf.revision
                && alt.max_seq == max_seq
            {
                snapshot.insert(id.to_owned(), Arc::clone(alt));
            } else {
                fehlend.push((lauf, max_seq));
            }
        }
    }

    for (lauf, max_seq) in fehlend {
        let ereignisse = ledger
            .ereignisse(&lauf.run_id)
            .map_err(|fehler| fehler.to_string())?;
        let eintrag = Arc::new(lauf_cache_eintrag_bauen(
            zustand,
            lauf,
            max_seq,
            &ereignisse,
        )?);
        snapshot.insert(lauf.run_id.as_str().to_owned(), eintrag);
    }

    if let Ok(mut cache) = zustand.lauf_cache.innere.lock() {
        *cache = snapshot.clone();
    }
    Ok(snapshot)
}

/// In-Memory-Index fuer Ketten, Vorgaenger und Arbeitskopien ueber alle Laeufe in O(N).
pub(super) struct KettenIndex<'a> {
    cache: &'a HashMap<String, Arc<LaufCacheEintrag>>,
    kinder_nach_eltern: HashMap<&'a str, Vec<(&'a str, &'a str)>>,
}

impl<'a> KettenIndex<'a> {
    pub(super) fn neu(
        zustaende: &'a [LaufZustand],
        cache: &'a HashMap<String, Arc<LaufCacheEintrag>>,
    ) -> Self {
        let mut kinder_nach_eltern: HashMap<&'a str, Vec<(&'a str, &'a str)>> = HashMap::new();
        for lauf in zustaende {
            let id = lauf.run_id.as_str();
            let Some(e) = cache.get(id) else {
                continue;
            };
            if let Some(eltern) = e.raw_parent_run_id.as_deref()
                && !cache.get(eltern).is_some_and(|p| p.ist_kette)
            {
                let ts = e.started_at.as_deref().unwrap_or("");
                kinder_nach_eltern.entry(eltern).or_default().push((ts, id));
            }
        }
        Self {
            cache,
            kinder_nach_eltern,
        }
    }

    pub(super) fn ist_kette(&self, id: &str) -> bool {
        self.cache.get(id).is_some_and(|e| e.ist_kette)
    }

    pub(super) fn folge_vorgaenger(&self, id: &str) -> Option<&'a str> {
        self.cache
            .get(id)?
            .raw_parent_run_id
            .as_deref()
            .filter(|eltern| !self.ist_kette(eltern))
    }

    pub(super) fn ketten_eltern(&self, id: &str) -> Option<&'a str> {
        self.cache
            .get(id)?
            .raw_parent_run_id
            .as_deref()
            .filter(|eltern| self.ist_kette(eltern))
    }

    pub(super) fn vorfahren(&self, id: &str) -> Vec<String> {
        let mut ids = vec![id.to_owned()];
        let mut aktuell = id;
        while let Some(vorgaenger) = self.folge_vorgaenger(aktuell) {
            if RunId::parse(vorgaenger).is_err()
                || ids.iter().any(|bekannt| bekannt == vorgaenger)
                || !self.cache.contains_key(vorgaenger)
            {
                break;
            }
            ids.push(vorgaenger.to_owned());
            aktuell = vorgaenger;
        }
        ids.reverse();
        ids
    }

    pub(super) fn kette_ids(&self, id: &str) -> Vec<String> {
        let mut ids = self.vorfahren(id);
        while let Some((_, kind)) = ids
            .last()
            .and_then(|aktuell| self.kinder_nach_eltern.get(aktuell.as_str()))
            .and_then(|kinder| {
                kinder
                    .iter()
                    .filter(|(_, kind)| !ids.iter().any(|bekannt| bekannt == *kind))
                    .max_by_key(|(ts, kind)| (*ts, *kind))
            })
        {
            ids.push((*kind).to_owned());
        }
        ids
    }

    pub(super) fn start_eintrag(&self, id: &str, kette: &[String]) -> Option<&'a LaufCacheEintrag> {
        let eigen = self.cache.get(id)?;
        if eigen.has_run_started {
            return Some(eigen);
        }
        let ende = kette.iter().position(|k| k == id).unwrap_or(kette.len());
        for kid in kette[..ende].iter().rev() {
            if let Some(e) = self.cache.get(kid.as_str())
                && e.has_run_started
            {
                return Some(e);
            }
        }
        Some(eigen)
    }

    pub(super) fn arbeitskopie_session(
        &self,
        zustand: &AppState,
        kette: &[String],
    ) -> Option<(String, PathBuf)> {
        let mut fallback: Option<(String, PathBuf)> = None;
        for lauf_str in kette.iter().rev() {
            let Some(e) = self.cache.get(lauf_str.as_str()) else {
                continue;
            };
            if !e.has_run_started {
                continue;
            }
            let Some(session) = e
                .arbeitskopie_schluessel
                .as_deref()
                .filter(|s| kalnor_workcopy::arbeitskopie_id_gueltig(s))
            else {
                continue;
            };
            let Some(cwd) = e.cwd.bekannt() else {
                continue;
            };
            let Ok(cwd) = aenderungen::gepruefte_cwd(cwd, zustand) else {
                continue;
            };
            if aenderungen::arbeitskopie_existiert_meta(&zustand.daten, session) {
                return Some((session.to_owned(), cwd));
            }
            if fallback.is_none() {
                fallback = Some((session.to_owned(), cwd));
            }
        }
        fallback
    }
}

/// Obergrenze für gleichzeitig laufende, ueber die Arbeitsflaeche gestartete Kinder.
#[derive(Clone)]
struct LaufendeKinder {
    innere: Arc<Mutex<Vec<u64>>>,
}

struct KinderPlatz {
    innere: Arc<Mutex<Vec<u64>>>,
    kennung: u64,
}

impl LaufendeKinder {
    fn neu() -> Self {
        Self {
            innere: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn belegen(&self) -> Result<KinderPlatz, ()> {
        static NAECHSTE_KENNUNG: AtomicU64 = AtomicU64::new(0);
        let kennung = NAECHSTE_KENNUNG.fetch_add(1, Ordering::Relaxed);
        let Ok(mut liste) = self.innere.lock() else {
            return Err(());
        };
        if liste.len() >= MAX_AKTIVE_KINDER {
            return Err(());
        }
        liste.push(kennung);
        Ok(KinderPlatz {
            innere: self.innere.clone(),
            kennung,
        })
    }
}

impl Drop for KinderPlatz {
    fn drop(&mut self) {
        if let Ok(mut liste) = self.innere.lock() {
            liste.retain(|kennung| *kennung != self.kennung);
        }
    }
}

/// Effektive Vorgaben des Vorgaengers (aus Ledger oder vorgereihtem Queue-Eintrag).
#[derive(Clone)]
struct FolgeVorgabe {
    backend: Backend,
    modell: Option<String>,
    effort: Option<String>,
    reasoning: Option<String>,
    service_tier: Option<String>,
    cwd: PathBuf,
    allgemein: bool,
    werkzeuge: werkzeuge::WerkzeugWahl,
    recherche_aktiv: bool,
    hat_sitzung: bool,
    sitzung_beschaedigt: bool,
    session_id: Option<String>,
    letzter_lauf_id: String,
    worktree: bool,
    local_only: bool,
    egress_proxy: bool,
}

impl FolgeVorgabe {
    fn aus_plan(run_id: &str, plan: &StartPlan) -> Self {
        Self {
            backend: plan.backend,
            modell: plan.modell.clone(),
            effort: plan.effort.clone(),
            reasoning: plan
                .reasoning
                .as_deref()
                .filter(|r| *r != "off")
                .map(str::to_owned),
            service_tier: plan.service_tier.clone(),
            cwd: plan.cwd.clone(),
            allgemein: allgemein::ist_allgemein(&plan.cwd),
            werkzeuge: plan.werkzeuge.clone(),
            recherche_aktiv: plan.werkzeuge.recherche,
            hat_sitzung: true,
            sitzung_beschaedigt: false,
            session_id: None,
            letzter_lauf_id: run_id.to_owned(),
            worktree: plan.worktree,
            local_only: plan.local_only,
            egress_proxy: plan.egress_proxy,
        }
    }
}

/// UI-Vorschau eines eingereihten Folgeauftrags.
#[derive(Clone, Serialize)]
struct WarteschlangenEintragAnsicht {
    id: u64,
    target_run_id: String,
    prompt_preview: String,
    backend: String,
    model: Option<String>,
    effort: Option<String>,
    access: String,
    notes_count: usize,
    attachments_count: usize,
}

struct WarteschlangenEintrag {
    id: u64,
    revision: u64,
    formular: FolgeFormular,
    ansicht: WarteschlangenEintragAnsicht,
    naechste_vorgabe: FolgeVorgabe,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WarteschlangenBearbeitung {
    prompt: String,
    revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WarteschlangenVerschiebung {
    anchor_id: u64,
    after: bool,
}

#[derive(Default)]
struct KettenQueueZustand {
    eintraege: VecDeque<WarteschlangenEintrag>,
    hinweis: Option<String>,
}

impl KettenQueueZustand {
    /// Eine Unterhaltung hat genau eine Queue, gebunden an den gerade
    /// bedienten Lauf. Ein Geschwisterzweig darf sie weder starten noch leeren.
    fn ziel(&self) -> Option<&str> {
        self.eintraege
            .front()
            .map(|e| e.ansicht.target_run_id.as_str())
    }

    fn ansichten(&self) -> Vec<WarteschlangenEintragAnsicht> {
        self.eintraege.iter().map(|e| e.ansicht.clone()).collect()
    }
}

/// Serverseitige Warteschlange je Unterhaltung (`chain_id` = Wurzel-Lauf-ID der Kette).
#[derive(Clone, Default)]
struct KettenWarteschlange {
    innere: Arc<tokio::sync::Mutex<HashMap<String, KettenQueueZustand>>>,
    naechste_id: Arc<AtomicU64>,
    ketten_sperren: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    laufende_vorgaben: Arc<Mutex<HashMap<String, FolgeVorgabe>>>,
    unterbrochen: Arc<Mutex<HashSet<String>>>,
}

impl KettenWarteschlange {
    /// Unter der Kettensperre nach erfolgreichem Auto- oder Sofortstart.
    async fn ziel_weitersetzen(&self, chain_id: &str, neue_id: &str, sofort: Option<u64>) {
        if let Some(q) = self.innere.lock().await.get_mut(chain_id) {
            if let Some(id) = sofort {
                q.eintraege.retain(|e| e.id != id);
            }
            for eintrag in &mut q.eintraege {
                neue_id.clone_into(&mut eintrag.ansicht.target_run_id);
            }
        }
    }

    fn neue_eintrag_id(&self) -> u64 {
        self.naechste_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn sperre_fuer(&self, chain_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut karte = self
            .ketten_sperren
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        karte
            .entry(chain_id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn vorgabe_setzen(&self, run_id: &str, vorgabe: FolgeVorgabe) {
        let mut karte = self
            .laufende_vorgaben
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        karte.insert(run_id.to_owned(), vorgabe);
    }

    fn vorgabe_nehmen(&self, run_id: &str) -> Option<FolgeVorgabe> {
        let mut karte = self
            .laufende_vorgaben
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        karte.remove(run_id)
    }

    fn vorgabe_lesen(&self, run_id: &str) -> Option<FolgeVorgabe> {
        let karte = self
            .laufende_vorgaben
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        karte.get(run_id).cloned()
    }

    fn als_unterbrochen_merken(&self, run_id: &str) {
        let mut menge = self
            .unterbrochen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        menge.insert(run_id.to_owned());
    }

    fn unterbrochen_verbrauchen(&self, run_id: &str) -> bool {
        let mut menge = self
            .unterbrochen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        menge.remove(run_id)
    }
}

/// Drosselt Audit-Zeilen für 401/421-Abweisungen auf hoechstens 60 je Minute.
#[derive(Clone, Default)]
struct AbweisungsDrossel {
    innere: Arc<Mutex<BTreeMap<u16, DrosselFenster>>>,
}

struct DrosselFenster {
    start: Instant,
    geschrieben: u64,
    unterdrueckt: u64,
}

impl AbweisungsDrossel {
    /// Registriert eine Abweisung. Liefert `(fluss, schreibe)`: eine eventuell
    /// zu schreibende Sammelzeile des abgelaufenen Fensters und ob die aktuelle
    /// Zeile ins Audit darf.
    fn registriere(&self, status: u16) -> (Option<u64>, bool) {
        let Ok(mut karte) = self.innere.lock() else {
            return (None, true);
        };
        let jetzt = Instant::now();
        let fenster = karte.entry(status).or_insert(DrosselFenster {
            start: jetzt,
            geschrieben: 0,
            unterdrueckt: 0,
        });
        let mut fluss = None;
        if jetzt.duration_since(fenster.start) >= ABWEISUNGS_FENSTER {
            if fenster.unterdrueckt > 0 {
                fluss = Some(fenster.unterdrueckt);
            }
            fenster.start = jetzt;
            fenster.geschrieben = 0;
            fenster.unterdrueckt = 0;
        }
        let schreibe = fenster.geschrieben < MAX_ABWEISUNGEN_PRO_FENSTER;
        if schreibe {
            fenster.geschrieben += 1;
        } else {
            fenster.unterdrueckt += 1;
        }
        (fluss, schreibe)
    }
}

fn standard_true() -> bool {
    true
}

/// Formular-JSON von `POST /api/runs`.
/// Eingabe fuer einen zusaetzlichen, nur lesend eingebundenen Ordner.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct LeseOrdnerEingabe {
    path: String,
    #[serde(default)]
    recursive: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartFormular {
    /// Optional, wenn ein zugeordnetes Projekt ein `default_backend` besitzt.
    #[serde(default)]
    backend: Option<String>,
    /// Optionale Projekt-ID aus `projects.v1.json` fuer Kontext und Standardwerte.
    #[serde(default)]
    project_id: Option<String>,
    /// Fehlt oder `null`: Gespraech ohne Projekt, nur mit Zugriff `none`.
    #[serde(default)]
    cwd: Option<String>,
    prompt: String,
    #[serde(default)]
    #[serde(rename = "model")]
    modell: Option<String>,
    #[serde(default)]
    #[serde(rename = "access")]
    zugriff: Option<String>,
    #[serde(default)]
    timeout_s: Option<u64>,
    /// Nur Backend local: Reasoning-Stufe low, medium oder high (Alias fuer `effort`).
    #[serde(default)]
    reasoning: Option<String>,
    /// Effort low, medium, high, xhigh oder max; je Backend nur ein Teil (siehe `effort`).
    #[serde(default)]
    effort: Option<String>,
    /// Optionaler Agent (nur `agy`).
    #[serde(default)]
    agent: Option<String>,
    /// Service-Tier / Tempo (`fast` fuer `claude` und `codex`, `flex` nur fuer `codex`).
    #[serde(default)]
    service_tier: Option<String>,
    /// Ausweichmodell bei Ueberlast (nur `claude`).
    #[serde(default)]
    fallback_model: Option<String>,
    /// Einzellauf-Budget in USD als positive Dezimalzahl (nur `claude`).
    #[serde(default)]
    max_budget_usd: Option<String>,
    /// Nur deepseek, kimi, local: MCP-Server aus dem Katalog.
    #[serde(default)]
    mcp: Vec<String>,
    /// Server, deren schreibende Werkzeuge mit Freigabe je Aufruf erlaubt sind.
    #[serde(default)]
    mcp_write: Vec<String>,
    /// Server ohne Einstufung trotzdem zulassen.
    #[serde(default)]
    allow_risk: bool,
    /// `all`, `none` oder Liste von Skill-Namen (Standard: all).
    #[serde(default)]
    skills: Option<werkzeuge::SkillsFeld>,
    /// Kennungen hochgeladener Anhaenge (`POST /api/attachments`); gelten nur fuer diesen Auftrag.
    #[serde(default)]
    attachments: Vec<String>,
    /// Bestaetigung, dass die Anhaenge an einen externen Anbieter (Klasse external) gehen.
    #[serde(default)]
    attachments_external_ok: bool,
    /// Ausgewaehlte Wissensnotizen (werden dem Auftrag ohne Frontmatter angehaengt).
    #[serde(default)]
    notes: Vec<String>,
    /// Zurueckgehaltene Wissensnotizen (nur verifizierte Metadaten im Header, nie im Prompt-Text).
    #[serde(default)]
    withheld_notes: Vec<String>,
    /// Recherche im eigenen Browser (nur Gespraech ohne Projekt, nur wenn eingeschaltet).
    #[serde(default)]
    research_browser: bool,
    /// Zustimmung zum Auftrag: der Lauf darf diese Desktop-App n Minuten bedienen.
    #[serde(default)]
    desktop_session: Option<werkzeuge::DesktopFormular>,
    /// Zielgebundene Sitzungsfreigabe fuer einen MCP-Server (Host, IP, Node, VM, Device).
    #[serde(default)]
    target_session: Option<werkzeuge::ZielFormular>,
    /// Git-Repositories bei write/exec als eigenen Git-Worktree isolieren.
    #[serde(default)]
    worktree: bool,
    /// Optionaler Branch-Name fuer den Git-Worktree.
    #[serde(default)]
    worktree_branch: Option<String>,
    /// Serverseitiges Schloss „Nur lokal sperren“ (nur mit lokalem Backend zulaessig).
    #[serde(default)]
    local_only: bool,
    /// Optional referenced conversation run IDs attached via Drag & Drop as context.
    #[serde(default)]
    ref_conversations: Vec<String>,
    /// Automatically include matching notes from the configured knowledge base (default: true).
    #[serde(default = "standard_true")]
    auto_knowledge: bool,
    /// Additional read-only folders mounted into the run sandbox.
    #[serde(default)]
    read_dirs: Vec<LeseOrdnerEingabe>,
    /// Enforce sandboxed egress allowlist proxy (`--egress-proxy`, CLI backends only).
    #[serde(default)]
    egress_proxy: bool,
}

/// Formular-JSON von `POST /api/runs/{id}/follow-up`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct FolgeFormular {
    prompt: String,
    #[serde(default)]
    backend: Option<String>,
    #[serde(default)]
    #[serde(rename = "model")]
    modell: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    service_tier: Option<String>,
    #[serde(default)]
    fallback_model: Option<String>,
    #[serde(default)]
    max_budget_usd: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    #[serde(rename = "access")]
    zugriff: Option<String>,
    #[serde(default)]
    timeout_s: Option<u64>,
    #[serde(default)]
    attachments: Vec<String>,
    #[serde(default)]
    attachments_external_ok: bool,
    #[serde(default)]
    notes: Vec<String>,
    #[serde(default)]
    withheld_notes: Vec<String>,
    /// Fehlt: Recherche des Vorlaufs erben; `false`: aus. `true` nur, wenn der Vorlauf sie hatte.
    #[serde(default)]
    research_browser: Option<bool>,
    #[serde(default)]
    enqueue: bool,
    #[serde(default)]
    interrupt: bool,
    #[serde(default)]
    worktree: Option<bool>,
    #[serde(default)]
    compact: bool,
    /// Bei Wechsel Lokal -> Online: ohne bisherigen Gespraechskontext senden (frische Sitzung).
    #[serde(default)]
    skip_context: bool,
    /// Optional referenced conversation run IDs attached via Drag & Drop as context.
    #[serde(default)]
    ref_conversations: Vec<String>,
    /// Automatically include matching notes from the configured knowledge base (default: true).
    #[serde(default = "standard_true")]
    auto_knowledge: bool,
    /// Additional read-only folders mounted into the run sandbox.
    #[serde(default)]
    read_dirs: Vec<LeseOrdnerEingabe>,
    /// Override sandboxed egress allowlist proxy (`--egress-proxy`, CLI backends only).
    #[serde(default)]
    egress_proxy: Option<bool>,
}

/// Formular-JSON von `POST /api/runs/{id}/fork`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ForkFormular {
    prompt: String,
    #[serde(default)]
    backend: Option<String>,
    #[serde(default)]
    #[serde(rename = "model")]
    modell: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    service_tier: Option<String>,
    #[serde(default)]
    fallback_model: Option<String>,
    #[serde(default)]
    max_budget_usd: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    #[serde(rename = "access")]
    zugriff: Option<String>,
    #[serde(default)]
    timeout_s: Option<u64>,
    /// `true`: neuer Zweig ab `{id}` selbst; `false` (Standard): ab dem Vorgaenger von `{id}`.
    #[serde(default)]
    from_here: bool,
    #[serde(default)]
    attachments: Vec<String>,
    #[serde(default)]
    attachments_external_ok: bool,
    #[serde(default)]
    notes: Vec<String>,
    #[serde(default)]
    withheld_notes: Vec<String>,
    #[serde(default)]
    research_browser: Option<bool>,
    #[serde(default)]
    worktree: Option<bool>,
    #[serde(default)]
    ref_conversations: Vec<String>,
    /// Automatically include matching notes from the configured knowledge base (default: true).
    #[serde(default = "standard_true")]
    auto_knowledge: bool,
    /// Additional read-only folders mounted into the run sandbox.
    #[serde(default)]
    read_dirs: Vec<LeseOrdnerEingabe>,
    /// Override sandboxed egress allowlist proxy (`--egress-proxy`, CLI backends only).
    #[serde(default)]
    egress_proxy: Option<bool>,
}

impl ForkFormular {
    fn als_folge_formular(&self) -> FolgeFormular {
        FolgeFormular {
            prompt: self.prompt.clone(),
            backend: self.backend.clone(),
            modell: self.modell.clone(),
            effort: self.effort.clone(),
            agent: self.agent.clone(),
            service_tier: self.service_tier.clone(),
            fallback_model: self.fallback_model.clone(),
            max_budget_usd: self.max_budget_usd.clone(),
            reasoning: self.reasoning.clone(),
            zugriff: self.zugriff.clone(),
            timeout_s: self.timeout_s,
            attachments: self.attachments.clone(),
            attachments_external_ok: self.attachments_external_ok,
            notes: self.notes.clone(),
            withheld_notes: self.withheld_notes.clone(),
            research_browser: self.research_browser,
            enqueue: false,
            interrupt: false,
            worktree: self.worktree,
            compact: false,
            skip_context: false,
            ref_conversations: self.ref_conversations.clone(),
            auto_knowledge: self.auto_knowledge,
            read_dirs: self.read_dirs.clone(),
            egress_proxy: self.egress_proxy,
        }
    }
}

/// Startmodus fuer `folge_plan_aus_vorgabe`: normaler Folgeauftrag oder Verzweigung (`/fork`).
enum FolgeModus {
    Folge,
    Fork {
        eltern: Option<String>,
        vorfahren: Vec<String>,
    },
}

/// Gemeinsamer Startplan für `start_lauf` und `folge`.
struct StartPlan {
    backend: Backend,
    klasse: &'static str,
    cwd: PathBuf,
    modell: Option<String>,
    zugriff: String,
    timeout_s: Option<u64>,
    resume: Option<String>,
    folgt_auf: Option<String>,
    unterhaltung_fortsetzen: bool,
    prompt: String,
    zugriff_im_audit: Option<String>,
    reasoning: Option<String>,
    effort: Option<String>,
    agent: Option<String>,
    service_tier: Option<String>,
    fallback_model: Option<String>,
    max_budget_usd: Option<String>,
    werkzeuge: werkzeuge::WerkzeugWahl,
    /// Der Prompt geht per stdin (`run --prompt-stdin`) statt als Argument (Anhaenge).
    prompt_stdin: bool,
    /// Verbrauchte Anhaenge; nach dem Start des Laufs geloescht.
    anhaenge: Vec<String>,
    /// Kennungen der Bildanhaenge (werden als `--image-attachment` weitergereicht).
    bild_kennungen: Vec<String>,
    /// Git-Worktree-Modus (`--worktree`).
    worktree: bool,
    /// Optionaler Branch-Name (`--worktree-branch`).
    worktree_branch: Option<String>,
    /// Serverseitiges Schloss `local_only` fuer die neu entstehende Gespraechswurzel.
    local_only: bool,
    /// Validierte, nur lesend eingebundene Zusatzordner (`--read-dir` / `--read-dir-recursive`).
    lese_ordner: Vec<crate::huelle::LeseOrdner>,
    /// Sandboxed egress allowlist proxy (`--egress-proxy`, CLI backends only).
    egress_proxy: bool,
}

/// Audit-Kontext eines Laufs; wird an den Kindbetreuer uebergeben.
struct StartKontext {
    backend: String,
    klasse: String,
    cwd: PathBuf,
    zugriff: Option<String>,
    vorgaenger: Option<String>,
}

/// Loescht die Token-Datei beim Verlassen der Serverfunktion.
struct TokenDatei {
    pfad: PathBuf,
}

impl TokenDatei {
    fn neu(pfad: PathBuf) -> Self {
        Self { pfad }
    }
}

impl Drop for TokenDatei {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.pfad);
    }
}

/// Loescht die Port-Datei beim Verlassen nur, wenn sie noch zum eigenen Port gehoert.
struct PortDatei {
    pfad: PathBuf,
    port: u16,
}

impl PortDatei {
    fn neu(pfad: PathBuf, port: u16) -> Self {
        Self { pfad, port }
    }
}

impl Drop for PortDatei {
    fn drop(&mut self) {
        let aktuell = std::fs::read_to_string(&self.pfad)
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok());
        if aktuell == Some(self.port) {
            let _ = std::fs::remove_file(&self.pfad);
        }
    }
}

/// Entfernt die Sitzungs-Sperrdatei beim Verlassen der Serverfunktion.
struct SitzungsSperre {
    pfad: PathBuf,
}

impl SitzungsSperre {
    fn neu(pfad: PathBuf) -> Self {
        Self { pfad }
    }
}

impl Drop for SitzungsSperre {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.pfad);
    }
}

/// Startet `kalnor web` in einem eigenen Tokio-Laufzeitkontext.
///
/// # Errors
/// Gibt [`WebFehler`] zurueck, wenn die Laufzeit nicht erstellt werden kann
/// oder der Web-Server beim Start bzw. Betrieb fehlschlaegt.
pub fn web(args: WebArgs) -> Result<i32, WebFehler> {
    crate::einstellungen::schreiber::herkunft_web();
    let laufzeit = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|fehler| WebFehler::Sonstiges(fehler.to_string()))?;
    laufzeit.block_on(web_async(args))
}

fn sitzungs_cookie(port: u16, sitzung: &str, max_age_secs: u64) -> String {
    format!(
        "kalnor_session_{port}={sitzung}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age_secs}"
    )
}

#[derive(Serialize, Deserialize)]
struct TokenEintrag {
    token: String,
    #[serde(rename = "expires_at")]
    ablauf: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenPruefung {
    Gueltig,
    Abgelaufen,
    Ungueltig,
}

fn schreibe_token_datei_mit_ablauf(pfad: &Path, token: &str, ablauf: u64) -> std::io::Result<()> {
    let eintrag = TokenEintrag {
        token: token.to_owned(),
        ablauf,
    };
    let daten = serde_json::to_vec(&eintrag).map_err(std::io::Error::other)?;
    let _ = std::fs::remove_file(pfad);
    // Einmalige Datei ohne Symlink-Folge: O_EXCL via create_new, Rechte 0600.
    let mut datei = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(pfad)?;
    datei.write_all(&daten)?;
    setze_datei_rechte(pfad);
    Ok(())
}

fn schreibe_token_datei(pfad: &Path, token: &str) -> std::io::Result<()> {
    schreibe_token_datei_mit_ablauf(
        pfad,
        token,
        jetzt_secs().saturating_add(TOKEN_DAUER.as_secs()),
    )
}

fn pruefe_token_inhalt(inhalt: &[u8], kandidat: &str, jetzt: u64) -> TokenPruefung {
    let Ok(eintrag) = serde_json::from_slice::<TokenEintrag>(inhalt) else {
        return TokenPruefung::Ungueltig;
    };
    if eintrag.token.is_empty() {
        return TokenPruefung::Ungueltig;
    }
    if eintrag.ablauf <= jetzt {
        return TokenPruefung::Abgelaufen;
    }
    if kalnor_security::crypto::constant_time_eq(eintrag.token.as_bytes(), kandidat.as_bytes()) {
        TokenPruefung::Gueltig
    } else {
        TokenPruefung::Ungueltig
    }
}

fn erzeuge_anmelde_url() -> Result<String, WebFehler> {
    let daten = match konfig::daten_verzeichnis() {
        Ok(daten) => daten,
        Err(fehler) if matches!(fehler, Fehler::Bedienung(_)) => {
            return Err(WebFehler::Bedienung(fehler.to_string()));
        }
        Err(fehler) => return Err(WebFehler::Sonstiges(fehler.to_string())),
    };
    let daten = if daten.exists() {
        std::fs::canonicalize(&daten)?
    } else {
        daten
    };
    let web_verzeichnis = daten.join("web");
    let port_pfad = web_verzeichnis.join("port");
    let port_text = std::fs::read_to_string(&port_pfad).map_err(|_| {
        WebFehler::Sonstiges(format!(
            "No `kalnor web` instance is running (port file missing: {})",
            port_pfad.display()
        ))
    })?;
    let port: u16 = port_text.trim().parse().map_err(|_| {
        WebFehler::Sonstiges(format!(
            "No `kalnor web` instance is running (invalid port file: {})",
            port_pfad.display()
        ))
    })?;

    std::fs::create_dir_all(&web_verzeichnis)?;
    setze_verzeichnis_rechte(&web_verzeichnis);

    let token = zufalls_hex(32)?;
    let token_pfad = web_verzeichnis.join("token");
    schreibe_token_datei(&token_pfad, &token)?;

    Ok(format!(
        "http://kalnor.localhost:{port}/login?token={token}"
    ))
}

/// Erzeugt für einen laufenden Server ein neues Einmal-Token.
///
/// # Errors
/// Gibt [`WebFehler`] zurueck, wenn kein laufender Web-Server gefunden wird
/// oder die Token-Datei nicht geschrieben werden kann.
pub fn web_anmeldung() -> Result<i32, WebFehler> {
    let url = erzeuge_anmelde_url()?;
    println!("{url}");
    Ok(0)
}

fn bin_im_path(name: &str) -> bool {
    let Some(pfad_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&pfad_var).any(|dir| {
        let kandidat = dir.join(name);
        std::fs::metadata(&kandidat)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
            .unwrap_or(false)
    })
}

fn waehle_browser_befehl<F: Fn(&str) -> bool>(
    als_app: bool,
    url: &str,
    vorhanden: F,
) -> (&'static str, Vec<String>) {
    if als_app {
        for bin in [
            "chromium",
            "google-chrome",
            "google-chrome-stable",
            "brave",
            "vivaldi",
            "microsoft-edge",
        ] {
            if vorhanden(bin) {
                return (bin, vec![format!("--app={url}")]);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        ("open", vec![url.to_owned()])
    }
    #[cfg(not(target_os = "macos"))]
    {
        ("xdg-open", vec![url.to_owned()])
    }
}

fn ist_ausfuehrbare_datei(pfad: &Path) -> bool {
    std::fs::metadata(pfad)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

fn waehle_neuestes_electron(eintraege: &[PathBuf]) -> Option<PathBuf> {
    eintraege
        .iter()
        .filter_map(|dir| {
            let name = dir.file_name()?.to_str()?;
            let suffix = name.strip_prefix("electron")?;
            let version: u32 = if suffix.is_empty() {
                0
            } else {
                suffix.parse().ok()?
            };
            let bin = dir.join("electron");
            ist_ausfuehrbare_datei(&bin).then_some((version, bin))
        })
        .max_by_key(|(version, _)| *version)
        .map(|(_, bin)| bin)
}

/// Paket-Builds binden die abhaengige Systemlaufzeit. Ohne Buildvorgabe
/// bleibt die Erkennung fuer lokale Entwicklungsinstallationen aktiv.
const PAKET_ELECTRON: Option<&str> = option_env!("KALNOR_PAKET_ELECTRON");

fn finde_electron_binary() -> Option<PathBuf> {
    if let Some(pfad) = std::env::var_os("KALNOR_ELECTRON") {
        let kandidat = PathBuf::from(pfad);
        if ist_ausfuehrbare_datei(&kandidat) {
            return Some(kandidat);
        }
    }
    if let Some(pfad) = PAKET_ELECTRON {
        let kandidat = PathBuf::from(pfad);
        return ist_ausfuehrbare_datei(&kandidat).then_some(kandidat);
    }
    if let Some(pfad_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&pfad_var) {
            let kandidat = dir.join("electron");
            if ist_ausfuehrbare_datei(&kandidat) {
                return Some(kandidat);
            }
        }
    }
    let Ok(eintraege) = std::fs::read_dir("/usr/lib") else {
        return None;
    };
    let verzeichnisse: Vec<PathBuf> = eintraege.filter_map(Result::ok).map(|e| e.path()).collect();
    waehle_neuestes_electron(&verzeichnisse)
}

/// Paketierte JavaScript-Ressourcen stammen aus demselben Prefix wie das
/// Binary. Nur ein expliziter Override darf auf eine fremde Shell verweisen.
fn finde_desktop_shell_pfad(exe: &Path, paket: bool, vorgabe: Option<PathBuf>) -> Option<PathBuf> {
    let mut kandidaten = Vec::new();
    kandidaten.extend(vorgabe);
    if let Some(exe_dir) = exe.parent() {
        if let Some(prefix) = exe_dir.parent() {
            kandidaten.push(prefix.join("share").join("kalnor").join("desktop-shell"));
        }
        if !paket {
            kandidaten.push(exe_dir.join("desktop-shell"));
        }
    }
    if !paket {
        kandidaten.push(PathBuf::from("desktop-shell"));
        kandidaten.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../desktop-shell"));
    }
    kandidaten
        .into_iter()
        .find(|dir| dir.join("main.js").is_file())
}

fn server_erreichbar(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
}

fn aktiver_web_port() -> Option<u16> {
    let daten = konfig::daten_verzeichnis_lesend().ok()?;
    let port_text = std::fs::read_to_string(daten.join("web").join("port")).ok()?;
    let port: u16 = port_text.trim().parse().ok()?;
    server_erreichbar(port).then_some(port)
}

fn stelle_web_server_fuer_open_sicher() -> Result<String, WebFehler> {
    if aktiver_web_port().is_some() {
        return erzeuge_anmelde_url();
    }
    let exe = aktuelles_programm().map_err(WebFehler::Sonstiges)?;
    let mut kind = std::process::Command::new(&exe)
        .arg("web")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|fehler| {
            WebFehler::Sonstiges(format!(
                "Local Kalnor web service could not be started: {fehler}"
            ))
        })?;
    let frist = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < frist {
        if let Ok(Some(status)) = kind.try_wait() {
            return Err(WebFehler::Sonstiges(format!(
                "Local Kalnor web service exited during startup ({status})."
            )));
        }
        if aktiver_web_port().is_some() {
            return erzeuge_anmelde_url();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(WebFehler::Sonstiges(
        "Local Kalnor web service could not be started.".to_owned(),
    ))
}

/// Erzeugt ein Einmal-Token und öffnet die Arbeitsfläche direkt im Browser oder in der Desktop-Shell.
///
/// # Errors
/// Gibt [`WebFehler`] zurueck, wenn der Webdienst nicht erreichbar/startbar ist
/// oder die Desktop-Shell bzw. der Browser nicht gestartet werden kann.
pub fn web_oeffnen(als_app: bool, als_desktop: bool) -> Result<i32, WebFehler> {
    let eff_app = if als_desktop {
        let exe = aktuelles_programm().map_err(WebFehler::Sonstiges)?;
        let vorgabe = std::env::var_os("KALNOR_DESKTOP_SHELL").map(PathBuf::from);
        if let (Some(electron), Some(shell_dir)) = (
            finde_electron_binary(),
            finde_desktop_shell_pfad(&exe, PAKET_ELECTRON.is_some(), vorgabe),
        ) {
            let mut cmd = std::process::Command::new(&electron);
            cmd.arg(&shell_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            cmd.env("KALNOR_BIN", exe);
            cmd.spawn().map_err(|fehler| {
                WebFehler::Sonstiges(format!(
                    "Desktop shell `{}` could not be started: {fehler}",
                    electron.display()
                ))
            })?;
            println!("Opening Kalnor Desktop …");
            return Ok(0);
        }
        eprintln!("Note: Electron/desktop-shell not found, opening in app browser (--app).");
        true
    } else {
        als_app
    };

    let url = stelle_web_server_fuer_open_sicher()?;
    let (prog, args) = waehle_browser_befehl(eff_app, &url, bin_im_path);
    std::process::Command::new(prog)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|fehler| {
            WebFehler::Sonstiges(format!("Browser `{prog}` could not be started: {fehler}"))
        })?;
    println!("Opening workspace …");
    Ok(0)
}

fn resolve_bind_and_hosts(args: &WebArgs) -> Result<(std::net::IpAddr, Vec<String>), WebFehler> {
    let mut allowed_hosts = Vec::new();
    for raw_host in &args.allow_host {
        let host = auth::validate_allow_host(raw_host)
            .map_err(|msg| WebFehler::Bedienung(msg.to_owned()))?;
        if !allowed_hosts.contains(&host) {
            allowed_hosts.push(host);
        }
    }
    let bind_ip = match args.bind.as_deref() {
        Some(raw) => auth::validate_bind_ip(raw, !allowed_hosts.is_empty())
            .map_err(|msg| WebFehler::Bedienung(msg.to_owned()))?,
        None => std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
    };
    if !bind_ip.is_loopback() && !bind_ip.is_unspecified() {
        let ip_str = bind_ip.to_string();
        if !allowed_hosts.contains(&ip_str) {
            allowed_hosts.push(ip_str);
        }
    }
    Ok((bind_ip, allowed_hosts))
}

async fn web_server_vorbereiten(
    args: &WebArgs,
) -> Result<
    (
        AppState,
        tokio::net::TcpListener,
        tokio::net::TcpListener,
        String,
        TokenDatei,
        PortDatei,
        SitzungsSperre,
    ),
    WebFehler,
> {
    let port = args.port.unwrap_or(STANDARD_PORT);
    let daten = match konfig::daten_verzeichnis() {
        Ok(daten) => daten,
        Err(fehler) if matches!(fehler, Fehler::Bedienung(_)) => {
            return Err(WebFehler::Bedienung(fehler.to_string()));
        }
        Err(fehler) => return Err(WebFehler::Sonstiges(fehler.to_string())),
    };

    std::fs::create_dir_all(&daten)?;
    let daten = std::fs::canonicalize(&daten)?;
    setze_verzeichnis_rechte(&daten);

    let web_verzeichnis = daten.join("web");
    std::fs::create_dir_all(&web_verzeichnis)?;
    setze_verzeichnis_rechte(&web_verzeichnis);

    let token = zufalls_hex(32)?;
    let token_pfad = web_verzeichnis.join("token");
    schreibe_token_datei(&token_pfad, &token)?;
    let token_guard = TokenDatei::neu(token_pfad.clone());

    let (bind_ip, allowed_hosts) = resolve_bind_and_hosts(args)?;

    let listener = tokio::net::TcpListener::bind((bind_ip, port)).await?;
    let tatsaechlicher_port = listener.local_addr()?.port();
    let port_pfad = web_verzeichnis.join("port");
    {
        let _ = std::fs::remove_file(&port_pfad);
        let mut datei = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&port_pfad)?;
        datei.write_all(tatsaechlicher_port.to_string().as_bytes())?;
    }
    setze_datei_rechte(&port_pfad);
    let port_guard = PortDatei::neu(port_pfad.clone(), tatsaechlicher_port);

    let vorschau_port_gewuenscht = match args.vorschau_port {
        Some(gewuenscht) => gewuenscht,
        None if port == 0 => 0,
        None => port
            .checked_add(1)
            .ok_or_else(|| WebFehler::Bedienung("Preview port out of range".to_owned()))?,
    };
    let vorschau_listener =
        tokio::net::TcpListener::bind(("127.0.0.1", vorschau_port_gewuenscht)).await?;
    let tatsaechlicher_vorschau_port = vorschau_listener.local_addr()?.port();

    let sitzungen_pfad = web_verzeichnis.join("sessions.json");
    let preise = konfig::preise_geladen()
        .map_err(|fehler| WebFehler::Sonstiges(format!("Preistabelle: {fehler}")))?;
    let idle_timeout_secs = auth::parse_idle_timeout_secs(
        std::env::var("KALNOR_WEB_IDLE_TIMEOUT_SECS")
            .ok()
            .as_deref(),
    );
    let zustand = AppState {
        token_pfad,
        anmeldungs_sperre: Arc::new(Mutex::new(())),
        login_throttle: Arc::new(Mutex::new(auth::LoginThrottle::default())),
        audit_sperre: Arc::new(Mutex::new(())),
        sitzungen: Sitzungen::neu_with_idle(sitzungen_pfad, tatsaechlicher_port, idle_timeout_secs),
        kinder: LaufendeKinder::neu(),
        abweisungs_drossel: AbweisungsDrossel::default(),
        port: tatsaechlicher_port,
        bind_ip: bind_ip.to_string(),
        allowed_hosts,
        vorschau_port: tatsaechlicher_vorschau_port,
        vorschauen: vorschau::Vorschauen::neu(),
        aenderungen_cache: AenderungenCache::default(),
        lauf_cache: LaufCache::default(),
        daten: daten.clone(),
        audit: web_verzeichnis.join("audit.jsonl"),
        preise,
        kontingente: Arc::new(crate::kontingente::Kontingente::neu(daten.clone())),
        extern_import: extern_import_starten(&daten),
        terminals: shell::Terminals::default(),
        warteschlange: KettenWarteschlange::default(),
    };

    // Live-Dateien beendeter oder verwaister Laeufe (Paket R23) wegraeumen.
    if let Ok(Some(ledger)) = ledger_lesen(&daten) {
        crate::befehle::live_aufraeumen(&daten, |run| ledger.zustand(run).ok().map(|z| z.zustand));
    }
    if let Err(detail) = zustand.sitzungen.laden() {
        audit_json(
            &zustand,
            json!({
                "ts": konfig::jetzt_ts(),
                "action": "sessions",
                "result": "failed",
                "detail": detail,
            }),
        );
    }
    let sitzungs_lock_guard = SitzungsSperre::neu(zustand.sitzungen.sperr_pfad());
    Ok((
        zustand,
        listener,
        vorschau_listener,
        token,
        token_guard,
        port_guard,
        sitzungs_lock_guard,
    ))
}

async fn web_async(args: WebArgs) -> Result<i32, WebFehler> {
    let (
        zustand,
        listener,
        vorschau_listener,
        token,
        _token_guard,
        _port_guard,
        _sitzungs_lock_guard,
    ) = web_server_vorbereiten(&args).await?;
    let tatsaechlicher_port = zustand.port;
    let token_pfad = zustand.token_pfad.clone();

    // Signal-Handler vor der Ausgabe der Adresse registrieren: Ein frueher
    // SIGTERM wuerde sonst den Prozess mit Standardverhalten beenden, und das
    // Token bliebe liegen.
    let signale = Signale::registrieren()?;

    println!("http://kalnor.localhost:{tatsaechlicher_port}/login?token={token}");

    // Beim Signal wird das Token sofort ungültig (Datei weg), danach hat das
    // sanfte Herunterfahren hoechstens SCHLUSS_FRIST; offene Keep-Alive-
    // Verbindungen der Seite halten den Server sonst beliebig lange. Beide
    // Listener (Haupt und Vorschau) beenden sich mit demselben Signal.
    let (signal_tx, signal_rx) = tokio::sync::watch::channel(false);
    let pfad_beim_signal = token_pfad;
    let signal_wart = async move {
        signale.warten().await;
        let _ = std::fs::remove_file(&pfad_beim_signal);
        let _ = signal_tx.send(true);
    };

    let haupt_herunterfahren = {
        let mut signal_rx = signal_rx.clone();
        async move {
            let _ = signal_rx.wait_for(|signal| *signal).await;
        }
    };
    let vorschau_herunterfahren = {
        let mut signal_rx = signal_rx.clone();
        async move {
            let _ = signal_rx.wait_for(|signal| *signal).await;
        }
    };

    let haupt_server =
        axum::serve(listener, router(zustand.clone())).with_graceful_shutdown(haupt_herunterfahren);
    let vorschau_server = axum::serve(vorschau_listener, vorschau::router(zustand.clone()))
        .with_graceful_shutdown(vorschau_herunterfahren);

    let frist = async move {
        let mut signal_rx = signal_rx;
        let _ = signal_rx.wait_for(|signal| *signal).await;
        tokio::time::sleep(SCHLUSS_FRIST).await;
    };

    tokio::spawn(signal_wart);

    tokio::select! {
        ergebnis = std::future::IntoFuture::into_future(haupt_server) => ergebnis?,
        ergebnis = std::future::IntoFuture::into_future(vorschau_server) => ergebnis?,
        () = frist => {}
    }

    Ok(0)
}

fn router_runs() -> Router<AppState> {
    router_run_core()
        .merge(router_run_artifacts())
        .route("/api/catalog", get(werkzeuge::katalog))
        .route(
            "/api/runs/{id}/approvals/{aid}",
            post(werkzeuge::freigabe_entscheiden),
        )
        .route(
            "/api/runs/{id}/preview",
            get(vorschau::liste).post(vorschau::starten),
        )
        .route("/api/runs/{id}/preview/close", post(vorschau::schliessen))
}

fn router_run_core() -> Router<AppState> {
    Router::new()
        .route("/api/runs", get(laeufe).post(start_lauf))
        .route("/api/inbox", get(inbox::lesen))
        .route("/api/search", get(suche::suchen))
        .route("/api/speech/status", get(sprache::status))
        .route(
            "/api/speech/transcribe",
            post(sprache::diktat).layer(DefaultBodyLimit::max(crate::sprache::MAX_WAV_BYTES)),
        )
        .route("/api/quotas", get(kontingente))
        .route("/api/runs/{id}", get(lauf_detail))
        .route("/api/runs/{id}/live", get(live::lauf_live))
        .route(
            "/api/runs/{id}/summary",
            get(btw::gespraech_zusammenfassung),
        )
        .route("/api/runs/{id}/context-doctor", get(context_doctor::lesen))
        .route(
            "/api/runs/{id}/btw",
            get(btw::btw_lesen)
                .post(btw::btw_fragen)
                .delete(btw::btw_leeren),
        )
        .route(
            "/api/runs/{id}/rubber-duck",
            get(btw::rubber_duck_lesen).post(btw::rubber_duck_starten),
        )
        .route("/api/runs/{id}/elicitations", get(elicitation::liste))
        .route(
            "/api/runs/{id}/elicitations/{eid}",
            post(elicitation::entscheiden),
        )
        .route("/api/runs/{id}/follow-up", post(folge))
        .route("/api/runs/{id}/fork", post(fork_lauf))
        .route("/api/chains/{chain_id}/queue", delete(warteschlange_leeren))
        .route(
            "/api/chains/{chain_id}/queue/{entry_id}",
            get(warteschlange_eintrag_lesen)
                .post(warteschlange_eintrag_bearbeiten)
                .delete(warteschlange_eintrag_entfernen),
        )
        .route(
            "/api/chains/{chain_id}/queue/{entry_id}/move",
            post(warteschlange_eintrag_verschieben),
        )
        .route(
            "/api/chains/{chain_id}/queue/{entry_id}/now",
            post(warteschlange_eintrag_sofort),
        )
        .route("/api/runs/{id}/cancel", post(abbrechen))
        .route("/api/runs/{id}/resolve", post(aufloesen))
}

fn router_run_artifacts() -> Router<AppState> {
    Router::new()
        .route(
            "/api/runs/{id}/desktop",
            get(werkzeuge::desktop_stand_lesen),
        )
        .route(
            "/api/runs/{id}/desktop/stop",
            post(werkzeuge::desktop_stoppen),
        )
        .route(
            "/api/runs/{id}/target-stop",
            post(werkzeuge::target_stoppen),
        )
        .route("/api/runs/{id}/changes", get(aenderungen::liste))
        .route("/api/runs/{id}/changes/diff", get(aenderungen::diff))
        .route(
            "/api/runs/{id}/changes/apply",
            post(aenderungen::uebernehmen),
        )
        .route(
            "/api/runs/{id}/changes/apply-branch",
            post(aenderungen::uebernehmen_branch),
        )
        .route(
            "/api/runs/{id}/changes/apply/undo",
            post(aenderungen::uebernehmen_rueckgaengig),
        )
        .route(
            "/api/runs/{id}/changes/discard",
            post(aenderungen::verwerfen),
        )
        .route(
            "/api/runs/{id}/changes/discard/undo",
            post(aenderungen::verwerfen_rueckgaengig),
        )
        .route("/api/runs/{id}/worktree/merge", post(worktree::mergen))
        .route("/api/runs/{id}/worktree/discard", post(worktree::verwerfen))
        .route("/api/runs/{id}/bilder/{n}", get(bilder::bild))
        .route(
            "/api/runs/{id}/input-images/{nr}",
            get(bilder::eingabe_bild),
        )
        .route("/api/attachments/{id}/file", get(anhaenge::datei))
        .route("/api/runs/{id}/results", get(ergebnisse::liste))
        .route("/api/runs/{id}/results/file", get(ergebnisse::datei))
        .route("/api/runs/{id}/results/zip", get(ergebnisse::zip))
        .route(
            "/api/runs/{id}/results/open-folder",
            post(ergebnisse::ordner_oeffnen),
        )
        .route("/api/runs/{id}/answer", get(ergebnisse::antwort))
        .route("/api/runs/{id}/export", get(ergebnisse::export))
        .route(
            "/api/runs/{id}/answer/blocks/{seq}/{index}",
            get(ergebnisse::codeblock),
        )
}

fn router_settings() -> Router<AppState> {
    Router::new()
        .route("/api/report", get(bericht))
        .route(
            "/api/usage/archive",
            get(archiv::liste)
                .post(archiv::importieren)
                .layer(DefaultBodyLimit::max(MAX_ARCHIV_BODY)),
        )
        .route(
            "/api/usage/archive/{machine}/remove",
            post(archiv::entfernen),
        )
        .route("/api/backends", get(backends))
        .route("/api/settings", get(einstellungen))
        .route(
            "/api/settings/appearance",
            get(appearance::lesen).post(appearance::setzen),
        )
        .route("/api/settings/themes", get(themes::list))
        .route("/api/settings/themes/import", post(themes::import))
        .route("/api/settings/themes/remove", post(themes::remove))
        .route("/api/settings/themes/restore", post(themes::restore))
        .route("/api/settings/themes/style.css", get(themes::stylesheet))
        .route("/api/settings/themes/{id}/export", get(themes::export))
        .route("/api/settings/hardware", get(einstellungen_hardware))
        .route(
            "/api/settings/research",
            get(werkzeuge::recherche_lesen).post(werkzeuge::recherche_setzen),
        )
        .route(
            "/api/settings/currency",
            get(waehrung::lesen).post(waehrung::setzen),
        )
        .route(
            "/api/settings/standards",
            get(standards::lesen).post(standards::setzen),
        )
        .route(
            "/api/settings/desktop",
            get(werkzeuge::desktop_lesen).post(werkzeuge::desktop_setzen),
        )
        .route(
            "/api/settings/desktop/apps",
            get(werkzeuge::desktop_apps_lesen),
        )
        .route(
            "/api/settings/desktop/installed",
            get(werkzeuge::desktop_installiert_lesen),
        )
        .route(
            "/api/settings/registry",
            get(registry::lesen).post(registry::setzen),
        )
        .route("/api/settings/workspace", get(konfig_ui::workspace_lesen))
        .route("/api/settings/sources", post(konfig_ui::sources_setzen))
        .route("/api/settings/knowledge/init", post(konfig_ui::wissen_init))
        .route(
            "/api/settings/secrets",
            get(konfig_ui::geheimnisse_lesen).post(konfig_ui::geheimnisse_setzen),
        )
        .route(
            "/api/settings/secrets/delete",
            post(konfig_ui::geheimnisse_loeschen),
        )
        .route(
            "/api/settings/mcps",
            get(konfig_ui::mcps_lesen).post(konfig_ui::mcps_setzen),
        )
        .route("/api/settings/bundles", get(konfig_ui::bundles_lesen))
        .merge(
            Router::new()
                .route(
                    "/api/settings/bundles/install",
                    post(konfig_ui::bundle_installieren),
                )
                .layer(DefaultBodyLimit::max(konfig_ui::BUNDLE_MAX_BYTES)),
        )
        .route(
            "/api/settings/bundles/toggle",
            post(konfig_ui::bundle_umschalten),
        )
        .route(
            "/api/settings/bundles/uninstall",
            post(konfig_ui::bundle_deinstallieren),
        )
        .route("/api/remote/status", get(remote_status))
        .route("/api/remote/login-link", post(remote_login_link))
        .route("/api/settings/skills", get(konfig_ui::skills_lesen))
        .route("/api/settings/skills/{slug}", get(konfig_ui::skill_lesen))
        .merge(
            Router::new()
                .route("/api/settings/skills", post(konfig_ui::skills_setzen))
                .layer(DefaultBodyLimit::max(konfig_ui::SKILLS_BODY_LIMIT)),
        )
        .route(
            "/api/settings/backends/{backend}/check",
            post(einstellungen_pruefung),
        )
}

fn router_local_and_knowledge() -> Router<AppState> {
    Router::new()
        .route("/api/providers", get(anbieter_liste))
        .route("/api/providers/check", get(anbieter_pruefung))
        .route("/api/providers/{id}", get(anbieter_zeige))
        .route("/api/local/servers", get(lokal_liste).post(lokal_hinzu))
        .route("/api/local/servers/{name}/remove", post(lokal_weg))
        .route("/api/local/managed", get(llama::liste).post(llama::anlegen))
        .route("/api/local/servers/{name}/start", post(llama::starten))
        .route("/api/local/servers/{name}/stop", post(llama::stoppen))
        .route(
            "/api/local/bench",
            get(llama::bench_status).post(llama::bench),
        )
        .route("/api/local/bench/cancel", post(llama::bench_abbrechen))
        .route("/api/local/suggest", get(llama::vorschlag))
        .route("/api/knowledge", get(wissen::liste))
        .route("/api/knowledge/note", get(wissen::notiz))
        .route("/api/knowledge/search", get(wissen::suche))
        .route("/api/knowledge/review", get(wissen::durchsicht_lesen))
        .route(
            "/api/knowledge/review/settings",
            post(wissen::durchsicht_einstellung),
        )
        .route("/api/knowledge/later", post(wissen::spaeter))
        .merge(
            Router::new()
                .route("/api/knowledge/save", post(wissen::speichern))
                .route("/api/knowledge/confirm", post(wissen::bestaetigen))
                .route("/api/knowledge/discard", post(wissen::verwerfen))
                .route(
                    "/api/knowledge/discard-batch",
                    post(wissen::verwerfen_batch),
                )
                .route("/api/knowledge/resolve", post(wissen::klaeren))
                .route("/api/knowledge/project", post(wissen::gehoert_zu))
                .route("/api/knowledge/create", post(wissen::festhalten))
                .route("/api/knowledge/undo", post(wissen::rueckgaengig))
                .layer(DefaultBodyLimit::max(wissen::SCHREIB_LIMIT)),
        )
        .route("/api/folders", get(verzeichnisse::liste))
        .route("/api/folders/recent", get(verzeichnisse::zuletzt))
}

fn router(zustand: AppState) -> Router {
    konfig_ui::registriere_konfigurierte_geheimnisse();
    Router::new()
        .route("/", get(index))
        .route("/app.css", get(app_css))
        .route("/app.js", get(app_js))
        .route("/favicon.svg", get(favicon_ruhig))
        .route("/favicon-aktiv.svg", get(favicon_aktiv))
        .route("/favicon-wartet.svg", get(favicon_wartet))
        .route("/manifest.webmanifest", get(pwa_manifest))
        .route("/pwa-icon.svg", get(favicon_ruhig))
        .route("/schrift/{name}", get(schrift))
        .route("/licenses/{name}", get(lizenz_datei))
        .route("/terminal/{name}", get(terminal_datei))
        .route(
            "/api/terminal/settings",
            get(shell::einstellung_lesen).post(shell::einstellung_setzen),
        )
        .route("/api/terminal", get(shell::verbinden))
        .route("/login", get(anmelden))
        .route("/logout", post(abmelden))
        .merge(router_runs())
        .merge(router_settings())
        .merge(router_local_and_knowledge())
        .merge(ketten::routen())
        .merge(verwaltung::routen())
        .merge(anhaenge::routen())
        .merge(schreiben::routen())
        .merge(assets::routen())
        .fallback(fehler_404)
        .with_state(zustand.clone())
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY))
        .layer(axum_middleware::from_fn_with_state(zustand, schutz))
}

/// Hoechstdauer des sanften Herunterfahrens nach einem Signal.
const SCHLUSS_FRIST: Duration = Duration::from_secs(5);

/// SIGINT und SIGTERM, beim Anlegen sofort registriert.
struct Signale {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

impl Signale {
    fn registrieren() -> std::io::Result<Signale> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Signale {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    /// Wartet auf das erste der beiden Signale.
    async fn warten(mut self) {
        tokio::select! {
            _ = self.interrupt.recv() => {},
            _ = self.terminate.recv() => {},
        }
    }
}

// ---------- Middleware ----------

// ---------- Statische Dateien ----------

async fn index(State(state): State<AppState>) -> Response {
    let preference =
        tokio::task::spawn_blocking(move || crate::appearance::Appearance::load(&state.daten))
            .await;
    let Ok(Ok((appearance, configured))) = preference else {
        return json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read appearance settings",
        );
    };
    // All interpolated identifiers have already crossed the canonical allowlist validator.
    let root = format!(
        "<html lang=\"en\" data-theme=\"{}\" data-palette-light=\"{}\" data-palette-dark=\"{}\" data-seasonal-effect=\"{}\" data-appearance-configured=\"{configured}\">",
        appearance.theme,
        appearance.palette_light,
        appearance.palette_dark,
        appearance.seasonal_effect
    );
    let start = INDEX_HTML.find("<html ").unwrap_or(0);
    let end = INDEX_HTML[start..]
        .find('>')
        .map_or(start, |offset| start + offset + 1);
    let html = format!("{}{}{}", &INDEX_HTML[..start], root, &INDEX_HTML[end..]);
    axum::response::Html(html).into_response()
}

async fn app_css() -> Response {
    text_antwort("text/css; charset=utf-8", APP_CSS)
}

async fn app_js() -> Response {
    text_antwort("text/javascript; charset=utf-8", APP_JS)
}

// One canonical brand asset; status indicators are trusted, compile-time SVG fragments.
const FAVICON_RUHIG_SVG: &str = include_str!("../../../../desktop-shell/icon.svg");
static FAVICON_AKTIV_SVG: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    FAVICON_RUHIG_SVG.replace("</svg>", r##"<circle cx="214" cy="42" r="24" fill="#f92672" stroke="#272822" stroke-width="8"/></svg>"##)
});
static FAVICON_WARTET_SVG: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    FAVICON_RUHIG_SVG.replace("</svg>", r##"<circle cx="214" cy="42" r="24" fill="#e6db74" stroke="#272822" stroke-width="8"/></svg>"##)
});

async fn favicon_ruhig() -> Response {
    text_antwort("image/svg+xml; charset=utf-8", FAVICON_RUHIG_SVG)
}

async fn favicon_aktiv() -> Response {
    text_antwort("image/svg+xml; charset=utf-8", &FAVICON_AKTIV_SVG)
}

async fn favicon_wartet() -> Response {
    text_antwort("image/svg+xml; charset=utf-8", &FAVICON_WARTET_SVG)
}

async fn pwa_manifest() -> Response {
    let manifest = json!({
        "name": "Kalnor Workspace",
        "short_name": "Kalnor",
        "description": "Local AI agent workspace, diff review, and approval inbox over LAN/Tailscale.",
        "start_url": "/",
        "scope": "/",
        "display": "standalone",
        "orientation": "any",
        "background_color": "#161816",
        "theme_color": "#161816",
        "icons": [
            {
                "src": "/pwa-icon.svg",
                "sizes": "any",
                "type": "image/svg+xml",
                "purpose": "any maskable"
            }
        ]
    });
    let mut antwort = Response::new(Body::from(manifest.to_string()));
    antwort.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/manifest+json; charset=utf-8"),
    );
    antwort
}

async fn remote_status(State(zustand): State<AppState>) -> Response {
    let remote_enabled = zustand.bind_ip != "127.0.0.1" && zustand.bind_ip != "::1"
        || !zustand.allowed_hosts.is_empty();
    let urls: Vec<String> = zustand
        .allowed_hosts
        .iter()
        .map(|host| {
            if host.contains(':') {
                format!("http://[{host}]:{}", zustand.port)
            } else {
                format!("http://{host}:{}", zustand.port)
            }
        })
        .collect();
    Json(json!({
        "remote_enabled": remote_enabled,
        "bind_ip": zustand.bind_ip,
        "port": zustand.port,
        "allowed_hosts": zustand.allowed_hosts,
        "urls": urls,
        "pwa_manifest": "/manifest.webmanifest",
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteLoginLinkForm {
    host: String,
    #[serde(default)]
    https: bool,
}

async fn remote_login_link(
    State(zustand): State<AppState>,
    koerper: Result<Json<RemoteLoginLinkForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/remote/login-link";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid JSON", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input");
    };
    let host = form.host.trim().to_ascii_lowercase();
    if !zustand.allowed_hosts.iter().any(|h| h == &host) && host != "kalnor.localhost" {
        audit_abgewiesen(
            &zustand,
            StatusCode::FORBIDDEN,
            "Host is not in allowlist",
            PFAD,
        );
        return json_fehler(
            StatusCode::FORBIDDEN,
            "Host is not in the configured --allow-host allowlist",
        );
    }
    let Ok(token) = zufalls_hex(32) else {
        return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error");
    };
    {
        let Ok(_sperre) = zustand.anmeldungs_sperre.lock() else {
            return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error");
        };
        if schreibe_token_datei(&zustand.token_pfad, &token).is_err() {
            return json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not create one-time login token",
            );
        }
    }
    let scheme = if form.https { "https" } else { "http" };
    let authority = if host.contains(':') {
        format!("[{host}]:{}", zustand.port)
    } else if form.https {
        host.clone()
    } else {
        format!("{host}:{}", zustand.port)
    };
    let url = format!("{scheme}://{authority}/login?token={token}");
    audit_lokal(
        &zustand,
        "remote_login_link",
        "ok",
        "remote",
        Some(("host", &host)),
    );
    Json(json!({
        "url": url,
        "expires_in_secs": TOKEN_DAUER.as_secs(),
    }))
    .into_response()
}

/// Nur die fest eingebundenen Dateien, kein Dateisystemzugriff.
async fn schrift(AxumPfad(name): AxumPfad<String>) -> Response {
    if name == "OFL.txt" {
        return text_antwort("text/plain; charset=utf-8", SCHRIFT_LIZENZ);
    }
    let Some((_, daten)) = SCHRIFTEN.iter().find(|(datei, _)| *datei == name) else {
        return json_fehler(StatusCode::NOT_FOUND, "not found");
    };
    let mut antwort = Response::new(Body::from(*daten));
    antwort
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("font/woff2"));
    antwort
}

/// Serves embedded license and attribution documents without filesystem access.
async fn lizenz_datei(AxumPfad(name): AxumPfad<String>) -> Response {
    let text = match name.as_str() {
        "SOURCE" => KALNOR_QUELLE_HINWEIS,
        "LICENSE" => KALNOR_LIZENZ,
        "THIRD-PARTY-LICENSES" => DRITT_LIZENZEN,
        "OFL.txt" => SCHRIFT_LIZENZ,
        "xterm-LICENSE" => {
            let Some((_, daten)) = shell::asset("LICENSE") else {
                return json_fehler(StatusCode::NOT_FOUND, "not found");
            };
            let mut antwort = Response::new(Body::from(daten));
            antwort.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            );
            return antwort;
        }
        _ => return json_fehler(StatusCode::NOT_FOUND, "not found"),
    };
    text_antwort("text/plain; charset=utf-8", text)
}

/// Terminal-Client und xterm.js (eingebettet, nur feste Namen, kein Dateisystemzugriff).
async fn terminal_datei(AxumPfad(name): AxumPfad<String>) -> Response {
    let Some((typ, daten)) = shell::asset(&name) else {
        return json_fehler(StatusCode::NOT_FOUND, "not found");
    };
    let mut antwort = Response::new(Body::from(daten));
    antwort
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(typ));
    antwort
}

fn text_antwort(inhaltstyp: &'static str, koerper: &'static str) -> Response {
    let mut antwort = Response::new(Body::from(koerper));
    antwort
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(inhaltstyp));
    antwort
}

// ---------- Anmeldung ----------

async fn anmelden(
    State(zustand): State<AppState>,
    Query(parameter): Query<HashMap<String, String>>,
) -> Response {
    let token = parameter
        .get("token")
        .map(String::as_str)
        .unwrap_or_default();
    let sperre = match zustand.anmeldungs_sperre.lock() {
        Ok(sperre) => sperre,
        Err(_) => {
            return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER);
        }
    };
    let now = jetzt_secs();
    if let Ok(mut throttle) = zustand.login_throttle.lock()
        && let Err(retry_after) = throttle.check_allowed(now)
    {
        audit_anmeldung(&zustand, "throttled", "Too many failed login attempts");
        let mut response = json_fehler(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many failed login attempts",
        );
        if let Ok(value) = HeaderValue::from_str(&retry_after.to_string()) {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        return response;
    }
    let gespeichert = std::fs::read(&zustand.token_pfad).unwrap_or_default();
    match pruefe_token_inhalt(&gespeichert, token, now) {
        TokenPruefung::Abgelaufen => {
            if let Ok(mut throttle) = zustand.login_throttle.lock() {
                throttle.record_failure(now);
            }
            let _ = std::fs::remove_file(&zustand.token_pfad);
            audit_anmeldung(&zustand, "failed", "Token abgelaufen");
            return json_fehler(StatusCode::UNAUTHORIZED, "Login failed");
        }
        TokenPruefung::Ungueltig => {
            if let Ok(mut throttle) = zustand.login_throttle.lock() {
                throttle.record_failure(now);
            }
            audit_anmeldung(&zustand, "failed", "Token invalid or already used");
            return json_fehler(StatusCode::UNAUTHORIZED, "Login failed");
        }
        TokenPruefung::Gueltig => {
            if let Ok(mut throttle) = zustand.login_throttle.lock() {
                throttle.reset();
            }
        }
    }

    let sitzung = match zufalls_hex(32) {
        Ok(sitzung) => sitzung,
        Err(_) => {
            return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER);
        }
    };
    zustand.sitzungen.hinzufuegen(sitzung.clone());
    let _ = std::fs::remove_file(&zustand.token_pfad);
    audit(&zustand, "login", "succeeded");
    drop(sperre);

    let cookie = sitzungs_cookie(zustand.port, &sitzung, SITZUNGS_DAUER.as_secs());
    let mut antwort = Redirect::to("/").into_response();
    if let Ok(wert) = HeaderValue::from_str(&cookie) {
        antwort.headers_mut().insert(header::SET_COOKIE, wert);
    } else {
        return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER);
    }
    setze_sicherheits_header(antwort.headers_mut());
    antwort
}

async fn abmelden(State(zustand): State<AppState>, kopf: HeaderMap) -> Response {
    let sitzung = kopf
        .get(header::COOKIE)
        .and_then(|wert| wert.to_str().ok())
        .and_then(|cookie| sitzung_aus_cookie(cookie, zustand.port))
        .unwrap_or_default();
    let mut antwort = match zustand.sitzungen.entfernen(sitzung) {
        Ok(()) => {
            audit(&zustand, "logout", "succeeded");
            Json(json!({"result": MELDUNG_ABGEMELDET})).into_response()
        }
        Err(_) => {
            audit(&zustand, "logout", "failed");
            json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Sign-out could not be persisted.",
            )
        }
    };

    let cookie = format!(
        "kalnor_session_{}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0",
        zustand.port
    );
    if let Ok(wert) = HeaderValue::from_str(&cookie) {
        antwort.headers_mut().insert(header::SET_COOKIE, wert);
    } else {
        return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER);
    }
    setze_sicherheits_header(antwort.headers_mut());
    antwort
}

async fn fehler_404() -> Response {
    json_fehler(StatusCode::NOT_FOUND, "Unknown route")
}

// ---------- Helfer ----------

mod helpers;
pub(crate) use helpers::auftrags_titel_aus_prompt;
use helpers::{
    aktivitaets_kurzstand, auftrag, auftrags_titel, auftrags_zugriff, dauer_ms,
    externer_backend_name, fehler_json, folge_konflikt, folge_konflikt_mit_text, folge_vorgaenger,
    kette_start_ereignisse, kette_und_zweige, ketten_eltern, kuerzen_zeichen, lauf_fortsetzbar,
    lauf_meta, lauf_start, ledger_lesen, pruefe_cwd, token_gesamt, token_kennzahlen,
    umgebung_gesetzt, vorgaenger_id, zeitraum_json, zufalls_hex,
};
pub(super) use helpers::{kette_ids, vorfahren_ids};

fn setze_verzeichnis_rechte(pfad: &Path) {
    let _ = std::fs::set_permissions(pfad, std::fs::Permissions::from_mode(0o700));
}

fn setze_datei_rechte(pfad: &Path) {
    let _ = std::fs::set_permissions(pfad, std::fs::Permissions::from_mode(0o600));
}

/// Startet den Hintergrund-Import der externen Sitzungen (`extern-usage.sqlite`).
///
/// Testhaken (nur mit `debug_assertions`, im Release-Build wirkungslos):
/// `KALNOR_WEB_TEST_OHNE_EXTERN_IMPORT=1` startet den Import nicht. Tests, die den
/// Datenordner Byte fuer Byte vergleichen, brauchen einen Server, der von sich aus
/// nichts schreibt; der Import fuellt die Datei sonst nebenlaeufig zum Vergleich.
fn extern_import_starten(daten: &Path) -> crate::extern_verbrauch::GeteilterStatus {
    if cfg!(debug_assertions) && std::env::var_os("KALNOR_WEB_TEST_OHNE_EXTERN_IMPORT").is_some() {
        return crate::extern_verbrauch::GeteilterStatus::default();
    }
    crate::extern_verbrauch::starte_hintergrund(
        daten.join("extern-usage.sqlite"),
        crate::extern_verbrauch::Wurzeln::aus_umgebung(),
    )
}

#[cfg(test)]
mod tests;
